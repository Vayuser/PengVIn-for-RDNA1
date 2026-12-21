use std::io::Write;
use std::path::Path;

use serde_json::{Map, Value};

use super::{Error, EventKind, Evidence, GpuTimingStatus, PresentOutcome, Report, SCHEMA_VERSION, Segment, stats};

const REPORT_KEYS: [&str; 8] = [
    "schema_version",
    "evidence",
    "statistics",
    "shown",
    "diagnosis",
    "lows_definition",
    "hud",
    "timing",
];
const SHOWN_STATISTICS_KEYS: [&str; 11] = [
    "interval_count",
    "mean_fps",
    "low_1_percent_fps",
    "low_0_1_percent_fps",
    "median_frame_ms",
    "p99_frame_ms",
    "p999_frame_ms",
    "max_frame_ms",
    "generated_frames",
    "pacing_jitter_ms",
    "pacing_p95_delta_ms",
];
const EVIDENCE_KEYS: [&str; 6] = [
    "run_id",
    "route_hash",
    "clock",
    "provenance",
    "launch_snapshot",
    "events",
];
const PROVENANCE_KEYS: [&str; 15] = [
    "pengvin_revision",
    "pengvin_dirty",
    "title_build_id",
    "cpu",
    "gpu",
    "driver",
    "kernel_release",
    "cache",
    "shader_object_cache",
    "render_extent_px",
    "output_extent_px",
    "upscaler",
    "frame_generation",
    "radv_library",
    "mesa_pin",
];
const RADV_LIBRARY_KEYS: [&str; 5] = ["source", "bundled", "library", "build_id", "path_id"];
const MESA_PIN_KEYS: [&str; 4] = ["status", "expected", "built", "warning"];
const BEFORE_SCHEMA_5_REPORT_KEYS: [&str; 1] = ["verdict"];
const BEFORE_SCHEMA_5_EVIDENCE_KEYS: [&str; 2] = ["checks", "requirements"];
const BEFORE_SCHEMA_5_STATISTICS_KEYS: [&str; 1] = ["diagnostic"];
const BEFORE_SCHEMA_5_REQUIREMENTS_KEYS: [&str; 2] = ["route_hash", "qualification"];
const BEFORE_SCHEMA_5_QUALIFICATION_KEYS: [&str; 3] = ["status", "geometry_hash", "offline_report_digest"];
const BEFORE_SCHEMA_5_VERDICT_KEYS: [&str; 2] = ["status", "reasons"];
const EVENT_KEYS: [&str; 16] = [
    "seq",
    "at_ns",
    "event",
    "segment",
    "present_id",
    "outcome",
    "ram_bytes",
    "vram_bytes",
    "lost_events",
    "work",
    "timing",
    "levels",
    "sampler",
    "losses",
    "timestamps_ns",
    "generated_count",
];
const TIMING_KEYS: [&str; 11] = [
    "sim_to_present_ns",
    "cpu_busy_ns", "gpu_busy_ns", "gpu_span_ns", "gfx_busy_ns", "composition_gpu_span_ns",
    "gpu_status", "title_queries_lost", "composition_query_lost",
    "hud_cpu_present_ns", "hud_gpu_compose_ns",
];
const HUD_TIMING_KEYS: [&str; 3] = ["cpu_present_ns", "cpu_sampler_ns", "gpu_compose_ns"];
const HUD_DURATION_KEYS: [&str; 3] = ["total", "p50", "p99"];
const TIMING_SUMMARY_KEYS: [&str; 11] = [
    "sim_to_present_ns",
    "cpu_busy_ns", "gpu_busy_ns", "gpu_span_ns", "gfx_busy_ns", "composition_gpu_span_ns",
    "gpu_incomplete_windows", "gpu_missing_queries", "gpu_no_common_domain",
    "title_queries_lost", "composition_queries_lost",
];
const DURATION_KEYS: [&str; 4] = ["count", "min", "avg", "max"];
const WORK_KEYS: [&str; 4] = ["draws", "urgent_compiles", "urgent_links", "hold_ns"];
const BEFORE_SCHEMA_5_CHECK_KEYS: [&str; 6] = [
    "instruments_off",
    "card_faults",
    "peak_psi_some_avg10",
    "peak_vram_percent",
    "peak_gtt",
    "display_changed",
];
const DIAGNOSIS_KEYS: [&str; 3] = ["segments", "reported_lost_events", "rush_hour"];
const SLICE_KEYS: [&str; 16] = [
    "name",
    "start_s",
    "end_s",
    "intervals",
    "median_fps",
    "mean_fps",
    "low_1_percent_fps",
    "over_50_ms",
    "over_100_ms",
    "worst_frame_ms",
    "worst_at_s",
    "sim_to_present_p50_ms",
    "cpu_busy_mean_ms",
    "gpu_busy_mean_ms",
    "urgent_compiles",
    "urgent_links",
];
const SEGMENT_KEYS: [&str; 8] = [
    "segment",
    "statistics",
    "stutter_count",
    "present_attempts",
    "work_samples",
    "observed_work",
    "worst_frames",
    "timing",
];
const FRAME_KEYS: [&str; 4] = ["present_id", "at_ns", "interval_ns", "work"];
const STATISTICS_KEYS: [&str; 10] = [
    "interval_count",
    "mean_fps",
    "low_1_percent_fps",
    "low_0_1_percent_fps",
    "median_frame_ms",
    "p99_frame_ms",
    "p999_frame_ms",
    "max_frame_ms",
    "sampled_peak_ram_bytes",
    "sampled_peak_vram_bytes",
];
const MAX_TEXT: usize = 160;
const NOT_AN_EXPORT: &str = "not a shareable benchmark export";

