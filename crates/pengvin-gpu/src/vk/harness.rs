use std::ffi::c_void;

use pengvin_shader::harness::PUSH_DWORDS;

use super::context::{VkBufferAlloc, VkContext};
use super::image::{NativeImage, NativeImageDesc};
use super::ffi::*;
use super::VkError;

fn compute_to_host(ctx: &VkContext, cmd: VkCommandBuffer) {
    let read = VkMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
        srcAccessMask: VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
        dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
        dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
    };
    let dependency = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 1,
        pMemoryBarriers: &read,
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: 0,
        pImageMemoryBarriers: std::ptr::null(),
    };
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dependency) };
}

pub struct Runner {
    ctx: &'static VkContext,
    layout: VkPipelineLayout,
}

unsafe impl Send for Runner {}
unsafe impl Sync for Runner {}

pub struct Native {
    pipeline: VkPipeline,
    layout: VkPipelineLayout,
    sets: VkDescriptorSetLayout,
}

pub struct Background {
    memory: VkDeviceMemory,
    block: u64,
}

pub struct Scattered {
    pub base: u64,
    pub slice: usize,
    pub span: u64,
    pub count: usize,
}

unsafe impl Send for Scattered {}
unsafe impl Sync for Scattered {}

impl Scattered {
    pub fn at(&self, k: usize) -> u64 {
        self.base + k as u64 * self.span
    }

    #[allow(clippy::mut_from_ref)]
    pub fn slot(&self, k: usize) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.at(k) as *mut u8, self.slice) }
    }
}

impl Runner {
    pub fn new(ctx: &'static VkContext) -> Result<Self, VkError> {
        Self::with_set_layouts(ctx, &[])
    }

