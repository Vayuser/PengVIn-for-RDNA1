
use crate::d3d12x::backend::{self, NativeImageHandle, SamplerDesc, VkFormat, VkImageView};
use crate::d3d12x::descriptors::{self, ImageSlotWords, slot};
use crate::vk::ffi::{
    VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, VK_IMAGE_USAGE_SAMPLED_BIT,
    VK_IMAGE_USAGE_STORAGE_BIT,
};
use crate::d3d12x::textures::{self, ImageViewKey};
use crate::object::This;
use crate::resource::{self, ResourceDesc};

#[cfg(test)]
pub(crate) use crate::d3d12x::descriptors::{
    encode_cbv_vsharp, encode_gfx10_ssharp, encode_structured_buffer_vsharp,
};

const BUFFER: u32 = 1;
const TEXTURE_1D: u32 = 2;
const TEXTURE_3D: u32 = 4;

pub(crate) const DEFAULT_MAPPING: u32 = 0x1688;

pub(crate) const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
pub(crate) const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

fn read_words<const N: usize>(p: *const [u32; N]) -> Option<[u32; N]> {
    (!p.is_null()).then(|| unsafe { p.read_unaligned() })
}

fn last_slice(first: u32, count: u32, total: u32) -> u32 {
    if count == u32::MAX || first.saturating_add(count) > total {
        total.max(1).saturating_sub(first).max(1)
    } else {
        count.max(1)
    }
}

fn srv_min_lod(v: &[u32; 10]) -> f32 {
    let at = match v[1] {
        2 | 8 | 9 => 6,
        3 | 10 => 8,
        4 => 7,
        5 => 9,
        _ => return 0.0,
    };
    let clamp = f32::from_bits(v[at]);
    if clamp.is_finite() && clamp > 0.0 { clamp } else { 0.0 }
}

pub(super) fn total_mips(res: &ResourceDesc) -> u32 {
    if res.mip_levels == 0 {
        let max_dim = (res.width as u32).max(res.height.max(1));
        32 - max_dim.leading_zeros()
    } else {
        u32::from(res.mip_levels)
    }
}

pub(super) fn build_image_view_key(
    res: &ResourceDesc,
    view: Option<&[u32; 10]>,
    uav: bool,
) -> Option<ImageViewKey> {
    let total_mips = total_mips(res);
    let total_layers = u32::from(res.depth_or_array_size.max(1));
    let default_view_type = match (res.dimension, total_layers > 1) {
        (TEXTURE_1D, false) => 0,
        (TEXTURE_1D, true) => 4,
        (TEXTURE_3D, _) => 2,
        (_, false) => 1,
        (_, true) => 5,
    };

    let (dxgi_fmt, view_type, base_mip, mip_count, base_layer, layer_count, mapping, plane_slice) = match view {
        None => (
            res.format,
            default_view_type,
            0,
            total_mips,
            0,
            if res.dimension == TEXTURE_3D { 1 } else { total_layers },
            DEFAULT_MAPPING,
            0,
        ),
        Some(v) if !uav => {
            let m = v[2];
            match v[1] {
                2 => (v[0], 0, v[4], last_slice(v[4], v[5], total_mips), 0, 1, m, 0),
                3 => (
                    v[0],
                    4,
                    v[4],
                    last_slice(v[4], v[5], total_mips),
                    v[6],
                    last_slice(v[6], v[7], total_layers),
                    m,
                    0,
                ),
                4 => (v[0], 1, v[4], last_slice(v[4], v[5], total_mips), 0, 1, m, v[6]),
                5 => (
                    v[0],
                    5,
                    v[4],
                    last_slice(v[4], v[5], total_mips),
                    v[6],
                    last_slice(v[6], v[7], total_layers),
                    m,
                    v[8],
                ),
                6 => (v[0], 1, 0, 1, 0, 1, m, 0),
                7 => (v[0], 5, 0, 1, v[4], last_slice(v[4], v[5], total_layers), m, 0),
                8 => (v[0], 2, v[4], last_slice(v[4], v[5], total_mips), 0, 1, m, 0),
                9 => (v[0], 3, v[4], last_slice(v[4], v[5], total_mips), 0, 6, m, 0),
                10 => {
                    let cubes = if v[7] == u32::MAX {
                        total_layers.saturating_sub(v[6]) / 6
                    } else {
                        v[7]
                    };
                    (
                        v[0],
                        6,
                        v[4],
                        last_slice(v[4], v[5], total_mips),
                        v[6],
                        cubes.max(1) * 6,
                        m,
                        0,
                    )
                }
                _ => (res.format, default_view_type, 0, total_mips, 0, 1, m, 0),
            }
        }
        Some(v) => match v[1] {
            2 => (v[0], 0, v[2], 1, 0, 1, DEFAULT_MAPPING, 0),
            3 => (v[0], 4, v[2], 1, v[3], last_slice(v[3], v[4], total_layers), DEFAULT_MAPPING, 0),
            4 => (v[0], 1, v[2], 1, 0, 1, DEFAULT_MAPPING, v[3]),
            5 => (v[0], 5, v[2], 1, v[3], last_slice(v[3], v[4], total_layers), DEFAULT_MAPPING, v[5]),
            8 => (v[0], 2, v[2], 1, 0, 1, DEFAULT_MAPPING, 0),
            _ => (res.format, default_view_type, 0, 1, 0, 1, DEFAULT_MAPPING, 0),
        },
    };
    let fixed = |lod: f32| (lod * 256.0) as u64;
    let clamp = view.filter(|_| !uav).map_or(0.0, srv_min_lod);
    let last = base_mip.saturating_add(mip_count.max(1) - 1);
    // A MinLOD clamp past the last mip (common on single-mip streaming SRVs)
    // must not null the view: clamp to the last level instead. Returning
    // None here silently published a null descriptor, dropping whole
    // inputs (e.g. deferred GI into the tonemap) with no log line.
    let clamped = clamp.min(last as f32);
    if clamped < clamp {
        static CLAMPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let times = CLAMPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if times.is_power_of_two() {
            tracing::warn!(clamp, last, times, "srv minLOD clamped to last mip instead of null view");
        }
    }
    let min_lod = if fixed(clamped) > fixed(base_mip as f32) { (fixed(clamped) as f32 / 256.0).to_bits() } else { 0 };
    Some(ImageViewKey {
        dxgi_format: if dxgi_fmt == 0 { res.format } else { dxgi_fmt },
        view_type,
        base_mip,
        mip_count,
        base_layer,
        layer_count,
        swizzle_mapping: mapping,
        usage: if uav { VK_IMAGE_USAGE_STORAGE_BIT } else { VK_IMAGE_USAGE_SAMPLED_BIT },
        min_lod,
        plane_slice,
    })
}

