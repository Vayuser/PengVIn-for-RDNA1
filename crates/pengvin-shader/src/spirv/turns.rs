//! No 64-bit float anywhere: NVIDIA's compiler (620.85.02, Ada) refuses a pipeline where an f64-derived value
//! reaches an integer clamp to [-1, 1].

use super::builder::SpirvBuilder as Builder;
use super::lower::LoweringCtx;
use super::ops::*;

/// `2 pi`, Q3.61.
const SIN_C0: u64 = 0xc90f_daa2_2168_c235;
/// `(2 pi)^(2k+1) / (2k+1)!` for k = 1..=10, Q7.57 (index 0 unused).
const SIN_C: [u64; 11] = [
    0,
    0x52ae_f398_96f9_4afb,
    0xa335_e33b_ad57_0e92,
    0x9969_6673_15ec_2df3,
    0x541e_0d21_fb9e_06e4,
    0x1e30_74fd_e887_1f62,
    0x07a3_d0d3_4063_58cd,
    0x016f_adb9_f155_7439,
    0x0035_5d86_55f2_66b2,
    0x0006_2901_0847_e552,
    0x0000_943b_8106_a967,
];
/// `(2 pi)^(2k) / (2k)!` for k = 1..=10, Q7.57 (index 0 unused).
const COS_C: [u64; 11] = [
    0,
    0x277a_7993_7c8b_bcb5,
    0x81e0_f840_dad6_1d9b,
    0xaae9_e3f1_e5ff_cfe3,
    0x787d_41a2_46ea_ebd2,
    0x34da_3e54_4095_1753,
    0x0fce_9c51_bb1e_6147,
    0x036d_c49e_8962_51e6,
    0x0090_6316_1796_bfa5,
    0x0012_a0c5_91af_8314,
    0x0001_ef6e_308d_6d1c,
];
/// One, Q3.61.
const ONE: u64 = 1 << 61;

pub(crate) const TURNS_COSINE: u32 = 1;
pub(crate) const TURNS_HALF: u32 = 2;

fn format(half: bool) -> (i32, i32) {
    if half { (11, -14) } else { (24, -126) }
}

/// `n`, a non-negative f32 of at most 1/8, as `m * 2^e` with `m` below 2^24 (`m` 0 for 0).
fn parts(n: f32) -> (u32, i32) {
    let bits = n.to_bits();
    if bits & 0x7f80_0000 == 0 {
        return (0, 0);
    }
    (bits & 0x7f_ffff | 0x80_0000, ((bits >> 23) & 0xff) as i32 - 150)
}

/// `X * 2^-k`, `X` non-zero, rounded to nearest even with `p` significant bits, as the value's
/// f32 (an f16's value is one f32 holds exactly). Below the least normal exponent `emin` an f16 is
/// subnormal and an f32 is zero, as the card flushes it.
fn round(x: u128, k: i32, half: bool) -> f32 {
    let (p, emin) = format(half);
    let e = 127 - x.leading_zeros() as i32 - k;
    if e < emin && !half {
        return 0.0;
    }
    let quantum = e.max(emin) - (p - 1);
    let s = quantum + k;
    let q = (x >> s) as u32;
    let rest = x & ((1u128 << s) - 1);
    let half_way = 1u128 << (s - 1);
    let q = if rest > half_way || (rest == half_way && q & 1 == 1) { q + 1 } else { q };
    if half {
        q as f32 * f32::from_bits(((quantum + 127) as u32) << 23)
    } else {
        f32::from_bits((((e - emin) as u32) << 23).wrapping_add(q))
    }
}

fn series(m: u32, e: i32, cosine: bool, half: bool) -> f32 {
    if m == 0 && !cosine {
        return 0.0;
    }
    let m = u64::from(m);
    let shift = 2 * e + 64;
    let u = match shift {
        _ if m == 0 => 0,
        0.. => (m * m) << shift,
        -63..0 => (m * m) >> -shift,
        _ => 0,
    };
    let c = if cosine { &COS_C } else { &SIN_C };
    let mul = |b: u64, u: u64| u128::from(b) * u128::from(u);
    let mut b = c[10];
    for k in (1..10).rev() {
        b = c[k] - (mul(b, u) >> 64) as u64;
    }
    let r = if cosine { ONE } else { SIN_C0 } - (mul(b, u) >> 60) as u64;
    if cosine { round(u128::from(r), 61, half) } else { round(u128::from(m) * u128::from(r), 61 - e, half) }
}

