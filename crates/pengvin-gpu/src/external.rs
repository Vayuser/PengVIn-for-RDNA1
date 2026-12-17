use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use pengvin_probe::Mutex;

use crate::d3d12x::backend::{self, NativeImageHandle};
use crate::d3d12x::{list, sync, textures};
use crate::object::This;
use crate::vk::NativeImage;
use crate::vk::ffi::*;

pub mod dlss;
pub mod xess;

// FidelityFX resource descriptions (the API's `ffx_api_types.h`, MIT).
const FFX_TEXTURE2D: u32 = 2;
const FFX_R32G32B32A32_FLOAT: u32 = 3;
const FFX_R16G16B16A16_FLOAT: u32 = 4;
const FFX_R32G32_FLOAT: u32 = 6;
const FFX_R11G11B10_FLOAT: u32 = 16;
const FFX_R16G16_FLOAT: u32 = 18;
const FFX_R16_FLOAT: u32 = 21;
const FFX_R8_UNORM: u32 = 25;
const FFX_R32_FLOAT: u32 = 28;
const FFX_R9G9B9E5_SHAREDEXP: u32 = 29;
const FFX_USAGE_UAV: u32 = 1 << 1;
const FFX_USAGE_DEPTHTARGET: u32 = 1 << 2;
const FFX_USAGE_STENCILTARGET: u32 = 1 << 5;

const VK_R8_UNORM: u32 = 9;
const VK_R16_SFLOAT: u32 = 76;
const VK_R16G16_SFLOAT: u32 = 83;
const VK_R16G16B16A16_SFLOAT: u32 = 97;
const VK_R32_SFLOAT: u32 = 100;
const VK_R32G32_SFLOAT: u32 = 103;
const VK_R32G32B32A32_SFLOAT: u32 = 109;
const VK_B10G11R11_UFLOAT: u32 = 122;
const VK_E5B9G9R9_UFLOAT: u32 = 123;
const VK_D32_SFLOAT: u32 = 126;
const VK_D32_SFLOAT_S8_UINT: u32 = 130;

pub struct Device {
    pub device: VkDevice,
    pub physical_device: VkPhysicalDevice,
    pub get_device_proc_addr: PFN_vkGetDeviceProcAddr,
    pub fp8: bool,
    pub kmd_adapter: Option<(u32, u32)>,
    pub missing: Vec<&'static str>,
}

static FP8_WANTED: AtomicBool = AtomicBool::new(false);

static UPSCALER_DISPATCHES: AtomicU64 = AtomicU64::new(0);

