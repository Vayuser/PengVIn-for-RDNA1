use std::collections::{BTreeMap, HashMap};

use pengvin_probe::facts::PresentStep;
use pengvin_probe::{Boundary, SiteKind};

use super::{Event, Recording, Symbols, What};
use crate::schema::{SWITCH_IN, SWITCH_PREEMPTED};

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub label: String,
    pub wait: bool,
    pub count: u64,
    pub total: u64,
    pub cpu: u64,
    pub blocked: u64,
    pub preempted: u64,
    pub samples: BTreeMap<u32, u64>,
    pub children: Vec<Node>,
}

#[derive(Clone, Debug, Default)]
pub struct ThreadReport {
    pub stream: u32,
    pub name: String,
    pub pool: String,
    pub tid: u64,
    pub root: Node,
    pub cpu: u64,
    pub blocked: u64,
    pub preempted: u64,
    pub scheduled: bool,
    pub samples: u64,
    pub events: u64,
    pub probes: u64,
    pub faults: u64,
    pub fault_functions: Vec<(u32, u64)>,
    pub calls: Vec<(Boundary, u64, Vec<(String, u64)>)>,
    pub tallies: Vec<(String, u64, u64, bool)>,
}

#[derive(Clone, Debug)]
pub struct GpuSpan {
    pub name: String,
    pub count: u64,
    pub took: u64,
}

