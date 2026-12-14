//! `vkWaitForPresentKHR` waits while presents continue on the queue thread (Mesa's WSI locks its own state);
//! the presenter takes [`retiring`] before retiring a swapchain, which waits out a wait in progress (at most [`SLICE`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use pengvin_probe::{Condvar, Mutex};
use std::time::{Duration, Instant};

use super::context::VkContext;
use super::ffi::{
    VK_INCOMPLETE, VK_NULL_HANDLE, VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT, VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_EXT,
    VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_INFO_EXT, VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_PROPERTIES_EXT,
    VK_SUBOPTIMAL_KHR, VK_SUCCESS, VK_TIMEOUT, VkPastPresentationTimingEXT, VkPastPresentationTimingInfoEXT,
    VkPastPresentationTimingPropertiesEXT, VkPresentStageTimeEXT, VkSwapchainKHR,
};

const SLICE: Duration = Duration::from_millis(20);
pub(crate) const LATE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settled {
    Shown,
    Unseen,
    Late,
    Lost,
}

struct Queued {
    swapchain: VkSwapchainKHR,
    id: u64,
    generation: u64,
    at: Instant,
    timed: bool,
}

static NEXT: AtomicU64 = AtomicU64::new(0);
static DOWN: AtomicBool = AtomicBool::new(false);
const DOWN_WHY: &str = "the present-wait thread could not start";
static QUEUE: (Mutex<VecDeque<Queued>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());
static UNSHOWN: AtomicBool = AtomicBool::new(false);
static TURNS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static GENERATION: RwLock<u64> = RwLock::new(0);
static SETTLED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
static CTX: OnceLock<&'static VkContext> = OnceLock::new();

pub(crate) fn next_id() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed) + 1
}

/// Held while a swapchain is retired or destroyed: no wait runs on it and every id queued before is settled lost.
pub(crate) fn retiring() -> std::sync::RwLockWriteGuard<'static, u64> {
    let mut g = GENERATION.write().unwrap_or_else(|e| e.into_inner());
    *g += 1;
    // The records of presents on it are not read: a swapchain made next may have its handle.
    *TIMED.lock().unwrap_or_else(|e| e.into_inner()) = Timed::NONE;
    g
}

fn generation() -> u64 {
    *GENERATION.read().unwrap_or_else(|e| e.into_inner())
}

std::thread_local! {
    static PRESENTED: std::cell::Cell<Result<u64, &'static str>> = const { std::cell::Cell::new(Err(NOTHING)) };
}

const NOTHING: &str = "nothing was presented";

pub(crate) fn presented(how: Result<u64, &'static str>) {
    PRESENTED.with(|p| p.set(how));
}

pub(crate) fn take_presented() -> Option<u64> {
    let how = PRESENTED.with(|p| p.replace(Err(NOTHING)));
    let how = match how {
        Ok(_) if DOWN.load(Ordering::Relaxed) => Err(DOWN_WHY),
        how => how,
    };
    match how {
        Ok(id) => Some(id),
        Err(why) => {
            static TOLD: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
            let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
            if why != NOTHING && !told.contains(&why) {
                told.push(why);
                tracing::warn!(why, "a present carries no id the window system reports shown, and the title's flip for it ends on the tick clock");
            }
            None
        }
    }
}

const MOST_REFRESH_HZ: u64 = 240;
const QUEUED_AHEAD_MOST: u64 = 4;
/// Records unread are at most one `LATE` of presents, one a refresh, plus those queued ahead: 60 + 4 at 240 Hz.
pub(crate) const TIMING_QUEUE: u32 = (LATE.as_millis() as u64 * MOST_REFRESH_HZ / 1000 + QUEUED_AHEAD_MOST) as u32;
const TIMING_ASKED_MOST: usize = TIMING_QUEUE as usize;

/// Timing records come back in present order and name only `VK_KHR_present_id2` ids, so a record is the oldest id still asked.
struct Timed {
    swapchain: VkSwapchainKHR,
    asked: VecDeque<u64>,
    read: VecDeque<(u64, bool)>,
    /// A present asked and was not plainly accepted: whether it has a record is not known, so no
    /// later present on this swapchain asks (the order would no longer say which record is whose).
    off: bool,
}

