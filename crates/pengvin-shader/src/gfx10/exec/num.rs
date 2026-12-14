const DIV_INVALID_F64: f64 = f64::from_bits(0xfff8_0000_0000_0000);

fn exp_field64(x: f64) -> i32 {
    ((x.to_bits() >> 52) & 0x7ff) as i32
}

fn pow2_f64(exp: i32) -> f64 {
    f64::from_bits(((1023 + exp) as u64) << 52)
}

// GFX10 boundaries measured with native RDNA2 instructions in RNE with f64
// denormals enabled. Use encoded exponents, including zero and subnormals.
pub fn div_scale64(src: f64, den: f64, num: f64, src_is_den: bool) -> (f64, bool) {
    let d = exp_field64(den);
    let n = exp_field64(num);
    let gap = n - d;
    let scale = if gap >= 768 {
        if src_is_den { 128 } else { 0 }
    } else if gap <= -768 {
        if d >= 2045 {
            if src_is_den { -128 } else { 0 }
        } else if src_is_den { 0 } else { 128 }
    } else if d >= 2045 {
        -128
    } else if n <= 53 || d == 0 {
        128
    } else {
        0
    };
    let out = if den == 0.0 || num == 0.0 {
        DIV_INVALID_F64
    } else if scale == 0 || !src.is_finite() {
        src
    } else {
        src * pow2_f64(scale)
    };
    (out, gap.abs() >= 768)
}

fn scale_exact64(x: f64, exp: i32) -> Option<f64> {
    let y = x * pow2_f64(exp);
    (y * pow2_f64(-exp) == x).then_some(y)
}

// Apply the scale to the exact multiply-add before rounding. If neither
// operand distribution nor the addend scale is exact in host f64, use
// an exact accumulator instead of reporting a double-rounded answer.
pub fn div_fmas64(a: f64, b: f64, c: f64, scale: bool) -> f64 {
    if !scale || !(a.is_finite() && b.is_finite() && c.is_finite()) {
        return a.mul_add(b, c);
    }
    let exp = if exp_field64(c) > 1023 { 128 } else { -128 };
    if let Some(scaled_c) = scale_exact64(c, exp) {
        for left in [exp, 0, exp / 2] {
            if let (Some(a), Some(b)) = (scale_exact64(a, left), scale_exact64(b, exp - left)) {
                return a.mul_add(b, scaled_c);
            }
        }
    }
    fma_scaled_finite64(a, b, c, exp)
}

// The exact product has at most 106 significant bits, but its position can
// span from its smallest bit at 2^-2148 to its largest at 2^2047. Only use
// this accumulator when a host binary64 cannot exactly pre-scale an operand.
fn fma_scaled_finite64(a: f64, b: f64, c: f64, scale: i32) -> f64 {
    const WORDS: usize = 66;
    const BASE_EXP: i32 = -2148;
    const MANTISSA: u64 = (1 << 52) - 1;
    fn parts(x: f64) -> (u128, i32, bool) {
        let field = exp_field64(x);
        let mantissa = x.to_bits() & MANTISSA;
        let integer = if field == 0 { mantissa } else { (1 << 52) | mantissa };
        (u128::from(integer), field.max(1) - 1075, x.is_sign_negative())
    }
    fn shifted(integer: u128, exp: i32) -> [u64; WORDS] {
        let shift = (exp - BASE_EXP) as usize;
        let (word, bit) = (shift / 64, shift % 64);
        let (lo, hi) = (integer as u64, (integer >> 64) as u64);
        let mut out = [0; WORDS];
        out[word] = lo << bit;
        out[word + 1] = hi << bit;
        if bit != 0 {
            out[word + 1] |= lo >> (64 - bit);
            if hi >> (64 - bit) != 0 {
                out[word + 2] = hi >> (64 - bit);
            }
        }
        out
    }
    let (am, ae, an) = parts(a);
    let (bm, be, bn) = parts(b);
    let (cm, ce, cn) = parts(c);
    let mut product = shifted(am * bm, ae + be);
    let mut addend = shifted(cm, ce);
    let mut negative = an ^ bn;
    let subtraction = negative != cn;
    if subtraction && product.iter().rev().cmp(addend.iter().rev()).is_lt() {
        std::mem::swap(&mut product, &mut addend);
        negative = cn;
    }
    let mut carry = false;
    for (a, b) in product.iter_mut().zip(addend) {
        let (value, next) = if subtraction { a.overflowing_sub(b) } else { a.overflowing_add(b) };
        let (value, last) = if subtraction { value.overflowing_sub(u64::from(carry)) }
                            else { value.overflowing_add(u64::from(carry)) };
        *a = value;
        carry = next || last;
    }
    let sign = u64::from(negative) << 63;
    let Some(index) = product.iter().rposition(|&x| x != 0) else {
        return f64::from_bits(if subtraction { 0 } else { sign });
    };
    let top = index * 64 + 63 - product[index].leading_zeros() as usize;
    let exponent = BASE_EXP + scale + top as i32;
    if exponent > 1023 {
        return f64::from_bits(sign | f64::INFINITY.to_bits());
    }
    let kept = (top as i32 - 52).max(-1074 - BASE_EXP - scale) as usize;
    if kept > top + 1 {
        return f64::from_bits(sign);
    }
    let get = |bit: usize| product.get(bit / 64).copied().unwrap_or(0) >> (bit % 64);
    let low_word = get(kept);
    let next_word = if kept.is_multiple_of(64) { 0 } else { get(kept.div_ceil(64) * 64) << (64 - kept % 64) };
    let mut mantissa = low_word | next_word;
    let round_bit = kept - 1;
    let sticky = product[..round_bit / 64].iter().any(|&x| x != 0)
        || product[round_bit / 64] & ((1_u64 << (round_bit % 64)) - 1) != 0;
    if get(round_bit) & 1 != 0 && (sticky || mantissa & 1 != 0) {
        mantissa += 1;
    }
    // Adding the implicit bit is also what carries a rounded significand
    // into the next exponent, including subnormal to normal and overflow.
    let field = if exponent >= -1022 { (exponent + 1022) as u64 } else { 0 };
    f64::from_bits(sign | ((field << 52) + mantissa))
}

