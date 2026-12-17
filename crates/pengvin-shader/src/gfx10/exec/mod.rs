mod bvh;
mod mem;
pub use mem::d16_load_half;
pub mod num;
mod valu;
pub(crate) use valu::writes_half;

use std::collections::{BTreeMap, HashMap};

use super::{Fields, Instruction, NULL, Operand, decode};
use crate::ShaderError;

pub const APPROX: u8 = 1;
pub const OPAQUE: u8 = 2;
pub const NAN: u8 = 4;
pub const PCREL: u8 = 8;

pub const VCC: u8 = 106;
pub const M0: u8 = 124;
pub const EXEC: u8 = 126;
pub use crate::native::FLOAT_MODE;

const ORIGIN_S: u64 = 1 << 62;
const ORIGIN_V: u64 = 2 << 62;
const ORIGIN_M: u64 = 3 << 62;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Scalar(u8),
    Vector(u8, u8),
    Memory(u64),
}

impl Origin {
    pub fn tag(self) -> u64 {
        match self {
            Origin::Scalar(r) => ORIGIN_S | u64::from(r),
            Origin::Vector(r, lane) => ORIGIN_V | u64::from(r) << 8 | u64::from(lane),
            Origin::Memory(at) => ORIGIN_M | at & ((1 << 62) - 1),
        }
    }

    pub fn of(tag: u64) -> Option<Self> {
        let low = tag & ((1 << 62) - 1);
        match tag >> 62 {
            1 => Some(Origin::Scalar(low as u8)),
            2 => Some(Origin::Vector((low >> 8) as u8, low as u8)),
            3 => Some(Origin::Memory(low)),
            _ => None,
        }
    }
}

pub struct Program {
    pub code: Vec<u8>,
    pub insts: Vec<Instruction>,
    pub fields: Vec<Fields>,
    pub wave64: bool,
    /// The MODE register's low byte a wave starts the program with (`native::float_mode`).
    pub float_mode: u8,
    vgprs: u16,
    /// Where M0-relative VGPR accesses stop: the allocation, and in wave64 the shared VGPRs past
    /// it as far as the program names them (the header's shared count is not passed in).
    relative_top: u16,
    pub points: Vec<bool>,
    at: HashMap<usize, usize>,
}

impl Program {
    pub fn new(code: &[u8], wave64: bool) -> Result<Self, ShaderError> {
        let insts = decode(code)?;
        let fields = insts.iter().map(|i| i.fields(wave64)).collect();
        let at = insts.iter().enumerate().map(|(k, i)| (i.offset, k)).collect();
        Ok(Self {
            code: code.to_vec(),
            points: vec![false; insts.len()],
            insts,
            fields,
            wave64,
            float_mode: FLOAT_MODE,
            vgprs: 256,
            relative_top: 256,
            at,
        })
    }

    pub fn starting(mut self, float_mode: u8) -> Self {
        self.float_mode = float_mode;
        self
    }

    pub fn with_vgprs(mut self, vgprs: u16) -> Self {
        if vgprs != 0 {
            self.vgprs = vgprs.min(256);
            self.relative_top = self.vgprs;
            if self.wave64 {
                let named = self.used().1.iter().map(|&r| u16::from(r) + 1).max().unwrap_or(0);
                self.relative_top = self.vgprs.max(named);
            }
        }
        self
    }

    /// A wave64 VGPR past the allocation: one 32-lane register both halves of the wave share.
    pub(crate) fn shared_vgpr(&self, reg: u8) -> bool {
        self.wave64 && u16::from(reg) >= self.vgprs
    }

    pub(crate) fn relative_top(&self) -> u16 {
        self.relative_top
    }

    pub fn index(&self, offset: usize) -> Option<usize> {
        self.at.get(&offset).copied()
    }

    pub fn lanes(&self) -> usize {
        if self.wave64 { 64 } else { 32 }
    }

    pub fn used(&self) -> (Vec<u8>, Vec<u8>) {
        let mut s = [false; 128];
        let mut v = [false; 256];
        let mut mark = |op: &Operand| match *op {
            Operand::Scalar { code, dwords } => {
                for k in 0..dwords {
                    if let Some(slot) = s.get_mut(usize::from(code) + usize::from(k)) {
                        *slot = true;
                    }
                }
            }
            Operand::Vector { reg, dwords } => {
                for k in 0..dwords {
                    if let Some(slot) = v.get_mut(usize::from(reg) + usize::from(k)) {
                        *slot = true;
                    }
                }
            }
            _ => {}
        };
        for (inst, f) in self.insts.iter().zip(&self.fields) {
            let name = inst.name().unwrap_or("");
            match f {
                Fields::Sop { dst, src, .. } => {
                    dst.iter().chain(src).for_each(&mut mark);
                    if name.contains("exec") {
                        mark(&Operand::Scalar { code: EXEC, dwords: 2 });
                    }
                }
                Fields::Sopp { .. } => {
                    if name.contains("vcc") {
                        mark(&Operand::Scalar { code: VCC, dwords: 2 });
                    }
                    if name == "s_sendmsg" {
                        mark(&Operand::Scalar { code: M0, dwords: 1 });
                    }
                }
                Fields::Smem { data, base, soffset, .. } => {
                    data.iter().chain([base, soffset]).for_each(&mut mark);
                }
                Fields::Valu(valu) => {
                    valu.dst.iter().chain(&valu.carry).chain(&valu.src).for_each(&mut mark);
                    let relative = match name {
                        "v_movrels_b32" => {
                            mark(&Operand::Vector { reg: 0, dwords: 1 });
                            valu.src.first().copied()
                        }
                        "v_movreld_b32" => valu.dst,
                        _ => None,
                    };
                    if let Some(Operand::Vector { reg, .. }) = relative {
                        mark(&Operand::Scalar { code: M0, dwords: 1 });
                        for r in u16::from(reg)..self.relative_top {
                            mark(&Operand::Vector { reg: r as u8, dwords: 1 });
                        }
                    }
                    if name.starts_with("v_cmpx") {
                        mark(&Operand::Scalar { code: EXEC, dwords: 2 });
                    }
                }
                Fields::Vintrp { dst, src, .. } => [dst, src].into_iter().for_each(&mut mark),
                Fields::Ds { dst, addr, data, .. } => {
                    dst.iter().chain(addr).chain(data).for_each(&mut mark);
                }
                Fields::Buffer { data, addr, rsrc, soffset, lds, .. } => {
                    data.iter().chain([addr, rsrc, soffset]).for_each(&mut mark);
                    if *lds {
                        mark(&Operand::Scalar { code: M0, dwords: 1 });
                    }
                }
                Fields::Image { data, addr, rsrc, sampler, .. } => {
                    addr.iter().chain([data, rsrc]).chain(sampler).for_each(&mut mark);
                }
                Fields::Flat { dst, addr, data, saddr, .. } => {
                    dst.iter().chain(addr).chain(data).chain(saddr).for_each(&mut mark);
                }
                Fields::Exp { src, .. } => src.iter().flatten().for_each(&mut mark),
            }
        }
        mark(&Operand::Scalar { code: EXEC, dwords: 2 });
        s[usize::from(NULL)] = false;
        if !self.wave64 {
            s[usize::from(EXEC) + 1] = false;
        }
        (
            (0..128u8).filter(|&r| s[usize::from(r)]).collect(),
            (0..=255u8).filter(|&r| v[usize::from(r)]).collect(),
        )
    }
}

#[derive(Clone)]
pub struct Wave {
    pub s: [u32; 128],
    pub st: [u8; 128],
    pub so: [u64; 128],
    pub scc: bool,
    pub scc_t: u8,
    pub v: Vec<[u32; 64]>,
    pub vt: Vec<[u8; 64]>,
    pub vo: Vec<[u64; 64]>,
    pub lds: Vec<u8>,
    pub lds_t: Vec<u8>,
    pub lds_step: Vec<u64>,
    pub float_mode: u8,
    pub ctl: u8,
    pub seen: u64,
}

impl Wave {
    pub fn new(lds_bytes: usize) -> Self {
        Self {
            s: [0; 128],
            st: [0; 128],
            so: [0; 128],
            scc: false,
            scc_t: 0,
            v: vec![[0; 64]; 256],
            vt: vec![[0; 64]; 256],
            vo: vec![[0; 64]; 256],
            lds: vec![0; lds_bytes],
            lds_t: vec![OPAQUE; lds_bytes],
            lds_step: vec![0; lds_bytes],
            float_mode: FLOAT_MODE,
            ctl: 0,
            seen: 0,
        }
    }

