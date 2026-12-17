use std::sync::{Arc, OnceLock};

use crate::frame::{CompositionClock, CompositionQuery, CompositionTiming, HudPresent, PresentAttempt};
use crate::pacing::Target;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use super::VkError;
use super::compose::{Composer, Output, PerfHud, Plane};
use super::context::VkContext;
use super::ffi::*;
use super::hdr_surface::hdr10_format;
use pengvin_win32::window::NativeWindow;

const FRAMES_IN_FLIGHT: usize = 3;

/// Live VSync override (`0` = default / follow `display.vsync`, `1` = off / mailbox or immediate, `2` = on / FIFO).
static LIVE_VSYNC: AtomicU8 = AtomicU8::new(0);
static LIVE_RESIZE_GEN: AtomicU32 = AtomicU32::new(0);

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
}

impl Surface {
    pub(crate) fn new(ctx: &'static VkContext, window: NativeWindow) -> Result<Self, VkError> {
        if ctx.inst.destroy_surface_khr.is_none() {
            return Err(VkError::Unsupported("vkDestroySurfaceKHR is missing".into()));
        }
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
        Ok(Self { ctx, handle })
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
    framegen: Option<super::framegen::Swapchain>,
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
            framegen: None,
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

    fn timing_queue(&self, swapchain: VkSwapchainKHR) -> Result<(), &'static str> {
        let set = self.ctx.dev.set_swapchain_present_timing_queue_size_ext.ok_or("the device lacks VK_EXT_present_timing")?;
        match unsafe { set(self.ctx.device, swapchain, super::shown::TIMING_QUEUE) } {
            VK_SUCCESS => Ok(()),
            _ => Err("vkSetSwapchainPresentTimingQueueSizeEXT failed"),
        }
    }

