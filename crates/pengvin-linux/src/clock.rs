
use std::time::Duration;

fn read(clock: libc::clockid_t) -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out-pointer; every clock here exists on Linux.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

pub fn monotonic() -> Duration {
    read(libc::CLOCK_MONOTONIC)
}

pub fn monotonic_raw() -> Duration {
    read(libc::CLOCK_MONOTONIC_RAW)
}

pub fn wall() -> Duration {
    read(libc::CLOCK_REALTIME)
}

pub(crate) fn timespec(at: Duration) -> libc::timespec {
    libc::timespec {
        tv_sec: at.as_secs() as libc::time_t,
        tv_nsec: at.subsec_nanos() as libc::c_long,
    }
}

/// When a wait or sleep ends: never, or at an absolute time on [`monotonic`] or [`wall`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deadline {
    Never,
    Monotonic(Duration),
    Realtime(Duration),
}

/// Sleeps until `deadline`, through signals; [`Deadline::Never`] never returns.
pub fn sleep_until(deadline: Deadline) {
    let (clock, at) = match deadline {
        Deadline::Never => loop {
            sleep(Duration::from_secs(3_600));
        },
        Deadline::Monotonic(at) => (libc::CLOCK_MONOTONIC, at),
        Deadline::Realtime(at) => (libc::CLOCK_REALTIME, at),
    };
    let ts = timespec(at);
    loop {
        // SAFETY: `ts` is a valid absolute time on `clock`.
        let rc = unsafe { libc::clock_nanosleep(clock, libc::TIMER_ABSTIME, &ts, std::ptr::null_mut()) };
        if rc != libc::EINTR {
            return;
        }
    }
}

pub fn sleep(span: Duration) {
    sleep_until(Deadline::Monotonic(monotonic().saturating_add(span)));
}
