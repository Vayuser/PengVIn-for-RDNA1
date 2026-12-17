use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

use serde_json::{Value, json};

use super::card::{Card, Command};
use super::cardview::pass_shape;
use super::cause::Causes;
use super::{Quick, Recording};
use super::query::{self, Filter};
use super::text::{ms, percent};
use pengvin_probe::facts::{CARD, Counted, RayBuild};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Shader,
    Pipeline,
    Pass,
    Kind,
    Queue,
    Frame,
    List,
    Call,
    Stage,
    Owner,
    Site,
}

impl By {
    fn name(self) -> &'static str {
        match self {
            Self::Shader => "shader",
            Self::Pipeline => "pipeline",
            Self::Pass => "pass",
            Self::Kind => "kind",
            Self::Queue => "queue",
            Self::Frame => "frame",
            Self::List => "list",
            Self::Call => "call",
            Self::Stage => "stage",
            Self::Owner => "owner",
            Self::Site => "site",
        }
    }
}

const STAGES: [(Counted, &str); 3] = [
    (Counted::PixelBusy, "pixel"),
    (Counted::PreRasterBusy, "pre-raster: vertex, mesh, geometry"),
    (Counted::ComputeBusy, "compute"),
];

fn stage_times(found: &[(u64, u64)], took: u64) -> [u64; 3] {
    let count = |what: Counted| found.iter().find(|&&(counted, _)| counted == what as u64).map_or(0, |&(_, count)| count);
    let busy = count(Counted::Busy);
    if busy == 0 {
        return [0; 3];
    }
    STAGES.map(|(what, _)| (u128::from(took) * u128::from(count(what).min(busy)) / u128::from(busy)) as u64)
}

pub struct Gpu<'a> {
    pub frames: Option<(u64, u64)>,
    pub deep: bool,
    pub by: By,
    pub filters: &'a [Filter],
    pub limit: usize,
    pub json: bool,
}

const FIELDS: &str = "shader, pipeline, kind, queue, pass, owner, call, site, frame, list, ms";

fn field(causes: &Causes<'_>, card: &Card, command: &Command, name: &str) -> Option<String> {
    Some(match name {
        "shader" => key(causes, card, command, By::Shader),
        "owner" => causes.owner(command).short().to_owned(),
        "call" => causes.entry(command).unwrap_or_else(|| "-".to_owned()),
        "site" => causes.site(command).unwrap_or_else(|| "-".to_owned()),
        "pipeline" => card.states.get(&command.state).map_or_else(|| "-".to_owned(), |(pipeline, _)| format!("{pipeline:#x}")),
        "kind" => command.kind.map_or("?", |kind| kind.name()).to_owned(),
        "queue" => card.queues.get(&command.queue).cloned().unwrap_or_else(|| "?".to_owned()),
        "pass" => card.pass_of(command).map_or_else(|| "outside a pass".to_owned(), |(_, pass)| pass_shape(pass)),
        "frame" => command.frame.to_string(),
        "list" => command.list.to_string(),
        "ms" => format!("{}", command.took() as f64 / 1e6),
        _ => return None,
    })
}

fn unnamed(causes: &Causes<'_>, card: &Card, command: &Command) -> String {
    let kind = command.kind.map_or("?", |kind| kind.name());
    if causes.owner(command) == super::cause::Owner::Library {
        return format!("{kind}, by the upscaler's library");
    }
    match card.states.get(&command.state) {
        Some((pipeline, _)) if *pipeline != 0 => format!("{kind}, by a pipeline with no name"),
        Some((_, programs)) if programs.iter().any(|&program| program != 0) => format!("{kind}, by programs with no name"),
        _ => kind.to_owned(),
    }
}

fn ray_name(build: &RayBuild) -> &'static str {
    match (build.top, build.updates, build.rehydrated) {
        (true, 0, _) => "build TLAS",
        (true, _, _) => "update TLAS",
        (false, 0, 0) => "build BLAS",
        (false, 0, n) if n == build.structures => "rehydrate BLAS",
        (false, n, 0) if n == build.structures => "update BLAS",
        _ => "mixed BLAS batch",
    }
}

