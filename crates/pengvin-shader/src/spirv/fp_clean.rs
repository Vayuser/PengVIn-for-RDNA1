use std::collections::{HashMap, VecDeque};

use crate::gfx10::{Encoding, Fields, Instruction, NULL, Operand, Valu};

use super::ShaderOptions;
use super::cfg::{Cfg, Terminator, collect_sgpr_rw, mem_vgpr_span_conserv};
use super::execflow::{ALL as EXEC_ALL, ExecState};
use super::lower::inline_const;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct VBits([u64; 4]);

impl VBits {
    const EMPTY: Self = Self([0; 4]);
    const ALL: Self = Self([u64::MAX; 4]);

    #[inline]
    fn get(self, r: u8) -> bool {
        let i = usize::from(r);
        (self.0[i >> 6] >> (i & 63)) & 1 != 0
    }

    #[inline]
    fn set(&mut self, r: u8) {
        let i = usize::from(r);
        self.0[i >> 6] |= 1u64 << (i & 63);
    }

    #[inline]
    fn clear(&mut self, r: u8) {
        let i = usize::from(r);
        self.0[i >> 6] &= !(1u64 << (i & 63));
    }

    #[inline]
    fn clear_range(&mut self, base: u8, count: usize) {
        for k in 0..count {
            let r = usize::from(base) + k;
            if r < 256 {
                self.clear(r as u8);
            }
        }
    }

    #[inline]
    fn intersect_with(&mut self, other: Self) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(other.0) {
            let n = *a & b;
            if n != *a {
                *a = n;
                changed = true;
            }
        }
        changed
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct SBits([u64; 2]);

impl SBits {
    #[inline]
    fn get(self, c: u8) -> bool {
        let i = usize::from(c & 0x7f);
        (self.0[i >> 6] >> (i & 63)) & 1 != 0
    }

    #[inline]
    fn set(&mut self, c: u8) {
        let i = usize::from(c & 0x7f);
        self.0[i >> 6] |= 1u64 << (i & 63);
    }

    #[inline]
    fn clear(&mut self, c: u8) {
        let i = usize::from(c & 0x7f);
        self.0[i >> 6] &= !(1u64 << (i & 63));
    }

