use std::collections::{BTreeMap, HashMap, HashSet};

use crate::gfx10::{Fields, Instruction, Operand};
use crate::native::{PS_INPUT_ATTR1_VALID, PS_INPUT_FLAT, PS_INPUT_FP16};

use super::SpirvError;
use super::cfg::Cfg;
use super::lower::LoweringCtx;
use super::ops::*;

const WIDTHS: [u8; 16] = [2, 2, 2, 3, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1];
const PS_INPUT_OFFSET: u32 = 0x3f;
const PS_INPUT_DEFAULT: u32 = 0x20;
const FRONT_FACE_ALL_BITS: u32 = 1 << 24;
const PULL: u8 = 3;
const FLAT_KEY: u8 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttrMode {
    Interpolated(u8),
    Halves(u8),
    Flat,
    PerVertex,
    PerPrimitive,
    Split(u8),
}

#[derive(Debug, Default)]
pub(crate) struct PsPlan {
    pub first: [Option<u8>; 16],
    pub modes: BTreeMap<u8, AttrMode>,
    pub needed_sets: u8,
    pub inputs: BTreeMap<u8, u32>,
    pub halves: BTreeMap<(u8, bool, u8), u32>,
    pub linked: Linked,
    pub centroid_selects: HashMap<usize, u8>,
    pub split_wants: Vec<(u8, u8)>,
    pub split_reads: HashMap<usize, u8>,
    pub split_inputs: BTreeMap<(u8, u8), u32>,
}

#[derive(Debug, Clone, Copy)]
enum Read {
    Attr(AttrMode),
    Split { key: u8, primary: u8, mode: AttrMode },
    Halves { set: u8, primary: u8 },
}

impl PsPlan {
    fn read_at(&self, at: usize, attr: u8) -> Option<Read> {
        Some(match self.modes.get(&attr).copied().unwrap_or(AttrMode::PerVertex) {
            AttrMode::Halves(primary) => match self.split_reads.get(&at).copied() {
                Some(FLAT_KEY) => Read::Split { key: FLAT_KEY, primary: FLAT_KEY, mode: AttrMode::Flat },
                key => Read::Halves { set: key.unwrap_or(primary), primary },
            },
            AttrMode::Split(primary) => {
                let key = self.split_reads.get(&at).copied()?;
                let mode = if key == FLAT_KEY { AttrMode::Flat } else { AttrMode::Interpolated(key) };
                Read::Split { key, primary, mode }
            }
            mode => Read::Attr(mode),
        })
    }

    fn attr_location(&self, cntl: &[u32], attr: u8, mode: AttrMode) -> u32 {
        if mode == AttrMode::PerPrimitive {
            self.linked.prim_at + u32::from(attr) - self.linked.interp
        } else {
            let exported = cntl.get(usize::from(attr)).map(|c| c & PS_INPUT_OFFSET);
            exported.filter(|o| o & PS_INPUT_DEFAULT == 0).unwrap_or(u32::from(attr))
        }
    }

    fn split_location(&self, cntl: &[u32], attr: u8, key: u8, primary: u8) -> Option<u32> {
        let param = cntl.get(usize::from(attr)).and_then(|&c| param_of(c, usize::from(attr))).unwrap_or(attr);
        if key == primary {
            Some(u32::from(param))
        } else {
            self.linked.splits.get(&(param, key)).copied()
        }
    }

    fn half_locations(&self, cntl: &[u32], attr: u8, set: u8, primary: u8) -> Option<[u32; 2]> {
        let param = cntl.get(usize::from(attr)).and_then(|&c| param_of(c, usize::from(attr)))?;
        if set == primary {
            self.linked.halves.get(&param).copied()
        } else {
            self.linked.half_splits.get(&(param, set)).copied()
        }
    }
}

pub(crate) fn reads(code: &[u8], opts: &super::ShaderOptions) -> Option<([u64; 4], bool)> {
    let cfg = Cfg::build(code, opts.wave64, opts.vgprs).ok()?;
    let rounds = (opts.target.fragment_barycentric
        && cfg.blocks.iter().flat_map(|b| &b.insts).any(|i| i.name() == Some("v_interp_p2_f16")))
        .then(|| super::rounding::execution(&cfg, opts.float_mode, opts.target.rounds_halves_toward_zero).1);
    let inputs = PsInputs {
        input_addr: opts.ps_input_addr,
        cntl: &opts.ps_input_cntl,
        in_control: opts.ps_in_control,
        prim_mask: opts.user_sgpr_count,
        splits: &opts.ps_input_splits,
    };
    let plan = plan(&cfg, &inputs, opts.wave64, |offset| {
        rounds.as_ref().and_then(|r| r.get(&offset)).is_some_and(|&r| r != super::rounding::Rounds::Host)
    })
    .ok()?;
    let cntl = opts.ps_input_cntl.as_slice();
    let mut mask = [0u64; 4];
    let mut interpolated_only = true;
    for inst in cfg.blocks.iter().flat_map(|b| &b.insts) {
        let name = inst.name().unwrap_or("");
        if inst.encoding != crate::gfx10::Encoding::Vintrp && !name.starts_with("v_interp_") {
            continue;
        }
        let attr = match inst.fields(opts.wave64) {
            Fields::Vintrp { attr, .. } => attr,
            Fields::Valu(v) if name.starts_with("v_interp_") => *v.src.first()?,
            _ => continue,
        };
        let Operand::Attr { index, high, chan } = attr else {
            return None;
        };
        let read = plan.read_at(inst.offset, index)?;
        interpolated_only &= matches!(
            read,
            Read::Attr(AttrMode::Interpolated(_)) | Read::Split { mode: AttrMode::Interpolated(_), .. } | Read::Halves { .. }
        );
        let location = match read {
            Read::Attr(mode) => plan.attr_location(cntl, index, mode),
            Read::Split { key, primary, .. } => plan.split_location(cntl, index, key, primary)?,
            Read::Halves { set, primary } => plan.half_locations(cntl, index, set, primary)?[usize::from(high)],
        };
        mask[usize::from(chan & 3)] |= 1u64.checked_shl(location)?;
    }
    Some((mask, interpolated_only))
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Linked {
    pub interp: u32,
    pub prim_at: u32,
    pub prims: u32,
    pub halves: BTreeMap<u8, [u32; 2]>,
    pub splits: BTreeMap<(u8, u8), u32>,
    pub half_splits: BTreeMap<(u8, u8), [u32; 2]>,
}

fn param_of(c: u32, attr: usize) -> Option<u8> {
    let o = c & PS_INPUT_OFFSET;
    (o & PS_INPUT_DEFAULT == 0).then_some(o as u8).or(u8::try_from(attr).ok())
}

pub(crate) fn wants_link(cntl: &[u32], in_control: u32, splits: &[(u8, u8)]) -> bool {
    in_control >> 9 & 0x1f != 0
        || !splits.is_empty()
        || cntl.iter().any(|&c| c & PS_INPUT_FP16 != 0 && c & PS_INPUT_FLAT == 0 && c & PS_INPUT_OFFSET & PS_INPUT_DEFAULT == 0)
}

pub(crate) fn linked(cntl: &[u32], in_control: u32, wanted: &[(u8, u8)]) -> Linked {
    let interp = cntl.len() as u32;
    let prims = in_control >> 9 & 0x1f;
    let prim_at = cntl
        .iter()
        .enumerate()
        .filter_map(|(k, &c)| param_of(c, k))
        .map(|p| u32::from(p) + 1)
        .max()
        .unwrap_or(0)
        .max(interp);
    let mut next = prim_at + prims;
    let mut halves = BTreeMap::new();
    for (k, &c) in cntl.iter().enumerate() {
        if c & PS_INPUT_FP16 == 0 || c & PS_INPUT_FLAT != 0 || c & PS_INPUT_OFFSET & PS_INPUT_DEFAULT != 0 {
            continue;
        }
        let Some(param) = param_of(c, k) else {
            continue;
        };
        if halves.contains_key(&param) {
            continue;
        }
        if next + 2 > MAX_LOCATIONS {
            break;
        }
        halves.insert(param, [next, next + 1]);
        next += 2;
    }
    let mut splits = BTreeMap::new();
    let mut half_splits = BTreeMap::new();
    for &split in wanted {
        let width = if halves.contains_key(&split.0) { 2 } else { 1 };
        if next + width > MAX_LOCATIONS {
            break;
        }
        if splits.contains_key(&split) || half_splits.contains_key(&split) {
            continue;
        }
        if width == 2 {
            half_splits.insert(split, [next, next + 1]);
        } else {
            splits.insert(split, next);
        }
        next += width;
    }
    Linked {
        interp,
        prim_at,
        prims,
        halves,
        splits,
        half_splits,
    }
}

const MAX_LOCATIONS: u32 = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    P1,
    P2,
    Mov(u8),
    HalfP1,
    HalfP2,
    Half,
}

