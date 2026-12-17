//! When each frame is to reach the screen: a target refresh for each, from the presentation engine's feedback.
//!
//! A fixed refresh shows a frame only at the start of a refresh, and a rate of a whole number n of refreshes is even
//! only if every frame lands n refreshes after the one before. A timer alone drifts against the screen's clock and the
//! title's frames come with milliseconds of jitter, so each frame gets a target refresh on the screen's own grid, kept
//! from the feedback, the lead after it is authorised; it is presented "not before" three quarters of a refresh ahead
//! of that refresh, and the engine holds it until then. The next frame is authorised from the target before, not from
//! when it came, so a frame up to most of a refresh late costs nothing. A rate between whole numbers of refreshes goes
//! to the nearest refresh after its lead: a regular pattern rather than a random one. A variable refresh shows a frame
//! when it comes, so it gets no target: the hold where it is authorised paces it. A refresh reported fixed is found
//! variable when its frames land off its grid. No target on a fixed refresh under two refreshes a frame: the frames
//! queue on the timer alone there.
//!
//! No lock and no clock: the policy ([`super::Policy`]) owns one. Times are CLOCK_MONOTONIC nanoseconds.

/// Frames whose feedback is looked at for whether a refresh reported fixed varies.
const GRID_WINDOW: usize = 64;
/// Frames on their target in a row before the lead comes down.
const ON_TIME_BEFORE_SHORTER_LEAD: u32 = 120;
/// Frames on their target since the last a refresh late before the lead may come back down to the one it was late with.
const ON_TIME_BEFORE_FAILED_FORGOTTEN: u32 = 1_200;
/// Frames off the grid in a row before the grid is taken from the feedback anew.
const OUTLIERS_BEFORE_REGRID: u32 = 8;

/// The screen as the presentation engine tells it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Display {
    /// Its refresh in nanoseconds; 0 when not known (no targets: the timer alone).
    pub(crate) refresh: u64,
    pub(crate) variable: bool,
    /// What the swapchain shows on, its size: another size starts afresh.
    pub(crate) surface: u64,
}

/// When a frame is to start going out, and what the swapchain is given: the engine shows it on the first refresh at
/// or after `not_before`. Both 0: at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) scanout: u64,
    pub(crate) not_before: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Schedule {
    display: Display,
    /// A refresh's start: 0 until the first feedback.
    origin: u64,
    outliers: u32,
    lead: u64,
    on_time: u32,
    last_target: u64,
    /// The last plan's interval.
    interval: u64,
    /// The longest lead a frame went out a refresh late with, since [`ON_TIME_BEFORE_FAILED_FORGOTTEN`] were on time.
    failed_lead: u64,
    /// Frames on their target since the last a refresh late.
    since_failed: u32,
    off_grid: [bool; GRID_WINDOW],
    off_grid_count: u32,
    feedback_count: u64,
    found_variable: bool,
    aim_enabled: bool,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule {
            display: Display::default(),
            origin: 0,
            outliers: 0,
            lead: 0,
            on_time: 0,
            last_target: 0,
            interval: 0,
            failed_lead: 0,
            since_failed: 0,
            off_grid: [false; GRID_WINDOW],
            off_grid_count: 0,
            feedback_count: 0,
            found_variable: false,
            aim_enabled: true,
        }
    }
}

impl Schedule {
    /// A new swapchain's screen. One on the same surface keeps what the feedback found; a surface of another size
    /// starts afresh. The lead starts at half a refresh: a frame is presented once the one before is let go (three
    /// quarters of a refresh before its own refresh), so the engine never holds two.
    pub(crate) fn set_display(&mut self, display: Display) {
        let keep_found = self.found_variable
            && !display.variable
            && display.refresh == self.display.refresh
            && display.surface == self.display.surface;
        *self = Schedule { aim_enabled: self.aim_enabled, display, lead: display.refresh / 2, ..Schedule::default() };
        if keep_found {
            self.found_variable = true;
            self.display.variable = true;
        }
    }

    /// Without vsync, frames are paced by the timer alone, never snapped to whole refreshes.
    pub(crate) fn set_aim_enabled(&mut self, enabled: bool) {
        self.aim_enabled = enabled;
        if !enabled {
            self.last_target = 0;
        }
    }

    pub(crate) fn aim_enabled(&self) -> bool {
        self.aim_enabled
    }

    /// n when n refreshes are `interval` within a sixteenth of a refresh on a fixed refresh, and not shorter than it
    /// beyond rounding (a thousandth): the interval is the title's step floor, and a faster cadence runs its time fast.
    fn locked_refreshes(&self, interval: u64) -> u64 {
        let r = self.display.refresh;
        if !self.aim_enabled || r == 0 || self.display.variable {
            return 0;
        }
        let n = (interval + r / 2) / r;
        if n == 0 || n * r + interval / 1000 < interval {
            return 0;
        }
        if (n * r).abs_diff(interval) * 16 <= r { n } else { 0 }
    }