pub(crate) fn write(report: &Report, destination: &Path) -> Result<(), Error> {
    let value = shareable(report)?;
    let mut bytes = serde_json::to_vec_pretty(&value).map_err(Error::Json)?;
    bytes.push(b'\n');
    persist(&bytes, destination)
}

pub(crate) fn copy_saved(source: &Path, run_id: &str, destination: &Path) -> Result<(), String> {
    let bytes = std::fs::read(source).map_err(|error| format!("{}: {error}", source.display()))?;
    validated_export(&bytes, run_id)?;
    if same_file(source, destination) {
        return Err("that is the run's own export file; choose another name".into());
    }
    persist(&bytes, destination).map_err(|error| format!("{}: {error}", destination.display()))
}

fn same_file(source: &Path, destination: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    if let (Ok(source), Ok(destination)) = (
        std::fs::canonicalize(source),
        std::fs::canonicalize(destination),
    ) && source == destination
    {
        return true;
    }
    let (Ok(source), Ok(destination)) = (std::fs::metadata(source), std::fs::metadata(destination))
    else {
        return false;
    };
    source.dev() == destination.dev() && source.ino() == destination.ino()
}

fn persist(bytes: &[u8], destination: &Path) -> Result<(), Error> {
    pengvin_core::policy::ensure_outside_repo(destination)
        .map_err(|error| Error::InvalidEvidence(error.to_string()))?;
    let directory = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory).map_err(Error::Io)?;
    temporary.write_all(bytes).map_err(Error::Io)?;
    temporary.as_file().sync_all().map_err(Error::Io)?;
    // The export is meant to be shared: readable like the old direct write, not owner-only.
    use std::os::unix::fs::PermissionsExt;
    temporary
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))
        .map_err(Error::Io)?;
    temporary
        .persist(destination)
        .map_err(|error| Error::Io(error.error))?;
    Ok(())
}

/// Confirms `bytes` is the shareable export of `run_id`, not a session or settings snapshot that
/// happens to sit in the benchmark folder. The version and the run the evidence belongs to must
/// match, and the document must carry only what the shareable export may publish.
pub(crate) fn validated_export(bytes: &[u8], run_id: &str) -> Result<(), String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("{NOT_AN_EXPORT}: {error}"))?;
    let report = value.as_object().ok_or_else(|| NOT_AN_EXPORT.to_owned())?;
    let version = report.get("schema_version").and_then(Value::as_u64);
    let evidence_run = report
        .get("evidence")
        .and_then(Value::as_object)
        .and_then(|evidence| evidence.get("run_id"))
        .and_then(Value::as_str);
    let Some(version) = version.filter(|_| evidence_run == Some(run_id)) else {
        return Err(NOT_AN_EXPORT.to_owned());
    };
    check_allowlist(&value, version < u64::from(SCHEMA_VERSION)).map_err(|error| format!("{NOT_AN_EXPORT}: {error}"))?;
    check_text(&value).map_err(|error| format!("{NOT_AN_EXPORT}: {error}"))?;
    Ok(())
}

/// The versioned object, checked against the shareable allowlist before it leaves the process.
pub(super) fn shareable(report: &Report) -> Result<Value, Error> {
    if report.schema_version != SCHEMA_VERSION {
        return Err(invalid(format!(
            "schema version {} is not {SCHEMA_VERSION}",
            report.schema_version
        )));
    }
    if report
        .evidence
        .launch_snapshot
        .as_ref()
        .is_some_and(|snapshot| {
            !snapshot.belongs_to(&report.evidence.run_id) || !snapshot.is_shareable()
        })
    {
        return Err(invalid("invalid benchmark launch snapshot".into()));
    }
    let mut value = serde_json::to_value(report).map_err(Error::Json)?;
    let hud = hud_timing(&report.evidence);
    let levels = report.evidence.hud_run().map_or(&[][..], |(levels, _)| levels);
    value["lows_definition"] = pengvin_core::bench_stats::LOWS_DEFINITION.into();
    value["hud"] = serde_json::json!({ "levels": levels, "overhead_included": true });
    value["timing"] = serde_json::json!({ "hud": hud });
    let diagnosis = stats::diagnose(&report.evidence);
    if let Some(shown) = stats::summarize_shown(&report.evidence) {
        value["shown"] = serde_json::to_value(&shown).map_err(Error::Json)?;
    }
    value["diagnosis"] = serde_json::to_value(&diagnosis).map_err(Error::Json)?;
    for (index, segment) in diagnosis.segments.iter().enumerate() {
        value["diagnosis"]["segments"][index]["timing"] =
            segment_timing(&report.evidence, segment.segment);
    }
    check_allowlist(&value, false)?;
    check_text(&value)?;
    Ok(value)
}

