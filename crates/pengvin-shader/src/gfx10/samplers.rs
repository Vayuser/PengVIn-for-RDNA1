use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use super::exec::Program;
use super::{Fields, Flow, Instruction, NULL, Operand, control};

/// The sampler fields that decide how a point sampler rounds its coordinates, from a GFX10 S#.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SamplerBits {
    /// Word 0 bit 27, TRUNC_COORD: point sampling truncates the coordinate instead of rounding it.
    pub trunc_coord: bool,
    /// Word 2 bits 20-21, XY_MAG_FILTER: 0 point, 1 bilinear, 2 and 3 anisotropic.
    pub mag: u8,
    /// Word 2 bits 22-23, XY_MIN_FILTER.
    pub min: u8,
    /// Word 2 bits 26-27, MIP_FILTER: 0 none, 1 point, 2 linear.
    pub mip: u8,
}

impl SamplerBits {
    pub fn of(s: [u32; 4]) -> Self {
        Self {
            trunc_coord: s[0] >> 27 & 1 != 0,
            mag: (s[2] >> 20 & 3) as u8,
            min: (s[2] >> 22 & 3) as u8,
            mip: (s[2] >> 26 & 3) as u8,
        }
    }

    pub fn point(&self) -> bool {
        self.mag == 0 && self.min == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cause {
    Vector,
    Paths,
    ProgramCounter,
    NotFollowed(&'static str),
    TooDeep,
    Unsettled,
    Unreached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Why {
    pub cause: Cause,
    pub address: bool,
}

impl From<Cause> for Why {
    fn from(cause: Cause) -> Self {
        Self { cause, address: false }
    }
}

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.address {
            f.write_str("loaded at an address ")?;
        }
        match self.cause {
            Cause::Vector => f.write_str("written by a vector instruction"),
            Cause::Paths => f.write_str("set differently on two paths"),
            Cause::ProgramCounter => f.write_str("relative to the program counter"),
            Cause::NotFollowed(name) => write!(f, "computed by {name}, not followed"),
            Cause::TooDeep => f.write_str("too deep to follow"),
            Cause::Unsettled => f.write_str("in control flow that did not settle"),
            Cause::Unreached => f.write_str("in code no branch reaches"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Op {
    Add,
    Carry,
    AddC,
    CarryC,
    Sub,
    Borrow,
    SubB,
    BorrowB,
    Mul,
    MulHiU,
    Lsl,
    Lsr,
    Asr,
    And,
    Or,
    Xor,
    AndN2,
    OrN2,
    Nand,
    Nor,
    Xnor,
    Not,
    Bfm,
    BfeU,
    BfeI,
    LshlAdd(u8),
    MinU,
    MinI,
    MaxU,
    MaxI,
    NonZero,
    Select,
    Sext8,
    Sext16,
    Brev,
    Bfm64Lo,
    Bfm64Hi,
    PackLl,
    PackLh,
    PackHh,
    Eq,
    Lg,
    GtI,
    GeI,
    LtI,
    LeI,
    GtU,
    GeU,
    LtU,
    LeU,
    BitCmp0,
    BitCmp1,
}

impl Op {
    fn apply(self, v: &[u32]) -> u32 {
        let a = v[0];
        let b = v.get(1).copied().unwrap_or(0);
        let c = v.get(2).copied().unwrap_or(0);
        let flag = |x: bool| u32::from(x);
        match self {
            Op::Add => a.wrapping_add(b),
            Op::Carry => flag(a.overflowing_add(b).1),
            Op::AddC => a.wrapping_add(b).wrapping_add(flag(c != 0)),
            Op::CarryC => flag((u64::from(a) + u64::from(b) + u64::from(c != 0)) >> 32 != 0),
            Op::Sub => a.wrapping_sub(b),
            Op::Borrow => flag(a < b),
            Op::SubB => a.wrapping_sub(b).wrapping_sub(flag(c != 0)),
            Op::BorrowB => flag(i64::from(a) - i64::from(b) - i64::from(c != 0) < 0),
            Op::Mul => a.wrapping_mul(b),
            Op::MulHiU => ((u64::from(a) * u64::from(b)) >> 32) as u32,
            Op::Lsl => a << (b & 31),
            Op::Lsr => a >> (b & 31),
            Op::Asr => ((a as i32) >> (b & 31)) as u32,
            Op::And => a & b,
            Op::Or => a | b,
            Op::Xor => a ^ b,
            Op::AndN2 => a & !b,
            Op::OrN2 => a | !b,
            Op::Nand => !(a & b),
            Op::Nor => !(a | b),
            Op::Xnor => !(a ^ b),
            Op::Not => !a,
            Op::Bfm => ((1u32 << (a & 31)) - 1) << (b & 31),
            Op::BfeU | Op::BfeI => {
                let (at, width) = (b & 31, b >> 16 & 0x7F);
                let mut r = if self == Op::BfeI { ((a as i32) >> at) as u32 } else { a >> at };
                if width == 0 {
                    r = 0;
                } else if width < 32 {
                    r &= (1 << width) - 1;
                    if self == Op::BfeI {
                        r = (((r << (32 - width)) as i32) >> (32 - width)) as u32;
                    }
                }
                r
            }
            Op::LshlAdd(n) => ((u64::from(a) << n) + u64::from(b)) as u32,
            Op::MinU => a.min(b),
            Op::MinI => (a as i32).min(b as i32) as u32,
            Op::MaxU => a.max(b),
            Op::MaxI => (a as i32).max(b as i32) as u32,
            Op::NonZero => flag(a != 0),
            Op::Select => {
                if a != 0 {
                    b
                } else {
                    c
                }
            }
            Op::Sext8 => a as i8 as i32 as u32,
            Op::Brev => a.reverse_bits(),
            Op::Bfm64Lo | Op::Bfm64Hi => {
                let mask = ((1u64 << (a & 63)) - 1) << (b & 63);
                if self == Op::Bfm64Lo { mask as u32 } else { (mask >> 32) as u32 }
            }
            Op::Sext16 => a as i16 as i32 as u32,
            Op::PackLl => a & 0xFFFF | b << 16,
            Op::PackLh => a & 0xFFFF | b & 0xFFFF_0000,
            Op::PackHh => a >> 16 | b & 0xFFFF_0000,
            Op::Eq => flag(a == b),
            Op::Lg => flag(a != b),
            Op::GtI => flag((a as i32) > (b as i32)),
            Op::GeI => flag((a as i32) >= (b as i32)),
            Op::LtI => flag((a as i32) < (b as i32)),
            Op::LeI => flag((a as i32) <= (b as i32)),
            Op::GtU => flag(a > b),
            Op::GeU => flag(a >= b),
            Op::LtU => flag(a < b),
            Op::LeU => flag(a <= b),
            Op::BitCmp0 => flag(a >> (b & 31) & 1 == 0),
            Op::BitCmp1 => flag(a >> (b & 31) & 1 == 1),
        }
    }
}

/// Where an unknown value originated, so distinct unknown writes are never equated in XOR
/// cancellation while one unknown value XORed with itself (or across an XOR swap) still cancels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Site {
    Inst(usize, u16),
    Join(usize, u16),
    StartScc,
    StartLane(usize),
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Const(u32),
    Start(u8),
    /// The dword at `(hi & 0xffff) << 32 | lo`, plus `soffset` and `imm`, dword aligned. With
    /// `buffer`, an `s_buffer_load`: the V#'s words 1 and 2 (stride and records), which bound it.
    Load { lo: Value, hi: Value, soffset: Value, imm: i32, buffer: Option<(Value, Value)> },
    Op(Op, Vec<Value>),
    Unknown(Why, Option<Site>),
}

#[derive(Debug)]
struct Node {
    kind: Kind,
    size: u32,
    depth: u8,
    why: Option<Why>,
    identifiable: bool,
}

#[derive(Clone, Debug)]
pub struct Value(Arc<Node>);

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.kind == other.0.kind
    }
}

impl Eq for Value {}

const LONGEST: u32 = 512;
const DEEPEST: u8 = 8;

impl Value {
    fn of(kind: Kind, size: u32, depth: u8, why: Option<Why>, identifiable: bool) -> Self {
        Self(Arc::new(Node { kind, size, depth, why, identifiable }))
    }

    pub fn constant(v: u32) -> Self {
        Self::of(Kind::Const(v), 1, 0, None, true)
    }

    pub fn start(r: u8) -> Self {
        Self::of(Kind::Start(r), 1, 0, None, true)
    }

    pub fn unknown(why: impl Into<Why>) -> Self {
        let why = why.into();
        Self::of(Kind::Unknown(why, None), 1, 0, Some(why), false)
    }

    fn unknown_at(why: impl Into<Why>, site: Site) -> Self {
        let why = why.into();
        Self::of(Kind::Unknown(why, Some(site)), 1, 0, Some(why), true)
    }

    fn stamp(self, site: Site) -> Self {
        match self.why() {
            Some(why) if !self.0.identifiable => Self::unknown_at(why, site),
            _ => self,
        }
    }

    pub fn as_const(&self) -> Option<u32> {
        match self.0.kind {
            Kind::Const(v) => Some(v),
            _ => None,
        }
    }

    pub fn why(&self) -> Option<Why> {
        self.0.why
    }

    pub fn terms(&self) -> (Vec<u8>, u32, bool) {
        match &self.0.kind {
            Kind::Const(c) => (Vec::new(), *c, false),
            Kind::Start(r) => (vec![*r], 0, false),
            Kind::Op(Op::Add, args) => args.iter().fold((Vec::new(), 0, false), |(mut sgprs, k, other), a| {
                let (s, c, o) = a.terms();
                sgprs.extend(s);
                (sgprs, k.wrapping_add(c), other || o)
            }),
            _ => (Vec::new(), 0, true),
        }
    }

    pub fn depth(&self) -> u8 {
        self.0.depth
    }

    fn xor(a: Value, b: Value) -> Self {
        if let (Some(x), Some(y)) = (a.as_const(), b.as_const()) {
            return Self::constant(x ^ y);
        }
        if a.as_const() == Some(0) {
            return b;
        }
        if b.as_const() == Some(0) {
            return a;
        }
        if a.0.identifiable && a == b {
            return Self::constant(0);
        }
        if let Kind::Op(Op::Xor, args) = &a.0.kind {
            if b.0.identifiable && args[1] == b {
                return args[0].clone();
            }
            if b.0.identifiable && args[0] == b {
                return args[1].clone();
            }
        }
        if let Kind::Op(Op::Xor, args) = &b.0.kind {
            if a.0.identifiable && args[0] == a {
                return args[1].clone();
            }
            if a.0.identifiable && args[1] == a {
                return args[0].clone();
            }
        }
        if !a.0.identifiable || !b.0.identifiable {
            return Self::unknown(a.why().or_else(|| b.why()).expect("unidentifiable value must be unknown"));
        }
        let size = 1 + a.0.size + b.0.size;
        if size > LONGEST {
            return Self::unknown(Cause::TooDeep);
        }
        let depth = a.depth().max(b.depth());
        let why = a.why().or_else(|| b.why());
        Self::of(Kind::Op(Op::Xor, vec![a, b]), size, depth, why, true)
    }

    fn op(op: Op, args: Vec<Value>) -> Self {
        if op == Op::Xor {
            return Self::xor(args[0].clone(), args[1].clone());
        }
        if let Some(why) = args.iter().find_map(Value::why) {
            return Self::unknown(why);
        }
        if let Some(v) = args.iter().map(Value::as_const).collect::<Option<Vec<u32>>>() {
            return Self::constant(op.apply(&v));
        }
        let size = 1 + args.iter().map(|a| a.0.size).sum::<u32>();
        if size > LONGEST {
            return Self::unknown(Cause::TooDeep);
        }
        let depth = args.iter().map(Value::depth).max().unwrap_or(0);
        Self::of(Kind::Op(op, args), size, depth, None, true)
    }

    fn load(lo: Value, hi: Value, soffset: Value, imm: i32, buffer: Option<(Value, Value)>) -> Self {
        let parts = [Some(&lo), Some(&hi), Some(&soffset), buffer.as_ref().map(|b| &b.0), buffer.as_ref().map(|b| &b.1)];
        let parts: Vec<&Value> = parts.into_iter().flatten().collect();
        if let Some(why) = parts.iter().find_map(|p| p.why()) {
            return Self::unknown(Why { address: true, ..why });
        }
        let depth = 1 + parts.iter().map(|p| p.depth()).max().unwrap_or(0);
        let size = 1 + parts.iter().map(|p| p.0.size).sum::<u32>();
        if depth > DEEPEST || size > LONGEST {
            return Self::unknown(Cause::TooDeep);
        }
        Self::of(Kind::Load { lo, hi, soffset, imm, buffer }, size, depth, None, true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Unresolved {
    NotGiven(u8),
    Null,
    Unreadable,
    Static(Why),
}

impl fmt::Display for Unresolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unresolved::NotGiven(r) => write!(f, "starts from s{r}, which is not user data"),
            Unresolved::Null => f.write_str("loaded through a null address"),
            Unresolved::Unreadable => f.write_str("loaded from memory that cannot be read"),
            Unresolved::Static(why) => write!(f, "{why}"),
        }
    }
}

pub fn resolve<const N: usize>(words: &[Value; N], start: impl Fn(u8) -> Option<u32>, mut read: impl FnMut(u64) -> Option<u32>) -> Result<[u32; N], Unresolved> {
    let mut known: HashMap<*const Node, Result<u32, Unresolved>> = HashMap::new();
    let mut out = [0u32; N];
    for (k, w) in words.iter().enumerate() {
        out[k] = eval(w, &start, &mut read, &mut known)?;
    }
    Ok(out)
}

fn eval(
    v: &Value,
    start: &impl Fn(u8) -> Option<u32>,
    read: &mut impl FnMut(u64) -> Option<u32>,
    known: &mut HashMap<*const Node, Result<u32, Unresolved>>,
) -> Result<u32, Unresolved> {
    let key = Arc::as_ptr(&v.0);
    if let Some(r) = known.get(&key) {
        return *r;
    }
    let r = match &v.0.kind {
        Kind::Const(c) => Ok(*c),
        Kind::Start(r) => start(*r).ok_or(Unresolved::NotGiven(*r)),
        Kind::Unknown(why, _) => Err(Unresolved::Static(*why)),
        Kind::Op(op, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, start, read, known)?);
            }
            Ok(op.apply(&vals))
        }
        Kind::Load { lo, hi, soffset, imm, buffer } => (|| {
            let base = u64::from(eval(hi, start, read, known)? & 0xFFFF) << 32 | u64::from(eval(lo, start, read, known)?);
            let within = i64::from(eval(soffset, start, read, known)?) + i64::from(*imm);
            if let Some((w1, w2)) = buffer {
                let (stride, records) = (eval(w1, start, read, known)? >> 16 & 0x3FFF, eval(w2, start, read, known)?);
                let range = if stride == 0 { u64::from(records) } else { u64::from(records) * u64::from(stride) };
                if within < 0 || within as u64 >= range {
                    return Ok(0);
                }
            }
            if base == 0 {
                return Err(Unresolved::Null);
            }
            let at = (base as i64).wrapping_add(within) as u64 & !3;
            read(at).ok_or(Unresolved::Unreadable)
        })(),
    };
    known.insert(key, r);
    r
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SamplerSource {
    Literal([u32; 4]),
    Loaded([Value; 4]),
    Other(Why),
}

impl SamplerSource {
    pub fn depth(&self) -> u8 {
        match self {
            SamplerSource::Loaded(words) => words.iter().map(Value::depth).max().unwrap_or(0),
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerUse {
    pub at: usize,
    pub gather: bool,
    pub source: SamplerSource,
}

struct LaneMap {
    index: HashMap<(u8, u8), usize>,
    by_vgpr: HashMap<u8, Vec<usize>>,
    lane_mask: u32,
}

impl LaneMap {
    fn of(program: &Program) -> Self {
        let lane_mask = if program.wave64 { 63 } else { 31 };
        let mut map = Self { index: HashMap::new(), by_vgpr: HashMap::new(), lane_mask };
        let mut add = |reg: u8, lane: u8| {
            let next = map.index.len();
            if let std::collections::hash_map::Entry::Vacant(e) = map.index.entry((reg, lane)) {
                e.insert(next);
                map.by_vgpr.entry(reg).or_default().push(next);
            }
        };
        for (inst, fields) in program.insts.iter().zip(&program.fields) {
            if inst.name() == Some("v_writelane_b32")
                && let Fields::Valu(v) = fields
                && let Some(Operand::Vector { reg, .. }) = v.dst
                && let Some(sel) = v.src.get(1)
            {
                match *sel {
                    Operand::Const(c @ 128..=192) => add(reg, (u32::from(c - 128) & lane_mask) as u8),
                    Operand::Literal(val) => add(reg, (val & lane_mask) as u8),
                    Operand::Scalar { code: NULL, .. } => add(reg, 0),
                    _ => {
                        for lane in 0..=(lane_mask as u8) {
                            add(reg, lane);
                        }
                    }
                }
            }
        }
        map
    }

    fn len(&self) -> usize {
        self.index.len()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct State {
    s: Vec<Value>,
    scc: Value,
    lanes: Vec<Value>,
}

impl State {
    fn get(&self, op: &Operand) -> Value {
        match *op {
            Operand::Scalar { code: NULL, .. } => Value::constant(0),
            Operand::Scalar { code, .. } => self.s.get(usize::from(code)).cloned().unwrap_or(Value::unknown(Cause::NotFollowed("register"))),
            Operand::Literal(v) => Value::constant(v),
            Operand::Const(c) => match c {
                128..=192 => Value::constant(u32::from(c - 128)),
                193..=208 => Value::constant(0u32.wrapping_sub(u32::from(c - 192))),
                240..=248 => Value::constant(match c {
                    240 => 0.5f32,
                    241 => -0.5,
                    242 => 1.0,
                    243 => -1.0,
                    244 => 2.0,
                    245 => -2.0,
                    246 => 4.0,
                    247 => -4.0,
                    _ => return Value::constant(0x3E22_F983),
                }.to_bits()),
                253 => self.scc.clone(),
                _ => Value::unknown(Cause::NotFollowed("special source")),
            },
            _ => Value::unknown(Cause::Vector),
        }
    }

    /// A 64-bit source as two dwords: a register pair, a literal (zero-extended) or an inline
    /// integer (sign-extended).
    fn get64(&self, op: &Operand) -> (Value, Value) {
        match *op {
            Operand::Scalar { code: NULL, .. } => (Value::constant(0), Value::constant(0)),
            Operand::Scalar { code, .. } => (self.get(op), self.get(&Operand::Scalar { code: code.saturating_add(1), dwords: 1 })),
            Operand::Literal(v) => (Value::constant(v), Value::constant(0)),
            Operand::Const(c @ 128..=208) => {
                let lo = self.get(op);
                let hi = Value::constant(if c > 192 { u32::MAX } else { 0 });
                (lo, hi)
            }
            _ => (Value::unknown(Cause::NotFollowed("64-bit special source")), Value::unknown(Cause::NotFollowed("64-bit special source"))),
        }
    }

    fn step(&mut self, inst_idx: usize, inst: &Instruction, fields: &Fields, lane_map: &LaneMap) {
        let name = inst.name().unwrap_or("");
        let mut set: Vec<(u8, Value)> = Vec::new();
        let mut scc: Option<Value> = None;
        let mut followed = false;
        match fields {
            Fields::Sop { dst, src, imm } => {
                followed = self.salu(name, dst.as_ref(), src, *imm, &mut set, &mut scc);
            }
            Fields::Smem { data: Some(Operand::Scalar { code: to, dwords }), base: Operand::Scalar { code: base, .. }, offset, soffset, .. }
                if name.starts_with("s_load_dword") || name.starts_with("s_buffer_load_dword") =>
            {
                followed = true;
                let soffset = self.get(soffset);
                let reg = |k: u8| self.get(&Operand::Scalar { code: base.saturating_add(k), dwords: 1 });
                let (lo, hi, buffer) = if name.starts_with("s_buffer") {
                    (reg(0), reg(1), Some((reg(1), reg(2))))
                } else {
                    (reg(0), reg(1), None)
                };
                for k in 0..*dwords {
                    let imm = offset.wrapping_add(4 * i32::from(k));
                    set.push((to + k, Value::load(lo.clone(), hi.clone(), soffset.clone(), imm, buffer.clone())));
                }
            }
            Fields::Valu(v) if name == "v_readlane_b32" => {
                if let (Some(Operand::Scalar { code: to, .. }), Some(src0), Some(src1)) = (v.dst, v.src.first(), v.src.get(1))
                    && let Some(sel) = self.get(src1).as_const()
                {
                    let lane = (sel & lane_map.lane_mask) as u8;
                    let val = match *src0 {
                        Operand::Vector { reg, .. } => lane_map
                            .index
                            .get(&(reg, lane))
                            .map(|&slot| self.lanes[slot].clone())
                            .unwrap_or_else(|| Value::unknown_at(Cause::Vector, Site::Inst(inst_idx, u16::from(to)))),
                        _ => self.get(src0),
                    };
                    set.push((to, val));
                    followed = true;
                }
            }
            Fields::Valu(v) if name == "v_writelane_b32" => {
                if let (Some(Operand::Vector { reg, .. }), Some(src0), Some(src1)) = (v.dst, v.src.first(), v.src.get(1)) {
                    if let Some(sel) = self.get(src1).as_const() {
                        let lane = (sel & lane_map.lane_mask) as u8;
                        if let Some(&slot) = lane_map.index.get(&(reg, lane)) {
                            self.lanes[slot] = self.get(src0).stamp(Site::Inst(inst_idx, 129 + slot as u16));
                        }
                    } else if let Some(slots) = lane_map.by_vgpr.get(&reg) {
                        for &slot in slots {
                            self.lanes[slot] = Value::unknown_at(Cause::Vector, Site::Inst(inst_idx, 129 + slot as u16));
                        }
                    }
                    followed = true;
                }
            }
            _ => {}
        }
        if !lane_map.by_vgpr.is_empty() && name != "v_writelane_b32" {
            // These write a VGPR picked by M0, so any tracked lane may change.
            if matches!(name, "v_movreld_b32" | "v_movrelsd_b32" | "v_movrelsd_2_b32" | "v_swaprel_b32") {
                for (slot, v) in self.lanes.iter_mut().enumerate() {
                    *v = Value::unknown_at(Cause::Vector, Site::Inst(inst_idx, 129 + slot as u16));
                }
            } else {
                for op in written_vgprs(name, fields) {
                    if let Operand::Vector { reg, dwords } = *op {
                        for r in reg..reg.saturating_add(dwords) {
                            if let Some(slots) = lane_map.by_vgpr.get(&r) {
                                for &slot in slots {
                                    self.lanes[slot] = Value::unknown_at(Cause::Vector, Site::Inst(inst_idx, 129 + slot as u16));
                                }
                            }
                        }
                    }
                }
            }
        }
        let why = match fields {
            Fields::Valu(_) | Fields::Vintrp { .. } => Cause::Vector,
            _ if name == "s_getpc_b64" => Cause::ProgramCounter,
            _ => Cause::NotFollowed(name),
        };
        for op in written(fields) {
            if let Operand::Scalar { code, dwords } = *op {
                for r in code..code.saturating_add(dwords) {
                    if let Some(v) = self.s.get_mut(usize::from(r)) {
                        *v = Value::unknown_at(why, Site::Inst(inst_idx, u16::from(r)));
                    }
                }
            }
        }
        for (r, v) in set {
            if let Some(slot) = self.s.get_mut(usize::from(r)) {
                *slot = v.stamp(Site::Inst(inst_idx, u16::from(r)));
            }
        }
        match scc {
            Some(v) => self.scc = v.stamp(Site::Inst(inst_idx, 128)),
            None if matches!(fields, Fields::Sop { .. }) && !followed => self.scc = Value::unknown_at(Cause::NotFollowed(name), Site::Inst(inst_idx, 128)),
            None => {}
        }
    }

    fn salu(&self, name: &'static str, dst: Option<&Operand>, src: &[Operand], imm: Option<u16>, set: &mut Vec<(u8, Value)>, scc: &mut Option<Value>) -> bool {
        let to = match dst {
            Some(Operand::Scalar { code, .. }) => Some(*code),
            _ => None,
        };
        let a = || src.first().map_or(Value::unknown(Cause::NotFollowed(name)), |s| self.get(s));
        let b = || src.get(1).map_or(Value::unknown(Cause::NotFollowed(name)), |s| self.get(s));
        let simm = || Value::constant(imm.map_or(0, |i| i as i16 as i32 as u32));
        let old = || to.map_or(Value::unknown(Cause::NotFollowed(name)), |t| self.get(&Operand::Scalar { code: t, dwords: 1 }));
        let two = |op: Op| Value::op(op, vec![a(), b()]);
        let compare = |op: Op, scc: &mut Option<Value>| *scc = Some(two(op));
        let result = |v: Value, flag: Option<Value>, set: &mut Vec<(u8, Value)>, scc: &mut Option<Value>| {
            if let Some(t) = to {
                set.push((t, v));
            }
            if let Some(f) = flag {
                *scc = Some(f);
            }
        };
        let nonzero = |v: &Value| Value::op(Op::NonZero, vec![v.clone()]);
        let wide = |op: Op, set: &mut Vec<(u8, Value)>, scc: &mut Option<Value>| {
            let (Some(t), Some(x), Some(y)) = (to, src.first(), src.get(1)) else { return };
            let ((alo, ahi), (blo, bhi)) = (self.get64(x), self.get64(y));
            let lo = Value::op(op, vec![alo, blo]);
            let hi = Value::op(op, vec![ahi, bhi]);
            *scc = Some(Value::op(Op::NonZero, vec![Value::op(Op::Or, vec![lo.clone(), hi.clone()])]));
            set.push((t, lo));
            set.push((t + 1, hi));
        };
        let logic = |n: &str| match n {
            "and" => Some(Op::And),
            "or" => Some(Op::Or),
            "xor" => Some(Op::Xor),
            "andn2" => Some(Op::AndN2),
            "orn2" => Some(Op::OrN2),
            "nand" => Some(Op::Nand),
            "nor" => Some(Op::Nor),
            "xnor" => Some(Op::Xnor),
            _ => None,
        };
        if let Some(stem) = name.strip_prefix("s_").and_then(|n| n.strip_suffix("_b64"))
            && let Some(op) = logic(stem)
        {
            wide(op, set, scc);
            return true;
        }
        if let Some(stem) = name.strip_prefix("s_").and_then(|n| n.strip_suffix("_b32"))
            && let Some(op) = logic(stem)
        {
            let v = two(op);
            let f = nonzero(&v);
            result(v, Some(f), set, scc);
            return true;
        }
        match name {
            "s_mov_b32" => result(a(), None, set, scc),
            "s_mov_b64" => {
                if let (Some(t), Some(x)) = (to, src.first()) {
                    let (lo, hi) = self.get64(x);
                    set.push((t, lo));
                    set.push((t + 1, hi));
                }
            }
            "s_cmov_b32" => result(Value::op(Op::Select, vec![self.scc.clone(), a(), old()]), None, set, scc),
            "s_cselect_b32" => result(Value::op(Op::Select, vec![self.scc.clone(), a(), b()]), None, set, scc),
            "s_cselect_b64" => {
                if let (Some(t), Some(x), Some(y)) = (to, src.first(), src.get(1)) {
                    let ((alo, ahi), (blo, bhi)) = (self.get64(x), self.get64(y));
                    set.push((t, Value::op(Op::Select, vec![self.scc.clone(), alo, blo])));
                    set.push((t + 1, Value::op(Op::Select, vec![self.scc.clone(), ahi, bhi])));
                }
            }
            "s_movk_i32" => result(simm(), None, set, scc),
            "s_cmovk_i32" => result(Value::op(Op::Select, vec![self.scc.clone(), simm(), old()]), None, set, scc),
            "s_addk_i32" => result(Value::op(Op::Add, vec![old(), simm()]), Some(Value::unknown(Cause::NotFollowed("s_addk_i32 overflow"))), set, scc),
            "s_mulk_i32" => result(Value::op(Op::Mul, vec![old(), simm()]), None, set, scc),
            "s_not_b32" => {
                let v = Value::op(Op::Not, vec![a()]);
                let f = nonzero(&v);
                result(v, Some(f), set, scc);
            }
            "s_brev_b32" => result(Value::op(Op::Brev, vec![a()]), None, set, scc),
            "s_bfm_b64" => {
                // A mask of `a` bits at bit `b`, 64 bits wide.
                if let Some(t) = to {
                    set.push((t, Value::op(Op::Bfm64Lo, vec![a(), b()])));
                    set.push((t + 1, Value::op(Op::Bfm64Hi, vec![a(), b()])));
                }
            }
            "s_sext_i32_i8" => result(Value::op(Op::Sext8, vec![a()]), None, set, scc),
            "s_sext_i32_i16" => result(Value::op(Op::Sext16, vec![a()]), None, set, scc),
            "s_bitset0_b32" => result(Value::op(Op::AndN2, vec![old(), Value::op(Op::Lsl, vec![Value::constant(1), a()])]), None, set, scc),
            "s_bitset1_b32" => result(Value::op(Op::Or, vec![old(), Value::op(Op::Lsl, vec![Value::constant(1), a()])]), None, set, scc),
            "s_add_u32" => result(two(Op::Add), Some(two(Op::Carry)), set, scc),
            "s_sub_u32" => result(two(Op::Sub), Some(two(Op::Borrow)), set, scc),
            "s_addc_u32" => result(
                Value::op(Op::AddC, vec![a(), b(), self.scc.clone()]),
                Some(Value::op(Op::CarryC, vec![a(), b(), self.scc.clone()])),
                set,
                scc,
            ),
            "s_subb_u32" => result(
                Value::op(Op::SubB, vec![a(), b(), self.scc.clone()]),
                Some(Value::op(Op::BorrowB, vec![a(), b(), self.scc.clone()])),
                set,
                scc,
            ),
            "s_add_i32" | "s_sub_i32" => {
                let op = if name == "s_add_i32" { Op::Add } else { Op::Sub };
                result(two(op), Some(Value::unknown(Cause::NotFollowed("signed overflow"))), set, scc);
            }
            "s_mul_i32" => result(two(Op::Mul), None, set, scc),
            "s_mul_hi_u32" => result(two(Op::MulHiU), None, set, scc),
            "s_bfm_b32" => result(two(Op::Bfm), None, set, scc),
            "s_lshl_b32" | "s_lshr_b32" | "s_ashr_i32" | "s_bfe_u32" | "s_bfe_i32" => {
                let op = match name {
                    "s_lshl_b32" => Op::Lsl,
                    "s_lshr_b32" => Op::Lsr,
                    "s_ashr_i32" => Op::Asr,
                    "s_bfe_u32" => Op::BfeU,
                    _ => Op::BfeI,
                };
                let v = two(op);
                let f = nonzero(&v);
                result(v, Some(f), set, scc);
            }
            "s_lshl1_add_u32" | "s_lshl2_add_u32" | "s_lshl3_add_u32" | "s_lshl4_add_u32" => {
                let n = name.as_bytes()[6] - b'0';
                result(two(Op::LshlAdd(n)), Some(Value::unknown(Cause::NotFollowed("s_lshlN_add_u32 carry"))), set, scc);
            }
            "s_min_u32" => result(two(Op::MinU), Some(two(Op::LtU)), set, scc),
            "s_min_i32" => result(two(Op::MinI), Some(two(Op::LtI)), set, scc),
            "s_max_u32" => result(two(Op::MaxU), Some(two(Op::GtU)), set, scc),
            "s_max_i32" => result(two(Op::MaxI), Some(two(Op::GtI)), set, scc),
            "s_pack_ll_b32_b16" => result(two(Op::PackLl), None, set, scc),
            "s_pack_lh_b32_b16" => result(two(Op::PackLh), None, set, scc),
            "s_pack_hh_b32_b16" => result(two(Op::PackHh), None, set, scc),
            "s_cmp_eq_i32" | "s_cmp_eq_u32" => compare(Op::Eq, scc),
            "s_cmp_lg_i32" | "s_cmp_lg_u32" => compare(Op::Lg, scc),
            "s_cmp_gt_i32" => compare(Op::GtI, scc),
            "s_cmp_ge_i32" => compare(Op::GeI, scc),
            "s_cmp_lt_i32" => compare(Op::LtI, scc),
            "s_cmp_le_i32" => compare(Op::LeI, scc),
            "s_cmp_gt_u32" => compare(Op::GtU, scc),
            "s_cmp_ge_u32" => compare(Op::GeU, scc),
            "s_cmp_lt_u32" => compare(Op::LtU, scc),
            "s_cmp_le_u32" => compare(Op::LeU, scc),
            "s_bitcmp0_b32" => compare(Op::BitCmp0, scc),
            "s_bitcmp1_b32" => compare(Op::BitCmp1, scc),
            _ => return false,
        }
        true
    }
}

fn written(fields: &Fields) -> Vec<&Operand> {
    match fields {
        Fields::Sop { dst, .. } => dst.iter().collect(),
        Fields::Smem { data, .. } => data.iter().collect(),
        Fields::Valu(v) => v.dst.iter().chain(v.carry.iter()).collect(),
        Fields::Flat { dst, .. } => dst.iter().collect(),
        _ => Vec::new(),
    }
}

fn written_vgprs<'a>(name: &str, fields: &'a Fields) -> Vec<&'a Operand> {
    match fields {
        // `v_swap_b32` writes its source as well as its destination.
        Fields::Valu(v) if name == "v_swap_b32" => v.dst.iter().chain(v.src.first()).collect(),
        Fields::Valu(v) => v.dst.iter().collect(),
        Fields::Vintrp { dst, .. } => vec![dst],
        Fields::Ds { dst, .. } => dst.iter().collect(),
        Fields::Flat { dst, .. } => dst.iter().collect(),
        Fields::Buffer { data, .. } if !name.contains("store") => data.iter().collect(),
        Fields::Image { data, .. } if !name.contains("store") => vec![data],
        _ => Vec::new(),
    }
}

fn join(block: usize, into: &mut State, from: &State) -> bool {
    let mut changed = false;
    for (slot, (a, b)) in into
        .s
        .iter_mut()
        .zip(&from.s)
        .chain(std::iter::once((&mut into.scc, &from.scc)))
        .chain(into.lanes.iter_mut().zip(&from.lanes))
        .enumerate()
    {
        if *a != *b {
            let top = Value::unknown_at(Cause::Paths, Site::Join(block, slot as u16));
            if *a != top {
                *a = top;
                changed = true;
            }
        }
    }
    changed
}

fn blocks(program: &Program) -> Vec<(std::ops::Range<usize>, Vec<usize>)> {
    let insts = &program.insts;
    let len = program.code.len();
    let before = |at: usize| insts.iter().take_while(|i| i.offset < at).last();
    let flows: Vec<Flow> = insts.iter().map(|i| control(i, len, before).unwrap_or(Flow::Stop)).collect();
    let mut leader = vec![false; insts.len() + 1];
    leader[0] = true;
    for (k, flow) in flows.iter().enumerate() {
        match *flow {
            Flow::Next => continue,
            Flow::Jump(t) | Flow::Branch(t) => {
                if let Some(i) = program.index(t) {
                    leader[i] = true;
                }
            }
            Flow::Stop => {}
        }
        leader[k + 1] = true;
    }
    let starts: Vec<usize> = (0..insts.len()).filter(|&k| leader[k]).collect();
    let block_of: HashMap<usize, usize> = starts.iter().enumerate().map(|(b, &k)| (k, b)).collect();
    starts
        .iter()
        .enumerate()
        .map(|(b, &first)| {
            let end = starts.get(b + 1).copied().unwrap_or(insts.len());
            let target = |t: usize| program.index(t).and_then(|i| block_of.get(&i).copied());
            let next = (end < insts.len()).then_some(b + 1);
            let after = match flows[end - 1] {
                Flow::Next => next.into_iter().collect(),
                Flow::Jump(t) => target(t).into_iter().collect(),
                Flow::Branch(t) => target(t).into_iter().chain(next).collect(),
                Flow::Stop => Vec::new(),
            };
            (first..end, after)
        })
        .collect()
}

pub fn sampler_uses(program: &Program) -> Vec<SamplerUse> {
    let mut uses = Vec::new();
    walk(program, |inst, fields, state| {
        if let Fields::Image { sampler: Some(Operand::Scalar { code, .. }), .. } = fields {
            let gather = inst.name().unwrap_or("").starts_with("image_gather4");
            let source = match state {
                Err(why) => SamplerSource::Other(why.into()),
                Ok(s) => source(std::array::from_fn(|w| s.get(&Operand::Scalar { code: code + w as u8, dwords: 1 }))),
            };
            uses.push(SamplerUse { at: inst.offset, gather, source });
        }
    });
    uses.sort_by_key(|u| u.at);
    uses
}

pub fn scalars_before(program: &Program, wanted: &[(usize, u8)]) -> Vec<Value> {
    let mut out = vec![Value::unknown(Cause::Unreached); wanted.len()];
    walk(program, |inst, _, state| {
        for (k, &(at, sgpr)) in wanted.iter().enumerate() {
            if at == inst.offset {
                out[k] = match state {
                    Err(why) => Value::unknown(why),
                    Ok(s) => s.get(&Operand::Scalar { code: sgpr, dwords: 1 }),
                };
            }
        }
    });
    out
}

fn walk(program: &Program, mut visit: impl FnMut(&Instruction, &Fields, Result<&State, Cause>)) {
    let blocks = blocks(program);
    let lane_map = LaneMap::of(program);
    let start = State {
        s: (0..128).map(|r| Value::start(r as u8)).collect(),
        scc: Value::unknown_at(Cause::NotFollowed("SCC at the start"), Site::StartScc),
        lanes: (0..lane_map.len()).map(|i| Value::unknown_at(Cause::Vector, Site::StartLane(i))).collect(),
    };
    let mut ins: Vec<Option<State>> = vec![None; blocks.len()];
    let mut settled = true;
    if !blocks.is_empty() {
        ins[0] = Some(start);
        let mut work = vec![0usize];
        let mut steps = 0usize;
        let step_limit = (130 + lane_map.len()) * blocks.len() + 64;
        while let Some(b) = work.pop() {
            steps += 1;
            // Each slot of a block only ever falls to "two paths" once.
            if steps > step_limit {
                settled = false;
                break;
            }
            let Some(mut state) = ins[b].clone() else { continue };
            for k in blocks[b].0.clone() {
                state.step(k, &program.insts[k], &program.fields[k], &lane_map);
            }
            for &next in &blocks[b].1 {
                let changed = match &mut ins[next] {
                    slot @ None => {
                        *slot = Some(state.clone());
                        true
                    }
                    Some(old) => join(next, old, &state),
                };
                if changed && !work.contains(&next) {
                    work.push(next);
                }
            }
        }
    }
    for (b, (range, _)) in blocks.iter().enumerate() {
        let mut state = ins[b].clone();
        for k in range.clone() {
            let (inst, fields) = (&program.insts[k], &program.fields[k]);
            let here = match &state {
                None => Err(Cause::Unreached),
                Some(_) if !settled => Err(Cause::Unsettled),
                Some(s) => Ok(s),
            };
            visit(inst, fields, here);
            if let Some(s) = &mut state {
                s.step(k, inst, fields, &lane_map);
            }
        }
    }
}

fn source(words: [Value; 4]) -> SamplerSource {
    if let Some(why) = words.iter().find_map(Value::why) {
        return SamplerSource::Other(why);
    }
    match words.iter().map(Value::as_const).collect::<Option<Vec<u32>>>() {
        Some(v) => SamplerSource::Literal([v[0], v[1], v[2], v[3]]),
        None => SamplerSource::Loaded(words),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mov(dst: u32, value: u32) -> Vec<u32> {
        vec![0xBE80_0000 | dst << 16 | 0x03 << 8 | 0xFF, value]
    }

    fn mov_reg(dst: u32, src: u32) -> Vec<u32> {
        vec![0xBE80_0000 | dst << 16 | 0x03 << 8 | src]
    }

    fn mov64_reg(dst: u32, src: u32) -> Vec<u32> {
        vec![0xBE80_0000 | dst << 16 | 0x04 << 8 | src]
    }

    /// `v_writelane_b32 vdst, ssrc0, ssrc1` (inline constant `lane` is encoded as `128 + lane`).
    fn writelane(vdst: u32, ssrc0: u32, ssrc1: u32) -> Vec<u32> {
        vec![0xD761_0000 | vdst, ssrc0 | ssrc1 << 9]
    }

    /// `v_readlane_b32 sdst, vsrc0, ssrc1` (`vsrc0` is VGPR index; inline constant `lane` is `128 + lane`).
    fn readlane(sdst: u32, vsrc0: u32, ssrc1: u32) -> Vec<u32> {
        vec![0xD760_0000 | sdst, (256 + vsrc0) | ssrc1 << 9]
    }

    fn v_mov_zero(vdst: u32) -> Vec<u32> {
        vec![0x7E00_0280 | vdst << 17]
    }

    fn v_swap(vdst: u32, vsrc: u32) -> Vec<u32> {
        vec![0x7E00_0000 | vdst << 17 | 0x65 << 9 | (256 + vsrc)]
    }

    fn readfirstlane(sdst: u32, vsrc: u32) -> Vec<u32> {
        vec![0x7E00_0500 | sdst << 17 | vsrc]
    }

    fn cbranch_scc0(skip_dwords: u16) -> Vec<u32> {
        vec![0xBF84_0000 | u32::from(skip_dwords)]
    }

    fn sop2(op: u32, dst: u32, src0: u32, src1: u32) -> Vec<u32> {
        vec![0x2 << 30 | op << 23 | dst << 16 | src1 << 8 | src0]
    }

    fn sopk(op: u32, dst: u32, imm: u16) -> Vec<u32> {
        vec![0xB << 28 | op << 23 | dst << 16 | u32::from(imm)]
    }

    /// `s_load_dwordxN s[data:...], s[base:base+1], offset` (`soffset` an SGPR or null); `op` 0
    /// dword, 1 x2, 2 x4, 3 x8.
    fn load(op: u32, data: u32, base: u32, offset: u32, soffset: u32) -> Vec<u32> {
        vec![0x3D << 26 | op << 18 | data << 6 | base >> 1, soffset << 25 | offset]
    }

    fn load4(data: u32, base: u32, offset: u32, soffset: u32) -> Vec<u32> {
        load(2, data, base, offset, soffset)
    }

    /// `s_buffer_load_dwordxN s[data:...], s[base:base+3], offset`; `op` 8 dword, 9 x2, 10 x4.
    fn buffer_load(op: u32, data: u32, base: u32, offset: u32) -> Vec<u32> {
        vec![0x3D << 26 | op << 18 | data << 6 | base >> 1, u32::from(NULL) << 25 | offset]
    }

    fn image(op: u32, rsrc: u32, samp: u32) -> Vec<u32> {
        vec![0x3C << 26 | op << 18 | 1 << 8 | 1 << 3, 4 | (rsrc / 4) << 16 | (samp / 4) << 21]
    }

    fn program(parts: &[Vec<u32>]) -> Program {
        let mut words: Vec<u32> = parts.iter().flatten().copied().collect();
        words.push(0xBF81_0000);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let program = Program::new(&code, false).unwrap();
        let names: Vec<_> = program.insts.iter().filter_map(|i| i.name()).collect();
        assert!(names.contains(&"s_endpgm"), "{names:?}");
        program
    }

    fn uses(parts: &[Vec<u32>]) -> Vec<SamplerUse> {
        sampler_uses(&program(parts))
    }

    fn memory(at: &[(u64, &[u32])]) -> HashMap<u64, u32> {
        at.iter().flat_map(|(base, words)| words.iter().enumerate().map(move |(k, w)| (base + 4 * k as u64, *w))).collect()
    }

    fn resolved(u: &SamplerUse, sgprs: &[(u8, u32)], mem: &HashMap<u64, u32>) -> Result<[u32; 4], Unresolved> {
        let SamplerSource::Loaded(words) = &u.source else { panic!("{:?}", u.source) };
        let sgprs: HashMap<u8, u32> = sgprs.iter().copied().collect();
        resolve(words, |r| sgprs.get(&r).copied(), |at| mem.get(&at).copied())
    }

    const GATHER: u32 = 0x47;
    const SAMPLE: u32 = 0x20;
    const POINT: [u32; 4] = [0x0800_0000, 0x00FF_F000, 0x0000_0000, 0x8000_0000];
    const LINEAR: [u32; 4] = [0x92, 0x00C0_0000, 1 << 20 | 1 << 22 | 2 << 26, 0];

    #[test]
    fn a_sampler_the_program_writes_is_a_literal_with_its_bits() {
        let found = uses(&[mov(16, POINT[0]), mov(17, POINT[1]), mov(18, POINT[2]), mov(19, POINT[3]), image(GATHER, 8, 16)]);
        assert_eq!(found.len(), 1);
        assert!(found[0].gather);
        assert_eq!(found[0].source, SamplerSource::Literal(POINT));
        let bits = SamplerBits::of(POINT);
        assert!(bits.trunc_coord && bits.point());
    }

    /// The console compiler's static sampler: `s_movk_i32`, `s_bfm_b32` and an `s_mov_b64` of a
    /// literal, as the title's pixel shaders build it.
    #[test]
    fn a_static_sampler_built_with_movk_bfm_and_a_64_bit_move_is_a_literal() {
        let found = uses(&[
            sopk(0x00, 36, 0x0092),
            sop2(0x24, 37, 130, 150),
            vec![0xBE80_0000 | 38 << 16 | 0x04 << 8 | 0xFF, 0x1400_0000],
            image(GATHER, 16, 36),
        ]);
        assert_eq!(found[0].source, SamplerSource::Literal([0x92, 3 << 22, 0x1400_0000, 0]));
        let bits = SamplerBits::of([0x92, 3 << 22, 0x1400_0000, 0]);
        assert_eq!((bits.mag, bits.min, bits.mip, bits.trunc_coord), (0, 0, 1, false));
    }

    #[test]
    fn a_sampler_loaded_from_a_user_table_resolves_from_the_start_sgprs_and_memory() {
        let found = uses(&[mov_reg(20, 2), mov(21, 0), load4(16, 20, 0x30, NULL.into()), image(GATHER, 8, 16), image(SAMPLE, 8, 16)]);
        assert_eq!(found.iter().map(|u| u.gather).collect::<Vec<_>>(), [true, false]);
        assert_eq!(found[0].source.depth(), 1);
        let mem = memory(&[(0x2_0030, &POINT)]);
        for u in &found {
            assert_eq!(resolved(u, &[(2, 0x2_0000)], &mem), Ok(POINT));
        }
        assert_eq!(resolved(&found[0], &[(2, 0)], &mem), Err(Unresolved::Null));
        assert_eq!(resolved(&found[0], &[], &mem), Err(Unresolved::NotGiven(2)));
        assert_eq!(resolved(&found[0], &[(2, 0x3_0000)], &mem), Err(Unresolved::Unreadable));
    }

    #[test]
    fn an_soffset_register_moves_the_slot_even_when_it_is_loaded() {
        let known = uses(&[mov(30, 0x40), load4(16, 2, 0x10, 30), image(GATHER, 8, 16)]);
        let mem = memory(&[(0x2_0050, &LINEAR)]);
        assert_eq!(resolved(&known[0], &[(2, 0x2_0000), (3, 0)], &mem), Ok(LINEAR));
        // The index comes from a root constant in a table: s31 = table[0x8] << 4.
        let indexed = uses(&[load(0, 31, 4, 0x8, NULL.into()), sop2(0x1E, 31, 31, 132), load4(16, 2, 0x10, 31), image(GATHER, 8, 16)]);
        assert_eq!(indexed[0].source.depth(), 2);
        let mem = memory(&[(0x2_0050, &LINEAR), (0x5_0008, &[4])]);
        assert_eq!(resolved(&indexed[0], &[(2, 0x2_0000), (3, 0), (4, 0x5_0000), (5, 0)], &mem), Ok(LINEAR));
    }

    #[test]
    fn a_table_address_read_from_memory_is_followed_through_the_pointer() {
        let found = uses(&[load(1, 20, 0, 0x8, NULL.into()), load4(16, 20, 0x20, NULL.into()), image(GATHER, 8, 16)]);
        assert_eq!(found[0].source.depth(), 2);
        let mem = memory(&[(0x1_0008, &[0x0007_0000, 0]), (0x7_0020, &POINT)]);
        assert_eq!(resolved(&found[0], &[(0, 0x1_0000), (1, 0)], &mem), Ok(POINT));
    }

    #[test]
    fn addresses_computed_with_a_carry_and_buffer_loads_through_a_v_sharp_resolve() {
        let added = uses(&[sop2(0x00, 20, 2, 255), vec![0x100], sop2(0x04, 21, 3, 128), load4(16, 20, 0, NULL.into()), image(GATHER, 8, 16)]);
        let mem = memory(&[(0x1_0000_0000, &LINEAR)]);
        assert_eq!(resolved(&added[0], &[(2, 0xFFFF_FF00), (3, 0)], &mem), Ok(LINEAR));

        let vsharp = [0x0006_0000, 0, 0x100, 0];
        let buffered = uses(&[load4(24, 2, 0x40, NULL.into()), buffer_load(10, 16, 24, 0x30), image(GATHER, 8, 16)]);
        let mem = memory(&[(0x2_0040, &vsharp), (0x6_0030, &POINT)]);
        assert_eq!(resolved(&buffered[0], &[(2, 0x2_0000), (3, 0)], &mem), Ok(POINT));
        let short = memory(&[(0x2_0040, &[0x0006_0000, 0, 0x20, 0]), (0x6_0030, &POINT)]);
        assert_eq!(resolved(&buffered[0], &[(2, 0x2_0000), (3, 0)], &short), Ok([0; 4]), "past num_records an s_buffer_load reads 0");
    }

    #[test]
    fn a_sampler_set_in_one_branch_or_from_a_vector_register_is_said_so() {
        let branch = uses(&[load4(16, 2, 0, NULL.into()), vec![0xBF84_0002], mov(16, 0), image(GATHER, 8, 16)]);
        assert_eq!(branch[0].source, SamplerSource::Other(Cause::Paths.into()));
        let vector = uses(&[load4(16, 2, 0, NULL.into()), vec![0x7E00_0500 | 16 << 17], image(GATHER, 8, 16)]);
        assert_eq!(vector[0].source, SamplerSource::Other(Cause::Vector.into()));
        let over = uses(&[load4(16, 2, 0, NULL.into()), vec![0xBE80_0000 | 18 << 16 | 0x1F << 8], image(GATHER, 8, 16)]);
        assert_eq!(over[0].source, SamplerSource::Other(Cause::ProgramCounter.into()));
    }

    #[test]
    fn a_sampler_loaded_before_a_branch_and_used_after_the_join_is_still_followed() {
        let found = uses(&[load4(16, 2, 0, NULL.into()), vec![0xBF84_0002], mov(30, 0), image(GATHER, 8, 16)]);
        let mem = memory(&[(0x2_0000, &POINT)]);
        assert_eq!(resolved(&found[0], &[(2, 0x2_0000), (3, 0)], &mem), Ok(POINT));
    }

    #[test]
    fn filter_fields_follow_the_gfx10_layout() {
        let linear = SamplerBits::of([0, 0, 1 << 20 | 1 << 22 | 2 << 26, 0]);
        assert_eq!((linear.trunc_coord, linear.mag, linear.min, linear.mip), (false, 1, 1, 2));
        assert!(!linear.point());
        assert!(!SamplerBits::of([0, 0, 1 << 22, 0]).point());
    }

    #[test]
    fn a_table_pointer_spilled_to_vgpr_lanes_and_reloaded_is_followed() {
        let found = uses(&[
            writelane(10, 2, 128 + 21),
            writelane(10, 3, 128 + 22),
            mov(2, 0),
            mov(3, 0),
            readlane(12, 10, 128 + 21),
            readlane(13, 10, 128 + 22),
            load4(16, 12, 0x400, NULL.into()),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(found[0].source.depth(), 1);
        let mem = memory(&[(0x2_0400, &POINT)]);
        assert_eq!(resolved(&found[0], &[(2, 0x2_0000), (3, 0)], &mem), Ok(POINT));
    }

    #[test]
    fn a_vgpr_spill_lane_is_invalidated_by_vector_writes_and_differing_paths() {
        let clobbered = uses(&[
            writelane(10, 2, 128 + 21),
            writelane(10, 3, 128 + 22),
            v_mov_zero(10),
            readlane(12, 10, 128 + 21),
            readlane(13, 10, 128 + 22),
            load4(16, 12, 0x400, NULL.into()),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(clobbered[0].source, SamplerSource::Other(Why { cause: Cause::Vector, address: true }));

        let swapped = uses(&[
            writelane(10, 2, 128 + 21),
            writelane(10, 3, 128 + 22),
            v_swap(11, 10),
            readlane(12, 10, 128 + 21),
            readlane(13, 10, 128 + 22),
            load4(16, 12, 0x400, NULL.into()),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(swapped[0].source, SamplerSource::Other(Why { cause: Cause::Vector, address: true }));

        let dynamic_lane = uses(&[
            writelane(10, 2, 128 + 21),
            writelane(10, 3, 128 + 22),
            writelane(10, 4, 5), // lane selector is unknown start SGPR s5
            readlane(12, 10, 128 + 21),
            readlane(13, 10, 128 + 22),
            load4(16, 12, 0x400, NULL.into()),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(dynamic_lane[0].source, SamplerSource::Other(Why { cause: Cause::Vector, address: true }));

        let unwritten = uses(&[
            writelane(10, 2, 128 + 21),
            readlane(12, 10, 128 + 25),
            mov(13, 0),
            load4(16, 12, 0x400, NULL.into()),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(unwritten[0].source, SamplerSource::Other(Why { cause: Cause::Vector, address: true }));

        let paths = uses(&[
            writelane(10, 2, 128 + 21),
            writelane(10, 3, 128 + 22),
            cbranch_scc0(2),
            writelane(10, 4, 128 + 21),
            readlane(12, 10, 128 + 21),
            readlane(13, 10, 128 + 22),
            load4(16, 12, 0x400, NULL.into()),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(paths[0].source, SamplerSource::Other(Why { cause: Cause::Paths, address: true }));
    }

    #[test]
    fn a_register_restored_by_xor_swap_across_a_branch_is_followed() {
        let mem = memory(&[(0x2_0400, &POINT)]);

        // 64-bit table address saved, clobbered with vector values, and restored by s_xor_b64 swap.
        let addr_swap = uses(&[
            mov_reg(20, 2),
            mov(21, 0),
            cbranch_scc0(6),
            mov64_reg(24, 20),
            readfirstlane(20, 0),
            readfirstlane(21, 1),
            sop2(0x13, 24, 24, 20),
            sop2(0x13, 20, 24, 20),
            sop2(0x13, 24, 24, 20),
            load4(16, 20, 0x400, NULL.into()),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(resolved(&addr_swap[0], &[(2, 0x2_0000)], &mem), Ok(POINT));

        // 32-bit S# word saved, clobbered, and restored by s_xor_b32 swap with an intervening VALU.
        let word_swap = uses(&[
            load4(16, 2, 0x400, NULL.into()),
            cbranch_scc0(6),
            mov_reg(30, 16),
            readfirstlane(16, 0),
            sop2(0x12, 16, 16, 30),
            v_mov_zero(1),
            sop2(0x12, 30, 16, 30),
            sop2(0x12, 16, 16, 30),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(resolved(&word_swap[0], &[(2, 0x2_0000), (3, 0)], &mem), Ok(POINT));
    }

    #[test]
    fn distinct_unknowns_do_not_cancel_in_xor() {
        let two_vectors = uses(&[
            mov(17, 0),
            mov(18, 0),
            mov(19, 0),
            readfirstlane(16, 0),
            readfirstlane(20, 1),
            sop2(0x12, 16, 16, 20),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(two_vectors[0].source, SamplerSource::Other(Cause::Vector.into()));

        let diverged_paths = uses(&[
            mov(16, 0),
            cbranch_scc0(2),
            mov(16, 1),
            mov_reg(20, 16),
            cbranch_scc0(2),
            mov(20, 2),
            sop2(0x12, 16, 16, 20),
            mov(17, 0),
            mov(18, 0),
            mov(19, 0),
            image(GATHER, 8, 16),
        ]);
        assert_eq!(diverged_paths[0].source, SamplerSource::Other(Cause::Paths.into()));
    }
}
