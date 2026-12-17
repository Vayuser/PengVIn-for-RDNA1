
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]
#![allow(clippy::too_many_arguments)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub type PfnSysvVoid = unsafe extern "C" fn();
pub type PfnWin64Void = unsafe extern "win64" fn();
pub type PfnNativeGipa = unsafe extern "C" fn(usize, *const c_char) -> Option<PfnSysvVoid>;
pub type PfnNativeGdpa = unsafe extern "C" fn(usize, *const c_char) -> Option<PfnSysvVoid>;

struct NativeVulkan {
    /// `libvulkan.so.1`'s handle: its exports are every core command, device-level included.
    lib: usize,
    gipa: PfnNativeGipa,
    gdpa: PfnNativeGdpa,
}

static NATIVE_VK: OnceLock<Option<NativeVulkan>> = OnceLock::new();
static DEVICE_GDPA: AtomicUsize = AtomicUsize::new(0);

fn native_vk() -> Option<&'static NativeVulkan> {
    NATIVE_VK
        .get_or_init(|| {
            // SAFETY: open native Linux Vulkan loader once for the process.
            let lib = unsafe {
                libc::dlopen(
                    c"libvulkan.so.1".as_ptr(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                )
            };
            if lib.is_null() {
                return None;
            }
            // SAFETY: look up standard Vulkan loader entry points.
            let gipa_sym = unsafe { libc::dlsym(lib, c"vkGetInstanceProcAddr".as_ptr()) };
            let gdpa_sym = unsafe { libc::dlsym(lib, c"vkGetDeviceProcAddr".as_ptr()) };
            if gipa_sym.is_null() || gdpa_sym.is_null() {
                return None;
            }
            // SAFETY: symbols match Vulkan loader C ABI signatures.
            unsafe {
                Some(NativeVulkan {
                    lib: lib as usize,
                    gipa: std::mem::transmute::<*mut c_void, PfnNativeGipa>(gipa_sym),
                    gdpa: std::mem::transmute::<*mut c_void, PfnNativeGdpa>(gdpa_sym),
                })
            }
        })
        .as_ref()
}

pub fn native_loaded() -> bool {
    native_vk().is_some()
}

pub fn device_proc_addr(native_gdpa: PfnNativeGdpa) -> usize {
    DEVICE_GDPA.store(native_gdpa as usize, Ordering::Release);
    vkGetDeviceProcAddr_win64 as *const () as usize
}

pub fn instance_proc_addr() -> usize {
    vkGetInstanceProcAddr_win64 as *const () as usize
}

/// A `const VkAllocationCallbacks *` from the DLL. Its callbacks are `win64` code, which the
/// native driver would call as SysV, so the driver gets null and allocates with its own
/// allocator; every create and its destroy pass through here alike.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Allocator(*const c_void);

trait Forward: Copy {
    type Native;
    fn native(self) -> Self::Native;
}

impl Forward for Allocator {
    type Native = *const c_void;
    fn native(self) -> *const c_void {
        std::ptr::null()
    }
}

macro_rules! forward_as_is {
    ( $( $t:ty ),* ) => {
        $( impl Forward for $t {
            type Native = $t;
            fn native(self) -> $t {
                self
            }
        } )*
    };
}

forward_as_is!(
    u32, u64, usize, i32, f32, *const c_char, *const c_void, *const f32, *const u32, *const u64,
    *const usize, *mut c_void, *mut *mut c_void, *mut u32, *mut u64, *mut usize
);

