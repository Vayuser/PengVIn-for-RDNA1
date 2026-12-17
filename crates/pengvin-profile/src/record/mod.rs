mod clock;
mod drain;
mod kernel;
mod opcode;
mod lines;
mod mapped;
mod modules;
mod perf;
mod sink;
mod streams;
mod system;
mod unwind;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use pengvin_probe::Region;

use crate::format::{Rows, Writer};
use crate::names::Names;
use crate::schema::{self, SWITCH_IN, SWITCH_OUT, SWITCH_PREEMPTED};

pub use drain::{NAME_PROGRAM, NAME_SITE, NAME_WAIT_PLACE};

const SWITCHES_A_BLOCK: usize = 16384;

pub struct Knobs {
    pub bare_every: u32,
    pub sample_hz: u32,
    pub stack_bytes: u32,
    pub ops: bool,
    pub gpus: Vec<PathBuf>,
    pub names: Names,
}

pub(crate) enum Image {
    Title(u64, String),
    Thunks(u64, u64),
    Code(u64, u64, u64, String),
}

struct Block {
    kind: u16,
    stream: u32,
    count: u32,
    t0: u64,
    t1: u64,
    raw: Vec<u8>,
}

pub(crate) struct Shared {
    region: Region,
    blocks: Sender<Block>,
    stop: AtomicBool,
    sampling: AtomicBool,
    streams: Mutex<streams::Streams>,
    images: Mutex<Vec<Image>>,
    facts: Mutex<sink::Sink>,
    start: AtomicU64,
    modules: std::sync::OnceLock<Arc<modules::Modules>>,
}

impl Shared {
    fn write(&self, rows: &Rows, stream: u32, t0: u64, t1: u64) {
        if rows.is_empty() {
            return;
        }
        let _ = self.blocks.send(Block { kind: rows.kind(), stream, count: rows.count, t0, t1, raw: rows.encode() });
    }

    pub(crate) fn fact(&self, code: u16, t: u64, stream: u32, fields: &[u64], list: Option<&[u64]>) {
        let full = self.facts.lock().unwrap_or_else(|e| e.into_inner()).add(code, t, stream, fields, list);
        if let Some(sink::Full(code)) = full {
            self.flush_fact(code);
        }
    }

    fn flush_fact(&self, code: u16) {
        let taken = self.facts.lock().unwrap_or_else(|e| e.into_inner()).take(code);
        if let Some((rows, t0, t1)) = taken {
            self.write(&rows, 0, t0, t1);
        }
    }

    fn flush_facts(&self) {
        let pending = self.facts.lock().unwrap_or_else(|e| e.into_inner()).drain();
        for (rows, t0, t1) in pending {
            self.write(&rows, 0, t0, t1);
        }
    }

    fn flush_streams(&self, now: u64) {
        let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let rows = std::mem::replace(&mut streams.rows, Rows::new(&schema::THREADS));
        drop(streams);
        self.write(&rows, 0, 0, now);
    }
}

pub struct Recorder {
    shared: Arc<Shared>,
    clock: Option<clock::Clock>,
    knobs: Option<Knobs>,
    drain: Option<JoinHandle<drain::Drained>>,
    perf: Option<JoinHandle<Sampled>>,
    system: Option<JoinHandle<()>>,
    kernel: Option<JoinHandle<()>>,
    kernel_said: String,
    kept: Arc<kernel::Kept>,
    writing: Option<JoinHandle<std::io::Result<Writer>>>,
    path: PathBuf,
}

#[derive(Default)]
struct Sampled {
    said: String,
    ops: u64,
    samples: u64,
    lost: u64,
    lost_switches: u64,
    faults: u64,
    why_off: Option<String>,
    period: u64,
    busy: u64,
    ended: u64,
}

pub struct Finished {
    pub path: PathBuf,
    pub bytes: u64,
    pub events: u64,
    pub lost: u64,
    pub lost_perf: u64,
    pub lost_switches: u64,
    pub samples: u64,
    pub frames: u64,
    pub gpu_stamps: bool,
    pub sampler: String,
}