    pub fn with_set_layouts(ctx: &'static VkContext, sets: &[VkDescriptorSetLayout]) -> Result<Self, VkError> {
        let range = VkPushConstantRange { stageFlags: VK_SHADER_STAGE_COMPUTE_BIT, offset: 0, size: 256 };
        let info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: sets.len() as u32,
            pSetLayouts: if sets.is_empty() { std::ptr::null() } else { sets.as_ptr() },
            pushConstantRangeCount: 1,
            pPushConstantRanges: &range,
        };
        let mut layout = VK_NULL_HANDLE;
        VkError::check("vkCreatePipelineLayout(harness)", unsafe {
            (ctx.dev.create_pipeline_layout)(ctx.device, &info, std::ptr::null(), &mut layout)
        })?;
        Ok(Self { ctx, layout })
    }

    pub fn context(&self) -> &'static VkContext {
        self.ctx
    }

    pub fn pipeline(&self, spirv: &[u32], wave64: bool) -> Result<VkPipeline, VkError> {
        self.build(spirv, if wave64 { 64 } else { 32 }, self.layout, 0)
    }

    pub fn pipeline_for_target(
        &self,
        spirv: &[u32],
        wave64: bool,
        target: &pengvin_shader::Target,
    ) -> Result<VkPipeline, VkError> {
        self.pipeline_with(spirv, wave64, target, 0)
    }

    pub fn pipeline_with(
        &self,
        spirv: &[u32],
        wave64: bool,
        target: &pengvin_shader::Target,
        flags: VkFlags,
    ) -> Result<VkPipeline, VkError> {
        self.build(spirv, super::host::wave_lanes(wave64, target.wave64), self.layout, flags)
    }

    fn build(&self, spirv: &[u32], lanes: u32, layout: VkPipelineLayout, flags: VkFlags) -> Result<VkPipeline, VkError> {
        let props = &self.ctx.subgroup_size_props;
        if !self.ctx.subgroup_size_control
            || props.requiredSubgroupSizeStages & VK_SHADER_STAGE_COMPUTE_BIT == 0
            || lanes < props.minSubgroupSize
            || lanes > props.maxSubgroupSize
        {
            return Err(VkError::Unsupported(format!("compute subgroups of {lanes} lanes")));
        }
        let module_info = VkShaderModuleCreateInfo {
            sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            codeSize: spirv.len() * 4,
            pCode: spirv.as_ptr(),
        };
        let mut module = VK_NULL_HANDLE;
        VkError::check("vkCreateShaderModule(harness)", unsafe {
            (self.ctx.dev.create_shader_module)(self.ctx.device, &module_info, std::ptr::null(), &mut module)
        })?;
        let size = VkPipelineShaderStageRequiredSubgroupSizeCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO,
            pNext: std::ptr::null(),
            requiredSubgroupSize: lanes,
        };
        let info = VkComputePipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags,
            stage: VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: (&raw const size).cast(),
                flags: VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT,
                stage: VK_SHADER_STAGE_COMPUTE_BIT,
                module,
                pName: c"main".as_ptr(),
                pSpecializationInfo: std::ptr::null(),
            },
            layout,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipeline = VK_NULL_HANDLE;
        let res = unsafe {
            (self.ctx.dev.create_compute_pipelines)(self.ctx.device, VK_NULL_HANDLE, 1, &info, std::ptr::null(), &mut pipeline)
        };
        unsafe { (self.ctx.dev.destroy_shader_module)(self.ctx.device, module, std::ptr::null()) };
        VkError::check("vkCreateComputePipelines(harness)", res)?;
        Ok(pipeline)
    }

    pub fn native(&self, spirv: &[u32], lanes: u32, seen: &[Seen]) -> Result<Native, VkError> {
        let ctx = self.ctx;
        if ctx.dev.cmd_push_descriptor_set_khr.is_none() {
            return Err(VkError::Unsupported("push descriptors".into()));
        }
        let bindings: Vec<VkDescriptorSetLayoutBinding> = seen
            .iter()
            .map(|s| VkDescriptorSetLayoutBinding {
                binding: s.binding,
                descriptorType: s.held.kind(),
                descriptorCount: 1,
                stageFlags: VK_SHADER_STAGE_COMPUTE_BIT,
                pImmutableSamplers: std::ptr::null(),
            })
            .collect();
        let set_info = VkDescriptorSetLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
            bindingCount: bindings.len() as u32,
            pBindings: bindings.as_ptr(),
        };
        let mut sets = VK_NULL_HANDLE;
        VkError::check("vkCreateDescriptorSetLayout(native)", unsafe {
            (ctx.dev.create_descriptor_set_layout)(ctx.device, &set_info, std::ptr::null(), &mut sets)
        })?;
        let layout_info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: 1,
            pSetLayouts: &sets,
            pushConstantRangeCount: 0,
            pPushConstantRanges: std::ptr::null(),
        };
        let mut layout = VK_NULL_HANDLE;
        VkError::check("vkCreatePipelineLayout(native)", unsafe {
            (ctx.dev.create_pipeline_layout)(ctx.device, &layout_info, std::ptr::null(), &mut layout)
        })?;
        let pipeline = self.build(spirv, lanes, layout, 0)?;
        Ok(Native { pipeline, layout, sets })
    }

    pub fn dispatch_native(&self, native: &Native, seen: &[Seen], groups: [u32; 3]) -> Result<(), VkError> {
        let ctx = self.ctx;
        let push = ctx.dev.cmd_push_descriptor_set_khr.ok_or_else(|| VkError::Unsupported("push descriptors".into()))?;
        let held = described(seen);
        let writes = written(seen, &held);
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            unsafe {
                (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, native.pipeline);
                push(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, native.layout, 0, writes.len() as u32, writes.as_ptr());
                (ctx.dev.cmd_dispatch)(cmd, groups[0], groups[1], groups[2]);
            }
            Ok(())
        })
    }

    pub fn time_title(
        &self,
        pipeline: VkPipeline,
        push: &[u32; 64],
        groups: [u32; 3],
        warmup: u32,
        iters: u32,
    ) -> Result<Vec<f64>, VkError> {
        self.time_compute(warmup, iters, |cmd| {
            self.record_title(cmd, pipeline, push, groups);
        })
    }

    pub fn time_native(
        &self,
        native: &Native,
        seen: &[Seen],
        groups: [u32; 3],
        warmup: u32,
        iters: u32,
    ) -> Result<Vec<f64>, VkError> {
        let push = self
            .ctx
            .dev
            .cmd_push_descriptor_set_khr
            .ok_or_else(|| VkError::Unsupported("push descriptors".into()))?;
        let held = described(seen);
        let writes = written(seen, &held);
        self.time_compute(warmup, iters, |cmd| unsafe {
            (self.ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, native.pipeline);
            push(
                cmd,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                native.layout,
                0,
                writes.len() as u32,
                writes.as_ptr(),
            );
            (self.ctx.dev.cmd_dispatch)(cmd, groups[0], groups[1], groups[2]);
        })
    }

    fn time_compute(
        &self,
        warmup: u32,
        iters: u32,
        mut emit: impl FnMut(VkCommandBuffer),
    ) -> Result<Vec<f64>, VkError> {
        if iters == 0 {
            return Ok(Vec::new());
        }
        let ctx = self.ctx;
        if ctx.compute_timestamp_valid_bits == 0 || ctx.timestamp_period_ns <= 0.0 {
            return Err(VkError::Unsupported(
                "compute queue does not support timestamps".into(),
            ));
        }
        let count = iters
            .checked_mul(2)
            .ok_or_else(|| VkError::InvalidArgument("too many timing iterations".into()))?;
        let pool_info = VkQueryPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            queryType: VK_QUERY_TYPE_TIMESTAMP,
            queryCount: count,
            pipelineStatistics: 0,
        };
        let mut pool = VK_NULL_HANDLE;
        VkError::check("vkCreateQueryPool(timestamp)", unsafe {
            (ctx.dev.create_query_pool)(ctx.device, &pool_info, std::ptr::null(), &mut pool)
        })?;
        let barrier = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            srcAccessMask: VK_ACCESS_2_MEMORY_WRITE_BIT,
            dstStageMask: VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
        };
        let dep = VkDependencyInfo {
            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            pNext: std::ptr::null(),
            dependencyFlags: 0,
            memoryBarrierCount: 1,
            pMemoryBarriers: &barrier,
            bufferMemoryBarrierCount: 0,
            pBufferMemoryBarriers: std::ptr::null(),
            imageMemoryBarrierCount: 0,
            pImageMemoryBarriers: std::ptr::null(),
        };
        let run = ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            unsafe { (ctx.dev.cmd_reset_query_pool)(cmd, pool, 0, count) };
            for _ in 0..warmup {
                emit(cmd);
                unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
            }
            for i in 0..iters {
                unsafe {
                    (ctx.dev.cmd_write_timestamp2)(
                        cmd,
                        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                        pool,
                        2 * i,
                    );
                }
                emit(cmd);
                unsafe {
                    (ctx.dev.cmd_write_timestamp2)(
                        cmd,
                        VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                        pool,
                        2 * i + 1,
                    );
                    (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep);
                }
            }
            Ok(())
        });
        let mut stamps = vec![0u64; count as usize];
        let read = run.and_then(|()| {
            VkError::check("vkGetQueryPoolResults(timestamp)", unsafe {
                (ctx.dev.get_query_pool_results)(
                    ctx.device,
                    pool,
                    0,
                    count,
                    stamps.len() * size_of::<u64>(),
                    stamps.as_mut_ptr().cast(),
                    size_of::<u64>() as u64,
                    VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT,
                )
            })
        });
        unsafe { (ctx.dev.destroy_query_pool)(ctx.device, pool, std::ptr::null()) };
        read?;
        let period = f64::from(ctx.timestamp_period_ns);
        let valid_mask = if ctx.compute_timestamp_valid_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << ctx.compute_timestamp_valid_bits) - 1
        };
        Ok(stamps
            .as_chunks::<2>().0.iter()
            .map(|pair| (pair[1].wrapping_sub(pair[0]) & valid_mask) as f64 * period)
            .collect())
    }

    pub fn destroy_native(&self, native: Native) {
        let ctx = self.ctx;
        unsafe {
            (ctx.dev.destroy_pipeline)(ctx.device, native.pipeline, std::ptr::null());
            (ctx.dev.destroy_pipeline_layout)(ctx.device, native.layout, std::ptr::null());
            (ctx.dev.destroy_descriptor_set_layout)(ctx.device, native.sets, std::ptr::null());
        }
    }

    pub fn bound_buffer(&self, bytes: usize) -> Result<VkBufferAlloc, VkError> {
        self.ctx.create_buffer(
            bytes.max(64) as u64,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT
                | VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT
                | VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )
    }

    pub fn texel_view(&self, buffer: &VkBufferAlloc, format: VkFormat, offset: u64, range: u64) -> Result<VkBufferView, VkError> {
        let ctx = self.ctx;
        let create: PFN_vkCreateBufferView = unsafe { load_device_fn(ctx.inst.get_device_proc_addr, ctx.device, c"vkCreateBufferView") }
            .ok_or_else(|| VkError::Unsupported("vkCreateBufferView".into()))?;
        let info = VkBufferViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_VIEW_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            buffer: buffer.buffer,
            format,
            offset,
            range,
        };
        let mut view = VK_NULL_HANDLE;
        VkError::check("vkCreateBufferView(harness)", unsafe { create(ctx.device, &info, std::ptr::null(), &mut view) })?;
        Ok(view)
    }

    pub fn destroy_texel_view(&self, view: VkBufferView) {
        let ctx = self.ctx;
        if let Some(destroy) = unsafe { load_device_fn::<PFN_vkDestroyBufferView>(ctx.inst.get_device_proc_addr, ctx.device, c"vkDestroyBufferView") } {
            unsafe { destroy(ctx.device, view, std::ptr::null()) };
        }
    }

    pub fn destroy(&self, pipeline: VkPipeline) {
        unsafe { (self.ctx.dev.destroy_pipeline)(self.ctx.device, pipeline, std::ptr::null()) };
    }

    pub fn buffer(&self, bytes: usize) -> Result<VkBufferAlloc, VkError> {
        self.ctx.create_buffer(
            bytes.max(64) as u64,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
        )
    }

    pub fn dispatch(&self, pipeline: VkPipeline, push: &[u32; PUSH_DWORDS as usize], waves: u32) -> Result<(), VkError> {
        let ctx = self.ctx;
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            unsafe {
                (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
                (ctx.dev.cmd_push_constants)(cmd, self.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 4 * PUSH_DWORDS, push.as_ptr().cast());
                (ctx.dev.cmd_dispatch)(cmd, waves, 1, 1);
            }
            Ok(())
        })
    }

    /// Runs `pipeline` once; its writes are visible to the host when this returns.
    pub fn dispatch_title(&self, pipeline: VkPipeline, push: &[u32; 64], groups: [u32; 3]) -> Result<(), VkError> {
        let ctx = self.ctx;
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            self.record_title(cmd, pipeline, push, groups);
            compute_to_host(ctx, cmd);
            Ok(())
        })
    }

    pub fn dispatch_title_readback(
        &self,
        pipeline: VkPipeline,
        push: &[u32; 64],
        groups: [u32; 3],
        set: VkDescriptorSet,
    ) -> Result<(), VkError> {
        let ctx = self.ctx;
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            unsafe {
                (ctx.dev.cmd_bind_descriptor_sets)(
                    cmd, VK_PIPELINE_BIND_POINT_COMPUTE, self.layout, 0, 1, &set, 0, std::ptr::null(),
                );
            }
            self.record_title(cmd, pipeline, push, groups);
            compute_to_host(ctx, cmd);
            Ok(())
        })
    }

    fn record_title(&self, cmd: VkCommandBuffer, pipeline: VkPipeline, push: &[u32; 64], groups: [u32; 3]) {
        let ctx = self.ctx;
        unsafe {
            (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
            (ctx.dev.cmd_push_constants)(cmd, self.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 256, push.as_ptr().cast());
            (ctx.dev.cmd_dispatch)(cmd, groups[0], groups[1], groups[2]);
        }
    }

    pub fn place(&self, runs: &[(u64, Vec<u8>)]) -> Result<(), VkError> {
        let memory = self.exportable(runs.iter().map(|r| r.1.len()).sum::<usize>().max(4096))?;
        let mut offset = 0u64;
        for (at, bytes) in runs {
            self.show(memory, offset, bytes.len(), *at)?;
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), *at as *mut u8, bytes.len()) };
            offset += bytes.len() as u64;
        }
        Ok(())
    }

    pub fn unplace(&self, at: u64, len: usize) -> Result<(), VkError> {
        let anchor = self.ctx.um_anchor()?;
        self.ctx.alias_unmap(anchor, at as *mut c_void, len as u64, 0)?;
        self.ctx.alias_bind(None, 0, len as u64, at as *mut c_void)
    }

    pub fn declare(&self, space: (u64, u64)) -> Result<(), VkError> {
        self.ctx.declare_identity_space(space.0 as usize, (space.1 - space.0) as usize, false).map(|_| ())
    }

    pub fn declare_with_bvh64(&self, space: (u64, u64)) -> Result<bool, VkError> {
        self.ctx.declare_identity_space(space.0 as usize, (space.1 - space.0) as usize, true)
    }

    fn exportable(&self, bytes: usize) -> Result<VkDeviceMemory, VkError> {
        let ctx = self.ctx;
        let kind = ctx
            .find_memory_type(
                u32::MAX,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
            )
            .ok_or_else(|| VkError::Unsupported("host-visible memory".into()))?;
        let export = VkExportMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            handleTypes: VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
        };
        let info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: (&raw const export).cast(),
            allocationSize: bytes as u64,
            memoryTypeIndex: kind,
        };
        let mut memory = VK_NULL_HANDLE;
        VkError::check("vkAllocateMemory(harness)", unsafe {
            (ctx.dev.allocate_memory)(ctx.device, &info, std::ptr::null(), &mut memory)
        })?;
        Ok(memory)
    }

    fn show(&self, memory: VkDeviceMemory, offset: u64, len: usize, at: u64) -> Result<(), VkError> {
        let out = self.ctx.alias_map(memory, offset, len as u64, at as *mut c_void, 0, VK_MEMORY_ALIAS_READ_WRITE_RADV)?;
        if out as u64 != at {
            return Err(VkError::InvalidArgument(format!("memory asked at {at:#x} landed at {:#x}", out as u64)));
        }
        // The tag reaches the CPU only in ABI 2; without this the card's walks read nothing
        // (`0x5a5a_5a5a`) at a range the harness placed here.
        self.ctx.alias_bind(Some(memory), offset, len as u64, at as *mut c_void)
    }

    pub fn repeat(&self, block: &[u8], span: (u64, u64), hole: (u64, u64)) -> Result<Background, VkError> {
        let memory = self.exportable(block.len())?;
        let mut at = span.0;
        let mut filled = false;
        while at < span.1 {
            if at < hole.0 || at >= hole.1 {
                self.show(memory, 0, block.len(), at)?;
                if !filled {
                    unsafe { std::ptr::copy_nonoverlapping(block.as_ptr(), at as *mut u8, block.len()) };
                    filled = true;
                }
            }
            at += block.len() as u64;
        }
        Ok(Background { memory, block: block.len() as u64 })
    }

    pub fn scatter(&self, base: u64, count: usize, slice: usize, span: u64, background: &Background) -> Result<Scattered, VkError> {
        let memory = self.exportable(count * slice)?;
        for k in 0..count {
            let at = base + k as u64 * span;
            self.show(memory, (k * slice) as u64, slice, at)?;
            let mut pad = at + slice as u64;
            let end = at + span;
            while pad < end {
                let offset = pad % background.block;
                let len = (background.block - offset).min(end - pad);
                self.show(background.memory, offset, len as usize, pad)?;
                pad += len;
            }
        }
        Ok(Scattered { base, slice, span, count })
    }

}