macro_rules! def_vk_thunks {
    (
        $( $name:ident ( $( $arg:ident : $ty:ty ),* ) -> $ret:ty ; )*
    ) => {
        mod slots {
            use super::*;
            $(
                pub static $name: AtomicUsize = AtomicUsize::new(0);
            )*
        }

        mod wrappers {
            use super::*;
            $(
                pub unsafe extern "win64" fn $name( $( $arg : $ty ),* ) -> $ret {
                    let raw = slots::$name.load(Ordering::Acquire);
                    // SAFETY: slot is populated before its wrapper address is handed out.
                    let f: unsafe extern "C" fn( $( <$ty as Forward>::Native ),* ) -> $ret =
                        unsafe { std::mem::transmute(raw) };
                    // SAFETY: forwarded Vulkan call.
                    unsafe { f( $( Forward::native($arg) ),* ) }
                }
            )*
        }

        fn bind_thunk(name: &str, native: usize) -> Option<PfnWin64Void> {
            macro_rules! match_entry {
                ( $n:ident ) => {{
                    slots::$n.store(native, Ordering::Release);
                    // SAFETY: function pointer cast to opaque `PfnWin64Void`.
                    Some(unsafe { std::mem::transmute::<*const (), PfnWin64Void>(wrappers::$n as *const ()) })
                }};
            }
            let thunk = match name {
                $( stringify!($name) => match_entry!($name), )*
                _ => None,
            };
            let override_fn: Option<*const ()> = match name {
                // The DLL's presents are counted (`dll_presents`), so frame generation's shown frames can be told
                // from the title's.
                "vkQueuePresentKHR" => Some(counted_present as *const ()),
                // RADV leaves `deviceLUIDValid` zero; Windows FidelityFX DLLs check it before `D3DKMT*`.
                "vkGetPhysicalDeviceProperties2" => Some(props2_with_luid as *const ()),
                "vkGetPhysicalDeviceProperties2KHR" => Some(props2_khr_with_luid as *const ()),
                // The DLLs' own search for host-visible memory finds device-local memory where it can
                // (`prefer_device_local_host_memory`).
                "vkGetPhysicalDeviceMemoryProperties" => Some(memory_props as *const ()),
                "vkGetPhysicalDeviceMemoryProperties2" => Some(memory_props2 as *const ()),
                "vkGetPhysicalDeviceMemoryProperties2KHR" => Some(memory_props2_khr as *const ()),
                _ => None,
            };
            if let Some(f) = override_fn {
                // SAFETY: function pointer cast to opaque `PfnWin64Void`.
                return thunk.map(|_| unsafe { std::mem::transmute::<*const (), PfnWin64Void>(f) });
            }
            thunk
        }

        unsafe extern "win64" fn counted_present(queue: usize, info: *const c_void) -> i32 {
            // SAFETY: the DLL's own present, forwarded as the plain thunk would.
            let result = unsafe { wrappers::vkQueuePresentKHR(queue, info) };
            if matches!(result, 0 | 1_000_001_003) { // VK_SUCCESS or VK_SUBOPTIMAL_KHR
                DLL_PRESENTS.fetch_add(1, Ordering::Relaxed);
            }
            result
        }

        unsafe extern "win64" fn memory_props(phys: usize, pProps: *mut c_void) {
            // SAFETY: forwarded to `vkGetPhysicalDeviceMemoryProperties`; the DLL's `pProps` is the struct it fills.
            unsafe {
                wrappers::vkGetPhysicalDeviceMemoryProperties(phys, pProps);
                prefer_device_local_host_memory(&mut *pProps.cast::<VkPhysicalDeviceMemoryProperties>());
            }
        }

        unsafe extern "win64" fn memory_props2(phys: usize, pProps: *mut c_void) {
            // SAFETY: forwarded to `vkGetPhysicalDeviceMemoryProperties2`; the DLL's `pProps` is the struct it fills.
            unsafe {
                wrappers::vkGetPhysicalDeviceMemoryProperties2(phys, pProps);
                prefer_device_local_host_memory(&mut (*pProps.cast::<VkPhysicalDeviceMemoryProperties2>()).memory_properties);
            }
        }

        unsafe extern "win64" fn memory_props2_khr(phys: usize, pProps: *mut c_void) {
            // SAFETY: forwarded to `vkGetPhysicalDeviceMemoryProperties2KHR`; the DLL's `pProps` is the struct it fills.
            unsafe {
                wrappers::vkGetPhysicalDeviceMemoryProperties2KHR(phys, pProps);
                prefer_device_local_host_memory(&mut (*pProps.cast::<VkPhysicalDeviceMemoryProperties2>()).memory_properties);
            }
        }

        unsafe extern "win64" fn props2_with_luid(phys: usize, pProps: *mut c_void) {
            // SAFETY: forwarded to `vkGetPhysicalDeviceProperties2`; caller owns `pProps`.
            unsafe {
                wrappers::vkGetPhysicalDeviceProperties2(phys, pProps);
                fill_missing_luid(pProps);
            }
        }

        unsafe extern "win64" fn props2_khr_with_luid(phys: usize, pProps: *mut c_void) {
            // SAFETY: forwarded to `vkGetPhysicalDeviceProperties2KHR`; caller owns `pProps`.
            unsafe {
                wrappers::vkGetPhysicalDeviceProperties2KHR(phys, pProps);
                fill_missing_luid(pProps);
            }
        }
    };
}