struct PreparedView {
    words: ImageSlotWords,
    first: u32,
    id: u64,
}

#[allow(clippy::too_many_arguments)]
fn prepare_view_descriptor(
    vk: &backend::VkBackend,
    key: ImageViewKey,
    vk_format: VkFormat,
    samples: u32,
    uav: bool,
    native: NativeImageHandle,
    image_view: VkImageView,
    atomic_view: Option<VkImageView>,
) -> Option<PreparedView> {
    let words = if uav {
        vk.descriptors
            .storage_image_slot(image_view, atomic_view, key, vk_format, samples)
    } else {
        vk.descriptors
            .sampled_image_slot(image_view, key, vk_format, samples)
    }?;
    let first = key.base_mip;
    let id = super::slot_map::image_id(native.image);
    Some(PreparedView { words, first, id })
}

fn commit_view_descriptor(handle: u64, address: u64, prepared: PreparedView) -> [u32; 8] {
    slot::publish_image_slot(handle, address, prepared.first, prepared.id, prepared.words)
}

fn publish_image(
    handle: u64,
    address: u64,
    res: &ResourceDesc,
    view: Option<&[u32; 10]>,
    uav: bool,
) -> [u32; 8] {
    let Some(key) = build_image_view_key(res, view, uav) else {
        return slot::publish_null_slot(handle);
    };
    if res.dimension == 4 && !uav && std::env::var_os("PENGVIN_LOG_3D").is_some() {
        static SEEN_3D_SRV: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u64>>> = std::sync::OnceLock::new();
        let mut seen = SEEN_3D_SRV.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new())).lock().unwrap_or_else(|e| e.into_inner());
        if seen.insert(address) {
            tracing::info!(
                va = format_args!("{address:#x}"),
                w = res.width,
                h = res.height,
                d = res.depth_or_array_size,
                mips = res.mip_levels,
                res_fmt = res.format,
                srv_fmt = key.dxgi_format,
                base_mip = key.base_mip,
                mip_cnt = key.mip_count,
                "LOG_3D_SRV: publish 3D SRV"
            );
        }
    }
    if res.format == textures::RGB9E5_DXGI || key.dxgi_format == textures::RGB9E5_DXGI {
        static SEEN67_SRV: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        static SEEN67_UAV: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = if uav {
            SEEN67_UAV.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        } else {
            SEEN67_SRV.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        };
        if (uav && n < 40) || (!uav && n < 12) {
            tracing::info!(
                va = format!("{address:#x}"),
                res_fmt = res.format,
                view_fmt = key.dxgi_format,
                flags = format!("{:#x}", res.flags),
                dim = res.dimension,
                w = res.width,
                h = res.height,
                d = res.depth_or_array_size,
                uav,
                "dxgi67 view published"
            );
        }
    }
    if address == 0 {
        if let Some(vk) = backend::get()
            && let Some(words) = vk.descriptors.zero_image_slot(res, key)
        {
            return slot::publish_zero_image_slot(handle, words);
        }
        return slot::publish_null_slot(handle);
    }
    let samples = res.sample_count.max(1);
    if let Some(vk) = backend::get() {
        let atomic_key = uav.then(|| vk.descriptors.atomic_uav_key(key)).flatten();
        // Prepared out of lock and enqueued on the urgent lane BEFORE the CPU heap write, without holding `clocks.prologue`.
        let want_urgent = handle != 0
            && !uav
            && super::bindless_split::contains(handle)
            && super::sync::has_urgent_lane();
        let got = if want_urgent {
            textures::with_view_urgent(address, res, key, |native, image_view, vk_format, urgent| {
                (
                    prepare_view_descriptor(
                        vk, key, vk_format, samples, uav, native, image_view, None,
                    ),
                    urgent,
                )
            })
        } else if let Some(atomic_key) = atomic_key
            && atomic_key != key
        {
            textures::with_view_and_alias(
                address,
                res,
                key,
                atomic_key,
                |native, image_view, vk_format, atomic_view| {
                    (
                        prepare_view_descriptor(
                            vk, key, vk_format, samples, uav, native, image_view, atomic_view,
                        ),
                        None,
                    )
                },
            )
        } else {
            textures::with_view(address, res, key, |native, image_view, vk_format| {
                let atomic_view = atomic_key.map(|_| image_view);
                (
                    prepare_view_descriptor(
                        vk, key, vk_format, samples, uav, native, image_view, atomic_view,
                    ),
                    None,
                )
            })
        };
        if let Some((prepared, urgent)) = got {
            if let Some((init, job)) = urgent {
                if let Some(ref p) = prepared {
                    textures::prepare_retile_job(&job);
                    super::sync::enqueue_urgent(init, job, Some((handle, p.words.slot)));
                } else {
                    textures::give_back_urgent((init, job));
                }
            }
            if let Some(prepared) = prepared {
                return commit_view_descriptor(handle, address, prepared);
            }
        }
    }
    if backend::get().is_some() {
        let times = NULLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if times.is_power_of_two() {
            tracing::warn!(
                va = format_args!("{address:#x}"),
                format = key.dxgi_format,
                view_type = key.view_type,
                uav,
                times,
                "texture view not made: its descriptor is null"
            );
        }
        return slot::publish_null_slot(handle);
    }
    let _ = textures::ensure_registered(
        address,
        res,
        textures::Claim { call: "a view made with no card", mip: key.first_read() },
    );
    let words = descriptors::encode_offline_image_tsharp(address, res, key);
    slot::publish_offline_image_slot(handle, words)
}

