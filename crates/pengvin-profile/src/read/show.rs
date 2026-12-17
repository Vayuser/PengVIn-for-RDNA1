use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::cpu::{Cpu, gather, module_line};
use super::text::{clock, grouped, joined, length, ms, percent, percentile, size};
use super::{Recording, Symbols};
use crate::EXTENSION;
use crate::schema::{SWITCH_IN, SWITCH_OUT, SWITCH_PREEMPTED};

pub fn recordings(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == EXTENSION) && !path.is_symlink())
        .collect();
    found.sort();
    found
}

pub fn find(dir: &Path, run: Option<&str>) -> Result<PathBuf, String> {
    let all = recordings(dir);
    match run {
        Some(run) if Path::new(run).is_file() => Ok(PathBuf::from(run)),
        Some(run) => {
            let named: Vec<&PathBuf> = all
                .iter()
                .filter(|path| path.file_stem().is_some_and(|stem| stem.to_string_lossy().starts_with(run)))
                .collect();
            match named.as_slice() {
                [one] => Ok((*one).clone()),
                [] => Err(format!("no recording named {run} in {}", dir.display())),
                many => Err(format!(
                    "{run} names {} recordings: {}",
                    many.len(),
                    many.iter().filter_map(|path| path.file_stem()).map(|stem| stem.to_string_lossy()).collect::<Vec<_>>().join(", ")
                )),
            }
        }
        None => all.last().cloned().ok_or_else(|| format!("no recording in {}: make one with pengvin run --profiling", dir.display())),
    }
}

pub(crate) struct Times {
    pub count: usize,
    pub mean: u64,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
    pub max: u64,
    pub hitch: u64,
    pub hitches: usize,
    pub in_hitches: u64,
}

pub(crate) fn times(recording: &Recording, from: u64, to: u64) -> Times {
    let mut took: Vec<u64> = recording.frames_in(from, to).iter().filter(|frame| recording.steady_stamps(frame.frame).is_some()).map(|frame| frame.took).collect();
    took.sort_unstable();
    let p50 = percentile(&took, 50);
    let hitch = (p50 * 2).max(p50 + 8_000_000);
    Times {
        count: took.len(),
        mean: took.iter().sum::<u64>().checked_div(took.len() as u64).unwrap_or(0),
        p50,
        p95: percentile(&took, 95),
        p99: percentile(&took, 99),
        max: took.last().copied().unwrap_or(0),
        hitch,
        hitches: took.iter().filter(|&&took| took > hitch).count(),
        in_hitches: took.iter().filter(|&&took| took > hitch).sum(),
    }
}

pub fn list(dir: &Path, json: bool) -> Result<String, String> {
    let rows: Vec<(String, Option<Recording>)> = recordings(dir)
        .into_iter()
        .map(|path| (path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default(), Recording::open(&path).ok()))
        .collect();
    if json {
        let all: Vec<Value> = rows
            .iter()
            .map(|(run, recording)| match recording {
                Some(recording) => {
                    let times = times(recording, 0, u64::MAX);
                    json!({
                        "run": run,
                        "seconds": recording.ended as f64 / 1e9,
                        "frames": times.count,
                        "p50_ms": times.p50 as f64 / 1e6,
                        "p99_ms": times.p99 as f64 / 1e6,
                        "bytes": recording.bytes(),
                        "commit": recording.meta.get("commit"),
                        "marks": recording.fact("marks"),
                        "whole": recording.whole(),
                        "sample_loss_ceiling": recording.sample_loss_ceiling(),
                    })
                }
                None => json!({"run": run, "unreadable": true}),
            })
            .collect();
        return Ok(format!("{}\n", Value::Array(all)));
    }
    if rows.is_empty() {
        return Ok(format!("no recording in {}: make one with pengvin run --profiling\n", dir.display()));
    }
    let mut out = String::new();
    let _ = writeln!(out, "{:<24} {:>7} {:>7} {:>7} {:>7} {:>9}  {:<8}", "run", "length", "frames", "p50 ms", "p99 ms", "size", "commit");
    for (run, recording) in &rows {
        let Some(recording) = recording else {
            let _ = writeln!(out, "{run:<24} unreadable");
            continue;
        };
        let times = times(recording, 0, u64::MAX);
        let mut notes = Vec::new();
        match recording.fact("marks") {
            0 => {}
            1 => notes.push("1 mark".to_owned()),
            marks => notes.push(format!("{marks} marks")),
        }
        if !recording.whole() {
            notes.push("cut short".to_owned());
        }
        if let Some(lost) = recording.sample_loss_ceiling() {
            notes.push(format!("up to {:.1}% of cpu samples lost", lost * 100.0));
        }
        let _ = writeln!(
            out,
            "{:<24} {:>7} {:>7} {:>7} {:>7} {:>9}  {:<8}  {}",
            run,
            length(recording.ended),
            times.count,
            ms(times.p50),
            ms(times.p99),
            size(recording.bytes()),
            recording.meta.get("commit").map_or("", String::as_str),
            notes.join(", ")
        );
    }
    Ok(out)
}

