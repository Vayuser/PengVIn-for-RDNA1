//! AMD Anti-Lag 2 (`VK_AMD_anti_lag`), chosen by `display.frame_start = "anti_lag"`. The extension is enabled whenever
//! the card offers it, so the menu switches Anti-Lag 2 on and off while the title runs.

use std::sync::atomic::{AtomicBool, Ordering};

use super::context::VkContext;
use super::ffi::{
    VK_ANTI_LAG_MODE_OFF_AMD, VK_ANTI_LAG_MODE_ON_AMD, VK_ANTI_LAG_STAGE_INPUT_AMD,
    VK_ANTI_LAG_STAGE_PRESENT_AMD, VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD,
    VK_STRUCTURE_TYPE_ANTI_LAG_PRESENTATION_INFO_AMD, VkAntiLagDataAMD,
    VkAntiLagPresentationInfoAMD,
};

/// Whether the card offers Anti-Lag 2 (`VK_AMD_anti_lag`): enabled then, chosen or not.
pub(crate) fn offered() -> bool {
    device().is_some()
}

fn device() -> Option<&'static VkContext> {
    let ctx = crate::d3d12x::backend::initialized()?.ctx;
    (ctx.extensions.anti_lag && ctx.dev.anti_lag_update_amd.is_some()).then_some(ctx)
}

/// The device, while Anti-Lag 2 holds the title's frame beginnings.
fn ctx() -> Option<&'static VkContext> {
    (crate::pacing::frame_start_running() == crate::settings::FrameStart::AntiLag)
        .then(device)
        .flatten()
}

/// Whether PengVIn's title-frame GPU pacer is currently active (fast atomic check for submit paths).
#[inline]
pub(crate) fn pacer_active() -> bool {
    super::frame_pacer::is_active()
}

/// Whether RADV's native pacer was last turned on by an update of ours.
static RADV_PACING: AtomicBool = AtomicBool::new(false);

fn turn_off_radv(ctx: &VkContext, reason: &'static str) {
    if !RADV_PACING.swap(false, Ordering::AcqRel) {
        return;
    }
    let Some(update) = ctx.dev.anti_lag_update_amd else {
        return;
    };
    let data = VkAntiLagDataAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD,
        pNext: std::ptr::null(),
        mode: VK_ANTI_LAG_MODE_OFF_AMD,
        maxFPS: 0,
        pPresentationInfo: std::ptr::null(),
    };
    // SAFETY: the device is live for the process, `data` outlives the call, and RADV locks its own state.
    unsafe { update(ctx.device, &data) };
    tracing::info!("{reason}");
}

/// The title's frames no longer begin by Anti-Lag 2: both RADV's pacer and the title-frame GPU pacer are turned off.
pub(crate) fn leave() {
    super::frame_pacer::disable();
    if let Some(ctx) = device() {
        turn_off_radv(ctx, "AMD Anti-Lag 2 off (display.frame_start)");
    }
}

fn generating() -> bool {
    super::framegen::holds_queue() || super::dlssg::generating()
}

/// The title's frame `frame` is about to begin: waits here to the Anti-Lag 2 deadline.
/// Returns `true` if paced by Anti-Lag 2 (RADV native or title-frame GPU pacer), `false` if unavailable
/// so the caller can fall back to `PresentTimed`.
pub(crate) fn input(frame: u64) -> bool {
    let Some(ctx) = ctx() else {
        return false;
    };
    if generating() {
        turn_off_radv(
            ctx,
            "AMD Anti-Lag 2: handing off from RADV pacer to title-frame GPU pacer (frame generation active)",
        );
        return super::frame_pacer::input(ctx, crate::pacing::policy().interval());
    }
    super::frame_pacer::disable();
    update_radv(ctx, VK_ANTI_LAG_STAGE_INPUT_AMD, frame);
    true
}

/// Right before `vkQueuePresentKHR` of the frame current at PresentX, with the index its INPUT carried.
pub(crate) fn present(frame: u64) {
    let Some(ctx) = ctx() else {
        return;
    };
    if generating() {
        turn_off_radv(
            ctx,
            "AMD Anti-Lag 2: handing off from RADV pacer to title-frame GPU pacer (frame generation active)",
        );
        return;
    }
    super::frame_pacer::disable();
    update_radv(ctx, VK_ANTI_LAG_STAGE_PRESENT_AMD, frame);
}

/// Right after the title frame's presentation (including FSR FG / DLSS-G graphics submits) has been submitted.
pub(crate) fn present_done() {
    if !super::frame_pacer::is_active() {
        return;
    }
    if let Some(ctx) = ctx() {
        super::frame_pacer::end_frame(ctx);
    }
}

fn update_radv(ctx: &VkContext, stage: u32, frame: u64) {
    let Some(update) = ctx.dev.anti_lag_update_amd else {
        return;
    };
    let info = VkAntiLagPresentationInfoAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_PRESENTATION_INFO_AMD,
        pNext: std::ptr::null_mut(),
        stage,
        frameIndex: frame,
    };
    let data = VkAntiLagDataAMD {
        sType: VK_STRUCTURE_TYPE_ANTI_LAG_DATA_AMD,
        pNext: std::ptr::null(),
        mode: VK_ANTI_LAG_MODE_ON_AMD,
        maxFPS: max_fps(crate::pacing::policy().interval()),
        pPresentationInfo: &info,
    };
    // SAFETY: the device is live for the process, `data` and `info` outlive the call, and RADV locks its own state.
    unsafe { update(ctx.device, &data) };
    if !RADV_PACING.swap(true, Ordering::AcqRel) {
        tracing::info!("AMD Anti-Lag 2 on (display.frame_start)");
    }
}

/// Anti-Lag 2's cap for a frame interval of `interval` nanoseconds: its rate to the nearest whole frame a second, 0
/// (no cap) for none.
fn max_fps(interval: u64) -> u32 {
    if interval == 0 {
        return 0;
    }
    ((2_000_000_000 + interval) / (2 * interval)).clamp(1, u64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::max_fps;

    #[test]
    fn the_cap_is_the_frame_interval_s_rate_to_the_nearest_whole_frame_a_second() {
        // (case, interval in nanoseconds, maxFPS)
        let cases = [
            (
                "the title's 30 Hz, rounded up to 33,333,334 ns",
                33_333_334,
                30,
            ),
            ("a 33.333 ms setting", 33_333_000, 30),
            ("40 a second", 25_000_000, 40),
            ("7 ms, 142.9 a second", 7_000_000, 143),
            ("no interval: no cap", 0, 0),
        ];
        for (case, interval, want) in cases {
            assert_eq!(max_fps(interval), want, "{case}");
        }
    }
}
