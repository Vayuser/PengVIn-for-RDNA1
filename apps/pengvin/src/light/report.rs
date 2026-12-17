use std::fmt;

use pengvin_core::bench_stats::summarize_intervals;
use pengvin_gpu::light::{Stage, Timing};
use serde::Serialize;

use super::{Capture, SECOND};

#[derive(Default, Serialize)]
pub struct Report {
    pub headline: String,
    pub evidence: String,
    pub confidence: String,
    pub fps: Option<f64>,
    pub p99_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub hitches: usize,
    pub facts: Vec<(&'static str, String)>,
    pub settings: Vec<(&'static str, String)>,
}

impl fmt::Display for Report {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{}", self.headline)?;
        if !self.evidence.is_empty() {
            writeln!(out, "{}", self.evidence)?;
        }
        if !self.confidence.is_empty() {
            writeln!(out, "Confidence: {}", self.confidence)?;
        }
        if let Some(fps) = self.fps {
            writeln!(out, "Native FPS: {fps:.1}")?;
        }
        if let Some(ms) = self.p99_ms {
            writeln!(out, "P99: {ms:.2} ms")?;
        }
        if let Some(ms) = self.max_ms {
            writeln!(out, "Worst frame: {ms:.2} ms")?;
        }
        writeln!(out, "Hitches: {}", self.hitches)?;
        for (label, value) in self.facts.iter().chain(&self.settings) {
            writeln!(out, "{label}: {value}")?;
        }
        Ok(())
    }
}

fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values.fold((0., 0u64), |(sum, n), v| (sum + v, n + 1));
    (n > 0).then(|| sum / n as f64)
}

impl Capture {
    pub fn intervals(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.frames
            .iter()
            .zip(self.frames.iter().skip(1))
            .map(|(a, b)| (b.at_us, b.at_us.saturating_sub(a.at_us)))
    }

