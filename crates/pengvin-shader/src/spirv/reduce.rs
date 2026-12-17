//! Whole-wave reductions as DPP butterflies: `v_cndmask(IDENTITY)` holds off lanes at the identity, DPP steps and `v_permlanex16` reduce, `v_readlane` reads the result (wave64 folds one half into the other first: the low half, or the high half in the masked DPP8 form).
//! Under Vulkan lanes a pixel wave never launched are not invocations (shuffles from them are undefined), so the butterfly result is replaced by a subgroup reduction of the masked value.

use std::collections::HashMap;

use crate::gfx10::{Fields, Instruction, Operand};

use super::SpirvError;
use super::cfg::collect_sgpr_rw;
use super::lower::LoweringCtx;
use super::ops::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Combine {
    UMin,
    UMax,
    SMin,
    SMax,
    FMin,
    FMax,
    Or,
    And,
    Xor,
    Add,
}

/// `OpGroupNonUniformFMin` / `OpGroupNonUniformFMax` (SPIR-V numbering: `FMin` between
/// `U_Min` 354 and `S_Max` 356, `FMax` between `U_Max` 357 and `Bitwise_And` 359);
/// `ops.rs` carries no names for them.
const OP_GROUP_NON_UNIFORM_F_MIN: u32 = 355;
const OP_GROUP_NON_UNIFORM_F_MAX: u32 = 358;

/// `PENGVIN_WAVE_FMINMAX`: unset, or any value other than `"0"`, enables the float
/// wave-reduction combines here and the LDS barrier-memory fix in `lower.rs`;
/// `"0"` restores the legacy behaviour on both paths.
pub(crate) fn wave_fminmax_enabled() -> bool {
    match std::env::var("PENGVIN_WAVE_FMINMAX") {
        Ok(v) => v != "0",
        Err(_) => true,
    }
}

impl Combine {
    fn of(name: &str) -> Option<Self> {
        Self::of_gated(name, wave_fminmax_enabled())
    }

    fn of_gated(name: &str, enabled: bool) -> Option<Self> {
        Some(match name {
            "v_min_u32" => Self::UMin,
            "v_max_u32" => Self::UMax,
            "v_min_i32" => Self::SMin,
            "v_max_i32" => Self::SMax,
            "v_or_b32" => Self::Or,
            "v_and_b32" => Self::And,
            "v_xor_b32" => Self::Xor,
            "v_add_nc_u32" | "v_add_u32" => Self::Add,
            "v_min_f32" if enabled => Self::FMin,
            "v_max_f32" if enabled => Self::FMax,
            _ => return None,
        })
    }

    pub(crate) fn identity(self) -> u32 {
        match self {
            Self::UMin | Self::And => u32::MAX,
            Self::UMax | Self::Or | Self::Xor | Self::Add => 0,
            Self::SMin => i32::MAX as u32,
            Self::SMax => i32::MIN as u32,
            // Float identities, as the VGPR bit patterns the integer path carries: +inf / -inf.
            Self::FMin => 0x7f80_0000,
            Self::FMax => 0xff80_0000,
        }
    }

    fn is_float(self) -> bool {
        matches!(self, Self::FMin | Self::FMax)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    Capture { slot: usize, reg: u8, op: Combine },
    Settle { slot: usize, reg: u8, tmp: u8 },
    Fold { slot: usize, op: Combine, high: bool },
    Read { slot: usize, high: bool },
}

fn literal(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Const(c @ 128..=192) => Some(u32::from(c - 128)),
        Operand::Const(c @ 193..=208) => Some(0u32.wrapping_sub(u32::from(c - 192))),
        Operand::Literal(x) => Some(x),
        _ => None,
    }
}

fn vreg(op: &Operand) -> Option<u8> {
    match *op {
        Operand::Vector { reg, dwords: 1 } => Some(reg),
        _ => None,
    }
}

fn covers(op: &Operand, reg: u8) -> bool {
    matches!(*op, Operand::Vector { reg: r, dwords } if (u16::from(r)..u16::from(r) + u16::from(dwords)).contains(&u16::from(reg)))
}

fn writes_vgpr(fields: &Fields, name: &str, reg: u8) -> bool {
    let store = name.contains("_store") || name.starts_with("exp");
    match fields {
        Fields::Valu(v) => {
            v.dst.as_ref().is_some_and(|d| covers(d, reg))
                || (name == "v_swap_b32" && v.src.iter().any(|s| covers(s, reg)))
        }
        Fields::Vintrp { dst, .. } => covers(dst, reg),
        Fields::Ds { dst, .. } => dst.as_ref().is_some_and(|d| covers(d, reg)),
        Fields::Buffer { data, .. } => !store && data.as_ref().is_some_and(|d| covers(d, reg)),
        Fields::Image { data, .. } => !store && covers(data, reg),
        Fields::Flat { dst, .. } => dst.as_ref().is_some_and(|d| covers(d, reg)),
        _ => false,
    }
}

fn writes_exec(fields: &Fields, name: &str) -> bool {
    let (mut read, mut write) = ([false; 128], [false; 128]);
    collect_sgpr_rw(fields, name, &mut read, &mut write);
    write[126]
        || write[127]
        || name.contains("exec")
        || name.starts_with("v_cmpx")
        || name.starts_with("s_setpc")
        || name.starts_with("s_swappc")
}

fn writes_sgpr(fields: &Fields, name: &str, code: u8, dwords: u8) -> bool {
    let (mut read, mut write) = ([false; 128], [false; 128]);
    collect_sgpr_rw(fields, name, &mut read, &mut write);
    (code..code.saturating_add(dwords)).any(|c| write.get(usize::from(c)).copied().unwrap_or(true))
}

struct Inst<'a> {
    name: &'a str,
    fields: Fields,
}

fn next_use(insts: &[Inst], from: usize, reg: u8, also: Option<u8>) -> Option<usize> {
    for (k, inst) in insts.iter().enumerate().skip(from + 1) {
        let touches = |r: u8| match &inst.fields {
            Fields::Valu(v) => {
                v.src.iter().any(|s| covers(s, r)) || writes_vgpr(&inst.fields, inst.name, r)
            }
            _ => writes_vgpr(&inst.fields, inst.name, r),
        };
        if touches(reg) {
            return Some(k);
        }
        if also.is_some_and(touches) || writes_exec(&inst.fields, inst.name) {
            return None;
        }
        if !matches!(
            inst.fields,
            Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } | Fields::Valu(_)
        ) {
            return None;
        }
    }
    None
}

