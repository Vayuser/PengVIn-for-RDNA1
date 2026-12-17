use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use pengvin_probe::Mutex;

use pengvin_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};

use super::VkError;
use super::context::{VkBufferAlloc, VkContext};
use super::ffi::*;
use super::image::NativeImage;

const COORD_BITS: usize = 14;
const FLIPS_WORDS: usize = 3 * COORD_BITS;

#[derive(Debug, Clone)]
pub enum RetileParams {
    Linear {
        row_pitch: u32,
        slice_pitch: u64,
    },
    Swizzled {
        swizzle: Swizzle,
        pipes: Pipes,
        pipe_bank_xor: u32,
    },
    Layout(Box<Layout>),
}

impl RetileParams {
    pub fn from_layout(layout: Layout) -> Self {
        Self::Layout(Box::new(layout))
    }
    pub fn swizzled(swizzle: Swizzle) -> Self {
        Self::Swizzled {
            swizzle,
            pipes: Pipes::SERIES_X,
            pipe_bank_xor: 0,
        }
    }

    pub fn swizzled_with_xor(swizzle: Swizzle, pipes: Pipes, pipe_bank_xor: u32) -> Self {
        Self::Swizzled {
            swizzle,
            pipes,
            pipe_bank_xor,
        }
    }

    pub fn linear(row_pitch: u32, slice_pitch: u64) -> Self {
        Self::Linear {
            row_pitch,
            slice_pitch,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct RetilePushConstants {
    src_va: u64,       // offset 0
    slice_size: u64,   // offset 8
    mip_offset: u64,   // offset 16
    flips_va: u64,     // offset 24
    width: u32,        // offset 32
    height: u32,       // offset 36
    depth: u32,        // offset 40
    base_z: u32,       // offset 44
    pitch: u32,        // offset 48 (bytes if linear, blocks_per_row if tiled)
    block_log2: u32,   // offset 52
    block_w_log2: u32, // offset 56
    block_h_log2: u32, // offset 60
    block_d_log2: u32, // offset 64
    tail_x: u32,       // offset 68
    tail_y: u32,       // offset 72
    xor_base: u32,     // offset 76
    flags: u32,        // offset 80 (bit 0 = is_linear, bit 1 = is_thick)
    dst_base_z: u32,   // offset 84 (base array layer in dst view for D1Array / D2Array)
}

const _: () = assert!(size_of::<RetilePushConstants>() == 88);

const FLAG_LINEAR: u32 = 1 << 0;
const FLAG_THICK: u32 = 1 << 1;

/// Maximum 2D single-layer mips batched into a single GPU retile dispatch (`120 B <= 128 B`
/// universal Vulkan push-constant minimum).
pub const MULTI_MAX_MIPS: usize = 6;

const MULTI_MAX_WGS: u32 = 65_535;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RetileMultiMip {
    mip_offset: u32,   // byte offset from src_va
    width_height: u32, // width (low 16) | (height << 16)
    pitch_tail: u32,   // pitch (low 16) | (tail_x << 16) | (tail_y << 24)
    wg_end: u32,       // cumulative 8x8 workgroup count after this mip
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct RetileMultiPushConstants {
    src_va: u64,       // offset 0
    flips_va: u64,     // offset 8
    xor_base: u32,     // offset 16
    packed_meta: u32,  // offset 20: block_log2 | (block_w_log2 << 8) | (block_h_log2 << 16) | (flags << 24)
    mips: [RetileMultiMip; MULTI_MAX_MIPS], // offset 24..120
}

const _: () = assert!(size_of::<RetileMultiPushConstants>() == 120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RetileDim {
    D1,
    D2,
    D3,
    D1Array,
    D2Array,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElementSize {
    B1,
    B2,
    B4,
    B8,
    B16,
}

impl ElementSize {
    pub fn from_bytes(bytes: u32) -> Option<Self> {
        Some(match bytes {
            1 => Self::B1,
            2 => Self::B2,
            4 => Self::B4,
            8 => Self::B8,
            16 => Self::B16,
            _ => return None,
        })
    }

    pub const fn bytes(self) -> u32 {
        match self {
            Self::B1 => 1,
            Self::B2 => 2,
            Self::B4 => 4,
            Self::B8 => 8,
            Self::B16 => 16,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FlipsKey {
    swizzle: u32,
    thick: bool,
    element_bytes: u32,
    pipes_log2: u32,
    packers_log2: u32,
}

pub struct GpuRetiler {
    ctx: &'static VkContext,
    set_layout: VkDescriptorSetLayout,
    pipeline_layout: VkPipelineLayout,
    multi_set_layout: VkDescriptorSetLayout,
    multi_pipeline_layout: VkPipelineLayout,
    fast_pipelines: [AtomicU64; 25],
    fast_multi_pipelines: [AtomicU64; 5],
    pipelines: Mutex<HashMap<(RetileDim, ElementSize), VkPipeline>>,
    multi_pipelines: Mutex<HashMap<ElementSize, VkPipeline>>,
    flips_ready: [AtomicU64; 2 * 2 * 28 * 5],
    flips_cache: Mutex<HashMap<FlipsKey, VkBufferAlloc>>,
}

fn elem_slot(elem: ElementSize) -> usize {
    match elem {
        ElementSize::B1 => 0,
        ElementSize::B2 => 1,
        ElementSize::B4 => 2,
        ElementSize::B8 => 3,
        ElementSize::B16 => 4,
    }
}

fn pipeline_slot(dim: RetileDim, elem: ElementSize) -> usize {
    let d = match dim {
        RetileDim::D1 => 0,
        RetileDim::D2 => 1,
        RetileDim::D3 => 2,
        RetileDim::D1Array => 3,
        RetileDim::D2Array => 4,
    };
    d * 5 + elem_slot(elem)
}

// SAFETY: Pipeline and flips caches are guarded by Mutexes; Vulkan layout handles are immutable.
unsafe impl Send for GpuRetiler {}
unsafe impl Sync for GpuRetiler {}

impl GpuRetiler {
    pub fn new(ctx: &'static VkContext) -> Result<Self, VkError> {
        if !ctx.extensions.push_descriptor || ctx.dev.cmd_push_descriptor_set_khr.is_none() {
            return Err(VkError::Unsupported(
                "GpuRetiler requires VK_KHR_push_descriptor".into(),
            ));
        }

        let binding = VkDescriptorSetLayoutBinding {
            binding: 0,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            descriptorCount: 1,
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            pImmutableSamplers: std::ptr::null(),
        };
        let dsl_info = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
            bindingCount: 1,
            pBindings: &binding,
        };
        let mut set_layout = VK_NULL_HANDLE;
        VkError::check("vkCreateDescriptorSetLayout(GpuRetiler)", unsafe {
            (ctx.dev.create_descriptor_set_layout)(
                ctx.device,
                &dsl_info,
                std::ptr::null(),
                &mut set_layout,
            )
        })?;

        let pc_range = VkPushConstantRange {
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            offset: 0,
            size: size_of::<RetilePushConstants>() as u32,
        };
        let pl_info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &set_layout,
            pushConstantRangeCount: 1,
            pPushConstantRanges: &pc_range,
        };
        let mut pipeline_layout = VK_NULL_HANDLE;
        let res = unsafe {
            (ctx.dev.create_pipeline_layout)(
                ctx.device,
                &pl_info,
                std::ptr::null(),
                &mut pipeline_layout,
            )
        };
        if res != VK_SUCCESS {
            unsafe {
                (ctx.dev.destroy_descriptor_set_layout)(ctx.device, set_layout, std::ptr::null());
            }
            return Err(VkError::Vulkan("vkCreatePipelineLayout(GpuRetiler)", res));
        }

        let multi_binding = VkDescriptorSetLayoutBinding {
            binding: 0,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            descriptorCount: MULTI_MAX_MIPS as u32,
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            pImmutableSamplers: std::ptr::null(),
        };
        let multi_dsl_info = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
            bindingCount: 1,
            pBindings: &multi_binding,
        };
        let mut multi_set_layout = VK_NULL_HANDLE;
        let res = unsafe {
            (ctx.dev.create_descriptor_set_layout)(
                ctx.device,
                &multi_dsl_info,
                std::ptr::null(),
                &mut multi_set_layout,
            )
        };
        if res != VK_SUCCESS {
            unsafe {
                (ctx.dev.destroy_pipeline_layout)(ctx.device, pipeline_layout, std::ptr::null());
                (ctx.dev.destroy_descriptor_set_layout)(ctx.device, set_layout, std::ptr::null());
            }
            return Err(VkError::Vulkan("vkCreateDescriptorSetLayout(GpuRetilerMulti)", res));
        }

        let multi_pc_range = VkPushConstantRange {
            stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
            offset: 0,
            size: size_of::<RetileMultiPushConstants>() as u32,
        };
        let multi_pl_info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &multi_set_layout,
            pushConstantRangeCount: 1,
            pPushConstantRanges: &multi_pc_range,
        };
        let mut multi_pipeline_layout = VK_NULL_HANDLE;
        let res = unsafe {
            (ctx.dev.create_pipeline_layout)(
                ctx.device,
                &multi_pl_info,
                std::ptr::null(),
                &mut multi_pipeline_layout,
            )
        };
        if res != VK_SUCCESS {
            unsafe {
                (ctx.dev.destroy_descriptor_set_layout)(ctx.device, multi_set_layout, std::ptr::null());
                (ctx.dev.destroy_pipeline_layout)(ctx.device, pipeline_layout, std::ptr::null());
                (ctx.dev.destroy_descriptor_set_layout)(ctx.device, set_layout, std::ptr::null());
            }
            return Err(VkError::Vulkan("vkCreatePipelineLayout(GpuRetilerMulti)", res));
        }

        Ok(Self {
            ctx,
            set_layout,
            pipeline_layout,
            multi_set_layout,
            multi_pipeline_layout,
            fast_pipelines: [const { AtomicU64::new(VK_NULL_HANDLE) }; 25],
            fast_multi_pipelines: [const { AtomicU64::new(VK_NULL_HANDLE) }; 5],
            pipelines: Mutex::new(HashMap::new()),
            multi_pipelines: Mutex::new(HashMap::new()),
            flips_ready: [const { AtomicU64::new(0) }; 2 * 2 * 28 * 5],
            flips_cache: Mutex::new(HashMap::new()),
        })
    }

    fn get_or_create_multi_pipeline(&self, elem: ElementSize) -> Result<VkPipeline, VkError> {
        let slot = elem_slot(elem);
        let cached = self.fast_multi_pipelines[slot].load(Ordering::Acquire);
        if cached != VK_NULL_HANDLE {
            return Ok(cached);
        }
        {
            let map = self.multi_pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&pipe) = map.get(&elem) {
                self.fast_multi_pipelines[slot].store(pipe, Ordering::Release);
                return Ok(pipe);
            }
        }

        let spirv = generate_retile_multi_2d_spirv(elem);
        let sm_info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: spirv.len() * 4,
            pCode: spirv.as_ptr(),
        };
        let mut module = VK_NULL_HANDLE;
        VkError::check("vkCreateShaderModule(GpuRetilerMulti)", unsafe {
            (self.ctx.dev.create_shader_module)(
                self.ctx.device,
                &sm_info,
                std::ptr::null(),
                &mut module,
            )
        })?;

        let cp_info = VkComputePipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            stage: VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_COMPUTE_BIT,
                module,
                pName: c"main".as_ptr(),
                pSpecializationInfo: std::ptr::null(),
            },
            layout: self.multi_pipeline_layout,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };

        let mut pipeline = VK_NULL_HANDLE;
        let res = unsafe {
            (self.ctx.dev.create_compute_pipelines)(
                self.ctx.device,
                self.ctx.pipeline_cache(),
                1,
                &cp_info,
                std::ptr::null(),
                &mut pipeline,
            )
        };
        unsafe {
            (self.ctx.dev.destroy_shader_module)(self.ctx.device, module, std::ptr::null());
        }
        VkError::check("vkCreateComputePipelines(GpuRetilerMulti)", res)?;

        let mut map = self.multi_pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = map.get(&elem) {
            self.fast_multi_pipelines[slot].store(existing, Ordering::Release);
            drop(map);
            unsafe { (self.ctx.dev.destroy_pipeline)(self.ctx.device, pipeline, std::ptr::null()) };
            return Ok(existing);
        }
        super::probe::ours("textures retiled, several levels", false, pipeline, true);
        map.insert(elem, pipeline);
        self.fast_multi_pipelines[slot].store(pipeline, Ordering::Release);
        Ok(pipeline)
    }

    fn get_or_create_pipeline(
        &self,
        dim: RetileDim,
        elem: ElementSize,
    ) -> Result<VkPipeline, VkError> {
        let slot = pipeline_slot(dim, elem);
        let cached = self.fast_pipelines[slot].load(Ordering::Acquire);
        if cached != VK_NULL_HANDLE {
            return Ok(cached);
        }
        let key = (dim, elem);
        {
            let map = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&pipe) = map.get(&key) {
                self.fast_pipelines[slot].store(pipe, Ordering::Release);
                return Ok(pipe);
            }
        }

        let spirv = generate_retile_spirv(dim, elem);
        let sm_info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: spirv.len() * 4,
            pCode: spirv.as_ptr(),
        };
        let mut module = VK_NULL_HANDLE;
        VkError::check("vkCreateShaderModule(GpuRetiler)", unsafe {
            (self.ctx.dev.create_shader_module)(
                self.ctx.device,
                &sm_info,
                std::ptr::null(),
                &mut module,
            )
        })?;

