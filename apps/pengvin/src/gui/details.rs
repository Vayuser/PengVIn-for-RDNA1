//! One benchmark export for the run details page: its figures, graph, system and settings. Values the
//! export has no summary field for come from its measured intervals through pengvin_core::bench_stats.

use pengvin_core::bench_stats::{self, Segment};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

pub const NOT_RECORDED: &str = "not recorded";

const GRAPH_COLUMNS: usize = 160;
/// The in-game page needs twenty intervals before it reports a percentile.
const PERCENTILE_MINIMUM: usize = 20;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Measurements {
    pub intervals: Option<u64>,
    pub mean_fps: Option<f64>,
    pub low_1_percent_fps: Option<f64>,
    pub low_0_1_percent_fps: Option<f64>,
    pub fastest_1_percent_fps: Option<f64>,
    pub min_fps: Option<f64>,
    pub p5_frame_ms: Option<f64>,
    pub p50_frame_ms: Option<f64>,
    pub p95_frame_ms: Option<f64>,
    pub p99_frame_ms: Option<f64>,
    pub max_frame_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub label: &'static str,
    pub value: String,
}

/// One graph column's place along the window and its frame-time band, normalised to the axes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub x: f64,
    pub mean: f64,
    pub low: f64,
    pub high: f64,
    pub peak: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Graph {
    pub bands: Vec<Band>,
    pub max_ms: f64,
    pub duration_s: Option<f64>,
}

