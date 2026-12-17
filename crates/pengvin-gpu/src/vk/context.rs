
use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::sync::{Arc, OnceLock};
use pengvin_probe::{Mutex, MutexGuard};

use super::VkError;
use super::descriptors::DescriptorExtractor;
use super::arena::{self, Arena};
use super::host::{ArenaFacts, ProviderChoice, QueueFacts, Refusal};
use super::ffi::*;
use super::feed::{self, Dirty, Feed, VkCopies};
use super::provider::{ArenaMemory, Driver, Provider};
use pengvin_linux::mem::dirty::Faults;

fn missing_feature(
    vk13: &VkPhysicalDeviceVulkan13Features,
    vk12: &VkPhysicalDeviceVulkan12Features,
    core: &VkPhysicalDeviceFeatures,
) -> Option<&'static str> {
    [
        ("synchronization2", vk13.synchronization2),
        ("dynamicRendering", vk13.dynamicRendering),
        ("timelineSemaphore", vk12.timelineSemaphore),
        ("bufferDeviceAddress", vk12.bufferDeviceAddress),
        ("maintenance4", vk13.maintenance4),
        ("shaderStorageImageReadWithoutFormat", core.shaderStorageImageReadWithoutFormat),
        ("shaderStorageImageWriteWithoutFormat", core.shaderStorageImageWriteWithoutFormat),
        ("shaderFloat64", core.shaderFloat64),
    ]
    .into_iter()
    .find_map(|(name, supported)| (supported == 0).then_some(name))
}

fn missing_draw_feature(
    shader_object: &VkPhysicalDeviceShaderObjectFeaturesEXT,
    depth_clip: &VkPhysicalDeviceOneFeature,
) -> Option<(&'static str, &'static str)> {
    [
        (("shaderObject", "VK_EXT_shader_object"), shader_object.shaderObject),
        (("depthClipEnable", "VK_EXT_depth_clip_enable"), depth_clip.enabled),
    ]
    .into_iter()
    .find_map(|(name, supported)| (supported == 0).then_some(name))
}

const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_CLIP_ENABLE_FEATURES_EXT: VkStructureType = 1_000_102_000;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_OBJECT_PROPERTIES_EXT: VkStructureType = 1_000_482_001;

#[repr(C)]
#[allow(non_snake_case)]
struct VkPhysicalDeviceShaderObjectPropertiesEXT {
    sType: VkStructureType,
    pNext: *mut c_void,
    shaderBinaryUUID: [u8; 16],
    shaderBinaryVersion: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct VkExtensions {
    pub descriptor_buffer: bool,
    pub mutable_descriptor_type: bool,
    pub extended_dynamic_state3: bool,
    pub shader_object: bool,
    pub mesh_shader: bool,
    pub push_descriptor: bool,
    pub xefg: Option<[u32; 2]>,
    pub maintenance5: bool,
    pub swapchain: bool,
    pub present_wait: bool,
    pub present_timing: bool,
    /// VK_EXT_present_timing's presents at an absolute time: frames carry the refresh they are aimed at.
    pub present_at_time: bool,
    pub calibrated_timestamps: bool,
    /// VK_AMD_anti_lag is enabled: whenever the card offers it, so the menu can switch Anti-Lag 2 while the title runs.
    pub anti_lag: bool,
    pub surface_capabilities2: bool,
    pub surface: bool,
    pub hdr_metadata: bool,
    pub external_memory: bool,
    pub external_semaphore: bool,
    pub device_address_commands: bool,
    pub buffer_marker: bool,
    pub unified_image_layouts: bool,
    pub fragment_shader_barycentric: bool,
    pub shader_stencil_export: bool,
    pub compute_derivative_groups: [bool; 2],
    pub image_view_min_lod: bool,
    pub conservative_rasterization: bool,
    pub image_alignment_4k: bool,
    pub shader_module_identifier: bool,
    pub shader_clock: bool,
    pub maintenance8: bool,
    pub device_fault: bool,
    pub memory_budget: bool,
    pub conditional_rendering: bool,
    pub fp8_cooperative_matrix: bool,
    pub dlss_dot2: bool,
    pub acceleration_structure: bool,
    pub ray_query: bool,
    pub ray_tracing_position_fetch: bool,
    pub memory_priority: bool,
}

#[derive(Clone)]
pub struct VkQueueHandle {
    family: u32,
    index: u32,
    queue: Arc<Mutex<VkQueue>>,
}

impl VkQueueHandle {
    pub fn family(&self) -> u32 {
        self.family
    }

    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn lock(&self) -> MutexGuard<'_, VkQueue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn submit2(
        &self,
        ctx: &VkContext,
        submits: &[VkSubmitInfo2],
        fence: VkFence,
    ) -> Result<(), VkError> {
        let q = self.lock();
        let res = if ctx.is_graphics_queue(self.family, self.index) && super::anti_lag::pacer_active() {
            unsafe { super::frame_pacer::submit2(ctx, *q, submits, fence) }
        } else {
            unsafe { (ctx.dev.queue_submit2)(*q, submits.len() as u32, submits.as_ptr(), fence) }
        };
        if res == VK_SUCCESS {
            crate::vk::probe::submitted_batches(*q, self.family, self.index, submits);
        }
        VkError::check("vkQueueSubmit2", res)
    }

    pub fn wait_idle(&self, ctx: &VkContext) -> Result<(), VkError> {
        let q = self.lock();
        let res = unsafe { (ctx.dev.queue_wait_idle)(*q) };
        VkError::check("vkQueueWaitIdle", res)
    }
}

pub struct VkBufferAlloc {
    pub buffer: VkBuffer,
    pub memory: VkDeviceMemory,
    pub size: u64,
    pub device_address: VkDeviceAddress,
    pub mapped: *mut u8,
}

// SAFETY: Managed explicitly by callers with Vulkan synchronization.
unsafe impl Send for VkBufferAlloc {}
unsafe impl Sync for VkBufferAlloc {}

#[derive(Clone, Copy, Debug)]
pub struct DescriptorIndexing {
    pub sampled_image_update_after_bind: bool,
    pub storage_image_update_after_bind: bool,
    pub update_unused_while_pending: bool,
    pub partially_bound: bool,
    pub storage_image_multisample: bool,
    pub image_cube_array: bool,
    pub runtime_descriptor_array: bool,
    pub sampled_image_dynamic_indexing: bool,
    pub storage_image_dynamic_indexing: bool,
    pub sampled_image_non_uniform_indexing: bool,
    pub storage_image_non_uniform_indexing: bool,
    pub image_gather_extended: bool,
    pub resource_min_lod: bool,
    pub limits: VkPhysicalDeviceDescriptorIndexingProperties,
}

#[derive(Clone, Copy, Debug)]
pub struct UmFeatures {
    pub rect_list: u32,
    pub memory_wait: bool,
    pub gfx_version: u32,
    /// The driver answers `vkCmdSetQuadMaskPENGVIN`.
    pub quad_mask: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct UmCaps {
    pub abi: Option<u32>,
    pub features: Option<UmFeatures>,
    pub native_mix_f16: bool,
    pub timestamp: bool,
    pub give_pages: bool,
    pub bvh64: bool,
    pub low_half_structures: bool,
    pub smem_shadow_bit: u64,
}

impl UmCaps {
    pub const NONE: Self = Self {
        abi: None,
        features: None,
        native_mix_f16: false,
        timestamp: false,
        give_pages: false,
        bvh64: false,
        low_half_structures: false,
        smem_shadow_bit: 0,
    };

    pub fn read(answer: UnifiedMemoryFacts) -> Result<Self, VkError> {
        match answer {
            UnifiedMemoryFacts::NoCall => Ok(Self::NONE),
            UnifiedMemoryFacts::OtherAbi { driver } => Err(VkError::Unsupported(format!(
                "the card driver answers unified-memory ABI {driver}, this build speaks {VK_UNIFIED_MEMORY_ABI_VERSION_PENGVIN}: \
                 build RADV from this tree's patches/mesa.patch (#1191)"
            ))),
            UnifiedMemoryFacts::Facts(f) => Ok(Self {
                abi: Some(f.abiVersion),
                features: (f.rectList != 0).then_some(UmFeatures {
                    rect_list: f.rectList,
                    memory_wait: f.memoryWait != 0,
                    gfx_version: f.gfxVersion,
                    quad_mask: false,
                }),
                native_mix_f16: f.nativeMixF16 != 0,
                timestamp: f.timestamp != 0,
                give_pages: f.givePages != 0,
                bvh64: f.bvh64 != 0,
                low_half_structures: f.lowHalfStructures != 0,
                smem_shadow_bit: f.smemShadowBit,
            }),
        }
    }

    pub fn line(&self, driver_id: u32) -> String {
        match self.abi {
            Some(abi) => format!(
                "unified memory caps: from vkGetUnifiedMemoryFactsPENGVIN abi {abi}: gfx {:#06x}, smem shadow {}, native mix f16 {}, timestamp {}, give pages {}, bvh64 {}, low half structures {}",
                self.features.map_or(0, |f| f.gfx_version),
                match self.smem_shadow_bit {
                    0 => "none".to_string(),
                    bit => format!("bit {}", bit.trailing_zeros()),
                },
                self.native_mix_f16,
                self.timestamp,
                self.give_pages,
                self.bvh64,
                self.low_half_structures,
            ),
            None if driver_id == VK_DRIVER_ID_MESA_RADV => "unified memory caps: none: this RADV has no vkGetUnifiedMemoryFactsPENGVIN, \
                 so it is not built from this tree's patches/mesa.patch"
                .to_string(),
            None => "unified memory caps: none: the driver has no vkGetUnifiedMemoryFactsPENGVIN (a stock driver)".to_string(),
        }
    }
}

fn um_caps_for(answer: UnifiedMemoryFacts, arena_asked: bool) -> Result<UmCaps, VkError> {
    match UmCaps::read(answer) {
        Err(_) if arena_asked => Ok(UmCaps::NONE),
        caps => caps,
    }
}

pub struct VkContext {
    pub lib: VulkanLibrary,
    pub instance: VkInstance,
    pub physical_device: VkPhysicalDevice,
    pub device: VkDevice,
    pub inst: VkInstanceFns,
    pub dev: VkDeviceFns,

    pub api_version: u32,
    pub device_name: String,
    /// The selected physical device's `VkPhysicalDeviceProperties::vendorID`.
    pub vendor_id: u32,
    pub(super) pci_address: Option<[u32; 4]>,
    pub extensions: VkExtensions,
    pub hdr10_colorspace: bool,
    pub subgroup_size_control: bool,
    pub compute_full_subgroups: bool,
    pub vulkan_memory_model: bool,
    pub subgroup_size_props: VkPhysicalDeviceSubgroupSizeControlProperties,
    pub memory_properties: VkPhysicalDeviceMemoryProperties,
    pub format_support: super::image::FormatSupport,
    pub sparse_images: bool,
    pub driver_id: u32,
    pub shader_rounding_mode_rtz_f16: bool,
    pub f32_denormals: super::host::F32Denormals,
    pub max_compute_lds: u32,
    pub max_mesh_lds: u32,
    pub(crate) mesh_grid_limits: bool,
    pub max_task_lds: u32,
    pub descriptor_buffer_props: VkPhysicalDeviceDescriptorBufferPropertiesEXT,
    pub descriptor_indexing: DescriptorIndexing,
    pub top_levels_update_after_bind: bool,
    pub acceleration_structure_props: VkPhysicalDeviceAccelerationStructurePropertiesKHR,
    pub timestamp_period_ns: f32,
    pub graphics_timestamp_valid_bits: u32,
    pub compute_timestamp_valid_bits: u32,
    pub host_query_reset: bool,
    pub max_sampler_lod_bias: f32,
    pub storage_int16: bool,
    pub geometry_shader: bool,
    pub tessellation_shader: bool,
    pub task_shader: bool,
    pub shader_binary_uuid: [u8; 16],
    pub shader_binary_version: u32,
    pub sampler_filter_minmax: bool,
    pub filter_minmax_image_component_mapping: bool,

    graphics_queue: VkQueueHandle,
    compute_queue: VkQueueHandle,
    transfer_queue: VkQueueHandle,
    lanes: Vec<VkQueueHandle>,
    urgent_lane: Option<usize>,
    framegen_present: Option<VkQueueHandle>,
    framegen_acquire: Option<VkQueueHandle>,
    pub shared_families: Vec<u32>,
    sparse_queue: Option<VkQueueHandle>,
    title_provider: Result<Provider, Refusal>,
    arena_facts: Option<ArenaFacts>,

    pipeline_cache: VkPipelineCache,
    descriptors: DescriptorExtractor,
    um_anchor: OnceLock<Result<VkDeviceMemory, VkError>>,
    um_caps: UmCaps,
    host: OnceLock<super::host::Host>,
}

// SAFETY: All non-thread-safe Vulkan handles (queues, descriptor sampler cache, um_anchor)
// are guarded by Mutex / OnceLock. Device/Instance handles are thread-safe per Vulkan spec.
unsafe impl Send for VkContext {}
unsafe impl Sync for VkContext {}

pub(crate) fn wait_gpu(timeout_ns: u64, why: &'static str, mut wait: impl FnMut(u64) -> VkResult) -> VkResult {
    let unbounded = timeout_ns == u64::MAX;
    let interval = if unbounded { 500_000_000 } else { timeout_ns };
    loop {
        let res = wait(interval);
        if res == VK_TIMEOUT && unbounded {
            continue;
        }
        if res == VK_ERROR_DEVICE_LOST {
            crate::d3d12x::report_failure(why, true);
        }
        return res;
    }
}

impl VkContext {
    pub fn global() -> Result<&'static VkContext, VkError> {
        static GLOBAL: OnceLock<Result<VkContext, VkError>> = OnceLock::new();
        let created = GLOBAL.get_or_init(Self::create);
        match created {
            Ok(ctx) => Ok(ctx),
            Err(e) => Err(e.clone()),
        }
    }

