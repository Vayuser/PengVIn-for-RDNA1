
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use pengvin_probe::Mutex;

use super::VkError;
use super::context::VkContext;
use super::ffi::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatInfo {
    pub dxgi_format: u32,
    pub vk_format: VkFormat,
    pub element_bytes: u32,
    pub block_dim: u32,
    pub is_compressed: bool,
    pub is_srgb: bool,
    pub has_depth: bool,
    pub has_stencil: bool,
    pub storage_view_format: VkFormat,
}

impl FormatInfo {
    pub fn aspect_mask(&self) -> VkFlags {
        let mut mask = 0;
        if self.has_depth {
            mask |= VK_IMAGE_ASPECT_DEPTH_BIT;
        }
        if self.has_stencil {
            mask |= VK_IMAGE_ASPECT_STENCIL_BIT;
        }
        if mask == 0 {
            VK_IMAGE_ASPECT_COLOR_BIT
        } else {
            mask
        }
    }

    pub fn is_depth_stencil(&self) -> bool {
        self.has_depth || self.has_stencil
    }
}

pub const fn raw_uint_storage_format(element_bytes: u32) -> VkFormat {
    match element_bytes {
        1 => VK_FORMAT_R8_UINT,
        2 => VK_FORMAT_R16_UINT,
        4 => VK_FORMAT_R32_UINT,
        8 => VK_FORMAT_R32G32_UINT,
        16 => VK_FORMAT_R32G32B32A32_UINT,
        _ => VK_FORMAT_UNDEFINED,
    }
}

pub const D16_S8_REQUIRED_FEATURES: VkFlags =
    VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatSupport {
    pub d16_unorm_s8_uint: bool,
}

impl Default for FormatSupport {
    fn default() -> Self {
        Self { d16_unorm_s8_uint: true }
    }
}

impl FormatSupport {
    pub const fn from_features(d16_s8_optimal_features: VkFlags) -> Self {
        Self {
            d16_unorm_s8_uint: (d16_s8_optimal_features & D16_S8_REQUIRED_FEATURES)
                == D16_S8_REQUIRED_FEATURES,
        }
    }

    pub fn probe(inst: &VkInstanceFns, physical_device: VkPhysicalDevice) -> Self {
        let mut d16_s8_props = VkFormatProperties::default();
        unsafe {
            (inst.get_physical_device_format_properties)(
                physical_device,
                VK_FORMAT_D16_UNORM_S8_UINT,
                &mut d16_s8_props,
            );
        }
        Self::from_features(d16_s8_props.optimalTilingFeatures)
    }
}

static D16_S8_SUPPORTED: AtomicBool = AtomicBool::new(true);

pub fn format_support() -> FormatSupport {
    FormatSupport {
        d16_unorm_s8_uint: D16_S8_SUPPORTED.load(Ordering::Relaxed),
    }
}

pub fn set_format_support(support: FormatSupport) {
    D16_S8_SUPPORTED.store(support.d16_unorm_s8_uint, Ordering::Relaxed);
}

pub fn dxgi_format_info(dxgi: u32) -> Option<FormatInfo> {
    dxgi_format_info_for(dxgi, format_support())
}

pub fn dxgi_format_info_for(dxgi: u32, support: FormatSupport) -> Option<FormatInfo> {
    const fn color(dxgi: u32, vk: VkFormat, bytes: u32, srgb: bool) -> FormatInfo {
        FormatInfo {
            dxgi_format: dxgi,
            vk_format: vk,
            element_bytes: bytes,
            block_dim: 1,
            is_compressed: false,
            is_srgb: srgb,
            has_depth: false,
            has_stencil: false,
            storage_view_format: raw_uint_storage_format(bytes),
        }
    }
    const fn bc(dxgi: u32, vk: VkFormat, block_bytes: u32, srgb: bool) -> FormatInfo {
        FormatInfo {
            dxgi_format: dxgi,
            vk_format: vk,
            element_bytes: block_bytes,
            block_dim: 4,
            is_compressed: true,
            is_srgb: srgb,
            has_depth: false,
            has_stencil: false,
            storage_view_format: raw_uint_storage_format(block_bytes),
        }
    }
    const fn ds(dxgi: u32, vk: VkFormat, bytes: u32, depth: bool, stencil: bool) -> FormatInfo {
        FormatInfo {
            dxgi_format: dxgi,
            vk_format: vk,
            element_bytes: bytes,
            block_dim: 1,
            is_compressed: false,
            is_srgb: false,
            has_depth: depth,
            has_stencil: stencil,
            storage_view_format: VK_FORMAT_UNDEFINED,
        }
    }

    let info = match dxgi {
        1 | 2 => color(dxgi, VK_FORMAT_R32G32B32A32_SFLOAT, 16, false),
        3 => color(dxgi, VK_FORMAT_R32G32B32A32_UINT, 16, false),
        4 => color(dxgi, VK_FORMAT_R32G32B32A32_SINT, 16, false),

        5 | 6 => color(dxgi, VK_FORMAT_R32G32B32_SFLOAT, 12, false),
        7 => color(dxgi, VK_FORMAT_R32G32B32_UINT, 12, false),
        8 => color(dxgi, VK_FORMAT_R32G32B32_SINT, 12, false),

        9 | 10 => color(dxgi, VK_FORMAT_R16G16B16A16_SFLOAT, 8, false),
        11 => color(dxgi, VK_FORMAT_R16G16B16A16_UNORM, 8, false),
        12 => color(dxgi, VK_FORMAT_R16G16B16A16_UINT, 8, false),
        13 => color(dxgi, VK_FORMAT_R16G16B16A16_SNORM, 8, false),
        14 => color(dxgi, VK_FORMAT_R16G16B16A16_SINT, 8, false),
        15 | 16 => color(dxgi, VK_FORMAT_R32G32_SFLOAT, 8, false),
        17 => color(dxgi, VK_FORMAT_R32G32_UINT, 8, false),
        18 => color(dxgi, VK_FORMAT_R32G32_SINT, 8, false),

        19 => color(dxgi, VK_FORMAT_R32G32_UINT, 8, false),
        20..=22 => ds(dxgi, VK_FORMAT_D32_SFLOAT_S8_UINT, 4, true, true),

        23 | 24 => color(dxgi, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4, false),
        25 => color(dxgi, VK_FORMAT_A2B10G10R10_UINT_PACK32, 4, false),
        26 => color(dxgi, VK_FORMAT_B10G11R11_UFLOAT_PACK32, 4, false),
        27 | 28 => color(dxgi, VK_FORMAT_R8G8B8A8_UNORM, 4, false),
        29 => color(dxgi, VK_FORMAT_R8G8B8A8_SRGB, 4, true),
        30 => color(dxgi, VK_FORMAT_R8G8B8A8_UINT, 4, false),
        31 => color(dxgi, VK_FORMAT_R8G8B8A8_SNORM, 4, false),
        32 => color(dxgi, VK_FORMAT_R8G8B8A8_SINT, 4, false),
        33 | 34 => color(dxgi, VK_FORMAT_R16G16_SFLOAT, 4, false),
        35 => color(dxgi, VK_FORMAT_R16G16_UNORM, 4, false),
        36 => color(dxgi, VK_FORMAT_R16G16_UINT, 4, false),
        37 => color(dxgi, VK_FORMAT_R16G16_SNORM, 4, false),
        38 => color(dxgi, VK_FORMAT_R16G16_SINT, 4, false),
        39 | 41 => color(dxgi, VK_FORMAT_R32_SFLOAT, 4, false),
        40 => ds(dxgi, VK_FORMAT_D32_SFLOAT, 4, true, false),
        42 => color(dxgi, VK_FORMAT_R32_UINT, 4, false),
        43 => color(dxgi, VK_FORMAT_R32_SINT, 4, false),

        44 => color(dxgi, VK_FORMAT_R32_UINT, 4, false),
        45..=47 => ds(dxgi, VK_FORMAT_D32_SFLOAT_S8_UINT, 4, true, true),

        48 | 49 => color(dxgi, VK_FORMAT_R8G8_UNORM, 2, false),
        50 => color(dxgi, VK_FORMAT_R8G8_UINT, 2, false),
        51 => color(dxgi, VK_FORMAT_R8G8_SNORM, 2, false),
        52 => color(dxgi, VK_FORMAT_R8G8_SINT, 2, false),
        53 | 54 => color(dxgi, VK_FORMAT_R16_SFLOAT, 2, false),
        55 => ds(dxgi, VK_FORMAT_D16_UNORM, 2, true, false),
        56 => color(dxgi, VK_FORMAT_R16_UNORM, 2, false),
        57 => color(dxgi, VK_FORMAT_R16_UINT, 2, false),
        58 => color(dxgi, VK_FORMAT_R16_SNORM, 2, false),
        59 => color(dxgi, VK_FORMAT_R16_SINT, 2, false),

        60 | 61 => color(dxgi, VK_FORMAT_R8_UNORM, 1, false),
        65 => FormatInfo {
            storage_view_format: VK_FORMAT_UNDEFINED,
            ..color(dxgi, VK_FORMAT_A8_UNORM_KHR, 1, false)
        },
        62 => color(dxgi, VK_FORMAT_R8_UINT, 1, false),
        63 => color(dxgi, VK_FORMAT_R8_SNORM, 1, false),
        64 => color(dxgi, VK_FORMAT_R8_SINT, 1, false),

        67 => color(dxgi, VK_FORMAT_E5B9G9R9_UFLOAT_PACK32, 4, false),

        70 | 71 => bc(dxgi, VK_FORMAT_BC1_RGBA_UNORM_BLOCK, 8, false),
        72 => bc(dxgi, VK_FORMAT_BC1_RGBA_SRGB_BLOCK, 8, true),
        73 | 74 => bc(dxgi, VK_FORMAT_BC2_UNORM_BLOCK, 16, false),
        75 => bc(dxgi, VK_FORMAT_BC2_SRGB_BLOCK, 16, true),
        76 | 77 => bc(dxgi, VK_FORMAT_BC3_UNORM_BLOCK, 16, false),
        78 => bc(dxgi, VK_FORMAT_BC3_SRGB_BLOCK, 16, true),
        79 | 80 => bc(dxgi, VK_FORMAT_BC4_UNORM_BLOCK, 8, false),
        81 => bc(dxgi, VK_FORMAT_BC4_SNORM_BLOCK, 8, false),
        82 | 83 => bc(dxgi, VK_FORMAT_BC5_UNORM_BLOCK, 16, false),
        84 => bc(dxgi, VK_FORMAT_BC5_SNORM_BLOCK, 16, false),

        85 => color(dxgi, VK_FORMAT_R5G6B5_UNORM_PACK16, 2, false),
        86 => color(dxgi, VK_FORMAT_A1R5G5B5_UNORM_PACK16, 2, false),

        87 | 88 | 90 | 92 => color(dxgi, VK_FORMAT_B8G8R8A8_UNORM, 4, false),
        89 => color(dxgi, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4, false),
        91 | 93 => color(dxgi, VK_FORMAT_B8G8R8A8_SRGB, 4, true),

        94 | 95 => bc(dxgi, VK_FORMAT_BC6H_UFLOAT_BLOCK, 16, false),
        96 => bc(dxgi, VK_FORMAT_BC6H_SFLOAT_BLOCK, 16, false),
        97 | 98 => bc(dxgi, VK_FORMAT_BC7_UNORM_BLOCK, 16, false),
        99 => bc(dxgi, VK_FORMAT_BC7_SRGB_BLOCK, 16, true),

        115 => color(dxgi, VK_FORMAT_A4R4G4B4_UNORM_PACK16, 2, false),

        116 | 117 => color(dxgi, VK_FORMAT_A2B10G10R10_UNORM_PACK32, 4, false),
        118..=120 => {
            let vk_fmt = if support.d16_unorm_s8_uint {
                VK_FORMAT_D16_UNORM_S8_UINT
            } else {
                VK_FORMAT_D32_SFLOAT_S8_UINT
            };
            ds(dxgi, vk_fmt, 2, true, true)
        }
        189 => color(dxgi, VK_FORMAT_A2B10G10R10_SNORM_PACK32, 4, false),
        190 => color(dxgi, VK_FORMAT_R4G4_UNORM_PACK8, 1, false),
        191 => color(dxgi, VK_FORMAT_R8G8B8A8_UINT, 4, false),

        _ => return None,
    };
    Some(info)
}

pub fn dxgi_to_vk_format(dxgi: u32) -> Option<VkFormat> {
    dxgi_format_info(dxgi).map(|f| f.vk_format)
}

pub fn dxgi_to_vk_format_for(dxgi: u32, support: FormatSupport) -> Option<VkFormat> {
    dxgi_format_info_for(dxgi, support).map(|f| f.vk_format)
}

pub fn depth_family(dxgi: u32) -> Option<u32> {
    match dxgi {
        19..=22 => Some(20),
        39..=41 => Some(40),
        44..=47 => Some(45),
        53..=59 => Some(55),
        118..=120 => Some(118),
        _ => None,
    }
}

pub fn resource_format(dxgi: u32, flags: u32) -> u32 {
    match (dxgi, depth_family(dxgi)) {
        (_, Some(depth)) if flags & 0x2 != 0 => depth,
        (65, _) if flags & 0x1 == 0 => 61,
        _ => dxgi,
    }
}

pub fn alpha_in_red(image: &FormatInfo, view_dxgi: u32) -> bool {
    view_dxgi == 65 && image.vk_format != VK_FORMAT_A8_UNORM_KHR
}

pub fn is_stencil_view(dxgi: u32) -> bool {
    matches!(dxgi, 22 | 47 | 120)
}

pub fn view_format(image: &FormatInfo, view_dxgi: u32, attachment: bool, stencil_plane: bool) -> (VkFormat, VkFlags) {
    if image.is_depth_stencil() {
        let aspect = if attachment {
            image.aspect_mask()
        } else if (stencil_plane || is_stencil_view(view_dxgi)) && image.has_stencil {
            VK_IMAGE_ASPECT_STENCIL_BIT
        } else if image.has_depth {
            VK_IMAGE_ASPECT_DEPTH_BIT
        } else {
            VK_IMAGE_ASPECT_STENCIL_BIT
        };
        return (image.vk_format, aspect);
    }
    let format = dxgi_format_info(view_dxgi)
        .filter(|v| {
            !v.is_depth_stencil()
                && (v.vk_format == VK_FORMAT_A8_UNORM_KHR) == (image.vk_format == VK_FORMAT_A8_UNORM_KHR)
                && v.element_bytes == image.element_bytes
                && v.block_dim == image.block_dim
                && v.is_compressed == image.is_compressed
        })
        .map_or(image.vk_format, |v| v.vk_format);
    (format, VK_IMAGE_ASPECT_COLOR_BIT)
}