impl Default for Graph {
    fn default() -> Self {
        Self {
            bands: Vec::new(),
            max_ms: 0.0,
            duration_s: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunDetails {
    pub verdict: String,
    pub qualifies: bool,
    pub reasons: Vec<String>,
    pub measurements: Measurements,
    /// Statistics from a run that does not count are still shown, marked as diagnostic.
    pub diagnostic: bool,
    pub graph: Graph,
    pub system: Vec<Fact>,
    pub settings: Vec<Fact>,
}

/// A read or parse failure that the page shows instead of a report.
pub fn read(path: &Path) -> Result<RunDetails, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: not a benchmark export: {error}", path.display()))?;
    Ok(parse(&value))
}

/// Reads anything shaped like a benchmark export; missing or malformed parts show as not recorded.
pub fn parse(export: &Value) -> RunDetails {
    let (verdict, qualifies, reasons) = verdict(export["verdict"].as_object());
    let route_check = !qualifies && export["verdict"]["reasons"].as_array().is_some_and(|why| why.len() == 1 && why[0] == "uncertified");
    let (verdict, reasons) = if route_check {
        ("Route check".into(), vec!["This flight can verify the route for the next run.".into()])
    } else { (verdict, reasons) };
    let (measurements, graph) = measurements_and_graph(export);
    let diagnostic = measurements.intervals.is_some() && !qualifies;
    RunDetails {
        verdict,
        qualifies,
        reasons,
        measurements,
        diagnostic,
        graph,
        system: system(export),
        settings: settings(export),
    }
}

fn verdict(verdict: Option<&serde_json::Map<String, Value>>) -> (String, bool, Vec<String>) {
    let Some(verdict) = verdict else {
        return ("Invalid run".into(), false, vec!["Missing benchmark result".to_owned()]);
    };
    let mut reasons: Vec<_> = verdict
        .get("reasons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| {
            let raw = value.as_str()?;
            Some(crate::benchmark::Reason::deserialize(value)
                .map_or_else(|_| raw.replace('_', " "), |reason| reason.label().to_owned()))
        })
        .collect();
    if verdict.get("status").and_then(Value::as_str) == Some("yes") {
        return ("Valid run".into(), true, reasons);
    }
    if reasons.is_empty() {
        reasons.push("Incomplete benchmark report".to_owned());
    }
    ("Invalid run".into(), false, reasons)
}

#[derive(Debug, Clone, Copy)]
struct Frame {
    at_ns: u64,
    frame_ns: u64,
}

/// The measured window and its valid intervals, from the evidence events.
fn measured(evidence: &Value) -> Option<(u64, u64, Vec<Frame>)> {
    let events = evidence["events"].as_array()?;
    let boundaries = events.iter().filter_map(|event| {
        let segment = match event["segment"].as_str()? {
            "warmup" => Segment::Warmup,
            "measured" => Segment::Measured,
            "cooldown" => Segment::Cooldown,
            _ => return None,
        };
        let started = match event["event"].as_str()? {
            "segment_started" => true,
            "segment_ended" => false,
            _ => return None,
        };
        Some(bench_stats::SegmentBoundary {
            segment,
            at_ns: event["at_ns"].as_u64()?,
            started,
        })
    });
    let window = bench_stats::segment_window(boundaries, Segment::Measured)?;
    let presents = events.iter().filter_map(|event| {
        if event["event"].as_str()? != "present" {
            return None;
        }
        Some((
            bench_stats::Present {
                id: event["present_id"].as_u64()?,
                at_ns: event["at_ns"].as_u64()?,
                accepted: event["outcome"].as_str() == Some("accepted"),
            },
            (),
        ))
    });
    let frames: Vec<Frame> = bench_stats::frame_intervals(presents, window)
        .map(|(interval, ())| Frame {
            at_ns: interval.at_ns,
            frame_ns: interval.frame_ns,
        })
        .collect();
    (!frames.is_empty()).then_some((window.start_ns, window.end_ns, frames))
}

fn measurements_and_graph(export: &Value) -> (Measurements, Graph) {
    if let Some((start_ns, end_ns, frames)) = measured(&export["evidence"]) {
        let sorted = sorted_frame_ns(&frames);
        let Some(summary) = bench_stats::summarize_intervals(sorted.iter().copied()) else {
            return (Measurements::default(), Graph::default());
        };
        let measurements = Measurements {
            intervals: Some(summary.interval_count),
            mean_fps: Some(summary.mean_fps),
            low_1_percent_fps: summary.low_1_percent_fps,
            low_0_1_percent_fps: summary.low_0_1_percent_fps,
            fastest_1_percent_fps: Some(summary.fastest_1_percent_fps),
            min_fps: Some(summary.min_fps()),
            p5_frame_ms: percentile_ms(&sorted, 0.05),
            p50_frame_ms: Some(summary.median_frame_ms),
            p95_frame_ms: percentile_ms(&sorted, 0.95),
            p99_frame_ms: summary.p99_frame_ms,
            max_frame_ms: Some(summary.max_frame_ms),
        };
        let graph = graph(
            &frames,
            start_ns,
            end_ns,
            summary.max_frame_ms,
            measurements.p99_frame_ms,
            measurements.p95_frame_ms,
        );
        return (measurements, graph);
    }
    (
        measurements_from_summary(&export["statistics"]),
        Graph::default(),
    )
}

/// The summary fields an export publishes, for reports whose evidence carries no usable events.
pub(super) fn measurements_from_summary(statistics: &Value) -> Measurements {
    let statistics = statistics.as_object();
    let number = |key: &str| statistics.and_then(|stats| stats.get(key)?.as_f64());
    let max = number("max_frame_ms");
    Measurements {
        intervals: statistics.and_then(|stats| stats.get("interval_count")?.as_u64()),
        mean_fps: number("mean_fps"),
        low_1_percent_fps: number("low_1_percent_fps"),
        low_0_1_percent_fps: number("low_0_1_percent_fps"),
        p50_frame_ms: number("median_frame_ms"),
        p99_frame_ms: number("p99_frame_ms"),
        max_frame_ms: max,
        min_fps: max.filter(|max| *max > 0.0).map(|max| 1_000.0 / max),
        ..Measurements::default()
    }
}

fn sorted_frame_ns(frames: &[Frame]) -> Vec<u64> {
    let mut sorted: Vec<u64> = frames
        .iter()
        .map(|frame| frame.frame_ns)
        .filter(|&ns| ns > 0)
        .collect();
    sorted.sort_unstable();
    sorted
}

/// Nearest-rank percentile of the ascending intervals, with at least twenty values.
fn percentile_ms(sorted: &[u64], share: f64) -> Option<f64> {
    if sorted.len() < PERCENTILE_MINIMUM {
        return None;
    }
    let rank = ((sorted.len() as f64 * share).ceil() as usize).max(1);
    sorted.get(rank - 1).map(|&ns| ns as f64 * 1e-6)
}

/// A column's percentile rank, with the plain minimum and maximum below three values.
fn band_rank(len: usize, share: f64) -> usize {
    (share * len.saturating_sub(1) as f64).floor() as usize
}

pub(super) fn capture_graph(intervals: impl Iterator<Item=(u64,u64)>, max: f64, p99: Option<f64>) -> Graph {
    let frames: Vec<_> = intervals.map(|(at,us)| Frame { at_ns: at.saturating_mul(1000), frame_ns: us.saturating_mul(1000) }).collect();
    let Some((first, last)) = frames.first().zip(frames.last()) else { return Graph::default(); };
    graph(&frames, first.at_ns.saturating_sub(first.frame_ns), last.at_ns, max, p99, None)
}

fn graph(
    frames: &[Frame],
    start_ns: u64,
    end_ns: u64,
    max_frame_ms: f64,
    p99_frame_ms: Option<f64>,
    p95_frame_ms: Option<f64>,
) -> Graph {
    let duration_ns = end_ns.saturating_sub(start_ns);
    let duration_s = (duration_ns > 0).then_some(duration_ns as f64 * 1e-9);
    let max_ms = p99_frame_ms
        .or(p95_frame_ms)
        .filter(|max| max.is_finite() && *max > 0.0)
        .unwrap_or(max_frame_ms)
        * 1.08;
    if duration_ns == 0 || !max_ms.is_finite() || max_ms <= 0.0 {
        return Graph {
            bands: Vec::new(),
            max_ms,
            duration_s,
        };
    }
    let mut buckets: Vec<Vec<f64>> = vec![Vec::new(); GRAPH_COLUMNS];
    for frame in frames {
        let offset = frame.at_ns.saturating_sub(start_ns).min(duration_ns - 1);
        let column = (offset as u128 * GRAPH_COLUMNS as u128 / duration_ns as u128) as usize;
        buckets[column.min(GRAPH_COLUMNS - 1)].push(frame.frame_ns as f64 * 1e-6);
    }
    let bands = buckets
        .iter()
        .enumerate()
        .filter(|(_, values)| !values.is_empty())
        .map(|(column, values)| {
            let mut values = values.clone();
            values.sort_by(f64::total_cmp);
            let (low, high) = match values.len() {
                1 => (values[0], values[0]),
                2 => (values[0], values[1]),
                len => (values[band_rank(len, 0.05)], values[band_rank(len, 0.95)]),
            };
            let mean = values.iter().sum::<f64>() / values.len() as f64;
            let scale = |ms: f64| (ms / max_ms).clamp(0.0, 1.0);
            Band {
                x: (column as f64 + 0.5) / GRAPH_COLUMNS as f64,
                mean: scale(mean),
                low: scale(low),
                high: scale(high),
                peak: (values.last().copied().unwrap_or_default() / max_frame_ms).clamp(0.0, 1.0),
            }
        })
        .collect();
    Graph {
        bands,
        max_ms,
        duration_s,
    }
}

fn system(export: &Value) -> Vec<Fact> {
    let provenance = &export["evidence"]["provenance"];
    vec![
        fact("CPU", provenance["cpu"].as_str()),
        fact("GPU", provenance["gpu"].as_str()),
        fact("Driver", provenance["driver"].as_str()),
        fact("Kernel", provenance["kernel_release"].as_str()),
    ]
}

pub(super) fn upscaler(value: &str) -> String {
    let (family, quality) = value.split_once(':').unwrap_or((value, ""));
    let family = match family {
        "fsr4" => "FSR 4",
        "dlss" | "dlss_m" => "DLSS Preset M",
        "xess" => "XeSS",
        "fsr3" => "FSR 3.1",
        "title" => "Built-in TAAU",
        "off" => "Native",
        _ => return value.to_owned(),
    };
    let quality = match quality {
        "native" => "Native AA",
        "ultra_quality" => "Ultra Quality",
        "quality" => "Quality",
        "balanced" => "Balanced",
        "performance" => "Performance",
        "ultra_performance" => "Ultra Performance",
        "" => return family.to_owned(),
        other => other,
    };
    format!("{family} {quality}")
}

fn settings(export: &Value) -> Vec<Fact> {
    let provenance = &export["evidence"]["provenance"];
    let extent = |key: &str| {
        provenance[key]
            .as_array()
            .and_then(|extent| Some((extent.first()?.as_u64()?, extent.get(1)?.as_u64()?)))
            .map(|(width, height)| format!("{width} × {height}"))
    };
    let frame_generation = provenance["frame_generation"]
        .as_bool()
        .map(|enabled| if enabled { "On" } else { "Off" });
    let shader_object_cache = serde_json::from_value::<pengvin_core::bench_stats::ShaderObjectCache>(
        provenance["shader_object_cache"].clone(),
    ).ok();
    let mut facts = vec![
        Fact {
            label: "Render",
            value: extent("render_extent_px").unwrap_or_else(not_recorded),
        },
        Fact {
            label: "Output",
            value: extent("output_extent_px").unwrap_or_else(not_recorded),
        },
        fact("Upscaler", provenance["upscaler"].as_str().map(upscaler).as_deref()),
        Fact {
            label: "Frame generation",
            value: frame_generation
                .map(String::from)
                .unwrap_or_else(not_recorded),
        },
    ];
    let menu = &export["evidence"]["launch_snapshot"]["menu"]["enabled"];
    if let Some(fov) = menu["fov_scale"].as_f64() {
        facts.push(Fact { label: "Field of view", value: format!("{:.0}%", fov * 100.0) });
    }
    if let Some(taa) = menu["taa"].as_i64() {
        facts.push(fact("Anti-aliasing", Some(crate::pengvin_menu::config::taa_mode_name(taa as i32))));
    }
    if let Some(blur) = menu["motion_blur"].as_bool() {
        facts.push(fact("Motion blur", Some(if blur { "On" } else { "Off" })));
    }
    if let Some(cache) = shader_object_cache {
        facts.push(Fact {
            label: "Shader objects",
            value: crate::benchmark::shader_object_cache_label(&cache),
        });
        facts.push(fact("Shader-object key", Some(&cache.key)));
    } else if let Some(cache) = provenance["cache"].as_str() {
        let state = match cache {
            "cold" => "Cold",
            "warm" => "Warm",
            other => other,
        };
        facts.push(fact("Driver cache", Some(state)));
    } else {
        facts.push(fact("Shader objects", None));
    }
    facts
}

fn fact(label: &'static str, value: Option<&str>) -> Fact {
    Fact {
        label,
        value: value
            .filter(|value| !value.is_empty())
            .map(String::from)
            .unwrap_or_else(not_recorded),
    }
}

fn not_recorded() -> String {
    NOT_RECORDED.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_core::bench_stats::{Summary, summarize_intervals};
    use serde_json::json;

    const MEASURED_START: u64 = 1_000_000_000;

    fn provenance() -> Value {
        json!({
            "cache": "warm",
            "cpu": "AMD Ryzen 7 9800X3D 8-Core Processor",
            "driver": "radv library 0123",
            "frame_generation": false,
            "gpu": "AMD Radeon RX 9070 XT",
            "kernel_release": "6.17.9-arch1-1",
            "output_extent_px": [3840, 2160],
            "render_extent_px": [2560, 1440],
            "upscaler": "quality",
        })
    }

    /// A schema-4 export whose measured segment holds exactly `intervals_ms`.
    fn export(status: &str, intervals_ms: &[u64], reasons: &[&str]) -> Value {
        let mut at = MEASURED_START;
        let mut events = vec![
            json!({"seq": 1, "at_ns": 0, "event": "segment_started", "segment": "warmup"}),
            json!({"seq": 2, "at_ns": MEASURED_START, "event": "segment_ended", "segment": "warmup"}),
            json!({"seq": 3, "at_ns": MEASURED_START, "event": "segment_started", "segment": "measured"}),
            json!({"seq": 4, "at_ns": MEASURED_START, "event": "present", "present_id": 1, "outcome": "accepted"}),
        ];
        for (index, millis) in intervals_ms.iter().enumerate() {
            at += millis * 1_000_000;
            events.push(json!({
                "seq": index as u64 + 5,
                "at_ns": at,
                "event": "present",
                "present_id": index as u64 + 2,
                "outcome": "accepted",
            }));
        }
        let end = at + 1_000_000;
        events.push(json!({"seq": 1_000_000, "at_ns": end, "event": "segment_ended", "segment": "measured"}));
        events.push(json!({"seq": 1_000_001, "at_ns": end, "event": "segment_started", "segment": "cooldown"}));
        events.push(json!({"seq": 1_000_002, "at_ns": end + 1_000_000, "event": "segment_ended", "segment": "cooldown"}));
        let summary = summarize_intervals(intervals_ms.iter().map(|ms| ms * 1_000_000));
        let statistics = summary.map(|summary| {
            json!({
                "interval_count": summary.interval_count,
                "mean_fps": summary.mean_fps,
                "low_1_percent_fps": summary.low_1_percent_fps,
                "low_0_1_percent_fps": summary.low_0_1_percent_fps,
                "median_frame_ms": summary.median_frame_ms,
                "p99_frame_ms": summary.p99_frame_ms,
                "p999_frame_ms": summary.p999_frame_ms,
                "max_frame_ms": summary.max_frame_ms,
                "sampled_peak_ram_bytes": null,
                "sampled_peak_vram_bytes": null,
            })
        });
        json!({
            "schema_version": 4,
            "evidence": {
                "run_id": "0123456789abcdef0123456789abcdef",
                "route_hash": null,
                "clock": "monotonic",
                "provenance": provenance(),
                "launch_snapshot": null,
                "checks": {},
                "requirements": {"route_hash": "00", "qualification": {"status": "uncertified"}},
                "events": events,
            },
            "verdict": {"status": status, "reasons": reasons},
            "statistics": statistics,
            "diagnosis": {"segments": [], "reported_lost_events": null},
            "lows_definition": bench_stats::LOWS_DEFINITION,
        })
    }

    /// The same measured shape the in-game figures are tested with: ten stalls in 1,000 intervals.
    fn golden_intervals_ms() -> Vec<u64> {
        let mut intervals = Vec::with_capacity(1_000);
        for _ in 0..495 {
            intervals.extend_from_slice(&[16, 17]);
        }
        intervals.extend_from_slice(&[60, 70, 80, 90, 100, 120, 150, 180, 220, 300]);
        intervals
    }

    fn reference(intervals_ms: &[u64]) -> Summary {
        summarize_intervals(intervals_ms.iter().map(|ms| ms * 1_000_000)).unwrap()
    }

    #[test]
    fn details_identify_the_measured_shader_object_store() {
        let export = serde_json::json!({ "evidence": { "provenance": {
            "cache": "cold",
            "shader_object_cache": { "key": "v2-0123456789abcdef", "listed": 0 },
        }}});
        let facts = settings(&export);
        assert!(facts.iter().any(|fact| fact.label == "Shader objects" && fact.value == "Cold (0 listed)"));
        assert!(facts.iter().any(|fact| fact.label == "Shader-object key" && fact.value == "v2-0123456789abcdef"));
        assert!(!facts.iter().any(|fact| fact.label == "Driver cache"));
    }

    #[test]
    fn a_counting_export_reports_the_core_summary_from_its_measured_intervals() {
        let intervals = golden_intervals_ms();
        let details = parse(&export("yes", &intervals, &[]));
        let summary = reference(&intervals);
        let measurements = details.measurements;

        assert!(details.qualifies);
        assert_eq!(details.verdict, "Valid run");
        assert!(details.reasons.is_empty());
        assert!(!details.diagnostic);
        assert_eq!(measurements.intervals, Some(1_000));
        assert_eq!(measurements.mean_fps, Some(summary.mean_fps));
        assert_eq!(measurements.low_1_percent_fps, summary.low_1_percent_fps);
        assert_eq!(
            measurements.low_0_1_percent_fps,
            summary.low_0_1_percent_fps
        );
        assert_eq!(
            measurements.fastest_1_percent_fps,
            Some(summary.fastest_1_percent_fps)
        );
        assert_eq!(measurements.min_fps, Some(summary.min_fps()));
        assert_eq!(measurements.p50_frame_ms, Some(summary.median_frame_ms));
        assert_eq!(measurements.p99_frame_ms, summary.p99_frame_ms);
        assert_eq!(measurements.max_frame_ms, Some(summary.max_frame_ms));
        // Nearest-rank p5 and p95 of the sorted shape: the 50th and 950th interval.
        assert_eq!(measurements.p5_frame_ms, Some(16.0));
        assert_eq!(measurements.p95_frame_ms, Some(17.0));
        assert!(!details.graph.bands.is_empty());
        assert_eq!(
            details.graph.duration_s,
            Some((intervals.iter().sum::<u64>() + 1) as f64 / 1_000.0)
        );
        assert!(details.graph.bands.iter().all(|band| {
            (0.0..=1.0).contains(&band.x)
                && band.low <= band.mean
                && band.mean <= band.high
                && (0.0..=1.0).contains(&band.high)
        }));
    }

    #[test]
    fn a_non_counting_export_still_reports_its_measured_intervals_as_diagnostic() {
        let intervals = golden_intervals_ms();
        let details = parse(&export(
            "no",
            &intervals,
            &["memory_pressure", "focus_lost"],
        ));
        let summary = reference(&intervals);

        assert!(!details.qualifies);
        assert_eq!(details.verdict, "Invalid run");
        assert_eq!(details.reasons, ["High memory pressure", "Window lost focus"]);
        assert!(details.diagnostic);
        assert_eq!(details.measurements.mean_fps, Some(summary.mean_fps));
        assert_eq!(
            details.measurements.fastest_1_percent_fps,
            Some(summary.fastest_1_percent_fps)
        );
    }

    #[test]
    fn a_schema_three_export_without_statistics_is_read_from_its_events() {
        let intervals = golden_intervals_ms();
        let mut export = export("no", &intervals, &["uncertified"]);
        export["schema_version"] = json!(3);
        export.as_object_mut().unwrap().remove("statistics");
        export.as_object_mut().unwrap().remove("lows_definition");
        let details = parse(&export);

        assert_eq!(details.measurements.intervals, Some(1_000));
        assert_eq!(
            details.measurements.mean_fps,
            Some(reference(&intervals).mean_fps)
        );
        assert!(!details.graph.bands.is_empty());
    }

    #[test]
    fn a_statistics_only_export_reports_what_it_has_and_the_rest_as_not_recorded() {
        let mut export = export("yes", &golden_intervals_ms(), &[]);
        export["evidence"]["events"] = json!([]);
        let details = parse(&export);

        assert_eq!(details.measurements.intervals, Some(1_000));
        assert_eq!(
            details.measurements.mean_fps,
            Some(reference(&golden_intervals_ms()).mean_fps)
        );
        assert_eq!(details.measurements.fastest_1_percent_fps, None);
        assert_eq!(details.measurements.p5_frame_ms, None);
        assert_eq!(details.measurements.p95_frame_ms, None);
        assert!(details.graph.bands.is_empty());
        assert!(!details.diagnostic);
    }

    #[test]
    fn short_runs_withhold_percentiles_at_the_in_game_boundaries() {
        for (count, p5, p95, p99) in [
            (19, None, None, None),
            (20, Some(16.0), Some(16.0), None),
            (100, Some(16.0), Some(16.0), Some(16.0)),
        ] {
            let details = parse(&export("yes", &vec![16; count], &[]));
            assert_eq!(details.measurements.p5_frame_ms, p5, "p5 at {count}");
            assert_eq!(details.measurements.p95_frame_ms, p95, "p95 at {count}");
            assert_eq!(details.measurements.p99_frame_ms, p99, "p99 at {count}");
        }
    }

    #[test]
    fn a_partial_export_shows_not_recorded_instead_of_failing() {
        for partial in [json!({}), json!({"schema_version": 4, "evidence": {}})] {
            let details = parse(&partial);
            assert_eq!(details.verdict, "Invalid run");
            assert_eq!(details.measurements, Measurements::default());
            assert!(details.graph.bands.is_empty());
            assert_eq!(details.system.len(), 4);
            assert!(
                details
                    .system
                    .iter()
                    .chain(details.settings.iter())
                    .all(|fact| fact.value == NOT_RECORDED)
            );
        }
    }

    #[test]
    fn system_and_settings_facts_name_the_recorded_values() {
        let details = parse(&export("yes", &[16, 17, 18], &[]));
        let values = |facts: &[Fact]| {
            facts
                .iter()
                .map(|fact| (fact.label.to_owned(), fact.value.clone()))
                .collect::<Vec<_>>()
        };
        let pair = |label: &str, value: &str| (label.to_owned(), value.to_owned());
        assert_eq!(
            values(&details.system),
            [
                pair("CPU", "AMD Ryzen 7 9800X3D 8-Core Processor"),
                pair("GPU", "AMD Radeon RX 9070 XT"),
                pair("Driver", "radv library 0123"),
                pair("Kernel", "6.17.9-arch1-1"),
            ]
        );
        assert_eq!(
            values(&details.settings),
            [
                pair("Render", "2560 × 1440"),
                pair("Output", "3840 × 2160"),
                pair("Upscaler", "quality"),
                pair("Frame generation", "Off"),
                pair("Driver cache", "Warm"),
            ]
        );
    }

    #[test]
    fn a_file_that_is_not_an_export_is_an_error_not_a_panic() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("truncated.json");
        std::fs::write(&path, b"{\"schema_version\":").unwrap();
        assert!(read(&path).is_err());
    }
}
