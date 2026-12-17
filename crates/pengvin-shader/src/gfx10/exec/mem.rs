use super::num::{self, f16_to_f32, f32_to_f16};
use super::{APPROX, Machine, OPAQUE, PCREL, Trap, Val, address, plain};
use crate::gfx10::{Instruction, NULL, Operand};

fn dwords_of(name: &str) -> usize {
    let mut n = 1;
    for token in name.split('_') {
        n = match token {
            "dwordx2" | "x2" | "b64" => 2,
            "dwordx3" | "b96" => 3,
            "dwordx4" | "b128" => 4,
            _ => n,
        };
    }
    n
}

fn narrow_bytes(name: &str) -> Option<(usize, bool)> {
    let signed = name.contains("_sbyte") || name.contains("_sshort") || name.contains("_i8") || name.contains("_i16");
    if name.contains("byte") || name.contains("_b8") || name.contains("_u8") || name.contains("_i8") {
        Some((1, signed))
    } else if name.contains("short") || name.contains("_b16") || name.contains("_u16") || name.contains("_i16") {
        Some((2, signed))
    } else {
        None
    }
}

fn components(name: &str) -> usize {
    if name.ends_with("_xyzw") {
        4
    } else if name.ends_with("_xyz") {
        3
    } else if name.ends_with("_xy") {
        2
    } else {
        1
    }
}

fn atomic(name: &str, old: u64, x: u64, cmp: u64, wide: bool) -> Option<u64> {
    let op = name.rsplit("atomic_").next()?.trim_end_matches("_x2");
    let op = op.trim_end_matches("_rtn");
    let sx = |v: u64| if wide { v as i64 } else { i64::from(v as u32 as i32) };
    let mask = if wide { u64::MAX } else { 0xFFFF_FFFF };
    let float = |pick: fn(f64, f64) -> f64| {
        if wide {
            pick(f64::from_bits(old), f64::from_bits(x)).to_bits()
        } else {
            u64::from((pick(f64::from(f32::from_bits(old as u32)), f64::from(f32::from_bits(x as u32))) as f32).to_bits())
        }
    };
    Some(
        match op {
            "swap" => x,
            "fmin" => {
                if wide {
                    float(|old, x| if x < old || old.is_nan() { x } else { old })
                } else {
                    let a = f32::from_bits(super::num::flush32(old as u32));
                    let b = f32::from_bits(super::num::flush32(x as u32));
                    u64::from(super::num::flushed(super::num::min32(a, b)).to_bits())
                }
            }
            "fmax" => {
                if wide {
                    float(|old, x| if x > old || old.is_nan() { x } else { old })
                } else {
                    let a = f32::from_bits(super::num::flush32(old as u32));
                    let b = f32::from_bits(super::num::flush32(x as u32));
                    u64::from(super::num::flushed(super::num::max32(a, b)).to_bits())
                }
            }
            "fadd" => float(|old, x| old + x),
            "cmpswap" => {
                if old == cmp {
                    x
                } else {
                    old
                }
            }
            "add" => old.wrapping_add(x),
            "sub" => old.wrapping_sub(x),
            "smin" => {
                if sx(x) < sx(old) {
                    x
                } else {
                    old
                }
            }
            "umin" => old.min(x),
            "smax" => {
                if sx(x) > sx(old) {
                    x
                } else {
                    old
                }
            }
            "umax" => old.max(x),
            "and" => old & x,
            "or" => old | x,
            "xor" => old ^ x,
            "inc" => {
                if old >= x {
                    0
                } else {
                    old + 1
                }
            }
            "dec" => {
                if old == 0 || old > x {
                    x
                } else {
                    old - 1
                }
            }
            _ => return None,
        } & mask,
    )
}

#[derive(Clone, Copy)]
struct Format {
    widths: [u32; 4],
    kind: u8,
}

fn format(fmt: u32) -> Option<Format> {
    let six = |k: u32| k as u8;
    let (widths, kind) = match fmt {
        1..=6 => ([8, 0, 0, 0], six(fmt - 1)),
        7..=13 => ([16, 0, 0, 0], six(fmt - 7)),
        14..=19 => ([8, 8, 0, 0], six(fmt - 14)),
        20..=22 => ([32, 0, 0, 0], six(fmt - 20 + 4)),
        23..=29 => ([16, 16, 0, 0], six(fmt - 23)),
        30..=36 => ([11, 11, 10, 0], six(fmt - 30)),
        37..=43 => ([10, 11, 11, 0], six(fmt - 37)),
        44..=49 => ([2, 10, 10, 10], six(fmt - 44)),
        50..=55 => ([10, 10, 10, 2], six(fmt - 50)),
        56..=61 => ([8, 8, 8, 8], six(fmt - 56)),
        62..=64 => ([32, 32, 0, 0], six(fmt - 62 + 4)),
        65..=71 => ([16, 16, 16, 16], six(fmt - 65)),
        72..=74 => ([32, 32, 32, 0], six(fmt - 72 + 4)),
        75..=77 => ([32, 32, 32, 32], six(fmt - 75 + 4)),
        _ => return None,
    };
    Some(Format { widths, kind })
}

fn small_float(bits: u32, mantissa: u32) -> f32 {
    let e = bits >> mantissa & 0x1F;
    let m = bits & ((1 << mantissa) - 1);
    let half = (e << 10 | m << (10 - mantissa)) as u16;
    f16_to_f32(half)
}

fn decode_channel(raw: u32, width: u32, kind: u8) -> (u32, u8) {
    let signed = if width >= 32 { raw as i32 } else { ((raw << (32 - width)) as i32) >> (32 - width) };
    match kind {
        0 => {
            let max = if width >= 32 { u32::MAX } else { (1 << width) - 1 };
            ((raw as f32 / max as f32).to_bits(), APPROX)
        }
        1 => {
            let max = (1u32 << (width - 1)) - 1;
            ((signed as f32 / max as f32).max(-1.0).to_bits(), APPROX)
        }
        2 => ((raw as f32).to_bits(), 0),
        3 => ((signed as f32).to_bits(), 0),
        4 => (raw, 0),
        5 => (signed as u32, 0),
        _ => match width {
            32 => (raw, 0),
            16 => (f16_to_f32(raw as u16).to_bits(), 0),
            11 => (small_float(raw, 6).to_bits(), 0),
            10 => (small_float(raw, 5).to_bits(), 0),
            _ => (0, OPAQUE),
        },
    }
}

fn encode_channel(value: u32, width: u32, kind: u8) -> (u32, u8) {
    let f = f32::from_bits(value);
    let mask = if width >= 32 { u32::MAX } else { (1 << width) - 1 };
    match kind {
        // A SCALED store converts as the NORM one does: USCALED as UNORM, SSCALED as SNORM.
        // Measured bit for bit on RDNA2 (GFX1036, 16_USCALED and 16_SSCALED against 16_UNORM and
        // 16_SNORM) and on an RX 9070 XT's typed store, every SCALED format it has.
        0 | 2 => {
            let x = if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) };
            ((f64::from(x) * f64::from(mask)).round() as u32 & mask, APPROX)
        }
        1 | 3 => {
            let max = (1u32 << (width - 1)) - 1;
            let x = if f.is_nan() { 0.0 } else { f.clamp(-1.0, 1.0) };
            ((f64::from(x) * f64::from(max)).round() as i32 as u32 & mask, APPROX)
        }
        4 => (value.min(mask), 0),
        5 => {
            if width >= 32 {
                (value, 0)
            } else {
                let lim = (1i32 << (width - 1)) - 1;
                ((value as i32).clamp(-lim - 1, lim) as u32 & mask, 0)
            }
        }
        _ => match width {
            32 => (value, 0),
            16 => (u32::from(typed_store_half(value)), 0),
            // A finite value as an RX 9070 XT's typed store has it; RDNA2 (GFX1036) stores a
            // finite negative as 0 and 1.0 as the half's bits, alike. NaN and the infinities are
            // not measured on RDNA2: OPAQUE.
            11 | 10 => (typed_store_small(value, width - 5), if f.is_finite() { 0 } else { OPAQUE }),
            _ => (0, OPAQUE),
        },
    }
}

/// A packed 11- or 10-bit FLOAT channel (`mantissa` 6 or 5 bits): the half's exponent and the
/// high mantissa bits, toward zero; a NaN keeps its high payload bits, at least 1; with no sign
/// bit, a negative value (-0 and -Inf included) is 0.
fn typed_store_small(bits: u32, mantissa: u32) -> u32 {
    if num::nan32(bits) {
        0x1f << mantissa | ((bits & 0x7f_ffff) >> (23 - mantissa)).max(1)
    } else if bits >> 31 != 0 {
        0
    } else {
        u32::from(f32_to_f16(f32::from_bits(bits), true)) >> (10 - mantissa)
    }
}

fn typed_store_half(bits: u32) -> u16 {
    // RDNA2's typed store narrows toward zero regardless of the VALU's FP16 MODE.
    // The format conversion keeps the sign and high payload bits, including signaling NaNs.
    if num::nan32(bits) {
        let sign = (bits >> 16) as u16 & 0x8000;
        let payload = ((bits >> 13) as u16 & 0x03ff).max(1);
        sign | 0x7c00 | payload
    } else {
        f32_to_f16(f32::from_bits(bits), true)
    }
}

