use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

const MS: u64 = 1_000_000;
const THIRTY: u64 = 33_333_334;

/// A clock that moves only when slept on.
struct Hand(Arc<AtomicU64>);

impl Clock for Hand {
    fn now(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn sleep_until(&self, t: u64) {
        self.0.fetch_max(t, Ordering::Relaxed);
    }

    fn qpc(&self) -> u64 {
        self.0.load(Ordering::Relaxed) / 100
    }
}

fn policy_at(start: u64) -> (Policy, Arc<AtomicU64>) {
    let now = Arc::new(AtomicU64::new(start));
    let policy = Policy::with(Box::new(Hand(now.clone())));
    policy.set_asked(Some(THIRTY));
    (policy, now)
}

#[test]
fn the_title_s_interval_is_its_rate_recovered_and_rounded_up() {
    // (case, the title's microseconds, interval in nanoseconds)
    let cases = [
        ("30 Hz", 33_333, 33_333_334),
        ("60 Hz", 16_667, 16_666_667),
        ("120 Hz", 8_333, 8_333_334),
        ("not a rate's rounding: as given", 12_345, 12_345_000),
        ("none asked", 0, 0),
    ];
    for (case, period, want) in cases {
        assert_eq!(interval_for(period), want, "{case}");
    }
}

#[test]
fn presents_go_a_cadence_apart_at_their_deadline_and_a_late_one_counts_from_when_it_came() {
    let (policy, now) = policy_at(1_000 * MS);
    let authorize = || {
        policy.authorize(0);
        now.load(Ordering::Relaxed)
    };
    let first = authorize();
    // (case, arrives after the present before, authorised after it)
    let cases = [
        ("early: at its deadline", 5 * MS, THIRTY),
        ("on its deadline", THIRTY, THIRTY),
        ("late: when it came", 50 * MS, 50 * MS),
        ("the next counts from the late one", MS, THIRTY),
    ];
    let mut last = first;
    for (case, arrives, want) in cases {
        now.store(last + arrives, Ordering::Relaxed);
        let at = authorize();
        assert_eq!(at - last, want, "{case}");
        last = at;
    }
}

#[test]
fn a_frame_begun_at_its_pace_wait_is_held_to_its_deadline_all_the_same_and_its_work_is_learned() {
    let (policy, now) = policy_at(1_000 * MS);
    policy.authorize(0);
    let start = now.load(Ordering::Relaxed);
    policy.pace_sim_origin(7);
    policy.pace_sim_origin(7);
    assert_eq!((now.load(Ordering::Relaxed), policy.state().pending_wakes.len()), (start, 1), "the same frame's pace wait again neither sleeps nor counts as a frame's");
    let token = policy.origin(0, POLL, || 1);
    now.store(start + 3 * MS, Ordering::Relaxed);
    policy.authorize(token);
    assert_eq!(now.load(Ordering::Relaxed), start + THIRTY, "held to a cadence after the present before all the same");
    assert_eq!(policy.state().work_estimate(THIRTY), 3 * MS, "from its pace wait to PresentX, not to its deadline");
}

#[test]
fn off_a_locked_cadence_pace_waits_wake_a_cadence_apart_and_a_late_one_counts_from_when_it_came() {
    let (policy, now) = policy_at(1_000 * MS);
    let start = now.load(Ordering::Relaxed);
    // (case, comes after the first, wakes after the first)
    let cases = [
        ("the first: at once", 0, 0),
        ("early: a cadence after the one before", 5 * MS, THIRTY),
        ("early again: a cadence after the one before woke, not after it came", THIRTY + MS, 2 * THIRTY),
        ("late: when it came", 4 * THIRTY, 4 * THIRTY),
        ("the next counts from the late one", 4 * THIRTY + MS, 5 * THIRTY),
    ];
    for (frame, (case, comes, wakes)) in (1..).zip(cases) {
        now.store(start + comes, Ordering::Relaxed);
        policy.pace_sim_origin(frame);
        assert_eq!(now.load(Ordering::Relaxed) - start, wakes, "{case}");
    }
}

#[test]
fn the_work_a_frame_is_begun_ahead_by_is_the_most_of_the_first_frames_then_the_second_most_of_the_last_eight() {
    // (case, works in ms, the estimate in ms)
    let cases = [
        ("three frames: the most", vec![2, 9, 4], 9),
        ("four: the second most", vec![2, 9, 4, 3], 4),
        ("one hitch of eight moves nothing", vec![3, 3, 3, 40, 3, 3, 3, 3], 3),
        ("past the cadence: the cadence", vec![50, 50, 50, 50], 33),
        ("only the last eight", vec![20, 20, 2, 2, 2, 2, 2, 2, 2, 2], 2),
    ];
    for (case, works, want) in cases {
        let mut st = State::new();
        works.iter().for_each(|&w| st.record_work(w * MS));
        assert_eq!(st.work_estimate(33 * MS), want * MS, "{case}");
    }
}

#[test]
fn on_a_locked_cadence_the_pace_wait_wakes_the_learned_work_before_its_present_s_slot() {
    const R: u64 = 8_333_333;
    let (policy, now) = policy_at(1_000 * MS);
    policy.set_display(Display { refresh: R, variable: false, surface: 1 });
    let origin = now.load(Ordering::Relaxed);
    policy.aimed(1, &Plan::default());
    policy.scanned_out(1, origin);
    policy.authorize(0);
    let deadline = policy.state().schedule.next_deadline(THIRTY);
    assert_ne!(deadline, 0, "a slot to aim at");
    policy.state().record_work(10 * MS);
    policy.pace_sim_origin(1);
    assert_eq!(now.load(Ordering::Relaxed), deadline - 10 * MS, "woken its work before the slot");
    policy.pace_sim_origin(2);
    assert_eq!(now.load(Ordering::Relaxed), deadline + 4 * R - 10 * MS, "a frame begun before it is presented: a cadence later");
}

#[test]
fn a_flip_wait_ends_once_its_token_s_present_is_handed_over_and_then_once_the_card_is_done_with_it() {
    let (policy, _) = policy_at(1_000 * MS);
    let token = policy.origin(0, POLL, || 5);
    let reached = |done: bool| move |_: (u64, u64), _: Option<u64>| done;
    assert_eq!(policy.flip(9, INFINITE, 0, reached(false)), S_OK, "an unknown token: at once");
    assert_eq!(policy.flip(token, 0, 0, reached(true)), TIMEOUT, "a poll before its present was handed over");
    policy.present_done(token, true, Some((1, 2)));
    assert_eq!(policy.flip(token, INFINITE, 0, reached(false)), TIMEOUT, "handed over, the card not done in time");
    assert_eq!(policy.flip(token, INFINITE, 0, reached(true)), S_OK, "handed over and the card done");
    let dropped = policy.origin(0, POLL, || 6);
    policy.present_done(dropped, false, Some((1, 3)));
    assert_eq!(policy.flip(dropped, INFINITE, 0, reached(false)), S_OK, "a present dropped: at once");
}

#[test]
fn frame_statistics_tell_the_origin_and_the_present_once_it_happened_as_the_mask_asks() {
    assert_eq!((size_of::<StatisticsEntry>(), std::mem::offset_of!(StatisticsEntry, token), std::mem::offset_of!(StatisticsEntry, qpc)), (0x38, 0x10, 0x18));
    let (policy, now) = policy_at(1_000 * MS);
    let token = policy.origin(0, POLL, || 3);
    let mut out = [StatisticsEntry::default(); 2];
    let kinds = |out: &[StatisticsEntry], n: usize| out[..n].iter().map(|e| (e.kind, e.qpc)).collect::<Vec<_>>();
    let n = policy.statistics(token, STAT_ORIGIN | STAT_PRESENT, &mut out);
    assert_eq!(kinds(&out, n), [(STAT_ORIGIN, 10_000_000)], "no present yet");
    now.store(1_005 * MS, Ordering::Relaxed);
    policy.present_done(token, true, None);
    let n = policy.statistics(token, STAT_PRESENT, &mut out);
    assert_eq!(kinds(&out, n), [(STAT_PRESENT, 10_050_000)], "the present alone, as asked");
    assert_eq!(policy.statistics(token + 1, STAT_ORIGIN, &mut out), 0, "an unknown token");
}

#[test]
fn a_flip_wait_waits_until_every_present_authorised_before_it_is_settled_on_the_screen() {
    let (policy, _) = policy_at(1_000 * MS);
    let token = policy.origin(0, POLL, || 5);
    policy.present_done(token, true, None);
    policy.authorize(0);
    let (told, ended) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| told.send(policy.flip(token, INFINITE, 0, |_, _| true)).unwrap());
        assert!(ended.recv_timeout(std::time::Duration::from_millis(5)).is_err(), "a present authorised is not settled yet");
        policy.settled();
        assert_eq!(ended.recv_timeout(std::time::Duration::from_millis(200)), Ok(S_OK), "settled: it ends, not at its cap");
    });
}

