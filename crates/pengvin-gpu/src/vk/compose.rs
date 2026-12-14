use super::VkError;
use super::context::VkContext;
use super::ffi::*;
use super::image::NativeImage;
use pengvin_probe::Mutex;

pub(crate) const SDR_COLOR_SPACE: u32 = 0;

mod hdr;

pub(crate) const HDR10_PQ_COLOR_SPACE: u32 = 12;

#[derive(Clone, Copy)]
pub struct Plane<'a> {
    pub image: &'a NativeImage,
    pub color_space: u32,
    pub source: Option<[i32; 4]>,
    pub placement: Option<[f32; 4]>,
    pub key: Option<[f32; 4]>,
}

impl Plane<'_> {
    fn shape(&self) -> Shape {
        Shape {
            width: self.image.desc.width,
            height: self.image.desc.height,
            source: self.source,
            placement: self.placement,
        }
    }
}

pub(crate) struct HdrComposition<'a> {
    planes: Vec<Plane<'a>>,
    extent: VkExtent2D,
    hdr: Hdr,
}

#[derive(Clone, Copy)]
enum Hdr {
    Grid((VkImage, VkImageView, VkExtent2D)),
    Unchanged,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Shape {
    pub width: u32,
    pub height: u32,
    pub source: Option<[i32; 4]>,
    pub placement: Option<[f32; 4]>,
}

impl Shape {
    fn rect(&self) -> [i32; 4] {
        self.source
            .unwrap_or([0, 0, self.width as i32, self.height as i32])
    }

    fn spot(&self) -> [f32; 4] {
        self.placement
            .unwrap_or([0.0, 0.0, 1.0, 1.0])
            .map(|f| f.clamp(0.0, 1.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placed {
    pub viewport: VkViewport,
    pub uv: [f32; 4],
    pub footprint: [f32; 2],
}

fn canvas(base: &Shape) -> Option<(f32, f32)> {
    let [sx0, sy0, sx1, sy1] = base.rect();
    let [left, top, right, bottom] = base.spot();
    let canvas = (
        (sx1 - sx0).unsigned_abs() as f32 / (right - left),
        (sy1 - sy0).unsigned_abs() as f32 / (bottom - top),
    );
    (canvas.0.is_finite() && canvas.1.is_finite() && canvas.0 > 0.0 && canvas.1 > 0.0)
        .then_some(canvas)
}

fn content(canvas: (f32, f32), extent: VkExtent2D) -> ((f32, f32), (f32, f32)) {
    let window = (extent.width as f32, extent.height as f32);
    let scale = (window.0 / canvas.0).min(window.1 / canvas.1);
    let size = ((canvas.0 * scale).round(), (canvas.1 * scale).round());
    let origin = (
        ((window.0 - size.0) / 2.0).floor(),
        ((window.1 - size.1) / 2.0).floor(),
    );
    (origin, size)
}

/// From larp's `planes::place` (GIMZZY's build, after Darner; GPL-3.0-or-later).
fn spot_on(plane: &Shape, canvas: (f32, f32)) -> [f32; 4] {
    let spot = plane.spot();
    let [sx0, sy0, sx1, sy1] = plane.rect();
    let (pw, ph) = ((sx1 - sx0).unsigned_abs() as f32, (sy1 - sy0).unsigned_abs() as f32);
    if spot != [0.0, 0.0, 1.0, 1.0] || pw <= 0.0 || ph <= 0.0 {
        return spot;
    }
    let ratio = (pw / ph) / (canvas.0 / canvas.1);
    if (ratio - 1.0).abs() <= 0.01 {
        spot
    } else if ratio < 1.0 {
        let x = (1.0 - ratio) / 2.0;
        [x, 0.0, 1.0 - x, 1.0]
    } else {
        let y = (1.0 - 1.0 / ratio) / 2.0;
        [0.0, y, 1.0, 1.0 - y]
    }
}

fn keep_shapes() -> bool {
    pengvin_loader::resolution::listed_wide().is_some()
}

fn spots(planes: &[Shape], canvas: (f32, f32), keep: bool) -> impl Iterator<Item = (&Shape, [f32; 4])> {
    planes
        .iter()
        .enumerate()
        .map(move |(i, p)| (p, if i == 0 || !keep { p.spot() } else { spot_on(p, canvas) }))
}

pub(crate) fn place(planes: &[Shape], extent: VkExtent2D) -> Vec<Option<Placed>> {
    place_keeping(planes, extent, keep_shapes())
}

fn place_keeping(planes: &[Shape], extent: VkExtent2D, keep: bool) -> Vec<Option<Placed>> {
    let Some(base) = planes.first() else {
        return Vec::new();
    };
    let Some(canvas) = canvas(base) else {
        return planes.iter().map(|_| None).collect();
    };
    let (origin, size) = content(canvas, extent);
    spots(planes, canvas, keep)
        .map(|(plane, [left, top, right, bottom])| {
            let (w, h) = (plane.width as f32, plane.height as f32);
            let [sx0, sy0, sx1, sy1] = plane.rect().map(|v| v as f32);
            let viewport = VkViewport {
                x: origin.0 + left * size.0,
                y: origin.1 + top * size.1,
                width: (right - left) * size.0,
                height: (bottom - top) * size.1,
                minDepth: 0.0,
                maxDepth: 1.0,
            };
            (viewport.width > 0.0 && viewport.height > 0.0 && w > 0.0 && h > 0.0).then_some(
                Placed {
                    viewport,
                    uv: [sx0 / w, sy0 / h, sx1 / w, sy1 / h],
                    footprint: [
                        (sx1 - sx0).abs() / viewport.width,
                        (sy1 - sy0).abs() / viewport.height,
                    ],
                },
            )
        })
        .collect()
}

pub(crate) fn grid(planes: &[Shape], limit: u32) -> Option<VkExtent2D> {
    let canvas = canvas(planes.first()?)?;
    let density = spots(planes, canvas, keep_shapes())
        .map(|(plane, [left, top, right, bottom])| {
            let [sx0, sy0, sx1, sy1] = plane.rect();
            let across = (sx1 - sx0).unsigned_abs() as f32 / ((right - left) * canvas.0);
            let down = (sy1 - sy0).unsigned_abs() as f32 / ((bottom - top) * canvas.1);
            across.max(down)
        })
        .filter(|d| d.is_finite())
        .fold(0.0f32, f32::max);
    let scale = density
        .min(limit as f32 / canvas.0)
        .min(limit as f32 / canvas.1);
    let (width, height) = ((canvas.0 * scale).round(), (canvas.1 * scale).round());
    (width >= 1.0 && height >= 1.0).then_some(VkExtent2D {
        width: width as u32,
        height: height as u32,
    })
}

/// Whether a lone PQ plane can be written to the target as it is instead of decoded to the
/// grid and encoded back: the decode scales by `scene_scale`, so only at 1 is that round trip
/// the identity, and only a texel-for-texel cover in the target's own format keeps every code.
pub(crate) fn pq_unchanged(
    shape: &Shape,
    format: VkFormat,
    key: Option<[f32; 4]>,
    target: VkFormat,
    extent: VkExtent2D,
    scene_scale: f32,
) -> bool {
    key.is_none()
        && format == target
        && scene_scale == 1.0
        && (shape.width, shape.height) == (extent.width, extent.height)
        && shape.rect() == [0, 0, shape.width as i32, shape.height as i32]
        && shape.spot() == [0.0, 0.0, 1.0, 1.0]
}

const GRID_FORMAT: VkFormat = VK_FORMAT_A2B10G10R10_UNORM_PACK32;

struct Grid {
    ctx: &'static VkContext,
    image: VkImage,
    view: VkImageView,
    extent: VkExtent2D,
    memory: VkDeviceMemory,
}

impl Grid {
    fn new(ctx: &'static VkContext, extent: VkExtent2D, format: VkFormat) -> Result<Self, VkError> {
        let info = VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            imageType: VK_IMAGE_TYPE_2D,
            format,
            extent: VkExtent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            },
            mipLevels: 1,
            arrayLayers: 1,
            samples: VK_SAMPLE_COUNT_1_BIT,
            tiling: VK_IMAGE_TILING_OPTIMAL,
            usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        };
        let mut this = Self {
            ctx,
            image: VK_NULL_HANDLE,
            view: VK_NULL_HANDLE,
            extent,
            memory: VK_NULL_HANDLE,
        };
        VkError::check("vkCreateImage(compose grid)", unsafe {
            (ctx.dev.create_image)(ctx.device, &info, std::ptr::null(), &mut this.image)
        })?;
        let mut reqs = VkMemoryRequirements::default();
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, this.image, &mut reqs) };
        let kind = ctx
            .find_memory_type(reqs.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0)
            .ok_or_else(|| {
                VkError::Unsupported("no device-local memory for the compose grid".into())
            })?;
        let alloc = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: reqs.size,
            memoryTypeIndex: kind,
        };
        VkError::check("vkAllocateMemory(compose grid)", unsafe {
            (ctx.dev.allocate_memory)(ctx.device, &alloc, std::ptr::null(), &mut this.memory)
        })?;
        VkError::check("vkBindImageMemory(compose grid)", unsafe {
            (ctx.dev.bind_image_memory)(ctx.device, this.image, this.memory, 0)
        })?;
        let view_info = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            image: this.image,
            viewType: VK_IMAGE_VIEW_TYPE_2D,
            format,
            components: VkComponentMapping::default(),
            subresourceRange: COLOR,
        };
        VkError::check("vkCreateImageView(compose grid)", unsafe {
            (ctx.dev.create_image_view)(ctx.device, &view_info, std::ptr::null(), &mut this.view)
        })?;
        Ok(this)
    }
}

impl Drop for Grid {
    fn drop(&mut self) {
        let (dev, device) = (&self.ctx.dev, self.ctx.device);
        unsafe {
            if self.view != VK_NULL_HANDLE {
                (dev.destroy_image_view)(device, self.view, std::ptr::null());
            }
            if self.image != VK_NULL_HANDLE {
                (dev.destroy_image)(device, self.image, std::ptr::null());
            }
            if self.memory != VK_NULL_HANDLE {
                (dev.free_memory)(device, self.memory, std::ptr::null());
            }
        }
    }
}