pub(crate) fn key(causes: &Causes<'_>, card: &Card, command: &Command, by: By) -> String {
    match by {
        By::Shader => match card.ray_build(command) {
            Some(build) => ray_name(build).to_owned(),
            None => card.programs_name(command.state).unwrap_or_else(|| unnamed(causes, card, command)),
        },
        By::Pipeline => match card.states.get(&command.state) {
            Some((pipeline, _)) if *pipeline != 0 => format!("pipeline {pipeline:#x}: {}", card.programs_name(command.state).unwrap_or_else(|| "no name".to_owned())),
            _ => card.programs_name(command.state).unwrap_or_else(|| unnamed(causes, card, command)),
        },
        By::Pass => card.pass_of(command).map_or_else(|| "outside a pass".to_owned(), |(_, pass)| pass_shape(pass)),
        By::Kind => command.kind.map_or("?", |kind| kind.name()).to_owned(),
        By::Queue => card.queues.get(&command.queue).cloned().unwrap_or_else(|| "?".to_owned()),
        By::Frame => format!("frame {}", command.frame),
        By::List => format!("list {}", card.lists.get(&command.list).map_or(command.list, |list| list.owner)),
        By::Call => causes.entry(command).map_or_else(|| "under no call of the title's".to_owned(), |entry| format!("the title's {entry}")),
        By::Stage => command.kind.map_or("?", |kind| kind.name()).to_owned(),
        By::Owner => causes.owner(command).name().to_owned(),
        By::Site => causes.site(command).unwrap_or_else(|| "issued from no place of ours the recording knows".to_owned()),
    }
}

pub(crate) struct Groups<'a> {
    card: &'a Card,
    causes: Causes<'a>,
    by: By,
    seen: Quick<(u64, u64), u32>,
    named: HashMap<String, u32>,
    pub labels: Vec<String>,
}

impl<'a> Groups<'a> {
    pub fn new(recording: &'a Recording, by: By) -> Self {
        Self { card: recording.card(), causes: Causes::new(recording), by, seen: Quick::default(), named: HashMap::new(), labels: Vec::new() }
    }

    pub fn of(&mut self, command: &Command) -> u32 {
        if self.by == By::Shader && let Some(build) = self.card.ray_build(command) {
            let name = ray_name(build);
            if let Some(&group) = self.named.get(name) {
                return group;
            }
            return self.intern(name.to_owned());
        }
        let kind = u64::from(command.kind.map_or(255, |kind| kind as u8));
        let raw = match self.by {
            By::Shader | By::Pipeline => (command.state, kind | u64::from(self.causes.owner(command) as u8) << 8),
            By::Pass => (self.card.pass_of(command).map_or(u64::MAX, |(id, _)| id), 0),
            By::Kind | By::Stage => (kind, 0),
            By::Queue => (command.queue, 0),
            By::Frame => (command.frame, 0),
            By::List => (command.list, 0),
            By::Call => (command.origin >> pengvin_probe::facts::ORIGIN_ENTRY, 0),
            By::Owner => (self.causes.owner(command) as u64, 0),
            By::Site => (command.origin & pengvin_probe::facts::ORIGIN_SITE, 0),
        };
        if let Some(&group) = self.seen.get(&raw) {
            return group;
        }
        let group = self.intern(key(&self.causes, self.card, command, self.by));
        self.seen.insert(raw, group);
        group
    }

    fn intern(&mut self, label: String) -> u32 {
        let next = self.labels.len() as u32;
        let group = *self.named.entry(label.clone()).or_insert(next);
        if group == next {
            self.labels.push(label);
        }
        group
    }
}

#[derive(Default)]
struct RayWork {
    structures: u64,
    updates: u64,
    rehydrated: u64,
    primitives: u64,
    instances: u64,
    scratch: u64,
}

#[derive(Default)]
struct Row {
    took: u64,
    count: u64,
    frames: u64,
    worst: (u64, u64),
    open: Option<(u64, u64)>,
    counted: HashMap<u64, u64>,
    stages: [u64; 3],
    ray: RayWork,
}