#[test]
fn without_vsync_a_flip_wait_does_not_wait_for_presents_before_it_to_settle_on_the_screen() {
    let (policy, _) = policy_at(1_000 * MS);
    policy.set_aim(false);
    let token = policy.origin(0, POLL, || 5);
    policy.present_done(token, true, None);
    policy.authorize(0);
    let (told, ended) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| told.send(policy.flip(token, INFINITE, 0, |_, _| true)).unwrap());
        assert_eq!(ended.recv_timeout(std::time::Duration::from_millis(200)), Ok(S_OK), "a present not settled does not hold it");
    });
}

#[test]
fn a_flip_wait_holds_to_the_next_present_s_deadline_within_the_title_s_timeout() {
    // (case, the title's timeout in ms, the hold's end after the present before)
    let cases = [("no timeout: the deadline", INFINITE, THIRTY), ("a timeout before it: the timeout", 5, 5 * MS), ("a poll: no hold", 0, 0)];
    for (case, timeout, want) in cases {
        let (policy, now) = policy_at(1_000 * MS);
        let token = policy.origin(0, POLL, || 5);
        policy.authorize(0);
        let last = now.load(Ordering::Relaxed);
        policy.present_done(token, true, None);
        policy.settled();
        policy.flip(token, timeout, 0, |_, _| true);
        assert_eq!(now.load(Ordering::Relaxed) - last, want, "{case}");
    }
}

