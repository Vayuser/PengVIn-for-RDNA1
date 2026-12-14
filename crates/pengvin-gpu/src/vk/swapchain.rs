use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use super::VkError;
use super::compose::{Composer, HDR10_PQ_COLOR_SPACE, Plane};
use super::context::VkContext;
use super::ffi::*;
use super::hdr_surface::hdr10_format;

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
    surface: VkSurfaceKHR,
    owns_surface: bool,
    swapchain: VkSwapchainKHR,
    images: Vec<VkImage>,
    views: Vec<VkImageView>,
    composer: Option<Composer>,
    format: VkSurfaceFormatKHR,
    composite_alpha: VkFlags,
    extent: VkExtent2D,
    present_mode: u32,
    surface_modes: Vec<u32>,
    hdr10: bool,
    needs_recreate: bool,
    seen_resize_gen: u32,
    present_ids: Result<(), &'static str>,
    present_timing: Result<(), &'static str>,

    command_pool: VkCommandPool,
    cmd_buffers: [VkCommandBuffer; FRAMES_IN_FLIGHT],
    acquire_semaphores: [VkSemaphore; FRAMES_IN_FLIGHT],
    render_finished_semaphores: Vec<VkSemaphore>,
    in_flight_fences: [VkFence; FRAMES_IN_FLIGHT],
    frame_index: usize,
    hud: crate::hud::Hud,
    framegen: Option<super::framegen::Swapchain>,
}

// SAFETY: Synchronized externally by the presenter owner; all Vulkan device/queue calls
// acquire the queue mutex where required.
unsafe impl Send for SwapchainPresenter {}

impl SwapchainPresenter {

