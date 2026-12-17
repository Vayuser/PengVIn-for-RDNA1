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

struct Emit<'b> {
    b: &'b mut Builder,
    u32_ty: u32,
    bool_ty: u32,
    f32_ty: u32,
    carry_ty: u32,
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
    fn pick(&mut self, cond: u32, a: u32, b: u32) -> u32 {
        let t = self.u32_ty;
        self.b.select(t, cond, a, b)
    }
    fn pair(&mut self, op: u32, a: u32, b: u32) -> (u32, u32) {
        let (ct, ut) = (self.carry_ty, self.u32_ty);
        let r = self.b.emit_res(op, ct, &[a, b]);
        (self.b.composite_extract(ut, r, 0), self.b.composite_extract(ut, r, 1))
    }
    /// `a * b`: (low word, high word).
    fn mul(&mut self, a: u32, b: u32) -> (u32, u32) {
        self.pair(OP_U_MUL_EXTENDED, a, b)
    }
    /// `a + b`: (sum, carry).
    fn add(&mut self, a: u32, b: u32) -> (u32, u32) {
        self.pair(OP_I_ADD_CARRY, a, b)
    }
    /// The 128-bit product of two u64 as (low, high) words, little end first.
    fn mul128(&mut self, [b0, b1]: [u32; 2], [u0, u1]: [u32; 2]) -> [u32; 4] {
        let (l00, h00) = self.mul(b0, u0);
        let (l01, h01) = self.mul(b0, u1);
        let (l10, h10) = self.mul(b1, u0);
        let (l11, h11) = self.mul(b1, u1);
        let (s, ca) = self.add(h00, l01);
        let (r1, cb) = self.add(s, l10);
        let carry1 = self.op(OP_I_ADD, ca, cb);
        let (t, ca) = self.add(h01, h10);
        let (t, cb) = self.add(t, l11);
        let (r2, cc) = self.add(t, carry1);
        let carry2 = self.op(OP_I_ADD, ca, cb);
        let carry2 = self.op(OP_I_ADD, carry2, cc);
        let r3 = self.op(OP_I_ADD, h11, carry2);
        [l00, r1, r2, r3]
    }
    /// `a - b` of two u64 that does not go below zero.
    fn sub64(&mut self, [a0, a1]: [u32; 2], [b0, b1]: [u32; 2]) -> [u32; 2] {
        let (r0, borrow) = self.pair(OP_I_SUB_BORROW, a0, b0);
        let r1 = self.op(OP_I_SUB, a1, b1);
        [r0, self.op(OP_I_SUB, r1, borrow)]
    }
    fn const64(&mut self, v: u64) -> [u32; 2] {
        [self.c(v as u32), self.c((v >> 32) as u32)]
    }
    fn pick64(&mut self, cosine: u32, cos: u64, sin: u64) -> [u32; 2] {
        let [c0, c1] = self.const64(cos);
        let [s0, s1] = self.const64(sin);
        [self.pick(cosine, c0, s0), self.pick(cosine, c1, s1)]
    }
    fn shr(&mut self, x: u32, s: u32) -> u32 {
        self.op(OP_SHIFT_RIGHT_LOGICAL, x, s)
    }
    fn shl(&mut self, x: u32, s: u32) -> u32 {
        self.op(OP_SHIFT_LEFT_LOGICAL, x, s)
    }
    /// The word of `x`'s three at index `w` (0, 1 or 2; 0 past them).
    fn word(&mut self, x: [u32; 3], w: u32) -> u32 {
        let (one, two) = (self.c(1), self.c(2));
        let zero = self.c(0);
        let is0 = self.test(OP_I_EQUAL, w, zero);
        let is1 = self.test(OP_I_EQUAL, w, one);
        let is2 = self.test(OP_I_EQUAL, w, two);
        let hi = self.pick(is2, x[2], zero);
        let mid = self.pick(is1, x[1], hi);
        self.pick(is0, x[0], mid)
    }

    fn body(&mut self, angle: u32, flags: u32) -> u32 {
        let (u32_ty, bool_ty, f32_ty) = (self.u32_ty, self.bool_ty, self.f32_ty);
        let zero = self.c(0);
        let one = self.c(1);
        let cos_flag = self.c(TURNS_COSINE);
        let half_flag = self.c(TURNS_HALF);
        let cosine = self.op(OP_BITWISE_AND, flags, cos_flag);
        let cosine = self.test(OP_I_NOT_EQUAL, cosine, zero);
        let half = self.op(OP_BITWISE_AND, flags, half_flag);
        let half = self.test(OP_I_NOT_EQUAL, half, zero);

        let whole = self.b.glsl(f32_ty, GLSL_ROUND_EVEN, &[angle]);
        let turn = self.b.emit_res(OP_F_SUB, f32_ty, &[angle, whole]);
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
        let left = self.b.emit_res(OP_F_SUB, f32_ty, &[quarter, size]);
        let left_size = self.b.glsl(f32_ty, GLSL_F_ABS, &[left]);
        let rest = self.b.emit_res(OP_F_SUB, f32_ty, &[half_turn, size]);
        let n = self.b.select(f32_ty, middle, left_size, rest);
        let n = self.b.select(f32_ty, near, size, n);
        let other = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[cosine]);
        let use_cos = self.b.select(bool_ty, middle, other, cosine);

        let bits = self.b.bitcast(u32_ty, n);
        let mask = self.c(0x7f_ffff);
        let hidden = self.c(0x80_0000);
        let field = self.c(23);
        let fraction = self.op(OP_BITWISE_AND, bits, mask);
        let m = self.op(OP_BITWISE_OR, fraction, hidden);
        let exponent = self.op(OP_SHIFT_RIGHT_LOGICAL, bits, field);
        let is_zero = self.test(OP_I_EQUAL, exponent, zero);
        let m = self.pick(is_zero, zero, m);
        let bias = self.c(150);
        let e = self.op(OP_I_SUB, exponent, bias);

        let (q0, q1) = self.mul(m, m);
        let e2 = self.op(OP_I_ADD, e, e);
        let sixty_four = self.c(64);
        let shift = self.op(OP_I_ADD, e2, sixty_four);
        let thirty_one = self.c(31);
        let thirty_two = self.c(32);
        let left_shift = self.test(OP_S_GREATER_THAN_EQUAL, shift, zero);
        let s_l = self.b.glsl(u32_ty, GLSL_U_MIN, &[shift, thirty_one]);
        let lo_l = self.shl(q0, s_l);
        let hi_l = self.shl(q1, s_l);
        let q0_half = self.shr(q0, one);
        let back = self.op(OP_I_SUB, thirty_one, s_l);
        let spill = self.shr(q0_half, back);
        let hi_l = self.op(OP_BITWISE_OR, hi_l, spill);
        let t = self.op(OP_I_SUB, zero, shift);
        let t_a = self.b.glsl(u32_ty, GLSL_U_MIN, &[t, thirty_one]);
        let lo_r = self.shr(q0, t_a);
        let q1_twice = self.shl(q1, one);
        let back = self.op(OP_I_SUB, thirty_one, t_a);
        let spill = self.shl(q1_twice, back);
        let lo_r = self.op(OP_BITWISE_OR, lo_r, spill);
        let hi_r = self.shr(q1, t_a);
        let t_less = self.op(OP_I_SUB, t, thirty_two);
        let t_b = self.b.glsl(u32_ty, GLSL_U_MIN, &[t_less, thirty_one]);
        let lo_far = self.shr(q1, t_b);
        let within_word = self.test(OP_U_LESS_THAN, t, thirty_two);
        let within = self.test(OP_U_LESS_THAN, t, sixty_four);
        let lo_r = self.pick(within_word, lo_r, lo_far);
        let hi_r = self.pick(within_word, hi_r, zero);
        let lo_r = self.pick(within, lo_r, zero);
        let hi_r = self.pick(within, hi_r, zero);
        let u = [self.pick(left_shift, lo_l, lo_r), self.pick(left_shift, hi_l, hi_r)];

        let mut b = self.pick64(use_cos, COS_C[10], SIN_C[10]);
        for k in (1..10).rev() {
            let [_, _, p2, p3] = self.mul128(b, u);
            let c = self.pick64(use_cos, COS_C[k], SIN_C[k]);
            b = self.sub64(c, [p2, p3]);
        }
        let [_, p1, p2, p3] = self.mul128(b, u);
        let (four, twenty_eight) = (self.c(4), self.c(28));
        let a = self.shr(p1, twenty_eight);
        let bb = self.shl(p2, four);
        let lo = self.op(OP_BITWISE_OR, a, bb);
        let a = self.shr(p2, twenty_eight);
        let bb = self.shl(p3, four);
        let hi = self.op(OP_BITWISE_OR, a, bb);
        let k = self.pick64(use_cos, ONE, SIN_C0);
        let [r0, r1] = self.sub64(k, [lo, hi]);

        let big_m = self.pick(use_cos, one, m);
        let (x0, h0) = self.mul(big_m, r0);
        let (l1, h1) = self.mul(big_m, r1);
        let (x1, carry) = self.add(h0, l1);
        let x2 = self.op(OP_I_ADD, h1, carry);
        let sixty_one = self.c(61);
        let sine_k = self.op(OP_I_SUB, sixty_one, e);
        let k = self.pick(use_cos, sixty_one, sine_k);

        let msb0 = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[x0]);
        let msb1 = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[x1]);
        let msb2 = self.b.glsl(u32_ty, GLSL_FIND_U_MSB, &[x2]);
        let thirty_three = self.c(33);
        let sixty_five = self.c(65);
        let l0 = self.op(OP_I_ADD, msb0, one);
        let l1 = self.op(OP_I_ADD, msb1, thirty_three);
        let l2 = self.op(OP_I_ADD, msb2, sixty_five);
        let has1 = self.test(OP_I_NOT_EQUAL, x1, zero);
        let has2 = self.test(OP_I_NOT_EQUAL, x2, zero);
        let length = self.pick(has1, l1, l0);
        let length = self.pick(has2, l2, length);
        let exp = self.op(OP_I_SUB, length, one);
        let exp = self.op(OP_I_SUB, exp, k);
        let (p16, p32) = (self.c(10), self.c(23));
        let (min16, min32) = (self.c((-14i32) as u32), self.c((-126i32) as u32));
        let kept = self.pick(half, p16, p32);
        let emin = self.pick(half, min16, min32);
        let normal = self.test(OP_S_GREATER_THAN_EQUAL, exp, emin);
        let floor = self.pick(normal, exp, emin);
        let quantum = self.op(OP_I_SUB, floor, kept);
        let s = self.op(OP_I_ADD, quantum, k);
        let five = self.c(5);
        let w = self.shr(s, five);
        let bit = self.op(OP_BITWISE_AND, s, thirty_one);
        let x = [x0, x1, x2];
        let low_word = self.word(x, w);
        let w1 = self.op(OP_I_ADD, w, one);
        let high_word = self.word(x, w1);
        let q = self.shr(low_word, bit);
        let high_word = self.shl(high_word, one);
        let back = self.op(OP_I_SUB, thirty_one, bit);
        let spill = self.shl(high_word, back);
        let q = self.op(OP_BITWISE_OR, q, spill);
        let t = self.op(OP_I_SUB, s, one);
        let wt = self.shr(t, five);
        let bt = self.op(OP_BITWISE_AND, t, thirty_one);
        let word_t = self.word(x, wt);
        let at = self.shr(word_t, bt);
        let round_bit = self.op(OP_BITWISE_AND, at, one);
        let below = self.shl(one, bt);
        let below = self.op(OP_I_SUB, below, one);
        let below = self.op(OP_BITWISE_AND, word_t, below);
        let sticky = self.test(OP_I_NOT_EQUAL, below, zero);
        let past0 = self.test(OP_U_GREATER_THAN_EQUAL, wt, one);
        let x0_set = self.test(OP_I_NOT_EQUAL, x0, zero);
        let past0 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[past0, x0_set]);
        let two = self.c(2);
        let past1 = self.test(OP_U_GREATER_THAN_EQUAL, wt, two);
        let x1_set = self.test(OP_I_NOT_EQUAL, x1, zero);
        let past1 = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[past1, x1_set]);
        let sticky = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[sticky, past0]);
        let sticky = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[sticky, past1]);
        let odd = self.op(OP_BITWISE_AND, q, one);
        let odd = self.test(OP_I_NOT_EQUAL, odd, zero);
        let tie_up = self.b.emit_res(OP_LOGICAL_OR, bool_ty, &[sticky, odd]);
        let round_set = self.test(OP_I_NOT_EQUAL, round_bit, zero);
        let up = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[round_set, tie_up]);
        let step = self.pick(up, one, zero);
        let q = self.op(OP_I_ADD, q, step);
        let biased = self.op(OP_I_SUB, exp, emin);
        let biased = self.shl(biased, p32);
        let as_f32 = self.op(OP_I_ADD, biased, q);
        let as_f32 = self.pick(normal, as_f32, zero);
        let as_f32 = self.b.bitcast(f32_ty, as_f32);
        let one_twenty_seven = self.c(127);
        let scale = self.op(OP_I_ADD, quantum, one_twenty_seven);
        let scale = self.shl(scale, p32);
        let scale = self.b.bitcast(f32_ty, scale);
        let qf = self.b.emit_res(OP_CONVERT_U_TO_F, f32_ty, &[q]);
        let as_f16 = self.b.emit_res(OP_F_MUL, f32_ty, &[qf, scale]);
        let v = self.b.select(f32_ty, half, as_f16, as_f32);
        let sine = self.b.emit_res(OP_LOGICAL_NOT, bool_ty, &[use_cos]);
        let m_zero = self.test(OP_I_EQUAL, m, zero);
        let nothing = self.b.emit_res(OP_LOGICAL_AND, bool_ty, &[sine, m_zero]);
        let v = self.b.select(f32_ty, nothing, fzero, v);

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
    let (u32_ty, bool_ty, f32_ty, carry_ty) = (b.ty_u32(), b.ty_bool(), b.ty_f32(), b.ty_carry_result());
    Emit { b, u32_ty, bool_ty, f32_ty, carry_ty }
}

pub(crate) fn write_turns_inline(b: &mut Builder, angle: u32, flags: u32) -> u32 {
    emit(b).body(angle, flags)
}

pub(crate) fn write_turns_function(b: &mut Builder) -> u32 {
    let (u32_ty, f32_ty) = (b.ty_u32(), b.ty_f32());
    let (interrupted, params) = b.begin_helper_function(f32_ty, &[f32_ty, u32_ty], FUNC_CONTROL_NONE);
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

    /// The kernel through spirv-val, when it is installed; with `TURNS_KERNEL=FILE`, written there.
    #[test]
    fn the_turns_kernel_is_valid_spirv() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let words = kernel();
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        if let Some(path) = std::env::var_os("TURNS_KERNEL") {
            std::fs::write(path, &bytes).unwrap();
        }
        let spawned = Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => return eprintln!("spirv-val not run: {e}"),
        };
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
