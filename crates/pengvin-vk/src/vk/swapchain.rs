use std::sync::{Arc, OnceLock};

use crate::frame::{
    CompositionClock, CompositionQuery, CompositionTiming, PresentAttempt, PresentMetrics,
};
use crate::pacing::Target;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use super::VkError;
use super::compose::{Composer, Output, Overlays, PerfHud, Plane, Space};
use super::context::VkContext;
use super::ffi::*;
use super::hdr_surface::hdr10_format;
use crate::vk::context::VkBufferAlloc;
use crate::vk::image::{NativeImage, NativeImageDesc};
use pengvin_win32::window::NativeWindow;

const FRAMES_IN_FLIGHT: usize = 3;

/// Live VSync override (`0` = default / follow `display.vsync`, `1` = off / mailbox or immediate, `2` = on / FIFO).
static LIVE_VSYNC: AtomicU8 = AtomicU8::new(0);
static LIVE_RESIZE_GEN: AtomicU32 = AtomicU32::new(0);

/// Surface presentation capabilities of the active swapchain:
/// bit 0 = native Wayland surface, bit 1 = `VK_PRESENT_MODE_MAILBOX_KHR` supported.
static SURFACE_PRESENT_CAPS: AtomicU8 = AtomicU8::new(0);
const CAP_WAYLAND: u8 = 1 << 0;
const CAP_MAILBOX: u8 = 1 << 1;

/// Whether the active display output exposes VRR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefreshSupport {
    #[default]
    Unknown,
    Variable,
    /// Display does not expose VRR; carries the rounded refresh rate in Hz when known.
    Fixed(Option<u32>),
}

/// Display and swapchain facts used to warn when VSync only adds overhead or stalls
/// frame rates below a fixed refresh.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VsyncAdviceContext {
    /// Native Wayland surface whose swapchain offers `MAILBOX` when VSync is off
    /// (already tear-free without `FIFO` vblank stalls).
    pub wayland_mailbox: bool,
    /// Whether the target display exposes VRR or runs at a fixed refresh rate.
    pub refresh: RefreshSupport,
}

fn surface_present_caps(wayland: bool, modes: &[u32]) -> u8 {
    (u8::from(wayland) * CAP_WAYLAND)
        | (u8::from(modes.contains(&VK_PRESENT_MODE_MAILBOX_KHR)) * CAP_MAILBOX)
}

fn caps_have_wayland_mailbox(caps: u8) -> bool {
    (caps & (CAP_WAYLAND | CAP_MAILBOX)) == (CAP_WAYLAND | CAP_MAILBOX)
}

pub fn vsync_advice_context() -> VsyncAdviceContext {
    let caps = SURFACE_PRESENT_CAPS.load(Ordering::Acquire);
    let refresh = match crate::pacing::policy().fixed_refresh_hz() {
        Some(hz) => RefreshSupport::Fixed(Some(hz)),
        None => RefreshSupport::Unknown,
    };
    VsyncAdviceContext {
        wayland_mailbox: caps_have_wayland_mailbox(caps),
        refresh,
    }
}

/// Lightweight, instance-only probe for the launcher GUI: checks whether the current
/// session is native Wayland and a Vulkan physical device exposes `VK_PRESENT_MODE_MAILBOX_KHR`
/// on a bare Wayland surface. Creates no `VkDevice` and caches the result for the process.
pub fn probe_wayland_mailbox() -> bool {
    static PROBED: OnceLock<bool> = OnceLock::new();
    *PROBED.get_or_init(probe_wayland_mailbox_uncached)
}

fn probe_wayland_mailbox_uncached() -> bool {
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_SOCKET").is_some_and(|v| !v.is_empty());
    if !has_wayland {
        return false;
    }
    let Ok(display) = pengvin_win32::wayland::Display::open() else {
        return false;
    };
    let Ok(lib) = VulkanLibrary::load() else {
        return false;
    };
    // SAFETY: `vkCreateInstance` is a standard global Vulkan loader symbol.
    let Some(create_instance): Option<PFN_vkCreateInstance> =
        (unsafe { lib.load_instance_fn(0, c"vkCreateInstance") })
    else {
        return false;
    };
    let exts = [
        c"VK_KHR_surface".as_ptr(),
        c"VK_KHR_wayland_surface".as_ptr(),
    ];
    let app = VkApplicationInfo {
        sType: VK_STRUCTURE_TYPE_APPLICATION_INFO,
        pNext: std::ptr::null(),
        pApplicationName: c"PengVIn".as_ptr(),
        applicationVersion: 1,
        pEngineName: c"PengVIn".as_ptr(),
        engineVersion: 1,
        apiVersion: VK_API_VERSION_1_3,
    };
    let ci = VkInstanceCreateInfo {
        sType: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        pApplicationInfo: &app,
        enabledLayerCount: 0,
        ppEnabledLayerNames: std::ptr::null(),
        enabledExtensionCount: exts.len() as u32,
        ppEnabledExtensionNames: exts.as_ptr(),
    };
    let mut instance: VkInstance = 0;
    // SAFETY: `ci` and its pointed-to arrays live across `vkCreateInstance`.
    if unsafe { create_instance(&ci, std::ptr::null(), &mut instance) } != VK_SUCCESS || instance == 0 {
        return false;
    }
    let result = (|| {
        let inst = VkInstanceFns::load(&lib, instance).ok()?;
        let create_surface = inst.create_wayland_surface_khr?;
        let destroy_surface = inst.destroy_surface_khr?;
        let get_modes = inst.get_physical_device_surface_present_modes_khr?;
        let mut dev_count = 0u32;
        if unsafe { (inst.enumerate_physical_devices)(instance, &mut dev_count, std::ptr::null_mut()) } != VK_SUCCESS
            || dev_count == 0
        {
            return None;
        }
        let mut devices = vec![0usize; dev_count as usize];
        if unsafe { (inst.enumerate_physical_devices)(instance, &mut dev_count, devices.as_mut_ptr()) } != VK_SUCCESS {
            return None;
        }
        devices.truncate(dev_count as usize);
        display
            .with_bare_surface(|wl_surface| {
                let sci = VkWaylandSurfaceCreateInfoKHR {
                    sType: VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
                    pNext: std::ptr::null(),
                    flags: 0,
                    display: display.raw_display(),
                    surface: wl_surface,
                };
                let mut surface: VkSurfaceKHR = VK_NULL_HANDLE;
                if unsafe { create_surface(instance, &sci, std::ptr::null(), &mut surface) } != VK_SUCCESS
                    || surface == VK_NULL_HANDLE
                {
                    return false;
                }
                let has_mailbox = devices.iter().any(|&phys| {
                    let mut count = 0u32;
                    if unsafe { get_modes(phys, surface, &mut count, std::ptr::null_mut()) } != VK_SUCCESS
                        || count == 0
                    {
                        return false;
                    }
                    let mut modes = vec![0u32; count as usize];
                    if unsafe { get_modes(phys, surface, &mut count, modes.as_mut_ptr()) } != VK_SUCCESS {
                        return false;
                    }
                    modes.truncate(count as usize);
                    modes.contains(&VK_PRESENT_MODE_MAILBOX_KHR)
                });
                // SAFETY: `surface` was created on `instance` above and has no swapchain.
                unsafe { destroy_surface(instance, surface, std::ptr::null()) };
                has_mailbox
            })
            .ok()
    })()
    .unwrap_or(false);
    if let Some(destroy_instance) = unsafe { lib.load_instance_fn::<PFN_vkDestroyInstance>(instance, c"vkDestroyInstance") } {
        // SAFETY: all surfaces made on `instance` were destroyed above.
        unsafe { destroy_instance(instance, std::ptr::null()) };
    }
    result
}

/// Outcome of a layered-surface scan: only a settled or uploaded scan remembers
/// its generation and skips the per-present scan until the next publish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayeredScanOutcome {
    /// No visible surface yet and nothing uploaded: retry so a surface published
    /// while hidden is uploaded once it becomes visible.
    HiddenWithoutUpload,
    /// Allocation or a malformed frame failed: retry on the next present.
    Failed,
    /// An uploaded frame is hidden, zero-sized, or unchanged: settled.
    Settled,
    /// A new frame was uploaded.
    Uploaded,
}

impl LayeredScanOutcome {
    fn commits(self) -> bool {
        matches!(self, Self::Settled | Self::Uploaded)
    }
}

fn settle_layered_scan(scan_gen: &mut u64, generation: u64, outcome: LayeredScanOutcome) {
    if outcome.commits() {
        *scan_gen = generation;
    }
}

fn empty_layered_scan_outcome(uploaded: bool) -> LayeredScanOutcome {
    if uploaded {
        LayeredScanOutcome::Settled
    } else {
        LayeredScanOutcome::HiddenWithoutUpload
    }
}

/// Whether a visible layered surface carries the uploaded frame's generation.
fn layered_visible_generation(
    visible: impl IntoIterator<Item = u64>,
    uploaded: u64,
) -> bool {
    visible.into_iter().any(|generation| generation == uploaded)
}

/// The byte size and checked `usize` length of `width`×`height` BGRA pixels,
/// rejecting overflow and frames whose `bgra` length does not match.
fn layered_frame_bytes(width: u32, height: u32, available: usize) -> Option<(u64, usize)> {
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))?
        .checked_mul(4)?;
    let len = usize::try_from(bytes).ok()?;
    (available == len).then_some((bytes, len))
}