    pub fn create() -> Result<Self, VkError> {
        let lib = VulkanLibrary::load().map_err(VkError::Loader)?;

        let mut instance_api = VK_API_VERSION_1_3;
        if let Some(enum_ver) = unsafe {
            lib.load_instance_fn::<PFN_vkEnumerateInstanceVersion>(0, c"vkEnumerateInstanceVersion")
        } {
            let mut v = 0u32;
            if unsafe { enum_ver(&mut v) } == VK_SUCCESS {
                instance_api = v;
            }
        }
        if instance_api < VK_API_VERSION_1_3 {
            return Err(VkError::Unsupported(format!(
                "Vulkan 1.3+ required, loader reports {}.{}.{}",
                (instance_api >> 22) & 0x7f,
                (instance_api >> 12) & 0x3ff,
                instance_api & 0xfff
            )));
        }
        let requested_api = if instance_api >= VK_API_VERSION_1_4 {
            VK_API_VERSION_1_4
        } else {
            VK_API_VERSION_1_3
        };

        let avail_inst_exts = enumerate_instance_extensions(&lib)?;
        let mut enabled_inst_exts: Vec<*const c_char> = Vec::new();
        let has_surface = avail_inst_exts.contains("VK_KHR_surface");
        let hdr_requested = crate::settings::settings().hdr.on;
        let hdr10_colorspace =
            hdr_requested && avail_inst_exts.contains("VK_EXT_swapchain_colorspace");
        if has_surface {
            enabled_inst_exts.push(c"VK_KHR_surface".as_ptr());
        }
        if hdr10_colorspace {
            enabled_inst_exts.push(c"VK_EXT_swapchain_colorspace".as_ptr());
        }
        if has_surface && avail_inst_exts.contains("VK_KHR_xcb_surface") {
            enabled_inst_exts.push(c"VK_KHR_xcb_surface".as_ptr());
        }
        let surface_capabilities2 = has_surface && avail_inst_exts.contains("VK_KHR_get_surface_capabilities2");
        if surface_capabilities2 {
            enabled_inst_exts.push(c"VK_KHR_get_surface_capabilities2".as_ptr());
        }
        if has_surface && avail_inst_exts.contains("VK_KHR_wayland_surface") {
            enabled_inst_exts.push(c"VK_KHR_wayland_surface".as_ptr());
        }
        if avail_inst_exts.contains("VK_EXT_debug_utils") {
            enabled_inst_exts.push(c"VK_EXT_debug_utils".as_ptr());
        }
        // Serial build (run34 D0fix): VK_KHR_get_physical_device_properties2
        // must be instance-enabled or RADV returns zeroed props2 pNext structs
        // (probed by run104 attempts A/B: PCI read 0000:00:00.0 for every
        // candidate; with it enabled, [2]=0000:55:00.0 [3]=0000:58:00.0).
        // VK_EXT_pci_bus_info itself is a device extension on this loader.
        if avail_inst_exts.contains("VK_KHR_get_physical_device_properties2") {
            enabled_inst_exts.push(c"VK_KHR_get_physical_device_properties2".as_ptr());
        }
        // Serial build (run34 D0fix2): multi-die selection needs the full
        // enumeration - VK_LAYER_MESA_device_select otherwise presents only
        // the boot GPU to this instance (probed: enum_count 1 vs 6 with
        // NODEVICE_SELECT=1; 58:00.0 then matches). Scoped to env-set runs.
        if std::env::var_os("PENGVIN_GPU_PCI").is_some_and(|v| !v.is_empty()) {
            unsafe { std::env::set_var("NODEVICE_SELECT", "1") };
        }

        let create_instance: PFN_vkCreateInstance = unsafe {
            lib.load_instance_fn(0, c"vkCreateInstance")
                .ok_or_else(|| VkError::Loader("missing vkCreateInstance".into()))?
        };

        let app_info = VkApplicationInfo {
            sType: VK_STRUCTURE_TYPE_APPLICATION_INFO,
            pNext: std::ptr::null(),
            pApplicationName: c"PengVIn".as_ptr(),
            applicationVersion: 1,
            pEngineName: c"pengvin-gpu".as_ptr(),
            engineVersion: 1,
            apiVersion: requested_api,
        };
        // NVIDIA's frame generation runs its kernels through the nvxrt layer, taken only when it is asked for.
        let dlssg_layer = super::dlssg::instance_layer(&lib).map(CStr::as_ptr);
        let mut inst_info = VkInstanceCreateInfo {
            sType: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            pApplicationInfo: &app_info,
            enabledLayerCount: u32::from(dlssg_layer.is_some()),
            ppEnabledLayerNames: dlssg_layer.as_ref().map_or(std::ptr::null(), |l| l as *const *const c_char),
            enabledExtensionCount: enabled_inst_exts.len() as u32,
            ppEnabledExtensionNames: enabled_inst_exts.as_ptr(),
        };
        let mut instance: VkInstance = 0;
        let mut res = unsafe { create_instance(&inst_info, std::ptr::null(), &mut instance) };
        if res != VK_SUCCESS && dlssg_layer.is_some() {
            super::dlssg::nv_unavailable(&format!("vkCreateInstance with nvxrt failed ({res})"));
            inst_info.enabledLayerCount = 0;
            inst_info.ppEnabledLayerNames = std::ptr::null();
            instance = 0;
            res = unsafe { create_instance(&inst_info, std::ptr::null(), &mut instance) };
        }
        VkError::check("vkCreateInstance", res)?;

        let inst = VkInstanceFns::load(&lib, instance).map_err(VkError::Loader)?;

        let (physical_device, props) = select_physical_device(instance, &inst)?;
        let device_name = c_bytes_to_string(&props.deviceName);
        let api_version = props.apiVersion.min(requested_api);
        if api_version < VK_API_VERSION_1_3 {
            unsafe { (inst.destroy_instance)(instance, std::ptr::null()) };
            return Err(VkError::Unsupported(format!(
                "{device_name}: Vulkan 1.3+ required"
            )));
        }
        super::report_physical_device(props.vendorID, props.deviceID, &device_name);

        let mut memory_properties: VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        unsafe {
            (inst.get_physical_device_memory_properties)(physical_device, &mut memory_properties)
        };
        crate::footprint::memory_types(&memory_properties);

        let format_support = super::image::FormatSupport::probe(&inst, physical_device);
        super::image::set_format_support(format_support);

        let avail_dev_exts = enumerate_device_extensions(physical_device, &inst)?;

        let want_as = avail_dev_exts.contains("VK_KHR_acceleration_structure")
            && avail_dev_exts.contains("VK_KHR_deferred_host_operations");
        let want_rq = want_as && avail_dev_exts.contains("VK_KHR_ray_query");
        let want_pos_fetch =
            want_as && avail_dev_exts.contains("VK_KHR_ray_tracing_position_fetch");

        let mut as_props: VkPhysicalDeviceAccelerationStructurePropertiesKHR =
            unsafe { std::mem::zeroed() };
        as_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_PROPERTIES_KHR;
        let mut props_next: *mut c_void = std::ptr::null_mut();
        let has_pci_bus_info = avail_dev_exts.contains("VK_EXT_pci_bus_info");
        let mut pci_props: VkPhysicalDevicePCIBusInfoPropertiesEXT = unsafe { std::mem::zeroed() };
        if has_pci_bus_info {
            pci_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT;
            props_next = (&raw mut pci_props).cast();
        }
        let mut minmax_props = VkPhysicalDeviceSamplerFilterMinmaxProperties {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SAMPLER_FILTER_MINMAX_PROPERTIES,
            pNext: props_next,
            filterMinmaxSingleComponentFormats: VK_FALSE,
            filterMinmaxImageComponentMapping: VK_FALSE,
        };
        props_next = (&raw mut minmax_props).cast();
        if want_as {
            as_props.pNext = props_next;
            props_next = (&raw mut as_props).cast();
        }
        let mut align_props = VkPhysicalDeviceImageAlignmentControlPropertiesMESA {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_ALIGNMENT_CONTROL_PROPERTIES_MESA,
            pNext: std::ptr::null_mut(),
            supportedImageAlignmentMask: 0,
        };
        if avail_dev_exts.contains("VK_MESA_image_alignment_control") {
            align_props.pNext = props_next;
            props_next = (&raw mut align_props).cast();
        }
        let mut desc_buf_props: VkPhysicalDeviceDescriptorBufferPropertiesEXT =
            unsafe { std::mem::zeroed() };
        desc_buf_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_BUFFER_PROPERTIES_EXT;
        if avail_dev_exts.contains("VK_EXT_descriptor_buffer") {
            desc_buf_props.pNext = props_next;
            props_next = (&raw mut desc_buf_props).cast();
        }
        let mut float_controls_props: VkPhysicalDeviceFloatControlsProperties =
            unsafe { std::mem::zeroed() };
        float_controls_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FLOAT_CONTROLS_PROPERTIES;
        float_controls_props.pNext = props_next;
        props_next = (&raw mut float_controls_props).cast();
        let mut mesh_shader_props: VkPhysicalDeviceMeshShaderPropertiesEXT =
            unsafe { std::mem::zeroed() };
        mesh_shader_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_PROPERTIES_EXT;
        if avail_dev_exts.contains("VK_EXT_mesh_shader") {
            mesh_shader_props.pNext = props_next;
            props_next = (&raw mut mesh_shader_props).cast();
        }
        let mut shader_object_props = VkPhysicalDeviceShaderObjectPropertiesEXT {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_OBJECT_PROPERTIES_EXT,
            pNext: std::ptr::null_mut(),
            shaderBinaryUUID: [0; 16],
            shaderBinaryVersion: 0,
        };
        if avail_dev_exts.contains("VK_EXT_shader_object") {
            shader_object_props.pNext = props_next;
            props_next = (&raw mut shader_object_props).cast();
        }
        let mut driver_props: VkPhysicalDeviceDriverProperties = unsafe { std::mem::zeroed() };
        driver_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES;
        driver_props.pNext = props_next;
        props_next = (&raw mut driver_props).cast();
        let mut indexing_props: VkPhysicalDeviceDescriptorIndexingProperties =
            unsafe { std::mem::zeroed() };
        indexing_props.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_PROPERTIES;
        indexing_props.pNext = props_next;
        props_next = (&raw mut indexing_props).cast();
        let mut subgroup_size_props: VkPhysicalDeviceSubgroupSizeControlProperties =
            unsafe { std::mem::zeroed() };
        subgroup_size_props.sType =
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_SIZE_CONTROL_PROPERTIES;
        subgroup_size_props.pNext = props_next;
        let mut props2 = VkPhysicalDeviceProperties2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
            pNext: (&raw mut subgroup_size_props).cast(),
            properties: unsafe { std::mem::zeroed() },
        };
        unsafe { (inst.get_physical_device_properties2)(physical_device, &mut props2) };
        let pci_address = has_pci_bus_info.then_some([pci_props.pciDomain, pci_props.pciBus, pci_props.pciDevice, pci_props.pciFunction]);
        let timestamp_period_ns = f32::from_bits(props.limitsAndSparse[53] as u32);
        // `VkPhysicalDeviceLimits::maxComputeSharedMemorySize` is at byte offset 216 (u64 index 27, low 32 bits).
        let max_compute_lds = props.limitsAndSparse[27] as u32;
        // `VkPhysicalDeviceLimits::maxSamplerLodBias` is at byte offset 268 (u64 index 33, high 32 bits).
        let max_sampler_lod_bias = f32::from_bits((props.limitsAndSparse[33] >> 32) as u32);

        let mut q_vk11: VkPhysicalDeviceVulkan11Features = unsafe { std::mem::zeroed() };
        q_vk11.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES;
        let mut q_vk12: VkPhysicalDeviceVulkan12Features = unsafe { std::mem::zeroed() };
        q_vk12.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES;
        let mut q_vk13: VkPhysicalDeviceVulkan13Features = unsafe { std::mem::zeroed() };
        q_vk13.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES;

        let mut mutable = VkPhysicalDeviceOneFeature {
            sType: 1_000_351_000,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_desc_buf: VkPhysicalDeviceDescriptorBufferFeaturesEXT =
            unsafe { std::mem::zeroed() };
        q_desc_buf.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_BUFFER_FEATURES_EXT;
        let mut q_eds3: VkPhysicalDeviceExtendedDynamicState3FeaturesEXT =
            unsafe { std::mem::zeroed() };
        q_eds3.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_3_FEATURES_EXT;
        let mut q_shader_obj: VkPhysicalDeviceShaderObjectFeaturesEXT =
            unsafe { std::mem::zeroed() };
        q_shader_obj.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_OBJECT_FEATURES_EXT;
        // depthClipEnable alone; `second` is past the driver's struct and stays zero.
        let mut q_depth_clip = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_CLIP_ENABLE_FEATURES_EXT,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_mesh: VkPhysicalDeviceMeshShaderFeaturesEXT = unsafe { std::mem::zeroed() };
        q_mesh.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT;
        let mut q_maint5: VkPhysicalDeviceMaintenance5FeaturesKHR = unsafe { std::mem::zeroed() };
        q_maint5.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_5_FEATURES_KHR;

        let mut q_cond = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CONDITIONAL_RENDERING_FEATURES_EXT,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_addr_cmds = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEVICE_ADDRESS_COMMANDS_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_unified = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_UNIFIED_IMAGE_LAYOUTS_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_maint8 = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_8_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_fault = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FAULT_FEATURES_EXT,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_clock = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_CLOCK_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_present_id = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_ID_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_present_wait = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_WAIT_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_present_id2 = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_ID_2_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_present_timing = VkPhysicalDevicePresentTimingFeaturesEXT {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_TIMING_FEATURES_EXT,
            pNext: std::ptr::null_mut(),
            presentTiming: 0,
            presentAtAbsoluteTime: 0,
            presentAtRelativeTime: 0,
        };
        let mut q_anti_lag = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ANTI_LAG_FEATURES_AMD,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_module_id = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_MODULE_IDENTIFIER_FEATURES_EXT,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_bary = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FRAGMENT_SHADER_BARYCENTRIC_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_derivatives = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COMPUTE_SHADER_DERIVATIVES_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_min_lod = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_align = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_ALIGNMENT_CONTROL_FEATURES_MESA,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };

        let mut q_coop = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_COOPERATIVE_MATRIX_FEATURES_KHR,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_float8 = VkPhysicalDeviceOneFeature {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_FLOAT8_FEATURES_EXT,
            pNext: std::ptr::null_mut(),
            enabled: 0,
            second: 0,
        };
        let mut q_as: VkPhysicalDeviceAccelerationStructureFeaturesKHR =
            unsafe { std::mem::zeroed() };
        q_as.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR;
        let mut q_rq: VkPhysicalDeviceRayQueryFeaturesKHR = unsafe { std::mem::zeroed() };
        q_rq.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR;
        let mut q_pos_fetch: VkPhysicalDeviceRayTracingPositionFetchFeaturesKHR =
            unsafe { std::mem::zeroed() };
        q_pos_fetch.sType =
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR;
        let mut q_mem_priority: VkPhysicalDeviceMemoryPriorityFeaturesEXT =
            unsafe { std::mem::zeroed() };
        q_mem_priority.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PRIORITY_FEATURES_EXT;

        let mut next_ptr: *mut c_void = std::ptr::null_mut();
        macro_rules! chain {
            ($st:expr) => {
                $st.pNext = next_ptr;
                next_ptr = (&raw mut $st).cast();
            };
        }
        if crate::external::xess::offered() && avail_dev_exts.contains("VK_EXT_mutable_descriptor_type") {
            chain!(mutable);
        }
        if avail_dev_exts.contains("VK_EXT_memory_priority") {
            chain!(q_mem_priority);
        }
        if avail_dev_exts.contains("VK_KHR_device_address_commands") {
            chain!(q_addr_cmds);
        }
        if avail_dev_exts.contains("VK_EXT_conditional_rendering") {
            chain!(q_cond);
        }
        if avail_dev_exts.contains("VK_KHR_unified_image_layouts") {
            chain!(q_unified);
        }
        if avail_dev_exts.contains("VK_EXT_image_view_min_lod") {
            chain!(q_min_lod);
        }
        if avail_dev_exts.contains("VK_MESA_image_alignment_control") {
            chain!(q_align);
        }
        if avail_dev_exts.contains("VK_KHR_fragment_shader_barycentric") {
            chain!(q_bary);
        }
        if avail_dev_exts.contains("VK_KHR_compute_shader_derivatives") {
            chain!(q_derivatives);
        }
        let mut q_dot2 = VkPhysicalDeviceShaderMixedFloatDotProductFeaturesVALVE {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SHADER_MIXED_FLOAT_DOT_PRODUCT_FEATURES_VALVE,
            ..Default::default()
        };
        if crate::settings::settings().dlss == crate::external::dlss::Dlss::M
            && avail_dev_exts.contains("VK_VALVE_shader_mixed_float_dot_product")
        {
            chain!(q_dot2);
        }
        let fp8_exts = crate::external::fp8_wanted()
            && avail_dev_exts.contains("VK_KHR_cooperative_matrix") && avail_dev_exts.contains("VK_EXT_shader_float8");
        if fp8_exts {
            chain!(q_coop);
            chain!(q_float8);
        }
        if want_as {
            chain!(q_as);
        }
        if want_rq {
            chain!(q_rq);
        }
        if want_pos_fetch {
            chain!(q_pos_fetch);
        }
        if avail_dev_exts.contains("VK_EXT_shader_module_identifier") {
            chain!(q_module_id);
        }
        if avail_dev_exts.contains("VK_KHR_shader_clock") {
            chain!(q_clock);
        }
        let present_wait_exts = avail_dev_exts.contains("VK_KHR_swapchain")
            && avail_dev_exts.contains("VK_KHR_present_id")
            && avail_dev_exts.contains("VK_KHR_present_wait");
        if present_wait_exts {
            chain!(q_present_id);
            chain!(q_present_wait);
        }
        let calibrated_timestamps = [
            (
                "VK_KHR_calibrated_timestamps",
                c"VK_KHR_calibrated_timestamps",
                c"vkGetPhysicalDeviceCalibrateableTimeDomainsKHR",
            ),
            (
                "VK_EXT_calibrated_timestamps",
                c"VK_EXT_calibrated_timestamps",
                c"vkGetPhysicalDeviceCalibrateableTimeDomainsEXT",
            ),
        ]
        .into_iter()
        .find(|&(extension, _, query)| {
            avail_dev_exts.contains(extension)
                && supports_device_time_domain(&lib, instance, physical_device, query)
        })
        .map(|(_, extension, _)| extension);
        let present_timing_exts = present_wait_exts
            && surface_capabilities2
            && avail_dev_exts.contains("VK_KHR_present_id2")
            && calibrated_timestamps == Some(c"VK_KHR_calibrated_timestamps")
            && avail_dev_exts.contains("VK_EXT_present_timing");
        if present_timing_exts {
            chain!(q_present_id2);
            chain!(q_present_timing);
        }
        let anti_lag_exts = avail_dev_exts.contains("VK_AMD_anti_lag");
        if anti_lag_exts {
            chain!(q_anti_lag);
        }
        if avail_dev_exts.contains("VK_KHR_maintenance8") {
            chain!(q_maint8);
        }
        if avail_dev_exts.contains("VK_EXT_device_fault") {
            chain!(q_fault);
        }
        if avail_dev_exts.contains("VK_KHR_maintenance5") {
            chain!(q_maint5);
        }
        if avail_dev_exts.contains("VK_EXT_mesh_shader") {
            chain!(q_mesh);
        }
        if avail_dev_exts.contains("VK_EXT_shader_object") {
            chain!(q_shader_obj);
        }
        if avail_dev_exts.contains("VK_EXT_depth_clip_enable") {
            chain!(q_depth_clip);
        }
        if avail_dev_exts.contains("VK_EXT_extended_dynamic_state3") {
            chain!(q_eds3);
        }
        if avail_dev_exts.contains("VK_EXT_descriptor_buffer") {
            chain!(q_desc_buf);
        }
        chain!(q_vk13);
        chain!(q_vk12);
        chain!(q_vk11);

