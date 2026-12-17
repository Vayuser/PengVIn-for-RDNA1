use crate::gfx10::{Dpp, Encoding, Instruction, NULL, Operand, Sdwa, Valu};

use super::SpirvError;
use super::lower::{LoweringCtx, inline_const};
use super::ops::*;

const LOG2_SERIES: [u64; 12] = [
    0xbeae_8857_2555_5555,
    0x3ec8_e0bc_30aa_aaab,
    0xbedd_66a9_d880_0001,
    0x3ef8_8508_684a_aaaa,
    0xbf15_82dc_b040_0000,
    0x3f32_6bbf_42c4_9556,
    0xbf50_12b2_2fd0_9800,
    0x3f6c_e402_5801_2c01,
    0xbf8b_084c_5dc9_0a15,
    0x3faa_f3e2_0401_e779,
    0xbfce_2c63_0aaa_5551,
    0x3ff6_68fb_c4d5_024a,
];
const LOG2_CENTRE: u64 = 0x3faf_0ed9_9bed_9b38;
const LOG2_SCALE: u64 = 0x4006_a09e_667f_3bcc;

fn log2_ds_split(bits: u64) -> (f32, f32) {
    let v = f64::from_bits(bits);
    let hi = v as f32;
    let lo = (v - f64::from(hi)) as f32;
    (hi, lo)
}

#[cfg(test)]
pub(crate) fn log2_in_f64(x: u32) -> u32 {
    let x = if x & 0x7f80_0000 == 0 { x & 0x8000_0000 } else { x };
    if x & 0x7fff_ffff > 0x7f80_0000 || x == 0x7f80_0000 {
        return x;
    }
    if x & 0x7fff_ffff == 0 {
        return 0xff80_0000;
    }
    if x & 0x8000_0000 != 0 {
        return 0xffc0_0000;
    }
    let (m, e) = log2_reduce(x);
    let t = f64::from(f32::from_bits(m)) - 1.0;
    let u = (t - f64::from_bits(LOG2_CENTRE)) * f64::from_bits(LOG2_SCALE);
    let q = LOG2_SERIES[1..].iter().fold(f64::from_bits(LOG2_SERIES[0]), |q, &c| q * u + f64::from_bits(c));
    ((f64::from(e as i32) + t * q) as f32).to_bits()
}