fn write_resource_view(
    handle: u64,
    address: u64,
    res: &ResourceDesc,
    view: Option<&[u32; 10]>,
    uav: bool,
) {
    if !uav && let Some(info) = descriptors::encode_structure_view(view) {
        slot::publish_buffer_slot(handle, Some(&info));
        return;
    }
    if res.dimension == BUFFER {
        let info = view.map(|v| {
            let (f, count, stride, mapping) = if uav {
                (2, 4, 5, DEFAULT_MAPPING)
            } else {
                (4, 6, 7, v[2])
            };
            let first = u64::from(v[f]) | u64::from(v[f + 1]) << 32;
            descriptors::encode_buffer_view(
                address, v[0], first, v[count], v[stride], v[8], mapping, uav,
            )
        });
        slot::publish_buffer_slot(handle, info.as_ref());
        return;
    }
    let words = publish_image(handle, address, res, view, uav);
    if uav
        && super::readback::has_targets()
        && let Some(img) = super::readback::image_at_va(address)
    {
        super::readback::register_uav_descriptor(words, img);
    }
}

fn parse_d3d12_sampler(w: &[u32; 13]) -> SamplerDesc {
    let f = w[0];
    let aniso = f & 0x40 != 0;
    let xy = |linear: bool| match (aniso, linear) {
        (true, _) => 3,
        (false, true) => 1,
        (false, false) => 0,
    };
    let fl = |i: usize| f32::from_bits(w[i]);
    SamplerDesc {
        mag: xy(f & 0x4 != 0),
        min: xy(f & 0x10 != 0),
        mip: if f & 0x1 != 0 || aniso { 2 } else { 1 },
        z: 0,
        mode: match (f >> 7) & 3 {
            2 => 1,
            3 => 2,
            _ => 0,
        },
        address: [w[1], w[2], w[3]],
        min_lod: fl(11),
        max_lod: fl(12),
        bias: fl(4),
        bias_secondary: 0.0,
        anisotropy: w[5],
        compare: if (f >> 7) & 3 == 1 { w[6] } else { 0 },
        border: [fl(7), fl(8), fl(9), fl(10)],
        unnormalized: false,
        truncate: false,
        cube_wrap: true,
        aniso_override: true,
        perf_mip: None,
        perf_z: 0,
    }
}

