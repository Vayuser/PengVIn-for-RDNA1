use super::super::{
    context::VkContext,
    ffi::*,
    shown,
    swapchain::{SwapchainPresenter, present_timing},
};
use super::CTX;
use pengvin_probe::Mutex;
use pengvin_win32::vk_thunk::{SWAPCHAIN_HOOKS, SwapchainHooks};
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null;

thread_local! {
    static CREATING: Cell<Option<(VkSurfaceKHR, bool)>> = const { Cell::new(None) };
}

struct Feedback {
    swapchain: VkSwapchainKHR,
    domains: Vec<(i32, u64)>,
    id: u64,
    anchor: PresentAnchor,
}

static FEEDBACK: Mutex<Option<Feedback>> = Mutex::new(None);

pub(super) fn creating<T>(
    ctx: &VkContext,
    surface: VkSurfaceKHR,
    shows_over: bool,
    pace: bool,
    make: impl FnOnce() -> T,
) -> T {
    if ctx.driver_id != VK_DRIVER_ID_MESA_RADV || !shows_over {
        return make();
    }
    SWAPCHAIN_HOOKS.get_or_init(|| SwapchainHooks {
        create,
        destroy,
        present,
    });
    let previous = CREATING.replace(Some((surface, pace)));
    let result = make();
    CREATING.set(previous);
    result
}

impl Feedback {
    fn new(ctx: &VkContext, swapchain: VkSwapchainKHR) -> Option<Self> {
        let domains = SwapchainPresenter::time_domains(ctx, swapchain).ok()?;
        let (_, id) = shown::asked_domain(shown::device_domains(ctx), &domains)?;
        SwapchainPresenter::timing_queue(ctx, swapchain).ok()?;
        Some(Self {
            swapchain,
            domains,
            id,
            anchor: PresentAnchor::new(),
        })
    }
}

unsafe fn create(device: usize, info: *const c_void, out: *mut u64) -> Option<i32> {
    let (surface, pace) = CREATING.get()?;
    let ctx = *CTX.get()?;
    let original = unsafe { info.cast::<VkSwapchainCreateInfoKHR>().as_ref() }?;
    if device != ctx.device || surface != original.surface || out.is_null() {
        return None;
    }
    let mut ci = VkSwapchainCreateInfoKHR { ..*original };
    let listed = VkSwapchainImagesListedByUsePENGVIN {
        sType: VK_STRUCTURE_TYPE_SWAPCHAIN_IMAGES_LISTED_BY_USE_PENGVIN,
        pNext: ci.pNext,
    };
    ci.pNext = (&raw const listed).cast();
    let mut timed = pace
        && ci.presentMode == VK_PRESENT_MODE_MAILBOX_KHR
        && ctx.dev.get_swapchain_time_domain_properties_ext.is_some();
    if timed {
        ci.flags |= VK_SWAPCHAIN_CREATE_PRESENT_TIMING_BIT_EXT;
    }
    let make = ctx.dev.create_swapchain_khr?;
    let mut res = unsafe { make(device, &ci, null(), out) };
    if matches!(
        res,
        VK_ERROR_INITIALIZATION_FAILED
            | VK_ERROR_FEATURE_NOT_PRESENT
            | VK_ERROR_FORMAT_NOT_SUPPORTED
    ) && timed
        && ci.oldSwapchain == VK_NULL_HANDLE
        && ci.flags != original.flags
    {
        ci.flags = original.flags;
        timed = false;
        res = unsafe { make(device, &ci, null(), out) };
    }
    if res == VK_SUCCESS {
        let feedback = if timed {
            Feedback::new(ctx, unsafe { *out })
        } else {
            None
        };
        tracing::info!(
            timing = feedback.is_some(),
            "RADV tracks AMD frame generation images by use"
        );
        *FEEDBACK.lock().unwrap_or_else(|e| e.into_inner()) = feedback;
    }
    Some(res)
}

fn destroy(device: usize, swapchain: u64) {
    if CTX.get().is_some_and(|ctx| ctx.device == device) {
        FEEDBACK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_if(|f| f.swapchain == swapchain);
    }
}

