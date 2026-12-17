use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use pengvin_probe::{SiteKind, Wait};
use serde_json::{Value, json};

use super::text::{api, grouped, joined, length, ms, percent};
use super::{Event, Recording, What};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Span(u32),
    Call(u32),
    Wait(Option<Wait>, u32, u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Class {
    Span,
    Call,
    Lock,
    Wait,
}

impl Class {
    fn title(self) -> &'static str {
        match self {
            Self::Span => "spans",
            Self::Call => "timed calls",
            Self::Lock => "locks, the time waited for one held by another thread",
            Self::Wait => "waits, first those of the frame's thread",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Span => "span",
            Self::Call => "call",
            Self::Lock => "lock",
            Self::Wait => "wait",
        }
    }

    fn nests(self) -> bool {
        matches!(self, Self::Span | Self::Call)
    }
}

const BUCKETS: usize = 496;

fn bucket(value: u64) -> usize {
    if value < 16 {
        return value as usize;
    }
    let high = 63 - value.leading_zeros() as usize;
    16 + (high - 4) * 8 + ((value >> (high - 3)) & 7) as usize
}

fn middle(bucket: usize) -> u64 {
    if bucket < 16 {
        return bucket as u64;
    }
    let (high, sub) = ((bucket - 16) / 8 + 4, (bucket - 16) % 8);
    ((8 + sub as u64) << (high - 3)) + (1 << (high - 3)) / 2
}

#[derive(Clone, Default)]
pub(crate) struct Stat {
    pub count: u64,
    pub total: u64,
    pub own: u64,
    pub max: u64,
    spread: Vec<u32>,
    runs: Vec<(u32, u64)>,
    run: Option<(u32, u64)>,
    holders: HashMap<u32, (u64, u64)>,
    streams: HashMap<u32, u64>,
}

impl Stat {
    fn add(&mut self, took: u64, own: u64, frame: Option<u32>, stream: u32, holder: u32) {
        self.count += 1;
        self.total += took;
        self.own += own;
        self.max = self.max.max(took);
        if self.spread.is_empty() {
            self.spread = vec![0; BUCKETS];
        }
        self.spread[bucket(took)] += 1;
        *self.streams.entry(stream).or_default() += took;
        if holder != 0 {
            let held = self.holders.entry(holder).or_default();
            *held = (held.0 + 1, held.1 + took);
        }
        match (&mut self.run, frame) {
            (Some((at, sum)), Some(frame)) if *at == frame => *sum += took,
            (run, frame) => {
                if let Some(done) = run.take() {
                    self.runs.push(done);
                }
                *run = frame.map(|frame| (frame, took));
            }
        }
    }

    fn merge(&mut self, mut other: Stat) {
        self.count += other.count;
        self.total += other.total;
        self.own += other.own;
        self.max = self.max.max(other.max);
        if self.spread.is_empty() {
            self.spread = std::mem::take(&mut other.spread);
        } else {
            for (into, from) in self.spread.iter_mut().zip(&other.spread) {
                *into += from;
            }
        }
        self.runs.extend(other.runs);
        self.runs.extend(other.run);
        for (holder, (count, took)) in other.holders {
            let held = self.holders.entry(holder).or_default();
            *held = (held.0 + count, held.1 + took);
        }
        for (stream, took) in other.streams {
            *self.streams.entry(stream).or_default() += took;
        }
    }

    fn at(&self, percent: u64) -> u64 {
        let wanted = (self.count * percent).div_ceil(100).max(1);
        let mut seen = 0;
        for (bucket, &count) in self.spread.iter().enumerate() {
            seen += u64::from(count);
            if seen >= wanted {
                return middle(bucket).min(self.max);
            }
        }
        self.max
    }

    pub fn by_frame(&self) -> Vec<(u32, u64)> {
        let mut by: HashMap<u32, u64> = HashMap::new();
        for &(frame, took) in self.runs.iter().chain(&self.run) {
            *by.entry(frame).or_default() += took;
        }
        let mut all: Vec<(u32, u64)> = by.into_iter().collect();
        all.sort_by_key(|&(frame, took)| (std::cmp::Reverse(took), frame));
        all
    }
}

