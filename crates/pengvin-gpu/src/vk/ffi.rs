
#![allow(non_camel_case_types, non_snake_case)]

use std::ffi::{CStr, c_char, c_void};


pub type VkBool32 = u32;
pub type VkFlags = u32;
pub type VkFlags64 = u64;
pub type VkDeviceSize = u64;
pub type VkDeviceAddress = u64;
pub type VkResult = i32;
pub type VkStructureType = u32;
pub type VkFormat = i32;
pub type VkImageLayout = i32;
pub type VkDescriptorType = i32;

pub type VkInstance = usize;
pub type VkPhysicalDevice = usize;
pub type VkDevice = usize;
pub type VkQueue = usize;
pub type VkCommandBuffer = usize;

pub type VkDeviceMemory = u64;
pub type VkBuffer = u64;
pub type VkBufferView = u64;
pub type VkImage = u64;
pub type VkImageView = u64;
pub type VkSampler = u64;
pub type VkSemaphore = u64;
pub type VkFence = u64;
pub type VkCommandPool = u64;
pub type VkDescriptorPool = u64;
pub type VkDescriptorSetLayout = u64;
pub type VkDescriptorSet = u64;
pub type VkPipelineLayout = u64;
pub type VkPipeline = u64;
pub type VkPipelineCache = u64;
pub type VkShaderModule = u64;
pub type VkShaderEXT = u64;
pub type VkSurfaceKHR = u64;
pub type VkSwapchainKHR = u64;
pub type VkQueryPool = u64;
pub type VkAccelerationStructureKHR = u64;

pub const VK_NULL_HANDLE: u64 = 0;
pub const VK_TRUE: VkBool32 = 1;
pub const VK_FALSE: VkBool32 = 0;
pub const VK_WHOLE_SIZE: VkDeviceSize = u64::MAX;
pub const VK_QUEUE_FAMILY_IGNORED: u32 = u32::MAX;
pub const VK_REMAINING_MIP_LEVELS: u32 = u32::MAX;
pub const VK_REMAINING_ARRAY_LAYERS: u32 = u32::MAX;
pub const VK_LOD_CLAMP_NONE: f32 = 1000.0;

pub const fn vk_make_api_version(variant: u32, major: u32, minor: u32, patch: u32) -> u32 {
    (variant << 29) | (major << 22) | (minor << 12) | patch
}

pub const VK_API_VERSION_1_3: u32 = vk_make_api_version(0, 1, 3, 0);
pub const VK_API_VERSION_1_4: u32 = vk_make_api_version(0, 1, 4, 0);


pub const VK_SUCCESS: VkResult = 0;
pub const VK_NOT_READY: VkResult = 1;
pub const VK_TIMEOUT: VkResult = 2;
pub const VK_EVENT_SET: VkResult = 3;
pub const VK_EVENT_RESET: VkResult = 4;
pub const VK_INCOMPLETE: VkResult = 5;
pub const VK_SUBOPTIMAL_KHR: VkResult = 1_000_001_003;
pub const VK_PIPELINE_COMPILE_REQUIRED: VkResult = 1_000_297_000;
pub const VK_INCOMPATIBLE_SHADER_BINARY_EXT: VkResult = 1_000_482_000;
pub const VK_ERROR_OUT_OF_HOST_MEMORY: VkResult = -1;
pub const VK_ERROR_OUT_OF_DEVICE_MEMORY: VkResult = -2;
pub const VK_ERROR_INITIALIZATION_FAILED: VkResult = -3;
pub const VK_ERROR_DEVICE_LOST: VkResult = -4;
pub const VK_ERROR_MEMORY_MAP_FAILED: VkResult = -5;
pub const VK_ERROR_LAYER_NOT_PRESENT: VkResult = -6;
pub const VK_ERROR_EXTENSION_NOT_PRESENT: VkResult = -7;
pub const VK_ERROR_FEATURE_NOT_PRESENT: VkResult = -8;
pub const VK_ERROR_INCOMPATIBLE_DRIVER: VkResult = -9;
pub const VK_ERROR_FORMAT_NOT_SUPPORTED: VkResult = -11;
pub const VK_ERROR_SURFACE_LOST_KHR: VkResult = -1_000_000_000;
pub const VK_ERROR_OUT_OF_DATE_KHR: VkResult = -1_000_001_004;


pub const VK_STRUCTURE_TYPE_APPLICATION_INFO: VkStructureType = 0;
pub const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: VkStructureType = 1;
pub const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: VkStructureType = 2;
pub const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: VkStructureType = 3;
pub const VK_STRUCTURE_TYPE_SUBMIT_INFO: VkStructureType = 4;
pub const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO: VkStructureType = 5;
pub const VK_STRUCTURE_TYPE_FENCE_CREATE_INFO: VkStructureType = 8;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO: VkStructureType = 9;
pub const VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO: VkStructureType = 11;
pub const VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO: VkStructureType = 12;
pub const VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO: VkStructureType = 14;
pub const VK_STRUCTURE_TYPE_BUFFER_VIEW_CREATE_INFO: VkStructureType = 13;
pub const VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO: VkStructureType = 15;
pub const VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO: VkStructureType = 1_000_117_002;
pub const VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO: VkStructureType = 16;
pub const VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO: VkStructureType = 17;
pub const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO: VkStructureType = 18;
pub const VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO: VkStructureType = 29;
pub const VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO: VkStructureType = 30;
pub const VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO: VkStructureType = 31;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SAMPLER_FILTER_MINMAX_PROPERTIES: VkStructureType =
    1000130000;
pub const VK_STRUCTURE_TYPE_SAMPLER_REDUCTION_MODE_CREATE_INFO: VkStructureType = 1000130001;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: VkStructureType = 32;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO: VkStructureType = 33;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO: VkStructureType = 34;
pub const VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET: VkStructureType = 35;
pub const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: VkStructureType = 39;
pub const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: VkStructureType = 40;
pub const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: VkStructureType = 42;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES: VkStructureType = 49;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES: VkStructureType = 51;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES: VkStructureType = 53;

pub const VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR: VkStructureType = 1_000_001_000;
pub const VK_STRUCTURE_TYPE_PRESENT_INFO_KHR: VkStructureType = 1_000_001_001;
pub const VK_STRUCTURE_TYPE_XCB_SURFACE_CREATE_INFO_KHR: VkStructureType = 1_000_005_000;
pub const VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR: VkStructureType = 1_000_006_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2: VkStructureType = 1_000_059_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2: VkStructureType = 1_000_059_001;
pub const VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO: VkStructureType = 1_000_060_000;
pub const VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO: VkStructureType = 1_000_072_000;
pub const VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO: VkStructureType = 1_000_072_002;
pub const VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO: VkStructureType = 1_000_147_000;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO: VkStructureType =
    1_000_161_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_PROPERTIES: VkStructureType =
    1_000_161_002;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO: VkStructureType = 1_000_207_002;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO: VkStructureType = 1_000_207_004;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO: VkStructureType = 1_000_207_005;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT: VkStructureType =
    1_000_212_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_SIZE_CONTROL_PROPERTIES: VkStructureType =
    1_000_225_000;
pub const VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_REQUIRED_SUBGROUP_SIZE_CREATE_INFO:
    VkStructureType = 1_000_225_001;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PRIORITY_FEATURES_EXT: VkStructureType =
    1_000_238_000;
pub const VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO: VkStructureType = 1_000_244_001;
pub const VK_STRUCTURE_TYPE_BUFFER_OPAQUE_CAPTURE_ADDRESS_CREATE_INFO: VkStructureType = 1_000_257_002;
pub const VK_STRUCTURE_TYPE_MEMORY_OPAQUE_CAPTURE_ADDRESS_ALLOCATE_INFO: VkStructureType = 1_000_257_003;
pub const VK_STRUCTURE_TYPE_MEMORY_MAP_INFO: VkStructureType = 1_000_271_000;
pub const VK_STRUCTURE_TYPE_MEMORY_UNMAP_INFO: VkStructureType = 1_000_271_001;
pub const VK_STRUCTURE_TYPE_MEMORY_BARRIER_2: VkStructureType = 1_000_314_000;
pub const VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER_2: VkStructureType = 1_000_314_001;
pub const VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2: VkStructureType = 1_000_314_002;
pub const VK_STRUCTURE_TYPE_DEPENDENCY_INFO: VkStructureType = 1_000_314_003;
pub const VK_STRUCTURE_TYPE_SUBMIT_INFO_2: VkStructureType = 1_000_314_004;
pub const VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO: VkStructureType = 1_000_314_005;
pub const VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO: VkStructureType = 1_000_314_006;
pub const VK_STRUCTURE_TYPE_HDR_METADATA_EXT: VkStructureType = 1_000_105_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_BUFFER_PROPERTIES_EXT: VkStructureType =
    1_000_316_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_BUFFER_FEATURES_EXT: VkStructureType =
    1_000_316_002;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_ADDRESS_INFO_EXT: VkStructureType = 1_000_316_003;
pub const VK_STRUCTURE_TYPE_DESCRIPTOR_GET_INFO_EXT: VkStructureType = 1_000_316_004;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FLOAT_CONTROLS_PROPERTIES: VkStructureType =
    1_000_197_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT: VkStructureType =
    1_000_328_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_PROPERTIES_EXT: VkStructureType =
    1_000_328_001;
pub const VK_STRUCTURE_TYPE_COPY_IMAGE_INFO_2: VkStructureType = 1_000_337_001;
pub const VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2: VkStructureType = 1_000_337_002;
pub const VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2: VkStructureType = 1_000_337_003;
pub const VK_STRUCTURE_TYPE_BLIT_IMAGE_INFO_2: VkStructureType = 1_000_337_004;
pub const VK_STRUCTURE_TYPE_IMAGE_COPY_2: VkStructureType = 1_000_337_007;
pub const VK_STRUCTURE_TYPE_IMAGE_BLIT_2: VkStructureType = 1_000_337_008;
pub const VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2: VkStructureType = 1_000_337_009;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_3_FEATURES_EXT:
    VkStructureType = 1_000_455_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_5_FEATURES_KHR: VkStructureType =
    1_000_470_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_OBJECT_FEATURES_EXT: VkStructureType =
    1_000_482_000;
pub const VK_STRUCTURE_TYPE_SHADER_CREATE_INFO_EXT: VkStructureType = 1_000_482_002;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CONDITIONAL_RENDERING_FEATURES_EXT: VkStructureType = 1_000_081_001;


pub const VK_PRIMITIVE_TOPOLOGY_RECT_LIST_RADV: u32 = 1_000_999_000;
pub const VK_STRUCTURE_TYPE_RAW_INDIRECT_BUFFER_RADV: VkStructureType = 1_000_999_002;
pub const VK_STRUCTURE_TYPE_RAW_INFO_RADV: VkStructureType = 1_000_999_003;

pub const VK_MEMORY_ALIAS_SPACE_BIT_RADV: u32 = 0x8000_0000;
pub const VK_MEMORY_ALIAS_BVH64_BIT_RADV: u32 = 0x1000_0000;
pub const VK_MEMORY_ALIAS_POOL_BIT_RADV: u32 = 0x0800_0000;
pub const VK_MEMORY_ALIAS_IDENTITY_BIT_RADV: u32 = 0x0400_0000;
pub const VK_MEMORY_ALIAS_CARD_BIT_RADV: u32 = 0x0200_0000;
pub const VK_MEMORY_ALIAS_RAW_INFO_BIT_RADV: u32 = 0x0100_0000;

pub const VK_MEMORY_ALIAS_READ_WRITE_RADV: u32 = 3;


pub const VK_PHYSICAL_DEVICE_TYPE_OTHER: u32 = 0;
pub const VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: u32 = 1;
pub const VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: u32 = 2;
pub const VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU: u32 = 3;
pub const VK_PHYSICAL_DEVICE_TYPE_CPU: u32 = 4;

pub const VK_QUEUE_GRAPHICS_BIT: VkFlags = 0x0000_0001;
pub const VK_QUEUE_COMPUTE_BIT: VkFlags = 0x0000_0002;
pub const VK_QUEUE_TRANSFER_BIT: VkFlags = 0x0000_0004;
pub const VK_QUEUE_SPARSE_BINDING_BIT: VkFlags = 0x0000_0008;

pub const VK_MEMORY_HEAP_DEVICE_LOCAL_BIT: VkFlags = 0x0000_0001;
pub const VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT: VkFlags = 0x0000_0001;
pub const VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT: VkFlags = 0x0000_0002;
pub const VK_MEMORY_PROPERTY_HOST_COHERENT_BIT: VkFlags = 0x0000_0004;
pub const VK_MEMORY_PROPERTY_HOST_CACHED_BIT: VkFlags = 0x0000_0008;
pub const VK_MEMORY_PROPERTY_LAZILY_ALLOCATED_BIT: VkFlags = 0x0000_0010;
pub const VK_MEMORY_PROPERTY_PROTECTED_BIT: VkFlags = 0x0000_0020;

pub const VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT: VkFlags = 0x0000_0002;
pub const VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_CAPTURE_REPLAY_BIT: VkFlags = 0x0000_0004;

pub const VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT: VkFlags = 0x0000_0001;
pub const VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32_BIT: VkFlags = 0x0000_0002;

pub const VK_SHARING_MODE_EXCLUSIVE: u32 = 0;
pub const VK_SHARING_MODE_CONCURRENT: u32 = 1;

pub const VK_BUFFER_USAGE_TRANSFER_SRC_BIT: VkFlags = 0x0000_0001;
pub const VK_BUFFER_USAGE_TRANSFER_DST_BIT: VkFlags = 0x0000_0002;
pub const VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT: VkFlags = 0x0000_0004;
pub const VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT: VkFlags = 0x0000_0008;
pub const VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT: VkFlags = 0x0000_0010;
pub const VK_BUFFER_USAGE_STORAGE_BUFFER_BIT: VkFlags = 0x0000_0020;
pub const VK_BUFFER_USAGE_INDEX_BUFFER_BIT: VkFlags = 0x0000_0040;
pub const VK_BUFFER_USAGE_VERTEX_BUFFER_BIT: VkFlags = 0x0000_0080;
pub const VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT: VkFlags = 0x0000_0100;
pub const VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT: VkFlags = 0x0002_0000;
pub const VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR: VkFlags =
    0x0008_0000;
pub const VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR: VkFlags = 0x0010_0000;
pub const VK_BUFFER_USAGE_SAMPLER_DESCRIPTOR_BUFFER_BIT_EXT: VkFlags = 0x0020_0000;
pub const VK_BUFFER_USAGE_RESOURCE_DESCRIPTOR_BUFFER_BIT_EXT: VkFlags = 0x0040_0000;

pub const VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT: VkFlags = 0x0000_0008;
pub const VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT: VkFlags = 0x0000_0010;
pub const VK_IMAGE_CREATE_2D_ARRAY_COMPATIBLE_BIT: VkFlags = 0x0000_0020;
pub const VK_IMAGE_CREATE_BLOCK_TEXEL_VIEW_COMPATIBLE_BIT: VkFlags = 0x0000_0080;
pub const VK_IMAGE_CREATE_EXTENDED_USAGE_BIT: VkFlags = 0x0000_0100;
pub const VK_IMAGE_CREATE_ALIAS_BIT: VkFlags = 0x0000_0400;

pub const VK_IMAGE_TYPE_1D: u32 = 0;
pub const VK_IMAGE_TYPE_2D: u32 = 1;
pub const VK_IMAGE_TYPE_3D: u32 = 2;

pub const VK_IMAGE_CREATE_SPARSE_BINDING_BIT: VkFlags = 0x0000_0001;
pub const VK_IMAGE_CREATE_SPARSE_RESIDENCY_BIT: VkFlags = 0x0000_0002;
pub const VK_IMAGE_CREATE_SPARSE_ALIASED_BIT: VkFlags = 0x0000_0004;
pub const VK_IMAGE_CREATE_DISJOINT_BIT: VkFlags = 0x0000_0200;
pub const VK_SPARSE_MEMORY_BIND_METADATA_BIT: VkFlags = 0x0000_0001;

pub const VK_IMAGE_VIEW_TYPE_1D: u32 = 0;
pub const VK_IMAGE_VIEW_TYPE_2D: u32 = 1;
pub const VK_IMAGE_VIEW_TYPE_3D: u32 = 2;
pub const VK_IMAGE_VIEW_TYPE_CUBE: u32 = 3;
pub const VK_IMAGE_VIEW_TYPE_1D_ARRAY: u32 = 4;
pub const VK_IMAGE_VIEW_TYPE_2D_ARRAY: u32 = 5;
pub const VK_IMAGE_VIEW_TYPE_CUBE_ARRAY: u32 = 6;

pub const VK_IMAGE_TILING_OPTIMAL: u32 = 0;
pub const VK_IMAGE_TILING_LINEAR: u32 = 1;

pub const VK_IMAGE_USAGE_TRANSFER_SRC_BIT: VkFlags = 0x0000_0001;
pub const VK_IMAGE_USAGE_TRANSFER_DST_BIT: VkFlags = 0x0000_0002;
pub const VK_IMAGE_USAGE_SAMPLED_BIT: VkFlags = 0x0000_0004;
pub const VK_IMAGE_USAGE_STORAGE_BIT: VkFlags = 0x0000_0008;
pub const VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT: VkFlags = 0x0000_0010;
pub const VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT: VkFlags = 0x0000_0020;

pub const VK_IMAGE_ASPECT_COLOR_BIT: VkFlags = 0x0000_0001;
pub const VK_IMAGE_ASPECT_DEPTH_BIT: VkFlags = 0x0000_0002;
pub const VK_IMAGE_ASPECT_STENCIL_BIT: VkFlags = 0x0000_0004;

pub const VK_IMAGE_LAYOUT_UNDEFINED: VkImageLayout = 0;
pub const VK_IMAGE_LAYOUT_GENERAL: VkImageLayout = 1;
pub const VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL: VkImageLayout = 2;
pub const VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL: VkImageLayout = 3;
pub const VK_IMAGE_LAYOUT_DEPTH_STENCIL_READ_ONLY_OPTIMAL: VkImageLayout = 4;
pub const VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL: VkImageLayout = 5;
pub const VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: VkImageLayout = 6;
pub const VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: VkImageLayout = 7;
pub const VK_IMAGE_LAYOUT_PREINITIALIZED: VkImageLayout = 8;
pub const VK_IMAGE_LAYOUT_DEPTH_READ_ONLY_OPTIMAL: VkImageLayout = 1_000_241_001;
pub const VK_IMAGE_LAYOUT_STENCIL_READ_ONLY_OPTIMAL: VkImageLayout = 1_000_241_003;
pub const VK_IMAGE_LAYOUT_PRESENT_SRC_KHR: VkImageLayout = 1_000_001_002;

pub const VK_COMPONENT_SWIZZLE_IDENTITY: u32 = 0;
pub const VK_COMPONENT_SWIZZLE_ZERO: u32 = 1;
pub const VK_COMPONENT_SWIZZLE_ONE: u32 = 2;
pub const VK_COMPONENT_SWIZZLE_R: u32 = 3;
pub const VK_COMPONENT_SWIZZLE_G: u32 = 4;
pub const VK_COMPONENT_SWIZZLE_B: u32 = 5;
pub const VK_COMPONENT_SWIZZLE_A: u32 = 6;

pub const VK_SAMPLE_COUNT_1_BIT: u32 = 0x0000_0001;
pub const VK_SAMPLE_COUNT_2_BIT: u32 = 0x0000_0002;
pub const VK_SAMPLE_COUNT_4_BIT: u32 = 0x0000_0004;
pub const VK_SAMPLE_COUNT_8_BIT: u32 = 0x0000_0008;

pub const VK_DESCRIPTOR_TYPE_SAMPLER: VkDescriptorType = 0;
pub const VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER: VkDescriptorType = 1;
pub const VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE: VkDescriptorType = 2;
pub const VK_DESCRIPTOR_TYPE_STORAGE_IMAGE: VkDescriptorType = 3;
pub const VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER: VkDescriptorType = 4;
pub const VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER: VkDescriptorType = 5;
pub const VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER: VkDescriptorType = 6;
pub const VK_DESCRIPTOR_TYPE_STORAGE_BUFFER: VkDescriptorType = 7;
pub const VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR: VkDescriptorType = 1_000_150_000;

pub const VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT: VkFlags = 0x0000_0001;
pub const VK_DESCRIPTOR_SET_LAYOUT_CREATE_DESCRIPTOR_BUFFER_BIT_EXT: VkFlags = 0x0000_0010;
pub const VK_DESCRIPTOR_SET_LAYOUT_CREATE_UPDATE_AFTER_BIND_POOL_BIT: VkFlags = 0x0000_0002;
pub const VK_DESCRIPTOR_POOL_CREATE_UPDATE_AFTER_BIND_BIT: VkFlags = 0x0000_0002;
pub const VK_DESCRIPTOR_BINDING_UPDATE_AFTER_BIND_BIT: VkFlags = 0x0000_0001;
pub const VK_DESCRIPTOR_BINDING_UPDATE_UNUSED_WHILE_PENDING_BIT: VkFlags = 0x0000_0002;
pub const VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT: VkFlags = 0x0000_0004;
pub const VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT: VkFlags = 0x0000_0001;
pub const VK_PIPELINE_CREATE_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT: VkFlags = 0x0000_0100;
pub const VK_PIPELINE_CREATE_DESCRIPTOR_BUFFER_BIT_EXT: VkFlags = 0x2000_0000;
pub const VK_PIPELINE_CACHE_CREATE_EXTERNALLY_SYNCHRONIZED_BIT: VkFlags = 0x0000_0001;
pub const VK_PIPELINE_SHADER_STAGE_CREATE_ALLOW_VARYING_SUBGROUP_SIZE_BIT: VkFlags = 0x0000_0001;
pub const VK_PIPELINE_SHADER_STAGE_CREATE_REQUIRE_FULL_SUBGROUPS_BIT: VkFlags = 0x0000_0002;