pub(super) fn parse_sampler_x(w: &[u32; 27], indexed: bool) -> SamplerDesc {
    let fl = |i: usize| f32::from_bits(w[i]);
    let flags = w[0];
    SamplerDesc {
        mag: w[1],
        min: w[2],
        mip: w[3],
        z: w[4],
        mode: w[5],
        address: [w[6], w[7], w[8]],
        min_lod: fl(9),
        max_lod: fl(10),
        bias: fl(11),
        bias_secondary: fl(12),
        anisotropy: w[13],
        // min/max filtering uses no Vulkan depth comparison
        compare: if indexed && matches!(w[5], 1 | 2) {
            0
        } else {
            w[16]
        },
        border: [fl(17), fl(18), fl(19), fl(20)],
        unnormalized: flags & 1 != 0,
        truncate: flags & 2 != 0,
        cube_wrap: flags & 0x20 == 0,
        aniso_override: flags & 0x200 != 0,
        perf_mip: Some(w[21]),
        perf_z: w[22],
    }
}

/// `dev.mip_bias` on a sampler of the title's: added to its LOD bias when its coordinates are normalized (an
/// unnormalized sampler reads level 0 whatever the bias).
fn with_mip_bias(mut desc: SamplerDesc, levels: f32) -> SamplerDesc {
    if levels != 0.0 && !desc.unnormalized {
        desc.bias += levels;
    }
    desc
}

