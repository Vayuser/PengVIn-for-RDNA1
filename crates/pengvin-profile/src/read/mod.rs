pub mod blocked;
pub mod card;
pub mod cardview;
pub mod cause;
pub mod compare;
pub mod context;
mod cpu;
pub mod diff;
mod export;
pub mod facts;
mod frame;
mod frames;
pub mod gpu;
pub mod mem;
pub mod holds;
pub mod entries;
pub mod limits;
pub mod locks;
pub mod memory;
pub mod ops;
pub mod path;
pub mod picture;
pub mod query;
mod show;
mod spans;
pub mod stretch;
mod text;
pub mod whose;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use pengvin_probe::layout::{BEGIN, CALL, END, FRAME, WAIT};
use pengvin_probe::{Boundary, SiteKind, Wait};

use crate::format::Reader;
use crate::schema;

pub use cpu::{By, Cpu, callers, top, tree};
pub use export::{Exported, perfetto};
pub use frame::{FrameReport, Node, ThreadReport};
pub use frames::frame;
pub use show::{find, list, recordings, show};
pub use spans::spans;

pub const NAME_WAIT_PLACE: u64 = 1;
pub const NAME_PROGRAM: u64 = 2;
pub const NAME_RING: u64 = 3;
pub const NAME_ELSEWHERE: u64 = 4;
pub const USER_MARK: &str = "you marked this moment";
const LOOK_BACK: u64 = 1_000_000_000;
const BARE_SETTLES: u64 = 2;

#[derive(Clone, Debug)]
pub struct Site {
    pub kind: Option<SiteKind>,
    pub name: String,
    pub file: String,
    pub line: u64,
}

#[derive(Clone, Debug)]
pub struct Edge {
    pub kind: Option<Boundary>,
    pub timed: bool,
    pub name: String,
    pub frame: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct Thread {
    pub tid: u64,
    pub name: String,
}

#[derive(Clone, Copy, Debug)]
pub struct FrameTime {
    pub frame: u64,
    pub at: u64,
    pub took: u64,
}

#[derive(Clone, Debug)]
pub enum What {
    Carried { site: u32 },
    Begin { site: u32, arg: Option<u64> },
    End,
    Call { slot: u32, took: u64 },
    Wait { place: u32, took: u64, holder: u32, kind: Option<Wait>, object: u64 },
    Frame(u64),
}

#[derive(Clone, Debug)]
pub struct Event {
    pub stream: u32,
    pub block: u64,
    pub at: u64,
    pub what: What,
}

#[derive(Default)]
pub struct Symbols {
    pub stack_parent: Vec<u32>,
    pub stack_frame: Vec<u32>,
    pub frame_function: Vec<u32>,
    pub frame_module: Vec<u32>,
    pub frame_rva: Vec<u64>,
    pub functions: Vec<(u32, String)>,
    pub function_start: Vec<u64>,
    pub modules: HashMap<u32, String>,
    pub titles: Vec<u32>,
    pub path_of: Vec<u32>,
    pub path_parent: Vec<u32>,
    pub path_function: Vec<u32>,
    pub path_top: Vec<u32>,
}

pub const WHOLE: u32 = schema::NO_STACK as u32;
pub const CUT: u32 = schema::STACK_CUT as u32;
pub const NO_PATH: u32 = u32::MAX;

impl Symbols {
    fn paths(&mut self) {
        let nodes = self.stack_parent.len();
        self.path_of = vec![CUT; nodes.max(2)];
        self.path_of[WHOLE as usize] = WHOLE;
        self.path_parent = vec![NO_PATH; 2];
        self.path_function = vec![u32::MAX; 2];
        self.path_top = vec![WHOLE, CUT];
        let mut known: HashMap<(u32, u32), u32> = HashMap::with_capacity(nodes / 2);
        for node in 2..nodes {
            let parent = self.stack_parent[node] as usize;
            let above = if parent < node { self.path_of[parent] } else { CUT };
            let function = self.function_at(node as u32);
            if above >= 2 && self.path_function[above as usize] == function {
                self.path_of[node] = above;
                continue;
            }
            let next = self.path_parent.len() as u32;
            let path = *known.entry((above, function)).or_insert(next);
            if path == next {
                self.path_parent.push(above);
                self.path_function.push(function);
                self.path_top.push(if above < 2 { next } else { self.path_top[above as usize] });
            }
            self.path_of[node] = path;
        }
    }

    pub fn path(&self, stack: u32) -> u32 {
        self.path_of.get(stack as usize).copied().unwrap_or(CUT)
    }

    pub fn walk(&self, leaf: u32, graft: u32, out: &mut Vec<u32>) -> bool {
        let mut node = leaf;
        while node >= 2 {
            out.push(self.path_function[node as usize]);
            node = self.path_parent[node as usize];
        }
        if node == CUT && graft != NO_PATH {
            node = self.path_parent[graft as usize];
            while node >= 2 {
                out.push(self.path_function[node as usize]);
                node = self.path_parent[node as usize];
            }
        }
        node == WHOLE
    }

    pub fn leaf(&self, stack: u64) -> Option<u32> {
        let frame = *self.stack_frame.get(stack as usize)?;
        self.frame_function.get(frame as usize).copied()
    }

    pub fn function_at(&self, stack: u32) -> u32 {
        self.stack_frame
            .get(stack as usize)
            .and_then(|&frame| self.frame_function.get(frame as usize))
            .copied()
            .unwrap_or(u32::MAX)
    }

    pub fn name(&self, function: u32) -> &str {
        self.functions.get(function as usize).map_or("?", |(_, name)| name)
    }

    pub fn short(&self, function: u32) -> String {
        text::short(self.name(function))
    }

    pub fn in_title(&self, function: u32) -> bool {
        self.functions.get(function as usize).is_some_and(|(module, _)| self.titles.contains(module))
    }