        let mut q_features2 = VkPhysicalDeviceFeatures2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
            pNext: next_ptr,
            features: VkPhysicalDeviceFeatures::default(),
        };
        unsafe { (inst.get_physical_device_features2)(physical_device, &mut q_features2) };

        if let Some(feat_name) = missing_feature(&q_vk13, &q_vk12, &q_features2.features) {
            unsafe { (inst.destroy_instance)(instance, std::ptr::null()) };
            return Err(VkError::Unsupported(format!(
                "{device_name}: no `{feat_name}`, a feature the backend does not open without"
            )));
        }

        if let Some((feat_name, ext_name)) = missing_draw_feature(&q_shader_obj, &q_depth_clip) {
            unsafe { (inst.destroy_instance)(instance, std::ptr::null()) };
            return Err(VkError::Unsupported(format!(
                "{device_name}: no `{feat_name}` ({ext_name}), a feature a draw with no pipeline \
                 bound needs"
            )));
        }

        let mut en_features = VkPhysicalDeviceFeatures::default();
        macro_rules! opt_feat {
            ($field:ident) => {
                en_features.$field = q_features2.features.$field;
            };
        }
        opt_feat!(robustBufferAccess);
        opt_feat!(fullDrawIndexUint32);
        opt_feat!(imageCubeArray);
        opt_feat!(independentBlend);
        opt_feat!(geometryShader);
        opt_feat!(tessellationShader);
        opt_feat!(sampleRateShading);
        opt_feat!(dualSrcBlend);
        opt_feat!(logicOp);
        opt_feat!(multiDrawIndirect);
        opt_feat!(drawIndirectFirstInstance);
        opt_feat!(depthClamp);
        opt_feat!(depthBiasClamp);
        opt_feat!(fillModeNonSolid);
        opt_feat!(depthBounds);
        opt_feat!(wideLines);
        opt_feat!(multiViewport);
        opt_feat!(samplerAnisotropy);
        opt_feat!(textureCompressionBC);
        opt_feat!(occlusionQueryPrecise);
        opt_feat!(pipelineStatisticsQuery);
        opt_feat!(vertexPipelineStoresAndAtomics);
        opt_feat!(fragmentStoresAndAtomics);
        opt_feat!(shaderImageGatherExtended);
        opt_feat!(shaderStorageImageExtendedFormats);
        opt_feat!(shaderStorageImageMultisample);
        opt_feat!(shaderStorageImageReadWithoutFormat);
        opt_feat!(shaderStorageImageWriteWithoutFormat);
        opt_feat!(shaderUniformBufferArrayDynamicIndexing);
        opt_feat!(shaderSampledImageArrayDynamicIndexing);
        opt_feat!(shaderStorageBufferArrayDynamicIndexing);
        opt_feat!(shaderStorageImageArrayDynamicIndexing);
        opt_feat!(shaderClipDistance);
        opt_feat!(shaderCullDistance);
        opt_feat!(shaderFloat64);
        opt_feat!(shaderInt64);
        opt_feat!(shaderInt16);
        opt_feat!(shaderResourceMinLod);
        let arena_asked = super::host::arena_asked();
        let driver_maps_title_memory = super::host::arena_hides_driver(
            super::host::driver_maps_title_memory(driver_props.driverID, &memory_properties),
            arena_asked,
        );
        let arena_wanted = !driver_maps_title_memory
            && q_features2.features.sparseBinding != 0
            && q_features2.features.sparseResidencyBuffer != 0
            && q_features2.features.sparseResidencyAliased != 0;
        if arena_wanted {
            en_features.sparseBinding = VK_TRUE;
            en_features.sparseResidencyBuffer = VK_TRUE;
            en_features.sparseResidencyAliased = VK_TRUE;
        }

        let mut en_vk11: VkPhysicalDeviceVulkan11Features = unsafe { std::mem::zeroed() };
        en_vk11.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES;
        en_vk11.storageBuffer16BitAccess = q_vk11.storageBuffer16BitAccess;
        en_vk11.uniformAndStorageBuffer16BitAccess = q_vk11.uniformAndStorageBuffer16BitAccess;
        en_vk11.storagePushConstant16 = q_vk11.storagePushConstant16;
        en_vk11.storageInputOutput16 = q_vk11.storageInputOutput16;
        en_vk11.shaderDrawParameters = q_vk11.shaderDrawParameters;
        en_vk11.multiview = q_vk11.multiview;
        let fp8 = fp8_exts
            && q_coop.enabled != 0
            && q_float8.enabled != 0
            && q_float8.second != 0
            && q_vk11.variablePointers != 0
            && q_vk11.variablePointersStorageBuffer != 0;
        if fp8 {
            en_vk11.variablePointersStorageBuffer = VK_TRUE;
            en_vk11.variablePointers = VK_TRUE;
        }

        let mut en_vk12: VkPhysicalDeviceVulkan12Features = unsafe { std::mem::zeroed() };
        en_vk12.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES;
        en_vk12.samplerMirrorClampToEdge = q_vk12.samplerMirrorClampToEdge;
        en_vk12.drawIndirectCount = q_vk12.drawIndirectCount;
        en_vk12.storageBuffer8BitAccess = q_vk12.storageBuffer8BitAccess;
        en_vk12.uniformAndStorageBuffer8BitAccess = q_vk12.uniformAndStorageBuffer8BitAccess;
        en_vk12.storagePushConstant8 = q_vk12.storagePushConstant8;
        en_vk12.shaderBufferInt64Atomics = q_vk12.shaderBufferInt64Atomics;
        en_vk12.shaderSharedInt64Atomics = q_vk12.shaderSharedInt64Atomics;
        en_vk12.shaderFloat16 = q_vk12.shaderFloat16;
        en_vk12.shaderInt8 = q_vk12.shaderInt8;
        en_vk12.descriptorIndexing = q_vk12.descriptorIndexing;
        en_vk12.shaderSampledImageArrayNonUniformIndexing =
            q_vk12.shaderSampledImageArrayNonUniformIndexing;
        en_vk12.shaderStorageBufferArrayNonUniformIndexing =
            q_vk12.shaderStorageBufferArrayNonUniformIndexing;
        en_vk12.shaderStorageImageArrayNonUniformIndexing =
            q_vk12.shaderStorageImageArrayNonUniformIndexing;
        en_vk12.shaderUniformBufferArrayNonUniformIndexing =
            q_vk12.shaderUniformBufferArrayNonUniformIndexing;
        if super::host::Descriptors::before_device(driver_maps_title_memory)
            == super::host::Descriptors::Indexed
        {
            en_vk12.descriptorBindingSampledImageUpdateAfterBind =
                q_vk12.descriptorBindingSampledImageUpdateAfterBind;
            en_vk12.descriptorBindingStorageImageUpdateAfterBind =
                q_vk12.descriptorBindingStorageImageUpdateAfterBind;
            en_vk12.descriptorBindingUpdateUnusedWhilePending =
                q_vk12.descriptorBindingUpdateUnusedWhilePending;
        }
        en_vk12.runtimeDescriptorArray = q_vk12.runtimeDescriptorArray;
        en_vk12.descriptorBindingPartiallyBound = q_vk12.descriptorBindingPartiallyBound;
        en_vk12.descriptorBindingVariableDescriptorCount =
            q_vk12.descriptorBindingVariableDescriptorCount;
        en_vk12.samplerFilterMinmax = q_vk12.samplerFilterMinmax;
        en_vk12.scalarBlockLayout = q_vk12.scalarBlockLayout;
        en_vk12.uniformBufferStandardLayout = q_vk12.uniformBufferStandardLayout;
        en_vk12.shaderSubgroupExtendedTypes = q_vk12.shaderSubgroupExtendedTypes;
        en_vk12.separateDepthStencilLayouts = q_vk12.separateDepthStencilLayouts;
        en_vk12.hostQueryReset = q_vk12.hostQueryReset;
        en_vk12.timelineSemaphore = VK_TRUE;
        en_vk12.bufferDeviceAddress = VK_TRUE;
        en_vk12.bufferDeviceAddressCaptureReplay = q_vk12.bufferDeviceAddressCaptureReplay;
        en_vk12.vulkanMemoryModel = q_vk12.vulkanMemoryModel;
        en_vk12.vulkanMemoryModelDeviceScope = q_vk12.vulkanMemoryModelDeviceScope;
        en_vk12.shaderOutputViewportIndex = q_vk12.shaderOutputViewportIndex;
        en_vk12.shaderOutputLayer = q_vk12.shaderOutputLayer;
        en_vk12.subgroupBroadcastDynamicId = q_vk12.subgroupBroadcastDynamicId;

        let mut en_vk13: VkPhysicalDeviceVulkan13Features = unsafe { std::mem::zeroed() };
        en_vk13.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES;
        en_vk13.synchronization2 = VK_TRUE;
        en_vk13.dynamicRendering = VK_TRUE;
        en_vk13.maintenance4 = VK_TRUE;
        en_vk13.shaderDemoteToHelperInvocation = q_vk13.shaderDemoteToHelperInvocation;
        en_vk13.shaderTerminateInvocation = q_vk13.shaderTerminateInvocation;
        en_vk13.subgroupSizeControl = q_vk13.subgroupSizeControl;
        en_vk13.computeFullSubgroups = q_vk13.computeFullSubgroups;
        en_vk13.pipelineCreationCacheControl = q_vk13.pipelineCreationCacheControl;
        en_vk13.privateData = q_vk13.privateData;
        en_vk13.shaderIntegerDotProduct = q_vk13.shaderIntegerDotProduct;
        if crate::settings::settings().xefg.is_some() {
            en_vk13.robustImageAccess = q_vk13.robustImageAccess;
        }

        let mut enabled_dev_exts: Vec<*const c_char> = Vec::new();
        if pengvin_probe::attached() && avail_dev_exts.contains("VK_KHR_performance_query") {
            enabled_dev_exts.push(c"VK_KHR_performance_query".as_ptr());
        }
        let mut exts = VkExtensions {
            surface: has_surface,
            surface_capabilities2,
            ..Default::default()
        };

        let mut en_desc_buf = q_desc_buf;
        en_desc_buf.pNext = std::ptr::null_mut();
        en_desc_buf.descriptorBufferCaptureReplay = VK_FALSE;
        let mut en_eds3 = q_eds3;
        en_eds3.pNext = std::ptr::null_mut();
        let mut en_shader_obj = q_shader_obj;
        en_shader_obj.pNext = std::ptr::null_mut();
        let mut en_depth_clip = q_depth_clip;
        en_depth_clip.pNext = std::ptr::null_mut();
        en_depth_clip.second = VK_FALSE;
        let mut en_mesh = q_mesh;
        en_mesh.pNext = std::ptr::null_mut();
        en_mesh.primitiveFragmentShadingRateMeshShader = VK_FALSE;
        let mut en_addr_cmds = q_addr_cmds;
        en_addr_cmds.pNext = std::ptr::null_mut();
        let mut en_cond = q_cond;
        en_cond.pNext = std::ptr::null_mut();
        let mut en_unified = q_unified;
        en_unified.pNext = std::ptr::null_mut();
        en_unified.second = VK_FALSE;
        let mut en_maint8 = q_maint8;
        en_maint8.pNext = std::ptr::null_mut();
        en_maint8.second = VK_FALSE;
        let mut en_fault = q_fault;
        en_fault.pNext = std::ptr::null_mut();
        en_fault.second = VK_FALSE;
        let mut en_clock = q_clock;
        en_clock.pNext = std::ptr::null_mut();
        // Each has one feature; `second` is past the driver's struct and stays zero.
        let mut en_present_id = q_present_id;
        en_present_id.pNext = std::ptr::null_mut();
        en_present_id.second = VK_FALSE;
        let mut en_present_wait = q_present_wait;
        en_present_wait.pNext = std::ptr::null_mut();
        en_present_wait.second = VK_FALSE;
        let mut en_present_id2 = q_present_id2;
        en_present_id2.pNext = std::ptr::null_mut();
        en_present_id2.second = VK_FALSE;
        let mut en_present_timing = q_present_timing;
        en_present_timing.pNext = std::ptr::null_mut();
        en_present_timing.presentAtRelativeTime = VK_FALSE;
        let mut en_anti_lag = q_anti_lag;
        en_anti_lag.pNext = std::ptr::null_mut();
        en_anti_lag.second = VK_FALSE;
        let mut en_module_id = q_module_id;
        en_module_id.pNext = std::ptr::null_mut();
        en_module_id.second = VK_FALSE;
        let mut en_bary = q_bary;
        en_bary.pNext = std::ptr::null_mut();
        en_bary.second = VK_FALSE;
        let mut en_derivatives = q_derivatives;
        en_derivatives.pNext = std::ptr::null_mut();
        let mut en_coop = q_coop;
        en_coop.pNext = std::ptr::null_mut();
        en_coop.second = VK_FALSE;
        let mut en_float8 = q_float8;
        en_float8.pNext = std::ptr::null_mut();
        let mut en_min_lod = q_min_lod;
        en_min_lod.pNext = std::ptr::null_mut();
        en_min_lod.second = VK_FALSE;
        let mut en_align = q_align;
        en_align.pNext = std::ptr::null_mut();
        en_align.second = VK_FALSE;
        let mut en_maint5 = q_maint5;
        en_maint5.pNext = std::ptr::null_mut();
        let mut en_as: VkPhysicalDeviceAccelerationStructureFeaturesKHR =
            unsafe { std::mem::zeroed() };
        en_as.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR;
        en_as.accelerationStructure = q_as.accelerationStructure;
        if super::host::structures_asked()
            && super::host::Descriptors::before_device(driver_maps_title_memory)
                == super::host::Descriptors::Indexed
        {
            en_as.descriptorBindingAccelerationStructureUpdateAfterBind =
                q_as.descriptorBindingAccelerationStructureUpdateAfterBind;
        }
        let mut en_rq: VkPhysicalDeviceRayQueryFeaturesKHR = unsafe { std::mem::zeroed() };
        en_rq.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR;
        en_rq.rayQuery = q_rq.rayQuery;
        let mut en_pos_fetch: VkPhysicalDeviceRayTracingPositionFetchFeaturesKHR =
            unsafe { std::mem::zeroed() };
        en_pos_fetch.sType =
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_RAY_TRACING_POSITION_FETCH_FEATURES_KHR;
        en_pos_fetch.rayTracingPositionFetch = q_pos_fetch.rayTracingPositionFetch;
        let mut en_mem_priority = q_mem_priority;
        en_mem_priority.pNext = std::ptr::null_mut();

        let mut feat_next: *mut c_void = std::ptr::null_mut();
        macro_rules! chain_en {
            ($st:expr) => {
                $st.pNext = feat_next;
                feat_next = (&raw mut $st).cast();
            };
        }

        if crate::external::xess::requested() {
            if mutable.enabled == 0 {
                return Err(VkError::Unsupported("XeSS requires VK_EXT_mutable_descriptor_type".into()));
            }
            for (name, enabled) in [
                ("shaderInt8", en_vk12.shaderInt8),
                ("scalarBlockLayout", en_vk12.scalarBlockLayout),
                ("shaderIntegerDotProduct", en_vk13.shaderIntegerDotProduct),
            ] {
                if enabled == 0 {
                    return Err(VkError::Unsupported(format!("XeSS requires {name}")));
                }
            }
        }
        if crate::external::xess::offered() && mutable.enabled != 0
            && en_vk12.shaderInt8 != 0 && en_vk12.scalarBlockLayout != 0 && en_vk13.shaderIntegerDotProduct != 0
        {
            exts.mutable_descriptor_type = true;
            enabled_dev_exts.push(c"VK_EXT_mutable_descriptor_type".as_ptr());
            chain_en!(mutable);
        }
        if avail_dev_exts.contains("VK_EXT_descriptor_buffer") && q_desc_buf.descriptorBuffer != 0 {
            enabled_dev_exts.push(c"VK_EXT_descriptor_buffer".as_ptr());
            exts.descriptor_buffer = true;
            chain_en!(en_desc_buf);
        }
        if avail_dev_exts.contains("VK_EXT_extended_dynamic_state3") {
            enabled_dev_exts.push(c"VK_EXT_extended_dynamic_state3".as_ptr());
            exts.extended_dynamic_state3 = true;
            chain_en!(en_eds3);
        }
        enabled_dev_exts.push(c"VK_EXT_shader_object".as_ptr());
        exts.shader_object = true;
        chain_en!(en_shader_obj);
        enabled_dev_exts.push(c"VK_EXT_depth_clip_enable".as_ptr());
        chain_en!(en_depth_clip);
        if avail_dev_exts.contains("VK_EXT_mesh_shader") && q_mesh.meshShader != 0 {
            enabled_dev_exts.push(c"VK_EXT_mesh_shader".as_ptr());
            exts.mesh_shader = true;
            chain_en!(en_mesh);
        }
        if avail_dev_exts.contains("VK_KHR_push_descriptor") {
            enabled_dev_exts.push(c"VK_KHR_push_descriptor".as_ptr());
            exts.push_descriptor = true;
        }
        if avail_dev_exts.contains("VK_KHR_maintenance5") && q_maint5.maintenance5 != 0 {
            enabled_dev_exts.push(c"VK_KHR_maintenance5".as_ptr());
            exts.maintenance5 = true;
            chain_en!(en_maint5);
        }
        if avail_dev_exts.contains("VK_KHR_device_address_commands") && q_addr_cmds.enabled != 0 {
            enabled_dev_exts.push(c"VK_KHR_device_address_commands".as_ptr());
            exts.device_address_commands = true;
            chain_en!(en_addr_cmds);
        }
        if avail_dev_exts.contains("VK_EXT_conditional_rendering") && q_cond.enabled != 0 {
            enabled_dev_exts.push(c"VK_EXT_conditional_rendering".as_ptr());
            exts.conditional_rendering = true;
            chain_en!(en_cond);
        }
        if avail_dev_exts.contains("VK_AMD_buffer_marker") {
            enabled_dev_exts.push(c"VK_AMD_buffer_marker".as_ptr());
            exts.buffer_marker = true;
        }
        if avail_dev_exts.contains("VK_KHR_unified_image_layouts") && q_unified.enabled != 0 {
            enabled_dev_exts.push(c"VK_KHR_unified_image_layouts".as_ptr());
            exts.unified_image_layouts = true;
            chain_en!(en_unified);
        }
        if avail_dev_exts.contains("VK_EXT_memory_budget") {
            enabled_dev_exts.push(c"VK_EXT_memory_budget".as_ptr());
            exts.memory_budget = true;
        }
        if avail_dev_exts.contains("VK_EXT_memory_priority") && q_mem_priority.memoryPriority != 0 {
            enabled_dev_exts.push(c"VK_EXT_memory_priority".as_ptr());
            exts.memory_priority = true;
            chain_en!(en_mem_priority);
        }
        if avail_dev_exts.contains("VK_KHR_maintenance8") && q_maint8.enabled != 0 {
            enabled_dev_exts.push(c"VK_KHR_maintenance8".as_ptr());
            exts.maintenance8 = true;
            chain_en!(en_maint8);
        }
        if avail_dev_exts.contains("VK_EXT_device_fault") && q_fault.enabled != 0 {
            enabled_dev_exts.push(c"VK_EXT_device_fault".as_ptr());
            exts.device_fault = true;
            chain_en!(en_fault);
        }
        if avail_dev_exts.contains("VK_EXT_image_view_min_lod") && q_min_lod.enabled != 0 {
            enabled_dev_exts.push(c"VK_EXT_image_view_min_lod".as_ptr());
            exts.image_view_min_lod = true;
            chain_en!(en_min_lod);
        }
        if avail_dev_exts.contains("VK_EXT_conservative_rasterization") {
            enabled_dev_exts.push(c"VK_EXT_conservative_rasterization".as_ptr());
            exts.conservative_rasterization = true;
        }
        if avail_dev_exts.contains("VK_MESA_image_alignment_control")
            && q_align.enabled != 0
            && (align_props.supportedImageAlignmentMask & 4096) != 0
        {
            enabled_dev_exts.push(c"VK_MESA_image_alignment_control".as_ptr());
            exts.image_alignment_4k = true;
            chain_en!(en_align);
        }
        if avail_dev_exts.contains("VK_KHR_fragment_shader_barycentric") && q_bary.enabled != 0 {
            enabled_dev_exts.push(c"VK_KHR_fragment_shader_barycentric".as_ptr());
            exts.fragment_shader_barycentric = true;
            chain_en!(en_bary);
        }
        if avail_dev_exts.contains("VK_EXT_shader_stencil_export") {
            enabled_dev_exts.push(c"VK_EXT_shader_stencil_export".as_ptr());
            exts.shader_stencil_export = true;
        }
        if avail_dev_exts.contains("VK_KHR_compute_shader_derivatives")
            && (q_derivatives.second != 0 || q_derivatives.enabled != 0)
        {
            enabled_dev_exts.push(c"VK_KHR_compute_shader_derivatives".as_ptr());
            exts.compute_derivative_groups = [q_derivatives.second != 0, q_derivatives.enabled != 0];
            chain_en!(en_derivatives);
        }
        // Preset M's dot2 stages accumulate f16 pairs in f32 and use packed int8 products.
        let mut en_dot2 = VkPhysicalDeviceShaderMixedFloatDotProductFeaturesVALVE {
            sType: q_dot2.sType,
            shaderMixedFloatDotProductFloat16AccFloat32: VK_TRUE,
            ..Default::default()
        };
        if q_dot2.shaderMixedFloatDotProductFloat16AccFloat32 != 0
            && en_vk13.shaderIntegerDotProduct != 0
            && en_vk12.shaderFloat16 != 0
            && en_vk12.shaderInt8 != 0
            && en_features.shaderInt16 != 0
            && en_vk11.storageBuffer16BitAccess != 0
            && en_features.shaderStorageImageExtendedFormats != 0
        {
            enabled_dev_exts.push(c"VK_VALVE_shader_mixed_float_dot_product".as_ptr());
            chain_en!(en_dot2);
            exts.dlss_dot2 = true;
        }
        if fp8 {
            enabled_dev_exts.push(c"VK_KHR_cooperative_matrix".as_ptr());
            enabled_dev_exts.push(c"VK_EXT_shader_float8".as_ptr());
            exts.fp8_cooperative_matrix = true;
            chain_en!(en_coop);
            chain_en!(en_float8);
        }
        if want_as && q_as.accelerationStructure != 0 {
            enabled_dev_exts.push(c"VK_KHR_deferred_host_operations".as_ptr());
            enabled_dev_exts.push(c"VK_KHR_acceleration_structure".as_ptr());
            exts.acceleration_structure = true;
            chain_en!(en_as);
            if want_rq && q_rq.rayQuery != 0 {
                enabled_dev_exts.push(c"VK_KHR_ray_query".as_ptr());
                exts.ray_query = true;
                chain_en!(en_rq);
            }
            if want_pos_fetch && q_pos_fetch.rayTracingPositionFetch != 0 {
                enabled_dev_exts.push(c"VK_KHR_ray_tracing_position_fetch".as_ptr());
                exts.ray_tracing_position_fetch = true;
                chain_en!(en_pos_fetch);
            }
        }
        if avail_dev_exts.contains("VK_EXT_shader_module_identifier")
            && q_module_id.enabled != 0
            && q_vk13.pipelineCreationCacheControl != 0
        {
            enabled_dev_exts.push(c"VK_EXT_shader_module_identifier".as_ptr());
            exts.shader_module_identifier = true;
            chain_en!(en_module_id);
        }
        if avail_dev_exts.contains("VK_KHR_shader_clock") && q_clock.enabled != 0 && q_clock.second != 0 {
            enabled_dev_exts.push(c"VK_KHR_shader_clock".as_ptr());
            exts.shader_clock = true;
            chain_en!(en_clock);
        }
        if hdr_requested
            && avail_dev_exts.contains("VK_KHR_swapchain")
            && avail_dev_exts.contains("VK_EXT_hdr_metadata")
        {
            enabled_dev_exts.push(c"VK_EXT_hdr_metadata".as_ptr());
            exts.hdr_metadata = true;
        }
        if avail_dev_exts.contains("VK_KHR_swapchain") {
            enabled_dev_exts.push(c"VK_KHR_swapchain".as_ptr());
            exts.swapchain = true;
        }
        if let Some(extension) = calibrated_timestamps {
            enabled_dev_exts.push(extension.as_ptr());
            exts.calibrated_timestamps = true;
        }
        if present_wait_exts && q_present_id.enabled != 0 && q_present_wait.enabled != 0 {
            enabled_dev_exts.push(c"VK_KHR_present_id".as_ptr());
            enabled_dev_exts.push(c"VK_KHR_present_wait".as_ptr());
            exts.present_wait = true;
            chain_en!(en_present_id);
            chain_en!(en_present_wait);
            if present_timing_exts && q_present_id2.enabled != 0 && q_present_timing.presentTiming != 0 {
                enabled_dev_exts.push(c"VK_KHR_present_id2".as_ptr());
                enabled_dev_exts.push(c"VK_EXT_present_timing".as_ptr());
                exts.present_timing = true;
                exts.present_at_time = q_present_timing.presentAtAbsoluteTime != 0;
                chain_en!(en_present_id2);
                chain_en!(en_present_timing);
            }
        }
        tracing::info!(
            exposed = ?device_extension_revision(physical_device, &inst, "VK_EXT_present_timing"),
            present_timing_feature = q_present_timing.presentTiming != 0,
            present_at_time = q_present_timing.presentAtAbsoluteTime != 0,
            enabled = exts.present_timing,
            depends = ?(
                surface_capabilities2,
                avail_dev_exts.contains("VK_KHR_present_id2"),
                avail_dev_exts.contains("VK_KHR_calibrated_timestamps"),
                exts.present_wait
            ),
            "VK_EXT_present_timing (revision exposed; the feature; enabled; instance get_surface_capabilities2, present_id2, calibrated_timestamps, present_wait)"
        );
        if anti_lag_exts && q_anti_lag.enabled != 0 {
            enabled_dev_exts.push(c"VK_AMD_anti_lag".as_ptr());
            exts.anti_lag = true;
            chain_en!(en_anti_lag);
        }
        if api_version < VK_API_VERSION_1_4 && avail_dev_exts.contains("VK_KHR_map_memory2") {
            enabled_dev_exts.push(c"VK_KHR_map_memory2".as_ptr());
        }
        {
            if avail_dev_exts.contains("VK_KHR_external_memory_fd") {
                enabled_dev_exts.push(c"VK_KHR_external_memory_fd".as_ptr());
                exts.external_memory = true;
            }
            if avail_dev_exts.contains("VK_KHR_external_semaphore_fd") {
                enabled_dev_exts.push(c"VK_KHR_external_semaphore_fd".as_ptr());
                exts.external_semaphore = true;
            }
        }

        if en_vk13.robustImageAccess != 0 && en_features.robustBufferAccess != 0 && exts.push_descriptor
            && en_vk13.shaderIntegerDotProduct != 0 && en_features.shaderStorageImageExtendedFormats != 0
            && props.limitsAndSparse[4] as u32 >= 204
        {
            exts.xefg = Some([props.vendorID, props.deviceID]);
        }

        // NVIDIA's frame generation: the nvxrt layer answers these and takes them out before the driver sees them.
        let dlssg_extensions = super::dlssg::provisioned()
            && super::dlssg::EXTENSIONS.iter().all(|e| avail_dev_exts.contains(e.to_str().unwrap_or_default()));
        if dlssg_extensions {
            enabled_dev_exts.extend(super::dlssg::EXTENSIONS.iter().map(|e| e.as_ptr()));
        }

        chain_en!(en_vk13);
        chain_en!(en_vk12);
        chain_en!(en_vk11);

        let en_features2 = VkPhysicalDeviceFeatures2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
            pNext: feat_next,
            features: en_features,
        };

        let queue_facts = QueueFacts::of(driver_props.driverID, arena_wanted);
        let mut queue_plan = plan_queues(physical_device, &inst, queue_facts)?;
        let framegen_acquire_family = super::framegen::wanted().then_some(queue_plan.spare).flatten();
        if let Some(family) = framegen_acquire_family {
            queue_plan.family_counts.push((family, 1));
        }
        let priorities = vec![1.0f32; MAX_FAMILY_QUEUES as usize];
        let queue_create_infos: Vec<VkDeviceQueueCreateInfo> = queue_plan
            .created()
            .iter()
            .map(|&(family, count)| VkDeviceQueueCreateInfo {
                sType: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                queueFamilyIndex: family,
                queueCount: count,
                pQueuePriorities: priorities.as_ptr(),
            })
            .collect();

        let mut dev_info = VkDeviceCreateInfo {
            sType: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            pNext: (&raw const en_features2).cast(),
            flags: 0,
            queueCreateInfoCount: queue_create_infos.len() as u32,
            pQueueCreateInfos: queue_create_infos.as_ptr(),
            enabledLayerCount: 0,
            ppEnabledLayerNames: std::ptr::null(),
            enabledExtensionCount: enabled_dev_exts.len() as u32,
            ppEnabledExtensionNames: enabled_dev_exts.as_ptr(),
            pEnabledFeatures: std::ptr::null(),
        };

        let mut device: VkDevice = 0;
        let mut res = unsafe { (inst.create_device)(physical_device, &dev_info, std::ptr::null(), &mut device) };
        if res != VK_SUCCESS && dlssg_extensions {
            super::dlssg::nv_unavailable(&format!("vkCreateDevice with NVX extensions failed ({res})"));
            dev_info.enabledExtensionCount -= super::dlssg::EXTENSIONS.len() as u32;
            device = 0;
            res = unsafe { (inst.create_device)(physical_device, &dev_info, std::ptr::null(), &mut device) };
        }
        if res != VK_SUCCESS {
            unsafe { (inst.destroy_instance)(instance, std::ptr::null()) };
            return Err(VkError::Vulkan("vkCreateDevice", res));
        }
        super::dlssg::device_made(dlssg_extensions);

        let dev = VkDeviceFns::load(inst.get_device_proc_addr, device).map_err(|e| {
            unsafe { (inst.destroy_instance)(instance, std::ptr::null()) };
            VkError::Loader(e)
        })?;
        crate::footprint::device_created(&inst, physical_device, &memory_properties, exts.memory_budget);

        let mut queue_handles: Vec<((u32, u32), VkQueueHandle)> = Vec::new();
        let mut get_or_fetch_queue = |family: u32, index: u32| -> VkQueueHandle {
            shared_queue(&mut queue_handles, (family, index), || {
                let mut q: VkQueue = 0;
                unsafe { (dev.get_device_queue)(device, family, index, &mut q) };
                VkQueueHandle {
                    family,
                    index,
                    queue: Arc::new(Mutex::new(q)),
                }
            })
        };

        let graphics_queue = get_or_fetch_queue(queue_plan.graphics.0, queue_plan.graphics.1);
        let compute_queue = get_or_fetch_queue(queue_plan.compute.0, queue_plan.compute.1);
        let transfer_queue = get_or_fetch_queue(queue_plan.transfer.0, queue_plan.transfer.1);
        let lane_keys = lane_queues(&queue_plan);
        let framegen_key = super::framegen::wanted()
            .then(|| urgent_lane_of(&lane_keys, queue_plan.graphics.0, queue_plan.compute.0))
            .flatten()
            .map(|l| lane_keys[l]);
        let framegen_acquire = framegen_acquire_family.map(|family| get_or_fetch_queue(family, 0));
        let lanes: Vec<VkQueueHandle> = lane_keys
            .iter()
            .map(|&(family, index)| get_or_fetch_queue(family, index))
            .collect();
        let framegen_present = framegen_key.map(|(family, index)| get_or_fetch_queue(family, index));
        super::framegen::device_made(framegen_present.is_some());
        let sparse_queue = queue_plan.arena.map(|(family, index)| get_or_fetch_queue(family, index));
        let urgent_lane = urgent_lane_of(&lane_keys, queue_plan.graphics.0, queue_plan.compute.0);

        let cache_info = VkPipelineCacheCreateInfo {
            sType: VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            initialDataSize: 0,
            pInitialData: std::ptr::null(),
        };
        let mut pipeline_cache: VkPipelineCache = VK_NULL_HANDLE;
        let cache_res = unsafe {
            (dev.create_pipeline_cache)(device, &cache_info, std::ptr::null(), &mut pipeline_cache)
        };
        VkError::check("vkCreatePipelineCache", cache_res)?;

        let descriptors = DescriptorExtractor::new(device, dev.get_descriptor_ext, dev.create_sampler, dev.destroy_sampler, desc_buf_props);
        let sparse_images_missing = super::sparse_image::sparse_images_missing(
            q_features2.features.sparseBinding != 0,
            q_features2.features.sparseResidencyImage2D != 0,
            queue_plan.graphics_sparse,
        );
        let sparse_images = sparse_images_missing.is_none();

        let mut um_caps = um_caps_for(unified_memory_facts(inst.get_device_proc_addr, device), arena_asked)?;
        if let Some(features) = &mut um_caps.features {
            features.quad_mask = unsafe { (inst.get_device_proc_addr)(device, c"vkCmdSetQuadMaskPENGVIN".as_ptr()) }.is_some();
        }
        if exts.device_fault
            && let Some(f) = unsafe { (inst.get_device_proc_addr)(device, c"vkGetDeviceFaultInfoEXT".as_ptr()) }
        {
            let f: PFN_vkGetDeviceFaultInfoEXT = unsafe { std::mem::transmute(f) };
            let _ = DEVICE_FAULT.set((device, f, um_caps.smem_shadow_bit));
            tracing::info!("device fault: VK_EXT_device_fault on, a device loss logs what the driver says about it");
        }

        let shared_families = shared_family_list(
            [graphics_queue.family(), compute_queue.family(), transfer_queue.family()],
            queue_plan.arena.map(|(family, _)| family),
        );
        let arena_facts = (!driver_maps_title_memory).then(|| {
            let (sparse_address_space, non_resident_strict) = ArenaFacts::sparse_limits(&props);
            ArenaFacts {
                sparse_binding: q_features2.features.sparseBinding != 0,
                sparse_residency_buffer: q_features2.features.sparseResidencyBuffer != 0,
                sparse_residency_aliased: q_features2.features.sparseResidencyAliased != 0,
                sparse_queue: sparse_queue.is_some(),
                sparse_address_space,
                max_buffer_size: max_buffer_size(&inst, physical_device),
                card_memory: ArenaFacts::card_memory(&memory_properties, u32::MAX),
                non_resident_strict,
            }
        });
        let arena_missing = arena_facts.and_then(|facts| facts.missing(arena::SPAN));
        if let Some(facts) = arena_facts {
            tracing::info!(
                ?facts,
                span = format_args!("{:#x}", arena::SPAN),
                missing = ?arena_missing,
                "title memory: the arena's facts"
            );
        }
        let driver = driver_maps_title_memory.then(|| {
            let memory_fd = unsafe { (inst.get_device_proc_addr)(device, c"vkGetMemoryFdKHR".as_ptr()) };
            Driver::new(
                device,
                dev.set_debug_utils_object_tag,
                unified_memory_bind(inst.get_device_proc_addr, device),
                unified_memory_pages(inst.get_device_proc_addr, device),
                memory_fd.map(|f| unsafe { std::mem::transmute::<PFN_vkVoidFunction, PFN_vkGetMemoryFdKHR>(f) }),
            )
        });
        let title_provider = super::host::choose_provider(
            &device_name,
            driver_maps_title_memory,
            driver.as_ref().and_then(|driver| driver.as_ref().err().copied()),
            um_caps.abi.is_some(),
            arena_missing,
            arena_asked,
        )
        .and_then(|choice| match (choice, driver, &sparse_queue) {
            (ProviderChoice::Driver, Some(Ok(driver)), _) => Ok(Provider::Driver(driver)),
            (ProviderChoice::Arena, _, Some(queue)) => Arena::new(
                arena::On {
                    device,
                    dev: &dev,
                    get_device_proc_addr: inst.get_device_proc_addr,
                    queue: queue.clone(),
                    copy: transfer_queue.clone(),
                    families: &shared_families,
                    memory: &memory_properties,
                    acceleration_structure: exts.acceleration_structure,
                    capture_replay: en_vk12.bufferDeviceAddressCaptureReplay != 0,
                },
                arena::SPAN,
            )
            .and_then(|arena| {
                let on = feed::On {
                    device,
                    dev: &dev,
                    queue: transfer_queue.clone(),
                    memory: &memory_properties,
                    arena: arena.buffer(),
                    origin: arena.origin(),
                };
                match VkCopies::new(on) {
                    Ok((copies, clock)) => {
                        Ok(ArenaMemory::new(
                            arena,
                            Feed::new(copies, Dirty::new(Faults::Every), clock),
                        ))
                    }
                    Err(missing) => {
                        unsafe { arena.destroy() };
                        Err(missing)
                    }
                }
            })
            .map(Provider::Arena)
            .map_err(Refusal::NoArena),
            (ProviderChoice::Driver, _, _) | (ProviderChoice::Arena, _, None) => {
                Err(Refusal::NoArena(super::host::ArenaMissing::SparseQueue))
            }
        });

        pengvin_probe::context("card", &device_name);
        pengvin_probe::context(
            "driver version",
            &format!("{}.{}.{}", props.driverVersion >> 22, (props.driverVersion >> 12) & 0x3ff, props.driverVersion & 0xfff),
        );
        tracing::info!(
            device = %device_name,
            vendor = format_args!("{:#06x}", props.vendorID),
            device_id = format_args!("{:#06x}", props.deviceID),
            gfx_family = graphics_queue.family(),
            compute_family = compute_queue.family(),
            transfer_family = transfer_queue.family(),
            compute_lanes = lanes.iter().filter(|q| q.family() == compute_queue.family() && q.family() != graphics_queue.family()).count(),
            urgent_lane = ?urgent_lane,
            async_compute = queue_facts.async_compute,
            framegen_present = framegen_present.is_some(),
            framegen_acquire = ?framegen_acquire.as_ref().map(|q| (q.family(), q.index())),
            transfer_lanes = lanes.iter().filter(|q| q.family() == transfer_queue.family() && q.family() != compute_queue.family()).count(),
            desc_buf = exts.descriptor_buffer,
            eds3 = exts.extended_dynamic_state3,
            shader_object = exts.shader_object,
            mesh_shader = exts.mesh_shader,
            push_descriptor = exts.push_descriptor,
            maint5 = exts.maintenance5,
            address_commands = exts.device_address_commands,
            unified_layouts = exts.unified_image_layouts,
            d16_s8 = format_support.d16_unorm_s8_uint,
            sparse_images,
            sparse_images_missing,
            memory_priority = exts.memory_priority,
            "initialized unified Vulkan 1.3+ VkContext"
        );

        Ok(Self {
            lib,
            instance,
            physical_device,
            device,
            inst,
            dev,
            api_version,
            device_name,
            vendor_id: props.vendorID,
            pci_address,
            extensions: exts,
            hdr10_colorspace,
            subgroup_size_control: en_vk13.subgroupSizeControl != 0,
            compute_full_subgroups: en_vk13.computeFullSubgroups != 0,
            vulkan_memory_model: en_vk12.vulkanMemoryModel != 0 && en_vk12.vulkanMemoryModelDeviceScope != 0,
            subgroup_size_props,
            memory_properties,
            format_support,
            sparse_images,
            driver_id: driver_props.driverID,
            shader_rounding_mode_rtz_f16: float_controls_props.shaderRoundingModeRTZFloat16 != 0,
            f32_denormals: super::host::F32Denormals {
                flush_to_zero: float_controls_props.shaderDenormFlushToZeroFloat32 != 0,
                preserve: float_controls_props.shaderDenormPreserveFloat32 != 0,
                independence: float_controls_props.denormBehaviorIndependence,
            },
            max_compute_lds,
            max_mesh_lds: mesh_shader_props.maxMeshSharedMemorySize,
            mesh_grid_limits: mesh_shader_props.maxMeshWorkGroupCount[0] >= crate::d3d12x::kernels::MESH_GROUPS
                && mesh_shader_props.maxMeshWorkGroupCount[1] >= pengvin_shader::spirv::MESH_ROW_COUNT
                && mesh_shader_props.maxMeshWorkGroupTotalCount >= crate::d3d12x::kernels::MESH_GROUPS * pengvin_shader::spirv::MESH_ROW_COUNT,
            max_task_lds: mesh_shader_props.maxTaskSharedMemorySize,
            descriptor_buffer_props: desc_buf_props,
            top_levels_update_after_bind: en_as.descriptorBindingAccelerationStructureUpdateAfterBind != 0,
            descriptor_indexing: DescriptorIndexing {
                sampled_image_update_after_bind: en_vk12
                    .descriptorBindingSampledImageUpdateAfterBind
                    != 0,
                storage_image_update_after_bind: en_vk12
                    .descriptorBindingStorageImageUpdateAfterBind
                    != 0,
                update_unused_while_pending: en_vk12.descriptorBindingUpdateUnusedWhilePending != 0,
                partially_bound: en_vk12.descriptorBindingPartiallyBound != 0,
                storage_image_multisample: en_features.shaderStorageImageMultisample != 0,
                image_cube_array: en_features.imageCubeArray != 0,
                runtime_descriptor_array: en_vk12.runtimeDescriptorArray != 0,
                sampled_image_dynamic_indexing: en_features.shaderSampledImageArrayDynamicIndexing
                    != 0,
                storage_image_dynamic_indexing: en_features.shaderStorageImageArrayDynamicIndexing
                    != 0,
                sampled_image_non_uniform_indexing: en_vk12
                    .shaderSampledImageArrayNonUniformIndexing
                    != 0,
                storage_image_non_uniform_indexing: en_vk12
                    .shaderStorageImageArrayNonUniformIndexing
                    != 0,
                image_gather_extended: en_features.shaderImageGatherExtended != 0,
                resource_min_lod: en_features.shaderResourceMinLod != 0,
                limits: VkPhysicalDeviceDescriptorIndexingProperties {
                    pNext: std::ptr::null_mut(),
                    ..indexing_props
                },
            },
            acceleration_structure_props: as_props,
            timestamp_period_ns,
            graphics_timestamp_valid_bits: queue_plan.graphics_timestamp_valid_bits,
            compute_timestamp_valid_bits: queue_plan.compute_timestamp_valid_bits,
            host_query_reset: en_vk12.hostQueryReset != 0,
            max_sampler_lod_bias,
            storage_int16: en_features.shaderInt16 != 0 && en_vk11.storageBuffer16BitAccess != 0,
            geometry_shader: en_features.geometryShader != 0,
            tessellation_shader: en_features.tessellationShader != 0,
            task_shader: exts.mesh_shader && en_mesh.taskShader != 0,
            shader_binary_uuid: shader_object_props.shaderBinaryUUID,
            shader_binary_version: shader_object_props.shaderBinaryVersion,
            sampler_filter_minmax: en_vk12.samplerFilterMinmax != 0,
            filter_minmax_image_component_mapping: minmax_props.filterMinmaxImageComponentMapping != 0,
            shared_families,
            sparse_queue,
            title_provider,
            arena_facts,
            graphics_queue,
            compute_queue,
            transfer_queue,
            lanes,
            urgent_lane,
            framegen_present,
            framegen_acquire,
            pipeline_cache,
            descriptors,
            um_anchor: OnceLock::new(),
            host: OnceLock::new(),
            um_caps,
        })
    }


    pub fn graphics_queue(&self) -> &VkQueueHandle {
        &self.graphics_queue
    }

    pub(crate) fn is_graphics_queue(&self, family: u32, index: u32) -> bool {
        self.graphics_queue.family == family && self.graphics_queue.index == index
    }

    pub fn compute_queue(&self) -> &VkQueueHandle {
        &self.compute_queue
    }

    pub fn transfer_queue(&self) -> &VkQueueHandle {
        &self.transfer_queue
    }

    pub fn lanes(&self) -> &[VkQueueHandle] {
        &self.lanes
    }

    pub fn urgent_lane(&self) -> Option<usize> {
        self.urgent_lane.filter(|_| !super::framegen::holds_queue())
    }

    pub fn kept_lane(&self) -> Option<usize> {
        self.urgent_lane
    }

    pub(crate) fn framegen_present_queue(&self) -> Option<&VkQueueHandle> {
        self.framegen_present.as_ref()
    }

    pub(crate) fn framegen_acquire_queue(&self) -> Option<&VkQueueHandle> {
        self.framegen_acquire.as_ref()
    }

    pub fn pipeline_cache(&self) -> VkPipelineCache {
        self.pipeline_cache
    }

    pub fn descriptors(&self) -> &DescriptorExtractor {
        &self.descriptors
    }

    pub fn wait_idle(&self) -> Result<(), VkError> {
        let res = unsafe { (self.dev.device_wait_idle)(self.device) };
        VkError::check("vkDeviceWaitIdle", res)
    }


    pub fn create_timeline_semaphore(&self, initial_value: u64) -> Result<VkSemaphore, VkError> {
        let type_info = VkSemaphoreTypeCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
            pNext: std::ptr::null(),
            semaphoreType: VK_SEMAPHORE_TYPE_TIMELINE,
            initialValue: initial_value,
        };
        let info = VkSemaphoreCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
            pNext: (&raw const type_info).cast(),
            flags: 0,
        };
        let mut sem = VK_NULL_HANDLE;
        let res =
            unsafe { (self.dev.create_semaphore)(self.device, &info, std::ptr::null(), &mut sem) };
        VkError::check("vkCreateSemaphore(timeline)", res)?;
        Ok(sem)
    }

    pub fn create_binary_semaphore(&self) -> Result<VkSemaphore, VkError> {
        let info = VkSemaphoreCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        let mut sem = VK_NULL_HANDLE;
        let res =
            unsafe { (self.dev.create_semaphore)(self.device, &info, std::ptr::null(), &mut sem) };
        VkError::check("vkCreateSemaphore(binary)", res)?;
        Ok(sem)
    }

    pub fn destroy_semaphore(&self, sem: VkSemaphore) {
        if sem != VK_NULL_HANDLE {
            unsafe { (self.dev.destroy_semaphore)(self.device, sem, std::ptr::null()) };
        }
    }

    pub(crate) fn wait_fence(&self, fence: VkFence) -> Result<(), VkError> {
        let res = wait_gpu(u64::MAX, "VK_ERROR_DEVICE_LOST in vkWaitForFences", |ns| unsafe {
            (self.dev.wait_for_fences)(self.device, 1, &fence, VK_TRUE, ns)
        });
        VkError::check("vkWaitForFences", res)
    }

    pub fn wait_timeline(
        &self,
        sem: VkSemaphore,
        value: u64,
        timeout_ns: u64,
    ) -> Result<bool, VkError> {
        let info = VkSemaphoreWaitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            semaphoreCount: 1,
            pSemaphores: &sem,
            pValues: &value,
        };
        let res = wait_gpu(timeout_ns, "VK_ERROR_DEVICE_LOST in vkWaitSemaphores", |ns| unsafe {
            (self.dev.wait_semaphores)(self.device, &info, ns)
        });
        match res {
            VK_SUCCESS => Ok(true),
            VK_TIMEOUT => Ok(false),
            other => Err(VkError::Vulkan("vkWaitSemaphores", other)),
        }
    }

    pub fn signal_timeline(&self, sem: VkSemaphore, value: u64) -> Result<(), VkError> {
        let info = VkSemaphoreSignalInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
            pNext: std::ptr::null(),
            semaphore: sem,
            value,
        };
        let res = unsafe { (self.dev.signal_semaphore)(self.device, &info) };
        VkError::check("vkSignalSemaphore", res)
    }

    pub fn get_timeline_value(&self, sem: VkSemaphore) -> Result<u64, VkError> {
        let mut val = 0u64;
        let res = unsafe { (self.dev.get_semaphore_counter_value)(self.device, sem, &mut val) };
        VkError::check("vkGetSemaphoreCounterValue", res)?;
        Ok(val)
    }


    pub fn heap_budget(&self, heap: u32) -> Option<(u64, u64)> {
        let (budgets, usages) = self.heap_budgets()?;
        let heap = heap as usize;
        Some((*budgets.get(heap)?, *usages.get(heap)?))
    }

    /// Every heap's budget and usage (`VK_EXT_memory_budget`), from one
    /// `vkGetPhysicalDeviceMemoryProperties2`: a probe that needs several heaps no longer asks the
    /// driver once per heap. `None` without the extension.
    pub fn heap_budgets(&self) -> Option<([u64; 16], [u64; 16])> {
        if !self.extensions.memory_budget {
            return None;
        }
        let mut budget = VkPhysicalDeviceMemoryBudgetPropertiesEXT {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            pNext: std::ptr::null_mut(),
            heapBudget: [0; 16],
            heapUsage: [0; 16],
        };
        let mut props = VkPhysicalDeviceMemoryProperties2 {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
            pNext: (&raw mut budget).cast(),
            memoryProperties: unsafe { std::mem::zeroed() },
        };
        unsafe { (self.inst.get_physical_device_memory_properties2)(self.physical_device, &mut props) };
        Some((budget.heapBudget, budget.heapUsage))
    }

    pub fn heap_headroom(&self, heap: u32) -> u64 {
        self.host().pool.headroom(heap)
    }

    pub fn device_local_fits(&self, memory_type: u32, bytes: u64) -> bool {
        let types = &self.memory_properties.memoryTypes;
        let Some(kind) = types.get(memory_type as usize) else {
            return false;
        };
        let heap = kind.heapIndex;
        let Some((budget, usage)) = self.heap_budget(heap) else {
            return true;
        };
        let slack = self.heap_headroom(heap);
        usage.saturating_add(bytes).saturating_add(slack) <= budget
    }

    /// Unified placement target for a heap: `target_for(heapBudget)` with the EXT usage.
    /// `None` when `VK_EXT_memory_budget` is absent (callers fall back to the physical
    /// heap size, mirroring `device_local_fits`).
    pub fn heap_target(&self, heap: u32) -> Option<(u64, u64)> {
        let (budget, usage) = self.heap_budget(heap)?;
        Some((super::host::target_for(budget), usage))
    }

    /// Copy/slab placement gate: usage + bytes must stay under 80% of the heap budget
    /// (minus 512 MiB frame-generation room when FG is asked for). Title allocations
    /// keep using `device_local_fits`; this cap is for copy/block growth only.
    pub fn copy_fits(&self, memory_type: u32, bytes: u64) -> bool {
        let types = &self.memory_properties.memoryTypes;
        let Some(kind) = types.get(memory_type as usize) else {
            return false;
        };
        let heap = kind.heapIndex;
        let Some((budget, usage)) = self.heap_budget(heap) else {
            return true;
        };
        usage.saturating_add(bytes) <= super::host::copy_cap_for(budget, super::framegen::wanted())
    }

    /// Budget of the largest device-local heap (`heapBudget` when the EXT is present
    /// and nonzero, else the physical heap size; 0 when there is none). Sizes texture
    /// blocks once at heap creation.
    pub fn card_budget_bytes(&self) -> u64 {
        let props = &self.memory_properties;
        let heaps = &props.memoryHeaps[..(props.memoryHeapCount as usize).min(16)];
        heaps
            .iter()
            .enumerate()
            .filter(|(_, h)| h.flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT != 0)
            .map(|(i, h)| match self.heap_budget(i as u32) {
                Some((budget, _)) if budget > 0 => budget,
                _ => h.size,
            })
            .max()
            .unwrap_or(0)
    }

    pub fn find_memory_type(
        &self,
        type_bits: u32,
        required: VkFlags,
        preferred: VkFlags,
    ) -> Option<u32> {
        let count = self.memory_properties.memoryTypeCount as usize;
        let types = &self.memory_properties.memoryTypes[..count.min(32)];
        let want = required | preferred;
        if let Some(idx) = types
            .iter()
            .enumerate()
            .position(|(i, mt)| (type_bits & (1u32 << i)) != 0 && (mt.propertyFlags & want) == want)
        {
            return Some(idx as u32);
        }
        types
            .iter()
            .enumerate()
            .position(|(i, mt)| {
                (type_bits & (1u32 << i)) != 0 && (mt.propertyFlags & required) == required
            })
            .map(|i| i as u32)
    }

    #[track_caller]
    pub fn create_buffer(
        &self,
        size: u64,
        usage: VkFlags,
        memory_props: VkFlags,
        bda: bool,
    ) -> Result<VkBufferAlloc, VkError> {
        self.create_buffer_families(size, usage, memory_props, bda, &[])
    }

    #[allow(dead_code)] // Wired in U34 Part 2.
    #[track_caller]
    pub fn create_shared_buffer(
        &self,
        size: u64,
        usage: VkFlags,
        memory_props: VkFlags,
        bda: bool,
    ) -> Result<VkBufferAlloc, VkError> {
        self.create_buffer_families(size, usage, memory_props, bda, &self.shared_families)
    }

    #[track_caller]
    fn create_buffer_families(
        &self,
        size: u64,
        usage: VkFlags,
        memory_props: VkFlags,
        bda: bool,
        families: &[u32],
    ) -> Result<VkBufferAlloc, VkError> {
        let full_usage = if bda {
            usage | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT
        } else {
            usage
        };
        let buf_info = buffer_create_info(size, full_usage, families, std::ptr::null());
        let mut buffer = VK_NULL_HANDLE;
        let res = unsafe {
            (self.dev.create_buffer)(self.device, &buf_info, std::ptr::null(), &mut buffer)
        };
        VkError::check("vkCreateBuffer", res)?;

        let mut reqs = VkMemoryRequirements::default();
        unsafe { (self.dev.get_buffer_memory_requirements)(self.device, buffer, &mut reqs) };

        let Some(mem_type) = self.find_memory_type(reqs.memoryTypeBits, memory_props, 0) else {
            unsafe { (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null()) };
            return Err(VkError::Unsupported(format!(
                "no Vulkan memory type matching bits={:#x} props={:#x}",
                reqs.memoryTypeBits, memory_props
            )));
        };

        let alloc_flags = VkMemoryAllocateFlagsInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
            pNext: std::ptr::null(),
            flags: VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT,
            deviceMask: 0,
        };
        let alloc_info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: if bda {
                (&raw const alloc_flags).cast()
            } else {
                std::ptr::null()
            },
            allocationSize: reqs.size,
            memoryTypeIndex: mem_type,
        };
        let mut memory = VK_NULL_HANDLE;
        crate::footprint::buffer();
        let res = unsafe {
            (self.dev.allocate_memory)(self.device, &alloc_info, std::ptr::null(), &mut memory)
        };
        if res != VK_SUCCESS {
            unsafe { (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null()) };
            return Err(VkError::Vulkan("vkAllocateMemory", res));
        }

        let res = unsafe { (self.dev.bind_buffer_memory)(self.device, buffer, memory, 0) };
        if res != VK_SUCCESS {
            unsafe {
                (self.dev.free_memory)(self.device, memory, std::ptr::null());
                (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null());
            }
            return Err(VkError::Vulkan("vkBindBufferMemory", res));
        }

        let device_address = if bda {
            let bda_info = VkBufferDeviceAddressInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
                pNext: std::ptr::null(),
                buffer,
            };
            unsafe { (self.dev.get_buffer_device_address)(self.device, &bda_info) }
        } else {
            0
        };

        let mut mapped: *mut u8 = std::ptr::null_mut();
        if (memory_props & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) != 0 {
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let res =
                unsafe { (self.dev.map_memory)(self.device, memory, 0, VK_WHOLE_SIZE, 0, &mut ptr) };
            if res != VK_SUCCESS {
                unsafe {
                    (self.dev.free_memory)(self.device, memory, std::ptr::null());
                    (self.dev.destroy_buffer)(self.device, buffer, std::ptr::null());
                }
                return Err(VkError::Vulkan("vkMapMemory", res));
            }
            mapped = ptr.cast();
        }

        Ok(VkBufferAlloc {
            buffer,
            memory,
            size,
            device_address,
            mapped,
        })
    }

    pub fn destroy_buffer_alloc(&self, alloc: VkBufferAlloc) {
        if !alloc.mapped.is_null() && alloc.memory != VK_NULL_HANDLE {
            unsafe { (self.dev.unmap_memory)(self.device, alloc.memory) };
        }
        if alloc.buffer != VK_NULL_HANDLE {
            unsafe { (self.dev.destroy_buffer)(self.device, alloc.buffer, std::ptr::null()) };
        }
        if alloc.memory != VK_NULL_HANDLE {
            unsafe { (self.dev.free_memory)(self.device, alloc.memory, std::ptr::null()) };
        }
    }


    pub(crate) fn with_title_submission(
        &self,
        submit: impl FnOnce(bool, &[(VkSemaphore, u64)]) -> Result<(), VkError>,
    ) -> Result<(), VkError> {
        title_submission(
            self.title_provider.as_ref().ok().and_then(Provider::arena).is_some(),
            &crate::d3d12x::sync::lanes_stopped,
            &|| self.card_waits(),
            &|sem, val| self.wait_card(sem, val),
            submit,
        )
    }

    pub fn submit_one_shot<F>(&self, queue: &VkQueueHandle, record: F) -> Result<(), VkError>
    where
        F: FnOnce(VkCommandBuffer) -> Result<(), VkError>,
    {
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_TRANSIENT_BIT,
            queueFamilyIndex: queue.family(),
        };
        let mut pool = VK_NULL_HANDLE;
        VkError::check(
            "vkCreateCommandPool",
            unsafe {
                (self.dev.create_command_pool)(self.device, &pool_info, std::ptr::null(), &mut pool)
            },
        )?;

        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        let alloc_res =
            unsafe { (self.dev.allocate_command_buffers)(self.device, &alloc_info, &mut cmd) };
        if alloc_res != VK_SUCCESS {
            unsafe { (self.dev.destroy_command_pool)(self.device, pool, std::ptr::null()) };
            return Err(VkError::Vulkan("vkAllocateCommandBuffers", alloc_res));
        }

        let begin_info = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        let mut result = VkError::check(
            "vkBeginCommandBuffer",
            unsafe { (self.dev.begin_command_buffer)(cmd, &begin_info) },
        );

        if result.is_ok() {
            result = record(cmd);
        }
        if result.is_ok() {
            result = VkError::check("vkEndCommandBuffer", unsafe {
                (self.dev.end_command_buffer)(cmd)
            });
        }

        if result.is_ok() {
            let fence_info = VkFenceCreateInfo {
                sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
            };
            let mut fence = VK_NULL_HANDLE;
            result = VkError::check(
                "vkCreateFence",
                unsafe {
                    (self.dev.create_fence)(self.device, &fence_info, std::ptr::null(), &mut fence)
                },
            );
            if result.is_ok() {
                let cmd_submit = VkCommandBufferSubmitInfo {
                    sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
                    pNext: std::ptr::null(),
                    commandBuffer: cmd,
                    deviceMask: 0,
                };
                result = self.with_title_submission(|_, fed| {
                    let card_waits: Vec<VkSemaphoreSubmitInfo> = fed
                        .iter()
                        .map(|&(semaphore, value)| VkSemaphoreSubmitInfo {
                            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                            pNext: std::ptr::null(),
                            semaphore,
                            value,
                            stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                            deviceIndex: 0,
                        })
                        .collect();
                    let submit = VkSubmitInfo2 {
                        sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
                        pNext: std::ptr::null(),
                        flags: 0,
                        waitSemaphoreInfoCount: card_waits.len() as u32,
                        pWaitSemaphoreInfos: if card_waits.is_empty() { std::ptr::null() } else { card_waits.as_ptr() },
                        commandBufferInfoCount: 1,
                        pCommandBufferInfos: &cmd_submit,
                        signalSemaphoreInfoCount: 0,
                        pSignalSemaphoreInfos: std::ptr::null(),
                    };
                    queue.submit2(self, &[submit], fence)?;
                    self.wait_fence(fence)
                });
                unsafe { (self.dev.destroy_fence)(self.device, fence, std::ptr::null()) };
            }
        }

        unsafe { (self.dev.destroy_command_pool)(self.device, pool, std::ptr::null()) };
        result
    }


    pub(super) fn um_anchor(&self) -> Result<VkDeviceMemory, VkError> {
        match self.um_anchor.get_or_init(|| {
            let mem_type = self
                .find_memory_type(
                    u32::MAX,
                    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                    VK_MEMORY_PROPERTY_HOST_CACHED_BIT,
                )
                .ok_or_else(|| {
                    VkError::Unsupported("no host-visible memory type for radv_um anchor".into())
                })?;

            let handle_type = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;

            let export = VkExportMemoryAllocateInfo {
                sType: VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
                pNext: std::ptr::null(),
                handleTypes: handle_type,
            };
            let alloc = VkMemoryAllocateInfo {
                sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                pNext: if self.extensions.external_memory {
                    (&raw const export).cast()
                } else {
                    std::ptr::null()
                },
                allocationSize: 64 << 10,
                memoryTypeIndex: mem_type,
            };
            let mut mem = VK_NULL_HANDLE;
            crate::footprint::site(crate::footprint::Site::Anchor);
            let res = unsafe {
                (self.dev.allocate_memory)(self.device, &alloc, std::ptr::null(), &mut mem)
            };
            VkError::check("vkAllocateMemory(radv_um anchor)", res)?;
            Ok(mem)
        }) {
            Ok(mem) => Ok(*mem),
            Err(e) => Err(e.clone()),
        }
    }

    pub fn declare_identity_space(
        &self,
        base_addr: usize,
        size: usize,
        check_bvh64: bool,
    ) -> Result<bool, VkError> {
        let anchor = self.um_anchor()?;
        self.alias_map(
            anchor,
            0,
            size as u64,
            base_addr as *mut c_void,
            0,
            VK_MEMORY_ALIAS_SPACE_BIT_RADV | VK_MEMORY_ALIAS_IDENTITY_BIT_RADV,
        )?;
        let has_bvh64 = if check_bvh64 {
            self.probe_bvh64()
        } else {
            false
        };
        Ok(has_bvh64)
    }

    pub fn um_caps(&self) -> UmCaps {
        self.um_caps
    }

    pub fn probe_bvh64(&self) -> bool {
        self.um_caps.bvh64
    }

    pub fn alias_map(
        &self,
        memory: VkDeviceMemory,
        offset: u64,
        size: u64,
        address: *mut c_void,
        alias_size: u64,
        protection: u32,
    ) -> Result<*mut c_void, VkError> {
        let mut out: *mut c_void = std::ptr::null_mut();
        self.um_tag(memory, VkUmTagRADV { offset, size, pAddress: address, aliasSize: alias_size, protection, unmap: 0, ppData: &mut out })?;
        Ok(out)
    }

    /// In ABI 2 the tag's CPU maps and the card's view are separate (`radv_um.h`):
    /// `alias_map` reaches the CPU, this reaches the card, and a title range needs both. On a
    /// driver whose facts are ABI 1, or on `VK_LAYER_PENGVIN_um`, the tag already shows the range
    /// to the card and this does nothing.
    pub fn alias_bind(
        &self,
        memory: Option<VkDeviceMemory>,
        offset: u64,
        size: u64,
        address: *mut c_void,
    ) -> Result<(), VkError> {
        let Some(bind) = crate::vk::ffi::unified_memory_bind(self.inst.get_device_proc_addr, self.device) else {
            return Ok(());
        };
        let (pool, flags) = match memory {
            Some(memory) => (memory, VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN),
            None => (0, 0),
        };
        let entry = VkUnifiedMemoryBindPENGVIN { address: address as u64, size, pool, offset, flags, _pad: 0 };
        let mut failed = 0u32;
        VkError::check("vkBindUnifiedMemoryPENGVIN", unsafe {
            bind(self.device, 1, &entry, VK_UNIFIED_MEMORY_EFFECT_NOW_PENGVIN, &mut failed)
        })
    }

    pub fn alias_unmap(
        &self,
        memory: VkDeviceMemory,
        address: *mut c_void,
        size: u64,
        protection: u32,
    ) -> Result<(), VkError> {
        self.um_tag(memory, VkUmTagRADV { offset: 0, size: 0, pAddress: address, aliasSize: size, protection, unmap: 1, ppData: std::ptr::null_mut() })
    }

    pub fn host(&self) -> &super::host::Host {
        self.host.get_or_init(|| super::host::Host::resolve(self))
    }

    pub fn title_provider(&self) -> Result<&Provider, &Refusal> {
        self.title_provider.as_ref()
    }

    pub fn sparse_queue(&self) -> Option<&VkQueueHandle> {
        self.sparse_queue.as_ref()
    }

    pub fn arena_facts(&self) -> Option<ArenaFacts> {
        self.arena_facts
    }

    #[cfg(test)]
    pub(super) fn arena_host(&self) -> Option<arena::On<'_>> {
        Some(arena::On {
            device: self.device,
            dev: &self.dev,
            get_device_proc_addr: self.inst.get_device_proc_addr,
            queue: self.sparse_queue.clone()?,
            copy: self.transfer_queue.clone(),
            families: &self.shared_families,
            memory: &self.memory_properties,
            acceleration_structure: self.extensions.acceleration_structure,
            capture_replay: false,
        })
    }

    pub fn card_waits(&self) -> Result<super::provider::CardWaits, VkResult> {
        let lanes = &crate::d3d12x::sync::lane_points;
        self.title_provider()
            .map_or(Ok(super::provider::CardWaits::Ready(Vec::new())), |provider| {
                provider.card_waits(lanes)
            })
    }

    pub fn standing_waits(&self) -> Vec<(VkSemaphore, u64)> {
        self.title_provider()
            .map_or_else(|_| Vec::new(), super::provider::Provider::standing_waits)
    }

    pub fn wait_card(&self, semaphore: VkSemaphore, value: u64) -> Result<(), VkResult> {
        let info = VkSemaphoreWaitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            semaphoreCount: 1,
            pSemaphores: &semaphore,
            pValues: &value,
        };
        let waited = wait_gpu(u64::MAX, "VK_ERROR_DEVICE_LOST waiting for card memory", |ns| unsafe {
            (self.dev.wait_semaphores)(self.device, &info, ns)
        });
        if waited == VK_SUCCESS {
            Ok(())
        } else {
            Err(waited)
        }
    }

    pub fn card_waits_unlocked(&self) -> Result<Vec<(VkSemaphore, u64)>, VkResult> {
        loop {
            match self.card_waits()? {
                super::provider::CardWaits::Ready(waits) => return Ok(waits),
                super::provider::CardWaits::Wait(sem, val) => self.wait_card(sem, val)?,
            }
        }
    }

    pub fn cmd_wait_memory(&self, cmd: VkCommandBuffer, wait: VkUmWaitTagRADV) -> Result<(), VkError> {
        let set_tag = self
            .dev
            .set_debug_utils_object_tag
            .ok_or_else(|| VkError::Unsupported("vkSetDebugUtilsObjectTagEXT not available".into()))?;
        let info = VkDebugUtilsObjectTagInfoEXT {
            sType: VK_STRUCTURE_TYPE_DEBUG_UTILS_OBJECT_TAG_INFO_EXT,
            pNext: std::ptr::null(),
            objectType: VK_OBJECT_TYPE_COMMAND_BUFFER,
            objectHandle: cmd as u64,
            tagName: VK_UM_WAIT_TAG_RADV,
            tagSize: size_of::<VkUmWaitTagRADV>(),
            pTag: (&raw const wait).cast(),
        };
        VkError::check("vkSetDebugUtilsObjectTagEXT(radv_um wait)", unsafe { set_tag(self.device, &info) })
    }

    pub fn clock_write(&self) -> bool {
        self.um_caps.timestamp
    }

    pub fn cmd_write_clock(&self, cmd: VkCommandBuffer, address: u64) -> Result<(), VkError> {
        let set_tag = self
            .dev
            .set_debug_utils_object_tag
            .ok_or_else(|| VkError::Unsupported("vkSetDebugUtilsObjectTagEXT not available".into()))?;
        if !self.clock_write() {
            return Err(VkError::Unsupported(
                "this RADV build does not answer the radv_um timestamp tag".into(),
            ));
        }
        let tag = VkUmTimestampTagRADV { address };
        let info = VkDebugUtilsObjectTagInfoEXT {
            sType: VK_STRUCTURE_TYPE_DEBUG_UTILS_OBJECT_TAG_INFO_EXT,
            pNext: std::ptr::null(),
            objectType: VK_OBJECT_TYPE_COMMAND_BUFFER,
            objectHandle: cmd as u64,
            tagName: VK_UM_TIMESTAMP_TAG_RADV,
            tagSize: size_of::<VkUmTimestampTagRADV>(),
            pTag: (&raw const tag).cast(),
        };
        VkError::check("vkSetDebugUtilsObjectTagEXT(radv_um timestamp)", unsafe { set_tag(self.device, &info) })
    }

    fn um_tag(&self, memory: VkDeviceMemory, tag: VkUmTagRADV) -> Result<(), VkError> {
        let set_tag = self
            .dev
            .set_debug_utils_object_tag
            .ok_or_else(|| VkError::Unsupported("vkSetDebugUtilsObjectTagEXT not available".into()))?;
        let info = VkDebugUtilsObjectTagInfoEXT {
            sType: VK_STRUCTURE_TYPE_DEBUG_UTILS_OBJECT_TAG_INFO_EXT,
            pNext: std::ptr::null(),
            objectType: VK_OBJECT_TYPE_DEVICE_MEMORY,
            objectHandle: memory,
            tagName: VK_UM_TAG_RADV,
            tagSize: size_of::<VkUmTagRADV>(),
            pTag: (&raw const tag).cast(),
        };
        VkError::check("vkSetDebugUtilsObjectTagEXT(radv_um)", unsafe { set_tag(self.device, &info) })
    }

    pub fn query_raw_info<T>(&self, info: &mut T) -> Result<(), VkError> {
        let anchor = self.um_anchor()?;
        self.alias_map(
            anchor,
            0,
            VK_WHOLE_SIZE,
            (info as *mut T).cast(),
            size_of::<T>() as u64,
            VK_MEMORY_ALIAS_RAW_INFO_BIT_RADV,
        )?;
        Ok(())
    }


    pub fn pipeline_cache_data(&self) -> Result<Vec<u8>, VkError> {
        let mut size = 0usize;
        VkError::check(
            "vkGetPipelineCacheData(size)",
            unsafe {
                (self.dev.get_pipeline_cache_data)(
                    self.device,
                    self.pipeline_cache,
                    &mut size,
                    std::ptr::null_mut(),
                )
            },
        )?;
        let mut data = vec![0u8; size];
        if size > 0 {
            VkError::check("vkGetPipelineCacheData", unsafe {
                (self.dev.get_pipeline_cache_data)(
                    self.device,
                    self.pipeline_cache,
                    &mut size,
                    data.as_mut_ptr().cast(),
                )
            })?;
            data.truncate(size);
        }
        Ok(data)
    }

    pub fn cmd_bind_index_buffer2(
        &self,
        cmd: VkCommandBuffer,
        buffer: VkBuffer,
        offset: VkDeviceSize,
        size: VkDeviceSize,
        index_type: u32,
    ) -> Result<(), VkError> {
        let f = self.dev.cmd_bind_index_buffer2_khr.ok_or_else(|| {
            VkError::Unsupported("vkCmdBindIndexBuffer2KHR not available".into())
        })?;
        unsafe { f(cmd, buffer, offset, size, index_type) };
        Ok(())
    }
}