fn format_features(ctx: &VkContext, format: VkFormat) -> (VkFlags, VkFlags) {
    static FEATURES: Mutex<Option<HashMap<VkFormat, (VkFlags, VkFlags)>>> = Mutex::new(None);
    let mut cache = FEATURES.lock().unwrap_or_else(|e| e.into_inner());
    *cache.get_or_insert_with(HashMap::new).entry(format).or_insert_with(|| {
        let mut props = VkFormatProperties::default();
        unsafe { (ctx.inst.get_physical_device_format_properties)(ctx.physical_device, format, &mut props) };
        (props.optimalTilingFeatures, props.linearTilingFeatures)
    })
}

pub(crate) fn blends_into(ctx: &VkContext, format: VkFormat, linear: bool) -> bool {
    let (optimal, linear_features) = format_features(ctx, format);
    renders_and_blends(optimal, linear_features, linear)
}

fn renders_and_blends(optimal: VkFlags, linear_features: VkFlags, linear: bool) -> bool {
    let both = VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT | VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BLEND_BIT;
    let features = if linear { linear_features } else { optimal };
    features & both == both
}

pub fn view_usage_for_features(features: VkFlags, usage: VkFlags) -> VkFlags {
    let mut kept = usage & (VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
    for (bit, need) in [
        (VK_IMAGE_USAGE_SAMPLED_BIT, VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT),
        (VK_IMAGE_USAGE_STORAGE_BIT, VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT),
        (VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT),
        (VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT),
    ] {
        if usage & bit != 0 && features & need != 0 {
            kept |= bit;
        }
    }
    if kept == 0 { VK_IMAGE_USAGE_TRANSFER_SRC_BIT } else { kept }
}

pub fn view_usage(ctx: &VkContext, format: VkFormat, usage: VkFlags, linear: bool) -> VkFlags {
    let (optimal, linear_features) = format_features(ctx, format);
    view_usage_for_features(if linear { linear_features } else { optimal }, usage)
}

pub struct SharedMemoryHeap {
    ctx: &'static VkContext,
    pub memory: VkDeviceMemory,
    pub size: VkDeviceSize,
    pub memory_type: u32,
}

impl SharedMemoryHeap {
    pub fn allocate(
        ctx: &'static VkContext,
        size: VkDeviceSize,
        memory_type_bits: u32,
    ) -> Result<Self, VkError> {
        let memory_type = ctx
            .find_memory_type(memory_type_bits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0)
            .ok_or_else(|| {
                VkError::Unsupported(format!(
                    "no DEVICE_LOCAL memory type matching bits={memory_type_bits:#x}"
                ))
            })?;
        let alloc = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: size,
            memoryTypeIndex: memory_type,
        };
        let mut memory = VK_NULL_HANDLE;
        crate::footprint::site(crate::footprint::Site::SharedHeap);
        let allocated = unsafe { (ctx.dev.allocate_memory)(ctx.device, &alloc, std::ptr::null(), &mut memory) };
        VkError::check("vkAllocateMemory(SharedMemoryHeap)", allocated)?;
        Ok(Self {
            ctx,
            memory,
            size,
            memory_type,
        })
    }
}