        let cp_info = VkComputePipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            stage: VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_COMPUTE_BIT,
                module,
                pName: c"main".as_ptr(),
                pSpecializationInfo: std::ptr::null(),
            },
            layout: self.pipeline_layout,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };

        let mut pipeline = VK_NULL_HANDLE;
        let res = unsafe {
            (self.ctx.dev.create_compute_pipelines)(
                self.ctx.device,
                self.ctx.pipeline_cache(),
                1,
                &cp_info,
                std::ptr::null(),
                &mut pipeline,
            )
        };
        unsafe {
            (self.ctx.dev.destroy_shader_module)(self.ctx.device, module, std::ptr::null());
        }
        VkError::check("vkCreateComputePipelines(GpuRetiler)", res)?;

        let mut map = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = map.get(&key) {
            self.fast_pipelines[slot].store(existing, Ordering::Release);
            drop(map);
            unsafe { (self.ctx.dev.destroy_pipeline)(self.ctx.device, pipeline, std::ptr::null()) };
            return Ok(existing);
        }
        super::probe::ours("a texture retiled", false, pipeline, true);
        map.insert(key, pipeline);
        self.fast_pipelines[slot].store(pipeline, Ordering::Release);
        Ok(pipeline)
    }

    fn get_or_upload_flips(
        &self,
        swizzle: Swizzle,
        thick: bool,
        element_bytes: u32,
        pipes: Pipes,
    ) -> Result<u64, VkError> {
        let family = match pipes {
            Pipes::SERIES_X => Some(0),
            Pipes::SERIES_S => Some(1),
            _ => None,
        };
        let fast = match (family, ElementSize::from_bytes(element_bytes)) {
            (Some(family), Some(elem)) if swizzle.0 < 28 => {
                let kind = 2 * family + usize::from(thick);
                Some(&self.flips_ready[(kind * 28 + swizzle.0 as usize) * 5 + elem_slot(elem)])
            }
            _ => None,
        };
        if let Some(slot) = fast {
            let va = slot.load(Ordering::Acquire);
            if va != 0 {
                return Ok(va);
            }
        }
        let key = FlipsKey {
            swizzle: swizzle.0,
            thick,
            element_bytes,
            pipes_log2: pipes.pipes_log2,
            packers_log2: pipes.packers_log2,
        };
        {
            let map = self.flips_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(buf) = map.get(&key) {
                return Ok(buf.device_address);
            }
        }

        let table = extract_flips_table(swizzle, thick, element_bytes, pipes)?;
        let table = split_flips(&table);
        let bytes = size_of_val(&table) as u64;
        let buf = self.ctx.create_buffer(
            bytes,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
        )?;
        unsafe {
            std::ptr::copy_nonoverlapping(
                table.as_ptr().cast::<u8>(),
                buf.mapped,
                size_of_val(&table),
            );
        }
        let va = buf.device_address;

        let mut map = self.flips_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key) {
            let existing_va = existing.device_address;
            drop(map);
            self.ctx.destroy_buffer_alloc(buf);
            return Ok(existing_va);
        }
        map.insert(key, buf);
        if let Some(slot) = fast {
            slot.store(va, Ordering::Release);
        }
        Ok(va)
    }

    /// Precondition: `dst` subresource `(mip, base_layer..base_layer+layer_count)` must be
    /// in `VK_IMAGE_LAYOUT_GENERAL`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_retile(
        &self,
        cmd: VkCommandBuffer,
        src_va: u64,
        dst: &NativeImage,
        mip: u32,
        base_layer: u32,
        layer_count: u32,
        pitch_or_swizzle: RetileParams,
    ) -> Result<(), VkError> {
        self.record_retile_into(cmd, src_va, dst, mip, base_layer, mip, base_layer, layer_count, pitch_or_swizzle)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_retile_layout(
        &self,
        cmd: VkCommandBuffer,
        src_va: u64,
        dst: &NativeImage,
        dst_mip: u32,
        dst_layer: u32,
        mip: u32,
        base_layer: u32,
        layer_count: u32,
        layout: &Layout,
        flips_va: &mut Option<u64>,
        last_pipeline: &mut VkPipeline,
    ) -> Result<(), VkError> {
        if src_va == 0 {
            return Err(VkError::InvalidArgument("src_va must be non-zero".into()));
        }
        if layer_count == 0 {
            return Ok(());
        }
        let elem = ElementSize::from_bytes(dst.format_info.element_bytes).ok_or_else(|| {
            VkError::Unsupported(format!(
                "unsupported element size {} bytes for GPU retile",
                dst.format_info.element_bytes
            ))
        })?;
        let dim = match dst.desc.image_type {
            VK_IMAGE_TYPE_1D => {
                if dst.desc.array_layers > 1 {
                    RetileDim::D1Array
                } else {
                    RetileDim::D1
                }
            }
            VK_IMAGE_TYPE_3D => RetileDim::D3,
            _ => {
                if dst.desc.array_layers > 1 {
                    RetileDim::D2Array
                } else {
                    RetileDim::D2
                }
            }
        };
        let (_, _, mip_d) = dst.mip_element_extent(dst_mip);
        let base_pc = self.build_layout_pc_cached(src_va, layout, mip, base_layer, flips_va)?;
        self.record_dispatches(cmd, dst, dst_mip, dst_layer, base_layer, layer_count, dim, elem, mip_d, base_pc, last_pipeline)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_staged_retile_layout(
        &self,
        cmd: VkCommandBuffer,
        src_va: u64,
        dst: &NativeImage,
        dst_mip: u32,
        dst_layer: u32,
        mip: u32,
        base_layer: u32,
        layer_count: u32,
        layout: &Layout,
        flips_va: &mut Option<u64>,
        last_pipeline: &mut VkPipeline,
        init: &mut dyn FnMut(Arc<NativeImage>),
        barrier: &mut dyn FnMut(),
    ) -> Result<(), VkError> {
        let unsupported = || VkError::Unsupported(format!("no staging retile for DXGI format {}", dst.desc.dxgi_format));
        let format = staging_format(dst.format_info.element_bytes).ok_or_else(unsupported)?;
        let three_d = dst.desc.image_type == VK_IMAGE_TYPE_3D;
        let (width, height, depth) = dst.mip_element_extent(dst_mip);
        let layers = if three_d { 1 } else { layer_count };
        let staging = Arc::new(NativeImage::create(
            self.ctx,
            super::image::NativeImageDesc {
                dxgi_format: format,
                image_type: dst.desc.image_type,
                width,
                height,
                depth,
                mip_levels: 1,
                array_layers: layers,
                samples: 1,
                usage: VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                flags: 0,
                is_cube: false,
                exclusive: true,
            },
        )?);
        init(staging.clone());
        self.record_retile_layout(cmd, src_va, &staging, 0, 0, mip, base_layer, layer_count, layout, flips_va, last_pipeline)?;
        barrier();
        let subresource = |aspect_mask, mip_level, base_array_layer| VkImageSubresourceLayers {
            aspectMask: aspect_mask,
            mipLevel: mip_level,
            baseArrayLayer: base_array_layer,
            layerCount: layers,
        };
        let region = VkImageCopy2 {
            sType: VK_STRUCTURE_TYPE_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            srcSubresource: subresource(VK_IMAGE_ASPECT_COLOR_BIT, 0, 0),
            srcOffset: VkOffset3D::default(),
            dstSubresource: subresource(dst.format_info.aspect_mask(), dst_mip, if three_d { 0 } else { dst_layer }),
            dstOffset: VkOffset3D::default(),
            extent: VkExtent3D { width, height, depth },
        };
        let info = VkCopyImageInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_IMAGE_INFO_2,
            pNext: std::ptr::null(),
            srcImage: staging.image,
            srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
            dstImage: dst.image,
            dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
            regionCount: 1,
            pRegions: &region,
        };
        // SAFETY: both images live (`init` keeps the staging image) and in the general layout.
        unsafe { (self.ctx.dev.cmd_copy_image2)(cmd, &info) };
        Ok(())
    }

    fn multi_2d_mip_wgs(layout: &Layout, mip: u32) -> Option<u32> {
        let m = layout.mips.get(mip as usize)?;
        if m.width == 0 || m.height == 0 || m.width > u32::from(u16::MAX) || m.height > u32::from(u16::MAX) {
            return None;
        }
        if m.offset > u64::from(u32::MAX) {
            return None;
        }
        let pitch = if layout.desc.swizzle == Swizzle::LINEAR {
            m.pitch.checked_mul(layout.desc.element_bytes)?
        } else {
            m.pitch / layout.block[0].max(1)
        };
        if pitch > u32::from(u16::MAX) {
            return None;
        }
        if let Some(t) = m.tail
            && (t.x > u32::from(u8::MAX) || t.y > u32::from(u8::MAX))
        {
            return None;
        }
        let gx = m.width.div_ceil(8);
        let gy = m.height.div_ceil(8);
        let wgs = gx.checked_mul(gy)?;
        (wgs > 0 && wgs <= MULTI_MAX_WGS).then_some(wgs)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_retile_multi_2d(
        &self,
        cmd: VkCommandBuffer,
        src_va: u64,
        dst: &NativeImage,
        levels: &[(u32, u32)],
        layout: &Layout,
        flips_va: &mut Option<u64>,
        last_pipeline: &mut VkPipeline,
    ) -> Result<(), VkError> {
        if src_va == 0 {
            return Err(VkError::InvalidArgument("src_va must be non-zero".into()));
        }
        if levels.is_empty() || levels.len() > MULTI_MAX_MIPS {
            return Err(VkError::InvalidArgument(format!(
                "multi-mip batch length {} out of 1..={MULTI_MAX_MIPS}",
                levels.len()
            )));
        }
        let elem = ElementSize::from_bytes(dst.format_info.element_bytes).ok_or_else(|| {
            VkError::Unsupported(format!(
                "unsupported element size {} bytes for GPU retile",
                dst.format_info.element_bytes
            ))
        })?;
        let pipeline = self.get_or_create_multi_pipeline(elem)?;
        let push_desc = self
            .ctx
            .dev
            .cmd_push_descriptor_set_khr
            .ok_or_else(|| VkError::Unsupported("vkCmdPushDescriptorSetKHR missing".into()))?;

        let is_linear = layout.desc.swizzle == Swizzle::LINEAR;
        let (flips_addr, xor_base, packed_meta) = if is_linear {
            (0u64, 0u32, FLAG_LINEAR << 24)
        } else {
            let va = match *flips_va {
                Some(va) => va,
                None => {
                    let va = self.get_or_upload_flips(
                        layout.desc.swizzle,
                        layout.thick,
                        layout.desc.element_bytes,
                        layout.pipes,
                    )?;
                    *flips_va = Some(va);
                    va
                }
            };
            let block_log2 = layout.alignment.trailing_zeros();
            let xor_base = if layout.desc.swizzle.xor() {
                let p = layout.pipes.pipes_log2;
                let banks = block_log2.saturating_sub(8 + p + 2).min(4);
                let mask = ((1u32 << p) - 1) | (((1u32 << banks) - 1) << (p + 2));
                ((layout.pipe_bank_xor & mask) << 8) & ((1u32 << block_log2) - 1)
            } else {
                0
            };
            let packed_meta = (block_log2 & 0xFF)
                | ((layout.block[0].trailing_zeros() & 0xFF) << 8)
                | ((layout.block[1].trailing_zeros() & 0xFF) << 16);
            (va, xor_base, packed_meta)
        };

        let first_view = dst.storage_view_for_retile(levels[0].1)?;
        let mut img_infos = [VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: first_view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        }; MULTI_MAX_MIPS];
        let mut mip_entries = [RetileMultiMip::default(); MULTI_MAX_MIPS];
        let mut total_wgs = 0u32;
        for (slot, &(mip, dst_mip)) in levels.iter().enumerate() {
            if slot > 0 {
                img_infos[slot].imageView = dst.storage_view_for_retile(dst_mip)?;
            }
            let m = layout.mips.get(mip as usize).ok_or_else(|| {
                VkError::InvalidArgument(format!("mip {mip} out of range for layout"))
            })?;
            let pitch = if is_linear {
                m.pitch * layout.desc.element_bytes
            } else {
                m.pitch / layout.block[0]
            };
            let (tail_x, tail_y) = if is_linear {
                (0u32, 0u32)
            } else {
                m.tail.map_or((0, 0), |t| (t.x, t.y))
            };
            let wgs = m.width.div_ceil(8) * m.height.div_ceil(8);
            total_wgs += wgs;
            mip_entries[slot] = RetileMultiMip {
                mip_offset: m.offset as u32,
                width_height: (m.width & 0xFFFF) | ((m.height & 0xFFFF) << 16),
                pitch_tail: (pitch & 0xFFFF) | ((tail_x & 0xFF) << 16) | ((tail_y & 0xFF) << 24),
                wg_end: total_wgs,
            };
        }
        for entry in mip_entries.iter_mut().skip(levels.len()) {
            entry.wg_end = total_wgs;
        }

        if pipeline != *last_pipeline {
            unsafe {
                (self.ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
            }
            *last_pipeline = pipeline;
        }

        let write = VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: std::ptr::null(),
            dstSet: VK_NULL_HANDLE,
            dstBinding: 0,
            dstArrayElement: 0,
            descriptorCount: MULTI_MAX_MIPS as u32,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            pImageInfo: img_infos.as_ptr(),
            pBufferInfo: std::ptr::null(),
            pTexelBufferView: std::ptr::null(),
        };
        let pc = RetileMultiPushConstants {
            src_va,
            flips_va: flips_addr,
            xor_base,
            packed_meta,
            mips: mip_entries,
        };
        unsafe {
            push_desc(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, self.multi_pipeline_layout, 0, 1, &write);
            (self.ctx.dev.cmd_push_constants)(
                cmd,
                self.multi_pipeline_layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                size_of::<RetileMultiPushConstants>() as u32,
                (&raw const pc).cast(),
            );
            (self.ctx.dev.cmd_dispatch)(cmd, total_wgs, 1, 1);
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_retile_into(
        &self,
        cmd: VkCommandBuffer,
        src_va: u64,
        dst: &NativeImage,
        dst_mip: u32,
        dst_layer: u32,
        mip: u32,
        base_layer: u32,
        layer_count: u32,
        pitch_or_swizzle: RetileParams,
    ) -> Result<(), VkError> {
        if src_va == 0 {
            return Err(VkError::InvalidArgument("src_va must be non-zero".into()));
        }
        if layer_count == 0 {
            return Ok(());
        }
        let elem = ElementSize::from_bytes(dst.format_info.element_bytes).ok_or_else(|| {
            VkError::Unsupported(format!(
                "unsupported element size {} bytes for GPU retile",
                dst.format_info.element_bytes
            ))
        })?;
        let dim = match dst.desc.image_type {
            VK_IMAGE_TYPE_1D => {
                if dst.desc.array_layers > 1 {
                    RetileDim::D1Array
                } else {
                    RetileDim::D1
                }
            }
            VK_IMAGE_TYPE_3D => RetileDim::D3,
            _ => {
                if dst.desc.array_layers > 1 {
                    RetileDim::D2Array
                } else {
                    RetileDim::D2
                }
            }
        };
        let (mip_w, mip_h, mip_d) = dst.mip_element_extent(dst_mip);

        let base_pc = match pitch_or_swizzle {
            RetileParams::Linear {
                row_pitch,
                slice_pitch,
            } => RetilePushConstants {
                src_va,
                slice_size: slice_pitch,
                mip_offset: 0,
                flips_va: 0,
                width: mip_w,
                height: mip_h,
                depth: if dim == RetileDim::D3 { mip_d } else { 1 },
                base_z: base_layer,
                pitch: row_pitch,
                block_log2: 0,
                block_w_log2: 0,
                block_h_log2: 0,
                block_d_log2: 0,
                tail_x: 0,
                tail_y: 0,
                xor_base: 0,
                flags: FLAG_LINEAR,
                dst_base_z: 0,
            },
            RetileParams::Swizzled {
                swizzle,
                pipes,
                pipe_bank_xor,
            } => {
                let vf_dim = match dim {
                    RetileDim::D1 | RetileDim::D1Array => Dimension::Tex1d,
                    RetileDim::D2 | RetileDim::D2Array => Dimension::Tex2d,
                    RetileDim::D3 => Dimension::Tex3d,
                };
                let desc = Desc {
                    dimension: vf_dim,
                    width: dst.desc.width,
                    height: if matches!(dim, RetileDim::D1 | RetileDim::D1Array) {
                        1
                    } else {
                        dst.desc.height
                    },
                    depth: if dim == RetileDim::D3 {
                        dst.desc.depth
                    } else {
                        dst.desc.array_layers
                    },
                    mips: dst.desc.mip_levels,
                    element_bytes: dst.format_info.element_bytes,
                    block: dst.format_info.block_dim,
                    samples: dst.desc.samples.max(1),
                    swizzle,
                };
                let layout = Layout::for_gpu(&desc, pipes, pipe_bank_xor).map_err(|e| {
                    VkError::InvalidArgument(format!("pengvin-formats layout failed: {e:?}"))
                })?;
                self.build_layout_pc_cached(src_va, &layout, mip, base_layer, &mut None)?
            }
            RetileParams::Layout(layout) => {
                self.build_layout_pc_cached(src_va, &layout, mip, base_layer, &mut None)?
            }
        };

        let mut last = VK_NULL_HANDLE;
        self.record_dispatches(cmd, dst, dst_mip, dst_layer, base_layer, layer_count, dim, elem, mip_d, base_pc, &mut last)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_dispatches(
        &self,
        cmd: VkCommandBuffer,
        dst: &NativeImage,
        dst_mip: u32,
        dst_layer: u32,
        base_layer: u32,
        layer_count: u32,
        dim: RetileDim,
        elem: ElementSize,
        mip_d: u32,
        base_pc: RetilePushConstants,
        last_pipeline: &mut VkPipeline,
    ) -> Result<(), VkError> {
        // One layer per view: NVIDIA 620.73.04 reports `blockTexelViewCompatibleMultipleLayers` yet writes to layers past the first land in layer 0's other levels.
        if views_per_layer(dst) {
            let single = if dim == RetileDim::D1Array { RetileDim::D1 } else { RetileDim::D2 };
            for i in 0..layer_count {
                let view = dst.storage_view(dst_mip, dst_layer + i)?;
                self.record_dispatch(cmd, view, 0, base_layer + i, 1, single, elem, mip_d, base_pc, last_pipeline)?;
            }
            return Ok(());
        }
        let view = dst.storage_view_for_retile(dst_mip)?;
        self.record_dispatch(cmd, view, dst_layer, base_layer, layer_count, dim, elem, mip_d, base_pc, last_pipeline)
    }

    #[allow(clippy::too_many_arguments)]
    fn record_dispatch(
        &self,
        cmd: VkCommandBuffer,
        view: VkImageView,
        dst_layer: u32,
        base_layer: u32,
        layer_count: u32,
        dim: RetileDim,
        elem: ElementSize,
        mip_d: u32,
        base_pc: RetilePushConstants,
        last_pipeline: &mut VkPipeline,
    ) -> Result<(), VkError> {
        let push_desc = self
            .ctx
            .dev
            .cmd_push_descriptor_set_khr
            .ok_or_else(|| VkError::Unsupported("vkCmdPushDescriptorSetKHR missing".into()))?;
        let pipeline = self.get_or_create_pipeline(dim, elem)?;
        if pipeline != *last_pipeline {
            unsafe {
                (self.ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
            }
            *last_pipeline = pipeline;
        }

        let img_info = VkDescriptorImageInfo {
            sampler: VK_NULL_HANDLE,
            imageView: view,
            imageLayout: VK_IMAGE_LAYOUT_GENERAL,
        };
        let write = VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            pNext: std::ptr::null(),
            dstSet: VK_NULL_HANDLE,
            dstBinding: 0,
            dstArrayElement: 0,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            pImageInfo: &img_info,
            pBufferInfo: std::ptr::null(),
            pTexelBufferView: std::ptr::null(),
        };
        let mut pc = base_pc;
        let (gx, gy, gz) = match dim {
            RetileDim::D3 => {
                pc.base_z = 0;
                pc.depth = mip_d;
                pc.dst_base_z = 0;
                (pc.width.div_ceil(8), pc.height.div_ceil(8), pc.depth)
            }
            RetileDim::D1Array => {
                pc.base_z = base_layer;
                pc.depth = layer_count;
                pc.dst_base_z = dst_layer;
                (pc.width.div_ceil(64), 1, layer_count)
            }
            RetileDim::D2Array => {
                pc.base_z = base_layer;
                pc.depth = layer_count;
                pc.dst_base_z = dst_layer;
                (pc.width.div_ceil(8), pc.height.div_ceil(8), layer_count)
            }
            RetileDim::D1 => {
                pc.base_z = base_layer;
                pc.depth = 1;
                pc.dst_base_z = 0;
                (pc.width.div_ceil(64), 1, 1)
            }
            RetileDim::D2 => {
                pc.base_z = base_layer;
                pc.depth = 1;
                pc.dst_base_z = 0;
                (pc.width.div_ceil(8), pc.height.div_ceil(8), 1)
            }
        };
        unsafe {
            push_desc(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, self.pipeline_layout, 0, 1, &write);
            (self.ctx.dev.cmd_push_constants)(
                cmd,
                self.pipeline_layout,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                size_of::<RetilePushConstants>() as u32,
                (&raw const pc).cast(),
            );
            (self.ctx.dev.cmd_dispatch)(cmd, gx, gy, gz);
        }

        Ok(())
    }

    fn build_layout_pc_cached(
        &self,
        src_va: u64,
        layout: &Layout,
        mip: u32,
        base_layer: u32,
        cached_flips: &mut Option<u64>,
    ) -> Result<RetilePushConstants, VkError> {
        let m = layout.mips.get(mip as usize).ok_or_else(|| {
            VkError::InvalidArgument(format!("mip {mip} out of range for layout"))
        })?;

        if layout.desc.swizzle == Swizzle::LINEAR {
            return Ok(RetilePushConstants {
                src_va,
                slice_size: layout.slice_size,
                mip_offset: m.offset,
                flips_va: 0,
                width: m.width,
                height: m.height,
                depth: m.depth,
                base_z: base_layer,
                pitch: m.pitch * layout.desc.element_bytes,
                block_log2: 0,
                block_w_log2: 0,
                block_h_log2: 0,
                block_d_log2: 0,
                tail_x: 0,
                tail_y: 0,
                xor_base: 0,
                flags: FLAG_LINEAR,
                dst_base_z: 0,
            });
        }

        let flips_va = match *cached_flips {
            Some(va) => va,
            None => {
                let va = self.get_or_upload_flips(
                    layout.desc.swizzle,
                    layout.thick,
                    layout.desc.element_bytes,
                    layout.pipes,
                )?;
                *cached_flips = Some(va);
                va
            }
        };
        let block_log2 = layout.alignment.trailing_zeros();
        let xor_base = if layout.desc.swizzle.xor() {
            let p = layout.pipes.pipes_log2;
            let banks = block_log2.saturating_sub(8 + p + 2).min(4);
            let mask = ((1u32 << p) - 1) | (((1u32 << banks) - 1) << (p + 2));
            ((layout.pipe_bank_xor & mask) << 8) & ((1u32 << block_log2) - 1)
        } else {
            0
        };
        let (tail_x, tail_y) = m.tail.map_or((0, 0), |t| (t.x, t.y));
        let blocks_per_row = m.pitch / layout.block[0];

        Ok(RetilePushConstants {
            src_va,
            slice_size: layout.slice_size,
            mip_offset: m.offset,
            flips_va,
            width: m.width,
            height: m.height,
            depth: m.depth,
            base_z: base_layer,
            pitch: blocks_per_row,
            block_log2,
            block_w_log2: layout.block[0].trailing_zeros(),
            block_h_log2: layout.block[1].trailing_zeros(),
            block_d_log2: layout.block[2].trailing_zeros(),
            tail_x,
            tail_y,
            xor_base,
            flags: if layout.thick { FLAG_THICK } else { 0 },
            dst_base_z: 0,
        })
    }
}

impl Drop for GpuRetiler {
    fn drop(&mut self) {
        let dev = &self.ctx.dev;
        let device = self.ctx.device;
        let mut pipes = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        for (_, p) in pipes.drain() {
            if p != VK_NULL_HANDLE {
                unsafe { (dev.destroy_pipeline)(device, p, std::ptr::null()) };
            }
        }
        drop(pipes);

        let mut multi_pipes = self.multi_pipelines.lock().unwrap_or_else(|e| e.into_inner());
        for (_, p) in multi_pipes.drain() {
            if p != VK_NULL_HANDLE {
                unsafe { (dev.destroy_pipeline)(device, p, std::ptr::null()) };
            }
        }
        drop(multi_pipes);

        let mut flips = self.flips_cache.lock().unwrap_or_else(|e| e.into_inner());
        for (_, buf) in flips.drain() {
            self.ctx.destroy_buffer_alloc(buf);
        }
        drop(flips);

        if self.multi_pipeline_layout != VK_NULL_HANDLE {
            unsafe {
                (dev.destroy_pipeline_layout)(device, self.multi_pipeline_layout, std::ptr::null())
            };
        }
        if self.multi_set_layout != VK_NULL_HANDLE {
            unsafe {
                (dev.destroy_descriptor_set_layout)(device, self.multi_set_layout, std::ptr::null())
            };
        }
        if self.pipeline_layout != VK_NULL_HANDLE {
            unsafe {
                (dev.destroy_pipeline_layout)(device, self.pipeline_layout, std::ptr::null())
            };
        }
        if self.set_layout != VK_NULL_HANDLE {
            unsafe {
                (dev.destroy_descriptor_set_layout)(device, self.set_layout, std::ptr::null())
            };
        }
    }
}

pub fn extract_flips_table(
    swizzle: Swizzle,
    thick: bool,
    element_bytes: u32,
    pipes: Pipes,
) -> Result<[u32; FLIPS_WORDS], VkError> {
    let probe = Desc {
        dimension: if thick {
            Dimension::Tex3d
        } else {
            Dimension::Tex2d
        },
        width: 1 << COORD_BITS,
        height: 1 << COORD_BITS,
        depth: 1 << COORD_BITS,
        mips: 1,
        element_bytes,
        block: 1,
        samples: 1,
        swizzle,
    };
    let layout = Layout::for_gpu(&probe, pipes, 0).map_err(|e| {
        VkError::Unsupported(format!(
            "cannot extract GFX10 flips for swizzle={swizzle:?} thick={thick} bpe={element_bytes}: {e:?}"
        ))
    })?;
    let block_mask = layout.alignment - 1;
    let base0 = layout
        .offset(0, 0, 0, 0)
        .map_err(|e| VkError::Unsupported(format!("swizzle probe offset failed: {e:?}")))?;
    let mut table = [0u32; FLIPS_WORDS];
    for bit in 0..COORD_BITS {
        let c = 1u32 << bit;
        let ox = layout.offset(0, c, 0, 0).map_err(|e| {
            VkError::Unsupported(format!("swizzle probe x bit {bit} failed: {e:?}"))
        })?;
        let oy = layout.offset(0, 0, c, 0).map_err(|e| {
            VkError::Unsupported(format!("swizzle probe y bit {bit} failed: {e:?}"))
        })?;
        let oz = layout.offset(0, 0, 0, c).map_err(|e| {
            VkError::Unsupported(format!("swizzle probe z bit {bit} failed: {e:?}"))
        })?;
        let z_slice = if layout.thick {
            c / layout.block[2]
        } else {
            c
        };
        let oz_in_block = oz.wrapping_sub(u64::from(z_slice) * layout.slice_size);
        table[bit] = ((ox ^ base0) & block_mask) as u32;
        table[COORD_BITS + bit] = ((oy ^ base0) & block_mask) as u32;
        table[2 * COORD_BITS + bit] = ((oz_in_block ^ base0) & block_mask) as u32;
    }
    Ok(table)
}

pub(crate) struct MultiBatch {
    levels: [(u32, u32); MULTI_MAX_MIPS],
    len: usize,
}

impl MultiBatch {
    pub fn gather(layout: &Layout, levels: impl IntoIterator<Item = Option<(u32, u32)>>) -> Self {
        let mut batch = Self {
            levels: [(0, 0); MULTI_MAX_MIPS],
            len: 0,
        };
        let mut wgs = 0;
        for level in levels.into_iter().take(MULTI_MAX_MIPS) {
            let Some((mip, dst_mip)) = level else {
                break;
            };
            let Some(more) = GpuRetiler::multi_2d_mip_wgs(layout, mip) else {
                break;
            };
            if wgs + more > MULTI_MAX_WGS {
                break;
            }
            batch.levels[batch.len] = (mip, dst_mip);
            batch.len += 1;
            wgs += more;
        }
        batch
    }

    pub fn levels(&self) -> &[(u32, u32)] {
        &self.levels[..self.len]
    }
}

fn views_per_layer(dst: &NativeImage) -> bool {
    dst.format_info.is_compressed
        && dst.desc.image_type != VK_IMAGE_TYPE_3D
        && dst.desc.array_layers > 1
}

pub(crate) fn make_retile_views(
    dst: &NativeImage,
    mip: u32,
    layer: u32,
    count: u32,
) -> Result<(), VkError> {
    if views_per_layer(dst) {
        for layer in layer..layer + count {
            dst.storage_view(mip, layer)?;
        }
    } else {
        dst.storage_view_for_retile(mip)?;
    }
    Ok(())
}

pub fn writes_directly(image: &NativeImage) -> bool {
    image.effective_usage & VK_IMAGE_USAGE_STORAGE_BIT != 0
}

pub fn writes_staged(info: &super::image::FormatInfo) -> bool {
    !info.is_depth_stencil() && staging_format(info.element_bytes).is_some()
}

pub fn staging_format(element_bytes: u32) -> Option<u32> {
    Some(match element_bytes {
        1 => 62,
        2 => 57,
        4 => 42,
        8 => 17,
        16 => 3,
        _ => return None,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_transition_image(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    image: VkImage,
    aspect_mask: VkFlags,
    old_layout: VkImageLayout,
    new_layout: VkImageLayout,
    src_stage: VkFlags64,
    src_access: VkFlags64,
    dst_stage: VkFlags64,
    dst_access: VkFlags64,
) {
    let barrier = image_transition(
        image,
        aspect_mask,
        old_layout,
        new_layout,
        src_stage,
        src_access,
        dst_stage,
        dst_access,
    );
    cmd_image_barriers(ctx, cmd, &[barrier]);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn image_transition(
    image: VkImage,
    aspect_mask: VkFlags,
    old_layout: VkImageLayout,
    new_layout: VkImageLayout,
    src_stage: VkFlags64,
    src_access: VkFlags64,
    dst_stage: VkFlags64,
    dst_access: VkFlags64,
) -> VkImageMemoryBarrier2 {
    VkImageMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: src_stage,
        srcAccessMask: src_access,
        dstStageMask: dst_stage,
        dstAccessMask: dst_access,
        oldLayout: old_layout,
        newLayout: new_layout,
        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        image,
        subresourceRange: VkImageSubresourceRange {
            aspectMask: aspect_mask,
            baseMipLevel: 0,
            levelCount: VK_REMAINING_MIP_LEVELS,
            baseArrayLayer: 0,
            layerCount: VK_REMAINING_ARRAY_LAYERS,
        },
    }
}

pub(crate) fn cmd_image_barriers(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    barriers: &[VkImageMemoryBarrier2],
) {
    if barriers.is_empty() {
        return;
    }
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 0,
        pMemoryBarriers: std::ptr::null(),
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: barriers.len() as u32,
        pImageMemoryBarriers: barriers.as_ptr(),
    };
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}

pub(crate) mod spv {
    pub const MAGIC: u32 = 0x0723_0203;
    pub const VERSION_1_5: u32 = 0x0001_0500;

    pub const CAP_SHADER: u32 = 1;
    pub const CAP_INT64: u32 = 11;
    pub const CAP_IMAGE_1D: u32 = 44;
    pub const CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT: u32 = 56;
    pub const CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES: u32 = 5347;

    pub const ADDR_PHYSICAL_STORAGE_BUFFER_64: u32 = 5348;
    pub const MEM_GLSL450: u32 = 1;

    pub const EXEC_GL_COMPUTE: u32 = 5;
    pub const EXEC_MODE_LOCAL_SIZE: u32 = 17;

    pub const SC_UNIFORM_CONSTANT: u32 = 0;
    pub const SC_INPUT: u32 = 1;
    pub const SC_PUSH_CONSTANT: u32 = 9;
    pub const SC_PHYSICAL_STORAGE_BUFFER: u32 = 5349;

    pub const DIM_1D: u32 = 0;
    pub const DIM_2D: u32 = 1;
    pub const DIM_3D: u32 = 2;
    pub const IMG_FMT_UNKNOWN: u32 = 0;

    pub const DEC_BLOCK: u32 = 2;
    pub const DEC_ARRAY_STRIDE: u32 = 6;
    pub const DEC_BUILTIN: u32 = 11;
    pub const DEC_NON_READABLE: u32 = 25;
    pub const DEC_BINDING: u32 = 33;
    pub const DEC_DESCRIPTOR_SET: u32 = 34;
    pub const DEC_OFFSET: u32 = 35;

    pub const BUILTIN_WORKGROUP_ID: u32 = 26;
    pub const BUILTIN_LOCAL_INVOCATION_ID: u32 = 27;
    pub const BUILTIN_GLOBAL_INVOCATION_ID: u32 = 28;
    pub const MEM_ACCESS_ALIGNED: u32 = 0x0000_0002;

    pub const OP_MEMORY_MODEL: u16 = 14;
    pub const OP_ENTRY_POINT: u16 = 15;
    pub const OP_EXECUTION_MODE: u16 = 16;
    pub const OP_CAPABILITY: u16 = 17;
    pub const OP_TYPE_VOID: u16 = 19;
    pub const OP_TYPE_BOOL: u16 = 20;
    pub const OP_TYPE_INT: u16 = 21;
    pub const OP_TYPE_FLOAT: u16 = 22;
    pub const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
    pub const OP_EXT_INST_IMPORT: u16 = 11;
    pub const OP_TYPE_VECTOR: u16 = 23;
    pub const OP_TYPE_IMAGE: u16 = 25;
    pub const OP_TYPE_ARRAY: u16 = 28;
    pub const OP_TYPE_STRUCT: u16 = 30;
    pub const OP_TYPE_POINTER: u16 = 32;
    pub const OP_TYPE_FUNCTION: u16 = 33;
    pub const OP_CONSTANT: u16 = 43;
    pub const OP_FUNCTION: u16 = 54;
    pub const OP_FUNCTION_END: u16 = 56;
    pub const OP_VARIABLE: u16 = 59;
    pub const OP_LOAD: u16 = 61;
    pub const OP_ACCESS_CHAIN: u16 = 65;
    pub const OP_DECORATE: u16 = 71;
    pub const OP_MEMBER_DECORATE: u16 = 72;
    pub const OP_COMPOSITE_CONSTRUCT: u16 = 80;
    pub const OP_COMPOSITE_EXTRACT: u16 = 81;
    pub const OP_IMAGE_WRITE: u16 = 99;
    pub const OP_UCONVERT: u16 = 113;
    pub const OP_CONVERT_UTOPTR: u16 = 120;
    pub const OP_IADD: u16 = 128;
    pub const OP_ISUB: u16 = 130;
    pub const OP_IMUL: u16 = 132;
    pub const OP_UDIV: u16 = 134;
    pub const OP_LOGICAL_OR: u16 = 166;
    pub const OP_SELECT: u16 = 169;
    pub const OP_INOT_EQUAL: u16 = 171;
    pub const OP_UGREATER_THAN_EQUAL: u16 = 174;
    pub const OP_ULESS_THAN: u16 = 176;
    pub const OP_SHIFT_RIGHT_LOGICAL: u16 = 194;
    pub const OP_SHIFT_LEFT_LOGICAL: u16 = 196;
    pub const OP_BITWISE_XOR: u16 = 198;
    pub const OP_BITWISE_AND: u16 = 199;
    pub const OP_PHI: u16 = 245;
    pub const OP_LOOP_MERGE: u16 = 246;
    pub const OP_SELECTION_MERGE: u16 = 247;
    pub const OP_LABEL: u16 = 248;
    pub const OP_BRANCH: u16 = 249;
    pub const OP_BRANCH_CONDITIONAL: u16 = 250;
    pub const OP_SWITCH: u16 = 251;
    pub const OP_RETURN: u16 = 253;

    pub struct Builder {
        next_id: u32,
        caps: Vec<u32>,
        entry_and_modes: Vec<u32>,
        annotations: Vec<u32>,
        types_globals: Vec<u32>,
        code: Vec<u32>,
    }

    impl Builder {
        pub fn new() -> Self {
            Self {
                next_id: 1,
                caps: Vec::new(),
                entry_and_modes: Vec::new(),
                annotations: Vec::new(),
                types_globals: Vec::new(),
                code: Vec::new(),
            }
        }

        pub fn id(&mut self) -> u32 {
            let id = self.next_id;
            self.next_id += 1;
            id
        }

        fn emit(buf: &mut Vec<u32>, op: u16, words: &[u32]) {
            let count = (words.len() + 1) as u32;
            buf.push((count << 16) | u32::from(op));
            buf.extend_from_slice(words);
        }

        pub fn cap(&mut self, cap: u32) {
            Self::emit(&mut self.caps, OP_CAPABILITY, &[cap]);
        }

        pub fn memory_model(&mut self, addr: u32, mem: u32) {
            Self::emit(&mut self.entry_and_modes, OP_MEMORY_MODEL, &[addr, mem]);
        }

        pub fn entry_point_main(&mut self, exec_model: u32, func: u32, interfaces: &[u32]) {
            let mut w = vec![exec_model, func, 0x6E69_616D, 0x0000_0000];
            w.extend_from_slice(interfaces);
            Self::emit(&mut self.entry_and_modes, OP_ENTRY_POINT, &w);
        }

        pub fn local_size(&mut self, func: u32, x: u32, y: u32, z: u32) {
            Self::emit(
                &mut self.entry_and_modes,
                OP_EXECUTION_MODE,
                &[func, EXEC_MODE_LOCAL_SIZE, x, y, z],
            );
        }

        pub fn decorate(&mut self, target: u32, dec: u32, extra: &[u32]) {
            let mut w = vec![target, dec];
            w.extend_from_slice(extra);
            Self::emit(&mut self.annotations, OP_DECORATE, &w);
        }

        pub fn member_decorate(&mut self, target: u32, member: u32, dec: u32, extra: &[u32]) {
            let mut w = vec![target, member, dec];
            w.extend_from_slice(extra);
            Self::emit(&mut self.annotations, OP_MEMBER_DECORATE, &w);
        }

        pub fn ty_void(&mut self) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_TYPE_VOID, &[id]);
            id
        }

        pub fn ty_bool(&mut self) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_TYPE_BOOL, &[id]);
            id
        }

        pub fn ty_uint(&mut self, width: u32) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_TYPE_INT, &[id, width, 0]);
            id
        }

        

        /// A 32-bit float.

        pub fn ty_float(&mut self) -> u32 {

            let id = self.id();

            Self::emit(&mut self.types_globals, OP_TYPE_FLOAT, &[id, 32]);

            id

        }

        

        /// A signed integer of 32 bits.

        pub fn ty_sint(&mut self) -> u32 {

            let id = self.id();

            Self::emit(&mut self.types_globals, OP_TYPE_INT, &[id, 32, 1]);

            id

        }

        

        /// An image read and written as a storage image of the shape `dim` and the format named

        /// (`IMG_FMT_UNKNOWN`: of any format of its type).

        pub fn ty_image_any(&mut self, sampled_ty: u32, dim: u32, format: u32) -> u32 {

            let id = self.id();

            Self::emit(&mut self.types_globals, OP_TYPE_IMAGE, &[id, sampled_ty, dim, 0, 0, 0, 2, format]);

            id

        }

        

        pub fn ty_runtime_array(&mut self, elem: u32) -> u32 {

            let id = self.id();

            Self::emit(&mut self.types_globals, OP_TYPE_RUNTIME_ARRAY, &[id, elem]);

            id

        }

        

        /// An instruction set for `OpExtInst`, by the words of its name (`GLSL.std.450`).

        pub fn ext_inst_import(&mut self, name: &[u32]) -> u32 {

            let id = self.id();

            let mut words = vec![id];

            words.extend_from_slice(name);

            Self::emit(&mut self.entry_and_modes, OP_EXT_INST_IMPORT, &words);

            id

        }

        pub fn ty_vec(&mut self, elem: u32, count: u32) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_TYPE_VECTOR, &[id, elem, count]);
            id
        }

        pub fn ty_storage_image(&mut self, sampled_ty: u32, dim: u32, arrayed: bool) -> u32 {
            let id = self.id();
            Self::emit(
                &mut self.types_globals,
                OP_TYPE_IMAGE,
                &[id, sampled_ty, dim, 0, u32::from(arrayed), 0, 2, IMG_FMT_UNKNOWN],
            );
            id
        }

        pub fn ty_array(&mut self, elem: u32, len_const: u32) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_TYPE_ARRAY, &[id, elem, len_const]);
            id
        }

        pub fn ty_struct(&mut self, members: &[u32]) -> u32 {
            let id = self.id();
            let mut w = vec![id];
            w.extend_from_slice(members);
            Self::emit(&mut self.types_globals, OP_TYPE_STRUCT, &w);
            id
        }

        pub fn ty_ptr(&mut self, sc: u32, pointee: u32) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_TYPE_POINTER, &[id, sc, pointee]);
            id
        }

        pub fn ty_fn(&mut self, ret: u32, params: &[u32]) -> u32 {
            let id = self.id();
            let mut w = vec![id, ret];
            w.extend_from_slice(params);
            Self::emit(&mut self.types_globals, OP_TYPE_FUNCTION, &w);
            id
        }

        pub fn const_u32(&mut self, ty: u32, val: u32) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_CONSTANT, &[ty, id, val]);
            id
        }

        pub fn const_u64(&mut self, ty: u32, val: u64) -> u32 {
            let id = self.id();
            Self::emit(
                &mut self.types_globals,
                OP_CONSTANT,
                &[ty, id, val as u32, (val >> 32) as u32],
            );
            id
        }

        pub fn global_var(&mut self, ptr_ty: u32, sc: u32) -> u32 {
            let id = self.id();
            Self::emit(&mut self.types_globals, OP_VARIABLE, &[ptr_ty, id, sc]);
            id
        }

        pub fn inst(&mut self, op: u16, words: &[u32]) {
            Self::emit(&mut self.code, op, words);
        }

        pub fn op_res(&mut self, op: u16, ty: u32, operands: &[u32]) -> u32 {
            let id = self.id();
            let mut w = Vec::with_capacity(operands.len() + 2);
            w.push(ty);
            w.push(id);
            w.extend_from_slice(operands);
            Self::emit(&mut self.code, op, &w);
            id
        }

        pub fn finish(self) -> Vec<u32> {
            let mut out = Vec::with_capacity(
                5 + self.caps.len()
                    + self.entry_and_modes.len()
                    + self.annotations.len()
                    + self.types_globals.len()
                    + self.code.len(),
            );
            out.push(MAGIC);
            out.push(VERSION_1_5);
            out.push(0);
            out.push(self.next_id);
            out.push(0);
            out.extend_from_slice(&self.caps);
            out.extend_from_slice(&self.entry_and_modes);
            out.extend_from_slice(&self.annotations);
            out.extend_from_slice(&self.types_globals);
            out.extend_from_slice(&self.code);
            out
        }
    }
}