struct Open {
    key: Key,
    began: u64,
    end: Option<u64>,
    inside: u64,
    holder: u32,
}

#[derive(Default)]
struct Scan {
    stats: HashMap<Key, Stat>,
    open: Vec<Open>,
    stream: Option<u32>,
}

struct Scanner<'a> {
    recording: &'a Recording,
    from: u64,
    to: u64,
}

impl Scanner<'_> {
    fn frame(&self, at: u64) -> Option<u32> {
        self.recording.frame_at(at).map(|index| index as u32)
    }

    fn close(&self, scan: &mut Scan, stream: u32, ended: u64) {
        let Some(open) = scan.open.pop() else {
            return;
        };
        let took = open.end.unwrap_or(ended).saturating_sub(open.began);
        if let Some(parent) = scan.open.last_mut() {
            parent.inside += took;
        }
        if open.began >= self.from && open.began < self.to {
            let own = took.saturating_sub(open.inside);
            scan.stats.entry(open.key).or_default().add(took, own, self.frame(open.began), stream, open.holder);
        }
    }

    fn settle(&self, scan: &mut Scan, stream: u32, now: u64) {
        while scan.open.last().is_some_and(|open| open.end.is_some_and(|end| end <= now)) {
            self.close(scan, stream, now);
        }
    }

    fn leave(&self, scan: &mut Scan) {
        if let Some(stream) = scan.stream.take() {
            while let Some(open) = scan.open.last() {
                if open.end.is_none() {
                    scan.open.pop();
                } else {
                    self.close(scan, stream, 0);
                }
            }
        }
    }

    fn visit(&self, scan: &mut Scan, stream: u32, events: &[Event]) {
        if scan.stream != Some(stream) {
            self.leave(scan);
            scan.stream = Some(stream);
        }
        let carried: Vec<(u64, u32)> = events
            .iter()
            .map_while(|event| match event.what {
                What::Carried { site } => Some((event.at, site)),
                _ => None,
            })
            .collect();
        let held: Vec<(u64, u32)> = scan
            .open
            .iter()
            .filter_map(|open| match (open.key, open.end) {
                (Key::Span(site), None) => Some((open.began, site)),
                _ => None,
            })
            .collect();
        if carried != held {
            scan.open.clear();
            scan.open.extend(carried.iter().map(|&(began, site)| Open { key: Key::Span(site), began, end: None, inside: 0, holder: 0 }));
        }
        for event in &events[carried.len()..] {
            if event.at >= self.to {
                break;
            }
            match &event.what {
                What::Begin { site, .. } => {
                    self.settle(scan, stream, event.at);
                    scan.open.push(Open { key: Key::Span(*site), began: event.at, end: None, inside: 0, holder: 0 });
                }
                What::End => {
                    while scan.open.last().is_some_and(|open| open.end.is_some()) {
                        self.close(scan, stream, event.at);
                    }
                    self.close(scan, stream, event.at);
                }
                What::Call { slot, took } => {
                    self.settle(scan, stream, event.at);
                    scan.open.push(Open { key: Key::Call(*slot), began: event.at, end: Some(event.at + took), inside: 0, holder: 0 });
                }
                What::Wait { place, took, holder, kind, object } => {
                    self.settle(scan, stream, event.at);
                    let placed = if kind.is_some_and(Wait::placed) { *place } else { 0 };
                    scan.open.push(Open { key: Key::Wait(*kind, placed, *object), began: event.at, end: Some(event.at + took), inside: 0, holder: *holder });
                }
                _ => {}
            }
        }
    }
}

pub(crate) struct Counted {
    pub label: String,
    pub count: u64,
    pub sum: Option<u64>,
    pub value: Option<u64>,
    pub most: (u64, u64),
}

pub(crate) struct Gathered {
    pub rows: Vec<(Class, String, Stat)>,
    pub counted: Vec<Counted>,
    pub frames: usize,
    pub length: u64,
    pub frame_stream: Option<u32>,
}

