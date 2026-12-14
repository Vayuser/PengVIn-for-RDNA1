use std::collections::VecDeque;
use pengvin_probe::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{self, VkSemaphore};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Flip {
    pub(crate) point: Option<(VkSemaphore, u64)>,
    pub(crate) shown: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    Point(Option<(VkSemaphore, u64)>),
    Shown(u64),
}

pub(crate) fn ends_by(flip: Flip, unshown: bool) -> End {
    match flip.shown {
        Some(id) if !unshown => End::Shown(id),
        _ => End::Point(flip.point),
    }
}

pub(crate) fn paced_by_shown() -> bool {
    FLIPS.0.lock().unwrap_or_else(|e| e.into_inner()).last_shown && !crate::vk::shown::unshown()
}

#[derive(Default)]
pub(crate) struct Flips {
    asked: u64,
    flipped: u64,
    sent: VecDeque<Flip>,
    last_shown: bool,
}

pub(crate) type Ledger = (Mutex<Flips>, Condvar);

pub(crate) const fn ledger() -> Ledger {
    (Mutex::new(Flips { asked: 0, flipped: 0, sent: VecDeque::new(), last_shown: false }), Condvar::new())
}

static FLIPS: Ledger = ledger();

pub(crate) fn asked() {
    asked_in(&FLIPS);
}

pub(crate) fn sent(flip: Flip) {
    sent_in(&FLIPS, flip);
}

pub(crate) fn asked_in(ledger: &Ledger) {
    ledger.0.lock().unwrap_or_else(|e| e.into_inner()).asked += 1;
}

pub(crate) fn sent_in(ledger: &Ledger, flip: Flip) {
    let mut f = ledger.0.lock().unwrap_or_else(|e| e.into_inner());
    f.sent.push_back(flip);
    f.last_shown = flip.shown.is_some();
    drop(f);
    ledger.1.notify_all();
}

pub(crate) fn flipped(depth: u64, timeout: Duration) -> bool {
    flipped_with(&FLIPS, depth, timeout, crate::vk::shown::unshown, |end, left| match (end, backend::get()) {
        (End::Point(Some(point)), Some(vk)) => vk.wait_semaphores(&[point], false, u64::try_from(left.as_nanos()).unwrap_or(u64::MAX)),
        (End::Point(_), _) => true,
        (End::Shown(id), _) => crate::vk::shown::until(id, left),
    })
}