const FAMILIES: [&str; 4] = ["graphics", "compute", "copy", "other"];
const FIXED: [&str; 4] = ["pipeline", "kind", "queue", "pass"];

fn counter_schema(recording: &Recording) -> u64 {
    let Some(def) = recording.facts.get("card counts") else { return 0; };
    let Some(super::facts::Kind::Enum(names)) = def.fields.iter().find(|f| f.name == "counted").map(|f| &f.kind) else { return 0; };
    names.iter().zip(Counted::NAMES).enumerate().fold(0, |mask, (at, (name, expected))| {
        mask | (u64::from(name == expected) << at)
    })
}

pub(crate) fn banks(recording: &Recording) -> Quick<u64, u64> {
    let rows = recording.rows_between("banks", 0, u64::MAX);
    let schema = counter_schema(recording);
    let valid = CARD.iter().enumerate().fold(0, |mask, (at, slot)| {
        if schema & (1 << slot.counted as u8) != 0 { mask | (1 << at) } else { mask }
    });
    recording.column("banks", &rows, "list").iter().copied()
        .zip(recording.column("banks", &rows, "mask").iter().map(|mask| mask & valid)).collect()
}

pub(crate) fn measured(mask: u64) -> u64 {
    let mut valid = 0;
    for (slot, def) in CARD.iter().enumerate() {
        if mask & (1 << slot) != 0 { valid |= 1 << def.counted as u8; }
    }
    valid
}

pub(crate) fn card_counts(recording: &Recording) -> HashMap<(u64, u32), Vec<(u64, u64)>> {
    let mut out: HashMap<(u64, u32), Vec<(u64, u64)>> = HashMap::new();
    let Some(rows) = recording.table_unsorted("card counts") else {
        return out;
    };
    let def = recording.facts.get("card counts");
    let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
    let (lists, indices, counted, counts) = (get("list"), get("index"), get("counted"), get("count"));
    let schema = counter_schema(recording);
    for i in 0..rows.len() {
        if counted[i] >= 64 || schema & (1 << counted[i]) == 0 { continue; }
        out.entry((lists[i], indices[i] as u32)).or_default().push((counted[i], counts[i]));
    }
    out
}

fn short(count: f64) -> String {
    match count {
        c if c >= 1e6 => format!("{:.1}M", c / 1e6),
        c if c >= 1e3 => format!("{:.0}k", c / 1e3),
        c => format!("{c:.0}"),
    }
}

fn hit(counted: &HashMap<u64, u64>, requests: Counted, misses: Counted) -> Option<f64> {
    let requests = *counted.get(&(requests as u64))?;
    let misses = counted.get(&(misses as u64)).copied().unwrap_or(0);
    (requests > 0).then(|| 1.0 - misses.min(requests) as f64 / requests as f64)
}

fn counted_line(row: &Row, frames: u64, by_stage: bool, count_frames: &impl Fn(u64) -> u64) -> String {
    let mut parts = Vec::new();
    if !by_stage {
        let waves: Vec<String> = STAGES
            .iter()
            .zip(row.stages)
            .filter(|&(_, took)| took * 20 >= row.took && took > 0)
            .map(|((_, name), took)| format!("{} {} ms", name.split(':').next().unwrap_or(name), ms(took / frames)))
            .collect();
        if !waves.is_empty() {
            parts.push(format!("waves in flight {}", waves.join(", ")));
        }
    }
    for (name, requests, misses) in [("l0", Counted::L0Requests, Counted::L0Misses), ("l2", Counted::L2Requests, Counted::L2Misses)] {
        if let Some(hit) = hit(&row.counted, requests, misses) {
            let asked = row.counted.get(&(requests as u64)).copied().unwrap_or(0);
            parts.push(format!("{name} {:.0}% hit of {}", hit * 100.0, short(asked as f64 / count_frames(requests as u64) as f64)));
        }
    }
    let mut work: Vec<(u64, u64)> = row.counted.iter().filter(|&(&what, _)| what < Counted::L0Requests as u64).map(|(&what, &count)| (what, count)).collect();
    work.sort_by_key(|&(what, count)| (std::cmp::Reverse(count), what));
    for &(what, count) in work.iter().take(3) {
        let name = Counted::from_value(what).map_or("?", |counted| counted.name());
        parts.push(format!("{} {}", short(count as f64 / frames as f64), name.trim_end_matches(" invocations").trim_end_matches(" shader")));
    }
    parts.join(" · ")
}