fn grew(recording: &Recording, index: usize, stream: u32, typical: u64, symbols: &Symbols) -> Vec<(String, u64)> {
    let now = recording.leaves(index, stream, symbols);
    let before: Vec<usize> = (0..index).rev().filter(|&at| recording.frames[at].took <= typical * 3 / 2).take(3).collect();
    let mut usual: BTreeMap<String, u64> = BTreeMap::new();
    for &at in &before {
        for (leaf, nanos) in recording.leaves(at, stream, symbols) {
            *usual.entry(leaf).or_default() += nanos / before.len() as u64;
        }
    }
    let over = recording.frames[index].took.saturating_sub(typical);
    let least = (over / 20).max(200_000);
    let mut grown: Vec<(String, u64)> = now
        .into_iter()
        .map(|(leaf, nanos)| {
            let was = usual.get(&leaf).copied().unwrap_or(0);
            (leaf, nanos.saturating_sub(was))
        })
        .filter(|&(_, more)| more >= least)
        .collect();
    grown.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    grown.truncate(3);
    grown
}

fn cause(grown: &[(String, u64)]) -> String {
    if grown.is_empty() {
        return "nothing on the frame's own thread stands out".to_owned();
    }
    grown.iter().map(|(leaf, more)| format!("+{} {leaf}", ms(*more))).collect::<Vec<_>>().join(" · ")
}

fn on_cpu(recording: &Recording, from: u64, to: u64) -> BTreeMap<u32, u64> {
    let mut out: BTreeMap<u32, u64> = BTreeMap::new();
    if from == 0 && to == u64::MAX {
        for row in recording.thread_totals() {
            out.insert(row[0] as u32, row[1]);
        }
        return out;
    }
    let mut since: BTreeMap<u32, Option<u64>> = BTreeMap::new();
    for [at, stream, _, how] in recording.switches(from, to) {
        let stream = stream as u32;
        let how = how as u8;
        match since.entry(stream).or_insert(if how == SWITCH_IN { None } else { Some(from) }) {
            on @ Some(_) if how == SWITCH_OUT || how == SWITCH_PREEMPTED => {
                let began = on.take().unwrap_or(from).max(from);
                if at > began {
                    *out.entry(stream).or_default() += at - began;
                }
            }
            on @ None if how == SWITCH_IN => *on = Some(at),
            _ => {}
        }
    }
    for (stream, on) in since {
        if let Some(began) = on
            && to > began.max(from)
        {
            *out.entry(stream).or_default() += to.min(recording.ended) - began.max(from);
        }
    }
    out
}

