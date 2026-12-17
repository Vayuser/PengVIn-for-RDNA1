use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::gfx10::{Encoding, Fields, Instruction, NULL, Operand, Valu};

use super::SpirvError;
use super::cfg::{BasicBlock, Cfg, Terminator, collect_sgpr_rw};
use super::lower::inline_const;

mod prefix;

const MERGED: u32 = u32::MAX;

const SPLIT: u32 = u32::MAX;

const NO_LANE: u32 = u32::MAX - 1;

const IMPLICIT: u32 = u32::MAX - 1;

const SHARED: u32 = u32::MAX - 2;

fn opaque(v: Val) -> Val {
    if v.tracked() { Val::Tainted(SHARED) } else { Val::Data }
}

const PER_LANE: u32 = 0x8000_0000;

const LANE_PAIRS: u32 = 0x4000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Floor {
    lowest: u32,
    highest: Option<u32>,
    pair: u32,
}

impl Floor {
    fn exact(at: u32, pair: u32) -> Self {
        Self { lowest: at, highest: Some(at), pair }
    }
}

fn paired(lo: Option<Floor>, hi: Option<u32>) -> Option<Floor> {
    lo.filter(|f| hi == Some(f.pair) && f.pair < NO_LANE)
}

fn most(v: Val) -> Option<u32> {
    match v {
        Val::Const(c) | Val::Upto(c) => Some(c),
        _ => None,
    }
}

fn reach(terms: &[Option<u64>], offset: i64) -> Option<u64> {
    let sum = terms.iter().try_fold(0u64, |a, &t| t.map(|t| a + t))?;
    Some((sum as i64 + offset).max(0) as u64)
}

thread_local! {
    static LANE_PAIRS_MADE: RefCell<HashMap<(u32, u32), u32>> = RefCell::new(HashMap::new());
}

fn lane_pair(pair: u32, lane: u32) -> u32 {
    LANE_PAIRS_MADE.with(|m| {
        let mut m = m.borrow_mut();
        let next = LANE_PAIRS + m.len() as u32;
        *m.entry((pair, lane)).or_insert(next)
    })
}