impl Drop for SharedMemoryHeap {
    fn drop(&mut self) {
        if self.memory != VK_NULL_HANDLE {
            unsafe { (self.ctx.dev.free_memory)(self.ctx.device, self.memory, std::ptr::null()) };
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NativeImageDesc {
    pub dxgi_format: u32,
    pub image_type: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub samples: u32,
    pub usage: VkFlags,
    pub flags: VkFlags,
    pub is_cube: bool,
    pub exclusive: bool,
}

impl NativeImageDesc {
    pub fn tex2d(dxgi_format: u32, width: u32, height: u32, mip_levels: u32) -> Self {
        Self {
            dxgi_format,
            image_type: VK_IMAGE_TYPE_2D,
            width,
            height,
            depth: 1,
            mip_levels: mip_levels.max(1),
            array_layers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            usage: VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            flags: 0,
            is_cube: false,
            exclusive: false,
        }
    }

    pub fn tex2d_array(
        dxgi_format: u32,
        width: u32,
        height: u32,
        array_layers: u32,
        mip_levels: u32,
    ) -> Self {
        Self {
            array_layers: array_layers.max(1),
            ..Self::tex2d(dxgi_format, width, height, mip_levels)
        }
    }

    pub fn tex3d(dxgi_format: u32, width: u32, height: u32, depth: u32, mip_levels: u32) -> Self {
        Self {
            dxgi_format,
            image_type: VK_IMAGE_TYPE_3D,
            width,
            height,
            depth: depth.max(1),
            mip_levels: mip_levels.max(1),
            array_layers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            usage: VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            flags: 0,
            is_cube: false,
            exclusive: false,
        }
    }

    pub fn render_target(dxgi_format: u32, width: u32, height: u32) -> Self {
        let mut d = Self::tex2d(dxgi_format, width, height, 1);
        d.usage |= VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
        d
    }

    pub fn depth_stencil(dxgi_format: u32, width: u32, height: u32) -> Self {
        Self {
            dxgi_format,
            image_type: VK_IMAGE_TYPE_2D,
            width,
            height,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            usage: VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT
                | VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            flags: 0,
            is_cube: false,
            exclusive: false,
        }
    }

    pub fn mip_extent(&self, mip: u32) -> (u32, u32, u32) {
        let w = (self.width >> mip).max(1);
        let h = if self.image_type == VK_IMAGE_TYPE_1D {
            1
        } else {
            (self.height >> mip).max(1)
        };
        let d = if self.image_type == VK_IMAGE_TYPE_3D {
            (self.depth >> mip).max(1)
        } else {
            1
        };
        (w, h, d)
    }

    pub fn mip_element_extent(&self, mip: u32, block_dim: u32) -> (u32, u32, u32) {
        let (w, h, d) = self.mip_extent(mip);
        (w.div_ceil(block_dim), h.div_ceil(block_dim), d)
    }
}

pub struct NativeImage {
    ctx: &'static VkContext,
    pub image: VkImage,
    pub memory: VkDeviceMemory,
    pub memory_offset: VkDeviceSize,
    pub memory_size: VkDeviceSize,
    allocation: Option<Arc<super::memory::Allocation>>,

    pub desc: NativeImageDesc,
    pub format_info: FormatInfo,
    pub effective_usage: VkFlags,
    pub effective_flags: VkFlags,
    pub view_formats: [VkFormat; 2],
    pub view_format_count: u32,
    pub linear: bool,

    pub default_view: VkImageView,
    pub depth_view: Option<VkImageView>,
    pub stencil_view: Option<VkImageView>,
    pub dsv_view: Option<VkImageView>,

    storage_views: Mutex<HashMap<(u32, u32, VkFormat), VkImageView>>,
    retile_views: Box<[std::sync::atomic::AtomicU64]>,
    paged: Option<Paged>,
    tally: Option<Tally>,
    urgent_init_pending: std::sync::atomic::AtomicBool,
}

const PAGE: u64 = 64 << 10;

static LET_GO: Mutex<std::collections::VecDeque<LetGo>> = Mutex::new(std::collections::VecDeque::new());
const LET_GO_KEPT: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq)]
struct LetGo {
    at: u64,
    len: u64,
    how: &'static str,
    frame: u64,
    mip: u32,
    width: u32,
    height: u32,
    mips: u32,
    format: u32,
}

fn note_let_go(entry: LetGo) {
    let mut ring = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
    if ring.len() >= LET_GO_KEPT {
        ring.pop_front();
    }
    ring.push_back(entry);
}

fn covering(ring: &std::collections::VecDeque<LetGo>, at: u64, len: u64, most: usize) -> Vec<LetGo> {
    let end = at.saturating_add(len.max(1));
    ring.iter().rev().filter(|e| e.at < end && e.at.saturating_add(e.len) > at).take(most).copied().collect()
}

pub fn let_go_over(at: u64, len: u64) -> Option<Vec<String>> {
    let ring = match LET_GO.try_lock() {
        Ok(ring) => ring,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    let found = covering(&ring, at, len, 4)
        .into_iter()
        .map(|e| {
            format!(
                "{} at {:#x}+{:#x} in frame {} (now {}): an image of {}x{}, {} levels, dxgi format {}, kept from level {}",
                e.how,
                e.at,
                e.len,
                e.frame,
                crate::frame::current(),
                e.width,
                e.height,
                e.mips,
                e.format,
                e.mip
            )
        })
        .collect();
    Some(found)
}

struct PagedHeld {
    held: Mutex<Held>,
    bytes: std::sync::atomic::AtomicU64,
    small: bool,
}

impl PagedHeld {
    fn new(small: bool) -> Self {
        Self {
            held: Mutex::new(Held::default()),
            bytes: std::sync::atomic::AtomicU64::new(0),
            small,
        }
    }

    fn lock(&self) -> pengvin_probe::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bytes_relaxed(&self) -> u64 {
        self.bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_bytes_in(&self, share: &Share, held: &mut Held, to: u64) {
        if self.small {
            share.held(held.bytes, to);
        }
        held.bytes = to;
        self.bytes.store(to, std::sync::atomic::Ordering::Relaxed);
    }
}

struct Paged {
    space: super::memory::Allocation,
    from: Vec<u64>,
    state: PagedHeld,
}

#[derive(Default)]
struct Held {
    bytes: u64,
    asked: u64,
    ticket: u64,
    runs: Vec<(u64, super::memory::Allocation)>,
    uncovered_pending: u32,
}

#[inline]
fn mip_range_mask(start: u32, end: u32) -> u32 {
    let s = start.min(31);
    let e = end.min(32);
    if s >= e {
        0
    } else {
        u32::MAX.checked_shl(e - s).map_or(u32::MAX, |hi| !hi) << s
    }
}

#[inline]
fn mask_to_range(mask: u32, empty_at: u32) -> std::ops::Range<u32> {
    if mask == 0 {
        empty_at..empty_at
    } else {
        mask.trailing_zeros()..(32 - mask.leading_zeros())
    }
}

pub struct RelocatePlan {
    ticket: u64,
    base: u64,
    scratch: super::memory::Allocation,
    scratch_mapped_len: u64,
    copies: Vec<(u64, u64, u64)>,
    replacements: Vec<(u64, u64, Vec<super::memory::Allocation>)>,
    total_bytes: u64,
}

impl RelocatePlan {
    pub fn copies(&self) -> &[(u64, u64, u64)] {
        &self.copies
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn unmap_scratch(&mut self) -> bool {
        let mapped_len = std::mem::replace(&mut self.scratch_mapped_len, 0);
        if mapped_len > 0
            && !crate::um::hide_image_pages(self.scratch.address as usize, mapped_len as usize)
        {
            kept_after_failed_mapping(
                self.scratch.address,
                std::mem::take(&mut self.replacements)
                    .into_iter()
                    .flat_map(|(_, _, runs)| runs),
            );
            return false;
        }
        true
    }
}

impl Drop for RelocatePlan {
    fn drop(&mut self) {
        let mapped_len = std::mem::replace(&mut self.scratch_mapped_len, 0);
        if mapped_len > 0
            && !crate::um::hide_image_pages(self.scratch.address as usize, mapped_len as usize)
        {
            kept_after_failed_mapping(
                self.scratch.address,
                std::mem::take(&mut self.replacements)
                    .into_iter()
                    .flat_map(|(_, _, runs)| runs),
            );
        }
    }
}

static PAGED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
static ZERO: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub(crate) fn note_drop_zeroed(bytes: u64) {
    noted(&ZERO[2], bytes);
}

fn noted(counter: &std::sync::atomic::AtomicU64, n: u64) {
    if pengvin_probe::ON {
        counter.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
}

const SMALL: u64 = 256 << 10;
const STEP_4K: u64 = 4 << 10;

fn taken_by_path(paged: bool, driver: u64) -> u64 {
    if paged { driver.max(1).next_multiple_of(PAGE) } else { super::memory::granted(driver) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tally {
    paged: bool,
    layout: u64,
    driver: u64,
    taken: u64,
    in_4k_steps: u64,
    fell_back: bool,
    twin: bool,
}

impl Tally {
    fn new(paged: bool, layout: u64, driver: u64) -> Tally {
        Tally {
            paged,
            layout,
            driver,
            taken: taken_by_path(paged, driver),
            in_4k_steps: layout.max(1).next_multiple_of(STEP_4K),
            fell_back: false,
            twin: false,
        }
    }

    fn fell_back(mut self) -> Tally {
        self.fell_back = true;
        self
    }

    fn small(&self) -> bool {
        self.driver < SMALL
    }
}

#[derive(Default)]
struct Share {
    cells: Mutex<[u64; 14]>,
}

pub struct Sums {
    pub whole: [u64; 6],
    pub paged: [u64; 6],
    pub paged_held: u64,
    pub twins_taken: u64,
}

impl Share {
    const fn new() -> Share {
        Share { cells: Mutex::new([0; 14]) }
    }

    fn cells(&self) -> pengvin_probe::MutexGuard<'_, [u64; 14]> {
        self.cells.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, t: &Tally) {
        if !pengvin_probe::ON {
            return;
        }
        let mut c = self.cells();
        if t.small() {
            let at = usize::from(t.paged) * 6;
            c[at] += 1;
            c[at + 1] += t.layout;
            c[at + 2] += t.driver;
            c[at + 3] += t.taken;
            c[at + 4] += t.in_4k_steps;
            c[at + 5] += u64::from(t.fell_back);
        }
        if t.twin {
            c[13] += t.taken;
        }
    }

    fn sub(&self, t: &Tally) {
        if !pengvin_probe::ON {
            return;
        }
        let mut c = self.cells();
        if t.small() {
            let at = usize::from(t.paged) * 6;
            c[at] = c[at].saturating_sub(1);
            c[at + 1] = c[at + 1].saturating_sub(t.layout);
            c[at + 2] = c[at + 2].saturating_sub(t.driver);
            c[at + 3] = c[at + 3].saturating_sub(t.taken);
            c[at + 4] = c[at + 4].saturating_sub(t.in_4k_steps);
            c[at + 5] = c[at + 5].saturating_sub(u64::from(t.fell_back));
        }
        if t.twin {
            c[13] = c[13].saturating_sub(t.taken);
        }
    }

    fn held(&self, from: u64, to: u64) {
        if !pengvin_probe::ON {
            return;
        }
        let mut c = self.cells();
        c[12] = c[12].saturating_sub(from) + to;
    }

    fn mark_twin(&self, t: &mut Tally) {
        if pengvin_probe::ON && !t.twin {
            t.twin = true;
            self.cells()[13] += t.taken;
        }
    }

    fn read(&self) -> Sums {
        let c = self.cells();
        Sums {
            whole: std::array::from_fn(|k| c[k]),
            paged: std::array::from_fn(|k| c[6 + k]),
            paged_held: c[12],
            twins_taken: c[13],
        }
    }
}

static SHARE: Share = Share::new();

pub fn small_image_sums() -> Sums {
    SHARE.read()
}

fn raw_image_bytes(desc: &NativeImageDesc, info: FormatInfo) -> u64 {
    let block = info.block_dim.max(1);
    let mips = desc.mip_levels.max(1);
    let layers = if desc.image_type == VK_IMAGE_TYPE_3D {
        1
    } else {
        u64::from(desc.array_layers.max(1))
    };
    let mut sum = 0u64;
    for mip in 0..mips {
        let w = u64::from((desc.width.max(1) >> mip).max(1).div_ceil(block));
        let h = if desc.image_type == VK_IMAGE_TYPE_1D {
            1
        } else {
            u64::from((desc.height.max(1) >> mip).max(1).div_ceil(block))
        };
        let d = if desc.image_type == VK_IMAGE_TYPE_3D {
            u64::from((desc.depth.max(1) >> mip).max(1))
        } else {
            1
        };
        sum = sum.saturating_add(
            w.saturating_mul(h)
                .saturating_mul(d)
                .saturating_mul(u64::from(info.element_bytes)),
        );
    }
    sum.saturating_mul(layers)
}

fn prefer_4k_alignment(desc: &NativeImageDesc, info: FormatInfo, usage: VkFlags) -> bool {
    if info.is_depth_stencil()
        || usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT != 0
        || desc.samples > VK_SAMPLE_COUNT_1_BIT
    {
        return false;
    }
    let plain = desc.image_type == VK_IMAGE_TYPE_2D && desc.array_layers <= 1 && !desc.is_cube;
    if plain {
        let side = |texels: u32| texels.max(1).div_ceil(info.block_dim.max(1));
        if let Some(from_64k) = super::layout::prefixes(
            side(desc.width),
            side(desc.height),
            desc.mip_levels.max(1),
            info.element_bytes,
            PAGE,
        ) {
            return from_64k[0] < SMALL;
        }
    }
    raw_image_bytes(desc, info) < SMALL
}

/// `dev.targets_on_card`: an image of ours (held, not aliased) used as a render target or depth goes to card-only
/// memory. Images used only as storage or sampled (the depth twins, FSR 4's own output, textures) stay in title
/// memory: those are the ones copies, retiles and the title's descriptors reach by their bytes.
fn targets_on_card(desc: &NativeImageDesc, params: &CreateParams) -> bool {
    use super::memory::ImageUse;
    crate::settings::settings().targets_on_card != crate::settings::TargetsOnCard::Off
        && params.flags & VK_IMAGE_CREATE_ALIAS_BIT == 0
        && matches!(spill_use(desc, params), ImageUse::Target | ImageUse::Depth)
}

fn spill_use(desc: &NativeImageDesc, params: &CreateParams) -> super::memory::ImageUse {
    super::memory::ImageUse::of(desc.usage | (params.usage & VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT))
}

fn layout_sum(desc: &NativeImageDesc, info: FormatInfo, reqs: &VkMemoryRequirements) -> (u64, bool) {
    let plain = desc.image_type == VK_IMAGE_TYPE_2D
        && desc.array_layers == 1
        && desc.samples <= VK_SAMPLE_COUNT_1_BIT
        && !desc.is_cube
        && !info.is_depth_stencil();
    let side = |texels: u32| texels.max(1).div_ceil(info.block_dim.max(1));
    plain
        .then(|| {
            super::layout::prefixes(side(desc.width), side(desc.height), desc.mip_levels, info.element_bytes, reqs.alignment)
        })
        .flatten()
        .filter(|from| from[0].next_multiple_of(reqs.alignment) == reqs.size)
        .map_or((reqs.size, true), |from| (from[0], false))
}

pub fn paged_counts() -> [u64; 6] {
    std::array::from_fn(|k| PAGED[k].load(std::sync::atomic::Ordering::Relaxed))
}

pub fn zero_counts() -> [u64; 3] {
    std::array::from_fn(|k| ZERO[k].load(std::sync::atomic::Ordering::Relaxed))
}

fn kept_after_failed_mapping(at: u64, runs: impl IntoIterator<Item = super::memory::Allocation>) {
    use std::sync::atomic::Ordering;
    let bytes = runs
        .into_iter()
        .map(|run| {
            std::mem::ManuallyDrop::new(run).size
        })
        .sum::<u64>();
    let times = PAGED[4].fetch_add(1, Ordering::Relaxed) + 1;
    PAGED[5].fetch_add(bytes, Ordering::Relaxed);
    if times.is_power_of_two() {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            kb = bytes >> 10,
            times,
            "image memory: the driver did not show or hide an image's pages, which the card may still reach there; they are kept and never given to another image"
        );
    }
}

impl Paged {
    fn new(
        ctx: &'static VkContext,
        desc: &NativeImageDesc,
        info: FormatInfo,
        reqs: &VkMemoryRequirements,
    ) -> Option<(Paged, VkDeviceMemory, VkDeviceSize)> {
        use std::sync::atomic::Ordering;
        let plain = desc.image_type == VK_IMAGE_TYPE_2D
            && desc.array_layers == 1
            && desc.samples <= VK_SAMPLE_COUNT_1_BIT
            && !desc.is_cube
            && !info.is_depth_stencil()
            && reqs.alignment >= PAGE
            && super::memory::sparse(ctx);
        if !plain {
            return None;
        }
        let side = |texels: u32| texels.max(1).div_ceil(info.block_dim.max(1));
        let from = super::layout::prefixes(side(desc.width), side(desc.height), desc.mip_levels, info.element_bytes, reqs.alignment)
            .filter(|from| from[0].next_multiple_of(reqs.alignment) == reqs.size);
        let Some(from) = from else {
            if PAGED[1].fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::warn!(
                    format = desc.dxgi_format,
                    width = desc.width,
                    height = desc.height,
                    mips = desc.mip_levels,
                    size = reqs.size,
                    alignment = reqs.alignment,
                    "image memory: the driver's size for an image is not what its mip layout adds up to; such images keep whole memory"
                );
            }
            return None;
        };
        let space = super::memory::reserve(ctx, reqs.size, reqs.alignment)?;
        let (memory, offset, kind) = crate::um::identity_memory_at(space.address, reqs.size)?;
        if reqs.memoryTypeBits & (1 << kind) == 0 {
            return None;
        }
        noted(&PAGED[0], 1);
        Some((Paged { space, from, state: PagedHeld::new(reqs.size < SMALL) }, memory, offset))
    }

    fn set_bytes(&self, held: &mut Held, to: u64) {
        self.state.set_bytes_in(&SHARE, held, to);
    }

    fn held(&self) -> pengvin_probe::MutexGuard<'_, Held> {
        self.state.lock()
    }

    fn held_bytes(&self) -> u64 {
        self.state.bytes_relaxed()
    }

    fn level(&self, mip: u32) -> u64 {
        self.from[(mip as usize).min(self.from.len() - 1)]
    }
}

fn finest_held(from: &[u64], bytes: u64) -> u32 {
    from.iter().position(|&f| f <= bytes).unwrap_or(from.len().saturating_sub(1)) as u32
}

// SAFETY: Storage view cache is guarded by Mutex; Vulkan handles are immutable after creation.
unsafe impl Send for NativeImage {}
unsafe impl Sync for NativeImage {}

const fn needs_unrestricted_mutability(dxgi_format: u32) -> bool {
    matches!(
        dxgi_format,
        1 | 5 | 9 | 15 | 23 | 27 | 33 | 39 | 42 | 48 | 53 | 60 | 67 | 90 | 92
    )
}

const fn dcc_compatible_format_pair(vk_format: VkFormat) -> Option<[VkFormat; 2]> {
    match vk_format {
        VK_FORMAT_R8G8B8A8_UNORM | VK_FORMAT_R8G8B8A8_SRGB => {
            Some([VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_R8G8B8A8_SRGB])
        }
        VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_B8G8R8A8_SRGB => {
            Some([VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_B8G8R8A8_SRGB])
        }
        _ => None,
    }
}

fn image_allows_view_format(
    image_format: VkFormat,
    image_flags: VkFlags,
    view_formats: &[VkFormat],
    requested: VkFormat,
) -> bool {
    if requested == image_format {
        return true;
    }
    if image_flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT == 0 {
        return false;
    }
    if !view_formats.is_empty() {
        return view_formats.contains(&requested);
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasIncompatibility {
    MissingStorageUsage,
    MissingColorAttachmentUsage,
    IncompatibleViewFormat {
        entry_vk: VkFormat,
        want_vk: VkFormat,
    },
}

pub fn entry_alias_incompatibility(entry_desc: &NativeImageDesc, want_desc: &NativeImageDesc) -> Option<AliasIncompatibility> {
    let entry_info = dxgi_format_info(entry_desc.dxgi_format)?;
    if entry_info.is_depth_stencil() {
        return None;
    }
    let params = NativeImage::compute_create_params(entry_desc, entry_info, false);
    const VIEW_USAGES: VkFlags = VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
    let asked = dxgi_format_info(want_desc.dxgi_format).map_or(0, |want_info| {
        want_desc.usage & NativeImage::compute_create_params(want_desc, want_info, false).usage & VIEW_USAGES
    });
    let missing = asked & !params.usage;
    if missing & VK_IMAGE_USAGE_STORAGE_BIT != 0 {
        return Some(AliasIncompatibility::MissingStorageUsage);
    }
    if missing & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT != 0 {
        return Some(AliasIncompatibility::MissingColorAttachmentUsage);
    }
    let (want_vk, _) = view_format(&entry_info, want_desc.dxgi_format, false, false);
    if !image_allows_view_format(
        entry_info.vk_format,
        params.flags,
        &params.view_formats[..params.view_format_count as usize],
        want_vk,
    ) {
        return Some(AliasIncompatibility::IncompatibleViewFormat {
            entry_vk: entry_info.vk_format,
            want_vk,
        });
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CreateParams {
    flags: VkFlags,
    usage: VkFlags,
    view_formats: [VkFormat; 2],
    view_format_count: u32,
    tiling: u32,
}

impl CreateParams {

    #[cfg(test)]
    fn allows_view_format(&self, image_format: VkFormat, requested: VkFormat) -> bool {
        let view_formats = &self.view_formats[..self.view_format_count as usize];
        image_allows_view_format(image_format, self.flags, view_formats, requested)
    }

    #[cfg(test)]
    fn resolve_view_format(
        &self,
        info: &FormatInfo,
        view_dxgi: u32,
        attachment: bool,
        stencil_plane: bool,
    ) -> Option<(VkFormat, VkFlags)> {
        let (fmt, aspect) = view_format(info, view_dxgi, attachment, stencil_plane);
        self.allows_view_format(info.vk_format, fmt).then_some((fmt, aspect))
    }
}

fn alias_allocation_if_eligible(
    effective_flags: VkFlags,
    allocation: Option<&Arc<super::memory::Allocation>>,
) -> Option<Arc<super::memory::Allocation>> {
    if (effective_flags & VK_IMAGE_CREATE_ALIAS_BIT) == 0 {
        return None;
    }
    allocation.filter(|a| a.is_aliasable()).cloned()
}

fn validate_aliased_from_allocation(
    allocation: &super::memory::Allocation,
    reqs: &VkMemoryRequirements,
) -> Result<(), VkError> {
    if !allocation.is_aliasable() {
        return Err(VkError::Unsupported(
            "aliased_from refuses to alias onto an allocation whose primary image lacked VK_IMAGE_CREATE_ALIAS_BIT"
                .into(),
        ));
    }
    let fits = reqs.memoryTypeBits & (1 << allocation.memory_type) != 0
        && allocation.offset.is_multiple_of(reqs.alignment.max(1))
        && reqs.size <= allocation.size;
    if !fits {
        return Err(VkError::Unsupported(format!(
            "aliased_from image needs {:#x} bytes aligned {:#x} in types {:#x}, shared allocation offers {:#x} at {:#x} of type {}",
            reqs.size, reqs.alignment, reqs.memoryTypeBits, allocation.size, allocation.offset, allocation.memory_type
        )));
    }
    Ok(())
}

impl NativeImage {
    pub fn allows_view_format(&self, requested: VkFormat) -> bool {
        image_allows_view_format(
            self.format_info.vk_format,
            self.effective_flags,
            &self.view_formats[..self.view_format_count as usize],
            requested,
        )
    }

    fn compute_create_params(
        desc: &NativeImageDesc,
        info: FormatInfo,
        aliased: bool,
    ) -> CreateParams {
        Self::compute_create_params_with(desc, info, aliased, true)
    }

    fn compute_create_params_with(
        desc: &NativeImageDesc,
        info: FormatInfo,
        aliased: bool,
        narrow_rt_flags: bool,
    ) -> CreateParams {
        let mut flags = desc.flags;
        let mut usage = desc.usage
            | VK_IMAGE_USAGE_SAMPLED_BIT
            | VK_IMAGE_USAGE_TRANSFER_SRC_BIT
            | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
        let mut view_formats = [VK_FORMAT_UNDEFINED; 2];
        let mut view_format_count = 0;

        if aliased {
            flags |= VK_IMAGE_CREATE_ALIAS_BIT;
        }
        if desc.is_cube && desc.image_type == VK_IMAGE_TYPE_2D && desc.array_layers >= 6 {
            flags |= VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT;
        }

        if info.is_depth_stencil() {
            usage |= VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT;
            usage &= !VK_IMAGE_USAGE_STORAGE_BIT;
            usage &= !VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
        } else if info.is_compressed {
            flags |= VK_IMAGE_CREATE_BLOCK_TEXEL_VIEW_COMPATIBLE_BIT | VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT;
            usage &= !VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
            if !(desc.image_type == VK_IMAGE_TYPE_3D && info.element_bytes == 16) {
                flags |= VK_IMAGE_CREATE_EXTENDED_USAGE_BIT;
                usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            } else {
                usage &= !VK_IMAGE_USAGE_STORAGE_BIT;
            }
        } else if narrow_rt_flags && (desc.usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT) != 0 {
            let allow_storage = (desc.usage & VK_IMAGE_USAGE_STORAGE_BIT) != 0
                && desc.samples <= VK_SAMPLE_COUNT_1_BIT
                && info.storage_view_format != VK_FORMAT_UNDEFINED;
            if allow_storage {
                usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            } else {
                usage &= !VK_IMAGE_USAGE_STORAGE_BIT;
            }

            if desc.dxgi_format == 41 && allow_storage {
                // indexed image atomics need an unsigned view of R32_FLOAT.
                flags |= VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT;
                view_formats = [VK_FORMAT_R32_SFLOAT, VK_FORMAT_R32_UINT];
                view_format_count = 2;
            } else if needs_unrestricted_mutability(desc.dxgi_format) {
                flags |= VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT;
            } else if let Some(pair) = dcc_compatible_format_pair(info.vk_format) {
                flags |= VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT;
                if info.is_srgb && allow_storage {
                    flags |= VK_IMAGE_CREATE_EXTENDED_USAGE_BIT;
                }
                view_formats = pair;
                view_format_count = 2;
            }
        } else {
            flags |= VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT;
            if desc.samples <= VK_SAMPLE_COUNT_1_BIT
                && info.storage_view_format != VK_FORMAT_UNDEFINED
            {
                usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            }
        }

        CreateParams { flags, usage, view_formats, view_format_count, tiling: VK_IMAGE_TILING_OPTIMAL }
    }

    fn with_image_create_info<R>(
        desc: &NativeImageDesc,
        info: FormatInfo,
        params: &CreateParams,
        extra_next: *const std::ffi::c_void,
        f: impl FnOnce(&VkImageCreateInfo) -> R,
    ) -> R {
        let format_list = VkImageFormatListCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
            pNext: extra_next,
            viewFormatCount: params.view_format_count,
            pViewFormats: params.view_formats.as_ptr(),
        };
        let next = if params.view_format_count > 0 {
            (&raw const format_list).cast()
        } else {
            extra_next
        };
        let ci = Self::make_image_create_info(desc, info, params.flags, params.usage, params.tiling, next);
        f(&ci)
    }

    fn make_image_create_info_with_families(
        desc: &NativeImageDesc,
        info: FormatInfo,
        flags: VkFlags,
        usage: VkFlags,
        tiling: u32,
        next: *const std::ffi::c_void,
        shared_families: Option<&[u32]>,
    ) -> VkImageCreateInfo {
        let shared = (!desc.exclusive)
            .then_some(shared_families)
            .flatten()
            .filter(|f| f.len() > 1);
        VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: next,
            flags,
            imageType: desc.image_type,
            format: info.vk_format,
            extent: VkExtent3D {
                width: desc.width.max(1),
                height: if desc.image_type == VK_IMAGE_TYPE_1D {
                    1
                } else {
                    desc.height.max(1)
                },
                depth: if desc.image_type == VK_IMAGE_TYPE_3D {
                    desc.depth.max(1)
                } else {
                    1
                },
            },
            mipLevels: desc.mip_levels.max(1),
            arrayLayers: if desc.image_type == VK_IMAGE_TYPE_3D {
                1
            } else {
                desc.array_layers.max(1)
            },
            samples: desc.samples.max(VK_SAMPLE_COUNT_1_BIT),
            tiling,
            usage,
            sharingMode: shared.map_or(VK_SHARING_MODE_EXCLUSIVE, |_| VK_SHARING_MODE_CONCURRENT),
            queueFamilyIndexCount: shared.map_or(0, |f| f.len() as u32),
            pQueueFamilyIndices: shared.map_or(std::ptr::null(), |f| f.as_ptr()),
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        }
    }

    fn make_image_create_info(
        desc: &NativeImageDesc,
        info: FormatInfo,
        flags: VkFlags,
        usage: VkFlags,
        tiling: u32,
        next: *const std::ffi::c_void,
    ) -> VkImageCreateInfo {
        let shared = VkContext::global().ok().map(|c| c.shared_families.as_slice());
        Self::make_image_create_info_with_families(desc, info, flags, usage, tiling, next, shared)
    }

    pub fn query_memory_requirements(
        ctx: &VkContext,
        desc: &NativeImageDesc,
        aliased: bool,
    ) -> Result<VkMemoryRequirements, VkError> {
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        let params = Self::compute_create_params(desc, info, aliased);
        let mut image = VK_NULL_HANDLE;
        VkError::check(
            "vkCreateImage(query_reqs)",
            Self::with_image_create_info(desc, info, &params, std::ptr::null(), |ci| unsafe {
                (ctx.dev.create_image)(ctx.device, ci, std::ptr::null(), &mut image)
            }),
        )?;
        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut reqs) };
        unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
        Ok(reqs)
    }

    pub fn mark_twin(&mut self) {
        if let Some(tally) = &mut self.tally {
            SHARE.mark_twin(tally);
        }
    }

    pub fn create(ctx: &'static VkContext, desc: NativeImageDesc) -> Result<Self, VkError> {
        Self::create_held(ctx, desc, false)
    }

    pub fn create_held(ctx: &'static VkContext, desc: NativeImageDesc, by_level: bool) -> Result<Self, VkError> {
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        let params = Self::compute_create_params(&desc, info, false);
        let align_4k = VkImageAlignmentControlCreateInfoMESA {
            sType: VK_STRUCTURE_TYPE_IMAGE_ALIGNMENT_CONTROL_CREATE_INFO_MESA,
            pNext: std::ptr::null(),
            maximumRequestedAlignment: STEP_4K as u32,
        };
        let extra_next = if ctx.extensions.image_alignment_4k && prefer_4k_alignment(&desc, info, params.usage) {
            (&raw const align_4k).cast()
        } else {
            std::ptr::null()
        };

        let mut image = VK_NULL_HANDLE;
        VkError::check(
            "vkCreateImage",
            Self::with_image_create_info(&desc, info, &params, extra_next, |ci| unsafe {
                (ctx.dev.create_image)(ctx.device, ci, std::ptr::null(), &mut image)
            }),
        )?;

        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut reqs) };

        if by_level && let Some((paged, memory, offset)) = Paged::new(ctx, &desc, info, &reqs) {
            let res = unsafe { (ctx.dev.bind_image_memory)(ctx.device, image, memory, offset) };
            if res != VK_SUCCESS {
                unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
                return Err(VkError::Vulkan("vkBindImageMemory(paged)", res));
            }
            let (layout, fell_back) = layout_sum(&desc, info, &reqs);
            let tally = Tally::new(true, layout, reqs.size);
            let tally = if fell_back { tally.fell_back() } else { tally };
            let mut made = Self::finish_init(ctx, image, memory, offset, reqs.size, None, desc, info, params)?;
            made.paged = Some(paged);
            SHARE.add(&tally);
            made.tally = Some(tally);
            return Ok(made);
        }

        let card_only = targets_on_card(&desc, &params)
            .then(|| super::memory::allocate_card_only(ctx, &reqs, spill_use(&desc, &params)))
            .flatten();
        let allocated = match card_only {
            Some(allocation) => Ok(allocation),
            None => super::memory::allocate(ctx, &reqs, spill_use(&desc, &params)),
        };
        let mut allocation = match allocated {
            Ok(allocation) => allocation,
            Err(why) => {
                unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
                return Err(why);
            }
        };
        if (params.flags & VK_IMAGE_CREATE_ALIAS_BIT) != 0 {
            allocation.mark_aliasable();
        }
        let res = unsafe {
            (ctx.dev.bind_image_memory)(ctx.device, image, allocation.memory, allocation.offset)
        };
        if res != VK_SUCCESS {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(VkError::Vulkan("vkBindImageMemory", res));
        }
        let (memory, offset) = (allocation.memory, allocation.offset);
        let (layout, fell_back) = layout_sum(&desc, info, &reqs);
        let tally = Tally::new(false, layout, reqs.size);
        let tally = if fell_back { tally.fell_back() } else { tally };
        let mut made = Self::finish_init(ctx, image, memory, offset, reqs.size, Some(Arc::new(allocation)), desc, info, params)?;
        SHARE.add(&tally);
        made.tally = Some(tally);
        Ok(made)
    }

    pub fn create_held_aliased_min(
        ctx: &'static VkContext,
        desc: NativeImageDesc,
        min_size: VkDeviceSize,
        min_alignment: VkDeviceSize,
        required_type_bits: u32,
    ) -> Result<Self, VkError> {
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        let params = Self::compute_create_params(&desc, info, true);

        let mut image = VK_NULL_HANDLE;
        VkError::check(
            "vkCreateImage(aliased_min)",
            Self::with_image_create_info(&desc, info, &params, std::ptr::null(), |ci| unsafe {
                (ctx.dev.create_image)(ctx.device, ci, std::ptr::null(), &mut image)
            }),
        )?;

        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut reqs) };