#[derive(serde::Serialize, Default)]
struct HudTiming {
    cpu_present_ns: Option<HudDuration>,
    cpu_sampler_ns: Option<HudDuration>,
    gpu_compose_ns: Option<HudDuration>,
}

#[derive(serde::Serialize)]
struct HudDuration {
    total: u64,
    p50: u64,
    p99: u64,
}

impl HudDuration {
    fn summarize(mut values: Vec<u64>) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        values.sort_unstable();
        let percentile = |p: usize| values[(values.len() * p).div_ceil(100) - 1];
        Some(Self {
            total: values.iter().try_fold(0u64, |sum, &value| sum.checked_add(value))?,
            p50: percentile(50),
            p99: percentile(99),
        })
    }
}

fn hud_timing(evidence: &Evidence) -> HudTiming {
    let Some((start, end)) = stats::measured_window(evidence) else {
        return HudTiming::default();
    };
    let Some((levels, sampler)) = evidence.hud_run() else {
        return HudTiming::default();
    };
    if !levels.first().is_some_and(|level| level.at_ns == start.0)
        || levels.windows(2).any(|pair| pair[0].at_ns > pair[1].at_ns || pair[1].at_ns >= end.0)
    {
        return HudTiming::default();
    }
    let mut frames: Vec<_> = evidence.events.iter().filter_map(|event| match event.kind {
        EventKind::Present { outcome: PresentOutcome::Accepted, timing, .. }
            if (start..end).contains(&event.at_ns) => Some((event.at_ns.0, timing)),
        _ => None,
    }).collect();
    frames.sort_unstable_by_key(|(at, _)| *at);
    let present = frames.iter().map(|(_, timing)| timing.hud_cpu_present_ns)
        .collect::<Option<Vec<_>>>().and_then(HudDuration::summarize);
    let gpu = frames.iter().map(|(_, timing)| timing.hud_gpu_compose_ns)
        .collect::<Option<Vec<_>>>().and_then(HudDuration::summarize);
    let sampler = sampler
        .filter(|samples| !frames.is_empty() && (!samples.is_empty() || gpu.as_ref().is_some_and(|gpu| gpu.total == 0)))
        .and_then(|samples| {
            let mut buckets = vec![0u64; frames.len()];
            for sample in samples {
                if sample.start_ns < start.0 || sample.end_ns > end.0 || sample.start_ns >= sample.end_ns {
                    return None;
                }
                let index = frames.partition_point(|(at, _)| *at < sample.end_ns).min(buckets.len() - 1);
                buckets[index] = buckets[index].checked_add(sample.end_ns - sample.start_ns)?;
            }
            HudDuration::summarize(buckets)
        });
    HudTiming { cpu_present_ns: present, cpu_sampler_ns: sampler, gpu_compose_ns: gpu }
}

#[derive(Default)]
struct Durations {
    count: u64,
    min: u64,
    sum: u128,
    max: u64,
}

impl Durations {
    fn record(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.min = if self.count == 0 {
                value
            } else {
                self.min.min(value)
            };
            self.max = self.max.max(value);
            self.count += 1;
            self.sum += u128::from(value);
        }
    }

    fn json(&self) -> Value {
        if self.count == 0 {
            return Value::Null;
        }
        serde_json::json!({
            "count": self.count,
            "min": self.min,
            "avg": self.sum as f64 / self.count as f64,
            "max": self.max,
        })
    }
}

