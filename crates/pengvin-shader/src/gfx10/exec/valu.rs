use super::num::{self, f16_to_f32, f32_to_f16, f64_to_f16};
use super::{APPROX, EXEC, InterpKind, M0, Machine, NAN, OPAQUE, Trap, VCC, Val, plain};
use crate::gfx10::{Dpp, Instruction, Operand, Sdwa, Valu};
use std::cmp::Ordering::{Equal, Greater, Less};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Bits,
    F32,
    F16,
}

fn src_ty(name: &str, idx: usize) -> Ty {
    let last = name.rsplit('_').next().unwrap_or("");
    let ty = match last {
        "f32" => Ty::F32,
        "f16" => Ty::F16,
        _ => Ty::Bits,
    };
    match name {
        "v_ldexp_f32" | "v_cmp_class_f32" | "v_cmpx_class_f32" | "v_cmp_class_f16" | "v_cmpx_class_f16" | "v_ldexp_f16"
            if idx == 1 =>
        {
            Ty::Bits
        }
        "v_cvt_pk_u8_f32" if idx > 0 => Ty::Bits,
        _ => ty,
    }
}

fn dst_ty(name: &str) -> Ty {
    let mut parts = name.split('_');
    if parts.nth(1) == Some("cvt") {
        return match parts.next() {
            Some("f32") => Ty::F32,
            Some("f16") => Ty::F16,
            _ => Ty::Bits,
        };
    }
    if name.contains("_cmp") || name == "v_pack_b32_f16" {
        return Ty::Bits;
    }
    match name.rsplit('_').next() {
        Some("f32") => Ty::F32,
        Some("f16") => Ty::F16,
        _ => Ty::Bits,
    }
}

/// Whether a VALU result is 16 bits, which leaves the other half of its register as it was
/// (`Machine::valu`'s `partial`); pcrel takes its taint from that half too.
pub(crate) fn writes_half(name: &str) -> bool {
    !name.starts_with("v_pk_") && (dst_ty(name) == Ty::F16 || narrow(name))
}

fn narrow(name: &str) -> bool {
    if matches!(name, "v_cvt_u16_f16" | "v_cvt_i16_f16" | "v_cvt_norm_u16_f16" | "v_cvt_norm_i16_f16") {
        return true;
    }
    matches!(name.rsplit('_').next(), Some("u16" | "i16" | "b16")) && !name.contains("_pk_") && !name.contains("cvt") && !mixed16(name)
}

/// 16-bit sources 0 and 1 (selected by op_sel), a 32-bit source 2 and a 32-bit result.
fn mixed16(name: &str) -> bool {
    matches!(name, "v_mad_u32_u16" | "v_mad_i32_i16" | "v_sad_u16")
}

fn select(v: u32, sel: u8, sext: bool) -> u32 {
    match sel {
        0..=3 => {
            let b = v >> (8 * u32::from(sel)) & 0xFF;
            if sext { b as u8 as i8 as i32 as u32 } else { b }
        }
        4 | 5 => {
            let w = v >> (16 * u32::from(sel - 4)) & 0xFFFF;
            if sext { w as u16 as i16 as i32 as u32 } else { w }
        }
        _ => v,
    }
}

fn place(old: u32, r: u32, sel: u8, unused: u8) -> u32 {
    let (shift, bits) = match sel {
        0..=3 => (8 * u32::from(sel), 8),
        4 | 5 => (16 * u32::from(sel - 4), 16),
        _ => return r,
    };
    let mask = ((1u32 << bits) - 1) << shift;
    let field = r << shift & mask;
    match unused {
        0 => field,
        1 => {
            let top = shift + bits;
            let sign = r >> (bits - 1) & 1 == 1;
            let high = if top < 32 && sign { u32::MAX << top } else { 0 };
            field | high
        }
        _ => old & !mask | field,
    }
}

fn cmp_i<T: PartialOrd>(op: &str, a: T, b: T) -> Option<bool> {
    Some(match op {
        "f" => false,
        "lt" => a < b,
        "eq" => a == b,
        "le" => a <= b,
        "gt" => a > b,
        "ne" | "lg" => a != b,
        "ge" => a >= b,
        "t" | "tru" => true,
        _ => return None,
    })
}

/// `v_cmp_{op}_f*` on the order of the two values: `None` is unordered, a NaN on either side, so
/// `lg` is false and every `n*` true on a NaN.
fn cmp_f(op: &str, a: f64, b: f64) -> Option<bool> {
    let o = a.partial_cmp(&b);
    Some(match op {
        "f" => false,
        "lt" => o == Some(Less),
        "eq" => o == Some(Equal),
        "le" => matches!(o, Some(Less | Equal)),
        "gt" => o == Some(Greater),
        "lg" => matches!(o, Some(Less | Greater)),
        "ge" => matches!(o, Some(Greater | Equal)),
        "o" => o.is_some(),
        "u" => o.is_none(),
        "nge" => !matches!(o, Some(Greater | Equal)),
        "nlg" => !matches!(o, Some(Less | Greater)),
        "ngt" => o != Some(Greater),
        "nle" => !matches!(o, Some(Less | Equal)),
        "neq" => o != Some(Equal),
        "nlt" => o != Some(Less),
        "tru" => true,
        _ => return None,
    })
}

fn clamp01(x: f32) -> f32 {
    num::clamp01(f64::from(x)) as f32
}

fn fop(name: &str, a: f32, b: f32, c: f32) -> Option<(f32, u8)> {
    let (wa, wb, wc) = (f64::from(a), f64::from(b), f64::from(c));
    let product = num::settled(a * b, wa * wb);
    Some(match name {
        "add" => (num::flushed(a + b), 0),
        "sub" => (num::flushed(a - b), 0),
        "subrev" => (num::flushed(b - a), 0),
        "mul" => (product, 0),
        "mul_legacy" => (if a == 0.0 || b == 0.0 { 0.0 } else { product }, 0),
        "min" => (num::min32(a, b), 0),
        "max" => (num::max32(a, b), 0),
        "mac" | "mad" | "madmk" | "madak" => (num::flushed(product + c), 0),
        "fmac" | "fma" | "fmamk" | "fmaak" => (num::settled(a.mul_add(b, c), wa.mul_add(wb, wc)), 0),
        "mad_legacy" | "fma_legacy" | "mac_legacy" | "fmac_legacy" => {
            let value = if a == 0.0 || b == 0.0 {
                num::flushed(0.0 + c)
            } else {
                num::settled(a.mul_add(b, c), wa.mul_add(wb, wc))
            };
            (value, 0)
        }
        "min3" => (num::min32(num::min32(a, b), c), 0),
        "max3" => (num::max32(num::max32(a, b), c), 0),
        "med3" => {
            if a.is_nan() || b.is_nan() || c.is_nan() {
                (num::min32(num::min32(a, b), c), 0)
            } else {
                (num::max32(num::min32(a, b), num::min32(num::max32(a, b), c)), 0)
            }
        }
        "fract" => {
            let r = a - a.floor();
            (if r.is_nan() { r } else { r.min(f32::from_bits(0x3F7F_FFFF)) }, 0)
        }
        "trunc" => (a.trunc(), 0),
        "ceil" => (a.ceil(), 0),
        "floor" => (a.floor(), 0),
        "rndne" => (num::rndne32(a), 0),
        "exp" => (num::flushed(wa.exp2() as f32), APPROX),
        "log" => (num::flushed(wa.log2() as f32), APPROX),
        "rcp" | "rcp_iflag" => (num::settled(1.0 / a, 1.0 / wa), APPROX),
        "rsq" => (num::flushed((1.0 / wa.sqrt()) as f32), APPROX),
        "sqrt" => (num::flushed(a.sqrt()), APPROX),
        "sin" | "cos" => {
            let r = if a.is_nan() {
                // MODE.IEEE is not modeled. The non-IEEE SFU preserves the NaN bits.
                a
            } else if a.is_infinite() {
                f32::from_bits(0xffc0_0000)
            } else {
                // Reduce exactly in turns before using libm, including finite angles above 256.
                let t = wa - wa.round();
                if name == "sin" {
                    if a == 0.0 { a } else if t == 0.0 || t.abs() == 0.5 { 0.0 } else { (t * std::f64::consts::TAU).sin() as f32 }
                } else if t.abs() == 0.25 {
                    0.0
                } else {
                    (t * std::f64::consts::TAU).cos() as f32
                }
            };
            (num::flushed(r), APPROX)
        }
        // With IEEE_MODE clear, as the silicon cases run, a NaN mantissa is written as it is.
        "ldexp" if a.is_nan() => (a, 0),
        "ldexp" => {
            let exact = wa * 2f64.powi((b.to_bits() as i32).clamp(-400, 400));
            (num::settled(exact as f32, exact), 0)
        }
        _ => return None,
    })
}

fn cube(name: &str, xb: u32, yb: u32, zb: u32) -> Option<u32> {
    if !matches!(name, "cubeid" | "cubema" | "cubesc" | "cubetc") {
        return None;
    }
    const SIGN: u32 = 0x8000_0000;
    let [x, y, z] = [xb, yb, zb].map(|w| f32::from_bits(num::flush32(w)));
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let (major, face, sc, tc) = if az >= ax && az >= ay {
        (z, 4.0f32, if z < 0.0 { xb ^ SIGN } else { xb }, yb ^ SIGN)
    } else if ay >= ax {
        (y, 2.0, xb, if y < 0.0 { zb ^ SIGN } else { zb })
    } else {
        (x, 0.0, if x < 0.0 { zb } else { zb ^ SIGN }, yb ^ SIGN)
    };
    Some(match name {
        "cubeid" => (if major < 0.0 { face + 1.0 } else { face }).to_bits(),
        "cubesc" => sc,
        "cubetc" => tc,
        _ if major == 0.0 => 0,
        _ => num::flush32((2.0 * major).to_bits()),
    })
}