        let mut alloc_reqs = reqs;
        alloc_reqs.size = alloc_reqs.size.max(min_size);
        alloc_reqs.alignment = alloc_reqs.alignment.max(min_alignment);
        if required_type_bits != 0 && (alloc_reqs.memoryTypeBits & required_type_bits) != 0 {
            alloc_reqs.memoryTypeBits &= required_type_bits;
        }

        let mut allocation = match super::memory::allocate(ctx, &alloc_reqs, spill_use(&desc, &params)) {
            Ok(allocation) => allocation,
            Err(why) => {
                unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
                return Err(why);
            }
        };
        allocation.mark_aliasable();
        let res = unsafe {
            (ctx.dev.bind_image_memory)(ctx.device, image, allocation.memory, allocation.offset)
        };
        if res != VK_SUCCESS {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(VkError::Vulkan("vkBindImageMemory(aliased_min)", res));
        }
        let (memory, offset, alloc_size) = (allocation.memory, allocation.offset, allocation.size);
        let (layout, fell_back) = layout_sum(&desc, info, &reqs);
        let tally = Tally::new(false, layout, alloc_size);
        let tally = if fell_back { tally.fell_back() } else { tally };
        let mut made = Self::finish_init(ctx, image, memory, offset, reqs.size, Some(Arc::new(allocation)), desc, info, params)?;
        SHARE.add(&tally);
        made.tally = Some(tally);
        Ok(made)
    }

    pub(crate) fn create_in_heap(
        ctx: &'static VkContext,
        desc: NativeImageDesc,
        heap: &super::texture_heap::TextureHeap,
    ) -> Result<(Self, super::texture_heap::HeapImage), VkError> {
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        let params = Self::compute_create_params(&desc, info, false);
        let mut placed = Self::with_image_create_info(&desc, info, &params, std::ptr::null(), |ci| heap.create(ci))?;
        let (image, memory, offset, size) = (placed.image, placed.memory, placed.offset, placed.requirements.size);
        match Self::finish_init(ctx, image, memory, offset, size, None, desc, info, params) {
            Ok(made) => Ok((made, placed)),
            Err(why) => {
                placed.image = VK_NULL_HANDLE;
                heap.destroy(placed);
                Err(why)
            }
        }
    }

    pub fn create_aliased_from(
        ctx: &'static VkContext,
        desc: NativeImageDesc,
        allocation: Arc<super::memory::Allocation>,
    ) -> Result<Self, VkError> {
        if !allocation.is_aliasable() {
            return Err(VkError::Unsupported(
                "aliased_from refuses to alias onto an allocation whose primary image lacked VK_IMAGE_CREATE_ALIAS_BIT"
                    .into(),
            ));
        }
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        let params = Self::compute_create_params(&desc, info, true);
        let align_4k = VkImageAlignmentControlCreateInfoMESA {
            sType: VK_STRUCTURE_TYPE_IMAGE_ALIGNMENT_CONTROL_CREATE_INFO_MESA,
            pNext: std::ptr::null(),
            maximumRequestedAlignment: STEP_4K as u32,
        };
        let extra_next = if ctx.extensions.image_alignment_4k && prefer_4k_alignment(&desc, info, params.usage) {
            (&raw const align_4k).cast()
        } else {
            std::ptr::null()
        };

        let mut image = VK_NULL_HANDLE;
        VkError::check(
            "vkCreateImage(aliased_from)",
            Self::with_image_create_info(&desc, info, &params, extra_next, |ci| unsafe {
                (ctx.dev.create_image)(ctx.device, ci, std::ptr::null(), &mut image)
            }),
        )?;

        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut reqs) };

        if let Err(err) = validate_aliased_from_allocation(&allocation, &reqs) {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(err);
        }
        let (memory, offset) = (allocation.memory, allocation.offset);
        let res = unsafe { (ctx.dev.bind_image_memory)(ctx.device, image, memory, offset) };
        if res != VK_SUCCESS {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(VkError::Vulkan("vkBindImageMemory(aliased_from)", res));
        }
        Self::finish_init(ctx, image, memory, offset, reqs.size, Some(allocation), desc, info, params)
    }

    pub fn create_aliased(
        ctx: &'static VkContext,
        desc: NativeImageDesc,
        memory: VkDeviceMemory,
        memory_offset: VkDeviceSize,
    ) -> Result<Self, VkError> {
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        let params = Self::compute_create_params(&desc, info, true);

        let mut image = VK_NULL_HANDLE;
        VkError::check(
            "vkCreateImage(aliased)",
            Self::with_image_create_info(&desc, info, &params, std::ptr::null(), |ci| unsafe {
                (ctx.dev.create_image)(ctx.device, ci, std::ptr::null(), &mut image)
            }),
        )?;

        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut reqs) };

        if reqs.alignment > 0 && !memory_offset.is_multiple_of(reqs.alignment) {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(VkError::InvalidArgument(format!(
                "aliased image offset {memory_offset:#x} is not aligned to {:#x}",
                reqs.alignment
            )));
        }

        let res = unsafe { (ctx.dev.bind_image_memory)(ctx.device, image, memory, memory_offset) };
        if res != VK_SUCCESS {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(VkError::Vulkan("vkBindImageMemory(aliased)", res));
        }

        Self::finish_init(ctx, image, memory, memory_offset, reqs.size, None, desc, info, params)
    }

    pub fn create_bound(
        ctx: &'static VkContext,
        desc: NativeImageDesc,
        memory: VkDeviceMemory,
        memory_offset: VkDeviceSize,
        room: VkDeviceSize,
        memory_type: u32,
    ) -> Result<Self, VkError> {
        Self::create_bound_tiled(ctx, desc, memory, memory_offset, room, memory_type, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_bound_linear(
        ctx: &'static VkContext,
        desc: NativeImageDesc,
        memory: VkDeviceMemory,
        memory_offset: VkDeviceSize,
        room: VkDeviceSize,
        memory_type: u32,
        row_pitch: VkDeviceSize,
    ) -> Result<Self, VkError> {
        Self::create_bound_tiled(ctx, desc, memory, memory_offset, room, memory_type, Some(row_pitch))
    }

    fn create_bound_tiled(
        ctx: &'static VkContext,
        desc: NativeImageDesc,
        memory: VkDeviceMemory,
        memory_offset: VkDeviceSize,
        room: VkDeviceSize,
        memory_type: u32,
        linear_row_pitch: Option<VkDeviceSize>,
    ) -> Result<Self, VkError> {
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        let mut params = Self::compute_create_params(&desc, info, true);
        if linear_row_pitch.is_some() {
            if desc.image_type != VK_IMAGE_TYPE_2D
                || desc.mip_levels.max(1) != 1
                || desc.array_layers.max(1) != 1
                || desc.samples > VK_SAMPLE_COUNT_1_BIT
                || info.is_depth_stencil()
                || info.is_compressed
            {
                return Err(VkError::Unsupported("linear: not a single-sample 2D colour image of one mip and layer".into()));
            }
            params.tiling = VK_IMAGE_TILING_LINEAR;
            let mut props = VkImageFormatProperties::default();
            let res = unsafe {
                (ctx.inst.get_physical_device_image_format_properties)(
                    ctx.physical_device,
                    info.vk_format,
                    desc.image_type,
                    VK_IMAGE_TILING_LINEAR,
                    params.usage,
                    params.flags,
                    &mut props,
                )
            };
            let bytes = linear_row_pitch.unwrap_or(0).saturating_mul(u64::from(desc.height.max(1)));
            if res != VK_SUCCESS
                || props.maxExtent.width < desc.width.max(1)
                || props.maxExtent.height < desc.height.max(1)
                || props.sampleCounts & VK_SAMPLE_COUNT_1_BIT == 0
                || bytes > props.maxResourceSize
            {
                return Err(VkError::Unsupported(format!(
                    "linear: format {} usage {:#x} flags {:#x} not offered linear ({res})",
                    info.vk_format, params.usage, params.flags
                )));
            }
        }
        let mut image = VK_NULL_HANDLE;
        VkError::check(
            "vkCreateImage(bound)",
            Self::with_image_create_info(&desc, info, &params, std::ptr::null(), |ci| unsafe {
                (ctx.dev.create_image)(ctx.device, ci, std::ptr::null(), &mut image)
            }),
        )?;
        if let Some(want) = linear_row_pitch {
            let sub = VkImageSubresource { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, arrayLayer: 0 };
            let mut layout = VkSubresourceLayout::default();
            unsafe { (ctx.dev.get_image_subresource_layout)(ctx.device, image, &sub, &mut layout) };
            if layout.offset != 0 || layout.rowPitch != want {
                unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
                return Err(VkError::Unsupported(format!(
                    "linear: rows {:#x} apart from {:#x}, the console's {want:#x} apart from 0",
                    layout.rowPitch, layout.offset
                )));
            }
        }
        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut reqs) };
        let fits = reqs.memoryTypeBits & (1 << memory_type) != 0
            && memory_offset.is_multiple_of(reqs.alignment.max(1))
            && reqs.size <= room;
        if !fits {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(VkError::Unsupported(format!(
                "image needs {:#x} bytes aligned {:#x} in types {:#x}, memory offers {room:#x} at {memory_offset:#x} of type {memory_type}",
                reqs.size, reqs.alignment, reqs.memoryTypeBits
            )));
        }
        let res = unsafe { (ctx.dev.bind_image_memory)(ctx.device, image, memory, memory_offset) };
        if res != VK_SUCCESS {
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
            return Err(VkError::Vulkan("vkBindImageMemory(bound)", res));
        }
        Self::finish_init(ctx, image, memory, memory_offset, reqs.size, None, desc, info, params)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_init(
        ctx: &'static VkContext,
        image: VkImage,
        memory: VkDeviceMemory,
        memory_offset: VkDeviceSize,
        memory_size: VkDeviceSize,
        allocation: Option<Arc<super::memory::Allocation>>,
        desc: NativeImageDesc,
        format_info: FormatInfo,
        params: CreateParams,
    ) -> Result<Self, VkError> {
        let effective_flags = params.flags;
        let effective_usage = params.usage;
        let view_type = match desc.image_type {
            VK_IMAGE_TYPE_1D => {
                if desc.array_layers > 1 {
                    VK_IMAGE_VIEW_TYPE_1D_ARRAY
                } else {
                    VK_IMAGE_VIEW_TYPE_1D
                }
            }
            VK_IMAGE_TYPE_3D => VK_IMAGE_VIEW_TYPE_3D,
            _ => {
                if desc.array_layers > 1 {
                    VK_IMAGE_VIEW_TYPE_2D_ARRAY
                } else {
                    VK_IMAGE_VIEW_TYPE_2D
                }
            }
        };

        let make_view = |aspect: VkFlags| -> Result<VkImageView, VkError> {
            let wanted = if aspect == VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT {
                VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT
            } else {
                VK_IMAGE_USAGE_SAMPLED_BIT
            };
            let usage = VkImageViewUsageCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,
                pNext: std::ptr::null(),
                usage: view_usage(ctx, format_info.vk_format, wanted & effective_usage, params.tiling == VK_IMAGE_TILING_LINEAR),
            };
            let vi = VkImageViewCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                pNext: (&raw const usage).cast(),
                flags: 0,
                image,
                viewType: view_type,
                format: format_info.vk_format,
                components: VkComponentMapping::default(),
                subresourceRange: VkImageSubresourceRange {
                    aspectMask: aspect,
                    baseMipLevel: 0,
                    levelCount: desc.mip_levels.max(1),
                    baseArrayLayer: 0,
                    layerCount: if desc.image_type == VK_IMAGE_TYPE_3D {
                        1
                    } else {
                        desc.array_layers.max(1)
                    },
                },
            };
            let mut view = VK_NULL_HANDLE;
            VkError::check("vkCreateImageView", unsafe {
                (ctx.dev.create_image_view)(ctx.device, &vi, std::ptr::null(), &mut view)
            })?;
            Ok(view)
        };

        let cleanup_on_err = |views: &[VkImageView]| {
            for &v in views {
                if v != VK_NULL_HANDLE {
                    unsafe { (ctx.dev.destroy_image_view)(ctx.device, v, std::ptr::null()) };
                }
            }
            unsafe { (ctx.dev.destroy_image)(ctx.device, image, std::ptr::null()) };
        };

        let (default_view, depth_view, stencil_view, dsv_view) = if format_info.is_depth_stencil() {
            let dv = if format_info.has_depth {
                match make_view(VK_IMAGE_ASPECT_DEPTH_BIT) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        cleanup_on_err(&[]);
                        return Err(e);
                    }
                }
            } else {
                None
            };
            let sv = if format_info.has_stencil {
                match make_view(VK_IMAGE_ASPECT_STENCIL_BIT) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        cleanup_on_err(&dv.into_iter().collect::<Vec<_>>());
                        return Err(e);
                    }
                }
            } else {
                None
            };
            let combined = if format_info.has_depth && format_info.has_stencil {
                match make_view(VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT) {
                    Ok(v) => Some(v),
                    Err(e) => {
                        let created: Vec<VkImageView> = dv.into_iter().chain(sv).collect();
                        cleanup_on_err(&created);
                        return Err(e);
                    }
                }
            } else {
                dv.or(sv)
            };
            let primary = dv.or(sv).unwrap_or(VK_NULL_HANDLE);
            (primary, dv, sv, combined)
        } else {
            let cv = match make_view(VK_IMAGE_ASPECT_COLOR_BIT) {
                Ok(v) => v,
                Err(e) => {
                    cleanup_on_err(&[]);
                    return Err(e);
                }
            };
            (cv, None, None, None)
        };

        Ok(Self {
            ctx,
            image,
            memory,
            memory_offset,
            memory_size,
            allocation,
            desc,
            format_info,
            effective_usage,
            effective_flags,
            view_formats: params.view_formats,
            view_format_count: params.view_format_count,
            linear: params.tiling == VK_IMAGE_TILING_LINEAR,
            default_view,
            depth_view,
            stencil_view,
            dsv_view,
            storage_views: Mutex::new(HashMap::new()),
            retile_views: (0..desc.mip_levels.max(1))
                .map(|_| std::sync::atomic::AtomicU64::new(VK_NULL_HANDLE))
                .collect(),
            paged: None,
            tally: None,
            urgent_init_pending: std::sync::atomic::AtomicBool::new(false),
        })
    }

    #[inline]
    pub(crate) fn set_urgent_init_pending(&self, pending: bool) {
        self.urgent_init_pending
            .store(pending, std::sync::atomic::Ordering::Release);
    }

    #[inline]
    pub(crate) fn urgent_init_pending(&self) -> bool {
        self.urgent_init_pending
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn owns_memory(&self) -> bool {
        self.allocation.is_some() || self.paged.is_some()
    }

    /// Whether the image's memory is a card-only type (`dev.targets_on_card`), where GFX12 compresses it.
    pub fn card_only(&self) -> bool {
        self.allocation.as_ref().is_some_and(|a| super::memory::is_card_only(self.ctx, a.memory_type))
    }

    pub fn is_aliasable(&self) -> bool {
        (self.effective_flags & VK_IMAGE_CREATE_ALIAS_BIT) != 0
    }

    pub fn shared_allocation(&self) -> Option<Arc<super::memory::Allocation>> {
        alias_allocation_if_eligible(self.effective_flags, self.allocation.as_ref())
    }

    pub fn is_shared_alias(&self) -> bool {
        self.allocation.is_some() && self.tally.is_none()
    }

    fn note_destroyed(&self, at: u64, len: u64, how: &'static str) {
        note_let_go(LetGo {
            at,
            len,
            how,
            frame: crate::frame::current(),
            mip: 0,
            width: self.desc.width,
            height: self.desc.height,
            mips: self.desc.mip_levels,
            format: self.desc.dxgi_format,
        });
    }

    pub fn span(&self) -> Option<(u64, u64)> {
        if let Some(paged) = &self.paged {
            return Some((paged.space.address, paged.space.size));
        }
        self.allocation.as_ref().filter(|a| a.address != 0).map(|a| (a.address, a.size))
    }

    pub fn address(&self) -> Option<(u64, u64)> {
        if let Some(paged) = &self.paged {
            return Some((paged.space.address, paged.held_bytes().max(PAGE)));
        }
        self.allocation.as_ref().filter(|a| a.address != 0).map(|a| (a.address, a.size))
    }

    pub fn paged(&self) -> bool {
        self.paged.is_some()
    }

    pub fn held(&self) -> u64 {
        self.paged.as_ref().map_or(self.memory_size, Paged::held_bytes)
    }

    pub fn level_bytes(&self, mip: u32) -> Option<u64> {
        self.paged.as_ref().map(|paged| paged.level(mip))
    }

    /// The bytes the image holds now, without waiting: None while another thread holds its pages'
    /// lock. For the device-loss report, which must not wait.
    pub fn try_held(&self) -> Option<u64> {
        self.paged
            .as_ref()
            .map_or(Some(self.memory_size), |paged| held_bytes_now(&paged.state.held))
    }

    fn build_reach_batch(
        base: u64,
        start_at: u64,
        runs: &[super::memory::Allocation],
    ) -> Vec<crate::um::ImagePageMap> {
        let mut offset_at = start_at;
        runs.iter()
            .map(|run| {
                let entry = crate::um::ImagePageMap {
                    id: run.memory as u32,
                    offset: run.offset,
                    len: run.size as usize,
                    at: (base + offset_at) as usize,
                    cpu: run.window == 0,
                };
                offset_at += run.size;
                entry
            })
            .collect()
    }

    fn split_failed_reach_runs(
        runs: Vec<super::memory::Allocation>,
        keep_indices: &[usize],
    ) -> (Vec<super::memory::Allocation>, Vec<super::memory::Allocation>) {
        let mut keep = Vec::with_capacity(keep_indices.len());
        let mut release = Vec::with_capacity(runs.len().saturating_sub(keep_indices.len()));
        for (idx, mut run) in runs.into_iter().enumerate() {
            if keep_indices.contains(&idx) {
                run.mark_dirty();
                keep.push(run);
            } else {
                release.push(run);
            }
        }
        (keep, release)
    }

    pub fn reach(&self, mip: u32) -> bool {
        self.reach_uncovering(mip).is_some()
    }

    pub fn prepare_reach(&self, mip: u32) -> bool {
        self.reach_inner(mip, true).is_some()
    }

    pub fn reach_uncovering(&self, mip: u32) -> Option<std::ops::Range<u32>> {
        self.reach_inner(mip, false)
    }

    fn reach_inner(&self, mip: u32, stash_uncovered: bool) -> Option<std::ops::Range<u32>> {
        let Some(paged) = &self.paged else {
            return Some(mip..mip);
        };
        let want = paged.level(mip);
        let mut held = paged.held();
        if want > held.asked {
            held.asked = want;
            held.ticket += 1;
        }
        if held.bytes >= want {
            if stash_uncovered {
                return Some(mip..mip);
            }
            let pending = std::mem::replace(&mut held.uncovered_pending, 0);
            return Some(mask_to_range(pending, mip));
        }
        let to = finest_held(&paged.from, held.bytes).max(mip);
        let Some(runs) = super::memory::pages(self.ctx, want - held.bytes) else {
            noted(&PAGED[3], 1);
            return None;
        };
        let base = paged.space.address;
        if runs.len() > 1 {
            let start_at = held.bytes;
            let entries = Self::build_reach_batch(base, start_at, &runs);
            let mapped = crate::um::show_image_pages_batch(&entries);
            if let Err(keep_indices) = mapped {
                noted(&PAGED[3], 1);
                let (keep_runs, release_runs) = Self::split_failed_reach_runs(runs, &keep_indices);
                if !keep_runs.is_empty() {
                    kept_after_failed_mapping(base + start_at, keep_runs);
                }
                drop(release_runs);
                return None;
            }
            for mut run in runs {
                let at = held.bytes;
                run.mark_dirty();
                let size = run.size;
                let mut zeroed = 0;
                if !run.unknown().is_empty() {
                    let zero_base = if run.window != 0 { run.window } else { (base + at) as usize };
                    for &(offset, bytes) in run.unknown() {
                        unsafe {
                            std::ptr::write_bytes(
                                (zero_base + offset as usize) as *mut u8,
                                0,
                                bytes as usize,
                            )
                        };
                        zeroed += bytes;
                    }
                }
                noted(&ZERO[0], size);
                noted(&ZERO[1], zeroed);
                if let Some((prev_at, prev_run)) = held.runs.last_mut()
                    && *prev_at + prev_run.size == at
                    && prev_run.can_merge_with(&run)
                {
                    prev_run.merge_adjacent(run);
                } else {
                    held.runs.push((at, run));
                }
                paged.set_bytes(&mut held, at + size);
            }
        } else {
            for mut run in runs {
                let at = held.bytes;
                run.mark_dirty();
                let cpu_map = run.window == 0;
                let mapped = crate::um::show_image_pages(
                    run.memory as u32,
                    run.offset,
                    run.size as usize,
                    (base + at) as usize,
                    cpu_map,
                );
                if !mapped {
                    noted(&PAGED[3], 1);
                    kept_after_failed_mapping(base + at, [run]);
                    return None;
                }
                let size = run.size;
                let mut zeroed = 0;
                if !run.unknown().is_empty() {
                    let zero_base = if run.window != 0 { run.window } else { (base + at) as usize };
                    for &(offset, bytes) in run.unknown() {
                        unsafe {
                            std::ptr::write_bytes(
                                (zero_base + offset as usize) as *mut u8,
                                0,
                                bytes as usize,
                            )
                        };
                        zeroed += bytes;
                    }
                }
                noted(&ZERO[0], size);
                noted(&ZERO[1], zeroed);
                if let Some((prev_at, prev_run)) = held.runs.last_mut()
                    && *prev_at + prev_run.size == at
                    && prev_run.can_merge_with(&run)
                {
                    prev_run.merge_adjacent(run);
                } else {
                    held.runs.push((at, run));
                }
                paged.set_bytes(&mut held, at + size);
            }
        }
        let newly_mask = mip_range_mask(mip, to);
        if stash_uncovered {
            held.uncovered_pending |= newly_mask;
            Some(mip..to)
        } else {
            let combined = std::mem::replace(&mut held.uncovered_pending, 0) | newly_mask;
            Some(mask_to_range(combined, mip))
        }
    }

    pub(crate) fn keep_levels(&self, first: u32) {
        if let Some(paged) = &self.paged {
            let mut held = paged.held();
            if held.asked < held.bytes && paged.level(first) > held.asked {
                held.asked = held.bytes;
                held.ticket += 1;
            }
        }
    }

    pub fn plan_release(&self, mip: u32) -> Option<u64> {
        let paged = self.paged.as_ref()?;
        let want = paged.level(mip);
        let mut held = paged.held();
        if held.bytes <= want || held.asked == want {
            return None;
        }
        held.asked = want;
        held.ticket += 1;
        Some(held.ticket)
    }

    pub fn release_bytes(&self, mip: u32, ticket: u64) -> Option<u64> {
        let paged = self.paged.as_ref()?;
        let want = paged.level(mip);
        let held = paged.held();
        (held.ticket == ticket).then(|| held.bytes.saturating_sub(want))
    }

    pub fn release(&self, mip: u32, ticket: u64) -> Option<(u64, bool)> {
        self.release_if(mip, ticket, || true)
    }

    pub(crate) fn release_if(
        &self,
        mip: u32,
        ticket: u64,
        allowed: impl FnOnce() -> bool,
    ) -> Option<(u64, bool)> {
        let paged = self.paged.as_ref()?;
        let want = paged.level(mip);
        let mut held = paged.held();
        if held.ticket != ticket || held.bytes <= want {
            return None;
        }
        if !allowed() {
            held.asked = held.bytes;
            held.ticket += 1;
            return None;
        }
        let at = paged.space.address + want;
        let bytes = held.bytes - want;
        for &(from, ref run) in &held.runs {
            if run.window == 0 && from + run.size > want {
                let slice_from = from.max(want);
                let slice_len = from + run.size - slice_from;
                unsafe {
                    std::ptr::write_bytes(
                        (paged.space.address + slice_from) as *mut u8,
                        0,
                        slice_len as usize,
                    )
                };
                noted(&ZERO[2], slice_len);
            }
        }
        let hidden = crate::um::hide_image_pages(at as usize, bytes as usize);
        note_let_go(LetGo {
            at,
            len: bytes,
            how: if hidden { "levels let go" } else { "levels let go, their pages kept (hiding them failed)" },
            frame: crate::frame::current(),
            mip,
            width: self.desc.width,
            height: self.desc.height,
            mips: self.desc.mip_levels,
            format: self.desc.dxgi_format,
        });
        let mut gone = Vec::new();
        for (from, mut run) in std::mem::take(&mut held.runs) {
            if from >= want {
                if run.window != 0 {
                    unsafe { std::ptr::write_bytes(run.window as *mut u8, 0, run.size as usize) };
                    noted(&ZERO[2], run.size);
                }
                run.zeroed();
                gone.push(run);
                continue;
            }
            if from + run.size > want
                && let Some(mut rest) = run.split(want - from)
            {
                if rest.window != 0 {
                    unsafe { std::ptr::write_bytes(rest.window as *mut u8, 0, rest.size as usize) };
                    noted(&ZERO[2], rest.size);
                }
                rest.zeroed();
                gone.push(rest);
            }
            held.runs.push((from, run));
        }
        paged.set_bytes(&mut held, want);
        held.uncovered_pending &= !mip_range_mask(0, mip);
        if hidden {
            noted(&PAGED[2], 1);
        } else {
            kept_after_failed_mapping(at, gone);
        }
        Some((bytes, hidden))
    }

    pub fn has_runs_in(&self, target: &super::memory::DrainTarget) -> bool {
        let Some(paged) = &self.paged else {
            return false;
        };
        if paged.held_bytes() == 0 {
            return false;
        }
        let held = paged.held();
        held.asked == held.bytes
            && held
                .runs
                .iter()
                .any(|(_, r)| target.matches(r.block_id(), r.offset, r.size))
    }

    pub fn prepare_relocate(&self, target: &super::memory::DrainTarget) -> Option<RelocatePlan> {
        let paged = self.paged.as_ref()?;
        let (ticket, base, spans) = {
            let held = paged.held();
            if held.asked != held.bytes || held.bytes == 0 {
                return None;
            }
            let spans: Vec<(u64, u64)> = held
                .runs
                .iter()
                .filter(|(_, r)| target.matches(r.block_id(), r.offset, r.size))
                .map(|&(from, ref r)| (from, r.size))
                .collect();
            if spans.is_empty() {
                return None;
            }
            (held.ticket, paged.space.address, spans)
        };
        let total_bytes: u64 = spans.iter().map(|&(_, sz)| sz).sum();
        let scratch = super::memory::reserve(self.ctx, total_bytes, PAGE)?;
        let mut copies = Vec::with_capacity(spans.len());
        let mut replacements = Vec::with_capacity(spans.len());
        let mut scratch_off = 0u64;
        for (from, size) in spans {
            let Some(new_runs) = super::memory::pages_into_existing(self.ctx, size) else {
                if scratch_off > 0 {
                    let hidden = crate::um::hide_image_pages(scratch.address as usize, scratch_off as usize);
                    if !hidden {
                        kept_after_failed_mapping(
                            scratch.address,
                            replacements.into_iter().flat_map(|(_, _, runs): (u64, u64, Vec<_>)| runs),
                        );
                    }
                }
                return None;
            };
            let dst_base = scratch.address + scratch_off;
            let mut sub_off = 0u64;
            let iter = new_runs.into_iter();
            let mut mapped_runs = Vec::new();
            for mut run in iter {
                let run_sz = run.size;
                run.mark_dirty();
                if !crate::um::show_image_pages(
                    run.memory as u32,
                    run.offset,
                    run_sz as usize,
                    (dst_base + sub_off) as usize,
                    false,
                ) {
                    kept_after_failed_mapping(dst_base + sub_off, std::iter::once(run));
                    let mapped_so_far = scratch_off + sub_off;
                    if mapped_so_far > 0 {
                        let hidden = crate::um::hide_image_pages(scratch.address as usize, mapped_so_far as usize);
                        if !hidden {
                            kept_after_failed_mapping(
                                scratch.address,
                                replacements
                                    .into_iter()
                                    .flat_map(|(_, _, runs): (u64, u64, Vec<_>)| runs)
                                    .chain(mapped_runs),
                            );
                        }
                    }
                    return None;
                }
                sub_off += run_sz;
                mapped_runs.push(run);
            }
            copies.push((base + from, dst_base, size));
            replacements.push((from, size, mapped_runs));
            scratch_off += size;
        }
        Some(RelocatePlan {
            ticket,
            base,
            scratch,
            scratch_mapped_len: total_bytes,
            copies,
            replacements,
            total_bytes,
        })
    }

    pub fn commit_relocate(
        &self,
        plan: &mut RelocatePlan,
    ) -> Option<Vec<super::memory::Allocation>> {
        let paged = self.paged.as_ref()?;
        if !plan.unmap_scratch() {
            return None;
        }
        let mut held = paged.held();
        if held.ticket != plan.ticket || held.asked != held.bytes {
            return None;
        }
        for &(from, size, _) in &plan.replacements {
            if !held.runs.iter().any(|(f, r)| *f == from && r.size == size) {
                return None;
            }
        }
        let replacements = std::mem::take(&mut plan.replacements);
        let mut old_runs = Vec::with_capacity(replacements.len());
        for (from, size, new_runs) in replacements {
            let Some(idx) = held.runs.iter().position(|(f, r)| *f == from && r.size == size) else {
                continue;
            };
            let (_, old_run) = held.runs.swap_remove(idx);
            let mut sub_off = 0u64;
            let mut failed = false;
            let mut iter = new_runs.into_iter();
            while let Some(mut run) = iter.next() {
                let run_sz = run.size;
                run.mark_dirty();
                if !crate::um::show_image_pages(
                    run.memory as u32,
                    run.offset,
                    run_sz as usize,
                    (plan.base + from + sub_off) as usize,
                    run.window == 0,
                ) {
                    kept_after_failed_mapping(
                        plan.base + from + sub_off,
                        std::iter::once(run).chain(iter),
                    );
                    failed = true;
                    break;
                }
                held.runs.push((from + sub_off, run));
                sub_off += run_sz;
            }
            if failed {
                kept_after_failed_mapping(plan.base + from, std::iter::once(old_run));
            } else {
                old_runs.push(old_run);
            }
        }
        held.runs.sort_unstable_by_key(|(from, _)| *from);
        Some(old_runs)
    }

    pub fn mip_extent(&self, mip: u32) -> (u32, u32, u32) {
        self.desc.mip_extent(mip)
    }

    pub fn mip_element_extent(&self, mip: u32) -> (u32, u32, u32) {
        self.desc.mip_element_extent(mip, self.format_info.block_dim)
    }

    pub fn storage_view_for_retile(&self, mip: u32) -> Result<VkImageView, VkError> {
        let Some(slot) = self.retile_views.get(mip as usize) else {
            return Err(VkError::InvalidArgument(format!(
                "mip {mip} out of range (mips={})",
                self.desc.mip_levels
            )));
        };
        let cached = slot.load(std::sync::atomic::Ordering::Acquire);
        if cached != VK_NULL_HANDLE {
            return Ok(cached);
        }
        let view_fmt = self.format_info.storage_view_format;
        if view_fmt == VK_FORMAT_UNDEFINED
            || (self.effective_usage & VK_IMAGE_USAGE_STORAGE_BIT) == 0
        {
            return Err(VkError::Unsupported(format!(
                "DXGI format {} does not support direct storage views",
                self.desc.dxgi_format
            )));
        }
        let is_3d = self.desc.image_type == VK_IMAGE_TYPE_3D;
        let layers = if is_3d { 1 } else { self.desc.array_layers.max(1) };
        let view_type = match self.desc.image_type {
            VK_IMAGE_TYPE_1D => if layers > 1 { VK_IMAGE_VIEW_TYPE_1D_ARRAY } else { VK_IMAGE_VIEW_TYPE_1D },
            VK_IMAGE_TYPE_3D => VK_IMAGE_VIEW_TYPE_3D,
            _ => if layers > 1 { VK_IMAGE_VIEW_TYPE_2D_ARRAY } else { VK_IMAGE_VIEW_TYPE_2D },
        };
        let usage = VkImageViewUsageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            usage: VK_IMAGE_USAGE_STORAGE_BIT,
        };
        let vi = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            pNext: (&raw const usage).cast(),
            flags: 0,
            image: self.image,
            viewType: view_type,
            format: view_fmt,
            components: VkComponentMapping::default(),
            subresourceRange: VkImageSubresourceRange {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                baseMipLevel: mip,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: layers,
            },
        };
        let mut view = VK_NULL_HANDLE;
        VkError::check("vkCreateImageView(retile_storage)", unsafe {
            (self.ctx.dev.create_image_view)(self.ctx.device, &vi, std::ptr::null(), &mut view)
        })?;
        match slot.compare_exchange(
            VK_NULL_HANDLE,
            view,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => Ok(view),
            Err(existing) => {
                unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
                Ok(existing)
            }
        }
    }

    pub fn storage_view(&self, mip: u32, layer: u32) -> Result<VkImageView, VkError> {
        self.storage_view_as(mip, layer, self.format_info.storage_view_format)
    }

    pub(crate) fn typed_storage_view(&self) -> Result<VkImageView, VkError> {
        self.storage_view_as(0, 0, self.format_info.vk_format)
    }

    fn storage_view_as(&self, mip: u32, layer: u32, view_fmt: VkFormat) -> Result<VkImageView, VkError> {
        if mip >= self.desc.mip_levels.max(1) {
            return Err(VkError::InvalidArgument(format!(
                "mip {mip} out of range (mips={})",
                self.desc.mip_levels
            )));
        }
        let is_3d = self.desc.image_type == VK_IMAGE_TYPE_3D;
        let eff_layer = if is_3d { 0 } else { layer };
        if !is_3d && eff_layer >= self.desc.array_layers.max(1) {
            return Err(VkError::InvalidArgument(format!(
                "layer {eff_layer} out of range (layers={})",
                self.desc.array_layers
            )));
        }
        if view_fmt == VK_FORMAT_UNDEFINED
            || (self.effective_usage & VK_IMAGE_USAGE_STORAGE_BIT) == 0
        {
            return Err(VkError::Unsupported(format!(
                "DXGI format {} does not support direct storage views",
                self.desc.dxgi_format
            )));
        }

        let key = (mip, eff_layer, view_fmt);
        {
            let cache = self.storage_views.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&view) = cache.get(&key) {
                return Ok(view);
            }
        }

        if view_fmt == self.format_info.vk_format
            && view_usage(self.ctx, view_fmt, VK_IMAGE_USAGE_STORAGE_BIT, self.linear) & VK_IMAGE_USAGE_STORAGE_BIT == 0
        {
            return Err(VkError::Unsupported(format!("no storage image support for format {view_fmt}")));
        }
        let view_type = match self.desc.image_type {
            VK_IMAGE_TYPE_1D => VK_IMAGE_VIEW_TYPE_1D,
            VK_IMAGE_TYPE_3D => VK_IMAGE_VIEW_TYPE_3D,
            _ => VK_IMAGE_VIEW_TYPE_2D,
        };
        let usage = VkImageViewUsageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            usage: VK_IMAGE_USAGE_STORAGE_BIT,
        };
        let vi = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            pNext: (&raw const usage).cast(),
            flags: 0,
            image: self.image,
            viewType: view_type,
            format: view_fmt,
            components: VkComponentMapping::default(),
            subresourceRange: VkImageSubresourceRange {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                baseMipLevel: mip,
                levelCount: 1,
                baseArrayLayer: eff_layer,
                layerCount: 1,
            },
        };
        let mut view = VK_NULL_HANDLE;
        VkError::check("vkCreateImageView(storage)", unsafe {
            (self.ctx.dev.create_image_view)(self.ctx.device, &vi, std::ptr::null(), &mut view)
        })?;

        let mut cache = self.storage_views.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = cache.get(&key) {
            drop(cache);
            unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
            return Ok(existing);
        }
        cache.insert(key, view);
        Ok(view)
    }

    pub fn create_custom_view(
        &self,
        view_type: u32,
        vk_format: VkFormat,
        components: VkComponentMapping,
        subresource_range: VkImageSubresourceRange,
    ) -> Result<VkImageView, VkError> {
        let vi = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            image: self.image,
            viewType: view_type,
            format: vk_format,
            components,
            subresourceRange: subresource_range,
        };
        let mut view = VK_NULL_HANDLE;
        VkError::check("vkCreateImageView(custom)", unsafe {
            (self.ctx.dev.create_image_view)(self.ctx.device, &vi, std::ptr::null(), &mut view)
        })?;
        Ok(view)
    }
}

