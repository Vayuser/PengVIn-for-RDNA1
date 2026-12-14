//! AMD Anti-Lag 2 (`VK_AMD_anti_lag`) behind the `dev.anti_lag` setting, default off: the extension is not even
//! enabled without it. RADV sleeps inside the INPUT update until its deadline (`radv_anti_lag.c`), so the call
//! runs on the title's frame thread before the frame begins. The only lock of ours held across it is the one that
//! orders origin waits (`begin`); RADV locks its own state.
//! The PRESENT update only turns RADV's pacer on (26.3.1 reads nothing else from it).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use super::context::VkContext;
use super::ffi::{
    VK_ANTI_LAG_MODE_OFF_AMD, VK_ANTI_LAG_MODE_ON_AMD, VK_ANTI_LAG_STAGE_INPUT_AMD,
    VK_ANTI_LAG_STAGE_PRESENT_AMD, VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD,
    VK_STRUCTURE_TYPE_ANTI_LAG_PRESENTATION_INFO_AMD, VkAntiLagDataAMD,
    VkAntiLagPresentationInfoAMD,
};

pub(crate) fn asked() -> bool {
    crate::settings::settings().anti_lag
}

fn ctx() -> Option<&'static VkContext> {
    if !asked() {
        return None;
    }
    let ctx = crate::d3d12x::backend::initialized()?.ctx;
    ctx.extensions.anti_lag.then_some(ctx)
}

/// Begins the title's frame with `next`, which hands out its index. With Anti-Lag on, RADV first waits here to
/// its deadline with that same index; origin waits that overlap take their index and INPUT one at a time.
pub(crate) fn begin(next: impl FnOnce() -> u64) -> u64 {
    let Some(ctx) = ctx() else { return next() };
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // `next` is the frame count's only writer, so under `ONE` it gives the index sent here.
    update(
        ctx,
        VK_ANTI_LAG_STAGE_INPUT_AMD,
        crate::frame::current() + 1,
    );
    next()
}

/// Right before `vkQueuePresentKHR` of the frame current at PresentX, with the index its INPUT carried.
pub(crate) fn present(frame: u64) {
    if let Some(ctx) = ctx() {
        update(ctx, VK_ANTI_LAG_STAGE_PRESENT_AMD, frame);
    }
}

fn update(ctx: &VkContext, stage: u32, frame: u64) {
    let Some(update) = ctx.dev.anti_lag_update_amd else {
        return;
    };
    static OFF: AtomicBool = AtomicBool::new(false);
    // AMD's frame generation presents through its own swapchain, which RADV's pacer cannot see. Once it gives
    // up, PengVIn's swapchain presents again and the next update turns Anti-Lag back on.
    let generating = super::framegen::holds_queue();
    if generating && OFF.swap(true, Ordering::Relaxed) {
        return;
    }
    let info = VkAntiLagPresentationInfoAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_PRESENTATION_INFO_AMD,
        pNext: std::ptr::null_mut(),
        stage,
        frameIndex: frame,
    };
    let data = VkAntiLagDataAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD,
        pNext: std::ptr::null(),
        mode: if generating {
            VK_ANTI_LAG_MODE_OFF_AMD
        } else {
            VK_ANTI_LAG_MODE_ON_AMD
        },
        // No cap from the driver: the frame interval in `frame.rs` stays the only one.
        maxFPS: 0,
        pPresentationInfo: if generating { std::ptr::null() } else { &info },
    };
    // SAFETY: the device is live for the process, `data` and `info` outlive the call, and RADV locks its own state.
    unsafe { update(ctx.device, &data) };
    static FIRST: AtomicBool = AtomicBool::new(false);
    if generating {
        tracing::warn!("AMD Anti-Lag 2 off: frame generation presents through AMD's swapchain");
    } else if !FIRST.swap(true, Ordering::Relaxed) {
        tracing::info!("AMD Anti-Lag 2 on (dev.anti_lag)");
    }
}