pub fn set_live_vsync(enabled: Option<bool>) {
    let val = match enabled {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    LIVE_VSYNC.store(val, Ordering::SeqCst);
}

pub fn request_live_resize() {
    LIVE_RESIZE_GEN.fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn synced_present() -> bool {
    match LIVE_VSYNC.load(Ordering::Acquire) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    crate::settings::settings().vsync
}

/// A Vulkan surface of a native window, destroyed with it.
pub(crate) struct Surface {
    ctx: &'static VkContext,
    pub(crate) handle: VkSurfaceKHR,
    wayland: bool,
}

impl Surface {
    pub(crate) fn new(ctx: &'static VkContext, window: NativeWindow) -> Result<Self, VkError> {
        if ctx.inst.destroy_surface_khr.is_none() {
            return Err(VkError::Unsupported("vkDestroySurfaceKHR is missing".into()));
        }
        let wayland = matches!(window, NativeWindow::Wayland { .. });
        let mut handle = VK_NULL_HANDLE;
        match window {
            NativeWindow::Wayland { display, surface } => {
                let create = ctx.inst.create_wayland_surface_khr.ok_or_else(|| {
                    VkError::Unsupported("VK_KHR_wayland_surface not enabled on VkInstance".into())
                })?;
                let ci = VkWaylandSurfaceCreateInfoKHR {
                    sType: VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
                    pNext: std::ptr::null(),
                    flags: 0,
                    display,
                    surface,
                };
                // SAFETY: the display's live wl_display and wl_surface, which outlive the Vulkan surface.
                VkError::check("vkCreateWaylandSurfaceKHR", unsafe {
                    create(ctx.instance, &ci, std::ptr::null(), &mut handle)
                })?;
            }
            NativeWindow::X11 { connection, window } => {
                let create = ctx.inst.create_xcb_surface_khr.ok_or_else(|| {
                    VkError::Unsupported("VK_KHR_xcb_surface not enabled on VkInstance".into())
                })?;
                let ci = VkXcbSurfaceCreateInfoKHR {
                    sType: VK_STRUCTURE_TYPE_XCB_SURFACE_CREATE_INFO_KHR,
                    pNext: std::ptr::null(),
                    flags: 0,
                    connection,
                    window,
                };
                // SAFETY: the display's live xcb connection and a window of it, which outlive the Vulkan surface.
                VkError::check("vkCreateXcbSurfaceKHR", unsafe {
                    create(ctx.instance, &ci, std::ptr::null(), &mut handle)
                })?;
            }
        }
        Ok(Self { ctx, handle, wayland })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(destroy) = self.ctx.inst.destroy_surface_khr {
            // SAFETY: made by `new` on this instance; whatever was made of it (a swapchain) is gone first.
            unsafe { destroy(self.ctx.instance, self.handle, std::ptr::null()) };
        }
    }
}

pub(crate) fn surface_formats(
    ctx: &VkContext,
    surface: VkSurfaceKHR,
) -> Result<Vec<VkSurfaceFormatKHR>, VkError> {
    let get_formats = ctx
        .inst
        .get_physical_device_surface_formats_khr
        .ok_or_else(|| {
            VkError::Unsupported("vkGetPhysicalDeviceSurfaceFormatsKHR missing".into())
        })?;
    let mut fmt_count = 0u32;
    VkError::check("vkGetPhysicalDeviceSurfaceFormatsKHR(count)", unsafe {
        get_formats(
            ctx.physical_device,
            surface,
            &mut fmt_count,
            std::ptr::null_mut(),
        )
    })?;
    let mut formats = vec![VkSurfaceFormatKHR::default(); fmt_count as usize];
    if fmt_count > 0 {
        VkError::check("vkGetPhysicalDeviceSurfaceFormatsKHR", unsafe {
            get_formats(
                ctx.physical_device,
                surface,
                &mut fmt_count,
                formats.as_mut_ptr(),
            )
        })?;
    }
    formats.truncate(fmt_count as usize);
    Ok(formats)
}

pub(crate) fn present_mode_for(modes: &[u32], synced: bool) -> u32 {
    if synced {
        VK_PRESENT_MODE_FIFO_KHR
    } else if modes.contains(&VK_PRESENT_MODE_MAILBOX_KHR) {
        VK_PRESENT_MODE_MAILBOX_KHR
    } else if modes.contains(&VK_PRESENT_MODE_IMMEDIATE_KHR) {
        VK_PRESENT_MODE_IMMEDIATE_KHR
    } else {
        VK_PRESENT_MODE_FIFO_KHR
    }
}

pub(crate) fn present_mode_name(mode: u32) -> &'static str {
    match mode {
        VK_PRESENT_MODE_IMMEDIATE_KHR => "IMMEDIATE",
        VK_PRESENT_MODE_MAILBOX_KHR => "MAILBOX",
        VK_PRESENT_MODE_FIFO_KHR => "FIFO",
        VK_PRESENT_MODE_FIFO_RELAXED_KHR => "FIFO_RELAXED",
        _ => "other",
    }
}

pub struct SwapchainPresenter {
    ctx: &'static VkContext,
    /// Dropped after `Drop::drop` has destroyed the swapchain made of it.
    surface: Surface,
    swapchain: VkSwapchainKHR,
    images: Vec<VkImage>,
    acquirable: usize,
    views: Vec<VkImageView>,
    composer: Option<Composer>,
    format: VkSurfaceFormatKHR,
    composite_alpha: VkFlags,
    extent: VkExtent2D,
    present_mode: u32,
    surface_modes: Vec<u32>,
    output: Output,
    needs_recreate: bool,
    seen_resize_gen: u32,
    present_ids: Result<(), &'static str>,
    /// The id of the time domain presents ask for their records on, or why they ask for none.
    present_timing: Result<u64, &'static str>,
    /// Presents carry the time they are not to be shown before ([`crate::pacing`]'s targets).
    present_at: bool,

    command_pool: VkCommandPool,
    cmd_buffers: [VkCommandBuffer; FRAMES_IN_FLIGHT],
    acquire_semaphores: [VkSemaphore; FRAMES_IN_FLIGHT],
    render_finished_semaphores: Vec<VkSemaphore>,
    in_flight_fences: [VkFence; FRAMES_IN_FLIGHT],
    composition_clock: OnceLock<Option<CompositionClock>>,
    composition_queries: [Option<Arc<CompositionQuery>>; FRAMES_IN_FLIGHT],
    frame_index: usize,
    hud: crate::hud::Hud,
    mod_overlays: crate::mod_overlay::ModOverlays,
    menu_overlay: crate::menu_overlay::Overlay,
    layered_uploaded: Option<(u64, Arc<NativeImage>, i32, i32, u32, u32)>,
    layered_scan_gen: u64,
    layered_retired: [Vec<Arc<NativeImage>>; FRAMES_IN_FLIGHT],
    layered_staging: [Option<VkBufferAlloc>; FRAMES_IN_FLIGHT],
    framegen: Option<super::framegen::Swapchain>,
    base_rate: super::framegen::BaseRate,
    dlssg: Option<super::dlssg::Generator>,
}

// SAFETY: Synchronized externally by the presenter owner; all Vulkan device/queue calls
// acquire the queue mutex where required.
unsafe impl Send for SwapchainPresenter {}

impl SwapchainPresenter {

    /// A swapchain on the title's window, for `output`.
    pub fn new(
        ctx: &'static VkContext,
        window: NativeWindow,
        width: u32,
        height: u32,
        output: Output,
    ) -> Result<Self, VkError> {
        let surface = Surface::new(ctx, window)?;
        if !ctx.extensions.swapchain
            || ctx.dev.create_swapchain_khr.is_none()
            || ctx.dev.queue_present_khr.is_none()
        {
            return Err(VkError::Unsupported(
                "VK_KHR_swapchain not available on VkDevice".into(),
            ));
        }

        if let Some(get_support) = ctx.inst.get_physical_device_surface_support_khr {
            let mut supported: VkBool32 = VK_FALSE;
            VkError::check("vkGetPhysicalDeviceSurfaceSupportKHR", unsafe {
                get_support(
                    ctx.physical_device,
                    ctx.graphics_queue().family(),
                    surface.handle,
                    &mut supported,
                )
            })?;
            if supported == VK_FALSE {
                return Err(VkError::Unsupported(
                    "graphics queue family does not support presenting to this surface".into(),
                ));
            }
        }

        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex: ctx.graphics_queue().family(),
        };
        let mut command_pool = VK_NULL_HANDLE;
        VkError::check("vkCreateCommandPool(swapchain)", unsafe {
            (ctx.dev.create_command_pool)(
                ctx.device,
                &pool_info,
                std::ptr::null(),
                &mut command_pool,
            )
        })?;

        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: command_pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: FRAMES_IN_FLIGHT as u32,
        };
        let mut cmd_buffers = [0usize; FRAMES_IN_FLIGHT];
        let alloc_res = unsafe {
            (ctx.dev.allocate_command_buffers)(ctx.device, &alloc_info, cmd_buffers.as_mut_ptr())
        };
        if alloc_res != VK_SUCCESS {
            unsafe { (ctx.dev.destroy_command_pool)(ctx.device, command_pool, std::ptr::null()) };
            return Err(VkError::Vulkan(
                "vkAllocateCommandBuffers(swapchain)",
                alloc_res,
            ));
        }

        let mut acquire_semaphores = [VK_NULL_HANDLE; FRAMES_IN_FLIGHT];
        let mut in_flight_fences = [VK_NULL_HANDLE; FRAMES_IN_FLIGHT];
        let fence_info = VkFenceCreateInfo {
            sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_FENCE_CREATE_SIGNALED_BIT,
        };

        for i in 0..FRAMES_IN_FLIGHT {
            acquire_semaphores[i] = match ctx.create_binary_semaphore() {
                Ok(s) => s,
                Err(e) => {
                    for s in &acquire_semaphores[..i] {
                        ctx.destroy_semaphore(*s);
                    }
                    for &f in &in_flight_fences[..i] {
                        unsafe { (ctx.dev.destroy_fence)(ctx.device, f, std::ptr::null()) };
                    }
                    unsafe {
                        (ctx.dev.destroy_command_pool)(ctx.device, command_pool, std::ptr::null())
                    };
                    return Err(e);
                }
            };
            let res = unsafe {
                (ctx.dev.create_fence)(
                    ctx.device,
                    &fence_info,
                    std::ptr::null(),
                    &mut in_flight_fences[i],
                )
            };
            if res != VK_SUCCESS {
                for s in &acquire_semaphores[..=i] {
                    ctx.destroy_semaphore(*s);
                }
                for &f in &in_flight_fences[..i] {
                    unsafe { (ctx.dev.destroy_fence)(ctx.device, f, std::ptr::null()) };
                }
                unsafe {
                    (ctx.dev.destroy_command_pool)(ctx.device, command_pool, std::ptr::null())
                };
                return Err(VkError::Vulkan("vkCreateFence(swapchain)", res));
            }
        }

        let mut presenter = Self {
            ctx,
            surface,
            swapchain: VK_NULL_HANDLE,
            images: Vec::new(),
            acquirable: 0,
            views: Vec::new(),
            composer: None,
            format: VkSurfaceFormatKHR::default(),
            composite_alpha: 0,
            extent: VkExtent2D {
                width: width.max(1),
                height: height.max(1),
            },
            present_mode: VK_PRESENT_MODE_FIFO_KHR,
            surface_modes: Vec::new(),
            output,
            needs_recreate: false,
            seen_resize_gen: LIVE_RESIZE_GEN.load(Ordering::Acquire),
            present_ids: Err("no swapchain yet"),
            present_timing: Err("no swapchain yet"),
            present_at: false,
            command_pool,
            cmd_buffers,
            acquire_semaphores,
            render_finished_semaphores: Vec::new(),
            in_flight_fences,
            composition_clock: OnceLock::new(),
            composition_queries: Default::default(),
            frame_index: 0,
            hud: crate::hud::Hud::new(FRAMES_IN_FLIGHT),
            mod_overlays: crate::mod_overlay::ModOverlays::new(FRAMES_IN_FLIGHT),
            menu_overlay: crate::menu_overlay::Overlay::new(FRAMES_IN_FLIGHT),
            layered_uploaded: None,
            layered_scan_gen: 0,
            layered_retired: [Vec::new(), Vec::new(), Vec::new()],
            layered_staging: [None, None, None],
            framegen: None,
            base_rate: super::framegen::BaseRate::default(),
            dlssg: None,
        };
        // Made before the first swapchain, which takes its extra images, usage and present settings only from a
        // generator that is there. AMD's frame generation (asked for: it holds a queue) takes the swapchain instead.
        if !super::framegen::holds_queue() {
            presenter.dlssg = super::dlssg::Generator::new(ctx, FRAMES_IN_FLIGHT);
        }
        presenter.recreate_swapchain()?;
        Ok(presenter)
    }

    /// Upload the latest layered ASI surface (if any) for drawing over the
    /// composed frame. Runs inside the present command buffer. The staging
    /// buffer rotates with the frame slot: slot `s` is only rewritten after
    /// fence `s` was waited on above, so an in-flight copy never tears.
    fn layered_upload(&mut self, cmd: VkCommandBuffer, slot: usize) {
        // `self.layered_retired[slot]` was cleared in `present_sampled` after `wait_fence(fence)`.
        // No overlay has ever published: skip the per-present scan.
        if !pengvin_win32::window::layered_ever_published() {
            return;
        }
        // Nothing published since the last scan: the uploaded frame (or
        // its absence) still stands. Visibility is re-checked per frame
        // in layered_perf; placement refreshes on the next publish.
        let generation = pengvin_win32::window::layered_generation();
        if generation == self.layered_scan_gen {
            return;
        }
        let Some((frame, dx, dy)) = pengvin_win32::window::layered_surfaces().into_iter().next()
        else {
            let outcome = empty_layered_scan_outcome(self.layered_uploaded.is_some());
            settle_layered_scan(&mut self.layered_scan_gen, generation, outcome);
            return;
        };
        let (x, y) = (frame.x + dx, frame.y + dy);
        let (w, h) = (frame.width.max(0) as u32, frame.height.max(0) as u32);
        if w == 0 || h == 0 {
            settle_layered_scan(
                &mut self.layered_scan_gen,
                generation,
                LayeredScanOutcome::Settled,
            );
            return;
        }
        if self
            .layered_uploaded
            .as_ref()
            .is_some_and(|(generation, image, _, _, _, _)| {
                *generation == frame.generation && image.desc.width == w && image.desc.height == h
            })
        {
            settle_layered_scan(
                &mut self.layered_scan_gen,
                generation,
                LayeredScanOutcome::Settled,
            );
            return;
        }
        let Some((bytes, len)) = layered_frame_bytes(w, h, frame.bgra.len()) else {
            settle_layered_scan(
                &mut self.layered_scan_gen,
                generation,
                LayeredScanOutcome::Failed,
            );
            return;
        };
        if self.layered_staging[slot].as_ref().is_none_or(|b| b.size < bytes) {
            if let Some(small) = self.layered_staging[slot].take() {
                self.ctx.destroy_buffer_alloc(small);
            }
            match self.ctx.create_buffer(
                bytes,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
            ) {
                Ok(buffer) => self.layered_staging[slot] = Some(buffer),
                Err(e) => {
                    tracing::warn!("asi layered: no staging buffer: {e}");
                    settle_layered_scan(
                        &mut self.layered_scan_gen,
                        generation,
                        LayeredScanOutcome::Failed,
                    );
                    return;
                }
            }
        }
        let Some(buffer) = self.layered_staging[slot].as_ref() else {
            settle_layered_scan(
                &mut self.layered_scan_gen,
                generation,
                LayeredScanOutcome::Failed,
            );
            return;
        };
        if buffer.mapped.is_null() {
            settle_layered_scan(
                &mut self.layered_scan_gen,
                generation,
                LayeredScanOutcome::Failed,
            );
            return;
        }
        // SAFETY: staging holds `bytes`; `layered_frame_bytes` checked that
        // the source has exactly `len` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                frame.bgra.as_ptr(),
                buffer.mapped.cast::<u8>(),
                len,
            );
        }
        let (image, previous) = if let Some((_, image, _, _, _, _)) = &self.layered_uploaded
            && (image.desc.width, image.desc.height) == (w, h)
        {
            (Arc::clone(image), VK_IMAGE_LAYOUT_GENERAL)
        } else {
            // B8G8R8A8_UNORM: the surface uploads verbatim and the sampler
            // sees correct RGBA channels; no CPU swizzle on the present thread.
            match NativeImage::create(self.ctx, NativeImageDesc::tex2d(87, w, h, 1)) {
                Ok(made) => (Arc::new(made), VK_IMAGE_LAYOUT_UNDEFINED),
                Err(e) => {
                    tracing::warn!("asi layered: image unavailable: {e}");
                    settle_layered_scan(
                        &mut self.layered_scan_gen,
                        generation,
                        LayeredScanOutcome::Failed,
                    );
                    return;
                }
            }
        };
        let transition = |old, new, src_stage, src_access, dst_stage, dst_access| {
            crate::vk::retile::cmd_transition_image(
                self.ctx,
                cmd,
                image.image,
                VK_IMAGE_ASPECT_COLOR_BIT,
                old,
                new,
                src_stage,
                src_access,
                dst_stage,
                dst_access,
            )
        };
        transition(
            previous,
            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
            VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            VK_ACCESS_2_TRANSFER_WRITE_BIT,
        );
        let region = VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: 0,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers {
                aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: VkOffset3D { x: 0, y: 0, z: 0 },
            imageExtent: VkExtent3D {
                width: w,
                height: h,
                depth: 1,
            },
        };
        let copy = VkCopyBufferToImageInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
            pNext: std::ptr::null(),
            srcBuffer: buffer.buffer,
            dstImage: image.image,
            dstImageLayout: VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            regionCount: 1,
            pRegions: &region,
        };
        // SAFETY: buffer and image outlive the recording; cmd is recording.
        unsafe { (self.ctx.dev.cmd_copy_buffer_to_image2)(cmd, &copy) };
        transition(
            VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            VK_IMAGE_LAYOUT_GENERAL,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            VK_ACCESS_2_TRANSFER_WRITE_BIT,
            VK_PIPELINE_STAGE_2_FRAGMENT_SHADER_BIT,
            VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
        );
        // Keep any previous resized image alive until this frame slot's fence
        // completes again instead of stalling the graphics queue.
        replace_layered_image(
            &mut self.layered_uploaded,
            &mut self.layered_retired[slot],
            (frame.generation, image, x, y, w, h),
        );
        settle_layered_scan(
            &mut self.layered_scan_gen,
            generation,
            LayeredScanOutcome::Uploaded,
        );
    }

    /// The uploaded layered surface as a sampled plane over `extent`, when
    /// a visible surface still carries the uploaded frame.
    fn layered_perf(
        uploaded: &Option<(u64, Arc<NativeImage>, i32, i32, u32, u32)>,
        extent: VkExtent2D,
    ) -> Option<PerfHud<'_>> {
        let (generation, image, x, y, fw, fh) = uploaded.as_ref()?;
        // Only the uploaded frame may be shown: a hidden surface or another
        // window's visible frame must not keep a stale overlay on screen.
        let visible = pengvin_win32::window::layered_surfaces();
        if !layered_visible_generation(
            visible.iter().map(|(frame, _, _)| frame.generation),
            *generation,
        ) {
            return None;
        }
        let x = *x;
        let y = *y;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + *fw as i32).min(extent.width as i32);
        let y1 = (y + *fh as i32).min(extent.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let source = [
            (x0 - x).min(image.desc.width as i32),
            (y0 - y).min(image.desc.height as i32),
            (x1 - x).min(image.desc.width as i32),
            (y1 - y).min(image.desc.height as i32),
        ];
        if source[2] <= source[0] || source[3] <= source[1] {
            return None;
        }
        Some(PerfHud {
            plane: Plane {
                image,
                space: Space::Srgb,
                source: Some(source),
                placement: Some([
                    x0 as f32 / extent.width.max(1) as f32,
                    y0 as f32 / extent.height.max(1) as f32,
                    x1 as f32 / extent.width.max(1) as f32,
                    y1 as f32 / extent.height.max(1) as f32,
                ]),
                key: None,
            },
            query: None,
        })
    }

    pub fn present_mode(&self) -> &'static str {
        present_mode_name(self.present_mode)
    }

    pub fn surface_modes(&self) -> Vec<&'static str> {
        self.surface_modes.iter().map(|&m| present_mode_name(m)).collect()
    }

    /// Whether the surface reports when presents go out, and whether it also takes a time to show one at.
    fn timing_surface(&self) -> Result<bool, &'static str> {
        if !self.ctx.extensions.present_timing
            || self.ctx.dev.get_past_presentation_timing_ext.is_none()
            || self.ctx.dev.set_swapchain_present_timing_queue_size_ext.is_none()
        {
            return Err("the device lacks VK_EXT_present_timing");
        }
        let Some(get_caps2) = self.ctx.inst.get_physical_device_surface_capabilities2_khr else {
            return Err("the instance lacks VK_KHR_get_surface_capabilities2");
        };
        let mut timing = VkPresentTimingSurfaceCapabilitiesEXT {
            sType: VK_STRUCTURE_TYPE_PRESENT_TIMING_SURFACE_CAPABILITIES_EXT,
            pNext: std::ptr::null_mut(),
            presentTimingSupported: 0,
            presentAtAbsoluteTimeSupported: 0,
            presentAtRelativeTimeSupported: 0,
            presentStageQueries: 0,
        };
        let info = VkPhysicalDeviceSurfaceInfo2KHR {
            sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SURFACE_INFO_2_KHR,
            pNext: std::ptr::null(),
            surface: self.surface.handle,
        };
        // SAFETY: plain data, every field written by the driver or zero.
        let mut caps = VkSurfaceCapabilities2KHR {
            sType: VK_STRUCTURE_TYPE_SURFACE_CAPABILITIES_2_KHR,
            pNext: (&raw mut timing).cast(),
            surfaceCapabilities: unsafe { std::mem::zeroed() },
        };
        let res = unsafe { get_caps2(self.ctx.physical_device, &info, &mut caps) };
        timing_from_surface(res, timing.presentTimingSupported != 0, timing.presentStageQueries)?;
        let at_time = timing.presentAtAbsoluteTimeSupported != 0;
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            tracing::info!(
                surface = at_time,
                device = self.ctx.extensions.present_at_time,
                relative = timing.presentAtRelativeTimeSupported != 0,
                "presents at an absolute time (the surface; the device)"
            )
        });
        Ok(at_time && self.ctx.extensions.present_at_time)
    }

    pub(super) fn timing_queue(ctx: &VkContext, swapchain: VkSwapchainKHR) -> Result<(), &'static str> {
        let set = ctx.dev.set_swapchain_present_timing_queue_size_ext.ok_or("the device lacks VK_EXT_present_timing")?;
        match unsafe { set(ctx.device, swapchain, super::shown::TIMING_QUEUE) } {
            VK_SUCCESS => Ok(()),
            _ => Err("vkSetSwapchainPresentTimingQueueSizeEXT failed"),
        }
    }

    pub(super) fn time_domains(ctx: &VkContext, swapchain: VkSwapchainKHR) -> Result<Vec<(i32, u64)>, &'static str> {
        let get = ctx.dev.get_swapchain_time_domain_properties_ext.ok_or("the device lacks VK_EXT_present_timing")?;
        let mut domains = [0i32; 8];
        let mut ids = [0u64; 8];
        let mut props = VkSwapchainTimeDomainPropertiesEXT {
            sType: VK_STRUCTURE_TYPE_SWAPCHAIN_TIME_DOMAIN_PROPERTIES_EXT,
            pNext: std::ptr::null_mut(),
            timeDomainCount: domains.len() as u32,
            pTimeDomains: domains.as_mut_ptr(),
            pTimeDomainIds: ids.as_mut_ptr(),
        };
        // SAFETY: both arrays hold `timeDomainCount` entries, as many as the call may write; the counter is not asked.
        let res = unsafe { get(ctx.device, swapchain, &mut props, std::ptr::null_mut()) };
        if res != VK_SUCCESS && res != VK_INCOMPLETE {
            return Err("vkGetSwapchainTimeDomainPropertiesEXT failed");
        }
        let n = (props.timeDomainCount as usize).min(domains.len());
        Ok(domains[..n].iter().copied().zip(ids[..n].iter().copied()).collect())
    }

    /// The id of the time domain presents ask for their records on: one the swapchain offers, read beside
    /// `CLOCK_MONOTONIC` ([`super::shown::offered`]).
    fn time_domain(&self, swapchain: VkSwapchainKHR) -> Result<u64, &'static str> {
        Self::timing_queue(self.ctx, swapchain)?;
        let offered = Self::time_domains(self.ctx, swapchain)?;
        super::shown::offered(self.ctx, swapchain, offered).ok_or("the swapchain offers no time domain read beside CLOCK_MONOTONIC")
    }

    pub fn extent(&self) -> VkExtent2D {
        self.extent
    }

    pub fn format(&self) -> VkSurfaceFormatKHR {
        self.format
    }

    pub fn is_opaque(&self) -> bool {
        self.composite_alpha == VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR
    }

    pub fn images(&self) -> &[VkImage] {
        &self.images
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if self.extent.width != width || self.extent.height != height {
            self.extent = VkExtent2D { width, height };
            self.needs_recreate = true;
        }
    }

    /// A generator that gave up goes, after presenting what it holds; the swapchain is then made again without
    /// what it needed (extra images, the copy usage, present ids and timing off).
    fn drop_dlssg_given_up(&mut self) {
        if self.dlssg.is_some() && !super::dlssg::generating() {
            if let Some(dlssg) = self.dlssg.take() {
                dlssg.destroy();
            }
            self.needs_recreate = true;
        }
    }

    fn recreate_swapchain(&mut self) -> Result<bool, VkError> {
        // A frame the pacing thread still holds is presented on the swapchain it was acquired from.
        if let Some(dlssg) = &self.dlssg {
            dlssg.flush();
        }
        let (width, height) = (self.extent.width, self.extent.height);
        let get_caps = self
            .ctx
            .inst
            .get_physical_device_surface_capabilities_khr
            .ok_or_else(|| {
                VkError::Unsupported("vkGetPhysicalDeviceSurfaceCapabilitiesKHR missing".into())
            })?;
        let get_modes = self
            .ctx
            .inst
            .get_physical_device_surface_present_modes_khr
            .ok_or_else(|| {
                VkError::Unsupported("vkGetPhysicalDeviceSurfacePresentModesKHR missing".into())
            })?;
        let create_sc = self.ctx.dev.create_swapchain_khr.unwrap();
        let destroy_sc = self.ctx.dev.destroy_swapchain_khr.unwrap();
        let get_sc_images = self.ctx.dev.get_swapchain_images_khr.unwrap();

        let mut caps = VkSurfaceCapabilitiesKHR::default();
        VkError::check("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", unsafe {
            get_caps(self.ctx.physical_device, self.surface.handle, &mut caps)
        })?;
        if caps.currentExtent.width == 0 || caps.currentExtent.height == 0 {
            self.needs_recreate = true;
            return Ok(false);
        }
        let _ = self.ctx.graphics_queue().wait_idle(self.ctx);

        let mut stands = super::framegen::stands();
        let formats = surface_formats(self.ctx, self.surface.handle)?;
        let chosen_format = if self.output == Output::Hdr10 {
            // AMD's frame generation swapchain takes A2B10G10R10 alone (`framegen`): it is preferred then.
            let for_framegen = stands
                .then(|| {
                    formats.iter().copied().find(|f| {
                        f.format == VK_FORMAT_A2B10G10R10_UNORM_PACK32
                            && f.colorSpace == VK_COLOR_SPACE_HDR10_ST2084_EXT
                    })
                })
                .flatten();
            for_framegen.or_else(|| hdr10_format(&formats)).ok_or_else(|| {
                VkError::Unsupported(
                    "the title's window does not offer a packed HDR10 surface format".into(),
                )
            })?
        } else {
            formats
                .iter()
                .copied()
                .find(|f| {
                    f.format == VK_FORMAT_B8G8R8A8_UNORM
                        && f.colorSpace == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR
                })
                .or_else(|| {
                    formats.iter().copied().find(|f| {
                        f.format == VK_FORMAT_R8G8B8A8_UNORM
                            && f.colorSpace == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR
                    })
                })
                .or_else(|| {
                    formats
                        .iter()
                        .copied()
                        .find(|f| f.colorSpace != VK_COLOR_SPACE_HDR10_ST2084_EXT)
                })
                .ok_or_else(|| VkError::Unsupported("surface reports no SDR format".into()))?
        };

        let mut mode_count = 0u32;
        VkError::check("vkGetPhysicalDeviceSurfacePresentModesKHR(count)", unsafe {
            get_modes(
                self.ctx.physical_device,
                self.surface.handle,
                &mut mode_count,
                std::ptr::null_mut(),
            )
        })?;
        let mut modes = vec![0u32; mode_count as usize];
        if mode_count > 0 {
            VkError::check("vkGetPhysicalDeviceSurfacePresentModesKHR", unsafe {
                get_modes(
                    self.ctx.physical_device,
                    self.surface.handle,
                    &mut mode_count,
                    modes.as_mut_ptr(),
                )
            })?;
        }
        let present_mode = present_mode_for(&modes, synced_present());
        crate::pacing::policy().set_aim(synced_present());

        let extent = if caps.currentExtent.width != u32::MAX {
            caps.currentExtent
        } else {
            VkExtent2D {
                width: width
                    .max(1)
                    .clamp(caps.minImageExtent.width, caps.maxImageExtent.width.max(1)),
                height: height.max(1).clamp(
                    caps.minImageExtent.height,
                    caps.maxImageExtent.height.max(1),
                ),
            }
        };

        // NVIDIA's frame generation copies the composed frame out of the swapchain's image: without that usage on
        // this surface it cannot run, and the swapchain is made as without it.
        if self.dlssg.is_some() && caps.supportedUsageFlags & VK_IMAGE_USAGE_TRANSFER_SRC_BIT == 0 {
            super::dlssg::give_up("the surface's images cannot be copied from (no VK_IMAGE_USAGE_TRANSFER_SRC_BIT)");
        }
        self.drop_dlssg_given_up();
        let dlssg_extra = self.dlssg.as_ref().map_or(0, super::dlssg::Generator::extra_swapchain_images);
        let mut image_count = (caps.minImageCount + 1 + dlssg_extra).max(FRAMES_IN_FLIGHT as u32);
        if caps.maxImageCount > 0 {
            image_count = image_count.min(caps.maxImageCount);
        }

        let composite_alpha =
            if (caps.supportedCompositeAlpha & VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR) != 0 {
                VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR
            } else {
                1u32 << caps.supportedCompositeAlpha.trailing_zeros()
            };

        let format_changed = self.format.format != chosen_format.format
            || self.format.colorSpace != chosen_format.colorSpace;
        let next_composer = if self.composer.is_none() || format_changed {
            Some(Composer::new(self.ctx, chosen_format.format, self.output)?)
        } else {
            None
        };

        let _retiring = super::shown::retiring();
        let old_swapchain = std::mem::replace(&mut self.swapchain, VK_NULL_HANDLE);
        self.needs_recreate = true;
        self.images.clear();
        for view in self.views.drain(..) {
            unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
        }
        for sem in self.render_finished_semaphores.drain(..) {
            self.ctx.destroy_semaphore(sem);
        }
        let ci = VkSwapchainCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
            pNext: std::ptr::null(),
            flags: 0,
            surface: self.surface.handle,
            minImageCount: image_count,
            imageFormat: chosen_format.format,
            imageColorSpace: chosen_format.colorSpace,
            imageExtent: extent,
            imageArrayLayers: 1,
            imageUsage: VK_IMAGE_USAGE_TRANSFER_DST_BIT
                | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
                | if self.dlssg.is_some() { VK_IMAGE_USAGE_TRANSFER_SRC_BIT } else { 0 },
            imageSharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
            preTransform: if (caps.supportedTransforms & VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR) != 0
            {
                VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR
            } else {
                caps.currentTransform
            },
            compositeAlpha: composite_alpha,
            presentMode: present_mode,
            clipped: VK_TRUE,
            oldSwapchain: old_swapchain,
        };

        let mut ci = ci;
        let timing_surface = self.timing_surface();
        let pace_amd = self.surface.wayland && present_mode == VK_PRESENT_MODE_MAILBOX_KHR && timing_surface.is_ok();
        let mut new_swapchain = old_swapchain;
        let mut old_swapchain = old_swapchain;
        // AMD's swapchain made again in place keeps the images it made at first, in their first format: after
        // a format change (SDR to HDR10) the interpolation read 10-bit frames as 8-bit ones. It is made anew.
        if let Some(framegen) = self.framegen.take_if(|fg| !stands || format_changed || fg.extent() != extent) {
            framegen.destroy(self.ctx, old_swapchain);
            old_swapchain = VK_NULL_HANDLE;
            new_swapchain = VK_NULL_HANDLE;
            ci.oldSwapchain = VK_NULL_HANDLE;
        }
        if stands {
            super::framegen::take_queue();
            if self.framegen.is_none() && old_swapchain != VK_NULL_HANDLE {
                unsafe { destroy_sc(self.ctx.device, old_swapchain, std::ptr::null()) };
                old_swapchain = VK_NULL_HANDLE;
                new_swapchain = VK_NULL_HANDLE;
                ci.oldSwapchain = VK_NULL_HANDLE;
            }
        } else {
            super::framegen::release_queue();
        }
        // AMD's swapchain is remade in place; on failure it is destroyed and our own is made, so the surface always has one.
        let remade = self.framegen.as_mut().map(|framegen| framegen.recreate(self.ctx, &ci, &mut new_swapchain, pace_amd));
        if let Some(res) = remade.filter(|&res| res != VK_SUCCESS) {
            if let Some(framegen) = self.framegen.take() {
                framegen.destroy(self.ctx, old_swapchain);
            }
            super::framegen::give_up(&format!("AMD's swapchain could not be made again (VkResult {res})"));
            stands = false;
            old_swapchain = VK_NULL_HANDLE;
            new_swapchain = VK_NULL_HANDLE;
            ci.oldSwapchain = VK_NULL_HANDLE;
        }
        let created = match &mut self.framegen {
            Some(_) => VK_SUCCESS,
            None => {
                let framegen = stands
                    .then(|| super::framegen::Swapchain::create(self.ctx, &ci, &mut new_swapchain, pace_amd))
                    .flatten();
                match framegen {
                    Some(Ok(framegen)) => {
                        self.framegen = Some(framegen);
                        VK_SUCCESS
                    }
                    refused => {
                        if let Some(Err(why)) = refused {
                            super::framegen::give_up(&format!("AMD's swapchain could not stand for PengVIn's: {why}"));
                        }
                        new_swapchain = VK_NULL_HANDLE;
                        if timing_surface.is_ok() {
                            ci.flags |= VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT;
                        }
                        let listed_by_use = VkSwapchainImagesListedByUsePENGVIN {
                            sType: VK_STRUCTURE_TYPE_SWAPCHAIN_IMAGES_LISTED_BY_USE_PENGVIN,
                            pNext: ci.pNext,
                        };
                        if self.ctx.driver_id == VK_DRIVER_ID_MESA_RADV {
                            ci.pNext = (&raw const listed_by_use).cast();
                        }
                        let created = unsafe { create_sc(self.ctx.device, &ci, std::ptr::null(), &mut new_swapchain) };
                        if old_swapchain != VK_NULL_HANDLE {
                            unsafe { destroy_sc(self.ctx.device, old_swapchain, std::ptr::null()) };
                        }
                        created
                    }
                }
            }
        };
        VkError::check("vkCreateSwapchainKHR", created)?;
        self.present_mode = present_mode;
        self.present_ids = present_ids_on(
            self.ctx.extensions.present_wait && self.ctx.dev.wait_for_present_khr.is_some(),
            self.framegen.is_some(),
        ).and(if self.dlssg.is_some() { Err("DLSS frame generation controls presentation") } else { Ok(()) });
        self.present_timing = match (self.framegen.is_some(), timing_surface) {
            (true, _) => Err("AMD's frame generation swapchain presents"),
            (false, Err(why)) => Err(why),
            (false, Ok(_)) => self.time_domain(new_swapchain),
        };
        self.present_at = matches!(timing_surface, Ok(true)) && self.present_timing.is_ok();
        if let Err(why) = self.present_timing {
            static TOLD: pengvin_probe::Mutex<Vec<&'static str>> = pengvin_probe::Mutex::new(Vec::new());
            let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
            if !told.contains(&why) {
                told.push(why);
                tracing::info!(why, "presents do not ask when their first pixel went out: a present's wait returning counts as shown");
            }
        }
        let get_sc_images = match &self.framegen {
            Some(framegen) => framegen.get_images(),
            None => get_sc_images,
        };
        self.swapchain = new_swapchain;
        self.format = chosen_format;
        self.set_hdr_metadata();
        if let Some(composer) = next_composer {
            self.composer = Some(composer);
        }

        let mut sc_img_count = 0u32;
        VkError::check("vkGetSwapchainImagesKHR(count)", unsafe {
            get_sc_images(
                self.ctx.device,
                new_swapchain,
                &mut sc_img_count,
                std::ptr::null_mut(),
            )
        })?;
        let mut images = vec![VK_NULL_HANDLE; sc_img_count as usize];
        VkError::check("vkGetSwapchainImagesKHR", unsafe {
            get_sc_images(
                self.ctx.device,
                new_swapchain,
                &mut sc_img_count,
                images.as_mut_ptr(),
            )
        })?;

        images.truncate(sc_img_count as usize);
        for &image in &images {
            let info = VkImageViewCreateInfo {
                sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                image,
                viewType: VK_IMAGE_VIEW_TYPE_2D,
                format: chosen_format.format,
                components: VkComponentMapping::default(),
                subresourceRange: VkImageSubresourceRange {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    baseMipLevel: 0,
                    levelCount: 1,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
            };
            let mut view = VK_NULL_HANDLE;
            VkError::check("vkCreateImageView(swapchain)", unsafe {
                (self.ctx.dev.create_image_view)(
                    self.ctx.device,
                    &info,
                    std::ptr::null(),
                    &mut view,
                )
            })?;
            self.views.push(view);
        }
        for _ in 0..images.len() {
            self.render_finished_semaphores
                .push(self.ctx.create_binary_semaphore()?);
        }

        self.acquirable = images.len().saturating_sub(caps.minImageCount as usize);
        self.images = images;
        self.composite_alpha = composite_alpha;
        self.extent = extent;
        self.present_mode = present_mode;
        SURFACE_PRESENT_CAPS.store(surface_present_caps(self.surface.wayland, &modes), Ordering::Release);
        self.surface_modes = modes;
        self.needs_recreate = false;
        if format_changed || (width, height) != (extent.width, extent.height) {
            tracing::info!(
                format = self.format.format,
                color_space = self.format.colorSpace,
                width = extent.width,
                height = extent.height,
                vsync = synced_present(),
                "title swapchain recreated"
            );
        }
        tracing::info!(
            present_mode = present_mode_name(present_mode),
            synced = synced_present(),
            surface_modes = ?self.surface_modes.iter().map(|&m| present_mode_name(m)).collect::<Vec<_>>(),
            "title swapchain present mode"
        );
        Ok(true)
    }

    fn set_hdr_metadata(&self) {
        if self.output != Output::Hdr10 {
            return;
        }
        let settings = super::hdr_settings::settings();
        // The title is told this display's luminance (`XDisplayTryEnableHdrMode`) and grades for it, so the content
        // stays inside it: the compositor need not tone-map.
        let (max_content, max_average) = (settings.peak, settings.full_frame);
        let metadata = VkHdrMetadataEXT {
            sType: VK_STRUCTURE_TYPE_HDR_METADATA_EXT,
            pNext: std::ptr::null(),
            displayPrimaryRed: VkXYColorEXT { x: 0.708, y: 0.292 },
            displayPrimaryGreen: VkXYColorEXT { x: 0.170, y: 0.797 },
            displayPrimaryBlue: VkXYColorEXT { x: 0.131, y: 0.046 },
            whitePoint: VkXYColorEXT {
                x: 0.3127,
                y: 0.3290,
            },
            maxLuminance: settings.peak,
            minLuminance: settings.min,
            maxContentLightLevel: max_content,
            maxFrameAverageLightLevel: max_average,
        };
        if !self.ctx.extensions.hdr_metadata {
            tracing::info!(
                "HDR10 swapchain metadata unavailable; continuing without VK_EXT_hdr_metadata"
            );
            return;
        }
        if let Some(framegen) = &self.framegen {
            // AMD's handle means nothing to the driver: the DLL's own function hands the metadata on.
            if !framegen.set_hdr_metadata(self.ctx.device, self.swapchain, &metadata) {
                tracing::warn!("frame generation: AMD's DLL gave no HDR metadata function; the swapchain goes without");
                return;
            }
            tracing::info!(peak_nits = settings.peak, "HDR10 swapchain metadata set through AMD's swapchain");
        } else if let Some(set_metadata) = self.ctx.dev.set_hdr_metadata_ext {
            // SAFETY: this swapchain belongs to the device, and both one-element arrays
            // remain valid for the duration of vkSetHdrMetadataEXT.
            unsafe {
                set_metadata(self.ctx.device, 1, &self.swapchain, &metadata);
            }
            tracing::info!(
                peak_nits = settings.peak,
                peak_from = ?settings.peak_from,
                minimum_nits = metadata.minLuminance,
                max_content_nits = max_content,
                max_frame_average_nits = max_average,
                "HDR10 swapchain metadata set"
            );
        } else {
            tracing::warn!(
                "VK_EXT_hdr_metadata was enabled but vkSetHdrMetadataEXT could not be loaded"
            );
        }
    }

    /// `title_frame` is the title's frame current at its PresentX, for Anti-Lag's PRESENT update.
    pub fn present(&mut self, planes: &[Plane], title_frame: u64) -> Result<bool, VkError> {
        self.present_sampled(planes, Output::for_planes(planes), title_frame, &mut None, &mut Vec::new())
    }

    fn composition_query(
        &mut self,
        slot: usize,
        attempt: Option<&PresentAttempt>,
    ) -> Option<Arc<CompositionQuery>> {
        let clock = self
            .composition_clock
            .get_or_init(|| {
                CompositionClock::for_queue(self.ctx, self.ctx.graphics_queue().family())
            })
            .as_ref()?;
        let pool = &mut self.composition_queries[slot];
        if pool.is_none() {
            *pool = clock.allocate_present(self.ctx);
        }
        let pool = pool.as_mut()?;
        if Arc::get_mut(pool).is_none() && let Some(attempt) = attempt {
            attempt.refresh_queries();
        }
        // The slot fence has already completed and exclusive ownership rules out a concurrent reader.
        let query = Arc::get_mut(pool)?;
        if let Some(attempt) = attempt {
            clock.reset_present(query, attempt.key());
        } else {
            clock.reset(query, crate::light::QUERY_EPOCH);
        }
        Some(Arc::clone(pool))
    }

    /// Each acquire uses the current handle's owner. Recreation can replace the AMD
    /// proxy with native WSI (or the reverse) between the first call and its retry.
    fn acquire_image(&self, semaphore: VkSemaphore, image_index: &mut u32) -> VkResult {
        let acquire = match &self.framegen {
            Some(framegen) => framegen.acquire(),
            None => self.ctx.dev.acquire_next_image_khr.unwrap(),
        };
        let _presenting = super::shown::presenting();
        // SAFETY: the handle and entry point are from the same current swapchain.
        unsafe { acquire(self.ctx.device, self.swapchain, u64::MAX, semaphore, VK_NULL_HANDLE, image_index) }
    }

    pub fn present_sampled(
        &mut self,
        planes: &[Plane],
        output: Output,
        title_frame: u64,
        attempt: &mut Option<PresentAttempt>,
        retired: &mut Vec<Arc<NativeImage>>,
    ) -> Result<bool, VkError> {
        if planes.is_empty() {
            return Ok(false);
        }
        pengvin_win32::steam_overlay::answer_recording();
        let hdr10 = output == Output::Hdr10;
        if output != self.output {
            self.output = output;
            self.needs_recreate = true;
        }
        if !self.surface_modes.is_empty()
            && present_mode_for(&self.surface_modes, synced_present()) != self.present_mode
        {
            self.needs_recreate = true;
        }
        let rgen = LIVE_RESIZE_GEN.load(Ordering::Acquire);
        if rgen != self.seen_resize_gen {
            self.seen_resize_gen = rgen;
            self.needs_recreate = true;
        }
        if super::dlssg::apply_switch() {
            self.base_rate.clear();
            if let Some(generator) = self.dlssg.take() {
                generator.destroy();
            }
            self.dlssg = super::dlssg::Generator::new(self.ctx, FRAMES_IN_FLIGHT);
            self.needs_recreate = true;
        }
        // FSR multi-frame generation is wanted only once the title's FidelityFX DLL is served with the shim, after the
        // first swapchain (made while AMD's frame generation held its queue): its generator comes then. A generator that
        // fails gives up (no longer wanted); one not yet active returns at once.
        if self.dlssg.is_none() && self.framegen.is_none() && super::dlssg::wanted() && !super::framegen::stands() {
            self.dlssg = super::dlssg::Generator::new(self.ctx, FRAMES_IN_FLIGHT);
            self.needs_recreate |= self.dlssg.is_some();
        }
        if self.framegen.is_some() != super::framegen::stands() {
            self.needs_recreate = true;
        }
        self.drop_dlssg_given_up();
        if self.needs_recreate && !self.recreate_swapchain()? {
            return Ok(false);
        }
        let prepare = |presenter: &Self| {
            hdr10
                .then(|| {
                    presenter
                        .composer
                        .as_ref()
                        .expect("created with swapchain")
                        .prepare_hdr10(planes, presenter.extent)
                })
                .transpose()
        };
        let mut hdr_composition = prepare(self)?;

        let slot = self.frame_index;
        let fence = self.in_flight_fences[slot];
        let acquire_sem = self.acquire_semaphores[slot];
        let cmd = self.cmd_buffers[slot];

        let wait = crate::light::start();
        self.ctx.wait_fence(fence)?;
        crate::light::Counter::Fence.since(wait);
        // Fence `slot` signaled above, so images retired on this slot's previous cycle are no longer sampled.
        self.layered_retired[slot].clear();

        let layer = crate::hud::BenchmarkLayer::for_present();
        let allow_dlssg = self.framegen.is_none() && matches!(layer, crate::hud::BenchmarkLayer::None);
        let mut generation = None;
        if let Some(dlssg) = self.dlssg.as_mut() {
            if allow_dlssg {
                if dlssg.reserve(self.acquirable) {
                    self.needs_recreate = true;
                }
                dlssg.take_wait_error()?;
                if self.composer.is_some() {
                    generation = dlssg.begin(slot, title_frame, self.extent, self.format);
                }
            } else {
                if dlssg.flush() {
                    self.needs_recreate = true;
                }
                dlssg.take_wait_error()?;
            }
        }

        let mut image_index = 0u32;
        let acquire = crate::light::start();
        let acq_res = self.acquire_image(acquire_sem, &mut image_index);
        if acq_res == VK_ERROR_OUT_OF_DATE_KHR {
            // Made for the old swapchain's size.
            generation = None;
            if !self.recreate_swapchain()? {
                return Ok(false);
            }
            hdr_composition = prepare(self)?;
            let retry = self.acquire_image(acquire_sem, &mut image_index);
            if retry != VK_SUCCESS && retry != VK_SUBOPTIMAL_KHR {
                return Err(VkError::Vulkan("vkAcquireNextImageKHR(retry)", retry));
            }
        } else if acq_res != VK_SUCCESS && acq_res != VK_SUBOPTIMAL_KHR {
            return Err(VkError::Vulkan("vkAcquireNextImageKHR", acq_res));
        }
        crate::light::Counter::Acquire.since(acquire);
        let plan = crate::pacing::accept();
        let mut generated_images: Vec<u32> = Vec::new();
        if let (Some(g), Some(dlssg)) = (&generation, &self.dlssg) && !dlssg.warming_up(g) {
            let frames = dlssg.frames().min(self.acquirable);
            if frames < dlssg.frames() {
                static TOLD: std::sync::Once = std::sync::Once::new();
                TOLD.call_once(|| {
                    tracing::warn!(images = self.images.len(), acquirable = self.acquirable, generated = frames,
                        "Frame generation: the swapchain has too few images for every generated frame; fewer are shown");
                });
            }
            for k in 0..frames {
                let mut index = 0u32;
                let res = self.acquire_image(dlssg.acquire_semaphore(slot, k), &mut index);
                match res {
                    VK_SUCCESS => generated_images.push(index),
                    VK_SUBOPTIMAL_KHR => {
                        self.needs_recreate = true;
                        generated_images.push(index);
                    }
                    other => {
                        if other == VK_ERROR_OUT_OF_DATE_KHR {
                            self.needs_recreate = true;
                        }
                        break;
                    }
                }
            }
            if generated_images.is_empty() {
                generation = None;
            }
        }


        VkError::check("vkResetFences(present)", unsafe {
            (self.ctx.dev.reset_fences)(self.ctx.device, 1, &fence)
        })?;
        VkError::check("vkResetCommandBuffer(present)", unsafe {
            (self.ctx.dev.reset_command_buffer)(cmd, 0)
        })?;

        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        VkError::check("vkBeginCommandBuffer(present)", unsafe {
            (self.ctx.dev.begin_command_buffer)(cmd, &begin)
        })?;
        crate::vk::probe::began(cmd, 0, begin.flags);
        let benchmark = attempt.is_some() && self.framegen.is_none();
        let query = if self.composer.is_some() && (benchmark || crate::light::sample_gpu(crate::light::Stage::Composition)) {
            self.composition_query(slot, attempt.as_ref())
        } else {
            None
        };
        if let Some(query) = &query {
            unsafe {
                (self.ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, query.pool, 0);
            }
        }

        let image = image_index as usize;
        let sdr_output = self.format.colorSpace == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR;
        let presenting = self.framegen.as_mut().map(|fg| fg.configure(self.swapchain));
        let present_fn = match self.framegen.as_ref() {
            Some(fg) => fg.present(),
            None => self.ctx.dev.queue_present_khr.unwrap(),
        };
        if self.composer.is_some() {
            self.layered_upload(cmd, slot);
            self.menu_overlay.prepare(self.ctx, cmd, slot, self.extent);
        }
        let mod_overlays = if self.composer.is_some() {
            self.mod_overlays.prepare(self.ctx, cmd, slot, self.extent)
        } else {
            Vec::new()
        };
        let title_has_ui = planes.len() == 2;
        let combined_planes: Vec<Plane<'_>>;
        let (planes, hdr_composition) = if !mod_overlays.is_empty() {
            combined_planes = planes
                .iter()
                .copied()
                .chain(mod_overlays)
                .collect();
            let hdr_comp = if hdr10 {
                Some(
                    self.composer
                        .as_ref()
                        .expect("created with swapchain")
                        .prepare_hdr10(&combined_planes, self.extent)?,
                )
            } else {
                hdr_composition
            };
            (combined_planes.as_slice(), hdr_comp)
        } else {
            (planes, hdr_composition)
        };
        let amd_over = self.framegen.as_ref().is_some_and(|fg| fg.shows_over());
        let over = self.composer.as_ref().filter(|_| amd_over || generation.is_some()).and_then(|composer| {
            let mut over = composer.split(planes, self.extent, sdr_output)?;
            composer.cache_layer(&mut over, self.extent, amd_over)?;
            if title_has_ui {
                over.track_hud(title_frame, self.extent, planes.len());
            }
            if planes.len() > 1 {
                static FIRST: std::sync::Once = std::sync::Once::new();
                FIRST.call_once(|| tracing::info!(hdr10, amd_over, planes = planes.len(),
                    "frame generation: interpolating the scene without the title's UI"));
            }
            Some(over)
        });
        let mut curtain = false;
        let mut hud = PresentMetrics {
            sim_to_present_ns: plan.and_then(|p| p.sim_to_present_ns),
            ..PresentMetrics::default()
        };
        let mut hud_query = false;
        let mut shown_hud = crate::hud::HeldPanels::default();
        let mut recorded = None;
        let level = pengvin_core::hud::level();
        let dlssg_timed = generation.is_some()
            && self.present_timing.is_ok()
            && (crate::hud::enabled(level) || crate::light::capturing() || super::dlssg::refresh_slots());
        let counts = if dlssg_timed {
            self.dlssg.as_mut().and_then(|g| g.frame_counts(self.swapchain))
        } else {
            None
        };
        if let Some(composer) = &self.composer {
            let started = attempt.is_some().then(std::time::Instant::now);
            let picture = crate::hud::Picture {
                image: self.images[image],
                extent: self.extent,
                format: self.format.format,
                pq: hdr10,
                shown: if self.framegen.is_some() {
                    Some(pengvin_win32::vk_thunk::dll_presents())
                } else {
                    counts.map(|(shown, _)| shown)
                },
                made: counts.map(|(_, made)| made),
            };
            if self.framegen.is_none() {
                let _ = self.hud.prepare(self.ctx, cmd, slot, &picture, &layer, level);
                hud.cpu_ns = started.map(|start| start.elapsed().as_nanos() as u64);
                hud.no_plane = !crate::hud::enabled(level);
                let _ = self.hud.prepare_mod_overlay(self.ctx, cmd, slot, &picture, &layer);
            }
            let perf_hud = if self.framegen.is_none() {
                self.hud
                    .perf_plane(slot)
                    .map(|plane| PerfHud { plane, query: query.as_ref().map(|query| query.pool) })
            } else {
                None
            };
            let mod_overlay = if self.framegen.is_none() {
                self.hud
                    .mod_overlay_plane(slot)
                    .map(|plane| PerfHud { plane, query: None })
            } else {
                None
            };
            let has_perf_hud = perf_hud.is_some();
            let overlays = Overlays {
                mod_overlay,
                perf_hud,
                layered: Self::layered_perf(&self.layered_uploaded, picture.extent),
            };
            let menu_overlays = self.menu_overlay.planes();
            let drawn = if let Some(over) = &over {
                composer.record_scene(cmd, planes, picture.image, self.views[image], picture.extent, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
                // Static UI is composed once. With motion each output needs
                // its own layer, including the final unshifted real frame.
                if over.moving() {
                    None
                } else {
                    composer.record_layer(cmd, self.extent, over, overlays, &menu_overlays, 0.0)
                }
            } else {
                composer.record_with_overlays(
                    cmd, planes, picture.image, self.views[image], picture.extent,
                    sdr_output, hdr_composition.as_ref(), overlays, &menu_overlays,
                )
            };
            let drawn = std::cell::Cell::new(drawn);
            if let (Some(generation), Some(dlssg)) = (generation.take(), self.dlssg.as_mut()) {
                let targets: Vec<_> = generated_images.iter().map(|&i| self.images[i as usize]).collect();
                let (ready, values) = (generation.ready, generation.values);
                let combine = over.as_ref().map(|over| |k: usize, source, remaining| {
                    if over.moving() {
                        let real = k == generated_images.len();
                        let mut layers = overlays;
                        if !real && let Some(hud) = &mut layers.perf_hud {
                            hud.query = None;
                        }
                        let cost = composer.record_layer(cmd, self.extent, over, layers, &menu_overlays, remaining);
                        if real {
                            drawn.set(cost);
                        }
                    }
                    let i = generated_images.get(k).copied().unwrap_or(image_index) as usize;
                    composer.combine_layer(
                        cmd, (source, VK_IMAGE_LAYOUT_GENERAL),
                        (self.images[i], self.views[i], VK_IMAGE_LAYOUT_PRESENT_SRC_KHR), self.extent, over,
                    );
                });
                let made = dlssg.record(cmd, slot, generation, picture.image, &targets,
                    combine.as_ref().map(|draw| draw as &dyn Fn(usize, VkImageView, f32)));
                recorded = Some((ready, values, made));
            }
            if let Some(draw) = drawn.get() && has_perf_hud {
                hud.cpu_ns = hud.cpu_ns.map(|prepare| prepare + draw);
                hud_query = true;
            }
            if self.framegen.is_some() {
                if hud_after_generation(amd_over, over.is_some()) {
                    shown_hud = self.hud.record_held(self.ctx, cmd, slot, &picture);
                } else {
                    self.hud.record(self.ctx, cmd, slot, &picture);
                }
            }
            curtain = self.hud.record_benchmark(self.ctx, cmd, slot, &picture, layer);
        }

        if let Some(query) = &query {
            unsafe {
                (self.ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT, query.pool, 1);
            }
        }
        crate::vk::probe::ending(cmd);
        VkError::check("vkEndCommandBuffer(present)", unsafe {
            (self.ctx.dev.end_command_buffer)(cmd)
        }).inspect_err(|_| {
            self.hud.invalidate_upload();
            self.menu_overlay.invalidate_upload(slot);
        })?;

        let render_done_sem = self.render_finished_semaphores[image_index as usize];
        let wait_info = VkSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            semaphore: acquire_sem,
            value: 0,
            stageMask: VK_PIPELINE_STAGE_2_COLOR_ATTACHMENT_OUTPUT_BIT,
            deviceIndex: 0,
        };
        let cmd_info = VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: std::ptr::null(),
            commandBuffer: cmd,
            deviceMask: 0,
        };
        let signal_info = VkSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            semaphore: render_done_sem,
            value: 0,
            stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            deviceIndex: 0,
        };
        let mut waits = Vec::new();
        let mut signals = Vec::new();
        let mut generated = Vec::new();
        let mut batch_done = None;
        if let (Some(((producer, value), _, _)), Some(dlssg)) = (recorded, self.dlssg.as_mut()) {
            let info = |semaphore, value| VkSemaphoreSubmitInfo {
                sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                pNext: std::ptr::null(),
                semaphore,
                value,
                stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                deviceIndex: 0,
            };
            waits.reserve_exact(generated_images.len() + 2);
            signals.reserve_exact(generated_images.len() + 1 + usize::from(!generated_images.is_empty()));
            waits.push(info(acquire_sem, 0));
            waits.push(info(producer, value));
            signals.push(info(render_done_sem, 0));
            for (k, &index) in generated_images.iter().enumerate() {
                let done = self.render_finished_semaphores[index as usize];
                generated.push((index, done));
                waits.push(info(dlssg.acquire_semaphore(slot, k), 0));
                signals.push(info(done, 0));
            }
            if !generated_images.is_empty() {
                let done_sig = dlssg.next_signal();
                batch_done = Some(done_sig);
                signals.push(info(done_sig.0, done_sig.1));
            }
        }
        let waits = if waits.is_empty() { std::slice::from_ref(&wait_info) } else { waits.as_slice() };
        let signals = if signals.is_empty() { std::slice::from_ref(&signal_info) } else { signals.as_slice() };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: waits.len() as u32,
            pWaitSemaphoreInfos: waits.as_ptr(),
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_info,
            signalSemaphoreInfoCount: signals.len() as u32,
            pSignalSemaphoreInfos: signals.as_ptr(),
        };
        let composition = match query {
            Some(query) => CompositionTiming::Pending { query, submitted_ns: crate::frame::monotonic_ns(), with_hud: hud_query },
            None if attempt.is_some() && self.composer.is_some()
                && self.composition_clock.get().is_some_and(Option::is_some) =>
            {
                CompositionTiming::Lost
            }
            None => CompositionTiming::Unavailable,
        };
        self.ctx.graphics_queue().submit_marked(self.ctx, &[submit], fence, true)
            .inspect_err(|_| {
                self.hud.invalidate_upload();
                self.menu_overlay.invalidate_upload(slot);
            })?;
        self.layered_retired[slot].extend(retired.drain(..));

        if !benchmark && let CompositionTiming::Pending { query, .. } = &composition {
            crate::light::query(crate::light::Stage::Composition, Arc::clone(query));
        }

        let present_id = self.present_ids.is_ok().then(super::shown::next_id);
        let timing_asked = present_id.is_some() && self.present_timing.is_ok() && super::shown::may_time(self.swapchain);
        let aimed = plan.map(|p| p.target).filter(|t| self.present_at && t.not_before != 0 && shown_in_order(self.present_mode));
        let domain = self.present_timing.unwrap_or_default();
        let timing = present_timing(aimed, domain, |t| {
            super::shown::to_domain(self.ctx, self.swapchain, self.present_timing.ok()?, t)
        });
        let timings = VkPresentTimingsInfoEXT {
            sType: VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT,
            pNext: std::ptr::null(),
            swapchainCount: 1,
            pTimingInfos: &timing,
        };
        let id_info = present_id.as_ref().map(|id| VkPresentIdKHR {
            sType: VK_STRUCTURE_TYPE_PRESENT_ID_KHR,
            pNext: if timing_asked { (&raw const timings).cast() } else { std::ptr::null() },
            swapchainCount: 1,
            pPresentIds: id,
        });
        let present_info = VkPresentInfoKHR {
            sType: VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
            pNext: id_info.as_ref().map_or(std::ptr::null(), |info| {
                (info as *const VkPresentIdKHR).cast()
            }),
            waitSemaphoreCount: 1,
            pWaitSemaphores: &render_done_sem,
            swapchainCount: 1,
            pSwapchains: &self.swapchain,
            pImageIndices: &image_index,
            pResults: std::ptr::null_mut(),
        };
        super::anti_lag::present(title_frame);
        // A title frame that generated nothing goes out through the pacing thread too, after the frames it still
        // holds and paced like them: presented here at once, it would go out beside them and they would not be shown.
        // The pacing thread presents under `shown::presenting` itself, so it is not held here.
        let paced_plain = recorded.is_none() && allow_dlssg && self.dlssg.is_some();
        let guard = (recorded.is_none() && !paced_plain).then(super::shown::presenting);
        // No first pixel of this present goes out before its call begins: the lower bound of when it went out.
        let handed = std::time::Instant::now();
        let direct = recorded.is_none() && self.framegen.is_none() && !paced_plain;
        let timing = (self.present_timing.ok(), dlssg_timed);
        let pres_res = if let (Some((_, values, made)), Some(dlssg)) = (recorded, self.dlssg.as_mut()) {
            let result = dlssg.present(self.swapchain, &generated, made, (image_index, render_done_sem), timing, batch_done);
            dlssg.recorded(title_frame, present_accepted(result).then_some((values, made + 1)));
            result
        } else if let Some(dlssg) = self.dlssg.as_mut().filter(|_| paced_plain) {
            let result = dlssg.present(self.swapchain, &[], 0, (image_index, render_done_sem), (timing.0, false), None);
            dlssg.recorded(title_frame, None);
            result
        } else if self.framegen.is_some() {
            // AMD's present submits to the graphics queue through `framegen`'s submit, which takes the lock.
            let q = *self.ctx.graphics_queue().lock();
            let shown = super::framegen::Shown { composer: self.composer.as_ref(), over, hud: shown_hud,
                layered: Self::layered_perf(&self.layered_uploaded, self.extent),
                overlays: self.menu_overlay.planes(),
            };
            super::framegen::presenting(&shown, || unsafe { present_fn(q, &present_info) })
        } else {
            if let Some(dlssg) = self.dlssg.as_mut() {
                dlssg.recorded(title_frame, None);
            }
            let q = self.ctx.graphics_queue().lock();
            unsafe { present_fn(*q, &present_info) }
        };
        if present_accepted(pres_res) {
            if crate::settings::settings().frame_generation_guard {
                if self.framegen.is_some() || self.dlssg.is_some() {
                    self.base_rate.presented(std::time::Instant::now());
                } else {
                    self.base_rate.clear();
                }
            }
            crate::upscaler::rendered(direct);
            if crate::light::enabled() {
                crate::light::Counter::Present.add(handed.elapsed().as_nanos() as u64);
                crate::light::rendered(self.extent.width, self.extent.height, hdr10);
            }
        }
        super::anti_lag::present_done();
        let timed = match (present_id, &guard) {
            (Some(id), Some(guard)) if timing_asked => super::shown::time_asked(guard, self.swapchain, id, pres_res),
            _ => false,
        };
        drop(guard);
        if let Some(attempt) = attempt.take() {
            let present_id = attempt.id();
            if self.framegen.is_some() {
                // AMD's replacement does not expose the base frame's host WSI result.
                attempt.unobserved();
            } else {
                attempt.wsi(pres_res, composition, self.ctx.extensions.calibrated_timestamps, hud);
            }
            // INFO is an unbuffered stderr write: only curtain changes, not every measured present.
            static LAST_CURTAIN: AtomicU8 = AtomicU8::new(2);
            let now = u8::from(curtain);
            if LAST_CURTAIN.swap(now, Ordering::Relaxed) != now {
                tracing::info!(
                    target: "pengvin::benchmark",
                    present_id,
                    curtain = if curtain { "on" } else { "off" },
                    accepted = pres_res == VK_SUCCESS || pres_res == VK_SUBOPTIMAL_KHR,
                    "benchmark present curtain"
                );
            }
        }
        pengvin_probe::emit!(Present {
            id: present_id.unwrap_or(0),
            frame: crate::frame::current(),
            step: pengvin_probe::facts::PresentStep::Handed,
            at: 0,
        });
        drop(presenting);
        match pres_res {
            VK_SUCCESS => {}
            VK_SUBOPTIMAL_KHR | VK_ERROR_OUT_OF_DATE_KHR => {
                self.needs_recreate = true;
            }
            other => return Err(VkError::Vulkan("vkQueuePresentKHR", other)),
        }
        if let Some(dlssg) = &self.dlssg {
            dlssg.take_wait_error()?;
        }
        if let Some(id) = present_id.filter(|_| present_accepted(pres_res)) {
            if let Some(plan) = &plan {
                crate::pacing::policy().aimed(id, plan);
            }
            super::shown::queued(self.ctx, self.swapchain, id, timed, self.present_timing.is_ok(), handed, self.extent);
        }

        self.frame_index = (self.frame_index + 1) % FRAMES_IN_FLIGHT;
        Ok(present_accepted(pres_res))
    }
}