impl Drop for NativeImage {
    fn drop(&mut self) {
        let dev = &self.ctx.dev;
        let device = self.ctx.device;

        let mut cache = self.storage_views.lock().unwrap_or_else(|e| e.into_inner());
        for (_, view) in cache.drain() {
            if view != VK_NULL_HANDLE {
                unsafe { (dev.destroy_image_view)(device, view, std::ptr::null()) };
            }
        }
        drop(cache);
        for slot in &self.retile_views {
            let view = slot.swap(VK_NULL_HANDLE, std::sync::atomic::Ordering::Relaxed);
            if view != VK_NULL_HANDLE {
                unsafe { (dev.destroy_image_view)(device, view, std::ptr::null()) };
            }
        }

        // Avoid double-destroying views that alias `default_view` (e.g. depth-only / stencil-only).
        let mut destroyed = Vec::with_capacity(4);
        let mut destroy_once = |v: VkImageView| {
            if v != VK_NULL_HANDLE && !destroyed.contains(&v) {
                destroyed.push(v);
                unsafe { (dev.destroy_image_view)(device, v, std::ptr::null()) };
            }
        };
        destroy_once(self.default_view);
        if let Some(v) = self.depth_view {
            destroy_once(v);
        }
        if let Some(v) = self.stencil_view {
            destroy_once(v);
        }
        if let Some(v) = self.dsv_view {
            destroy_once(v);
        }

        if self.image != VK_NULL_HANDLE {
            crate::d3d12x::readback::unregister(self.image);
            unsafe { (dev.destroy_image)(device, self.image, std::ptr::null()) };
        }
        if self.paged.is_none()
            && self.allocation.as_ref().is_none_or(|a| Arc::strong_count(a) == 1)
            && let Some((at, len)) = self.span()
        {
            self.note_destroyed(at, len, "image destroyed");
        }
        if let Some(tally) = self.tally.take() {
            SHARE.sub(&tally);
        }
        if let Some(paged) = &self.paged {
            let mut held = paged.held();
            let runs = std::mem::take(&mut held.runs);
            let hidden = held.bytes == 0
                || crate::um::hide_image_pages(paged.space.address as usize, held.bytes as usize);
            self.note_destroyed(
                paged.space.address,
                paged.space.size,
                if hidden { "image destroyed" } else { "image destroyed, its pages kept (hiding them failed)" },
            );
            if hidden {
                super::memory::retire_zero(runs.into_iter().map(|(_, run)| run).collect());
            } else {
                kept_after_failed_mapping(
                    paged.space.address,
                    runs.into_iter().map(|(_, run)| run),
                );
            }
            paged.set_bytes(&mut held, 0);
        }
    }
}

