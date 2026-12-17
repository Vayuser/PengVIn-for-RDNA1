use pengvin_shader::HostGfx;

use super::{ImageSlotWords, to_vk_sampler_desc};
use crate::d3d12x::backend::{
    self, NativeImageHandle, SamplerDesc, VK_IMAGE_LAYOUT_GENERAL,
    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_NULL_HANDLE, VkFormat, VkImageView, VkSampler,
};
use crate::d3d12x::textures::{self, ImageViewKey};
use crate::resource::{self, ResourceDesc};
use crate::vk::VkContext;
use crate::vk::ffi::{VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE, VkDescriptorSetLayout};

const RAW_BUFFER_FLAG: u32 = 1;
const STRUCTURE_VIEW: u32 = 11;
const SPACE_END: u64 = 1 << 37;

const SSHARP_TRUNC_COORD: u32 = 1 << 27;
const SSHARP_DISABLE_CUBE_WRAP: u32 = 1 << 28;
/// Bits 29..30 of GFX10 `S#` word 0 (`FILTER_MODE`: weighted / min / max).
const SSHARP_FILTER_MODE: u32 = 3 << 29;
/// Bits 26..27 of GFX10 `S#` word 2 (`MIP_FILTER`: none / point / linear).
const SSHARP_MIP_FILTER: u32 = 3 << 26;

pub(crate) struct NativeDescriptors {
    ctx: &'static VkContext,
    host_gfx: HostGfx,
}

impl NativeDescriptors {
    pub(crate) fn new(ctx: &'static VkContext, host_gfx: HostGfx) -> Self {
        Self { ctx, host_gfx }
    }

    pub(crate) fn host_gfx(&self) -> HostGfx {
        self.host_gfx
    }

    pub(crate) fn set_layouts(&self) -> &[VkDescriptorSetLayout] {
        &[]
    }

    pub(crate) fn sampled_image_tsharp(&self, view: VkImageView) -> Option<[u32; 8]> {
        if view == VK_NULL_HANDLE || !self.ctx.descriptors().is_supported() {
            return None;
        }
        Some(
            self.ctx
                .sampled_image_tsharp(view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL as i32),
        )
    }

    pub(crate) fn storage_image_tsharp(&self, view: VkImageView) -> Option<[u32; 8]> {
        if view == VK_NULL_HANDLE || !self.ctx.descriptors().is_supported() {
            return None;
        }
        Some(
            self.ctx
                .storage_image_tsharp(view, VK_IMAGE_LAYOUT_GENERAL as i32),
        )
    }

    pub(crate) fn zero_image_slot(
        &self,
        res: &ResourceDesc,
        key: ImageViewKey,
    ) -> Option<ImageSlotWords> {
        let view = textures::zero_view(res, key)?;
        let words = self.sampled_image_tsharp(view)?;
        Some(ImageSlotWords {
            slot: self.host_gfx.title_tsharp(words),
        })
    }

    pub(crate) fn sampled_image_slot(
        &self,
        view: VkImageView,
        _key: ImageViewKey,
        _vk_format: VkFormat,
        _samples: u32,
    ) -> Option<ImageSlotWords> {
        let words = self.sampled_image_tsharp(view)?;
        Some(ImageSlotWords {
            slot: self.host_gfx.title_tsharp(words),
        })
    }

    pub(crate) fn storage_image_slot(
        &self,
        view: VkImageView,
        _atomic_view: Option<VkImageView>,
        _key: ImageViewKey,
        _vk_format: VkFormat,
        _samples: u32,
    ) -> Option<ImageSlotWords> {
        let words = self.storage_image_tsharp(view)?;
        Some(ImageSlotWords {
            slot: self.host_gfx.title_tsharp(words),
        })
    }