impl Stat {
    pub fn on(&self, stream: Option<u32>) -> u64 {
        stream.and_then(|stream| self.streams.get(&stream)).copied().unwrap_or(0)
    }
}

fn class(recording: &Recording, key: Key) -> (Class, String) {
    match key {
        Key::Span(site) => (Class::Span, recording.site(site).to_owned()),
        Key::Call(slot) => (Class::Call, api(&recording.edge(slot)).to_owned()),
        Key::Wait(kind, place, object) => {
            let lock = matches!(kind, Some(Wait::Mutex | Wait::CriticalSection | Wait::SrwLock | Wait::TitleMutex));
            let label = recording.waited(kind, place, object);
            (if lock { Class::Lock } else { Class::Wait }, label.trim_start_matches("wait: ").to_owned())
        }
    }
}

pub(crate) fn gather(recording: &Recording, frames: Option<(u64, u64)>, thread: Option<&str>) -> Result<Gathered, String> {
    let (from, to) = recording.window(frames)?;
    let mask = recording.streams(thread)?;
    let scanner = Scanner { recording, from, to };
    let scans: Vec<Scan> = recording.scan(from, to, mask.as_deref(), |scan: &mut Scan, stream, events| scanner.visit(scan, stream, events));
    let mut merged: HashMap<(Class, String), Stat> = HashMap::new();
    for mut scan in scans {
        scanner.leave(&mut scan);
        for (key, stat) in scan.stats {
            merged.entry(class(recording, key)).or_default().merge(stat);
        }
    }
    let frame_stream = recording.frame_stream();
    let mut rows: Vec<(Class, String, Stat)> = merged.into_iter().map(|((class, label), stat)| (class, label, stat)).collect();
    let order = |row: &(Class, String, Stat)| match row.0 {
        Class::Span | Class::Call => (row.2.own, 0),
        Class::Wait => (row.2.on(frame_stream), row.2.total),
        Class::Lock => (row.2.total, 0),
    };
    rows.sort_by(|a, b| (a.0, std::cmp::Reverse(order(a)), &a.1).cmp(&(b.0, std::cmp::Reverse(order(b)), &b.1)));
    let inside = recording.frames_in(from, to);
    let numbers = frames.unwrap_or((0, u64::MAX));
    let rate = recording.ticks_per_ns();
    #[derive(Default)]
    struct Tally {
        count: u64,
        nanos: Option<u64>,
        value: Option<u64>,
        by_frame: HashMap<u64, u64>,
    }
    let mut tallied = BTreeMap::<String, Tally>::new();
    for [frame, _, slot, count, sum] in recording.tallied(numbers.0, numbers.1, mask.as_deref()) {
        let slot = slot as u32;
        let entry = match (
            recording.edges.get(&slot),
            recording.sites.get(slot as usize),
        ) {
            (Some(edge), _) if edge.timed => continue,
            (Some(edge), _) => tallied.entry(api(&edge.name).to_owned()).or_default(),
            (None, Some(site)) if site.kind == Some(SiteKind::TallyTime) => {
                let entry = tallied.entry(site.name.clone()).or_default();
                *entry.nanos.get_or_insert(0) += (sum as f64 / rate) as u64;
                entry
            }
            (None, Some(site)) if site.kind == Some(SiteKind::TallyValue) => {
                let entry = tallied.entry(site.name.clone()).or_default();
                let value = entry.value.get_or_insert(0);
                *value = value.wrapping_add(sum);
                entry
            }
            _ => continue,
        };
        entry.count += count;
        *entry.by_frame.entry(frame).or_default() += count;
    }
    let mut counted: Vec<Counted> = tallied
        .into_iter()
        .map(|(label, Tally { count, nanos, value, by_frame })| {
            let most = by_frame.into_iter().max_by_key(|&(frame, count)| (count, std::cmp::Reverse(frame))).unwrap_or((0, 0));
            Counted { label, count, sum: nanos, value, most }
        })
        .collect();
    counted.sort_by(|a, b| (std::cmp::Reverse(a.sum.unwrap_or(0)), std::cmp::Reverse(a.count), &a.label).cmp(&(std::cmp::Reverse(b.sum.unwrap_or(0)), std::cmp::Reverse(b.count), &b.label)));
    let length = match inside {
        [] => recording.ended.min(to).saturating_sub(from),
        [first, .., last] => last.at + last.took - first.at,
        [only] => only.took,
    };
    Ok(Gathered { rows, counted, frames: inside.len(), length, frame_stream })
}