#[derive(Default)]
struct Grids {
    held: Option<Grid>,
    refused: Option<VkExtent2D>,
}

const COLOR: VkImageSubresourceRange = VkImageSubresourceRange {
    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
    baseMipLevel: 0,
    levelCount: 1,
    baseArrayLayer: 0,
    layerCount: 1,
};

fn transition(
    image: VkImage,
    from: (VkImageLayout, VkFlags64, VkFlags64),
    to: (VkImageLayout, VkFlags64, VkFlags64),
) -> VkImageMemoryBarrier2 {
    VkImageMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: from.1,
        srcAccessMask: from.2,
        dstStageMask: to.1,
        dstAccessMask: to.2,
        oldLayout: from.0,
        newLayout: to.0,
        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        image,
        subresourceRange: COLOR,
    }
}

/// The planes over the title's scene, placed, for frame generation to draw on each frame it shows (`Composer::split`).
pub(crate) struct Over<'a> {
    planes: Vec<(Plane<'a>, Placed)>,
}

/// `frame` (in its layout) copied whole into `output`, which is then left as `to` says; `frame` goes back to its layout.
pub(crate) fn copy_shown(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    frame: (VkImage, VkImageLayout),
    output: (VkImage, (VkImageLayout, VkFlags64, VkFlags64)),
    extent: VkExtent2D,
) {
    let (image, to) = output;
    let held = (frame.1, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT);
    let source = (VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_READ_BIT);
    let target = (VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_PIPELINE_STAGE_2_COPY_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT);
    let barrier = |images: &[VkImageMemoryBarrier2]| {
        let info = VkDependencyInfo {
            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            pNext: std::ptr::null(),
            dependencyFlags: 0,
            memoryBarrierCount: 0,
            pMemoryBarriers: std::ptr::null(),
            bufferMemoryBarrierCount: 0,
            pBufferMemoryBarriers: std::ptr::null(),
            imageMemoryBarrierCount: images.len() as u32,
            pImageMemoryBarriers: images.as_ptr(),
        };
        unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &info) };
    };
    // The output's old contents are not wanted: the copy writes all of it.
    let fresh = (VK_IMAGE_LAYOUT_UNDEFINED, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_NONE);
    barrier(&[transition(frame.0, held, source), transition(image, fresh, target)]);
    let whole = VkImageSubresourceLayers {
        aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
        mipLevel: 0,
        baseArrayLayer: 0,
        layerCount: 1,
    };
    let region = VkImageCopy2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        srcSubresource: whole,
        srcOffset: VkOffset3D { x: 0, y: 0, z: 0 },
        dstSubresource: whole,
        dstOffset: VkOffset3D { x: 0, y: 0, z: 0 },
        extent: VkExtent3D { width: extent.width, height: extent.height, depth: 1 },
    };
    let copy = VkCopyImageInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcImage: frame.0,
        srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        dstImage: image,
        dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        regionCount: 1,
        pRegions: &region,
    };
    unsafe { (ctx.dev.cmd_copy_image2)(cmd, &copy) };
    barrier(&[transition(frame.0, source, held), transition(image, target, to)]);
}

pub struct Composer {
    ctx: &'static VkContext,
    format: VkFormat,
    grid_format: VkFormat,
    sampler: VkSampler,
    set_layout: VkDescriptorSetLayout,
    layout: VkPipelineLayout,
    pipelines: [[[[VkPipeline; FILTERS.len()]; 2]; 2]; 2],
    unchanged: VkPipeline,
    limit: u32,
    grids: Mutex<Grids>,
}

#[repr(C)]
struct Push {
    uv: [f32; 4],
    footprint: [f32; 2],
    size: [f32; 2],
    key: [f32; 4],
}

const PUSH_STAGES: VkFlags = VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT;

enum Composition {
    Legacy,
    PreserveNativeSdr,
    #[cfg(test)]
    Direct,
}

impl Composer {
    pub fn new(ctx: &'static VkContext, format: VkFormat) -> Result<Self, VkError> {
        Self::with_format(ctx, format, false)
    }

    pub(crate) fn new_hdr10(ctx: &'static VkContext, format: VkFormat) -> Result<Self, VkError> {
        Self::with_format(ctx, format, true)
    }