pub fn upscaler_dispatched(recorded: bool) {
    if recorded {
        UPSCALER_DISPATCHES.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn upscaler_dispatches() -> u64 {
    UPSCALER_DISPATCHES.load(Ordering::Relaxed)
}

pub fn want_fp8() {
    FP8_WANTED.store(true, Ordering::Relaxed);
}

pub(crate) fn fp8_wanted() -> bool {
    FP8_WANTED.load(Ordering::Relaxed)
}

pub fn device() -> Option<Device> {
    let vk = backend::get()?;
    let ctx = vk.ctx;
    let e = &ctx.extensions;
    // The title's auto exposure (FidelityFX's SPD pass) needs compute derivatives.
    let needs = [(e.compute_derivative_groups.iter().any(|&on| on), "VK_KHR_compute_shader_derivatives")];
    let missing = needs.iter().filter_map(|&(on, name)| (!on).then_some(name)).collect();
    Some(Device {
        device: ctx.device,
        physical_device: ctx.physical_device,
        get_device_proc_addr: ctx.inst.get_device_proc_addr,
        fp8: e.fp8_cooperative_matrix,
        kmd_adapter: ctx.host().amdgpu_info.map(|info| (info.external_rev, info.family)),
        missing,
    })
}

#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub image: u64,
    pub description: [u32; 8],
}

pub struct Upscale {
    pub cmd: VkCommandBuffer,
    pub color: Image,
    pub depth: Image,
    pub motion: Image,
    pub exposure: Option<Image>,
    pub reactive: Option<Image>,
    pub transparency: Option<Image>,
    pub output: Image,
    output_view: VkImageView,
}

fn texture(resource: *const c_void) -> Result<(u64, crate::resource::ResourceDesc, NativeImageHandle), String> {
    let made = crate::resource::made(resource.cast()).ok_or("not one of the title's resources")?;
    textures::ensure_registered(made.address, &made.desc, textures::Claim { call: "external upscale", mip: 0 }).ok_or("no image of it")?;
    let (img, _) = textures::lookup(made.address, &made.desc).ok_or("no image of it")?;
    Ok((made.address, made.desc, img))
}

fn image(img: &NativeImageHandle, ffx_format: u32, usage: u32) -> Image {
    Image {
        image: img.image,
        description: [FFX_TEXTURE2D, ffx_format, img.width, img.height, 1, 1, 0, usage],
    }
}

fn input(resource: *const c_void, name: &str, formats: &[(u32, u32)]) -> Result<Image, String> {
    let (_, _, img) = texture(resource).map_err(|e| format!("{name}: {e}"))?;
    let &(_, ffx) = formats
        .iter()
        .find(|(vk, _)| *vk == img.format)
        .ok_or_else(|| format!("{name}: VkFormat {} is not one the library reads", img.format))?;
    Ok(image(&img, ffx, 0))
}

static OWN: Mutex<Vec<Arc<NativeImage>>> = Mutex::new(Vec::new());

const DXGI_R16G16B16A16_FLOAT: u32 = 10;

fn own_image(width: u32, height: u32, format: u32, what: &str) -> Option<Arc<NativeImage>> {
    let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(img) = own.iter().find(|i| i.desc.width == width && i.desc.height == height && i.desc.dxgi_format == format) {
        return Some(img.clone());
    }
    let desc = crate::resource::ResourceDesc {
        dimension: 3,
        alignment: 0,
        width: u64::from(width),
        height,
        depth_or_array_size: 1,
        mip_levels: 1,
        format,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0x4, // unordered access
    };
    let (img, _) = backend::get()?.create_native_image(&desc, None, false)?;
    sync::init_image(sync::ImageInit { image: img.clone(), aspect: img.format_info.aspect_mask(), mips: 1, layers: 1 });
    tracing::info!(width, height, format, "upscaler: an image of our own, {what}");
    own.push(img.clone());
    Some(img)
}

fn handle(img: &NativeImage) -> NativeImageHandle {
    NativeImageHandle {
        image: img.image,
        format: img.format_info.vk_format as u32,
        width: img.desc.width,
        height: img.desc.height,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        samples: 1,
        dimension: 3,
    }
}

fn blit(cmd: VkCommandBuffer, from: &NativeImageHandle, to: &NativeImageHandle) {
    let Some(vk) = backend::get() else {
        return;
    };
    let layers = VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 };
    let corner = |w: u32, h: u32| [VkOffset3D::default(), VkOffset3D { x: w as i32, y: h as i32, z: 1 }];
    let region = VkImageBlit2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_BLIT_2,
        pNext: std::ptr::null(),
        srcSubresource: layers,
        srcOffsets: corner(from.width, from.height),
        dstSubresource: layers,
        dstOffsets: corner(to.width, to.height),
    };
    let info = VkBlitImageInfo2 {
        sType: VK_STRUCTURE_TYPE_BLIT_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcImage: from.image,
        srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
        dstImage: to.image,
        dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
        regionCount: 1,
        pRegions: &region,
        filter: VK_FILTER_NEAREST,
    };
    sync::memory_barrier(cmd);
    unsafe { (vk.ctx.dev.cmd_blit_image2)(cmd, &info) };
}