static TIMED: Mutex<Timed> = Mutex::new(Timed::NONE);

fn timed_on(swapchain: VkSwapchainKHR) -> pengvin_probe::MutexGuard<'static, Timed> {
    let mut t = TIMED.lock().unwrap_or_else(|e| e.into_inner());
    if t.swapchain != swapchain {
        *t = Timed { swapchain, ..Timed::NONE };
    }
    t
}

pub(crate) fn may_time(swapchain: VkSwapchainKHR) -> bool {
    let t = timed_on(swapchain);
    !t.off && t.asked.len() < TIMING_ASKED_MOST
}

/// Only `VK_SUCCESS` is recorded: Mesa records nothing for any other result, `VK_SUBOPTIMAL_KHR` included.
pub(crate) fn time_asked(swapchain: VkSwapchainKHR, id: u64, result: i32) -> bool {
    let mut t = timed_on(swapchain);
    if result == VK_SUCCESS {
        t.asked.push_back(id);
        true
    } else {
        t.off = true;
        false
    }
}

fn first_pixel_out(ctx: &VkContext, swapchain: VkSwapchainKHR, id: u64, timed: bool) -> Option<bool> {
    let mut t = TIMED.lock().unwrap_or_else(|e| e.into_inner());
    if t.swapchain != swapchain {
        return None;
    }
    if let Some(get) = ctx.dev.get_past_presentation_timing_ext {
        read_timings(ctx, get, &mut t);
    }
    if timed { t.out(id) } else { None }
}

impl Timed {
    const NONE: Timed =
        Timed { swapchain: VK_NULL_HANDLE, asked: VecDeque::new(), read: VecDeque::new(), off: false };

    fn record(&mut self, out: bool) {
        if let Some(id) = self.asked.pop_front() {
            self.read.push_back((id, out));
        }
    }

    fn out(&mut self, id: u64) -> Option<bool> {
        self.read.retain(|&(read, _)| read >= id);
        if let Some(&(_, out)) = self.read.front().filter(|&&(read, _)| read == id) {
            self.read.pop_front();
            return Some(out);
        }
        // Its record has not come back by the time its wait returned: the window system said nothing
        // of it (Mesa's Wayland wait returns at its assumed-success deadline without feedback).
        self.asked.contains(&id).then_some(false)
    }
}

fn read_timings(ctx: &VkContext, get: super::ffi::PFN_vkGetPastPresentationTimingEXT, t: &mut Timed) {
    const BATCH: usize = 16;
    const STAGES: u32 = 4;
    let info = VkPastPresentationTimingInfoEXT {
        sType: VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_INFO_EXT,
        pNext: std::ptr::null(),
        flags: 0,
        swapchain: t.swapchain,
    };
    loop {
        let mut stages = [[VkPresentStageTimeEXT::default(); STAGES as usize]; BATCH];
        let mut timings: Vec<VkPastPresentationTimingEXT> = stages
            .iter_mut()
            .map(|s| VkPastPresentationTimingEXT {
                sType: VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_EXT,
                pNext: std::ptr::null_mut(),
                presentId: 0,
                targetTime: 0,
                presentStageCount: STAGES,
                pPresentStages: s.as_mut_ptr(),
                timeDomain: 0,
                timeDomainId: 0,
                reportComplete: 0,
            })
            .collect();
        let mut props = VkPastPresentationTimingPropertiesEXT {
            sType: VK_STRUCTURE_TYPE_PAST_PRESENTATION_TIMING_PROPERTIES_EXT,
            pNext: std::ptr::null_mut(),
            timingPropertiesCounter: 0,
            timeDomainsCounter: 0,
            presentationTimingCount: BATCH as u32,
            pPresentationTimings: timings.as_mut_ptr(),
        };
        let res = unsafe { get(ctx.device, &info, &mut props) };
        if res != VK_SUCCESS && res != VK_INCOMPLETE {
            static TOLD: AtomicBool = AtomicBool::new(false);
            if !TOLD.swap(true, Ordering::Relaxed) {
                tracing::warn!(result = res, "vkGetPastPresentationTimingEXT failed: presents whose record is not read settle unseen (told once)");
            }
            return;
        }
        let n = (props.presentationTimingCount as usize).min(BATCH);
        for timing in &timings[..n] {
            let count = (timing.presentStageCount as usize).min(STAGES as usize);
            // SAFETY: the driver wrote at most `STAGES` stages into this record's own array.
            let stages = unsafe { std::slice::from_raw_parts(timing.pPresentStages, count) };
            t.record(reported_out(timing.reportComplete != 0, stages));
        }
        if res != VK_INCOMPLETE || n == 0 {
            return;
        }
    }
}

