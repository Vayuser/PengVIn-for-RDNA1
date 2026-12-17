use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use pengvin_probe::facts::{self, Command as Kind, RouteStep};
use serde_json::{Value, json};

use super::cpu::{Cpu, gather as sampled};
use super::show::{Times, times};
use super::spans::{Class, gather as spanned};
use super::text::{length, ms, percentile, size};
use super::Recording;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Checkpoint,
    Function,
    Module,
    Span,
    Syscall,
    Shader,
    Kind,
    Queue,
    Path,
    Cause,
}

pub struct Ask<'a> {
    pub frames: Option<(u64, u64)>,
    pub thread: Option<&'a str>,
    pub by: Option<By>,
    pub limit: usize,
    pub json: bool,
}

pub(crate) type Segments = BTreeMap<(u64, u8), (String, u64, u64)>;

pub(crate) fn segments(recording: &Recording) -> Segments {
    let mut out = Segments::new();
    let Some(rows) = recording.table("checkpoints", 0, u64::MAX) else {
        return out;
    };
    let def = recording.facts.get("checkpoints");
    let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
    let (ids, steps) = (get("id"), get("step"));
    let code = def.map_or(0, |def| def.code);
    let mut going: HashMap<u64, u64> = HashMap::new();
    let mut arrived: HashMap<u64, u64> = HashMap::new();
    let mut order: Vec<(u64, u64)> = (0..rows.len()).map(|i| (rows.t[i], i as u64)).collect();
    order.sort_unstable();
    for (t, i) in order {
        let (id, step) = (ids[i as usize], RouteStep::from_value(steps[i as usize]));
        let name = recording.entity_name(code, id).unwrap_or_else(|| format!("stop {}", id + 1));
        match step {
            Some(RouteStep::Going) => {
                going.insert(id, t);
            }
            Some(RouteStep::Arrived) => {
                if let Some(began) = going.remove(&id) {
                    out.insert((id, 0), (format!("on the way to {name}"), began, t));
                }
                arrived.insert(id, t);
            }
            Some(RouteStep::Left) => {
                if let Some(began) = arrived.remove(&id) {
                    out.insert((id, 1), (format!("at {name}"), began, t));
                }
            }
            None => {}
        }
    }
    out
}

fn aligned(recording: &Recording, matched: &[(u64, u8)], segments: &Segments) -> Option<(u64, u64)> {
    let from = matched.iter().filter_map(|key| segments.get(key)).map(|(_, from, _)| *from).min()?;
    let to = matched.iter().filter_map(|key| segments.get(key)).map(|(_, _, to)| *to).max()?;
    let inside = recording.frames_in(from, to);
    Some((inside.first()?.frame, inside.last()?.frame))
}

#[derive(Default, Clone)]
struct Work {
    frames: u64,
    instructions: u64,
    cycles: u64,
    commands: BTreeMap<&'static str, u64>,
    bytes: BTreeMap<String, u64>,
}

fn kind_group(kind: Option<Kind>) -> &'static str {
    match kind {
        Some(Kind::Draw | Kind::DrawIndexed | Kind::DrawIndirect | Kind::DrawIndexedIndirect | Kind::Mesh | Kind::MeshIndirect) => "draws",
        Some(Kind::Dispatch | Kind::DispatchIndirect) => "dispatches",
        Some(Kind::TraceRays | Kind::BuildStructure | Kind::CopyStructure) => "ray tracing",
        Some(Kind::CopyBuffer | Kind::CopyImage | Kind::CopyBufferImage | Kind::CopyImageBuffer | Kind::Fill | Kind::Update | Kind::Blit | Kind::Resolve) => "copies",
        Some(Kind::ClearColor | Kind::ClearDepth | Kind::ClearAttachments) => "clears",
        Some(Kind::Barrier | Kind::Flush) => "barriers and flushes",
        _ => "other commands",
    }
}