const DEPTH_STENCIL_STATE: VkStructureType = 25;
const TRIANGLE_LIST: u32 = 3;
const CLOCKWISE: u32 = 1;
pub const STAGE_TASK: VkFlags = 0x40;
pub const STAGE_MESH: VkFlags = 0x80;
pub const SAMPLED: VkImageLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct StencilFace {
    fail: u32,
    pass: u32,
    depth_fail: u32,
    compare: u32,
    compare_mask: u32,
    write_mask: u32,
    reference: u32,
}

#[repr(C)]
struct DepthState {
    kind: VkStructureType,
    next: *const c_void,
    flags: VkFlags,
    test: u32,
    write: u32,
    compare: u32,
    bounds: u32,
    stencil: u32,
    front: StencilFace,
    back: StencilFace,
    min: f32,
    max: f32,
}

pub struct Shader<'a> {
    pub stage: VkFlags,
    pub lanes: Option<u32>,
    pub words: &'a [u32],
}

pub struct Canvas {
    ctx: &'static VkContext,
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    kinds: Vec<Sampled>,
    colours: Vec<NativeImage>,
    depth: Option<NativeImage>,
    views: Vec<VkImageView>,
    back: Vec<VkBufferAlloc>,
}

impl Drop for Canvas {
    fn drop(&mut self) {
        for &view in &self.views {
            unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
        }
        for back in self.back.drain(..) {
            self.ctx.destroy_buffer_alloc(back);
        }
    }
}