impl Drop for VkContext {
    fn drop(&mut self) {
        let _ = unsafe { (self.dev.device_wait_idle)(self.device) };
        self.descriptors.destroy_all();
        if let Ok(Provider::Arena(memory)) = &self.title_provider {
            unsafe { memory.destroy() };
        }
        if let Some(Ok(anchor)) = self.um_anchor.get() {
            unsafe { (self.dev.free_memory)(self.device, *anchor, std::ptr::null()) };
        }
        if self.pipeline_cache != VK_NULL_HANDLE {
            unsafe {
                (self.dev.destroy_pipeline_cache)(self.device, self.pipeline_cache, std::ptr::null())
            };
        }
        if self.device != 0 {
            if pengvin_probe::ON {
                super::probe::release(self.device);
            }
            unsafe { (self.dev.destroy_device)(self.device, std::ptr::null()) };
        }
        if self.instance != 0 {
            unsafe { (self.inst.destroy_instance)(self.instance, std::ptr::null()) };
        }
    }
}


pub const MAX_FAMILY_QUEUES: u32 = 8;
pub const MAX_TRANSFER_QUEUES: u32 = 2;

struct QueuePlan {
    family_counts: Vec<(u32, u32)>,
    graphics: (u32, u32),
    compute: (u32, u32),
    transfer: (u32, u32),
    graphics_sparse: bool,
    graphics_timestamp_valid_bits: u32,
    compute_timestamp_valid_bits: u32,
    spare: Option<u32>,
    arena: Option<(u32, u32)>,
}