/// `v_sin` (`cosine` false) or `v_cos` of `angle` turns, `angle` a finite f32, or an f16's value
/// with `half`. An f32 angle comes flushed: the card takes a subnormal angle for a zero.
pub(crate) fn turns_fixed(angle: f32, cosine: bool, half: bool) -> f32 {
    if !angle.is_finite() {
        return f32::NAN;
    }
    let turn = angle - angle.round_ties_even();
    let size = turn.abs();
    if !cosine {
        if angle == 0.0 {
            return angle;
        }
        let v = if size <= 0.125 {
            let (m, e) = parts(size);
            series(m, e, false, half)
        } else if size < 0.375 {
            let (m, e) = parts(0.25 - size);
            series(m, e, true, half)
        } else {
            let (m, e) = parts(0.5 - size);
            series(m, e, false, half)
        };
        // A zero comes out positive, as the f64 lowering's did.
        if v != 0.0 && turn < 0.0 { -v } else { v }
    } else if size <= 0.125 {
        let (m, e) = parts(size);
        series(m, e, true, half)
    } else if size < 0.375 {
        let left = 0.25 - size;
        let (m, e) = parts(left.abs());
        let v = series(m, e, false, half);
        if v != 0.0 && left < 0.0 { -v } else { v }
    } else {
        let (m, e) = parts(0.5 - size);
        -series(m, e, true, half)
    }
}

fn ds_split(v: f64) -> (f32, f32) {
    let hi = v as f32;
    let lo = (v - f64::from(hi)) as f32;
    (hi, lo)
}

/// Taylor coefficients for `cos(2*pi*s)` and `sin(2*pi*s) / s` on `s in [0, 1/8]`,
/// split into double-single `(hi, lo)` pairs (zero `f64`, zero `u64`, zero 128-bit integer ops).
///
/// Relies on single-rounded `GLSL.std.450 Fma` (NVIDIA FFMA / AMD V_FMA_F32) and f32 RNE; stays
/// within `<= 1 ULP` of `turns_fixed` across all normal f32 angles (363 reduced args in `(0, 1/8]`
/// differ by 1 ULP from `turns_fixed`), and rounds `TURNS_HALF` results to exact `f16` RNE inside
/// the helper so callers under 16-bit `RoundingModeRTZ` convert losslessly.
fn turns_ds_coeffs() -> ([(f32, f32); 7], [(f32, f32); 7]) {
    let tau = std::f64::consts::TAU;
    let mut fact = 1.0f64;
    let mut pow = 1.0f64;
    let mut cos_c = [(0.0f32, 0.0f32); 7];
    let mut sin_c = [(0.0f32, 0.0f32); 7];
    for k in 0..7 {
        let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
        if k > 0 {
            fact *= (2 * k - 1) as f64 * (2 * k) as f64;
            pow *= tau * tau;
        }
        cos_c[k] = ds_split(sign * pow / fact);
        sin_c[k] = ds_split(sign * pow * tau / (fact * (2 * k + 1) as f64));
    }
    (cos_c, sin_c)
}

struct Emit<'b> {
    b: &'b mut Builder,
    u32_ty: u32,
    bool_ty: u32,
    f32_ty: u32,
}

