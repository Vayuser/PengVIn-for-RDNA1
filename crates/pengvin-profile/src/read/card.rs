use std::collections::HashMap;

use pengvin_probe::facts::{self, Command as Kind};

use super::facts::{FactDef, Rows};
use super::{Quick, Recording};

#[derive(Clone, Copy, Debug)]
pub struct Command {
    pub list: u64,
    pub isolated: bool,
    pub index: u32,
    pub build: Option<u32>,
    pub kind: Option<Kind>,
    pub state: u64,
    pub call: u32,
    pub began: u64,
    pub ended: u64,
    pub queue: u64,
    pub frame: u64,
    pub origin: u64,
    pub detail: u64,
}

impl Command {
    pub fn took(&self) -> u64 {
        self.ended.saturating_sub(self.began)
    }

    pub fn site(&self) -> Option<u32> {
        ((self.origin & facts::ORIGIN_SITE) as u32).checked_sub(1)
    }

    pub fn entry(&self) -> Option<u32> {
        ((self.origin >> facts::ORIGIN_ENTRY) as u32).checked_sub(1)
    }
}

#[derive(Clone, Debug, Default)]
pub struct List {
    pub frame: u64,
    pub owner: u64,
    pub driver: u64,
    pub queue: u64,
    pub submitted: Option<(u64, u64)>,
    pub stamped: u32,
    pub unstamped: u32,
    pub began: u64,
    pub ended: u64,
}

#[derive(Clone, Debug)]
pub struct Shader {
    pub hash: u64,
    pub stage: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Pass {
    pub list: u64,
    pub first: u32,
    pub end: u32,
    pub width: u32,
    pub height: u32,
    pub colors: u64,
    pub depth: u32,
}

const SLICE: u64 = 2_000_000_000;
const LAG: u64 = 3_000_000_000;
const AT_ONCE: usize = 8;

#[derive(Default)]
pub struct Card {
    calibrations: Vec<Calibration>,
    pub stamped_lists: u64,
    pub lists: Quick<u64, List>,
    builds: Quick<u64, Vec<facts::RayBuild>>,
    pub states: Quick<u64, (u64, Vec<u64>)>,
    pub programs: Quick<u64, u64>,
    pub pipelines: Quick<u64, (u64, Vec<u64>)>,
    pub shaders: Quick<u64, Shader>,
    pub queues: Quick<u64, String>,
    pub passes: Quick<u64, Pass>,
    pub pass_index: Quick<(u64, u64), Vec<(u32, u32, u64)>>,
    pub origins: bool,
    pub unrun: u64,
    pub unstamped: u64,
    pub calibrated: bool,
    pub jobs: Vec<(String, u64, u64, u64, u64)>,
    pub skipped_jobs: u64,
}

#[derive(Clone, Copy)]
struct Calibration {
    ticks: u64,
    at: u64,
    period_fs: u64,
}

fn to_ns(calibrations: &[Calibration], ticks: u64) -> u64 {
    let at = calibrations.partition_point(|calibration| calibration.ticks <= ticks);
    let Some(calibration) = calibrations.get(at.saturating_sub(1)) else {
        return 0;
    };
    let delta = ticks as i128 - calibration.ticks as i128;
    (calibration.at as i128 + delta * calibration.period_fs as i128 / 1_000_000).max(0) as u64
}

fn column<'a>(recording: &Recording, table: &str, rows: &'a Rows, name: &str) -> &'a [u64] {
    recording.facts.get(table).and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[], Vec::as_slice)
}

impl Card {
    pub fn ray_build(&self, command: &Command) -> Option<&facts::RayBuild> {
        let ordinal = command.build?;
        self.builds.get(&command.list)?.get(ordinal as usize)
    }