fn dpp_step(inst: &Inst, reg: u8, op: Combine, ctrl: u16) -> bool {
    let Fields::Valu(v) = &inst.fields else {
        return false;
    };
    Combine::of(inst.name) == Some(op)
        && v.dst.as_ref().and_then(vreg) == Some(reg)
        && v.src.len() == 2
        && v.src.iter().all(|s| vreg(s) == Some(reg))
        && v.neg == 0
        && v.abs == 0
        && !v.clamp
        && v.sdwa.is_none()
        && matches!(v.dpp, Some(crate::gfx10::Dpp::Row { ctrl: c, row_mask: 0xf, bank_mask: 0xf, fi: true, .. }) if c == ctrl)
}

const LANES_STEPS: [u32; 3] = [0x00de_54c1, 0x0093_6012, 0x0000_0924];

fn dpp8_step(inst: &Inst, reg: u8, op: Combine, sel: u32) -> bool {
    let Fields::Valu(v) = &inst.fields else {
        return false;
    };
    Combine::of(inst.name) == Some(op)
        && v.dst.as_ref().and_then(vreg) == Some(reg)
        && v.src.len() == 2
        && v.src.iter().all(|s| vreg(s) == Some(reg))
        && v.neg == 0
        && v.abs == 0
        && !v.clamp
        && v.sdwa.is_none()
        && matches!(v.dpp, Some(crate::gfx10::Dpp::Lanes { sel: s, .. }) if s == sel)
}

/// The DPP8 butterfly's last step, `op reg, reg, reg row_mirror` writing every lane: lane `i` takes lane `15 - i` of its row.
/// FI and BOUND_CTRL are not looked at: with every lane on no source lane is off, and row_mirror never leaves the row.
fn row_mirror_step(inst: &Inst, reg: u8, op: Combine) -> bool {
    let Fields::Valu(v) = &inst.fields else {
        return false;
    };
    Combine::of(inst.name) == Some(op)
        && v.dst.as_ref().and_then(vreg) == Some(reg)
        && v.src.len() == 2
        && v.src.iter().all(|s| vreg(s) == Some(reg))
        && v.neg == 0
        && v.abs == 0
        && !v.clamp
        && v.sdwa.is_none()
        && matches!(
            v.dpp,
            Some(crate::gfx10::Dpp::Row {
                ctrl: 0x140,
                row_mask: 0xf,
                bank_mask: 0xf,
                ..
            })
        )
}

/// The mask a masked reduction holds its lanes under: `s_and_b32` (wave32) or `s_and_b64` (wave64) of the saved exec with another mask, into a register apart from the saved one.
fn and_with_saved(inst: &Inst, saved: u8, dwords: u8) -> Option<u8> {
    if inst.name != if dwords == 2 { "s_and_b64" } else { "s_and_b32" } {
        return None;
    }
    let Fields::Sop {
        dst: Some(Operand::Scalar { code, dwords: d }),
        src,
        ..
    } = &inst.fields
    else {
        return None;
    };
    let from_saved = |op: &Operand| *op == (Operand::Scalar { code: saved, dwords });
    let apart = code.abs_diff(saved) >= dwords;
    (*d == dwords && src.len() == 2 && src.iter().any(from_saved) && apart).then_some(*code)
}

fn plain(v: &crate::gfx10::Valu) -> bool {
    v.neg == 0 && v.abs == 0 && !v.clamp && v.omod == 0 && v.sdwa.is_none() && v.dpp.is_none()
}