impl QueuePlan {
    fn created(&self) -> Vec<(u32, u32)> {
        let mut counts = self.family_counts.clone();
        if let Some((family, index)) = self.arena {
            match counts.iter_mut().find(|(f, _)| *f == family) {
                Some((_, count)) => *count = (*count).max(index + 1),
                None => counts.push((family, index + 1)),
            }
        }
        counts
    }
}

const SPECIAL_QUEUES: u32 = 0x20 | 0x40 | 0x100;

fn shared_family_list(roles: [u32; 3], arena: Option<u32>) -> Vec<u32> {
    let mut f = roles.to_vec();
    f.extend(arena);
    f.sort_unstable();
    f.dedup();
    f
}

fn arena_queue(families: &[VkQueueFamilyProperties], taken: &[(u32, u32)]) -> Option<(u32, u32)> {
    let binds = |f: &VkQueueFamilyProperties| f.queueFlags & VK_QUEUE_SPARSE_BINDING_BIT != 0 && f.queueCount > 0;
    let binds_only = |f: &VkQueueFamilyProperties| {
        binds(f) && f.queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | SPECIAL_QUEUES) == 0
    };
    let taken_of = |family: usize| taken.iter().find(|&&(f, _)| f as usize == family).map_or(0, |&(_, n)| n);
    let own = families
        .iter()
        .enumerate()
        .find(|&(i, f)| binds_only(f) && taken_of(i) < f.queueCount)
        .map(|(i, _)| (i as u32, taken_of(i)));
    let shared = |fits: &dyn Fn(&VkQueueFamilyProperties) -> bool| {
        taken.iter().find(|&&(f, _)| families.get(f as usize).is_some_and(fits)).map(|&(f, _)| (f, 0))
    };
    own.or_else(|| shared(&binds_only)).or_else(|| shared(&binds))
}