    pub fn read(recording: &Recording) -> Self {
        let mut card = Card::default();
        const TABLES: [&str; 13] = ["card clock", "lists", "queues", "submits", "recorded", "states", "variants", "pipelines", "shaders", "passes", "pass ends", "card jobs", "ray builds"];
        let read: Vec<Rows> = std::thread::scope(|scope| {
            let reading: Vec<_> = TABLES.iter().map(|name| scope.spawn(move || recording.rows_between(name, 0, u64::MAX))).collect();
            reading.into_iter().map(|rows| rows.join().unwrap_or_default()).collect()
        });
        let mut read: HashMap<&str, Rows> = TABLES.iter().copied().zip(read).collect();
        let mut table = |name: &str| read.remove(name).unwrap_or_default();

        let clocks = table("card clock");
        let mut calibrations: Vec<Calibration> = (0..clocks.len())
            .map(|i| Calibration {
                ticks: column(recording, "card clock", &clocks, "ticks")[i],
                at: column(recording, "card clock", &clocks, "at")[i],
                period_fs: column(recording, "card clock", &clocks, "period_fs")[i],
            })
            .filter(|calibration| calibration.ticks != 0 && calibration.period_fs != 0)
            .collect();
        calibrations.sort_by_key(|calibration| calibration.ticks);
        card.calibrated = !calibrations.is_empty();
        card.calibrations = calibrations;

        let lists = table("lists");
        for i in 0..lists.len() {
            let get = |name: &str| column(recording, "lists", &lists, name)[i];
            card.lists.insert(get("id"), List { frame: get("frame"), owner: get("owner"), driver: get("driver"), ..List::default() });
        }
        let queues = table("queues");
        for i in 0..queues.len() {
            let get = |name: &str| column(recording, "queues", &queues, name)[i];
            let kind = facts::QueueKind::from_value(get("kind")).map_or("queue", facts::QueueKind::name);
            card.queues.insert(get("id"), format!("{kind} {}", get("index")));
        }
        let submits = table("submits");
        for i in 0..submits.len() {
            let (queue, frame) = (column(recording, "submits", &submits, "queue")[i], column(recording, "submits", &submits, "frame")[i]);
            for &list in submits.list(i) {
                if let Some(known) = card.lists.get_mut(&list) {
                    known.queue = queue;
                    known.submitted.get_or_insert((frame, submits.t[i]));
                }
            }
        }
        let recorded = table("recorded");
        for i in 0..recorded.len() {
            let get = |name: &str| column(recording, "recorded", &recorded, name)[i];
            if let Some(list) = card.lists.get_mut(&get("list")) {
                list.stamped = get("stamped") as u32;
                list.unstamped = get("unstamped") as u32;
                card.unstamped += get("unstamped");
            }
        }

        let builds = table("ray builds");
        for i in 0..builds.len() {
            let get = |name: &str| column(recording, "ray builds", &builds, name)[i];
            let list = get("list");
            card.builds.entry(list).or_default().push(facts::RayBuild {
                list,
                ordinal: get("ordinal") as u32,
                top: get("top") != 0,
                structures: get("structures") as u32,
                updates: get("updates") as u32,
                rehydrated: get("rehydrated") as u32,
                primitives: get("primitives"),
                scratch: get("scratch"),
            });
        }
        card.builds.retain(|_, builds| {
            builds.sort_unstable_by_key(|build| build.ordinal);
            builds.iter().enumerate().all(|(i, build)| build.ordinal as usize == i)
        });

        let states = table("states");
        for i in 0..states.len() {
            let get = |name: &str| column(recording, "states", &states, name)[i];
            card.states.insert(get("id"), (get("pipeline"), states.list(i).to_vec()));
        }
        let variants = table("variants");
        for i in 0..variants.len() {
            let get = |name: &str| column(recording, "variants", &variants, name)[i];
            card.programs.insert(get("driver"), get("shader"));
        }
        let pipelines = table("pipelines");
        for i in 0..pipelines.len() {
            let get = |name: &str| column(recording, "pipelines", &pipelines, name)[i];
            card.pipelines.insert(get("driver"), (get("id"), pipelines.list(i).to_vec()));
        }
        let shaders = table("shaders");
        let code = recording.facts.get("shaders").map_or(0, |def| def.code);
        for i in 0..shaders.len() {
            let get = |name: &str| column(recording, "shaders", &shaders, name)[i];
            let id = get("id");
            let stage = facts::Stage::from_value(get("stage")).map_or("?", facts::Stage::name).to_owned();
            let hash = get("hash");
            let name = recording
                .entity_name(code, id)
                .or_else(|| recording.program_name(hash).map(str::to_owned))
                .unwrap_or_else(|| if hash != 0 { format!("{stage} {hash:016x}") } else { format!("{stage} {id:08x}") });
            card.shaders.insert(id, Shader { hash: get("hash"), stage, name });
        }
        let passes = table("passes");
        for i in 0..passes.len() {
            let get = |name: &str| column(recording, "passes", &passes, name)[i];
            card.passes.insert(
                get("id"),
                Pass {
                    list: get("list"),
                    first: get("first") as u32,
                    end: u32::MAX,
                    width: get("width") as u32,
                    height: get("height") as u32,
                    colors: get("colors"),
                    depth: get("depth") as u32,
                },
            );
        }
        let ends = table("pass ends");
        for i in 0..ends.len() {
            let get = |name: &str| column(recording, "pass ends", &ends, name)[i];
            if let Some(pass) = card.passes.get_mut(&get("pass")) {
                pass.end = get("end") as u32;
            }
        }
        for (&id, pass) in &card.passes {
            let owner = card.lists.get(&pass.list).map_or((0, 0), |list| (list.owner, list.frame));
            card.pass_index.entry(owner).or_default().push((pass.first, pass.end, id));
        }
        card.origins = recording.facts.get("origins").is_some_and(|def| recording.rows_in(def.code) > 0);
        for ranges in card.pass_index.values_mut() {
            ranges.sort_unstable();
        }
        card.unrun = recording.counter_total("card: lists closed and never run");
        let jobs = table("card jobs");
        for i in 0..jobs.len() {
            let get = |name: &str| column(recording, "card jobs", &jobs, name)[i];
            let (ran, done) = (get("ran"), get("done"));
            if ran == 0 || done < ran {
                card.skipped_jobs += 1;
                continue;
            }
            let ring = recording.ring_name(get("ring")).unwrap_or("?").to_owned();
            let ioctl = recording.facts.get("card jobs").and_then(|def| def.field("ioctl")).map_or(0, |_| get("ioctl"));
            card.jobs.push((ring, get("queued"), ran, done, ioctl));
        }
        card.jobs.sort_by_key(|job| job.2);

        card.stamped_lists = recording.facts.get("stamps").map_or(0, |def| recording.rows_in(def.code));
        card
    }

