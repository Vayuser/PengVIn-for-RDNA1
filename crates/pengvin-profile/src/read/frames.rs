use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::{Value, json};

use super::frame::{FrameReport, Node, ThreadReport};
use super::text::{api, clock, grouped, joined, ms, percent, percentile};
use super::{Recording, Symbols};

const THREADS_MOST: usize = 8;

struct View<'a> {
    report: &'a FrameReport,
    symbols: &'a Symbols,
    depth: usize,
    floor: u64,
}

impl View<'_> {
    fn sampled(&self, node: &Node, thread: &ThreadReport) -> (Vec<(String, u64)>, u64, usize) {
        if !thread.scheduled || node.wait {
            return (Vec::new(), 0, 0);
        }
        let sampled: u64 = node.samples.values().sum();
        let seen = (sampled * self.report.period).min(node.cpu);
        let mut by: Vec<(u32, u64)> = node.samples.iter().map(|(&function, &samples)| (function, samples)).collect();
        by.sort_by_key(|&(function, samples)| (std::cmp::Reverse(samples), function));
        let least = self.floor.max(node.cpu / 20);
        let shown: Vec<(String, u64)> = by
            .iter()
            .map(|&(function, samples)| (self.symbols.short(function), seen * samples / sampled.max(1)))
            .enumerate()
            .filter(|&(at, (_, took))| took >= least || (at == 0 && seen >= self.floor))
            .map(|(_, shown)| shown)
            .take(4)
            .collect();
        let named: u64 = shown.iter().map(|(_, took)| took).sum();
        (shown, seen - named, by.len())
    }

    fn lines(&self, out: &mut String, node: &Node, depth: usize, thread: &ThreadReport) -> Value {
        let indent = "  ".repeat(depth);
        let inner = "  ".repeat(depth + 1);
        let times = if node.count > 1 { format!(" ×{}", grouped(node.count)) } else { String::new() };
        let own = node.cpu + node.blocked + node.preempted;
        let _ = writeln!(out, "{:>9} {:>9}  {indent}{}{times}", ms(node.total), ms(own), node.label);
        let (functions, rest, all) = self.sampled(node, thread);
        let mut parts = Vec::new();
        for (name, took) in &functions {
            let _ = writeln!(out, "{:>9} {:>9}  {inner}~ {name}", "", ms(*took));
            parts.push(json!({"in": name, "ms": *took as f64 / 1e6}));
        }
        let mut part = |out: &mut String, took: u64, what: String| {
            if took >= self.floor {
                let _ = writeln!(out, "{:>9} {:>9}  {inner}~ {what}", "", ms(took));
                parts.push(json!({"in": what, "ms": took as f64 / 1e6}));
            }
        };
        if thread.scheduled && !node.wait {
            let sampled: u64 = node.samples.values().sum();
            let seen = (sampled * self.report.period).min(node.cpu);
            if all > functions.len() {
                part(out, rest, format!("{} more functions", all - functions.len()));
            }
            part(out, node.cpu - seen, "kernel or unsampled".to_owned());
            part(out, node.blocked, "blocked".to_owned());
            part(out, node.preempted, "preempted".to_owned());
        }
        let mut hidden = (0, 0);
        let mut children = Vec::new();
        for child in &node.children {
            if depth + 1 >= self.depth || child.total < self.floor {
                hidden = (hidden.0 + 1, hidden.1 + child.total);
                continue;
            }
            children.push(self.lines(out, child, depth + 1, thread));
        }
        if hidden.1 >= self.floor {
            let _ = writeln!(out, "{:>9} {:>9}  {inner}{} more spans", ms(hidden.1), "", hidden.0);
        }
        json!({
            "span": node.label,
            "count": node.count,
            "ms": node.total as f64 / 1e6,
            "self_ms": own as f64 / 1e6,
            "self": parts,
            "under": children,
            "hidden": {"spans": hidden.0, "ms": hidden.1 as f64 / 1e6},
        })
    }

    fn thread(&self, out: &mut String, thread: &ThreadReport, frame: bool) -> Value {
        let split = if thread.scheduled {
            format!("cpu {} · blocked {} · preempted {}", ms(thread.cpu), ms(thread.blocked), ms(thread.preempted))
        } else {
            "no scheduling recorded".to_owned()
        };
        let role = if frame { " · the frame's thread" } else { "" };
        let _ = writeln!(out, "\n{}{role} · {split}", thread.name);
        let _ = writeln!(out, "{:>9} {:>9}", "total", "self");
        let root = &thread.root;
        let tree = if root.cpu + root.blocked + root.preempted < self.floor && !root.children.is_empty() {
            let mut all = Vec::new();
            let mut hidden = (0, 0);
            for child in &root.children {
                if child.total < self.floor {
                    hidden = (hidden.0 + 1, hidden.1 + child.total);
                    continue;
                }
                all.push(self.lines(out, child, 0, thread));
            }
            if hidden.1 >= self.floor {
                let _ = writeln!(out, "{:>9} {:>9}  {} more spans", ms(hidden.1), "", hidden.0);
            }
            Value::Array(all)
        } else {
            self.lines(out, root, 0, thread)
        };
        let mut calls = Vec::new();
        for (kind, count, names) in &thread.calls {
            let top: Vec<String> = names.iter().map(|(name, count)| format!("{} {}", api(name), grouped(*count))).collect();
            let _ = writeln!(out, "  {} {}: {}", kind.name(), grouped(*count), joined(&top, 3));
            calls.push(json!({
                "boundary": kind.name(),
                "calls": count,
                "most": names.iter().take(4).map(|(name, count)| json!({"name": api(name), "calls": count})).collect::<Vec<_>>(),
            }));
        }
        if !thread.tallies.is_empty() {
            let top: Vec<String> = thread
                .tallies
                .iter()
                .map(|(name, count, sum, time)| format!("{name} ×{} = {}", grouped(*count), if *time { format!("{} ms", ms(*sum)) } else { grouped(*sum) }))
                .collect();
            let _ = writeln!(out, "  tallies: {}", joined(&top, 4));
        }
        if thread.faults >= 64 {
            let top: Vec<String> = thread.fault_functions.iter().map(|&(function, count)| format!("{} {}", self.symbols.short(function), grouped(count))).collect();
            let _ = writeln!(out, "  page faults {}: {}", grouped(thread.faults), joined(&top, 2));
        }
        json!({
            "thread": thread.name,
            "tid": thread.tid,
            "frame_thread": frame,
            "cpu_ms": thread.cpu as f64 / 1e6,
            "blocked_ms": thread.blocked as f64 / 1e6,
            "preempted_ms": thread.preempted as f64 / 1e6,
            "tree": tree,
            "calls": calls,
            "tallies": thread.tallies.iter().take(4).map(|(name, count, sum, time)| json!({"name": name, "count": count, "sum": sum, "sum_is_ns": time})).collect::<Vec<_>>(),
            "page_faults": thread.faults,
        })
    }
}