    pub fn from_xcb(
        ctx: &'static VkContext,
        connection: *mut c_void,
        window: u32,
        width: u32,
        height: u32,
        hdr10: bool,
    ) -> Result<Self, VkError> {
        let create_xcb = ctx.inst.create_xcb_surface_khr.ok_or_else(|| {
            VkError::Unsupported("VK_KHR_xcb_surface not enabled on VkInstance".into())
        })?;
        let ci = VkXcbSurfaceCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_XCB_SURFACE_CREATE_INFO_KHR,
            pNext: std::ptr::null(),
            flags: 0,
            connection,
            window,
        };
        let mut surface = VK_NULL_HANDLE;
        VkError::check("vkCreateXcbSurfaceKHR", unsafe {
            create_xcb(ctx.instance, &ci, std::ptr::null(), &mut surface)
        })?;
        match Self::from_surface(ctx, surface, false, width, height, hdr10) {
            Ok(mut presenter) => {
                presenter.owns_surface = true;
                Ok(presenter)
            }
            Err(e) => {
                if let Some(destroy_surface) = ctx.inst.destroy_surface_khr {
                    unsafe { destroy_surface(ctx.instance, surface, std::ptr::null()) };
                }
                Err(e)
            }
        }
    }

    pub fn from_wayland(
        ctx: &'static VkContext,
        display: *mut c_void,
        wl_surface: *mut c_void,
        width: u32,
        height: u32,
        hdr10: bool,
    ) -> Result<Self, VkError> {
        let create_wayland = ctx.inst.create_wayland_surface_khr.ok_or_else(|| {
            VkError::Unsupported("VK_KHR_wayland_surface not enabled on VkInstance".into())
        })?;
        let ci = VkWaylandSurfaceCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
            pNext: std::ptr::null(),
            flags: 0,
            display,
            surface: wl_surface,
        };
        let mut surface = VK_NULL_HANDLE;
        VkError::check("vkCreateWaylandSurfaceKHR", unsafe {
            create_wayland(ctx.instance, &ci, std::ptr::null(), &mut surface)
        })?;
        match Self::from_surface(ctx, surface, false, width, height, hdr10) {
            Ok(mut presenter) => {
                presenter.owns_surface = true;
                Ok(presenter)
            }
            Err(e) => {
                if let Some(destroy_surface) = ctx.inst.destroy_surface_khr {
                    unsafe { destroy_surface(ctx.instance, surface, std::ptr::null()) };
                }
                Err(e)
            }
        }
    }

    pub fn from_surface(
        ctx: &'static VkContext,
        surface: VkSurfaceKHR,
        owns_surface: bool,
        width: u32,
        height: u32,
        hdr10: bool,
    ) -> Result<Self, VkError> {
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
                    surface,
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
            owns_surface,
            swapchain: VK_NULL_HANDLE,
            images: Vec::new(),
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
            hdr10,
            needs_recreate: false,
            seen_resize_gen: LIVE_RESIZE_GEN.load(Ordering::Acquire),
            present_ids: Err("no swapchain yet"),
            present_timing: Err("no swapchain yet"),
            command_pool,
            cmd_buffers,
            acquire_semaphores,
            render_finished_semaphores: Vec::new(),
            in_flight_fences,
            frame_index: 0,
            hud: crate::hud::Hud::new(FRAMES_IN_FLIGHT),
            framegen: None,
        };
        presenter.recreate_swapchain()?;
        Ok(presenter)
    }

    pub fn present_mode(&self) -> &'static str {
        present_mode_name(self.present_mode)
    }

    pub fn surface_modes(&self) -> Vec<&'static str> {
        self.surface_modes.iter().map(|&m| present_mode_name(m)).collect()
    }

    fn timing_surface(&self) -> Result<(), &'static str> {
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
            surface: self.surface,
        };
        // SAFETY: plain data, every field written by the driver or zero.
        let mut caps = VkSurfaceCapabilities2KHR {
            sType: VK_STRUCTURE_TYPE_SURFACE_CAPABILITIES_2_KHR,
            pNext: (&raw mut timing).cast(),
            surfaceCapabilities: unsafe { std::mem::zeroed() },
        };
        let res = unsafe { get_caps2(self.ctx.physical_device, &info, &mut caps) };
        timing_from_surface(res, timing.presentTimingSupported != 0, timing.presentStageQueries)
    }

    fn timing_queue(&self, swapchain: VkSwapchainKHR) -> Result<(), &'static str> {
        let set = self.ctx.dev.set_swapchain_present_timing_queue_size_ext.ok_or("the device lacks VK_EXT_present_timing")?;
        match unsafe { set(self.ctx.device, swapchain, super::shown::TIMING_QUEUE) } {
            VK_SUCCESS => Ok(()),
            _ => Err("vkSetSwapchainPresentTimingQueueSizeEXT failed"),
        }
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

    fn recreate_swapchain(&mut self) -> Result<bool, VkError> {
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
            get_caps(self.ctx.physical_device, self.surface, &mut caps)
        })?;
        if caps.currentExtent.width == 0 || caps.currentExtent.height == 0 {
            self.needs_recreate = true;
            return Ok(false);
        }
        let _ = self.ctx.graphics_queue().wait_idle(self.ctx);

        let formats = surface_formats(self.ctx, self.surface)?;
        let chosen_format = if self.hdr10 {
            // AMD's frame generation swapchain takes A2B10G10R10 alone (`framegen`): it is preferred then.
            let for_framegen = super::framegen::holds_queue()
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
                self.surface,
                &mut mode_count,
                std::ptr::null_mut(),
            )
        })?;
        let mut modes = vec![0u32; mode_count as usize];
        if mode_count > 0 {
            VkError::check("vkGetPhysicalDeviceSurfacePresentModesKHR", unsafe {
                get_modes(
                    self.ctx.physical_device,
                    self.surface,
                    &mut mode_count,
                    modes.as_mut_ptr(),
                )
            })?;
        }
        let present_mode = present_mode_for(&modes, synced_present());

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

        let mut image_count = (caps.minImageCount + 1).max(FRAMES_IN_FLIGHT as u32);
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
            Some(if self.hdr10 {
                Composer::new_hdr10(self.ctx, chosen_format.format)?
            } else {
                Composer::new(self.ctx, chosen_format.format)?
            })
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
            surface: self.surface,
            minImageCount: image_count,
            imageFormat: chosen_format.format,
            imageColorSpace: chosen_format.colorSpace,
            imageExtent: extent,
            imageArrayLayers: 1,
            imageUsage: VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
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
        if format_changed && let Some(framegen) = self.framegen.take() {
            framegen.destroy(self.ctx, old_swapchain);
            old_swapchain = VK_NULL_HANDLE;
            new_swapchain = VK_NULL_HANDLE;
            ci.oldSwapchain = VK_NULL_HANDLE;
        }
        // AMD's swapchain is remade in place; on failure it is destroyed and our own is made, so the surface always has one.
        let remade = self.framegen.as_mut().map(|framegen| framegen.recreate(self.ctx, &ci, &mut new_swapchain));
        if let Some(res) = remade.filter(|&res| res != VK_SUCCESS) {
            if let Some(framegen) = self.framegen.take() {
                framegen.destroy(self.ctx, old_swapchain);
            }
            super::framegen::give_up(&format!("AMD's swapchain could not be made again (VkResult {res})"));
            old_swapchain = VK_NULL_HANDLE;
            new_swapchain = VK_NULL_HANDLE;
            ci.oldSwapchain = VK_NULL_HANDLE;
        }
        let created = match &mut self.framegen {
            Some(_) => VK_SUCCESS,
            None => {
                let framegen = (old_swapchain == VK_NULL_HANDLE && super::framegen::holds_queue())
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
        );
        self.present_timing = match (self.framegen.is_some(), timing_surface) {
            (true, _) => Err("AMD's frame generation swapchain presents"),
            (false, Err(why)) => Err(why),
            (false, Ok(())) => self.timing_queue(new_swapchain),
        };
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
        if !self.hdr10 {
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
        super::shown::presented(Err("nothing was presented"));
        if planes.is_empty() {
            return Ok(false);
        }
        let hdr10 = planes
            .iter()
            .any(|plane| plane.color_space == HDR10_PQ_COLOR_SPACE);
        if hdr10 != self.hdr10 {
            self.hdr10 = hdr10;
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

        VkError::check("vkWaitForFences(present)", unsafe {
            (self.ctx.dev.wait_for_fences)(self.ctx.device, 1, &fence, VK_TRUE, u64::MAX)
        })?;

        let acquire_fn = match &self.framegen {
            Some(framegen) => framegen.acquire(),
            None => self.ctx.dev.acquire_next_image_khr.unwrap(),
        };
        let mut image_index = 0u32;
        let acq_res = unsafe {
            acquire_fn(
                self.ctx.device,
                self.swapchain,
                u64::MAX,
                acquire_sem,
                VK_NULL_HANDLE,
                &mut image_index,
            )
        };
        if acq_res == VK_ERROR_OUT_OF_DATE_KHR {
            if !self.recreate_swapchain()? {
                return Ok(false);
            }
            hdr_composition = prepare(self)?;
            let retry = unsafe {
                acquire_fn(
                    self.ctx.device,
                    self.swapchain,
                    u64::MAX,
                    acquire_sem,
                    VK_NULL_HANDLE,
                    &mut image_index,
                )
            };
            if retry != VK_SUCCESS && retry != VK_SUBOPTIMAL_KHR {
                return Err(VkError::Vulkan("vkAcquireNextImageKHR(retry)", retry));
            }
        } else if acq_res != VK_SUCCESS && acq_res != VK_SUBOPTIMAL_KHR {
            return Err(VkError::Vulkan("vkAcquireNextImageKHR", acq_res));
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

        let image = image_index as usize;
        let sdr_output = self.format.colorSpace == VK_COLOR_SPACE_SRGB_NONLINEAR_KHR;
        let over = match (&self.framegen, &self.composer, &hdr_composition) {
            (Some(framegen), Some(composer), None) if framegen.shows_over() => composer.split(planes, self.extent, sdr_output),
            _ => None,
        };
        let mut hud = None;
        if let Some(composer) = &self.composer {
            if let Some(composition) = &hdr_composition {
                composer.record_prepared_hdr10(
                    cmd,
                    composition,
                    self.images[image],
                    self.views[image],
                    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                );
            } else if over.is_some() {
                composer.record_scene(
                    cmd,
                    planes,
                    self.images[image],
                    self.views[image],
                    self.extent,
                    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                );
            } else {
                composer.record(
                    cmd,
                    planes,
                    self.images[image],
                    self.views[image],
                    self.extent,
                    VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
                    sdr_output,
                );
            }
            let picture = crate::hud::Picture {
                image: self.images[image],
                extent: self.extent,
                title: planes
                    .iter()
                    .map(|p| (p.image.desc.width, p.image.desc.height))
                    .max_by_key(|&(w, h)| u64::from(w) * u64::from(h))
                    .unwrap_or_default(),
                format: self.format.format,
                pq: self.hdr10,
                shown: self.framegen.is_some().then(pengvin_win32::vk_thunk::dll_presents),
            };
            if self.framegen.as_ref().is_some_and(|f| f.shows_over()) {
                hud = self.hud.record_held(self.ctx, cmd, slot, &picture);
            } else {
                self.hud.record(self.ctx, cmd, slot, &picture);
            }
        }

        crate::vk::probe::ending(cmd);
        VkError::check("vkEndCommandBuffer(present)", unsafe {
            (self.ctx.dev.end_command_buffer)(cmd)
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
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: 1,
            pWaitSemaphoreInfos: &wait_info,
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_info,
            signalSemaphoreInfoCount: 1,
            pSignalSemaphoreInfos: &signal_info,
        };
        self.ctx.graphics_queue().submit2(self.ctx, &[submit], fence)?;

        let present_fn = match &mut self.framegen {
            Some(framegen) => {
                framegen.configure(self.swapchain);
                framegen.present()
            }
            None => self.ctx.dev.queue_present_khr.unwrap(),
        };
        let present_id = self.present_ids.is_ok().then(super::shown::next_id);
        let timing_asked = present_id.is_some() && self.present_timing.is_ok() && super::shown::may_time(self.swapchain);
        let timing = VkPresentTimingInfoEXT {
            sType: VK_STRUCTURE_TYPE_PRESENT_TIMING_INFO_EXT,
            pNext: std::ptr::null(),
            flags: 0,
            targetTime: 0,
            timeDomainId: 0,
            presentStageQueries: VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT,
            targetTimeDomainPresentStage: 0,
        };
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
        let pres_res = if self.framegen.is_some() {
            // AMD's present submits to the graphics queue through `framegen`'s submit, which takes the lock.
            let q = *self.ctx.graphics_queue().lock();
            let shown = super::framegen::Shown { composer: self.composer.as_ref(), over, hud };
            super::framegen::presenting(&shown, || unsafe { present_fn(q, &present_info) })
        } else {
            let q = self.ctx.graphics_queue().lock();
            unsafe { present_fn(*q, &present_info) }
        };
        pengvin_probe::emit!(Present {
            id: present_id.unwrap_or(0),
            frame: crate::frame::current(),
            step: pengvin_probe::facts::PresentStep::Handed,
            at: 0,
        });
        match pres_res {
            VK_SUCCESS => {}
            VK_SUBOPTIMAL_KHR | VK_ERROR_OUT_OF_DATE_KHR => {
                self.needs_recreate = true;
            }
            other => return Err(VkError::Vulkan("vkQueuePresentKHR", other)),
        }

        let timed = match present_id {
            Some(id) if timing_asked => super::shown::time_asked(self.swapchain, id, pres_res),
            _ => false,
        };
        if let Some(id) = present_id.filter(|_| present_accepted(pres_res)) {
            super::shown::queued(self.ctx, self.swapchain, id, timed);
        }
        super::shown::presented(match (present_id, self.present_ids) {
            (_, Err(why)) => Err(why),
            (Some(_), _) if !present_accepted(pres_res) => Err("vkQueuePresentKHR did not accept the present"),
            (Some(_), _) if !shown_in_order(self.present_mode) => {
                Err("the present mode is not FIFO: a present replaced before a vblank is never shown, and its wait ends with a later one")
            }
            (Some(id), Ok(())) => Ok(id),
            (None, Ok(())) => Err("nothing was presented"),
        });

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
        if self.owns_surface
            && self.surface != VK_NULL_HANDLE
            && let Some(destroy_surface) = self.ctx.inst.destroy_surface_khr
        {
            unsafe { destroy_surface(self.ctx.instance, self.surface, std::ptr::null()) };
        }
    }
}