fn present_ids_on(device_can: bool, framegen: bool) -> Result<(), &'static str> {
    if !device_can {
        Err("the device lacks VK_KHR_present_id and VK_KHR_present_wait")
    } else if framegen {
        Err("AMD's frame generation swapchain presents")
    } else {
        Ok(())
    }
}

fn timing_from_surface(res: i32, supported: bool, stages: u32) -> Result<(), &'static str> {
    if res != VK_SUCCESS {
        Err("vkGetPhysicalDeviceSurfaceCapabilities2KHR failed")
    } else if !supported {
        Err("the surface does not report present timing (no presentation feedback)")
    } else if stages & VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT == 0 {
        Err("the surface does not report when a present's first pixel went out")
    } else {
        Ok(())
    }
}

/// A present's timing: when its first pixel went out is asked on `domain`; one aimed at a refresh carries its target's
/// `not_before` there (`to_domain` places a CLOCK_MONOTONIC time on it), three quarters of a refresh ahead of that
/// refresh, and the presentation engine shows it on the first refresh at or after that time: its target, never the
/// refresh before. Without `VK_PRESENT_TIMING_INFO_PRESENT_AT_NEAREST_REFRESH_CYCLE_BIT_EXT`: gamescope (whose WSI layer
/// hands a present's timing to it) and Mesa's Wayland swapchain take just under half a refresh off a time with it,
/// gamescope half of the window's cycle, which its frame limiter lengthens; with it, frames went out a refresh before
/// their target.
pub(super) fn present_timing(aimed: Option<Target>, domain: u64, to_domain: impl FnOnce(u64) -> Option<u64>) -> VkPresentTimingInfoEXT {
    VkPresentTimingInfoEXT {
        sType: VK_STRUCTURE_TYPE_PRESENT_TIMING_INFO_EXT,
        pNext: std::ptr::null(),
        flags: 0,
        targetTime: aimed.and_then(|t| to_domain(t.not_before)).unwrap_or(0),
        timeDomainId: domain,
        presentStageQueries: VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT,
        targetTimeDomainPresentStage: VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT,
    }
}