    /// The id of the time domain presents ask for their records on: one the swapchain offers, read beside
    /// `CLOCK_MONOTONIC` ([`super::shown::offered`]).
    fn time_domain(&self, swapchain: VkSwapchainKHR) -> Result<u64, &'static str> {
        let get = self.ctx.dev.get_swapchain_time_domain_properties_ext.ok_or("the device lacks VK_EXT_present_timing")?;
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
        let res = unsafe { get(self.ctx.device, swapchain, &mut props, std::ptr::null_mut()) };
        if res != VK_SUCCESS && res != VK_INCOMPLETE {
            return Err("vkGetSwapchainTimeDomainPropertiesEXT failed");
        }
        let n = (props.timeDomainCount as usize).min(domains.len());
        let offered = domains[..n].iter().copied().zip(ids[..n].iter().copied()).collect();
        super::shown::offered(self.ctx, swapchain, offered).ok_or("the swapchain offers no time domain read beside CLOCK_MONOTONIC")
    }

    pub fn extent(&self) -> VkExtent2D {
        self.extent
    }

    pub fn format(&self) -> VkSurfaceFormatKHR {
        self.format
    }

    pub(crate) fn is_opaque(&self) -> bool {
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
        let remade = self.framegen.as_mut().map(|framegen| framegen.recreate(self.ctx, &ci, &mut new_swapchain));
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
                    .then(|| super::framegen::Swapchain::create(self.ctx, &ci, &mut new_swapchain))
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
            (false, Ok(_)) => self.timing_queue(new_swapchain).and_then(|()| self.time_domain(new_swapchain)),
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
        let (max_content, max_average) = settings.content_light_levels();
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
            minLuminance: super::hdr_settings::MIN_LUMINANCE_NITS,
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
                paper_white_nits = settings.paper_white,
                ui_white_nits = settings.ui_white,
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
        self.present_sampled(planes, Output::for_planes(planes), title_frame, &mut None)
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

    pub(crate) fn present_sampled(
        &mut self,
        planes: &[Plane],
        output: Output,
        title_frame: u64,
        attempt: &mut Option<PresentAttempt>,
    ) -> Result<bool, VkError> {
        if planes.is_empty() {
            return Ok(false);
        }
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
            if let Some(generator) = self.dlssg.take() {
                generator.destroy();
            }
            self.dlssg = super::dlssg::Generator::new(self.ctx, FRAMES_IN_FLIGHT);
            self.needs_recreate = true;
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

        let layer = crate::hud::BenchmarkLayer::for_present();
        let allow_dlssg = self.framegen.is_none() && matches!(layer, crate::hud::BenchmarkLayer::None);
        let mut generation = None;
        if let Some(dlssg) = self.dlssg.as_mut().filter(|_| allow_dlssg) {
            if dlssg.reserve(self.acquirable) {
                self.needs_recreate = true;
            }
            if self.composer.is_some() {
                generation = dlssg.begin(slot, title_frame, self.extent, self.format.format);
            }
        }

        let acquire_fn = match &self.framegen {
            Some(framegen) => framegen.acquire(),
            None => self.ctx.dev.acquire_next_image_khr.unwrap(),
        };
        let mut image_index = 0u32;
        let acquire = crate::light::start();
        let acq_res = {
            let _presenting = super::shown::presenting();
            unsafe {
                acquire_fn(
                    self.ctx.device,
                    self.swapchain,
                    u64::MAX,
                    acquire_sem,
                    VK_NULL_HANDLE,
                    &mut image_index,
                )
            }
        };
        if acq_res == VK_ERROR_OUT_OF_DATE_KHR {
            // Made for the old swapchain's size.
            generation = None;
            if !self.recreate_swapchain()? {
                return Ok(false);
            }
            hdr_composition = prepare(self)?;
            let retry = {
                let _presenting = super::shown::presenting();
                unsafe {
                    acquire_fn(
                        self.ctx.device,
                        self.swapchain,
                        u64::MAX,
                        acquire_sem,
                        VK_NULL_HANDLE,
                        &mut image_index,
                    )
                }
            };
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
                let res = {
                    let _presenting = super::shown::presenting();
                    unsafe { acquire_fn(self.ctx.device, self.swapchain, u64::MAX, dlssg.acquire_semaphore(slot, k), VK_NULL_HANDLE, &mut index) }
                };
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
        crate::vk::probe::began(cmd, 0);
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
        let amd_over = self.framegen.as_ref().is_some_and(|fg| fg.shows_over());
        let over = self.composer.as_ref().filter(|_| amd_over || generation.is_some()).and_then(|composer| {
            let mut over = composer.split(planes, self.extent, sdr_output)?;
            composer.cache_layer(&mut over, self.extent, amd_over)?;
            if planes.len() > 1 {
                static FIRST: std::sync::Once = std::sync::Once::new();
                FIRST.call_once(|| tracing::info!(hdr10, amd_over, planes = planes.len(),
                    "frame generation: interpolating the scene without the title's UI"));
            }
            Some(over)
        });
        let mut curtain = false;
        let mut hud = HudPresent::default();
        let mut hud_query = false;
        let mut shown_hud = None;
        let mut recorded = None;
        let mut dlssg_timing = None;
        if let Some(composer) = &self.composer {
            let started = attempt.is_some().then(std::time::Instant::now);
            let level = pengvin_core::hud::level();
            if generation.is_some() && (crate::hud::enabled(level) || crate::light::capturing()) {
                dlssg_timing = self.present_timing.ok();
            }
            let picture = crate::hud::Picture {
                image: self.images[image],
                extent: self.extent,
                title: (planes[0].image.desc.width, planes[0].image.desc.height),
                format: self.format.format,
                pq: hdr10,
                shown: if self.framegen.is_some() {
                    Some(pengvin_win32::vk_thunk::dll_presents())
                } else if dlssg_timing.is_some() {
                    self.dlssg.as_mut().and_then(|g| g.displayed(self.swapchain))
                } else {
                    None
                },
            };
            let plane = if self.framegen.is_none() {
                let plane = self.hud.prepare(self.ctx, cmd, slot, &picture, &layer, level);
                hud.cpu_ns = started.map(|start| start.elapsed().as_nanos() as u64);
                hud.no_plane = !crate::hud::enabled(level);
                plane.map(|plane| PerfHud { plane, query: query.as_ref().map(|query| query.pool) })
            } else {
                None
            };
            let drawn = if let Some(over) = &over {
                composer.record_scene(cmd, planes, picture.image, self.views[image], picture.extent, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR);
                composer.record_layer(cmd, self.extent, over, plane)
            } else if let Some(plane) = plane {
                composer.record_with_perf_hud(
                    cmd, planes, picture.image, self.views[image], picture.extent,
                    sdr_output, hdr_composition.as_ref(), plane,
                )
            } else {
                if let Some(composition) = &hdr_composition {
                    composer.record_prepared_hdr10(
                        cmd, composition, picture.image, self.views[image], VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                    );
                } else {
                    composer.record(
                        cmd, planes, picture.image, self.views[image], picture.extent, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, sdr_output,
                    );
                }
                None
            };
            if let Some(draw) = drawn {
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
            if let (Some(generation), Some(dlssg)) = (generation.take(), self.dlssg.as_mut()) {
                let targets: Vec<_> = generated_images.iter().map(|&i| self.images[i as usize]).collect();
                let (ready, values) = (generation.ready, generation.values);
                let combine = over.as_ref().map(|over| |k: usize, source| {
                    let i = generated_images.get(k).copied().unwrap_or(image_index) as usize;
                    composer.combine_layer(
                        cmd, (source, VK_IMAGE_LAYOUT_GENERAL),
                        (self.images[i], self.views[i], VK_IMAGE_LAYOUT_PRESENT_SRC_KHR), self.extent, over,
                    );
                });
                let made = dlssg.record(cmd, slot, generation, picture.image, &targets,
                    combine.as_ref().map(|draw| draw as &dyn Fn(usize, VkImageView)));
                recorded = Some((ready, values, made));
            }
        }

        if let Some(query) = &query {
            unsafe {
                (self.ctx.dev.cmd_write_timestamp2)(cmd, VK_PIPELINE_STAGE_2_BOTTOM_OF_PIPE_BIT, query.pool, 1);
            }
        }
        crate::vk::probe::ending(cmd);
        VkError::check("vkEndCommandBuffer(present)", unsafe {
            (self.ctx.dev.end_command_buffer)(cmd)
        }).inspect_err(|_| self.hud.invalidate_upload())?;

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
        if let (Some(((producer, value), _, _)), Some(dlssg)) = (recorded, &self.dlssg) {
            let info = |semaphore, value| VkSemaphoreSubmitInfo {
                sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                pNext: std::ptr::null(),
                semaphore,
                value,
                stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                deviceIndex: 0,
            };
            waits.reserve_exact(generated_images.len() + 2);
            signals.reserve_exact(generated_images.len() + 1);
            waits.push(info(acquire_sem, 0));
            waits.push(info(producer, value));
            signals.push(info(render_done_sem, 0));
            for (k, &index) in generated_images.iter().enumerate() {
                let done = self.render_finished_semaphores[index as usize];
                generated.push((index, done));
                waits.push(info(dlssg.acquire_semaphore(slot, k), 0));
                signals.push(info(done, 0));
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
                && self.composition_clock.get().is_some_and(Option::is_some) => CompositionTiming::Lost,
            None => CompositionTiming::Unavailable,
        };
        self.ctx.graphics_queue().submit2(self.ctx, &[submit], fence)
            .inspect_err(|_| self.hud.invalidate_upload())?;

        if !benchmark && let CompositionTiming::Pending { query, .. } = &composition {
            crate::light::query(crate::light::Stage::Composition, Arc::clone(query));
        }
        if recorded.is_some() {
            let wait = crate::light::start();
            self.ctx.wait_fence(fence)?;
            crate::light::Counter::Fence.since(wait);
        } else if let Some(dlssg) = &self.dlssg {
            self.needs_recreate |= dlssg.flush();
        }

        let present_id = self.present_ids.is_ok().then(super::shown::next_id);
        let timing_asked = present_id.is_some() && self.present_timing.is_ok() && super::shown::may_time(self.swapchain);
        let aimed = plan.map(|p| p.target).filter(|t| self.present_at && t.not_before != 0 && shown_in_order(self.present_mode));
        let domain = self.present_timing.unwrap_or_default();
        let timing = present_timing(aimed, domain, |t| super::shown::to_domain(self.ctx, self.swapchain, self.present_timing.ok()?, t));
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
            pNext: id_info.as_ref().map_or(std::ptr::null(), |info| (info as *const VkPresentIdKHR).cast()),
            waitSemaphoreCount: 1,
            pWaitSemaphores: &render_done_sem,
            swapchainCount: 1,
            pSwapchains: &self.swapchain,
            pImageIndices: &image_index,
            pResults: std::ptr::null_mut(),
        };
        super::anti_lag::present(title_frame);
        let guard = recorded.is_none().then(super::shown::presenting);
        // No first pixel of this present goes out before its call begins: the lower bound of when it went out.
        let handed = std::time::Instant::now();
        let direct = recorded.is_none() && self.framegen.is_none();
        let pres_res = if let (Some((_, values, made)), Some(dlssg)) = (recorded, self.dlssg.as_mut()) {
            let result = dlssg.present(self.swapchain, &generated, made, (image_index, render_done_sem), dlssg_timing);
            dlssg.recorded(title_frame, present_accepted(result).then_some((values, made + 1)));
            result
        } else if self.framegen.is_some() {
            // AMD's present submits to the graphics queue through `framegen`'s submit, which takes the lock.
            let q = *self.ctx.graphics_queue().lock();
            let shown = super::framegen::Shown { composer: self.composer.as_ref(), over, hud: shown_hud };
            super::framegen::presenting(&shown, || unsafe { present_fn(q, &present_info) })
        } else {
            if let Some(dlssg) = self.dlssg.as_mut() {
                dlssg.recorded(title_frame, None);
            }
            let q = self.ctx.graphics_queue().lock();
            unsafe { present_fn(*q, &present_info) }
        };
        if present_accepted(pres_res) {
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

/// Bracketed composes wait at all commands: the start stamp is top of pipe and may run before a colour-output wait.
fn present_accepted(result: VkResult) -> bool {
    result == VK_SUCCESS || result == VK_SUBOPTIMAL_KHR
}

impl Drop for SwapchainPresenter {
    fn drop(&mut self) {
        let _ = self.ctx.graphics_queue().wait_idle(self.ctx);
        if let Some(dlssg) = self.dlssg.take() {
            dlssg.destroy();
        }
        let _retiring = super::shown::retiring();
        self.hud.destroy(self.ctx);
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
    use super::hud_after_generation;
    use super::present_timing;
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
}