/// A channel of a `d16` formatted load, narrowed to the half the register gets. Measured on RDNA2
/// (GFX1036) and alike on GFX12: an integer saturates to 16 bits, a float narrows toward zero
/// and keeps the sign and high payload bits of a NaN, signaling ones included, as a typed store does.
/// A SCALED integer rounds to the nearest half, ties to even, and saturates at 65504 (GFX12).
pub fn d16_load_half(bits: u32, kind: u8) -> u16 {
    match kind {
        2 | 3 => match f32_to_f16(f32::from_bits(bits), false) {
            0x7c00 => 0x7bff,
            0xfc00 => 0xfbff,
            half => half,
        },
        4 => bits.min(0xffff) as u16,
        5 => (bits as i32).clamp(-0x8000, 0x7fff) as u16,
        _ => typed_store_half(bits),
    }
}

/// The format of a T# (word 1 bits 20-28), and its texel's bytes. The title's T#s number formats
/// as GFX11 does (mesa's gfx11-rsrc.json): 20 is 32_UINT on R32_UINT views, 22 32_FLOAT, 29
/// 16_16_FLOAT, 30 10_11_11_FLOAT on R11G11B10_FLOAT, 42 8_8_8_8_UNORM, 57 16_16_16_16_FLOAT, 63
/// 32_32_32_32_FLOAT and 67 5_9_9_9_FLOAT on RGB9E5 views, each on a resource of that DXGI
/// format in a capture's targets.txt. `kind` 7 is the shared-exponent 5_9_9_9.
fn image_format(fmt: u32) -> Option<(Format, usize)> {
    let six = |k: u32| k as u8;
    let (widths, kind) = match fmt {
        1..=6 => ([8, 0, 0, 0], six(fmt - 1)),
        7..=13 => ([16, 0, 0, 0], six(fmt - 7)),
        14..=19 => ([8, 8, 0, 0], six(fmt - 14)),
        20..=22 => ([32, 0, 0, 0], six(fmt - 20 + 4)),
        23..=29 => ([16, 16, 0, 0], six(fmt - 23)),
        30 => ([11, 11, 10, 0], 6),
        31 => ([10, 11, 11, 0], 6),
        32..=35 => ([2, 10, 10, 10], [0, 1, 4, 5][(fmt - 32) as usize]),
        36..=41 => ([10, 10, 10, 2], six(fmt - 36)),
        42..=47 => ([8, 8, 8, 8], six(fmt - 42)),
        48..=50 => ([32, 32, 0, 0], six(fmt - 48 + 4)),
        51..=57 => ([16, 16, 16, 16], six(fmt - 51)),
        58..=60 => ([32, 32, 32, 0], six(fmt - 58 + 4)),
        61..=63 => ([32, 32, 32, 32], six(fmt - 61 + 4)),
        67 => ([9, 9, 9, 5], 7),
        _ => return None,
    };
    Some((Format { widths, kind }, widths.iter().sum::<u32>() as usize / 8))
}

/// A texel's channels x to w as an image load gives them before the T#'s swizzle, each with its
/// taint: a channel the format lacks is 0, and 1 for w.
fn decode_texel(f: Format, bits: u128) -> [(u32, u8); 4] {
    if f.kind == 7 {
        let scale = (f64::from((bits >> 27) as u32 & 0x1f) - 24.0).exp2();
        let m = |k: u32| ((f64::from((bits >> (9 * k)) as u32 & 0x1ff) * scale) as f32).to_bits();
        return [(m(0), 0), (m(1), 0), (m(2), 0), (1f32.to_bits(), 0)];
    }
    let one = if matches!(f.kind, 4 | 5) { 1 } else { 1f32.to_bits() };
    let mut at = 0;
    std::array::from_fn(|c| {
        let width = f.widths[c];
        if width == 0 {
            return (if c == 3 { one } else { 0 }, 0);
        }
        let raw = (bits >> at) as u32 & if width >= 32 { u32::MAX } else { (1 << width) - 1 };
        at += width;
        decode_channel(raw, width, f.kind)
    })
}

/// The texel an image store of channels x to w writes, and its taint.
fn encode_texel(f: Format, values: [u32; 4]) -> (u128, u8) {
    if f.kind == 7 {
        // D3D's RGB9E5 rule (round to nearest); the card's own rounding is not measured: APPROX.
        let c = values.map(|v| {
            let x = f32::from_bits(v);
            if x.is_nan() { 0.0 } else { f64::from(x).clamp(0.0, 511.0 / 512.0 * 65536.0) }
        });
        let most = c[0].max(c[1]).max(c[2]);
        let mut e = (most.log2().floor().max(-16.0) + 16.0) as i32;
        if (most / f64::from(e - 24).exp2() + 0.5).floor() >= 512.0 {
            e += 1;
        }
        let m = |x: f64| ((x / f64::from(e - 24).exp2() + 0.5).floor() as u128).min(0x1ff);
        return (m(c[0]) | m(c[1]) << 9 | m(c[2]) << 18 | (e as u128) << 27, APPROX);
    }
    let (mut bits, mut t, mut at) = (0u128, 0u8, 0);
    for (c, &width) in f.widths.iter().enumerate().filter(|(_, w)| **w != 0) {
        let (raw, rt) = encode_channel(values[c], width, f.kind);
        bits |= u128::from(raw) << at;
        t |= rt;
        at += width;
    }
    (bits, t)
}

struct View {
    va: u64,
    stride: u32,
    records: u32,
    w3: u32,
    t: u8,
    pc: bool,
    origins: [u64; 4],
}