const HALF_BITS: usize = COORD_BITS / 2;
const HALF_SIZE: usize = 1 << HALF_BITS;
const _: () = assert!(HALF_BITS * 2 == COORD_BITS);

fn split_flips(basis: &[u32; FLIPS_WORDS]) -> [[u32; HALF_SIZE]; 6] {
    let mut table = [[0; HALF_SIZE]; 6];
    for (values, bits) in table.iter_mut().zip(basis.chunks_exact(HALF_BITS)) {
        for (i, &flip) in bits.iter().enumerate() {
            let at = 1 << i;
            for j in 0..at {
                values[at + j] = values[j] ^ flip;
            }
        }
    }
    table
}

struct FlipTable {
    word: u32,
    wide: u32,
    block_ptr: u32,
    word_ptr: u32,
}

impl FlipTable {
    fn address(&self, b: &mut spv::Builder, base: u32, mut offset: u32, coords: &[u32]) -> u32 {
        use spv::*;
        let ty = self.word;
        let zero = b.const_u32(ty, 0);
        let word_shift = b.const_u32(ty, 2);
        let bits = b.const_u32(ty, HALF_BITS as u32);
        let mask = b.const_u32(ty, (HALF_SIZE - 1) as u32);
        for (i, &coord) in coords.iter().enumerate() {
            let high = b.op_res(OP_SHIFT_RIGHT_LOGICAL, ty, &[coord, bits]);
            for (part, raw) in [coord, high].into_iter().enumerate() {
                let row = b.const_u32(ty, ((2 * i + part) * HALF_SIZE) as u32);
                let col = b.op_res(OP_BITWISE_AND, ty, &[raw, mask]);
                let index = b.op_res(OP_IADD, ty, &[row, col]);
                let byte = b.op_res(OP_SHIFT_LEFT_LOGICAL, ty, &[index, word_shift]);
                let delta = b.op_res(OP_UCONVERT, self.wide, &[byte]);
                let addr = b.op_res(OP_IADD, self.wide, &[base, delta]);
                let block = b.op_res(OP_CONVERT_UTOPTR, self.block_ptr, &[addr]);
                let ptr = b.op_res(OP_ACCESS_CHAIN, self.word_ptr, &[block, zero]);
                let flip = b.op_res(OP_LOAD, ty, &[ptr, MEM_ACCESS_ALIGNED, 4]);
                offset = b.op_res(OP_BITWISE_XOR, ty, &[offset, flip]);
            }
        }
        offset
    }
}