fn work(recording: &Recording, from: u64, to: u64, wanted: &dyn Fn(u32) -> bool) -> Work {
    let mut out = Work { frames: recording.frames_in(from, to).len() as u64, ..Work::default() };
    if let Some(rows) = recording.table("cpu counters", from, to) {
        let def = recording.facts.get("cpu counters");
        let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
        let (instructions, cycles) = (get("instructions"), get("cycles"));
        for (i, &stream) in rows.stream.iter().enumerate() {
            if wanted(stream) {
                out.instructions += instructions.get(i).copied().unwrap_or(0);
                out.cycles += cycles.get(i).copied().unwrap_or(0);
            }
        }
    }
    if let Some(rows) = recording.table("commands", from, to) {
        for i in 0..rows.len() {
            for &word in rows.list(i) {
                *out.commands.entry(kind_group(facts::unpack(word).0)).or_default() += 1;
            }
        }
    }
    for moved in super::mem::moves(recording, from, to) {
        if moved.stream == u32::MAX || wanted(moved.stream) {
            *out.bytes.entry(moved.path).or_default() += moved.bytes;
        }
    }
    out
}

/// A segment's frames, two frame times and its rate.
type Segment = (u64, u64, u64, f64);

fn segment_stats(recording: &Recording, from: u64, to: u64, wanted: &dyn Fn(u32) -> bool) -> Segment {
    let inside = recording.frames_in(from, to);
    let mut took: Vec<u64> = inside.iter().map(|frame| frame.took).collect();
    took.sort_unstable();
    let count = took.len() as u64;
    let mean = took.iter().sum::<u64>().checked_div(count).unwrap_or(0);
    let done = work(recording, from, to, wanted);
    (count, mean, percentile(&took, 99), done.instructions as f64 / count.max(1) as f64)
}

const TIME: f64 = 5_000.0;

struct Side {
    run: String,
    commit: String,
    length: u64,
    times: Times,
    per: f64,
    lost: Option<f64>,
    cpu: u64,
    modules: BTreeMap<String, f64>,
    functions: BTreeMap<String, f64>,
    spans: BTreeMap<(Class, String), f64>,
    counted: BTreeMap<String, f64>,
    work: Work,
    grouped: BTreeMap<String, f64>,
}

fn grouped(recording: &Recording, by: Option<By>, from: u64, to: u64, per: f64, wanted: &dyn Fn(u32) -> bool) -> BTreeMap<String, f64> {
    let mut out: BTreeMap<String, f64> = BTreeMap::new();
    let card_by = match by {
        Some(By::Shader) => Some(super::gpu::By::Shader),
        Some(By::Kind) => Some(super::gpu::By::Kind),
        Some(By::Queue) => Some(super::gpu::By::Queue),
        _ => None,
    };
    if let Some(card_by) = card_by {
        let card = recording.card();
        let mut groups = super::gpu::Groups::new(recording, card_by);
        let mut sums: Vec<f64> = Vec::new();
        card.commands(recording, from, to, |command| {
            let group = groups.of(command) as usize;
            if sums.len() <= group {
                sums.resize(group + 1, 0.0);
            }
            sums[group] += command.took() as f64 / per;
        });
        out.extend(groups.labels.into_iter().zip(sums));
    }
    if matches!(by, Some(By::Path | By::Cause)) {
        for moved in super::mem::moves(recording, from, to) {
            if moved.stream == u32::MAX || wanted(moved.stream) {
                let key = if by == Some(By::Path) { moved.path } else { moved.cause };
                *out.entry(key).or_default() += moved.bytes as f64 / per;
            }
        }
    }
    if by == Some(By::Syscall) {
        for (label, took) in super::blocked::syscall_time(recording, from, to, wanted) {
            out.insert(label, took as f64 / per);
        }
    }
    out
}