pub const VK_SHADER_CREATE_LINK_STAGE_BIT_EXT: VkFlags = 0x0000_0001;
pub const VK_SHADER_CREATE_ALLOW_VARYING_SUBGROUP_SIZE_BIT_EXT: VkFlags = 0x0000_0002;
pub const VK_SHADER_CREATE_REQUIRE_FULL_SUBGROUPS_BIT_EXT: VkFlags = 0x0000_0004;
pub const VK_SHADER_CREATE_NO_TASK_SHADER_BIT_EXT: VkFlags = 0x0000_0008;
pub const VK_SHADER_CODE_TYPE_BINARY_EXT: u32 = 0;
pub const VK_SHADER_CODE_TYPE_SPIRV_EXT: u32 = 1;
pub const VK_STRUCTURE_TYPE_SHADER_REQUIRED_SUBGROUP_SIZE_CREATE_INFO_EXT: VkStructureType = 1_000_225_001;

pub const VK_SHADER_STAGE_VERTEX_BIT: VkFlags = 0x0000_0001;
pub const VK_SHADER_STAGE_FRAGMENT_BIT: VkFlags = 0x0000_0010;
pub const VK_SHADER_STAGE_COMPUTE_BIT: VkFlags = 0x0000_0020;
pub const VK_SHADER_STAGE_ALL_GRAPHICS: VkFlags = 0x0000_001F;
pub const VK_SHADER_STAGE_ALL: VkFlags = 0x7FFF_FFFF;

pub const VK_PIPELINE_BIND_POINT_GRAPHICS: u32 = 0;
pub const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;

pub const VK_SEMAPHORE_TYPE_BINARY: u32 = 0;
pub const VK_SEMAPHORE_TYPE_TIMELINE: u32 = 1;
pub const VK_SEMAPHORE_WAIT_ANY_BIT: VkFlags = 0x0000_0001;

pub const VK_FENCE_CREATE_SIGNALED_BIT: VkFlags = 0x0000_0001;

pub const VK_COMMAND_POOL_CREATE_TRANSIENT_BIT: VkFlags = 0x0000_0001;
pub const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: VkFlags = 0x0000_0002;
pub const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
pub const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: VkFlags = 0x0000_0001;
pub const VK_COMMAND_BUFFER_USAGE_SIMULTANEOUS_USE_BIT: VkFlags = 0x0000_0004;

pub const VK_FILTER_NEAREST: u32 = 0;
pub const VK_FILTER_LINEAR: u32 = 1;

pub const VK_SAMPLER_MIPMAP_MODE_NEAREST: u32 = 0;
pub const VK_SAMPLER_MIPMAP_MODE_LINEAR: u32 = 1;

pub const VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE: u32 = 0;
pub const VK_SAMPLER_REDUCTION_MODE_MIN: u32 = 1;
pub const VK_SAMPLER_REDUCTION_MODE_MAX: u32 = 2;

pub const VK_SAMPLER_ADDRESS_MODE_REPEAT: u32 = 0;
pub const VK_SAMPLER_ADDRESS_MODE_MIRRORED_REPEAT: u32 = 1;
pub const VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE: u32 = 2;
pub const VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER: u32 = 3;
pub const VK_SAMPLER_ADDRESS_MODE_MIRROR_CLAMP_TO_EDGE: u32 = 4;

pub const VK_COMPARE_OP_NEVER: u32 = 0;
pub const VK_COMPARE_OP_LESS: u32 = 1;
pub const VK_COMPARE_OP_EQUAL: u32 = 2;
pub const VK_COMPARE_OP_LESS_OR_EQUAL: u32 = 3;
pub const VK_COMPARE_OP_GREATER: u32 = 4;
pub const VK_COMPARE_OP_NOT_EQUAL: u32 = 5;
pub const VK_COMPARE_OP_GREATER_OR_EQUAL: u32 = 6;
pub const VK_COMPARE_OP_ALWAYS: u32 = 7;

pub const VK_BORDER_COLOR_FLOAT_TRANSPARENT_BLACK: u32 = 0;
pub const VK_BORDER_COLOR_INT_TRANSPARENT_BLACK: u32 = 1;
pub const VK_BORDER_COLOR_FLOAT_OPAQUE_BLACK: u32 = 2;
pub const VK_BORDER_COLOR_INT_OPAQUE_BLACK: u32 = 3;
pub const VK_BORDER_COLOR_FLOAT_OPAQUE_WHITE: u32 = 4;
pub const VK_BORDER_COLOR_INT_OPAQUE_WHITE: u32 = 5;

pub const VK_COLOR_SPACE_SRGB_NONLINEAR_KHR: u32 = 0;
pub const VK_COLOR_SPACE_HDR10_ST2084_EXT: u32 = 1_000_104_008;
pub const VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR: u32 = 0x0000_0001;
pub const VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR: u32 = 0x0000_0001;

pub const VK_PRESENT_MODE_IMMEDIATE_KHR: u32 = 0;
pub const VK_PRESENT_MODE_MAILBOX_KHR: u32 = 1;
pub const VK_PRESENT_MODE_FIFO_KHR: u32 = 2;
pub const VK_PRESENT_MODE_FIFO_RELAXED_KHR: u32 = 3;

pub const VK_INDEX_TYPE_UINT16: u32 = 0;
pub const VK_INDEX_TYPE_UINT32: u32 = 1;
pub const VK_INDEX_TYPE_NONE_KHR: u32 = 1_000_165_000;
pub const VK_INDEX_TYPE_UINT8: u32 = 1_000_265_000;

pub const VK_QUERY_TYPE_TIMESTAMP: u32 = 2;
pub const VK_QUERY_TYPE_ACCELERATION_STRUCTURE_COMPACTED_SIZE_KHR: u32 = 1_000_150_000;
pub const VK_QUERY_TYPE_ACCELERATION_STRUCTURE_SERIALIZATION_SIZE_KHR: u32 = 1_000_150_001;
pub const VK_QUERY_TYPE_ACCELERATION_STRUCTURE_SIZE_KHR: u32 = 1_000_386_001;
pub const VK_QUERY_RESULT_64_BIT: VkFlags = 0x0000_0001;
pub const VK_QUERY_RESULT_WAIT_BIT: VkFlags = 0x0000_0002;

pub const VK_PIPELINE_STAGE_2_NONE: VkFlags64 = 0;
pub const VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT: VkFlags64 = 0x0000_0001;
pub const VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT: VkFlags64 = 0x0000_0800;
pub const VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT: VkFlags64 = 0x0000_1000;
pub const VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT: VkFlags64 = 0x0000_2000;
pub const VK_PIPELINE_STAGE_2_HOST_BIT: VkFlags64 = 0x0000_4000;
pub const VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT: VkFlags64 = 0x0000_8000;
pub const VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT: VkFlags64 = 0x0001_0000;
pub const VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR: VkFlags64 = 0x0200_0000;
pub const VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_COPY_BIT_KHR: VkFlags64 = 0x1000_0000;
pub const VK_PIPELINE_STAGE_2_COPY_BIT: VkFlags64 = 0x1_0000_0000;
pub const VK_PIPELINE_STAGE_2_BLIT_BIT: VkFlags64 = 0x4_0000_0000;
pub const VK_PIPELINE_STAGE_2_CLEAR_BIT: VkFlags64 = 1 << 35;
pub const VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT: VkFlags64 = 0x0000_0400;
pub const VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT: VkFlags64 = 0x0000_0080;
pub const VK_ACCESS_2_COLOR_ATTACHMENT_READ_BIT: VkFlags64 = 0x0000_0080;
pub const VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT: VkFlags64 = 0x0000_0100;

pub const VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO: VkStructureType = 19;
pub const VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO: VkStructureType = 20;
pub const VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO: VkStructureType = 22;
pub const VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO: VkStructureType = 23;
pub const VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO: VkStructureType = 24;
pub const VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO: VkStructureType = 26;
pub const VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO: VkStructureType = 27;
pub const VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO: VkStructureType = 28;
pub const VK_STRUCTURE_TYPE_RENDERING_INFO: VkStructureType = 1_000_044_000;
pub const VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO: VkStructureType = 1_000_044_001;
pub const VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO: VkStructureType = 1_000_044_002;

pub const VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP: u32 = 4;
pub const VK_POLYGON_MODE_FILL: u32 = 0;
pub const VK_CULL_MODE_NONE: VkFlags = 0;
pub const VK_FRONT_FACE_COUNTER_CLOCKWISE: u32 = 0;
pub const VK_BLEND_FACTOR_ONE: u32 = 1;
pub const VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA: u32 = 7;
pub const VK_BLEND_OP_ADD: u32 = 0;
pub const VK_COLOR_COMPONENT_RGBA: VkFlags = 0xf;
pub const VK_DYNAMIC_STATE_VIEWPORT: u32 = 0;
pub const VK_DYNAMIC_STATE_SCISSOR: u32 = 1;
pub const VK_ATTACHMENT_LOAD_OP_LOAD: u32 = 0;
pub const VK_ATTACHMENT_LOAD_OP_CLEAR: u32 = 1;
pub const VK_ATTACHMENT_LOAD_OP_DONT_CARE: u32 = 2;
pub const VK_ATTACHMENT_STORE_OP_STORE: u32 = 0;
pub const VK_RESOLVE_MODE_NONE: u32 = 0;

pub const VK_ACCESS_2_NONE: VkFlags64 = 0;
pub const VK_ACCESS_2_SHADER_READ_BIT: VkFlags64 = 0x0000_0020;
pub const VK_ACCESS_2_SHADER_WRITE_BIT: VkFlags64 = 0x0000_0040;
pub const VK_ACCESS_2_TRANSFER_READ_BIT: VkFlags64 = 0x0000_0800;
pub const VK_ACCESS_2_TRANSFER_WRITE_BIT: VkFlags64 = 0x0000_1000;
pub const VK_ACCESS_2_HOST_READ_BIT: VkFlags64 = 0x0000_2000;
pub const VK_ACCESS_2_HOST_WRITE_BIT: VkFlags64 = 0x0000_4000;
pub const VK_ACCESS_2_MEMORY_READ_BIT: VkFlags64 = 0x0000_8000;
pub const VK_ACCESS_2_MEMORY_WRITE_BIT: VkFlags64 = 0x0001_0000;
pub const VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR: VkFlags64 = 0x0020_0000;
pub const VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR: VkFlags64 = 0x0040_0000;
pub const VK_ACCESS_2_SHADER_SAMPLED_READ_BIT: VkFlags64 = 0x1_0000_0000;
pub const VK_ACCESS_2_SHADER_STORAGE_READ_BIT: VkFlags64 = 0x2_0000_0000;
pub const VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT: VkFlags64 = 0x4_0000_0000;


pub const VK_FORMAT_UNDEFINED: VkFormat = 0;
pub const VK_FORMAT_R4G4_UNORM_PACK8: VkFormat = 1;
pub const VK_FORMAT_R4G4B4A4_UNORM_PACK16: VkFormat = 2;
pub const VK_FORMAT_B4G4R4A4_UNORM_PACK16: VkFormat = 3;
pub const VK_FORMAT_A4R4G4B4_UNORM_PACK16: VkFormat = 1_000_340_000;
pub const VK_FORMAT_R5G6B5_UNORM_PACK16: VkFormat = 4;
pub const VK_FORMAT_B5G6R5_UNORM_PACK16: VkFormat = 5;
pub const VK_FORMAT_R5G5B5A1_UNORM_PACK16: VkFormat = 6;
pub const VK_FORMAT_B5G5R5A1_UNORM_PACK16: VkFormat = 7;
pub const VK_FORMAT_A1R5G5B5_UNORM_PACK16: VkFormat = 8;
pub const VK_FORMAT_R8_UNORM: VkFormat = 9;
pub const VK_FORMAT_A8_UNORM_KHR: VkFormat = 1_000_470_001;
pub const VK_FORMAT_R8_SNORM: VkFormat = 10;
pub const VK_FORMAT_R8_UINT: VkFormat = 13;
pub const VK_FORMAT_R8_SINT: VkFormat = 14;
pub const VK_FORMAT_R8_SRGB: VkFormat = 15;
pub const VK_FORMAT_R8G8_UNORM: VkFormat = 16;
pub const VK_FORMAT_R8G8_SNORM: VkFormat = 17;
pub const VK_FORMAT_R8G8_UINT: VkFormat = 20;
pub const VK_FORMAT_R8G8_SINT: VkFormat = 21;
pub const VK_FORMAT_R8G8B8A8_UNORM: VkFormat = 37;
pub const VK_FORMAT_R8G8B8A8_SNORM: VkFormat = 38;
pub const VK_FORMAT_R8G8B8A8_UINT: VkFormat = 41;
pub const VK_FORMAT_R8G8B8A8_SINT: VkFormat = 42;
pub const VK_FORMAT_R8G8B8A8_SRGB: VkFormat = 43;
pub const VK_FORMAT_B8G8R8A8_UNORM: VkFormat = 44;
pub const VK_FORMAT_B8G8R8A8_SRGB: VkFormat = 50;
pub const VK_FORMAT_A2R10G10B10_UNORM_PACK32: VkFormat = 58;
pub const VK_FORMAT_A2B10G10R10_UNORM_PACK32: VkFormat = 64;
pub const VK_FORMAT_A2B10G10R10_SNORM_PACK32: VkFormat = 65;
pub const VK_FORMAT_A2B10G10R10_UINT_PACK32: VkFormat = 68;
pub const VK_FORMAT_R16_UNORM: VkFormat = 70;
pub const VK_FORMAT_R16_SNORM: VkFormat = 71;
pub const VK_FORMAT_R16_UINT: VkFormat = 74;
pub const VK_FORMAT_R16_SINT: VkFormat = 75;
pub const VK_FORMAT_R16_SFLOAT: VkFormat = 76;
pub const VK_FORMAT_R16G16_UNORM: VkFormat = 77;
pub const VK_FORMAT_R16G16_SNORM: VkFormat = 78;
pub const VK_FORMAT_R16G16_UINT: VkFormat = 81;
pub const VK_FORMAT_R16G16_SINT: VkFormat = 82;
pub const VK_FORMAT_R16G16_SFLOAT: VkFormat = 83;
pub const VK_FORMAT_R16G16B16A16_UNORM: VkFormat = 91;
pub const VK_FORMAT_R16G16B16A16_SNORM: VkFormat = 92;
pub const VK_FORMAT_R16G16B16A16_UINT: VkFormat = 95;
pub const VK_FORMAT_R16G16B16A16_SINT: VkFormat = 96;
pub const VK_FORMAT_R16G16B16A16_SFLOAT: VkFormat = 97;
pub const VK_FORMAT_R32_UINT: VkFormat = 98;
pub const VK_FORMAT_R32_SINT: VkFormat = 99;
pub const VK_FORMAT_R32_SFLOAT: VkFormat = 100;
pub const VK_FORMAT_R32G32_UINT: VkFormat = 101;
pub const VK_FORMAT_R32G32_SINT: VkFormat = 102;
pub const VK_FORMAT_R32G32_SFLOAT: VkFormat = 103;
pub const VK_FORMAT_R32G32B32_UINT: VkFormat = 104;
pub const VK_FORMAT_R32G32B32_SINT: VkFormat = 105;
pub const VK_FORMAT_R32G32B32_SFLOAT: VkFormat = 106;
pub const VK_FORMAT_R32G32B32A32_UINT: VkFormat = 107;
pub const VK_FORMAT_R32G32B32A32_SINT: VkFormat = 108;
pub const VK_FORMAT_R32G32B32A32_SFLOAT: VkFormat = 109;
pub const VK_FORMAT_B10G11R11_UFLOAT_PACK32: VkFormat = 122;
pub const VK_FORMAT_E5B9G9R9_UFLOAT_PACK32: VkFormat = 123;
pub const VK_FORMAT_D16_UNORM: VkFormat = 124;
pub const VK_FORMAT_X8_D24_UNORM_PACK32: VkFormat = 125;
pub const VK_FORMAT_D32_SFLOAT: VkFormat = 126;
pub const VK_FORMAT_S8_UINT: VkFormat = 127;
pub const VK_FORMAT_D16_UNORM_S8_UINT: VkFormat = 128;
pub const VK_FORMAT_D24_UNORM_S8_UINT: VkFormat = 129;
pub const VK_FORMAT_D32_SFLOAT_S8_UINT: VkFormat = 130;
pub const VK_FORMAT_BC1_RGB_UNORM_BLOCK: VkFormat = 131;
pub const VK_FORMAT_BC1_RGB_SRGB_BLOCK: VkFormat = 132;
pub const VK_FORMAT_BC1_RGBA_UNORM_BLOCK: VkFormat = 133;
pub const VK_FORMAT_BC1_RGBA_SRGB_BLOCK: VkFormat = 134;
pub const VK_FORMAT_BC2_UNORM_BLOCK: VkFormat = 135;
pub const VK_FORMAT_BC2_SRGB_BLOCK: VkFormat = 136;
pub const VK_FORMAT_BC3_UNORM_BLOCK: VkFormat = 137;
pub const VK_FORMAT_BC3_SRGB_BLOCK: VkFormat = 138;
pub const VK_FORMAT_BC4_UNORM_BLOCK: VkFormat = 139;
pub const VK_FORMAT_BC4_SNORM_BLOCK: VkFormat = 140;
pub const VK_FORMAT_BC5_UNORM_BLOCK: VkFormat = 141;
pub const VK_FORMAT_BC5_SNORM_BLOCK: VkFormat = 142;
pub const VK_FORMAT_BC6H_UFLOAT_BLOCK: VkFormat = 143;
pub const VK_FORMAT_BC6H_SFLOAT_BLOCK: VkFormat = 144;
pub const VK_FORMAT_BC7_UNORM_BLOCK: VkFormat = 145;
pub const VK_FORMAT_BC7_SRGB_BLOCK: VkFormat = 146;


