use super::asm::{Arg, DWORD, Mods, Sdwa, assemble, assemble_sdwa, program};
use crate::gfx10::exec::{EXEC, Host, Machine, Program, VCC, Wave};
use std::cmp::Ordering::{self, Equal, Greater, Less};

type FloatCompare = (&'static str, fn(Option<Ordering>) -> bool);

/// The `v_cmp_*_f*` compares, by suffix, on the order of the two values, as the ISA defines them:
/// `None` is unordered, a NaN on either side, so `lg` is false and every `n*` true on a NaN.
const FLOAT_COMPARES: [FloatCompare; 16] = [
    ("lt", |o| o == Some(Less)),
    ("eq", |o| o == Some(Equal)),
    ("le", |o| matches!(o, Some(Less | Equal))),
    ("gt", |o| o == Some(Greater)),
    ("lg", |o| matches!(o, Some(Less | Greater))),
    ("ge", |o| matches!(o, Some(Greater | Equal))),
    ("o", |o| o.is_some()),
    ("u", |o| o.is_none()),
    ("nge", |o| !matches!(o, Some(Greater | Equal))),
    ("nlg", |o| !matches!(o, Some(Less | Greater))),
    ("ngt", |o| o != Some(Greater)),
    ("nle", |o| !matches!(o, Some(Less | Equal))),
    ("neq", |o| o != Some(Equal)),
    ("nlt", |o| o != Some(Less)),
    ("f", |_| false),
    ("tru", |_| true),
];

fn f32_compare<const K: usize>(x: u32, y: u32) -> bool {
    (FLOAT_COMPARES[K].1)(f(x).partial_cmp(&f(y)))
}

fn f16_compare<const K: usize>(x: u32, y: u32) -> bool {
    (FLOAT_COMPARES[K].1)(half(x).partial_cmp(&half(y)))
}

macro_rules! by_order {
    ($compare:ident) => {
        [
            $compare::<0>, $compare::<1>, $compare::<2>, $compare::<3>, $compare::<4>, $compare::<5>, $compare::<6>, $compare::<7>,
            $compare::<8>, $compare::<9>, $compare::<10>, $compare::<11>, $compare::<12>, $compare::<13>, $compare::<14>, $compare::<15>,
        ]
    };
}

pub const INTS: &[u32] = &[
    0, 1, 2, 3, 4, 7, 8, 15, 16, 17, 23, 24, 31, 32, 33, 63, 64, 0x7f, 0x80, 0xff, 0x100, 0x7fff, 0x8000, 0xffff, 0x1_0000, 0xff_ffff, 0x100_0000,
    0x7fff_ffff, 0x8000_0000, 0x8000_0001, 0xffff_fffe, 0xffff_ffff, 0xaaaa_aaaa, 0x5555_5555, 0x1234_5678, 0xdead_beef, 0x0001_0003, 0xfffe_8001,
];

pub const FLOATS: &[u32] = &[
    0x0000_0000, 0x8000_0000, 0x3f80_0000, 0xbf80_0000, 0x3f00_0000, 0xbf00_0000, 0x4000_0000, 0xc000_0000, 0x3fc0_0000, 0xbfc0_0000, 0x4020_0000,
    0xc020_0000, 0x3dcc_cccd, 0x3eaa_aaab, 0x4049_0fdb, 0x4b80_0000, 0x4b80_0001, 0x4f00_0000, 0x4f80_0000, 0xcf00_0000, 0xcf80_0000, 0x3eff_ffff,
    0x3f7f_ffff, 0x3f80_0001, 0x501502f9, 0xd01502f9, 0x477f_e000, 0x477f_f000, 0x42c8_0000, 0x437f_0000, 0x4380_0000, 0x7f7f_ffff, 0xff7f_ffff,
    0x7f80_0000, 0xff80_0000, 0x7fc0_0000, 0x0080_0000, 0x3a83_126f, 0x41a0_0000, 0xc1a0_0000, 0x3f4c_cccd, 0x4e80_0000, 0x0000_0001, 0x807f_ffff,
    0x0040_0000, 0x8080_0000, 0x00ff_ffff, 0xffff_ffff, 0x3800_0000, 0x3380_0000, 0x7f80_0001, 0xffa0_0000,
];

#[derive(Clone, Copy)]
pub enum Model {
    V1(fn(u32) -> u32),
    V2(fn(u32, u32) -> u32),
    V3(fn(u32, u32, u32) -> u32),
    Acc(fn(u32, u32, u32) -> u32),
    K(fn(u32, u32, u32) -> u32),
    Cmp(fn(u32, u32) -> bool),
    Cmpx(fn(u32, u32) -> bool),
    Carry(fn(u32, u32, bool) -> (u32, bool), bool),
    Mask(fn(u32, u32, bool) -> u32),
    S1(fn(u32) -> (u32, Option<bool>)),
    S2(fn(u32, u32) -> (u32, Option<bool>)),
    S2c(fn(u32, u32, bool) -> (u32, Option<bool>)),
    Sc(fn(u32, u32) -> bool),
    Sk(fn(u32, i16, bool) -> (u32, Option<bool>)),
    Sck(fn(u32, u16) -> bool),
    W1(fn(u64) -> (u64, Option<bool>)),
    W2(fn(u64, u64) -> (u64, Option<bool>)),
    W2c(fn(u64, u64, bool) -> (u64, Option<bool>)),
    Ws(fn(u64, u32) -> (u64, Option<bool>)),
    Wn(fn(u64) -> (u32, Option<bool>)),
    Wc(fn(u64, u64) -> bool),
    V64(fn(u32, u64) -> u64),
    Ds(fn(u32, u32) -> u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Values {
    Ints,
    Floats,
    Halves,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Close {
    Exact,
    Ulps(u32),
    Half(u32),
}

pub struct Row {
    pub name: &'static str,
    pub model: Model,
    pub values: Values,
    pub close: Close,
    pub toward_zero: bool,
    pub also: &'static [[u32; 3]],
}

fn flushed(bits: u32) -> u32 {
    if bits & 0x7f80_0000 == 0 { bits & 0x8000_0000 } else { bits }
}

fn f(bits: u32) -> f32 {
    f32::from_bits(flushed(bits))
}

fn b(value: f32) -> u32 {
    flushed(value.to_bits())
}

/// `v_sin_f32` or `v_cos_f32` of `x` as a host without RADV's turns computes it
/// (`Target::turns`): the lowering's own integer arithmetic on the CPU, rounded once. A card does
/// the same integer operations, so it computes the same bits.
pub fn lowered_turns(x: u32, cosine: bool) -> u32 {
    let a = f(x);
    if a.is_nan() { x } else { b(crate::spirv::turns_fixed(a, cosine, false)) }
}

fn tiny(value: f32, exact: f64) -> u32 {
    if exact != 0.0 && exact.abs() < f64::from(f32::MIN_POSITIVE) { value.to_bits() & 0x8000_0000 } else { b(value) }
}

fn mul(x: u32, y: u32) -> u32 {
    tiny(f(x) * f(y), f64::from(f(x)) * f64::from(f(y)))
}

fn fma(x: u32, y: u32, z: u32) -> u32 {
    tiny(f(x).mul_add(f(y), f(z)), f64::from(f(x)).mul_add(f64::from(f(y)), f64::from(f(z))))
}

fn mad(x: u32, y: u32, z: u32) -> u32 {
    b(f(mul(x, y)) + f(z))
}

fn rcp(x: u32) -> u32 {
    tiny(1.0 / f(x), 1.0 / f64::from(f(x)))
}

fn nz(value: u32) -> (u32, Option<bool>) {
    (value, Some(value != 0))
}

fn plain(value: u32) -> (u32, Option<bool>) {
    (value, None)
}

fn nz64(value: u64) -> (u64, Option<bool>) {
    (value, Some(value != 0))
}

fn sext(value: u32, bits: u32) -> u32 {
    if bits == 0 {
        0
    } else if bits >= 32 {
        value
    } else {
        ((value << (32 - bits)) as i32 >> (32 - bits)) as u32
    }
}

fn low(bits: u32) -> u32 {
    if bits >= 32 { u32::MAX } else { (1 << bits) - 1 }
}

fn min_f(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

fn max_f(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

fn med3_f(a: f32, b: f32, c: f32) -> f32 {
    if a.is_nan() || b.is_nan() || c.is_nan() {
        min_f(min_f(a, b), c)
    } else {
        max_f(min_f(a, b), min_f(max_f(a, b), c))
    }
}

fn to_u32(x: f32) -> u32 {
    if x.is_nan() { 0 } else { x as u32 }
}

fn to_i32(x: f32) -> u32 {
    if x.is_nan() { 0 } else { x as i32 as u32 }
}

fn half(bits: u32) -> f32 {
    let h = bits & 0xffff;
    let (sign, exp, frac) = (h >> 15, h >> 10 & 0x1f, h & 0x3ff);
    let magnitude = match exp {
        0 => frac as f32 * 2f32.powi(-24),
        31 if frac == 0 => f32::INFINITY,
        31 => return f32::from_bits(sign << 31 | 0x7f80_0000 | frac << 13),
        e => (1.0 + frac as f32 / 1024.0) * 2f32.powi(e as i32 - 15),
    };
    if sign == 1 { -magnitude } else { magnitude }
}

fn to_half(x: f32, toward_zero: bool) -> u32 {
    if x.is_nan() {
        return (x.to_bits() >> 16) & 0x8000 | 0x7e00 | (x.to_bits() >> 13 & 0x3ff);
    }
    wide_to_half(f64::from(x), toward_zero)
}

fn wide_to_half(x: f64, toward_zero: bool) -> u32 {
    let sign = ((x.to_bits() >> 48) & 0x8000) as u32;
    if x.is_nan() {
        return sign | 0x7e00;
    }
    let a = x.abs();
    if a.is_infinite() {
        return sign | 0x7c00;
    }
    if a == 0.0 {
        return sign;
    }
    let exp = a.log2().floor() as i32;
    let exp = if a < 2f64.powi(exp) { exp - 1 } else if a >= 2f64.powi(exp + 1) { exp + 1 } else { exp };
    let (unit, biased) = if exp < -14 { (2f64.powi(-24), 0) } else { (2f64.powi(exp - 10), exp + 15) };
    let scaled = a / unit;
    let mut steps = scaled.floor() as u64;
    let rest = scaled - steps as f64;
    if !toward_zero && (rest > 0.5 || (rest == 0.5 && steps & 1 == 1)) {
        steps += 1;
    }
    let mut bits = if biased == 0 { steps } else { (biased as u64) << 10 | (steps - 1024) };
    if biased != 0 && steps == 2048 {
        bits = (biased as u64 + 1) << 10;
    }
    if bits >= 0x7c00 {
        bits = if toward_zero { 0x7bff } else { 0x7c00 };
    }
    sign | bits as u32
}

fn h2(bits: u32, op: fn(f32, f32) -> f32, other: u32) -> u32 {
    to_half(op(half(bits), half(other)), false)
}

fn h2z(bits: u32, op: fn(f64, f64) -> f64, other: u32) -> u32 {
    wide_to_half(op(f64::from(half(bits)), f64::from(half(other))), true)
}

fn parts(x: f64) -> (bool, u128, i32) {
    let bits = x.to_bits();
    let mantissa = u128::from(bits & ((1 << 52) - 1) | 1 << 52);
    let low = mantissa.trailing_zeros();
    (bits >> 63 == 1, mantissa >> low, (bits >> 52 & 0x7ff) as i32 - 1075 + low as i32)
}

fn fma_to_half(x: f64, y: f64, z: f64, toward_zero: bool) -> u32 {
    if !(x.is_finite() && y.is_finite() && z.is_finite()) || x == 0.0 || y == 0.0 || z == 0.0 {
        return wide_to_half(x.mul_add(y, z), toward_zero);
    }
    let ((xn, xm, xe), (yn, ym, ye), (zn, zm, ze)) = (parts(x), parts(y), parts(z));
    let (pn, pm, pe) = (xn != yn, xm * ym, xe + ye);
    let signed = |negative: bool, m: u128| if negative { -(m as i128) } else { m as i128 };
    let apart = pe.abs_diff(ze);
    let (sum, exp) = if apart <= 70 {
        let low = pe.min(ze);
        (signed(pn, pm << (pe - low)) + signed(zn, zm << (ze - low)), low)
    } else if pe > ze {
        (signed(pn, pm << 60) + signed(zn, 1), pe - 60)
    } else {
        (signed(zn, zm << 60) + signed(pn, 1), ze - 60)
    };
    let (sign, n) = (if sum < 0 { 0x8000 } else { 0 }, sum.unsigned_abs());
    if n == 0 {
        return 0;
    }
    let top = 127 - n.leading_zeros() as i32 + exp;
    let (unit, biased) = if top < -14 { (-24, 0) } else { (top - 10, (top + 15) as u64) };
    let down = unit - exp;
    let (mut steps, rest) = match down {
        ..=0 => ((n << -down) as u64, std::cmp::Ordering::Less),
        1..=127 => ((n >> down) as u64, (n & ((1 << down) - 1)).cmp(&(1 << (down - 1)))),
        _ => (0, std::cmp::Ordering::Less),
    };
    let inexact = down > 0 && (down > 127 || n & ((1 << down) - 1) != 0);
    if !toward_zero && inexact && (rest.is_gt() || rest.is_eq() && steps & 1 == 1) {
        steps += 1;
    }
    let bits = if biased == 0 { steps } else { (biased << 10) + (steps - 1024) };
    sign | if bits >= 0x7c00 { if toward_zero { 0x7bff } else { 0x7c00 } } else { bits as u32 }
}

fn mix(x: u32, y: u32, z: u32, toward_zero: bool) -> u32 {
    fma_to_half(f64::from(f(x)), f64::from(f(y)), f64::from(f(z)), toward_zero)
}

fn fma_half(x: u32, y: u32, z: u32, toward_zero: bool) -> u32 {
    fma_to_half(f64::from(half(x)), f64::from(half(y)), f64::from(half(z)), toward_zero)
}

const MIX_BETWEEN: &[[u32; 3]] = &[
    [0x3380_0000, 0x3380_0000, 0xbf80_0000],
    [0x3380_0000, 0xb380_0000, 0x3f80_0000],
    [0x3380_0000, 0x3380_0000, 0x3f80_1000],
    [0x3380_0000, 0xb380_0000, 0xbf80_1000],
    [0x3380_0000, 0xb380_0000, 0x3f80_1000],
    [0x3380_0000, 0x3380_0000, 0xbf80_1000],
];

const FMA_FAR: &[[u32; 3]] = &[
    [0x8001, 0x0001, 0x7800],
    [0x0001, 0x0001, 0x7800],
    [0x0001, 0x0001, 0xf800],
    [0x8001, 0x0001, 0xf800],
    [0x8001, 0x0001, 0x7bff],
    [0x0001, 0x0001, 0x7bff],
    [0x0001, 0x8001, 0x3c00],
    [0x0001, 0x0001, 0xbc00],
    [0x83ff, 0x0002, 0x7801],
    [0x0400, 0x0001, 0xf801],
];

fn sat_u8(x: f32) -> u32 {
    if x.is_nan() { 0 } else { x.clamp(0.0, 255.0).round_ties_even() as u32 }
}

fn cube(xb: u32, yb: u32, zb: u32) -> [u32; 4] {
    let (x, y, z) = (f(xb), f(yb), f(zb));
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let neg = |bits: u32| bits ^ 0x8000_0000;
    let twice = |v: f32| if v == 0.0 { 0 } else { b(2.0 * v) };
    let face = |negative: bool, at: f32| b(if negative { at + 1.0 } else { at });
    if az >= ax && az >= ay {
        [face(z < 0.0, 4.0), if z < 0.0 { neg(xb) } else { xb }, neg(yb), twice(z)]
    } else if ay >= ax {
        [face(y < 0.0, 2.0), xb, if y < 0.0 { neg(zb) } else { zb }, twice(y)]
    } else {
        [face(x < 0.0, 0.0), if x < 0.0 { zb } else { neg(zb) }, neg(yb), twice(x)]
    }
}

fn class(x: f32, mask: u32) -> bool {
    let bits = x.to_bits();
    kind(bits >> 31 == 1, bits >> 23 & 0xff, 0xff, bits & 0x7f_ffff, 22, mask)
}

fn class16(bits: u32, mask: u32) -> bool {
    kind(bits >> 15 & 1 == 1, bits >> 10 & 0x1f, 0x1f, bits & 0x3ff, 9, mask)
}

fn kind(negative: bool, exp: u32, top: u32, frac: u32, quiet: u32, mask: u32) -> bool {
    let kind = if exp == top && frac != 0 {
        if frac >> quiet == 1 { 1 } else { 0 }
    } else if exp == top {
        if negative { 2 } else { 9 }
    } else if exp == 0 && frac == 0 {
        if negative { 5 } else { 6 }
    } else if exp == 0 {
        if negative { 4 } else { 7 }
    } else if negative {
        3
    } else {
        8
    };
    mask >> kind & 1 == 1
}

fn row(name: &'static str, model: Model, values: Values, close: Close) -> Row {
    Row { name, model, values, close, toward_zero: false, also: &[] }
}

fn zero(name: &'static str, model: Model, values: Values, close: Close) -> Row {
    Row { name, model, values, close, toward_zero: true, also: &[] }
}

pub fn rows() -> Vec<Row> {
    use Close::{Exact, Half, Ulps};
    use Model::*;
    use Values::{Floats, Halves, Ints};
    let mut rows = vec![
        row("v_mov_b32", V1(|a| a), Ints, Exact),
        row("v_not_b32", V1(|a| !a), Ints, Exact),
        row("v_bfrev_b32", V1(|a| a.reverse_bits()), Ints, Exact),
        row("v_ffbl_b32", V1(|a| if a == 0 { u32::MAX } else { a.trailing_zeros() }), Ints, Exact),
        row("v_ffbh_u32", V1(|a| if a == 0 { u32::MAX } else { a.leading_zeros() }), Ints, Exact),
        row("v_ffbh_i32", V1(|a| if a == 0 || a == u32::MAX { u32::MAX } else { (a ^ ((a as i32 >> 31) as u32)).leading_zeros() }), Ints, Exact),
        row("v_and_b32", V2(|a, b| a & b), Ints, Exact),
        row("v_or_b32", V2(|a, b| a | b), Ints, Exact),
        row("v_xor_b32", V2(|a, b| a ^ b), Ints, Exact),
        row("v_add_nc_u32", V2(|a, b| a.wrapping_add(b)), Ints, Exact),
        row("v_sub_nc_u32", V2(|a, b| a.wrapping_sub(b)), Ints, Exact),
        row("v_subrev_nc_u32", V2(|a, b| b.wrapping_sub(a)), Ints, Exact),
        row("v_mul_lo_u32", V2(|a, b| a.wrapping_mul(b)), Ints, Exact),
        row("v_mul_hi_u32", V2(|a, b| ((u64::from(a) * u64::from(b)) >> 32) as u32), Ints, Exact),
        row("v_mul_hi_i32", V2(|a, b| ((i64::from(a as i32) * i64::from(b as i32)) >> 32) as u32), Ints, Exact),
        row("v_mul_u32_u24", V2(|a, b| (a & 0xff_ffff).wrapping_mul(b & 0xff_ffff)), Ints, Exact),
        row("v_mul_i32_i24", V2(|a, b| sext(a, 24).wrapping_mul(sext(b, 24))), Ints, Exact),
        row("v_lshlrev_b32", V2(|a, b| b << (a & 31)), Ints, Exact),
        row("v_lshrrev_b32", V2(|a, b| b >> (a & 31)), Ints, Exact),
        row("v_ashrrev_i32", V2(|a, b| (b as i32 >> (a & 31)) as u32), Ints, Exact),
        row("v_min_u32", V2(|a, b| a.min(b)), Ints, Exact),
        row("v_max_u32", V2(|a, b| a.max(b)), Ints, Exact),
        row("v_min_i32", V2(|a, b| (a as i32).min(b as i32) as u32), Ints, Exact),
        row("v_max_i32", V2(|a, b| (a as i32).max(b as i32) as u32), Ints, Exact),
        row("v_bfm_b32", V2(|a, b| low(a & 31) << (b & 31)), Ints, Exact),
        row("v_bcnt_u32_b32", V2(|a, b| a.count_ones().wrapping_add(b)), Ints, Exact),
        row("v_mad_u32_u24", V3(|a, b, c| (a & 0xff_ffff).wrapping_mul(b & 0xff_ffff).wrapping_add(c)), Ints, Exact),
        row("v_mad_i32_i24", V3(|a, b, c| sext(a, 24).wrapping_mul(sext(b, 24)).wrapping_add(c)), Ints, Exact),
        row("v_mad_u32_u16", V3(|a, b, c| (a & 0xffff).wrapping_mul(b & 0xffff).wrapping_add(c)), Ints, Exact),
        row("v_bfe_u32", V3(|a, b, c| (a >> (b & 31)) & low(c & 31)), Ints, Exact),
        row("v_bfe_i32", V3(|a, b, c| sext((a as i32 >> (b & 31)) as u32 & low(c & 31), c & 31)), Ints, Exact),
        row("v_bfi_b32", V3(|a, b, c| (a & b) | (!a & c)), Ints, Exact),
        row("v_med3_i32", V3(|a, b, c| { let mut v = [a as i32, b as i32, c as i32]; v.sort_unstable(); v[1] as u32 }), Ints, Exact),
        row("v_med3_u32", V3(|a, b, c| { let mut v = [a, b, c]; v.sort_unstable(); v[1] }), Ints, Exact),
        row("v_min3_u32", V3(|a, b, c| a.min(b).min(c)), Ints, Exact),
        row("v_max3_u32", V3(|a, b, c| a.max(b).max(c)), Ints, Exact),
        row("v_add3_u32", V3(|a, b, c| a.wrapping_add(b).wrapping_add(c)), Ints, Exact),
        row("v_lshl_add_u32", V3(|a, b, c| (a << (b & 31)).wrapping_add(c)), Ints, Exact),
        row("v_add_lshl_u32", V3(|a, b, c| a.wrapping_add(b) << (c & 31)), Ints, Exact),
        row("v_lshl_or_b32", V3(|a, b, c| (a << (b & 31)) | c), Ints, Exact),
        row("v_and_or_b32", V3(|a, b, c| (a & b) | c), Ints, Exact),
        row("v_or3_b32", V3(|a, b, c| a | b | c), Ints, Exact),
        row("v_xor3_b32", V3(|a, b, c| a ^ b ^ c), Ints, Exact),
        row("v_xad_u32", V3(|a, b, c| (a ^ b).wrapping_add(c)), Ints, Exact),
        row("v_alignbit_b32", V3(|a, b, c| (((u64::from(a) << 32) | u64::from(b)) >> (c & 31)) as u32), Ints, Exact),
        row("v_cndmask_b32", Mask(|a, b, bit| if bit { b } else { a }), Ints, Exact),
        row("v_add_co_u32", Carry(|a, b, _| a.overflowing_add(b), false), Ints, Exact),
        row("v_sub_co_u32", Carry(|a, b, _| a.overflowing_sub(b), false), Ints, Exact),
        row("v_add_co_ci_u32", Carry(|a, b, c| { let t = u64::from(a) + u64::from(b) + u64::from(c); (t as u32, t >> 32 != 0) }, true), Ints, Exact),
        row("v_sub_co_ci_u32", Carry(|a, b, c| { let t = u64::from(b) + u64::from(c); (a.wrapping_sub(t as u32), t > u64::from(a)) }, true), Ints, Exact),
        row("v_subrev_co_ci_u32", Carry(|a, b, c| { let t = u64::from(a) + u64::from(c); (b.wrapping_sub(t as u32), t > u64::from(b)) }, true), Ints, Exact),
        row("v_lshlrev_b64", V64(|a, b| b << (a & 63)), Ints, Exact),
        row("v_lshrrev_b64", V64(|a, b| b >> (a & 63)), Ints, Exact),
        row("v_ashrrev_i64", V64(|a, b| (b as i64 >> (a & 63)) as u64), Ints, Exact),
        row("v_add_f32", V2(|x, y| b(f(x) + f(y))), Floats, Exact),
        row("v_sub_f32", V2(|x, y| b(f(x) - f(y))), Floats, Exact),
        row("v_subrev_f32", V2(|x, y| b(f(y) - f(x))), Floats, Exact),
        row("v_mul_f32", V2(mul), Floats, Exact),
        row("v_mul_legacy_f32", V2(|x, y| if f(x) == 0.0 || f(y) == 0.0 { 0 } else { mul(x, y) }), Floats, Exact),
        row("v_min_f32", V2(|x, y| b(min_f(f(x), f(y)))), Floats, Exact),
        row("v_max_f32", V2(|x, y| b(max_f(f(x), f(y)))), Floats, Exact),
        row("v_ldexp_f32", V2(|x, y| { let exact = f64::from(f(x)) * 2f64.powi((y as i32).clamp(-400, 400)); tiny(exact as f32, exact) }), Floats, Exact),
        row("v_fma_f32", V3(fma), Floats, Exact),
        row("v_mad_f32", V3(mad), Floats, Exact),
        row("v_min3_f32", V3(|x, y, z| b(min_f(min_f(f(x), f(y)), f(z)))), Floats, Exact),
        row("v_max3_f32", V3(|x, y, z| b(max_f(max_f(f(x), f(y)), f(z)))), Floats, Exact),
        row("v_med3_f32", V3(|x, y, z| b(med3_f(f(x), f(y), f(z)))), Floats, Exact),
        row("v_fmac_f32", Acc(fma), Floats, Exact),
        row("v_mac_f32", Acc(mad), Floats, Exact),
        row("v_fmamk_f32", K(fma), Floats, Exact),
        row("v_fmaak_f32", K(|x, k, y| fma(x, y, k)), Floats, Exact),
        Row {
            also: &[[0x7f7f_ffff, 0x7f7f_ffff, 0xc000_0000]],
            ..row("v_madmk_f32", K(mad), Floats, Exact)
        },
        row("v_madak_f32", K(|x, k, y| mad(x, y, k)), Floats, Exact),
        row("v_rcp_f32", V1(rcp), Floats, Ulps(1)),
        row("v_rcp_iflag_f32", V1(rcp), Floats, Ulps(1)),
        row("v_rsq_f32", V1(|x| b((1.0 / f64::from(f(x)).sqrt()) as f32)), Floats, Ulps(1)),
        row("v_sqrt_f32", V1(|x| b(f(x).sqrt())), Floats, Ulps(1)),
        row("v_exp_f32", V1(|x| b(f64::from(f(x)).exp2() as f32)), Floats, Ulps(2)),
        row("v_log_f32", V1(|x| b(f64::from(f(x)).log2() as f32)), Floats, Ulps(2)),
        row("v_sin_f32", V1(|x| {
            let a = f(x);
            let r = if !a.is_finite() {
                return if a.is_nan() { x } else { 0xffc0_0000 };
            } else if a == 0.0 {
                a
            } else {
                let t = f64::from(a) - f64::from(a).round();
                if t == 0.0 || t.abs() == 0.5 { 0.0 } else { (t * std::f64::consts::TAU).sin() as f32 }
            };
            b(r)
        }), Floats, Ulps(8)),
        row("v_cos_f32", V1(|x| {
            let a = f(x);
            let r = if !a.is_finite() {
                return if a.is_nan() { x } else { 0xffc0_0000 };
            } else {
                let t = f64::from(a) - f64::from(a).round();
                if t.abs() == 0.25 { 0.0 } else { (t * std::f64::consts::TAU).cos() as f32 }
            };
            b(r)
        }), Floats, Ulps(8)),
        row("ds_min_f32", Ds(|x, y| b(min_f(f(x), f(y)))), Floats, Exact),
        row("ds_max_f32", Ds(|x, y| b(max_f(f(x), f(y)))), Floats, Exact),
        row("v_trunc_f32", V1(|x| b(f(x).trunc())), Floats, Exact),
        row("v_floor_f32", V1(|x| b(f(x).floor())), Floats, Exact),
        row("v_ceil_f32", V1(|x| b(f(x).ceil())), Floats, Exact),
        row("v_rndne_f32", V1(|x| b(f(x).round_ties_even())), Floats, Exact),
        row("v_fract_f32", V1(|x| { let r = f(x) - f(x).floor(); if r.is_nan() { b(r) } else { b(r.min(f(0x3f7f_ffff))) } }), Floats, Exact),
        row("v_cvt_f32_u32", V1(|a| b(a as f32)), Ints, Exact),
        row("v_cvt_f32_i32", V1(|a| b(a as i32 as f32)), Ints, Exact),
        row("v_cvt_u32_f32", V1(|x| to_u32(f(x))), Floats, Exact),
        row("v_cvt_i32_f32", V1(|x| to_i32(f(x))), Floats, Exact),
        row("v_cvt_f32_ubyte0", V1(|a| b((a & 0xff) as f32)), Ints, Exact),
        row("v_cvt_f32_ubyte1", V1(|a| b((a >> 8 & 0xff) as f32)), Ints, Exact),
        row("v_cvt_f32_ubyte2", V1(|a| b((a >> 16 & 0xff) as f32)), Ints, Exact),
        row("v_cvt_f32_ubyte3", V1(|a| b((a >> 24) as f32)), Ints, Exact),
        row("v_cvt_f32_f16", V1(|a| b(half(a))), Halves, Exact),
        row("v_cvt_f16_f32", V1(|x| to_half(f(x), false)), Floats, Exact),
        row("v_cvt_pkrtz_f16_f32", V2(|x, y| to_half(f(x), true) | to_half(f(y), true) << 16), Floats, Exact),
        row("v_cvt_pk_u16_u32", V2(|a, b| a.min(0xffff) | b.min(0xffff) << 16), Ints, Exact),
        row("v_cvt_pknorm_u16_f32", V2(|x, y| { let n = |v: f32| if v.is_nan() { 0 } else { (v.clamp(0.0, 1.0) * 65535.0).round_ties_even() as u32 }; n(f(x)) | n(f(y)) << 16 }), Floats, Exact),
        row("v_cvt_pknorm_i16_f32", V2(|x, y| { let n = |v: f32| if v.is_nan() { 0 } else { ((v.clamp(-1.0, 1.0) * 32767.0).round_ties_even() as i32 as u32) & 0xffff }; n(f(x)) | n(f(y)) << 16 }), Floats, Exact),
        row("v_cvt_pk_u8_f32", V3(|x, at, old| { let shift = 8 * (at & 3); (old & !(0xff << shift)) | sat_u8(f(x)) << shift }), Floats, Exact),
        row("v_cubeid_f32", V3(|x, y, z| cube(x, y, z)[0]), Floats, Exact),
        row("v_cubesc_f32", V3(|x, y, z| cube(x, y, z)[1]), Floats, Exact),
        row("v_cubetc_f32", V3(|x, y, z| cube(x, y, z)[2]), Floats, Exact),
        row("v_cubema_f32", V3(|x, y, z| cube(x, y, z)[3]), Floats, Exact),
        row("v_add_f16", V2(|x, y| h2(x, |a, b| a + b, y)), Halves, Exact),
        row("v_sub_f16", V2(|x, y| h2(x, |a, b| a - b, y)), Halves, Exact),
        row("v_mul_f16", V2(|x, y| h2(x, |a, b| a * b, y)), Halves, Exact),
        zero("v_cvt_f16_f32", V1(|x| to_half(f(x), true)), Floats, Exact),
        row("v_cvt_f16_u16", V1(|a| wide_to_half(f64::from(a & 0xffff), false)), Ints, Exact),
        zero("v_cvt_f16_u16", V1(|a| wide_to_half(f64::from(a & 0xffff), true)), Ints, Exact),
        row("v_cvt_f16_i16", V1(|a| wide_to_half(f64::from(a as u16 as i16), false)), Ints, Exact),
        zero("v_cvt_f16_i16", V1(|a| wide_to_half(f64::from(a as u16 as i16), true)), Ints, Exact),
        zero("v_add_f16", V2(|x, y| h2z(x, |a, b| a + b, y)), Halves, Exact),
        zero("v_sub_f16", V2(|x, y| h2z(x, |a, b| a - b, y)), Halves, Exact),
        zero("v_mul_f16", V2(|x, y| h2z(x, |a, b| a * b, y)), Halves, Exact),
        Row { also: FMA_FAR, ..row("v_fma_f16", V3(|x, y, z| fma_half(x, y, z, false)), Halves, Exact) },
        Row { also: FMA_FAR, ..zero("v_fma_f16", V3(|x, y, z| fma_half(x, y, z, true)), Halves, Exact) },
        Row { also: MIX_BETWEEN, ..row("v_fma_mixlo_f16", V3(|x, y, z| mix(x, y, z, false)), Floats, Half(0)) },
        Row { also: MIX_BETWEEN, ..zero("v_fma_mixlo_f16", V3(|x, y, z| mix(x, y, z, true)), Floats, Half(0)) },
        Row { also: MIX_BETWEEN, ..row("v_fma_mixhi_f16", V3(|x, y, z| mix(x, y, z, false) << 16), Floats, Half(16)) },
        Row { also: MIX_BETWEEN, ..zero("v_fma_mixhi_f16", V3(|x, y, z| mix(x, y, z, true) << 16), Floats, Half(16)) },
        row("v_fma_mix_f32", V3(fma), Floats, Exact),
        row("v_min_f16", V2(|x, y| h2(x, min_f, y)), Halves, Exact),
        row("v_max_f16", V2(|x, y| h2(x, max_f, y)), Halves, Exact),
        Row { also: FMA_FAR, ..row("v_fmac_f16", Acc(|x, y, acc| fma_half(x, y, acc, false) | acc & 0xffff_0000), Halves, Exact) },
        row("v_rcp_f16", V1(|x| wide_to_half(1.0 / f64::from(half(x)), false)), Halves, Ulps(1)),
        row("v_rsq_f16", V1(|x| wide_to_half(1.0 / f64::from(half(x)).sqrt(), false)), Halves, Ulps(1)),
        row("v_sqrt_f16", V1(|x| wide_to_half(f64::from(half(x)).sqrt(), false)), Halves, Ulps(1)),
        row("v_pack_b32_f16", V2(|x, y| x & 0xffff | y << 16), Halves, Exact),
        row("v_cmp_class_f32", Cmp(|x, mask| class(f32::from_bits(x), mask)), Floats, Exact),
        row("v_cmpx_class_f32", Cmpx(|x, mask| class(f32::from_bits(x), mask)), Floats, Exact),
        row("v_cmp_class_f16", Cmp(class16), Halves, Exact),
        row("v_cmpx_class_f16", Cmpx(class16), Halves, Exact),
        row("s_mov_b32", S1(plain), Ints, Exact),
        row("s_not_b32", S1(|a| nz(!a)), Ints, Exact),
        row("s_brev_b32", S1(|a| plain(a.reverse_bits())), Ints, Exact),
        row("s_bcnt1_i32_b32", S1(|a| nz(a.count_ones())), Ints, Exact),
        row("s_ff1_i32_b32", S1(|a| plain(if a == 0 { u32::MAX } else { a.trailing_zeros() })), Ints, Exact),
        row("s_flbit_i32_b32", S1(|a| plain(if a == 0 { u32::MAX } else { a.leading_zeros() })), Ints, Exact),
        row("s_sext_i32_i16", S1(|a| plain(sext(a, 16))), Ints, Exact),
        row("s_abs_i32", S1(|a| nz((a as i32).wrapping_abs() as u32)), Ints, Exact),
        row("s_wqm_b32", S1(|a| nz((0..8).fold(0, |m, q| if a >> (4 * q) & 15 != 0 { m | 15 << (4 * q) } else { m }))), Ints, Exact),
        row("s_add_u32", S2(|a, b| { let (v, c) = a.overflowing_add(b); (v, Some(c)) }), Ints, Exact),
        row("s_sub_u32", S2(|a, b| { let (v, c) = a.overflowing_sub(b); (v, Some(c)) }), Ints, Exact),
        row("s_add_i32", S2(|a, b| { let (v, o) = (a as i32).overflowing_add(b as i32); (v as u32, Some(o)) }), Ints, Exact),
        row("s_sub_i32", S2(|a, b| { let (v, o) = (a as i32).overflowing_sub(b as i32); (v as u32, Some(o)) }), Ints, Exact),
        row("s_addc_u32", S2c(|a, b, c| { let t = u64::from(a) + u64::from(b) + u64::from(c); (t as u32, Some(t >> 32 != 0)) }), Ints, Exact),
        row("s_subb_u32", S2c(|a, b, c| { let t = u64::from(b) + u64::from(c); (a.wrapping_sub(t as u32), Some(t > u64::from(a))) }), Ints, Exact),
        row("s_min_i32", S2(|a, b| ((a as i32).min(b as i32) as u32, Some((a as i32) < b as i32))), Ints, Exact),
        row("s_min_u32", S2(|a, b| (a.min(b), Some(a < b))), Ints, Exact),
        row("s_max_i32", S2(|a, b| ((a as i32).max(b as i32) as u32, Some(a as i32 > b as i32))), Ints, Exact),
        row("s_max_u32", S2(|a, b| (a.max(b), Some(a > b))), Ints, Exact),
        row("s_cselect_b32", S2c(|a, b, c| plain(if c { a } else { b })), Ints, Exact),
        row("s_and_b32", S2(|a, b| nz(a & b)), Ints, Exact),
        row("s_or_b32", S2(|a, b| nz(a | b)), Ints, Exact),
        row("s_xor_b32", S2(|a, b| nz(a ^ b)), Ints, Exact),
        row("s_andn2_b32", S2(|a, b| nz(a & !b)), Ints, Exact),
        row("s_orn2_b32", S2(|a, b| nz(a | !b)), Ints, Exact),
        row("s_nand_b32", S2(|a, b| nz(!(a & b))), Ints, Exact),
        row("s_nor_b32", S2(|a, b| nz(!(a | b))), Ints, Exact),
        row("s_xnor_b32", S2(|a, b| nz(!(a ^ b))), Ints, Exact),
        row("s_lshl_b32", S2(|a, b| nz(a << (b & 31))), Ints, Exact),
        row("s_lshr_b32", S2(|a, b| nz(a >> (b & 31))), Ints, Exact),
        row("s_ashr_i32", S2(|a, b| nz((a as i32 >> (b & 31)) as u32)), Ints, Exact),
        row("s_bfm_b32", S2(|a, b| plain(low(a & 31) << (b & 31))), Ints, Exact),
        row("s_mul_i32", S2(|a, b| plain(a.wrapping_mul(b))), Ints, Exact),
        row("s_mul_hi_u32", S2(|a, b| plain(((u64::from(a) * u64::from(b)) >> 32) as u32)), Ints, Exact),
        row("s_bfe_u32", S2(|a, b| nz((a >> (b & 31)) & low(b >> 16 & 0x7f))), Ints, Exact),
        row("s_bfe_i32", S2(|a, b| nz(sext((a as i32 >> (b & 31)) as u32 & low(b >> 16 & 0x7f), b >> 16 & 0x7f))), Ints, Exact),
        row("s_absdiff_i32", S2(|a, b| nz((a as i32).wrapping_sub(b as i32).wrapping_abs() as u32)), Ints, Exact),
        row("s_lshl1_add_u32", S2(|a, b| { let t = (u64::from(a) << 1) + u64::from(b); (t as u32, Some(t >> 32 != 0)) }), Ints, Exact),
        row("s_lshl2_add_u32", S2(|a, b| { let t = (u64::from(a) << 2) + u64::from(b); (t as u32, Some(t >> 32 != 0)) }), Ints, Exact),
        row("s_lshl3_add_u32", S2(|a, b| { let t = (u64::from(a) << 3) + u64::from(b); (t as u32, Some(t >> 32 != 0)) }), Ints, Exact),
        row("s_lshl4_add_u32", S2(|a, b| { let t = (u64::from(a) << 4) + u64::from(b); (t as u32, Some(t >> 32 != 0)) }), Ints, Exact),
        row("s_pack_ll_b32_b16", S2(|a, b| plain((a & 0xffff) | b << 16)), Ints, Exact),
        row("s_pack_lh_b32_b16", S2(|a, b| plain((a & 0xffff) | (b & 0xffff_0000))), Ints, Exact),
        row("s_pack_hh_b32_b16", S2(|a, b| plain(a >> 16 | (b & 0xffff_0000))), Ints, Exact),
        row("s_cmp_eq_i32", Sc(|a, b| a == b), Ints, Exact),
        row("s_cmp_lg_i32", Sc(|a, b| a != b), Ints, Exact),
        row("s_cmp_gt_i32", Sc(|a, b| a as i32 > b as i32), Ints, Exact),
        row("s_cmp_ge_i32", Sc(|a, b| a as i32 >= b as i32), Ints, Exact),
        row("s_cmp_lt_i32", Sc(|a, b| (a as i32) < b as i32), Ints, Exact),
        row("s_cmp_le_i32", Sc(|a, b| a as i32 <= b as i32), Ints, Exact),
        row("s_cmp_eq_u32", Sc(|a, b| a == b), Ints, Exact),
        row("s_cmp_lg_u32", Sc(|a, b| a != b), Ints, Exact),
        row("s_cmp_gt_u32", Sc(|a, b| a > b), Ints, Exact),
        row("s_cmp_ge_u32", Sc(|a, b| a >= b), Ints, Exact),
        row("s_cmp_lt_u32", Sc(|a, b| a < b), Ints, Exact),
        row("s_cmp_le_u32", Sc(|a, b| a <= b), Ints, Exact),
        row("s_bitcmp0_b32", Sc(|a, b| a >> (b & 31) & 1 == 0), Ints, Exact),
        row("s_bitcmp1_b32", Sc(|a, b| a >> (b & 31) & 1 == 1), Ints, Exact),
        row("s_movk_i32", Sk(|_, k, _| plain(k as i32 as u32)), Ints, Exact),
        row("s_cmovk_i32", Sk(|d, k, c| plain(if c { k as i32 as u32 } else { d })), Ints, Exact),
        row("s_addk_i32", Sk(|d, k, _| { let (v, o) = (d as i32).overflowing_add(i32::from(k)); (v as u32, Some(o)) }), Ints, Exact),
        row("s_mulk_i32", Sk(|d, k, _| plain((d as i32).wrapping_mul(i32::from(k)) as u32)), Ints, Exact),
        row("s_cmpk_eq_i32", Sck(|a, k| a as i32 == i32::from(k as i16)), Ints, Exact),
        row("s_cmpk_lg_i32", Sck(|a, k| a as i32 != i32::from(k as i16)), Ints, Exact),
        row("s_cmpk_gt_i32", Sck(|a, k| a as i32 > i32::from(k as i16)), Ints, Exact),
        row("s_cmpk_ge_i32", Sck(|a, k| a as i32 >= i32::from(k as i16)), Ints, Exact),
        row("s_cmpk_lt_i32", Sck(|a, k| (a as i32) < i32::from(k as i16)), Ints, Exact),
        row("s_cmpk_eq_u32", Sck(|a, k| a == u32::from(k)), Ints, Exact),
        row("s_cmpk_lg_u32", Sck(|a, k| a != u32::from(k)), Ints, Exact),
        row("s_cmpk_gt_u32", Sck(|a, k| a > u32::from(k)), Ints, Exact),
        row("s_cmpk_lt_u32", Sck(|a, k| a < u32::from(k)), Ints, Exact),
        row("s_mov_b64", W1(|a| (a, None)), Ints, Exact),
        row("s_not_b64", W1(|a| nz64(!a)), Ints, Exact),
        row("s_brev_b64", W1(|a| (a.reverse_bits(), None)), Ints, Exact),
        row("s_wqm_b64", W1(|a| nz64((0..16).fold(0, |m, q| if a >> (4 * q) & 15 != 0 { m | 15 << (4 * q) } else { m }))), Ints, Exact),
        row("s_bcnt1_i32_b64", Wn(|a| nz(a.count_ones())), Ints, Exact),
        row("s_ff1_i32_b64", Wn(|a| plain(if a == 0 { u32::MAX } else { a.trailing_zeros() })), Ints, Exact),
        row("s_flbit_i32_b64", Wn(|a| plain(if a == 0 { u32::MAX } else { a.leading_zeros() })), Ints, Exact),
        row("s_and_b64", W2(|a, b| nz64(a & b)), Ints, Exact),
        row("s_or_b64", W2(|a, b| nz64(a | b)), Ints, Exact),
        row("s_xor_b64", W2(|a, b| nz64(a ^ b)), Ints, Exact),
        row("s_andn2_b64", W2(|a, b| nz64(a & !b)), Ints, Exact),
        row("s_orn2_b64", W2(|a, b| nz64(a | !b)), Ints, Exact),
        row("s_nand_b64", W2(|a, b| nz64(!(a & b))), Ints, Exact),
        row("s_nor_b64", W2(|a, b| nz64(!(a | b))), Ints, Exact),
        row("s_xnor_b64", W2(|a, b| nz64(!(a ^ b))), Ints, Exact),
        row("s_cselect_b64", W2c(|a, b, c| (if c { a } else { b }, None)), Ints, Exact),
        row("s_lshl_b64", Ws(|a, b| nz64(a << (b & 63))), Ints, Exact),
        row("s_lshr_b64", Ws(|a, b| nz64(a >> (b & 63))), Ints, Exact),
        row("s_cmp_eq_u64", Wc(|a, b| a == b), Ints, Exact),
        row("s_cmp_lg_u64", Wc(|a, b| a != b), Ints, Exact),
    ];
    for (k, (suffix, _)) in FLOAT_COMPARES.iter().enumerate() {
        const F32: [fn(u32, u32) -> bool; 16] = by_order!(f32_compare);
        const F16: [fn(u32, u32) -> bool; 16] = by_order!(f16_compare);
        let name = |prefix: &str, ty: &str| -> &'static str { Box::leak(format!("{prefix}_{suffix}_{ty}").into_boxed_str()) };
        rows.push(row(name("v_cmp", "f32"), Cmp(F32[k]), Floats, Exact));
        rows.push(row(name("v_cmpx", "f32"), Cmpx(F32[k]), Floats, Exact));
        rows.push(row(name("v_cmp", "f16"), Cmp(F16[k]), Halves, Exact));
        rows.push(row(name("v_cmpx", "f16"), Cmpx(F16[k]), Halves, Exact));
    }
    type IntCompare = (&'static str, fn(u32, u32) -> bool);
    const I32: [IntCompare; 6] = [
        ("lt", |a, b| (a as i32) < b as i32),
        ("eq", |a, b| a == b),
        ("le", |a, b| a as i32 <= b as i32),
        ("gt", |a, b| a as i32 > b as i32),
        ("ne", |a, b| a != b),
        ("ge", |a, b| a as i32 >= b as i32),
    ];
    const U32: [IntCompare; 6] =
        [("lt", |a, b| a < b), ("eq", |a, b| a == b), ("le", |a, b| a <= b), ("gt", |a, b| a > b), ("ne", |a, b| a != b), ("ge", |a, b| a >= b)];
    const I16: [IntCompare; 6] = [
        ("lt", |a, b| (a as i16) < b as i16),
        ("eq", |a, b| a as u16 == b as u16),
        ("le", |a, b| a as i16 <= b as i16),
        ("gt", |a, b| a as i16 > b as i16),
        ("ne", |a, b| a as u16 != b as u16),
        ("ge", |a, b| a as i16 >= b as i16),
    ];
    for (ty, table) in [("i32", I32), ("u32", U32), ("i16", I16)] {
        for (suffix, model) in table {
            let name = |prefix: &str| -> &'static str { Box::leak(format!("{prefix}_{suffix}_{ty}").into_boxed_str()) };
            rows.push(row(name("v_cmp"), Cmp(model), Ints, Exact));
            rows.push(row(name("v_cmpx"), Cmpx(model), Ints, Exact));
        }
    }
    rows
}

#[derive(Clone)]
pub struct Start {
    pub s: Vec<(u8, u32)>,
    pub v: Vec<(u8, [u32; 64])>,
    pub float_mode: u8,
    pub host_rounds_halves: bool,
}

impl Default for Start {
    fn default() -> Self {
        Self { s: Vec::new(), v: Vec::new(), float_mode: crate::native::FLOAT_MODE, host_rounds_halves: true }
    }
}

pub struct End {
    pub s: Vec<[u32; 128]>,
    pub scc: Vec<bool>,
    pub v: [[u32; 64]; 8],
}

pub trait Runs {
    fn run(&mut self, code: &[u8], start: &Start) -> Result<End, String>;
}

/// v_dot4 inputs (v2, v3, v4) with the results of the clamped and plain i8 forms, then the
/// clamped and plain u8 forms. RX 9070 XT's own (#680 S49): the clamped results of the first
/// three rows and the last three, which tell one saturation of the final sum from saturation
/// after each product, and the plain i8 result of the first row. The rest follow the sum taken
/// exactly, then saturated when clamped, or wrapped.
pub const DOT4: [(u32, u32, u32, [u32; 4]); 11] = [
    (0x7f7f_7f7f, 0x7f7f_7f7f, 0x7fff_ffff, [0x7fff_ffff, 0x8000_fc03, 0x8000_fc03, 0x8000_fc03]),
    (0x8080_8080, 0x7f7f_7f7f, 0x8000_0000, [0x8000_0000, 0x7fff_0200, 0x8000_fe00, 0x8000_fe00]),
    (0xffff_ffff, 0xffff_ffff, 0xffff_ffff, [0x0000_0003, 0x0000_0003, 0xffff_ffff, 0x0003_f803]),
    (0x8080_7f7f, 0x7f7f_7f7f, 0x7fff_ff00, [0x7fff_fe02, 0x7fff_fe02, 0x8000_fc02, 0x8000_fc02]),
    (0x7f7f_7f7f, 0x7f7f_7f7f, 0x8000_0000, [0x8000_fc04, 0x8000_fc04, 0x8000_fc04, 0x8000_fc04]),
    (0x0102_0304, 0x0506_0708, 0x0000_0010, [0x0000_0056, 0x0000_0056, 0x0000_0056, 0x0000_0056]),
    (0xff80_017f, 0x7f80_ff01, 0x0000_0000, [0x0000_3fff, 0x0000_3fff, 0x0000_bfff, 0x0000_bfff]),
    (0x8080_8080, 0x8080_8080, 0x7fff_0000, [0x7fff_ffff, 0x8000_0000, 0x8000_0000, 0x8000_0000]),
    (0x0000_807f, 0x0000_7f7f, 0x7fff_ffff, [0x7fff_ff80, 0x7fff_ff80, 0x8000_7e80, 0x8000_7e80]),
    (0x0000_7f80, 0x0000_7f7f, 0x7fff_ffff, [0x7fff_ff80, 0x7fff_ff80, 0x8000_7e80, 0x8000_7e80]),
    (0x0000_7f80, 0x0000_7f7f, 0x8000_0000, [0x8000_0000, 0x7fff_ff81, 0x8000_7e81, 0x8000_7e81]),
];

pub const DOT4_FORMS: [(&str, &[u32], usize); 5] = [
    ("v_dot4_i32_i8 clamp", &[0xcc16_c004, 0x1c12_0702], 0),
    ("v_dot4_i32_i8", &[0xcc16_4004, 0x1c12_0702], 1),
    ("v_dot4_u32_u8 clamp", &[0xcc17_c004, 0x1c12_0702], 2),
    ("v_dot4_u32_u8", &[0xcc17_4004, 0x1c12_0702], 3),
    ("v_dot4c_i32_i8", &[0x1a08_0702], 1),
];

pub struct Reference;

struct Nothing;

impl Host for Nothing {
    fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
        false
    }
}

impl Runs for Reference {
    fn run(&mut self, code: &[u8], start: &Start) -> Result<End, String> {
        let program = Program::new(code, true).map_err(|e| e.to_string())?.starting(start.float_mode);
        let mut wave = Wave::new(256);
        wave.s[usize::from(EXEC)] = u32::MAX;
        wave.s[usize::from(EXEC) + 1] = u32::MAX;
        for &(reg, value) in &start.s {
            wave.s[usize::from(reg)] = value;
        }
        for (reg, lanes) in &start.v {
            wave.v[usize::from(*reg)] = *lanes;
        }
        let mut host = Nothing;
        let mut machine = Machine::new(&program, wave, &mut host);
        machine.run().map_err(|e| e.to_string())?;
        let wave = machine.wave;
        Ok(End { s: vec![wave.s], scc: vec![wave.scc], v: std::array::from_fn(|k| wave.v[k]) })
    }
}

#[derive(Default)]
pub struct Outcome {
    pub name: &'static str,
    pub toward_zero: bool,
    pub cases: u64,
    pub wrong: Vec<String>,
    pub skipped: Option<String>,
}

fn pick(values: Values, k: usize) -> u32 {
    match values {
        Values::Ints => INTS[k % INTS.len()],
        Values::Floats => FLOATS[k % FLOATS.len()],
        Values::Halves => to_half(f(FLOATS[k % FLOATS.len()]), false) | (INTS[(k / FLOATS.len()) % INTS.len()] & 0xffff_0000),
    }
}

fn same(close: Close, values: Values, expected: u32, got: u32) -> bool {
    if expected == got {
        return true;
    }
    let (x, y) = if values == Values::Halves { (half(expected), half(got)) } else { (f(expected), f(got)) };
    if values != Values::Ints && x.is_nan() && y.is_nan() {
        return true;
    }
    match close {
        Close::Exact => false,
        Close::Half(at) => half(expected >> at).is_nan() && half(got >> at).is_nan() && (expected ^ got) & !(0xffff << at) == 0,
        Close::Ulps(n) => (expected ^ got) >> 31 == 0 && expected.abs_diff(got) <= n,
    }
}

fn lanes(values: Values, round: usize, operand: usize, count: usize) -> [u32; 64] {
    std::array::from_fn(|lane| {
        let case = round * 64 + lane;
        let n = match values {
            Values::Ints => INTS.len(),
            _ => FLOATS.len(),
        };
        let k = match (count, operand) {
            (1, _) => case,
            (2, 0) => case % n,
            (2, _) => case / n,
            (_, 0) => case % n,
            (_, 1) => (case / n + case * 7) % n,
            _ => (case / (n * 3) + case * 13 + 5) % n,
        };
        pick(values, k)
    })
}

fn uniform(end: &End, reg: usize) -> Result<u32, String> {
    let first = end.s[0][reg];
    match end.s.iter().position(|s| s[reg] != first) {
        Some(lane) => Err(format!("scalar differs between lanes: {first:#x} in lane 0, {:#x} in lane {lane}", end.s[lane][reg])),
        None => Ok(first),
    }
}

pub fn check(runs: &mut dyn Runs, which: &dyn Fn(&Row) -> bool) -> Vec<Outcome> {
    let mut out = Vec::new();
    for row in rows().into_iter().filter(|r| which(r)) {
        let mut outcome = Outcome { name: row.name, toward_zero: row.toward_zero, ..Outcome::default() };
        if let Err(why) = check_row(runs, &row, &mut outcome) {
            outcome.skipped = Some(why);
        }
        out.push(outcome);
    }
    out
}

const MODIFIERS: [(&str, Mods); 9] = [
    ("neg", Mods { neg: 7, abs: 0, clamp: false, omod: 0, opsel: 0, opsel_hi: 0 }),
    ("abs", Mods { neg: 0, abs: 7, clamp: false, omod: 0, opsel: 0, opsel_hi: 0 }),
    ("neg abs", Mods { neg: 5, abs: 6, clamp: false, omod: 0, opsel: 0, opsel_hi: 0 }),
    ("clamp", Mods { neg: 0, abs: 0, clamp: true, omod: 0, opsel: 0, opsel_hi: 0 }),
    ("omod 2", Mods { neg: 0, abs: 0, clamp: false, omod: 1, opsel: 0, opsel_hi: 0 }),
    ("omod 4", Mods { neg: 0, abs: 0, clamp: false, omod: 2, opsel: 0, opsel_hi: 0 }),
    ("omod 0.5", Mods { neg: 0, abs: 0, clamp: false, omod: 3, opsel: 0, opsel_hi: 0 }),
    ("abs omod 2", Mods { neg: 0, abs: 5, clamp: false, omod: 1, opsel: 0, opsel_hi: 0 }),
    ("neg abs clamp omod 2", Mods { neg: 1, abs: 2, clamp: true, omod: 1, opsel: 0, opsel_hi: 0 }),
];

const MIX_SOURCES: [(&str, Mods); 6] = [
    ("f16 sources", Mods { neg: 0, abs: 0, clamp: false, omod: 0, opsel: 0, opsel_hi: 7 }),
    ("high f16 sources", Mods { neg: 0, abs: 0, clamp: false, omod: 0, opsel: 7, opsel_hi: 7 }),
    ("f16 first source", Mods { neg: 0, abs: 0, clamp: false, omod: 0, opsel: 0, opsel_hi: 1 }),
    ("high f16 second source clamp", Mods { neg: 0, abs: 0, clamp: true, omod: 0, opsel: 2, opsel_hi: 2 }),
    ("neg f16 sources", Mods { neg: 5, abs: 0, clamp: false, omod: 0, opsel: 0, opsel_hi: 7 }),
    ("neg abs high f16 sources clamp", Mods { neg: 5, abs: 6, clamp: true, omod: 0, opsel: 6, opsel_hi: 7 }),
];

fn float_operands(name: &str, operands: usize) -> u8 {
    if name.starts_with("v_ldexp_") || name.starts_with("v_cmp_class_") || name.starts_with("v_cmpx_class_") { 1 } else { (1 << operands) - 1 }
}

fn float_result(name: &str) -> bool {
    match name.strip_prefix("v_cvt_") {
        Some(rest) => rest.starts_with("f32_f") || rest.starts_with("f16_f"),
        None => name.ends_with("_f32") || name.ends_with("_f16"),
    }
}

pub fn check_modifiers(runs: &mut dyn Runs, which: &dyn Fn(&Row) -> bool) -> Vec<Outcome> {
    let mut out = Vec::new();
    for row in rows().into_iter().filter(|r| r.values != Values::Ints && !r.toward_zero && which(r)) {
        let (operands, compare) = match row.model {
            Model::V1(_) => (1, false),
            Model::V2(_) => (2, false),
            Model::V3(_) => (3, false),
            Model::Cmp(_) | Model::Cmpx(_) => (2, true),
            _ => continue,
        };
        if !compare && !float_result(row.name) {
            continue;
        }
        let packed = row.name.starts_with("v_fma_mix");
        let unclamped = row.name.starts_with("v_cube") || row.name == "v_pack_b32_f16";
        let floats = float_operands(row.name, operands);
        let sources: &[(&str, Mods)] = if packed { &MIX_SOURCES } else { &[] };
        for &(label, mods) in MODIFIERS.iter().chain(sources) {
            if (compare || unclamped) && (mods.clamp || mods.omod != 0) || packed && mods.omod != 0 {
                continue;
            }
            let mods = Mods { neg: mods.neg & floats, abs: mods.abs & floats, ..mods };
            if mods == Mods::default() {
                continue;
            }
            let name: &'static str = Box::leak(format!("{} {label}", row.name).into_boxed_str());
            let mut outcome = Outcome { name, ..Outcome::default() };
            if let Err(why) = sweep(runs, &row, operands, compare, mods, &mut outcome) {
                outcome.skipped = Some(why);
            }
            out.push(outcome);
        }
    }
    out
}

fn sweep(runs: &mut dyn Runs, row: &Row, operands: usize, compare: bool, mods: Mods, outcome: &mut Outcome) -> Result<(), String> {
    use Arg::V;
    let dst = if compare { None } else { Some(V(0)) };
    let words = assemble(row.name, dst, &[V(1), V(2), V(3)][..operands], mods).ok_or_else(|| format!("{} does not assemble with these modifiers", row.name))?;
    let code = program(&[words]);
    let at = usize::from(if matches!(row.model, Model::Cmpx(_)) { EXEC } else { VCC });
    let mask = |end: &End| -> Result<u64, String> { Ok(u64::from(uniform(end, at)?) | u64::from(uniform(end, at + 1)?) << 32) };
    let inputs = if mods.opsel_hi != 0 { Values::Halves } else { row.values };
    for round in 0..vector_rounds(inputs, operands) {
        let operand = |i: usize| {
            let values = lanes(inputs, round, i, operands);
            if mods.opsel >> i & 1 == 1 { values.map(|x| x.rotate_left(16)) } else { values }
        };
        let (a, b, c) = (operand(0), operand(1), operand(2));
        let start = Start { v: vec![(1, a), (2, b), (3, c)], ..Start::default() };
        let card = runs.run(&code, &start)?;
        let reference = Reference.run(&code, &start)?;
        let given = |lane: usize| format!("({:#010x}, {:#010x}, {:#010x})", a[lane], b[lane], c[lane]);
        if compare {
            let (got, want) = (mask(&card)?, mask(&reference)?);
            for lane in 0..64 {
                outcome.cases += 1;
                if (got ^ want) >> lane & 1 == 1 {
                    wrong(outcome, format!("{} gives {}, the interpreter {}", given(lane), got >> lane & 1, want >> lane & 1));
                }
            }
        } else {
            for lane in 0..64 {
                let (got, want) = (card.v[0][lane], reference.v[0][lane]);
                outcome.cases += 1;
                if !same(row.close, row.values, want, got) {
                    wrong(outcome, format!("{} gives {got:#010x}, the interpreter {want:#010x}", given(lane)));
                }
            }
        }
    }
    Ok(())
}

const INLINE_CODES: [u16; 16] = [128, 129, 136, 192, 193, 200, 208, 240, 241, 242, 243, 244, 245, 246, 247, 248];

/// The mixed FMAs with each inline constant in each source, read as f32 and as f16 from either
/// op_sel half, against the interpreter. The other two sources leave the constant as the result.
pub fn check_mix_inline(runs: &mut dyn Runs, which: &dyn Fn(&str) -> bool) -> Vec<Outcome> {
    use Arg::{Code, V};
    const OLD: u32 = 0xdead_beef;
    let mut out = Vec::new();
    for (name, written) in [("v_fma_mix_f32", 0xffff_ffff_u32), ("v_fma_mixlo_f16", 0xffff), ("v_fma_mixhi_f16", 0xffff_0000)].into_iter().filter(|n| which(n.0)) {
        let mut outcome = Outcome { name, ..Outcome::default() };
        for at in 0..3 {
            // c * 1.0 + -0.0, 1.0 * c + -0.0 and -0.0 * 0.0 + c are all c, its sign included.
            let others = match at {
                0 => [0.0, 1.0, -0.0f32],
                1 => [1.0, 0.0, -0.0],
                _ => [-0.0, 0.0, 0.0],
            };
            let v = (1..4).map(|r| (r, [others[usize::from(r) - 1].to_bits(); 64])).chain([(0, [OLD; 64])]).collect();
            let start = Start { v, ..Start::default() };
            for code in INLINE_CODES {
                for (is16, sel) in [(0, 0), (0, 1), (1, 0), (1, 1u8)] {
                    let mut src = [V(1), V(2), V(3)];
                    src[at] = Code(code);
                    let mods = Mods { opsel: sel << at, opsel_hi: is16 << at, ..Mods::default() };
                    let what = format!("source {at} inline {code} as f{}, op_sel {sel}", if is16 == 1 { 16 } else { 32 });
                    let Some(words) = assemble(name, Some(V(0)), &src, mods) else {
                        outcome.skipped = Some(format!("{what} does not assemble"));
                        continue;
                    };
                    let code = program(&[words]);
                    match (runs.run(&code, &start), Reference.run(&code, &start)) {
                        (Ok(card), Ok(reference)) => {
                            let (got, want) = (card.v[0][0], reference.v[0][0]);
                            let nan = |x: u32| match written {
                                0xffff_ffff => f32::from_bits(x).is_nan(),
                                _ => half((x & written) >> written.trailing_zeros()).is_nan(),
                            };
                            outcome.cases += 1;
                            // The untouched half holds whatever `Reference` kept of `OLD`.
                            if got != want && !(nan(got) && nan(want) && got & !written == want & !written) {
                                wrong(&mut outcome, format!("{what} gives {got:#010x}, the interpreter {want:#010x}"));
                            }
                        }
                        (Err(why), _) | (_, Err(why)) => outcome.skipped = Some(format!("{what}: {why}")),
                    }
                }
            }
        }
        out.push(outcome);
    }
    out
}

const PACKED: [(&str, usize, Values); 20] = [
    ("v_pk_add_u16", 2, Values::Ints),
    ("v_pk_add_i16", 2, Values::Ints),
    ("v_pk_sub_u16", 2, Values::Ints),
    ("v_pk_sub_i16", 2, Values::Ints),
    ("v_pk_mul_lo_u16", 2, Values::Ints),
    ("v_pk_lshlrev_b16", 2, Values::Ints),
    ("v_pk_lshrrev_b16", 2, Values::Ints),
    ("v_pk_ashrrev_i16", 2, Values::Ints),
    ("v_pk_max_u16", 2, Values::Ints),
    ("v_pk_max_i16", 2, Values::Ints),
    ("v_pk_min_u16", 2, Values::Ints),
    ("v_pk_min_i16", 2, Values::Ints),
    ("v_pk_mad_u16", 3, Values::Ints),
    ("v_pk_mad_i16", 3, Values::Ints),
    ("v_pk_add_f16", 2, Values::Halves),
    ("v_pk_mul_f16", 2, Values::Halves),
    ("v_pk_min_f16", 2, Values::Halves),
    ("v_pk_max_f16", 2, Values::Halves),
    ("v_pk_fma_f16", 3, Values::Halves),
    // VOP2, with no op_sel.
    ("v_pk_fmac_f16", 2, Values::Halves),
];

/// A half's bits, any NaN as any other.
fn same_half(a: u32, b: u32) -> bool {
    a & 0xffff == b & 0xffff || half(a & 0xffff).is_nan() && half(b & 0xffff).is_nan()
}

pub fn check_packed_inline(runs: &mut dyn Runs, which: &dyn Fn(&str) -> bool, exhaustive: bool) -> Vec<Outcome> {
    use Arg::{Code, V};
    let mut out = Vec::new();
    for (name, operands, values) in PACKED.into_iter().filter(|p| which(p.0)) {
        let mut outcome = Outcome { name, ..Outcome::default() };
        let vop2 = name == "v_pk_fmac_f16";
        let natural = if vop2 { 0 } else { (1 << operands) - 1 };
        for at in 0..if vop2 { 1 } else { operands } {
            for code in INLINE_CODES {
                for sel in 0..if vop2 { 1 } else { 4u8 } {
                    if !exhaustive && code != [240, 193, 242, 129][(at + sel as usize) % 4] {
                        continue;
                    }
                    let mut src = [V(1), V(2), V(3)];
                    src[at] = Code(code);
                    let mods = Mods { opsel: (sel & 1) << at, opsel_hi: natural & !(1 << at) | (sel >> 1) << at, ..Mods::default() };
                    let what = format!("source {at} inline {code}, op_sel {} op_sel_hi {}", sel & 1, sel >> 1);
                    let Some(words) = assemble(name, Some(V(0)), &src[..operands], mods) else {
                        outcome.skipped = Some(format!("{what} does not assemble"));
                        continue;
                    };
                    let v = (0..4).map(|k| {
                        let seed = usize::from(k) * 7;
                        let pair = std::array::from_fn(|lane| {
                            let lo = pick(values, lane + seed) & 0xffff;
                            let hi = pick(values, lane * 5 + seed + 3) << 16;
                            lo | hi
                        });
                        (k, pair)
                    }).collect();
                    let start = Start { v, ..Start::default() };
                    let code = program(&[words]);
                    match (runs.run(&code, &start), Reference.run(&code, &start)) {
                        (Ok(card), Ok(reference)) => {
                            for lane in 0..64 {
                                let (got, want) = (card.v[0][lane], reference.v[0][lane]);
                                let same = if values == Values::Halves { same_half(got, want) && same_half(got >> 16, want >> 16) } else { got == want };
                                outcome.cases += 1;
                                if !same {
                                    wrong(&mut outcome, format!("{what}, lane {lane} gives {got:#010x}, the interpreter {want:#010x}"));
                                }
                            }
                        }
                        (Err(why), _) | (_, Err(why)) => outcome.skipped = Some(format!("{what}: {why}")),
                    }
                }
            }
        }
        out.push(outcome);
    }
    out
}

pub fn check_half_to_int(runs: &mut dyn Runs, which: &dyn Fn(&str) -> bool, exhaustive: bool) -> Vec<Outcome> {
    use Arg::V;
    let mut out = Vec::new();
    for name in ["v_cvt_i16_f16", "v_cvt_u16_f16", "v_cvt_norm_i16_f16", "v_cvt_norm_u16_f16"].into_iter().filter(|n| which(n)) {
        let mut outcome = Outcome { name, ..Outcome::default() };
        for mods in [Mods::default(), Mods { neg: 1, ..Mods::default() }, Mods { abs: 1, ..Mods::default() }] {
            let Some(words) = assemble(name, Some(V(0)), &[V(1)], mods) else {
                outcome.skipped = Some(format!("{mods:?} does not assemble"));
                continue;
            };
            let code = program(&[words]);
            let edges = [0, 0x0400, 0x3800, 0x3c00, 0x4000, 0x7800, 0x7c00, 0x7e00];
            for round in 0..if exhaustive { 1024 } else { 1 } {
                let x = std::array::from_fn(|lane| {
                    if exhaustive {
                        (round * 64 + lane) as u32
                    } else {
                        let magnitude = (edges[lane / 8] + 0x7fff + (lane % 4) as u32) & 0x7fff;
                        magnitude | ((lane as u32 & 4) << 13)
                    }
                });
                let start = Start { v: vec![(0, [0xabcd_ef00; 64]), (1, x)], ..Start::default() };
                match (runs.run(&code, &start), Reference.run(&code, &start)) {
                    (Ok(card), Ok(reference)) => {
                        for lane in 0..64 {
                            let (got, want) = (card.v[0][lane], reference.v[0][lane]);
                            outcome.cases += 1;
                            if got != want {
                                wrong(&mut outcome, format!("{:#06x} neg {} abs {} gives {got:#010x}, the interpreter {want:#010x}", x[lane], mods.neg, mods.abs));
                            }
                        }
                    }
                    (Err(why), _) | (_, Err(why)) => {
                        outcome.skipped = Some(why);
                        break;
                    }
                }
            }
        }
        out.push(outcome);
    }
    out
}

/// `v_dot2_f32_f16` and `v_dot2c_f32_f16` with their modifiers and an inline constant, on values
/// whose sums are exact, worked by hand: the interpreter does not run them (#536).
pub fn check_dot2_f32(runs: &mut dyn Runs, which: &dyn Fn(&str) -> bool) -> Vec<Outcome> {
    use Arg::{Code, V};
    let natural = Mods { opsel_hi: 0b11, ..Mods::default() };
    let registers = [V(1), V(2), V(3)];
    let inline = [Code(242), V(2), V(3)];
    let cases: [(&str, &[Arg], Mods, f32); 9] = [
        ("v_dot2_f32_f16", &registers, natural, 131.0),
        ("v_dot2_f32_f16", &registers, Mods { opsel: 0b01, ..natural }, 136.0),
        ("v_dot2_f32_f16", &registers, Mods { opsel_hi: 0b01, ..natural }, 125.0),
        ("v_dot2_f32_f16", &registers, Mods { neg: 0b001, ..natural }, 111.0),
        // VOP3P's neg_hi sits where VOP3 has abs.
        ("v_dot2_f32_f16", &registers, Mods { abs: 0b010, ..natural }, 89.0),
        ("v_dot2_f32_f16", &registers, Mods { neg: 0b100, ..natural }, -69.0),
        ("v_dot2_f32_f16", &registers, Mods { clamp: true, ..natural }, 1.0),
        // 1.0 is the half 3c00 with a zero high half.
        ("v_dot2_f32_f16", &inline, natural, 105.0),
        ("v_dot2c_f32_f16", &registers[..2], Mods::default(), 131.0),
    ];
    let mut start = Start {
        v: vec![(0, [0; 64]), (1, [0x4200_4000; 64]), (2, [0x4700_4500; 64]), (3, [100f32.to_bits(); 64])],
        ..Start::default()
    };
    let mut out = Vec::new();
    for (name, src, mods, want) in cases.into_iter().filter(|row| which(row.0)) {
        start.v[0].1 = [if name == "v_dot2c_f32_f16" { 100f32.to_bits() } else { 0 }; 64];
        let mut outcome = Outcome { name, ..Outcome::default() };
        match assemble(name, Some(V(0)), src, mods).ok_or_else(|| format!("{mods:?} does not assemble")).and_then(|w| runs.run(&program(&[w]), &start)) {
            Ok(card) => {
                for &bits in &card.v[0] {
                    let got = f32::from_bits(bits);
                    outcome.cases += 1;
                    if got != want {
                        wrong(&mut outcome, format!("{mods:?} {src:?} gives {got}, not {want}"));
                    }
                }
            }
            Err(why) => outcome.skipped = Some(why),
        }
        out.push(outcome);
    }
    out
}

const WHOLE: Sdwa = Sdwa { dst_sel: DWORD, dst_unused: 0, clamp: false, omod: 0, sel: [DWORD; 2], sext: [false; 2], neg: [false; 2], abs: [false; 2] };

const SDWA: [(&str, Sdwa); 14] = [
    ("src0 BYTE_1", Sdwa { sel: [1, DWORD], ..WHOLE }),
    ("src0 BYTE_3 sext", Sdwa { sel: [3, DWORD], sext: [true, false], ..WHOLE }),
    ("src0 WORD_1 src1 BYTE_2", Sdwa { sel: [5, 2], ..WHOLE }),
    ("src0 WORD_0 sext src1 WORD_1 sext", Sdwa { sel: [4, 5], sext: [true, true], ..WHOLE }),
    ("neg src0 abs src1", Sdwa { neg: [true, false], abs: [false, true], ..WHOLE }),
    ("clamp", Sdwa { clamp: true, ..WHOLE }),
    ("dst WORD_1 preserve", Sdwa { dst_sel: 5, dst_unused: 2, ..WHOLE }),
    ("dst WORD_1 pad", Sdwa { dst_sel: 5, ..WHOLE }),
    ("dst WORD_0 pad", Sdwa { dst_sel: 4, ..WHOLE }),
    ("dst BYTE_2 sext", Sdwa { dst_sel: 2, dst_unused: 1, ..WHOLE }),
    ("src0 WORD_1 src1 WORD_1 dst WORD_0 preserve", Sdwa { sel: [5, 5], dst_sel: 4, dst_unused: 2, ..WHOLE }),
    ("neg abs src0 WORD_1 dst WORD_1 preserve", Sdwa { sel: [5, DWORD], neg: [true, false], abs: [true, false], dst_sel: 5, dst_unused: 2, ..WHOLE }),
    ("clamp src1 WORD_1 dst WORD_1 preserve", Sdwa { sel: [DWORD, 5], clamp: true, dst_sel: 5, dst_unused: 2, ..WHOLE }),
    ("omod 2 dst WORD_1 preserve", Sdwa { omod: 1, dst_sel: 5, dst_unused: 2, ..WHOLE }),
];

fn narrow(name: &str) -> bool {
    let result = match name.strip_prefix("v_cvt_") {
        Some(rest) => rest.split('_').next().unwrap_or(""),
        None => name.rsplit('_').next().unwrap_or(""),
    };
    matches!(result, "f16" | "u16" | "i16")
}

fn place(form: Sdwa, full: u32, before: u32) -> u32 {
    let (bits, shift) = match form.dst_sel {
        sel @ 0..=3 => (8, 8 * u32::from(sel)),
        4 => (16, 0),
        5 => (16, 16),
        _ => return full,
    };
    let mask = (1u32 << bits) - 1;
    let value = (full & mask) << shift;
    match form.dst_unused {
        2 => before & !(mask << shift) | value,
        1 if full >> (bits - 1) & 1 == 1 && shift + bits < 32 => value | u32::MAX << (shift + bits),
        _ => value,
    }
}

fn sdwa_same(row: &Row, sdwa: Sdwa, want: u32, got: u32) -> bool {
    if sdwa.dst_sel == DWORD || want == got {
        return same(row.close, row.values, want, got);
    }
    let (mask, shift) = match sdwa.dst_sel {
        sel @ 0..=3 => (0xff, 8 * u32::from(sel)),
        4 => (0xffff, 0),
        _ => (0xffff, 16),
    };
    let (w, g) = (want >> shift & mask, got >> shift & mask);
    let field = match row.close {
        Close::Ulps(n) => w.abs_diff(g) <= n,
        _ => mask == 0xffff && row.values == Values::Halves && half(w).is_nan() && half(g).is_nan(),
    };
    (want ^ got) & !(mask << shift) == 0 && field
}

pub fn check_sdwa(runs: &mut dyn Runs, which: &dyn Fn(&Row) -> bool) -> Vec<Outcome> {
    use Arg::V;
    let mut out = Vec::new();
    for row in rows().into_iter().filter(|r| !r.toward_zero && r.also.is_empty() && which(r)) {
        let (operands, compare) = match row.model {
            Model::V1(_) => (1, false),
            Model::V2(_) => (2, false),
            Model::Cmp(_) | Model::Cmpx(_) => (2, true),
            _ => continue,
        };
        let dst = if compare { None } else { Some(V(0)) };
        let sources = &[V(1), V(2)][..operands];
        if assemble_sdwa(row.name, dst, sources, WHOLE).is_none() {
            continue;
        }
        let floats = if row.values == Values::Ints { 0 } else { float_operands(row.name, operands) };
        let scaled = !compare && row.values != Values::Ints && float_result(row.name);
        let mut seen = Vec::new();
        for &(label, form) in &SDWA {
            let used = |k: usize| k < operands;
            let form = Sdwa {
                sel: [form.sel[0], if used(1) { form.sel[1] } else { DWORD }],
                sext: std::array::from_fn(|k| form.sext[k] && used(k) && floats >> k & 1 == 0),
                neg: std::array::from_fn(|k| form.neg[k] && used(k) && floats >> k & 1 == 1),
                abs: std::array::from_fn(|k| form.abs[k] && used(k) && floats >> k & 1 == 1),
                ..form
            };
            let partial = form.dst_sel != DWORD;
            if form == WHOLE || seen.contains(&form) || (compare && (partial || form.clamp || form.omod != 0)) || (!scaled && (form.clamp || form.omod != 0)) || (!compare && narrow(row.name) && !partial) {
                continue;
            }
            seen.push(form);
            let name: &'static str = Box::leak(format!("{} sdwa {label}", row.name).into_boxed_str());
            let mut outcome = Outcome { name, ..Outcome::default() };
            if let Err(why) = sweep_sdwa(runs, &row, operands, compare, form, &mut outcome) {
                outcome.skipped = Some(why);
            }
            out.push(outcome);
        }
    }
    out
}

pub fn covered_forms() -> std::collections::BTreeSet<String> {
    use Arg::V;
    use std::collections::BTreeSet;

    let mut out = BTreeSet::new();
    let record = |out: &mut BTreeSet<String>, words: Vec<u32>| {
        let code = program(&[words]);
        if let Ok(prog) = Program::new(&code, true)
            && let (Some(inst), Some(fields)) = (prog.insts.first(), prog.fields.first())
        {
            out.insert(crate::gfx10::form(inst, fields));
        }
    };

    for row in rows() {
        out.insert(row.name.to_owned());

        if row.values != Values::Ints && !row.toward_zero {
            let (operands, compare) = match row.model {
                Model::V1(_) => (1, false),
                Model::V2(_) => (2, false),
                Model::V3(_) => (3, false),
                Model::Cmp(_) | Model::Cmpx(_) => (2, true),
                _ => (0, false),
            };
            if operands > 0 && (compare || float_result(row.name)) {
                let packed = row.name.starts_with("v_fma_mix");
                let unclamped = row.name.starts_with("v_cube") || row.name == "v_pack_b32_f16";
                let floats = float_operands(row.name, operands);
                let dst = if compare { None } else { Some(V(0)) };
                let sources: &[(&str, Mods)] = if packed { &MIX_SOURCES } else { &[] };
                for &(_, mods) in MODIFIERS.iter().chain(sources) {
                    if (compare || unclamped) && (mods.clamp || mods.omod != 0)
                        || packed && mods.omod != 0
                    {
                        continue;
                    }
                    let mods = Mods { neg: mods.neg & floats, abs: mods.abs & floats, ..mods };
                    if mods == Mods::default() {
                        continue;
                    }
                    if let Some(words) = assemble(row.name, dst, &[V(1), V(2), V(3)][..operands], mods) {
                        record(&mut out, words);
                    }
                }
            }
        }

        if !row.toward_zero && row.also.is_empty() {
            let (operands, compare) = match row.model {
                Model::V1(_) => (1, false),
                Model::V2(_) => (2, false),
                Model::Cmp(_) | Model::Cmpx(_) => (2, true),
                _ => (0, false),
            };
            if operands > 0 {
                let dst = if compare { None } else { Some(V(0)) };
                let sources = &[V(1), V(2)][..operands];
                if assemble_sdwa(row.name, dst, sources, WHOLE).is_some() {
                    let floats = if row.values == Values::Ints { 0 } else { float_operands(row.name, operands) };
                    let scaled = !compare && row.values != Values::Ints && float_result(row.name);
                    for &(_, sdwa) in &SDWA {
                        let used = |k: usize| k < operands;
                        let sdwa = Sdwa {
                            sel: [sdwa.sel[0], if used(1) { sdwa.sel[1] } else { DWORD }],
                            sext: std::array::from_fn(|k| sdwa.sext[k] && used(k) && floats >> k & 1 == 0),
                            neg: std::array::from_fn(|k| sdwa.neg[k] && used(k) && floats >> k & 1 == 1),
                            abs: std::array::from_fn(|k| sdwa.abs[k] && used(k) && floats >> k & 1 == 1),
                            ..sdwa
                        };
                        let partial = sdwa.dst_sel != DWORD;
                        if sdwa == WHOLE
                            || (compare && (partial || sdwa.clamp || sdwa.omod != 0))
                            || (!scaled && (sdwa.clamp || sdwa.omod != 0))
                            || (!compare && narrow(row.name) && !partial)
                        {
                            continue;
                        }
                        if let Some(words) = assemble_sdwa(row.name, dst, sources, sdwa) {
                            record(&mut out, words);
                        }
                    }
                }
            }
        }
    }
    out
}

fn sweep_sdwa(runs: &mut dyn Runs, row: &Row, operands: usize, compare: bool, form: Sdwa, outcome: &mut Outcome) -> Result<(), String> {
    use Arg::V;
    let dst = if compare { None } else { Some(V(0)) };
    let words = assemble_sdwa(row.name, dst, &[V(1), V(2)][..operands], form).ok_or_else(|| format!("{} does not assemble with SDWA", row.name))?;
    let code = program(&[words]);
    let whole = (!compare && form.dst_sel != DWORD).then(|| assemble_sdwa(row.name, dst, &[V(1), V(2)][..operands], Sdwa { dst_sel: DWORD, dst_unused: 0, ..form })).flatten().map(|w| program(&[w]));
    let at = usize::from(if matches!(row.model, Model::Cmpx(_)) { EXEC } else { VCC });
    let mask = |end: &End| -> Result<u64, String> { Ok(u64::from(uniform(end, at)?) | u64::from(uniform(end, at + 1)?) << 32) };
    let before: [u32; 64] = std::array::from_fn(|lane| 0x9e37_79b9u32.wrapping_mul(lane as u32 + 1));
    for round in 0..vector_rounds(row.values, operands) {
        let (a, b) = (lanes(row.values, round, 0, operands), lanes(row.values, round, 1, operands));
        let start = Start { v: vec![(0, before), (1, a), (2, b)], ..Start::default() };
        let card = runs.run(&code, &start)?;
        let reference = Reference.run(&code, &start)?;
        let given = |lane: usize| format!("({:#010x}, {:#010x})", a[lane], b[lane]);
        if compare {
            let (got, want) = (mask(&card)?, mask(&reference)?);
            for lane in 0..64 {
                outcome.cases += 1;
                if (got ^ want) >> lane & 1 == 1 {
                    wrong(outcome, format!("{} gives {}, the interpreter {}", given(lane), got >> lane & 1, want >> lane & 1));
                }
            }
        } else {
            let whole = match &whole {
                Some(code) => Some((runs.run(code, &start)?, Reference.run(code, &start)?)),
                None => None,
            };
            for lane in 0..64 {
                let (got, want) = (card.v[0][lane], reference.v[0][lane]);
                outcome.cases += 1;
                let explained = whole.as_ref().is_some_and(|(card, reference)| {
                    let (got_whole, want_whole) = (card.v[0][lane], reference.v[0][lane]);
                    let agree = if row.values == Values::Halves { same(row.close, row.values, want_whole & 0xffff, got_whole & 0xffff) } else { same(row.close, row.values, want_whole, got_whole) };
                    agree && got == place(form, got_whole, before[lane]) && want == place(form, want_whole, before[lane])
                });
                if !sdwa_same(row, form, want, got) && !explained {
                    wrong(outcome, format!("{} over {:#010x} gives {got:#010x}, the interpreter {want:#010x}", given(lane), before[lane]));
                }
            }
        }
    }
    Ok(())
}

fn asm(name: &str, dst: Option<Arg>, src: &[Arg]) -> Result<Vec<u32>, String> {
    assemble(name, dst, src, Mods::default()).ok_or_else(|| format!("{name} does not assemble in this form"))
}

fn wrong(outcome: &mut Outcome, text: String) {
    if outcome.wrong.len() < 6 {
        outcome.wrong.push(text);
    } else if outcome.wrong.len() == 6 {
        outcome.wrong.push("...".into());
    }
}

fn vector_rounds(values: Values, operands: usize) -> usize {
    let n = match values {
        Values::Ints => INTS.len(),
        _ => FLOATS.len(),
    };
    match operands {
        1 => n.div_ceil(64).max(1),
        2 => (n * n).div_ceil(64),
        _ => 48,
    }
}

fn check_row(runs: &mut dyn Runs, row: &Row, outcome: &mut Outcome) -> Result<(), String> {
    use Arg::{S, V};
    let scc_from = asm("s_cmp_lg_u32", None, &[S(9), Arg::Code(128)])?;
    let scalars: Vec<u32> = INTS.iter().copied().step_by(2).chain([0xffff_ffff, 0x8000_0000, 0x0010_0018, 0x0008_001c]).collect();
    let pairs = |f: &mut dyn FnMut(u32, u32) -> Result<(), String>| -> Result<(), String> {
        for &a in &scalars {
            for &b in &scalars {
                f(a, b)?;
            }
        }
        Ok(())
    };
    let wides: Vec<u64> = scalars.iter().enumerate().map(|(k, &a)| u64::from(a) | u64::from(scalars[(k * 5 + 3) % scalars.len()]) << 32).collect();
    let told = |scc: Option<bool>, end: &End| scc.is_none_or(|want| end.scc.iter().all(|&got| got == want));
    match row.model {
        Model::V1(_) | Model::V2(_) | Model::V3(_) | Model::Acc(_) | Model::K(_) => {
            let (operands, code) = match row.model {
                Model::V1(_) => (1, program(&[asm(row.name, Some(V(0)), &[V(1)])?])),
                Model::V2(_) => (2, program(&[asm(row.name, Some(V(0)), &[V(1), V(2)])?])),
                Model::V3(_) => (3, program(&[asm(row.name, Some(V(0)), &[V(1), V(2), V(3)])?])),
                Model::Acc(_) => (3, program(&[asm(row.name, Some(V(0)), &[V(1), V(2)])?])),
                _ => (3, Vec::new()),
            };
            let rounds = vector_rounds(row.values, operands);
            for round in 0..rounds + usize::from(!row.also.is_empty()) {
                let given = |operand: usize| if round < rounds { lanes(row.values, round, operand, operands) } else { std::array::from_fn(|lane| row.also[lane % row.also.len()][operand]) };
                let (a, b, c) = (given(0), given(1), given(2));
                let (code, start) = match row.model {
                    Model::Acc(_) => (code.clone(), Start { s: vec![], v: vec![(1, a), (2, b), (0, c)], ..Start::default() }),
                    Model::K(_) => {
                        let k = if round < rounds { pick(row.values, round * 5 + 2) } else { c[0] };
                        let mut words = asm(row.name, Some(V(0)), &[V(1), V(2)])?;
                        words.push(k);
                        (program(&[words]), Start { s: vec![], v: vec![(1, a), (2, b), (3, [k; 64])], ..Start::default() })
                    }
                    _ => (code.clone(), Start { s: vec![], v: vec![(1, a), (2, b), (3, c)], ..Start::default() }),
                };
                let ways: Vec<(&str, Vec<u8>, Start)> = if row.toward_zero {
                    let to = |field: u32| vec![0xBA80_0881, field];
                    let written = program(&[to(3), asm(row.name, Some(V(0)), &[V(1), V(2), V(3)][..operands])?, to(0), asm("v_cvt_f16_f32", Some(V(7)), &[V(1)])?]);
                    let header = Start { float_mode: 0xCC, ..start.clone() };
                    vec![(" (MODE written)", written, start.clone()), (" (header 0xCC, the host's mode)", code.clone(), header.clone()), (" (header 0xCC, by instruction)", code, Start { host_rounds_halves: false, ..header })]
                } else {
                    vec![("", code, start.clone())]
                };
                for (way, code, start) in &ways {
                    let end = runs.run(code, start)?;
                    for lane in 0..64 {
                        let expected = match row.model {
                            Model::V1(m) => m(a[lane]),
                            Model::V2(m) => m(a[lane], b[lane]),
                            Model::V3(m) | Model::Acc(m) => m(a[lane], b[lane], c[lane]),
                            Model::K(m) => m(a[lane], start.v[2].1[lane], b[lane]),
                            _ => unreachable!(),
                        };
                        outcome.cases += 1;
                        if !same(row.close, row.values, expected, end.v[0][lane]) {
                            wrong(outcome, format!("({:#010x}, {:#010x}, {:#010x}) gives {:#010x}, the model {expected:#010x}{way}", a[lane], b[lane], c[lane], end.v[0][lane]));
                        }
                    }
                }
            }
        }
        Model::V64(m) => {
            let code = program(&[asm(row.name, Some(V(0)), &[V(2), V(4)])?]);
            for round in 0..24 {
                let a = lanes(row.values, round, 0, 3);
                let (lo, hi) = (lanes(row.values, round, 1, 3), lanes(row.values, round, 2, 3));
                let end = runs.run(&code, &Start { s: vec![], v: vec![(2, a), (4, lo), (5, hi)], ..Start::default() })?;
                for lane in 0..64 {
                    let value = u64::from(lo[lane]) | u64::from(hi[lane]) << 32;
                    let expected = m(a[lane], value);
                    let got = u64::from(end.v[0][lane]) | u64::from(end.v[1][lane]) << 32;
                    outcome.cases += 1;
                    if expected != got {
                        wrong(outcome, format!("({:#x}, {value:#x}) gives {got:#x}, the model {expected:#x}", a[lane]));
                    }
                }
            }
        }
        Model::Ds(m) => {
            let code = program(&[
                asm("ds_write_b32", None, &[V(3), V(1)])?,
                asm(row.name, None, &[V(3), V(2)])?,
                asm("ds_read_b32", Some(V(0)), &[V(3)])?,
            ]);
            let addr: [u32; 64] = std::array::from_fn(|lane| (lane as u32) * 4);
            for round in 0..vector_rounds(row.values, 2) {
                let (a, b) = (lanes(row.values, round, 0, 2), lanes(row.values, round, 1, 2));
                let end = runs.run(&code, &Start { s: vec![], v: vec![(1, a), (2, b), (3, addr)], ..Start::default() })?;
                for lane in 0..64 {
                    let expected = m(a[lane], b[lane]);
                    outcome.cases += 1;
                    if !same(row.close, row.values, expected, end.v[0][lane]) {
                        wrong(outcome, format!("({:#010x}, {:#010x}) gives {:#010x}, the model {expected:#010x}", a[lane], b[lane], end.v[0][lane]));
                    }
                }
            }
        }
        Model::Cmp(m) | Model::Cmpx(m) => {
            let x = matches!(row.model, Model::Cmpx(_));
            let code = program(&[asm(row.name, None, &[V(1), V(2)])?]);
            let at = usize::from(if x { EXEC } else { VCC });
            for round in 0..vector_rounds(row.values, 2) {
                let (a, b) = (lanes(row.values, round, 0, 2), lanes(row.values, round, 1, 2));
                let end = runs.run(&code, &Start { s: vec![], v: vec![(1, a), (2, b)], ..Start::default() })?;
                let mask = u64::from(uniform(&end, at)?) | u64::from(uniform(&end, at + 1)?) << 32;
                for lane in 0..64 {
                    outcome.cases += 1;
                    if (mask >> lane & 1 == 1) != m(a[lane], b[lane]) {
                        wrong(outcome, format!("({:#010x}, {:#010x}) gives {}, the model {}", a[lane], b[lane], mask >> lane & 1, u8::from(m(a[lane], b[lane]))));
                    }
                }
            }
        }
        Model::Carry(m, takes) => {
            let mut words = asm(row.name, Some(V(0)), &[V(1), V(2)])?;
            if words.len() == 2 {
                words[0] |= u32::from(VCC) << 8;
            }
            let code = program(&[words]);
            for round in 0..vector_rounds(row.values, 2) {
                let (a, b) = (lanes(row.values, round, 0, 2), lanes(row.values, round, 1, 2));
                let carry: u64 = if takes { 0x9669_c33c_5aa5_0ff0u64.rotate_left(round as u32) } else { 0 };
                let end = runs.run(&code, &Start { s: vec![(VCC, carry as u32), (VCC + 1, (carry >> 32) as u32)], v: vec![(1, a), (2, b)], ..Start::default() })?;
                let mask = u64::from(uniform(&end, usize::from(VCC))?) | u64::from(uniform(&end, usize::from(VCC) + 1)?) << 32;
                for lane in 0..64 {
                    let (value, out) = m(a[lane], b[lane], carry >> lane & 1 == 1);
                    outcome.cases += 1;
                    if value != end.v[0][lane] || out != (mask >> lane & 1 == 1) {
                        wrong(outcome, format!("({:#010x}, {:#010x}, carry {}) gives {:#010x} carry {}, the model {value:#010x} carry {}", a[lane], b[lane], carry >> lane & 1, end.v[0][lane], mask >> lane & 1, u8::from(out)));
                    }
                }
            }
        }
        Model::Mask(m) => {
            let code = program(&[asm(row.name, Some(V(0)), &[V(1), V(2)])?]);
            for round in 0..8 {
                let (a, b) = (lanes(row.values, round, 0, 2), lanes(row.values, round, 1, 2));
                let mask: u64 = 0xc3a5_0ff0_9669_3c5au64.rotate_left(7 * round as u32);
                let end = runs.run(&code, &Start { s: vec![(VCC, mask as u32), (VCC + 1, (mask >> 32) as u32)], v: vec![(1, a), (2, b)], ..Start::default() })?;
                for lane in 0..64 {
                    let expected = m(a[lane], b[lane], mask >> lane & 1 == 1);
                    outcome.cases += 1;
                    if expected != end.v[0][lane] {
                        wrong(outcome, format!("({:#010x}, {:#010x}, bit {}) gives {:#010x}, the model {expected:#010x}", a[lane], b[lane], mask >> lane & 1, end.v[0][lane]));
                    }
                }
            }
        }
        Model::S1(m) => {
            let code = program(&[asm(row.name, Some(S(0)), &[S(1)])?]);
            for &a in INTS {
                let end = runs.run(&code, &Start { s: vec![(1, a)], v: vec![], ..Start::default() })?;
                let (value, scc) = m(a);
                outcome.cases += 1;
                if uniform(&end, 0)? != value || !told(scc, &end) {
                    wrong(outcome, format!("({a:#010x}) gives {:#010x} scc {}, the model {value:#010x} scc {scc:?}", end.s[0][0], end.scc[0]));
                }
            }
        }
        Model::S2(_) | Model::S2c(_) | Model::Sc(_) => {
            let op = match row.model {
                Model::Sc(_) => asm(row.name, None, &[S(1), S(2)])?,
                _ => asm(row.name, Some(S(0)), &[S(1), S(2)])?,
            };
            let code = program(&[scc_from.clone(), op]);
            let mut k = 0u32;
            pairs(&mut |a, b| {
                k += 1;
                let carry = k.is_multiple_of(3);
                let end = runs.run(&code, &Start { s: vec![(1, a), (2, b), (9, u32::from(carry))], v: vec![], ..Start::default() })?;
                let (value, scc) = match row.model {
                    Model::S2(m) => m(a, b),
                    Model::S2c(m) => m(a, b, carry),
                    Model::Sc(m) => (0, Some(m(a, b))),
                    _ => unreachable!(),
                };
                let scc = match (row.model, scc) {
                    (Model::S2c(_), None) | (Model::S2(_), None) => Some(carry),
                    (_, scc) => scc,
                };
                outcome.cases += 1;
                let value_ok = matches!(row.model, Model::Sc(_)) || uniform(&end, 0)? == value;
                if !value_ok || !told(scc, &end) {
                    wrong(outcome, format!("({a:#010x}, {b:#010x}, scc {}) gives {:#010x} scc {}, the model {value:#010x} scc {scc:?}", u8::from(carry), end.s[0][0], end.scc[0]));
                }
                Ok(())
            })?;
        }
        Model::Sk(m) => {
            for &k in &[0i16, 1, 2, 7, -1, -2, 255, 256, 0x7fff, -0x8000, 0x1234, -0x1234] {
                let code = program(&[scc_from.clone(), asm(row.name, Some(S(0)), &[Arg::Code(k as u16)])?]);
                for (n, &d) in scalars.iter().enumerate() {
                    let carry = n % 2 == 0;
                    let end = runs.run(&code, &Start { s: vec![(0, d), (9, u32::from(carry))], v: vec![], ..Start::default() })?;
                    let (value, scc) = m(d, k, carry);
                    outcome.cases += 1;
                    if uniform(&end, 0)? != value || !told(scc.or(Some(carry)), &end) {
                        wrong(outcome, format!("({d:#010x}, {k}, scc {}) gives {:#010x} scc {}, the model {value:#010x} scc {scc:?}", u8::from(carry), end.s[0][0], end.scc[0]));
                    }
                }
            }
        }
        Model::Sck(m) => {
            for &k in &[0u16, 1, 2, 7, 0xffff, 0xfffe, 255, 256, 0x7fff, 0x8000, 0x1234] {
                let code = program(&[asm(row.name, Some(S(0)), &[Arg::Code(k)])?]);
                for &a in &scalars {
                    let end = runs.run(&code, &Start { s: vec![(0, a)], v: vec![], ..Start::default() })?;
                    outcome.cases += 1;
                    if !told(Some(m(a, k)), &end) {
                        wrong(outcome, format!("({a:#010x}, {k:#x}) gives scc {}, the model {}", end.scc[0], m(a, k)));
                    }
                }
            }
        }
        Model::W1(_) | Model::Wn(_) => {
            let code = program(&[asm(row.name, Some(S(0)), &[S(2)])?]);
            for &a in &wides {
                let end = runs.run(&code, &Start { s: vec![(2, a as u32), (3, (a >> 32) as u32)], v: vec![], ..Start::default() })?;
                outcome.cases += 1;
                let ok = match row.model {
                    Model::W1(m) => {
                        let (value, scc) = m(a);
                        uniform(&end, 0)? == value as u32 && uniform(&end, 1)? == (value >> 32) as u32 && told(scc, &end)
                    }
                    Model::Wn(m) => {
                        let (value, scc) = m(a);
                        uniform(&end, 0)? == value && told(scc, &end)
                    }
                    _ => unreachable!(),
                };
                if !ok {
                    wrong(outcome, format!("({a:#018x}) gives {:#010x}:{:#010x} scc {}", end.s[0][1], end.s[0][0], end.scc[0]));
                }
            }
        }
        Model::W2(_) | Model::W2c(_) | Model::Ws(_) | Model::Wc(_) => {
            let op = match row.model {
                Model::Wc(_) => asm(row.name, None, &[S(2), S(4)])?,
                _ => asm(row.name, Some(S(0)), &[S(2), S(4)])?,
            };
            let code = program(&[scc_from.clone(), op]);
            for (i, &a) in wides.iter().enumerate() {
                for (j, &b) in wides.iter().enumerate().step_by(2) {
                    let carry = (i + j) % 3 == 0;
                    let end = runs.run(&code, &Start { s: vec![(2, a as u32), (3, (a >> 32) as u32), (4, b as u32), (5, (b >> 32) as u32), (9, u32::from(carry))], v: vec![], ..Start::default() })?;
                    let (value, scc) = match row.model {
                        Model::W2(m) => m(a, b),
                        Model::W2c(m) => m(a, b, carry),
                        Model::Ws(m) => m(a, b as u32),
                        Model::Wc(m) => (0, Some(m(a, b))),
                        _ => unreachable!(),
                    };
                    outcome.cases += 1;
                    let value_ok = matches!(row.model, Model::Wc(_)) || (uniform(&end, 0)? == value as u32 && uniform(&end, 1)? == (value >> 32) as u32);
                    if !value_ok || !told(scc.or(Some(carry)), &end) {
                        wrong(outcome, format!("({a:#018x}, {b:#018x}, scc {}) gives {:#010x}:{:#010x} scc {}, the model {value:#018x} scc {scc:?}", u8::from(carry), end.s[0][1], end.s[0][0], end.scc[0]));
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_turns_lowering_follows_the_interpreter_over_every_binary16() {
        use crate::gfx10::exec::num::{f16_to_f32, f64_to_f16};
        use Arg::V;
        let code = program(&[
            assemble("v_sin_f16", Some(V(0)), &[V(2)], Mods::default()).unwrap(),
            assemble("v_cos_f16", Some(V(1)), &[V(2)], Mods::default()).unwrap(),
        ]);
        let nan = |h: u32| h & 0x7c00 == 0x7c00 && h & 0x3ff != 0;
        let mut wrong = Vec::new();
        for base in (0..1u32 << 16).step_by(64) {
            let start = Start { v: vec![(2, std::array::from_fn(|lane| base + lane as u32))], ..Start::default() };
            let interpreted = Reference.run(&code, &start).unwrap();
            for (register, name) in ["v_sin_f16", "v_cos_f16"].iter().enumerate() {
                for (lane, &value) in interpreted.v[register].iter().enumerate() {
                    let x = base + lane as u32;
                    let expected = value & 0xffff;
                    let got = if nan(x) { x } else { u32::from(f64_to_f16(f64::from(crate::spirv::turns_fixed(f16_to_f32(x as u16), register == 1, true)), false)) };
                    if got != expected && !(nan(got) && nan(expected)) {
                        wrong.push(format!("{name}({x:#06x}) is {got:#06x}, the interpreter {expected:#06x}"));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} of 131072\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn the_reference_follows_the_models() {
        let failed: Vec<String> = check(&mut Reference, &|_| true)
            .into_iter()
            .filter(|o| o.skipped.is_some() || !o.wrong.is_empty())
            .map(|o| format!("{}{}: {}{}", o.name, if o.toward_zero { " toward zero" } else { "" }, o.skipped.unwrap_or_default(), o.wrong.join("; ")))
            .collect();
        assert!(failed.is_empty(), "{} instructions leave their models:\n{}", failed.len(), failed.join("\n"));
    }
}
