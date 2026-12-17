use std::collections::HashMap;

use crate::gfx10::{Fields, Instruction, Operand};

use super::cfg::{Cfg, Terminator, collect_sgpr_rw};
use super::execflow::VgprSet;
use super::lower::inline_const;

const SGPRS: usize = 106;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
struct Bits {
    zero: u32,
    one: u32,
}

impl Bits {
    const UNKNOWN: Self = Self { zero: 0, one: 0 };

    fn exact(v: u32) -> Self {
        Self { zero: !v, one: v }
    }

    fn meet(self, other: Self) -> Self {
        Self { zero: self.zero & other.zero, one: self.one & other.one }
    }

    fn field(self, shift: u32, bits: u32) -> Option<u32> {
        let mask = ((1u64 << bits) - 1) as u32;
        ((((self.zero | self.one) >> shift) & mask) == mask).then_some((self.one >> shift) & mask)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) struct KnownModes {
    pub oob_select: Option<u32>,
    pub stride: Option<u32>,
    pub format: Option<u8>,
    pub aligned_base: bool,
    pub aligned_stride: bool,
    pub add_tid: Option<bool>,
    pub swizzle_zero: bool,
    pub compact_vertex: bool,
}

impl KnownModes {
    pub(crate) fn ignores_index(self) -> bool {
        self.stride == Some(0) && matches!(self.oob_select, Some(2) | Some(3))
    }

    fn is_any_known(self) -> bool {
        self.oob_select.is_some()
            || self.stride.is_some()
            || self.format.is_some()
            || self.aligned_base
            || self.add_tid.is_some()
            || self.swizzle_zero
    }
}

type State = [Bits; SGPRS];

fn read(st: &State, op: &Operand) -> Bits {
    match *op {
        Operand::Scalar { code, .. } if usize::from(code) < SGPRS => st[usize::from(code)],
        Operand::Const(c) => inline_const(c).map_or(Bits::UNKNOWN, Bits::exact),
        Operand::Literal(v) => Bits::exact(v),
        _ => Bits::UNKNOWN,
    }
}

fn step(st: &mut State, inst: &Instruction, wave64: bool, offsets: Option<&mut VgprSet>) {
    let Some(name) = inst.name() else {
        if let Some(set) = offsets {
            *set = VgprSet::default();
        }
        return;
    };
    if name.starts_with("s_movreld_") {
        if let Some(set) = offsets {
            *set = VgprSet::default();
        }
        st.fill(Bits::UNKNOWN);
        return;
    }
    let fields = inst.fields(wave64);
    let known: Option<(usize, Vec<Bits>)> = match &fields {
        Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 1 }), src, imm, .. } => {
            let s = |k: usize| src.get(k).map_or(Bits::UNKNOWN, |op| read(st, op));
            let bits = match name {
                "s_mov_b32" => Some(s(0)),
                "s_movk_i32" => Some(Bits::exact(i32::from(imm.unwrap_or(0) as i16) as u32)),
                "s_cmov_b32" if usize::from(*code) < SGPRS => Some(st[usize::from(*code)].meet(s(0))),
                "s_not_b32" => {
                    let a = s(0);
                    Some(Bits { zero: a.one, one: a.zero })
                }
                "s_brev_b32" => {
                    let a = s(0);
                    Some(Bits { zero: a.zero.reverse_bits(), one: a.one.reverse_bits() })
                }
                "s_bfm_b32" => match (s(0).field(0, 5), s(1).field(0, 5)) {
                    (Some(x), Some(y)) => Some(Bits::exact(((1u32 << x) - 1).wrapping_shl(y))),
                    _ => None,
                },
                "s_lshl_b32" => s(1).field(0, 5).map(|k| {
                    let a = s(0);
                    Bits { zero: (a.zero << k) | ((1u32 << k) - 1), one: a.one << k }
                }),
                "s_lshr_b32" => s(1).field(0, 5).map(|k| {
                    let a = s(0);
                    let hi = if k == 0 { 0 } else { !0u32 << (32 - k) };
                    Bits { zero: (a.zero >> k) | hi, one: a.one >> k }
                }),
                "s_and_b32" => {
                    let (a, b) = (s(0), s(1));
                    Some(Bits { zero: a.zero | b.zero, one: a.one & b.one })
                }
                "s_andn2_b32" => {
                    let (a, b) = (s(0), s(1));
                    Some(Bits { zero: a.zero | b.one, one: a.one & b.zero })
                }
                "s_or_b32" => {
                    let (a, b) = (s(0), s(1));
                    Some(Bits { zero: a.zero & b.zero, one: a.one | b.one })
                }
                "s_orn2_b32" => {
                    let (a, b) = (s(0), s(1));
                    Some(Bits { zero: a.zero & b.one, one: a.one | b.zero })
                }
                "s_xor_b32" => {
                    let (a, b) = (s(0), s(1));
                    Some(Bits { zero: (a.zero & b.zero) | (a.one & b.one), one: (a.one & b.zero) | (a.zero & b.one) })
                }
                "s_cselect_b32" => Some(s(0).meet(s(1))),
                _ => None,
            };
            bits.map(|b| (usize::from(*code), vec![b]))
        }
        Fields::Sop { dst: Some(Operand::Scalar { code, dwords: 2 }), src, .. } if name == "s_mov_b64" => {
            let pair = match src.first() {
                Some(Operand::Scalar { code: s, .. }) if usize::from(*s) + 1 < SGPRS => {
                    vec![st[usize::from(*s)], st[usize::from(*s) + 1]]
                }
                Some(op @ (Operand::Const(_) | Operand::Literal(_))) => {
                    let lo = read(st, op);
                    match (lo.field(0, 32), op) {
                        (Some(v), Operand::Const(c)) if (193..=208).contains(c) => vec![Bits::exact(v), Bits::exact(u32::MAX)],
                        (Some(v), Operand::Const(c)) if (128..=192).contains(c) => vec![Bits::exact(v), Bits::exact(0)],
                        _ => vec![Bits::UNKNOWN, Bits::UNKNOWN],
                    }
                }
                _ => vec![Bits::UNKNOWN, Bits::UNKNOWN],
            };
            Some((usize::from(*code), pair))
        }
        _ => None,
    };
    let (mut r, mut w) = ([false; 128], [false; 128]);
    collect_sgpr_rw(&fields, name, &mut r, &mut w);
    if let Some(set) = offsets {
        if w[126] || w[127] || name.starts_with("v_cmpx_") || name.contains("saveexec") || name.contains("wrexec") {
            *set = VgprSet::default();
        } else {
            update_offsets(set, st, name, &fields);
        }
    }
    for (reg, written) in w.iter().enumerate().take(SGPRS) {
        if *written {
            st[reg] = Bits::UNKNOWN;
        }
    }
    if let Some((at, bits)) = known {
        for (k, b) in bits.into_iter().enumerate() {
            if at + k < SGPRS {
                st[at + k] = b;
            }
        }
    }
}