pub fn generate_retile_spirv(dim: RetileDim, elem: ElementSize) -> Vec<u32> {
    use spv::*;

    let mut b = Builder::new();

    b.cap(CAP_SHADER);
    b.cap(CAP_INT64);
    if matches!(dim, RetileDim::D1 | RetileDim::D1Array) {
        b.cap(CAP_IMAGE_1D);
    }
    b.cap(CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT);
    b.cap(CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES);
    b.memory_model(ADDR_PHYSICAL_STORAGE_BUFFER_64, MEM_GLSL450);

    let t_void = b.ty_void();
    let t_bool = b.ty_bool();
    let t_u32 = b.ty_uint(32);
    let t_u64 = b.ty_uint(64);
    let t_uvec2 = b.ty_vec(t_u32, 2);
    let t_uvec3 = b.ty_vec(t_u32, 3);
    let t_uvec4 = b.ty_vec(t_u32, 4);
    let t_fn_void = b.ty_fn(t_void, &[]);

    let (spv_dim, arrayed) = match dim {
        RetileDim::D1 => (DIM_1D, false),
        RetileDim::D2 => (DIM_2D, false),
        RetileDim::D3 => (DIM_3D, false),
        RetileDim::D1Array => (DIM_1D, true),
        RetileDim::D2Array => (DIM_2D, true),
    };
    let t_img = b.ty_storage_image(t_u32, spv_dim, arrayed);
    let t_ptr_img = b.ty_ptr(SC_UNIFORM_CONSTANT, t_img);

    let t_ptr_in_uvec3 = b.ty_ptr(SC_INPUT, t_uvec3);

    let pc_members = [
        t_u64, // 0: src_va (0)
        t_u64, // 1: slice_size (8)
        t_u64, // 2: mip_offset (16)
        t_u64, // 3: flips_va (24)
        t_u32, // 4: width (32)
        t_u32, // 5: height (36)
        t_u32, // 6: depth (40)
        t_u32, // 7: base_z (44)
        t_u32, // 8: pitch (48)
        t_u32, // 9: block_log2 (52)
        t_u32, // 10: block_w_log2 (56)
        t_u32, // 11: block_h_log2 (60)
        t_u32, // 12: block_d_log2 (64)
        t_u32, // 13: tail_x (68)
        t_u32, // 14: tail_y (72)
        t_u32, // 15: xor_base (76)
        t_u32, // 16: flags (80)
        t_u32, // 17: _pad (84)
    ];
    let pc_offsets: [u32; 18] = [
        0, 8, 16, 24, 32, 36, 40, 44, 48, 52, 56, 60, 64, 68, 72, 76, 80, 84,
    ];
    let t_pc_struct = b.ty_struct(&pc_members);
    b.decorate(t_pc_struct, DEC_BLOCK, &[]);
    for (idx, &off) in pc_offsets.iter().enumerate() {
        b.member_decorate(t_pc_struct, idx as u32, DEC_OFFSET, &[off]);
    }
    let t_ptr_pc_struct = b.ty_ptr(SC_PUSH_CONSTANT, t_pc_struct);
    let t_ptr_pc_u32 = b.ty_ptr(SC_PUSH_CONSTANT, t_u32);
    let t_ptr_pc_u64 = b.ty_ptr(SC_PUSH_CONSTANT, t_u64);

    let t_psb_s_u32 = b.ty_struct(&[t_u32]);
    b.decorate(t_psb_s_u32, DEC_BLOCK, &[]);
    b.member_decorate(t_psb_s_u32, 0, DEC_OFFSET, &[0]);
    let t_ptr_psb_s_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_psb_s_u32);
    let t_ptr_psb_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u32);

    let (t_ptr_psb_s_uvec2, t_ptr_psb_uvec2) = if elem == ElementSize::B8 {
        let s = b.ty_struct(&[t_uvec2]);
        b.decorate(s, DEC_BLOCK, &[]);
        b.member_decorate(s, 0, DEC_OFFSET, &[0]);
        (
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, s),
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_uvec2),
        )
    } else {
        (0, 0)
    };

    let (t_ptr_psb_s_uvec4, t_ptr_psb_uvec4) = if elem == ElementSize::B16 {
        let s = b.ty_struct(&[t_uvec4]);
        b.decorate(s, DEC_BLOCK, &[]);
        b.member_decorate(s, 0, DEC_OFFSET, &[0]);
        (
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, s),
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_uvec4),
        )
    } else {
        (0, 0)
    };

    let v_gid = b.global_var(t_ptr_in_uvec3, SC_INPUT);
    b.decorate(v_gid, DEC_BUILTIN, &[BUILTIN_GLOBAL_INVOCATION_ID]);

    let v_pc = b.global_var(t_ptr_pc_struct, SC_PUSH_CONSTANT);

    let v_dst = b.global_var(t_ptr_img, SC_UNIFORM_CONSTANT);
    b.decorate(v_dst, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_dst, DEC_BINDING, &[0]);
    b.decorate(v_dst, DEC_NON_READABLE, &[]);

    let c_u32: Vec<u32> = (0u32..=18).map(|v| b.const_u32(t_u32, v)).collect();
    let c_u32_0 = c_u32[0];
    let c_u32_1 = c_u32[1];
    let c_u32_3 = c_u32[3];
    let c_u32_4 = c_u32[4];
    let c_u32_8 = c_u32[8];
    let c_u32_mask8 = b.const_u32(t_u32, 0xFF);
    let c_u32_mask16 = b.const_u32(t_u32, 0xFFFF);
    let c_u64_elem = b.const_u64(t_u64, u64::from(elem.bytes()));
    let c_u64_align4_mask = b.const_u64(t_u64, !3u64);
    let c_u64_3 = b.const_u64(t_u64, 3);
    let c_u64_2 = b.const_u64(t_u64, 2);

    let fn_main = b.id();
    b.entry_point_main(EXEC_GL_COMPUTE, fn_main, &[v_gid, v_pc, v_dst]);
    match dim {
        RetileDim::D1 | RetileDim::D1Array => b.local_size(fn_main, 64, 1, 1),
        RetileDim::D2 | RetileDim::D3 | RetileDim::D2Array => b.local_size(fn_main, 8, 8, 1),
    }

    b.inst(OP_FUNCTION, &[t_void, fn_main, 0, t_fn_void]);
    let lbl_entry = b.id();
    b.inst(OP_LABEL, &[lbl_entry]);

    let load_pc_u64 = |b: &mut Builder, field: usize| -> u32 {
        let p = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u64, &[v_pc, c_u32[field]]);
        b.op_res(OP_LOAD, t_u64, &[p])
    };
    let load_pc_u32 = |b: &mut Builder, field: usize| -> u32 {
        let p = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c_u32[field]]);
        b.op_res(OP_LOAD, t_u32, &[p])
    };

    let gid = b.op_res(OP_LOAD, t_uvec3, &[v_gid]);
    let x = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[gid, 0]);
    let y = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[gid, 1]);
    let gid_z = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[gid, 2]);

    let width = load_pc_u32(&mut b, 4);
    let height = load_pc_u32(&mut b, 5);
    let depth = load_pc_u32(&mut b, 6);

    let oob_x = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[x, width]);
    let oob_y = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[y, height]);
    let oob_z = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[gid_z, depth]);
    let oob_xy = b.op_res(OP_LOGICAL_OR, t_bool, &[oob_x, oob_y]);
    let oob = b.op_res(OP_LOGICAL_OR, t_bool, &[oob_xy, oob_z]);

    let lbl_oob = b.id();
    let lbl_inbounds = b.id();
    b.inst(OP_SELECTION_MERGE, &[lbl_inbounds, 0]);
    b.inst(OP_BRANCH_CONDITIONAL, &[oob, lbl_oob, lbl_inbounds]);

    b.inst(OP_LABEL, &[lbl_oob]);
    b.inst(OP_RETURN, &[]);

    b.inst(OP_LABEL, &[lbl_inbounds]);

    let src_va = load_pc_u64(&mut b, 0);
    let slice_size = load_pc_u64(&mut b, 1);
    let mip_offset = load_pc_u64(&mut b, 2);
    let base_z = load_pc_u32(&mut b, 7);
    let pitch = load_pc_u32(&mut b, 8);
    let flags = load_pc_u32(&mut b, 16);

    let z = b.op_res(OP_IADD, t_u32, &[base_z, gid_z]);

    let linear_bit = b.op_res(OP_BITWISE_AND, t_u32, &[flags, c_u32_1]);
    let is_linear = b.op_res(OP_INOT_EQUAL, t_bool, &[linear_bit, c_u32_0]);

    let lbl_linear = b.id();
    let lbl_tiled = b.id();
    let lbl_merge_addr = b.id();
    b.inst(OP_SELECTION_MERGE, &[lbl_merge_addr, 0]);
    b.inst(OP_BRANCH_CONDITIONAL, &[is_linear, lbl_linear, lbl_tiled]);

    b.inst(OP_LABEL, &[lbl_linear]);
    let z64_lin = b.op_res(OP_UCONVERT, t_u64, &[z]);
    let y64_lin = b.op_res(OP_UCONVERT, t_u64, &[y]);
    let x64_lin = b.op_res(OP_UCONVERT, t_u64, &[x]);
    let pitch64 = b.op_res(OP_UCONVERT, t_u64, &[pitch]);
    let slice_off_lin = b.op_res(OP_IMUL, t_u64, &[z64_lin, slice_size]);
    let base_lin = b.op_res(OP_IADD, t_u64, &[slice_off_lin, mip_offset]);
    let row_off_lin = b.op_res(OP_IMUL, t_u64, &[y64_lin, pitch64]);
    let col_off_lin = b.op_res(OP_IMUL, t_u64, &[x64_lin, c_u64_elem]);
    let rc_lin = b.op_res(OP_IADD, t_u64, &[row_off_lin, col_off_lin]);
    let off_linear = b.op_res(OP_IADD, t_u64, &[base_lin, rc_lin]);
    b.inst(OP_BRANCH, &[lbl_merge_addr]);

    b.inst(OP_LABEL, &[lbl_tiled]);
    let flips_va = load_pc_u64(&mut b, 3);
    let block_log2 = load_pc_u32(&mut b, 9);
    let block_w_log2 = load_pc_u32(&mut b, 10);
    let block_h_log2 = load_pc_u32(&mut b, 11);
    let block_d_log2 = load_pc_u32(&mut b, 12);
    let tail_x = load_pc_u32(&mut b, 13);
    let tail_y = load_pc_u32(&mut b, 14);
    let xor_base = load_pc_u32(&mut b, 15);

    let slice_idx = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[z, block_d_log2]);
    let tx = b.op_res(OP_IADD, t_u32, &[x, tail_x]);
    let ty = b.op_res(OP_IADD, t_u32, &[y, tail_y]);
    let bx = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[tx, block_w_log2]);
    let by = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[ty, block_h_log2]);
    let by_pitch = b.op_res(OP_IMUL, t_u32, &[by, pitch]);
    let block_idx = b.op_res(OP_IADD, t_u32, &[by_pitch, bx]);

    let flips = FlipTable {
        word: t_u32,
        wide: t_u64,
        block_ptr: t_ptr_psb_s_u32,
        word_ptr: t_ptr_psb_u32,
    };
    let in_block = flips.address(&mut b, flips_va, xor_base, &[tx, ty, z]);
    let slice64 = b.op_res(OP_UCONVERT, t_u64, &[slice_idx]);
    let slice_off = b.op_res(OP_IMUL, t_u64, &[slice64, slice_size]);
    let base_tiled = b.op_res(OP_IADD, t_u64, &[slice_off, mip_offset]);
    let blk_idx64 = b.op_res(OP_UCONVERT, t_u64, &[block_idx]);
    let blk_log2_64 = b.op_res(OP_UCONVERT, t_u64, &[block_log2]);
    let blk_byte_off = b.op_res(OP_SHIFT_LEFT_LOGICAL, t_u64, &[blk_idx64, blk_log2_64]);
    let in_blk64 = b.op_res(OP_UCONVERT, t_u64, &[in_block]);
    let tiled_rel = b.op_res(OP_IADD, t_u64, &[blk_byte_off, in_blk64]);
    let off_tiled = b.op_res(OP_IADD, t_u64, &[base_tiled, tiled_rel]);
    b.inst(OP_BRANCH, &[lbl_merge_addr]);

    b.inst(OP_LABEL, &[lbl_merge_addr]);
    let byte_off = b.op_res(
        OP_PHI,
        t_u64,
        &[off_linear, lbl_linear, off_tiled, lbl_tiled],
    );
    let elem_va = b.op_res(OP_IADD, t_u64, &[src_va, byte_off]);

    let texel = match elem {
        ElementSize::B1 => {
            let aligned_va = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_align4_mask]);
            let rem64 = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_3]);
            let rem32 = b.op_res(OP_UCONVERT, t_u32, &[rem64]);
            let shift = b.op_res(OP_IMUL, t_u32, &[rem32, c_u32_8]);
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_u32, &[aligned_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_u32, &[sptr, c_u32_0]);
            let word = b.op_res(OP_LOAD, t_u32, &[mptr, MEM_ACCESS_ALIGNED, 4]);
            let shifted = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[word, shift]);
            let byte_val = b.op_res(OP_BITWISE_AND, t_u32, &[shifted, c_u32_mask8]);
            b.op_res(
                OP_COMPOSITE_CONSTRUCT,
                t_uvec4,
                &[byte_val, c_u32_0, c_u32_0, c_u32_0],
            )
        }
        ElementSize::B2 => {
            let aligned_va = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_align4_mask]);
            let rem64 = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_2]);
            let rem32 = b.op_res(OP_UCONVERT, t_u32, &[rem64]);
            let shift = b.op_res(OP_IMUL, t_u32, &[rem32, c_u32_8]);
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_u32, &[aligned_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_u32, &[sptr, c_u32_0]);
            let word = b.op_res(OP_LOAD, t_u32, &[mptr, MEM_ACCESS_ALIGNED, 4]);
            let shifted = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[word, shift]);
            let half_val = b.op_res(OP_BITWISE_AND, t_u32, &[shifted, c_u32_mask16]);
            b.op_res(
                OP_COMPOSITE_CONSTRUCT,
                t_uvec4,
                &[half_val, c_u32_0, c_u32_0, c_u32_0],
            )
        }
        ElementSize::B4 => {
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_u32, &[elem_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_u32, &[sptr, c_u32_0]);
            let word = b.op_res(OP_LOAD, t_u32, &[mptr, MEM_ACCESS_ALIGNED, 4]);
            b.op_res(
                OP_COMPOSITE_CONSTRUCT,
                t_uvec4,
                &[word, c_u32_0, c_u32_0, c_u32_0],
            )
        }
        ElementSize::B8 => {
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_uvec2, &[elem_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_uvec2, &[sptr, c_u32_0]);
            let v2 = b.op_res(OP_LOAD, t_uvec2, &[mptr, MEM_ACCESS_ALIGNED, 8]);
            let w0 = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[v2, 0]);
            let w1 = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[v2, 1]);
            b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec4, &[w0, w1, c_u32_0, c_u32_0])
        }
        ElementSize::B16 => {
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_uvec4, &[elem_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_uvec4, &[sptr, c_u32_0]);
            b.op_res(OP_LOAD, t_uvec4, &[mptr, MEM_ACCESS_ALIGNED, 16])
        }
    };

    let img_val = b.op_res(OP_LOAD, t_img, &[v_dst]);
    let coord = match dim {
        RetileDim::D1 => x,
        RetileDim::D2 => b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec2, &[x, y]),
        RetileDim::D3 => b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec3, &[x, y, gid_z]),
        RetileDim::D1Array => {
            let dst_base_z = load_pc_u32(&mut b, 17);
            let dst_z = b.op_res(OP_IADD, t_u32, &[dst_base_z, gid_z]);
            b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec2, &[x, dst_z])
        }
        RetileDim::D2Array => {
            let dst_base_z = load_pc_u32(&mut b, 17);
            let dst_z = b.op_res(OP_IADD, t_u32, &[dst_base_z, gid_z]);
            b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec3, &[x, y, dst_z])
        }
    };
    b.inst(OP_IMAGE_WRITE, &[img_val, coord, texel]);

    b.inst(OP_RETURN, &[]);
    b.inst(OP_FUNCTION_END, &[]);

    let _ = (c_u32_3, c_u32_4);
    b.finish()
}