fn iop(name: &str, a: u32, b: u32, c: u32) -> Option<u32> {
    let s24 = |x: u32| ((x << 8) as i32) >> 8;
    let (ia, ib, ic) = (a as i32, b as i32, c as i32);
    Some(match name {
        "v_mov_b32" => a,
        "v_not_b32" => !a,
        "v_bfrev_b32" => a.reverse_bits(),
        "v_ffbh_u32" => {
            if a == 0 {
                u32::MAX
            } else {
                a.leading_zeros()
            }
        }
        "v_ffbl_b32" => {
            if a == 0 {
                u32::MAX
            } else {
                a.trailing_zeros()
            }
        }
        "v_ffbh_i32" => {
            let n = if ia < 0 { a.leading_ones() } else { a.leading_zeros() };
            if n == 32 { u32::MAX } else { n }
        }
        "v_add_nc_u32" | "v_add_nc_i32" => a.wrapping_add(b),
        "v_sub_nc_u32" | "v_sub_nc_i32" => a.wrapping_sub(b),
        "v_subrev_nc_u32" => b.wrapping_sub(a),
        "v_and_b32" => a & b,
        "v_or_b32" => a | b,
        "v_xor_b32" => a ^ b,
        "v_xnor_b32" => !(a ^ b),
        "v_lshlrev_b32" => b << (a & 31),
        "v_lshrrev_b32" => b >> (a & 31),
        "v_ashrrev_i32" => (ib >> (a & 31)) as u32,
        "v_max_i32" => ia.max(ib) as u32,
        "v_min_i32" => ia.min(ib) as u32,
        "v_max_u32" => a.max(b),
        "v_min_u32" => a.min(b),
        "v_mul_lo_u32" | "v_mul_lo_i32" => a.wrapping_mul(b),
        "v_mul_hi_u32" => ((u64::from(a) * u64::from(b)) >> 32) as u32,
        "v_mul_hi_i32" => ((i64::from(ia) * i64::from(ib)) >> 32) as u32,
        "v_mul_u32_u24" => (a & 0xFF_FFFF).wrapping_mul(b & 0xFF_FFFF),
        "v_mul_hi_u32_u24" => ((u64::from(a & 0xFF_FFFF) * u64::from(b & 0xFF_FFFF)) >> 32) as u32,
        "v_mul_i32_i24" => s24(a).wrapping_mul(s24(b)) as u32,
        "v_mul_hi_i32_i24" => ((i64::from(s24(a)) * i64::from(s24(b))) >> 32) as u32,
        "v_mad_u32_u24" => (a & 0xFF_FFFF).wrapping_mul(b & 0xFF_FFFF).wrapping_add(c),
        "v_mad_i32_i24" => s24(a).wrapping_mul(s24(b)).wrapping_add(ic) as u32,
        "v_mad_u32_u16" => (a & 0xFFFF).wrapping_mul(b & 0xFFFF).wrapping_add(c),
        "v_mad_i32_i16" => i32::from(a as i16).wrapping_mul(i32::from(b as i16)).wrapping_add(ic) as u32,
        "v_bfe_u32" => {
            let (at, w) = (b & 31, c & 31);
            if w == 0 { 0 } else { a >> at & ((1u32 << w) - 1) }
        }
        "v_bfe_i32" => {
            let (at, w) = (b & 31, c & 31);
            if w == 0 {
                0
            } else {
                let f = (ia >> at) as u32 & ((1u32 << w) - 1);
                (((f << (32 - w)) as i32) >> (32 - w)) as u32
            }
        }
        "v_bfi_b32" => a & b | !a & c,
        "v_bfm_b32" => ((1u32 << (a & 31)) - 1) << (b & 31),
        "v_alignbit_b32" => ((u64::from(a) << 32 | u64::from(b)) >> (c & 31)) as u32,
        "v_alignbyte_b32" => ((u64::from(a) << 32 | u64::from(b)) >> (8 * (c & 3))) as u32,
        "v_add3_u32" => a.wrapping_add(b).wrapping_add(c),
        "v_lshl_add_u32" => (a << (b & 31)).wrapping_add(c),
        "v_add_lshl_u32" => a.wrapping_add(b) << (c & 31),
        "v_lshl_or_b32" => a << (b & 31) | c,
        "v_and_or_b32" => a & b | c,
        "v_or3_b32" => a | b | c,
        "v_xor3_b32" => a ^ b ^ c,
        "v_xad_u32" => (a ^ b).wrapping_add(c),
        "v_min3_i32" => ia.min(ib).min(ic) as u32,
        "v_max3_i32" => ia.max(ib).max(ic) as u32,
        "v_med3_i32" => ia.min(ib).max(ia.max(ib).min(ic)) as u32,
        "v_min3_u32" => a.min(b).min(c),
        "v_max3_u32" => a.max(b).max(c),
        "v_med3_u32" => a.min(b).max(a.max(b).min(c)),
        "v_bcnt_u32_b32" => a.count_ones().wrapping_add(b),
        "v_cvt_pk_u16_u32" => a.min(0xFFFF) | b.min(0xFFFF) << 16,
        "v_cvt_pk_i16_i32" => (ia.clamp(-32768, 32767) as u32 & 0xFFFF) | (ib.clamp(-32768, 32767) as u32) << 16,
        "v_pack_b32_f16" => a & 0xFFFF | b << 16,
        "v_add_nc_u16" | "v_add_nc_i16" => a.wrapping_add(b) & 0xFFFF,
        "v_sub_nc_u16" | "v_sub_nc_i16" => a.wrapping_sub(b) & 0xFFFF,
        "v_mul_lo_u16" => a.wrapping_mul(b) & 0xFFFF,
        "v_lshlrev_b16" => (b << (a & 15)) & 0xFFFF,
        "v_lshrrev_b16" => (b & 0xFFFF) >> (a & 15),
        "v_ashrrev_i16" => ((b as u16 as i16) >> (a & 15)) as u16 as u32,
        "v_max_u16" => (a & 0xFFFF).max(b & 0xFFFF),
        "v_min_u16" => (a & 0xFFFF).min(b & 0xFFFF),
        "v_max_i16" => (a as u16 as i16).max(b as u16 as i16) as u16 as u32,
        "v_min_i16" => (a as u16 as i16).min(b as u16 as i16) as u16 as u32,
        "v_perm_b32" => {
            let src = u64::from(a) << 32 | u64::from(b);
            let mut r = 0u32;
            for k in 0..4 {
                let sel = c >> (8 * k) & 0xFF;
                let byte = match sel {
                    0..=7 => (src >> (8 * sel)) as u32 & 0xFF,
                    8..=11 => ((src >> ((sel - 8) * 16 + 15)) as u32 & 1) * 0xFF,
                    12 => 0,
                    _ => 0xFF,
                };
                r |= byte << (8 * k);
            }
            r
        }
        _ => return None,
    })
}