    fn with_format(
        ctx: &'static VkContext,
        format: VkFormat,
        hdr10: bool,
    ) -> Result<Self, VkError> {
        let push = ctx
            .dev
            .cmd_push_descriptor_set_khr
            .filter(|_| ctx.extensions.push_descriptor);
        if push.is_none() {
            return Err(VkError::Unsupported("VK_KHR_push_descriptor".into()));
        }
        let mut properties: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
        unsafe { (ctx.inst.get_physical_device_properties)(ctx.physical_device, &mut properties) };
        let mut this = Self {
            ctx,
            format,
            grid_format: if hdr10 {
                VK_FORMAT_R16G16B16A16_SFLOAT
            } else {
                GRID_FORMAT
            },
            sampler: VK_NULL_HANDLE,
            set_layout: VK_NULL_HANDLE,
            layout: VK_NULL_HANDLE,
            pipelines: [[[[VK_NULL_HANDLE; FILTERS.len()]; 2]; 2]; 2],
            unchanged: VK_NULL_HANDLE,
            limit: (properties.limitsAndSparse[0] >> 32) as u32,
            grids: Mutex::new(Grids::default()),
        };
        let sampler_info = VkSamplerCreateInfo {
            sType: VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            magFilter: VK_FILTER_LINEAR,
            minFilter: VK_FILTER_LINEAR,
            mipmapMode: VK_SAMPLER_MIPMAP_MODE_NEAREST,
            addressModeU: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            addressModeV: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            addressModeW: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            mipLodBias: 0.0,
            anisotropyEnable: VK_FALSE,
            maxAnisotropy: 1.0,
            compareEnable: VK_FALSE,
            compareOp: 0,
            minLod: 0.0,
            maxLod: 0.0,
            borderColor: VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK,
            unnormalizedCoordinates: VK_FALSE,
        };
        VkError::check("vkCreateSampler(compose)", unsafe {
            (ctx.dev.create_sampler)(
                ctx.device,
                &sampler_info,
                std::ptr::null(),
                &mut this.sampler,
            )
        })?;
        let binding = VkDescriptorSetLayoutBinding {
            binding: 0,
            descriptorType: VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_FRAGMENT_BIT,
            pImmutableSamplers: &this.sampler,
        };
        let set_info = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
            bindingCount: 1,
            pBindings: &binding,
        };
        VkError::check("vkCreateDescriptorSetLayout(compose)", unsafe {
            (ctx.dev.create_descriptor_set_layout)(
                ctx.device,
                &set_info,
                std::ptr::null(),
                &mut this.set_layout,
            )
        })?;
        let range = VkPushConstantRange {
            stageFlags: PUSH_STAGES,
            offset: 0,
            size: size_of::<Push>() as u32,
        };
        let layout_info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &this.set_layout,
            pushConstantRangeCount: 1,
            pPushConstantRanges: &range,
        };
        VkError::check("vkCreatePipelineLayout(compose)", unsafe {
            (ctx.dev.create_pipeline_layout)(
                ctx.device,
                &layout_info,
                std::ptr::null(),
                &mut this.layout,
            )
        })?;
        let vertex = this.module(&vertex_spirv())?;
        let built = if hdr10 {
            this.build_hdr10(vertex)
        } else {
            this.build_sdr(vertex)
        };
        unsafe { (ctx.dev.destroy_shader_module)(ctx.device, vertex, std::ptr::null()) };
        built?;
        Ok(this)
    }

    fn build_sdr(&mut self, vertex: VkShaderModule) -> Result<(), VkError> {
        (0..4 * FILTERS.len()).try_for_each(|variant| {
            let (over, srgb_view) = (
                variant / FILTERS.len() >= 2,
                variant / FILTERS.len() % 2 == 1,
            );
            let filter = variant % FILTERS.len();
            let fragment = self.module(&fragment_spirv(srgb_view, over, FILTERS[filter]))?;
            let made = [self.format, self.grid_format]
                .into_iter()
                .enumerate()
                .try_for_each(|(onto, f)| {
                    let made = self.pipeline(vertex, fragment, over, f)?;
                    self.pipelines[onto][usize::from(over)][usize::from(srgb_view)][filter] = made;
                    Ok(())
                });
            unsafe {
                (self.ctx.dev.destroy_shader_module)(self.ctx.device, fragment, std::ptr::null())
            };
            made
        })
    }

    fn build_hdr10(&mut self, vertex: VkShaderModule) -> Result<(), VkError> {
        let make = |this: &Self, srgb, over, sampling, transfer, format| {
            let words = fragment_spirv_with_transfer(srgb, over, sampling, transfer);
            let fragment = this.module(&words)?;
            let pipeline = this.pipeline(vertex, fragment, over, format);
            unsafe {
                (this.ctx.dev.destroy_shader_module)(this.ctx.device, fragment, std::ptr::null())
            };
            pipeline
        };
        self.pipelines[0][0][0][0] = make(
            self,
            false,
            false,
            Filter::Bilinear,
            Transfer::EncodePq,
            self.format,
        )?;
        let fragment = self.module(&unchanged_spirv())?;
        let unchanged = self.pipeline(vertex, fragment, false, self.format);
        unsafe { (self.ctx.dev.destroy_shader_module)(self.ctx.device, fragment, std::ptr::null()) };
        self.unchanged = unchanged?;
        for (i, &sampling) in FILTERS.iter().enumerate().skip(1) {
            self.pipelines[1][0][0][i] = make(
                self,
                false,
                false,
                sampling,
                Transfer::DecodePq,
                self.grid_format,
            )?;
            for srgb in [false, true] {
                self.pipelines[1][1][usize::from(srgb)][i] = make(
                    self,
                    srgb,
                    true,
                    sampling,
                    Transfer::LinearizeSdr,
                    self.grid_format,
                )?;
            }
        }
        Ok(())
    }

    pub fn format(&self) -> VkFormat {
        self.format
    }

    fn module(&self, words: &[u32]) -> Result<VkShaderModule, VkError> {
        let info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: words.len() * 4,
            pCode: words.as_ptr(),
        };
        let mut module = VK_NULL_HANDLE;
        VkError::check("vkCreateShaderModule(compose)", unsafe {
            (self.ctx.dev.create_shader_module)(
                self.ctx.device,
                &info,
                std::ptr::null(),
                &mut module,
            )
        })?;
        Ok(module)
    }

    fn pipeline(
        &self,
        vertex: VkShaderModule,
        fragment: VkShaderModule,
        over: bool,
        format: VkFormat,
    ) -> Result<VkPipeline, VkError> {
        let stage = |stage, module| VkPipelineShaderStageCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            stage,
            module,
            pName: c"main".as_ptr(),
            pSpecializationInfo: std::ptr::null(),
        };
        let stages = [
            stage(VK_SHADER_STAGE_VERTEX_BIT, vertex),
            stage(VK_SHADER_STAGE_FRAGMENT_BIT, fragment),
        ];
        let vertex_input = VkPipelineVertexInputStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            vertexBindingDescriptionCount: 0,
            pVertexBindingDescriptions: std::ptr::null(),
            vertexAttributeDescriptionCount: 0,
            pVertexAttributeDescriptions: std::ptr::null(),
        };
        let assembly = VkPipelineInputAssemblyStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            topology: VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP,
            primitiveRestartEnable: VK_FALSE,
        };
        let viewport = VkPipelineViewportStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            viewportCount: 1,
            pViewports: std::ptr::null(),
            scissorCount: 1,
            pScissors: std::ptr::null(),
        };
        let raster = VkPipelineRasterizationStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            depthClampEnable: VK_FALSE,
            rasterizerDiscardEnable: VK_FALSE,
            polygonMode: VK_POLYGON_MODE_FILL,
            cullMode: VK_CULL_MODE_NONE,
            frontFace: VK_FRONT_FACE_COUNTER_CLOCKWISE,
            depthBiasEnable: VK_FALSE,
            depthBiasConstantFactor: 0.0,
            depthBiasClamp: 0.0,
            depthBiasSlopeFactor: 0.0,
            lineWidth: 1.0,
        };
        let multisample = VkPipelineMultisampleStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            rasterizationSamples: VK_SAMPLE_COUNT_1_BIT,
            sampleShadingEnable: VK_FALSE,
            minSampleShading: 0.0,
            pSampleMask: std::ptr::null(),
            alphaToCoverageEnable: VK_FALSE,
            alphaToOneEnable: VK_FALSE,
        };
        let attachment = VkPipelineColorBlendAttachmentState {
            blendEnable: if over { VK_TRUE } else { VK_FALSE },
            srcColorBlendFactor: VK_BLEND_FACTOR_ONE,
            dstColorBlendFactor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            colorBlendOp: VK_BLEND_OP_ADD,
            srcAlphaBlendFactor: VK_BLEND_FACTOR_ONE,
            dstAlphaBlendFactor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
            alphaBlendOp: VK_BLEND_OP_ADD,
            colorWriteMask: VK_COLOR_COMPONENT_RGBA,
        };
        let blend = VkPipelineColorBlendStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            logicOpEnable: VK_FALSE,
            logicOp: 0,
            attachmentCount: 1,
            pAttachments: &attachment,
            blendConstants: [0.0; 4],
        };
        let states = [VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR];
        let dynamic = VkPipelineDynamicStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            dynamicStateCount: states.len() as u32,
            pDynamicStates: states.as_ptr(),
        };
        let rendering = VkPipelineRenderingCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
            pNext: std::ptr::null(),
            viewMask: 0,
            colorAttachmentCount: 1,
            pColorAttachmentFormats: &format,
            depthAttachmentFormat: VK_FORMAT_UNDEFINED,
            stencilAttachmentFormat: VK_FORMAT_UNDEFINED,
        };
        let info = VkGraphicsPipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            pNext: (&raw const rendering).cast(),
            flags: 0,
            stageCount: stages.len() as u32,
            pStages: stages.as_ptr(),
            pVertexInputState: &vertex_input,
            pInputAssemblyState: &assembly,
            pTessellationState: std::ptr::null(),
            pViewportState: &viewport,
            pRasterizationState: &raster,
            pMultisampleState: &multisample,
            pDepthStencilState: std::ptr::null(),
            pColorBlendState: &blend,
            pDynamicState: &dynamic,
            layout: self.layout,
            renderPass: VK_NULL_HANDLE,
            subpass: 0,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipeline = VK_NULL_HANDLE;
        VkError::check("vkCreateGraphicsPipelines(compose)", unsafe {
            (self.ctx.dev.create_graphics_pipelines)(
                self.ctx.device,
                VK_NULL_HANDLE,
                1,
                &info,
                std::ptr::null(),
                &mut pipeline,
            )
        })?;
        super::probe::ours("the frame composed for the window", true, pipeline, true);
        Ok(pipeline)
    }

    fn grid(&self, want: VkExtent2D) -> Option<(VkImage, VkImageView, VkExtent2D)> {
        let mut grids = self.grids.lock().unwrap_or_else(|e| e.into_inner());
        let covers = |g: &Grid| g.extent.width >= want.width && g.extent.height >= want.height;
        if let Some(g) = grids.held.as_ref().filter(|g| covers(g)) {
            return Some((g.image, g.view, g.extent));
        }
        if grids.refused == Some(want) {
            return None;
        }
        let extent = grids.held.as_ref().map_or(want, |g| VkExtent2D {
            width: g.extent.width.max(want.width),
            height: g.extent.height.max(want.height),
        });
        if grids.held.is_some() {
            let _ = self.ctx.graphics_queue().wait_idle(self.ctx);
            grids.held = None;
        }
        match Grid::new(self.ctx, extent, self.grid_format) {
            Ok(g) => {
                let made = (g.image, g.view, g.extent);
                grids.held = Some(g);
                grids.refused = None;
                Some(made)
            }
            Err(why) => {
                tracing::warn!(
                    ?why,
                    width = extent.width,
                    height = extent.height,
                    "the intermediate composition image could not be made"
                );
                grids.refused = Some(want);
                None
            }
        }
    }

    fn barrier(
        &self,
        cmd: VkCommandBuffer,
        memory: Option<&VkMemoryBarrier2>,
        images: &[VkImageMemoryBarrier2],
    ) {
        let info = VkDependencyInfo {
            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            pNext: std::ptr::null(),
            dependencyFlags: 0,
            memoryBarrierCount: u32::from(memory.is_some()),
            pMemoryBarriers: memory.map_or(std::ptr::null(), std::ptr::from_ref),
            bufferMemoryBarrierCount: 0,
            pBufferMemoryBarriers: std::ptr::null(),
            imageMemoryBarrierCount: images.len() as u32,
            pImageMemoryBarriers: images.as_ptr(),
        };
        unsafe { (self.ctx.dev.cmd_pipeline_barrier2)(cmd, &info) };
    }

    fn begin(&self, cmd: VkCommandBuffer, view: VkImageView, extent: VkExtent2D, load_op: u32) {
        let area = VkRect2D {
            offset: VkOffset2D { x: 0, y: 0 },
            extent,
        };
        let attachment = VkRenderingAttachmentInfo {
            sType: VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
            pNext: std::ptr::null(),
            imageView: view,
            imageLayout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            resolveMode: VK_RESOLVE_MODE_NONE,
            resolveImageView: VK_NULL_HANDLE,
            resolveImageLayout: VK_IMAGE_LAYOUT_UNDEFINED,
            loadOp: load_op,
            storeOp: VK_ATTACHMENT_STORE_OP_STORE,
            clearValue: VkClearValue {
                color: [0.0, 0.0, 0.0, 1.0],
            },
        };
        let rendering = VkRenderingInfo {
            sType: VK_STRUCTURE_TYPE_RENDERING_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            renderArea: area,
            layerCount: 1,
            viewMask: 0,
            colorAttachmentCount: 1,
            pColorAttachments: &attachment,
            pDepthAttachment: std::ptr::null(),
            pStencilAttachment: std::ptr::null(),
        };
        unsafe {
            (self.ctx.dev.cmd_begin_rendering)(cmd, &rendering);
            (self.ctx.dev.cmd_set_scissor)(cmd, 0, 1, &area);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &self,
        cmd: VkCommandBuffer,
        pipeline: VkPipeline,
        view: VkImageView,
        layout: VkImageLayout,
        size: (u32, u32),
        placed: &Placed,
        key: Option<[f32; 4]>,
    ) {
        let ctx = self.ctx;
        let image = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: view,
            imageLayout: layout,
        };
        let write = VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: std::ptr::null(),
            dstSet: VK_NULL_HANDLE,
            dstBinding: 0,
            dstArrayElement: 0,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
            pImageInfo: &image,
            pBufferInfo: std::ptr::null(),
            pTexelBufferView: std::ptr::null(),
        };
        let push = Push {
            uv: placed.uv,
            footprint: placed.footprint,
            size: [size.0 as f32, size.1 as f32],
            key: key.unwrap_or([0.0; 4]),
        };
        let push_descriptor = ctx
            .dev
            .cmd_push_descriptor_set_khr
            .expect("checked in Composer::new");
        unsafe {
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
            push_descriptor(
                cmd,
                VK_PIPELINE_BIND_POINT_GRAPHICS,
                self.layout,
                0,
                1,
                &write,
            );
            (ctx.dev.cmd_push_constants)(
                cmd,
                self.layout,
                PUSH_STAGES,
                0,
                size_of::<Push>() as u32,
                (&raw const push).cast(),
            );
            (ctx.dev.cmd_set_viewport)(cmd, 0, 1, &placed.viewport);
            (ctx.dev.cmd_draw)(cmd, 4, 1, 0, 0);
        }
    }

    fn draw_planes(
        &self,
        cmd: VkCommandBuffer,
        onto: usize,
        planes: &[Plane],
        placed: &[Option<Placed>],
    ) {
        for (k, (plane, placed)) in planes.iter().zip(placed).enumerate() {
            if let Some(placed) = placed {
                self.draw_plane(cmd, onto, k > 0, plane, placed);
            }
        }
    }

    fn draw_plane(&self, cmd: VkCommandBuffer, onto: usize, over: bool, plane: &Plane, placed: &Placed) {
        let hdr10 = self.grid_format == VK_FORMAT_R16G16B16A16_SFLOAT;
        let srgb = (!hdr10 || over) && plane.image.format_info.is_srgb;
        let sampling = filter(placed.footprint).max(usize::from(hdr10));
        self.draw(
            cmd,
            self.pipelines[onto][usize::from(over)][usize::from(srgb)][sampling],
            plane.image.default_view,
            VK_IMAGE_LAYOUT_GENERAL,
            (plane.image.desc.width, plane.image.desc.height),
            placed,
            plane.key,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        cmd: VkCommandBuffer,
        planes: &[Plane],
        target: VkImage,
        view: VkImageView,
        extent: VkExtent2D,
        final_layout: VkImageLayout,
        sdr_output: bool,
    ) {
        let mode = if sdr_output { Composition::PreserveNativeSdr } else { Composition::Legacy };
        self.record_composition(cmd, planes, target, view, extent, final_layout, mode);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_composition(
        &self,
        cmd: VkCommandBuffer,
        planes: &[Plane],
        target: VkImage,
        view: VkImageView,
        extent: VkExtent2D,
        final_layout: VkImageLayout,
        mode: Composition,
    ) {
        self.record_into(cmd, planes, target, view, extent, final_layout, mode, None, true);
    }

    pub(crate) fn prepare_hdr10<'a>(
        &self,
        planes: &[Plane<'a>],
        extent: VkExtent2D,
    ) -> Result<HdrComposition<'a>, VkError> {
        let mut scene = None;
        for (i, plane) in planes.iter().enumerate() {
            match plane.color_space {
                0 => (),
                HDR10_PQ_COLOR_SPACE if scene.is_none() => scene = Some(i),
                other => {
                    return Err(VkError::Unsupported(format!(
                        "HDR10 composition plane color space {other}"
                    )));
                }
            }
        }
        let scene = scene.ok_or_else(|| {
            VkError::Unsupported("HDR10 composition requires a PQ scene plane".into())
        })?;
        if let [plane] = planes
            && pq_unchanged(
                &plane.shape(),
                plane.image.format_info.vk_format,
                plane.key,
                self.format,
                extent,
                super::hdr_settings::settings().scene_scale(),
            )
        {
            return Ok(HdrComposition {
                planes: vec![*plane],
                extent,
                hdr: Hdr::Unchanged,
            });
        }
        let grid = self.grid(extent).ok_or_else(|| {
            VkError::Unsupported("HDR10 linear composition image is unavailable".into())
        })?;
        let mut ordered = planes.to_vec();
        ordered[..=scene].rotate_right(1);
        Ok(HdrComposition {
            planes: ordered,
            extent,
            hdr: Hdr::Grid(grid),
        })
    }

    pub(crate) fn record_prepared_hdr10(
        &self,
        cmd: VkCommandBuffer,
        composition: &HdrComposition<'_>,
        target: VkImage,
        view: VkImageView,
        final_layout: VkImageLayout,
    ) {
        self.record_into(
            cmd,
            &composition.planes,
            target,
            view,
            composition.extent,
            final_layout,
            Composition::Legacy,
            Some(composition.hdr),
            true,
        );
    }

    /// `record` draws these planes straight onto the target: two SDR planes over a whole-screen scene drawn at its own size.
    fn draws_directly(&self, planes: &[Plane], shapes: &[Shape], placed: &[Option<Placed>]) -> bool {
        matches!(self.format, VK_FORMAT_B8G8R8A8_UNORM | VK_FORMAT_R8G8B8A8_UNORM)
            && planes.len() == 2
            && planes.iter().all(|p| p.color_space == SDR_COLOR_SPACE && p.image.desc.dxgi_format == 28)
            && shapes[0].rect() == [0, 0, shapes[0].width as i32, shapes[0].height as i32]
            && shapes[0].spot() == [0.0, 0.0, 1.0, 1.0]
            && placed[0].is_some_and(|p| p.footprint == [1.0, 1.0])
    }

    /// With frame generation, what of a present is drawn after generation: the planes over the scene. Only where `record`
    /// draws the planes straight onto the target, so that the scene (`record_scene`) and then these planes on a frame
    /// (`record_shown`) give the pixels `record` gives.
    pub(crate) fn split<'a>(&self, planes: &[Plane<'a>], extent: VkExtent2D, sdr_output: bool) -> Option<Over<'a>> {
        let shapes: Vec<_> = planes.iter().map(Plane::shape).collect();
        let placed = place(&shapes, extent);
        (sdr_output && self.draws_directly(planes, &shapes, &placed)).then(|| Over {
            planes: planes.iter().zip(placed).skip(1).filter_map(|(plane, placed)| Some((*plane, placed?))).collect(),
        })
    }

    /// The scene alone, as `record` draws it under the planes `split` kept.
    pub(crate) fn record_scene(
        &self,
        cmd: VkCommandBuffer,
        planes: &[Plane],
        target: VkImage,
        view: VkImageView,
        extent: VkExtent2D,
        final_layout: VkImageLayout,
    ) {
        let scene = &planes[..planes.len().min(1)];
        self.record_into(cmd, scene, target, view, extent, final_layout, Composition::PreserveNativeSdr, None, false);
    }

    /// A frame frame generation shows: `frame` (generated or rendered, in its layout) copied to `output`, then the
    /// planes over the scene and PengVIn's menu drawn on it, as `record` draws them. `output` is left in its layout.
    pub(crate) fn record_shown(
        &self,
        cmd: VkCommandBuffer,
        frame: (VkImage, VkImageLayout),
        output: (VkImage, VkImageView, VkImageLayout),
        extent: VkExtent2D,
        over: &Over,
    ) {
        let (image, view, layout) = output;
        let drawn = (
            VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
            VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
        );
        copy_shown(self.ctx, cmd, frame, (image, drawn), extent);
        let written = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            srcAccessMask: VK_ACCESS_2_MEMORY_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
            dstAccessMask: VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
        };
        self.barrier(cmd, Some(&written), &[]);
        self.begin(cmd, view, extent, VK_ATTACHMENT_LOAD_OP_LOAD);
        for (plane, placed) in &over.planes {
            self.draw_plane(cmd, 0, true, plane, placed);
        }
        crate::menu_overlay::draw(self.ctx, cmd, extent);
        unsafe { (self.ctx.dev.cmd_end_rendering)(cmd) };
        let shown = transition(image, drawn, (layout, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_READ_BIT));
        self.barrier(cmd, None, &[shown]);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_into(
        &self,
        cmd: VkCommandBuffer,
        planes: &[Plane],
        target: VkImage,
        view: VkImageView,
        extent: VkExtent2D,
        final_layout: VkImageLayout,
        mode: Composition,
        hdr: Option<Hdr>,
        menu: bool,
    ) {
        let shapes: Vec<_> = planes.iter().map(Plane::shape).collect();
        let placed = place(&shapes, extent);
        let shrunk = placed
            .iter()
            .flatten()
            .any(|p| p.footprint[0] > 1.0 || p.footprint[1] > 1.0);
        let direct = match mode {
            Composition::Legacy => false,
            Composition::PreserveNativeSdr => self.draws_directly(planes, &shapes, &placed),
            #[cfg(test)]
            Composition::Direct => true,
        };
        let composed = if let Some(Hdr::Grid(hdr_grid)) = hdr {
            Some((None, extent, hdr_grid))
        } else if hdr.is_some() {
            None
        } else if !direct && planes.len() > 1 && shrunk {
            shapes
                .first()
                .and_then(canvas)
                .zip(grid(&shapes, self.limit))
                .and_then(|(canvas, want)| Some((Some(canvas), want, self.grid(want)?)))
        } else {
            None
        };
        let written = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            srcAccessMask: VK_ACCESS_2_MEMORY_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
            dstAccessMask: VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
        };
        let drawn = (
            VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
            VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT,
        );
        let to_draw = transition(
            target,
            (
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
                VK_ACCESS_2_NONE,
            ),
            drawn,
        );
        match composed {
            Some((canvas, want, (grid, grid_view, held))) => {
                let to_grid = transition(
                    grid,
                    (
                        VK_IMAGE_LAYOUT_UNDEFINED,
                        VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
                        VK_ACCESS_2_NONE,
                    ),
                    drawn,
                );
                self.barrier(cmd, Some(&written), &[to_grid]);
                self.begin(cmd, grid_view, want, VK_ATTACHMENT_LOAD_OP_CLEAR);
                self.draw_planes(cmd, 1, planes, &place(&shapes, want));
                unsafe { (self.ctx.dev.cmd_end_rendering)(cmd) };
                let to_read = transition(
                    grid,
                    drawn,
                    (
                        VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                        VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
                        VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
                    ),
                );
                self.barrier(cmd, None, &[to_read, to_draw]);
                let (origin, size) = canvas.map_or_else(
                    || ((0.0, 0.0), (extent.width as f32, extent.height as f32)),
                    |canvas| content(canvas, extent),
                );
                let whole = Placed {
                    viewport: VkViewport {
                        x: origin.0,
                        y: origin.1,
                        width: size.0,
                        height: size.1,
                        minDepth: 0.0,
                        maxDepth: 1.0,
                    },
                    uv: [
                        0.0,
                        0.0,
                        want.width as f32 / held.width as f32,
                        want.height as f32 / held.height as f32,
                    ],
                    footprint: [want.width as f32 / size.0, want.height as f32 / size.1],
                };
                self.begin(cmd, view, extent, VK_ATTACHMENT_LOAD_OP_CLEAR);
                self.draw(
                    cmd,
                    self.pipelines[0][0][0][filter(whole.footprint)],
                    grid_view,
                    VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                    (held.width, held.height),
                    &whole,
                    None,
                );
            }
            None => {
                self.barrier(cmd, Some(&written), &[to_draw]);
                self.begin(cmd, view, extent, VK_ATTACHMENT_LOAD_OP_CLEAR);
                if let Some(Hdr::Unchanged) = hdr {
                    if let ([plane], [Some(whole)]) = (planes, placed.as_slice()) {
                        self.draw(
                            cmd,
                            self.unchanged,
                            plane.image.default_view,
                            VK_IMAGE_LAYOUT_GENERAL,
                            (plane.image.desc.width, plane.image.desc.height),
                            whole,
                            None,
                        );
                    }
                } else {
                    self.draw_planes(cmd, 0, planes, &placed);
                }
            }
        }
        if menu {
            crate::menu_overlay::draw(self.ctx, cmd, extent);
        }
        unsafe { (self.ctx.dev.cmd_end_rendering)(cmd) };
        let shown = transition(
            target,
            drawn,
            (
                final_layout,
                VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                VK_ACCESS_2_MEMORY_READ_BIT,
            ),
        );
        self.barrier(cmd, None, &[shown]);
    }
}