pub fn generate_retile_multi_2d_spirv(elem: ElementSize) -> Vec<u32> {
    use spv::*;

    let mut b = Builder::new();

    b.cap(CAP_SHADER);
    b.cap(CAP_INT64);
    b.cap(CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT);
    b.cap(CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES);
    b.memory_model(ADDR_PHYSICAL_STORAGE_BUFFER_64, MEM_GLSL450);

    let t_void = b.ty_void();
    let t_bool = b.ty_bool();
    let t_u32 = b.ty_uint(32);
    let t_u64 = b.ty_uint(64);
    let t_uvec2 = b.ty_vec(t_u32, 2);
    let t_uvec3 = b.ty_vec(t_u32, 3);
    let t_uvec4 = b.ty_vec(t_u32, 4);
    let t_fn_void = b.ty_fn(t_void, &[]);

    let c_u32: Vec<u32> = (0u32..=24).map(|v| b.const_u32(t_u32, v)).collect();
    let c_u32_0 = c_u32[0];
    let c_u32_1 = c_u32[1];
    let c_u32_2 = c_u32[2];
    let c_u32_3 = c_u32[3];
    let c_u32_4 = c_u32[4];
    let c_u32_6 = c_u32[MULTI_MAX_MIPS];
    let c_u32_7 = c_u32[7];
    let c_u32_8 = c_u32[8];
    let c_u32_16 = c_u32[16];
    let c_u32_24 = c_u32[24];
    let c_u32_mask8 = b.const_u32(t_u32, 0xFF);
    let c_u32_mask16 = b.const_u32(t_u32, 0xFFFF);
    let c_u64_elem = b.const_u64(t_u64, u64::from(elem.bytes()));
    let c_u64_align4_mask = b.const_u64(t_u64, !3u64);
    let c_u64_3 = b.const_u64(t_u64, 3);
    let c_u64_2 = b.const_u64(t_u64, 2);

    let t_img = b.ty_storage_image(t_u32, DIM_2D, false);
    let t_img_arr = b.ty_array(t_img, c_u32_6);
    let t_ptr_img_arr = b.ty_ptr(SC_UNIFORM_CONSTANT, t_img_arr);
    let t_ptr_img = b.ty_ptr(SC_UNIFORM_CONSTANT, t_img);

    let t_ptr_in_uvec3 = b.ty_ptr(SC_INPUT, t_uvec3);

    let t_mip_struct = b.ty_struct(&[t_u32, t_u32, t_u32, t_u32]);
    b.member_decorate(t_mip_struct, 0, DEC_OFFSET, &[0]);
    b.member_decorate(t_mip_struct, 1, DEC_OFFSET, &[4]);
    b.member_decorate(t_mip_struct, 2, DEC_OFFSET, &[8]);
    b.member_decorate(t_mip_struct, 3, DEC_OFFSET, &[12]);
    let t_mip_arr = b.ty_array(t_mip_struct, c_u32_6);
    b.decorate(t_mip_arr, DEC_ARRAY_STRIDE, &[16]);
    let t_pc_struct = b.ty_struct(&[t_u64, t_u64, t_u32, t_u32, t_mip_arr]);
    b.decorate(t_pc_struct, DEC_BLOCK, &[]);
    b.member_decorate(t_pc_struct, 0, DEC_OFFSET, &[0]);
    b.member_decorate(t_pc_struct, 1, DEC_OFFSET, &[8]);
    b.member_decorate(t_pc_struct, 2, DEC_OFFSET, &[16]);
    b.member_decorate(t_pc_struct, 3, DEC_OFFSET, &[20]);
    b.member_decorate(t_pc_struct, 4, DEC_OFFSET, &[24]);
    let t_ptr_pc_struct = b.ty_ptr(SC_PUSH_CONSTANT, t_pc_struct);
    let t_ptr_pc_u32 = b.ty_ptr(SC_PUSH_CONSTANT, t_u32);
    let t_ptr_pc_u64 = b.ty_ptr(SC_PUSH_CONSTANT, t_u64);

    let t_psb_s_u32 = b.ty_struct(&[t_u32]);
    b.decorate(t_psb_s_u32, DEC_BLOCK, &[]);
    b.member_decorate(t_psb_s_u32, 0, DEC_OFFSET, &[0]);
    let t_ptr_psb_s_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_psb_s_u32);
    let t_ptr_psb_u32 = b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_u32);

    let (t_ptr_psb_s_uvec2, t_ptr_psb_uvec2) = if elem == ElementSize::B8 {
        let s = b.ty_struct(&[t_uvec2]);
        b.decorate(s, DEC_BLOCK, &[]);
        b.member_decorate(s, 0, DEC_OFFSET, &[0]);
        (
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, s),
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_uvec2),
        )
    } else {
        (0, 0)
    };

    let (t_ptr_psb_s_uvec4, t_ptr_psb_uvec4) = if elem == ElementSize::B16 {
        let s = b.ty_struct(&[t_uvec4]);
        b.decorate(s, DEC_BLOCK, &[]);
        b.member_decorate(s, 0, DEC_OFFSET, &[0]);
        (
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, s),
            b.ty_ptr(SC_PHYSICAL_STORAGE_BUFFER, t_uvec4),
        )
    } else {
        (0, 0)
    };

    let v_wgid = b.global_var(t_ptr_in_uvec3, SC_INPUT);
    b.decorate(v_wgid, DEC_BUILTIN, &[BUILTIN_WORKGROUP_ID]);
    let v_lid = b.global_var(t_ptr_in_uvec3, SC_INPUT);
    b.decorate(v_lid, DEC_BUILTIN, &[BUILTIN_LOCAL_INVOCATION_ID]);
    let v_pc = b.global_var(t_ptr_pc_struct, SC_PUSH_CONSTANT);
    let v_dst = b.global_var(t_ptr_img_arr, SC_UNIFORM_CONSTANT);
    b.decorate(v_dst, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_dst, DEC_BINDING, &[0]);
    b.decorate(v_dst, DEC_NON_READABLE, &[]);

    let fn_main = b.id();
    b.entry_point_main(EXEC_GL_COMPUTE, fn_main, &[v_wgid, v_lid, v_pc, v_dst]);
    b.local_size(fn_main, 8, 8, 1);

    b.inst(OP_FUNCTION, &[t_void, fn_main, 0, t_fn_void]);
    let lbl_entry = b.id();
    b.inst(OP_LABEL, &[lbl_entry]);

    let load_pc_u64 = |b: &mut Builder, field: usize| -> u32 {
        let p = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u64, &[v_pc, c_u32[field]]);
        b.op_res(OP_LOAD, t_u64, &[p])
    };
    let load_pc_u32 = |b: &mut Builder, field: usize| -> u32 {
        let p = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c_u32[field]]);
        b.op_res(OP_LOAD, t_u32, &[p])
    };

    let wgid = b.op_res(OP_LOAD, t_uvec3, &[v_wgid]);
    let wg = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[wgid, 0]);
    let lid = b.op_res(OP_LOAD, t_uvec3, &[v_lid]);
    let lx = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[lid, 0]);
    let ly = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[lid, 1]);

    // Branchless wave-uniform slot & wg_start lookup across MULTI_MAX_MIPS - 1 boundaries.
    // Unused slots have wg_end[i] == total_wgs, and wg < total_wgs always.
    let mut slot = c_u32_0;
    let mut wg_start = c_u32_0;
    for &c_i in &c_u32[..MULTI_MAX_MIPS - 1] {
        let p_end = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c_u32_4, c_i, c_u32_3]);
        let end_i = b.op_res(OP_LOAD, t_u32, &[p_end]);
        let ge = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[wg, end_i]);
        let step = b.op_res(OP_SELECT, t_u32, &[ge, c_u32_1, c_u32_0]);
        slot = b.op_res(OP_IADD, t_u32, &[slot, step]);
        wg_start = b.op_res(OP_SELECT, t_u32, &[ge, end_i, wg_start]);
    }

    let p_moff = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c_u32_4, slot, c_u32_0]);
    let mip_offset_u32 = b.op_res(OP_LOAD, t_u32, &[p_moff]);
    let p_wh = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c_u32_4, slot, c_u32_1]);
    let wh = b.op_res(OP_LOAD, t_u32, &[p_wh]);
    let p_pt = b.op_res(OP_ACCESS_CHAIN, t_ptr_pc_u32, &[v_pc, c_u32_4, slot, c_u32_2]);
    let pt = b.op_res(OP_LOAD, t_u32, &[p_pt]);

    let width = b.op_res(OP_BITWISE_AND, t_u32, &[wh, c_u32_mask16]);
    let height = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[wh, c_u32_16]);

    let w_plus_7 = b.op_res(OP_IADD, t_u32, &[width, c_u32_7]);
    let wgs_x = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[w_plus_7, c_u32_3]);
    let local_wg = b.op_res(OP_ISUB, t_u32, &[wg, wg_start]);
    let wg_y = b.op_res(OP_UDIV, t_u32, &[local_wg, wgs_x]);
    let wg_y_mul = b.op_res(OP_IMUL, t_u32, &[wg_y, wgs_x]);
    let wg_x = b.op_res(OP_ISUB, t_u32, &[local_wg, wg_y_mul]);
    let base_x = b.op_res(OP_SHIFT_LEFT_LOGICAL, t_u32, &[wg_x, c_u32_3]);
    let base_y = b.op_res(OP_SHIFT_LEFT_LOGICAL, t_u32, &[wg_y, c_u32_3]);
    let x = b.op_res(OP_IADD, t_u32, &[base_x, lx]);
    let y = b.op_res(OP_IADD, t_u32, &[base_y, ly]);

    let oob_x = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[x, width]);
    let oob_y = b.op_res(OP_UGREATER_THAN_EQUAL, t_bool, &[y, height]);
    let oob = b.op_res(OP_LOGICAL_OR, t_bool, &[oob_x, oob_y]);

    let lbl_oob = b.id();
    let lbl_inbounds = b.id();
    b.inst(OP_SELECTION_MERGE, &[lbl_inbounds, 0]);
    b.inst(OP_BRANCH_CONDITIONAL, &[oob, lbl_oob, lbl_inbounds]);

    b.inst(OP_LABEL, &[lbl_oob]);
    b.inst(OP_RETURN, &[]);

    b.inst(OP_LABEL, &[lbl_inbounds]);

    let src_va = load_pc_u64(&mut b, 0);
    let mip_offset = b.op_res(OP_UCONVERT, t_u64, &[mip_offset_u32]);
    let pitch = b.op_res(OP_BITWISE_AND, t_u32, &[pt, c_u32_mask16]);
    let packed_meta = load_pc_u32(&mut b, 3);
    let flags = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[packed_meta, c_u32_24]);
    let linear_bit = b.op_res(OP_BITWISE_AND, t_u32, &[flags, c_u32_1]);
    let is_linear = b.op_res(OP_INOT_EQUAL, t_bool, &[linear_bit, c_u32_0]);

    let lbl_linear = b.id();
    let lbl_tiled = b.id();
    let lbl_merge_addr = b.id();
    b.inst(OP_SELECTION_MERGE, &[lbl_merge_addr, 0]);
    b.inst(OP_BRANCH_CONDITIONAL, &[is_linear, lbl_linear, lbl_tiled]);

    b.inst(OP_LABEL, &[lbl_linear]);
    let y64_lin = b.op_res(OP_UCONVERT, t_u64, &[y]);
    let x64_lin = b.op_res(OP_UCONVERT, t_u64, &[x]);
    let pitch64 = b.op_res(OP_UCONVERT, t_u64, &[pitch]);
    let row_off_lin = b.op_res(OP_IMUL, t_u64, &[y64_lin, pitch64]);
    let col_off_lin = b.op_res(OP_IMUL, t_u64, &[x64_lin, c_u64_elem]);
    let rc_lin = b.op_res(OP_IADD, t_u64, &[row_off_lin, col_off_lin]);
    let off_linear = b.op_res(OP_IADD, t_u64, &[mip_offset, rc_lin]);
    b.inst(OP_BRANCH, &[lbl_merge_addr]);

    b.inst(OP_LABEL, &[lbl_tiled]);
    let flips_va = load_pc_u64(&mut b, 1);
    let xor_base = load_pc_u32(&mut b, 2);
    let block_log2 = b.op_res(OP_BITWISE_AND, t_u32, &[packed_meta, c_u32_mask8]);
    let bw_sh = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[packed_meta, c_u32_8]);
    let block_w_log2 = b.op_res(OP_BITWISE_AND, t_u32, &[bw_sh, c_u32_mask8]);
    let bh_sh = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[packed_meta, c_u32_16]);
    let block_h_log2 = b.op_res(OP_BITWISE_AND, t_u32, &[bh_sh, c_u32_mask8]);
    let tx_sh0 = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[pt, c_u32_16]);
    let tail_x = b.op_res(OP_BITWISE_AND, t_u32, &[tx_sh0, c_u32_mask8]);
    let tail_y = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[pt, c_u32_24]);

    let tx = b.op_res(OP_IADD, t_u32, &[x, tail_x]);
    let ty = b.op_res(OP_IADD, t_u32, &[y, tail_y]);
    let bx = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[tx, block_w_log2]);
    let by = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[ty, block_h_log2]);
    let by_pitch = b.op_res(OP_IMUL, t_u32, &[by, pitch]);
    let block_idx = b.op_res(OP_IADD, t_u32, &[by_pitch, bx]);

    let flips = FlipTable {
        word: t_u32,
        wide: t_u64,
        block_ptr: t_ptr_psb_s_u32,
        word_ptr: t_ptr_psb_u32,
    };
    let in_block = flips.address(&mut b, flips_va, xor_base, &[tx, ty]);
    let blk_idx64 = b.op_res(OP_UCONVERT, t_u64, &[block_idx]);
    let blk_log2_64 = b.op_res(OP_UCONVERT, t_u64, &[block_log2]);
    let blk_byte_off = b.op_res(OP_SHIFT_LEFT_LOGICAL, t_u64, &[blk_idx64, blk_log2_64]);
    let in_blk64 = b.op_res(OP_UCONVERT, t_u64, &[in_block]);
    let tiled_rel = b.op_res(OP_IADD, t_u64, &[blk_byte_off, in_blk64]);
    let off_tiled = b.op_res(OP_IADD, t_u64, &[mip_offset, tiled_rel]);
    b.inst(OP_BRANCH, &[lbl_merge_addr]);

    b.inst(OP_LABEL, &[lbl_merge_addr]);
    let byte_off = b.op_res(
        OP_PHI,
        t_u64,
        &[off_linear, lbl_linear, off_tiled, lbl_tiled],
    );
    let elem_va = b.op_res(OP_IADD, t_u64, &[src_va, byte_off]);

    let texel = match elem {
        ElementSize::B1 => {
            let aligned_va = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_align4_mask]);
            let rem64 = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_3]);
            let rem32 = b.op_res(OP_UCONVERT, t_u32, &[rem64]);
            let shift = b.op_res(OP_IMUL, t_u32, &[rem32, c_u32_8]);
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_u32, &[aligned_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_u32, &[sptr, c_u32_0]);
            let word = b.op_res(OP_LOAD, t_u32, &[mptr, MEM_ACCESS_ALIGNED, 4]);
            let shifted = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[word, shift]);
            let byte_val = b.op_res(OP_BITWISE_AND, t_u32, &[shifted, c_u32_mask8]);
            b.op_res(
                OP_COMPOSITE_CONSTRUCT,
                t_uvec4,
                &[byte_val, c_u32_0, c_u32_0, c_u32_0],
            )
        }
        ElementSize::B2 => {
            let aligned_va = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_align4_mask]);
            let rem64 = b.op_res(OP_BITWISE_AND, t_u64, &[elem_va, c_u64_2]);
            let rem32 = b.op_res(OP_UCONVERT, t_u32, &[rem64]);
            let shift = b.op_res(OP_IMUL, t_u32, &[rem32, c_u32_8]);
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_u32, &[aligned_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_u32, &[sptr, c_u32_0]);
            let word = b.op_res(OP_LOAD, t_u32, &[mptr, MEM_ACCESS_ALIGNED, 4]);
            let shifted = b.op_res(OP_SHIFT_RIGHT_LOGICAL, t_u32, &[word, shift]);
            let half_val = b.op_res(OP_BITWISE_AND, t_u32, &[shifted, c_u32_mask16]);
            b.op_res(
                OP_COMPOSITE_CONSTRUCT,
                t_uvec4,
                &[half_val, c_u32_0, c_u32_0, c_u32_0],
            )
        }
        ElementSize::B4 => {
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_u32, &[elem_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_u32, &[sptr, c_u32_0]);
            let word = b.op_res(OP_LOAD, t_u32, &[mptr, MEM_ACCESS_ALIGNED, 4]);
            b.op_res(
                OP_COMPOSITE_CONSTRUCT,
                t_uvec4,
                &[word, c_u32_0, c_u32_0, c_u32_0],
            )
        }
        ElementSize::B8 => {
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_uvec2, &[elem_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_uvec2, &[sptr, c_u32_0]);
            let v2 = b.op_res(OP_LOAD, t_uvec2, &[mptr, MEM_ACCESS_ALIGNED, 8]);
            let w0 = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[v2, 0]);
            let w1 = b.op_res(OP_COMPOSITE_EXTRACT, t_u32, &[v2, 1]);
            b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec4, &[w0, w1, c_u32_0, c_u32_0])
        }
        ElementSize::B16 => {
            let sptr = b.op_res(OP_CONVERT_UTOPTR, t_ptr_psb_s_uvec4, &[elem_va]);
            let mptr = b.op_res(OP_ACCESS_CHAIN, t_ptr_psb_uvec4, &[sptr, c_u32_0]);
            b.op_res(OP_LOAD, t_uvec4, &[mptr, MEM_ACCESS_ALIGNED, 16])
        }
    };

    let coord = b.op_res(OP_COMPOSITE_CONSTRUCT, t_uvec2, &[x, y]);
    let lbl_write_merge = b.id();
    let case_labels: [u32; MULTI_MAX_MIPS] = std::array::from_fn(|_| b.id());
    b.inst(OP_SELECTION_MERGE, &[lbl_write_merge, 0]);
    let mut switch_words = Vec::with_capacity(2 + 2 * MULTI_MAX_MIPS);
    switch_words.push(slot);
    switch_words.push(lbl_write_merge);
    for (i, &lbl) in case_labels.iter().enumerate() {
        switch_words.push(i as u32);
        switch_words.push(lbl);
    }
    b.inst(OP_SWITCH, &switch_words);
    for (i, &lbl) in case_labels.iter().enumerate() {
        b.inst(OP_LABEL, &[lbl]);
        let ptr_i = b.op_res(OP_ACCESS_CHAIN, t_ptr_img, &[v_dst, c_u32[i]]);
        let img_i = b.op_res(OP_LOAD, t_img, &[ptr_i]);
        b.inst(OP_IMAGE_WRITE, &[img_i, coord, texel]);
        b.inst(OP_BRANCH, &[lbl_write_merge]);
    }

    b.inst(OP_LABEL, &[lbl_write_merge]);
    b.inst(OP_RETURN, &[]);
    b.inst(OP_FUNCTION_END, &[]);

    b.finish()
}