impl Machine<'_> {
    fn vr(&self, lane: usize, r: u8) -> (u32, u8) {
        (self.wave.v[usize::from(r)][lane], self.wave.vt[usize::from(r)][lane])
    }

    fn vr3(&self, lane: usize, r: u8) -> (u32, u8, u64) {
        (self.wave.v[usize::from(r)][lane], self.wave.vt[usize::from(r)][lane], self.wave.vo[usize::from(r)][lane])
    }

    fn view(&self, rsrc: u8) -> View {
        let r = [self.get_s(rsrc), self.get_s(rsrc + 1), self.get_s(rsrc.saturating_add(2)), self.get_s(rsrc.saturating_add(3))];
        View {
            va: r[0].v | (r[1].v & 0xFFFF) << 32,
            stride: r[1].v as u32 >> 16 & 0x3FFF,
            records: r[2].v as u32,
            w3: r[3].v as u32,
            t: address(r[0].t | r[1].t | r[2].t | r[3].t),
            pc: r[1].t & PCREL != 0,
            origins: [r[0].o, r[1].o, r[2].o, r[3].o],
        }
    }

    /// The OOB_SELECT check as measured on RDNA2: an access is in range only whole (a dword the
    /// limit cuts is neither written nor read; a formatted access spans its element), the
    /// structured check (mode 0) takes `voffset + inst_offset` (not `soffset`) against the stride,
    /// and the raw check (mode 3) takes the full byte offset against `num_records`, never the
    /// index.
    fn in_range(&self, view: &View, index: u32, offset: u32, bytes: u32, indexed: bool) -> bool {
        let records = u64::from(view.records);
        let end = u64::from(offset) + u64::from(bytes);
        let idx = if indexed { u64::from(index) < records } else { records != 0 };
        match view.w3 >> 28 & 3 {
            0 => idx && end <= u64::from(view.stride),
            1 => idx,
            2 => records != 0,
            _ => end <= records,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn texels(&mut self, inst: &Instruction, name: &str, data: Operand, addr: &[Operand], rsrc: Operand, dmask: u8, dim: u8, a16: bool, d16: bool) -> Result<(), Trap> {
        let (Operand::Vector { reg: d, .. }, Operand::Scalar { code, .. }) = (data, rsrc) else {
            return self.unsupported(inst, "an image access without VGPR data or SGPR resource");
        };
        if dim != 1 || d16 || !matches!(name, "image_load" | "image_store") {
            return self.unsupported(inst, &format!("{name} of dim {dim}{} on a host that holds images", if d16 { " d16" } else { "" }));
        }
        let w: [u32; 4] = std::array::from_fn(|k| self.get_s(code + k as u8).v as u32);
        let base = (u64::from(w[0]) | u64::from(w[1] & 0xff) << 32) << 8;
        let (width, height) = ((w[1] >> 30 | (w[2] & 0xfff) << 2) + 1, (w[2] >> 14 & 0xffff) + 1);
        let Some((format, bytes)) = image_format(w[1] >> 20 & 0x1ff) else {
            return self.unsupported(inst, &format!("image format {}", w[1] >> 20 & 0x1ff));
        };
        let dmask = if dmask == 0 { 1 } else { dmask };
        let et = self.exec_t();
        for lane in 0..self.lanes() {
            if self.exec() >> lane & 1 == 0 {
                continue;
            }
            let mut coords = Vec::new();
            let mut ct = 0;
            for op in addr {
                if let Operand::Vector { reg, dwords } = *op {
                    for k in 0..dwords {
                        let (v, t) = self.vr(lane, reg.wrapping_add(k));
                        coords.push(v);
                        ct |= t;
                    }
                }
            }
            let (x, y) = if a16 { (coords[0] & 0xffff, coords[0] >> 16) } else { (coords[0], coords.get(1).copied().unwrap_or(0)) };
            let inside = x < width && y < height;
            let regs = (0..4).filter(|c| dmask >> c & 1 != 0);
            if name == "image_store" {
                // shortcut: a channel dmask leaves out is stored as 0; no store of ours leaves one out.
                let mut values = [0u32; 4];
                for (k, c) in regs.enumerate() {
                    values[c] = self.vr(lane, d.wrapping_add(k as u8)).0;
                }
                if inside {
                    let texel = encode_texel(format, values).0.to_le_bytes();
                    self.host.store_texel(inst.offset, lane, base, x, y, &texel[..bytes]);
                }
                continue;
            }
            let mut raw = [0u8; 16];
            if inside && !self.host.texel(base, x, y, &mut raw[..bytes]) {
                return Err(Trap::Fault { offset: inst.offset, addr: base, len: bytes as u32, write: false, lane: Some(lane as u8), origins: [0; 6] });
            }
            let channels = decode_texel(format, u128::from_le_bytes(raw));
            let one = if matches!(format.kind, 4 | 5) { 1 } else { 1f32.to_bits() };
            let t = plain(ct) | et;
            for (k, c) in regs.enumerate() {
                let (v, vt) = match (inside, w[3] >> (3 * c) & 7) {
                    (false, _) | (_, 0) => (0, 0),
                    (_, 1) => (one, 0),
                    (_, s @ 4..=7) => channels[s as usize - 4],
                    _ => (0, OPAQUE),
                };
                let r = usize::from(d.wrapping_add(k as u8));
                self.host.loaded(lane, v);
                self.wave.v[r][lane] = v;
                self.wave.vt[r][lane] = vt | t;
                self.wave.vo[r][lane] = 0;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn buffer(
        &mut self,
        inst: &Instruction,
        name: &str,
        data: Option<Operand>,
        addr: Operand,
        rsrc: Operand,
        soffset: Operand,
        offset: u16,
        offen: bool,
        idxen: bool,
        fmt: Option<u8>,
        lds: bool,
    ) -> Result<(), Trap> {
        if name.ends_with("_inv") {
            return Ok(());
        }
        let (Operand::Scalar { code: rsrc, .. }, Operand::Vector { reg: areg, .. }) = (rsrc, addr) else {
            return self.unsupported(inst, name);
        };
        if lds {
            return self.unsupported(inst, "a buffer load into LDS");
        }
        let Some(Operand::Vector { reg: d, .. }) = data else {
            return self.unsupported(inst, name);
        };
        let view = self.view(rsrc);
        self.pc_address = view.pc;
        let soff = self.scalar(&soffset);
        let lanes = self.lanes();
        let exec = self.exec();
        let glc = inst.words[0] >> 14 & 1 == 1;
        let formatted = name.contains("_format_") || fmt.is_some();
        let store = name.contains("_store_");
        let is_atomic = name.contains("_atomic_");
        let d16 = name.contains("_d16_");
        // `_d16_hi`: the one half is the register's high half, the low half stays (GFX1036).
        let d16_hi = name.contains("_d16_hi");
        let add_tid = view.w3 >> 23 & 1 == 1;
        for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
            let ((vindex, it), (voffset, ot)) = match (idxen, offen) {
                (true, true) => (self.vr(lane, areg), self.vr(lane, areg.wrapping_add(1))),
                (true, false) => (self.vr(lane, areg), (0, 0)),
                (false, true) => ((0, 0), self.vr(lane, areg)),
                (false, false) => ((0, 0), (0, 0)),
            };
            let index = if add_tid { vindex.wrapping_add(lane as u32) } else { vindex };
            let local_off = voffset.wrapping_add(u32::from(offset));
            let byte_off = local_off.wrapping_add(soff.v as u32);
            let at = view.va.wrapping_add(u64::from(index) * u64::from(view.stride)).wrapping_add(u64::from(byte_off));
            let check_off = if view.w3 >> 28 & 3 == 0 { local_off } else { byte_off };
            let t = view.t | plain(it | ot | soff.t);
            let l = Some(lane as u8);
            let indexed = idxen || add_tid;
            let origin = |on: bool, r: u8| if on { self.wave.vo[usize::from(r)][lane] } else { 0 };
            let origins = [
                view.origins[0],
                view.origins[1],
                view.origins[2],
                view.origins[3],
                origin(idxen, areg),
                origin(offen, if idxen { areg.wrapping_add(1) } else { areg }),
            ];
            self.viewed(inst, lane as u8, origins);

            if formatted {
                let code = fmt.map_or(view.w3 >> 12 & 0x7F, u32::from);
                let n = components(name);
                let Some(f) = format(code) else {
                    if !store {
                        for c in 0..n.div_ceil(if d16 { 2 } else { 1 }) {
                            self.set_v(d.wrapping_add(c as u8), lane, 0, t | OPAQUE, 0);
                        }
                    }
                    continue;
                };
                let total: u32 = f.widths.iter().sum();
                let bytes = total / 8;
                let ok = self.in_range(&view, index, check_off, bytes, indexed);
                let sel = |c: usize| view.w3 >> (3 * c) & 7;
                let one = if matches!(f.kind, 4 | 5) { 1 } else { 1.0f32.to_bits() };
                if store {
                    if !ok {
                        continue;
                    }
                    let mut packed = [0u8; 16];
                    let mut bit = 0u32;
                    let mut wt = t;
                    for (c, &w) in f.widths.iter().enumerate() {
                        if w == 0 {
                            continue;
                        }
                        let (value, vt) = if c >= n {
                            (0, 0)
                        } else if d16 {
                            let (word, vt) = self.vr(lane, d.wrapping_add((c / 2) as u8));
                            let h = if c % 2 == 1 || d16_hi { word >> 16 } else { word & 0xFFFF };
                            let value = match f.kind {
                                4 => h,
                                5 => h as u16 as i16 as u32,
                                _ => f16_to_f32(h as u16).to_bits(),
                            };
                            (value, vt)
                        } else {
                            self.vr(lane, d.wrapping_add(c as u8))
                        };
                        let (raw, own) = encode_channel(value, w, f.kind);
                        wt |= plain(vt) | own;
                        let mut wide = u128::from_le_bytes(packed);
                        wide |= u128::from(raw) << bit;
                        packed = wide.to_le_bytes();
                        bit += w;
                    }
                    self.store(inst, at, &packed[..bytes as usize], wt, l, origins)?;
                    continue;
                }
                let mut chans = [(0u32, 0u8); 4];
                if ok {
                    let mut raw = [0u8; 16];
                    let mt = self.load(inst, at, &mut raw[..bytes as usize], l, origins)?;
                    let wide = u128::from_le_bytes(raw);
                    let mut bit = 0u32;
                    for (c, &w) in f.widths.iter().enumerate() {
                        if w == 0 {
                            chans[c] = (if c == 3 { one } else { 0 }, 0);
                            continue;
                        }
                        let field = (wide >> bit) as u32 & if w >= 32 { u32::MAX } else { (1 << w) - 1 };
                        let (value, own) = decode_channel(field, w, f.kind);
                        chans[c] = (value, own | mt);
                        bit += w;
                    }
                }
                let mut out = [(0u32, 0u8); 4];
                for (c, slot) in out.iter_mut().enumerate().take(n) {
                    *slot = if sel(c) == 1 {
                        (one, 0)
                    } else if !ok {
                        (0, 0)
                    } else {
                        match sel(c) {
                            0 => (0, 0),
                            s @ 4..=7 => chans[(s - 4) as usize],
                            _ => (0, OPAQUE),
                        }
                    };
                }
                if d16_hi {
                    let (held, ht) = self.vr(lane, d);
                    let half = u32::from(d16_load_half(out[0].0, f.kind));
                    self.set_v(d, lane, held & 0xFFFF | half << 16, t | plain(out[0].1 | ht), 0);
                } else if d16 {
                    for r in 0..n.div_ceil(2) {
                        let lo = d16_load_half(out[2 * r].0, f.kind);
                        // An odd last channel leaves the register's high half as it was.
                        let (hi, ht) = if 2 * r + 1 < n {
                            (u32::from(d16_load_half(out[2 * r + 1].0, f.kind)), out[2 * r + 1].1)
                        } else {
                            let (held, ht) = self.vr(lane, d.wrapping_add(r as u8));
                            (held >> 16, ht)
                        };
                        let ht = out[2 * r].1 | ht;
                        self.set_v(d.wrapping_add(r as u8), lane, u32::from(lo) | hi << 16, t | plain(ht), 0);
                    }
                } else {
                    for (c, &(value, vt)) in out.iter().enumerate().take(n) {
                        self.set_v(d.wrapping_add(c as u8), lane, value, t | vt, 0);
                    }
                }
                continue;
            }

            if is_atomic {
                let wide = name.ends_with("_x2");
                let bytes = if wide { 8 } else { 4 };
                if !self.in_range(&view, index, check_off, bytes, indexed) {
                    if glc {
                        self.set_v(d, lane, 0, t, 0);
                        if wide {
                            self.set_v(d.wrapping_add(1), lane, 0, t, 0);
                        }
                    }
                    continue;
                }
                let mut raw = [0u8; 8];
                let mt = self.load(inst, at, &mut raw[..bytes as usize], l, origins)?;
                let old = u64::from_le_bytes(raw);
                let cmpswap = name.contains("cmpswap");
                let word = |k: u8| u64::from(self.wave.v[usize::from(d.wrapping_add(k))][lane]);
                let (x, cmp) = match (wide, cmpswap) {
                    (false, false) => (word(0), 0),
                    (false, true) => (word(0), word(1)),
                    (true, false) => (word(0) | word(1) << 32, 0),
                    (true, true) => (word(0) | word(1) << 32, word(2) | word(3) << 32),
                };
                let xt = (0..4).fold(0, |m, k| m | self.wave.vt[usize::from(d.wrapping_add(k))][lane]);
                let Some(new) = atomic(name, old, x, cmp, wide) else {
                    return self.unsupported(inst, name);
                };
                self.store(inst, at, &new.to_le_bytes()[..bytes as usize], t | mt | xt | OPAQUE, l, origins)?;
                if glc {
                    self.set_v(d, lane, old as u32, t | mt | OPAQUE, 0);
                    if wide {
                        self.set_v(d.wrapping_add(1), lane, (old >> 32) as u32, t | mt | OPAQUE, 0);
                    }
                }
                continue;
            }

            if let Some((bytes, signed)) = narrow_bytes(name) {
                let ok = self.in_range(&view, index, check_off, bytes as u32, indexed);
                if store {
                    if ok {
                        let (value, vt) = self.vr(lane, d);
                        self.store(inst, at, &value.to_le_bytes()[..bytes], t | vt, l, origins)?;
                    }
                } else {
                    let mut raw = [0u8; 4];
                    let mt = if ok { self.load(inst, at, &mut raw[..bytes], l, origins)? } else { 0 };
                    let mut value = u32::from_le_bytes(raw);
                    if signed && bytes == 1 {
                        value = value as u8 as i8 as i32 as u32;
                    } else if signed {
                        value = value as u16 as i16 as i32 as u32;
                    }
                    self.set_v(d, lane, value, t | mt, 0);
                }
                continue;
            }

            let n = dwords_of(name);
            for k in 0..n {
                // Each mode keeps the dword's width in one widened addition, as the SPIR-V `within`
                // does, so a dword whose offset wraps past 2^32 is out of range in both offline
                // paths: mode 0 against the stride, mode 3 against num_records (1 and 2 check no
                // offset). How the card bounds such a dword is not measured.
                let ok = self.in_range(&view, index, check_off, 4 * (k as u32 + 1), indexed);
                let a = at.wrapping_add(4 * k as u64);
                let r = d.wrapping_add(k as u8);
                if store {
                    if ok {
                        let (value, vt) = self.vr(lane, r);
                        self.store(inst, a, &value.to_le_bytes(), t | vt, l, origins)?;
                    }
                } else if ok {
                    let v = self.load_u32(inst, a, l, origins)?;
                    self.set_v(r, lane, v.v as u32, t | v.t, v.o);
                } else {
                    self.set_v(r, lane, 0, t, 0);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn flat(
        &mut self,
        inst: &Instruction,
        name: &str,
        dst: Option<Operand>,
        addr: Option<Operand>,
        data: Option<Operand>,
        saddr: Option<Operand>,
        offset: i16,
        lds: bool,
    ) -> Result<(), Trap> {
        if lds || inst.encoding == crate::gfx10::Encoding::Scratch {
            return self.unsupported(inst, name);
        }
        let lanes = self.lanes();
        let exec = self.exec();
        let base = match saddr {
            Some(Operand::Scalar { code, .. }) if code != NULL => {
                let lo = self.get_s(code);
                let hi = self.get_s(code.saturating_add(1));
                Some((lo.v | hi.v << 32, address(lo.t | hi.t), [lo.o, hi.o], hi.t & PCREL != 0))
            }
            _ => None,
        };
        let load = name.contains("_load_");
        let is_atomic = name.contains("_atomic_");
        for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
            let (mut at, mut t, mut origins) = match base {
                Some((va, t, o, _)) => (va, t, [o[0], o[1], 0, 0, 0, 0]),
                None => (0, 0, [0; 6]),
            };
            self.pc_address = base.is_some_and(|b| b.3);
            if let Some(Operand::Vector { reg: a, dwords }) = addr {
                let lo = self.vr3(lane, a);
                t |= address(lo.1);
                if dwords >= 2 {
                    let hi = self.vr3(lane, a.wrapping_add(1));
                    at = at.wrapping_add(u64::from(lo.0) | u64::from(hi.0) << 32);
                    t |= address(hi.1);
                    self.pc_address |= hi.1 & PCREL != 0;
                    if base.is_none() {
                        origins = [lo.2, hi.2, 0, 0, 0, 0];
                    }
                } else {
                    at = at.wrapping_add(u64::from(lo.0));
                    origins[2] = lo.2;
                }
            }
            at = at.wrapping_add(i64::from(offset) as u64);
            let l = Some(lane as u8);
            if is_atomic {
                let wide = name.ends_with("_x2");
                let bytes = if wide { 8 } else { 4 };
                let Some(Operand::Vector { reg: x, .. }) = data else {
                    return self.unsupported(inst, name);
                };
                let mut raw = [0u8; 8];
                let mt = self.load(inst, at, &mut raw[..bytes], l, origins)?;
                let old = u64::from_le_bytes(raw);
                let cmpswap = name.contains("cmpswap");
                let word = |k: u8| u64::from(self.wave.v[usize::from(x.wrapping_add(k))][lane]);
                let (value, cmp) = match (wide, cmpswap) {
                    (false, false) => (word(0), 0),
                    (false, true) => (word(0), word(1)),
                    (true, false) => (word(0) | word(1) << 32, 0),
                    (true, true) => (word(0) | word(1) << 32, word(2) | word(3) << 32),
                };
                let Some(new) = atomic(name, old, value, cmp, wide) else {
                    return self.unsupported(inst, name);
                };
                self.store(inst, at, &new.to_le_bytes()[..bytes], t | mt | OPAQUE, l, origins)?;
                if let Some(Operand::Vector { reg: d, .. }) = dst {
                    self.set_v(d, lane, old as u32, t | mt | OPAQUE, 0);
                    if wide {
                        self.set_v(d.wrapping_add(1), lane, (old >> 32) as u32, t | mt | OPAQUE, 0);
                    }
                }
                continue;
            }
            if load {
                let Some(Operand::Vector { reg: d, .. }) = dst else {
                    return self.unsupported(inst, name);
                };
                if let Some((bytes, signed)) = narrow_bytes(name) {
                    let mut raw = [0u8; 4];
                    let mt = self.load(inst, at, &mut raw[..bytes], l, origins)?;
                    let mut value = u32::from_le_bytes(raw);
                    if signed && bytes == 1 {
                        value = value as u8 as i8 as i32 as u32;
                    } else if signed {
                        value = value as u16 as i16 as i32 as u32;
                    }
                    if name.contains("_d16") {
                        let old = self.wave.v[usize::from(d)][lane];
                        let ot = plain(self.wave.vt[usize::from(d)][lane]);
                        value = if name.ends_with("_hi") { old & 0xFFFF | value << 16 } else { old & 0xFFFF_0000 | value & 0xFFFF };
                        self.set_v(d, lane, value, t | mt | ot, 0);
                    } else {
                        self.set_v(d, lane, value, t | mt, 0);
                    }
                    continue;
                }
                for k in 0..dwords_of(name) {
                    let v = self.load_u32(inst, at.wrapping_add(4 * k as u64), l, origins)?;
                    self.set_v(d.wrapping_add(k as u8), lane, v.v as u32, t | v.t, v.o);
                }
                continue;
            }
            let Some(Operand::Vector { reg: x, .. }) = data else {
                return self.unsupported(inst, name);
            };
            if let Some((bytes, _)) = narrow_bytes(name) {
                let (value, vt, _) = self.vr3(lane, x);
                let value = if name.ends_with("_hi") { value >> 16 } else { value };
                self.store(inst, at, &value.to_le_bytes()[..bytes], t | vt, l, origins)?;
                continue;
            }
            for k in 0..dwords_of(name) {
                let (value, vt, _) = self.vr3(lane, x.wrapping_add(k as u8));
                self.store(inst, at.wrapping_add(4 * k as u64), &value.to_le_bytes(), t | vt, l, origins)?;
            }
        }
        Ok(())
    }

    fn lds_load(&mut self, at: u32, bytes: usize) -> (u64, u8) {
        let mut raw = [0u8; 8];
        let mut t = 0;
        for (k, r) in raw.iter_mut().enumerate().take(bytes) {
            let a = at as usize + k;
            match self.wave.lds.get(a) {
                Some(&b) => {
                    *r = b;
                    t |= self.wave.lds_t[a];
                }
                None => t |= OPAQUE,
            }
        }
        (u64::from_le_bytes(raw), t)
    }

    fn lds_store(&mut self, at: u32, value: u64, bytes: usize, t: u8) {
        let t = plain(t) | self.wave.ctl;
        let step = self.fx.steps;
        for k in 0..bytes {
            let a = at as usize + k;
            if a < self.wave.lds.len() {
                let byte = (value >> (8 * k)) as u8;
                let clash = self.wave.lds_step[a] == step && self.wave.lds[a] != byte;
                self.wave.lds[a] = byte;
                self.wave.lds_t[a] = t | if clash { OPAQUE } else { 0 };
                self.wave.lds_step[a] = step;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ds(
        &mut self,
        inst: &Instruction,
        name: &str,
        dst: Option<Operand>,
        addr: Option<Operand>,
        data: &[Operand],
        offset0: u8,
        offset1: u8,
        gds: bool,
    ) -> Result<(), Trap> {
        if name == "ds_nop" {
            return Ok(());
        }
        if gds || name.starts_with("ds_gws") || name == "ds_ordered_count" {
            return self.unsupported(inst, "a GDS instruction");
        }
        let lanes = self.lanes();
        let exec = self.exec();
        let et = self.exec_t();
        let d = match dst {
            Some(Operand::Vector { reg, .. }) => Some(reg),
            _ => None,
        };
        let a = match addr {
            Some(Operand::Vector { reg, .. }) => Some(reg),
            _ => None,
        };
        let x0 = match data.first() {
            Some(Operand::Vector { reg, .. }) => Some(*reg),
            _ => None,
        };
        let x1 = match data.get(1) {
            Some(Operand::Vector { reg, .. }) => Some(*reg),
            _ => None,
        };
        let off16 = u32::from(offset0) | u32::from(offset1) << 8;

        match name {
            "ds_bpermute_b32" | "ds_permute_b32" => {
                let (Some(d), Some(a), Some(x)) = (d, a, x0) else {
                    return self.unsupported(inst, name);
                };
                let mut out = vec![Val::default(); lanes];
                let forward = name == "ds_permute_b32";
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    let idx = self.wave.v[usize::from(a)][lane].wrapping_add(off16) >> 2;
                    let it = plain(self.wave.vt[usize::from(a)][lane]);
                    let other = lane & !31 | (idx as usize & 31);
                    self.fx.cross_lane.0 += 1;
                    self.fx.cross_lane.1 += u64::from(!forward && !(other < lanes && exec >> other & 1 == 1));
                    if forward {
                        if other < lanes {
                            out[other] = Val { v: u64::from(self.wave.v[usize::from(x)][lane]), t: self.wave.vt[usize::from(x)][lane] | it, o: 0 };
                        }
                    } else if other < lanes && exec >> other & 1 == 1 {
                        out[lane] = Val { v: u64::from(self.wave.v[usize::from(x)][other]), t: self.wave.vt[usize::from(x)][other] | it, o: self.wave.vo[usize::from(x)][other] };
                    } else {
                        out[lane] = Val { v: 0, t: it, o: 0 };
                    }
                }
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    self.set_v(d, lane, out[lane].v as u32, out[lane].t, out[lane].o);
                }
                return Ok(());
            }
            "ds_swizzle_b32" => {
                let (Some(d), Some(a)) = (d, a) else {
                    return self.unsupported(inst, name);
                };
                let pattern = off16;
                let mut out = vec![Val::default(); lanes];
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    let other = if pattern & 0x8000 != 0 {
                        lane & !3 | (pattern >> (2 * (lane & 3)) & 3) as usize
                    } else {
                        let k = lane & 31;
                        let k = (k & (pattern & 0x1F) as usize | (pattern >> 5 & 0x1F) as usize) ^ (pattern >> 10 & 0x1F) as usize;
                        lane & !31 | k
                    };
                    self.fx.cross_lane.0 += 1;
                    self.fx.cross_lane.1 += u64::from(!(other < lanes && exec >> other & 1 == 1));
                    out[lane] = if other < lanes && exec >> other & 1 == 1 {
                        Val { v: u64::from(self.wave.v[usize::from(a)][other]), t: self.wave.vt[usize::from(a)][other], o: 0 }
                    } else {
                        Val::default()
                    };
                }
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    self.set_v(d, lane, out[lane].v as u32, out[lane].t, 0);
                }
                return Ok(());
            }
            "ds_append" | "ds_consume" => {
                let Some(d) = d else {
                    return self.unsupported(inst, name);
                };
                let count = exec.count_ones();
                let (old, t) = self.lds_load(off16, 4);
                let old = old as u32;
                let new = if name == "ds_append" { old.wrapping_add(count) } else { old.wrapping_sub(count) };
                self.lds_store(off16, u64::from(new), 4, t | et);
                self.fx.ambiguous += 1;
                for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
                    self.set_v(d, lane, old, t | OPAQUE, 0);
                }
                return Ok(());
            }
            _ => {}
        }

        let Some(a) = a else {
            return self.unsupported(inst, name);
        };
        let pair = name.contains("read2") || name.contains("write2") || name.contains("wrxchg2");
        let st64 = name.contains("st64");
        let wide = name.ends_with("_b64") || name.ends_with("_u64") || name.ends_with("_i64") || name.ends_with("_f64");
        let elem = if wide { 8usize } else { 4 };
        for lane in (0..lanes).filter(|l| exec >> l & 1 == 1) {
            let base = self.wave.v[usize::from(a)][lane];
            let at = plain(self.wave.vt[usize::from(a)][lane]);
            if pair {
                let scale = elem as u32 * if st64 { 64 } else { 1 };
                let p0 = base.wrapping_add(u32::from(offset0) * scale);
                let p1 = base.wrapping_add(u32::from(offset1) * scale);
                if name.starts_with("ds_read") {
                    let Some(d) = d else {
                        return self.unsupported(inst, name);
                    };
                    let (v0, t0) = self.lds_load(p0, elem);
                    let (v1, t1) = self.lds_load(p1, elem);
                    let words = elem / 4;
                    for k in 0..words {
                        self.set_v(d.wrapping_add(k as u8), lane, (v0 >> (32 * k)) as u32, t0 | at, 0);
                        self.set_v(d.wrapping_add((words + k) as u8), lane, (v1 >> (32 * k)) as u32, t1 | at, 0);
                    }
                } else if name.starts_with("ds_write") {
                    let (Some(x0), Some(x1)) = (x0, x1) else {
                        return self.unsupported(inst, name);
                    };
                    for (p, x) in [(p0, x0), (p1, x1)] {
                        let (lo, lt) = self.vr(lane, x);
                        let (hi, ht) = if wide { self.vr(lane, x.wrapping_add(1)) } else { (0, 0) };
                        self.lds_store(p, u64::from(lo) | u64::from(hi) << 32, elem, lt | ht | at | et);
                    }
                } else {
                    return self.unsupported(inst, name);
                }
                continue;
            }
            let p = base.wrapping_add(off16);
            if name.starts_with("ds_read") {
                let Some(d) = d else {
                    return self.unsupported(inst, name);
                };
                let (bytes, signed) = match narrow_bytes(name) {
                    Some(n) => n,
                    None => (4 * dwords_of(name), false),
                };
                if bytes > 8 {
                    for k in 0..bytes / 4 {
                        let (v, t) = self.lds_load(p.wrapping_add(4 * k as u32), 4);
                        self.set_v(d.wrapping_add(k as u8), lane, v as u32, t | at, 0);
                    }
                    continue;
                }
                let (v, t) = self.lds_load(p, bytes);
                let mut value = v as u32;
                if signed && bytes == 1 {
                    value = value as u8 as i8 as i32 as u32;
                } else if signed && bytes == 2 {
                    value = value as u16 as i16 as i32 as u32;
                }
                if name.contains("_d16") {
                    let (old, ot) = self.vr(lane, d);
                    value = if name.ends_with("_hi") { old & 0xFFFF | value << 16 } else { old & 0xFFFF_0000 | value & 0xFFFF };
                    self.set_v(d, lane, value, t | at | plain(ot), 0);
                } else {
                    self.set_v(d, lane, value, t | at, 0);
                    if bytes == 8 {
                        self.set_v(d.wrapping_add(1), lane, (v >> 32) as u32, t | at, 0);
                    }
                }
                continue;
            }
            if name.starts_with("ds_write") {
                let Some(x) = x0 else {
                    return self.unsupported(inst, name);
                };
                let bytes = match narrow_bytes(name) {
                    Some((n, _)) => n,
                    None => 4 * dwords_of(name),
                };
                if bytes <= 2 {
                    let (value, vt) = self.vr(lane, x);
                    let value = if name.ends_with("_hi") { value >> 16 } else { value };
                    self.lds_store(p, u64::from(value), bytes, vt | at | et);
                } else {
                    for k in 0..bytes / 4 {
                        let (value, vt) = self.vr(lane, x.wrapping_add(k as u8));
                        self.lds_store(p.wrapping_add(4 * k as u32), u64::from(value), 4, vt | at | et);
                    }
                }
                continue;
            }
            let Some(x) = x0 else {
                return self.unsupported(inst, name);
            };
            let returns = name.contains("_rtn");
            let stem = name.strip_prefix("ds_").unwrap_or(name);
            let stem = stem.rsplit_once('_').map_or(stem, |(s, _)| s);
            let stem = stem.trim_end_matches("_rtn");
            let (old, ot) = self.lds_load(p, elem);
            let (lo, lt) = self.vr(lane, x);
            let (hi, ht) = if wide { self.vr(lane, x.wrapping_add(1)) } else { (0, 0) };
            let value = u64::from(lo) | u64::from(hi) << 32;
            let second = x1.map(|r| self.vr(lane, r));
            let key = match stem {
                "wrxchg" => "atomic_swap".to_string(),
                "cmpst" => "atomic_cmpswap".to_string(),
                "min_i" => "atomic_smin".to_string(),
                "max_i" => "atomic_smax".to_string(),
                "min_u" => "atomic_umin".to_string(),
                "max_u" => "atomic_umax".to_string(),
                other => format!("atomic_{other}"),
            };
            let key = match (stem, name.rsplit('_').next()) {
                ("min" | "max", Some(ty)) => format!(
                    "atomic_{}{stem}",
                    if ty.starts_with('f') {
                        "f"
                    } else if ty.starts_with('i') {
                        "s"
                    } else {
                        "u"
                    }
                ),
                _ => key,
            };
            let (operand, cmp) = if stem == "cmpst" { (second.map_or(0, |s| u64::from(s.0)), value) } else { (value, 0) };
            let Some(new) = atomic(&key, old, operand, cmp, wide) else {
                return self.unsupported(inst, name);
            };
            let t = ot | lt | ht | at | second.map_or(0, |s| s.1) | OPAQUE;
            self.lds_store(p, new, elem, t | et);
            if returns && let Some(d) = d {
                self.set_v(d, lane, old as u32, ot | at | OPAQUE, 0);
                if wide {
                    self.set_v(d.wrapping_add(1), lane, (old >> 32) as u32, ot | at | OPAQUE, 0);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_texels_decode_and_encode_by_the_tsharp_format() {
        let one = 1f32.to_bits();
        let f = |x: f32| x.to_bits();
        for (fmt, bits, channels) in [
            (20, 0x8123_4567u128, [0x8123_4567, 0, 0, 1]),
            (22, u128::from(f(-2.5)), [f(-2.5), 0, 0, one]),
            (29, 0xbc00_3800, [f(0.5), f(-1.0), 0, one]),
            (30, 0x3c0 | 0x380 << 11 | 0x200 << 22, [one, f(0.5), f(2.0), one]),
            (42, 0x40ff_8000, [0, f(128.0 / 255.0), one, f(64.0 / 255.0)]),
            (57, 0x4000_3c00_b800_0000, [0, f(-0.5), one, f(2.0)]),
            (63, u128::from(f(4.0)) << 96 | u128::from(f(3.0)) << 64 | u128::from(f(2.0)) << 32 | u128::from(one), [one, f(2.0), f(3.0), f(4.0)]),
            (67, 0x601b_ea07, [f(7.0 / 4096.0), f(501.0 / 4096.0), f(6.0 / 4096.0), one]),
        ] {
            let (format, bytes) = image_format(fmt).unwrap();
            assert_eq!(bytes * 8, format.widths.iter().sum::<u32>() as usize, "format {fmt}");
            assert_eq!(decode_texel(format, bits).map(|c| c.0), channels, "format {fmt} decodes");
            assert_eq!(encode_texel(format, channels).0, bits, "format {fmt} encodes");
        }
        let (rgb9e5, _) = image_format(67).unwrap();
        assert_eq!(encode_texel(rgb9e5, [f(-1.0), f(f32::NAN), 0, 0]).0, 0, "RGB9E5 stores nothing below 0");
        assert!(image_format(132).is_none());
    }

    #[test]
    fn image_loads_and_stores_go_through_a_host_that_holds_images() {
        use super::super::{EXEC, Host, Machine, Program, Wave};

        struct Images {
            rgb9e5: [u32; 8],
            stored: Vec<(usize, usize, u64, u32, u32, Vec<u8>)>,
            loaded: Vec<(usize, u32)>,
        }
        impl Host for Images {
            fn read(&mut self, _addr: u64, _out: &mut [u8]) -> bool {
                false
            }
            fn holds_images(&self) -> bool {
                true
            }
            fn texel(&mut self, base: u64, x: u32, y: u32, out: &mut [u8]) -> bool {
                if base != 0x12_3456_7800 {
                    return false;
                }
                out.copy_from_slice(&self.rgb9e5[(y * 4 + x) as usize].to_le_bytes());
                true
            }
            fn store_texel(&mut self, offset: usize, lane: usize, base: u64, x: u32, y: u32, bytes: &[u8]) {
                self.stored.push((offset, lane, base, x, y, bytes.to_vec()));
            }
            fn loaded(&mut self, lane: usize, dword: u32) {
                self.loaded.push((lane, dword));
            }
        }
        let tsharp = |base: u64, fmt: u32| [(base >> 8) as u32, (base >> 40) as u32 & 0xff | fmt << 20 | 3 << 30, 1 << 14, 4 | 5 << 3 | 6 << 6 | 1 << 9];
        let mimg = |op: u32, dmask: u32, vdata: u32, vaddr: u32, srsrc: u32, a16: bool| {
            [0xF000_0000 | op << 18 | dmask << 8 | 1 << 3, vaddr | vdata << 8 | (srsrc / 4) << 16 | u32::from(a16) << 30]
        };
        let code: Vec<u8> = [
            mimg(0, 0xf, 4, 0, 8, false),  // image_load v[4:7], v[0:1], s[8:15] dmask:0xf
            mimg(0, 0x6, 10, 2, 8, true),  // image_load v[10:11], v2, s[8:15] dmask:0x6 a16
            mimg(8, 0x1, 12, 0, 16, false), // image_store v12, v[0:1], s[16:23]
        ]
        .into_iter()
        .flatten()
        .chain([0xBF81_0000])
        .flat_map(u32::to_le_bytes)
        .collect();
        let program = Program::new(&code, false).unwrap();
        assert_eq!(program.insts.iter().map(|i| i.name().unwrap()).collect::<Vec<_>>(), ["image_load", "image_load", "image_store", "s_endpgm"]);
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = 0b11;
        wave.s[8..12].copy_from_slice(&tsharp(0x12_3456_7800, 67));
        wave.s[16..20].copy_from_slice(&tsharp(0xab_cdef_0000, 20));
        (wave.v[0][0], wave.v[1][0], wave.v[2][0], wave.v[12][0]) = (3, 1, 3 | 1 << 16, 0x601b_ea07);
        (wave.v[0][1], wave.v[1][1], wave.v[2][1], wave.v[12][1]) = (4, 0, 4, 7);
        for r in [4, 5, 6, 7, 10, 11] {
            wave.v[r][1] = 0xdead_beef;
        }
        let mut host = Images { rgb9e5: [0; 8], stored: Vec::new(), loaded: Vec::new() };
        host.rgb9e5[7] = 0x601b_ea07;
        let mut m = Machine::new(&program, wave, &mut host);
        m.run().unwrap();
        let lane = |r: usize, l: usize| m.wave.v[r][l];
        let f = |x: f32| x.to_bits();
        assert_eq!([4, 5, 6, 7].map(|r| lane(r, 0)), [f(7.0 / 4096.0), f(501.0 / 4096.0), f(6.0 / 4096.0), f(1.0)]);
        assert_eq!([10, 11].map(|r| lane(r, 0)), [f(501.0 / 4096.0), f(6.0 / 4096.0)], "dmask 0x6 packs y and z");
        assert_eq!([4, 5, 6, 7, 10, 11].map(|r| lane(r, 1)), [0; 6], "outside the image reads 0");
        assert_eq!(m.fx.side, [0; 64], "a store through the host is not hashed");
        drop(m);
        assert_eq!(host.stored, [(0x10, 0, 0xab_cdef_0000, 3, 1, 0x601b_ea07u32.to_le_bytes().to_vec())]);
        assert_eq!(host.loaded.len(), 12, "each lane's six loaded dwords are kept, in order");
        assert_eq!(host.loaded[..5], [(0, f(7.0 / 4096.0)), (0, f(501.0 / 4096.0)), (0, f(6.0 / 4096.0)), (0, f(1.0)), (1, 0)]);

        struct Fed(Vec<u32>);
        impl Host for Fed {
            fn read(&mut self, _addr: u64, _out: &mut [u8]) -> bool {
                false
            }
            fn recorded(&mut self, _lane: usize) -> Option<u32> {
                (!self.0.is_empty()).then(|| self.0.remove(0))
            }
        }
        let mut wave = Wave::new(0);
        wave.s[usize::from(EXEC)] = 0b1;
        let mut fed = Fed(vec![11, 22, 33, 44]);
        let mut m = Machine::new(&program, wave, &mut fed);
        m.run().unwrap();
        assert_eq!([4, 5, 6, 7].map(|r| m.wave.v[r][0]), [11, 22, 33, 44]);
        drop(m);
        assert!(fed.0.is_empty(), "the second load finds nothing left and hashes");
    }

    #[test]
    fn d16_loads_saturate_integers_and_narrow_floats_toward_zero() {
        // buffer_load_format_d16_x on GFX1036: element, width, kind, the low half loaded.
        for (element, width, kind, loaded) in [
            (0x7c00_fc00, 32, 6, 0x7bff),
            (0x477f_ff00, 32, 6, 0x7bff),
            (0xfdfb, 16, 6, 0xfdfb),
            (0xfdff, 16, 6, 0xfdff),
            (0xffff, 16, 2, 0x7bff),
            (0x0001_0000, 32, 4, 0xffff),
            (0x0000_8000, 32, 5, 0x7fff),
            // GFX1201: a SCALED integer rounds to nearest.
            (0x7fff, 16, 2, 0x7800),
            (0x477f, 16, 2, 0x7478),
        ] {
            let (value, _) = decode_channel(element, width, kind);
            assert_eq!(d16_load_half(value, kind), loaded, "element {element:08x}");
        }
    }

    #[test]
    fn typed_float16_stores_truncate_and_keep_nan_payload_bits() {
        // Raw destination half words read from R16_FLOAT and RGBA16_FLOAT on GFX1036.
        for (input, expected) in [
            (0x3f80_3000, 0x3c01), (0xbeff_ffff, 0xb7ff),
            (0x477f_f000, 0x7bff), (0x7f80_0000, 0x7c00),
            (0x7f81_8000, 0x7c0c), (0xffc1_8100, 0xfe0c),
            (0x7f80_0001, 0x7c01), (0xff80_0001, 0xfc01),
            (0x3380_0000, 0x0001), (0x8000_0000, 0x8000),
        ] {
            assert_eq!(encode_channel(input, 16, 6), (expected, 0), "input {input:08x}");
        }
        for raw in 0..=u16::MAX {
            assert_eq!(typed_store_half(f16_to_f32(raw).to_bits()), raw);
        }
    }

    #[test]
    fn packed_small_float_stores_drop_negatives_and_truncate() {
        // Channels of words an RX 9070 XT's typed store wrote into 10_11_11_FLOAT and
        // 11_11_10_FLOAT (pengvin-gpu's typed_buffer_accesses_on_the_card_match_the_translation).
        for (input, width, expected) in [
            (0x3f80_0000, 11, 0x3c0), (0xbf80_0000, 11, 0), (0x3f00_0000, 10, 0x1c0),
            (0xc700_0100, 11, 0), (0x447f_e000, 11, 0x63f), (0x4480_0000, 10, 0x320),
            (0x3b81_0205, 11, 0x1c0), (0xbb81_0205, 11, 0), (0x3c41_8305, 10, 0x110),
            (0x3f80_0000, 10, 0x1e0), (0x3f00_0000, 11, 0x380), (0x4480_0000, 11, 0x640),
            (0x3b81_0205, 10, 0x0e0), (0x3c41_8305, 11, 0x220),
        ] {
            assert_eq!(encode_channel(input, width, 6), (expected, 0), "input {input:08x}, {width} bits");
        }
        // X of 10_11_11_FLOAT (36, 11 bits) and 11_11_10_FLOAT (43, 10 bits) on GFX1036:
        // 1.0 stored 3c0 and 1e0, and -1, -1.5, -2.5 and -32769 stored 0 in both.
        for width in [11, 10] {
            for input in [-1.0f32, -1.5, -2.5, -32769.0] {
                assert_eq!(encode_channel(input.to_bits(), width, 6), (0, 0), "input {input}, {width} bits");
            }
        }
        assert_eq!(encode_channel(1.0f32.to_bits(), 11, 6), (0x3c0, 0));
        assert_eq!(encode_channel(1.0f32.to_bits(), 10, 6), (0x1e0, 0));
        assert_eq!(encode_channel(0x8000_0000, 11, 6), (0, 0));
        // Not measured on RDNA2, so OPAQUE: -Inf as other negatives, Inf and NaN as the half rule has them.
        for (input, width, expected) in [
            (0xff80_0000, 10, 0), (0x7f80_0000, 11, 0x7c0), (0x7f80_0000, 10, 0x3e0),
            (0x7fc0_0000, 11, 0x7e0), (0x7f80_0001, 11, 0x7c1), (0xffc0_0000, 10, 0x3f0),
        ] {
            assert_eq!(encode_channel(input, width, 6), (expected, OPAQUE), "input {input:08x}, {width} bits");
        }
        assert_eq!(encode_channel(0x7f7f_ffff, 11, 6), (0x7bf, 0));
    }

    #[test]
    fn scaled_stores_convert_as_normalized_ones() {
        // buffer_store_format_x on GFX1036: 16_USCALED stored what 16_UNORM did and
        // 16_SSCALED what 16_SNORM did, bit for bit; the words, by input.
        for (input, unorm, snorm) in [
            (-1.0f32, 0x0000, 0x8001),
            (-0.5, 0x0000, 0xc000),
            (0.25, 0x4000, 0x2000),
            (0.5, 0x8000, 0x4000),
            (2.0, 0xffff, 0x7fff),
        ] {
            assert_eq!(encode_channel(input.to_bits(), 16, 2), (unorm, APPROX), "16_USCALED {input}");
            assert_eq!(encode_channel(input.to_bits(), 16, 3), (snorm, APPROX), "16_SSCALED {input}");
        }
        // The rest of that measurement's inputs and more, at every SCALED width, against NORM.
        for input in [-1.0f32, -0.5, -0.25, 0.0, 0.25, 0.5, 0.75, 1.0, 2.0, 1000.0, -1000.0, f32::NAN] {
            for width in [2, 8, 10, 11, 16] {
                assert_eq!(encode_channel(input.to_bits(), width, 2), encode_channel(input.to_bits(), width, 0), "USCALED {input}, {width} bits");
                assert_eq!(encode_channel(input.to_bits(), width, 3), encode_channel(input.to_bits(), width, 1), "SSCALED {input}, {width} bits");
            }
        }
    }

    #[test]
    fn normalized_store_rounds_the_exact_product_away_on_ties() {
        // Native 0.3f32 * 65535 rounds up. Rounding the product to f32 first
        // makes it exactly 19660.5 and a second nearest-even round rounds down.
        for (value, width, kind, native) in [
            (0.3f32.to_bits(), 16, 0, 19661),
            (0.3f32.to_bits(), 8, 0, 77),
            (0.5f32.to_bits(), 8, 0, 128),
            (0.5f32.to_bits(), 16, 1, 16384),
            ((-0.5f32).to_bits(), 16, 1, 0xc000),
            ((-0.5f32).to_bits(), 2, 1, 3),
            (0x7f80_0001, 16, 1, 0),
            (0xffc0_0000, 8, 0, 0),
            (f32::INFINITY.to_bits(), 16, 0, 65535),
            (f32::NEG_INFINITY.to_bits(), 16, 1, 0x8001),
        ] {
            assert_eq!(encode_channel(value, width, kind).0, native, "input {value:08x}, {width} bits, kind {kind}");
        }
    }

    #[test]
    fn mubuf_mode0_bounds_exclude_soffset() {
        use super::super::{EXEC, Host, Machine, Program, Wave};

        struct Seeded {
            base: u64,
            bytes: Vec<u8>,
        }

        impl Host for Seeded {
            fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
                let Some(rel) = addr.checked_sub(self.base) else { return false };
                let rel = rel as usize;
                if rel.checked_add(out.len()).is_none_or(|end| end > self.bytes.len()) {
                    return false;
                }
                out.copy_from_slice(&self.bytes[rel..rel + out.len()]);
                true
            }
        }

        const BASE: u64 = 0x1000_0000;
        let mut bytes = vec![0u8; 256];
        for off in (0..bytes.len()).step_by(4) {
            bytes[off..off + 4].copy_from_slice(&(0x5eed_0000u32 | off as u32).to_le_bytes());
        }

        struct Case {
            label: &'static str,
            oob: u32,
            stride: u32,
            records: u32,
            soffset: u32,
            idxen: bool,
            offen: bool,
            vindex: u32,
            voffset: u32,
            offset: u16,
            expected: [u32; 2],
        }

        let cases = [
            Case { label: "row1 mode0 imm 0", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 0, expected: [0x5eed_0020, 0x5eed_0024] },
            Case { label: "row2 mode0 imm 12", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 12, expected: [0x5eed_002c, 0x0000_0000] },
            Case { label: "row3 mode0 imm 16", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 16, expected: [0x0000_0000, 0x0000_0000] },
            Case { label: "row4 mode0 voffset 12", oob: 0, stride: 16, records: 4, soffset: 32, idxen: false, offen: true, vindex: 0, voffset: 12, offset: 0, expected: [0x5eed_002c, 0x0000_0000] },
            Case { label: "row5 mode0 voffset 12 index 1", oob: 0, stride: 16, records: 4, soffset: 32, idxen: true, offen: true, vindex: 1, voffset: 12, offset: 0, expected: [0x5eed_003c, 0x0000_0000] },
            Case { label: "row6a mode0 voffset 12 index 4", oob: 0, stride: 16, records: 4, soffset: 32, idxen: true, offen: true, vindex: 4, voffset: 12, offset: 0, expected: [0x0000_0000, 0x0000_0000] },
            Case { label: "row6b mode0 zero records no index", oob: 0, stride: 16, records: 0, soffset: 32, idxen: false, offen: true, vindex: 0, voffset: 12, offset: 0, expected: [0x0000_0000, 0x0000_0000] },
            Case { label: "row7 mode3 extent 36 imm 0", oob: 3, stride: 0, records: 36, soffset: 32, idxen: false, offen: false, vindex: 0, voffset: 0, offset: 0, expected: [0x5eed_0020, 0x0000_0000] },
            // Not measured on the card: keeps this path consistent with the SPIR-V `within` when
            // the mode-0 offset wraps. How the card bounds a wrapped dword is open.
            Case { label: "offline mode0 voffset wraps", oob: 0, stride: 16, records: 4, soffset: 4, idxen: false, offen: true, vindex: 0, voffset: 0xffff_fffc, offset: 0, expected: [0x0000_0000, 0x0000_0000] },
        ];

        for wave64 in [false, true] {
            let mut failures = Vec::new();
            for case in &cases {
                let w0 = 0xE034_0000
                    | (u32::from(case.idxen) << 13)
                    | (u32::from(case.offen) << 12)
                    | u32::from(case.offset & 0x0FFF);
                let w1 = (10u32 << 24) | (1u32 << 16) | (4u32 << 8) | 2u32;
                let code: Vec<u8> = [w0, w1, 0xBF81_0000].into_iter().flat_map(u32::to_le_bytes).collect();
                let program = Program::new(&code, wave64).unwrap();
                assert_eq!(program.insts[0].name(), Some("buffer_load_dwordx2"));

                let mut wave = Wave::new(0);
                wave.s[usize::from(EXEC)] = u32::MAX;
                wave.s[usize::from(EXEC) + 1] = if wave64 { u32::MAX } else { 0 };
                wave.s[4] = BASE as u32;
                wave.s[5] = ((BASE >> 32) as u32 & 0xFFFF) | ((case.stride & 0x3FFF) << 16);
                wave.s[6] = case.records;
                wave.s[7] = case.oob << 28;
                wave.s[10] = case.soffset;
                match (case.idxen, case.offen) {
                    (true, true) => {
                        wave.v[2][0] = case.vindex;
                        wave.v[3][0] = case.voffset;
                    }
                    (true, false) => wave.v[2][0] = case.vindex,
                    (false, true) => wave.v[2][0] = case.voffset,
                    (false, false) => {}
                }
                wave.v[4][0] = 0xdead_beef;
                wave.v[5][0] = 0xdead_beef;

                let mut host = Seeded { base: BASE, bytes: bytes.clone() };
                let mut m = Machine::new(&program, wave, &mut host);
                m.run().unwrap();
                let got = [m.wave.v[4][0], m.wave.v[5][0]];
                if got != case.expected {
                    failures.push(format!(
                        "{} (wave{}): got [{:08x}, {:08x}], expected [{:08x}, {:08x}]",
                        case.label,
                        if wave64 { 64 } else { 32 },
                        got[0],
                        got[1],
                        case.expected[0],
                        case.expected[1],
                    ));
                }
            }
            assert!(
                failures.is_empty(),
                "{}/{} cases failed in wave{}:\n{}",
                failures.len(),
                cases.len(),
                if wave64 { 64 } else { 32 },
                failures.join("\n"),
            );
        }
    }

    /// A stride of 0 with an index, by OOB_SELECT, and ADD_TID_ENABLE with and without one: the
    /// rules the card's own instructions follow on GFX12 (`native_buffer_bounds_and_addressing_
    /// follow_the_interpreter`. With a stride of 0 the index adds nothing to the address,
    /// and only OOB_SELECT 0 and 1 check it; ADD_TID adds the lane to the index, which is then
    /// checked as an index even without IDXEN.
    #[test]
    fn a_zero_stride_index_and_add_tid_follow_oob_select() {
        use super::super::{EXEC, Host, Machine, Program, Wave};

        struct Words(u64);
        impl Host for Words {
            fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
                let at = addr - self.0;
                for (k, byte) in out.iter_mut().enumerate() {
                    *byte = (0x5eed_0000 | ((at as u32 + k as u32) & !3)).to_le_bytes()[(at as usize + k) % 4];
                }
                true
            }
        }
        const BASE: u64 = 0x1000_0000;
        type Case = (u32, u32, u32, bool, bool, [Option<u32>; 4]);
        let cases: [Case; 9] = [
            (0, 0, 8, false, true, [None; 4]),
            (1, 0, 3, false, true, [Some(0), Some(0), None, None]),
            (2, 0, 1, false, true, [Some(0); 4]),
            (2, 0, 0, false, true, [None; 4]),
            (3, 0, 4, false, true, [Some(0); 4]),
            (3, 0, 3, false, true, [None; 4]),
            (1, 16, 3, true, false, [Some(0), Some(16), Some(32), None]),
            (0, 16, 4, true, true, [Some(16), Some(48), None, None]),
            (3, 16, 4, true, true, [Some(16), Some(48), Some(80), Some(112)]),
        ];
        for (k, &(oob, stride, records, add_tid, idxen, expected)) in cases.iter().enumerate() {
            // buffer_load_dword v4, v2, s[4:7], 0 [idxen]
            let w0 = 0xE030_0000 | u32::from(idxen) << 13;
            let code: Vec<u8> = [w0, 0x8001_0402, 0xBF81_0000].into_iter().flat_map(u32::to_le_bytes).collect();
            let program = Program::new(&code, true).unwrap();
            let mut wave = Wave::new(0);
            wave.s[usize::from(EXEC)] = 0xF;
            wave.s[4] = BASE as u32;
            wave.s[5] = stride << 16;
            wave.s[6] = records;
            wave.s[7] = u32::from(add_tid) << 23 | oob << 28;
            for lane in 0..4 {
                wave.v[2][lane] = lane as u32 + 1;
                wave.v[4][lane] = 0xdead_beef;
            }
            let mut host = Words(BASE);
            let mut m = Machine::new(&program, wave, &mut host);
            m.run().unwrap();
            let got: [u32; 4] = std::array::from_fn(|lane| m.wave.v[4][lane]);
            let want = expected.map(|at| at.map_or(0, |at| 0x5eed_0000 | at));
            assert_eq!(got, want, "case {k}");
        }
    }

    /// OOB_SELECT 3 takes dword k of a buffer access at byte offset `off` as in range when
    /// `off + 4 * (k + 1) <= num_records` in one widened addition, as the SPIR-V `within` does
    /// (spirv/mem.rs) and mode 0 here does: an offset near 2^32 does not wrap a later dword's
    /// check back into range, and no dword is read or written past `va + num_records`.
    #[test]
    fn oob_select_3_checks_each_dword_of_a_wide_access_unwrapped() {
        use super::super::{EXEC, Host, Machine, Program, Wave};

        const BASE: u64 = 0x1000_0000;
        /// The dword at `at`: its offset from `BASE`, the low 12 bits and bits 32-35, so a dword
        /// 4 GiB on reads a value of its own.
        fn word(at: u64) -> u32 {
            let rel = at.wrapping_sub(BASE);
            0x5eed_0000 | rel as u32 & 0xFFF | ((rel >> 32) as u32 & 0xF) << 12
        }
        struct Everywhere;
        impl Host for Everywhere {
            fn read(&mut self, addr: u64, out: &mut [u8]) -> bool {
                for (k, byte) in out.iter_mut().enumerate() {
                    let at = addr.wrapping_add(k as u64);
                    *byte = word(at & !3).to_le_bytes()[(at % 4) as usize];
                }
                true
            }
        }
        // buffer_{load,store}_dwordxN v[4:], off, s[4:7], s10: num_records 8, the offset in s10.
        let forms = [
            (0xE034_0000u32, "buffer_load_dwordx2", 2usize),
            (0xE038_0000, "buffer_load_dwordx4", 4),
            (0xE074_0000, "buffer_store_dwordx2", 2),
            (0xE078_0000, "buffer_store_dwordx4", 4),
        ];
        for (w0, name, n) in forms {
            for off in [0xFFFF_FFFCu32, 4, 8, 0] {
                let words = [w0, 10 << 24 | 1 << 16 | 4 << 8, 0xBF81_0000];
                let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
                let program = Program::new(&code, false).unwrap();
                assert_eq!(program.insts[0].name(), Some(name));
                let mut wave = Wave::new(0);
                wave.s[usize::from(EXEC)] = 1;
                wave.s[4] = BASE as u32;
                wave.s[5] = (BASE >> 32) as u32;
                wave.s[6] = 8;
                wave.s[7] = 3 << 28;
                wave.s[10] = off;
                for k in 0..4 {
                    wave.v[4 + k][0] = 0xdead_beef;
                }
                let mut host = Everywhere;
                let mut m = Machine::new(&program, wave, &mut host);
                m.run().unwrap();
                // The dwords in range: `off + 4 * (k + 1) <= 8` in 64 bits.
                let fits: Vec<usize> = (0..n)
                    .filter(|&k| u64::from(off) + 4 * k as u64 + 4 <= 8)
                    .collect();
                let at = |k: usize| BASE + u64::from(off) + 4 * k as u64;
                let what = format!("{name} at {off:#x}");
                if name.contains("_load_") {
                    let got: Vec<u32> = (0..n).map(|k| m.wave.v[4 + k][0]).collect();
                    let want: Vec<u32> = (0..n)
                        .map(|k| if fits.contains(&k) { word(at(k)) } else { 0 })
                        .collect();
                    assert!(
                        got == want,
                        "{what}: loaded {got:x?}, want each dword or 0: {want:x?}"
                    );
                } else {
                    let got: Vec<u64> = m.fx.writes.keys().copied().collect();
                    let want: Vec<u64> = fits
                        .iter()
                        .flat_map(|&k| (0..4).map(move |b| at(k) + b))
                        .collect();
                    assert!(got == want, "{what}: wrote {got:x?}, want {want:x?}");
                }
                for &(_, addr, _) in &m.fx.loads {
                    assert!(
                        (BASE..=BASE + 4).contains(&addr),
                        "{what} reads {addr:#x}, past va + 8"
                    );
                }
            }
        }
    }
}