fn side(recording: &Recording, frames: Option<(u64, u64)>, thread: Option<&str>, by: Option<By>) -> Result<Side, String> {
    let (from, to) = recording.window(frames)?;
    let mask = recording.streams(thread)?;
    let wanted = |stream: u32| mask.as_ref().is_none_or(|mask| mask.get(stream as usize).copied().unwrap_or(false));
    let times = times(recording, from, to);
    let inside = recording.frames_in(from, to);
    let length = match inside {
        [] => recording.ended,
        [first, .., last] => last.at + last.took - first.at,
        [only] => only.took,
    };
    let per = if times.count > 0 { times.count as f64 } else { length as f64 / 1e9 };
    let cpu = sampled(recording, &Cpu { frames, thread, under: None, limit: 0, json: false })?;
    let symbols = cpu.symbols;
    let mut modules: BTreeMap<String, f64> = BTreeMap::new();
    let mut functions: BTreeMap<String, f64> = BTreeMap::new();
    for (function, (own, _)) in cpu.functions() {
        let nanos = (own * cpu.period) as f64 / per;
        *modules.entry(symbols.module(function).to_owned()).or_default() += nanos;
        *functions.entry(format!("{}  [{}]", symbols.short(function), symbols.module(function))).or_default() += nanos;
    }
    let gathered = spanned(recording, frames, thread)?;
    let mut spans = BTreeMap::new();
    for (class, label, stat) in gathered.rows {
        let nanos = match class {
            Class::Span | Class::Call => stat.own,
            Class::Wait if thread.is_none() => stat.on(gathered.frame_stream),
            Class::Wait | Class::Lock => stat.total,
        };
        if nanos > 0 {
            *spans.entry((class, label)).or_default() += nanos as f64 / per;
        }
    }
    let counted = gathered.counted.into_iter().map(|counted| (counted.label, counted.count as f64 / per)).collect();
    let work = work(recording, from, to, &wanted);
    let grouped = grouped(recording, by, from, to, per, &wanted);
    Ok(Side {
        run: recording.meta.get("run").cloned().unwrap_or_default(),
        commit: recording.meta.get("commit").cloned().unwrap_or_default(),
        length,
        times,
        per,
        lost: recording.sample_loss_ceiling(),
        cpu: cpu.total() * cpu.period,
        modules,
        functions,
        spans,
        counted,
        work,
        grouped,
    })
}

fn placed(label: &str) -> Option<(&str, u64)> {
    let (place, line) = label.rsplit_once(':')?;
    Some((place, line.parse().ok()?))
}

fn follow(before: &mut BTreeMap<String, f64>, after: &BTreeMap<String, f64>) {
    let places = |labels: &BTreeMap<String, f64>| {
        let mut by: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for label in labels.keys() {
            if let Some((place, line)) = placed(label) {
                by.entry(place.to_owned()).or_default().push(line);
            }
        }
        for lines in by.values_mut() {
            lines.sort_unstable();
        }
        by
    };
    let (was, now) = (places(before), places(after));
    let mut moved: Vec<(String, String)> = Vec::new();
    for (place, old) in &was {
        let Some(new) = now.get(place) else {
            continue;
        };
        if old.len() == new.len() {
            moved.extend(old.iter().zip(new).filter(|(old, new)| old != new).map(|(old, new)| (format!("{place}:{old}"), format!("{place}:{new}"))));
            continue;
        }
        let mut free: Vec<u64> = new.iter().copied().filter(|line| !old.contains(line)).collect();
        for line in old.iter().filter(|line| !new.contains(line)) {
            if let Some(at) = (0..free.len()).min_by_key(|&at| free[at].abs_diff(*line)).filter(|&at| free[at].abs_diff(*line) <= 400) {
                moved.push((format!("{place}:{line}"), format!("{place}:{}", free.remove(at))));
            }
        }
    }
    let taken: Vec<(String, f64)> = moved.iter().filter_map(|(old, new)| Some((new.clone(), before.remove(old)?))).collect();
    before.extend(taken);
}