    /// The interval to pace at: n refreshes when locked ([`Schedule::locked_refreshes`]), else the one asked.
    pub(crate) fn cadence(&self, interval: u64) -> u64 {
        match self.locked_refreshes(interval) {
            0 => interval,
            n => n * self.display.refresh,
        }
    }

    /// Whether frames get a time to be shown at: on a fixed refresh at two refreshes a frame or more (less a
    /// sixteenth); under two, a queued targeted frame leaves the swapchain no free image. Never on a variable refresh,
    /// which shows a frame when it comes: a target the lead after it held every frame by the lead, which grew to its
    /// most (5 ms at 180 Hz), and cost 4 ms from a frame's beginning to its first pixel in spin at 30 fps.
    pub(crate) fn aim(&self, interval: u64) -> bool {
        let r = self.display.refresh;
        self.aim_enabled && r != 0 && !self.display.variable && interval * 16 >= 2 * r * 15
    }

    /// When the next present is to be authorised, or 0 to leave it to the timer: on a locked cadence, the lead before a
    /// point a quarter of a refresh into the slot n refreshes after the target before.
    pub(crate) fn next_deadline(&self, interval: u64) -> u64 {
        let n = self.locked_refreshes(interval);
        if n == 0 || self.origin == 0 || self.last_target == 0 {
            return 0;
        }
        let r = self.display.refresh;
        let point = self.last_target + n * r - r + r / 4;
        if point > self.lead { point - self.lead } else { 1 }
    }

    fn next_refresh_at_or_after(&self, t: u64) -> u64 {
        let r = i128::from(self.display.refresh);
        let d = i128::from(t) - i128::from(self.origin);
        let k = if d >= 0 { (d + r - 1) / r } else { -((-d) / r) };
        (i128::from(self.origin) + k * r).max(0) as u64
    }

    /// The target of a frame authorised at `at`. On a fixed refresh, the first refresh the lead after it, but at least
    /// n refreshes (a locked cadence) or one after the target before, less half a refresh for the grid's drift. Its
    /// `not_before` is three quarters of a refresh ahead of it: the engine shows it on the first refresh at or after
    /// that, its target even with the screen's refreshes up to a quarter of a refresh later than the grid or three
    /// quarters earlier.
    pub(crate) fn plan(&mut self, at: u64, interval: u64) -> Target {
        let r = self.display.refresh;
        self.interval = interval;
        if !self.aim(interval) || self.origin == 0 {
            return Target::default();
        }
        let mut slot = self.next_refresh_at_or_after(at + self.lead);
        if self.last_target != 0 {
            let step = match self.locked_refreshes(interval) {
                0 => r,
                n => n * r,
            };
            slot = slot.max(self.next_refresh_at_or_after(self.last_target + step - r / 2));
        }
        self.last_target = slot;
        Target { scanout: slot, not_before: slot - r + r / 4 }
    }

    /// A frame aimed at `scanout` (0: not aimed) started going out at `shown`. On a fixed refresh the grid follows the
    /// screen's clock: a small residue moves it a quarter of the way, eight large ones in a row take it from this
    /// frame; once a quarter of the last 64 frames landed off it by more than an eighth of a refresh, the refresh is
    /// taken as variable until the surface changes size (not back on frames that land on it: a variable screen shows
    /// those on whole refreshes too). A frame about a refresh after its target grows the lead half a refresh, to at
    /// most the interval less half a refresh (a longer one keeps more frames waiting than the swapchain has images);
    /// one later still was held up past any lead (a load, a long frame on the card) and leaves it. 120 on time in a row
    /// bring it down by half of what it is over the shortest it may come back to, at least an eighth of a refresh: half
    /// a refresh, or an eighth above a lead a frame was a refresh late with until 1,200 have been on time since.
    /// Without the 1,200, a load's late frames kept the lead at its most for the rest of a run.
    pub(crate) fn scanned_out(&mut self, scanout: u64, shown: u64) {
        let r = self.display.refresh;
        if r == 0 {
            return;
        }
        if !self.display.variable {
            if self.origin == 0 {
                self.origin = shown;
            } else {
                let r = r as i128;
                let mut residue = (i128::from(shown) - i128::from(self.origin)) % r;
                if residue >= r / 2 {
                    residue -= r;
                } else if residue < -(r / 2) {
                    residue += r;
                }
                let off = residue.abs() * 8 > r;
                let slot = &mut self.off_grid[(self.feedback_count % GRID_WINDOW as u64) as usize];
                self.off_grid_count = self.off_grid_count + u32::from(off) - u32::from(*slot);
                *slot = off;
                self.feedback_count += 1;
                if self.feedback_count >= GRID_WINDOW as u64 && !self.found_variable && self.off_grid_count as usize * 4 >= GRID_WINDOW {
                    self.found_variable = true;
                    self.display.variable = true;
                    self.last_target = 0;
                }
                if !off {
                    self.origin = (i128::from(self.origin) + residue / 4) as u64;
                    self.outliers = 0;
                } else {
                    self.outliers += 1;
                    if self.outliers >= OUTLIERS_BEFORE_REGRID {
                        self.origin = shown;
                        self.outliers = 0;
                    }
                }
            }
        }
        if scanout == 0 {
            return;
        }
        if shown > scanout + r / 2 {
            if shown <= scanout + r + r / 2 {
                self.failed_lead = self.failed_lead.max(self.lead);
                self.since_failed = 0;
                self.lead = (self.lead + r / 2).min((r / 2).max(self.interval.saturating_sub(r / 2)));
            }
            self.on_time = 0;
            return;
        }
        self.on_time += 1;
        self.since_failed = self.since_failed.saturating_add(1);
        if self.since_failed >= ON_TIME_BEFORE_FAILED_FORGOTTEN {
            self.failed_lead = 0;
        }
        if self.on_time >= ON_TIME_BEFORE_SHORTER_LEAD {
            let floor = if self.failed_lead == 0 { r / 2 } else { (r / 2).max(self.failed_lead + r / 8) };
            let step = (self.lead.saturating_sub(floor) / 2).max(r / 8);
            self.lead = self.lead.saturating_sub(step).max(floor).min(self.lead);
            self.on_time = 0;
        }
    }