#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkExtent2D {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkExtent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkOffset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkComponentMapping {
    pub r: u32,
    pub g: u32,
    pub b: u32,
    pub a: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkImageSubresourceRange {
    pub aspectMask: VkFlags,
    pub baseMipLevel: u32,
    pub levelCount: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkImageSubresourceLayers {
    pub aspectMask: VkFlags,
    pub mipLevel: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
pub struct VkApplicationInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub pApplicationName: *const c_char,
    pub applicationVersion: u32,
    pub pEngineName: *const c_char,
    pub engineVersion: u32,
    pub apiVersion: u32,
}

#[repr(C)]
pub struct VkInstanceCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub pApplicationInfo: *const VkApplicationInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkExtensionProperties {
    pub extensionName: [c_char; 256],
    pub specVersion: u32,
}

impl Default for VkExtensionProperties {
    fn default() -> Self {
        Self {
            extensionName: [0; 256],
            specVersion: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceProperties {
    pub apiVersion: u32,
    pub driverVersion: u32,
    pub vendorID: u32,
    pub deviceID: u32,
    pub deviceType: u32,
    pub deviceName: [u8; 256],
    pub pipelineCacheUUID: [u8; 16],
    pub limitsAndSparse: [u64; 66],
}

const _: () = assert!(size_of::<VkPhysicalDeviceProperties>() == 824);

#[repr(C)]
pub struct VkPhysicalDeviceProperties2 {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub properties: VkPhysicalDeviceProperties,
}

const _: () = assert!(size_of::<VkPhysicalDeviceProperties2>() == 840);

#[repr(C)]
pub struct VkPhysicalDevicePCIBusInfoPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub pciDomain: u32,
    pub pciBus: u32,
    pub pciDevice: u32,
    pub pciFunction: u32,
}

const _: () = assert!(size_of::<VkPhysicalDevicePCIBusInfoPropertiesEXT>() == 32);

pub const VK_DRIVER_ID_MESA_RADV: u32 = 3;
pub const VK_DRIVER_ID_NVIDIA_PROPRIETARY: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkPhysicalDeviceFeatures {
    pub robustBufferAccess: VkBool32,
    pub fullDrawIndexUint32: VkBool32,
    pub imageCubeArray: VkBool32,
    pub independentBlend: VkBool32,
    pub geometryShader: VkBool32,
    pub tessellationShader: VkBool32,
    pub sampleRateShading: VkBool32,
    pub dualSrcBlend: VkBool32,
    pub logicOp: VkBool32,
    pub multiDrawIndirect: VkBool32,
    pub drawIndirectFirstInstance: VkBool32,
    pub depthClamp: VkBool32,
    pub depthBiasClamp: VkBool32,
    pub fillModeNonSolid: VkBool32,
    pub depthBounds: VkBool32,
    pub wideLines: VkBool32,
    pub largePoints: VkBool32,
    pub alphaToOne: VkBool32,
    pub multiViewport: VkBool32,
    pub samplerAnisotropy: VkBool32,
    pub textureCompressionETC2: VkBool32,
    pub textureCompressionASTC_LDR: VkBool32,
    pub textureCompressionBC: VkBool32,
    pub occlusionQueryPrecise: VkBool32,
    pub pipelineStatisticsQuery: VkBool32,
    pub vertexPipelineStoresAndAtomics: VkBool32,
    pub fragmentStoresAndAtomics: VkBool32,
    pub shaderTessellationAndGeometryPointSize: VkBool32,
    pub shaderImageGatherExtended: VkBool32,
    pub shaderStorageImageExtendedFormats: VkBool32,
    pub shaderStorageImageMultisample: VkBool32,
    pub shaderStorageImageReadWithoutFormat: VkBool32,
    pub shaderStorageImageWriteWithoutFormat: VkBool32,
    pub shaderUniformBufferArrayDynamicIndexing: VkBool32,
    pub shaderSampledImageArrayDynamicIndexing: VkBool32,
    pub shaderStorageBufferArrayDynamicIndexing: VkBool32,
    pub shaderStorageImageArrayDynamicIndexing: VkBool32,
    pub shaderClipDistance: VkBool32,
    pub shaderCullDistance: VkBool32,
    pub shaderFloat64: VkBool32,
    pub shaderInt64: VkBool32,
    pub shaderInt16: VkBool32,
    pub shaderResourceResidency: VkBool32,
    pub shaderResourceMinLod: VkBool32,
    pub sparseBinding: VkBool32,
    pub sparseResidencyBuffer: VkBool32,
    pub sparseResidencyImage2D: VkBool32,
    pub sparseResidencyImage3D: VkBool32,
    pub sparseResidency2Samples: VkBool32,
    pub sparseResidency4Samples: VkBool32,
    pub sparseResidency8Samples: VkBool32,
    pub sparseResidency16Samples: VkBool32,
    pub sparseResidencyAliased: VkBool32,
    pub variableMultisampleRate: VkBool32,
    pub inheritedQueries: VkBool32,
}

const _: () = assert!(size_of::<VkPhysicalDeviceFeatures>() == 220);

#[repr(C)]
pub struct VkPhysicalDeviceFeatures2 {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub features: VkPhysicalDeviceFeatures,
}

const _: () = assert!(size_of::<VkPhysicalDeviceFeatures2>() == 240);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceVulkan11Features {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub storageBuffer16BitAccess: VkBool32,
    pub uniformAndStorageBuffer16BitAccess: VkBool32,
    pub storagePushConstant16: VkBool32,
    pub storageInputOutput16: VkBool32,
    pub multiview: VkBool32,
    pub multiviewGeometryShader: VkBool32,
    pub multiviewTessellationShader: VkBool32,
    pub variablePointersStorageBuffer: VkBool32,
    pub variablePointers: VkBool32,
    pub protectedMemory: VkBool32,
    pub samplerYcbcrConversion: VkBool32,
    pub shaderDrawParameters: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceVulkan12Features {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub samplerMirrorClampToEdge: VkBool32,
    pub drawIndirectCount: VkBool32,
    pub storageBuffer8BitAccess: VkBool32,
    pub uniformAndStorageBuffer8BitAccess: VkBool32,
    pub storagePushConstant8: VkBool32,
    pub shaderBufferInt64Atomics: VkBool32,
    pub shaderSharedInt64Atomics: VkBool32,
    pub shaderFloat16: VkBool32,
    pub shaderInt8: VkBool32,
    pub descriptorIndexing: VkBool32,
    pub shaderInputAttachmentArrayDynamicIndexing: VkBool32,
    pub shaderUniformTexelBufferArrayDynamicIndexing: VkBool32,
    pub shaderStorageTexelBufferArrayDynamicIndexing: VkBool32,
    pub shaderUniformBufferArrayNonUniformIndexing: VkBool32,
    pub shaderSampledImageArrayNonUniformIndexing: VkBool32,
    pub shaderStorageBufferArrayNonUniformIndexing: VkBool32,
    pub shaderStorageImageArrayNonUniformIndexing: VkBool32,
    pub shaderInputAttachmentArrayNonUniformIndexing: VkBool32,
    pub shaderUniformTexelBufferArrayNonUniformIndexing: VkBool32,
    pub shaderStorageTexelBufferArrayNonUniformIndexing: VkBool32,
    pub descriptorBindingUniformBufferUpdateAfterBind: VkBool32,
    pub descriptorBindingSampledImageUpdateAfterBind: VkBool32,
    pub descriptorBindingStorageImageUpdateAfterBind: VkBool32,
    pub descriptorBindingStorageBufferUpdateAfterBind: VkBool32,
    pub descriptorBindingUniformTexelBufferUpdateAfterBind: VkBool32,
    pub descriptorBindingStorageTexelBufferUpdateAfterBind: VkBool32,
    pub descriptorBindingUpdateUnusedWhilePending: VkBool32,
    pub descriptorBindingPartiallyBound: VkBool32,
    pub descriptorBindingVariableDescriptorCount: VkBool32,
    pub runtimeDescriptorArray: VkBool32,
    pub samplerFilterMinmax: VkBool32,
    pub scalarBlockLayout: VkBool32,
    pub imagelessFramebuffer: VkBool32,
    pub uniformBufferStandardLayout: VkBool32,
    pub shaderSubgroupExtendedTypes: VkBool32,
    pub separateDepthStencilLayouts: VkBool32,
    pub hostQueryReset: VkBool32,
    pub timelineSemaphore: VkBool32,
    pub bufferDeviceAddress: VkBool32,
    pub bufferDeviceAddressCaptureReplay: VkBool32,
    pub bufferDeviceAddressMultiDevice: VkBool32,
    pub vulkanMemoryModel: VkBool32,
    pub vulkanMemoryModelDeviceScope: VkBool32,
    pub vulkanMemoryModelAvailabilityVisibilityChains: VkBool32,
    pub shaderOutputViewportIndex: VkBool32,
    pub shaderOutputLayer: VkBool32,
    pub subgroupBroadcastDynamicId: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceVulkan13Features {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub robustImageAccess: VkBool32,
    pub inlineUniformBlock: VkBool32,
    pub descriptorBindingInlineUniformBlockUpdateAfterBind: VkBool32,
    pub pipelineCreationCacheControl: VkBool32,
    pub privateData: VkBool32,
    pub shaderDemoteToHelperInvocation: VkBool32,
    pub shaderTerminateInvocation: VkBool32,
    pub subgroupSizeControl: VkBool32,
    pub computeFullSubgroups: VkBool32,
    pub synchronization2: VkBool32,
    pub textureCompressionASTC_HDR: VkBool32,
    pub shaderZeroInitializeWorkgroupMemory: VkBool32,
    pub dynamicRendering: VkBool32,
    pub shaderIntegerDotProduct: VkBool32,
    pub maintenance4: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceDescriptorBufferFeaturesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub descriptorBuffer: VkBool32,
    pub descriptorBufferCaptureReplay: VkBool32,
    pub descriptorBufferImageLayoutIgnored: VkBool32,
    pub descriptorBufferPushDescriptors: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceDescriptorBufferPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub combinedImageSamplerDescriptorSingleArray: VkBool32,
    pub bufferlessPushDescriptors: VkBool32,
    pub allowSamplerImageViewPostSubmitCreation: VkBool32,
    pub descriptorBufferOffsetAlignment: VkDeviceSize,
    pub maxDescriptorBufferBindings: u32,
    pub maxResourceDescriptorBufferBindings: u32,
    pub maxSamplerDescriptorBufferBindings: u32,
    pub maxEmbeddedImmutableSamplerBindings: u32,
    pub maxEmbeddedImmutableSamplers: u32,
    pub bufferCaptureReplayDescriptorDataSize: usize,
    pub imageCaptureReplayDescriptorDataSize: usize,
    pub imageViewCaptureReplayDescriptorDataSize: usize,
    pub samplerCaptureReplayDescriptorDataSize: usize,
    pub accelerationStructureCaptureReplayDescriptorDataSize: usize,
    pub samplerDescriptorSize: usize,
    pub combinedImageSamplerDescriptorSize: usize,
    pub sampledImageDescriptorSize: usize,
    pub storageImageDescriptorSize: usize,
    pub uniformTexelBufferDescriptorSize: usize,
    pub robustUniformTexelBufferDescriptorSize: usize,
    pub storageTexelBufferDescriptorSize: usize,
    pub robustStorageTexelBufferDescriptorSize: usize,
    pub uniformBufferDescriptorSize: usize,
    pub robustUniformBufferDescriptorSize: usize,
    pub storageBufferDescriptorSize: usize,
    pub robustStorageBufferDescriptorSize: usize,
    pub inputAttachmentDescriptorSize: usize,
    pub accelerationStructureDescriptorSize: usize,
    pub maxSamplerDescriptorBufferRange: VkDeviceSize,
    pub maxResourceDescriptorBufferRange: VkDeviceSize,
    pub samplerDescriptorBufferAddressSpaceSize: VkDeviceSize,
    pub resourceDescriptorBufferAddressSpaceSize: VkDeviceSize,
    pub descriptorBufferAddressSpaceSize: VkDeviceSize,
}

const _: () = assert!(size_of::<VkPhysicalDeviceDescriptorBufferPropertiesEXT>() == 256);

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VkPhysicalDeviceSubgroupSizeControlProperties {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub minSubgroupSize: u32,
    pub maxSubgroupSize: u32,
    pub maxComputeWorkgroupSubgroups: u32,
    pub requiredSubgroupSizeStages: VkFlags,
}

const _: () = assert!(size_of::<VkPhysicalDeviceSubgroupSizeControlProperties>() == 32);

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VkPhysicalDeviceDescriptorIndexingProperties {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub maxUpdateAfterBindDescriptorsInAllPools: u32,
    pub shaderUniformBufferArrayNonUniformIndexingNative: VkBool32,
    pub shaderSampledImageArrayNonUniformIndexingNative: VkBool32,
    pub shaderStorageBufferArrayNonUniformIndexingNative: VkBool32,
    pub shaderStorageImageArrayNonUniformIndexingNative: VkBool32,
    pub shaderInputAttachmentArrayNonUniformIndexingNative: VkBool32,
    pub robustBufferAccessUpdateAfterBind: VkBool32,
    pub quadDivergentImplicitLod: VkBool32,
    pub maxPerStageDescriptorUpdateAfterBindSamplers: u32,
    pub maxPerStageDescriptorUpdateAfterBindUniformBuffers: u32,
    pub maxPerStageDescriptorUpdateAfterBindStorageBuffers: u32,
    pub maxPerStageDescriptorUpdateAfterBindSampledImages: u32,
    pub maxPerStageDescriptorUpdateAfterBindStorageImages: u32,
    pub maxPerStageDescriptorUpdateAfterBindInputAttachments: u32,
    pub maxPerStageUpdateAfterBindResources: u32,
    pub maxDescriptorSetUpdateAfterBindSamplers: u32,
    pub maxDescriptorSetUpdateAfterBindUniformBuffers: u32,
    pub maxDescriptorSetUpdateAfterBindUniformBuffersDynamic: u32,
    pub maxDescriptorSetUpdateAfterBindStorageBuffers: u32,
    pub maxDescriptorSetUpdateAfterBindStorageBuffersDynamic: u32,
    pub maxDescriptorSetUpdateAfterBindSampledImages: u32,
    pub maxDescriptorSetUpdateAfterBindStorageImages: u32,
    pub maxDescriptorSetUpdateAfterBindInputAttachments: u32,
}

const _: () = assert!(size_of::<VkPhysicalDeviceDescriptorIndexingProperties>() == 112);

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VkPhysicalDeviceMemoryPriorityFeaturesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub memoryPriority: VkBool32,
}

const _: () = assert!(size_of::<VkPhysicalDeviceMemoryPriorityFeaturesEXT>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceExtendedDynamicState3FeaturesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub extendedDynamicState3TessellationDomainOrigin: VkBool32,
    pub extendedDynamicState3DepthClampEnable: VkBool32,
    pub extendedDynamicState3PolygonMode: VkBool32,
    pub extendedDynamicState3RasterizationSamples: VkBool32,
    pub extendedDynamicState3SampleMask: VkBool32,
    pub extendedDynamicState3AlphaToCoverageEnable: VkBool32,
    pub extendedDynamicState3AlphaToOneEnable: VkBool32,
    pub extendedDynamicState3LogicOpEnable: VkBool32,
    pub extendedDynamicState3ColorBlendEnable: VkBool32,
    pub extendedDynamicState3ColorBlendEquation: VkBool32,
    pub extendedDynamicState3ColorWriteMask: VkBool32,
    pub extendedDynamicState3RasterizationStream: VkBool32,
    pub extendedDynamicState3ConservativeRasterizationMode: VkBool32,
    pub extendedDynamicState3ExtraPrimitiveOverestimationSize: VkBool32,
    pub extendedDynamicState3DepthClipEnable: VkBool32,
    pub extendedDynamicState3SampleLocationsEnable: VkBool32,
    pub extendedDynamicState3ColorBlendAdvanced: VkBool32,
    pub extendedDynamicState3ProvokingVertexMode: VkBool32,
    pub extendedDynamicState3LineRasterizationMode: VkBool32,
    pub extendedDynamicState3LineStippleEnable: VkBool32,
    pub extendedDynamicState3DepthClipNegativeOneToOne: VkBool32,
    pub extendedDynamicState3ViewportWScalingEnable: VkBool32,
    pub extendedDynamicState3ViewportSwizzle: VkBool32,
    pub extendedDynamicState3CoverageToColorEnable: VkBool32,
    pub extendedDynamicState3CoverageToColorLocation: VkBool32,
    pub extendedDynamicState3CoverageModulationMode: VkBool32,
    pub extendedDynamicState3CoverageModulationTableEnable: VkBool32,
    pub extendedDynamicState3CoverageModulationTable: VkBool32,
    pub extendedDynamicState3CoverageReductionMode: VkBool32,
    pub extendedDynamicState3RepresentativeFragmentTestEnable: VkBool32,
    pub extendedDynamicState3ShadingRateImageEnable: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceShaderObjectFeaturesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub shaderObject: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMeshShaderFeaturesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub taskShader: VkBool32,
    pub meshShader: VkBool32,
    pub multiviewMeshShader: VkBool32,
    pub primitiveFragmentShadingRateMeshShader: VkBool32,
    pub meshShaderQueries: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceFloatControlsProperties {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub denormBehaviorIndependence: u32,
    pub roundingModeIndependence: u32,
    pub shaderSignedZeroInfNanPreserveFloat16: VkBool32,
    pub shaderSignedZeroInfNanPreserveFloat32: VkBool32,
    pub shaderSignedZeroInfNanPreserveFloat64: VkBool32,
    pub shaderDenormPreserveFloat16: VkBool32,
    pub shaderDenormPreserveFloat32: VkBool32,
    pub shaderDenormPreserveFloat64: VkBool32,
    pub shaderDenormFlushToZeroFloat16: VkBool32,
    pub shaderDenormFlushToZeroFloat32: VkBool32,
    pub shaderDenormFlushToZeroFloat64: VkBool32,
    pub shaderRoundingModeRTEFloat16: VkBool32,
    pub shaderRoundingModeRTEFloat32: VkBool32,
    pub shaderRoundingModeRTEFloat64: VkBool32,
    pub shaderRoundingModeRTZFloat16: VkBool32,
    pub shaderRoundingModeRTZFloat32: VkBool32,
    pub shaderRoundingModeRTZFloat64: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMeshShaderPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub maxTaskWorkGroupTotalCount: u32,
    pub maxTaskWorkGroupCount: [u32; 3],
    pub maxTaskWorkGroupInvocations: u32,
    pub maxTaskWorkGroupSize: [u32; 3],
    pub maxTaskPayloadSize: u32,
    pub maxTaskSharedMemorySize: u32,
    pub maxTaskPayloadAndSharedMemorySize: u32,
    pub maxMeshWorkGroupTotalCount: u32,
    pub maxMeshWorkGroupCount: [u32; 3],
    pub maxMeshWorkGroupInvocations: u32,
    pub maxMeshWorkGroupSize: [u32; 3],
    pub maxMeshSharedMemorySize: u32,
    pub maxMeshPayloadAndSharedMemorySize: u32,
    pub maxMeshOutputMemorySize: u32,
    pub maxMeshPayloadAndOutputMemorySize: u32,
    pub maxMeshOutputComponents: u32,
    pub maxMeshOutputVertices: u32,
    pub maxMeshOutputPrimitives: u32,
    pub maxMeshOutputLayers: u32,
    pub maxMeshMultiviewViewCount: u32,
    pub meshOutputPerVertexGranularity: u32,
    pub meshOutputPerPrimitiveGranularity: u32,
    pub maxPreferredTaskWorkGroupInvocations: u32,
    pub maxPreferredMeshWorkGroupInvocations: u32,
    pub prefersLocalInvocationVertexOutput: VkBool32,
    pub prefersLocalInvocationPrimitiveOutput: VkBool32,
    pub prefersCompactVertexOutput: VkBool32,
    pub prefersCompactPrimitiveOutput: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceOneFeature {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub enabled: VkBool32,
    pub second: VkBool32,
}

pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEVICE_ADDRESS_COMMANDS_FEATURES_KHR: VkStructureType =
    1_000_318_006;
pub const VK_STRUCTURE_TYPE_PRESENT_ID_KHR: VkStructureType = 1_000_294_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_ID_FEATURES_KHR: VkStructureType = 1_000_294_001;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_WAIT_FEATURES_KHR: VkStructureType = 1_000_248_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_8_FEATURES_KHR: VkStructureType = 1_000_574_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_CLOCK_FEATURES_KHR: VkStructureType =
    1_000_181_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_MODULE_IDENTIFIER_FEATURES_EXT:
    VkStructureType = 1_000_462_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT: VkStructureType =
    1_000_320_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADER_BARYCENTRIC_FEATURES_KHR:
    VkStructureType = 1_000_203_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COMPUTE_SHADER_DERIVATIVES_FEATURES_KHR: VkStructureType = 1_000_201_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COOPERATIVE_MATRIX_FEATURES_KHR: VkStructureType = 1_000_506_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_MIXED_FLOAT_DOT_PRODUCT_FEATURES_VALVE: VkStructureType =
    1_000_673_000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkPhysicalDeviceShaderMixedFloatDotProductFeaturesVALVE {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub shaderMixedFloatDotProductFloat16AccFloat32: VkBool32,
    pub shaderMixedFloatDotProductFloat16AccFloat16: VkBool32,
    pub shaderMixedFloatDotProductBFloat16Acc: VkBool32,
    pub shaderMixedFloatDotProductFloat8AccFloat32: VkBool32,
}

pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_FLOAT8_FEATURES_EXT: VkStructureType = 1_000_567_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_UNIFIED_IMAGE_LAYOUTS_FEATURES_KHR: VkStructureType =
    1_000_527_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT: VkStructureType = 1_000_391_000;
pub const VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT: VkStructureType = 1_000_391_001;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_ALIGNMENT_CONTROL_FEATURES_MESA: VkStructureType =
    1_000_575_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_ALIGNMENT_CONTROL_PROPERTIES_MESA: VkStructureType =
    1_000_575_001;
pub const VK_STRUCTURE_TYPE_IMAGE_ALIGNMENT_CONTROL_CREATE_INFO_MESA: VkStructureType =
    1_000_575_002;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceImageAlignmentControlPropertiesMESA {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub supportedImageAlignmentMask: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageAlignmentControlCreateInfoMESA {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub maximumRequestedAlignment: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMaintenance5FeaturesKHR {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub maintenance5: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryType {
    pub propertyFlags: VkFlags,
    pub heapIndex: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryHeap {
    pub size: VkDeviceSize,
    pub flags: VkFlags,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkConformanceVersion {
    pub major: u8,
    pub minor: u8,
    pub subminor: u8,
    pub patch: u8,
}

#[repr(C)]
pub struct VkPhysicalDeviceDriverProperties {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub driverID: u32,
    pub driverName: [c_char; 256],
    pub driverInfo: [c_char; 256],
    pub conformanceVersion: VkConformanceVersion,
}

const _: () = assert!(size_of::<VkPhysicalDeviceDriverProperties>() == 536);

#[repr(C)]
pub struct VkPhysicalDeviceDrmPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub hasPrimary: VkBool32,
    pub hasRender: VkBool32,
    pub primaryMajor: i64,
    pub primaryMinor: i64,
    pub renderMajor: i64,
    pub renderMinor: i64,
}

const _: () = assert!(size_of::<VkPhysicalDeviceDrmPropertiesEXT>() == 56);

pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_4_PROPERTIES: VkStructureType = 1_000_413_001;

#[repr(C)]
pub struct VkPhysicalDeviceMaintenance4Properties {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub maxBufferSize: VkDeviceSize,
}

const _: () = assert!(size_of::<VkPhysicalDeviceMaintenance4Properties>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceMemoryProperties {
    pub memoryTypeCount: u32,
    pub memoryTypes: [VkMemoryType; 32],
    pub memoryHeapCount: u32,
    pub memoryHeaps: [VkMemoryHeap; 16],
}

const _: () = assert!(size_of::<VkPhysicalDeviceMemoryProperties>() == 520);

pub const VK_STRUCTURE_TYPE_DEBUG_UTILS_OBJECT_TAG_INFO_EXT: VkStructureType = 1_000_128_001;
pub const VK_OBJECT_TYPE_DEVICE: u32 = 3;
pub const VK_OBJECT_TYPE_COMMAND_BUFFER: u32 = 6;
pub const VK_OBJECT_TYPE_DEVICE_MEMORY: u32 = 8;
pub const VK_UM_TAG_RADV: u64 = 0x7261_6476_756d_0001;
pub const VK_UM_WAIT_TAG_RADV: u64 = 0x7261_6476_756d_0003;
pub const VK_UM_TIMESTAMP_TAG_RADV: u64 = 0x7261_6476_756d_0005;
pub const VK_UM_IDENTITY_HEAP_SIZE_RADV: u64 = 1 << 47;
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VkUnifiedMemoryFactsPENGVIN {
    pub abiVersion: u32,
    pub gfxVersion: u32,
    pub identityStart: u64,
    pub identityEnd: u64,
    /// The scalar-load shadow's bit (`1 << 46` on RDNA2 and RDNA3), 0 when there is none.
    pub smemShadowBit: u64,
    pub drmFd: i32,
    pub rectList: u32,
    pub memoryWait: VkBool32,
    pub timestamp: VkBool32,
    pub nativeMixF16: VkBool32,
    pub bvh64: VkBool32,
    pub givePages: VkBool32,
    pub lowHalfStructures: VkBool32,
}

const _: () = assert!(size_of::<VkUnifiedMemoryFactsPENGVIN>() == 64);

pub const VK_UNIFIED_MEMORY_ABI_VERSION_PENGVIN: u32 = 3;

/// The title's `PA_SC_AA_MASK` for the draws that follow: bits `16 * pixel ..` are the samples kept for the pixel at
/// `(x & 1) + 2 * (y & 1)` of each 2x2 quad (patches/mesa.patch, `radv_um.h`).
pub type PFN_vkCmdSetQuadMaskPENGVIN = unsafe extern "system" fn(VkCommandBuffer, u64);

pub type PFN_vkGetUnifiedMemoryFactsPENGVIN =
    unsafe extern "system" fn(VkDevice, *mut VkUnifiedMemoryFactsPENGVIN) -> VkResult;

#[derive(Clone, Copy, Debug)]
pub enum UnifiedMemoryFacts {
    NoCall,
    Facts(VkUnifiedMemoryFactsPENGVIN),
    OtherAbi { driver: u32 },
}

pub fn unified_memory_facts(get_device_proc_addr: PFN_vkGetDeviceProcAddr, device: VkDevice) -> UnifiedMemoryFacts {
    let Some(get) = (unsafe { get_device_proc_addr(device, c"vkGetUnifiedMemoryFactsPENGVIN".as_ptr()) }) else {
        return UnifiedMemoryFacts::NoCall;
    };
    let get: PFN_vkGetUnifiedMemoryFactsPENGVIN = unsafe { std::mem::transmute(get) };
    let mut facts = VkUnifiedMemoryFactsPENGVIN::default();
    if unsafe { get(device, &mut facts) } != VK_SUCCESS {
        return UnifiedMemoryFacts::NoCall;
    }
    if facts.abiVersion != VK_UNIFIED_MEMORY_ABI_VERSION_PENGVIN {
        return UnifiedMemoryFacts::OtherAbi { driver: facts.abiVersion };
    }
    UnifiedMemoryFacts::Facts(facts)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VkUnifiedMemoryBindPENGVIN {
    pub address: u64,
    pub size: u64,
    pub pool: u64,
    pub offset: u64,
    pub flags: u32,
    pub _pad: u32,
}

pub const VK_UNIFIED_MEMORY_BIND_NO_SHADOW_BIT_PENGVIN: u32 = 0x1;
pub const VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN: u32 = 0x2;
pub const VK_UNIFIED_MEMORY_EFFECT_NOW_PENGVIN: u32 = 0;
/// The page tables change in the next submit (`AMDGPU_VM_DELAY_UPDATE`).
pub const VK_UNIFIED_MEMORY_EFFECT_NEXT_SUBMIT_PENGVIN: u32 = 1;

pub type PFN_vkBindUnifiedMemoryPENGVIN = unsafe extern "system" fn(
    VkDevice,
    u32,
    *const VkUnifiedMemoryBindPENGVIN,
    u32,
    *mut u32,
) -> VkResult;

pub fn unified_memory_bind(
    get_device_proc_addr: PFN_vkGetDeviceProcAddr,
    device: VkDevice,
) -> Option<PFN_vkBindUnifiedMemoryPENGVIN> {
    if !matches!(unified_memory_facts(get_device_proc_addr, device), UnifiedMemoryFacts::Facts(_)) {
        return None;
    }
    let bind = unsafe { get_device_proc_addr(device, c"vkBindUnifiedMemoryPENGVIN".as_ptr()) }?;
    Some(unsafe { std::mem::transmute::<PFN_vkVoidFunction, PFN_vkBindUnifiedMemoryPENGVIN>(bind) })
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VkUnifiedMemoryPagePENGVIN {
    pub mapOffset: u64,
    pub size: u64,
    pub present: u32,
    pub bound: u32,
}

pub type PFN_vkMakeUnifiedMemoryPagesPENGVIN =
    unsafe extern "system" fn(VkDevice, u64, u64, VkBool32, *mut u64) -> VkResult;
pub type PFN_vkGetUnifiedMemoryPagesPENGVIN =
    unsafe extern "system" fn(VkDevice, u64, u32, u32, *mut VkUnifiedMemoryPagePENGVIN) -> VkResult;
pub type PFN_vkFreeUnifiedMemoryPagesPENGVIN = unsafe extern "system" fn(VkDevice, u64, *mut u32) -> VkResult;

#[derive(Clone, Copy)]
pub struct UnifiedMemoryPages {
    pub drm_fd: i32,
    pub make: PFN_vkMakeUnifiedMemoryPagesPENGVIN,
    pub get: PFN_vkGetUnifiedMemoryPagesPENGVIN,
    pub free: PFN_vkFreeUnifiedMemoryPagesPENGVIN,
}

pub fn unified_memory_pages(get_device_proc_addr: PFN_vkGetDeviceProcAddr, device: VkDevice) -> Option<UnifiedMemoryPages> {
    let UnifiedMemoryFacts::Facts(facts) = unified_memory_facts(get_device_proc_addr, device) else {
        return None;
    };
    let make = unsafe { get_device_proc_addr(device, c"vkMakeUnifiedMemoryPagesPENGVIN".as_ptr()) }?;
    let get = unsafe { get_device_proc_addr(device, c"vkGetUnifiedMemoryPagesPENGVIN".as_ptr()) }?;
    let free = unsafe { get_device_proc_addr(device, c"vkFreeUnifiedMemoryPagesPENGVIN".as_ptr()) }?;
    Some(UnifiedMemoryPages {
        drm_fd: facts.drmFd,
        make: unsafe { std::mem::transmute::<PFN_vkVoidFunction, PFN_vkMakeUnifiedMemoryPagesPENGVIN>(make) },
        get: unsafe { std::mem::transmute::<PFN_vkVoidFunction, PFN_vkGetUnifiedMemoryPagesPENGVIN>(get) },
        free: unsafe { std::mem::transmute::<PFN_vkVoidFunction, PFN_vkFreeUnifiedMemoryPagesPENGVIN>(free) },
    })
}

#[repr(C)]
pub struct VkMemoryGetFdInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub memory: VkDeviceMemory,
    pub handleType: VkFlags,
}

pub const VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR: VkStructureType = 1_000_074_002;
pub const VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT: VkFlags = 0x0000_0200;
pub type PFN_vkGetMemoryFdKHR = unsafe extern "system" fn(VkDevice, *const VkMemoryGetFdInfoKHR, *mut i32) -> VkResult;

#[repr(C)]
pub struct VkUmWaitTagRADV {
    pub address: u64,
    pub reference: u64,
    pub mask: u64,
    pub compareOp: u32,
    pub wide: u32,
}

#[repr(C)]
pub struct VkUmTimestampTagRADV {
    pub address: u64,
}

#[repr(C)]
pub struct VkDebugUtilsObjectTagInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub objectType: u32,
    pub objectHandle: u64,
    pub tagName: u64,
    pub tagSize: usize,
    pub pTag: *const c_void,
}

#[repr(C)]
pub struct VkUmTagRADV {
    pub offset: u64,
    pub size: u64,
    pub pAddress: *mut c_void,
    pub aliasSize: VkDeviceSize,
    pub protection: u32,
    pub unmap: u32,
    pub ppData: *mut *mut c_void,
}

pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2: VkStructureType = 1_000_059_006;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES: VkStructureType = 1_000_196_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT: VkStructureType = 1_000_353_000;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT: VkStructureType = 1_000_237_000;

#[repr(C)]
pub struct VkPhysicalDeviceMemoryProperties2 {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub memoryProperties: VkPhysicalDeviceMemoryProperties,
}

#[repr(C)]
pub struct VkPhysicalDeviceMemoryBudgetPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub heapBudget: [VkDeviceSize; 16],
    pub heapUsage: [VkDeviceSize; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkQueueFamilyProperties {
    pub queueFlags: VkFlags,
    pub queueCount: u32,
    pub timestampValidBits: u32,
    pub minImageTransferGranularity: VkExtent3D,
}

#[repr(C)]
pub struct VkDeviceQueueCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub queueFamilyIndex: u32,
    pub queueCount: u32,
    pub pQueuePriorities: *const f32,
}

#[repr(C)]
pub struct VkDeviceCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub queueCreateInfoCount: u32,
    pub pQueueCreateInfos: *const VkDeviceQueueCreateInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
    pub pEnabledFeatures: *const VkPhysicalDeviceFeatures,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkMemoryRequirements {
    pub size: VkDeviceSize,
    pub alignment: VkDeviceSize,
    pub memoryTypeBits: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct VkSparseImageFormatProperties {
    pub aspectMask: VkFlags,
    pub imageGranularity: VkExtent3D,
    pub flags: VkFlags,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct VkSparseImageMemoryRequirements {
    pub formatProperties: VkSparseImageFormatProperties,
    pub imageMipTailFirstLod: u32,
    pub imageMipTailSize: VkDeviceSize,
    pub imageMipTailOffset: VkDeviceSize,
    pub imageMipTailStride: VkDeviceSize,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct VkImageFormatProperties {
    pub maxExtent: VkExtent3D,
    pub maxMipLevels: u32,
    pub maxArrayLayers: u32,
    pub sampleCounts: VkFlags,
    pub maxResourceSize: VkDeviceSize,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct VkImageSubresource {
    pub aspectMask: VkFlags,
    pub mipLevel: u32,
    pub arrayLayer: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct VkSubresourceLayout {
    pub offset: VkDeviceSize,
    pub size: VkDeviceSize,
    pub rowPitch: VkDeviceSize,
    pub arrayPitch: VkDeviceSize,
    pub depthPitch: VkDeviceSize,
}

#[repr(C)]
pub struct VkMemoryAllocateFlagsInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub deviceMask: u32,
}

#[repr(C)]
pub struct VkExportMemoryAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub handleTypes: VkFlags,
}

#[repr(C)]
pub struct VkExternalMemoryBufferCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub handleTypes: VkFlags,
}

#[repr(C)]
pub struct VkMemoryOpaqueCaptureAddressAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub opaqueCaptureAddress: u64,
}

#[repr(C)]
pub struct VkMemoryAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub allocationSize: VkDeviceSize,
    pub memoryTypeIndex: u32,
}

#[repr(C)]
pub struct VkMemoryMapInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub memory: VkDeviceMemory,
    pub offset: VkDeviceSize,
    pub size: VkDeviceSize,
}

#[repr(C)]
pub struct VkMemoryUnmapInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub memory: VkDeviceMemory,
}

#[repr(C)]
pub struct VkBufferCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub size: VkDeviceSize,
    pub usage: VkFlags,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
}

#[repr(C)]
pub struct VkBufferOpaqueCaptureAddressCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub opaqueCaptureAddress: u64,
}

#[repr(C)]
pub struct VkBufferDeviceAddressInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub buffer: VkBuffer,
}

#[repr(C)]
pub struct VkImageFormatListCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub viewFormatCount: u32,
    pub pViewFormats: *const VkFormat,
}

#[repr(C)]
pub struct VkImageCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub imageType: u32,
    pub format: VkFormat,
    pub extent: VkExtent3D,
    pub mipLevels: u32,
    pub arrayLayers: u32,
    pub samples: u32,
    pub tiling: u32,
    pub usage: VkFlags,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
    pub initialLayout: VkImageLayout,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkFormatProperties {
    pub linearTilingFeatures: VkFlags,
    pub optimalTilingFeatures: VkFlags,
    pub bufferFeatures: VkFlags,
}

pub const VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT: VkFlags = 0x0000_0001;
pub const VK_FORMAT_FEATURE_STORAGE_IMAGE_BIT: VkFlags = 0x0000_0002;
pub const VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT: VkFlags = 0x0000_0080;
pub const VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BLEND_BIT: VkFlags = 0x0000_0100;
pub const VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT: VkFlags = 0x0000_0200;

#[repr(C)]
pub struct VkImageViewUsageCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub usage: VkFlags,
}

#[repr(C)]
pub struct VkImageViewMinLodCreateInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub minLod: f32,
}

#[repr(C)]
pub struct VkImageViewCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub image: VkImage,
    pub viewType: u32,
    pub format: VkFormat,
    pub components: VkComponentMapping,
    pub subresourceRange: VkImageSubresourceRange,
}

#[repr(C)]
pub struct VkSamplerCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub magFilter: u32,
    pub minFilter: u32,
    pub mipmapMode: u32,
    pub addressModeU: u32,
    pub addressModeV: u32,
    pub addressModeW: u32,
    pub mipLodBias: f32,
    pub anisotropyEnable: VkBool32,
    pub maxAnisotropy: f32,
    pub compareEnable: VkBool32,
    pub compareOp: u32,
    pub minLod: f32,
    pub maxLod: f32,
    pub borderColor: u32,
    pub unnormalizedCoordinates: VkBool32,
}

#[repr(C)]
pub struct VkPhysicalDeviceSamplerFilterMinmaxProperties {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub filterMinmaxSingleComponentFormats: VkBool32,
    pub filterMinmaxImageComponentMapping: VkBool32,
}

#[repr(C)]
pub struct VkSamplerReductionModeCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub reductionMode: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorImageInfo {
    pub sampler: VkSampler,
    pub imageView: VkImageView,
    pub imageLayout: VkImageLayout,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorBufferInfo {
    pub buffer: VkBuffer,
    pub offset: VkDeviceSize,
    pub range: VkDeviceSize,
}

#[repr(C)]
pub struct VkDescriptorAddressInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub address: VkDeviceAddress,
    pub range: VkDeviceSize,
    pub format: VkFormat,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union VkDescriptorDataEXT {
    pub pSampler: *const VkSampler,
    pub pCombinedImageSampler: *const VkDescriptorImageInfo,
    pub pInputAttachmentImage: *const VkDescriptorImageInfo,
    pub pSampledImage: *const VkDescriptorImageInfo,
    pub pStorageImage: *const VkDescriptorImageInfo,
    pub pUniformTexelBuffer: *const VkDescriptorAddressInfoEXT,
    pub pStorageTexelBuffer: *const VkDescriptorAddressInfoEXT,
    pub pUniformBuffer: *const VkDescriptorAddressInfoEXT,
    pub pStorageBuffer: *const VkDescriptorAddressInfoEXT,
    pub accelerationStructure: VkDeviceAddress,
}

#[repr(C)]
pub struct VkDescriptorGetInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub r#type: VkDescriptorType,
    pub data: VkDescriptorDataEXT,
}

const _: () = assert!(size_of::<VkDescriptorGetInfoEXT>() == 32);

#[repr(C)]
pub struct VkDescriptorSetLayoutBinding {
    pub binding: u32,
    pub descriptorType: VkDescriptorType,
    pub descriptorCount: u32,
    pub stageFlags: VkFlags,
    pub pImmutableSamplers: *const VkSampler,
}

#[repr(C)]
pub struct VkDescriptorSetLayoutCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub bindingCount: u32,
    pub pBindings: *const VkDescriptorSetLayoutBinding,
}