unsafe fn present(queue: usize, info: *const c_void) -> Option<i32> {
    let ctx = *CTX.get()?;
    let pi = unsafe { info.cast::<VkPresentInfoKHR>().as_ref() }?;
    if pi.swapchainCount != 1 || pi.pSwapchains.is_null() {
        return None;
    }
    let sc = unsafe { *pi.pSwapchains };
    let get = ctx.dev.get_past_presentation_timing_ext?;
    let send = ctx.dev.queue_present_khr?;
    let (domain, deadline) = {
        let mut guard = FEEDBACK.lock().unwrap_or_else(|e| e.into_inner());
        let f = guard.as_mut().filter(|f| f.swapchain == sc)?;
        if !f.anchor.timing_enabled {
            return None;
        }
        shown::reports(ctx, get, sc, |kind, id, time| {
            let out = time.and_then(|t| shown::scanout_ns(ctx, sc, &f.domains, kind, id, t));
            f.anchor.record_scanout(out.unwrap_or_default());
        });
        if f.anchor.call_times.len() >= shown::TIMING_QUEUE as usize {
            return None;
        }
        let now = crate::frame::monotonic_ns();
        (f.id, now + f.anchor.compute_nudge_ns(now))
    };
    let timing = present_timing(None, domain, Some);
    let times = VkPresentTimingsInfoEXT {
        sType: VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT,
        pNext: pi.pNext,
        swapchainCount: 1,
        pTimingInfos: &raw const timing,
    };
    let pi = VkPresentInfoKHR {
        pNext: (&raw const times).cast(),
        ..*pi
    };
    crate::pacing::sleep_until(deadline);
    let now = crate::frame::monotonic_ns();
    let res = unsafe { send(queue, &pi) };
    let mut guard = FEEDBACK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = guard.as_mut().filter(|f| f.swapchain == sc) {
        // Like shown::time_asked, only pair Mesa's anonymous timing records with VK_SUCCESS.
        // In particular a suboptimal present is accepted but need not leave a timing record.
        f.anchor.record_present(now, res == VK_SUCCESS);
        if res != VK_SUCCESS {
            tracing::debug!(result = res, "frame generation: scanout feedback off until swapchain recreation");
        }
    }
    Some(res)
}

struct PresentAnchor {
    timing_enabled: bool,
    last_out_ns: u64,
    step_ema_ns: f64,
    p2s_floor_ns: f64,
    call_times: VecDeque<u64>,
}

impl PresentAnchor {
    const DEFAULT_P2S_FLOOR_NS: f64 = 1_200_000.0;
    const MIN_STEP_FOR_NUDGE_NS: f64 = 8_500_000.0;
    const MAX_NUDGE_NS: u64 = 6_000_000;
    const MIN_NUDGE_NS: u64 = 200_000;
    const MAX_FRESH_GAP_NS: u64 = 50_000_000;

    const fn new() -> Self {
        Self {
            timing_enabled: true,
            last_out_ns: 0,
            step_ema_ns: 0.0,
            p2s_floor_ns: Self::DEFAULT_P2S_FLOOR_NS,
            call_times: VecDeque::new(),
        }
    }

    fn record_present(&mut self, call_ns: u64, recorded: bool) {
        if !recorded {
            // The driver may not have queued a record. Do not line up any later records
            // with the wrong calls, or use stale feedback to delay a later present.
            self.timing_enabled = false;
            self.call_times.clear();
        } else if self.timing_enabled {
            self.call_times.push_back(call_ns);
        }
    }

    fn record_scanout(&mut self, out_ns: u64) {
        if !self.timing_enabled {
            return;
        }
        let call_ns = self.call_times.pop_front();
        if out_ns == 0 || out_ns <= self.last_out_ns {
            return;
        }
        if let Some(cns) = call_ns
            && out_ns >= cns
            && out_ns - cns < 100_000_000
        {
            let p2s = (out_ns - cns) as f64;
            if p2s < self.p2s_floor_ns {
                self.p2s_floor_ns = self.p2s_floor_ns * 0.7 + p2s * 0.3;
            } else {
                self.p2s_floor_ns = self.p2s_floor_ns * 0.995 + p2s * 0.005;
            }
            self.p2s_floor_ns = self.p2s_floor_ns.clamp(600_000.0, 3_000_000.0);
        }
        if self.last_out_ns != 0 {
            let dt = out_ns - self.last_out_ns;
            if (4_000_000..=60_000_000).contains(&dt) {
                if self.step_ema_ns == 0.0 {
                    self.step_ema_ns = dt as f64;
                } else {
                    self.step_ema_ns = self.step_ema_ns * 0.875 + (dt as f64) * 0.125;
                }
            } else if dt > 120_000_000 {
                self.step_ema_ns = 0.0;
            }
        }
        self.last_out_ns = out_ns;
    }