struct Use {
    attr: u8,
    high: bool,
    kind: Kind,
    set: Option<u8>,
    paired: bool,
    at: usize,
}

impl Use {
    fn want(&self) -> AttrMode {
        match (self.kind, self.set, self.paired) {
            (Kind::Mov(2), _, _) => AttrMode::Flat,
            (Kind::P1 | Kind::P2, Some(set), true) => AttrMode::Interpolated(set),
            (Kind::HalfP1 | Kind::HalfP2, Some(set), true) => AttrMode::Halves(set),
            _ => AttrMode::PerVertex,
        }
    }
}

fn split_key(mode: AttrMode) -> Option<u8> {
    match mode {
        AttrMode::Interpolated(set) => Some(set),
        AttrMode::Flat => Some(FLAT_KEY),
        _ => None,
    }
}

fn each_vgpr(f: &Fields, name: &str, mut visit: impl FnMut(u8, bool)) {
    let mut op = |o: &Operand, written: bool| {
        if let Operand::Vector { reg, dwords } = *o {
            for k in 0..dwords.max(1) {
                visit(reg.wrapping_add(k), written);
            }
        }
    };
    match f {
        Fields::Valu(v) => {
            for (i, s) in v.src.iter().enumerate() {
                op(s, false);
                if i == 0 && matches!(name, "v_swap_b32" | "v_swaprel_b32") {
                    op(s, true);
                }
            }
            if let Some(d) = &v.dst {
                op(d, false);
                op(d, true);
            }
            if let Some(c) = &v.carry {
                op(c, true);
            }
        }
        Fields::Vintrp { dst, src, .. } => {
            op(src, false);
            op(dst, false);
            op(dst, true);
        }
        Fields::Ds {
            dst, addr, data, ..
        } => {
            if let Some(a) = addr {
                op(a, false);
            }
            for d in data {
                op(d, false);
            }
            if let Some(d) = dst {
                op(d, false);
                op(d, true);
            }
        }
        Fields::Buffer { data, addr, .. } => {
            op(addr, false);
            if let Some(d) = data {
                op(d, false);
                op(d, true);
            }
        }
        Fields::Image { data, addr, .. } => {
            for a in addr {
                op(a, false);
            }
            op(data, false);
            op(data, true);
        }
        Fields::Flat {
            dst, addr, data, ..
        } => {
            if let Some(a) = addr {
                op(a, false);
            }
            if let Some(d) = data {
                op(d, false);
            }
            if let Some(d) = dst {
                op(d, false);
                op(d, true);
            }
        }
        Fields::Exp { src, .. } => {
            for s in src.iter().flatten() {
                op(s, false);
            }
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => {}
    }
}

fn clobbers_all(name: &str) -> bool {
    matches!(
        name,
        "v_movreld_b32" | "v_movrelsd_b32" | "v_movrelsd_2_b32" | "v_swaprel_b32"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Covered {
    Prim,
    Bit,
    Lanes,
}

const EXEC_LO: u8 = 126;

const ANY_LANES: u32 = u32::MAX;

struct Execs {
    nodes: Vec<(Option<u32>, Option<u32>)>,
    keys: HashMap<(usize, u8, u32, u32), u32>,
}

impl Execs {
    fn new() -> Self {
        Execs { nodes: vec![(None, None)], keys: HashMap::new() }
    }

    fn node(&mut self, at: usize, kind: u8, parent: Option<u32>, removed: Option<u32>) -> u32 {
        let key = (at, kind, parent.unwrap_or(ANY_LANES), removed.unwrap_or(ANY_LANES));
        if let Some(&id) = self.keys.get(&key) {
            return id;
        }
        let id = self.nodes.len() as u32;
        self.nodes.push((parent, removed));
        self.keys.insert(key, id);
        id
    }

    fn within(&self, mut x: u32, y: u32) -> bool {
        loop {
            if x == y {
                return true;
            }
            match self.nodes.get(x as usize).and_then(|n| n.0) {
                Some(parent) => x = parent,
                None => return false,
            }
        }
    }

    fn outside(&self, x: u32, y: u32) -> bool {
        let mut m = y;
        while let Some(&(parent, removed)) = self.nodes.get(m as usize) {
            if removed.is_some_and(|r| self.within(x, r)) {
                return true;
            }
            match parent {
                Some(p) => m = p,
                None => return false,
            }
        }
        false
    }

    fn apart(&self, x: u32, y: u32) -> bool {
        self.outside(x, y) || self.outside(y, x)
    }

    fn common(&self, x: u32, y: u32) -> Option<u32> {
        let mut m = Some(y);
        while let Some(c) = m {
            if self.within(x, c) {
                return Some(c);
            }
            m = self.nodes.get(c as usize).and_then(|n| n.0);
        }
        None
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Writes {
    maybe: u16,
    surely: u16,
}

#[derive(Clone, Default, PartialEq)]
struct Lanes {
    exec: u32,
    saved: BTreeMap<u8, u32>,
    writes: BTreeMap<u32, Writes>,
}

type Slots = [Option<(u8, u8)>; 15];

impl Lanes {
    fn join(&mut self, other: &Lanes, execs: &mut Execs, block: usize) {
        if self.exec != other.exec {
            let parent = execs.common(self.exec, other.exec);
            self.exec = execs.node(block, 9, parent, None);
        }
        self.saved.retain(|k, v| other.saved.get(k) == Some(v));
        for (id, mine) in &mut self.writes {
            mine.surely &= other.writes.get(id).map_or(0, |w| w.surely);
        }
        for (&id, theirs) in &other.writes {
            self.writes.entry(id).or_default().maybe |= theirs.maybe;
        }
    }

    fn pristine(&self, s: u8, execs: &Execs) -> bool {
        self.writes.iter().all(|(&x, w)| w.maybe & (1 << s) == 0 || x != ANY_LANES && execs.apart(x, self.exec))
    }

    fn written(&self, s: u8, execs: &Execs) -> bool {
        self.writes.iter().any(|(&x, w)| w.surely & (1 << s) != 0 && execs.within(self.exec, x))
    }

    fn step(&mut self, inst: &Instruction, fields: &Fields, name: &str, slots: u16, execs: &mut Execs) {
        let exec = self.exec;
        if clobbers_all(name) {
            self.writes.entry(exec).or_default().maybe |= slots;
        } else {
            let mut writes = 0;
            each_vgpr(fields, name, |r, written| {
                if written && r < 16 {
                    writes |= slots & (1 << r);
                }
            });
            if writes != 0 {
                if name == "v_writelane_b32" {
                    self.writes.entry(ANY_LANES).or_default().maybe |= writes;
                } else {
                    let w = self.writes.entry(exec).or_default();
                    w.maybe |= writes;
                    w.surely |= writes;
                }
            }
        }
        let at = inst.offset;
        let is_exec = |o: Option<&Operand>| o.and_then(scalar_code) == Some(EXEC_LO);
        let saved = |me: &Self, o: Option<&Operand>| o.and_then(scalar_code).and_then(|c| me.saved.get(&c).copied());
        let mut wrote_exec = name.starts_with("v_cmpx");
        scalars_written(fields, |c| wrote_exec |= c == EXEC_LO);
        let saveexec = name.contains("_saveexec_");
        let (dst, src) = match fields {
            Fields::Sop { dst, src, .. } => (dst.as_ref(), src.as_slice()),
            _ => (None, &[][..]),
        };
        let next = if name.starts_with("v_cmpx") {
            Some(execs.node(at, 1, Some(exec), None))
        } else if saveexec {
            let base = saved(self, src.first());
            Some(if name.starts_with("s_and_saveexec") {
                execs.node(at, 1, Some(exec), None)
            } else if name.starts_with("s_or_saveexec") {
                match base {
                    Some(b) if execs.within(exec, b) => b,
                    _ => execs.node(at, 2, None, None),
                }
            } else if name.starts_with("s_andn2_saveexec") {
                execs.node(at, 3, base, Some(exec))
            } else {
                execs.node(at, 2, None, None)
            })
        } else if wrote_exec && is_exec(dst) {
            let (a, b) = (src.first(), src.get(1));
            let zero = |o: Option<&Operand>| o.and_then(int_const) == Some(0);
            Some(match name.trim_end_matches("_b64").trim_end_matches("_b32") {
                "s_mov" => match a {
                    Some(o) if is_exec(Some(o)) => exec,
                    o => saved(self, o).unwrap_or_else(|| execs.node(at, 2, None, None)),
                },
                "s_and" if is_exec(a) || is_exec(b) => execs.node(at, 1, Some(exec), None),
                "s_andn2" if is_exec(a) => execs.node(at, 1, Some(exec), None),
                "s_andn2" if is_exec(b) => execs.node(at, 3, saved(self, a), Some(exec)),
                "s_cselect" if (is_exec(a) && zero(b)) || (zero(a) && is_exec(b)) => execs.node(at, 1, Some(exec), None),
                "s_or" if is_exec(a) || is_exec(b) => {
                    let other = if is_exec(a) { b } else { a };
                    match saved(self, other) {
                        Some(o) if execs.within(exec, o) => o,
                        _ => execs.node(at, 2, None, None),
                    }
                }
                _ => execs.node(at, 2, None, None),
            })
        } else if wrote_exec {
            Some(execs.node(at, 2, None, None))
        } else {
            None
        };
        if !self.saved.is_empty() {
            scalars_written(fields, |c| {
                if c != EXEC_LO {
                    self.saved.remove(&c);
                    self.saved.remove(&c.wrapping_sub(1));
                }
            });
        }
        if saveexec && let Some(d) = dst.and_then(scalar_code) {
            self.saved.insert(d, exec);
        } else if matches!(name, "s_mov_b64" | "s_mov_b32") && is_exec(src.first()) && let Some(d) = dst.and_then(scalar_code) && d != EXEC_LO {
            self.saved.insert(d, exec);
        }
        if let Some(e) = next {
            self.exec = e;
        }
    }
}

fn int_const(o: &Operand) -> Option<u32> {
    match *o {
        Operand::Const(c @ 128..=192) => Some(u32::from(c) - 128),
        Operand::Literal(x) => Some(x),
        _ => None,
    }
}

fn scalar_code(o: &Operand) -> Option<u8> {
    match *o {
        Operand::Scalar { code, .. } => Some(code),
        _ => None,
    }
}

fn scalars_written(f: &Fields, mut visit: impl FnMut(u8)) {
    let mut op = |o: &Option<Operand>| {
        if let Some(Operand::Scalar { code, dwords }) = *o {
            for k in 0..dwords.max(1) {
                visit(code.wrapping_add(k));
            }
        }
    };
    match f {
        Fields::Sop { dst, .. } => op(dst),
        Fields::Smem { data, .. } => op(data),
        Fields::Valu(v) => {
            op(&v.dst);
            op(&v.carry);
        }
        _ => {}
    }
}

fn keeps_scc(name: &str) -> bool {
    ["s_mov", "s_cmov", "s_cselect", "s_setreg", "s_getreg"]
        .iter()
        .any(|p| name.starts_with(p))
}

struct Coverage {
    facts: HashMap<u8, (Covered, bool)>,
    scc: Option<bool>,
}

impl Coverage {
    fn new(prim: Option<u8>) -> Self {
        Coverage {
            facts: prim.map(|p| (p, (Covered::Prim, true))).into_iter().collect(),
            scc: None,
        }
    }

    fn of(&self, o: &Operand, kind: Covered) -> Option<bool> {
        let (k, pos) = *self.facts.get(&scalar_code(o)?)?;
        (k == kind).then_some(pos)
    }

    fn step(&mut self, name: &str, f: &Fields, wave64: bool) {
        let mut learned: Option<(u8, Covered, bool)> = None;
        let mut scc: Option<bool> = None;
        if let Fields::Sop { dst, src, .. } = f {
            let d = dst.as_ref().and_then(scalar_code);
            let s = |i: usize| src.get(i);
            let k = |i: usize| s(i).and_then(int_const);
            let prim = |i: usize| s(i).and_then(|o| self.of(o, Covered::Prim));
            let bit = |i: usize| s(i).and_then(|o| self.of(o, Covered::Bit));
            match name {
                "s_lshr_b32" if k(1) == Some(31) => {
                    if let Some(p) = prim(0) {
                        learned = d.map(|d| (d, Covered::Bit, p));
                        scc = Some(p);
                    }
                }
                "s_bfe_u32" if k(1) == Some(31 | 1 << 16) => {
                    if let Some(p) = prim(0) {
                        learned = d.map(|d| (d, Covered::Bit, p));
                        scc = Some(p);
                    }
                }
                "s_and_b32" => {
                    let p = match (k(0), k(1)) {
                        (Some(1), _) => bit(1),
                        (_, Some(1)) => bit(0),
                        _ => None,
                    };
                    if let Some(p) = p {
                        learned = d.map(|d| (d, Covered::Bit, p));
                        scc = Some(p);
                    }
                }
                "s_mov_b32" => {
                    if let Some(&fact) = s(0).and_then(scalar_code).and_then(|c| self.facts.get(&c)) {
                        learned = d.map(|d| (d, fact.0, fact.1));
                    }
                }
                "s_cmp_eq_u32" | "s_cmp_lg_u32" => {
                    let eq = name == "s_cmp_eq_u32";
                    let (b, c) = match (bit(0), bit(1)) {
                        (Some(b), _) => (Some(b), k(1)),
                        (_, Some(b)) => (Some(b), k(0)),
                        _ => (None, None),
                    };
                    scc = match (b, c) {
                        (Some(b), Some(1)) => Some(b == eq),
                        (Some(b), Some(0)) => Some(b != eq),
                        _ => None,
                    };
                }
                "s_bitcmp1_b32" | "s_bitcmp0_b32" if k(1) == Some(31) => {
                    scc = prim(0).map(|p| p == (name == "s_bitcmp1_b32"));
                }
                "s_cmp_lt_i32" if k(1) == Some(0) => scc = prim(0),
                "s_cmp_ge_i32" if k(1) == Some(0) => scc = prim(0).map(|p| !p),
                "s_cselect_b64" | "s_cselect_b32" => {
                    let exec = |o: Option<&Operand>| {
                        (o.and_then(scalar_code) == Some(EXEC_LO) || matches!(o, Some(Operand::Const(193))))
                            && (name == "s_cselect_b64") == wave64
                    };
                    let zero = |i: usize| k(i) == Some(0);
                    let lanes = match self.scc {
                        Some(p) if exec(s(0)) && zero(1) => Some(p),
                        Some(p) if zero(0) && exec(s(1)) => Some(!p),
                        _ => None,
                    };
                    if let Some(l) = lanes {
                        learned = d.map(|d| (d, Covered::Lanes, l));
                    }
                }
                _ => {}
            }
        }
        scalars_written(f, |c| {
            self.facts.remove(&c);
        });
        if let Some((d, kind, p)) = learned {
            self.facts.insert(d, (kind, p));
        }
        if scc.is_some() || (matches!(f, Fields::Sop { .. }) && !keeps_scc(name)) {
            self.scc = scc;
        }
    }

    fn select(&self, name: &str, f: &Fields) -> Option<(bool, u8, u8, u8)> {
        let Fields::Valu(v) = f else {
            return None;
        };
        if name != "v_cndmask_b32" || v.neg != 0 || v.abs != 0 || v.sdwa.is_some() || v.dpp.is_some() {
            return None;
        }
        let covered = self.of(v.src.get(2)?, Covered::Lanes)?;
        let reg = |o: Option<&Operand>| match o {
            Some(&Operand::Vector { reg, .. }) => Some(reg),
            _ => None,
        };
        Some((covered, reg(v.dst.as_ref())?, reg(v.src.first())?, reg(v.src.get(1))?))
    }
}

struct Interp {
    attr: u8,
    chan: u8,
    high: bool,
    kind: Kind,
    dst: u8,
    src: Option<u8>,
    acc: Option<u8>,
}

fn interp_of(f: &Fields, name: &str) -> Option<Interp> {
    let (dst, attr, src, acc) = match f {
        Fields::Vintrp { dst, src, attr } => (*dst, *attr, *src, None),
        Fields::Valu(v) => (v.dst?, *v.src.first()?, v.src.get(1).copied()?, v.src.get(2).copied()),
        _ => return None,
    };
    let (Operand::Vector { reg: dst, .. }, Operand::Attr { index, chan, high }) = (dst, attr) else {
        return None;
    };
    let src_reg = match src {
        Operand::Vector { reg, .. } => Some(reg),
        _ => None,
    };
    let kind = match name {
        "v_interp_p1_f32" => Kind::P1,
        "v_interp_p2_f32" => Kind::P2,
        "v_interp_mov_f32" => match src {
            Operand::Const(c) => Kind::Mov(c),
            _ => return None,
        },
        "v_interp_p1ll_f16" => Kind::HalfP1,
        "v_interp_p2_f16" => Kind::HalfP2,
        _ => Kind::Half,
    };
    Some(Interp {
        attr: index,
        chan,
        high,
        kind,
        dst,
        src: src_reg,
        acc: match acc {
            Some(Operand::Vector { reg, .. }) => Some(reg),
            _ => None,
        },
    })
}

#[derive(Clone, Copy)]
pub(crate) struct PsInputs<'a> {
    pub(crate) input_addr: u32,
    pub(crate) cntl: &'a [u32],
    pub(crate) in_control: u32,
    pub(crate) prim_mask: u8,
    pub(crate) splits: &'a [(u8, u8)],
}

pub(crate) fn plan(
    cfg: &Cfg,
    inputs: &PsInputs<'_>,
    wave64: bool,
    needs_local_half_round: impl Fn(usize) -> bool,
) -> Result<PsPlan, SpirvError> {
    let PsInputs { input_addr, cntl, in_control, prim_mask, splits } = *inputs;
    let linked = linked(cntl, in_control, splits);
    let mut first = [None; 16];
    let mut slot: Slots = [None; 15];
    let mut next = 0u8;
    let mut slots = 0u16;
    for (bit, &w) in WIDTHS.iter().enumerate() {
        if input_addr >> bit & 1 == 0 {
            continue;
        }
        first[bit] = Some(next);
        if bit <= 6 {
            for k in 0..w {
                slot[usize::from(next + k)] = Some((bit as u8, k));
                slots |= 1 << (next + k);
            }
        }
        next += w;
    }

    let n = cfg.blocks.len();
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for b in 0..n {
        for s in cfg.successors(b) {
            if s < n {
                preds[s].push(b);
            }
        }
    }
    let mut execs = Execs::new();
    let mut outs: Vec<Option<Lanes>> = vec![None; n];
    let into = |b: usize, outs: &[Option<Lanes>], execs: &mut Execs| -> Lanes {
        let mut known = preds[b].iter().filter_map(|&p| outs[p].as_ref());
        let Some(first) = known.next().filter(|_| b != 0) else {
            return Lanes::default();
        };
        let mut lanes = first.clone();
        for other in known {
            lanes.join(other, execs, b);
        }
        lanes
    };
    let mut dirty = vec![true; n];
    let mut settled = false;
    for _ in 0..64 {
        let mut changed = false;
        for b in 0..n {
            if !std::mem::take(&mut dirty[b]) {
                continue;
            }
            let mut lanes = into(b, &outs, &mut execs);
            for inst in &cfg.blocks[b].insts {
                let name = inst.name().unwrap_or("");
                lanes.step(inst, &inst.fields(wave64), name, slots, &mut execs);
            }
            if outs[b].as_ref() != Some(&lanes) {
                outs[b] = Some(lanes);
                changed = true;
                for successor in cfg.successors(b) {
                    if successor < n {
                        dirty[successor] = true;
                    }
                }
            }
        }
        if !changed {
            settled = true;
            break;
        }
    }
    if !settled {
        for lanes in outs.iter_mut().flatten() {
            lanes.writes.entry(ANY_LANES).or_default().maybe |= slots;
        }
    }

    let prim_kept = !cfg.blocks.iter().flat_map(|b| &b.insts).any(|i| {
        let mut hit = false;
        scalars_written(&i.fields(wave64), |c| hit |= c == prim_mask);
        hit
    });

    let mut uses: Vec<Use> = Vec::new();
    let mut software_halves = HashSet::new();
    let mut needed_reads: Vec<(usize, u8)> = Vec::new();
    let mut centroid_selects: HashMap<usize, u8> = HashMap::new();
    for (b, block) in cfg.blocks.iter().enumerate() {
        let mut lanes = into(b, &outs, &mut execs);
        if !settled {
            lanes.writes.entry(ANY_LANES).or_default().maybe |= slots;
        }
        let mut pending: HashMap<u8, (usize, u8, u8, u8)> = HashMap::new();
        let mut alias: HashMap<u8, (u8, u8)> = HashMap::new();
        let mut coverage = Coverage::new(prim_kept.then_some(prim_mask));
        for inst in &block.insts {
            let name = inst.name().unwrap_or("");
            let fields = inst.fields(wave64);
            let interp = interp_of(&fields, name);
            let pristine = |r: u8, lanes: &Lanes| -> Option<(u8, u8)> {
                match slot.get(usize::from(r)).copied().flatten() {
                    Some(value) if lanes.pristine(r, &execs) => Some(value),
                    _ => alias.get(&r).copied(),
                }
            };
            let original = |r: u8, lanes: &Lanes| -> Option<(u8, u8)> {
                match slot.get(usize::from(r)).copied().flatten() {
                    Some(value) if !lanes.written(r, &execs) => Some(value),
                    _ => alias.get(&r).copied(),
                }
            };
            let centroid = coverage.select(name, &fields).and_then(|(covered, dst, a, b)| {
                let (center, centroid) = if covered { (b, a) } else { (a, b) };
                let (cs, ck) = pristine(centroid, &lanes)?;
                let (ms, mk) = pristine(center, &lanes)?;
                (cs % 4 == 2 && ms + 1 == cs && ck == mk).then_some((dst, centroid, center, (cs, ck)))
            });
            if let Some((_, centroid, _, _)) = centroid {
                centroid_selects.insert(inst.offset, centroid);
            }
            let mut this: Option<usize> = None;
            if let Some(it) = &interp {
                // Split f16 inputs have already rounded when the rasterizer interpolated them.
                // Use packed per-vertex inputs if any P2 for the attribute needs a local round.
                if it.kind == Kind::HalfP2 && needs_local_half_round(inst.offset) {
                    software_halves.insert(it.attr);
                }
                let src = it.src.and_then(|r| pristine(r, &lanes));
                uses.push(Use {
                    attr: it.attr,
                    high: it.high,
                    kind: it.kind,
                    set: match (it.kind, src) {
                        (Kind::P1 | Kind::HalfP1, Some((set, 0))) | (Kind::P2 | Kind::HalfP2, Some((set, 1)))
                            if set != PULL =>
                        {
                            Some(set)
                        }
                        _ => None,
                    },
                    paired: false,
                    at: inst.offset,
                });
                this = Some(uses.len() - 1);
            }
            let skipped = centroid.map(|(_, centroid, center, _)| [center, centroid]);
            let overwritten = interp
                .as_ref()
                .filter(|it| matches!(it.kind, Kind::P1 | Kind::HalfP1 | Kind::Mov(_)) && it.src != Some(it.dst))
                .map(|it| it.dst);
            each_vgpr(&fields, name, |r, written| {
                if !written
                    && let Some((set, _)) = original(r, &lanes)
                    && !skipped.is_some_and(|s| s.contains(&r))
                    && overwritten != Some(r)
                {
                    let src_of_interp = interp.as_ref().is_some_and(|it| it.src == Some(r));
                    if src_of_interp {
                        needed_reads.push((this.unwrap_or(usize::MAX), set));
                    } else {
                        needed_reads.push((usize::MAX, set));
                    }
                }
                if let Some((p1, attr, chan, set)) = pending.remove(&r) {
                    let partner = interp.as_ref().is_some_and(|it| {
                        let carried = match (uses[p1].kind, it.kind) {
                            (Kind::P1, Kind::P2) => it.dst == r,
                            (Kind::HalfP1, Kind::HalfP2) => it.acc == Some(r) && it.high == uses[p1].high,
                            _ => false,
                        };
                        carried && it.attr == attr && it.chan == chan
                    }) && this.is_some_and(|u| uses[u].set == Some(set));
                    if partner {
                        uses[p1].paired = true;
                        if let Some(u) = this {
                            uses[u].paired = true;
                        }
                    }
                }
            });
            if let (Some(it), Some(u)) = (&interp, this)
                && matches!(it.kind, Kind::P1 | Kind::HalfP1)
                && let Some(set) = uses[u].set
            {
                pending.insert(it.dst, (u, it.attr, it.chan, set));
            }
            if clobbers_all(name) {
                alias.clear();
            } else if !alias.is_empty() {
                each_vgpr(&fields, name, |r, written| {
                    if written {
                        alias.remove(&r);
                    }
                });
            }
            lanes.step(inst, &fields, name, slots, &mut execs);
            if let Some((dst, _, _, read)) = centroid {
                alias.insert(dst, read);
            }
            coverage.step(name, &fields, wave64);
        }
    }

    let mut wants: BTreeMap<u8, Vec<AttrMode>> = BTreeMap::new();
    for u in &uses {
        wants.entry(u.attr).or_default().push(u.want());
    }
    let mut split_wants: Vec<(u8, u8)> = Vec::new();
    let mut split_reads: HashMap<usize, u8> = HashMap::new();
    let mismatch = |attr: u8, what: &str| {
        SpirvError::Lowering(format!(
            "pixel shader input {attr}: {what} its SPI_PS_INPUT_CNTL does not give"
        ))
    };
    let mut modes: BTreeMap<u8, AttrMode> = BTreeMap::new();
    for (attr, w) in wants {
        let read = if w.iter().all(|&m| m == w[0]) {
            w[0]
        } else {
            AttrMode::PerVertex
        };
        if cntl.is_empty() {
            let read = if matches!(read, AttrMode::Halves(_)) { AttrMode::PerVertex } else { read };
            modes.insert(attr, read);
            continue;
        }
        if u32::from(attr) >= linked.interp {
            if u32::from(attr) >= linked.interp + linked.prims {
                return Err(mismatch(attr, "a read past NUM_INTERP and NUM_PRIM_INTERP, which"));
            }
            if uses.iter().any(|u| u.attr == attr && u.kind != Kind::Mov(2)) {
                return Err(mismatch(attr, "an interpolated read of a primitive's input, which"));
            }
            modes.insert(attr, AttrMode::PerPrimitive);
            continue;
        }
        let c = cntl[usize::from(attr)];
        let mine = uses.iter().filter(|u| u.attr == attr);
        let mode = if c & PS_INPUT_FLAT != 0 {
            if mine.clone().any(|u| u.kind != Kind::Mov(2)) {
                return Err(mismatch(attr, "an interpolated read of a flat input, which"));
            }
            AttrMode::Flat
        } else if c & PS_INPUT_FP16 != 0 {
            for u in mine.clone() {
                match u.kind {
                    Kind::Half | Kind::HalfP1 | Kind::HalfP2 if u.high && c & PS_INPUT_ATTR1_VALID == 0 => {
                        return Err(mismatch(attr, "a read of the high half, which"));
                    }
                    Kind::Half | Kind::HalfP1 | Kind::HalfP2 | Kind::Mov(2) => {}
                    _ => return Err(mismatch(attr, "a 32-bit interpolation, which")),
                }
            }
            let param = param_of(c, usize::from(attr));
            let native = param.is_some_and(|p| linked.halves.contains_key(&p));
            let sets: std::collections::BTreeSet<u8> = w
                .iter()
                .filter_map(|m| match m {
                    AttrMode::Halves(set) => Some(*set),
                    _ => None,
                })
                .collect();
            let kept = w.iter().all(|m| matches!(m, AttrMode::Halves(_) | AttrMode::Flat));
            match (read, param) {
                _ if software_halves.contains(&attr) => AttrMode::PerVertex,
                (AttrMode::Halves(set), _) if native => AttrMode::Halves(set),
                (_, Some(param)) if native && kept && !sets.is_empty() => {
                    let primary = *sets.first().unwrap_or(&0);
                    let extra: Vec<(u8, u8)> = sets.iter().skip(1).map(|&k| (param, k)).collect();
                    let placed = extra.iter().all(|s| linked.half_splits.contains_key(s));
                    split_wants.extend(extra);
                    if placed {
                        for u in mine {
                            let key = match u.want() {
                                AttrMode::Halves(set) => set,
                                _ => FLAT_KEY,
                            };
                            split_reads.insert(u.at, key);
                        }
                        AttrMode::Halves(primary)
                    } else {
                        AttrMode::PerVertex
                    }
                }
                _ => AttrMode::PerVertex,
            }
        } else {
            if mine.clone().any(|u| matches!(u.kind, Kind::Half | Kind::HalfP1 | Kind::HalfP2)) {
                return Err(mismatch(attr, "a 16-bit interpolation, which"));
            }
            let keys: Option<std::collections::BTreeSet<u8>> = w.iter().map(|&m| split_key(m)).collect();
            match (keys, param_of(c, usize::from(attr))) {
                (Some(keys), Some(param)) if read == AttrMode::PerVertex && keys.len() > 1 => {
                    let primary = *keys.first().unwrap_or(&0);
                    let extra: Vec<(u8, u8)> = keys.iter().skip(1).map(|&k| (param, k)).collect();
                    let placed = extra.iter().all(|s| linked.splits.contains_key(s));
                    split_wants.extend(extra);
                    if placed {
                        for u in mine {
                            if let Some(k) = split_key(u.want()) {
                                split_reads.insert(u.at, k);
                            }
                        }
                        AttrMode::Split(primary)
                    } else {
                        read
                    }
                }
                _ => read,
            }
        };
        modes.insert(attr, mode);
    }

    let mut needed_sets = 0u8;
    for (u, set) in needed_reads {
        let native = uses
            .get(u)
            .is_some_and(|u| {
                matches!(
                    modes.get(&u.attr),
                    Some(AttrMode::Interpolated(_) | AttrMode::Halves(_) | AttrMode::Split(_))
                )
            });
        if !native {
            needed_sets |= 1 << set;
        }
    }
    if needed_sets >> PULL & 1 != 0 {
        return Err(SpirvError::Lowering(
            "pixel shader reads the pull-model barycentrics".into(),
        ));
    }
    Ok(PsPlan {
        first,
        modes,
        needed_sets,
        linked,
        centroid_selects,
        split_wants,
        split_reads,
        ..PsPlan::default()
    })
}

pub(super) fn may_split(inputs: &crate::native::PixelInputs, addr: u32) -> bool {
    let sets = addr & 0x7f & !(1 << PULL);
    (inputs.mixed && sets != 0) || (inputs.repeated && sets.count_ones() > 1)
}

pub(super) fn splits_wanted(
    cfg: Result<Cfg, crate::ShaderError>,
    cntl: &[u32],
    in_control: u32,
    opts: &super::ShaderOptions,
) -> Vec<(u8, u8)> {
    cfg.ok()
        .and_then(|cfg| {
            let has_half_interp = cfg.blocks.iter().flat_map(|b| &b.insts)
                .any(|i| i.name() == Some("v_interp_p2_f16"));
            let rounds = (has_half_interp && opts.target.fragment_barycentric).then(|| {
                super::rounding::execution(&cfg, opts.float_mode, opts.target.rounds_halves_toward_zero).1
            });
            let inputs = PsInputs { input_addr: opts.ps_input_addr, cntl, in_control, prim_mask: opts.user_sgpr_count, splits: &[] };
            plan(
                &cfg, &inputs, opts.wave64,
                |offset| rounds.as_ref().and_then(|r| r.get(&offset))
                    .is_some_and(|&r| r != super::rounding::Rounds::Host),
            ).ok()
        })
        .map(|p| p.split_wants)
        .unwrap_or_default()
}

impl LoweringCtx<'_> {
    fn ps_builtin_input(&mut self, ty: u32, builtin: u32) -> u32 {
        let ptr_ty = self.b.ty_ptr(SC_INPUT, ty);
        let var = self.b.global_var(ptr_ty, SC_INPUT);
        self.b.decorate(var, DEC_BUILTIN, &[builtin]);
        self.b.add_interface_var(var);
        var
    }

    fn ps_vgpr_wanted(&self, v: Option<u8>) -> Option<u8> {
        v.filter(|&v| self.cfg.read_vgprs[usize::from(v)])
    }

    pub(crate) fn init_ps_system_vgprs(&mut self) -> Result<(), SpirvError> {
        let inputs = PsInputs {
            input_addr: self.opts.ps_input_addr,
            cntl: &self.opts.ps_input_cntl,
            in_control: self.opts.ps_in_control,
            prim_mask: self.opts.user_sgpr_count,
            splits: &self.opts.ps_input_splits,
        };
        let plan = plan(
            self.cfg,
            &inputs,
            self.wave64,
            |offset| self.opts.target.fragment_barycentric
                && self.half_rounds_at(offset) != super::rounding::Rounds::Host,
        )?;
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let mut bary_vars = [None; 2];
        let mut sample_id_var = None;

        for set in 0..7u8 {
            if plan.needed_sets >> set & 1 == 0 {
                continue;
            }
            let Some(v) = plan.first[usize::from(set)] else {
                continue;
            };
            self.require_barycentrics();
            let vec3_ty = self.b.ty_vec3_f32();
            let family = usize::from(set >= 4);
            let builtin = if family == 1 {
                BUILTIN_BARY_COORD_NO_PERSP_KHR
            } else {
                BUILTIN_BARY_COORD_KHR
            };
            let mask = if family == 1 { 0x70 } else { 0x07 };
            let multiple = (plan.needed_sets & mask).count_ones() > 1;
            let var = *bary_vars[family].get_or_insert_with(|| self.ps_builtin_input(vec3_ty, builtin));
            // A Vulkan entry point cannot declare the same BuiltIn twice. With multiple
            // evaluations, keep one unqualified input and interpolate it explicitly.
            let bary = match (multiple, set % 4) {
                (true, 0) => {
                    self.b.add_capability(CAP_INTERPOLATION_FUNCTION);
                    let i32_ty = self.b.ty_i32();
                    let sid_var = *sample_id_var.get_or_insert_with(|| {
                        self.b.add_capability(CAP_SAMPLE_RATE_SHADING);
                        let var = self.ps_builtin_input(i32_ty, BUILTIN_SAMPLE_ID);
                        self.b.decorate(var, DEC_FLAT, &[]);
                        var
                    });
                    let sid = self.b.load(i32_ty, sid_var);
                    self.b.glsl(vec3_ty, GLSL_INTERPOLATE_AT_SAMPLE, &[var, sid])
                }
                (true, 2) => {
                    self.b.add_capability(CAP_INTERPOLATION_FUNCTION);
                    self.b.glsl(vec3_ty, GLSL_INTERPOLATE_AT_CENTROID, &[var])
                }
                (false, 0) => {
                    self.b.add_capability(CAP_SAMPLE_RATE_SHADING);
                    self.b.decorate(var, DEC_SAMPLE, &[]);
                    self.b.load(vec3_ty, var)
                }
                (false, 2) => {
                    self.b.decorate(var, DEC_CENTROID, &[]);
                    self.b.load(vec3_ty, var)
                }
                _ => self.b.load(vec3_ty, var),
            };
            for (k, comp) in [1u32, 2].into_iter().enumerate() {
                let f = self.b.composite_extract(f32_ty, bary, comp);
                let u = self.b.bitcast(u32_ty, f);
                self.write_vgpr_raw(v + k as u8, u);
            }
        }

        let pos: Vec<(usize, u8)> = (8..12)
            .filter_map(|bit| self.ps_vgpr_wanted(plan.first[bit]).map(|v| (bit - 8, v)))
            .collect();
        let fixed = self.ps_vgpr_wanted(plan.first[15]);
        if !pos.is_empty() || fixed.is_some() {
            let vec4_ty = self.b.ty_vec4_f32();
            let var = self.frag_coord();
            let fc = self.b.load(vec4_ty, var);
            for (c, v) in pos {
                let mut f = self.b.composite_extract(f32_ty, fc, c as u32);
                if c == 3 {
                    let one = self.b.const_f32(1.0);
                    f = self.b.emit_res(OP_F_DIV, f32_ty, &[one, f]);
                }
                let u = self.b.bitcast(u32_ty, f);
                self.write_vgpr_raw(v, u);
            }
            if let Some(v) = fixed {
                let mut xy = [0u32; 2];
                for (c, out) in xy.iter_mut().enumerate() {
                    let f = self.b.composite_extract(f32_ty, fc, c as u32);
                    let fl = self.b.glsl(f32_ty, GLSL_FLOOR, &[f]);
                    *out = self.b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[fl]);
                }
                let c16 = self.b.const_u32(16);
                let hi = self
                    .b
                    .emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[xy[1], c16]);
                let packed = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[xy[0], hi]);
                self.write_vgpr_raw(v, packed);
            }
        }
        if let Some(v) = self.ps_vgpr_wanted(plan.first[12]) {
            let bool_ty = self.b.ty_bool();
            let var = self.ps_builtin_input(bool_ty, BUILTIN_FRONT_FACING);
            let ff = self.b.load(bool_ty, var);
            let mask = self.opts.ps_baryc_cntl & FRONT_FACE_ALL_BITS != 0;
            let front = self.b.const_u32(if mask { u32::MAX } else { 1.0f32.to_bits() });
            let back = self.b.const_u32(if mask { 0 } else { (-1.0f32).to_bits() });
            let u = self.b.select(u32_ty, ff, front, back);
            self.write_vgpr_raw(v, u);
        }
        if let Some(v) = self.ps_vgpr_wanted(plan.first[13]) {
            self.b.add_capability(CAP_GEOMETRY);
            let i32_ty = self.b.ty_i32();
            let layer_var = self.ps_builtin_input(i32_ty, BUILTIN_LAYER);
            self.b.decorate(layer_var, DEC_FLAT, &[]);
            let layer = self.b.load(i32_ty, layer_var);
            let layer = self.b.bitcast(u32_ty, layer);
            let c0 = self.b.const_u32(0);
            let c4 = self.b.const_u32(4);
            let c8 = self.b.const_u32(8);
            let c13 = self.b.const_u32(13);
            let c16 = self.b.const_u32(16);
            let sid = if self.opts.ps_per_sample {
                self.b.add_capability(CAP_SAMPLE_RATE_SHADING);
                let sid_var = *sample_id_var.get_or_insert_with(|| {
                    let var = self.ps_builtin_input(i32_ty, BUILTIN_SAMPLE_ID);
                    self.b.decorate(var, DEC_FLAT, &[]);
                    var
                });
                let sid = self.b.load(i32_ty, sid_var);
                let sid = self.b.bitcast(u32_ty, sid);
                self.b
                    .emit_res(OP_BITFIELD_INSERT, u32_ty, &[c0, sid, c8, c4])
            } else {
                c0
            };
            let packed = self
                .b
                .emit_res(OP_BITFIELD_INSERT, u32_ty, &[sid, layer, c16, c13]);
            self.write_vgpr_raw(v, packed);
        }
        if let Some(v) = self.ps_vgpr_wanted(plan.first[14]) {
            let i32_ty = self.b.ty_i32();
            let arr_ty = self.b.ty_array(i32_ty, 1);
            let var = self.ps_builtin_input(arr_ty, BUILTIN_SAMPLE_MASK);
            let elem_ptr_ty = self.b.ty_ptr(SC_INPUT, i32_ty);
            let c0 = self.b.const_u32(0);
            let ptr = self.b.access_chain(elem_ptr_ty, var, &[c0]);
            let sm = self.b.load(i32_ty, ptr);
            let su = self.b.bitcast(u32_ty, sm);
            self.write_vgpr_raw(v, su);
        }
        self.ps_plan = plan;
        Ok(())
    }

    fn require_barycentrics(&mut self) {
        self.b.add_capability(CAP_FRAGMENT_BARYCENTRIC_KHR);
        self.b.add_extension("SPV_KHR_fragment_shader_barycentric");
    }

    fn ps_attr_var(&mut self, attr: u8) -> (u32, AttrMode) {
        let mode = self
            .ps_plan
            .modes
            .get(&attr)
            .copied()
            .unwrap_or(AttrMode::PerVertex);
        if let Some(&var) = self.ps_plan.inputs.get(&attr) {
            return (var, mode);
        }
        let vec4_ty = self.b.ty_vec4_f32();
        let ty = if mode == AttrMode::PerVertex {
            self.require_barycentrics();
            self.b.ty_array(vec4_ty, 3)
        } else {
            vec4_ty
        };
        let ptr_ty = self.b.ty_ptr(SC_INPUT, ty);
        let var = self.b.global_var(ptr_ty, SC_INPUT);
        let location = self.ps_plan.attr_location(&self.opts.ps_input_cntl, attr, mode);
        self.b.decorate(var, DEC_LOCATION, &[location]);
        match mode {
            AttrMode::Flat => self.b.decorate(var, DEC_FLAT, &[]),
            AttrMode::PerVertex => self.b.decorate(var, DEC_PER_VERTEX_KHR, &[]),
            AttrMode::PerPrimitive => {
                if self.opts.target.emulate_mesh {
                    self.b.decorate(var, DEC_FLAT, &[]);
                } else {
                    self.b.add_capability(CAP_MESH_SHADING_EXT);
                    self.b.add_extension("SPV_EXT_mesh_shader");
                    self.b.decorate(var, DEC_PER_PRIMITIVE_EXT, &[]);
                }
            }
            AttrMode::Interpolated(set) | AttrMode::Halves(set) | AttrMode::Split(set) => self.ps_interpolate_as(var, set),
        }
        self.b.add_interface_var(var);
        self.ps_plan.inputs.insert(attr, var);
        (var, mode)
    }

    fn ps_split_var(&mut self, attr: u8, key: u8, primary: u8) -> Result<u32, SpirvError> {
        if let Some(&v) = self.ps_plan.split_inputs.get(&(attr, key)) {
            return Ok(v);
        }
        let location = self.ps_plan.split_location(&self.opts.ps_input_cntl, attr, key, primary).ok_or_else(|| {
            SpirvError::Lowering(format!(
                "pixel shader input {attr}: a split read with no place given to the stage before"
            ))
        })?;
        let vec4_ty = self.b.ty_vec4_f32();
        let ptr_ty = self.b.ty_ptr(SC_INPUT, vec4_ty);
        let var = self.b.global_var(ptr_ty, SC_INPUT);
        self.b.decorate(var, DEC_LOCATION, &[location]);
        if key == FLAT_KEY {
            self.b.decorate(var, DEC_FLAT, &[]);
        } else {
            self.ps_interpolate_as(var, key);
        }
        self.b.add_interface_var(var);
        self.ps_plan.split_inputs.insert((attr, key), var);
        Ok(var)
    }

    fn ps_interpolate_as(&mut self, var: u32, set: u8) {
        if set >= 4 {
            self.b.decorate(var, DEC_NO_PERSPECTIVE, &[]);
        }
        match set % 4 {
            0 => {
                self.b.add_capability(CAP_SAMPLE_RATE_SHADING);
                self.b.decorate(var, DEC_SAMPLE, &[]);
            }
            2 => self.b.decorate(var, DEC_CENTROID, &[]),
            _ => {}
        }
    }

    fn ps_half(&mut self, attr: u8, chan: u8, high: bool, set: u8, primary: u8) -> Result<u32, SpirvError> {
        self.b.add_capability(CAP_STORAGE_INPUT_OUTPUT_16);
        let f16_ty = self.b.ty_f16();
        let vec4_ty = self.b.ty_vec(f16_ty, 4);
        let f32_ty = self.b.ty_f32();
        let var = match self.ps_plan.halves.get(&(attr, high, set)) {
            Some(&v) => v,
            None => {
                let Some([lo, hi]) = self.ps_plan.half_locations(&self.opts.ps_input_cntl, attr, set, primary) else {
                    return Err(SpirvError::Lowering(format!(
                        "pixel shader input {attr}: halves with no place given to the stage before"
                    )));
                };
                let ptr_ty = self.b.ty_ptr(SC_INPUT, vec4_ty);
                let v = self.b.global_var(ptr_ty, SC_INPUT);
                self.b.decorate(v, DEC_LOCATION, &[if high { hi } else { lo }]);
                self.ps_interpolate_as(v, set);
                self.b.add_interface_var(v);
                self.ps_plan.halves.insert((attr, high, set), v);
                v
            }
        };
        let v4 = self.b.load(vec4_ty, var);
        let h = self.b.composite_extract(f16_ty, v4, u32::from(chan & 3));
        Ok(self.b.emit_res(OP_F_CONVERT, f32_ty, &[h]))
    }

    fn ps_vertex_bits(&mut self, var: u32, vertex: u32, chan: u8) -> u32 {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let ptr_ty = self.b.ty_ptr(SC_INPUT, f32_ty);
        let v = self.b.const_u32(vertex);
        let c = self.b.const_u32(u32::from(chan & 3));
        let ptr = self.b.access_chain(ptr_ty, var, &[v, c]);
        let f = self.b.load(f32_ty, ptr);
        self.b.bitcast(u32_ty, f)
    }

    fn ps_vertex_f32(&mut self, var: u32, vertex: u32, chan: u8, half: Option<bool>) -> u32 {
        let f32_ty = self.b.ty_f32();
        let bits = self.ps_vertex_bits(var, vertex, chan);
        match half {
            None => self.b.bitcast(f32_ty, bits),
            Some(high) => {
                let vec2_ty = self.b.ty_vec2_f32();
                let pair = self.b.glsl(vec2_ty, GLSL_UNPACK_HALF_2X16, &[bits]);
                self.b.composite_extract(f32_ty, pair, u32::from(high))
            }
        }
    }

    fn ps_vertex_f16(&mut self, var: u32, vertex: u32, chan: u8, high: bool) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u16_ty = self.b.ty_u16();
        let f16_ty = self.b.ty_f16();
        let mut bits = self.ps_vertex_bits(var, vertex, chan);
        if high {
            let c16 = self.b.const_u32(16);
            bits = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, c16]);
        }
        let h = self.b.emit_res(OP_U_CONVERT, u16_ty, &[bits]);
        self.b.bitcast(f16_ty, h)
    }

    fn ps_delta(&mut self, var: u32, chan: u8, half: Option<bool>, vertex: u32) -> (u32, u32) {
        let f32_ty = self.b.ty_f32();
        match half {
            None => {
                let p0 = self.ps_vertex_f32(var, 0, chan, None);
                let pv = self.ps_vertex_f32(var, vertex, chan, None);
                (self.b.emit_res(OP_F_SUB, f32_ty, &[pv, p0]), p0)
            }
            Some(high) => {
                let f16_ty = self.b.ty_f16();
                let p0 = self.ps_vertex_f16(var, 0, chan, high);
                let pv = self.ps_vertex_f16(var, vertex, chan, high);
                let d = self.b.emit_res(OP_F_SUB, f16_ty, &[pv, p0]);
                (
                    self.b.emit_res(OP_F_CONVERT, f32_ty, &[d]),
                    self.b.emit_res(OP_F_CONVERT, f32_ty, &[p0]),
                )
            }
        }
    }

    fn ps_delta_fma(
        &mut self,
        var: u32,
        chan: u8,
        half: Option<bool>,
        vertex: u32,
        w: u32,
        base: u32,
    ) -> u32 {
        let f32_ty = self.b.ty_f32();
        let (d, p0) = self.ps_delta(var, chan, half, vertex);
        let base = if base == u32::MAX { p0 } else { base };
        self.b.glsl(f32_ty, GLSL_FMA, &[d, w, base])
    }

    pub(crate) fn lower_interp(
        &mut self,
        inst: &Instruction,
        name: &str,
        fields: &Fields,
    ) -> Result<(), SpirvError> {
        let unsupported = |what: &str| SpirvError::UnsupportedOpcode {
            offset: inst.offset,
            opcode: format!("{name} {what}"),
        };
        let (dst, attr, src, extra, valu) = match fields {
            Fields::Vintrp { dst, src, attr } => (*dst, *attr, *src, None, None),
            Fields::Valu(v) => (
                v.dst.ok_or_else(|| unsupported("without a destination"))?,
                *v.src
                    .first()
                    .ok_or_else(|| unsupported("without an attribute"))?,
                *v.src
                    .get(1)
                    .ok_or_else(|| unsupported("without a source"))?,
                v.src.get(2).copied(),
                Some(v),
            ),
            _ => return Err(unsupported("with an unknown encoding")),
        };
        let (Operand::Vector { reg: dst, .. }, Operand::Attr { index, chan, high }) = (dst, attr)
        else {
            return Err(unsupported("with unexpected operands"));
        };
        if let Some(v) = valu
            && (v.neg != 0 || v.abs != 0 || v.omod != 0)
        {
            return Err(unsupported("with source or output modifiers"));
        }
        let clamp = valu.is_some_and(|v| v.clamp);
        let dst_high = valu.is_some_and(|v| v.opsel >> 3 & 1 != 0);
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let f16_ty = self.b.ty_f16();
        let u16_ty = self.b.ty_u16();
        let read = self
            .ps_plan
            .read_at(inst.offset, index)
            .ok_or_else(|| unsupported("of a split input it does not read by a kept interpolation"))?;
        let (var, mode, primary) = match read {
            Read::Split { key, primary, mode } => (self.ps_split_var(index, key, primary)?, mode, 0),
            Read::Halves { set, primary } => (0, AttrMode::Halves(set), primary),
            Read::Attr(mode) => (self.ps_attr_var(index).0, mode, 0),
        };

        let clamp01 = |ctx: &mut Self, ty: u32, x: u32, zero: u32, one: u32| -> u32 {
            ctx.b.glsl(ty, GLSL_N_CLAMP, &[x, zero, one])
        };

        let result_f32 = match (name, mode) {
            ("v_interp_mov_f32", AttrMode::Flat | AttrMode::PerPrimitive) => {
                let vec4_ty = self.b.ty_vec4_f32();
                let v4 = self.b.load(vec4_ty, var);
                self.b.composite_extract(f32_ty, v4, u32::from(chan & 3))
            }
            ("v_interp_p1_f32" | "v_interp_p2_f32", AttrMode::Interpolated(_)) => {
                let vec4_ty = self.b.ty_vec4_f32();
                let v4 = self.b.load(vec4_ty, var);
                self.b.composite_extract(f32_ty, v4, u32::from(chan & 3))
            }
            ("v_interp_mov_f32", AttrMode::PerVertex) => match src {
                Operand::Const(2) => self.ps_vertex_f32(var, 0, chan, None),
                Operand::Const(p @ 0..=1) => self.ps_delta(var, chan, None, u32::from(p) + 1).0,
                _ => return Err(unsupported("with an unknown parameter")),
            },
            ("v_interp_p1_f32", AttrMode::PerVertex) => {
                let i = self.read_op_u32(&src);
                let i = self.flush_f32_input(i);
                let i = self.b.bitcast(f32_ty, i);
                self.ps_delta_fma(var, chan, None, 1, i, u32::MAX)
            }
            ("v_interp_p2_f32", AttrMode::PerVertex) => {
                let j = self.read_op_u32(&src);
                let j = self.flush_f32_input(j);
                let j = self.b.bitcast(f32_ty, j);
                let acc = self.read_vgpr(dst);
                let acc = self.flush_f32_input(acc);
                let acc = self.b.bitcast(f32_ty, acc);
                self.ps_delta_fma(var, chan, None, 2, j, acc)
            }
            ("v_interp_p1ll_f16", AttrMode::Halves(set)) => self.ps_half(index, chan, high, set, primary)?,
            ("v_interp_p1ll_f16", AttrMode::PerVertex) => {
                let i = self.read_op_u32(&src);
                let i = self.b.bitcast(f32_ty, i);
                self.ps_delta_fma(var, chan, Some(high), 1, i, u32::MAX)
            }
            ("v_interp_p2_f16", AttrMode::PerVertex | AttrMode::Halves(_)) => {
                let h = if let AttrMode::Halves(set) = mode {
                    let r = self.ps_half(index, chan, high, set, primary)?;
                    let h = self.b.emit_res(OP_F_CONVERT, f16_ty, &[r]);
                    if clamp {
                        let z = self.b.const_f16_bits(0);
                        let o = self.b.const_f16_bits(0x3c00);
                        clamp01(self, f16_ty, h, z, o)
                    } else {
                        h
                    }
                } else {
                    let j = self.read_op_u32(&src);
                    let j = self.b.bitcast(f32_ty, j);
                    let s2 = extra.ok_or_else(|| unsupported("without its accumulator"))?;
                    let acc = self.read_op_u32(&s2);
                    let acc = self.b.bitcast(f32_ty, acc);
                    let (d, _) = self.ps_delta(var, chan, Some(high), 2);
                    self.fma_to_half([d, j, acc], clamp)
                };
                let hu = self.b.bitcast(u16_ty, h);
                let lo = self.b.emit_res(OP_U_CONVERT, u32_ty, &[hu]);
                let old = self.read_vgpr(dst);
                let (keep, shift) = if dst_high {
                    (0x0000_ffffu32, 16u32)
                } else {
                    (0xffff_0000, 0)
                };
                let keep = self.b.const_u32(keep);
                let kept = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, keep]);
                let sh = self.b.const_u32(shift);
                let placed = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[lo, sh]);
                let packed = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[kept, placed]);
                self.write_vgpr(dst, packed);
                return Ok(());
            }
            _ => return Err(unsupported("in this attribute's interpolation mode")),
        };
        // An interpolated f32 is flushed before its clamp, as the console orders them.
        let mut r = result_f32;
        let mut bits = None;
        if self.flush_f32 && matches!(name, "v_interp_p1_f32" | "v_interp_p2_f32") {
            let u = self.b.bitcast(u32_ty, r);
            bits = Some(self.flush_f32_bits(u));
        }
        if let Some(u) = bits.filter(|_| clamp) {
            bits = Some(self.clamp_flushed_f32(u));
        } else if clamp {
            let z = self.b.const_f32(0.0);
            let o = self.b.const_f32(1.0);
            r = clamp01(self, f32_ty, r, z, o);
        }
        let u = match bits {
            Some(u) => u,
            None => self.b.bitcast(u32_ty, r),
        };
        self.write_vgpr(dst, u);
        Ok(())
    }
}
