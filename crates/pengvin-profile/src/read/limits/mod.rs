pub(crate) mod cpu;
mod gpu;
mod graph;

use super::{Recording, picture};
use crate::schema;
use serde_json::{Value, json};
use std::fmt::Write;

fn ratio(n: u64, d: u64) -> Option<f64> {
    (d > 0).then(|| n as f64 / d as f64)
}

fn show(x: Option<f64>) -> String {
    x.map_or_else(|| "-".to_owned(), |x| format!("{x:.2}"))
}

fn sensors(recording: &Recording, from: u64, to: u64, out: &mut String) -> Vec<Value> {
    let mut result = Vec::new();
    for (name, unit, mut values) in recording.system() {
        if !matches!(
            unit.as_str(),
            "kHz" | "Hz" | "µW" | "m°C" | "%" | "rpm" | "bytes" | "MiB"
        ) || name.starts_with("title io")
        {
            continue;
        }
        values.sort_unstable();
        let mut duration = 0;
        let mut integral = 0u128;
        let (mut low, mut high) = (u64::MAX, 0);
        for (i, &(at, value)) in values.iter().enumerate() {
            if at >= to {
                break;
            }
            let end = values.get(i + 1).map_or(to, |pair| pair.0.min(to));
            let elapsed = end.saturating_sub(at.max(from));
            if elapsed == 0 {
                continue;
            }
            duration += elapsed;
            integral += u128::from(value) * u128::from(elapsed);
            low = low.min(value);
            high = high.max(value);
        }
        if duration == 0 {
            continue;
        }
        let avg = integral as f64 / duration as f64;
        if name.starts_with("amdgpu ") && unit == "Hz" {
            let _ = writeln!(
                out,
                "  {name} · {:.0} MHz time-weighted ({} to {})",
                avg / 1e6,
                low / 1_000_000,
                high / 1_000_000
            );
        }
        if name == "amdgpu power" && unit == "µW" {
            let _ = writeln!(
                out,
                "  board sensor · {:.1} W time-weighted · ~{:.1} J in the interval",
                avg / 1e6,
                integral as f64 / 1e15
            );
        }
        result.push(json!({"sensor":name,"unit":unit,"time_weighted_mean":avg,"min":low,"max":high,"covered_ns":duration,"joules":(unit=="µW").then_some(integral as f64/1e15)}));
    }
    result
}

pub fn report(recording: &Recording, ask: &picture::Ask<'_>) -> Result<String, String> {
    let range = picture::chosen(recording, ask.frames, ask.at)?;
    let frames = recording.frames_in(range.from, range.to);
    if frames.is_empty() {
        return Err("no frames in this interval".to_owned());
    }
    let mut out = String::new();
    let mut groups = Vec::new();
    let _ = writeln!(
        out,
        "frames {}..{} · {} · lost across run: {} perf records, {} events, {} scheduling records",
        range.first,
        range.last,
        if recording.whole() {
            "complete"
        } else {
            "incomplete recording"
        },
        recording.fact("lost_samples"),
        recording.fact("lost_events"),
        recording.fact("lost_switches")
    );
    let mut losses = recording.rows4(
        schema::PERF_LOSS.kind,
        range.from,
        range.to.saturating_sub(1),
        ["t", "cpu", "records", "scheduling"],
    );
    losses.sort_unstable_by_key(|&[t, cpu, count, side]| (std::cmp::Reverse(count), t, cpu, side));
    let reports: Vec<_> = losses
        .iter()
        .take(ask.limit)
        .map(|&[t, cpu, count, side]| {
            let frame = recording.frame_at(t).map(|at| recording.frames[at].frame);
            let ring = if side == 0 {
                "samples, faults and ops"
            } else {
                "scheduling"
            };
            let _ = writeln!(
                out,
                "  {count} lost on cpu {cpu} ({ring}) · reported at {:.3} s",
                t as f64 / 1e9
            );
            json!({"reported_ns":t,"reported_frame":frame,"cpu":cpu,"ring":ring,"records":count})
        })
        .collect();
    let (lost_meta, without_room) = (recording.fact("meta_lost"), recording.fact("threads_without_room"));
    if lost_meta > 0 || without_room > 0 {
        let _ = writeln!(
            out,
            "  {lost_meta} lost metadata records · {without_room} threads without a buffer"
        );
    }
    for (i, name) in ["bare", "stamped", "isolated", "settling"].iter().enumerate() {
        let mut times = Vec::new();
        for frame in frames {
            let id = frame.frame;
            let side = if recording.is_deep(id) {
                2
            } else {
                match recording.steady_stamps(id) {
                    Some(true) => 1,
                    Some(false) => 0,
                    None => 3,
                }
            };
            if side == i {
                times.push(frame.took);
            }
        }
        if times.is_empty() {
            continue;
        }
        times.sort_unstable();
        let mean = times.iter().sum::<u64>() as f64 / times.len() as f64 / 1e6;
        let p99 = super::text::percentile(&times, 99) as f64 / 1e6;
        let _ = writeln!(
            out,
            "  {name:<9} {:>6} frames · {mean:.2} ms · p99 {p99:.2} ms",
            times.len()
        );
        groups.push(json!({"mode":name,"frames":times.len(),"mean_ms":mean,"p99_ms":p99}));
    }
    let _ = writeln!(
        out,
        "\nwork across the entire selection; overlapping times are not additive"
    );
    let sensors = sensors(recording, range.from, range.to, &mut out);
    let cpu = cpu::report(recording, &range, ask.limit, &mut out);
    let gpu = gpu::report(recording, &range, ask.limit, &mut out);
    if ask.json {
        let value = json!({"run":recording.meta.get("run"),"first":range.first,"last":range.last,"complete":recording.whole(),"loss":{"meta":lost_meta,"threads_without_room":without_room,"perf_records":recording.fact("lost_samples"),"events":recording.fact("lost_events"),"scheduling_records":recording.fact("lost_switches"),"notices_in_selection":losses.len(),"largest_notices":reports},"timing":groups,"sensors":sensors,"cpu":cpu,"gpu":gpu});
        Ok(format!("{value}\n"))
    } else {
        Ok(out)
    }
}
