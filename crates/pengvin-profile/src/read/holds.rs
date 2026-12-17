use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use pengvin_probe::Boundary;
use serde_json::{Value, json};

use super::cause::{self, Causes};
use super::path::{self, Class, Part, Reason, Seg, Timeline};
use super::text::{joined, ms, percent};
use super::whose::{Code, Whose};
use super::{FrameTime, Recording};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    Simulation,
    Recording,
    Submission,
    Ours,
    Other,
}

impl Role {
    pub fn side(self) -> &'static str {
        match self {
            Self::Simulation => "the title's simulation",
            Self::Recording => "list recording",
            Self::Submission => "submission",
            Self::Ours => "our own threads",
            Self::Other => "other threads",
        }
    }
}

const RECORDS: u64 = 20;

pub fn roles(recording: &Recording, first: u64, last: u64) -> Vec<Role> {
    let streams = recording.threads.len();
    let listed: Vec<bool> = {
        let most = recording.edges.keys().copied().max().unwrap_or(0) as usize;
        let mut listed = vec![false; most + 1];
        for (&slot, edge) in &recording.edges {
            listed[slot as usize] = edge.kind == Some(Boundary::D3d12x) && edge.name.starts_with("d3d12x.list.");
        }
        listed
    };
    let mut calls = vec![0u64; streams];
    for [_, stream, slot, count, _] in recording.tallied(first, last, None) {
        if listed.get(slot as usize).copied().unwrap_or(false)
            && let Some(sum) = calls.get_mut(stream as usize)
        {
            *sum += count;
        }
    }
    let frames = last.saturating_sub(first).max(1).min(recording.frames.len() as u64);
    let frame = recording.frame_stream();
    (0..streams as u32)
        .map(|stream| {
            let pool = recording.pool(stream);
            if Some(stream) == frame {
                Role::Submission
            } else if calls[stream as usize] >= RECORDS * frames {
                Role::Recording
            } else if pool.starts_with("title") {
                Role::Simulation
            } else if pool.starts_with("pengvin") || ["table copies", "slot map", "dstorage", "title memory residency", "image memory", "wayland events", "menu watch"].iter().any(|ours| pool.starts_with(ours)) {
                Role::Ours
            } else {
                Role::Other
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Leaf {
    Cpu(Role, String),
    Scheduler(Role),
    Kernel(Role, String),
    CardRuns,
    CardIdle,
    Waits(String),
}

pub fn leaf(recording: &Recording, roles: &[Role], seg: &Seg) -> Leaf {
    let role = |stream: u32| roles.get(stream as usize).copied().unwrap_or(Role::Other);
    match seg.part {
        Part::Run(stream) => Leaf::Cpu(role(stream), recording.pool(stream).to_owned()),
        Part::Preempted(stream) | Part::Latency(stream) => Leaf::Scheduler(role(stream)),
        Part::Card(_) => Leaf::CardRuns,
        Part::CardHeld(_) => Leaf::CardIdle,
        Part::Blocked(stream, reason) => {
            let label = path::label(recording, reason);
            match path::class(reason) {
                Class::Timer => Leaf::Waits(format!("a timer ({label})")),
                Class::Display => Leaf::Waits(format!("the display ({label})")),
                Class::Io => Leaf::Waits(format!("the disk ({label})")),
                Class::Kernel => Leaf::Kernel(role(stream), label),
                Class::Card => Leaf::Waits(format!("the card ({label})")),
                Class::Lock | Class::Signal => Leaf::Waits(format!("nobody seen waking it ({label})")),
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Stage {
    pub role: Option<Role>,
    pub what: String,
    pub busy: u64,
    pub parts: Vec<(String, u64)>,
    pub code: Vec<(Code, u64)>,
    pub waits: Vec<(String, u64, Vec<(String, u64)>)>,
    pub spans: Vec<Vec<(u64, u64)>>,
    pub by_frame: Vec<u64>,
    pub entries: Vec<Under>,
}

#[derive(Clone, Debug, Default)]
pub struct Under {
    pub function: u32,
    pub name: String,
    pub took: u64,
    pub code: [u64; Code::ALL.len()],
}

#[derive(Clone, Debug, Default)]
pub struct CardStage {
    pub ring: String,
    pub busy: u64,
    pub owners: Vec<(String, u64)>,
    pub stamped: u64,
    pub by_frame: Vec<u64>,
    pub idle: u64,
    pub waits: Vec<(String, u64, Vec<(String, u64)>)>,
}

pub struct Holds {
    pub on_path: Vec<Vec<(u64, u64)>>,
    pub inside: Vec<FrameTime>,
    pub frames: usize,
    pub length: u64,
    pub stages: Vec<Stage>,
    pub card: Option<CardStage>,
    pub roles: Vec<Role>,
    pub timeline: Timeline,
}

fn staged(recording: &Recording, roles: &[Role], role: Role, what: String, segs: &[Seg], inside: &[FrameTime]) -> Stage {
    let mut by_frame = vec![0u64; inside.len()];
    let mut parts: BTreeMap<String, u64> = BTreeMap::new();
    let mut waits: BTreeMap<String, (u64, HashMap<Reason, u64>)> = BTreeMap::new();
    let mut busy = 0;
    let mut waited = |who: String, took: u64, via: Reason, deep: bool| {
        let entry = waits.entry(who).or_default();
        entry.0 += took;
        if deep {
            *entry.1.entry(via).or_default() += took;
        }
    };
    for seg in segs {
        let took = seg.to - seg.from;
        let deep = seg.depth > 0;
        let found = leaf(recording, roles, seg);
        if matches!(&found, Leaf::Cpu(of, _) | Leaf::Scheduler(of) | Leaf::Kernel(of, _) if *of == role)
            && let Some(frame) = inside.partition_point(|frame| frame.at <= seg.from).checked_sub(1)
        {
            by_frame[frame] += took;
        }
        match found {
            Leaf::Cpu(of, pool) if of == role => {
                busy += took;
                *parts.entry(format!("{pool} on cpu")).or_default() += took;
            }
            Leaf::Scheduler(of) if of == role => {
                busy += took;
                *parts.entry("waiting for a cpu".to_owned()).or_default() += took;
            }
            Leaf::Kernel(of, label) if of == role => {
                busy += took;
                *parts.entry(format!("blocked in {label}")).or_default() += took;
            }
            Leaf::Cpu(of, _) | Leaf::Scheduler(of) | Leaf::Kernel(of, _) => waited(of.side().to_owned(), took, seg.via, deep),
            Leaf::CardRuns => waited("the card running".to_owned(), took, seg.via, deep),
            Leaf::CardIdle => waited("the card, idle or on another engine".to_owned(), took, seg.via, deep),
            Leaf::Waits(what) => waited(what, took, seg.via, deep),
        }
    }
    let mut parts: Vec<(String, u64)> = parts.into_iter().collect();
    parts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut waits: Vec<(String, u64, Vec<(String, u64)>)> = waits
        .into_iter()
        .map(|(who, (took, vias))| {
            let mut vias: Vec<(String, u64)> = vias.into_iter().map(|(via, took)| (path::label(recording, via), took)).collect();
            vias.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            (who, took, vias)
        })
        .collect();
    waits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let spans = path::spans(segs, recording.threads.len(), |seg| matches!(seg.part, Part::Run(stream) if roles.get(stream as usize) == Some(&role)));
    Stage { role: Some(role), what, busy, parts, code: Vec::new(), waits, spans, by_frame, entries: Vec::new() }
}

pub fn family(card: &super::card::Card, command: &super::card::Command) -> &'static str {
    match card.queues.get(&command.queue).map(String::as_str) {
        Some(queue) if queue.starts_with("graphics") => "graphics",
        Some(queue) if queue.starts_with("compute") => "compute",
        Some(queue) if queue.starts_with("copy") => "copy",
        _ => "other",
    }
}

pub(super) fn runs(frames: &[FrameTime]) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for frame in frames {
        match out.last_mut() {
            Some(last) if last.1 == frame.at => last.1 = frame.at + frame.took,
            _ => out.push((frame.at, frame.at + frame.took)),
        }
    }
    out
}

pub fn holds(recording: &Recording, from: u64, to: u64) -> Result<Holds, String> {
    over(recording, recording.frames_in(from, to))
}

pub fn over(recording: &Recording, frames: &[FrameTime]) -> Result<Holds, String> {
    let steady: Vec<_> = frames.iter().copied().filter(|frame| recording.steady_stamps(frame.frame).is_some()).collect();
    if steady.is_empty() && !frames.is_empty() {
        return Err("only isolated or settling frames here; use limits to inspect them".to_owned());
    }
    let inside = steady.as_slice();
    let (Some(first), Some(last)) = (inside.first(), inside.last()) else {
        return Err("no frame here to follow: the title never began one".to_owned());
    };
    let (from, to) = (first.at, last.at + last.took);
    let length: u64 = inside.iter().map(|frame| frame.took).sum();
    let roles = roles(recording, first.frame, last.frame);
    let timeline = Timeline::load(recording, from, to);
    let streams = recording.threads.len() as u32;
    let mut stages: Vec<(Role, Stage)> = Vec::new();
    let mut waited: Vec<(u32, u64, u64)> = Vec::new();
    if let Some(main) = (0..streams).find(|&stream| recording.label(stream) == "title main") {
        let followed = timeline.followed(recording, main, inside);
        waited.extend(&followed.waits);
        stages.push((Role::Simulation, staged(recording, &roles, Role::Simulation, "the title's simulation: its main thread and the threads it waits on".to_owned(), &followed.segs, inside)));
    }
    let recorders: Vec<u32> = (0..streams).filter(|&stream| roles[stream as usize] == Role::Recording).collect();
    let recorded = recorders
        .iter()
        .map(|&stream| {
            let followed = timeline.followed(recording, stream, inside);
            (stream, staged(recording, &roles, Role::Recording, String::new(), &followed.segs, inside), followed.waits)
        })
        .max_by_key(|(stream, stage, _)| (stage.busy, std::cmp::Reverse(*stream)));
    if let Some((root, mut stage, waits)) = recorded {
        waited.extend(waits);
        stage.what = format!("list recording: {} and the {} threads it waits on", recording.named(root), recorders.len().saturating_sub(1));
        stages.push((Role::Recording, stage));
    }
    if let Some(frame) = recording.frame_stream() {
        let followed = timeline.followed(recording, frame, inside);
        waited.extend(&followed.waits);
        stages.push((Role::Submission, staged(recording, &roles, Role::Submission, format!("submission: {}, the frame's thread", recording.named(frame)), &followed.segs, inside)));
    }
    let symbols = recording.symbols();
    let whose = Whose::of(symbols);
    let sampled = recording.sampled_by(from, to, |at, stream, sampled| {
        let mut mask = 0u8;
        for (index, (_, stage)) in stages.iter().enumerate() {
            if stage.spans.get(stream as usize).is_some_and(|spans| path::inside(spans, at)) {
                mask |= 1 << index;
            }
        }
        (mask != 0).then_some((mask, sampled))
    });
    let period = recording.period();
    for (index, (_, stage)) in stages.iter_mut().enumerate() {
        let mut codes: BTreeMap<Code, u64> = BTreeMap::new();
        let mut entries: HashMap<u32, Under> = HashMap::new();
        for (&(mask, sampled), &samples) in &sampled {
            if mask & (1 << index) == 0 {
                continue;
            }
            let code = whose.of_path.get(sampled as usize).copied().unwrap_or(Code::Libs);
            *codes.entry(code).or_default() += samples * period;
            if let Some(&entry) = whose.entry.get(sampled as usize).filter(|&&entry| entry != u32::MAX) {
                let under = entries.entry(entry).or_default();
                under.took += samples * period;
                under.code[Code::ALL.iter().position(|known| *known == code).unwrap_or(0)] += samples * period;
            }
        }
        stage.code = codes.into_iter().collect();
        stage.code.sort_by_key(|&(code, took)| (std::cmp::Reverse(took), code));
        stage.entries = entries
            .into_iter()
            .map(|(function, mut under)| {
                under.name = symbols.short(function);
                under.function = function;
                under
            })
            .collect();
        stage.entries.sort_by(|a, b| b.took.cmp(&a.took).then_with(|| a.name.cmp(&b.name)));
    }
    let card = recording.card();
    let graphics = timeline.rings.iter().position(|ring| ring.family == "graphics");
    let card_stage = graphics.map(|index| {
        let mut segs = Vec::new();
        let all = runs(inside);
        let busy: u64 = all.iter().map(|&(from, to)| timeline.idle(recording, index, from, to, &mut segs, &mut waited)).sum();
        let stamped: Vec<FrameTime> = inside.iter().filter(|frame| recording.steady_stamps(frame.frame) == Some(true)).copied().collect();
        let stamped_runs = runs(&stamped);
        let stamped_busy: u64 = stamped_runs.iter().map(|&(from, to)| timeline.ring_busy(index, from, to)).sum();
        let causes = Causes::new(recording);
        let folded = card.fold(recording, from, to, HashMap::<cause::Owner, u64>::new, |all, command| {
            if !command.isolated && family(card, command) == "graphics" {
                let took = path::overlap(&stamped_runs, command.began, command.ended);
                if took > 0 {
                    *all.entry(causes.owner(command)).or_default() += took;
                }
            }
        });
        let mut owners: HashMap<cause::Owner, u64> = HashMap::new();
        for part in folded {
            for (owner, took) in part {
                *owners.entry(owner).or_default() += took;
            }
        }
        let told: u64 = owners.values().sum();
        let mut owners: Vec<(String, u64)> = owners.into_iter().map(|(owner, took)| (owner.name().to_owned(), took)).collect();
        if stamped_busy > told {
            owners.push(("between its commands".to_owned(), stamped_busy - told));
        }
        owners.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut waits: BTreeMap<String, (u64, BTreeMap<String, u64>)> = BTreeMap::new();
        for seg in &segs {
            let took = seg.to - seg.from;
            let (who, how) = match leaf(recording, &roles, seg) {
                Leaf::Cpu(role, pool) => (role.side().to_owned(), format!("{pool} on cpu")),
                Leaf::Scheduler(role) => (role.side().to_owned(), "waiting for a cpu".to_owned()),
                Leaf::Kernel(role, label) => (role.side().to_owned(), format!("blocked in {label}")),
                Leaf::CardRuns => ("another engine of the card".to_owned(), "running".to_owned()),
                Leaf::CardIdle => ("a job queued and not yet started".to_owned(), "the kernel's scheduler or another engine's job".to_owned()),
                Leaf::Waits(what) => (what, String::new()),
            };
            let entry = waits.entry(who).or_default();
            entry.0 += took;
            if !how.is_empty() {
                *entry.1.entry(how).or_default() += took;
            }
        }
        let mut waits: Vec<(String, u64, Vec<(String, u64)>)> = waits
            .into_iter()
            .map(|(who, (took, hows))| {
                let mut hows: Vec<(String, u64)> = hows.into_iter().collect();
                hows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                (who, took, hows)
            })
            .collect();
        waits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let by_frame = inside.iter().map(|frame| timeline.ring_busy(index, frame.at, frame.at + frame.took)).collect();
        CardStage { ring: timeline.rings[index].name.clone(), busy, owners, stamped: stamped_busy, by_frame, idle: length.saturating_sub(busy), waits }
    });
    let mut on_path: Vec<Vec<(u64, u64)>> = vec![Vec::new(); recording.threads.len()];
    for (stream, from, to) in waited {
        if let Some(list) = on_path.get_mut(stream as usize) {
            list.push((from, to));
        }
    }
    let on_path = on_path.into_iter().map(path::merged).collect();
    Ok(Holds { on_path, frames: inside.len(), inside: steady, length, stages: stages.into_iter().map(|(_, stage)| stage).collect(), card: card_stage, roles, timeline })
}

fn parts(list: &[(String, u64)], whole: u64, frames: u64, most: usize, least: u64) -> String {
    let shown: Vec<String> = list.iter().filter(|(_, took)| *took * least >= whole).map(|(what, took)| format!("{what} {}", ms(took / frames))).collect();
    joined(&shown, most)
}

fn shares(list: &[(String, u64)], most: usize) -> String {
    let whole: u64 = list.iter().map(|(_, took)| took).sum();
    let shown: Vec<String> = list.iter().filter(|(_, took)| *took * 200 >= whole).map(|(what, took)| format!("{what} {}", percent(*took, whole))).collect();
    joined(&shown, most)
}

fn waits(list: &[(String, u64, Vec<(String, u64)>)], whole: u64, frames: u64, most: usize) -> String {
    let shown: Vec<String> = list
        .iter()
        .filter(|(_, took, _)| *took * 200 >= whole)
        .map(|(who, took, vias)| {
            let through: Vec<String> = vias.iter().filter(|(_, part)| *part * 5 >= *took).take(2).map(|(via, part)| format!("{via} {}", ms(part / frames))).collect();
            let through = if through.is_empty() { String::new() } else { format!(" ({})", through.join(", ")) };
            format!("{who} {}{through}", ms(took / frames))
        })
        .collect();
    joined(&shown, most)
}

pub fn floors(holds: &Holds) -> Vec<(String, u64)> {
    let mut floors: Vec<(String, u64)> = holds.stages.iter().map(|stage| (stage.what.split(':').next().unwrap_or(&stage.what).to_owned(), stage.busy)).collect();
    if let Some(card) = &holds.card {
        floors.push(("the card".to_owned(), card.busy));
    }
    floors.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    floors
}

pub fn text(holds: &Holds, out: &mut String) {
    let frames = holds.frames.max(1) as u64;
    let _ = writeln!(out, "{:>9} {:>6}  stage: observed busy time, including work that could be eliminated", "ms/frame", "frame");
    let mut rows: Vec<(u64, String)> = Vec::new();
    for stage in &holds.stages {
        let mut text = String::new();
        let _ = writeln!(text, "{:>9} {:>6}  {}", ms(stage.busy / frames), percent(stage.busy, holds.length), stage.what);
        let _ = writeln!(text, "{:>18}busy with: {}", "", parts(&stage.parts, stage.busy, frames, 4, 100));
        let code: Vec<(String, u64)> = stage.code.iter().map(|&(code, took)| (code.short().to_owned(), took)).collect();
        if !code.is_empty() {
            let _ = writeln!(text, "{:>18}its cpu: {}", "", shares(&code, 7));
        }
        let rest = holds.length.saturating_sub(stage.busy);
        if rest * 200 >= holds.length {
            let _ = writeln!(text, "{:>18}waits {} on: {}", "", ms(rest / frames), waits(&stage.waits, holds.length, frames, 4));
        }
        rows.push((stage.busy, text));
    }
    if let Some(card) = &holds.card {
        let mut text = String::new();
        let _ = writeln!(text, "{:>9} {:>6}  the card: its graphics engine ({})", ms(card.busy / frames), percent(card.busy, holds.length), card.ring);
        let _ = writeln!(text, "{:>18}runs: {}", "", shares(&card.owners, 6));
        if card.idle * 200 >= holds.length {
            let _ = writeln!(text, "{:>18}idle {} waiting for: {}", "", ms(card.idle / frames), waits(&card.waits, holds.length, frames, 4));
        }
        rows.push((card.busy, text));
    }
    rows.sort_by_key(|(busy, _)| std::cmp::Reverse(*busy));
    for (_, text) in &rows {
        out.push_str(text);
    }
    let floors = floors(holds);
    if let [(first, most), rest @ ..] = floors.as_slice() {
        let next = rest.first().map_or_else(String::new, |(name, busy)| format!("; {name} comes next at {}", ms(busy / frames)));
        let _ = writeln!(
            out,
            "busiest stage: {first}, {} of the frame's {} ms{next}",
            ms(most / frames),
            ms(holds.length / frames),
        );
    }
}

pub fn show(recording: &Recording, frames: Option<(u64, u64)>, at: Option<&str>, as_json: bool) -> Result<String, String> {
    let stretch = super::picture::chosen(recording, frames, at)?;
    let holds = holds(recording, stretch.from, stretch.to)?;
    if as_json {
        return Ok(format!("{}\n", json(&holds)));
    }
    let mut out = String::new();
    let _ = writeln!(out, "{} · {} frames · {} ms a frame", stretch.name, holds.frames, ms(holds.length / holds.frames.max(1) as u64));
    text(&holds, &mut out);
    Ok(out)
}

pub fn json(holds: &Holds) -> Value {
    let per = holds.frames.max(1) as f64;
    let each = |took: u64| took as f64 / per / 1e6;
    let waits = |list: &[(String, u64, Vec<(String, u64)>)]| -> Vec<Value> {
        list.iter().map(|(who, took, vias)| json!({"on": who, "ms_a_frame": each(*took), "through": vias.iter().take(4).map(|(via, took)| json!({"what": via, "ms_a_frame": each(*took)})).collect::<Vec<_>>()})).collect()
    };
    json!({
        "frames": holds.frames,
        "ms_a_frame": each(holds.length),
        "stages": holds.stages.iter().map(|stage| json!({
            "stage": stage.what,
            "busy_ms_a_frame": each(stage.busy),
            "busy_share": stage.busy as f64 / holds.length.max(1) as f64,
            "busy_with": stage.parts.iter().take(8).map(|(what, took)| json!({"what": what, "ms_a_frame": each(*took)})).collect::<Vec<_>>(),
            "cpu": stage.code.iter().map(|(code, took)| json!({"code": code.name(), "ms_a_frame": each(*took)})).collect::<Vec<_>>(),
            "waits": waits(&stage.waits),
        })).collect::<Vec<_>>(),
        "card": holds.card.as_ref().map(|card| json!({
            "ring": card.ring,
            "busy_ms_a_frame": each(card.busy),
            "busy_share": card.busy as f64 / holds.length.max(1) as f64,
            "runs": card.owners.iter().map(|(what, took)| json!({"what": what, "ms_a_frame": each(*took)})).collect::<Vec<_>>(),
            "idle_ms_a_frame": each(card.idle),
            "idle_waiting_for": waits(&card.waits),
        })),
    })
}
