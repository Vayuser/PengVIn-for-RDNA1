//! How long the pager's locks are waited for and held, by who holds them (NV05): each hook of the
//! title's (which takes the title's pager lock, then the owner's) and each thread of ours (which
//! takes the owner's only, while a title thread holding the pager lock may wait for it). Read by
//! the `stats: pager` line (`held=`), so a stall on these locks names its holder.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Who held the lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Holder {
    Alloc,
    Free,
    Range,
    RangeFree,
    Mapping,
    Tiny,
    TinyFree,
    Trim,
    Grow,
    Stats,
    /// The trimmer's hides and frees, with no lock held (wait times are 0).
    Hide,
    /// The card-memory reclaimer's unbinds.
    Reclaim,
    /// The unbind of a block a `host_only` placed chunk touches (placement hook).
    HostOnly,
}

pub(super) const HOLDERS: usize = 13;

const NAMES: [&str; HOLDERS] = [
    "alloc",
    "free",
    "range",
    "range_free",
    "mapping",
    "tiny",
    "tiny_free",
    "trim",
    "grow",
    "stats",
    "hide",
    "reclaim",
    "host_only",
];

/// Calls, ns waiting for the title's lock, ns waiting for the owner's, ns held, longest hold (ns,
/// since the last read).
struct Times([AtomicU64; 5]);

static TIMES: [Times; HOLDERS] = [const { Times([const { AtomicU64::new(0) }; 5]) }; HOLDERS];

fn ns(from: Instant, to: Instant) -> u64 {
    to.saturating_duration_since(from).as_nanos() as u64
}

/// Counts one hold: started waiting at `asked`, had the title's lock at `title`, the owner's at
/// `owner`, let go at `done`.
pub(super) fn count(who: Holder, asked: Instant, title: Instant, owner: Instant, done: Instant) {
    let t = &TIMES[who as usize].0;
    let held = ns(owner, done);
    t[0].fetch_add(1, Relaxed);
    t[1].fetch_add(ns(asked, title), Relaxed);
    t[2].fetch_add(ns(title, owner), Relaxed);
    t[3].fetch_add(held, Relaxed);
    t[4].fetch_max(held, Relaxed);
}

/// The owner's lock, held by a thread of ours: counted as `who` when the guard goes.
pub(super) struct Hold<'a, T> {
    who: Holder,
    asked: Instant,
    got: Instant,
    guard: std::sync::MutexGuard<'a, T>,
}

pub(super) fn hold<T>(who: Holder, lock: &std::sync::Mutex<T>) -> Hold<'_, T> {
    let asked = Instant::now();
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    Hold {
        who,
        asked,
        got: Instant::now(),
        guard,
    }
}

impl<T> std::ops::Deref for Hold<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> std::ops::DerefMut for Hold<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for Hold<'_, T> {
    fn drop(&mut self) {
        count(self.who, self.asked, self.asked, self.got, Instant::now());
    }
}

/// Totals by holder; the longest holds are reset by the read.
pub(super) fn read() -> [[u64; 5]; HOLDERS] {
    std::array::from_fn(|i| {
        let t = &TIMES[i].0;
        [
            t[0].load(Relaxed),
            t[1].load(Relaxed),
            t[2].load(Relaxed),
            t[3].load(Relaxed),
            t[4].swap(0, Relaxed),
        ]
    })
}

/// `name:calls:title_wait_ms:owner_wait_ms:held_ms:longest_ms` for each holder seen in the window,
/// comma-separated (`-` when none was).
pub(super) fn field(now: &[[u64; 5]; HOLDERS], before: &[[u64; 5]; HOLDERS]) -> String {
    let ms = |n: u64| n as f64 / 1e6;
    let parts: Vec<String> = (0..HOLDERS)
        .filter_map(|i| {
            let d = |k: usize| now[i][k].saturating_sub(before[i][k]);
            (d(0) > 0).then(|| {
                format!(
                    "{}:{}:{:.1}:{:.1}:{:.1}:{:.2}",
                    NAMES[i],
                    d(0),
                    ms(d(1)),
                    ms(d(2)),
                    ms(d(3)),
                    ms(now[i][4])
                )
            })
        })
        .collect();
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_are_counted_by_holder_for_the_window() {
        let before = read();
        let at = Instant::now();
        let later = at + std::time::Duration::from_millis(3);
        count(Holder::Grow, at, at, at, later);
        {
            let lock = std::sync::Mutex::new(());
            let _held = hold(Holder::Stats, &lock);
        }
        let now = read();
        let line = field(&now, &before);
        assert!(line.contains("grow:1:0.0:0.0:3.0:3.00"), "{line}");
        assert!(line.contains("stats:1:"), "{line}");
        assert!(!line.contains("alloc:"), "{line}");
    }
}