impl Drop for Composer {
    fn drop(&mut self) {
        let (dev, device) = (&self.ctx.dev, self.ctx.device);
        unsafe {
            let pipelines = self.pipelines.into_iter().flatten().flatten().flatten();
            for p in pipelines.chain([self.unchanged]) {
                if p != VK_NULL_HANDLE {
                    (dev.destroy_pipeline)(device, p, std::ptr::null());
                }
            }
            if self.layout != VK_NULL_HANDLE {
                (dev.destroy_pipeline_layout)(device, self.layout, std::ptr::null());
            }
            if self.set_layout != VK_NULL_HANDLE {
                (dev.destroy_descriptor_set_layout)(device, self.set_layout, std::ptr::null());
            }
            if self.sampler != VK_NULL_HANDLE {
                (dev.destroy_sampler)(device, self.sampler, std::ptr::null());
            }
        }
    }
}

struct Spirv {
    words: Vec<u32>,
    next: u32,
}

impl Spirv {
    fn new(model: u32, interface: usize) -> (Self, u32, u32, Vec<u32>) {
        let mut s = Self {
            words: vec![0x0723_0203, 0x0001_0500, 0, 0, 0],
            next: 1,
        };
        s.op(op::CAPABILITY, &[1]);
        let glsl = s.id();
        let mut import = vec![glsl];
        import.extend(text("GLSL.std.450"));
        s.op(op::EXT_INST_IMPORT, &import);
        s.op(op::MEMORY_MODEL, &[0, 1]);
        let main = s.id();
        let vars: Vec<u32> = (0..interface).map(|_| s.id()).collect();
        let mut entry = vec![model, main];
        entry.extend(text("main"));
        entry.extend(&vars);
        s.op(op::ENTRY_POINT, &entry);
        (s, glsl, main, vars)
    }