fn held_bytes_now(held: &Mutex<Held>) -> Option<u64> {
    match held.try_lock() {
        Ok(h) => Some(h.bytes),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner().bytes),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

#[cfg(test)]
mod finest_held_tests {
    use super::finest_held;

    #[test]
    fn the_finest_held_level_follows_the_coarse_first_layout() {
        let from = crate::vk::layout::prefixes(256, 256, 11, 8, 0x1_0000).expect("BC1 layout");
        let mips = 11;
        assert_eq!(finest_held(&from, 0), mips, "an empty image holds no level");
        assert_eq!(finest_held(&from, from[0]), 0);
        assert_eq!(finest_held(&from, from[2]), 2);
        assert_eq!(0..finest_held(&from, from[2]), 0..2);
        let tail = from[mips as usize - 1];
        let first_tail = from.iter().position(|&f| f == tail).unwrap() as u32;
        assert_eq!(finest_held(&from, tail), first_tail);
        assert!(first_tail < mips);
    }
}

#[cfg(test)]
mod create_params_tests {
    use super::*;

    fn params_for(desc: NativeImageDesc, aliased: bool, narrow_rt_flags: bool) -> CreateParams {
        let info = dxgi_format_info(desc.dxgi_format).expect("known DXGI format");
        NativeImage::compute_create_params_with(&desc, info, aliased, narrow_rt_flags)
    }

    #[test]
    fn concrete_rt_only_drops_mutable_extended_and_storage() {
        for dxgi in [10u32, 26, 24, 61, 62, 49, 54, 41, 65] {
            let p = params_for(NativeImageDesc::render_target(dxgi, 2560, 1440), false, true);
            assert_eq!(p.flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, 0, "dxgi {dxgi}");
            assert_eq!(p.flags & VK_IMAGE_CREATE_EXTENDED_USAGE_BIT, 0, "dxgi {dxgi}");
            assert_eq!(p.usage & VK_IMAGE_USAGE_STORAGE_BIT, 0, "dxgi {dxgi}");
            assert_eq!(p.view_format_count, 0, "dxgi {dxgi}");
        }
    }

    #[test]
    fn concrete_rt_with_uav_keeps_storage_without_mutable() {
        let mut desc = NativeImageDesc::render_target(10, 2560, 1440);
        desc.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
        let p = params_for(desc, false, true);
        assert_ne!(p.usage & VK_IMAGE_USAGE_STORAGE_BIT, 0);
        assert_eq!(p.flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, 0);
        assert_eq!(p.flags & VK_IMAGE_CREATE_EXTENDED_USAGE_BIT, 0);
        assert_eq!(p.view_format_count, 0);

        desc.samples = VK_SAMPLE_COUNT_4_BIT;
        let msaa = params_for(desc, false, true);
        assert_eq!(msaa.usage & VK_IMAGE_USAGE_STORAGE_BIT, 0);
    }

    #[test]
    fn rgba8_and_bgra8_rts_use_dcc_compatible_format_list() {
        let rgba = params_for(NativeImageDesc::render_target(28, 2560, 1440), false, true);
        assert_ne!(rgba.flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, 0);
        assert_eq!(rgba.flags & VK_IMAGE_CREATE_EXTENDED_USAGE_BIT, 0);
        assert_eq!(rgba.usage & VK_IMAGE_USAGE_STORAGE_BIT, 0);
        assert_eq!(rgba.view_format_count, 2);
        assert_eq!(rgba.view_formats, [VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_R8G8B8A8_SRGB]);

        let mut srgb_uav = NativeImageDesc::render_target(29, 2560, 1440);
        srgb_uav.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
        let p = params_for(srgb_uav, false, true);
        assert_ne!(p.flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, 0);
        assert_ne!(p.flags & VK_IMAGE_CREATE_EXTENDED_USAGE_BIT, 0);
        assert_ne!(p.usage & VK_IMAGE_USAGE_STORAGE_BIT, 0);
        assert_eq!(p.view_format_count, 2);
        assert_eq!(p.view_formats, [VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_R8G8B8A8_SRGB]);

        let bgra = params_for(NativeImageDesc::render_target(87, 2560, 1440), false, true);
        assert_eq!(bgra.view_format_count, 2);
        assert_eq!(bgra.view_formats, [VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_B8G8R8A8_SRGB]);
    }

    #[test]
    fn typeless_and_r32_uint_rts_keep_unrestricted_mutability() {
        for dxgi in [27u32, 9, 39, 42, 67, 90] {
            let mut desc = NativeImageDesc::render_target(dxgi, 2560, 1440);
            desc.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            let p = params_for(desc, false, true);
            assert_ne!(p.flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, 0, "dxgi {dxgi}");
            assert_ne!(p.flags & VK_IMAGE_CREATE_EXTENDED_USAGE_BIT, 0, "dxgi {dxgi}");
            assert_eq!(p.view_format_count, 0, "dxgi {dxgi}");
        }
    }

    #[test]
    fn the_spill_counts_an_image_by_the_use_the_title_asked_for() {
        use crate::vk::memory::ImageUse;
        let use_of = |desc: NativeImageDesc| spill_use(&desc, &params_for(desc, false, true));
        for dxgi in [10u32, 28, 71] {
            let tex = NativeImageDesc::tex2d(dxgi, 512, 512, 4);
            assert_ne!(params_for(tex, false, true).usage & VK_IMAGE_USAGE_STORAGE_BIT, 0, "dxgi {dxgi}");
            assert_eq!(use_of(tex), ImageUse::Sampled, "dxgi {dxgi}");
        }
        let mut uav = NativeImageDesc::tex2d(10, 512, 512, 1);
        uav.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
        assert_eq!(use_of(uav), ImageUse::Storage);
        assert_eq!(use_of(NativeImageDesc::render_target(10, 2560, 1440)), ImageUse::Target);
        let depth = NativeImageDesc::tex2d(40, 1024, 1024, 1);
        assert_eq!(depth.usage & VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, 0);
        assert_eq!(use_of(depth), ImageUse::Depth);
    }

    #[test]
    fn non_rt_textures_and_no_dcc_fallback_keep_legacy_flags() {
        let tex = params_for(NativeImageDesc::tex2d(10, 512, 512, 4), false, true);
        assert_ne!(tex.flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, 0);
        assert_ne!(tex.flags & VK_IMAGE_CREATE_EXTENDED_USAGE_BIT, 0);
        assert_ne!(tex.usage & VK_IMAGE_USAGE_STORAGE_BIT, 0);
        assert_eq!(tex.view_format_count, 0);

        let legacy_rt = params_for(NativeImageDesc::render_target(10, 2560, 1440), false, false);
        assert_ne!(legacy_rt.flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT, 0);
        assert_ne!(legacy_rt.flags & VK_IMAGE_CREATE_EXTENDED_USAGE_BIT, 0);
        assert_ne!(legacy_rt.usage & VK_IMAGE_USAGE_STORAGE_BIT, 0);
        assert_eq!(legacy_rt.view_format_count, 0);
    }

    #[test]
    fn narrowed_rt_view_format_contract_enforces_vuid_pnext_01585_and_image_12397() {
        let rgba8_desc = NativeImageDesc::render_target(28, 2560, 1440);
        let rgba8_info = dxgi_format_info(28).unwrap();
        let rgba8_narrow = NativeImage::compute_create_params_with(&rgba8_desc, rgba8_info, false, true);
        let rgba8_legacy = NativeImage::compute_create_params_with(&rgba8_desc, rgba8_info, false, false);
        assert_eq!(
            rgba8_narrow.resolve_view_format(&rgba8_info, 28, false, false),
            Some((VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_ASPECT_COLOR_BIT)),
        );
        assert_eq!(
            rgba8_narrow.resolve_view_format(&rgba8_info, 29, false, false),
            Some((VK_FORMAT_R8G8B8A8_SRGB, VK_IMAGE_ASPECT_COLOR_BIT)),
        );
        assert_eq!(rgba8_narrow.resolve_view_format(&rgba8_info, 30, false, false), None);
        assert_eq!(
            rgba8_legacy.resolve_view_format(&rgba8_info, 30, false, false),
            Some((VK_FORMAT_R8G8B8A8_UINT, VK_IMAGE_ASPECT_COLOR_BIT)),
        );

        let rgba16_desc = NativeImageDesc::render_target(10, 2560, 1440);
        let rgba16_info = dxgi_format_info(10).unwrap();
        let rgba16_narrow = NativeImage::compute_create_params_with(&rgba16_desc, rgba16_info, false, true);
        let rgba16_legacy = NativeImage::compute_create_params_with(&rgba16_desc, rgba16_info, false, false);
        assert_eq!(
            rgba16_narrow.resolve_view_format(&rgba16_info, 10, false, false),
            Some((VK_FORMAT_R16G16B16A16_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT)),
        );
        assert_eq!(rgba16_narrow.resolve_view_format(&rgba16_info, 12, false, false), None);
        assert_eq!(
            rgba16_legacy.resolve_view_format(&rgba16_info, 12, false, false),
            Some((VK_FORMAT_R16G16B16A16_UINT, VK_IMAGE_ASPECT_COLOR_BIT)),
        );

        let typeless_desc = NativeImageDesc::render_target(27, 2560, 1440);
        let typeless_info = dxgi_format_info(27).unwrap();
        let typeless_params = NativeImage::compute_create_params_with(&typeless_desc, typeless_info, false, true);
        assert_eq!(
            typeless_params.resolve_view_format(&typeless_info, 30, false, false),
            Some((VK_FORMAT_R8G8B8A8_UINT, VK_IMAGE_ASPECT_COLOR_BIT)),
        );

        let r32_desc = NativeImageDesc::render_target(42, 2560, 1440);
        let r32_info = dxgi_format_info(42).unwrap();
        let r32_params = NativeImage::compute_create_params_with(&r32_desc, r32_info, false, true);
        assert_eq!(
            r32_params.resolve_view_format(&r32_info, 41, false, false),
            Some((VK_FORMAT_R32_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT)),
        );

        let mut float_rt = NativeImageDesc::render_target(41, 64, 64);
        float_rt.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
        let float_info = dxgi_format_info(41).unwrap();
        let storage = params_for(float_rt, true, true);
        assert_eq!(
            storage.resolve_view_format(&float_info, 42, false, false),
            Some((VK_FORMAT_R32_UINT, VK_IMAGE_ASPECT_COLOR_BIT)),
        );
        assert_eq!(
            &storage.view_formats[..storage.view_format_count as usize],
            &[VK_FORMAT_R32_SFLOAT, VK_FORMAT_R32_UINT],
        );

        float_rt.samples = VK_SAMPLE_COUNT_4_BIT;
        let msaa = params_for(float_rt, false, true);
        assert_eq!(msaa.resolve_view_format(&float_info, 42, false, false), None);
    }

    #[test]
    fn exclusive_flag_forces_exclusive_sharing_mode_over_shared_families() {
        let families = [0u32, 2u32];
        let info = dxgi_format_info(28).unwrap();

        let shared_desc = NativeImageDesc::tex2d(28, 256, 256, 1);
        let shared_ci = NativeImage::make_image_create_info_with_families(
            &shared_desc,
            info,
            0,
            shared_desc.usage,
            VK_IMAGE_TILING_OPTIMAL,
            std::ptr::null(),
            Some(&families),
        );
        assert_eq!(shared_ci.sharingMode, VK_SHARING_MODE_CONCURRENT);
        assert_eq!(shared_ci.queueFamilyIndexCount, 2);

        let excl_desc = NativeImageDesc {
            exclusive: true,
            ..shared_desc
        };
        let excl_ci = NativeImage::make_image_create_info_with_families(
            &excl_desc,
            info,
            0,
            excl_desc.usage,
            VK_IMAGE_TILING_OPTIMAL,
            std::ptr::null(),
            Some(&families),
        );
        assert_eq!(excl_ci.sharingMode, VK_SHARING_MODE_EXCLUSIVE);
        assert_eq!(excl_ci.queueFamilyIndexCount, 0);
        assert!(excl_ci.pQueueFamilyIndices.is_null());
    }

    #[test]
    fn entry_alias_incompatibility_covers_pure_rt_uav_cross_format_and_3d_compressed() {
        let alias = |held: &NativeImageDesc, format: u32, flags: u32| {
            let mut usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT;
            if flags & 0x1 != 0 {
                usage |= VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
            }
            if flags & 0x4 != 0 {
                usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            }
            NativeImageDesc { dxgi_format: resource_format(format, flags), usage, ..*held }
        };
        let check = |held: &NativeImageDesc, format: u32, flags: u32| entry_alias_incompatibility(held, &alias(held, format, flags));

        let pure_rt = NativeImageDesc::render_target(10, 64, 64);
        assert_eq!(check(&pure_rt, 10, 0x0), None);
        assert_eq!(check(&pure_rt, 10, 0x1), None);
        assert_eq!(check(&pure_rt, 10, 0x4), Some(AliasIncompatibility::MissingStorageUsage));
        assert_eq!(check(&pure_rt, 10, 0x5), Some(AliasIncompatibility::MissingStorageUsage));
        assert_eq!(
            check(&pure_rt, 12, 0x0),
            Some(AliasIncompatibility::IncompatibleViewFormat {
                entry_vk: VK_FORMAT_R16G16B16A16_SFLOAT,
                want_vk: VK_FORMAT_R16G16B16A16_UINT,
            }),
        );

        let mut rt_uav = NativeImageDesc::render_target(10, 64, 64);
        rt_uav.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
        assert_eq!(check(&rt_uav, 10, 0x4), None);
        assert_eq!(check(&rt_uav, 10, 0x1), None);
        assert!(matches!(check(&rt_uav, 12, 0x4), Some(AliasIncompatibility::IncompatibleViewFormat { .. })));

        let rgba_rt = NativeImageDesc::render_target(28, 64, 64);
        assert_eq!(check(&rgba_rt, 29, 0x0), None);
        assert_eq!(check(&rgba_rt, 29, 0x1), None);
        assert!(matches!(check(&rgba_rt, 30, 0x0), Some(AliasIncompatibility::IncompatibleViewFormat { .. })));
        assert_eq!(check(&rgba_rt, 28, 0x4), Some(AliasIncompatibility::MissingStorageUsage));

        let typeless_rt = NativeImageDesc::render_target(27, 64, 64);
        assert_eq!(check(&typeless_rt, 30, 0x0), None);
        assert_eq!(check(&typeless_rt, 28, 0x4), Some(AliasIncompatibility::MissingStorageUsage));

        let non_rt = NativeImageDesc::tex2d(10, 64, 64, 1);
        assert_eq!(check(&non_rt, 10, 0x1), Some(AliasIncompatibility::MissingColorAttachmentUsage));
        assert_eq!(check(&non_rt, 12, 0x0), None);
        assert_eq!(check(&non_rt, 12, 0x4), None);

        let bc3_3d = NativeImageDesc::tex3d(77, 16, 16, 4, 1);
        assert_eq!(check(&bc3_3d, 77, 0x0), None);
        assert_eq!(check(&bc3_3d, 77, 0x4), None);

        let mut msaa_rt = NativeImageDesc::render_target(10, 64, 64);
        msaa_rt.samples = VK_SAMPLE_COUNT_4_BIT;
        assert_eq!(check(&msaa_rt, 10, 0x5), None);

        assert_eq!(check(&NativeImageDesc::depth_stencil(40, 64, 64), 40, 0x4), None);
    }

    #[test]
    fn aliasing_refuses_non_alias_bit_primary_and_accepts_alias_bit_primary() {
        let non_alias_alloc = Arc::new(super::super::memory::Allocation::for_test(0x10_0000, false));
        let alias_alloc = Arc::new(super::super::memory::Allocation::for_test(0x10_0000, true));

        assert!(alias_allocation_if_eligible(0, Some(&non_alias_alloc)).is_none());
        assert!(alias_allocation_if_eligible(0, Some(&alias_alloc)).is_none());
        assert!(alias_allocation_if_eligible(VK_IMAGE_CREATE_ALIAS_BIT, Some(&non_alias_alloc)).is_none());

        let shared = alias_allocation_if_eligible(VK_IMAGE_CREATE_ALIAS_BIT, Some(&alias_alloc))
            .expect("ALIAS_BIT primary should expose its shared allocation");
        assert!(Arc::ptr_eq(&shared, &alias_alloc));

        let reqs = VkMemoryRequirements {
            size: 0x8_0000,
            alignment: 0x1000,
            memoryTypeBits: 1 << 0,
        };
        assert!(
            validate_aliased_from_allocation(&non_alias_alloc, &reqs).is_err(),
            "create_aliased_from must reject non-ALIAS_BIT primary allocation"
        );
        assert!(
            validate_aliased_from_allocation(&alias_alloc, &reqs).is_ok(),
            "create_aliased_from must accept compatible ALIAS_BIT primary allocation"
        );
    }

    #[test]
    fn reach_batch_builds_contiguous_entries_and_splits_failed_runs() {
        let mut r0 = super::super::memory::Allocation::for_test(0x1_0000, false);
        r0.memory = 7;
        r0.offset = 0x2_0000;
        r0.window = 0x5000_0000;
        r0.zeroed();

        let mut r1 = super::super::memory::Allocation::for_test(0x3_0000, false);
        r1.memory = 8;
        r1.offset = 0x4_0000;
        r1.window = 0;
        r1.zeroed();

        let mut r2 = super::super::memory::Allocation::for_test(0x2_0000, false);
        r2.memory = 7;
        r2.offset = 0x9_0000;
        r2.window = 0x5009_0000;
        r2.zeroed();

        let runs = vec![r0, r1, r2];
        let entries = NativeImage::build_reach_batch(0x2_0000_0000, 0x4_0000, &runs);
        assert_eq!(
            entries,
            vec![
                crate::um::ImagePageMap {
                    id: 7,
                    offset: 0x2_0000,
                    len: 0x1_0000,
                    at: 0x2_0004_0000,
                    cpu: false,
                },
                crate::um::ImagePageMap {
                    id: 8,
                    offset: 0x4_0000,
                    len: 0x3_0000,
                    at: 0x2_0005_0000,
                    cpu: true,
                },
                crate::um::ImagePageMap {
                    id: 7,
                    offset: 0x9_0000,
                    len: 0x2_0000,
                    at: 0x2_0008_0000,
                    cpu: false,
                },
            ]
        );

        let (keep, release) = NativeImage::split_failed_reach_runs(runs, &[1]);
        assert_eq!(keep.len(), 1);
        assert_eq!(keep[0].size, 0x3_0000);
        assert!(!keep[0].is_zeroed(), "kept failed runs must be marked dirty");
        assert_eq!(release.len(), 2);
        assert_eq!(release[0].size, 0x1_0000);
        assert_eq!(release[1].size, 0x2_0000);
        assert!(release.iter().all(|r| r.is_zeroed()), "rolled-back/untouched runs stay zeroed");
    }

    #[test]
    fn format_support_from_features_requires_attachment_and_sampled_bits() {
        assert!(!FormatSupport::from_features(0).d16_unorm_s8_uint);
        assert!(!FormatSupport::from_features(VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT).d16_unorm_s8_uint);
        assert!(!FormatSupport::from_features(VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT).d16_unorm_s8_uint);
        assert!(FormatSupport::from_features(D16_S8_REQUIRED_FEATURES).d16_unorm_s8_uint);
        assert!(
            FormatSupport::from_features(D16_S8_REQUIRED_FEATURES | VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT)
                .d16_unorm_s8_uint
        );
    }

    #[test]
    fn d16_s8_uses_native_format_when_supported_and_falls_back_to_d32_s8_when_unsupported() {
        let native = FormatSupport { d16_unorm_s8_uint: true };
        let fallback = FormatSupport { d16_unorm_s8_uint: false };
        let both_aspects = VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT;

        for dxgi in [118u32, 119, 120] {
            let nat = dxgi_format_info_for(dxgi, native).expect("DXGI 118..=120");
            assert_eq!(nat.vk_format, VK_FORMAT_D16_UNORM_S8_UINT);
            assert_eq!(dxgi_to_vk_format_for(dxgi, native), Some(VK_FORMAT_D16_UNORM_S8_UINT));
            assert!(nat.has_depth && nat.has_stencil);
            assert_eq!(nat.element_bytes, 2);
            assert_eq!(nat.storage_view_format, VK_FORMAT_UNDEFINED);
            assert_eq!(view_format(&nat, 56, false, false), (VK_FORMAT_D16_UNORM_S8_UINT, VK_IMAGE_ASPECT_DEPTH_BIT));
            assert_eq!(view_format(&nat, 62, false, true), (VK_FORMAT_D16_UNORM_S8_UINT, VK_IMAGE_ASPECT_STENCIL_BIT));
            assert_eq!(view_format(&nat, 120, false, false), (VK_FORMAT_D16_UNORM_S8_UINT, VK_IMAGE_ASPECT_STENCIL_BIT));
            assert_eq!(view_format(&nat, dxgi, true, false), (VK_FORMAT_D16_UNORM_S8_UINT, both_aspects));

            let fb = dxgi_format_info_for(dxgi, fallback).expect("DXGI 118..=120 fallback");
            assert_eq!(fb.vk_format, VK_FORMAT_D32_SFLOAT_S8_UINT);
            assert_eq!(dxgi_to_vk_format_for(dxgi, fallback), Some(VK_FORMAT_D32_SFLOAT_S8_UINT));
            assert!(fb.has_depth && fb.has_stencil);
            assert_eq!(fb.element_bytes, 2);
            assert_eq!(fb.storage_view_format, VK_FORMAT_UNDEFINED);
            assert_eq!(view_format(&fb, 56, false, false), (VK_FORMAT_D32_SFLOAT_S8_UINT, VK_IMAGE_ASPECT_DEPTH_BIT));
            assert_eq!(view_format(&fb, 62, false, true), (VK_FORMAT_D32_SFLOAT_S8_UINT, VK_IMAGE_ASPECT_STENCIL_BIT));
            assert_eq!(view_format(&fb, 120, false, false), (VK_FORMAT_D32_SFLOAT_S8_UINT, VK_IMAGE_ASPECT_STENCIL_BIT));
            assert_eq!(view_format(&fb, dxgi, true, false), (VK_FORMAT_D32_SFLOAT_S8_UINT, both_aspects));
        }

        for dxgi in [20u32, 28, 40, 45, 55, 65, 98, 190] {
            assert_eq!(
                dxgi_format_info_for(dxgi, native),
                dxgi_format_info_for(dxgi, fallback),
                "format {dxgi} should not change with d16_unorm_s8_uint support",
            );
        }
    }

    #[test]
    fn view_usage_for_features_strips_unsupported_usages_and_keeps_supported_ones() {
        let all_requested = VK_IMAGE_USAGE_TRANSFER_SRC_BIT
            | VK_IMAGE_USAGE_TRANSFER_DST_BIT
            | VK_IMAGE_USAGE_SAMPLED_BIT
            | VK_IMAGE_USAGE_STORAGE_BIT
            | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
            | VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT;

        assert_eq!(
            view_usage_for_features(0, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT),
            VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
        );
        assert_eq!(
            view_usage_for_features(D16_S8_REQUIRED_FEATURES, all_requested),
            VK_IMAGE_USAGE_TRANSFER_SRC_BIT
                | VK_IMAGE_USAGE_TRANSFER_DST_BIT
                | VK_IMAGE_USAGE_SAMPLED_BIT
                | VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT,
        );
    }
}