impl Emit<'_> {
    fn c(&mut self, v: u32) -> u32 {
        self.b.const_u32(v)
    }
    fn op(&mut self, op: u32, a: u32, b: u32) -> u32 {
        let t = self.u32_ty;
        self.b.emit_res(op, t, &[a, b])
    }
    fn test(&mut self, op: u32, a: u32, b: u32) -> u32 {
        let t = self.bool_ty;
        self.b.emit_res(op, t, &[a, b])
    }
    fn fop(&mut self, op: u32, a: u32, b: u32) -> u32 {
        let t = self.f32_ty;
        self.b.emit_res(op, t, &[a, b])
    }
    fn fma(&mut self, a: u32, b: u32, c: u32) -> u32 {
        self.b.glsl(self.f32_ty, GLSL_FMA, &[a, b, c])
    }
    fn two_sum(&mut self, a: u32, b: u32) -> (u32, u32) {
        let s = self.fop(OP_F_ADD, a, b);
        let v = self.fop(OP_F_SUB, s, a);
        let sv = self.fop(OP_F_SUB, s, v);
        let ea = self.fop(OP_F_SUB, a, sv);
        let eb = self.fop(OP_F_SUB, b, v);
        let e = self.fop(OP_F_ADD, ea, eb);
        (s, e)
    }
    fn fast_two_sum(&mut self, a: u32, b: u32) -> (u32, u32) {
        let s = self.fop(OP_F_ADD, a, b);
        let sa = self.fop(OP_F_SUB, s, a);
        let e = self.fop(OP_F_SUB, b, sa);
        (s, e)
    }
    fn two_prod(&mut self, a: u32, b: u32) -> (u32, u32) {
        let p = self.fop(OP_F_MUL, a, b);
        let np = self.b.emit_res(OP_F_NEGATE, self.f32_ty, &[p]);
        let e = self.fma(a, b, np);
        (p, e)
    }
    fn ds_mul(&mut self, a: (u32, u32), b: (u32, u32)) -> (u32, u32) {
        let (p, e) = self.two_prod(a.0, b.0);
        let e = self.fma(a.1, b.0, e);
        let e = self.fma(a.0, b.1, e);
        self.fast_two_sum(p, e)
    }
    fn ds_add(&mut self, a: (u32, u32), b: (u32, u32)) -> (u32, u32) {
        let (s, e) = self.two_sum(a.0, b.0);
        let e = self.fop(OP_F_ADD, e, a.1);
        let e = self.fop(OP_F_ADD, e, b.1);
        self.fast_two_sum(s, e)
    }
    fn pick_f(&mut self, cond: u32, a: f32, b: f32) -> u32 {
        let ca = self.b.const_f32(a);
        let cb = self.b.const_f32(b);
        self.b.select(self.f32_ty, cond, ca, cb)
    }

    fn body(&mut self, angle: u32, flags: u32) -> u32 {
        let (u32_ty, bool_ty, f32_ty) = (self.u32_ty, self.bool_ty, self.f32_ty);
        let zero = self.c(0);
        let cos_flag = self.c(TURNS_COSINE);
        let half_flag = self.c(TURNS_HALF);
        let cosine = self.op(OP_BITWISE_AND, flags, cos_flag);
        let cosine = self.test(OP_I_NOT_EQUAL, cosine, zero);
        let half = self.op(OP_BITWISE_AND, flags, half_flag);
        let half = self.test(OP_I_NOT_EQUAL, half, zero);

        let whole = self.b.glsl(f32_ty, GLSL_ROUND_EVEN, &[angle]);
        let turn = self.fop(OP_F_SUB, angle, whole);
        let size = self.b.glsl(f32_ty, GLSL_F_ABS, &[turn]);
        let (eighth, quarter, three_eighths, half_turn, fzero) = (
            self.b.const_f32(0.125),
            self.b.const_f32(0.25),
            self.b.const_f32(0.375),
            self.b.const_f32(0.5),
            self.b.const_f32(0.0),
        );
        let near = self.b.emit_res(OP_F_ORD_LESS_THAN_EQUAL, bool_ty, &[size, eighth]);
        let middle = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[size, three_eighths]);
        let not_near = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[near]);
        let middle = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[not_near, middle]);
        let left = self.fop(OP_F_SUB, quarter, size);
        let left_size = self.b.glsl(f32_ty, GLSL_F_ABS, &[left]);
        let rest = self.fop(OP_F_SUB, half_turn, size);
        let n = self.b.select(f32_ty, middle, left_size, rest);
        let n = self.b.select(f32_ty, near, size, n);
        let other = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[cosine]);
        let use_cos = self.b.select(bool_ty, middle, other, cosine);

        // For tiny angles (< 2^-27), n^2 < 2^-54 so higher Taylor terms cannot affect f32
        // rounding (even at double-single precision) and squaring n directly would produce
        // subnormal intermediates in two_prod / ds_mul. Zero the squaring operand before two_prod
        // and scale s up by 2^56 during the final product so every intermediate stays strictly
        // normal (or exact zero) across all f32 exponents.
        let tiny_cut = self.b.const_f32_bits(0x3200_0000); // 2^-27
        let scale_up = self.b.const_f32_bits(0x5b80_0000); // 2^56
        let scale_dn = self.b.const_f32_bits(0x2380_0000); // 2^-56
        let small = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[n, tiny_cut]);
        let n_up = self.fop(OP_F_MUL, n, scale_up);
        let s_scaled = self.b.select(f32_ty, small, n_up, n);
        let u_arg = self.b.select(f32_ty, small, fzero, n);
        let u = self.two_prod(u_arg, u_arg);

        let (cos_c, sin_c) = turns_ds_coeffs();
        let mut pf = self.pick_f(use_cos, cos_c[6].0, sin_c[6].0);
        for k in (3..=5).rev() {
            let ck = self.pick_f(use_cos, cos_c[k].0, sin_c[k].0);
            pf = self.fma(pf, u.0, ck);
        }
        let mut q = (pf, fzero);
        for k in (0..=2).rev() {
            let ck = (
                self.pick_f(use_cos, cos_c[k].0, sin_c[k].0),
                self.pick_f(use_cos, cos_c[k].1, sin_c[k].1),
            );
            let qu = self.ds_mul(q, u);
            q = self.ds_add(qu, ck);
        }

        let cos_val = self.fop(OP_F_ADD, q.0, q.1);
        let (sp, sep) = self.two_prod(s_scaled, q.0);
        let slo = self.fma(s_scaled, q.1, sep);
        let sin_raw = self.fop(OP_F_ADD, sp, slo);
        let sin_dn = self.fop(OP_F_MUL, sin_raw, scale_dn);
        let sin_val = self.b.select(f32_ty, small, sin_dn, sin_raw);
        let v_raw = self.b.select(f32_ty, use_cos, cos_val, sin_val);

        // Flush subnormal f32 results without 0x7f80_0000 mask (f16 keeps its subnormals).
        let v_bits = self.b.bitcast(u32_ty, v_raw);
        let mag_mask = self.c(0x7fff_ffff);
        let flt_min = self.c(0x0080_0000);
        let v_mag = self.op(OP_BITWISE_AND, v_bits, mag_mask);
        let v_sub = self.test(OP_U_LESS_THAN, v_mag, flt_min);
        let not_half = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[half]);
        let do_flush = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[v_sub, not_half]);
        let v_f32 = self.b.select(f32_ty, do_flush, fzero, v_raw);

        // For `TURNS_HALF`, round the non-negative magnitude `v_raw in [0, 1]` to an exact `f16`
        // RNE value in `f32` so a caller declaring 16-bit `RoundingModeRTZ` converts it losslessly:
        // - Normal f16 (`>= 2^-14`): round mantissa bit 12 with ties-to-even in `u32`.
        // - Subnormal f16 (`< 2^-14`): `(v_raw + 0.5) - 0.5` snaps to the exact `2^-24` f16 grid
        //   under f32 RNE (`NoContraction`), carrying `2^-14 - 2^-25` cleanly up to `2^-14`.
        let c13 = self.c(13);
        let one = self.c(1);
        let round_bias = self.c(0x0fff);
        let keep_f16 = self.c(!0x1fff);
        let f16_min = self.c(0x3880_0000); // 2^-14
        let lsb_shift = self.op(OP_SHIFT_RIGHT_LOGICAL, v_bits, c13);
        let lsb = self.op(OP_BITWISE_AND, lsb_shift, one);
        let add_bias = self.op(OP_I_ADD, v_bits, round_bias);
        let rounded_bits = self.op(OP_I_ADD, add_bias, lsb);
        let norm_f16_bits = self.op(OP_BITWISE_AND, rounded_bits, keep_f16);
        let norm_f16 = self.b.bitcast(f32_ty, norm_f16_bits);
        let sub_up = self.fop(OP_F_ADD, v_raw, half_turn);
        let sub_f16 = self.fop(OP_F_SUB, sub_up, half_turn);
        let is_f16_sub = self.test(OP_U_LESS_THAN, v_bits, f16_min);
        let v_f16 = self.b.select(f32_ty, is_f16_sub, sub_f16, norm_f16);
        let v = self.b.select(f32_ty, half, v_f16, v_f32);

        let v_set = self.b.emit_res(OP_F_ORD_NOT_EQUAL, bool_ty, &[v, fzero]);
        let turn_neg = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[turn, fzero]);
        let left_neg = self.b.emit_res(OP_F_ORD_LESS_THAN, bool_ty, &[left, fzero]);
        let far = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[near]);
        let not_middle = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[middle]);
        let far = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[far, not_middle]);
        let cos_neg = self.b.select(bool_ty, middle, left_neg, far);
        let no = self.b.const_bool(false);
        let cos_neg = self.b.select(bool_ty, near, no, cos_neg);
        let neg = self.b.select(bool_ty, cosine, cos_neg, turn_neg);
        let neg = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[neg, v_set]);
        let negated = self.b.emit_res(OP_F_NEGATE, f32_ty, &[v]);
        let v = self.b.select(f32_ty, neg, negated, v);
        let angle_zero = self.b.emit_res(OP_F_ORD_EQUAL, bool_ty, &[angle, fzero]);
        let sine_asked = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[cosine]);
        let sine_of_zero = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[sine_asked, angle_zero]);
        let v = self.b.select(f32_ty, sine_of_zero, angle, v);
        let inf = self.b.emit_res(OP_IS_INF, bool_ty, &[angle]);
        let nan = self.b.const_f32(f32::NAN);
        self.b.select(f32_ty, inf, nan, v)
    }
}

