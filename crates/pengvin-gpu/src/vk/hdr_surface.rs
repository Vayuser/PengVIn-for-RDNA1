
use std::sync::OnceLock;

use super::swapchain::surface_formats;
use super::{VkContext, VkError, ffi::*};

pub(crate) fn hdr10_format(formats: &[VkSurfaceFormatKHR]) -> Option<VkSurfaceFormatKHR> {
    formats.iter().copied().find(|f| {
        matches!(
            f.format,
            VK_FORMAT_A2R10G10B10_UNORM_PACK32 | VK_FORMAT_A2B10G10R10_UNORM_PACK32
        ) && f.colorSpace == VK_COLOR_SPACE_HDR10_ST2084_EXT
    })
}

pub fn hdr10_offer(
    colorspace_ext: bool,
    swapchain_ext: bool,
    formats: &[VkSurfaceFormatKHR],
) -> Result<VkSurfaceFormatKHR, &'static str> {
    if !colorspace_ext {
        return Err("VK_EXT_swapchain_colorspace was not enabled");
    }
    if !swapchain_ext {
        return Err("VK_KHR_swapchain is missing");
    }
    hdr10_format(formats).ok_or("the surface offers no packed 10-bit HDR10 format")
}

pub fn probe_hdr10_surface() -> bool {
    if !crate::settings::settings().hdr.on {
        return false;
    }
    static OFFERED: OnceLock<bool> = OnceLock::new();
    *OFFERED.get_or_init(|| {
        let formats = VkContext::global()
            .map_err(|e| e.to_string())
            .and_then(|ctx| Ok((ctx, probe_surface_formats(ctx)?)));
        let (ctx, formats) = match formats {
            Ok(found) => found,
            Err(reason) => {
                tracing::info!(%reason, "HDR10 probe: refused");
                return false;
            }
        };
        let offered = pairs(&formats);
        match hdr10_offer(ctx.hdr10_colorspace, ctx.extensions.swapchain, &formats) {
            Ok(f) => {
                tracing::info!(
                    %offered,
                    format = f.format,
                    color_space = f.colorSpace,
                    "HDR10 probe: the display offers HDR10"
                );
                true
            }
            Err(reason) => {
                tracing::info!(%offered, reason, "HDR10 probe: refused");
                false
            }
        }
    })
}

fn probe_surface_formats(ctx: &VkContext) -> Result<Vec<VkSurfaceFormatKHR>, String> {
    let create = ctx
        .inst
        .create_wayland_surface_khr
        .ok_or("VK_KHR_wayland_surface was not enabled")?;
    let destroy = ctx
        .inst
        .destroy_surface_khr
        .ok_or("vkDestroySurfaceKHR is missing")?;
    pengvin_win32::window::with_probe_surface(|window| {
        let (display, wl_surface) = match window {
            pengvin_win32::window::NativeWindow::Wayland { display, surface } => (display, surface),
            _ => return Err("no Wayland probe surface".to_string()),
        };
        let ci = VkWaylandSurfaceCreateInfoKHR {
            sType: VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
            pNext: std::ptr::null(),
            flags: 0,
            display,
            surface: wl_surface,
        };
        let mut surface = VK_NULL_HANDLE;
        VkError::check("vkCreateWaylandSurfaceKHR(HDR probe)", unsafe {
            create(ctx.instance, &ci, std::ptr::null(), &mut surface)
        })
        .map_err(|e| e.to_string())?;
        let formats = presentable(ctx, surface).and_then(|()| surface_formats(ctx, surface));
        unsafe { destroy(ctx.instance, surface, std::ptr::null()) };
        formats.map_err(|e| e.to_string())
    })
    .ok_or("no Wayland display (X11 offers no HDR10)")?
}

fn presentable(ctx: &VkContext, surface: VkSurfaceKHR) -> Result<(), VkError> {
    let Some(get_support) = ctx.inst.get_physical_device_surface_support_khr else {
        return Ok(());
    };
    let mut supported = VK_FALSE;
    VkError::check("vkGetPhysicalDeviceSurfaceSupportKHR(HDR probe)", unsafe {
        get_support(
            ctx.physical_device,
            ctx.graphics_queue().family(),
            surface,
            &mut supported,
        )
    })?;
    if supported == VK_FALSE {
        return Err(VkError::Unsupported(
            "the graphics queue family cannot present to the probe surface".into(),
        ));
    }
    Ok(())
}

fn pairs(formats: &[VkSurfaceFormatKHR]) -> String {
    formats
        .iter()
        .map(|f| format!("({}, {})", f.format, f.colorSpace))
        .collect::<Vec<_>>()
        .join(" ")
}