#[derive(Clone, Debug)]
pub struct Present {
    pub id: u64,
    pub handed: u64,
    pub settled: Option<(u64, PresentStep)>,
    pub first_pixel: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct FrameReport {
    pub frame: u64,
    pub at: u64,
    pub took: u64,
    pub threads: Vec<ThreadReport>,
    pub gpu: Vec<GpuSpan>,
    pub gpu_busy: u64,
    pub gpu_queued: (u64, u64, u64),
    pub presents: Vec<Present>,
    pub marks: Vec<(u64, String)>,
    pub period: u64,
    pub event_cost: f64,
}

const AFTER: u64 = 500_000_000;

struct Interval {
    from: u64,
    to: u64,
    label: String,
    wait: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sched {
    On,
    Blocked,
    Preempted,
}

fn intervals(recording: &Recording, events: &[&Event], from: u64, to: u64) -> Vec<Interval> {
    let mut open: Vec<(u64, u32)> = Vec::new();
    let mut out = Vec::new();
    let first = events.first().map(|event| event.block);
    let mut push = |begin: u64, end: u64, label: &dyn Fn() -> String, wait: bool| {
        if end > from && begin < to && end > begin {
            out.push(Interval { from: begin.max(from), to: end.min(to), label: label(), wait });
        }
    };
    for event in events {
        match &event.what {
            What::Carried { site } if Some(event.block) == first => open.push((event.at, *site)),
            What::Begin { site, .. } => open.push((event.at, *site)),
            What::End => {
                if let Some((began, site)) = open.pop() {
                    push(began, event.at, &|| recording.site(site).to_owned(), false);
                }
            }
            What::Call { slot, took } => push(event.at, event.at + took, &|| recording.edge(*slot), false),
            What::Wait { place, took, holder, kind, object } => {
                push(event.at, event.at + took, &|| recording.wait(*kind, *place, *holder, *object), true);
            }
            _ => {}
        }
    }
    for (began, site) in open {
        push(began, to, &|| recording.site(site).to_owned(), false);
    }
    out.sort_by_key(|interval| (interval.from, std::cmp::Reverse(interval.to)));
    out
}

fn schedule(mine: &[&[u64; 4]], any: bool, sampled: bool, from: u64, to: u64) -> (Vec<(u64, u64, Sched)>, bool) {
    if mine.is_empty() {
        let state = if sampled || !any { Sched::On } else { Sched::Blocked };
        return (vec![(from, to, state)], any);
    }
    let of = |how: u64| match how as u8 {
        SWITCH_IN => Sched::On,
        SWITCH_PREEMPTED => Sched::Preempted,
        _ => Sched::Blocked,
    };
    let first = mine.partition_point(|row| row[0] <= from);
    let mut state = match first.checked_sub(1) {
        Some(before) => of(mine[before][3]),
        None => match of(mine[0][3]) {
            Sched::On => Sched::Blocked,
            _ => Sched::On,
        },
    };
    let mut segments = Vec::new();
    let mut at = from;
    for row in &mine[first..] {
        if row[0] >= to {
            break;
        }
        if row[0] > at {
            segments.push((at, row[0], state));
        }
        at = row[0].max(at);
        state = of(row[3]);
    }
    if to > at {
        segments.push((at, to, state));
    }
    (segments, true)
}

fn tree(intervals: &[Interval], from: u64, to: u64) -> (Vec<Node>, Vec<usize>, Vec<(u64, u64, usize)>) {
    let mut nodes = vec![Node { label: String::new(), count: 1, total: to - from, ..Node::default() }];
    let mut parents = vec![usize::MAX];
    let mut ranges = vec![(from, to)];
    let mut stack = vec![0usize];
    for interval in intervals {
        while stack.len() > 1 && ranges[*stack.last().expect("the root")].1 <= interval.from {
            stack.pop();
        }
        let parent = *stack.last().expect("the root");
        let end = interval.to.min(ranges[parent].1);
        if end <= interval.from {
            continue;
        }
        nodes.push(Node { label: interval.label.clone(), wait: interval.wait, count: 1, total: end - interval.from, ..Node::default() });
        parents.push(parent);
        ranges.push((interval.from, end));
        stack.push(nodes.len() - 1);
    }
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (index, &parent) in parents.iter().enumerate().skip(1) {
        kids[parent].push(index);
    }
    let mut flat = Vec::new();
    fn walk(index: usize, ranges: &[(u64, u64)], kids: &[Vec<usize>], flat: &mut Vec<(u64, u64, usize)>) {
        let (mut at, end) = ranges[index];
        for &kid in &kids[index] {
            if ranges[kid].0 > at {
                flat.push((at, ranges[kid].0, index));
            }
            walk(kid, ranges, kids, flat);
            at = at.max(ranges[kid].1);
        }
        if end > at {
            flat.push((at, end, index));
        }
    }
    walk(0, &ranges, &kids, &mut flat);
    (nodes, parents, flat)
}

fn fold(mut nodes: Vec<Node>, parents: &[usize]) -> Node {
    for index in (1..nodes.len()).rev() {
        let node = std::mem::take(&mut nodes[index]);
        nodes[parents[index]].children.push(node);
    }
    let mut root = std::mem::take(&mut nodes[0]);
    merge(&mut root);
    root
}

fn discount(node: &mut Node, pair: u64) -> u64 {
    let inside: u64 = node.children.iter().map(|child| child.count).sum();
    let mut taken = (inside * pair).min(node.cpu);
    node.cpu -= taken;
    for child in &mut node.children {
        taken += discount(child, pair);
    }
    taken
}

fn merge(node: &mut Node) {
    let mut merged: Vec<Node> = Vec::new();
    let mut by_label: HashMap<String, usize> = HashMap::new();
    for child in std::mem::take(&mut node.children).into_iter().rev() {
        match by_label.get(&child.label) {
            Some(&at) => {
                let into = &mut merged[at];
                into.count += child.count;
                into.total += child.total;
                into.cpu += child.cpu;
                into.blocked += child.blocked;
                into.preempted += child.preempted;
                for (function, samples) in child.samples {
                    *into.samples.entry(function).or_default() += samples;
                }
                into.children.extend(child.children);
            }
            None => {
                by_label.insert(child.label.clone(), merged.len());
                merged.push(child);
            }
        }
    }
    for child in &mut merged {
        merge(child);
    }
    merged.sort_by_key(|child| std::cmp::Reverse(child.total));
    node.children = merged;
}

impl Recording {
    pub fn frame_report(&self, index: usize, symbols: &Symbols) -> FrameReport {
        let frame = self.frames[index];
        let (from, to) = (frame.at, frame.at + frame.took);
        let events = self.events(from, to + AFTER, None);
        let switches = self.switches(from, to);
        let samples = self.samples(from, to);
        let faults = self.faults(from, to);
        let tallies = self.tallies(frame.frame, to);
        let rate = self.ticks_per_ns();
        let period = self.period();
        let mut streams: Vec<u32> = events.iter().map(|event| event.stream).collect();
        streams.extend(samples.iter().map(|row| row[1] as u32));
        streams.extend(switches.iter().filter(|row| row[0] >= from).map(|row| row[1] as u32));
        streams.extend(tallies.iter().map(|row| row[0] as u32));
        streams.sort_unstable();
        streams.dedup();
        let mut report = FrameReport {
            frame: frame.frame,
            at: from,
            took: frame.took,
            period,
            event_cost: self.fact("span_ticks") as f64 / rate / 2.0,
            ..FrameReport::default()
        };
        let card = self.card();
        let mut gpu: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut busy: Vec<(u64, u64)> = Vec::new();
        let mut lists: HashMap<u64, u64> = HashMap::new();
        card.commands(self, from, to, |command| {
            let (began, ended) = (command.began.max(from), command.ended.min(to));
            if ended <= began {
                return;
            }
            busy.push((began, ended));
            let name = card.programs_name(command.state).unwrap_or_else(|| command.kind.map_or("?", |kind| kind.name()).to_owned());
            let entry = gpu.entry(name).or_default();
            entry.0 += 1;
            entry.1 += ended - began;
            let first = lists.entry(command.list).or_insert(command.began);
            *first = (*first).min(command.began);
        });
        for (list, began) in lists {
            if let Some(known) = card.lists.get(&list)
                && let Some((_, sent)) = known.submitted
                && began >= sent
            {
                let queued = began - sent;
                report.gpu_queued = (report.gpu_queued.0 + 1, report.gpu_queued.1 + queued, report.gpu_queued.2.max(queued));
            }
        }
        let mut spans = busy;
        spans.sort_unstable();
        let (mut sum, mut reach) = (0, from);
        for (begin, end) in spans {
            if end > reach {
                sum += end - begin.max(reach);
                reach = end;
            }
        }
        report.gpu_busy = sum;
        report.gpu = gpu.into_iter().map(|(name, (count, took))| GpuSpan { name, count, took }).collect();
        report.gpu.sort_by_key(|span| std::cmp::Reverse(span.took));
        if let (Some(rows), Some(def)) = (self.table("presents", from, to + AFTER), self.facts.get("presents"))
            && let (Some(id), Some(step)) = (def.field("id"), def.field("step"))
        {
            let (ids, steps) = (&rows.columns[id], &rows.columns[step]);
            let at = def.field("at");
            let mut outcomes = HashMap::new();
            for i in 0..rows.len() {
                if let Some(step) = PresentStep::from_value(steps[i])
                    && step.outcome().is_some()
                    && ids[i] != 0
                {
                    let pixel = at.map(|col| rows.columns[col][i]).filter(|&t| step == PresentStep::Shown && t != 0);
                    outcomes.insert(ids[i], ((rows.t[i], step), pixel));
                }
            }
            for i in (0..rows.len()).filter(|&i| steps[i] == PresentStep::Handed as u64 && rows.t[i] < to) {
                let outcome = outcomes.get(&ids[i]);
                report.presents.push(Present {
                    id: ids[i],
                    handed: rows.t[i],
                    settled: outcome.map(|&(result, _)| result),
                    first_pixel: outcome.and_then(|&(_, pixel)| pixel),
                });
            }
            for i in (0..rows.len()).filter(|&i| steps[i] == PresentStep::Asked as u64 && rows.t[i] < to) {
                report.marks.push((rows.t[i], "present: asked by the title".to_owned()));
            }
        }
        if let Some(rows) = self.table("marks", from, to) {
            report.marks.extend(rows.t.iter().map(|&at| (at, "you marked this moment".to_owned())));
        }
        let mut events_of: HashMap<u32, Vec<&Event>> = HashMap::new();
        for event in &events {
            events_of.entry(event.stream).or_default().push(event);
        }
        let mut samples_of: HashMap<u32, Vec<&[u64; 4]>> = HashMap::new();
        for row in &samples {
            samples_of.entry(row[1] as u32).or_default().push(row);
        }
        let mut switches_of: HashMap<u32, Vec<&[u64; 4]>> = HashMap::new();
        for row in &switches {
            switches_of.entry(row[1] as u32).or_default().push(row);
        }
        let mut faults_of: HashMap<u32, Vec<&[u64; 4]>> = HashMap::new();
        for row in &faults {
            faults_of.entry(row[1] as u32).or_default().push(row);
        }
        let mut tallies_of: HashMap<u32, Vec<&[u64; 4]>> = HashMap::new();
        for row in &tallies {
            tallies_of.entry(row[0] as u32).or_default().push(row);
        }
        let none: Vec<&[u64; 4]> = Vec::new();
        for stream in streams {
            let mine: Vec<&Event> = events_of.remove(&stream).unwrap_or_default();
            let sampled: Vec<&[u64; 4]> = samples_of.remove(&stream).unwrap_or_default();
            let switched = switches_of.get(&stream).unwrap_or(&none);
            let (segments, scheduled) = schedule(switched, !switches.is_empty(), !sampled.is_empty(), from, to);
            let (mut nodes, parents, flat) = tree(&intervals(self, &mine, from, to), from, to);
            let mut segment = 0;
            for &(begin, end, node) in &flat {
                while segment < segments.len() && segments[segment].1 <= begin {
                    segment += 1;
                }
                let mut at = segment;
                while at < segments.len() && segments[at].0 < end {
                    let overlap = segments[at].1.min(end).saturating_sub(segments[at].0.max(begin));
                    match segments[at].2 {
                        Sched::On => nodes[node].cpu += overlap,
                        Sched::Blocked => nodes[node].blocked += overlap,
                        Sched::Preempted => nodes[node].preempted += overlap,
                    }
                    at += 1;
                }
            }
            for row in &sampled {
                let at = flat.partition_point(|&(_, end, _)| end <= row[0]);
                if let (Some(&(_, _, node)), Some(function)) = (flat.get(at), symbols.leaf(row[2])) {
                    *nodes[node].samples.entry(function).or_default() += 1;
                }
            }
            let (cpu, blocked, preempted) = nodes.iter().fold((0, 0, 0), |sum, node| (sum.0 + node.cpu, sum.1 + node.blocked, sum.2 + node.preempted));
            let mut root = fold(nodes, &parents);
            root.label = "(outside every span)".to_owned();
            let probes = discount(&mut root, (report.event_cost * 2.0) as u64);
            let cpu = cpu - probes;
            let mut thread = ThreadReport {
                stream,
                name: self.named(stream),
                pool: self.pool(stream).to_owned(),
                tid: self.tid(stream),
                root,
                cpu,
                blocked,
                preempted,
                scheduled,
                samples: sampled.len() as u64,
                events: mine.iter().filter(|event| event.at >= from && event.at < to && !matches!(event.what, What::Carried { .. })).count() as u64,
                probes,
                ..ThreadReport::default()
            };
            let mut faulted: HashMap<u32, u64> = HashMap::new();
            for row in faults_of.get(&stream).unwrap_or(&none) {
                thread.faults += 1;
                if let Some(&function) = symbols.frame_function.get(row[3] as usize) {
                    *faulted.entry(function).or_default() += 1;
                }
            }
            thread.fault_functions = faulted.into_iter().collect();
            thread.fault_functions.sort_by_key(|&(function, count)| (std::cmp::Reverse(count), function));
            let mut calls: BTreeMap<Boundary, (u64, Vec<(String, u64)>)> = BTreeMap::new();
            for row in tallies_of.get(&stream).unwrap_or(&none) {
                let slot = row[1] as u32;
                if let Some(edge) = self.edges.get(&slot) {
                    if let Some(kind) = edge.kind {
                        let entry = calls.entry(kind).or_default();
                        entry.0 += row[2];
                        entry.1.push((edge.name.clone(), row[2]));
                    }
                } else if let Some(site) = self.sites.get(slot as usize) {
                    let time = site.kind == Some(SiteKind::TallyTime);
                    let sum = if time { (row[3] as f64 / rate) as u64 } else { row[3] };
                    thread.tallies.push((site.name.clone(), row[2], sum, time));
                }
            }
            for event in mine.iter().filter(|event| event.at >= from && event.at < to) {
                if let What::Call { slot, .. } = &event.what
                    && let Some(edge) = self.edges.get(slot)
                    && let Some(kind) = edge.kind
                {
                    let entry = calls.entry(kind).or_default();
                    entry.0 += 1;
                    match entry.1.iter_mut().find(|(name, _)| *name == edge.name) {
                        Some(found) => found.1 += 1,
                        None => entry.1.push((edge.name.clone(), 1)),
                    }
                }
            }
            thread.calls = calls
                .into_iter()
                .map(|(kind, (count, mut names))| {
                    names.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), name.clone()));
                    (kind, count, names)
                })
                .collect();
            thread.tallies.sort_by_key(|tally| std::cmp::Reverse(if tally.3 { tally.2 } else { tally.1 }));
            report.threads.push(thread);
        }
        report.threads.sort_by_key(|thread| (std::cmp::Reverse(thread.cpu), std::cmp::Reverse(thread.events)));
        report
    }

    pub fn leaves(&self, index: usize, stream: u32, symbols: &Symbols) -> BTreeMap<String, u64> {
        let report = self.frame_report(index, symbols);
        let mut out = BTreeMap::new();
        fn walk(node: &Node, symbols: &Symbols, period: u64, out: &mut BTreeMap<String, u64>) {
            let sampled: u64 = node.samples.values().sum();
            let seen = (sampled * period).min(node.cpu);
            if node.wait {
                *out.entry(node.label.clone()).or_default() += node.cpu + node.blocked + node.preempted;
            } else {
                if node.blocked > 0 {
                    *out.entry(format!("blocked in {}", node.label)).or_default() += node.blocked;
                }
                if node.preempted > 0 {
                    *out.entry("preempted".to_owned()).or_default() += node.preempted;
                }
                if node.cpu > seen {
                    *out.entry(format!("kernel or unsampled in {}", node.label)).or_default() += node.cpu - seen;
                }
                for (&function, &samples) in &node.samples {
                    *out.entry(symbols.short(function)).or_default() += seen * samples / sampled;
                }
            }
            for child in &node.children {
                walk(child, symbols, period, out);
            }
        }
        if let Some(thread) = report.threads.iter().find(|thread| thread.stream == stream) {
            walk(&thread.root, symbols, report.period, &mut out);
        }
        out
    }
}
