//! The HUD's arithmetic: the frames of the last seconds, the figures read from them and the
//! graph's columns. No Vulkan.

use std::collections::VecDeque;

use pengvin_core::bench_stats::lows_from_sorted_intervals;

/// The graph's span and the percentiles' window.
pub(crate) const WINDOW_NS: u64 = 6_000_000_000;
/// The 0.1% low needs this many frames, more than the window holds below 167 fps, so frames older
/// than the window are kept until this many newer ones have come.
const LOW_01_FRAMES: usize = 1_000;
const MAX_DISPLAY_FRAME_NS: u64 = 4_000_000_000;
/// The graph's full height is the first of these that holds the 95th percentile with room to spare.
const CEILINGS: [f32; 10] = [8.33, 16.67, 33.33, 50.0, 66.67, 100.0, 200.0, 500.0, 1000.0, 4000.0];

#[derive(Default)]
pub(crate) struct Frames {
    /// When each frame ended, how long it took and, with frame generation, how many frames were
    /// shown in that time (generated ones included), oldest first: the window's frames and, while
    /// there are fewer than `LOW_01_FRAMES` of them, older ones up to that count.
    frames: VecDeque<(u64, u64, Option<u64>)>,
    last_ns: Option<u64>,
    last_shown: Option<u64>,
    ceiling_ms: f32,
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Times {
    /// Over the last half second.
    pub fps: f32,
    pub frame_ms: f32,
    /// The frames shown a second over the same half second, generated ones included; `None`
    /// without frame generation.
    pub shown_fps: Option<f32>,
    /// The rate over the window's slowest 1% of frames: their count over their summed time, so
    /// every stall in that tail counts in full and not only the one at its edge.
    pub low_fps: f32,
    /// The same over the slowest 0.1% of the window's frames, or of the last `LOW_01_FRAMES` when
    /// the window holds fewer; 0 until that many frames have come.
    pub low_01_fps: f32,
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    pub ceiling_ms: f32,
}

impl Frames {
    /// A frame was presented at `now_ns`, on any monotonic clock. `shown` is the running count of
    /// frames frame generation has shown, `None` without it.
    pub(crate) fn frame(&mut self, now_ns: u64, shown: Option<u64>) {
        if let Some(last) = self.last_ns.filter(|&last| now_ns > last) {
            let shown_since = shown.zip(self.last_shown).map(|(now, last)| now.saturating_sub(last));
            self.frames.push_back((now_ns, now_ns - last, shown_since));
        }
        (self.last_ns, self.last_shown) = (Some(now_ns), shown);
        while self.frames.len() > LOW_01_FRAMES
            && self.frames.front().is_some_and(|&(end, _, _)| now_ns - end >= WINDOW_NS)
        {
            self.frames.pop_front();
        }
    }

    /// The frames that ended within the window.
    fn window(&self) -> impl DoubleEndedIterator<Item = &(u64, u64, Option<u64>)> {
        let start = self.last_ns.map_or(0, |last| {
            self.frames.partition_point(|&(end, _, _)| last - end >= WINDOW_NS)
        });
        self.frames.range(start..)
    }