#[derive(Clone, Copy)]
pub enum Call {
    Vertices { count: u32, instances: u32 },
    Mesh([u32; 3]),
}

pub enum Held<'a> {
    Uniform(&'a VkBufferAlloc),
    Storage(&'a VkBufferAlloc),
    Image(VkImageView),
    Written(VkImageView),
    Sampler(VkSampler),
    Texels(VkBufferView),
    WrittenTexels(VkBufferView),
    AccelerationStructure(VkAccelerationStructureKHR),
}

pub struct Seen<'a> {
    pub binding: u32,
    pub held: Held<'a>,
}

impl Held<'_> {
    fn kind(&self) -> VkDescriptorType {
        match self {
            Held::Uniform(_) => VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
            Held::Storage(_) => VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            Held::Image(_) => VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
            Held::Written(_) => VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
            Held::Sampler(_) => VK_DESCRIPTOR_TYPE_SAMPLER,
            Held::Texels(_) => VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER,
            Held::WrittenTexels(_) => VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,
            Held::AccelerationStructure(_) => VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR,
        }
    }
}

struct Described {
    buffers: Vec<VkDescriptorBufferInfo>,
    images: Vec<VkDescriptorImageInfo>,
    views: Vec<VkBufferView>,
    _as_handles: Box<[VkAccelerationStructureKHR]>,
    as_writes: Box<[VkWriteDescriptorSetAccelerationStructureKHR]>,
}

fn described(seen: &[Seen]) -> Described {
    let buffers = seen
        .iter()
        .map(|s| match s.held {
            Held::Uniform(b) | Held::Storage(b) => VkDescriptorBufferInfo { buffer: b.buffer, offset: 0, range: b.size },
            _ => VkDescriptorBufferInfo { buffer: VK_NULL_HANDLE, offset: 0, range: 0 },
        })
        .collect();
    let images = seen
        .iter()
        .map(|s| match s.held {
            Held::Image(view) => VkDescriptorImageInfo { sampler: VK_NULL_HANDLE, imageView: view, imageLayout: SAMPLED },
            Held::Written(view) => VkDescriptorImageInfo { sampler: VK_NULL_HANDLE, imageView: view, imageLayout: VK_IMAGE_LAYOUT_GENERAL },
            Held::Sampler(sampler) => VkDescriptorImageInfo { sampler, imageView: VK_NULL_HANDLE, imageLayout: VK_IMAGE_LAYOUT_UNDEFINED },
            _ => VkDescriptorImageInfo { sampler: VK_NULL_HANDLE, imageView: VK_NULL_HANDLE, imageLayout: VK_IMAGE_LAYOUT_UNDEFINED },
        })
        .collect();
    let views = seen
        .iter()
        .map(|s| match s.held {
            Held::Texels(view) | Held::WrittenTexels(view) => view,
            _ => VK_NULL_HANDLE,
        })
        .collect();
    let as_handles: Box<[VkAccelerationStructureKHR]> = seen
        .iter()
        .map(|s| match s.held {
            Held::AccelerationStructure(handle) => handle,
            _ => VK_NULL_HANDLE,
        })
        .collect();
    let as_writes: Box<[VkWriteDescriptorSetAccelerationStructureKHR]> = (0..seen.len())
        .map(|k| VkWriteDescriptorSetAccelerationStructureKHR {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET_ACCELERATION_STRUCTURE_KHR,
            pNext: std::ptr::null(),
            accelerationStructureCount: 1,
            pAccelerationStructures: &as_handles[k],
        })
        .collect();
    Described { buffers, images, views, _as_handles: as_handles, as_writes }
}

fn written(seen: &[Seen], held: &Described) -> Vec<VkWriteDescriptorSet> {
    seen.iter()
        .enumerate()
        .map(|(k, s)| {
            let is_as = matches!(s.held, Held::AccelerationStructure(_));
            VkWriteDescriptorSet {
                sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                pNext: if is_as { (&raw const held.as_writes[k]).cast() } else { std::ptr::null() },
                dstSet: VK_NULL_HANDLE,
                dstBinding: s.binding,
                dstArrayElement: 0,
                descriptorCount: 1,
                descriptorType: s.held.kind(),
                pImageInfo: &held.images[k],
                pBufferInfo: &held.buffers[k],
                pTexelBufferView: &held.views[k],
            }
        })
        .collect()
}

pub struct Drawn {
    pipeline: VkPipeline,
    layout: VkPipelineLayout,
    sets: VkDescriptorSetLayout,
}