fn write_sampler_from_desc(parse: impl FnOnce(bool) -> SamplerDesc, handle: u64) {
    let backend = backend::get();
    let indexed =
        backend.is_some_and(|vk| matches!(vk.descriptors, descriptors::DescriptorBackend::Indexed(_)));
    let desc = parse(indexed);
    let desc = with_mip_bias(desc, crate::settings::settings().mip_bias.get());
    let fallback = descriptors::encode_gfx10_ssharp(&desc);
    let ssharp = match backend {
        Some(vk) => vk.descriptors.sampler_slot(&desc, fallback).1,
        None => fallback,
    };
    slot::write_slot16(handle, ssharp);
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct RtvDsvRecord {
    pub tag: u32,
    pub described: u32,
    pub resource_lo: u32,
    pub resource_hi: u32,
    pub desc: [u32; 6],
}

impl RtvDsvRecord {
    pub(crate) fn resource(&self) -> This {
        ((u64::from(self.resource_lo)) | (u64::from(self.resource_hi) << 32)) as usize as This
    }

    pub(crate) fn is_depth(&self) -> bool {
        self.tag == DSV_TAG
    }

    pub(crate) fn mip(&self) -> u32 {
        if self.described == 0 {
            return 0;
        }
        match (self.is_depth(), self.desc[1]) {
            (false, 2..=5 | 8) => self.desc[2],
            (true, 1..=4) => self.desc[3],
            _ => 0,
        }
    }

    fn array_layers(&self) -> (u32, u32) {
        match (self.is_depth(), self.desc[1]) {
            (false, 3 | 5 | 8) | (true, 6) => (self.desc[3], self.desc[4]),
            (false, 7) => (self.desc[2], self.desc[3]),
            (true, 2 | 4) => (self.desc[4], self.desc[5]),
            _ => (0, 1),
        }
    }
}

pub(crate) fn read_rtv_dsv(handle: u64) -> Option<RtvDsvRecord> {
    if handle == 0 {
        return None;
    }
    let rec = unsafe { (handle as *const RtvDsvRecord).read_unaligned() };
    (rec.tag == RTV_TAG || rec.tag == DSV_TAG).then_some(rec)
}

#[allow(clippy::type_complexity)]
pub(crate) fn resolve_rtv_dsv(
    handle: u64,
) -> Option<(
    u64,
    Option<(NativeImageHandle, VkImageView, backend::VkFormat)>,
    u32,
    u32,
    u32,
    u32,
    u32,
    u32,
    Option<textures::Packed4Target>,
)> {
    let rec = read_rtv_dsv(handle)?;
    let made = resource::made(rec.resource())?;
    let d = made.desc;
    let dxgi_fmt = if rec.described != 0 && rec.desc[0] != 0 {
        rec.desc[0]
    } else {
        d.format
    };
    let depth = rec.is_depth();
    let mip = rec.mip();
    let (first_layer, layer_count) = if rec.described == 0 {
        let layers = if d.dimension == TEXTURE_3D {
            1
        } else {
            u32::from(d.depth_or_array_size).max(1)
        };
        (0, layers)
    } else {
        let (first, count) = rec.array_layers();
        let total = u32::from(d.depth_or_array_size).max(1);
        let count = if count == u32::MAX || count == 0 {
            total.saturating_sub(first).max(1)
        } else {
            count
        };
        (first, count)
    };
    let view_type = if layer_count > 1 { 5 } else { 1 };
    let key = ImageViewKey {
        dxgi_format: dxgi_fmt,
        view_type,
        base_mip: mip,
        mip_count: 1,
        base_layer: first_layer,
        layer_count,
        swizzle_mapping: DEFAULT_MAPPING,
        usage: if depth { VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT } else { VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT },
        min_lod: 0,
        plane_slice: 0,
    };
    let resolved = textures::ensure_view(made.address, &d, key);
    let packed4 = match resolved {
        Some((native, _, _)) if !depth && matches!(dxgi_fmt, textures::PACKED4_DXGI | textures::RGB9E5_DXGI) => {
            textures::packed4_target(made.address, native.image, key)
        }
        _ => None,
    };
    let width = ((d.width as u32) >> mip).max(1);
    let height = (d.height.max(1) >> mip).max(1);
    Some((
        made.address,
        resolved,
        width,
        height,
        dxgi_fmt,
        mip,
        first_layer,
        layer_count,
        packed4,
    ))
}

fn write_rtv_dsv(tag: u32, r: This, desc: *const [u32; 6], handle: u64) {
    if handle == 0 {
        return;
    }
    let described = unsafe { desc.as_ref() };
    let ptr = r as usize as u64;
    let rec = RtvDsvRecord {
        tag,
        described: u32::from(described.is_some()),
        resource_lo: ptr as u32,
        resource_hi: (ptr >> 32) as u32,
        desc: described.copied().unwrap_or_default(),
    };
    unsafe { (handle as *mut RtvDsvRecord).write_unaligned(rec) };
    if let Some(made) = resource::made(r) {
        let call = if tag == DSV_TAG { "a depth target view" } else { "a render target view" };
        let _ = textures::ensure_registered(made.address, &made.desc, textures::Claim { call, mip: rec.mip() });
    }
}

pub(crate) extern "win64" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    match read_words(desc) {
        Some([lo, hi, size, _]) => {
            let va = u64::from(lo) | (u64::from(hi) << 32);
            descriptors::native::warn_outside_space("constant buffer view", va, u64::from(size), &[lo, hi, size]);
            slot::publish_cbv_slot(handle, va, size);
        }
        None => {
            slot::publish_null_slot(handle);
        }
    }
}

pub(crate) extern "win64" fn create_srv(
    _: This,
    r: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let view = read_words(desc);
    if let Some(info) = descriptors::encode_structure_view(view.as_ref()) {
        slot::publish_buffer_slot(handle, Some(&info));
        return;
    }
    let Some(resource) = resource::made(r) else {
        slot::publish_null_slot(handle);
        return;
    };
    write_resource_view(
        handle,
        resource.address,
        &resource.desc,
        view.as_ref(),
        false,
    );
}

pub(crate) extern "win64" fn create_uav(
    _: This,
    r: This,
    _counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let Some(resource) = resource::made(r) else {
        slot::publish_null_slot(handle);
        return;
    };
    write_resource_view(
        handle,
        resource.address,
        &resource.desc,
        read_words(desc).as_ref(),
        true,
    );
}