pub(crate) fn flipped_with(
    ledger: &Ledger,
    depth: u64,
    timeout: Duration,
    unshown: impl Fn() -> bool,
    reach: impl Fn(End, Duration) -> bool,
) -> bool {
    let until = Instant::now() + timeout;
    let (flips, sent) = ledger;
    let mut f = flips.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if f.asked.saturating_sub(f.flipped) < depth.max(1) {
            return true;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        match f.sent.front().copied() {
            Some(flip) => {
                let at = f.flipped;
                drop(f);
                let reached = reach(ends_by(flip, unshown()), left);
                f = flips.lock().unwrap_or_else(|e| e.into_inner());
                if !reached {
                    return false;
                }
                if f.flipped == at {
                    f.sent.pop_front();
                    f.flipped += 1;
                }
            }
            None => {
                #[cfg(test)]
                if let Some(waiting) = WAITING.take() {
                    let _ = waiting.send(());
                }
                f = sent.wait_timeout(f, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static WAITING: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(20);

    fn point(n: u64) -> Flip {
        Flip { point: Some((1, n)), shown: None }
    }

    fn shown(n: u64) -> Flip {
        Flip { point: Some((1, n)), shown: Some(n) }
    }

    #[test]
    fn a_flip_wait_ends_once_fewer_than_depth_presents_are_to_flip() {
        let l = ledger();
        let reached = std::sync::atomic::AtomicU64::new(0);
        let reach = |end: End, _| match end {
            End::Point(point) => point.is_none_or(|(_, n)| n <= reached.load(std::sync::atomic::Ordering::Relaxed)),
            End::Shown(_) => panic!("a present without an id is not waited for to be shown"),
        };
        assert!(flipped_with(&l, 1, SHORT, || false, reach));
        for n in 1..=2 {
            asked_in(&l);
            sent_in(&l, point(n));
        }
        assert!(!flipped_with(&l, 1, SHORT, || false, reach));
        assert!(!flipped_with(&l, 2, SHORT, || false, reach));
        reached.store(1, std::sync::atomic::Ordering::Relaxed);
        assert!(flipped_with(&l, 2, SHORT, || false, reach));
        assert!(!flipped_with(&l, 1, SHORT, || false, reach));
        reached.store(2, std::sync::atomic::Ordering::Relaxed);
        assert!(flipped_with(&l, 1, SHORT, || false, reach));
    }

    #[test]
    fn a_present_asked_and_not_sent_is_waited_for_until_it_is_sent_or_the_time_is_up() {
        let l: &'static Ledger = Box::leak(Box::new(ledger()));
        asked_in(l);
        assert!(!flipped_with(l, 1, SHORT, || false, |_, _| true));
        let (waiting, waited) = std::sync::mpsc::channel();
        let sender = std::thread::spawn(move || {
            waited.recv().expect("the flip wait never blocked");
            sent_in(l, point(1));
        });
        WAITING.set(Some(waiting));
        assert!(flipped_with(l, 1, Duration::from_secs(5), || false, |_, _| true));
        sender.join().unwrap();
    }

    #[test]
    fn a_flip_with_an_id_ends_when_the_present_is_shown_not_when_the_card_is_through() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let l = ledger();
        let settled = AtomicU64::new(0);
        let asked_for = AtomicU64::new(0);
        let reach = |end: End, _| match end {
            End::Point(_) => true,
            End::Shown(id) => {
                asked_for.fetch_max(id, Relaxed);
                id <= settled.load(Relaxed)
            }
        };
        for n in 1..=2 {
            asked_in(&l);
            sent_in(&l, shown(n));
        }
        assert!(flipped_with(&ledger_like(&[point(1), point(2)]), 1, SHORT, || false, reach));
        assert!(!flipped_with(&l, 1, SHORT, || false, reach));
        assert!(!flipped_with(&l, 2, SHORT, || false, reach));
        settled.store(1, Relaxed);
        assert!(flipped_with(&l, 2, SHORT, || false, reach));
        assert!(!flipped_with(&l, 1, SHORT, || false, reach));
        settled.store(2, Relaxed);
        assert!(flipped_with(&l, 1, SHORT, || false, reach));
        assert_eq!(asked_for.load(Relaxed), 2);
    }

    #[test]
    fn a_present_without_an_id_ends_by_its_point_and_one_with_by_being_shown() {
        assert_eq!(ends_by(point(7), false), End::Point(Some((1, 7))));
        assert_eq!(ends_by(shown(7), false), End::Shown(7));
    }

    #[test]
    fn while_the_screen_shows_none_of_our_presents_a_flip_ends_by_its_point() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        assert_eq!(ends_by(shown(7), true), End::Point(Some((1, 7))));
        assert_eq!(ends_by(point(7), true), End::Point(Some((1, 7))));
        let reach = |end: End, _| matches!(end, End::Point(_));
        let unshown = AtomicBool::new(false);
        let l = ledger_like(&[shown(1), shown(2)]);
        assert!(!flipped_with(&l, 1, SHORT, || unshown.load(Relaxed), reach), "paced by the screen, nothing shown");
        unshown.store(true, Relaxed);
        assert!(flipped_with(&l, 1, SHORT, || unshown.load(Relaxed), reach), "the tick clock's flip");
        asked_in(&l);
        sent_in(&l, shown(3));
        unshown.store(false, Relaxed);
        assert!(!flipped_with(&l, 1, SHORT, || unshown.load(Relaxed), reach), "a present shown again paces by the screen");
    }

    fn ledger_like(flips: &[Flip]) -> Ledger {
        let l = ledger();
        for &flip in flips {
            asked_in(&l);
            sent_in(&l, flip);
        }
        l
    }
}