type DrawMeshTasks = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32);

#[derive(Clone, Copy, PartialEq)]
enum Sampled {
    Float,
    Unsigned,
    Signed,
}

impl Sampled {
    fn of(dxgi: u32) -> Self {
        match dxgi {
            3 | 12 | 30 | 42 => Sampled::Unsigned,
            4 | 14 => Sampled::Signed,
            _ => Sampled::Float,
        }
    }
}

fn every_sample(kind: Sampled, width: u32, samples: u32) -> Vec<u32> {
    let mut w = vec![0x0723_0203, 0x0001_0300, 0, 41, 0];
    let mut op = |code: u32, args: &[u32]| {
        w.push(((args.len() as u32 + 1) << 16) | code);
        w.extend_from_slice(args);
    };
    let sampled = match kind {
        Sampled::Float => 5,
        Sampled::Unsigned => 3,
        Sampled::Signed => 4,
    };
    op(17, &[1]);
    op(14, &[0, 1]);
    op(15, &[5, 23, 0x6e69_616d, 0, 19]);
    op(16, &[23, 17, 64, 1, 1]);
    op(71, &[19, 11, 28]);
    op(71, &[13, 34, 0]);
    op(71, &[13, 33, 0]);
    op(71, &[17, 34, 0]);
    op(71, &[17, 33, 1]);
    op(71, &[14, 6, 16]);
    op(71, &[15, 2]);
    op(72, &[15, 0, 35, 0]);
    op(19, &[1]);
    op(33, &[2, 1]);
    op(21, &[3, 32, 0]);
    op(21, &[4, 32, 1]);
    op(22, &[5, 32]);
    let vector = if kind == Sampled::Unsigned { 8 } else { 7 };
    if vector == 7 {
        op(23, &[7, sampled, 4]);
    }
    op(23, &[8, 3, 4]);
    op(23, &[9, 3, 3]);
    op(23, &[10, 4, 2]);
    op(25, &[11, sampled, 1, 0, 0, 1, 1, 0]);
    op(32, &[12, 0, 11]);
    op(59, &[12, 13, 0]);
    op(29, &[14, 8]);
    op(30, &[15, 14]);
    op(32, &[16, 12, 15]);
    op(59, &[16, 17, 12]);
    op(32, &[18, 1, 9]);
    op(59, &[18, 19, 1]);
    op(32, &[20, 12, 8]);
    op(43, &[3, 21, 0]);
    op(43, &[3, 22, width]);
    op(43, &[3, 37, samples]);
    op(54, &[1, 23, 0, 2]);
    op(248, &[24]);
    op(61, &[9, 25, 19]);
    op(81, &[3, 26, 25, 0]);
    op(81, &[3, 27, 25, 1]);
    op(137, &[3, 28, 26, 22]);
    op(134, &[3, 29, 26, 22]);
    op(124, &[4, 30, 28]);
    op(124, &[4, 31, 29]);
    op(80, &[10, 32, 30, 31]);
    op(124, &[4, 33, 27]);
    op(61, &[11, 34, 13]);
    op(95, &[vector, 35, 34, 32, 0x40, 33]);
    let stored = if kind == Sampled::Unsigned {
        35
    } else {
        op(124, &[8, 36, 35]);
        36
    };
    op(132, &[3, 38, 26, 37]);
    op(128, &[3, 39, 38, 27]);
    op(65, &[20, 40, 17, 21, 39]);
    op(62, &[40, stored]);
    op(253, &[]);
    op(56, &[]);
    w
}

impl Runner {
    pub fn canvas(&self, colours: &[u32], depth: Option<u32>, width: u32, height: u32) -> Result<Canvas, VkError> {
        self.sampled_canvas(colours, depth, width, height, 1)
    }

    pub fn sampled_canvas(&self, colours: &[u32], depth: Option<u32>, width: u32, height: u32, samples: u32) -> Result<Canvas, VkError> {
        let ctx = self.ctx;
        let samples = samples.max(1);
        let kinds = colours.iter().map(|&f| Sampled::of(f)).chain(depth.map(|_| Sampled::Float)).collect();
        let mut canvas = Canvas { ctx, width, height, samples, kinds, colours: Vec::new(), depth: None, views: Vec::new(), back: Vec::new() };
        let whole = |aspect: VkFlags| VkImageSubresourceRange { aspectMask: aspect, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };
        let back = |element: u32| {
            if samples > 1 {
                self.bound_buffer((width * height * samples * 16) as usize)
            } else {
                self.read_back(u64::from(width * height * element))
            }
        };
        for &format in colours {
            let image = NativeImage::create(ctx, NativeImageDesc { samples, ..NativeImageDesc::render_target(format, width, height) })?;
            canvas.back.push(back(image.format_info.element_bytes)?);
            canvas.views.push(image.create_custom_view(
                VK_IMAGE_VIEW_TYPE_2D,
                image.format_info.vk_format,
                VkComponentMapping::default(),
                whole(VK_IMAGE_ASPECT_COLOR_BIT),
            )?);
            canvas.colours.push(image);
        }
        if let Some(format) = depth {
            let image = NativeImage::create(ctx, NativeImageDesc { samples, ..NativeImageDesc::depth_stencil(format, width, height) })?;
            canvas.back.push(back(4)?);
            canvas.views.push(image.create_custom_view(
                VK_IMAGE_VIEW_TYPE_2D,
                image.format_info.vk_format,
                VkComponentMapping::default(),
                whole(image.format_info.aspect_mask()),
            )?);
            canvas.depth = Some(image);
        }
        Ok(canvas)
    }

    fn read_back(&self, bytes: u64) -> Result<VkBufferAlloc, VkError> {
        self.ctx.create_buffer(
            bytes,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        )
    }

    pub fn texture(&self, desc: NativeImageDesc, texels: &[u8]) -> Result<NativeImage, VkError> {
        self.upload(desc, texels, false)
    }

    pub fn written(&self, desc: NativeImageDesc, texels: &[u8]) -> Result<NativeImage, VkError> {
        self.upload(desc, texels, true)
    }