    pub fn module(&self, function: u32) -> &str {
        let Some((module, _)) = self.functions.get(function as usize) else {
            return "?";
        };
        if self.titles.first() == Some(module) {
            return "title";
        }
        self.modules.get(module).map_or("?", |path| path.rsplit('/').next().unwrap_or(path))
    }
}

pub struct Labels {
    one: Vec<String>,
    group: Vec<String>,
    alone: Vec<bool>,
}

pub type Sampled = Vec<((u32, u32), u64)>;

fn pooled(name: &str) -> &str {
    if name.contains('@') {
        return name;
    }
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() == name.len() {
        return name;
    }
    match trimmed.strip_suffix([' ', '-', '_', '#']) {
        Some(pool) if !pool.is_empty() => pool,
        _ => name,
    }
}

#[derive(Default)]
pub struct QuickHasher(u64);

impl std::hash::Hasher for QuickHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u32(&mut self, word: u32) {
        self.write_u64(u64::from(word));
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

pub type Quick<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<QuickHasher>>;

pub(crate) fn parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&[T]) -> R + Sync) -> Vec<R> {
    let workers = std::thread::available_parallelism().map_or(4, |cpus| cpus.get()).min(16).min(items.len().max(1));
    let each = items.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = items.chunks(each).map(|chunk| scope.spawn(|| work(chunk))).collect();
        handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
    })
}

pub struct Recording {
    pub path: PathBuf,
    reader: Reader,
    pub meta: BTreeMap<String, String>,
    pub summary: BTreeMap<String, String>,
    pub sites: Vec<Site>,
    pub edges: HashMap<u32, Edge>,
    pub threads: Vec<Thread>,
    pub frames: Vec<FrameTime>,
    pub names: HashMap<(u64, u64), String>,
    pub images: Vec<(u64, u64, String)>,
    pub waits: HashMap<u32, (Option<Wait>, u32, u64)>,
    by_tid: HashMap<u64, u32>,
    pub facts: HashMap<String, facts::FactDef>,
    gpu_stamps: bool,
    card: OnceLock<card::Card>,
    pub ended: u64,
    symbols: OnceLock<Symbols>,
    sampled: OnceLock<Sampled>,
    labels: OnceLock<Labels>,
    deep: OnceLock<BTreeMap<u64, String>>,
    bare: OnceLock<Vec<(u64, bool)>>,
}