fn moved(before: &BTreeMap<String, f64>, after: &BTreeMap<String, f64>, limit: usize, least: f64) -> (Vec<(String, f64, f64)>, usize) {
    let mut before = before.clone();
    follow(&mut before, after);
    let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    let whole = before.values().sum::<f64>().max(after.values().sum::<f64>());
    let mut all: Vec<(String, f64, f64)> = keys
        .into_iter()
        .map(|key| (key.clone(), before.get(key).copied().unwrap_or(0.0), after.get(key).copied().unwrap_or(0.0)))
        .filter(|&(_, before, after)| (after - before).abs() >= (whole / 200.0).max(least))
        .collect();
    all.sort_by(|a, b| (b.2 - b.1).abs().total_cmp(&(a.2 - a.1).abs()).then_with(|| a.0.cmp(&b.0)));
    let hidden = all.len().saturating_sub(limit);
    all.truncate(limit);
    (all, hidden)
}

fn change(before: f64, after: f64) -> String {
    if before == 0.0 {
        return "new".to_owned();
    }
    if after == 0.0 {
        return "gone".to_owned();
    }
    match after / before {
        times if times >= 10.0 => format!("×{times:.0}"),
        _ => format!("{:+.0}%", (after - before) * 100.0 / before),
    }
}

fn table(out: &mut String, title: &str, rows: &(Vec<(String, f64, f64)>, usize), show: impl Fn(f64) -> String, json: &mut Vec<Value>, kind: &str) {
    if rows.0.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n{title}");
    let _ = writeln!(out, "{:>9} {:>9} {:>7}", "before", "after", "change");
    for (label, before, after) in &rows.0 {
        let _ = writeln!(out, "{:>9} {:>9} {:>7}  {label}", show(*before), show(*after), change(*before, *after));
        json.push(json!({"kind": kind, "name": label, "before": before, "after": after}));
    }
    if rows.1 > 0 {
        let _ = writeln!(out, "{:>9} {:>9} {:>7}  {} more moved less: -n shows them", "", "", "", rows.1);
    }
}

fn arrow(before: f64, after: f64, show: &dyn Fn(f64) -> String) -> String {
    let moved = if (after - before).abs() < f64::EPSILON { String::new() } else { format!(" {}", change(before, after)) };
    format!("{}→{}{moved}", show(before), show(after))
}