fn lead(class: Class, stat: &Stat, frame_stream: Option<u32>) -> String {
    match class {
        Class::Span | Class::Call => format!("{:>9} ", ms(stat.own)),
        Class::Wait => format!("{:>9} ", ms(stat.on(frame_stream))),
        Class::Lock => String::new(),
    }
}

fn row(recording: &Recording, class: Class, label: &str, stat: &Stat, frame_stream: Option<u32>, out: &mut String) {
    let by_frame = stat.by_frame();
    let worst = by_frame.first().map_or_else(String::new, |&(frame, took)| format!("{} ({})", recording.frames[frame as usize].frame, ms(took)));
    let _ = writeln!(
        out,
        "{}{:>9} {:>9} {:>7} {:>7} {:>7} {:>7} {:>15}  {label}",
        lead(class, stat, frame_stream),
        ms(stat.total),
        grouped(stat.count),
        ms(stat.at(50)),
        ms(stat.at(99)),
        ms(stat.max),
        by_frame.len(),
        worst,
    );
}

fn detail(recording: &Recording, stat: &Stat, out: &mut String) {
    let mut streams: Vec<(u32, u64)> = stat.streams.iter().map(|(&stream, &took)| (stream, took)).collect();
    streams.sort_by_key(|&(stream, took)| (std::cmp::Reverse(took), stream));
    let on: Vec<String> = streams.iter().map(|&(stream, took)| format!("{} {}", recording.named(stream), percent(took, stat.total))).collect();
    let _ = writeln!(out, "    on {}", joined(&on, 4));
    let mut holders: Vec<(u32, (u64, u64))> = stat.holders.iter().map(|(&holder, &held)| (holder, held)).collect();
    holders.sort_by_key(|&(holder, (_, took))| (std::cmp::Reverse(took), holder));
    if !holders.is_empty() {
        let by: Vec<String> = holders
            .iter()
            .map(|&(holder, (count, took))| format!("{} {} ms ×{count}", recording.thread_of_tid(holder).unwrap_or_else(|| format!("tid {holder}")), ms(took)))
            .collect();
        let _ = writeln!(out, "    by {}", joined(&by, 4));
    }
    let worst: Vec<String> = stat.by_frame().iter().take(6).map(|&(frame, took)| format!("{} ({})", recording.frames[frame as usize].frame, ms(took))).collect();
    if !worst.is_empty() {
        let _ = writeln!(out, "    worst frames {}", worst.join(" · "));
    }
}