pub(crate) fn plan(block: &[Instruction], wave64: bool) -> HashMap<usize, Act> {
    let mut acts = HashMap::new();
    if !block.iter().any(|i| i.name() == Some("v_permlanex16_b32")) {
        return acts;
    }
    let insts: Vec<Inst> = block
        .iter()
        .map(|i| Inst {
            name: i.name().unwrap_or(""),
            fields: i.fields(wave64),
        })
        .collect();
    let mut slot = 0usize;
    for (at, inst) in insts.iter().enumerate() {
        let saveexec = if wave64 {
            "s_or_saveexec_b64"
        } else {
            "s_or_saveexec_b32"
        };
        if inst.name != saveexec {
            continue;
        }
        let Fields::Sop {
            dst:
                Some(Operand::Scalar {
                    code: saved,
                    dwords,
                }),
            src,
            ..
        } = &inst.fields
        else {
            continue;
        };
        if src.first().and_then(literal) != Some(u32::MAX) || *dwords != if wave64 { 2 } else { 1 }
        {
            continue;
        }
        let (saved, dwords) = (*saved, *dwords);
        let mut found = None;
        let mut derived: Option<u8> = None;
        let mut from_derived = None;
        for (k, i) in insts.iter().enumerate().skip(at + 1) {
            if writes_exec(&i.fields, i.name) || writes_sgpr(&i.fields, i.name, saved, dwords) {
                break;
            }
            if let Some(m) = and_with_saved(i, saved, dwords) {
                derived = Some(m);
                continue;
            }
            if derived.is_some_and(|m| writes_sgpr(&i.fields, i.name, m, dwords)) {
                derived = None;
            }
            if i.name != "v_cndmask_b32" {
                continue;
            }
            let Fields::Valu(v) = &i.fields else { break };
            if v.src.len() != 3 || !plain(v) {
                continue;
            }
            if v.src[2]
                == (Operand::Scalar {
                    code: saved,
                    dwords,
                })
            {
                found = Some((k, false));
                break;
            }
            if from_derived.is_none()
                && derived.is_some_and(|m| v.src[2] == (Operand::Scalar { code: m, dwords }))
            {
                from_derived = Some((k, true));
            }
        }
        let Some((mask_at, masked)) = found.or(from_derived) else {
            continue;
        };
        let Fields::Valu(v) = &insts[mask_at].fields else {
            continue;
        };
        let (Some(reg), Some(ident)) = (v.dst.as_ref().and_then(vreg), literal(&v.src[0])) else {
            continue;
        };
        if vreg(&v.src[1]).is_none() {
            continue;
        }
        let Some(first) = next_use(&insts, mask_at, reg, None) else {
            continue;
        };
        let Some(op) = Combine::of(insts[first].name) else {
            continue;
        };
        if op.identity() != ident {
            continue;
        }
        let mut at_step = mask_at;
        let mut ok = true;
        if masked {
            for step in 0..4 {
                let next = next_use(&insts, at_step, reg, None);
                let fits = next.is_some_and(|k| match LANES_STEPS.get(step) {
                    Some(&sel) => dpp8_step(&insts[k], reg, op, sel),
                    None => row_mirror_step(&insts[k], reg, op),
                });
                match next {
                    Some(k) if fits => at_step = k,
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        } else {
            for ctrl in [0xb1u16, 0x4e, 0x141, 0x140] {
                match next_use(&insts, at_step, reg, None) {
                    Some(k) if dpp_step(&insts[k], reg, op, ctrl) => at_step = k,
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if !ok {
            continue;
        }
        let Some(perm) = next_use(&insts, at_step, reg, None) else {
            continue;
        };
        let Fields::Valu(pv) = &insts[perm].fields else {
            continue;
        };
        let Some(tmp) = pv.dst.as_ref().and_then(vreg) else {
            continue;
        };
        if insts[perm].name != "v_permlanex16_b32"
            || tmp == reg
            || pv.src.len() < 3
            || vreg(&pv.src[0]) != Some(reg)
            || literal(&pv.src[1]) != Some(0)
            || literal(&pv.src[2]) != Some(0)
            || pv.opsel != 0
        {
            continue;
        }
        let Some(join) = next_use(&insts, perm, reg, Some(tmp)) else {
            continue;
        };
        let Fields::Valu(jv) = &insts[join].fields else {
            continue;
        };
        let pair = (jv.src.first().and_then(vreg), jv.src.get(1).and_then(vreg));
        if Combine::of(insts[join].name) != Some(op)
            || jv.dst.as_ref().and_then(vreg) != Some(reg)
            || jv.src.len() != 2
            || !plain(jv)
            || !(pair == (Some(reg), Some(tmp)) || pair == (Some(tmp), Some(reg)))
        {
            continue;
        }
        let mut end = join;
        let mut steps = vec![
            (mask_at, Act::Capture { slot, reg, op }),
            (join, Act::Settle { slot, reg, tmp }),
        ];
        if wave64 {
            let Some(read) = next_use(&insts, join, reg, None) else {
                continue;
            };
            let Fields::Valu(rv) = &insts[read].fields else {
                continue;
            };
            let Some(Operand::Scalar {
                code: sa,
                dwords: 1,
            }) = rv.dst
            else {
                continue;
            };
            let half = super::execflow::const_lane(&rv.src[1], true);
            if insts[read].name != "v_readlane_b32"
                || vreg(&rv.src[0]) != Some(reg)
                || !matches!(half, Some(0 | 32))
            {
                continue;
            }
            let high = half == Some(32);
            let Some(fold) = next_use(&insts, read, reg, None) else {
                continue;
            };
            let Fields::Valu(fv) = &insts[fold].fields else {
                continue;
            };
            if Combine::of(insts[fold].name) != Some(op)
                || fv.dst.as_ref().and_then(vreg) != Some(reg)
                || fv.src.len() != 2
                || !plain(fv)
                || fv.src[0]
                    != (Operand::Scalar {
                        code: sa,
                        dwords: 1,
                    })
                || vreg(&fv.src[1]) != Some(reg)
                || insts[read + 1..fold]
                    .iter()
                    .any(|i| writes_sgpr(&i.fields, i.name, sa, 1))
            {
                continue;
            }
            steps.push((read, Act::Read { slot, high }));
            steps.push((fold, Act::Fold { slot, op, high }));
            end = fold;
        }
        for (k, i) in insts.iter().enumerate().skip(end + 1) {
            if writes_vgpr(&i.fields, i.name, reg) {
                break;
            }
            let Fields::Valu(rv) = &i.fields else {
                continue;
            };
            if i.name == "v_readlane_b32"
                && vreg(&rv.src[0]) == Some(reg)
                && let Some(lane) = super::execflow::const_lane(&rv.src[1], wave64)
            {
                steps.push((
                    k,
                    Act::Read {
                        slot,
                        high: wave64 && lane >= 32,
                    },
                ));
            } else if i.name == "v_readfirstlane_b32"
                && !wave64
                && rv.src.first().and_then(vreg) == Some(reg)
            {
                steps.push((k, Act::Read { slot, high: false }));
            }
        }
        if steps.iter().any(|(k, _)| acts.contains_key(k)) {
            continue;
        }
        acts.extend(steps);
        slot += 1;
    }
    acts
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Reduction {
    rows: [u32; 4],
    lo: u32,
    hi: u32,
}

impl LoweringCtx<'_> {
    fn reduce_combine(&mut self, op: Combine, a: u32, b: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        match op {
            Combine::UMin => self.b.glsl(u32_ty, GLSL_U_MIN, &[a, b]),
            Combine::UMax => self.b.glsl(u32_ty, GLSL_U_MAX, &[a, b]),
            Combine::SMin => self.b.glsl(u32_ty, GLSL_S_MIN, &[a, b]),
            Combine::SMax => self.b.glsl(u32_ty, GLSL_S_MAX, &[a, b]),
            Combine::Or => self.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]),
            Combine::And => self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, b]),
            Combine::Xor => self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]),
            Combine::Add => self.b.emit_res(OP_I_ADD, u32_ty, &[a, b]),
            // The scalar pair combine of `v_min_f32` / `v_max_f32` in `valu.rs`: `NMin`/`NMax`
            // on the flushed, bitcast operands, with the result returned to the u32 VGPR domain.
            Combine::FMin => {
                let f32_ty = self.b.ty_f32();
                let a = self.flush_f32_input(a);
                let b = self.flush_f32_input(b);
                let a = self.b.bitcast(f32_ty, a);
                let b = self.b.bitcast(f32_ty, b);
                let r = self.b.glsl(f32_ty, GLSL_N_MIN, &[a, b]);
                self.b.bitcast(u32_ty, r)
            }
            Combine::FMax => {
                let f32_ty = self.b.ty_f32();
                let a = self.flush_f32_input(a);
                let b = self.flush_f32_input(b);
                let a = self.b.bitcast(f32_ty, a);
                let b = self.b.bitcast(f32_ty, b);
                let r = self.b.glsl(f32_ty, GLSL_N_MAX, &[a, b]);
                self.b.bitcast(u32_ty, r)
            }
        }
    }

    fn reduce_row(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let lane = self.subgroup_local_id();
        let c4 = self.b.const_u32(4);
        self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lane, c4])
    }

    fn reduce_over_row(&mut self, op: Combine, value: u32, row: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let mine = self.reduce_row();
        let k = self.b.const_u32(row);
        let inside = self.b.emit_res(OP_I_EQUAL, bool_ty, &[mine, k]);
        let ident = self.b.const_u32(op.identity());
        let value = self.b.select(u32_ty, inside, value, ident);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_ARITHMETIC);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let opcode = match op {
            Combine::Add => OP_GROUP_NON_UNIFORM_I_ADD,
            Combine::SMin => OP_GROUP_NON_UNIFORM_S_MIN,
            Combine::UMin => OP_GROUP_NON_UNIFORM_U_MIN,
            Combine::SMax => OP_GROUP_NON_UNIFORM_S_MAX,
            Combine::UMax => OP_GROUP_NON_UNIFORM_U_MAX,
            Combine::And => OP_GROUP_NON_UNIFORM_BITWISE_AND,
            Combine::Or => OP_GROUP_NON_UNIFORM_BITWISE_OR,
            Combine::Xor => OP_GROUP_NON_UNIFORM_BITWISE_XOR,
            Combine::FMin => OP_GROUP_NON_UNIFORM_F_MIN,
            Combine::FMax => OP_GROUP_NON_UNIFORM_F_MAX,
        };
        if op.is_float() {
            // The identity select above already ran in the u32 VGPR domain (+inf/-inf bits);
            // reduce in f32 and return the result to that domain for the u32 row locals.
            let f32_ty = self.b.ty_f32();
            let value = self.flush_f32_input(value);
            let value = self.b.bitcast(f32_ty, value);
            let reduced = self
                .b
                .emit_res(opcode, f32_ty, &[scope, GROUP_OPERATION_REDUCE, value]);
            return self.b.bitcast(u32_ty, reduced);
        }
        self.b
            .emit_res(opcode, u32_ty, &[scope, GROUP_OPERATION_REDUCE, value])
    }

    fn reduce_pick(&mut self, values: &[u32], index: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let mut out = values[0];
        for (k, &v) in values.iter().enumerate().skip(1) {
            let c = self.b.const_u32(k as u32);
            let hit = self.b.emit_res(OP_I_EQUAL, bool_ty, &[index, c]);
            out = self.b.select(u32_ty, hit, v, out);
        }
        out
    }

    pub(crate) fn lower_with_reductions(
        &mut self,
        inst: &Instruction,
        act: Option<Act>,
    ) -> Result<(), SpirvError> {
        let Some(act) = act else {
            return self.lower_inst(inst);
        };
        let u32_ty = self.b.ty_u32();
        let slot = match act {
            Act::Capture { slot, .. }
            | Act::Settle { slot, .. }
            | Act::Fold { slot, .. }
            | Act::Read { slot, .. } => slot,
        };
        let live = self.reductions.get(&slot).copied();
        let n_rows = if self.wave64 { 4 } else { 2 };
        match act {
            Act::Capture { reg, op, .. } => {
                self.lower_inst(inst)?;
                let masked = self.read_vgpr(reg);
                let zero = self.b.const_u32(0);
                let mut rows = [0u32; 4];
                let mut values = Vec::new();
                for (k, row) in rows.iter_mut().enumerate().take(n_rows) {
                    let v = self.reduce_over_row(op, masked, k as u32);
                    values.push(v);
                    *row = self.b.local_var_init(u32_ty, zero);
                    self.b.store(*row, v);
                }
                let mut lo_v = self.reduce_combine(op, values[0], values[1]);
                let mut hi_v = if self.wave64 {
                    self.reduce_combine(op, values[2], values[3])
                } else {
                    lo_v
                };
                if self.w64.active() && !self.w64_local_half {
                    let own = self.reduce_combine(op, lo_v, hi_v);
                    let ident = self.b.const_u32(op.identity());
                    (lo_v, hi_v) = self.w64_exchange_halves(own, ident);
                }
                let lo = self.b.local_var_init(u32_ty, zero);
                let hi = self.b.local_var_init(u32_ty, zero);
                self.b.store(lo, lo_v);
                self.b.store(hi, hi_v);
                self.reductions.insert(slot, Reduction { rows, lo, hi });
                Ok(())
            }
            Act::Settle { reg, tmp, .. } => {
                self.lower_inst(inst)?;
                let Some(r) = live else { return Ok(()) };
                let rows: Vec<u32> = r.rows[..n_rows]
                    .iter()
                    .map(|&v| self.b.load(u32_ty, v))
                    .collect();
                let row = self.reduce_row();
                let one = self.b.const_u32(1);
                let other = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[row, one]);
                let across = self.reduce_pick(&rows, other);
                self.write_vgpr_raw(tmp, across);
                let lo = self.b.load(u32_ty, r.lo);
                let value = if self.wave64 {
                    let hi = self.b.load(u32_ty, r.hi);
                    let c1 = self.b.const_u32(1);
                    let half = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[row, c1]);
                    self.reduce_pick(&[lo, hi], half)
                } else {
                    lo
                };
                self.write_vgpr_raw(reg, value);
                Ok(())
            }
            Act::Fold { op, high, .. } => {
                self.lower_inst(inst)?;
                let Some(r) = live else { return Ok(()) };
                let lo = self.b.load(u32_ty, r.lo);
                let hi = self.b.load(u32_ty, r.hi);
                let read = if high { hi } else { lo };
                let new_lo = self.reduce_combine(op, read, lo);
                let new_hi = self.reduce_combine(op, read, hi);
                self.b.store(r.lo, new_lo);
                self.b.store(r.hi, new_hi);
                Ok(())
            }
            Act::Read { high, .. } => {
                let (Some(r), Fields::Valu(v)) = (live, inst.fields(self.wave64)) else {
                    return self.lower_inst(inst);
                };
                let Some(Operand::Scalar { code, .. }) = v.dst else {
                    return self.lower_inst(inst);
                };
                self.at = inst.offset as u32;
                let value = self.b.load(u32_ty, if high { r.hi } else { r.lo });
                self.write_sgpr(code, value);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAVE32_MIN_MAX: &[u32] = &[
        0xbe963dc1,
        0xd501008e, 0x005a06c1,
        0x271d1cfa, 0xff04b18e,
        0x271d1cfa, 0xff044e8e,
        0x271d1cfa, 0xff05418e,
        0x271d1cfa, 0xff05408e,
        0xd778008f, 0x0201018e,
        0x271d1d8f,
        0xbefe0316,
        0x025b00f9, 0x8605062d,
        0xbe983dc1,
        0xd7600015, 0x00013f8e,
        0xd501008e, 0x00625a80,
        0x291d1cfa, 0xff04b18e,
        0x291d1cfa, 0xff044e8e, 0x291d1cfa, 0xff05418e, 0x291d1cfa, 0xff05408e, 0xd778008f,
        0x0201018e,
        0x291d1d8f,
        0xbefe0318,
        0xd7600017, 0x00013f8e,
        0xbf810000,
    ];

    #[test]
    fn finds_wave32_min_max_reductions() {
        let acts = plan_of(WAVE32_MIN_MAX);
        assert_eq!(
            acts.get(&1),
            Some(&Act::Capture {
                slot: 0,
                reg: 142,
                op: Combine::UMin
            })
        );
        assert_eq!(
            acts.get(&7),
            Some(&Act::Settle {
                slot: 0,
                reg: 142,
                tmp: 143
            })
        );
        assert_eq!(
            acts.get(&11),
            Some(&Act::Read {
                slot: 0,
                high: false
            })
        );
        assert_eq!(
            acts.get(&12),
            Some(&Act::Capture {
                slot: 1,
                reg: 142,
                op: Combine::UMax
            })
        );
        assert_eq!(
            acts.get(&18),
            Some(&Act::Settle {
                slot: 1,
                reg: 142,
                tmp: 143
            })
        );
        assert_eq!(
            acts.get(&20),
            Some(&Act::Read {
                slot: 1,
                high: false
            })
        );
        assert_eq!(acts.len(), 6);
    }

    fn plan_of(words: &[u32]) -> HashMap<usize, Act> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).expect("decodes");
        plan(&insts, false)
    }

    const MASKED_MIN_MAX: [u32; 38] = [
        0xbe813dc1,
        0x8702013e,
        0xd5010006, 0x000a70c1,
        0x260c0ce9, 0xde54c106,
        0x260c0ce9, 0x93601206,
        0x260c0ce9, 0x00092406,
        0x260c0cfa, 0xff094006,
        0xd7780007, 0x02010106,
        0x260c0d07,
        0xd7600037, 0x00010106,
        0xbefe0301,
        0x7e700340,
        0xbe813dc1,
        0x8702013e,
        0xd5010006, 0x000a7080,
        0x280c0ce9, 0xde54c106,
        0x280c0ce9, 0x93601206,
        0x280c0ce9, 0x00092406,
        0x280c0cfa, 0xff094006,
        0xd7780007, 0x02010106,
        0x280c0d07,
        0xd7600003, 0x00010106,
        0xbefe0301,
        0xbf810000,
    ];

    #[test]
    fn finds_masked_dpp8_min_max_reductions() {
        let acts = plan_of(&MASKED_MIN_MAX);
        assert_eq!(
            acts.get(&2),
            Some(&Act::Capture {
                slot: 0,
                reg: 6,
                op: Combine::UMin
            })
        );
        assert_eq!(
            acts.get(&8),
            Some(&Act::Settle {
                slot: 0,
                reg: 6,
                tmp: 7
            })
        );
        assert_eq!(
            acts.get(&9),
            Some(&Act::Read {
                slot: 0,
                high: false
            })
        );
        assert_eq!(
            acts.get(&14),
            Some(&Act::Capture {
                slot: 1,
                reg: 6,
                op: Combine::UMax
            })
        );
        assert_eq!(
            acts.get(&20),
            Some(&Act::Settle {
                slot: 1,
                reg: 6,
                tmp: 7
            })
        );
        assert_eq!(
            acts.get(&21),
            Some(&Act::Read {
                slot: 1,
                high: false
            })
        );
        assert_eq!(acts.len(), 6);
    }

    const MASKED_OR: &[u32] = &[
        0xbe843dc1,
        0x8703043e,
        0xbf8c3f70,
        0xd5010006, 0x000e8680,
        0x380c0ce9, 0xde54c106,
        0x380c0ce9, 0x93601206,
        0x380c0ce9, 0x00092406,
        0x380c0cfa, 0xff094006,
        0xd7780007, 0x02010106,
        0x380c0d07,
        0xd7600003, 0x00010106,
        0xbefe0304,
        0xbf810000,
    ];

    #[test]
    fn finds_masked_dpp8_or_reduction() {
        let acts = plan_of(MASKED_OR);
        assert_eq!(
            acts.get(&3),
            Some(&Act::Capture {
                slot: 0,
                reg: 6,
                op: Combine::Or
            })
        );
        assert_eq!(
            acts.get(&9),
            Some(&Act::Settle {
                slot: 0,
                reg: 6,
                tmp: 7
            })
        );
        assert_eq!(
            acts.get(&10),
            Some(&Act::Read {
                slot: 0,
                high: false
            })
        );
        assert_eq!(acts.len(), 3);
    }

    #[test]
    fn leaves_other_masked_dpp8_forms_alone() {
        let min = |at: usize, words: &[u32]| {
            let mut block = MASKED_MIN_MAX[..at].to_vec();
            block.extend_from_slice(words);
            block.extend_from_slice(&MASKED_MIN_MAX[at + 1..17]);
            block.push(0xbf810000);
            plan_of(&block)
        };
        assert_eq!(min(1, &[0x8702013e]).len(), 3);
        assert_eq!(min(1, &[0x87023e01]).len(), 3);
        assert!(min(1, &[0x8702053e]).is_empty());
        assert!(min(1, &[0x8702013e, 0xbe82033e]).is_empty());
        assert!(min(1, &[0x8702013e, 0xbefe0301]).is_empty());
        assert!(min(5, &[0xde54c106, 0x7e120306]).is_empty());
        assert!(min(3, &[0x000670c1]).is_empty());
        assert!(min(3, &[0x000a7080]).is_empty());
        assert!(min(9, &[0xe0092406]).is_empty());
    }

    #[test]
    fn leaves_masked_quad_perm_butterfly_alone() {
        let acts = plan_of(&[
            0xbe963dc1,
            0x8702163e,
            0xd501008e, 0x000a06c1,
            0x271d1cfa, 0xff04b18e,
            0x271d1cfa, 0xff044e8e,
            0x271d1cfa, 0xff05418e,
            0x271d1cfa, 0xff05408e,
            0xd778008f, 0x0201018e,
            0x271d1d8f,
            0xbefe0316,
            0xd7600015, 0x00013f8e,
            0xbf810000,
        ]);
        assert!(acts.is_empty());
    }

    #[test]
    fn recognised_reductions_lower_to_subgroup_reductions() {
        use crate::spirv::ops::{
            OP_GROUP_NON_UNIFORM_BITWISE_OR, OP_GROUP_NON_UNIFORM_U_MAX, OP_GROUP_NON_UNIFORM_U_MIN,
        };
        use crate::spirv::{
            ShaderOptions, ShaderStage, translate_gfx10_to_spirv, whole_wave_reductions,
        };
        let mut other = MASKED_MIN_MAX;
        other[9] = 0xe0092406;
        let blocks: [(&[u32], &[usize], [usize; 3]); 4] = [
            (&MASKED_MIN_MAX, &[0x8, 0x54], [2, 2, 0]),
            (MASKED_OR, &[0xc], [0, 0, 2]),
            (WAVE32_MIN_MAX, &[0x4, 0x50], [2, 2, 0]),
            (&other, &[0x54], [0, 2, 0]),
        ];
        let options = ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: false,
            ..ShaderOptions::default()
        };
        for (words, captures, reductions) in blocks {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            assert_eq!(
                whole_wave_reductions(&bytes, false).expect("decodes"),
                captures
            );
            let spirv = translate_gfx10_to_spirv(&bytes, &options)
                .expect("translates")
                .words;
            let mut found = [0usize; 3];
            let mut at = 5;
            while at < spirv.len() {
                let op = spirv[at] & 0xffff;
                for (n, kind) in found.iter_mut().zip([
                    OP_GROUP_NON_UNIFORM_U_MIN,
                    OP_GROUP_NON_UNIFORM_U_MAX,
                    OP_GROUP_NON_UNIFORM_BITWISE_OR,
                ]) {
                    *n += usize::from(op == kind);
                }
                at += ((spirv[at] >> 16) as usize).max(1);
            }
            assert_eq!(
                found, reductions,
                "the block with v_cndmask at {captures:#x?}"
            );
        }
    }

    /// Pixel program 1c5b457d at 0x5e88: the lowest light bit of the wave, under `s[64:65] & exec`.
    const W64_MASKED_MIN: [u32; 21] = [
        0xbe8a25c1,
        0x878c0a40,
        0xd5010005, 0x003280c1,
        0x260a0ae9, 0xde54c105,
        0x260a0ae9, 0x93601205,
        0x260a0ae9, 0x00092405,
        0x260a0afa, 0xff094005,
        0xd7780006, 0x02010105,
        0x260a0b06,
        0xd760000c, 0x00014105,
        0x260a0a0c,
        0xd760004d, 0x00010105,
        0xbefe040a,
    ];

    /// The same program at 0x5ee0: the highest light bit, which ends its light loop at 0x5fc8.
    const W64_MASKED_MAX: [u32; 21] = [
        0xbe8a25c1,
        0x878c0a40,
        0xd5010005, 0x00328080,
        0x280a0ae9, 0xde54c105,
        0x280a0ae9, 0x93601205,
        0x280a0ae9, 0x00092405,
        0x280a0afa, 0xff094005,
        0xd7780006, 0x02010105,
        0x280a0b06,
        0xd760000c, 0x00014105,
        0x280a0a0c,
        0xd760000c, 0x00010105,
        0xbefe040a,
    ];

    /// The same program at 0x6008, inside the loop: the wave's light words ORed.
    const W64_MASKED_OR: [u32; 22] = [
        0xbe8425c1,
        0x87860440,
        0xbf8c3f70,
        0xd5010005, 0x001a9a80,
        0x380a0ae9, 0xde54c105,
        0x380a0ae9, 0x93601205,
        0x380a0ae9, 0x00092405,
        0x380a0afa, 0xff094005,
        0xd7780006, 0x02010105,
        0x380a0b06,
        0xd7600006, 0x00014105,
        0x380a0a06,
        0xd7600006, 0x00010105,
        0xbefe0404,
    ];

    fn plan_of_wave64(words: &[u32]) -> HashMap<usize, Act> {
        let mut words = words.to_vec();
        words.push(0xbf810000);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).expect("decodes");
        plan(&insts, true)
    }

    #[test]
    fn finds_wave64_masked_dpp8_reductions_read_from_the_high_half_first() {
        for (words, op) in [(&W64_MASKED_MIN, Combine::UMin), (&W64_MASKED_MAX, Combine::UMax)] {
            let acts = plan_of_wave64(words);
            assert_eq!(acts.get(&2), Some(&Act::Capture { slot: 0, reg: 5, op }));
            assert_eq!(acts.get(&8), Some(&Act::Settle { slot: 0, reg: 5, tmp: 6 }));
            assert_eq!(acts.get(&9), Some(&Act::Read { slot: 0, high: true }));
            assert_eq!(acts.get(&10), Some(&Act::Fold { slot: 0, op, high: true }));
            assert_eq!(acts.get(&11), Some(&Act::Read { slot: 0, high: false }));
            assert_eq!(acts.len(), 5);
        }
        let acts = plan_of_wave64(&W64_MASKED_OR);
        assert_eq!(acts.get(&3), Some(&Act::Capture { slot: 0, reg: 5, op: Combine::Or }));
        assert_eq!(acts.get(&9), Some(&Act::Settle { slot: 0, reg: 5, tmp: 6 }));
        assert_eq!(acts.get(&10), Some(&Act::Read { slot: 0, high: true }));
        assert_eq!(acts.get(&11), Some(&Act::Fold { slot: 0, op: Combine::Or, high: true }));
        assert_eq!(acts.get(&12), Some(&Act::Read { slot: 0, high: false }));
        assert_eq!(acts.len(), 5);
    }

    #[test]
    fn leaves_other_wave64_masked_dpp8_forms_alone() {
        let max = |at: usize, words: &[u32]| {
            let mut block = W64_MASKED_MAX[..at].to_vec();
            block.extend_from_slice(words);
            block.extend_from_slice(&W64_MASKED_MAX[at + 1..]);
            plan_of_wave64(&block)
        };
        let cases: [(&str, usize, &[u32], usize); 11] = [
            ("the title's own block", 1, &[0x878c0a40], 5),
            ("the s_and_b64's sources the other way round", 1, &[0x878c400a], 5),
            ("a mask that is not of the saved exec", 1, &[0x878c0e40], 0),
            ("a mask that shares a word with the saved exec", 1, &[0x878b0a40], 0),
            ("a mask in 32 bits", 1, &[0x870c0a40], 0),
            ("the mask's low word written before the v_cndmask", 1, &[0x878c0a40, 0xbe8c033e], 0),
            ("the mask's high word written before the v_cndmask", 1, &[0x878c0a40, 0xbe8d033e], 0),
            ("EXEC written before the v_cndmask", 1, &[0x878c0a40, 0xbefe040a], 0),
            ("a fill that is not the maximum's identity", 3, &[0x003280c1], 0),
            ("another DPP8 select", 9, &[0xe0092405], 0),
            ("a first read of neither lane 0 nor lane 32", 16, &[0x00010305], 0),
        ];
        for (name, at, words, acts) in cases {
            assert_eq!(max(at, words).len(), acts, "{name}");
        }
    }

    #[test]
    fn wave64_masked_dpp8_reductions_lower_to_subgroup_reductions() {
        use crate::spirv::ops::{OP_GROUP_NON_UNIFORM_BITWISE_OR, OP_GROUP_NON_UNIFORM_U_MAX, OP_GROUP_NON_UNIFORM_U_MIN};
        use crate::spirv::{ShaderOptions, ShaderStage, translate_gfx10_to_spirv, whole_wave_reductions};
        let blocks: [(&[u32], usize, [usize; 3]); 3] =
            [(&W64_MASKED_MIN, 0x8, [4, 0, 0]), (&W64_MASKED_MAX, 0x8, [0, 4, 0]), (&W64_MASKED_OR, 0xc, [0, 0, 4])];
        let options = ShaderOptions { stage: ShaderStage::Pixel, wave64: true, ..ShaderOptions::default() };
        for (words, capture, reductions) in blocks {
            let mut words = words.to_vec();
            words.push(0xbf810000);
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            assert_eq!(whole_wave_reductions(&bytes, true).expect("decodes"), [capture]);
            let spirv = translate_gfx10_to_spirv(&bytes, &options).expect("translates").words;
            let mut found = [0usize; 3];
            let mut at = 5;
            while at < spirv.len() {
                let op = spirv[at] & 0xffff;
                for (n, kind) in
                    found.iter_mut().zip([OP_GROUP_NON_UNIFORM_U_MIN, OP_GROUP_NON_UNIFORM_U_MAX, OP_GROUP_NON_UNIFORM_BITWISE_OR])
                {
                    *n += usize::from(op == kind);
                }
                at += ((spirv[at] >> 16) as usize).max(1);
            }
            assert_eq!(found, reductions, "the block with v_cndmask at {capture:#x}");
        }
    }

    #[test]
    fn leaves_quad_perm_butterfly_whose_fill_is_not_neutral_alone() {
        let min = |fill: u32| {
            plan_of(&[
                0xbe963dc1,
                0xd501008e, fill,
                0x271d1cfa, 0xff04b18e,
                0x271d1cfa, 0xff044e8e,
                0x271d1cfa, 0xff05418e,
                0x271d1cfa, 0xff05408e,
                0xd778008f, 0x0201018e,
                0x271d1d8f,
                0xbefe0316,
                0xd7600015, 0x00013f8e,
                0xbf810000,
            ])
        };
        assert_eq!(min(0x005a06c1).len(), 3);
        assert!(min(0x005a0680).is_empty());
    }

    #[test]
    fn float_combine_mapping_identity_and_gate() {
        assert_eq!(Combine::of_gated("v_min_f32", true), Some(Combine::FMin));
        assert_eq!(Combine::of_gated("v_max_f32", true), Some(Combine::FMax));
        assert_eq!(Combine::of_gated("v_min_f32", false), None);
        assert_eq!(Combine::of_gated("v_max_f32", false), None);
        assert_eq!(Combine::FMin.identity(), 0x7f80_0000);
        assert_eq!(Combine::FMax.identity(), 0xff80_0000);
        assert!(Combine::FMin.is_float() && Combine::FMax.is_float());
        assert!(!Combine::UMin.is_float());
        // The integer mappings are untouched by the gate.
        for enabled in [false, true] {
            assert_eq!(Combine::of_gated("v_min_u32", enabled), Some(Combine::UMin));
            assert_eq!(Combine::of_gated("v_max_u32", enabled), Some(Combine::UMax));
            assert_eq!(Combine::of_gated("v_min_i32", enabled), Some(Combine::SMin));
            assert_eq!(Combine::of_gated("v_max_i32", enabled), Some(Combine::SMax));
        }
        assert_eq!(OP_GROUP_NON_UNIFORM_F_MIN, 355);
        assert_eq!(OP_GROUP_NON_UNIFORM_F_MAX, 358);
    }

    /// The integer blocks above with their `v_min_u32`/`v_max_u32` steps rewritten to
    /// `v_min_f32`/`v_max_f32` (opcode field: VOP2 bits 30:25, VOP3 bits 25:16 over the
    /// 0x100-based numbering) and each butterfly `v_cndmask_b32` fill (the integer identity
    /// inline constant) replaced by the float identity as a literal operand, in the same
    /// VOP3 form the fixtures encode the fill in: source 0 = 255 in word 1, literal dword
    /// last (the decoder's VOP3 literal slot). Other `v_cndmask_b32`s in the captured
    /// blocks are left untouched (see the cndmask arm below).
    fn float_version(words: &[u32]) -> Vec<u32> {
        use crate::gfx10::Encoding;
        // `decode` walks reachable instructions and stops at `s_endpgm`; the bare
        // W64 fixtures end at an `s_mov_b64`, so without a terminator the walk falls
        // off the end ("instruction runs past the end of the code" at the fixture
        // length). Decode a copy with a synthetic `s_endpgm` appended (as
        // `plan_of_wave64` already does) and strip it back out of the result.
        let mut decode_words = words.to_vec();
        let appended_endpgm = decode_words.last() != Some(&0xbf810000);
        if appended_endpgm {
            decode_words.push(0xbf810000);
        }
        let bytes: Vec<u8> = decode_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let insts = crate::gfx10::decode(&bytes).expect("decodes");
        let mut out = Vec::new();
        for (i, inst) in insts.iter().enumerate() {
            let mut ws = inst.words.clone();
            match inst.name() {
                Some("v_min_u32") | Some("v_max_u32") => {
                    let fop: u32 = if inst.name() == Some("v_min_u32") { 0x0f } else { 0x10 };
                    ws[0] = match inst.encoding {
                        Encoding::Vop2 => (ws[0] & !(0x3f << 25)) | (fop << 25),
                        Encoding::Vop3 => (ws[0] & !(0x3ff << 16)) | ((0x100 + fop) << 16),
                        e => panic!("unexpected encoding {e:?} for a min/max step"),
                    };
                }
                Some("v_cndmask_b32") => {
                    // Only the butterfly's own fill is rewritten: the `v_cndmask_b32`
                    // immediately before the first min/max step, in the VOP3 form every
                    // fixture encodes it in. The captured blocks also contain unrelated
                    // `v_cndmask_b32`s (e.g. the VOP2/SDWA one between the WAVE32
                    // reductions): rewriting those as a literal src0 would collide with
                    // their SDWA extension word -- the decoder lengths a VOP2 literal
                    // at 2 words, so an appended fill dword is then decoded as an
                    // instruction of its own ("unknown encoding" at the fill bits).
                    let next = insts.get(i + 1).and_then(|n| n.name());
                    let fill = match next {
                        Some("v_min_u32") => Some(0x7f80_0000),
                        Some("v_max_u32") => Some(0xff80_0000),
                        _ => None,
                    };
                    if let Some(fill) = fill {
                        // TRUE VOP3, non-SDWA: word0 >> 26 == 0x35 (the SDWA marker
                        // is a VOP2 src0 field; VOP3 word0 carries dst/abs/clamp and
                        // has no SDWA form), opcode bits 25:16 == 0x101.
                        assert_eq!(inst.encoding, Encoding::Vop3);
                        assert_eq!(ws[0] >> 26, 0x35);
                        assert_eq!(ws[0] >> 16 & 0x3ff, 0x101);
                        assert_eq!(ws.len(), 2);
                        // The slot being rewritten is the integer identity inline
                        // constant (193 = -1 for min, 128 = 0 for max).
                        let inline_fill = if next == Some("v_min_u32") { 193 } else { 128 };
                        assert_eq!(ws[1] & 0x1ff, inline_fill);
                        ws[1] = (ws[1] & !0x1ff) | 255;
                        ws.push(fill);
                    }
                }
                _ => {}
            }
            out.extend(ws);
        }
        if appended_endpgm {
            out.pop();
        }
        out
    }

    #[test]
    fn float_wave32_min_max_reductions_recognised_like_integer_ones() {
        let int_acts = plan_of(WAVE32_MIN_MAX);
        let acts = plan_of(&float_version(WAVE32_MIN_MAX));
        let mut int_keys: Vec<usize> = int_acts.keys().copied().collect();
        let mut float_keys: Vec<usize> = acts.keys().copied().collect();
        int_keys.sort_unstable();
        float_keys.sort_unstable();
        assert_eq!(float_keys, int_keys);
        assert_eq!(
            acts.get(&1),
            Some(&Act::Capture {
                slot: 0,
                reg: 142,
                op: Combine::FMin
            })
        );
        assert_eq!(
            acts.get(&7),
            Some(&Act::Settle {
                slot: 0,
                reg: 142,
                tmp: 143
            })
        );
        assert_eq!(
            acts.get(&12),
            Some(&Act::Capture {
                slot: 1,
                reg: 142,
                op: Combine::FMax
            })
        );
        assert_eq!(
            acts.get(&18),
            Some(&Act::Settle {
                slot: 1,
                reg: 142,
                tmp: 143
            })
        );
        assert_eq!(acts.len(), 6);
    }

    #[test]
    fn float_wave64_masked_min_max_reductions_fold_halves() {
        for (words, op) in [(&W64_MASKED_MIN, Combine::FMin), (&W64_MASKED_MAX, Combine::FMax)] {
            let acts = plan_of_wave64(&float_version(words));
            assert_eq!(acts.get(&2), Some(&Act::Capture { slot: 0, reg: 5, op }));
            assert_eq!(acts.get(&8), Some(&Act::Settle { slot: 0, reg: 5, tmp: 6 }));
            assert_eq!(acts.get(&9), Some(&Act::Read { slot: 0, high: true }));
            assert_eq!(acts.get(&10), Some(&Act::Fold { slot: 0, op, high: true }));
            assert_eq!(acts.get(&11), Some(&Act::Read { slot: 0, high: false }));
            assert_eq!(acts.len(), 5);
        }
    }

    #[test]
    fn float_wave_reductions_lower_to_group_non_uniform_f_min_max() {
        use crate::spirv::{ShaderOptions, ShaderStage, translate_gfx10_to_spirv};
        let count = |spirv: &[u32], kind: u32| {
            let mut n = 0usize;
            let mut at = 5;
            while at < spirv.len() {
                let op = spirv[at] & 0xffff;
                n += usize::from(op == kind);
                at += ((spirv[at] >> 16) as usize).max(1);
            }
            n
        };
        let options32 = ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: false,
            ..ShaderOptions::default()
        };
        let floats32 = float_version(WAVE32_MIN_MAX);
        let bytes: Vec<u8> = floats32.iter().flat_map(|w| w.to_le_bytes()).collect();
        let spirv = translate_gfx10_to_spirv(&bytes, &options32)
            .expect("translates")
            .words;
        assert_eq!(count(&spirv, OP_GROUP_NON_UNIFORM_F_MIN), 2);
        assert_eq!(count(&spirv, OP_GROUP_NON_UNIFORM_F_MAX), 2);
        let options64 = ShaderOptions {
            stage: ShaderStage::Pixel,
            wave64: true,
            ..ShaderOptions::default()
        };
        let mut words64 = float_version(&W64_MASKED_MIN);
        words64.push(0xbf810000);
        let bytes64: Vec<u8> = words64.iter().flat_map(|w| w.to_le_bytes()).collect();
        let spirv64 = translate_gfx10_to_spirv(&bytes64, &options64)
            .expect("translates")
            .words;
        assert_eq!(count(&spirv64, OP_GROUP_NON_UNIFORM_F_MIN), 4);
        assert_eq!(count(&spirv64, OP_GROUP_NON_UNIFORM_F_MAX), 0);
    }
}
