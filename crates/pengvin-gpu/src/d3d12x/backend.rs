#![allow(dead_code, clippy::too_many_arguments)]
use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::frame::{CompositionClock, CompositionQuery};
use pengvin_probe::{Condvar, Mutex};
use smallvec::SmallVec;

use crate::vk::ffi::VkPhysicalDeviceSubgroupSizeControlProperties;
use crate::vk::ffi::VkShaderEXT;

static COMPILE_GATE: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

struct SharedCompileGate {
    active: usize,
    inline_waiting: usize,
}

static SHARED_COMPILE_GATE: (Mutex<SharedCompileGate>, Condvar) = (
    Mutex::new(SharedCompileGate {
        active: 0,
        inline_waiting: 0,
    }),
    Condvar::new(),
);

enum CompilePermit {
    InlineOnly,
    SharedPriority,
}

static COMPILE_LIMIT: AtomicUsize = AtomicUsize::new(0);

#[doc(hidden)]
pub fn set_compile_concurrency(n: usize) {
    COMPILE_LIMIT.store(n.max(1), Ordering::Relaxed);
}

pub(crate) fn compile_limit_override() -> usize {
    COMPILE_LIMIT.load(Ordering::Relaxed)
}

pub(crate) fn compile_policy() -> crate::vk::host::CompilePolicy {
    BACKEND
        .get()
        .and_then(|b| b.as_ref().ok())
        .map_or_else(
            crate::vk::host::CompilePolicy::free,
            |vk| vk.ctx.host().compile,
        )
}

pub(crate) fn texture_sweep_policy() -> Option<crate::vk::host::TextureSweepPolicy> {
    BACKEND
        .get()
        .and_then(|b| b.as_ref().ok())
        .and_then(|vk| vk.ctx.host().texture_sweep)
}

fn acquire_compile_permit(policy: crate::vk::host::CompilePolicy) -> Option<CompilePermit> {
    if policy.shared_compile_gate {
        let limit = policy.shared_limit(
            crate::d3d12x::compiler::host_threads(),
            crate::d3d12x::compiler::is_full_width(),
            COMPILE_LIMIT.load(Ordering::Relaxed),
        );
        let on_worker = crate::d3d12x::compiler::on_worker();
        let mut g = SHARED_COMPILE_GATE
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !on_worker {
            g.inline_waiting += 1;
            while g.active >= limit {
                g = SHARED_COMPILE_GATE
                    .1
                    .wait(g)
                    .unwrap_or_else(|e| e.into_inner());
            }
            g.inline_waiting = g.inline_waiting.saturating_sub(1);
        } else {
            while g.active >= limit || g.inline_waiting > 0 {
                g = SHARED_COMPILE_GATE
                    .1
                    .wait(g)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
        g.active += 1;
        return Some(CompilePermit::SharedPriority);
    }
    if crate::d3d12x::compiler::on_worker() {
        return None;
    }
    let mut active = COMPILE_GATE.0.lock().unwrap_or_else(|e| e.into_inner());
    let limit = match COMPILE_LIMIT.load(Ordering::Relaxed) {
        0 => crate::d3d12x::compiler::inline_limit(),
        n => n,
    };
    while *active >= limit {
        active = COMPILE_GATE.1.wait(active).unwrap_or_else(|e| e.into_inner());
    }
    *active += 1;
    Some(CompilePermit::InlineOnly)
}

impl Drop for CompilePermit {
    fn drop(&mut self) {
        match self {
            CompilePermit::InlineOnly => {
                let mut active = COMPILE_GATE.0.lock().unwrap_or_else(|e| e.into_inner());
                *active = active.saturating_sub(1);
                COMPILE_GATE.1.notify_one();
            }
            CompilePermit::SharedPriority => {
                let mut g = SHARED_COMPILE_GATE
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                g.active = g.active.saturating_sub(1);
                if g.inline_waiting > 0 {
                    SHARED_COMPILE_GATE.1.notify_all();
                } else {
                    SHARED_COMPILE_GATE.1.notify_one();
                }
            }
        }
    }
}


pub(crate) type VkDevice = usize;
pub(crate) type VkQueue = usize;
pub(crate) type VkCommandBuffer = usize;
pub(crate) type VkCommandPool = u64;
pub(crate) type VkSemaphore = u64;
pub(crate) type VkBuffer = u64;
pub(crate) type VkImage = u64;
pub(crate) type VkImageView = u64;
pub(crate) type VkSampler = u64;
pub(crate) type VkShaderModule = u64;
pub(crate) type VkPipeline = u64;
pub(crate) type VkPipelineLayout = u64;
pub(crate) type VkPipelineCache = u64;
pub(crate) type VkDeviceMemory = u64;
pub(crate) type VkQueryPool = u64;
pub(crate) type VkResult = i32;
pub(crate) type VkFormat = u32;
pub(crate) type VkImageLayout = u32;
pub(crate) type VkPipelineStageFlags2 = u64;
pub(crate) type VkAccessFlags2 = u64;

pub(crate) const VK_SUCCESS: VkResult = 0;
pub(crate) const VK_TIMEOUT: VkResult = 2;
pub(crate) const VK_PIPELINE_COMPILE_REQUIRED: VkResult = crate::vk::ffi::VK_PIPELINE_COMPILE_REQUIRED;
pub(crate) const VK_NULL_HANDLE: u64 = 0;

pub(crate) const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: u32 = 39;
pub(crate) const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
pub(crate) const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
pub(crate) const VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO: u32 = 9;
pub(crate) const VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO: u32 = 1_000_207_002;
pub(crate) const VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO: u32 = 1_000_207_004;
pub(crate) const VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO: u32 = 1_000_207_005;
pub(crate) const VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO: u32 = 16;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO: u32 = 17;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO: u32 = 19;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO: u32 = 20;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO: u32 = 22;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO: u32 = 23;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO: u32 = 24;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO: u32 = 25;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO: u32 = 26;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO: u32 = 27;
pub(crate) const VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO: u32 = 28;
pub(crate) const VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO: u32 = 29;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
pub(crate) const VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO: u32 = 31;
pub(crate) const VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO: u32 = 14;
pub(crate) const VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO: u32 = 15;
pub(crate) const VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO: u32 = 12;
pub(crate) const VK_STRUCTURE_TYPE_RENDERING_INFO: u32 = 1_000_044_000;
pub(crate) const VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO: u32 = 1_000_044_001;
pub(crate) const VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO: u32 = 1_000_044_002;
pub(crate) const VK_STRUCTURE_TYPE_MEMORY_BARRIER_2: u32 = 1_000_314_000;
pub(crate) const VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2: u32 = 1_000_314_001;
pub(crate) const VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2: u32 = 1_000_314_002;
pub(crate) const VK_STRUCTURE_TYPE_DEPENDENCY_INFO: u32 = 1_000_314_003;
pub(crate) const VK_STRUCTURE_TYPE_SUBMIT_INFO_2: u32 = 1_000_314_004;
pub(crate) const VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO: u32 = 1_000_314_005;
pub(crate) const VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO: u32 = 1_000_314_006;
pub(crate) const VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT: u32 = 1_000_316_004;
pub(crate) const VK_STRUCTURE_TYPE_DESCRIPTOR_ADDRESS_INFO_EXT: u32 = 1_000_316_003;
pub(crate) const VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO: u32 = 11;

pub(crate) const VK_COMMAND_POOL_CREATE_TRANSIENT_BIT: u32 = 1 << 0;
pub(crate) const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: u32 = 1 << 1;
pub(crate) const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
pub(crate) const VK_COMMAND_BUFFER_LEVEL_SECONDARY: u32 = 1;
pub(crate) const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: u32 = 1 << 0;
pub(crate) const VK_COMMAND_BUFFER_USAGE_SIMULTANEOUS_USE_BIT: u32 = 1 << 2;

pub(crate) const VK_PIPELINE_BIND_POINT_GRAPHICS: u32 = 0;
pub(crate) const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;

pub(crate) const VK_SHADER_STAGE_VERTEX_BIT: u32 = 0x0000_0001;
pub(crate) const VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT: u32 = 0x0000_0002;
pub(crate) const VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT: u32 = 0x0000_0004;
pub(crate) const VK_SHADER_STAGE_GEOMETRY_BIT: u32 = 0x0000_0008;
pub(crate) const VK_SHADER_STAGE_FRAGMENT_BIT: u32 = 0x0000_0010;
pub(crate) const VK_SHADER_STAGE_COMPUTE_BIT: u32 = 0x0000_0020;
pub(crate) const VK_SHADER_STAGE_ALL_GRAPHICS: u32 = 0x0000_001F;
pub(crate) const VK_SHADER_STAGE_ALL: u32 = 0x7FFF_FFFF;
pub(crate) const VK_SHADER_STAGE_TASK_BIT_EXT: u32 = 0x0000_0040;
pub(crate) const VK_SHADER_STAGE_MESH_BIT_EXT: u32 = 0x0000_0080;

pub(crate) const VK_DYNAMIC_STATE_DEPTH_BIAS: u32 = 3;
pub(crate) const VK_DYNAMIC_STATE_BLEND_CONSTANTS: u32 = 4;
pub(crate) const VK_DYNAMIC_STATE_DEPTH_BOUNDS: u32 = 5;
pub(crate) const VK_DYNAMIC_STATE_STENCIL_REFERENCE: u32 = 8;
pub(crate) const VK_DYNAMIC_STATE_CULL_MODE: u32 = 1_000_267_000;
pub(crate) const VK_DYNAMIC_STATE_FRONT_FACE: u32 = 1_000_267_001;
pub(crate) const VK_DYNAMIC_STATE_PRIMITIVE_TOPOLOGY: u32 = 1_000_267_002;
pub(crate) const VK_DYNAMIC_STATE_VIEWPORT_WITH_COUNT: u32 = 1_000_267_003;
pub(crate) const VK_DYNAMIC_STATE_SCISSOR_WITH_COUNT: u32 = 1_000_267_004;
pub(crate) const VK_DYNAMIC_STATE_VERTEX_INPUT_BINDING_STRIDE: u32 = 1_000_267_005;
pub(crate) const VK_DYNAMIC_STATE_DEPTH_BOUNDS_TEST_ENABLE: u32 = 1_000_267_009;
pub(crate) const VK_DYNAMIC_STATE_PRIMITIVE_RESTART_ENABLE: u32 = 1_000_377_004;
pub(crate) const VK_DYNAMIC_STATE_STENCIL_COMPARE_MASK: u32 = 6;
pub(crate) const VK_DYNAMIC_STATE_STENCIL_WRITE_MASK: u32 = 7;
pub(crate) const VK_DYNAMIC_STATE_DEPTH_TEST_ENABLE: u32 = 1_000_267_006;
pub(crate) const VK_DYNAMIC_STATE_DEPTH_WRITE_ENABLE: u32 = 1_000_267_007;
pub(crate) const VK_DYNAMIC_STATE_DEPTH_COMPARE_OP: u32 = 1_000_267_008;
pub(crate) const VK_DYNAMIC_STATE_STENCIL_TEST_ENABLE: u32 = 1_000_267_010;
pub(crate) const VK_DYNAMIC_STATE_STENCIL_OP: u32 = 1_000_267_011;
pub(crate) const VK_DYNAMIC_STATE_DEPTH_BIAS_ENABLE: u32 = 1_000_377_002;
pub(crate) const VK_DYNAMIC_STATE_DEPTH_CLAMP_ENABLE: u32 = 1_000_455_003;
pub(crate) const VK_DYNAMIC_STATE_POLYGON_MODE: u32 = 1_000_455_004;
pub(crate) const VK_DYNAMIC_STATE_SAMPLE_MASK: u32 = 1_000_455_006;
pub(crate) const VK_DYNAMIC_STATE_ALPHA_TO_COVERAGE_ENABLE: u32 = 1_000_455_007;
pub(crate) const VK_DYNAMIC_STATE_LOGIC_OP_ENABLE: u32 = 1_000_455_009;
pub(crate) const VK_DYNAMIC_STATE_COLOR_BLEND_ENABLE: u32 = 1_000_455_010;
pub(crate) const VK_DYNAMIC_STATE_COLOR_BLEND_EQUATION: u32 = 1_000_455_011;
pub(crate) const VK_DYNAMIC_STATE_COLOR_WRITE_MASK: u32 = 1_000_455_012;

pub(crate) const VK_IMAGE_LAYOUT_UNDEFINED: VkImageLayout = 0;
pub(crate) const VK_IMAGE_LAYOUT_GENERAL: VkImageLayout = 1;
pub(crate) const VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL: VkImageLayout = 2;
pub(crate) const VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL: VkImageLayout = 3;
pub(crate) const VK_IMAGE_LAYOUT_DEPTH_STENCIL_READ_ONLY_OPTIMAL: VkImageLayout = 4;
pub(crate) const VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL: VkImageLayout = 5;
pub(crate) const VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: VkImageLayout = 6;
pub(crate) const VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: VkImageLayout = 7;
pub(crate) const VK_IMAGE_LAYOUT_PRESENT_SRC_KHR: VkImageLayout = 1_000_001_002;

pub(crate) const VK_IMAGE_ASPECT_COLOR_BIT: u32 = 1 << 0;
pub(crate) const VK_IMAGE_ASPECT_DEPTH_BIT: u32 = 1 << 1;
pub(crate) const VK_IMAGE_ASPECT_STENCIL_BIT: u32 = 1 << 2;

pub(crate) const VK_ATTACHMENT_LOAD_OP_LOAD: u32 = 0;
pub(crate) const VK_ATTACHMENT_LOAD_OP_CLEAR: u32 = 1;
pub(crate) const VK_ATTACHMENT_LOAD_OP_DONT_CARE: u32 = 2;
pub(crate) const VK_ATTACHMENT_STORE_OP_STORE: u32 = 0;

pub(crate) const VK_PIPELINE_STAGE_2_NONE: VkPipelineStageFlags2 = 0;
pub(crate) const VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT: VkPipelineStageFlags2 = 1 << 0;
pub(crate) const VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT: VkPipelineStageFlags2 = 1 << 1;
pub(crate) const VK_PIPELINE_STAGE_2_VERTEX_INPUT_BIT: VkPipelineStageFlags2 = 1 << 2;
pub(crate) const VK_PIPELINE_STAGE_2_VERTEX_SHADER_BIT: VkPipelineStageFlags2 = 1 << 3;
pub(crate) const VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT: VkPipelineStageFlags2 = 1 << 7;
pub(crate) const VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT: VkPipelineStageFlags2 = 1 << 8;
pub(crate) const VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT: VkPipelineStageFlags2 = 1 << 9;
pub(crate) const VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT: VkPipelineStageFlags2 = 1 << 10;
pub(crate) const VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT: VkPipelineStageFlags2 = 1 << 11;
pub(crate) const VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT: VkPipelineStageFlags2 = 1 << 12;
pub(crate) const VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT: VkPipelineStageFlags2 = 1 << 13;
pub(crate) const VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT: VkPipelineStageFlags2 = 1 << 15;
pub(crate) const VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT: VkPipelineStageFlags2 = 1 << 16;
pub(crate) const VK_PIPELINE_STAGE_2_COPY_BIT: VkPipelineStageFlags2 = 1 << 32;
pub(crate) const VK_PIPELINE_STAGE_2_RESOLVE_BIT: VkPipelineStageFlags2 = 1 << 33;
pub(crate) const VK_PIPELINE_STAGE_2_CLEAR_BIT: VkPipelineStageFlags2 = 1 << 35;
pub(crate) const VK_PIPELINE_STAGE_2_INDEX_INPUT_BIT: VkPipelineStageFlags2 = 1 << 36;
pub(crate) const VK_PIPELINE_STAGE_2_VERTEX_ATTRIBUTE_INPUT_BIT: VkPipelineStageFlags2 = 1 << 37;
pub(crate) const VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR: VkPipelineStageFlags2 =
    1 << 25;

pub(crate) const VK_ACCESS_2_NONE: VkAccessFlags2 = 0;
pub(crate) const VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT: VkAccessFlags2 = 1 << 0;
pub(crate) const VK_ACCESS_2_INDEX_READ_BIT: VkAccessFlags2 = 1 << 1;
pub(crate) const VK_ACCESS_2_VERTEX_ATTRIBUTE_READ_BIT: VkAccessFlags2 = 1 << 2;
pub(crate) const VK_ACCESS_2_UNIFORM_READ_BIT: VkAccessFlags2 = 1 << 3;
pub(crate) const VK_ACCESS_2_SHADER_READ_BIT: VkAccessFlags2 = 1 << 5;
pub(crate) const VK_ACCESS_2_SHADER_WRITE_BIT: VkAccessFlags2 = 1 << 6;
pub(crate) const VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT: VkAccessFlags2 = 1 << 7;
pub(crate) const VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT: VkAccessFlags2 = 1 << 8;
pub(crate) const VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT: VkAccessFlags2 = 1 << 9;
pub(crate) const VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT: VkAccessFlags2 = 1 << 10;
pub(crate) const VK_ACCESS_2_TRANSFER_READ_BIT: VkAccessFlags2 = 1 << 11;
pub(crate) const VK_ACCESS_2_TRANSFER_WRITE_BIT: VkAccessFlags2 = 1 << 12;
pub(crate) const VK_ACCESS_2_MEMORY_READ_BIT: VkAccessFlags2 = 1 << 15;
pub(crate) const VK_ACCESS_2_MEMORY_WRITE_BIT: VkAccessFlags2 = 1 << 16;
pub(crate) const VK_ACCESS_2_SHADER_SAMPLED_READ_BIT: VkAccessFlags2 = 1 << 32;
pub(crate) const VK_ACCESS_2_SHADER_STORAGE_READ_BIT: VkAccessFlags2 = 1 << 33;
pub(crate) const VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT: VkAccessFlags2 = 1 << 34;

pub(crate) const VK_DESCRIPTOR_TYPE_SAMPLER: u32 = 0;
pub(crate) const VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE: u32 = 2;
pub(crate) const VK_DESCRIPTOR_TYPE_STORAGE_IMAGE: u32 = 3;
pub(crate) const VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER: u32 = 4;
pub(crate) const VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER: u32 = 5;

pub(crate) const VK_INDEX_TYPE_UINT16: u32 = 0;
pub(crate) const VK_INDEX_TYPE_UINT32: u32 = 1;
pub(crate) const VK_INDEX_TYPE_UINT8: u32 = 1_000_265_000;

pub(crate) const VK_PRIMITIVE_TOPOLOGY_POINT_LIST: u32 = 0;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_LINE_LIST: u32 = 1;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_LINE_STRIP: u32 = 2;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST: u32 = 3;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP: u32 = 4;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_LINE_LIST_WITH_ADJACENCY: u32 = 6;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_LINE_STRIP_WITH_ADJACENCY: u32 = 7;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST_WITH_ADJACENCY: u32 = 8;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP_WITH_ADJACENCY: u32 = 9;
pub(crate) const VK_PRIMITIVE_TOPOLOGY_PATCH_LIST: u32 = 10;
pub(crate) use crate::vk::ffi::VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV;

pub(crate) const VK_STENCIL_FACE_FRONT_BIT: u32 = 1;
pub(crate) const VK_STENCIL_FACE_BACK_BIT: u32 = 2;
pub(crate) const VK_STENCIL_FACE_FRONT_AND_BACK: u32 = 3;

pub(crate) const VK_SEMAPHORE_TYPE_TIMELINE: u32 = 1;
pub(crate) const VK_SEMAPHORE_WAIT_ANY_BIT: u32 = 1;
pub(crate) const VK_QUEUE_FAMILY_IGNORED: u32 = !0u32;


#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkExtent2D {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkExtent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkOffset2D {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkOffset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkRect2D {
    pub offset: VkOffset2D,
    pub extent: VkExtent2D,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkViewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union VkClearColorValue {
    pub float32: [f32; 4],
    pub int32: [i32; 4],
    pub uint32: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct VkClearDepthStencilValue {
    pub depth: f32,
    pub stencil: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union VkClearValue {
    pub color: VkClearColorValue,
    pub depth_stencil: VkClearDepthStencilValue,
}

impl Default for VkClearValue {
    fn default() -> Self {
        Self {
            color: VkClearColorValue { float32: [0.0; 4] },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkImageSubresourceRange {
    pub aspect_mask: u32,
    pub base_mip_level: u32,
    pub level_count: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkImageSubresourceLayers {
    pub aspect_mask: u32,
    pub mip_level: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkRenderingAttachmentInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub image_view: VkImageView,
    pub image_layout: VkImageLayout,
    pub resolve_mode: u32,
    pub resolve_image_view: VkImageView,
    pub resolve_image_layout: VkImageLayout,
    pub load_op: u32,
    pub store_op: u32,
    pub clear_value: VkClearValue,
}

#[repr(C)]
pub(crate) struct VkRenderingInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub render_area: VkRect2D,
    pub layer_count: u32,
    pub view_mask: u32,
    pub color_attachment_count: u32,
    pub p_color_attachments: *const VkRenderingAttachmentInfo,
    pub p_depth_attachment: *const VkRenderingAttachmentInfo,
    pub p_stencil_attachment: *const VkRenderingAttachmentInfo,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkMemoryBarrier2 {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub src_stage_mask: VkPipelineStageFlags2,
    pub src_access_mask: VkAccessFlags2,
    pub dst_stage_mask: VkPipelineStageFlags2,
    pub dst_access_mask: VkAccessFlags2,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkBufferMemoryBarrier2 {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub src_stage_mask: VkPipelineStageFlags2,
    pub src_access_mask: VkAccessFlags2,
    pub dst_stage_mask: VkPipelineStageFlags2,
    pub dst_access_mask: VkAccessFlags2,
    pub src_queue_family_index: u32,
    pub dst_queue_family_index: u32,
    pub buffer: VkBuffer,
    pub offset: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkImageMemoryBarrier2 {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub src_stage_mask: VkPipelineStageFlags2,
    pub src_access_mask: VkAccessFlags2,
    pub dst_stage_mask: VkPipelineStageFlags2,
    pub dst_access_mask: VkAccessFlags2,
    pub old_layout: VkImageLayout,
    pub new_layout: VkImageLayout,
    pub src_queue_family_index: u32,
    pub dst_queue_family_index: u32,
    pub image: VkImage,
    pub subresource_range: VkImageSubresourceRange,
}

#[repr(C)]
pub(crate) struct VkDependencyInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub dependency_flags: u32,
    pub memory_barrier_count: u32,
    pub p_memory_barriers: *const VkMemoryBarrier2,
    pub buffer_memory_barrier_count: u32,
    pub p_buffer_memory_barriers: *const VkBufferMemoryBarrier2,
    pub image_memory_barrier_count: u32,
    pub p_image_memory_barriers: *const VkImageMemoryBarrier2,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkBufferCopy {
    pub src_offset: u64,
    pub dst_offset: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkBufferImageCopy {
    pub buffer_offset: u64,
    pub buffer_row_length: u32,
    pub buffer_image_height: u32,
    pub image_subresource: VkImageSubresourceLayers,
    pub image_offset: VkOffset3D,
    pub image_extent: VkExtent3D,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkImageCopy {
    pub src_subresource: VkImageSubresourceLayers,
    pub src_offset: VkOffset3D,
    pub dst_subresource: VkImageSubresourceLayers,
    pub dst_offset: VkOffset3D,
    pub extent: VkExtent3D,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkImageResolve {
    pub src_subresource: VkImageSubresourceLayers,
    pub src_offset: VkOffset3D,
    pub dst_subresource: VkImageSubresourceLayers,
    pub dst_offset: VkOffset3D,
    pub extent: VkExtent3D,
}

#[repr(C)]
struct VkCommandPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_family_index: u32,
}

#[repr(C)]
struct VkCommandBufferAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    command_pool: VkCommandPool,
    level: u32,
    command_buffer_count: u32,
}

#[repr(C)]
struct VkCommandBufferBeginInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    p_inheritance_info: *const c_void,
}

#[repr(C)]
struct VkSemaphoreTypeCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    semaphore_type: u32,
    initial_value: u64,
}

#[repr(C)]
struct VkSemaphoreCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
}

#[repr(C)]
struct VkSemaphoreWaitInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    semaphore_count: u32,
    p_semaphores: *const VkSemaphore,
    p_values: *const u64,
}

#[repr(C)]
struct VkSemaphoreSignalInfo {
    s_type: u32,
    p_next: *const c_void,
    semaphore: VkSemaphore,
    value: u64,
}

#[repr(C)]
struct VkSemaphoreSubmitInfo {
    s_type: u32,
    p_next: *const c_void,
    semaphore: VkSemaphore,
    value: u64,
    stage_mask: VkPipelineStageFlags2,
    device_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkCommandBufferSubmitInfo {
    s_type: u32,
    p_next: *const c_void,
    command_buffer: VkCommandBuffer,
    device_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkSubmitInfo2 {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    wait_semaphore_info_count: u32,
    p_wait_semaphore_infos: *const VkSemaphoreSubmitInfo,
    command_buffer_info_count: u32,
    p_command_buffer_infos: *const VkCommandBufferSubmitInfo,
    signal_semaphore_info_count: u32,
    p_signal_semaphore_infos: *const VkSemaphoreSubmitInfo,
}

#[repr(C)]
struct VkPushConstantRange {
    stage_flags: u32,
    offset: u32,
    size: u32,
}

#[repr(C)]
struct VkPipelineLayoutCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    set_layout_count: u32,
    p_set_layouts: *const u64,
    push_constant_range_count: u32,
    p_push_constant_ranges: *const VkPushConstantRange,
}

#[repr(C)]
struct VkPipelineCacheCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    initial_data_size: usize,
    p_initial_data: *const c_void,
}

#[repr(C)]
struct VkShaderModuleCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    code_size: usize,
    p_code: *const u32,
}

const SHARED_PUSH_RANGE_BYTES: u32 = 256;
const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO: u32 =
    1_000_225_001;

#[repr(C)]
struct VkPipelineShaderStageRequiredSubgroupSizeCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    required_subgroup_size: u32,
}

#[repr(C)]
struct VkShaderModuleIdentifier {
    s_type: u32,
    p_next: *mut c_void,
    identifier_size: u32,
    identifier: [u8; 32],
}

#[repr(C)]
struct VkPipelineShaderStageModuleIdentifierCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    identifier_size: u32,
    p_identifier: *const u8,
}

const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_MODULE_IDENTIFIER_CREATE_INFO_EXT: u32 = 1_000_462_002;
const VK_STRUCTURE_TYPE_SHADER_MODULE_IDENTIFIER_EXT: u32 = 1_000_462_003;
const VK_PIPELINE_CREATE_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT: u32 =
    crate::vk::ffi::VK_PIPELINE_CREATE_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT;
const VK_PIPELINE_CACHE_CREATE_EXTERNALLY_SYNCHRONIZED_BIT: u32 =
    crate::vk::ffi::VK_PIPELINE_CACHE_CREATE_EXTERNALLY_SYNCHRONIZED_BIT;

#[repr(C)]
#[derive(Clone, Copy)]
struct VkPipelineShaderStageCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    stage: u32,
    module: VkShaderModule,
    p_name: *const u8,
    p_specialization_info: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkComputePipelineCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    stage: VkPipelineShaderStageCreateInfo,
    layout: VkPipelineLayout,
    base_pipeline_handle: VkPipeline,
    base_pipeline_index: i32,
}

#[repr(C)]
struct VkPipelineVertexInputStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    vertex_binding_description_count: u32,
    p_vertex_binding_descriptions: *const c_void,
    vertex_attribute_description_count: u32,
    p_vertex_attribute_descriptions: *const c_void,
}

#[repr(C)]
struct VkPipelineInputAssemblyStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    topology: u32,
    primitive_restart_enable: u32,
}

#[repr(C)]
struct VkPipelineViewportStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    viewport_count: u32,
    p_viewports: *const VkViewport,
    scissor_count: u32,
    p_scissors: *const VkRect2D,
}