fn max_buffer_size(inst: &VkInstanceFns, physical: VkPhysicalDevice) -> u64 {
    let mut maintenance4 = VkPhysicalDeviceMaintenance4Properties {
        sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_4_PROPERTIES,
        pNext: std::ptr::null_mut(),
        maxBufferSize: 0,
    };
    let mut props2 = VkPhysicalDeviceProperties2 {
        sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        pNext: (&raw mut maintenance4).cast(),
        properties: unsafe { std::mem::zeroed() },
    };
    unsafe { (inst.get_physical_device_properties2)(physical, &mut props2) };
    maintenance4.maxBufferSize
}

fn supports_device_time_domain(
    lib: &VulkanLibrary,
    instance: VkInstance,
    physical: VkPhysicalDevice,
    name: &std::ffi::CStr,
) -> bool {
    type Domains = unsafe extern "system" fn(VkPhysicalDevice, *mut u32, *mut i32) -> VkResult;
    const DEVICE_TIME_DOMAIN: i32 = 0;
    let Some(domains) = (unsafe { lib.load_instance_fn::<Domains>(instance, name) }) else {
        return false;
    };
    let mut count = 0;
    if unsafe { domains(physical, &mut count, std::ptr::null_mut()) } != VK_SUCCESS {
        return false;
    }
    let mut values = vec![-1; count as usize];
    let result = unsafe { domains(physical, &mut count, values.as_mut_ptr()) };
    result == VK_SUCCESS && values[..count as usize].contains(&DEVICE_TIME_DOMAIN)
}