#[repr(C)]
pub struct VkDescriptorSetLayoutBindingFlagsCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub bindingCount: u32,
    pub pBindingFlags: *const VkFlags,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDescriptorPoolSize {
    pub r#type: VkDescriptorType,
    pub descriptorCount: u32,
}

#[repr(C)]
pub struct VkDescriptorPoolCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub maxSets: u32,
    pub poolSizeCount: u32,
    pub pPoolSizes: *const VkDescriptorPoolSize,
}

#[repr(C)]
pub struct VkDescriptorSetAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub descriptorPool: VkDescriptorPool,
    pub descriptorSetCount: u32,
    pub pSetLayouts: *const VkDescriptorSetLayout,
}

#[repr(C)]
pub struct VkWriteDescriptorSet {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub dstSet: VkDescriptorSet,
    pub dstBinding: u32,
    pub dstArrayElement: u32,
    pub descriptorCount: u32,
    pub descriptorType: VkDescriptorType,
    pub pImageInfo: *const VkDescriptorImageInfo,
    pub pBufferInfo: *const VkDescriptorBufferInfo,
    pub pTexelBufferView: *const VkBufferView,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPushConstantRange {
    pub stageFlags: VkFlags,
    pub offset: u32,
    pub size: u32,
}

#[repr(C)]
pub struct VkPipelineLayoutCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub setLayoutCount: u32,
    pub pSetLayouts: *const VkDescriptorSetLayout,
    pub pushConstantRangeCount: u32,
    pub pPushConstantRanges: *const VkPushConstantRange,
}

#[repr(C)]
pub struct VkPipelineCacheCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub initialDataSize: usize,
    pub pInitialData: *const c_void,
}

#[repr(C)]
pub struct VkShaderModuleCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub codeSize: usize,
    pub pCode: *const u32,
}

#[repr(C)]
pub struct VkPipelineShaderStageRequiredSubgroupSizeCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub requiredSubgroupSize: u32,
}

const _: () = assert!(size_of::<VkPipelineShaderStageRequiredSubgroupSizeCreateInfo>() == 24);

#[repr(C)]
pub struct VkPipelineShaderStageCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub stage: VkFlags,
    pub module: VkShaderModule,
    pub pName: *const c_char,
    pub pSpecializationInfo: *const c_void,
}

#[repr(C)]
pub struct VkComputePipelineCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub stage: VkPipelineShaderStageCreateInfo,
    pub layout: VkPipelineLayout,
    pub basePipelineHandle: VkPipeline,
    pub basePipelineIndex: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct VkViewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub minDepth: f32,
    pub maxDepth: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkOffset2D {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkRect2D {
    pub offset: VkOffset2D,
    pub extent: VkExtent2D,
}

#[repr(C)]
pub struct VkPipelineVertexInputStateCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub vertexBindingDescriptionCount: u32,
    pub pVertexBindingDescriptions: *const c_void,
    pub vertexAttributeDescriptionCount: u32,
    pub pVertexAttributeDescriptions: *const c_void,
}

#[repr(C)]
pub struct VkPipelineInputAssemblyStateCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub topology: u32,
    pub primitiveRestartEnable: VkBool32,
}

#[repr(C)]
pub struct VkPipelineViewportStateCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub viewportCount: u32,
    pub pViewports: *const VkViewport,
    pub scissorCount: u32,
    pub pScissors: *const VkRect2D,
}

#[repr(C)]
pub struct VkPipelineRasterizationStateCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub depthClampEnable: VkBool32,
    pub rasterizerDiscardEnable: VkBool32,
    pub polygonMode: u32,
    pub cullMode: VkFlags,
    pub frontFace: u32,
    pub depthBiasEnable: VkBool32,
    pub depthBiasConstantFactor: f32,
    pub depthBiasClamp: f32,
    pub depthBiasSlopeFactor: f32,
    pub lineWidth: f32,
}

#[repr(C)]
pub struct VkPipelineMultisampleStateCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub rasterizationSamples: u32,
    pub sampleShadingEnable: VkBool32,
    pub minSampleShading: f32,
    pub pSampleMask: *const u32,
    pub alphaToCoverageEnable: VkBool32,
    pub alphaToOneEnable: VkBool32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkPipelineColorBlendAttachmentState {
    pub blendEnable: VkBool32,
    pub srcColorBlendFactor: u32,
    pub dstColorBlendFactor: u32,
    pub colorBlendOp: u32,
    pub srcAlphaBlendFactor: u32,
    pub dstAlphaBlendFactor: u32,
    pub alphaBlendOp: u32,
    pub colorWriteMask: VkFlags,
}