    pub(crate) fn times(&mut self) -> Times {
        let mut t = Times::default();
        let (mut recent_ns, mut recent, mut shown) = (0u64, 0u64, Some(0u64));
        for &(_, ns, shown_since) in self.window().rev() {
            if recent_ns >= 500_000_000 && recent >= 2 {
                break;
            }
            recent_ns += ns.min(MAX_DISPLAY_FRAME_NS);
            recent += 1;
            shown = shown.zip(shown_since).map(|(a, b)| a + b);
        }
        if recent_ns > 0 {
            t.fps = (recent as f64 * 1e9 / recent_ns as f64) as f32;
            t.frame_ms = (recent_ns as f64 * 1e-6 / recent as f64) as f32;
            t.shown_fps = shown.map(|shown| (shown as f64 * 1e9 / recent_ns as f64) as f32);
        }
        let mut sorted: Vec<u64> = self.window().map(|&(_, ns, _)| ns).collect();
        sorted.sort_unstable();
        let Some(&max) = sorted.last() else {
            self.ceiling_ms = CEILINGS[2];
            t.ceiling_ms = self.ceiling_ms;
            return t;
        };
        let display_ms = |ns: u64| ns.min(MAX_DISPLAY_FRAME_NS) as f32 * 1e-6;
        let at = |q: f64| {
            let index = (q * sorted.len() as f64) as usize;
            display_ms(sorted[index.min(sorted.len() - 1)])
        };
        (t.p50_ms, t.p95_ms, t.p99_ms, t.max_ms) = (at(0.50), at(0.95), at(0.99), display_ms(max));
        let (low_fps, mut low_01_fps) = lows_from_sorted_intervals(&sorted);
        if sorted.len() < self.frames.len() {
            let mut all: Vec<u64> = self.frames.iter().map(|&(_, ns, _)| ns).collect();
            all.sort_unstable();
            low_01_fps = lows_from_sorted_intervals(&all).1;
        }
        (t.low_fps, t.low_01_fps) = (
            low_fps.unwrap_or_default() as f32,
            low_01_fps.unwrap_or_default() as f32,
        );
        // The ceiling rises as soon as the frames need it and falls only once they are well clear of
        // the lower one, so a rate on the edge of two scales does not make the graph jump.
        let (rise, fall) = (ceiling_for(t.p95_ms * 1.15), ceiling_for(t.p95_ms * 1.4));
        self.ceiling_ms = if self.ceiling_ms <= 0.0 || rise > self.ceiling_ms {
            rise
        } else {
            self.ceiling_ms.min(fall)
        };
        t.ceiling_ms = self.ceiling_ms;
        t
    }

    /// `n` columns over the window, newest last: each is the longest frame (ns) that overlaps its
    /// slice of time, so a stall is as wide as it lasted. Slices are fixed in time, so the graph
    /// scrolls by whole columns.
    pub(crate) fn columns(&self, n: usize) -> Vec<u64> {
        let mut columns = vec![0u64; n];
        let (Some(last), true) = (self.last_ns, n > 0) else {
            return columns;
        };
        let slice = (WINDOW_NS / n as u64).max(1);
        let newest = last.saturating_sub(1) / slice;
        let oldest = (newest + 1).saturating_sub(n as u64);
        for &(end, ns, _) in self.window() {
            let ns = ns.min(MAX_DISPLAY_FRAME_NS);
            let first = (end.saturating_sub(ns) / slice).max(oldest);
            for i in first..=(end.saturating_sub(1) / slice).min(newest) {
                let at = n - 1 - (newest - i) as usize;
                columns[at] = columns[at].max(ns);
            }
        }
        columns
    }
}

fn ceiling_for(ms: f32) -> f32 {
    CEILINGS.iter().copied().find(|&c| c >= ms).unwrap_or(CEILINGS[CEILINGS.len() - 1])
}

#[cfg(test)]
mod tests {
    use pengvin_core::bench_stats::summarize_intervals;

    use super::*;

    const MS: u64 = 1_000_000;

    fn at(durations_ms: &[u64]) -> Frames {
        let mut f = Frames::default();
        let mut now = 1000 * MS;
        f.frame(now, None);
        for &d in durations_ms {
            now += d * MS;
            f.frame(now, None);
        }
        f
    }

    #[test]
    fn a_steady_rate_reads_as_itself() {
        let t = at(&[20; 200]).times();
        assert_eq!((t.fps.round(), t.frame_ms.round(), t.p99_ms.round(), t.low_fps.round()), (50.0, 20.0, 20.0, 50.0));
        assert_eq!(t.ceiling_ms, 33.33);
    }

