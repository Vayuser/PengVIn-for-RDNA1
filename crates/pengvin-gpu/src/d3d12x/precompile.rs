use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use pengvin_probe::{Condvar, Mutex};
use std::time::{Duration, Instant};

use pengvin_shader::native::{NativeProgram, header as nh, primitive_header as ph};

use super::compiler::{self, HeavyRoom, HeavySemaphore, JobWeight, StageSize};
use super::first_use::{self, Use};
use super::pipeline::{self, Built, PipelineState, ShippedGraphics, Targets};
use super::shipped::Shipped;
use crate::vk::host::PrecompileBuckets;

const STATE: &str = "precompile.state";
const POISONED: &str = "precompile-poisoned.txt";
const COMPLETE: &str = "precompile-complete.stamp";

pub struct Left {
    pub first_uses: bool,
    pub all: bool,
    pub poisoned: Option<String>,
}

pub fn left(cache: &Path, stamp: &str) -> Left {
    let seed = *blake3::hash(stamp.as_bytes()).as_bytes();
    let dir = super::object_store::shaders_in(cache);
    Left {
        first_uses: !first_use::unchanged_in(&dir, &seed),
        all: std::fs::read(dir.join(COMPLETE)).ok().as_deref() != Some(seed.as_slice()),
        poisoned: std::fs::read_to_string(dir.join(POISONED))
            .ok()
            .map(|text| text.trim_end().to_owned())
            .filter(|text| !text.is_empty()),
    }
}

pub fn roots_journal(cache: &Path) -> std::path::PathBuf {
    super::object_store::shaders_in(cache).join(first_use::ROOTS)
}

fn keep_complete(stamp: &[u8; 32], note: &mut impl FnMut(&str)) {
    let path = super::object_store::shaders_dir().join(COMPLETE);
    if let Err(why) = std::fs::write(&path, stamp) {
        note(&format!("{}: {why}; the next run compiles everything again", path.display()));
    }
}
const STATE_MAGIC: &[u8; 8] = b"PVPRST01";
const START: u8 = 1;
const END: u8 = 2;
const QUEUED: u8 = 3;
const POISON: u8 = 4;
const FINISHED: u8 = 5;
const END_OK: u8 = 6;
const DIED: u8 = 7;
const DIED_RECORD: usize = 9;
const REFUSED: u8 = 8;
const REFUSED_BY_TRANSLATION: u8 = 1;
const REFUSED_BY_DRIVER: u8 = 2;
const REFUSED_FILE: &str = "precompile-refused.txt";
const WORDS: u8 = 9;
const WORDS_RECORD: usize = 1 + 32 + 4 + 1;
const WORDS_BARRIER: u8 = 1;
const WORDS_REFUSED: u8 = 2;
/// A job's stages are being translated to size it: a death then names it as a build's would.
const SIZING: u8 = 10;
const SIZED: u8 = 11;
const DEATHS_WITH_NOTHING_BETWEEN: usize = 3;
const JOB_RECORD: usize = 1 + 32 + 1 + 4;
const MAX_DERIVED: usize = 16;

pub const CHECKPOINT_EXIT_CODE: i32 = 75;

const GUESSED_ROOTS: [u32; 3] = [0xc00, 0x0, 0x400];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Job {
    Graphics(usize),
    Compute(usize, bool),
    Use(usize),
    ComputeGuess(usize, u8),
}

impl Job {
    fn encode(self) -> [u8; 5] {
        let (tag, index) = match self {
            Job::Graphics(k) => (0u8, k),
            Job::Compute(k, false) => (1, k),
            Job::Compute(k, true) => (2, k),
            Job::Use(i) => (3, i),
            Job::ComputeGuess(k, g) => (4 + g, k),
        };
        let mut out = [tag, 0, 0, 0, 0];
        out[1..].copy_from_slice(&(index as u32).to_le_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let index = u32::from_le_bytes(bytes[1..5].try_into().ok()?) as usize;
        match bytes[0] {
            0 => Some(Job::Graphics(index)),
            1 => Some(Job::Compute(index, false)),
            2 => Some(Job::Compute(index, true)),
            3 => Some(Job::Use(index)),
            g @ 4..=6 => Some(Job::ComputeGuess(index, g - 4)),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Counts {
    done: AtomicUsize,
    cached: AtomicUsize,
    compiled: AtomicUsize,
    failed: AtomicUsize,
    failed_translation: AtomicUsize,
    failed_driver: AtomicUsize,
    refused: AtomicUsize,
    wrong_guesses: AtomicUsize,
    unknown_targets: AtomicUsize,
    other_stages: AtomicUsize,
    same: AtomicUsize,
    unreplayable: AtomicUsize,
    poisoned: AtomicUsize,
    live_builds: AtomicUsize,
    carried: AtomicUsize,
    carried_cached: AtomicUsize,
    carried_rebuilt: AtomicUsize,
}

pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub cached: usize,
    pub compiled: usize,
    pub failed: usize,
    pub elapsed: Duration,
}

pub struct Poisoned {
    pub key: [u8; 32],
    pub what: String,
    pub why: String,
}

#[derive(Default)]
pub struct Report {
    pub graphics_entries: usize,
    pub compute_entries: usize,
    pub distinct_entries: usize,
    pub pipelines: usize,
    pub cached: usize,
    pub compiled: usize,
    pub failed: usize,
    pub failed_translation: usize,
    pub failed_driver: usize,
    pub carried: usize,
    pub carried_cached: usize,
    pub carried_rebuilt: usize,
    pub refused: usize,
    pub unknown_targets: usize,
    pub other_stages: usize,
    pub unknown_roots: usize,
    pub wrong_guesses: usize,
    pub same_pipeline: usize,
    pub ordered_by_first_use: usize,
    pub first_uses: usize,
    pub first_uses_covered: usize,
    pub first_uses_by_kind: [(usize, usize); 3],
    pub first_uses_rekeyed: usize,
    pub first_uses_folded: usize,
    pub first_uses_dropped: usize,
    pub first_uses_new: Option<usize>,
    pub skipped_poisoned: usize,
    pub poisoned: Vec<Poisoned>,
    pub slowest: Vec<(Duration, String)>,
    pub object_store: Option<String>,
    pub read: Duration,
    pub wall: Duration,
    pub checkpoint: bool,
    pub done: usize,
    pub total: usize,
    pub first_uses_unchanged: bool,
}

pub struct Died {
    pub code: i32,
}

enum Skip {
    Refused,
    WrongGuess,
    UnknownTargets,
    OtherStages,
    Unreplayable,
}

enum Ready {
    Shipped(Box<pipeline::Shipped>),
    Variant(Box<PipelineState>, Targets),
    Compute(Box<NativeProgram>, bool),
}

impl Ready {
    fn key(&self) -> Option<[u8; 32]> {
        match self {
            Ready::Shipped(s) => Some(s.key()),
            Ready::Variant(pso, targets) => pso.variant_key(targets),
            Ready::Compute(cs, counted) => Some(pipeline::compute_key(cs, *counted)),
        }
    }

    fn build(&self) -> (Built, Option<pipeline::Refusal>) {
        match self {
            Ready::Shipped(s) => s.build(),
            Ready::Variant(pso, targets) => pso.build_variant(targets),
            Ready::Compute(cs, counted) => pipeline::build_shipped_compute(cs, *counted),
        }
    }

    fn objects(&self, vk: &super::backend::VkBackend, visit: &mut pipeline::EachObject<'_>) {
        match self {
            Ready::Shipped(s) => s.objects(vk, visit),
            Ready::Variant(pso, targets) => pso.variant_objects(targets, vk, visit),
            Ready::Compute(cs, counted) => pipeline::compute_objects(vk, cs, *counted, visit),
        }
    }
}

/// What the sizing pass found for each stage key: None where the translator refuses it.
type Sizes = HashMap<[u8; 32], Option<StageSize>>;

/// A stored binary the driver refuses still compiles, gated by its own words. With `sizes`, a
/// missing stage's words are the sizing pass's and nothing is translated.
fn compiled_words(prepared: &Result<Ready, Skip>, sizes: Option<&Sizes>) -> Option<usize> {
    let (Ok(ready), Some(vk)) = (prepared, super::backend::get()) else {
        return None;
    };
    let sized = |key: &[u8; 32]| sized_words(sizes?, key);
    largest_missing(
        &mut |visit| ready.objects(vk, visit),
        &|key| vk.object_is_stored(key),
        sizes.is_some().then_some(&sized as &dyn Fn(&[u8; 32]) -> Option<usize>),
    )
}

/// A stage the pass did not size is a bug: translating it here would charge it unseen.
fn sized_words(sizes: &Sizes, key: &[u8; 32]) -> Option<usize> {
    match sizes.get(key) {
        Some(size) => size.map(|s| s.words),
        None => panic!("stage {} was not sized before its job was looked at", hex(key)),
    }
}

/// None where every stage is stored or refused by the translator: nothing compiles. Without
/// `words`, a missing stage counts 0 words.
fn largest_missing(
    objects: &mut dyn FnMut(&mut pipeline::EachObject<'_>),
    stored: &dyn Fn(&[u8; 32]) -> bool,
    words: Option<&dyn Fn(&[u8; 32]) -> Option<usize>>,
) -> Option<usize> {
    let mut largest = None;
    let mut looked = HashSet::new();
    objects(&mut |key, _| {
        if looked.insert(key) && !stored(&key) {
            largest = match words {
                Some(words) => largest.max(words(&key)),
                None => Some(0),
            };
        }
    });
    largest
}

static STATE_FILE: Mutex<Option<File>> = Mutex::new(None);

fn record(bytes: &[u8]) {
    if let Some(f) = STATE_FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = f.write_all(bytes);
    }
}

const JOBS: &str = "precompile-jobs.tsv";
const JOBS_HEADER: &str = "start_unix_ms\ttook_ms\tdriver_ms\tpermit_wait_ms\tresult\tkind\tkey\twhat\n";

static JOBS_FILE: Mutex<Option<File>> = Mutex::new(None);

fn job_line(
    start_unix_ms: u128,
    took: Duration,
    (driver, waited): (Duration, Duration),
    result: &str,
    kind: &str,
    key: &[u8; 32],
    what: &str,
) -> String {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    format!(
        "{start_unix_ms}\t{:.1}\t{:.1}\t{:.1}\t{result}\t{kind}\t{}\t{what}\n",
        ms(took),
        ms(driver),
        ms(waited),
        hex_prefix(key),
    )
}

fn open_jobs(state: &Path, goes_on: bool) {
    let path = state.with_file_name(JOBS);
    let file = if goes_on && path.is_file() {
        std::fs::OpenOptions::new().append(true).open(&path)
    } else {
        File::create(&path).and_then(|mut f| f.write_all(JOBS_HEADER.as_bytes()).map(|()| f))
    };
    *JOBS_FILE.lock().unwrap_or_else(|e| e.into_inner()) = file.ok();
}

fn record_job(line: &str) {
    if let Some(f) = JOBS_FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = f.write_all(line.as_bytes());
    }
}

fn flush_state() {
    if let Some(f) = STATE_FILE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = f.flush();
    }
}

fn job_record(op: u8, key: &[u8; 32], job: Job) -> [u8; JOB_RECORD] {
    let mut r = [0u8; JOB_RECORD];
    r[0] = op;
    r[1..33].copy_from_slice(key);
    r[33..].copy_from_slice(&job.encode());
    r
}

fn poison_record(p: &Poisoned) -> Vec<u8> {
    let mut r = vec![POISON];
    r.extend_from_slice(&p.key);
    for text in [&p.what, &p.why] {
        let bytes = &text.as_bytes()[..text.len().min(u16::MAX as usize)];
        r.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        r.extend_from_slice(bytes);
    }
    r
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Refused {
    key: [u8; 32],
    whose: u8,
    line: String,
}

fn words_record(key: &[u8; 32], size: Option<StageSize>) -> [u8; WORDS_RECORD] {
    let mut r = [0u8; WORDS_RECORD];
    r[0] = WORDS;
    r[1..33].copy_from_slice(key);
    let (words, flags) = match size {
        Some(s) => (s.words, if s.barrier { WORDS_BARRIER } else { 0 }),
        None => (0, WORDS_REFUSED),
    };
    r[33..37].copy_from_slice(&u32::try_from(words).unwrap_or(u32::MAX).to_le_bytes());
    r[37] = flags;
    r
}

fn refused_record(r: &Refused) -> Vec<u8> {
    let mut out = vec![REFUSED];
    out.extend_from_slice(&r.key);
    out.push(r.whose);
    let bytes = &r.line.as_bytes()[..r.line.len().min(u16::MAX as usize)];
    out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(bytes);
    out
}

#[derive(Default)]
struct Past {
    refused: Vec<Refused>,
    started: HashMap<[u8; 32], Job>,
    ended: HashSet<[u8; 32]>,
    completed: HashMap<[u8; 32], Job>,
    queued: HashMap<[u8; 32], Job>,
    poisoned: Vec<Poisoned>,
    finished: bool,
    deaths: Vec<(i32, u32)>,
    words: Sizes,
    /// Jobs between their SIZING and SIZED: apart from builds, as jobs sharing a pipeline are
    /// sized side by side, and a sized job is not a built one.
    sizing: HashSet<([u8; 32], Job)>,
    sized: u32,
}

fn past(data: &[u8], stamp: &[u8; 32]) -> Past {
    let mut p = Past::default();
    if data.get(..8) != Some(STATE_MAGIC) || data.get(8..40) != Some(stamp) {
        return p;
    }
    let mut at = 40;
    while let Some(&op) = data.get(at) {
        match op {
            START | END | END_OK | QUEUED | SIZING | SIZED => {
                let Some(r) = data.get(at..at + JOB_RECORD) else {
                    break;
                };
                let key: [u8; 32] = r[1..33].try_into().unwrap();
                if let Some(job) = Job::decode(&r[33..]) {
                    match op {
                        START => {
                            p.started.insert(key, job);
                            p.ended.remove(&key);
                        }
                        SIZING => {
                            p.sizing.insert((key, job));
                        }
                        SIZED => {
                            p.sized += u32::from(p.sizing.remove(&(key, job)));
                        }
                        END => {
                            p.ended.insert(key);
                            p.completed.remove(&key);
                        }
                        END_OK => {
                            if p.started.contains_key(&key) {
                                p.ended.insert(key);
                            }
                            p.completed.insert(key, job);
                        }
                        _ => {
                            p.queued.insert(key, job);
                        }
                    }
                }
                at += JOB_RECORD;
            }
            POISON => {
                let Some(key) = data.get(at + 1..at + 33) else {
                    break;
                };
                let mut texts = Vec::new();
                let mut cursor = at + 33;
                for _ in 0..2 {
                    let Some(len) = data.get(cursor..cursor + 2) else {
                        break;
                    };
                    let len = usize::from(u16::from_le_bytes([len[0], len[1]]));
                    let Some(text) = data.get(cursor + 2..cursor + 2 + len) else {
                        break;
                    };
                    texts.push(String::from_utf8_lossy(text).into_owned());
                    cursor += 2 + len;
                }
                let [what, why] = <[String; 2]>::try_from(texts).unwrap_or_default();
                if why.is_empty() {
                    break;
                }
                p.poisoned.push(Poisoned {
                    key: key.try_into().unwrap(),
                    what,
                    why,
                });
                at = cursor;
            }
            REFUSED => {
                let (Some(key), Some(&whose), Some(len)) =
                    (data.get(at + 1..at + 33), data.get(at + 33), data.get(at + 34..at + 36))
                else {
                    break;
                };
                let len = usize::from(u16::from_le_bytes([len[0], len[1]]));
                let Some(text) = data.get(at + 36..at + 36 + len) else {
                    break;
                };
                let key: [u8; 32] = key.try_into().unwrap();
                if !p.refused.iter().any(|r| r.key == key) {
                    p.refused.push(Refused { key, whose, line: String::from_utf8_lossy(text).into_owned() });
                }
                at += 36 + len;
            }
            WORDS => {
                let Some(r) = data.get(at..at + WORDS_RECORD) else {
                    break;
                };
                let key: [u8; 32] = r[1..33].try_into().unwrap();
                let words = u32::from_le_bytes(r[33..37].try_into().unwrap()) as usize;
                let size = (r[37] & WORDS_REFUSED == 0).then_some(StageSize {
                    words,
                    barrier: r[37] & WORDS_BARRIER != 0,
                });
                p.words.insert(key, size);
                at += WORDS_RECORD;
            }
            FINISHED => {
                p.finished = true;
                at += 1;
            }
            DIED => {
                let Some(r) = data.get(at + 1..at + DIED_RECORD) else {
                    break;
                };
                let code = i32::from_le_bytes(r[..4].try_into().unwrap());
                let finished = u32::from_le_bytes(r[4..].try_into().unwrap());
                p.deaths.push((code, finished));
                at += DIED_RECORD;
            }
            _ => break,
        }
    }
    p
}

/// Pipelines built or sized to the end in the launch that died.
fn finished(p: &Past) -> u32 {
    p.started.keys().filter(|k| p.ended.contains(*k)).count() as u32 + p.sized
}

/// What was compiling, or being sized, when the launch died: one entry per pipeline.
fn compiling(p: &Past) -> Vec<([u8; 32], Job)> {
    let building = p.started.iter().filter(|(k, _)| !p.ended.contains(*k)).map(|(k, j)| (*k, *j));
    let mut seen = HashSet::new();
    building.chain(p.sizing.iter().copied()).filter(|(k, _)| seen.insert(*k)).collect()
}

fn dies_on_everything(deaths: &[(i32, u32)]) -> bool {
    let Some(last) = deaths.len().checked_sub(DEATHS_WITH_NOTHING_BETWEEN).map(|from| &deaths[from..]) else {
        return false;
    };
    last.iter().all(|&(code, finished)| code == last[0].0 && finished == 0)
}

struct Guard {
    poisoned: HashSet<[u8; 32]>,
    refused: Vec<Refused>,
    completed: HashSet<[u8; 32]>,
    queued: HashSet<[u8; 32]>,
    deferred: Mutex<Vec<Job>>,
    serial: AtomicBool,
    /// Stages sized by an earlier launch of this step.
    words: Sizes,
}

enum Opened {
    Run(Box<Guard>, Vec<Poisoned>),
    Finished(Vec<Poisoned>),
}

pub(crate) fn hex(key: &[u8; 32]) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

fn retain_completed(p: &mut Past, died: Option<&Died>, keep_completed: bool) {
    if !keep_completed || (p.finished && died.is_none()) {
        p.completed.clear();
    }
    if p.finished && died.is_none() {
        p.refused.clear();
        p.words.clear();
    }
}

fn fresh_state(p: &Past, stamp: &[u8; 32]) -> Vec<u8> {
    let mut fresh = Vec::with_capacity(40 + JOB_RECORD * (p.queued.len() + p.completed.len()));
    fresh.extend_from_slice(STATE_MAGIC);
    fresh.extend_from_slice(stamp);
    for poisoned in &p.poisoned {
        fresh.extend_from_slice(&poison_record(poisoned));
    }
    for refused in &p.refused {
        fresh.extend_from_slice(&refused_record(refused));
    }
    for &(code, completed) in &p.deaths {
        fresh.push(DIED);
        fresh.extend_from_slice(&code.to_le_bytes());
        fresh.extend_from_slice(&completed.to_le_bytes());
    }
    for (key, job) in &p.completed {
        fresh.extend_from_slice(&job_record(END_OK, key, *job));
    }
    for (key, job) in &p.queued {
        fresh.extend_from_slice(&job_record(QUEUED, key, *job));
    }
    for (key, size) in &p.words {
        fresh.extend_from_slice(&words_record(key, *size));
    }
    fresh
}

fn leave_out_the_skipped(p: &mut Past) {
    for k in &p.ended {
        p.queued.remove(k);
    }
    let skipped: Vec<[u8; 32]> = p.poisoned.iter().map(|x| x.key).chain(p.refused.iter().map(|x| x.key)).collect();
    for key in &skipped {
        p.queued.remove(key);
        p.completed.remove(key);
    }
}

fn end_record_op(warmed: bool, keep_completed: bool) -> u8 {
    if warmed && keep_completed {
        END_OK
    } else {
        END
    }
}

fn open_guard(
    stamp: &[u8; 32],
    died: Option<&Died>,
    keep_completed: bool,
    describe: &dyn Fn(Job) -> String,
    notes: &mut Vec<String>,
) -> Result<Opened, String> {
    let path = super::object_store::shaders_dir().join(STATE);
    let data = std::fs::read(&path).unwrap_or_default();
    let mut p = past(&data, stamp);
    if died.is_none() {
        p.deaths.clear();
    }
    if let Some(died) = died {
        if p.finished {
            notes.push(format!(
                "the step had finished its work when its process died (exit code {})",
                died.code
            ));
            return Ok(Opened::Finished(p.poisoned));
        }
        let finished = finished(&p);
        p.deaths.push((died.code, finished));
        let how = format!("exit code {}", died.code);
        if dies_on_everything(&p.deaths) {
            return Err(format!(
                "the step died {DEATHS_WITH_NOTHING_BETWEEN} times in a row ({how}), each time before it finished a pipeline: the driver's compiler dies on whatever it is given, so no pipeline is the one to skip, and what is not compiled compiles in game"
            ));
        }
        let compiling = compiling(&p);
        match compiling.as_slice() {
            [] => {
                return Err(format!(
                    "the step died ({how}) with no pipeline compiling, so there is nothing to skip"
                ));
            }
            [(key, job)] => {
                p.queued.remove(key);
                p.poisoned.push(Poisoned {
                    key: *key,
                    what: describe(*job),
                    why: format!("the step died ({how}) while it compiled only this pipeline"),
                });
            }
            many => {
                notes.push(format!(
                    "the step died ({how}) with {} pipelines compiling: they compile one at a time after the rest",
                    many.len()
                ));
                p.queued.extend(many.iter().copied());
            }
        }
    }
    retain_completed(&mut p, died, keep_completed);
    leave_out_the_skipped(&mut p);
    let goes_on = !p.queued.is_empty() || !p.completed.is_empty();
    let fresh = fresh_state(&p, stamp);
    let file = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
        .and_then(|()| File::create(&path))
        .and_then(|mut f| f.write_all(&fresh).map(|()| f));
    match file {
        Ok(f) => {
            *STATE_FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
            open_jobs(&path, goes_on);
        }
        Err(e) => notes.push(format!(
            "{}: {e}; a driver crash in this run cannot be traced to its pipeline",
            path.display()
        )),
    }
    Ok(Opened::Run(
        Box::new(Guard {
            poisoned: p.poisoned.iter().map(|x| x.key).collect(),
            refused: p.refused,
            completed: p.completed.into_keys().collect(),
            queued: p.queued.into_keys().collect(),
            deferred: Mutex::new(Vec::new()),
            serial: AtomicBool::new(false),
            words: p.words,
        }),
        p.poisoned,
    ))
}

fn write_refused(carried: &[Refused], now: &[Refused]) {
    let path = super::object_store::shaders_dir().join(REFUSED_FILE);
    let text = refused_list(carried, now);
    if text.is_empty() {
        let _ = std::fs::remove_file(path);
    } else {
        let _ = std::fs::write(path, text);
    }
}

fn refused_list(carried: &[Refused], now: &[Refused]) -> String {
    carried.iter().chain(now).map(|r| format!("shaders: {}\n", r.line)).collect()
}

fn write_poisoned(poisoned: &[Poisoned]) {
    let path = super::object_store::shaders_dir().join(POISONED);
    if poisoned.is_empty() {
        let _ = std::fs::remove_file(path);
    } else {
        let _ = std::fs::write(path, poisoned.iter().map(|p| format!("{}\n", line(p))).collect::<String>());
    }
}

pub fn line(p: &Poisoned) -> String {
    format!("shaders: failed ({}) key={}: driver: killed: {}, skipped from now on", p.what, hex(&p.key), p.why)
}

fn failed_line(what: &str, key: &[u8; 32], refusal: Option<&pipeline::Refusal>) -> String {
    let (programs, whose, why) = match refusal {
        Some(r) => match &r.why {
            pipeline::Why::Translation(why) => (r.programs.as_str(), "translation", why.as_str()),
            pipeline::Why::Driver(why) => (r.programs.as_str(), "driver", why.as_str()),
            pipeline::Why::Unbuilt(why) => (r.programs.as_str(), "unbuilt", *why),
        },
        None => ("", "unbuilt", "no reason given"),
    };
    let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
    let programs = if programs.is_empty() { String::new() } else { format!("{programs} ") };
    format!("failed {programs}({what}) key={}: {whose}: {why}", hex(key))
}

pub fn failed_count(r: &Report) -> String {
    let killed = r.poisoned.len();
    format!(
        "shaders: failed {}: translation {}, driver {}, unbuilt {}, killed {killed}",
        r.failed + killed,
        r.failed_translation,
        r.failed_driver,
        r.failed.saturating_sub(r.failed_translation + r.failed_driver)
    )
}

const COMPUTE_PACKET_FLAGS: usize = 0x12;
const COMPUTE_PACKET_WAVE32: u16 = 1 << 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuildKind {
    Compute,
    Graphics,
}

impl BuildKind {
    fn as_str(self) -> &'static str {
        match self {
            BuildKind::Compute => "compute",
            BuildKind::Graphics => "graphics",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SlowBuild {
    duration: Duration,
    kind: BuildKind,
    key: [u8; 32],
    spirv_words: usize,
    shape: Option<pengvin_shader::SpirvShape>,
    job: Job,
}

impl Ord for SlowBuild {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.duration
            .cmp(&other.duration)
            .then_with(|| self.key.cmp(&other.key))
    }
}

impl PartialOrd for SlowBuild {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

struct SlowestTracker {
    cap: usize,
    heap: BinaryHeap<Reverse<SlowBuild>>,
}

impl SlowestTracker {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            heap: BinaryHeap::with_capacity(cap.saturating_add(1)),
        }
    }

    fn record(&mut self, entry: SlowBuild) {
        if self.cap == 0 {
            return;
        }
        if self.heap.len() < self.cap {
            self.heap.push(Reverse(entry));
        } else if let Some(min) = self.heap.peek()
            && entry.duration > min.0.duration
        {
            self.heap.pop();
            self.heap.push(Reverse(entry));
        }
    }

    fn into_sorted_desc(self) -> Vec<SlowBuild> {
        let mut items: Vec<SlowBuild> = self.heap.into_iter().map(|Reverse(x)| x).collect();
        items.sort_by(|a, b| {
            b.duration
                .cmp(&a.duration)
                .then_with(|| a.key.cmp(&b.key))
        });
        items
    }
}

fn hex_prefix(key: &[u8; 32]) -> String {
    format!("{:02x}{:02x}{:02x}{:02x}", key[0], key[1], key[2], key[3])
}

fn format_slowest_summary(
    entries: &[SlowBuild],
    heavy_jobs: usize,
    heavy_permits: compiler::HeavyAdmission,
) -> String {
    if entries.is_empty() {
        return format!(
            "precompile slowest: none (heavy_jobs={heavy_jobs}, heavy_permits={heavy_permits})"
        );
    }
    let parts: Vec<String> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let shape = match &e.shape {
                Some(shape) => shape.to_string(),
                None => format!("{} words estimated", e.spirv_words),
            };
            format!(
                "#{} {} ({}, {shape}) {:.1}ms",
                i + 1,
                hex_prefix(&e.key),
                e.kind.as_str(),
                e.duration.as_secs_f64() * 1000.0
            )
        })
        .collect();
    format!(
        "precompile slowest: {} (heavy_jobs={heavy_jobs}, heavy_permits={heavy_permits})",
        parts.join(", ")
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JobComplexity {
    weight: JobWeight,
    estimated_spirv_words: usize,
}

fn u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(off..off + 4)?.try_into().ok()?))
}