#[repr(C)]
pub struct VkPipelineColorBlendStateCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub logicOpEnable: VkBool32,
    pub logicOp: u32,
    pub attachmentCount: u32,
    pub pAttachments: *const VkPipelineColorBlendAttachmentState,
    pub blendConstants: [f32; 4],
}

#[repr(C)]
pub struct VkPipelineDynamicStateCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub dynamicStateCount: u32,
    pub pDynamicStates: *const u32,
}

#[repr(C)]
pub struct VkPipelineRenderingCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub viewMask: u32,
    pub colorAttachmentCount: u32,
    pub pColorAttachmentFormats: *const VkFormat,
    pub depthAttachmentFormat: VkFormat,
    pub stencilAttachmentFormat: VkFormat,
}

#[repr(C)]
pub struct VkGraphicsPipelineCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub stageCount: u32,
    pub pStages: *const VkPipelineShaderStageCreateInfo,
    pub pVertexInputState: *const VkPipelineVertexInputStateCreateInfo,
    pub pInputAssemblyState: *const VkPipelineInputAssemblyStateCreateInfo,
    pub pTessellationState: *const c_void,
    pub pViewportState: *const VkPipelineViewportStateCreateInfo,
    pub pRasterizationState: *const VkPipelineRasterizationStateCreateInfo,
    pub pMultisampleState: *const VkPipelineMultisampleStateCreateInfo,
    pub pDepthStencilState: *const c_void,
    pub pColorBlendState: *const VkPipelineColorBlendStateCreateInfo,
    pub pDynamicState: *const VkPipelineDynamicStateCreateInfo,
    pub layout: VkPipelineLayout,
    pub renderPass: u64,
    pub subpass: u32,
    pub basePipelineHandle: VkPipeline,
    pub basePipelineIndex: i32,
}

const _: () = assert!(size_of::<VkGraphicsPipelineCreateInfo>() == 144);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkClearValue {
    pub color: [f32; 4],
}

#[repr(C)]
pub struct VkRenderingAttachmentInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub imageView: VkImageView,
    pub imageLayout: VkImageLayout,
    pub resolveMode: u32,
    pub resolveImageView: VkImageView,
    pub resolveImageLayout: VkImageLayout,
    pub loadOp: u32,
    pub storeOp: u32,
    pub clearValue: VkClearValue,
}

const _: () = assert!(size_of::<VkRenderingAttachmentInfo>() == 72);

#[repr(C)]
pub struct VkRenderingInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub renderArea: VkRect2D,
    pub layerCount: u32,
    pub viewMask: u32,
    pub colorAttachmentCount: u32,
    pub pColorAttachments: *const VkRenderingAttachmentInfo,
    pub pDepthAttachment: *const VkRenderingAttachmentInfo,
    pub pStencilAttachment: *const VkRenderingAttachmentInfo,
}

const _: () = assert!(size_of::<VkRenderingInfo>() == 72);

#[repr(C)]
pub struct VkShaderCreateInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub stage: VkFlags,
    pub nextStage: VkFlags,
    pub codeType: u32,
    pub codeSize: usize,
    pub pCode: *const c_void,
    pub pName: *const c_char,
    pub setLayoutCount: u32,
    pub pSetLayouts: *const VkDescriptorSetLayout,
    pub pushConstantRangeCount: u32,
    pub pPushConstantRanges: *const VkPushConstantRange,
    pub pSpecializationInfo: *const c_void,
}

#[repr(C)]
pub struct VkSemaphoreTypeCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub semaphoreType: u32,
    pub initialValue: u64,
}

#[repr(C)]
pub struct VkSemaphoreCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
}

#[repr(C)]
pub struct VkSemaphoreWaitInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub semaphoreCount: u32,
    pub pSemaphores: *const VkSemaphore,
    pub pValues: *const u64,
}

#[repr(C)]
pub struct VkSemaphoreSignalInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub semaphore: VkSemaphore,
    pub value: u64,
}

#[repr(C)]
pub struct VkFenceCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
}

#[repr(C)]
pub struct VkCommandPoolCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub queueFamilyIndex: u32,
}

#[repr(C)]
pub struct VkCommandBufferAllocateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub commandPool: VkCommandPool,
    pub level: u32,
    pub commandBufferCount: u32,
}

#[repr(C)]
pub struct VkCommandBufferBeginInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub pInheritanceInfo: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSemaphoreSubmitInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub semaphore: VkSemaphore,
    pub value: u64,
    pub stageMask: VkFlags64,
    pub deviceIndex: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCommandBufferSubmitInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub commandBuffer: VkCommandBuffer,
    pub deviceMask: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSubmitInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const VkSemaphore,
    pub pWaitDstStageMask: *const VkFlags,
    pub commandBufferCount: u32,
    pub pCommandBuffers: *const VkCommandBuffer,
    pub signalSemaphoreCount: u32,
    pub pSignalSemaphores: *const VkSemaphore,
}

const _: () = assert!(size_of::<VkSubmitInfo>() == 72);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkSubmitInfo2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub waitSemaphoreInfoCount: u32,
    pub pWaitSemaphoreInfos: *const VkSemaphoreSubmitInfo,
    pub commandBufferInfoCount: u32,
    pub pCommandBufferInfos: *const VkCommandBufferSubmitInfo,
    pub signalSemaphoreInfoCount: u32,
    pub pSignalSemaphoreInfos: *const VkSemaphoreSubmitInfo,
}

#[repr(C)]
pub struct VkMemoryBarrier2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcStageMask: VkFlags64,
    pub srcAccessMask: VkFlags64,
    pub dstStageMask: VkFlags64,
    pub dstAccessMask: VkFlags64,
}

#[repr(C)]
pub struct VkBufferMemoryBarrier2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcStageMask: VkFlags64,
    pub srcAccessMask: VkFlags64,
    pub dstStageMask: VkFlags64,
    pub dstAccessMask: VkFlags64,
    pub srcQueueFamilyIndex: u32,
    pub dstQueueFamilyIndex: u32,
    pub buffer: VkBuffer,
    pub offset: VkDeviceSize,
    pub size: VkDeviceSize,
}

#[repr(C)]
pub struct VkImageMemoryBarrier2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcStageMask: VkFlags64,
    pub srcAccessMask: VkFlags64,
    pub dstStageMask: VkFlags64,
    pub dstAccessMask: VkFlags64,
    pub oldLayout: VkImageLayout,
    pub newLayout: VkImageLayout,
    pub srcQueueFamilyIndex: u32,
    pub dstQueueFamilyIndex: u32,
    pub image: VkImage,
    pub subresourceRange: VkImageSubresourceRange,
}

#[repr(C)]
pub struct VkDependencyInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub dependencyFlags: VkFlags,
    pub memoryBarrierCount: u32,
    pub pMemoryBarriers: *const VkMemoryBarrier2,
    pub bufferMemoryBarrierCount: u32,
    pub pBufferMemoryBarriers: *const VkBufferMemoryBarrier2,
    pub imageMemoryBarrierCount: u32,
    pub pImageMemoryBarriers: *const VkImageMemoryBarrier2,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkImageBlit2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcSubresource: VkImageSubresourceLayers,
    pub srcOffsets: [VkOffset3D; 2],
    pub dstSubresource: VkImageSubresourceLayers,
    pub dstOffsets: [VkOffset3D; 2],
}

#[repr(C)]
pub struct VkBlitImageInfo2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcImage: VkImage,
    pub srcImageLayout: VkImageLayout,
    pub dstImage: VkImage,
    pub dstImageLayout: VkImageLayout,
    pub regionCount: u32,
    pub pRegions: *const VkImageBlit2,
    pub filter: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkBufferImageCopy2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub bufferOffset: VkDeviceSize,
    pub bufferRowLength: u32,
    pub bufferImageHeight: u32,
    pub imageSubresource: VkImageSubresourceLayers,
    pub imageOffset: VkOffset3D,
    pub imageExtent: VkExtent3D,
}

#[repr(C)]
pub struct VkBufferViewCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub buffer: VkBuffer,
    pub format: VkFormat,
    pub offset: VkDeviceSize,
    pub range: VkDeviceSize,
}

#[repr(C)]
pub struct VkCopyImageToBufferInfo2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcImage: VkImage,
    pub srcImageLayout: VkImageLayout,
    pub dstBuffer: VkBuffer,
    pub regionCount: u32,
    pub pRegions: *const VkBufferImageCopy2,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VkBufferCopy {
    pub srcOffset: VkDeviceSize,
    pub dstOffset: VkDeviceSize,
    pub size: VkDeviceSize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VkImageCopy2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcSubresource: VkImageSubresourceLayers,
    pub srcOffset: VkOffset3D,
    pub dstSubresource: VkImageSubresourceLayers,
    pub dstOffset: VkOffset3D,
    pub extent: VkExtent3D,
}

#[repr(C)]
pub struct VkCopyImageInfo2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcImage: VkImage,
    pub srcImageLayout: VkImageLayout,
    pub dstImage: VkImage,
    pub dstImageLayout: VkImageLayout,
    pub regionCount: u32,
    pub pRegions: *const VkImageCopy2,
}

#[repr(C)]
pub struct VkCopyBufferToImageInfo2 {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub srcBuffer: VkBuffer,
    pub dstImage: VkImage,
    pub dstImageLayout: VkImageLayout,
    pub regionCount: u32,
    pub pRegions: *const VkBufferImageCopy2,
}


#[repr(C)]
pub struct VkXcbSurfaceCreateInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub connection: *mut c_void,
    pub window: u32,
}

#[repr(C)]
pub struct VkWaylandSurfaceCreateInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub display: *mut c_void,
    pub surface: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkSurfaceCapabilitiesKHR {
    pub minImageCount: u32,
    pub maxImageCount: u32,
    pub currentExtent: VkExtent2D,
    pub minImageExtent: VkExtent2D,
    pub maxImageExtent: VkExtent2D,
    pub maxImageArrayLayers: u32,
    pub supportedTransforms: VkFlags,
    pub currentTransform: u32,
    pub supportedCompositeAlpha: VkFlags,
    pub supportedUsageFlags: VkFlags,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct VkSurfaceFormatKHR {
    pub format: VkFormat,
    pub colorSpace: u32,
}

#[repr(C)]
pub struct VkSwapchainCreateInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub surface: VkSurfaceKHR,
    pub minImageCount: u32,
    pub imageFormat: VkFormat,
    pub imageColorSpace: u32,
    pub imageExtent: VkExtent2D,
    pub imageArrayLayers: u32,
    pub imageUsage: VkFlags,
    pub imageSharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
    pub preTransform: u32,
    pub compositeAlpha: u32,
    pub presentMode: u32,
    pub clipped: VkBool32,
    pub oldSwapchain: VkSwapchainKHR,
}

#[repr(C)]
pub struct VkPresentIdKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub swapchainCount: u32,
    pub pPresentIds: *const u64,
}

#[repr(C)]
pub struct VkPresentInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const VkSemaphore,
    pub swapchainCount: u32,
    pub pSwapchains: *const VkSwapchainKHR,
    pub pImageIndices: *const u32,
    pub pResults: *mut VkResult,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkXYColorEXT {
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkHdrMetadataEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub displayPrimaryRed: VkXYColorEXT,
    pub displayPrimaryGreen: VkXYColorEXT,
    pub displayPrimaryBlue: VkXYColorEXT,
    pub whitePoint: VkXYColorEXT,
    pub maxLuminance: f32,
    pub minLuminance: f32,
    pub maxContentLightLevel: f32,
    pub maxFrameAverageLightLevel: f32,
}


pub type PFN_vkVoidFunction = unsafe extern "system" fn();
pub type PFN_vkGetInstanceProcAddr =
    unsafe extern "system" fn(VkInstance, *const c_char) -> Option<PFN_vkVoidFunction>;
pub type PFN_vkGetDeviceProcAddr =
    unsafe extern "system" fn(VkDevice, *const c_char) -> Option<PFN_vkVoidFunction>;
pub type PFN_vkSetHdrMetadataEXT = unsafe extern "system" fn(
    VkDevice,
    u32,
    *const VkSwapchainKHR,
    *const VkHdrMetadataEXT,
);

pub type PFN_vkEnumerateInstanceVersion = unsafe extern "system" fn(*mut u32) -> VkResult;
pub type PFN_vkEnumerateInstanceExtensionProperties =
    unsafe extern "system" fn(*const c_char, *mut u32, *mut VkExtensionProperties) -> VkResult;
pub type PFN_vkCreateInstance =
    unsafe extern "system" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;

pub type PFN_vkDestroyInstance = unsafe extern "system" fn(VkInstance, *const c_void);
pub type PFN_vkEnumeratePhysicalDevices =
    unsafe extern "system" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
pub type PFN_vkGetPhysicalDeviceProperties =
    unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties);
pub type PFN_vkGetPhysicalDeviceProperties2 =
    unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties2);
pub type PFN_vkGetPhysicalDeviceFeatures2 =
    unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDeviceFeatures2);
pub type PFN_vkGetPhysicalDeviceMemoryProperties =
    unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties);
pub type PFN_vkGetPhysicalDeviceFormatProperties =
    unsafe extern "system" fn(VkPhysicalDevice, VkFormat, *mut VkFormatProperties);
pub type PFN_vkGetPhysicalDeviceImageFormatProperties = unsafe extern "system" fn(
    VkPhysicalDevice,
    VkFormat,
    u32,
    u32,
    VkFlags,
    VkFlags,
    *mut VkImageFormatProperties,
) -> VkResult;
pub type PFN_vkGetPhysicalDeviceMemoryProperties2 =
    unsafe extern "system" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties2);
pub type PFN_vkGetPhysicalDeviceQueueFamilyProperties =
    unsafe extern "system" fn(VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);
pub type PFN_vkEnumerateDeviceExtensionProperties = unsafe extern "system" fn(
    VkPhysicalDevice,
    *const c_char,
    *mut u32,
    *mut VkExtensionProperties,
) -> VkResult;
pub type PFN_vkCreateDevice = unsafe extern "system" fn(
    VkPhysicalDevice,
    *const VkDeviceCreateInfo,
    *const c_void,
    *mut VkDevice,
) -> VkResult;

pub type PFN_vkDestroySurfaceKHR =
    unsafe extern "system" fn(VkInstance, VkSurfaceKHR, *const c_void);
pub type PFN_vkCreateXcbSurfaceKHR = unsafe extern "system" fn(
    VkInstance,
    *const VkXcbSurfaceCreateInfoKHR,
    *const c_void,
    *mut VkSurfaceKHR,
) -> VkResult;
pub type PFN_vkCreateWaylandSurfaceKHR = unsafe extern "system" fn(
    VkInstance,
    *const VkWaylandSurfaceCreateInfoKHR,
    *const c_void,
    *mut VkSurfaceKHR,
) -> VkResult;
pub type PFN_vkGetPhysicalDeviceSurfaceSupportKHR =
    unsafe extern "system" fn(VkPhysicalDevice, u32, VkSurfaceKHR, *mut VkBool32) -> VkResult;
pub type PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR = unsafe extern "system" fn(
    VkPhysicalDevice,
    VkSurfaceKHR,
    *mut VkSurfaceCapabilitiesKHR,
) -> VkResult;
pub type PFN_vkGetPhysicalDeviceSurfaceFormatsKHR = unsafe extern "system" fn(
    VkPhysicalDevice,
    VkSurfaceKHR,
    *mut u32,
    *mut VkSurfaceFormatKHR,
) -> VkResult;
pub type PFN_vkGetPhysicalDeviceSurfacePresentModesKHR =
    unsafe extern "system" fn(VkPhysicalDevice, VkSurfaceKHR, *mut u32, *mut u32) -> VkResult;

pub type PFN_vkDestroyDevice = unsafe extern "system" fn(VkDevice, *const c_void);
pub type PFN_vkDeviceWaitIdle = unsafe extern "system" fn(VkDevice) -> VkResult;
pub type PFN_vkGetDeviceQueue = unsafe extern "system" fn(VkDevice, u32, u32, *mut VkQueue);
pub type PFN_vkQueueWaitIdle = unsafe extern "system" fn(VkQueue) -> VkResult;
pub type PFN_vkQueueSubmit2 =
    unsafe extern "system" fn(VkQueue, u32, *const VkSubmitInfo2, VkFence) -> VkResult;

pub const VK_STRUCTURE_TYPE_BIND_SPARSE_INFO: VkStructureType = 7;
pub const VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO: VkStructureType = 1_000_207_003;
pub const VK_BUFFER_CREATE_SPARSE_BINDING_BIT: VkFlags = 0x0000_0001;
pub const VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT: VkFlags = 0x0000_0002;
pub const VK_BUFFER_CREATE_SPARSE_ALIASED_BIT: VkFlags = 0x0000_0004;
pub const VK_BUFFER_CREATE_DEVICE_ADDRESS_CAPTURE_REPLAY_BIT: VkFlags = 0x0000_0010;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct VkSparseMemoryBind {
    pub resourceOffset: VkDeviceSize,
    pub size: VkDeviceSize,
    pub memory: VkDeviceMemory,
    pub memoryOffset: VkDeviceSize,
    pub flags: VkFlags,
}

#[repr(C)]
pub struct VkSparseBufferMemoryBindInfo {
    pub buffer: VkBuffer,
    pub bindCount: u32,
    pub pBinds: *const VkSparseMemoryBind,
}

#[repr(C)]
pub struct VkBindSparseInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const VkSemaphore,
    pub bufferBindCount: u32,
    pub pBufferBinds: *const VkSparseBufferMemoryBindInfo,
    pub imageOpaqueBindCount: u32,
    pub pImageOpaqueBinds: *const c_void,
    pub imageBindCount: u32,
    pub pImageBinds: *const c_void,
    pub signalSemaphoreCount: u32,
    pub pSignalSemaphores: *const VkSemaphore,
}

#[repr(C)]
pub struct VkTimelineSemaphoreSubmitInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub waitSemaphoreValueCount: u32,
    pub pWaitSemaphoreValues: *const u64,
    pub signalSemaphoreValueCount: u32,
    pub pSignalSemaphoreValues: *const u64,
}

const _: () = assert!(size_of::<VkSparseMemoryBind>() == 40);
const _: () = assert!(size_of::<VkSparseBufferMemoryBindInfo>() == 24);
const _: () = assert!(size_of::<VkBindSparseInfo>() == 96);
const _: () = assert!(size_of::<VkTimelineSemaphoreSubmitInfo>() == 48);

pub type PFN_vkQueueBindSparse =
    unsafe extern "system" fn(VkQueue, u32, *const VkBindSparseInfo, VkFence) -> VkResult;

pub type PFN_vkAllocateMemory = unsafe extern "system" fn(
    VkDevice,
    *const VkMemoryAllocateInfo,
    *const c_void,
    *mut VkDeviceMemory,
) -> VkResult;
pub type PFN_vkFreeMemory = unsafe extern "system" fn(VkDevice, VkDeviceMemory, *const c_void);
pub type PFN_vkMapMemory = unsafe extern "system" fn(
    VkDevice,
    VkDeviceMemory,
    VkDeviceSize,
    VkDeviceSize,
    VkFlags,
    *mut *mut c_void,
) -> VkResult;
pub type PFN_vkUnmapMemory = unsafe extern "system" fn(VkDevice, VkDeviceMemory);
pub type PFN_vkSetDebugUtilsObjectTagEXT =
    unsafe extern "system" fn(VkDevice, *const VkDebugUtilsObjectTagInfoEXT) -> VkResult;
pub type PFN_vkMapMemory2 =
    unsafe extern "system" fn(VkDevice, *const VkMemoryMapInfo, *mut *mut c_void) -> VkResult;
pub type PFN_vkUnmapMemory2 =
    unsafe extern "system" fn(VkDevice, *const VkMemoryUnmapInfo) -> VkResult;

pub type PFN_vkCreateBuffer = unsafe extern "system" fn(
    VkDevice,
    *const VkBufferCreateInfo,
    *const c_void,
    *mut VkBuffer,
) -> VkResult;
pub type PFN_vkDestroyBuffer = unsafe extern "system" fn(VkDevice, VkBuffer, *const c_void);
pub type PFN_vkGetBufferMemoryRequirements =
    unsafe extern "system" fn(VkDevice, VkBuffer, *mut VkMemoryRequirements);
pub type PFN_vkBindBufferMemory =
    unsafe extern "system" fn(VkDevice, VkBuffer, VkDeviceMemory, VkDeviceSize) -> VkResult;
pub type PFN_vkGetBufferDeviceAddress =
    unsafe extern "system" fn(VkDevice, *const VkBufferDeviceAddressInfo) -> VkDeviceAddress;

pub type PFN_vkCreateImage = unsafe extern "system" fn(
    VkDevice,
    *const VkImageCreateInfo,
    *const c_void,
    *mut VkImage,
) -> VkResult;
pub type PFN_vkDestroyImage = unsafe extern "system" fn(VkDevice, VkImage, *const c_void);
pub type PFN_vkGetImageMemoryRequirements =
    unsafe extern "system" fn(VkDevice, VkImage, *mut VkMemoryRequirements);