fn pairs(reader: &Reader, kind: u16) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (_, rows) in reader.tables(kind) {
        for (key, value) in rows.texts("key").iter().zip(rows.texts("value")) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

impl Recording {
    pub fn open(path: &Path) -> Result<Self, String> {
        let reader = Reader::open(path).map_err(|error| error.to_string())?;
        let meta = pairs(&reader, schema::META.kind);
        let summary = pairs(&reader, schema::SUMMARY.kind);
        let mut sites = Vec::new();
        for (_, rows) in reader.tables(schema::SITES.kind) {
            let (ids, kinds, lines) = (rows.numbers("id"), rows.numbers("kind"), rows.numbers("line"));
            for i in 0..rows.count {
                let id = ids[i] as usize;
                if sites.len() <= id {
                    sites.resize(id + 1, Site { kind: None, name: String::new(), file: String::new(), line: 0 });
                }
                sites[id] = Site {
                    kind: SiteKind::from_code(kinds[i] as u32),
                    name: rows.texts("name")[i].clone(),
                    file: rows.texts("file")[i].clone(),
                    line: lines[i],
                };
            }
        }
        let mut edges = HashMap::new();
        for (_, rows) in reader.tables(schema::BOUNDARIES.kind) {
            for i in 0..rows.count {
                let slot = rows.numbers("slot")[i] as u32;
                if (slot as usize) < sites.len() {
                    continue;
                }
                edges.insert(
                    slot,
                    Edge {
                        kind: Boundary::from_code(rows.numbers("kind")[i] as u8),
                        timed: rows.numbers("timed")[i] != 0,
                        name: rows.texts("name")[i].clone(),
                        frame: rows.numbers("frame").get(i).and_then(|&frame| (frame as u32).checked_sub(1)),
                    },
                );
            }
        }
        let mut threads: Vec<Thread> = Vec::new();
        for (_, rows) in reader.tables(schema::THREADS.kind) {
            for i in 0..rows.count {
                let stream = rows.numbers("stream")[i] as usize;
                if threads.len() <= stream {
                    threads.resize(stream + 1, Thread::default());
                }
                let name = &rows.texts("name")[i];
                threads[stream].tid = rows.numbers("tid")[i];
                if !name.is_empty() {
                    threads[stream].name = name.clone();
                }
            }
        }
        let mut names = HashMap::new();
        for (_, rows) in reader.tables(schema::NAMES.kind) {
            for i in 0..rows.count {
                names.insert((rows.numbers("space")[i], rows.numbers("id")[i]), rows.texts("text")[i].clone());
            }
        }
        let ended = summary
            .get("duration_ns")
            .and_then(|text| text.parse().ok())
            .unwrap_or_else(|| reader.entries.iter().map(|entry| entry.t1).max().unwrap_or(0));
        let mut marks: Vec<(u64, u64)> = Vec::new();
        for (_, rows) in reader.tables(schema::FRAME_INDEX.kind) {
            marks.extend(rows.numbers("frame").iter().copied().zip(rows.numbers("t").iter().copied()));
        }
        marks.sort_unstable_by_key(|&(_, at)| at);
        let frames = marks
            .windows(2)
            .map(|pair| FrameTime { frame: pair[0].0, at: pair[0].1, took: pair[1].1.saturating_sub(pair[0].1) })
            .collect();
        let mut images = Vec::new();
        let mut title = true;
        for (_, rows) in reader.tables(schema::MODULES.kind) {
            for i in (0..rows.count).filter(|&i| rows.numbers("kind")[i] == schema::MODULE_TITLE) {
                let path = &rows.texts("path")[i];
                let name = if std::mem::take(&mut title) { "title" } else { path.rsplit('/').next().unwrap_or(path) };
                images.push((rows.numbers("base")[i], rows.numbers("size")[i], name.to_owned()));
            }
        }
        let mut waits = HashMap::new();
        for (_, rows) in reader.tables(schema::WAITS.kind) {
            for i in 0..rows.count {
                let kind = Wait::from_code(rows.numbers("kind")[i] as u8);
                waits.insert(rows.numbers("id")[i] as u32, (kind, rows.numbers("place")[i] as u32, rows.numbers("object")[i]));
            }
        }
        let by_tid = threads.iter().enumerate().map(|(stream, thread)| (thread.tid, stream as u32)).collect();
        let facts = facts::described(&reader);
        let gpu_stamps = facts.get("stamps").is_some_and(|def| {
            reader.blocks(schema::FACT_KINDS + def.code).any(|entry| entry.count > 0)
        });
        Ok(Self {
            path: path.to_path_buf(),
            reader,
            meta,
            summary,
            sites,
            edges,
            threads,
            frames,
            names,
            images,
            waits,
            by_tid,
            facts,
            gpu_stamps,
            card: OnceLock::new(),
            ended,
            symbols: OnceLock::new(),
            sampled: OnceLock::new(),
            labels: OnceLock::new(),
            deep: OnceLock::new(),
            bare: OnceLock::new(),
        })
    }

    pub fn bare(&self) -> &[(u64, bool)] {
        self.bare.get_or_init(|| {
            let Some(rows) = self.table_unsorted("bare frames") else {
                return Vec::new();
            };
            let (frames, bare) = (self.column("bare frames", &rows, "frame"), self.column("bare frames", &rows, "bare"));
            let mut turns: Vec<(u64, bool)> = frames.iter().zip(bare).map(|(&frame, &bare)| (frame, bare != 0)).collect();
            turns.sort_unstable();
            turns
        })
    }

    pub fn steady_stamps(&self, frame: u64) -> Option<bool> {
        if self.deep_frames().range(frame.saturating_sub(2)..=frame).next().is_some() {
            return None;
        }
        self.stamped(frame)
    }

    pub fn stamped(&self, frame: u64) -> Option<bool> {
        if !self.gpu_stamps {
            return Some(false);
        }
        let turns = self.bare();
        let Some(at) = turns.partition_point(|&(turn, _)| turn <= frame).checked_sub(1) else {
            return Some(true);
        };
        let (turn, bare) = turns[at];
        (frame >= turn + BARE_SETTLES).then_some(!bare)
    }

    pub fn table(&self, name: &str, from: u64, to: u64) -> Option<facts::Rows> {
        let def = self.facts.get(name)?;
        Some(facts::read(&self.reader, def, from, to))
    }

    pub fn facts_between(&self, def: &facts::FactDef, from: u64, to: u64) -> facts::Rows {
        facts::read_unsorted(&self.reader, def, from, to)
    }

    pub(crate) fn rows_between(&self, name: &str, from: u64, to: u64) -> facts::Rows {
        let Some(def) = self.facts.get(name) else {
            return facts::Rows::default();
        };
        let blocks: Vec<&crate::format::Entry> = self.reader.blocks(schema::FACT_KINDS + def.code).filter(|entry| entry.t1 >= from && entry.t0 <= to).collect();
        let parts = parallel(&blocks, |blocks| {
            let mut rows = facts::Rows { columns: vec![Vec::new(); def.fields.len()], ..facts::Rows::default() };
            for entry in blocks {
                if let Some(decoded) = self.reader.decode(entry) {
                    rows.take(def, &decoded, from, to);
                }
            }
            rows
        });
        let mut all = facts::Rows { columns: vec![Vec::new(); def.fields.len()], ..facts::Rows::default() };
        for part in parts {
            all.append(part);
        }
        all
    }

    pub(crate) fn column<'a>(&self, table: &str, rows: &'a facts::Rows, name: &str) -> &'a [u64] {
        self.facts.get(table).and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn switched(&self, from: u64, to: u64) -> Vec<Vec<(u64, u8)>> {
        let blocks: Vec<&crate::format::Entry> = self.reader.blocks(schema::SWITCHES.kind).filter(|entry| entry.t1 >= from && entry.t0 <= to).collect();
        let parts = parallel(&blocks, |blocks| {
            let mut by: Vec<Vec<(u64, u8)>> = Vec::new();
            for entry in blocks {
                let Some(rows) = self.reader.decode(entry) else {
                    continue;
                };
                let (times, streams, hows) = (rows.numbers("t"), rows.numbers("stream"), rows.bytes("how"));
                for i in 0..rows.count {
                    if times[i] < from || times[i] > to {
                        continue;
                    }
                    let stream = streams[i] as usize;
                    if by.len() <= stream {
                        by.resize(stream + 1, Vec::new());
                    }
                    by[stream].push((times[i], hows[i]));
                }
            }
            by
        });
        let mut all: Vec<Vec<(u64, u8)>> = vec![Vec::new(); self.threads.len()];
        for part in parts {
            for (stream, mut rows) in part.into_iter().enumerate() {
                if all.len() <= stream {
                    all.resize(stream + 1, Vec::new());
                }
                all[stream].append(&mut rows);
            }
        }
        for rows in &mut all {
            rows.sort_unstable();
        }
        all
    }

    pub fn rows_in(&self, code: u16) -> u64 {
        self.reader.blocks(schema::FACT_KINDS + code).map(|entry| u64::from(entry.count)).sum()
    }

    pub fn table_unsorted(&self, name: &str) -> Option<facts::Rows> {
        let def = self.facts.get(name)?;
        Some(facts::read_unsorted(&self.reader, def, 0, u64::MAX))
    }

    pub fn entity_name(&self, code: u16, id: u64) -> Option<String> {
        self.names.get(&(u64::from(code) + 16, id)).cloned()
    }

    pub fn ring_name(&self, id: u64) -> Option<&str> {
        self.names.get(&(NAME_RING, id)).map(String::as_str)
    }

    pub fn program_name(&self, hash: u64) -> Option<&str> {
        self.names.get(&(NAME_PROGRAM, hash)).map(String::as_str)
    }

    pub fn card(&self) -> &card::Card {
        self.card.get_or_init(|| card::Card::read(self))
    }

    pub fn counter_total(&self, name: &str) -> u64 {
        let Some(sites) = self.sites.iter().position(|site| site.name == name) else {
            return 0;
        };
        let Some(rows) = self.table("counters", 0, u64::MAX) else {
            return 0;
        };
        let def = &self.facts["counters"];
        let (Some(site), Some(value)) = (def.field("site"), def.field("value")) else {
            return 0;
        };
        (0..rows.len()).filter(|&i| rows.columns[site][i] == sites as u64).map(|i| rows.columns[value][i]).sum()
    }

    pub fn whole(&self) -> bool {
        self.reader.whole
    }

    pub fn bytes(&self) -> u64 {
        self.reader.bytes()
    }

    pub fn held(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(out, "{:>10} {:>12} {:>8}  table", "size", "rows", "blocks");
        for (name, blocks, rows, bytes) in self.reader.held() {
            let _ = writeln!(out, "{:>10} {:>12} {:>8}  {name}", text::size(bytes), text::grouped(rows), blocks);
        }
        out
    }

    pub fn records(&self) -> u64 {
        let counted = [schema::EVENTS.kind, schema::SAMPLES.kind, schema::SWITCHES.kind, schema::FAULTS.kind, schema::TALLIES.kind];
        self.reader.entries.iter().filter(|entry| counted.contains(&entry.kind)).map(|entry| u64::from(entry.count)).sum()
    }

    pub fn fact(&self, key: &str) -> u64 {
        self.summary.get(key).and_then(|text| text.parse().ok()).unwrap_or(0)
    }

    pub fn period(&self) -> u64 {
        match self.fact("sample_period_ns") {
            0 => 1_000_000_000u64.checked_div(self.meta.get("sample_hz").and_then(|text| text.parse().ok()).unwrap_or(0)).unwrap_or(0),
            period => period,
        }
    }

    pub fn ticks_per_ns(&self) -> f64 {
        self.summary.get("ticks_per_ns").and_then(|text| text.parse().ok()).filter(|&rate: &f64| rate > 0.0).unwrap_or(1.0)
    }

    pub fn thread(&self, stream: u32) -> String {
        match self.threads.get(stream as usize) {
            Some(thread) if !thread.name.is_empty() => thread.name.clone(),
            Some(thread) => format!("tid {}", thread.tid),
            None => format!("thread {stream}"),
        }
    }

    pub fn tid(&self, stream: u32) -> u64 {
        self.threads.get(stream as usize).map_or(0, |thread| thread.tid)
    }

    fn entries(&self, shared: &[bool]) -> Vec<HashMap<[u32; 3], u64>> {
        let symbols = self.symbols();
        let mut first: Vec<[u32; 3]> = vec![[u32::MAX; 3]; symbols.path_parent.len()];
        for path in 2..first.len() {
            let above = symbols.path_parent[path] as usize;
            let mut chain = first[above];
            let function = symbols.path_function[path];
            if symbols.in_title(function)
                && let Some(free) = chain.iter().position(|&taken| taken == u32::MAX)
                && (free == 0 || chain[free - 1] != function)
            {
                chain[free] = function;
            }
            first[path] = chain;
        }
        let mut chains: Vec<HashMap<[u32; 3], u64>> = vec![HashMap::new(); shared.len()];
        for &((stream, path), samples) in self.sampled() {
            if !shared.get(stream as usize).copied().unwrap_or(false) || symbols.path_top[path as usize] == CUT {
                continue;
            }
            let top = symbols.path_top[path as usize];
            if symbols.path_parent[top as usize] == WHOLE && first[path as usize][0] != u32::MAX {
                *chains[stream as usize].entry(first[path as usize]).or_default() += samples;
            }
        }
        chains
    }

    pub fn labels(&self) -> &Labels {
        self.labels.get_or_init(|| {
            let names: Vec<String> = (0..self.threads.len() as u32).map(|stream| self.thread(stream)).collect();
            let mut count: HashMap<&str, usize> = HashMap::new();
            for name in &names {
                *count.entry(name).or_default() += 1;
            }
            let shared: Vec<bool> = names.iter().map(|name| count[name.as_str()] > 1).collect();
            let mut one = names.clone();
            if shared.iter().any(|&shared| shared) {
                let symbols = self.symbols();
                let mut chains = self.entries(&shared);
                let root = |seen: &HashMap<[u32; 3], u64>| {
                    let mut by: HashMap<u32, u64> = HashMap::new();
                    for (found, samples) in seen {
                        *by.entry(found[0]).or_default() += samples;
                    }
                    by.into_iter().max_by_key(|&(function, samples)| (samples, function)).map(|(function, _)| function)
                };
                let passes_on = |seen: &HashMap<[u32; 3], u64>, root: u32| {
                    let mut under: HashMap<u32, u64> = HashMap::new();
                    for (found, samples) in seen.iter().filter(|(found, _)| found[0] == root) {
                        *under.entry(found[1]).or_default() += samples;
                    }
                    let all: u64 = under.values().sum();
                    let most = under.iter().filter(|(function, _)| **function != u32::MAX).map(|(_, samples)| *samples).max().unwrap_or(0);
                    most * 50 >= all * 49
                };
                let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
                for (stream, name) in names.iter().enumerate().filter(|(stream, _)| shared[*stream]) {
                    groups.entry(name).or_default().push(stream);
                }
                for streams in groups.values() {
                    for _ in 0..2 {
                        let mut rooted: HashMap<u32, Vec<usize>> = HashMap::new();
                        for &stream in streams {
                            if let Some(root) = root(&chains[stream]) {
                                rooted.entry(root).or_default().push(stream);
                            }
                        }
                        let mut stripped = false;
                        for (root, under) in rooted {
                            let through = under.iter().filter(|&&stream| passes_on(&chains[stream], root)).count();
                            if under.len() < 2 || through * 10 < under.len() * 9 {
                                continue;
                            }
                            for stream in under {
                                let deeper: HashMap<[u32; 3], u64> = std::mem::take(&mut chains[stream])
                                    .into_iter()
                                    .filter(|(found, _)| found[0] == root && found[1] != u32::MAX)
                                    .map(|(found, samples)| ([found[1], found[2], u32::MAX], samples))
                                    .fold(HashMap::new(), |mut all, (found, samples)| {
                                        *all.entry(found).or_default() += samples;
                                        all
                                    });
                                chains[stream] = deeper;
                                stripped = true;
                            }
                        }
                        if !stripped {
                            break;
                        }
                    }
                    for &stream in streams {
                        if let Some(entry) = root(&chains[stream]) {
                            let name = symbols.short(entry);
                            let entry = name.strip_prefix("title+").unwrap_or(&name);
                            one[stream] = format!("{} @{entry}", names[stream]);
                        }
                    }
                }
            }
            let mut again: HashMap<&str, usize> = HashMap::new();
            for label in &one {
                *again.entry(label).or_default() += 1;
            }
            let alone = one.iter().map(|label| again[label.as_str()] == 1).collect();
            let group = one.iter().map(|label| pooled(label).to_owned()).collect();
            Labels { one, group, alone }
        })
    }

    pub fn label(&self, stream: u32) -> &str {
        self.labels().one.get(stream as usize).map_or("?", String::as_str)
    }

    pub fn pool(&self, stream: u32) -> &str {
        self.labels().group.get(stream as usize).map_or("?", String::as_str)
    }

    pub fn named(&self, stream: u32) -> String {
        let labels = self.labels();
        match labels.one.get(stream as usize) {
            Some(label) if labels.alone[stream as usize] => label.clone(),
            Some(label) => format!("{label} [{}]", self.tid(stream)),
            None => format!("thread {stream}"),
        }
    }

    pub fn stream_of(&self, tid: u32) -> Option<u32> {
        self.by_tid.get(&u64::from(tid)).copied()
    }

    pub fn thread_of_tid(&self, tid: u32) -> Option<String> {
        self.by_tid.get(&u64::from(tid)).map(|&stream| self.named(stream))
    }

    pub fn deep_frames(&self) -> &BTreeMap<u64, String> {
        self.deep.get_or_init(|| {
            let mut out = BTreeMap::new();
            let Some(rows) = self.table_unsorted("deep frames") else {
                return out;
            };
            let def = self.facts.get("deep frames");
            let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
            let (frames, whys) = (get("frame"), get("why"));
            for i in 0..rows.len() {
                let why = pengvin_probe::facts::DeepWhy::from_value(whys.get(i).copied().unwrap_or(0)).map_or("?", |why| why.name());
                out.insert(frames.get(i).copied().unwrap_or(0), why.to_owned());
            }
            out
        })
    }

    pub fn is_deep(&self, frame: u64) -> bool {
        self.deep_frames().contains_key(&frame)
    }

    pub fn space(&self) -> &'static str {
        if self.summary.get("sampler").is_some_and(|sampler| sampler.starts_with("user and kernel")) { "" } else { " in user space" }
    }

    pub fn waker(&self, tid: u32) -> String {
        if tid == 0 {
            return "the kernel, from an interrupt".to_owned();
        }
        self.thread_of_tid(tid)
            .or_else(|| self.names.get(&(NAME_ELSEWHERE, u64::from(tid))).cloned())
            .unwrap_or_else(|| format!("tid {tid}"))
    }

    pub fn streams(&self, wanted: Option<&str>) -> Result<Option<Vec<bool>>, String> {
        let Some(wanted) = wanted else {
            return Ok(None);
        };
        let lower = wanted.to_ascii_lowercase();
        let mask: Vec<bool> = (0..self.threads.len() as u32)
            .map(|stream| self.label(stream).to_ascii_lowercase().contains(&lower) || self.tid(stream).to_string() == lower)
            .collect();
        if !mask.iter().any(|&found| found) {
            let mut pools: Vec<&str> = (0..self.threads.len() as u32).map(|stream| self.pool(stream)).collect();
            pools.sort_unstable();
            pools.dedup();
            return Err(format!("no thread named {wanted}: there are {}", pools.join(", ")));
        }
        Ok(Some(mask))
    }

    pub fn window(&self, frames: Option<(u64, u64)>) -> Result<(u64, u64), String> {
        match frames {
            None => Ok((0, u64::MAX)),
            Some((first, last)) => self.span(first, last),
        }
    }

    pub fn frames_in(&self, from: u64, to: u64) -> &[FrameTime] {
        let first = self.frames.partition_point(|frame| frame.at < from);
        let last = self.frames.partition_point(|frame| frame.at < to);
        &self.frames[first..last.max(first)]
    }

    pub fn site(&self, site: u32) -> &str {
        self.sites.get(site as usize).map_or("?", |site| site.name.as_str())
    }

    pub fn edge(&self, slot: u32) -> String {
        self.edges.get(&slot).map_or_else(|| format!("boundary {slot}"), |edge| text::import(&edge.name))
    }

    pub fn place(&self, place: u32) -> String {
        self.names.get(&(NAME_WAIT_PLACE, u64::from(place))).cloned().unwrap_or_else(|| format!("{place:#x}"))
    }

    pub fn address(&self, at: u64) -> String {
        match self.images.iter().find(|(base, size, _)| at >= *base && at - base < *size) {
            Some((base, _, name)) => format!("{name}+{:#x}", at - base),
            None => format!("{at:#x}"),
        }
    }

    pub fn waited(&self, kind: Option<Wait>, place: u32, object: u64) -> String {
        match kind {
            Some(Wait::Mutex) if object != 0 => format!("wait: mutex at {}, taken at {}", self.place(place), self.place(object as u32)),
            Some(kind) if kind.placed() => format!("wait: {} at {}", kind.name(), self.place(place)),
            Some(kind @ (Wait::CriticalSection | Wait::SrwLock | Wait::ConditionVariable | Wait::Address)) if object != 0 => format!("wait: {} {}", kind.name(), self.address(object)),
            Some(kind) if object != 0 => format!("wait: {} {object:#x}", kind.name()),
            Some(kind) => format!("wait: {}", kind.name()),
            None => "wait".to_owned(),
        }
    }

    pub fn by(&self, kind: Option<Wait>, holder: u32) -> Option<String> {
        let who = self.thread_of_tid(holder)?;
        let how = match kind {
            Some(Wait::TitleEvent) => "set by",
            Some(Wait::TitleSemaphore) => "released by",
            _ => "held by",
        };
        Some(format!("{how} {who}"))
    }

    pub fn wait(&self, kind: Option<Wait>, place: u32, holder: u32, object: u64) -> String {
        let what = self.waited(kind, place, object);
        match self.by(kind, holder) {
            Some(by) => format!("{what}, {by}"),
            None => what,
        }
    }

    pub fn frame_stream(&self) -> Option<u32> {
        if let Some(stream) = self.summary.get("frame_stream").and_then(|text| text.parse().ok()) {
            return Some(stream);
        }
        let entry = self.reader.blocks(schema::EVENTS.kind).find(|entry| {
            self.reader.decode(entry).is_some_and(|rows| rows.bytes("kind").contains(&FRAME))
        })?;
        Some(entry.stream)
    }

    pub fn events(&self, from: u64, to: u64, stream: Option<u32>) -> Vec<Event> {
        let mut before: HashMap<u32, &crate::format::Entry> = HashMap::new();
        let mut chosen = Vec::new();
        for entry in self.reader.blocks(schema::EVENTS.kind) {
            if entry.t0 > to || stream.is_some_and(|stream| stream != entry.stream) {
                continue;
            }
            if entry.t1 >= from {
                chosen.push(entry);
            } else if before.get(&entry.stream).is_none_or(|last| last.offset < entry.offset) {
                before.insert(entry.stream, entry);
            }
        }
        chosen.extend(before.into_values());
        chosen.sort_by_key(|entry| entry.offset);
        let mut out = Vec::new();
        for entry in chosen {
            self.decoded(entry, &mut out);
        }
        out
    }

    fn decoded(&self, entry: &crate::format::Entry, out: &mut Vec<Event>) {
        let Some(rows) = self.reader.decode(entry) else {
            return;
        };
        let (kinds, sites, times, argcs, args) =
            (rows.bytes("kind"), rows.numbers("site"), rows.numbers("t"), rows.bytes("argc"), rows.numbers("args"));
        let mut next = 0;
        for i in 0..rows.count {
            let argc = argcs[i] as usize;
            let given = &args[next..next + argc];
            next += argc;
            let arg = |n: usize| given.get(n).copied().unwrap_or(0);
            let site = sites[i] as u32;
            let what = match kinds[i] {
                schema::EVENT_CARRIED => What::Carried { site },
                BEGIN => What::Begin { site, arg: given.first().copied() },
                END => What::End,
                CALL => What::Call { slot: site, took: arg(0) },
                WAIT => match self.waits.get(&site) {
                    Some(&(kind, place, object)) => What::Wait { place, took: arg(0), holder: arg(1) as u32, kind, object },
                    None => What::Wait { place: site, took: arg(0), holder: arg(1) as u32, kind: Wait::from_code((arg(1) >> 32) as u8), object: arg(2) },
                },
                FRAME => What::Frame(arg(0)),
                _ => continue,
            };
            out.push(Event { stream: entry.stream, block: entry.offset, at: times[i], what });
        }
    }

    fn rows4(&self, kind: u16, from: u64, to: u64, columns: [&str; 4]) -> Vec<[u64; 4]> {
        let mut out = Vec::new();
        for entry in self.reader.blocks(kind) {
            if entry.t1 < from || entry.t0 > to {
                continue;
            }
            let Some(rows) = self.reader.decode(entry) else {
                continue;
            };
            let column = |name: &str| -> Vec<u64> {
                let numbers = rows.numbers(name);
                if numbers.is_empty() { rows.bytes(name).iter().map(|&byte| u64::from(byte)).collect() } else { numbers.to_vec() }
            };
            let read = columns.map(column);
            for i in 0..rows.count {
                if read[0][i] >= from && read[0][i] <= to {
                    out.push([read[0][i], read[1][i], read[2][i], read[3][i]]);
                }
            }
        }
        out.sort_unstable();
        out
    }

    pub fn samples(&self, from: u64, to: u64) -> Vec<[u64; 4]> {
        self.rows4(schema::SAMPLES.kind, from, to, ["t", "stream", "stack", "cpu"])
    }

    pub fn switches(&self, from: u64, to: u64) -> Vec<[u64; 4]> {
        self.rows4(schema::SWITCHES.kind, from.saturating_sub(LOOK_BACK), to, ["t", "stream", "cpu", "how"])
    }

    pub fn faults(&self, from: u64, to: u64) -> Vec<[u64; 4]> {
        self.rows4(schema::FAULTS.kind, from, to, ["t", "stream", "address", "frame"])
    }

    pub fn tallies(&self, frame: u64, ended: u64) -> Vec<[u64; 4]> {
        let mut out = Vec::new();
        for entry in self.reader.blocks(schema::TALLIES.kind) {
            if entry.t1 < ended || entry.t0 > ended + LOOK_BACK {
                continue;
            }
            let Some(rows) = self.reader.decode(entry) else {
                continue;
            };
            let frames = rows.numbers("frame");
            if !frames.contains(&frame) {
                continue;
            }
            for i in (0..rows.count).filter(|&i| frames[i] == frame) {
                out.push([rows.numbers("stream")[i], rows.numbers("slot")[i], rows.numbers("count")[i], rows.numbers("sum")[i]]);
            }
        }
        out
    }

    pub fn symbols(&self) -> &Symbols {
        self.symbols.get_or_init(|| self.read_symbols())
    }

    fn read_symbols(&self) -> Symbols {
        let mut symbols = Symbols::default();
        let place = |list: &mut Vec<u32>, at: usize, value: u32| {
            if list.len() <= at {
                list.resize(at + 1, u32::MAX);
            }
            list[at] = value;
        };
        for (entry, rows) in self.reader.tables(schema::STACKS.kind) {
            for i in 0..rows.count {
                place(&mut symbols.stack_parent, entry.stream as usize + i, rows.numbers("parent")[i] as u32);
                place(&mut symbols.stack_frame, entry.stream as usize + i, rows.numbers("frame")[i] as u32);
            }
        }
        for (entry, rows) in self.reader.tables(schema::FRAMES.kind) {
            let ids = rows.numbers("id");
            for i in 0..rows.count {
                let id = ids.get(i).map_or(entry.stream as usize + i, |&id| id as usize);
                place(&mut symbols.frame_function, id, rows.numbers("function")[i] as u32);
                place(&mut symbols.frame_module, id, rows.numbers("module")[i] as u32);
                if symbols.frame_rva.len() <= id {
                    symbols.frame_rva.resize(id + 1, 0);
                }
                symbols.frame_rva[id] = rows.numbers("rva")[i];
            }
        }
        for (entry, rows) in self.reader.tables(schema::FUNCTIONS.kind) {
            for i in 0..rows.count {
                let at = entry.stream as usize + i;
                if symbols.functions.len() <= at {
                    symbols.functions.resize(at + 1, (0, String::new()));
                }
                symbols.functions[at] = (rows.numbers("module")[i] as u32, rows.texts("name")[i].clone());
                if symbols.function_start.len() <= at {
                    symbols.function_start.resize(at + 1, 0);
                }
                symbols.function_start[at] = rows.numbers("start")[i];
            }
        }
        for (_, rows) in self.reader.tables(schema::MODULES.kind) {
            for i in 0..rows.count {
                let id = rows.numbers("id")[i] as u32;
                symbols.modules.insert(id, rows.texts("path")[i].clone());
                if rows.numbers("kind")[i] == schema::MODULE_TITLE {
                    symbols.titles.push(id);
                }
            }
        }
        symbols.paths();
        symbols
    }

    pub fn sampled(&self) -> &Sampled {
        self.sampled.get_or_init(|| self.sampled_in(0, u64::MAX))
    }

    pub fn sampled_in(&self, from: u64, to: u64) -> Sampled {
        let blocks: Vec<&crate::format::Entry> =
            self.reader.blocks(schema::SAMPLES.kind).filter(|entry| entry.t1 >= from && entry.t0 < to).collect();
        let symbols = self.symbols();
        let parts = parallel(&blocks, |blocks| {
            let mut counted: HashMap<(u32, u32), u64> = HashMap::new();
            for entry in blocks {
                let Some(rows) = self.reader.decode(entry) else {
                    continue;
                };
                let (times, streams, stacks) = (rows.numbers("t"), rows.numbers("stream"), rows.numbers("stack"));
                for i in (0..rows.count).filter(|&i| times[i] >= from && times[i] < to) {
                    *counted.entry((streams[i] as u32, symbols.path(stacks[i] as u32))).or_default() += 1;
                }
            }
            counted
        });
        let mut all: HashMap<(u32, u32), u64> = HashMap::new();
        for part in parts {
            if all.is_empty() {
                all = part;
                continue;
            }
            for (key, samples) in part {
                *all.entry(key).or_default() += samples;
            }
        }
        let mut out: Sampled = all.into_iter().collect();
        out.sort_unstable();
        out
    }

    pub(crate) fn sampled_by<K: Eq + std::hash::Hash + Send>(&self, from: u64, to: u64, key: impl Fn(u64, u32, u32) -> Option<K> + Sync) -> HashMap<K, u64> {
        let blocks: Vec<&crate::format::Entry> =
            self.reader.blocks(schema::SAMPLES.kind).filter(|entry| entry.t1 >= from && entry.t0 < to).collect();
        let symbols = self.symbols();
        let parts = parallel(&blocks, |blocks| {
            let mut counted: HashMap<K, u64> = HashMap::new();
            for entry in blocks {
                let Some(rows) = self.reader.decode(entry) else {
                    continue;
                };
                let (times, streams, stacks) = (rows.numbers("t"), rows.numbers("stream"), rows.numbers("stack"));
                for i in (0..rows.count).filter(|&i| times[i] >= from && times[i] < to) {
                    if let Some(key) = key(times[i], streams[i] as u32, symbols.path(stacks[i] as u32)) {
                        *counted.entry(key).or_default() += 1;
                    }
                }
            }
            counted
        });
        let mut all: HashMap<K, u64> = HashMap::new();
        for part in parts {
            for (key, samples) in part {
                *all.entry(key).or_default() += samples;
            }
        }
        all
    }

    pub(crate) fn sampled_at(&self, from: u64, to: u64) -> HashMap<u32, u64> {
        let blocks: Vec<&crate::format::Entry> =
            self.reader.blocks(schema::SAMPLES.kind).filter(|entry| entry.t1 >= from && entry.t0 < to).collect();
        let symbols = self.symbols();
        let parts = parallel(&blocks, |blocks| {
            let mut counted: HashMap<u32, u64> = HashMap::new();
            for entry in blocks {
                let Some(rows) = self.reader.decode(entry) else {
                    continue;
                };
                let (times, stacks) = (rows.numbers("t"), rows.numbers("stack"));
                for i in (0..rows.count).filter(|&i| times[i] >= from && times[i] < to) {
                    if let Some(&frame) = symbols.stack_frame.get(stacks[i] as usize) {
                        *counted.entry(frame).or_default() += 1;
                    }
                }
            }
            counted
        });
        let mut all: HashMap<u32, u64> = HashMap::new();
        for part in parts {
            for (frame, samples) in part {
                *all.entry(frame).or_default() += samples;
            }
        }
        all
    }

    pub(crate) fn counted_by<K: Eq + std::hash::Hash + Send>(&self, from: u64, to: u64, key: impl Fn(u32, u32) -> Option<K> + Sync) -> HashMap<K, [u64; 5]> {
        let blocks: Vec<&crate::format::Entry> =
            self.reader.blocks(schema::SAMPLES.kind).filter(|entry| entry.t1 >= from && entry.t0 < to).collect();
        let symbols = self.symbols();
        let parts = parallel(&blocks, |blocks| {
            let mut counted: HashMap<K, [u64; 5]> = HashMap::new();
            for entry in blocks {
                let Some(rows) = self.reader.decode(entry) else {
                    continue;
                };
                let (times, streams, stacks) = (rows.numbers("t"), rows.numbers("stream"), rows.numbers("stack"));
                let counters = ["instructions", "cycles", "misses", "tlb"].map(|name| rows.numbers(name));
                for i in (0..rows.count).filter(|&i| times[i] >= from && times[i] < to) {
                    if let Some(key) = key(streams[i] as u32, symbols.path(stacks[i] as u32)) {
                        let into = counted.entry(key).or_default();
                        into[0] += 1;
                        for (at, counter) in counters.iter().enumerate() {
                            into[at + 1] += counter.get(i).copied().unwrap_or(0);
                        }
                    }
                }
            }
            counted
        });
        let mut all: HashMap<K, [u64; 5]> = HashMap::new();
        for part in parts {
            for (key, counted) in part {
                let into = all.entry(key).or_default();
                for at in 0..5 {
                    into[at] += counted[at];
                }
            }
        }
        all
    }

    pub fn sample_loss_ceiling(&self) -> Option<f64> {
        let (kept, lost) = (self.fact("samples"), self.fact("lost_samples"));
        let share = lost as f64 / (kept + lost).max(1) as f64;
        (lost > 0).then_some(share)
    }

    pub(crate) fn scan<A: Send + Default>(&self, from: u64, to: u64, mask: Option<&[bool]>, visit: impl Fn(&mut A, u32, &[Event]) + Sync) -> Vec<A> {
        let mut by_stream: BTreeMap<u32, Vec<&crate::format::Entry>> = BTreeMap::new();
        for entry in self.reader.blocks(schema::EVENTS.kind) {
            if entry.t1 < from || entry.t0 >= to || mask.is_some_and(|mask| !mask.get(entry.stream as usize).copied().unwrap_or(false)) {
                continue;
            }
            by_stream.entry(entry.stream).or_default().push(entry);
        }
        let mut streams: Vec<(u32, Vec<&crate::format::Entry>)> = by_stream.into_iter().collect();
        streams.sort_by_key(|(_, blocks)| std::cmp::Reverse(blocks.iter().map(|entry| u64::from(entry.count)).sum::<u64>()));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let workers = std::thread::available_parallelism().map_or(4, |cpus| cpus.get()).min(16).min(streams.len().max(1));
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    scope.spawn(|| {
                        let mut all = A::default();
                        let mut events = Vec::new();
                        loop {
                            let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some((stream, blocks)) = streams.get(at) else {
                                break;
                            };
                            let mut ordered = blocks.clone();
                            ordered.sort_by_key(|entry| entry.offset);
                            for entry in ordered {
                                events.clear();
                                self.decoded(entry, &mut events);
                                visit(&mut all, *stream, &events);
                            }
                        }
                        all
                    })
                })
                .collect();
            handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
        })
    }

    pub fn tallied(&self, first: u64, last: u64, mask: Option<&[bool]>) -> Vec<[u64; 5]> {
        let mut out = Vec::new();
        for (_, rows) in self.reader.tables(schema::TALLIES.kind) {
            let columns = ["frame", "stream", "slot", "count", "sum"].map(|name| rows.numbers(name));
            for i in 0..rows.count {
                let row = columns.map(|column| column[i]);
                if row[0] >= first && row[0] <= last && mask.is_none_or(|mask| mask.get(row[1] as usize).copied().unwrap_or(false)) {
                    out.push(row);
                }
            }
        }
        out
    }

    pub fn top(&self) -> Vec<(u32, u64)> {
        let mut out = Vec::new();
        for (_, rows) in self.reader.tables(schema::TOP.kind) {
            out.extend(rows.numbers("function").iter().map(|&function| function as u32).zip(rows.numbers("samples").iter().copied()));
        }
        out
    }

    pub fn thread_totals(&self) -> Vec<[u64; 8]> {
        let mut out = Vec::new();
        for (_, rows) in self.reader.tables(schema::THREAD_TOTALS.kind) {
            let columns = ["stream", "cpu", "switches", "preempted", "faults", "events", "lost", "samples"].map(|name| rows.numbers(name));
            for i in 0..rows.count {
                out.push(columns.map(|column| column[i]));
            }
        }
        out
    }

    pub fn system(&self) -> Vec<(String, String, Vec<(u64, u64)>)> {
        let mut keys: Vec<(String, String, Vec<(u64, u64)>)> = Vec::new();
        for (_, rows) in self.reader.tables(schema::SYSTEM_KEYS.kind) {
            for i in 0..rows.count {
                let id = rows.numbers("id")[i] as usize;
                if keys.len() <= id {
                    keys.resize(id + 1, (String::new(), String::new(), Vec::new()));
                }
                keys[id] = (rows.texts("name")[i].clone(), rows.texts("unit")[i].clone(), Vec::new());
            }
        }
        for (_, rows) in self.reader.tables(schema::SYSTEM.kind) {
            for i in 0..rows.count {
                if let Some(key) = keys.get_mut(rows.numbers("key")[i] as usize) {
                    key.2.push((rows.numbers("t")[i], rows.numbers("value")[i]));
                }
            }
        }
        keys
    }

    pub fn marks(&self) -> Vec<(u64, String)> {
        let mut marks = Vec::new();
        for (_, rows) in self.reader.tables(schema::MARKS.kind) {
            marks.extend(rows.numbers("t").iter().map(|&at| (at, USER_MARK.to_owned())));
        }
        marks.sort();
        marks
    }

    pub fn frame_at(&self, at: u64) -> Option<usize> {
        let index = self.frames.partition_point(|frame| frame.at <= at).checked_sub(1)?;
        (at < self.frames[index].at + self.frames[index].took).then_some(index)
    }

    pub fn frame_numbered(&self, number: u64) -> Option<usize> {
        self.frames.iter().position(|frame| frame.frame == number)
    }

    pub fn span(&self, first: u64, last: u64) -> Result<(u64, u64), String> {
        let missing = |number: u64| match (self.frames.first(), self.frames.last()) {
            (Some(first), Some(last)) => format!("no frame {number} in the recording: it has {} to {}", first.frame, last.frame),
            _ => format!("no frame {number} in the recording: the title never began one"),
        };
        let (first_at, last_at) = (
            self.frame_numbered(first).ok_or_else(|| missing(first))?,
            self.frame_numbered(last).ok_or_else(|| missing(last))?,
        );
        Ok((self.frames[first_at].at, self.frames[last_at].at + self.frames[last_at].took))
    }
}