fn compute_wave64(packet: &[u8]) -> bool {
    packet
        .get(COMPUTE_PACKET_FLAGS..COMPUTE_PACKET_FLAGS + 2)
        .is_none_or(|b| (u16::from_le_bytes([b[0], b[1]]) & COMPUTE_PACKET_WAVE32) == 0)
}

fn pixel_wave64(g: &super::shipped::Graphics<'_>) -> bool {
    let ps_in_ctrl_off = if g.primitive.is_some() {
        ph::PS_IN_CONTROL
    } else {
        nh::PS_IN_CONTROL
    };
    u32_le(g.header, ps_in_ctrl_off).is_none_or(|v| (v & nh::PS_W32) == 0)
}

fn graphics_has_barrier(g: &super::shipped::Graphics<'_>) -> bool {
    g.primitive.or(g.vertex).is_some_and(|(c, _)| compiler::gfx10_has_barrier(c))
        || g.pixel.is_some_and(|(c, _)| compiler::gfx10_has_barrier(c))
}

fn estimate_graphics(db: &Shipped, k: usize) -> JobComplexity {
    let Ok(g) = db.graphics(k) else {
        return JobComplexity {
            weight: JobWeight::Normal,
            estimated_spirv_words: 0,
        };
    };
    let primitive = g.primitive.is_some();
    let geom = g.primitive.or(g.vertex);
    let geom_len = geom.map_or(0, |(c, _)| c.len());
    let px_len = g.pixel.map_or(0, |(c, _)| c.len());
    let geom_mult = if primitive { 5 } else { 2 };
    let px_mult = if pixel_wave64(&g) { 4 } else { 2 };
    let estimated_spirv_words = geom_len
        .saturating_mul(geom_mult)
        .saturating_add(px_len.saturating_mul(px_mult));
    JobComplexity {
        weight: compiler::classify_estimated(estimated_spirv_words, graphics_has_barrier(&g)),
        estimated_spirv_words,
    }
}

fn estimate_compute(db: &Shipped, k: usize) -> JobComplexity {
    let Ok(c) = db.compute(k) else {
        return JobComplexity {
            weight: JobWeight::Normal,
            estimated_spirv_words: 0,
        };
    };
    let mult = if compute_wave64(c.packet) { 4 } else { 2 };
    let estimated_spirv_words = c.code.len().saturating_mul(mult);
    let has_barrier = compiler::gfx10_has_barrier(c.code);
    JobComplexity {
        weight: compiler::classify_estimated(estimated_spirv_words, has_barrier),
        estimated_spirv_words,
    }
}

fn estimate_origin(
    db: &Shipped,
    by_source: &HashMap<[u8; 32], Job>,
    origins: &HashMap<[u8; 32], (u8, Vec<u8>)>,
    id: &[u8; 32],
    depth: usize,
) -> JobComplexity {
    if let Some(&job) = by_source.get(id) {
        return match job {
            Job::Graphics(k) => estimate_graphics(db, k),
            Job::Compute(k, _) | Job::ComputeGuess(k, _) => estimate_compute(db, k),
            Job::Use(_) => JobComplexity {
                weight: JobWeight::Normal,
                estimated_spirv_words: 0,
            },
        };
    }
    let Some((kind, payload)) = origins.get(id) else {
        return JobComplexity {
            weight: JobWeight::Normal,
            estimated_spirv_words: 0,
        };
    };
    match *kind {
        first_use::DERIVED if depth < MAX_DERIVED && payload.len() >= 32 => {
            estimate_origin(db, by_source, origins, payload[..32].try_into().unwrap(), depth + 1)
        }
        first_use::DERIVED => JobComplexity {
            weight: JobWeight::Normal,
            estimated_spirv_words: 0,
        },
        _ => {
            let estimated_spirv_words = payload.len().saturating_mul(2);
            let has_barrier = compiler::gfx10_has_barrier(payload);
            JobComplexity {
                weight: compiler::classify_estimated(estimated_spirv_words, has_barrier),
                estimated_spirv_words,
            }
        }
    }
}

fn classify_job(
    db: &Shipped,
    by_source: &HashMap<[u8; 32], Job>,
    uses: &[Use],
    origins: &HashMap<[u8; 32], (u8, Vec<u8>)>,
    job: Job,
) -> JobComplexity {
    match job {
        Job::Graphics(k) => estimate_graphics(db, k),
        Job::Compute(k, _) | Job::ComputeGuess(k, _) => estimate_compute(db, k),
        Job::Use(i) => uses
            .get(i)
            .and_then(|u| u.origin.as_ref())
            .map(|id| estimate_origin(db, by_source, origins, id, 0))
            .unwrap_or(JobComplexity {
                weight: JobWeight::Normal,
                estimated_spirv_words: 0,
            }),
    }
}

struct QueueState<T> {
    heavy: VecDeque<T>,
    normal: VecDeque<T>,
}

struct PrecompileQueue<T> {
    state: Mutex<QueueState<T>>,
}

impl<T> PrecompileQueue<T> {
    fn new(items: Vec<(T, u8, JobComplexity)>) -> Self {
        let mut heavy_items: Vec<(T, u8, usize)> = Vec::new();
        let mut normal = VecDeque::new();
        for (item, tier, complexity) in items {
            match complexity.weight {
                JobWeight::Heavy => {
                    heavy_items.push((item, tier, complexity.estimated_spirv_words));
                }
                JobWeight::Normal => normal.push_back(item),
            }
        }
        heavy_items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.cmp(&a.2)));
        let heavy: VecDeque<T> = heavy_items.into_iter().map(|(item, _, _)| item).collect();
        Self {
            state: Mutex::new(QueueState { heavy, normal }),
        }
    }

    fn pop_lazy(&self, heavy_sem: &HeavySemaphore) -> Option<(T, bool)> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.heavy.is_empty() {
            if heavy_sem.would_admit_one() {
                return s.heavy.pop_front().map(|item| (item, true));
            }
            if let Some(item) = s.normal.pop_front() {
                return Some((item, false));
            }
            return s.heavy.pop_front().map(|item| (item, true));
        }
        s.normal.pop_front().map(|item| (item, false))
    }

    fn has_pending(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !s.heavy.is_empty() || !s.normal.is_empty()
    }

    fn stop(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.heavy.clear();
        s.normal.clear();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum StageKey {
    Geom(usize, usize),
    Pixel(usize, usize, [u8; 8]),
    Compute(usize, usize, bool),
    Origin([u8; 32], [u8; 8]),
}

struct JobMeta {
    weight: usize,
    bucket: u8,
    stages: [Option<StageKey>; 2],
}

fn graphics_info(
    db: &Shipped,
    k: usize,
    buckets: PrecompileBuckets,
    override_output_kinds: Option<[u8; 8]>,
) -> JobMeta {
    let Ok(g) = db.graphics(k) else {
        return JobMeta {
            weight: 0,
            bucket: 0,
            stages: [None, None],
        };
    };
    let primitive = g.primitive.is_some();
    let px = g.pixel.map(|(code, _)| (code.as_ptr() as usize, code.len()));
    let geom = g
        .primitive
        .or(g.vertex)
        .map(|(code, _)| (code.as_ptr() as usize, code.len()));
    let px_len = px.map_or(0, |x| x.1);
    let geom_len = geom.map_or(0, |x| x.1);
    let ps_wave64 = pixel_wave64(&g);
    let geom_mult = if primitive {
        buckets.primitive_geom_mult
    } else {
        buckets.vertex_geom_mult
    };
    let px_mult = if ps_wave64 {
        buckets.wave64_pixel_mult
    } else {
        buckets.wave32_pixel_mult
    };
    let weight = geom_len
        .saturating_mul(geom_mult)
        .saturating_add(px_len.saturating_mul(px_mult));
    let output_kinds =
        override_output_kinds.unwrap_or_else(|| pipeline::native_target_output_kinds(g.targets));
    let stages = [
        geom.map(|(p, l)| StageKey::Geom(p, l)),
        px.map(|(p, l)| StageKey::Pixel(p, l, output_kinds)),
    ];
    let bucket = buckets.bucket(true, primitive || ps_wave64, weight);
    JobMeta {
        weight,
        bucket,
        stages,
    }
}

fn compute_info(db: &Shipped, k: usize, counted: bool, buckets: PrecompileBuckets) -> JobMeta {
    match db.compute(k) {
        Ok(c) if !c.code.is_empty() => {
            let weight = if compute_wave64(c.packet) {
                c.code.len().saturating_mul(buckets.wave64_compute_mult)
            } else {
                c.code.len()
            };
            JobMeta {
                weight,
                bucket: buckets.bucket(false, false, weight),
                stages: [
                    Some(StageKey::Compute(c.code.as_ptr() as usize, c.code.len(), counted)),
                    None,
                ],
            }
        }
        _ => JobMeta {
            weight: 0,
            bucket: 0,
            stages: [None, None],
        },
    }
}

struct ScheduleCtx<'a> {
    db: &'a Shipped,
    by_source: &'a HashMap<[u8; 32], Job>,
    uses: &'a [Use],
    origins: &'a HashMap<[u8; 32], (u8, Vec<u8>)>,
    buckets: PrecompileBuckets,
}

fn origin_info(
    ctx: &ScheduleCtx<'_>,
    id: &[u8; 32],
    use_kind: u8,
    output_kinds: [u8; 8],
    depth: usize,
) -> Option<JobMeta> {
    if let Some(&job) = ctx.by_source.get(id) {
        return Some(match job {
            Job::Graphics(k) => graphics_info(ctx.db, k, ctx.buckets, Some(output_kinds)),
            Job::Compute(k, _) | Job::ComputeGuess(k, _) => {
                compute_info(ctx.db, k, use_kind == first_use::COUNTED, ctx.buckets)
            }
            Job::Use(_) => return None,
        });
    }
    let (kind, payload) = ctx.origins.get(id)?;
    match *kind {
        first_use::DERIVED if depth < MAX_DERIVED && payload.len() >= 32 => origin_info(
            ctx,
            payload[..32].try_into().unwrap(),
            use_kind,
            output_kinds,
            depth + 1,
        ),
        first_use::DERIVED => None,
        _ => {
            let is_gfx = use_kind == first_use::GRAPHICS;
            let weight = if is_gfx {
                payload.len().saturating_mul(ctx.buckets.origin_graphics_mult)
            } else {
                payload.len()
            };
            let tag = if is_gfx { output_kinds } else { [use_kind; 8] };
            Some(JobMeta {
                weight,
                bucket: ctx.buckets.bucket(is_gfx, false, weight),
                stages: [Some(StageKey::Origin(*id, tag)), None],
            })
        }
    }
}