fn segment_timing(evidence: &Evidence, segment: Segment) -> Value {
    let Some((start, end)) = stats::segment_window(evidence, segment) else {
        return Value::Null;
    };
    let [mut latency, mut cpu, mut busy, mut span, mut gfx, mut composition] =
        std::array::from_fn(|_| Durations::default());
    let mut gpu_incomplete_windows = 0;
    let mut gpu_missing_queries = 0;
    let mut gpu_no_common_domain = 0;
    let mut title_queries_lost = 0u128;
    let mut composition_queries_lost = 0;

    for event in &evidence.events {
        if let EventKind::Present {
            outcome: PresentOutcome::Accepted,
            timing,
            ..
        } = event.kind
            && start <= event.at_ns
            && event.at_ns < end
        {
            latency.record(timing.sim_to_present_ns);
            cpu.record(timing.cpu_busy_ns);
            busy.record(timing.gpu_busy_ns);
            span.record(timing.gpu_span_ns);
            gfx.record(timing.gfx_busy_ns);
            composition.record(timing.composition_gpu_span_ns);
            title_queries_lost += u128::from(timing.title_queries_lost);
            match timing.gpu_status {
                GpuTimingStatus::Measured => {}
                GpuTimingStatus::IncompleteWindow => gpu_incomplete_windows += 1,
                GpuTimingStatus::MissingQuery => gpu_missing_queries += 1,
                GpuTimingStatus::NoCommonDomain => gpu_no_common_domain += 1,
            }
            composition_queries_lost += u64::from(timing.composition_query_lost);
        }
    }
    serde_json::json!({
        "sim_to_present_ns": latency.json(),
        "cpu_busy_ns": cpu.json(),
        "gpu_busy_ns": busy.json(),
        "gpu_span_ns": span.json(),
        "gfx_busy_ns": gfx.json(),
        "composition_gpu_span_ns": composition.json(),
        "gpu_incomplete_windows": gpu_incomplete_windows,
        "gpu_missing_queries": gpu_missing_queries,
        "gpu_no_common_domain": gpu_no_common_domain,
        "title_queries_lost": title_queries_lost.min(u64::MAX as u128) as u64,
        "composition_queries_lost": composition_queries_lost,
    })
}

fn check_allowlist(value: &Value, before_schema_5: bool) -> Result<(), Error> {
    let report = object(value, "the report")?;
    let or_older = |keys: &[&'static str], older: &[&'static str]| {
        let mut keys = keys.to_vec();
        if before_schema_5 {
            keys.extend_from_slice(older);
        }
        keys
    };
    allowed(report, &or_older(&REPORT_KEYS, &BEFORE_SCHEMA_5_REPORT_KEYS), "the report")?;
    let statistics_keys = or_older(&STATISTICS_KEYS, &BEFORE_SCHEMA_5_STATISTICS_KEYS);
    let hud = object(member(report, "hud")?, "hud")?;
    allowed(hud, &["levels", "overhead_included"], "hud")?;
    allow_array_entries(hud, "levels", &["at_ns", "level"])?;
    let timing = object(member(report, "timing")?, "timing")?;
    allowed(timing, &["hud"], "timing")?;
    let hud_timing = object(member(timing, "hud")?, "HUD timing")?;
    allowed(hud_timing, &HUD_TIMING_KEYS, "HUD timing")?;
    for metric in HUD_TIMING_KEYS {
        allow_optional(hud_timing, metric, &HUD_DURATION_KEYS)?;
    }
    let evidence = object(member(report, "evidence")?, "evidence")?;
    allowed(evidence, &or_older(&EVIDENCE_KEYS, &BEFORE_SCHEMA_5_EVIDENCE_KEYS), "evidence")?;
    let provenance = object(member(evidence, "provenance")?, "provenance")?;
    allowed(provenance, &PROVENANCE_KEYS, "provenance")?;
    allow_optional(provenance, "radv_library", &RADV_LIBRARY_KEYS)?;
    allow_optional(provenance, "mesa_pin", &MESA_PIN_KEYS)?;
    if let Some(radv) = provenance.get("radv_library").filter(|value| !value.is_null()) {
        let radv = object(radv, "radv_library")?;
        match radv.get("source").and_then(Value::as_str) {
            Some("bundled" | "manifest" | "vk_driver_files" | "system") => {}
            _ => return Err(invalid("invalid RADV library source".into())),
        }
        if !radv.get("bundled").is_some_and(Value::is_boolean) {
            return Err(invalid("invalid RADV bundled flag".into()));
        }
    }
    if let Some(pin) = provenance.get("mesa_pin").filter(|value| !value.is_null()) {
        let pin = object(pin, "mesa_pin")?;
        match pin.get("status").and_then(Value::as_str) {
            Some("match" | "stale" | "unknown" | "not-bundled") => {}
            _ => return Err(invalid("invalid Mesa patch pin status".into())),
        }
    }
    allow_optional(provenance, "shader_object_cache", &["key", "listed"])?;
    if let Some(cache) = provenance.get("shader_object_cache").and_then(Value::as_object) {
        let key = cache.get("key").and_then(Value::as_str);
        // The store names its own directory (`v2-<hash>` today); a later version bump renames it.
        if !key.is_some_and(|key| {
            (1..=64).contains(&key.len())
                && key.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'z' | b'-'))
        }) || cache.get("listed").and_then(Value::as_u64).is_none()
        {
            return Err(invalid("invalid shader-object cache observation".into()));
        }
    }
    allow_optional(evidence, "checks", &BEFORE_SCHEMA_5_CHECK_KEYS)?;
    if let Some(checks) = evidence.get("checks").and_then(Value::as_object) {
        allow_optional(checks, "peak_gtt", &["status", "percent"])?;
    }
    allow_optional(evidence, "requirements", &BEFORE_SCHEMA_5_REQUIREMENTS_KEYS)?;
    if let Some(requirements) = evidence.get("requirements").and_then(Value::as_object) {
        allow_optional(requirements, "qualification", &BEFORE_SCHEMA_5_QUALIFICATION_KEYS)?;
    }
    allow_optional(report, "verdict", &BEFORE_SCHEMA_5_VERDICT_KEYS)?;
    let events = member(evidence, "events")?
        .as_array()
        .ok_or_else(|| invalid("evidence events are not a list".to_owned()))?;
    for event in events {
        let event = object(event, "an event")?;
        allowed(event, &EVENT_KEYS, "an event")?;
        allow_optional(event, "work", &WORK_KEYS)?;
        allow_optional(event, "timing", &TIMING_KEYS)?;
        allow_array_entries(event, "levels", &["at_ns", "level"])?;
        allow_array_entries(event, "sampler", &["start_ns", "end_ns"])?;
        allow_array_entries(event, "losses", &["start_ns", "end_ns"])?;
    }
    let diagnosis = object(member(report, "diagnosis")?, "diagnosis")?;
    allowed(diagnosis, &DIAGNOSIS_KEYS, "diagnosis")?;
    if let Some(rush) = diagnosis.get("rush_hour") {
        let rush = object(rush, "rush hour")?;
        allowed(
            rush,
            &["peak_vram_bytes", "total", "scenes", "first_pass"],
            "rush hour",
        )?;
        let scenes = member(rush, "scenes")?
            .as_array()
            .ok_or_else(|| invalid("missing scenes".into()))?;
        for slice in scenes
            .iter()
            .chain([member(rush, "total")?])
            .chain(rush.get("first_pass"))
        {
            allowed(object(slice, "scene")?, &SLICE_KEYS, "scene")?;
        }
    }
    let segments = member(diagnosis, "segments")?
        .as_array()
        .ok_or_else(|| invalid("diagnosis segments are not a list".into()))?;
    for segment in segments {
        let segment = object(segment, "a segment diagnosis")?;
        allowed(segment, &SEGMENT_KEYS, "a segment diagnosis")?;
        check_statistics(segment, &statistics_keys)?;
        allow_optional(segment, "timing", &TIMING_SUMMARY_KEYS)?;
        if let Some(timing) = segment.get("timing").and_then(Value::as_object) {
            for metric in &TIMING_SUMMARY_KEYS[..6] {
                allow_optional(timing, metric, &DURATION_KEYS)?;
            }
        }
        allow_optional(segment, "observed_work", &WORK_KEYS)?;
        let frames = member(segment, "worst_frames")?
            .as_array()
            .ok_or_else(|| invalid("worst frames are not a list".into()))?;
        for frame in frames {
            let frame = object(frame, "a worst frame")?;
            allowed(frame, &FRAME_KEYS, "a worst frame")?;
            allow_optional(frame, "work", &WORK_KEYS)?;
        }
    }
    allow_optional(report, "shown", &SHOWN_STATISTICS_KEYS)?;
    check_statistics(report, &statistics_keys)
}