pub type PFN_vkGetImageSparseMemoryRequirements =
    unsafe extern "system" fn(VkDevice, VkImage, *mut u32, *mut VkSparseImageMemoryRequirements);
pub type PFN_vkGetImageSubresourceLayout =
    unsafe extern "system" fn(VkDevice, VkImage, *const VkImageSubresource, *mut VkSubresourceLayout);
pub type PFN_vkBindImageMemory =
    unsafe extern "system" fn(VkDevice, VkImage, VkDeviceMemory, VkDeviceSize) -> VkResult;

pub type PFN_vkCreateImageView = unsafe extern "system" fn(
    VkDevice,
    *const VkImageViewCreateInfo,
    *const c_void,
    *mut VkImageView,
) -> VkResult;
pub type PFN_vkDestroyImageView = unsafe extern "system" fn(VkDevice, VkImageView, *const c_void);
pub type PFN_vkCreateBufferView = unsafe extern "system" fn(
    VkDevice,
    *const VkBufferViewCreateInfo,
    *const c_void,
    *mut VkBufferView,
) -> VkResult;
pub type PFN_vkDestroyBufferView = unsafe extern "system" fn(VkDevice, VkBufferView, *const c_void);

pub type PFN_vkCreateSampler = unsafe extern "system" fn(
    VkDevice,
    *const VkSamplerCreateInfo,
    *const c_void,
    *mut VkSampler,
) -> VkResult;
pub type PFN_vkDestroySampler = unsafe extern "system" fn(VkDevice, VkSampler, *const c_void);

pub type PFN_vkCreateSemaphore = unsafe extern "system" fn(
    VkDevice,
    *const VkSemaphoreCreateInfo,
    *const c_void,
    *mut VkSemaphore,
) -> VkResult;
pub type PFN_vkDestroySemaphore = unsafe extern "system" fn(VkDevice, VkSemaphore, *const c_void);
pub type PFN_vkWaitSemaphores =
    unsafe extern "system" fn(VkDevice, *const VkSemaphoreWaitInfo, u64) -> VkResult;
pub type PFN_vkSignalSemaphore =
    unsafe extern "system" fn(VkDevice, *const VkSemaphoreSignalInfo) -> VkResult;
pub type PFN_vkGetSemaphoreCounterValue =
    unsafe extern "system" fn(VkDevice, VkSemaphore, *mut u64) -> VkResult;

pub type PFN_vkCreateFence = unsafe extern "system" fn(
    VkDevice,
    *const VkFenceCreateInfo,
    *const c_void,
    *mut VkFence,
) -> VkResult;
pub type PFN_vkDestroyFence = unsafe extern "system" fn(VkDevice, VkFence, *const c_void);
pub type PFN_vkWaitForFences =
    unsafe extern "system" fn(VkDevice, u32, *const VkFence, VkBool32, u64) -> VkResult;
pub type PFN_vkResetFences = unsafe extern "system" fn(VkDevice, u32, *const VkFence) -> VkResult;

pub type PFN_vkCreateCommandPool = unsafe extern "system" fn(
    VkDevice,
    *const VkCommandPoolCreateInfo,
    *const c_void,
    *mut VkCommandPool,
) -> VkResult;
pub type PFN_vkDestroyCommandPool =
    unsafe extern "system" fn(VkDevice, VkCommandPool, *const c_void);
pub type PFN_vkResetCommandPool =
    unsafe extern "system" fn(VkDevice, VkCommandPool, VkFlags) -> VkResult;
pub type PFN_vkAllocateCommandBuffers = unsafe extern "system" fn(
    VkDevice,
    *const VkCommandBufferAllocateInfo,
    *mut VkCommandBuffer,
) -> VkResult;
pub type PFN_vkFreeCommandBuffers =
    unsafe extern "system" fn(VkDevice, VkCommandPool, u32, *const VkCommandBuffer);
pub type PFN_vkBeginCommandBuffer =
    unsafe extern "system" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
pub type PFN_vkEndCommandBuffer = unsafe extern "system" fn(VkCommandBuffer) -> VkResult;
pub type PFN_vkResetCommandBuffer = unsafe extern "system" fn(VkCommandBuffer, VkFlags) -> VkResult;

pub type PFN_vkCreateDescriptorSetLayout = unsafe extern "system" fn(
    VkDevice,
    *const VkDescriptorSetLayoutCreateInfo,
    *const c_void,
    *mut VkDescriptorSetLayout,
) -> VkResult;
pub type PFN_vkDestroyDescriptorSetLayout =
    unsafe extern "system" fn(VkDevice, VkDescriptorSetLayout, *const c_void);
pub type PFN_vkCreateDescriptorPool = unsafe extern "system" fn(
    VkDevice,
    *const VkDescriptorPoolCreateInfo,
    *const c_void,
    *mut VkDescriptorPool,
) -> VkResult;
pub type PFN_vkDestroyDescriptorPool =
    unsafe extern "system" fn(VkDevice, VkDescriptorPool, *const c_void);
pub type PFN_vkAllocateDescriptorSets = unsafe extern "system" fn(
    VkDevice,
    *const VkDescriptorSetAllocateInfo,
    *mut VkDescriptorSet,
) -> VkResult;
pub type PFN_vkUpdateDescriptorSets = unsafe extern "system" fn(
    VkDevice,
    u32,
    *const VkWriteDescriptorSet,
    u32,
    *const c_void,
);
pub type PFN_vkCmdBindDescriptorSets = unsafe extern "system" fn(
    VkCommandBuffer,
    u32,
    VkPipelineLayout,
    u32,
    u32,
    *const VkDescriptorSet,
    u32,
    *const u32,
);

pub type PFN_vkCreatePipelineLayout = unsafe extern "system" fn(
    VkDevice,
    *const VkPipelineLayoutCreateInfo,
    *const c_void,
    *mut VkPipelineLayout,
) -> VkResult;
pub type PFN_vkDestroyPipelineLayout =
    unsafe extern "system" fn(VkDevice, VkPipelineLayout, *const c_void);

pub type PFN_vkCreatePipelineCache = unsafe extern "system" fn(
    VkDevice,
    *const VkPipelineCacheCreateInfo,
    *const c_void,
    *mut VkPipelineCache,
) -> VkResult;
pub type PFN_vkDestroyPipelineCache =
    unsafe extern "system" fn(VkDevice, VkPipelineCache, *const c_void);
pub type PFN_vkGetPipelineCacheData =
    unsafe extern "system" fn(VkDevice, VkPipelineCache, *mut usize, *mut c_void) -> VkResult;
pub type PFN_vkMergePipelineCaches = unsafe extern "system" fn(
    VkDevice,
    VkPipelineCache,
    u32,
    *const VkPipelineCache,
) -> VkResult;

pub type PFN_vkCreateShaderModule = unsafe extern "system" fn(
    VkDevice,
    *const VkShaderModuleCreateInfo,
    *const c_void,
    *mut VkShaderModule,
) -> VkResult;
pub type PFN_vkDestroyShaderModule =
    unsafe extern "system" fn(VkDevice, VkShaderModule, *const c_void);

pub type PFN_vkCreateComputePipelines = unsafe extern "system" fn(
    VkDevice,
    VkPipelineCache,
    u32,
    *const VkComputePipelineCreateInfo,
    *const c_void,
    *mut VkPipeline,
) -> VkResult;
pub type PFN_vkDestroyPipeline = unsafe extern "system" fn(VkDevice, VkPipeline, *const c_void);
pub type PFN_vkCreateGraphicsPipelines = unsafe extern "system" fn(
    VkDevice,
    VkPipelineCache,
    u32,
    *const VkGraphicsPipelineCreateInfo,
    *const c_void,
    *mut VkPipeline,
) -> VkResult;
pub type PFN_vkCmdBeginRendering =
    unsafe extern "system" fn(VkCommandBuffer, *const VkRenderingInfo);
pub type PFN_vkCmdEndRendering = unsafe extern "system" fn(VkCommandBuffer);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkClearAttachment {
    pub aspectMask: u32,
    pub colorAttachment: u32,
    pub clearValue: VkClearValue,
}

const _: () = assert!(size_of::<VkClearAttachment>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkClearRect {
    pub rect: VkRect2D,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

const _: () = assert!(size_of::<VkClearRect>() == 24);

pub type PFN_vkCmdClearAttachments =
    unsafe extern "system" fn(VkCommandBuffer, u32, *const VkClearAttachment, u32, *const VkClearRect);
pub type PFN_vkCmdSetViewport =
    unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const VkViewport);
pub type PFN_vkCmdSetScissor =
    unsafe extern "system" fn(VkCommandBuffer, u32, u32, *const VkRect2D);
pub type PFN_vkCmdDraw = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32, u32);

pub type PFN_vkCmdPipelineBarrier2 =
    unsafe extern "system" fn(VkCommandBuffer, *const VkDependencyInfo);
pub type PFN_vkCmdBindPipeline = unsafe extern "system" fn(VkCommandBuffer, u32, VkPipeline);
pub type PFN_vkCmdPushConstants =
    unsafe extern "system" fn(VkCommandBuffer, VkPipelineLayout, VkFlags, u32, u32, *const c_void);
pub type PFN_vkCmdDispatch = unsafe extern "system" fn(VkCommandBuffer, u32, u32, u32);
pub type PFN_vkCmdBlitImage2 = unsafe extern "system" fn(VkCommandBuffer, *const VkBlitImageInfo2);
pub type PFN_vkCmdClearColorImage = unsafe extern "system" fn(
    VkCommandBuffer,
    VkImage,
    VkImageLayout,
    *const [f32; 4],
    u32,
    *const VkImageSubresourceRange,
);
pub type PFN_vkCmdCopyImageToBuffer2 =
    unsafe extern "system" fn(VkCommandBuffer, *const VkCopyImageToBufferInfo2);
pub type PFN_vkCmdCopyBuffer = unsafe extern "system" fn(
    VkCommandBuffer,
    VkBuffer,
    VkBuffer,
    u32,
    *const VkBufferCopy,
);
pub type PFN_vkCmdFillBuffer =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkDeviceSize, VkDeviceSize, u32);
pub type PFN_vkCmdCopyBufferToImage2 =
    unsafe extern "system" fn(VkCommandBuffer, *const VkCopyBufferToImageInfo2);
pub type PFN_vkCmdCopyImage2 = unsafe extern "system" fn(VkCommandBuffer, *const VkCopyImageInfo2);

pub type PFN_vkGetDescriptorEXT =
    unsafe extern "system" fn(VkDevice, *const VkDescriptorGetInfoEXT, usize, *mut c_void);
pub type PFN_vkCmdPushDescriptorSetKHR = unsafe extern "system" fn(
    VkCommandBuffer,
    u32,
    VkPipelineLayout,
    u32,
    u32,
    *const VkWriteDescriptorSet,
);
pub type PFN_vkCmdBindIndexBuffer2KHR =
    unsafe extern "system" fn(VkCommandBuffer, VkBuffer, VkDeviceSize, VkDeviceSize, u32);
pub type PFN_vkCreateShadersEXT = unsafe extern "system" fn(
    VkDevice,
    u32,
    *const VkShaderCreateInfoEXT,
    *const c_void,
    *mut VkShaderEXT,
) -> VkResult;
pub type PFN_vkDestroyShaderEXT = unsafe extern "system" fn(VkDevice, VkShaderEXT, *const c_void);
pub type PFN_vkCmdBindShadersEXT =
    unsafe extern "system" fn(VkCommandBuffer, u32, *const VkFlags, *const VkShaderEXT);
pub type PFN_vkGetShaderBinaryDataEXT =
    unsafe extern "system" fn(VkDevice, VkShaderEXT, *mut usize, *mut c_void) -> VkResult;
pub type PFN_vkCmdSetVertexInputEXT =
    unsafe extern "system" fn(VkCommandBuffer, u32, *const c_void, u32, *const c_void);
pub type PFN_vkCmdSetLineWidth = unsafe extern "system" fn(VkCommandBuffer, f32);

pub type PFN_vkCreateSwapchainKHR = unsafe extern "system" fn(
    VkDevice,
    *const VkSwapchainCreateInfoKHR,
    *const c_void,
    *mut VkSwapchainKHR,
) -> VkResult;
pub type PFN_vkDestroySwapchainKHR =
    unsafe extern "system" fn(VkDevice, VkSwapchainKHR, *const c_void);
pub type PFN_vkGetSwapchainImagesKHR =
    unsafe extern "system" fn(VkDevice, VkSwapchainKHR, *mut u32, *mut VkImage) -> VkResult;
pub type PFN_vkAcquireNextImageKHR = unsafe extern "system" fn(
    VkDevice,
    VkSwapchainKHR,
    u64,
    VkSemaphore,
    VkFence,
    *mut u32,
) -> VkResult;
pub type PFN_vkQueuePresentKHR =
    unsafe extern "system" fn(VkQueue, *const VkPresentInfoKHR) -> VkResult;
pub type PFN_vkWaitForPresentKHR =
    unsafe extern "system" fn(VkDevice, VkSwapchainKHR, u64, u64) -> VkResult;

pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ANTI_LAG_FEATURES_AMD: VkStructureType = 1_000_476_000;
pub const VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD: VkStructureType = 1_000_476_001;
pub const VK_STRUCTURE_TYPE_ANTI_LAG_PRESENTATION_INFO_AMD: VkStructureType = 1_000_476_002;
pub const VK_ANTI_LAG_MODE_ON_AMD: u32 = 1;
pub const VK_ANTI_LAG_MODE_OFF_AMD: u32 = 2;
pub const VK_ANTI_LAG_STAGE_INPUT_AMD: u32 = 0;
pub const VK_ANTI_LAG_STAGE_PRESENT_AMD: u32 = 1;

#[repr(C)]
#[allow(non_snake_case)]
pub struct VkAntiLagPresentationInfoAMD {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub stage: u32,
    pub frameIndex: u64,
}

#[repr(C)]
#[allow(non_snake_case)]
pub struct VkAntiLagDataAMD {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub mode: u32,
    pub maxFPS: u32,
    pub pPresentationInfo: *const VkAntiLagPresentationInfoAMD,
}

pub type PFN_vkAntiLagUpdateAMD = unsafe extern "system" fn(VkDevice, *const VkAntiLagDataAMD);

pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SURFACE_INFO_2_KHR: VkStructureType = 1_000_119_000;
pub const VK_STRUCTURE_TYPE_SURFACE_CAPABILITIES_2_KHR: VkStructureType = 1_000_119_001;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_ID_2_FEATURES_KHR: VkStructureType = 1_000_479_002;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_TIMING_FEATURES_EXT: VkStructureType = 1_000_208_000;
pub const VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT: VkStructureType = 1_000_208_003;
pub const VK_STRUCTURE_TYPE_PRESENT_TIMING_INFO_EXT: VkStructureType = 1_000_208_004;
pub const VK_STRUCTURE_TYPE_SWAPCHAIN_TIMING_PROPERTIES_EXT: VkStructureType = 1_000_208_001;
pub const VK_STRUCTURE_TYPE_SWAPCHAIN_TIME_DOMAIN_PROPERTIES_EXT: VkStructureType = 1_000_208_002;
pub const VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_INFO_EXT: VkStructureType = 1_000_208_005;
pub const VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_PROPERTIES_EXT: VkStructureType = 1_000_208_006;
pub const VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_EXT: VkStructureType = 1_000_208_007;
pub const VK_STRUCTURE_TYPE_PRESENT_TIMING_SURFACE_CAPABILITIES_EXT: VkStructureType = 1_000_208_008;
pub const VK_STRUCTURE_TYPE_SWAPCHAIN_CALIBRATED_TIMESTAMP_INFO_EXT: VkStructureType = 1_000_208_009;
pub const VK_STRUCTURE_TYPE_CALIBRATED_TIMESTAMP_INFO_KHR: VkStructureType = 1_000_184_000;
pub const VK_TIME_DOMAIN_DEVICE_KHR: i32 = 0;
pub const VK_TIME_DOMAIN_CLOCK_MONOTONIC_KHR: i32 = 1;
pub const VK_TIME_DOMAIN_CLOCK_MONOTONIC_RAW_KHR: i32 = 2;
pub const VK_TIME_DOMAIN_PRESENT_STAGE_LOCAL_EXT: i32 = 1_000_208_000;
pub const VK_TIME_DOMAIN_SWAPCHAIN_LOCAL_EXT: i32 = 1_000_208_001;
pub const VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT: VkFlags = 0x0000_0200;
pub const VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT: VkFlags = 0x0000_0004;
pub const VK_PRESENT_TIMING_INFO_PRESENT_AT_NEAREST_REFRESH_CYCLE_BIT_EXT: VkFlags = 0x0000_0002;
pub const VK_PAST_PRESENTATION_TIMING_ALLOW_PARTIAL_RESULTS_BIT_EXT: VkFlags = 0x0000_0001;
pub const VK_PAST_PRESENTATION_TIMING_ALLOW_OUT_OF_ORDER_RESULTS_BIT_EXT: VkFlags = 0x0000_0002;

#[repr(C)]
pub struct VkPhysicalDeviceSurfaceInfo2KHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub surface: VkSurfaceKHR,
}

#[repr(C)]
pub struct VkSurfaceCapabilities2KHR {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub surfaceCapabilities: VkSurfaceCapabilitiesKHR,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDevicePresentTimingFeaturesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub presentTiming: VkBool32,
    pub presentAtAbsoluteTime: VkBool32,
    pub presentAtRelativeTime: VkBool32,
}

#[repr(C)]
pub struct VkPresentTimingSurfaceCapabilitiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub presentTimingSupported: VkBool32,
    pub presentAtAbsoluteTimeSupported: VkBool32,
    pub presentAtRelativeTimeSupported: VkBool32,
    pub presentStageQueries: VkFlags,
}

#[repr(C)]
pub struct VkPresentTimingInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub targetTime: u64,
    pub timeDomainId: u64,
    pub presentStageQueries: VkFlags,
    pub targetTimeDomainPresentStage: VkFlags,
}

#[repr(C)]
pub struct VkPresentTimingsInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub swapchainCount: u32,
    pub pTimingInfos: *const VkPresentTimingInfoEXT,
}

#[repr(C)]
pub struct VkPastPresentationTimingInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub swapchain: VkSwapchainKHR,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VkPresentStageTimeEXT {
    pub stage: VkFlags,
    pub time: u64,
}

#[repr(C)]
pub struct VkPastPresentationTimingEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub presentId: u64,
    pub targetTime: u64,
    pub presentStageCount: u32,
    pub pPresentStages: *mut VkPresentStageTimeEXT,
    pub timeDomain: i32,
    pub timeDomainId: u64,
    pub reportComplete: VkBool32,
}

#[repr(C)]
pub struct VkPastPresentationTimingPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub timingPropertiesCounter: u64,
    pub timeDomainsCounter: u64,
    pub presentationTimingCount: u32,
    pub pPresentationTimings: *mut VkPastPresentationTimingEXT,
}

pub type PFN_vkGetPhysicalDeviceSurfaceCapabilities2KHR = unsafe extern "system" fn(
    VkPhysicalDevice,
    *const VkPhysicalDeviceSurfaceInfo2KHR,
    *mut VkSurfaceCapabilities2KHR,
) -> VkResult;
pub type PFN_vkSetSwapchainPresentTimingQueueSizeEXT =
    unsafe extern "system" fn(VkDevice, VkSwapchainKHR, u32) -> VkResult;
#[repr(C)]
pub struct VkSwapchainTimingPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub refreshDuration: u64,
    pub refreshInterval: u64,
}
pub type PFN_vkGetSwapchainTimingPropertiesEXT =
    unsafe extern "system" fn(VkDevice, VkSwapchainKHR, *mut VkSwapchainTimingPropertiesEXT, *mut u64) -> VkResult;
#[repr(C)]
pub struct VkSwapchainTimeDomainPropertiesEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub timeDomainCount: u32,
    pub pTimeDomains: *mut i32,
    pub pTimeDomainIds: *mut u64,
}
pub type PFN_vkGetSwapchainTimeDomainPropertiesEXT =
    unsafe extern "system" fn(VkDevice, VkSwapchainKHR, *mut VkSwapchainTimeDomainPropertiesEXT, *mut u64) -> VkResult;
#[repr(C)]
pub struct VkCalibratedTimestampInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub timeDomain: i32,
}
#[repr(C)]
pub struct VkSwapchainCalibratedTimestampInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub swapchain: VkSwapchainKHR,
    pub presentStage: VkFlags,
    pub timeDomainId: u64,
}
pub type PFN_vkGetCalibratedTimestampsKHR =
    unsafe extern "system" fn(VkDevice, u32, *const VkCalibratedTimestampInfoKHR, *mut u64, *mut u64) -> VkResult;
pub type PFN_vkGetPhysicalDeviceCalibrateableTimeDomainsKHR =
    unsafe extern "system" fn(VkPhysicalDevice, *mut u32, *mut i32) -> VkResult;
pub type PFN_vkGetPastPresentationTimingEXT = unsafe extern "system" fn(
    VkDevice,
    *const VkPastPresentationTimingInfoEXT,
    *mut VkPastPresentationTimingPropertiesEXT,
) -> VkResult;