pub fn upscale(
    list: *const c_void,
    [color, depth, motion, output]: [*const c_void; 4],
    [exposure, reactive, transparency]: [*const c_void; 3],
    run: impl FnOnce(&Upscale) -> bool,
    after: impl FnOnce(&Upscale),
) -> Result<bool, String> {
    let at = |r: *const c_void| (!r.is_null()).then(|| crate::resource::made(r.cast()).map(|m| format!("{:#x}", m.address)));
    static WHERE: std::sync::Once = std::sync::Once::new();
    WHERE.call_once(|| {
        tracing::info!(colour = ?at(color), depth = ?at(depth), motion = ?at(motion), exposure = ?at(exposure),
            reactive = ?at(reactive), transparency = ?at(transparency), output = ?at(output),
            "FidelityFX: the title's images of the first upscaling given an exposure or masks, by address");
    });
    if !exposure.is_null() {
        static WHERE_EXPOSURE: std::sync::Once = std::sync::Once::new();
        WHERE_EXPOSURE.call_once(|| {
            tracing::info!(exposure = ?at(exposure), "FidelityFX: the title's exposure image, by address");
        });
    }
    let color = input(
        color,
        "colour",
        &[
            (VK_R16G16B16A16_SFLOAT, FFX_R16G16B16A16_FLOAT),
            (VK_B10G11R11_UFLOAT, FFX_R11G11B10_FLOAT),
            (VK_E5B9G9R9_UFLOAT, FFX_R9G9B9E5_SHAREDEXP),
        ],
    )?;
    let depth = {
        let (va, _, img) = texture(depth).map_err(|e| format!("depth: {e}"))?;
        match img.format {
            VK_R32_SFLOAT => image(&img, FFX_R32_FLOAT, 0),
            // AMD's DLL reads a depth image through its depth aspect when the usage says depth (and stencil).
            VK_D32_SFLOAT => image(&img, FFX_R32_FLOAT, FFX_USAGE_DEPTHTARGET),
            VK_D32_SFLOAT_S8_UINT => image(&img, FFX_R32_FLOAT, FFX_USAGE_DEPTHTARGET | FFX_USAGE_STENCILTARGET),
            other => match textures::twins(va, img.image).0 {
                Some(twin) if twin.format == VK_R32_SFLOAT => image(&twin, FFX_R32_FLOAT, 0),
                _ => return Err(format!("depth: VkFormat {other}, with no R32 twin")),
            },
        }
    };
    let motion = input(motion, "motion vectors", &[(VK_R16G16_SFLOAT, FFX_R16G16_FLOAT)])?;
    let optional = |resource: *const c_void, name, formats: &[(u32, u32)]| {
        (!resource.is_null()).then(|| input(resource, name, formats)).transpose()
    };
    let exposure = optional(
        exposure,
        "exposure",
        &[
            (VK_R32_SFLOAT, FFX_R32_FLOAT),
            (VK_R32G32_SFLOAT, FFX_R32G32_FLOAT),
            // The title's (seen in a run): the library reads its first texel's red.
            (VK_R32G32B32A32_SFLOAT, FFX_R32G32B32A32_FLOAT),
            (VK_R16_SFLOAT, FFX_R16_FLOAT),
            (VK_R16G16_SFLOAT, FFX_R16G16_FLOAT),
            (VK_R16G16B16A16_SFLOAT, FFX_R16G16B16A16_FLOAT),
        ],
    )?;
    let mask = [(VK_R8_UNORM, FFX_R8_UNORM)];
    let reactive = optional(reactive, "reactive mask", &mask)?;
    let transparency = optional(transparency, "transparency and composition mask", &mask)?;
    let (out_va, desc, out_img) = texture(output).map_err(|e| format!("output: {e}"))?;
    let layers = u32::from(desc.depth_or_array_size.max(1));
    // DXGI67 (RGB9E5) / DXGI115 outputs are proxy-backed (packed4_target):
    // blitting FSR's RGBA16F straight into the real packed image bypasses
    // the proxy and produces black. Land in the proxy instead (below) and
    // pack explicitly after the dispatch.
    let mut pack_target: Option<textures::Packed4Target> = None;
    let packed4_key = textures::ImageViewKey {
        dxgi_format: desc.format,
        view_type: if layers > 1 { 5 } else { 1 },
        base_mip: 0,
        mip_count: 1,
        base_layer: 0,
        layer_count: layers,
        swizzle_mapping: crate::d3d12x::views::DEFAULT_MAPPING,
        usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        min_lod: 0,
        plane_slice: 0,
    };
    let packed4 = textures::packed4_target(out_va, out_img.image, packed4_key);
    let (written, ffx) = match out_img.format {
        VK_R16G16B16A16_SFLOAT => (out_img, FFX_R16G16B16A16_FLOAT),
        VK_B10G11R11_UFLOAT => (out_img, FFX_R11G11B10_FLOAT),
        _ => match packed4 {
            Some(p) if p.rgb9e5 => {
                let proxy = p.proxy;
                pack_target = Some(p);
                (proxy, FFX_R16G16B16A16_FLOAT)
            }
            other => {
                if let Some(p) = other {
                    pack_target = Some(p);
                }
                let h = own_image(out_img.width, out_img.height, DXGI_R16G16B16A16_FLOAT, "the output, blitted into the title's after")
                    .ok_or("output: no image of our own to write it to")?;
                (h, FFX_R16G16B16A16_FLOAT)
            }
        },
    };
    let output = image(&written, ffx, FFX_USAGE_UAV);
    list::record_foreign(list.cast::<crate::object::Object>() as This, |cmd| {
        let args = Upscale {
            cmd,
            color,
            depth,
            motion,
            exposure,
            reactive,
            transparency,
            output,
            output_view,
        };
        let ran = run(&args);
        if ran {
            if let Some(p) = pack_target {
                if written.image != p.proxy.image {
                    blit(cmd, &written, &p.proxy);
                }
                list::sync_packed4_target(cmd, out_va, out_img, p, 0, 0, layers);
            } else if written.image != out_img.image {
                blit(cmd, &written, &out_img);
            }
        }
        if ran {
            after(&args);
            textures::clear_dirty(out_va, out_img.image);
        }
        ran
    })
    .ok_or_else(|| "the title's list is not recording".into())
}

pub fn hold_upscaler(cmd: VkCommandBuffer, lifetime: &Arc<()>) {
    sync::hold(cmd, Arc::clone(lifetime));
}

pub fn finish_submitted() {
    let Some(vk) = backend::get() else {
        return;
    };
    let ctx = vk.ctx;
    for q in [ctx.graphics_queue(), ctx.compute_queue(), ctx.transfer_queue()].into_iter().chain(ctx.lanes()) {
        if let Err(why) = q.wait_idle(ctx) {
            tracing::warn!(%why, "a queue could not be waited for");
        }
    }
}
