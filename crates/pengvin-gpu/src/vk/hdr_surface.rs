
use std::sync::OnceLock;

use super::swapchain::{Surface, surface_formats};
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

fn probe_surface_formats(ctx: &'static VkContext) -> Result<Vec<VkSurfaceFormatKHR>, String> {
    // Under gamescope (Steam's launch) the window is an X11 one, and its WSI layer offers HDR10 to those too.
    pengvin_win32::window::with_probe_surface(|window| {
        let surface = Surface::new(ctx, window)?;
        presentable(ctx, surface.handle)?;
        surface_formats(ctx, surface.handle)
    })
    .ok_or("no display to make a probe surface on")?
    .map_err(|e| e.to_string())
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