pub fn diff(before: &Recording, after: &Recording, ask: &Ask<'_>) -> Result<String, String> {
    let (limit, json, thread) = (ask.limit, ask.json, ask.thread);
    let (route_a, route_b) = (segments(before), segments(after));
    let matched: Vec<(u64, u8)> = route_a.keys().filter(|key| route_b.contains_key(key)).copied().collect();
    let (frames_a, frames_b) = match ask.frames {
        Some(frames) => (Some(frames), Some(frames)),
        None => (aligned(before, &matched, &route_a), aligned(after, &matched, &route_b)),
    };
    let by = ask.by.filter(|by| *by != By::Checkpoint);
    let (a, b) = std::thread::scope(|scope| {
        let first = scope.spawn(|| side(before, frames_a, thread, by));
        let second = side(after, frames_b, thread, by);
        (first.join().unwrap_or_else(|_| Err("reading the first recording failed".to_owned())), second)
    });
    let (a, b) = (a?, b?);
    let mut checkpoints: Vec<(String, Segment, Segment)> = Vec::new();
    if ask.frames.is_none() && !matched.is_empty() {
        let (mask_a, mask_b) = (before.streams(thread)?, after.streams(thread)?);
        let wanted = |mask: &Option<Vec<bool>>, stream: u32| mask.as_ref().is_none_or(|mask| mask.get(stream as usize).copied().unwrap_or(false));
        for key in &matched {
            let ((name, from_a, to_a), (_, from_b, to_b)) = (&route_a[key], &route_b[key]);
            checkpoints.push((
                name.clone(),
                segment_stats(before, *from_a, *to_a, &|stream| wanted(&mask_a, stream)),
                segment_stats(after, *from_b, *to_b, &|stream| wanted(&mask_b, stream)),
            ));
        }
    }
    let framed = a.times.count > 0 && b.times.count > 0;
    let unit = if framed { "a frame" } else { "a second" };
    let mut out = String::new();
    let _ = writeln!(out, "before   run {} · {} · commit {}", a.run, length(a.length), a.commit);
    let _ = writeln!(out, "after    run {} · {} · commit {}", b.run, length(b.length), b.commit);
    let mut of = Vec::new();
    if let Some((first, last)) = ask.frames {
        of.push(format!("frames {first}..{last} of each"));
    }
    if let Some(thread) = thread {
        of.push(format!("thread {thread}"));
    }
    if !of.is_empty() {
        let _ = writeln!(out, "of       {}", of.join(" · "));
    }
    for (which, side) in [("before", &a), ("after", &b)] {
        if let Some(lost) = side.lost {
            let _ = writeln!(out, "! {which} lost up to {:.1}% of its cpu samples; the ring also carries faults and tagged ops", lost * 100.0);
        }
    }
    if !framed {
        let _ = writeln!(out, "! one of them has no frames: everything below is {unit} of the recording");
    }
    match (ask.frames, matched.len(), route_a.len().max(route_b.len())) {
        (Some(_), ..) => {}
        (None, 0, 0) => {}
        (None, 0, _) => {
            let _ = writeln!(out, "! the two runs share no checkpoint: compared whole");
        }
        (None, shared, most) => {
            let _ = writeln!(
                out,
                "aligned  on {shared} of {most} checkpoints: frames {}..{} before, {}..{} after",
                frames_a.map_or(0, |range| range.0),
                frames_a.map_or(0, |range| range.1),
                frames_b.map_or(0, |range| range.0),
                frames_b.map_or(0, |range| range.1)
            );
        }
    }
    let mut frame_rows = Vec::new();
    if framed {
        let _ = writeln!(out, "\nframes");
        let _ = writeln!(out, "{:>9} {:>9} {:>7}", "before", "after", "change");
        let ns = |nanos: u64| ms(nanos);
        type Show = fn(u64) -> String;
        let rows: [(&str, u64, u64, Show); 7] = [
            ("count", a.times.count as u64, b.times.count as u64, |count| count.to_string()),
            ("mean ms", a.times.mean, b.times.mean, ns),
            ("p50 ms", a.times.p50, b.times.p50, ns),
            ("p95 ms", a.times.p95, b.times.p95, ns),
            ("p99 ms", a.times.p99, b.times.p99, ns),
            ("max ms", a.times.max, b.times.max, ns),
            ("over twice the p50", a.times.hitches as u64, b.times.hitches as u64, |count| count.to_string()),
        ];
        for (label, before, after, show) in rows {
            let moved = if before == after { String::new() } else { change(before as f64, after as f64) };
            let _ = writeln!(out, "{:>9} {:>9} {:>7}  {label}", show(before), show(after), moved);
            frame_rows.push(json!({"name": label, "before": before, "after": after}));
        }
    }
    let mut checkpoint_rows = Vec::new();
    if !checkpoints.is_empty() && matches!(ask.by, None | Some(By::Checkpoint)) {
        let _ = writeln!(out, "\nby checkpoint, before→after");
        let _ = writeln!(out, "{:>14} {:>22} {:>22} {:>22}  segment", "frames", "mean ms", "p99 ms", "Minstr a frame");
        let count = |value: f64| format!("{value:.0}");
        let millis = |value: f64| ms(value as u64);
        let mega = |value: f64| format!("{:.1}", value / 1e6);
        for (name, (frames_a, mean_a, p99_a, instr_a), (frames_b, mean_b, p99_b, instr_b)) in &checkpoints {
            let instructions = if *instr_a > 0.0 || *instr_b > 0.0 { arrow(*instr_a, *instr_b, &mega) } else { String::new() };
            let _ = writeln!(
                out,
                "{:>14} {:>22} {:>22} {:>22}  {name}",
                arrow(*frames_a as f64, *frames_b as f64, &count),
                arrow(*mean_a as f64, *mean_b as f64, &millis),
                arrow(*p99_a as f64, *p99_b as f64, &millis),
                instructions
            );
            checkpoint_rows.push(json!({
                "segment": name,
                "before": {"frames": frames_a, "mean_ms": *mean_a as f64 / 1e6, "p99_ms": *p99_a as f64 / 1e6, "instructions_a_frame": instr_a},
                "after": {"frames": frames_b, "mean_ms": *mean_b as f64 / 1e6, "p99_ms": *p99_b as f64 / 1e6, "instructions_a_frame": instr_b},
            }));
        }
    }
    let show = |nanos: f64| ms(nanos as u64);
    let mut rows = Vec::new();
    let mut work_rows: Vec<(String, f64, f64)> = Vec::new();
    let per_frame = |work: &Work, value: u64| value as f64 / work.frames.max(1) as f64;
    if a.work.instructions > 0 || b.work.instructions > 0 {
        work_rows.push(("instructions, millions".to_owned(), per_frame(&a.work, a.work.instructions) / 1e6, per_frame(&b.work, b.work.instructions) / 1e6));
        work_rows.push(("cycles, millions".to_owned(), per_frame(&a.work, a.work.cycles) / 1e6, per_frame(&b.work, b.work.cycles) / 1e6));
    }
    let mut kinds: Vec<&&str> = a.work.commands.keys().chain(b.work.commands.keys()).collect();
    kinds.sort();
    kinds.dedup();
    for kind in kinds {
        work_rows.push((format!("card {kind}"), per_frame(&a.work, a.work.commands.get(*kind).copied().unwrap_or(0)), per_frame(&b.work, b.work.commands.get(*kind).copied().unwrap_or(0))));
    }
    let mut paths: Vec<&String> = a.work.bytes.keys().chain(b.work.bytes.keys()).collect();
    paths.sort();
    paths.dedup();
    let mut byte_rows: Vec<(String, f64, f64)> = Vec::new();
    for path in paths {
        byte_rows.push((format!("bytes {path}"), per_frame(&a.work, a.work.bytes.get(path).copied().unwrap_or(0)), per_frame(&b.work, b.work.bytes.get(path).copied().unwrap_or(0))));
    }
    byte_rows.sort_by(|x, y| y.1.max(y.2).total_cmp(&x.1.max(x.2)));
    byte_rows.truncate(limit);
    if !work_rows.is_empty() || !byte_rows.is_empty() {
        let _ = writeln!(out, "\nwork, a frame: counts that carry no timing noise");
        let _ = writeln!(out, "{:>9} {:>9} {:>7}", "before", "after", "change");
        let number = |value: f64| if value >= 100.0 { format!("{value:.0}") } else { format!("{value:.2}") };
        for (label, before, after) in &work_rows {
            let _ = writeln!(out, "{:>9} {:>9} {:>7}  {label}", number(*before), number(*after), if before == after { String::new() } else { change(*before, *after) });
            rows.push(json!({"kind": "work", "name": label, "before": before, "after": after}));
        }
        for (label, before, after) in &byte_rows {
            let _ = writeln!(out, "{:>9} {:>9} {:>7}  {label}", size(*before as u64), size(*after as u64), if before == after { String::new() } else { change(*before, *after) });
            rows.push(json!({"kind": "work", "name": label, "before": before, "after": after}));
        }
    }
    if let Some(by) = by {
        let (title, kind, least): (String, &str, f64) = match by {
            By::Function => (format!("functions, ms {unit} in their own code"), "function", TIME),
            By::Module => (format!("modules, ms {unit} in their own code"), "module", TIME),
            By::Span => (format!("spans, ms {unit} outside the spans and waits under them"), "span", TIME),
            By::Syscall => (format!("system calls, ms {unit} inside them"), "syscall", TIME),
            By::Shader => (format!("card by shader, ms {unit}"), "shader", TIME),
            By::Kind => (format!("card by kind of command, ms {unit}"), "kind", TIME),
            By::Queue => (format!("card by queue, ms {unit}"), "queue", TIME),
            By::Path => (format!("bytes {unit} by path"), "path", 1.0),
            By::Cause => (format!("bytes {unit} by cause"), "cause", 1.0),
            By::Checkpoint => unreachable!(),
        };
        let (from_a, from_b): (BTreeMap<String, f64>, BTreeMap<String, f64>) = match by {
            By::Function => (a.functions.clone(), b.functions.clone()),
            By::Module => (a.modules.clone(), b.modules.clone()),
            By::Span => {
                let of = |side: &Side| side.spans.iter().filter(|((class, _), _)| *class == Class::Span).map(|((_, label), nanos)| (label.clone(), *nanos)).collect();
                (of(&a), of(&b))
            }
            _ => (a.grouped.clone(), b.grouped.clone()),
        };
        let shown: Box<dyn Fn(f64) -> String> = if matches!(by, By::Path | By::Cause) { Box::new(|bytes: f64| size(bytes as u64)) } else { Box::new(show) };
        table(&mut out, &title, &moved(&from_a, &from_b, limit, least), shown, &mut rows, kind);
        if json {
            let value = json!({
                "before": {"run": a.run, "commit": a.commit, "frames": frames_a},
                "after": {"run": b.run, "commit": b.commit, "frames": frames_b},
                "per": unit,
                "frames": frame_rows,
                "checkpoints": checkpoint_rows,
                "rows": rows,
            });
            return Ok(format!("{value}\n"));
        }
        return Ok(out);
    }
    let cpu = (vec![("sampled".to_owned(), a.cpu as f64 / a.per, b.cpu as f64 / b.per)], 0);
    table(&mut out, &format!("cpu, ms {unit}"), &cpu, show, &mut rows, "cpu");
    table(&mut out, &format!("modules, ms {unit} in their own code"), &moved(&a.modules, &b.modules, limit, TIME), show, &mut rows, "module");
    table(&mut out, &format!("functions, ms {unit} in their own code"), &moved(&a.functions, &b.functions, limit, TIME), show, &mut rows, "function");
    for (class, title, kind) in [
        (Class::Span, "spans, ms {} outside the spans and waits under them", "span"),
        (Class::Call, "timed calls, ms {} outside the spans and waits under them", "call"),
        (Class::Lock, "locks, ms {} waited", "lock"),
        (Class::Wait, if thread.is_some() { "waits, ms {}" } else { "waits of the frame's thread, ms {}" }, "wait"),
    ] {
        let of = |side: &Side| -> BTreeMap<String, f64> { side.spans.iter().filter(|((found, _), _)| *found == class).map(|((_, label), nanos)| (label.clone(), *nanos)).collect() };
        table(&mut out, &title.replace("{}", unit), &moved(&of(&a), &of(&b), limit, TIME), show, &mut rows, kind);
    }
    let count = |count: f64| if count >= 100.0 { format!("{count:.0}") } else { format!("{count:.2}") };
    table(&mut out, &format!("counted, {unit}"), &moved(&a.counted, &b.counted, limit, 0.01), count, &mut rows, "count");
    if json {
        let value = json!({
            "before": {"run": a.run, "commit": a.commit, "seconds": a.length as f64 / 1e9, "sample_loss_ceiling": a.lost, "frames": frames_a},
            "after": {"run": b.run, "commit": b.commit, "seconds": b.length as f64 / 1e9, "sample_loss_ceiling": b.lost, "frames": frames_b},
            "per": unit,
            "frames": frame_rows,
            "checkpoints": checkpoint_rows,
            "moved_ns_or_count": rows,
        });
        return Ok(format!("{value}\n"));
    }
    Ok(out)
}