    pub fn commands(&self, recording: &Recording, from: u64, to: u64, mut each: impl FnMut(&Command)) {
        let (Some(commands), Some(stamps)) = (recording.facts.get("commands"), recording.facts.get("stamps")) else {
            return;
        };
        let (start, end) = (from.saturating_sub(LAG), to.saturating_add(LAG).min(recording.ended.saturating_add(LAG)));
        let slices: Vec<u64> = (start..end).step_by(SLICE as usize).collect();
        for together in slices.chunks(AT_ONCE) {
            let batches = super::parallel(together, |slices| {
                slices.iter().map(|&slice| self.slice(recording, (commands, stamps), (slice, slice.saturating_add(SLICE).min(end)), (from, to), true)).collect::<Vec<_>>()
            });
            for command in batches.iter().flatten().flatten() {
                each(command);
            }
        }
    }

    pub fn fold<A: Send>(&self, recording: &Recording, from: u64, to: u64, make: impl Fn() -> A + Sync, each: impl Fn(&mut A, &Command) + Sync) -> Vec<A> {
        let (Some(commands), Some(stamps)) = (recording.facts.get("commands"), recording.facts.get("stamps")) else {
            return Vec::new();
        };
        let (start, end) = (from.saturating_sub(LAG), to.saturating_add(LAG).min(recording.ended.saturating_add(LAG)));
        let slices: Vec<u64> = (start..end).step_by(SLICE as usize).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let workers = std::thread::available_parallelism().map_or(4, |cpus| cpus.get()).min(16).min(slices.len().max(1));
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut all = make();
                        while let Some(&slice) = slices.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                            for command in &self.slice(recording, (commands, stamps), (slice, slice.saturating_add(SLICE).min(end)), (from, to), false) {
                                each(&mut all, command);
                            }
                        }
                        all
                    })
                })
                .collect();
            handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
        })
    }

    fn slice(&self, recording: &Recording, (commands, stamps): (&FactDef, &FactDef), (slice, upto): (u64, u64), (from, to): (u64, u64), sorted: bool) -> Vec<Command> {
        let mut batch: Vec<Command> = Vec::new();
        let recorded = recording.facts_between(commands, slice, upto.saturating_sub(1));
        let mut packed: Quick<u64, Vec<u64>> = Quick::default();
        let (lists, firsts) = (column(recording, "commands", &recorded, "list"), column(recording, "commands", &recorded, "first"));
        for i in 0..recorded.len() {
            let (list, first) = (lists[i], firsts[i] as usize);
            let values = recorded.list(i);
            let into = packed.entry(list).or_default();
            if into.len() < first + values.len() {
                into.resize(first + values.len(), 0);
            }
            into[first..first + values.len()].copy_from_slice(values);
        }
        if packed.is_empty() {
            return batch;
        }
        let gather = |table: &str, def: &FactDef, upto: u64, known: &dyn Fn(u64) -> bool| {
            let came = recording.facts_between(def, slice, upto);
            let mut by: Quick<u64, Vec<u64>> = Quick::default();
            let (lists, firsts) = (column(recording, table, &came, "list"), column(recording, table, &came, "first"));
            for i in 0..came.len() {
                let list = lists[i];
                if !known(list) {
                    continue;
                }
                let first = firsts[i] as usize;
                let values = came.list(i);
                let into = by.entry(list).or_default();
                if into.len() < first + values.len() {
                    into.resize(first + values.len(), 0);
                }
                into[first..first + values.len()].copy_from_slice(values);
            }
            by
        };
        let ticks = gather("stamps", stamps, upto.saturating_add(LAG), &|list| packed.contains_key(&list));
        let beside = |table: &str, upto: u64| recording.facts.get(table).map(|def| gather(table, def, upto, &|list| ticks.contains_key(&list))).unwrap_or_default();
        let starts = beside("starts", upto.saturating_add(LAG));
        let origins = beside("origins", upto.saturating_sub(1));
        let details = beside("details", upto.saturating_sub(1));
        for (list, stamped) in &ticks {
            let Some(kinds) = packed.get(list) else {
                continue;
            };
            let known = self.lists.get(list);
            let queue = known.map_or(0, |known| known.queue);
            let at: Vec<u64> = stamped.iter().map(|&tick| if tick == 0 { 0 } else { to_ns(&self.calibrations, tick) }).collect();
            let began_at = starts.get(list);
            let isolated = began_at.is_some() || known.is_some_and(|list| recording.is_deep(list.frame));
            let frame = known.map_or(0, |list| {
                if isolated { list.frame } else { list.submitted.map_or(list.frame, |(frame, _)| frame) }
            });
            let (origin_at, detail_at) = (origins.get(list), details.get(list));
            let beside = |words: Option<&Vec<u64>>, index: usize| words.and_then(|words| words.get(index)).copied().unwrap_or(0);
            let builds = self.builds.get(list).filter(|builds| {
                known.is_some_and(|list| list.unstamped == 0 && list.stamped as usize == kinds.len())
                    && kinds.iter().filter(|&&word| facts::unpack(word).0 == Some(Kind::BuildStructure)).count() == builds.len()
            });
            let mut next_build = 0;
            for (index, &word) in kinds.iter().enumerate() {
                let (Some(&stamp), Some(&ended)) = (at.get(index), at.get(index + 1)) else {
                    break;
                };
                let began = began_at
                    .and_then(|starts| starts.get(index))
                    .filter(|&&tick| tick != 0)
                    .map(|&tick| to_ns(&self.calibrations, tick))
                    .filter(|&began| began >= stamp && began <= ended)
                    .unwrap_or(stamp);
                let (kind, state, call) = facts::unpack(word);
                let build = if builds.is_some() && kind == Some(Kind::BuildStructure) {
                    next_build += 1;
                    Some(next_build - 1)
                } else {
                    None
                };
                if began == 0 || ended == 0 || ended < from || began > to {
                    continue;
                }
                batch.push(Command { list: *list, isolated, index: index as u32, build, kind, state, call, began, ended, queue, frame, origin: beside(origin_at, index), detail: beside(detail_at, index) });
            }
        }
        if sorted {
            batch.sort_unstable_by_key(|command| (command.began, command.list, command.index));
        }
        batch
    }

    pub fn list_span(&self, list: u64) -> Option<(u64, u64)> {
        self.lists.get(&list).filter(|known| known.ended > 0).map(|known| (known.began, known.ended))
    }

    pub fn programs_of(&self, state: u64) -> Vec<u64> {
        let Some((pipeline, programs)) = self.states.get(&state) else {
            return Vec::new();
        };
        let mut shaders: Vec<u64> = programs.iter().filter(|&&handle| handle != 0).filter_map(|handle| self.programs.get(handle).copied()).collect();
        if shaders.is_empty()
            && let Some((_, owned)) = self.pipelines.get(pipeline)
        {
            shaders.clone_from(owned);
        }
        shaders
    }

    pub fn programs_name(&self, state: u64) -> Option<String> {
        let mut shaders: Vec<&Shader> = self.programs_of(state).iter().filter_map(|id| self.shaders.get(id)).collect();
        if shaders.is_empty() {
            return None;
        }
        let rank = |stage: &str| ["compute", "ray tracing", "pixel", "mesh", "amplification", "vertex", "geometry", "hull", "domain"].iter().position(|known| *known == stage).unwrap_or(99);
        shaders.sort_by_key(|shader| rank(&shader.stage));
        Some(shaders.iter().map(|shader| shader.name.as_str()).collect::<Vec<_>>().join(" + "))
    }

    pub fn pass_of(&self, command: &Command) -> Option<(u64, &Pass)> {
        let owner = self.lists.get(&command.list).filter(|list| list.owner != 0).map(|list| (list.owner, list.frame))?;
        let ranges = self.pass_index.get(&owner)?;
        let at = ranges.partition_point(|&(first, ..)| first <= command.call).checked_sub(1)?;
        let (_, end, id) = ranges[at];
        (command.call < end).then(|| self.passes.get(&id).map(|pass| (id, pass))).flatten()
    }
}