pub(super) fn placed_parts(r: &[u32; 14], d: &[u32; 16]) -> (u64, ResourceDesc, [u32; 10]) {
    let mut view = [0u32; 10];
    view.copy_from_slice(&d[..10]);
    // SAFETY: 56 bytes, read unaligned into the description's layout of 56 bytes.
    let res_desc = unsafe { std::ptr::from_ref(r).cast::<ResourceDesc>().read_unaligned() };
    let va = u64::from(d[10]) | (u64::from(d[11]) << 32);
    (va, res_desc, view)
}

pub(crate) extern "win64" fn create_placed_srv(
    _: This,
    resource_ptr: *const [u32; 14],
    desc_ptr: *const [u32; 16],
    handle: u64,
) {
    write_placed_view(resource_ptr, desc_ptr, handle, false);
}

pub(crate) extern "win64" fn create_placed_uav(
    _: This,
    resource_ptr: *const [u32; 14],
    desc_ptr: *const [u32; 16],
    handle: u64,
) {
    write_placed_view(resource_ptr, desc_ptr, handle, true);
}

/// A placed view of a streamed texture's handle is published by the facade, never taken for an address by the Store path; a bit-62 record that is no view of a handle is nothing (storage views included).
#[derive(Debug)]
enum Placed {
    Address(u64, ResourceDesc, [u32; 10]),
    Handle(descriptors::handle_views::HandleView),
    Refused(descriptors::handle_views::Refused),
}

fn placed(resource: &[u32; 14], desc: &[u32; 16], uav: bool) -> Placed {
    use descriptors::handle_views::{Decoded, decode};
    match decode(resource, desc, uav) {
        Decoded::Address => {
            let (va, res, view) = placed_parts(resource, desc);
            Placed::Address(va, res, view)
        }
        Decoded::Handle(view) => Placed::Handle(view),
        Decoded::Refused(why) => Placed::Refused(why),
    }
}

static PLACED_REFUSED: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

pub(crate) fn placed_refused() -> [u64; 5] {
    std::array::from_fn(|i| PLACED_REFUSED[i].load(std::sync::atomic::Ordering::Relaxed))
}

fn write_placed_view(
    resource_ptr: *const [u32; 14],
    desc_ptr: *const [u32; 16],
    at: u64,
    uav: bool,
) {
    use crate::d3d12x::streamed;
    let (Some(resource), Some(desc)) = (read_words(resource_ptr), read_words(desc_ptr)) else {
        slot::publish_null_slot(at);
        return;
    };
    match placed(&resource, &desc, uav) {
        Placed::Address(va, res, view) => {
            write_resource_view(at, va, &res, Some(&view), uav);
        }
        Placed::Handle(view) => {
            let words = backend::get().and_then(|_| streamed::publish_view(&view, at));
            if words.is_none() {
                slot::publish_null_slot(at);
            }
        }
        Placed::Refused(why) => {
            let n = PLACED_REFUSED[why as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                tracing::warn!(
                    ?why,
                    handle = format_args!("{:#x}", u64::from(desc[10]) | u64::from(desc[11]) << 32),
                    "views: a placed view names bit 62 but no view of a streamed handle; its slot \
                     reads as nothing (said once per kind)"
                );
            }
            slot::publish_null_slot(at);
        }
    }
}

pub(crate) extern "win64" fn create_rtv(
    _: This,
    r: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    write_rtv_dsv(RTV_TAG, r, desc, handle);
}

pub(crate) extern "win64" fn create_dsv(
    _: This,
    r: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    write_rtv_dsv(DSV_TAG, r, desc, handle);
}

pub(crate) extern "win64" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    match read_words(desc) {
        Some(w) => write_sampler_from_desc(|_| parse_d3d12_sampler(&w), handle),
        None => slot::write_slot16(handle, [0; 4]),
    }
}

#[cfg(test)]
mod attachment_tests {
    use super::*;

    fn depth_view(desc: &[u32; 6]) -> RtvDsvRecord {
        let mut record = std::mem::MaybeUninit::<RtvDsvRecord>::uninit();
        let handle = record.as_mut_ptr() as u64;
        create_dsv(std::ptr::null_mut(), std::ptr::null_mut(), desc, handle);
        read_rtv_dsv(handle).expect("depth view record")
    }