#[repr(C)]
struct VkPipelineRasterizationStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    depth_clamp_enable: u32,
    rasterizer_discard_enable: u32,
    polygon_mode: u32,
    cull_mode: u32,
    front_face: u32,
    depth_bias_enable: u32,
    depth_bias_constant_factor: f32,
    depth_bias_clamp: f32,
    depth_bias_slope_factor: f32,
    line_width: f32,
}

#[repr(C)]
struct VkPipelineMultisampleStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    rasterization_samples: u32,
    sample_shading_enable: u32,
    min_sample_shading: f32,
    p_sample_mask: *const u32,
    alpha_to_coverage_enable: u32,
    alpha_to_one_enable: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkStencilOpState {
    pub fail_op: u32,
    pub pass_op: u32,
    pub depth_fail_op: u32,
    pub compare_op: u32,
    pub compare_mask: u32,
    pub write_mask: u32,
    pub reference: u32,
}

#[repr(C)]
struct VkPipelineDepthStencilStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    depth_test_enable: u32,
    depth_write_enable: u32,
    depth_compare_op: u32,
    depth_bounds_test_enable: u32,
    stencil_test_enable: u32,
    front: VkStencilOpState,
    back: VkStencilOpState,
    min_depth_bounds: f32,
    max_depth_bounds: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkPipelineColorBlendAttachmentState {
    pub blend_enable: u32,
    pub src_color_blend_factor: u32,
    pub dst_color_blend_factor: u32,
    pub color_blend_op: u32,
    pub src_alpha_blend_factor: u32,
    pub dst_alpha_blend_factor: u32,
    pub alpha_blend_op: u32,
    pub color_write_mask: u32,
}

#[repr(C)]
struct VkPipelineColorBlendStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    logic_op_enable: u32,
    logic_op: u32,
    attachment_count: u32,
    p_attachments: *const VkPipelineColorBlendAttachmentState,
    blend_constants: [f32; 4],
}

#[repr(C)]
struct VkPipelineDynamicStateCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    dynamic_state_count: u32,
    p_dynamic_states: *const u32,
}

#[repr(C)]
struct VkPipelineRenderingCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    view_mask: u32,
    color_attachment_count: u32,
    p_color_attachment_formats: *const VkFormat,
    depth_attachment_format: VkFormat,
    stencil_attachment_format: VkFormat,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkGraphicsPipelineCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    stage_count: u32,
    p_stages: *const VkPipelineShaderStageCreateInfo,
    p_vertex_input_state: *const VkPipelineVertexInputStateCreateInfo,
    p_input_assembly_state: *const VkPipelineInputAssemblyStateCreateInfo,
    p_tessellation_state: *const c_void,
    p_viewport_state: *const VkPipelineViewportStateCreateInfo,
    p_rasterization_state: *const VkPipelineRasterizationStateCreateInfo,
    p_multisample_state: *const VkPipelineMultisampleStateCreateInfo,
    p_depth_stencil_state: *const VkPipelineDepthStencilStateCreateInfo,
    p_color_blend_state: *const VkPipelineColorBlendStateCreateInfo,
    p_dynamic_state: *const VkPipelineDynamicStateCreateInfo,
    layout: VkPipelineLayout,
    render_pass: u64,
    subpass: u32,
    base_pipeline_handle: VkPipeline,
    base_pipeline_index: i32,
}

#[repr(C)]
struct VkSamplerCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    mag_filter: u32,
    min_filter: u32,
    mipmap_mode: u32,
    address_mode_u: u32,
    address_mode_v: u32,
    address_mode_w: u32,
    mip_lod_bias: f32,
    anisotropy_enable: u32,
    max_anisotropy: f32,
    compare_enable: u32,
    compare_op: u32,
    min_lod: f32,
    max_lod: f32,
    border_color: u32,
    unnormalized_coordinates: u32,
}

#[repr(C)]
struct VkImageCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    image_type: u32,
    format: VkFormat,
    extent: VkExtent3D,
    mip_levels: u32,
    array_layers: u32,
    samples: u32,
    tiling: u32,
    usage: u32,
    sharing_mode: u32,
    queue_family_index_count: u32,
    p_queue_family_indices: *const u32,
    initial_layout: VkImageLayout,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct VkComponentMapping {
    pub r: u32,
    pub g: u32,
    pub b: u32,
    pub a: u32,
}

#[repr(C)]
struct VkImageViewCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    image: VkImage,
    view_type: u32,
    format: VkFormat,
    components: VkComponentMapping,
    subresource_range: VkImageSubresourceRange,
}

#[repr(C)]
struct VkDescriptorImageInfo {
    sampler: VkSampler,
    image_view: VkImageView,
    image_layout: VkImageLayout,
}

#[repr(C)]
struct VkDescriptorAddressInfoEXT {
    s_type: u32,
    p_next: *const c_void,
    address: u64,
    range: u64,
    format: VkFormat,
}

#[repr(C)]
union VkDescriptorDataEXT {
    p_sampler: *const VkSampler,
    p_sampled_image: *const VkDescriptorImageInfo,
    p_storage_image: *const VkDescriptorImageInfo,
    p_uniform_texel_buffer: *const VkDescriptorAddressInfoEXT,
    p_storage_texel_buffer: *const VkDescriptorAddressInfoEXT,
}

#[repr(C)]
struct VkDescriptorGetInfoEXT {
    s_type: u32,
    p_next: *const c_void,
    ty: u32,
    data: VkDescriptorDataEXT,
}


type PfnGetDeviceQueue = unsafe extern "system" fn(VkDevice, u32, u32, *mut VkQueue);
type PfnCreateCommandPool = unsafe extern "system" fn(
    VkDevice,
    *const VkCommandPoolCreateInfo,
    *const c_void,
    *mut VkCommandPool,
) -> VkResult;
type PfnDestroyCommandPool = unsafe extern "system" fn(VkDevice, VkCommandPool, *const c_void);
type PfnResetCommandPool = unsafe extern "system" fn(VkDevice, VkCommandPool, u32) -> VkResult;
type PfnAllocateCommandBuffers = unsafe extern "system" fn(
    VkDevice,
    *const VkCommandBufferAllocateInfo,
    *mut VkCommandBuffer,
) -> VkResult;
type PfnBeginCommandBuffer =
    unsafe extern "system" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
type PfnEndCommandBuffer = unsafe extern "system" fn(VkCommandBuffer) -> VkResult;
type PfnResetCommandBuffer = unsafe extern "system" fn(VkCommandBuffer, u32) -> VkResult;
type PfnFreeCommandBuffers = unsafe extern "system" fn(VkDevice, VkCommandPool, u32, *const VkCommandBuffer);
type PfnTrimCommandPool = unsafe extern "system" fn(VkDevice, VkCommandPool, u32);
type PfnQueueSubmit2 =
    unsafe extern "system" fn(VkQueue, u32, *const VkSubmitInfo2, u64) -> VkResult;
type PfnCreateSemaphore = unsafe extern "system" fn(
    VkDevice,
    *const VkSemaphoreCreateInfo,
    *const c_void,
    *mut VkSemaphore,
) -> VkResult;
type PfnDestroySemaphore = unsafe extern "system" fn(VkDevice, VkSemaphore, *const c_void);
type PfnGetSemaphoreCounterValue =
    unsafe extern "system" fn(VkDevice, VkSemaphore, *mut u64) -> VkResult;
type PfnSignalSemaphore =
    unsafe extern "system" fn(VkDevice, *const VkSemaphoreSignalInfo) -> VkResult;
type PfnWaitSemaphores =
    unsafe extern "system" fn(VkDevice, *const VkSemaphoreWaitInfo, u64) -> VkResult;
type PfnCreatePipelineLayout = unsafe extern "system" fn(
    VkDevice,
    *const VkPipelineLayoutCreateInfo,
    *const c_void,
    *mut VkPipelineLayout,
) -> VkResult;
type PfnGetShaderModuleCreateInfoIdentifier = unsafe extern "system" fn(
    VkDevice,
    *const VkShaderModuleCreateInfo,
    *mut VkShaderModuleIdentifier,
);
type PfnCreateSampler = unsafe extern "system" fn(
    VkDevice,
    *const VkSamplerCreateInfo,
    *const c_void,
    *mut VkSampler,
) -> VkResult;
type PfnCreateImage = unsafe extern "system" fn(
    VkDevice,
    *const VkImageCreateInfo,
    *const c_void,
    *mut VkImage,
) -> VkResult;
type PfnDestroyImage = unsafe extern "system" fn(VkDevice, VkImage, *const c_void);
type PfnCreateImageView = unsafe extern "system" fn(
    VkDevice,
    *const VkImageViewCreateInfo,
    *const c_void,
    *mut VkImageView,
) -> VkResult;
type PfnDestroyImageView = unsafe extern "system" fn(VkDevice, VkImageView, *const c_void);
type PfnGetDescriptorEXT =
    unsafe extern "system" fn(VkDevice, *const VkDescriptorGetInfoEXT, usize, *mut c_void);

type PfnCmdBeginRendering = unsafe extern "system" fn(VkCommandBuffer, *const VkRenderingInfo);
type PfnCmdEndRendering = unsafe extern "system" fn(VkCommandBuffer);
type PfnCmdBindPipeline = unsafe extern "system" fn(VkCommandBuffer, u32, VkPipeline);
type PfnCmdPushConstants =
    unsafe extern "system" fn(VkCommandBuffer, VkPipelineLayout, u32, u32, u32, *const c_void);
type PfnCmdDraw = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, u32);
type PfnCmdDrawIndexed = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, i32, u32);
type PfnCmdDrawIndirect = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u32, u32);
type PfnCmdDrawIndexedIndirect =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u32, u32);
type PfnCmdDrawIndirectCount =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, VkBuffer, u64, u32, u32);
type PfnCmdDrawIndexedIndirectCount =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, VkBuffer, u64, u32, u32);
type PfnCmdDispatch = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32);
type PfnCmdDispatchIndirect = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64);
type PfnCmdDrawMeshTasksEXT = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32);
type PfnCmdDrawMeshTasksIndirectEXT =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u32, u32);
type PfnCmdDrawMeshTasksIndirectCountEXT =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, VkBuffer, u64, u32, u32);
type PfnCmdPipelineBarrier2 = unsafe extern "system" fn(VkCommandBuffer, *const VkDependencyInfo);
type PfnCmdSetViewportWithCount =
    unsafe extern "system" fn(VkCommandBuffer, u32, *const VkViewport);
type PfnCmdSetScissorWithCount = unsafe extern "system" fn(VkCommandBuffer, u32, *const VkRect2D);
type PfnCmdSetPrimitiveTopology = unsafe extern "system" fn(VkCommandBuffer, u32);
pub(crate) type PfnCmdSetU32 = unsafe extern "system" fn(VkCommandBuffer, u32);
type PfnCmdSetPrimitiveRestartEnable = unsafe extern "system" fn(VkCommandBuffer, u32);
type PfnCmdSetBlendConstants = unsafe extern "system" fn(VkCommandBuffer, *const [f32; 4]);
type PfnCmdSetStencilReference = unsafe extern "system" fn(VkCommandBuffer, u32, u32);
type PfnCmdSetDepthBounds = unsafe extern "system" fn(VkCommandBuffer, f32, f32);
type PfnCmdSetDepthBoundsTestEnable = unsafe extern "system" fn(VkCommandBuffer, u32);
type PfnCmdSetDepthBias = unsafe extern "system" fn(VkCommandBuffer, f32, f32, f32);
pub(crate) type PfnCmdSetFaceU32 = unsafe extern "system" fn(VkCommandBuffer, u32, u32);
pub(crate) type PfnCmdSetStencilOp = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, u32, u32);
pub(crate) type PfnCmdSetSampleMask = unsafe extern "system" fn(VkCommandBuffer, u32, *const u32);
pub(crate) type PfnCmdSetColorU32s = unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const u32);
pub(crate) type PfnCmdSetColorBlendEquation = unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const [u32; 6]);
type PfnCmdBindVertexBuffers2 = unsafe extern "system" fn(
    VkCommandBuffer,
    u32,
    u32,
    *const VkBuffer,
    *const u64,
    *const u64,
    *const u64,
);
type PfnCmdBindIndexBuffer = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u32);
type PfnCmdBindIndexBuffer2 =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u64, u32);
type PfnCmdCopyBuffer =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkBuffer, u32, *const VkBufferCopy);
type PfnCmdFillBuffer = unsafe extern "system" fn(VkCommandBuffer, VkBuffer, u64, u64, u32);
type PfnCmdCopyBufferToImage = unsafe extern "system" fn(
    VkCommandBuffer,
    VkBuffer,
    VkImage,
    VkImageLayout,
    u32,
    *const VkBufferImageCopy,
);
type PfnCmdCopyImageToBuffer = unsafe extern "system" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    VkBuffer,
    u32,
    *const VkBufferImageCopy,
);
type PfnCmdCopyImage = unsafe extern "system" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    VkImage,
    VkImageLayout,
    u32,
    *const VkImageCopy,
);
type PfnCmdResolveImage = unsafe extern "system" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    VkImage,
    VkImageLayout,
    u32,
    *const VkImageResolve,
);
type PfnCmdClearColorImage = unsafe extern "system" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    *const VkClearColorValue,
    u32,
    *const VkImageSubresourceRange,
);
type PfnCmdClearDepthStencilImage = unsafe extern "system" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    *const VkClearDepthStencilValue,
    u32,
    *const VkImageSubresourceRange,
);
type PfnCmdExecuteCommands =
    unsafe extern "system" fn(VkCommandBuffer, u32, *const VkCommandBuffer);
type PfnCmdClearAttachments = unsafe extern "system" fn(
    VkCommandBuffer,
    u32,
    *const VkClearAttachment,
    u32,
    *const VkClearRect,
);

pub(crate) const VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR: u32 = 1_000_318_000;
pub(crate) const VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR: u32 = 1_000_318_001;
pub(crate) const VK_STRUCTURE_TYPE_DEVICE_MEMORY_IMAGE_COPY_KHR: u32 = 1_000_318_002;
pub(crate) const VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_IMAGE_INFO_KHR: u32 = 1_000_318_003;
pub(crate) const VK_STRUCTURE_TYPE_BIND_INDEX_BUFFER_3_INFO_KHR: u32 = 1_000_318_007;
pub(crate) const VK_STRUCTURE_TYPE_DRAW_INDIRECT_2_INFO_KHR: u32 = 1_000_318_009;
pub(crate) const VK_STRUCTURE_TYPE_DRAW_INDIRECT_COUNT_2_INFO_KHR: u32 = 1_000_318_010;
pub(crate) const VK_STRUCTURE_TYPE_DISPATCH_INDIRECT_2_INFO_KHR: u32 = 1_000_318_011;
pub(crate) const TITLE_ADDRESS: u32 = 0x0000_0008;
pub(crate) const VK_STRUCTURE_TYPE_MEMORY_MARKER_INFO_AMD: u32 = 1_000_318_014;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkDeviceAddressRange {
    pub address: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct VkStridedDeviceAddressRange {
    pub address: u64,
    pub size: u64,
    pub stride: u64,
}

#[repr(C)]
pub(crate) struct VkBindIndexBuffer3Info {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub range: VkDeviceAddressRange,
    pub flags: u32,
    pub index_type: u32,
}

#[repr(C)]
pub(crate) struct VkDrawIndirect2Info {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub range: VkStridedDeviceAddressRange,
    pub flags: u32,
    pub draw_count: u32,
}

#[repr(C)]
pub(crate) struct VkDrawIndirectCount2Info {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub range: VkStridedDeviceAddressRange,
    pub flags: u32,
    pub count_range: VkDeviceAddressRange,
    pub count_flags: u32,
    pub max_draw_count: u32,
}

#[repr(C)]
pub(crate) struct VkDispatchIndirect2Info {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub range: VkDeviceAddressRange,
    pub flags: u32,
}

#[repr(C)]
pub(crate) struct VkDeviceMemoryCopy {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub src: VkDeviceAddressRange,
    pub src_flags: u32,
    pub dst: VkDeviceAddressRange,
    pub dst_flags: u32,
}

#[repr(C)]
pub(crate) struct VkCopyDeviceMemoryInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub region_count: u32,
    pub regions: *const VkDeviceMemoryCopy,
}

#[repr(C)]
pub(crate) struct VkDeviceMemoryImageCopy {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub range: VkDeviceAddressRange,
    pub flags: u32,
    pub row_length: u32,
    pub image_height: u32,
    pub subresource: VkImageSubresourceLayers,
    pub layout: VkImageLayout,
    pub offset: VkOffset3D,
    pub extent: VkExtent3D,
}

#[repr(C)]
pub(crate) struct VkCopyDeviceMemoryImageInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub image: VkImage,
    pub region_count: u32,
    pub regions: *const VkDeviceMemoryImageCopy,
}

#[repr(C)]
pub(crate) struct VkMemoryMarkerInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub stage: VkPipelineStageFlags2,
    pub dst: VkDeviceAddressRange,
    pub flags: u32,
    pub marker: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkClearAttachment {
    pub aspect_mask: u32,
    pub color_attachment: u32,
    pub clear_value: VkClearValue,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct VkClearRect {
    pub rect: VkRect2D,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

type PfnCmdBindIndexBuffer3 = unsafe extern "system" fn(VkCommandBuffer, *const VkBindIndexBuffer3Info);
type PfnCmdDrawIndirect2 = unsafe extern "system" fn(VkCommandBuffer, *const VkDrawIndirect2Info);
type PfnCmdDrawIndirectCount2 =
    unsafe extern "system" fn(VkCommandBuffer, *const VkDrawIndirectCount2Info);
type PfnCmdDispatchIndirect2 =
    unsafe extern "system" fn(VkCommandBuffer, *const VkDispatchIndirect2Info);
type PfnCmdCopyMemory = unsafe extern "system" fn(VkCommandBuffer, *const VkCopyDeviceMemoryInfo);
type PfnCmdCopyMemoryImage =
    unsafe extern "system" fn(VkCommandBuffer, *const VkCopyDeviceMemoryImageInfo);
type PfnCmdUpdateMemory = unsafe extern "system" fn(
    VkCommandBuffer,
    *const VkDeviceAddressRange,
    u32,
    u64,
    *const c_void,
);
type PfnCmdFillMemory =
    unsafe extern "system" fn(VkCommandBuffer, *const VkDeviceAddressRange, u32, u32);
type PfnCmdWriteMarkerToMemory = unsafe extern "system" fn(VkCommandBuffer, *const VkMemoryMarkerInfo);

pub(crate) const VK_QUERY_TYPE_OCCLUSION: u32 = 0;
pub(crate) const VK_QUERY_TYPE_PIPELINE_STATISTICS: u32 = 1;
pub(crate) const VK_QUERY_TYPE_TIMESTAMP: u32 = 2;
const TIMESTAMP_PERIOD: usize = 53;
pub(crate) const VK_QUERY_CONTROL_PRECISE_BIT: u32 = 1;
pub(crate) const VK_QUERY_RESULT_64_BIT: u32 = 1;
pub(crate) const VK_QUERY_RESULT_WAIT_BIT: u32 = 2;
pub(crate) const VK_QUERY_RESULT_WITH_AVAILABILITY_BIT: u32 = 4;
pub(crate) const VK_PIPELINE_STAGE_2_CONDITIONAL_RENDERING_BIT_EXT: VkPipelineStageFlags2 = 1 << 18;
pub(crate) const VK_ACCESS_2_CONDITIONAL_RENDERING_READ_BIT_EXT: VkAccessFlags2 = 1 << 20;
pub(crate) const VK_STRUCTURE_TYPE_CONDITIONAL_RENDERING_BEGIN_INFO_2_EXT: u32 = 1_000_318_012;

#[repr(C)]
struct VkQueryPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    query_type: u32,
    query_count: u32,
    pipeline_statistics: u32,
}

#[repr(C)]
pub(crate) struct VkConditionalRenderingBeginInfo2 {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub range: VkDeviceAddressRange,
    pub address_flags: u32,
    pub flags: u32,
}

type PfnCreateQueryPool = unsafe extern "system" fn(
    VkDevice,
    *const VkQueryPoolCreateInfo,
    *const c_void,
    *mut VkQueryPool,
) -> VkResult;
type PfnDestroyQueryPool = unsafe extern "system" fn(VkDevice, VkQueryPool, *const c_void);
type PfnResetQueryPool = unsafe extern "system" fn(VkDevice, VkQueryPool, u32, u32);
type PfnCmdWriteTimestamp2 = unsafe extern "system" fn(VkCommandBuffer, VkPipelineStageFlags2, VkQueryPool, u32);
type PfnGetQueryPoolResults =
    unsafe extern "system" fn(VkDevice, VkQueryPool, u32, u32, usize, *mut c_void, u64, u32) -> VkResult;
type PfnCmdBeginQuery = unsafe extern "system" fn(VkCommandBuffer, VkQueryPool, u32, u32);
type PfnCmdEndQuery = unsafe extern "system" fn(VkCommandBuffer, VkQueryPool, u32);
type PfnCmdCopyQueryPoolResultsToMemory = unsafe extern "system" fn(
    VkCommandBuffer,
    VkQueryPool,
    u32,
    u32,
    *const VkStridedDeviceAddressRange,
    u32,
    u32,
);
type PfnCmdBeginConditionalRendering2 =
    unsafe extern "system" fn(VkCommandBuffer, *const VkConditionalRenderingBeginInfo2);
type PfnCmdEndConditionalRendering = unsafe extern "system" fn(VkCommandBuffer);


#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum QueueKind {
    Graphics,
    Compute,
    Transfer,
}