fn pin() {
    let placement = &pengvin_linux::cpu::host().1;
    if placement.partitioned() {
        let _ = pengvin_linux::cpu::pin_current(&placement.workers);
    }
}

fn sites() -> Rows {
    let mut rows = Rows::new(&schema::SITES);
    for (id, site) in pengvin_probe::sites().iter().enumerate() {
        let file = site.file();
        let short = file.split_once("crates/").map_or(file, |(_, rest)| rest);
        rows.row(&[id as u64, site.kind().map_or(0, |kind| kind as u64), u64::from(site.line())], &[site.name(), short]);
    }
    rows
}

impl Recorder {
    pub fn start(path: &Path, meta: &[(String, String)], knobs: Knobs) -> Result<Self, String> {
        let region = Region::create()?;
        let mut writer = Writer::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let clock = clock::Clock::new();
        let mut rows = Rows::new(&schema::META);
        for (key, value) in meta {
            rows.row(&[], &[key, value]);
        }
        let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        rows.row(&[], &["started_unix_ns", &wall.as_nanos().to_string()]);
        rows.row(&[], &["sample_hz", &knobs.sample_hz.to_string()]);
        rows.row(&[], &["stack_bytes", &knobs.stack_bytes.to_string()]);
        let topology: Vec<_> = perf::cpus().into_iter().filter_map(|cpu| {
            let read = |key| std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/topology/{key}")).ok()?.trim().parse::<u32>().ok();
            Some((cpu, read("physical_package_id")?, read("core_id")?))
        }).collect();
        rows.row(&[], &["machine.topology", &serde_json::to_string(&topology).unwrap_or_default()]);
        region.control().bare_every.store(knobs.bare_every, Relaxed);
        let sites = sites();
        let wrote = writer.rows(&rows, 0, 0, 0).and_then(|()| writer.rows(&sites, 0, 0, 0));
        wrote.map_err(|error| format!("{}: {error}", path.display()))?;
        let (blocks, packing) = channel::<Block>();
        let writing = std::thread::Builder::new()
            .name("pengvin-recording".to_owned())
            .spawn(move || {
                pin();
                let mut wrote = Ok(());
                for block in packing {
                    if wrote.is_ok() {
                        wrote = writer.append(crate::format::pack(block.kind, block.stream, block.count, block.t0, block.t1, &block.raw));
                    }
                }
                wrote.map(|()| writer)
            })
            .map_err(|error| format!("starting the recorder: {error}"))?;
        let shared = Arc::new(Shared {
            region,
            blocks,
            stop: AtomicBool::new(false),
            sampling: AtomicBool::new(false),
            streams: Mutex::new(streams::Streams::new(0)),
            images: Mutex::new(Vec::new()),
            facts: Mutex::new(sink::Sink::default()),
            start: AtomicU64::new(clock.start),
            modules: std::sync::OnceLock::new(),
        });
        Ok(Self { shared, clock: Some(clock), knobs: Some(knobs), drain: None, perf: None, system: None, kernel: None, kernel_said: String::new(), kept: Arc::new(kernel::Kept { records: AtomicU64::new(0) }), writing: Some(writing), path: path.to_path_buf() })
    }

    pub fn program_names(&self, names: &[(u64, String)]) {
        let mut rows = Rows::new(&schema::NAMES);
        for (hash, name) in names {
            rows.row(&[NAME_PROGRAM, *hash], &[name]);
        }
        self.shared.write(&rows, 0, 0, 0);
    }

    pub fn fd(&self) -> i32 {
        self.shared.region.fd()
    }