fn job_schedule_info(ctx: &ScheduleCtx<'_>, job: Job) -> JobMeta {
    match job {
        Job::Graphics(k) => graphics_info(ctx.db, k, ctx.buckets, None),
        Job::Compute(k, counted) => compute_info(ctx.db, k, counted, ctx.buckets),
        Job::ComputeGuess(k, _) => compute_info(ctx.db, k, false, ctx.buckets),
        Job::Use(i) => ctx
            .uses
            .get(i)
            .and_then(|u| {
                let id = u.origin.as_ref()?;
                let output_kinds = if u.kind == first_use::GRAPHICS {
                    pipeline::target_output_kinds(&u.targets)
                } else {
                    [0; 8]
                };
                origin_info(ctx, id, u.kind, output_kinds, 0)
            })
            .unwrap_or(JobMeta {
                weight: 0,
                bucket: 0,
                stages: [None, None],
            }),
    }
}

#[derive(Clone, Copy)]
struct ScheduledItem<T: Copy> {
    tier: u8,
    weight: usize,
    bucket: u8,
    kind: Kind,
    stages: [Option<StageKey>; 2],
    seq: usize,
    job: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Light,
    /// Classified heavy, not yet looked at; a worker takes it whatever the permits, to look.
    Unprobed,
    /// Charged by its largest stage: its stages compile one after another on its worker.
    Heavy(u64),
}

type ItemKey = (Reverse<u8>, usize, Reverse<usize>);

const FIRST_KEY: ItemKey = (Reverse(u8::MAX), 0, Reverse(usize::MAX));

const LAST_KEY: ItemKey = (Reverse(0), usize::MAX, Reverse(0));

type HeavyAt = (Reverse<u8>, u64, ItemKey);

/// The largest that fits in the best tier with one that fits: a first use goes before a guess.
fn heavy_fitting<T: Copy>(
    heavy: &BTreeMap<HeavyAt, ScheduledItem<T>>,
    room: HeavyRoom,
) -> Option<(&HeavyAt, &ScheduledItem<T>)> {
    let most = match room {
        HeavyRoom::Any => u64::MAX,
        HeavyRoom::Bytes(bytes) => bytes,
        HeavyRoom::Full => return None,
    };
    let mut tier = heavy.last_key_value()?.0.0;
    loop {
        let mut fits = heavy.range((tier, 0, FIRST_KEY)..=(tier, most, LAST_KEY));
        if let Some(found) = fits.next_back() {
            return Some(found);
        }
        tier = heavy.range(..(tier, 0, FIRST_KEY)).next_back()?.0.0;
    }
}

impl<T: Copy> PartialEq for ScheduledItem<T> {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl<T: Copy> Eq for ScheduledItem<T> {}

impl<T: Copy> PartialOrd for ScheduledItem<T> {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl<T: Copy> Ord for ScheduledItem<T> {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        self.key().cmp(&other.key())
    }
}

impl<T: Copy> ScheduledItem<T> {
    fn key(&self) -> ItemKey {
        (Reverse(self.tier), self.weight, Reverse(self.seq))
    }

    fn blocking_stage(&self, active: &HashSet<StageKey>) -> Option<StageKey> {
        self.stages.into_iter().flatten().find(|st| active.contains(st))
    }

    fn all_warm(&self, warm: &HashSet<StageKey>) -> bool {
        let mut any = false;
        for st in self.stages.into_iter().flatten() {
            any = true;
            if !warm.contains(&st) {
                return false;
            }
        }
        any
    }
}

struct SchedulerState<T: Copy> {
    heaps: [[BinaryHeap<ScheduledItem<T>>; 2]; 3],
    heavy: [BTreeMap<HeavyAt, ScheduledItem<T>>; 3],
    bucket_mb: [usize; 3],
    active_stages: HashSet<StageKey>,
    warm_stages: HashSet<StageKey>,
    waiting_on: HashMap<StageKey, Vec<ScheduledItem<T>>>,
    mem_used_mb: usize,
    mem_budget_mb: usize,
    in_flight: usize,
    /// Counted from the pop, before they hold a permit.
    heavy_in_flight: usize,
    heavy_bytes: u64,
    stopped: bool,
}

impl<T: Copy> SchedulerState<T> {
    fn bucket_fits(&self, b: usize) -> bool {
        self.in_flight == 0
            || self.bucket_mb[b] <= self.mem_budget_mb.saturating_sub(self.mem_used_mb)
    }

    fn count_heavy(&mut self, charge: u64) {
        self.heavy_in_flight += 1;
        self.heavy_bytes = self.heavy_bytes.saturating_add(charge);
    }

    fn uncount_heavy(&mut self, charge: u64) {
        self.heavy_in_flight = self.heavy_in_flight.saturating_sub(1);
        self.heavy_bytes = self.heavy_bytes.saturating_sub(charge);
    }
}

/// Passes over heavy items the semaphore would not admit, so a worker waits for a permit only
/// when nothing else can run.
struct Scheduler<T: Copy> {
    state: Mutex<SchedulerState<T>>,
    cv: Condvar,
}

struct Dispatched<T: Copy> {
    item: ScheduledItem<T>,
    locked_stages: [Option<StageKey>; 2],
    charged_mb: usize,
    heavy: Option<u64>,
}

enum Next<T: Copy> {
    Item(Box<Dispatched<T>>),
    Done,
    Wait,
    WaitForHeavy,
}

const HEAVY_RECHECK: Duration = Duration::from_millis(100);

impl<T: Copy> Scheduler<T> {
    fn new(
        items: &[(u8, T)],
        bucket_mb: [usize; 3],
        mem_budget_mb: usize,
        mut describe: impl FnMut(T) -> JobMeta,
        kind: impl Fn(T) -> Kind,
    ) -> Self {
        let mut state = SchedulerState {
            heaps: Default::default(),
            heavy: Default::default(),
            bucket_mb,
            active_stages: HashSet::new(),
            warm_stages: HashSet::new(),
            waiting_on: HashMap::new(),
            mem_used_mb: 0,
            mem_budget_mb,
            in_flight: 0,
            heavy_in_flight: 0,
            heavy_bytes: 0,
            stopped: false,
        };
        for (seq, &(tier, job)) in items.iter().enumerate() {
            let meta = describe(job);
            let bucket = usize::from(meta.bucket).min(bucket_mb.len() - 1);
            let item = ScheduledItem {
                tier,
                weight: meta.weight,
                bucket: bucket as u8,
                kind: kind(job),
                stages: meta.stages,
                seq,
                job,
            };
            Self::push(&mut state, bucket, item);
        }
        Self {
            state: Mutex::new(state),
            cv: Condvar::new(),
        }
    }

    fn push(state: &mut SchedulerState<T>, bucket: usize, item: ScheduledItem<T>) {
        match item.kind {
            Kind::Light => state.heaps[bucket][0].push(item),
            Kind::Unprobed => state.heaps[bucket][1].push(item),
            Kind::Heavy(charge) => {
                let at = (Reverse(item.tier), charge, item.key());
                state.heavy[bucket].insert(at, item);
            }
        }
    }

    fn stop(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.stopped = true;
        self.cv.notify_all();
    }

    fn has_pending(&self) -> bool {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.heaps.iter().flatten().any(|h| !h.is_empty())
            || s.heavy.iter().any(|h| !h.is_empty())
            || !s.waiting_on.is_empty()
    }

    fn in_flight(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).in_flight
    }

    fn pop(&self, heavy_sem: &HeavySemaphore) -> Option<Dispatched<T>> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            s = match self.next(&mut s, heavy_sem) {
                Next::Item(d) => return Some(*d),
                Next::Done => return None,
                Next::Wait => self.cv.wait(s).unwrap_or_else(|e| e.into_inner()),
                // The RSS can fall, or a permit be released, with nothing here finishing.
                Next::WaitForHeavy => {
                    let waited = self.cv.wait_timeout(s, HEAVY_RECHECK);
                    waited.unwrap_or_else(|e| e.into_inner()).0
                }
            };
        }
    }

    /// Under the lock: O(log N) per bucket and tier, and one RSS read only where a heavy waits.
    fn next(&self, state: &mut SchedulerState<T>, heavy_sem: &HeavySemaphore) -> Next<T> {
        // Asked once: by the RSS it reads /proc.
        let mut room = None;
        loop {
            if state.stopped {
                self.cv.notify_all();
                return Next::Done;
            }
            let fits = |b: usize| state.bucket_fits(b);
            let buckets = 0..state.bucket_mb.len();
            let heavy_waits = buckets
                .clone()
                .any(|b| fits(b) && !state.heavy[b].is_empty());
            let room = if heavy_waits {
                *room.get_or_insert_with(|| {
                    heavy_sem.room_beside(state.heavy_in_flight, state.heavy_bytes)
                })
            } else {
                HeavyRoom::Full
            };
            let mut pick: Option<(ItemKey, Pick)> = None;
            let mut consider = |key: ItemKey, at: Pick| {
                if pick.is_none_or(|(best, _)| key > best) {
                    pick = Some((key, at));
                }
            };
            for b in buckets.clone().filter(|&b| fits(b)) {
                for (heap, h) in state.heaps[b].iter().enumerate() {
                    if let Some(item) = h.peek() {
                        consider(item.key(), Pick::Heap(b, heap));
                    }
                }
                if let Some((&at, item)) = heavy_fitting(&state.heavy[b], room) {
                    consider(item.key(), Pick::Heavy(b, at));
                }
            }
            let pick = match pick {
                Some((_, at)) => at,
                None if state.in_flight > 0 && heavy_waits => return Next::WaitForHeavy,
                None if state.in_flight > 0 => return Next::Wait,
                // Nothing in flight: the best heavy item runs alone, whatever the room.
                None => match buckets
                    .filter_map(|b| Some((b, *state.heavy[b].last_key_value()?.0)))
                    .max_by_key(|&(_, at)| at)
                {
                    Some((b, at)) => Pick::Heavy(b, at),
                    None => {
                        self.cv.notify_all();
                        return Next::Done;
                    }
                },
            };
            let (b, item) = match pick {
                Pick::Heap(b, heap) => (b, state.heaps[b][heap].pop().unwrap()),
                Pick::Heavy(b, at) => (b, state.heavy[b].remove(&at).unwrap()),
            };
            if let Some(blocker) = item.blocking_stage(&state.active_stages) {
                state.waiting_on.entry(blocker).or_default().push(item);
                continue;
            }
            let was_warm = item.all_warm(&state.warm_stages);
            let charged_mb = if was_warm { 0 } else { state.bucket_mb[b] };
            let mut locked_stages = [None, None];
            for (slot, st) in locked_stages.iter_mut().zip(item.stages) {
                if let Some(st) = st
                    && !state.warm_stages.contains(&st)
                    && state.active_stages.insert(st)
                {
                    *slot = Some(st);
                }
            }
            let heavy = match item.kind {
                Kind::Heavy(charge) => Some(charge),
                Kind::Light | Kind::Unprobed => None,
            };
            if let Some(charge) = heavy {
                state.count_heavy(charge);
            }
            state.in_flight += 1;
            state.mem_used_mb = state.mem_used_mb.saturating_add(charged_mb);
            return Next::Item(Box::new(Dispatched {
                item,
                locked_stages,
                charged_mb,
                heavy,
            }));
        }
    }

    /// Whether a looked-at item builds now: as light where nothing compiles, else as heavy where
    /// [`Self::next`] would take it; otherwise it goes back to wait with the heavy ones.
    fn settle(
        &self,
        d: &mut Dispatched<T>,
        charge: Option<u64>,
        heavy_sem: &HeavySemaphore,
    ) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let state = &mut *s;
        let Some(charge) = charge else {
            state.mem_used_mb = state.mem_used_mb.saturating_sub(d.charged_mb);
            if d.charged_mb > 0 {
                self.cv.notify_all();
            }
            d.charged_mb = 0;
            return true;
        };
        d.item.kind = Kind::Heavy(charge);
        // After the checkpoint stopped the step no build is started: the next launch has it.
        let starts = !state.stopped
            && heavy_sem
                .room_beside(state.heavy_in_flight, state.heavy_bytes)
                .fits(charge);
        if starts {
            state.count_heavy(charge);
            d.heavy = Some(charge);
            return true;
        }
        Self::push(state, usize::from(d.item.bucket), d.item);
        self.release(state, d.locked_stages, d.charged_mb, None, false);
        self.cv.notify_all();
        false
    }

    fn finish(
        &self,
        locked_stages: [Option<StageKey>; 2],
        charged_mb: usize,
        heavy: Option<u64>,
        warmed: bool,
    ) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.release(&mut s, locked_stages, charged_mb, heavy, warmed);
    }

    fn release(
        &self,
        state: &mut SchedulerState<T>,
        locked_stages: [Option<StageKey>; 2],
        charged_mb: usize,
        heavy: Option<u64>,
        warmed: bool,
    ) {
        state.in_flight = state.in_flight.saturating_sub(1);
        if let Some(charge) = heavy {
            state.uncount_heavy(charge);
        }
        state.mem_used_mb = state.mem_used_mb.saturating_sub(charged_mb);
        let mut unlocked = 0usize;
        for st in locked_stages.into_iter().flatten() {
            state.active_stages.remove(&st);
            if warmed {
                state.warm_stages.insert(st);
            }
            if let Some(waiters) = state.waiting_on.remove(&st) {
                unlocked += waiters.len();
                for w in waiters {
                    let bucket = if w.all_warm(&state.warm_stages) {
                        0
                    } else {
                        usize::from(w.bucket)
                    };
                    Self::push(state, bucket, w);
                }
            }
        }
        let can_wake_mem = charged_mb > 0
            && (state.heaps[1..].iter().flatten().any(|h| !h.is_empty())
                || state.heavy[1..].iter().any(|h| !h.is_empty()));
        if unlocked > 1 || can_wake_mem || heavy.is_some() || state.in_flight == 0 {
            self.cv.notify_all();
        } else if unlocked == 1 {
            self.cv.notify_one();
        }
    }
}

#[derive(Clone, Copy)]
enum Pick {
    Heap(usize, usize),
    Heavy(usize, HeavyAt),
}

enum WorkQueue {
    Standard(Box<PrecompileQueue<(Job, usize)>>),
    Bucketed(Box<Scheduler<(Job, usize, bool)>>),
}

impl WorkQueue {
    fn stop(&self) {
        match self {
            WorkQueue::Standard(q) => q.stop(),
            WorkQueue::Bucketed(s) => s.stop(),
        }
    }

    fn has_pending(&self) -> bool {
        match self {
            WorkQueue::Standard(q) => q.has_pending(),
            WorkQueue::Bucketed(s) => s.has_pending(),
        }
    }

    fn in_flight(&self) -> usize {
        match self {
            WorkQueue::Standard(_) => 0,
            WorkQueue::Bucketed(s) => s.in_flight(),
        }
    }
}

/// What a job is prepared from.
struct Programs {
    db: Shipped,
    roots: HashMap<[u8; 32], Option<u32>>,
    by_source: HashMap<[u8; 32], Job>,
    uses: Vec<Use>,
    origins: HashMap<[u8; 32], (u8, Vec<u8>)>,
}

struct Shared {
    programs: Programs,
    /// The sizing pass's, read-only once workers start; empty where it did not run.
    sizes: Sizes,
    queue: WorkQueue,
    checkpoint_completed: bool,
    heavy_jobs: usize,
    heavy_permits: compiler::HeavyAdmission,
    keys: Mutex<HashSet<[u8; 32]>>,
    made: Mutex<HashMap<[u8; 5], [u8; 32]>>,
    built: Mutex<HashMap<[u8; 32], bool>>,
    slowest: Mutex<SlowestTracker>,
    counts: Counts,
    guard: Guard,
    tick: (Mutex<()>, Condvar),
    failures: Mutex<Vec<String>>,
    refused_now: Mutex<Vec<Refused>>,
}

fn take_failures(shared: &Shared) -> Vec<String> {
    std::mem::take(&mut *shared.failures.lock().unwrap_or_else(|e| e.into_inner()))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FirstUseCensus {
    pub graphics_entries: usize,
    pub compute_entries: usize,
    pub uses: [usize; 3],
    pub from_archive: [usize; 3],
    pub compute_without_root: [usize; 3],
    pub in_origins: [usize; 5],
    pub derived_from_archive: usize,
    pub unknown: [usize; 3],
    pub depth_formats: Vec<(u32, usize)>,
    pub recorded_without_d16_s8: bool,
}

#[derive(Debug, Default)]
pub struct ProgramSet {
    pub graphics_entries: usize,
    pub compute_entries: usize,
    pub unreadable: Vec<(char, usize, String)>,
    pub other_stages: usize,
    pub graphics: Vec<[u8; 32]>,
    pub compute: Vec<[u8; 32]>,
    pub stage_binaries: usize,
    pub stage_sets: usize,
    pub code_blobs: usize,
    pub hash: [u8; 32],
}

fn set_hash(graphics: &[[u8; 32]], compute: &[[u8; 32]]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"programs");
    for list in [graphics, compute] {
        h.update(&(list.len() as u64).to_le_bytes());
        for source in list {
            h.update(source);
        }
    }
    *h.finalize().as_bytes()
}

pub const SHIPPED_PROGRAMS: (usize, usize, &str) = (25227, 2684, "bdb63e394fb58532dddb6bd091dc3d4346d771bc9d2e4d097cc9932ebba8243a");

pub fn program_set(game: &Path) -> Result<ProgramSet, String> {
    let db = Shipped::open(game)?;
    let mut set = ProgramSet { graphics_entries: db.graphics_count(), compute_entries: db.compute_count(), ..ProgramSet::default() };
    let mut graphics = HashSet::new();
    let mut compute = HashSet::new();
    let mut binaries = HashSet::new();
    let mut sets = HashSet::new();
    let mut codes = HashSet::new();
    let hash_of = |bytes: &[u8]| *blake3::hash(bytes).as_bytes();
    for k in 0..db.graphics_count() {
        match db.graphics(k) {
            Err(e) => set.unreadable.push(('g', k, e)),
            Ok(g) if g.other_stages => set.other_stages += 1,
            Ok(g) => {
                graphics.insert(g.source());
                let stages = [g.pixel, g.vertex, g.primitive].map(|piece| piece.map(|(code, _)| hash_of(code)));
                for code in stages.iter().flatten() {
                    binaries.insert(*code);
                    codes.insert(*code);
                }
                sets.insert(stages);
            }
        }
    }
    for k in 0..db.compute_count() {
        match db.compute(k) {
            Err(e) => set.unreadable.push(('c', k, e)),
            Ok(c) => {
                compute.insert(c.source());
                codes.insert(hash_of(c.code));
            }
        }
    }
    let mut graphics: Vec<[u8; 32]> = graphics.into_iter().collect();
    let mut compute: Vec<[u8; 32]> = compute.into_iter().collect();
    graphics.sort_unstable();
    compute.sort_unstable();
    set.hash = set_hash(&graphics, &compute);
    set.graphics = graphics;
    set.compute = compute;
    set.stage_binaries = binaries.len();
    set.stage_sets = sets.len();
    set.code_blobs = codes.len();
    Ok(set)
}

