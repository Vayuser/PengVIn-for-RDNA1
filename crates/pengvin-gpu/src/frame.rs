//! shortcut: event offsets are ignored (every event is at the tick or the
//! flip).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::clock::Instant;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::object::{HRESULT, S_FALSE, S_OK, This};

const TIMEOUT: HRESULT = S_FALSE;
const ORIGIN: u32 = 0;
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);
const FLIP_LATE: Duration = Duration::from_secs(10);
static DEPTH: AtomicU64 = AtomicU64::new(1);
static LIVE_INTERVAL_NS: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn set_live_interval_ms(ms: Option<f64>) {
    let ns = match ms {
        None => u64::MAX,
        Some(v) => (v.clamp(0.0, 1000.0) * 1e6).round() as u64,
    };
    LIVE_INTERVAL_NS.store(ns, Ordering::SeqCst);
    let interval = match ns {
        u64::MAX => asked().unwrap_or(SIXTIETH),
        v => Duration::from_nanos(v),
    };
    let mut guard = clock();
    if let Some(c) = guard.as_mut() {
        let first = LAST
            .iter()
            .map(|t| t.load(Ordering::Relaxed))
            .max()
            .unwrap_or(c.first);
        *c = Clock {
            start: Instant::now(),
            interval,
            first,
        };
    }
    tracing::info!(?interval, "frame interval updated live from PengVIn menu");
}

fn asked() -> Option<Duration> {
    let live = LIVE_INTERVAL_NS.load(Ordering::Acquire);
    if live != u64::MAX {
        return Some(Duration::from_nanos(live));
    }
    pengvin_loader::frame_rate::asked_interval_ms().map(|ms| Duration::from_nanos((ms * 1e6).round() as u64))
}

pub(crate) fn present_limit() -> Option<u64> {
    crate::settings::settings().present_limit.map(std::num::NonZeroU64::get)
}

pengvin_core::bounded!(
    pub struct DrawRange([u64; 2]),
    draws if draws[0] <= draws[1],
    "[low, high] draws a frame, low not above high"
);

pub(crate) fn first_presented(flag: &std::sync::atomic::AtomicBool, presented: bool) -> bool {
    presented && !flag.swap(true, Ordering::Relaxed)
}

static WORLD: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub fn scripted_world() -> Option<std::time::Duration> {
    WORLD.get().map(std::time::Instant::elapsed)
}

pub(crate) fn scripted_present() {
    static RANGE: std::sync::LazyLock<Option<(u64, u64)>> = std::sync::LazyLock::new(|| {
        let [low, high] = crate::settings::settings().world_draws?.get();
        Some((low, high))
    });
    static LAST: AtomicU64 = AtomicU64::new(0);
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static MATCHES: AtomicU64 = AtomicU64::new(0);
    let Some((min, max)) = *RANGE else { return };
    if WORLD.get().is_none() && FRAMES.fetch_add(1, Ordering::Relaxed).is_multiple_of(16) {
        let draws = crate::d3d12x::drawn();
        let prior = LAST.swap(draws, Ordering::Relaxed);
        let mean = draws.saturating_sub(prior) / 16;
        if prior != 0 && (min..=max).contains(&mean) {
            if MATCHES.fetch_add(1, Ordering::Relaxed) == 1 {
                WORLD.get_or_init(|| {
                    tracing::info!(mean, "scripted world ready");
                    std::time::Instant::now()
                });
            }
        } else {
            MATCHES.store(0, Ordering::Relaxed);
        }
    }
}

struct Clock {
    start: Instant,
    interval: Duration,
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> pengvin_probe::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "win64" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let asked_by_title = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    let interval = asked().unwrap_or(asked_by_title);
    DEPTH.store(u64::from(_period.max(1)), Ordering::Relaxed);
    tracing::info!(?interval, title = ?asked_by_title, period = _period, "frame interval");
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
    S_OK
}

pub(crate) extern "win64" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

pub(crate) fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn tests_hold_the_count() -> pengvin_probe::MutexGuard<'static, ()> {
    static COUNT: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
    COUNT.lock().unwrap_or_else(|e| e.into_inner())
}

static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: asked().unwrap_or(SIXTIETH),
        first: 0,
    });
    if c.interval.is_zero() {
        let tick = last(kind).load(Ordering::Relaxed) + 1;
        return (tick, Duration::ZERO);
    }
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

#[cfg(test)]
thread_local! {
    static SLEEPS: std::cell::RefCell<Option<Vec<Duration>>> = const { std::cell::RefCell::new(None) };
}

fn sleep(span: Duration) {
    #[cfg(test)]
    if SLEEPS.with(|s| s.borrow_mut().as_mut().map(|s| s.push(span))).is_some() {
        return;
    }
    let _waiting = pengvin_probe::waiting(pengvin_probe::Wait::Limiter, 0, 0);
    std::thread::sleep(span);
}