#[test]
fn another_present_s_done_leaves_the_present_being_made_its_plan_and_its_place_in_the_queue_for_the_screen() {
    // (case, it was queued for the screen, presents left to settle after its own done)
    let cases = [("not queued: settled at its own done", false, 0), ("queued: settled once shown, not at its own done", true, 1)];
    for (case, queued, unsettled) in cases {
        let (policy, _) = policy_at(1_000 * MS);
        let making = Making::new();
        let plan = Plan { target: Target { scanout: 7, not_before: 5 } };
        policy.authorize(0);
        making.start(5, Some(plan));
        if queued {
            making.queue();
        }
        // A queue released while it is being made drops a present of its own.
        making.done(&policy, 9, false, None);
        assert_eq!(making.plan(), Some(plan), "{case}: its plan");
        making.done(&policy, 5, true, None);
        assert_eq!(policy.state().unshown, unsettled, "{case}");
    }
}

#[test]
fn anti_lag_2_holds_frame_beginnings_only_on_a_card_that_offers_it_and_present_timed_does_otherwise() {
    use crate::settings::FrameStart::{AntiLag, Off, PresentTimed};
    // (case, the choice, the card offers Anti-Lag 2, what holds the frame beginnings)
    let cases = [
        ("off", Off, true, Off),
        ("present-timed", PresentTimed, false, PresentTimed),
        ("Anti-Lag 2 on a card that offers it", AntiLag, true, AntiLag),
        ("Anti-Lag 2 on a card without it: present-timed", AntiLag, false, PresentTimed),
    ];
    for (case, start, offered, want) in cases {
        assert_eq!(runs(start, offered), want, "{case}");
    }
}

#[test]
fn the_menu_s_choice_is_the_one_frame_beginnings_follow_from_then_on() {
    use crate::settings::FrameStart::{AntiLag, Off, PresentTimed};
    let (policy, _) = policy_at(0);
    for start in [Off, AntiLag, PresentTimed] {
        policy.set_live_start(start);
        assert_eq!(policy.frame_start(), start, "{start:?}");
    }
}