struct EntryStages {
    source: [u8; 32],
    stages: Vec<[u8; 16]>,
    complete: bool,
}

#[derive(Debug)]
struct Program {
    stages: Vec<[u8; 16]>,
    complete: bool,
}

#[derive(Debug, Default)]
pub struct ShippedStages {
    pub entry_stages: usize,
    pub unpaired_containers: usize,
    pub embedded_only: usize,
    pub entry_stages_without_container: usize,
    pub archive_containers: usize,
    pub embedded_containers: usize,
    pub unreadable_entries: usize,
    pub incomplete_entries: usize,
    pub shared_sources: usize,
    pub shared_sources_differing: usize,
    pub broken_containers: usize,
    pub unhashed_containers: usize,
    pub stages: Vec<[u8; 16]>,
    pub hash: [u8; 32],
    containers: Vec<[u8; 16]>,
    programs: HashMap<[u8; 32], Program>,
}

impl ShippedStages {
    fn from_parts(
        entries: Vec<EntryStages>,
        unreadable_entries: usize,
        archive: &HashSet<[u8; 16]>,
        (broken_containers, unhashed_containers): (usize, usize),
        embedded: &HashSet<[u8; 16]>,
    ) -> Self {
        let incomplete_entries = entries.iter().filter(|e| !e.complete).count();
        let mut sources: HashMap<[u8; 32], Vec<EntryStages>> = HashMap::new();
        for e in entries {
            sources.entry(e.source).or_default().push(e);
        }
        let shared_sources = sources.values().filter(|v| v.len() > 1).count();
        let shared_sources_differing = sources
            .values()
            .filter(|v| {
                let list = |e: &EntryStages| {
                    let mut s = e.stages.clone();
                    s.sort_unstable();
                    s.dedup();
                    s
                };
                v.iter().any(|e| list(e) != list(&v[0]))
            })
            .count();
        let programs: HashMap<[u8; 32], Program> = sources
            .into_iter()
            .map(|(source, v)| {
                let complete = v.iter().all(|e| e.complete);
                let mut stages: Vec<[u8; 16]> = v.into_iter().flat_map(|e| e.stages).collect();
                stages.sort_unstable();
                stages.dedup();
                (source, Program { stages, complete })
            })
            .collect();
        let entry: HashSet<[u8; 16]> = programs.values().flat_map(|p| p.stages.iter()).copied().collect();
        let unpaired: HashSet<[u8; 16]> = archive.difference(&entry).copied().collect();
        let only: HashSet<[u8; 16]> = embedded.iter().filter(|h| !entry.contains(*h) && !archive.contains(*h)).copied().collect();
        let mut stages: Vec<[u8; 16]> = entry.iter().chain(&unpaired).chain(&only).copied().collect();
        stages.sort_unstable();
        let mut containers: Vec<[u8; 16]> = archive.union(embedded).copied().collect();
        containers.sort_unstable();
        let mut h = blake3::Hasher::new();
        h.update(b"stages");
        h.update(&(stages.len() as u64).to_le_bytes());
        for stage in &stages {
            h.update(stage);
        }
        ShippedStages {
            entry_stages: entry.len(),
            unpaired_containers: unpaired.len(),
            embedded_only: only.len(),
            entry_stages_without_container: entry.difference(archive).count(),
            archive_containers: archive.len(),
            embedded_containers: embedded.len(),
            unreadable_entries,
            incomplete_entries,
            shared_sources,
            shared_sources_differing,
            broken_containers,
            unhashed_containers,
            stages,
            hash: *h.finalize().as_bytes(),
            containers,
            programs,
        }
    }

    pub fn contains(&self, stage: &[u8; 16]) -> bool {
        self.stages.binary_search(stage).is_ok()
    }

    pub fn has_container(&self, stage: &[u8; 16]) -> bool {
        self.containers.binary_search(stage).is_ok()
    }
}

pub const SHIPPED_STAGES: (usize, &str) = (25420, "e8dd894a3a385c24da951513c2fed702e332ade5521e46cd9662817b66af4793");

pub fn stage_set(game: &Path) -> Result<ShippedStages, String> {
    let db = Shipped::open(game)?;
    let mut entries = Vec::new();
    let mut unreadable = 0;
    for k in 0..db.graphics_count() {
        let Ok(g) = db.graphics(k) else {
            unreadable += 1;
            continue;
        };
        let metas = db.graphics_stage_metas(k).ok();
        let stages: Vec<[u8; 16]> = metas.iter().flatten().filter_map(|m| super::shipped::source_hash(m)).collect();
        let complete = metas.is_some_and(|m| !m.is_empty() && m.len() == stages.len());
        entries.push(EntryStages { source: g.source(), stages, complete });
    }
    for k in 0..db.compute_count() {
        let Ok(c) = db.compute(k) else {
            unreadable += 1;
            continue;
        };
        let stages: Vec<[u8; 16]> = super::shipped::source_hash(c.meta).into_iter().collect();
        entries.push(EntryStages { source: c.source(), complete: !stages.is_empty(), stages });
    }
    let mut archive: HashSet<[u8; 16]> = HashSet::new();
    let (mut broken, mut unhashed) = (0, 0);
    super::shipped::visit_named_containers(game, "", |_, container| {
        let Ok(c) = container else {
            broken += 1;
            return;
        };
        let hash = c.part(pengvin_shader::FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)).and_then(|h| <[u8; 16]>::try_from(h).ok());
        match hash {
            Some(h) => {
                archive.insert(h);
            }
            None => unhashed += 1,
        }
    })?;
    let embedded: HashSet<[u8; 16]> = EMBEDDED.iter().flat_map(|f| super::shipped::embedded_hashes(&game.join(f))).collect();
    Ok(ShippedStages::from_parts(entries, unreadable, &archive, (broken, unhashed), &embedded))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct OutsideStages {
    pub uses: usize,
    pub archive_uses: usize,
    pub title_code_uses: usize,
    pub incomplete_archive_uses: usize,
    pub native_uses: usize,
    pub unresolved_uses: usize,
    pub no_origin_uses: usize,
    pub unknown_origin_uses: usize,
    pub unknown_origins: usize,
    pub unknown_listed: Vec<[u8; 32]>,
    pub unhashed_shader_uses: usize,
    pub stages: usize,
    pub archive_stages: usize,
    pub title_code_stages: usize,
    pub roots: usize,
    pub roots_outside: usize,
    pub roots_unrecorded: usize,
    pub roots_listed: Vec<[u8; 32]>,
    pub root_stages_outside: usize,
    pub root_stages_listed: Vec<[u8; 16]>,
    pub outside_stages: usize,
    pub title_code_outside: usize,
    pub archive_outside: usize,
    pub outside_listed: Vec<[u8; 16]>,
    pub archive_stages_without_container: usize,
    pub journal_faults: Vec<String>,
}

impl OutsideStages {
    pub fn proven(&self) -> bool {
        self.journal_faults.is_empty()
            && self.uses != 0
            && self.outside_stages == 0
            && self.roots_unrecorded == 0
            && self.root_stages_outside == 0
            && self.unresolved_uses == 0
            && self.incomplete_archive_uses == 0
            && self.unhashed_shader_uses == 0
    }
}

pub fn outside_stages(set: &ShippedStages, journal: &Path) -> OutsideStages {
    let (uses, roots, _) = first_use::journals_in(journal);
    let natives = first_use::native_stages(journal);
    let mut out = outside_stages_of(set, &uses, &first_use::origin_records(journal), &natives);
    count_roots(set, roots.into_keys(), &natives, &mut out);
    out.journal_faults = first_use::journal_faults(journal, uses.len());
    out
}

fn count_roots(
    set: &ShippedStages,
    roots: impl Iterator<Item = [u8; 32]>,
    natives: &HashMap<[u8; 32], [u8; 16]>,
    out: &mut OutsideStages,
) {
    let mut outside = HashSet::new();
    for source in roots {
        out.roots += 1;
        if set.programs.contains_key(&source) {
            continue;
        }
        out.roots_outside += 1;
        match natives.get(&source) {
            None => out.roots_listed.push(source),
            Some(stage) if !set.contains(stage) => {
                outside.insert(*stage);
            }
            Some(_) => {}
        }
    }
    out.roots_unrecorded = out.roots_listed.len();
    out.roots_listed.sort_unstable();
    out.roots_listed.truncate(5);
    out.root_stages_outside = outside.len();
    out.root_stages_listed = outside.into_iter().collect();
    out.root_stages_listed.sort_unstable();
    out.root_stages_listed.truncate(5);
}

fn outside_stages_of(
    set: &ShippedStages,
    uses: &[Use],
    records: &HashMap<[u8; 32], (u8, Vec<u8>)>,
    natives: &HashMap<[u8; 32], [u8; 16]>,
) -> OutsideStages {
    let mut out = OutsideStages { uses: uses.len(), ..OutsideStages::default() };
    let (mut archive, mut title): (HashSet<[u8; 16]>, HashSet<[u8; 16]>) = (HashSet::new(), HashSet::new());
    let mut unknown: HashSet<[u8; 32]> = HashSet::new();
    for u in uses {
        let Some(o) = u.origin else {
            out.unresolved_uses += 1;
            out.no_origin_uses += 1;
            continue;
        };
        let (mut at, mut steps) = (o, 0);
        let mut program = set.programs.get(&at);
        let mut end = None;
        while program.is_none() {
            match records.get(&at) {
                Some((first_use::DERIVED, payload)) if payload.len() >= 32 && steps < 64 => {
                    at = payload[..32].try_into().unwrap();
                    program = set.programs.get(&at);
                    steps += 1;
                }
                Some((kind, payload)) if matches!(*kind, first_use::STREAM | first_use::PLAIN_GRAPHICS | first_use::PLAIN_COMPUTE) => {
                    end = Some(payload);
                    break;
                }
                _ => break,
            }
        }
        if let Some(p) = program {
            if p.complete {
                out.archive_uses += 1;
                archive.extend(&p.stages);
            } else {
                out.incomplete_archive_uses += 1;
            }
            continue;
        }
        if end.is_none()
            && !records.contains_key(&at)
            && let Some(stage) = natives.get(&at)
        {
            out.native_uses += 1;
            title.insert(*stage);
            continue;
        }
        let hashes = end.and_then(|payload| pipeline::recorded_source_hashes(payload).map(|(list, _)| (list, payload)));
        match hashes {
            Some((list, payload)) if !list.is_empty() => {
                out.title_code_uses += 1;
                out.unhashed_shader_uses += usize::from(pipeline::recorded_unhashed_shaders(payload) != 0);
                title.extend(&list);
            }
            _ => {
                out.unresolved_uses += 1;
                if end.is_none() && !records.contains_key(&at) {
                    out.unknown_origin_uses += 1;
                    unknown.insert(at);
                }
            }
        }
    }
    out.unknown_origins = unknown.len();
    out.unknown_listed = unknown.into_iter().collect();
    out.unknown_listed.sort_unstable();
    out.unknown_listed.truncate(5);
    let outside_of = |stages: &HashSet<[u8; 16]>| stages.iter().filter(|h| !set.contains(h)).copied().collect::<HashSet<_>>();
    let (archive_outside, title_outside) = (outside_of(&archive), outside_of(&title));
    let mut outside: Vec<[u8; 16]> = archive_outside.union(&title_outside).copied().collect();
    outside.sort_unstable();
    out.stages = archive.union(&title).count();
    out.archive_stages = archive.len();
    out.title_code_stages = title.len();
    out.outside_stages = outside.len();
    out.title_code_outside = title_outside.len();
    out.archive_outside = archive_outside.len();
    out.archive_stages_without_container = archive.iter().filter(|h| !set.has_container(h)).count();
    out.outside_listed = outside.into_iter().take(5).collect();
    out
}

pub fn first_use_census(game: &Path, journal: &Path) -> Result<FirstUseCensus, String> {
    let db = Shipped::open(game)?;
    let (graphics, compute) = sources(&db);
    let graphics: HashSet<[u8; 32]> = graphics.into_iter().flatten().collect();
    let compute: HashSet<[u8; 32]> = compute.into_iter().flatten().collect();
    let (uses, roots, origins) = first_use::journals_in(journal);
    let mut census = FirstUseCensus {
        graphics_entries: db.graphics_count(),
        compute_entries: db.compute_count(),
        ..FirstUseCensus::default()
    };
    let mut depth: HashMap<u32, usize> = HashMap::new();
    for u in &uses {
        let kind = usize::from(u.kind.min(2));
        census.uses[kind] += 1;
        if u.kind == first_use::GRAPHICS {
            *depth.entry(u.targets.depth).or_default() += 1;
        }
        match u.origin {
            Some(o) if compute.contains(&o) && roots.contains_key(&o) => census.from_archive[kind] += 1,
            Some(o) if compute.contains(&o) => census.compute_without_root[kind] += 1,
            Some(o) if graphics.contains(&o) => census.from_archive[kind] += 1,
            Some(o) => match origins.get(&o) {
                Some(&(origin_kind, _, _)) => {
                    census.in_origins[usize::from(origin_kind.min(4))] += 1;
                    let (mut at, mut steps) = (o, 0);
                    while let Some(&(first_use::DERIVED, _, Some(base))) = origins.get(&at) {
                        at = base;
                        steps += 1;
                        if steps > 64 {
                            break;
                        }
                    }
                    if origin_kind == first_use::DERIVED && graphics.contains(&at) {
                        census.derived_from_archive += 1;
                    }
                }
                None => census.unknown[kind] += 1,
            },
            None => census.unknown[kind] += 1,
        }
    }
    census.recorded_without_d16_s8 =
        census.uses[0] != 0 && !depth.contains_key(&(crate::vk::ffi::VK_FORMAT_D16_UNORM_S8_UINT as u32));
    census.depth_formats = depth.into_iter().collect();
    census.depth_formats.sort_unstable();
    Ok(census)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct OutsidePrograms {
    pub uses: usize,
    pub programs: usize,
    pub by_kind: [usize; 3],
    pub every_shader_in_archive: usize,
    pub some_shader_in_archive: usize,
    pub no_shader_in_archive: usize,
    pub unreadable: usize,
    pub control_containers: usize,
    pub control_in_archive: usize,
    pub every_shader_a_container: usize,
    pub with_embedded_shader: usize,
    pub embedded_containers: usize,
}

pub const EMBEDDED: [&str; 3] =
    ["XboxBvhBuilder.dll", "game_scarlett_master.exe", "amd_fidelityfx_upscaler_xbox.dll"];

pub fn outside_programs(game: &Path, journal: &Path) -> Result<OutsidePrograms, String> {
    let db = Shipped::open(game)?;
    let (graphics, compute) = sources(&db);
    let graphics: HashSet<[u8; 32]> = graphics.into_iter().flatten().collect();
    let compute: HashSet<[u8; 32]> = compute.into_iter().flatten().collect();
    let mut stages: HashSet<[u8; 16]> = HashSet::new();
    for k in 0..db.graphics_count() {
        for data in db.graphics_stage_metas(k).unwrap_or_default() {
            stages.extend(super::shipped::source_hash(data));
        }
    }
    for k in 0..db.compute_count() {
        if let Ok(c) = db.compute(k) {
            stages.extend(super::shipped::source_hash(c.meta));
        }
    }
    let (uses, _, _) = first_use::journals_in(journal);
    let records = first_use::origin_records(journal);
    let mut out = OutsidePrograms::default();
    let mut containers: HashSet<[u8; 16]> = HashSet::new();
    super::shipped::visit_named_containers(game, "", |_, container| {
        let Ok(c) = container else { return };
        let Some(hash) = c.part(pengvin_shader::FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)) else {
            return;
        };
        out.control_containers += 1;
        let Ok(hash) = <[u8; 16]>::try_from(hash) else { return };
        containers.insert(hash);
        if stages.contains(&hash) {
            out.control_in_archive += 1;
        }
    })?;
    let embedded: HashSet<[u8; 16]> = EMBEDDED.iter().flat_map(|f| super::shipped::embedded_hashes(&game.join(f))).collect();
    out.embedded_containers = embedded.len();
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    for u in &uses {
        let Some(o) = u.origin else { continue };
        if graphics.contains(&o) || compute.contains(&o) {
            continue;
        }
        let (mut at, mut steps) = (o, 0);
        let end = loop {
            match records.get(&at) {
                Some((first_use::DERIVED, payload)) if payload.len() >= 32 && steps < 64 => {
                    at = payload[..32].try_into().unwrap();
                    if graphics.contains(&at) {
                        break None;
                    }
                    steps += 1;
                }
                Some((kind, _)) if matches!(*kind, first_use::STREAM | first_use::PLAIN_GRAPHICS | first_use::PLAIN_COMPUTE) => {
                    break Some((at, *kind));
                }
                _ => break None,
            }
        };
        let Some((id, kind)) = end else { continue };
        out.uses += 1;
        if !seen.insert(id) {
            continue;
        }
        out.programs += 1;
        out.by_kind[match kind {
            first_use::STREAM => 0,
            first_use::PLAIN_GRAPHICS => 1,
            _ => 2,
        }] += 1;
        match records.get(&id).and_then(|(_, payload)| pipeline::recorded_source_hashes(payload)) {
            Some((list, _)) if !list.is_empty() => {
                if list.iter().all(|h| containers.contains(h)) {
                    out.every_shader_a_container += 1;
                }
                if list.iter().any(|h| embedded.contains(h) && !containers.contains(h)) {
                    out.with_embedded_shader += 1;
                }
                let inside = list.iter().filter(|h| stages.contains(*h)).count();
                if inside == list.len() {
                    out.every_shader_in_archive += 1;
                } else if inside > 0 {
                    out.some_shader_in_archive += 1;
                } else {
                    out.no_shader_in_archive += 1;
                }
            }
            _ => out.unreadable += 1,
        }
    }
    Ok(out)
}

pub use super::first_use::MergeCount;

pub fn first_use_merge(game: &Path, out: &Path, inputs: &[&Path]) -> Result<Vec<MergeCount>, String> {
    let db = Shipped::open(game)?;
    let (graphics, compute) = sources(&db);
    let graphics: HashSet<[u8; 32]> = graphics.into_iter().flatten().collect();
    let compute: HashSet<[u8; 32]> = compute.into_iter().flatten().collect();
    first_use::merge_journals(inputs, &graphics, &compute, out)
}