    fn id(&mut self) -> u32 {
        let id = self.next;
        self.next += 1;
        id
    }

    fn op(&mut self, code: u16, operands: &[u32]) {
        self.words
            .push(((operands.len() as u32 + 1) << 16) | u32::from(code));
        self.words.extend_from_slice(operands);
    }

    fn def(&mut self, code: u16, operands: &[u32]) -> u32 {
        let id = self.id();
        let mut all = vec![id];
        all.extend_from_slice(operands);
        self.op(code, &all);
        id
    }

    fn val(&mut self, code: u16, ty: u32, operands: &[u32]) -> u32 {
        let id = self.id();
        let mut all = vec![ty, id];
        all.extend_from_slice(operands);
        self.op(code, &all);
        id
    }

    fn float(&mut self, ty: u32, v: f32) -> u32 {
        self.val(op::CONSTANT, ty, &[v.to_bits()])
    }

    fn finish(mut self) -> Vec<u32> {
        self.words[3] = self.next;
        self.words
    }
}

fn text(s: &str) -> Vec<u32> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.resize((bytes.len() / 4 + 1) * 4, 0);
    bytes
        .chunks(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

mod op {
    pub const EXT_INST_IMPORT: u16 = 11;
    pub const EXT_INST: u16 = 12;
    pub const MEMORY_MODEL: u16 = 14;
    pub const ENTRY_POINT: u16 = 15;
    pub const EXECUTION_MODE: u16 = 16;
    pub const CAPABILITY: u16 = 17;
    pub const TYPE_VOID: u16 = 19;
    pub const TYPE_BOOL: u16 = 20;
    pub const TYPE_INT: u16 = 21;
    pub const TYPE_FLOAT: u16 = 22;
    pub const TYPE_VECTOR: u16 = 23;
    pub const TYPE_IMAGE: u16 = 25;
    pub const TYPE_SAMPLED_IMAGE: u16 = 27;
    pub const TYPE_STRUCT: u16 = 30;
    pub const TYPE_POINTER: u16 = 32;
    pub const TYPE_FUNCTION: u16 = 33;
    pub const CONSTANT: u16 = 43;
    pub const CONSTANT_COMPOSITE: u16 = 44;
    pub const FUNCTION: u16 = 54;
    pub const FUNCTION_END: u16 = 56;
    pub const VARIABLE: u16 = 59;
    pub const LOAD: u16 = 61;
    pub const STORE: u16 = 62;
    pub const ACCESS_CHAIN: u16 = 65;
    pub const DECORATE: u16 = 71;
    pub const MEMBER_DECORATE: u16 = 72;
    pub const VECTOR_SHUFFLE: u16 = 79;
    pub const COMPOSITE_CONSTRUCT: u16 = 80;
    pub const COMPOSITE_EXTRACT: u16 = 81;
    pub const COMPOSITE_INSERT: u16 = 82;
    pub const IMAGE_SAMPLE_EXPLICIT_LOD: u16 = 88;
    pub const IMAGE_FETCH: u16 = 95;
    pub const IMAGE: u16 = 100;
    pub const CONVERT_F_TO_S: u16 = 110;
    pub const CONVERT_S_TO_F: u16 = 111;
    pub const I_ADD: u16 = 128;
    pub const F_ADD: u16 = 129;
    pub const I_SUB: u16 = 130;
    pub const F_SUB: u16 = 131;
    pub const F_MUL: u16 = 133;
    pub const F_DIV: u16 = 136;
    pub const VECTOR_TIMES_SCALAR: u16 = 142;
    pub const SELECT: u16 = 169;
    pub const S_LESS_THAN_EQUAL: u16 = 179;
    pub const F_ORD_GREATER_THAN: u16 = 186;
    pub const SHIFT_RIGHT_ARITHMETIC: u16 = 195;
    pub const BITWISE_AND: u16 = 199;
    pub const LOOP_MERGE: u16 = 246;
    pub const LABEL: u16 = 248;
    pub const BRANCH: u16 = 249;
    pub const BRANCH_CONDITIONAL: u16 = 250;
    pub const RETURN: u16 = 253;
}

mod spv {
    pub const VERTEX: u32 = 0;
    pub const FRAGMENT: u32 = 4;
    pub const ORIGIN_UPPER_LEFT: u32 = 7;
    pub const BLOCK: u32 = 2;
    pub const BUILT_IN: u32 = 11;
    pub const LOCATION: u32 = 30;
    pub const BINDING: u32 = 33;
    pub const DESCRIPTOR_SET: u32 = 34;
    pub const OFFSET: u32 = 35;
    pub const POSITION: u32 = 0;
    pub const FRAG_COORD: u32 = 15;
    pub const VERTEX_INDEX: u32 = 42;
    pub const UNIFORM_CONSTANT: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const OUTPUT: u32 = 3;
    pub const PUSH_CONSTANT: u32 = 9;
    pub const FUNCTION: u32 = 7;
    pub const DIM_2D: u32 = 1;
    pub const LOD: u32 = 2;
    pub const FLOOR: u32 = 8;
    pub const CEIL: u32 = 9;
    pub const POW: u32 = 26;
    pub const FMIN: u32 = 37;
    pub const FMAX: u32 = 40;
    pub const FCLAMP: u32 = 43;
    pub const SCLAMP: u32 = 45;
    pub const FMIX: u32 = 46;
    pub const FABS: u32 = 4;
}

fn decorate_push(s: &mut Spirv, block: u32) {
    s.op(op::DECORATE, &[block, spv::BLOCK]);
    for (member, offset) in [(0, 0), (1, 16), (2, 24), (3, 32)] {
        s.op(op::MEMBER_DECORATE, &[block, member, spv::OFFSET, offset]);
    }
}

pub(crate) fn vertex_spirv() -> Vec<u32> {
    let (mut s, glsl, main, vars) = Spirv::new(spv::VERTEX, 4);
    let [vertex_index, position, uv, push] = [vars[0], vars[1], vars[2], vars[3]];
    s.op(
        op::DECORATE,
        &[vertex_index, spv::BUILT_IN, spv::VERTEX_INDEX],
    );
    s.op(op::DECORATE, &[position, spv::BUILT_IN, spv::POSITION]);
    s.op(op::DECORATE, &[uv, spv::LOCATION, 0]);
    let block = s.id();
    decorate_push(&mut s, block);
    let void = s.def(op::TYPE_VOID, &[]);
    let func = s.def(op::TYPE_FUNCTION, &[void]);
    let float = s.def(op::TYPE_FLOAT, &[32]);
    let vec2 = s.def(op::TYPE_VECTOR, &[float, 2]);
    let vec4 = s.def(op::TYPE_VECTOR, &[float, 4]);
    let int = s.def(op::TYPE_INT, &[32, 1]);
    s.op(op::TYPE_STRUCT, &[block, vec4, vec2, vec2, vec4]);
    let block_ptr = s.def(op::TYPE_POINTER, &[spv::PUSH_CONSTANT, block]);
    let vec4_push = s.def(op::TYPE_POINTER, &[spv::PUSH_CONSTANT, vec4]);
    let int_in = s.def(op::TYPE_POINTER, &[spv::INPUT, int]);
    let vec4_out = s.def(op::TYPE_POINTER, &[spv::OUTPUT, vec4]);
    let vec2_out = s.def(op::TYPE_POINTER, &[spv::OUTPUT, vec2]);
    let one = s.val(op::CONSTANT, int, &[1]);
    let zero = s.val(op::CONSTANT, int, &[0]);
    let f0 = s.float(float, 0.0);
    let f1 = s.float(float, 1.0);
    let f2 = s.float(float, 2.0);
    let ones = s.val(op::CONSTANT_COMPOSITE, vec2, &[f1, f1]);
    s.op(op::VARIABLE, &[int_in, vertex_index, spv::INPUT]);
    s.op(op::VARIABLE, &[vec4_out, position, spv::OUTPUT]);
    s.op(op::VARIABLE, &[vec2_out, uv, spv::OUTPUT]);
    s.op(op::VARIABLE, &[block_ptr, push, spv::PUSH_CONSTANT]);
    s.op(op::FUNCTION, &[void, main, 0, func]);
    let label = s.id();
    s.op(op::LABEL, &[label]);
    let index = s.val(op::LOAD, int, &[vertex_index]);
    let x = s.val(op::BITWISE_AND, int, &[index, one]);
    let y = s.val(op::SHIFT_RIGHT_ARITHMETIC, int, &[index, one]);
    let fx = s.val(op::CONVERT_S_TO_F, float, &[x]);
    let fy = s.val(op::CONVERT_S_TO_F, float, &[y]);
    let corner = s.val(op::COMPOSITE_CONSTRUCT, vec2, &[fx, fy]);
    let rect_at = s.val(op::ACCESS_CHAIN, vec4_push, &[push, zero]);
    let rect = s.val(op::LOAD, vec4, &[rect_at]);
    let from = s.val(op::VECTOR_SHUFFLE, vec2, &[rect, rect, 0, 1]);
    let to = s.val(op::VECTOR_SHUFFLE, vec2, &[rect, rect, 2, 3]);
    let at = s.val(op::EXT_INST, vec2, &[glsl, spv::FMIX, from, to, corner]);
    s.op(op::STORE, &[uv, at]);
    let doubled = s.val(op::VECTOR_TIMES_SCALAR, vec2, &[corner, f2]);
    let ndc = s.val(op::F_SUB, vec2, &[doubled, ones]);
    let nx = s.val(op::COMPOSITE_EXTRACT, float, &[ndc, 0]);
    let ny = s.val(op::COMPOSITE_EXTRACT, float, &[ndc, 1]);
    let out = s.val(op::COMPOSITE_CONSTRUCT, vec4, &[nx, ny, f0, f1]);
    s.op(op::STORE, &[position, out]);
    s.op(op::RETURN, &[]);
    s.op(op::FUNCTION_END, &[]);
    s.finish()
}

/// Writes the plane's texel under each fragment with alpha 1, the alpha the PQ encode pass
/// writes. FragCoord is the pixel centre x + 0.5, which truncates to x, and OpImageFetch reads
/// that one texel unfiltered, so no neighbour can blend in; a UNORM code read as code / (2^n - 1)
/// and stored to a UNORM target of the same width rounds back to the same code.
fn unchanged_spirv() -> Vec<u32> {
    let (mut s, _, main, vars) = Spirv::new(spv::FRAGMENT, 3);
    let [plane, coord, color] = [vars[0], vars[1], vars[2]];
    s.op(op::EXECUTION_MODE, &[main, spv::ORIGIN_UPPER_LEFT]);
    s.op(op::DECORATE, &[plane, spv::DESCRIPTOR_SET, 0]);
    s.op(op::DECORATE, &[plane, spv::BINDING, 0]);
    s.op(op::DECORATE, &[coord, spv::BUILT_IN, spv::FRAG_COORD]);
    s.op(op::DECORATE, &[color, spv::LOCATION, 0]);
    let void = s.def(op::TYPE_VOID, &[]);
    let func = s.def(op::TYPE_FUNCTION, &[void]);
    let float = s.def(op::TYPE_FLOAT, &[32]);
    let vec2 = s.def(op::TYPE_VECTOR, &[float, 2]);
    let vec4 = s.def(op::TYPE_VECTOR, &[float, 4]);
    let int = s.def(op::TYPE_INT, &[32, 1]);
    let ivec2 = s.def(op::TYPE_VECTOR, &[int, 2]);
    let image = s.def(op::TYPE_IMAGE, &[float, spv::DIM_2D, 0, 0, 0, 1, 0]);
    let sampled = s.def(op::TYPE_SAMPLED_IMAGE, &[image]);
    let sampled_ptr = s.def(op::TYPE_POINTER, &[spv::UNIFORM_CONSTANT, sampled]);
    let vec4_in = s.def(op::TYPE_POINTER, &[spv::INPUT, vec4]);
    let vec4_out = s.def(op::TYPE_POINTER, &[spv::OUTPUT, vec4]);
    let opaque = s.float(float, 1.0);
    let lod = s.val(op::CONSTANT, int, &[0]);
    s.op(op::VARIABLE, &[sampled_ptr, plane, spv::UNIFORM_CONSTANT]);
    s.op(op::VARIABLE, &[vec4_in, coord, spv::INPUT]);
    s.op(op::VARIABLE, &[vec4_out, color, spv::OUTPUT]);
    s.op(op::FUNCTION, &[void, main, 0, func]);
    let entry = s.id();
    s.op(op::LABEL, &[entry]);
    let at = s.val(op::LOAD, vec4, &[coord]);
    let xy = s.val(op::VECTOR_SHUFFLE, vec2, &[at, at, 0, 1]);
    let texel_at = s.val(op::CONVERT_F_TO_S, ivec2, &[xy]);
    let texture = s.val(op::LOAD, sampled, &[plane]);
    let picture = s.val(op::IMAGE, image, &[texture]);
    let texel = s.val(op::IMAGE_FETCH, vec4, &[picture, texel_at, spv::LOD, lod]);
    let out = s.val(op::COMPOSITE_INSERT, vec4, &[opaque, texel, 3]);
    s.op(op::STORE, &[color, out]);
    s.op(op::RETURN, &[]);
    s.op(op::FUNCTION_END, &[]);
    s.finish()
}

struct Srgb {
    glsl: u32,
    vec3: u32,
    bvec3: u32,
    encode_gain: u32,
    encode_exponent: u32,
    encode_scale: u32,
    offset: u32,
    encode_knee: u32,
    decode_gain: u32,
    decode_scale: u32,
    decode_exponent: u32,
    decode_knee: u32,
}

impl Srgb {
    fn encode(&self, s: &mut Spirv, linear: u32) -> u32 {
        let low = s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[linear, self.encode_gain],
        );
        let curve = s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, spv::POW, linear, self.encode_exponent],
        );
        let scaled = s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[curve, self.encode_scale],
        );
        let high = s.val(op::F_SUB, self.vec3, &[scaled, self.offset]);
        let above = s.val(
            op::F_ORD_GREATER_THAN,
            self.bvec3,
            &[linear, self.encode_knee],
        );
        s.val(op::SELECT, self.vec3, &[above, high, low])
    }

    fn decode(&self, s: &mut Spirv, encoded: u32) -> u32 {
        let low = s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[encoded, self.decode_gain],
        );
        let shifted = s.val(op::F_ADD, self.vec3, &[encoded, self.offset]);
        let base = s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[shifted, self.decode_scale],
        );
        let high = s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, spv::POW, base, self.decode_exponent],
        );
        let above = s.val(
            op::F_ORD_GREATER_THAN,
            self.bvec3,
            &[encoded, self.decode_knee],
        );
        s.val(op::SELECT, self.vec3, &[above, high, low])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Filter {
    Bilinear,
    Area(u32),
    AreaLoop,
}