fn update_offsets(set: &mut VgprSet, st: &State, name: &str, fields: &Fields) {
    let dst = match fields {
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => return,
        Fields::Valu(v) if !name.starts_with("v_movrel") && !name.starts_with("v_swap")
            && !matches!(v.carry, Some(Operand::Vector { .. })) => v.dst,
        Fields::Buffer { data, .. } => *data,
        _ => {
            *set = VgprSet::default();
            return;
        }
    };
    let Some(Operand::Vector { reg, dwords }) = dst else {
        return;
    };
    for k in 0..dwords.max(1) {
        let r = reg.saturating_add(k);
        set.0[usize::from(r >> 6)] &= !(1u64 << (r & 63));
    }
    if name == "v_mad_u32_u24"
        && let Fields::Valu(v) = fields
        && let [a, _, c] = v.src.as_slice()
        && dwords == 1
        && super::exact::plain(v)
    {
        let stride = !read(st, a).zero & 0x00ff_ffff;
        let start = !read(st, c).zero;
        let end = u64::from(stride) * 0x00ff_ffff + u64::from(start) + 0xfff + 15 + 16;
        if (stride | start) & 3 == 0 && end <= 0x7fff_fff0 {
            set.insert(reg);
        }
    }
}

fn is_buffer_access(name: &str) -> bool {
    !name.ends_with("_inv")
        && (name.starts_with("buffer_load_")
            || name.starts_with("buffer_store_")
            || name.starts_with("buffer_atomic_")
            || name.starts_with("tbuffer_load_")
            || name.starts_with("tbuffer_store_"))
}

pub(crate) fn analyze(cfg: &Cfg, wave64: bool) -> HashMap<usize, KnownModes> {
    analyze_buffers(cfg, wave64, false)
}