fn sources(db: &Shipped) -> (Vec<Result<[u8; 32], String>>, Vec<Result<[u8; 32], String>>) {
    let threads = super::compiler::host_threads();
    let split = |n: usize, f: &(dyn Fn(usize) -> Result<[u8; 32], String> + Sync)| {
        let per = n.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            let parts: Vec<_> = (0..n)
                .step_by(per)
                .map(|from| scope.spawn(move || (from..(from + per).min(n)).map(f).collect::<Vec<_>>()))
                .collect();
            parts.into_iter().flat_map(|p| p.join().unwrap_or_default()).collect::<Vec<_>>()
        })
    };
    let graphics = split(db.graphics_count(), &|k| db.graphics(k).map(|g| g.source()));
    let compute = split(db.compute_count(), &|k| db.compute(k).map(|c| c.source()));
    (graphics, compute)
}

fn replay(programs: &Programs, id: &[u8; 32], depth: usize) -> Result<PipelineState, String> {
    if let Some(&Job::Graphics(k)) = programs.by_source.get(id) {
        let g = programs.db.graphics(k)?;
        if g.other_stages {
            return Err(format!("graphics pipeline {k} of shaders.rpf has stages not translated"));
        }
        return pipeline::native_graphics_state(&g).ok_or_else(|| format!("graphics pipeline {k} of shaders.rpf is refused"));
    }
    let (kind, payload) = programs.origins.get(id).ok_or("neither in shaders.rpf nor in origins.bin")?;
    match *kind {
        first_use::DERIVED if depth < MAX_DERIVED && payload.len() >= 32 => {
            let base = replay(programs, payload[..32].try_into().unwrap(), depth + 1)?;
            pipeline::replay_derived(&base, &payload[32..])
        }
        first_use::DERIVED => Err("a derived pipeline chain that does not end".into()),
        kind => pipeline::replay_recorded(kind, payload),
    }
}

fn prepare(programs: &Programs, job: Job) -> Result<Ready, Skip> {
    match job {
        Job::Graphics(k) => {
            let g = programs.db.graphics(k).ok().ok_or(Skip::Refused)?;
            if g.other_stages {
                return Err(Skip::OtherStages);
            }
            match pipeline::shipped_graphics(&g) {
                ShippedGraphics::Refused => Err(Skip::Refused),
                ShippedGraphics::UnknownTargets => Err(Skip::UnknownTargets),
                ShippedGraphics::Ready(s) => Ok(Ready::Shipped(s)),
            }
        }
        Job::Compute(k, counted) => {
            let e = programs.db.compute(k).ok().ok_or(Skip::Refused)?;
            let flags = programs.roots.get(&e.source()).copied().flatten();
            pengvin_shader::fspx_compute_slices(e.packet, e.hash, e.code, e.meta, flags)
                .map(|cs| Ready::Compute(Box::new(cs), counted))
                .ok().ok_or(Skip::Refused)
        }
        Job::ComputeGuess(k, g) => {
            let e = programs.db.compute(k).ok().ok_or(Skip::Refused)?;
            let flags = GUESSED_ROOTS.get(usize::from(g)).copied();
            pengvin_shader::fspx_compute_slices(e.packet, e.hash, e.code, e.meta, flags)
                .map(|cs| Ready::Compute(Box::new(cs), false))
                .ok().ok_or(Skip::WrongGuess)
        }
        Job::Use(i) => {
            let u = &programs.uses[i];
            let id = u.origin.as_ref().ok_or(Skip::Unreplayable)?;
            let pso = replay(programs, id, 0).ok().ok_or(Skip::Unreplayable)?;
            match u.kind {
                first_use::GRAPHICS => Ok(Ready::Variant(Box::new(pso), u.targets)),
                kind => pso
                    .compute_program()
                    .map(|cs| Ready::Compute(Box::new(cs), kind == first_use::COUNTED))
                    .ok_or(Skip::Unreplayable),
            }
        }
    }
}

fn exact_spirv_shape(programs: &Programs, job: Job) -> Option<pengvin_shader::SpirvShape> {
    let ready = prepare(programs, job).ok()?;
    let mut total = pengvin_shader::SpirvShape::default();
    let mut stage = |_key: [u8; 32], translate: &dyn Fn() -> (Duration, Vec<u32>)| {
        total.add(&pengvin_shader::spirv_shape(&translate().1));
    };
    match &ready {
        Ready::Shipped(s) => s.translations(&mut stage),
        Ready::Variant(pso, targets) => pso.variant_translations(targets, &mut stage),
        Ready::Compute(cs, counted) => pipeline::compute_translation(cs, *counted, &mut stage),
    }
    (total.words > 0).then_some(total)
}

fn run_worker(shared: &Shared) {
    match &shared.queue {
        WorkQueue::Standard(queue) => {
            let sem = compiler::global_heavy_semaphore();
            while let Some(((job, estimated_words), is_heavy)) = queue.pop_lazy(sem) {
                compiler::with_heavy_job(is_heavy, || {
                    build_or_fail(shared, job, estimated_words);
                });
            }
        }
        WorkQueue::Bucketed(sched) => {
            let heavy_sem = compiler::global_heavy_semaphore();
            while let Some(d) = sched.pop(heavy_sem) {
                let (job, estimated_words, _) = d.item.job;
                let build = JobBuild {
                    guard: BuildGuard::new(shared, job),
                    estimated_words,
                };
                run_item(sched, heavy_sem, d, build);
            }
        }
    }
}

/// A precompile job, or a test's stand-in.
trait ItemBuild {
    type Prepared;
    /// A panic from here on counts it as failed and done.
    fn prepare(&mut self) -> Self::Prepared;
    /// The SPIR-V words of the largest stage building it compiles, none where it compiles none;
    /// 0 for any stage when not `sized`.
    fn compiled_words(&mut self, prepared: &Self::Prepared, sized: bool) -> Option<usize>;
    /// Whether its stages are warm now.
    fn build(self, prepared: Self::Prepared, heavy: bool) -> bool;
    /// Neither built nor counted: it is taken again.
    fn given_back(self);
}

struct JobBuild<'a> {
    guard: BuildGuard<'a>,
    estimated_words: usize,
}

impl ItemBuild for JobBuild<'_> {
    type Prepared = Result<Ready, Skip>;

    fn prepare(&mut self) -> Self::Prepared {
        prepare(&self.guard.shared.programs, self.guard.job)
    }

    fn compiled_words(&mut self, prepared: &Self::Prepared, sized: bool) -> Option<usize> {
        compiled_words(prepared, sized.then_some(&self.guard.shared.sizes))
    }

    fn build(self, prepared: Self::Prepared, heavy: bool) -> bool {
        compiler::with_heavy_job(heavy, || {
            build_prepared(self.guard, prepared, self.estimated_words)
        })
    }

    fn given_back(mut self) {
        self.guard.finished = true;
    }
}

/// Finishes once, a panic included, unless given back.
struct FinishGuard<'a, T: Copy> {
    sched: &'a Scheduler<T>,
    d: Dispatched<T>,
    warmed: bool,
    given_back: bool,
}

impl<T: Copy> Drop for FinishGuard<'_, T> {
    fn drop(&mut self) {
        if !self.given_back {
            let d = &self.d;
            self.sched
                .finish(d.locked_stages, d.charged_mb, d.heavy, self.warmed);
        }
    }
}

fn run_item<T: Copy>(
    sched: &Scheduler<T>,
    heavy_sem: &HeavySemaphore,
    d: Dispatched<T>,
    job: impl ItemBuild,
) {
    let mut finish = FinishGuard {
        sched,
        d,
        warmed: false,
        given_back: false,
    };
    let held = &mut finish;
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let mut job = job;
        let prepared = job.prepare();
        let heavy = match held.d.item.kind {
            Kind::Light => false,
            Kind::Heavy(_) => true,
            Kind::Unprobed => {
                // A fixed count charges nothing: only whether a stage is missing matters.
                let words = job.compiled_words(&prepared, heavy_sem.charges());
                let charge = words.map(|words| heavy_sem.charge(words));
                if !sched.settle(&mut held.d, charge, heavy_sem) {
                    job.given_back();
                    held.given_back = true;
                    return None;
                }
                charge.is_some()
            }
        };
        Some(job.build(prepared, heavy))
    }));
    if let Ok(Some(warmed)) = built {
        finish.warmed = warmed;
    }
}

fn build_or_fail(shared: &Shared, job: Job, estimated_words: usize) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        build(shared, job, estimated_words)
    }));
}

struct BuildGuard<'a> {
    shared: &'a Shared,
    job: Job,
    started_key: Option<[u8; 32]>,
    finished: bool,
}

impl Drop for BuildGuard<'_> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        tracing::error!(
            job = %describe(&self.shared.programs.uses, &self.shared.programs.origins, self.job),
            "the precompile's build of a pipeline panicked: counted as failed"
        );
        if let Some(key) = self.started_key {
            record(&job_record(END, &key, self.job));
            self.shared
                .built
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, false);
        }
        self.shared.counts.failed.fetch_add(1, Ordering::Relaxed);
        self.shared.counts.done.fetch_add(1, Ordering::Relaxed);
        self.shared.tick.1.notify_all();
    }
}

fn build(shared: &Shared, job: Job, estimated_words: usize) -> bool {
    let guard = BuildGuard::new(shared, job);
    build_prepared(guard, prepare(&shared.programs, job), estimated_words)
}

impl<'a> BuildGuard<'a> {
    /// Taken before the job is prepared: a panic from then on counts it as failed.
    fn new(shared: &'a Shared, job: Job) -> Self {
        Self {
            shared,
            job,
            started_key: None,
            finished: false,
        }
    }
}

fn build_prepared(
    mut guard: BuildGuard<'_>,
    prepared: Result<Ready, Skip>,
    estimated_words: usize,
) -> bool {
    let (shared, job) = (guard.shared, guard.job);
    let c = &shared.counts;
    let serial = shared.guard.serial.load(Ordering::Relaxed);
    let mut warmed = false;
    let tally = match prepared {
        Err(Skip::Refused) => &c.refused,
        Err(Skip::WrongGuess) => &c.wrong_guesses,
        Err(Skip::UnknownTargets) => &c.unknown_targets,
        Err(Skip::OtherStages) => &c.other_stages,
        Err(Skip::Unreplayable) => &c.unreplayable,
        Ok(ready) => match ready.key().inspect(|key| {
            shared.made.lock().unwrap_or_else(|e| e.into_inner()).insert(job.encode(), *key);
        }) {
            None => &c.refused,
            Some(key) if shared.guard.poisoned.contains(&key) => &c.poisoned,
            Some(key) if shared.guard.refused.iter().any(|r| r.key == key) => {
                let whose = shared.guard.refused.iter().find(|r| r.key == key).map(|r| r.whose);
                match whose {
                    Some(REFUSED_BY_TRANSLATION) => c.failed_translation.fetch_add(1, Ordering::Relaxed),
                    Some(REFUSED_BY_DRIVER) => c.failed_driver.fetch_add(1, Ordering::Relaxed),
                    _ => 0,
                };
                shared.built.lock().unwrap_or_else(|e| e.into_inner()).insert(key, false);
                &c.failed
            }
            Some(key) if !serial && !shared.keys.lock().unwrap_or_else(|e| e.into_inner()).insert(key) => {
                warmed = true;
                &c.same
            }
            Some(key) if !serial && shared.guard.queued.contains(&key) => {
                shared.guard.deferred.lock().unwrap_or_else(|e| e.into_inner()).push(job);
                shared.tick.1.notify_all();
                guard.finished = true;
                return false;
            }
            Some(key) => {
                let carried = shared.guard.completed.contains(&key);
                guard.started_key = Some(key);
                record(&job_record(START, &key, job));
                let start_unix_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis());
                super::backend::take_job_times();
                let started = Instant::now();
                let (built, refusal) = ready.build();
                let took = started.elapsed();
                let inside = super::backend::take_job_times();
                if built == Built::Failed {
                    let whose = match refusal.as_ref().map(|r| &r.why) {
                        Some(pipeline::Why::Translation(_)) => Some(&c.failed_translation),
                        Some(pipeline::Why::Driver(_)) => Some(&c.failed_driver),
                        _ => None,
                    };
                    if let Some(whose) = whose {
                        whose.fetch_add(1, Ordering::Relaxed);
                    }
                    let line = failed_line(&describe(&shared.programs.uses, &shared.programs.origins, job), &key, refusal.as_ref());
                    let whose = match refusal.as_ref().map(|r| &r.why) {
                        Some(pipeline::Why::Translation(_)) => Some(REFUSED_BY_TRANSLATION),
                        Some(pipeline::Why::Driver(_)) => Some(REFUSED_BY_DRIVER),
                        _ => None,
                    };
                    if let Some(whose) = whose {
                        let refused = Refused { key, whose, line: line.clone() };
                        record(&refused_record(&refused));
                        shared.refused_now.lock().unwrap_or_else(|e| e.into_inner()).push(refused);
                    }
                    shared.failures.lock().unwrap_or_else(|e| e.into_inner()).push(line);
                }
                warmed = matches!(built, Built::Cached | Built::Compiled);
                let end_op = end_record_op(warmed, shared.checkpoint_completed);
                record(&job_record(end_op, &key, job));
                record_job(&job_line(
                    start_unix_ms,
                    took,
                    inside,
                    match built {
                        Built::Cached => "cached",
                        Built::Compiled => "compiled",
                        Built::Failed => "failed",
                    },
                    if matches!(ready, Ready::Compute(..)) { "compute" } else { "graphics" },
                    &key,
                    &describe(&shared.programs.uses, &shared.programs.origins, job),
                ));
                guard.started_key = None;
                c.live_builds.fetch_add(1, Ordering::Relaxed);
                if matches!(built, Built::Compiled) {
                    let kind = if matches!(ready, Ready::Compute(..)) {
                        BuildKind::Compute
                    } else {
                        BuildKind::Graphics
                    };
                    shared
                        .slowest
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .record(SlowBuild {
                            duration: took,
                            kind,
                            key,
                            spirv_words: estimated_words,
                            shape: None,
                            job,
                        });
                }
                shared
                    .built
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, warmed);
                account(c, carried, &built)
            }
        },
    };
    tally.fetch_add(1, Ordering::Relaxed);
    c.done.fetch_add(1, Ordering::Relaxed);
    shared.tick.1.notify_all();
    guard.finished = true;
    warmed
}

fn account<'c>(c: &'c Counts, carried: bool, built: &Built) -> &'c AtomicUsize {
    if carried {
        c.carried.fetch_add(1, Ordering::Relaxed);
        match built {
            Built::Cached => {
                c.carried_cached.fetch_add(1, Ordering::Relaxed);
            }
            Built::Compiled => {
                c.carried_rebuilt.fetch_add(1, Ordering::Relaxed);
            }
            Built::Failed => {}
        }
    }
    match built {
        Built::Cached => &c.cached,
        Built::Compiled => &c.compiled,
        Built::Failed => &c.failed,
    }
}

fn describe(uses: &[Use], origins: &HashMap<[u8; 32], (u8, Vec<u8>)>, job: Job) -> String {
    match job {
        Job::Graphics(k) => format!("graphics pipeline {k} of shaders.rpf"),
        Job::ComputeGuess(k, g) => format!(
            "compute pipeline {k} of shaders.rpf, root flags guessed {:#x}",
            GUESSED_ROOTS.get(usize::from(g)).copied().unwrap_or(0)
        ),
        Job::Compute(k, false) => format!("compute pipeline {k} of shaders.rpf"),
        Job::Compute(k, true) => format!("compute pipeline {k} of shaders.rpf, counted dispatch"),
        Job::Use(i) => {
            let made = match uses.get(i).and_then(|u| u.origin).and_then(|o| origins.get(&o)) {
                Some((first_use::STREAM, _)) => "a stream pipeline",
                Some((first_use::DERIVED, _)) => "a derived pipeline",
                Some((first_use::PLAIN_GRAPHICS, _)) => "a plain graphics pipeline",
                Some((first_use::PLAIN_COMPUTE, _)) => "a plain compute pipeline",
                _ => "a pipeline of shaders.rpf",
            };
            let file = if uses.get(i).is_some_and(|u| u.targets.quad_mask) { "first-use-masked.bin" } else { "first-use.bin" };
            format!("first use {i} of the journal, in {file}, {made}")
        }
    }
}

fn plan_jobs(
    uses: &[Use],
    by_source: &HashMap<[u8; 32], Job>,
    origins: &HashMap<[u8; 32], (u8, Vec<u8>)>,
    first_uses_only: bool,
) -> (Vec<Job>, Vec<Option<Job>>, usize) {
    let mut jobs = Vec::with_capacity(by_source.len() + uses.len());
    let mut queued: HashSet<(u8, usize)> = HashSet::new();
    let mut push = |job: Job, jobs: &mut Vec<Job>| {
        let id = match job {
            Job::Graphics(k) => (0, k),
            Job::Compute(k, counted) => (1 + u8::from(counted), k),
            Job::Use(i) => (3, i),
            Job::ComputeGuess(k, g) => (4 + g, k),
        };
        if queued.insert(id) {
            jobs.push(job);
        }
    };
    let mut use_jobs = Vec::with_capacity(uses.len());
    for (i, u) in uses.iter().enumerate() {
        let known = u.origin.is_some_and(|o| by_source.contains_key(&o) || origins.contains_key(&o));
        let job = known.then(|| match (u.origin.and_then(|o| by_source.get(&o).copied()), u.kind) {
            (Some(Job::Compute(k, _)), first_use::COMPUTE) => Job::Compute(k, false),
            (Some(Job::Compute(k, _)), first_use::COUNTED) => Job::Compute(k, true),
            _ => Job::Use(i),
        });
        if let Some(job) = job {
            push(job, &mut jobs);
        }
        use_jobs.push(job);
    }
    let ordered_by_first_use = jobs.len();
    let mut rest: Vec<Job> = if first_uses_only { Vec::new() } else { by_source.values().copied().collect() };
    rest.sort_by_key(|j| match *j {
        Job::Compute(k, _) => (0, k),
        Job::Graphics(k) => (1, k),
        Job::Use(i) => (2, i),
        Job::ComputeGuess(k, _) => (3, k),
    });
    for job in rest {
        push(job, &mut jobs);
    }
    (jobs, use_jobs, ordered_by_first_use)
}

/// A job's largest missing stage in real SPIR-V words, and whether any missing stage is heavy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JobSize {
    words: usize,
    heavy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Sizing {
    /// None where nothing of it compiles, or the build skips it.
    Size(Option<JobSize>),
    /// Never scheduled: counted failed.
    Failed(String),
}

/// What the sizing pass looks at, or a test's stand-in.
trait SizeSource: Sync {
    type Ready;
    /// Its pipeline key; None where the build skips it or makes nothing to size.
    fn prepare(&self, job: Job) -> Option<([u8; 32], BuildKind, Self::Ready)>;
    fn objects(&self, ready: &Self::Ready, visit: &mut pipeline::EachObject<'_>);
    fn stored(&self, key: &[u8; 32]) -> bool;
}

struct PrecompileSizes<'a> {
    programs: &'a Programs,
    guard: &'a Guard,
    vk: &'a super::backend::VkBackend,
}