    pub fn report(&self) -> Report {
        let mut report = Report {
            headline: "Not enough frames".into(),
            ..Report::default()
        };
        let Some(summary) =
            summarize_intervals(self.intervals().map(|(_, us)| us.saturating_mul(1000)))
        else {
            return report;
        };
        report.fps = Some(summary.mean_fps);
        report.max_ms = Some(summary.max_frame_ms);
        report.p99_ms = summary.p99_frame_ms;
        let threshold = (2. * summary.median_frame_ms).max(summary.median_frame_ms + 8.);
        report.hitches = self
            .intervals()
            .filter(|(_, us)| *us as f64 > threshold * 1000.)
            .count();
        let first = &self.frames[0];
        let last = &self.frames[self.frames.len() - 1];
        let duration = last.at_us.saturating_sub(first.at_us);
        let third = duration / 3;
        let fps = |a, b| {
            mean(
                self.intervals()
                    .filter(|(end, _)| *end >= a && *end <= b)
                    .map(|(_, us)| us as f64),
            )
            .filter(|v| *v > 0.)
            .map(|us| 1e6 / us)
        };
        let trend = fps(first.at_us, first.at_us + third).zip(fps(last.at_us - third, last.at_us));
        let times = || self.frames.iter().skip(1).filter_map(|f| f.timing);
        let compiles = times()
            .map(|t| u64::from(t.urgent_compiles) + u64::from(t.urgent_links))
            .sum::<u64>();
        let late_compiles = self
            .intervals()
            .zip(self.frames.iter().skip(1))
            .filter(|((_, us), f)| {
                *us as f64 > threshold * 1000.
                    && f.timing
                        .is_some_and(|t| t.urgent_compiles != 0 || t.urgent_links != 0)
            })
            .count();
        let avg = |value: fn(Timing) -> u32| mean(times().map(|t| value(t) as f64 / 1000.));
        let loads = self
            .samples
            .iter()
            .filter_map(|(_, s)| s.gpu_percent.filter(|p| *p <= 100));
        let gpu_samples = loads.clone().count();
        let gpu = mean(loads.map(|v| v as f64));
        let min_free = self
            .samples
            .iter()
            .filter_map(|(_, s)| s.vram_free_mib)
            .min();
        let start = self.samples.front().map(|(_, s)| s);
        let end = self.samples.back().map(|(_, s)| s);
        let skips = start.zip(end).map_or(0, |(a, b)| {
            b.pager_budget_skips.saturating_sub(a.pager_budget_skips)
        });
        let pressure = self
            .samples
            .iter()
            .filter(|(_, s)| s.vram_free_mib.is_some_and(|m| m < 512))
            .count();
        let frame_ms = 1000. / summary.mean_fps;
        let limiter = avg(|t| t.limiter_us).unwrap_or_default();
        let cpu = avg(|t| t.sim_cpu_us).unwrap_or_default();
        let (missing, missed_gpu) = self
            .losses
            .iter()
            .fold((0_u64, 0_u64), |(a, b), (_, x, y)| {
                (a.saturating_add(*x), b.saturating_add(*y))
            });
        let (title, confidence, evidence) = if missing > 0 {
            (
                "Incomplete capture",
                "",
                format!("{missing} frame samples missing. Timings may include gaps."),
            )
        } else if self.interrupted {
            (
                "Capture interrupted",
                "",
                "The session ended before the capture finished.".into(),
            )
        } else if duration < SECOND * 2 || summary.interval_count < 30 {
            (
                "Short capture",
                "",
                "Too few frames to identify a bottleneck.".into(),
            )
        } else if pressure >= 3 && skips > 0 {
            (
                "Possible VRAM pressure",
                "Moderate",
                format!(
                    "VRAM fell to {} MiB free. Streaming skipped {skips} allocations to stay within budget.",
                    min_free.unwrap_or_default()
                ),
            )
        } else if late_compiles > 0 && late_compiles * 2 >= report.hitches {
            (
                "Shader work coincided with hitches",
                "Moderate",
                format!(
                    "Urgent compiles or links occurred in {late_compiles} of {} late frames.",
                    report.hitches
                ),
            )
        } else if limiter > frame_ms * 0.25 {
            (
                "Frame pacing is holding frames",
                "High",
                format!("The frame limiter waited {limiter:.1} ms per frame on average."),
            )
        } else if let Some(busy) = gpu.filter(|p| *p >= 95. && gpu_samples >= 4) {
            (
                "Possible GPU bottleneck",
                "Moderate",
                format!("The GPU was {busy:.0}% busy on average across all applications."),
            )
        } else if cpu > frame_ms * 0.85 && gpu_samples >= 4 && gpu.is_some_and(|p| p < 85.) {
            (
                "Possible simulation bottleneck",
                "Moderate",
                format!(
                    "The simulation thread used {cpu:.1} ms of CPU time per {frame_ms:.1} ms frame."
                ),
            )
        } else if let Some((early, late)) =
            trend.filter(|(a, b)| *b < a * 0.85 && duration >= 12 * SECOND)
        {
            (
                "Native frame rate fell",
                "Low",
                format!(
                    "{early:.1} FPS in the first third and {late:.1} in the last. The cause is unclear."
                ),
            )
        } else {
            ("No clear bottleneck", "", {
                let n = self.intervals().filter(|(_, us)| *us > 50_000).count();
                let frames = match n {
                    0 => "No frames".into(),
                    1 => "One frame".into(),
                    _ => format!("{n} frames"),
                };
                format!(
                    "Median frame time was {:.1} ms. {frames} exceeded 50 ms.",
                    summary.median_frame_ms
                )
            })
        };
        report.headline = title.into();
        report.confidence = confidence.into();
        report.evidence = evidence;
        let facts = &mut report.facts;
        if missed_gpu > 0 {
            facts.push(("Unavailable GPU samples", missed_gpu.to_string()));
        }
        if self.reduced {
            facts.push(("Detail", "Subsampled to fit the file limit".into()));
        }
        if let Some((a, b)) = trend {
            facts.push(("First vs. last third", format!("{a:.1} → {b:.1} FPS")));
        }
        if let Some((a, b)) = self
            .session
            .iter()
            .find(|w| w.frames >= 30)
            .zip(self.session.iter().rev().find(|w| w.frames >= 30))
            && a.end_us < b.start_us
            && a.end_us > a.start_us
            && b.end_us > b.start_us
        {
            let rate = |w: &super::Window| w.frames as f64 * 1e6 / (w.end_us - w.start_us) as f64;
            facts.push(("Session FPS", format!("{:.1} → {:.1}", rate(a), rate(b))));
        }
        facts.push((
            "Generated",
            last.generated.saturating_sub(first.generated).to_string(),
        ));
        let confirmed = last.confirmed.saturating_sub(first.confirmed);
        facts.push((
            "Confirmed on screen",
            if confirmed > 0 {
                confirmed.to_string()
            } else {
                "Not confirmed".into()
            },
        ));
        if times().next().is_some() {
            facts.push(("Urgent shader jobs", compiles.to_string()));
        }
        for (label, ms) in [
            ("Simulation CPU", avg(|t| t.sim_cpu_us)),
            ("Sim to present", avg(|t| t.sim_to_present_us)),
            ("Queue wait", avg(|t| t.queue_us)),
            ("Display wait", avg(|t| t.display_wait_us)),
            ("GPU flip wait", avg(|t| t.flip_wait_us)),
            ("GPU fence wait", avg(|t| t.fence_us)),
            ("Acquire", avg(|t| t.acquire_us)),
            ("Present call", avg(|t| t.present_us)),
            ("Limiter", Some(limiter)),
            ("Anti-Lag", avg(|t| t.anti_lag_us)),
        ] {
            if let Some(ms) = ms.filter(|ms| *ms >= 0.001) {
                facts.push((label, format!("{ms:.2} ms/frame")));
            }
        }
        for (stage, label) in [
            (Stage::Pacer, "GPU busy (pacer)"),
            (Stage::GraphicsBatch, "Graphics batch"),
            (Stage::ComputeBatch, "Compute batch"),
            (Stage::Composition, "Present pass"),
        ] {
            if let Some(us) = mean(
                self.gpu
                    .iter()
                    .filter(|s| s.stage == stage)
                    .map(|s| s.duration_us as f64),
            ) {
                facts.push((label, format!("{:.3} ms/sample", us / 1000.)));
            }
        }
        if let Some(delay) = mean(
            self.gpu
                .iter()
                .filter_map(|g| g.queue_delay_us)
                .map(|us| us as f64 / 1000.),
        ) {
            facts.push(("GPU queue delay", format!("{delay:.2} ms/sample")));
        }
        if let Some(p) = gpu {
            facts.push(("GPU busy", format!("{p:.0}%")));
        }
        if let Some(mib) = min_free {
            facts.push(("Lowest free VRAM", format!("{mib} MiB")));
        }
        for (label, value, unit) in [
            (
                "GPU clock",
                (|s: &super::System| s.gpu_mhz) as fn(&super::System) -> Option<u64>,
                "MHz",
            ),
            ("GPU power", |s| s.gpu_watts, "W"),
            ("GPU temperature", |s| s.gpu_celsius, "°C"),
        ] {
            if let Some(v) = mean(
                self.samples
                    .iter()
                    .filter_map(|(_, s)| value(s))
                    .map(|v| v as f64),
            ) {
                facts.push((label, format!("{v:.0} {unit}")));
            }
        }
        let settings = &mut report.settings;
        settings.push(("PengVIn", format!("{} ({})", self.version, self.build)));
        settings.push(("CPU", self.cpu.clone()));
        if let Some(s) = end {
            settings.push(("CPU affinity", s.affinity.clone()));
            settings.push(("Console", s.console.clone()));
            settings.push(("GPU", s.gpu.clone()));
            if let Some(v) = s.driver_version {
                settings.push(("Vulkan driver", format!("{v:#x}")));
            }
            let dims = |[w, h]: [u32; 2]| format!("{w} × {h}");
            if s.output[0] > 0 {
                settings.push(("Output", dims(s.output)));
            }
            if s.interval_us > 0 {
                settings.push((
                    "Target rate",
                    format!("{:.1} FPS", 1e6 / s.interval_us as f64),
                ));
            }
            if s.render[0] > 0 {
                settings.push(("Render", dims(s.render)));
            }
            settings.push((
                "Upscaler",
                s.upscaler.clone().unwrap_or_else(|| "Not detected".into()),
            ));
            settings.push((
                "Frame generation",
                s.frame_generation.clone().unwrap_or_else(|| "Off".into()),
            ));
            settings.push(("Frame start", s.frame_start.clone()));
            settings.push(("HDR", if s.hdr { "On" } else { "Off" }.into()));
            settings.push(("VSync", if s.vsync { "On" } else { "Off" }.into()));
            let changes = self
                .samples
                .iter()
                .zip(self.samples.iter().skip(1))
                .filter(|((_, a), (_, b))| {
                    a.output != b.output
                        || a.render != b.render
                        || a.frame_start != b.frame_start
                        || a.upscaler != b.upscaler
                        || a.frame_generation != b.frame_generation
                        || a.interval_us != b.interval_us
                        || a.vsync != b.vsync
                        || a.hdr != b.hdr
                })
                .count();
            if changes > 0 {
                settings.push(("Display changes", changes.to_string()));
            }
            if let Some(a) = start {
                for (key, pair) in [
                    ("Read from disk", a.disk_read_bytes.zip(s.disk_read_bytes)),
                    (
                        "Uploaded to VRAM",
                        Some((a.pager_upload_bytes, s.pager_upload_bytes)),
                    ),
                    (
                        "CPU copies to VRAM",
                        Some((a.pager_cpu_bytes, s.pager_cpu_bytes)),
                    ),
                ] {
                    if let Some((from, to)) = pair
                        && to > from
                    {
                        facts.push((key, format!("{:.1} MiB", (to - from) as f64 / 1048576.)));
                    }
                }
                for (key, pair) in [
                    ("Free VRAM", a.vram_free_mib.zip(s.vram_free_mib)),
                    ("GTT", a.gtt_mib.zip(s.gtt_mib)),
                    (
                        "Read buffers",
                        a.stream_buffers_mib.zip(s.stream_buffers_mib),
                    ),
                    ("Process VRAM", a.process_vram_mib.zip(s.process_vram_mib)),
                    (
                        "Texture gaps",
                        a.texture_fragmented_mib.zip(s.texture_fragmented_mib),
                    ),
                    ("Process RAM", a.rss_mib.zip(s.rss_mib)),
                ] {
                    if let Some((from, to)) = pair {
                        facts.push((key, format!("{from} → {to} MiB")));
                    }
                }
            }
        }
        report
    }
}