    pub fn watch(&mut self, pid: i32) {
        let (Some(clock), Some(knobs)) = (self.clock.take(), self.knobs.take()) else {
            return;
        };
        *self.shared.streams.lock().unwrap_or_else(|e| e.into_inner()) = streams::Streams::new(pid);
        let start = clock.start;
        let shared = self.shared.clone();
        let (hz, stack, names) = (knobs.sample_hz, knobs.stack_bytes, knobs.names);
        let readers = std::thread::available_parallelism().map_or(2, |cpus| (cpus.get() / 6).clamp(2, 6));
        let ops = if knobs.ops { perf::ops_pmu() } else { None };
        let with_kernel = kernel::helper().is_some();
        let plan = (hz > 0).then(|| perf::Plan::new(pid, hz, stack, with_kernel, ops));
        let mut symbols = Vec::new();
        let mut handed: Vec<Option<std::os::fd::OwnedFd>> = Vec::new();
        match kernel::open(pid, &plan.as_ref().map(perf::Plan::bytes).unwrap_or_default()) {
            Ok(mut opened) => {
                self.kernel_said = opened.said.clone();
                symbols = std::mem::take(&mut opened.symbols);
                handed = std::mem::take(&mut opened.perf);
                let (shared, kept) = (self.shared.clone(), self.kept.clone());
                self.kernel = std::thread::Builder::new()
                    .name("pengvin-kernel".to_owned())
                    .spawn(move || {
                        pin();
                        kernel::run(&shared, opened, pid, &kept)
                    })
                    .ok();
            }
            Err(why) => self.kernel_said = format!("off: {why}"),
        }
        let _ = self.shared.modules.set(Arc::new(modules::Modules::new(pid, names)));
        let opened = match plan {
            None => Err("profiling.sample_hz = 0".to_owned()),
            Some(plan) if handed.iter().any(Option::is_some) => plan.sampler(handed, readers).or_else(|why| {
                let here = perf::Plan::new(pid, hz, stack, false, None);
                let fds = here.open_here();
                here.sampler(fds, readers).map_err(|again| format!("{why}; {again}"))
            }),
            Some(_) => {
                let here = perf::Plan::new(pid, hz, stack, false, None);
                let fds = here.open_here();
                here.sampler(fds, readers)
            }
        };
        self.shared.region.control().recording.store(2, Release);
        self.perf = std::thread::Builder::new()
            .name("pengvin-samples".to_owned())
            .spawn(move || {
                pin();
                sample(&shared, opened, pid, start, symbols)
            })
            .ok();
        let shared = self.shared.clone();
        self.drain = std::thread::Builder::new()
            .name("pengvin-probes".to_owned())
            .spawn(move || {
                pin();
                drain::Drain::new(shared, clock).run()
            })
            .ok();
        let shared = self.shared.clone();
        let gpus = knobs.gpus;
        self.system = std::thread::Builder::new()
            .name("pengvin-system".to_owned())
            .spawn(move || {
                pin();
                let mut system = system::System::new(pid, &gpus);
                shared.write(&system.keys, 0, 0, 0);
                let mut mapped = mapped::Mapped::new(pid);
                while !shared.stop.load(Acquire) {
                    let now = pengvin_probe::raw_ns().saturating_sub(start);
                    system.sample(now);
                    mapped.sample(&shared, now);
                    if system.rows.count >= 2048 {
                        shared.write(&system.rows, 0, system.first, system.last);
                        system.rows.clear();
                        (system.first, system.last) = (u64::MAX, 0);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                shared.write(&system.rows, 0, system.first, system.last);
            })
            .ok();
    }

    pub fn finish(mut self, facts: &[(String, String)]) -> Result<Finished, String> {
        self.shared.stop.store(true, Release);
        let drained = self.drain.take().and_then(|thread| thread.join().ok());
        if let Some(thread) = self.system.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.kernel.take() {
            let _ = thread.join();
        }
        let ended = pengvin_probe::raw_ns().saturating_sub(self.shared.start.load(Relaxed));
        let sampled = self.perf.take().and_then(|thread| thread.join().ok()).unwrap_or_default();
        let ended = ended.max(sampled.ended);
        if let Some(modules) = self.shared.modules.get() {
            modules.flush(true, |rows, first| self.shared.write(rows, first, 0, 0));
        }
        let drained = drained.unwrap_or(drain::Drained { events: 0, lost: 0, frames: 0, marks: 0, frame_stream: None });
        let shared = self.shared.clone();
        let control = shared.region.control();
        let sampler = match &sampled.why_off {
            Some(why) => format!("off: {why}"),
            None => sampled.said.clone(),
        };
        let rate = control.span_ticks.load(Relaxed);
        let mut summary = Rows::new(&schema::SUMMARY);
        let mut fact = |key: &str, value: String| summary.row(&[], &[key, &value]);
        fact("duration_ns", ended.to_string());
        fact("frames", drained.frames.to_string());
        fact("events", drained.events.to_string());
        fact("lost_events", drained.lost.to_string());
        fact("marks", drained.marks.to_string());
        if let Some(stream) = drained.frame_stream {
            fact("frame_stream", stream.to_string());
        }
        fact("samples", sampled.samples.to_string());
        fact("lost_samples", sampled.lost.to_string());
        fact("lost_switches", sampled.lost_switches.to_string());
        fact("faults", sampled.faults.to_string());
        fact("ops", sampled.ops.to_string());
        fact("sample_period_ns", sampled.period.to_string());
        fact("unwinding_ns", sampled.busy.to_string());
        fact("sampler", sampler.clone());
        fact("kernel", self.kernel_said.clone());
        fact("kernel_records", self.kept.records.load(Relaxed).to_string());
        fact("span_ticks", rate.to_string());
        fact("call_ticks", control.call_ticks.load(Relaxed).to_string());
        fact("tally_ticks", control.tally_ticks.load(Relaxed).to_string());
        fact("ticks_per_ns", format!("{:.6}", ticks_per_ns()));
        fact("attached", control.attached.load(Relaxed).to_string());
        fact("threads_without_room", control.unclaimed.load(Relaxed).to_string());
        fact("meta_lost", control.meta_lost.load(Relaxed).to_string());
        for (key, value) in facts {
            fact(key, value.clone());
        }
        shared.flush_facts();
        shared.write(&summary, 0, 0, ended);
        let totals = shared.streams.lock().unwrap_or_else(|e| e.into_inner()).totals();
        shared.write(&totals, 0, 0, ended);
        shared.flush_streams(ended);
        drop(shared);
        drop(Arc::try_unwrap(self.shared).map_err(|_| "the recorder's threads did not end".to_owned())?);
        let writer = self.writing.take().and_then(|thread| thread.join().ok()).ok_or("the recorder's writer did not end")?;
        let failed = |error: std::io::Error| format!("{}: {error}", self.path.display());
        let writer = writer.map_err(failed)?;
        let gpu_stamps = writer.has_rows(schema::FACT_KINDS + pengvin_probe::facts::Stamps::CODE);
        let bytes = writer.finish().map_err(failed)?;
        Ok(Finished {
            path: self.path,
            bytes,
            events: drained.events,
            lost: drained.lost,
            lost_perf: sampled.lost,
            lost_switches: sampled.lost_switches,
            samples: sampled.samples,
            frames: drained.frames,
            gpu_stamps,
            sampler,
        })
    }
}

fn ticks_per_ns() -> f64 {
    let (ticks, at) = (pengvin_probe::now(), pengvin_probe::raw_ns());
    std::thread::sleep(Duration::from_millis(20));
    (pengvin_probe::now() - ticks) as f64 / (pengvin_probe::raw_ns() - at).max(1) as f64
}

fn flush_rows<const N: usize>(shared: &Shared, table: &'static schema::Table, rows: &mut Vec<[u64; N]>) {
    if rows.is_empty() {
        return;
    }
    rows.sort_unstable();
    let mut out = Rows::new(table);
    for row in rows.iter() {
        out.row(row, &[]);
    }
    shared.write(&out, 0, rows[0][0], rows[rows.len() - 1][0]);
    rows.clear();
}

const COUNTED_SAMPLES: u64 = 10;
const OP_FLAGS: u64 = 0xffff_ffff;
const OP_ADDRESS_VALID: u64 = 1 << 17;

#[derive(Default)]
struct Counted {
    last: Vec<(u32, [u64; perf::COUNTERS])>,
    sum: [u64; perf::COUNTERS],
    samples: u64,
}

struct Counting {
    pid: u32,
    period: u64,
    threads: Mutex<HashMap<u32, Counted>>,
}

fn counted(shared: &Shared, counting: &Counting, tid: u32, stream: u32, t: u64, cpu: u32, counts: Option<[u64; perf::COUNTERS]>) -> [u64; perf::COUNTERS] {
    let mut threads = counting.threads.lock().unwrap_or_else(|e| e.into_inner());
    let thread = threads.entry(tid).or_default();
    let mut since = [0; perf::COUNTERS];
    if let Some(counts) = counts {
        match thread.last.iter_mut().find(|(on, _)| *on == cpu) {
            Some((_, before)) => {
                if counts.iter().zip(before.iter()).all(|(now, was)| now >= was) {
                    for at in 0..perf::COUNTERS {
                        since[at] = counts[at] - before[at];
                        thread.sum[at] += since[at];
                    }
                    thread.samples += 1;
                }
                *before = counts;
            }
            None => thread.last.push((cpu, counts)),
        }
    }
    if thread.samples >= COUNTED_SAMPLES || (counts.is_none() && thread.samples > 0) {
        let [instructions, cycles, misses, tlb, _] = thread.sum;
        shared.fact(pengvin_probe::facts::Counters::CODE, t, stream, &[instructions, cycles, misses, thread.samples * counting.period, tlb], None);
        thread.sum = [0; perf::COUNTERS];
        thread.samples = 0;
    }
    since
}

fn unwind(shared: &Shared, modules: &modules::Modules, mut sampler: perf::Sampler, start: u64, counting: &Counting) -> (u64, u64, u64, u64, u64) {
    pin();
    let mut ops = 0;
    let mut walker = modules::Walker::new();
    let mut known: HashMap<u32, (u32, Arc<streams::Totals>)> = HashMap::new();
    let mut samples: Vec<[u64; 12]> = Vec::new();
    let mut faults: Vec<[u64; 4]> = Vec::new();
    let mut losses = Vec::new();
    let mut flushed = std::time::Instant::now();
    let (mut sampled, mut faulted) = (0, 0);
    let mut busy = Duration::ZERO;
    while sampler.receive() {
        let began = std::time::Instant::now();
        sampler.drain(|record| {
            let (tid, time) = match &record {
                perf::Record::Lost { time, cpu, count } => {
                    losses.push([time.saturating_sub(start), *cpu as u64, *count, 0]);
                    return;
                }
                perf::Record::Sample { tid, time, .. } | perf::Record::Fault { tid, time, .. } => (*tid, *time),
                perf::Record::Op { pid, tid, time, .. } if *pid == counting.pid => (*tid, *time),
                _ => return,
            };
            let t = time.saturating_sub(start);
            let (stream, totals) = known
                .entry(tid)
                .or_insert_with(|| shared.streams.lock().unwrap_or_else(|e| e.into_inner()).of(tid, None, t))
                .clone();
            totals.ran.store(true, Relaxed);
            match record {
                perf::Record::Sample { cpu, gpr, rip, sp, stack, kernel, pmu, counts, .. } => {
                    let read = |at: u64| {
                        let from = usize::try_from(at.checked_sub(sp)?).ok()?;
                        Some(u64::from_le_bytes(stack.get(from..from.checked_add(8)?)?.try_into().ok()?))
                    };
                    let [instructions, cycles, misses, tlb, branch] = match counts {
                        Some(counts) => counted(shared, counting, tid, stream, t, cpu, Some(counts)),
                        None => [0; perf::COUNTERS],
                    };
                    let empty = stack.is_empty();
                    let (stack, stop, needed) = modules.walk(&mut walker, unwind::Registers { gpr, rip }, &read, kernel);
                    let stop = if empty && stop == 1 { 6 } else { stop };
                    samples.push([t, u64::from(stream), u64::from(stack), u64::from(cpu), instructions, cycles, misses, tlb, branch, u64::from(pmu), stop, needed]);
                    totals.samples.fetch_add(1, Relaxed);
                    sampled += 1;
                }
                perf::Record::Fault { address, ip, .. } => {
                    faults.push([t, u64::from(stream), address >> 12, u64::from(modules.frame(ip))]);
                    totals.faults.fetch_add(1, Relaxed);
                    faulted += 1;
                }
                perf::Record::Op { ip, regs, .. } => {
                    let [_, _, data, data2, data3, linear, _] = regs;
                    let address = if data3 & OP_ADDRESS_VALID != 0 { linear } else { 0 };
                    let fields = [u64::from(modules.instruction(ip)), (data >> 16) & 0xffff, (data3 >> 32) & 0xffff, data3 & OP_FLAGS, data2 & 0xff, address, data & 0xffff];
                    shared.fact(pengvin_probe::facts::Op::CODE, t, stream, &fields, None);
                    ops += 1;
                }
                _ => {}
            }
        });
        busy += began.elapsed();
        if flushed.elapsed() >= Duration::from_millis(500) {
            flush_rows(shared, &schema::SAMPLES, &mut samples);
            flush_rows(shared, &schema::FAULTS, &mut faults);
            flush_rows(shared, &schema::PERF_LOSS, &mut losses);
            flushed = std::time::Instant::now();
        }
    }
    flush_rows(shared, &schema::SAMPLES, &mut samples);
    flush_rows(shared, &schema::FAULTS, &mut faults);
    flush_rows(shared, &schema::PERF_LOSS, &mut losses);
    (sampled, faulted, sampler.lost, busy.as_nanos() as u64, ops)
}

fn sample(shared: &Arc<Shared>, opened: Result<perf::Opened, String>, pid: i32, start: u64, symbols: Vec<(u64, String)>) -> Sampled {
    let opened = match opened {
        Ok(opened) => opened,
        Err(why) => return Sampled { why_off: Some(why), ..Sampled::default() },
    };
    shared.sampling.store(true, Release);
    let Some(modules) = shared.modules.get().cloned() else {
        return Sampled { why_off: Some("the recorder has no modules".to_owned()), ..Sampled::default() };
    };
    let modules = &*modules;
    modules.kernel(symbols);
    let counting = Counting { pid: pid as u32, period: opened.period, threads: Mutex::new(HashMap::new()) };
    let mut out = Sampled { period: opened.period, said: opened.said.clone(), ..Sampled::default() };
    let mut scheduling = opened.scheduling;
    let mut known: HashMap<u32, (u32, Arc<streams::Totals>)> = HashMap::new();
    let mut running: HashMap<u32, (u64, u32)> = HashMap::new();
    let mut on_cpu: HashMap<u32, u32> = HashMap::new();
    let mut switches: Vec<[u64; 4]> = Vec::new();
    let mut losses = Vec::new();
    let mut unsettled: Vec<(u64, u32, u32, bool, bool)> = Vec::new();
    let mut settled = 0;
    let mut flushed = std::time::Instant::now();
    std::thread::scope(|scope| {
        let mut samplers = opened.samples;
        let pumps: Vec<_> = std::iter::once(scheduling.pump())
            .chain(samplers.iter_mut().map(perf::Sampler::pump))
            .collect();
        scope.spawn(move || {
            pin();
            loop {
                let last = shared.stop.load(Acquire);
                for pump in &pumps {
                    pump.collect(last);
                }
                if last {
                    break;
                }
                std::thread::park_timeout(Duration::from_millis(1));
            }
        });
        let unwinders: Vec<_> = samplers.into_iter()
            .map(|sampler| {
                let counting = &counting;
                scope.spawn(move || unwind(shared, modules, sampler, start, counting))
            })
            .collect();
        let mut images = Vec::new();
        loop {
            let read_at = pengvin_probe::raw_ns();
            let stopping = !scheduling.receive();
            std::mem::swap(&mut *shared.images.lock().unwrap_or_else(|e| e.into_inner()), &mut images);
            for image in images.drain(..) {
                match image {
                    Image::Title(base, path) => modules.title(base, &path),
                    Image::Thunks(base, len) => modules.thunks(base, len),
                    Image::Code(base, len, site, what) => modules.code(base, len, site, &what),
                }
            }
            scheduling.drain(|record| match record {
                perf::Record::Lost { time, cpu, count } => losses.push([time.saturating_sub(start), cpu as u64, count, 1]),
                perf::Record::Named { tid, name } => {
                    let at = pengvin_probe::raw_ns().saturating_sub(start);
                    shared.streams.lock().unwrap_or_else(|e| e.into_inner()).of(tid, Some((name, 1)), at);
                }
                perf::Record::Switch { tid, time, cpu, out, preempted } => unsettled.push((time, tid, cpu, out, preempted)),
                _ => {}
            });
            unsettled.sort_by_key(|&(time, ..)| time);
            let ready = if stopping { unsettled.len() } else { unsettled.partition_point(|&(time, ..)| time <= settled) };
            settled = read_at;
            for (time, tid, cpu, left, preempted) in unsettled.drain(..ready) {
                let t = time.saturating_sub(start);
                let (stream, totals) = known
                    .entry(tid)
                    .or_insert_with(|| shared.streams.lock().unwrap_or_else(|e| e.into_inner()).of(tid, None, t))
                    .clone();
                totals.ran.store(true, Relaxed);
                let how = match (left, preempted) {
                    (false, _) => SWITCH_IN,
                    (true, false) => SWITCH_OUT,
                    (true, true) => SWITCH_PREEMPTED,
                };
                let other = if left { None } else { on_cpu.get(&cpu).copied().filter(|&other| other != tid) };
                for (gone, counted) in [(Some(tid), left), (other, false)] {
                    let Some((gone, (since, was_on))) = gone.and_then(|gone| Some((gone, running.remove(&gone)?))) else {
                        continue;
                    };
                    if on_cpu.get(&was_on) == Some(&gone) {
                        on_cpu.remove(&was_on);
                    }
                    if let Some((stream, totals)) = known.get(&gone) {
                        totals.cpu.fetch_add(t.saturating_sub(since), Relaxed);
                        if !counted {
                            switches.push([t, u64::from(*stream), u64::from(was_on), u64::from(SWITCH_OUT)]);
                        }
                    }
                }
                if left {
                    totals.switches.fetch_add(1, Relaxed);
                    totals.preempted.fetch_add(u64::from(preempted), Relaxed);
                } else {
                    running.insert(tid, (t, cpu));
                    on_cpu.insert(cpu, tid);
                }
                switches.push([t, u64::from(stream), u64::from(cpu), u64::from(how)]);
            }
            if stopping || flushed.elapsed() >= Duration::from_millis(500) {
                modules.flush(false, |rows, first| shared.write(rows, first, 0, 0));
                flush_rows(shared, &schema::PERF_LOSS, &mut losses);
                flush_rows(shared, &schema::SWITCHES, &mut switches);
                flushed = std::time::Instant::now();
            } else if switches.len() >= SWITCHES_A_BLOCK {
                flush_rows(shared, &schema::SWITCHES, &mut switches);
            }
            if stopping {
                break;
            }
        }
        for unwinder in unwinders {
            if let Ok((samples, faults, lost, busy, ops)) = unwinder.join() {
                out.ops += ops;
                out.samples += samples;
                out.faults += faults;
                out.lost += lost;
                out.busy += busy;
            }
        }
    });
    let ended = pengvin_probe::raw_ns().saturating_sub(start);
    out.ended = ended;
    let left: Vec<u32> = counting.threads.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
    for tid in left {
        if let Some((stream, _)) = known.get(&tid) {
            counted(shared, &counting, tid, *stream, ended, 0, None);
        }
    }
    modules.flush(true, |rows, first| shared.write(rows, first, 0, 0));
    for (tid, (since, _)) in running {
        if let Some((_, totals)) = known.get(&tid) {
            totals.cpu.fetch_add(ended.saturating_sub(since), Relaxed);
        }
    }
    shared.write(&modules.top(), 0, 0, ended);
    out.lost_switches = scheduling.lost;
    out
}