impl SizeSource for PrecompileSizes<'_> {
    type Ready = Ready;

    fn prepare(&self, job: Job) -> Option<([u8; 32], BuildKind, Ready)> {
        let ready = prepare(self.programs, job).ok()?;
        let key = ready.key()?;
        let skipped = self.guard.poisoned.contains(&key) || self.guard.refused.iter().any(|r| r.key == key);
        let kind = if matches!(ready, Ready::Compute(..)) { BuildKind::Compute } else { BuildKind::Graphics };
        (!skipped).then_some((key, kind, ready))
    }

    fn objects(&self, ready: &Ready, visit: &mut pipeline::EachObject<'_>) {
        ready.objects(self.vk, visit);
    }

    fn stored(&self, key: &[u8; 32]) -> bool {
        self.vk.object_is_stored(key)
    }
}

enum Slot {
    /// From the saved state, not yet asked for by any job of this launch.
    Saved(Option<StageSize>),
    Sizing,
    Sized(Option<StageSize>),
    Panicked,
}

enum Look {
    Stages(Vec<[u8; 32]>),
    /// The step died with it among those compiling: it is sized alone after the rest.
    Alone,
    Failed(String),
}

struct SizingPass<'a, S> {
    source: &'a S,
    record: &'a (dyn Fn(&[u8]) + Sync),
    slots: Mutex<HashMap<[u8; 32], Slot>>,
    /// Compute, then graphics: stages translated and the time their translations took.
    translated: [AtomicUsize; 2],
    took_ns: [std::sync::atomic::AtomicU64; 2],
    saved_used: AtomicUsize,
}

fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown".into())
}

impl<S: SizeSource> SizingPass<'_, S> {
    /// Each missing stage is translated by the first job to reach it, between that job's SIZING
    /// and SIZED records.
    fn look(&self, job: Job, alone: &HashSet<[u8; 32]>, may_defer: bool) -> Look {
        let mut stages = Vec::new();
        let mut sizing = None;
        let walked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some((key, kind, ready)) = self.source.prepare(job) else {
                return true;
            };
            if may_defer && alone.contains(&key) {
                return false;
            }
            let mut looked = HashSet::new();
            self.source.objects(&ready, &mut |stage, size| {
                if !looked.insert(stage) || self.source.stored(&stage) {
                    return;
                }
                stages.push(stage);
                let claimed = {
                    let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
                    match slots.entry(stage) {
                        std::collections::hash_map::Entry::Vacant(v) => {
                            v.insert(Slot::Sizing);
                            true
                        }
                        std::collections::hash_map::Entry::Occupied(mut o) => {
                            if let Slot::Saved(size) = *o.get() {
                                o.insert(Slot::Sized(size));
                                self.saved_used.fetch_add(1, Ordering::Relaxed);
                            }
                            false
                        }
                    }
                };
                if !claimed {
                    return;
                }
                if sizing.is_none() {
                    (self.record)(&job_record(SIZING, &key, job));
                    sizing = Some(key);
                }
                let took = Instant::now();
                let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(size));
                let k = usize::from(kind == BuildKind::Graphics);
                self.took_ns[k].fetch_add(took.elapsed().as_nanos() as u64, Ordering::Relaxed);
                self.translated[k].fetch_add(1, Ordering::Relaxed);
                let found = match found {
                    Ok(found) => {
                        (self.record)(&words_record(&stage, found));
                        Slot::Sized(found)
                    }
                    Err(_) => Slot::Panicked,
                };
                self.slots.lock().unwrap_or_else(|e| e.into_inner()).insert(stage, found);
            });
            true
        }));
        if let Some(key) = sizing {
            (self.record)(&job_record(SIZED, &key, job));
        }
        match walked {
            Ok(true) => Look::Stages(stages),
            Ok(false) => Look::Alone,
            Err(panic) => Look::Failed(format!("its sizing panicked: {}", panic_text(&*panic))),
        }
    }
}

/// Compute, then graphics stages translated, and stages whose size the saved state gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SizingCounts {
    translated: [usize; 2],
    saved: usize,
}

fn job_size(stages: &[[u8; 32]], slots: &HashMap<[u8; 32], Slot>) -> Sizing {
    let mut size: Option<JobSize> = None;
    for stage in stages {
        match slots.get(stage) {
            Some(Slot::Sized(Some(s))) => {
                let heavy = s.weight() == JobWeight::Heavy;
                size = Some(size.map_or(JobSize { words: s.words, heavy }, |j| JobSize {
                    words: j.words.max(s.words),
                    heavy: j.heavy || heavy,
                }));
            }
            Some(Slot::Sized(None)) => {}
            Some(Slot::Panicked) => {
                return Sizing::Failed(format!("the translation of stage {} panicked while sizing", hex(stage)));
            }
            Some(Slot::Saved(_) | Slot::Sizing) | None => {
                return Sizing::Failed(format!("stage {} was left unsized", hex(stage)));
            }
        }
    }
    Sizing::Size(size)
}

/// Translates every distinct missing stage of `jobs` once, on `workers` threads, keeping only
/// its size; `known` are not translated again. Jobs in `alone` are sized one at a time after the
/// rest, as they are built.
fn size_jobs<S: SizeSource>(
    source: &S,
    jobs: &[Job],
    known: Sizes,
    alone: &HashSet<[u8; 32]>,
    workers: usize,
    record: &(dyn Fn(&[u8]) + Sync),
    note: &mut dyn FnMut(&str),
) -> (Sizes, Vec<Sizing>, SizingCounts) {
    let started = Instant::now();
    let pass = SizingPass {
        source,
        record,
        slots: Mutex::new(known.into_iter().map(|(k, s)| (k, Slot::Saved(s))).collect()),
        translated: Default::default(),
        took_ns: Default::default(),
        saved_used: AtomicUsize::new(0),
    };
    let mut looks: Vec<Option<Look>> = std::iter::repeat_with(|| None).take(jobs.len()).collect();
    let threads = workers.clamp(1, jobs.len().max(1));
    let next = AtomicUsize::new(0);
    let (sent, results) = std::sync::mpsc::channel();
    let progress = |done: usize, pass: &SizingPass<'_, S>| {
        format!(
            "sizing: {done}/{} jobs looked at, {} stages translated, {:.0}s",
            jobs.len(),
            pass.translated.iter().map(|n| n.load(Ordering::Relaxed)).sum::<usize>(),
            started.elapsed().as_secs_f64()
        )
    };
    std::thread::scope(|s| {
        for _ in 0..threads {
            let (sent, pass, next) = (sent.clone(), &pass, &next);
            s.spawn(move || {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&job) = jobs.get(at) else {
                        break;
                    };
                    if sent.send((at, pass.look(job, alone, true))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sent);
        let (mut done, mut shown) = (0, Instant::now());
        loop {
            match results.recv_timeout(Duration::from_millis(500)) {
                Ok((at, look)) => {
                    looks[at] = Some(look);
                    done += 1;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if shown.elapsed() >= Duration::from_secs(5) {
                note(&progress(done, &pass));
                shown = Instant::now();
            }
        }
    });
    for (look, &job) in looks.iter_mut().zip(jobs) {
        if matches!(look, Some(Look::Alone)) {
            *look = Some(pass.look(job, alone, false));
        }
    }
    let slots = pass.slots.into_inner().unwrap_or_else(|e| e.into_inner());
    let sized: Vec<Sizing> = looks
        .into_iter()
        .map(|look| match look {
            Some(Look::Stages(stages)) => job_size(&stages, &slots),
            Some(Look::Failed(why)) => Sizing::Failed(why),
            Some(Look::Alone) | None => Sizing::Failed("it was not looked at".into()),
        })
        .collect();
    let heavy = sized.iter().filter(|s| matches!(s, Sizing::Size(Some(JobSize { heavy: true, .. })))).count();
    let reused = pass.saved_used.load(Ordering::Relaxed);
    let kind = |k: usize| {
        let secs = pass.took_ns[k].load(Ordering::Relaxed) as f64 / 1e9;
        format!("{} stages {secs:.1} s", pass.translated[k].load(Ordering::Relaxed))
    };
    note(&format!(
        "sizing: compute {}, graphics {} (translation time summed over {threads} threads), {reused} stages from the saved state; {} jobs, {heavy} heavy, {:.1} s",
        kind(0),
        kind(1),
        jobs.len(),
        started.elapsed().as_secs_f64(),
    ));
    let sizes = slots
        .into_iter()
        .filter_map(|(k, slot)| match slot {
            Slot::Sized(size) | Slot::Saved(size) => Some((k, size)),
            Slot::Sizing | Slot::Panicked => None,
        })
        .collect();
    let counts = SizingCounts {
        translated: [0, 1].map(|k| pass.translated[k].load(Ordering::Relaxed)),
        saved: reused,
    };
    (sizes, sized, counts)
}

/// Where real words are known, they alone give a job's weight, bucket and whether it is looked at
/// as heavy; its stage locks stay the estimate's.
fn sized_meta(size: Option<JobSize>, stages: [Option<StageKey>; 2], buckets: PrecompileBuckets, bytes_per_word: u64) -> (JobMeta, Kind) {
    let words = size.map_or(0, |s| s.words);
    let kind = if size.is_some_and(|s| s.heavy) { Kind::Unprobed } else { Kind::Light };
    let meta = JobMeta {
        weight: words,
        bucket: buckets.bucket_for_words(words, bytes_per_word),
        stages,
    };
    (meta, kind)
}

/// Only where heavy compiles are charged by size are jobs sized before they are scheduled.
fn sizes_up_front(heavy_permits: compiler::HeavyAdmission, buckets: Option<PrecompileBuckets>) -> bool {
    buckets.is_some() && matches!(heavy_permits, compiler::HeavyAdmission::ByRss { .. })
}

const WORKER_BYTES: u64 = 512 << 20;
const SLOWEST: usize = 50;

fn status_bytes(status: &str, field: &str) -> Option<u64> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(field) {
            let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kib << 10);
        }
    }
    None
}

fn parse_vm_rss_bytes(status: &str) -> Option<u64> {
    status_bytes(status, "VmRSS:")
}

fn process_rss_bytes() -> Option<u64> {
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| parse_vm_rss_bytes(&s))
    }
}

fn workers(memory: Option<u64>) -> usize {
    let threads = super::compiler::host_threads();
    memory.map_or(threads, |bytes| threads.min((bytes / WORKER_BYTES) as usize).max(1))
}