/// The numerator's exponent field more than 1075 below the denominator's: the quotient is below
/// every denormal, and `v_div_fixup_f64` writes a signed zero whatever the estimate.
pub fn fixup_underflows(den: f64, num: f64) -> bool {
    let field = |x: f64| (x.to_bits() >> 52 & 0x7FF) as i32;
    field(num) - field(den) < -1075
}

pub fn div_fixup64(estimate: f64, den: f64, num: f64) -> f64 {
    let sign = f64::from_bits((den.to_bits() ^ num.to_bits()) & (1 << 63));
    if num.is_nan() {
        num
    } else if den.is_nan() {
        den
    } else if (den == 0.0 && num == 0.0) || (den.is_infinite() && num.is_infinite()) {
        DIV_INVALID_F64
    } else if den == 0.0 || num.is_infinite() {
        f64::INFINITY.copysign(sign)
    } else if num == 0.0 || den.is_infinite() || fixup_underflows(den, num) {
        0.0_f64.copysign(sign)
    } else if estimate.is_nan() {
        f64::INFINITY.copysign(sign)
    } else {
        estimate.copysign(sign)
    }
}

pub fn f16_to_f32(h: u16) -> f32 {
    let s = u32::from(h >> 15) << 31;
    let e = u32::from(h >> 10) & 0x1F;
    let m = u32::from(h) & 0x3FF;
    let bits = match (e, m) {
        (0, 0) => s,
        (0, _) => {
            let shift = m.leading_zeros() - 21;
            s | (113 - shift) << 23 | (m << shift & 0x3FF) << 13
        }
        (31, _) => s | 0x7F80_0000 | m << 13,
        _ => s | (e + 112) << 23 | m << 13,
    };
    f32::from_bits(bits)
}

pub fn f64_to_f16(x: f64, toward_zero: bool) -> u16 {
    let bits = x.to_bits();
    let s = ((bits >> 63) as u16) << 15;
    let e = ((bits >> 52) & 0x7FF) as i32;
    let frac = bits & ((1 << 52) - 1);
    if e == 0x7FF {
        return if frac == 0 { s | 0x7C00 } else { s | 0x7E00 | (frac >> 42) as u16 };
    }
    if e == 0 && frac == 0 {
        return s;
    }
    let (mut exp, man) = if e == 0 { (-1022, frac) } else { (e - 1023, frac | 1 << 52) };
    let shift = if exp >= -14 { 42 } else { 42 + (-14 - exp) };
    let (mut q, rem, half) = if shift >= 64 {
        (0u64, 1u64, 2u64)
    } else {
        (man >> shift, man & ((1 << shift) - 1), 1u64 << (shift - 1))
    };
    if !toward_zero && (rem > half || rem == half && q & 1 == 1) {
        q += 1;
    }
    if exp < -14 {
        return s | q as u16;
    }
    if q == 0x800 {
        q = 0x400;
        exp += 1;
    }
    if exp > 15 {
        return s | if toward_zero { 0x7BFF } else { 0x7C00 };
    }
    s | ((exp + 15) as u16) << 10 | (q as u16 & 0x3FF)
}

pub fn fma_odd(x: f64, y: f64, z: f64) -> f64 {
    let p = x * y;
    let s = p + z;
    if !s.is_finite() || s.to_bits() & 1 == 1 {
        return s;
    }
    let t = s - p;
    let rest = (p - (s - t)) + (z - t);
    if rest == 0.0 {
        return s;
    }
    f64::from_bits(if (rest > 0.0) == (s > 0.0) { s.to_bits() + 1 } else { s.to_bits() - 1 })
}