fn plan_queues(
    physical: VkPhysicalDevice,
    inst: &VkInstanceFns,
    facts: QueueFacts,
) -> Result<QueuePlan, VkError> {
    let mut count = 0u32;
    unsafe {
        (inst.get_physical_device_queue_family_properties)(physical, &mut count, std::ptr::null_mut())
    };
    let mut families = vec![VkQueueFamilyProperties::default(); count as usize];
    unsafe {
        (inst.get_physical_device_queue_family_properties)(
            physical,
            &mut count,
            families.as_mut_ptr(),
        )
    };
    plan_from_families(&families, facts)
}

fn plan_from_families(
    families: &[VkQueueFamilyProperties],
    facts: QueueFacts,
) -> Result<QueuePlan, VkError> {
    let gfx_family = families
        .iter()
        .position(|f| (f.queueFlags & VK_QUEUE_GRAPHICS_BIT) != 0 && f.queueCount > 0)
        .ok_or_else(|| VkError::Unsupported("physical device has no graphics queue family".into()))?
        as u32;

    let dedicated_compute = if facts.extra_groups_costly || !facts.async_compute {
        None
    } else {
        families.iter().position(|f| {
            (f.queueFlags & VK_QUEUE_COMPUTE_BIT) != 0
                && (f.queueFlags & VK_QUEUE_GRAPHICS_BIT) == 0
                && f.queueCount > 0
        })
    };

    let dedicated_transfer = families.iter().position(|f| {
        let g = f.minImageTransferGranularity;
        (f.queueFlags & VK_QUEUE_TRANSFER_BIT) != 0
            && [g.width, g.height, g.depth] == [1, 1, 1]
            && (f.queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) == 0
            && f.queueCount > 0
    });

    let mut family_counts: Vec<(u32, u32)> = vec![(gfx_family, 1)];
    let graphics = (gfx_family, 0);
    let compute = match dedicated_compute {
        Some(f) => {
            family_counts.push((f as u32, families[f].queueCount.min(MAX_FAMILY_QUEUES)));
            (f as u32, 0)
        }
        None => graphics,
    };
    let transfer = match dedicated_transfer {
        Some(f) => {
            let leaves_one = families[f].queueFlags & VK_QUEUE_SPARSE_BINDING_BIT != 0 && families[f].queueCount > 1;
            let cap = if facts.provider_takes_a_queue && leaves_one {
                1
            } else {
                MAX_TRANSFER_QUEUES
            };
            family_counts.push((f as u32, families[f].queueCount.min(cap)));
            (f as u32, 0)
        }
        None => compute,
    };

    let arena = facts.provider_takes_a_queue.then(|| arena_queue(families, &family_counts)).flatten();
    let spare = families
        .iter()
        .enumerate()
        .position(|(i, f)| {
            f.queueCount > 0
                && f.queueFlags & SPECIAL_QUEUES == 0
                && !family_counts.iter().any(|&(u, _)| u == i as u32)
                && arena.is_none_or(|(u, _)| u != i as u32)
        })
        .map(|i| i as u32);
    Ok(QueuePlan {
        family_counts,
        spare,
        arena,
        graphics,
        compute,
        transfer,
        graphics_sparse: families[gfx_family as usize].queueFlags & VK_QUEUE_SPARSE_BINDING_BIT != 0,
        graphics_timestamp_valid_bits: families[gfx_family as usize].timestampValidBits,
        compute_timestamp_valid_bits: families[compute.0 as usize].timestampValidBits,
    })
}

fn lane_queues(plan: &QueuePlan) -> Vec<(u32, u32)> {
    let mut lanes = vec![plan.graphics];
    for family in [plan.compute.0, plan.transfer.0] {
        if family == plan.graphics.0 || lanes.iter().any(|&(f, _)| f == family) {
            continue;
        }
        let count = plan.family_counts.iter().find(|&&(f, _)| f == family).map_or(0, |&(_, n)| n);
        lanes.extend((0..count).map(|index| (family, index)));
    }
    lanes
}

pub const URGENT_QUEUE_INDEX: u32 = 3;
pub const URGENT_MIN_COMPUTE_QUEUES: usize = URGENT_QUEUE_INDEX as usize + 1;

fn urgent_lane_of(lanes: &[(u32, u32)], graphics_family: u32, compute_family: u32) -> Option<usize> {
    if compute_family == graphics_family
        || lanes.iter().filter(|&&(f, _)| f == compute_family).count() < URGENT_MIN_COMPUTE_QUEUES
    {
        return None;
    }
    lanes.iter().position(|&q| q == (compute_family, URGENT_QUEUE_INDEX))
}

pub(crate) fn buffer_create_info(size: u64, usage: VkFlags, families: &[u32], next: *const c_void) -> VkBufferCreateInfo {
    VkBufferCreateInfo {
        sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        pNext: next,
        flags: 0,
        size,
        usage,
        sharingMode: if families.len() > 1 { VK_SHARING_MODE_CONCURRENT } else { VK_SHARING_MODE_EXCLUSIVE },
        queueFamilyIndexCount: families.len() as u32,
        pQueueFamilyIndices: families.as_ptr(),
    }
}

fn shared_queue<T: Clone>(table: &mut Vec<((u32, u32), T)>, key: (u32, u32), make: impl FnOnce() -> T) -> T {
    if let Some((_, existing)) = table.iter().find(|(k, _)| *k == key) {
        return existing.clone();
    }
    let made = make();
    table.push((key, made.clone()));
    made
}

fn enumerate_instance_extensions(lib: &VulkanLibrary) -> Result<HashSet<String>, VkError> {
    let f: PFN_vkEnumerateInstanceExtensionProperties = unsafe {
        lib.load_instance_fn(0, c"vkEnumerateInstanceExtensionProperties")
            .ok_or_else(|| {
                VkError::Loader("missing vkEnumerateInstanceExtensionProperties".into())
            })?
    };
    let mut count = 0u32;
    VkError::check("vkEnumerateInstanceExtensionProperties", unsafe {
        f(std::ptr::null(), &mut count, std::ptr::null_mut())
    })?;
    let mut exts = vec![VkExtensionProperties::default(); count as usize];
    if count > 0 {
        VkError::check("vkEnumerateInstanceExtensionProperties", unsafe {
            f(std::ptr::null(), &mut count, exts.as_mut_ptr())
        })?;
    }
    Ok(exts
        .iter()
        .map(|e| unsafe { CStr::from_ptr(e.extensionName.as_ptr()) }.to_string_lossy().into_owned())
        .collect())
}

fn device_extension_revision(physical: VkPhysicalDevice, inst: &VkInstanceFns, name: &str) -> Option<u32> {
    let mut count = 0u32;
    let res = unsafe { (inst.enumerate_device_extension_properties)(physical, std::ptr::null(), &mut count, std::ptr::null_mut()) };
    if res != VK_SUCCESS || count == 0 {
        return None;
    }
    let mut exts = vec![VkExtensionProperties::default(); count as usize];
    let res = unsafe { (inst.enumerate_device_extension_properties)(physical, std::ptr::null(), &mut count, exts.as_mut_ptr()) };
    if res != VK_SUCCESS && res != VK_INCOMPLETE {
        return None;
    }
    exts.iter()
        .take(count as usize)
        .find(|e| unsafe { CStr::from_ptr(e.extensionName.as_ptr()) }.to_bytes() == name.as_bytes())
        .map(|e| e.specVersion)
}