impl Machine<'_> {
    fn vconst(&self, c: u8, ty: Ty) -> Val {
        let half = |f: f32| u64::from(f32_to_f16(f, false));
        let v = match (c, ty) {
            (240..=248, Ty::F16) => match c {
                240 => half(0.5),
                241 => half(-0.5),
                242 => half(1.0),
                243 => half(-1.0),
                244 => half(2.0),
                245 => half(-2.0),
                246 => half(4.0),
                247 => half(-4.0),
                _ => 0x3118,
            },
            _ => return self.scalar(&Operand::Const(c)),
        };
        Val { v, t: 0, o: 0 }
    }

    fn vread(&self, op: &Operand, lane: usize, ty: Ty) -> Val {
        match *op {
            Operand::Vector { reg, .. } => {
                let r = usize::from(reg);
                Val { v: u64::from(self.wave.v[r][lane]), t: self.wave.vt[r][lane], o: self.wave.vo[r][lane] }
            }
            Operand::Const(c) => self.vconst(c, ty),
            _ => self.scalar(op),
        }
    }

    fn vread64(&self, op: &Operand, lane: usize, signed: bool) -> Val {
        match *op {
            Operand::Vector { reg, dwords } => {
                let lo = self.vread(op, lane, Ty::Bits);
                if dwords < 2 {
                    return lo;
                }
                let hi = self.vread(&Operand::Vector { reg: reg.wrapping_add(1), dwords: 1 }, lane, Ty::Bits);
                Val { v: lo.v | hi.v << 32, t: lo.t | hi.t, o: 0 }
            }
            _ => self.scalar64(op, signed),
        }
    }

    fn read_f64(&self, v: &Valu, idx: usize, lane: usize) -> (f64, u8) {
        let val = match v.src[idx] {
            Operand::Literal(x) => Val { v: u64::from(x) << 32, ..Val::default() },
            _ => self.vread64(&v.src[idx], lane, false),
        };
        let x = f64::from_bits(val.v);
        let x = if v.abs >> idx & 1 != 0 { x.abs() } else { x };
        // Either 32-bit word can be the payload of a prior f32 NaN.
        // Do not turn that uncertain bit pattern into an exact f64.
        let t = plain(val.t);
        let t = (t & (APPROX | OPAQUE)) | if t & super::PCREL != 0 { OPAQUE } else { 0 };
        (if v.neg >> idx & 1 != 0 { -x } else { x }, t)
    }

    fn double(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), Trap> {
        let Some(Operand::Vector { reg, dwords }) = v.dst else {
            return self.unsupported(inst, name);
        };
        // The host operations here only model nearest rounding, with f64 denormals preserved.
        if self.wave.round16() != 0 || v.omod != 0 || v.clamp || v.sdwa.is_some() || v.dpp.is_some() {
            return self.unsupported(inst, name);
        }
        let scale_dst = if name == "v_div_scale_f64" {
            let Some(Operand::Scalar { code, .. }) = v.carry else {
                return self.unsupported(inst, name);
            };
            if v.src[0] != v.src[1] && v.src[0] != v.src[2] {
                return self.unsupported(inst, "v_div_scale_f64 with a distinct first source");
            }
            Some(code)
        } else {
            None
        };
        let exec = self.exec();
        let vcc = self.mask(VCC);
        let mut scale_mask = 0;
        let mut scale_t = self.exec_t();
        for lane in (0..self.lanes()).filter(|l| exec >> l & 1 == 1) {
            let (bits, t) = match name {
                "v_rcp_f64" => {
                    let (a, at) = self.read_f64(v, 0, lane);
                    let f = 1.0 / a;
                    (f.to_bits(), at | if f.is_nan() { OPAQUE } else { APPROX })
                }
                "v_div_scale_f64" | "v_div_fmas_f64" | "v_div_fixup_f64" => {
                    let (a, at) = self.read_f64(v, 0, lane);
                    let (b, bt) = self.read_f64(v, 1, lane);
                    let (c, ct) = self.read_f64(v, 2, lane);
                    let mut t = at | bt | ct;
                    let f = match name {
                        "v_div_scale_f64" => {
                            let (f, flag) = num::div_scale64(a, b, c, v.src[0] == v.src[1]);
                            scale_mask |= u64::from(flag) << lane;
                            scale_t |= bt | ct;
                            f
                        }
                        "v_div_fmas_f64" => {
                            t |= plain(vcc.t);
                            let f = num::div_fmas64(a, b, c, vcc.v >> lane & 1 != 0);
                            if f.is_nan() { t |= OPAQUE; }
                            f
                        }
                        _ => {
                            // Special operands determine the result independently of the estimate.
                            if !b.is_finite() || !c.is_finite() || b == 0.0 || c == 0.0 || num::fixup_underflows(b, c) {
                                t = bt | ct;
                            }
                            num::div_fixup64(a, b, c)
                        }
                    };
                    (f.to_bits(), t)
                }
                "v_cvt_f64_i32" | "v_cvt_f64_u32" | "v_cvt_f64_f32" => {
                    let Some(a) = self.prepared(name, v, 0, lane, false) else { continue };
                    let raw = a.v as u32;
                    let f = match name {
                        "v_cvt_f64_i32" => f64::from(raw as i32),
                        "v_cvt_f64_u32" => f64::from(raw),
                        _ => f64::from(f32::from_bits(num::flush32(raw))),
                    };
                    (f.to_bits(), (a.t & (APPROX | OPAQUE)) | if f.is_nan() { OPAQUE } else { 0 })
                }
                "v_cvt_i32_f64" | "v_cvt_u32_f64" | "v_cvt_f32_f64" => {
                    let (a, t) = self.read_f64(v, 0, lane);
                    let (bits, t) = match name {
                        // The native conversions return zero for NaN and
                        // saturate outside the integer range, just like Rust casts.
                        "v_cvt_i32_f64" => (a as i32 as u32, t),
                        "v_cvt_u32_f64" => (a as u32, t),
                        _ => {
                            let f = num::narrowed(a);
                            (f.to_bits(), t | if f.is_nan() { NAN } else { 0 })
                        }
                    };
                    (u64::from(bits), t)
                }
                "v_add_f64" | "v_mul_f64" | "v_fma_f64" => {
                    let (a, at) = self.read_f64(v, 0, lane);
                    let (b, bt) = self.read_f64(v, 1, lane);
                    let (f, ct) = match name {
                        "v_add_f64" => (a + b, 0),
                        "v_mul_f64" => (a * b, 0),
                        _ => {
                            let (c, t) = self.read_f64(v, 2, lane);
                            (a.mul_add(b, c), t)
                        }
                    };
                    (f.to_bits(), at | bt | ct | if f.is_nan() { OPAQUE } else { 0 })
                }
                _ => return self.unsupported(inst, name),
            };
            self.set_v(reg, lane, bits as u32, t, 0);
            if dwords == 2 {
                self.set_v(reg.wrapping_add(1), lane, (bits >> 32) as u32, t, 0);
            }
        }
        if let Some(dst) = scale_dst {
            self.set_mask(dst, scale_mask, scale_t);
        }
        Ok(())
    }

    pub(crate) fn set_v(&mut self, reg: u8, lane: usize, v: u32, t: u8, o: u64) {
        let r = usize::from(reg);
        let t = t | self.exec_t();
        let shared = self.program.shared_vgpr(reg);
        for lane in [lane, lane ^ 32]
            .into_iter()
            .take(if shared { 2 } else { 1 })
        {
            self.wave.v[r][lane] = v;
            self.wave.vt[r][lane] = t;
            self.wave.vo[r][lane] = o;
        }
    }

    fn dpp_source(&self, dpp: Dpp, lane: usize) -> Option<Option<usize>> {
        let lanes = self.lanes();
        let exec = self.exec();
        let row = lane & !15;
        let k = lane & 15;
        let (source, fi, zero, masked) = match dpp {
            Dpp::Lanes { sel, fi } => {
                let j = lane & !7 | (sel >> (3 * (lane & 7)) & 7) as usize;
                (Some(j), fi, true, false)
            }
            Dpp::Row { ctrl, row_mask, bank_mask, bound_ctrl, fi } => {
                let n = usize::from(ctrl & 15);
                let j = match ctrl {
                    0x00..=0xFF => Some(lane & !3 | usize::from(ctrl >> (2 * (lane & 3)) & 3)),
                    0x101..=0x10F => (k + n <= 15).then(|| lane + n),
                    0x111..=0x11F => (k >= n).then(|| lane - n),
                    0x121..=0x12F => Some(row | (k + 16 - n) & 15),
                    0x130 => (lane + 1 < lanes).then(|| lane + 1),
                    0x134 => Some((lane + 1) % lanes),
                    0x138 => lane.checked_sub(1),
                    0x13C => Some((lane + lanes - 1) % lanes),
                    0x140 => Some(row | (15 - k)),
                    0x141 => Some(lane & !7 | (7 - (lane & 7))),
                    0x150..=0x15F => Some(row | n),
                    0x160..=0x16F => Some(row | k ^ n),
                    _ => return None,
                };
                let enabled = row_mask >> (lane >> 4 & 3) & 1 == 1 && bank_mask >> (k >> 2) & 1 == 1;
                (j, fi, bound_ctrl, !enabled)
            }
        };
        if masked {
            return Some(None);
        }
        let live = source.filter(|&j| j < lanes && (fi || exec >> j & 1 == 1));
        Some(match live {
            Some(j) => Some(j),
            // DPP8 with FI clear uses a defined zero for an inactive source.
            // DPP16 does the same when bound control asks for a zero.
            None if zero => Some(usize::MAX),
            None => None,
        })
    }

    fn prepared(&mut self, name: &str, v: &Valu, idx: usize, lane: usize, wide16: bool) -> Option<Val> {
        let ty = src_ty(name, idx);
        let op = &v.src[idx];
        let mut val = match (idx, v.dpp) {
            (0, Some(dpp)) => match self.dpp_source(dpp, lane)? {
                None => return None,
                Some(usize::MAX) => Val::default(),
                Some(j) => self.vread(op, j, ty),
            },
            _ => self.vread(op, lane, ty),
        };
        let mut x = val.v as u32;
        if let Some(Sdwa { src_sel, sext, .. }) = v.sdwa
            && idx < 2
        {
            x = select(x, src_sel[idx], sext >> idx & 1 == 1);
        } else if (ty == Ty::F16 || wide16 && ty != Ty::F32) && !matches!(op, Operand::Const(_)) {
            x = if v.sdwa.is_none() && v.opsel >> idx & 1 == 1 && wide16 { x >> 16 } else { x & 0xFFFF };
        }
        // VOP3 abs and neg act on the sign bit of a float opcode's integer sources too.
        let sign = match (ty, name) {
            (Ty::F32, _) => 0x8000_0000,
            (Ty::F16, _) => 0x8000,
            (Ty::Bits, "v_cndmask_b32" | "v_ldexp_f32" | "v_cvt_pk_u8_f32") => 0x8000_0000,
            (Ty::Bits, "v_ldexp_f16") => 0x8000,
            (Ty::Bits, _) => 0,
        };
        if sign != 0 {
            if v.abs >> idx & 1 == 1 {
                x &= !sign;
            }
            if v.neg >> idx & 1 == 1 {
                x ^= sign;
            }
        }
        val.v = u64::from(x);
        Some(val)
    }

    pub(crate) fn valu(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), Trap> {
        if matches!(name, "v_nop" | "v_pipeflush" | "v_clrexcp") {
            return Ok(());
        }
        let lanes = self.lanes();
        let exec = self.exec();
        let et = self.exec_t();
        let vop3 = matches!(inst.encoding, crate::gfx10::Encoding::Vop3 | crate::gfx10::Encoding::Vop3p);

        match name {
            "v_cvt_f64_i32" | "v_cvt_f64_u32" | "v_cvt_f64_f32"
            | "v_cvt_i32_f64" | "v_cvt_u32_f64" | "v_cvt_f32_f64"
            | "v_add_f64" | "v_mul_f64" | "v_fma_f64" | "v_rcp_f64"
            | "v_div_scale_f64" | "v_div_fmas_f64" | "v_div_fixup_f64" => return self.double(inst, name, v),
            "v_readfirstlane_b32" => {
                let lane = if exec == 0 { 0 } else { exec.trailing_zeros() as usize };
                let x = self.vread(&v.src[0], lane, Ty::Bits);
                if let Some(Operand::Scalar { code, .. }) = v.dst {
                    self.set_s(code, x.v as u32, x.t | et, x.o);
                }
                return Ok(());
            }
            "v_readlane_b32" => {
                let sel = self.scalar(&v.src[1]);
                let lane = sel.v as usize & (lanes - 1);
                let x = self.vread(&v.src[0], lane, Ty::Bits);
                if let Some(Operand::Scalar { code, .. }) = v.dst {
                    self.set_s(code, x.v as u32, x.t | plain(sel.t), x.o);
                }
                return Ok(());
            }
            "v_writelane_b32" => {
                let x = self.scalar(&v.src[0]);
                let sel = self.scalar(&v.src[1]);
                let lane = sel.v as usize & (lanes - 1);
                if let Some(Operand::Vector { reg, .. }) = v.dst {
                    let r = usize::from(reg);
                    // A shared VGPR is one 32-lane register: the lane's twin in the other half reads it too.
                    let shared = self.program.shared_vgpr(reg);
                    for lane in [lane, lane ^ 32].into_iter().take(if shared { 2 } else { 1 }) {
                        self.wave.v[r][lane] = x.v as u32;
                        self.wave.vt[r][lane] = x.t | plain(sel.t) | self.wave.ctl;
                        self.wave.vo[r][lane] = x.o;
                    }
                }
                return Ok(());
            }
            "v_movrels_b32" | "v_movreld_b32" => {
                let (Some(Operand::Vector { reg: dst, .. }), [src]) = (v.dst, v.src.as_slice()) else {
                    return self.unsupported(inst, name);
                };
                let offset = self.get_s(M0);
                let limit = u64::from(self.program.relative_top());
                let (dst, src) = if name == "v_movrels_b32" {
                    let Operand::Vector { reg, .. } = *src else {
                        return self.unsupported(inst, name);
                    };
                    let index = u64::from(reg) + offset.v;
                    let source = if index < limit { index as u8 } else { 0 };
                    (u64::from(dst), Operand::Vector { reg: source, dwords: 1 })
                } else {
                    if plain(offset.t) & (OPAQUE | APPROX) != 0 {
                        return self.unsupported(inst, "relative VGPR write with an uncertain index");
                    }
                    let src = match *src {
                        Operand::Vector { reg, .. } if u64::from(reg) >= limit => Operand::Vector { reg: 0, dwords: 1 },
                        src => src,
                    };
                    (u64::from(dst) + offset.v, src)
                };
                if dst < limit {
                    for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                        let x = self.vread(&src, lane, Ty::Bits);
                        self.set_v(dst as u8, lane, x.v as u32, x.t | plain(offset.t), x.o);
                    }
                }
                return Ok(());
            }
            "v_swap_b32" => {
                if let (Some(Operand::Vector { reg: a, .. }), Operand::Vector { reg: b, .. }) = (v.dst, v.src[0]) {
                    for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                        let x = self.vread(&Operand::Vector { reg: a, dwords: 1 }, lane, Ty::Bits);
                        let y = self.vread(&Operand::Vector { reg: b, dwords: 1 }, lane, Ty::Bits);
                        self.set_v(a, lane, y.v as u32, y.t, y.o);
                        self.set_v(b, lane, x.v as u32, x.t, x.o);
                    }
                }
                return Ok(());
            }
            "v_permlane16_b32" | "v_permlanex16_b32" => {
                let cross = name == "v_permlanex16_b32";
                let Some(Operand::Vector { reg: d, .. }) = v.dst else {
                    return self.unsupported(inst, name);
                };
                let lo = self.scalar(&v.src[1]);
                let hi = self.scalar(&v.src[2]);
                let table = lo.v & 0xFFFF_FFFF | hi.v << 32;
                let fi = v.opsel & 1 == 1;
                let zero = v.opsel & 2 != 0;
                let st = plain(lo.t | hi.t);
                let mut out = Vec::with_capacity(lanes);
                for lane in 0..lanes {
                    let pick = (table >> (4 * (lane & 15)) & 15) as usize;
                    let row = if cross { (lane & !15) ^ 16 } else { lane & !15 };
                    let j = row | pick;
                    let old = self.vread(&Operand::Vector { reg: d, dwords: 1 }, lane, Ty::Bits);
                    let live = j < lanes && (fi || exec >> j & 1 == 1);
                    if exec >> lane & 1 == 1 {
                        self.fx.cross_lane.0 += 1;
                        self.fx.cross_lane.1 += u64::from(!live);
                    }
                    out.push(if live {
                        self.vread(&v.src[0], j, Ty::Bits)
                    } else if zero {
                        Val::default()
                    } else {
                        old
                    });
                }
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    self.set_v(d, lane, out[lane].v as u32, out[lane].t | st, out[lane].o);
                }
                return Ok(());
            }
            "v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32" => {
                let Some(Operand::Vector { reg: d, .. }) = v.dst else {
                    return self.unsupported(inst, name);
                };
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    let a = self.vread(&v.src[0], lane, Ty::Bits);
                    let b = self.vread(&v.src[1], lane, Ty::Bits);
                    let below = if name == "v_mbcnt_lo_u32_b32" {
                        if lane >= 32 { u32::MAX } else { (1u32 << lane) - 1 }
                    } else if lane <= 32 {
                        0
                    } else {
                        (1u32 << (lane - 32)) - 1
                    };
                    let r = (a.v as u32 & below).count_ones().wrapping_add(b.v as u32);
                    self.set_v(d, lane, r, plain(a.t | b.t), 0);
                }
                return Ok(());
            }
            "v_cndmask_b32" => {
                let Some(Operand::Vector { reg: d, .. }) = v.dst else {
                    return self.unsupported(inst, name);
                };
                let mask = match v.src.get(2) {
                    Some(Operand::Scalar { code, .. }) => self.mask(*code),
                    Some(op) => self.scalar64(op, false),
                    None => self.mask(VCC),
                };
                let mut out = Vec::with_capacity(lanes);
                for lane in 0..lanes {
                    if exec >> lane & 1 == 0 {
                        out.push(None);
                        continue;
                    }
                    let a = self.prepared(name, v, 0, lane, false);
                    let b = self.prepared(name, v, 1, lane, false);
                    out.push(match (a, b) {
                        (Some(a), Some(b)) => {
                            let pick = if mask.v >> lane & 1 == 1 { b } else { a };
                            Some(Val { v: pick.v, t: pick.t | plain(mask.t), o: pick.o })
                        }
                        _ => None,
                    });
                }
                for (lane, val) in out.into_iter().enumerate() {
                    if let Some(val) = val {
                        let old = self.wave.v[usize::from(d)][lane];
                        let r = match v.sdwa {
                            Some(s) => place(old, val.v as u32, s.dst_sel, s.dst_unused),
                            None => val.v as u32,
                        };
                        self.set_v(d, lane, r, val.t, if v.sdwa.is_some() { 0 } else { val.o });
                    }
                }
                return Ok(());
            }
            "v_add_co_u32" | "v_sub_co_u32" | "v_subrev_co_u32" | "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32" => {
                let Some(Operand::Vector { reg: d, .. }) = v.dst else {
                    return self.unsupported(inst, name);
                };
                let is_add = name.starts_with("v_add");
                let carry_in = name.contains("_ci_");
                let cin = if carry_in {
                    match v.src.get(2) {
                        Some(Operand::Scalar { code, .. }) => self.mask(*code),
                        _ => self.mask(VCC),
                    }
                } else {
                    Val::default()
                };
                let cout = match v.carry {
                    Some(Operand::Scalar { code, .. }) => code,
                    _ => VCC,
                };
                let mut carries = 0u64;
                let mut ct = et | plain(cin.t);
                let mut out = Vec::with_capacity(lanes);
                for lane in 0..lanes {
                    if exec >> lane & 1 == 0 {
                        out.push(None);
                        continue;
                    }
                    let a = self.vread(&v.src[0], lane, Ty::Bits);
                    let b = self.vread(&v.src[1], lane, Ty::Bits);
                    let c = cin.v >> lane & 1;
                    let (x, y) = (a.v & 0xFFFF_FFFF, b.v & 0xFFFF_FFFF);
                    let (r, carry) = if is_add {
                        let r = x + y + c;
                        (r as u32, r >> 32 != 0)
                    } else {
                        let (p, q) = if name.starts_with("v_subrev") { (y, x) } else { (x, y) };
                        (p.wrapping_sub(q).wrapping_sub(c) as u32, q + c > p)
                    };
                    let t = plain(a.t | b.t | cin.t);
                    ct |= t;
                    carries |= u64::from(carry) << lane;
                    // CLAMP changes only the vector result, not the carry/borrow mask.
                    let saturated = v.clamp && carry;
                    let r = if saturated { if is_add { u32::MAX } else { 0 } } else { r };
                    let o = if !saturated && is_add && (a.o == 0) != (b.o == 0) { a.o | b.o } else { 0 };
                    out.push(Some((r, t, o)));
                }
                for (lane, val) in out.into_iter().enumerate() {
                    if let Some((r, t, o)) = val {
                        match v.sdwa {
                            Some(s) => {
                                let old = self.wave.v[usize::from(d)][lane];
                                self.set_v(d, lane, place(old, r, s.dst_sel, s.dst_unused), t, 0);
                            }
                            None => self.set_v(d, lane, r, t, o),
                        }
                    }
                }
                self.set_mask(cout, carries, ct);
                return Ok(());
            }
            "v_lshlrev_b64" | "v_lshrrev_b64" | "v_ashrrev_i64" => {
                let Some(Operand::Vector { reg: d, .. }) = v.dst else {
                    return self.unsupported(inst, name);
                };
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    let n = self.vread(&v.src[0], lane, Ty::Bits);
                    let x = self.vread64(&v.src[1], lane, name == "v_ashrrev_i64");
                    let sh = n.v as u32 & 63;
                    let r = match name {
                        "v_lshlrev_b64" => x.v << sh,
                        "v_lshrrev_b64" => x.v >> sh,
                        _ => ((x.v as i64) >> sh) as u64,
                    };
                    let t = plain(n.t | x.t);
                    self.set_v(d, lane, r as u32, t, 0);
                    self.set_v(d.wrapping_add(1), lane, (r >> 32) as u32, t, 0);
                }
                return Ok(());
            }
            "v_interp_p1ll_f16" | "v_interp_p2_f16" => {
                let (Some(Operand::Vector { reg: d, .. }), Operand::Attr { index, chan, high }) = (v.dst, v.src[0]) else {
                    return self.unsupported(inst, name);
                };
                let coord = match v.src.get(1) {
                    Some(Operand::Vector { reg, .. }) => Some(*reg),
                    _ => None,
                };
                let acc = match v.src.get(2) {
                    Some(Operand::Vector { reg, .. }) => Some(*reg),
                    _ => None,
                };
                let kind = if name == "v_interp_p2_f16" { InterpKind::P2 } else { InterpKind::P1 };
                if kind == InterpKind::P2 && !matches!(self.wave.round16(), 0 | 3) {
                    return self.unsupported(inst, "a half precision rounding mode other than nearest or zero");
                }
                self.interp(kind, d, coord, acc, index, chan, Some(high), v.opsel & 8 != 0);
                return Ok(());
            }
            _ => {}
        }

        if name.starts_with("v_cmp") {
            return self.compare(inst, name, v);
        }
        if name.starts_with("v_fma_mix") {
            return self.fma_mix(inst, name, v);
        }
        if name.starts_with("v_pk_") {
            return self.packed(inst, name, v);
        }
        if name.starts_with("v_dot") && !name.ends_with("_f16") {
            return self.integer_dot(inst, name, v);
        }

        let Some(Operand::Vector { reg: d, .. }) = v.dst else {
            return self.unsupported(inst, name);
        };
        let dty = dst_ty(name);
        let narrow = narrow(name);
        let mixed = mixed16(name);
        let wide16 = narrow || mixed || dty == Ty::F16 || (0..v.src.len()).any(|i| src_ty(name, i) == Ty::F16);
        let wide16 = wide16 && vop3;
        let dst_hi = vop3 && v.opsel & 8 != 0;
        let accumulates = matches!(
            name,
            "v_mac_f32" | "v_fmac_f32" | "v_mac_f16" | "v_fmac_f16"
                | "v_mac_legacy_f32" | "v_fmac_legacy_f32"
        );
        let stem = name
            .strip_prefix("v_")
            .and_then(|n| n.strip_suffix("_f32").or_else(|| n.strip_suffix("_f16")))
            .unwrap_or("");
        let round16 = self.wave.round16();
        let mut out: Vec<Option<(u32, u8, u64)>> = Vec::with_capacity(lanes);
        for lane in 0..lanes {
            if exec >> lane & 1 == 0 {
                out.push(None);
                continue;
            }
            let mut src = [Val::default(); 3];
            let mut live = true;
            for (i, slot) in src.iter_mut().enumerate().take(v.src.len().min(3)) {
                match self.prepared(name, v, i, lane, wide16 && !(mixed && i == 2)) {
                    Some(val) => *slot = val,
                    None => live = false,
                }
            }
            if !live {
                out.push(None);
                continue;
            }
            let old = self.vread(&Operand::Vector { reg: d, dwords: 1 }, lane, Ty::Bits);
            if accumulates {
                let acc = match dty {
                    Ty::F16 if dst_hi => old.v >> 16 & 0xFFFF,
                    Ty::F16 => old.v & 0xFFFF,
                    _ => old.v,
                };
                src[2] = Val { v: acc, t: old.t, o: 0 };
            }
            let (a, b, c) = (src[0].v as u32, src[1].v as u32, src[2].v as u32);
            let st = src[0].t | src[1].t | src[2].t;
            let (mut r, mut t, mut o): (u32, u8, u64) = (0, 0, 0);
            let done = if let Some(x) = iop(name, a, b, c) {
                r = x;
                if name == "v_mov_b32" {
                    t = st;
                    o = src[0].o;
                } else {
                    t = plain(st);
                    if matches!(name, "v_add_nc_u32" | "v_and_b32") && (src[0].o == 0) != (src[1].o == 0) {
                        o = src[0].o | src[1].o;
                    }
                }
                true
            } else if name.contains("cvt") || name == "v_frexp_exp_i32_f32" {
                let float = |w: u32, i: usize| f32::from_bits(if src_ty(name, i) == Ty::F32 { num::flush32(w) } else { w });
                let (fa, fb) = (float(a, 0), float(b, 1));
                t = st & (APPROX | OPAQUE);
                let value = match name {
                    "v_cvt_f32_i32" => Some((a as i32 as f32).to_bits()),
                    "v_cvt_f32_u32" => Some((a as f32).to_bits()),
                    "v_cvt_i32_f32" => Some(num::f32_to_i32(fa) as u32),
                    "v_cvt_u32_f32" => Some(num::f32_to_u32(fa)),
                    "v_cvt_f32_ubyte0" => Some(((a & 0xFF) as f32).to_bits()),
                    "v_cvt_f32_ubyte1" => Some(((a >> 8 & 0xFF) as f32).to_bits()),
                    "v_cvt_f32_ubyte2" => Some(((a >> 16 & 0xFF) as f32).to_bits()),
                    "v_cvt_f32_ubyte3" => Some(((a >> 24) as f32).to_bits()),
                    "v_cvt_rpi_i32_f32" => Some(num::floor_to_i32(fa, 0.5) as u32),
                    "v_cvt_flr_i32_f32" => Some(num::floor_to_i32(fa, 0.0) as u32),
                    "v_cvt_f16_f32" => match round16 {
                        0 => Some(u32::from(f32_to_f16(fa, false))),
                        3 => Some(u32::from(f32_to_f16(fa, true))),
                        _ => None,
                    },
                    "v_cvt_f32_f16" => Some(f16_to_f32(a as u16).to_bits()),
                    "v_cvt_u16_f16" => Some(num::f32_to_u32(f16_to_f32(a as u16)).min(0xFFFF)),
                    "v_cvt_i16_f16" => Some(num::f32_to_i32(f16_to_f32(a as u16)).clamp(-32768, 32767) as u32 & 0xFFFF),
                    // The half times the integer's maximum is exact in f64: one rounding.
                    "v_cvt_norm_i16_f16" | "v_cvt_norm_u16_f16" => {
                        let (lo, max) = if name == "v_cvt_norm_i16_f16" { (-1.0, 32767.0) } else { (0.0, 65535.0) };
                        let x = f64::from(f16_to_f32(a as u16));
                        let x = if x.is_nan() { 0.0 } else { x.clamp(lo, 1.0) };
                        Some((x * max).round_ties_even() as i32 as u32 & 0xFFFF)
                    }
                    "v_cvt_f16_u16" => Some(u32::from(f64_to_f16(f64::from(a & 0xFFFF), round16 == 3))),
                    "v_cvt_f16_i16" => Some(u32::from(f64_to_f16(f64::from(a as u16 as i16), round16 == 3))),
                    "v_cvt_pkrtz_f16_f32" => Some(u32::from(f32_to_f16(fa, true)) | u32::from(f32_to_f16(fb, true)) << 16),
                    "v_cvt_pknorm_i16_f32" => {
                        let n = |x: f32| (if x.is_nan() { 0.0 } else { num::rndne32(x.clamp(-1.0, 1.0) * 32767.0) }) as i32 as u32 & 0xFFFF;
                        Some(n(fa) | n(fb) << 16)
                    }
                    "v_cvt_pknorm_u16_f32" => {
                        let n = |x: f32| (if x.is_nan() { 0.0 } else { num::rndne32(x.clamp(0.0, 1.0) * 65535.0) }) as u32 & 0xFFFF;
                        Some(n(fa) | n(fb) << 16)
                    }
                    "v_cvt_pk_u8_f32" => {
                        let x = if fa.is_nan() { 0.0 } else { fa.clamp(0.0, 255.0) };
                        let at = 8 * (b & 3);
                        Some(c & !(0xFF << at) | (num::rndne32(x) as u32) << at)
                    }
                    _ => None,
                };
                match value {
                    Some(x) => {
                        r = x;
                        match dty {
                            Ty::F32 if num::nan32(r) => t |= NAN,
                            Ty::F16 if num::nan16(r as u16) => t |= OPAQUE,
                            Ty::Bits if name == "v_cvt_pkrtz_f16_f32" && (fa.is_nan() || fb.is_nan()) => t |= OPAQUE,
                            _ => {}
                        }
                        if src_ty(name, 0) != Ty::Bits && st & NAN != 0 && dty == Ty::Bits && name.contains("pk") {
                            t |= OPAQUE;
                        }
                        if src_ty(name, 0) == Ty::Bits {
                            t |= plain(st);
                        }
                        true
                    }
                    None => false,
                }
            } else if let Some(x) = cube(stem, a, b, c).filter(|_| dty == Ty::F32) {
                r = x;
                t = st & (APPROX | OPAQUE);
                true
            } else if dty == Ty::F32 {
                let float = |w: u32, i: usize| f32::from_bits(if i >= v.src.len() || src_ty(name, i) == Ty::F32 { num::flush32(w) } else { w });
                match fop(stem, float(a, 0), float(b, 1), float(c, 2)) {
                    Some((x, own)) => {
                        r = x.to_bits();
                        t = st & (APPROX | OPAQUE) | own;
                        true
                    }
                    None => false,
                }
            } else if dty == Ty::F16 {
                let (fa, fb, fc) = (f16_to_f32(a as u16), f16_to_f32(b as u16), f16_to_f32(c as u16));
                match fop(stem, fa, fb, fc) {
                    Some((_, own)) => {
                        let exact = match stem {
                            "add" => Some(f64::from(fa) + f64::from(fb)),
                            "sub" => Some(f64::from(fa) - f64::from(fb)),
                            "subrev" => Some(f64::from(fb) - f64::from(fa)),
                            "mul" => Some(f64::from(fa) * f64::from(fb)),
                            "fma" | "fmac" | "fmamk" | "fmaak" => Some(num::fma_odd(f64::from(fa), f64::from(fb), f64::from(fc))),
                            "mac" | "mad" | "madmk" | "madak" => {
                                let p = f16_to_f32(f64_to_f16(f64::from(fa) * f64::from(fb), round16 == 3));
                                Some(f64::from(p) + f64::from(fc))
                            }
                            // The exponent is the low half as an i16, past every half's range at 100.
                            "ldexp" => Some(f64::from(fa) * 2f64.powi(i32::from(b as u16 as i16).clamp(-100, 100))),
                            _ => None,
                        };
                        let wide = match exact {
                            Some(x) => x,
                            None => f64::from(fop(stem, fa, fb, fc).map_or(0.0, |p| p.0)),
                        };
                        if !matches!(round16, 0 | 3) {
                            false
                        } else {
                            r = u32::from(f64_to_f16(wide, round16 == 3));
                            if stem == "ldexp" && num::nan16(a as u16) {
                                r = a & 0xFFFF;
                            }
                            if stem == "fract" && r == 0x3C00 {
                                r = 0x3BFF;
                            }
                            t = st & (APPROX | OPAQUE) | own;
                            true
                        }
                    }
                    None => false,
                }
            } else {
                false
            };
            if !done {
                return self.unsupported(inst, name);
            }
            match dty {
                Ty::F32 => {
                    let mut x = f32::from_bits(r);
                    // With IEEE_MODE clear, as the silicon cases run, omod leaves a NaN as it is.
                    if v.omod != 0 && !x.is_nan() {
                        // A denormal flushes before omod scales it: cube's face coordinates
                        // come out as the source bits, a denormal one included.
                        x = num::flushed(x);
                        let by = match v.omod {
                            1 => 2.0,
                            2 => 4.0,
                            _ => 0.5,
                        };
                        if x == 0.0 {
                            x = 0.0;
                        }
                        x = num::settled(x * by, f64::from(x) * f64::from(by));
                    }
                    if v.clamp {
                        x = clamp01(x);
                    }
                    if v.omod != 0 || v.clamp {
                        r = x.to_bits();
                    }
                    if num::nan32(r) {
                        t |= NAN;
                    }
                }
                Ty::F16 => {
                    if v.clamp {
                        let x = num::clamp01(f64::from(f16_to_f32(r as u16)));
                        r = u32::from(f64_to_f16(x, round16 == 3));
                    }
                    if num::nan16(r as u16) {
                        t |= OPAQUE;
                    }
                }
                Ty::Bits => {
                    if v.clamp && !matches!(name, "v_add_nc_u32" | "v_sub_nc_u32") {
                        return self.unsupported(inst, "an integer operation with clamp");
                    }
                    if v.clamp {
                        let (x, y) = (u64::from(a), u64::from(b));
                        r = if name == "v_add_nc_u32" { (x + y).min(u64::from(u32::MAX)) as u32 } else { a.saturating_sub(b) };
                    }
                }
            }
            let oldv = old.v as u32;
            let partial = writes_half(name);
            let value = match v.sdwa {
                Some(s) => {
                    if s.dst_sel != 6 {
                        t |= plain(old.t) * u8::from(s.dst_unused == 2);
                        o = 0;
                    }
                    place(oldv, if partial { r & 0xFFFF } else { r }, s.dst_sel, s.dst_unused)
                }
                None if partial => {
                    t |= plain(old.t);
                    o = 0;
                    if dst_hi {
                        oldv & 0xFFFF | r << 16
                    } else {
                        oldv & 0xFFFF_0000 | r & 0xFFFF
                    }
                }
                None => r,
            };
            out.push(Some((value, t, o)));
        }
        for (lane, val) in out.into_iter().enumerate() {
            if let Some((r, t, o)) = val {
                self.set_v(d, lane, r, t, o);
            }
        }
        Ok(())
    }

    fn compare(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), Trap> {
        let lanes = self.lanes();
        let exec = self.exec();
        let cmpx = name.starts_with("v_cmpx_");
        let body = name.strip_prefix(if cmpx { "v_cmpx_" } else { "v_cmp_" }).unwrap_or("");
        let Some((op, ty)) = body.rsplit_once('_') else {
            return self.unsupported(inst, name);
        };
        let vop3 = inst.encoding == crate::gfx10::Encoding::Vop3;
        let half = ty.ends_with("16");
        let mut mask = 0u64;
        let mut t = self.exec_t();
        for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
            let wide = ty.ends_with("64");
            let hit = if ty == "f64" && op != "class" {
                let (a, at) = self.read_f64(v, 0, lane);
                let (b, bt) = self.read_f64(v, 1, lane);
                t |= at | bt;
                cmp_f(op, a, b)
            } else if wide {
                let a = self.vread64(&v.src[0], lane, ty == "i64");
                let b = self.vread64(&v.src[1], lane, ty == "i64");
                t |= plain(a.t | b.t);
                if ty == "i64" { cmp_i(op, a.v as i64, b.v as i64) } else { cmp_i(op, a.v, b.v) }
            } else {
                let (Some(a), Some(b)) = (self.prepared(name, v, 0, lane, half && vop3), self.prepared(name, v, 1, lane, half && vop3)) else {
                    continue;
                };
                let (mut x, mut y) = (a.v as u32, b.v as u32);
                let float = ty.starts_with('f');
                t |= if float { (a.t | b.t) & (APPROX | OPAQUE) } else { plain(a.t | b.t) };
                if ty == "f32" && op != "class" {
                    (x, y) = (num::flush32(x), num::flush32(y));
                } else if ty == "f32" && num::subnormal32(x) && (y >> 4 ^ y >> 5) & 1 != (y >> 7 ^ y >> 6) & 1 {
                    self.fx.ambiguous += 1;
                }
                match (op, ty) {
                    ("class", "f32") => {
                        t |= plain(b.t);
                        Some(num::class32(x) & y != 0)
                    }
                    ("class", "f16") => {
                        t |= plain(b.t);
                        Some(num::class16(x as u16) & y != 0)
                    }
                    (_, "f32") => cmp_f(op, f32::from_bits(x).into(), f32::from_bits(y).into()),
                    (_, "f16") => cmp_f(op, f16_to_f32(x as u16).into(), f16_to_f32(y as u16).into()),
                    (_, "i32") => cmp_i(op, x as i32, y as i32),
                    (_, "u32") => cmp_i(op, x, y),
                    (_, "i16") => cmp_i(op, x as u16 as i16, y as u16 as i16),
                    (_, "u16") => cmp_i(op, x as u16, y as u16),
                    _ => None,
                }
            };
            let Some(hit) = hit else {
                return self.unsupported(inst, name);
            };
            mask |= u64::from(hit) << lane;
        }
        let dst = match v.dst {
            Some(Operand::Scalar { code, .. }) if !cmpx => code,
            _ if cmpx => EXEC,
            _ => VCC,
        };
        self.set_mask(dst, mask, t);
        Ok(())
    }

    fn fma_mix(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), Trap> {
        let Some(Operand::Vector { reg: d, .. }) = v.dst else {
            return self.unsupported(inst, name);
        };
        let lanes = self.lanes();
        let exec = self.exec();
        let round16 = self.wave.round16();
        if !matches!(round16, 0 | 3) {
            return self.unsupported(inst, "a half precision rounding mode other than nearest or zero");
        }
        for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
            let mut f = [0f64; 3];
            let mut t = 0u8;
            for (i, slot) in f.iter_mut().enumerate() {
                let is16 = v.opsel_hi >> i & 1 == 1;
                let hi = v.opsel >> i & 1 == 1;
                let val = self.vread(&v.src[i], lane, if is16 { Ty::F16 } else { Ty::F32 });
                t |= val.t & (APPROX | OPAQUE);
                let raw = val.v as u32;
                let mut x = if is16 {
                    // An inline constant is picked from its 32-bit word too: the high half of a float is 0.
                    let h = if hi { raw >> 16 } else { raw & 0xFFFF };
                    f64::from(f16_to_f32(h as u16))
                } else {
                    f64::from(f32::from_bits(num::flush32(raw)))
                };
                if v.neg_hi >> i & 1 == 1 {
                    x = x.abs();
                }
                if v.neg >> i & 1 == 1 {
                    x = -x;
                }
                *slot = x;
            }
            let old = self.vread(&Operand::Vector { reg: d, dwords: 1 }, lane, Ty::Bits);
            let (r, t) = match name {
                "v_fma_mix_f32" => {
                    let mut x = num::settled((f[0] as f32).mul_add(f[1] as f32, f[2] as f32), f[0].mul_add(f[1], f[2]));
                    if v.clamp {
                        x = clamp01(x);
                    }
                    let bits = x.to_bits();
                    (bits, t | if num::nan32(bits) { NAN } else { 0 })
                }
                _ => {
                    let mut x = num::fma_odd(f[0], f[1], f[2]);
                    if v.clamp {
                        x = num::clamp01(x);
                    }
                    let h = u32::from(f64_to_f16(x, round16 == 3));
                    let t = t | plain(old.t) | if num::nan16(h as u16) { OPAQUE } else { 0 };
                    let oldv = old.v as u32;
                    if name == "v_fma_mixhi_f16" { (oldv & 0xFFFF | h << 16, t) } else { (oldv & 0xFFFF_0000 | h, t) }
                }
            };
            self.set_v(d, lane, r, t, 0);
        }
        Ok(())
    }

    /// The 4x8 integer dots: four byte products and the accumulator summed exactly, then
    /// saturated when clamped (RX 9070 XT) or wrapped. `c` forms accumulate into the
    /// destination.
    fn integer_dot(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), Trap> {
        let signed = match name {
            "v_dot4_i32_i8" | "v_dot4c_i32_i8" => true,
            "v_dot4_u32_u8" | "v_dot4c_u32_u8" => false,
            // 2x16 and 8x4 have no card case yet, and two 16-bit products can overflow 32 bits.
            _ => return self.unsupported(inst, name),
        };
        let Some(Operand::Vector { reg: d, .. }) = v.dst else {
            return self.unsupported(inst, name);
        };
        if v.sdwa.is_some() {
            return self.unsupported(inst, "an integer dot with SDWA");
        }
        if inst.encoding == crate::gfx10::Encoding::Vop3p && (v.opsel != 0 || v.opsel_hi != 7 || v.neg != 0 || v.neg_hi != 0) {
            return self.unsupported(inst, "an integer dot with op_sel or neg");
        }
        if v.src.iter().any(|op| matches!(op, Operand::Const(240..=248))) {
            return self.unsupported(inst, "an integer dot with a float inline constant");
        }
        let accumulates = name.starts_with("v_dot4c");
        let exec = self.exec();
        'lane: for lane in (0..self.lanes()).filter(|l| exec >> l & 1 == 1) {
            let mut src = [Val::default(); 3];
            for (i, slot) in src.iter_mut().enumerate().take(if accumulates { 2 } else { 3 }) {
                match self.prepared(name, v, i, lane, false) {
                    Some(val) => *slot = val,
                    // DPP reading a disabled lane: the lane keeps its value.
                    None => continue 'lane,
                }
            }
            if accumulates {
                src[2] = self.vread(&Operand::Vector { reg: d, dwords: 1 }, lane, Ty::Bits);
            }
            let (a, b, c) = (src[0].v as u32, src[1].v as u32, src[2].v as u32);
            let byte = |x: u32, i: u32| {
                let x = x >> (8 * i) & 0xFF;
                if signed { i64::from(x as u8 as i8) } else { i64::from(x) }
            };
            let exact = (0..4).map(|i| byte(a, i) * byte(b, i)).sum::<i64>() + if signed { i64::from(c as i32) } else { i64::from(c) };
            let r = match (v.clamp, signed) {
                (true, true) => exact.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as u32,
                (true, false) => exact.min(i64::from(u32::MAX)) as u32,
                (false, _) => exact as u32,
            };
            self.set_v(d, lane, r, plain(src[0].t | src[1].t | src[2].t), 0);
        }
        Ok(())
    }

    fn packed(&mut self, inst: &Instruction, name: &str, v: &Valu) -> Result<(), Trap> {
        let Some(Operand::Vector { reg: d, .. }) = v.dst else {
            return self.unsupported(inst, name);
        };
        let lanes = self.lanes();
        let exec = self.exec();
        let round16 = self.wave.round16();
        let Some(op) = name.strip_prefix("v_pk_") else {
            return self.unsupported(inst, name);
        };
        let float = op.ends_with("_f16");
        let vop3p = inst.encoding == crate::gfx10::Encoding::Vop3p;
        if float && !matches!(round16, 0 | 3) {
            return self.unsupported(inst, "a half precision rounding mode other than nearest or zero");
        }
        for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
            let mut raw = [0u32; 3];
            let mut t = 0u8;
            if op == "fmac_f16" {
                let old = self.vread(&Operand::Vector { reg: d, dwords: 1 }, lane, Ty::Bits);
                raw[2] = old.v as u32;
                t |= plain(old.t);
            }
            for (i, slot) in raw.iter_mut().enumerate().take(v.src.len().min(3)) {
                let val = self.vread(&v.src[i], lane, if float { Ty::F16 } else { Ty::Bits });
                t |= plain(val.t);
                // An inline constant is one 32-bit word that op_sel picks a half of: an integer
                // sign-extended, a float code its f32 word, or in an f16 op its half encoding.
                *slot = val.v as u32;
            }
            let mut out = 0u32;
            for half in 0..2u32 {
                let pick = |i: usize| {
                    let sel = if half == 0 { v.opsel } else { v.opsel_hi };
                    let hi = if vop3p { sel >> i & 1 == 1 } else { half == 1 };
                    (if hi { raw[i] >> 16 } else { raw[i] & 0xFFFF }) as u16
                };
                let neg = if half == 0 { v.neg } else { v.neg_hi };
                let fl = |i: usize| {
                    let x = f64::from(f16_to_f32(pick(i)));
                    if neg >> i & 1 == 1 { -x } else { x }
                };
                let r: u16 = match op {
                    "add_f16" => f64_to_f16(fl(0) + fl(1), round16 == 3),
                    "sub_f16" => f64_to_f16(fl(0) - fl(1), round16 == 3),
                    "mul_f16" => f64_to_f16(fl(0) * fl(1), round16 == 3),
                    "fma_f16" | "fmac_f16" => f64_to_f16(num::fma_odd(fl(0), fl(1), fl(2)), round16 == 3),
                    "min_f16" => f64_to_f16(f64::from(num::min32(fl(0) as f32, fl(1) as f32)), false),
                    "max_f16" => f64_to_f16(f64::from(num::max32(fl(0) as f32, fl(1) as f32)), false),
                    "add_u16" | "add_i16" => pick(0).wrapping_add(pick(1)),
                    "sub_u16" | "sub_i16" => pick(0).wrapping_sub(pick(1)),
                    "mul_lo_u16" => pick(0).wrapping_mul(pick(1)),
                    "lshlrev_b16" => pick(1) << (pick(0) & 15),
                    "lshrrev_b16" => pick(1) >> (pick(0) & 15),
                    "ashrrev_i16" => ((pick(1) as i16) >> (pick(0) & 15)) as u16,
                    "max_u16" => pick(0).max(pick(1)),
                    "min_u16" => pick(0).min(pick(1)),
                    "max_i16" => (pick(0) as i16).max(pick(1) as i16) as u16,
                    "min_i16" => (pick(0) as i16).min(pick(1) as i16) as u16,
                    "mad_u16" | "mad_i16" => pick(0).wrapping_mul(pick(1)).wrapping_add(pick(2)),
                    _ => return self.unsupported(inst, name),
                };
                let r = if float && v.clamp {
                    let x = f64::from(f16_to_f32(r));
                    f64_to_f16(num::clamp01(x), false)
                } else {
                    r
                };
                if float && num::nan16(r) {
                    t |= OPAQUE;
                }
                out |= u32::from(r) << (16 * half);
            }
            self.set_v(d, lane, out, t, 0);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::narrow;
    use crate::harness::asm::{Arg, Arg::V, Mods, Sdwa, assemble, assemble_sdwa, program};
    use crate::harness::instructions::{Reference, Runs, Start};

    #[test]
    fn double_fma_rounds_once_and_writes_both_words() {
        let x = 1.0_f64 + 2.0_f64.powi(-27);
        let y = 1.0_f64 - 2.0_f64.powi(-27);
        let start = Start {
            v: [(2u8, x), (4, y), (6, -1.0)]
                .into_iter()
                .flat_map(|(reg, value)| {
                    let bits = value.to_bits();
                    [(reg, [bits as u32; 64]), (reg + 1, [(bits >> 32) as u32; 64])]
                })
                .collect(),
            ..Start::default()
        };
        let op = assemble("v_fma_f64", Some(V(0)), &[V(2), V(4), V(6)], Mods::default()).unwrap();
        let end = Reference.run(&program(&[op]), &start).unwrap();
        let bits = (-2.0_f64.powi(-54)).to_bits();
        assert_eq!(end.v[0], [bits as u32; 64]);
        assert_eq!(end.v[1], [(bits >> 32) as u32; 64]);
    }

    fn set_pairs(start: &mut Start, reg: u8, values: [u64; 64]) {
        start.v.push((reg, values.map(|v| v as u32)));
        start.v.push((reg + 1, values.map(|v| (v >> 32) as u32)));
    }

    #[test]
    fn native_div_scale_writes_only_active_vgprs_and_a_fresh_scalar_mask() {
        // Native gfx1036, f64 denormals preserved: gap 767 does not flag,
        // gap 768 does; a high denominator instead scales down at 2^1022.
        let exp = |field: u64| field << 52;
        let mut start = Start {
            s: vec![(10, u32::MAX), (11, u32::MAX), (126, 0b1111), (127, 1)],
            ..Start::default()
        };
        set_pairs(&mut start, 0, [0xfeed_face_dead_beef; 64]);
        let mut denominators = [exp(1023); 64];
        denominators[2] = exp(2045);
        denominators[3] = exp(2044);
        let mut numerators = [exp(1791); 64];
        numerators[0] = exp(1790);
        numerators[2] = exp(1023);
        numerators[3] = exp(1023);
        set_pairs(&mut start, 2, denominators);
        set_pairs(&mut start, 4, numerators);
        let mut op = assemble("v_div_scale_f64", Some(V(0)), &[V(2), V(2), V(4)], Mods::default()).unwrap();
        op[0] |= 10 << 8;
        let end = Reference.run(&program(&[op]), &start).unwrap();
        assert_eq!(&end.s[0][10..12], &[0b1110, 1]);
        let read = |lane: usize| (u64::from(end.v[1][lane]) << 32) | u64::from(end.v[0][lane]);
        assert_eq!([read(0), read(1), read(2), read(3), read(32)],
                   [exp(1023), exp(1151), exp(1917), exp(2044), exp(1151)]);
        assert_eq!(read(4), 0xfeed_face_dead_beef);
    }

    #[test]
    fn native_div_fmas_scales_the_fused_value_using_addend_and_lane_mask() {
        let mut start = Start { s: vec![(106, 0b1110)], ..Start::default() };
        let mut a = [1.0_f64.to_bits(); 64];
        let mut b = [1.0_f64.to_bits(); 64];
        let mut c = [1.5_f64.to_bits(); 64];
        a[2] = (-1.0_f64).to_bits();
        c[2] = 2.5_f64.to_bits();
        a[3] = (2.0_f64.powi(1000)).to_bits();
        b[3] = (2.0_f64.powi(100)).to_bits();
        c[3] = 0;
        set_pairs(&mut start, 2, a);
        set_pairs(&mut start, 4, b);
        set_pairs(&mut start, 6, c);
        let op = assemble("v_div_fmas_f64", Some(V(0)), &[V(2), V(4), V(6)], Mods::default()).unwrap();
        let end = Reference.run(&program(&[op]), &start).unwrap();
        let expected: [u64; 4] = [0x4004_0000_0000_0000, 0x3804_0000_0000_0000,
                        0x47f8_0000_0000_0000, 0x7cb0_0000_0000_0000];
        for (lane, bits) in expected.into_iter().enumerate() {
            assert_eq!(end.v[0][lane], bits as u32);
            assert_eq!(end.v[1][lane], (bits >> 32) as u32);
        }
    }

    #[test]
    fn native_div_fmas_keeps_the_subnormal_addend_until_fused_rounding() {
        let near = f64::from_bits(0x04d0_0000_0000_0000);
        let above = f64::from_bits(0x04d0_0000_0000_0001);
        // gfx1036: the exact power-of-two scale makes the addend fall
        // between two subnormals, but only the final sum may round.
        assert_eq!(super::num::div_fmas64(near, 0.5, above, true).to_bits(), 2);
        assert_eq!(super::num::div_fmas64(near, 0.5, near, true).to_bits(), 2);
        assert_eq!(super::num::div_fmas64(above, 0.5, near, true).to_bits(), 2);
    }

    #[test]
    fn fixup_taint_follows_only_the_bits_it_uses() {
        use super::super::{EXEC, Host, Machine, NAN, OPAQUE, Program, Wave};
        struct NoMemory;
        impl Host for NoMemory {
            fn read(&mut self, _: u64, _: &mut [u8]) -> bool { false }
        }
        let op = assemble("v_div_fixup_f64", Some(V(0)), &[V(2), V(4), V(6)], Mods::default()).unwrap();
        let bytes = program(&[op]);
        let code = Program::new(&bytes, true).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = 3;
        wave.v[2][..2].fill(0x7fc0_1234);
        wave.vt[2][..2].fill(NAN);
        wave.v[3][..2].fill(0x3ff0_0000);
        wave.v[5][0] = 0x3ff0_0000;
        wave.v[7][0] = 0x3ff0_0000;
        let mut host = NoMemory;
        let mut machine = Machine::new(&code, wave, &mut host);
        machine.run().unwrap();
        assert_eq!(machine.wave.v[0][0], 0x7fc0_1234);
        assert_eq!(machine.wave.v[1][0], 0x3ff0_0000);
        assert_ne!(machine.wave.vt[0][0] & OPAQUE, 0);
        assert_eq!(machine.wave.v[1][1], 0xfff8_0000);
        assert_eq!(machine.wave.vt[1][1], 0);
    }

    #[test]
    fn native_div_fixup_preserves_operand_nan_and_reconstructs_the_sign() {
        let fixup = |q: f64, d: f64, n: f64| super::num::div_fixup64(q, d, n).to_bits();
        assert_eq!(fixup(7.0, -2.0, 3.0), (-7.0_f64).to_bits());
        assert_eq!(fixup(7.0, -0.0, 3.0), f64::NEG_INFINITY.to_bits());
        assert_eq!(fixup(7.0, f64::INFINITY, -3.0), (-0.0_f64).to_bits());
        assert_eq!(fixup(7.0, -0.0, 0.0), 0xfff8_0000_0000_0000);
        assert_eq!(fixup(f64::NAN, -2.0, 3.0), f64::NEG_INFINITY.to_bits());
        // Numerator wins over a denominator NaN. IEEE=0 leaves it signaling.
        let snan = 0x7ff0_0000_0000_5679;
        assert_eq!(fixup(7.0, f64::NAN, f64::from_bits(snan)), snan);
    }

    #[test]
    fn native_div_fixup_writes_zero_for_a_quotient_below_every_denormal() {
        // RX 6750 XT, tests/silicon/table.txt: v_div_fixup_f64 with a denormal numerator and a
        // large denominator wrote a signed zero, over a finite estimate and over a NaN one.
        let fixup = |q: u64, d: u64, n: u64| super::num::div_fixup64(f64::from_bits(q), f64::from_bits(d), f64::from_bits(n)).to_bits();
        assert_eq!(fixup(0x47ef_ffff_399d_0d78, 0x47d3_9768_1000_0000, 0x8000_0000_0000_0001), 0x8000_0000_0000_0000);
        assert_eq!(fixup(0xfff8_0000_e000_0000, 0x7fef_ffff_0000_0000, 0x000f_ffff_ffff_ffff), 0);
    }

    #[test]
    fn narrowing_a_double_flushes_after_rounding_to_24_bits() {
        // RX 6750 XT, tests/silicon/table.txt: v_cvt_f32_f64 v12, v[4:5] and its -v[4:5] form.
        // 2^-126 - 2^-150 needs 24 bits below the smallest normal and flushes; 2^-126 - 2^-179
        // rounds up to the smallest normal at 24 bits, so it stays.
        let lo = [0xe000_0000, 0xffff_ffff];
        let hi = [0x380f_ffff, 0x380f_ffff];
        assert_eq!(lanes(&[0x7e00_1f04], 0xc0, &[(4, &lo), (5, &hi)])[..2], [0, 0x0080_0000]);
        assert_eq!(lanes(&[0xd58f_0000, 0x2000_0104], 0xc0, &[(4, &lo), (5, &hi)])[..2], [0x8000_0000, 0x8080_0000]);
    }

    #[test]
    fn mixed16_ops_write_full_32bit_destination() {
        let start = Start {
            v: vec![(0, [0xabcd_ef00; 64]), (1, [0xff80_0002; 64]), (2, [0x0100_0003; 64]), (3, [0x1234_5678; 64])],
            ..Start::default()
        };
        for (op, expected) in [("v_mad_i32_i16", 0x1233_d678), ("v_mad_u32_u16", 0x1333_d678)] {
            let inst = assemble(op, Some(V(0)), &[V(1), V(2), V(3)], Mods { opsel: 0b0111, ..Mods::default() }).unwrap();
            let end = Reference.run(&program(&[inst]), &start).unwrap();
            assert_eq!(end.v[0], [expected; 64], "{op}");
        }
        assert!(!narrow("v_mad_u32_u16"));
        assert!(!narrow("v_mad_i32_i16"));
        assert!(!narrow("v_sad_u16"));
        assert!(narrow("v_add_u16"));
    }

    #[test]
    fn mixed_fma_picks_an_f16_inline_constant_by_op_sel() {
        // RX 9070 GRE: the constant * 1.0 + -0.0, the constant read as f16.
        let start = Start { v: vec![(1, [1.0f32.to_bits(); 64]), (2, [(-0.0f32).to_bits(); 64])], ..Start::default() };
        for (code, opsel, want) in [(242, 0, 1.0f32.to_bits()), (242, 1, 0), (129, 1, 0), (193, 1, 0xffff_e000)] {
            let mods = Mods { opsel, opsel_hi: 1, ..Mods::default() };
            let inst = assemble("v_fma_mix_f32", Some(V(0)), &[Arg::Code(code), V(1), V(2)], mods).unwrap();
            let end = Reference.run(&program(&[inst]), &start).unwrap();
            assert_eq!(end.v[0][0], want, "inline {code}, op_sel {opsel}");
        }
    }

    #[test]
    fn cvt_16_from_f16_preserves_unwritten_half() {
        // 0x4500 = 5.0_f16, 0xc500 = -5.0_f16
        let start = Start {
            v: vec![(0, [0xabcd_ef00; 64]), (1, [0x0000_4500; 64]), (2, [0x0000_c500; 64])],
            ..Start::default()
        };
        for (op, src, lo_expected, hi_expected) in [
            ("v_cvt_u16_f16", V(1), 0xabcd_0005, 0x0005_ef00),
            ("v_cvt_i16_f16", V(2), 0xabcd_fffb, 0xfffb_ef00),
        ] {
            let lo = assemble(op, Some(V(0)), &[src], Mods::default()).unwrap();
            let end_lo = Reference.run(&program(&[lo]), &start).unwrap();
            assert_eq!(end_lo.v[0], [lo_expected; 64], "{op} lo");

            let hi = assemble(op, Some(V(0)), &[src], Mods { opsel: 0b1000, ..Mods::default() }).unwrap();
            let end_hi = Reference.run(&program(&[hi]), &start).unwrap();
            assert_eq!(end_hi.v[0], [hi_expected; 64], "{op} hi");
        }
        assert!(narrow("v_cvt_u16_f16"));
        assert!(narrow("v_cvt_i16_f16"));
        assert!(narrow("v_cvt_norm_u16_f16"));
        assert!(narrow("v_cvt_norm_i16_f16"));
    }

    #[test]
    fn double_to_integer_keeps_known_endpoints_and_input_uncertainty() {
        use crate::gfx10::exec::{Host, Machine, OPAQUE, Program, Wave};
        struct Nothing;
        impl Host for Nothing {
            fn read(&mut self, _: u64, _: &mut [u8]) -> bool { false }
        }
        let code = program(&[
            assemble("v_cvt_i32_f64", Some(V(2)), &[V(4)], Mods::default()).unwrap(),
            assemble("v_cvt_u32_f64", Some(V(3)), &[V(4)], Mods::default()).unwrap(),
        ]);
        let p = Program::new(&code, true).unwrap().with_vgprs(8);
        let mut wave = Wave::new(0);
        wave.s[126] = 0xf;
        for (lane, x) in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, f64::INFINITY].into_iter().enumerate() {
            let bits = x.to_bits();
            wave.v[4][lane] = bits as u32;
            wave.v[5][lane] = (bits >> 32) as u32;
        }
        wave.vt[5][3] = OPAQUE;
        let mut host = Nothing;
        let mut machine = Machine::new(&p, wave, &mut host);
        machine.run().unwrap();
        assert_eq!(&machine.wave.v[2][..4], &[0x7fff_ffff, 0x8000_0000, 0, 0x7fff_ffff]);
        assert_eq!(&machine.wave.v[3][..4], &[u32::MAX, 0, 0, u32::MAX]);
        for reg in [2, 3] {
            assert!(machine.wave.vt[reg][..3].iter().all(|&t| t & OPAQUE == 0));
            assert_ne!(machine.wave.vt[reg][3] & OPAQUE, 0);
        }
    }

    #[test]
    fn relative_vgpr_moves_use_full_m0_and_respect_exec() {
        use crate::gfx10::exec::{EXEC, Host, M0, Machine, OPAQUE, Program, Wave};
        struct Nothing;
        impl Host for Nothing {
            fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
                false
            }
        }

        let run = |name, dst, src, offset| {
            let op = assemble(name, Some(V(dst)), &[V(src)], Mods::default()).unwrap();
            let program = Program::new(&program(&[op]), true).unwrap().with_vgprs(8);
            let mut wave = Wave::new(0);
            wave.s[usize::from(EXEC)] = 1;
            wave.s[usize::from(M0)] = offset;
            wave.v[0] = [10; 64];
            wave.v[2] = [20; 64];
            wave.v[5] = [50; 64];
            wave.v[6] = [60; 64];
            wave.vt[6][0] = OPAQUE;
            let mut host = Nothing;
            let mut machine = Machine::new(&program, wave, &mut host);
            machine.run().unwrap();
            machine.wave
        };

        let read = run("v_movrels_b32", 2, 5, 1);
        assert_eq!(&read.v[2][..2], &[60, 20]);
        assert_eq!(read.vt[2][0], OPAQUE);
        assert_eq!(run("v_movrels_b32", 2, 5, 3).v[2][0], 10);
        assert_eq!(run("v_movrels_b32", 2, 5, 0x100).v[2][0], 10);
        assert_eq!(&run("v_movreld_b32", 5, 2, 1).v[6][..2], &[20, 60]);
        assert_eq!(run("v_movreld_b32", 5, 2, 0x100).v[5][0], 50);
        assert_eq!(run("v_movreld_b32", 5, 2, 3).v[8][0], 0);
    }

    #[test]
    fn lane_and_relative_writes_reach_both_halves_of_a_shared_vgpr() {
        use crate::gfx10::exec::{EXEC, Host, M0, Machine, Program, Wave};
        use crate::harness::asm::Arg::{Lit, S};
        struct Nothing;
        impl Host for Nothing {
            fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
                false
            }
        }
        // Wave64 with 32 VGPRs in the header: v32 and v33 are shared, one 32-lane register each
        // that both halves read, the high half's write last.
        let ops = [
            assemble("s_mov_b32", Some(S(0)), &[Lit(0x1234)], Mods::default()).unwrap(),
            assemble("v_writelane_b32", Some(V(32)), &[S(0), Lit(5)], Mods::default()).unwrap(),
            assemble("v_writelane_b32", Some(V(31)), &[S(0), Lit(5)], Mods::default()).unwrap(),
            // M0 = 1 and EXEC the low half: v33 by its relative name, from v1.
            assemble("v_movreld_b32", Some(V(32)), &[V(1)], Mods::default()).unwrap(),
            assemble("s_mov_b32", Some(S(127)), &[Lit(u32::MAX)], Mods::default()).unwrap(),
            assemble("v_movrels_b32", Some(V(2)), &[V(32)], Mods::default()).unwrap(),
            assemble("v_mov_b32", Some(V(3)), &[V(33)], Mods::default()).unwrap(),
        ];
        let program = Program::new(&program(&ops), true).unwrap().with_vgprs(32);
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = u32::MAX;
        wave.s[usize::from(EXEC) + 1] = 0;
        wave.s[usize::from(M0)] = 1;
        wave.v[1] = std::array::from_fn(|l| 100 + l as u32);
        wave.v[31] = [7; 64];
        wave.v[32] = [7; 64];
        wave.v[33] = [9; 64];
        let mut host = Nothing;
        let mut machine = Machine::new(&program, wave, &mut host);
        machine.run().unwrap();
        let w = machine.wave;
        let lane = |l: usize| if l == 5 || l == 37 { 0x1234 } else { 7 };
        assert_eq!(w.v[32], std::array::from_fn(lane), "v_writelane_b32 into shared v32");
        assert_eq!(w.v[31], std::array::from_fn(|l| if l == 5 { 0x1234 } else { 7 }), "private v31");
        let row: [u32; 64] = std::array::from_fn(|l| 100 + (l & 31) as u32);
        assert_eq!(w.v[33], row, "v_movreld_b32 from the low half into shared v33");
        assert_eq!(w.v[2], row, "v_movrels_b32 of shared v33");
        assert_eq!(w.v[3], row, "a plain read of shared v33");
    }

    #[test]
    fn dpp8_zero_from_an_inactive_source_is_not_opaque() {
        use crate::gfx10::exec::{EXEC, Host, Machine, Program, Wave};
        struct Empty;
        impl Host for Empty {
            fn read(&mut self, _: u64, _: &mut [u8]) -> bool { false }
        }
        // v_add_f32 v6, v4, v5 dpp8:[7,6,5,4,3,2,1,0] fi:0.
        // Lane 0 runs, lane 7 does not. The inactive input contributes a defined zero.
        let code = crate::harness::asm::program(&[vec![0x060c_0ae9, 0x0539_7704]]);
        let program = Program::new(&code, false).unwrap();
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = 1;
        wave.v[4][7] = 9.0f32.to_bits();
        wave.v[5][0] = 2.0f32.to_bits();
        let mut host = Empty;
        let mut replay = Machine::new(&program, wave, &mut host);
        replay.run().unwrap();
        assert_eq!(replay.wave.v[6][0], 2.0f32.to_bits());
        assert_eq!(replay.wave.vt[6][0], 0);
        assert_eq!(replay.fx.ambiguous, 0);
    }

    #[test]
    fn half_interp_p2_rounds_by_mode_and_preserves_the_other_half() {
        use crate::gfx10::exec::{EXEC, Host, Interp, InterpKind, Machine, Program, Wave};
        struct Reference;
        impl Host for Reference {
            fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
                false
            }

            fn interp(&mut self, q: &Interp) -> Option<u32> {
                assert_eq!(q.kind, InterpKind::P2);
                assert_eq!(q.half, Some(true));
                // An exact midpoint between 0x3c01 and 0x3c02.
                Some(0x3f80_3000)
            }
        }
        let run = |high, header, local| {
            let p2 = vec![0xd75a_0001 | if high { 1 << 14 } else { 0 }, 0x0402_0544];
            let words = match local {
                Some(round) => program(&[vec![0xbfa4_0000 | round], p2]),
                None => program(&[p2]),
            };
            let program = Program::new(&words, true).unwrap().starting(header);
            let mut wave = Wave::new(0);
            wave.s[usize::from(EXEC)] = 1;
            wave.v[1][0] = 0x1234_abcd;
            let mut host = Reference;
            let mut machine = Machine::new(&program, wave, &mut host);
            machine.run().map(|_| machine.wave.v[1][0])
        };

        assert_eq!(run(false, 0xc0, None).unwrap(), 0x1234_3c02);
        assert_eq!(run(false, 0xc0, Some(12u32)).unwrap(), 0x1234_3c01);
        assert_eq!(run(true, 0xcc, Some(0)).unwrap(), 0x3c02_abcd);
        assert_eq!(run(true, 0xcc, None).unwrap(), 0x3c01_abcd);
        assert!(run(false, 0xc4, None).is_err());
    }

    #[test]
    fn a_wave_starts_in_the_programs_float_mode() {
        use crate::gfx10::exec::{EXEC, Host, Machine, Program, Trap, Wave};
        struct Nothing;
        impl Host for Nothing {
            fn read(&mut self, _: u64, _: &mut [u8]) -> bool {
                false
            }
        }
        // 1 + 3 * 2^-12 lies three quarters of the way from the half 0x3c00 to 0x3c01, and its
        // negative likewise: to nearest takes the far one, toward zero the near one.
        let (x, to_nearest, toward_zero) = ((1.0f32 + 3.0 / 4096.0).to_bits(), 0x3c01, 0x3c00);
        let convert = assemble("v_cvt_f16_f32", Some(V(0)), &[V(1)], Mods::default()).unwrap();
        let run = |code: &[u8], float_mode: u8| -> Result<u32, Trap> {
            let program = Program::new(code, true).unwrap().starting(float_mode);
            let mut wave = Wave::new(0);
            wave.s[usize::from(EXEC)] = u32::MAX;
            wave.s[usize::from(EXEC) + 1] = u32::MAX;
            wave.v[1] = [x; 64];
            let mut host = Nothing;
            let mut machine = Machine::new(&program, wave, &mut host);
            machine.run()?;
            Ok(machine.wave.v[0][0])
        };
        let code = program(std::slice::from_ref(&convert));
        assert_eq!(run(&code, 0xC0).unwrap(), to_nearest);
        assert_eq!(run(&code, 0xCC).unwrap(), toward_zero);
        let then_nearest = program(&[vec![0xBFA4_0000], convert.clone()]);
        assert_eq!(run(&then_nearest, 0xCC).unwrap(), to_nearest);
        let then_zero = program(&[vec![0xBFA4_000C], convert]);
        assert_eq!(run(&then_zero, 0xC0).unwrap(), toward_zero);
        assert!(run(&code, 0xC1).is_err());
    }


    #[test]
    fn a_packed_inline_constant_has_a_zero_high_half() {
        let run = |name, src: Arg, opsel, opsel_hi, x: u32| {
            let op = assemble(name, Some(V(0)), &[src, V(1)], Mods { opsel, opsel_hi, ..Mods::default() }).unwrap();
            let start = Start { v: vec![(1, [x; 64])], ..Start::default() };
            Reference.run(&program(&[op]), &start).unwrap().v[0][0]
        };
        assert_eq!(run("v_pk_lshrrev_b16", Arg::Code(136), 0b01, 0b00, 0x4368_9233), 0x0092_9233);
        assert_eq!(run("v_pk_add_f16", Arg::Code(242), 0b01, 0b00, 0xa337_9f7a), 0x3bf1_9f7a);
        assert_eq!(run("v_pk_add_f16", Arg::Code(242), 0b00, 0b01, 0x3555_b965), 0xb965_3536);
    }

    #[test]
    fn a_literal_widens_by_the_signedness_of_its_64_bit_source() {
        let literal = [Arg::Code(128), Arg::Lit(0x8000_0000)];
        let high = |name| {
            let op = assemble(name, Some(V(0)), &literal, Mods::default()).unwrap();
            Reference.run(&program(&[op]), &Start::default()).unwrap().v[1][0]
        };
        assert_eq!(high("v_ashrrev_i64"), u32::MAX);
        assert_eq!(high("v_lshrrev_b64"), 0);
        assert_eq!(high("v_lshlrev_b64"), 0);
        let start = Start { v: vec![(2, [0; 64]), (3, [0; 64])], ..Start::default() };
        let greater = |name| {
            let op = assemble(name, Some(Arg::S(10)), &[Arg::Lit(0x8000_0000), V(2)], Mods::default()).unwrap();
            Reference.run(&program(&[op]), &start).unwrap().s[0][10]
        };
        assert_eq!(greater("v_cmp_gt_i64"), 0);
        assert_eq!(greater("v_cmp_gt_u64"), u32::MAX);
    }

    /// A card case run lane by lane on the inputs given per register: its words are the case's
    /// with v0 for v12 as the destination, the reference keeping v0 to v7. v0 after.
    fn lanes(words: &[u32], float_mode: u8, inputs: &[(u8, &[u32])]) -> [u32; 64] {
        let mut v = Vec::new();
        for &(reg, values) in inputs {
            let mut lanes = [0; 64];
            lanes[..values.len()].copy_from_slice(values);
            v.push((reg, lanes));
        }
        let start = Start { v, float_mode, ..Start::default() };
        Reference.run(&program(&[words.to_vec()]), &start).unwrap().v[0]
    }

    #[test]
    fn floor_and_round_conversions_saturate_a_nan_by_its_sign() {
        // RX 6750 XT, tests/silicon/table.txt: v_cvt_flr_i32_f32 v12, v4 and v_cvt_rpi_i32_f32
        // v12, v4. Unlike v_cvt_i32_f32, which writes 0 for a NaN, these saturate it.
        let nan = [0x7fc0_0000, 0xffc1_2345];
        assert_eq!(lanes(&[0x7e00_1b04], 0xc0, &[(4, &nan)])[..2], [0x7fff_ffff, 0x8000_0000]);
        assert_eq!(lanes(&[0x7e00_1904], 0xc0, &[(4, &nan)])[..2], [0x7fff_ffff, 0x8000_0000]);
    }

    #[test]
    fn round_conversion_adds_its_half_exactly() {
        // RX 6750 XT, tests/silicon/table.txt: v_cvt_rpi_i32_f32 v12, v4 of 8588465.0 and
        // -8460305.0 is the integer itself; a single precision x + 0.5 rounds to the even one above.
        let x = [0x4b03_0cb1, 0xcb01_1811];
        assert_eq!(lanes(&[0x7e00_1904], 0xc0, &[(4, &x)])[..2], [0x0083_0cb1, 0xff7e_e7ef]);
    }

    #[test]
    fn half_ldexp_takes_its_exponent_from_the_low_half() {
        // RX 6750 XT, tests/silicon/table.txt: v_ldexp_f16 v12, v4, v6. 0x3555 times 2 to the
        // 0x0001 is 0x3955 whatever the high half holds; toward zero, an overflow is the largest half.
        let (v4, v6) = ([0x3555_3555, 0x4248_3555], [0x8001_0001, 0x03ff_0001]);
        assert_eq!(lanes(&[0x7600_0d04], 0xc0, &[(4, &v4), (6, &v6)])[..2], [0x3955, 0x3955]);
        assert_eq!(lanes(&[0x7600_0d04], 0xcc, &[(4, &[0x0001_0001]), (6, &[0x7bff_7bff])])[0], 0x7bff);
    }

    #[test]
    fn abs_and_neg_reach_the_integer_sources_of_float_opcodes() {
        // RX 6750 XT, tests/silicon/table.txt, VOP3 with abs or neg on every source.
        let run = |words: [u32; 2], inputs: &[(u8, &[u32])]| lanes(&words, 0xc0, inputs)[0];
        // v_ldexp_f32 v12, |v4|, |v6|: |0xff800000| is 2^31 - 2^23, so infinity.
        assert_eq!(run([0xd762_0300, 0x0422_0d04], &[(4, &[0x8080_0000]), (6, &[0xff80_0000])]), 0x7f80_0000);
        // v_ldexp_f32 v12, -v4, -v6: -0x7f800000 is negative, so -0.
        assert_eq!(run([0xd762_0000, 0x6422_0d04], &[(4, &[0x0080_0000]), (6, &[0x7f80_0000])]), 0x8000_0000);
        // v_ldexp_f16 v12, -v4, -v6: neg flips bit 15 of the i16 exponent, 0x226d to 0xa26d.
        assert_eq!(run([0xd53b_0000, 0x6002_0d04], &[(4, &[0x4248_3bff]), (6, &[0x5f43_226d])]), 0x8000);
        // v_ldexp_f16 v12, |v4|, |v6|: abs clears it, 0xfbff to 0x7bff.
        assert_eq!(run([0xd53b_0300, 0x0002_0d04], &[(4, &[0xc104_a7b1]), (6, &[0x3bff_fbff])]), 0x7c00);
        // v_cvt_pk_u8_f32 v12, |v4|, |v6|, |v8| and -v4, -v6, -v8: the old bits keep the sign given.
        let pk = |words, x: u32, at: u32, old: u32| run(words, &[(4, &[x]), (6, &[at]), (8, &[old])]);
        assert_eq!(pk([0xd55e_0700, 0x0422_0d04], 0x7f80_0000, 0x477f_f000, 0xc049_0fdb), 0x4049_0fff);
        assert_eq!(pk([0xd55e_0000, 0xe422_0d04], 0x3224_44bf, 0x3880_0000, 0xb50a_ad2f), 0x350a_ad00);
    }

    #[test]
    fn omod_flushes_a_denormal_cube_coordinate() {
        // RX 6750 XT, tests/silicon/table.txt: v_cubesc_f32 v12, v4, v6, v8 mul:2 on the y face
        // takes x = 0x807fffff as it is; omod writes +0, where doubling the denormal gave 0x80fffffe.
        let sc = [0xd545_0000, 0x0c22_0d04];
        assert_eq!(lanes(&sc, 0xc0, &[(4, &[0x807f_ffff]), (6, &[0xbd05_d0a7]), (8, &[0xb880_0000])])[0], 0);
        // v_cubetc_f32 mul:2, toward zero for halves: z = 0x807fffff as the y face's tc.
        let tc = [0xd546_0000, 0x0c22_0d04];
        assert_eq!(lanes(&tc, 0xcc, &[(4, &[0]), (6, &[0xb9c6_8be8]), (8, &[0x807f_ffff])])[0], 0);
    }

    #[test]
    fn ldexp_writes_a_nan_mantissa_as_it_is() {
        // RX 6750 XT, tests/silicon/table.txt, dispatched with IEEE_MODE clear: a signaling NaN
        // mantissa comes out signaling, after the source's abs or neg; ours set the quiet bit.
        let run = |words: &[u32], mode, inputs: &[(u8, &[u32])]| lanes(words, mode, inputs)[0];
        // v_ldexp_f32 v12, |v4|, |v6|
        assert_eq!(run(&[0xd762_0300, 0x0422_0d04], 0xc0, &[(4, &[0xff80_0001]), (6, &[0x0000_003f])]), 0x7f80_0001);
        // v_ldexp_f32 v12, -v4, -v6
        assert_eq!(run(&[0xd762_0000, 0x6422_0d04], 0xc0, &[(4, &[0x7f80_0001]), (6, &[0xc049_0fdb])]), 0xff80_0001);
        // v_ldexp_f16 v12, v4, v6, both modes.
        assert_eq!(run(&[0x7600_0d04], 0xc0, &[(4, &[0x7fff_7db2]), (6, &[0x8001_7e00])]), 0x7db2);
        assert_eq!(run(&[0x7600_0d04], 0xcc, &[(4, &[0xe62f_7c01]), (6, &[0x1b9c_7c01])]), 0x7c01);
    }

    #[test]
    fn omod_leaves_a_nan_as_it_is() {
        // RX 6750 XT, tests/silicon/table.txt, IEEE_MODE clear: v_cubetc_f32 v12, v4, v6, v8 mul:2
        // on the y face writes z's signaling NaN 0x7fa00000 as it is; ours doubled it to 0x7fe00000.
        let tc = [0xd546_0000, 0x0c22_0d04];
        assert_eq!(lanes(&tc, 0xc0, &[(4, &[0x9a69_bd61]), (6, &[0x3880_0000]), (8, &[0x7fa0_0000])])[0], 0x7fa0_0000);
        // Toward zero for halves, the x face with y = 0x7fa00000: tc is -y.
        assert_eq!(lanes(&tc, 0xcc, &[(4, &[0x0000_001f]), (6, &[0x7fa0_0000]), (8, &[0x3f80_0000])])[0], 0xffa0_0000);
    }

    #[test]
    fn dot4_saturates_the_exact_sum_when_clamped_and_wraps_otherwise() {
        use crate::harness::instructions::{DOT4, DOT4_FORMS};
        let column = |k: usize| std::array::from_fn(|i| {
            let (a, b, c, _) = DOT4[i % DOT4.len()];
            [a, b, c][k]
        });
        let start = Start { v: vec![(2, column(0)), (3, column(1)), (4, column(2))], ..Start::default() };
        for (form, words, result) in DOT4_FORMS {
            let end = Reference.run(&program(&[words.to_vec()]), &start).unwrap();
            for (lane, got) in end.v[4].iter().enumerate() {
                let expected = DOT4[lane % DOT4.len()].3[result];
                assert_eq!(*got, expected, "{form}, lane {lane}");
            }
        }
    }

    #[test]
    fn sdwa_carry_ops_place_their_result_by_dst_sel() {
        let start = Start { v: vec![(3, [3; 64])], s: vec![(106, 0), (107, 0)], ..Start::default() };
        let sdwa = Sdwa { dst_sel: 5, dst_unused: 0, sel: [6, 6], ..Sdwa::default() };
        let op = assemble_sdwa("v_add_co_ci_u32", Some(V(3)), &[Arg::Code(128), V(3)], sdwa).unwrap();
        let end = Reference.run(&program(&[op]), &start).unwrap();
        assert_eq!(end.v[3][62], 0x0003_0000);
    }
}