pub struct VulkanLibrary {
    _handle: *mut c_void,
    pub get_instance_proc_addr: PFN_vkGetInstanceProcAddr,
}

// SAFETY: Dynamic library handle and function pointers are process-wide and thread-safe.
unsafe impl Send for VulkanLibrary {}
unsafe impl Sync for VulkanLibrary {}

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

impl VulkanLibrary {
    pub fn load() -> Result<Self, String> {

        {
            const RTLD_NOW: i32 = 2;
            const RTLD_LOCAL: i32 = 0;
            let handle = unsafe { dlopen(c"libvulkan.so.1".as_ptr(), RTLD_NOW | RTLD_LOCAL) };
            if handle.is_null() {
                return Err("failed to load libvulkan.so.1".into());
            }
            let sym = unsafe { dlsym(handle, c"vkGetInstanceProcAddr".as_ptr()) };
            if sym.is_null() {
                return Err("libvulkan.so.1 has no vkGetInstanceProcAddr".into());
            }
            let get_instance_proc_addr: PFN_vkGetInstanceProcAddr =
                unsafe { std::mem::transmute_copy(&sym) };
            Ok(Self {
                _handle: handle,
                get_instance_proc_addr,
            })
        }
    }

    /// # Safety
    /// `T` must be a `extern "system" fn` pointer type matching the exact C signature of `name`.
    pub unsafe fn load_instance_fn<T: Copy>(&self, instance: VkInstance, name: &CStr) -> Option<T> {
        debug_assert_eq!(size_of::<T>(), size_of::<usize>());
        let f = unsafe { (self.get_instance_proc_addr)(instance, name.as_ptr()) }?;
        Some(unsafe { std::mem::transmute_copy(&f) })
    }
}

/// # Safety
/// `T` must be a `extern "system" fn` pointer type matching the exact C signature of `name`,
/// and `device` must be a valid `VkDevice` handle.
pub unsafe fn load_device_fn<T: Copy>(
    get_device_proc_addr: PFN_vkGetDeviceProcAddr,
    device: VkDevice,
    name: &CStr,
) -> Option<T> {
    debug_assert_eq!(size_of::<T>(), size_of::<usize>());
    let f = unsafe { get_device_proc_addr(device, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&f) })
}


static DEVICE_PROC_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

unsafe extern "system" fn counted_device_proc_addr(device: VkDevice, name: *const c_char) -> Option<PFN_vkVoidFunction> {
    let real = DEVICE_PROC_ADDR.load(std::sync::atomic::Ordering::Acquire);
    // SAFETY: stored by `probed_device_proc_addr` before this function was handed out.
    let real: PFN_vkGetDeviceProcAddr = unsafe { std::mem::transmute(real) };
    // SAFETY: the caller's arguments, as `vkGetDeviceProcAddr` takes them.
    let found = unsafe { real(device, name) }?;
    // SAFETY: a C string the caller passes.
    let text = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let shown = format!("vk.{}", text.strip_prefix("vk").unwrap_or(&text));
    let wrapped = pengvin_probe::wrap(pengvin_probe::Boundary::Vulkan, &shown, found as usize);
    // SAFETY: the driver's function or a thunk that calls it with the same arguments.
    Some(unsafe { std::mem::transmute::<usize, PFN_vkVoidFunction>(wrapped) })
}

fn probed_device_proc_addr(real: PFN_vkGetDeviceProcAddr) -> PFN_vkGetDeviceProcAddr {
    if !pengvin_probe::attached() {
        return real;
    }
    DEVICE_PROC_ADDR.store(real as usize, std::sync::atomic::Ordering::Release);
    counted_device_proc_addr
}

pub struct VkInstanceFns {
    pub destroy_instance: PFN_vkDestroyInstance,
    pub enumerate_physical_devices: PFN_vkEnumeratePhysicalDevices,
    pub get_physical_device_properties: PFN_vkGetPhysicalDeviceProperties,
    pub get_physical_device_properties2: PFN_vkGetPhysicalDeviceProperties2,
    pub get_physical_device_features2: PFN_vkGetPhysicalDeviceFeatures2,
    pub get_physical_device_memory_properties: PFN_vkGetPhysicalDeviceMemoryProperties,
    pub get_physical_device_format_properties: PFN_vkGetPhysicalDeviceFormatProperties,
    pub get_physical_device_image_format_properties: PFN_vkGetPhysicalDeviceImageFormatProperties,
    pub get_physical_device_memory_properties2: PFN_vkGetPhysicalDeviceMemoryProperties2,
    pub get_physical_device_queue_family_properties: PFN_vkGetPhysicalDeviceQueueFamilyProperties,
    pub enumerate_device_extension_properties: PFN_vkEnumerateDeviceExtensionProperties,
    pub create_device: PFN_vkCreateDevice,
    pub get_device_proc_addr: PFN_vkGetDeviceProcAddr,
    pub destroy_surface_khr: Option<PFN_vkDestroySurfaceKHR>,
    pub create_xcb_surface_khr: Option<PFN_vkCreateXcbSurfaceKHR>,
    pub create_wayland_surface_khr: Option<PFN_vkCreateWaylandSurfaceKHR>,
    pub get_physical_device_surface_support_khr: Option<PFN_vkGetPhysicalDeviceSurfaceSupportKHR>,
    pub get_physical_device_surface_capabilities_khr:
        Option<PFN_vkGetPhysicalDeviceSurfaceCapabilitiesKHR>,
    pub get_physical_device_surface_capabilities2_khr:
        Option<PFN_vkGetPhysicalDeviceSurfaceCapabilities2KHR>,
    pub get_physical_device_surface_formats_khr: Option<PFN_vkGetPhysicalDeviceSurfaceFormatsKHR>,
    pub get_physical_device_surface_present_modes_khr:
        Option<PFN_vkGetPhysicalDeviceSurfacePresentModesKHR>,
    pub get_physical_device_calibrateable_time_domains_khr: Option<PFN_vkGetPhysicalDeviceCalibrateableTimeDomainsKHR>,
}

impl VkInstanceFns {
    pub fn load(lib: &VulkanLibrary, instance: VkInstance) -> Result<Self, String> {
        macro_rules! req {
            ($name:expr) => {
                unsafe { lib.load_instance_fn(instance, $name) }
                    .ok_or_else(|| format!("missing Vulkan instance function {:?}", $name))?
            };
        }
        macro_rules! opt {
            ($name:expr) => {
                unsafe { lib.load_instance_fn(instance, $name) }
            };
        }
        Ok(Self {
            destroy_instance: req!(c"vkDestroyInstance"),
            enumerate_physical_devices: req!(c"vkEnumeratePhysicalDevices"),
            get_physical_device_properties: req!(c"vkGetPhysicalDeviceProperties"),
            get_physical_device_properties2: req!(c"vkGetPhysicalDeviceProperties2"),
            get_physical_device_features2: req!(c"vkGetPhysicalDeviceFeatures2"),
            get_physical_device_memory_properties: req!(c"vkGetPhysicalDeviceMemoryProperties"),
            get_physical_device_format_properties: req!(c"vkGetPhysicalDeviceFormatProperties"),
            get_physical_device_image_format_properties: req!(c"vkGetPhysicalDeviceImageFormatProperties"),
            get_physical_device_memory_properties2: req!(c"vkGetPhysicalDeviceMemoryProperties2"),
            get_physical_device_queue_family_properties: req!(
                c"vkGetPhysicalDeviceQueueFamilyProperties"
            ),
            enumerate_device_extension_properties: req!(c"vkEnumerateDeviceExtensionProperties"),
            create_device: req!(c"vkCreateDevice"),
            get_device_proc_addr: probed_device_proc_addr(req!(c"vkGetDeviceProcAddr")),
            destroy_surface_khr: opt!(c"vkDestroySurfaceKHR"),
            create_xcb_surface_khr: opt!(c"vkCreateXcbSurfaceKHR"),
            create_wayland_surface_khr: opt!(c"vkCreateWaylandSurfaceKHR"),
            get_physical_device_surface_support_khr: opt!(
                c"vkGetPhysicalDeviceSurfaceSupportKHR"
            ),
            get_physical_device_surface_capabilities_khr: opt!(
                c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR"
            ),
            get_physical_device_surface_capabilities2_khr: opt!(
                c"vkGetPhysicalDeviceSurfaceCapabilities2KHR"
            ),
            get_physical_device_surface_formats_khr: opt!(
                c"vkGetPhysicalDeviceSurfaceFormatsKHR"
            ),
            get_physical_device_surface_present_modes_khr: opt!(
                c"vkGetPhysicalDeviceSurfacePresentModesKHR"
            ),
            get_physical_device_calibrateable_time_domains_khr: opt!(c"vkGetPhysicalDeviceCalibrateableTimeDomainsKHR")
                .or_else(|| opt!(c"vkGetPhysicalDeviceCalibrateableTimeDomainsEXT")),
        })
    }
}

pub struct VkDeviceFns {
    pub destroy_device: PFN_vkDestroyDevice,
    pub device_wait_idle: PFN_vkDeviceWaitIdle,
    pub get_device_queue: PFN_vkGetDeviceQueue,
    pub queue_wait_idle: PFN_vkQueueWaitIdle,
    pub queue_submit2: PFN_vkQueueSubmit2,

    pub allocate_memory: PFN_vkAllocateMemory,
    pub free_memory: PFN_vkFreeMemory,
    pub map_memory: PFN_vkMapMemory,
    pub unmap_memory: PFN_vkUnmapMemory,
    pub map_memory2: Option<PFN_vkMapMemory2>,
    pub set_debug_utils_object_tag: Option<PFN_vkSetDebugUtilsObjectTagEXT>,
    pub unmap_memory2: Option<PFN_vkUnmapMemory2>,

    pub create_buffer: PFN_vkCreateBuffer,
    pub destroy_buffer: PFN_vkDestroyBuffer,
    pub get_buffer_memory_requirements: PFN_vkGetBufferMemoryRequirements,
    pub bind_buffer_memory: PFN_vkBindBufferMemory,
    pub get_buffer_device_address: PFN_vkGetBufferDeviceAddress,

    pub create_image: PFN_vkCreateImage,
    pub destroy_image: PFN_vkDestroyImage,
    pub get_image_memory_requirements: PFN_vkGetImageMemoryRequirements,
    pub get_image_sparse_memory_requirements: PFN_vkGetImageSparseMemoryRequirements,
    pub get_image_subresource_layout: PFN_vkGetImageSubresourceLayout,
    pub bind_image_memory: PFN_vkBindImageMemory,

    pub create_image_view: PFN_vkCreateImageView,
    pub destroy_image_view: PFN_vkDestroyImageView,

    pub create_sampler: PFN_vkCreateSampler,
    pub destroy_sampler: PFN_vkDestroySampler,

    pub create_semaphore: PFN_vkCreateSemaphore,
    pub destroy_semaphore: PFN_vkDestroySemaphore,
    pub wait_semaphores: PFN_vkWaitSemaphores,
    pub signal_semaphore: PFN_vkSignalSemaphore,
    pub get_semaphore_counter_value: PFN_vkGetSemaphoreCounterValue,

    pub create_fence: PFN_vkCreateFence,
    pub destroy_fence: PFN_vkDestroyFence,
    pub wait_for_fences: PFN_vkWaitForFences,
    pub reset_fences: PFN_vkResetFences,

    pub create_command_pool: PFN_vkCreateCommandPool,
    pub destroy_command_pool: PFN_vkDestroyCommandPool,
    pub reset_command_pool: PFN_vkResetCommandPool,
    pub allocate_command_buffers: PFN_vkAllocateCommandBuffers,
    pub free_command_buffers: PFN_vkFreeCommandBuffers,
    pub begin_command_buffer: PFN_vkBeginCommandBuffer,
    pub end_command_buffer: PFN_vkEndCommandBuffer,
    pub reset_command_buffer: PFN_vkResetCommandBuffer,

    pub create_descriptor_set_layout: PFN_vkCreateDescriptorSetLayout,
    pub destroy_descriptor_set_layout: PFN_vkDestroyDescriptorSetLayout,
    pub create_descriptor_pool: PFN_vkCreateDescriptorPool,
    pub destroy_descriptor_pool: PFN_vkDestroyDescriptorPool,
    pub allocate_descriptor_sets: PFN_vkAllocateDescriptorSets,
    pub update_descriptor_sets: PFN_vkUpdateDescriptorSets,
    pub cmd_bind_descriptor_sets: PFN_vkCmdBindDescriptorSets,
    pub create_pipeline_layout: PFN_vkCreatePipelineLayout,
    pub destroy_pipeline_layout: PFN_vkDestroyPipelineLayout,
    pub create_pipeline_cache: PFN_vkCreatePipelineCache,
    pub destroy_pipeline_cache: PFN_vkDestroyPipelineCache,
    pub get_pipeline_cache_data: PFN_vkGetPipelineCacheData,
    pub create_shader_module: PFN_vkCreateShaderModule,
    pub destroy_shader_module: PFN_vkDestroyShaderModule,
    pub create_compute_pipelines: PFN_vkCreateComputePipelines,
    pub create_graphics_pipelines: PFN_vkCreateGraphicsPipelines,
    pub destroy_pipeline: PFN_vkDestroyPipeline,

    pub cmd_pipeline_barrier2: PFN_vkCmdPipelineBarrier2,
    pub cmd_bind_pipeline: PFN_vkCmdBindPipeline,
    pub cmd_push_constants: PFN_vkCmdPushConstants,
    pub cmd_dispatch: PFN_vkCmdDispatch,
    pub cmd_blit_image2: PFN_vkCmdBlitImage2,
    pub cmd_begin_rendering: PFN_vkCmdBeginRendering,
    pub cmd_end_rendering: PFN_vkCmdEndRendering,
    pub cmd_clear_attachments: PFN_vkCmdClearAttachments,
    pub cmd_set_viewport: PFN_vkCmdSetViewport,
    pub cmd_set_scissor: PFN_vkCmdSetScissor,
    pub cmd_draw: PFN_vkCmdDraw,
    pub cmd_clear_color_image: PFN_vkCmdClearColorImage,
    pub cmd_copy_image_to_buffer2: PFN_vkCmdCopyImageToBuffer2,
    pub cmd_copy_buffer: PFN_vkCmdCopyBuffer,
    pub cmd_fill_buffer: PFN_vkCmdFillBuffer,
    pub cmd_copy_buffer_to_image2: PFN_vkCmdCopyBufferToImage2,
    pub cmd_copy_image2: PFN_vkCmdCopyImage2,
    pub cmd_update_buffer: PFN_vkCmdUpdateBuffer,

    pub create_query_pool: PFN_vkCreateQueryPool,
    pub destroy_query_pool: PFN_vkDestroyQueryPool,
    pub cmd_reset_query_pool: PFN_vkCmdResetQueryPool,
    pub reset_query_pool: Option<PFN_vkResetQueryPool>,
    pub cmd_write_timestamp2: PFN_vkCmdWriteTimestamp2,
    pub cmd_copy_query_pool_results: PFN_vkCmdCopyQueryPoolResults,
    pub get_query_pool_results: PFN_vkGetQueryPoolResults,

    pub get_descriptor_ext: Option<PFN_vkGetDescriptorEXT>,
    pub cmd_push_descriptor_set_khr: Option<PFN_vkCmdPushDescriptorSetKHR>,
    pub cmd_bind_index_buffer2_khr: Option<PFN_vkCmdBindIndexBuffer2KHR>,
    pub create_shaders_ext: Option<PFN_vkCreateShadersEXT>,
    pub destroy_shader_ext: Option<PFN_vkDestroyShaderEXT>,
    pub cmd_bind_shaders_ext: Option<PFN_vkCmdBindShadersEXT>,
    pub get_shader_binary_data_ext: Option<PFN_vkGetShaderBinaryDataEXT>,

    pub create_acceleration_structure_khr: Option<PFN_vkCreateAccelerationStructureKHR>,
    pub destroy_acceleration_structure_khr: Option<PFN_vkDestroyAccelerationStructureKHR>,
    pub get_acceleration_structure_build_sizes_khr:
        Option<PFN_vkGetAccelerationStructureBuildSizesKHR>,
    pub get_acceleration_structure_device_address_khr:
        Option<PFN_vkGetAccelerationStructureDeviceAddressKHR>,
    pub cmd_build_acceleration_structures_khr: Option<PFN_vkCmdBuildAccelerationStructuresKHR>,
    pub cmd_copy_acceleration_structure_khr: Option<PFN_vkCmdCopyAccelerationStructureKHR>,
    pub cmd_write_acceleration_structures_properties_khr:
        Option<PFN_vkCmdWriteAccelerationStructuresPropertiesKHR>,

    pub create_swapchain_khr: Option<PFN_vkCreateSwapchainKHR>,
    pub destroy_swapchain_khr: Option<PFN_vkDestroySwapchainKHR>,
    pub get_swapchain_images_khr: Option<PFN_vkGetSwapchainImagesKHR>,
    pub acquire_next_image_khr: Option<PFN_vkAcquireNextImageKHR>,
    pub queue_present_khr: Option<PFN_vkQueuePresentKHR>,
    pub wait_for_present_khr: Option<PFN_vkWaitForPresentKHR>,
    pub set_swapchain_present_timing_queue_size_ext: Option<PFN_vkSetSwapchainPresentTimingQueueSizeEXT>,
    pub get_past_presentation_timing_ext: Option<PFN_vkGetPastPresentationTimingEXT>,
    pub get_swapchain_timing_properties_ext: Option<PFN_vkGetSwapchainTimingPropertiesEXT>,
    pub get_swapchain_time_domain_properties_ext: Option<PFN_vkGetSwapchainTimeDomainPropertiesEXT>,
    pub get_calibrated_timestamps_khr: Option<PFN_vkGetCalibratedTimestampsKHR>,
    pub set_hdr_metadata_ext: Option<PFN_vkSetHdrMetadataEXT>,
    pub anti_lag_update_amd: Option<PFN_vkAntiLagUpdateAMD>,
}