fn enumerate_device_extensions(
    physical: VkPhysicalDevice,
    inst: &VkInstanceFns,
) -> Result<HashSet<String>, VkError> {
    let mut count = 0u32;
    VkError::check("vkEnumerateDeviceExtensionProperties", unsafe {
        (inst.enumerate_device_extension_properties)(
            physical,
            std::ptr::null(),
            &mut count,
            std::ptr::null_mut(),
        )
    })?;
    let mut exts = vec![VkExtensionProperties::default(); count as usize];
    if count > 0 {
        VkError::check("vkEnumerateDeviceExtensionProperties", unsafe {
            (inst.enumerate_device_extension_properties)(
                physical,
                std::ptr::null(),
                &mut count,
                exts.as_mut_ptr(),
            )
        })?;
    }
    Ok(exts
        .iter()
        .map(|e| unsafe { CStr::from_ptr(e.extensionName.as_ptr()) }.to_string_lossy().into_owned())
        .collect())
}

fn select_physical_device(
    instance: VkInstance,
    inst: &VkInstanceFns,
) -> Result<(VkPhysicalDevice, VkPhysicalDeviceProperties), VkError> {
    let mut count = 0u32;
    VkError::check("vkEnumeratePhysicalDevices", unsafe {
        (inst.enumerate_physical_devices)(instance, &mut count, std::ptr::null_mut())
    })?;
    if count == 0 {
        return Err(VkError::Unsupported("no Vulkan physical devices found".into()));
    }
    let mut devices = vec![0usize; count as usize];
    VkError::check("vkEnumeratePhysicalDevices", unsafe {
        (inst.enumerate_physical_devices)(instance, &mut count, devices.as_mut_ptr())
    })?;

    // Serial build (run34): env device selection by PCI address (per-die lanes).
    // Unset => historical best-score pick unchanged.
    let want_pci = std::env::var("PENGVIN_GPU_PCI")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    if want_pci.is_some() {
        tracing::info!(enum_count = devices.len(), "PENGVIN_GPU_PCI enumerate count");
    }
    if want_pci.is_some() {
        tracing::info!(enum_count = devices.len(), "PENGVIN_GPU_PCI enumerate count");
    }
    if want_pci.is_some() {
        tracing::info!(enum_count = devices.len(), "PENGVIN_GPU_PCI enumerate count");
    }
    let mut best: Option<(u64, VkPhysicalDevice, VkPhysicalDeviceProperties)> = None;
    for &phys in &devices {
        let mut p: VkPhysicalDeviceProperties = unsafe { std::mem::zeroed() };
        unsafe { (inst.get_physical_device_properties)(phys, &mut p) };
        if let Some(want) = &want_pci {
            let mut pci: VkPhysicalDevicePCIBusInfoPropertiesEXT = unsafe { std::mem::zeroed() };
            pci.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT;
            let mut props2 = VkPhysicalDeviceProperties2 {
                sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                pNext: (&raw mut pci).cast(),
                properties: unsafe { std::mem::zeroed() },
            };
            unsafe { (inst.get_physical_device_properties2)(phys, &mut props2) };
            let got = format!(
                "{:04x}:{:02x}:{:02x}.{}",
                pci.pciDomain, pci.pciBus, pci.pciDevice, pci.pciFunction
            );
            tracing::info!(
                pci_candidate = %got,
                pci_want = %want,
                device = %c_bytes_to_string(&p.deviceName),
                api_version = format_args!("{:#010x}", p.apiVersion),
                "PENGVIN_GPU_PCI candidate PCI read"
            );
            if got != *want {
                continue;
            }
            tracing::info!(
                pci = %got,
                device = %c_bytes_to_string(&p.deviceName),
                "PENGVIN_GPU_PCI: physical device selected by PCI address"
            );
        }
        if p.apiVersion < VK_API_VERSION_1_3 {
            continue;
        }
        let mut mem: VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        unsafe { (inst.get_physical_device_memory_properties)(phys, &mut mem) };
        let score = super::host::Host::preference(&p, &mem);
        if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
            best = Some((score, phys, p));
        }
    }

    match best {
        Some((_, phys, p)) => Ok((phys, p)),
        None => Err(VkError::Unsupported(match &want_pci {
            Some(want) => {
                format!("PENGVIN_GPU_PCI={want}: no Vulkan 1.3+ physical device at that PCI address")
            }
            None => "no Vulkan 1.3+ physical device available".into(),
        })),
    }
}

fn c_bytes_to_string(bytes: &[u8]) -> String {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..len]).into_owned()
}

static DEVICE_FAULT: OnceLock<(VkDevice, PFN_vkGetDeviceFaultInfoEXT, u64)> = OnceLock::new();

pub fn fault_window(reported: u64, precision: u64) -> (u64, u64) {
    let mask = precision.max(1).next_power_of_two() - 1;
    let start = reported & !mask;
    (start, (reported | mask) - start + 1)
}

pub fn report_device_fault() -> Vec<(u64, u64)> {
    let Some(&(device, get, shadow_mask)) = DEVICE_FAULT.get() else {
        tracing::warn!("device fault: VK_EXT_device_fault is not enabled, nothing to ask the driver");
        return Vec::new();
    };
    let mut counts = VkDeviceFaultCountsEXT {
        sType: VK_STRUCTURE_TYPE_DEVICE_FAULT_COUNTS_EXT,
        pNext: std::ptr::null_mut(),
        addressInfoCount: 0,
        vendorInfoCount: 0,
        vendorBinarySize: 0,
    };
    let res = unsafe { get(device, &mut counts, std::ptr::null_mut()) };
    if res < 0 {
        tracing::error!(res, "device fault: vkGetDeviceFaultInfoEXT (counts) failed");
        return Vec::new();
    }
    let mut binary = Vec::<u8>::new();
    if binary.try_reserve_exact(counts.vendorBinarySize as usize).is_err() {
        tracing::error!(bytes = counts.vendorBinarySize, "device fault: no memory for the driver report");
        return Vec::new();
    }
    let mut addresses = vec![VkDeviceFaultAddressInfoEXT::default(); counts.addressInfoCount as usize];
    let mut vendors = vec![
        VkDeviceFaultVendorInfoEXT { description: [0; 256], vendorFaultCode: 0, vendorFaultData: 0 };
        counts.vendorInfoCount as usize
    ];
    let mut info = VkDeviceFaultInfoEXT {
        sType: VK_STRUCTURE_TYPE_DEVICE_FAULT_INFO_EXT,
        pNext: std::ptr::null_mut(),
        description: [0; 256],
        pAddressInfos: addresses.as_mut_ptr(),
        pVendorInfos: vendors.as_mut_ptr(),
        pVendorBinaryData: if binary.capacity() == 0 {
            std::ptr::null_mut()
        } else {
            binary.as_mut_ptr().cast()
        },
    };
    let res = unsafe { get(device, &mut counts, &mut info) };
    let text = |c: &[c_char; 256]| unsafe { std::ffi::CStr::from_ptr(c.as_ptr()) }.to_string_lossy().into_owned();
    tracing::error!(
        res,
        addresses = counts.addressInfoCount,
        vendor_records = counts.vendorInfoCount,
        description = %text(&info.description),
        "device fault: what the driver says about the loss (VK_EXT_device_fault)"
    );
    let kind = |t: u32| match t {
        0 => "none",
        1 => "read invalid",
        2 => "write invalid",
        3 => "execute invalid",
        4 => "instruction pointer unknown",
        5 => "instruction pointer invalid",
        6 => "instruction pointer fault",
        _ => "other",
    };
    let mut named = Vec::new();
    for a in addresses.iter().take(counts.addressInfoCount as usize) {
        tracing::error!(
            kind = kind(a.addressType),
            address = format_args!("{:#x}", a.reportedAddress),
            precision = a.addressPrecision,
            "device fault: an address the driver names"
        );
        if let Some(t) = super::smem_shadow::smem_shadow_target(a.reportedAddress, a.addressPrecision, shadow_mask) {
            tracing::error!(
                address = format_args!("{:#x}", a.reportedAddress),
                precision = a.addressPrecision,
                "device fault: {} of {:#x}+{:#x}, {} (the driver's address rewrite; the lookups below use the reported address)",
                t.kind.text(),
                t.start,
                t.len,
                t.position.text()
            );
        }
        named.push((a.reportedAddress, a.addressPrecision));
    }
    for v in vendors.iter().take(counts.vendorInfoCount as usize) {
        tracing::error!(
            code = format_args!("{:#x}", v.vendorFaultCode),
            data = format_args!("{:#x}", v.vendorFaultData),
            description = %text(&v.description),
            "device fault: a vendor record"
        );
    }
    named
}

fn title_submission(
    arena: bool,
    stopped: arena::Stopped<'_>,
    card_waits: &dyn Fn() -> Result<super::provider::CardWaits, VkResult>,
    wait_card: &dyn Fn(VkSemaphore, u64) -> Result<(), VkResult>,
    submit: impl FnOnce(bool, &[(VkSemaphore, u64)]) -> Result<(), VkError>,
) -> Result<(), VkError> {
    if !arena {
        return submit(false, &[]);
    }
    let mut submit = Some(submit);
    loop {
        let mut outcome: Result<Option<(VkSemaphore, u64)>, VkError> = Ok(None);
        stopped(&mut |_| {
            outcome = match card_waits() {
                Ok(super::provider::CardWaits::Ready(waits)) => {
                    submit.take().unwrap()(true, &waits).map(|()| None)
                }
                Ok(super::provider::CardWaits::Wait(sem, val)) => Ok(Some((sem, val))),
                Err(why) => Err(VkError::Vulkan("the feed's copies", why)),
            };
        })
        .map_err(|why| VkError::Vulkan("stop lanes for title memory", why))?;
        match outcome? {
            None => return Ok(()),
            Some((sem, val)) => {
                wait_card(sem, val)
                    .map_err(|why| VkError::Vulkan("vkWaitSemaphores(feed)", why))?;
            }
        }
    }
}

#[cfg(test)]
mod title_submission_tests {
    use super::*;
    use crate::vk::provider::CardWaits;

    #[test]
    fn driver_submits_directly_and_arena_keeps_lanes_stopped_until_completion() {
        let held = std::cell::Cell::new(false);
        let stopped = |submit: &mut dyn FnMut(&[(VkSemaphore, u64)])| {
            held.set(true);
            submit(&[]);
            held.set(false);
            Ok(())
        };
        let ready = || Ok(CardWaits::Ready(vec![(7, 9)]));
        let no_wait = |_, _| panic!("unexpected ring wait");
        for arena in [false, true] {
            title_submission(arena, &stopped, &ready, &no_wait, |wait, waits| {
                assert_eq!(held.get(), arena);
                assert_eq!(wait, arena);
                assert_eq!(waits, if arena { &[(7, 9)][..] } else { &[][..] });
                Ok(())
            })
            .unwrap();
            assert!(!held.get());
        }
        assert!(
            title_submission(
                true,
                &|_| Err(VK_ERROR_DEVICE_LOST),
                &ready,
                &no_wait,
                |_, _| panic!("submitted without stopping lanes")
            )
            .is_err()
        );
    }

    #[test]
    fn title_submission_releases_stopped_lanes_during_ring_full_wait() {
        let held = std::cell::Cell::new(false);
        let calls = std::cell::Cell::new(0);
        let waits = std::cell::Cell::new(0);
        let stopped = |submit: &mut dyn FnMut(&[(VkSemaphore, u64)])| {
            held.set(true);
            submit(&[]);
            held.set(false);
            Ok(())
        };
        let card_waits = || {
            assert!(held.get(), "card_waits runs with lanes stopped");
            let n = calls.get();
            calls.set(n + 1);
            if n == 0 {
                Ok(CardWaits::Wait(0xfeed, 1))
            } else {
                Ok(CardWaits::Ready(vec![(0xfeed, 2)]))
            }
        };
        let wait_card = |sem, val| {
            assert!(!held.get(), "lanes must be released during ring-full wait");
            assert_eq!((sem, val), (0xfeed, 1));
            waits.set(waits.get() + 1);
            Ok(())
        };
        let submitted = std::cell::Cell::new(0);
        title_submission(true, &stopped, &card_waits, &wait_card, |wait, card| {
            assert!(held.get());
            assert!(wait);
            assert_eq!(card, [(0xfeed, 2)]);
            submitted.set(submitted.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!((calls.get(), waits.get(), submitted.get()), (2, 1, 1));
    }
}

#[cfg(test)]
mod lane_plan_tests {
    use super::{QueuePlan, URGENT_QUEUE_INDEX, lane_queues, plan_from_families, shared_queue};
    use crate::vk::ffi::{VK_QUEUE_COMPUTE_BIT, VK_QUEUE_GRAPHICS_BIT, VkQueueFamilyProperties};
    use crate::vk::host::QueueFacts;


    use std::sync::{Arc, Mutex};

    const GFX: u32 = 0;
    const COMPUTE: u32 = 1;
    const TRANSFER: u32 = 2;

    fn plan(compute_queues: u32, transfer_queues: u32) -> QueuePlan {
        let mut family_counts = vec![(GFX, 1), (COMPUTE, compute_queues)];
        if transfer_queues > 0 {
            family_counts.push((TRANSFER, transfer_queues));
        }
        QueuePlan {
            family_counts,
            graphics: (GFX, 0),
            compute: (COMPUTE, 0),
            transfer: if transfer_queues > 0 { (TRANSFER, 0) } else { (COMPUTE, 0) },
            graphics_sparse: false,
            graphics_timestamp_valid_bits: 64,
            compute_timestamp_valid_bits: 64,
            spare: None,
            arena: None,
        }
    }

    #[test]
    fn every_lane_is_one_physical_queue() {
        for compute in [1, 2, 3, 4, 8] {
            let lanes = lane_queues(&plan(compute, 2));
            let mut unique = lanes.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), lanes.len(), "a physical queue behind two lanes would split its lock");
        }
    }

    #[test]
    fn roles_naming_one_physical_queue_share_its_mutex() {
        let mut table: Vec<((u32, u32), Arc<Mutex<()>>)> = Vec::new();
        let mut made = 0;
        let mut fetch = |key| {
            shared_queue(&mut table, key, || {
                made += 1;
                Arc::new(Mutex::new(()))
            })
        };
        let compute_role = fetch((COMPUTE, 0));
        let lane_1 = fetch((COMPUTE, 0));
        let lane_4 = fetch((COMPUTE, URGENT_QUEUE_INDEX));
        assert!(Arc::ptr_eq(&compute_role, &lane_1));
        assert!(!Arc::ptr_eq(&lane_1, &lane_4));
        let _held = lane_1.lock().unwrap();
        assert!(compute_role.try_lock().is_err(), "the shared lock serializes both roles' submits");
        assert!(lane_4.try_lock().is_ok());
        drop(_held);
        assert_eq!(made, 2);
    }

    fn queue_family(flags: u32, queues: u32) -> VkQueueFamilyProperties {
        VkQueueFamilyProperties {
            queueFlags: flags,
            queueCount: queues,
            timestampValidBits: 64,
            minImageTransferGranularity: Default::default(),
        }
    }

    #[test]
    fn async_compute_off_forces_compute_onto_the_graphics_lane() {
        let families = vec![
            queue_family(VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT, 1),
            queue_family(VK_QUEUE_COMPUTE_BIT, 4),
        ];
        let facts = |async_compute| QueueFacts {
            extra_groups_costly: false,
            provider_takes_a_queue: false,
            async_compute,
        };
        let on = plan_from_families(&families, facts(true)).expect("a graphics family exists");
        assert_eq!(on.compute, (COMPUTE, 0));
        assert!(on.family_counts.iter().any(|&(f, c)| f == COMPUTE && c == 4));
        let off = plan_from_families(&families, facts(false)).expect("a graphics family exists");
        assert_eq!(off.compute, off.graphics);
        assert!(!off.family_counts.iter().any(|&(f, _)| f == COMPUTE));
    }
}

#[cfg(test)]
mod um_caps_tests {
    use super::*;

    #[test]
    fn an_asked_arena_does_not_fail_on_a_foreign_unified_memory_abi() {
        let answer = UnifiedMemoryFacts::OtherAbi { driver: VK_UNIFIED_MEMORY_ABI_VERSION_PENGVIN + 1 };
        assert!(um_caps_for(answer, false).is_err(), "a foreign ABI still fails without the ask");
        assert_eq!(um_caps_for(answer, true).unwrap().abi, None);
    }
}