    pub(crate) fn sampler_slot(
        &self,
        desc: &SamplerDesc,
        fallback_ssharp: [u32; 4],
    ) -> (VkSampler, [u32; 4]) {
        let vk_desc = crate::vk::SamplerDesc {
            reduction_mode: VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE,
            ..to_vk_sampler_desc(desc)
        };
        match self.ctx.sampler_ssharp(&vk_desc) {
            Ok((sampler, ssharp)) if self.ctx.descriptors().is_supported() => {
                (sampler, merge_guest_ssharp_bits(ssharp, fallback_ssharp))
            }
            Ok((sampler, _)) => (sampler, fallback_ssharp),
            Err(_) => (VK_NULL_HANDLE, fallback_ssharp),
        }
    }

    pub(crate) fn resolve_uav_clear_image(
        &self,
        address: u64,
        primary: NativeImageHandle,
        cpu_handle: u64,
    ) -> NativeImageHandle {
        let descriptor_va = read_tsharp_base_va(cpu_handle);
        textures::twin_for_descriptor(address, primary.image, descriptor_va).unwrap_or(primary)
    }
}

#[inline]
pub(crate) fn patch_native_ssharp(mut ssharp: [u32; 4], fallback: [u32; 4]) -> [u32; 4] {
    const WORD0_MASK: u32 = SSHARP_DISABLE_CUBE_WRAP | SSHARP_FILTER_MODE;
    ssharp[0] = (ssharp[0] & !WORD0_MASK) | (fallback[0] & WORD0_MASK);
    ssharp[2] = (ssharp[2] & !SSHARP_MIP_FILTER) | (fallback[2] & SSHARP_MIP_FILTER);
    ssharp
}

#[inline]
pub(crate) fn merge_guest_ssharp_bits(ssharp: [u32; 4], fallback: [u32; 4]) -> [u32; 4] {
    let mut out = patch_native_ssharp(ssharp, fallback);
    out[0] = (out[0] & !SSHARP_TRUNC_COORD) | (fallback[0] & SSHARP_TRUNC_COORD);
    out
}

pub(crate) fn encode_cbv_vsharp(va: u64, size_in_bytes: u32) -> [u32; 4] {
    let q0 = va.wrapping_add(0x0010_0000_0000_0000);
    let q1 = u64::from(size_in_bytes.div_ceil(16)).wrapping_add(0x0002_403C_0000_0000);
    [q0 as u32, (q0 >> 32) as u32, q1 as u32, (q1 >> 32) as u32]
}

pub(crate) fn encode_raw_buffer_vsharp(va: u64, bytes: u32) -> [u32; 4] {
    [
        va as u32,
        (va >> 32) as u32 & 0xFFFF,
        bytes,
        0xFAC | (20 << 12) | (1 << 24) | (3 << 28),
    ]
}

pub(crate) fn encode_structured_buffer_vsharp(va: u64, num_records: u32, stride: u32) -> [u32; 4] {
    [
        va as u32,
        ((va >> 32) as u32 & 0xFFFF) | ((stride & 0x3FFF) << 16),
        num_records,
        0xFAC | (20 << 12) | (1 << 24) | (1 << 28),
    ]
}

pub fn encode_typed_buffer_vsharp(
    va: u64,
    num_records: u32,
    stride: u32,
    dxgi_format: u32,
    mapping: u32,
) -> [u32; 4] {
    let (gfx_fmt, selects) = dxgi_to_gfx10_buf_format(dxgi_format);
    let dst_sel = apply_component_mapping(selects, mapping);
    [
        va as u32,
        ((va >> 32) as u32 & 0xFFFF) | ((stride & 0x3FFF) << 16),
        num_records,
        dst_sel | (gfx_fmt << 12) | (1 << 24) | (1 << 28),
    ]
}

pub fn encode_vertex_buffer_vsharp(va: u64, size_in_bytes: u32, stride: u32) -> [u32; 4] {
    let num_records = if va == 0 {
        0
    } else if stride == 0 {
        size_in_bytes
    } else {
        size_in_bytes.div_ceil(stride)
    };
    let oob_select = if stride == 0 { 3u32 << 28 } else { 1u32 << 28 };
    [
        va as u32,
        ((va >> 32) as u32 & 0xFFFF) | ((stride & 0x3FFF) << 16),
        num_records,
        0xFAC | (22 << 12) | (1 << 24) | oob_select,
    ]
}