pub fn frame(recording: &Recording, number: u64, thread: Option<&str>, depth: usize, json: bool) -> Result<String, String> {
    let index = recording.frame_numbered(number).ok_or_else(|| match (recording.frames.first(), recording.frames.last()) {
        (Some(first), Some(last)) => format!("no frame {number}: the recording has {} to {}", first.frame, last.frame),
        _ => "the recording has no frame: the title never began one".to_owned(),
    })?;
    let symbols = recording.symbols();
    let mask = recording.streams(thread)?;
    let report = recording.frame_report(index, symbols);
    let frame_stream = recording.frame_stream();
    let mut took: Vec<u64> = recording.frames.iter().map(|frame| frame.took).collect();
    took.sort_unstable();
    let usual = percentile(&took, 50);
    let view = View { report: &report, symbols, depth, floor: report.took / 100 };
    let mut out = String::new();
    let _ = writeln!(out, "frame {} · {} · {} ms · the run's p50 is {}", report.frame, clock(report.at), ms(report.took), ms(usual));
    if !report.gpu.is_empty() {
        let spans: Vec<String> = report
            .gpu
            .iter()
            .map(|span| format!("{} {}{}", span.name.trim_start_matches("gpu: "), ms(span.took), if span.count > 1 { format!(" ×{}", span.count) } else { String::new() }))
            .collect();
        let queued = match report.gpu_queued {
            (0, ..) => String::new(),
            (count, total, most) => format!(" · command buffers queued {} ms on average, {} at most", ms(total / count), ms(most)),
        };
        let _ = writeln!(out, "card     busy {} ms ({}){queued} · {}", ms(report.gpu_busy), percent(report.gpu_busy, report.took), joined(&spans, 6));
    }
    let deep = recording.deep_frames().get(&report.frame).map(|why| (why.clone(), super::mem::lived(recording, report.frame)));
    if let Some((why, lived)) = &deep {
        let bound = match lived {
            Some(places) => {
                let whole: u64 = places.iter().map(|&(_, bytes)| bytes).sum();
                let shares: Vec<String> = places.iter().filter(|&&(_, bytes)| bytes > 0).map(|&(place, bytes)| format!("{} {}", place.name(), percent(bytes, whole))).collect();
                format!(" · bound {}: {} (mem --deep --frames {})", super::text::size(whole), shares.join(" · "), report.frame)
            }
            None => String::new(),
        };
        let _ = writeln!(out, "deep     for {why}, each command alone on the card (gpu --deep --frames {}){bound}", report.frame);
    }
    for present in &report.presents {
        let settled = match present.settled {
            Some((at, 0)) => format!("on screen {} ms later", ms(at.saturating_sub(present.handed))),
            Some((at, 1)) => format!("the window system said nothing of it {} ms later", ms(at.saturating_sub(present.handed))),
            Some((at, 2)) => format!("still not on screen {} ms later", ms(at.saturating_sub(present.handed))),
            Some((at, _)) => format!("lost {} ms later", ms(at.saturating_sub(present.handed))),
            None => "never seen on screen".to_owned(),
        };
        let _ = writeln!(out, "present  {} handed to the window system at +{} ms, {settled}", present.id, ms(present.handed - report.at));
    }
    if !report.marks.is_empty() {
        let mut by: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
        for (at, text) in &report.marks {
            by.entry(text).or_default().push(at - report.at);
        }
        let marks: Vec<String> = by
            .iter()
            .map(|(text, at)| match at.as_slice() {
                [only] => format!("{text} at +{}", ms(*only)),
                many => format!("{text} ×{} from +{}", many.len(), ms(many[0])),
            })
            .collect();
        let _ = writeln!(out, "marks    {}", joined(&marks, 6));
    }
    let wanted = |shown: &ThreadReport| mask.as_ref().is_some_and(|mask| mask.get(shown.stream as usize).copied().unwrap_or(false));
    let busy = |shown: &ThreadReport| shown.cpu >= (report.took / 50).max(100_000);
    let mut shown: Vec<&ThreadReport> = match &mask {
        Some(_) => report.threads.iter().filter(|thread| wanted(thread)).collect(),
        None => report.threads.iter().filter(|thread| Some(thread.stream) == frame_stream || busy(thread)).collect(),
    };
    if mask.is_some() && shown.is_empty() {
        return Err(format!("no thread named {} did anything in frame {number}", thread.unwrap_or_default()));
    }
    shown.sort_by_key(|thread| (Some(thread.stream) != frame_stream, std::cmp::Reverse(thread.cpu), thread.stream));
    if mask.is_none() {
        shown.truncate(THREADS_MOST);
    }
    let mut threads = Vec::new();
    for thread in &shown {
        threads.push(view.thread(&mut out, thread, Some(thread.stream) == frame_stream));
    }
    let rest: Vec<&ThreadReport> = report.threads.iter().filter(|thread| !shown.iter().any(|shown| shown.stream == thread.stream)).collect();
    let mut idle = Value::Null;
    if !rest.is_empty() && mask.is_none() {
        let mut pools: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
        for thread in &rest {
            let pool = pools.entry(&thread.pool).or_default();
            *pool = (pool.0 + 1, pool.1 + thread.cpu);
        }
        let mut pools: Vec<(&str, (usize, u64))> = pools.into_iter().collect();
        pools.sort_by_key(|&(pool, (_, cpu))| (std::cmp::Reverse(cpu), pool));
        let cpu: u64 = rest.iter().map(|thread| thread.cpu).sum();
        let names: Vec<String> = pools
            .iter()
            .map(|&(pool, (count, cpu))| format!("{pool}{} {}", if count > 1 { format!(" ×{count}") } else { String::new() }, ms(cpu)))
            .collect();
        let _ = writeln!(out, "\n{} more threads, {} ms of cpu between them: {}", rest.len(), ms(cpu), joined(&names, 8));
        idle = json!({
            "threads": rest.len(),
            "cpu_ms": cpu as f64 / 1e6,
            "most": pools.iter().take(8).map(|&(pool, (count, cpu))| json!({"thread": pool, "threads": count, "cpu_ms": cpu as f64 / 1e6})).collect::<Vec<_>>(),
        });
    }
    if json {
        let value = json!({
            "frame": report.frame,
            "at_ms": report.at as f64 / 1e6,
            "ms": report.took as f64 / 1e6,
            "p50_ms": usual as f64 / 1e6,
            "card": {
                "busy_ms": report.gpu_busy as f64 / 1e6,
                "queued_ms": {"mean": report.gpu_queued.1.checked_div(report.gpu_queued.0).unwrap_or(0) as f64 / 1e6, "most": report.gpu_queued.2 as f64 / 1e6},
                "spans": report.gpu.iter().take(6).map(|span| json!({"name": span.name.trim_start_matches("gpu: "), "count": span.count, "ms": span.took as f64 / 1e6})).collect::<Vec<_>>(),
            },
            "presents": report.presents.iter().map(|present| json!({
                "id": present.id,
                "handed_ms": (present.handed - report.at) as f64 / 1e6,
                "settled_ms": present.settled.map(|(at, _)| at.saturating_sub(present.handed) as f64 / 1e6),
                "settled": present.settled.map(|(_, how)| ["shown", "unseen", "late", "lost"].get(how as usize).copied().unwrap_or("lost")),
            })).collect::<Vec<_>>(),
            "marks": report.marks.iter().take(12).map(|(at, text)| json!({"at_ms": (at - report.at) as f64 / 1e6, "text": text})).collect::<Vec<_>>(),
            "deep": deep.as_ref().map(|(why, lived)| json!({
                "why": why,
                "bound": lived.map(|places| places.iter().map(|&(place, bytes)| (place.name().to_owned(), json!(bytes))).collect::<serde_json::Map<String, Value>>()),
            })),
            "threads": threads,
            "others": idle,
        });
        return Ok(format!("{value}\n"));
    }
    Ok(out)
}