fn allow_array_entries(parent: &Map<String, Value>, key: &str, keys: &[&str]) -> Result<(), Error> {
    if let Some(value) = parent.get(key).filter(|value| !value.is_null()) {
        let entries = value.as_array().ok_or_else(|| invalid(format!("{key} is not a list")))?;
        for entry in entries {
            allowed(object(entry, key)?, keys, key)?;
        }
    }
    Ok(())
}

fn allow_optional(parent: &Map<String, Value>, key: &str, keys: &[&str]) -> Result<(), Error> {
    if let Some(value) = parent.get(key).filter(|value| !value.is_null()) {
        allowed(object(value, key)?, keys, key)?;
    }
    Ok(())
}

fn check_statistics(parent: &Map<String, Value>, keys: &[&str]) -> Result<(), Error> {
    if let Some(statistics) = parent.get("statistics").filter(|value| !value.is_null()) {
        let statistics = object(statistics, "statistics")?;
        allowed(statistics, keys, "statistics")?;
        for key in ["mean_fps", "median_frame_ms", "max_frame_ms"] {
            number(statistics, key)?;
        }
        for key in [
            "low_1_percent_fps",
            "low_0_1_percent_fps",
            "p99_frame_ms",
            "p999_frame_ms",
        ] {
            if statistics.get(key).is_some_and(|value| !value.is_null()) {
                number(statistics, key)?;
            }
        }
    }
    Ok(())
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, Error> {
    value
        .as_object()
        .ok_or_else(|| invalid(format!("{what} is not an object")))
}

fn member<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a Value, Error> {
    object
        .get(key)
        .ok_or_else(|| invalid(format!("{key} is missing")))
}

fn allowed(object: &Map<String, Value>, allowlist: &[&str], what: &str) -> Result<(), Error> {
    match object.keys().find(|key| !allowlist.contains(&key.as_str())) {
        Some(key) => Err(invalid(format!(
            "{what} carries {key}, which is not in the shareable allowlist"
        ))),
        None => Ok(()),
    }
}

fn number(object: &Map<String, Value>, key: &str) -> Result<(), Error> {
    member(object, key)?
        .is_number()
        .then_some(())
        .ok_or_else(|| invalid(format!("statistics {key} is not a finite number")))
}

fn check_text(value: &Value) -> Result<(), Error> {
    match value {
        Value::String(text) => public(text),
        Value::Array(items) => items.iter().try_for_each(check_text),
        Value::Object(map) => map.values().try_for_each(check_text),
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

fn public(text: &str) -> Result<(), Error> {
    let bounded = !text.is_empty() && text.len() <= MAX_TEXT;
    let printable = text.chars().all(|c| c.is_ascii_graphic() || c == ' ');
    let no_path = !text.contains(['/', '\\', '~', '@']);
    if bounded && printable && no_path {
        return Ok(());
    }
    Err(invalid(
        "a string in the report would carry a path or nonprintable text".to_owned(),
    ))
}

fn invalid(reason: String) -> Error {
    Error::InvalidEvidence(reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmark::{
        CacheState, Clock, Event, EventKind, Evidence, MonotonicNs, PresentId, PresentOutcome,
        Provenance, RouteHash, RunId, Segment, Statistics, provenance,
    };

    fn report() -> Report {
        Report {
            schema_version: SCHEMA_VERSION,
            evidence: Evidence {
                run_id: RunId("0b5f3c7e".to_owned()),
                route_hash: Some(RouteHash("ab".repeat(32))),
                clock: Clock::Monotonic,
                launch_snapshot: None,
                provenance: Provenance {
                    pengvin_revision: Some("35f2ffaf".to_owned()),
                    pengvin_dirty: Some(false),
                    title_build_id: Some("00112233445566778899AABBCCDDEEFF1".to_owned()),
                    cpu: Some("AMD Ryzen 7 9800X3D 8-Core Processor".to_owned()),
                    gpu: Some("AMD Navi 48 [Radeon RX 9070 9070 XT 9070 GRE]".to_owned()),
                    driver: Some("radv library 0123456789abcdef".to_owned()),
                    kernel_release: Some("6.17.9-arch1-1".to_owned()),
                    cache: Some(CacheState::Warm),
                    shader_object_cache: None,
                    render_extent_px: Some([2560, 1440]),
                    output_extent_px: Some([3840, 2160]),
                    upscaler: Some("quality".to_owned()),
                    frame_generation: Some(false),
                    radv_library: None,
                    mesa_pin: None,
                },
                events: vec![
                    Event {
                        seq: 1,
                        at_ns: MonotonicNs(0),
                        kind: EventKind::SegmentStarted {
                            segment: Segment::Warmup,
                        },
                    },
                    Event {
                        seq: 2,
                        at_ns: MonotonicNs(10),
                        kind: EventKind::Present {
                            present_id: PresentId(1),
                            outcome: PresentOutcome::Accepted,
                            work: None,
                            timing: Default::default(),
                        },
                    },
                ],
            },
            statistics: None,
        }
    }

    fn statistics() -> Statistics {
        Statistics {
            interval_count: 100,
            mean_fps: 60.0,
            low_1_percent_fps: Some(50.0),
            low_0_1_percent_fps: None,
            median_frame_ms: 16.6,
            p99_frame_ms: Some(20.0),
            p999_frame_ms: None,
            max_frame_ms: 25.0,
            sampled_peak_ram_bytes: Some(1 << 30),
            sampled_peak_vram_bytes: None,
        }
    }

    #[test]
    fn statistics_are_exported_only_when_measured_intervals_exist() {
        use crate::benchmark::{cli, stats::test_fixture::complete_run};

        for intervals in [&[16][..], &[]] {
            let report = cli::report(complete_run(intervals));
            let json = shareable(&report).unwrap();

            if intervals.is_empty() {
                assert_eq!(json["statistics"], Value::Null);
            } else {
                assert_eq!(json["statistics"]["interval_count"], 1);
                assert_eq!(json["statistics"]["max_frame_ms"], 16.0);
            }
        }
    }

    #[test]
    fn an_extra_key_is_refused_by_the_allowlist() {
        let mut value = shareable(&report()).unwrap();
        value["evidence"]["provenance"]["hostname"] = Value::String("bench-host".to_owned());
        assert!(check_allowlist(&value, false).is_err());
        value["evidence"]["provenance"]
            .as_object_mut()
            .unwrap()
            .remove("hostname");
        assert!(check_allowlist(&value, false).is_ok());
    }

    #[test]
    fn radv_identity_and_mesa_pin_are_allowlisted_without_paths() {
        use crate::benchmark::RadvLibrary;
        use crate::run::driver::RadvSource;
        use crate::setup::mesa::{MesaPinReport, MesaPinStatus};

        let mut report = report();
        report.evidence.provenance.radv_library = Some(RadvLibrary {
            source: RadvSource::Bundled,
            bundled: true,
            library: Some("libvulkan_radeon.so".to_owned()),
            build_id: Some("a".repeat(64)),
            path_id: Some("b".repeat(64)),
        });
        report.evidence.provenance.mesa_pin = Some(MesaPinReport {
            status: MesaPinStatus::Match,
            expected: Some(format!("{} {}", "c".repeat(40), "d".repeat(64))),
            built: Some(format!("{} {}", "c".repeat(40), "d".repeat(64))),
            warning: None,
        });
        let value = shareable(&report).unwrap();
        assert_eq!(value["evidence"]["provenance"]["radv_library"]["source"], "bundled");
        assert_eq!(value["evidence"]["provenance"]["radv_library"]["bundled"], true);
        assert_eq!(value["evidence"]["provenance"]["mesa_pin"]["status"], "match");
        assert!(check_allowlist(&value, false).is_ok());

        let mut extra = value.clone();
        extra["evidence"]["provenance"]["radv_library"]["hostname"] = Value::String("host".into());
        assert!(check_allowlist(&extra, false).is_err());

        let mut binary = value.clone();
        binary["evidence"]["provenance"]["mesa_pin"]["status"] = Value::String("not-bundled".into());
        assert!(check_allowlist(&binary, false).is_ok());
        binary["evidence"]["provenance"]["mesa_pin"]["status"] = Value::String("other".into());
        assert!(check_allowlist(&binary, false).is_err());

        let mut path = value;
        path["evidence"]["provenance"]["radv_library"]["library"] =
            Value::String("/home/user/libvulkan_radeon.so".into());
        assert!(check_text(&path).is_err());
    }

    #[test]
    fn paths_and_control_characters_in_report_text_are_refused() {
        let cases = [
            ("AMD Navi 48 [Radeon RX 9070 9070 XT]", true),
            ("/home/user/.cache/mesa", false),
            ("/home/USER/GAME", false),
            ("a\nsecond line", false),
        ];
        for (text, want) in cases {
            assert_eq!(public(text).is_ok(), want, "case {text:?}");
        }
    }

    #[test]
    fn a_report_with_a_non_finite_statistic_is_refused() {
        let mut report = report();
        report.evidence = stats::test_fixture::complete_run(&[16, 20]);
        let mut stats = statistics();
        stats.mean_fps = f64::NAN;
        report.statistics = Some(stats);
        assert!(shareable(&report).is_err());
    }

    #[test]
    fn the_export_reports_hud_cost_only_for_the_measured_window() {
        let mut report = report();
        report.evidence = stats::test_fixture::complete_run(&[16, 20]);
        let json = shareable(&report).unwrap();
        assert_eq!(json["schema_version"], SCHEMA_VERSION);
        assert_eq!(json["lows_definition"], pengvin_core::bench_stats::LOWS_DEFINITION);
        assert_eq!(json["hud"]["overhead_included"], true);
        assert_eq!(json["hud"]["levels"][0]["level"], "ultra");
        assert_eq!(json["timing"]["hud"], serde_json::json!({
            "cpu_present_ns": { "total": 36, "p50": 12, "p99": 12 },
            "cpu_sampler_ns": { "total": 525, "p50": 0, "p99": 525 },
            "gpu_compose_ns": { "total": 51, "p50": 17, "p99": 17 },
        }));
        let mut legacy = json;
        legacy["schema_version"] = 3.into();
        for field in ["lows_definition", "hud", "timing"] {
            legacy.as_object_mut().unwrap().remove(field);
        }
        let events = legacy["evidence"]["events"].as_array_mut().unwrap();
        events.retain(|event| event["event"] != "hud_run");
        for event in events {
            if let Some(timing) = event["timing"].as_object_mut() {
                timing.remove("hud_cpu_present_ns");
                timing.remove("hud_gpu_compose_ns");
            }
        }
        assert_eq!(serde_json::from_value::<Report>(legacy).unwrap().schema_version, 3);
    }

    #[test]
    fn a_report_is_written_as_one_versioned_file() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("benchmark.json");
        std::fs::write(&destination, b"old").unwrap();
        write(&report(), &destination).unwrap();
        let written: Value = serde_json::from_slice(&std::fs::read(&destination).unwrap()).unwrap();
        assert_eq!(written["schema_version"], SCHEMA_VERSION);
        assert_eq!(written["evidence"]["clock"], "monotonic");
        let files: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(files.len(), 1, "the export left a temporary file behind");
    }

    #[test]
    fn a_written_export_validates_for_its_own_run_id_only() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("benchmark.json");
        write(&report(), &destination).unwrap();
        let bytes = std::fs::read(&destination).unwrap();
        assert!(validated_export(&bytes, "0b5f3c7e").is_ok());
        assert!(validated_export(&bytes, "0123456789abcdef0123456789abcdef").is_err());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o644,
            "an export is meant to be shared, not owner-only"
        );
    }

    #[test]
    fn the_export_stays_bound_to_the_run_and_uses_the_captured_launch_values() {
        let mut report = report();
        let mut env = std::collections::BTreeMap::from([("MANGOHUD".into(), "0".into())]);
        let mut settings = [pengvin_core::config::Entry {
            key: "display.hdr".into(),
            value: Some(toml::Value::Boolean(false)),
            source: pengvin_core::config::Source::Default,
            title: String::new(),
            help: "",
            group: "",
            diagnostic: false,
            shape: pengvin_core::config::Shape::Switch,
        }];
        report.evidence.launch_snapshot = Some(provenance::sanitize_snapshot(
            report.evidence.run_id.clone(),
            env.clone(),
            settings.clone(),
        ));
        env.insert("MANGOHUD".into(), "1".into());
        settings[0].value = Some(toml::Value::Boolean(true));
        let later = provenance::sanitize_snapshot(RunId("later".into()), env, settings);

        let launch = &shareable(&report).unwrap()["evidence"]["launch_snapshot"];
        assert_eq!(launch["env"]["MANGOHUD"], false);
        assert_eq!(launch["settings"]["display.hdr"]["value"], false);
        report.evidence.launch_snapshot = Some(later);
        assert!(shareable(&report).is_err());
    }

    #[test]
    fn a_tampered_snapshot_cannot_export_a_secret_under_an_allowed_key() {
        let mut report = report();
        report.evidence.launch_snapshot = Some(
            serde_json::from_value(serde_json::json!({
                "run_id": report.evidence.run_id,
                "env": {"RADV_DEBUG": ["nocache", "private-host"]},
                "dropped_env": 0,
                "settings": {},
                "dropped_settings": 0,
            }))
            .unwrap(),
        );
        assert!(shareable(&report).is_err());
    }

    #[test]
    fn the_export_keeps_segment_work_worst_frames_and_known_loss() {
        use crate::benchmark::stats::test_fixture::complete_run;
        use pengvin_gpu::frame::{PresentOutcome as GpuOutcome, PresentSample};

        let mut report = report();
        report.evidence = complete_run(&[16, 200, 16, 16, 16, 16, 16, 16, 16, 16, 16]);
        let events = &mut report.evidence.events;
        let frame = events
            .iter_mut()
            .find(|event| {
                matches!(
                    event.kind,
                    EventKind::Present {
                        present_id: PresentId(4),
                        ..
                    }
                )
            })
            .unwrap();
        *frame = PresentSample {
            epoch: 1,
            seq: frame.seq,
            at_ns: frame.at_ns.0,
            present_id: 4,
            outcome: GpuOutcome::Accepted,
            draws: 93,
            urgent_compiles: 2,
            urgent_links: 3,
            hold_ns: 150_000_000,
            timing: pengvin_gpu::frame::PresentTiming {
                cpu_busy_ns: Some(23),
                composition_gpu_span_ns: Some(17),
                ..Default::default()
            },
        }
        .into();
        let EventKind::Flush { lost_events, .. } = &mut events.last_mut().unwrap().kind else {
            panic!("expected fixture flush");
        };
        *lost_events = 7;
        report.statistics = stats::measured(&report.evidence);

        let json = shareable(&report).unwrap();
        assert_eq!(json["statistics"]["interval_count"], 11);
        assert_eq!(json["diagnosis"]["reported_lost_events"], 7);
        let segments = json["diagnosis"]["segments"].as_array().unwrap();
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0]["statistics"], Value::Null);
        assert_eq!(segments[2]["observed_work"], Value::Null);
        let measured = &segments[1];
        assert_eq!(measured["work_samples"], 12);
        assert_eq!(measured["timing"]["cpu_busy_ns"], serde_json::json!({
            "count": 1, "min": 23, "avg": 23.0, "max": 23,
        }));
        assert_eq!(measured["timing"]["gpu_busy_ns"], Value::Null);
        assert_eq!(measured["timing"]["composition_gpu_span_ns"]["max"], 17);
        assert_eq!(
            measured["observed_work"],
            serde_json::json!({
                "draws": 93, "urgent_compiles": 2, "urgent_links": 3, "hold_ns": 150_000_000,
            })
        );
        let worst = measured["worst_frames"].as_array().unwrap();
        assert_eq!(worst.len(), 10);
        assert_eq!(worst[0]["present_id"], 4);
        assert_eq!(worst[0]["interval_ns"], 200_000_000);
        assert_eq!(worst[0]["work"]["urgent_links"], 3);
    }
}