    pub fn round16(&self) -> u8 {
        self.float_mode >> 2 & 3
    }

    pub fn exec(&self, wave64: bool) -> u64 {
        u64::from(self.s[usize::from(EXEC)])
            | if wave64 { u64::from(self.s[usize::from(EXEC) + 1]) << 32 } else { 0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterpKind {
    P1,
    P2,
    Mov(u8),
}

#[derive(Debug, Clone, Copy)]
pub struct Interp {
    pub kind: InterpKind,
    pub lane: u8,
    pub attr: u8,
    pub chan: u8,
    pub half: Option<bool>,
    pub coord: u32,
    pub acc: u32,
}

pub trait Host {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> bool;
    fn read_taint(&mut self, _addr: u64, out: &mut [u8]) {
        out.fill(0);
    }
    fn writable(&mut self, addr: u64, len: usize) -> bool {
        let mut probe = [0u8; 16];
        self.read(addr, &mut probe[..len.min(16)])
    }
    fn interp(&mut self, _q: &Interp) -> Option<u32> {
        None
    }
    fn point(&mut self, _index: usize, _wave: &Wave) {}
    fn looks_ahead(&self) -> bool {
        false
    }
    fn ahead(&mut self, _inst: &Instruction, _fields: &Fields, _wave: &Wave) {}
    fn executes_images(&self) -> bool {
        false
    }
    /// Whether `image_load` and `image_store` of 2D images go through `texel` and `store_texel`
    /// (a capture's images): otherwise their results are opaque.
    fn holds_images(&self) -> bool {
        false
    }
    /// The bytes of texel (x, y) of the image at `base` as its memory stores them, rows tightly
    /// packed; false when the host has no image there.
    fn texel(&mut self, _base: u64, _x: u32, _y: u32, _out: &mut [u8]) -> bool {
        false
    }
    /// An `image_store` at instruction `offset` of `lane` writes `bytes` to texel (x, y) of the image
    /// at `base`. Images read by `texel` keep what they held.
    fn store_texel(&mut self, _offset: usize, _lane: usize, _base: u64, _x: u32, _y: u32, _bytes: &[u8]) {}
    /// A dword an image load of `lane` gave from a held image, in order (a capture's loads, kept
    /// for a replay that feeds them back through `recorded`).
    fn loaded(&mut self, _lane: usize, _dword: u32) {}
    /// The next dword an image load of `lane` takes in place of its hash (`harness::Mode::loads`).
    fn recorded(&mut self, _lane: usize) -> Option<u32> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct ExportSlot {
    pub values: [[u32; 4]; 64],
    pub taint: [[u8; 4]; 64],
    pub lanes: u64,
    pub enabled: u8,
    pub compr: bool,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trap {
    Limit { offset: usize },
    Fault { offset: usize, addr: u64, len: u32, write: bool, lane: Option<u8>, origins: [u64; 6] },
    Unsupported { offset: usize, what: String },
    Jump { offset: usize, target: u64 },
}

impl std::fmt::Display for Trap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trap::Limit { offset } => write!(f, "step limit reached at {offset:#x}"),
            Trap::Fault { offset, addr, len, write, lane, .. } => {
                let what = if *write { "write" } else { "read" };
                match lane {
                    Some(l) => write!(f, "{what} of {len} bytes at {addr:#x} is not mapped, at {offset:#x} lane {l}"),
                    None => write!(f, "{what} of {len} bytes at {addr:#x} is not mapped, at {offset:#x}"),
                }
            }
            Trap::Unsupported { offset, what } => write!(f, "{what} at {offset:#x} is not interpreted"),
            Trap::Jump { offset, target } => write!(f, "jump to {target:#x} from {offset:#x} is not an instruction"),
        }
    }
}

pub struct Effects {
    pub exports: BTreeMap<u8, ExportSlot>,
    pub writes: BTreeMap<u64, (u8, u8, u64)>,
    pub side: [u32; 64],
    pub side_t: [u8; 64],
    pub messages: Vec<(u16, u32)>,
    pub covered: Vec<bool>,
    pub steps: u64,
    pub ambiguous: u64,
    /// Lanes that ran a permute, swizzle or permlane, and those of them whose source lane was off in
    /// EXEC where the instruction's form asks (not `fi`).
    pub cross_lane: (u64, u64),
    pub views: Vec<(usize, u8, [u64; 6])>,
    pub(crate) viewed: std::collections::HashSet<(usize, u8)>,
    /// The first `LOADS_KEPT` loads from memory: the instruction's offset, the address, and where
    /// it read the program's own code, the offset in the code it read (pcrel's differential test).
    pub loads: Vec<(usize, u64, Option<u64>)>,
}

pub const LOADS_KEPT: usize = 1 << 14;

pub(crate) enum Next {
    Fall,
    Goto(u64),
    End,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Val {
    pub v: u64,
    pub t: u8,
    pub o: u64,
}

pub(crate) fn plain(t: u8) -> u8 {
    (t & (APPROX | OPAQUE | PCREL)) | if t & NAN != 0 { OPAQUE } else { 0 }
}

pub(crate) fn address(t: u8) -> u8 {
    plain(t) & !PCREL
}

/// A loop's head, an instruction inside the loop's instructions `from..=to`. A wave that reaches
/// it without having run an instruction outside those since it last did takes another turn;
/// otherwise it enters the loop again.
#[derive(Clone, Copy)]
pub struct Count {
    pub at: usize,
    pub from: usize,
    pub to: usize,
    /// The most times it was reached in one entry, the entry included.
    pub most: u64,
    pub entries: u64,
    now: u64,
    left: bool,
}

impl Count {
    pub fn new(at: usize, (from, to): (usize, usize)) -> Self {
        Self { at, from, to, most: 0, entries: 0, now: 0, left: true }
    }
}

impl Program {
    /// The instructions of the loop around instruction `at`: from the target of the nearest
    /// backward branch to at or before it that comes from at or after it, to the last backward
    /// branch into those (an out-of-line block of the loop placed after it branches back in).
    pub fn loop_span(&self, at: usize) -> (usize, usize) {
        let back: Vec<(usize, usize)> = self
            .insts
            .iter()
            .enumerate()
            .filter(|(_, inst)| inst.name().is_some_and(|n| n == "s_branch" || n.starts_with("s_cbranch")))
            .filter_map(|(i, inst)| {
                let imm = (inst.words[0] & 0xFFFF) as u16 as i16;
                let target = (inst.offset as i64 + 4 + 4 * i64::from(imm)) as usize;
                let t = self.index(target)?;
                (t <= i).then_some((t, i))
            })
            .collect();
        let Some(from) = back.iter().filter(|&&(t, s)| t <= at && s >= at).map(|b| b.0).max() else {
            return (at, at);
        };
        let mut to = at;
        loop {
            let wider = back.iter().filter(|&&(t, _)| t >= from && t <= to).map(|b| b.1).max().unwrap_or(to).max(to);
            if wider == to {
                return (from, to);
            }
            to = wider;
        }
    }
}

pub struct Machine<'a> {
    pub program: &'a Program,
    pub wave: Wave,
    pub fx: Effects,
    pub code_base: u64,
    pub limit: u64,
    pub host: &'a mut dyn Host,
    pub counts: Vec<Count>,
    ahead: bool,
    pc_address: bool,
}

impl<'a> Machine<'a> {
    pub fn new(program: &'a Program, mut wave: Wave, host: &'a mut dyn Host) -> Self {
        wave.seen |= wave.exec(program.wave64);
        let ahead = host.looks_ahead();
        Self {
            program,
            wave,
            fx: Effects {
                exports: BTreeMap::new(),
                writes: BTreeMap::new(),
                side: [0; 64],
                side_t: [0; 64],
                messages: Vec::new(),
                covered: vec![false; program.insts.len()],
                steps: 0,
                ambiguous: 0,
                cross_lane: (0, 0),
                views: Vec::new(),
                viewed: std::collections::HashSet::new(),
                loads: Vec::new(),
            },
            code_base: 0,
            limit: 1 << 20,
            host,
            counts: Vec::new(),
            ahead,
            pc_address: false,
        }
    }

    pub fn run(&mut self) -> Result<(), Trap> {
        self.run_from(0, false).map(|_| ())
    }

    /// Runs from instruction `from` to the end of the program or, with `pause`, past the next
    /// `s_barrier`: the instruction to go on from, once the other waves of the group reached it.
    pub fn run_from(&mut self, from: usize, pause: bool) -> Result<Option<usize>, Trap> {
        let p = self.program;
        let mut i = from;
        if from == 0 {
            self.wave.float_mode = p.float_mode;
        }
        if self.wave.float_mode & 0xF3 != FLOAT_MODE {
            return self.unsupported(&p.insts[i], "a float mode other than singles to nearest with denormals flushed, halves with theirs kept");
        }
        // `lds_step` detects two lanes of one instruction writing different bytes to the same
        // LDS byte. Reset it here because each `Machine` starts `fx.steps` from 0, so a later
        // wave or post-barrier phase must not collide with an earlier phase's step numbers.
        self.wave.lds_step.fill(0);
        loop {
            let inst = &p.insts[i];
            if self.fx.steps >= self.limit {
                return Err(Trap::Limit { offset: inst.offset });
            }
            self.fx.steps += 1;
            self.fx.covered[i] = true;
            for count in &mut self.counts {
                if i < count.from || i > count.to {
                    count.left = true;
                } else if count.at == i {
                    if count.left {
                        count.left = false;
                        count.now = 1;
                        count.entries += 1;
                    } else {
                        count.now += 1;
                    }
                    count.most = count.most.max(count.now);
                }
            }
            if self.ahead && matches!(p.fields[i], Fields::Smem { .. } | Fields::Buffer { .. } | Fields::Image { .. } | Fields::Flat { .. }) {
                self.host.ahead(inst, &p.fields[i], &self.wave);
            }
            let next = self.step(inst, &p.fields[i])?;
            if p.points[i] {
                self.host.point(i, &self.wave);
            }
            match next {
                Next::End => return Ok(None),
                Next::Fall => {
                    let after = inst.offset + 4 * inst.words.len();
                    i = p.index(after).ok_or(Trap::Jump { offset: inst.offset, target: after as u64 })?;
                }
                Next::Goto(target) => {
                    i = usize::try_from(target.wrapping_sub(self.code_base))
                        .ok()
                        .and_then(|t| p.index(t))
                        .ok_or(Trap::Jump { offset: inst.offset, target })?;
                }
            }
            if pause && inst.name() == Some("s_barrier") {
                return Ok(Some(i));
            }
        }
    }

    pub(crate) fn lanes(&self) -> usize {
        self.program.lanes()
    }

    pub(crate) fn exec(&self) -> u64 {
        self.wave.exec(self.program.wave64)
    }

    pub(crate) fn exec_t(&self) -> u8 {
        plain(self.wave.st[usize::from(EXEC)] | self.wave.st[usize::from(EXEC) + 1]) | self.wave.ctl
    }

    pub(crate) fn unsupported<T>(&self, inst: &Instruction, what: &str) -> Result<T, Trap> {
        Err(Trap::Unsupported { offset: inst.offset, what: what.to_string() })
    }

    pub(crate) fn get_s(&self, code: u8) -> Val {
        if code == NULL || code > 127 || (code == EXEC + 1 && !self.program.wave64) {
            return Val::default();
        }
        let k = usize::from(code);
        Val { v: u64::from(self.wave.s[k]), t: self.wave.st[k], o: self.wave.so[k] }
    }

    pub(crate) fn set_s(&mut self, code: u8, v: u32, t: u8, o: u64) {
        if code == NULL || code > 127 || (code == EXEC + 1 && !self.program.wave64) {
            return;
        }
        let k = usize::from(code);
        self.wave.s[k] = v;
        self.wave.st[k] = t | self.wave.ctl;
        self.wave.so[k] = o;
        if code >= EXEC {
            self.wave.seen |= self.exec();
        }
    }

    pub(crate) fn mask(&self, code: u8) -> Val {
        let lo = self.get_s(code);
        if self.program.wave64 {
            let hi = self.get_s(code + 1);
            Val { v: lo.v | hi.v << 32, t: lo.t | hi.t, o: 0 }
        } else {
            Val { o: 0, ..lo }
        }
    }

    pub(crate) fn set_mask(&mut self, code: u8, v: u64, t: u8) {
        self.set_s(code, v as u32, t, 0);
        if self.program.wave64 {
            self.set_s(code.saturating_add(1), (v >> 32) as u32, t, 0);
        }
    }

    fn constant(&self, c: u8, wide: bool) -> Val {
        let float = |f: f64| {
            if wide { f.to_bits() } else { u64::from((f as f32).to_bits()) }
        };
        let v = match c {
            128..=192 => u64::from(c) - 128,
            193..=208 => {
                let n = 192 - i64::from(c);
                if wide { n as u64 } else { u64::from(n as u32) }
            }
            240 => float(0.5),
            241 => float(-0.5),
            242 => float(1.0),
            243 => float(-1.0),
            244 => float(2.0),
            245 => float(-2.0),
            246 => float(4.0),
            247 => float(-4.0),
            248 => {
                if wide {
                    0x3fc4_5f30_6dc9_c882
                } else {
                    0x3E22_F983
                }
            }
            251 => return Val { v: u64::from(self.mask(VCC).v == 0), t: plain(self.mask(VCC).t), o: 0 },
            252 => return Val { v: u64::from(self.exec() == 0), t: self.exec_t(), o: 0 },
            253 => return Val { v: u64::from(self.wave.scc), t: self.wave.scc_t, o: 0 },
            _ => 0,
        };
        Val { v, t: 0, o: 0 }
    }

    pub(crate) fn scalar(&self, op: &Operand) -> Val {
        match *op {
            Operand::Scalar { code, .. } => self.get_s(code),
            Operand::Literal(x) => Val { v: u64::from(x), t: 0, o: 0 },
            Operand::Const(c) => self.constant(c, false),
            _ => Val::default(),
        }
    }

    pub(crate) fn scalar64(&self, op: &Operand, signed: bool) -> Val {
        match *op {
            Operand::Scalar { code, dwords } if dwords >= 2 => {
                let lo = self.get_s(code);
                let hi = self.get_s(code.saturating_add(1));
                Val { v: lo.v | hi.v << 32, t: lo.t | hi.t, o: 0 }
            }
            Operand::Scalar { code, .. } => self.get_s(code),
            Operand::Literal(x) => Val {
                v: if signed { i64::from(x as i32) as u64 } else { u64::from(x) },
                t: 0,
                o: 0,
            },
            Operand::Const(c) => self.constant(c, true),
            _ => Val::default(),
        }
    }

    pub(crate) fn viewed(&mut self, inst: &Instruction, lane: u8, origins: [u64; 6]) {
        if self.fx.viewed.insert((inst.offset, lane)) {
            self.fx.views.push((inst.offset, lane, origins));
        }
    }

    fn set_pc(&mut self, code: u8, pc: u64) {
        self.set_s(code, pc as u32, 0, 0);
        self.set_s(code.saturating_add(1), (pc >> 32) as u32, PCREL, 0);
    }

    fn set_s64(&mut self, code: u8, v: u64, t: u8) {
        self.set_s(code, v as u32, t, 0);
        self.set_s(code.saturating_add(1), (v >> 32) as u32, t, 0);
    }

    fn set_scc(&mut self, v: bool, t: u8) {
        self.wave.scc = v;
        self.wave.scc_t = t | self.wave.ctl;
    }

    fn branch_on(&mut self, t: u8) {
        self.wave.ctl |= plain(t);
    }

    pub(crate) fn load(&mut self, inst: &Instruction, addr: u64, out: &mut [u8], lane: Option<u8>, origins: [u64; 6]) -> Result<u8, Trap> {
        let code = &self.program.code;
        let within = |base: u64| Some(addr.wrapping_sub(base)).filter(|&rel| rel < code.len() as u64 && rel + out.len() as u64 <= code.len() as u64);
        let pc48 = self.pc_address.then_some(self.code_base & 0xFFFF_FFFF_FFFF);
        let code_at = within(self.code_base).or_else(|| pc48.and_then(within));
        if self.fx.loads.len() < LOADS_KEPT {
            self.fx.loads.push((inst.offset, addr, code_at));
        }
        if let Some(rel) = code_at {
            let at = rel as usize;
            out.copy_from_slice(&code[at..at + out.len()]);
            return Ok(0);
        }
        if !self.host.read(addr, out) {
            return Err(Trap::Fault { offset: inst.offset, addr, len: out.len() as u32, write: false, lane, origins });
        }
        let mut stack = [0u8; 64];
        let mut heap;
        let taints: &mut [u8] = if out.len() <= stack.len() {
            &mut stack[..out.len()]
        } else {
            heap = vec![0u8; out.len()];
            &mut heap
        };
        self.host.read_taint(addr, taints);
        // The bytes stored past 2^64 wrap to 0, as the address does.
        // Each part is a range of the map, not a filter over it: a load walks only its own bytes.
        let n = out.len() as u64;
        let end = addr.checked_add(n);
        let below = match end {
            Some(end) => self.fx.writes.range(addr..end),
            None => self.fx.writes.range(addr..),
        };
        let wrapped = self.fx.writes.range(..end.map_or(addr.wrapping_add(n), |_| 0));
        let stored = below.chain(wrapped);
        for (&at, &(byte, taint, _)) in stored {
            let k = at.wrapping_sub(addr) as usize;
            out[k] = byte;
            taints[k] = taint;
        }
        Ok(taints.iter().fold(0, |acc, &x| acc | x))
    }

    pub(crate) fn load_u32(&mut self, inst: &Instruction, addr: u64, lane: Option<u8>, origins: [u64; 6]) -> Result<Val, Trap> {
        let mut b = [0u8; 4];
        let t = self.load(inst, addr, &mut b, lane, origins)?;
        Ok(Val { v: u64::from(u32::from_le_bytes(b)), t, o: Origin::Memory(addr).tag() })
    }

    pub(crate) fn store(&mut self, inst: &Instruction, addr: u64, data: &[u8], t: u8, lane: Option<u8>, origins: [u64; 6]) -> Result<(), Trap> {
        if !self.host.writable(addr, data.len()) {
            return Err(Trap::Fault { offset: inst.offset, addr, len: data.len() as u32, write: true, lane, origins });
        }
        let t = plain(t) | self.wave.ctl;
        let step = self.fx.steps;
        for (k, &byte) in data.iter().enumerate() {
            let at = addr.wrapping_add(k as u64);
            let clash = self.fx.writes.get(&at).is_some_and(|&(old, _, s)| s == step && old != byte);
            self.fx.writes.insert(at, (byte, t | if clash { OPAQUE } else { 0 }, step));
        }
        Ok(())
    }

    fn step(&mut self, inst: &Instruction, fields: &Fields) -> Result<Next, Trap> {
        let Some(name) = inst.name() else {
            return self.unsupported(inst, "an unknown opcode");
        };
        match fields {
            Fields::Sop { dst, src, imm } => self.sop(inst, name, *dst, src, *imm),
            Fields::Sopp { imm } => self.sopp(inst, name, *imm),
            Fields::Smem { data, base, offset, soffset, .. } => {
                self.smem(inst, name, *data, *base, *offset, *soffset)?;
                Ok(Next::Fall)
            }
            Fields::Valu(v) => {
                self.valu(inst, name, v)?;
                Ok(Next::Fall)
            }
            Fields::Vintrp { dst, src, attr } => {
                self.vintrp(name, *dst, *src, *attr);
                Ok(Next::Fall)
            }
            Fields::Ds { dst, addr, data, offset0, offset1, gds } => {
                self.ds(inst, name, *dst, *addr, data, *offset0, *offset1, *gds)?;
                Ok(Next::Fall)
            }
            Fields::Buffer { data, addr, rsrc, soffset, offset, offen, idxen, format, lds, .. } => {
                self.buffer(inst, name, *data, *addr, *rsrc, *soffset, *offset, *offen, *idxen, *format, *lds)?;
                Ok(Next::Fall)
            }
            Fields::Image { data, addr, rsrc, sampler, dmask, a16, dim, d16, .. } => {
                if name.contains("_bvh") && self.host.executes_images() {
                    self.intersect(inst, name, *data, addr, *rsrc, *a16)?;
                } else if self.host.holds_images() {
                    self.texels(inst, name, *data, addr, *rsrc, *dmask, *dim, *a16, *d16)?;
                } else {
                    self.image(inst, name, *data, addr, *rsrc, *sampler, *dmask);
                }
                Ok(Next::Fall)
            }
            Fields::Flat { dst, addr, data, saddr, offset, lds, .. } => {
                self.flat(inst, name, *dst, *addr, *data, *saddr, *offset, *lds)?;
                Ok(Next::Fall)
            }
            Fields::Exp { target, src, compr, done, .. } => {
                self.export(*target, src, *compr, *done);
                Ok(Next::Fall)
            }
        }
    }

    fn sop(&mut self, inst: &Instruction, name: &str, dst: Option<Operand>, src: &[Operand], imm: Option<u16>) -> Result<Next, Trap> {
        let d = match dst {
            Some(Operand::Scalar { code, .. }) => code,
            _ => NULL,
        };
        let s0 = src.first().copied().unwrap_or(Operand::Const(128));
        let s1 = src.get(1).copied().unwrap_or(Operand::Const(128));
        let wide = name.ends_with("64");
        let signed = name.ends_with("i64");
        let a = self.scalar(&s0);
        let b = self.scalar(&s1);
        let t = plain(a.t | b.t);
        let (x, y) = (a.v as u32, b.v as u32);
        let scc = self.wave.scc;
        let scc_t = self.wave.scc_t;
        let pc = self.code_base + inst.offset as u64 + 4;

        if let Some(imm) = imm {
            let simm = i32::from(imm as i16) as u32;
            let zimm = u32::from(imm);
            let cur = self.get_s(match src.first() {
                Some(Operand::Scalar { code, .. }) => *code,
                _ => d,
            });
            let cv = cur.v as u32;
            let ct = plain(cur.t);
            match name {
                "s_movk_i32" => self.set_s(d, simm, 0, 0),
                "s_cmovk_i32" => {
                    let old = self.get_s(d);
                    if scc {
                        self.set_s(d, simm, scc_t, 0);
                    } else {
                        self.set_s(d, old.v as u32, old.t | scc_t, old.o);
                    }
                }
                "s_addk_i32" => {
                    let old = self.get_s(d);
                    let (r, o) = (old.v as u32 as i32).overflowing_add(simm as i32);
                    self.set_s(d, r as u32, plain(old.t), old.o);
                    self.set_scc(o, plain(old.t));
                }
                "s_mulk_i32" => {
                    let old = self.get_s(d);
                    self.set_s(d, (old.v as u32).wrapping_mul(simm), plain(old.t), 0);
                }
                "s_cmpk_eq_i32" => self.set_scc(cv == simm, ct),
                "s_cmpk_lg_i32" => self.set_scc(cv != simm, ct),
                "s_cmpk_gt_i32" => self.set_scc((cv as i32) > simm as i32, ct),
                "s_cmpk_ge_i32" => self.set_scc((cv as i32) >= simm as i32, ct),
                "s_cmpk_lt_i32" => self.set_scc((cv as i32) < simm as i32, ct),
                "s_cmpk_le_i32" => self.set_scc((cv as i32) <= simm as i32, ct),
                "s_cmpk_eq_u32" => self.set_scc(cv == zimm, ct),
                "s_cmpk_lg_u32" => self.set_scc(cv != zimm, ct),
                "s_cmpk_gt_u32" => self.set_scc(cv > zimm, ct),
                "s_cmpk_ge_u32" => self.set_scc(cv >= zimm, ct),
                "s_cmpk_lt_u32" => self.set_scc(cv < zimm, ct),
                "s_cmpk_le_u32" => self.set_scc(cv <= zimm, ct),
                "s_call_b64" => {
                    self.set_pc(d, pc);
                    return Ok(Next::Goto(pc.wrapping_add((4 * i64::from(imm as i16)) as u64)));
                }
                "s_setreg_imm32_b32" | "s_setreg_b32" => {
                    let value = if name == "s_setreg_b32" { cv } else { inst.words.get(1).copied().unwrap_or(0) };
                    let (id, at, size) = (imm & 0x3F, u32::from(imm >> 6 & 0x1F), u32::from(imm >> 11) + 1);
                    if id == 1 {
                        self.set_mode(inst, at, size, value)?;
                    }
                }
                "s_getreg_b32" => self.set_s(d, 0, OPAQUE, 0),
                "s_version" | "s_waitcnt_vscnt" | "s_waitcnt_vmcnt" | "s_waitcnt_expcnt" | "s_waitcnt_lgkmcnt" => {}
                _ => return self.unsupported(inst, name),
            }
            return Ok(Next::Fall);
        }

        if wide || matches!(name, "s_bitreplicate_b64_b32" | "s_bcnt1_i32_b64" | "s_bcnt0_i32_b64" | "s_ff1_i32_b64" | "s_ff0_i32_b64" | "s_flbit_i32_b64" | "s_flbit_i32_i64" | "s_cmp_eq_u64" | "s_cmp_lg_u64") {
            let a64 = self.scalar64(&s0, signed);
            let b64 = self.scalar64(&s1, signed);
            let t = plain(a64.t | b64.t);
            let (x64, y64) = (a64.v, b64.v);
            let exec = self.exec();
            let exec_t = self.exec_t();
            let logic = |op: &str, p: u64, q: u64| -> Option<u64> {
                Some(match op {
                    "and" => p & q,
                    "or" => p | q,
                    "xor" => p ^ q,
                    "andn2" => p & !q,
                    "orn2" => p | !q,
                    "nand" => !(p & q),
                    "nor" => !(p | q),
                    "xnor" => !(p ^ q),
                    "andn1" => !p & q,
                    "orn1" => !p | q,
                    _ => return None,
                })
            };
            let op = name.strip_prefix("s_").unwrap_or(name);
            if let Some(kind) = op.strip_suffix("_saveexec_b64") {
                let Some(r) = logic(kind, x64, exec) else {
                    return self.unsupported(inst, name);
                };
                self.set_s64(d, exec, exec_t);
                self.set_mask(EXEC, r, t | exec_t);
                self.set_scc(r != 0, t | exec_t);
                return Ok(Next::Fall);
            }
            if let Some(kind) = op.strip_suffix("_wrexec_b64") {
                let Some(r) = logic(kind, x64, exec) else {
                    return self.unsupported(inst, name);
                };
                self.set_mask(EXEC, r, t | exec_t);
                self.set_s64(d, r, t | exec_t);
                self.set_scc(r != 0, t | exec_t);
                return Ok(Next::Fall);
            }
            if let Some(kind) = op.strip_suffix("_b64")
                && let Some(r) = logic(kind, x64, y64)
            {
                let halves = |m: &Self, o: &Operand| match *o {
                    Operand::Scalar { code, dwords } if dwords >= 2 => [m.get_s(code).o, m.get_s(code.saturating_add(1)).o],
                    _ => [0, 0],
                };
                let (p, q) = (halves(self, &s0), halves(self, &s1));
                let keep = matches!(kind, "and" | "or" | "andn2");
                let one = |a: u64, b: u64| if keep && (a == 0) != (b == 0) { a | b } else { 0 };
                self.set_s(d, r as u32, t, one(p[0], q[0]));
                self.set_s(d.saturating_add(1), (r >> 32) as u32, t, one(p[1], q[1]));
                self.set_scc(r != 0, t);
                return Ok(Next::Fall);
            }
            match name {
                "s_mov_b64" => {
                    // Both source words are read before either is written: an odd source pair
                    // may overlap the destination.
                    let lo = match s0 {
                        Operand::Scalar { code, .. } => self.get_s(code).o,
                        _ => 0,
                    };
                    let hi = match s0 {
                        Operand::Scalar { code, dwords } if dwords >= 2 => self.get_s(code.saturating_add(1)),
                        _ => Val { v: x64 >> 32, t: a64.t, o: 0 },
                    };
                    self.set_s(d, x64 as u32, a64.t, lo);
                    self.set_s(d.saturating_add(1), hi.v as u32, hi.t, hi.o);
                }
                "s_cmov_b64" => {
                    if scc {
                        self.set_s64(d, x64, t | scc_t);
                    }
                }
                "s_cselect_b64" => {
                    let pick = if scc { s0 } else { s1 };
                    let (lo, hi) = match pick {
                        Operand::Scalar { code, dwords } if dwords >= 2 => (self.get_s(code), self.get_s(code.saturating_add(1))),
                        _ => {
                            let v = if scc { a64 } else { b64 };
                            (Val { v: v.v & 0xFFFF_FFFF, t: v.t, o: 0 }, Val { v: v.v >> 32, t: v.t, o: 0 })
                        }
                    };
                    self.set_s(d, lo.v as u32, lo.t | scc_t, lo.o);
                    self.set_s(d.saturating_add(1), hi.v as u32, hi.t | scc_t, hi.o);
                }
                "s_not_b64" => {
                    self.set_s64(d, !x64, t);
                    self.set_scc(!x64 != 0, t);
                }
                "s_wqm_b64" => {
                    let r = num::wqm(x64);
                    self.set_s64(d, r, t);
                    self.set_scc(r != 0, t);
                }
                "s_brev_b64" => self.set_s64(d, x64.reverse_bits(), t),
                "s_bcnt1_i32_b64" => {
                    let r = x64.count_ones();
                    self.set_s(d, r, t, 0);
                    self.set_scc(r != 0, t);
                }
                "s_bcnt0_i32_b64" => {
                    let r = x64.count_zeros();
                    self.set_s(d, r, t, 0);
                    self.set_scc(r != 0, t);
                }
                "s_ff1_i32_b64" => self.set_s(d, if x64 == 0 { u32::MAX } else { x64.trailing_zeros() }, t, 0),
                "s_ff0_i32_b64" => self.set_s(d, if x64 == u64::MAX { u32::MAX } else { x64.trailing_ones() }, t, 0),
                "s_flbit_i32_b64" => self.set_s(d, if x64 == 0 { u32::MAX } else { x64.leading_zeros() }, t, 0),
                "s_flbit_i32_i64" => {
                    let n = if (x64 as i64) < 0 { x64.leading_ones() } else { x64.leading_zeros() };
                    self.set_s(d, if n == 64 { u32::MAX } else { n }, t, 0);
                }
                "s_bitreplicate_b64_b32" => {
                    let mut r = 0u64;
                    for k in 0..32 {
                        if x >> k & 1 == 1 {
                            r |= 3 << (2 * k);
                        }
                    }
                    self.set_s64(d, r, t);
                }
                "s_lshl_b64" => {
                    let r = x64 << (y & 63);
                    self.set_s64(d, r, t);
                    self.set_scc(r != 0, t);
                }
                "s_lshr_b64" => {
                    let r = x64 >> (y & 63);
                    self.set_s64(d, r, t);
                    self.set_scc(r != 0, t);
                }
                "s_ashr_i64" => {
                    let r = ((x64 as i64) >> (y & 63)) as u64;
                    self.set_s64(d, r, t);
                    self.set_scc(r != 0, t);
                }
                "s_bfm_b64" => {
                    let r = ((1u64 << (x & 63)) - 1) << (y & 63);
                    self.set_s64(d, r, t);
                }
                "s_bfe_u64" | "s_bfe_i64" => {
                    let (at, width) = (y & 63, y >> 16 & 0x7F);
                    let mut r = x64 >> at;
                    if width == 0 {
                        r = 0;
                    } else if width < 64 {
                        r &= (1 << width) - 1;
                        if name == "s_bfe_i64" {
                            r = (((r << (64 - width)) as i64) >> (64 - width)) as u64;
                        }
                    }
                    self.set_s64(d, r, t);
                    self.set_scc(r != 0, t);
                }
                "s_bitset0_b64" => {
                    let old = self.scalar64(&Operand::Scalar { code: d, dwords: 2 }, false);
                    self.set_s64(d, old.v & !(1 << (x & 63)), plain(old.t) | t);
                }
                "s_bitset1_b64" => {
                    let old = self.scalar64(&Operand::Scalar { code: d, dwords: 2 }, false);
                    self.set_s64(d, old.v | 1 << (x & 63), plain(old.t) | t);
                }
                "s_bitcmp0_b64" => self.set_scc(x64 >> (y & 63) & 1 == 0, t),
                "s_bitcmp1_b64" => self.set_scc(x64 >> (y & 63) & 1 == 1, t),
                "s_cmp_eq_u64" => self.set_scc(x64 == y64, t),
                "s_cmp_lg_u64" => self.set_scc(x64 != y64, t),
                "s_getpc_b64" => self.set_pc(d, pc),
                "s_setpc_b64" => return Ok(Next::Goto(x64)),
                "s_swappc_b64" => {
                    self.set_pc(d, pc);
                    return Ok(Next::Goto(x64));
                }
                _ => return self.unsupported(inst, name),
            }
            return Ok(Next::Fall);
        }

        let exec = self.exec() as u32;
        let exec_t = self.exec_t();
        let logic = |op: &str, p: u32, q: u32| -> Option<u32> {
            Some(match op {
                "and" => p & q,
                "or" => p | q,
                "xor" => p ^ q,
                "andn2" => p & !q,
                "orn2" => p | !q,
                "nand" => !(p & q),
                "nor" => !(p | q),
                "xnor" => !(p ^ q),
                "andn1" => !p & q,
                "orn1" => !p | q,
                _ => return None,
            })
        };
        let op = name.strip_prefix("s_").unwrap_or(name);
        if let Some(kind) = op.strip_suffix("_saveexec_b32") {
            let Some(r) = logic(kind, x, exec) else {
                return self.unsupported(inst, name);
            };
            self.set_s(d, exec, exec_t, 0);
            self.set_s(EXEC, r, t | exec_t, 0);
            self.set_scc(r != 0, t | exec_t);
            return Ok(Next::Fall);
        }
        if let Some(kind) = op.strip_suffix("_wrexec_b32") {
            let Some(r) = logic(kind, x, exec) else {
                return self.unsupported(inst, name);
            };
            self.set_s(EXEC, r, t | exec_t, 0);
            self.set_s(d, r, t | exec_t, 0);
            self.set_scc(r != 0, t | exec_t);
            return Ok(Next::Fall);
        }
        if let Some(kind) = op.strip_suffix("_b32")
            && let Some(r) = logic(kind, x, y)
        {
            let o = if matches!(kind, "and" | "or" | "andn2") && (a.o == 0) != (b.o == 0) { a.o | b.o } else { 0 };
            self.set_s(d, r, t, o);
            self.set_scc(r != 0, t);
            return Ok(Next::Fall);
        }
        let one = |p: u64, q: u64| if (p == 0) != (q == 0) { p | q } else { 0 };
        match name {
            "s_mov_b32" => self.set_s(d, x, a.t, a.o),
            "s_cmov_b32" => {
                if scc {
                    self.set_s(d, x, a.t | scc_t, a.o);
                }
            }
            "s_cselect_b32" => {
                let pick = if scc { a } else { b };
                self.set_s(d, pick.v as u32, pick.t | scc_t, pick.o);
            }
            "s_not_b32" => {
                self.set_s(d, !x, t, 0);
                self.set_scc(!x != 0, t);
            }
            "s_wqm_b32" => {
                let r = num::wqm(u64::from(x)) as u32;
                self.set_s(d, r, t, 0);
                self.set_scc(r != 0, t);
            }
            "s_brev_b32" => self.set_s(d, x.reverse_bits(), t, 0),
            "s_bcnt1_i32_b32" => {
                self.set_s(d, x.count_ones(), t, 0);
                self.set_scc(x != 0, t);
            }
            "s_bcnt0_i32_b32" => {
                self.set_s(d, x.count_zeros(), t, 0);
                self.set_scc(x != u32::MAX, t);
            }
            "s_ff1_i32_b32" => self.set_s(d, if x == 0 { u32::MAX } else { x.trailing_zeros() }, t, 0),
            "s_ff0_i32_b32" => self.set_s(d, if x == u32::MAX { u32::MAX } else { x.trailing_ones() }, t, 0),
            "s_flbit_i32_b32" => self.set_s(d, if x == 0 { u32::MAX } else { x.leading_zeros() }, t, 0),
            "s_flbit_i32" => {
                let n = if (x as i32) < 0 { x.leading_ones() } else { x.leading_zeros() };
                self.set_s(d, if n == 32 { u32::MAX } else { n }, t, 0);
            }
            "s_sext_i32_i8" => self.set_s(d, x as i8 as i32 as u32, t, 0),
            "s_sext_i32_i16" => self.set_s(d, x as i16 as i32 as u32, t, 0),
            "s_abs_i32" => {
                let r = (x as i32).wrapping_abs() as u32;
                self.set_s(d, r, t, 0);
                self.set_scc(r != 0, t);
            }
            "s_bitset0_b32" => {
                let old = self.get_s(d);
                self.set_s(d, old.v as u32 & !(1 << (x & 31)), plain(old.t) | t, 0);
            }
            "s_bitset1_b32" => {
                let old = self.get_s(d);
                self.set_s(d, old.v as u32 | 1 << (x & 31), plain(old.t) | t, 0);
            }
            "s_add_u32" => {
                let (r, c) = x.overflowing_add(y);
                self.set_s(d, r, t, one(a.o, b.o));
                self.set_scc(c, t);
            }
            "s_sub_u32" => {
                let (r, c) = x.overflowing_sub(y);
                self.set_s(d, r, t, a.o);
                self.set_scc(c, t);
            }
            "s_add_i32" => {
                let (r, o) = (x as i32).overflowing_add(y as i32);
                self.set_s(d, r as u32, t, one(a.o, b.o));
                self.set_scc(o, t);
            }
            "s_sub_i32" => {
                let (r, o) = (x as i32).overflowing_sub(y as i32);
                self.set_s(d, r as u32, t, a.o);
                self.set_scc(o, t);
            }
            "s_addc_u32" => {
                let r = u64::from(x) + u64::from(y) + u64::from(scc);
                self.set_s(d, r as u32, t | scc_t, one(a.o, b.o));
                self.set_scc(r >> 32 != 0, t | scc_t);
            }
            "s_subb_u32" => {
                let r = i64::from(x) - i64::from(y) - i64::from(scc);
                self.set_s(d, r as u32, t | scc_t, a.o);
                self.set_scc(r < 0, t | scc_t);
            }
            "s_min_i32" => {
                let m = (x as i32) < (y as i32);
                self.set_s(d, if m { x } else { y }, t, 0);
                self.set_scc(m, t);
            }
            "s_min_u32" => {
                self.set_s(d, x.min(y), t, 0);
                self.set_scc(x < y, t);
            }
            "s_max_i32" => {
                let m = (x as i32) > (y as i32);
                self.set_s(d, if m { x } else { y }, t, 0);
                self.set_scc(m, t);
            }
            "s_max_u32" => {
                self.set_s(d, x.max(y), t, 0);
                self.set_scc(x > y, t);
            }
            "s_lshl_b32" => {
                let r = x << (y & 31);
                self.set_s(d, r, t, 0);
                self.set_scc(r != 0, t);
            }
            "s_lshr_b32" => {
                let r = x >> (y & 31);
                self.set_s(d, r, t, 0);
                self.set_scc(r != 0, t);
            }
            "s_ashr_i32" => {
                let r = ((x as i32) >> (y & 31)) as u32;
                self.set_s(d, r, t, 0);
                self.set_scc(r != 0, t);
            }
            "s_bfm_b32" => self.set_s(d, ((1u32 << (x & 31)) - 1) << (y & 31), t, 0),
            "s_mul_i32" => self.set_s(d, x.wrapping_mul(y), t, 0),
            "s_mul_hi_u32" => self.set_s(d, ((u64::from(x) * u64::from(y)) >> 32) as u32, t, 0),
            "s_mul_hi_i32" => self.set_s(d, ((i64::from(x as i32) * i64::from(y as i32)) >> 32) as u32, t, 0),
            "s_bfe_u32" | "s_bfe_i32" => {
                let (at, width) = (y & 31, y >> 16 & 0x7F);
                let mut r = if name == "s_bfe_i32" { ((x as i32) >> at) as u32 } else { x >> at };
                if width == 0 {
                    r = 0;
                } else if width < 32 {
                    r &= (1 << width) - 1;
                    if name == "s_bfe_i32" {
                        r = (((r << (32 - width)) as i32) >> (32 - width)) as u32;
                    }
                }
                self.set_s(d, r, t, if at == 0 { a.o } else { 0 });
                self.set_scc(r != 0, t);
            }
            "s_absdiff_i32" => {
                let r = (x as i32).wrapping_sub(y as i32).wrapping_abs() as u32;
                self.set_s(d, r, t, 0);
                self.set_scc(r != 0, t);
            }
            "s_lshl1_add_u32" | "s_lshl2_add_u32" | "s_lshl3_add_u32" | "s_lshl4_add_u32" => {
                let n = u32::from(name.as_bytes()[6] - b'0');
                let r = (u64::from(x) << n) + u64::from(y);
                self.set_s(d, r as u32, t, b.o);
                self.set_scc(r >> 32 != 0, t);
            }
            "s_pack_ll_b32_b16" => self.set_s(d, x & 0xFFFF | y << 16, t, a.o),
            "s_pack_lh_b32_b16" => self.set_s(d, x & 0xFFFF | y & 0xFFFF_0000, t, 0),
            "s_pack_hh_b32_b16" => self.set_s(d, x >> 16 | y & 0xFFFF_0000, t, 0),
            "s_cmp_eq_i32" | "s_cmp_eq_u32" => self.set_scc(x == y, t),
            "s_cmp_lg_i32" | "s_cmp_lg_u32" => self.set_scc(x != y, t),
            "s_cmp_gt_i32" => self.set_scc((x as i32) > (y as i32), t),
            "s_cmp_ge_i32" => self.set_scc((x as i32) >= (y as i32), t),
            "s_cmp_lt_i32" => self.set_scc((x as i32) < (y as i32), t),
            "s_cmp_le_i32" => self.set_scc((x as i32) <= (y as i32), t),
            "s_cmp_gt_u32" => self.set_scc(x > y, t),
            "s_cmp_ge_u32" => self.set_scc(x >= y, t),
            "s_cmp_lt_u32" => self.set_scc(x < y, t),
            "s_cmp_le_u32" => self.set_scc(x <= y, t),
            "s_bitcmp0_b32" => self.set_scc(x >> (y & 31) & 1 == 0, t),
            "s_bitcmp1_b32" => self.set_scc(x >> (y & 31) & 1 == 1, t),
            _ => return self.unsupported(inst, name),
        }
        Ok(Next::Fall)
    }

    fn set_mode(&mut self, inst: &Instruction, at: u32, size: u32, value: u32) -> Result<(), Trap> {
        for bit in at..(at + size).min(32) {
            let on = value >> (bit - at) & 1 == 1;
            match bit {
                0 | 1 if on => return self.unsupported(inst, "a single precision rounding mode other than nearest"),
                2 | 3 => self.wave.float_mode = self.wave.float_mode & !(1 << bit) | u8::from(on) << bit,
                4 | 5 if on => return self.unsupported(inst, "single precision denormals kept"),
                6 | 7 if !on => return self.unsupported(inst, "half precision denormals flushed"),
                _ => {}
            }
        }
        Ok(())
    }

    fn sopp(&mut self, inst: &Instruction, name: &str, imm: u16) -> Result<Next, Trap> {
        let target = (self.code_base + inst.offset as u64 + 4).wrapping_add((4 * i64::from(imm as i16)) as u64);
        let vcc = self.mask(VCC);
        let take = |cond: bool| if cond { Next::Goto(target) } else { Next::Fall };
        Ok(match name {
            "s_endpgm" | "s_endpgm_saved" | "s_endpgm_ordered_ps_done" | "s_code_end" => Next::End,
            "s_branch" => Next::Goto(target),
            "s_cbranch_scc0" => {
                self.branch_on(self.wave.scc_t);
                take(!self.wave.scc)
            }
            "s_cbranch_scc1" => {
                self.branch_on(self.wave.scc_t);
                take(self.wave.scc)
            }
            "s_cbranch_vccz" => {
                self.branch_on(vcc.t);
                take(vcc.v == 0)
            }
            "s_cbranch_vccnz" => {
                self.branch_on(vcc.t);
                take(vcc.v != 0)
            }
            "s_cbranch_execz" => {
                self.branch_on(self.exec_t());
                take(self.exec() == 0)
            }
            "s_cbranch_execnz" => {
                self.branch_on(self.exec_t());
                take(self.exec() != 0)
            }
            "s_round_mode" => {
                self.set_mode(inst, 0, 4, u32::from(imm))?;
                Next::Fall
            }
            "s_denorm_mode" => {
                self.set_mode(inst, 4, 4, u32::from(imm))?;
                Next::Fall
            }
            "s_sendmsg" | "s_sendmsghalt" => {
                self.fx.messages.push((imm, self.wave.s[usize::from(M0)]));
                Next::Fall
            }
            "s_nop" | "s_barrier" | "s_waitcnt" | "s_clause" | "s_inst_prefetch" | "s_setprio" | "s_waitcnt_depctr"
            | "s_sleep" | "s_setkill" | "s_sethalt" | "s_setprio_inc_wg" | "s_incperflevel" | "s_decperflevel"
            | "s_ttracedata" | "s_ttracedata_imm" | "s_icache_inv" => Next::Fall,
            _ => return self.unsupported(inst, name),
        })
    }

    fn smem(&mut self, inst: &Instruction, name: &str, data: Option<Operand>, base: Operand, offset: i32, soffset: Operand) -> Result<(), Trap> {
        if matches!(name, "s_gl1_inv" | "s_dcache_inv" | "s_dcache_wb" | "s_atc_probe" | "s_atc_probe_buffer")
            || name.starts_with("s_dcache_discard")
        {
            return Ok(());
        }
        let Some(Operand::Scalar { code: d, dwords }) = data else {
            return self.unsupported(inst, name);
        };
        let Operand::Scalar { code: b, .. } = base else {
            return self.unsupported(inst, name);
        };
        let soff = self.scalar(&soffset);
        let regs = [self.get_s(b), self.get_s(b + 1), self.get_s(b.saturating_add(2)), self.get_s(b.saturating_add(3))];
        self.pc_address = regs[1].t & PCREL != 0;
        if name.starts_with("s_buffer_load_") {
            let origins = [regs[0].o, regs[1].o, regs[2].o, regs[3].o, 0, soff.o];
            self.viewed(inst, 255, origins);
            let t = address(regs[0].t | regs[1].t | regs[2].t | soff.t);
            let va = (regs[0].v | (regs[1].v & 0xFFFF) << 32) & !3;
            let off = u64::from(soff.v as u32 & !3) + u64::from(offset as u32 & !3);
            let stride = regs[1].v as u32 >> 16 & 0x3FFF;
            let records = regs[2].v as u32;
            let limit = if stride == 0 { u64::from(records) } else { u64::from(records) * u64::from(stride) };
            for k in 0..dwords {
                let o = off + 4 * u64::from(k);
                let v = if o + 4 <= limit {
                    let addr = va.wrapping_add(o);
                    let mut v = self.load_u32(inst, addr, None, origins)?;
                    v.t |= t;
                    v
                } else {
                    Val { v: 0, t, o: 0 }
                };
                self.set_s(d + k, v.v as u32, v.t, v.o);
            }
            return Ok(());
        }
        if name.starts_with("s_load_") {
            let origins = [regs[0].o, regs[1].o, soff.o, 0, 0, 0];
            let t = address(regs[0].t | regs[1].t | soff.t);
            let base = (regs[0].v | regs[1].v << 32) & !3;
            let va = base.wrapping_add(u64::from((soff.v as u32) & !3)).wrapping_add(i64::from(offset & !3) as u64);
            for k in 0..dwords {
                let mut v = self.load_u32(inst, va.wrapping_add(4 * u64::from(k)), None, origins)?;
                v.t |= t;
                self.set_s(d + k, v.v as u32, v.t, v.o);
            }
            return Ok(());
        }
        self.unsupported(inst, name)
    }

    fn vintrp(&mut self, name: &str, dst: Operand, src: Operand, attr: Operand) {
        let (Operand::Vector { reg: d, .. }, Operand::Attr { index, chan, .. }) = (dst, attr) else {
            return;
        };
        match (name, src) {
            ("v_interp_mov_f32", Operand::Const(p)) => self.interp(InterpKind::Mov(p), d, None, None, index, chan, None, false),
            ("v_interp_p2_f32", Operand::Vector { reg, .. }) => self.interp(InterpKind::P2, d, Some(reg), Some(d), index, chan, None, false),
            (_, Operand::Vector { reg, .. }) => self.interp(InterpKind::P1, d, Some(reg), None, index, chan, None, false),
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn interp(&mut self, kind: InterpKind, d: u8, coord: Option<u8>, acc: Option<u8>, attr: u8, chan: u8, half: Option<bool>, high_dst: bool) {
        let exec = self.exec();
        let et = self.exec_t();
        for lane in 0..self.lanes() {
            if exec >> lane & 1 == 0 {
                continue;
            }
            let reg = |r: Option<u8>| match r {
                Some(r) => (self.wave.v[usize::from(r)][lane], self.wave.vt[usize::from(r)][lane]),
                None => (0, 0),
            };
            let (coord, ct) = reg(coord);
            let (acc, at) = reg(acc);
            let q = Interp { kind, lane: lane as u8, attr, chan, half, coord, acc };
            let (value, t) = match self.host.interp(&q) {
                Some(v) => (v, plain(ct | at) | APPROX),
                None => {
                    let k = match kind {
                        InterpKind::P1 => 1,
                        InterpKind::P2 => 2,
                        InterpKind::Mov(p) => 3 + u32::from(p),
                    };
                    let tag = match half {
                        None => 0,
                        Some(false) => 1 << 24,
                        Some(true) => 2 << 24,
                    };
                    let mut h = num::fold(0x1A7E_49B1, u32::from(attr) | u32::from(chan) << 8 | k << 16 | tag);
                    h = num::fold(h, coord);
                    h = num::fold(h, acc);
                    (num::unit(h), if ct | at != 0 { OPAQUE } else { 0 })
                }
            };
            let (old, ot) = (self.wave.v[usize::from(d)][lane], self.wave.vt[usize::from(d)][lane]);
            let (value, t) = match half {
                Some(_) if kind == InterpKind::P2 => {
                    let h = u32::from(num::f32_to_f16(f32::from_bits(value), self.wave.round16() == 3));
                    (if high_dst { old & 0xFFFF | h << 16 } else { old & 0xFFFF_0000 | h }, t | plain(ot))
                }
                _ => (value, t),
            };
            self.wave.v[usize::from(d)][lane] = value;
            self.wave.vt[usize::from(d)][lane] = t | et;
            self.wave.vo[usize::from(d)][lane] = 0;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn image(&mut self, inst: &Instruction, name: &str, data: Operand, addr: &[Operand], rsrc: Operand, sampler: Option<Operand>, _dmask: u8) {
        let Operand::Vector { reg: d, dwords: n } = data else {
            return;
        };
        let mut seed = num::fold(0x51ED_270B, inst.offset as u32);
        let mut st = 0u8;
        for op in [Some(rsrc), sampler].into_iter().flatten() {
            if let Operand::Scalar { code, dwords } = op {
                for k in 0..dwords {
                    let v = self.get_s(code + k);
                    seed = num::fold(seed, v.v as u32);
                    st |= v.t;
                }
            }
        }
        if self.host.executes_images() {
            st |= OPAQUE;
        }
        let writes = name.starts_with("image_store");
        let atomic = name.starts_with("image_atomic");
        let exec = self.exec();
        let et = self.exec_t();
        let glc = inst.words[0] >> 13 & 1 == 1;
        for lane in 0..self.lanes() {
            if exec >> lane & 1 == 0 {
                continue;
            }
            let mut h = seed;
            let mut t = st;
            for op in addr {
                if let Operand::Vector { reg, dwords } = *op {
                    for k in 0..dwords {
                        let r = usize::from(reg) + usize::from(k);
                        h = num::fold(h, self.wave.v[r & 255][lane]);
                        t |= self.wave.vt[r & 255][lane];
                    }
                }
            }
            if writes || atomic {
                let mut w = h;
                let mut wt = t;
                for k in 0..n {
                    let r = (usize::from(d) + usize::from(k)) & 255;
                    w = num::fold(w, self.wave.v[r][lane]);
                    wt |= self.wave.vt[r][lane];
                }
                self.fx.side[lane] ^= num::mix(w);
                self.fx.side_t[lane] |= if wt != 0 { OPAQUE } else { 0 } | et;
                if writes || !glc {
                    continue;
                }
            }
            let t = if t != 0 { OPAQUE } else { 0 } | et;
            for k in 0..n {
                let r = (usize::from(d) + usize::from(k)) & 255;
                self.wave.v[r][lane] = self.host.recorded(lane).unwrap_or_else(|| num::unit(h.wrapping_add(u32::from(k))));
                self.wave.vt[r][lane] = t;
                self.wave.vo[r][lane] = 0;
            }
        }
    }

    fn export(&mut self, target: u8, src: &[Option<Operand>; 4], compr: bool, done: bool) {
        let exec = self.exec();
        let et = self.exec_t();
        let lanes = self.lanes();
        let enabled = src.iter().enumerate().fold(0u8, |m, (c, s)| m | u8::from(s.is_some()) << c);
        let slot = self.fx.exports.entry(target).or_insert_with(|| ExportSlot {
            values: [[0; 4]; 64],
            taint: [[0; 4]; 64],
            lanes: 0,
            enabled: 0,
            compr: false,
            done: false,
        });
        slot.enabled = enabled;
        slot.compr = compr;
        slot.done |= done;
        for lane in 0..lanes {
            if exec >> lane & 1 == 0 {
                continue;
            }
            slot.lanes |= 1 << lane;
            for (c, s) in src.iter().enumerate() {
                let (v, t) = match s {
                    Some(Operand::Vector { reg, .. }) => (self.wave.v[usize::from(*reg)][lane], self.wave.vt[usize::from(*reg)][lane]),
                    _ => (0, 0),
                };
                slot.values[lane][c] = v;
                slot.taint[lane][c] = t | et;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::harness::asm::program;
    use crate::harness::instructions::{Reference, Runs, Start};

    #[test]
    fn an_s_mov_b64_reads_both_source_words_before_it_writes() {
        // s_mov_b64 s[92:93], s[91:92]: s93 takes s92 as it was, not as the low word left it.
        let start = Start { s: vec![(91, 0x1111_1111), (92, 0x2222_2222), (93, 0x3333_3333)], ..Start::default() };
        let end = Reference.run(&program(&[vec![0xBEDC_045B]]), &start).unwrap();
        assert_eq!(&end.s[0][91..94], &[0x1111_1111, 0x1111_1111, 0x2222_2222]);
    }

    #[test]
    fn a_wave64_compare_into_scalar_code_255_writes_no_register() {
        // VOP3 v_cmp_eq_u32 with vdst 255, comparing v0 with itself: neither half of the mask names a register.
        let start = Start { s: vec![(0, 0x1111_1111)], ..Start::default() };
        let end = Reference.run(&program(&[vec![0xD400_0000 | 0x0c2 << 16 | 255, 256 | 256 << 9]]), &start).unwrap();
        assert_eq!(&end.s[0][..1], &[0x1111_1111]);
        assert_eq!(&end.s[0][126..], &[u32::MAX, u32::MAX]);
    }

    struct Filled;

    impl super::Host for Filled {
        fn read(&mut self, _: u64, out: &mut [u8]) -> bool {
            out.fill(0x5A);
            true
        }
    }

    #[test]
    fn a_dword_stored_across_the_top_of_the_address_space_reads_back() {
        use super::{EXEC, Machine, Program, Wave};
        // global_store_dword v[0:1], v2, off at 0xFFFFFFFFFFFFFFFE, then global_load_dword v3
        // from it: the two bytes past 2^64 wrap to 0, as the address does.
        let words = [0xDC70_8000u32, 0x007D_0200, 0xDC30_8000, 0x037D_0000, 0xBF81_0000];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let program = Program::new(&code, false).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = 1;
        wave.v[0][0] = 0xFFFF_FFFE;
        wave.v[1][0] = 0xFFFF_FFFF;
        wave.v[2][0] = 0x1234_5678;
        let mut host = Filled;
        let mut m = Machine::new(&program, wave, &mut host);
        m.run().unwrap();
        assert_eq!(m.wave.v[3][0], 0x1234_5678);
        assert_eq!(m.fx.writes.keys().copied().collect::<Vec<_>>(), [0, 1, u64::MAX - 1, u64::MAX]);
    }
}