pub(crate) const FILTERS: [Filter; 5] = [
    Filter::Bilinear,
    Filter::Area(3),
    Filter::Area(4),
    Filter::Area(5),
    Filter::AreaLoop,
];

pub(crate) fn filter(footprint: [f32; 2]) -> usize {
    let widest = footprint[0].max(footprint[1]);
    if widest <= 1.0 {
        return 0;
    }
    let taps = widest.ceil() as u32 + 1;
    FILTERS
        .iter()
        .position(|&f| matches!(f, Filter::Area(n) if n >= taps))
        .unwrap_or(FILTERS.len() - 1)
}

#[derive(Clone, Copy)]
struct Totals {
    linear: u32,
    cover: u32,
    alpha: u32,
    weight: u32,
    excess: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transfer {
    Sdr,
    DecodePq,
    LinearizeSdr,
    EncodePq,
}

pub(crate) fn fragment_spirv(srgb_view: bool, premultiplied: bool, filter: Filter) -> Vec<u32> {
    fragment_spirv_with_transfer(srgb_view, premultiplied, filter, Transfer::Sdr)
}

fn fragment_spirv_with_transfer(
    srgb_view: bool,
    premultiplied: bool,
    filter: Filter,
    transfer: Transfer,
) -> Vec<u32> {
    let (mut s, glsl, main, vars) = Spirv::new(spv::FRAGMENT, 4);
    let [plane, uv, color, push] = [vars[0], vars[1], vars[2], vars[3]];
    s.op(op::EXECUTION_MODE, &[main, spv::ORIGIN_UPPER_LEFT]);
    s.op(op::DECORATE, &[plane, spv::DESCRIPTOR_SET, 0]);
    s.op(op::DECORATE, &[plane, spv::BINDING, 0]);
    s.op(op::DECORATE, &[uv, spv::LOCATION, 0]);
    s.op(op::DECORATE, &[color, spv::LOCATION, 0]);
    let block = s.id();
    decorate_push(&mut s, block);
    let void = s.def(op::TYPE_VOID, &[]);
    let func = s.def(op::TYPE_FUNCTION, &[void]);
    let float = s.def(op::TYPE_FLOAT, &[32]);
    let vec2 = s.def(op::TYPE_VECTOR, &[float, 2]);
    let vec3 = s.def(op::TYPE_VECTOR, &[float, 3]);
    let vec4 = s.def(op::TYPE_VECTOR, &[float, 4]);
    let int = s.def(op::TYPE_INT, &[32, 1]);
    let ivec2 = s.def(op::TYPE_VECTOR, &[int, 2]);
    let boolean = s.def(op::TYPE_BOOL, &[]);
    let bvec3 = s.def(op::TYPE_VECTOR, &[boolean, 3]);
    let image = s.def(op::TYPE_IMAGE, &[float, spv::DIM_2D, 0, 0, 0, 1, 0]);
    let sampled = s.def(op::TYPE_SAMPLED_IMAGE, &[image]);
    let sampled_ptr = s.def(op::TYPE_POINTER, &[spv::UNIFORM_CONSTANT, sampled]);
    s.op(op::TYPE_STRUCT, &[block, vec4, vec2, vec2, vec4]);
    let block_ptr = s.def(op::TYPE_POINTER, &[spv::PUSH_CONSTANT, block]);
    let vec2_push = s.def(op::TYPE_POINTER, &[spv::PUSH_CONSTANT, vec2]);
    let vec4_push = s.def(op::TYPE_POINTER, &[spv::PUSH_CONSTANT, vec4]);
    let vec2_in = s.def(op::TYPE_POINTER, &[spv::INPUT, vec2]);
    let vec4_out = s.def(op::TYPE_POINTER, &[spv::OUTPUT, vec4]);
    let int_local = s.def(op::TYPE_POINTER, &[spv::FUNCTION, int]);
    let float_local = s.def(op::TYPE_POINTER, &[spv::FUNCTION, float]);
    let vec3_local = s.def(op::TYPE_POINTER, &[spv::FUNCTION, vec3]);
    let splat = |s: &mut Spirv, v: f32| {
        let c = s.float(float, v);
        s.val(op::CONSTANT_COMPOSITE, vec3, &[c, c, c])
    };
    let srgb = Srgb {
        glsl,
        vec3,
        bvec3,
        encode_gain: s.float(float, 12.92),
        encode_exponent: splat(&mut s, 1.0 / 2.4),
        encode_scale: s.float(float, 1.055),
        offset: splat(&mut s, 0.055),
        encode_knee: splat(&mut s, 0.003_130_8),
        decode_gain: s.float(float, 1.0 / 12.92),
        decode_scale: s.float(float, 1.0 / 1.055),
        decode_exponent: splat(&mut s, 2.4),
        decode_knee: splat(&mut s, 0.040_45),
    };
    let hdr = (transfer != Transfer::Sdr).then(|| hdr::HdrTransfer::new(&mut s, glsl, float, vec3));
    let f0 = s.float(float, 0.0);
    let f1 = s.float(float, 1.0);
    let half = s.float(float, 0.5);
    let minimum_footprint = hdr
        .as_ref()
        .map(|_| s.val(op::CONSTANT_COMPOSITE, vec2, &[f1, f1]));
    let zero3 = splat(&mut s, 0.0);
    let one3 = splat(&mut s, 1.0);
    let steps: Vec<u32> = (0..5).map(|k| s.val(op::CONSTANT, int, &[k])).collect();
    let (i0, i1, i2) = (steps[0], steps[1], steps[2]);
    let izero2 = s.val(op::CONSTANT_COMPOSITE, ivec2, &[i0, i0]);
    let ione2 = s.val(op::CONSTANT_COMPOSITE, ivec2, &[i1, i1]);
    s.op(op::VARIABLE, &[sampled_ptr, plane, spv::UNIFORM_CONSTANT]);
    s.op(op::VARIABLE, &[vec2_in, uv, spv::INPUT]);
    s.op(op::VARIABLE, &[vec4_out, color, spv::OUTPUT]);
    s.op(op::VARIABLE, &[block_ptr, push, spv::PUSH_CONSTANT]);
    s.op(op::FUNCTION, &[void, main, 0, func]);
    let entry = s.id();
    s.op(op::LABEL, &[entry]);
    let locals = (filter == Filter::AreaLoop).then(|| {
        let mut local = |ty: u32| {
            let v = s.id();
            s.op(op::VARIABLE, &[ty, v, spv::FUNCTION]);
            v
        };
        (
            [local(int_local), local(int_local)],
            [
                local(vec3_local),
                local(float_local),
                local(float_local),
                local(float_local),
            ],
            local(vec3_local),
        )
    });
    let at = s.val(op::LOAD, vec2, &[uv]);
    let texture = s.val(op::LOAD, sampled, &[plane]);
    let key_at = s.val(op::ACCESS_CHAIN, vec4_push, &[push, steps[3]]);
    let key = s.val(op::LOAD, vec4, &[key_at]);
    let keyed = |s: &mut Spirv, out: u32| {
        let rgb = s.val(op::VECTOR_SHUFFLE, vec3, &[out, out, 0, 1, 2]);
        let key_rgb = s.val(op::VECTOR_SHUFFLE, vec3, &[key, key, 0, 1, 2]);
        let tolerance = s.val(op::COMPOSITE_EXTRACT, float, &[key, 3]);
        let apart = s.val(op::F_SUB, vec3, &[rgb, key_rgb]);
        let apart = s.val(op::EXT_INST, vec3, &[glsl, spv::FABS, apart]);
        let [r, g, b] = [0, 1, 2].map(|k| s.val(op::COMPOSITE_EXTRACT, float, &[apart, k]));
        let rg = s.val(op::EXT_INST, float, &[glsl, spv::FMAX, r, g]);
        let far = s.val(op::EXT_INST, float, &[glsl, spv::FMAX, rg, b]);
        let past = s.val(op::F_SUB, float, &[far, tolerance]);
        let on = s.val(op::F_ORD_GREATER_THAN, boolean, &[tolerance, f0]);
        let scale = s.val(op::SELECT, float, &[on, tolerance, f1]);
        let ratio = s.val(op::F_DIV, float, &[past, scale]);
        let kept = s.val(op::EXT_INST, float, &[glsl, spv::FCLAMP, ratio, f0, f1]);
        let keep = s.val(op::SELECT, float, &[on, kept, f1]);
        s.val(op::VECTOR_TIMES_SCALAR, vec4, &[out, keep])
    };
    if filter == Filter::Bilinear {
        let texel = s.val(
            op::IMAGE_SAMPLE_EXPLICIT_LOD,
            vec4,
            &[texture, at, spv::LOD, f0],
        );
        let rgb = s.val(op::VECTOR_SHUFFLE, vec3, &[texel, texel, 0, 1, 2]);
        let (shown, alpha) = if let Some(hdr) = &hdr {
            debug_assert!(transfer == Transfer::EncodePq);
            (hdr.encode_pq(&mut s, rgb), f1)
        } else {
            let alpha = s.val(op::COMPOSITE_EXTRACT, float, &[texel, 3]);
            let shown = if srgb_view {
                srgb.encode(&mut s, rgb)
            } else {
                rgb
            };
            (shown, alpha)
        };
        let out = s.val(op::COMPOSITE_CONSTRUCT, vec4, &[shown, alpha]);
        let out = keyed(&mut s, out);
        s.op(op::STORE, &[color, out]);
        s.op(op::RETURN, &[]);
        s.op(op::FUNCTION_END, &[]);
        return s.finish();
    }
    let picture = s.val(op::IMAGE, image, &[texture]);
    let rect_at = s.val(op::ACCESS_CHAIN, vec4_push, &[push, i0]);
    let rect = s.val(op::LOAD, vec4, &[rect_at]);
    let footprint_at = s.val(op::ACCESS_CHAIN, vec2_push, &[push, i1]);
    let footprint = s.val(op::LOAD, vec2, &[footprint_at]);
    let footprint = minimum_footprint.map_or(footprint, |minimum| {
        s.val(op::EXT_INST, vec2, &[glsl, spv::FMAX, footprint, minimum])
    });
    let size_at = s.val(op::ACCESS_CHAIN, vec2_push, &[push, i2]);
    let size = s.val(op::LOAD, vec2, &[size_at]);
    let centre = s.val(op::F_MUL, vec2, &[at, size]);
    let reach = s.val(op::VECTOR_TIMES_SCALAR, vec2, &[footprint, half]);
    let near = s.val(op::VECTOR_SHUFFLE, vec2, &[rect, rect, 0, 1]);
    let far = s.val(op::VECTOR_SHUFFLE, vec2, &[rect, rect, 2, 3]);
    let first = s.val(op::EXT_INST, vec2, &[glsl, spv::FMIN, near, far]);
    let last = s.val(op::EXT_INST, vec2, &[glsl, spv::FMAX, near, far]);
    let start = s.val(op::F_MUL, vec2, &[first, size]);
    let end = s.val(op::F_MUL, vec2, &[last, size]);
    let below = s.val(op::F_SUB, vec2, &[centre, reach]);
    let low = s.val(op::EXT_INST, vec2, &[glsl, spv::FMAX, below, start]);
    let beyond = s.val(op::F_ADD, vec2, &[centre, reach]);
    let high = s.val(op::EXT_INST, vec2, &[glsl, spv::FMIN, beyond, end]);
    let low_floor = s.val(op::EXT_INST, vec2, &[glsl, spv::FLOOR, low]);
    let from = s.val(op::CONVERT_F_TO_S, ivec2, &[low_floor]);
    let texels = s.val(op::CONVERT_F_TO_S, ivec2, &[size]);
    let edge = s.val(op::I_SUB, ivec2, &[texels, ione2]);
    let [from_x, from_y] = [0, 1].map(|k| s.val(op::COMPOSITE_EXTRACT, int, &[from, k]));
    let [low_x, low_y] = [0, 1].map(|k| s.val(op::COMPOSITE_EXTRACT, float, &[low, k]));
    let [high_x, high_y] = [0, 1].map(|k| s.val(op::COMPOSITE_EXTRACT, float, &[high, k]));
    let overlap = |s: &mut Spirv, index: u32, low: u32, high: u32| {
        let begin = s.val(op::CONVERT_S_TO_F, float, &[index]);
        let finish = s.val(op::F_ADD, float, &[begin, f1]);
        let right = s.val(op::EXT_INST, float, &[glsl, spv::FMIN, high, finish]);
        let left = s.val(op::EXT_INST, float, &[glsl, spv::FMAX, low, begin]);
        let width = s.val(op::F_SUB, float, &[right, left]);
        s.val(op::EXT_INST, float, &[glsl, spv::FMAX, width, f0])
    };
    let tap = |s: &mut Spirv, x: u32, y: u32, height: u32| {
        let width = overlap(s, x, low_x, high_x);
        let weight = s.val(op::F_MUL, float, &[width, height]);
        let spot = s.val(op::COMPOSITE_CONSTRUCT, ivec2, &[x, y]);
        let inside = s.val(
            op::EXT_INST,
            ivec2,
            &[glsl, spv::SCLAMP, spot, izero2, edge],
        );
        let texel = s.val(op::IMAGE_FETCH, vec4, &[picture, inside, spv::LOD, i0]);
        let rgb = s.val(op::VECTOR_SHUFFLE, vec3, &[texel, texel, 0, 1, 2]);
        let raw_alpha = s.val(op::COMPOSITE_EXTRACT, float, &[texel, 3]);
        let alpha = s.val(op::EXT_INST, float, &[glsl, spv::FCLAMP, raw_alpha, f0, f1]);
        let alpha_weight = s.val(op::F_MUL, float, &[alpha, weight]);
        let clamped =
            |s: &mut Spirv, v: u32| s.val(op::EXT_INST, vec3, &[glsl, spv::FCLAMP, v, zero3, one3]);
        let (linear, cover, excess) = if premultiplied {
            let stored = if srgb_view { srgb.encode(s, rgb) } else { rgb };
            let encoded = clamped(s, stored);
            let alphas = s.val(op::COMPOSITE_CONSTRUCT, vec3, &[alpha, alpha, alpha]);
            let covered = s.val(op::EXT_INST, vec3, &[glsl, spv::FMIN, encoded, alphas]);
            let excess = s.val(op::F_SUB, vec3, &[encoded, covered]);
            let unpremultiplied = s.val(op::F_DIV, vec3, &[covered, alphas]);
            let visible = s.val(op::F_ORD_GREATER_THAN, boolean, &[alpha, f0]);
            let straight = s.val(op::SELECT, vec3, &[visible, unpremultiplied, zero3]);
            let mut linear = srgb.decode(s, straight);
            let mut excess = excess;
            if let Some(hdr) = &hdr {
                debug_assert!(transfer == Transfer::LinearizeSdr);
                linear = hdr.sdr_to_linear(s, linear);
                let linear_excess = srgb.decode(s, excess);
                excess = hdr.sdr_to_linear(s, linear_excess);
            }
            let excess = s.val(op::VECTOR_TIMES_SCALAR, vec3, &[excess, weight]);
            (linear, alpha_weight, Some(excess))
        } else if let Some(hdr) = &hdr {
            debug_assert!(transfer == Transfer::DecodePq);
            (hdr.decode_pq(s, rgb), weight, None)
        } else if srgb_view {
            (clamped(s, rgb), weight, None)
        } else {
            let encoded = clamped(s, rgb);
            (srgb.decode(s, encoded), weight, None)
        };
        let linear = s.val(op::VECTOR_TIMES_SCALAR, vec3, &[linear, cover]);
        Totals {
            linear,
            cover,
            alpha: alpha_weight,
            weight,
            excess,
        }
    };
    let add = |s: &mut Spirv, a: Totals, b: Totals| Totals {
        linear: s.val(op::F_ADD, vec3, &[a.linear, b.linear]),
        cover: s.val(op::F_ADD, float, &[a.cover, b.cover]),
        alpha: s.val(op::F_ADD, float, &[a.alpha, b.alpha]),
        weight: s.val(op::F_ADD, float, &[a.weight, b.weight]),
        excess: a
            .excess
            .zip(b.excess)
            .map(|(x, y)| s.val(op::F_ADD, vec3, &[x, y])),
    };
    let totals = if let Filter::Area(taps) = filter {
        let mut sum: Option<Totals> = None;
        let offsets = &steps[..taps as usize];
        for &dy in offsets {
            let y = s.val(op::I_ADD, int, &[from_y, dy]);
            let height = overlap(&mut s, y, low_y, high_y);
            for &dx in offsets {
                let x = s.val(op::I_ADD, int, &[from_x, dx]);
                let one = tap(&mut s, x, y, height);
                sum = Some(match sum {
                    Some(before) => add(&mut s, before, one),
                    None => one,
                });
            }
        }
        sum.expect("at least one tap")
    } else {
        let ([row, column], [sum_linear, sum_cover, sum_alpha, sum_weight], sum_excess) =
            locals.expect("declared for the loop");
        let high_ceil = s.val(op::EXT_INST, vec2, &[glsl, spv::CEIL, high]);
        let past = s.val(op::CONVERT_F_TO_S, ivec2, &[high_ceil]);
        let to = s.val(op::I_SUB, ivec2, &[past, ione2]);
        let [to_x, to_y] = [0, 1].map(|k| s.val(op::COMPOSITE_EXTRACT, int, &[to, k]));
        s.op(op::STORE, &[row, from_y]);
        for (sum, zero) in [
            (sum_linear, zero3),
            (sum_cover, f0),
            (sum_alpha, f0),
            (sum_weight, f0),
            (sum_excess, zero3),
        ] {
            s.op(op::STORE, &[sum, zero]);
        }
        let [row_head, row_test, row_body, row_next, row_done] = [(); 5].map(|_| s.id());
        let [
            column_head,
            column_test,
            column_body,
            column_next,
            column_done,
        ] = [(); 5].map(|_| s.id());
        s.op(op::BRANCH, &[row_head]);
        s.op(op::LABEL, &[row_head]);
        s.op(op::LOOP_MERGE, &[row_done, row_next, 0]);
        s.op(op::BRANCH, &[row_test]);
        s.op(op::LABEL, &[row_test]);
        let y = s.val(op::LOAD, int, &[row]);
        let more_rows = s.val(op::S_LESS_THAN_EQUAL, boolean, &[y, to_y]);
        s.op(op::BRANCH_CONDITIONAL, &[more_rows, row_body, row_done]);
        s.op(op::LABEL, &[row_body]);
        let height = overlap(&mut s, y, low_y, high_y);
        s.op(op::STORE, &[column, from_x]);
        s.op(op::BRANCH, &[column_head]);
        s.op(op::LABEL, &[column_head]);
        s.op(op::LOOP_MERGE, &[column_done, column_next, 0]);
        s.op(op::BRANCH, &[column_test]);
        s.op(op::LABEL, &[column_test]);
        let x = s.val(op::LOAD, int, &[column]);
        let more_columns = s.val(op::S_LESS_THAN_EQUAL, boolean, &[x, to_x]);
        s.op(
            op::BRANCH_CONDITIONAL,
            &[more_columns, column_body, column_done],
        );
        s.op(op::LABEL, &[column_body]);
        let one = tap(&mut s, x, y, height);
        let mut store_sum = |sum: u32, ty: u32, add: u32| {
            let before = s.val(op::LOAD, ty, &[sum]);
            let after = s.val(op::F_ADD, ty, &[before, add]);
            s.op(op::STORE, &[sum, after]);
        };
        store_sum(sum_linear, vec3, one.linear);
        store_sum(sum_cover, float, one.cover);
        store_sum(sum_alpha, float, one.alpha);
        store_sum(sum_weight, float, one.weight);
        if let Some(excess) = one.excess {
            store_sum(sum_excess, vec3, excess);
        }
        s.op(op::BRANCH, &[column_next]);
        s.op(op::LABEL, &[column_next]);
        let next_x = s.val(op::I_ADD, int, &[x, i1]);
        s.op(op::STORE, &[column, next_x]);
        s.op(op::BRANCH, &[column_head]);
        s.op(op::LABEL, &[column_done]);
        s.op(op::BRANCH, &[row_next]);
        s.op(op::LABEL, &[row_next]);
        let next_y = s.val(op::I_ADD, int, &[y, i1]);
        s.op(op::STORE, &[row, next_y]);
        s.op(op::BRANCH, &[row_head]);
        s.op(op::LABEL, &[row_done]);
        Totals {
            linear: s.val(op::LOAD, vec3, &[sum_linear]),
            cover: s.val(op::LOAD, float, &[sum_cover]),
            alpha: s.val(op::LOAD, float, &[sum_alpha]),
            weight: s.val(op::LOAD, float, &[sum_weight]),
            excess: premultiplied.then(|| s.val(op::LOAD, vec3, &[sum_excess])),
        }
    };
    let reciprocal = |s: &mut Spirv, v: u32| {
        let positive = s.val(op::F_ORD_GREATER_THAN, boolean, &[v, f0]);
        let inverse = s.val(op::F_DIV, float, &[f1, v]);
        s.val(op::SELECT, float, &[positive, inverse, f0])
    };
    let per_cover = reciprocal(&mut s, totals.cover);
    let per_weight = reciprocal(&mut s, totals.weight);
    let mean_linear = s.val(op::VECTOR_TIMES_SCALAR, vec3, &[totals.linear, per_cover]);
    let mean_alpha = s.val(op::F_MUL, float, &[totals.alpha, per_weight]);
    let mean = if transfer == Transfer::Sdr {
        srgb.encode(&mut s, mean_linear)
    } else {
        mean_linear
    };
    let shown = match totals.excess {
        Some(excess) => {
            let mean_excess = s.val(op::VECTOR_TIMES_SCALAR, vec3, &[excess, per_weight]);
            let scaled = s.val(op::VECTOR_TIMES_SCALAR, vec3, &[mean, mean_alpha]);
            s.val(op::F_ADD, vec3, &[scaled, mean_excess])
        }
        None => mean,
    };
    let out = s.val(op::COMPOSITE_CONSTRUCT, vec4, &[shown, mean_alpha]);
    let out = keyed(&mut s, out);
    s.op(op::STORE, &[color, out]);
    s.op(op::RETURN, &[]);
    s.op(op::FUNCTION_END, &[]);
    s.finish()
}

#[cfg(test)]
#[path = "compose_tests.rs"]
mod tests;