impl QueueKind {
    pub(crate) fn from_d3d12(kind: u32) -> Option<Self> {
        match kind {
            0 | 1 => Some(QueueKind::Graphics),
            2 => Some(QueueKind::Compute),
            3 => Some(QueueKind::Transfer),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SamplerDesc {
    pub mag: u32,
    pub min: u32,
    pub mip: u32,
    pub z: u32,
    pub mode: u32,
    pub address: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub bias: f32,
    pub bias_secondary: f32,
    pub anisotropy: u32,
    pub compare: u32,
    pub border: [f32; 4],
    pub unnormalized: bool,
    pub truncate: bool,
    pub cube_wrap: bool,
    pub aniso_override: bool,
    pub perf_mip: Option<u32>,
    pub perf_z: u32,
}

impl SamplerDesc {
    pub(crate) fn warn_custom_border(&self) {
        if !self.address.contains(&4)
            || matches!(
                self.border,
                [0.0, 0.0, 0.0, 0.0] | [0.0, 0.0, 0.0, 1.0] | [1.0, 1.0, 1.0, 1.0]
            )
        {
            return;
        }
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!(
                border = ?self.border,
                address = ?self.address,
                "a border-addressed sampler has a custom border color: it samples transparent black"
            );
        });
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SpirvTranslateOptions {
    pub stage: pengvin_shader::HwStage,
    pub wave64: bool,
    pub vgprs: u16,
    pub float_mode: u8,
    pub user_sgprs: u8,
    pub lds_bytes: u32,
    pub threads: [u32; 3],
    pub mesh_limits: [u32; 3],
    pub compute_rsrc2: u32,
    pub ps_input_addr: u32,
    pub ps_in_control: u32,
    pub ps_col_format: u32,
    pub ps_shader_mask: u32,
    pub ps_z_format: u32,
    pub db_shader_control: u32,
    pub vs_pos_format: u32,
    pub vs_clip_cntl: u32,
    pub user_sgpr_base: u8,
    pub vertex_buffer_extents: bool,
    pub ps_output_kinds: [u8; 8],
    pub ngg_es_verts: u32,
    pub payload_bytes: u32,
    pub mesh_topology: u8,
    pub mesh_statistics: bool,
    pub mesh_rows: bool,
    pub ps_input_cntl: Vec<u32>,
    pub ps_input_splits: Vec<(u8, u8)>,
    pub vs_out_config: u32,
    pub dispatch_threads: bool,
    pub ps_per_sample: bool,
    /// The pipeline's blend reads a second source (`SRC1_*`): see `ShaderOptions::ps_dual_source`.
    pub ps_dual_source: bool,
    pub table_cbvs: Vec<pengvin_shader::UsedResource>,
    pub fwd_mask: u32,
    pub lz_normal: bool,
}

impl Default for SpirvTranslateOptions {
    fn default() -> Self {
        Self {
            stage: pengvin_shader::HwStage::Cs,
            wave64: true,
            vgprs: 0,
            float_mode: pengvin_shader::native::FLOAT_MODE,
            user_sgprs: 30,
            lds_bytes: 0,
            threads: [1, 1, 1],
            mesh_limits: [0; 3],
            compute_rsrc2: 0,
            ps_input_addr: 0,
            ps_in_control: 0,
            ps_col_format: 0,
            ps_shader_mask: 0,
            ps_z_format: 0,
            db_shader_control: 0,
            vs_pos_format: 0,
            vs_clip_cntl: 0,
            user_sgpr_base: 0,
            vertex_buffer_extents: false,
            ps_output_kinds: [0; 8],
            ngg_es_verts: 0,
            payload_bytes: 0,
            mesh_topology: 2,
            mesh_statistics: false,
            mesh_rows: false,
            ps_input_cntl: Vec::new(),
            ps_input_splits: Vec::new(),
            vs_out_config: 0,
            dispatch_threads: false,
            ps_per_sample: false,
            ps_dual_source: false,
            table_cbvs: Vec::new(),
            fwd_mask: 0,
            lz_normal: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeImageHandle {
    pub image: VkImage,
    pub format: VkFormat,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub samples: u32,
    pub dimension: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct GraphicsPipelineDesc {
    pub stages: Vec<(u32, bool, Vec<u32>)>,
    pub topology: u32,
    pub polygon_mode: u32,
    pub cull_mode: u32,
    pub front_face: u32,
    pub depth_clamp: bool,
    pub conservative: bool,
    pub depth_bias: bool,
    pub depth_bias_constant: f32,
    pub depth_bias_clamp: f32,
    pub depth_bias_slope: f32,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_compare_op: u32,
    pub depth_bounds_test: bool,
    pub stencil_test: bool,
    pub stencil_front: VkStencilOpState,
    pub stencil_back: VkStencilOpState,
    pub alpha_to_coverage: bool,
    pub logic_op_enable: bool,
    pub logic_op: u32,
    pub blend_attachments: Vec<VkPipelineColorBlendAttachmentState>,
    pub color_formats: Vec<VkFormat>,
    pub depth_format: VkFormat,
    pub stencil_format: VkFormat,
    pub samples: u32,
    pub sample_mask: u32,
}


pub(crate) struct ShaderObjectFns {
    pub create_shaders: crate::vk::ffi::PFN_vkCreateShadersEXT,
    pub destroy_shader: crate::vk::ffi::PFN_vkDestroyShaderEXT,
    pub get_shader_binary_data: crate::vk::ffi::PFN_vkGetShaderBinaryDataEXT,
    pub cmd_bind_shaders: crate::vk::ffi::PFN_vkCmdBindShadersEXT,
    pub cmd_set_vertex_input: crate::vk::ffi::PFN_vkCmdSetVertexInputEXT,
    pub cmd_set_rasterization_samples: PfnCmdSetU32,
    pub cmd_set_logic_op: PfnCmdSetU32,
    pub cmd_set_alpha_to_one_enable: PfnCmdSetU32,
    pub cmd_set_patch_control_points: PfnCmdSetU32,
    pub cmd_set_tessellation_domain_origin: PfnCmdSetU32,
}

pub(crate) struct VkFns {
    get_device_queue: PfnGetDeviceQueue,
    create_command_pool: PfnCreateCommandPool,
    destroy_command_pool: PfnDestroyCommandPool,
    reset_command_pool: PfnResetCommandPool,
    allocate_command_buffers: PfnAllocateCommandBuffers,
    begin_command_buffer: PfnBeginCommandBuffer,
    end_command_buffer: PfnEndCommandBuffer,
    reset_command_buffer: PfnResetCommandBuffer,
    free_command_buffers: PfnFreeCommandBuffers,
    trim_command_pool: PfnTrimCommandPool,
    queue_submit2: PfnQueueSubmit2,
    create_semaphore: PfnCreateSemaphore,
    destroy_semaphore: PfnDestroySemaphore,
    get_semaphore_counter_value: PfnGetSemaphoreCounterValue,
    signal_semaphore: PfnSignalSemaphore,
    wait_semaphores: PfnWaitSemaphores,
    create_pipeline_layout: PfnCreatePipelineLayout,
    get_shader_module_create_info_identifier: Option<PfnGetShaderModuleCreateInfoIdentifier>,
    create_sampler: PfnCreateSampler,
    create_image: PfnCreateImage,
    destroy_image: PfnDestroyImage,
    create_image_view: PfnCreateImageView,
    destroy_image_view: PfnDestroyImageView,
    get_descriptor_ext: Option<PfnGetDescriptorEXT>,

    pub cmd_begin_rendering: Option<PfnCmdBeginRendering>,
    pub cmd_end_rendering: Option<PfnCmdEndRendering>,
    pub cmd_bind_pipeline: PfnCmdBindPipeline,
    pub cmd_push_constants: PfnCmdPushConstants,
    pub cmd_draw: PfnCmdDraw,
    pub cmd_draw_indexed: PfnCmdDrawIndexed,
    pub cmd_draw_indirect: PfnCmdDrawIndirect,
    pub cmd_draw_indexed_indirect: PfnCmdDrawIndexedIndirect,
    pub cmd_draw_indirect_count: Option<PfnCmdDrawIndirectCount>,
    pub cmd_draw_indexed_indirect_count: Option<PfnCmdDrawIndexedIndirectCount>,
    pub cmd_dispatch: PfnCmdDispatch,
    pub cmd_dispatch_indirect: PfnCmdDispatchIndirect,
    pub cmd_draw_mesh_tasks_ext: Option<PfnCmdDrawMeshTasksEXT>,
    pub cmd_draw_mesh_tasks_indirect_ext: Option<PfnCmdDrawMeshTasksIndirectEXT>,
    pub cmd_draw_mesh_tasks_indirect_count_ext: Option<PfnCmdDrawMeshTasksIndirectCountEXT>,
    pub cmd_pipeline_barrier2: PfnCmdPipelineBarrier2,
    pub cmd_set_viewport_with_count: Option<PfnCmdSetViewportWithCount>,
    pub cmd_set_scissor_with_count: Option<PfnCmdSetScissorWithCount>,
    pub cmd_set_primitive_topology: Option<PfnCmdSetPrimitiveTopology>,
    pub cmd_set_primitive_restart_enable: PfnCmdSetPrimitiveRestartEnable,
    pub cmd_set_blend_constants: PfnCmdSetBlendConstants,
    pub cmd_set_cull_mode: PfnCmdSetU32,
    pub cmd_set_front_face: PfnCmdSetU32,
    pub cmd_set_stencil_reference: PfnCmdSetStencilReference,
    pub cmd_set_depth_bounds: PfnCmdSetDepthBounds,
    pub cmd_set_depth_bounds_test_enable: Option<PfnCmdSetDepthBoundsTestEnable>,
    pub cmd_set_depth_bias: PfnCmdSetDepthBias,
    pub cmd_set_stencil_compare_mask: PfnCmdSetFaceU32,
    pub cmd_set_stencil_write_mask: PfnCmdSetFaceU32,
    pub cmd_set_stencil_op: PfnCmdSetStencilOp,
    pub cmd_set_depth_test_enable: PfnCmdSetU32,
    pub cmd_set_depth_write_enable: PfnCmdSetU32,
    pub cmd_set_depth_compare_op: PfnCmdSetU32,
    pub cmd_set_stencil_test_enable: PfnCmdSetU32,
    pub cmd_set_depth_bias_enable: PfnCmdSetU32,
    pub cmd_set_polygon_mode: PfnCmdSetU32,
    pub cmd_set_depth_clamp_enable: PfnCmdSetU32,
    pub cmd_set_alpha_to_coverage_enable: PfnCmdSetU32,
    pub cmd_set_logic_op_enable: PfnCmdSetU32,
    pub cmd_set_sample_mask: PfnCmdSetSampleMask,
    pub cmd_set_quad_mask: Option<crate::vk::ffi::PFN_vkCmdSetQuadMaskPENGVIN>,
    pub cmd_set_color_blend_enable: PfnCmdSetColorU32s,
    pub cmd_set_color_blend_equation: PfnCmdSetColorBlendEquation,
    pub cmd_set_color_write_mask: PfnCmdSetColorU32s,
    pub cmd_set_line_width: crate::vk::ffi::PFN_vkCmdSetLineWidth,
    pub cmd_set_rasterizer_discard_enable: PfnCmdSetU32,
    pub cmd_set_depth_clip_enable: PfnCmdSetU32,
    pub cmd_set_conservative_rasterization_mode: Option<PfnCmdSetU32>,
    pub shader_objects: ShaderObjectFns,
    pub cmd_bind_vertex_buffers2: Option<PfnCmdBindVertexBuffers2>,
    pub cmd_bind_index_buffer: PfnCmdBindIndexBuffer,
    pub cmd_bind_index_buffer2: Option<PfnCmdBindIndexBuffer2>,
    pub cmd_copy_buffer: PfnCmdCopyBuffer,
    pub cmd_fill_buffer: PfnCmdFillBuffer,
    pub cmd_copy_buffer_to_image: PfnCmdCopyBufferToImage,
    pub cmd_copy_image_to_buffer: PfnCmdCopyImageToBuffer,
    pub cmd_copy_image: PfnCmdCopyImage,
    pub cmd_resolve_image: PfnCmdResolveImage,
    pub cmd_clear_color_image: PfnCmdClearColorImage,
    pub cmd_clear_depth_stencil_image: PfnCmdClearDepthStencilImage,
    pub cmd_execute_commands: PfnCmdExecuteCommands,
    pub cmd_clear_attachments: PfnCmdClearAttachments,
    pub cmd_bind_index_buffer3: PfnCmdBindIndexBuffer3,
    pub cmd_draw_indirect2: PfnCmdDrawIndirect2,
    pub cmd_draw_indexed_indirect2: PfnCmdDrawIndirect2,
    pub cmd_draw_indirect_count2: PfnCmdDrawIndirectCount2,
    pub cmd_draw_indexed_indirect_count2: PfnCmdDrawIndirectCount2,
    pub cmd_dispatch_indirect2: PfnCmdDispatchIndirect2,
    pub cmd_draw_mesh_tasks_indirect2: Option<PfnCmdDrawIndirect2>,
    pub cmd_draw_mesh_tasks_indirect_count2: Option<PfnCmdDrawIndirectCount2>,
    pub cmd_copy_memory: PfnCmdCopyMemory,
    pub cmd_copy_memory_to_image: PfnCmdCopyMemoryImage,
    pub cmd_copy_image_to_memory: PfnCmdCopyMemoryImage,
    pub cmd_update_memory: PfnCmdUpdateMemory,
    pub cmd_fill_memory: PfnCmdFillMemory,
    pub cmd_write_marker: PfnCmdWriteMarkerToMemory,
    create_query_pool: PfnCreateQueryPool,
    destroy_query_pool: PfnDestroyQueryPool,
    reset_query_pool: PfnResetQueryPool,
    cmd_write_timestamp2: Option<PfnCmdWriteTimestamp2>,
    get_query_pool_results: Option<PfnGetQueryPoolResults>,
    pub cmd_begin_query: PfnCmdBeginQuery,
    pub cmd_end_query: PfnCmdEndQuery,
    pub cmd_copy_query_results: PfnCmdCopyQueryPoolResultsToMemory,
    pub cmd_begin_conditional_rendering: Option<PfnCmdBeginConditionalRendering2>,
    pub cmd_end_conditional_rendering: Option<PfnCmdEndConditionalRendering>,
}

type JobTimes = (std::time::Duration, std::time::Duration);

thread_local! {
    static COMPILING: RefCell<Option<String>> = const { RefCell::new(None) };
    static JOB_TIMES: std::cell::Cell<Option<JobTimes>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn time_job<T>(job: impl FnOnce() -> T) -> (T, JobTimes) {
    let before = JOB_TIMES.with(|t| t.replace(Some(JobTimes::default())));
    let out = job();
    let times = JOB_TIMES.with(|t| t.replace(before)).unwrap_or_default();
    (out, times)
}

fn timed_into<T>(call: impl FnOnce() -> T, into: fn(&mut JobTimes, std::time::Duration)) -> T {
    if JOB_TIMES.with(|t| t.get()).is_none() {
        return call();
    }
    let at = std::time::Instant::now();
    let out = call();
    let took = at.elapsed();
    JOB_TIMES.with(|t| {
        if let Some(mut times) = t.get() {
            into(&mut times, took);
            t.set(Some(times));
        }
    });
    out
}

fn in_driver<T>(call: impl FnOnce() -> T) -> T {
    let _in_driver = pengvin_probe::span!("driver: a pipeline is made");
    timed_into(call, |times, took| times.0 += took)
}

fn waited<T>(take: impl FnOnce() -> T) -> T {
    timed_into(take, |times, took| times.1 += took)
}

pub(crate) fn naming(name: impl FnOnce() -> String) -> Naming {
    let name = tracing::enabled!(tracing::Level::DEBUG).then(name);
    Naming(name.map(|name| COMPILING.with(|c| c.replace(Some(name)))))
}

pub(crate) struct Naming(Option<Option<String>>);

impl Drop for Naming {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            COMPILING.with(|c| *c.borrow_mut() = before);
        }
    }
}

fn given_to_the_compiler(kind: &'static str) {
    if tracing::enabled!(tracing::Level::DEBUG) {
        COMPILING.with(|c| {
            let c = c.borrow();
            tracing::debug!(kind, pipeline = c.as_deref().unwrap_or("unnamed"), "the driver's compiler is given a pipeline");
        });
    }
}

struct SubmitBatch {
    waits: SmallVec<[VkSemaphoreSubmitInfo; 4]>,
    cmds: SmallVec<[VkCommandBufferSubmitInfo; 4]>,
    signals: SmallVec<[VkSemaphoreSubmitInfo; 2]>,
}

impl SubmitBatch {
    fn new(
        cmds: &[VkCommandBuffer],
        waits: &[(VkSemaphore, u64)],
        signals: &[(VkSemaphore, u64)],
        card_waits: &[(VkSemaphore, u64)],
    ) -> Self {
        let semaphore = |&(semaphore, value): &(VkSemaphore, u64)| VkSemaphoreSubmitInfo {
            s_type: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            p_next: std::ptr::null(),
            semaphore,
            value,
            stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            device_index: 0,
        };
        Self {
            waits: waits.iter().chain(card_waits).map(semaphore).collect(),
            cmds: cmds.iter().map(|&command_buffer| VkCommandBufferSubmitInfo {
                s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
                p_next: std::ptr::null(),
                command_buffer,
                device_mask: 0,
            }).collect(),
            signals: signals.iter().map(semaphore).collect(),
        }
    }

    fn info(&self, signals: &[VkSemaphoreSubmitInfo]) -> VkSubmitInfo2 {
        VkSubmitInfo2 {
            s_type: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            p_next: std::ptr::null(),
            flags: 0,
            wait_semaphore_info_count: self.waits.len() as u32,
            p_wait_semaphore_infos: self.waits.as_ptr(),
            command_buffer_info_count: self.cmds.len() as u32,
            p_command_buffer_infos: self.cmds.as_ptr(),
            signal_semaphore_info_count: signals.len() as u32,
            p_signal_semaphore_infos: signals.as_ptr(),
        }
    }
}

#[cfg(test)]
mod naming_tests {
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};

    struct Pipelines(Arc<Mutex<Vec<String>>>);

    struct PipelineField(Option<String>);

    impl Visit for PipelineField {
        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "pipeline" {
                self.0 = Some(value.to_owned());
            }
        }
        fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
    }

    impl tracing::Subscriber for Pipelines {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut f = PipelineField(None);
            event.record(&mut f);
            if let Some(p) = f.0 {
                self.0.lock().unwrap().push(p);
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
}

pub(crate) struct MeshFallbackResources {
    pub out_va: u64,
    pub out_bytes: u64,
    pub indirect_va: u64,
    pub prep_shader: VkShaderEXT,
    _out_buf: crate::vk::VkBufferAlloc,
    _indirect_buf: crate::vk::VkBufferAlloc,
}

pub(crate) struct VkBackend {
    pub ctx: &'static crate::vk::VkContext,
    pub device: VkDevice,
    pub fns: VkFns,
    pub graphics_family: u32,
    pub compute_family: u32,
    pub transfer_family: u32,
    timestamp_period: f64,
    queue_families: Vec<(u32, u32)>,
    pub pipeline_layout: VkPipelineLayout,
    pub host_gfx: pengvin_shader::HostGfx,
    shader_target: pengvin_shader::Target,
    pub descriptors: crate::d3d12x::descriptors::DescriptorBackend,
    object_store: crate::d3d12x::object_store::ObjectStore,
    object_store_identity: crate::d3d12x::object_store::ObjectStoreIdentity,
    stage_set: crate::d3d12x::objects::StageSet,
    retiler: OnceLock<Option<crate::vk::GpuRetiler>>,
    presenter: Mutex<Option<crate::vk::SwapchainPresenter>>,
    pub mesh_fallback: Option<MeshFallbackResources>,
}

const QUERY_SLOTS_PER_LANE: usize = 64;

#[derive(Default)]
struct SubmissionQueries {
    clock: OnceLock<Option<CompositionClock>>,
    pool: Option<VkCommandPool>,
    slots: Vec<SubmissionQuery>,
}

struct SubmissionQuery {
    query: Arc<CompositionQuery>,
    markers: [VkCommandBuffer; 2],
    point: Option<(VkSemaphore, u64)>,
}

static SUBMISSION_QUERIES: [Mutex<SubmissionQueries>; super::sync::LANES] = [const {
    Mutex::new(SubmissionQueries {
        clock: OnceLock::new(),
        pool: None,
        slots: Vec::new(),
    })
}; super::sync::LANES];

#[derive(Clone, Copy)]
struct TitleBatch {
    index: usize,
    completion: Option<(VkSemaphore, u64)>,
    /// The sampled run and present boundary the batch was enqueued under, not the ones current
    /// when it is sent.
    mark: Option<crate::frame::PresentMark>,
}

impl TitleBatch {
    fn new(
        inline_prologue: bool,
        signals: &[(VkSemaphore, u64)],
        mark: Option<crate::frame::PresentMark>,
    ) -> Self {
        Self {
            index: usize::from(inline_prologue),
            completion: signals.last().copied(),
            mark,
        }
    }

    fn timestamp_commands(
        self,
        batches: &[VkSubmitInfo2],
        [start, end]: [VkCommandBuffer; 2],
    ) -> Vec<VkCommandBufferSubmitInfo> {
        let batch = &batches[self.index];
        let marker = |command_buffer| VkCommandBufferSubmitInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            p_next: std::ptr::null(),
            command_buffer,
            device_mask: 0,
        };
        let mut commands = Vec::with_capacity(batch.command_buffer_info_count as usize + 2);
        commands.push(marker(start));
        if batch.command_buffer_info_count != 0 {
            // The caller keeps the original title command slice alive through the submit.
            commands.extend_from_slice(unsafe {
                std::slice::from_raw_parts(
                    batch.p_command_buffer_infos,
                    batch.command_buffer_info_count as usize,
                )
            });
        }
        commands.push(marker(end));
        commands
    }

    fn install(self, batches: &mut [VkSubmitInfo2], commands: &[VkCommandBufferSubmitInfo]) {
        let batch = &mut batches[self.index];
        batch.command_buffer_info_count = commands.len() as u32;
        batch.p_command_buffer_infos = commands.as_ptr();
    }
}

unsafe impl Send for VkBackend {}
unsafe impl Sync for VkBackend {}

static BACKEND: OnceLock<Result<VkBackend, String>> = OnceLock::new();
static PRESENT_COUNT: AtomicU64 = AtomicU64::new(0);

unsafe fn load_opt<T: Copy>(
    device: VkDevice,
    proc: crate::vk::ffi::PFN_vkGetDeviceProcAddr,
    name: &CStr,
) -> Option<T> {
    assert_eq!(size_of::<T>(), size_of::<usize>());
    let f = unsafe { proc(device, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&f) })
}

fn load_backend_fns(
    dev: VkDevice,
    proc: crate::vk::ffi::PFN_vkGetDeviceProcAddr,
    device_name: &str,
    shader_module_identifier: bool,
    conservative_rasterization: bool,
) -> Result<VkFns, crate::vk::host::Refusal> {
    const DEVICE_ADDRESS_COMMANDS: &str = "VK_KHR_device_address_commands";
    const DEVICE_ADDRESS_INDIRECT_COUNT: &str =
        "VK_KHR_device_address_commands with (Vulkan 1.2 or VK_KHR_draw_indirect_count)";
    const SHADER_OBJECT: &str = "VK_EXT_shader_object";
    const DEPTH_CLIP_ENABLE: &str = "VK_EXT_depth_clip_enable with VK_EXT_shader_object";
    macro_rules! load {
        (required $name:literal $(, $alias:literal)? => $provider:expr) => {
            load!($name $(, $alias)?).ok_or_else(|| crate::vk::host::Refusal::NoEntry {
                device: device_name.to_owned(),
                entry: $name,
                provider: $provider,
            })?
        };
        ($name:literal $(, $alias:literal)?) => {
            unsafe { load_opt(dev, proc, $name) }$(.or_else(|| unsafe { load_opt(dev, proc, $alias) }))?
        };
    }

    Ok(VkFns {
        get_device_queue: load!(required c"vkGetDeviceQueue" => "Vulkan 1.0"),
        create_command_pool: load!(required c"vkCreateCommandPool" => "Vulkan 1.0"),
        destroy_command_pool: load!(required c"vkDestroyCommandPool" => "Vulkan 1.0"),
        reset_command_pool: load!(required c"vkResetCommandPool" => "Vulkan 1.0"),
        allocate_command_buffers: load!(required c"vkAllocateCommandBuffers" => "Vulkan 1.0"),
        begin_command_buffer: load!(required c"vkBeginCommandBuffer" => "Vulkan 1.0"),
        end_command_buffer: load!(required c"vkEndCommandBuffer" => "Vulkan 1.0"),
        reset_command_buffer: load!(required c"vkResetCommandBuffer" => "Vulkan 1.0"),
        free_command_buffers: load!(required c"vkFreeCommandBuffers" => "Vulkan 1.0"),
        trim_command_pool: load!(required c"vkTrimCommandPool", c"vkTrimCommandPoolKHR" => "Vulkan 1.1 or VK_KHR_maintenance1"),
        queue_submit2: load!(required c"vkQueueSubmit2", c"vkQueueSubmit2KHR" => "Vulkan 1.3 or VK_KHR_synchronization2"),
        create_semaphore: load!(required c"vkCreateSemaphore" => "Vulkan 1.0"),
        destroy_semaphore: load!(required c"vkDestroySemaphore" => "Vulkan 1.0"),
        get_semaphore_counter_value: load!(required c"vkGetSemaphoreCounterValue", c"vkGetSemaphoreCounterValueKHR" => "Vulkan 1.2 or VK_KHR_timeline_semaphore"),
        signal_semaphore: load!(required c"vkSignalSemaphore", c"vkSignalSemaphoreKHR" => "Vulkan 1.2 or VK_KHR_timeline_semaphore"),
        wait_semaphores: load!(required c"vkWaitSemaphores", c"vkWaitSemaphoresKHR" => "Vulkan 1.2 or VK_KHR_timeline_semaphore"),
        create_pipeline_layout: load!(required c"vkCreatePipelineLayout" => "Vulkan 1.0"),
        get_shader_module_create_info_identifier: if shader_module_identifier {
            load!(c"vkGetShaderModuleCreateInfoIdentifierEXT")
        } else {
            None
        },
        create_sampler: load!(required c"vkCreateSampler" => "Vulkan 1.0"),
        create_image: load!(required c"vkCreateImage" => "Vulkan 1.0"),
        destroy_image: load!(required c"vkDestroyImage" => "Vulkan 1.0"),
        create_image_view: load!(required c"vkCreateImageView" => "Vulkan 1.0"),
        destroy_image_view: load!(required c"vkDestroyImageView" => "Vulkan 1.0"),
        get_descriptor_ext: load!(c"vkGetDescriptorEXT"),

        cmd_begin_rendering: load!(c"vkCmdBeginRendering", c"vkCmdBeginRenderingKHR"),
        cmd_end_rendering: load!(c"vkCmdEndRendering", c"vkCmdEndRenderingKHR"),
        cmd_bind_pipeline: load!(required c"vkCmdBindPipeline" => "Vulkan 1.0"),
        cmd_push_constants: load!(required c"vkCmdPushConstants" => "Vulkan 1.0"),
        cmd_draw: load!(required c"vkCmdDraw" => "Vulkan 1.0"),
        cmd_draw_indexed: load!(required c"vkCmdDrawIndexed" => "Vulkan 1.0"),
        cmd_draw_indirect: load!(required c"vkCmdDrawIndirect" => "Vulkan 1.0"),
        cmd_draw_indexed_indirect: load!(required c"vkCmdDrawIndexedIndirect" => "Vulkan 1.0"),
        cmd_draw_indirect_count: load!(c"vkCmdDrawIndirectCount", c"vkCmdDrawIndirectCountKHR"),
        cmd_draw_indexed_indirect_count: load!(c"vkCmdDrawIndexedIndirectCount", c"vkCmdDrawIndexedIndirectCountKHR"),
        cmd_dispatch: load!(required c"vkCmdDispatch" => "Vulkan 1.0"),
        cmd_dispatch_indirect: load!(required c"vkCmdDispatchIndirect" => "Vulkan 1.0"),
        cmd_draw_mesh_tasks_ext: load!(c"vkCmdDrawMeshTasksEXT"),
        cmd_draw_mesh_tasks_indirect_ext: load!(c"vkCmdDrawMeshTasksIndirectEXT"),
        cmd_draw_mesh_tasks_indirect_count_ext: load!(c"vkCmdDrawMeshTasksIndirectCountEXT"),
        cmd_pipeline_barrier2: load!(required c"vkCmdPipelineBarrier2", c"vkCmdPipelineBarrier2KHR" => "Vulkan 1.3 or VK_KHR_synchronization2"),
        cmd_set_viewport_with_count: load!(c"vkCmdSetViewportWithCount", c"vkCmdSetViewportWithCountEXT"),
        cmd_set_scissor_with_count: load!(c"vkCmdSetScissorWithCount", c"vkCmdSetScissorWithCountEXT"),
        cmd_set_primitive_restart_enable: load!(required c"vkCmdSetPrimitiveRestartEnable", c"vkCmdSetPrimitiveRestartEnableEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state2, or VK_EXT_shader_object"),
        cmd_set_primitive_topology: load!(c"vkCmdSetPrimitiveTopology", c"vkCmdSetPrimitiveTopologyEXT"),
        cmd_set_blend_constants: load!(required c"vkCmdSetBlendConstants" => "Vulkan 1.0"),
        cmd_set_cull_mode: load!(required c"vkCmdSetCullMode", c"vkCmdSetCullModeEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state, or VK_EXT_shader_object"),
        cmd_set_front_face: load!(required c"vkCmdSetFrontFace", c"vkCmdSetFrontFaceEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state, or VK_EXT_shader_object"),
        cmd_set_stencil_reference: load!(required c"vkCmdSetStencilReference" => "Vulkan 1.0"),
        cmd_set_depth_bounds: load!(required c"vkCmdSetDepthBounds" => "Vulkan 1.0"),
        cmd_set_depth_bounds_test_enable: load!(c"vkCmdSetDepthBoundsTestEnable", c"vkCmdSetDepthBoundsTestEnableEXT"),
        cmd_set_depth_bias: load!(required c"vkCmdSetDepthBias" => "Vulkan 1.0"),
        cmd_set_stencil_compare_mask: load!(required c"vkCmdSetStencilCompareMask" => "Vulkan 1.0"),
        cmd_set_stencil_write_mask: load!(required c"vkCmdSetStencilWriteMask" => "Vulkan 1.0"),
        cmd_set_stencil_op: load!(required c"vkCmdSetStencilOp", c"vkCmdSetStencilOpEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state, or VK_EXT_shader_object"),
        cmd_set_depth_test_enable: load!(required c"vkCmdSetDepthTestEnable", c"vkCmdSetDepthTestEnableEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state, or VK_EXT_shader_object"),
        cmd_set_depth_write_enable: load!(required c"vkCmdSetDepthWriteEnable", c"vkCmdSetDepthWriteEnableEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state, or VK_EXT_shader_object"),
        cmd_set_depth_compare_op: load!(required c"vkCmdSetDepthCompareOp", c"vkCmdSetDepthCompareOpEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state, or VK_EXT_shader_object"),
        cmd_set_stencil_test_enable: load!(required c"vkCmdSetStencilTestEnable", c"vkCmdSetStencilTestEnableEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state, or VK_EXT_shader_object"),
        cmd_set_depth_bias_enable: load!(required c"vkCmdSetDepthBiasEnable", c"vkCmdSetDepthBiasEnableEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state2, or VK_EXT_shader_object"),
        cmd_set_polygon_mode: load!(required c"vkCmdSetPolygonModeEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_depth_clamp_enable: load!(required c"vkCmdSetDepthClampEnableEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_alpha_to_coverage_enable: load!(required c"vkCmdSetAlphaToCoverageEnableEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_logic_op_enable: load!(required c"vkCmdSetLogicOpEnableEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_sample_mask: load!(required c"vkCmdSetSampleMaskEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_quad_mask: load!(c"vkCmdSetQuadMaskPENGVIN"),
        cmd_set_color_blend_enable: load!(required c"vkCmdSetColorBlendEnableEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_color_blend_equation: load!(required c"vkCmdSetColorBlendEquationEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_color_write_mask: load!(required c"vkCmdSetColorWriteMaskEXT" => "VK_EXT_extended_dynamic_state3 or VK_EXT_shader_object"),
        cmd_set_line_width: load!(required c"vkCmdSetLineWidth" => "Vulkan 1.0"),
        cmd_set_rasterizer_discard_enable: load!(required c"vkCmdSetRasterizerDiscardEnable", c"vkCmdSetRasterizerDiscardEnableEXT" => "Vulkan 1.3, VK_EXT_extended_dynamic_state2, or VK_EXT_shader_object"),
        cmd_set_depth_clip_enable: load!(required c"vkCmdSetDepthClipEnableEXT" => DEPTH_CLIP_ENABLE),
        cmd_set_conservative_rasterization_mode: if conservative_rasterization {
            load!(c"vkCmdSetConservativeRasterizationModeEXT")
        } else {
            None
        },
        shader_objects: ShaderObjectFns {
            create_shaders: load!(required c"vkCreateShadersEXT" => SHADER_OBJECT),
            destroy_shader: load!(required c"vkDestroyShaderEXT" => SHADER_OBJECT),
            get_shader_binary_data: load!(required c"vkGetShaderBinaryDataEXT" => SHADER_OBJECT),
            cmd_bind_shaders: load!(required c"vkCmdBindShadersEXT" => SHADER_OBJECT),
            cmd_set_vertex_input: load!(required c"vkCmdSetVertexInputEXT" => SHADER_OBJECT),
            cmd_set_rasterization_samples: load!(required c"vkCmdSetRasterizationSamplesEXT" => SHADER_OBJECT),
            cmd_set_logic_op: load!(required c"vkCmdSetLogicOpEXT" => SHADER_OBJECT),
            cmd_set_alpha_to_one_enable: load!(required c"vkCmdSetAlphaToOneEnableEXT" => SHADER_OBJECT),
            cmd_set_patch_control_points: load!(required c"vkCmdSetPatchControlPointsEXT" => SHADER_OBJECT),
            cmd_set_tessellation_domain_origin: load!(required c"vkCmdSetTessellationDomainOriginEXT" => SHADER_OBJECT),
        },
        cmd_bind_vertex_buffers2: load!(c"vkCmdBindVertexBuffers2", c"vkCmdBindVertexBuffers2EXT"),
        cmd_bind_index_buffer: load!(required c"vkCmdBindIndexBuffer" => "Vulkan 1.0"),
        cmd_bind_index_buffer2: load!(c"vkCmdBindIndexBuffer2", c"vkCmdBindIndexBuffer2KHR"),
        cmd_copy_buffer: load!(required c"vkCmdCopyBuffer" => "Vulkan 1.0"),
        cmd_fill_buffer: load!(required c"vkCmdFillBuffer" => "Vulkan 1.0"),
        cmd_copy_buffer_to_image: load!(required c"vkCmdCopyBufferToImage" => "Vulkan 1.0"),
        cmd_copy_image_to_buffer: load!(required c"vkCmdCopyImageToBuffer" => "Vulkan 1.0"),
        cmd_copy_image: load!(required c"vkCmdCopyImage" => "Vulkan 1.0"),
        cmd_resolve_image: load!(required c"vkCmdResolveImage" => "Vulkan 1.0"),
        cmd_clear_color_image: load!(required c"vkCmdClearColorImage" => "Vulkan 1.0"),
        cmd_clear_depth_stencil_image: load!(required c"vkCmdClearDepthStencilImage" => "Vulkan 1.0"),
        cmd_execute_commands: load!(required c"vkCmdExecuteCommands" => "Vulkan 1.0"),
        cmd_clear_attachments: load!(required c"vkCmdClearAttachments" => "Vulkan 1.0"),
        cmd_bind_index_buffer3: load!(required c"vkCmdBindIndexBuffer3KHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_draw_indirect2: load!(required c"vkCmdDrawIndirect2KHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_draw_indexed_indirect2: load!(required c"vkCmdDrawIndexedIndirect2KHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_draw_indirect_count2: load!(required c"vkCmdDrawIndirectCount2KHR" => DEVICE_ADDRESS_INDIRECT_COUNT),
        cmd_draw_indexed_indirect_count2: load!(required c"vkCmdDrawIndexedIndirectCount2KHR" => DEVICE_ADDRESS_INDIRECT_COUNT),
        cmd_dispatch_indirect2: load!(required c"vkCmdDispatchIndirect2KHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_draw_mesh_tasks_indirect2: load!(c"vkCmdDrawMeshTasksIndirect2EXT"),
        cmd_draw_mesh_tasks_indirect_count2: load!(c"vkCmdDrawMeshTasksIndirectCount2EXT"),
        cmd_copy_memory: load!(required c"vkCmdCopyMemoryKHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_copy_memory_to_image: load!(required c"vkCmdCopyMemoryToImageKHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_copy_image_to_memory: load!(required c"vkCmdCopyImageToMemoryKHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_update_memory: load!(required c"vkCmdUpdateMemoryKHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_fill_memory: load!(required c"vkCmdFillMemoryKHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_write_marker: load!(required c"vkCmdWriteMarkerToMemoryAMD" => "VK_KHR_device_address_commands with VK_AMD_buffer_marker"),
        create_query_pool: load!(required c"vkCreateQueryPool" => "Vulkan 1.0"),
        destroy_query_pool: load!(required c"vkDestroyQueryPool" => "Vulkan 1.0"),
        reset_query_pool: load!(required c"vkResetQueryPool" => "Vulkan 1.2"),
        cmd_write_timestamp2: load!(c"vkCmdWriteTimestamp2"),
        get_query_pool_results: load!(c"vkGetQueryPoolResults"),
        cmd_begin_query: load!(required c"vkCmdBeginQuery" => "Vulkan 1.0"),
        cmd_end_query: load!(required c"vkCmdEndQuery" => "Vulkan 1.0"),
        cmd_copy_query_results: load!(required c"vkCmdCopyQueryPoolResultsToMemoryKHR" => DEVICE_ADDRESS_COMMANDS),
        cmd_begin_conditional_rendering: load!(c"vkCmdBeginConditionalRendering2EXT"),
        cmd_end_conditional_rendering: load!(c"vkCmdEndConditionalRenderingEXT"),
    })
}

fn init_backend() -> Result<VkBackend, String> {
    let mut why = String::new();
    let made = make_backend(&mut why).ok_or_else(|| {
        if why.is_empty() { "the d3d12x backend was not made".into() } else { why }
    });
    // The title's store hook wakes this thread and must never have to spawn it.
    crate::d3d12x::queue::start_drain();
    made
}

fn make_backend(why: &mut String) -> Option<VkBackend> {
    let ctx = match crate::vk::VkContext::global() {
        Ok(ctx) => ctx,
        Err(err) => {
            *why = format!("no Vulkan device: {err}");
            return None;
        }
    };
    let dev = ctx.device;
    let fns = match load_backend_fns(
        dev,
        ctx.inst.get_device_proc_addr,
        &ctx.device_name,
        ctx.extensions.shader_module_identifier,
        ctx.extensions.conservative_rasterization,
    ) {
        Ok(fns) => fns,
        Err(refusal) => {
            tracing::error!("{refusal}");
            *why = refusal.to_string();
            return None;
        }
    };

    let host = ctx.host();
    let host_gfx = match host.shader_generation() {
        Ok(generation) => generation,
        Err(refusal) => {
            tracing::error!("{refusal}");
            *why = refusal.to_string();
            return None;
        }
    };
    let Some(mut shader_target) = host.shader_target() else {
        tracing::error!("{}: {}", ctx.device_name, crate::vk::host::Refusal::NoTarget);
        return None;
    };
    if !ctx.extensions.mesh_shader {
        shader_target.emulate_mesh = true;
        shader_target.fragment_barycentric = false;
    }
    if !ctx.um_caps().bvh64 {
        shader_target.ray_nodes = pengvin_shader::spirv::RayNodes::Lowered;
    }

    if let Some(refusal) = host.structures_refusal() {
        tracing::error!("{}: {refusal}", ctx.device_name);
        *why = refusal.to_string();
        return None;
    }

    let graphics_family = ctx.graphics_queue().family();
    let compute_family = ctx.compute_queue().family();
    let transfer_family = ctx.transfer_queue().family();

    let descriptors = match crate::d3d12x::descriptors::DescriptorBackend::new(
        ctx,
        host.descriptors(),
        host_gfx,
    ) {
        Ok(descriptors) => descriptors,
        Err(err) => {
            tracing::error!(%err, "descriptor backend not made");
            *why = format!("descriptor backend not made: {err}");
            return None;
        }
    };
    let set_layouts = descriptors.set_layouts();

    let push_range = VkPushConstantRange {
        stage_flags: VK_SHADER_STAGE_ALL,
        offset: 0,
        size: SHARED_PUSH_RANGE_BYTES,
    };
    let layout_info = VkPipelineLayoutCreateInfo {
        s_type: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        p_next: std::ptr::null(),
        flags: 0,
        set_layout_count: set_layouts.len() as u32,
        p_set_layouts: if set_layouts.is_empty() {
            std::ptr::null()
        } else {
            set_layouts.as_ptr()
        },
        push_constant_range_count: 1,
        p_push_constant_ranges: &push_range,
    };
    let mut pipeline_layout = VK_NULL_HANDLE;
    let res = unsafe {
        (fns.create_pipeline_layout)(dev, &layout_info, std::ptr::null(), &mut pipeline_layout)
    };
    if res != VK_SUCCESS {
        tracing::error!(res, "vkCreatePipelineLayout failed");
        *why = format!("vkCreatePipelineLayout failed: {res}");
        return None;
    }

    let gfx11_native_buffers = host.unified_memory() && crate::d3d12x::card_formats::gfx11_native_on(host.gfx11_0());
    tracing::info!(
        device = %ctx.device_name,
        graphics_family,
        compute_family,
        transfer_family,
        lanes = ctx.lanes().len(),
        descriptor_buffer = ctx.descriptors().is_supported(),
        mesh_shader = fns.cmd_draw_mesh_tasks_ext.is_some(),
        module_identifiers = fns.get_shader_module_create_info_identifier.is_some(),
        ?host_gfx,
        shader_target = crate::vk::host::describe_target(&shader_target),
        gfx11_native_buffers,
        "d3d12x Vulkan 1.4 backend attached to single VkContext"
    );

    let mut props: crate::vk::ffi::VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
    unsafe { (ctx.inst.get_physical_device_properties)(ctx.physical_device, &mut props) };
    let object_store_identity = crate::d3d12x::object_store::ObjectStoreIdentity::of(
            (props.vendorID, props.deviceID),
            ctx.shader_binary_uuid,
            ctx.shader_binary_version,
            &object_layout(&descriptors.layout_description()),
        );
    let object_store = crate::d3d12x::object_store::ObjectStore::open(
        crate::d3d12x::object_store::resolve_object_store_dir(),
        object_store_identity,
    );
    super::pipeline::load_outputs(object_store.root());
    tracing::info!(
        dir = %object_store.root().display(),
        shader_binary_version = ctx.shader_binary_version,
        entries = object_store.entry_count(),
        "shader object store opened (#1701 D33)"
    );
    object_store.prune_other_identities();

            let mut props: crate::vk::ffi::VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
            unsafe { (ctx.inst.get_physical_device_properties)(ctx.physical_device, &mut props) };
    let timestamp_period = f64::from(f32::from_bits(props.limitsAndSparse[TIMESTAMP_PERIOD] as u32));
    let mut family_count = 0u32;
    // SAFETY: querying queue family count for a valid physical device.
    unsafe {
        (ctx.inst.get_physical_device_queue_family_properties)(
            ctx.physical_device,
            &mut family_count,
            std::ptr::null_mut(),
        );
    }
    let mut families = vec![crate::vk::ffi::VkQueueFamilyProperties::default(); family_count as usize];
    if family_count > 0 {
        // SAFETY: `families` has room for `family_count` queue family property structs.
        unsafe {
            (ctx.inst.get_physical_device_queue_family_properties)(
                ctx.physical_device,
                &mut family_count,
                families.as_mut_ptr(),
            );
        }
    }
    let queue_families: Vec<(u32, u32)> = families
        .iter()
        .take(family_count as usize)
        .map(|f| (f.queueFlags, f.timestampValidBits))
        .collect();

    let mut backend = VkBackend {
        ctx,
        device: dev,
        fns,
        graphics_family,
        compute_family,
        transfer_family,
        timestamp_period,
        queue_families,
        pipeline_layout,
        host_gfx,
        shader_target,
        descriptors,
        object_store,
        object_store_identity,
        stage_set: crate::d3d12x::objects::StageSet::graphics(
            ctx.tessellation_shader,
            ctx.geometry_shader,
            ctx.task_shader,
            ctx.extensions.mesh_shader,
        ),
        retiler: OnceLock::new(),
        presenter: Mutex::new(None),
        mesh_fallback: None,
    };
    if !ctx.extensions.mesh_shader {
        const OUT_BYTES: u64 = 128 * 1024 * 1024;
        const IND_BYTES: u64 = 4096;
        let out_buf = ctx.create_buffer(
            OUT_BYTES,
            crate::vk::ffi::VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            crate::vk::ffi::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
            true,
        );
        let ind_buf = ctx.create_buffer(
            IND_BYTES,
            crate::vk::ffi::VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | crate::vk::ffi::VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT,
            crate::vk::ffi::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
            true,
        );
        let prep_words = pengvin_shader::spirv::mesh_fallback::emit_mesh_indirect_prep();
        let prep_res = backend.create_shader_object(&ShaderObjectDesc {
            stage: VK_SHADER_STAGE_COMPUTE_BIT,
            next_stage: 0,
            flags: 0,
            code: ShaderCode::Spirv(&prep_words),
            required_subgroup_size: None,
        });
        match (out_buf, ind_buf, prep_res) {
            (Ok(ob), Ok(ib), Ok(prep_shader)) => {
                tracing::info!(
                    out_va = format_args!("{:#x}", ob.device_address),
                    out_mb = OUT_BYTES / (1024 * 1024),
                    indirect_va = format_args!("{:#x}", ib.device_address),
                    "mesh shader compute fallback initialized (VK_EXT_mesh_shader absent)"
                );
                backend.mesh_fallback = Some(MeshFallbackResources {
                    out_va: ob.device_address,
                    out_bytes: OUT_BYTES,
                    indirect_va: ib.device_address,
                    prep_shader,
                    _out_buf: ob,
                    _indirect_buf: ib,
                });
            }
            (ob, ib, pr) => {
                tracing::error!(
                    out_err = ?ob.err(),
                    ind_err = ?ib.err(),
                    prep_err = ?pr.err(),
                    "failed to initialize mesh shader compute fallback"
                );
            }
        }
    }
    Some(backend)
}

fn object_layout(description: &[u8]) -> Vec<u8> {
    let mut out = description.to_vec();
    for word in [VK_SHADER_STAGE_ALL, 0, SHARED_PUSH_RANGE_BYTES] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out
}

pub(crate) fn get() -> Option<&'static VkBackend> {
    BACKEND.get_or_init(init_backend).as_ref().ok()
}

pub(crate) fn initialized() -> Option<&'static VkBackend> {
    BACKEND.get().and_then(|b| b.as_ref().ok())
}

impl VkBackend {
    pub(crate) fn object_store_identity(&self) -> crate::d3d12x::object_store::ObjectStoreIdentity {
        self.object_store_identity
    }

    pub(crate) fn stored_object(&self, key: &[u8; 32]) -> Option<Vec<u8>> {
        self.object_store.load(key)
    }

    pub(crate) fn stored_object_by_spirv(&self, spirv_key: &[u8; 32]) -> Option<Vec<u8>> {
        self.object_store.load_spirv(spirv_key)
    }

    pub(crate) fn record_delta_hit(&self) {
        self.object_store.record_delta_hit();
    }

    pub(crate) fn keeps_objects(&self) -> bool {
        crate::d3d12x::object_store::ObjectStore::keeps()
    }

    pub(crate) fn object_is_stored(&self, key: &[u8; 32]) -> bool {
        self.object_store.contains(key)
    }

    pub(crate) fn object_is_stored_by_spirv(&self, spirv_key: &[u8; 32]) -> bool {
        self.object_store.contains_spirv(spirv_key)
    }

    pub(crate) fn store_object_with_spirv(
        &self,
        key: &[u8; 32],
        spirv_key: Option<&[u8; 32]>,
        replace_spirv: bool,
        binary: &[u8],
    ) -> std::io::Result<()> {
        let store = &self.object_store;
        store.save(key, binary)?;
        if let Some(sk) = spirv_key
            && (replace_spirv || !store.contains_spirv(sk))
        {
            let _ = store.save_spirv(sk, binary);
        }
        Ok(())
    }

    pub(crate) fn store_merged(&self, key: &[u8; 32], merged: &[u8; 32], variant: u32) -> std::io::Result<()> {
        self.object_store.save_merged(key, merged, variant).map(|_| ())
    }

    pub(crate) fn stored_merged(&self, key: &[u8; 32]) -> Option<([u8; 32], u32)> {
        self.object_store.load_merged(key)
    }

    pub(crate) fn stage_set(&self) -> &crate::d3d12x::objects::StageSet {
        &self.stage_set
    }
}

pub(crate) fn object_store_stats() -> Option<String> {
    Some(initialized()?.object_store.stats().summary())
}

pub(crate) fn ready() -> Result<(), String> {
    match BACKEND.get_or_init(init_backend) {
        Ok(_) => Ok(()),
        Err(why) => Err(why.clone()),
    }
}

impl VkBackend {
    pub(crate) fn queue_family(&self, kind: QueueKind) -> u32 {
        match kind {
            QueueKind::Graphics => self.graphics_family,
            QueueKind::Compute => self.compute_family,
            QueueKind::Transfer => self.transfer_family,
        }
    }

    pub(crate) fn queue_kind_for_family(
        family: u32,
        graphics_family: u32,
        compute_family: u32,
    ) -> QueueKind {
        if family == graphics_family {
            QueueKind::Graphics
        } else if family == compute_family {
            QueueKind::Compute
        } else {
            QueueKind::Transfer
        }
    }

    pub(crate) fn barrier_queue_kind(&self, kind: QueueKind) -> QueueKind {
        Self::queue_kind_for_family(
            self.queue_family(kind),
            self.graphics_family,
            self.compute_family,
        )
    }

    pub(crate) fn copies_on_dma(&self) -> bool {
        self.transfer_family != self.compute_family && self.transfer_family != self.graphics_family
    }

    pub(crate) fn create_family_pool(&self, family: u32) -> Option<VkCommandPool> {
        let info = VkCommandPoolCreateInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queue_family_index: family,
        };
        let mut pool = VK_NULL_HANDLE;
        let res = unsafe {
            (self.fns.create_command_pool)(self.device, &info, std::ptr::null(), &mut pool)
        };
        if res == VK_SUCCESS {
            COMMAND_POOLS.lock().unwrap_or_else(|e| e.into_inner()).insert(pool, 0);
        }
        (res == VK_SUCCESS).then_some(pool)
    }

    pub(crate) fn destroy_command_pool(&self, pool: VkCommandPool) {
        if pool != VK_NULL_HANDLE {
            if let Some(held) = COMMAND_POOLS.lock().unwrap_or_else(|e| e.into_inner()).remove(&pool) {
                COMMAND_BUFFERS_FREED.fetch_add(held, Ordering::Relaxed);
            }
            unsafe { (self.fns.destroy_command_pool)(self.device, pool, std::ptr::null()) };
        }
    }

    pub(crate) fn reset_command_pool(&self, pool: VkCommandPool) -> bool {
        if pool == VK_NULL_HANDLE {
            return true;
        }
        unsafe { (self.fns.reset_command_pool)(self.device, pool, 0) == VK_SUCCESS }
    }

    pub(crate) fn allocate_command_buffer(
        &self,
        pool: VkCommandPool,
        secondary: bool,
    ) -> Option<VkCommandBuffer> {
        let info = VkCommandBufferAllocateInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            p_next: std::ptr::null(),
            command_pool: pool,
            level: if secondary {
                VK_COMMAND_BUFFER_LEVEL_SECONDARY
            } else {
                VK_COMMAND_BUFFER_LEVEL_PRIMARY
            },
            command_buffer_count: 1,
        };
        let mut cmd = 0usize;
        let res = unsafe { (self.fns.allocate_command_buffers)(self.device, &info, &mut cmd) };
        if res == VK_SUCCESS && cmd != 0 {
            *COMMAND_POOLS.lock().unwrap_or_else(|e| e.into_inner()).entry(pool).or_default() += 1;
        }
        (res == VK_SUCCESS && cmd != 0).then_some(cmd)
    }

    /// Mesa's common command pool keeps freed command buffers (`vk_command_buffer_recycle_or_destroy`); trimming the pool destroys them.
    pub(crate) fn free_command_buffers(&self, pool: VkCommandPool, cmds: &[VkCommandBuffer]) {
        if pool == VK_NULL_HANDLE || cmds.is_empty() {
            return;
        }
        unsafe {
            (self.fns.free_command_buffers)(self.device, pool, cmds.len() as u32, cmds.as_ptr());
            (self.fns.trim_command_pool)(self.device, pool, 0);
        }
        if let Some(n) = COMMAND_POOLS.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&pool) {
            *n = n.saturating_sub(cmds.len() as u64);
        }
        COMMAND_BUFFERS_FREED.fetch_add(cmds.len() as u64, Ordering::Relaxed);
    }

    pub(crate) fn create_query_pool(&self, query_type: u32, count: u32, statistics: u32) -> Option<VkQueryPool> {
        let info = VkQueryPoolCreateInfo {
            s_type: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            query_type,
            query_count: count,
            pipeline_statistics: statistics,
        };
        let mut pool = VK_NULL_HANDLE;
        let res = unsafe { (self.fns.create_query_pool)(self.device, &info, std::ptr::null(), &mut pool) };
        if res != VK_SUCCESS || pool == VK_NULL_HANDLE {
            return None;
        }
        unsafe { (self.fns.reset_query_pool)(self.device, pool, 0, count) };
        Some(pool)
    }

    pub(crate) fn timestamp_pool(&self, count: u32) -> Option<VkQueryPool> {
        self.fns.cmd_write_timestamp2?;
        self.fns.get_query_pool_results?;
        self.create_query_pool(VK_QUERY_TYPE_TIMESTAMP, count, 0)
    }

    pub(crate) fn reset_queries(&self, pool: VkQueryPool, first: u32, count: u32) {
        unsafe { (self.fns.reset_query_pool)(self.device, pool, first, count) };
    }

    pub(crate) fn write_timestamp(&self, cmd: VkCommandBuffer, stage: VkPipelineStageFlags2, pool: VkQueryPool, query: u32) -> bool {
        let Some(write) = self.fns.cmd_write_timestamp2 else {
            return false;
        };
        unsafe { write(cmd, stage, pool, query) };
        true
    }

    pub(crate) fn query_results<const N: usize>(&self, pool: VkQueryPool, first: u32) -> Option<[u64; N]> {
        let get = self.fns.get_query_pool_results?;
        let mut out = [0u64; N];
        let res = unsafe { get(self.device, pool, first, N as u32, size_of_val(&out), out.as_mut_ptr().cast(), 8, VK_QUERY_RESULT_64_BIT) };
        (res == VK_SUCCESS).then_some(out)
    }

    pub(crate) fn query_words_available(&self, pool: VkQueryPool, first: u32, count: u32, fields: usize) -> Option<Vec<u64>> {
        let get = self.fns.get_query_pool_results?;
        let stride = fields + 1;
        let mut out = vec![0u64; count as usize * stride];
        let flags = VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT;
        let res = unsafe { get(self.device, pool, first, count, size_of_val(&out[..]), out.as_mut_ptr().cast(), 8 * stride as u64, flags) };
        (res == VK_SUCCESS || res == crate::vk::ffi::VK_NOT_READY).then_some(out)
    }

    pub(crate) fn query_results_available(&self, pool: VkQueryPool, first: u32, count: u32) -> Option<Vec<Option<u64>>> {
        let get = self.fns.get_query_pool_results?;
        let mut out = vec![[0u64; 2]; count as usize];
        let flags = VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT;
        let res = unsafe { get(self.device, pool, first, count, size_of_val(&out[..]), out.as_mut_ptr().cast(), 16, flags) };
        (res == VK_SUCCESS || res == crate::vk::ffi::VK_NOT_READY).then(|| out.into_iter().map(|[value, available]| (available != 0).then_some(value)).collect())
    }

    pub(crate) fn no_target_area(&self) -> (u32, u32) {
        static AREA: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
        *AREA.get_or_init(|| {
            let mut props: crate::vk::ffi::VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
            unsafe { (self.ctx.inst.get_physical_device_properties)(self.ctx.physical_device, &mut props) };
            let width = (props.limitsAndSparse[45] >> 32) as u32;
            let height = props.limitsAndSparse[46] as u32;
            (width.clamp(4096, 16384), height.clamp(4096, 16384))
        })
    }

    pub(crate) fn timestamps(&self, lane: usize) -> (f64, bool) {
        let bits = self
            .queue_families
            .get(self.lane_family(lane) as usize)
            .map_or(0, |&(_, bits)| bits);
        (self.timestamp_period, bits != 0 && self.timestamp_period > 0.0)
    }

    pub(crate) fn supports_clock_query(&self, family: u32) -> bool {
        self.queue_families
            .get(family as usize)
            .is_some_and(|&(flags, bits)| {
                clock_query_supported(
                    flags,
                    bits,
                    self.timestamp_period,
                    self.fns.cmd_write_timestamp2.is_some(),
                )
            })
    }

    pub(crate) fn reset_query_pool(&self, pool: VkQueryPool, count: u32) {
        unsafe { (self.fns.reset_query_pool)(self.device, pool, 0, count) };
    }

    pub(crate) fn destroy_query_pool(&self, pool: VkQueryPool) {
        if pool != VK_NULL_HANDLE {
            unsafe { (self.fns.destroy_query_pool)(self.device, pool, std::ptr::null()) };
        }
    }

    pub(crate) fn begin_command_buffer(&self, cmd: VkCommandBuffer) -> bool {
        self.begin_command_buffer_for(cmd, 0)
    }

    pub(crate) fn begin_command_buffer_for(&self, cmd: VkCommandBuffer, owner: u64) -> bool {
        let info = VkCommandBufferBeginInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            p_next: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_SIMULTANEOUS_USE_BIT,
            p_inheritance_info: std::ptr::null(),
        };
        let begun = unsafe { (self.fns.begin_command_buffer)(cmd, &info) == VK_SUCCESS };
        if begun {
            crate::vk::probe::began(cmd, owner);
        }
        begun
    }

    pub(crate) fn end_command_buffer(&self, cmd: VkCommandBuffer) -> bool {
        crate::vk::probe::ending(cmd);
        unsafe { (self.fns.end_command_buffer)(cmd) == VK_SUCCESS }
    }



    pub(crate) fn reset_command_buffer(&self, cmd: VkCommandBuffer) -> bool {
        unsafe { (self.fns.reset_command_buffer)(cmd, 0) == VK_SUCCESS }
    }

    pub(crate) fn create_timeline_semaphore(&self, initial: u64) -> Option<VkSemaphore> {
        let ty = VkSemaphoreTypeCreateInfo {
            s_type: VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
            p_next: std::ptr::null(),
            semaphore_type: VK_SEMAPHORE_TYPE_TIMELINE,
            initial_value: initial,
        };
        let info = VkSemaphoreCreateInfo {
            s_type: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
            p_next: (&raw const ty).cast(),
            flags: 0,
        };
        let mut sem = VK_NULL_HANDLE;
        let res =
            unsafe { (self.fns.create_semaphore)(self.device, &info, std::ptr::null(), &mut sem) };
        (res == VK_SUCCESS && sem != VK_NULL_HANDLE).then_some(sem)
    }

    pub(crate) fn destroy_semaphore(&self, sem: VkSemaphore) {
        if sem != VK_NULL_HANDLE {
            unsafe { (self.fns.destroy_semaphore)(self.device, sem, std::ptr::null()) };
        }
    }

    pub(crate) fn semaphore_value(&self, sem: VkSemaphore) -> u64 {
        self.semaphore_read(sem).unwrap_or(0)
    }

    pub(crate) fn semaphore_read(&self, sem: VkSemaphore) -> Result<u64, VkResult> {
        let mut val = 0u64;
        let res = unsafe { (self.fns.get_semaphore_counter_value)(self.device, sem, &mut val) };
        if res == crate::vk::ffi::VK_ERROR_DEVICE_LOST {
            super::report_failure("VK_ERROR_DEVICE_LOST in vkGetSemaphoreCounterValue", true);
        }
        if res == VK_SUCCESS { Ok(val) } else { Err(res) }
    }

    pub(crate) fn signal_semaphore(&self, sem: VkSemaphore, value: u64) -> bool {
        let info = VkSemaphoreSignalInfo {
            s_type: VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
            p_next: std::ptr::null(),
            semaphore: sem,
            value,
        };
        let res = unsafe { (self.fns.signal_semaphore)(self.device, &info) };
        if res == crate::vk::ffi::VK_ERROR_DEVICE_LOST {
            super::report_failure("VK_ERROR_DEVICE_LOST in vkSignalSemaphore", true);
        }
        res == VK_SUCCESS
    }

    pub(crate) fn wait_semaphores(&self, points: &[(VkSemaphore, u64)], any: bool, timeout_ns: u64) -> bool {
        let many: (Vec<VkSemaphore>, Vec<u64>);
        let (sems, vals) = match points {
            [] => return true,
            [(sem, value)] => (std::slice::from_ref(sem), std::slice::from_ref(value)),
            _ => {
                many = points.iter().copied().unzip();
                (many.0.as_slice(), many.1.as_slice())
            }
        };
        let info = VkSemaphoreWaitInfo {
            s_type: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            p_next: std::ptr::null(),
            flags: if any { VK_SEMAPHORE_WAIT_ANY_BIT } else { 0 },
            semaphore_count: sems.len() as u32,
            p_semaphores: sems.as_ptr(),
            p_values: vals.as_ptr(),
        };
        let _waiting = pengvin_probe::waiting(pengvin_probe::Wait::Fence, 0, 0);
        crate::vk::context::wait_gpu(timeout_ns, "VK_ERROR_DEVICE_LOST in vkWaitSemaphores", |ns| {
            unsafe { (self.fns.wait_semaphores)(self.device, &info, ns) }
        }) == VK_SUCCESS
    }

    pub(crate) fn lanes(&self) -> usize {
        self.ctx.lanes().len()
    }

    pub(crate) fn urgent_lane(&self) -> Option<usize> {
        self.ctx.urgent_lane().filter(|&lane| self.lane_kept_apart(lane))
    }

    pub(crate) fn kept_lane(&self) -> Option<usize> {
        self.ctx.kept_lane().filter(|&lane| self.lane_kept_apart(lane))
    }

    fn lane_kept_apart(&self, lane: usize) -> bool {
        lane < self.lanes().min(crate::d3d12x::sync::LANES) && !self.lane_is_dma(lane)
    }

    pub(crate) fn lane_family(&self, lane: usize) -> u32 {
        self.ctx.lanes().get(lane).map_or(self.graphics_family, |q| q.family())
    }

    pub(crate) fn lane_is_dma(&self, lane: usize) -> bool {
        self.copies_on_dma() && self.lane_family(lane) == self.transfer_family
    }

    pub(crate) fn queue_submit2(
        &self,
        lane: usize,
        cmds: &[VkCommandBuffer],
        waits: &[(VkSemaphore, u64)],
        signals: &[(VkSemaphore, u64)],
    ) -> Result<(), VkResult> {
        let card = self.ctx.card_waits_unlocked()?;
        self.queue_submit_batches(lane, cmds, waits, signals, &card, false, false, None)
    }

    pub(crate) fn queue_submit2_with_card(
        &self,
        lane: usize,
        cmds: &[VkCommandBuffer],
        waits: &[(VkSemaphore, u64)],
        signals: &[(VkSemaphore, u64)],
        card_waits: &[(VkSemaphore, u64)],
    ) -> Result<(), VkResult> {
        self.queue_submit_batches(lane, cmds, waits, signals, card_waits, false, false, None)
    }

    pub(crate) fn queue_submit_title_batch(
        &self,
        lane: usize,
        cmds: &[VkCommandBuffer],
        waits: &[(VkSemaphore, u64)],
        signals: &[(VkSemaphore, u64)],
        card_waits: &[(VkSemaphore, u64)],
        ordered_completion: bool,
        title: bool,
        mark: Option<crate::frame::PresentMark>,
    ) -> Result<(), VkResult> {
        self.queue_submit_batches(lane, cmds, waits, signals, card_waits, ordered_completion, title, mark)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn queue_submit2_with_prologue(
        &self,
        lane: usize,
        prologue_cmds: &[VkCommandBuffer],
        prologue_waits: &[(VkSemaphore, u64)],
        prologue_signals: &[(VkSemaphore, u64)],
        cmds: &[VkCommandBuffer],
        waits: &[(VkSemaphore, u64)],
        signals: &[(VkSemaphore, u64)],
        ordered_completion: bool,
        card_waits: &[(VkSemaphore, u64)],
        title: bool,
        mark: Option<crate::frame::PresentMark>,
    ) -> Result<(), VkResult> {
        let prologue = SubmitBatch::new(prologue_cmds, prologue_waits, prologue_signals, card_waits);
        let main = SubmitBatch::new(cmds, waits, signals, card_waits);
        let timing = title.then(|| TitleBatch::new(true, signals, mark));
        self.send_batches(lane, Some(&prologue), &main, ordered_completion, timing)
    }

    fn queue_submit_batches(
        &self,
        lane: usize,
        cmds: &[VkCommandBuffer],
        waits: &[(VkSemaphore, u64)],
        signals: &[(VkSemaphore, u64)],
        card_waits: &[(VkSemaphore, u64)],
        ordered_completion: bool,
        title: bool,
        mark: Option<crate::frame::PresentMark>,
    ) -> Result<(), VkResult> {
        let _submitting = pengvin_probe::span!("vk: work is submitted", lane);
        let main = SubmitBatch::new(cmds, waits, signals, card_waits);
        let timing = title.then(|| TitleBatch::new(false, signals, mark));
        self.send_batches(lane, None, &main, ordered_completion, timing)
    }

    fn send_batches(
        &self,
        lane: usize,
        prologue: Option<&SubmitBatch>,
        main: &SubmitBatch,
        ordered_completion: bool,
        timing: Option<TitleBatch>,
    ) -> Result<(), VkResult> {
        let (signals, completion) = if ordered_completion {
            let Some((last, rest)) = main.signals.split_last() else {
                return Err(crate::vk::ffi::VK_ERROR_INITIALIZATION_FAILED);
            };
            (rest, std::slice::from_ref(last))
        } else {
            (main.signals.as_slice(), &[][..])
        };
        let submit = main.info(signals);
        let after = VkSubmitInfo2 {
            wait_semaphore_info_count: 0,
            p_wait_semaphore_infos: std::ptr::null(),
            command_buffer_info_count: 0,
            p_command_buffer_infos: std::ptr::null(),
            signal_semaphore_info_count: completion.len() as u32,
            p_signal_semaphore_infos: completion.as_ptr(),
            ..submit
        };
        let first = prologue.map_or(submit, |p| p.info(&p.signals));
        let batches = [first, submit, after];
        let from = usize::from(prologue.is_none());
        let to = 2 + usize::from(ordered_completion);
        self.submit_raw(lane, &batches[from..to], prologue.is_some(), timing)
    }

    fn submission_markers(
        &self,
        lane: usize,
        point: (VkSemaphore, u64),
        epoch: u64,
    ) -> Option<([VkCommandBuffer; 2], Arc<CompositionQuery>)> {
        let mut queries = SUBMISSION_QUERIES
            .get(lane)?
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let SubmissionQueries { clock, pool, slots } = &mut *queries;
        let family = self.lane_family(lane);
        let clock = clock
            .get_or_init(|| CompositionClock::for_queue(self.ctx, family))
            .as_ref()?;
        let completed = self.semaphore_read(point.0).ok();
        let reusable = slots.iter_mut().find(|slot| {
            Arc::strong_count(&slot.query) == 1
                && slot.point.is_none_or(|(sem, value)| {
                    sem == point.0 && completed.is_some_and(|done| done >= value)
                })
        });
        let slot = if let Some(slot) = reusable {
            slot
        } else {
            if slots.len() == QUERY_SLOTS_PER_LANE {
                return None;
            }
            if pool.is_none() {
                *pool = self.create_family_pool(family);
            }
            let query = clock.allocate(self.ctx)?;
            let markers = self.record_submission_markers((*pool)?, &query)?;
            slots.push(SubmissionQuery {
                query,
                markers,
                point: None,
            });
            slots.last_mut()?
        };
        // The existing lane timeline protects marker command buffers and their query pool from reuse in flight.
        clock.reset(Arc::get_mut(&mut slot.query)?, epoch);
        slot.point = Some(point);
        Some((slot.markers, Arc::clone(&slot.query)))
    }

    fn record_submission_markers(
        &self,
        pool: VkCommandPool,
        query: &CompositionQuery,
    ) -> Option<[VkCommandBuffer; 2]> {
        let start = self.allocate_command_buffer(pool, false)?;
        let Some(end) = self.allocate_command_buffer(pool, false) else {
            self.free_command_buffers(pool, &[start]);
            return None;
        };
        let markers = [start, end];
        for (index, (cmd, stage)) in markers
            .into_iter()
            .zip([
                VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
                VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT,
            ])
            .enumerate()
        {
            if !self.begin_command_buffer(cmd)
                || !self.write_timestamp(cmd, stage, query.pool, index as u32)
                || !self.end_command_buffer(cmd)
            {
                self.free_command_buffers(pool, &markers);
                return None;
            }
        }
        Some(markers)
    }

    fn submit_raw(
        &self,
        lane: usize,
        batches: &[VkSubmitInfo2],
        inline: bool,
        title_timing: Option<TitleBatch>,
    ) -> Result<(), VkResult> {
        let Some(queue_handle) = self.ctx.lanes().get(lane) else {
            return Err(crate::vk::ffi::VK_ERROR_INITIALIZATION_FAILED);
        };
        if crate::d3d12x::sends::on() {
            let counted: Vec<_> = batches
                .iter()
                .map(|b| crate::d3d12x::sends::Batch {
                    cmds: b.command_buffer_info_count,
                    waits: b.wait_semaphore_info_count,
                    signals: b.signal_semaphore_info_count,
                })
                .collect();
            crate::d3d12x::sends::sent(lane, &counted, inline);
        }
        let queue = queue_handle.lock();
        let mut timed_batches;
        let command_infos;
        use crate::light::Stage;
        let mut light = None;
        let graphics = lane == super::sync::GRAPHICS;
        let stage = if graphics { Stage::GraphicsBatch } else { Stage::ComputeBatch };
        let submission = if let Some(title) = title_timing
            && batches[title.index].command_buffer_info_count != 0
            && (title.mark.is_some() || (title.completion.is_some() && crate::light::sample_gpu(stage)))
        {
            if let Some((markers, query)) = title
                .completion
                .and_then(|point| self.submission_markers(lane, point, title.mark.map_or(crate::light::QUERY_EPOCH, |m| m.epoch)))
            {
                timed_batches = batches.to_vec();
                command_infos = title.timestamp_commands(batches, markers);
                title.install(&mut timed_batches, &command_infos);
                if let Some(mark) = title.mark {
                    if crate::frame::record_title_submission(mark, graphics, Some(query)) { &timed_batches } else { batches }
                } else {
                    light = Some(query);
                    &timed_batches
                }
            } else {
                if let Some(mark) = title.mark { crate::frame::record_title_submission(mark, graphics, None); }
                batches
            }
        } else {
            batches
        };
        let res = if lane == super::sync::GRAPHICS && crate::vk::anti_lag::pacer_active() {
            const _: () = assert!(
                size_of::<VkSubmitInfo2>() == size_of::<crate::vk::ffi::VkSubmitInfo2>()
            );
            // SAFETY: identical #[repr(C)] Vulkan VkSubmitInfo2 layout, and `queue` is held.
            let ffi_submits = unsafe {
                std::slice::from_raw_parts(
                    submission.as_ptr().cast::<crate::vk::ffi::VkSubmitInfo2>(),
                    submission.len(),
                )
            };
            unsafe {
                crate::vk::frame_pacer::submit2(self.ctx, *queue, ffi_submits, VK_NULL_HANDLE)
            }
        } else {
            unsafe {
                (self.fns.queue_submit2)(
                    *queue,
                    submission.len() as u32,
                    submission.as_ptr(),
                    VK_NULL_HANDLE,
                )
            }
        };
        if res == VK_SUCCESS && let Some(query) = light {
            crate::light::query(stage, query);
        }
        let handle = *queue;
        if res == VK_SUCCESS && crate::vk::probe::on() {
            for batch in batches {
                let cmds = (0..batch.command_buffer_info_count as usize).map(|at| unsafe { (*batch.p_command_buffer_infos.add(at)).command_buffer });
                let wait = (0..batch.wait_semaphore_info_count as usize).map(|at| unsafe { &*batch.p_wait_semaphore_infos.add(at) });
                let signal = (0..batch.signal_semaphore_info_count as usize).map(|at| unsafe { &*batch.p_signal_semaphore_infos.add(at) });
                crate::vk::probe::submitted(handle, self.lane_family(lane), lane as u32, cmds,
                    wait.map(|s| (s.semaphore, s.value, s.stage_mask, false)).chain(signal.map(|s| (s.semaphore, s.value, s.stage_mask, true))));
            }
        }
        drop(queue);
        if res == crate::vk::ffi::VK_ERROR_DEVICE_LOST {
            super::report_failure("VK_ERROR_DEVICE_LOST in vkQueueSubmit2", true);
        }
        if res == VK_SUCCESS { Ok(()) } else { Err(res) }
    }

    fn subgroup_size_for_stage(&self, stage_bit: u32, wave64: bool) -> Option<u32> {
        required_subgroup_size(
            self.ctx.subgroup_size_control,
            &self.ctx.subgroup_size_props,
            stage_bit,
            crate::vk::host::wave_lanes(wave64, self.shader_target.wave64),
        )
    }

    /// The card's own per-pixel sample mask, where the translation does not read it as a push word.
    pub(crate) fn quad_mask_on_card(&self) -> Option<crate::vk::ffi::PFN_vkCmdSetQuadMaskPENGVIN> {
        self.fns.cmd_set_quad_mask.filter(|_| !self.shader_target.quad_mask_word)
    }

    /// The console's rect list is drawn as triangles behind a geometry stage of ours.
    pub(crate) fn rects_through_our_stage(&self) -> bool {
        !self.ctx.host().provider.rect_lists_on_card && self.ctx.geometry_shader
    }

    pub(crate) fn shader_object_subgroups(&self, stage_bit: u32, wave64: bool) -> StageSubgroups {
        let required_size = self.subgroup_size_for_stage(stage_bit, wave64);
        let stage_flags = if stage_bit == VK_SHADER_STAGE_COMPUTE_BIT {
            compute_stage_flags(self.ctx.compute_full_subgroups, required_size.is_some(), self.shader_target.wave64)
        } else {
            0
        };
        StageSubgroups { required_size, flags: shader_object_flags(stage_flags) }
    }

    pub(crate) fn create_shader_object(&self, desc: &ShaderObjectDesc) -> Result<VkShaderEXT, String> {
        let objects = &self.fns.shader_objects;
        let rss_info = desc.required_subgroup_size.map(|required_subgroup_size| {
            VkPipelineShaderStageRequiredSubgroupSizeCreateInfo {
                s_type: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO,
                p_next: std::ptr::null(),
                required_subgroup_size,
            }
        });
        let set_layouts = self.descriptors.set_layouts();
        let push_range = crate::vk::ffi::VkPushConstantRange {
            stageFlags: VK_SHADER_STAGE_ALL,
            offset: 0,
            size: SHARED_PUSH_RANGE_BYTES,
        };
        // A binary is read from 16-byte aligned memory.
        let aligned: Vec<u128>;
        let (code_type, code_size, p_code): (u32, usize, *const c_void) = match desc.code {
            ShaderCode::Spirv(words) => {
                (crate::vk::ffi::VK_SHADER_CODE_TYPE_SPIRV_EXT, words.len() * 4, words.as_ptr().cast())
            }
            ShaderCode::Binary(bytes) if (bytes.as_ptr() as usize).is_multiple_of(16) => {
                (crate::vk::ffi::VK_SHADER_CODE_TYPE_BINARY_EXT, bytes.len(), bytes.as_ptr().cast())
            }
            ShaderCode::Binary(bytes) => {
                aligned = aligned_16(bytes);
                (crate::vk::ffi::VK_SHADER_CODE_TYPE_BINARY_EXT, bytes.len(), aligned.as_ptr().cast())
            }
        };
        if code_size == 0 {
            return Err(format!("no code for the object of stage {:#x}", desc.stage));
        }
        let info = crate::vk::ffi::VkShaderCreateInfoEXT {
            sType: crate::vk::ffi::VK_STRUCTURE_TYPE_SHADER_CREATE_INFO_EXT,
            pNext: rss_info.as_ref().map_or(std::ptr::null(), |r| (&raw const *r).cast()),
            flags: desc.flags,
            stage: desc.stage,
            nextStage: desc.next_stage,
            codeType: code_type,
            codeSize: code_size,
            pCode: p_code,
            pName: c"main".as_ptr().cast(),
            setLayoutCount: set_layouts.len() as u32,
            pSetLayouts: if set_layouts.is_empty() { std::ptr::null() } else { set_layouts.as_ptr() },
            pushConstantRangeCount: 1,
            pPushConstantRanges: &push_range,
            pSpecializationInfo: std::ptr::null(),
        };
        let mut shader: VkShaderEXT = VK_NULL_HANDLE;
        let out = &raw mut shader;
        let create = || unsafe { (objects.create_shaders)(self.device, 1, &info, std::ptr::null(), out) };
        let res = match desc.code {
            ShaderCode::Spirv(words) => {
                let is_heavy = crate::d3d12x::compiler::in_heavy_job()
                    || crate::d3d12x::compiler::classify_spirv(words) == crate::d3d12x::compiler::JobWeight::Heavy;
                let _heavy = if is_heavy {
                    waited(|| crate::d3d12x::compiler::acquire_heavy_permit(words.len()))
                } else {
                    None
                };
                let _permit = waited(|| acquire_compile_permit(self.ctx.host().compile));
                given_to_the_compiler("stage object");
                in_driver(create)
            }
            ShaderCode::Binary(_) => in_driver(create),
        };
        if res == VK_SUCCESS && shader != VK_NULL_HANDLE {
            Ok(shader)
        } else {
            self.destroy_shader_object(shader);
            Err(format!("vkCreateShadersEXT failed ({res})"))
        }
    }

    pub(crate) fn destroy_shader_object(&self, shader: VkShaderEXT) {
        if shader != VK_NULL_HANDLE {
            unsafe { (self.fns.shader_objects.destroy_shader)(self.device, shader, std::ptr::null()) };
        }
    }

    pub(crate) fn shader_object_binary(&self, shader: VkShaderEXT) -> Result<Vec<u8>, String> {
        let objects = &self.fns.shader_objects;
        let mut size = 0usize;
        let res = unsafe { (objects.get_shader_binary_data)(self.device, shader, &mut size, std::ptr::null_mut()) };
        if res != VK_SUCCESS || size == 0 {
            return Err(format!("vkGetShaderBinaryDataEXT failed for the size ({res}, {size} bytes)"));
        }
        // The driver writes to 16-byte aligned memory.
        let mut aligned = vec![0u128; size.div_ceil(16)];
        let asked = size;
        let res = unsafe {
            (objects.get_shader_binary_data)(self.device, shader, &mut size, aligned.as_mut_ptr().cast())
        };
        if res != VK_SUCCESS || size != asked {
            return Err(format!("vkGetShaderBinaryDataEXT failed ({res}, {size} of {asked} bytes)"));
        }
        Ok(unsafe { std::slice::from_raw_parts(aligned.as_ptr().cast::<u8>(), size) }.to_vec())
    }

    #[inline]
    pub(crate) fn cmd_bind_shaders(&self, cmd: VkCommandBuffer, stages: &[u32], shaders: &[VkShaderEXT]) {
        assert_eq!(stages.len(), shaders.len());
        unsafe {
            (self.fns.shader_objects.cmd_bind_shaders)(cmd, stages.len() as u32, stages.as_ptr(), shaders.as_ptr())
        };
    }

    pub(crate) fn create_image(
        &self,
        dimension: u32,
        format: VkFormat,
        width: u32,
        height: u32,
        depth_or_layers: u32,
        mip_levels: u32,
        samples: u32,
        usage: u32,
    ) -> Option<VkImage> {
        let (image_type, extent, array_layers) = match dimension {
            2 => (
                0,
                VkExtent3D {
                    width: width.max(1),
                    height: 1,
                    depth: 1,
                },
                depth_or_layers.max(1),
            ),
            4 => (
                2,
                VkExtent3D {
                    width: width.max(1),
                    height: height.max(1),
                    depth: depth_or_layers.max(1),
                },
                1,
            ),
            _ => (
                1,
                VkExtent3D {
                    width: width.max(1),
                    height: height.max(1),
                    depth: 1,
                },
                depth_or_layers.max(1),
            ),
        };
        let flags = if dimension == 3 && array_layers >= 6 && width == height {
            0x0000_0010 | 0x0000_0008
        } else {
            0x0000_0008
        };
        let info = VkImageCreateInfo {
            s_type: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags,
            image_type,
            format,
            extent,
            mip_levels: mip_levels.max(1),
            array_layers,
            samples: samples.max(1),
            tiling: 0,
            usage,
            sharing_mode: 0,
            queue_family_index_count: 0,
            p_queue_family_indices: std::ptr::null(),
            initial_layout: VK_IMAGE_LAYOUT_UNDEFINED,
        };
        let mut image = VK_NULL_HANDLE;
        let res =
            unsafe { (self.fns.create_image)(self.device, &info, std::ptr::null(), &mut image) };
        (res == VK_SUCCESS && image != VK_NULL_HANDLE).then_some(image)
    }

    pub(crate) fn destroy_image(&self, image: VkImage) {
        if image != VK_NULL_HANDLE {
            unsafe { (self.fns.destroy_image)(self.device, image, std::ptr::null()) };
        }
    }

    pub(crate) fn create_image_view(
        &self,
        image: VkImage,
        view_type: u32,
        format: VkFormat,
        components: VkComponentMapping,
        range: VkImageSubresourceRange,
        usage: u32,
        min_lod: f32,
        linear: bool,
    ) -> Option<VkImageView> {
        let clamp = crate::vk::ffi::VkImageViewMinLodCreateInfoEXT {
            sType: crate::vk::ffi::VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,
            pNext: std::ptr::null(),
            minLod: min_lod,
        };
        let clamped = min_lod > 0.0 && self.ctx.extensions.image_view_min_lod;
        let usage = crate::vk::ffi::VkImageViewUsageCreateInfo {
            sType: crate::vk::ffi::VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,
            pNext: if clamped { (&raw const clamp).cast() } else { std::ptr::null() },
            usage: crate::vk::image::view_usage(self.ctx, format as i32, usage, linear),
        };
        let info = VkImageViewCreateInfo {
            s_type: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            p_next: (&raw const usage).cast(),
            flags: 0,
            image,
            view_type,
            format,
            components,
            subresource_range: range,
        };
        let mut view = VK_NULL_HANDLE;
        let res = unsafe {
            (self.fns.create_image_view)(self.device, &info, std::ptr::null(), &mut view)
        };
        (res == VK_SUCCESS && view != VK_NULL_HANDLE).then_some(view)
    }

    pub(crate) fn destroy_image_view(&self, view: VkImageView) {
        if view != VK_NULL_HANDLE {
            self.descriptors.unregister_image_view(view);
            unsafe { (self.fns.destroy_image_view)(self.device, view, std::ptr::null()) };
        }
    }

    pub(crate) fn native_image_desc(desc: &crate::resource::ResourceDesc) -> Option<crate::vk::NativeImageDesc> {
        let width = u32::try_from(desc.width.max(1)).ok()?;
        let height = desc.height.max(1);
        let depth_or_layers = u32::from(desc.depth_or_array_size.max(1));
        let mips = if desc.mip_levels == 0 {
            let max_dim = width.max(height).max(if desc.dimension == 4 {
                depth_or_layers
            } else {
                1
            });
            32 - max_dim.leading_zeros()
        } else {
            u32::from(desc.mip_levels)
        };
        let format = crate::vk::image::resource_format(desc.format, desc.flags);
        let mut img_desc = match desc.dimension {
            2 => crate::vk::NativeImageDesc {
                image_type: crate::vk::ffi::VK_IMAGE_TYPE_1D,
                height: 1,
                array_layers: depth_or_layers,
                ..crate::vk::NativeImageDesc::tex2d(format, width, 1, mips)
            },
            4 => crate::vk::NativeImageDesc::tex3d(format, width, height, depth_or_layers, mips),
            _ => crate::vk::NativeImageDesc::tex2d_array(format, width, height, depth_or_layers, mips),
        };
        img_desc.samples = desc.sample_count.max(1);
        if desc.flags & 0x1 != 0 {
            img_desc.usage |= crate::vk::ffi::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
        }
        if desc.flags & 0x4 != 0 {
            img_desc.usage |= crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT;
        }
        if desc.dimension == 3 && depth_or_layers >= 6 && width == height {
            img_desc.is_cube = true;
        }
        Some(img_desc)
    }

    pub(crate) fn render_target_memory_requirements(
        &self,
        desc: &crate::resource::ResourceDesc,
    ) -> Option<(u64, u64)> {
        if !should_query_bound_target_requirements(self.ctx.host().provider, desc) {
            return None;
        }
        let img_desc = Self::native_image_desc(desc)?;
        let key = (
            img_desc.dxgi_format,
            img_desc.image_type,
            img_desc.width,
            img_desc.height,
            img_desc.depth,
            img_desc.mip_levels,
            img_desc.array_layers,
            img_desc.samples,
            img_desc.usage,
            img_desc.is_cube,
        );
        /// Size and alignment by image shape.
        type Requirements = std::collections::HashMap<(u32, u32, u32, u32, u32, u32, u32, u32, u32, bool), Option<(u64, u64)>>;
        static CACHE: pengvin_probe::Mutex<Option<Requirements>> = pengvin_probe::Mutex::new(None);
        {
            let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&hit) = cache.as_ref().and_then(|m| m.get(&key)) {
                return hit;
            }
        }
        let reqs = crate::vk::NativeImage::query_memory_requirements(self.ctx, &img_desc, true)
            .ok()
            .map(|r| (r.size, r.alignment.max(1)));
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.get_or_insert_with(std::collections::HashMap::new).insert(key, reqs);
        reqs
    }

    pub(crate) fn create_native_image(
        &self,
        desc: &crate::resource::ResourceDesc,
        place: Option<(u64, u64)>,
        by_level: bool,
    ) -> Option<(std::sync::Arc<crate::vk::NativeImage>, bool)> {
        let (img, _) = self.create_native_image_with_reason(desc, place, by_level)?;
        let bound = !img.owns_memory();
        Some((img, bound))
    }

    pub(crate) fn create_native_image_with_reason(
        &self,
        desc: &crate::resource::ResourceDesc,
        place: Option<(u64, u64)>,
        by_level: bool,
    ) -> Option<(std::sync::Arc<crate::vk::NativeImage>, &'static str)> {
        let made = self.create_native_image_placed(desc, place, by_level);
        if let Some((image, reason)) = &made {
            targets_on_card::note(desc, image, reason);
        }
        made
    }

    fn create_native_image_placed(
        &self,
        desc: &crate::resource::ResourceDesc,
        place: Option<(u64, u64)>,
        by_level: bool,
    ) -> Option<(std::sync::Arc<crate::vk::NativeImage>, &'static str)> {
        let img_desc = Self::native_image_desc(desc)?;
        if targets_on_card::kept_off_title_address(desc) {
            return crate::vk::NativeImage::create_held(self.ctx, img_desc, by_level)
                .ok()
                .map(|image| (std::sync::Arc::new(image), "held_for_the_card"));
        }
        let reason = match bound_image_placement(self.ctx.host().provider, place) {
            Err(why) => {
                if let Some((va, room, layout)) =
                    console_linear_readback_target(self.ctx.host().provider, place, desc)
                {
                    let image = std::sync::Arc::new(
                        crate::vk::NativeImage::create_held(self.ctx, img_desc, by_level).ok()?,
                    );
                    match crate::d3d12x::readback::register(&image, va, room, desc, layout) {
                        Ok(()) => return Some((image, "held_readback")),
                        Err(err_why) => {
                            tracing::error!(
                                va = format_args!("{va:#x}"),
                                room,
                                width = desc.width,
                                height = desc.height,
                                format = desc.format,
                                flags = format_args!("{:#x}", desc.flags),
                                why = err_why,
                                "a console-linear target could not register for readback on this host (#853)"
                            );
                            return Some((image, why));
                        }
                    }
                }
                why
            }
            Ok((va, room)) => {
                if !crate::um::mapped(va as usize, room as usize) {
                    "unmapped"
                } else if let Some((memory, offset, kind)) = crate::um::identity_memory_at(va, room) {
                    // A texture the console lays out linear keeps that layout in title memory (the title's CPU reads the card's writes); else the host's tiling.
                    if let Some(pitch) = crate::resource::console_linear_row_pitch(desc) {
                        match crate::vk::NativeImage::create_bound_linear(self.ctx, img_desc, memory, offset, room, kind, pitch) {
                            Ok(image) => return Some((std::sync::Arc::new(image), "bound_linear")),
                            Err(why) => linear_refused(va, desc, &why),
                        }
                    }
                    match crate::vk::NativeImage::create_bound(self.ctx, img_desc, memory, offset, room, kind) {
                        Ok(image) => return Some((std::sync::Arc::new(image), "bound")),
                        Err(crate::vk::VkError::Unsupported(why)) => {
                            tracing::debug!(%why, va = format_args!("{va:#x}"), "target kept apart from title memory");
                            if why.contains("aligned") {
                                "bound_fit_err"
                            } else {
                                "bound_unsupported"
                            }
                        }
                        Err(why) => {
                            tracing::debug!(%why, va = format_args!("{va:#x}"), "target kept apart from title memory");
                            "bound_vk_err"
                        }
                    }
                } else {
                    "no_identity"
                }
            }
        };
        crate::vk::NativeImage::create_held(self.ctx, img_desc, by_level)
            .ok()
            .map(|image| (std::sync::Arc::new(image), reason))
    }

    /// Aliases an existing shared `kind 7` allocation for placed resources whose `create_bound` fell back (HTILE/metadata size).
    pub(crate) fn create_native_image_aliased_from(
        &self,
        desc: &crate::resource::ResourceDesc,
        allocation: std::sync::Arc<crate::vk::memory::Allocation>,
    ) -> Option<std::sync::Arc<crate::vk::NativeImage>> {
        let img_desc = Self::native_image_desc(desc)?;
        crate::vk::NativeImage::create_aliased_from(self.ctx, img_desc, allocation)
            .ok()
            .map(std::sync::Arc::new)
    }

    pub(crate) fn create_native_image_aliased_min(
        &self,
        desc: &crate::resource::ResourceDesc,
        place: Option<(u64, u64)>,
        sibling_descs: &[crate::resource::ResourceDesc],
    ) -> Option<(std::sync::Arc<crate::vk::NativeImage>, &'static str)> {
        let img_desc = Self::native_image_desc(desc)?;
        let reason = match bound_image_placement(self.ctx.host().provider, place) {
            Err(why) => why,
            Ok((va, room)) => {
                if !crate::um::mapped(va as usize, room as usize) {
                    "unmapped"
                } else if let Some((memory, offset, kind)) = crate::um::identity_memory_at(va, room) {
                    match crate::vk::NativeImage::create_bound(self.ctx, img_desc, memory, offset, room, kind) {
                        Ok(image) => return Some((std::sync::Arc::new(image), "bound")),
                        Err(crate::vk::VkError::Unsupported(why)) => {
                            tracing::debug!(%why, va = format_args!("{va:#x}"), "target kept apart from title memory");
                            if why.contains("aligned") { "bound_fit_err" } else { "bound_unsupported" }
                        }
                        Err(why) => {
                            tracing::debug!(%why, va = format_args!("{va:#x}"), "target kept apart from title memory");
                            "bound_vk_err"
                        }
                    }
                } else {
                    "no_identity"
                }
            }
        };
        let mut min_size = 0u64;
        let mut min_align = 0u64;
        let mut common_types = !0u32;
        for sib in sibling_descs {
            if let Some(sib_img) = Self::native_image_desc(sib)
                && let Ok(reqs) = crate::vk::NativeImage::query_memory_requirements(self.ctx, &sib_img, true)
            {
                min_size = min_size.max(reqs.size);
                min_align = min_align.max(reqs.alignment);
                common_types &= reqs.memoryTypeBits;
            }
        }
        let image = crate::vk::NativeImage::create_held_aliased_min(
            self.ctx,
            img_desc,
            min_size,
            min_align,
            if common_types == !0u32 { 0 } else { common_types },
        )
        .ok()
        .map(std::sync::Arc::new)?;
        if let Some((va, room, layout)) =
            console_linear_readback_target(self.ctx.host().provider, place, desc)
        {
            match crate::d3d12x::readback::register(&image, va, room, desc, layout) {
                Ok(()) => return Some((image, "held_readback")),
                Err(err_why) => {
                    tracing::error!(
                        va = format_args!("{va:#x}"),
                        room,
                        width = desc.width,
                        height = desc.height,
                        format = desc.format,
                        flags = format_args!("{:#x}", desc.flags),
                        why = err_why,
                        "an aliased console-linear target could not register for readback on this host (#853)"
                    );
                }
            }
        }
        Some((image, reason))
    }

    pub(crate) fn retiler(&self) -> Option<&crate::vk::GpuRetiler> {
        self.retiler
            .get_or_init(|| match crate::vk::GpuRetiler::new(self.ctx) {
                Ok(r) => Some(r),
                Err(why) => {
                    tracing::warn!(%why, "GpuRetiler initialization failed");
                    None
                }
            })
            .as_ref()
    }

    pub(crate) fn present_native(
        &self,
        planes: &[crate::vk::Plane],
        output: crate::vk::compose::Output,
        title_frame: u64,
        timing: Option<(crate::frame::QueuedPresent, u64)>,
    ) -> Option<bool> {
        if planes.is_empty() && timing.is_none() {
            return None;
        }
        let mut guard = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        let mut attempt = timing.and_then(|(call, hold_ns)| call.begin(hold_ns));
        if planes.is_empty() {
            return None;
        }
        if guard.is_none()
            && let Some(native) = pengvin_win32::window::title_window()
        {
            static REFUSED: AtomicUsize = AtomicUsize::new(0);
            let (key, kind) = match native {
                pengvin_win32::window::NativeWindow::Wayland { surface, .. } => (surface as usize, "Wayland"),
                pengvin_win32::window::NativeWindow::X11 { window, .. } => (window as usize, "X11"),
            };
            if REFUSED.load(Ordering::Relaxed) == key {
                return None;
            }
            let base = &planes[0].image.desc;
            let (w, h) = pengvin_win32::window::client_size().unwrap_or((base.width, base.height));
            let created = crate::vk::SwapchainPresenter::new(self.ctx, native, w, h, output);
            match created {
                Ok(p) => {
                    let extent = p.extent();
                    tracing::info!(
                        backend = kind,
                        width = extent.width,
                        height = extent.height,
                        window = format_args!("{key:#x}"),
                        sizes = %pengvin_win32::window::size_line()
                            .unwrap_or_else(|| "asked=none compositor=none screen=none".to_string()),
                        present_mode = p.present_mode(),
                        surface_modes = ?p.surface_modes(),
                        "SwapchainPresenter bound to the title's native window"
                    );
                    *guard = Some(p);
                }
                Err(why) => {
                    REFUSED.store(key, Ordering::Relaxed);
                    tracing::warn!(backend = kind, %why, "SwapchainPresenter creation failed");
                }
            }
        }
        if let Some(presenter) = guard.as_mut() {
            if let Some((w, h)) = pengvin_win32::window::client_size() {
                presenter.resize(w, h);
            }
            return match presenter.present_sampled(planes, output, title_frame, &mut attempt) {
                Ok(true) => Some(presenter.is_opaque()),
                Ok(false) => None,
                Err(why) => {
                    tracing::warn!(%why, "SwapchainPresenter::present failed");
                    None
                }
            };
        }
        None
    }
}


pub(crate) fn translate_gfx10_to_spirv(
    code: &[u8],
    opts: &SpirvTranslateOptions,
) -> Result<Vec<u32>, String> {
    translate_with(code, opts, false)
}

pub(crate) fn translate_gfx10_mesh_fallback(
    code: &[u8],
    opts: &SpirvTranslateOptions,
) -> Result<(Vec<u32>, pengvin_shader::spirv::mesh_fallback::MeshFallbackLayout), String> {
    let mut compiled = translate_unpatched(code, opts, false)?;
    if !compiled.literal_samplers.is_empty()
        && let Some(vk) = get()
    {
        patch_literal_samplers(&mut compiled, |ssharp, compare| {
            vk.descriptors.literal_sampler_slot(ssharp, compare)
        });
    }
    let layout = compiled
        .mesh_fallback
        .ok_or_else(|| "emulate_mesh did not produce a MeshFallbackLayout".to_string())?;
    Ok((compiled.words, layout))
}

/// For a stage's size only: a literal sampler's slot, once asked for, is kept for every later run,
/// and one refused stops the store keeping binaries; patching it changes no word count.
pub(crate) fn translate_gfx10_unpatched_compiled(
    code: &[u8],
    opts: &SpirvTranslateOptions,
) -> Result<pengvin_shader::CompiledShader, String> {
    translate_unpatched(code, opts, false)
}

pub(crate) fn translate_for_validation(
    code: &[u8],
    opts: &SpirvTranslateOptions,
) -> Result<Vec<u32>, String> {
    translate_with(code, opts, true)
}

fn translate_unpatched(
    code: &[u8],
    opts: &SpirvTranslateOptions,
    strip_custom_ext_for_validation: bool,
) -> Result<pengvin_shader::CompiledShader, String> {
    if code.is_empty() {
        return Err("empty GFX10 shader binary".into());
    }
    let mut spirv_opts = shader_options_for_code(code, opts, strip_custom_ext_for_validation);
    if spirv_opts.ray_diag_counter.is_some() {
        // A program that walks nodes counts in a block of its own; one that walks none carries no
        // address. The block follows from the program's id, so a cache one process fills is right
        // for the other.
        let walks = pengvin_shader::spirv::rayquery_walks(code, opts.wave64).map_err(|e| e.to_string())?;
        spirv_opts.ray_diag_counter = if walks.is_empty() {
            None
        } else {
            let program = pengvin_shader::spirv::program_id(code);
            tracing::info!(program = format!("{program:08x}"), sites = walks.len(), "RAY_DIAG: a walking program");
            Some(crate::d3d12x::ray_diag::packed(program))
        };
    }
    pengvin_shader::spirv::translate_gfx10_to_spirv(code, &spirv_opts).map_err(|e| e.to_string())
}

fn translate_with(
    code: &[u8],
    opts: &SpirvTranslateOptions,
    strip_custom_ext_for_validation: bool,
) -> Result<Vec<u32>, String> {
    let mut compiled = translate_unpatched(code, opts, strip_custom_ext_for_validation)?;
    if !compiled.literal_samplers.is_empty()
        && let Some(vk) = get()
    {
        patch_literal_samplers(&mut compiled, |ssharp, compare| {
            vk.descriptors.literal_sampler_slot(ssharp, compare)
        });
    }
    Ok(compiled.words)
}

fn patch_literal_samplers(
    compiled: &mut pengvin_shader::CompiledShader,
    slot: impl Fn([u32; 4], bool) -> Option<u32>,
) {
    for literal in &compiled.literal_samplers {
        if let Some(slot) = slot(literal.ssharp, literal.compare) {
            compiled.words[literal.word_offset] = slot;
        }
    }
}

fn required_subgroup_size(
    control: bool,
    props: &VkPhysicalDeviceSubgroupSizeControlProperties,
    stage_bit: u32,
    lanes: u32,
) -> Option<u32> {
    (control
        && props.requiredSubgroupSizeStages & stage_bit != 0
        && lanes >= props.minSubgroupSize
        && lanes <= props.maxSubgroupSize)
        .then_some(lanes)
}

const fn compute_stage_flags(
    compute_full_subgroups: bool,
    has_required_subgroup_size: bool,
    wave64_mode: pengvin_shader::spirv::Wave64,
) -> u32 {
    if matches!(wave64_mode, pengvin_shader::spirv::Wave64::Paired)
        && compute_full_subgroups
        && has_required_subgroup_size
    {
        crate::vk::ffi::VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT
    } else {
        0
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ShaderCode<'a> {
    Spirv(&'a [u32]),
    Binary(&'a [u8]),
}

#[derive(Clone, Copy)]
pub(crate) struct ShaderObjectDesc<'a> {
    pub stage: u32,
    pub next_stage: u32,
    pub flags: u32,
    pub required_subgroup_size: Option<u32>,
    pub code: ShaderCode<'a>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StageSubgroups {
    pub required_size: Option<u32>,
    pub flags: u32,
}

const fn shader_object_flags(stage_flags: u32) -> u32 {
    let mut flags = 0;
    if stage_flags & crate::vk::ffi::VK_PIPELINE_SHADER_STAGE_CREATE_ALLOW_VARYING_SUBGROUP_SIZE_BIT != 0 {
        flags |= crate::vk::ffi::VK_SHADER_CREATE_ALLOW_VARYING_SUBGROUP_SIZE_BIT_EXT;
    }
    if stage_flags & crate::vk::ffi::VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT != 0 {
        flags |= crate::vk::ffi::VK_SHADER_CREATE_REQUIRE_FULL_SUBGROUPS_BIT_EXT;
    }
    flags
}

/// `bytes` in 16-byte aligned memory, zeros after them.
fn aligned_16(bytes: &[u8]) -> Vec<u128> {
    let mut aligned = vec![0u128; bytes.len().div_ceil(16)];
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), aligned.as_mut_ptr().cast::<u8>(), bytes.len()) };
    aligned
}

static TRANSLATED_FOR: OnceLock<pengvin_shader::Target> = OnceLock::new();

pub(crate) fn translate_for(target: pengvin_shader::Target) {
    assert!(
        BACKEND.set(Err("a tool translates for a named target, without the machine's device".into())).is_ok(),
        "the target a tool translates for is set before the Vulkan device opens"
    );
    TRANSLATED_FOR.set(target).expect("the target a tool translates for is set once");
}

pub(crate) fn shader_target() -> pengvin_shader::Target {
    if let Some(&target) = TRANSLATED_FOR.get() {
        return target;
    }
    let target = match get() {
        Some(vk) => vk.shader_target,
        None => pengvin_shader::Target {
            fragment_barycentric: false,
            ..pengvin_shader::Target::default()
        },
    };
    let target = pengvin_shader::Target {
        gfx11_native_buffers: crate::d3d12x::card_formats::gfx11_native(),
        ..target
    };
    pengvin_shader::Target {
        ray_nodes: crate::host_rt::ray_nodes_now(target.ray_nodes),
        ..target
    }
}

pub(crate) fn shader_options(
    opts: &SpirvTranslateOptions,
    strip_custom_ext_for_validation: bool,
) -> pengvin_shader::ShaderOptions {
    let target = shader_target();
    let rq_null_tlas_counter = crate::d3d12x::rq_null_tlas::counter(&target);
    pengvin_shader::ShaderOptions {
        strip_custom_ext_for_validation,
        stage: pengvin_shader::ShaderStage::from(opts.stage),
        target,
        wave64: opts.wave64,
        vgprs: opts.vgprs,
        float_mode: opts.float_mode,
        workgroup_size: [
            opts.threads[0].max(1),
            opts.threads[1].max(1),
            opts.threads[2].max(1),
        ],
        lds_bytes: opts.lds_bytes,
        user_sgpr_count: opts.user_sgprs.min(32),
        compute_rsrc2: opts.compute_rsrc2,
        ps_input_addr: opts.ps_input_addr,
        ps_in_control: opts.ps_in_control,
        ps_col_format: opts.ps_col_format,
        ps_shader_mask: opts.ps_shader_mask,
        ps_z_format: opts.ps_z_format,
        db_shader_control: opts.db_shader_control,
        ps_per_sample: opts.ps_per_sample,
        ps_dual_source: opts.ps_dual_source,
        vs_clip_cntl: opts.vs_clip_cntl,
        vs_pos_format: opts.vs_pos_format,
        mesh_max_vertices: opts.mesh_limits[1].clamp(1, 256),
        mesh_max_primitives: opts.mesh_limits[2].clamp(1, 256),
        user_sgpr_base: u32::from(opts.user_sgpr_base),
        vertex_buffer_extents: pengvin_shader::spirv::HashedVertexExtents(opts.vertex_buffer_extents),
        ps_output_kinds: opts.ps_output_kinds,
        ngg_es_verts: opts.ngg_es_verts,
        payload_bytes: opts.payload_bytes,
        dispatch_threads: opts.dispatch_threads,
        ps_input_cntl: opts.ps_input_cntl.clone(),
        ps_input_splits: opts.ps_input_splits.clone(),
        vs_out_config: opts.vs_out_config,
        mesh_statistics: opts.mesh_statistics,
        mesh_rows: opts.mesh_rows,
        mesh_topology: match opts.mesh_topology {
            0 => pengvin_shader::spirv::MeshTopology::Points,
            1 => pengvin_shader::spirv::MeshTopology::Lines,
            _ => pengvin_shader::spirv::MeshTopology::Triangles,
        },
        card_formats: crate::d3d12x::card_formats::formats(),
        card_missed: crate::d3d12x::card_formats::missed(),
        table_cbvs: opts.table_cbvs.clone().into(),
        rq_null_tlas_counter,
        ray_diag_counter: crate::d3d12x::ray_diag::counter(&target),
        ..pengvin_shader::ShaderOptions::default()
    }
}

pub(crate) fn fwd_diag_mask_for(code: &[u8]) -> u32 {
    static MASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let mask = *MASK.get_or_init(|| {
        let Ok(raw) = std::env::var("PENGVIN_FWD_MASK") else { return 0 };
        let mut m = 0u32;
        for tok in raw.split(',').map(|t| t.trim().to_ascii_lowercase()) {
            match tok.as_str() {
                "cube" | "1" => m |= 1,
                "samples" | "2" => m |= 2,
                "rsq" | "4" => m |= 4,
                "corona" | "8" => m |= 8,
                "non2d" | "16" => m |= 16,
                "2d_l" | "32" => m |= 32,
                "2d_lz_lo" | "64" => m |= 64,
                "2d_lz_hi" | "128" => m |= 128,
                "d3" | "256" => m |= 256,
                "d2a" | "512" => m |= 512,
                "d1" | "1024" => m |= 1024,
                "hi_lut" | "2048" => m |= 2048,
                "hi_refl" | "4096" => m |= 4096,
                "d3_m1" | "8192" => m |= 8192,
                "d3_mf" | "16384" => m |= 16384,
                "d3_m7" | "32768" => m |= 32768,
                "d3_mf_lo" | "65536" => m |= 65536,
                "d3_mf_hi" | "131072" => m |= 131072,
                "d3_4b7c" | "262144" => m |= 262144,
                "d3_4b44_4b88" | "524288" => m |= 524288,
                "d3_4b44" | "1048576" => m |= 1048576,
                "d3_4b88" | "2097152" => m |= 2097152,
                "nodir_eye_lut" | "4194304" => m |= 4194304,
                "nodir_eye_refl" | "8388608" => m |= 8388608,
                "nodir_eye_diff" | "16777216" => m |= 16777216,
                "all_eye_samples" | "33554432" => m |= 33554432,
                "eye_wetness" | "67108864" => m |= 67108864,
                "ew_refl" | "134217728" => m |= 134217728,
                "ew_diff" | "268435456" => m |= 268435456,
                "ew_nodiff" | "536870912" => m |= 536870912,
                "ew_local" | "1073741824" => m |= 1073741824,
                "ew_lut" | "2147483648" => m |= 2147483648,
                "ew_5950" => m |= 8,
                "ew_lo5d" => m |= 4194304,
                "ew_hi5d" | "ew_hi6d" | "ew_hi7d" | "ew_hi8d" | "ew_hi9d" | "ew_hi87" | "ew_hi88" | "ew_hi8854" | "ew_hi9240" | "ew_hi92bc" | "ew_92e0only" => m |= 8388608,
                "b36fresh" => m |= 16777216,
                "b36fresh" => m |= 16777216,
                "" => {}
                _ => tracing::warn!(token = %tok, "FWD_DIAG: unknown PENGVIN_FWD_MASK token"),
            }
        }
        if m != 0 {
            tracing::info!(mask = m, raw = %raw, "FWD_DIAG: active forward/TL diagnostic mask");
        }
        m
    });
    if mask == 0 {
        return 0;
    }
    let id = pengvin_shader::spirv::program_id(code);
    const DEFECT_B_TARGETS: &[u32] = &[
        // Baked 0x1c8 graphics pixel shader program_ids (from Shipped::graphics)
        0x0282c93e, 0x05db93d6, 0x0eb03f27, 0x141490a9, 0x1cfa7a3b, 0x26f1f48d, 0x2efb4e45, 0x38839c7f,
        0x3973f6d2, 0x3cf99fde, 0x3ebbb23b, 0x420289ef, 0x446439f8, 0x46ad8781, 0x473a81e5, 0x506542ca,
        0x56c411d5, 0x5e092e0e, 0x5ffcbe55, 0x6752a10d, 0x756af813, 0x7d6e659a, 0x824c2416, 0x82b5ebcc,
        0x844acf1e, 0x864ba9e9, 0x8a4f4418, 0x910a25d5, 0x96ebd8f8, 0x97dfba83, 0xa1a9fd63, 0xa6f1fc89,
        0xb7c7fbd1, 0xbc778f56, 0xbdf6e1b6, 0xc474addd, 0xc551cc7c, 0xc8a660c9, 0xc9f3d666, 0xca357348,
        0xcc56c622, 0xd543bdd9, 0xd6e8614a,
        // Raw container IDs (fallback)
        0x0270fab4, 0x110c67e3, 0x1d51be22, 0x732f7fee, 0xa85185e4, 0xaf03b959, 0xc118c603, 0xf8f4e60c,
    ];
    if !DEFECT_B_TARGETS.contains(&id) {
        return 0;
    }
    let mut effective = if (mask & 8) != 0 && !matches!(id, 0x3cf99fde | 0x5e092e0e | 0xc551cc7c | 0xbc778f56 | 0x756af813 | 0xc8a660c9 | 0x0282c93e | 0xca357348 | 0x56c411d5 | 0x732f7fee | 0x1d51be22) {
        mask & !8
    } else {
        mask
    };
    if !matches!(id, 0x506542ca | 0x5e092e0e | 0xa85185e4 | 0x1d51be22) {
        effective &= !(2048 | 4096);
    }
    if !matches!(id, 0xd543bdd9 | 0x6752a10d | 0x756af813 | 0x56c411d5) {
        effective &= !(4194304 | 8388608 | 16777216);
    }
    if !matches!(
        id,
        0x506542ca | 0x5e092e0e | 0xd6e8614a | 0xc8a660c9
        | 0x473a81e5 | 0x05db93d6 | 0xc551cc7c | 0x0282c93e
        | 0xd543bdd9 | 0x6752a10d | 0x756af813 | 0x56c411d5
        | 0x3973f6d2 | 0x141490a9 | 0xbc778f56 | 0xca357348
    ) {
        effective &= !33554432;
    }
    if !matches!(id, 0xd543bdd9 | 0x6752a10d | 0x756af813 | 0x56c411d5) {
        effective &= !(67108864 | 134217728 | 268435456 | 536870912 | 1073741824 | 2147483648);
    }
    if effective != 0 {
        static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u32>>> = std::sync::OnceLock::new();
        let mut seen = SEEN.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new())).lock().unwrap_or_else(|e| e.into_inner());
        if seen.insert(id) {
            tracing::info!(prog = format!("{id:08x}"), mask = effective, "FWD_DIAG: matched target program");
        }
    }
    effective
}

pub(crate) fn shader_options_for_code(
    code: &[u8],
    opts: &SpirvTranslateOptions,
    strip_custom_ext_for_validation: bool,
) -> pengvin_shader::ShaderOptions {
    let mut spirv_opts = shader_options(opts, strip_custom_ext_for_validation);
    let fm = if opts.fwd_mask != 0 { opts.fwd_mask } else { fwd_diag_mask_for(code) };
    if fm != 0 {
        spirv_opts.fwd_mask = fm;
    }
    spirv_opts.lz_normal = opts.lz_normal
        || std::env::var_os("PENGVIN_LZ_NORMAL").is_some_and(|v| !v.is_empty() && v != "0");
    // Diagnostic (run83_r18b): LiveX probe tap for Evaluate hitZ (v39/v42/v23/v24).
    if std::env::var_os("PENGVIN_R18B_PROBE").is_some_and(|v| !v.is_empty() && v != "0")
        && (pengvin_shader::spirv::program_id(code) == 0x86e5_0f87
            || (std::env::var_os("PENGVIN_TAP_PS").is_some_and(|v| !v.is_empty() && v != "0")
                && std::env::var("PENGVIN_TAP_ONLY").map_or(true, |s| {
                    u32::from_str_radix(s.trim().trim_start_matches("0x"), 16)
                        .map_or(false, |only| only == pengvin_shader::spirv::program_id(code))
                })
                && matches!(
                    pengvin_shader::spirv::program_id(code),
                    0x824c_2416 | 0x110c_67e3 | 0x26f1_f48d | 0x0270_fab4 | 0xa851_85e4 | 0x732f_7fee | 0x5065_42ca | 0x5e09_2e0e
                )))
    {
        use pengvin_shader::spirv::{ComputeProbe, Probe, ProbeGroup, ProbeReg};
        static R18B_SAID: std::sync::Once = std::sync::Once::new();
        R18B_SAID.call_once(|| tracing::info!("R18B ARMED: LiveX probe attached to Evaluate"));
        let parse_reg = |s: &str| -> Option<ProbeReg> {
            let s = s.trim();
            if let Some(n) = s.strip_prefix('V').and_then(|x| x.parse::<u8>().ok()) {
                Some(ProbeReg::Vector(n))
            } else if let Some(n) = s.strip_prefix('S').and_then(|x| x.parse::<u8>().ok()) {
                Some(ProbeReg::Scalar(n))
            } else {
                None
            }
        };
        let mut regs = [None; 12];
        let regspec = std::env::var("PENGVIN_TAP_REGS").unwrap_or_else(|_| "V32,V33,V34,V35,V39,V29".into());
        for (i, tok) in regspec.split(',').take(12).enumerate() {
            regs[i] = parse_reg(tok);
        }
        let after = std::env::var("PENGVIN_TAP_AFTER")
            .ok()
            .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
            .unwrap_or(0x894);
        spirv_opts.probe = Some(Probe::Compute(ComputeProbe {
            ring: 137359261696,
            after,
            group: ProbeGroup::X(0),
            regs,
        }));
    }
    spirv_opts
}



pub(crate) struct PresentPlane {
    pub image: Option<std::sync::Arc<crate::vk::NativeImage>>,
    pub space: crate::vk::compose::Space,
    pub source: Option<[i32; 4]>,
    pub placement: Option<[f32; 4]>,
}

static ACCEPTED_PRESENTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn accepted_presents() -> u64 {
    ACCEPTED_PRESENTS.load(Ordering::Relaxed)
}

fn accepted_present_reaches_limit(counter: &AtomicU64, limit: Option<u64>) -> bool {
    let accepted = counter.fetch_add(1, Ordering::Relaxed) + 1;
    limit.is_some_and(|limit| accepted >= limit)
}

fn stop_at_present_limit() -> ! {
    tracing::warn!("dev.present_limit reached: ending the run");
    pengvin_linux::sys::exit_now(0)
}

const SLOW_PRESENT_US: u64 = 100_000;

const PRESENTS_TOLD_EVERY: u64 = 500;

const PRESENT_STEPS: bool = cfg!(feature = "diagnostics");

struct PresentSteps {
    at: Option<(std::time::Instant, std::time::Instant)>,
    steps: Vec<(&'static str, u64)>,
}

impl PresentSteps {
    fn start() -> Self {
        if !PRESENT_STEPS {
            return Self { at: None, steps: Vec::new() };
        }
        let now = std::time::Instant::now();
        Self { at: Some((now, now)), steps: Vec::with_capacity(40) }
    }

    #[inline(always)]
    fn mark(&mut self, name: &'static str) {
        if let Some((_, last)) = &mut self.at {
            let now = std::time::Instant::now();
            self.steps.push((name, now.duration_since(*last).as_micros() as u64));
            *last = now;
        }
    }

    fn total_us(&self) -> u64 {
        self.at.map_or(0, |(start, last)| last.duration_since(start).as_micros() as u64)
    }
}

pub(crate) struct SlowPresent {
    pub slowest: &'static str,
    pub slowest_us: u64,
    pub listed: String,
}

pub(crate) fn slow_present(told: bool, total_us: u64, steps: &[(&'static str, u64)]) -> Option<SlowPresent> {
    if !told && total_us < SLOW_PRESENT_US {
        return None;
    }
    let mut by_time = steps.to_vec();
    by_time.sort_by_key(|a| std::cmp::Reverse(a.1));
    let (slowest, slowest_us) = by_time.first().copied().unwrap_or(("none", 0));
    let listed = by_time
        .iter()
        .filter(|&&(_, us)| us >= 1_000)
        .map(|&(name, us)| format!("{name}={:.1}", us as f64 / 1000.0))
        .collect::<Vec<_>>()
        .join(" ");
    Some(SlowPresent { slowest, slowest_us, listed })
}

pub(crate) fn slow_line_due(last_us: Option<u64>, now_us: u64) -> bool {
    last_us.is_none_or(|last| now_us.saturating_sub(last) >= 1_000_000)
}

pub(crate) fn present_planes(
    planes: &[PresentPlane],
    title_frame: u64,
    waits: &[(VkSemaphore, u64)],
    wait_fences: Vec<super::fence::FenceRef>,
    lane: usize,
    timing: Option<(crate::frame::QueuedPresent, u64)>,
    feed: super::sync::QueuedFeed,
    token: u64,
    plan: Option<crate::pacing::Plan>,
) -> bool {
    let _presenting = pengvin_probe::span!("present: composed and handed over");
    crate::pacing::presenting(token, plan);
    let n = PRESENT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    crate::mapping_record::frame_presented();
    let mut clock = PresentSteps::start();
    crate::d3d12x::rq_null_tlas::report();
    crate::host_rt::report();
    crate::d3d12x::ray_diag::report();
    crate::d3d12x::ambient::report();
    clock.mark("host_rt");
    crate::d3d12x::card_formats::report();
    clock.mark("card_formats");
    crate::d3d12x::list::report_refused();
    crate::d3d12x::readback::report();
    clock.mark("refused");
    let mut presented = false;
    if let Some(vk) = get() {
        let mut waits = waits.to_vec();
        waits.extend(crate::d3d12x::sync::last_point(lane));
        let ready = super::sync::submit_present(super::sync::GRAPHICS, &waits, wait_fences, feed);
        if let Err(res) = ready {
            crate::d3d12x::report_failure("VK_ERROR_DEVICE_LOST before PresentX", res == crate::vk::ffi::VK_ERROR_DEVICE_LOST);
        }
        clock.mark("submit");
        let mut shown: Vec<_> = planes
            .iter()
            .map_while(|p| {
                p.image.as_deref().map(|image| crate::vk::Plane {
                    image,
                    space: p.space,
                    source: p.source,
                    placement: p.placement,
                    key: None,
                })
            })
            .collect();
        // The title's planes decide the output, the splash's or not: over an HDR title the splash is HDR10 too.
        let output = crate::vk::compose::Output::for_planes(&shown);
        crate::vk::compose::scene_first(&mut shown);
        let ui = shown.last().copied();
        let shot = crate::shot::wanted(&shown);
        let splash = crate::splash::planes(vk.ctx, ui);
        let timing = if splash.is_empty() { timing } else { None };
        if !splash.is_empty() {
            shown = splash;
        }
        let present_opaque = vk.present_native(&shown, output, title_frame, timing);
        presented = present_opaque.is_some();
        clock.mark("present");
        if let Ok(point) = ready
            && let Some(ui) = ui
        {
            crate::splash::probe(ui, point.as_slice());
        }
        if let Some((path, planes)) = shot {
            crate::shot::take(path, &planes, ready.as_ref().ok().map(Option::as_slice));
        }
        clock.mark("splash");
        let emptied = crate::d3d12x::sync::submit(crate::d3d12x::sync::GRAPHICS, &[], &[], &[]).is_ok();
        clock.mark("empty_submit");
        if emptied {
            let shown: Vec<_> = planes.iter().filter_map(|p| p.image.clone()).collect();
            crate::d3d12x::sync::retire_unrecorded(shown);
        }
        clock.mark("retire");
    } else if let Some((call, hold_ns)) = timing {
        drop(call.begin(hold_ns));
    }
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if crate::frame::first_presented(&FIRST, presented) {
        tracing::info!("first frame presented");
    }
    if presented && accepted_present_reaches_limit(&ACCEPTED_PRESENTS, crate::frame::present_limit()) {
        stop_at_present_limit();
    }
    static WORST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let worst = if PRESENT_STEPS {
        static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        let now = std::time::Instant::now();
        let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(now);
        let interval = last.map_or(0, |at| now.duration_since(at).as_micros() as u64);
        Some(WORST.fetch_max(interval, Ordering::Relaxed).max(interval))
    } else {
        None
    };
    if let Some(sweep) = texture_sweep_policy() {
        let step = sweep.step(crate::vk::memory::card_pressure_high());
        crate::d3d12x::textures::sweep_unmapped(step.budget, step.idle_frames);
        clock.mark("sweep");
    }
    let told = n == 1 || n.is_multiple_of(PRESENTS_TOLD_EVERY);
    clock.mark("told");
    if told {
        WORST.store(0, Ordering::Relaxed);
        let a8_copies = crate::d3d12x::list::a8_copy::staged_count();
        let a8_copies_per_frame = {
            static LAST_A8: Mutex<(u64, u64)> = Mutex::new((0, 0));
            let mut prev = LAST_A8.lock().unwrap_or_else(|e| e.into_inner());
            let (prev_frame, prev_copies) = *prev;
            *prev = (n, a8_copies);
            crate::d3d12x::list::a8_copy::per_frame(
                a8_copies.saturating_sub(prev_copies),
                n.saturating_sub(prev_frame),
            )
        };
        tracing::info!(
            frame = n,
            planes = planes.len(),
            presented,
            draws = crate::d3d12x::drawn(),
            shadow_draws_saved = crate::d3d12x::list::shadow_draws_saved(),
            outside_reaches = crate::um::outside_reaches(),
            a8_copies = %format_args!("{a8_copies} ({a8_copies_per_frame:.2}/f)"),
            worst_frame_ms = worst.map(|us| us as f64 / 1000.0),
            "d3d12x PresentX"
        );
        clock.mark("line");
        let vs_wave_reasons = crate::d3d12x::pipeline::vs_wave_reason_stats();
        if !vs_wave_reasons.is_empty() {
            static LAST_VS_WAVE_REASONS: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
            let mut last = LAST_VS_WAVE_REASONS
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *last != vs_wave_reasons {
                tracing::info!(
                    reasons = ?vs_wave_reasons,
                    "0x1c8 vertex shader wave-size check summary"
                );
                *last = vs_wave_reasons;
            }
        }
        clock.mark("vs_wave_reasons");
    }
    if PRESENT_STEPS && let Some(slow) = slow_present(told, clock.total_us(), &clock.steps) {
        static LAST_SLOW: Mutex<Option<u64>> = Mutex::new(None);
        static SKIPPED: AtomicU64 = AtomicU64::new(0);
        static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let now_us = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64;
        if !told {
            let mut last = LAST_SLOW.lock().unwrap_or_else(|e| e.into_inner());
            if !slow_line_due(*last, now_us) {
                SKIPPED.fetch_add(1, Ordering::Relaxed);
                return presented;
            }
            *last = Some(now_us);
        }
        let skipped = SKIPPED.swap(0, Ordering::Relaxed);
        tracing::info!(
            frame = n,
            told,
            total_ms = clock.total_us() as f64 / 1000.0,
            slowest = slow.slowest,
            slowest_ms = slow.slowest_us as f64 / 1000.0,
            steps = %slow.listed,
            skipped,
            "d3d12x present steps"
        );
    }
    presented
}

static COMMAND_POOLS: Mutex<std::collections::BTreeMap<VkCommandPool, u64>> = Mutex::new(std::collections::BTreeMap::new());

static COMMAND_BUFFERS_FREED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn command_buffers() -> (u64, u64, u64) {
    let pools = COMMAND_POOLS.lock().unwrap_or_else(|e| e.into_inner());
    (pools.len() as u64, pools.values().sum(), COMMAND_BUFFERS_FREED.load(Ordering::Relaxed))
}

pub(crate) fn presents_completed() -> u64 {
    PRESENT_COUNT.load(Ordering::Relaxed)
}


struct Slab {
    base: usize,
    size: usize,
    next: usize,
}

/// Bump arena over unified memory guaranteeing `GPU VA == CPU VA`; with `card`, below 4 GiB on the card.
pub(crate) struct UnifiedArena {
    card: bool,
    chunk: usize,
    slabs: Mutex<Vec<Slab>>,
}

impl UnifiedArena {
    pub(crate) const fn new(card: bool, chunk: usize) -> Self {
        Self {
            card,
            chunk,
            slabs: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn alloc(&self, bytes: usize, align: usize) -> Option<usize> {
        let align = align.max(16).next_power_of_two();
        let bytes = bytes.max(1);
        let mut slabs = self.slabs.lock().unwrap_or_else(|e| e.into_inner());
        for s in slabs.iter_mut().rev() {
            let at = s.next.next_multiple_of(align);
            if at.checked_add(bytes).is_some_and(|end| end <= s.base + s.size) {
                s.next = at + bytes;
                drop(slabs);
                return Some(at);
            }
        }
        let (base, size) = alloc_unified(bytes.saturating_add(align).max(self.chunk), self.card)?;
        let at = base.next_multiple_of(align);
        slabs.push(Slab {
            base,
            size,
            next: at + bytes,
        });
        drop(slabs);
        Some(at)
    }

    pub(crate) fn handed(&self, at: usize, bytes: usize) -> Option<bool> {
        let slabs = self.slabs.try_lock().ok()?;
        Some(slabs.iter().any(|s| at >= s.base && at.checked_add(bytes).is_some_and(|end| end <= s.next)))
    }

}

fn alloc_unified(bytes: usize, card: bool) -> Option<(usize, usize)> {
    let whole = bytes.next_multiple_of(crate::um::CELL);
    let at = if card {
        let at = crate::um::own_low_card(whole);
        if let Some(at) = at {
            tracing::info!(at = format_args!("{at:#x}"), mb = whole >> 20, "an arena of ours for the card takes a slab");
        }
        at
    } else {
        crate::um::own(whole, false, crate::um::Origin::Ours)
    };
    if let Some(at) = at {
        return Some((at, whole));
    }
    assert!(
        !crate::um::up(),
        "unified memory is up but gave no {whole}-byte slab for an arena of ours; one in host memory would fault the card later"
    );
    tracing::warn!(bytes, "an arena of ours is in host memory the card cannot reach: unified memory gave none");
    let bytes = bytes.next_multiple_of(4096);
    let layout = std::alloc::Layout::from_size_align(bytes, 4096).ok()?;
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    (!ptr.is_null()).then_some((ptr as usize, bytes))
}


pub(crate) fn dxgi_to_vk_format(dxgi: u32) -> VkFormat {
    crate::vk::image::dxgi_to_vk_format(dxgi).unwrap_or(crate::vk::ffi::VK_FORMAT_UNDEFINED) as VkFormat
}

pub(crate) fn vk_format_aspect(format: VkFormat) -> u32 {
    match format {
        124..=126 => VK_IMAGE_ASPECT_DEPTH_BIT,
        127 => VK_IMAGE_ASPECT_STENCIL_BIT,
        128..=130 => VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT,
        _ => VK_IMAGE_ASPECT_COLOR_BIT,
    }
}

pub(crate) fn vk_format_class(format: VkFormat) -> u8 {
    match format {
        13 | 20 | 27 | 34 | 41 | 48 | 62 | 68 | 74 | 81 | 88 | 95 | 98 | 101 | 104 | 107 | 110 => 1,
        14 | 21 | 28 | 35 | 42 | 49 | 63 | 69 | 75 | 82 | 89 | 96 | 99 | 102 | 105 | 108 | 111 => 2,
        _ => 0,
    }
}

pub(crate) fn dxgi_is_depth(dxgi: u32) -> bool {
    matches!(dxgi, 19..=22 | 40 | 44..=47 | 55 | 118..=120)
}

pub(crate) fn dxgi_has_stencil(dxgi: u32) -> bool {
    matches!(dxgi, 19..=22 | 44..=47 | 118..=120)
}

pub(crate) fn dxgi_aspect_mask(dxgi: u32) -> u32 {
    if dxgi_is_depth(dxgi) {
        if dxgi_has_stencil(dxgi) {
            VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT
        } else {
            VK_IMAGE_ASPECT_DEPTH_BIT
        }
    } else {
        VK_IMAGE_ASPECT_COLOR_BIT
    }
}

/// `None` for the console's rect list (17): no Vulkan topology draws it.
pub(crate) fn d3d12_topology_to_vk(topology: u32, provider: crate::vk::host::ProviderFacts) -> Option<u32> {
    Some(match topology {
        1 => VK_PRIMITIVE_TOPOLOGY_POINT_LIST,
        2 => VK_PRIMITIVE_TOPOLOGY_LINE_LIST,
        3 => VK_PRIMITIVE_TOPOLOGY_LINE_STRIP,
        4 => VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
        5 => VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP,
        10 => VK_PRIMITIVE_TOPOLOGY_LINE_LIST_WITH_ADJACENCY,
        11 => VK_PRIMITIVE_TOPOLOGY_LINE_STRIP_WITH_ADJACENCY,
        12 => VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST_WITH_ADJACENCY,
        13 => VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP_WITH_ADJACENCY,
        17 if provider.rect_lists_on_card => VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV,
        17 => return None,
        33..=64 => VK_PRIMITIVE_TOPOLOGY_PATCH_LIST,
        _ => VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
    })
}

pub(crate) fn is_strip(topology: u32) -> bool {
    matches!(
        topology,
        VK_PRIMITIVE_TOPOLOGY_LINE_STRIP
            | VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP
            | VK_PRIMITIVE_TOPOLOGY_LINE_STRIP_WITH_ADJACENCY
            | VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP_WITH_ADJACENCY
    )
}

pub(crate) fn topology_type(topology: u32) -> u32 {
    match topology {
        VK_PRIMITIVE_TOPOLOGY_POINT_LIST => 1,
        VK_PRIMITIVE_TOPOLOGY_LINE_LIST
        | VK_PRIMITIVE_TOPOLOGY_LINE_STRIP
        | VK_PRIMITIVE_TOPOLOGY_LINE_LIST_WITH_ADJACENCY
        | VK_PRIMITIVE_TOPOLOGY_LINE_STRIP_WITH_ADJACENCY => 2,
        VK_PRIMITIVE_TOPOLOGY_PATCH_LIST => 4,
        _ => 3,
    }
}

/// Converts a D3D12 `Shader4ComponentMapping` (3 bits per channel, 0=R,1=G,2=B,3=A,4=0,5=1)
/// into a Vulkan `VkComponentMapping` (0=IDENTITY,1=ZERO,2=ONE,3=R,4=G,5=B,6=A).
pub(crate) fn d3d12_swizzle_to_vk(mapping: u32) -> VkComponentMapping {
    let ch = |shift: u32| match (mapping >> shift) & 7 {
        0 => 3,
        1 => 4,
        2 => 5,
        3 => 6,
        4 => 1,
        5 => 2,
        _ => 0,
    };
    VkComponentMapping {
        r: ch(0),
        g: ch(3),
        b: ch(6),
        a: ch(9),
    }
}

#[cfg(test)]
pub(crate) use crate::d3d12x::descriptors::native::patch_native_ssharp as patch_radv_ssharp;
#[cfg(test)]
pub(crate) use crate::d3d12x::descriptors::to_vk_sampler_desc as vk_sampler_desc;

fn console_linear_readback_target(
    provider: crate::vk::host::ProviderFacts,
    place: Option<(u64, u64)>,
    desc: &crate::resource::ResourceDesc,
) -> Option<(u64, u64, crate::resource::ConsoleLinearLayout)> {
    if provider.shows_device_memory {
        return None;
    }
    let (va, room) = place?;
    let layout = crate::resource::console_linear_layout(desc)?;
    Some((va, room, layout))
}

/// `dev.targets_on_card`: which render targets and depth buffers went to card-only memory, and which stayed in
/// title memory, counted as they are made and logged at most every 10 s.
pub(crate) fn note_target_place(desc: &crate::resource::ResourceDesc, image: &crate::vk::NativeImage, reason: &'static str) {
    targets_on_card::note(desc, image, reason);
}

mod targets_on_card {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use pengvin_probe::Mutex;

    use crate::settings::TargetsOnCard;
    use crate::vk::NativeImage;
    use crate::vk::ffi::{VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, VK_IMAGE_USAGE_STORAGE_BIT};

    /// With `all`: a render target or depth buffer is held (at an address of ours) instead of bound at the title's
    /// address, unless the console lays it out linear (the title's CPU reads those) or it is a shared depth alias.
    pub(super) fn kept_off_title_address(desc: &crate::resource::ResourceDesc) -> bool {
        crate::settings::settings().targets_on_card == TargetsOnCard::All
            && desc.dimension >= 2
            && desc.flags & 0x3 != 0
            && crate::resource::console_linear_row_pitch(desc).is_none()
    }

    #[derive(Default)]
    struct Tally {
        by: BTreeMap<(&'static str, &'static str, u32), (u64, u64)>,
        logged: Option<Instant>,
        changed: bool,
        said: bool,
    }

    static TALLY: Mutex<Tally> = Mutex::new(Tally { by: BTreeMap::new(), logged: None, changed: false, said: false });

    pub(super) fn note(desc: &crate::resource::ResourceDesc, image: &NativeImage, reason: &'static str) {
        let usage = image.effective_usage;
        let what = if usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT != 0 {
            "target"
        } else if usage & VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT != 0 {
            "depth"
        } else if usage & VK_IMAGE_USAGE_STORAGE_BIT != 0 && desc.flags & 0x4 != 0 {
            // Counted only: UAV-only textures (the title's compute outputs, our depth twins) never move.
            if image.memory_size >= 1 << 20 { "storage (UAV only, 1 MiB or more)" } else { "storage (UAV only, under 1 MiB)" }
        } else {
            return;
        };
        let mode = crate::settings::settings().targets_on_card;
        if mode == TargetsOnCard::Off {
            return;
        }
        let place = if image.card_only() {
            "card-only memory"
        } else if !image.owns_memory() && reason == "bound_linear" {
            "title memory, bound console-linear at the title's address"
        } else if !image.owns_memory() {
            "title memory, bound at the title's address"
        } else if image.paged() {
            "title memory, held by pages"
        } else if reason == "aliased" || image.is_aliasable() {
            "title memory, aliased"
        } else {
            "title memory, held"
        };
        let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
        if !std::mem::replace(&mut tally.said, true) {
            tracing::info!(
                ?mode,
                "dev.targets_on_card: render targets and depth are held (console-linear ones excepted) and placed in card-only memory"
            );
        }
        let e = tally.by.entry((what, place, desc.format)).or_default();
        e.0 += 1;
        e.1 += image.memory_size;
        tally.changed = true;
        let due = tally.logged.is_none_or(|at| at.elapsed() >= Duration::from_secs(10));
        if !due {
            return;
        }
        tally.logged = Some(Instant::now());
        tally.changed = false;
        let mut sums: BTreeMap<(&str, &str), (u64, u64)> = BTreeMap::new();
        for (&(what, place, _), &(n, bytes)) in &tally.by {
            let s = sums.entry((what, place)).or_default();
            s.0 += n;
            s.1 += bytes;
        }
        let total = |what: &str| sums.iter().filter(|((w, _), _)| *w == what).map(|(_, v)| v.1).sum::<u64>().max(1);
        let line: Vec<String> = sums
            .iter()
            .map(|(&(what, place), &(n, bytes))| {
                format!("{what} in {place}: {n} images {} MiB ({:.0}%)", bytes >> 20, 100.0 * bytes as f64 / total(what) as f64)
            })
            .collect();
        let mut formats: Vec<(&(&str, &str, u32), &(u64, u64))> = tally.by.iter().collect();
        formats.sort_by_key(|(_, v)| std::cmp::Reverse(v.1));
        let top: Vec<String> = formats
            .iter()
            .take(24)
            .map(|((what, place, format), (n, bytes))| format!("{what} dxgi {format} {place}: {n} {} MiB", bytes >> 20))
            .collect();
        tracing::info!(?mode, made = %line.join("; "), by_format = %top.join("; "), "dev.targets_on_card: render targets and depth made so far, by where they live");
    }
}

const fn bound_image_placement(
    provider: crate::vk::host::ProviderFacts,
    place: Option<(u64, u64)>,
) -> Result<(u64, u64), &'static str> {
    match place {
        None => Err("no_place"),
        Some((va, room)) => {
            if !provider.shows_device_memory {
                Err("provider_no_bind")
            } else {
                Ok((va, room))
            }
        }
    }
}

const fn should_query_bound_target_requirements(
    provider: crate::vk::host::ProviderFacts,
    desc: &crate::resource::ResourceDesc,
) -> bool {
    provider.shows_device_memory
        && desc.dimension >= 2
        && desc.flags & 0x5 != 0
        && desc.flags & 0x2 == 0
}

#[cfg(test)]
mod tests {
    #[test]
    fn title_timestamps_bracket_one_batch_with_or_without_a_prologue() {
        use super::*;

        let command = |handle| VkCommandBufferSubmitInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            p_next: std::ptr::null(),
            command_buffer: handle,
            device_mask: 1,
        };
        let batch = |commands: &[VkCommandBufferSubmitInfo]| VkSubmitInfo2 {
            s_type: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            p_next: std::ptr::null(),
            flags: 0,
            wait_semaphore_info_count: 0,
            p_wait_semaphore_infos: std::ptr::null(),
            command_buffer_info_count: commands.len() as u32,
            p_command_buffer_infos: commands.as_ptr(),
            signal_semaphore_info_count: 0,
            p_signal_semaphore_infos: std::ptr::null(),
        };
        let prologue = [command(10)];
        let title = [command(20), command(21)];
        let original = [batch(&prologue), batch(&title), batch(&[])];
        for (inline, batches) in [(true, &original[..]), (false, &original[1..])] {
            let batch = TitleBatch::new(inline, &[(1, 2), (3, 4)], None);
            let commands = batch.timestamp_commands(batches, [30, 31]);
            assert_eq!(batch.index, usize::from(inline));
            assert_eq!(batch.completion, Some((3, 4)));
            assert_eq!(commands.iter().map(|command| command.command_buffer).collect::<Vec<_>>(), [30, 20, 21, 31]);
            assert_eq!(commands[1].device_mask, 1);
            let mut measured = batches.to_vec();
            batch.install(&mut measured, &commands);
            assert_eq!(measured[batch.index].command_buffer_info_count, 4);
            assert_eq!(measured[batch.index].p_command_buffer_infos, commands.as_ptr());
            if inline {
                assert_eq!(measured[0].p_command_buffer_infos, prologue.as_ptr());
                assert_eq!(measured[0].command_buffer_info_count, 1);
            }
            assert_eq!(measured.last().unwrap().command_buffer_info_count, 0);
        }
    }

    use super::*;
    use crate::d3d12x::views::encode_gfx10_ssharp;
    use crate::vk::host::wave_lanes;
    use pengvin_shader::spirv::Wave64;

    fn subgroups(stages: u32, min: u32, max: u32) -> VkPhysicalDeviceSubgroupSizeControlProperties {
        VkPhysicalDeviceSubgroupSizeControlProperties {
            sType: 0,
            pNext: std::ptr::null_mut(),
            minSubgroupSize: min,
            maxSubgroupSize: max,
            maxComputeWorkgroupSubgroups: 32,
            requiredSubgroupSizeStages: stages,
        }
    }

    #[test]
    fn a_paired_64_lane_wave_requires_32_lane_subgroups() {
        const COMPUTE: u32 = VK_SHADER_STAGE_COMPUTE_BIT;
        const MESH: u32 = VK_SHADER_STAGE_MESH_BIT_EXT;
        // NVIDIA's driver: 32 lanes only.
        let nvidia = subgroups(COMPUTE | MESH, 32, 32);
        for stage in [COMPUTE, MESH] {
            assert_eq!(required_subgroup_size(true, &nvidia, stage, wave_lanes(true, Wave64::Paired)), Some(32));
            assert_eq!(required_subgroup_size(true, &nvidia, stage, wave_lanes(false, Wave64::Paired)), Some(32));
        }
        assert_eq!(required_subgroup_size(true, &nvidia, COMPUTE, wave_lanes(true, Wave64::Native)), None);
        assert_eq!(
            required_subgroup_size(true, &subgroups(COMPUTE, 8, 32), COMPUTE, wave_lanes(true, Wave64::Paired)),
            Some(32)
        );
    }

    #[test]
    fn a_native_wave_requires_its_own_lanes() {
        const COMPUTE: u32 = VK_SHADER_STAGE_COMPUTE_BIT;
        let radv = subgroups(COMPUTE, 32, 64);
        assert_eq!(required_subgroup_size(true, &radv, COMPUTE, wave_lanes(true, Wave64::Native)), Some(64));
        assert_eq!(required_subgroup_size(true, &radv, COMPUTE, wave_lanes(false, Wave64::Native)), Some(32));
    }

    #[test]
    fn no_size_is_required_of_a_stage_the_device_does_not_let_require_one() {
        const COMPUTE: u32 = VK_SHADER_STAGE_COMPUTE_BIT;
        let radv = subgroups(COMPUTE, 32, 64);
        assert_eq!(required_subgroup_size(true, &radv, VK_SHADER_STAGE_FRAGMENT_BIT, 32), None);
        assert_eq!(required_subgroup_size(false, &radv, COMPUTE, 32), None);
    }

    fn load_without(missing: &[&CStr], shader_module_identifier: bool) -> Result<VkFns, crate::vk::host::Refusal> {
        unsafe extern "system" fn unused_device_entry() {}
        unsafe extern "system" fn test_device_proc_addr(
            device: VkDevice,
            name: *const std::ffi::c_char,
        ) -> Option<crate::vk::ffi::PFN_vkVoidFunction> {
            let missing = unsafe { &*(device as *const &[&CStr]) };
            let name = unsafe { CStr::from_ptr(name) };
            (!missing.contains(&name)).then_some(unused_device_entry)
        }
        load_backend_fns(&raw const missing as usize, test_device_proc_addr, "test device", shader_module_identifier, true)
    }

    #[test]
    fn paired_compute_stage_flags_require_full_subgroups_when_supported() {
        use crate::vk::ffi::VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT;
        assert_eq!(
            compute_stage_flags(true, true, Wave64::Paired),
            VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT
        );
        assert_eq!(compute_stage_flags(true, true, Wave64::Native), 0);
        assert_eq!(compute_stage_flags(false, true, Wave64::Paired), 0);
        assert_eq!(compute_stage_flags(true, false, Wave64::Paired), 0);
    }

    #[test]
    fn each_literal_sampler_is_patched_with_its_slot() {
        let ssharp: [u32; 4] = [0, 0x0000_0F00, 0x0050_0000, 0];
        let s_mov_b32 = |sgpr: u32, value: u32| [0xBE80_03FF | (sgpr << 16), value];
        let program: Vec<u32> = ssharp
            .into_iter()
            .enumerate()
            .flat_map(|(i, word)| s_mov_b32(16 + i as u32, word))
            .chain([0xF110_0108, 0x0082_0004, 0xF130_0108, 0x0082_0004, 0xBF81_0000])
            .collect();
        let code: Vec<u8> = program.iter().flat_map(|w| w.to_le_bytes()).collect();
        let options = pengvin_shader::ShaderOptions {
            stage: pengvin_shader::ShaderStage::Compute,
            wave64: false,
            target: pengvin_shader::Target {
                descriptors: pengvin_shader::spirv::Descriptors::Indexed,
                ..pengvin_shader::Target::default()
            },
            ..pengvin_shader::ShaderOptions::default()
        };
        let mut compiled =
            pengvin_shader::spirv::translate_gfx10_to_spirv(&code, &options).unwrap();
        let literals = compiled.literal_samplers.clone();
        assert_eq!(
            literals.iter().map(|l| (l.ssharp, l.compare)).collect::<Vec<_>>(),
            [(ssharp, false), (ssharp, true)]
        );
        let unpatched = compiled.words.clone();
        assert!(literals.iter().all(|l| unpatched[l.word_offset] == 0));

        patch_literal_samplers(&mut compiled, |_, _| None);
        assert_eq!(compiled.words, unpatched);

        patch_literal_samplers(&mut compiled, |_, compare| Some(if compare { 9 } else { 7 }));
        let changed: Vec<(usize, u32)> = compiled
            .words
            .iter()
            .zip(&unpatched)
            .enumerate()
            .filter(|(_, (now, before))| now != before)
            .map(|(at, (&now, _))| (at, now))
            .collect();
        assert_eq!(
            changed,
            [(literals[0].word_offset, 7), (literals[1].word_offset, 9)]
        );
        // Sizing reads the unpatched translation: the patch changes no size it is scheduled by.
        let size = crate::d3d12x::compiler::StageSize::of;
        assert_eq!(size(&compiled.words), size(&unpatched));
    }

    fn base_sampler() -> SamplerDesc {
        SamplerDesc {
            mag: 1,
            min: 1,
            mip: 2,
            z: 0,
            mode: 0,
            address: [3, 3, 3],
            min_lod: 0.0,
            max_lod: 15.0,
            bias: 0.0,
            bias_secondary: 0.0,
            anisotropy: 1,
            compare: 0,
            border: [0.0; 4],
            unnormalized: false,
            truncate: false,
            cube_wrap: true,
            aniso_override: true,
            perf_mip: None,
            perf_z: 0,
        }
    }

    #[test]
    fn sampler_x_aniso_point_maps_to_nearest_filter() {
        let desc = SamplerDesc {
            mag: 2,
            min: 2,
            anisotropy: 8,
            ..base_sampler()
        };
        let vk = vk_sampler_desc(&desc);
        assert_eq!(vk.mag_filter, 0, "ANISO_POINT mag must map to VK_FILTER_NEAREST");
        assert_eq!(vk.min_filter, 0, "ANISO_POINT min must map to VK_FILTER_NEAREST");
        assert!(vk.anisotropy_enable);
    }

    #[test]
    fn sampler_x_mip_none_clamps_max_lod_and_preserves_ssharp_mip_filter() {
        let desc = SamplerDesc {
            mip: 0,
            min_lod: 1.0,
            max_lod: 15.0,
            ..base_sampler()
        };
        let vk = vk_sampler_desc(&desc);
        assert_eq!(vk.mipmap_mode, 0);
        assert_eq!(
            f32::from_bits(vk.max_lod_bits),
            1.0,
            "MIP_FILTER_NONE must clamp Vulkan max_lod to min_lod"
        );
        let radv_ssharp = [0, 0, 1 << 26, 0];
        let fallback = encode_gfx10_ssharp(&desc);
        let patched = patch_radv_ssharp(radv_ssharp, fallback);
        assert_eq!(
            (patched[2] >> 26) & 3,
            0,
            "MIP_FILTER_NONE must be preserved in S# word 2 bits 26..27"
        );
    }

    #[test]
    fn sampler_x_disable_cube_wrap_is_preserved_in_ssharp() {
        let desc = SamplerDesc {
            cube_wrap: false,
            ..base_sampler()
        };
        let radv_ssharp = [0; 4];
        let fallback = encode_gfx10_ssharp(&desc);
        let patched = patch_radv_ssharp(radv_ssharp, fallback);
        assert_eq!(
            (patched[0] >> 28) & 1,
            1,
            "DISABLE_CUBE_WRAP must be preserved in S# word 0 bit 28"
        );
    }

    #[test]
    fn clock_query_requires_graphics_or_compute_queue_with_valid_timestamps() {
        use crate::vk::ffi::{VK_QUEUE_COMPUTE_BIT, VK_QUEUE_GRAPHICS_BIT, VK_QUEUE_TRANSFER_BIT};

        let cases = [
            ("graphics with timestamps", VK_QUEUE_GRAPHICS_BIT, 64, 1.0, true, true),
            ("compute with timestamps", VK_QUEUE_COMPUTE_BIT, 64, 10.0, true, true),
            ("transfer-only queue", VK_QUEUE_TRANSFER_BIT, 64, 1.0, true, false),
            ("zero valid bits", VK_QUEUE_GRAPHICS_BIT, 0, 1.0, true, false),
            ("36-bit valid bits", VK_QUEUE_GRAPHICS_BIT, 36, 1.0, true, false),
            ("63-bit valid bits", VK_QUEUE_GRAPHICS_BIT, 63, 1.0, true, false),
            ("zero period", VK_QUEUE_GRAPHICS_BIT, 64, 0.0, true, false),
            ("nan period", VK_QUEUE_GRAPHICS_BIT, 64, f64::NAN, true, false),
            ("missing cmd_write_timestamp2", VK_QUEUE_GRAPHICS_BIT, 64, 1.0, false, false),
        ];
        for (name, flags, bits, period, has_fn, want) in cases {
            assert_eq!(
                clock_query_supported(flags, bits, period, has_fn),
                want,
                "case {name}"
            );
        }
    }

}

/// Whether `vkCmdWriteTimestamp2` + `vkCmdCopyQueryPoolResultsToMemoryKHR` is valid on a queue
/// family: require a full 64-bit timestamp counter (`timestampValidBits >= 64`, matching the
/// profiler's query-stamp rule so 64-bit deltas never wrap), positive `timestampPeriod`, and a
/// queue family with `VK_QUEUE_GRAPHICS_BIT` or `VK_QUEUE_COMPUTE_BIT`.
pub(crate) fn clock_query_supported(
    queue_flags: u32,
    timestamp_valid_bits: u32,
    timestamp_period: f64,
    has_write_timestamp2: bool,
) -> bool {
    has_write_timestamp2
        && timestamp_valid_bits >= 64
        && timestamp_period > 0.0
        && (queue_flags
            & (crate::vk::ffi::VK_QUEUE_GRAPHICS_BIT | crate::vk::ffi::VK_QUEUE_COMPUTE_BIT))
            != 0
}

fn linear_refused(va: u64, desc: &crate::resource::ResourceDesc, why: &crate::vk::VkError) {
    static SEEN: Mutex<Option<std::collections::HashSet<(u32, u64, u32, String)>>> = Mutex::new(None);
    let why = why.to_string();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.get_or_insert_with(Default::default).insert((desc.format, desc.width, desc.height, why.clone())) {
        tracing::info!(
            va = format_args!("{va:#x}"),
            width = desc.width,
            height = desc.height,
            format = desc.format,
            flags = format_args!("{:#x}", desc.flags),
            %why,
            "linear target kept in the host's tiling"
        );
    }
}