/// Whether a record says the present's first pixel went out: complete, with a nonzero time for
/// `FIRST_PIXEL_OUT` (a stage's time of 0 is "not available", what a discarded present reports).
fn reported_out(complete: bool, stages: &[VkPresentStageTimeEXT]) -> bool {
    complete && stages.iter().any(|s| s.stage & VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT != 0 && s.time != 0)
}

pub(crate) fn queued(ctx: &'static VkContext, swapchain: VkSwapchainKHR, id: u64, timed: bool) {
    let _ = CTX.set(ctx);
    start();
    if DOWN.load(Ordering::Relaxed) {
        return;
    }
    let q = Queued { swapchain, id, generation: generation(), at: Instant::now(), timed };
    QUEUE.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(q);
    QUEUE.1.notify_one();
}

#[cfg(test)]
std::thread_local! {
    static ABOUT_TO_WAIT: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn until(id: u64, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    let mut s = SETTLED.0.lock().unwrap_or_else(|e| e.into_inner());
    while *s < id {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        // Sent with SETTLED held, so a `settle` after the receive finds this thread in its wait.
        #[cfg(test)]
        if let Some(waiting) = ABOUT_TO_WAIT.with(|w| w.borrow_mut().take()) {
            let _ = waiting.send(());
        }
        s = SETTLED.1.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    true
}

pub(crate) fn unshown() -> bool {
    UNSHOWN.load(Ordering::Relaxed)
}

/// Without [`timed`] presents, shown is `vkWaitForPresentKHR` returning, which Mesa's Wayland WSI also does for a discarded present.
fn screen_next(unshown: bool, how: Settled) -> bool {
    match how {
        Settled::Late | Settled::Unseen => true,
        Settled::Shown => false,
        Settled::Lost => unshown,
    }
}

fn screen_after(how: Settled) {
    let was = UNSHOWN.load(Ordering::Relaxed);
    let now = screen_next(was, how);
    if was != now {
        UNSHOWN.store(now, Ordering::Relaxed);
        TURNS[usize::from(!now)].fetch_add(1, Ordering::Relaxed);
        static TOLD: AtomicU64 = AtomicU64::new(0);
        if TOLD.fetch_add(1, Ordering::Relaxed) < 8 {
            if now {
                tracing::warn!(how = ?how, "a present did not reach the screen: the title's flips end on the tick clock until one does");
            } else {
                tracing::info!("a present reached the screen: the title's flips end when their present is shown again");
            }
        }
    }
}

fn settle(id: u64) {
    let mut s = SETTLED.0.lock().unwrap_or_else(|e| e.into_inner());
    *s = (*s).max(id);
    SETTLED.1.notify_all();
}

fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Present, "pengvin-shown", 0, || {
            crate::topology::pin_background_worker();
            loop {
                let q = {
                    let mut queue = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(q) = queue.pop_front() {
                            break q;
                        }
                        queue = QUEUE.1.wait(queue).unwrap_or_else(|e| e.into_inner());
                    }
                };
                let how = wait(&q);
                pengvin_probe::emit!(Present { id: q.id, frame: 0, step: pengvin_probe::facts::PresentStep::Shown, at: 0 });
                screen_after(how);
                settle(q.id);
            }
        });
        if let Err(why) = spawned {
            DOWN.store(true, Ordering::Relaxed);
            tracing::warn!(%why, "the present-wait thread could not start: presents are not timed to the screen, and the title's flips end on the tick clock");
        }
    });
}