#[cfg(test)]
fn log2_reduce(x: u32) -> (u32, u32) {
    let (m, e) = (x & 0x007f_ffff | 0x3f80_0000, (x >> 23).wrapping_sub(127));
    if m > 0x3fb5_04f3 { (m - 0x0080_0000, e.wrapping_add(1)) } else { (m, e) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wide {
    F32,
    F64,
    Fused { product: u32, addend: u32 },
}

impl<'a> LoweringCtx<'a> {
    /// `OpGroupNonUniformShuffle` on an inactive lane is undefined on hosts whose shuffle returns stale registers in divergent flow or partial pixel quads, or when a workgroup has partial subgroups (`!every_lane_on_host`).
    /// When guarded, inactive lanes shuffle from `SubgroupLocalInvocationId` and the returned `Option<u32>` is `Some(active)` indicating whether `lane` is active in the hardware subgroup.
    pub(crate) fn safe_subgroup_shuffle_status(
        &mut self,
        val: u32,
        lane: u32,
        guard_partial: bool,
    ) -> (u32, Option<u32>) {
        let u32_ty = self.b.ty_u32();
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_SHUFFLE);
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let guard = self.opts.target.guarded_lane_shuffle
            || (guard_partial && !super::every_lane_on_host(self.opts));
        if !guard {
            let read = self
                .b
                .emit_res(OP_GROUP_NON_UNIFORM_SHUFFLE, u32_ty, &[scope, val, lane]);
            return (read, None);
        }
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();
        let cur_lbl = self.b.current_label();
        let mask = match self.active_subgroup_mask {
            Some((lbl, m)) if lbl == cur_lbl && self.opts.target.nvidia_shapes => m,
            _ => {
                let yes = self.b.const_bool(true);
                let m = self
                    .b
                    .emit_res(OP_GROUP_NON_UNIFORM_BALLOT, uvec4_ty, &[scope, yes]);
                if self.opts.target.nvidia_shapes {
                    self.active_subgroup_mask = Some((cur_lbl, m));
                }
                m
            }
        };
        let lo = self.b.composite_extract(u32_ty, mask, 0);
        let c0 = self.b.const_u32(0);
        let c1 = self.b.const_u32(1);
        let c31 = self.b.const_u32(31);
        let c32 = self.b.const_u32(32);
        let hw_wave64 = self.wave64 && !self.w64.active();
        let (in_range, word) = if hw_wave64 {
            let hi = self.b.composite_extract(u32_ty, mask, 1);
            let c64 = self.b.const_u32(64);
            let in_64 = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[lane, c64]);
            let is_lo = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[lane, c32]);
            let w = self.b.select(u32_ty, is_lo, lo, hi);
            (in_64, w)
        } else {
            let in_32 = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[lane, c32]);
            (in_32, lo)
        };
        let shift = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c31]);
        let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[word, shift]);
        let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[shifted, c1]);
        let has_bit = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bit, c0]);
        let active = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[in_range, has_bit]);
        let me = self.hw_subgroup_local_id();
        let safe_lane = self.b.select(u32_ty, active, lane, me);
        let read = self
            .b
            .emit_res(OP_GROUP_NON_UNIFORM_SHUFFLE, u32_ty, &[scope, val, safe_lane]);
        (read, Some(active))
    }

    fn safe_subgroup_shuffle(&mut self, val: u32, lane: u32) -> u32 {
        let (read, active) = self.safe_subgroup_shuffle_status(val, lane, false);
        match active {
            Some(active) => {
                let u32_ty = self.b.ty_u32();
                let c0 = self.b.const_u32(0);
                self.b.select(u32_ty, active, read, c0)
            }
            None => read,
        }
    }

    pub(super) fn native_compute_readfirstlane(&self) -> bool {
        self.opts.stage == super::ShaderStage::Compute
            && self.opts.target.gfx == super::HostGfx::Gfx12
            && self.opts.target.native_lanes()
            && self.harness.is_none()
            && self.opts.probe.is_none()
    }

    fn first_exec_lane(&mut self) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let uvec4_ty = self.b.ty_uvec4();
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let zero = self.b.const_u32(0);
        let lo = self.read_sgpr(126);
        let native = self.native_compute_readfirstlane();
        if native && !self.wave64 {
            let mask = if self.exec_nonempty {
                lo
            } else {
                let one = self.b.const_u32(1);
                self.b.glsl(u32_ty, GLSL_U_MAX, &[lo, one])
            };
            return self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[mask]);
        }
        let hi = if self.wave64 { self.read_sgpr(127) } else { zero };
        let mask = self.b.composite_construct(uvec4_ty, &[lo, hi, zero, zero]);
        let first = self.b.emit_res(OP_GROUP_NON_UNIFORM_BALLOT_FIND_LSB, u32_ty, &[scope, mask]);
        if native && self.exec_nonempty {
            return first;
        }
        let any = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[lo, hi]);
        let any = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[any, zero]);
        self.b.select(u32_ty, any, first, zero)
    }

    pub(crate) fn lower_valu(
        &mut self,
        inst: &Instruction,
        name: &str,
        v: &Valu,
    ) -> Result<(), SpirvError> {
        if name.starts_with("v_cmp_") || name.starts_with("v_cmpx_") {
            return self.lower_vcmp(inst, name, v);
        }

        if name.starts_with("v_pk_") {
            return self.lower_vop3p_pk(inst, name, v);
        }
        if name.starts_with("v_fma_mix") {
            return self.lower_fma_mix(inst, name, v);
        }
        if name.starts_with("v_dot") {
            return self.lower_vdot(inst, name, v);
        }

        match name {
            "v_nop" | "v_clrexcp" => return Ok(()),
            "v_readfirstlane_b32" => {
                let src0 = self.read_op_u32(&v.src[0]);
                let res = if self.w64.active() {
                    if let Some(def_val) = self.w64_readfirstlane_deferred(inst.offset, src0) {
                        def_val
                    } else if self.w64_local_half
                        || self.w64.uniform_readfirstlanes.contains(&inst.offset)
                    {
                        self.w64_readfirstlane_uniform(src0)
                    } else if let Some(Operand::Scalar { code, .. }) = v.dst
                        && self.defer_w64_readfirstlane(code, src0)
                    {
                        return Ok(());
                    } else {
                        self.flush_pending_rfl();
                        self.w64_readfirstlane(src0)
                    }
                } else {
                    self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                    self.b.add_capability(CAP_GROUP_NON_UNIFORM_BALLOT);
                    let u32_ty = self.b.ty_u32();
                    let lane = self.first_exec_lane();
                    let scope = self.b.const_u32(SCOPE_SUBGROUP);
                    self.b.emit_res(
                        OP_GROUP_NON_UNIFORM_BROADCAST,
                        u32_ty,
                        &[scope, src0, lane],
                    )
                };
                if let Some(Operand::Scalar { code, .. }) = v.dst {
                    self.write_sgpr(code, res);
                }
                return Ok(());
            }
            "v_readlane_b32" => {
                if let Operand::Vector { reg, .. } = v.src[0]
                    && let Some(lane) = super::execflow::const_lane(&v.src[1], self.wave64)
                    && let Some(lr) = self.lane_regs.get(&reg).copied()
                {
                    let u32_ty = self.b.ty_u32();
                    let slot = self.lane_slot(reg, lane);
                    let res = if self.w64.active() {
                        if lr.pure {
                            self.b.load(u32_ty, slot)
                        } else {
                            let src0 = self.read_op_u32(&v.src[0]);
                            let k = self.b.const_u32(u32::from(lane));
                            let shuffled = self.w64_shuffle(src0, k);
                            let (shuffled, live) = if self.w64_yield_splits_blocks()
                                && self.lane_live.is_none()
                            {
                                let tmp = self.b.temp_var(u32_ty, shuffled);
                                let live = self.lane_live_bit(lane);
                                (self.b.load(u32_ty, tmp), live)
                            } else {
                                (shuffled, self.lane_live_bit(lane))
                            };
                            let saved = self.b.load(u32_ty, slot);
                            self.b.select(u32_ty, live, shuffled, saved)
                        }
                    } else {
                        let saved = self.b.load(u32_ty, slot);
                        if lr.pure {
                            saved
                        } else {
                            let src0 = self.read_op_u32(&v.src[0]);
                            let _ = self.b.const_u32(SCOPE_SUBGROUP);
                            let k = self.b.const_u32(u32::from(lane));
                            let shuffled = self.safe_subgroup_shuffle(src0, k);
                            let live = self.lane_live_bit(lane);
                            self.b.select(u32_ty, live, shuffled, saved)
                        }
                    };
                    if let Some(Operand::Scalar { code, .. }) = v.dst {
                        self.write_sgpr(code, res);
                    }
                    return Ok(());
                }
                let src0 = self.read_op_u32(&v.src[0]);
                let lane_raw = self.read_op_u32(&v.src[1]);
                let u32_ty = self.b.ty_u32();
                let mask = self.b.const_u32(if self.wave64 { 63 } else { 31 });
                let lane = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane_raw, mask]);
                let res = if self.w64.active() {
                    self.w64_shuffle(src0, lane)
                } else {
                    self.safe_subgroup_shuffle(src0, lane)
                };
                if let Some(Operand::Scalar { code, .. }) = v.dst {
                    self.write_sgpr(code, res);
                }
                return Ok(());
            }
            "v_writelane_b32" => {
                let val = self.read_op_u32(&v.src[0]);
                if let Some(Operand::Vector { reg, .. }) = v.dst
                    && let Some(lane) = super::execflow::const_lane(&v.src[1], self.wave64)
                    && let Some(lr) = self.lane_regs.get(&reg).copied()
                {
                    let slot = self.lane_slot(reg, lane);
                    self.b.store(slot, val);
                    if lr.pure {
                        return Ok(());
                    }
                }
                let lane_raw = self.read_op_u32(&v.src[1]);
                let u32_ty = self.b.ty_u32();
                let bool_ty = self.b.ty_bool();
                let mask = self.b.const_u32(if self.wave64 { 63 } else { 31 });
                let target_lane = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane_raw, mask]);
                if let Some(Operand::Vector { reg, .. }) = v.dst
                    && self.is_shared_vgpr(reg)
                {
                    self.write_shared_lane(reg, target_lane, val);
                    return Ok(());
                }
                let my_lane = self.subgroup_local_id();
                let is_target = self
                    .b
                    .emit_res(OP_I_EQUAL, bool_ty, &[my_lane, target_lane]);
                if let Some(Operand::Vector { reg, .. }) = v.dst {
                    let old = self.read_vgpr(reg);
                    let res = self.b.select(u32_ty, is_target, val, old);
                    self.write_vgpr_raw(reg, res);
                }
                return Ok(());
            }
            "v_swap_b32" => {
                if let (Some(Operand::Vector { reg: d, .. }), Some(Operand::Vector { reg: s, .. })) =
                    (v.dst, v.src.first().copied())
                {
                    let a = self.read_vgpr(d);
                    let b = self.read_vgpr(s);
                    self.write_vgpr(d, b);
                    self.write_vgpr(s, a);
                }
                return Ok(());
            }
            "v_movrels_b32" => {
                let m0 = self.read_sgpr(124);
                if let (Some(Operand::Vector { reg: d, .. }), Some(Operand::Vector { reg: s, .. })) =
                    (v.dst, v.src.first().copied())
                {
                    let val = self.read_vgpr_dynamic(s, m0);
                    self.write_vgpr(d, val);
                }
                return Ok(());
            }
            "v_movreld_b32" => {
                let m0 = self.read_sgpr(124);
                let val = self.read_op_u32(&v.src[0]);
                if let Some(Operand::Vector { reg: d, .. }) = v.dst {
                    self.write_vgpr_dynamic(d, m0, val);
                }
                return Ok(());
            }
            "v_movrelsd_b32" | "v_movrelsd_2_b32" | "v_swaprel_b32" => {
                let m0 = self.read_sgpr(124);
                let (src, dst) = if name == "v_movrelsd_b32" {
                    (m0, m0)
                } else {
                    // RDNA 2 ISA §12.8: src uses M0[9:0] and dst uses M0[25:16].
                    let u32_ty = self.b.ty_u32();
                    let mask = self.b.const_u32(0x3ff);
                    let shift = self.b.const_u32(16);
                    let hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[m0, shift]);
                    (
                        self.b.emit_res(OP_BITWISE_AND, u32_ty, &[m0, mask]),
                        self.b.emit_res(OP_BITWISE_AND, u32_ty, &[hi, mask]),
                    )
                };
                if let (Some(Operand::Vector { reg: d, .. }), Some(Operand::Vector { reg: s, .. })) =
                    (v.dst, v.src.first().copied())
                {
                    if name == "v_swaprel_b32" {
                        self.swap_vgprs_dynamic(d, dst, s, src);
                    } else {
                        let val = self.read_vgpr_dynamic(s, src);
                        self.write_vgpr_dynamic(d, dst, val);
                    }
                }
                return Ok(());
            }
            "v_permlane16_b32" | "v_permlanex16_b32" => {
                self.b.add_capability(CAP_GROUP_NON_UNIFORM);
                self.b.add_capability(CAP_GROUP_NON_UNIFORM_SHUFFLE);
                let src0 = self.read_op_u32(&v.src[0]);
                let sel_lo = self.read_op_u32(&v.src[1]);
                let sel_hi = self.read_op_u32(&v.src[2]);
                let u32_ty = self.b.ty_u32();
                let bool_ty = self.b.ty_bool();
                let lane = self.hw_subgroup_local_id();
                let c15 = self.b.const_u32(15);
                let c8 = self.b.const_u32(8);
                let c4 = self.b.const_u32(4);
                let lane_in_row = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c15]);
                let hi_half = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[lane_in_row, c8]);
                let sel = self.b.select(u32_ty, hi_half, sel_hi, sel_lo);
                let c7 = self.b.const_u32(7);
                let idx_in_half = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane_in_row, c7]);
                let shift = self.b.emit_res(OP_I_MUL, u32_ty, &[idx_in_half, c4]);
                let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[sel, shift]);
                let nib = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[shifted, c15]);
                let row_mask = self.b.const_u32(0xFFFF_FFF0);
                let row_base = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, row_mask]);
                let base = if name == "v_permlanex16_b32" {
                    let c16 = self.b.const_u32(16);
                    self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[row_base, c16])
                } else {
                    row_base
                };
                let target_lane = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[base, nib]);
                let (res, hw_on) = self.safe_subgroup_shuffle_status(src0, target_lane, true);
                if let Some(Operand::Vector { reg, .. }) = v.dst {
                    let fi = v.opsel & 1 != 0;
                    let exec_on = (!fi)
                        .then(|| self.exec_bit_of_hw_lane(target_lane))
                        .flatten();
                    let on = match (hw_on, exec_on) {
                        (Some(a), Some(b)) => Some(self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[a, b])),
                        (Some(a), None) | (None, Some(a)) => Some(a),
                        (None, None) => None,
                    };
                    let res = match on {
                        Some(on) => {
                            let off = if v.opsel & 2 != 0 {
                                self.b.const_u32(0)
                            } else {
                                self.read_vgpr(reg)
                            };
                            self.b.select(u32_ty, on, res, off)
                        }
                        None => res,
                    };
                    self.write_vgpr(reg, res);
                }
                return Ok(());
            }
            "v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32" => {
                let s0 = self.read_op_u32(&v.src[0]);
                let s1 = self.read_op_u32(&v.src[1]);
                let lane = self.subgroup_local_id();
                let u32_ty = self.b.ty_u32();
                let bool_ty = self.b.ty_bool();
                let one = self.b.const_u32(1);
                let zero = self.b.const_u32(0);
                let c32 = self.b.const_u32(32);
                if self.opts.target.native_lanes() && self.b.const_u32_val(s0) == Some(u32::MAX) {
                    let mesh = self.opts.target.gfx == super::HostGfx::Gfx12
                        && self.opts.stage == super::ShaderStage::Mesh
                        && !self.w64.active();
                    let result = if name == "v_mbcnt_lo_u32_b32" {
                        let low = self.b.glsl(u32_ty, GLSL_U_MIN, &[lane, c32]);
                        let sum = self.b.emit_res(OP_I_ADD, u32_ty, &[s1, low]);
                        if mesh {
                            self.mbcnt_low = Some((self.b.current_label(), sum, s1));
                        }
                        sum
                    } else if mesh
                        && let Some((label, low, base)) = self.mbcnt_low
                        && label == self.b.current_label()
                        && low == s1
                    {
                        self.b.emit_res(OP_I_ADD, u32_ty, &[base, lane])
                    } else {
                        let low = self.b.glsl(u32_ty, GLSL_U_MIN, &[lane, c32]);
                        let high = self.b.emit_res(OP_I_SUB, u32_ty, &[lane, low]);
                        self.b.emit_res(OP_I_ADD, u32_ty, &[s1, high])
                    };
                    self.write_valu_dst_u32(v, result);
                    return Ok(());
                }
                let c31 = self.b.const_u32(31);
                let masked = if name == "v_mbcnt_lo_u32_b32" {
                    let ge32 = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[lane, c32]);
                    let lo_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c31]);
                    let sh = self
                        .b
                        .emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[one, lo_bit]);
                    let low_mask = self.b.emit_res(OP_I_SUB, u32_ty, &[sh, one]);
                    let all_ones = self.b.const_u32(0xFFFF_FFFF);
                    let mask = self.b.select(u32_ty, ge32, all_ones, low_mask);
                    self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s0, mask])
                } else {
                    let ge32 = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[lane, c32]);
                    let hi_bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c31]);
                    let sh = self
                        .b
                        .emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[one, hi_bit]);
                    let hi_mask = self.b.emit_res(OP_I_SUB, u32_ty, &[sh, one]);
                    let mask = self.b.select(u32_ty, ge32, hi_mask, zero);
                    self.b.emit_res(OP_BITWISE_AND, u32_ty, &[s0, mask])
                };
                let cnt = self.b.emit_res(OP_BIT_COUNT, u32_ty, &[masked]);
                let res = self.b.emit_res(OP_I_ADD, u32_ty, &[cnt, s1]);
                self.write_valu_dst_u32(v, res);
                return Ok(());
            }
            _ => {}
        }

        let u32_ty = self.b.ty_u32();
        let u64_ty = self.b.ty_u64();
        let f32_ty = self.b.ty_f32();
        let f16_ty = self.b.ty_f16();
        let f64_ty = self.b.ty_f64();
        let u16_ty = self.b.ty_u16();
        let bool_ty = self.b.ty_bool();

        match name {
            "v_mov_b32" => {
                let s0 = self.read_valu_u32(v, 0);
                self.write_valu_dst_u32(v, s0);
            }
            "v_cndmask_b32" if self.ps_plan.centroid_selects.contains_key(&inst.offset) => {
                let centroid = self.ps_plan.centroid_selects[&inst.offset];
                let value = self.read_vgpr(centroid);
                self.write_valu_dst_u32(v, value);
            }
            "v_cndmask_b32" => {
                let a = self.read_valu_signed(v, 0);
                let b = self.read_valu_signed(v, 1);
                let cond = self.read_lane_mask_bit(&v.src[2]);
                let res = self.b.select(u32_ty, cond, b, a);
                self.write_valu_dst_u32(v, res);
            }

            "v_add_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let r = self.b.emit_res(OP_F_ADD, f32_ty, &[a, b]);
                self.write_sum_f32(v, [a, b], r);
            }
            "v_sub_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let r = self.b.emit_res(OP_F_SUB, f32_ty, &[a, b]);
                self.write_sum_f32(v, [a, b], r);
            }
            "v_subrev_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let r = self.b.emit_res(OP_F_SUB, f32_ty, &[b, a]);
                self.write_sum_f32(v, [a, b], r);
            }
            "v_mul_f32" | "v_mul_legacy_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let r = self.b.emit_res(OP_F_MUL, f32_ty, &[a, b]);
                if name == "v_mul_f32" && self.flush_f32 {
                    let bits = if self.can_skip_settle(v.omod) {
                        let u = self.b.bitcast(u32_ty, r);
                        self.flush_f32_dst_bits(u)
                    } else {
                        let bits = self.settle_product_bits(a, b, r);
                        self.flush_f32_bits(bits)
                    };
                    self.write_f32_bits(v, r, Some(bits));
                } else {
                    let mut r = if self.flush_f32 && self.can_skip_settle(v.omod) {
                        r
                    } else {
                        self.settle_product(a, b, r)
                    };
                    if name == "v_mul_legacy_f32" {
                        let z = self.b.const_f32(0.0);
                        let aa = self.b.glsl(f32_ty, GLSL_F_ABS, &[a]);
                        let bb = self.b.glsl(f32_ty, GLSL_F_ABS, &[b]);
                        let smaller = self.b.glsl(f32_ty, GLSL_N_MIN, &[aa, bb]);
                        let either = self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[smaller, z]);
                        r = self.b.select(f32_ty, either, z, r);
                    }
                    self.write_valu_dst_f32_flushed(v, r);
                }
            }
            "v_fma_f32" | "v_mad_f32" | "v_mad_legacy_f32" | "v_fma_legacy_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let c = self.read_valu_f32(v, 2);
                if name == "v_mad_f32" {
                    self.write_mad_f32(v, [a, b, c]);
                } else {
                    let r = if name.contains("legacy") { self.legacy_fma_f32(a, b, c) } else { self.b.glsl(f32_ty, GLSL_FMA, &[a, b, c]) };
                    self.write_fused_f32(v, [a, b, c], r);
                }
            }
            "v_fmac_f32" | "v_mac_f32" | "v_mac_legacy_f32" | "v_fmac_legacy_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let acc_u = match v.dst {
                    Some(Operand::Vector { reg, .. }) => self.read_vgpr(reg),
                    _ => self.b.const_u32(0),
                };
                let acc_u = if self.flush_f32 && !self.fp_clean.src_is_clean(self.at as usize, 3) {
                    self.flush_f32_input(acc_u)
                } else {
                    acc_u
                };
                let c = self.b.bitcast(f32_ty, acc_u);
                if name == "v_mac_f32" {
                    self.write_mad_f32(v, [a, b, c]);
                } else {
                    let r = if name.contains("legacy") { self.legacy_fma_f32(a, b, c) } else { self.b.glsl(f32_ty, GLSL_FMA, &[a, b, c]) };
                    self.write_fused_f32(v, [a, b, c], r);
                }
            }
            "v_fmamk_f32" | "v_madmk_f32" | "v_fmaak_f32" | "v_madak_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let c = self.read_valu_f32(v, 2);
                if name.starts_with("v_fma") {
                    let r = self.b.glsl(f32_ty, GLSL_FMA, &[a, b, c]);
                    self.write_fused_f32(v, [a, b, c], r);
                } else {
                    self.write_mad_f32(v, [a, b, c]);
                }
            }
            "v_min_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let r = self.b.glsl(f32_ty, GLSL_N_MIN, &[a, b]);
                self.write_valu_dst_f32(v, r);
            }
            "v_max_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let r = self.b.glsl(f32_ty, GLSL_N_MAX, &[a, b]);
                self.write_valu_dst_f32(v, r);
            }
            "v_min3_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let c = self.read_valu_f32(v, 2);
                let m = self.b.glsl(f32_ty, GLSL_N_MIN, &[a, b]);
                let r = self.b.glsl(f32_ty, GLSL_N_MIN, &[m, c]);
                self.write_valu_dst_f32(v, r);
            }
            "v_max3_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let c = self.read_valu_f32(v, 2);
                let m = self.b.glsl(f32_ty, GLSL_N_MAX, &[a, b]);
                let r = self.b.glsl(f32_ty, GLSL_N_MAX, &[m, c]);
                self.write_valu_dst_f32(v, r);
            }
            "v_med3_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let c = self.read_valu_f32(v, 2);
                let lo = self.b.glsl(f32_ty, GLSL_N_MIN, &[a, b]);
                let hi = self.b.glsl(f32_ty, GLSL_N_MAX, &[a, b]);
                let t = self.b.glsl(f32_ty, GLSL_N_MIN, &[hi, c]);
                let middle = self.b.glsl(f32_ty, GLSL_N_MAX, &[lo, t]);
                let least = self.b.glsl(f32_ty, GLSL_N_MIN, &[lo, c]);
                let nan_a = self.b.emit_res(OP_IS_NAN, bool_ty, &[a]);
                let nan_b = self.b.emit_res(OP_IS_NAN, bool_ty, &[b]);
                let nan_c = self.b.emit_res(OP_IS_NAN, bool_ty, &[c]);
                let nan_ab = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[nan_a, nan_b]);
                let nan = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[nan_ab, nan_c]);
                let r = self.b.select(f32_ty, nan, least, middle);
                self.write_valu_dst_f32(v, r);
            }
            "v_rcp_f32" | "v_rcp_iflag_f32" => {
                let a = self.read_valu_f32(v, 0);
                let one = self.b.const_f32(1.0);
                let mut r = self.b.emit_res(OP_F_DIV, f32_ty, &[one, a]);
                if self.flush_f32 {
                    let ua = self.b.bitcast(u32_ty, a);
                    let magnitude = self.b.const_u32(0x7fff_ffff);
                    let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ua, magnitude]);
                    let low = self.b.const_u32(0x7e80_0000);
                    let inf = self.b.const_u32(0x7f80_0000);
                    let above = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[m, low]);
                    let finite = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[m, inf]);
                    let tiny = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[above, finite]);
                    let sign = self.b.const_u32(0x8000_0000);
                    let zero = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ua, sign]);
                    let zero = self.b.bitcast(f32_ty, zero);
                    r = self.b.select(f32_ty, tiny, zero, r);
                }
                self.write_valu_dst_f32_flushed(v, r);
            }
            "v_rsq_f32" => {
                let mut a = self.read_valu_f32(v, 0);
                if (self.opts.fwd_mask & 4) != 0 {
                    let eps = self.b.const_f32(1e-20);
                    a = self.b.glsl(f32_ty, GLSL_F_MAX, &[a, eps]);
                }
                let r = self.b.glsl(f32_ty, GLSL_INVERSE_SQRT, &[a]);
                self.write_valu_dst_f32(v, r);
            }
            "v_sqrt_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.b.glsl(f32_ty, GLSL_SQRT, &[a]);
                self.write_valu_dst_f32(v, r);
            }
            "v_log_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = if self.opts.target.log2 { self.b.glsl(f32_ty, GLSL_LOG2, &[a]) } else { self.wide_log2(a) };
                self.write_valu_dst_f32(v, r);
            }
            "v_exp_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.b.glsl(f32_ty, GLSL_EXP2, &[a]);
                self.write_valu_dst_f32_flushed(v, r);
            }
            "v_sin_f32" | "v_cos_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = if name == "v_sin_f32" {
                    self.turns(f32_ty, a, RADV_ALU_SIN_TURNS, false)
                } else {
                    self.turns(f32_ty, a, RADV_ALU_COS_TURNS, true)
                };
                self.write_valu_dst_f32(v, r);
            }
            "v_floor_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.b.glsl(f32_ty, GLSL_FLOOR, &[a]);
                self.write_valu_dst_f32(v, r);
            }
            "v_ceil_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.b.glsl(f32_ty, GLSL_CEIL, &[a]);
                self.write_valu_dst_f32(v, r);
            }
            "v_trunc_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.b.glsl(f32_ty, GLSL_TRUNC, &[a]);
                self.write_valu_dst_f32(v, r);
            }
            "v_rndne_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.b.glsl(f32_ty, GLSL_ROUND_EVEN, &[a]);
                self.write_valu_dst_f32(v, r);
            }
            "v_fract_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.b.glsl(f32_ty, GLSL_FRACT, &[a]);
                let max = self.b.const_f32(f32::from_bits(0x3f7f_ffff));
                let above = self.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[r, max]);
                let r = self.b.select(f32_ty, above, max, r);
                self.write_valu_dst_f32(v, r);
            }
            "v_ldexp_f32" => {
                let a = self.read_valu_f32(v, 0);
                let exp_u = self.read_valu_u32(v, 1);
                let i32_ty = self.b.ty_i32();
                let exp_i = self.b.bitcast(i32_ty, exp_u);
                let mut r = self.b.glsl(f32_ty, GLSL_LDEXP, &[a, exp_i]);
                if self.flush_f32 {
                    let ua = self.b.bitcast(u32_ty, a);
                    let c23 = self.b.const_u32(23);
                    let c255 = self.b.const_u32(0xff);
                    let e = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[ua, c23]);
                    let e = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[e, c255]);
                    let one = self.b.const_u32(1);
                    let bound = self.b.emit_res(OP_I_SUB, u32_ty, &[one, e]);
                    let below = self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[exp_u, bound]);
                    let finite = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[e, c255]);
                    let tiny = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[below, finite]);
                    let ur = self.b.bitcast(u32_ty, r);
                    let ur = self.zero_where(tiny, ur);
                    r = self.b.bitcast(f32_ty, ur);
                }
                self.write_valu_dst_f32_flushed(v, r);
            }
            "v_frexp_mant_f32" | "v_frexp_exp_i32_f32" => {
                let a = self.read_valu_f32(v, 0);
                let fr_ty = self.b.ty_frexp_result(f32_ty, 32);
                let pair = self.b.glsl(fr_ty, GLSL_FREXP_STRUCT, &[a]);
                if name == "v_frexp_mant_f32" {
                    let m = self.b.composite_extract(f32_ty, pair, 0);
                    self.write_valu_dst_f32(v, m);
                } else {
                    let i32_ty = self.b.ty_i32();
                    let e = self.b.composite_extract(i32_ty, pair, 1);
                    let eu = self.b.bitcast(u32_ty, e);
                    self.write_valu_dst_u32(v, eu);
                }
            }
            "v_div_scale_f32" => {
                let num = self.read_valu_f32(v, 0);
                let den = self.read_valu_u32(v, 1);
                let _den = self.f32_source(v, 1, den);
                let sel = self.read_valu_u32(v, 2);
                let _sel = self.f32_source(v, 2, sel);
                self.write_valu_dst_f32(v, num);
                if let Some(Operand::Scalar { code, .. }) = v.carry {
                    let cf = self.b.const_bool(false);
                    self.write_lane_mask(code, cf, false);
                }
            }
            "v_div_fmas_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let c = self.read_valu_f32(v, 2);
                let fma = self.b.glsl(f32_ty, GLSL_FMA, &[a, b, c]);
                let vcc = if self.opts.target.nvidia_shapes || self.w64.active() {
                    self.read_lane_mask_bit(&Operand::Scalar {
                        code: 106,
                        dwords: 1 + u8::from(self.wave64),
                    })
                } else {
                    let vcc_lo = self.read_sgpr(106);
                    let vcc_hi = self.read_sgpr(107);
                    self.lane_bit_from_mask(vcc_lo, vcc_hi)
                };
                let scale = self.b.const_f32(2.0_f32.powi(32));
                let scaled = self.b.emit_res(OP_F_MUL, f32_ty, &[fma, scale]);
                let r = self.b.select(f32_ty, vcc, scaled, fma);
                self.write_valu_dst_f32_flushed(v, r);
            }
            "v_div_fixup_f32" => {
                let q = self.read_valu_f32(v, 0);
                let den = self.read_valu_f32(v, 1);
                let num = self.read_valu_f32(v, 2);
                let zero = self.b.const_f32(0.0);
                let den_zero = self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[den, zero]);
                let num_nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[num]);
                let den_nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[den]);
                let special = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[den_zero, num_nan]);
                let special2 = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[special, den_nan]);
                let div = self.b.emit_res(OP_F_DIV, f32_ty, &[num, den]);
                let r = self.b.select(f32_ty, special2, div, q);
                self.write_valu_dst_f32_flushed(v, r);
            }
            "v_cubeid_f32" | "v_cubesc_f32" | "v_cubetc_f32" | "v_cubema_f32" => {
                let sign = self.b.const_u32(0x8000_0000);
                let mut bits = [0u32; 3];
                for (i, slot) in bits.iter_mut().enumerate() {
                    let mut u = self.read_valu_u32(v, i);
                    if (v.abs >> i) & 1 != 0 {
                        let magnitude = self.b.const_u32(0x7fff_ffff);
                        u = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, magnitude]);
                    }
                    if (v.neg >> i) & 1 != 0 {
                        u = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[u, sign]);
                    }
                    *slot = u;
                }
                let [xb, yb, zb] = bits;
                let returned = match name {
                    "v_cubesc_f32" => [true, false, true],
                    "v_cubetc_f32" => [false, false, true],
                    _ => [false; 3],
                };
                let [x, y, z] =
                    [0, 1, 2].map(|i| (!self.flush_f32 || returned[i]).then(|| self.b.bitcast(f32_ty, bits[i])));
                let [fx, fy, fz] = [(0usize, xb, x), (1, yb, y), (2, zb, z)].map(|(idx, u, f)| {
                    let flushed = if self.flush_f32 && !self.fp_clean.src_is_clean(self.at as usize, idx) {
                        self.flush_f32_input(u)
                    } else {
                        u
                    };
                    match f {
                        Some(f) if flushed == u => f,
                        _ => self.b.bitcast(f32_ty, flushed),
                    }
                });
                let source = |f: Option<u32>| f.expect("SC and TC keep the source bits");
                let ax = self.b.glsl(f32_ty, GLSL_F_ABS, &[fx]);
                let ay = self.b.glsl(f32_ty, GLSL_F_ABS, &[fy]);
                let az = self.b.glsl(f32_ty, GLSL_F_ABS, &[fz]);
                let zero = self.b.const_f32(0.0);
                let z_ge_x = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[az, ax]);
                let z_ge_y = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[az, ay]);
                let z_maj = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[z_ge_x, z_ge_y]);
                let y_ge_x = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[ay, ax]);
                let x_neg = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[fx, zero]);
                let y_neg = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[fy, zero]);
                let z_neg = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[fz, zero]);
                let nx = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[xb, sign]);
                let ny = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[yb, sign]);
                let nz = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[zb, sign]);
                let nx = self.b.bitcast(f32_ty, nx);
                let ny = self.b.bitcast(f32_ty, ny);
                let nz = self.b.bitcast(f32_ty, nz);
                let r = match name {
                    "v_cubema_f32" => {
                        let m1 = self.b.select(f32_ty, y_ge_x, fy, fx);
                        let ma = self.b.select(f32_ty, z_maj, fz, m1);
                        let two = self.b.const_f32(2.0);
                        let twice = self.b.emit_res(OP_F_MUL, f32_ty, &[ma, two]);
                        let none = self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[ma, zero]);
                        self.b.select(f32_ty, none, zero, twice)
                    }
                    "v_cubeid_f32" => {
                        let f0 = self.b.const_f32(0.0);
                        let f1 = self.b.const_f32(1.0);
                        let f2 = self.b.const_f32(2.0);
                        let f3 = self.b.const_f32(3.0);
                        let f4 = self.b.const_f32(4.0);
                        let f5 = self.b.const_f32(5.0);
                        let x_id = self.b.select(f32_ty, x_neg, f1, f0);
                        let y_id = self.b.select(f32_ty, y_neg, f3, f2);
                        let z_id = self.b.select(f32_ty, z_neg, f5, f4);
                        let xy = self.b.select(f32_ty, y_ge_x, y_id, x_id);
                        self.b.select(f32_ty, z_maj, z_id, xy)
                    }
                    "v_cubesc_f32" => {
                        let (x, z) = (source(x), source(z));
                        let x_sc = self.b.select(f32_ty, x_neg, z, nz);
                        let z_sc = self.b.select(f32_ty, z_neg, nx, x);
                        let xy = self.b.select(f32_ty, y_ge_x, x, x_sc);
                        self.b.select(f32_ty, z_maj, z_sc, xy)
                    }
                    _ => {
                        let y_tc = self.b.select(f32_ty, y_neg, nz, source(z));
                        let xy = self.b.select(f32_ty, y_ge_x, y_tc, ny);
                        self.b.select(f32_ty, z_maj, ny, xy)
                    }
                };
                self.write_valu_dst_f32(v, r);
            }

            "v_add_f16" | "v_sub_f16" | "v_subrev_f16" | "v_mul_f16" | "v_min_f16"
            | "v_max_f16" => {
                let a = self.read_valu_f16(v, 0);
                let b = self.read_valu_f16(v, 1);
                let r = match name {
                    "v_add_f16" => self.half_of_two(OP_F_ADD, a, b),
                    "v_sub_f16" => self.half_of_two(OP_F_SUB, a, b),
                    "v_subrev_f16" => self.half_of_two(OP_F_SUB, b, a),
                    "v_mul_f16" => self.half_of_two(OP_F_MUL, a, b),
                    "v_min_f16" => self.b.glsl(f16_ty, GLSL_N_MIN, &[a, b]),
                    _ => self.b.glsl(f16_ty, GLSL_N_MAX, &[a, b]),
                };
                self.write_valu_dst_f16(v, r);
            }
            "v_fma_f16" | "v_mad_f16" | "v_fmaak_f16" | "v_madak_f16" => {
                let a = self.read_valu_f16(v, 0);
                let b = self.read_valu_f16(v, 1);
                let c = self.read_valu_f16(v, 2);
                let r = self.half_fma(a, b, c);
                self.write_valu_dst_f16(v, r);
            }
            "v_fmamk_f16" | "v_madmk_f16" => {
                let a = self.read_valu_f16(v, 0);
                let k = self.read_valu_f16(v, 1);
                let b = self.read_valu_f16(v, 2);
                let r = self.half_fma(a, k, b);
                self.write_valu_dst_f16(v, r);
            }
            "v_fmac_f16" | "v_mac_f16" => {
                let a = self.read_valu_f16(v, 0);
                let b = self.read_valu_f16(v, 1);
                let dst_hi = (v.opsel >> 3) & 1 != 0;
                let acc_u16 = match v.dst {
                    Some(op) => self.read_op_u16(&op, dst_hi),
                    None => self.b.const_u16(0),
                };
                let c = self.b.bitcast(f16_ty, acc_u16);
                let r = self.half_fma(a, b, c);
                self.write_valu_dst_f16(v, r);
            }
            "v_min3_f16" | "v_max3_f16" | "v_med3_f16" => {
                let a = self.read_valu_f16(v, 0);
                let b = self.read_valu_f16(v, 1);
                let c = self.read_valu_f16(v, 2);
                let r = match name {
                    "v_min3_f16" => {
                        let m = self.b.glsl(f16_ty, GLSL_N_MIN, &[a, b]);
                        self.b.glsl(f16_ty, GLSL_N_MIN, &[m, c])
                    }
                    "v_max3_f16" => {
                        let m = self.b.glsl(f16_ty, GLSL_N_MAX, &[a, b]);
                        self.b.glsl(f16_ty, GLSL_N_MAX, &[m, c])
                    }
                    _ => {
                        let lo = self.b.glsl(f16_ty, GLSL_N_MIN, &[a, b]);
                        let hi = self.b.glsl(f16_ty, GLSL_N_MAX, &[a, b]);
                        let t = self.b.glsl(f16_ty, GLSL_N_MIN, &[hi, c]);
                        let middle = self.b.glsl(f16_ty, GLSL_N_MAX, &[lo, t]);
                        let least = self.b.glsl(f16_ty, GLSL_N_MIN, &[lo, c]);
                        let bool_ty = self.b.ty_bool();
                        let nan_a = self.b.emit_res(OP_IS_NAN, bool_ty, &[a]);
                        let nan_b = self.b.emit_res(OP_IS_NAN, bool_ty, &[b]);
                        let nan_c = self.b.emit_res(OP_IS_NAN, bool_ty, &[c]);
                        let nan_ab = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[nan_a, nan_b]);
                        let nan = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[nan_ab, nan_c]);
                        self.b.select(f16_ty, nan, least, middle)
                    }
                };
                self.write_valu_dst_f16(v, r);
            }
            "v_rcp_f16" | "v_rsq_f16" | "v_sqrt_f16" | "v_log_f16" | "v_exp_f16" | "v_sin_f16"
            | "v_cos_f16" | "v_floor_f16" | "v_ceil_f16" | "v_trunc_f16" | "v_rndne_f16"
            | "v_fract_f16" => {
                let a = self.read_valu_f16(v, 0);
                let r = match name {
                    "v_rcp_f16" if self.opts.target.widen_rcp_f16 => {
                        let wide = self.b.emit_res(OP_F_CONVERT, f32_ty, &[a]);
                        let one = self.b.const_f32(1.0);
                        let q = self.b.emit_res(OP_F_DIV, f32_ty, &[one, wide]);
                        self.b.emit_res(OP_F_CONVERT, f16_ty, &[q])
                    }
                    "v_rcp_f16" => {
                        let one = self.b.const_f16_bits(0x3C00);
                        self.b.emit_res(OP_F_DIV, f16_ty, &[one, a])
                    }
                    "v_rsq_f16" => self.b.glsl(f16_ty, GLSL_INVERSE_SQRT, &[a]),
                    "v_sqrt_f16" => self.b.glsl(f16_ty, GLSL_SQRT, &[a]),
                    "v_log_f16" => self.b.glsl(f16_ty, GLSL_LOG2, &[a]),
                    "v_exp_f16" => self.b.glsl(f16_ty, GLSL_EXP2, &[a]),
                    "v_sin_f16" => self.turns(f16_ty, a, RADV_ALU_SIN_TURNS, false),
                    "v_cos_f16" => self.turns(f16_ty, a, RADV_ALU_COS_TURNS, true),
                    "v_floor_f16" => self.b.glsl(f16_ty, GLSL_FLOOR, &[a]),
                    "v_ceil_f16" => self.b.glsl(f16_ty, GLSL_CEIL, &[a]),
                    "v_trunc_f16" => self.b.glsl(f16_ty, GLSL_TRUNC, &[a]),
                    "v_rndne_f16" => self.b.glsl(f16_ty, GLSL_ROUND_EVEN, &[a]),
                    _ => self.b.glsl(f16_ty, GLSL_FRACT, &[a]),
                };
                self.write_valu_dst_f16(v, r);
            }
            "v_ldexp_f16" => {
                let a = self.read_valu_f16(v, 0);
                let b16 = self.read_valu_u16(v, 1);
                let i32_ty = self.b.ty_i32();
                let exp_i = self.b.emit_res(OP_S_CONVERT, i32_ty, &[b16]);
                let r = self.b.glsl(f16_ty, GLSL_LDEXP, &[a, exp_i]);
                self.write_valu_dst_f16(v, r);
            }
            "v_frexp_mant_f16" | "v_frexp_exp_i16_f16" => {
                let a = self.read_valu_f16(v, 0);
                let fr_ty = self.b.ty_frexp_result(f16_ty, 16);
                let pair = self.b.glsl(fr_ty, GLSL_FREXP_STRUCT, &[a]);
                if name == "v_frexp_mant_f16" {
                    let m = self.b.composite_extract(f16_ty, pair, 0);
                    self.write_valu_dst_f16(v, m);
                } else {
                    let i32_ty = self.b.ty_i32();
                    let e = self.b.composite_extract(i32_ty, pair, 1);
                    let e16 = self.b.emit_res(OP_U_CONVERT, u16_ty, &[e]);
                    self.write_valu_dst_u16(v, e16);
                }
            }
            "v_pack_b32_f16" => {
                let mut halves = [0; 2];
                for (i, half) in halves.iter_mut().enumerate() {
                    let u = self.read_valu_u16(v, i);
                    let mut w = self.b.emit_res(OP_U_CONVERT, u32_ty, &[u]);
                    if (v.abs >> i) & 1 != 0 {
                        let rest = self.b.const_u32(0x7fff);
                        w = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w, rest]);
                    }
                    if (v.neg >> i) & 1 != 0 {
                        let sign = self.b.const_u32(0x8000);
                        w = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[w, sign]);
                    }
                    *half = w;
                }
                let c16 = self.b.const_u32(16);
                let hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[halves[1], c16]);
                let res = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[halves[0], hi]);
                self.write_valu_dst_u32(v, res);
            }

            "v_add_f64" | "v_mul_f64" | "v_min_f64" | "v_max_f64" => {
                let a = self.read_valu_f64(v, 0);
                let b = self.read_valu_f64(v, 1);
                let r = match name {
                    "v_add_f64" => self.b.emit_res(OP_F_ADD, f64_ty, &[a, b]),
                    "v_mul_f64" => self.b.emit_res(OP_F_MUL, f64_ty, &[a, b]),
                    "v_min_f64" => self.b.glsl(f64_ty, GLSL_N_MIN, &[a, b]),
                    _ => self.b.glsl(f64_ty, GLSL_N_MAX, &[a, b]),
                };
                self.write_valu_dst_f64(v, r);
            }
            "v_fma_f64" | "v_div_fmas_f64" => {
                let a = self.read_valu_f64(v, 0);
                let b = self.read_valu_f64(v, 1);
                let c = self.read_valu_f64(v, 2);
                let r = self.b.glsl(f64_ty, GLSL_FMA, &[a, b, c]);
                self.write_valu_dst_f64(v, r);
            }
            "v_rcp_f64" | "v_rsq_f64" | "v_sqrt_f64" | "v_floor_f64" | "v_ceil_f64"
            | "v_trunc_f64" | "v_rndne_f64" | "v_fract_f64" => {
                let a = self.read_valu_f64(v, 0);
                let r = match name {
                    "v_rcp_f64" => {
                        let one = self.b.const_f64_bits(1.0_f64.to_bits());
                        self.b.emit_res(OP_F_DIV, f64_ty, &[one, a])
                    }
                    "v_rsq_f64" => self.b.glsl(f64_ty, GLSL_INVERSE_SQRT, &[a]),
                    "v_sqrt_f64" => self.b.glsl(f64_ty, GLSL_SQRT, &[a]),
                    "v_floor_f64" => self.b.glsl(f64_ty, GLSL_FLOOR, &[a]),
                    "v_ceil_f64" => self.b.glsl(f64_ty, GLSL_CEIL, &[a]),
                    "v_trunc_f64" => self.b.glsl(f64_ty, GLSL_TRUNC, &[a]),
                    "v_rndne_f64" => self.b.glsl(f64_ty, GLSL_ROUND_EVEN, &[a]),
                    _ => self.b.glsl(f64_ty, GLSL_FRACT, &[a]),
                };
                self.write_valu_dst_f64(v, r);
            }
            "v_ldexp_f64" => {
                let a = self.read_valu_f64(v, 0);
                let exp_u = self.read_valu_u32(v, 1);
                let i32_ty = self.b.ty_i32();
                let exp_i = self.b.bitcast(i32_ty, exp_u);
                let r = self.b.glsl(f64_ty, GLSL_LDEXP, &[a, exp_i]);
                self.write_valu_dst_f64(v, r);
            }
            "v_div_scale_f64" => {
                let num = self.read_valu_f64(v, 0);
                self.write_valu_dst_f64(v, num);
                if let Some(Operand::Scalar { code, .. }) = v.carry {
                    let cf = self.b.const_bool(false);
                    self.write_lane_mask(code, cf, false);
                }
            }
            "v_div_fixup_f64" => {
                let r = self.div_fixup_f64(v);
                self.write_valu_dst_f64(v, r);
            }
            "v_frexp_mant_f64" | "v_frexp_exp_i32_f64" => {
                let a = self.read_valu_f64(v, 0);
                let fr_ty = self.b.ty_frexp_result(f64_ty, 64);
                let pair = self.b.glsl(fr_ty, GLSL_FREXP_STRUCT, &[a]);
                if name == "v_frexp_mant_f64" {
                    let m = self.b.composite_extract(f64_ty, pair, 0);
                    self.write_valu_dst_f64(v, m);
                } else {
                    let i32_ty = self.b.ty_i32();
                    let e = self.b.composite_extract(i32_ty, pair, 1);
                    let eu = self.b.bitcast(u32_ty, e);
                    self.write_valu_dst_u32(v, eu);
                }
            }

            "v_cvt_f32_i32" => {
                let a = self.read_valu_u32(v, 0);
                let r = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[a]);
                self.write_valu_dst_f32(v, r);
            }
            "v_cvt_f32_u32" => {
                let a = self.read_valu_u32(v, 0);
                let r = self.cvt_u32_to_f32(a);
                self.write_valu_dst_f32(v, r);
            }
            "v_cvt_i32_f32" | "v_cvt_u32_f32" => {
                let a = self.read_valu_f32(v, 0);
                let r = self.cvt_f32_i32_sat(a, name == "v_cvt_i32_f32");
                self.write_valu_dst_u32(v, r);
            }
            "v_cvt_flr_i32_f32" | "v_cvt_rpi_i32_f32" => {
                let r = self.cvt_floor_i32_sat(v, name == "v_cvt_rpi_i32_f32");
                self.write_valu_dst_u32(v, r);
            }
            "v_cvt_f16_f32" => {
                let a = self.read_valu_f32(v, 0);
                let mut h = self.half_of_f32(a);
                if !self.opts.target.keeps_nan_payloads {
                    h = self.half_keeping_f32_nan(v, h);
                }
                self.write_valu_dst_f16(v, h);
            }
            "v_cvt_f32_f16" => {
                let a = self.read_valu_f16(v, 0);
                let mut f = self.b.emit_res(OP_F_CONVERT, f32_ty, &[a]);
                if !self.opts.target.keeps_nan_payloads {
                    f = self.f32_keeping_half_nan(v, f);
                }
                self.write_valu_dst_f32(v, f);
            }
            "v_cvt_f32_f64" => {
                let a = self.read_valu_f64(v, 0);
                let f = self.b.emit_res(OP_F_CONVERT, f32_ty, &[a]);
                self.write_valu_dst_f32_flushed(v, f);
            }
            "v_cvt_f64_f32" => {
                let a = self.read_valu_f32(v, 0);
                let d = self.b.emit_res(OP_F_CONVERT, f64_ty, &[a]);
                self.write_valu_dst_f64(v, d);
            }
            "v_cvt_f64_i32" => {
                let a = self.read_valu_u32(v, 0);
                let d = self.b.emit_res(OP_CONVERT_S_TO_F, f64_ty, &[a]);
                self.write_valu_dst_f64(v, d);
            }
            "v_cvt_f64_u32" => {
                let a = self.read_valu_u32(v, 0);
                let d = self.cvt_u32_to_f64(a);
                self.write_valu_dst_f64(v, d);
            }
            "v_cvt_i32_f64" | "v_cvt_u32_f64" => {
                let a = self.read_valu_f64(v, 0);
                let signed = name == "v_cvt_i32_f64";
                let (lo, hi, op) = if signed {
                    (f64::from(i32::MIN), f64::from(i32::MAX), OP_CONVERT_F_TO_S)
                } else {
                    (0.0, f64::from(u32::MAX), OP_CONVERT_F_TO_U)
                };
                // Classify from the raw bits: the driver may fold a signaling NaN differently from a quiet NaN in a float clamp.
                let u64_ty = self.b.ty_u64();
                let bits = self.b.bitcast(u64_ty, a);
                let signless = self.b.const_u64(0x7fff_ffff_ffff_ffff);
                let infinity = self.b.const_u64(f64::INFINITY.to_bits());
                let abs_bits = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[bits, signless]);
                let nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[abs_bits, infinity]);
                let zero = self.b.const_f64_bits(0);
                let a = self.b.select(f64_ty, nan, zero, a);
                let lo = self.b.const_f64_bits(lo.to_bits());
                let hi = self.b.const_f64_bits(hi.to_bits());
                let safe = self.b.glsl(f64_ty, GLSL_N_CLAMP, &[a, lo, hi]);
                let value = self.b.emit_res(op, u32_ty, &[safe]);
                self.write_valu_dst_u32(v, value);
            }
            "v_cvt_f16_i16" => {
                let a = self.read_valu_u16(v, 0);
                let h = self.half_result(|l| l.b.emit_res(OP_CONVERT_S_TO_F, f16_ty, &[a]), |l| (l.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[a]), Wide::F32));
                self.write_valu_dst_f16(v, h);
            }
            "v_cvt_f16_u16" => {
                let a = self.read_valu_u16(v, 0);
                let h = self.half_result(|l| l.b.emit_res(OP_CONVERT_U_TO_F, f16_ty, &[a]), |l| (l.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[a]), Wide::F32));
                self.write_valu_dst_f16(v, h);
            }
            "v_cvt_i16_f16" | "v_cvt_u16_f16" => {
                let a = self.read_valu_f16(v, 0);
                let a = self.half_to_f32_nan_as_zero(a);
                let (lo, hi, op) = if name == "v_cvt_i16_f16" {
                    (-32768.0, 32767.0, OP_CONVERT_F_TO_S)
                } else {
                    (0.0, 65535.0, OP_CONVERT_F_TO_U)
                };
                // SPIR-V leaves a conversion out of range undefined; the console saturates.
                let lo = self.b.const_f32(lo);
                let hi = self.b.const_f32(hi);
                let bounded = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[a, lo, hi]);
                let wide = self.b.emit_res(op, u32_ty, &[bounded]);
                let r = self.b.emit_res(OP_U_CONVERT, u16_ty, &[wide]);
                self.write_valu_dst_u16(v, r);
            }
            "v_cvt_norm_i16_f16" | "v_cvt_norm_u16_f16" => {
                let a = self.read_valu_f16(v, 0);
                let a = self.half_to_f32_nan_as_zero(a);
                let (lo, max, op) = if name == "v_cvt_norm_i16_f16" {
                    (-1.0, 32767.0f64, OP_CONVERT_F_TO_S)
                } else {
                    (0.0, 65535.0f64, OP_CONVERT_F_TO_U)
                };
                let lo = self.b.const_f32(lo);
                let one = self.b.const_f32(1.0);
                let bounded = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[a, lo, one]);
                let f64_ty = self.b.ty_f64();
                let bounded = self.b.emit_res(OP_F_CONVERT, f64_ty, &[bounded]);
                let max = self.b.const_f64_bits(max.to_bits());
                let scaled = self.b.emit_res(OP_F_MUL, f64_ty, &[bounded, max]);
                let rounded = self.b.glsl(f64_ty, GLSL_ROUND_EVEN, &[scaled]);
                let rounded = self.b.emit_res(OP_F_CONVERT, f32_ty, &[rounded]);
                let wide = self.b.emit_res(op, u32_ty, &[rounded]);
                let r = self.b.emit_res(OP_U_CONVERT, u16_ty, &[wide]);
                self.write_valu_dst_u16(v, r);
            }
            "v_cvt_f32_ubyte0" | "v_cvt_f32_ubyte1" | "v_cvt_f32_ubyte2" | "v_cvt_f32_ubyte3" => {
                let sh = match name {
                    "v_cvt_f32_ubyte0" => 0,
                    "v_cvt_f32_ubyte1" => 8,
                    "v_cvt_f32_ubyte2" => 16,
                    _ => 24,
                };
                let a = self.read_valu_u32(v, 0);
                let csh = self.b.const_u32(sh);
                let c8 = self.b.const_u32(8);
                let byte = self
                    .b
                    .emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[a, csh, c8]);
                let f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[byte]);
                self.write_valu_dst_f32(v, f);
            }
            "v_cvt_off_f32_i4" => {
                let a = self.read_valu_u32(v, 0);
                let zero = self.b.const_u32(0);
                let c4 = self.b.const_u32(4);
                let s4 = self
                    .b
                    .emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[a, zero, c4]);
                let f = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[s4]);
                let scale = self.b.const_f32(0.0625);
                let r = self.b.emit_res(OP_F_MUL, f32_ty, &[f, scale]);
                self.write_valu_dst_f32(v, r);
            }
            "v_cvt_pkrtz_f16_f32" => {
                let r = if self.opts.target.pack_half_not_rtz {
                    // neg and abs on the bits: a host's FNegate may make a NaN canonical.
                    let (a, b) = (self.read_valu_signed(v, 0), self.read_valu_signed(v, 1));
                    let low = self.bits_toward_zero(a);
                    let high = self.bits_toward_zero(b);
                    let c16 = self.b.const_u32(16);
                    let high = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[high, c16]);
                    self.b.emit_res(OP_BITWISE_OR, u32_ty, &[low, high])
                } else {
                    let (a, b) = (self.read_valu_f32(v, 0), self.read_valu_f32(v, 1));
                    let vec2_ty = self.b.ty_vec2_f32();
                    let ab = self.b.composite_construct(vec2_ty, &[a, b]);
                    self.b.glsl(u32_ty, GLSL_PACK_HALF_2X16, &[ab])
                };
                self.write_valu_dst_u32(v, r);
            }
            "v_cvt_pknorm_i16_f32" => {
                let mut a = self.read_valu_f32(v, 0);
                let mut b = self.read_valu_f32(v, 1);
                if !self.opts.target.keeps_nan_payloads {
                    a = self.zero_for_nan(v, 0, a);
                    b = self.zero_for_nan(v, 1, b);
                }
                let vec2_ty = self.b.ty_vec2_f32();
                let ab = self.b.composite_construct(vec2_ty, &[a, b]);
                let r = self.b.glsl(u32_ty, GLSL_PACK_SNORM_2X16, &[ab]);
                self.write_valu_dst_u32(v, r);
            }
            "v_cvt_pknorm_u16_f32" => {
                let a = self.read_valu_f32(v, 0);
                let b = self.read_valu_f32(v, 1);
                let vec2_ty = self.b.ty_vec2_f32();
                let ab = self.b.composite_construct(vec2_ty, &[a, b]);
                let r = self.b.glsl(u32_ty, GLSL_PACK_UNORM_2X16, &[ab]);
                self.write_valu_dst_u32(v, r);
            }
            "v_cvt_pk_i16_i32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let lo_bound = self.b.const_u32((-32768i32) as u32);
                let hi_bound = self.b.const_u32(32767u32);
                let ac = self.b.glsl(u32_ty, GLSL_S_CLAMP, &[a, lo_bound, hi_bound]);
                let bc = self.b.glsl(u32_ty, GLSL_S_CLAMP, &[b, lo_bound, hi_bound]);
                let m16 = self.b.const_u32(0xFFFF);
                let c16 = self.b.const_u32(16);
                let lo = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ac, m16]);
                let hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[bc, c16]);
                let r = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[lo, hi]);
                self.write_valu_dst_u32(v, r);
            }
            "v_cvt_pk_u16_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let hi_bound = self.b.const_u32(65535);
                let ac = self.b.glsl(u32_ty, GLSL_U_MIN, &[a, hi_bound]);
                let bc = self.b.glsl(u32_ty, GLSL_U_MIN, &[b, hi_bound]);
                let c16 = self.b.const_u32(16);
                let hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[bc, c16]);
                let r = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[ac, hi]);
                self.write_valu_dst_u32(v, r);
            }
            "v_cvt_pk_u8_f32" => {
                let a = self.read_valu_f32(v, 0);
                let idx = self.read_valu_u32(v, 1);
                let old = self.read_valu_u32(v, 2);
                let z = self.b.const_f32(0.0);
                let c255 = self.b.const_f32(255.0);
                let low = self.b.glsl(f32_ty, GLSL_N_MAX, &[a, z]);
                let cl = self.b.glsl(f32_ty, GLSL_N_MIN, &[low, c255]);
                let even = self.b.glsl(f32_ty, GLSL_ROUND_EVEN, &[cl]);
                let u = self.b.emit_res(OP_CONVERT_F_TO_U, u32_ty, &[even]);
                let m3 = self.b.const_u32(3);
                let c8 = self.b.const_u32(8);
                let byte_idx = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[idx, m3]);
                let off = self.b.emit_res(OP_I_MUL, u32_ty, &[byte_idx, c8]);
                let r = self
                    .b
                    .emit_res(OP_BITFIELD_INSERT, u32_ty, &[old, u, off, c8]);
                self.write_valu_dst_u32(v, r);
            }

            "v_add_nc_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let r = if v.clamp {
                    let carry_ty = self.b.ty_carry_result();
                    let p = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[a, b]);
                    let s = self.b.composite_extract(u32_ty, p, 0);
                    let c = self.b.composite_extract(u32_ty, p, 1);
                    let zero = self.b.const_u32(0);
                    let ov = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[c, zero]);
                    let max_u = self.b.const_u32(u32::MAX);
                    self.b.select(u32_ty, ov, max_u, s)
                } else {
                    self.b.emit_res(OP_I_ADD, u32_ty, &[a, b])
                };
                self.write_valu_dst_u32(v, r);
            }
            "v_sub_nc_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let r = if v.clamp {
                    let carry_ty = self.b.ty_carry_result();
                    let p = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[a, b]);
                    let d = self.b.composite_extract(u32_ty, p, 0);
                    let bw = self.b.composite_extract(u32_ty, p, 1);
                    let zero = self.b.const_u32(0);
                    let uf = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bw, zero]);
                    self.b.select(u32_ty, uf, zero, d)
                } else {
                    self.b.emit_res(OP_I_SUB, u32_ty, &[a, b])
                };
                self.write_valu_dst_u32(v, r);
            }
            "v_subrev_nc_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let r = if v.clamp {
                    let carry_ty = self.b.ty_carry_result();
                    let p = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[b, a]);
                    let d = self.b.composite_extract(u32_ty, p, 0);
                    let bw = self.b.composite_extract(u32_ty, p, 1);
                    let zero = self.b.const_u32(0);
                    let uf = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[bw, zero]);
                    self.b.select(u32_ty, uf, zero, d)
                } else {
                    self.b.emit_res(OP_I_SUB, u32_ty, &[b, a])
                };
                self.write_valu_dst_u32(v, r);
            }
            "v_add_co_u32" | "v_sub_co_u32" | "v_subrev_co_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let carry_ty = self.b.ty_carry_result();
                let (pair, is_add) = match name {
                    "v_add_co_u32" => (self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[a, b]), true),
                    "v_sub_co_u32" => (self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[a, b]), false),
                    _ => (self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[b, a]), false),
                };
                let mut res = self.b.composite_extract(u32_ty, pair, 0);
                let c = self.b.composite_extract(u32_ty, pair, 1);
                let zero = self.b.const_u32(0);
                let c_bool = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[c, zero]);
                if v.clamp {
                    let sat = self.b.const_u32(if is_add { u32::MAX } else { 0 });
                    res = self.b.select(u32_ty, c_bool, sat, res);
                }
                self.write_valu_dst_u32(v, res);
                let carry_dst = v.carry.unwrap_or(Operand::Scalar {
                    code: 106,
                    dwords: 1 + u8::from(self.wave64),
                });
                if let Operand::Scalar { code, .. } = carry_dst {
                    self.write_lane_mask(code, c_bool, false);
                }
            }
            "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let cin_bool = self.read_lane_mask_bit(&v.src[2]);
                let one = self.b.const_u32(1);
                let zero = self.b.const_u32(0);
                let cin = self.b.select(u32_ty, cin_bool, one, zero);
                let carry_ty = self.b.ty_carry_result();
                let (mut res, cout_u) = match name {
                    "v_add_co_ci_u32" => {
                        let p1 = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[a, b]);
                        let s1 = self.b.composite_extract(u32_ty, p1, 0);
                        let c1 = self.b.composite_extract(u32_ty, p1, 1);
                        let p2 = self.b.emit_res(OP_I_ADD_CARRY, carry_ty, &[s1, cin]);
                        let s2 = self.b.composite_extract(u32_ty, p2, 0);
                        let c2 = self.b.composite_extract(u32_ty, p2, 1);
                        let c = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[c1, c2]);
                        (s2, c)
                    }
                    "v_sub_co_ci_u32" => {
                        let p1 = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[a, b]);
                        let d1 = self.b.composite_extract(u32_ty, p1, 0);
                        let b1 = self.b.composite_extract(u32_ty, p1, 1);
                        let p2 = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[d1, cin]);
                        let d2 = self.b.composite_extract(u32_ty, p2, 0);
                        let b2 = self.b.composite_extract(u32_ty, p2, 1);
                        let bw = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[b1, b2]);
                        (d2, bw)
                    }
                    _ => {
                        let p1 = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[b, a]);
                        let d1 = self.b.composite_extract(u32_ty, p1, 0);
                        let b1 = self.b.composite_extract(u32_ty, p1, 1);
                        let p2 = self.b.emit_res(OP_I_SUB_BORROW, carry_ty, &[d1, cin]);
                        let d2 = self.b.composite_extract(u32_ty, p2, 0);
                        let b2 = self.b.composite_extract(u32_ty, p2, 1);
                        let bw = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[b1, b2]);
                        (d2, bw)
                    }
                };
                let cout = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[cout_u, zero]);
                if v.clamp {
                    let sat = self.b.const_u32(if name == "v_add_co_ci_u32" {
                        u32::MAX
                    } else {
                        0
                    });
                    res = self.b.select(u32_ty, cout, sat, res);
                }
                self.write_valu_dst_u32(v, res);
                let carry_dst = v.carry.unwrap_or(Operand::Scalar {
                    code: 106,
                    dwords: 1 + u8::from(self.wave64),
                });
                if let Operand::Scalar { code, .. } = carry_dst {
                    self.write_lane_mask(code, cout, false);
                }
            }
            "v_add3_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let ab = self.b.emit_res(OP_I_ADD, u32_ty, &[a, b]);
                let r = self.b.emit_res(OP_I_ADD, u32_ty, &[ab, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_lshl_add_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let m31 = self.b.const_u32(31);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[b, m31]);
                let s = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[a, sh]);
                let r = self.b.emit_res(OP_I_ADD, u32_ty, &[s, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_add_lshl_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let m31 = self.b.const_u32(31);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[c, m31]);
                let s = self.b.emit_res(OP_I_ADD, u32_ty, &[a, b]);
                let r = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[s, sh]);
                self.write_valu_dst_u32(v, r);
            }
            "v_lshl_or_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let m31 = self.b.const_u32(31);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[b, m31]);
                let s = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[a, sh]);
                let r = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[s, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_mul_lo_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let r = self.b.emit_res(OP_I_MUL, u32_ty, &[a, b]);
                self.write_valu_dst_u32(v, r);
            }
            "v_mul_hi_u32" | "v_mul_hi_i32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let carry_ty = self.b.ty_carry_result();
                let op = if name == "v_mul_hi_i32" {
                    OP_S_MUL_EXTENDED
                } else {
                    OP_U_MUL_EXTENDED
                };
                let p = self.b.emit_res(op, carry_ty, &[a, b]);
                let hi = self.b.composite_extract(u32_ty, p, 1);
                self.write_valu_dst_u32(v, hi);
            }
            "v_mul_u32_u24" | "v_mul_hi_u32_u24" | "v_mad_u32_u24" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let m24 = self.b.const_u32(0x00FF_FFFF);
                let a24 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, m24]);
                let b24 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[b, m24]);
                let r = if name == "v_mul_hi_u32_u24" {
                    let carry_ty = self.b.ty_carry_result();
                    let p = self.b.emit_res(OP_U_MUL_EXTENDED, carry_ty, &[a24, b24]);
                    self.b.composite_extract(u32_ty, p, 1)
                } else {
                    let prod = self.b.emit_res(OP_I_MUL, u32_ty, &[a24, b24]);
                    if name == "v_mad_u32_u24" {
                        let c = self.read_valu_u32(v, 2);
                        self.b.emit_res(OP_I_ADD, u32_ty, &[prod, c])
                    } else {
                        prod
                    }
                };
                self.write_valu_dst_u32(v, r);
            }
            "v_mul_i32_i24" | "v_mul_hi_i32_i24" | "v_mad_i32_i24" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let zero = self.b.const_u32(0);
                let c24 = self.b.const_u32(24);
                let a24 = self
                    .b
                    .emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[a, zero, c24]);
                let b24 = self
                    .b
                    .emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[b, zero, c24]);
                let r = if name == "v_mul_hi_i32_i24" {
                    let carry_ty = self.b.ty_carry_result();
                    let p = self.b.emit_res(OP_S_MUL_EXTENDED, carry_ty, &[a24, b24]);
                    self.b.composite_extract(u32_ty, p, 1)
                } else {
                    let prod = self.b.emit_res(OP_I_MUL, u32_ty, &[a24, b24]);
                    if name == "v_mad_i32_i24" {
                        let c = self.read_valu_u32(v, 2);
                        self.b.emit_res(OP_I_ADD, u32_ty, &[prod, c])
                    } else {
                        prod
                    }
                };
                self.write_valu_dst_u32(v, r);
            }
            "v_mad_u32_u16" | "v_mad_i32_i16" => {
                let a = self.read_valu_u16(v, 0);
                let b = self.read_valu_u16(v, 1);
                let c = self.read_valu_u32(v, 2);
                let conv = if name == "v_mad_i32_i16" {
                    OP_S_CONVERT
                } else {
                    OP_U_CONVERT
                };
                let a32 = self.b.emit_res(conv, u32_ty, &[a]);
                let b32 = self.b.emit_res(conv, u32_ty, &[b]);
                let prod = self.b.emit_res(OP_I_MUL, u32_ty, &[a32, b32]);
                let r = self.b.emit_res(OP_I_ADD, u32_ty, &[prod, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_mad_u64_u32" | "v_mad_i64_i32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_op_u64(&v.src[2]);
                let conv = if name == "v_mad_i64_i32" {
                    OP_S_CONVERT
                } else {
                    OP_U_CONVERT
                };
                let a64 = self.b.emit_res(conv, u64_ty, &[a]);
                let b64 = self.b.emit_res(conv, u64_ty, &[b]);
                let prod = self.b.emit_res(OP_I_MUL, u64_ty, &[a64, b64]);
                let sum = self.b.emit_res(OP_I_ADD, u64_ty, &[prod, c]);
                self.write_valu_dst_u64(v, sum);
                if let Some(Operand::Scalar { code, .. }) = v.carry {
                    let overflow = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[sum, c]);
                    self.write_lane_mask(code, overflow, false);
                }
            }
            "v_min_i32" | "v_min_u32" | "v_max_i32" | "v_max_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let op = match name {
                    "v_min_i32" => GLSL_S_MIN,
                    "v_min_u32" => GLSL_U_MIN,
                    "v_max_i32" => GLSL_S_MAX,
                    _ => GLSL_U_MAX,
                };
                let r = self.b.glsl(u32_ty, op, &[a, b]);
                self.write_valu_dst_u32(v, r);
            }
            "v_min3_i32" | "v_min3_u32" | "v_max3_i32" | "v_max3_u32" | "v_med3_i32"
            | "v_med3_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let (min_op, max_op) = if name.ends_with("_i32") {
                    (GLSL_S_MIN, GLSL_S_MAX)
                } else {
                    (GLSL_U_MIN, GLSL_U_MAX)
                };
                let r = if name.starts_with("v_min3_") {
                    let m = self.b.glsl(u32_ty, min_op, &[a, b]);
                    self.b.glsl(u32_ty, min_op, &[m, c])
                } else if name.starts_with("v_max3_") {
                    let m = self.b.glsl(u32_ty, max_op, &[a, b]);
                    self.b.glsl(u32_ty, max_op, &[m, c])
                } else {
                    let lo = self.b.glsl(u32_ty, min_op, &[a, b]);
                    let hi = self.b.glsl(u32_ty, max_op, &[a, b]);
                    let t = self.b.glsl(u32_ty, min_op, &[hi, c]);
                    self.b.glsl(u32_ty, max_op, &[lo, t])
                };
                self.write_valu_dst_u32(v, r);
            }

            "v_add_nc_u16" | "v_sub_nc_u16" | "v_subrev_nc_u16" | "v_mul_lo_u16"
            | "v_min_i16" | "v_min_u16" | "v_max_i16" | "v_max_u16" => {
                let a = self.read_valu_u16(v, 0);
                let b = self.read_valu_u16(v, 1);
                let r = match name {
                    "v_add_nc_u16" => self.b.emit_res(OP_I_ADD, u16_ty, &[a, b]),
                    "v_sub_nc_u16" => self.b.emit_res(OP_I_SUB, u16_ty, &[a, b]),
                    "v_subrev_nc_u16" => self.b.emit_res(OP_I_SUB, u16_ty, &[b, a]),
                    "v_mul_lo_u16" => self.b.emit_res(OP_I_MUL, u16_ty, &[a, b]),
                    "v_min_i16" => self.b.glsl(u16_ty, GLSL_S_MIN, &[a, b]),
                    "v_min_u16" => self.b.glsl(u16_ty, GLSL_U_MIN, &[a, b]),
                    "v_max_i16" => self.b.glsl(u16_ty, GLSL_S_MAX, &[a, b]),
                    _ => self.b.glsl(u16_ty, GLSL_U_MAX, &[a, b]),
                };
                self.write_valu_dst_u16(v, r);
            }
            "v_min3_i16" | "v_min3_u16" | "v_max3_i16" | "v_max3_u16" | "v_med3_i16"
            | "v_med3_u16" => {
                let a = self.read_valu_u16(v, 0);
                let b = self.read_valu_u16(v, 1);
                let c = self.read_valu_u16(v, 2);
                let (min_op, max_op) = if name.ends_with("_i16") {
                    (GLSL_S_MIN, GLSL_S_MAX)
                } else {
                    (GLSL_U_MIN, GLSL_U_MAX)
                };
                let r = if name.starts_with("v_min3_") {
                    let m = self.b.glsl(u16_ty, min_op, &[a, b]);
                    self.b.glsl(u16_ty, min_op, &[m, c])
                } else if name.starts_with("v_max3_") {
                    let m = self.b.glsl(u16_ty, max_op, &[a, b]);
                    self.b.glsl(u16_ty, max_op, &[m, c])
                } else {
                    let lo = self.b.glsl(u16_ty, min_op, &[a, b]);
                    let hi = self.b.glsl(u16_ty, max_op, &[a, b]);
                    let t = self.b.glsl(u16_ty, min_op, &[hi, c]);
                    self.b.glsl(u16_ty, max_op, &[lo, t])
                };
                self.write_valu_dst_u16(v, r);
            }
            "v_lshlrev_b16" | "v_lshrrev_b16" | "v_ashrrev_i16" => {
                let sh_raw = self.read_valu_u16(v, 0);
                let val = self.read_valu_u16(v, 1);
                let m15 = self.b.const_u16(15);
                let sh = self.b.emit_res(OP_BITWISE_AND, u16_ty, &[sh_raw, m15]);
                let op = match name {
                    "v_lshlrev_b16" => OP_SHIFT_LEFT_LOGICAL,
                    "v_lshrrev_b16" => OP_SHIFT_RIGHT_LOGICAL,
                    _ => OP_SHIFT_RIGHT_ARITHMETIC,
                };
                let r = self.b.emit_res(op, u16_ty, &[val, sh]);
                self.write_valu_dst_u16(v, r);
            }
            "v_mad_u16" | "v_mad_i16" => {
                let a = self.read_valu_u16(v, 0);
                let b = self.read_valu_u16(v, 1);
                let c = self.read_valu_u16(v, 2);
                let p = self.b.emit_res(OP_I_MUL, u16_ty, &[a, b]);
                let r = self.b.emit_res(OP_I_ADD, u16_ty, &[p, c]);
                self.write_valu_dst_u16(v, r);
            }

            "v_and_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let r = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, b]);
                self.write_valu_dst_u32(v, r);
            }
            "v_or_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let r = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]);
                self.write_valu_dst_u32(v, r);
            }
            "v_xor_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let r = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
                self.write_valu_dst_u32(v, r);
            }
            "v_xnor_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
                let r = self.b.emit_res(OP_NOT, u32_ty, &[x]);
                self.write_valu_dst_u32(v, r);
            }
            "v_not_b32" => {
                let a = self.read_valu_u32(v, 0);
                let r = self.b.emit_res(OP_NOT, u32_ty, &[a]);
                self.write_valu_dst_u32(v, r);
            }
            "v_and_or_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let ab = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, b]);
                let r = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[ab, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_or3_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let ab = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[a, b]);
                let r = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[ab, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_xor3_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let ab = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
                let r = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[ab, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_xad_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
                let r = self.b.emit_res(OP_I_ADD, u32_ty, &[x, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_lshlrev_b32" | "v_lshrrev_b32" | "v_ashrrev_i32" => {
                let sh_raw = self.read_valu_u32(v, 0);
                let val = self.read_valu_u32(v, 1);
                let m31 = self.b.const_u32(31);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sh_raw, m31]);
                let op = match name {
                    "v_lshlrev_b32" => OP_SHIFT_LEFT_LOGICAL,
                    "v_lshrrev_b32" => OP_SHIFT_RIGHT_LOGICAL,
                    _ => OP_SHIFT_RIGHT_ARITHMETIC,
                };
                let r = self.b.emit_res(op, u32_ty, &[val, sh]);
                self.write_valu_dst_u32(v, r);
            }
            "v_lshlrev_b64" | "v_lshrrev_b64" | "v_ashrrev_i64" => {
                let sh_raw = self.read_valu_u32(v, 0);
                let val = if name == "v_ashrrev_i64" { self.read_op_i64(&v.src[1]) } else { self.read_op_u64(&v.src[1]) };
                let m63 = self.b.const_u32(63);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sh_raw, m63]);
                let op = match name {
                    "v_lshlrev_b64" => OP_SHIFT_LEFT_LOGICAL,
                    "v_lshrrev_b64" => OP_SHIFT_RIGHT_LOGICAL,
                    _ => OP_SHIFT_RIGHT_ARITHMETIC,
                };
                let r = self.b.emit_res(op, u64_ty, &[val, sh]);
                self.write_valu_dst_u64(v, r);
            }
            "v_alignbit_b32" => {
                let hi = self.read_valu_u32(v, 0);
                let lo = self.read_valu_u32(v, 1);
                let sh_raw = self.read_valu_u32(v, 2);
                let m31 = self.b.const_u32(31);
                let sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sh_raw, m31]);
                let v64 = self.pack_u64(lo, hi);
                let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[v64, sh]);
                let r = self.b.emit_res(OP_U_CONVERT, u32_ty, &[shifted]);
                self.write_valu_dst_u32(v, r);
            }
            "v_alignbyte_b32" => {
                let hi = self.read_valu_u32(v, 0);
                let lo = self.read_valu_u32(v, 1);
                let sh_raw = self.read_valu_u32(v, 2);
                let m3 = self.b.const_u32(3);
                let c8 = self.b.const_u32(8);
                let byte_sh = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sh_raw, m3]);
                let bit_sh = self.b.emit_res(OP_I_MUL, u32_ty, &[byte_sh, c8]);
                let v64 = self.pack_u64(lo, hi);
                let shifted = self
                    .b
                    .emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[v64, bit_sh]);
                let r = self.b.emit_res(OP_U_CONVERT, u32_ty, &[shifted]);
                self.write_valu_dst_u32(v, r);
            }
            "v_bfi_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let na = self.b.emit_res(OP_NOT, u32_ty, &[a]);
                let p1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, b]);
                let p2 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[na, c]);
                let r = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[p1, p2]);
                self.write_valu_dst_u32(v, r);
            }
            "v_bfm_b32" => {
                let w_raw = self.read_valu_u32(v, 0);
                let o_raw = self.read_valu_u32(v, 1);
                let m31 = self.b.const_u32(31);
                let w = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w_raw, m31]);
                let o = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[o_raw, m31]);
                let one = self.b.const_u32(1);
                let sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[one, w]);
                let mask = self.b.emit_res(OP_I_SUB, u32_ty, &[sh, one]);
                let r = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[mask, o]);
                self.write_valu_dst_u32(v, r);
            }
            "v_bfe_u32" | "v_bfe_i32" => {
                let a = self.read_valu_u32(v, 0);
                let o_raw = self.read_valu_u32(v, 1);
                let w_raw = self.read_valu_u32(v, 2);
                let m31 = self.b.const_u32(31);
                let o = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[o_raw, m31]);
                let w = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[w_raw, m31]);
                let op = if name == "v_bfe_i32" {
                    OP_BITFIELD_S_EXTRACT
                } else {
                    OP_BITFIELD_U_EXTRACT
                };
                let c32 = self.b.const_u32(32);
                let remaining = self.b.emit_res(OP_I_SUB, u32_ty, &[c32, o]);
                let count = self.b.glsl(u32_ty, GLSL_U_MIN, &[w, remaining]);
                let ext = self.b.emit_res(op, u32_ty, &[a, o, count]);
                let zero = self.b.const_u32(0);
                let is_z = self.b.emit_res(OP_I_EQUAL, bool_ty, &[w, zero]);
                let r = self.b.select(u32_ty, is_z, zero, ext);
                self.write_valu_dst_u32(v, r);
            }
            "v_bcnt_u32_b32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let cnt = self.b.emit_res(OP_BIT_COUNT, u32_ty, &[a]);
                let r = self.b.emit_res(OP_I_ADD, u32_ty, &[cnt, b]);
                self.write_valu_dst_u32(v, r);
            }
            "v_bfrev_b32" => {
                let a = self.read_valu_u32(v, 0);
                let r = self.b.emit_res(OP_BIT_REVERSE, u32_ty, &[a]);
                self.write_valu_dst_u32(v, r);
            }
            "v_ffbl_b32" => {
                let a = self.read_valu_u32(v, 0);
                let r = self.b.glsl(u32_ty, GLSL_FIND_I_LSB, &[a]);
                self.write_valu_dst_u32(v, r);
            }
            "v_ffbh_u32" | "v_ffbh_i32" => {
                let a = self.read_valu_u32(v, 0);
                let op = if name == "v_ffbh_i32" {
                    GLSL_FIND_S_MSB
                } else {
                    GLSL_FIND_U_MSB
                };
                let msb = self.b.glsl(u32_ty, op, &[a]);
                let c31 = self.b.const_u32(31);
                let neg1 = self.b.const_u32(u32::MAX);
                let clz = self.b.emit_res(OP_I_SUB, u32_ty, &[c31, msb]);
                let is_none = self.b.emit_res(OP_I_EQUAL, bool_ty, &[msb, neg1]);
                let r = self.b.select(u32_ty, is_none, neg1, clz);
                self.write_valu_dst_u32(v, r);
            }
            "v_perm_b32" => {
                let hi = self.read_valu_u32(v, 0);
                let lo = self.read_valu_u32(v, 1);
                let sel = self.read_valu_u32(v, 2);
                let src = self.pack_u64(lo, hi);
                let [zero, one, three, seven, eight, twelve, thirteen, fifteen, sixteen, ff] =
                    [0, 1, 3, 7, 8, 12, 13, 15, 16, 0xff].map(|n| self.b.const_u32(n));
                let mut acc = zero;
                for i in 0..4 {
                    let shift = self.b.const_u32(i * 8);
                    let control = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[sel, shift, eight]);
                    let sign = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[control, eight]);
                    let index = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[control, seven]);
                    let byte_shift = self.b.emit_res(OP_I_MUL, u32_ty, &[index, eight]);
                    let half_index = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[control, three]);
                    let half = self.b.emit_res(OP_I_MUL, u32_ty, &[half_index, sixteen]);
                    let sign_shift = self.b.emit_res(OP_I_ADD, u32_ty, &[half, fifteen]);
                    let source_shift = self.b.select(u32_ty, sign, sign_shift, byte_shift);
                    let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[src, source_shift]);
                    let raw = self.b.emit_res(OP_U_CONVERT, u32_ty, &[shifted]);
                    let byte = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[raw, ff]);
                    let bit = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[raw, one]);
                    let extended = self.b.emit_res(OP_I_MUL, u32_ty, &[bit, ff]);
                    let value = self.b.select(u32_ty, sign, extended, byte);
                    let is_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[control, twelve]);
                    let is_ff = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[control, thirteen]);
                    let value = self.b.select(u32_ty, is_zero, zero, value);
                    let value = self.b.select(u32_ty, is_ff, ff, value);
                    let placed = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[value, shift]);
                    acc = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[acc, placed]);
                }
                self.write_valu_dst_u32(v, acc);
            }
            "v_sad_u8" | "v_sad_hi_u8" | "v_msad_u8" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let mut acc = c;
                let c8 = self.b.const_u32(8);
                let zero = self.b.const_u32(0);
                for i in 0..4u32 {
                    let sh = self.b.const_u32(i * 8);
                    let ba = self
                        .b
                        .emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[a, sh, c8]);
                    let bb = self
                        .b
                        .emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[b, sh, c8]);
                    let diff = self.b.emit_res(OP_I_SUB, u32_ty, &[ba, bb]);
                    let mut ad = self.b.glsl(u32_ty, GLSL_S_ABS, &[diff]);
                    if name == "v_msad_u8" {
                        let is_z = self.b.emit_res(OP_I_EQUAL, bool_ty, &[ba, zero]);
                        ad = self.b.select(u32_ty, is_z, zero, ad);
                    }
                    acc = self.b.emit_res(OP_I_ADD, u32_ty, &[acc, ad]);
                }
                if name == "v_sad_hi_u8" {
                    let c16 = self.b.const_u32(16);
                    acc = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[acc, c16]);
                }
                self.write_valu_dst_u32(v, acc);
            }
            "v_sad_u16" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let c0 = self.b.const_u32(0);
                let c16 = self.b.const_u32(16);
                let a0 = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[a, c0, c16]);
                let b0 = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[b, c0, c16]);
                let a1 = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[a, c16, c16]);
                let b1 = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[b, c16, c16]);
                let d0 = self.b.emit_res(OP_I_SUB, u32_ty, &[a0, b0]);
                let ad0 = self.b.glsl(u32_ty, GLSL_S_ABS, &[d0]);
                let d1 = self.b.emit_res(OP_I_SUB, u32_ty, &[a1, b1]);
                let ad1 = self.b.glsl(u32_ty, GLSL_S_ABS, &[d1]);
                let s = self.b.emit_res(OP_I_ADD, u32_ty, &[ad0, ad1]);
                let r = self.b.emit_res(OP_I_ADD, u32_ty, &[s, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_sad_u32" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let mx = self.b.glsl(u32_ty, GLSL_U_MAX, &[a, b]);
                let mn = self.b.glsl(u32_ty, GLSL_U_MIN, &[a, b]);
                let d = self.b.emit_res(OP_I_SUB, u32_ty, &[mx, mn]);
                let r = self.b.emit_res(OP_I_ADD, u32_ty, &[d, c]);
                self.write_valu_dst_u32(v, r);
            }
            "v_lerp_u8" => {
                let a = self.read_valu_u32(v, 0);
                let b = self.read_valu_u32(v, 1);
                let c = self.read_valu_u32(v, 2);
                let mut acc = self.b.const_u32(0);
                let c8 = self.b.const_u32(8);
                let c1 = self.b.const_u32(1);
                for i in 0..4u32 {
                    let sh = self.b.const_u32(i * 8);
                    let ba = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[a, sh, c8]);
                    let bb = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[b, sh, c8]);
                    let bc = self.b.emit_res(OP_BITFIELD_U_EXTRACT, u32_ty, &[c, sh, c8]);
                    let bc1 = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bc, c1]);
                    let s1 = self.b.emit_res(OP_I_ADD, u32_ty, &[ba, bb]);
                    let s2 = self.b.emit_res(OP_I_ADD, u32_ty, &[s1, bc1]);
                    let avg = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[s2, c1]);
                    let placed = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[avg, sh]);
                    acc = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[acc, placed]);
                }
                self.write_valu_dst_u32(v, acc);
            }
            "v_qsad_pk_u16_u8" | "v_mqsad_pk_u16_u8" | "v_mqsad_u32_u8" => {
                let acc = self.read_op_u64(&v.src[2]);
                self.write_valu_dst_u64(v, acc);
            }
            _ => {
                return Err(SpirvError::UnsupportedOpcode {
                    offset: inst.offset,
                    opcode: name.to_string(),
                });
            }
        }
        Ok(())
    }

    /// A half widened to f32, with 0 for a NaN, which is what the console converts to an integer.
    /// The NaN test is on the bits, before any float operation sees it.
    fn half_to_f32_nan_as_zero(&mut self, a: u32) -> u32 {
        let (u16_ty, f16_ty, f32_ty, bool_ty) = (self.b.ty_u16(), self.b.ty_f16(), self.b.ty_f32(), self.b.ty_bool());
        let bits = self.b.bitcast(u16_ty, a);
        let magnitude = self.b.const_u16(0x7fff);
        let infinity = self.b.const_u16(0x7c00);
        let magnitude = self.b.emit_res(OP_BITWISE_AND, u16_ty, &[bits, magnitude]);
        let nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[magnitude, infinity]);
        let zero = self.b.const_f16_bits(0);
        let a = self.b.select(f16_ty, nan, zero, a);
        self.b.emit_res(OP_F_CONVERT, f32_ty, &[a])
    }

    fn cvt_f32_i32_sat(&mut self, a: u32, signed: bool) -> u32 {
        let u32_ty = self.b.ty_u32();
        if self.opts.target.f2i_sat && !self.opts.strip_custom_ext_for_validation {
            let ext = self.b.import_ext(RADV_ALU_EXT_NAME);
            let op = if signed { RADV_ALU_F2I32_SAT } else { RADV_ALU_F2U32_SAT };
            return self.b.ext_inst(u32_ty, ext, op, &[a]);
        }
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let (lo, hi_bits, endpoint, op) = if signed {
            (i32::MIN as f32, 0x4f00_0000, i32::MAX as u32, OP_CONVERT_F_TO_S)
        } else {
            (0.0, 0x4f80_0000, u32::MAX, OP_CONVERT_F_TO_U)
        };
        let lo = self.b.const_f32(lo);
        let hi = self.b.const_f32(f32::from_bits(hi_bits));
        let prev = self.b.const_f32(f32::from_bits(hi_bits - 1));
        let safe = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[a, lo, prev]);
        let converted = self.b.emit_res(op, u32_ty, &[safe]);
        let overflow = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[a, hi]);
        let endpoint = self.b.const_u32(endpoint);
        let value = self.b.emit_res(OP_SELECT, u32_ty, &[overflow, endpoint, converted]);
        if signed {
            // NClamp maps NaN to lo, which is only zero for unsigned.
            let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[a]);
            let zero = self.b.const_u32(0);
            self.b.emit_res(OP_SELECT, u32_ty, &[nan, zero, value])
        } else {
            value
        }
    }

    fn cvt_floor_i32_sat(&mut self, v: &Valu, half: bool) -> u32 {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let bits = self.read_valu_signed(v, 0);
        let bits = {
            let _tally = super::op_tally::helper("source flush");
            self.flush_f32_bits(bits)
        };
        let a = self.b.bitcast(f32_ty, bits);
        let mut whole = self.b.glsl(f32_ty, GLSL_FLOOR, &[a]);
        if half {
            // floor(x + 0.5) is floor(x) + 1 when x - floor(x) >= 0.5, else floor(x), so no single-precision x + 0.5 rounds;
            // the difference is exact for |x| >= 0.5, and for -0.5 < x < 0 a rounded subtraction stays >= 0.5 in any rounding mode.
            let frac = self.b.emit_res(OP_F_SUB, f32_ty, &[a, whole]);
            let half = self.b.const_f32(0.5);
            let up = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[frac, half]);
            let one = self.b.const_f32(1.0);
            let zero = self.b.const_f32(0.0);
            let step = self.b.select(f32_ty, up, one, zero);
            whole = self.b.emit_res(OP_F_ADD, f32_ty, &[whole, step]);
        }
        let value = self.cvt_f32_i32_sat(whole, true);
        // 0x7fffffff for a positive NaN, 0x80000000 for a negative one.
        let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[a]);
        let c31 = self.b.const_u32(31);
        let sign = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, c31]);
        let max = self.b.const_u32(i32::MAX as u32);
        let end = self.b.emit_res(OP_I_ADD, u32_ty, &[max, sign]);
        self.b.select(u32_ty, nan, end, value)
    }

    fn lower_vcmp(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), SpirvError> {
        let is_cmpx = name.starts_with("v_cmpx_");
        let rest = name
            .strip_prefix("v_cmpx_")
            .or_else(|| name.strip_prefix("v_cmp_"))
            .unwrap_or("");
        let bool_ty = self.b.ty_bool();
        let u32_ty = self.b.ty_u32();

        let pred: u32 = if rest.starts_with("class_") {
            let ty_sfx = rest.strip_prefix("class_").unwrap_or("f32");
            let mask = self.read_valu_u32(v, 1);
            let abs = v.abs & 1 != 0;
            let neg = v.neg & 1 != 0;
            match ty_sfx {
                "f16" => {
                    let h = self.read_valu_u16(v, 0);
                    let bits = self.b.emit_res(OP_U_CONVERT, u32_ty, &[h]);
                    self.emit_float_class_test(bits, mask, 16, 5, abs, neg)
                }
                "f64" => {
                    let bits = match v.src[0] {
                        Operand::Literal(x) => self.b.const_u64(u64::from(x) << 32),
                        ref op => self.read_op_u64(op),
                    };
                    self.emit_float_class_test(bits, mask, 64, 11, abs, neg)
                }
                _ => {
                    let bits = self.read_valu_u32(v, 0);
                    self.emit_float_class_test(bits, mask, 32, 8, abs, neg)
                }
            }
        } else {
            let Some((cond_str, ty_str)) = rest.split_once('_') else {
                return Err(SpirvError::UnsupportedOpcode {
                    offset: inst.offset,
                    opcode: name.to_string(),
                });
            };
            match ty_str {
                "f32" => {
                    let a = self.read_valu_f32(v, 0);
                    let b = self.read_valu_f32(v, 1);
                    self.emit_float_cmp(cond_str, a, b)
                }
                "f16" => {
                    let a = self.read_valu_f16(v, 0);
                    let b = self.read_valu_f16(v, 1);
                    self.emit_float_cmp(cond_str, a, b)
                }
                "f64" => {
                    let a = self.read_valu_f64(v, 0);
                    let b = self.read_valu_f64(v, 1);
                    self.emit_float_cmp(cond_str, a, b)
                }
                "i32" | "u32" => {
                    let a = self.read_valu_u32(v, 0);
                    let b = self.read_valu_u32(v, 1);
                    self.emit_int_cmp(cond_str, ty_str == "i32", a, b)
                }
                "i16" | "u16" => {
                    let a = self.read_valu_u16(v, 0);
                    let b = self.read_valu_u16(v, 1);
                    self.emit_int_cmp(cond_str, ty_str == "i16", a, b)
                }
                "i64" | "u64" => {
                    let read = |s: &mut Self, op: &Operand| if ty_str == "i64" { s.read_op_i64(op) } else { s.read_op_u64(op) };
                    let a = read(self, &v.src[0]);
                    let b = read(self, &v.src[1]);
                    self.emit_int_cmp(cond_str, ty_str == "i64", a, b)
                }
                _ => {
                    return Err(SpirvError::UnsupportedOpcode {
                        offset: inst.offset,
                        opcode: name.to_string(),
                    });
                }
            }
        };

        let is_scalar_uniform = self.w64.active()
            && !self.in_region
            && v.dpp.is_none()
            && v.sdwa.is_none()
            && v.src
                .iter()
                .all(|o| !matches!(o, Operand::Vector { .. } | Operand::Attr { .. }));
        if is_cmpx {
            let (lo, hi) = if is_scalar_uniform {
                let zero = self.b.const_u32(0);
                let exec_lo = self.read_sgpr(126);
                let exec_hi = if self.wave64 {
                    self.read_sgpr(127)
                } else {
                    zero
                };
                (
                    self.b.select(u32_ty, pred, exec_lo, zero),
                    self.b.select(u32_ty, pred, exec_hi, zero),
                )
            } else {
                self.ballot_lane_bool(pred, true)
            };
            self.write_sgpr(126, lo);
            if self.wave64 {
                self.write_sgpr(127, hi);
            }
            if let Some(Operand::Scalar { code, .. }) = v.dst
                && code != 126
                && code != NULL
            {
                self.write_sgpr(code, lo);
                if self.wave64 {
                    self.write_sgpr(code.saturating_add(1), hi);
                }
            }
        } else {
            let dst_code = match v.dst {
                Some(Operand::Scalar { code, .. }) => code,
                _ => 106,
            };
            self.write_lane_mask(dst_code, pred, is_scalar_uniform);
        }
        let _ = (bool_ty, u32_ty);
        Ok(())
    }

    fn wide_log2(&mut self, a: u32) -> u32 {
        let (u32_ty, f32_ty) = (self.b.ty_u32(), self.b.ty_f32());
        let bits = self.b.bitcast(u32_ty, a);
        let x = if self.flush_f32 {
            // Caller (`v_log_f32`) already flushed `a` via `read_valu_f32`.
            bits
        } else {
            let _tally = super::op_tally::helper("source flush");
            self.flush_f32_bits(bits)
        };
        let f = self.log2_fn();
        self.b.func_call(f32_ty, f, &[x])
    }

    /// The module's one function for [`Self::wide_log2`] of the flushed bits `x`, using pure
    /// 32-bit float double-single arithmetic (relies on single-rounded `GLSL.std.450 Fma` and f32
    /// RNE; zero `u64` / `f64` ops): within `<= 1 ULP` of `log2_in_f64` over all 2^31 positive
    /// normals (3,530 of 2.13B inputs differ by 1 ULP); a NaN comes back as it came, +inf for
    /// +inf, -inf for 0, the default NaN otherwise.
    fn log2_fn(&mut self) -> u32 {
        if let Some(f) = self.log2_fn {
            return f;
        }
        let (u32_ty, f32_ty, bool_ty) = (self.b.ty_u32(), self.b.ty_f32(), self.b.ty_bool());
        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function("log2", f32_ty, &[u32_ty], FUNC_CONTROL_NONE);
        let x = p[0];
        let [low, one_exponent, shift, bias, root, half, one, zero] =
            [0x007f_ffff, 0x3f80_0000, 23, 127, 0x3fb5_04f3, 0x0080_0000, 1, 0]
                .map(|k| self.b.const_u32(k));
        let fraction = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x, low]);
        let m = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[fraction, one_exponent]);
        let biased = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[x, shift]);
        let e = self.b.emit_res(OP_I_SUB, u32_ty, &[biased, bias]);
        let over = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[m, root]);
        let halved = self.b.emit_res(OP_I_SUB, u32_ty, &[m, half]);
        let m = self.b.select(u32_ty, over, halved, m);
        let raised = self.b.emit_res(OP_I_ADD, u32_ty, &[e, one]);
        let e = self.b.select(u32_ty, over, raised, e);

        let two_sum = |l: &mut Self, a: u32, b: u32| -> (u32, u32) {
            let s = l.b.emit_res(OP_F_ADD, f32_ty, &[a, b]);
            let v = l.b.emit_res(OP_F_SUB, f32_ty, &[s, a]);
            let sv = l.b.emit_res(OP_F_SUB, f32_ty, &[s, v]);
            let ea = l.b.emit_res(OP_F_SUB, f32_ty, &[a, sv]);
            let eb = l.b.emit_res(OP_F_SUB, f32_ty, &[b, v]);
            let err = l.b.emit_res(OP_F_ADD, f32_ty, &[ea, eb]);
            (s, err)
        };
        let fast_two_sum = |l: &mut Self, a: u32, b: u32| -> (u32, u32) {
            let s = l.b.emit_res(OP_F_ADD, f32_ty, &[a, b]);
            let sa = l.b.emit_res(OP_F_SUB, f32_ty, &[s, a]);
            let err = l.b.emit_res(OP_F_SUB, f32_ty, &[b, sa]);
            (s, err)
        };
        let two_prod = |l: &mut Self, a: u32, b: u32| -> (u32, u32) {
            let prod = l.b.emit_res(OP_F_MUL, f32_ty, &[a, b]);
            let nprod = l.b.emit_res(OP_F_NEGATE, f32_ty, &[prod]);
            let err = l.b.glsl(f32_ty, GLSL_FMA, &[a, b, nprod]);
            (prod, err)
        };
        let ds_mul = |l: &mut Self, a: (u32, u32), b: (u32, u32)| -> (u32, u32) {
            let (prod, err) = two_prod(l, a.0, b.0);
            let err = l.b.glsl(f32_ty, GLSL_FMA, &[a.1, b.0, err]);
            let err = l.b.glsl(f32_ty, GLSL_FMA, &[a.0, b.1, err]);
            fast_two_sum(l, prod, err)
        };
        let ds_add = |l: &mut Self, a: (u32, u32), b: (u32, u32)| -> (u32, u32) {
            let (s, err) = two_sum(l, a.0, b.0);
            let err = l.b.emit_res(OP_F_ADD, f32_ty, &[err, a.1]);
            let err = l.b.emit_res(OP_F_ADD, f32_ty, &[err, b.1]);
            fast_two_sum(l, s, err)
        };

        // Sterbenz guarantees `t = m - 1.0` is exact in f32 on [sqrt(0.5), sqrt(2)].
        let mf = self.b.bitcast(f32_ty, m);
        let fone = self.b.const_f32(1.0);
        let fzero = self.b.const_f32(0.0);
        let t = self.b.emit_res(OP_F_SUB, f32_ty, &[mf, fone]);
        let (c_hi, c_lo) = log2_ds_split(LOG2_CENTRE);
        let (s_hi, s_lo) = log2_ds_split(LOG2_SCALE);
        let neg_c_hi = self.b.const_f32(-c_hi);
        let neg_c_lo = self.b.const_f32(-c_lo);
        let (d0, d1) = two_sum(self, t, neg_c_hi);
        let d1 = self.b.emit_res(OP_F_ADD, f32_ty, &[d1, neg_c_lo]);
        let d = fast_two_sum(self, d0, d1);
        let scale = (self.b.const_f32(s_hi), self.b.const_f32(s_lo));
        let u = ds_mul(self, d, scale);

        let mut qf = self.b.const_f32(log2_ds_split(LOG2_SERIES[0]).0);
        for &coeff in &LOG2_SERIES[1..7] {
            let c = self.b.const_f32(log2_ds_split(coeff).0);
            qf = self.b.glsl(f32_ty, GLSL_FMA, &[qf, u.0, c]);
        }
        let mut q = (qf, fzero);
        for &coeff in &LOG2_SERIES[7..] {
            let (hi, lo) = log2_ds_split(coeff);
            let c = (self.b.const_f32(hi), self.b.const_f32(lo));
            let qu = ds_mul(self, q, u);
            q = ds_add(self, qu, c);
        }
        let (tp, tep) = two_prod(self, t, q.0);
        let tq_lo = self.b.glsl(f32_ty, GLSL_FMA, &[t, q.1, tep]);
        let tq = fast_two_sum(self, tp, tq_lo);

        let ef = self.b.emit_res(OP_CONVERT_S_TO_F, f32_ty, &[e]);
        let (sum, err) = two_sum(self, ef, tq.0);
        let err = self.b.emit_res(OP_F_ADD, f32_ty, &[err, tq.1]);
        let res_f = self.b.emit_res(OP_F_ADD, f32_ty, &[sum, err]);
        let r = self.b.bitcast(u32_ty, res_f);

        let [magnitude, sign, default_nan, minus_inf, inf] =
            [0x7fff_ffff, 0x8000_0000, 0xffc0_0000, 0xff80_0000, 0x7f80_0000].map(|k| self.b.const_u32(k));
        let size = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x, magnitude]);
        let signed = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x, sign]);
        let negative = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[signed, zero]);
        let r = self.b.select(u32_ty, negative, default_nan, r);
        let is_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[size, zero]);
        let r = self.b.select(u32_ty, is_zero, minus_inf, r);
        let nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[size, inf]);
        let plus_inf = self.b.emit_res(OP_I_EQUAL, bool_ty, &[x, inf]);
        let kept = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[nan, plus_inf]);
        let r = self.b.select(u32_ty, kept, x, r);
        let result = self.b.bitcast(f32_ty, r);
        self.b.ret_val(result);
        let f = self.b.end_helper_function(state);
        self.b.name(f, "log2");
        self.invalidate_cache();
        self.cache = saved_cache;
        self.log2_fn = Some(f);
        f
    }

    /// The sine or cosine of `a` turns: RADV's instruction where the host's compiler has it, else [`super::turns`]'s integer arithmetic rounded once,
    /// exact where the card's instruction is (whole, half and quarter turns).
    fn turns(&mut self, ty: u32, a: u32, op: u32, cosine: bool) -> u32 {
        if self.opts.target.turns && !self.opts.strip_custom_ext_for_validation {
            let ext = self.b.import_ext(RADV_ALU_EXT_NAME);
            return self.b.ext_inst(ty, ext, op, &[a]);
        }
        let (f32_ty, u32_ty, bool_ty) = (self.b.ty_f32(), self.b.ty_u32(), self.b.ty_bool());
        let half = ty != f32_ty;
        // The card takes a denormal 32-bit angle for a zero, whatever the host does with one.
        let angle = if half {
            self.b.emit_res(OP_F_CONVERT, f32_ty, &[a])
        } else if self.flush_f32 {
            a
        } else {
            let bits = self.b.bitcast(u32_ty, a);
            let _tally = super::op_tally::helper("source flush");
            let bits = self.flush_f32_bits(bits);
            self.b.bitcast(f32_ty, bits)
        };
        let flags = if cosine { super::turns::TURNS_COSINE } else { 0 } | if half { super::turns::TURNS_HALF } else { 0 };
        let flags = self.b.const_u32(flags);
        let r = if self.harness.is_some() {
            super::turns::write_turns_inline(&mut self.b, angle, flags)
        } else {
            let function = self.turns_function();
            self.b.func_call(f32_ty, function, &[angle, flags])
        };
        let r = if half { self.b.emit_res(OP_F_CONVERT, ty, &[r]) } else { r };
        // A NaN comes back as it went in, as from the card's instruction.
        let nan = self.b.emit_res(OP_IS_NAN, bool_ty, &[a]);
        self.b.select(ty, nan, a, r)
    }

    fn emit_float_cmp(&mut self, cond: &str, a: u32, b: u32) -> u32 {
        let bool_ty = self.b.ty_bool();
        match cond {
            "f" => self.b.const_bool(false),
            "t" | "tru" => self.b.const_bool(true),
            "lt" => self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[a, b]),
            "eq" => self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[a, b]),
            "le" => self.b.emit_res(OP_F_ORD_LESS_THAN_EQUAL, bool_ty, &[a, b]),
            "gt" => self.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[a, b]),
            "lg" => self.b.emit_res(OP_F_ORD_NOT_EQUAL, bool_ty, &[a, b]),
            "ge" => self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[a, b]),
            "o" => {
                let na = self.b.emit_res(OP_IS_NAN, bool_ty, &[a]);
                let nb = self.b.emit_res(OP_IS_NAN, bool_ty, &[b]);
                let any_nan = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[na, nb]);
                self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[any_nan])
            }
            "u" => {
                let na = self.b.emit_res(OP_IS_NAN, bool_ty, &[a]);
                let nb = self.b.emit_res(OP_IS_NAN, bool_ty, &[b]);
                self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[na, nb])
            }
            "nge" => self.b.emit_res(OP_F_UNORD_LESS_THAN, bool_ty, &[a, b]),
            "nlg" => self.b.emit_res(OP_F_UNORD_EQUAL, bool_ty, &[a, b]),
            "ngt" => self.b.emit_res(OP_F_UNORD_LESS_THAN_EQUAL, bool_ty, &[a, b]),
            "nle" => self.b.emit_res(OP_F_UNORD_GREATER_THAN, bool_ty, &[a, b]),
            "neq" => self.b.emit_res(OP_F_UNORD_NOT_EQUAL, bool_ty, &[a, b]),
            "nlt" => self
                .b
                .emit_res(OP_F_UNORD_GREATER_THAN_EQUAL, bool_ty, &[a, b]),
            _ => self.b.const_bool(false),
        }
    }

    fn emit_int_cmp(&mut self, cond: &str, signed: bool, a: u32, b: u32) -> u32 {
        let bool_ty = self.b.ty_bool();
        match (cond, signed) {
            ("f", _) => self.b.const_bool(false),
            ("t" | "tru", _) => self.b.const_bool(true),
            ("eq", _) => self.b.emit_res(OP_I_EQUAL, bool_ty, &[a, b]),
            ("ne" | "lg", _) => self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[a, b]),
            ("lt", true) => self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[a, b]),
            ("lt", false) => self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[a, b]),
            ("le", true) => self.b.emit_res(OP_S_LESS_THAN_EQUAL, bool_ty, &[a, b]),
            ("le", false) => self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[a, b]),
            ("gt", true) => self.b.emit_res(OP_S_GREATER_THAN, bool_ty, &[a, b]),
            ("gt", false) => self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[a, b]),
            ("ge", true) => self.b.emit_res(OP_S_GREATER_THAN_EQUAL, bool_ty, &[a, b]),
            ("ge", false) => self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[a, b]),
            _ => self.b.const_bool(false),
        }
    }

    fn emit_float_class_test(
        &mut self,
        bits: u32,
        mask: u32,
        width: u32,
        exp_bits: u32,
        abs: bool,
        neg: bool,
    ) -> u32 {
        let wide = width == 64;
        let ty = if wide { self.b.ty_u64() } else { self.b.ty_u32() };
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let k = |ctx: &mut Self, x: u64| {
            if wide {
                ctx.b.const_u64(x)
            } else {
                ctx.b.const_u32(x as u32)
            }
        };
        let man_bits = width - 1 - exp_bits;
        let sign_bit = 1u64 << (width - 1);
        let mut bits = bits;
        if abs {
            let m = k(self, sign_bit - 1);
            bits = self.b.emit_res(OP_BITWISE_AND, ty, &[bits, m]);
        }
        if neg {
            let m = k(self, sign_bit);
            bits = self.b.emit_res(OP_BITWISE_XOR, ty, &[bits, m]);
        }
        let zero = k(self, 0);
        let sign_c = k(self, sign_bit);
        let exp_c = k(self, ((1u64 << exp_bits) - 1) << man_bits);
        let man_c = k(self, (1u64 << man_bits) - 1);
        let quiet_c = k(self, 1u64 << (man_bits - 1));
        let sign = self.b.emit_res(OP_BITWISE_AND, ty, &[bits, sign_c]);
        let exp = self.b.emit_res(OP_BITWISE_AND, ty, &[bits, exp_c]);
        let man = self.b.emit_res(OP_BITWISE_AND, ty, &[bits, man_c]);
        let quiet = self.b.emit_res(OP_BITWISE_AND, ty, &[bits, quiet_c]);
        let is_neg = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[sign, zero]);
        let exp_max = self.b.emit_res(OP_I_EQUAL, bool_ty, &[exp, exp_c]);
        let exp_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[exp, zero]);
        let man_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[man, zero]);
        let man_nz = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[man_zero]);
        let is_quiet = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[quiet, zero]);
        let is_signaling = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[is_quiet]);
        let is_nan = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[exp_max, man_nz]);
        let is_inf = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[exp_max, man_zero]);
        let is_zero = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[exp_zero, man_zero]);
        let is_sub = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[exp_zero, man_nz]);
        let not_max = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[exp_max]);
        let not_zero = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[exp_zero]);
        let is_norm = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[not_max, not_zero]);
        let is_pos = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[is_neg]);
        let snan = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_nan, is_signaling]);
        let qnan = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_nan, is_quiet]);
        let classes = [
            snan,
            qnan,
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_inf, is_neg]),
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_norm, is_neg]),
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_sub, is_neg]),
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_zero, is_neg]),
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_zero, is_pos]),
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_sub, is_pos]),
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_norm, is_pos]),
            self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[is_inf, is_pos]),
        ];
        let zero32 = self.b.const_u32(0);
        let mut hit = self.b.const_bool(false);
        for (bit, class) in classes.into_iter().enumerate() {
            let b = self.b.const_u32(1 << bit);
            let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[mask, b]);
            let wanted = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[m, zero32]);
            let both = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[wanted, class]);
            hit = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[hit, both]);
        }
        hit
    }

    fn read_vop3p_pair_u16(&mut self, v: &Valu, idx: usize, float: bool) -> (u32, u32) {
        let mut half = |sel: u8| {
            let high = (sel >> idx) & 1 != 0;
            match v.src[idx] {
                Operand::Const(c @ 240..=248) if !float => {
                    let word = inline_const(c).unwrap_or_default();
                    self.b.const_u16((word >> if high { 16 } else { 0 }) as u16)
                }
                ref op => self.read_op_u16(op, high),
            }
        };
        (half(v.opsel), half(v.opsel_hi))
    }

    fn read_vop3p_pair_f16(&mut self, v: &Valu, idx: usize) -> (u32, u32) {
        let f16_ty = self.b.ty_f16();
        let (a_u, b_u) = self.read_vop3p_pair_u16(v, idx, true);
        let mut a = self.b.bitcast(f16_ty, a_u);
        let mut b = self.b.bitcast(f16_ty, b_u);
        if (v.neg >> idx) & 1 != 0 {
            a = self.b.emit_res(OP_F_NEGATE, f16_ty, &[a]);
        }
        if (v.neg_hi >> idx) & 1 != 0 {
            b = self.b.emit_res(OP_F_NEGATE, f16_ty, &[b]);
        }
        (a, b)
    }

    fn lower_vop3p_pk(
        &mut self,
        inst: &Instruction,
        name: &str,
        v: &Valu,
    ) -> Result<(), SpirvError> {
        let f16_ty = self.b.ty_f16();
        let u16_ty = self.b.ty_u16();
        let u32_ty = self.b.ty_u32();
        let natural;
        let v = if inst.encoding == Encoding::Vop3p {
            v
        } else {
            natural = Valu {
                opsel: 0,
                opsel_hi: 0b111,
                ..v.clone()
            };
            &natural
        };

        let (lo_u16, hi_u16) = match name {
            "v_pk_add_f16" | "v_pk_mul_f16" | "v_pk_min_f16" | "v_pk_max_f16" => {
                let (a0, a1) = self.read_vop3p_pair_f16(v, 0);
                let (b0, b1) = self.read_vop3p_pair_f16(v, 1);
                let mut eval = |x: u32, y: u32| -> u32 {
                    let mut r = match name {
                        "v_pk_add_f16" => self.half_of_two(OP_F_ADD, x, y),
                        "v_pk_mul_f16" => self.half_of_two(OP_F_MUL, x, y),
                        "v_pk_min_f16" => self.b.glsl(f16_ty, GLSL_N_MIN, &[x, y]),
                        _ => self.b.glsl(f16_ty, GLSL_N_MAX, &[x, y]),
                    };
                    if v.clamp {
                        let z = self.b.const_f16_bits(0x0000);
                        let o = self.b.const_f16_bits(0x3C00);
                        r = self.b.glsl(f16_ty, GLSL_N_CLAMP, &[r, z, o]);
                    }
                    self.b.bitcast(u16_ty, r)
                };
                (eval(a0, b0), eval(a1, b1))
            }
            "v_pk_fma_f16" => {
                let (a0, a1) = self.read_vop3p_pair_f16(v, 0);
                let (b0, b1) = self.read_vop3p_pair_f16(v, 1);
                let (c0, c1) = self.read_vop3p_pair_f16(v, 2);
                let mut eval = |x: u32, y: u32, z: u32| -> u32 {
                    let mut r = self.half_fma(x, y, z);
                    if v.clamp {
                        let lo = self.b.const_f16_bits(0x0000);
                        let hi = self.b.const_f16_bits(0x3C00);
                        r = self.b.glsl(f16_ty, GLSL_N_CLAMP, &[r, lo, hi]);
                    }
                    self.b.bitcast(u16_ty, r)
                };
                (eval(a0, b0, c0), eval(a1, b1, c1))
            }
            "v_pk_fmac_f16" => {
                let (a0, a1) = self.read_vop3p_pair_f16(v, 0);
                let (b0, b1) = self.read_vop3p_pair_f16(v, 1);
                let (c0_u, c1_u) = match v.dst {
                    Some(op) => (self.read_op_u16(&op, false), self.read_op_u16(&op, true)),
                    None => (self.b.const_u16(0), self.b.const_u16(0)),
                };
                let c0 = self.b.bitcast(f16_ty, c0_u);
                let c1 = self.b.bitcast(f16_ty, c1_u);
                let mut eval = |x: u32, y: u32, z: u32| -> u32 {
                    let mut r = self.half_fma(x, y, z);
                    if v.clamp {
                        let lo = self.b.const_f16_bits(0x0000);
                        let hi = self.b.const_f16_bits(0x3C00);
                        r = self.b.glsl(f16_ty, GLSL_N_CLAMP, &[r, lo, hi]);
                    }
                    self.b.bitcast(u16_ty, r)
                };
                (eval(a0, b0, c0), eval(a1, b1, c1))
            }
            "v_pk_add_u16" | "v_pk_add_i16" | "v_pk_sub_u16" | "v_pk_sub_i16"
            | "v_pk_mul_lo_u16" | "v_pk_min_i16" | "v_pk_min_u16" | "v_pk_max_i16"
            | "v_pk_max_u16" | "v_pk_lshlrev_b16" | "v_pk_lshrrev_b16" | "v_pk_ashrrev_i16" => {
                let (a0, a1) = self.read_vop3p_pair_u16(v, 0, false);
                let (b0, b1) = self.read_vop3p_pair_u16(v, 1, false);
                let mut eval = |x: u32, y: u32| -> u32 {
                    match name {
                        "v_pk_add_u16" | "v_pk_add_i16" => self.b.emit_res(OP_I_ADD, u16_ty, &[x, y]),
                        "v_pk_sub_u16" | "v_pk_sub_i16" => self.b.emit_res(OP_I_SUB, u16_ty, &[x, y]),
                        "v_pk_mul_lo_u16" => self.b.emit_res(OP_I_MUL, u16_ty, &[x, y]),
                        "v_pk_min_i16" => self.b.glsl(u16_ty, GLSL_S_MIN, &[x, y]),
                        "v_pk_min_u16" => self.b.glsl(u16_ty, GLSL_U_MIN, &[x, y]),
                        "v_pk_max_i16" => self.b.glsl(u16_ty, GLSL_S_MAX, &[x, y]),
                        "v_pk_max_u16" => self.b.glsl(u16_ty, GLSL_U_MAX, &[x, y]),
                        "v_pk_lshlrev_b16" => {
                            let m15 = self.b.const_u16(15);
                            let sh = self.b.emit_res(OP_BITWISE_AND, u16_ty, &[x, m15]);
                            self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u16_ty, &[y, sh])
                        }
                        "v_pk_lshrrev_b16" => {
                            let m15 = self.b.const_u16(15);
                            let sh = self.b.emit_res(OP_BITWISE_AND, u16_ty, &[x, m15]);
                            self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u16_ty, &[y, sh])
                        }
                        _ => {
                            let m15 = self.b.const_u16(15);
                            let sh = self.b.emit_res(OP_BITWISE_AND, u16_ty, &[x, m15]);
                            self.b.emit_res(OP_SHIFT_RIGHT_ARITHMETIC, u16_ty, &[y, sh])
                        }
                    }
                };
                (eval(a0, b0), eval(a1, b1))
            }
            "v_pk_mad_i16" | "v_pk_mad_u16" => {
                let (a0, a1) = self.read_vop3p_pair_u16(v, 0, false);
                let (b0, b1) = self.read_vop3p_pair_u16(v, 1, false);
                let (c0, c1) = self.read_vop3p_pair_u16(v, 2, false);
                let p0 = self.b.emit_res(OP_I_MUL, u16_ty, &[a0, b0]);
                let r0 = self.b.emit_res(OP_I_ADD, u16_ty, &[p0, c0]);
                let p1 = self.b.emit_res(OP_I_MUL, u16_ty, &[a1, b1]);
                let r1 = self.b.emit_res(OP_I_ADD, u16_ty, &[p1, c1]);
                (r0, r1)
            }
            _ => {
                return Err(SpirvError::UnsupportedOpcode {
                    offset: inst.offset,
                    opcode: name.to_string(),
                });
            }
        };

        let lo32 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[lo_u16]);
        let hi0 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[hi_u16]);
        let c16 = self.b.const_u32(16);
        let hi32 = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[hi0, c16]);
        let packed = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[lo32, hi32]);
        if let Some(Operand::Vector { reg, .. }) = v.dst {
            self.write_vgpr(reg, packed);
        }
        Ok(())
    }

    fn lower_fma_mix(
        &mut self,
        _inst: &Instruction,
        name: &str,
        v: &Valu,
    ) -> Result<(), SpirvError> {
        let f32_ty = self.b.ty_f32();
        let f16_ty = self.b.ty_f16();
        let u16_ty = self.b.ty_u16();
        let u32_ty = self.b.ty_u32();

        let mut ops = [0u32; 3];
        for i in 0..3 {
            let is_f16 = (v.opsel_hi >> i) & 1 != 0;
            let mut f = if is_f16 {
                let hi = (v.opsel >> i) & 1 != 0;
                let h_u = self.read_op_u16(&v.src[i], hi);
                let h = self.b.bitcast(f16_ty, h_u);
                self.b.emit_res(OP_F_CONVERT, f32_ty, &[h])
            } else {
                let u = self.read_op_u32(&v.src[i]);
                // GFX10.3, GFX11.0 and GFX12 flush f32 denormal inputs on v_fma_mix* natively; GFX11.5/11.7 stay on software flushing until verified (`gfx11_mix_flushes_denormals`).
                // Without RADV's mixed FMA a half result is worked out in doubles, which need not flush.
                let hardware_flushes = match self.opts.target.gfx {
                    crate::HostGfx::Gfx10_3 | crate::HostGfx::Gfx12 => true,
                    crate::HostGfx::Gfx11 => self.opts.target.gfx11_mix_flushes_denormals,
                } && (name == "v_fma_mix_f32" || self.opts.target.native_mix_f16);
                let u = if (hardware_flushes
                    && !self.flush_f32
                    && !self.software_only
                    && !self.opts.strip_custom_ext_for_validation)
                    || (self.flush_f32 && self.fp_clean.src_is_clean(self.at as usize, i))
                {
                    u
                } else {
                    let _tally = super::op_tally::helper("source flush");
                    self.flush_f32_bits(u)
                };
                self.b.bitcast(f32_ty, u)
            };
            if let Some(mut k) = self.b.const_f32_val(f) {
                if (v.neg_hi >> i) & 1 != 0 {
                    k &= 0x7fff_ffff;
                }
                if (v.neg >> i) & 1 != 0 {
                    k ^= 0x8000_0000;
                }
                f = self.b.const_f32_bits(k);
            } else {
                if (v.neg_hi >> i) & 1 != 0 {
                    f = self.b.glsl(f32_ty, GLSL_F_ABS, &[f]);
                }
                if (v.neg >> i) & 1 != 0 {
                    f = self.b.emit_res(OP_F_NEGATE, f32_ty, &[f]);
                }
            }
            ops[i] = f;
        }

        if let Some(Operand::Vector { reg, .. }) = v.dst {
            match name {
                "v_fma_mix_f32" if self.flush_f32 => {
                    let r = self.mixed_fma_f32(ops, false);
                    if (v.opsel_hi & 7) == 7 {
                        // All three inputs are f16 (multiples of 2^-24), so exact `a * b + c` is
                        // a multiple of 2^-48 and can never fall in `(0, 2^-126)`.
                        let u = self.b.bitcast(u32_ty, r);
                        let scope = self.flush_scope(self.b.current_label());
                        self.flushed_f32.insert((scope, u), u);
                        self.write_f32_bits(v, r, Some(u));
                    } else {
                        self.write_fused_f32(v, ops, r);
                    }
                }
                "v_fma_mix_f32" => {
                    let r = self.mixed_fma_f32(ops, v.clamp);
                    let u = self.b.bitcast(u32_ty, r);
                    self.write_vgpr(reg, u);
                }
                "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                    let h = self.fma_to_half(ops, v.clamp);
                    let hu = self.b.bitcast(u16_ty, h);
                    let h32 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[hu]);
                    let old = self.read_vgpr(reg);
                    let packed = if name == "v_fma_mixhi_f16" {
                        let mask = self.b.const_u32(0x0000_FFFF);
                        let old_lo = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, mask]);
                        let c16 = self.b.const_u32(16);
                        let hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[h32, c16]);
                        self.b.emit_res(OP_BITWISE_OR, u32_ty, &[old_lo, hi])
                    } else {
                        let mask = self.b.const_u32(0xFFFF_0000);
                        let old_hi = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, mask]);
                        self.b.emit_res(OP_BITWISE_OR, u32_ty, &[old_hi, h32])
                    };
                    self.write_vgpr(reg, packed);
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn fma_to_half(&mut self, ops: [u32; 3], clamp: bool) -> u32 {
        if self.opts.target.native_mix_f16 && !self.opts.strip_custom_ext_for_validation {
            self.mixed_fma_f16(ops, clamp)
        } else {
            let odd = self.fma_to_odd_f32(ops);
            let odd = if clamp {
                let (f32_ty, zero, one) = (self.b.ty_f32(), self.b.const_f32(0.0), self.b.const_f32(1.0));
                self.b.glsl(f32_ty, GLSL_N_CLAMP, &[odd, zero, one])
            } else {
                odd
            };
            self.half_of_f32(odd)
        }
    }

    fn fma_to_odd_f32(&mut self, [a, b, c]: [u32; 3]) -> u32 {
        let f32_ty = self.b.ty_f32();
        let f = self.fma_odd_fn();
        self.b.func_call(f32_ty, f, &[a, b, c])
    }

    fn msb_u64(&mut self, x: u32) -> u32 {
        let (u32_ty, u64_ty, bool_ty) = (self.b.ty_u32(), self.b.ty_u64(), self.b.ty_bool());
        let lo = self.b.emit_res(OP_U_CONVERT, u32_ty, &[x]);
        let c32_64 = self.b.const_u64(32);
        let hi = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[x, c32_64]);
        let hi = self.b.emit_res(OP_U_CONVERT, u32_ty, &[hi]);
        let mh = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[hi]);
        let c32 = self.b.const_u32(32);
        let mh = self.b.emit_res(OP_I_ADD, u32_ty, &[mh, c32]);
        let ml = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[lo]);
        let zero = self.b.const_u32(0);
        let high = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[hi, zero]);
        self.b.select(u32_ty, high, mh, ml)
    }

    /// The module's one function for [`Self::fma_to_odd_f32`], in u32/u64 integers with no float step, so nothing is contracted or folded (NVIDIA refuses the f64 form).
    /// The smaller term shifts into the larger keeping one sticky bit; from there it is the f64 form's result bit for bit.
    fn fma_odd_fn(&mut self) -> u32 {
        if let Some(f) = self.fma_odd_fn {
            return f;
        }
        let (u32_ty, u64_ty, f32_ty, bool_ty) = (self.b.ty_u32(), self.b.ty_u64(), self.b.ty_f32(), self.b.ty_bool());
        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function("fma odd", f32_ty, &[f32_ty, f32_ty, f32_ty], FUNC_CONTROL_NONE);
        let [ua, ub, uc] = [p[0], p[1], p[2]].map(|x| self.b.bitcast(u32_ty, x));
        let k = |l: &mut Self, v: u32| l.b.const_u32(v);
        let k64 = |l: &mut Self, v: u64| l.b.const_u64(v);
        let [zero, one, c23, c31, c255, c62, c63, c64] = [0, 1, 23, 31, 255, 62, 63, 64].map(|v| k(self, v));
        let [mantissa, hidden] = [0x007f_ffff, 0x0080_0000].map(|v| k(self, v));
        let [zero64, one64] = [0, 1].map(|v| k64(self, v));
        let parts = |l: &mut Self, x: u32| {
            let s = l.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[x, c31]);
            let e = l.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[x, c23]);
            let e = l.b.emit_res(OP_BITWISE_AND, u32_ty, &[e, c255]);
            let normal = l.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[e, zero]);
            let lead = l.b.select(u32_ty, normal, hidden, zero);
            let m = l.b.emit_res(OP_BITWISE_AND, u32_ty, &[x, mantissa]);
            let fraction = m;
            let m = l.b.emit_res(OP_BITWISE_OR, u32_ty, &[m, lead]);
            let x = l.b.glsl(u32_ty, GLSL_U_MAX, &[e, one]);
            (s, e, m, x, fraction)
        };
        let (sa, ea, ma, xa, fa) = parts(self, ua);
        let (sb, eb, mb, xb, fb) = parts(self, ub);
        let (sc, ec, mc, xc, fc) = parts(self, uc);
        let sp = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[sa, sb]);
        let [ma64, mb64, mc64] = [ma, mb, mc].map(|m| self.b.emit_res(OP_U_CONVERT, u64_ty, &[m]));
        let q = self.b.emit_res(OP_I_MUL, u64_ty, &[ma64, mb64]);
        let pz = self.b.emit_res(OP_I_EQUAL, bool_ty, &[q, zero64]);
        let cz = self.b.emit_res(OP_I_EQUAL, bool_ty, &[mc, zero]);
        let msbq = self.msb_u64(q);
        let msbq = self.b.select(u32_ty, pz, zero, msbq);
        let msbc = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[mc]);
        let msbc = self.b.select(u32_ty, cz, zero, msbc);
        let c300 = k(self, 300);
        let c150 = k(self, 150);
        let tp = self.b.emit_res(OP_I_ADD, u32_ty, &[xa, xb]);
        let tp = self.b.emit_res(OP_I_SUB, u32_ty, &[tp, c300]);
        let tp = self.b.emit_res(OP_I_ADD, u32_ty, &[tp, msbq]);
        let tc = self.b.emit_res(OP_I_SUB, u32_ty, &[xc, c150]);
        let tc = self.b.emit_res(OP_I_ADD, u32_ty, &[tc, msbc]);
        let up_q = self.b.emit_res(OP_I_SUB, u32_ty, &[c62, msbq]);
        let up_q = self.b.emit_res(OP_U_CONVERT, u64_ty, &[up_q]);
        let np = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[q, up_q]);
        let up_c = self.b.emit_res(OP_I_SUB, u32_ty, &[c62, msbc]);
        let up_c = self.b.emit_res(OP_U_CONVERT, u64_ty, &[up_c]);
        let nc = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[mc64, up_c]);
        let later = self.b.emit_res(OP_S_GREATER_THAN, bool_ty, &[tp, tc]);
        let level = self.b.emit_res(OP_I_EQUAL, bool_ty, &[tp, tc]);
        let not_less = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[np, nc]);
        let level = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[level, not_less]);
        let larger = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[later, level]);
        let larger = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[cz, larger]);
        let pnz = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[pz]);
        let p_first = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pnz, larger]);
        let tbig = self.b.select(u32_ty, p_first, tp, tc);
        let tsmall = self.b.select(u32_ty, p_first, tc, tp);
        let xbig = self.b.select(u64_ty, p_first, np, nc);
        let xsmall = self.b.select(u64_ty, p_first, nc, np);
        let sbig = self.b.select(u32_ty, p_first, sp, sc);
        let ssmall = self.b.select(u32_ty, p_first, sc, sp);
        let small_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[xsmall, zero64]);
        let d = self.b.emit_res(OP_I_SUB, u32_ty, &[tbig, tsmall]);
        let d = self.b.select(u32_ty, small_zero, zero, d);
        let far = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[d, c64]);
        let dd = self.b.glsl(u32_ty, GLSL_U_MIN, &[d, c63]);
        let dd = self.b.emit_res(OP_U_CONVERT, u64_ty, &[dd]);
        let shifted = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[xsmall, dd]);
        let shifted = self.b.select(u64_ty, far, zero64, shifted);
        let mask = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[one64, dd]);
        let mask = self.b.emit_res(OP_I_SUB, u64_ty, &[mask, one64]);
        let fell = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[xsmall, mask]);
        let fell = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[fell, zero64]);
        let any_small = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[small_zero]);
        let sticky = self.b.select(bool_ty, far, any_small, fell);
        let sticky64 = self.b.select(u64_ty, sticky, one64, zero64);
        let same = self.b.emit_res(OP_I_EQUAL, bool_ty, &[sbig, ssmall]);
        let sum = self.b.emit_res(OP_I_ADD, u64_ty, &[xbig, shifted]);
        let diff = self.b.emit_res(OP_I_SUB, u64_ty, &[xbig, shifted]);
        let diff = self.b.emit_res(OP_I_SUB, u64_ty, &[diff, sticky64]);
        let s = self.b.select(u64_ty, same, sum, diff);
        let s_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[s, zero64]);
        let exact = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[sticky]);
        let is_zero = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[s_zero, exact]);
        let both_zero = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[pz, cz]);
        let both_neg = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sp, sc]);
        let zero_sign = self.b.select(u32_ty, both_zero, both_neg, zero);
        let zero_bits = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[zero_sign, c31]);
        let ms = self.msb_u64(s);
        let ms = self.b.select(u32_ty, s_zero, c23, ms);
        let t = self.b.emit_res(OP_I_SUB, u32_ty, &[tbig, c62]);
        let t = self.b.emit_res(OP_I_ADD, u32_ty, &[t, ms]);
        let sign = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[sbig, c31]);
        let wide = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[ms, c23]);
        let down = self.b.emit_res(OP_I_SUB, u32_ty, &[ms, c23]);
        let down = self.b.select(u32_ty, wide, down, zero);
        let up = self.b.emit_res(OP_I_SUB, u32_ty, &[c23, ms]);
        let up = self.b.select(u32_ty, wide, zero, up);
        let [down, up] = [down, up].map(|v| self.b.emit_res(OP_U_CONVERT, u64_ty, &[v]));
        let kept = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[s, down]);
        let kept = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[kept, up]);
        let mant = self.b.emit_res(OP_U_CONVERT, u32_ty, &[kept]);
        let cut = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[one64, down]);
        let cut = self.b.emit_res(OP_I_SUB, u64_ty, &[cut, one64]);
        let cut = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[s, cut]);
        let cut = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[cut, zero64]);
        let lost = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[cut, sticky]);
        let lost = self.b.select(u32_ty, lost, one, zero);
        let c127 = k(self, 127);
        let biased = self.b.emit_res(OP_I_ADD, u32_ty, &[t, c127]);
        let biased = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[biased, c23]);
        let frac = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[mant, mantissa]);
        let normal_bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, biased]);
        let normal_bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[normal_bits, frac]);
        let normal_bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[normal_bits, lost]);
        // Below FLT_MIN: the 24 bits to the nearest denormal, ties to even.
        let minus_126 = k(self, -126i32 as u32);
        let r = self.b.emit_res(OP_I_SUB, u32_ty, &[minus_126, t]);
        let r = self.b.glsl(u32_ty, GLSL_U_MIN, &[r, c31]);
        let r = self.b.glsl(u32_ty, GLSL_U_MAX, &[r, one]);
        let qd = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[mant, r]);
        let rmask = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[one, r]);
        let rmask = self.b.emit_res(OP_I_SUB, u32_ty, &[rmask, one]);
        let rem = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[mant, rmask]);
        let r1 = self.b.emit_res(OP_I_SUB, u32_ty, &[r, one]);
        let half = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[one, r1]);
        let above = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[rem, half]);
        let tie = self.b.emit_res(OP_I_EQUAL, bool_ty, &[rem, half]);
        let odd_q = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[qd, one]);
        let odd_q = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[odd_q, zero]);
        let tie = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[tie, odd_q]);
        let round_up = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[above, tie]);
        let round_up = self.b.select(u32_ty, round_up, one, zero);
        let den = self.b.emit_res(OP_I_ADD, u32_ty, &[qd, round_up]);
        let den_bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, den]);
        let den_bits = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[den_bits, lost]);
        let normal = self.b.emit_res(OP_S_GREATER_THAN_EQUAL, bool_ty, &[t, minus_126]);
        let finite_bits = self.b.select(u32_ty, normal, normal_bits, den_bits);
        let c128 = k(self, 128);
        let over = self.b.emit_res(OP_S_GREATER_THAN_EQUAL, bool_ty, &[t, c128]);
        let largest = k(self, 0x7f7f_ffff);
        let largest = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, largest]);
        let finite_bits = self.b.select(u32_ty, over, largest, finite_bits);
        let finite_bits = self.b.select(u32_ty, is_zero, zero_bits, finite_bits);
        let quiet = k(self, 0x0040_0000);
        let [inf_bits, default_nan] = [0x7f80_0000, 0x7fc0_0000].map(|v| k(self, v));
        let class = |l: &mut Self, e: u32, f: u32| {
            let top = l.b.emit_res(OP_I_EQUAL, bool_ty, &[e, c255]);
            let none = l.b.emit_res(OP_I_EQUAL, bool_ty, &[f, zero]);
            let some = l.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[none]);
            (l.b.emit_res(OP_LOGICAL_AND, bool_ty, &[top, some]), l.b.emit_res(OP_LOGICAL_AND, bool_ty, &[top, none]))
        };
        let (nan_a, inf_a) = class(self, ea, fa);
        let (nan_b, inf_b) = class(self, eb, fb);
        let (nan_c, inf_c) = class(self, ec, fc);
        let za = self.b.emit_res(OP_I_EQUAL, bool_ty, &[ma, zero]);
        let zb = self.b.emit_res(OP_I_EQUAL, bool_ty, &[mb, zero]);
        let p_inf = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[inf_a, inf_b]);
        let i1 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[inf_a, zb]);
        let i2 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[inf_b, za]);
        let signs_differ = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[sp, sc]);
        let i3 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[p_inf, inf_c]);
        let i3 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[i3, signs_differ]);
        let invalid = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[i1, i2]);
        let invalid = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[invalid, i3]);
        let sp_bits = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[sp, c31]);
        let sc_bits = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[sc, c31]);
        let inf_sign = self.b.select(u32_ty, p_inf, sp_bits, sc_bits);
        let special = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[inf_sign, inf_bits]);
        let special = self.b.select(u32_ty, invalid, default_nan, special);
        let [qa, qb, qc] = [ua, ub, uc].map(|x| self.b.emit_res(OP_BITWISE_OR, u32_ty, &[x, quiet]));
        let special = self.b.select(u32_ty, nan_c, qc, special);
        let special = self.b.select(u32_ty, nan_b, qb, special);
        let special = self.b.select(u32_ty, nan_a, qa, special);
        let top_a = self.b.emit_res(OP_I_EQUAL, bool_ty, &[ea, c255]);
        let top_b = self.b.emit_res(OP_I_EQUAL, bool_ty, &[eb, c255]);
        let top_c = self.b.emit_res(OP_I_EQUAL, bool_ty, &[ec, c255]);
        let any = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[top_a, top_b]);
        let any = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[any, top_c]);
        let bits = self.b.select(u32_ty, any, special, finite_bits);
        let result = self.b.bitcast(f32_ty, bits);
        self.b.ret_val(result);
        let f = self.b.end_helper_function(state);
        self.b.name(f, "fma_odd");
        self.invalidate_cache();
        self.cache = saved_cache;
        self.fma_odd_fn = Some(f);
        f
    }

    fn flush_f32_dst_bits(&mut self, u: u32) -> u32 {
        if !self.flush_f32 || !self.fp_clean.dst_no_zero_sign(self.at as usize) {
            return self.flush_f32_bits(u);
        }
        let block = self.flush_scope(self.b.current_label());
        if let Some(&r) = self.flushed_f32.get(&(block, u)) {
            return r;
        }
        let r = match self.b.const_u32_val(u) {
            Some(k) => self.b.const_u32(if k & 0x7F80_0000 == 0 { 0 } else { k }),
            None => {
                let _tally = super::op_tally::helper_unless_named("result flush");
                let u32_ty = self.b.ty_u32();
                let bool_ty = self.b.ty_bool();
                let exponent = self.b.const_u32(0x7F80_0000);
                let zero = self.b.const_u32(0);
                let bits = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, exponent]);
                let small = self.b.emit_res(OP_I_EQUAL, bool_ty, &[bits, zero]);
                self.b.select(u32_ty, small, zero, u)
            }
        };
        // Only cache the output id as flushed (do not alias `u` since `-0.0` was canonicalized to `+0.0`).
        self.flushed_f32.insert((block, r), r);
        r
    }

    /// An f32 denormal flushed to a zero of its sign in integer operations: a float identity is the driver's to fold.
    pub(super) fn flush_f32_bits(&mut self, u: u32) -> u32 {
        if !self.flush_f32 {
            return self.emit_f32_flush(u);
        }
        let block = self.flush_scope(self.b.current_label());
        if let Some(&r) = self.flushed_f32.get(&(block, u)) {
            return r;
        }
        let r = match self.b.const_u32_val(u) {
            Some(k) => self.b.const_u32(if k & 0x7F80_0000 == 0 { k & 0x8000_0000 } else { k }),
            None => self.emit_f32_flush(u),
        };
        self.flushed_f32.insert((block, u), r);
        self.flushed_f32.insert((block, r), r);
        r
    }

    fn flush_scope(&self, label: u32) -> u32 {
        self.flush_alias.get(&label).copied().unwrap_or(label)
    }

    fn emit_f32_flush(&mut self, u: u32) -> u32 {
        let _tally = super::op_tally::helper_unless_named("result flush");
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let exponent = self.b.const_u32(0x7F80_0000);
        let sign = self.b.const_u32(0x8000_0000);
        let zero = self.b.const_u32(0);
        let bits = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, exponent]);
        let small = self.b.emit_res(OP_I_EQUAL, bool_ty, &[bits, zero]);
        let signed_zero = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, sign]);
        self.b.select(u32_ty, small, signed_zero, u)
    }

    pub(super) fn flush_f32_input(&mut self, u: u32) -> u32 {
        let _tally = super::op_tally::helper("source flush");
        if self.flush_f32 { self.flush_f32_bits(u) } else { u }
    }

    /// The bits of an f32 result proven to be no denormal, taken as flushed.
    fn proven_flushed_bits(&mut self, f: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let u = self.b.bitcast(u32_ty, f);
        let scope = self.flush_scope(self.b.current_label());
        self.flushed_f32.insert((scope, u), u);
        u
    }

    /// Whether the flushed f32 `x` is a constant that keeps every sum with another flushed f32
    /// from being a denormal: a zero, or 2^-102 or more. With |x| >= 2^-102 and the other operand
    /// y a zero or FLT_MIN and above: y = 0 gives x; |y| >= 2^-103 puts both on the grid of
    /// 2^-126, so the exact sum is a zero or 2^-126 and above; |y| < 2^-103 <= |x| / 2 leaves
    /// more than |x| / 2. The bound is tight: 2^-103 - (2^-103 - 2^-127) is 2^-127.
    fn keeps_sums_normal(&self, x: u32) -> bool {
        self.b.const_f32_val(x).is_some_and(|k| k << 1 == 0 || (k >> 23) & 0xff >= 127 - 102)
    }

    fn write_sum_f32(&mut self, v: &Valu, [a, b]: [u32; 2], r: u32) {
        if self.flush_f32 && (self.keeps_sums_normal(a) || self.keeps_sums_normal(b)) {
            let bits = self.proven_flushed_bits(r);
            self.write_f32_bits(v, r, Some(bits));
        } else {
            self.write_valu_dst_f32_flushed(v, r);
        }
    }

    fn settle_product(&mut self, a: u32, b: u32, prod: u32) -> u32 {
        if !self.flush_f32 {
            return prod;
        }
        let f32_ty = self.b.ty_f32();
        let r = self.settle_product_bits(a, b, prod);
        self.b.bitcast(f32_ty, r)
    }

    /// The flushed product of f32s `a` and `b`, settled: a zero of its sign where the exact product
    /// is below 2^-126. One fused `|a| * |b| - FLT_MIN` decides by its sign bit, so the product's
    /// own flush is not emitted apart (`NoContraction` does not fuse; NVIDIA's FFMA does).
    fn settle_product_bits(&mut self, a: u32, b: u32, prod: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let u = self.b.bitcast(u32_ty, prod);
        // By a constant k the exact product is below 2^-126 exactly where the other factor's
        // magnitude is below the least float t with t * |k| >= 2^-126: one integer compare, and
        // none where |k| >= 1 or k is a zero, as a flushed factor is a zero or FLT_MIN and above.
        let constant = match (self.b.const_f32_val(a), self.b.const_f32_val(b)) {
            (Some(k), _) => Some((k, b)),
            (_, Some(k)) => Some((k, a)),
            _ => None,
        };
        if let Some((k, x)) = constant {
            let settled = match least_factor_not_tiny(k) {
                Some(least) => {
                    let bits = self.b.bitcast(u32_ty, x);
                    let magnitude = self.b.const_u32(0x7fff_ffff);
                    let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, magnitude]);
                    let least = self.b.const_u32(least);
                    let tiny = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[m, least]);
                    self.zero_where(tiny, u)
                }
                None => u,
            };
            let scope = self.flush_scope(self.b.current_label());
            self.flushed_f32.insert((scope, settled), settled);
            return settled;
        }
        let _tally = super::op_tally::helper("settle");
        // The magnitudes by their bits: `FAbs` of a NaN is the host's.
        let magnitude = self.b.const_u32(0x7fff_ffff);
        let [abs_a, abs_b] = [a, b].map(|x| {
            let bits = self.b.bitcast(u32_ty, x);
            let bits = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, magnitude]);
            self.b.bitcast(f32_ty, bits)
        });
        let neg_min = self.b.const_f32(-f32::MIN_POSITIVE);
        let below = self.b.glsl(f32_ty, GLSL_FMA, &[abs_a, abs_b, neg_min]);
        // Its sign alone: where the difference is a denormal, its mantissa is the host's.
        let below = self.b.bitcast(u32_ty, below);
        let sign = self.b.const_u32(0x8000_0000);
        let negative = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[below, sign]);
        let zero = self.b.const_u32(0);
        let negative = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[negative, zero]);
        // A NaN or infinite product is kept: its exponent alone, which a denormal's keeps too.
        let exponent = self.b.const_u32(0x7f80_0000);
        let top = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, exponent]);
        let finite = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[top, exponent]);
        let tiny = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[finite, negative]);
        let settled = self.zero_where(tiny, u);
        let scope = self.flush_scope(self.b.current_label());
        self.flushed_f32.insert((scope, settled), settled);
        settled
    }

    fn write_mad_f32(&mut self, v: &Valu, [a, b, c]: [u32; 3]) {
        let f32_ty = self.b.ty_f32();
        let prod = self.b.emit_res(OP_F_MUL, f32_ty, &[a, b]);
        let prod = self.settle_product(a, b, prod);
        let r = self.b.emit_res(OP_F_ADD, f32_ty, &[prod, c]);
        // the settled product is a float like any other, so the sum's bound holds
        if self.flush_f32 && self.keeps_sums_normal(c) {
            let bits = self.proven_flushed_bits(r);
            self.write_f32_bits(v, r, Some(bits));
        } else {
            self.write_valu_dst_f32_flushed(v, r);
        }
    }

    /// The destination register of a fused write that can wait for its group's one decision: a
    /// plain unmasked 32-bit register write with no output modifier, clamp, SDWA or watcher.
    fn groupable_fused(&mut self, v: &Valu) -> Option<u8> {
        let Some(Operand::Vector { reg, dwords: 1 }) = v.dst else {
            return None;
        };
        let plain = self.fused_grouping
            && !(self.w64.active() && self.w64.coop.is_some())
            && v.omod == 0
            && !v.clamp
            && v.sdwa.is_none_or(|s| s.dst_sel == 6)
            && self.lane_gate.is_none()
            && self.vgpr_array_var.is_none()
            && !self.is_shared_vgpr(reg)
            && (!self.cfg.modifies_exec || self.exec_all || self.vgpr_is_unmasked(reg));
        plain.then_some(reg)
    }

    /// Whether `fields` touches a register the open group still owes its decision to, or is not a
    /// plain vector instruction: then the group closes before it.
    pub(super) fn fused_group_must_close(&self, name: &str, fields: &crate::gfx10::Fields) -> bool {
        let crate::gfx10::Fields::Valu(v) = fields else {
            return true;
        };
        if name.starts_with("v_movrel")
            || name.starts_with("v_swaprel")
            || (self.w64_hoist.is_some()
                && (super::wave64::is_ballot_producer(name)
                    || matches!(name, "v_readfirstlane_b32" | "v_readlane_b32")))
        {
            return true;
        }
        let touches = |op: &Operand| match *op {
            Operand::Vector { reg, dwords } => {
                (0..dwords.max(1)).any(|k| self.fused_group.iter().any(|p| p.reg == reg.saturating_add(k)))
            }
            _ => false,
        };
        v.src.iter().any(touches) || v.dst.as_ref().is_some_and(touches)
    }

    /// One branch for the whole open group: the decision runs only where some member is ±FLT_MIN.
    pub(super) fn close_fused_group(&mut self) {
        if self.fused_group.is_empty() {
            return;
        }
        let group = std::mem::take(&mut self.fused_group);
        let Some(any) = self.fused_any.take() else {
            return;
        };
        let _tally = super::op_tally::structure(super::op_tally::OUTSIDE, "fused group");
        let u32_ty = self.b.ty_u32();
        let f = self.fused_tiny_fn();
        let before = self.b.current_label();
        let (exact, done) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(done);
        self.b.branch_cond(any, exact, done);
        self.b.label(exact);
        let settled: Vec<u32> = group
            .iter()
            .map(|p| {
                let [a, b, c] = p.abc;
                let s = self.b.func_call(u32_ty, f, &[a, b, c, p.u]);
                self.b.select(u32_ty, p.at_min, s, p.u)
            })
            .collect();
        self.b.branch(done);
        self.b.label(done);
        let scope = self.flush_scope(before);
        self.flush_alias.insert(done, scope);
        // Every phi comes before the first write: a write is an `OpStore` where registers are stored at
        // once, and a phi may not follow one.
        let phis: Vec<u32> = group
            .iter()
            .zip(settled)
            .map(|(p, s)| self.b.phi(u32_ty, &[(p.u, before), (s, exact)]))
            .collect();
        for (p, v) in group.iter().zip(phis) {
            self.flushed_f32.insert((scope, v), v);
            // The site wrote every lane: so does its settled value, whatever exec is by now.
            self.write_vgpr_raw(p.reg, v);
        }
    }

    /// True when `±FLT_MIN` settlement may be skipped at `self.at`. `omod = 3` (halving)
    /// canonicalizes `-0.0` to `+0.0`, whereas `-FLT_MIN * 0.5` flushes to `-0.0`, so halving
    /// additionally requires all reachable consumers to be indifferent to zero sign.
    fn can_skip_settle(&self, omod: u8) -> bool {
        let at = self.at as usize;
        self.fp_clean.dst_no_flt_min(at)
            && (omod == 0 || (omod == 3 && self.fp_clean.dst_no_zero_sign(at)))
    }

    /// A fused sum's flushed bits, and where it needs the FLT_MIN decision, whether it is ±FLT_MIN.
    fn fused_unsettled(&mut self, ops: [u32; 3], r: u32, omod: u8) -> (u32, Option<u32>) {
        let [a, b, c] = ops;
        // With |c| >= 2^-76, a sum below 2^-77 has |a*b| > 2^-77, whose lowest bit (48
        // significant bits at most) is 2^-124 or coarser, as c's is: the exact sum is a multiple of
        // 2^-124, so a zero or 2^-124 and above. It is never a denormal and never within 2^-150 of
        // FLT_MIN: it needs neither the flush nor the decision.
        let addend_exponent = self.b.const_f32_val(c).map(|k| (k >> 23) & 0xff);
        if addend_exponent.is_some_and(|e| e >= 127 - 76) {
            return (self.proven_flushed_bits(r), None);
        }
        let u32_ty = self.b.ty_u32();
        // When every reachable consumer is indifferent to ±FLT_MIN vs ±0.0, skip fused_tiny completely.
        if self.can_skip_settle(omod) {
            let u = self.b.bitcast(u32_ty, r);
            return (self.flush_f32_dst_bits(u), None);
        }
        // When a or b is a constant exact integer (or 0 / Inf / NaN), `a * b` lies on the exact
        // `2^-149` grid (or is 0/Inf/NaN), so `a * b + c` can never round `< FLT_MIN` to `FLT_MIN`.
        if self.b.const_f32_val(a).is_some_and(super::fp_clean::is_exact_grid_f32_factor)
            || self.b.const_f32_val(b).is_some_and(super::fp_clean::is_exact_grid_f32_factor)
        {
            let u = self.b.bitcast(u32_ty, r);
            return (self.flush_f32_dst_bits(u), None);
        }
        // When c == ±0.0, exact `a * b + c == a * b`; settle branchlessly with `settle_product_bits`
        // (zero extra blocks, zero `OpPhi`, zero `fused_tiny` call).
        if self.b.const_f32_val(c).is_some_and(|k| (k & 0x7fff_ffff) == 0) {
            return (self.settle_product_bits(a, b, r), None);
        }
        let u = self.b.bitcast(u32_ty, r);
        let u = self.flush_f32_dst_bits(u);
        let _tally = super::op_tally::helper("settle");
        let bool_ty = self.b.ty_bool();
        let magnitude = self.b.const_u32(0x7fff_ffff);
        let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, magnitude]);
        let min = self.b.const_u32(0x0080_0000);
        (u, Some(self.b.emit_res(OP_I_EQUAL, bool_ty, &[m, min])))
    }

    fn settle_fused(&mut self, ops: [u32; 3], r: u32, omod: u8) -> u32 {
        let [a, b, c] = ops;
        let u32_ty = self.b.ty_u32();
        let (u, at_min) = self.fused_unsettled(ops, r, omod);
        let Some(at_min) = at_min else {
            return u;
        };
        let _tally = super::op_tally::helper("settle");
        let f = self.fused_tiny_fn();
        let before = self.b.current_label();
        let (exact, done) = (self.b.alloc_id(), self.b.alloc_id());
        self.b.selection_merge(done);
        self.b.branch_cond(at_min, exact, done);
        self.b.label(exact);
        let s = self.b.func_call(u32_ty, f, &[a, b, c, u]);
        self.b.branch(done);
        self.b.label(done);
        let settled = self.b.phi(u32_ty, &[(u, before), (s, exact)]);
        let scope = self.flush_scope(before);
        self.flush_alias.insert(done, scope);
        self.flushed_f32.insert((scope, settled), settled);
        settled
    }

    /// Callers use the result only when the flushed fused sum `u` is ±FLT_MIN.
    /// Return zero with u's sign if the interpreter rounds the magnitude below FLT_MIN,
    /// otherwise return u. On NVIDIA, scaling by 2^128 moves FLT_MIN to 4.0 and the
    /// 53-bit tie threshold from 2^-180 to 2^-52 so the decision needs only normal f32s.
    fn fused_tiny_fn(&mut self) -> u32 {
        if let Some(f) = self.fused_tiny_fn {
            return f;
        }
        if !self.opts.target.nvidia_shapes {
            return self.fused_tiny_fn_u64();
        }
        let (u32_ty, f32_ty, bool_ty) = (
            self.b.ty_u32(),
            self.b.ty_f32(),
            self.b.ty_bool(),
        );
        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function(
            "fused_tiny",
            u32_ty,
            &[f32_ty, f32_ty, f32_ty, u32_ty],
            FUNC_CONTROL_NONE,
        );
        let u = p[3];
        let sign_mask = self.b.const_u32(0x8000_0000);
        let flt_min = self.b.const_u32(0x0080_0000);
        let usign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, sign_mask]);
        // Flip the sum's sign when u is negative so the threshold is always +4.0.
        let [a_adj, c_adj] = [p[0], p[2]].map(|x| {
            let bits = self.b.bitcast(u32_ty, x);
            self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[bits, usign])
        });

        // At ±FLT_MIN a zero factor leaves c unchanged, even for legacy 0 * Inf or 0 * NaN.
        let fzero = self.b.const_f32(0.0);
        let [an, bn] = [p[0], p[1]].map(|x| self.b.emit_res(OP_F_ORD_NOT_EQUAL, bool_ty, &[x, fzero]));
        let ok = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[an, bn]);

        // Only ±FLT_MIN results use this decision, even in a group. By the grid bound in
        // fused_unsettled, |c| < 2^-76, so |a*b| < 2^-75. With both factors nonzero,
        // input flushing gives |a|, |b| >= 2^-126, so both are below 2^51 in magnitude.
        // Scaling each by 2^64 and c twice by 2^64 is therefore exact.
        let scale = self.b.const_f32(f32::from_bits(191 << 23));
        let a = self.b.bitcast(f32_ty, a_adj);
        let c = self.b.bitcast(f32_ty, c_adj);
        let [a_s, b_s, c1] = [a, p[1], c].map(|x| self.b.emit_res(OP_F_MUL, f32_ty, &[x, scale]));
        let c_s = self.b.emit_res(OP_F_MUL, f32_ty, &[c1, scale]);

        // FastTwoSum(c_s, -4.0) is exact because |c_s| >= 4.0 whenever c_s != 0. The interpreter
        // rounds the exact sum to 53-bit double first, so values in [4.0 - 2^-52, 4.0] round to
        // +4.0 (even LSB) and are not tiny. When c_adj == +FLT_MIN (c_s == +4.0), pass +2^-52
        // into the FMA and compare < 0 so products within 2^-99 of -2^-52 do not lose precision;
        // for all other c_s, |a_s * b_s| >= 2^-22 so its 48-bit LSB is >= 2^-69 and d1 is exact
        // around -2^-52, making d < -2^-52 exact.
        let four = self.b.const_f32(4.0);
        let half_ulp53 = self.b.const_f32(f32::from_bits(0x2580_0000));
        let neg_half_ulp53 = self.b.const_f32(f32::from_bits(0xa580_0000));
        let c_is_four = self.b.emit_res(OP_I_EQUAL, bool_ty, &[c_adj, flt_min]);
        let s_sub = self.b.emit_res(OP_F_SUB, f32_ty, &[c_s, four]);
        let t_sub = self.b.emit_res(OP_F_SUB, f32_ty, &[c_s, s_sub]);
        let err_sub = self.b.emit_res(OP_F_SUB, f32_ty, &[t_sub, four]);
        let s = self.b.select(f32_ty, c_is_four, half_ulp53, s_sub);
        let err = self.b.select(f32_ty, c_is_four, fzero, err_sub);
        let thresh = self.b.select(f32_ty, c_is_four, fzero, neg_half_ulp53);
        let d1 = self.b.glsl(f32_ty, GLSL_FMA, &[a_s, b_s, s]);
        let d = self.b.emit_res(OP_F_ADD, f32_ty, &[d1, err]);
        let neg = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[d, thresh]);
        // Select over `false` instead of `OpLogicalAnd` so any overflow/NotInf poison in the
        // dead scaled-FMA arm when `!ok` (e.g. a zero factor paired with 2^127) is discarded.
        let c_false = self.b.const_bool(false);
        let tiny = self.b.select(bool_ty, ok, neg, c_false);
        let settled = self.b.select(u32_ty, tiny, usign, u);
        self.b.ret_val(settled);
        let f = self.b.end_helper_function(state);
        self.b.name(f, "fused_tiny");
        self.invalidate_cache();
        self.cache = saved_cache;
        self.fused_tiny_fn = Some(f);
        f
    }

    /// Integer fallback for non-NVIDIA software-flush targets where GLSL `Fma` is not guaranteed
    /// to round once.
    fn fused_tiny_fn_u64(&mut self) -> u32 {
        let (u32_ty, u64_ty, f32_ty, bool_ty) = (
            self.b.ty_u32(),
            self.b.ty_u64(),
            self.b.ty_f32(),
            self.b.ty_bool(),
        );
        let saved_cache = std::mem::take(&mut self.cache);
        let (state, p) = self.b.begin_helper_function(
            "fused_tiny",
            u32_ty,
            &[f32_ty, f32_ty, f32_ty, u32_ty],
            FUNC_CONTROL_NONE,
        );
        let [a, b, c] = [p[0], p[1], p[2]].map(|x| self.b.bitcast(u32_ty, x));
        let u = p[3];
        let [c23, c255, mantissa, hidden, one, zero] =
            [23, 0xff, 0x007f_ffff, 0x0080_0000, 1, 0].map(|k| self.b.const_u32(k));
        // Each factor's significand and exponent. The sources are flushed, so a zero exponent is a
        // zero factor: q is 0 and the sum is never tiny.
        let [(ea, ma), (eb, mb)] = [a, b].map(|x| {
            let e = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[x, c23]);
            let e = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[e, c255]);
            let normal = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[e, zero]);
            let lead = self.b.select(u32_ty, normal, hidden, zero);
            let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x, mantissa]);
            let m = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[m, lead]);
            (e, m)
        });
        // In units of 2^-149, the grid c and FLT_MIN lie on, |a * b| is q / 2^f: the sum is within
        // half a unit of FLT_MIN (u is), so only the fraction F of |a * b| below the grid decides.
        // The interpreter rounds the exact sum to 53 bits first: within 2^-31 units of FLT_MIN it
        // is FLT_MIN, not tiny.
        let [ma, mb] = [ma, mb].map(|m| self.b.emit_res(OP_U_CONVERT, u64_ty, &[m]));
        let q = self.b.emit_res(OP_I_MUL, u64_ty, &[ma, mb]);
        let c151 = self.b.const_u32(151);
        let f = self.b.emit_res(OP_I_SUB, u32_ty, &[c151, ea]);
        let f = self.b.emit_res(OP_I_SUB, u32_ty, &[f, eb]);
        let fractional = self.b.emit_res(OP_S_GREATER_THAN, bool_ty, &[f, zero]);
        let [c31, c63] = [31, 63].map(|k| self.b.const_u32(k));
        let fc = self.b.glsl(u32_ty, GLSL_S_CLAMP, &[f, one, c63]);
        let t = self.b.emit_res(OP_I_SUB, u32_ty, &[f, c31]);
        let fine = self.b.emit_res(OP_S_GREATER_THAN, bool_ty, &[t, zero]);
        let tc = self.b.glsl(u32_ty, GLSL_S_CLAMP, &[t, zero, c63]);
        let [fc, tc] = [fc, tc].map(|k| self.b.emit_res(OP_U_CONVERT, u64_ty, &[k]));
        let [one64, zero64] = [1, 0].map(|k| self.b.const_u64(k));
        let unit = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[one64, fc]);
        let half = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[unit, one64]);
        let below = self.b.emit_res(OP_I_SUB, u64_ty, &[unit, one64]);
        let r = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[q, below]);
        // 2^-31 units of F, 0 where F's grid is coarser.
        let step = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u64_ty, &[one64, tc]);
        let step = self.b.select(u64_ty, fine, step, zero64);
        let past_step = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[step, r]);
        let over = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[half, r]);
        let under = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[r, half]);
        let tie = self.b.emit_res(OP_I_EQUAL, bool_ty, &[r, half]);
        // Where a * b and u differ in sign, a fraction short of the grid is tiny; where they agree,
        // one past half a unit. The second needs no 2^-31 margin: a fraction that fine means
        // |a * b| < 2^-133, and with c flushed, |c| >= FLT_MIN or c = 0, such a sum rounds to the
        // sign of a * b only at FLT_MIN + |a * b|, short of half a unit.
        let signs = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[a, b]);
        let signs = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[signs, u]);
        let flip = self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[signs, zero]);
        let short = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[under, past_step]);
        let off_tie = self.b.select(bool_ty, flip, short, over);
        // At half a unit the sum's integer part decides: the parities of |a * b|'s and of c's.
        let whole = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u64_ty, &[q, fc]);
        let whole = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[whole, one64]);
        let whole = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[whole, zero64]);
        let ec = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[c, c23]);
        let ec = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[ec, c255]);
        let on_grid = self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[ec, one]);
        let last = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[c, one]);
        let last = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[last, zero]);
        let last = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[on_grid, last]);
        let odd = self.b.emit_res(OP_LOGICAL_NOT_EQUAL, bool_ty, &[whole, last]);
        let tie_tiny = self.b.emit_res(OP_LOGICAL_NOT_EQUAL, bool_ty, &[odd, flip]);
        let tie_tiny = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[tie, tie_tiny]);
        let tiny = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[tie_tiny, off_tie]);
        let tiny = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[tiny, fractional]);
        let settled = self.zero_where(tiny, u);
        self.b.ret_val(settled);
        let f = self.b.end_helper_function(state);
        self.b.name(f, "fused_tiny");
        self.invalidate_cache();
        self.cache = saved_cache;
        self.fused_tiny_fn = Some(f);
        f
    }

    fn zero_where(&mut self, tiny: u32, u: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let sign = self.b.const_u32(0x8000_0000);
        let zero = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, sign]);
        self.b.select(u32_ty, tiny, zero, u)
    }

    fn write_fused_f32(&mut self, v: &Valu, ops: [u32; 3], r: u32) {
        if self.flush_f32 {
            let u = self.fused_bits(v, ops, r, v.omod);
            self.write_f32_bits(v, r, Some(u));
        } else {
            self.write_valu_dst_f32_flushed(v, r);
        }
    }

    /// The bits a flushed fused result `r` of `ops` is written as: unsettled where its write joins
    /// the open group, which owes it the decision, else settled here.
    fn fused_bits(&mut self, v: &Valu, ops: [u32; 3], r: u32, omod: u8) -> u32 {
        let Some(reg) = self.groupable_fused(v) else {
            return self.settle_fused(ops, r, omod);
        };
        let (u, at_min) = self.fused_unsettled(ops, r, omod);
        if let Some(at_min) = at_min {
            let bool_ty = self.b.ty_bool();
            self.fused_any = Some(match self.fused_any {
                Some(any) => self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[any, at_min]),
                None => at_min,
            });
            self.fused_group.push(PendingFused { reg, abc: ops, u, at_min });
        }
        u
    }

    fn legacy_fma_f32(&mut self, a: u32, b: u32, c: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let bool_ty = self.b.ty_bool();
        let zero = self.b.const_f32(0.0);
        let a_zero = self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[a, zero]);
        let b_zero = self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[b, zero]);
        let either_zero = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[a_zero, b_zero]);
        let sum = self.b.glsl(f32_ty, GLSL_FMA, &[a, b, c]);
        // A zero factor forces the product to positive zero, even with infinity or NaN.
        let zero_sum = self.b.emit_res(OP_F_ADD, f32_ty, &[zero, c]);
        self.b.select(f32_ty, either_zero, zero_sum, sum)
    }

    fn mixed_fma_f32(&mut self, ops: [u32; 3], clamp: bool) -> u32 {
        let ty = self.b.ty_f32();
        let value = self.b.glsl(ty, GLSL_FMA, &ops);
        if clamp {
            let zero = self.b.const_f32(0.0);
            let one = self.b.const_f32(1.0);
            self.b.glsl(ty, GLSL_N_CLAMP, &[value, zero, one])
        } else {
            value
        }
    }

    fn mixed_fma_f16(&mut self, ops: [u32; 3], clamp: bool) -> u32 {
        use super::rounding::Rounds;
        let ext = self.b.import_ext(RADV_ALU_EXT_NAME);
        let f16_ty = self.b.ty_f16();
        let op = RADV_ALU_MIX_F16 + if clamp { 2 } else { 0 };
        match self.half_rounds() {
            Rounds::Host | Rounds::NearestSub => self.b.ext_inst(f16_ty, ext, op, &ops),
            Rounds::TowardZero => self.b.ext_inst(f16_ty, ext, op + 1, &ops),
            Rounds::ByVariable => {
                let near = self.b.ext_inst(f16_ty, ext, op, &ops);
                let rtz = self.b.ext_inst(f16_ty, ext, op + 1, &ops);
                let var = self.round_half_var();
                let u32_ty = self.b.ty_u32();
                let mode = self.b.load(u32_ty, var);
                let three = self.b.const_u32(3);
                let bool_ty = self.b.ty_bool();
                let zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[mode, three]);
                self.b.select(f16_ty, zero, rtz, near)
            }
        }
    }

    fn lower_vdot(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), SpirvError> {
        let u32_ty = self.b.ty_u32();
        let f32_ty = self.b.ty_f32();
        let f16_ty = self.b.ty_f16();
        let acc = if name.contains("dot4c") || name.contains("dot2c") || name.contains("dot8c") {
            match v.dst {
                Some(Operand::Vector { reg, .. }) => self.read_vgpr(reg),
                _ => self.b.const_u32(0),
            }
        } else {
            self.read_op_u32(&v.src[2])
        };

        let integer = match name {
            "v_dot4_i32_i8" | "v_dot4c_i32_i8" => Some((8, true)),
            "v_dot4_u32_u8" | "v_dot4c_u32_u8" => Some((8, false)),
            "v_dot2_i32_i16" | "v_dot2c_i32_i16" => Some((16, true)),
            "v_dot2_u32_u16" | "v_dot2c_u32_u16" => Some((16, false)),
            "v_dot8_i32_i4" | "v_dot8c_i32_i4" => Some((4, true)),
            "v_dot8_u32_u4" | "v_dot8c_u32_u4" => Some((4, false)),
            _ => None,
        };
        let res = match (name, integer) {
            (_, Some((bits, signed))) => {
                let a = self.read_op_u32(&v.src[0]);
                let b = self.read_op_u32(&v.src[1]);
                let ext_op = if signed {
                    OP_BITFIELD_S_EXTRACT
                } else {
                    OP_BITFIELD_U_EXTRACT
                };
                let width = self.b.const_u32(bits);
                let mut products = self.b.const_u32(0);
                for i in 0..32 / bits {
                    let sh = self.b.const_u32(i * bits);
                    let ba = self.b.emit_res(ext_op, u32_ty, &[a, sh, width]);
                    let bb = self.b.emit_res(ext_op, u32_ty, &[b, sh, width]);
                    let p = self.b.emit_res(OP_I_MUL, u32_ty, &[ba, bb]);
                    products = self.b.emit_res(OP_I_ADD, u32_ty, &[products, p]);
                }
                let sum = self.b.emit_res(OP_I_ADD, u32_ty, &[acc, products]);
                if v.clamp && bits == 8 {
                    let bool_ty = self.b.ty_bool();
                    let zero = self.b.const_u32(0);
                    let (over, limit) = if signed {
                        let x = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[acc, sum]);
                        let y = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[products, sum]);
                        let both = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[x, y]);
                        let over = self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[both, zero]);
                        let negative = self.b.emit_res(OP_S_LESS_THAN, bool_ty, &[acc, zero]);
                        let min = self.b.const_u32(0x8000_0000);
                        let max = self.b.const_u32(0x7fff_ffff);
                        (over, self.b.select(u32_ty, negative, min, max))
                    } else {
                        let over = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[sum, acc]);
                        (over, self.b.const_u32(u32::MAX))
                    };
                    self.b.select(u32_ty, over, limit, sum)
                } else {
                    sum
                }
            }
            ("v_dot2_f32_f16" | "v_dot2c_f32_f16", _) => {
                let natural;
                let v = if inst.encoding == Encoding::Vop3p {
                    v
                } else {
                    natural = Valu { opsel: 0, opsel_hi: 0b111, ..v.clone() };
                    &natural
                };
                let sources = [self.read_vop3p_pair_u16(v, 0, true), self.read_vop3p_pair_u16(v, 1, true)];
                let acc = if self.flush_f32
                    && !self.fp_clean.src_is_clean(
                        self.at as usize,
                        if name == "v_dot2c_f32_f16" { 3 } else { 2 },
                    )
                {
                    self.flush_f32_input(acc)
                } else {
                    acc
                };
                let mut sum = self.b.bitcast(f32_ty, acc);
                if v.neg & 4 != 0 {
                    sum = self.b.emit_res(OP_F_NEGATE, f32_ty, &[sum]);
                }
                let terms = [(sources[0].0, sources[1].0, v.neg), (sources[0].1, sources[1].1, v.neg_hi)];
                for (ha_u, hb_u, neg) in terms {
                    let mut factors = [ha_u, hb_u];
                    for (k, factor) in factors.iter_mut().enumerate() {
                        let half = self.b.bitcast(f16_ty, *factor);
                        let mut wide = self.b.emit_res(OP_F_CONVERT, f32_ty, &[half]);
                        if neg >> k & 1 != 0 {
                            wide = self.b.emit_res(OP_F_NEGATE, f32_ty, &[wide]);
                        }
                        *factor = wide;
                    }
                    sum = self.b.glsl(f32_ty, GLSL_FMA, &[factors[0], factors[1], sum]);
                }
                if v.clamp {
                    let zero = self.b.const_f32(0.0);
                    let one = self.b.const_f32(1.0);
                    sum = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[sum, zero, one]);
                }
                let sum = self.b.bitcast(u32_ty, sum);
                if self.flush_f32 { self.flush_f32_bits(sum) } else { sum }
            }
            _ => {
                return Err(SpirvError::UnsupportedOpcode {
                    offset: inst.offset,
                    opcode: name.to_string(),
                });
            }
        };

        if let Some(Operand::Vector { reg, .. }) = v.dst {
            self.write_vgpr(reg, res);
        }
        Ok(())
    }

    fn read_lane_mask_bit(&mut self, op: &Operand) -> u32 {
        match *op {
            Operand::Scalar { code, .. } => {
                let c = code & 0x7F;
                if let Some(&b) = self.lane_bool_cache.get(&c) {
                    return b;
                }
                if self.in_region
                    && (self.w64.active() || self.opts.target.nvidia_shapes || self.ray_lane_predicates && self.exec_all && code <= 106)
                    && let Some(&(pred, 0, _, _)) = self.region_pending.get(&c)
                    && (!self.wave64
                        || matches!(
                            self.region_pending.get(&(c.saturating_add(1) & 0x7F)),
                            Some(&(p2, 1, _, _)) if p2 == pred
                        ))
                {
                    return pred;
                }
                let lo = self.read_sgpr(code);
                let hi = if self.wave64 {
                    self.read_sgpr(code.saturating_add(1))
                } else {
                    self.b.const_u32(0)
                };
                self.lane_bit_from_mask(lo, hi)
            }
            _ => {
                let lo = self.read_op_u32(op);
                let zero = self.b.const_u32(0);
                self.lane_bit_from_mask(lo, zero)
            }
        }
    }

    fn quad_op(&mut self, op: u32, val: u32, k: u32) -> u32 {
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_QUAD);
        let u32_ty = self.b.ty_u32();
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let k = self.b.const_u32(k);
        self.b.emit_res(op, u32_ty, &[scope, val, k])
    }

    fn shuffle_xor(&mut self, val: u32, mask: u32) -> u32 {
        self.b.add_capability(CAP_GROUP_NON_UNIFORM_SHUFFLE);
        let u32_ty = self.b.ty_u32();
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let m = self.b.const_u32(mask);
        self.b
            .emit_res(OP_GROUP_NON_UNIFORM_SHUFFLE_XOR, u32_ty, &[scope, val, m])
    }

    fn quad_perm(&mut self, val: u32, sel: [u32; 4]) -> Option<u32> {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let lane_bit = |ctx: &mut Self, bit: u32| {
            let lane = ctx.hw_subgroup_local_id();
            let m = ctx.b.const_u32(bit);
            let zero = ctx.b.const_u32(0);
            let and = ctx.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, m]);
            ctx.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[and, zero])
        };
        Some(match sel {
            [0, 1, 2, 3] => val,
            [k, k2, k3, k4] if k == k2 && k == k3 && k == k4 => {
                self.quad_op(OP_GROUP_NON_UNIFORM_QUAD_BROADCAST, val, k)
            }
            [1, 0, 3, 2] => self.quad_op(OP_GROUP_NON_UNIFORM_QUAD_SWAP, val, 0),
            [2, 3, 0, 1] => self.quad_op(OP_GROUP_NON_UNIFORM_QUAD_SWAP, val, 1),
            [3, 2, 1, 0] => self.quad_op(OP_GROUP_NON_UNIFORM_QUAD_SWAP, val, 2),
            [0, 0, 2, 2] | [1, 1, 3, 3] => {
                let swapped = self.quad_op(OP_GROUP_NON_UNIFORM_QUAD_SWAP, val, 0);
                let odd = lane_bit(self, 1);
                if sel[0] == 0 {
                    self.b.select(u32_ty, odd, swapped, val)
                } else {
                    self.b.select(u32_ty, odd, val, swapped)
                }
            }
            [0, 1, 0, 1] | [2, 3, 2, 3] => {
                let swapped = self.quad_op(OP_GROUP_NON_UNIFORM_QUAD_SWAP, val, 1);
                let high = lane_bit(self, 2);
                if sel[0] == 0 {
                    self.b.select(u32_ty, high, swapped, val)
                } else {
                    self.b.select(u32_ty, high, val, swapped)
                }
            }
            _ => return None,
        })
    }

    fn dpp_permute(&mut self, val: u32, dpp: Dpp) -> u32 {
        let u32_ty = self.b.ty_u32();
        let scope = self.b.const_u32(SCOPE_SUBGROUP);
        let shuffle = |ctx: &mut Self, target: u32| {
            ctx.b.add_capability(CAP_GROUP_NON_UNIFORM_SHUFFLE);
            ctx.b
                .emit_res(OP_GROUP_NON_UNIFORM_SHUFFLE, u32_ty, &[scope, val, target])
        };
        match dpp {
            Dpp::Row { ctrl, .. } if ctrl < 0x100 => {
                let sel = |k: u32| u32::from(ctrl) >> (2 * k) & 3;
                let pattern = [sel(0), sel(1), sel(2), sel(3)];
                if let Some(v) = self.quad_perm(val, pattern) {
                    return v;
                }
                let lane = self.hw_subgroup_local_id();
                let c3 = self.b.const_u32(3);
                let quad = self.b.const_u32(!3);
                let base = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, quad]);
                let in_quad = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c3]);
                let c1 = self.b.const_u32(1);
                let sh = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[in_quad, c1]);
                let perm = self.b.const_u32(u32::from(ctrl));
                let pick = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[perm, sh]);
                let pick = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[pick, c3]);
                let target = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[base, pick]);
                shuffle(self, target)
            }
            Dpp::Row { ctrl: 0x140, .. } => self.shuffle_xor(val, 15),
            Dpp::Row { ctrl: 0x141, .. } => self.shuffle_xor(val, 7),
            Dpp::Row { ctrl: c @ 0x160..=0x16F, .. } => self.shuffle_xor(val, u32::from(c & 15)),
            Dpp::Row { ctrl: c @ 0x150..=0x15F, .. } => {
                let lane = self.hw_subgroup_local_id();
                let row_mask = self.b.const_u32(!15);
                let row = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, row_mask]);
                let k = self.b.const_u32(u32::from(c & 15));
                let target = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[row, k]);
                shuffle(self, target)
            }
            Dpp::Row { ctrl, .. } => {
                let lane = self.hw_subgroup_local_id();
                let row_mask = self.b.const_u32(!15);
                let row = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, row_mask]);
                let c15 = self.b.const_u32(15);
                let target = match ctrl {
                    0x101..=0x10F => {
                        let n = self.b.const_u32(u32::from(ctrl & 15));
                        self.b.emit_res(OP_I_ADD, u32_ty, &[lane, n])
                    }
                    0x111..=0x11F => {
                        let n = self.b.const_u32(u32::from(ctrl & 15));
                        self.b.emit_res(OP_I_SUB, u32_ty, &[lane, n])
                    }
                    0x121..=0x12F => {
                        let n = self.b.const_u32(16 - u32::from(ctrl & 15));
                        let sum = self.b.emit_res(OP_I_ADD, u32_ty, &[lane, n]);
                        let in_row = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[sum, c15]);
                        self.b.emit_res(OP_BITWISE_OR, u32_ty, &[row, in_row])
                    }
                    _ => lane,
                };
                let last = self
                    .b
                    .const_u32(if self.wave64 && !self.w64.active() { 63 } else { 31 });
                let target = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[target, last]);
                shuffle(self, target)
            }
            Dpp::Lanes { sel, .. } => {
                let lane = self.hw_subgroup_local_id();
                let c7 = self.b.const_u32(7);
                let c3 = self.b.const_u32(3);
                let grp_mask = self.b.const_u32(!7);
                let grp = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, grp_mask]);
                let in_grp = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c7]);
                let sh = self.b.emit_res(OP_I_MUL, u32_ty, &[in_grp, c3]);
                let sel_c = self.b.const_u32(sel);
                let picked = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[sel_c, sh]);
                let picked = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[picked, c7]);
                let target = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[grp, picked]);
                shuffle(self, target)
            }
        }
    }

    fn apply_dpp(&mut self, val: u32, dpp: Dpp) -> u32 {
        self.b.add_capability(CAP_GROUP_NON_UNIFORM);
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let value = self.dpp_permute(val, dpp);
        let (fi, bound_ctrl, row_mask, bank_mask, ctrl) = match dpp {
            Dpp::Row {
                ctrl,
                row_mask,
                bank_mask,
                bound_ctrl,
                fi,
            } => (fi, bound_ctrl, row_mask, bank_mask, Some(ctrl)),
            Dpp::Lanes { fi, .. } => (fi, true, 0xf, 0xf, None),
        };
        let lane = self.subgroup_local_id();
        let c15 = self.b.const_u32(15);
        let in_row = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[lane, c15]);
        let mut valid: Option<u32> = match ctrl {
            Some(c @ 0x101..=0x10F) => {
                let limit = self.b.const_u32(15 - u32::from(c & 15));
                Some(self.b.emit_res(OP_U_LESS_THAN_EQUAL, bool_ty, &[in_row, limit]))
            }
            Some(c @ 0x111..=0x11F) => {
                let n = self.b.const_u32(u32::from(c & 15));
                Some(self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[in_row, n]))
            }
            _ => None,
        };
        if !fi && self.cfg.modifies_exec && !self.exec_all {
            let active = self.exec_active();
            let one = self.b.const_u32(1);
            let zero = self.b.const_u32(0);
            let bit = self.b.select(u32_ty, active, one, zero);
            let src_bit = self.dpp_permute(bit, dpp);
            let src_active = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[src_bit, zero]);
            valid = Some(match valid {
                Some(v) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[v, src_active]),
                None => src_active,
            });
        }
        let mut gate: Option<u32> = None;
        let mut out = value;
        if let Some(v) = valid {
            if bound_ctrl {
                let zero = self.b.const_u32(0);
                out = self.b.select(u32_ty, v, value, zero);
            } else {
                gate = Some(v);
            }
        }
        if row_mask != 0xf || bank_mask != 0xf {
            let c4 = self.b.const_u32(4);
            let c2 = self.b.const_u32(2);
            let c3 = self.b.const_u32(3);
            let one = self.b.const_u32(1);
            let zero = self.b.const_u32(0);
            let row = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[lane, c4]);
            let row = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[row, c3]);
            let bank = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[in_row, c2]);
            let rm = self.b.const_u32(u32::from(row_mask));
            let bm = self.b.const_u32(u32::from(bank_mask));
            let r = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[rm, row]);
            let r = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[r, one]);
            let k = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bm, bank]);
            let k = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[k, one]);
            let both = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[r, k]);
            let on = self.b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[both, zero]);
            gate = Some(match gate {
                Some(g) => self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[g, on]),
                None => on,
            });
        }
        self.lane_gate = gate;
        out
    }

    fn apply_sdwa_src(&mut self, val: u32, sdwa: Sdwa, idx: usize) -> u32 {
        if idx >= 2 {
            return val;
        }
        let sel = sdwa.src_sel[idx];
        if sel == 6 {
            return val;
        }
        let u32_ty = self.b.ty_u32();
        let sext = (sdwa.sext >> idx) & 1 != 0;
        let op = if sext {
            OP_BITFIELD_S_EXTRACT
        } else {
            OP_BITFIELD_U_EXTRACT
        };
        let (off, width) = match sel {
            0 => (0, 8),
            1 => (8, 8),
            2 => (16, 8),
            3 => (24, 8),
            4 => (0, 16),
            5 => (16, 16),
            _ => return val,
        };
        let off_c = self.b.const_u32(off);
        let w_c = self.b.const_u32(width);
        self.b.emit_res(op, u32_ty, &[val, off_c, w_c])
    }

    /// Converts `u32` `a` to `f32`; with `Target::split_utof` (NVIDIA 620.85.02) it splits into 16-bit halves (bit-exact, one rounding),
    /// which keeps NVIDIA's compiler from folding an upstream `OpBitFieldSExtract(u32)` into a signed conversion.
    fn cvt_u32_to_f32(&mut self, a: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        if !self.opts.target.split_utof {
            return self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[a]);
        }
        let u32_ty = self.b.ty_u32();
        let c16 = self.b.const_u32(16);
        let mask = self.b.const_u32(0xffff);
        let hi_u = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[a, c16]);
        let lo_u = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, mask]);
        let hi_f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[hi_u]);
        let lo_f = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[lo_u]);
        let scale = self.b.const_f32(65536.0);
        let hi_scaled = self.b.emit_res(OP_F_MUL, f32_ty, &[hi_f, scale]);
        self.b.emit_res(OP_F_ADD, f32_ty, &[hi_scaled, lo_f])
    }

    fn cvt_u32_to_f64(&mut self, a: u32) -> u32 {
        let f64_ty = self.b.ty_f64();
        if !self.opts.target.split_utof {
            return self.b.emit_res(OP_CONVERT_U_TO_F, f64_ty, &[a]);
        }
        let u32_ty = self.b.ty_u32();
        let c16 = self.b.const_u32(16);
        let mask = self.b.const_u32(0xffff);
        let hi_u = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[a, c16]);
        let lo_u = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[a, mask]);
        let hi_f = self.b.emit_res(OP_CONVERT_U_TO_F, f64_ty, &[hi_u]);
        let lo_f = self.b.emit_res(OP_CONVERT_U_TO_F, f64_ty, &[lo_u]);
        let scale = self.b.const_f64_bits(65536.0f64.to_bits());
        let hi_scaled = self.b.emit_res(OP_F_MUL, f64_ty, &[hi_f, scale]);
        self.b.emit_res(OP_F_ADD, f64_ty, &[hi_scaled, lo_f])
    }

    pub(crate) fn read_valu_u32(&mut self, v: &Valu, idx: usize) -> u32 {
        let mut val = self.read_op_u32(&v.src[idx]);
        if idx == 0
            && let Some(dpp) = v.dpp
        {
            val = self.apply_dpp(val, dpp);
        }
        if let Some(sdwa) = v.sdwa {
            val = self.apply_sdwa_src(val, sdwa, idx);
        }
        val
    }

    fn read_valu_signed(&mut self, v: &Valu, idx: usize) -> u32 {
        let u32_ty = self.b.ty_u32();
        let mut val = self.read_valu_u32(v, idx);
        if (v.abs >> idx) & 1 != 0 {
            let rest = self.b.const_u32(0x7fff_ffff);
            val = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[val, rest]);
        }
        if (v.neg >> idx) & 1 != 0 {
            let sign = self.b.const_u32(0x8000_0000);
            val = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[val, sign]);
        }
        val
    }

    fn read_valu_f32(&mut self, v: &Valu, idx: usize) -> u32 {
        let u = self.read_valu_u32(v, idx);
        let u = if self.flush_f32 && !self.fp_clean.src_is_clean(self.at as usize, idx) {
            self.flush_f32_input(u)
        } else {
            u
        };
        self.f32_source(v, idx, u)
    }

    fn f32_source(&mut self, v: &Valu, idx: usize, u: u32) -> u32 {
        if let Some(mut k) = self.b.const_u32_val(u) {
            if (v.abs >> idx) & 1 != 0 {
                k &= 0x7fff_ffff;
            }
            if (v.neg >> idx) & 1 != 0 {
                k ^= 0x8000_0000;
            }
            return self.b.const_f32_bits(k);
        }
        let f32_ty = self.b.ty_f32();
        let mut f = self.b.bitcast(f32_ty, u);
        if (v.abs >> idx) & 1 != 0 {
            f = self.b.glsl(f32_ty, GLSL_F_ABS, &[f]);
        }
        if (v.neg >> idx) & 1 != 0 {
            f = self.b.emit_res(OP_F_NEGATE, f32_ty, &[f]);
        }
        f
    }

    pub(super) fn read_valu_u16(&mut self, v: &Valu, idx: usize) -> u32 {
        let u16_ty = self.b.ty_u16();
        let hi = (v.opsel >> idx) & 1 != 0;
        if idx == 0 && v.dpp.is_some() {
            let full = self.read_valu_u32(v, 0);
            let shifted = if hi {
                let u32_ty = self.b.ty_u32();
                let c16 = self.b.const_u32(16);
                self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[full, c16])
            } else {
                full
            };
            self.b.emit_res(OP_U_CONVERT, u16_ty, &[shifted])
        } else if let Some(sdwa) = v.sdwa {
            let full = if let Operand::Const(c) = v.src[idx]
                && (240..=248).contains(&c)
            {
                let u32_ty = self.b.ty_u32();
                let h = self.read_op_u16(&v.src[idx], false);
                let w = self.b.emit_res(OP_U_CONVERT, u32_ty, &[h]);
                self.apply_sdwa_src(w, sdwa, idx)
            } else {
                self.read_valu_u32(v, idx)
            };
            self.b.emit_res(OP_U_CONVERT, u16_ty, &[full])
        } else {
            self.read_op_u16(&v.src[idx], hi)
        }
    }

    fn read_valu_f16(&mut self, v: &Valu, idx: usize) -> u32 {
        let f16_ty = self.b.ty_f16();
        let u = self.read_valu_u16(v, idx);
        let mut f = self.b.bitcast(f16_ty, u);
        if (v.abs >> idx) & 1 != 0 {
            f = self.b.glsl(f16_ty, GLSL_F_ABS, &[f]);
        }
        if (v.neg >> idx) & 1 != 0 {
            f = self.b.emit_res(OP_F_NEGATE, f16_ty, &[f]);
        }
        f
    }

    fn div_fixup_f64(&mut self, v: &Valu) -> u32 {
        // Classify the raw double words, so the host's floating-point mode
        // cannot discard a signed zero, a subnormal or an operand NaN.
        let (f64_ty, u64_ty, bool_ty) = (self.b.ty_f64(), self.b.ty_u64(), self.b.ty_bool());
        let sign_bit = self.b.const_u64(0x8000_0000_0000_0000);
        let magnitude = self.b.const_u64(0x7fff_ffff_ffff_ffff);
        let inf = self.b.const_u64(0x7ff0_0000_0000_0000);
        let invalid = self.b.const_u64(0xfff8_0000_0000_0000);
        let zero = self.b.const_u64(0);
        let mut abs = [0; 3];
        let mut raw = [0; 3];
        for i in 0..3 {
            let f = self.read_valu_f64(v, i);
            raw[i] = self.b.bitcast(u64_ty, f);
            abs[i] = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[raw[i], magnitude]);
        }
        let [q, den, num] = abs;
        let diff = self.b.emit_res(OP_BITWISE_XOR, u64_ty, &[raw[1], raw[2]]);
        let sign = self.b.emit_res(OP_BITWISE_AND, u64_ty, &[diff, sign_bit]);
        let d_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[den, zero]);
        let n_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[num, zero]);
        let d_inf = self.b.emit_res(OP_I_EQUAL, bool_ty, &[den, inf]);
        let n_inf = self.b.emit_res(OP_I_EQUAL, bool_ty, &[num, inf]);
        let d_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[den, inf]);
        let n_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[num, inf]);
        let both_zero = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[d_zero, n_zero]);
        let both_inf = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[d_inf, n_inf]);
        let indeterminate = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[both_zero, both_inf]);
        let q_special = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[q, inf]);
        let q_inf = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[d_zero, n_inf]);
        let q_inf = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[q_inf, q_special]);
        let q_zero = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[n_zero, d_inf]);
        let abs_q = self.b.select(u64_ty, q_inf, inf, q);
        let abs_q = self.b.select(u64_ty, q_zero, zero, abs_q);
        let with_sign = self.b.emit_res(OP_BITWISE_OR, u64_ty, &[abs_q, sign]);
        let result = self.b.select(u64_ty, indeterminate, invalid, with_sign);
        let result = self.b.select(u64_ty, d_nan, raw[1], result);
        let result = self.b.select(u64_ty, n_nan, raw[2], result);
        self.b.bitcast(f64_ty, result)
    }

    fn read_valu_f64(&mut self, v: &Valu, idx: usize) -> u32 {
        let f64_ty = self.b.ty_f64();
        let mut f = self.read_op_f64(&v.src[idx]);
        if (v.abs >> idx) & 1 != 0 {
            f = self.b.glsl(f64_ty, GLSL_F_ABS, &[f]);
        }
        if (v.neg >> idx) & 1 != 0 {
            f = self.b.emit_res(OP_F_NEGATE, f64_ty, &[f]);
        }
        f
    }

    pub(crate) fn half_result(&mut self, host: impl FnOnce(&mut Self) -> u32, wide: impl FnOnce(&mut Self) -> (u32, Wide)) -> u32 {
        use super::rounding::Rounds;
        match self.half_rounds() {
            Rounds::Host | Rounds::NearestSub => host(self),
            Rounds::TowardZero => {
                let (wide, kind) = wide(self);
                self.half_toward_zero(wide, kind)
            }
            Rounds::ByVariable => {
                let near = host(self);
                let (wide, kind) = wide(self);
                let down = self.half_toward_zero(wide, kind);
                let (u32_ty, f16_ty, bool_ty) = (self.b.ty_u32(), self.b.ty_f16(), self.b.ty_bool());
                let var = self.round_half_var();
                let mode = self.b.load(u32_ty, var);
                let three = self.b.const_u32(3);
                let zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[mode, three]);
                self.b.select(f16_ty, zero, down, near)
            }
        }
    }

    pub(crate) fn half_of_f32(&mut self, x: u32) -> u32 {
        let f16_ty = self.b.ty_f16();
        self.half_result(|l| l.b.emit_res(OP_F_CONVERT, f16_ty, &[x]), |_| (x, Wide::F32))
    }

    fn nearest_half_sub(&mut self, a: u32, b: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let f16_ty = self.b.ty_f16();
        let a = self.b.emit_res(OP_F_CONVERT, f32_ty, &[a]);
        let b = self.b.emit_res(OP_F_CONVERT, f32_ty, &[b]);
        let d = self.b.emit_res(OP_F_SUB, f32_ty, &[a, b]);
        let raw = self.b.bitcast(u32_ty, d);
        let shift = self.b.const_u32(13);
        let one = self.b.const_u32(1);
        let bias = self.b.const_u32(4095);
        let mask = self.b.const_u32(!8191);
        let retained = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[raw, shift]);
        let odd = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[retained, one]);
        let inc = self.b.emit_res(OP_I_ADD, u32_ty, &[bias, odd]);
        let biased = self.b.emit_res(OP_I_ADD, u32_ty, &[raw, inc]);
        let rounded = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[biased, mask]);
        let bool_ty = self.b.ty_bool();
        let mag = self.b.glsl(f32_ty, GLSL_F_ABS, &[d]);
        let end = self.b.const_f32(65520.0);
        let over = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[mag, end]);
        let signmask = self.b.const_u32(0x80000000);
        let inf = self.b.const_u32(0x7f800000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[raw, signmask]);
        let infinity = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, inf]);
        let rounded = self.b.select(u32_ty, over, infinity, rounded);
        let normal = self.b.const_f32(0.000_061_035_156);
        let use_rounded = self.b.emit_res(OP_F_ORD_GREATER_THAN_EQUAL, bool_ty, &[mag, normal]);
        let out = self.b.select(u32_ty, use_rounded, rounded, raw);
        let d = self.b.bitcast(f32_ty, out);
        self.b.emit_res(OP_F_CONVERT, f16_ty, &[d])
    }

    fn half_of_two(&mut self, op: u32, a: u32, b: u32) -> u32 {
        if op == OP_F_SUB && self.half_rounds() == super::rounding::Rounds::NearestSub {
            return self.nearest_half_sub(a, b);
        }

        let f16_ty = self.b.ty_f16();
        self.half_result(
            |l| l.b.emit_res(op, f16_ty, &[a, b]),
            |l| {
                let double = op != OP_F_MUL;
                let ty = if double { l.b.ty_f64() } else { l.b.ty_f32() };
                let a = l.b.emit_res(OP_F_CONVERT, ty, &[a]);
                let b = l.b.emit_res(OP_F_CONVERT, ty, &[b]);
                (l.b.emit_res(op, ty, &[a, b]), if double { Wide::F64 } else { Wide::F32 })
            },
        )
    }

    fn half_fma(&mut self, a: u32, b: u32, c: u32) -> u32 {
        let f16_ty = self.b.ty_f16();
        self.half_result(
            |l| l.b.glsl(f16_ty, GLSL_FMA, &[a, b, c]),
            |l| {
                let f64_ty = l.b.ty_f64();
                let wide = [a, b, c].map(|x| l.b.emit_res(OP_F_CONVERT, f64_ty, &[x]));
                let product = l.b.emit_res(OP_F_MUL, f64_ty, &wide[..2]);
                (l.b.glsl(f64_ty, GLSL_FMA, &wide), Wide::Fused { product, addend: wide[2] })
            },
        )
    }

    fn half_toward_zero(&mut self, wide: u32, kind: Wide) -> u32 {
        let (u32_ty, u16_ty, f16_ty) = (self.b.ty_u32(), self.b.ty_u16(), self.b.ty_f16());
        let bits = if let Wide::Fused { product, addend } = kind {
            let (f64_ty, bool_ty) = (self.b.ty_f64(), self.b.ty_bool());
            let near = self.b.emit_res(OP_F_CONVERT, f16_ty, &[wide]);
            let back = self.b.emit_res(OP_F_CONVERT, f64_ty, &[near]);
            let rest = self.b.emit_res(OP_F_SUB, f64_ty, &[back, addend]);
            let none = self.b.const_f64_bits(0);
            let above = self.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[back, none]);
            let below = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[back, none]);
            let short = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[product, rest]);
            let long = self.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[product, rest]);
            let above = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[above, short]);
            let below = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[below, long]);
            let over = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[above, below]);
            let (one, none) = (self.b.const_u16(1), self.b.const_u16(0));
            let less = self.b.select(u16_ty, over, one, none);
            let bits = self.b.bitcast(u16_ty, near);
            self.b.emit_res(OP_I_SUB, u16_ty, &[bits, less])
        } else if kind == Wide::F64 {
            let (f64_ty, bool_ty) = (self.b.ty_f64(), self.b.ty_bool());
            let near = self.b.emit_res(OP_F_CONVERT, f16_ty, &[wide]);
            let back = self.b.emit_res(OP_F_CONVERT, f64_ty, &[near]);
            let got = self.b.glsl(f64_ty, GLSL_F_ABS, &[back]);
            let from = self.b.glsl(f64_ty, GLSL_F_ABS, &[wide]);
            let over = self.b.emit_res(OP_F_ORD_GREATER_THAN, bool_ty, &[got, from]);
            let (one, none) = (self.b.const_u16(1), self.b.const_u16(0));
            let less = self.b.select(u16_ty, over, one, none);
            let bits = self.b.bitcast(u16_ty, near);
            self.b.emit_res(OP_I_SUB, u16_ty, &[bits, less])
        } else if self.opts.target.pack_half_not_rtz {
            let u32_ty = self.b.ty_u32();
            let bits = self.b.bitcast(u32_ty, wide);
            let down = self.bits_toward_zero(bits);
            self.b.emit_res(OP_U_CONVERT, u16_ty, &[down])
        } else {
            let vec2_ty = self.b.ty_vec2_f32();
            let none = self.b.const_f32(0.0);
            let pair = self.b.composite_construct(vec2_ty, &[wide, none]);
            let down = self.b.glsl(u32_ty, GLSL_PACK_HALF_2X16, &[pair]);
            self.b.emit_res(OP_U_CONVERT, u16_ty, &[down])
        };
        self.b.bitcast(f16_ty, bits)
    }

    /// The half of the f32 `x` rounded toward zero, on its bits: NVIDIA folds `UnpackHalf2x16(PackHalf2x16(x))` to `x`, so a host `PackHalf2x16` cannot be corrected from its own result.
    /// A denormal gives a signed zero, past the largest half the largest half, a NaN a quiet NaN keeping the sign and top ten payload bits (`v_cvt_pkrtz_f16_f32`).
    /// The f32 `f` as a half toward zero, in the low 16 bits of a u32: `PackHalf2x16` where the
    /// host's rounds toward zero (RADV's `v_cvt_pkrtz_f16_f32`), worked out on the bits elsewhere.
    pub(super) fn half_bits_toward_zero(&mut self, f: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        if self.opts.target.pack_half_not_rtz {
            let bits = self.b.bitcast(u32_ty, f);
            self.bits_toward_zero(bits)
        } else {
            let (vec2_ty, zero) = (self.b.ty_vec2_f32(), self.b.const_f32(0.0));
            let pair = self.b.composite_construct(vec2_ty, &[f, zero]);
            self.b.glsl(u32_ty, GLSL_PACK_HALF_2X16, &[pair])
        }
    }

    fn bits_toward_zero(&mut self, bits: u32) -> u32 {
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let (c13, c16, c23) = (self.b.const_u32(13), self.b.const_u32(16), self.b.const_u32(23));
        let high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, c16]);
        let sign_bit = self.b.const_u32(0x8000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[high, sign_bit]);
        let rest = self.b.const_u32(0x7fff_ffff);
        let magnitude = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, rest]);
        let exponent = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[magnitude, c23]);
        let fraction_mask = self.b.const_u32(0x7f_ffff);
        let fraction = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[magnitude, fraction_mask]);
        let top = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[magnitude, c13]);
        let rebias = self.b.const_u32(112 << 10);
        let normal = self.b.emit_res(OP_I_SUB, u32_ty, &[top, rebias]);
        // Below them the half is a denormal: the significand in units of 2^-24, the shift kept
        // under 32 (a shift of 25 already leaves nothing of an f32 significand).
        let hidden = self.b.const_u32(0x80_0000);
        let significand = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[fraction, hidden]);
        let first_normal = self.b.const_u32(113);
        let low_exponent = self.b.glsl(u32_ty, GLSL_U_MIN, &[exponent, first_normal]);
        let c126 = self.b.const_u32(126);
        let shift = self.b.emit_res(OP_I_SUB, u32_ty, &[c126, low_exponent]);
        let c31 = self.b.const_u32(31);
        let shift = self.b.glsl(u32_ty, GLSL_U_MIN, &[shift, c31]);
        let denormal = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[significand, shift]);
        let is_normal = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[exponent, first_normal]);
        let half = self.b.select(u32_ty, is_normal, normal, denormal);
        let past_halves = self.b.const_u32(143);
        let past = self.b.emit_res(OP_U_GREATER_THAN_EQUAL, bool_ty, &[exponent, past_halves]);
        let largest = self.b.const_u32(0x7bff);
        let half = self.b.select(u32_ty, past, largest, half);
        let infinity = self.b.const_u32(0x7f80_0000);
        let is_infinity = self.b.emit_res(OP_I_EQUAL, bool_ty, &[magnitude, infinity]);
        let half_infinity = self.b.const_u32(0x7c00);
        let half = self.b.select(u32_ty, is_infinity, half_infinity, half);
        let is_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[magnitude, infinity]);
        let payload = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[fraction, c13]);
        let quiet = self.b.const_u32(0x7e00);
        let nan = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[quiet, payload]);
        let half = self.b.select(u32_ty, is_nan, nan, half);
        self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, half])
    }

    /// Whether the f32 `bits` are a NaN, on the bits: a float test can be folded away.
    fn nan_bits(&mut self, bits: u32) -> u32 {
        let (u32_ty, bool_ty) = (self.b.ty_u32(), self.b.ty_bool());
        let rest = self.b.const_u32(0x7fff_ffff);
        let magnitude = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, rest]);
        let infinity = self.b.const_u32(0x7f80_0000);
        self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[magnitude, infinity])
    }

    /// The half `h` of `v_cvt_f16_f32`, but a NaN source gives the card's half: quiet, with its sign and top ten payload bits, built from the bits.
    fn half_keeping_f32_nan(&mut self, v: &Valu, h: u32) -> u32 {
        let (u32_ty, u16_ty, f16_ty) = (self.b.ty_u32(), self.b.ty_u16(), self.b.ty_f16());
        let bits = self.read_valu_signed(v, 0);
        let is_nan = self.nan_bits(bits);
        let (c13, c16) = (self.b.const_u32(13), self.b.const_u32(16));
        let high = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, c16]);
        let sign_bit = self.b.const_u32(0x8000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[high, sign_bit]);
        let top = self.b.emit_res(OP_SHIFT_RIGHT_LOGICAL, u32_ty, &[bits, c13]);
        let payload_mask = self.b.const_u32(0x3ff);
        let payload = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[top, payload_mask]);
        let quiet = self.b.const_u32(0x7e00);
        let nan = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, quiet]);
        let nan = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[nan, payload]);
        let nan = self.b.emit_res(OP_U_CONVERT, u16_ty, &[nan]);
        let half = self.b.bitcast(u16_ty, h);
        let half = self.b.select(u16_ty, is_nan, nan, half);
        self.b.bitcast(f16_ty, half)
    }

    /// The f32 `f` of `v_cvt_f32_f16`, but a NaN source gives the card's f32: its sign and payload shifted up 13, a signalling NaN staying one, built from the bits.
    fn f32_keeping_half_nan(&mut self, v: &Valu, f: u32) -> u32 {
        let (u32_ty, f32_ty, bool_ty) = (self.b.ty_u32(), self.b.ty_f32(), self.b.ty_bool());
        let half = self.read_valu_u16(v, 0);
        let mut bits = self.b.emit_res(OP_U_CONVERT, u32_ty, &[half]);
        if (v.abs & 1) != 0 {
            let rest = self.b.const_u32(0x7fff);
            bits = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, rest]);
        }
        if (v.neg & 1) != 0 {
            let sign = self.b.const_u32(0x8000);
            bits = self.b.emit_res(OP_BITWISE_XOR, u32_ty, &[bits, sign]);
        }
        let rest = self.b.const_u32(0x7fff);
        let magnitude = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, rest]);
        let infinity = self.b.const_u32(0x7c00);
        let is_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[magnitude, infinity]);
        let c16 = self.b.const_u32(16);
        let high = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[bits, c16]);
        let sign_bit = self.b.const_u32(0x8000_0000);
        let sign = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[high, sign_bit]);
        let payload_mask = self.b.const_u32(0x3ff);
        let payload = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, payload_mask]);
        let c13 = self.b.const_u32(13);
        let payload = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[payload, c13]);
        let exponent = self.b.const_u32(0x7f80_0000);
        let nan = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[sign, exponent]);
        let nan = self.b.emit_res(OP_BITWISE_OR, u32_ty, &[nan, payload]);
        let wide = self.b.bitcast(u32_ty, f);
        let wide = self.b.select(u32_ty, is_nan, nan, wide);
        self.b.bitcast(f32_ty, wide)
    }

    /// The f32 `f` read from source `idx`, or 0.0 where it is a NaN, which the card packs as 0 in
    /// `v_cvt_pknorm_i16_f32` and a host's `PackSnorm2x16` need not.
    fn zero_for_nan(&mut self, v: &Valu, idx: usize, f: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let bits = self.read_valu_u32(v, idx);
        let is_nan = self.nan_bits(bits);
        let zero = self.b.const_f32(0.0);
        self.b.select(f32_ty, is_nan, zero, f)
    }

    fn write_valu_dst_u32(&mut self, v: &Valu, mut val: u32) {
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return;
        };
        if let Some(sdwa) = v.sdwa
            && sdwa.dst_sel != 6
        {
            let u32_ty = self.b.ty_u32();
            let (off, width) = match sdwa.dst_sel {
                0 => (0, 8),
                1 => (8, 8),
                2 => (16, 8),
                3 => (24, 8),
                4 => (0, 16),
                5 => (16, 16),
                _ => (0, 32),
            };
            let base = match sdwa.dst_unused {
                2 => self.read_vgpr(reg),
                1 => {
                    let c0 = self.b.const_u32(0);
                    let cw = self.b.const_u32(width);
                    let sext = self
                        .b
                        .emit_res(OP_BITFIELD_S_EXTRACT, u32_ty, &[val, c0, cw]);
                    let off_c = self.b.const_u32(off);
                    let placed = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[sext, off_c]);
                    return self.write_vgpr(reg, placed);
                }
                _ => self.b.const_u32(0),
            };
            let off_c = self.b.const_u32(off);
            let w_c = self.b.const_u32(width);
            val = self
                .b
                .emit_res(OP_BITFIELD_INSERT, u32_ty, &[base, val, off_c, w_c]);
        }
        self.write_vgpr(reg, val);
    }

    /// An f32 result the console does not flush: its instruction gives no denormal from flushed
    /// sources, or gives the source bits as they are.
    fn write_valu_dst_f32(&mut self, v: &Valu, f: u32) {
        self.write_f32_result(v, f, false);
    }

    fn write_valu_dst_f32_flushed(&mut self, v: &Valu, f: u32) {
        self.write_f32_result(v, f, true);
    }

    fn write_f32_result(&mut self, v: &Valu, f: u32, flush: bool) {
        let mut bits = None;
        if flush && self.flush_f32 {
            let u32_ty = self.b.ty_u32();
            let u = self.b.bitcast(u32_ty, f);
            bits = Some(self.flush_f32_dst_bits(u));
        }
        self.write_f32_bits(v, f, bits);
    }

    fn write_f32_bits(&mut self, v: &Valu, mut f: u32, mut bits: Option<u32>) {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        if v.omod != 0 {
            let bool_ty = self.b.ty_bool();
            let u = match bits {
                Some(u) => u,
                None => self.b.bitcast(u32_ty, f),
            };
            // Whatever the instruction, a denormal flushes before omod scales it.
            let u = self.flush_f32_input(u);
            let neg_zero = self.b.const_u32((-0.0_f32).to_bits());
            let zero = self.b.const_u32(0);
            let is_neg_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[u, neg_zero]);
            let u = self.b.select(u32_ty, is_neg_zero, zero, u);
            f = self.b.bitcast(f32_ty, u);
            let factor = match v.omod {
                1 => self.b.const_f32(2.0),
                2 => self.b.const_f32(4.0),
                _ => self.b.const_f32(0.5),
            };
            f = self.b.emit_res(OP_F_MUL, f32_ty, &[f, factor]);
            bits = None;
            if v.omod == 3 && self.flush_f32 {
                let magnitude = self.b.const_u32(0x7fff_ffff);
                let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, magnitude]);
                let two = self.b.const_u32(0x0100_0000);
                let tiny = self.b.emit_res(OP_U_LESS_THAN, bool_ty, &[m, two]);
                let s = self.b.bitcast(u32_ty, f);
                bits = Some(self.zero_where(tiny, s));
            }
            if !self.opts.target.keeps_nan_payloads {
                // On hosts that canonicalize NaN payloads across `OpFMul`, preserve an input NaN's bits across `omod` scaling.
                let s = bits.unwrap_or_else(|| self.b.bitcast(u32_ty, f));
                let magnitude = self.b.const_u32(0x7fff_ffff);
                let inf = self.b.const_u32(0x7f80_0000);
                let m = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[u, magnitude]);
                let is_nan = self.b.emit_res(OP_U_GREATER_THAN, bool_ty, &[m, inf]);
                let kept = self.b.select(u32_ty, is_nan, u, s);
                f = self.b.bitcast(f32_ty, kept);
                bits = Some(kept);
            }
        }
        if v.clamp && self.flush_f32 && !self.fp_clean.dst_no_zero_sign(self.at as usize) {
            let u = match bits {
                Some(u) => u,
                None => self.b.bitcast(u32_ty, f),
            };
            bits = Some(self.clamp_flushed_f32(u));
        } else if v.clamp {
            if let Some(u) = bits.take() {
                f = self.b.bitcast(f32_ty, u);
            }
            let z = self.b.const_f32(0.0);
            let o = self.b.const_f32(1.0);
            f = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[f, z, o]);
        }
        let u = match bits {
            Some(u) => u,
            None => self.b.bitcast(u32_ty, f),
        };
        self.write_valu_dst_u32(v, u);
    }

    /// Flushed f32 bits clamped to [0, 1]. A flush leaves -0 where the console has a negative
    /// denormal, and the console clamps it to +0; the host's clamp may keep either zero.
    pub(super) fn clamp_flushed_f32(&mut self, u: u32) -> u32 {
        let f32_ty = self.b.ty_f32();
        let u32_ty = self.b.ty_u32();
        let bool_ty = self.b.ty_bool();
        let neg_zero = self.b.const_u32(0x8000_0000);
        let zero = self.b.const_u32(0);
        let is_neg_zero = self.b.emit_res(OP_I_EQUAL, bool_ty, &[u, neg_zero]);
        let u = self.b.select(u32_ty, is_neg_zero, zero, u);
        let f = self.b.bitcast(f32_ty, u);
        let z = self.b.const_f32(0.0);
        let o = self.b.const_f32(1.0);
        let f = self.b.glsl(f32_ty, GLSL_N_CLAMP, &[f, z, o]);
        self.b.bitcast(u32_ty, f)
    }

    fn write_valu_dst_u16(&mut self, v: &Valu, val_u16: u32) {
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return;
        };
        let u32_ty = self.b.ty_u32();
        let v32 = self.b.emit_res(OP_U_CONVERT, u32_ty, &[val_u16]);
        if let Some(sdwa) = v.sdwa {
            self.write_valu_dst_u32(v, v32);
            let _ = sdwa;
            return;
        }
        let dst_hi = (v.opsel >> 3) & 1 != 0;
        let old = self.read_vgpr(reg);
        let packed = if dst_hi {
            let mask = self.b.const_u32(0x0000_FFFF);
            let old_lo = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, mask]);
            let c16 = self.b.const_u32(16);
            let hi = self.b.emit_res(OP_SHIFT_LEFT_LOGICAL, u32_ty, &[v32, c16]);
            self.b.emit_res(OP_BITWISE_OR, u32_ty, &[old_lo, hi])
        } else {
            let mask = self.b.const_u32(0xFFFF_0000);
            let old_hi = self.b.emit_res(OP_BITWISE_AND, u32_ty, &[old, mask]);
            self.b.emit_res(OP_BITWISE_OR, u32_ty, &[old_hi, v32])
        };
        self.write_vgpr(reg, packed);
    }

    fn write_valu_dst_f16(&mut self, v: &Valu, mut f: u32) {
        let f16_ty = self.b.ty_f16();
        let u16_ty = self.b.ty_u16();
        if v.omod != 0 && self.opts.float_mode & 0xC0 != 0xC0 {
            let factor = match v.omod {
                1 => self.b.const_f16_bits(0x4000),
                2 => self.b.const_f16_bits(0x4400),
                _ => self.b.const_f16_bits(0x3800),
            };
            f = self.half_of_two(OP_F_MUL, f, factor);
        }
        if v.clamp {
            let z = self.b.const_f16_bits(0x0000);
            let o = self.b.const_f16_bits(0x3C00);
            f = self.b.glsl(f16_ty, GLSL_N_CLAMP, &[f, z, o]);
        }
        let u = self.b.bitcast(u16_ty, f);
        self.write_valu_dst_u16(v, u);
    }

    fn write_valu_dst_u64(&mut self, v: &Valu, val_u64: u32) {
        let Some(Operand::Vector { reg, .. }) = v.dst else {
            return;
        };
        let (lo, hi) = self.unpack_u64(val_u64);
        self.write_vgpr(reg, lo);
        self.write_vgpr(reg.saturating_add(1), hi);
    }

    fn write_valu_dst_f64(&mut self, v: &Valu, mut f: u32) {
        let f64_ty = self.b.ty_f64();
        let u64_ty = self.b.ty_u64();
        if v.omod != 0 {
            let factor = match v.omod {
                1 => self.b.const_f64_bits(2.0_f64.to_bits()),
                2 => self.b.const_f64_bits(4.0_f64.to_bits()),
                _ => self.b.const_f64_bits(0.5_f64.to_bits()),
            };
            f = self.b.emit_res(OP_F_MUL, f64_ty, &[f, factor]);
        }
        if v.clamp {
            let z = self.b.const_f64_bits(0.0_f64.to_bits());
            let o = self.b.const_f64_bits(1.0_f64.to_bits());
            f = self.b.glsl(f64_ty, GLSL_N_CLAMP, &[f, z, o]);
        }
        let u = self.b.bitcast(u64_ty, f);
        self.write_valu_dst_u64(v, u);
    }
}

/// The bits of the least float `t` with `t * |k|` exactly 2^-126 or more, for a flushed constant
/// `k`; `None` where no flushed factor gives a product below it (`|k| >= 1`, a zero or a NaN).
fn least_factor_not_tiny(k: u32) -> Option<u32> {
    let k = f64::from(f32::from_bits(k & 0x7fff_ffff));
    let min = f64::from(f32::MIN_POSITIVE);
    if k == 0.0 || k >= 1.0 || k.is_nan() {
        return None;
    }
    // A product of two floats is exact in a double.
    let mut t = (min / k) as f32;
    while f64::from(t) * k >= min {
        t = f32::from_bits(t.to_bits() - 1);
    }
    while f64::from(t) * k < min {
        t = f32::from_bits(t.to_bits() + 1);
    }
    Some(t.to_bits())
}

/// A fused result written unsettled, owed its FLT_MIN decision at the group's close.
pub(crate) struct PendingFused {
    pub reg: u8,
    pub abc: [u32; 3],
    pub u: u32,
    pub at_min: u32,
}