pub(crate) extern "win64" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let origin = kind == ORIGIN;
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let mut shown_paced = false;
    let mut flipped_in_time = true;
    if !origin && limit >= SIXTIETH {
        shown_paced = crate::d3d12x::flips::paced_by_shown();
        let depth = if shown_paced { 1 } else { DEPTH.load(Ordering::Relaxed) };
        let flipped = crate::d3d12x::flips::flipped(depth, limit.min(FLIP_LATE));
        flipped_in_time = flipped || limit >= FLIP_LATE;
        if !flipped && limit >= FLIP_LATE {
            static LATE: AtomicU64 = AtomicU64::new(0);
            let times = LATE.fetch_add(1, Ordering::Relaxed) + 1;
            if times <= 8 || times.is_power_of_two() {
                tracing::error!(times, depth, ?FLIP_LATE, "the frames presented before did not reach the screen in time: the title's flip wait ends without them");
            }
        }
    }
    let (mut tick, mut wait) = next_tick(kind);
    // An event already passed since the last wait ends at once on the tick that passed; sleeping on cost 17 ms of every 730 ms frame.
    if limit >= wait && tick > last(kind).load(Ordering::Relaxed) + 1 {
        tick -= 1;
        wait = Duration::ZERO;
    }
    let _called = pengvin_probe::span!("the title's frame wait");
    let hr = if shown_paced {
        if flipped_in_time { S_OK } else { TIMEOUT }
    } else if wait > limit {
        sleep(limit);
        TIMEOUT
    } else {
        if !wait.is_zero() {
            sleep(wait);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        let frame = crate::vk::anti_lag::begin(|| FRAME.fetch_add(1, Ordering::Relaxed) + 1);
        pengvin_probe::frame(frame);
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::debug!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait"
    );
    hr
}

pub(crate) extern "win64" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(kind: u32, timeout_ms: u32, flags: u32, token: &mut u64) -> HRESULT {
        wait(std::ptr::null(), kind, timeout_ms, std::ptr::null(), flags, token)
    }

    fn sleeping(run: impl FnOnce()) -> Vec<Duration> {
        SLEEPS.with(|s| *s.borrow_mut() = Some(Vec::new()));
        run();
        SLEEPS.with(|s| s.borrow_mut().take()).unwrap_or_default()
    }

    fn set_clock(interval: Duration, first: u64) {
        *clock() = Some(Clock { start: Instant::now(), interval, first });
    }

    #[test]
    fn waits_end_on_ticks_and_count_frames() {
        const FLIP: u32 = 2;
        let _frames = tests_hold_the_count();
        let null = std::ptr::null();
        assert_eq!(set_interval(null, null, 2_000, 3, 0), S_OK);
        assert_eq!(DEPTH.load(Ordering::Relaxed), 3);
        let last_origin = || LAST[0].load(Ordering::Relaxed);

        set_clock(Duration::ZERO, 0);
        let (mut first, mut second) = (0, 0);
        assert_eq!(wait_for(ORIGIN, 0, 0, &mut first), S_OK);
        assert_eq!(wait_for(ORIGIN, 0, 0, &mut second), S_OK);
        assert_eq!(second, first + 1);

        set_clock(Duration::from_secs(3600), last_origin());
        let (mut untouched, mut early) = (0, 0);
        assert_eq!(wait_for(ORIGIN, 0, 0, &mut untouched), TIMEOUT);
        assert_eq!(untouched, 0);
        assert_eq!(wait_for(ORIGIN, 0, TOKEN_ON_TIMEOUT, &mut early), TIMEOUT);
        assert_eq!(early, second + 1);

        let pending = last_origin();
        let slept = sleeping(|| {
            for n in 1..=2 {
                let mut token = 0;
                assert_eq!(wait_for(ORIGIN, u32::MAX, 0, &mut token), S_OK);
                assert_eq!(token, early + n);
                assert_eq!(last_origin(), pending + n, "the wait publishes the future tick it slept to");
            }
        });
        assert_eq!(slept.len(), 2, "{slept:?}");
        assert!(slept[0] > Duration::from_secs(3000) && slept[1] > slept[0], "each deadline was still ahead: {slept:?}");

        let passed = last_origin() + 3;
        set_clock(Duration::from_secs(10), passed);
        let mut next = 0;
        assert_eq!(wait_for(ORIGIN, u32::MAX, 0, &mut next), S_OK);
        assert_eq!(next, early + 3);
        assert_eq!(last_origin(), passed, "a tick already passed ends the wait on that tick");

        set_clock(Duration::ZERO, 0);
        let frame = current();
        let flipped = LAST[FLIP as usize].load(Ordering::Relaxed);
        let mut token = 0;
        for n in 1..=4 {
            assert_eq!(wait_for(FLIP, u32::MAX, 0, &mut token), S_OK);
            assert_eq!(LAST[FLIP as usize].load(Ordering::Relaxed), flipped + n);
        }
        assert_eq!((current(), token), (frame, 0), "a flip wait begins no frame");
        *clock() = None;
    }
}