    #[inline]
    fn intersect_with(&mut self, other: Self) -> bool {
        let mut changed = false;
        for (a, b) in self.0.iter_mut().zip(other.0) {
            let n = *a & b;
            if n != *a {
                *a = n;
                changed = true;
            }
        }
        changed
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct FwdState {
    /// Clean (not an f32 denormal) on ALL lanes (active and inactive).
    all_v: VBits,
    /// Clean (not an f32 denormal) on all currently-active lanes (`all_v ⊆ act_v`).
    act_v: VBits,
    /// Clean SGPRs.
    s: SBits,
}

impl FwdState {
    fn intersect_with(&mut self, other: Self) -> bool {
        let c1 = self.all_v.intersect_with(other.all_v);
        let c2 = self.act_v.intersect_with(other.act_v);
        let c3 = self.s.intersect_with(other.s);
        c1 || c2 || c3
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct BwdState {
    /// All reachable uses are indifferent to replacing `±FLT_MIN` with `±0.0` (same sign).
    no_flt_min: VBits,
    /// All reachable uses are indifferent to replacing `-0.0` with `+0.0`.
    no_zero_sign: VBits,
}

impl BwdState {
    const ALL: Self = Self {
        no_flt_min: VBits::ALL,
        no_zero_sign: VBits::ALL,
    };
    const NONE: Self = Self {
        no_flt_min: VBits::EMPTY,
        no_zero_sign: VBits::EMPTY,
    };

    fn intersect_with(&mut self, other: Self) -> bool {
        let c1 = self.no_flt_min.intersect_with(other.no_flt_min);
        let c2 = self.no_zero_sign.intersect_with(other.no_zero_sign);
        c1 || c2
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct InstFpFlags {
    /// Bit `i` (0..3): `src[i]` is provably not an f32 denormal on active lanes.
    /// Bit 3: implicit accumulator `dst` (`v_fmac_f32` / `v_mac_f32` / `v_dot2c_f32_f16`) is clean.
    pub clean_src: u8,
    /// All reachable uses of this instruction's VGPR `dst` are indifferent to `±FLT_MIN` vs `±0.0` (same sign).
    pub dst_no_flt_min: bool,
    /// All reachable uses of this instruction's VGPR `dst` are indifferent to `-0.0` vs `+0.0`.
    pub dst_no_zero_sign: bool,
}

#[derive(Default)]
pub(crate) struct FpClean {
    by_offset: HashMap<usize, InstFpFlags>,
}

impl FpClean {
    #[inline]
    pub(crate) fn src_is_clean(&self, offset: usize, idx: usize) -> bool {
        if idx >= 4 {
            return false;
        }
        self.by_offset
            .get(&offset)
            .is_some_and(|f| (f.clean_src >> idx) & 1 != 0)
    }

    #[inline]
    pub(crate) fn dst_no_flt_min(&self, offset: usize) -> bool {
        self.by_offset
            .get(&offset)
            .is_some_and(|f| f.dst_no_flt_min)
    }

    #[inline]
    pub(crate) fn dst_no_zero_sign(&self, offset: usize) -> bool {
        self.by_offset
            .get(&offset)
            .is_some_and(|f| f.dst_no_zero_sign)
    }
}

/// True when `bits` as f32 is NOT a denormal (zero, normal, infinity, or NaN).
#[inline]
pub(crate) fn is_non_subnorm_f32_bits(bits: u32) -> bool {
    (bits & 0x7f80_0000) != 0 || (bits & 0x007f_ffff) == 0
}

/// True when `bits` as a constant f32 factor makes `a * bits` an exact multiple of `2^-149`
/// (or zero / Inf / NaN), so `fma(a, bits, c)` can never round `< FLT_MIN` to `FLT_MIN`.
#[inline]
pub(crate) fn is_exact_grid_f32_factor(bits: u32) -> bool {
    let exp = (bits >> 23) & 0xff;
    if exp == 0 || exp == 255 {
        return true;
    }
    let mant = (bits & 0x007f_ffff) | 0x0080_0000;
    exp + mant.trailing_zeros() >= 150
}

#[inline]
fn const_operand_bits(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Literal(x) => Some(x),
        Operand::Const(c) if c < 251 => inline_const(c),
        Operand::Scalar { code: NULL, .. } => Some(0),
        _ => None,
    }
}

#[inline]
fn const_operand_f32_bits(v: &Valu, idx: usize) -> Option<u32> {
    let mut bits = const_operand_bits(v.src.get(idx)?)?;
    if (v.abs >> idx) & 1 != 0 {
        bits &= 0x7fff_ffff;
    }
    if (v.neg >> idx) & 1 != 0 {
        bits ^= 0x8000_0000;
    }
    Some(bits)
}

#[inline]
fn is_op_clean(op: &Operand, state: &FwdState, wave64: bool) -> bool {
    match *op {
        Operand::Vector { reg, .. } => state.act_v.get(reg),
        Operand::Scalar { code, .. } => {
            code == NULL || (code == 127 && !wave64) || state.s.get(code)
        }
        Operand::Literal(x) => is_non_subnorm_f32_bits(x),
        Operand::Const(c) => c < 251 && inline_const(c).is_some_and(is_non_subnorm_f32_bits),
        Operand::Attr { .. } => false,
    }
}

fn is_always_clean_f32_valu(name: &str) -> bool {
    matches!(
        name,
        "v_add_f32"
            | "v_sub_f32"
            | "v_subrev_f32"
            | "v_mul_f32"
            | "v_mul_legacy_f32"
            | "v_fma_f32"
            | "v_mad_f32"
            | "v_mad_legacy_f32"
            | "v_fma_legacy_f32"
            | "v_fmac_f32"
            | "v_mac_f32"
            | "v_mac_legacy_f32"
            | "v_fmac_legacy_f32"
            | "v_fmamk_f32"
            | "v_madmk_f32"
            | "v_fmaak_f32"
            | "v_madak_f32"
            | "v_fma_mix_f32"
            | "v_rcp_f32"
            | "v_rcp_iflag_f32"
            | "v_exp_f32"
            | "v_ldexp_f32"
            | "v_div_fmas_f32"
            | "v_div_fixup_f32"
            | "v_cvt_f32_f64"
            | "v_dot2_f32_f16"
            | "v_dot2c_f32_f16"
            | "v_min_f32"
            | "v_max_f32"
            | "v_min3_f32"
            | "v_max3_f32"
            | "v_med3_f32"
            | "v_rsq_f32"
            | "v_sqrt_f32"
            | "v_log_f32"
            | "v_floor_f32"
            | "v_ceil_f32"
            | "v_trunc_f32"
            | "v_rndne_f32"
            | "v_fract_f32"
            | "v_frexp_mant_f32"
            | "v_div_scale_f32"
            | "v_cubeid_f32"
            | "v_cubema_f32"
            | "v_cvt_f32_i32"
            | "v_cvt_f32_u32"
            | "v_cvt_f32_f16"
            | "v_cvt_f32_ubyte0"
            | "v_cvt_f32_ubyte1"
            | "v_cvt_f32_ubyte2"
            | "v_cvt_f32_ubyte3"
            | "v_cvt_off_f32_i4"
    )
}

fn is_exec_narrowing_only(name: &str, fields: &Fields) -> bool {
    if name.starts_with("v_cmpx_") {
        return true;
    }
    if matches!(
        name,
        "s_and_saveexec_b32"
            | "s_and_saveexec_b64"
            | "s_andn1_saveexec_b32"
            | "s_andn1_saveexec_b64"
    ) {
        if let Fields::Sop {
            dst: Some(Operand::Scalar { code, .. }),
            ..
        } = fields
            && (*code == 126 || *code == 127)
        {
            return false;
        }
        return true;
    }
    if let Fields::Sop {
        dst: Some(Operand::Scalar { code: 126, .. }),
        src,
        ..
    } = fields
    {
        match name {
            "s_and_b32" | "s_and_b64" => {
                return src
                    .iter()
                    .any(|o| matches!(o, Operand::Scalar { code: 126, .. }));
            }
            "s_andn2_b32" | "s_andn2_b64" => {
                return matches!(src.first(), Some(Operand::Scalar { code: 126, .. }));
            }
            _ => {}
        }
    }
    false
}

fn step_fwd(
    state: &mut FwdState,
    inst: &Instruction,
    fields: &Fields,
    name: &str,
    exec_all: bool,
    wave64: bool,
    has_centroid_selects: bool,
) -> u8 {
    // 1. Compute source cleanliness BEFORE updating destinations.
    let mut clean_src = 0u8;
    if let Fields::Valu(v) = fields {
        let no_dpp = v.dpp.is_none();
        for (idx, op) in v.src.iter().enumerate().take(3) {
            let sdwa_ok = v.sdwa.is_none_or(|s| idx >= 2 || s.src_sel[idx] == 6);
            if no_dpp && sdwa_ok && is_op_clean(op, state, wave64) {
                clean_src |= 1 << idx;
            }
        }
        if no_dpp
            && v.sdwa.is_none()
            && let Some(Operand::Vector { reg, .. }) = v.dst
            && state.act_v.get(reg)
        {
            clean_src |= 1 << 3;
        }
    }

    // 2. SGPR + EXEC updates.
    let mut s_read = [false; 128];
    let mut s_write = [false; 128];
    collect_sgpr_rw(fields, name, &mut s_read, &mut s_write);
    let modifies_exec = s_write[126]
        || (wave64 && s_write[127])
        || name.starts_with("v_cmpx_")
        || name.contains("saveexec")
        || name.contains("wrexec");
    if modifies_exec && !is_exec_narrowing_only(name, fields) {
        // Inactive lanes may become active: only all-lane guarantees survive.
        state.act_v = state.all_v;
    }

    // Preserve SGPR cleanliness across simple scalar copies / sign tweaks / readfirstlane.
    let mut handled_sgpr_dst: Option<u8> = None;
    match fields {
        Fields::Sop {
            dst: Some(Operand::Scalar { code, dwords: 1 }),
            src,
            ..
        } if *code < 126 => {
            let clean = match name {
                "s_mov_b32" if !src.is_empty() => Some(is_op_clean(&src[0], state, wave64)),
                "s_cmov_b32" if !src.is_empty() => {
                    Some(state.s.get(*code) && is_op_clean(&src[0], state, wave64))
                }
                "s_cselect_b32" if src.len() >= 2 => {
                    Some(is_op_clean(&src[0], state, wave64) && is_op_clean(&src[1], state, wave64))
                }
                "s_and_b32" if src.len() >= 2 => {
                    if const_operand_bits(&src[0]) == Some(0x7fff_ffff) {
                        Some(is_op_clean(&src[1], state, wave64))
                    } else if const_operand_bits(&src[1]) == Some(0x7fff_ffff) {
                        Some(is_op_clean(&src[0], state, wave64))
                    } else {
                        None
                    }
                }
                "s_xor_b32" | "s_or_b32" if src.len() >= 2 => {
                    if const_operand_bits(&src[0]) == Some(0x8000_0000) {
                        Some(is_op_clean(&src[1], state, wave64))
                    } else if const_operand_bits(&src[1]) == Some(0x8000_0000) {
                        Some(is_op_clean(&src[0], state, wave64))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(c) = clean {
                if c {
                    state.s.set(*code);
                } else {
                    state.s.clear(*code);
                }
                handled_sgpr_dst = Some(*code);
            }
        }
        Fields::Valu(v) if name == "v_readfirstlane_b32" => {
            if let Some(Operand::Scalar { code, .. }) = v.dst
                && code < 126
                && !v.src.is_empty()
            {
                // When EXEC == 0, `v_readfirstlane_b32` reads lane 0, so a vector source must be
                // clean across all lanes (`all_v`), not merely active lanes (`act_v`).
                let src_clean = match v.src[0] {
                    Operand::Vector { reg, .. } => state.all_v.get(reg),
                    ref op => is_op_clean(op, state, wave64),
                };
                if src_clean {
                    state.s.set(code);
                } else {
                    state.s.clear(code);
                }
                handled_sgpr_dst = Some(code);
            }
        }
        _ => {}
    }
    for (c, &w) in s_write.iter().enumerate() {
        if w && handled_sgpr_dst != Some(c as u8) {
            state.s.clear(c as u8);
        }
    }

    // 3. VGPR updates.
    if name.starts_with("v_movrel")
        || name.starts_with("v_swaprel")
        || name.starts_with("s_set_gpr_idx")
    {
        state.all_v = VBits::EMPTY;
        state.act_v = VBits::EMPTY;
        return clean_src;
    }

    match fields {
        Fields::Valu(v) => {
            if name == "v_swap_b32" {
                if let (
                    Some(Operand::Vector { reg: d, .. }),
                    Some(Operand::Vector { reg: s, .. }),
                ) = (v.dst, v.src.first().copied())
                {
                    let ad = state.act_v.get(d);
                    let as_ = state.act_v.get(s);
                    let ld = state.all_v.get(d);
                    let ls = state.all_v.get(s);
                    if as_ { state.act_v.set(d); } else { state.act_v.clear(d); }
                    if ad { state.act_v.set(s); } else { state.act_v.clear(s); }
                    if exec_all {
                        if ls { state.all_v.set(d); } else { state.all_v.clear(d); }
                        if ld { state.all_v.set(s); } else { state.all_v.clear(s); }
                    } else {
                        let both = ld && ls;
                        if both {
                            state.all_v.set(d);
                            state.all_v.set(s);
                        } else {
                            state.all_v.clear(d);
                            state.all_v.clear(s);
                        }
                    }
                }
                return clean_src;
            }
            if let Some(Operand::Vector { reg, dwords }) = v.dst {
                let single_full = dwords == 1
                    && v.dpp.is_none()
                    && v.sdwa.is_none_or(|s| s.dst_sel == 6)
                    && name != "v_writelane_b32"
                    && !name.starts_with("v_permlane");
                let produces_clean = if single_full {
                    if is_always_clean_f32_valu(name) {
                        true
                    } else if v.sdwa.is_none() {
                        match name {
                            "v_mov_b32" if !v.src.is_empty() => is_op_clean(&v.src[0], state, wave64),
                            "v_cndmask_b32" if !has_centroid_selects && v.src.len() >= 2 => {
                                is_op_clean(&v.src[0], state, wave64)
                                    && is_op_clean(&v.src[1], state, wave64)
                            }
                            "v_and_b32" if v.src.len() >= 2 => {
                                (const_operand_bits(&v.src[0]) == Some(0x7fff_ffff)
                                    && is_op_clean(&v.src[1], state, wave64))
                                    || (const_operand_bits(&v.src[1]) == Some(0x7fff_ffff)
                                        && is_op_clean(&v.src[0], state, wave64))
                            }
                            "v_xor_b32" | "v_or_b32" if v.src.len() >= 2 => {
                                (const_operand_bits(&v.src[0]) == Some(0x8000_0000)
                                    && is_op_clean(&v.src[1], state, wave64))
                                    || (const_operand_bits(&v.src[1]) == Some(0x8000_0000)
                                        && is_op_clean(&v.src[0], state, wave64))
                            }
                            _ => false,
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if produces_clean {
                    state.act_v.set(reg);
                    if exec_all {
                        state.all_v.set(reg);
                    }
                } else {
                    let n = usize::from(dwords.max(1));
                    state.act_v.clear_range(reg, n);
                    state.all_v.clear_range(reg, n);
                }
            }
        }
        Fields::Vintrp { dst, .. } => {
            if let Operand::Vector { reg, dwords } = *dst {
                let n = usize::from(dwords.max(1));
                state.act_v.clear_range(reg, n);
                state.all_v.clear_range(reg, n);
            }
        }
        Fields::Ds { dst: Some(Operand::Vector { reg, dwords }), .. } => {
            let n = mem_vgpr_span_conserv(name, *dwords);
            state.act_v.clear_range(*reg, n);
            state.all_v.clear_range(*reg, n);
        }
        Fields::Buffer {
            data: Some(Operand::Vector { reg, dwords }),
            ..
        } if !name.contains("_store_") => {
            let n = mem_vgpr_span_conserv(name, *dwords);
            state.act_v.clear_range(*reg, n);
            state.all_v.clear_range(*reg, n);
        }
        Fields::Flat {
            dst: Some(Operand::Vector { reg, dwords }),
            ..
        } => {
            let n = mem_vgpr_span_conserv(name, *dwords);
            state.act_v.clear_range(*reg, n);
            state.all_v.clear_range(*reg, n);
        }
        Fields::Image {
            data: Operand::Vector { reg, dwords },
            ..
        } if !name.starts_with("image_store") => {
            let n = usize::from((*dwords).max(5));
            state.act_v.clear_range(*reg, n);
            state.all_v.clear_range(*reg, n);
        }
        _ => {
            let _ = inst;
        }
    }

    clean_src
}

#[inline]
fn is_finite_ge_pow2_neg100(bits: u32) -> bool {
    let exp = (bits >> 23) & 0xff;
    (27..255).contains(&exp)
}

#[inline]
fn is_finite_ge_pow2_neg99(bits: u32) -> bool {
    let exp = (bits >> 23) & 0xff;
    (28..255).contains(&exp)
}

#[inline]
fn is_finite_lt_one(bits: u32) -> bool {
    let exp = (bits >> 23) & 0xff;
    exp < 127
}

#[inline]
fn is_finite_le_one(bits: u32) -> bool {
    (bits & 0x7fff_ffff) <= 0x3f80_0000
}

#[inline]
fn is_finite_normal(bits: u32) -> bool {
    f32::from_bits(bits).is_normal()
}

#[inline]
fn is_finite_gt_flt_min_mag(bits: u32) -> bool {
    let mag = bits & 0x7fff_ffff;
    mag > 0x0080_0000 && (bits & 0x7f80_0000) != 0x7f80_0000
}

/// Backward transfer over one instruction: returns `(dst_no_flt_min, dst_no_zero_sign)` for
/// this instruction's destination VGPR, and updates `state` from post-inst to pre-inst.
fn step_bwd(
    state: &mut BwdState,
    inst: &Instruction,
    fields: &Fields,
    name: &str,
    exec_all: bool,
) -> (bool, bool) {
    if name.starts_with("v_movrel")
        || name.starts_with("v_swaprel")
        || name.starts_with("s_set_gpr_idx")
    {
        *state = BwdState::NONE;
        return (false, false);
    }

    let post = *state;
    let mut dst_nfm = false;
    let mut dst_nzs = false;

    // 1. Record dst flags and apply kills (only when exec_all and full overwrite without RMW).
    match fields {
        Fields::Valu(v) => {
            if let Some(Operand::Vector { reg, dwords: 1 }) = v.dst
                && v.dpp.is_none()
                && v.sdwa.is_none_or(|s| s.dst_sel == 6)
                && name != "v_swap_b32"
                && name != "v_writelane_b32"
            {
                dst_nfm = post.no_flt_min.get(reg);
                dst_nzs = post.no_zero_sign.get(reg);
            }
            if name == "v_swap_b32" {
                if let (
                    Some(Operand::Vector { reg: d, .. }),
                    Some(Operand::Vector { reg: s, .. }),
                ) = (v.dst, v.src.first().copied())
                {
                    let (nfm_d, nfm_s) = (post.no_flt_min.get(d), post.no_flt_min.get(s));
                    let (nzs_d, nzs_s) = (post.no_zero_sign.get(d), post.no_zero_sign.get(s));
                    if exec_all {
                        if nfm_s { state.no_flt_min.set(d); } else { state.no_flt_min.clear(d); }
                        if nfm_d { state.no_flt_min.set(s); } else { state.no_flt_min.clear(s); }
                        if nzs_s { state.no_zero_sign.set(d); } else { state.no_zero_sign.clear(d); }
                        if nzs_d { state.no_zero_sign.set(s); } else { state.no_zero_sign.clear(s); }
                    } else {
                        if !(nfm_d && nfm_s) {
                            state.no_flt_min.clear(d);
                            state.no_flt_min.clear(s);
                        }
                        if !(nzs_d && nzs_s) {
                            state.no_zero_sign.clear(d);
                            state.no_zero_sign.clear(s);
                        }
                    }
                }
                return (false, false);
            }

            let partial_16 = name.ends_with("_f16")
                || name.ends_with("_u16")
                || name.ends_with("_i16")
                || name.ends_with("_b16")
                || name.contains("_f16_")
                || name.contains("_u16_")
                || name.contains("_i16_")
                || name.contains("_b16_");
            let is_packed_full32 = name.starts_with("v_pk_")
                || name.starts_with("v_cvt_pk")
                || name.starts_with("v_cvt_f32_")
                || name.starts_with("v_cvt_u32_")
                || name.starts_with("v_cvt_i32_")
                || name.starts_with("v_pack_b32_")
                || name.starts_with("v_dot");
            let reads_dst = v.dpp.is_some()
                || v.sdwa.is_some()
                || name == "v_writelane_b32"
                || name.starts_with("v_fmac_")
                || name.starts_with("v_mac_")
                || name.contains("dot4c")
                || name.contains("dot2c")
                || name.contains("dot8c")
                || (partial_16 && !is_packed_full32);
            if exec_all
                && !reads_dst
                && let Some(Operand::Vector { reg, dwords }) = v.dst
            {
                for k in 0..dwords.max(1) {
                    if let Some(r) = reg.checked_add(k) {
                        state.no_flt_min.set(r);
                        state.no_zero_sign.set(r);
                    }
                }
            }

            // 2. Process reads of VALU sources (and implicit dst accumulator if RMW).
            let plain_mods = v.dpp.is_none() && v.sdwa.is_none();
            let eff_d_nzs = dst_nzs || v.clamp;
            // `omod = 3` (halving) canonicalizes `-0.0` to `+0.0`, whereas `-FLT_MIN * 0.5` flushes
            // to `-0.0`, so halving only preserves `no_flt_min` when output zero sign is unobserved.
            let omod_preserves_small = v.omod == 0 || (v.omod == 3 && eff_d_nzs);

            let src_flags = |idx: usize| -> (bool, bool) {
                if !plain_mods {
                    return (false, false);
                }
                let abs_src = (v.abs >> idx) & 1 != 0;
                let (nfm, mut nzs) = match name {
                    "v_cvt_f16_f32" | "v_cvt_pkrtz_f16_f32" => (true, false),
                    "v_cvt_i32_f32"
                    | "v_cvt_u32_f32"
                    | "v_cvt_rpi_i32_f32"
                    | "v_cvt_pknorm_i16_f32"
                    | "v_cvt_pknorm_u16_f32" => (true, true),
                    "v_cvt_pk_u8_f32" if idx == 0 => (true, true),
                    "v_cvt_flr_i32_f32" => (false, true),
                    "v_trunc_f32" | "v_rndne_f32" => (true, eff_d_nzs),
                    "v_floor_f32" | "v_ceil_f32" | "v_fract_f32" => (false, eff_d_nzs),
                    "v_exp_f32" | "v_cos_f32" => (true, true),
                    "v_log_f32" => (false, true),
                    "v_sin_f32" | "v_sqrt_f32" => (false, eff_d_nzs),
                    _ if (name.starts_with("v_cmp_") || name.starts_with("v_cmpx_"))
                        && name.ends_with("_f32")
                        && !name.contains("_class_") =>
                    {
                        let other = 1 - idx;
                        let nfm = const_operand_f32_bits(v, other)
                            .is_some_and(is_finite_gt_flt_min_mag);
                        (nfm, true)
                    }
                    "v_add_f32" | "v_sub_f32" | "v_subrev_f32" if idx < 2 => {
                        let other = 1 - idx;
                        let ob = const_operand_f32_bits(v, other);
                        let nfm = ob.is_some_and(is_finite_ge_pow2_neg100);
                        let nzs = eff_d_nzs || ob.is_some_and(is_finite_normal);
                        (nfm, nzs)
                    }
                    "v_mul_f32" if idx < 2 => {
                        let other = 1 - idx;
                        let ob = const_operand_f32_bits(v, other);
                        let nfm = ob.is_some_and(is_finite_lt_one)
                            || (dst_nfm
                                && omod_preserves_small
                                && ob.is_some_and(is_finite_le_one));
                        (nfm, eff_d_nzs)
                    }
                    "v_mul_legacy_f32" if idx < 2 => {
                        let other = 1 - idx;
                        let ob = const_operand_f32_bits(v, other);
                        let is_zero = ob.is_some_and(|k| (k & 0x7fff_ffff) == 0);
                        // Legacy zero rule maps `(-0 * finite) -> +0`, whereas `(-FLT_MIN * finite)`
                        // settles to `-0`, so non-zero factors require output zero-sign indifference.
                        let nfm = is_zero
                            || (eff_d_nzs
                                && (ob.is_some_and(is_finite_lt_one)
                                    || (dst_nfm
                                        && omod_preserves_small
                                        && ob.is_some_and(is_finite_le_one))));
                        (nfm, eff_d_nzs || is_zero)
                    }
                    "v_fma_f32"
                    | "v_mad_f32"
                    | "v_fmaak_f32"
                    | "v_madak_f32"
                    | "v_fmamk_f32"
                    | "v_madmk_f32"
                    | "v_fma_legacy_f32"
                    | "v_mad_legacy_f32" => {
                        let nfm = if idx < 2 {
                            let other = 1 - idx;
                            let ob = const_operand_f32_bits(v, other);
                            let cb = const_operand_f32_bits(v, 2);
                            ob.is_some_and(|k| (k & 0x7fff_ffff) == 0)
                                || (ob.is_some_and(is_finite_le_one)
                                    && cb.is_some_and(is_finite_ge_pow2_neg99))
                        } else {
                            false
                        };
                        (nfm, eff_d_nzs)
                    }
                    "v_fmac_f32" | "v_mac_f32" | "v_fmac_legacy_f32" | "v_mac_legacy_f32" => {
                        let nfm = if idx < 2 {
                            let other = 1 - idx;
                            const_operand_f32_bits(v, other)
                                .is_some_and(|k| (k & 0x7fff_ffff) == 0)
                        } else {
                            false
                        };
                        (nfm, eff_d_nzs)
                    }
                    "v_fma_mix_f32" if idx < 3 && ((v.opsel_hi >> idx) & 1 == 0) => {
                        let mix_abs = (v.neg_hi >> idx) & 1 != 0;
                        (false, eff_d_nzs || mix_abs)
                    }
                    "v_min_f32" | "v_max_f32" if idx < 2 => {
                        let other = 1 - idx;
                        let ob = const_operand_f32_bits(v, other);
                        let dominated = ob.is_some_and(|k| {
                            is_finite_gt_flt_min_mag(k)
                                && if name == "v_max_f32" {
                                    (k & 0x8000_0000) == 0
                                } else {
                                    (k & 0x8000_0000) != 0
                                }
                        });
                        let prop = dst_nfm && eff_d_nzs && omod_preserves_small;
                        (dominated || prop, eff_d_nzs)
                    }
                    "v_min3_f32" | "v_max3_f32" | "v_med3_f32" => {
                        let prop = dst_nfm && eff_d_nzs && omod_preserves_small;
                        (prop, eff_d_nzs)
                    }
                    "v_mov_b32" if idx == 0 => (dst_nfm, dst_nzs),
                    "v_cndmask_b32" if idx < 2 => (dst_nfm, dst_nzs),
                    "v_and_b32" if idx < 2 => {
                        let other = 1 - idx;
                        if const_operand_bits(&v.src[other]) == Some(0x7fff_ffff) {
                            (dst_nfm, true)
                        } else {
                            (false, false)
                        }
                    }
                    "v_xor_b32" | "v_or_b32" if idx < 2 => {
                        let other = 1 - idx;
                        if const_operand_bits(&v.src[other]) == Some(0x8000_0000) {
                            (dst_nfm, dst_nzs)
                        } else {
                            (false, false)
                        }
                    }
                    _ => (false, false),
                };
                if abs_src && name.ends_with("_f32") {
                    nzs = true;
                }
                (nfm, nzs)
            };

            for (idx, op) in v.src.iter().enumerate() {
                if let Operand::Vector { reg, dwords } = *op {
                    let (nfm, nzs) = if dwords == 1 {
                        src_flags(idx)
                    } else {
                        (false, false)
                    };
                    for k in 0..dwords.max(1) {
                        if let Some(r) = reg.checked_add(k) {
                            if !nfm {
                                state.no_flt_min.clear(r);
                            }
                            if !nzs {
                                state.no_zero_sign.clear(r);
                            }
                        }
                    }
                }
            }
            if reads_dst
                && let Some(Operand::Vector { reg, dwords }) = v.dst
            {
                let (nfm, nzs) = if dwords == 1
                    && plain_mods
                    && matches!(
                        name,
                        "v_fmac_f32" | "v_mac_f32" | "v_fmac_legacy_f32" | "v_mac_legacy_f32"
                    )
                {
                    (false, eff_d_nzs)
                } else {
                    (false, false)
                };
                for k in 0..dwords.max(1) {
                    if let Some(r) = reg.checked_add(k) {
                        if !nfm {
                            state.no_flt_min.clear(r);
                        }
                        if !nzs {
                            state.no_zero_sign.clear(r);
                        }
                    }
                }
            }
        }
        Fields::Vintrp { dst, src, .. } => {
            if exec_all && !name.contains("_p2_")
                && let Operand::Vector { reg, dwords } = *dst
            {
                for k in 0..dwords.max(1) {
                    if let Some(r) = reg.checked_add(k) {
                        state.no_flt_min.set(r);
                        state.no_zero_sign.set(r);
                    }
                }
            }
            if let Operand::Vector { reg, dwords } = *src {
                state.no_flt_min.clear_range(reg, usize::from(dwords.max(1)));
                state.no_zero_sign.clear_range(reg, usize::from(dwords.max(1)));
            }
            if name.contains("_p2_")
                && let Operand::Vector { reg, dwords } = *dst
            {
                state.no_flt_min.clear_range(reg, usize::from(dwords.max(1)));
                state.no_zero_sign.clear_range(reg, usize::from(dwords.max(1)));
            }
        }
        Fields::Ds { dst, addr, data, .. } => {
            if exec_all
                && !name.contains("_d16")
                && name.starts_with("ds_read")
                && let Some(Operand::Vector { reg, dwords }) = dst
            {
                let span = mem_vgpr_span_conserv(name, *dwords);
                for k in 0..span {
                    if let Some(r) = reg.checked_add(k as u8) {
                        state.no_flt_min.set(r);
                        state.no_zero_sign.set(r);
                    }
                }
            }
            if let Some(Operand::Vector { reg, dwords }) = addr {
                let n = usize::from((*dwords).max(1));
                state.no_flt_min.clear_range(*reg, n);
                state.no_zero_sign.clear_range(*reg, n);
            }
            let span = mem_vgpr_span_conserv(name, 1);
            for op in data {
                if let Operand::Vector { reg, dwords } = *op {
                    let n = usize::from(dwords.max(1)).max(span);
                    state.no_flt_min.clear_range(reg, n);
                    state.no_zero_sign.clear_range(reg, n);
                }
            }
            if (!exec_all || name.contains("_d16") || !name.starts_with("ds_read"))
                && let Some(Operand::Vector { reg, dwords }) = dst
            {
                let n = mem_vgpr_span_conserv(name, *dwords);
                state.no_flt_min.clear_range(*reg, n);
                state.no_zero_sign.clear_range(*reg, n);
            }
        }
        Fields::Buffer {
            data,
            addr,
            idxen,
            offen,
            ..
        } => {
            if exec_all
                && name.contains("_load_")
                && !name.contains("_d16")
                && !name.contains("_format_")
                && let Some(Operand::Vector { reg, dwords }) = data
            {
                let span = mem_vgpr_span_conserv(name, *dwords);
                for k in 0..span {
                    if let Some(r) = reg.checked_add(k as u8) {
                        state.no_flt_min.set(r);
                        state.no_zero_sign.set(r);
                    }
                }
            }
            if (*idxen || *offen)
                && let Operand::Vector { reg, dwords } = *addr
            {
                let n = usize::from(dwords.max(1)).max(1 + usize::from(*idxen && *offen));
                state.no_flt_min.clear_range(reg, n);
                state.no_zero_sign.clear_range(reg, n);
            }
            if let Some(Operand::Vector { reg, dwords }) = data {
                let span = mem_vgpr_span_conserv(name, *dwords);
                if name.contains("_store_")
                    || name.contains("_atomic_")
                    || name.contains("_d16")
                    || name.contains("_format_")
                    || !name.contains("_load_")
                    || !exec_all
                {
                    state.no_flt_min.clear_range(*reg, span);
                    state.no_zero_sign.clear_range(*reg, span);
                }
            }
        }
        Fields::Flat {
            dst,
            addr,
            data,
            saddr,
            ..
        } => {
            let is_scratch = inst.encoding == Encoding::Scratch || name.starts_with("scratch_");
            if exec_all
                && name.contains("_load_")
                && !name.contains("_d16")
                && let Some(Operand::Vector { reg, dwords }) = dst
            {
                let span = mem_vgpr_span_conserv(name, *dwords);
                for k in 0..span {
                    if let Some(r) = reg.checked_add(k as u8) {
                        state.no_flt_min.set(r);
                        state.no_zero_sign.set(r);
                    }
                }
            }
            if let Some(Operand::Vector { reg, dwords }) = addr {
                let addr_n = if is_scratch
                    || matches!(saddr, Some(Operand::Scalar { code, .. }) if *code != NULL && *code != 127)
                {
                    1
                } else {
                    2
                };
                let n = usize::from((*dwords).max(1)).max(addr_n);
                state.no_flt_min.clear_range(*reg, n);
                state.no_zero_sign.clear_range(*reg, n);
            }
            if let Some(Operand::Vector { reg, dwords }) = data {
                let span = mem_vgpr_span_conserv(name, *dwords);
                state.no_flt_min.clear_range(*reg, span);
                state.no_zero_sign.clear_range(*reg, span);
            }
            if (!exec_all || name.contains("_d16") || !name.contains("_load_"))
                && let Some(Operand::Vector { reg, dwords }) = dst
            {
                let span = mem_vgpr_span_conserv(name, *dwords);
                state.no_flt_min.clear_range(*reg, span);
                state.no_zero_sign.clear_range(*reg, span);
            }
        }
        Fields::Image { data, addr, .. } => {
            for r in super::image::flatten_addr_vgprs(addr) {
                state.no_flt_min.clear(r);
                state.no_zero_sign.clear(r);
            }
            if let Operand::Vector { reg, dwords } = *data
                && (name.starts_with("image_store") || name.starts_with("image_atomic"))
            {
                let n = usize::from(dwords.max(4));
                state.no_flt_min.clear_range(reg, n);
                state.no_zero_sign.clear_range(reg, n);
            }
        }
        Fields::Exp { src, .. } => {
            for op in src.iter().flatten() {
                if let Operand::Vector { reg, dwords } = *op {
                    let n = usize::from(dwords.max(1));
                    state.no_flt_min.clear_range(reg, n);
                    state.no_zero_sign.clear_range(reg, n);
                }
            }
        }
        Fields::Sop { .. } | Fields::Sopp { .. } | Fields::Smem { .. } => {}
    }

    (dst_nfm, dst_nzs)
}

pub(crate) fn analyze(
    cfg: &Cfg,
    exec_in: &[ExecState],
    opts: &ShaderOptions,
    has_harness: bool,
    rq: &super::rayquery::Plan,
    has_centroid_selects: bool,
) -> FpClean {
    if opts.target.declares_f32_flush() || cfg.uses_dynamic_vgprs || cfg.blocks.is_empty() {
        return FpClean::default();
    }
    let wave64 = opts.wave64;
    let pixel = opts.stage == super::ShaderStage::Pixel;
    let n = cfg.blocks.len();

    let mut rq_reads: Vec<[bool; 256]> = Vec::new();
    let rq_written: Vec<u8> = if rq.is_active() {
        rq_reads.resize(n, [false; 256]);
        for (b, reads) in rq_reads.iter_mut().enumerate() {
            let mut s = [false; 128];
            let mut scc = false;
            rq.collect_block_reads(b, wave64, &mut s, reads, &mut scc);
        }
        rq.written_vgprs(wave64)
    } else {
        Vec::new()
    };
    let clear_rq_writes = |b: usize, st: &mut FwdState| {
        if rq.is_query_header(b) {
            if rq.has_any_callback() {
                st.act_v = VBits::EMPTY;
                st.all_v = VBits::EMPTY;
            } else {
                for &r in &rq_written {
                    st.act_v.clear(r);
                    st.all_v.clear(r);
                }
                st.act_v = st.all_v;
            }
            st.s = SBits::default();
        }
    };

    let mut has_indirect = false;
    let mut has_call = false;
    let mut force_empty_entry = vec![false; n];
    force_empty_entry[0] = true;
    let mut succs: Vec<Vec<usize>> = Vec::with_capacity(n);
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for b in 0..n {
        match cfg.blocks[b].term {
            Terminator::IndirectJump { .. } => has_indirect = true,
            Terminator::Call { ret_block, .. } => {
                has_call = true;
                if ret_block < n {
                    force_empty_entry[ret_block] = true;
                }
            }
            _ => {}
        }
        let s = cfg.successors(b);
        for &t in &s {
            if t < n {
                preds[t].push(b);
            }
        }
        succs.push(s);
    }
    if has_indirect {
        force_empty_entry.fill(true);
    }

    // Precompute per-instruction exec_all flag using `exec_in`.
    let mut block_exec_all: Vec<Vec<bool>> = Vec::with_capacity(n);
    for b in 0..n {
        let mut st = exec_in.get(b).cloned();
        let mut flags = Vec::with_capacity(cfg.blocks[b].insts.len());
        for inst in &cfg.blocks[b].insts {
            let all = !cfg.modifies_exec || st.as_ref().is_some_and(|s| s.exec == EXEC_ALL);
            flags.push(all);
            if let Some(s) = st.as_mut() {
                s.step(inst, wave64, pixel);
            }
        }
        block_exec_all.push(flags);
    }

    // --- Pass 1: Forward FP_NoSubnorm CFG fixed-point ---
    let mut fwd_in: Vec<Option<FwdState>> = vec![None; n];
    let mut fwd_out: Vec<Option<FwdState>> = vec![None; n];
    let mut q: VecDeque<usize> = VecDeque::with_capacity(n);
    let mut in_q = vec![false; n];
    for b in 0..n {
        if force_empty_entry[b] || preds[b].is_empty() {
            fwd_in[b] = Some(FwdState::default());
            q.push_back(b);
            in_q[b] = true;
        }
    }
    while let Some(b) = q.pop_front() {
        in_q[b] = false;
        let mut st = fwd_in[b].unwrap_or_default();
        for (i, inst) in cfg.blocks[b].insts.iter().enumerate() {
            if let Some(name) = inst.name() {
                let fields = inst.fields(wave64);
                let _ = step_fwd(
                    &mut st,
                    inst,
                    &fields,
                    name,
                    block_exec_all[b][i],
                    wave64,
                    has_centroid_selects,
                );
            }
        }
        clear_rq_writes(b, &mut st);
        if fwd_out[b] == Some(st) {
            continue;
        }
        fwd_out[b] = Some(st);
        for &t in &succs[b] {
            if t >= n || force_empty_entry[t] {
                continue;
            }
            let changed = match &mut fwd_in[t] {
                None => {
                    fwd_in[t] = Some(st);
                    true
                }
                Some(cur) => cur.intersect_with(st),
            };
            if changed && !in_q[t] {
                q.push_back(t);
                in_q[t] = true;
            }
        }
    }

    let mut by_offset: HashMap<usize, InstFpFlags> = HashMap::new();
    for b in 0..n {
        let mut st = fwd_in[b].unwrap_or_default();
        for (i, inst) in cfg.blocks[b].insts.iter().enumerate() {
            if let Some(name) = inst.name() {
                let fields = inst.fields(wave64);
                let clean_src = step_fwd(
                    &mut st,
                    inst,
                    &fields,
                    name,
                    block_exec_all[b][i],
                    wave64,
                    has_centroid_selects,
                );
                if clean_src != 0 {
                    by_offset.entry(inst.offset).or_default().clean_src = clean_src;
                }
            }
        }
    }

    // --- Pass 2: Backward FP_NoFltMinObs / FP_NoZeroSignObs CFG fixed-point ---
    if !has_harness && opts.probe.is_none() && !has_indirect && !has_call && !has_centroid_selects {
        let mut bwd_out: Vec<Option<BwdState>> = vec![None; n];
        let mut bwd_in: Vec<Option<BwdState>> = vec![None; n];
        let mut can_reach_end = vec![false; n];
        let mut reach_q: VecDeque<usize> = VecDeque::with_capacity(n);
        for b in 0..n {
            if succs[b].is_empty() && matches!(cfg.blocks[b].term, Terminator::End) {
                can_reach_end[b] = true;
                reach_q.push_back(b);
            }
        }
        while let Some(b) = reach_q.pop_front() {
            for &p in &preds[b] {
                if !can_reach_end[p] {
                    can_reach_end[p] = true;
                    reach_q.push_back(p);
                }
            }
        }
        let mut bq: VecDeque<usize> = VecDeque::with_capacity(n);
        let mut in_bq = vec![false; n];
        for b in (0..n).rev() {
            if succs[b].is_empty() {
                let init = match cfg.blocks[b].term {
                    Terminator::End => BwdState::ALL,
                    _ => BwdState::NONE,
                };
                bwd_out[b] = Some(init);
                bq.push_back(b);
                in_bq[b] = true;
            } else if !can_reach_end[b] {
                // Exitless loop / closed component: seed conservative NONE so any store or
                // observation inside the loop propagates back to predecessors.
                bwd_out[b] = Some(BwdState::NONE);
                bq.push_back(b);
                in_bq[b] = true;
            }
        }
        let clear_rq = |b: usize, st: &mut BwdState| {
            if let Some(reads) = rq_reads.get(b) {
                for (r, &used) in reads.iter().enumerate() {
                    if used {
                        st.no_flt_min.clear(r as u8);
                        st.no_zero_sign.clear(r as u8);
                    }
                }
            }
        };
        while let Some(b) = bq.pop_front() {
            in_bq[b] = false;
            let mut st = bwd_out[b].unwrap_or(BwdState::NONE);
            clear_rq(b, &mut st);
            for (i, inst) in cfg.blocks[b].insts.iter().enumerate().rev() {
                if let Some(name) = inst.name() {
                    let fields = inst.fields(wave64);
                    let _ = step_bwd(&mut st, inst, &fields, name, block_exec_all[b][i]);
                }
            }
            clear_rq(b, &mut st);
            if bwd_in[b] == Some(st) {
                continue;
            }
            bwd_in[b] = Some(st);
            for &p in &preds[b] {
                let changed = match &mut bwd_out[p] {
                    None => {
                        bwd_out[p] = Some(st);
                        true
                    }
                    Some(cur) => cur.intersect_with(st),
                };
                if changed && !in_bq[p] {
                    bq.push_back(p);
                    in_bq[p] = true;
                }
            }
        }

        for b in 0..n {
            // Recompute exact intersection over all successors (if any successor was unvisited/infinite loop, conservative NONE).
            let mut st = if succs[b].is_empty() {
                match cfg.blocks[b].term {
                    Terminator::End => BwdState::ALL,
                    _ => BwdState::NONE,
                }
            } else {
                let mut acc = BwdState::ALL;
                for &s in &succs[b] {
                    if let Some(sin) = bwd_in.get(s).and_then(|x| *x) {
                        acc.intersect_with(sin);
                    } else {
                        acc = BwdState::NONE;
                        break;
                    }
                }
                acc
            };
            clear_rq(b, &mut st);
            for (i, inst) in cfg.blocks[b].insts.iter().enumerate().rev() {
                if let Some(name) = inst.name() {
                    let fields = inst.fields(wave64);
                    let (nfm, nzs) = step_bwd(&mut st, inst, &fields, name, block_exec_all[b][i]);
                    if nfm || nzs {
                        let e = by_offset.entry(inst.offset).or_default();
                        e.dst_no_flt_min = nfm;
                        e.dst_no_zero_sign = nzs;
                    }
                }
            }
        }
    }

    FpClean { by_offset }
}