    fn compute_nudge_ns(&self, now_ns: u64) -> u64 {
        if !self.timing_enabled
            || self.last_out_ns == 0
            || self.step_ema_ns < Self::MIN_STEP_FOR_NUDGE_NS
            || now_ns < self.last_out_ns
            || now_ns - self.last_out_ns >= Self::MAX_FRESH_GAP_NS
        {
            return 0;
        }
        let elapsed = (now_ns - self.last_out_ns) as f64;
        let target_elapsed = (self.step_ema_ns * 0.98 - self.p2s_floor_ns).max(0.0);
        if elapsed >= target_elapsed {
            return 0;
        }
        let nudge = ((target_elapsed - elapsed) as u64).min(Self::MAX_NUDGE_NS);
        if nudge >= Self::MIN_NUDGE_NS {
            nudge
        } else {
            0
        }
    }
}

#[cfg(test)]
mod present_anchor_tests {
    use super::PresentAnchor;

    #[test]
    fn nudges_early_real_present_and_caps_or_skips_correctly() {
        let mut a = PresentAnchor::new();
        let t0 = 1_000_000_000u64;
        for i in 0..4u64 {
            let out = t0 + i * 12_500_000;
            a.record_present(out - 1_200_000, true);
            a.record_scanout(out);
        }
        let last = t0 + 3 * 12_500_000;

        let nudge = a.compute_nudge_ns(last + 8_000_000);
        assert!((2_900_000..=3_200_000).contains(&nudge), "got {nudge}ns");

        assert_eq!(
            a.compute_nudge_ns(last + 2_000_000),
            PresentAnchor::MAX_NUDGE_NS
        );

        assert_eq!(a.compute_nudge_ns(last + 12_000_000), 0);

        assert_eq!(a.compute_nudge_ns(last + 60_000_000), 0);
        assert_eq!(a.compute_nudge_ns(last - 1_000_000), 0);

        let fresh_swapchain = PresentAnchor::new();
        assert_eq!(fresh_swapchain.compute_nudge_ns(last + 8_000_000), 0);
    }

    #[test]
    fn a_present_without_confirmed_timing_stops_the_fifo_until_recreated() {
        let mut a = PresentAnchor::new();
        let t0 = 1_000_000_000;
        for i in 0..3 {
            let out = t0 + i * 12_500_000;
            a.record_present(out - 1_200_000, true);
            a.record_scanout(out);
        }
        let last = a.last_out_ns;
        assert_ne!(a.compute_nudge_ns(last + 8_000_000), 0);

        a.record_present(last + 9_000_000, true); // An earlier accepted call is still pending.
        a.record_present(last + 10_000_000, false);
        assert!(!a.timing_enabled);
        assert!(a.call_times.is_empty());
        a.record_scanout(last + 11_000_000); // A late record cannot restart pacing.
        a.record_present(last + 12_000_000, true);
        assert!(a.call_times.is_empty());
        assert_eq!(a.last_out_ns, last);
        assert_eq!(a.compute_nudge_ns(last + 8_000_000), 0);

        let mut fresh_swapchain = PresentAnchor::new();
        assert!(fresh_swapchain.timing_enabled);
        fresh_swapchain.record_present(last + 20_000_000, true);
        assert_eq!(fresh_swapchain.call_times.len(), 1);
        fresh_swapchain.record_scanout(last + 22_000_000);
        assert!(fresh_swapchain.call_times.is_empty());
    }

    #[test]
    fn skips_nudging_at_or_above_120hz() {
        let mut a = PresentAnchor::new();
        let t0 = 2_000_000_000u64;
        for i in 0..4u64 {
            let out = t0 + i * 8_333_000;
            a.record_present(out - 1_200_000, true);
            a.record_scanout(out);
        }
        let last = t0 + 3 * 8_333_000;
        assert_eq!(a.compute_nudge_ns(last + 5_000_000), 0);
    }
}