pub fn gpu(recording: &Recording, ask: &Gpu<'_>) -> Result<String, String> {
    let card = recording.card();
    if !card.calibrated && card.stamped_lists > 0 {
        return Err("the card's clock was never read beside ours, so its stamps have no time".to_owned());
    }
    if ask.by == By::Stage && !ask.deep {
        return Err("the card counts waves by stage in deep frames only: add --deep".to_owned());
    }
    if card.stamped_lists == 0 {
        let why = if card.lists.is_empty() {
            "no command buffer was stamped: the run's driver has no vkCmdBeginStampsPENGVIN, or the probes were off"
        } else {
            "command buffers were recorded but no stamp came back from the card"
        };
        return Err(why.to_owned());
    }
    if matches!(ask.by, By::Call | By::Site) && !card.origins {
        return Err("this recording's driver did not say who issued each command: it holds neither the title's call nor the place in our code".to_owned());
    }
    let (first, last) = ask.frames.unwrap_or((0, u64::MAX));
    let causes = Causes::new(recording);
    let mut groups = Groups::new(recording, ask.by);
    if ask.by == By::Stage {
        groups.labels = STAGES.iter().map(|(_, name)| (*name).to_owned()).collect();
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut per_frame: HashMap<u64, u64> = HashMap::new();
    let mut frame_open: Option<(u64, u64)> = None;
    let mut queues: Vec<(u64, usize, u64)> = Vec::new();
    let mut total = 0u64;
    let mut by_frame: HashMap<(u32, u64), u64> = HashMap::new();
    let ledgered = ask.filters.is_empty() && !ask.deep && recording.bare().is_empty() && recording.deep_frames().is_empty();
    let mut stamped: [Vec<(u64, u64)>; 4] = Default::default();
    let mut window = (u64::MAX, 0u64);
    let (from, to) = match ask.frames {
        Some((first, last)) => recording.span(first, last).map(|(from, to)| (from, to.saturating_add(1_000_000_000)))?,
        None => (0, u64::MAX),
    };
    let mut failed = None;
    let counted = if ask.deep { card_counts(recording) } else { HashMap::new() };
    let masks = if ask.deep { banks(recording) } else { Quick::default() };
    let mut measured_frames = Quick::<u64, BTreeSet<u64>>::default();
    let mut left_out: BTreeSet<u64> = BTreeSet::new();
    let (fixed, moving): (Vec<Filter>, Vec<Filter>) = ask.filters.iter().cloned().partition(|filter| FIXED.contains(&filter.field.as_str()));
    let by_pass = fixed.iter().any(|filter| filter.field == "pass");
    let mut verdicts: Quick<(u64, u64, u64, u64), bool> = Quick::default();
    card.commands(recording, from, to, |command| {
        if failed.is_some() || command.frame < first || command.frame > last {
            return;
        }
        if command.isolated != ask.deep {
            if !ask.deep {
                left_out.insert(command.frame);
            }
            return;
        }
        if !ask.deep && recording.steady_stamps(command.frame) != Some(true) {
            return;
        }
        let mut holds = |filters: &[Filter]| {
            query::holds(filters, &|name| field(&causes, card, command, name)).unwrap_or_else(|why| {
                failed = Some(why);
                false
            })
        };
        if !fixed.is_empty() {
            let pass = if by_pass { card.pass_of(command).map_or(u64::MAX, |(id, _)| id) } else { 0 };
            let asked = (command.state, u64::from(command.kind.map_or(255, |kind| kind as u8)), command.queue, pass);
            let kept = match verdicts.get(&asked) {
                Some(&kept) => kept,
                None => {
                    let kept = holds(&fixed);
                    verdicts.insert(asked, kept);
                    kept
                }
            };
            if !kept {
                return;
            }
        }
        if !moving.is_empty() && !holds(&moving) {
            return;
        }
        let took = command.took();
        total += took;
        window = (window.0.min(command.began), window.1.max(command.ended));
        match &mut frame_open {
            Some((frame, sum)) if *frame == command.frame => *sum += took,
            open => {
                if let Some((frame, sum)) = open.replace((command.frame, took)) {
                    *per_frame.entry(frame).or_default() += sum;
                }
            }
        }
        let queue = match queues.iter().position(|&(id, ..)| id == command.queue) {
            Some(at) => at,
            None => {
                let name = card.queues.get(&command.queue).map_or("?", String::as_str);
                let family = FAMILIES.iter().position(|family| *family == family_of_queue(name)).unwrap_or(3);
                queues.push((command.queue, family, 0));
                queues.len() - 1
            }
        };
        queues[queue].2 += took;
        if ledgered {
            let spans = &mut stamped[queues[queue].1];
            match spans.last_mut() {
                Some(last) if command.began <= last.1 && command.ended >= last.0 => *last = (last.0.min(command.began), last.1.max(command.ended)),
                _ => spans.push((command.began, command.ended)),
            }
        }
        let found = if ask.deep { counted.get(&(command.list, command.index)) } else { None };
        if let Some(mask) = masks.get(&command.list)
            && found.is_some_and(|values| values.iter().any(|&(what, n)| what == Counted::Busy as u64 && n > 0))
        {
            measured_frames.entry(*mask).or_default().insert(command.frame);
        }
        let stages = found.map_or([0; 3], |found| stage_times(found, took));
        let mut add = |group: u32, took: u64| {
            if rows.len() <= group as usize {
                rows.resize_with(group as usize + 1, Row::default);
            }
            let row = &mut rows[group as usize];
            row.took += took;
            row.count += 1;
            if ask.by != By::Stage && let Some(build) = card.ray_build(command) {
                row.ray.structures += u64::from(build.structures);
                row.ray.updates += u64::from(build.updates);
                row.ray.rehydrated += u64::from(build.rehydrated);
                row.ray.scratch += build.scratch;
                if build.top {
                    row.ray.instances += build.primitives;
                } else {
                    row.ray.primitives += build.primitives;
                }
            }
            match &mut row.open {
                Some((frame, sum)) if *frame == command.frame => *sum += took,
                open => {
                    if let Some((frame, sum)) = open.replace((command.frame, took)) {
                        *by_frame.entry((group, frame)).or_default() += sum;
                    }
                }
            }
            for (into, stage) in row.stages.iter_mut().zip(stages) {
                *into += stage;
            }
            if let Some(found) = found {
                for &(what, count) in found {
                    *row.counted.entry(what).or_default() += count;
                }
            }
        };
        if ask.by == By::Stage {
            for (group, took) in stages.into_iter().enumerate().filter(|&(_, took)| took > 0) {
                add(group as u32, took);
            }
        } else {
            add(groups.of(command), took);
        }
    });
    if let Some((frame, sum)) = frame_open {
        *per_frame.entry(frame).or_default() += sum;
    }
    if ask.deep && per_frame.is_empty() {
        return Err(if recording.deep_frames().is_empty() {
            "no deep frame was recorded: --set profiling.deep_every=N, profiling.deep_slow_ms=MS, or F12 while recording".to_owned()
        } else {
            "the deep frames have no stamped commands here".to_owned()
        });
    }
    if let Some(why) = failed {
        return Err(why);
    }
    let frames = per_frame.len().max(1) as u64;
    for (group, row) in rows.iter_mut().enumerate() {
        if let Some((frame, sum)) = row.open.take() {
            *by_frame.entry((group as u32, frame)).or_default() += sum;
        }
    }
    for ((group, frame), took) in by_frame {
        let row = &mut rows[group as usize];
        row.frames += 1;
        if ask.by != By::Frame && (took, std::cmp::Reverse(frame)) > (row.worst.1, std::cmp::Reverse(row.worst.0)) {
            row.worst = (frame, took);
        }
    }
    let mut coverage = HashMap::<u64, BTreeSet<u64>>::new();
    for (mask, seen) in measured_frames {
        let valid = measured(mask);
        for what in 0..Counted::NAMES.len() {
            if valid & (1 << what) != 0 { coverage.entry(what as u64).or_default().extend(seen.iter().copied()); }
        }
    }
    let count_frames = |what: u64| coverage.get(&what).map_or(frames, |seen| seen.len() as u64).max(1);
    let mut sorted: Vec<(String, Row)> = groups.labels.into_iter().zip(rows).filter(|(_, row)| row.count > 0).collect();
    sorted.sort_by(|a, b| b.1.took.cmp(&a.1.took).then_with(|| a.0.cmp(&b.0)));
    let mut queue_line: Vec<(String, u64)> = Vec::new();
    for &(id, _, took) in &queues {
        let name = card.queues.get(&id).map_or("?", String::as_str);
        match queue_line.iter_mut().find(|(known, _)| known == name) {
            Some((_, sum)) => *sum += took,
            None => queue_line.push((name.to_owned(), took)),
        }
    }
    queue_line.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let unstamped: u64 = card.lists.values().map(|list| u64::from(list.unstamped)).sum();
    let ledger = if ledgered { ledger(card, window.0, window.1, &stamped) } else { Vec::new() };
    let per = |took: u64| took as f64 / frames as f64 / 1e6;
    if ask.json {
        let ledger_json: Vec<Value> = ledger
            .iter()
            .map(|ledger| {
                json!({
                    "queue": ledger.family,
                    "ran_ms_a_frame": per(ledger.ran),
                    "stamped_ms_a_frame": per(ledger.stamped),
                    "rest": ledger.parts.iter().map(|(what, took)| json!({"what": what, "ms_a_frame": per(*took)})).collect::<Vec<_>>(),
                })
            })
            .collect();
        let value = json!({
            "by": ask.by.name(),
            "frames": frames,
            "ms_a_frame": total as f64 / frames as f64 / 1e6,
            "queues": queue_line.iter().map(|(queue, took)| json!({"queue": queue, "ms_a_frame": *took as f64 / frames as f64 / 1e6})).collect::<Vec<_>>(),
            "rows": sorted.iter().take(ask.limit).map(|(label, row)| json!({
                ask.by.name(): label,
                "ms_a_frame": row.took as f64 / frames as f64 / 1e6,
                "share": row.took as f64 / total.max(1) as f64,
                "commands_a_frame": row.count as f64 / frames as f64,
                "ray_work_a_frame": (row.ray.structures != 0).then(|| json!({
                    "structures": row.ray.structures as f64 / frames as f64,
                    "updates": row.ray.updates as f64 / frames as f64,
                    "rehydrated": row.ray.rehydrated as f64 / frames as f64,
                    "primitives": row.ray.primitives as f64 / frames as f64,
                    "instances": row.ray.instances as f64 / frames as f64,
                    "scratch_bytes_requested": row.ray.scratch as f64 / frames as f64,
                })),
                "frames": row.frames,
                "worst_frame": if row.worst.1 > 0 { json!({"frame": row.worst.0, "ms": row.worst.1 as f64 / 1e6}) } else { Value::Null },
                "counted_a_frame": row.counted.iter().map(|(&what, &count)| (Counted::from_value(what).map_or("?", |counted| counted.name()).to_owned(), json!(count as f64 / count_frames(what) as f64))).collect::<serde_json::Map<String, Value>>(),
                "waves_ms_a_frame": STAGES.iter().zip(row.stages).filter(|&(_, took)| took > 0).map(|((_, name), took)| ((*name).to_owned(), json!(took as f64 / frames as f64 / 1e6))).collect::<serde_json::Map<String, Value>>(),
                "l0_hit": hit(&row.counted, Counted::L0Requests, Counted::L0Misses),
                "l2_hit": hit(&row.counted, Counted::L2Requests, Counted::L2Misses),
            })).collect::<Vec<_>>(),
            "deep": ask.deep,
            "counter_frames": coverage.iter().map(|(&what, seen)| (Counted::from_value(what).map_or("?", |counted| counted.name()).to_owned(), json!(seen.len()))).collect::<serde_json::Map<String, Value>>(),
            "deep_frames_left_out": left_out.len(),
            "ledger": ledger_json,
            "unstamped_commands": unstamped,
            "lists_never_run": card.unrun,
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let queue_text: Vec<String> = queue_line.iter().map(|(queue, took)| format!("{queue} {}", ms(took / frames))).collect();
    let deep_note = if ask.deep { ", deep: each command alone on the card" } else { "" };
    let _ = writeln!(out, "card {} ms a frame over {frames} frames{deep_note} · {}", ms(total / frames), queue_text.join(" · "));
    let _ = writeln!(out, "{:>9} {:>7} {:>10} {:>16}  {}", "ms/frame", "share", "cmds/frame", "worst frame", ask.by.name());
    for (label, row) in sorted.iter().take(ask.limit) {
        let worst = if row.worst.1 > 0 { format!("{} ({})", row.worst.0, ms(row.worst.1)) } else { String::new() };
        let line = counted_line(row, frames, ask.by == By::Stage, &count_frames);
        let mut counted = if line.is_empty() { String::new() } else { format!(" · {line}") };
        if row.ray.structures != 0 {
            for (n, unit) in [(row.ray.structures, "structures"), (row.ray.primitives, "primitives"), (row.ray.instances, "instances")] {
                if n != 0 {
                    let _ = write!(counted, " · {} {unit}/frame", short(n as f64 / frames as f64));
                }
            }
        }
        let _ = writeln!(
            out,
            "{:>9} {:>7} {:>10.1} {:>16}  {label}{counted}",
            ms(row.took / frames),
            percent(row.took, total),
            row.count as f64 / frames as f64,
            worst
        );
    }
    if sorted.len() > ask.limit {
        let rest: u64 = sorted[ask.limit..].iter().map(|(_, row)| row.took).sum();
        let _ = writeln!(out, "{:>9} {:>7}  {} more: -n shows them", ms(rest / frames), percent(rest, total), sorted.len() - ask.limit);
    }
    if !ledger.is_empty() {
        let _ = writeln!(out, "ledger, ms a frame: what the kernel saw each engine run, and what of it the stamps hold");
        for ledger in &ledger {
            let mut line = format!("  {:<8} {} ran = {} stamped", ledger.family, ms(ledger.ran / frames), ms(ledger.stamped / frames));
            for (what, took) in &ledger.parts {
                line.push_str(&format!(" + {} {what}", ms(took / frames)));
            }
            let _ = writeln!(out, "{line}");
        }
    }
    if ask.by == By::Stage {
        let _ = writeln!(out, "ms a stage's waves were in flight: a draw's pre-raster and pixel waves overlap, so the stages add past the card's time");
    }
    if !left_out.is_empty() {
        let _ = writeln!(out, "{} deep frames left out, their commands ran one at a time: --deep reads them alone", left_out.len());
    }
    if unstamped > 0 || card.unrun > 0 {
        let _ = writeln!(out, "not stamped: {unstamped} commands past the room for stamps · {} lists closed and never run", card.unrun);
    }
    let _ = writeln!(out, "fields for --where: {FIELDS}");
    Ok(out)
}

fn family_of_queue(queue: &str) -> &'static str {
    match queue.split(' ').next().unwrap_or("") {
        "graphics" => "graphics",
        "compute" => "compute",
        "copy" => "copy",
        _ => "other",
    }
}

fn family(name: &str) -> &'static str {
    match name {
        name if name.starts_with("gfx") => "graphics",
        name if name.starts_with("comp") => "compute",
        name if name.starts_with("sdma") => "copy",
        _ => "other",
    }
}

fn merged(mut spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    spans.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for (begin, end) in spans {
        match out.last_mut() {
            Some(last) if begin <= last.1 => last.1 = last.1.max(end),
            _ => out.push((begin, end)),
        }
    }
    out
}

pub(crate) fn busy(card: &Card, from: u64, to: u64) -> u64 {
    let ran = card.jobs.iter().filter(|job| family(&job.0) == "graphics" && job.3 > from && job.2 < to).map(|job| (job.2.max(from), job.3.min(to))).collect();
    merged(ran).iter().map(|(began, done)| done - began).sum()
}

const IOCTL_CS: u64 = 0x04;
const IOCTL_VA: u64 = 0x08;
const DRM_COMMAND_BASE: u64 = 0x40;

fn origin(family: &str, ioctl: u64) -> &'static str {
    if (ioctl >> 8) & 0xff != u64::from(b'd') {
        return "the kernel's own work for us";
    }
    match ((ioctl & 0xff).wrapping_sub(DRM_COMMAND_BASE), family) {
        (IOCTL_CS, "copy") => "page tables written at a submit",
        (IOCTL_CS, _) => "submits with no stamped list",
        (IOCTL_VA, _) => "page tables written for a bind",
        _ => "the kernel's own work for us",
    }
}

pub struct Ledger {
    pub family: &'static str,
    pub ran: u64,
    pub stamped: u64,
    pub parts: Vec<(&'static str, u64)>,
}

fn ledger(card: &Card, from: u64, to: u64, stamped: &[Vec<(u64, u64)>; 4]) -> Vec<Ledger> {
    if card.jobs.is_empty() || from >= to {
        return Vec::new();
    }
    let mut rings: HashMap<&str, Vec<(u64, u64, u64)>> = HashMap::new();
    for (ring, _, ran, done, ioctl) in &card.jobs {
        if !ring.is_empty() && *done > from && *ran < to {
            rings.entry(ring.as_str()).or_default().push((*ran, *done, *ioctl));
        }
    }
    let mut jobs: HashMap<&'static str, Vec<(u64, u64, u64)>> = HashMap::new();
    for (ring, mut list) in rings {
        list.sort_unstable();
        let mut reach = 0;
        for (ran, done, ioctl) in list {
            let began = ran.max(reach).max(from);
            let done = done.min(to);
            reach = reach.max(done);
            if done > began {
                jobs.entry(family(ring)).or_default().push((began, done, ioctl));
            }
        }
    }
    let mut out = Vec::new();
    for (family, mut list) in jobs {
        list.sort_unstable();
        let busy = merged(list.iter().map(|&(began, done, _)| (began, done)).collect());
        let lists = merged(FAMILIES.iter().position(|known| *known == family).map(|at| stamped[at].clone()).unwrap_or_default());
        let ran: u64 = busy.iter().map(|(began, done)| done - began).sum();
        let mut parts: HashMap<&'static str, u64> = HashMap::new();
        let mut stamped_sum = 0;
        let mut at = 0;
        for &(began, done) in &busy {
            while at < lists.len() && lists[at].1 <= began {
                at += 1;
            }
            let mut cursor = began;
            let mut seen = false;
            let mut index = at;
            while index < lists.len() && lists[index].0 < done {
                let (first, last) = (lists[index].0.max(began), lists[index].1.min(done));
                if first > cursor {
                    *parts.entry(if seen { "between lists" } else { "before a list's first stamp" }).or_default() += first - cursor;
                }
                stamped_sum += last.saturating_sub(first.max(cursor));
                cursor = cursor.max(last);
                seen = true;
                index += 1;
            }
            if done > cursor {
                if seen {
                    *parts.entry("after a list's last stamp").or_default() += done - cursor;
                } else {
                    let job = list.partition_point(|job| job.0 <= began).saturating_sub(1);
                    let mut point = began;
                    let mut next = job;
                    while point < done && next < list.len() {
                        let (start, end, ioctl) = list[next];
                        if start >= done {
                            break;
                        }
                        let (first, last) = (start.max(point), end.min(done));
                        if last > first {
                            *parts.entry(origin(family, ioctl)).or_default() += last - first;
                            point = last;
                        }
                        next += 1;
                    }
                    if done > point {
                        *parts.entry("the kernel's own work for us").or_default() += done - point;
                    }
                }
            }
        }
        let mut parts: Vec<(&'static str, u64)> = parts.into_iter().filter(|(_, took)| *took > 0).collect();
        parts.sort_by_key(|(_, took)| std::cmp::Reverse(*took));
        out.push(Ledger { family, ran, stamped: stamped_sum, parts });
    }
    out.sort_by_key(|ledger| std::cmp::Reverse(ledger.ran));
    out
}