    #[test]
    fn read_only_depth_stencil_flags_do_not_select_mip_three() {
        assert_eq!(depth_view(&[20, 3, 3, 0, 0, 0]).mip(), 0);
    }

    #[test]
    fn depth_views_still_select_an_explicit_mip_three() {
        assert_eq!(depth_view(&[20, 3, 0, 3, 0, 0]).mip(), 3);
        let array = depth_view(&[20, 4, 1, 3, 2, 4]);
        assert_eq!((array.mip(), array.array_layers()), (3, (2, 4)));
        let ms_array = depth_view(&[20, 6, 3, 1, 5, 0]);
        assert_eq!((ms_array.mip(), ms_array.array_layers()), (0, (1, 5)));
    }
}

#[cfg(test)]
mod plane_slice_tests {
    use super::*;

    fn depth_stencil_res(format: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 2560,
            height: 1440,
            depth_or_array_size: 1,
            mip_levels: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0x6,
        }
    }

    #[test]
    fn uav_plane_slice_separates_depth_and_stencil_views() {
        let res = depth_stencil_res(118);
        let depth_uav = [56, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        let stencil_uav_r8 = [62, 4, 0, 1, 0, 0, 0, 0, 0, 0];
        let stencil_uav_fmt0 = [0, 4, 0, 1, 0, 0, 0, 0, 0, 0];
        let stencil_uav_arr = [62, 5, 0, 0, 1, 1, 0, 0, 0, 0];

        let dk = build_image_view_key(&res, Some(&depth_uav), true).unwrap();
        let sk_r8 = build_image_view_key(&res, Some(&stencil_uav_r8), true).unwrap();
        let sk_0 = build_image_view_key(&res, Some(&stencil_uav_fmt0), true).unwrap();
        let sk_arr = build_image_view_key(&res, Some(&stencil_uav_arr), true).unwrap();

        assert_eq!(dk.plane_slice, 0);
        assert!(!dk.is_stencil());
        assert_eq!(sk_r8.plane_slice, 1);
        assert!(sk_r8.is_stencil());
        assert_ne!(dk, sk_r8);
        assert_eq!(sk_0.plane_slice, 1);
        assert!(sk_0.is_stencil());
        assert_eq!(sk_arr.plane_slice, 1);
        assert!(sk_arr.is_stencil());
    }


    #[test]
    fn srv_minlod_clamp_past_last_mip_clamps_instead_of_nulling_the_view() {
        // Single-mip resource, Texture2D SRV (view type 4) whose MinLOD word
        // (v[7] for type 4) is 2.0: previously build_image_view_key returned
        // None and publish_image silently published a null descriptor.
        let res = depth_stencil_res(50);
        let mut srv = [50u32, 4, DEFAULT_MAPPING, 0, 0, 1, 0, 0, 0, 0];
        srv[7] = 2.0f32.to_bits();
        let key = build_image_view_key(&res, Some(&srv), false).expect("clamp past last mip must clamp, not null");
        assert_eq!(key.min_lod, 0);
        // Multi-mip: clamp 10.0 lands on the last level (3.0).
        let mut res4 = depth_stencil_res(50);
        res4.mip_levels = 4;
        let mut srv4 = srv;
        srv4[7] = 10.0f32.to_bits();
        srv4[5] = u32::MAX;
        let key4 = build_image_view_key(&res4, Some(&srv4), false).expect("clamp past last mip must clamp, not null");
        assert_eq!(key4.min_lod, 3.0f32.to_bits());
    }

    #[test]
    fn srv_plane_slice_parses_texture2d_and_array_planes() {
        let res = depth_stencil_res(118);
        let depth_srv = [56, 4, DEFAULT_MAPPING, 0, 0, 1, 0, 0, 0, 0];
        let stencil_srv_2d = [62, 4, DEFAULT_MAPPING, 0, 0, 1, 1, 0, 0, 0];
        let stencil_srv_arr = [62, 5, DEFAULT_MAPPING, 0, 0, 1, 0, 1, 1, 0];
        let stencil_srv_fmt = [120, 4, DEFAULT_MAPPING, 0, 0, 1, 0, 0, 0, 0];

        let dk = build_image_view_key(&res, Some(&depth_srv), false).unwrap();
        let sk2d = build_image_view_key(&res, Some(&stencil_srv_2d), false).unwrap();
        let skarr = build_image_view_key(&res, Some(&stencil_srv_arr), false).unwrap();
        let skfmt = build_image_view_key(&res, Some(&stencil_srv_fmt), false).unwrap();

        assert_eq!(dk.plane_slice, 0);
        assert!(!dk.is_stencil());
        assert_eq!(sk2d.plane_slice, 1);
        assert!(sk2d.is_stencil());
        assert_eq!(skarr.plane_slice, 1);
        assert!(skarr.is_stencil());
        assert!(skfmt.is_stencil());
    }
}