pub fn run(
    game: &Path,
    stamp: &str,
    died: Option<&Died>,
    memory: Option<u64>,
    first_uses_only: bool,
    mut note: impl FnMut(&str),
    mut progress: impl FnMut(&Progress),
) -> Result<Report, String> {
    let t0 = Instant::now();
    let stamp = *blake3::hash(stamp.as_bytes()).as_bytes();
    if first_uses_only && died.is_none() && first_use::unchanged_since_last_precompile(&stamp) {
        return Ok(Report {
            first_uses_unchanged: true,
            wall: t0.elapsed(),
            ..Report::default()
        });
    }
    let initial_workers = workers(memory);
    super::compiler::full_width();
    super::compiler::set_pool_workers(initial_workers);
    super::backend::get().ok_or("no Vulkan device")?;
    // The heavy builds' share of the budget is the driver's: asked once the device is made.
    let policy = super::backend::compile_policy();
    super::compiler::set_heavy_permits(
        super::compiler::precompile_heavy_permits(memory, policy, initial_workers),
        process_rss_bytes,
    );
    if crate::host_rt::probe() {
        note("ray tracing: the host's acceleration structures, every walk a ray query");
    }
    let db = Shipped::open(game)?;
    let read = t0.elapsed();
    let (graphics, compute) = sources(&db);
    let roots = first_use::roots();
    let (mut uses, unread, use_snapshot) = first_use::uses();
    let support = crate::vk::image::format_support();
    let mut retargeted = 0;
    for u in &mut uses {
        let targets = first_use::host_targets(u.targets, support);
        retargeted += usize::from(targets != u.targets);
        u.targets = targets;
    }
    let origins = first_use::origins();

    let mut report = Report {
        graphics_entries: db.graphics_count(),
        compute_entries: db.compute_count(),
        read,
        ..Report::default()
    };
    let keep_completed = policy.precompile_rss_limit.is_some();
    let mut notes = Vec::new();
    let opened = open_guard(
        &stamp,
        died,
        keep_completed,
        &|job| describe(&uses, &origins, job),
        &mut notes,
    );
    for n in &notes {
        note(n);
    }
    if unread != 0 {
        note(&format!("{unread} records of first-use.bin and first-use-masked.bin name more colour targets than a pipeline has: left out"));
    }
    if retargeted != 0 {
        note(&format!("{retargeted} first uses were recorded with D16_UNORM_S8_UINT targets, which this host binds as D32_SFLOAT_S8_UINT: built for that"));
    }
    let (mut guard, poisoned) = match opened? {
        Opened::Run(guard, poisoned) => (*guard, poisoned),
        Opened::Finished(poisoned) => {
            report.poisoned = poisoned;
            report.wall = t0.elapsed();
            if !first_uses_only {
                keep_complete(&stamp, &mut note);
            }
            return Ok(report);
        }
    };

    let mut by_source: HashMap<[u8; 32], Job> = HashMap::new();
    let (mut guesses, mut guessed) = (Vec::new(), HashSet::new());
    for (k, s) in compute.iter().enumerate() {
        if let Ok(s) = s {
            if roots.contains_key(s) {
                by_source.entry(*s).or_insert(Job::Compute(k, false));
            } else {
                report.unknown_roots += 1;
                if guessed.insert(*s) {
                    guesses.extend((0..GUESSED_ROOTS.len() as u8).map(|g| Job::ComputeGuess(k, g)));
                }
            }
        }
    }
    for (k, s) in graphics.iter().enumerate() {
        if let Ok(s) = s {
            by_source.entry(*s).or_insert(Job::Graphics(k));
        }
    }
    report.distinct_entries = by_source.len();

    let (mut jobs, use_jobs, ordered_by_first_use) = plan_jobs(&uses, &by_source, &origins, first_uses_only);
    if !first_uses_only {
        jobs.extend(guesses);
    }
    report.ordered_by_first_use = ordered_by_first_use;

    let pool_workers = super::compiler::workers().max(1);
    let heavy_permits = super::compiler::precompile_heavy_permits(memory, policy, pool_workers);
    super::compiler::set_heavy_permits(heavy_permits, process_rss_bytes);
    note(&format!("heavy compiles: {heavy_permits}"));
    let programs = Programs { db, roots, by_source, uses, origins };
    let total = jobs.len();
    let classified: Vec<(u8, Job, JobComplexity)> = jobs
        .into_iter()
        .enumerate()
        .map(|(idx, job)| {
            let tier = u8::from(idx >= ordered_by_first_use);
            let complexity = classify_job(&programs.db, &programs.by_source, &programs.uses, &programs.origins, job);
            (tier, job, complexity)
        })
        .collect();
    let mut sizes = Sizes::new();
    let mut failed_sizing = Vec::new();
    let (queue, heavy_jobs) = match policy.precompile_buckets {
        Some(buckets) if sizes_up_front(heavy_permits, policy.precompile_buckets) => {
            let vk = super::backend::get().ok_or("no Vulkan device")?;
            let known = std::mem::take(&mut guard.words);
            let source = PrecompileSizes { programs: &programs, guard: &guard, vk };
            let all: Vec<Job> = classified.iter().map(|&(_, job, _)| job).collect();
            let (found, sized, _) = size_jobs(&source, &all, known, &guard.queued, pool_workers, &record, &mut note);
            sizes = found;
            let mut by_job = HashMap::with_capacity(all.len());
            let mut items = Vec::with_capacity(all.len());
            for ((tier, job, cx), sized) in classified.into_iter().zip(sized) {
                match sized {
                    Sizing::Size(size) => {
                        by_job.insert(job, size);
                        let heavy = size.is_some_and(|s| s.heavy);
                        items.push((tier, (job, cx.estimated_spirv_words, heavy)));
                    }
                    Sizing::Failed(why) => failed_sizing.push((job, why)),
                }
            }
            let heavy_jobs = items.iter().filter(|(_, (_, _, heavy))| *heavy).count();
            let mem_budget_mb = buckets.budget_mb(memory, pool_workers);
            let sched_ctx = ScheduleCtx {
                db: &programs.db,
                by_source: &programs.by_source,
                uses: &programs.uses,
                origins: &programs.origins,
                buckets,
            };
            let per_word = policy.precompile_heavy_bytes_per_word;
            let described = |job: Job| {
                let stages = job_schedule_info(&sched_ctx, job).stages;
                sized_meta(by_job.get(&job).copied().flatten(), stages, buckets, per_word)
            };
            let queue = WorkQueue::Bucketed(Box::new(Scheduler::new(
                &items,
                buckets.bucket_mb,
                mem_budget_mb,
                |(job, _, _)| described(job).0,
                |(job, _, _)| described(job).1,
            )));
            (queue, heavy_jobs)
        }
        Some(buckets) => {
            let heavy_jobs = classified
                .iter()
                .filter(|(_, _, cx)| cx.weight == JobWeight::Heavy)
                .count();
            let mem_budget_mb = buckets.budget_mb(memory, pool_workers);
            let sched_ctx = ScheduleCtx {
                db: &programs.db,
                by_source: &programs.by_source,
                uses: &programs.uses,
                origins: &programs.origins,
                buckets,
            };
            let bucketed_items: Vec<(u8, (Job, usize, bool))> = classified
                .into_iter()
                .map(|(tier, job, cx)| {
                    (
                        tier,
                        (job, cx.estimated_spirv_words, cx.weight == JobWeight::Heavy),
                    )
                })
                .collect();
            let queue = WorkQueue::Bucketed(Box::new(Scheduler::new(
                &bucketed_items,
                buckets.bucket_mb,
                mem_budget_mb,
                |(job, _, _)| job_schedule_info(&sched_ctx, job),
                |(_, _, heavy)| if heavy { Kind::Unprobed } else { Kind::Light },
            )));
            (queue, heavy_jobs)
        }
        None => {
            let heavy_jobs = classified
                .iter()
                .filter(|(_, _, cx)| cx.weight == JobWeight::Heavy)
                .count();
            let std_items: Vec<((Job, usize), u8, JobComplexity)> = classified
                .into_iter()
                .map(|(tier, job, cx)| ((job, cx.estimated_spirv_words), tier, cx))
                .collect();
            (WorkQueue::Standard(Box::new(PrecompileQueue::new(std_items))), heavy_jobs)
        }
    };
    let shared = Arc::new(Shared {
        programs,
        sizes,
        queue,
        checkpoint_completed: keep_completed,
        heavy_jobs,
        heavy_permits,
        keys: Mutex::new(HashSet::new()),
        made: Mutex::new(HashMap::new()),
        built: Mutex::new(HashMap::new()),
        slowest: Mutex::new(SlowestTracker::new(SLOWEST)),
        counts: Counts::default(),
        guard,
        tick: (Mutex::new(()), Condvar::new()),
        failures: Mutex::new(Vec::new()),
        refused_now: Mutex::new(Vec::new()),
    });
    for (job, why) in failed_sizing {
        let what = describe(&shared.programs.uses, &shared.programs.origins, job);
        tracing::error!(job = %what, "{why}: counted as failed");
        shared.failures.lock().unwrap_or_else(|e| e.into_inner()).push(format!("failed ({what}): sizing: {why}"));
        shared.counts.failed.fetch_add(1, Ordering::Relaxed);
        shared.counts.done.fetch_add(1, Ordering::Relaxed);
    }
    let snapshot = |shared: &Shared| {
        let c = &shared.counts;
        Progress {
            done: c.done.load(Ordering::Relaxed),
            total,
            cached: c.cached.load(Ordering::Relaxed),
            compiled: c.compiled.load(Ordering::Relaxed),
            failed: c.failed.load(Ordering::Relaxed),
            elapsed: t0.elapsed(),
        }
    };
    let deferred = |shared: &Shared| shared.guard.deferred.lock().unwrap_or_else(|e| e.into_inner()).len();
    let rss_limit_bytes = memory.and_then(|bytes| policy.precompile_rss_checkpoint(bytes));
    for _ in 0..pool_workers {
        let shared = Arc::clone(&shared);
        super::compiler::submit(move || run_worker(&shared));
    }
    let mut checkpointed = false;
    loop {
        for line in take_failures(&shared) {
            note(&line);
        }
        let p = snapshot(&shared);
        progress(&p);
        if p.done + deferred(&shared) >= total {
            break;
        }
        if checkpointed {
            if shared.queue.in_flight() == 0 {
                break;
            }
        } else if let Some(limit) = rss_limit_bytes
            && shared.counts.live_builds.load(Ordering::Relaxed) > 0
            && shared.queue.has_pending()
            && let Some(rss) = process_rss_bytes()
            && rss >= limit
        {
            checkpointed = true;
            shared.queue.stop();
            let active = shared.queue.in_flight();
            note(&format!(
                "memory checkpoint reached ({} MiB RSS); draining {active} in-flight pipelines before restart",
                rss >> 20
            ));
            if active == 0 {
                break;
            }
        }
        let guard = shared.tick.0.lock().unwrap_or_else(|e| e.into_inner());
        let _ = shared.tick.1.wait_timeout(guard, Duration::from_millis(250));
    }
    super::compiler::drain_pool();
    for line in take_failures(&shared) {
        note(&line);
    }
    if checkpointed && shared.counts.done.load(Ordering::Relaxed) + deferred(&shared) < total {
        flush_state();
        report.object_store = super::backend::object_store_stats();
        let p = snapshot(&shared);
        progress(&p);
        let c = &shared.counts;
        report.checkpoint = true;
        report.done = p.done;
        report.total = total;
        report.cached = c.cached.load(Ordering::Relaxed);
        report.compiled = c.compiled.load(Ordering::Relaxed);
        report.failed = c.failed.load(Ordering::Relaxed);
        report.wall = t0.elapsed();
        return Ok(report);
    }
    let mut wait = |shared: &Shared, until: &dyn Fn(&Progress) -> bool| {
        loop {
            for line in take_failures(shared) {
                note(&line);
            }
            let p = snapshot(shared);
            progress(&p);
            if until(&p) {
                break;
            }
            let guard = shared.tick.0.lock().unwrap_or_else(|e| e.into_inner());
            let _ = shared.tick.1.wait_timeout(guard, Duration::from_millis(250));
        }
        super::compiler::drain_pool();
        for line in take_failures(shared) {
            note(&line);
        }
    };
    let alone = std::mem::take(&mut *shared.guard.deferred.lock().unwrap_or_else(|e| e.into_inner()));
    shared.guard.serial.store(true, Ordering::Relaxed);
    for job in alone {
        let one = Arc::clone(&shared);
        let before = shared.counts.done.load(Ordering::Relaxed);
        let estimated_words =
            classify_job(&shared.programs.db, &shared.programs.by_source, &shared.programs.uses, &shared.programs.origins, job)
                .estimated_spirv_words;
        super::compiler::submit(move || build_or_fail(&one, job, estimated_words));
        wait(&shared, &|p| p.done > before);
    }
    record(&[FINISHED]);
    report.object_store = super::backend::object_store_stats();

    let c = &shared.counts;
    report.cached = c.cached.load(Ordering::Relaxed);
    report.compiled = c.compiled.load(Ordering::Relaxed);
    report.failed = c.failed.load(Ordering::Relaxed);
    report.failed_translation = c.failed_translation.load(Ordering::Relaxed);
    report.failed_driver = c.failed_driver.load(Ordering::Relaxed);
    report.carried = c.carried.load(Ordering::Relaxed);
    report.carried_cached = c.carried_cached.load(Ordering::Relaxed);
    report.carried_rebuilt = c.carried_rebuilt.load(Ordering::Relaxed);
    report.refused = c.refused.load(Ordering::Relaxed);
    report.wrong_guesses = c.wrong_guesses.load(Ordering::Relaxed);
    report.unknown_targets = c.unknown_targets.load(Ordering::Relaxed);
    report.other_stages = c.other_stages.load(Ordering::Relaxed);
    report.same_pipeline = c.same.load(Ordering::Relaxed);
    report.skipped_poisoned = c.poisoned.load(Ordering::Relaxed);
    report.pipelines = report.cached + report.compiled + report.failed;
    let made = shared.made.lock().unwrap_or_else(|e| e.into_inner());
    let built = shared.built.lock().unwrap_or_else(|e| e.into_inner());
    let mut listed = HashSet::new();
    let mut kept = Vec::new();
    let mut covered_keys = Vec::new();
    for (u, job) in shared.programs.uses.iter().zip(&use_jobs) {
        let Some(key) = job.and_then(|job| made.get(&job.encode()).copied()) else {
            report.first_uses_dropped += 1;
            continue;
        };
        if !listed.insert(key) {
            report.first_uses_folded += 1;
            continue;
        }
        if key != u.key {
            report.first_uses_rekeyed += 1;
        }
        let covered = built.get(&key) == Some(&true) && !shared.guard.poisoned.contains(&key);
        let slot = &mut report.first_uses_by_kind[usize::from(u.kind.min(2))];
        slot.0 += 1;
        if covered {
            slot.1 += 1;
            report.first_uses_covered += 1;
            covered_keys.push(key);
        }
        kept.push(Use { key, ..*u });
    }
    report.first_uses = kept.len();
    match first_use::rewrite_uses(&kept, &use_snapshot, Some(&stamp)) {
        Ok(true) => {}
        Ok(false) => note(
            "the first-use journal changed while precompiling; its rekey was skipped and will be done on a later run",
        ),
        Err(why) => {
            note(&format!(
                "the first-use journal could not be rewritten with the current keys: {why}"
            ));
        }
    }
    match first_use::new_since_last_precompile(&covered_keys) {
        Ok(new) => report.first_uses_new = new,
        Err(why) => note(&format!("the list of the first uses this precompile built was not kept: {why}")),
    }
    let mut slowest_builds = std::mem::replace(
        &mut *shared.slowest.lock().unwrap_or_else(|e| e.into_inner()),
        SlowestTracker::new(0),
    )
    .into_sorted_desc();
    for entry in &mut slowest_builds {
        entry.shape = exact_spirv_shape(&shared.programs, entry.job);
    }
    let summary = format_slowest_summary(
        &slowest_builds,
        shared.heavy_jobs,
        shared.heavy_permits,
    );
    tracing::info!("{summary}");
    note(&summary);
    report.slowest = slowest_builds
        .into_iter()
        .map(|entry| (entry.duration, describe(&shared.programs.uses, &shared.programs.origins, entry.job)))
        .collect();
    write_poisoned(&poisoned);
    write_refused(&shared.guard.refused, &shared.refused_now.lock().unwrap_or_else(|e| e.into_inner()));
    report.poisoned = poisoned;
    report.wall = t0.elapsed();
    if !first_uses_only {
        keep_complete(&stamp, &mut note);
    }
    Ok(report)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alone {
    pub index: usize,
    pub counted: bool,
    pub guess: Option<u8>,
}

impl std::str::FromStr for Alone {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let wrong = || format!("{s}: expected compute:INDEX, compute:INDEX:counted or compute:INDEX:guess=0..{}", GUESSED_ROOTS.len() - 1);
        let mut parts = s.split(':');
        if parts.next() != Some("compute") {
            return Err(wrong());
        }
        let index = parts.next().and_then(|i| i.parse().ok()).ok_or_else(wrong)?;
        let mut alone = Alone { index, counted: false, guess: None };
        match parts.next() {
            None => {}
            Some("counted") => alone.counted = true,
            Some(g) => {
                let g: u8 = g.strip_prefix("guess=").and_then(|g| g.parse().ok()).ok_or_else(wrong)?;
                if usize::from(g) >= GUESSED_ROOTS.len() {
                    return Err(wrong());
                }
                alone.guess = Some(g);
            }
        }
        if parts.next().is_some() {
            return Err(wrong());
        }
        Ok(alone)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Resident {
    now: u64,
    peak: u64,
}

fn parse_resident(status: &str) -> Option<Resident> {
    Some(Resident {
        now: status_bytes(status, "VmRSS:")?,
        peak: status_bytes(status, "VmHWM:")?,
    })
}

fn resident_since_last() -> Option<Resident> {
    let r = std::fs::read_to_string("/proc/self/status").ok().and_then(|s| parse_resident(&s));
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    r
}

fn resident_line(point: &str, r: Option<Resident>) -> String {
    match r {
        Some(r) => format!("alone: {point}: rss {} MiB, peak since the line before {} MiB", r.now >> 20, r.peak >> 20),
        None => format!("alone: {point}: /proc/self/status gives no VmRSS or VmHWM"),
    }
}

pub fn alone(game: &Path, which: Alone, spirv: Option<&Path>, mut note: impl FnMut(&str)) -> Result<(), String> {
    super::compiler::set_pool_workers(1);
    super::backend::get().ok_or("no Vulkan device")?;
    if crate::host_rt::probe() {
        note("ray tracing: the host's acceleration structures, every walk a ray query");
    }
    let db = Shipped::open(game)?;
    if which.index >= db.compute_count() {
        return Err(format!("shaders.rpf has {} compute pipelines, no {}", db.compute_count(), which.index));
    }
    let e = db.compute(which.index)?;
    let flags = match which.guess {
        Some(g) => GUESSED_ROOTS.get(usize::from(g)).copied(),
        None => match first_use::roots().get(&e.source()) {
            Some(flags) => *flags,
            None => {
                return Err(format!(
                    "compute pipeline {} of shaders.rpf has no root signature in native-roots.bin: a precompile builds it with guessed flags, compute:{}:guess=0..{} asks for one of them",
                    which.index,
                    which.index,
                    GUESSED_ROOTS.len() - 1
                ));
            }
        },
    };
    let cs = pengvin_shader::fspx_compute_slices(e.packet, e.hash, e.code, e.meta, flags)
        .map_err(|why| format!("compute pipeline {} of shaders.rpf is refused before translation: {why}", which.index))?;
    let job = match which.guess {
        Some(g) => Job::ComputeGuess(which.index, g),
        None => Job::Compute(which.index, which.counted),
    };
    note(&format!(
        "alone: {}, root flags {}",
        describe(&[], &HashMap::new(), job),
        flags.map_or("none".to_string(), |f| format!("{f:#x}"))
    ));
    note(&resident_line("opened the device and shaders.rpf", resident_since_last()));
    let started = Instant::now();
    let mut stage = started;
    let mut kept = Ok(());
    let (built, _) = pipeline::build_shipped_compute_seen(&cs, which.counted, &mut |step| {
        let point = match step {
            pipeline::ComputeStep::Translating => "before translation".to_string(),
            pipeline::ComputeStep::Translated(words) => {
                if let Some(path) = spirv {
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    kept = std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()));
                }
                format!("after translation, {} SPIR-V words in {:.1}s", words.len(), stage.elapsed().as_secs_f64())
            }
            pipeline::ComputeStep::Untranslated(why) => {
                format!("after translation, which made no SPIR-V in {:.1}s ({why})", stage.elapsed().as_secs_f64())
            }
            pipeline::ComputeStep::Created(Ok(())) => format!("after pipeline creation, {:.1}s", stage.elapsed().as_secs_f64()),
            pipeline::ComputeStep::Created(Err(why)) => {
                format!("after pipeline creation, refused in {:.1}s ({why})", stage.elapsed().as_secs_f64())
            }
        };
        note(&resident_line(&point, resident_since_last()));
        stage = Instant::now();
    });
    note(&format!(
        "alone: {} in {:.1}s",
        match built {
            Built::Compiled => "compiled",
            Built::Cached => "served by the driver's cache from a module identifier: nothing was translated or compiled",
            Built::Failed => "failed",
        },
        started.elapsed().as_secs_f64()
    ));
    note(&resident_line("pipeline destroyed", resident_since_last()));
    kept?;
    if matches!(built, Built::Failed) {
        return Err(format!("compute pipeline {} of shaders.rpf was not built", which.index));
    }
    if let Some(path) = spirv.filter(|p| !p.exists()) {
        return Err(format!("{}: nothing was translated, so no SPIR-V is written", path.display()));
    }
    Ok(())
}

pub fn export_corpus(game: &Path, out: &Path) -> Result<(usize, usize, usize), String> {
    super::shipped::export(game, out)
}

pub fn translation_requests(
    game: &Path,
    first_uses_only: bool,
    mut visit: impl FnMut(usize, [u8; 32], &dyn Fn() -> (Duration, Vec<u32>)),
) -> Result<usize, String> {
    translation_requests_named(game, first_uses_only, |place, _, key, translate| visit(place, key, translate))
}

pub struct Named<'a> {
    pub what: &'a str,
    pub native: Option<(usize, bool, [u8; 32])>,
}

pub fn translation_requests_named(
    game: &Path,
    first_uses_only: bool,
    mut visit: impl FnMut(usize, &Named, [u8; 32], &dyn Fn() -> (Duration, Vec<u32>)),
) -> Result<usize, String> {
    let db = Shipped::open(game)?;
    let (graphics, compute) = sources(&db);
    let roots = first_use::roots();
    let (uses, _, _) = first_use::uses();
    let origins = first_use::origins();
    let mut by_source: HashMap<[u8; 32], Job> = HashMap::new();
    for (k, s) in compute.iter().enumerate() {
        if let Ok(s) = s
            && roots.contains_key(s)
        {
            by_source.entry(*s).or_insert(Job::Compute(k, false));
        }
    }
    for (k, s) in graphics.iter().enumerate() {
        if let Ok(s) = s {
            by_source.entry(*s).or_insert(Job::Graphics(k));
        }
    }
    let (jobs, _, _) = plan_jobs(&uses, &by_source, &origins, first_uses_only);
    let programs = Programs { db, roots, by_source, uses, origins };
    let mut made = HashSet::new();
    for (place, &job) in jobs.iter().enumerate() {
        let Ok(ready) = prepare(&programs, job) else {
            continue;
        };
        if ready.key().is_some_and(|key| !made.insert(key)) {
            continue;
        }
        let what = describe(&programs.uses, &programs.origins, job);
        let named = Named {
            what: &what,
            native: match &ready {
                Ready::Compute(cs, _) => Some((cs.code.len(), cs.wave64, *blake3::hash(&cs.code).as_bytes())),
                _ => None,
            },
        };
        let mut stage =
            |key: [u8; 32], translate: &dyn Fn() -> (Duration, Vec<u32>)| visit(place, &named, key, translate);
        match &ready {
            Ready::Shipped(s) => s.translations(&mut stage),
            Ready::Variant(pso, targets) => pso.variant_translations(targets, &mut stage),
            Ready::Compute(cs, counted) => pipeline::compute_translation(cs, *counted, &mut stage),
        }
    }
    Ok(jobs.len())
}

pub fn translation_target() -> pengvin_shader::Target {
    super::backend::shader_target()
}

pub fn translate_for(target: pengvin_shader::Target) {
    super::backend::translate_for(target);
}

pub fn named_target(name: &str) -> Option<pengvin_shader::Target> {
    match name {
        "native" => Some(pengvin_shader::Target { fragment_barycentric: false, ..pengvin_shader::Target::default() }),
        "nvidia" => Some(crate::vk::host::nvidia_target()),
        _ => None,
    }
}