pub fn spans(recording: &Recording, frames: Option<(u64, u64)>, thread: Option<&str>, name: Option<&str>, limit: usize, json: bool) -> Result<String, String> {
    let mut gathered = gather(recording, frames, thread)?;
    if let Some(name) = name {
        let lower = name.to_ascii_lowercase();
        gathered.rows.retain(|(_, label, _)| label.to_ascii_lowercase().contains(&lower));
        gathered.counted.retain(|counted| counted.label.to_ascii_lowercase().contains(&lower));
        if gathered.rows.is_empty() && gathered.counted.is_empty() {
            return Err(format!("no span, wait or counted call has {name} in its name"));
        }
    }
    let detailed = name.is_some() && gathered.rows.len() <= 8;
    if json {
        let rows: Vec<Value> = [Class::Span, Class::Call, Class::Lock, Class::Wait]
            .iter()
            .flat_map(|&class| gathered.rows.iter().filter(move |row| row.0 == class).take(limit))
            .map(|(class, label, stat)| {
                let by_frame = stat.by_frame();
                json!({
                    "kind": class.name(),
                    "name": label,
                    "self_ms": stat.own as f64 / 1e6,
                    "total_ms": stat.total as f64 / 1e6,
                    "frame_thread_ms": stat.on(gathered.frame_stream) as f64 / 1e6,
                    "count": stat.count,
                    "p50_ms": stat.at(50) as f64 / 1e6,
                    "p99_ms": stat.at(99) as f64 / 1e6,
                    "max_ms": stat.max as f64 / 1e6,
                    "frames": by_frame.len(),
                    "worst_frames": by_frame.iter().take(if detailed { 6 } else { 1 }).map(|&(frame, took)| json!({"frame": recording.frames[frame as usize].frame, "ms": took as f64 / 1e6})).collect::<Vec<_>>(),
                })
            })
            .collect();
        let value = json!({
            "frames": gathered.frames,
            "seconds": gathered.length as f64 / 1e9,
            "rows": rows,
            "counted": gathered.counted.iter().take(limit).map(|counted| json!({
                "name": counted.label,
                "count": counted.count,
                "ms": counted.sum.map(|sum| sum as f64 / 1e6),
                "sum": counted.value,
                "most_in_a_frame": {"frame": counted.most.0, "count": counted.most.1},
            })).collect::<Vec<_>>(),
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let mut of = Vec::new();
    match frames {
        Some((first, last)) => of.push(format!("frames {first}..{last}")),
        None if gathered.frames == 0 => of.push("no frames".to_owned()),
        None => of.push(format!("{} frames", gathered.frames)),
    }
    of.push(length(gathered.length));
    if let Some(thread) = thread {
        of.push(format!("thread {thread}"));
    }
    if let Some(name) = name {
        of.push(format!("named {name}"));
    }
    let _ = writeln!(out, "{}", of.join(" · "));
    if recording.fact("lost_events") > 0 {
        let _ = writeln!(out, "! {} events were lost over the run: counts and times are short", grouped(recording.fact("lost_events")));
    }
    for class in [Class::Span, Class::Call, Class::Lock, Class::Wait] {
        let of: Vec<&(Class, String, Stat)> = gathered.rows.iter().filter(|row| row.0 == class).collect();
        if of.is_empty() {
            continue;
        }
        let _ = writeln!(out, "\n{}", class.title());
        let own = match class {
            Class::Span | Class::Call => format!("{:>9} ", "self ms"),
            Class::Wait => format!("{:>9} ", "frame thr"),
            Class::Lock => String::new(),
        };
        let _ = writeln!(out, "{own}{:>9} {:>9} {:>7} {:>7} {:>7} {:>7} {:>15}", "total ms", "count", "p50", "p99", "max", "frames", "worst frame");
        for (class, label, stat) in of.iter().take(limit) {
            row(recording, *class, label, stat, gathered.frame_stream, &mut out);
            if detailed {
                detail(recording, stat, &mut out);
            }
        }
        if of.len() > limit {
            let rest: u64 = of[limit..].iter().map(|row| if class.nests() { row.2.own } else { row.2.total }).sum();
            let _ = writeln!(out, "{:>9}  {} more: -n shows them", ms(rest), of.len() - limit);
        }
    }
    if !gathered.counted.is_empty() {
        let _ = writeln!(out, "\ncounted, not timed");
        let (each, per) = if gathered.frames > 0 { ("a frame", gathered.frames as f64) } else { ("a second", (gathered.length as f64 / 1e9).max(1e-9)) };
        let _ = writeln!(out, "{:>11} {:>9} {:>9} {:>18}", "count", each, "ms", "most in a frame");
        for counted in gathered.counted.iter().take(limit) {
            let _ = writeln!(
                out,
                "{:>11} {:>9.1} {:>9} {:>18}  {}{}",
                grouped(counted.count),
                counted.count as f64 / per,
                counted.sum.map(ms).unwrap_or_default(),
                format!("{} ({})", counted.most.0, grouped(counted.most.1)),
                counted.label,
                counted
                    .value
                    .filter(|&sum| sum != counted.count)
                    .map(|sum| format!(" (sum: {})", grouped(sum)))
                    .unwrap_or_default(),
            );
        }
        if gathered.counted.len() > limit {
            let _ = writeln!(out, "{:>11}  {} more: -n shows them", "", gathered.counted.len() - limit);
        }
    }
    Ok(out)
}