fn system(recording: &Recording, from: u64, to: u64) -> Vec<String> {
    let all = recording.system();
    let seen: Vec<(&str, &str, Vec<u64>)> = all
        .iter()
        .map(|(name, unit, values)| (name.as_str(), unit.as_str(), values.iter().filter(|&&(at, _)| at >= from && at < to).map(|&(_, value)| value).collect::<Vec<u64>>()))
        .filter(|(_, _, values)| !values.is_empty())
        .collect();
    let mut out = Vec::new();
    let cores: Vec<u64> = seen.iter().filter(|(name, ..)| name.starts_with("cpu ") && name.ends_with("frequency")).flat_map(|(_, _, values)| values.iter().copied()).collect();
    if let (Some(low), Some(high)) = (cores.iter().min(), cores.iter().max()) {
        out.push(format!("cpu {:.2} GHz ({:.2} to {:.2})", cores.iter().sum::<u64>() as f64 / cores.len() as f64 / 1e6, *low as f64 / 1e6, *high as f64 / 1e6));
    }
    if let Some((name, _, values)) = seen.iter().filter(|(_, unit, _)| *unit == "m°C").max_by_key(|(_, _, values)| values.iter().max().copied()) {
        out.push(format!("hottest {name} at {:.0} °C", values.iter().max().copied().unwrap_or(0) as f64 / 1e3));
    }
    let mut stalled = Vec::new();
    for (name, unit, values) in &seen {
        let high = values.iter().max().copied().unwrap_or(0);
        match *unit {
            "%" if *name == "gpu busy" => out.push(format!("{name} {:.0}%, {high}% at most", values.iter().sum::<u64>() as f64 / values.len() as f64)),
            "µW" => out.push(format!("{name} up to {:.0} W", high as f64 / 1e6)),
            "%" => {}
            "MiB" => out.push(format!("{name} up to {} MiB", grouped(high))),
            "bytes" if name.contains("vram used") => {
                let total = all.iter().find(|(found, ..)| *found == name.replace("used", "total")).and_then(|(_, _, values)| values.last()).map_or(0, |&(_, total)| total);
                out.push(format!("{name} up to {} of {}", size(high), size(total)));
            }
            "µs stalled" if high > values[0] => stalled.push(format!("{} {} ms", name.trim_end_matches(" pressure"), ms((high - values[0]) * 1000))),
            _ => {}
        }
    }
    if !stalled.is_empty() {
        out.push(format!("stalled under pressure: {}", stalled.join(", ")));
    }
    out
}

struct Leg {
    place: String,
    first: u64,
    last: u64,
    times: Times,
    card: Option<u64>,
    length: u64,
}

fn steady_card(recording: &Recording, inside: &[super::FrameTime]) -> (u64, Option<u64>) {
    let steady: Vec<_> = inside.iter().copied().filter(|frame| recording.steady_stamps(frame.frame).is_some()).collect();
    let length = steady.iter().map(|frame| frame.took).sum();
    let card = recording.card();
    let busy = (length > 0 && !card.jobs.is_empty()).then(|| {
        super::holds::runs(&steady).into_iter().map(|(from, to)| super::gpu::busy(card, from, to)).sum()
    });
    (length, busy)
}

fn route(recording: &Recording, from: u64, to: u64) -> Vec<Leg> {
    let mut stops: Vec<(u64, u64, String)> = super::diff::segments(recording).into_values().map(|(place, began, ended)| (began, ended, place)).collect();
    stops.sort();
    let (Some(first), Some(last)) = (stops.first().map(|stop| stop.0), stops.last().map(|stop| stop.1)) else {
        return Vec::new();
    };
    stops.insert(0, (0, first, "before the route".to_owned()));
    stops.push((last, u64::MAX, "after the route".to_owned()));
    stops
        .into_iter()
        .filter_map(|(began, ended, place)| {
            let (began, ended) = (began.max(from), ended.min(to));
            let inside = recording.frames_in(began, ended);
            let (first, last) = (inside.first()?, inside.last()?);
            let (length, card) = steady_card(recording, inside);
            Some(Leg { place, first: first.frame, last: last.frame, times: times(recording, began, ended), card, length })
        })
        .collect()
}