    #[test]
    fn one_stall_shows_in_the_max_and_not_in_the_median() {
        let mut durations = [10u64; 99].to_vec();
        durations.push(200);
        let t = at(&durations).times();
        assert_eq!((t.p50_ms.round(), t.max_ms.round()), (10.0, 200.0));
    }

    #[test]
    fn f3_and_benchmark_lows_include_stalls_beyond_the_percentile_rank() {
        for (slowest_ms, expected_low) in [(40, 25.0), (200, 8.333_333), (4_100, 0.483_091_8)] {
            let mut durations = [5; 200];
            durations[0] = 40;
            durations[100] = slowest_ms;

            let times = at(&durations).times();
            let report = summarize_intervals(durations.map(|ms| ms * MS)).unwrap();

            // MangoHud picks the second-slowest frame (40 ms) in every case.
            assert_eq!(1000.0 / times.p99_ms, 25.0, "{slowest_ms} ms");
            assert_eq!(times.low_fps, expected_low, "{slowest_ms} ms");
            assert_eq!(times.low_fps, report.low_1_percent_fps.unwrap() as f32);
        }
    }

    #[test]
    fn the_lows_average_their_whole_tail() {
        // 1000 frames in 4.64 s: 985 of 4 ms, 10 of 20 ms, 5 stalls of 100 ms. The 99th percentile
        // alone reads 20 ms (50 fps); the slowest 1% hold all five stalls, the slowest 0.1% one.
        let mut durations = vec![4u64; 985];
        durations.extend([20; 10]);
        durations.extend([100; 5]);
        let t = at(&durations).times();
        assert_eq!(t.p99_ms.round(), 20.0);
        assert_eq!((t.low_fps.round(), t.low_01_fps.round()), (17.0, 10.0));
    }

    #[test]
    fn frame_generation_reads_beside_the_titles_rate() {
        // 30 frames of 20 ms (50 fps), each followed by two shown; the count starts mid-run.
        let mut f = Frames::default();
        let mut now = 1000 * MS;
        for i in 0..=30u64 {
            f.frame(now, Some(9000 + 2 * i));
            now += 20 * MS;
        }
        let t = f.times();
        assert_eq!((t.fps.round(), t.shown_fps.map(f32::round)), (50.0, Some(100.0)));
        // Frame generation stops: the next frames carry no count, and the half second holds none.
        for _ in 0..30 {
            f.frame(now, None);
            now += 20 * MS;
        }
        assert_eq!(f.times().shown_fps, None);
        assert_eq!(at(&[20; 60]).times().shown_fps, None);
    }

    #[test]
    fn the_point_one_percent_low_reads_below_167_fps() {
        // At 60 fps the window holds 353 frames, too few for a 0.1% low on their own: it reads the
        // last 1000 frames. The stall is older than the window but within them.
        let mut durations = vec![17u64; 1200];
        durations[300] = 50;
        let t = at(&durations).times();
        assert_eq!((t.low_01_fps.round(), t.max_ms.round()), (20.0, 17.0));
        // 200 frames later the stall has left the last 1000.
        durations.extend([17u64; 200]);
        assert_eq!(at(&durations).times().low_01_fps.round(), 59.0);
    }

    #[test]
    fn the_point_one_percent_low_waits_for_a_thousand_frames() {
        assert_eq!(at(&[7; 999]).times().low_01_fps, 0.0);
        assert_eq!(at(&[7; 1000]).times().low_01_fps.round(), 143.0);
    }

    #[test]
    fn frames_older_than_the_window_are_dropped() {
        let mut durations = vec![100u64];
        durations.extend([10u64; 700]);
        assert_eq!(at(&durations).times().max_ms.round(), 10.0);
    }

    #[test]
    fn a_stall_is_as_wide_as_it_lasted() {
        let columns = at(&[3000, 3000]).columns(6);
        assert_eq!(columns, vec![3000 * MS; 6]);
        let columns = at(&[100, 1000]).columns(60);
        assert_eq!(columns.iter().filter(|&&c| c == 1000 * MS).count(), 10);
    }
}