fn emit(b: &mut Builder) -> Emit<'_> {
    let (u32_ty, bool_ty, f32_ty) = (b.ty_u32(), b.ty_bool(), b.ty_f32());
    Emit { b, u32_ty, bool_ty, f32_ty }
}

pub(crate) fn write_turns_inline(b: &mut Builder, angle: u32, flags: u32) -> u32 {
    emit(b).body(angle, flags)
}

pub(crate) fn write_turns_function(b: &mut Builder) -> u32 {
    let (u32_ty, f32_ty) = (b.ty_u32(), b.ty_f32());
    let (interrupted, params) = b.begin_helper_function("turns", f32_ty, &[f32_ty, u32_ty], FUNC_CONTROL_NONE);
    let r = emit(b).body(params[0], params[1]);
    b.ret_val(r);
    let function = b.end_helper_function(interrupted);
    b.name(function, "turns");
    function
}

impl LoweringCtx<'_> {
    pub(crate) fn turns_function(&mut self) -> u32 {
        if let Some(function) = self.turns_fn {
            return function;
        }
        // Reads no register or cached value, and `begin_helper_function` restores the entry body, so its cache stays.
        let function = write_turns_function(&mut self.b);
        self.turns_fn = Some(function);
        function
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spirv::builder::StructKind;
    use crate::gfx10::exec::num::{f16_to_f32, f64_to_f16};

    fn turns_in_f64(wide: f64, cosine: bool) -> f64 {
        const SINE_SERIES: [f64; 11] = [
            1.0 / 51_090_942_171_709_440_000.0,
            -1.0 / 121_645_100_408_832_000.0,
            1.0 / 355_687_428_096_000.0,
            -1.0 / 1_307_674_368_000.0,
            1.0 / 6_227_020_800.0,
            -1.0 / 39_916_800.0,
            1.0 / 362_880.0,
            -1.0 / 5_040.0,
            1.0 / 120.0,
            -1.0 / 6.0,
            1.0,
        ];
        let turn = wide - wide.round_ties_even();
        let size = turn.abs();
        let near = if cosine {
            0.25 - size
        } else {
            let half = if turn < 0.0 { -0.5 } else { 0.5 };
            let near = if size > 0.25 { half - turn } else { turn };
            if wide == 0.0 { wide } else { near }
        };
        let x = near * std::f64::consts::TAU;
        let square = x * x;
        let mut sum = SINE_SERIES[0];
        for term in &SINE_SERIES[1..] {
            sum = sum * square + term;
        }
        x * sum
    }

    #[test]
    fn the_integer_turns_are_the_64_bit_lowerings_bits_over_every_binary16() {
        let mut wrong = Vec::new();
        for cosine in [false, true] {
            for x in 0..1u16 << 15 {
                for x in [x, x | 0x8000] {
                    if x & 0x7c00 == 0x7c00 {
                        continue;
                    }
                    let a = f16_to_f32(x);
                    let want = f64_to_f16(turns_in_f64(f64::from(a), cosine), false);
                    let got = f64_to_f16(f64::from(turns_fixed(a, cosine, true)), false);
                    if got != want {
                        wrong.push(format!("cosine {cosine} {x:#06x}: {got:#06x}, the 64-bit lowering {want:#06x}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} differ\n{}", wrong.len(), wrong[..wrong.len().min(16)].join("\n"));
    }

    /// Compute kernel: `data[i]` (`base + i` when `flags` has no bit 4) is the angle's f32 bits, replaced by the result; push constants `(base, flags)`, buffer at set 0 binding 0.
    pub(crate) fn kernel() -> Vec<u32> {
        let mut b = Builder::new(EXEC_MODEL_GL_COMPUTE, "main");
        let (u32_ty, f32_ty, bool_ty) = (b.ty_u32(), b.ty_f32(), b.ty_bool());
        let function = write_turns_function(&mut b);
        let words = b.ty_runtime_array(u32_ty);
        b.decorate(words, DEC_ARRAY_STRIDE, &[4]);
        let block = b.ty_struct(vec![words], StructKind::PhysBufBlock(0x7475_726e));
        b.decorate(block, DEC_BLOCK, &[]);
        b.member_decorate(block, 0, DEC_OFFSET, &[0]);
        const SC_STORAGE_BUFFER: u32 = 12;
        let block_ptr = b.ty_ptr(SC_STORAGE_BUFFER, block);
        let data = b.global_var(block_ptr, SC_STORAGE_BUFFER);
        b.decorate(data, DEC_DESCRIPTOR_SET, &[0]);
        b.decorate(data, DEC_BINDING, &[0]);
        b.add_interface_var(data);
        let push = b.ty_struct(vec![u32_ty, u32_ty], StructKind::PhysBufBlock(0x7475_7270));
        b.decorate(push, DEC_BLOCK, &[]);
        b.member_decorate(push, 0, DEC_OFFSET, &[0]);
        b.member_decorate(push, 1, DEC_OFFSET, &[4]);
        let push_ptr = b.ty_ptr(SC_PUSH_CONSTANT, push);
        let push_var = b.global_var(push_ptr, SC_PUSH_CONSTANT);
        b.add_interface_var(push_var);
        let uvec3 = b.ty_uvec3();
        let id_ptr = b.ty_ptr(SC_INPUT, uvec3);
        let id = b.global_var(id_ptr, SC_INPUT);
        b.decorate(id, DEC_BUILTIN, &[BUILTIN_GLOBAL_INVOCATION_ID]);
        b.add_interface_var(id);
        b.add_execution_mode(EXEC_MODE_LOCAL_SIZE, &[64, 1, 1]);

        let entry = b.alloc_id();
        b.enter_entry_block(entry);
        let (zero, one, four) = (b.const_u32(0), b.const_u32(1), b.const_u32(4));
        let gid = b.load(uvec3, id);
        let i = b.composite_extract(u32_ty, gid, 0);
        let u32_push = b.ty_ptr(SC_PUSH_CONSTANT, u32_ty);
        let base = b.access_chain(u32_push, push_var, &[zero]);
        let base = b.load(u32_ty, base);
        let flags = b.access_chain(u32_push, push_var, &[one]);
        let flags = b.load(u32_ty, flags);
        let u32_data = b.ty_ptr(SC_STORAGE_BUFFER, u32_ty);
        let slot = b.access_chain(u32_data, data, &[zero, i]);
        let given = b.load(u32_ty, slot);
        let counted = b.emit_res(OP_I_ADD, u32_ty, &[base, i]);
        let from_data = b.emit_res(OP_BITWISE_AND, u32_ty, &[flags, four]);
        let from_data = b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[from_data, zero]);
        let bits = b.select(u32_ty, from_data, given, counted);
        // As the lowering does: a subnormal f32 angle is a zero.
        let (exponent, sign) = (b.const_u32(0x7f80_0000), b.const_u32(0x8000_0000));
        let field = b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, exponent]);
        let small = b.emit_res(OP_I_EQUAL, bool_ty, &[field, zero]);
        let signed_zero = b.emit_res(OP_BITWISE_AND, u32_ty, &[bits, sign]);
        let half = b.const_u32(TURNS_HALF);
        let is_half = b.emit_res(OP_BITWISE_AND, u32_ty, &[flags, half]);
        let is_half = b.emit_res(OP_I_NOT_EQUAL, bool_ty, &[is_half, zero]);
        let flush = small;
        let not_half = b.emit_res(OP_LOGICAL_NOT, bool_ty, &[is_half]);
        let flush = b.emit_res(OP_LOGICAL_AND, bool_ty, &[flush, not_half]);
        let bits = b.select(u32_ty, flush, signed_zero, bits);
        let angle = b.bitcast(f32_ty, bits);
        let mode = b.const_u32(TURNS_COSINE | TURNS_HALF);
        let mode = b.emit_res(OP_BITWISE_AND, u32_ty, &[flags, mode]);
        let r = b.func_call(f32_ty, function, &[angle, mode]);
        let r = b.bitcast(u32_ty, r);
        b.store(slot, r);
        b.ret();
        b.finish(entry)
    }

    #[test]
    fn the_turns_kernel_is_valid_spirv() {
        use crate::spirv::tests::{assert_spirv_valid, words_to_bytes};
        assert_spirv_valid(&words_to_bytes(&kernel()));
    }
}