    fn upload(&self, desc: NativeImageDesc, texels: &[u8], storage: bool) -> Result<NativeImage, VkError> {
        let ctx = self.ctx;
        let (queue, layout, stage, access) = if storage {
            (
                ctx.compute_queue(),
                VK_IMAGE_LAYOUT_GENERAL,
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                VK_ACCESS_2_SHADER_STORAGE_READ_BIT | VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            )
        } else {
            (ctx.graphics_queue(), SAMPLED, VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT, VK_ACCESS_2_SHADER_SAMPLED_READ_BIT)
        };
        let image = NativeImage::create(ctx, desc)?;
        let aspect = image.format_info.aspect_mask();
        let staging = self.read_back(texels.len().max(64) as u64)?;
        unsafe { std::ptr::copy_nonoverlapping(texels.as_ptr(), staging.mapped, texels.len()) };
        let element = u64::from(image.format_info.element_bytes);
        let mut regions = Vec::new();
        let mut offset = 0u64;
        for mip in 0..desc.mip_levels {
            let (w, h, d) = image.mip_extent(mip);
            regions.push(VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: offset,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: aspect,
                    mipLevel: mip,
                    baseArrayLayer: 0,
                    layerCount: desc.array_layers,
                },
                imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                imageExtent: VkExtent3D { width: w, height: h, depth: d },
            });
            offset += u64::from(w) * u64::from(h) * u64::from(d) * u64::from(desc.array_layers) * element;
        }
        if offset as usize > texels.len() {
            ctx.destroy_buffer_alloc(staging);
            return Err(VkError::InvalidArgument(format!("a texture of {offset} bytes given {}", texels.len())));
        }
        let copied = ctx.submit_one_shot(queue, |cmd| {
            super::cmd_transition_image(
                ctx,
                cmd,
                image.image,
                aspect,
                VK_IMAGE_LAYOUT_UNDEFINED,
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                VK_PIPELINE_STAGE_2_NONE,
                VK_ACCESS_2_NONE,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
            );
            let copy = VkCopyBufferToImageInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                pNext: std::ptr::null(),
                srcBuffer: staging.buffer,
                dstImage: image.image,
                dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                regionCount: regions.len() as u32,
                pRegions: regions.as_ptr(),
            };
            unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy) };
            super::cmd_transition_image(
                ctx,
                cmd,
                image.image,
                aspect,
                VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                layout,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
                stage,
                access,
            );
            Ok(())
        });
        ctx.destroy_buffer_alloc(staging);
        copied.map(|()| image)
    }

    pub fn read_image(&self, image: &NativeImage) -> Result<Vec<u8>, VkError> {
        let ctx = self.ctx;
        let (w, h, d) = image.mip_extent(0);
        let bytes = u64::from(w) * u64::from(h) * u64::from(d) * u64::from(image.format_info.element_bytes);
        let back = self.read_back(bytes)?;
        let aspect = image.format_info.aspect_mask();
        let copied = ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            super::cmd_transition_image(
                ctx,
                cmd,
                image.image,
                aspect,
                VK_IMAGE_LAYOUT_GENERAL,
                VK_IMAGE_LAYOUT_GENERAL,
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_READ_BIT,
            );
            let region = VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: 0,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers { aspectMask: aspect, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
                imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                imageExtent: VkExtent3D { width: w, height: h, depth: d },
            };
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: image.image,
                srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                dstBuffer: back.buffer,
                regionCount: 1,
                pRegions: &region,
            };
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
            Ok(())
        });
        let out = copied.map(|()| unsafe { std::slice::from_raw_parts(back.mapped, bytes as usize) }.to_vec());
        ctx.destroy_buffer_alloc(back);
        out
    }

    pub fn drawn_title(&self, stages: &[Shader], canvas: &Canvas) -> Result<Drawn, VkError> {
        let range = VkPushConstantRange { stageFlags: VK_SHADER_STAGE_ALL, offset: 0, size: 256 };
        self.drawn(stages, canvas, &[], Some(range))
    }

    pub fn drawn_native(&self, stages: &[Shader], canvas: &Canvas, seen: &[Seen]) -> Result<Drawn, VkError> {
        if self.ctx.dev.cmd_push_descriptor_set_khr.is_none() {
            return Err(VkError::Unsupported("push descriptors".into()));
        }
        self.drawn(stages, canvas, seen, None)
    }

    fn drawn(&self, stages: &[Shader], canvas: &Canvas, seen: &[Seen], push: Option<VkPushConstantRange>) -> Result<Drawn, VkError> {
        let ctx = self.ctx;
        let mut sets = VK_NULL_HANDLE;
        if push.is_none() {
            let bindings: Vec<VkDescriptorSetLayoutBinding> = seen
                .iter()
                .map(|s| VkDescriptorSetLayoutBinding {
                    binding: s.binding,
                    descriptorType: s.held.kind(),
                    descriptorCount: 1,
                    stageFlags: VK_SHADER_STAGE_ALL,
                    pImmutableSamplers: std::ptr::null(),
                })
                .collect();
            let info = VkDescriptorSetLayoutCreateInfo {
                sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT,
                bindingCount: bindings.len() as u32,
                pBindings: bindings.as_ptr(),
            };
            VkError::check("vkCreateDescriptorSetLayout(drawn)", unsafe {
                (ctx.dev.create_descriptor_set_layout)(ctx.device, &info, std::ptr::null(), &mut sets)
            })?;
        }
        let info = VkPipelineLayoutCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            setLayoutCount: u32::from(push.is_none()),
            pSetLayouts: &sets,
            pushConstantRangeCount: u32::from(push.is_some()),
            pPushConstantRanges: push.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
        };
        let mut layout = VK_NULL_HANDLE;
        VkError::check("vkCreatePipelineLayout(drawn)", unsafe {
            (ctx.dev.create_pipeline_layout)(ctx.device, &info, std::ptr::null(), &mut layout)
        })?;
        let mut drawn = Drawn { pipeline: VK_NULL_HANDLE, layout, sets };
        match self.graphics(stages, canvas, layout) {
            Ok(pipeline) => {
                drawn.pipeline = pipeline;
                Ok(drawn)
            }
            Err(why) => {
                self.destroy_drawn(drawn);
                Err(why)
            }
        }
    }

    fn graphics(&self, stages: &[Shader], canvas: &Canvas, layout: VkPipelineLayout) -> Result<VkPipeline, VkError> {
        let ctx = self.ctx;
        let props = &ctx.subgroup_size_props;
        let mut modules = Vec::new();
        let mut sizes = Vec::with_capacity(stages.len());
        for shader in stages {
            let lanes = shader.lanes.filter(|&lanes| {
                ctx.subgroup_size_control
                    && props.requiredSubgroupSizeStages & shader.stage != 0
                    && lanes >= props.minSubgroupSize
                    && lanes <= props.maxSubgroupSize
            });
            sizes.push(lanes.map(|lanes| VkPipelineShaderStageRequiredSubgroupSizeCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO,
                pNext: std::ptr::null(),
                requiredSubgroupSize: lanes,
            }));
        }
        let mut infos = Vec::with_capacity(stages.len());
        let mut failed = None;
        for (shader, size) in stages.iter().zip(&sizes) {
            let module_info = VkShaderModuleCreateInfo {
                sType: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                codeSize: shader.words.len() * 4,
                pCode: shader.words.as_ptr(),
            };
            let mut module = VK_NULL_HANDLE;
            let res = unsafe { (ctx.dev.create_shader_module)(ctx.device, &module_info, std::ptr::null(), &mut module) };
            if res != VK_SUCCESS {
                failed = Some(VkError::Vulkan("vkCreateShaderModule(drawn)", res));
                break;
            }
            modules.push(module);
            infos.push(VkPipelineShaderStageCreateInfo {
                sType: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                pNext: size.as_ref().map_or(std::ptr::null(), |s| std::ptr::from_ref(s).cast()),
                flags: 0,
                stage: shader.stage,
                module,
                pName: c"main".as_ptr(),
                pSpecializationInfo: std::ptr::null(),
            });
        }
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
            topology: TRIANGLE_LIST,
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
            frontFace: CLOCKWISE,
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
            rasterizationSamples: canvas.samples,
            sampleShadingEnable: VK_FALSE,
            minSampleShading: 0.0,
            pSampleMask: std::ptr::null(),
            alphaToCoverageEnable: VK_FALSE,
            alphaToOneEnable: VK_FALSE,
        };
        let depth = DepthState {
            kind: DEPTH_STENCIL_STATE,
            next: std::ptr::null(),
            flags: 0,
            test: u32::from(canvas.depth.is_some()),
            write: u32::from(canvas.depth.is_some()),
            compare: VK_COMPARE_OP_LESS,
            bounds: VK_FALSE,
            stencil: VK_FALSE,
            front: StencilFace::default(),
            back: StencilFace::default(),
            min: 0.0,
            max: 1.0,
        };
        let attachments: Vec<VkPipelineColorBlendAttachmentState> = canvas
            .colours
            .iter()
            .map(|_| VkPipelineColorBlendAttachmentState {
                blendEnable: VK_FALSE,
                srcColorBlendFactor: 1,
                dstColorBlendFactor: 0,
                colorBlendOp: 0,
                srcAlphaBlendFactor: 1,
                dstAlphaBlendFactor: 0,
                alphaBlendOp: 0,
                colorWriteMask: VK_COLOR_COMPONENT_RGBA,
            })
            .collect();
        let blend = VkPipelineColorBlendStateCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            logicOpEnable: VK_FALSE,
            logicOp: 0,
            attachmentCount: attachments.len() as u32,
            pAttachments: attachments.as_ptr(),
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
        let formats: Vec<VkFormat> = canvas.colours.iter().map(|c| c.format_info.vk_format).collect();
        let rendering = VkPipelineRenderingCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
            pNext: std::ptr::null(),
            viewMask: 0,
            colorAttachmentCount: formats.len() as u32,
            pColorAttachmentFormats: formats.as_ptr(),
            depthAttachmentFormat: canvas.depth.as_ref().map_or(VK_FORMAT_UNDEFINED, |d| d.format_info.vk_format),
            stencilAttachmentFormat: VK_FORMAT_UNDEFINED,
        };
        let mesh = stages.iter().any(|s| s.stage == STAGE_MESH);
        let info = VkGraphicsPipelineCreateInfo {
            sType: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            pNext: (&raw const rendering).cast(),
            flags: 0,
            stageCount: infos.len() as u32,
            pStages: infos.as_ptr(),
            pVertexInputState: if mesh { std::ptr::null() } else { &vertex_input },
            pInputAssemblyState: if mesh { std::ptr::null() } else { &assembly },
            pTessellationState: std::ptr::null(),
            pViewportState: &viewport,
            pRasterizationState: &raster,
            pMultisampleState: &multisample,
            pDepthStencilState: (&raw const depth).cast(),
            pColorBlendState: &blend,
            pDynamicState: &dynamic,
            layout,
            renderPass: VK_NULL_HANDLE,
            subpass: 0,
            basePipelineHandle: VK_NULL_HANDLE,
            basePipelineIndex: -1,
        };
        let mut pipeline = VK_NULL_HANDLE;
        let res = match failed {
            Some(why) => Err(why),
            None => VkError::check("vkCreateGraphicsPipelines(drawn)", unsafe {
                (ctx.dev.create_graphics_pipelines)(ctx.device, VK_NULL_HANDLE, 1, &info, std::ptr::null(), &mut pipeline)
            }),
        };
        for module in modules {
            unsafe { (ctx.dev.destroy_shader_module)(ctx.device, module, std::ptr::null()) };
        }
        res.map(|()| pipeline)
    }

    pub fn destroy_drawn(&self, drawn: Drawn) {
        let ctx = self.ctx;
        unsafe {
            if drawn.pipeline != VK_NULL_HANDLE {
                (ctx.dev.destroy_pipeline)(ctx.device, drawn.pipeline, std::ptr::null());
            }
            (ctx.dev.destroy_pipeline_layout)(ctx.device, drawn.layout, std::ptr::null());
            if drawn.sets != VK_NULL_HANDLE {
                (ctx.dev.destroy_descriptor_set_layout)(ctx.device, drawn.sets, std::ptr::null());
            }
        }
    }

    pub fn draw(&self, drawn: &Drawn, canvas: &Canvas, push: Option<&[u32; 64]>, seen: &[Seen], call: &Call) -> Result<Vec<Vec<u8>>, VkError> {
        let ctx = self.ctx;
        let mesh_tasks: Option<DrawMeshTasks> = unsafe { load_device_fn(ctx.inst.get_device_proc_addr, ctx.device, c"vkCmdDrawMeshTasksEXT") };
        if matches!(call, Call::Mesh(_)) && mesh_tasks.is_none() {
            return Err(VkError::Unsupported("mesh shaders".into()));
        }
        let held = described(seen);
        let writes = written(seen, &held);
        let area = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: canvas.width, height: canvas.height } };
        let turned = VkViewport { x: 0.0, y: canvas.height as f32, width: canvas.width as f32, height: -(canvas.height as f32), minDepth: 0.0, maxDepth: 1.0 };
        let attachment = |view: VkImageView, layout: VkImageLayout, clear: f32| VkRenderingAttachmentInfo {
            sType: VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
            pNext: std::ptr::null(),
            imageView: view,
            imageLayout: layout,
            resolveMode: VK_RESOLVE_MODE_NONE,
            resolveImageView: VK_NULL_HANDLE,
            resolveImageLayout: VK_IMAGE_LAYOUT_UNDEFINED,
            loadOp: VK_ATTACHMENT_LOAD_OP_CLEAR,
            storeOp: VK_ATTACHMENT_STORE_OP_STORE,
            clearValue: VkClearValue { color: [clear, 0.0, 0.0, 0.0] },
        };
        let colours: Vec<VkRenderingAttachmentInfo> =
            canvas.views[..canvas.colours.len()].iter().map(|&view| attachment(view, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, 0.0)).collect();
        let depth = canvas.depth.as_ref().map(|_| attachment(canvas.views[canvas.colours.len()], VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL, 1.0));
        let rendering = VkRenderingInfo {
            sType: VK_STRUCTURE_TYPE_RENDERING_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            renderArea: area,
            layerCount: 1,
            viewMask: 0,
            colorAttachmentCount: colours.len() as u32,
            pColorAttachments: colours.as_ptr(),
            pDepthAttachment: depth.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            pStencilAttachment: std::ptr::null(),
        };
        let all: Vec<(&NativeImage, VkFlags, VkImageLayout, &VkBufferAlloc)> = canvas
            .colours
            .iter()
            .map(|c| (c, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL))
            .chain(canvas.depth.iter().map(|d| (d, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL)))
            .zip(&canvas.back)
            .map(|((image, aspect, layout), back)| (image, aspect, layout, back))
            .collect();
        if canvas.samples > 1 && !(canvas.width * canvas.height).is_multiple_of(64) {
            return Err(VkError::InvalidArgument(format!("multisampled targets of {}x{} texels, not a multiple of 64", canvas.width, canvas.height)));
        }
        let mut fetches: Vec<(Native, Vec<Seen>)> = Vec::new();
        for (k, (&(_, _, _, back), &kind)) in all.iter().zip(&canvas.kinds).enumerate().filter(|_| canvas.samples > 1) {
            let seen = vec![Seen { binding: 0, held: Held::Image(canvas.views[k]) }, Seen { binding: 1, held: Held::Storage(back) }];
            match self.native(&every_sample(kind, canvas.width, canvas.samples), 64, &seen) {
                Ok(native) => fetches.push((native, seen)),
                Err(why) => {
                    fetches.into_iter().for_each(|(native, _)| self.destroy_native(native));
                    return Err(why);
                }
            }
        }
        let drawn = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            for &(image, _, layout, _) in &all {
                super::cmd_transition_image(
                    ctx,
                    cmd,
                    image.image,
                    image.format_info.aspect_mask(),
                    VK_IMAGE_LAYOUT_UNDEFINED,
                    layout,
                    VK_PIPELINE_STAGE_2_NONE,
                    VK_ACCESS_2_NONE,
                    VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
                    VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
                );
            }
            unsafe {
                (ctx.dev.cmd_begin_rendering)(cmd, &rendering);
                (ctx.dev.cmd_set_viewport)(cmd, 0, 1, &turned);
                (ctx.dev.cmd_set_scissor)(cmd, 0, 1, &area);
                (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, drawn.pipeline);
                if let Some(push) = push {
                    (ctx.dev.cmd_push_constants)(cmd, drawn.layout, VK_SHADER_STAGE_ALL, 0, 256, push.as_ptr().cast());
                }
                if let (false, Some(f)) = (writes.is_empty(), ctx.dev.cmd_push_descriptor_set_khr) {
                    f(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, drawn.layout, 0, writes.len() as u32, writes.as_ptr());
                }
                match (*call, mesh_tasks) {
                    (Call::Vertices { count, instances }, _) => (ctx.dev.cmd_draw)(cmd, count, instances, 0, 0),
                    (Call::Mesh([x, y, z]), Some(f)) => f(cmd, x, y, z),
                    (Call::Mesh(_), None) => {}
                }
                (ctx.dev.cmd_end_rendering)(cmd);
            }
            if !fetches.is_empty() {
                for &(image, _, layout, _) in &all {
                    super::cmd_transition_image(
                        ctx,
                        cmd,
                        image.image,
                        image.format_info.aspect_mask(),
                        layout,
                        SAMPLED,
                        VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
                        VK_ACCESS_2_MEMORY_WRITE_BIT,
                        VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                        VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
                    );
                }
                let push = ctx.dev.cmd_push_descriptor_set_khr.ok_or_else(|| VkError::Unsupported("push descriptors".into()))?;
                for (native, seen) in &fetches {
                    let held = described(seen);
                    let writes = written(seen, &held);
                    unsafe {
                        (ctx.dev.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, native.pipeline);
                        push(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, native.layout, 0, writes.len() as u32, writes.as_ptr());
                        (ctx.dev.cmd_dispatch)(cmd, canvas.width * canvas.height / 64, canvas.samples, 1);
                    }
                }
                compute_to_host(ctx, cmd);
                return Ok(());
            }
            for &(image, aspect, layout, back) in &all {
                super::cmd_transition_image(
                    ctx,
                    cmd,
                    image.image,
                    image.format_info.aspect_mask(),
                    layout,
                    VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
                    VK_ACCESS_2_MEMORY_WRITE_BIT,
                    VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                    VK_ACCESS_2_TRANSFER_READ_BIT,
                );
                let region = VkBufferImageCopy2 {
                    sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                    pNext: std::ptr::null(),
                    bufferOffset: 0,
                    bufferRowLength: 0,
                    bufferImageHeight: 0,
                    imageSubresource: VkImageSubresourceLayers { aspectMask: aspect, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
                    imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
                    imageExtent: VkExtent3D { width: canvas.width, height: canvas.height, depth: 1 },
                };
                let copy = VkCopyImageToBufferInfo2 {
                    sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                    pNext: std::ptr::null(),
                    srcImage: image.image,
                    srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                    dstBuffer: back.buffer,
                    regionCount: 1,
                    pRegions: &region,
                };
                unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
            }
            Ok(())
        });
        fetches.into_iter().for_each(|(native, _)| self.destroy_native(native));
        drawn?;
        Ok(canvas.back.iter().map(|b| unsafe { std::slice::from_raw_parts(b.mapped, b.size as usize) }.to_vec()).collect())
    }
}