fn wait(q: &Queued) -> Settled {
    let Some(ctx) = CTX.get() else { return Settled::Lost };
    let Some(wait_for_present) = ctx.dev.wait_for_present_khr else { return Settled::Lost };
    loop {
        let g = GENERATION.read().unwrap_or_else(|e| e.into_inner());
        if *g != q.generation {
            return Settled::Lost;
        }
        let waiting = pengvin_probe::waiting(pengvin_probe::Wait::Shown, 0, 0);
        let res = unsafe { wait_for_present(ctx.device, q.swapchain, q.id, SLICE.as_nanos() as u64) };
        drop(waiting);
        // Read under the same hold, once the wait ends (not between slices): the swapchain is not
        // retired while its records are read.
        let ended = matches!(res, VK_SUCCESS | VK_SUBOPTIMAL_KHR) || (res == VK_TIMEOUT && q.at.elapsed() >= LATE);
        let out = ended.then(|| first_pixel_out(ctx, q.swapchain, q.id, q.timed)).flatten();
        drop(g);
        match res {
            VK_SUCCESS | VK_SUBOPTIMAL_KHR if out == Some(false) => return Settled::Unseen,
            VK_SUCCESS | VK_SUBOPTIMAL_KHR => return Settled::Shown,
            VK_TIMEOUT if q.at.elapsed() < LATE => {}
            VK_TIMEOUT => return Settled::Late,
            other => {
                static TOLD: AtomicBool = AtomicBool::new(false);
                if !TOLD.swap(true, Ordering::Relaxed) {
                    tracing::warn!(result = other, "vkWaitForPresentKHR failed: the present is settled lost (told once)");
                }
                return Settled::Lost;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_present_late_or_unseen_stops_pacing_by_the_screen_and_one_shown_starts_it() {
        use Settled::*;
        let mut unshown = false;
        let mut after = |how| {
            unshown = screen_next(unshown, how);
            unshown
        };
        assert!(!after(Shown), "the screen shows our presents");
        assert!(after(Late), "nothing reaches the screen");
        assert!(after(Lost), "a swapchain made again says nothing about the screen");
        assert!(!after(Shown), "the screen shows our presents again");
        assert!(after(Unseen), "the window system said it was not shown");
        assert!(after(Unseen));
        assert!(!after(Shown));
        assert!(!after(Lost));
    }

    fn stage(stage: u32, time: u64) -> VkPresentStageTimeEXT {
        VkPresentStageTimeEXT { stage, time }
    }

    #[test]
    fn a_first_pixel_out_at_zero_or_missing_or_incomplete_is_not_shown() {
        const OUT: u32 = VK_PRESENT_STAGE_IMAGE_FIRST_PIXEL_OUT_BIT_EXT;
        assert!(reported_out(true, &[stage(OUT, 123)]), "presented");
        assert!(!reported_out(true, &[stage(OUT, 0)]), "discarded: 0 is not available");
        assert!(!reported_out(false, &[stage(OUT, 123)]), "not complete");
        assert!(!reported_out(true, &[stage(1, 123)]), "another stage");
        assert!(!reported_out(true, &[]));
        assert!(reported_out(true, &[stage(1, 5), stage(OUT, 9)]));
    }

    #[test]
    fn records_come_back_for_the_presents_asked_in_order_and_one_not_back_yet_is_unseen() {
        let mut t = Timed { swapchain: 1, ..Timed::NONE };
        t.asked.extend([10, 11, 12, 14]);
        t.record(true);
        t.record(false);
        assert_eq!(t.out(10), Some(true));
        assert_eq!(t.out(11), Some(false), "discarded");
        assert_eq!(t.out(12), Some(false), "asked, its record not back when its wait returned");
        assert_eq!(t.out(13), None, "did not ask");
        t.record(true);
        t.record(true);
        assert_eq!(t.out(14), Some(true));
        assert!(t.asked.is_empty() && t.read.is_empty());
        t.record(true);
        assert_eq!(t.out(15), None);
    }

    #[test]
    fn a_wait_for_a_settled_id_ends_at_once_and_one_not_settled_times_out() {
        settle(3);
        assert!(until(2, Duration::ZERO));
        assert!(until(3, Duration::ZERO));
        assert!(!until(u64::MAX, Duration::from_millis(1)));
        let (waiting, is_waiting) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            ABOUT_TO_WAIT.with(|w| *w.borrow_mut() = Some(waiting));
            until(5, Duration::from_secs(5))
        });
        is_waiting.recv().expect("the waiter reaches its wait");
        settle(5);
        assert!(waiter.join().unwrap());
    }
}