impl VkDeviceFns {
    pub fn load(get_proc: PFN_vkGetDeviceProcAddr, device: VkDevice) -> Result<Self, String> {
        macro_rules! req {
            ($name:expr) => {
                unsafe { load_device_fn(get_proc, device, $name) }
                    .ok_or_else(|| format!("missing Vulkan device function {:?}", $name))?
            };
        }
        macro_rules! opt {
            ($name:expr) => {
                unsafe { load_device_fn(get_proc, device, $name) }
            };
        }
        let mut loaded = Self {
            destroy_device: req!(c"vkDestroyDevice"),
            device_wait_idle: req!(c"vkDeviceWaitIdle"),
            get_device_queue: req!(c"vkGetDeviceQueue"),
            queue_wait_idle: req!(c"vkQueueWaitIdle"),
            queue_submit2: req!(c"vkQueueSubmit2"),

            allocate_memory: req!(c"vkAllocateMemory"),
            free_memory: req!(c"vkFreeMemory"),
            map_memory: req!(c"vkMapMemory"),
            unmap_memory: req!(c"vkUnmapMemory"),
            map_memory2: opt!(c"vkMapMemory2").or_else(|| opt!(c"vkMapMemory2KHR")),
            set_debug_utils_object_tag: opt!(c"vkSetDebugUtilsObjectTagEXT"),
            unmap_memory2: opt!(c"vkUnmapMemory2").or_else(|| opt!(c"vkUnmapMemory2KHR")),

            create_buffer: req!(c"vkCreateBuffer"),
            destroy_buffer: req!(c"vkDestroyBuffer"),
            get_buffer_memory_requirements: req!(c"vkGetBufferMemoryRequirements"),
            bind_buffer_memory: req!(c"vkBindBufferMemory"),
            get_buffer_device_address: req!(c"vkGetBufferDeviceAddress"),

            create_image: req!(c"vkCreateImage"),
            destroy_image: req!(c"vkDestroyImage"),
            get_image_memory_requirements: req!(c"vkGetImageMemoryRequirements"),
            get_image_sparse_memory_requirements: req!(c"vkGetImageSparseMemoryRequirements"),
            get_image_subresource_layout: req!(c"vkGetImageSubresourceLayout"),
            bind_image_memory: req!(c"vkBindImageMemory"),

            create_image_view: req!(c"vkCreateImageView"),
            destroy_image_view: req!(c"vkDestroyImageView"),

            create_sampler: req!(c"vkCreateSampler"),
            destroy_sampler: req!(c"vkDestroySampler"),

            create_semaphore: req!(c"vkCreateSemaphore"),
            destroy_semaphore: req!(c"vkDestroySemaphore"),
            wait_semaphores: req!(c"vkWaitSemaphores"),
            signal_semaphore: req!(c"vkSignalSemaphore"),
            get_semaphore_counter_value: req!(c"vkGetSemaphoreCounterValue"),

            create_fence: req!(c"vkCreateFence"),
            destroy_fence: req!(c"vkDestroyFence"),
            wait_for_fences: req!(c"vkWaitForFences"),
            reset_fences: req!(c"vkResetFences"),

            create_command_pool: req!(c"vkCreateCommandPool"),
            destroy_command_pool: req!(c"vkDestroyCommandPool"),
            reset_command_pool: req!(c"vkResetCommandPool"),
            allocate_command_buffers: req!(c"vkAllocateCommandBuffers"),
            free_command_buffers: req!(c"vkFreeCommandBuffers"),
            begin_command_buffer: req!(c"vkBeginCommandBuffer"),
            end_command_buffer: req!(c"vkEndCommandBuffer"),
            reset_command_buffer: req!(c"vkResetCommandBuffer"),

            create_descriptor_set_layout: req!(c"vkCreateDescriptorSetLayout"),
            destroy_descriptor_set_layout: req!(c"vkDestroyDescriptorSetLayout"),
            create_descriptor_pool: req!(c"vkCreateDescriptorPool"),
            destroy_descriptor_pool: req!(c"vkDestroyDescriptorPool"),
            allocate_descriptor_sets: req!(c"vkAllocateDescriptorSets"),
            update_descriptor_sets: req!(c"vkUpdateDescriptorSets"),
            cmd_bind_descriptor_sets: req!(c"vkCmdBindDescriptorSets"),
            create_pipeline_layout: req!(c"vkCreatePipelineLayout"),
            destroy_pipeline_layout: req!(c"vkDestroyPipelineLayout"),
            create_pipeline_cache: req!(c"vkCreatePipelineCache"),
            destroy_pipeline_cache: req!(c"vkDestroyPipelineCache"),
            get_pipeline_cache_data: req!(c"vkGetPipelineCacheData"),
            create_shader_module: req!(c"vkCreateShaderModule"),
            destroy_shader_module: req!(c"vkDestroyShaderModule"),
            create_compute_pipelines: req!(c"vkCreateComputePipelines"),
            create_graphics_pipelines: req!(c"vkCreateGraphicsPipelines"),
            destroy_pipeline: req!(c"vkDestroyPipeline"),

            cmd_pipeline_barrier2: req!(c"vkCmdPipelineBarrier2"),
            cmd_bind_pipeline: req!(c"vkCmdBindPipeline"),
            cmd_push_constants: req!(c"vkCmdPushConstants"),
            cmd_dispatch: req!(c"vkCmdDispatch"),
            cmd_blit_image2: req!(c"vkCmdBlitImage2"),
            cmd_begin_rendering: req!(c"vkCmdBeginRendering"),
            cmd_end_rendering: req!(c"vkCmdEndRendering"),
            cmd_clear_attachments: req!(c"vkCmdClearAttachments"),
            cmd_set_viewport: req!(c"vkCmdSetViewport"),
            cmd_set_scissor: req!(c"vkCmdSetScissor"),
            cmd_draw: req!(c"vkCmdDraw"),
            cmd_clear_color_image: req!(c"vkCmdClearColorImage"),
            cmd_copy_image_to_buffer2: req!(c"vkCmdCopyImageToBuffer2"),
            cmd_copy_buffer: req!(c"vkCmdCopyBuffer"),
            cmd_fill_buffer: req!(c"vkCmdFillBuffer"),
            cmd_copy_buffer_to_image2: req!(c"vkCmdCopyBufferToImage2"),
            cmd_copy_image2: req!(c"vkCmdCopyImage2"),
            cmd_update_buffer: req!(c"vkCmdUpdateBuffer"),

            create_query_pool: req!(c"vkCreateQueryPool"),
            destroy_query_pool: req!(c"vkDestroyQueryPool"),
            cmd_reset_query_pool: req!(c"vkCmdResetQueryPool"),
            reset_query_pool: opt!(c"vkResetQueryPool"),
            cmd_write_timestamp2: req!(c"vkCmdWriteTimestamp2"),
            cmd_copy_query_pool_results: req!(c"vkCmdCopyQueryPoolResults"),
            get_query_pool_results: req!(c"vkGetQueryPoolResults"),

            get_descriptor_ext: opt!(c"vkGetDescriptorEXT"),
            cmd_push_descriptor_set_khr: opt!(c"vkCmdPushDescriptorSetKHR")
                .or_else(|| opt!(c"vkCmdPushDescriptorSet")),
            cmd_bind_index_buffer2_khr: opt!(c"vkCmdBindIndexBuffer2KHR")
                .or_else(|| opt!(c"vkCmdBindIndexBuffer2")),
            create_shaders_ext: opt!(c"vkCreateShadersEXT"),
            destroy_shader_ext: opt!(c"vkDestroyShaderEXT"),
            cmd_bind_shaders_ext: opt!(c"vkCmdBindShadersEXT"),
            get_shader_binary_data_ext: opt!(c"vkGetShaderBinaryDataEXT"),

            create_acceleration_structure_khr: opt!(c"vkCreateAccelerationStructureKHR"),
            destroy_acceleration_structure_khr: opt!(c"vkDestroyAccelerationStructureKHR"),
            get_acceleration_structure_build_sizes_khr: opt!(
                c"vkGetAccelerationStructureBuildSizesKHR"
            ),
            get_acceleration_structure_device_address_khr: opt!(
                c"vkGetAccelerationStructureDeviceAddressKHR"
            ),
            cmd_build_acceleration_structures_khr: opt!(c"vkCmdBuildAccelerationStructuresKHR"),
            cmd_copy_acceleration_structure_khr: opt!(c"vkCmdCopyAccelerationStructureKHR"),
            cmd_write_acceleration_structures_properties_khr: opt!(
                c"vkCmdWriteAccelerationStructuresPropertiesKHR"
            ),

            create_swapchain_khr: opt!(c"vkCreateSwapchainKHR"),
            destroy_swapchain_khr: opt!(c"vkDestroySwapchainKHR"),
            get_swapchain_images_khr: opt!(c"vkGetSwapchainImagesKHR"),
            acquire_next_image_khr: opt!(c"vkAcquireNextImageKHR"),
            queue_present_khr: opt!(c"vkQueuePresentKHR"),
            wait_for_present_khr: opt!(c"vkWaitForPresentKHR"),
            set_swapchain_present_timing_queue_size_ext: opt!(c"vkSetSwapchainPresentTimingQueueSizeEXT"),
            get_past_presentation_timing_ext: opt!(c"vkGetPastPresentationTimingEXT"),
            get_swapchain_timing_properties_ext: opt!(c"vkGetSwapchainTimingPropertiesEXT"),
            get_swapchain_time_domain_properties_ext: opt!(c"vkGetSwapchainTimeDomainPropertiesEXT"),
            get_calibrated_timestamps_khr: opt!(c"vkGetCalibratedTimestampsKHR")
                .or_else(|| opt!(c"vkGetCalibratedTimestampsEXT")),
            set_hdr_metadata_ext: opt!(c"vkSetHdrMetadataEXT"),
            anti_lag_update_amd: opt!(c"vkAntiLagUpdateAMD"),
        };
        crate::footprint::intercept(&mut loaded);
        Ok(loaded)
    }
}

pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FAULT_FEATURES_EXT: VkStructureType = 1_000_341_000;
pub const VK_STRUCTURE_TYPE_DEVICE_FAULT_COUNTS_EXT: VkStructureType = 1_000_341_001;
pub const VK_STRUCTURE_TYPE_DEVICE_FAULT_INFO_EXT: VkStructureType = 1_000_341_002;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDeviceFaultCountsEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub addressInfoCount: u32,
    pub vendorInfoCount: u32,
    pub vendorBinarySize: VkDeviceSize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkDeviceFaultAddressInfoEXT {
    pub addressType: u32,
    pub reportedAddress: u64,
    pub addressPrecision: VkDeviceSize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkDeviceFaultVendorInfoEXT {
    pub description: [c_char; 256],
    pub vendorFaultCode: u64,
    pub vendorFaultData: u64,
}

#[repr(C)]
pub struct VkDeviceFaultInfoEXT {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub description: [c_char; 256],
    pub pAddressInfos: *mut VkDeviceFaultAddressInfoEXT,
    pub pVendorInfos: *mut VkDeviceFaultVendorInfoEXT,
    pub pVendorBinaryData: *mut c_void,
}

pub type PFN_vkGetDeviceFaultInfoEXT =
    unsafe extern "system" fn(VkDevice, *mut VkDeviceFaultCountsEXT, *mut VkDeviceFaultInfoEXT) -> VkResult;


#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkQueryPoolCreateInfo {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub flags: VkFlags,
    pub queryType: u32,
    pub queryCount: u32,
    pub pipelineStatistics: VkFlags,
}

const _: () = assert!(size_of::<VkQueryPoolCreateInfo>() == 32);

pub type PFN_vkCreateQueryPool = unsafe extern "system" fn(
    VkDevice,
    *const VkQueryPoolCreateInfo,
    *const c_void,
    *mut VkQueryPool,
) -> VkResult;
pub type PFN_vkDestroyQueryPool =
    unsafe extern "system" fn(VkDevice, VkQueryPool, *const c_void);
pub type PFN_vkCmdResetQueryPool =
    unsafe extern "system" fn(VkCommandBuffer, VkQueryPool, u32, u32);
pub type PFN_vkResetQueryPool =
    unsafe extern "system" fn(VkDevice, VkQueryPool, u32, u32);
pub type PFN_vkCmdWriteTimestamp2 =
    unsafe extern "system" fn(VkCommandBuffer, VkFlags64, VkQueryPool, u32);
pub type PFN_vkCmdCopyQueryPoolResults = unsafe extern "system" fn(
    VkCommandBuffer,
    VkQueryPool,
    u32,
    u32,
    VkBuffer,
    VkDeviceSize,
    VkDeviceSize,
    VkFlags,
);
pub type PFN_vkGetQueryPoolResults = unsafe extern "system" fn(
    VkDevice,
    VkQueryPool,
    u32,
    u32,
    usize,
    *mut c_void,
    VkDeviceSize,
    VkFlags,
) -> VkResult;
pub type PFN_vkCmdUpdateBuffer = unsafe extern "system" fn(
    VkCommandBuffer,
    VkBuffer,
    VkDeviceSize,
    VkDeviceSize,
    *const c_void,
);


pub const VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET_ACCELERATION_STRUCTURE_KHR: VkStructureType =
    1_000_150_007;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR: VkStructureType =
    1_000_150_000;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_DEVICE_ADDRESS_INFO_KHR: VkStructureType =
    1_000_150_002;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_AABBS_DATA_KHR: VkStructureType =
    1_000_150_003;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_INSTANCES_DATA_KHR: VkStructureType =
    1_000_150_004;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR: VkStructureType =
    1_000_150_005;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR: VkStructureType = 1_000_150_006;
pub const VK_STRUCTURE_TYPE_COPY_ACCELERATION_STRUCTURE_INFO_KHR: VkStructureType = 1_000_150_010;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR: VkStructureType =
    1_000_150_013;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_PROPERTIES_KHR: VkStructureType =
    1_000_150_014;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR: VkStructureType = 1_000_150_017;
pub const VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR: VkStructureType =
    1_000_150_020;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR: VkStructureType = 1_000_348_013;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR:
    VkStructureType = 1_000_481_000;

pub const VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR: u32 = 0;
pub const VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR: u32 = 1;
pub const VK_ACCELERATION_STRUCTURE_TYPE_GENERIC_KHR: u32 = 2;

pub const VK_ACCELERATION_STRUCTURE_BUILD_TYPE_HOST_KHR: u32 = 0;
pub const VK_ACCELERATION_STRUCTURE_BUILD_TYPE_DEVICE_KHR: u32 = 1;
pub const VK_ACCELERATION_STRUCTURE_BUILD_TYPE_HOST_OR_DEVICE_KHR: u32 = 2;

pub const VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR: VkFlags = 0x0000_0001;
pub const VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR: VkFlags = 0x0000_0002;
pub const VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR: VkFlags = 0x0000_0004;
pub const VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_BUILD_BIT_KHR: VkFlags = 0x0000_0008;
pub const VK_BUILD_ACCELERATION_STRUCTURE_LOW_MEMORY_BIT_KHR: VkFlags = 0x0000_0010;
pub const VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_DATA_ACCESS_KHR: VkFlags = 0x0000_0800;

pub const VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR: u32 = 0;
pub const VK_BUILD_ACCELERATION_STRUCTURE_MODE_UPDATE_KHR: u32 = 1;

pub const VK_COPY_ACCELERATION_STRUCTURE_MODE_CLONE_KHR: u32 = 0;
pub const VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR: u32 = 1;

pub const VK_GEOMETRY_TYPE_TRIANGLES_KHR: u32 = 0;
pub const VK_GEOMETRY_TYPE_AABBS_KHR: u32 = 1;
pub const VK_GEOMETRY_TYPE_INSTANCES_KHR: u32 = 2;

pub const VK_GEOMETRY_OPAQUE_BIT_KHR: VkFlags = 0x0000_0001;
pub const VK_GEOMETRY_NO_DUPLICATE_ANY_HIT_INVOCATION_BIT_KHR: VkFlags = 0x0000_0002;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceRayTracingPositionFetchFeaturesKHR {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub rayTracingPositionFetch: VkBool32,
}

const _: () = assert!(size_of::<VkPhysicalDeviceRayTracingPositionFetchFeaturesKHR>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceAccelerationStructureFeaturesKHR {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub accelerationStructure: VkBool32,
    pub accelerationStructureCaptureReplay: VkBool32,
    pub accelerationStructureIndirectBuild: VkBool32,
    pub accelerationStructureHostCommands: VkBool32,
    pub descriptorBindingAccelerationStructureUpdateAfterBind: VkBool32,
}

const _: () = assert!(size_of::<VkPhysicalDeviceAccelerationStructureFeaturesKHR>() == 40);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceAccelerationStructurePropertiesKHR {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub maxGeometryCount: u64,
    pub maxInstanceCount: u64,
    pub maxPrimitiveCount: u64,
    pub maxPerStageDescriptorAccelerationStructures: u32,
    pub maxPerStageDescriptorUpdateAfterBindAccelerationStructures: u32,
    pub maxDescriptorSetAccelerationStructures: u32,
    pub maxDescriptorSetUpdateAfterBindAccelerationStructures: u32,
    pub minAccelerationStructureScratchOffsetAlignment: u32,
}

const _: () = assert!(size_of::<VkPhysicalDeviceAccelerationStructurePropertiesKHR>() == 64);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkPhysicalDeviceRayQueryFeaturesKHR {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub rayQuery: VkBool32,
}

const _: () = assert!(size_of::<VkPhysicalDeviceRayQueryFeaturesKHR>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub union VkDeviceOrHostAddressKHR {
    pub deviceAddress: VkDeviceAddress,
    pub hostAddress: *mut c_void,
}

const _: () = assert!(size_of::<VkDeviceOrHostAddressKHR>() == 8);

#[repr(C)]
#[derive(Clone, Copy)]
pub union VkDeviceOrHostAddressConstKHR {
    pub deviceAddress: VkDeviceAddress,
    pub hostAddress: *const c_void,
}

const _: () = assert!(size_of::<VkDeviceOrHostAddressConstKHR>() == 8);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkTransformMatrixKHR {
    pub matrix: [[f32; 4]; 3],
}

const _: () = assert!(size_of::<VkTransformMatrixKHR>() == 48);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureInstanceKHR {
    pub transform: VkTransformMatrixKHR,
    pub instanceCustomIndexAndMask: u32,
    pub instanceShaderBindingTableRecordOffsetAndFlags: u32,
    pub accelerationStructureReference: u64,
}

const _: () = assert!(size_of::<VkAccelerationStructureInstanceKHR>() == 64);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureGeometryTrianglesDataKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub vertexFormat: VkFormat,
    pub vertexData: VkDeviceOrHostAddressConstKHR,
    pub vertexStride: VkDeviceSize,
    pub maxVertex: u32,
    pub indexType: u32,
    pub indexData: VkDeviceOrHostAddressConstKHR,
    pub transformData: VkDeviceOrHostAddressConstKHR,
}

const _: () = assert!(size_of::<VkAccelerationStructureGeometryTrianglesDataKHR>() == 64);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureGeometryAabbsDataKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub data: VkDeviceOrHostAddressConstKHR,
    pub stride: VkDeviceSize,
}

const _: () = assert!(size_of::<VkAccelerationStructureGeometryAabbsDataKHR>() == 32);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureGeometryInstancesDataKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub arrayOfPointers: VkBool32,
    pub data: VkDeviceOrHostAddressConstKHR,
}

const _: () = assert!(size_of::<VkAccelerationStructureGeometryInstancesDataKHR>() == 32);

#[repr(C)]
#[derive(Clone, Copy)]
pub union VkAccelerationStructureGeometryDataKHR {
    pub triangles: VkAccelerationStructureGeometryTrianglesDataKHR,
    pub aabbs: VkAccelerationStructureGeometryAabbsDataKHR,
    pub instances: VkAccelerationStructureGeometryInstancesDataKHR,
}

const _: () = assert!(size_of::<VkAccelerationStructureGeometryDataKHR>() == 64);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureGeometryKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub geometryType: u32,
    pub geometry: VkAccelerationStructureGeometryDataKHR,
    pub flags: VkFlags,
}

const _: () = assert!(size_of::<VkAccelerationStructureGeometryKHR>() == 96);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureBuildGeometryInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub r#type: u32,
    pub flags: VkFlags,
    pub mode: u32,
    pub srcAccelerationStructure: VkAccelerationStructureKHR,
    pub dstAccelerationStructure: VkAccelerationStructureKHR,
    pub geometryCount: u32,
    pub pGeometries: *const VkAccelerationStructureGeometryKHR,
    pub ppGeometries: *const *const VkAccelerationStructureGeometryKHR,
    pub scratchData: VkDeviceOrHostAddressKHR,
}

const _: () = assert!(size_of::<VkAccelerationStructureBuildGeometryInfoKHR>() == 80);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkAccelerationStructureBuildRangeInfoKHR {
    pub primitiveCount: u32,
    pub primitiveOffset: u32,
    pub firstVertex: u32,
    pub transformOffset: u32,
}

const _: () = assert!(size_of::<VkAccelerationStructureBuildRangeInfoKHR>() == 16);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureBuildSizesInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *mut c_void,
    pub accelerationStructureSize: VkDeviceSize,
    pub updateScratchSize: VkDeviceSize,
    pub buildScratchSize: VkDeviceSize,
}

const _: () = assert!(size_of::<VkAccelerationStructureBuildSizesInfoKHR>() == 40);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureCreateInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub createFlags: VkFlags,
    pub buffer: VkBuffer,
    pub offset: VkDeviceSize,
    pub size: VkDeviceSize,
    pub r#type: u32,
    pub deviceAddress: VkDeviceAddress,
}

const _: () = assert!(size_of::<VkAccelerationStructureCreateInfoKHR>() == 64);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkAccelerationStructureDeviceAddressInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub accelerationStructure: VkAccelerationStructureKHR,
}

const _: () = assert!(size_of::<VkAccelerationStructureDeviceAddressInfoKHR>() == 24);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkCopyAccelerationStructureInfoKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub src: VkAccelerationStructureKHR,
    pub dst: VkAccelerationStructureKHR,
    pub mode: u32,
}

const _: () = assert!(size_of::<VkCopyAccelerationStructureInfoKHR>() == 40);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkWriteDescriptorSetAccelerationStructureKHR {
    pub sType: VkStructureType,
    pub pNext: *const c_void,
    pub accelerationStructureCount: u32,
    pub pAccelerationStructures: *const VkAccelerationStructureKHR,
}

const _: () = assert!(size_of::<VkWriteDescriptorSetAccelerationStructureKHR>() == 32);

pub type PFN_vkCreateAccelerationStructureKHR = unsafe extern "system" fn(
    VkDevice,
    *const VkAccelerationStructureCreateInfoKHR,
    *const c_void,
    *mut VkAccelerationStructureKHR,
) -> VkResult;
pub type PFN_vkDestroyAccelerationStructureKHR =
    unsafe extern "system" fn(VkDevice, VkAccelerationStructureKHR, *const c_void);
pub type PFN_vkGetAccelerationStructureBuildSizesKHR = unsafe extern "system" fn(
    VkDevice,
    u32,
    *const VkAccelerationStructureBuildGeometryInfoKHR,
    *const u32,
    *mut VkAccelerationStructureBuildSizesInfoKHR,
);
pub type PFN_vkGetAccelerationStructureDeviceAddressKHR = unsafe extern "system" fn(
    VkDevice,
    *const VkAccelerationStructureDeviceAddressInfoKHR,
) -> VkDeviceAddress;
pub type PFN_vkCmdBuildAccelerationStructuresKHR = unsafe extern "system" fn(
    VkCommandBuffer,
    u32,
    *const VkAccelerationStructureBuildGeometryInfoKHR,
    *const *const VkAccelerationStructureBuildRangeInfoKHR,
);
pub type PFN_vkCmdCopyAccelerationStructureKHR = unsafe extern "system" fn(
    VkCommandBuffer,
    *const VkCopyAccelerationStructureInfoKHR,
);
pub type PFN_vkCmdWriteAccelerationStructuresPropertiesKHR = unsafe extern "system" fn(
    VkCommandBuffer,
    u32,
    *const VkAccelerationStructureKHR,
    u32,
    VkQueryPool,
    u32,
);