    #[cfg(test)]
    pub(crate) fn lead(&self) -> u64 {
        self.lead
    }

    #[cfg(test)]
    pub(crate) fn origin(&self) -> u64 {
        self.origin
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R120: u64 = 8_333_333;
    const MS: u64 = 1_000_000;

    fn on(refresh: u64, variable: bool) -> Schedule {
        let mut s = Schedule::default();
        s.set_display(Display { refresh, variable, surface: 1 });
        s
    }

    #[test]
    fn the_cadence_locks_to_whole_refreshes_within_a_sixteenth_and_never_shorter_than_asked() {
        // (case, refresh, variable, interval, cadence)
        let cases = [
            ("30 fps on 120 Hz: four refreshes", R120, false, 33_333_334, 4 * R120),
            ("30 fps on 144 Hz, 4.8 refreshes: as asked", 6_944_444, false, 33_333_334, 33_333_334),
            ("60 fps on 118 Hz, two refreshes 0.28 ms longer, within a sixteenth: two", 8_474_576, false, 16_666_667, 2 * 8_474_576),
            ("60 fps on 116 Hz, past a sixteenth: as asked", 8_620_690, false, 16_666_667, 16_666_667),
            ("30 fps on 120.5 Hz, four refreshes 0.4% short: as asked", 8_298_755, false, 33_333_334, 33_333_334),
            ("a variable refresh: as asked", R120, true, 33_333_334, 33_333_334),
            ("no refresh known: as asked", 0, false, 33_333_334, 33_333_334),
        ];
        for (case, refresh, variable, interval, want) in cases {
            assert_eq!(on(refresh, variable).cadence(interval), want, "{case}");
        }
        let mut free = on(R120, false);
        free.set_aim_enabled(false);
        assert_eq!(free.cadence(33_333_334), 33_333_334, "without vsync: as asked");
    }

    #[test]
    fn frames_are_aimed_from_two_refreshes_on_a_fixed_screen_and_never_on_a_variable_one() {
        // (case, variable, interval, aimed)
        let cases = [
            ("fixed, two refreshes less a sixteenth", false, 2 * R120 * 15 / 16 + 1, true),
            ("fixed, just under that", false, 2 * R120 * 15 / 16 - 1, false),
            ("variable, four refreshes", true, 4 * R120, false),
        ];
        for (case, variable, interval, want) in cases {
            assert_eq!(on(R120, variable).aim(interval), want, "{case}");
        }
    }

    #[test]
    fn a_frame_targets_the_first_refresh_after_its_lead_and_at_least_a_cadence_after_the_target_before() {
        let origin = 1_000 * MS;
        let at = |k: u64| origin + k * R120;
        let interval = 33_333_334;
        let mut s = on(R120, false);
        s.scanned_out(0, origin);
        // The first frame, authorised 1 ms into a refresh: the first refresh past half a refresh on.
        let first = s.plan(at(10) + MS, interval);
        assert_eq!(first, Target { scanout: at(11), not_before: at(11) - R120 + R120 / 4 });
        assert_eq!(s.next_deadline(interval), at(11) + 3 * R120 + R120 / 4 - R120 / 2, "the next is authorised to make four refreshes on");
        // One authorised right after it still goes four refreshes on.
        assert_eq!(s.plan(at(11), interval).scanout, at(15));
        // One authorised late, past its slot: the first refresh its lead reaches.
        assert_eq!(s.plan(at(20) + MS, interval).scanout, at(21));
    }

    #[test]
    fn a_frame_a_refresh_late_grows_the_lead_half_a_refresh_and_one_held_up_longer_leaves_it() {
        // (case, first pixel after its target, the lead after)
        let cases = [
            ("half a refresh after: on time", R120 / 2, R120 / 2),
            ("a refresh after", R120, R120 / 2 * 2),
            ("two refreshes after: held up past any lead", 2 * R120, R120 / 2),
        ];
        for (case, after, lead) in cases {
            let mut s = on(R120, false);
            s.interval = 33_333_334;
            s.scanned_out(MS, MS + after);
            assert_eq!(s.lead(), lead, "{case}");
        }
        let mut s = on(R120, false);
        s.interval = 33_333_334;
        (0..9).for_each(|_| s.scanned_out(MS, MS + R120));
        assert_eq!(s.lead(), 33_333_334 - R120 / 2, "at most the interval less half a refresh");
    }

    #[test]
    fn after_a_load_the_lead_comes_down_fast_and_below_one_a_frame_was_late_with_only_once_1200_were_on_time() {
        let on_time = |s: &mut Schedule, n: u32| (0..n).for_each(|_| s.scanned_out(MS, MS));
        let mut s = on(R120, false);
        s.interval = 33_333_334;
        // A load: frames a refresh late, the lead to its most.
        (0..6).for_each(|_| s.scanned_out(MS, MS + R120));
        let (most, failed) = (s.lead(), s.lead() - R120 / 2);
        on_time(&mut s, 119);
        assert_eq!(s.lead(), most, "119 on time leave it");
        on_time(&mut s, 1);
        assert!(most - s.lead() > R120 / 8, "120 bring it down by half of what it is over the shortest it may come to, more than an eighth here");
        on_time(&mut s, 1_200 - 121);
        assert_eq!(s.lead(), failed + R120 / 8, "an eighth above the lead the last late frame had, until 1,200 were on time");
        on_time(&mut s, 1);
        assert!(s.lead() < failed, "then below it");
        on_time(&mut s, 8 * 120);
        assert_eq!(s.lead(), R120 / 2, "down to half a refresh");
        // One a refresh late there holds the lead above it again.
        s.scanned_out(MS, MS + R120);
        on_time(&mut s, 1_000);
        assert_eq!(s.lead(), R120 / 2 + R120 / 8, "an eighth above the half refresh a frame was late with");
    }

    #[test]
    fn a_refresh_reported_fixed_is_variable_once_a_quarter_of_64_frames_land_off_its_grid() {
        let off = R120 / 8 + 1;
        // (case, frames looked at, every fourth of the first this many off the grid, found variable)
        let cases = [("16 of 64 off", 64, 64, true), ("15 of 64", 64, 60, false), ("16 off of 63", 63, 64, false)];
        for (case, frames, offs_within, want) in cases {
            let mut s = on(R120, false);
            s.scanned_out(0, MS);
            for k in 0..frames {
                let t = MS + (k + 1) * 4 * R120;
                s.scanned_out(0, if k % 4 == 0 && k < offs_within { t + off } else { t });
            }
            assert_eq!(s.display.variable, want, "{case}");
        }
        let mut s = on(R120, false);
        s.scanned_out(0, MS);
        (0..64).for_each(|k| s.scanned_out(0, MS + (k + 1) * 4 * R120 + if k % 4 == 0 { off } else { 0 }));
        s.set_display(Display { refresh: R120, variable: false, surface: 1 });
        assert!(s.display.variable, "a new swapchain on the same surface keeps it");
        s.set_display(Display { refresh: R120, variable: false, surface: 2 });
        assert!(!s.display.variable, "a surface of another size starts afresh");
    }

    #[test]
    fn the_grid_follows_the_screen_a_quarter_of_a_small_residue_and_is_taken_anew_after_eight_large_ones() {
        let mut s = on(R120, false);
        s.scanned_out(0, MS);
        s.scanned_out(0, MS + 4 * R120 + 400_000);
        assert_eq!(s.origin(), MS + 100_000, "a quarter of a 0.4 ms residue");
        let far = MS + 3 * R120 / 8;
        (0..7).for_each(|k| s.scanned_out(0, far + k * R120));
        assert_eq!(s.origin(), MS + 100_000, "seven off the grid leave it");
        s.scanned_out(0, far + 7 * R120);
        assert_eq!(s.origin(), far + 7 * R120, "the eighth takes it from that frame");
    }
}
