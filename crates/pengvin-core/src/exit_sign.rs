use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const HOLD: Duration = Duration::from_secs(2);

/// A hold shorter than this shows nothing, so a tap that opens the pause menu draws no sign.
pub const QUIET: Duration = Duration::from_millis(250);

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
/// Nanoseconds from [`EPOCH`] to the start of the hold, plus one; zero while nothing is held.
static SINCE: AtomicU64 = AtomicU64::new(0);

pub fn held(since: Option<Instant>) {
    let epoch = *EPOCH;
    let value = since.map_or(0, |at| {
        at.saturating_duration_since(epoch).as_nanos() as u64 + 1
    });
    SINCE.store(value, Ordering::Relaxed);
}

pub fn shown() -> Option<f32> {
    shown_at(Instant::now())
}

fn shown_at(now: Instant) -> Option<f32> {
    let since = SINCE.load(Ordering::Relaxed);
    if since == 0 {
        return None;
    }
    let start = *EPOCH + Duration::from_nanos(since - 1);
    fraction(now.saturating_duration_since(start))
}

pub fn fraction(held: Duration) -> Option<f32> {
    (held >= QUIET).then(|| (held.as_secs_f32() / HOLD.as_secs_f32()).min(1.0))
}

/// The whole seconds left to show for a `fraction` of the hold: 2, then 1, then 0 at its end.
pub fn seconds_left(fraction: f32) -> u32 {
    (HOLD.as_secs_f32() * (1.0 - fraction.clamp(0.0, 1.0))).ceil() as u32
}