fn shown_in_order(mode: u32) -> bool {
    mode == VK_PRESENT_MODE_FIFO_KHR || mode == VK_PRESENT_MODE_FIFO_RELAXED_KHR
}

fn replace_layered_image<T>(
    uploaded: &mut Option<(u64, T, i32, i32, u32, u32)>,
    retired: &mut Vec<T>,
    next: (u64, T, i32, i32, u32, u32),
) {
    let (w, h) = (next.4, next.5);
    if let Some((_, old, _, _, old_w, old_h)) = uploaded.replace(next)
        && (old_w, old_h) != (w, h)
    {
        retired.push(old);
    }
}

/// Bracketed composes wait at all commands: the start stamp is top of pipe and may run before a colour-output wait.
fn present_accepted(result: VkResult) -> bool {
    result == VK_SUCCESS || result == VK_SUBOPTIMAL_KHR
}

impl Drop for SwapchainPresenter {
    fn drop(&mut self) {
        self.base_rate.clear();
        SURFACE_PRESENT_CAPS.store(0, Ordering::Release);
        let _ = self.ctx.graphics_queue().wait_idle(self.ctx);
        if let Some(dlssg) = self.dlssg.take() {
            dlssg.destroy();
        }
        let _retiring = super::shown::retiring();
        self.hud.destroy(self.ctx);
        self.mod_overlays.destroy(self.ctx);
        self.menu_overlay.destroy(self.ctx);
        for slot in &mut self.layered_staging {
            if let Some(buffer) = slot.take() {
                self.ctx.destroy_buffer_alloc(buffer);
            }
        }
        self.layered_uploaded = None;
        for retired in &mut self.layered_retired {
            retired.clear();
        }
        for view in self.views.drain(..) {
            unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
        }
        for sem in self.render_finished_semaphores.drain(..) {
            self.ctx.destroy_semaphore(sem);
        }
        for i in 0..FRAMES_IN_FLIGHT {
            self.ctx.destroy_semaphore(self.acquire_semaphores[i]);
            if self.in_flight_fences[i] != VK_NULL_HANDLE {
                unsafe {
                    (self.ctx.dev.destroy_fence)(
                        self.ctx.device,
                        self.in_flight_fences[i],
                        std::ptr::null(),
                    )
                };
            }
        }
        if self.command_pool != VK_NULL_HANDLE {
            unsafe {
                (self.ctx.dev.destroy_command_pool)(
                    self.ctx.device,
                    self.command_pool,
                    std::ptr::null(),
                )
            };
        }
        if let Some(framegen) = self.framegen.take() {
            framegen.destroy(self.ctx, self.swapchain);
        } else if self.swapchain != VK_NULL_HANDLE
            && let Some(destroy_sc) = self.ctx.dev.destroy_swapchain_khr
        {
            unsafe { destroy_sc(self.ctx.device, self.swapchain, std::ptr::null()) };
        }
    }
}