fn read_out(v: Val, lane: Option<u32>) -> Val {
    let out = |p: u32| match lane {
        _ if p & PER_LANE == 0 || p >= NO_LANE => p,
        Some(i) => lane_pair(p, i),
        None => NO_LANE,
    };
    match v {
        Val::Lo(r, x, f) => Val::Lo(r, x, f.map(|f| Floor { pair: out(f.pair), ..f })),
        Val::Hi(r, x, p) => Val::Hi(r, x, p.map(out)),
        v => v,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Link {
    before: u32,
    after: u32,
    exact: bool,
    sub: bool,
}

fn same<T: PartialEq>(a: Option<T>, b: Option<T>) -> Option<T> {
    if a == b { a } else { None }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Val {
    Undef,
    Const(u32),
    Data,
    Lo(u8, Option<u32>, Option<Floor>),
    Hi(u8, Option<u32>, Option<u32>),
    Carry(u8, Option<bool>, Option<Link>, u8),
    Mask(u32, bool, u8, bool),
    Packed(u8, bool),
    Tainted(u32),
    Upto(u32),
    Real(u32),
    Range(u32, u32),
    Scaled(u8, u32),
    Test(u32, u8),
}

const EITHER_WORD: u8 = 2;

fn range(lo: f32, hi: f32) -> Val {
    let zero = |x: f32| if x == 0.0 { 0.0f32 } else { x };
    Val::Range(zero(lo).to_bits(), zero(hi).to_bits())
}

fn floats(lo: u32, hi: u32) -> (f32, f32) {
    (f32::from_bits(lo), f32::from_bits(hi))
}

fn down(x: f64) -> f32 {
    let y = x as f32;
    if f64::from(y) > x { y.next_down() } else { y }
}

fn up(x: f64) -> f32 {
    let y = x as f32;
    if f64::from(y) < x { y.next_up() } else { y }
}

/// `x` moved outward (`dir` = -1 or 1) past what an f32 operation on operands of `size` can
/// round, and past denormals flushed to zero.
fn slack(x: f64, size: f64, dir: f64) -> f64 {
    let most = size * f64::from(f32::EPSILON) * 8.0 + 4.0 * f64::from(f32::MIN_POSITIVE);
    if x.is_finite() { x + dir * most } else { x }
}

fn loose(x: f64, dir: f64) -> f64 {
    slack(x, x.abs(), dir)
}

fn inline_word64(c: u8, k: u8) -> Option<u32> {
    let float = |f: f64| f.to_bits();
    let x = match c {
        128..=192 => u64::from(c) - 128,
        193..=208 => (192 - i64::from(c)) as u64,
        240 => float(0.5),
        241 => float(-0.5),
        242 => float(1.0),
        243 => float(-1.0),
        244 => float(2.0),
        245 => float(-2.0),
        246 => float(4.0),
        247 => float(-4.0),
        248 => 0x3FC4_5F30_6DC9_C882,
        _ => return None,
    };
    Some((x >> (32 * u32::from(k & 1))) as u32)
}

fn width(c: u32) -> u8 {
    (32 - c.leading_zeros()) as u8
}

impl Val {
    fn join(self, o: Self) -> Self {
        match (self, o) {
            (Self::Undef, x) | (x, Self::Undef) => x,
            (a, b) if a == b => a,
            (Self::Upto(a) | Self::Const(a), Self::Upto(b) | Self::Const(b)) => Self::upto(u64::from(a.max(b))),
            (Self::Upto(_), x) | (x, Self::Upto(_)) => Self::Data.join(x),
            (Self::Real(_), x) | (x, Self::Real(_)) => Self::Data.join(x),
            (Self::Range(a, b), Self::Range(c, d)) => {
                let ((a, b), (c, d)) = (floats(a, b), floats(c, d));
                range(a.min(c), b.max(d))
            }
            (Self::Range(..) | Self::Scaled(..) | Self::Test(..), x)
            | (x, Self::Range(..) | Self::Scaled(..) | Self::Test(..)) => Self::Data.join(x),
            (Self::Const(_) | Self::Data, Self::Const(_) | Self::Data) => Self::Data,
            (Self::Lo(a, x, f), Self::Lo(b, y, g)) if a == b => {
                let floor = f.zip(g).map(|(f, g)| Floor {
                    lowest: f.lowest.min(g.lowest),
                    highest: f.highest.zip(g.highest).map(|(a, b)| a.max(b)),
                    pair: if f.pair == g.pair { f.pair } else { SPLIT },
                });
                Self::Lo(a, same(x, y), floor)
            }
            (Self::Hi(a, x, f), Self::Hi(b, y, g)) if a == b => {
                let pair = if f.is_some() && g.is_some() && f != g { Some(SPLIT) } else { same(f, g) };
                Self::Hi(a, same(x, y), pair)
            }
            (Self::Carry(a, x, f, w), Self::Carry(b, y, g, v)) if a == b && w == v => {
                Self::Carry(a, same(x, y), same(f, g), w)
            }
            (Self::Carry(a, ..), Self::Carry(b, ..)) if a == b => Self::Carry(a, None, None, EITHER_WORD),
            (Self::Carry(r, _, _, w), Self::Const(_) | Self::Data)
            | (Self::Const(_) | Self::Data, Self::Carry(r, _, _, w)) => Self::Carry(r, None, None, w),
            (Self::Mask(a, x, w, l), Self::Mask(b, y, v, k)) if a == b && w == v => Self::Mask(a, x && y, w, l && k),
            (Self::Mask(a, _, w, _), Self::Mask(b, _, v, _)) if w == v => Self::Mask(common(a, b), false, w, false),
            (Self::Mask(..), Self::Mask(..) | Self::Const(_) | Self::Data)
            | (Self::Const(_) | Self::Data, Self::Mask(..)) => Self::Data,
            (Self::Tainted(a), Self::Tainted(b)) => Self::Tainted(a.min(b)),
            (Self::Tainted(a), _) | (_, Self::Tainted(a)) => Self::Tainted(a),
            _ => Self::Tainted(MERGED),
        }
    }

    fn tracked(self) -> bool {
        matches!(
            self,
            Self::Lo(..) | Self::Hi(..) | Self::Carry(..) | Self::Packed(..) | Self::Tainted(_)
        )
    }

    fn derived(self, at: u32, o: Self) -> Self {
        match (self, o) {
            (Self::Tainted(a), Self::Tainted(b)) => Self::Tainted(a.min(b)),
            (Self::Tainted(a), _) | (_, Self::Tainted(a)) => Self::Tainted(a),
            (a, b) if a.tracked() || b.tracked() => Self::Tainted(at),
            _ => Self::Data,
        }
    }

    fn decided(self, at: u32, by: Self) -> Self {
        if by.tracked() { self.derived(at, by) } else { self }
    }

    fn below(n: u8) -> Self {
        if n < 32 { Self::Upto((1u32 << n) - 1) } else { Self::Data }
    }

    fn upto(m: u64) -> Self {
        if m < 1 << 31 { Self::Upto(m as u32) } else { Self::Data }
    }

    fn bits(self) -> u8 {
        match self {
            Self::Const(c) | Self::Upto(c) => width(c),
            _ => 32,
        }
    }

    fn known(self) -> Option<u64> {
        match self {
            Self::Const(c) | Self::Lo(_, Some(c), _) | Self::Hi(_, Some(c), _) => Some(u64::from(c)),
            Self::Carry(_, Some(b), ..) => Some(u64::from(b)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Lanes {
    levels: Vec<Val>,
    at: BTreeMap<u8, Vec<Val>>,
}

fn joined(levels: &[Val]) -> Val {
    levels.iter().fold(Val::Undef, |a, &v| a.join(v))
}

fn refold(levels: &mut Vec<Val>, keep: usize, depth: usize) {
    let folded = joined(&levels[keep.min(levels.len())..]);
    levels.truncate(keep);
    levels.resize(depth, folded);
}

impl Lanes {
    fn data(depth: usize) -> Self {
        Self {
            levels: vec![Val::Data; depth],
            at: BTreeMap::new(),
        }
    }

    fn rest(&self) -> Val {
        joined(&self.levels)
    }

    fn lane_levels(&self, lane: u8) -> &[Val] {
        self.at.get(&lane).map_or(&self.levels, Vec::as_slice)
    }

    fn lane(&self, lane: u8) -> Val {
        joined(self.lane_levels(lane))
    }

    fn any(&self) -> Val {
        self.at.values().fold(self.rest(), |a, v| a.join(joined(v)))
    }

    fn masked(&self) -> Val {
        let current = self.levels.last().copied().unwrap_or(Val::Data);
        self.at.values().fold(current, |a, v| a.join(v.last().copied().unwrap_or(Val::Data)))
    }

    fn write(&mut self, v: Val) {
        if self.levels.len() == 1 {
            self.levels[0] = v;
            self.at.clear();
            return;
        }
        for levels in std::iter::once(&mut self.levels).chain(self.at.values_mut()) {
            if let Some(last) = levels.last_mut() {
                *last = v;
            }
        }
        self.normalize();
    }

    fn write_lane(&mut self, lane: Option<u8>, v: Val) {
        match lane {
            Some(i) => {
                self.at.insert(i, vec![v; self.levels.len()]);
            }
            None => {
                for x in self.levels.iter_mut().chain(self.at.values_mut().flatten()) {
                    *x = x.join(v);
                }
            }
        }
        self.normalize();
    }

    fn retarget(&mut self, keep: usize, depth: usize) {
        for levels in std::iter::once(&mut self.levels).chain(self.at.values_mut()) {
            refold(levels, keep, depth);
        }
        self.normalize();
    }

    fn swap_last(&mut self) {
        for levels in std::iter::once(&mut self.levels).chain(self.at.values_mut()) {
            if let [.., a, b] = levels.as_mut_slice() {
                std::mem::swap(a, b);
            }
        }
    }

    fn normalize(&mut self) {
        let levels = &self.levels;
        self.at.retain(|_, v| v != levels);
    }

    fn join(&self, o: &Self) -> Self {
        let both = |a: &[Val], b: &[Val]| a.iter().zip(b).map(|(&x, &y)| x.join(y)).collect::<Vec<Val>>();
        let mut out = Self {
            levels: both(&self.levels, &o.levels),
            at: BTreeMap::new(),
        };
        for &l in self.at.keys().chain(o.at.keys()) {
            out.at.insert(l, both(self.lane_levels(l), o.lane_levels(l)));
        }
        out.normalize();
        out
    }

    fn is_data(&self) -> bool {
        self.levels.iter().all(|&v| v == Val::Data) && self.at.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct State {
    s: [Val; 128],
    scc: Val,
    v: BTreeMap<u8, Lanes>,
    exec: u32,
    depth: usize,
    shared_from: u16,
    wave64: bool,
    live: bool,
    exec_from: Val,
    wide: bool,
}

impl State {
    fn join_same(&mut self, o: &Self) -> bool {
        let mut changed = false;
        for (a, &b) in self.s.iter_mut().zip(o.s.iter()) {
            let j = a.join(b);
            changed |= j != *a;
            *a = j;
        }
        let scc = self.scc.join(o.scc);
        changed |= scc != self.scc;
        self.scc = scc;
        let live = self.live && o.live;
        changed |= live != self.live;
        self.live = live;
        let data = Lanes::data(self.depth);
        let regs: Vec<u8> = self.v.keys().chain(o.v.keys()).copied().collect();
        for r in regs {
            let a = self.v.get(&r).unwrap_or(&data);
            let j = a.join(o.v.get(&r).unwrap_or(&data));
            if &j != a {
                changed = true;
                if j.is_data() {
                    self.v.remove(&r);
                } else {
                    self.v.insert(r, j);
                }
            }
        }
        changed
    }

    fn widen_floors(&mut self, old: &Self) {
        fn widen(old: Val, new: Val) -> Val {
            match (old, new) {
                (Val::Upto(a) | Val::Const(a), Val::Upto(b)) if b > a => Val::below(width(b)),
                (Val::Lo(_, _, Some(f)), Val::Lo(r, x, Some(g))) if g.lowest < f.lowest => Val::Lo(r, x, None),
                (Val::Lo(_, _, Some(f)), Val::Lo(r, x, Some(g))) if g.highest > f.highest || f.highest.is_none() => {
                    Val::Lo(r, x, Some(Floor { highest: None, ..g }))
                }
                (Val::Range(a, b), Val::Range(c, d)) => {
                    let ((a, b), (c, d)) = (floats(a, b), floats(c, d));
                    if c < a || d > b { Val::Data } else { new }
                }
                _ => new,
            }
        }
        for (a, &b) in self.s.iter_mut().zip(old.s.iter()) {
            *a = widen(b, *a);
        }
        for (r, lanes) in self.v.iter_mut() {
            let Some(before) = old.v.get(r) else {
                continue;
            };
            if lanes.levels.len() == before.levels.len() {
                for (a, &b) in lanes.levels.iter_mut().zip(&before.levels) {
                    *a = widen(b, *a);
                }
            }
            for (l, a) in lanes.at.iter_mut() {
                let (old, n) = (before.lane_levels(*l), a.len());
                for (d, x) in a.iter_mut().enumerate() {
                    let b = if old.len() == n { old[d] } else { before.lane(*l) };
                    *x = widen(b, *x);
                }
            }
        }
    }

    fn sgpr(&self, code: u8) -> Val {
        match code {
            NULL => Val::Const(0),
            127 if !self.wave64 => Val::Const(0),
            126 | 127 if self.wide => Val::Mask(intern(vec![0]), true, code - 126, true),
            126 | 127 => Val::Mask(self.exec, true, code - 126, self.live),
            c if c > 127 => Val::Data,
            c => self.s[c as usize],
        }
    }

    fn set_sgpr(&mut self, code: u8, v: Val) {
        if code != NULL && code < 126 {
            self.s[code as usize] = if matches!(v, Val::Scaled(..)) { Val::Data } else { v };
        } else if (code == 126 || code == 127 && self.wave64) && v.tracked() && !self.exec_from.tracked() {
            self.exec_from = v;
        }
    }

    fn bound(&mut self, r: u8, most: u32) {
        match self.sgpr(r) {
            Val::Data => self.set_sgpr(r, Val::upto(u64::from(most))),
            Val::Upto(current) => self.set_sgpr(r, Val::Upto(current.min(most))),
            _ => {}
        }
    }

    fn lanes_on(&self, reg: u8) -> Val {
        let l = self.vgpr(reg);
        if self.wide { l.any() } else { l.masked() }
    }

    fn vgpr(&self, reg: u8) -> Lanes {
        self.v
            .get(&reg)
            .cloned()
            .unwrap_or_else(|| Lanes::data(self.depth))
    }

    fn put_vgpr(&mut self, reg: u8, lanes: Lanes) {
        self.unlink(reg, true);
        self.store(reg, lanes);
    }

    fn store(&mut self, reg: u8, mut lanes: Lanes) {
        let shared = u16::from(reg) >= self.shared_from;
        for x in lanes.levels.iter_mut().chain(lanes.at.values_mut().flatten()) {
            if shared {
                *x = opaque(*x);
            } else if matches!(*x, Val::Test(..)) || matches!(*x, Val::Scaled(s, _) if s == reg) {
                *x = Val::Data;
            }
        }
        lanes.normalize();
        if lanes.is_data() {
            self.v.remove(&reg);
        } else {
            self.v.insert(reg, lanes);
        }
    }

    /// A write to `reg` ends what was known from its old value: the compares on it, and the
    /// registers known as a multiple of it. A plain write changes only the current lanes.
    fn unlink(&mut self, reg: u8, everywhere: bool) {
        for s in &mut self.s {
            if let Val::Test(id, _) = *s
                && test(id).as_chunks::<3>().0.iter().any(|p| p[0] == u32::from(reg))
            {
                *s = Val::Data;
            }
        }
        for l in self.v.values_mut() {
            for levels in std::iter::once(&mut l.levels).chain(l.at.values_mut()) {
                let n = levels.len();
                for (d, x) in levels.iter_mut().enumerate() {
                    if matches!(*x, Val::Scaled(s, _) if s == reg) && (everywhere || d + 1 == n) {
                        *x = Val::Data;
                    }
                }
            }
            l.normalize();
        }
        self.v.retain(|_, l| !l.is_data());
    }

    fn write_vgpr(&mut self, reg: u8, v: Val) {
        self.unlink(reg, self.wide || u16::from(reg) >= self.shared_from);
        if v == Val::Data && !self.v.contains_key(&reg) {
            return;
        }
        let mut l = self.vgpr(reg);
        if u16::from(reg) >= self.shared_from {
            l.write(v);
            l.write_lane(None, v);
        } else if self.wide {
            l.levels.fill(v);
            l.at.clear();
        } else {
            l.write(v);
        }
        self.store(reg, l);
    }

    fn retarget(&mut self, exec: u32, keep: usize, depth: usize) {
        for l in self.v.values_mut() {
            l.retarget(keep, depth);
        }
        self.v.retain(|_, l| !l.is_data());
        self.exec = exec;
        self.depth = depth;
    }
}

#[derive(Debug, Default)]
pub(crate) struct CodeReads {
    sites: HashSet<usize>,
    pub base: usize,
    pub words: Vec<u32>,
}

impl CodeReads {
    pub fn reads(&self, offset: usize) -> bool {
        self.sites.contains(&offset)
    }
}

const KEEPS_SCC: &[&str] = &[
    "s_mov",
    "s_cmov",
    "s_cselect",
    "s_getpc",
    "s_setpc",
    "s_swappc",
    "s_brev",
    "s_ff0",
    "s_ff1",
    "s_flbit",
    "s_sext",
    "s_bitset",
    "s_movrel",
    "s_bfm",
    "s_mul_i32",
    "s_mul_hi",
    "s_pack",
    "s_mulk",
    "s_getreg",
    "s_setreg",
    "s_bitreplicate",
    "s_version",
    "s_waitcnt",
    "s_subvector",
    "s_set_gpr_idx",
    "s_call",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sum {
    Add,
    Sub,
    SubRev,
}

#[derive(Debug, Clone, Copy)]
struct Swap {
    step: u8,
    x: u8,
    y: u8,
    dwords: u8,
    first: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Root {
    ProgramCounter,
    Shifted { sgpr: u8, shift: u8 },
    Split { lo: u8, hi: u8, shift: u8, bits: u8 },
    Launch { sgpr: u8, shift: u8 },
}

impl Root {
    fn writable(self) -> bool {
        !matches!(self, Root::ProgramCounter)
    }

    fn stores_addresses(self) -> bool {
        matches!(self, Root::Launch { .. })
    }

    fn widened(self, lo: Val, hi: Val, by: Val, r: u8) -> bool {
        let Val::Const(by) = by else {
            return false;
        };
        match self {
            Root::Shifted { shift, .. } | Root::Launch { shift, .. } => {
                by == u32::from(shift) && lo == Val::Packed(r, false) && hi == Val::Const(0)
            }
            Root::Split { shift, .. } => {
                by == u32::from(shift) && lo == Val::Packed(r, false) && hi == Val::Packed(r, true)
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Site {
    pub root: u8,
    pub lowest: usize,
}

struct ExecRead {
    masks: Vec<Option<(u32, bool, bool)>>,
    all_ones: bool,
    from: Val,
    test: Option<u32>,
}

impl Default for ExecRead {
    fn default() -> Self {
        Self { masks: Vec::new(), all_ones: false, from: Val::Data, test: None }
    }
}

struct Analysis<'a> {
    code: &'a [u8],
    wave64: bool,
    shared_from: u16,
    roots: Vec<(Root, Option<usize>)>,
    record: bool,
    sites: HashMap<usize, Site>,
    names: HashMap<u32, &'static str>,
    swaps: HashMap<usize, Swap>,
    swapped: HashMap<usize, Vec<Val>>,
    counters: HashMap<usize, Vec<(u8, u32)>>,
    first_lanes: HashMap<usize, u32>,
}

#[derive(Default)]
struct Chains {
    list: Vec<Vec<u32>>,
    ids: HashMap<Vec<u32>, u32>,
}

impl Chains {
    fn id(&mut self, chain: Vec<u32>) -> u32 {
        if let Some(&id) = self.ids.get(&chain) {
            return id;
        }
        let id = self.list.len() as u32;
        self.list.push(chain.clone());
        self.ids.insert(chain, id);
        id
    }
}

thread_local! {
    static CHAINS: RefCell<Chains> = RefCell::new(Chains::default());
    static TESTS: RefCell<Chains> = RefCell::new(Chains::default());
    static LIMITS: RefCell<Vec<Option<usize>>> = const { RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    static CEILINGS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

fn within_root(r: u8, x: u32) -> bool {
    LIMITS.with(|l| l.borrow().get(usize::from(r)).copied().flatten().is_some_and(|l| (x as usize) < l))
}

fn intern(chain: Vec<u32>) -> u32 {
    CHAINS.with(|c| c.borrow_mut().id(chain))
}

/// A float compare's lanes: (VGPR, lowest, highest) triples, each a range its register was in,
/// never a NaN, in every lane whose bit is set.
fn tested(triples: &[u32]) -> u32 {
    let mut t: Vec<[u32; 3]> = triples.as_chunks::<3>().0.to_vec();
    t.sort_unstable();
    t.dedup();
    TESTS.with(|c| c.borrow_mut().id(t.concat()))
}

fn test(id: u32) -> Vec<u32> {
    TESTS.with(|c| c.borrow().list[id as usize].clone())
}

fn both(a: u32, b: u32) -> u32 {
    tested(&[test(a), test(b)].concat())
}

fn chain(id: u32) -> Vec<u32> {
    CHAINS.with(|c| c.borrow().list[id as usize].clone())
}

fn extends(ancestor: u32, of: u32) -> bool {
    chain(of).starts_with(&chain(ancestor))
}

fn common(a: u32, b: u32) -> u32 {
    let (x, y) = (chain(a), chain(b));
    let n = x.iter().zip(&y).take_while(|(p, q)| p == q).count().max(1);
    intern(x[..n].to_vec())
}

fn xor_operands(inst: &Instruction, wave64: bool) -> Option<(u8, u8, u8)> {
    if !matches!(inst.name(), Some("s_xor_b32" | "s_xor_b64")) {
        return None;
    }
    let Fields::Sop {
        dst: Some(Operand::Scalar { code: d, dwords }),
        src,
        ..
    } = inst.fields(wave64)
    else {
        return None;
    };
    let regs: Vec<u8> = src
        .iter()
        .filter_map(|o| match *o {
            Operand::Scalar { code, dwords: n } if n == dwords && code + n <= NULL => Some(code),
            _ => None,
        })
        .collect();
    if regs.len() != 2 || d + dwords > NULL {
        return None;
    }
    let other = if regs[0] == d {
        regs[1]
    } else if regs[1] == d {
        regs[0]
    } else {
        return None;
    };
    (d.abs_diff(other) >= dwords).then_some((d, other, dwords))
}

// In wave32 the interpreter and the lowering both take v_readfirstlane's lane from EXEC_LO alone,
// so the reads of a run of them in one block read one lane: each is given the run's first offset,
// past the 64 lanes a v_readlane can name. A read into EXEC_LO moves the lane, so it ends the run.
fn first_lane_runs(cfg: &Cfg, wave64: bool) -> HashMap<usize, u32> {
    let mut out = HashMap::new();
    if wave64 {
        return out;
    }
    for blk in &cfg.blocks {
        let mut run = None;
        for i in &blk.insts {
            if i.name() != Some("v_readfirstlane_b32") {
                run = None;
                continue;
            }
            let first = *run.get_or_insert(64 + i.offset as u32);
            out.insert(i.offset, first);
            if let Fields::Valu(v) = i.fields(false)
                && v.dst == Some(Operand::Scalar { code: 126, dwords: 1 })
            {
                run = None;
            }
        }
    }
    out
}

fn find_swaps(cfg: &Cfg, wave64: bool) -> HashMap<usize, Swap> {
    let mut out = HashMap::new();
    for blk in &cfg.blocks {
        let insts = &blk.insts;
        let writes: Vec<[bool; 128]> = insts
            .iter()
            .map(|i| {
                let mut r = [false; 128];
                let mut w = [false; 128];
                collect_sgpr_rw(&i.fields(wave64), i.name().unwrap_or(""), &mut r, &mut w);
                w
            })
            .collect();
        let touches = |at: usize, x: u8, y: u8, n: u8| {
            (0..n).any(|k| writes[at][usize::from(x + k)] || writes[at][usize::from(y + k)])
        };
        let next = |from: usize, x: u8, y: u8, n: u8| (from + 1..insts.len()).find(|&k| touches(k, x, y, n));
        for i in 0..insts.len() {
            let Some((x, y, n)) = xor_operands(&insts[i], wave64) else {
                continue;
            };
            let Some(j) = next(i, x, y, n) else {
                continue;
            };
            if xor_operands(&insts[j], wave64) != Some((y, x, n)) {
                continue;
            }
            let Some(k) = next(j, x, y, n) else {
                continue;
            };
            if xor_operands(&insts[k], wave64) != Some((x, y, n)) {
                continue;
            }
            let first = insts[i].offset;
            for (step, at) in [(1u8, i), (2, j), (3, k)] {
                out.insert(insts[at].offset, Swap { step, x, y, dwords: n, first });
            }
        }
    }
    out
}

pub(crate) fn analyze_with(
    cfg: &Cfg,
    code: &[u8],
    wave64: bool,
    full: bool,
    shared_from: u16,
    thread_ids: &[u32],
    extra: &[(Root, Option<usize>)],
) -> Result<(CodeReads, Vec<(usize, u8)>), SpirvError> {
    let uses_pc = cfg.blocks.iter().any(|b| {
        matches!(b.term, Terminator::Call { .. })
            || b.insts
                .iter()
                .any(|i| matches!(i.name(), Some("s_getpc_b64" | "s_swappc_b64")))
    });
    if !uses_pc && extra.is_empty() {
        return Ok((CodeReads::default(), Vec::new()));
    }
    let mut roots = Vec::with_capacity(1 + extra.len());
    if uses_pc {
        roots.push((Root::ProgramCounter, Some(code.len())));
    }
    let first = roots.len();
    roots.extend_from_slice(extra);
    let mut sites = track(cfg, code, wave64, full, shared_from, thread_ids, &roots)?;
    let others: Vec<(usize, u8)> = sites
        .iter()
        .filter(|(_, s)| usize::from(s.root) >= first)
        .map(|(&at, s)| (at, s.root - first as u8))
        .collect();
    sites.retain(|_, s| usize::from(s.root) < first);
    let Some(lowest) = sites.values().map(|s| s.lowest).min() else {
        return Ok((CodeReads::default(), others));
    };
    let base = lowest & !3;
    let words = code[base..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    Ok((
        CodeReads {
            sites: sites.into_keys().collect(),
            base,
            words,
        },
        others,
    ))
}

fn scalar(op: Operand) -> Option<u8> {
    match op {
        Operand::Scalar { code, dwords: 1 } if code < 106 => Some(code),
        _ => None,
    }
}

fn constant(op: Operand) -> Option<u32> {
    match op {
        Operand::Const(c) => inline_const(c),
        Operand::Literal(x) => Some(x),
        _ => None,
    }
}

type Affine = Option<(u8, u32)>;

fn counter_bounds(cfg: &Cfg, code: &[u8], wave64: bool) -> HashMap<usize, Vec<(u8, u32)>> {
    let n = cfg.blocks.len();
    let mut preds = vec![Vec::new(); n];
    for b in 0..n {
        for s in cfg.successors(b) {
            if s < n {
                preds[s].push(b);
            }
        }
    }
    let mut out: HashMap<usize, Vec<(u8, u32)>> = HashMap::new();
    for latch in 0..n {
        let Terminator::Branch { cond_op: "s_cbranch_scc0", taken: head, not_taken } = cfg.blocks[latch].term else {
            continue;
        };
        if head < n && cfg.blocks[head].offset <= cfg.blocks[latch].offset {
            let r = counter_loop(cfg, code, &preds, head, latch, wave64);
            for (at, bounds) in r.unwrap_or_default() {
                out.entry(at).or_default().extend(bounds);
            }
        }
    }
    out
}

/// Each block of a loop with the registers it steps and their steps.
type Counters = Vec<(usize, Vec<(u8, u32)>)>;

fn counter_loop(
    cfg: &Cfg,
    code: &[u8],
    preds: &[Vec<usize>],
    head: usize,
    latch: usize,
    wave64: bool,
) -> Option<Counters> {
    let (first, last) = (cfg.blocks[head].offset, cfg.blocks[latch].offset);
    let mut body: Vec<usize> = (0..cfg.blocks.len())
        .filter(|&b| (first..=last).contains(&cfg.blocks[b].offset))
        .collect();
    body.sort_by_key(|&b| cfg.blocks[b].offset);
    let inside = |b: usize| body.contains(&b);
    let returns_into = |b: usize| {
        cfg.blocks
            .iter()
            .any(|x| matches!(x.term, Terminator::Call { ret_block, .. } if ret_block == b))
    };
    if body.iter().any(|&b| b == 0 || returns_into(b)) {
        return None;
    }
    let mut entry = None;
    let mut entry_target = head;
    for &b in &body {
        for &p in &preds[b] {
            let back = cfg.blocks[p].offset >= cfg.blocks[b].offset;
            if !inside(p) {
                if entry.replace(p).is_some() {
                    return None;
                }
                entry_target = b;
            } else if back && b == head && p != latch {
                return None;
            }
        }
        let calls = matches!(cfg.blocks[b].term, Terminator::Call { .. } | Terminator::IndirectJump { .. });
        // Scalar relative moves can write any SGPR by index, so they
        // disqualify the loop. Vector relative moves (v_movrel*)
        // write VGPRs only and cannot touch the SGPR counter/alias
        // state this analysis tracks (VGPR->SGPR transfers are plain
        // readlane/readfirstlane writes the affine walk nulls), so
        // they no longer disqualify (bloom PS latch has v_movreld).
        let relative = cfg.blocks[b].insts.iter().any(|i| {
            matches!(i.name(), Some(n) if n.starts_with("s_movrel") || n.starts_with("s_set_gpr_idx"))
        });
        if calls || relative {
            return None;
        }
    }
    let entry = entry?;
    let constant = |op: Option<&Operand>| op.copied().and_then(constant);
    let scalar = |op: Option<&Operand>| op.copied().and_then(scalar);
    // The compare the back edge reads: the latch's last instruction that may write SCC. Vector
    // instructions, scalar memory loads and the scalar ops of KEEPS_SCC leave it; any other scalar
    // instruction is taken as the writer, so an unknown one ends the search and is refused below.
    let compare = cfg.blocks[latch].insts.iter().rev().find(|i| {
        let n = i.name().unwrap_or("");
        let keeps = !n.starts_with("s_")
            || n == "s_nop"
            || n.starts_with("s_waitcnt")
            || n.starts_with("s_load")
            || n.starts_with("s_buffer_load")
            || n.starts_with("s_inst_prefetch")
            || n.starts_with("s_cbranch")
            || n == "s_branch"
            || KEEPS_SCC.iter().any(|p| n.starts_with(p));
        !keeps
    })?;
    let Fields::Sop { src, .. } = compare.fields(wave64) else {
        return None;
    };
    if compare.name() != Some("s_cmp_eq_u32") {
        return None;
    }
    let counter = scalar(src.first())?;
    let mut limit_reg_bound: Option<(u8, u32)> = None;
    let end = if let Some(k) = constant(src.get(1)) {
        k
    } else if let Some(lreg) = scalar(src.get(1)) {
        // Check that lreg is loop-invariant in body.
        let writes_lreg = |i: &&Instruction| {
            let (mut read, mut write) = ([false; 128], [false; 128]);
            collect_sgpr_rw(&i.fields(wave64), i.name().unwrap_or(""), &mut read, &mut write);
            write[usize::from(lreg)]
        };
        if body.iter().any(|&b| cfg.blocks[b].insts.iter().any(|i| writes_lreg(&i))) {
            return None;
        }
        // Walk back from entry to find s_min_u32 lreg, _, K and a guard skipping lreg == 0.
        let mut cur = entry;
        let mut seen = vec![entry];
        let mut max_k: Option<u32> = None;
        let mut nonzero_guarded = false;
        loop {
            if let Terminator::Branch { cond_op: "s_cbranch_scc1", not_taken, .. } = cfg.blocks[cur].term {
                if seen.contains(&not_taken) || not_taken == entry_target {
                    if let Some(cmp) = cfg.blocks[cur].insts.iter().rev().find(|i| i.name() == Some("s_cmp_eq_u32")) {
                        if let Fields::Sop { src: csrc, .. } = cmp.fields(wave64) {
                            if (scalar(csrc.first()) == Some(lreg) && constant(csrc.get(1)) == Some(0))
                                || (scalar(csrc.get(1)) == Some(lreg) && constant(csrc.first()) == Some(0))
                            {
                                nonzero_guarded = true;
                            }
                        }
                    }
                }
            }
            if let Some(w) = cfg.blocks[cur].insts.iter().rev().find(writes_lreg) {
                if w.name() == Some("s_min_u32") {
                    if let Fields::Sop { src: msrc, .. } = w.fields(wave64) {
                        max_k = constant(msrc.first()).or_else(|| constant(msrc.get(1)));
                    }
                }
                break;
            }
            if cur == 0 {
                break;
            }
            let [p] = preds[cur][..] else { break };
            if inside(p) || seen.contains(&p) || returns_into(cur) {
                break;
            }
            seen.push(p);
            cur = p;
        }
        let k = max_k.filter(|&k| k > 0 && nonzero_guarded)?;
        limit_reg_bound = Some((lreg, k));
        k
    } else {
        return None;
    };
    // The counter's value on entry: its last write before the loop, looked for in the entry block
    // and then back through blocks with exactly one predecessor, so every path into the loop runs it.
    let writes_counter = |i: &&Instruction| {
        let (mut read, mut write) = ([false; 128], [false; 128]);
        collect_sgpr_rw(&i.fields(wave64), i.name().unwrap_or(""), &mut read, &mut write);
        write[usize::from(counter)]
    };
    // The counter the back edge compared must be the one the loop carries back: nothing after the
    // compare may write it.
    let after = cfg.blocks[latch].insts.iter().skip_while(|i| i.offset != compare.offset).skip(1);
    if after.clone().any(|i| writes_counter(&i)) {
        return None;
    }
    let entry_const = |reg: u8| -> Option<u32> {
        let writes_reg = |i: &&Instruction| {
            let (mut read, mut write) = ([false; 128], [false; 128]);
            collect_sgpr_rw(&i.fields(wave64), i.name().unwrap_or(""), &mut read, &mut write);
            write[usize::from(reg)]
        };
        let mut from = entry;
        let mut walked = vec![entry];
        let set = loop {
            if let Some(i) = cfg.blocks[from].insts.iter().rev().find(writes_reg) {
                break i;
            }
            if from == 0 {
                return None;
            }
            let [p] = preds[from][..] else {
                return None;
            };
            if inside(p) || walked.contains(&p) || returns_into(from) {
                return None;
            }
            walked.push(p);
            from = p;
        };
        if set.name() != Some("s_mov_b32") {
            return None;
        }
        let Fields::Sop { src: init, .. } = set.fields(wave64) else {
            return None;
        };
        constant(init.first())
    };
    let mut alias_step: Option<u32> = None;
    let mut alias_reg: Option<u8> = None;
    let start = match entry_const(counter) {
        Some(s) => s,
        None => {
            // Shuffled counter (bloom PS filters): the compared reg's
            // entry write is not a const mov, but its first compared
            // value is alias+step where alias has a const entry and
            // the body is exactly alias := counter (once, before the
            // step) and counter := alias + step (once), with the
            // first-entry target past the mov. Any other write to
            // either reg disqualifies; reg-bound ends are excluded.
            if limit_reg_bound.is_some() {
                return None;
            }
            let writes_reg = |i: &Instruction, reg: u8| {
                let (mut read, mut write) = ([false; 128], [false; 128]);
                collect_sgpr_rw(&i.fields(wave64), i.name().unwrap_or(""), &mut read, &mut write);
                write[usize::from(reg)]
            };
            let mut found = None;
            for a in 0..128u8 {
                if a == counter {
                    continue;
                }
                let Some(astart) = entry_const(a) else { continue };
                let mut mov_at: Option<usize> = None;
                let mut step_k: Option<u32> = None;
                let mut ok = true;
                for &b in &body {
                    for i in &cfg.blocks[b].insts {
                        if writes_reg(i, a) {
                            let is_mov = i.name() == Some("s_mov_b32")
                                && matches!(i.fields(wave64), Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 1 }), src, .. } if code == a && scalar(src.first()) == Some(counter));
                            if is_mov && mov_at.is_none() {
                                mov_at = Some(i.offset);
                            } else {
                                ok = false;
                                break;
                            }
                        }
                        if writes_reg(i, counter) {
                            let mut k_here = None;
                            if matches!(i.name(), Some("s_add_i32" | "s_add_u32")) {
                                if let Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 1 }), src, .. } = i.fields(wave64) {
                                    if code == counter {
                                        if scalar(src.first()) == Some(a) {
                                            k_here = constant(src.get(1)).filter(|k| *k > 0);
                                        } else if scalar(src.get(1)) == Some(a) {
                                            k_here = constant(src.first()).filter(|k| *k > 0);
                                        }
                                    }
                                }
                            }
                            match (k_here, step_k) {
                                (Some(k), None) => step_k = Some(k),
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                            if mov_at.is_none_or(|m| m > i.offset) {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        break;
                    }
                }
                if ok {
                    if let (Some(m), Some(k)) = (mov_at, step_k) {
                        if cfg.blocks[entry_target].offset > m {
                            alias_step = Some(k);
                            alias_reg = Some(a);
                            found = Some(astart.wrapping_add(k));
                            break;
                        }
                    }
                }
            }
            found?
        }
    };
    let mut outs: HashMap<usize, [Affine; 128]> = HashMap::new();
    let mut at: Vec<(usize, [Affine; 128])> = Vec::new();
    // Fixed-point affine propagation over body (handles inner loops and non-head entries).
    let init_st: [Affine; 128] = std::array::from_fn(|r| Some((r as u8, 0)));
    for _iter in 0..(body.len() + 2) {
        let mut changed = false;
        at.clear();
        for &b in &body {
            let mut st: [Affine; 128] = if b == head || b == entry_target {
                let mut st = init_st;
                if b == entry_target && b != head {
                    for &p in &preds[b] {
                        if inside(p) {
                            if let Some(o) = outs.get(&p) {
                                for r in 0..128 {
                                    if st[r] != o[r] {
                                        st[r] = None;
                                    }
                                }
                            }
                        }
                    }
                }
                st
            } else {
                let mut known: Option<[Affine; 128]> = None;
                for &p in &preds[b] {
                    if let Some(o) = outs.get(&p) {
                        match &mut known {
                            None => known = Some(*o),
                            Some(cur) => {
                                for r in 0..128 {
                                    if cur[r] != o[r] {
                                        cur[r] = None;
                                    }
                                }
                            }
                        }
                    }
                }
                let Some(st) = known else { continue; }; st
            };
        for i in &cfg.blocks[b].insts {
            at.push((i.offset, st));
            let fields = i.fields(wave64);
            let name = i.name().unwrap_or("");
            let (mut read, mut write) = ([false; 128], [false; 128]);
            collect_sgpr_rw(&fields, name, &mut read, &mut write);
            let value = match (&fields, name) {
                (Fields::Sop { dst: Some(Operand::Scalar { dwords: 1, .. }), src, .. }, "s_mov_b32") => {
                    scalar(src.first()).and_then(|r| st[usize::from(r)])
                }
                (
                    Fields::Sop { dst: Some(Operand::Scalar { dwords: 1, .. }), src, .. },
                    "s_add_i32" | "s_add_u32" | "s_sub_i32" | "s_sub_u32",
                ) => {
                    let add = name.starts_with("s_add");
                    let term = match (scalar(src.first()), constant(src.get(1))) {
                        (Some(a), Some(k)) => Some((a, k)),
                        _ if add => scalar(src.get(1)).zip(constant(src.first())),
                        _ => None,
                    };
                    term.and_then(|(a, _)| st[usize::from(a)])
                        .zip(term)
                        .map(|((h, o), (_, k))| (h, if add { o.wrapping_add(k) } else { o.wrapping_sub(k) }))
                }
                _ => None,
            };
            for r in 0..128 {
                if write[r] {
                    st[r] = value;
                }
            }
        }
            if outs.get(&b) != Some(&st) {
                outs.insert(b, st);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let step = match outs.get(&latch)?[usize::from(counter)] {
        Some((h, d)) if h == counter && d != 0 => d,
        // Shuffled counter: the entry-target merge nulls the counter's
        // affine form at the latch (identity seed vs back-edge form
        // differ by register), but the alias fallback already proved
        // counter_{n+1} = counter_n + k by construction (sole writes:
        // alias := counter before the step, counter := alias + k),
        // so k is the step. Cross-checked when both are present.
        _ if alias_step.is_some() => alias_step.unwrap(),
        _ => return None,
    };
    if alias_step.is_some_and(|k| k != step) {
        return None;
    }
    if limit_reg_bound.is_some() && (start != 0 || step != 1) {
        return None;
    }
    let span = end.checked_sub(start)?;
    if span == 0 || step > span || span % step != 0 {
        return None;
    }
    let most = end - step;
    // Also detect scalar prefix-sum accumulators: acc initialized to 0 in entry, updated only by
    // s_add_i32/u32 acc, val_reg, acc in head (executed on back-edges, i.e.,  times max),
    // where val_reg is loaded via s_load_dword from a PC-relative u32 table indexed by .
    let mut extra_bounds: Vec<(u8, u32)> = Vec::new();
    if start == 0 && step == 1 && most <= 64 {
        // Find all PC-relative base pairs (s_getpc_b64 s[lo:hi]; s_add_u32 s_lo, s_lo, K)
        let mut pc_bases: HashMap<u8, usize> = HashMap::new();
        for blk in &cfg.blocks {
            let insts = &blk.insts;
            for idx in 0..insts.len() {
                if insts[idx].name() == Some("s_getpc_b64") {
                    if let Fields::Sop { dst: Some(Operand::Scalar { code: lo, .. }), .. } = insts[idx].fields(wave64) {
                        let pc_val = insts[idx].offset + insts[idx].words.len() * 4;
                        if let Some(next) = insts.get(idx + 1) {
                            if next.name() == Some("s_add_u32") {
                                if let Fields::Sop { dst: Some(Operand::Scalar { code: dlo, .. }), src: asrc, .. } = next.fields(wave64) {
                                    if dlo == lo {
                                        if let Some(k) = constant(asrc.first()).or_else(|| constant(asrc.get(1))) {
                                            pc_bases.insert(lo, pc_val.wrapping_add(k as usize));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // Look for s_add_i32/u32 acc, src_reg, acc in head
        for hi in &cfg.blocks[head].insts {
            if matches!(hi.name(), Some("s_add_i32" | "s_add_u32")) {
                if let Fields::Sop { dst: Some(Operand::Scalar { code: acc, dwords: 1 }), src: asrc, .. } = hi.fields(wave64) {
                    let other = if scalar(asrc.first()) == Some(acc) {
                        scalar(asrc.get(1))
                    } else if scalar(asrc.get(1)) == Some(acc) {
                        scalar(asrc.first())
                    } else {
                        None
                    };
                    let Some(val_reg) = other else { continue };
                    // Verify acc is initialized to 0 in entry and not written elsewhere in body
                    let init_zero = cfg.blocks[entry].insts.iter().rev().find(|i| {
                        let (mut r, mut w) = ([false; 128], [false; 128]);
                        collect_sgpr_rw(&i.fields(wave64), i.name().unwrap_or(""), &mut r, &mut w);
                        w[usize::from(acc)]
                    }).is_some_and(|i| i.name() == Some("s_mov_b32") && matches!(i.fields(wave64), Fields::Sop { src, .. } if constant(src.first()) == Some(0)));
                    let only_write = body.iter().all(|&b| cfg.blocks[b].insts.iter().all(|i| {
                        if i.offset == hi.offset { return true; }
                        let (mut r, mut w) = ([false; 128], [false; 128]);
                        collect_sgpr_rw(&i.fields(wave64), i.name().unwrap_or(""), &mut r, &mut w);
                        !w[usize::from(acc)]
                    }));
                    if !init_zero || !only_write { continue; }
                    // Find s_load_dword val_reg, s[base:base+1], null in entry_target
                    let et_insts = &cfg.blocks[entry_target].insts;
                    for (idx, li) in et_insts.iter().enumerate() {
                        if li.name() == Some("s_load_dword") {
                            if let Fields::Smem { data: Some(Operand::Scalar { code: d, dwords: 1 }), base: Operand::Scalar { code: b_lo, .. }, .. } = li.fields(wave64) {
                                if d != val_reg { continue; }
                                // Look back in entry_target for s_add_u32 b_lo, _, tbl_base_lo
                                for prev in et_insts[..idx].iter().rev() {
                                    if prev.name() == Some("s_add_u32") {
                                        if let Fields::Sop { dst: Some(Operand::Scalar { code: pd, .. }), src: psrc, .. } = prev.fields(wave64) {
                                            if pd == b_lo {
                                                let tbl_off = scalar(psrc.first()).and_then(|r| pc_bases.get(&r))
                                                    .or_else(|| scalar(psrc.get(1)).and_then(|r| pc_bases.get(&r)));
                                                if let Some(&toff) = tbl_off {
                                                    // Sum the first  entries of the u32 table (since head runs on back-edges, at most  times)
                                                    let mut sum: u32 = 0;
                                                    let mut ok = true;
                                                    for k in 0..most as usize {
                                                        let pos = toff + k * 4;
                                                        if let Some(bytes) = code.get(pos..pos + 4) {
                                                            let w = u32::from_le_bytes(bytes.try_into().unwrap());
                                                            if let Some(ns) = sum.checked_add(w) {
                                                                sum = ns;
                                                            } else { ok = false; break; }
                                                        } else { ok = false; break; }
                                                    }
                                                    if ok && sum < (1 << 24) {
                                                        extra_bounds.push((acc, sum));
                                                    }
                                                }
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Some(
        at.into_iter()
            .map(|(offset, st)| {
                let mut bounds: Vec<(u8, u32)> = (0..128u8)
                    .filter_map(|r| match st[usize::from(r)] {
                        Some((h, k)) if h == counter => most.checked_add(k).map(|m| (r, m)),
                        Some((h, k)) if alias_reg == Some(r) && h == r => most.checked_add(k).map(|m| (r, m)),
                        _ => None,
                    })
                    .collect();
                bounds.extend_from_slice(&extra_bounds);
                (offset, bounds)
            })
            .collect(),
    )
}

const WIDEN_AFTER: u32 = 16;

pub(crate) fn track(
    cfg: &Cfg,
    code: &[u8],
    wave64: bool,
    full: bool,
    shared_from: u16,
    thread_ids: &[u32],
    roots: &[(Root, Option<usize>)],
) -> Result<HashMap<usize, Site>, SpirvError> {
    let n = cfg.blocks.len();
    let returns: Vec<usize> = cfg
        .blocks
        .iter()
        .filter_map(|b| match b.term {
            Terminator::Call { ret_block, .. } if ret_block < n => Some(ret_block),
            _ => None,
        })
        .collect();
    let decoded: HashMap<usize, Instruction> = match crate::gfx10::decode(code) {
        Ok(list) => list.into_iter().map(|i| (i.offset, i)).collect(),
        Err(_) => HashMap::new(),
    };
    let ends = |blk: &BasicBlock| {
        let end = blk.insts.last().map_or(blk.offset, |i| i.offset + 4 * i.words.len());
        let own = blk.insts.is_empty() || !cfg.offset_to_block.contains_key(&end);
        decoded.get(&end).filter(|_| own)
    };
    let mut a = Analysis {
        code,
        wave64,
        shared_from,
        first_lanes: HashMap::new(),
        roots: roots.to_vec(),
        record: false,
        sites: HashMap::new(),
        names: cfg
            .blocks
            .iter()
            .flat_map(|b| b.insts.iter())
            .filter_map(|i| Some((i.offset as u32, i.name()?)))
            .collect(),
        swaps: find_swaps(cfg, wave64),
        swapped: HashMap::new(),
        counters: counter_bounds(cfg, code, wave64),
    };
    CHAINS.with(|c| *c.borrow_mut() = Chains::default());
    TESTS.with(|c| *c.borrow_mut() = Chains::default());
    LIMITS.with(|l| *l.borrow_mut() = roots.iter().map(|r| r.1).collect());
    LANE_PAIRS_MADE.with(|m| m.borrow_mut().clear());
    let first = if full { vec![0] } else { vec![0, 1] };
    let depth = first.len();
    let mut entry = State {
        s: [Val::Data; 128],
        scc: Val::Data,
        v: BTreeMap::new(),
        exec: intern(first),
        depth,
        shared_from: if wave64 { shared_from } else { 256 },
        wave64,
        live: full,
        exec_from: Val::Undef,
        wide: false,
    };
    for (v, &most) in (0u8..3).zip(thread_ids) {
        entry.write_vgpr(v, Val::upto(u64::from(most)));
    }
    for (r, (root, _)) in roots.iter().enumerate() {
        let r = r as u8;
        match *root {
            Root::Shifted { sgpr, .. } | Root::Launch { sgpr, .. } => entry.set_sgpr(sgpr, Val::Packed(r, false)),
            Root::Split { lo, hi, .. } => {
                entry.set_sgpr(lo, Val::Packed(r, false));
                entry.set_sgpr(hi, Val::Packed(r, true));
            }
            Root::ProgramCounter => {}
        }
    }
    let mut ins: Vec<Option<State>> = vec![None; n];
    ins[0] = Some(entry);
    let mut queued = vec![false; n];
    let mut joins = vec![0u32; n];
    let mut queue = VecDeque::from([0usize]);
    queued[0] = true;
    while let Some(b) = queue.pop_front() {
        queued[b] = false;
        let Some(mut st) = ins[b].clone() else {
            continue;
        };
        for inst in &cfg.blocks[b].insts {
            a.step(&mut st, inst)?;
        }
        a.materialize(&mut st);
        let succs = a.transfer(&mut st, cfg, b, ends(&cfg.blocks[b]), &returns)?;
        for s in succs {
            let ruled_out = st.live
                && match cfg.blocks[b].term {
                    Terminator::Branch { cond_op: "s_cbranch_execz", taken, not_taken } => s == taken && s != not_taken,
                    Terminator::Branch { cond_op: "s_cbranch_execnz", taken, not_taken } => s == not_taken && s != taken,
                    _ => false,
                };
            if s >= n || ruled_out {
                continue;
            }
            let live = match cfg.blocks[b].term {
                Terminator::Branch { cond_op: "s_cbranch_execz", taken, not_taken } => s == not_taken && s != taken,
                Terminator::Branch { cond_op: "s_cbranch_execnz", taken, not_taken } => s == taken && s != not_taken,
                _ => false,
            };
            let edge = if live && !st.live {
                let mut e = st.clone();
                e.live = true;
                std::borrow::Cow::Owned(e)
            } else {
                std::borrow::Cow::Borrowed(&st)
            };
            let changed = match &mut ins[s] {
                Some(cur) if joins[s] >= WIDEN_AFTER => {
                    let before = cur.clone();
                    let changed = a.join_into(cur, &edge, s);
                    cur.widen_floors(&before);
                    changed
                }
                Some(cur) => a.join_into(cur, &edge, s),
                slot @ None => {
                    *slot = Some(edge.into_owned());
                    true
                }
            };
            if changed {
                joins[s] += 1;
            }
            if changed && !queued[s] {
                queued[s] = true;
                queue.push_back(s);
            }
        }
    }
    a.record = true;
    for (b, st) in ins.iter().enumerate() {
        let Some(mut st) = st.clone() else {
            continue;
        };
        for inst in &cfg.blocks[b].insts {
            a.step(&mut st, inst)?;
        }
        a.materialize(&mut st);
        a.transfer(&mut st, cfg, b, ends(&cfg.blocks[b]), &returns)?;
        a.branch(&cfg.blocks[b], &st)?;
    }
    Ok(a.sites)
}

impl Analysis<'_> {
    fn set_exec(&mut self, st: &mut State, next: Vec<u32>) {
        let cur = chain(st.exec);
        let shared = cur.iter().zip(&next).take_while(|(a, b)| a == b).count();
        let depth = next.len();
        let id = intern(next);
        if id != st.exec {
            st.retarget(id, shared.saturating_sub(1), depth);
        }
    }

    fn materialize(&mut self, st: &mut State) {
        if std::mem::replace(&mut st.wide, false) {
            self.set_exec(st, vec![0]);
            st.live = true;
        }
    }

    fn child(&mut self, st: &mut State, parent: u32, id: u32) {
        let mut next = chain(parent);
        next.push(id);
        self.set_exec(st, next);
    }

    fn restore(&mut self, st: &mut State, saved: (u32, bool, bool), id: u32) -> bool {
        match saved {
            (c, true, live) => {
                self.set_exec(st, chain(c));
                live
            }
            (c, false, _) => {
                self.child(st, c, id);
                false
            }
        }
    }

    fn join_into(&mut self, cur: &mut State, inc: &State, block: usize) -> bool {
        if cur.exec == inc.exec {
            return cur.join_same(inc);
        }
        let marker = 0x8000_0000 | block as u32;
        let mine = chain(cur.exec);
        let base = match mine.split_last() {
            Some((&last, rest)) if last == marker => rest.to_vec(),
            _ => mine.clone(),
        };
        let theirs = chain(inc.exec);
        let shared = base.iter().zip(&theirs).take_while(|(a, b)| a == b).count().max(1);
        let mut next = base[..shared.min(base.len())].to_vec();
        next.push(marker);
        let before = cur.exec;
        self.set_exec(cur, next.clone());
        let mut other = inc.clone();
        self.set_exec(&mut other, next);
        let changed = cur.join_same(&other);
        changed || cur.exec != before
    }

    fn exec_write(
        &mut self,
        st: &mut State,
        inst: &Instruction,
        name: &str,
        fields: &Fields,
        read: &ExecRead,
    ) -> Result<(), SpirvError> {
        let from = std::mem::replace(&mut st.exec_from, Val::Undef);
        self.check(inst, "EXEC written from", if read.from.tracked() { read.from } else { from })?;
        let cover = match fields {
            Fields::Sop { dst, .. } => exec_cover(name, *dst, self.wave64),
            _ => Cover::Other,
        };
        if st.wide {
            let back = match read.masks.first().copied().flatten() {
                Some((c, true, live)) if c == st.exec && cover == Cover::Whole && name.starts_with("s_mov_b") => Some(live),
                _ => None,
            };
            if let Some(live) = back {
                st.wide = false;
                st.live = live || st.exec == intern(vec![0]);
                return Ok(());
            }
            self.materialize(st);
        }
        let old_live = st.live;
        let live = self.exec_written(st, inst, name, fields, read, old_live, cover);
        st.live = live || st.exec == intern(vec![0]);
        if let Some(t) = read.test.filter(|_| cover == Cover::Whole || name.starts_with("v_cmpx")) {
            Self::narrow(st, t);
        }
        if name.contains("wrexec")
            && let Fields::Sop { dst: Some(Operand::Scalar { code, dwords }), .. } = *fields
        {
            for k in 0..dwords.max(1) {
                let word = if cover != Cover::Other && k < self.exec_words() {
                    Val::Mask(st.exec, true, k, st.live)
                } else {
                    Val::Data
                };
                st.set_sgpr(code + k, word);
            }
        }
        Ok(())
    }

    fn exec_words(&self) -> u8 {
        if self.wave64 { 2 } else { 1 }
    }

    fn exec_read(&self, st: &State, at: u32, name: &str, fields: &Fields) -> ExecRead {
        let (src, implicit) = match fields {
            Fields::Sop { src, .. } => (src.as_slice(), name.contains("saveexec") || name.contains("wrexec")),
            Fields::Valu(v) => (v.src.as_slice(), name.starts_with("v_cmpx")),
            _ => (&[][..], false),
        };
        let crossed = match fields {
            Fields::Valu(v) => Self::crossed(st, name, v),
            _ => None,
        };
        let rd = crossed.as_ref().unwrap_or(st);
        let from = if implicit {
            src.iter().fold(Val::Data, |a, o| a.derived(at, Self::whole(rd, o)))
        } else {
            Val::Data
        };
        let Fields::Sop { .. } = fields else {
            let test = match fields {
                Fields::Valu(v) if name.starts_with("v_cmpx") => Self::float_test(rd, name, v),
                _ => None,
            };
            return ExecRead { from, test, ..ExecRead::default() };
        };
        let words = self.exec_words();
        let compared = |op: &Operand| match Self::val(st, op, 0) {
            Val::Test(id, 0) if (1..words).all(|k| Self::val(st, op, k) == Val::Test(id, k)) => Some(id),
            _ => None,
        };
        let test = match name.trim_end_matches("_b64").trim_end_matches("_b32") {
            "s_and_saveexec" | "s_and" => src.iter().filter_map(compared).reduce(both),
            _ => None,
        };
        let mask = |op: &Operand| -> Option<(u32, bool, bool)> {
            let n = match *op {
                Operand::Scalar { dwords, .. } => dwords.max(1).min(self.exec_words()),
                _ => 1,
            };
            match Self::val(st, op, 0) {
                Val::Mask(m, e, 0, l) if (1..n).all(|k| Self::val(st, op, k) == Val::Mask(m, e, k, l)) => {
                    Some((m, e, l))
                }
                _ => None,
            }
        };
        ExecRead {
            masks: src.iter().map(mask).collect(),
            all_ones: src.first().is_some_and(|o| {
                (0..self.exec_words()).all(|k| Self::val(st, o, k) == Val::Const(u32::MAX))
            }),
            from,
            test,
        }
    }

    /// A plain `v_cmp(x)_{lt,le,gt,ge,eq}_f32` of a VGPR and a finite constant: the range that
    /// VGPR is in, in the lanes where the compare holds. A NaN fails all five; denormals flushed
    /// to zero move a value by less than the smallest normal, so the range is that much wider.
    fn float_test(st: &State, name: &str, v: &Valu) -> Option<u32> {
        let op = name.strip_prefix("v_cmpx_").or_else(|| name.strip_prefix("v_cmp_"))?.strip_suffix("_f32")?;
        let modified = v.dpp.is_some() || v.sdwa.is_some() || v.clamp || v.omod != 0 || v.neg != 0 || v.abs != 0;
        let (reg, c, swapped) = match v.src.get(..2)? {
            [Operand::Vector { reg, .. }, c] => (*reg, c, false),
            [c, Operand::Vector { reg, .. }] => (*reg, c, true),
            _ => return None,
        };
        let Val::Const(c) = Self::val(st, c, 0) else {
            return None;
        };
        let c = f64::from(f32::from_bits(c));
        if modified || !c.is_finite() || st.lanes_on(reg).tracked() {
            return None;
        }
        let (lo, hi) = match (op, swapped) {
            ("lt" | "le", false) | ("gt" | "ge", true) => (f64::NEG_INFINITY, c),
            ("gt" | "ge", false) | ("lt" | "le", true) => (c, f64::INFINITY),
            ("eq", _) => (c, c),
            _ => return None,
        };
        let ftz = f64::from(f32::MIN_POSITIVE);
        let (lo, hi) = (down(lo - ftz), up(hi + ftz));
        Some(tested(&[u32::from(reg), lo.to_bits(), hi.to_bits()]))
    }

    /// EXEC was narrowed to lanes where the compare `test` held: each register it ranged is in
    /// that range in the current lanes, and so is, scaled back, the register it is a multiple of.
    fn narrow(st: &mut State, test_id: u32) {
        for p in test(test_id).as_chunks::<3>().0 {
            let (lo, hi) = floats(p[1], p[2]);
            Self::narrow_reg(st, p[0] as u8, lo, hi, 4);
        }
    }

    fn narrow_reg(st: &mut State, reg: u8, lo: f32, hi: f32, links: u8) {
        let mut l = st.vgpr(reg);
        if u16::from(reg) >= st.shared_from || !l.at.is_empty() {
            return;
        }
        let Some(last) = l.levels.last_mut() else {
            return;
        };
        *last = match *last {
            Val::Scaled(s, k) if links > 0 => {
                let k = f64::from(f32::from_bits(k));
                let (a, b) = (loose(f64::from(lo), -1.0) / k, loose(f64::from(hi), 1.0) / k);
                Self::narrow_reg(st, s, down(loose(a, -1.0)), up(loose(b, 1.0)), links - 1);
                return;
            }
            Val::Data => range(lo, hi),
            Val::Range(a, b) => {
                let (a, b) = floats(a, b);
                let (a, b) = (a.max(lo), b.min(hi));
                if a > b {
                    return;
                }
                range(a, b)
            }
            _ => return,
        };
        st.store(reg, l);
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_written(
        &mut self,
        st: &mut State,
        inst: &Instruction,
        name: &str,
        fields: &Fields,
        read: &ExecRead,
        old_live: bool,
        cover: Cover,
    ) -> bool {
        let id = inst.offset as u32 + 2;
        let old = st.exec;
        let root = intern(vec![0]);
        if let Fields::Valu(_) = fields
            && name.starts_with("v_cmpx")
        {
            self.child(st, old, id);
            return false;
        }
        let Fields::Sop { dst, .. } = fields else {
            self.child(st, root, id);
            return false;
        };
        if name.contains("saveexec")
            && let Some(Operand::Scalar { code, dwords }) = *dst
        {
            for k in 0..dwords.max(1) {
                let word = if k < self.exec_words() { Val::Mask(old, true, k, old_live) } else { Val::Const(0) };
                st.set_sgpr(code + k, word);
            }
        }
        let op = name.trim_end_matches("_b64").trim_end_matches("_b32");
        match cover {
            Cover::Whole => {}
            Cover::Low if matches!(op, "s_and_saveexec" | "s_andn1_saveexec" | "s_andn1_wrexec") => {
                self.child(st, old, id);
                return false;
            }
            Cover::Low | Cover::Other => {
                self.child(st, root, id);
                return false;
            }
        }
        let m = |i: usize| read.masks.get(i).copied().flatten();
        let all_ones = read.all_ones;
        let deeper = |x: (u32, bool, bool), y: (u32, bool, bool)| {
            if extends(x.0, y.0) {
                Some(y.0)
            } else if extends(y.0, x.0) {
                Some(x.0)
            } else {
                None
            }
        };
        match op {
            "s_mov" | "s_or_saveexec" if all_ones => {
                st.wide = old != root;
                true
            }
            "s_wqm" if m(0).is_some_and(|x| x.1 && x.0 == root) => {
                self.set_exec(st, vec![0]);
                true
            }
            "s_mov" => match m(0) {
                Some(c) => self.restore(st, c, id),
                None => {
                    self.child(st, root, id);
                    false
                }
            },
            "s_and_saveexec" if m(0).is_some_and(|x| x.1 && extends(x.0, old)) => old_live,
            "s_and_saveexec" | "s_andn1_saveexec" | "s_andn1_wrexec" => {
                self.child(st, old, id);
                false
            }
            "s_andn2_wrexec" => {
                match m(0) {
                    Some(x) => self.child(st, x.0, id),
                    None => self.child(st, root, id),
                }
                false
            }
            "s_and" => {
                match (m(0), m(1)) {
                    (Some(x), Some(y)) => match deeper(x, y) {
                        Some(d) => self.child(st, d, id),
                        None => self.child(st, x.0, id),
                    },
                    (Some(x), None) | (None, Some(x)) => self.child(st, x.0, id),
                    _ => self.child(st, root, id),
                }
                false
            }
            "s_andn2" | "s_andn2_saveexec" => {
                let current = m(1).is_some_and(|y| y.1 && y.0 == old);
                let parent = |x: (u32, bool, bool)| chain(old).split_last().is_some_and(|(_, p)| p == chain(x.0));
                match m(0) {
                    // The saved lanes that EXEC is not, with EXEC exactly one level below them:
                    // the else side, held by the level before the last until now.
                    Some(x) if op == "s_andn2" && x.1 && current && parent(x) => {
                        for l in st.v.values_mut() {
                            l.swap_last();
                        }
                        let mut next = chain(x.0);
                        next.push(id);
                        st.exec = intern(next);
                    }
                    Some(x) => self.child(st, x.0, id),
                    None => self.child(st, root, id),
                }
                false
            }
            "s_or" => match (m(0), m(1)) {
                (Some(x), Some(y)) if extends(x.0, y.0) => self.restore(st, x, id) || y.1 && y.2,
                (Some(x), Some(y)) if extends(y.0, x.0) => self.restore(st, y, id) || x.1 && x.2,
                _ => {
                    self.child(st, root, id);
                    false
                }
            },
            "s_or_saveexec" => match m(0) {
                Some(x) if extends(x.0, old) => self.restore(st, x, id) || old_live,
                Some(x) if extends(old, x.0) && x.1 => old_live,
                _ => {
                    self.child(st, root, id);
                    false
                }
            },
            "s_xor" => {
                match (m(0), m(1)) {
                    (Some(x), Some(y)) if x.0 != y.0 => match deeper(x, y) {
                        Some(d) => {
                            let shallow = if d == y.0 { x.0 } else { y.0 };
                            self.child(st, shallow, id)
                        }
                        None => self.child(st, root, id),
                    },
                    _ => self.child(st, root, id),
                }
                false
            }
            _ => {
                self.child(st, root, id);
                false
            }
        }
    }

    fn transfer(
        &self,
        st: &mut State,
        cfg: &Cfg,
        b: usize,
        end: Option<&Instruction>,
        returns: &[usize],
    ) -> Result<Vec<usize>, SpirvError> {
        let Some(inst) = end else {
            return Ok(cfg.successors(b));
        };
        let fields = inst.fields(self.wave64);
        match (inst.name(), &cfg.blocks[b].term, fields) {
            (Some("s_call_b64"), Terminator::Call { .. }, Fields::Sop { dst: Some(Operand::Scalar { code, .. }), .. }) => {
                if code >= 105 {
                    return Err(SpirvError::CodeAddress {
                        offset: inst.offset,
                        reason: format!(
                            "a call that writes its return address into s[{code}:{}], a register the analysis gives a meaning to",
                            u16::from(code) + 1
                        ),
                    });
                }
                let ret = (inst.offset + 4 * inst.words.len()) as u32;
                match self.pc_root() {
                    Some(r) => {
                        st.set_sgpr(code, Val::Lo(r, Some(ret), Some(Floor::exact(ret, inst.offset as u32))));
                        st.set_sgpr(code + 1, Val::Hi(r, Some(0), None));
                    }
                    None => {
                        st.set_sgpr(code, Val::Data);
                        st.set_sgpr(code + 1, Val::Data);
                    }
                }
                Ok(cfg.successors(b))
            }
            (Some("s_setpc_b64"), term @ (Terminator::Jump(_) | Terminator::IndirectJump { .. }), Fields::Sop { src, .. }) => {
                let to = src.first().map(|o| (Self::val(st, o, 0), Self::val(st, o, 1)));
                let exact = match to {
                    Some((Val::Lo(r, Some(t), _), Val::Hi(q, Some(0), _))) if r == q && Some(r) == self.pc_root() => Some(t as usize),
                    _ => None,
                };
                let goes = match *term {
                    Terminator::Jump(target) => vec![target],
                    _ => returns.to_vec(),
                };
                match goes.into_iter().find(|&t| exact == Some(cfg.blocks[t].offset)) {
                    Some(t) => Ok(vec![t]),
                    None => Err(SpirvError::CodeAddress {
                        offset: inst.offset,
                        reason: "an indirect jump not proven to go where the translation goes: s_setpc_b64 to an \
                                 address other than exactly a far jump's target or a call's return"
                            .to_string(),
                    }),
                }
            }
            (Some(name @ ("s_call_b64" | "s_setpc_b64")), ..) => Err(SpirvError::CodeAddress {
                offset: inst.offset,
                reason: format!("{name} moves the PC in a way the analysis does not follow"),
            }),
            _ => Ok(cfg.successors(b)),
        }
    }

    fn external_call(&self, st: &mut State, inst: &Instruction, name: &str, fields: &Fields) -> Result<(), SpirvError> {
        if name != "s_swappc_b64" {
            return Ok(());
        }
        let Fields::Sop { dst: Some(Operand::Scalar { code, .. }), src, .. } = fields else {
            return Err(SpirvError::CodeAddress { offset: inst.offset, reason: "s_swappc_b64 not decoded".to_string() });
        };
        let to = src.first().map_or(Val::Data, |o| Self::val(st, o, 0).join(Self::val(st, o, 1)));
        if to.tracked() {
            return Err(self.refuse(inst, "s_swappc_b64 jumps where the translation goes on to the next instruction, to an address built from", to));
        }
        if *code >= 105 {
            return Err(SpirvError::CodeAddress {
                offset: inst.offset,
                reason: format!(
                    "s_swappc_b64 writes its return address into s[{code}:{}], a register the analysis gives a meaning to",
                    u16::from(*code) + 1
                ),
            });
        }
        st.live = false;
        Ok(())
    }

    fn branch(&self, blk: &BasicBlock, st: &State) -> Result<(), SpirvError> {
        let Terminator::Branch { cond_op, .. } = blk.term else {
            return Ok(());
        };
        let cond = match cond_op {
            "s_cbranch_scc0" | "s_cbranch_scc1" => st.scc,
            "s_cbranch_vccz" | "s_cbranch_vccnz" => {
                let hi = if self.wave64 { st.sgpr(107) } else { Val::Data };
                if hi.tracked() { hi } else { st.sgpr(106) }
            }
            _ => return Ok(()),
        };
        if !cond.tracked() {
            return Ok(());
        }
        let at = blk.insts.last().map_or(blk.offset, |i| i.offset + 4 * i.words.len());
        Err(self.refuse_at(at, &format!("{cond_op} decided by"), cond))
    }

    fn refuse(&self, inst: &Instruction, why: &str, culprit: Val) -> SpirvError {
        self.refuse_at(inst.offset, why, culprit)
    }

    fn refuse_at(&self, offset: usize, why: &str, culprit: Val) -> SpirvError {
        let how = match culprit {
            Val::Tainted(MERGED) => " (a tracked value and another value meet at a control-flow merge)"
                .to_string(),
            Val::Tainted(IMPLICIT) => " (through SCC or VCC read as an operand)".to_string(),
            Val::Tainted(SHARED) => " (written to a wave64's shared VGPR)".to_string(),
            Val::Tainted(at) => format!(
                " (through {} at {at:#x})",
                self.names.get(&at).copied().unwrap_or("a call")
            ),
            Val::Lo(r, ..) | Val::Hi(r, ..) => format!(" (one half of an address from {})", self.name(r)),
            Val::Carry(r, ..) => format!(" (the carry of an add on {})", self.name(r)),
            Val::Packed(r, _) => format!(" (a part of the shifted address in {})", self.name(r)),
            _ => String::new(),
        };
        SpirvError::CodeAddress {
            offset,
            reason: format!("{why} {}{how}", self.origin()),
        }
    }

    fn pc_root(&self) -> Option<u8> {
        self.roots
            .iter()
            .position(|x| x.0 == Root::ProgramCounter)
            .map(|r| r as u8)
    }

    fn name(&self, r: u8) -> String {
        match self.roots.get(usize::from(r)).map(|x| x.0) {
            Some(Root::ProgramCounter) => "the program counter".to_string(),
            Some(Root::Shifted { sgpr, shift } | Root::Launch { sgpr, shift }) => {
                format!("the address in s{sgpr} << {shift}")
            }
            Some(Root::Split { lo, hi, shift, .. }) => format!("the address in s[{lo}], s[{hi}] << {shift}"),
            None => "an unknown base".to_string(),
        }
    }

    fn origin(&self) -> String {
        let names: Vec<String> = (0..self.roots.len() as u8).map(|r| self.name(r)).collect();
        names.join(" or ")
    }

    fn val(st: &State, op: &Operand, k: u8) -> Val {
        match *op {
            Operand::Scalar { code, .. } => st.sgpr(code.saturating_add(k)),
            Operand::Const(251) => {
                let hi = if st.wave64 { st.sgpr(107) } else { Val::Data };
                Val::Data.derived(IMPLICIT, st.sgpr(106)).derived(IMPLICIT, hi)
            }
            Operand::Const(253) => Val::Data.derived(IMPLICIT, st.scc),
            Operand::Const(254) => Val::Data.derived(IMPLICIT, st.sgpr(124)),
            Operand::Const(c) if k == 0 => inline_const(c).map_or(Val::Data, Val::Const),
            Operand::Const(c) => match c {
                128..=192 => Val::Const(0),
                193..=208 => Val::Const(u32::MAX),
                _ => Val::Data,
            },
            Operand::Literal(x) if k == 0 => Val::Const(x),
            Operand::Vector { reg, .. } => st.lanes_on(reg.saturating_add(k)),
            _ => Val::Data,
        }
    }

    fn val64(st: &State, op: &Operand, k: u8) -> Val {
        match *op {
            Operand::Const(c) => inline_word64(c, k).map_or_else(|| Self::val(st, op, k), Val::Const),
            _ => Self::val(st, op, k),
        }
    }

    fn crossed(st: &State, name: &str, v: &Valu) -> Option<State> {
        if v.dpp.is_none() && !name.starts_with("v_permlane") {
            return None;
        }
        let mut c = st.clone();
        for o in &v.src {
            if let Operand::Vector { reg, dwords } = *o {
                for k in 0..dwords.max(1) {
                    let r = reg.saturating_add(k);
                    let mut l = st.vgpr(r);
                    l.write_lane(None, l.any());
                    c.put_vgpr(r, l);
                }
            }
        }
        Some(c)
    }

    fn whole(st: &State, op: &Operand) -> Val {
        let n = match *op {
            Operand::Scalar { dwords, .. } | Operand::Vector { dwords, .. } => dwords.max(1),
            _ => 1,
        };
        (0..n).fold(Val::Undef, |a, k| a.join(Self::val(st, op, k)))
    }

    fn lane(&self, v: Val) -> Option<u8> {
        match v {
            Val::Const(l) => Some((l & if self.wave64 { 63 } else { 31 }) as u8),
            _ => None,
        }
    }

    fn code_site(
        &mut self,
        inst: &Instruction,
        lo: Val,
        hi: Val,
        static_offset: i64,
        reach: Option<u64>,
        writes: bool,
    ) -> Result<Option<u8>, SpirvError> {
        if !lo.tracked() && !hi.tracked() {
            return Ok(None);
        }
        let (root, lowest, highest) = match (lo, hi) {
            (Val::Lo(r, x, lf), Val::Hi(q, h, hf)) if r == q => {
                let limit = self.roots.get(usize::from(r)).and_then(|x| x.1);
                match (x, h) {
                    (Some(x), Some(0)) if limit.is_none_or(|l| (x as usize) < l) => {
                        let lowest = i64::from(x) + static_offset.min(0);
                        if lowest < 0 {
                            return Err(SpirvError::CodeAddress {
                                offset: inst.offset,
                                reason: format!(
                                    "access {} bytes before {}",
                                    -lowest,
                                    self.name(r)
                                ),
                            });
                        }
                        (r, lowest as usize, Some(x))
                    }
                    (Some(x), Some(h)) => {
                        return Err(SpirvError::CodeAddress {
                            offset: inst.offset,
                            reason: format!(
                                "address {:#x} from {} is outside its {:#x} bytes",
                                (u64::from(h) << 32) | u64::from(x),
                                self.name(r),
                                limit.unwrap_or(0)
                            ),
                        });
                    }
                    _ => match paired(lf, hf) {
                        Some(f) if limit.is_some_and(|l| f.lowest as usize >= l) => {
                            return Err(SpirvError::CodeAddress {
                                offset: inst.offset,
                                reason: format!(
                                    "lowest address {:#x} from {} is outside its {:#x} bytes",
                                    f.lowest,
                                    self.name(r),
                                    limit.unwrap_or(0)
                                ),
                            });
                        }
                        Some(f) => {
                            let lowest = i64::from(f.lowest) + static_offset.min(0);
                            if lowest < 0 {
                                return Err(SpirvError::CodeAddress {
                                    offset: inst.offset,
                                    reason: format!("access {} bytes before {}", -lowest, self.name(r)),
                                });
                            }
                            (r, lowest as usize, f.highest)
                        }
                        // driver past 10 GB (#755 NV12b): no load of the shipped programs
                        // needs one, so one that would is refused.
                        None if self.roots.get(usize::from(r)).is_some_and(|x| x.0 == Root::ProgramCounter) => {
                            let why = match (lf, h, hf) {
                                (None, ..) => "no floor",
                                (_, _, Some(SPLIT)) => "paths that reach it with different floors meet",
                                (_, Some(0), None) => {
                                    "its low word has a floor and its high word is the program's: paths \
                                     with different addresses meet, or a carry out of the low word is dropped"
                                }
                                (Some(Floor { pair: SPLIT, .. }), ..) => "paths that reach it with different floors meet",
                                (Some(Floor { pair: NO_LANE, .. }), ..) | (_, _, Some(NO_LANE)) => {
                                    "a word of it is read out of a lane not proven the other's: \
                                     v_readfirstlane, v_readlane of a lane not known, or a wave64's \
                                     shared VGPR"
                                }
                                (Some(f), _, Some(p))
                                    if (LANE_PAIRS..PER_LANE).contains(&f.pair) || (LANE_PAIRS..PER_LANE).contains(&p) =>
                                {
                                    "its two words are read from different lanes of a vector register"
                                }
                                (_, _, Some(_)) => {
                                    "its low word moved after its high word took the carry: a carry out of \
                                     the low word is dropped"
                                }
                                _ => "its high word may add more than the low word's carry: an index not proven non-negative",
                            };
                            return Err(SpirvError::CodeAddress {
                                offset: inst.offset,
                                reason: format!("a load from the program's own code with no proven lowest address ({why})"),
                            });
                        }
                        _ => (r, 0, None),
                    },
                }
            }
            _ => {
                return Err(self.refuse(
                    inst,
                    "address built from",
                    if matches!(lo, Val::Lo(..)) { hi } else { lo },
                ));
            }
        };
        let read_only = !self.roots.get(usize::from(root)).is_some_and(|x| x.0.writable());
        if writes && read_only {
            return Err(SpirvError::CodeAddress {
                offset: inst.offset,
                reason: "write to the program's own memory".to_string(),
            });
        }
        #[cfg(test)]
        let ceilings = CEILINGS.with(|c| c.get());
        #[cfg(not(test))]
        let ceilings = true;
        if let Some((Root::ProgramCounter, Some(len))) = self.roots.get(usize::from(root)).copied()
            && ceilings
        {
            let end = highest.zip(reach).map(|(h, n)| u64::from(h) + n);
            if end.is_none_or(|end| end > len as u64) {
                let what = match (highest, reach) {
                    (None, _) => "its highest address is not proven".to_string(),
                    (_, None) => "an offset it adds is not bounded".to_string(),
                    (Some(h), Some(n)) => format!("it may read up to byte {:#x} of {len:#x}", u64::from(h) + n),
                };
                return Err(SpirvError::CodeAddress {
                    offset: inst.offset,
                    reason: format!("a load from the program's own code that may read past the end of the code ({what})"),
                });
            }
        }
        let e = self.sites.entry(inst.offset).or_insert(Site { root, lowest });
        e.lowest = e.lowest.min(lowest);
        Ok(Some(root))
    }

    fn not_shared(&self, inst: &Instruction, op: &Operand) -> Result<(), SpirvError> {
        let shared = match *op {
            Operand::Vector { reg, dwords } => self.wave64 && u16::from(reg) + u16::from(dwords.max(1)) > self.shared_from,
            _ => false,
        };
        if shared {
            return Err(SpirvError::CodeAddress {
                offset: inst.offset,
                reason: "a load from the program's own code by an address or offset in a wave64's shared VGPR".to_string(),
            });
        }
        Ok(())
    }

    fn stored(&self, inst: &Instruction, root: Option<u8>, v: Val) -> Result<(), SpirvError> {
        let addresses = root
            .and_then(|r| self.roots.get(usize::from(r)))
            .is_some_and(|x| x.0.stores_addresses());
        if addresses {
            return Ok(());
        }
        self.check(inst, "stored to memory: a value built from", v)
    }

    fn widened_pair(&self, st: &State, v: &Valu) -> Option<u8> {
        let by = v.src.first().map(|o| Self::val(st, o, 0))?;
        let pair = v.src.get(1)?;
        self.widen(Self::val(st, pair, 0), Self::val(st, pair, 1), by)
    }

    fn descriptor_root(&self, inst: &Instruction, r: u8) -> Result<(), SpirvError> {
        if matches!(self.roots.get(usize::from(r)), Some((Root::ProgramCounter, _))) {
            return Ok(());
        }
        Err(SpirvError::CodeAddress {
            offset: inst.offset,
            reason: format!("buffer descriptor built from {}", self.name(r)),
        })
    }

    fn descriptor_words(&self, inst: &Instruction, st: &State, rsrc: &Operand) -> Result<(), SpirvError> {
        for w in 2..4 {
            self.check(inst, "buffer size or format built from", Self::val(st, rsrc, w))?;
        }
        Ok(())
    }

    fn widen(&self, lo: Val, hi: Val, by: Val) -> Option<u8> {
        let r = match lo {
            Val::Packed(r, false) => r,
            _ => return None,
        };
        let root = self.roots.get(usize::from(r))?.0;
        root.widened(lo, hi, by, r).then_some(r)
    }

    fn high_kept(&self, a: Val, b: Val) -> Option<Val> {
        let (Val::Packed(r, true), Val::Const(m)) = (a, b) else {
            return None;
        };
        let Some((Root::Split { bits, .. }, _)) = self.roots.get(usize::from(r)) else {
            return None;
        };
        let need = (1u32 << bits) - 1;
        (m & need == need).then_some(a)
    }

    fn check(&self, inst: &Instruction, why: &str, v: Val) -> Result<(), SpirvError> {
        if self.record && v.tracked() {
            return Err(self.refuse(inst, why, v));
        }
        Ok(())
    }

    fn step(&mut self, st: &mut State, inst: &Instruction) -> Result<(), SpirvError> {
        for &(r, most) in self.counters.get(&inst.offset).map_or(&[][..], |v| v.as_slice()) {
            match st.sgpr(r) {
                Val::Data => st.set_sgpr(r, Val::upto(u64::from(most))),
                Val::Upto(cur) if cur > most => st.set_sgpr(r, Val::upto(u64::from(most))),
                _ => {}
            }
        }
        let name = inst.name().unwrap_or("");
        let fields = inst.fields(self.wave64);
        if name == "s_swappc_b64" {
            self.materialize(st);
        }
        self.external_call(st, inst, name, &fields)?;
        let exec_fields = fields.clone();
        let writes_exec = writes_exec(name, &fields, self.wave64);
        let at = inst.offset as u32;
        st.exec_from = Val::Undef;
        let read = if writes_exec { self.exec_read(st, at, name, &fields) } else { ExecRead::default() };
        let keeps = keeps_part(name, &fields);
        match fields {
            Fields::Sop { dst, src, imm } => {
                if name == "s_setreg_b32" {
                    self.check(inst, "the MODE register written from", src.first().map_or(Val::Data, |o| Self::whole(st, o)))?;
                }
                self.salu(st, inst, name, dst, &src, imm);
            }
            Fields::Sopp { .. } => {
                if matches!(name, "s_sendmsg" | "s_sendmsghalt") {
                    self.check(inst, "message sent with M0 built from", st.sgpr(124))?;
                }
            }
            Fields::Smem {
                data,
                base,
                offset,
                soffset,
                ..
            } => self.smem(st, inst, name, data, base, offset, soffset)?,
            Fields::Valu(v) => self.valu(st, inst, name, &v, keeps),
            Fields::Vintrp { dst, src, .. } => {
                let mut from = Val::Data.derived(at, Self::whole(st, &src)).derived(at, st.sgpr(124));
                if name == "v_interp_p2_f32" || keeps {
                    from = from.derived(at, Self::whole(st, &dst));
                }
                Self::write(st, dst, from);
            }
            Fields::Ds { dst, addr, data, .. } => {
                if let Some(a) = addr {
                    self.check(inst, "LDS address built from", Self::whole(st, &a))?;
                }
                for d in &data {
                    self.check(inst, "stored to memory: a value built from", Self::whole(st, d))?;
                }
                if let Some(d) = dst {
                    Self::write_data(st, at, d, keeps);
                }
            }
            Fields::Buffer {
                data,
                addr,
                rsrc,
                soffset,
                offset,
                offen,
                idxen,
                format,
                lds,
                ..
            } => {
                if lds {
                    self.check(inst, "LDS address built from", st.sgpr(124))?;
                }
                self.buffer(st, inst, name, data, addr, rsrc, soffset, (offset, offen, idxen, format.is_some()))?;
                let (written, kept) = loaded(name, &exec_fields);
                if let Some(d) = written {
                    // A UNORM typed load returns each component in [0, 1], a missing one 0 or 1,
                    // never NaN.
                    let unorm = name.starts_with("tbuffer_load_format")
                        && !name.contains("d16")
                        && format.is_some_and(crate::gfx10::sp3::buffer_format_is_unorm);
                    let val = if unorm { range(0.0, 1.0) } else { Val::Data };
                    Self::write_loaded(st, at, d, keeps, val);
                }
                if let Some(d) = kept {
                    Self::keep(st, d);
                }
            }
            Fields::Image {
                data,
                addr,
                rsrc,
                sampler,
                ..
            } => {
                self.check(inst, "image descriptor built from", Self::whole(st, &rsrc))?;
                if let Some(s) = sampler {
                    self.check(inst, "sampler descriptor built from", Self::whole(st, &s))?;
                }
                for a in &addr {
                    self.check(inst, "image address built from", Self::whole(st, a))?;
                }
                if name.contains("_store") || name.contains("_atomic") {
                    self.check(inst, "stored to memory: a value built from", Self::whole(st, &data))?;
                }
                let (written, kept) = loaded(name, &exec_fields);
                if let Some(d) = written {
                    Self::write_data(st, at, d, keeps);
                }
                if let Some(d) = kept {
                    Self::keep(st, d);
                }
            }
            Fields::Flat {
                dst,
                addr,
                data,
                saddr,
                offset,
                lds,
                ..
            } => {
                if lds {
                    self.check(inst, "LDS address built from", st.sgpr(124))?;
                }
                self.flat(st, inst, name, inst.encoding, dst, addr, data, saddr, offset, keeps)?;
            }
            Fields::Exp { src, .. } => {
                for s in src.iter().flatten() {
                    self.check(inst, "exported: a value built from", Self::whole(st, s))?;
                }
            }
        }
        if writes_exec {
            self.exec_write(st, inst, name, &exec_fields, &read)?;
        }
        Ok(())
    }

    fn write(st: &mut State, op: Operand, v: Val) {
        match op {
            Operand::Vector { reg, dwords } => {
                for k in 0..dwords.max(1) {
                    st.write_vgpr(reg.saturating_add(k), v);
                }
            }
            Operand::Scalar { code, dwords } => {
                for k in 0..dwords.max(1) {
                    st.set_sgpr(code.saturating_add(k), v);
                }
            }
            _ => {}
        }
    }

    fn write_data(st: &mut State, at: u32, op: Operand, keeps: bool) {
        Self::write_loaded(st, at, op, keeps, Val::Data);
    }

    fn write_loaded(st: &mut State, at: u32, op: Operand, keeps: bool, val: Val) {
        match op {
            Operand::Vector { reg, dwords } if keeps => {
                for k in 0..dwords.max(1) {
                    let r = reg.saturating_add(k);
                    let old = st.vgpr(r).any();
                    st.write_vgpr(r, val.derived(at, old));
                }
            }
            _ => Self::write(st, op, val),
        }
    }

    fn salu(
        &mut self,
        st: &mut State,
        inst: &Instruction,
        name: &str,
        dst: Option<Operand>,
        src: &[Operand],
        imm: Option<u16>,
    ) {
        let at = inst.offset as u32;
        let s = |i: usize, k: u8| {
            src.get(i).map_or(Val::Data, |op| match (name, i, op) {
                ("s_mov_b64" | "s_cmov_b64" | "s_cselect_b64", ..) | ("s_lshl_b64", 0, _) => Self::val64(st, op, k),
                ("s_lshl_b64", _, Operand::Const(240..=248)) => Val::Data,
                _ => Self::val(st, op, k),
            })
        };
        let (dcode, dwords) = match dst {
            Some(Operand::Scalar { code, dwords }) => (Some(code), dwords.max(1)),
            _ => (None, 0),
        };
        let old = |k: u8| dcode.map_or(Val::Data, |c| st.sgpr(c.saturating_add(k)));
        let kimm = imm.map_or(Val::Data, |i| Val::Const(i as i16 as i32 as u32));
        let mut scc = src.iter().fold(Val::Data, |a, op| a.derived(at, Self::whole(st, op)));
        let cond = st.scc;
        if let Some(sw) = self.swaps.get(&inst.offset).copied() {
            st.scc = (0..sw.dwords).fold(Val::Data, |a, k| a.derived(at, st.sgpr(sw.x + k)).derived(at, st.sgpr(sw.y + k)));
            let read = |r: u8| (0..sw.dwords).map(|k| st.sgpr(r + k)).collect::<Vec<Val>>();
            let (target, vals) = match sw.step {
                1 => {
                    let mut both = read(sw.x);
                    both.extend(read(sw.y));
                    self.swapped.insert(sw.first, both);
                    let mixed = (0..sw.dwords)
                        .map(|k| st.sgpr(sw.x + k).derived(at, st.sgpr(sw.y + k)))
                        .collect();
                    (sw.x, mixed)
                }
                step => {
                    let saved = self.swapped.get(&sw.first).cloned().unwrap_or_default();
                    let n = usize::from(sw.dwords);
                    let vals = if step == 2 { saved.get(..n) } else { saved.get(n..) };
                    match vals {
                        Some(v) if v.len() == n => (if step == 2 { sw.y } else { sw.x }, v.to_vec()),
                        _ => {
                            let r = if step == 2 { sw.y } else { sw.x };
                            (r, vec![Val::Tainted(at); n])
                        }
                    }
                }
            };
            for (k, v) in vals.into_iter().enumerate() {
                st.set_sgpr(target + k as u8, v);
            }
            return;
        }
        let out: Vec<Val> = match name {
            "s_getpc_b64" | "s_swappc_b64" => match self.pc_root() {
                Some(r) => {
                    let pc = inst.offset as u32 + 4;
                    vec![Val::Lo(r, Some(pc), Some(Floor::exact(pc, at))), Val::Hi(r, Some(0), None)]
                }
                None => vec![Val::Data, Val::Data],
            },
            "s_mov_b32" => vec![s(0, 0)],
            "s_mov_b64" => vec![s(0, 0), s(0, 1)],
            "s_and_b32" if self.high_kept(s(0, 0), s(1, 0)).or(self.high_kept(s(1, 0), s(0, 0))).is_some() => {
                vec![self.high_kept(s(0, 0), s(1, 0)).or(self.high_kept(s(1, 0), s(0, 0))).unwrap_or(Val::Data)]
            }
            "s_lshl_b64" if self.widen(s(0, 0), s(0, 1), s(1, 0)).is_some() => {
                let r = self.widen(s(0, 0), s(0, 1), s(1, 0)).unwrap_or(0);
                vec![Val::Lo(r, Some(0), Some(Floor::exact(0, at))), Val::Hi(r, Some(0), None)]
            }
            n if src.iter().all(|o| !Self::whole(st, o).tracked()) && Self::sbounded(n, &s).is_some() => {
                Self::sbounded(n, &s).unwrap_or_default()
            }
            "s_and_b32" | "s_and_b64" if Self::and_tests(&s, dwords).is_some() => {
                Self::and_tests(&s, dwords).unwrap_or_default()
            }
            "s_movk_i32" => vec![kimm],
            "s_cmov_b32" => vec![old(0).join(s(0, 0)).decided(at, cond)],
            "s_cmov_b64" => vec![old(0).join(s(0, 0)).decided(at, cond), old(1).join(s(0, 1)).decided(at, cond)],
            "s_cmovk_i32" => vec![old(0).join(kimm).decided(at, cond)],
            "s_cselect_b32" => vec![s(0, 0).join(s(1, 0)).decided(at, cond)],
            "s_cselect_b64" => vec![s(0, 0).join(s(1, 0)).decided(at, cond), s(0, 1).join(s(1, 1)).decided(at, cond)],
            "s_add_u32" | "s_sub_u32" => {
                let kind = if name == "s_add_u32" { Sum::Add } else { Sum::Sub };
                let (v, c) = sum(at, kind, s(0, 0), s(1, 0), None, false);
                scc = c;
                vec![v]
            }
            "s_add_i32" | "s_sub_i32" => {
                let kind = if name == "s_add_i32" { Sum::Add } else { Sum::Sub };
                let (v, _) = sum(at, kind, s(0, 0), s(1, 0), None, false);
                vec![v]
            }
            "s_addk_i32" => {
                scc = Val::Data.derived(at, old(0));
                vec![sum(at, Sum::Add, old(0), kimm, None, false).0]
            }
            "s_addc_u32" | "s_subb_u32" => {
                let kind = if name == "s_addc_u32" { Sum::Add } else { Sum::Sub };
                let (v, c) = sum(at, kind, s(0, 0), s(1, 0), Some(st.scc), false);
                scc = c;
                vec![v]
            }
            _ => {
                let mut v = src
                    .iter()
                    .fold(Val::Data, |a, op| a.derived(at, Self::whole(st, op)));
                let rmw = matches!(inst.encoding, Encoding::Sopk)
                    && !matches!(name, "s_movk_i32" | "s_getreg_b32" | "s_call_b64")
                    || name.starts_with("s_bitset");
                if rmw {
                    for k in 0..dwords {
                        v = v.derived(at, old(k));
                    }
                }
                scc = v;
                vec![v; dwords as usize]
            }
        };
        if !KEEPS_SCC.iter().any(|p| name.starts_with(p)) {
            st.scc = scc;
        }
        if let Some(c) = dcode {
            for (k, v) in out.into_iter().enumerate().take(dwords as usize) {
                st.set_sgpr(c.saturating_add(k as u8), v);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn smem(
        &mut self,
        st: &mut State,
        inst: &Instruction,
        name: &str,
        data: Option<Operand>,
        base: Operand,
        offset: i32,
        soffset: Operand,
    ) -> Result<(), SpirvError> {
        let Some(d) = data else {
            return Ok(());
        };
        if matches!(name, "s_memtime" | "s_memrealtime") {
            Self::write(st, d, Val::Data);
            return Ok(());
        }
        let writes = name.contains("_store_") || name.contains("_atomic_");
        if self.record {
            self.check(inst, "memory offset built from", Self::val(st, &soffset, 0))?;
            let buffer = name.starts_with("s_buffer_");
            let lowest = if buffer {
                0
            } else if name.starts_with("s_load_dword") {
                i64::from(offset & !3)
            } else {
                i64::from(offset)
            };
            let dwords = match d {
                Operand::Scalar { dwords, .. } => u64::from(dwords.max(1)),
                _ => 16,
            };
            let ahead = if buffer {
                i64::from(offset as u32 & !3)
            } else if name.starts_with("s_load_dword") {
                i64::from(offset & !3)
            } else {
                i64::from(offset)
            };
            let mut reach = reach(&[most(Self::val(st, &soffset, 0)).map(u64::from), Some(4 * dwords)], ahead);
            if buffer && let Some(records) = most(Self::val(st, &base, 2)) {
                reach = Some(reach.map_or(u64::from(records), |r| r.min(u64::from(records))));
            }
            let root = self.code_site(inst, Self::val(st, &base, 0), Self::val(st, &base, 1), lowest, reach, writes)?;
            if buffer {
                if let Some(r) = root {
                    self.descriptor_root(inst, r)?;
                }
                self.descriptor_words(inst, st, &base)?;
            }
            if writes {
                self.stored(inst, root, Self::whole(st, &d))?;
            }
        }
        if !name.contains("_store_") {
            Self::write(st, d, Val::Data);
        }
        Ok(())
    }

    fn valu(&mut self, st: &mut State, inst: &Instruction, name: &str, v: &Valu, keeps: bool) {
        let at = inst.offset as u32;
        let crossed = Self::crossed(st, name, v);
        let rd: &State = crossed.as_ref().unwrap_or(st);
        let wide = |i: usize| i == 1 && matches!(name, "v_lshlrev_b64" | "v_lshrrev_b64" | "v_ashrrev_i64");
        let word = |i: usize, k: u8| {
            v.src
                .get(i)
                .map_or(Val::Data, |o| if wide(i) { Self::val64(rd, o, k) } else { Self::val(rd, o, k) })
        };
        let src = |i: usize| word(i, 0);
        let plain = v.dpp.is_none() && v.sdwa.is_none() && !v.clamp && v.omod == 0 && v.neg == 0 && v.abs == 0;
        let acc = v.dst.filter(|_| accumulates(name));
        let implicit = implicit_reads(name, v, self.wave64);
        let generic = |st: &State| {
            let sources = v.src.iter().fold(Val::Data, |a, o| a.derived(at, Self::whole(rd, o)));
            acc.iter().chain(&implicit).fold(sources, |a, o| a.derived(at, Self::whole(st, o)))
        };
        let relative = |st: &State| st.v.values().fold(Val::Data.derived(at, st.sgpr(124)), |a, l| a.derived(at, l.any()));
        let (result, carry): (Vec<Val>, Val) = match name {
            "v_writelane_b32" => {
                if let Some(Operand::Vector { reg, .. }) = v.dst {
                    let sel = v.src.get(1).map_or(Val::Data, |o| Self::val(st, o, 0));
                    if sel.tracked() {
                        let mut l = st.vgpr(reg);
                        l.write_lane(None, src(0).derived(at, sel));
                        st.put_vgpr(reg, l);
                        return;
                    }
                    let lane = v.src.get(1).and_then(|o| self.lane(Self::val(st, o, 0)));
                    let mut l = st.vgpr(reg);
                    if self.wave64
                        && u16::from(reg) >= self.shared_from
                        && let Some(i) = lane
                    {
                        l.write_lane(Some(i ^ 32), src(0));
                    }
                    l.write_lane(lane, src(0));
                    st.put_vgpr(reg, l);
                }
                return;
            }
            "v_readlane_b32" => {
                let val = match v.src.first() {
                    Some(&Operand::Vector { reg, .. }) => {
                        let l = st.vgpr(reg);
                        match v.src.get(1).and_then(|o| self.lane(Self::val(st, o, 0))) {
                            Some(i) => read_out(l.lane(i), Some(u32::from(i))),
                            None => read_out(l.any(), None),
                        }
                    }
                    _ => src(0),
                };
                (vec![val.decided(at, src(1))], Val::Data)
            }
            "v_readfirstlane_b32" => match v.src.first() {
                Some(&Operand::Vector { reg, .. }) => {
                    let first = if st.live {
                        src(0)
                    } else {
                        src(0).join(st.vgpr(reg).lane(0))
                    };
                    (vec![read_out(first, Some(0x8000_0000 | st.exec))], Val::Data)
                }
                _ => (vec![src(0)], Val::Data),
            },
            "v_movrels_b32" => (vec![generic(st).derived(at, relative(st))], Val::Data),
            "v_movreld_b32" | "v_movrelsd_b32" | "v_movrelsd_2_b32" | "v_swaprel_b32" => {
                let moved = v
                    .dst
                    .iter()
                    .fold(generic(st).derived(at, relative(st)), |a, o| a.derived(at, Self::whole(st, o)));
                for r in 0..=255u8 {
                    if moved.tracked() || st.v.contains_key(&r) {
                        let mut l = st.vgpr(r);
                        l.write_lane(None, moved);
                        st.put_vgpr(r, l);
                    }
                }
                return;
            }
            "v_swap_b32" => {
                if let (Some(Operand::Vector { reg: d, .. }), Some(&Operand::Vector { reg: s, .. })) =
                    (v.dst, v.src.first())
                {
                    let (a, b) = (st.lanes_on(d), st.lanes_on(s));
                    if self.wave64 && [d, s].iter().any(|&r| u16::from(r) >= self.shared_from) {
                        let v = read_out(a.join(b), None);
                        st.write_vgpr(d, v);
                        st.write_vgpr(s, v);
                    } else {
                        st.write_vgpr(d, b);
                        st.write_vgpr(s, a);
                    }
                }
                return;
            }
            "v_mov_b32" if plain => (vec![src(0)], Val::Data),
            n if plain && v.src.iter().all(|o| !Self::whole(st, o).tracked()) && Self::bounded(n, &word).is_some() => {
                (Self::bounded(n, &word).unwrap_or_default(), Val::Data)
            }
            "v_lshlrev_b64" if plain && self.widened_pair(st, v).is_some() => {
                let r = self.widened_pair(st, v).unwrap_or(0);
                (vec![Val::Lo(r, Some(0), Some(Floor::exact(0, at | PER_LANE))), Val::Hi(r, Some(0), None)], Val::Data)
            }
            n if Self::float_test(rd, n, v).is_some() => {
                let id = Self::float_test(rd, n, v).unwrap_or_default();
                (vec![Val::Test(id, 0), Val::Test(id, 1)], Val::Data)
            }
            "v_mul_f32" | "v_mul_legacy_f32" if plain && !keeps && Self::scaled(rd, v).is_some() => {
                (vec![Self::scaled(rd, v).unwrap_or(Val::Data)], Val::Data)
            }
            "v_cndmask_b32" => {
                let r = if plain {
                    src(0).join(src(1))
                } else {
                    src(0).derived(at, src(1))
                };
                let mask = v.src.get(2).map_or(Val::Data, |o| Self::whole(st, o));
                (vec![r.decided(at, mask)], Val::Data)
            }
            "v_add_co_u32" | "v_sub_co_u32" | "v_subrev_co_u32" if plain => {
                let (r, c) = sum(at, sum_kind(name), src(0), src(1), None, true);
                (vec![r], c)
            }
            "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32" if plain => {
                let cin = self.carry_mask(st, v.src.get(2));
                let (r, c) = sum(at, sum_kind(name), src(0), src(1), Some(cin), true);
                (vec![r], c)
            }
            "v_add_nc_u32" | "v_add_u32" | "v_sub_nc_u32" | "v_sub_u32" | "v_subrev_nc_u32"
            | "v_subrev_u32"
                if plain =>
            {
                (vec![sum(at, sum_kind(name), src(0), src(1), None, true).0], Val::Data)
            }
            "v_add3_u32" if plain => {
                let ab = sum(at, Sum::Add, src(0), src(1), None, true).0;
                (vec![sum(at, Sum::Add, ab, src(2), None, true).0], Val::Data)
            }
            "v_lshl_add_u32" | "v_mad_u32_u24" | "v_mad_i32_i24" | "v_mad_u32_u16"
            | "v_mad_i32_i16" | "v_mul_lo_u32"
                if plain && v.src.len() == 3 =>
            {
                let product = src(0).derived(at, src(1));
                (vec![sum(at, Sum::Add, product, src(2), None, true).0], Val::Data)
            }
            "v_mad_u64_u32" if plain => {
                let product = src(0).derived(at, src(1));
                let addend = v.src.get(2);
                let lo = addend.map_or(Val::Data, |o| Self::val(st, o, 0));
                let hi = addend.map_or(Val::Data, |o| Self::val(st, o, 1));
                let r = match (product, lo, hi) {
                    (Val::Data | Val::Const(_), Val::Lo(r, x, lf), Val::Hi(q, h, hf)) if r == q => {
                        let lowest = match (x, h) {
                            (Some(x), Some(0)) => Some(x),
                            _ => paired(lf, hf).map(|f| f.lowest),
                        };
                        let floor = lowest.map(|lowest| Floor { lowest, highest: None, pair: at | PER_LANE });
                        vec![Val::Lo(r, None, floor), Val::Hi(r, None, floor.map(|f| f.pair))]
                    }
                    _ => {
                        let t = product.derived(at, lo).derived(at, hi);
                        vec![t, t]
                    }
                };
                let c = if r[0].tracked() { Val::Tainted(at) } else { Val::Data };
                (r, c)
            }
            _ => {
                let g = generic(st);
                (vec![g; 4], g)
            }
        };
        let cross = v.dpp.is_some() || name.starts_with("v_permlane");
        let result: Vec<Val> = match v.dst {
            Some(Operand::Vector { reg, dwords }) if keeps => {
                let lanes = |o: &Operand| match *o {
                    Operand::Vector { reg, dwords } => {
                        (0..dwords.max(1)).fold(Val::Undef, |a, k| a.join(st.vgpr(reg.saturating_add(k)).any()))
                    }
                    _ => Self::whole(st, o),
                };
                let read = if cross { v.src.iter().fold(Val::Data, |a, o| a.derived(at, lanes(o))) } else { Val::Data };
                (0..dwords.max(1))
                    .map(|k| {
                        let val = result.get(k as usize).copied().unwrap_or(result[0]);
                        let old = st.vgpr(reg.saturating_add(k)).any();
                        if read.tracked() || old.tracked() { val.derived(at, read).derived(at, old) } else { val }
                    })
                    .collect()
            }
            _ => result,
        };
        if let Some(d) = v.dst.filter(|_| !name.starts_with("v_cmpx")) {
            match d {
                Operand::Vector { reg, dwords } => {
                    for k in 0..dwords.max(1) {
                        let val = result.get(k as usize).copied().unwrap_or(result[0]);
                        st.write_vgpr(reg.saturating_add(k), val);
                    }
                }
                Operand::Scalar { code, dwords } => {
                    for k in 0..dwords.max(1) {
                        let val = result.get(k as usize).copied().unwrap_or(result[0]);
                        st.set_sgpr(code.saturating_add(k), val);
                    }
                }
                _ => {}
            }
        }
        match (v.carry, carry) {
            (Some(Operand::Scalar { code, dwords }), Val::Carry(r, x, l, _)) => {
                let x = x.filter(|&set| !set || st.wide || st.depth == 1);
                for k in 0..dwords.max(1) {
                    st.set_sgpr(code.saturating_add(k), Val::Carry(r, x, l, k));
                }
            }
            (Some(c), _) => Self::write(st, c, carry),
            (None, _) => {}
        }
    }

    /// A VGPR times a positive normal constant, into another VGPR: a link a compare on the
    /// product can narrow the factor through.
    fn scaled(st: &State, v: &Valu) -> Option<Val> {
        let (Some(Operand::Vector { reg: d, .. }), [a, b]) = (v.dst, v.src.as_slice()) else {
            return None;
        };
        let ((&Operand::Vector { reg, .. }, k) | (k, &Operand::Vector { reg, .. })) = (a, b) else {
            return None;
        };
        let Val::Const(k) = Self::val(st, k, 0) else {
            return None;
        };
        let f = f32::from_bits(k);
        let linked = reg != d && u16::from(reg) < st.shared_from && !st.lanes_on(reg).tracked();
        (f.is_normal() && f > 0.0 && linked).then_some(Val::Scaled(reg, k))
    }

    fn carry_mask(&self, st: &State, op: Option<&Operand>) -> Val {
        let Some(&Operand::Scalar { code, .. }) = op else {
            return Val::Data.join(self.carry_mask(st, Some(&Operand::Scalar { code: 106, dwords: 2 })));
        };
        (0..if self.wave64 { 2 } else { 1 })
            .map(|k| match st.sgpr(code.saturating_add(k)) {
                Val::Const(0) => Val::Const(0),
                Val::Const(u32::MAX) => Val::Const(1),
                Val::Carry(r, x, l, w) if w == k => Val::Carry(r, x, l, 0),
                Val::Carry(r, ..) => Val::Carry(r, None, None, 0),
                w if w.tracked() => w,
                _ => Val::Data,
            })
            .fold(Val::Undef, Val::join)
    }

    fn bounded(name: &str, word: &dyn Fn(usize, u8) -> Val) -> Option<Vec<Val>> {
        let src = |i: usize| word(i, 0);
        let k = |i: usize| match src(i) {
            Val::Const(c) => Some(c),
            _ => None,
        };
        let b = |i: usize| src(i).bits();
        let m = |i: usize| u64::from(most(src(i)).unwrap_or(u32::MAX));
        let ones = |n: u8| (1u64 << n) - 1;
        let low24 = |i: usize| match src(i) {
            Val::Const(c) => u64::from(c & 0xFF_FFFF),
            _ => m(i).min(0xFF_FFFF),
        };
        let shift = |i: usize| k(i).filter(|&s| s < 32);
        let max: u64 = match name {
            "v_and_b32" | "v_min_u32" => m(0).min(m(1)),
            "v_or_b32" | "v_xor_b32" => ones(b(0).max(b(1))),
            "v_and_or_b32" => ones(b(0).min(b(1)).max(b(2))),
            "v_lshlrev_b32" => m(1) << shift(0)?,
            "v_lshrrev_b32" => m(1) >> shift(0)?,
            "v_bfe_u32" => ones(b(0).min((k(2)? & 31) as u8)),
            "v_mul_u32_u24" => low24(0) * low24(1),
            "v_lshl_add_u32" => (m(0) << shift(1)?) + m(2),
            "v_ashrrev_i32" if k(0) == Some(31) && b(1) < 32 => return Some(vec![Val::Const(0)]),
            "v_fract_f32" => return Some(vec![Val::Real(0x3F7F_FFFF)]),
            // Float ranges and constants: the products' extremes plus the addend's ends, moved outward
            // past any rounding mode, fused or not, with denormals flushed.
            "v_fma_f32" | "v_mul_f32" if (0..3).any(|i| matches!(src(i), Val::Range(..))) => {
                let span = |i: usize| {
                    let (a, b) = match src(i) {
                        Val::Range(a, b) => floats(a, b),
                        Val::Const(c) => (f32::from_bits(c), f32::from_bits(c)),
                        _ => return None,
                    };
                    (a.is_finite() && b.is_finite()).then(|| (loose(f64::from(a), -1.0), loose(f64::from(b), 1.0)))
                };
                let ((a0, a1), (b0, b1)) = (span(0)?, span(1)?);
                let (c0, c1) = if name == "v_fma_f32" { span(2)? } else { (0.0, 0.0) };
                let products = [a0 * b0, a0 * b1, a1 * b0, a1 * b1];
                let p0 = products.iter().copied().fold(f64::INFINITY, f64::min);
                let p1 = products.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let lo = slack(p0 + c0, p0.abs() + c0.abs(), -1.0);
                let hi = slack(p1 + c1, p1.abs() + c1.abs(), 1.0);
                return Some(vec![range(down(lo), up(hi))]);
            }
            "v_mul_f32" => {
                let (bound, k) = match (src(0), src(1)) {
                    (Val::Real(r), Val::Const(c)) | (Val::Const(c), Val::Real(r)) => (r, c),
                    _ => return None,
                };
                let k = f32::from_bits(k);
                if !(k.is_sign_positive() && k.is_finite()) {
                    return None;
                }
                let exact = f64::from(f32::from_bits(bound)) * f64::from(k);
                let mut product = exact as f32;
                if f64::from(product) < exact {
                    product = product.next_up();
                }
                return product.is_finite().then(|| vec![Val::Real(product.to_bits())]);
            }
            // Saturating: below 0 and NaN give 0, so only the top end bounds it.
            "v_cvt_u32_f32" => match src(0) {
                Val::Real(r) | Val::Range(_, r) => ones(width(f32::from_bits(r) as u32)),
                _ => return None,
            },
            "v_cvt_i32_f32" => match src(0) {
                Val::Range(a, b) => {
                    let (a, b) = floats(a, b);
                    if a > -1.0 && f64::from(b) < f64::from(1u32 << 31) {
                        return Some(vec![Val::upto(b.max(0.0) as u64)]);
                    }
                    return None;
                }
                _ => return None,
            },
            "v_lshlrev_b64" => {
                let (by, hi) = (shift(0)?, word(1, 1));
                if hi != Val::Const(0) || b(1) == 32 {
                    return None;
                }
                let n = m(1) << by;
                let lo = if n >> 32 == 0 { Val::upto(n) } else { Val::Data };
                let high = if n >> 32 == 0 { Val::Const(0) } else { Val::upto(n >> 32) };
                return Some(vec![lo, high]);
            }
            _ => return None,
        };
        if max >= 1 << 31 {
            return None;
        }
        Some(vec![Val::Upto(max as u32)])
    }

    /// A compare's lanes ANDed with anything untracked keep only lanes where it held.
    fn and_tests(s: &dyn Fn(usize, u8) -> Val, dwords: u8) -> Option<Vec<Val>> {
        (0..dwords)
            .map(|k| match (s(0, k), s(1, k)) {
                (Val::Test(a, w), Val::Test(b, x)) if w == x => Some(Val::Test(both(a, b), w)),
                (Val::Test(a, w), o) | (o, Val::Test(a, w)) if !o.tracked() => Some(Val::Test(a, w)),
                _ => None,
            })
            .collect()
    }

    fn sbounded(name: &str, s: &dyn Fn(usize, u8) -> Val) -> Option<Vec<Val>> {
        let shift = match s(1, 0) {
            Val::Const(c) if c < 32 => Some(c),
            _ => None,
        };
        let bits = match name {
            "s_bfe_u32" => match s(1, 0) {
                Val::Const(c) => (c >> 16) & 0x7f,
                _ => return None,
            },
            "s_and_b32" => u32::from(s(0, 0).bits().min(s(1, 0).bits())),
            "s_or_b32" => u32::from(s(0, 0).bits().max(s(1, 0).bits())),
            "s_lshl_b32" => {
                let max = u64::from(most(s(0, 0))?).checked_shl(shift?)?;
                return (max < 1 << 31).then(|| vec![Val::upto(max)]);
            }
            "s_lshr_b32" => u32::from(s(0, 0).bits()).saturating_sub(shift?),
            "s_bfe_u32" => match s(1, 0) {
                Val::Const(c) => c >> 16 & 0x7F,
                _ => return None,
            },
            "s_ashr_i32" if shift == Some(31) && s(0, 0).bits() < 32 => return Some(vec![Val::Const(0)]),
            "s_lshl_b64" => {
                if s(0, 1) != Val::Const(0) || s(0, 0).bits() == 32 {
                    return None;
                }
                let n = u32::from(s(0, 0).bits()) + shift?;
                if n < 32 {
                    return Some(vec![Val::upto(u64::from(most(s(0, 0))?) << shift?), Val::Const(0)]);
                }
                let high = if n <= 32 { Val::Const(0) } else { Val::below((n - 32) as u8) };
                return Some(vec![Val::below(n.min(32) as u8), high]);
            }
            _ => return None,
        };
        (bits < 32).then(|| vec![Val::below(bits as u8)])
    }

    #[allow(clippy::too_many_arguments)]
    fn buffer(
        &mut self,
        st: &mut State,
        inst: &Instruction,
        name: &str,
        data: Option<Operand>,
        addr: Operand,
        rsrc: Operand,
        soffset: Operand,
        (offset, offen, idxen, format): (u16, bool, bool, bool),
    ) -> Result<(), SpirvError> {
        if name.ends_with("_inv") || name.ends_with("_wbinvl1") {
            return Ok(());
        }
        let writes = name.contains("_store_") || name.contains("_atomic_");
        if self.record {
            let bytes = match data {
                Some(Operand::Vector { dwords, .. }) if !format && !name.contains("_format_") => 4 * u64::from(dwords.max(1)),
                _ => 16,
            };
            let voffset = if offen { most(Self::val(st, &addr, u8::from(idxen))).map(u64::from) } else { Some(0) };
            let soff = most(Self::val(st, &soffset, 0)).map(u64::from);
            let mut reach = reach(&[voffset, soff, Some(bytes)], i64::from(offset));
            if let (Val::Const(w3), Some(records)) = (Self::val(st, &rsrc, 3), most(Self::val(st, &rsrc, 2)))
                && w3 >> 28 & 3 == 3
            {
                reach = Some(reach.map_or(u64::from(records), |r| r.min(u64::from(records))));
            }
            if let Some(r) = self.code_site(inst, Self::val(st, &rsrc, 0), Self::val(st, &rsrc, 1), 0, reach, writes)? {
                if offen || idxen {
                    self.not_shared(inst, &addr)?;
                }
                self.descriptor_root(inst, r)?;
            }
            self.descriptor_words(inst, st, &rsrc)?;
            self.check(inst, "buffer index or offset built from", Self::whole(st, &addr))?;
            self.check(inst, "buffer offset built from", Self::val(st, &soffset, 0))?;
            if writes && let Some(d) = data {
                self.check(inst, "stored to memory: a value built from", Self::whole(st, &d))?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn flat(
        &mut self,
        st: &mut State,
        inst: &Instruction,
        name: &str,
        enc: Encoding,
        dst: Option<Operand>,
        addr: Option<Operand>,
        data: Option<Operand>,
        saddr: Option<Operand>,
        offset: i16,
        keeps: bool,
    ) -> Result<(), SpirvError> {
        let writes = name.contains("_store_") || name.contains("_atomic_");
        if self.record {
            let scratch = enc == Encoding::Scratch || name.starts_with("scratch_");
            // LLVM's GFX10 decoder rejects a global SADDR of 0x7F (EXEC_HI) as an invalid
            // encoding; the interpreter adds EXEC_HI and s128 to the one VGPR offset, which the
            // lowering takes alone. Neither address is one this bounds.
            let undefined = !scratch && matches!(saddr, Some(Operand::Scalar { code: 127, .. }));
            let saddr = saddr.filter(|s| {
                !matches!(s, Operand::Scalar { code, .. } if *code == NULL || *code == 127 && scratch)
            });
            if scratch || undefined {
                let what = if scratch {
                    "scratch address built from"
                } else {
                    "address with SADDR 0x7F built from"
                };
                for a in addr.iter().chain(saddr.iter()) {
                    self.check(inst, what, Self::whole(st, a))?;
                }
                if writes && let Some(d) = data {
                    self.check(inst, "stored to memory: a value built from", Self::whole(st, &d))?;
                }
            } else {
                let mut root = None;
                let width = |o: &Option<Operand>| match *o {
                    Some(Operand::Vector { dwords, .. }) => 4 * u64::from(dwords.max(1)),
                    _ => 4,
                };
                let bytes = Some(width(&dst).max(width(&data)));
                if let Some(s) = saddr {
                    let mut voffset = Some(0);
                    if let Some(a) = addr {
                        self.check(inst, "memory offset built from", Self::whole(st, &a))?;
                        voffset = most(Self::whole(st, &a)).map(u64::from);
                    }
                    let reach = reach(&[voffset, bytes], i64::from(offset));
                    root = self.code_site(inst, Self::val(st, &s, 0), Self::val(st, &s, 1), i64::from(offset), reach, writes)?;
                } else if let Some(a) = addr {
                    let reach = reach(&[bytes], i64::from(offset));
                    root = self.code_site(inst, Self::val(st, &a, 0), Self::val(st, &a, 1), i64::from(offset), reach, writes)?;
                }
                if root.is_some()
                    && let Some(a) = addr
                {
                    self.not_shared(inst, &a)?;
                }
                if writes && let Some(d) = data {
                    self.stored(inst, root, Self::whole(st, &d))?;
                }
            }
        }
        if let Some(d) = dst {
            Self::write_data(st, inst.offset as u32, d, keeps);
        }
        Ok(())
    }

    fn keep(st: &mut State, op: Operand) {
        match op {
            Operand::Vector { reg, dwords } => {
                for k in 0..dwords.max(1) {
                    let r = reg.saturating_add(k);
                    if st.v.contains_key(&r) {
                        let mut l = st.vgpr(r);
                        l.write_lane(None, Val::Data);
                        st.put_vgpr(r, l);
                    }
                }
            }
            Operand::Scalar { code, dwords } => {
                for k in 0..dwords.max(1) {
                    let c = code.saturating_add(k);
                    st.set_sgpr(c, st.sgpr(c).join(Val::Data));
                }
            }
            _ => {}
        }
    }
}

fn loaded(name: &str, fields: &Fields) -> (Option<Operand>, Option<Operand>) {
    let (data, status, glc) = match *fields {
        Fields::Buffer { data: Some(d), tfe, cache, .. } => (d, tfe, cache.glc),
        Fields::Image { data, tfe, lwe, cache, .. } => (data, tfe || lwe, cache.glc),
        _ => return (None, None),
    };
    if name.contains("_store") {
        return (None, None);
    }
    if name.contains("_atomic") && !glc {
        return (None, Some(data));
    }
    match data {
        Operand::Vector { reg, dwords } if status && dwords > 1 => (
            Some(Operand::Vector { reg, dwords: dwords - 1 }),
            Some(Operand::Vector { reg: reg.saturating_add(dwords - 1), dwords: 1 }),
        ),
        Operand::Vector { reg, .. } if status => (None, Some(Operand::Vector { reg, dwords: 1 })),
        d => (Some(d), None),
    }
}

fn keeps_part(name: &str, fields: &Fields) -> bool {
    match fields {
        Fields::Valu(v) => {
            v.dpp.is_some()
                || name.starts_with("v_permlane")
                || v.sdwa.is_some()
                || v.opsel & 8 != 0
                || crate::gfx10::exec::writes_half(name)
        }
        Fields::Image { d16, .. } => *d16 || name.contains("_d16"),
        _ => name.contains("_d16"),
    }
}

fn implicit_reads(name: &str, v: &Valu, wave64: bool) -> Vec<Operand> {
    let vcc = Operand::Scalar { code: 106, dwords: if wave64 { 2 } else { 1 } };
    let reads_vcc = name.starts_with("v_div_fmas")
        || name.contains("_co_ci_") && !matches!(v.src.get(2), Some(Operand::Scalar { .. }))
        || name == "v_cndmask_b32" && v.src.len() < 3;
    if reads_vcc { vec![vcc] } else { Vec::new() }
}

fn accumulates(name: &str) -> bool {
    name.starts_with("v_mac_")
        || name.starts_with("v_fmac_")
        || name.starts_with("v_pk_fmac_")
        || name.starts_with("v_dot") && name.split('_').nth(1).is_some_and(|s| s.ends_with('c'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cover {
    Whole,
    Low,
    Other,
}

fn exec_cover(name: &str, dst: Option<Operand>, wave64: bool) -> Cover {
    let words: u8 = if wave64 { 2 } else { 1 };
    if name.contains("saveexec") || name.contains("wrexec") {
        let on_exec = match dst {
            Some(Operand::Scalar { code, dwords }) => {
                (u16::from(code)..u16::from(code) + u16::from(dwords.max(1))).any(|c| (126..126 + u16::from(words)).contains(&c))
            }
            _ => false,
        };
        return match () {
            _ if on_exec => Cover::Other,
            _ if name.ends_with("_b32") && wave64 => Cover::Low,
            _ => Cover::Whole,
        };
    }
    match dst {
        Some(Operand::Scalar { code: 126, dwords }) if dwords == words => Cover::Whole,
        Some(Operand::Scalar { code: 126, dwords: 1 }) => Cover::Low,
        _ => Cover::Other,
    }
}

fn writes_exec(name: &str, fields: &Fields, wave64: bool) -> bool {
    let exec = |op: &Operand| match *op {
        Operand::Scalar { code, dwords } => {
            (u16::from(code)..u16::from(code) + u16::from(dwords.max(1))).any(|c| c == 126 || c == 127 && wave64)
        }
        _ => false,
    };
    let dsts: Vec<&Operand> = match fields {
        Fields::Sop { dst, .. } => dst.iter().collect(),
        Fields::Smem { data, .. } if !name.contains("_store_") => data.iter().collect(),
        Fields::Smem { .. } | Fields::Sopp { .. } | Fields::Exp { .. } => Vec::new(),
        Fields::Valu(v) => v.dst.iter().chain(&v.carry).collect(),
        Fields::Vintrp { dst, .. } => vec![dst],
        Fields::Ds { dst, .. } | Fields::Flat { dst, .. } => dst.iter().collect(),
        Fields::Buffer { data, .. } => data.iter().collect(),
        Fields::Image { data, .. } => vec![data],
    };
    name.is_empty()
        || name.contains("saveexec")
        || name.contains("wrexec")
        || name.starts_with("v_cmpx")
        || dsts.into_iter().any(exec)
}

fn sum_kind(name: &str) -> Sum {
    if name.starts_with("v_subrev") {
        Sum::SubRev
    } else if name.starts_with("v_sub") || name.starts_with("s_sub") {
        Sum::Sub
    } else {
        Sum::Add
    }
}

fn sum(at: u32, kind: Sum, a: Val, b: Val, carry_in: Option<Val>, lanes: bool) -> (Val, Val) {
    let (p, q) = match kind {
        Sum::SubRev => (b, a),
        _ => (a, b),
    };
    let sub = kind != Sum::Add;
    let (ptr, other) = match (p, q) {
        (Val::Lo(..) | Val::Hi(..), x) if !x.tracked() => (Some(p), x),
        (x, Val::Lo(..) | Val::Hi(..)) if !sub && !x.tracked() => (Some(q), x),
        _ => (None, Val::Data),
    };
    let cin = carry_in.unwrap_or(Val::Const(0));
    let exact = |x: Option<u64>| -> (Option<u32>, Option<bool>) {
        let (Some(x), Some(y), Some(c)) = (x, other.known(), cin.known()) else {
            return (None, None);
        };
        let r = if sub {
            x.wrapping_sub(y).wrapping_sub(c)
        } else {
            x + y + c
        };
        (Some(r as u32), Some(r >> 32 != 0))
    };
    match ptr {
        Some(Val::Lo(root, x, floor)) if !cin.tracked() => {
            let (r, c) = exact(x.map(u64::from));
            let c = c.filter(|_| x.is_some_and(|x| within_root(root, x)) && r.is_some_and(|r| within_root(root, r)));
            let borrow = if cin == Val::Const(0) { 0 } else { cin.known().map_or(1, |c| c as u32) };
            let moved = floor.and_then(|f| match other {
                Val::Const(k) if sub => f.lowest.checked_sub(k)?.checked_sub(borrow),
                Val::Const(k) => f.lowest.checked_add(k),
                _ if sub || cin != Val::Const(0) => None,
                _ => Some(f.lowest),
            });
            let pair = match floor {
                Some(f) if c == Some(false) => f.pair,
                _ if lanes => at | PER_LANE,
                _ => at,
            };
            let link = floor.zip(moved).map(|(f, _)| Link {
                before: f.pair,
                after: pair,
                exact: x.is_some(),
                sub,
            });
            let carry = if cin == Val::Const(0) { 0 } else { cin.known().map_or(1, |c| c as u32) };
            let raised = floor.and_then(|f| f.highest).and_then(|h| match other {
                Val::Const(k) if sub => h.checked_sub(k),
                Val::Const(k) => h.checked_add(k)?.checked_add(carry),
                _ if sub || cin != Val::Const(0) => None,
                o => h.checked_add(most(o)?),
            });
            let lowest = r.or(moved);
            let highest = r.or(raised);
            (Val::Lo(root, r, lowest.map(|lowest| Floor { lowest, highest, pair })), Val::Carry(root, c, link, 0))
        }
        Some(Val::Hi(root, x, pair)) if matches!(cin, Val::Carry(q, ..) if q == root) || !cin.tracked() => {
            let (r, _) = exact(x.map(u64::from));
            let carried = match (cin, other.known()) {
                (Val::Carry(_, _, Some(l), _), Some(0))
                    if l.sub == sub
                        && (pair == Some(l.before) && l.before < NO_LANE || l.exact && x == Some(0)) =>
                {
                    Some(l.after)
                }
                (Val::Const(0), Some(0)) => pair,
                _ => None,
            };
            (Val::Hi(root, r, carried), Val::Tainted(at))
        }
        Some(_) => (Val::Tainted(at), Val::Tainted(at)),
        None if p.tracked() || q.tracked() || cin.tracked() => (Val::Tainted(at), Val::Tainted(at)),
        None => {
            let r = match (p.known(), q.known(), cin.known()) {
                (Some(x), Some(y), Some(c)) if carry_in.is_none() && !sub => {
                    Val::Const((x + y + c) as u32)
                }
                (Some(x), Some(y), Some(c)) if carry_in.is_none() => {
                    Val::Const(x.wrapping_sub(y).wrapping_sub(c) as u32)
                }
                _ if carry_in.is_none() && !sub => match (most(p), most(q)) {
                    (Some(a), Some(b)) => Val::upto(u64::from(a) + u64::from(b)),
                    _ => Val::Data,
                },
                _ => Val::Data,
            };
            (r, Val::Data)
        }
    }
}

#[cfg(test)]
mod fuzz;

#[cfg(test)]
mod tests {
    use super::*;

    const S_ENDPGM: u32 = 0xBF81_0000;

    const TABLE_WORDS: u32 = 4100;

    fn floors_only<T>(f: impl FnOnce() -> T) -> T {
        CEILINGS.with(|c| c.set(false));
        let out = f();
        CEILINGS.with(|c| c.set(true));
        out
    }

    fn refused(reason: &str) -> Option<usize> {
        assert!(reason.starts_with("a load from the program's own code with no proven lowest address"), "{reason}");
        None
    }

    fn shift_left(shift: u32, src: u32) -> u32 {
        0x1A << 25 | 12 << 17 | src << 9 | (128 + shift)
    }

    fn table_start(index: &[u32], thread_ids: &[u32]) -> Option<usize> {
        let (code, load) = table_program(index);
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let reads = match analyze_with(&cfg, &code, false, true, 256, thread_ids, &[]) {
            Ok((reads, _)) => reads,
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => return refused(&reason),
            Err(e) => panic!("{e}"),
        };
        assert!(reads.reads(load), "the load reads the program's own code");
        assert_eq!(reads.words.len(), (code.len() - reads.base) / 4);
        Some(reads.base)
    }

    fn table_refusal(index: &[u32], thread_ids: &[u32]) -> String {
        let (code, load) = table_program(index);
        let cfg = Cfg::build(&code, false, 0).unwrap();
        match analyze_with(&cfg, &code, false, true, 256, thread_ids, &[]) {
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => reason,
            other => panic!("{:?}", other.map(|(reads, _)| reads.base)),
        }
    }

    fn table_program(index: &[u32]) -> (Vec<u8>, usize) {
        table_program_with(index, TABLE_WORDS)
    }

    fn table_program_with(index: &[u32], data: u32) -> (Vec<u8>, usize) {
        let mut words = vec![
            0xBE82_1F00, // s_getpc_b64 s[2:3]
            0x8002_FF02, // s_add_u32 s2, s2, lit
            0,
            0x8203_8003, // s_addc_u32 s3, s3, 0
        ];
        words.extend_from_slice(index);
        let load = 4 * (words.len() + 8);
        words.extend([
            0xD771_0009, 0x0431_070A, // v_and_or_b32 v9, v10, 3, v12
            0x3014_129F, // v_ashrrev_i32 v10, 31, v9
            0xD6FF_0000, 0x0002_1282, // v_lshlrev_b64 v[0:1], 2, v[9:10]
            0xD70F_6A0F, 0x0000_0500, // v_add_co_u32 v15, vcc_lo, v0, s2
            0x5020_0203, // v_add_co_ci_u32 v16, vcc_lo, s3, v1, vcc_lo
            0xDC30_8000, 0x017D_000F, // global_load_dword v1, v[15:16], off
            S_ENDPGM,
        ]);
        words[2] = (4 * words.len() - 4) as u32;
        words.extend(0..data);
        (words.iter().flat_map(|w| w.to_le_bytes()).collect(), load)
    }

    fn translated(index: &[u32], data: u32, wave64: bool, workgroup_size: [u32; 3], ids: u32) -> Result<(), String> {
        let (code, _) = table_program_with(index, data);
        let options = crate::ShaderOptions {
            stage: crate::ShaderStage::Compute,
            wave64,
            workgroup_size,
            compute_rsrc2: (ids - 1) << 11,
            ..Default::default()
        };
        crate::translate_gfx10_to_spirv(&code, &options).map(|_| ()).map_err(|e| e.to_string())
    }

    #[test]
    fn a_local_id_is_below_the_group_size() {
        let y = [shift_left(2, 1)];
        assert_eq!(translated(&y, 16, false, [8, 4, 1], 2), Ok(()));
        let why = translated(&y, 15, false, [8, 4, 1], 2).unwrap_err();
        assert!(why.contains("may read past the end of the code"), "{why}");
        let why = translated(&y, 16, false, [8, 5, 1], 2).unwrap_err();
        assert!(why.contains("may read past the end of the code"), "{why}");
        // With one id asked for, the hardware leaves v1 unknown.
        assert!(translated(&y, 4100, false, [8, 4, 1], 1).is_err());
    }

    #[test]
    fn a_group_padded_to_whole_waves_has_local_ids_past_its_size() {
        let maxima = |wave64, workgroup_size| {
            crate::spirv::local_id_maxima(&crate::ShaderOptions { wave64, workgroup_size, ..Default::default() })
        };
        assert_eq!(maxima(false, [8, 4, 1]), [7, 3, 0]);
        assert_eq!(maxima(true, [8, 4, 1]), [7, 3, 1]);
        assert_eq!(maxima(false, [8, 1, 3]), [7, 0, 3]);
        let z = [shift_left(2, 2)];
        assert_eq!(translated(&z, 8, true, [8, 4, 1], 3), Ok(()));
        let why = translated(&z, 7, true, [8, 4, 1], 3).unwrap_err();
        assert!(why.contains("may read past the end of the code"), "{why}");
    }

    fn refusal(mut words: Vec<u32>, load: usize, thread_ids: &[u32]) -> String {
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        match analyze_with(&cfg, &code, false, true, 256, thread_ids, &[]) {
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => reason,
            other => panic!("{:?}", other.map(|(reads, _)| reads.base)),
        }
    }

    fn load_x8_at(offset: u32) -> Result<(), String> {
        let mut words = vec![
            0xBE82_1F00, // s_getpc_b64 s[2:3]
            0x8002_FF02, // s_add_u32 s2, s2, lit
            0,
            0x8203_8003,                       // s_addc_u32 s3, s3, 0
            0xF40C_0101, 0xFA00_0000 | offset, // s_load_dwordx8 s[4:11], s[2:3], offset (at 16)
            S_ENDPGM,
        ];
        words[2] = 4 * words.len() as u32 - 4;
        words.extend(0..64u32);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        match analyze_with(&cfg, &code, false, true, 256, &[], &[]) {
            Ok((reads, _)) => {
                assert!(reads.reads(16), "the load reads the program's own code");
                Ok(())
            }
            Err(SpirvError::CodeAddress { offset: 16, reason }) => Err(reason),
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn a_load_that_may_read_past_the_end_of_the_code_is_refused() {
        assert_eq!(load_x8_at(224), Ok(()));
        for offset in [228, 256, 0x1000] {
            let why = load_x8_at(offset).unwrap_err();
            assert!(why.contains("may read past the end of the code"), "{why}");
        }
    }

    #[test]
    fn a_floor_outside_the_program_is_refused() {
        let table = |floor: u32, offset: u32| {
            let (mut code, load) = table_program(&[shift_left(2, 0)]);
            code[8..12].copy_from_slice(&(floor - 4).to_le_bytes());
            let word = u32::from_le_bytes(code[load..load + 4].try_into().unwrap()) | offset;
            code[load..load + 4].copy_from_slice(&word.to_le_bytes());
            let cfg = Cfg::build(&code, false, 0).unwrap();
            match analyze_with(&cfg, &code, false, true, 256, &[1023], &[]) {
                Ok((reads, _)) => Ok(reads.base),
                Err(SpirvError::CodeAddress { offset, reason }) if offset == load => Err(reason),
                Err(e) => panic!("{e}"),
            }
        };
        let data = 4 * 16;
        assert_eq!(table(data, 0), Ok(data as usize));
        let why = table(data + 4 * TABLE_WORDS + 0x1000, 0).unwrap_err();
        assert!(why.contains("is outside its"), "{why}");
        let why = table(16, 0xFC0).unwrap_err();
        assert!(why.contains("48 bytes before"), "{why}");
    }

    #[test]
    fn a_thread_id_index_keeps_the_table_floor() {
        let data = 4 * 16;
        assert_eq!(table_start(&[shift_left(2, 0)], &[1023]), Some(data));
        assert!(table_refusal(&[shift_left(20, 0)], &[1023]).contains("may read past the end of the code"));
        assert_eq!(table_start(&[shift_left(21, 0)], &[1023]), None);
        assert_eq!(table_start(&[shift_left(22, 0)], &[1023]), None);
        assert_eq!(table_start(&[shift_left(2, 5)], &[1023]), None);
        assert_eq!(table_start(&[shift_left(2, 0)], &[]), None);
        assert_eq!(table_start(&[shift_left(2, 1)], &[1023, 1023]), Some(data));
        assert_eq!(table_start(&[shift_left(2, 1)], &[1023]), None);
    }

    fn loop_start(start: u32, end: u32, middle: u32, compare: u32) -> Option<usize> {
        let mut words = vec![
            0xBE84_0380 | start, // s_mov_b32 s4, start
            0xBE82_1F00,         // s_getpc_b64 s[2:3] (the head, at 4)
            0x8002_FF02,         // s_add_u32 s2, s2, lit
            0,
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0x9105_9F04,              // s_ashr_i32 s5, s4, 31
            0x8F88_8204,              // s_lshl_b64 s[8:9], s[4:5], 2
            0x8008_0208,              // s_add_u32 s8, s8, s2
            0x8209_0309,              // s_addc_u32 s9, s9, s3
            0xF400_0304, 0xFA00_0000, // s_load_dword s12, s[8:9], null (at 36)
            0x8102_8104,              // s_add_i32 s2, s4, 1
            middle,
            0x8104_8102,                         // s_add_i32 s4, s2, 1
            0xBF00_0004 | compare << 16 | (128 + end) << 8, // s_cmp_*_u32 s4, end
            0xBF84_FFF1,                         // s_cbranch_scc0 to the head
            S_ENDPGM,
        ];
        let data = 4 * words.len();
        words[3] = (data - 8) as u32;
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let reads = match analyze_with(&cfg, &code, false, true, 256, &[], &[]) {
            Ok((reads, _)) => reads,
            Err(SpirvError::CodeAddress { offset: 36, reason }) => return refused(&reason),
            Err(e) => panic!("{e}"),
        };
        assert!(reads.reads(36), "the load reads the program's own code");
        Some(reads.base)
    }

    #[test]
    fn a_loop_counter_index_keeps_the_table_floor() {
        const CSELECT_S4: u32 = 0x8504_807E; // s_cselect_b32 s4, exec_lo, 0
        const EQ: u32 = 6;
        let data = 4 * 17;
        assert_eq!(loop_start(0, 4, CSELECT_S4, EQ), Some(data));
        assert_eq!(loop_start(2, 8, CSELECT_S4, EQ), Some(data));
        assert_eq!(loop_start(0, 5, CSELECT_S4, EQ), None);
        assert_eq!(loop_start(0, 4, 0xBE82_030C, EQ), None);
        assert_eq!(loop_start(0, 4, CSELECT_S4, 0xA), None);
        assert_eq!(loop_start(0, 4, 0xBF85_FFF4, EQ), None);
    }

    /// A counter loop as the underwater fog pixel shader has it: the counter set before an
    /// `s_cbranch_execz` that splits the entry off its block (`split`), and words after the
    /// compare (`tail`) before the back edge. The table load, its floor (or None), as loop_start.
    fn split_loop_start(split: bool, end: u32, tail: &[u32]) -> Option<usize> {
        let mut words = vec![0xBE84_0380]; // s_mov_b32 s4, 0
        let execz = split.then(|| {
            words.push(0); // s_cbranch_execz to the s_endpgm (set below)
            words.push(0xBE86_0380); // s_mov_b32 s6, 0: the entry block, without the counter
            1
        });
        let head = words.len();
        words.extend([
            0xBE82_1F00, // s_getpc_b64 s[2:3] (the head)
            0x8002_FF02, // s_add_u32 s2, s2, lit
            0,
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0x9105_9F04,              // s_ashr_i32 s5, s4, 31
            0x8F88_8204,              // s_lshl_b64 s[8:9], s[4:5], 2
            0x8008_0208,              // s_add_u32 s8, s8, s2
            0x8209_0309,              // s_addc_u32 s9, s9, s3
            0xF400_0304, 0xFA00_0000, // s_load_dword s12, s[8:9], null
            0x8102_8104,              // s_add_i32 s2, s4, 1
            0x8104_8102,              // s_add_i32 s4, s2, 1
            0xBF06_0004 | (128 + end) << 8, // s_cmp_eq_u32 s4, end
        ]);
        let load = 4 * (head + 8);
        words.extend_from_slice(tail);
        let back = words.len();
        words.push(0xBF84_0000 | (head as i32 - (back as i32 + 1)) as u32 & 0xFFFF); // s_cbranch_scc0 to the head
        let endpgm = words.len();
        words.push(S_ENDPGM);
        if let Some(at) = execz {
            words[at] = 0xBF88_0000 | (endpgm - (at + 1)) as u32;
        }
        let data = 4 * words.len();
        words[head + 2] = (data - 4 * (head + 1)) as u32;
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let reads = match analyze_with(&cfg, &code, false, true, 256, &[], &[]) {
            Ok((reads, _)) => reads,
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => return refused(&reason),
            Err(e) => panic!("{e}"),
        };
        assert!(reads.reads(load), "the load reads the program's own code");
        Some(reads.base)
    }

    #[test]
    fn a_loop_counter_away_from_the_back_edge_or_the_entry_keeps_the_table_floor() {
        const V_MOV: u32 = 0x7E02_0300; // v_mov_b32 v1, v0
        const SCC_WRITE: u32 = 0x8006_8106; // s_add_u32 s6, s6, 1
        const COUNTER_UNKNOWN: u32 = 0xBE84_0307; // s_mov_b32 s4, s7
        // (case, split entry, end, words after the compare, floored): the table follows the
        // program's 16 words, the split's 2 and the tail, so a floor is at a known offset.
        let cases: [(&str, bool, u32, &[u32], bool); 7] = [
            ("vector work after the compare", false, 4, &[V_MOV, V_MOV, V_MOV], true),
            ("counter set before a split entry", true, 4, &[], true),
            ("both", true, 4, &[V_MOV], true),
            ("span not a whole number of steps", false, 5, &[V_MOV], false),
            ("span not a whole number of steps, split", true, 5, &[], false),
            ("an SCC write after the compare: the back edge reads it", false, 4, &[V_MOV, SCC_WRITE], false),
            ("the counter rewritten after the compare", false, 4, &[V_MOV, COUNTER_UNKNOWN], false),
        ];
        for (case, split, end, tail, floored) in cases {
            let data = 4 * (16 + tail.len() + if split { 2 } else { 0 });
            assert_eq!(split_loop_start(split, end, tail), floored.then_some(data), "case {case}");
        }
    }

    /// A shuffled-counter loop as the bloom PS filters have it (7c4efab7):
    /// alias s4 init 0, compared counter s6 with no const entry write, body
    /// at the head: s4 := s6, index from s4 sign-extended <<2, table load,
    /// first entry skips the body (s_branch to the increment block, no
    /// fallthrough into the head), then s6 := s4 + 1, cmp_eq s6, end.
    /// With `alias` the body-top word is
    /// the s_mov; without, the old double-add form writes the alias by an
    /// add (counter s6 never carried) and must refuse.
    fn bloom_loop_start(end: u32, alias: bool) -> Option<usize> {
        let mut words = vec![
            0xBE84_0380, // s_mov_b32 s4, 0 (alias init)
            0xBE82_1F00, // s_getpc_b64 s[2:3]
            0x8002_FF02, // s_add_u32 s2, s2, lit
            0,
            0x8203_8003, // s_addc_u32 s3, s3, 0
            0, // s_branch to the increment block (patched below; no fallthrough)
            0xBE84_0306, // s_mov_b32 s4, s6 (the head) -- or the add below
            0x9105_9F04, // s_ashr_i32 s5, s4, 31
            0x8F88_8204, // s_lshl_b64 s[8:9], s[4:5], 2
            0x8008_0208, // s_add_u32 s8, s8, s2
            0x8209_0309, // s_addc_u32 s9, s9, s3
            0xF400_0304, 0xFA00_0000, // s_load_dword s12, s[8:9], null (at 44)
            0x8106_8104, // s_add_i32 s6, s4, 1 (the increment block)
            0xBF00_0006 | 6 << 16 | (128 + end) << 8, // s_cmp_eq_u32 s6, end
            0xBF84_0000, // s_cbranch_scc0 to the head (patched below)
            S_ENDPGM,
        ];
        if !alias {
            words[6] = 0x8104_8102; // s_add_i32 s4, s2, 1 (no alias mov)
        }
        let data = 4 * words.len();
        words[3] = (data - 8) as u32;
        words[5] = 0xBF82_0000 | (13 - (5 + 1)) as u32;
        words[15] = 0xBF84_0000 | ((6i32 - (15 + 1)) as u32 & 0xFFFF);
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let reads = match analyze_with(&cfg, &code, false, true, 256, &[], &[]) {
            Ok((reads, _)) => reads,
            Err(SpirvError::CodeAddress { offset: 44, reason }) => {
                // end=1 refuses via the no-proven-lowest arm;
                // alias=false control via the fallback arm (both
                // words tainted through the adds). Both refuse
                // the load; accept either text here (test-local).
                if reason.starts_with("a load from the program's own code with no proven lowest address")
                    || reason.starts_with("address built from")
                {
                    return None;
                }
                panic!("{reason}");
            }
            Err(e) => panic!("{e}"),
        };
        assert!(reads.reads(44), "the load reads the program's own code");
        Some(reads.base)
    }

    #[test]
    fn a_shuffled_loop_counter_keeps_the_table_floor() {
        let data = 4 * 17;
        assert_eq!(bloom_loop_start(4, true), Some(data));
        assert_eq!(bloom_loop_start(9, true), Some(data));
        assert_eq!(bloom_loop_start(1, true), None);
        assert_eq!(bloom_loop_start(4, false), None);
    }

    fn fract_times(scale: f32) -> [u32; 4] {
        [0x7E02_4105, 0x1002_02FF, scale.to_bits(), 0x7E18_0F01]
    }

    #[test]
    fn a_fract_times_a_constant_index_keeps_the_table_floor() {
        use crate::gfx10::exec::num::f32_to_u32;
        assert_eq!((f32_to_u32(f32::NAN), f32_to_u32(-f32::NAN), f32_to_u32(-1.0)), (0, 0, 0));
        assert_eq!(f32_to_u32(f32::from_bits(0x3F7F_FFFF) * 8.0), 7);
        let data = 4 * 19;
        assert_eq!(table_start(&fract_times(8.0), &[]), Some(data));
        assert!(table_refusal(&fract_times(1.0e9), &[]).contains("may read past the end of the code"));
        assert_eq!(table_start(&fract_times((1u64 << 32) as f32), &[]), None);
        assert_eq!(table_start(&fract_times(-8.0), &[]), None);
        assert_eq!(table_start(&fract_times(f32::NAN), &[]), None);
        assert_eq!(table_start(&[0x7E18_0F05], &[]), None);
    }

    #[test]
    fn a_float_bound_rounds_up() {
        let index = [
            0x7E02_4105, // v_fract_f32 v1, v5
            0x1002_02FF, // v_mul_f32 v1, lit, v1
            3.0f32.to_bits(),
            0x1002_02FF,
            (357_913_952u32 as f32).to_bits(),
            0x7E18_0F01, // v_cvt_u32_f32 v12, v1
        ];
        assert_eq!(table_start(&index, &[]), None);
    }

    fn fract_times_either(a: f32, b: f32) -> [u32; 7] {
        [
            0x7E02_4105,
            8 << 25 | 2 << 17 | 1 << 9 | 0xFF,
            a.to_bits(),
            8 << 25 | 3 << 17 | 1 << 9 | 0xFF,
            b.to_bits(),
            1 << 25 | 1 << 17 | 3 << 9 | 258,
            0x7E18_0F01,
        ]
    }

    #[test]
    fn a_negative_zero_scale_bounds_nothing() {
        let data = 4 * 22;
        assert_eq!(table_start(&fract_times_either(8.0, 8.0), &[]), Some(data));
        assert_eq!(table_start(&fract_times_either(-0.0, (1u64 << 32) as f32), &[]), None);
        assert_eq!(table_start(&fract_times_either((1u64 << 32) as f32, -0.0), &[]), None);
    }

    #[test]
    fn a_float_bound_growing_in_a_loop_settles() {
        let index = [
            0x7E02_4105,                       // v_fract_f32 v1, v5
            8 << 25 | 1 << 17 | 1 << 9 | 0xFF, // v_mul_f32 v1, lit, v1 (the loop, at 20)
            0x3F80_0001,                       // 1 + 2^-23: the bound grows by about an ulp a pass
            0xBF06_8000,                       // s_cmp_eq_u32 s0, 0
            0xBF84_FFFC,                       // s_cbranch_scc0 to the loop
            0x7E18_0F01,                       // v_cvt_u32_f32 v12, v1
        ];
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(table_start(&index, &[])));
        let floor = wait.recv_timeout(std::time::Duration::from_secs(20));
        assert_eq!(floor, Ok(None), "the analysis settles, with no bound for the grown value");
    }

    fn compare(name: &str, dst: Option<crate::harness::asm::Arg>, c: f32, v: u8) -> Vec<u32> {
        use crate::harness::asm::Arg::{Lit, V};
        use crate::harness::asm::{Mods, assemble};
        assemble(name, dst, &[Lit(c.to_bits()), V(v)], Mods::default()).unwrap()
    }

    fn guarded_start(index: &[Vec<u32>]) -> Option<usize> {
        let words = index.concat();
        table_start(&words, &[]).inspect(|&start| assert_eq!(start, 4 * (15 + words.len())))
    }

    #[test]
    fn a_float_compare_that_narrows_exec_bounds_an_index_in_the_lanes_left() {
        use crate::harness::asm::Arg::{Code, Lit, S, V};
        let cvt = || op("v_cvt_i32_f32", V(12), &[V(1)]);
        let copy = || op("v_mov_b32", V(1), &[V(5)]);
        let fma = |c: f32| op("v_fma_f32", V(1), &[V(5), Code(240), Lit(c.to_bits())]);
        let above = |c: f32| compare("v_cmpx_lt_f32", None, c, 5);
        let below = |c: f32| compare("v_cmpx_gt_f32", None, c, 5);
        let at_least = |c: f32| compare("v_cmpx_le_f32", None, c, 5);
        let ends = || {
            vec![
                compare("v_cmp_lt_f32", Some(S(106)), -0.5, 5),
                compare("v_cmp_gt_f32", Some(S(0)), 7.5, 5),
                op("s_and_b32", S(0), &[S(106), S(0)]),
            ]
        };
        let and_saveexec = || op("s_and_saveexec_b32", S(1), &[S(0)]);
        let rewrite = || op("v_mov_b32", V(5), &[V(6)]);
        let failed = || op("s_andn2_b32", S(126), &[S(126), S(0)]);
        let cases: [(&str, Vec<Vec<u32>>, bool); 7] = [
            ("both ends by v_cmpx", vec![above(-0.5), below(7.5), copy(), cvt()], true),
            ("both ends ANDed into s_and_saveexec", [ends(), vec![and_saveexec(), copy(), cvt()]].concat(), true),
            ("0.5 * v5 + 3.5 over (-7, -0.5)", vec![above(-7.0), below(-0.5), fma(3.5), cvt()], true),
            ("0.5 * v5 + 2.5 over [-7, -0.5): -1 at -7", vec![at_least(-7.0), below(-0.5), fma(2.5), cvt()], false),
            ("no lower end", vec![below(7.5), copy(), cvt()], false),
            ("v5 written after the compares", [ends(), vec![rewrite(), and_saveexec(), copy(), cvt()]].concat(), false),
            ("EXEC left with the lanes that failed", [ends(), vec![failed(), copy(), cvt()]].concat(), false),
        ];
        for (case, index, floored) in cases {
            assert_eq!(guarded_start(&index).is_some(), floored, "case {case}");
        }
    }

    #[test]
    fn a_compare_on_a_constant_multiple_of_a_register_bounds_that_register() {
        use crate::harness::asm::Arg::{Code, V};
        let (half, minus_half) = (Code(240), Code(241));
        let compares = || [compare("v_cmpx_lt_f32", None, -0.25, 1), compare("v_cmpx_gt_f32", None, 3.75, 1)];
        let index = |times: Vec<u32>, between: Vec<Vec<u32>>| {
            [vec![times], between, compares().to_vec(), vec![op("v_cvt_i32_f32", V(12), &[V(5)])]].concat()
        };
        let times = |name: &str, k| op(name, V(1), &[k, V(5)]);
        let rewrite = op("v_mov_b32", V(5), &[V(6)]);
        let cases = [
            ("v_mul_f32", index(times("v_mul_f32", half), vec![]), true),
            ("v_mul_legacy_f32", index(times("v_mul_legacy_f32", half), vec![]), true),
            ("a negative factor: v5 in (-7.5, 0.5)", index(times("v_mul_f32", minus_half), vec![]), false),
            ("v5 rewritten after the multiply", index(times("v_mul_f32", half), vec![rewrite]), false),
        ];
        for (case, index, floored) in cases {
            assert_eq!(guarded_start(&index).is_some(), floored, "case {case}");
        }
    }

    #[test]
    fn the_else_side_of_a_branch_keeps_what_was_known_before_the_then_side() {
        use crate::harness::asm::Arg::{S, V};
        let index = |otherwise: Vec<u32>| {
            vec![
                op("s_mov_b32", S(20), &[S(126)]),
                compare("v_cmpx_lt_f32", None, -0.5, 5),
                compare("v_cmp_gt_f32", Some(S(106)), 3.5, 5),
                op("s_and_saveexec_b32", S(21), &[S(106)]),
                op("v_mov_b32", V(5), &[V(6)]),
                otherwise,
                compare("v_cmpx_gt_f32", None, 7.5, 5),
                op("v_cvt_i32_f32", V(12), &[V(5)]),
            ]
        };
        let take_out = |saved: u8, mask: u8| op("s_andn2_b32", S(126), &[S(saved), S(mask)]);
        let cases = [
            ("the saved lanes not in EXEC", take_out(21, 126), true),
            ("a mask saved before v_cmpx: lanes at or below -0.5 come back", take_out(20, 126), false),
            ("a mask other than EXEC taken out", take_out(21, 22), false),
        ];
        for (case, otherwise, floored) in cases {
            assert_eq!(guarded_start(&index(otherwise)).is_some(), floored, "case {case}");
        }
    }

    fn own_table(mut words: Vec<u32>, lit: usize, load: usize) -> Option<usize> {
        let data = 4 * words.len();
        words[lit] = (data - 4 * (lit - 1)) as u32;
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let reads = match floors_only(|| analyze_with(&cfg, &code, false, true, 256, &[], &[])) {
            Ok((reads, _)) => reads,
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => return refused(&reason),
            Err(e) => panic!("{e}"),
        };
        assert!(reads.reads(load), "the load reads the program's own code");
        Some(reads.base)
    }

    fn counter_loop_body() -> Vec<u32> {
        vec![
            0xBE82_1F00, // s_getpc_b64 s[2:3]
            0x8002_FF02, // s_add_u32 s2, s2, lit
            0,
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0x9105_9F04,              // s_ashr_i32 s5, s4, 31
            0x8F88_8204,              // s_lshl_b64 s[8:9], s[4:5], 2
            0x8008_0208,              // s_add_u32 s8, s8, s2
            0x8209_0309,              // s_addc_u32 s9, s9, s3
            0xF400_0304, 0xFA00_0000, // s_load_dword s12, s[8:9], null
            0x8102_8104,              // s_add_i32 s2, s4, 1
            0x8104_8102,              // s_add_i32 s4, s2, 1
            0xBF06_8404,              // s_cmp_eq_u32 s4, 4
            0xBF84_FFF2,              // s_cbranch_scc0 to the s_getpc_b64
        ]
    }

    const LOOP_OUTPUT: u64 = 0x2000_0000;

    fn loop_address_program(table_dwords: u32) -> Vec<u8> {
        let mut words = vec![
            0xBE82_1F00, // s_getpc_b64 s[2:3]
            0x8002_FF02, // s_add_u32 s2, s2, lit
            0,
            0x8203_8003, // s_addc_u32 s3, s3, 0
            0xBE84_0380, // s_mov_b32 s4, 0
            0xBF82_0000, // s_branch to the loop head
            0xBEAE_0304, // s_mov_b32 s46, s4
            0x812E_9F2E, // s_add_i32 s46, s46, 31
            0x8F2E_822E, // s_lshl_b32 s46, s46, 2
            0x8008_2E02, // s_add_u32 s8, s2, s46
            0x8209_8003, // s_addc_u32 s9, s3, 0
            0xF400_0304, 0xFA00_0000, // s_load_dword s12, s[8:9], null
            0x8104_8104, // s_add_i32 s4, s4, 1
            0xBF06_BC04, // s_cmp_eq_u32 s4, 60
            0xBF84_FFF6, // s_cbranch_scc0 to the loop head
            0x7E00_02FF, // v_mov_b32 v0, literal
            LOOP_OUTPUT as u32,
            0x7E02_0280, // v_mov_b32 v1, 0
            0x7E08_020C, // v_mov_b32 v4, s12
            0xDC70_8000,
            0x007D_0400, // global_store_dword v[0:1], v4, off
            S_ENDPGM,
        ];
        let table = words.len();
        words[2] = (4 * table - 4) as u32;
        words.extend(0..table_dwords);
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn loop_address_options() -> crate::spirv::ShaderOptions {
        crate::spirv::ShaderOptions {
            stage: crate::ShaderStage::Compute,
            wave64: false,
            workgroup_size: [1, 1, 1],
            ..Default::default()
        }
    }

    #[test]
    fn a_loop_witness_keeps_the_exact_bound_for_a_code_address() {
        let code = loop_address_program(91);
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let (reads, _) = analyze_with(&cfg, &code, false, true, 256, &[], &[]).unwrap();
        assert!(reads.reads(0x2c));
        assert_eq!(reads.base, code.len() - 91 * 4);
    }

    #[test]
    fn a_loop_witness_still_rejects_a_code_table_past_its_end() {
        let code = loop_address_program(90);
        let Err(error) = crate::spirv::translate_gfx10_to_spirv(&code, &loop_address_options())
        else {
            panic!("translation accepted the out-of-bounds load");
        };
        match error {
            SpirvError::CodeAddress {
                offset: 0x2c,
                reason,
            } => {
                assert!(
                    reason.contains("may read past the end of the code"),
                    "{reason}"
                );
            }
            other => panic!("unexpected translation result: {other}"),
        }
    }

    #[test]
    fn a_loop_address_witness_matches_console_interpreter_memory() {
        use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};

        struct Code<'a>(&'a [u8]);
        impl Host for Code<'_> {
            fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
                let Ok(start) = usize::try_from(addr) else {
                    return false;
                };
                let Some(end) = start.checked_add(out.len()) else {
                    return false;
                };
                let Some(bytes) = self.0.get(start..end) else {
                    return false;
                };
                out.copy_from_slice(bytes);
                true
            }

            fn writable(&mut self, addr: u64, len: usize) -> bool {
                addr == LOOP_OUTPUT && len == 4
            }
        }

        let code = loop_address_program(91);
        let program = Program::new(&code, false).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = 1;
        let mut host = Code(&code);
        let mut machine = Machine::new(&program, wave, &mut host);
        machine.run().unwrap();
        let expected = u32::from_le_bytes(std::array::from_fn(|i| {
            machine.fx.writes[&(LOOP_OUTPUT + i as u64)].0
        }));
        assert_eq!(expected, 90);

        let module =
            crate::spirv::translate_gfx10_to_spirv(&code, &loop_address_options()).unwrap();
        super::super::tests::assert_spirv_valid(&module.as_bytes());
        let mut memory = HashMap::new();
        super::super::tests::simt::run_workgroup(&module.words, 1, &mut memory);
        assert_eq!(memory.get(&LOOP_OUTPUT), Some(&expected));
    }

    #[test]
    fn a_loop_entered_by_the_program_start_bounds_no_counter() {
        let mut words = counter_loop_body();
        words.extend([
            0xBE84_0380, // s_mov_b32 s4, 0
            0xBF82_FFF0, // s_branch to the head
            S_ENDPGM,
        ]);
        assert_eq!(own_table(words, 2, 32), None);
    }

    #[test]
    fn a_loop_entered_by_a_return_bounds_no_counter() {
        let mut words = vec![
            0xBE84_0380, // s_mov_b32 s4, 0
            0xBB14_000F, // s_call_b64 s[20:21], to the callee at 68
        ];
        words.extend(counter_loop_body());
        words.extend([
            S_ENDPGM,
            0xBE84_03C1, // s_mov_b32 s4, -1 (the callee)
            0xBE80_2014, // s_setpc_b64 s[20:21]
        ]);
        assert_eq!(own_table(words, 4, 40), None);
    }

    #[test]
    fn a_low_word_moved_without_its_carry_keeps_no_floor() {
        let mut words = vec![
            0xBE82_1F00,              // s_getpc_b64 s[2:3]
            0x8002_FF02, 0,           // s_add_u32 s2, s2, lit
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0x8008_0402,              // s_add_u32 s8, s2, s4
            0xBE89_0303,              // s_mov_b32 s9, s3
            0xF400_0304, 0xFA00_0000, // s_load_dword s12, s[8:9], null (at 24)
            S_ENDPGM,
        ];
        assert_eq!(own_table(words.clone(), 2, 24), None);
        let why = refusal_of(words.clone(), 2, 24);
        assert!(why.contains("a carry out of the low word is dropped"), "{why}");
        words[5] = 0x8209_8003;
        assert_eq!(own_table(words, 2, 24), Some(36));
    }

    #[test]
    fn a_low_word_moved_on_one_path_keeps_no_floor_where_the_paths_meet() {
        let mut words = vec![
            0xBE82_1F00,              // s_getpc_b64 s[2:3]
            0x8002_FF02, 0,           // s_add_u32 s2, s2, lit
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0x8002_0402,              // s_add_u32 s2, s2, s4
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0xBF06_8005,              // s_cmp_eq_u32 s5, 0
            0xBF84_0001,              // s_cbranch_scc0 to the load
            0x8002_8A02,              // s_add_u32 s2, s2, 10
            0xF400_0301, 0xFA00_0000, // s_load_dword s12, s[2:3], null (at 36)
            S_ENDPGM,
        ];
        assert_eq!(own_table(words.clone(), 2, 36), None);
        let mut always = words.clone();
        always[7] = 0xBF80_0000; // s_nop 0
        assert_eq!(own_table(always, 2, 36), None);
        words[8] = 0xBF80_0000; // s_nop 0
        assert_eq!(own_table(words, 2, 36), Some(48));
    }

    #[test]
    fn a_borrow_in_lowers_the_floor() {
        let mut words = vec![
            0xBE82_1F00,              // s_getpc_b64 s[2:3]
            0x8002_FF02, 0,           // s_add_u32 s2, s2, lit
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0x8002_0402,              // s_add_u32 s2, s2, s4
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0xBF06_8005,              // s_cmp_eq_u32 s5, 0
            0x8282_8402,              // s_subb_u32 s2, s2, 4
            0x8283_8003,              // s_subb_u32 s3, s3, 0
            0xF400_0301, 0xFA00_0000, // s_load_dword s12, s[2:3], null (at 36)
            S_ENDPGM,
        ];
        assert_eq!(own_table(words.clone(), 2, 36), Some(40));
        words[7] = 0x8082_8402; // s_sub_u32 s2, s2, 4
        assert_eq!(own_table(words.clone(), 2, 36), Some(44));
        words[7] = 0x8002_8402;
        assert_eq!(own_table(words, 2, 36), None);
    }

    fn lane_address(then: &[u32], load: [u32; 2]) -> (Vec<u32>, usize, usize) {
        let mut words = vec![
            0xBE82_1F00,              // s_getpc_b64 s[2:3]
            0x8002_FF02, 0,           // s_add_u32 s2, s2, lit
            0x8203_8003,              // s_addc_u32 s3, s3, 0
            0x7E0C_0280,              // v_mov_b32 v6, 0
            0xD70F_6A08, 0x0002_0A02, // v_add_co_u32 v8, vcc_lo, s2, v5
            0x5012_0C03,              // v_add_co_ci_u32 v9, vcc_lo, s3, v6, vcc_lo
        ];
        words.extend_from_slice(then);
        let at = 4 * words.len();
        words.extend(load);
        words.push(S_ENDPGM);
        let data = 4 * words.len();
        (words, at, data)
    }

    const S_LOAD_S8: [u32; 2] = [0xF400_0304, 0xFA00_0000]; // s_load_dword s12, s[8:9], null
    const GLOBAL_LOAD_V8: [u32; 2] = [0xDC30_8000, 0x017D_0008]; // global_load_dword v1, v[8:9], off
    const READLANE_S8_V8_0: [u32; 2] = [0xD760_0008, 0x0001_0108]; // v_readlane_b32 s8, v8, 0
    const READLANE_S8_V8_1: [u32; 2] = [0xD760_0008, 0x0001_0308]; // v_readlane_b32 s8, v8, 1
    const READLANE_S9_V9_1: [u32; 2] = [0xD760_0009, 0x0001_0309]; // v_readlane_b32 s9, v9, 1
    const READFIRSTLANE_S8_V8: u32 = 0x7E10_0508; // v_readfirstlane_b32 s8, v8
    const READFIRSTLANE_S9_V9: u32 = 0x7E12_0509; // v_readfirstlane_b32 s9, v9

    #[test]
    fn an_address_read_from_two_lanes_keeps_no_floor() {
        let (words, load, _) = lane_address(&[READLANE_S8_V8_0, READLANE_S9_V9_1].concat(), S_LOAD_S8);
        assert_eq!(own_table(words.clone(), 2, load), None);
        let why = refusal_of(words, 2, load);
        assert!(why.contains("read from different lanes"), "{why}");
        let mut first = vec![READFIRSTLANE_S8_V8];
        first.extend(READLANE_S9_V9_1);
        let (words, load, _) = lane_address(&first, S_LOAD_S8);
        assert_eq!(own_table(words, 2, load), None);
        let (words, load, data) = lane_address(&[READLANE_S8_V8_1, READLANE_S9_V9_1].concat(), S_LOAD_S8);
        assert_eq!(own_table(words, 2, load), Some(data));
    }

    #[test]
    fn wave32_first_lane_reads_next_to_each_other_read_one_lane() {
        use crate::harness::asm::Arg::{S, V};
        // lane 1's low word wraps and carries, lane 0's does not: lane 0's high word with lane 1's
        // low word is 4 bytes below the table
        let lane_1_only = op("s_mov_b32", S(126), &[k(2)]);
        let first_lane_into_exec = op("v_readfirstlane_b32", S(126), &[V(2)]);
        // lane 1's low word is kept in s8 and carried around the back edge to meet lane 0's high word
        let stale_low_word = vec![
            lane_1_only.clone(),
            op("s_mov_b32", S(20), &[k(0)]),
            op("v_readfirstlane_b32", S(10), &[V(8)]),
            vec![READFIRSTLANE_S9_V9],
            vec![0xBF06_8114], // s_cmp_eq_u32 s20, 1
            vec![0xBF85_0004], // s_cbranch_scc1 to the load
            op("s_mov_b32", S(8), &[S(10)]),
            op("s_mov_b32", S(126), &[k(1)]),
            op("s_mov_b32", S(20), &[k(1)]),
            vec![0xBF82_FFF8], // s_branch to the first v_readfirstlane_b32
        ];
        let cases = [
            ("low word then high word", false, vec![vec![READFIRSTLANE_S8_V8], vec![READFIRSTLANE_S9_V9]], true),
            ("high word then low word", false, vec![vec![READFIRSTLANE_S9_V9], vec![READFIRSTLANE_S8_V8]], true),
            ("wave64", true, vec![vec![READFIRSTLANE_S8_V8], vec![READFIRSTLANE_S9_V9]], false),
            ("EXEC written between", false, vec![vec![READFIRSTLANE_S9_V9], lane_1_only, vec![READFIRSTLANE_S8_V8]], false),
            (
                "a first-lane read into EXEC between",
                false,
                vec![vec![READFIRSTLANE_S9_V9], first_lane_into_exec, vec![READFIRSTLANE_S8_V8]],
                false,
            ),
        ];
        let lanes = vec![
            op("v_mov_b32", V(2), &[k(2)]),
            op("v_mov_b32", V(1), &[k(0)]),
            op("v_writelane_b32", V(1), &[k(-4), k(1)]),
            op("v_mov_b32", V(6), &[k(0)]),
            add_co(8, 2, 1),
            op("v_add_co_ci_u32", V(9), &[S(3), V(6)]),
        ];
        for (case, wave64, reads, floored) in cases {
            let ops = cat(&[lanes.clone(), reads]);
            assert_eq!(sound(&ops, wave64, 256).is_some(), floored, "case {case}");
        }
        let (code, _) = table_load(&cat(&[lanes, stale_low_word]));
        let table = code.len() as u64 - 4 * 64;
        assert!(cpu_load(&code, false, 256) < table, "the CPU loads below the table");
        let cfg = Cfg::build(&code, false, 0).unwrap();
        assert!(analyze_with(&cfg, &code, false, true, 256, &[], &[]).is_err(), "a stale low word around a back edge");
    }

    #[test]
    fn a_lane_written_with_another_lanes_low_word_keeps_no_floor() {
        let mut then = READLANE_S8_V8_1.to_vec();
        then.extend([0xD761_0008, 0x0001_0008]); // v_writelane_b32 v8, s8, 0
        let (words, load, _) = lane_address(&then, GLOBAL_LOAD_V8);
        assert_eq!(own_table(words, 2, load), None);
        let (words, load, data) = lane_address(&[], GLOBAL_LOAD_V8);
        assert_eq!(own_table(words, 2, load), Some(data));
    }

    fn refusal_of(mut words: Vec<u32>, lit: usize, load: usize) -> String {
        let data = 4 * words.len();
        words[lit] = (data - 4 * (lit - 1)) as u32;
        refusal(words, load, &[])
    }

    fn lane_index_program(lanes: &[u32]) -> (Vec<u32>, usize) {
        let mut words = vec![
            0xBE82_1F00, // s_getpc_b64 s[2:3]
            0x8002_FF02, // s_add_u32 s2, s2, lit
            0,
            0x8203_8003, // s_addc_u32 s3, s3, 0
        ];
        words.extend_from_slice(lanes);
        words.extend([
            0x9107_9F06, // s_ashr_i32 s7, s6, 31
            0x8F88_8206, // s_lshl_b64 s[8:9], s[6:7], 2
            0x8008_0208, // s_add_u32 s8, s8, s2
            0x8209_0309, // s_addc_u32 s9, s9, s3
        ]);
        let load = 4 * words.len();
        words.extend([0xF400_0304, 0xFA00_0000, S_ENDPGM]); // s_load_dword s12, s[8:9], null
        (words, load)
    }

    #[test]
    fn a_lane_off_at_the_start_keeps_what_it_held() {
        let (mut words, load) = lane_index_program(&[
            0xD761_0001, 0x0001_3EC1, // v_writelane_b32 v1, -1, 31
            0x3602_0283,              // v_and_b32 v1, 3, v1
            0xD760_0006, 0x0001_3F01, // v_readlane_b32 s6, v1, 31
        ]);
        let data = 4 * words.len();
        words[2] = (data - 4) as u32;
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        use crate::ShaderStage::*;
        let mut options = crate::ShaderOptions {
            stage: Compute,
            wave64: false,
            workgroup_size: [32, 1, 1],
            ..Default::default()
        };
        crate::translate_gfx10_to_spirv(&code, &options).unwrap();
        let rejected = |options: &crate::ShaderOptions| {
            let err = crate::translate_gfx10_to_spirv(&code, options).unwrap_err();
            assert!(
                matches!(err, SpirvError::CodeAddress { offset, .. } if offset == load),
                "{:?} {:?}: {err}", options.stage, options.workgroup_size
            );
        };
        options.workgroup_size = [1, 1, 1];
        rejected(&options);
        options.workgroup_size = [32, 1, 1];
        options.harness = Some(crate::harness::Mode { trace: false, block: None, loads: None });
        for stage in [Compute, Vertex, Pixel, Mesh, Amplification, Geometry, Hull, Domain] {
            options.stage = stage;
            rejected(&options);
        }
    }

    #[test]
    fn a_shared_lane_written_is_written_in_its_twin() {
        let (mut words, load) = lane_index_program(&[
            0x3650_5083,              // v_and_b32 v40, 3, v40
            0xD761_0028, 0x0001_00C1, // v_writelane_b32 v40, -1, 0
            0xD760_0006, 0x0001_4128, // v_readlane_b32 s6, v40, 32
        ]);
        let data = 4 * words.len();
        words[2] = (data - 4) as u32;
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, true, 0).unwrap();
        let floor = |shared_from: u16| match analyze_with(&cfg, &code, true, true, shared_from, &[], &[]) {
            Ok((reads, _)) => Some(reads.base),
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => refused(&reason),
            Err(e) => panic!("{e}"),
        };
        assert_eq!(floor(32), None);
        assert_eq!(floor(48), Some(data));
    }

    fn add_co(d: u32, a: u32, b: u32) -> Vec<u32> {
        vec![0xD70F_6A00 | d, a | (256 + b) << 9]
    }

    fn kept_and_loaded(ops: &[Vec<u32>], wave64: bool, vgprs: u16) -> (Option<usize>, u64) {
        let (code, load) = table_load(ops);
        let kept = match load_reads(&code, load, wave64, vgprs) {
            Ok(Some(base)) => Some(base),
            Ok(None) => panic!("the load reads the program's own code"),
            Err(reason) => refused(&reason),
        };
        (kept, cpu_load(&code, wave64, vgprs))
    }

    struct Nothing;

    impl crate::gfx10::exec::Host for Nothing {
        fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
            false
        }
    }

    struct Filled;

    impl crate::gfx10::exec::Host for Filled {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0x5A);
            true
        }
    }

    fn cpu_load(code: &[u8], wave64: bool, vgprs: u16) -> u64 {
        cpu_load_on(code, wave64, vgprs, 0, &mut Nothing)
    }

    fn cpu_load_on(code: &[u8], wave64: bool, vgprs: u16, base: u64, host: &mut dyn crate::gfx10::exec::Host) -> u64 {
        use crate::gfx10::exec::{EXEC, Machine, Program, Wave};
        let program = Program::new(code, wave64).unwrap().with_vgprs(vgprs);
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = u32::MAX;
        wave.s[usize::from(EXEC) + 1] = if wave64 { u32::MAX } else { 0 };
        let mut machine = Machine::new(&program, wave, host);
        machine.code_base = base;
        machine.run().unwrap();
        let s = machine.wave.s;
        ((u64::from(s[9]) << 32 | u64::from(s[8])) & !3).wrapping_sub(base)
    }

    fn table_load(ops: &[Vec<u32>]) -> (Vec<u8>, usize) {
        let mut words = vec![0xBE82_1F00, 0x8002_FF02, 0, 0x8203_8003];
        words.extend(ops.iter().flatten());
        let load = 4 * words.len();
        words.extend(S_LOAD_S8);
        words.push(S_ENDPGM);
        words[2] = (4 * words.len() - 4) as u32;
        words.extend(0..64u32);
        (words.iter().flat_map(|w| w.to_le_bytes()).collect(), load)
    }

    fn load_reads(code: &[u8], load: usize, wave64: bool, vgprs: u16) -> Result<Option<usize>, String> {
        let cfg = Cfg::build(code, wave64, 0).unwrap();
        match floors_only(|| analyze_with(&cfg, code, wave64, true, vgprs, &[], &[])) {
            Ok((reads, _)) => Ok(reads.reads(load).then_some(reads.base)),
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => Err(reason),
            Err(e) => panic!("{e}"),
        }
    }

    fn sound(ops: &[Vec<u32>], wave64: bool, vgprs: u16) -> Option<usize> {
        let (kept, loaded) = kept_and_loaded(ops, wave64, vgprs);
        if let Some(first) = kept {
            assert!(first as u64 <= loaded, "the analysis keeps the code from {first}, the CPU loads from {loaded}");
        }
        kept
    }

    fn op(name: &str, dst: crate::harness::asm::Arg, src: &[crate::harness::asm::Arg]) -> Vec<u32> {
        crate::harness::asm::assemble(name, Some(dst), src, crate::harness::asm::Mods::default()).unwrap()
    }

    fn k(c: i32) -> crate::harness::asm::Arg {
        crate::harness::asm::Arg::Code(if c >= 0 { 128 + c as u16 } else { (192 - c) as u16 })
    }

    #[test]
    fn a_carry_in_mask_gives_each_lane_its_own_bit() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("s_mov_b32", S(106), &[k(4)]),
            op("v_mov_b32", V(1), &[k(0)]),
            op("v_add_co_ci_u32", V(8), &[S(2), V(1)]),
            op("v_readlane_b32", S(8), &[V(8), k(0)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&ops, false, 256);
    }

    #[test]
    fn a_wave64_borrow_in_mask_is_read_from_both_words() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("s_mov_b32", S(106), &[k(0)]),
            op("s_mov_b32", S(107), &[k(1)]),
            op("v_mov_b32", V(1), &[k(0)]),
            op("v_sub_co_ci_u32", V(8), &[S(2), V(1)]),
            op("v_readlane_b32", S(8), &[V(8), k(32)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&ops, true, 256);
    }

    #[test]
    fn a_carry_with_its_high_word_cleared_pairs_with_nothing() {
        use crate::harness::asm::Arg::{S, V};
        let lane_32 = |addend: i32, between: Vec<u32>| {
            [
                op("v_mov_b32", V(1), &[k(0)]),
                op("v_writelane_b32", V(1), &[k(addend), k(32)]),
                op("v_mov_b32", V(6), &[k(0)]),
                add_co(8, 2, 1),
                between,
                op("v_add_co_ci_u32", V(9), &[S(3), V(6)]),
                op("v_readlane_b32", S(8), &[V(8), k(32)]),
                op("v_readlane_b32", S(9), &[V(9), k(32)]),
            ]
        };
        assert_eq!(sound(&lane_32(-4, op("s_mov_b32", S(107), &[k(0)])), true, 256), None);
        let s_nop = vec![0xBF80_0000];
        assert!(sound(&lane_32(4, s_nop), true, 256).is_some(), "VCC_HI kept: the floor holds");
    }

    #[test]
    fn a_shared_vgpr_written_by_both_halves_holds_no_address() {
        use crate::harness::asm::Arg::{S, V};
        let copied = |to: u8| {
            [
                op("v_mov_b32", V(1), &[k(0)]),
                op("v_writelane_b32", V(1), &[k(-4), k(32)]),
                op("v_mov_b32", V(6), &[k(0)]),
                add_co(8, 2, 1),
                op("v_add_co_ci_u32", V(9), &[S(3), V(6)]),
                op("v_mov_b32", V(to), &[V(8)]),
                op("v_readlane_b32", S(8), &[V(to), k(0)]),
                op("v_readlane_b32", S(9), &[V(9), k(0)]),
            ]
        };
        let (code, load) = table_load(&copied(40));
        let why = load_reads(&code, load, true, 32).unwrap_err();
        assert!(why.contains("written to a wave64's shared VGPR"), "{why}");
        assert!(sound(&copied(20), true, 32).is_some(), "a private copy keeps the floor");
    }

    fn vop3b(name: &str, d: u8, c: u8, src: &[crate::harness::asm::Arg]) -> Vec<u32> {
        let mut words = op(name, crate::harness::asm::Arg::V(d), src);
        words[0] |= u32::from(c) << 8;
        words
    }

    fn carried_at_a_line(between: Vec<Vec<u32>>) -> Option<usize> {
        let (code, load) = carried_load(between, 32);
        let kept = match load_reads(&code, load, true, 256) {
            Ok(Some(base)) => Some(base),
            Ok(None) => panic!("the load reads the program's own code"),
            Err(reason) => refused(&reason),
        };
        let line = (2u64 << 32) - code.len() as u64;
        for base in [0, line] {
            let loaded = cpu_load_on(&code, true, 256, base, &mut Filled);
            if let Some(first) = kept {
                assert!(
                    first as u64 <= loaded && loaded < code.len() as u64,
                    "the analysis keeps the code from {first}, the CPU at base {base:#x} loads from {loaded:#x} \
                     (the code is {:#x} bytes)",
                    code.len()
                );
            }
        }
        kept
    }

    fn carried_load(between: Vec<Vec<u32>>, lane: i32) -> (Vec<u8>, usize) {
        use crate::harness::asm::Arg::{Lit, S, V};
        let ops = cat(&[
            vec![
                op("s_add_u32", S(2), &[S(2), Lit(252)]),
                op("s_addc_u32", S(3), &[S(3), k(0)]),
                op("v_mov_b32", V(1), &[k(0)]),
                op("v_writelane_b32", V(1), &[k(4), k(32)]),
                op("v_mov_b32", V(6), &[k(0)]),
                op("s_mov_b32", S(20), &[Lit(252)]),
                vop3b("v_add_co_u32", 8, 10, &[S(2), V(1)]),
            ],
            between,
            vec![
                vop3b("v_add_co_ci_u32", 9, 12, &[S(3), V(6), S(10)]),
                vop3b("v_sub_co_u32", 8, 14, &[V(8), S(20)]),
                vop3b("v_sub_co_ci_u32", 9, 16, &[V(9), V(6), S(14)]),
                op("v_readlane_b32", S(8), &[V(8), k(lane)]),
                op("v_readlane_b32", S(9), &[V(9), k(lane)]),
            ],
        ]);
        table_load(&ops)
    }

    #[test]
    fn a_wave64_carry_word_copied_over_the_other_pairs_with_nothing() {
        use crate::harness::asm::Arg::{S, V};
        assert_eq!(carried_at_a_line(vec![op("s_mov_b32", S(11), &[S(10)])]), None);
        let copied = || vec![op("s_mov_b32", S(10), &[S(11)])];
        assert_eq!(carried_at_a_line(copied()), None);
        let (code, load) = carried_load(copied(), 0);
        refused(&load_reads(&code, load, true, 256).unwrap_err());
        let table = code.len() as u64 - 256;
        let line = (2u64 << 32) - code.len() as u64;
        assert_eq!(cpu_load_on(&code, true, 256, 0, &mut Filled), table);
        let at_the_line = cpu_load_on(&code, true, 256, line, &mut Filled);
        assert_eq!(at_the_line, table + (1 << 32));
        let through = vec![op("v_mov_b32", V(2), &[S(10)]), op("v_readfirstlane_b32", S(11), &[V(2)])];
        assert_eq!(carried_at_a_line(through), None);
    }

    #[test]
    fn a_wave64_carry_with_its_words_swapped_pairs_with_nothing() {
        use crate::harness::asm::Arg::S;
        let swapped = vec![
            op("s_mov_b32", S(30), &[S(10)]),
            op("s_mov_b32", S(10), &[S(11)]),
            op("s_mov_b32", S(11), &[S(30)]),
        ];
        assert_eq!(carried_at_a_line(swapped), None);
    }

    #[test]
    fn a_wave64_carry_word_from_either_word_pairs_with_nothing() {
        use crate::harness::asm::Arg::S;
        let compare = |b: i32| crate::harness::asm::assemble("s_cmp_eq_u32", None, &[k(0), k(b)], Default::default()).unwrap();
        let picked = vec![compare(0), op("s_cselect_b32", S(11), &[S(10), S(11)])];
        assert_eq!(carried_at_a_line(picked), None);
        let met = vec![compare(1), branch(0xBF85_0000, 1), op("s_mov_b32", S(11), &[S(10)])];
        assert_eq!(carried_at_a_line(met), None);
    }

    #[test]
    fn a_wave64_carry_moved_whole_in_order_keeps_the_floor() {
        use crate::harness::asm::Arg::S;
        let moved = vec![op("s_mov_b64", S(30), &[S(10)]), op("s_mov_b64", S(10), &[S(30)])];
        assert!(carried_at_a_line(moved).is_some(), "a carry moved whole keeps the floor");
        assert!(carried_at_a_line(Vec::new()).is_some(), "the carry as written keeps the floor");
    }

    fn carried_under_exec(wave64: bool, sub: bool, addend: i32, narrow: &[Vec<u32>], back: Vec<u32>) -> (Option<usize>, u64) {
        use crate::harness::asm::Arg::{S, V};
        let (co, ci) = if sub { ("v_sub_co_u32", "v_sub_co_ci_u32") } else { ("v_add_co_u32", "v_add_co_ci_u32") };
        let high = if addend < 0 { -1 } else { 0 };
        let ops = cat(&[
            vec![
                op("s_add_u32", S(2), &[S(2), k(8)]),
                op("s_addc_u32", S(3), &[S(3), k(0)]),
                op("v_mov_b32", V(5), &[k(addend)]),
                op("v_mov_b32", V(6), &[k(high)]),
                vop3b(co, 8, 10, &[S(2), V(5)]),
            ],
            narrow.to_vec(),
            vec![
                vop3b(co, 8, 10, &[S(2), V(5)]),
                back,
                vop3b(ci, 9, 12, &[S(3), V(6), S(10)]),
                op("v_readlane_b32", S(8), &[V(8), k(0)]),
                op("v_readlane_b32", S(9), &[V(9), k(0)]),
            ],
        ]);
        let (code, load) = table_load(&ops);
        let kept = match load_reads(&code, load, wave64, 256) {
            Ok(Some(base)) => Some(base),
            Ok(None) => panic!("the load reads the program's own code"),
            Err(reason) => refused(&reason),
        };
        let loaded = [0, 1 << 32].map(|base| cpu_load_on(&code, wave64, 256, base, &mut Filled));
        if let Some(first) = kept {
            for at in loaded {
                assert!(
                    first as u64 <= at && at < code.len() as u64,
                    "the analysis keeps the code from {first}, the CPU loads from {at:#x} (the code is {:#x} bytes)",
                    code.len()
                );
            }
        }
        (kept, loaded[0])
    }

    fn lane_1_alone(wave64: bool) -> (Vec<Vec<u32>>, [Vec<u32>; 2]) {
        use crate::harness::asm::Arg::S;
        let mov = if wave64 { "s_mov_b64" } else { "s_mov_b32" };
        let narrow = vec![op(mov, S(20), &[S(126)]), op(mov, S(126), &[k(2)])];
        (narrow, [op(mov, S(126), &[k(-1)]), op(mov, S(126), &[S(20)])])
    }

    #[test]
    fn a_carry_or_borrow_out_is_set_in_no_lane_off_and_stays_exact_otherwise() {
        use crate::harness::asm::Arg::{S, V};
        let s_nop = vec![0xBF80_0000];
        for wave64 in [false, true] {
            let (narrow, back) = lane_1_alone(wave64);
            let restored = cat(&[narrow.clone(), vec![back[0].clone()]]);
            let clear_narrow = cat(&[
                vec![
                    op("v_mov_b32", V(6), &[k(1)]),
                    op("s_sub_u32", S(3), &[S(3), k(1)]),
                ],
                narrow.clone(),
            ]);
            // (case, subtract, addend, ops that narrow EXEC, op between the two carries, the load stays exact)
            let mut cases = vec![
                ("every lane on, carry", false, -4, Vec::new(), s_nop.clone(), true),
                ("every lane on, borrow", true, -4, Vec::new(), s_nop.clone(), true),
                ("every lane back on", false, -4, restored, s_nop.clone(), true),
            ];
            for back in back {
                cases.push(("carry set, lanes off", false, -4, narrow.clone(), back.clone(), false));
                cases.push(("borrow set, lanes off", true, -4, narrow.clone(), back.clone(), false));
                cases.push(("carry clear, lanes off", false, 4, clear_narrow.clone(), back, true));
            }
            for (case, sub, addend, narrow, back, exact) in cases {
                let (kept, loaded) = carried_under_exec(wave64, sub, addend, &narrow, back);
                assert_eq!(kept, exact.then_some(loaded as usize), "wave64 {wave64}: {case}");
            }
        }
    }

    #[test]
    fn a_first_lane_read_with_no_lane_on_reads_lane_0() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("s_mov_b32", S(126), &[k(0)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&ops, false, 256);
        let mut on = ops.to_vec();
        on[2] = vec![0xBF80_0000]; // s_nop 0
        let (kept, loaded) = kept_and_loaded(&on, false, 256);
        assert_eq!(kept, Some(loaded as usize));
    }

    fn past_execz(ops: &[Vec<u32>], at: usize) -> Vec<Vec<u32>> {
        let after: usize = ops[at..].iter().map(Vec::len).sum::<usize>() + S_LOAD_S8.len();
        let mut out = ops[..at].to_vec();
        out.push(vec![0xBF88_0000 | after as u32]);
        out.extend_from_slice(&ops[at..]);
        out
    }

    #[test]
    fn exec_past_s_cbranch_execz_is_not_0() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("s_mov_b32", S(106), &[k(1)]),
            op("s_and_saveexec_b32", S(20), &[S(106)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        let (kept, loaded) = kept_and_loaded(&past_execz(&ops, 4), false, 256);
        assert_eq!(kept, Some(loaded as usize));
        let (kept, loaded) = kept_and_loaded(&ops, false, 256);
        assert_eq!(kept.map(|k| k + 4), Some(loaded as usize));
        let mut back = ops.to_vec();
        back.splice(
            4..4,
            [
                op("s_mov_b32", S(21), &[S(126)]),
                op("s_mov_b32", S(126), &[S(20)]),
                op("s_mov_b32", S(126), &[S(21)]),
            ],
        );
        let (kept, loaded) = kept_and_loaded(&past_execz(&back, 4), false, 256);
        assert_eq!(kept, Some(loaded as usize));
    }

    #[test]
    fn a_saved_exec_with_its_words_moved_is_not_proven_not_0() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("s_mov_b32", S(106), &[k(0)]),
            op("s_mov_b32", S(107), &[k(-1)]),
            op("s_and_saveexec_b64", S(20), &[S(106)]),
            op("s_mov_b64", S(22), &[S(126)]),
            op("s_mov_b32", S(23), &[S(22)]),
            op("s_mov_b64", S(126), &[S(22)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&past_execz(&ops, 5), true, 256);
    }

    #[test]
    fn a_wave32_exec_hi_reads_0() {
        use crate::harness::asm::Arg::{S, V};
        let ops = |exec: u8| {
            [
                op("v_mov_b32", V(8), &[S(2)]),
                op("s_add_u32", S(4), &[S(2), k(4)]),
                op("s_mov_b32", S(20), &[S(exec)]),
                op("s_mov_b32", S(126), &[S(20)]),
                op("v_mov_b32", V(8), &[S(4)]),
                op("s_mov_b32", S(126), &[k(-1)]),
                op("v_readlane_b32", S(8), &[V(8), k(0)]),
                op("s_mov_b32", S(9), &[S(3)]),
            ]
        };
        sound(&ops(127), false, 256);
        let (kept, loaded) = kept_and_loaded(&ops(126), false, 256);
        assert_eq!(kept, Some(loaded as usize));
        let added = [op("s_add_u32", S(8), &[S(2), S(127)]), op("s_mov_b32", S(9), &[S(3)])];
        let (kept, loaded) = kept_and_loaded(&added, false, 256);
        assert_eq!(kept, Some(loaded as usize));
    }

    #[test]
    fn a_relative_vgpr_read_may_read_any_vgpr() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("v_mov_b32", V(9), &[S(3)]),
            op("s_mov_b32", S(124), &[k(8)]),
            op("v_movrels_b32", V(20), &[V(0)]),
            op("v_movrels_b32", V(21), &[V(1)]),
            op("v_readlane_b32", S(8), &[V(20), k(0)]),
            op("v_readlane_b32", S(9), &[V(21), k(0)]),
        ];
        let (code, load) = table_load(&ops);
        assert_eq!(cpu_load(&code, false, 256), code.len() as u64 - 256, "the CPU loads the table's first word");
        let why = load_reads(&code, load, false, 256).expect_err("the load is from the program's own code");
        assert!(why.contains("v_movrels_b32"), "{why}");
    }

    #[test]
    fn a_lane_a_write_leaves_keeps_what_it_held() {
        use crate::harness::asm::Arg::{S, V};
        let dpp_mov = |d: u32| vec![0x7E00_02FA | d << 17, 0x0F01_1105]; // v_mov_b32 vD, v5 row_shr:1 row_mask:0
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("v_mov_b32", V(9), &[S(3)]),
            dpp_mov(8),
            dpp_mov(9),
            op("v_readlane_b32", S(8), &[V(8), k(0)]),
            op("v_readlane_b32", S(9), &[V(9), k(0)]),
        ];
        let (code, load) = table_load(&ops);
        assert_eq!(cpu_load(&code, false, 256), code.len() as u64 - 256, "the CPU loads the table's first word");
        let why = load_reads(&code, load, false, 256).expect_err("the load is from the program's own code");
        assert!(why.contains("v_mov_b32"), "{why}");
    }

    #[test]
    fn a_carry_out_into_exec_writes_exec() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("v_mov_b32", V(1), &[k(0)]),
            vec![0xD70F_7E02, 128 | (256 + 1) << 9],
            op("v_mov_b32", V(8), &[S(4)]),
            op("s_mov_b32", S(126), &[k(-1)]),
            op("v_readlane_b32", S(8), &[V(8), k(0)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&ops, false, 256);
    }

    #[test]
    fn a_wave32_saveexec_into_exec_hi_writes_exec_lo() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("s_mov_b32", S(20), &[k(0)]),
            op("s_and_saveexec_b32", S(127), &[S(20)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&ops, false, 256);
    }

    #[test]
    fn a_wave32_wrexec_into_exec_hi_writes_exec_lo() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("s_mov_b32", S(20), &[k(-1)]),
            op("s_andn2_wrexec_b32", S(127), &[S(20)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&ops, false, 256);
    }

    #[test]
    fn a_scalar_load_into_exec_writes_exec() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            vec![0xF400_1F81, 0xFA00_0000],
            op("v_mov_b32", V(8), &[S(4)]),
            op("s_mov_b32", S(126), &[k(-1)]),
            op("v_readlane_b32", S(8), &[V(8), k(0)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        let (code, load) = table_load(&ops);
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let sites = track(&cfg, &code, false, true, 256, &[], &[(Root::ProgramCounter, Some(code.len()))]).unwrap();
        let (first, loaded) = (sites[&load].lowest, cpu_load(&code, false, 256));
        assert!(first as u64 <= loaded, "the analysis keeps the code from {first}, the CPU loads from {loaded}");
    }

    #[test]
    fn a_conversion_of_an_address_is_derived_from_it() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("v_mov_b32", V(9), &[S(3)]),
            op("v_cvt_f32_u32", V(8), &[V(8)]),
            op("v_cvt_u32_f32", V(8), &[V(8)]),
            op("v_cvt_f32_u32", V(9), &[V(9)]),
            op("v_cvt_u32_f32", V(9), &[V(9)]),
            op("v_readlane_b32", S(8), &[V(8), k(0)]),
            op("v_readlane_b32", S(9), &[V(9), k(0)]),
        ];
        let (code, load) = table_load(&ops);
        assert_eq!(cpu_load(&code, false, 256), code.len() as u64 - 256, "the CPU loads the table's first word");
        let why = load_reads(&code, load, false, 256).expect_err("the load is from the program's own code");
        assert!(why.contains("v_cvt_f32_u32"), "{why}");
    }

    #[test]
    fn a_16_bit_write_keeps_the_high_half_it_leaves() {
        use crate::harness::asm::Arg::{Lit, S, V};
        let ops = |low: u32| {
            [
                op("v_mov_b32", V(8), &[S(2)]),
                op("v_mov_b32", V(9), &[S(3)]),
                op("v_mov_b32", V(20), &[Lit(low)]),
                op("v_mov_b32", V(21), &[k(0)]),
                op("v_lshlrev_b16", V(8), &[k(0), V(20)]),
                op("v_lshlrev_b16", V(9), &[k(0), V(21)]),
                op("v_readlane_b32", S(8), &[V(8), k(0)]),
                op("v_readlane_b32", S(9), &[V(9), k(0)]),
            ]
        };
        let (code, _) = table_load(&ops(0));
        let table = code.len() as u32 - 256;
        let (code, load) = table_load(&ops(table + 16));
        assert_eq!(cpu_load(&code, false, 256), u64::from(table) + 16, "the CPU loads the table's fifth word");
        let why = load_reads(&code, load, false, 256).expect_err("the load is from the program's own code");
        assert!(why.contains("v_lshlrev_b16"), "{why}");
    }

    #[test]
    fn a_vector_multiply_add_into_an_address_is_derived_from_it() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("v_mov_b32", V(9), &[S(3)]),
            op("v_fmac_f32", V(8), &[k(0), V(0)]),
            op("v_fmac_f32", V(9), &[k(0), V(0)]),
            op("v_readlane_b32", S(8), &[V(8), k(0)]),
            op("v_readlane_b32", S(9), &[V(9), k(0)]),
        ];
        let (code, load) = table_load(&ops);
        assert!(cpu_load(&code, false, 256) < code.len() as u64, "the CPU loads the program's own code");
        let why = load_reads(&code, load, false, 256).expect_err("the load is from the program's own code");
        assert!(why.contains("v_fmac_f32"), "{why}");
    }

    #[test]
    fn exec_put_back_after_v_cmpx_is_the_exec_saved() {
        use crate::harness::asm::Arg::{S, V};
        use crate::harness::asm::{Mods, assemble};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("v_mov_b32", V(1), &[k(0)]),
            op("s_mov_b32", S(106), &[k(1)]),
            op("s_and_saveexec_b32", S(20), &[S(106)]),
            op("s_mov_b32", S(22), &[S(126)]),
            assemble("v_cmpx_eq_u32", None, &[k(1), V(1)], Mods::default()).unwrap(),
            op("s_mov_b32", S(126), &[S(22)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&past_execz(&ops, 5), false, 256);
    }

    #[test]
    fn a_saved_exec_overwritten_by_a_compare_is_not_the_exec_saved() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("v_mov_b32", V(1), &[k(0)]),
            op("s_mov_b32", S(106), &[k(1)]),
            op("s_and_saveexec_b32", S(20), &[S(106)]),
            op("s_mov_b32", S(22), &[S(126)]),
            op("v_cmp_eq_u32", S(22), &[k(1), V(1)]),
            op("s_mov_b32", S(126), &[S(22)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&past_execz(&ops, 5), false, 256);
    }

    #[test]
    fn a_wave64_exec_with_only_its_low_word_put_back_is_not_proven_not_0() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("s_mov_b32", S(106), &[k(1)]),
            op("s_mov_b32", S(107), &[k(0)]),
            op("s_and_saveexec_b64", S(20), &[S(106)]),
            op("s_mov_b64", S(22), &[S(126)]),
            op("s_mov_b64", S(126), &[k(0)]),
            op("s_mov_b32", S(126), &[S(22)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("v_readfirstlane_b32", S(8), &[V(8)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&past_execz(&ops, 5), true, 256);
    }

    #[test]
    fn a_saveexec_reads_its_source_before_it_saves_exec_there() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("v_mov_b32", V(8), &[S(2)]),
            op("v_mov_b32", V(9), &[S(4)]),
            op("s_mov_b32", S(106), &[k(1)]),
            op("s_and_saveexec_b32", S(20), &[S(106)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("s_mov_b32", S(22), &[k(-1)]),
            op("s_or_saveexec_b32", S(22), &[S(22)]),
            op("v_mov_b32", V(9), &[V(8)]),
            op("v_readlane_b32", S(8), &[V(9), k(1)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        let (kept, loaded) = kept_and_loaded(&ops, false, 256);
        assert_eq!(kept, Some(loaded as usize));
    }

    const STORE_TAIL: usize = 6;

    fn stores_the_base(ops: &[Vec<u32>], full: bool, exec: u32) -> (Result<(), String>, bool) {
        use crate::gfx10::exec::{EXEC, Machine, Program, Wave};
        use crate::harness::asm::Arg::{Lit, S, V};
        let mut words = vec![
            0xBEDA_1F00, // s_getpc_b64 s[90:91]
            0x805A_FF5A, // s_add_u32 s90, s90, lit
            0,
            0x825B_805B, // s_addc_u32 s91, s91, 0
        ];
        words.extend(ops.iter().flatten());
        words.extend(op("v_mul_legacy_f32", V(0), &[Lit(0x3CAA_AAAB), S(90)]));
        words.extend(op("v_mov_b32", V(20), &[k(0)]));
        let store = 4 * words.len();
        words.extend(crate::harness::asm::assemble("ds_write_b32", None, &[V(20), V(0)], Default::default()).unwrap());
        assert_eq!(store / 4 + 2 - STORE_TAIL, 4 + ops.iter().map(Vec::len).sum::<usize>());
        words.push(S_ENDPGM);
        let base = 4 * words.len() as u32;
        words[2] = base - 4;
        words.extend(0..TABLE_WORDS);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        let refused = match analyze_with(&cfg, &code, false, full, 256, &[], &[]) {
            Ok(_) => Ok(()),
            Err(SpirvError::CodeAddress { offset, reason }) if offset == store => Err(reason),
            Err(e) => panic!("{e}"),
        };
        let program = Program::new(&code, false).unwrap();
        let mut wave = Wave::new(64);
        wave.s[usize::from(EXEC)] = exec;
        let mut host = Nothing;
        let mut machine = Machine::new(&program, wave, &mut host);
        machine.run().unwrap();
        let s = machine.wave.s;
        (refused, s[90] == base && s[usize::from(EXEC)] != 0)
    }

    fn to_the_end(ops: &[Vec<u32>], at: usize) -> Vec<Vec<u32>> {
        let after: usize = ops[at..].iter().map(Vec::len).sum::<usize>() + STORE_TAIL;
        let mut out = ops[..at].to_vec();
        out.push(vec![0xBF88_0000 | after as u32]);
        out.extend_from_slice(&ops[at..]);
        out
    }

    fn written_where_on(before: &[Vec<u32>], and: u8) -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::{Code, S, V};
        let mut ops = before.to_vec();
        ops.push(op("s_and_saveexec_b32", S(12), &[S(and)]));
        ops.push(vec![0xBF88_0002]); // s_cbranch_execz past the next two
        ops.push(op("v_mov_b32", V(25), &[Code(242)]));
        ops.push(op("v_readfirstlane_b32", S(90), &[V(25)]));
        ops.push(op("s_mov_b32", S(126), &[S(12)]));
        ops
    }

    #[test]
    fn exec_anded_with_an_exec_its_chain_extends_stays_as_it_was() {
        use crate::harness::asm::Arg::S;
        let ops = [
            op("s_mov_b32", S(92), &[S(126)]),
            op("s_mov_b32", S(106), &[k(3)]),
            op("s_and_saveexec_b32", S(20), &[S(106)]),
        ];
        let (refused, base) = stores_the_base(&to_the_end(&written_where_on(&ops, 92), 3), true, u32::MAX);
        assert!(!base, "the CPU writes the table's base");
        assert_eq!(refused, Ok(()));
    }

    #[test]
    fn exec_anded_with_the_first_exec_of_a_wave_with_lanes_off_may_be_0() {
        use crate::harness::asm::Arg::S;
        let ops = [
            op("s_mov_b32", S(92), &[S(126)]),
            op("s_mov_b32", S(126), &[k(-1)]),
            op("s_mov_b32", S(106), &[k(1)]),
            op("s_and_saveexec_b32", S(20), &[S(106)]),
        ];
        let (refused, base) = stores_the_base(&to_the_end(&written_where_on(&ops, 92), 4), false, !1);
        assert!(base, "the CPU writes the table's base");
        refused.expect_err("the store exposes the table base");
    }

    #[test]
    fn exec_anded_with_an_exec_saved_deeper_may_be_0() {
        use crate::harness::asm::Arg::{S, V};
        use crate::harness::asm::{Mods, assemble};
        let ops = [
            op("v_mov_b32", V(1), &[k(0)]),
            op("s_mov_b32", S(22), &[S(126)]),
            assemble("v_cmpx_eq_u32", None, &[k(1), V(1)], Mods::default()).unwrap(),
            op("s_mov_b32", S(21), &[S(126)]),
            op("s_mov_b32", S(126), &[S(22)]),
        ];
        let (refused, base) = stores_the_base(&written_where_on(&ops, 21), true, u32::MAX);
        assert!(base, "the CPU writes the table's base");
        refused.expect_err("the store exposes the table base");
    }

    #[test]
    fn exec_anded_with_a_mask_within_an_exec_its_chain_extends_may_be_0() {
        use crate::harness::asm::Arg::{S, V};
        use crate::harness::asm::{Mods, assemble};
        let ops = [
            op("v_mov_b32", V(1), &[k(0)]),
            op("s_mov_b32", S(22), &[S(126)]),
            assemble("v_cmpx_eq_u32", None, &[k(1), V(1)], Mods::default()).unwrap(),
            op("s_mov_b32", S(23), &[S(126)]),
            op("s_mov_b32", S(126), &[S(22)]),
            assemble("v_cmpx_eq_u32", None, &[k(2), V(1)], Mods::default()).unwrap(),
            op("s_mov_b32", S(24), &[S(126)]),
            op("s_mov_b32", S(126), &[S(22)]),
            op("s_cmp_lg_u32", S(0), &[S(5), S(5)]),
            op("s_cselect_b32", S(23), &[S(23), S(24)]),
        ];
        let (refused, base) = stores_the_base(&written_where_on(&ops, 23), true, u32::MAX);
        assert!(base, "the CPU writes the table's base");
        refused.expect_err("the store exposes the table base");
    }

    #[test]
    fn a_saveexec_ands_the_source_it_reads_not_the_exec_it_saves_there() {
        use crate::harness::asm::Arg::S;
        let ops = [op("s_mov_b32", S(12), &[k(0)])];
        let (refused, base) = stores_the_base(&written_where_on(&ops, 12), true, u32::MAX);
        assert!(base, "the CPU writes the table's base");
        refused.expect_err("the store exposes the table base");
    }

    const OTHER_BASE: u64 = 0x1_F000_0004;

    fn branch(op: u32, words: i32) -> Vec<u32> {
        vec![op | u32::from(words as u16)]
    }

    fn words(ops: &[Vec<u32>]) -> usize {
        ops.iter().map(Vec::len).sum()
    }

    fn cat(parts: &[Vec<Vec<u32>>]) -> Vec<Vec<u32>> {
        parts.iter().flatten().cloned().collect()
    }

    fn lds_v(v: u8) -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::V;
        vec![
            op("v_mov_b32", V(20), &[k(0)]),
            crate::harness::asm::assemble("ds_write_b32", None, &[V(20), V(v)], Default::default()).unwrap(),
        ]
    }

    fn lds_s(s: u8) -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::{S, V};
        let mut o = vec![op("v_mov_b32", V(1), &[S(s)])];
        o.extend(lds_v(1));
        o
    }

    fn lds_s90() -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::{Lit, S, V};
        let mut o = vec![op("v_mul_legacy_f32", V(0), &[Lit(0x3CAA_AAAB), S(90)])];
        o.extend(lds_v(0));
        o
    }

    fn s90_where_on() -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::{Code, S, V};
        vec![
            branch(0xBF88_0000, 2),
            op("v_mov_b32", V(25), &[Code(242)]),
            op("v_readfirstlane_b32", S(90), &[V(25)]),
        ]
    }

    fn pc_seen(
        ops: &[Vec<u32>],
        wave64: bool,
        host: &mut dyn crate::gfx10::exec::Host,
    ) -> (Option<&'static str>, bool) {
        use crate::gfx10::exec::{EXEC, Machine, Program, Wave};
        let mut words = vec![0xBEDA_1F00u32];
        words.extend(ops.iter().flatten());
        words.push(S_ENDPGM);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let program = Program::new(&code, wave64).unwrap();
        let cfg = Cfg::build(&code, wave64, 0).unwrap();
        let refused_at = match analyze_with(&cfg, &code, wave64, true, 256, &[], &[]) {
            Ok(_) => None,
            Err(SpirvError::CodeAddress { offset, .. }) => {
                let i = program.index(offset).expect("refusal is at an instruction");
                Some(program.insts[i].name().expect("known opcode"))
            }
            Err(e) => panic!("{e}"),
        };
        let mut run = |base| {
            let mut wave = Wave::new(256);
            wave.s[usize::from(EXEC)] = u32::MAX;
            wave.s[usize::from(EXEC) + 1] = if wave64 { u32::MAX } else { 0 };
            let mut m = Machine::new(&program, wave, host);
            m.code_base = base;
            let trap = m.run().err();
            let exports: Vec<_> = m.fx.exports.iter().map(|(t, s)| (*t, s.lanes, s.values[0])).collect();
            let writes: Vec<_> = m.fx.writes.iter().map(|(a, (b, _, _))| (*a, *b)).collect();
            (trap, m.wave.lds[..8].to_vec(), exports, m.fx.messages, writes)
        };
        (refused_at, run(0) != run(OTHER_BASE))
    }

    #[track_caller]
    fn assert_pc_refused(
        ops: &[Vec<u32>],
        wave64: bool,
        host: &mut dyn crate::gfx10::exec::Host,
        instruction: &str,
    ) {
        let (refused_at, differs) = pc_seen(ops, wave64, host);
        assert!(differs, "the interpreter must observe the changed PC");
        assert_eq!(refused_at, Some(instruction));
    }

    fn not_accepted_where_seen(ops: &[Vec<u32>], wave64: bool) {
        let (refused_at, differs) = pc_seen(ops, wave64, &mut Nothing);
        assert!(refused_at.is_some() || !differs, "accepted a PC-dependent output");
    }

    fn anded_after(write: Vec<u32>) -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::S;
        let tail = cat(&[
            vec![op("s_and_saveexec_b64", S(12), &[S(30)])],
            s90_where_on(),
            vec![op("s_mov_b64", S(126), &[S(20)])],
            lds_s90(),
        ]);
        cat(&[
            vec![
                op("s_mov_b32", S(106), &[k(1)]),
                op("s_mov_b32", S(107), &[k(0)]),
                op("s_and_saveexec_b64", S(20), &[S(106)]),
                op("s_mov_b64", S(30), &[S(126)]),
                op("s_mov_b64", S(126), &[S(20)]),
                write,
                branch(0xBF88_0000, words(&tail) as i32),
            ],
            tail,
        ])
    }

    #[test]
    fn wave64_andn2_writes_exec_lo_alone() {
        use crate::harness::asm::Arg::S;
        for name in ["s_andn2_wrexec_b32", "s_andn2_saveexec_b32"] {
            let ops = anded_after(op(name, S(40), &[S(30)]));
            assert_pc_refused(&ops, true, &mut Nothing, "ds_write_b32");
        }
    }

    #[test]
    fn a_wave64_or_saveexec_b32_puts_back_exec_lo_alone() {
        use crate::harness::asm::Arg::{S, V};
        let ops = [
            op("v_mov_b32", V(8), &[S(2)]),
            op("s_add_u32", S(4), &[S(2), k(4)]),
            op("s_mov_b64", S(20), &[S(126)]),
            op("s_mov_b32", S(106), &[k(1)]),
            op("s_mov_b32", S(107), &[k(0)]),
            op("s_and_saveexec_b64", S(22), &[S(106)]),
            op("s_or_saveexec_b32", S(24), &[S(20)]),
            op("v_mov_b32", V(8), &[S(4)]),
            op("s_mov_b64", S(126), &[S(20)]),
            op("v_readlane_b32", S(8), &[V(8), k(32)]),
            op("s_mov_b32", S(9), &[S(3)]),
        ];
        sound(&ops, true, 256);
    }

    #[test]
    fn a_wave64_or_saveexec_b32_of_a_mask_proven_not_0_may_leave_exec_0() {
        use crate::harness::asm::Arg::{S, V};
        use crate::harness::asm::{Mods, assemble};
        let tail = cat(&[s90_where_on(), vec![op("s_mov_b64", S(126), &[S(20)])], lds_s90()]);
        let mid = cat(&[
            vec![
                op("s_mov_b64", S(30), &[S(126)]),
                op("v_mov_b32", V(1), &[k(0)]),
                assemble("v_cmpx_eq_u32", None, &[k(1), V(1)], Mods::default()).unwrap(),
                op("s_or_saveexec_b32", S(40), &[S(30)]),
            ],
            tail,
        ]);
        let ops = cat(&[
            vec![
                op("s_mov_b32", S(106), &[k(0)]),
                op("s_mov_b32", S(107), &[k(-1)]),
                op("s_and_saveexec_b64", S(20), &[S(106)]),
                branch(0xBF88_0000, words(&mid) as i32),
            ],
            mid,
        ]);
        assert_pc_refused(&ops, true, &mut Nothing, "ds_write_b32");
    }

    #[test]
    fn a_loop_back_edge_that_zeroes_exec_reaches_the_execz_target() {
        use crate::harness::asm::Arg::S;
        let ops = cat(&[
            vec![
                branch(0xBF88_0000, 2),
                op("s_mov_b32", S(126), &[k(0)]),
                branch(0xBF82_0000, -3),
                op("s_mov_b32", S(126), &[k(-1)]),
            ],
            lds_s90(),
        ]);
        not_accepted_where_seen(&ops, false);
    }

    #[test]
    fn a_loop_back_edge_that_zeroes_exec_reaches_the_execnz_fallthrough() {
        use crate::harness::asm::Arg::S;
        let fall = cat(&[vec![op("s_mov_b32", S(126), &[k(-1)])], lds_s90(), vec![vec![S_ENDPGM]]]);
        let n = words(&fall) as i32;
        let ops = cat(&[
            vec![branch(0xBF89_0000, n)],
            fall,
            vec![op("s_mov_b32", S(126), &[k(0)]), branch(0xBF82_0000, -(n + 3))],
        ]);
        not_accepted_where_seen(&ops, false);
    }

    #[test]
    fn an_execz_target_reached_by_another_branch_keeps_exec_unproven() {
        use crate::harness::asm::Arg::S;
        let ops = cat(&[
            vec![
                op("s_mov_b32", S(5), &[k(0)]),
                op("s_cmp_eq_u32", S(0), &[S(5), k(0)]),
                branch(0xBF85_0000, 3),
            ],
            s90_where_on(),
            lds_s90(),
        ]);
        not_accepted_where_seen(&ops, false);
    }

    #[test]
    fn exec_0_on_one_path_into_a_join_is_not_proven_not_0() {
        use crate::harness::asm::Arg::S;
        let ops = cat(&[
            vec![
                op("s_mov_b32", S(5), &[k(0)]),
                op("s_cmp_eq_u32", S(0), &[S(5), k(0)]),
                branch(0xBF85_0000, 1),
                branch(0xBF82_0000, 1),
                op("s_mov_b32", S(126), &[k(0)]),
            ],
            s90_where_on(),
            vec![op("s_mov_b32", S(126), &[k(-1)])],
            lds_s90(),
        ]);
        not_accepted_where_seen(&ops, false);
    }

    #[test]
    fn a_wave64_saved_exec_with_its_words_swapped_is_not_the_exec_saved() {
        use crate::harness::asm::Arg::S;
        let tail = cat(&[
            vec![op("s_and_saveexec_b64", S(12), &[S(30)])],
            s90_where_on(),
            vec![op("s_mov_b64", S(126), &[S(20)])],
            lds_s90(),
        ]);
        let mid = cat(&[
            vec![
                op("s_mov_b64", S(30), &[S(126)]),
                op("s_xor_b32", S(30), &[S(30), S(31)]),
                op("s_xor_b32", S(31), &[S(31), S(30)]),
                op("s_xor_b32", S(30), &[S(30), S(31)]),
            ],
            tail,
        ]);
        let ops = cat(&[
            vec![
                op("s_mov_b32", S(106), &[k(0)]),
                op("s_mov_b32", S(107), &[k(-1)]),
                op("s_and_saveexec_b64", S(20), &[S(106)]),
                branch(0xBF88_0000, words(&mid) as i32),
            ],
            mid,
        ]);
        not_accepted_where_seen(&ops, true);
    }

    #[test]
    fn a_wave32_s_mov_b64_into_s125_writes_exec_lo() {
        use crate::harness::asm::Arg::S;
        let ops = cat(&[
            vec![op("s_mov_b64", S(125), &[k(0)])],
            s90_where_on(),
            vec![op("s_mov_b32", S(126), &[k(-1)])],
            lds_s90(),
        ]);
        not_accepted_where_seen(&ops, false);
    }

    #[test]
    fn s_cselect_depends_on_the_pc_through_carry_or_compare() {
        use crate::harness::asm::Arg::{Lit, S};
        for condition in [
            op("s_add_u32", S(4), &[S(90), Lit(0xF000_0000)]),
            op("s_cmp_lg_u32", S(0), &[S(91), k(0)]),
        ] {
            let ops = cat(&[vec![condition, op("s_cselect_b32", S(5), &[k(1), k(0)])], lds_s(5)]);
            assert_pc_refused(&ops, false, &mut Nothing, "ds_write_b32");
        }
    }

    #[test]
    fn a_branch_on_a_compare_of_the_pc_is_refused() {
        use crate::harness::asm::Arg::S;
        let ops = cat(&[
            vec![
                op("s_mov_b32", S(5), &[k(0)]),
                op("s_cmp_lg_u32", S(0), &[S(91), k(0)]),
                branch(0xBF84_0000, 1),
                op("s_mov_b32", S(5), &[k(1)]),
            ],
            lds_s(5),
        ]);
        assert_pc_refused(&ops, false, &mut Nothing, "s_cbranch_scc0");
    }

    #[test]
    fn v_cndmask_depends_on_the_pc_through_carry_or_compare() {
        use crate::harness::asm::Arg::{Lit, S, V};
        for condition in [
            vec![op("v_cmp_ne_u32", S(106), &[S(91), k(0)])],
            vec![op("v_mov_b32", V(3), &[Lit(0xF000_0000)]), add_co(2, 90, 3)],
        ] {
            let select = op("v_cndmask_b32", V(1), &[k(0), k(1), S(106)]);
            let ops = cat(&[condition, vec![select], lds_v(1)]);
            assert_pc_refused(&ops, false, &mut Nothing, "ds_write_b32");
        }
    }

    #[test]
    fn exec_written_from_the_pc_and_read_back_is_refused() {
        use crate::harness::asm::Arg::S;
        let ops = cat(&[
            vec![
                op("s_mov_b32", S(126), &[S(90)]),
                op("s_mov_b32", S(5), &[S(126)]),
                op("s_mov_b32", S(126), &[k(-1)]),
            ],
            lds_s(5),
        ]);
        assert_pc_refused(&ops, false, &mut Nothing, "s_mov_b32");
    }

    #[test]
    fn exec_written_from_the_pc_picks_no_lanes_to_store() {
        use crate::harness::asm::Arg::{S, V};
        let ops = cat(&[vec![op("s_mov_b32", S(126), &[S(91)]), op("v_mov_b32", V(1), &[k(7)])], lds_v(1)]);
        assert_pc_refused(&ops, false, &mut Nothing, "s_mov_b32");
    }

    #[test]
    fn an_export_of_the_pc_is_refused() {
        use crate::harness::asm::Arg::{S, V};
        let ops = vec![op("v_mov_b32", V(1), &[S(90)]), vec![0xF800_1801, 0x0000_0001]];
        assert_pc_refused(&ops, false, &mut Nothing, "exp");
    }

    #[test]
    fn m0_from_the_pc_makes_a_relative_vgpr_read_derived_from_it() {
        use crate::harness::asm::Arg::{S, V};
        use crate::harness::asm::{Mods, assemble};
        let ops = cat(&[
            vec![
                op("s_and_b32", S(124), &[S(90), k(4)]),
                op("v_mov_b32", V(30), &[k(1)]),
                op("v_mov_b32", V(34), &[k(2)]),
                assemble("v_movrels_b32", Some(V(1)), &[V(30)], Mods::default()).unwrap(),
            ],
            lds_v(1),
        ]);
        assert_pc_refused(&ops, false, &mut Nothing, "ds_write_b32");
    }

    #[test]
    fn a_lane_picked_by_the_pc_makes_v_readlane_derived_from_it() {
        use crate::harness::asm::Arg::{S, V};
        let ops = cat(&[
            vec![
                op("v_mov_b32", V(30), &[k(0)]),
                op("v_writelane_b32", V(30), &[k(9), k(4)]),
                op("s_and_b32", S(6), &[S(90), k(4)]),
                op("v_readlane_b32", S(5), &[V(30), S(6)]),
            ],
            lds_s(5),
        ]);
        assert_pc_refused(&ops, false, &mut Nothing, "ds_write_b32");
    }

    #[test]
    fn a_call_with_its_return_address_into_exec_is_refused() {
        use crate::harness::asm::Arg::{Code, S};
        use crate::harness::asm::{Mods, assemble};
        let ops = cat(&[
            vec![assemble("s_call_b64", Some(S(126)), &[Code(0)], Mods::default()).unwrap()],
            vec![op("s_mov_b32", S(5), &[S(126)])],
            lds_s(5),
        ]);
        assert_pc_refused(&ops, false, &mut Filled, "s_call_b64");
    }

    #[test]
    fn a_wave32_call_into_s125_writes_exec_lo_and_is_refused() {
        use crate::harness::asm::Arg::{Code, S, V};
        use crate::harness::asm::{Mods, assemble};
        let ops = cat(&[
            vec![assemble("s_call_b64", Some(S(125)), &[Code(0)], Mods::default()).unwrap()],
            vec![op("v_mov_b32", V(1), &[k(7)])],
            lds_v(1),
        ]);
        assert_pc_refused(&ops, false, &mut Filled, "s_call_b64");
    }

    fn reached_by_a_dead_branch_and(jump: Vec<Vec<u32>>) -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::{Lit, S};
        let calc = |t: u32| vec![op("s_add_u32", S(92), &[S(90), Lit(t)]), op("s_addc_u32", S(93), &[S(91), k(0)])];
        let body = words(&calc(0)) + words(&jump);
        let t = 4 * (1 + 5 + body);
        let mut ops = vec![
            op("s_mov_b32", S(5), &[k(0)]),
            op("s_cmp_eq_u32", S(0), &[S(5), k(1)]),
            op("s_mov_b32", S(6), &[k(0)]),
            branch(0xBF85_0000, body as i32 + 1),
            op("s_mov_b32", S(6), &[S(90)]),
        ];
        ops.extend(calc((t - 4) as u32));
        ops.extend(jump);
        ops.extend(lds_s(6));
        ops
    }

    fn carry_in_a_constant(clamp: bool) -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::S;
        cat(&[
            vec![
                op("s_mov_b32", S(106), &[S(90)]),
                vec![0xD528_0A01 | u32::from(clamp) << 15, 0x0201_0080],
                op("v_readlane_b32", S(5), &[crate::harness::asm::Arg::V(1), k(3)]),
            ],
            lds_s(5),
        ])
    }

    #[test]
    fn a_constant_carry_in_reads_vcc_with_or_without_clamping() {
        for clamp in [false, true] {
            assert_pc_refused(&carry_in_a_constant(clamp), false, &mut Filled, "ds_write_b32");
        }
    }

    #[test]
    fn src_lds_direct_reads_m0() {
        use crate::harness::asm::Arg::{Code, S, V};
        let ops = cat(&[vec![op("s_mov_b32", S(124), &[S(90)]), op("v_mov_b32", V(1), &[Code(254)])], lds_v(1)]);
        assert_eq!(pc_seen(&ops, false, &mut Filled).0, Some("ds_write_b32"));
    }

    #[test]
    fn the_registers_a_valu_reads_unnamed() {
        let vcc32 = Operand::Scalar { code: 106, dwords: 1 };
        let vcc64 = Operand::Scalar { code: 106, dwords: 2 };
        let (s, v, c) = (Operand::Scalar { code: 4, dwords: 1 }, Operand::Vector { reg: 1, dwords: 1 }, Operand::Const(128));
        let valu = |src: Vec<Operand>| Valu { src, ..Default::default() };
        assert_eq!(implicit_reads("v_cndmask_b32", &valu(vec![s, v]), false), vec![vcc32]);
        assert_eq!(implicit_reads("v_cndmask_b32", &valu(vec![s, v]), true), vec![vcc64]);
        assert_eq!(implicit_reads("v_cndmask_b32", &valu(vec![s, v, s]), false), vec![]);
        for name in ["v_add_co_ci_u32", "v_sub_co_ci_u32", "v_subrev_co_ci_u32"] {
            assert_eq!(implicit_reads(name, &valu(vec![c, v, c]), false), vec![vcc32], "{name}");
            assert_eq!(implicit_reads(name, &valu(vec![c, v, v]), true), vec![vcc64], "{name}");
            assert_eq!(implicit_reads(name, &valu(vec![c, v, s]), false), vec![], "{name}");
        }
        assert_eq!(implicit_reads("v_div_fmas_f32", &valu(vec![v, v, v]), false), vec![vcc32]);
        assert_eq!(implicit_reads("v_add_co_u32", &valu(vec![v, v]), false), vec![]);
    }

    #[test]
    fn indirect_jumps_to_unproven_targets_are_refused() {
        for (name, jump) in [
            ("s_setpc_b64", vec![vec![0xBE80_2000 | 92]]),
            ("s_swappc_b64", vec![vec![0xBEDE_215C], vec![S_ENDPGM]]),
        ] {
            assert_pc_refused(&reached_by_a_dead_branch_and(jump), false, &mut Filled, name);
        }
    }

    #[test]
    fn v_cmpx_preserves_the_sgpr_destination_in_both_encodings() {
        use crate::harness::asm::Arg::{S, V};
        use crate::harness::asm::{Sdwa, assemble_sdwa};
        let args = [V(1), V(1)];
        let mut sdwa = assemble_sdwa("v_cmpx_eq_u32", None, &args, Sdwa { sel: [6, 6], ..Sdwa::default() }).unwrap();
        sdwa[1] |= 1 << 15 | 5 << 8;
        for cmpx in [op("v_cmpx_eq_u32", S(5), &args), sdwa] {
            let ops = cat(&[vec![op("s_mov_b32", S(5), &[S(90)]), op("v_mov_b32", V(1), &[k(0)]), cmpx], lds_s(5)]);
            assert_pc_refused(&ops, false, &mut Filled, "ds_write_b32");
        }
    }

    #[test]
    fn a_buffer_load_with_tfe_leaves_its_status_register() {
        use crate::harness::asm::Arg::{S, V};
        let ops = cat(&[
            vec![
                op("v_mov_b32", V(2), &[S(90)]),
                op("s_mov_b32", S(4), &[k(0)]),
                op("s_mov_b32", S(5), &[k(0)]),
                op("s_mov_b32", S(6), &[k(0)]),
                op("s_mov_b32", S(7), &[k(0)]),
                vec![0xE030_0100, 0x8081_0100],
            ],
            lds_v(2),
        ]);
        assert_pc_refused(&ops, false, &mut Filled, "ds_write_b32");
    }

    fn descriptor_at_0(w2: Vec<u32>, w3: Vec<u32>) -> Vec<Vec<u32>> {
        use crate::harness::asm::Arg::S;
        vec![op("s_mov_b32", S(4), &[k(0)]), op("s_mov_b32", S(5), &[k(0)]), w2, w3]
    }

    #[test]
    fn buffer_descriptor_metadata_from_the_pc_is_refused() {
        use crate::harness::asm::Arg::{Code, Lit, S};
        let mubuf = || cat(&[vec![vec![0xE030_0100, 0x8001_0100]], lds_v(1)]);
        let s_buffer = cat(&[vec![vec![0xF420_0202, 0xFA00_0100]], lds_s(8)]);
        let cases = [
            ("buffer_load_dword", op("s_mov_b32", S(6), &[S(90)]), op("s_mov_b32", S(7), &[Lit(0x3000_0000)]), mubuf()),
            ("buffer_load_dword", op("s_mov_b32", S(6), &[Lit(0x1000)]), op("s_lshl_b32", S(7), &[S(91), Code(128 + 28)]), mubuf()),
            ("s_buffer_load_dword", op("s_mov_b32", S(6), &[S(90)]), op("s_mov_b32", S(7), &[k(0)]), s_buffer),
        ];
        for (instruction, w2, w3, access) in cases {
            let ops = cat(&[descriptor_at_0(w2, w3), access]);
            assert_pc_refused(&ops, false, &mut Filled, instruction);
        }
    }

    #[test]
    fn a_loop_that_lowers_an_address_by_a_constant_settles_and_is_refused() {
        use crate::harness::asm::Arg::{Lit, S};
        let ops = vec![
            op("s_sub_u32", S(90), &[S(90), Lit(0x60)]),
            op("s_mov_b32", S(100), &[k(2)]),
            op("s_sub_u32", S(90), &[S(90), k(8)]),
            op("s_sub_u32", S(100), &[S(100), k(1)]),
            op("s_cmp_lg_u32", S(0), &[S(100), k(0)]),
            branch(0xBF85_0000, -4),
            vec![0xF400_07AD, 0xFA00_0000],
        ];
        assert_eq!(pc_seen(&ops, false, &mut Filled).0, Some("s_load_dword"));
    }

    #[test]
    fn a_dpp_v_cmpx_reading_the_pc_from_an_off_lane_is_refused() {
        use crate::harness::asm::Arg::{Lit, S, V};
        use crate::harness::asm::{Mods, assemble};
        let mut cmpx = assemble("v_cmpx_lt_u32", None, &[V(8), V(11)], Mods::default()).unwrap();
        cmpx[0] = cmpx[0] & !0x1FF | 0xFA;
        cmpx.push(8 | 0x101 << 8 | 1 << 18 | 0xF << 24 | 0xF << 28);
        let ops = vec![
            op("v_mov_b32", V(8), &[S(90)]),
            op("v_mov_b32", V(11), &[Lit(0x100)]),
            op("v_mov_b32", V(1), &[k(1)]),
            op("s_mov_b32", S(126), &[k(1)]),
            op("v_mov_b32", V(8), &[k(0)]),
            cmpx,
            op("v_mov_b32", V(20), &[k(0)]),
            vec![0xD834_0000, 0x0000_0114],
        ];
        assert_pc_refused(&ops, false, &mut Filled, "v_cmpx_lt_u32");
    }

    #[test]
    fn a_high_word_taking_carry_or_borrow_past_the_code_is_refused() {
        use crate::harness::asm::Arg::{Lit, S, V};
        for high in ["s_subb_u32", "s_addc_u32"] {
            let ops = cat(&[
                vec![
                    op("s_add_u32", S(90), &[S(90), Lit(0x7C)]),
                    op("s_addc_u32", S(91), &[S(91), k(0)]),
                    op("s_add_u32", S(49), &[S(90), Lit(0xC080_0000)]),
                    op(high, S(91), &[S(91), k(0)]),
                    vec![0xF400_07AD, 0xFA1F_FF90],
                    op("v_mov_b32", V(1), &[S(30)]),
                ],
                lds_v(1),
                vec![vec![0xBF80_0000]; 32],
            ]);
            assert_pc_refused(&ops, false, &mut Filled, "s_load_dword");
        }
    }

    fn indexed_load(index: &[Vec<u32>], data: u32) -> Result<(), String> {
        indexed_load_from(index, data, true)
    }

    fn indexed_load_from(index: &[Vec<u32>], data: u32, full: bool) -> Result<(), String> {
        use crate::harness::asm::Arg::{S, V};
        let mut words = vec![0xBE82_1F00, 0x8002_FF02, 0, 0x8203_8003];
        words.extend(index.iter().flatten());
        words.extend(op("v_mov_b32", V(13), &[k(0)]));
        words.extend(add_co(15, 2, 12));
        words.extend(op("v_add_co_ci_u32", V(16), &[S(3), V(13)]));
        let load = 4 * words.len();
        words.extend([0xDC30_8000, 0x017D_000F, S_ENDPGM]);
        words[2] = (4 * words.len() - 4) as u32;
        words.extend(0..data);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let cfg = Cfg::build(&code, false, 0).unwrap();
        match analyze_with(&cfg, &code, false, full, 256, &[], &[]) {
            Ok((reads, _)) => {
                assert!(reads.reads(load), "the load reads the program's own code");
                Ok(())
            }
            Err(SpirvError::CodeAddress { offset, reason }) if offset == load => Err(reason),
            Err(e) => panic!("{e}"),
        }
    }

    fn bounded_by(index: &[Vec<u32>], data: u32) {
        assert_eq!(indexed_load(index, data), Ok(()));
        let why = indexed_load(index, data - 1).unwrap_err();
        assert!(why.contains("may read past the end of the code"), "{why}");
    }

    fn unbounded(index: &[Vec<u32>]) {
        let why = indexed_load(index, 4100).unwrap_err();
        assert!(why.contains("its highest address is not proven"), "{why}");
    }

    #[test]
    fn an_index_from_a_unorm_typed_load_scaled_and_converted_is_at_most_its_scale() {
        use crate::harness::asm::Arg::{Code, Lit, V};
        // tbuffer_load_format_x v5, v1, s[4:7], 0 offen
        let tload = |format: u32| vec![0xE800_1000 | format << 19, 0x8001_0501];
        let index = |format: u32, addend: u16| {
            vec![
                tload(format),
                op("v_fma_f32", V(6), &[Lit(255.0f32.to_bits()), V(5), Code(addend)]),
                op("v_cvt_u32_f32", V(7), &[V(6)]),
                op("v_lshl_add_u32", V(12), &[V(7), k(1), V(7)]),
            ]
        };
        let scaled = |factor: f32| {
            vec![
                tload(1),
                op("v_mul_f32", V(6), &[Lit(factor.to_bits()), V(5)]),
                op("v_cvt_u32_f32", V(7), &[V(6)]),
                op("v_lshl_add_u32", V(12), &[V(7), k(1), V(7)]),
            ]
        };
        const HALF: u16 = 240;
        const MINUS_HALF: u16 = 241;
        bounded_by(&index(1, HALF), 193);
        bounded_by(&index(56, HALF), 193);
        unbounded(&index(2, HALF));
        unbounded(&index(22, HALF));
        // 255 · v5 - 0.5 is in [-0.5, 254.5]: v_cvt_u32_f32 saturates the negative end to 0, so v7
        // stays within 8 bits, as with + 0.5.
        bounded_by(&index(1, MINUS_HALF), 193);
        bounded_by(&scaled(255.0), 193);
        unbounded(&scaled(65536.0 * 65536.0));
    }

    #[test]
    fn an_index_masked_by_a_constant_is_at_most_the_mask() {
        use crate::harness::asm::Arg::{Lit, V};
        bounded_by(&[op("v_and_b32", V(12), &[Lit(400), V(5)])], 101);
        unbounded(&[op("v_and_b32", V(12), &[Lit(400), V(5)]), op("v_add_nc_u32", V(12), &[V(12), V(6)])]);
        unbounded(&[op("v_and_b32", V(12), &[V(6), V(5)])]);
    }

    #[test]
    fn a_scalar_bit_field_extract_is_below_its_width() {
        use crate::harness::asm::Arg::{Lit, S, V};
        let field = |name: &str, ctrl: u32| {
            [
                op(name, S(20), &[S(5), Lit(ctrl)]),
                op("v_mul_u32_u24", V(12), &[S(20), k(9)]),
                op("v_lshlrev_b32", V(12), &[k(2), V(12)]),
            ]
        };
        bounded_by(&field("s_bfe_u32", 0x0006_0018), 568);
        for (name, ctrl) in [("s_bfe_u32", 0x0020_0000), ("s_bfe_i32", 0x0006_0018)] {
            let why = indexed_load(&field(name, ctrl), 568).unwrap_err();
            assert!(why.contains("may read past the end of the code"), "{name} {ctrl:#x}: {why}");
        }
    }

    #[test]
    fn an_unsigned_minimum_with_a_constant_is_at_most_the_constant() {
        use crate::harness::asm::Arg::{Lit, V};
        bounded_by(&[op("v_min_u32", V(12), &[Lit(400), V(5)])], 101);
        unbounded(&[op("v_min_i32", V(12), &[Lit(400), V(5)])]);
    }

    #[test]
    fn a_bounded_index_shifted_by_a_constant_is_at_most_its_maximum_shifted() {
        use crate::harness::asm::Arg::{Lit, V};
        bounded_by(&[op("v_and_b32", V(12), &[Lit(100), V(5)]), op("v_lshlrev_b32", V(12), &[k(2), V(12)])], 101);
        bounded_by(&[op("v_and_b32", V(12), &[Lit(1000), V(5)]), op("v_lshrrev_b32", V(12), &[k(1), V(12)])], 126);
        unbounded(&[op("v_and_b32", V(12), &[Lit(0x4000_0000), V(5)]), op("v_lshlrev_b32", V(12), &[k(1), V(12)])]);
        unbounded(&[op("v_ashrrev_i32", V(12), &[k(1), V(5)])]);
    }

    #[test]
    fn a_24_bit_product_with_a_constant_is_at_most_its_maximum_times_the_constant() {
        use crate::harness::asm::Arg::{Lit, V};
        let field = op("v_bfe_u32", V(12), &[V(5), k(0), k(6)]);
        bounded_by(&[field.clone(), op("v_mul_u32_u24", V(12), &[k(9), V(12)])], 143);
        bounded_by(&[field.clone(), op("v_mul_u32_u24", V(12), &[Lit(0x100_0009), V(12)])], 143);
        unbounded(&[op("v_min_u32", V(12), &[Lit(0x80_0001), V(5)]), op("v_mul_u32_u24", V(12), &[Lit(512), V(12)])]);
        unbounded(&[field, op("v_mul_i32_i24", V(12), &[k(9), V(5)])]);
    }

    #[test]
    fn a_pick_of_two_bounded_values_is_at_most_the_larger() {
        use crate::harness::asm::Arg::{Lit, V};
        bounded_by(&[op("v_and_b32", V(12), &[Lit(100), V(5)]), op("v_cndmask_b32", V(12), &[k(40), V(12)])], 26);
        unbounded(&[op("v_and_b32", V(12), &[Lit(100), V(5)]), op("v_cndmask_b32", V(12), &[V(6), V(12)])]);
    }

    #[test]
    fn a_sum_of_two_bounded_values_is_at_most_the_sum_of_their_maxima() {
        use crate::harness::asm::Arg::{Lit, V};
        let low = op("v_and_b32", V(12), &[Lit(60), V(5)]);
        let high = op("v_and_b32", V(14), &[Lit(40), V(6)]);
        bounded_by(&[low.clone(), high.clone(), op("v_add_nc_u32", V(12), &[V(12), V(14)])], 26);
        bounded_by(&[low.clone(), op("v_add_nc_u32", V(12), &[Lit(40), V(12)])], 26);
        unbounded(&[low.clone(), high.clone(), op("v_sub_nc_u32", V(12), &[V(12), V(14)])]);
        unbounded(&[op("v_and_b32", V(12), &[Lit(0x7FFF_FFFF), V(5)]), op("v_add_nc_u32", V(12), &[Lit(4), V(12)])]);
    }

    #[test]
    fn a_bounded_index_a_loop_adds_to_settles() {
        use crate::harness::asm::Arg::{Lit, V};
        let index = vec![
            op("v_and_b32", V(12), &[Lit(60), V(5)]),
            op("v_add_nc_u32", V(12), &[k(4), V(12)]),
            vec![0xBF06_8000], // s_cmp_eq_u32 s0, 0
            vec![0xBF84_FFFD], // s_cbranch_scc0 to the v_add_nc_u32
        ];
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(indexed_load(&index, 4100)));
        let why = wait.recv_timeout(std::time::Duration::from_secs(20)).expect("the analysis settles").unwrap_err();
        assert!(why.contains("its highest address is not proven"), "{why}");
    }

    #[test]
    fn a_bounded_index_shifted_into_64_bits_is_at_most_its_maximum_shifted() {
        use crate::harness::asm::Arg::{Lit, S, V};
        let index = |high: Vec<u32>| {
            vec![
                op("v_and_b32", V(9), &[Lit(15), V(5)]),
                high,
                op("v_lshlrev_b64", V(0), &[k(2), V(9)]),
                op("v_mov_b32", V(12), &[V(0)]),
            ]
        };
        let load = |high: Vec<u32>, data: u32| -> Result<(), String> {
            let mut words = vec![0xBE82_1F00, 0x8002_FF02, 0, 0x8203_8003];
            words.extend(index(high).iter().flatten());
            words.extend(add_co(15, 2, 0));
            words.extend(op("v_add_co_ci_u32", V(16), &[S(3), V(1)]));
            let at = 4 * words.len();
            words.extend([0xDC30_8000, 0x017D_000F, S_ENDPGM]);
            words[2] = (4 * words.len() - 4) as u32;
            words.extend(0..data);
            let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let cfg = Cfg::build(&code, false, 0).unwrap();
            match analyze_with(&cfg, &code, false, true, 256, &[], &[]) {
                Ok((reads, _)) => {
                    assert!(reads.reads(at));
                    Ok(())
                }
                Err(SpirvError::CodeAddress { offset, reason }) if offset == at => Err(reason),
                Err(e) => panic!("{e}"),
            }
        };
        let sext = op("v_ashrrev_i32", V(10), &[k(31), V(9)]);
        assert_eq!(load(sext.clone(), 16), Ok(()));
        let why = load(sext, 15).unwrap_err();
        assert!(why.contains("may read past the end of the code"), "{why}");
        let why = load(op("v_mov_b32", V(10), &[V(6)]), 4100).unwrap_err();
        assert!(why.contains("no proven lowest address"), "{why}");
    }

    #[test]
    fn a_lane_written_by_number_takes_a_write_under_exec_where_it_is_on() {
        use crate::harness::asm::Arg::{Lit, S, V};
        let writelane = [op("v_mov_b32", V(12), &[k(0)]), op("v_writelane_b32", V(12), &[S(6), k(12)])].concat();
        let cmpx = crate::harness::asm::assemble("v_cmpx_ne_u32", None, &[k(0), V(5)], Default::default()).unwrap();
        let field = op("v_bfe_u32", V(12), &[V(5), k(0), k(6)]);
        let shift = op("v_lshlrev_b32", V(12), &[k(2), V(12)]);
        bounded_by(&[writelane.clone(), cmpx.clone(), field.clone(), shift.clone()], 64);
        let save = op("s_mov_b32", S(20), &[S(126)]);
        let restore = op("s_mov_b32", S(126), &[S(20)]);
        unbounded(&[writelane.clone(), save, cmpx.clone(), field.clone(), restore, shift.clone()]);
        unbounded(&[cmpx.clone(), field.clone(), writelane.clone(), shift.clone()]);
        let read = op("v_readlane_b32", S(7), &[V(12), k(12)]);
        let back = op("v_mov_b32", V(12), &[S(7)]);
        unbounded(&[writelane, cmpx, field, read, back, op("v_and_b32", V(12), &[Lit(u32::MAX), V(12)])]);
    }

    #[test]
    fn whole_quad_mode_of_every_lane_is_every_lane() {
        use crate::harness::asm::Arg::{S, V};
        let wqm = op("s_wqm_b32", S(126), &[S(126)]);
        let field = op("v_bfe_u32", V(12), &[V(5), k(0), k(6)]);
        let all = op("s_mov_b32", S(126), &[k(-1)]);
        let shift = op("v_lshlrev_b32", V(12), &[k(2), V(12)]);
        let index = [wqm.clone(), field.clone(), all.clone(), shift.clone()];
        bounded_by(&index, 64);
        let why = indexed_load_from(&index, 4100, false).unwrap_err();
        assert!(why.contains("its highest address is not proven"), "{why}");
        unbounded(&[op("s_wqm_b32", S(126), &[S(6)]), field.clone(), all.clone(), shift.clone()]);
        let cmpx = crate::harness::asm::assemble("v_cmpx_ne_u32", None, &[k(0), V(5)], Default::default()).unwrap();
        unbounded(&[cmpx, wqm, field, all, shift]);
    }

    #[test]
    fn a_lane_keeps_its_level_through_a_stretch_with_every_lane_on() {
        use crate::harness::asm::Arg::{S, V};
        let cmpx = crate::harness::asm::assemble("v_cmpx_ne_u32", None, &[k(0), V(5)], Default::default()).unwrap();
        let field = op("v_bfe_u32", V(12), &[V(5), k(0), k(6)]);
        let every = op("s_or_saveexec_b32", S(20), &[k(-1)]);
        let other = op("v_mov_b32", V(7), &[V(6)]);
        let back = op("s_mov_b32", S(126), &[S(20)]);
        let shift = op("v_lshlrev_b32", V(12), &[k(2), V(12)]);
        bounded_by(&[cmpx.clone(), field.clone(), every.clone(), other.clone(), back.clone(), shift.clone()], 64);
        let save = op("s_mov_b32", S(20), &[S(126)]);
        let all = op("s_mov_b32", S(126), &[k(-1)]);
        bounded_by(&[cmpx.clone(), field.clone(), save, all, other.clone(), back.clone(), shift.clone()], 64);
        let first = op("s_mov_b32", S(21), &[S(126)]);
        let first_back = op("s_mov_b32", S(126), &[S(21)]);
        unbounded(&[first, cmpx.clone(), field.clone(), every.clone(), other.clone(), first_back, shift.clone()]);
        let wide = op("s_mov_b32", S(22), &[S(126)]);
        let wide_back = op("s_mov_b32", S(126), &[S(22)]);
        unbounded(&[cmpx.clone(), field.clone(), every.clone(), wide, back.clone(), wide_back, shift.clone()]);
        let overwrite = op("v_mov_b32", V(12), &[V(6)]);
        unbounded(&[cmpx.clone(), field.clone(), every.clone(), overwrite, back.clone(), shift.clone()]);
        unbounded(&[cmpx, field, every, vec![0xBF82_0000], back, shift]);
    }

    #[test]
    fn a_64_bit_inline_float_constant_s_words_are_the_interpreter_s() {
        use crate::gfx10::exec::{Machine, Program, Wave};
        use crate::harness::asm::Arg::{Code, S};
        for c in 240u8..=248 {
            let mut words = op("s_mov_b64", S(0), &[Code(u16::from(c))]);
            words.push(S_ENDPGM);
            let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let program = Program::new(&code, false).unwrap();
            let mut host = Nothing;
            let mut machine = Machine::new(&program, Wave::new(0), &mut host);
            machine.run().unwrap();
            let (lo, hi) = (machine.wave.s[0], machine.wave.s[1]);
            let analysis = (0..2).map(|k| inline_word64(c, k)).collect::<Vec<_>>();
            assert_eq!(analysis, [Some(lo), Some(hi)], "code {c}: the interpreter's words {lo:#x}, {hi:#x}");
        }
    }
}