pub fn f32_to_f16(x: f32, toward_zero: bool) -> u16 {
    f64_to_f16(f64::from(x), toward_zero)
}

pub fn subnormal32(bits: u32) -> bool {
    bits & 0x7F80_0000 == 0 && bits & 0x007F_FFFF != 0
}

pub fn flush32(bits: u32) -> u32 {
    if subnormal32(bits) { bits & 0x8000_0000 } else { bits }
}

pub fn flushed(x: f32) -> f32 {
    f32::from_bits(flush32(x.to_bits()))
}

pub fn settled(value: f32, exact: f64) -> f32 {
    if exact != 0.0 && exact.abs() < f64::from(f32::MIN_POSITIVE) { f32::from_bits(value.to_bits() & 0x8000_0000) } else { flushed(value) }
}

/// A double narrowed to single precision with single denormals flushed. The flush follows
/// rounding to 24 bits with the exponent unbounded: what rounds up to the smallest normal stays.
pub fn narrowed(x: f64) -> f32 {
    let min = f64::from(f32::MIN_POSITIVE);
    if x != 0.0 && x.abs() < min {
        // Scaled by 2^64 the value is a normal single, rounded to 24 bits by the cast.
        let scale = 2f64.powi(64);
        let r = if f64::from((x.abs() * scale) as f32) < min * scale { 0.0 } else { f32::MIN_POSITIVE };
        return r.copysign(x as f32);
    }
    flushed(x as f32)
}

pub fn clamp01(x: f64) -> f64 {
    if x > 0.0 { x.min(1.0) } else { 0.0 }
}

pub fn nan32(bits: u32) -> bool {
    bits & 0x7FFF_FFFF > 0x7F80_0000
}

pub fn nan16(bits: u16) -> bool {
    bits & 0x7FFF > 0x7C00
}

pub fn class32(bits: u32) -> u32 {
    let neg = bits >> 31 == 1;
    let e = bits >> 23 & 0xFF;
    let m = bits & 0x007F_FFFF;
    let bit = match (e, m) {
        (0xFF, 0) => {
            if neg {
                2
            } else {
                9
            }
        }
        (0xFF, _) => {
            if m >> 22 == 1 {
                1
            } else {
                0
            }
        }
        (0, 0) => {
            if neg {
                5
            } else {
                6
            }
        }
        (0, _) => {
            if neg {
                4
            } else {
                7
            }
        }
        _ => {
            if neg {
                3
            } else {
                8
            }
        }
    };
    1 << bit
}

pub fn class16(bits: u16) -> u32 {
    let neg = bits >> 15 == 1;
    let e = bits >> 10 & 0x1F;
    let m = bits & 0x3FF;
    let bit = match (e, m) {
        (0x1F, 0) => {
            if neg {
                2
            } else {
                9
            }
        }
        (0x1F, _) => {
            if m >> 9 == 1 {
                1
            } else {
                0
            }
        }
        (0, 0) => {
            if neg {
                5
            } else {
                6
            }
        }
        (0, _) => {
            if neg {
                4
            } else {
                7
            }
        }
        _ => {
            if neg {
                3
            } else {
                8
            }
        }
    };
    1 << bit
}

pub fn min32(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() {
        a
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { a } else { b }
    } else if a < b {
        a
    } else {
        b
    }
}

pub fn max32(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() {
        a
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { b } else { a }
    } else if a > b {
        a
    } else {
        b
    }
}

pub fn rndne32(x: f32) -> f32 {
    x.round_ties_even()
}

pub fn f32_to_i32(x: f32) -> i32 {
    x as i32
}

/// `v_cvt_flr_i32_f32` and `v_cvt_rpi_i32_f32`: the floor of `x + bias`, taken exactly and
/// saturated, a NaN by its sign where `v_cvt_i32_f32` gives zero.
pub fn floor_to_i32(x: f32, bias: f64) -> i32 {
    if x.is_nan() {
        if x.is_sign_negative() { i32::MIN } else { i32::MAX }
    } else {
        (f64::from(x) + bias).floor() as i32
    }
}

pub fn f32_to_u32(x: f32) -> u32 {
    x as u32
}

pub fn wqm(mask: u64) -> u64 {
    let mut out = 0;
    for q in 0..16 {
        if mask >> (4 * q) & 0xF != 0 {
            out |= 0xF << (4 * q);
        }
    }
    out
}

pub fn fold(h: u32, w: u32) -> u32 {
    let h = (h ^ w).wrapping_mul(0x9E37_79B1);
    h ^ h >> 15
}

pub fn mix(x: u32) -> u32 {
    let x = (x ^ x >> 16).wrapping_mul(0x85EB_CA6B);
    let x = (x ^ x >> 13).wrapping_mul(0xC2B2_AE35);
    x ^ x >> 16
}

pub fn unit(h: u32) -> u32 {
    ((mix(h) >> 8) as f32 * (1.0 / 16_777_216.0)).to_bits()
}