pub fn show(recording: &Recording, frames: Option<(u64, u64)>, limit: usize, json: bool) -> Result<String, String> {
    let symbols = recording.symbols();
    let (from, to) = recording.window(frames)?;
    let inside = recording.frames_in(from, to);
    let first = recording.frames.partition_point(|frame| frame.at < from);
    let times = times(recording, from, to);
    let stream = recording.frame_stream();
    let mut worst: Vec<usize> = (first..first + inside.len()).filter(|&at| recording.steady_stamps(recording.frames[at].frame).is_some()).collect();
    worst.sort_by_key(|&at| (std::cmp::Reverse(recording.frames[at].took), at));
    worst.truncate(limit);
    let explained: Vec<(usize, Vec<(String, u64)>)> = super::parallel(&worst, |chunk| {
        chunk.iter().map(|&at| (at, stream.map(|stream| grew(recording, at, stream, times.p50, symbols)).unwrap_or_default())).collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect();
    let marks: Vec<(u64, String)> = recording.marks().into_iter().filter(|&(at, _)| at >= from && at < to).collect();
    let cpu = gather(recording, &Cpu { frames, thread: None, under: None, limit: 0, json })?;
    let sampled = cpu.total();
    let mut by_module: BTreeMap<&str, u64> = BTreeMap::new();
    for row in &cpu.rows {
        *by_module.entry(symbols.module(cpu.leaf(row))).or_default() += row.samples;
    }
    let mut modules: Vec<(String, u64, Vec<(u32, u64)>)> = by_module.into_iter().map(|(module, samples)| (module.to_owned(), samples, Vec::new())).collect();
    modules.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut pools: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for (stream, cpu) in on_cpu(recording, from, to) {
        let pool = pools.entry(recording.pool(stream)).or_default();
        *pool = (pool.0 + 1, pool.1 + cpu);
    }
    let mut pools: Vec<(&str, (usize, u64))> = pools.into_iter().filter(|&(_, (_, cpu))| cpu > 0).collect();
    pools.sort_by_key(|&(pool, (_, cpu))| (std::cmp::Reverse(cpu), pool));
    let on: u64 = pools.iter().map(|&(_, (_, cpu))| cpu).sum();
    let events = recording.fact("events");
    let probes = events as f64 * recording.fact("span_ticks") as f64 / recording.ticks_per_ns() / 2.0;
    let whole_cpu: u64 = recording.thread_totals().iter().map(|row| row[1]).sum();
    let mut warnings = Vec::new();
    if !recording.gpu_stamps && !inside.is_empty() {
        warnings.push("no GPU command timestamps recorded".to_owned());
    }
    if !recording.whole() {
        warnings.push("the recording was cut short: what is here is what reached the file".to_owned());
    }
    if let Some(lost) = recording.sample_loss_ceiling() {
        warnings.push(format!("up to {:.1}% of cpu samples lost across the run; the same ring also carries faults and tagged ops", lost * 100.0));
    }
    if recording.fact("lost_events") > 0 {
        warnings.push(format!("{} events were lost over the run: spans and waits are short", grouped(recording.fact("lost_events"))));
    }
    if recording.fact("lost_switches") > 0 {
        warnings.push(format!("{} scheduling records were lost over the run: the times on cpu and blocked are off around them", grouped(recording.fact("lost_switches"))));
    }
    if whole_cpu > 0 && probes * 100.0 >= whole_cpu as f64 {
        warnings.push(format!("the probes cost {:.1}% of the cpu time recorded", probes * 100.0 / whole_cpu as f64));
    }
    if let Some(why) = recording.summary.get("sampler").and_then(|sampler| sampler.strip_prefix("off: ")) {
        warnings.push(format!("no samples, the sampler was off ({why}): spans, waits and counts only"));
    }
    let system = system(recording, from, to);
    let (length_ns, card_busy) = steady_card(recording, inside);
    let legs = route(recording, from, to);
    if json {
        let value = json!({
            "run": recording.meta.get("run"),
            "path": recording.path,
            "commit": recording.meta.get("commit"),
            "profile": recording.meta.get("profile"),
            "seconds": recording.ended as f64 / 1e9,
            "warnings": warnings,
            "frames": {
                "count": times.count,
                "excluded": inside.len() - times.count,
                "seconds": length_ns as f64 / 1e9,
                "mean_ms": times.mean as f64 / 1e6,
                "p50_ms": times.p50 as f64 / 1e6,
                "p95_ms": times.p95 as f64 / 1e6,
                "p99_ms": times.p99 as f64 / 1e6,
                "max_ms": times.max as f64 / 1e6,
                "hitches": times.hitches,
                "hitch_over_ms": times.hitch as f64 / 1e6,
                "ms_in_hitches": times.in_hitches as f64 / 1e6,
            },
            "cpu": {
                "sampled_ms": (sampled * cpu.period) as f64 / 1e6,
                "modules": modules.iter().take(8).map(|(module, samples, _)| json!({"module": module, "ms": (samples * cpu.period) as f64 / 1e6})).collect::<Vec<_>>(),
                "threads": pools.iter().take(8).map(|&(pool, (count, cpu))| json!({"thread": pool, "threads": count, "on_cpu_ms": cpu as f64 / 1e6})).collect::<Vec<_>>(),
            },
            "card": card_busy.map(|busy| json!({"busy_share": busy as f64 / length_ns.max(1) as f64, "busy_ms_a_frame": busy as f64 / times.count.max(1) as f64 / 1e6})),
            "route": legs.iter().map(|leg| json!({
                "where": leg.place,
                "first_frame": leg.first,
                "last_frame": leg.last,
                "frames": leg.times.count,
                "mean_ms": leg.times.mean as f64 / 1e6,
                "p99_ms": leg.times.p99 as f64 / 1e6,
                "card_busy_share": leg.card.map(|busy| busy as f64 / leg.length.max(1) as f64),
            })).collect::<Vec<_>>(),
            "system": system,
            "worst": explained.iter().map(|(at, grown)| json!({
                "frame": recording.frames[*at].frame,
                "at_ms": recording.frames[*at].at as f64 / 1e6,
                "ms": recording.frames[*at].took as f64 / 1e6,
                "grew": grown.iter().map(|(leaf, more)| json!({"what": leaf, "ms": *more as f64 / 1e6})).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "marks": marks.iter().map(|(at, _)| json!({
                "at_ms": *at as f64 / 1e6,
                "frame": recording.frame_at(*at).map(|index| recording.frames[index].frame),
            })).collect::<Vec<_>>(),
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let mut head = vec![format!("run {}", recording.meta.get("run").cloned().unwrap_or_default()), length(recording.ended)];
    if let Some(commit) = recording.meta.get("commit") {
        head.push(format!("commit {commit}"));
    }
    if let Some(profile) = recording.meta.get("profile").filter(|profile| profile.as_str() != "default") {
        head.push(format!("profile {profile}"));
    }
    if let Some((first, last)) = frames {
        head.push(format!("frames {first}..{last} only, {}", length(length_ns)));
    }
    let _ = writeln!(out, "{}", head.join(" · "));
    for warning in &warnings {
        let _ = writeln!(out, "! {warning}");
    }
    if times.count == 0 {
        let _ = writeln!(out, "frames   {}", if inside.is_empty() { "none in this interval" } else { "only isolated or settling frames; use limits to inspect them" });
    } else {
        let _ = writeln!(
            out,
            "frames   {} · mean {} ms ({:.1} fps) · p50 {} · p95 {} · p99 {} · max {}",
            times.count,
            ms(times.mean),
            1e9 / times.mean.max(1) as f64,
            ms(times.p50),
            ms(times.p95),
            ms(times.p99),
            ms(times.max),
        );
        if times.hitches > 0 {
            let _ = writeln!(out, "         {} over {} ms, {} of the time in them", times.hitches, ms(times.hitch), percent(times.in_hitches, length_ns));
        }
    }
    if sampled > 0 {
        let _ = writeln!(out, "cpu      {} sampled{}: {}", length(sampled * cpu.period), recording.space(), module_line(&modules, sampled));
    }
    if let Some(busy) = card_busy.filter(|_| !inside.is_empty()) {
        let _ = writeln!(out, "card     its graphics engine ran {} of the time, {} ms a frame", percent(busy, length_ns), ms(busy / times.count.max(1) as u64));
    }
    if on > 0 {
        let names: Vec<String> = pools
            .iter()
            .map(|&(pool, (count, cpu))| format!("{pool}{} {}", if count > 1 { format!(" ×{count}") } else { String::new() }, length(cpu)))
            .collect();
        let _ = writeln!(out, "threads  {} on cpu: {}", length(on), joined(&names, 6));
    }
    if sampled > 0 && on > 0 && frames.is_none() {
        let taken = sampled * cpu.period;
        let (sign, rest) = if on >= taken { ("+", on - taken) } else { ("-", taken - on) };
        let _ = writeln!(out, "ledger   cpu: {} on cpu, from the scheduler = {} sampled {sign} {} the samples missed", length(on), length(taken), length(rest));
    }
    if frames.is_none()
        && let Ok(held) = super::mem::mem(recording, &super::mem::Mem { frames: None, deep: false, by: super::mem::By::Owner, filters: &[], limit: 3, json: false })
    {
        for line in held.lines().skip(1) {
            let _ = writeln!(out, "ledger   held {}", line.trim_start());
        }
    }
    let deep = recording.deep_frames();
    if times.count < inside.len() {
        let mut whys: BTreeMap<&str, usize> = BTreeMap::new();
        for why in inside.iter().filter_map(|frame| deep.get(&frame.frame)) {
            *whys.entry(why.as_str()).or_default() += 1;
        }
        let settling = inside.len() - times.count - whys.values().sum::<usize>();
        if settling > 0 { whys.insert("settling", settling); }
        let whys: Vec<String> = whys.iter().map(|(why, count)| format!("{why} ×{count}")).collect();
        let _ = writeln!(out, "timing   {} frames excluded ({}); gpu --deep and mem --deep read isolated frames", inside.len() - times.count, whys.join(", "));
    }
    if !system.is_empty() {
        let _ = writeln!(out, "system   {}", system.join(" · "));
    }
    if !legs.is_empty() {
        let _ = writeln!(out, "\nroute");
        let _ = writeln!(out, "{:>14} {:>7} {:>7} {:>7} {:>9}  where", "frames", "count", "mean ms", "p99", "card ran");
        for leg in &legs {
            let _ = writeln!(
                out,
                "{:>14} {:>7} {:>7} {:>7} {:>9}  {}",
                format!("{}..{}", leg.first, leg.last),
                leg.times.count,
                ms(leg.times.mean),
                ms(leg.times.p99),
                leg.card.map_or_else(String::new, |busy| percent(busy, leg.length)),
                leg.place
            );
        }
    }
    if !explained.is_empty() {
        let _ = writeln!(out, "\nworst frames");
        let _ = writeln!(out, "{:>7} {:>9} {:>7}  what grew against the frames before it, in ms", "frame", "at", "ms");
        for (at, grown) in &explained {
            let frame = recording.frames[*at];
            let _ = writeln!(out, "{:>7} {:>9} {:>7}  {}", frame.frame, clock(frame.at), ms(frame.took), cause(grown));
        }
    }
    if !marks.is_empty() {
        let _ = writeln!(out, "\nmarks, with the slowest of the 30 frames before each");
        for (at, _) in &marks {
            let Some(index) = recording.frame_at(*at) else {
                let _ = writeln!(out, "{:>9}  outside every frame", clock(*at));
                continue;
            };
            let slowest = (index.saturating_sub(30)..=index).max_by_key(|&near| recording.frames[near].took).unwrap_or(index);
            let grown = stream.map(|stream| grew(recording, slowest, stream, times.p50, symbols)).unwrap_or_default();
            let _ = writeln!(
                out,
                "{:>9}  frame {} · frame {} at {} ms: {}",
                clock(*at),
                recording.frames[index].frame,
                recording.frames[slowest].frame,
                ms(recording.frames[slowest].took),
                cause(&grown)
            );
        }
    }
    Ok(out)
}