pub fn visit_shipped_shaders(
    game: &Path,
    prefix: &str,
    visit: impl FnMut(&str, Result<pengvin_shader::Container<'_>, String>),
) -> Result<(), String> {
    super::shipped::visit_named_containers(game, prefix, visit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RankKind {
    Compute,
    Graphics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RankRoot {
    /// In native-roots.bin, with the flags it holds (none when the program has no root signature).
    Recorded(Option<u32>),
    /// Not in native-roots.bin: the precompile builds it once per `GUESSED_ROOTS` entry.
    Guessed,
    /// A graphics program.
    None,
    /// shaders.rpf's entry does not read, so the precompile builds nothing for it.
    Unreadable,
}

/// What `pengvin shaders rank --translate` made of a row's program.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RankSpirv {
    Words { words: usize, ms: u64 },
    Refused(String),
    /// A graphics or unreadable row: nothing is translated.
    Skipped,
}

/// One program of shaders.rpf as `pengvin shaders rank` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankRow {
    kind: RankKind,
    index: usize,
    /// Compute: the program and 0. Graphics: the geometry (primitive or vertex) and pixel stages.
    code_bytes: [usize; 2],
    primitive: bool,
    /// Graphics: the pixel stage's, `None` without one.
    wave64: Option<bool>,
    estimate: JobComplexity,
    /// The bounded (NVIDIA) scheduler's weight and memory bucket.
    scheduler: (usize, u8),
    /// The precompile estimate's guess, which can make a job heavy: its scan of the code for the
    /// `s_barrier` DWORD, which a literal operand can match too.
    barrier_guess: bool,
    root: RankRoot,
    /// Jobs the precompile's pass over shaders.rpf makes for it: 0 for a later program with the
    /// same source as an earlier one.
    jobs: usize,
    hash: [u8; 4],
    /// With `--translate`, what the translation made; `None` without it.
    spirv: Option<RankSpirv>,
}

impl RankRow {
    /// A row for a program whose shaders.rpf entry has not been read yet.
    fn unread(kind: RankKind, index: usize, estimate: JobComplexity, meta: &JobMeta) -> Self {
        RankRow {
            kind,
            index,
            code_bytes: [0, 0],
            primitive: false,
            wave64: Some(true),
            estimate,
            scheduler: (meta.weight, meta.bucket),
            barrier_guess: false,
            root: RankRoot::Unreadable,
            jobs: 0,
            hash: [0; 4],
            spirv: None,
        }
    }

    fn translated_words(&self) -> Option<usize> {
        match self.spirv {
            Some(RankSpirv::Words { words, .. }) => Some(words),
            _ => None,
        }
    }
}

/// What the binary prints above the rows of [`rank_line`].
pub const RANK_HEADER: &str = "kind\tindex\tcode_bytes\tgeometry_bytes\tpixel_bytes\tgeometry\twave\testimated_words\tweight\tscheduler_weight\tbucket\tbarrier_guess\troot\tjobs\thash\talone";

/// The columns `--translate` adds after [`RANK_HEADER`]'s.
pub const RANK_TRANSLATED_COLUMNS: &str = "spirv_words\ttranslate_ms\trefusal";

/// The SPIR-V words compute 2689 came to on the card at main 0c7bf747, the smaller of the two pipelines that
/// needed 11 GB or more.
const RANK_MARK_WORDS: usize = 586_586;

/// Every compute and graphics program of shaders.rpf with what the precompile estimates for it
/// and what its scheduler makes of it, largest estimate first. Opens no device: the scheduler's
/// numbers are the bounded (NVIDIA) policy's, and the roots are what native-roots.bin holds.
pub fn rank(game: &Path) -> Result<Vec<RankRow>, String> {
    Ok(ranked(rank_rows(&Shipped::open(game)?)?, false))
}

/// [`rank`]'s rows in program order.
fn rank_rows(db: &Shipped) -> Result<Vec<RankRow>, String> {
    let buckets = crate::vk::host::CompilePolicy::bounded()
        .precompile_buckets
        .ok_or("the bounded compile policy has no precompile buckets")?;
    let roots = first_use::roots();
    // As `run` keys its jobs: a later program with an earlier one's source makes none.
    let (mut by_source, mut guessed) = (HashSet::new(), HashSet::new());
    let mut rows = Vec::with_capacity(db.compute_count() + db.graphics_count());
    for k in 0..db.compute_count() {
        let mut row = RankRow::unread(RankKind::Compute, k, estimate_compute(db, k), &compute_info(db, k, false, buckets));
        if let Ok(c) = db.compute(k) {
            let source = c.source();
            (row.root, row.jobs) = match roots.get(&source) {
                Some(&flags) => (RankRoot::Recorded(flags), usize::from(by_source.insert(source))),
                None if guessed.insert(source) => (RankRoot::Guessed, GUESSED_ROOTS.len()),
                None => (RankRoot::Guessed, 0),
            };
            row.code_bytes = [c.code.len(), 0];
            row.wave64 = Some(compute_wave64(c.packet));
            row.barrier_guess = compiler::gfx10_has_barrier(c.code);
            row.hash = short_hash(&[c.code]);
        }
        rows.push(row);
    }
    for k in 0..db.graphics_count() {
        let mut row = RankRow::unread(RankKind::Graphics, k, estimate_graphics(db, k), &graphics_info(db, k, buckets, None));
        if let Ok(g) = db.graphics(k) {
            let geom = g.primitive.or(g.vertex).map_or(&[][..], |(c, _)| c);
            let pixel = g.pixel.map_or(&[][..], |(c, _)| c);
            row.root = RankRoot::None;
            row.jobs = usize::from(by_source.insert(g.source()));
            row.code_bytes = [geom.len(), pixel.len()];
            row.primitive = g.primitive.is_some();
            row.wave64 = g.pixel.is_some().then(|| pixel_wave64(&g));
            row.barrier_guess = graphics_has_barrier(&g);
            row.hash = short_hash(&[geom, pixel]);
        }
        rows.push(row);
    }
    Ok(rows)
}

/// [`rank`] with every readable compute program translated, as `pengvin shaders rank
/// --translate` lists it.
pub struct RankTranslated {
    pub rows: Vec<RankRow>,
    pub threads: usize,
    pub wall: Duration,
    /// The [`named_target`] the programs were translated for.
    pub target: String,
}

/// A second mark just below compute 1522's 1,698,795 words on the card, the smaller of the two
/// that took over 100 s to compile.
const RANK_LARGE_WORDS: usize = 1_500_000;

/// [`rank`], with each readable compute program translated as a precompile translates it (its
/// recorded root, `GUESSED_ROOTS[0]` for a guessed one, uncounted) on every core, and the compute
/// rows ordered by the SPIR-V words they came to. The translation is for [`named_target`]
/// `target`, pinned with [`translate_for`], so the process never opens the Vulkan device; it is
/// called once, before anything else asks for the device. Words differ by target: on the RTX 4060
/// Ti only `nvidia` gives the card's. `note` hears a line of progress about every five seconds.
pub fn rank_translated(game: &Path, target: &str, mut note: impl FnMut(&str)) -> Result<RankTranslated, String> {
    let started = Instant::now();
    translate_for(named_target(target).ok_or_else(|| format!("no target named {target}"))?);
    let db = Shipped::open(game)?;
    let mut rows = rank_rows(&db)?;
    let mut todo = Vec::new();
    for (at, row) in rows.iter_mut().enumerate() {
        let flags = match (row.kind, row.root) {
            (RankKind::Compute, RankRoot::Recorded(flags)) => flags,
            (RankKind::Compute, RankRoot::Guessed) => Some(GUESSED_ROOTS[0]),
            _ => {
                row.spirv = Some(RankSpirv::Skipped);
                continue;
            }
        };
        todo.push((at, row.index, flags));
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(todo.len()).max(1);
    let next = AtomicUsize::new(0);
    let (sent, results) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        for _ in 0..threads {
            let (sent, db, todo, next) = (sent.clone(), &db, &todo, &next);
            s.spawn(move || {
                while let Some(&(at, k, flags)) = todo.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if sent.send((at, rank_translate(db, k, flags))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sent);
        let (mut done, mut shown) = (0, Instant::now());
        loop {
            match results.recv_timeout(Duration::from_millis(500)) {
                Ok((at, spirv)) => {
                    rows[at].spirv = Some(spirv);
                    done += 1;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if shown.elapsed() >= Duration::from_secs(5) {
                note(&format!("rank: translated {done}/{}", todo.len()));
                shown = Instant::now();
            }
        }
    });
    Ok(RankTranslated {
        rows: ranked(rows, true),
        threads,
        wall: started.elapsed(),
        target: target.to_string(),
    })
}

/// Compute program `k` of `db` with root flags `flags`, translated as the precompile does.
fn rank_translate(db: &Shipped, k: usize, flags: Option<u32>) -> RankSpirv {
    let tried = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let e = db.compute(k)?;
        let cs = pengvin_shader::fspx_compute_slices(e.packet, e.hash, e.code, e.meta, flags)
            .map_err(|why| format!("refused before translation: {why}"))?;
        let started = Instant::now();
        let words = pipeline::translate_shipped_compute(&cs, false)?.len();
        Ok::<_, String>((words, started.elapsed()))
    }));
    match tried {
        Ok(Ok((words, took))) => RankSpirv::Words { words, ms: took.as_millis() as u64 },
        Ok(Err(why)) => RankSpirv::Refused(why),
        Err(panic) => RankSpirv::Refused(format!(
            "the translation panicked: {}",
            panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown".into())
        )),
    }
}

/// The lines the binary prints to stderr after [`rank_totals`]' with `--translate`.
pub fn rank_translated_totals(t: &RankTranslated) -> Vec<String> {
    let compute = || t.rows.iter().filter(|r| r.kind == RankKind::Compute && r.jobs > 0);
    let shared = t
        .rows
        .iter()
        .filter(|r| r.kind == RankKind::Compute && r.jobs == 0)
        .filter(|r| matches!(r.spirv, Some(RankSpirv::Words { .. } | RankSpirv::Refused(_))))
        .count();
    let words: Vec<usize> = compute().filter_map(RankRow::translated_words).collect();
    let refused = compute().filter(|r| matches!(r.spirv, Some(RankSpirv::Refused(_)))).count();
    let at_least = |n: usize| words.iter().filter(|&&w| w >= n).count();
    vec![
        format!(
            "rank: translated {} compute programs for the {} target, {refused} refused, {} SPIR-V words in all ({shared} more with an earlier one's source not counted), in {:.1}s on {} threads",
            words.len(),
            t.target,
            words.iter().sum::<usize>(),
            t.wall.as_secs_f64(),
            t.threads
        ),
        format!(
            "rank: translated to at least {RANK_MARK_WORDS} words: {}; to at least {RANK_LARGE_WORDS}: {}",
            at_least(RANK_MARK_WORDS),
            at_least(RANK_LARGE_WORDS)
        ),
    ]
}

fn short_hash(parts: &[&[u8]]) -> [u8; 4] {
    let mut h = blake3::Hasher::new();
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().as_bytes()[..4].try_into().unwrap()
}

/// One row of `pengvin shaders rank`, tab-separated as [`RANK_HEADER`] names the columns.
pub fn rank_line(row: &RankRow) -> String {
    let [first, second] = row.code_bytes;
    let (code, geometry_bytes, pixel_bytes, geometry) = match row.kind {
        RankKind::Compute => (first.to_string(), "-".to_string(), "-".to_string(), "-"),
        RankKind::Graphics => (
            (first + second).to_string(),
            first.to_string(),
            second.to_string(),
            if row.root == RankRoot::Unreadable {
                "-"
            } else if row.primitive {
                "primitive"
            } else if first > 0 {
                "vertex"
            } else {
                "none"
            },
        ),
    };
    let root = match row.root {
        RankRoot::Recorded(Some(flags)) => format!("recorded {flags:#x}"),
        RankRoot::Recorded(None) => "recorded none".to_string(),
        RankRoot::Guessed => "guessed".to_string(),
        RankRoot::None => "-".to_string(),
        RankRoot::Unreadable => "unreadable".to_string(),
    };
    let alone = match row.root {
        RankRoot::Recorded(_) => format!("compute:{}", row.index),
        RankRoot::Guessed => format!("compute:{}:guess=0", row.index),
        RankRoot::None | RankRoot::Unreadable => "-".to_string(),
    };
    let kind = match row.kind {
        RankKind::Compute => "compute",
        RankKind::Graphics => "graphics",
    };
    let weight = match row.estimate.weight {
        JobWeight::Heavy => "heavy",
        JobWeight::Normal => "normal",
    };
    let read = row.root != RankRoot::Unreadable;
    let wave = match (read, row.wave64) {
        (false, _) | (true, None) => "-",
        (true, Some(true)) => "64",
        (true, Some(false)) => "32",
    };
    let hash: String = if read { row.hash.iter().map(|b| format!("{b:02x}")).collect() } else { "-".to_string() };
    let spirv = row.spirv.as_ref().map(|s| match s {
        RankSpirv::Words { words, ms } => [words.to_string(), ms.to_string(), "-".to_string()],
        RankSpirv::Refused(why) => ["-".to_string(), "-".to_string(), why.split_whitespace().collect::<Vec<_>>().join(" ")],
        RankSpirv::Skipped => ["-", "-", "-"].map(str::to_string),
    });
    [
        kind.to_string(),
        row.index.to_string(),
        code,
        geometry_bytes,
        pixel_bytes,
        geometry.to_string(),
        wave.to_string(),
        row.estimate.estimated_spirv_words.to_string(),
        weight.to_string(),
        row.scheduler.0.to_string(),
        row.scheduler.1.to_string(),
        (if row.barrier_guess { "yes" } else { "no" }).to_string(),
        root,
        row.jobs.to_string(),
        hash,
        alone,
    ]
    .into_iter()
    .chain(spirv.into_iter().flatten())
    .collect::<Vec<_>>()
    .join("\t")
}

/// The lines the binary prints to stderr after the rows: totals per kind and per weight, and how
/// many rows reach [`RANK_MARK_WORDS`].
pub fn rank_totals(rows: &[RankRow]) -> Vec<String> {
    let mut lines = Vec::new();
    let split = |pick: &dyn Fn(&RankRow) -> bool| {
        let compute = rows.iter().filter(|r| r.kind == RankKind::Compute && pick(r)).count();
        let graphics = rows.iter().filter(|r| r.kind == RankKind::Graphics && pick(r)).count();
        format!("{} ({compute} compute, {graphics} graphics)", compute + graphics)
    };
    for (kind, name) in [(RankKind::Compute, "compute"), (RankKind::Graphics, "graphics")] {
        let of: Vec<&RankRow> = rows.iter().filter(|r| r.kind == kind).collect();
        let words: usize = of.iter().map(|r| r.estimate.estimated_spirv_words).sum();
        let jobs: usize = of.iter().map(|r| r.jobs).sum();
        let unreadable = of.iter().filter(|r| r.root == RankRoot::Unreadable).count();
        let mut line = format!("rank: {name}: {} programs, {jobs} base-pass jobs (first-use jobs not counted), {words} estimated words, {unreadable} unreadable", of.len());
        if kind == RankKind::Compute {
            let recorded = of.iter().filter(|r| matches!(r.root, RankRoot::Recorded(_))).count();
            let guessed = of.iter().filter(|r| r.root == RankRoot::Guessed).count();
            line += &format!(", {recorded} with a recorded root, {guessed} guessed");
            if recorded == 0 && guessed > 0 {
                line += " (no compute program matched a native-roots.bin record: the file is read from the shaders folder of paths.cache)";
            }
        }
        lines.push(line);
    }
    lines.push(format!("rank: heavy: {}", split(&|r| r.estimate.weight == JobWeight::Heavy)));
    lines.push(format!("rank: normal: {}", split(&|r| r.estimate.weight == JobWeight::Normal)));
    lines.push(format!(
        "rank: estimated at or above {RANK_MARK_WORDS} words (compute 2689's SPIR-V on the card at main 0c7bf747): {}",
        split(&|r| r.estimate.estimated_spirv_words >= RANK_MARK_WORDS)
    ));
    lines
}

/// Largest estimate first; with `translated`, the compute rows first by their SPIR-V words (a
/// refused or untranslated one after every translated one), then the graphics rows by estimate.
fn ranked(mut rows: Vec<RankRow>, translated: bool) -> Vec<RankRow> {
    if translated {
        rows.sort_by(|a, b| {
            a.kind
                .cmp(&b.kind)
                .then_with(|| match a.kind {
                    RankKind::Compute => b.translated_words().cmp(&a.translated_words()),
                    RankKind::Graphics => b.estimate.estimated_spirv_words.cmp(&a.estimate.estimated_spirv_words),
                })
                .then(a.index.cmp(&b.index))
        });
        return rows;
    }
    rows.sort_by(|a, b| {
        b.estimate
            .estimated_spirv_words
            .cmp(&a.estimate.estimated_spirv_words)
            .then(a.kind.cmp(&b.kind))
            .then(a.index.cmp(&b.index))
    });
    rows
}

/// The archive's named containers by the stage their program header names, and how many of each
/// the archive's stage metadata names by source hash (`outside_programs`' control). Of the ones it
/// does not, how many have their hash elsewhere in some stage's metadata, at a 4-byte offset, and
/// how many of the programs a first-use journal recorded outside the archive name one of them.
#[derive(Debug, Default)]
pub struct ContainerCensus {
    /// (program kind, containers, of them named by a stage's source hash, hash elsewhere in a meta)
    pub by_kind: Vec<(u16, usize, usize, usize)>,
    pub without_hash: usize,
    pub without_program: usize,
    /// Graphics entries whose stage metadata could not be read: their stages are not compared.
    pub unreadable_graphics: usize,
    /// Per journal folder: (programs recorded in its origins with readable shader hashes, of them
    /// naming an unmatched container, the journal's uses of those).
    pub journals: Vec<(usize, usize, usize)>,
    /// The commonest name prefixes (up to the first `_`) among unmatched containers.
    pub unmatched_names: Vec<(String, usize)>,
}

pub fn container_census(game: &Path, journals: &[&Path]) -> Result<ContainerCensus, String> {
    let db = Shipped::open(game)?;
    let mut metas: Vec<&[u8]> = Vec::new();
    let mut unreadable_graphics = 0;
    for k in 0..db.graphics_count() {
        match db.graphics_stage_metas(k) {
            Ok(stage_metas) => metas.extend(stage_metas),
            Err(_) => unreadable_graphics += 1,
        }
    }
    for k in 0..db.compute_count() {
        if let Ok(c) = db.compute(k) {
            metas.push(c.meta);
        }
    }
    let stages: HashSet<[u8; 16]> = metas.iter().filter_map(|m| super::shipped::source_hash(m)).collect();
    let mut anywhere: HashSet<[u8; 16]> = HashSet::new();
    for m in &metas {
        for at in (0..m.len().saturating_sub(15)).step_by(4) {
            anywhere.insert(m[at..at + 16].try_into().unwrap());
        }
    }
    let mut out = ContainerCensus { unreadable_graphics, ..ContainerCensus::default() };
    let mut unmatched: HashSet<[u8; 16]> = HashSet::new();
    let mut kinds: HashMap<u16, (usize, usize, usize)> = HashMap::new();
    let mut names: HashMap<String, usize> = HashMap::new();
    super::shipped::visit_named_containers(game, "", |name, container| {
        let Ok(c) = container else { return };
        let Some(hash) = c.part(pengvin_shader::FourCC(*b"HASH")).and_then(|p| p.data.get(4..20)) else {
            out.without_hash += 1;
            return;
        };
        let hash: [u8; 16] = hash.try_into().unwrap();
        let Some(kind) = pengvin_shader::dxbc::selected_native_part(&c)
            .and_then(|p| p.data.get(0..4))
            .map(|v| (u32::from_le_bytes(v.try_into().unwrap()) >> 16) as u16)
        else {
            out.without_program += 1;
            return;
        };
        let row = kinds.entry(kind).or_default();
        row.0 += 1;
        if stages.contains(&hash) {
            row.1 += 1;
        } else {
            unmatched.insert(hash);
            if anywhere.contains(&hash) {
                row.2 += 1;
            }
            let prefix = name.split('_').next().unwrap_or(name).to_owned();
            *names.entry(prefix).or_default() += 1;
        }
    })?;
    out.by_kind = kinds.into_iter().map(|(k, (n, m, e))| (k, n, m, e)).collect();
    out.by_kind.sort_unstable();
    out.unmatched_names = names.into_iter().collect();
    out.unmatched_names.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.unmatched_names.truncate(15);
    for journal in journals {
        let mut naming: HashSet<[u8; 32]> = HashSet::new();
        let mut readable = 0;
        for (id, (_, payload)) in first_use::origin_records(journal) {
            let Some((hashes, _)) = pipeline::recorded_source_hashes(&payload) else { continue };
            readable += 1;
            if hashes.iter().any(|h| unmatched.contains(h)) {
                naming.insert(id);
            }
        }
        let (uses, _, _) = first_use::journals_in(journal);
        let used = uses.iter().filter(|u| u.origin.is_some_and(|o| naming.contains(&o))).count();
        out.journals.push((readable, naming.len(), used));
    }
    Ok(out)
}