pub(crate) extern "win64" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    match read_words(desc) {
        Some(w) => write_sampler_from_desc(|indexed| parse_sampler_x(&w, indexed), handle),
        None => slot::write_slot16(handle, [0; 4]),
    }
}

static NULLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn null_views() -> u64 {
    NULLED.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod placed_tests {
    use super::*;
    use crate::d3d12x::descriptors::handle_views::Refused;
    use crate::d3d12x::streamed_textures::handles::HANDLE;

    fn texture() -> [u32; 14] {
        let desc = ResourceDesc {
            dimension: 3,
            alignment: 0x1_0000,
            width: 2048,
            height: 2048,
            depth_or_array_size: 1,
            mip_levels: 12,
            format: 71,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        };
        let mut words = [0u32; 14];
        // SAFETY: 56 bytes of a plain description into 56 bytes.
        unsafe {
            words
                .as_mut_ptr()
                .cast::<ResourceDesc>()
                .write_unaligned(desc)
        };
        words
    }

    fn record(first: u32, address: u64) -> [u32; 16] {
        let mut out = [0u32; 16];
        out[..6].copy_from_slice(&[71, 4, 0x1688, 0, first, u32::MAX]);
        out[10] = address as u32;
        out[11] = (address >> 32) as u32;
        out[15] = 3;
        out
    }

    const H: u64 = HANDLE | 3 << 24 | 7;

    #[test]
    fn a_placed_view_of_a_handle_is_the_facades_never_the_stores() {
        let tex = texture();
        match placed(&tex, &record(4, 0x12_3456_7000), false) {
            Placed::Address(va, res, view) => {
                assert_eq!((va, res.format, view[4]), (0x12_3456_7000, 71, 4));
            }
            other => panic!("{other:?}"),
        }
        match placed(&tex, &record(4, H), false) {
            Placed::Handle(v) => assert_eq!((v.handle, v.key.base_mip), (H, 4)),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            placed(&tex, &record(4, H), true),
            Placed::Refused(Refused::Storage)
        ));
        assert!(matches!(
            placed(&tex, &record(4, HANDLE | 7), false),
            Placed::Refused(Refused::Shape)
        ));
    }

    #[test]
    fn a_placed_view_of_a_handle_with_no_facade_reads_as_nothing() {
        assert!(!crate::d3d12x::streamed::started());
        let tex = texture();
        for (desc, uav) in [
            (record(0, H), false),
            (record(0, H), true),
            (record(0, HANDLE | 7), false),
        ] {
            let mut slot = [0xFFFF_FFFFu32; 8];
            let at = std::ptr::from_mut(&mut slot) as u64;
            write_placed_view(&tex, &desc, at, uav);
            assert_eq!(slot, [0; 8], "uav {uav}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampler(unnormalized: bool) -> SamplerDesc {
        SamplerDesc {
            mag: 3,
            min: 3,
            mip: 2,
            z: 0,
            mode: 0,
            address: [1, 1, 1],
            min_lod: 0.0,
            max_lod: 15.0,
            bias: -0.5,
            bias_secondary: 0.0,
            anisotropy: 8,
            compare: 0,
            border: [0.0; 4],
            unnormalized,
            truncate: false,
            cube_wrap: true,
            aniso_override: true,
            perf_mip: None,
            perf_z: 0,
        }
    }

    fn encoded_bias(desc: &SamplerDesc) -> i32 {
        // LOD_BIAS: word 2 bits 0..13, signed, 1/256 of a level.
        (encode_gfx10_ssharp(desc)[2] << 18) as i32 >> 18
    }

    #[test]
    fn a_mip_bias_moves_the_encoded_lod_bias_of_normalized_samplers_only() {
        let normalized = sampler(false);
        assert_eq!(encoded_bias(&with_mip_bias(normalized, -1.0)), encoded_bias(&normalized) - 256);
        assert_eq!(encoded_bias(&with_mip_bias(normalized, 0.0)), encoded_bias(&normalized));
        let texels = sampler(true);
        assert_eq!(encoded_bias(&with_mip_bias(texels, -1.0)), encoded_bias(&texels));
    }
}
