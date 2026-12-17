//! Frame statistics over the measured flight, as the contract defines them.

use pengvin_core::bench_stats::{self, FrameSample, Summary};
use serde::Serialize;

use super::{
    Error, EventKind, Evidence, MonotonicNs, PresentId, PresentOutcome, PresentWork, Segment,
    Statistics,
};

/// The longest intervals a report names beside the summary.
const WORST_FRAMES: usize = 10;

pub(crate) type Window = (MonotonicNs, MonotonicNs);

fn inside((start, end): Window, at: MonotonicNs) -> bool {
    start <= at && at < end
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Windows {
    pub warmup: Window,
    pub measured: Window,
    pub cooldown: Window,
}

const BOUNDARIES: [(bool, Segment); 6] = [
    (true, Segment::Warmup),
    (false, Segment::Warmup),
    (true, Segment::Measured),
    (false, Segment::Measured),
    (true, Segment::Cooldown),
    (false, Segment::Cooldown),
];

/// The three segments in contract order, or `None` when a boundary is missing or out of order.
pub(crate) fn windows(evidence: &Evidence) -> Option<Windows> {
    let mut at = [MonotonicNs(0); BOUNDARIES.len()];
    let mut found = 0;
    for event in &evidence.events {
        let (started, segment) = match event.kind {
            EventKind::SegmentStarted { segment } => (true, segment),
            EventKind::SegmentEnded { segment } => (false, segment),
            _ => continue,
        };
        if BOUNDARIES.get(found)? != &(started, segment) {
            return None;
        }
        at[found] = event.at_ns;
        found += 1;
    }
    if found != BOUNDARIES.len() {
        return None;
    }
    let [w0, w1, m0, m1, c0, c1] = at;
    let ordered = w0 < w1 && w1 <= m0 && m0 < m1 && m1 <= c0 && c0 < c1;
    ordered.then_some(Windows {
        warmup: (w0, w1),
        measured: (m0, m1),
        cooldown: (c0, c1),
    })
}

pub(crate) fn measured_window(evidence: &Evidence) -> Option<Window> {
    segment_window(evidence, Segment::Measured)
}

pub(crate) fn segment_window(evidence: &Evidence, wanted: Segment) -> Option<Window> {
    let bounds = evidence.events.iter().filter_map(|event| {
        let (segment, started) = match event.kind {
            EventKind::SegmentStarted { segment } => (segment, true),
            EventKind::SegmentEnded { segment } => (segment, false),
            _ => return None,
        };
        Some(bench_stats::SegmentBoundary {
            segment: core_segment(segment),
            at_ns: event.at_ns.0,
            started,
        })
    });
    let window = bench_stats::segment_window(bounds, core_segment(wanted))?;
    Some((MonotonicNs(window.start_ns), MonotonicNs(window.end_ns)))
}

/// Intervals between adjacent accepted presents with adjacent IDs, both timestamps in `window`.
pub(crate) fn intervals(evidence: &Evidence, window: Window) -> Vec<u64> {
    frames(evidence, Segment::Measured, window)
        .map(|(frame, _)| frame.interval_ns)
        .collect()
}

fn frames(
    evidence: &Evidence,
    segment: Segment,
    (start, end): Window,
) -> impl Iterator<Item = (Frame, super::PresentTiming)> {
    let presents = evidence.events.iter().filter_map(|event| {
        let EventKind::Present {
            present_id,
            outcome,
            work,
            timing,
        } = event.kind
        else {
            return None;
        };
        Some((
            bench_stats::Present {
                id: present_id.0,
                at_ns: event.at_ns.0,
                accepted: outcome == PresentOutcome::Accepted,
            },
            (work, timing),
        ))
    });
    let window = bench_stats::SegmentWindow {
        segment: core_segment(segment),
        start_ns: start.0,
        end_ns: end.0,
    };
    bench_stats::frame_intervals(presents, window).map(|(interval, (work, timing))| {
        (
            Frame {
                present_id: PresentId(interval.present_id),
                at_ns: MonotonicNs(interval.at_ns),
                interval_ns: interval.frame_ns,
                work,
            },
            timing,
        )
    })
}

fn core_segment(segment: Segment) -> bench_stats::Segment {
    match segment {
        Segment::Warmup => bench_stats::Segment::Warmup,
        Segment::Measured => bench_stats::Segment::Measured,
        Segment::Cooldown => bench_stats::Segment::Cooldown,
    }
}

impl Frame {
    fn sample(self, timing: super::PresentTiming, segment: bench_stats::Segment) -> FrameSample {
        FrameSample {
            at_ns: self.at_ns.0,
            frame_ns: self.interval_ns,
            cpu_busy_ns: timing.cpu_busy_ns,
            gpu_busy_ns: timing.gpu_busy_ns,
            segment,
            compiles: self.work.map(|work| work.urgent_compiles),
            links: self.work.map(|work| work.urgent_links),
            hold_ns: self.work.map(|work| work.hold_ns),
        }
    }
}

pub(crate) fn summarize(evidence: &Evidence) -> Result<Option<Statistics>, Error> {
    if super::validity::evaluate(evidence)? != super::Verdict::Yes {
        return Ok(None);
    }
    let windows = windows(evidence).ok_or_else(incomplete)?;
    let intervals = intervals(evidence, windows.measured);
    let (ram, vram) = peaks(evidence, windows.measured);
    let statistics = bench_stats::summarize_intervals(intervals)
        .map(|summary| statistics(summary, ram, vram))
        .ok_or_else(|| Error::InvalidEvidence("no measured frame intervals to summarize".into()))?;
    Ok(Some(statistics))
}

/// One segment's frame times, for reports and diagnosis beyond the published summary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct SegmentSummary {
    pub segment: Segment,
    pub statistics: Option<Statistics>,
    pub stutter_count: Option<u64>,
    pub present_attempts: u64,
    pub work_samples: u64,
    pub observed_work: Option<PresentWork>,
    pub worst_frames: Vec<Frame>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct Frame {
    pub present_id: PresentId,
    pub at_ns: MonotonicNs,
    pub interval_ns: u64,
    pub work: Option<PresentWork>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Diagnosis {
    pub segments: Vec<SegmentSummary>,
    pub reported_lost_events: Option<u64>,
}

pub(crate) fn diagnose(evidence: &Evidence) -> Diagnosis {
    Diagnosis {
        segments: per_segment(evidence),
        reported_lost_events: evidence
            .events
            .iter()
            .rev()
            .find_map(|event| match event.kind {
                EventKind::Flush { lost_events, .. } => Some(lost_events),
                _ => None,
            }),
    }
}

pub(crate) fn per_segment(evidence: &Evidence) -> Vec<SegmentSummary> {
    [Segment::Warmup, Segment::Measured, Segment::Cooldown]
        .into_iter()
        .filter_map(|segment| {
            let window = segment_window(evidence, segment)?;
            Some(segment_summary(evidence, segment, window))
        })
        .collect()
}

fn segment_summary(evidence: &Evidence, segment: Segment, window: Window) -> SegmentSummary {
    let mut frames: Vec<_> = frames(evidence, segment, window).collect();
    let core_segment = core_segment(segment);
    let samples: Vec<_> = frames
        .iter()
        .map(|&(frame, timing)| frame.sample(timing, core_segment))
        .collect();
    frames.sort_unstable_by_key(|(frame, _)| {
        (frame.interval_ns, std::cmp::Reverse(frame.present_id.0))
    });
    let (ram, vram) = peaks(evidence, window);
    let stats = bench_stats::segment_stats(&samples, core_segment);
    let stutter_count = stats.as_ref().map(|stats| stats.hitches.len() as u64);
    let statistics = stats.map(|stats| statistics(stats.summary, ram, vram));
    let mut present_attempts = 0;
    let mut work_samples = 0;
    let mut observed_work = PresentWork {
        draws: 0,
        urgent_compiles: 0,
        urgent_links: 0,
        hold_ns: 0,
    };
    for event in &evidence.events {
        if let EventKind::Present { work, .. } = event.kind
            && inside(window, event.at_ns)
        {
            present_attempts += 1;
            if let Some(work) = work {
                work_samples += 1;
                observed_work.draws = observed_work.draws.saturating_add(work.draws);
                observed_work.urgent_compiles = observed_work
                    .urgent_compiles
                    .saturating_add(work.urgent_compiles);
                observed_work.urgent_links =
                    observed_work.urgent_links.saturating_add(work.urgent_links);
                observed_work.hold_ns = observed_work.hold_ns.saturating_add(work.hold_ns);
            }
        }
    }
    SegmentSummary {
        segment,
        statistics,
        stutter_count,
        present_attempts,
        work_samples,
        observed_work: (work_samples > 0).then_some(observed_work),
        worst_frames: frames
            .into_iter()
            .rev()
            .take(WORST_FRAMES)
            .map(|(frame, _)| frame)
            .collect(),
    }
}

fn incomplete() -> Error {
    Error::InvalidEvidence("the segment boundaries are missing or out of order".into())
}

fn peaks(evidence: &Evidence, (start, end): Window) -> (Option<u64>, Option<u64>) {
    let mut ram = None;
    let mut vram = None;
    for event in &evidence.events {
        if let EventKind::Resources {
            ram_bytes,
            vram_bytes,
        } = event.kind
            && start.0 <= event.at_ns.0
            && event.at_ns.0 < end.0
        {
            ram = ram.max(ram_bytes);
            vram = vram.max(vram_bytes);
        }
    }
    (ram, vram)
}

fn statistics(summary: Summary, ram_bytes: Option<u64>, vram_bytes: Option<u64>) -> Statistics {
    Statistics {
        interval_count: summary.interval_count,
        mean_fps: summary.mean_fps,
        low_1_percent_fps: summary.low_1_percent_fps,
        low_0_1_percent_fps: summary.low_0_1_percent_fps,
        median_frame_ms: summary.median_frame_ms,
        p99_frame_ms: summary.p99_frame_ms,
        p999_frame_ms: summary.p999_frame_ms,
        max_frame_ms: summary.max_frame_ms,
        sampled_peak_ram_bytes: ram_bytes,
        sampled_peak_vram_bytes: vram_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixture::{complete_run, golden_intervals_ms, wall_ms};
    use super::{per_segment, summarize, windows};
    use crate::benchmark::validity::evaluate;
    use crate::benchmark::{EventKind, Evidence, PresentOutcome, Reason, Segment, Verdict};

    fn statistics(evidence: &Evidence) -> crate::benchmark::Statistics {
        summarize(evidence)
            .expect("evaluation is infallible")
            .expect("a yes report carries statistics")
    }

    #[test]
    fn report_averages_the_slowest_frame_times() {
        let evidence = complete_run(&golden_intervals_ms());
        let (start, end) = super::measured_window(&evidence).unwrap();
        assert_eq!((start.0, end.0), (1_000_000_000, 18_706_000_000));
        let statistics = statistics(&evidence);
        assert_eq!(statistics.interval_count, 1_000);
        assert!((statistics.mean_fps - 56.481_219_994_351_875).abs() < 1e-9);
        assert!(
            (statistics.low_1_percent_fps.expect("1% low") - 7.299_270_072_992_701).abs() < 1e-9
        );
        let low = statistics.low_0_1_percent_fps.expect("0.1% low");
        assert!((low - 3.333_333_333_333_333_5).abs() < 1e-9);
        assert_eq!(statistics.median_frame_ms, 17.0);
        assert_eq!(statistics.p99_frame_ms, Some(17.0));
        assert_eq!(statistics.p999_frame_ms, Some(220.0));
        assert_eq!(statistics.max_frame_ms, 300.0);
    }

    #[test]
    fn sampled_peaks_ignore_samples_outside_the_measured_segment() {
        let statistics = statistics(&complete_run(&wall_ms(8)));
        assert_eq!(statistics.sampled_peak_ram_bytes, Some(2 << 30));
        assert_eq!(statistics.sampled_peak_vram_bytes, Some(3 << 30));
    }

    #[test]
    fn short_runs_withhold_lows_and_high_percentiles() {
        let cases = [
            (99, None, None, None, None),
            (100, Some(1000.0 / 99.0), None, Some(99.0), None),
            (999, Some(1000.0 / 99.0), None, Some(99.0), None),
            (
                1_000,
                Some(1000.0 / 99.0),
                Some(1000.0 / 99.0),
                Some(99.0),
                Some(99.0),
            ),
        ];
        for (count, low_1, low_0_1, p99, p999) in cases {
            let statistics = statistics(&complete_run(&vec![99u32; count]));
            assert_eq!(statistics.low_1_percent_fps, low_1, "1% low at {count}");
            assert_eq!(
                statistics.low_0_1_percent_fps, low_0_1,
                "0.1% low at {count}"
            );
            assert_eq!(statistics.p99_frame_ms, p99, "p99 at {count}");
            assert_eq!(statistics.p999_frame_ms, p999, "p99.9 at {count}");
        }
    }

    #[test]
    fn a_rejected_present_ends_the_stretch_of_intervals() {
        let mut evidence = complete_run(&wall_ms(8));
        for event in &mut evidence.events {
            if let EventKind::Present {
                present_id,
                outcome,
                ..
            } = &mut event.kind
                && present_id.0 == 4
            {
                *outcome = PresentOutcome::Rejected;
            }
        }
        let measured = windows(&evidence).expect("segments").measured;
        assert_eq!(super::intervals(&evidence, measured).len(), 6);
    }

    #[test]
    fn statistics_are_published_only_for_a_yes_verdict() {
        let mut evidence = complete_run(&wall_ms(8));
        evidence
            .events
            .retain(|event| !matches!(event.kind, EventKind::RunEnded { .. }));
        assert_eq!(
            summarize(&evidence).expect("evaluation is infallible"),
            None
        );
        assert_ne!(
            evaluate(&evidence).expect("evaluation is infallible"),
            Verdict::Yes
        );
    }

    #[test]
    fn per_segment_summary_counts_hitches_and_worst_frames() {
        let summaries = per_segment(&complete_run(&[16, 16, 16, 16, 200]));
        let measured = summaries
            .iter()
            .find(|summary| summary.segment == Segment::Measured)
            .expect("the measured segment");
        let statistics = measured.statistics.as_ref().unwrap();
        assert_eq!(statistics.interval_count, 5);
        assert_eq!(statistics.max_frame_ms, 200.0);
        assert_eq!(measured.stutter_count, Some(1));
        assert_eq!(
            measured
                .worst_frames
                .iter()
                .map(|frame| frame.interval_ns)
                .collect::<Vec<_>>(),
            vec![200_000_000, 16_000_000, 16_000_000, 16_000_000, 16_000_000]
        );
    }

    #[test]
    fn malformed_segments_invalidate_the_run() {
        type Change = fn(&mut Evidence);
        let cases: [(&str, Change, bool); 3] = [
            ("a missing end", no_measured_end, true),
            ("reversed measured", swap_measured, true),
            ("an empty warmup", empty_warmup, false),
        ];
        for (name, change, missing_work) in cases {
            let mut evidence = complete_run(&wall_ms(8));
            change(&mut evidence);
            assert!(windows(&evidence).is_none(), "case {name}");
            let mut reasons = vec![Reason::InvalidSegments];
            reasons.extend(missing_work.then_some(Reason::MissingUrgentCompiles));
            assert_eq!(
                evaluate(&evidence).expect("evaluation is infallible"),
                Verdict::No { reasons },
                "case {name}"
            );
        }
    }

    fn no_measured_end(evidence: &mut Evidence) {
        evidence.events.retain(|event| {
            !matches!(
                event.kind,
                EventKind::SegmentEnded {
                    segment: Segment::Measured
                }
            )
        });
        for (index, event) in evidence.events.iter_mut().enumerate() {
            event.seq = index as u64 + 1;
        }
    }

    fn empty_warmup(evidence: &mut Evidence) {
        for event in &mut evidence.events {
            if matches!(
                event.kind,
                EventKind::SegmentEnded {
                    segment: Segment::Warmup
                }
            ) {
                event.at_ns.0 = 0;
            }
        }
    }

    fn measured_boundaries(evidence: &mut Evidence) -> [&mut u64; 2] {
        let mut found = Vec::new();
        for event in &mut evidence.events {
            if matches!(
                event.kind,
                EventKind::SegmentStarted {
                    segment: Segment::Measured
                } | EventKind::SegmentEnded {
                    segment: Segment::Measured
                }
            ) {
                found.push(&mut event.at_ns.0);
            }
        }
        found.try_into().expect("a measured start and end")
    }

    fn swap_measured(evidence: &mut Evidence) {
        let [start, end] = measured_boundaries(evidence);
        std::mem::swap(start, end);
    }
}

#[cfg(test)]
pub(crate) mod test_fixture {
    use super::super::{
        CacheState, Clock, Event, EventKind, Evidence, FlushOutcome, Gtt, MonotonicNs, PresentId,
        PresentOutcome, PresentWork, Provenance, Requirements, RouteHash, RouteQualification,
        RunChecks, RunId, RunOutcome, Segment, provenance,
    };

    pub(crate) const MEASURED_START: u64 = 1_000_000_000;

    /// Frame times with ten stalls of different lengths among 1,000 intervals.
    pub(crate) fn golden_intervals_ms() -> Vec<u32> {
        let mut intervals = Vec::with_capacity(1_000);
        for _ in 0..495 {
            intervals.extend_from_slice(&[16, 17]);
        }
        intervals.extend_from_slice(&[60, 70, 80, 90, 100, 120, 150, 180, 220, 300]);
        intervals
    }

    pub(crate) fn wall_ms(count: usize) -> Vec<u32> {
        (0..count)
            .map(|index| if index % 5 == 0 { 20 } else { 16 })
            .collect()
    }

    fn started(segment: Segment) -> EventKind {
        EventKind::SegmentStarted { segment }
    }

    fn ended(segment: Segment) -> EventKind {
        EventKind::SegmentEnded { segment }
    }

    fn present(id: u64, outcome: PresentOutcome) -> EventKind {
        EventKind::Present {
            present_id: PresentId(id),
            outcome,
            work: Some(PresentWork {
                draws: 0,
                urgent_compiles: 0,
                urgent_links: 0,
                hold_ns: 0,
            }),
            timing: super::super::PresentTiming {
                hud_cpu_present_ns: Some(12),
                hud_gpu_compose_ns: Some(17),
                ..Default::default()
            },
        }
    }

    fn resources(ram: u64, vram: u64) -> EventKind {
        EventKind::Resources {
            ram_bytes: Some(ram),
            vram_bytes: Some(vram),
        }
    }

    /// A complete, eligible run: full route, no retakes, present progress, and every provenance field.
    pub(crate) fn complete_run(intervals_ms: &[u32]) -> Evidence {
        let mut events = vec![
            (0, started(Segment::Warmup)),
            (0, resources(9 << 30, 9 << 30)),
            (0, present(1, PresentOutcome::Rejected)),
            (MEASURED_START, ended(Segment::Warmup)),
            (MEASURED_START, started(Segment::Measured)),
        ];
        let mut at = MEASURED_START;
        events.push((at, present(2, PresentOutcome::Accepted)));
        events.push((at, resources(2 << 30, 3 << 30)));
        for (index, millis) in intervals_ms.iter().enumerate() {
            at += u64::from(*millis) * 1_000_000;
            events.push((at, present(index as u64 + 3, PresentOutcome::Accepted)));
        }
        events.push((at + 1_000_000, ended(Segment::Measured)));
        events.push((at + 1_000_000, started(Segment::Cooldown)));
        events.push((at + 2_000_000, resources(9 << 30, 9 << 30)));
        events.push((at + 2_000_000, ended(Segment::Cooldown)));
        events.push((
            at + 2_000_000,
            EventKind::HudRun {
                levels: vec![super::super::HudLevel {
                    at_ns: MEASURED_START,
                    level: pengvin_core::hud::Level::Ultra,
                }],
                sampler: Some(vec![super::super::HudSamplerSpan {
                    start_ns: MEASURED_START,
                    end_ns: MEASURED_START + 525,
                }]),
            },
        ));
        events.push((
            at + 3_000_000,
            EventKind::RunEnded {
                outcome: RunOutcome::Completed,
            },
        ));
        events.push((
            at + 4_000_000,
            EventKind::Flush {
                outcome: FlushOutcome::Complete,
                lost_events: 0,
            },
        ));
        let route_hash = RouteHash(pengvin_loader::script_hook::builtin_benchmark_route_hash());
        Evidence {
            run_id: RunId("fixture".into()),
            route_hash: Some(route_hash.clone()),
            clock: Clock::Monotonic,
            launch_snapshot: Some(provenance::sanitize_snapshot(
                RunId("fixture".into()),
                [],
                [],
            )),
            checks: RunChecks {
                instruments_off: Some(true),
                card_faults: Some(0),
                peak_psi_some_avg10: Some(5.0),
                peak_vram_percent: Some(98.0),
                peak_gtt: Some(Gtt::Measured { percent: 90.0 }),
                display_changed: Some(false),
            },
            provenance: Provenance {
                pengvin_revision: Some("fixture".into()),
                pengvin_dirty: Some(false),
                title_build_id: Some("fixture".into()),
                cpu: Some("fixture".into()),
                gpu: Some("fixture".into()),
                driver: Some("fixture".into()),
                kernel_release: Some("fixture".into()),
                cache: Some(CacheState::Cold),
                shader_object_cache: None,
                render_extent_px: Some([1920, 1080]),
                output_extent_px: Some([1920, 1080]),
                upscaler: Some("off".into()),
                frame_generation: Some(false),
            },
            requirements: Requirements {
                route_hash,
                qualification: RouteQualification::OfflineCertified {
                    offline_report_digest: crate::run::session::offline_report_digest(),
                },
            },
            events: events
                .into_iter()
                .enumerate()
                .map(|(index, (at_ns, kind))| Event {
                    seq: index as u64 + 1,
                    at_ns: MonotonicNs(at_ns),
                    kind,
                })
                .collect(),
        }
    }
}