def_vk_thunks! {
    vkEnumerateInstanceVersion(pApiVersion: *mut u32) -> i32;
    vkEnumerateInstanceExtensionProperties(pLayerName: *const c_char, pCount: *mut u32, pProps: *mut c_void) -> i32;
    vkEnumerateInstanceLayerProperties(pCount: *mut u32, pProps: *mut c_void) -> i32;
    vkCreateInstance(pCreateInfo: *const c_void, pAllocator: Allocator, pInstance: *mut usize) -> i32;
    vkDestroyInstance(instance: usize, pAllocator: Allocator) -> ();
    vkEnumeratePhysicalDevices(instance: usize, pCount: *mut u32, pDevices: *mut usize) -> i32;
    vkGetPhysicalDeviceFeatures(phys: usize, pFeatures: *mut c_void) -> ();
    vkGetPhysicalDeviceFeatures2(phys: usize, pFeatures: *mut c_void) -> ();
    vkGetPhysicalDeviceFeatures2KHR(phys: usize, pFeatures: *mut c_void) -> ();
    vkGetPhysicalDeviceProperties(phys: usize, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceProperties2(phys: usize, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceProperties2KHR(phys: usize, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceFormatProperties(phys: usize, format: u32, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceFormatProperties2(phys: usize, format: u32, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceImageFormatProperties(phys: usize, format: u32, ty: u32, tiling: u32, usage: u32, flags: u32, pProps: *mut c_void) -> i32;
    vkGetPhysicalDeviceImageFormatProperties2(phys: usize, pInfo: *const c_void, pProps: *mut c_void) -> i32;
    vkGetPhysicalDeviceMemoryProperties(phys: usize, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceMemoryProperties2(phys: usize, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceMemoryProperties2KHR(phys: usize, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceQueueFamilyProperties(phys: usize, pCount: *mut u32, pProps: *mut c_void) -> ();
    vkGetPhysicalDeviceQueueFamilyProperties2(phys: usize, pCount: *mut u32, pProps: *mut c_void) -> ();
    vkEnumerateDeviceExtensionProperties(phys: usize, pLayerName: *const c_char, pCount: *mut u32, pProps: *mut c_void) -> i32;
    vkEnumerateDeviceLayerProperties(phys: usize, pCount: *mut u32, pProps: *mut c_void) -> i32;
    vkGetPhysicalDeviceCooperativeMatrixPropertiesKHR(phys: usize, pCount: *mut u32, pProps: *mut c_void) -> i32;
    vkCreateDevice(phys: usize, pCreateInfo: *const c_void, pAllocator: Allocator, pDevice: *mut usize) -> i32;
    vkDestroyDevice(device: usize, pAllocator: Allocator) -> ();

    vkGetDeviceQueue(device: usize, family: u32, index: u32, pQueue: *mut usize) -> ();
    vkQueueSubmit(queue: usize, count: u32, pSubmits: *const c_void, fence: u64) -> i32;
    vkQueueSubmit2(queue: usize, count: u32, pSubmits: *const c_void, fence: u64) -> i32;
    vkQueueWaitIdle(queue: usize) -> i32;
    vkDeviceWaitIdle(device: usize) -> i32;
    vkCreateFence(device: usize, pInfo: *const c_void, pAlloc: Allocator, pFence: *mut u64) -> i32;
    vkDestroyFence(device: usize, fence: u64, pAlloc: Allocator) -> ();
    vkResetFences(device: usize, count: u32, pFences: *const u64) -> i32;
    vkGetFenceStatus(device: usize, fence: u64) -> i32;
    vkWaitForFences(device: usize, count: u32, pFences: *const u64, waitAll: u32, timeout: u64) -> i32;
    vkCreateSemaphore(device: usize, pInfo: *const c_void, pAlloc: Allocator, pSem: *mut u64) -> i32;
    vkDestroySemaphore(device: usize, sem: u64, pAlloc: Allocator) -> ();
    vkCreateEvent(device: usize, pInfo: *const c_void, pAlloc: Allocator, pEvent: *mut u64) -> i32;
    vkDestroyEvent(device: usize, event: u64, pAlloc: Allocator) -> ();

    vkAllocateMemory(device: usize, pInfo: *const c_void, pAlloc: Allocator, pMem: *mut u64) -> i32;
    vkFreeMemory(device: usize, mem: u64, pAlloc: Allocator) -> ();
    vkMapMemory(device: usize, mem: u64, offset: u64, size: u64, flags: u32, ppData: *mut *mut c_void) -> i32;
    vkUnmapMemory(device: usize, mem: u64) -> ();
    vkFlushMappedMemoryRanges(device: usize, count: u32, pRanges: *const c_void) -> i32;
    vkInvalidateMappedMemoryRanges(device: usize, count: u32, pRanges: *const c_void) -> i32;
    vkGetBufferMemoryRequirements(device: usize, buffer: u64, pReqs: *mut c_void) -> ();
    vkGetBufferMemoryRequirements2(device: usize, pInfo: *const c_void, pReqs: *mut c_void) -> ();
    vkGetImageMemoryRequirements(device: usize, image: u64, pReqs: *mut c_void) -> ();
    vkGetImageMemoryRequirements2(device: usize, pInfo: *const c_void, pReqs: *mut c_void) -> ();
    vkBindBufferMemory(device: usize, buffer: u64, mem: u64, offset: u64) -> i32;
    vkBindBufferMemory2(device: usize, count: u32, pInfos: *const c_void) -> i32;
    vkBindImageMemory(device: usize, image: u64, mem: u64, offset: u64) -> i32;
    vkBindImageMemory2(device: usize, count: u32, pInfos: *const c_void) -> i32;
    vkGetBufferDeviceAddress(device: usize, pInfo: *const c_void) -> u64;
    vkCreateBuffer(device: usize, pInfo: *const c_void, pAlloc: Allocator, pBuf: *mut u64) -> i32;
    vkDestroyBuffer(device: usize, buf: u64, pAlloc: Allocator) -> ();
    vkCreateBufferView(device: usize, pInfo: *const c_void, pAlloc: Allocator, pView: *mut u64) -> i32;
    vkDestroyBufferView(device: usize, view: u64, pAlloc: Allocator) -> ();
    vkCreateImage(device: usize, pInfo: *const c_void, pAlloc: Allocator, pImg: *mut u64) -> i32;
    vkDestroyImage(device: usize, img: u64, pAlloc: Allocator) -> ();
    vkCreateImageView(device: usize, pInfo: *const c_void, pAlloc: Allocator, pView: *mut u64) -> i32;
    vkDestroyImageView(device: usize, view: u64, pAlloc: Allocator) -> ();
    vkCreateSampler(device: usize, pInfo: *const c_void, pAlloc: Allocator, pSampler: *mut u64) -> i32;
    vkDestroySampler(device: usize, sampler: u64, pAlloc: Allocator) -> ();

    vkCreateShaderModule(device: usize, pInfo: *const c_void, pAlloc: Allocator, pMod: *mut u64) -> i32;
    vkDestroyShaderModule(device: usize, module: u64, pAlloc: Allocator) -> ();
    vkCreatePipelineCache(device: usize, pInfo: *const c_void, pAlloc: Allocator, pCache: *mut u64) -> i32;
    vkDestroyPipelineCache(device: usize, cache: u64, pAlloc: Allocator) -> ();
    vkGetPipelineCacheData(device: usize, cache: u64, pSize: *mut usize, pData: *mut c_void) -> i32;
    vkMergePipelineCaches(device: usize, dst: u64, count: u32, pSrcs: *const u64) -> i32;
    vkCreateGraphicsPipelines(device: usize, cache: u64, count: u32, pInfos: *const c_void, pAlloc: Allocator, pPipes: *mut u64) -> i32;
    vkCreateComputePipelines(device: usize, cache: u64, count: u32, pInfos: *const c_void, pAlloc: Allocator, pPipes: *mut u64) -> i32;
    vkDestroyPipeline(device: usize, pipe: u64, pAlloc: Allocator) -> ();
    vkCreatePipelineLayout(device: usize, pInfo: *const c_void, pAlloc: Allocator, pLayout: *mut u64) -> i32;
    vkDestroyPipelineLayout(device: usize, layout: u64, pAlloc: Allocator) -> ();
    vkCreateDescriptorSetLayout(device: usize, pInfo: *const c_void, pAlloc: Allocator, pLayout: *mut u64) -> i32;
    vkDestroyDescriptorSetLayout(device: usize, layout: u64, pAlloc: Allocator) -> ();
    vkCreateDescriptorPool(device: usize, pInfo: *const c_void, pAlloc: Allocator, pPool: *mut u64) -> i32;
    vkDestroyDescriptorPool(device: usize, pool: u64, pAlloc: Allocator) -> ();
    vkResetDescriptorPool(device: usize, pool: u64, flags: u32) -> i32;
    vkAllocateDescriptorSets(device: usize, pInfo: *const c_void, pSets: *mut u64) -> i32;
    vkFreeDescriptorSets(device: usize, pool: u64, count: u32, pSets: *const u64) -> i32;
    vkUpdateDescriptorSets(device: usize, writeCount: u32, pWrites: *const c_void, copyCount: u32, pCopies: *const c_void) -> ();
    vkCreateRenderPass(device: usize, pInfo: *const c_void, pAlloc: Allocator, pPass: *mut u64) -> i32;
    vkCreateRenderPass2(device: usize, pInfo: *const c_void, pAlloc: Allocator, pPass: *mut u64) -> i32;
    vkDestroyRenderPass(device: usize, pass: u64, pAlloc: Allocator) -> ();
    vkCreateFramebuffer(device: usize, pInfo: *const c_void, pAlloc: Allocator, pFb: *mut u64) -> i32;
    vkDestroyFramebuffer(device: usize, fb: u64, pAlloc: Allocator) -> ();
    vkCreateQueryPool(device: usize, pInfo: *const c_void, pAlloc: Allocator, pPool: *mut u64) -> i32;
    vkDestroyQueryPool(device: usize, pool: u64, pAlloc: Allocator) -> ();
    vkGetQueryPoolResults(device: usize, pool: u64, first: u32, count: u32, dataSize: usize, pData: *mut c_void, stride: u64, flags: u32) -> i32;

    vkCreateCommandPool(device: usize, pInfo: *const c_void, pAlloc: Allocator, pPool: *mut u64) -> i32;
    vkDestroyCommandPool(device: usize, pool: u64, pAlloc: Allocator) -> ();
    vkResetCommandPool(device: usize, pool: u64, flags: u32) -> i32;
    vkAllocateCommandBuffers(device: usize, pInfo: *const c_void, pCmds: *mut usize) -> i32;
    vkFreeCommandBuffers(device: usize, pool: u64, count: u32, pCmds: *const usize) -> ();
    vkBeginCommandBuffer(cmd: usize, pInfo: *const c_void) -> i32;
    vkEndCommandBuffer(cmd: usize) -> i32;
    vkResetCommandBuffer(cmd: usize, flags: u32) -> i32;

    vkCmdBindPipeline(cmd: usize, bindPoint: u32, pipeline: u64) -> ();
    vkCmdSetViewport(cmd: usize, first: u32, count: u32, pViewports: *const c_void) -> ();
    vkCmdSetScissor(cmd: usize, first: u32, count: u32, pScissors: *const c_void) -> ();
    vkCmdSetLineWidth(cmd: usize, lineWidth: f32) -> ();
    vkCmdSetDepthBias(cmd: usize, constant: f32, clamp: f32, slope: f32) -> ();
    vkCmdSetBlendConstants(cmd: usize, constants: *const f32) -> ();
    vkCmdSetDepthBounds(cmd: usize, minDepth: f32, maxDepth: f32) -> ();
    vkCmdSetStencilCompareMask(cmd: usize, faceMask: u32, compareMask: u32) -> ();
    vkCmdSetStencilWriteMask(cmd: usize, faceMask: u32, writeMask: u32) -> ();
    vkCmdSetStencilReference(cmd: usize, faceMask: u32, reference: u32) -> ();
    vkCmdBindDescriptorSets(cmd: usize, bindPoint: u32, layout: u64, firstSet: u32, setCount: u32, pSets: *const u64, dynCount: u32, pDynOffsets: *const u32) -> ();
    vkCmdBindIndexBuffer(cmd: usize, buf: u64, offset: u64, indexType: u32) -> ();
    vkCmdBindVertexBuffers(cmd: usize, first: u32, count: u32, pBufs: *const u64, pOffsets: *const u64) -> ();
    vkCmdDraw(cmd: usize, vertCount: u32, instCount: u32, firstVert: u32, firstInst: u32) -> ();
    vkCmdDrawIndexed(cmd: usize, idxCount: u32, instCount: u32, firstIdx: u32, vertOff: i32, firstInst: u32) -> ();
    vkCmdDrawIndirect(cmd: usize, buf: u64, offset: u64, drawCount: u32, stride: u32) -> ();
    vkCmdDrawIndexedIndirect(cmd: usize, buf: u64, offset: u64, drawCount: u32, stride: u32) -> ();
    vkCmdDispatch(cmd: usize, x: u32, y: u32, z: u32) -> ();
    vkCmdDispatchIndirect(cmd: usize, buf: u64, offset: u64) -> ();
    vkCmdCopyBuffer(cmd: usize, src: u64, dst: u64, count: u32, pRegions: *const c_void) -> ();
    vkCmdCopyImage(cmd: usize, src: u64, srcLayout: u32, dst: u64, dstLayout: u32, count: u32, pRegions: *const c_void) -> ();
    vkCmdBlitImage(cmd: usize, src: u64, srcLayout: u32, dst: u64, dstLayout: u32, count: u32, pRegions: *const c_void, filter: u32) -> ();
    vkCmdCopyBufferToImage(cmd: usize, src: u64, dst: u64, dstLayout: u32, count: u32, pRegions: *const c_void) -> ();
    vkCmdCopyImageToBuffer(cmd: usize, src: u64, srcLayout: u32, dst: u64, count: u32, pRegions: *const c_void) -> ();
    vkCmdUpdateBuffer(cmd: usize, dst: u64, offset: u64, size: u64, pData: *const c_void) -> ();
    vkCmdFillBuffer(cmd: usize, dst: u64, offset: u64, size: u64, data: u32) -> ();
    vkCmdClearColorImage(cmd: usize, img: u64, layout: u32, pColor: *const c_void, count: u32, pRanges: *const c_void) -> ();
    vkCmdClearDepthStencilImage(cmd: usize, img: u64, layout: u32, pDS: *const c_void, count: u32, pRanges: *const c_void) -> ();
    vkCmdClearAttachments(cmd: usize, attCount: u32, pAtts: *const c_void, rectCount: u32, pRects: *const c_void) -> ();
    vkCmdResolveImage(cmd: usize, src: u64, srcLayout: u32, dst: u64, dstLayout: u32, count: u32, pRegions: *const c_void) -> ();
    vkCmdPipelineBarrier(cmd: usize, srcStage: u32, dstStage: u32, depFlags: u32, memCount: u32, pMem: *const c_void, bufCount: u32, pBuf: *const c_void, imgCount: u32, pImg: *const c_void) -> ();
    vkCmdPipelineBarrier2(cmd: usize, pDepInfo: *const c_void) -> ();
    vkCmdPipelineBarrier2KHR(cmd: usize, pDepInfo: *const c_void) -> ();
    vkCmdBeginQuery(cmd: usize, pool: u64, query: u32, flags: u32) -> ();
    vkCmdEndQuery(cmd: usize, pool: u64, query: u32) -> ();
    vkCmdResetQueryPool(cmd: usize, pool: u64, first: u32, count: u32) -> ();
    vkCmdWriteTimestamp(cmd: usize, stage: u32, pool: u64, query: u32) -> ();
    vkCmdWriteTimestamp2(cmd: usize, stage: u64, pool: u64, query: u32) -> ();
    vkCmdCopyQueryPoolResults(cmd: usize, pool: u64, first: u32, count: u32, dst: u64, offset: u64, stride: u64, flags: u32) -> ();
    vkCmdPushConstants(cmd: usize, layout: u64, stageFlags: u32, offset: u32, size: u32, pValues: *const c_void) -> ();
    vkCmdBeginRenderPass(cmd: usize, pInfo: *const c_void, contents: u32) -> ();
    vkCmdNextSubpass(cmd: usize, contents: u32) -> ();
    vkCmdEndRenderPass(cmd: usize) -> ();
    vkCmdBeginRendering(cmd: usize, pInfo: *const c_void) -> ();
    vkCmdEndRendering(cmd: usize) -> ();
    vkCmdExecuteCommands(cmd: usize, count: u32, pCmds: *const usize) -> ();

    vkSetDebugUtilsObjectNameEXT(device: usize, pInfo: *const c_void) -> i32;
    vkSetDebugUtilsObjectTagEXT(device: usize, pInfo: *const c_void) -> i32;
    vkCmdBeginDebugUtilsLabelEXT(cmd: usize, pLabel: *const c_void) -> ();
    vkCmdEndDebugUtilsLabelEXT(cmd: usize) -> ();
    vkCmdInsertDebugUtilsLabelEXT(cmd: usize, pLabel: *const c_void) -> ();

    vkGetPhysicalDeviceSurfaceSupportKHR(phys: usize, family: u32, surface: u64, pSupported: *mut u32) -> i32;
    vkCreateSwapchainKHR(device: usize, pInfo: *const c_void, pAlloc: Allocator, pSwapchain: *mut u64) -> i32;
    vkDestroySwapchainKHR(device: usize, swapchain: u64, pAlloc: Allocator) -> ();
    vkGetSwapchainImagesKHR(device: usize, swapchain: u64, pCount: *mut u32, pImages: *mut u64) -> i32;
    vkAcquireNextImageKHR(device: usize, swapchain: u64, timeout: u64, sem: u64, fence: u64, pIndex: *mut u32) -> i32;
    vkQueuePresentKHR(queue: usize, pInfo: *const c_void) -> i32;
    vkGetSemaphoreCounterValue(device: usize, sem: u64, pValue: *mut u64) -> i32;
    vkWaitSemaphores(device: usize, pInfo: *const c_void, timeout: u64) -> i32;
}

static DLL_PRESENTS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_LUID: AtomicU64 = AtomicU64::new(0);

const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES: u32 = 1_000_071_004;

#[repr(C)]
struct VkOutHeader {
    s_type: u32,
    p_next: *mut c_void,
}

#[repr(C)]
struct VkPhysicalDeviceIDProperties {
    s_type: u32,
    p_next: *mut c_void,
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    device_luid: [u8; 8],
    device_node_mask: u32,
    device_luid_valid: u32,
}

const _: () = assert!(std::mem::size_of::<VkPhysicalDeviceIDProperties>() == 64);

fn luid_from_uuid(uuid: &[u8; 16]) -> [u8; 8] {
    let mut out = [0u8; 8];
    for i in 0..8 {
        out[i] = uuid[i] ^ uuid[i + 8];
    }
    if out == [0; 8] {
        out[0] = 1;
    }
    out
}

/// Returns the LUID observed on `VkPhysicalDeviceIDProperties` (or synthesized from `deviceUUID`), or zero before any query.
pub fn active_luid() -> u64 {
    ACTIVE_LUID.load(Ordering::Acquire)
}

/// # Safety
/// `p_props`, if non-null, must point to a valid Vulkan `pNext` chain of output structs.
unsafe fn fill_missing_luid(p_props: *mut c_void) {
    let mut cur = p_props.cast::<VkOutHeader>();
    for _ in 0..64 {
        // SAFETY: caller guarantees `p_props` points to a readable `pNext` chain.
        let Some(head) = (unsafe { cur.as_ref() }) else {
            break;
        };
        let next = head.p_next.cast::<VkOutHeader>();
        if head.s_type == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES {
            // SAFETY: `s_type` identifies `VkPhysicalDeviceIDProperties`.
            let id = unsafe { &mut *cur.cast::<VkPhysicalDeviceIDProperties>() };
            if id.device_luid_valid == 0 {
                let luid = luid_from_uuid(&id.device_uuid);
                id.device_luid = luid;
                if id.device_node_mask == 0 {
                    id.device_node_mask = 1;
                }
                id.device_luid_valid = 1;
                ACTIVE_LUID.store(u64::from_le_bytes(luid), Ordering::Release);
            } else {
                ACTIVE_LUID.store(u64::from_le_bytes(id.device_luid), Ordering::Release);
            }
        }
        cur = next;
    }
}

const DEVICE_LOCAL: u32 = 0x1;
const HOST_VISIBLE: u32 = 0x2;
const HOST_COHERENT: u32 = 0x4;
const HOST_CACHED: u32 = 0x8;

#[repr(C)]
struct VkMemoryType {
    property_flags: u32,
    heap_index: u32,
}

#[repr(C)]
struct VkMemoryHeap {
    size: u64,
    flags: u32,
}

#[repr(C)]
struct VkPhysicalDeviceMemoryProperties {
    memory_type_count: u32,
    memory_types: [VkMemoryType; 32],
    memory_heap_count: u32,
    memory_heaps: [VkMemoryHeap; 16],
}

const _: () = assert!(std::mem::size_of::<VkPhysicalDeviceMemoryProperties>() == 520);

#[repr(C)]
struct VkPhysicalDeviceMemoryProperties2 {
    s_type: u32,
    p_next: *mut c_void,
    memory_properties: VkPhysicalDeviceMemoryProperties,
}

const _: () = assert!(std::mem::offset_of!(VkPhysicalDeviceMemoryProperties2, memory_properties) == 16);

/// AMD's FidelityFX DLLs take the first host-visible, coherent memory type for what the CPU writes each frame,
/// their constant rings included. RADV lists uncached system memory before the device-local (resizable BAR) type
/// with the same host properties, so frame generation's network read its constants over PCIe from snooped system
/// memory, where a load once in a while never returned and hung the card. The DLLs are shown each such system
/// type as neither host-visible nor coherent when a device-local twin exists, so their own search, with its
/// `memoryTypeBits` check and heap budget, lands on the twin. The types keep their order and indices.
fn prefer_device_local_host_memory(props: &mut VkPhysicalDeviceMemoryProperties) {
    let host = HOST_VISIBLE | HOST_COHERENT;
    let kind = |t: &VkMemoryType| t.property_flags & (DEVICE_LOCAL | host | HOST_CACHED);
    let types = &mut props.memory_types[..(props.memory_type_count as usize).min(32)];
    if !types.iter().any(|t| kind(t) == DEVICE_LOCAL | host) {
        return;
    }
    for t in types.iter_mut().filter(|t| kind(t) == host) {
        t.property_flags &= !host;
    }
}

/// Successful and suboptimal PE DLL calls to `vkQueuePresentKHR` through its thunk: with
/// frame generation, the frames shown, generated ones included. PengVIn's own presents do not pass here.
pub fn dll_presents() -> u64 {
    DLL_PRESENTS.load(Ordering::Relaxed)
}

/// # Safety
/// `pName` must be null or a NUL-terminated ASCII Vulkan command name.
pub unsafe extern "win64" fn vkGetDeviceProcAddr_win64(
    device: usize,
    pName: *const c_char,
) -> Option<PfnWin64Void> {
    if pName.is_null() {
        return None;
    }
    // SAFETY: caller passes a NUL-terminated C string.
    let name = unsafe { CStr::from_ptr(pName) }.to_str().ok()?;
    if name == "vkGetDeviceProcAddr" {
        // SAFETY: function pointer cast.
        return Some(unsafe {
            std::mem::transmute::<*const (), PfnWin64Void>(vkGetDeviceProcAddr_win64 as *const ())
        });
    }
    if name == "vkGetInstanceProcAddr" {
        // SAFETY: function pointer cast.
        return Some(unsafe {
            std::mem::transmute::<*const (), PfnWin64Void>(vkGetInstanceProcAddr_win64 as *const ())
        });
    }
    let gdpa_raw = DEVICE_GDPA.load(Ordering::Acquire);
    let native_fn = if gdpa_raw != 0 {
        // SAFETY: `DEVICE_GDPA` stores a valid `PfnNativeGdpa`.
        let gdpa: PfnNativeGdpa = unsafe { std::mem::transmute(gdpa_raw) };
        // SAFETY: forwarded to driver `vkGetDeviceProcAddr`.
        unsafe { gdpa(device, pName) }
    } else if let Some(vk) = native_vk() {
        // SAFETY: forwarded to `libvulkan.so.1` `vkGetDeviceProcAddr`.
        unsafe { (vk.gdpa)(device, pName) }
    } else {
        None
    };
    let native_fn = native_fn.or_else(|| {
        let vk = native_vk()?;
        // Fallback to global/instance lookup for physical-device queries that
        // some SDKs request through `vkGetDeviceProcAddr`.
        // SAFETY: forwarded to `libvulkan.so.1` `vkGetInstanceProcAddr(NULL, name)`.
        unsafe { (vk.gipa)(0, pName) }
    })?;
    if name == "vkCreateComputePipelines" {
        NATIVE_CREATE_COMPUTE.store(native_fn as usize, Ordering::Release);
        // SAFETY: function pointer cast.
        return Some(unsafe { std::mem::transmute::<*const (), PfnWin64Void>(create_compute_pipelines_named as *const ()) });
    }
    bind_thunk(name, native_fn as usize)
}

static NATIVE_CREATE_COMPUTE: AtomicUsize = AtomicUsize::new(0);

/// `vkCreateComputePipelines` for a DLL we host, naming what it makes in a recording: its dispatches run
/// in the title's lists, where they would read as a bare `dispatch`.
unsafe extern "win64" fn create_compute_pipelines_named(
    device: usize,
    cache: u64,
    count: u32,
    infos: *const c_void,
    _alloc: Allocator,
    pipelines: *mut u64,
) -> i32 {
    type Native = unsafe extern "C" fn(usize, u64, u32, *const c_void, *const c_void, *mut u64) -> i32;
    static MADE: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: stored from the driver's `vkCreateComputePipelines` before this is handed out.
    let native: Native = unsafe { std::mem::transmute(NATIVE_CREATE_COMPUTE.load(Ordering::Acquire)) };
    // SAFETY: the DLL's arguments, the allocator dropped as `Allocator` drops it for every create.
    let result = unsafe { native(device, cache, count, infos, std::ptr::null(), pipelines) };
    if !pipelines.is_null() {
        for k in 0..count as usize {
            // SAFETY: the driver wrote `count` handles, a failed one as null.
            let pipeline = unsafe { *pipelines.add(k) };
            if pipeline != 0 && pengvin_probe::attached() {
                use pengvin_probe::facts::{PipelineKind, Shader, Stage};
                let n = MADE.fetch_add(1, Ordering::Relaxed);
                let id = (1 << 40) + n as u64;
                pengvin_probe::emit!(Shader { id, hash: 0, stage: Stage::Compute, bytes: 0 });
                pengvin_probe::name(u32::from(Shader::CODE), id, &format!("ours: FidelityFX upscaler, pipeline {n}"));
                pengvin_probe::emit!(Pipeline { id, kind: PipelineKind::Compute, driver: pipeline }, &[id]);
            }
        }
    }
    result
}

/// # Safety
/// `pName` must be null or a NUL-terminated ASCII Vulkan command name.
pub unsafe extern "win64" fn vkGetInstanceProcAddr_win64(
    instance: usize,
    pName: *const c_char,
) -> Option<PfnWin64Void> {
    if pName.is_null() {
        return None;
    }
    // SAFETY: caller passes a NUL-terminated C string.
    let name = unsafe { CStr::from_ptr(pName) }.to_str().ok()?;
    if name == "vkGetInstanceProcAddr" {
        // SAFETY: function pointer cast.
        return Some(unsafe {
            std::mem::transmute::<*const (), PfnWin64Void>(vkGetInstanceProcAddr_win64 as *const ())
        });
    }
    if name == "vkGetDeviceProcAddr" {
        // SAFETY: function pointer cast.
        return Some(unsafe {
            std::mem::transmute::<*const (), PfnWin64Void>(vkGetDeviceProcAddr_win64 as *const ())
        });
    }
    let vk = native_vk()?;
    // SAFETY: forwarded to `libvulkan.so.1` `vkGetInstanceProcAddr`.
    let native_fn = unsafe { (vk.gipa)(instance, pName) }?;
    bind_thunk(name, native_fn as usize)
}

pub fn resolve(name: &str) -> Option<usize> {
    if name == "vkGetInstanceProcAddr" {
        return Some(instance_proc_addr());
    }
    if name == "vkGetDeviceProcAddr" {
        return Some(vkGetDeviceProcAddr_win64 as *const () as usize);
    }
    let cname = std::ffi::CString::new(name).ok()?;
    let vk = native_vk()?;
    // A static import is bound before any instance or device exists. `vkGetInstanceProcAddr(NULL)`
    // answers only the global commands, so a command the loader exports is taken from there (its
    // trampolines dispatch on the handle passed), and one it does not through
    // `vkGetInstanceProcAddr(NULL)`. Either way a command with no thunk is refused.
    // SAFETY: `lib` is the open loader; `cname` is NUL-terminated.
    let native = match unsafe { libc::dlsym(vk.lib as *mut c_void, cname.as_ptr()) } {
        exported if !exported.is_null() => exported as usize,
        // SAFETY: forwarded to `libvulkan.so.1`'s `vkGetInstanceProcAddr`.
        _ => unsafe { (vk.gipa)(0, cname.as_ptr()) }? as usize,
    };
    bind_thunk(name, native).map(|f| f as usize)
}

pub fn resolve_dll(dll: &str, name: &str) -> Option<usize> {
    if dll.eq_ignore_ascii_case("vulkan-1.dll") {
        resolve(name)
    } else {
        None
    }
}

#[cfg(test)]
mod placement_tests {
    use super::{VkMemoryHeap, VkMemoryType, VkPhysicalDeviceMemoryProperties, prefer_device_local_host_memory};

    #[test]
    fn only_uncached_host_coherent_system_memory_with_a_device_local_twin_is_hidden() {
        let cases: [(&str, &[u32], &[u32]); 2] = [
            // RADV's types on an RX 9070 XT with resizable BAR: the first host-visible, coherent type becomes 3.
            ("bar", &[0x1, 0x1, 0x6, 0x7, 0x7, 0xe, 0xe, 0x0], &[0x1, 0x1, 0x0, 0x7, 0x7, 0xe, 0xe, 0x0]),
            ("no bar", &[0x1, 0x6, 0xe], &[0x1, 0x6, 0xe]),
        ];
        for (name, flags, want) in cases {
            let mut props = VkPhysicalDeviceMemoryProperties {
                memory_type_count: flags.len() as u32,
                memory_types: std::array::from_fn(|i| VkMemoryType {
                    property_flags: flags.get(i).copied().unwrap_or(0xff),
                    heap_index: 0,
                }),
                memory_heap_count: 0,
                memory_heaps: std::array::from_fn(|_| VkMemoryHeap { size: 0, flags: 0 }),
            };
            prefer_device_local_host_memory(&mut props);
            let got: Vec<u32> = props.memory_types.iter().map(|t| t.property_flags).collect();
            assert_eq!(&got[..flags.len()], want, "{name}");
            assert!(got[flags.len()..].iter().all(|&f| f == 0xff), "{name}: types past the count are untouched");
        }
    }
}