fn apply_component_mapping(base: [u32; 4], mapping: u32) -> u32 {
    let mut out = 0u32;
    for i in 0..4 {
        let sel = match (mapping >> (3 * i)) & 7 {
            0 => base[0],
            1 => base[1],
            2 => base[2],
            3 => base[3],
            4 => 0,
            5 => 1,
            _ => base[i],
        };
        out |= (sel & 7) << (3 * i);
    }
    out
}

/// DXGI format to the GFX10 buffer format (`V#` word 3 bits 12-18) and default channel selects
/// (4..7 = X..W, 0 = zero, 1 = one).
fn dxgi_to_gfx10_buf_format(dxgi: u32) -> (u32, [u32; 4]) {
    const XYZW: [u32; 4] = [4, 5, 6, 7];
    const XYZ1: [u32; 4] = [4, 5, 6, 1];
    const XY01: [u32; 4] = [4, 5, 0, 1];
    const X001: [u32; 4] = [4, 0, 0, 1];
    match dxgi {
        1 | 2 => (77, XYZW),
        3 => (75, XYZW),
        4 => (76, XYZW),
        5 | 6 => (74, XYZ1),
        7 => (72, XYZ1),
        8 => (73, XYZ1),
        9 | 10 => (71, XYZW),
        11 => (65, XYZW),
        12 => (69, XYZW),
        13 => (66, XYZW),
        14 => (70, XYZW),
        15 | 16 => (64, XY01),
        17 => (62, XY01),
        18 => (63, XY01),
        23 | 24 => (50, XYZW),
        25 => (54, XYZW),
        26 => (36, XYZ1),
        27..=29 => (56, XYZW),
        30 => (60, XYZW),
        31 => (57, XYZW),
        32 => (61, XYZW),
        33 | 34 => (29, XY01),
        35 => (23, XY01),
        36 => (27, XY01),
        37 => (24, XY01),
        38 => (28, XY01),
        39 | 41 => (22, X001),
        42 => (20, X001),
        43 => (21, X001),
        48 | 49 => (14, XY01),
        50 => (18, XY01),
        51 => (15, XY01),
        52 => (19, XY01),
        53 | 54 => (13, X001),
        56 => (7, X001),
        57 => (11, X001),
        58 => (8, X001),
        59 => (12, X001),
        60 | 61 => (1, X001),
        62 => (5, X001),
        63 => (2, X001),
        64 => (6, X001),
        87 | 88 | 90 | 91 => (56, [6, 5, 4, 7]),
        _ => (20, X001),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Inside,
    Above,
    /// Below the title's space (`start`), with a length: nothing is bound there, so a read through
    /// it faults instead of reading zero (#1733). A view at 0 with no length reads nothing and is not
    /// counted.
    Below,
}

fn reach(at: u64, len: u64, start: u64) -> Reach {
    if at >= SPACE_END {
        Reach::Above
    } else if at < start && len != 0 {
        Reach::Below
    } else {
        Reach::Inside
    }
}

/// `len` is the view's length in any unit; only whether it is 0 is read.
#[inline(always)]
pub(crate) fn warn_outside_space(what: &'static str, at: u64, len: u64, words: &[u32]) {
    let reach = reach(at, len, crate::um::SPACE.0 as u64);
    if reach != Reach::Inside {
        tell_outside_space(what, at, reach, words);
    }
}

#[cold]
#[inline(never)]
fn tell_outside_space(what: &'static str, at: u64, reach: Reach, words: &[u32]) {
    static TOLD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static BELOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let (counter, message) = match reach {
        Reach::Inside => return,
        Reach::Above => (&TOLD, "a view of memory the card cannot reach"),
        Reach::Below => (&BELOW, "a view below the title's space: a read through it faults"),
    };
    let times = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if times <= 16 || times.is_power_of_two() {
        tracing::error!(
            what,
            at = format_args!("{at:#x}"),
            words = format_args!("{words:x?}"),
            times,
            "{message}"
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BufferPublication {
    pub words: [u32; 8],
    pub va: u64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_buffer_view(
    address: u64,
    format: u32,
    first: u64,
    count: u32,
    stride: u32,
    flags: u32,
    mapping: u32,
    storage: bool,
) -> BufferPublication {
    warn_outside_space(
        "buffer view",
        address,
        u64::from(count),
        &[format, first as u32, (first >> 32) as u32, count, stride, flags],
    );
    if flags & RAW_BUFFER_FLAG != 0 {
        let va = address.wrapping_add(first.saturating_mul(4));
        let bytes = count.saturating_mul(4);
        return BufferPublication {
            words: widen(encode_raw_buffer_vsharp(va, bytes)),
            va,
        };
    }
    if stride != 0 && (format == 0 || flags & 2 == 0) {
        let va = address.wrapping_add(first.saturating_mul(u64::from(stride)));
        return BufferPublication {
            words: widen(encode_structured_buffer_vsharp(va, count, stride)),
            va,
        };
    }
    let elem = resource::element(format).map_or(4, |(bytes, _)| bytes as u32);
    let eff_stride = if stride != 0 { stride } else { elem };
    let va = address.wrapping_add(first.saturating_mul(u64::from(elem)));
    let _ = storage;
    BufferPublication {
        words: widen(encode_typed_buffer_vsharp(va, count, eff_stride, format, mapping)),
        va,
    }
}

#[inline]
pub(crate) fn widen(v: [u32; 4]) -> [u32; 8] {
    [v[0], v[1], v[2], v[3], 0, 0, 0, 0]
}

pub(crate) fn encode_structure_view(view: Option<&[u32; 10]>) -> Option<BufferPublication> {
    let v = view.filter(|v| v[1] == STRUCTURE_VIEW)?;
    let at = u64::from(v[4]) | u64::from(v[5]) << 32;
    if at == 0 {
        return Some(BufferPublication {
            words: [0; 8],
            va: 0,
        });
    }
    warn_outside_space("structure view", at, u64::from(u32::MAX), v);
    Some(BufferPublication {
        words: widen(encode_raw_buffer_vsharp(at, u32::MAX)),
        va: at,
    })
}

pub(crate) fn encode_offline_image_tsharp(
    address: u64,
    res: &ResourceDesc,
    key: ImageViewKey,
) -> [u32; 8] {
    let base256 = address >> 8;
    [
        base256 as u32,
        ((base256 >> 32) as u32 & 0xFF)
            | ((backend::dxgi_to_vk_format(key.dxgi_format) & 0x1FF) << 20)
            | (((res.width.saturating_sub(1)) as u32 & 3) << 30),
        (((res.width.saturating_sub(1)) as u32 >> 2) & 0xFFF)
            | ((res.height.saturating_sub(1) & 0x3FFF) << 14),
        0xFAC | (9 << 28),
        (res.depth_or_array_size.saturating_sub(1) as u32) & 0x1FFF,
        (key.base_layer & 0x1FFF) | ((key.base_mip & 0xF) << 20),
        0,
        0,
    ]
}

fn unsigned_fixed(v: f32, hi: f32) -> u32 {
    ((v.clamp(0.0, hi) * 256.0) as u32) & 0xFFF
}

fn signed_fixed(v: f32, lo: f32, hi: f32) -> u32 {
    ((v.clamp(lo, hi) * 256.0) as i32 as u32) & 0x3FFF
}

fn gfx10_addr_mode(m: u32) -> u32 {
    match m {
        2 => 1,
        3 => 2,
        4 => 6,
        5 => 3,
        _ => 0,
    }
}

fn gfx10_border(color: [f32; 4]) -> u32 {
    match color {
        [0.0, 0.0, 0.0, 1.0] => 1,
        [1.0, 1.0, 1.0, 1.0] => 2,
        _ => 0,
    }
}

pub(crate) fn encode_gfx10_ssharp(s: &SamplerDesc) -> [u32; 4] {
    s.warn_custom_border();
    let ratio = match s.anisotropy {
        0 | 1 => 0,
        2..=3 => 1,
        4..=7 => 2,
        8..=15 => 3,
        _ => 4,
    };
    let ratio = if s.mag >= 2 || s.min >= 2 { ratio } else { 0 };
    let compare = if s.compare == 0 {
        0
    } else {
        (s.compare - 1) & 7
    };
    let perf_mip = s.perf_mip.unwrap_or(if ratio != 0 { ratio + 6 } else { 0 });
    let bias_secondary = (s.bias_secondary.clamp(-2.0, 1.9375) * 16.0) as i32 as u32 & 0x3F;
    [
        gfx10_addr_mode(s.address[0])
            | (gfx10_addr_mode(s.address[1]) << 3)
            | (gfx10_addr_mode(s.address[2]) << 6)
            | (ratio << 9)
            | (compare << 12)
            | (u32::from(s.unnormalized) << 15)
            | ((ratio >> 1) << 16)
            | (ratio << 21)
            | (u32::from(s.truncate) << 27)
            | (u32::from(!s.cube_wrap) << 28)
            | ((s.mode & 3) << 29),
        unsigned_fixed(s.min_lod, 15.0)
            | (unsigned_fixed(s.max_lod, 15.0) << 12)
            | ((perf_mip & 0xF) << 24)
            | ((s.perf_z & 0xF) << 28),
        signed_fixed(s.bias, -32.0, 31.0)
            | (bias_secondary << 14)
            | ((s.mag & 3) << 20)
            | ((s.min & 3) << 22)
            | ((s.z & 3) << 24)
            | ((s.mip & 3) << 26)
            | (u32::from(s.aniso_override) << 29),
        gfx10_border(s.border) << 30,
    ]
}

pub(crate) fn decode_vsharp_range(v: [u32; 4]) -> Option<(u64, u64, u32)> {
    let base = u64::from(v[0]) | (u64::from(v[1] & 0xffff) << 32);
    let stride = (v[1] >> 16) & 0x3fff;
    let bytes = u64::from(v[2]) * u64::from(stride.max(1));
    (base != 0 && bytes != 0).then_some((base, bytes, stride.max(4)))
}

pub(crate) fn read_uav_buffer_range(descriptor: u64) -> Option<(u64, u64, u32)> {
    if descriptor == 0 {
        return None;
    }
    let v = unsafe { (descriptor as *const [u32; 4]).read_unaligned() };
    decode_vsharp_range(v)
}

#[inline]
pub(crate) fn decode_tsharp_base_va(w: [u32; 2]) -> u64 {
    (u64::from(w[0]) | (u64::from(w[1] & 0xff) << 32)) << 8
}

#[inline]
pub(crate) fn read_tsharp_base_va(handle: u64) -> u64 {
    if handle == 0 {
        return 0;
    }
    let w = unsafe { (handle as *const [u32; 2]).read_unaligned() };
    decode_tsharp_base_va(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::d3d12x::views::DEFAULT_MAPPING;

    #[test]
    fn a_view_below_the_title_space_with_a_length_is_told_apart() {
        const START: u64 = 4 << 20;
        assert_eq!(reach(0x14000, 16, START), Reach::Below);
        assert_eq!(reach(0, 1, START), Reach::Below);
        assert_eq!(reach(0, 0, START), Reach::Inside);
        assert_eq!(reach(START, 16, START), Reach::Inside);
        assert_eq!(reach(SPACE_END - 1, 16, START), Reach::Inside);
        assert_eq!(reach(SPACE_END, 0, START), Reach::Above);
    }

    #[test]
    fn cbv_vsharp_layout_matches_gfx10_contract() {
        let va = 0x0000_0001_2345_6780u64;
        let v = encode_cbv_vsharp(va, 257);
        assert_eq!(v[0], va as u32);
        assert_eq!(v[1], ((va >> 32) as u32) | (16 << 16));
        assert_eq!(v[2], 17);
        assert_eq!(v[3], 0x0002_403C);
    }

    #[test]
    fn raw_structured_and_typed_vsharp_roundtrip_range() {
        let va = 0x0000_0002_1000_0000u64;

        let raw = encode_raw_buffer_vsharp(va, 512);
        assert_eq!(decode_vsharp_range(raw), Some((va, 512, 4)));
        assert_eq!(raw[3] >> 28, 3);

        let structured = encode_structured_buffer_vsharp(va, 64, 32);
        assert_eq!(decode_vsharp_range(structured), Some((va, 64 * 32, 32)));
        assert_eq!(structured[3] >> 28, 1);

        let typed = encode_typed_buffer_vsharp(va, 128, 16, 2, DEFAULT_MAPPING);
        assert_eq!(decode_vsharp_range(typed), Some((va, 128 * 16, 16)));
        assert_eq!((typed[3] >> 12) & 0x7F, 77);
    }

    #[test]
    fn vertex_buffer_vsharp_handles_zero_va_and_zero_stride() {
        let zero = encode_vertex_buffer_vsharp(0, 1024, 16);
        assert_eq!(zero[2], 0);
        assert_eq!(decode_vsharp_range(zero), None);

        let va = 0x0000_0000_4000_0000u64;
        let unstrided = encode_vertex_buffer_vsharp(va, 256, 0);
        assert_eq!(unstrided[2], 256);
        assert_eq!(unstrided[3] >> 28, 3);

        let strided = encode_vertex_buffer_vsharp(va, 100, 32);
        assert_eq!(strided[2], 4);
        assert_eq!(strided[3] >> 28, 1);
    }

    #[test]
    fn encode_buffer_view_places_raw_structured_and_typed_views() {
        let base = 0x1000_0000u64;

        let raw = encode_buffer_view(base, 39, 4, 16, 0, RAW_BUFFER_FLAG, DEFAULT_MAPPING, false);
        assert_eq!(raw.va, base + 16);
        assert_eq!(raw.words[4..8], [0; 4]);

        let structured = encode_buffer_view(base, 0, 2, 10, 48, 0, DEFAULT_MAPPING, true);
        assert_eq!(structured.va, base + 96);

        let typed = encode_buffer_view(base, 2, 3, 8, 0, 0, DEFAULT_MAPPING, false);
        assert_eq!(typed.va, base + 48);
    }

    #[test]
    fn merge_guest_ssharp_bits_preserves_filter_mode_and_trunc_coord_only() {
        let driver = [0x07FF_FFFF, 0x1111_2222, 0x3333_4444, 0x5555_6666];
        let guest = [
            SSHARP_TRUNC_COORD | SSHARP_DISABLE_CUBE_WRAP | (2 << 29),
            0,
            1 << 26,
            0,
        ];
        let merged = merge_guest_ssharp_bits(driver, guest);
        assert_eq!(merged[0] & SSHARP_TRUNC_COORD, SSHARP_TRUNC_COORD);
        assert_eq!(merged[0] & SSHARP_DISABLE_CUBE_WRAP, SSHARP_DISABLE_CUBE_WRAP);
        assert_eq!((merged[0] >> 29) & 3, 2);
        assert_eq!((merged[2] >> 26) & 3, 1);
        let keep_mask0 = !(SSHARP_TRUNC_COORD | SSHARP_DISABLE_CUBE_WRAP | SSHARP_FILTER_MODE);
        assert_eq!(merged[0] & keep_mask0, driver[0] & keep_mask0);
        assert_eq!(merged[1], driver[1]);
        assert_eq!(merged[2] & !SSHARP_MIP_FILTER, driver[2] & !SSHARP_MIP_FILTER);
        assert_eq!(merged[3], driver[3]);
    }

    #[test]
    fn tsharp_base_va_roundtrips_with_offline_image_encoder() {
        let va = 0x0000_000A_BCDE_F000u64;
        let res = ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 128,
            height: 64,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: 28,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        };
        let key = ImageViewKey {
            dxgi_format: 28,
            view_type: 1,
            base_mip: 0,
            mip_count: 1,
            base_layer: 0,
            layer_count: 1,
            swizzle_mapping: DEFAULT_MAPPING,
            usage: 0,
            min_lod: 0,
            plane_slice: 0,
        };
        let words = encode_offline_image_tsharp(va, &res, key);
        assert_eq!(decode_tsharp_base_va([words[0], words[1]]), va);
    }
}