fn hud_after_generation(shows_over: bool, split: bool) -> bool {
    shows_over || split
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        FRAMES_IN_FLIGHT, LayeredScanOutcome, empty_layered_scan_outcome, hud_after_generation,
        layered_frame_bytes, layered_visible_generation, present_timing, replace_layered_image,
        settle_layered_scan,
    };
    use crate::pacing::schedule::{Display, Schedule};
    use crate::vk::ffi::VK_PRESENT_TIMING_INFO_PRESENT_AT_NEAREST_REFRESH_CYCLE_BIT_EXT;

    #[test]
    fn a_present_aimed_at_a_refresh_goes_out_on_it_and_never_the_refresh_before() {
        const R: u64 = 8_333_333;
        let origin = 1_000_000_000;
        // The refresh gamescope shows a present on (its WSI layer hands it the timing; src/Utils/PresentTiming.h): the
        // first whose scanout is at or after the present's time, less just under half a refresh with the nearest-refresh
        // flag. Mesa's Wayland swapchain asks a compositor the same of wp_commit_timing.
        let shown = |targeted: u64, flags: u32, screen: u64| {
            let threshold = targeted - if flags & VK_PRESENT_TIMING_INFO_PRESENT_AT_NEAREST_REFRESH_CYCLE_BIT_EXT != 0 { (R - 1) / 2 } else { 0 };
            screen + threshold.saturating_sub(screen).div_ceil(R) * R
        };
        // (case, where the screen's refreshes fall against the schedule's grid)
        let cases = [("on the grid", origin), ("0.3 ms after it", origin + 300_000), ("0.3 ms before it", origin - 300_000)];
        for (case, screen) in cases {
            let mut s = Schedule::default();
            s.set_display(Display { refresh: R, variable: false, surface: 1 });
            s.scanned_out(0, origin);
            // Ready early: authorised well before its slot, as a frame that waited for its deadline.
            let target = s.plan(origin + 10 * R + 1_000_000, 33_333_334);
            let timing = present_timing(Some(target), 0, Some);
            let slot = screen + (target.scanout - origin);
            assert_eq!(shown(timing.targetTime, timing.flags, screen), slot, "{case}");
        }
    }

    #[test]
    fn the_performance_hud_is_held_back_after_generation_on_hdr_output_too() {
        let cases = [
            ("HDR output: AMD shows over, the composer cannot split", true, false, true),
            ("SDR output split", true, true, true),
            ("no frame generation", false, false, false),
        ];
        for (case, shows_over, split, want) in cases {
            assert_eq!(hud_after_generation(shows_over, split), want, "case {case}");
        }
    }

    #[test]
    fn wayland_mailbox_requires_both_a_wayland_surface_and_mailbox_present_mode() {
        use super::{caps_have_wayland_mailbox, surface_present_caps};
        use crate::vk::ffi::{
            VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR, VK_PRESENT_MODE_MAILBOX_KHR,
        };
        let cases = [
            ("Wayland with MAILBOX", true, &[VK_PRESENT_MODE_MAILBOX_KHR, VK_PRESENT_MODE_FIFO_KHR][..], true),
            ("Wayland without MAILBOX", true, &[VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR][..], false),
            ("Wayland FIFO only", true, &[VK_PRESENT_MODE_FIFO_KHR][..], false),
            ("X11 with MAILBOX", false, &[VK_PRESENT_MODE_MAILBOX_KHR, VK_PRESENT_MODE_FIFO_KHR][..], false),
        ];
        for (case, wayland, modes, want) in cases {
            let caps = surface_present_caps(wayland, modes);
            assert_eq!(caps_have_wayland_mailbox(caps), want, "{case}");
        }
    }

    #[test]
    fn layered_scan_failures_and_hidden_publishes_retry_until_settled() {
        let cases = [
            (LayeredScanOutcome::Failed, false),
            (LayeredScanOutcome::HiddenWithoutUpload, false),
            (LayeredScanOutcome::Settled, true),
            (LayeredScanOutcome::Uploaded, true),
        ];
        for (outcome, commits) in cases {
            let mut scan_gen = 7;
            settle_layered_scan(&mut scan_gen, 11, outcome);
            assert_eq!(
                scan_gen,
                if commits { 11 } else { 7 },
                "outcome {outcome:?}"
            );
        }
        assert!(!empty_layered_scan_outcome(false).commits());
        assert!(empty_layered_scan_outcome(true).commits());
    }

    #[test]
    fn layered_overlay_requires_a_visible_frame_with_the_uploaded_generation() {
        let cases: [(&str, &[u64], u64, bool); 4] = [
            ("hidden", &[], 7, false),
            ("another generation", &[6], 7, false),
            ("uploaded generation", &[7], 7, true),
            ("one of several", &[6, 7, 8], 7, true),
        ];
        for (case, visible, uploaded, want) in cases {
            assert_eq!(
                layered_visible_generation(visible.iter().copied(), uploaded),
                want,
                "{case}"
            );
        }
    }

    #[test]
    fn layered_frame_bytes_rejects_short_long_and_overflowing_frames() {
        type FrameBytesCase = (&'static str, u32, u32, usize, Option<(u64, usize)>);
        let cases: [FrameBytesCase; 5] = [
            ("one pixel", 1, 1, 4, Some((4, 4))),
            ("short frame", 2, 2, 15, None),
            ("long frame", 2, 2, 17, None),
            ("wrapped width", 65536, 65536, 16, None),
            ("u64 overflow", u32::MAX, u32::MAX, usize::MAX, None),
        ];
        for (case, width, height, available, want) in cases {
            assert_eq!(
                layered_frame_bytes(width, height, available),
                want,
                "{case}"
            );
        }
    }

    #[test]
    fn layered_retired_images_stay_alive_until_their_retiring_slot_recycles() {
        let mut uploaded: Option<(u64, Arc<u32>, i32, i32, u32, u32)> = None;
        let mut retired: [Vec<Arc<u32>>; FRAMES_IN_FLIGHT] = Default::default();

        let img_a = Arc::new(1);
        let weak_a = Arc::downgrade(&img_a);
        replace_layered_image(&mut uploaded, &mut retired[0], (1, img_a, 0, 0, 100, 100));
        assert!(retired[0].is_empty());

        // Same-size update reuses the image without retiring it.
        let reused_a = Arc::clone(&uploaded.as_ref().unwrap().1);
        replace_layered_image(&mut uploaded, &mut retired[1], (2, reused_a, 10, 20, 100, 100));
        assert!(retired[1].is_empty());

        // Resize on slot 2 retires `img_a` into slot 2's bucket.
        let img_b = Arc::new(2);
        let weak_b = Arc::downgrade(&img_b);
        replace_layered_image(&mut uploaded, &mut retired[2], (3, img_b, 0, 0, 200, 150));
        assert_eq!(retired[2].len(), 1);
        assert!(weak_a.upgrade().is_some(), "resized image must stay alive for in-flight slots");

        // Slots 0 and 1 cycling their fences must not drop slot 2's retired image.
        retired[0].clear();
        retired[1].clear();
        assert!(weak_a.upgrade().is_some());

        // Once slot 2's fence completes and recycles, `img_a` drops while `img_b` stays live.
        retired[2].clear();
        assert!(weak_a.upgrade().is_none());
        assert!(weak_b.upgrade().is_some());
    }
}