pub(super) fn analyze_mesh(cfg: &Cfg) -> HashMap<usize, KnownModes> {
    let forward = cfg.blocks.iter().all(|b| {
        matches!(b.term, Terminator::Jump(_) | Terminator::Branch { .. } | Terminator::End)
            && cfg.successors(b.id).iter().all(|&s| s > b.id)
            && !b.insts.iter().any(|i| {
                i.name().is_none_or(|n| n.starts_with("s_set_gpr_idx") || n.starts_with("s_movrel") || n.starts_with("s_subvector_loop_"))
            })
    });
    analyze_buffers(cfg, true, forward)
}

fn analyze_buffers(cfg: &Cfg, wave64: bool, mesh: bool) -> HashMap<usize, KnownModes> {
    let n = cfg.blocks.len();
    let mut out = HashMap::new();
    if n == 0 {
        return out;
    }
    let has_indirect = cfg.blocks.iter().any(|b| matches!(b.term, Terminator::IndirectJump { .. }));
    let mut ins: Vec<Option<State>> = if has_indirect {
        vec![Some([Bits::UNKNOWN; SGPRS]); n]
    } else {
        let mut ins = vec![None; n];
        ins[0] = Some([Bits::UNKNOWN; SGPRS]);
        let mut work = vec![0usize];
        while let Some(b) = work.pop() {
            let Some(mut st) = ins[b] else {
                continue;
            };
            for inst in &cfg.blocks[b].insts {
                step(&mut st, inst, wave64, None);
            }
            if matches!(cfg.blocks[b].term, Terminator::Call { .. } | Terminator::IndirectJump { .. }) {
                st = [Bits::UNKNOWN; SGPRS];
            }
            for succ in cfg.successors(b) {
                let changed = match &mut ins[succ] {
                    Some(cur) => {
                        let mut ch = false;
                        for (a, &x) in cur.iter_mut().zip(&st) {
                            let m = a.meet(x);
                            if m != *a {
                                *a = m;
                                ch = true;
                            }
                        }
                        ch
                    }
                    slot @ None => {
                        *slot = Some(st);
                        true
                    }
                };
                if changed {
                    work.push(succ);
                }
            }
        }
        ins
    };
    let mut incoming: Vec<Option<VgprSet>> = vec![None; if mesh { n } else { 0 }];
    for (b, blk) in cfg.blocks.iter().enumerate() {
        let Some(mut st) = ins[b] else {
            continue;
        };
        let mut offsets = mesh.then(|| incoming[b].unwrap_or_default());
        for inst in &blk.insts {
            if inst.name().is_some_and(is_buffer_access)
                && let Fields::Buffer { rsrc: Operand::Scalar { code, .. }, addr, .. } = inst.fields(wave64)
                && usize::from(code) + 3 < SGPRS
            {
                let r = usize::from(code);
                let known = KnownModes {
                    oob_select: st[r + 3].field(28, 2),
                    stride: st[r + 1].field(16, 14),
                    format: st[r + 3].field(12, 7).map(|f| f as u8),
                    aligned_base: st[r].field(0, 2) == Some(0),
                    aligned_stride: st[r + 1].field(16, 2) == Some(0),
                    add_tid: st[r + 3].field(23, 1).map(|v| v != 0),
                    swizzle_zero: st[r + 1].field(30, 2) == Some(0),
                    compact_vertex: offsets.is_some_and(|set| {
                        matches!(addr, Operand::Vector { reg, dwords: 1 } if set.contains(reg))
                            && st[r + 2].field(0, 32) == Some(u32::MAX)
                    }),
                };
                if known.is_any_known() {
                    out.insert(inst.offset, known);
                }
            }
            step(&mut st, inst, wave64, offsets.as_mut());
        }
        if let Some(set) = offsets {
            for succ in cfg.successors(b) {
                let next = &mut incoming[succ];
                *next = Some(if next.is_some() { VgprSet::default() } else { set });
            }
        }
    }
    let _ = &mut ins;
    out
}

#[doc(hidden)]
pub fn census(code: &[u8], wave64: bool, vgprs: u16) -> Option<[usize; 5]> {
    let cfg = Cfg::build(code, wave64, vgprs).ok()?;
    let known = analyze(&cfg, wave64);
    let all = cfg.blocks.iter().flat_map(|b| &b.insts).filter(|i| i.name().is_some_and(is_buffer_access)).count();
    let mut c = [all, 0, 0, 0, 0];
    for k in known.values() {
        c[1] += usize::from(k.oob_select.is_some());
        c[2] += usize::from(k.stride.is_some());
        c[3] += usize::from(k.oob_select.is_some() && k.stride.is_some());
        c[4] += usize::from(k.oob_select == Some(3) && k.stride == Some(0));
    }
    Some(c)
}
