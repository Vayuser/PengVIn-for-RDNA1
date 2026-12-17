//! Completion stays in order: a status entry is written once every earlier request on its queue has finished, with the first failure since the previous entry.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use pengvin_probe::{Condvar, Mutex, MutexGuard};

use pengvin_formats::bcpack::{self, Tables};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

mod inflate_cache;
pub(crate) mod read_buffers;

use read_buffers::Destination;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub(crate) extern "win64" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "win64" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "win64" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

fn win32_hresult(code: u32) -> HRESULT {
    (0x8007_0000 | (code & 0xffff)) as i32
}

fn from_win32(error: &std::io::Error) -> HRESULT {
    win32_hresult(pengvin_win32::fs::io_error_to_win32(error))
}


type Factory = *const Object;

extern "win64" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let code = pengvin_win32::fs::last_error();
        tracing::warn!(path = name, code, "dstorage: opening a file failed");
        return win32_hresult(code);
    }
    let kept = name.clone();
    tracing::info!(path = name, iid = iid_text(iid), "dstorage: file opened");
    let Some(file) = pengvin_win32::fs::take_std_file(handle) else {
        return E_INVALIDARG;
    };
    let files = Files::new(file);
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    let file = Instance::create(
        Object::new("dstorage file", &FILE_VTABLE),
        File { files, generation },
    );
    OPENED_FILES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((file as usize, kept));
    put(out, file)
}

extern "win64" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::info!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(out, array)
}

/// The queue's description: as in 2020, plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "win64" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::info!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

/// The title asks for 32 MiB and stops if this fails.
extern "win64" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let floor = 0 << 20;
    tracing::info!(size, floor, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = u64::from(size).max(floor);
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

struct File {
    files: Files,
    /// Fresh at every open, even at a reused address: the decoded-zlib
    /// cache keys file blocks by it, so a reopened file (or a new file at
    /// a recycled `Instance` address) can never serve another's bytes.
    generation: u64,
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// `FileExt::read_at` is `pread(2)`, which every worker runs at once on the one descriptor.
struct Files {
    first: std::fs::File,
}

impl Files {
    fn new(first: std::fs::File) -> Files {
        Files { first }
    }

    fn read_at(&self, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
        let _reading = pengvin_probe::waiting(pengvin_probe::Wait::Io, 0, 0);
        self.first.read_at(out, offset)
    }
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);


struct StatusArray {
    entries: Box<[AtomicI32]>,
}

type Array = *mut Instance<StatusArray>;

extern "win64" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never reads the result itself.
extern "win64" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);


struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

struct Scheduler {
    lanes: Mutex<Lanes>,
    work: Condvar,
    finished: Condvar,
}

/// Priority weights per class (low, normal, high, real-time): about 10x per level, counted against request sizes.
const COST: [u64; 3] = [100, 10, 1];
const STAGING: u64 = 32 << 20;

struct Lanes {
    lanes: HashMap<u64, Lane>,
    next_id: u64,
    next_seq: u64,
    staged: u64,
    staging: u64,
    starved: bool,
    /// Weighted round robin: each class's virtual time (bytes × cost) and the lane clock of the last start.
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
    done: (u64, u64, std::time::Duration),
    refused: u64,
    bcpack: (u64, std::time::Duration),
    since: Option<std::time::Instant>,
    batches: BatchStats,
}

#[derive(Default)]
struct BatchStats {
    submitted: u64,
    completed: u64,
    latency: [u64; 32],
    oldest_max: std::time::Duration,
    ahead: u64,
    wakes: u64,
    wakes_taken: u64,
}

fn latency_bucket(d: std::time::Duration) -> usize {
    let us = d.as_micros().max(1) as u64;
    (64 - us.leading_zeros() as usize).min(31)
}

fn latency_quantile(buckets: &[u64; 32], p: f64) -> u64 {
    let total: u64 = buckets.iter().sum();
    if total == 0 {
        return 0;
    }
    let want = ((total as f64 * p).ceil() as u64).max(1);
    let mut seen = 0;
    for (i, &n) in buckets.iter().enumerate() {
        seen += n;
        if seen >= want {
            return 1 << i;
        }
    }
    1 << 31
}

struct Lane {
    class: usize,
    capacity: usize,
    clock: u64,
    unsubmitted: Vec<Command>,
    reads: VecDeque<(u64, Read)>,
    statuses: VecDeque<(u64, Status)>,
    status_submitted: VecDeque<std::time::Instant>,
    running: BTreeSet<u64>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: requests point into title memory and our own objects, which stay
// valid until the title has seen them complete; status arrays count their
// references atomically.
unsafe impl Send for Lane {}

struct Job {
    lane: u64,
    seq: u64,
    request: Request,
    file: Option<FileRef>,
    staging: u64,
    into: Destination,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// Physical-RAM worker tiers. RAM shared with pipeline compilation, staging
/// and per-worker decode buffers limits the default worker pool. Explicit
/// overrides still take precedence. Workers keep their Io class; raising the
/// count never changes their priority.
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

fn dstorage_workers_for(ram_gib: Option<u64>, parallelism: usize) -> usize {
    parallelism.max(1).min(memory_cap(ram_gib))
}

/// Total physical RAM from `/proc/meminfo` (the same source the GPU compile
/// permits use), in GiB. `None` when it cannot be read.
fn total_ram_gib() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("MemTotal:") else {
            continue;
        };
        let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        return kib.checked_mul(1024).map(|bytes| bytes >> 30);
    }
    None
}

fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    lanes: HashMap::new(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: STAGING,
                    starved: false,
                    clock: [0; 3],
                    now: 0,
                    lane_now: [0; 3],
                    done: Default::default(),
                    refused: 0,
                    bcpack: Default::default(),
                    since: None,
                    batches: BatchStats::default(),
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let parallelism = std::thread::available_parallelism().map_or(4, |n| n.get());
        let workers = std::env::var("PENGVIN_DSTORAGE_WORKERS")
            .ok()
            .and_then(|n| n.trim().parse::<usize>().ok())
            .map_or_else(
                || dstorage_workers_for(total_ram_gib(), parallelism),
                |n| n.clamp(1, 64),
            );
        let started = (0..workers)
            .filter(|&i| {
                pengvin_linux::thread::spawn(
                    pengvin_linux::thread::Class::Io,
                    &format!("dstorage {i}"),
                    0,
                    move || work(scheduler),
                )
                .is_ok()
            })
            .count();
        tracing::info!(workers = started, "dstorage: workers");
    });
    Some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static OPENED_FILES: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

fn work(scheduler: &'static Scheduler) {
    pengvin_gpu::topology::pin_background_worker();
    let mut lanes = scheduler.lock();
    let mut woken = false;
    loop {
        let job = lanes.start();
        if std::mem::take(&mut woken) {
            lanes.batches.wakes_taken += u64::from(job.is_some());
        }
        let Some(mut job) = job else {
            lanes = scheduler
                .work
                .wait(lanes)
                .unwrap_or_else(|e| e.into_inner());
            lanes.batches.wakes += 1;
            woken = true;
            continue;
        };
        drop(lanes);
        let started = std::time::Instant::now();
        let asked = pengvin_probe::now();
        let reading = pengvin_probe::span!("streaming: a request");
        let result = run(&job.request, &job.into);
        reading.end();
        if pengvin_probe::attached() && result.is_ok() {
            use pengvin_probe::facts::{Cause, Place};
            let what = job.request.source as u64;
            let (packed, whole) = (u64::from(job.request.source_size), u64::from(job.request.destination_size));
            let done = pengvin_probe::now();
            pengvin_probe::emit!(Move { cause: Cause::Read, what, bytes: packed, from: Place::Disk, to: Place::Ram, asked, done });
            if job.request.options & (ZLIB | BCPACK) != 0 {
                pengvin_probe::emit!(Move { cause: Cause::Decompress, what, bytes: whole, from: Place::Ram, to: Place::Ram, asked, done });
            }
        }
        drop(job.file.take());
        // Before the status entry is written: a title that sees the status finds the buffer's consumer told.
        if let Destination::Buffer(held) = std::mem::replace(&mut job.into, Destination::Title) {
            held.landed(result.is_ok());
        }
        lanes = scheduler.lock();
        lanes.finish(&job, result);
        lanes.count(&job, started);
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    fn count(&mut self, job: &Job, started: std::time::Instant) {
        let (requests, bytes, busy) = &mut self.done;
        *requests += 1;
        *bytes += u64::from(job.request.destination_size);
        pengvin_gpu::splash::loaded(u64::from(job.request.destination_size));
        *busy += started.elapsed();
        if job.request.options & BCPACK != 0 {
            self.bcpack.0 += u64::from(job.request.destination_size);
            self.bcpack.1 += started.elapsed();
        }
        let oldest = self
            .lanes
            .values()
            .filter_map(|l| l.status_submitted.front())
            .map(|at| at.elapsed())
            .max()
            .unwrap_or_default();
        self.batches.oldest_max = self.batches.oldest_max.max(oldest);
        let since = *self.since.get_or_insert(started);
        let elapsed = since.elapsed();
        if elapsed.as_secs() >= 5 {
            let b = std::mem::take(&mut self.batches);
            let waiting: usize = self.lanes.values().map(|l| l.reads.len()).sum();
            let reading = READING.swap(0, Ordering::Relaxed) as f64 / 1e9;
            let staging_allocs = STAGING_ALLOCS.swap(0, Ordering::Relaxed);
            let staging_bytes = STAGING_BYTES.swap(0, Ordering::Relaxed);
            let staging_ns = STAGING_NS.swap(0, Ordering::Relaxed);
            let stage_s = stages::totals();
            tracing::info!(
                requests = *requests,
                mb_per_s = format_args!("{:.1}", *bytes as f64 / elapsed.as_secs_f64() / 1e6),
                busy_workers = format_args!("{:.2}", busy.as_secs_f64() / elapsed.as_secs_f64()),
                reading_workers = format_args!("{:.2}", reading / elapsed.as_secs_f64()),
                zlib_workers = format_args!("{:.2}", stage_s[stages::ZLIB] / elapsed.as_secs_f64()),
                bcpack_decode_workers = format_args!("{:.2}", stage_s[stages::BCPACK] / elapsed.as_secs_f64()),
                landing_workers = format_args!("{:.2}", stage_s[stages::LAND] / elapsed.as_secs_f64()),
                staging_allocations = staging_allocs,
                staging_bytes,
                staging_allocation_ns = staging_ns,
                staging_waits = std::mem::take(&mut self.refused),
                bcpack_mb = self.bcpack.0 / 1_000_000,
                bcpack_workers =
                    format_args!("{:.2}", self.bcpack.1.as_secs_f64() / elapsed.as_secs_f64()),
                waiting,
                batches_submitted = b.submitted,
                batches_completed = b.completed,
                batch_p50_bucket_upper_us = latency_quantile(&b.latency, 0.5),
                batch_p95_bucket_upper_us = latency_quantile(&b.latency, 0.95),
                batch_max_bucket_upper_us = latency_quantile(&b.latency, 1.0),
                oldest_batch_ms = oldest.as_millis() as u64,
                oldest_batch_max_ms = b.oldest_max.as_millis() as u64,
                reads_ahead_of_earlier = b.ahead,
                worker_wakes = b.wakes,
                worker_wakes_taken = b.wakes_taken,
                "dstorage: last {:.1} s",
                elapsed.as_secs_f64()
            );
            self.done = Default::default();
            self.bcpack = Default::default();
            self.since = None;
        }
    }

    fn start(&mut self) -> Option<Job> {
        let busy = || self.lanes.iter().filter(|(_, l)| !l.reads.is_empty());
        let (_, class) = busy().map(|(_, l)| (self.clock[l.class], l.class)).min()?;
        let (_, _, id) = busy()
            .filter(|(_, l)| l.class == class)
            .filter_map(|(&id, l)| Some((l.clock, l.reads.front()?.0, id)))
            .min()?;
        let lane = self.lanes.get_mut(&id)?;
        let staging = staging_bytes(&lane.reads.front()?.1.request);
        if self.staged > 0 && self.staged + staging > self.staging {
            self.starved = true;
            self.refused += 1;
            return None;
        }
        let (
            seq,
            Read {
                request,
                file,
                into,
            },
        ) = lane.reads.pop_front()?;
        lane.running.insert(seq);
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            file,
            staging,
            into,
        })
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            lane.running.remove(&job.seq);
            let earlier_waiting = lane.reads.front().is_some_and(|r| r.0 < job.seq)
                || lane.running.first().is_some_and(|&s| s < job.seq);
            self.batches.ahead += u64::from(earlier_waiting);
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush(&mut self.batches);
        }
    }

    fn submit(&mut self, id: u64) {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        for command in std::mem::take(&mut lane.unsubmitted) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(read) => lane.reads.push_back((seq, read)),
                Command::Status(status) => {
                    lane.statuses.push_back((seq, status));
                    lane.status_submitted.push_back(std::time::Instant::now());
                    self.batches.submitted += 1;
                }
            }
        }
        lane.flush(&mut self.batches);
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            status_submitted: VecDeque::new(),
            running: BTreeSet::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    fn flush(&mut self, batches: &mut BatchStats) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting
                .into_iter()
                .chain(self.running.first().copied())
                .any(|s| s < seq)
            {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            if let Some(at) = self.status_submitted.pop_front() {
                batches.completed += 1;
                batches.latency[latency_bucket(at.elapsed())] += 1;
            }
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
        }
    }
}

/// Staging bytes a request holds while it runs: raw reads go straight to their destination and memory sources need none.
fn staging_bytes(request: &Request) -> u64 {
    let buffered = request.options & (ZLIB | BCPACK | PAGE_DESTINATION) != 0;
    if buffered && request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    }
}

/// Ends a queue: unstarted work is dropped and this waits for running reads (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let Some(lane) = lanes.lanes.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    // Released after the lock: a file's or an array's last reference may go
    // with them.
    let dropped = (
        std::mem::take(&mut lane.unsubmitted),
        std::mem::take(&mut lane.reads),
        std::mem::take(&mut lane.statuses),
    );
    lane.status_submitted.clear();
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
    drop(lanes);
    drop(dropped);
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers.
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

const PAGE: usize = 64 * 1024;

enum Command {
    Read(Read),
    Status(Status),
}

struct Read {
    request: Request,
    file: Option<FileRef>,
    into: Destination,
}

/// A reference on a request's file held until the request ends: the console's last release waits for outstanding I/O, so a title may release a file it just enqueued reads of.
struct FileRef {
    file: *mut Instance<File>,
    destination: usize,
}

impl FileRef {
    /// None unless `execute` reads the source as our file object: other
    /// options name a source that is not one, and `execute` refuses them.
    fn of(request: &Request) -> Option<FileRef> {
        if request.options & !(ZLIB | BCPACK | PAGE_DESTINATION) != 0 || request.source.is_null() {
            return None;
        }
        let file = request.source.cast::<Instance<File>>().cast_mut();
        add_ref_instance(file);
        Some(FileRef {
            file,
            destination: request.destination as usize,
        })
    }
}

impl Drop for FileRef {
    fn drop(&mut self) {
        if release(self.file) != 0 {
            return;
        }
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            let files = OPENED_FILES.lock().unwrap_or_else(|e| e.into_inner());
            let path = files
                .iter()
                .rev()
                .find(|f| f.0 == self.file as usize)
                .map_or("?", |f| f.1.as_str());
            tracing::warn!(
                path,
                destination = format_args!("{:#x}", self.destination),
                "dstorage: the title released a file with a read of it outstanding; the console's last release waits for it, ours does not (first time only)"
            );
        });
    }
}

struct Status {
    array: Array,
    index: u32,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }

}

extern "win64" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let file = FileRef::of(&request);
    let into = destination_of(&request);
    queue(
        this,
        Command::Read(Read {
            request,
            file,
            into,
        }),
    );
}

fn destination_of(request: &Request) -> Destination {
    if request.options & PAGE_DESTINATION != 0 {
        return Destination::Title;
    }
    read_buffers::destination(
        request.destination as usize,
        request.destination_size as usize,
    )
}

extern "win64" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
        }),
    );
}

fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            return;
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        if !lane.unsubmitted.is_empty() && lane.reads.is_empty() && lane.running.is_empty() {
            tracing::warn!(
                queue = id,
                commands = lane.unsubmitted.len(),
                "dstorage: a queue full of commands that are not submitted submits itself"
            );
            lanes.submit(id);
            scheduler.work.notify_all();
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    let Some(lane) = lanes.lanes.get_mut(&id) else {
        return;
    };
    lane.unsubmitted.push(command);
}

/// The title's submit, where its page lists become valid: the pages are mapped just before, also those under addresses without a list.
extern "win64" fn submit(this: QueueRef) {
    let _called = pengvin_probe::span!("the title's DirectStorage Submit");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::debug!(commands = pending, "dstorage: submit");
    lanes.submit(id);
    scheduler.work.notify_all();
}

/// Ends the queue whatever its reference count: unstarted work never completes. The title calls this, not `Release`.
extern "win64" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

fn run(request: &Request, into: &Destination) -> Result<(), HRESULT> {
    match into {
        Destination::Title => execute(request),
        Destination::Buffer(held) => {
            let (at, len) = held.memory();
            execute_into(request, Target::Buffer(at, len))
        }
        Destination::Refused => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    at = format_args!("{:#x}", request.destination as usize),
                    len = request.destination_size,
                    "dstorage: a request's destination is ours but no memory to write; it fails (said once)"
                );
            });
            Err(E_INVALIDARG)
        }
    }
}

#[derive(Clone, Copy)]
enum Target {
    Title,
    Buffer(*mut u8, usize),
}

fn execute(request: &Request) -> Result<(), HRESULT> {
    execute_into(request, Target::Title)
}

fn execute_into(request: &Request, target: Target) -> Result<(), HRESULT> {
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| {
        tracing::warn!(
            options = format_args!("{options:#x}"),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name),
            hr = format_args!("{:#010x}", hr as u32),
            "dstorage: request failed: {why}"
        );
        hr
    };
    if options & !(ZLIB | BCPACK | PAGE_DESTINATION | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        return into_target(request, target, size, |out| {
            read_into(request, out).map(|()| size)
        })
        .map_err(|hr| fail(hr, "copying"));
    }
    let tables = if bc != 0 {
        Some(bcpack_tables()?)
    } else {
        None
    };
    // Ordinary plain-zlib requests may be served from the decoded cache
    // (eligible ones only; anything else, and any miss it cannot complete,
    // falls through to the read-and-inflate path below unchanged).
    if let Some(served) = inflate_cache::serve(request, target, size) {
        return served.map_err(|hr| fail(hr, "zlib cache"));
    }
    let memory = options & MEMORY_SOURCE != 0;
    let read_len = if memory { 0 } else { request.source_size as usize };
    buffers::with(&buffers::SOURCE, read_len, |read| {
        let source = read_source(request, read).map_err(|hr| fail(hr, "reading the source"))?;
        // The console's order: zlib first, then BCPack.
        let packed_len = if bc != 0 && options & ZLIB != 0 {
            request.intermediate_size as usize
        } else {
            0
        };
        buffers::with(&buffers::PACKED, packed_len, |packed| {
            let source = if packed_len != 0 {
                let n = inflate(source, packed).map_err(|hr| fail(hr, "zlib"))?;
                &packed[..n]
            } else {
                source
            };
            into_target(request, target, size, |out| {
                let n = match tables {
                    Some(tables) => stages::timed(stages::BCPACK, || {
                        bcpack::decode(bc, source, out, tables)
                    })
                    .map(|()| out.len())
                        .map_err(|e| fail(INVALID_DATA, &e.to_string()))?,
                    None => {
                        let n = inflate(source, out).map_err(|hr| fail(hr, "zlib"))?;
                        // It did not give the title the bytes it asked for: the rest of the destination would be whatever was there.
                        if n < out.len() {
                            return Err(fail(
                                INVALID_DATA,
                                "zlib: the stream ended before the destination was full",
                            ));
                        }
                        n
                    }
                };
                Ok(n)
            })
        })
    })?;
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(())
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream ending short of `out` returns what it wrote, and [`execute`] fails it.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    stages::timed(stages::ZLIB, || inflate_into(source, out))
}

/// Whether `libdeflate` is used for whole-buffer zlib decompression (default
/// on; set `PENGVIN_INFLATE=zlib` to fall back to `zlib-rs`).
fn use_libdeflate() -> bool {
    static USE: OnceLock<bool> = OnceLock::new();
    *USE.get_or_init(|| {
        let on = !matches!(
            std::env::var("PENGVIN_INFLATE").as_deref().map(str::trim),
            Ok("zlib" | "zlib-rs" | "0")
        );
        if on {
            tracing::info!("dstorage: zlib streams inflated with libdeflate (set PENGVIN_INFLATE=zlib for zlib-rs)");
        }
        on
    })
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    if use_libdeflate() {
        return inflate_libdeflate(source, out);
    }
    inflate_zlib(source, out).map_err(|_| INVALID_DATA)
}

fn inflate_libdeflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        // `libdeflater::Decompressor::new` is infallible here, so the `None`
        // arm is defensive parity with upstream's alloc-fail fallback: if
        // the slot is ever empty, zlib-rs takes the stream instead.
        static DECOMPRESSOR: std::cell::RefCell<Option<libdeflater::Decompressor>> =
            std::cell::RefCell::new(Some(libdeflater::Decompressor::new()));
    }
    DECOMPRESSOR.with_borrow_mut(|slot| {
        let Some(d) = slot.as_mut() else {
            return inflate_zlib(source, out).map_err(|_| INVALID_DATA);
        };
        d.zlib_decompress(source, out).map_err(|e| {
            tracing::debug!(?e, "dstorage: zlib stream");
            INVALID_DATA
        })
    })
}

fn inflate_zlib(source: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(state.error_message().unwrap_or(match other {
                    Ok(zlib_rs::Status::BufError) => "incomplete stream or insufficient output space",
                    Ok(zlib_rs::Status::StreamEnd) => "output exceeds destination",
                    Err(error) => error.as_str(),
                    _ => "zlib stream did not end",
                }))
            }
        }
    })
}

/// The BCPack constant tables, parsed once. If they do not parse every BCPack request fails (one warning, then debug).
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why} (more at debug)");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::debug!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

#[cfg(not(test))]
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

#[cfg(test)]
static BCPACK_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

#[cfg(test)]
fn use_bcpack_tables(dir: std::path::PathBuf) {
    let _ = BCPACK_DIR.set(dir);
}

#[cfg(test)]
fn load_bcpack_tables() -> Result<Tables, String> {
    let dir = BCPACK_DIR
        .get()
        .ok_or("no folder set for the test tables")?;
    let bytes = std::fs::read(dir.join("tables.bin")).map_err(|e| e.to_string())?;
    Tables::parse(&bytes).map_err(|e| e.to_string())
}

fn read_source<'a>(request: &Request, read: &'a mut [u8]) -> Result<&'a [u8], HRESULT> {
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        return Ok(unsafe { std::slice::from_raw_parts(request.source.cast(), size) });
    }
    read_into(request, read)?;
    Ok(read)
}

static READING: AtomicU64 = AtomicU64::new(0);

mod stages {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) const READ: usize = 0;
    pub(super) const ZLIB: usize = 1;
    pub(super) const BCPACK: usize = 2;
    pub(super) const LAND: usize = 3;

    static TOTAL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

    pub(super) fn add(stage: usize, ns: u64) {
        TOTAL[stage].fetch_add(ns, Ordering::Relaxed);
    }

    pub(super) fn timed<T>(stage: usize, f: impl FnOnce() -> T) -> T {
        let started = std::time::Instant::now();
        let out = f();
        add(stage, started.elapsed().as_nanos() as u64);
        out
    }

    pub(super) fn totals() -> [f64; 4] {
        TOTAL.each_ref().map(|t| t.swap(0, Ordering::Relaxed) as f64 / 1e9)
    }
}

static STAGING_ALLOCS: AtomicU64 = AtomicU64::new(0);
static STAGING_BYTES: AtomicU64 = AtomicU64::new(0);
static STAGING_NS: AtomicU64 = AtomicU64::new(0);

/// Each worker's buffers are kept from one request to the next and not zeroed again: bytes past what a request writes are an earlier request's, and nothing lands them.
/// Over `CAP` they are allocated per request: the knee of the faults left against what the kept buffers hold (8 workers × 3 × `CAP`).
mod buffers {
    use std::cell::RefCell;
    use std::thread::LocalKey;

    pub(super) const CAP: usize = 4 << 20;

    thread_local! {
        pub(super) static SOURCE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        pub(super) static PACKED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        pub(super) static STAGING: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn with<R>(
        kept: &'static LocalKey<RefCell<Vec<u8>>>,
        len: usize,
        f: impl FnOnce(&mut [u8]) -> R,
    ) -> R {
        if len > CAP {
            return f(&mut super::zeroed_staging(len));
        }
        kept.with_borrow_mut(|buf| {
            if buf.len() < len {
                *buf = super::zeroed_staging(len);
            }
            f(&mut buf[..len])
        })
    }
}

fn zeroed_staging(len: usize) -> Vec<u8> {
    let started = std::time::Instant::now();
    let data = vec![0; len];
    STAGING_ALLOCS.fetch_add(1, Ordering::Relaxed);
    STAGING_BYTES.fetch_add(len as u64, Ordering::Relaxed);
    STAGING_NS.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    data
}

fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.source.is_null() {
        return Err(E_INVALIDARG);
    }
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe {
            std::slice::from_raw_parts(request.source.cast(), out.len())
        });
        return Ok(());
    }
    if request.offset.checked_add(out.len() as u64).is_none() {
        return Err(END_OF_FILE);
    }
    // SAFETY: a file object we created; the request holds a reference.
    let files = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .files;
    let started = std::time::Instant::now();
    let mut done = 0;
    let result = loop {
        if done == out.len() {
            break Ok(());
        }
        match files.read_at(&mut out[done..], request.offset + done as u64) {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => done += n,
            Err(error) => {
                tracing::warn!(
                    %error,
                    offset = request.offset,
                    size = out.len(),
                    done,
                    "dstorage: a read of the file failed"
                );
                break Err(from_win32(&error));
            }
        }
    };
    READING.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    stages::add(stages::READ, started.elapsed().as_nanos() as u64);
    result
}

fn into_target(
    request: &Request,
    target: Target,
    len: usize,
    fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    match target {
        Target::Title => into_destination(request, len, fill),
        Target::Buffer(at, room) => into_buffer(at, room, len, fill),
    }
}

/// Runs `fill` in place on a read buffer's memory: nothing is told (no texture or page record). A request larger than the hold's memory fails, writing nothing.
fn into_buffer(
    at: *mut u8,
    room: usize,
    len: usize,
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    if at.is_null() || len > room {
        return Err(E_INVALIDARG);
    }
    // SAFETY: the request's hold keeps `room` bytes at `at` writable, and written by nothing
    // else, until it has landed or is dropped (`read_buffers::Held`); `len <= room`.
    let out = unsafe { std::slice::from_raw_parts_mut(at, len) };
    let n = fill(out)?;
    if n > len {
        return Err(E_INVALIDARG);
    }
    Ok(())
}

fn into_destination(
    request: &Request,
    len: usize,
    fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    buffers::with(&buffers::STAGING, len, |data| land(request, len, data, fill))
}

fn land(
    request: &Request,
    len: usize,
    data: &mut [u8],
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    if request.options & PAGE_DESTINATION == 0 {
        let at = request.destination as usize;
        let n = fill(data)?;
        if n > len {
            return Err(E_INVALIDARG);
        }
        let landed = stages::timed(stages::LAND, || {
            let landed = pengvin_gpu::texture_write(at as u64, &data[..n]);
            #[cfg(test)]
            if landed {
                tests::landed_in_title(at, n);
            }
            landed
        });
        if !landed {
            tracing::warn!(at = format_args!("{at:#x}"), len, "dstorage: a destination's pages were unmapped during the write; its request fails");
            return Err(E_INVALIDARG);
        }
        return Ok(());
    }
    let offset = (request.page_offset & 0xffff) as usize;
    let list = request.destination.cast();
    let mut pages = page_list(list, offset, len);
    let n = fill(data)?;
    if n > len {
        return Err(E_INVALIDARG);
    }
    // The list may change. Keep every backing we wrote until the last possible landing.
    let mut backing = Vec::new();
    for _ in 0..3 {
        stages::timed(stages::LAND, || into_pages(&pages, offset, &data[..n], &mut backing))?;
        let now = read_list(list, offset, len);
        if now == pages || !super::xmem::pages_known(&now, offset, len) {
            break;
        }
        tracing::warn!(
            list = format_args!("{list:p}"),
            offset,
            len,
            first = pages.first(),
            first_now = now.first(),
            "dstorage: a destination's page list changed during the write; written to its new pages too"
        );
        pages = now;
    }
    Ok(())
}

fn into_pages(
    pages: &[usize],
    offset: usize,
    data: &[u8],
    backing: &mut Vec<super::xmem::PhysicalWrite>,
) -> Result<(), HRESULT> {
    let n = data.len();
    let retries = 12;
    let mut tries = 0;
    let mut held = super::xmem::PhysicalWrite::resolve(pages, offset, n);
    let mut written = held.as_ref().is_some_and(|hold| hold.copy(data));
    while !written && tries < retries {
        std::thread::sleep(std::time::Duration::from_millis(
            (2u64 << tries.min(6)).min(128),
        ));
        tries += 1;
        if held.is_none() {
            held = super::xmem::PhysicalWrite::resolve(pages, offset, n);
        }
        written = held.as_ref().is_some_and(|hold| hold.copy(data));
    }
    // A failed copy may already have written an earlier run. Hold it through
    // the end of landing as well.
    backing.extend(held);
    if !written {
        let known = super::xmem::pages_known(pages, offset, n);
        tracing::warn!(
            known,
            offset,
            len = n,
            pages = pages.len(),
            last_error = std::io::Error::last_os_error().raw_os_error(),
            "dstorage: a destination's physical pages could not be written (unknown page or a host failure); its request fails"
        );
        return Err(E_INVALIDARG);
    }
    if tries > 0 {
        tracing::info!(offset, len = n, tries, "dstorage: a destination's physical pages written after a retry");
    }
    tell_landed(pages, offset, n);
    Ok(())
}

fn shown_landing(pages: &[usize], offset: usize, n: usize) -> Vec<(Option<u64>, Vec<(usize, usize)>)> {
    let first = offset / PAGE;
    let end = offset + n;
    let ids = super::xmem::page_ids(pages);
    pages
        .iter()
        .enumerate()
        .take(end.div_ceil(PAGE))
        .skip(first)
        .map(|(i, &page)| {
            let lo = (i * PAGE).max(offset);
            let hi = ((i + 1) * PAGE).min(end);
            (ids[i], super::xmem::shown_at(std::slice::from_ref(&page), lo - i * PAGE, hi - lo))
        })
        .collect()
}

fn tell_landed(pages: &[usize], offset: usize, n: usize) {
    for (id, shown) in shown_landing(pages, offset, n) {
        for &(at, bytes) in &shown {
            if pengvin_gpu::texture_held(at as u64, bytes as u64) {
                pengvin_gpu::texture_rewritten(at as u64, bytes as u64);
            }
        }
        if let Some(id) = id {
            pengvin_gpu::texture_page_landed(id, &shown);
        }
    }
}

fn read_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    (0..(offset + len).div_ceil(PAGE))
        // SAFETY: the title passes a page number per 64 KiB of
        // destination, which holds at least `len` bytes from `offset`;
        // it may be writing them.
        .map(|i| unsafe { list.add(i).read_volatile() })
        .collect()
}

/// The request's page numbers: part of the title's own page table, valid here because the title fills it in at submit. A page the title does not own is read again for up to 1.5 s, then used as it is.
fn page_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    let mut pages = read_list(list, offset, len);
    if super::xmem::pages_known(&pages, offset, len) {
        return pages;
    }
    // Timed from here: what took long before was the lock on the page table
    // (which the title's mapping calls hold), not the list.
    let started = std::time::Instant::now();
    let mut known = false;
    while !known && started.elapsed().as_millis() < 1500 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        pages = read_list(list, offset, len);
        known = super::xmem::pages_known(&pages, offset, len);
    }
    tracing::warn!(
        ms = started.elapsed().as_millis() as u64,
        known,
        "dstorage: a destination's page list was not filled in yet"
    );
    pages
}

/// Slots by the 2020 order, which the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
static QUEUE_VTABLE: Methods<12> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::modules::xgameruntime::method;

    fn call<F: Copy>(object: *mut c_void, slot: usize) -> F {
        // SAFETY: every object here starts with the runtime header.
        method(unsafe { &*object.cast::<Object>() }, slot)
    }

    fn factory() -> *mut c_void {
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        factory
    }

    fn open(path: &std::path::Path) -> *mut c_void {
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
        let open: extern "win64" fn(*mut c_void, *const u16, *const Guid, Out) -> HRESULT =
            call(factory(), 0x20);
        let mut file = std::ptr::null_mut();
        assert_eq!(
            open(factory(), wide.as_ptr(), std::ptr::null(), &mut file),
            S_OK
        );
        file
    }

    fn status_array(capacity: u32) -> *mut c_void {
        let create: extern "win64" fn(
            *mut c_void,
            u32,
            *const c_char,
            *const Guid,
            Out,
        ) -> HRESULT = call(factory(), 0x28);
        let mut array = std::ptr::null_mut();
        let name = c"test".as_ptr();
        assert_eq!(
            create(factory(), capacity, name, std::ptr::null(), &mut array),
            S_OK
        );
        array
    }

    fn new_queue(source_type: u64) -> *mut c_void {
        let create: extern "win64" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type,
            capacity: 0x80,
            priority: 0,
            name: c"test".as_ptr(),
            unknown: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        queue
    }

    fn request(
        options: u64,
        destination: *mut c_void,
        destination_size: usize,
        source: *const c_void,
        offset: u64,
        source_size: usize,
    ) -> Request {
        Request {
            options,
            destination,
            page_offset: 0,
            destination_size: destination_size as u32,
            source,
            offset,
            source_size: source_size as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn enqueue(queue: *mut c_void, request: &Request) {
        let f: extern "win64" fn(*mut c_void, *const Request) = call(queue, 0x18);
        f(queue, request);
    }

    fn enqueue_status(queue: *mut c_void, array: *mut c_void, index: u32) {
        let f: extern "win64" fn(*mut c_void, *mut c_void, u32) = call(queue, 0x20);
        f(queue, array, index);
    }

    fn void(object: *mut c_void, slot: usize) {
        let f: extern "win64" fn(*mut c_void) = call(object, slot);
        f(object);
    }

    fn result(array: *mut c_void, index: u32) -> HRESULT {
        let f: extern "win64" fn(*mut c_void, u32) -> HRESULT = call(array, 0x20);
        f(array, index)
    }

    fn wait(array: *mut c_void, index: u32) -> HRESULT {
        let done: extern "win64" fn(*mut c_void, u32) -> bool = call(array, 0x18);
        let start = Instant::now();
        while !done(array, index) {
            assert!(start.elapsed() < Duration::from_secs(10), "never completed");
            std::thread::sleep(Duration::from_millis(1));
        }
        result(array, index)
    }

    fn queue_id(queue: *mut c_void) -> u64 {
        // SAFETY: a queue the test created and has not released.
        unsafe { &*queue.cast::<Instance<Queue>>() }.state.id
    }

    /// The commands a queue still holds back and those it has submitted, or `None` once it is gone.
    fn held_and_submitted(id: u64) -> Option<(usize, usize)> {
        let lanes = scheduler().unwrap().lock();
        let lane = lanes.lanes.get(&id)?;
        Some((lane.unsubmitted.len(), lane.reads.len() + lane.statuses.len() + lane.running.len()))
    }

    fn file_with(bytes: &[u8]) -> (tempfile::TempDir, *mut c_void) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, bytes).unwrap();
        let file = open(&path);
        (dir, file)
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn request_layout_is_the_titles() {
        assert_eq!(size_of::<Request>(), 0x48);
        assert_eq!(std::mem::offset_of!(Request, destination_size), 0x18);
        assert_eq!(std::mem::offset_of!(Request, source), 0x20);
        assert_eq!(std::mem::offset_of!(Request, source_size), 0x30);
        assert_eq!(std::mem::offset_of!(Request, name), 0x40);
        assert_eq!(std::mem::offset_of!(QueueDesc, unknown), 0x18);
    }

    fn compress_zlib(plain: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(plain.len())];
        let (packed, rc) = zlib_rs::compress_slice(&mut buf, plain, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        packed.to_vec()
    }

    #[test]
    fn raw_and_zlib_reads_from_a_file() {
        let plain = pattern(300_000);
        let packed = compress_zlib(&plain);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));

        let mut raw = vec![0u8; 1000];
        let mut inflated = vec![0u8; plain.len()];
        let at = |b: &mut Vec<u8>| b.as_mut_ptr().cast();
        enqueue(queue, &request(0, at(&mut raw), 1000, file, 5000, 1000));
        let offset = plain.len() as u64;
        let zlib = request(
            ZLIB,
            at(&mut inflated),
            plain.len(),
            file,
            offset,
            packed.len(),
        );
        enqueue(queue, &zlib);
        enqueue_status(queue, array, 0);
        assert_eq!(result(array, 0), E_PENDING, "pending until done");
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(raw, plain[5000..6000]);
        assert_eq!(inflated, plain);
        void(queue, 0x40);
    }

    #[test]
    fn memory_sources_inflate_too() {
        let plain = pattern(70_000);
        let packed = compress_zlib(&plain);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut out = vec![0u8; plain.len()];
        let options = ZLIB | MEMORY_SOURCE;
        let r = request(
            options,
            out.as_mut_ptr().cast(),
            out.len(),
            packed.as_ptr().cast(),
            0,
            packed.len(),
        );
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, plain);
    }

    #[test]
    fn statuses_complete_in_order_with_the_first_failure() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(3));
        let mut buffers = [[0u8; 16]; 5];
        let [failed, failed_too, out, other, bcpack] =
            buffers.each_mut().map(|b| b.as_mut_ptr().cast());

        enqueue(queue, &request(0, failed, 16, file, 4090, 16));
        enqueue(queue, &request(ZLIB, failed_too, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        enqueue(queue, &request(0, other, 16, file, 0, 16));
        enqueue(queue, &request(0, out, 16, file, 100, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        with_test_tables();
        enqueue(queue, &request(7 << 1, bcpack, 16, file, 0, 0));
        enqueue_status(queue, array, 2);
        void(queue, 0x30);

        assert_eq!(wait(array, 2), INVALID_DATA);
        assert_eq!(result(array, 0), END_OF_FILE);
        assert_eq!(result(array, 1), S_OK);
        assert_eq!(buffers[2], contents[100..116]);
        assert_eq!(buffers[3], contents[..16]);
    }

    #[test]
    fn a_full_queue_submits_itself() {
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "win64" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4,
            priority: 1,
            name: c"small".as_ptr(),
            unknown: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut outs = [[0u8; 16]; 4];
        for out in &mut outs[..2] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        enqueue_status(queue, array, 0);
        assert_eq!(held_and_submitted(queue_id(queue)), Some((3, 0)), "three of four: not submitted");
        assert_eq!(result(array, 0), E_PENDING);
        for out in &mut outs[2..] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        assert_eq!(wait(array, 0), S_OK);
        void(queue, 0x40);
        assert!(outs[..2].iter().all(|out| out[..] == pattern(64)[8..24]));
    }

    #[test]
    fn read_into_checks_bounds_and_pointers() {
        let plain = pattern(4096);
        let (_dir, file) = file_with(&plain);
        let mut out = vec![0u8; plain.len()];

        let past_eof = request(0, out.as_mut_ptr().cast(), plain.len(), file, 2048, plain.len());
        assert_eq!(execute(&past_eof), Err(END_OF_FILE));

        let overflow = request(0, out.as_mut_ptr().cast(), 16, file, u64::MAX, 16);
        assert_eq!(read_into(&overflow, &mut out[..16]), Err(END_OF_FILE));

        let null_src = request(0, out.as_mut_ptr().cast(), 16, std::ptr::null(), 0, 16);
        assert_eq!(read_into(&null_src, &mut out[..16]), Err(E_INVALIDARG));
        assert_eq!(execute(&null_src), Err(E_INVALIDARG));

        let ok = request(0, out.as_mut_ptr().cast(), plain.len(), file, 0, plain.len());
        assert_eq!(execute(&ok), Ok(()));
        assert_eq!(out, plain);
    }

    #[test]
    fn a_file_reads_the_same_through_every_handle() {
        let plain = pattern(300_001);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, &plain).unwrap();
        let file = Files::new(std::fs::File::open(&path).unwrap());
        for (at, len) in [
            (0, 4096),
            (1, 100),
            (4095, 2),
            (8192, 200_000),
            (12_345, 250_000),
            (299_990, 11),
            (300_000, 1),
        ] {
            let mut out = vec![0u8; len];
            let mut done = 0;
            while done < len {
                let n = file.read_at(&mut out[done..], (at + done) as u64).unwrap();
                assert_ne!(n, 0, "{at} {len}");
                done += n;
            }
            assert!(out == plain[at..at + len], "{at} {len}");
        }
        let mut out = [0u8; 16];
        assert_eq!(file.read_at(&mut out, 299_999).unwrap(), 2);
        assert_eq!(file.read_at(&mut out, 300_001).unwrap(), 0);
        assert_eq!(file.read_at(&mut out, 400_000).unwrap(), 0);
    }

    fn lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            done: Default::default(),
            refused: 0,
            bcpack: Default::default(),
            since: None,
            batches: BatchStats::default(),
        }
    }

    fn read(lanes: &mut Lanes, id: u64, options: u64, size: u32) {
        let mut r = request(options, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
        (r.destination_size, r.source_size) = (size, size);
        let lane = lanes.lanes.get_mut(&id).unwrap();
        lane.unsubmitted
            .push(Command::Read(Read {
                request: r,
                file: None,
                into: Destination::Title,
            }));
    }

    #[test]
    fn a_status_waits_for_every_earlier_read() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        let status = |index| {
            add_ref_instance(array);
            Command::Status(Status {
                array,
                index,
            })
        };
        read(&mut l, 0, 0, 16);
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(0));
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(1));
        // SAFETY: an array we created.
        for entry in unsafe { &(*array).state.entries }.iter() {
            entry.store(E_PENDING, Ordering::Release);
        }
        l.submit(0);
        let jobs: Vec<Job> = (0..3).map(|_| l.start().unwrap()).collect();
        l.finish(&jobs[2], Ok(()));
        l.finish(&jobs[0], Ok(()));
        let results = || (result(array.cast(), 0), result(array.cast(), 1));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(&jobs[1], Err(INVALID_DATA));
        assert_eq!(results(), (INVALID_DATA, S_OK));
    }

    #[test]
    fn zlib_then_bcpack() {
        with_test_tables();
        let packed = compress_zlib(&BC4_STREAM);
        let (_dir, file) = file_with(&packed);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        let options = ZLIB | 4 << 1;
        let mut r = request(options, out.as_mut_ptr().cast(), 16, file, 0, packed.len());
        r.intermediate_size = BC4_STREAM.len() as u32;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn zlib_then_bcpack_bc2() {
        with_test_tables();
        let packed = compress_zlib(&BC2_STREAM);
        let (_dir, file) = file_with(&packed);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 32];
        let options = ZLIB | 2 << 1;
        let mut r = request(options, out.as_mut_ptr().cast(), 32, file, 0, packed.len());
        r.intermediate_size = BC2_STREAM.len() as u32;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, BC2_BLOCKS);
    }

    const BC2_STREAM: [u8; 125] = [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05,
        0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x02, 0x02, 0x01, 0x40, 0x80, 0xc0, 0xf0, 0xb0, 0x03, 0x03, 0x23, 0x62, 0xa2,
        0xe2, 0xd2, 0x92, 0x03, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x05, 0x05, 0x05, 0x06, 0x05, 0x07, 0x07, 0x01, 0x01, 0x10, 0x01, 0x10,
        0x01, 0x01, 0x00, 0x00, 0x08, 0x01, 0x08, 0x00, 0x00, 0x70, 0x30, 0x00, 0x00, 0x00, 0x01,
        0x03, 0x52, 0x12, 0x09, 0x02, 0x09, 0x02, 0x04, 0x01, 0x01, 0x33, 0x04, 0x33, 0x02, 0x02,
        0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x05, 0x09, 0x05, 0x02, 0x02,
        0x11, 0x00, 0x00, 0x00, 0x00,
    ];

    const BC2_BLOCKS: [u8; 32] = [
        0x98, 0xba, 0xdc, 0xfe, 0x10, 0x32, 0x54, 0x76, 0x00, 0x00, 0x00, 0x00, 0xf5, 0xf5, 0x50,
        0x00, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff,
        0xff, 0xff,
    ];

    fn with_test_tables() {
        static DIR: OnceLock<()> = OnceLock::new();
        DIR.get_or_init(|| {
            let mut t = Vec::new();
            for m in 0..128 {
                let g = m / 16;
                for b in 0..9 {
                    let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                    t.extend_from_slice(&f.to_le_bytes());
                }
            }
            t.extend([0; 256 + 64 + 256]);
            t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4));
            t.resize(bcpack::TABLES_SIZE, 0);
            let dir = tempfile::tempdir().unwrap().keep();
            std::fs::write(dir.join("tables.bin"), t).unwrap();
            use_bcpack_tables(dir);
        });
    }

    const BC4_STREAM: [u8; 88] = [
        0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 4, 4, 4, 4, 1, 1, 1, 1, 0x10, 0x10, 0x10, 0x10, 2, 1,
        0, 0, 0, 0, 0, 0, 0, 0, 0x14, 5, 0x20, 0x68, 0xb0, 0xf8, 3, 3, 2, 2, 0x24, 0x24, 0x24,
        0x24, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 0x10, 0x10, 0x10, 0x10, 0, 0, 0, 0,
        0x20, 0x68, 0xb0, 0xf8, 0x24, 0x24, 0x24, 0x24, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    fn bc4_blocks() -> [u8; 16] {
        let code = [0u64, 2, 3, 4, 5, 6, 7, 1];
        let block = |e0: u64, e1: u64, add: usize| {
            let bits = (0..16).fold(0, |a, p| a | code[(p + add) & 7] << (16 + 3 * p));
            (e0 | e1 << 8 | bits).to_le_bytes()
        };
        let mut out = [0; 16];
        out[..8].copy_from_slice(&block(138, 125, 0));
        out[8..].copy_from_slice(&block(139, 126, 1));
        out
    }

    #[test]
    fn bcpack_requests_unpack_into_the_destination() {
        with_test_tables();
        let mut contents = pattern(100);
        contents.extend_from_slice(&BC4_STREAM);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(
            queue,
            &request(4 << 1, out.as_mut_ptr().cast(), 16, file, 100, 88),
        );
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn kept_buffers_land_only_what_the_request_wrote() {
        with_test_tables();
        let long = pattern(300_000);
        let short = vec![7u8; 1000];
        let over = pattern(buffers::CAP + 4096);
        let (packed_long, packed_short) = (compress_zlib(&long), compress_zlib(&short));
        let packed_over = compress_zlib(&over);
        let mut contents = packed_long.clone();
        let at_short = contents.len() as u64;
        contents.extend_from_slice(&packed_short);
        let at_bad = contents.len() as u64;
        contents.extend_from_slice(&[0xff; 64]);
        let at_bc4 = contents.len() as u64;
        contents.extend_from_slice(&BC4_STREAM);
        let at_over = contents.len() as u64;
        contents.extend_from_slice(&packed_over);
        let (_dir, file) = file_with(&contents);

        let mut first = vec![0u8; long.len()];
        let r = request(ZLIB, first.as_mut_ptr().cast(), long.len(), file, 0, packed_long.len());
        assert_eq!(execute(&r), Ok(()));
        assert_eq!(first, long, "fills this worker's staging buffer");

        let mut out = vec![0xeeu8; 200_000];
        let n = packed_short.len();
        let r = request(ZLIB, out.as_mut_ptr().cast(), out.len(), file, at_short, n);
        assert_eq!(execute(&r), Err(INVALID_DATA), "a short stream fails");
        assert!(out.iter().all(|&b| b == 0xee), "a short stream lands nothing");

        let mut out = vec![0xeeu8; 200_000];
        let r = request(ZLIB, out.as_mut_ptr().cast(), out.len(), file, at_bad, 64);
        assert_eq!(execute(&r), Err(INVALID_DATA), "with the error a short one has");
        assert!(out.iter().all(|&b| b == 0xee), "a failed stream lands nothing");

        let mut out = [0u8; 16];
        let r = request(4 << 1, out.as_mut_ptr().cast(), 16, file, at_bc4, 88);
        assert_eq!(execute(&r), Ok(()));
        assert_eq!(out, bc4_blocks(), "BCPack writes every byte of a dirty buffer");

        let mut out = vec![0u8; over.len()];
        let r = request(ZLIB, out.as_mut_ptr().cast(), out.len(), file, at_over, packed_over.len());
        assert_eq!(execute(&r), Ok(()));
        assert!(out == over, "over the cap");
    }

    #[test]
    fn zlib_inflate_handles_short_exact_empty_and_bad_streams() {
        let plain = pattern(65_537);
        let packed = compress_zlib(&plain);

        let mut exact = vec![0u8; plain.len()];
        assert_eq!(inflate(&packed, &mut exact), Ok(plain.len()));
        assert_eq!(exact, plain);

        let mut larger = vec![0xAA; plain.len() + 64];
        assert_eq!(
            inflate(&packed, &mut larger[..plain.len() + 32]),
            Ok(plain.len())
        );
        assert_eq!(&larger[..plain.len()], &plain[..]);
        assert!(larger[plain.len() + 32..].iter().all(|&b| b == 0xAA));

        let empty = compress_zlib(&[]);
        assert_eq!(inflate(&empty, &mut []), Ok(0));
        let mut scratch = [0x55u8; 4];
        assert_eq!(inflate(&empty, &mut scratch), Ok(0));

        let mut small = vec![0u8; plain.len() - 1];
        assert_eq!(inflate(&packed, &mut small), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut []), Err(INVALID_DATA));

        let mut out = vec![0u8; plain.len()];
        assert_eq!(
            inflate(&packed[..packed.len() - 1], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(
            inflate(&packed[..packed.len() / 2], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(inflate(&[], &mut out), Err(INVALID_DATA));

        let mut bad_adler = packed.clone();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert_eq!(inflate(&bad_adler, &mut out), Err(INVALID_DATA));

        let mut bad_body = packed.clone();
        bad_body[2] ^= 0xFF;
        assert_eq!(inflate(&bad_body, &mut out), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut out), Ok(plain.len()));
        assert_eq!(out, plain);
    }

    use std::sync::Arc;
    use std::sync::atomic::AtomicU8;

    use read_buffers::{Held, ReadBuffers};

    static LANDED_IN_TITLE: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

    pub(super) fn landed_in_title(at: usize, n: usize) {
        LANDED_IN_TITLE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((at, n));
    }

    fn title_landings(at: usize, len: usize) -> Vec<(usize, usize)> {
        let landed = LANDED_IN_TITLE.lock().unwrap_or_else(|e| e.into_inner());
        landed
            .iter()
            .filter(|&&(a, _)| (at..at + len).contains(&a))
            .copied()
            .collect()
    }

    fn forget(at: usize, len: usize) {
        let ours = |a: &usize| (at..at + len).contains(a);
        lock(&TEST_BUFFERS.told).retain(|t| match t {
            Told::Landed { at: a, .. } | Told::Dropped { at: a, .. } => !ours(a),
        });
        lock(&TEST_BUFFERS.asked).retain(|(a, _)| !ours(a));
        LANDED_IN_TITLE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(a, _)| !ours(a));
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Told {
        Landed {
            at: usize,
            from: usize,
            len: usize,
            ok: bool,
            bytes: Vec<u8>,
        },
        Dropped {
            at: usize,
            from: usize,
        },
    }

    struct TestBuffers {
        buffers: Mutex<Vec<(usize, Arc<[AtomicU8]>)>>,
        asked: Mutex<Vec<(usize, usize)>>,
        told: Mutex<Vec<Told>>,
    }

    static TEST_BUFFERS: TestBuffers = TestBuffers {
        buffers: Mutex::new(Vec::new()),
        asked: Mutex::new(Vec::new()),
        told: Mutex::new(Vec::new()),
    };

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    impl ReadBuffers for TestBuffers {
        fn destination(&self, at: usize, len: usize) -> Destination {
            lock(&self.asked).push((at, len));
            let end = at + len;
            for (start, memory) in lock(&self.buffers).iter() {
                let stop = start + memory.len();
                if *start <= at && end <= stop {
                    return Destination::Buffer(Box::new(TestHold {
                        at: *start,
                        memory: memory.clone(),
                        from: at - start,
                        len,
                        landed: false,
                    }));
                }
                if at < stop && *start < end {
                    return Destination::Refused;
                }
            }
            Destination::Title
        }
    }

    struct TestHold {
        at: usize,
        memory: Arc<[AtomicU8]>,
        from: usize,
        len: usize,
        landed: bool,
    }

    // SAFETY: the hold's bytes are its own `Arc`'s, interior mutable, and only its request writes
    // them while the test runs.
    unsafe impl Held for TestHold {
        fn memory(&self) -> (*mut u8, usize) {
            (
                self.memory[self.from..].as_ptr().cast::<u8>().cast_mut(),
                self.len,
            )
        }

        fn landed(mut self: Box<Self>, ok: bool) {
            self.landed = true;
            let bytes = self.memory[self.from..self.from + self.len]
                .iter()
                .map(|b| b.load(Ordering::Relaxed))
                .collect();
            let (at, from, len) = (self.at, self.from, self.len);
            lock(&TEST_BUFFERS.told).push(Told::Landed {
                at,
                from,
                len,
                ok,
                bytes,
            });
        }
    }

    impl Drop for TestHold {
        fn drop(&mut self) {
            if !self.landed {
                lock(&TEST_BUFFERS.told).push(Told::Dropped {
                    at: self.at,
                    from: self.from,
                });
            }
        }
    }

    struct Registered {
        at: usize,
        memory: std::sync::Weak<[AtomicU8]>,
    }

    impl Registered {
        fn new(title: &mut [u8], len: usize) -> Registered {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| assert!(read_buffers::register(&TEST_BUFFERS)));
            let at = title.as_mut_ptr() as usize;
            let memory: Arc<[AtomicU8]> = (0..len).map(|_| AtomicU8::new(0)).collect();
            let weak = Arc::downgrade(&memory);
            forget(at, title.len());
            lock(&TEST_BUFFERS.buffers).push((at, memory));
            Registered { at, memory: weak }
        }

        fn bytes(&self) -> Vec<u8> {
            self.memory.upgrade().map_or_else(Vec::new, |m| {
                m.iter().map(|b| b.load(Ordering::Relaxed)).collect()
            })
        }

        fn release(&self) {
            lock(&TEST_BUFFERS.buffers).retain(|(at, _)| *at != self.at);
        }

        fn told(&self) -> Vec<Told> {
            let at = self.at;
            lock(&TEST_BUFFERS.told)
                .iter()
                .filter(|t| matches!(t, Told::Landed { at: a, .. } | Told::Dropped { at: a, .. } if *a == at))
                .cloned()
                .collect()
        }
    }

    impl Drop for Registered {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[test]
    fn a_request_into_a_read_buffer_lands_there_not_in_title_memory() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let mut title = vec![0xaa_u8; 4096];
        let buffer = Registered::new(&mut title, 4096);
        let (queue, array) = (new_queue(0), status_array(1));
        enqueue(
            queue,
            &request(0, title.as_mut_ptr().cast(), 4096, file, 0, 4096),
        );
        assert!(
            lock(&TEST_BUFFERS.asked).contains(&(buffer.at, 4096)),
            "asked at the enqueue"
        );
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        let landed = Told::Landed {
            at: buffer.at,
            from: 0,
            len: 4096,
            ok: true,
            bytes: contents.clone(),
        };
        assert_eq!(buffer.told(), [landed], "told once, before the status");
        assert_eq!(buffer.bytes(), contents, "in the buffer's memory");
        assert!(title.iter().all(|&b| b == 0xaa), "title memory untouched");
        assert_eq!(
            title_landings(buffer.at, 4096),
            [],
            "nothing landed in title memory"
        );
        void(queue, 0x40);
    }

    #[test]
    fn pieces_of_a_read_buffer_land_as_each_runs() {
        let plain = pattern(3 * 4096);
        let (_dir, file) = file_with(&plain);
        let packed = compress_zlib(&plain[..4096]);
        let mut title = vec![0x55_u8; 3 * 4096];
        let buffer = Registered::new(&mut title, 3 * 4096);
        let at = |i: usize| {
            title
                .as_ptr()
                .wrapping_add(i * 4096)
                .cast_mut()
                .cast::<c_void>()
        };
        let (last, first) = (
            (new_queue(0), status_array(1)),
            (new_queue(1), status_array(1)),
        );
        enqueue(last.0, &request(0, at(2), 4096, file, 2 * 4096, 4096));
        enqueue_status(last.0, last.1, 0);
        let zlib = request(
            ZLIB | MEMORY_SOURCE,
            at(0),
            4096,
            packed.as_ptr().cast(),
            0,
            packed.len(),
        );
        enqueue(first.0, &zlib);
        enqueue(first.0, &request(0, at(1), 4096, file, 4096, 4096));
        enqueue_status(first.0, first.1, 0);
        void(first.0, 0x30);
        assert_eq!(wait(first.1, 0), S_OK);
        let piece = |i: usize| Told::Landed {
            at: buffer.at,
            from: i * 4096,
            len: 4096,
            ok: true,
            bytes: plain[i * 4096..(i + 1) * 4096].to_vec(),
        };
        let mut told = buffer.told();
        told.sort_by_key(|t| match t {
            Told::Landed { from, .. } | Told::Dropped { from, .. } => *from,
        });
        assert_eq!(told, [piece(0), piece(1)]);
        let bytes = buffer.bytes();
        assert_eq!(bytes[..2 * 4096], plain[..2 * 4096]);
        assert!(bytes[2 * 4096..].iter().all(|&b| b == 0), "not landed yet");
        void(last.0, 0x30);
        assert_eq!(wait(last.1, 0), S_OK);
        assert_eq!(buffer.told().last(), Some(&piece(2)));
        assert_eq!(buffer.told().len(), 3);
        assert_eq!(buffer.bytes(), plain);
        assert!(title.iter().all(|&b| b == 0x55), "title memory untouched");
        assert_eq!(title_landings(buffer.at, 3 * 4096), []);
        void(last.0, 0x40);
        void(first.0, 0x40);
    }

    #[test]
    fn a_request_past_a_read_buffer_is_refused() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let mut title = vec![0x33_u8; 8192];
        forget(title.as_ptr() as usize, title.len());
        let buffer = Registered::new(&mut title[..4096], 4096);
        let past = title.as_mut_ptr().wrapping_add(2048).cast();
        let (queue, array) = (new_queue(0), status_array(1));
        enqueue(queue, &request(0, past, 4096, file, 0, 4096));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), E_INVALIDARG);
        assert_eq!(buffer.told(), [], "no hold");
        assert!(
            buffer.bytes().iter().all(|&b| b == 0),
            "the buffer untouched"
        );
        assert!(title.iter().all(|&b| b == 0x33), "title memory untouched");
        assert_eq!(title_landings(buffer.at, 8192), []);
        void(queue, 0x40);

        let mut memory = [0u8; 16];
        let mut filled = false;
        let fill = |out: &mut [u8]| {
            filled = true;
            Ok(out.len())
        };
        assert_eq!(
            into_buffer(memory.as_mut_ptr(), 16, 32, fill),
            Err(E_INVALIDARG)
        );
        assert!(!filled, "nothing written");
    }

    #[test]
    fn a_buffer_at_a_reused_address_is_told_only_its_own_requests() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let mut title = vec![0_u8; 4096];
        let first = Registered::new(&mut title, 4096);
        let (queue, array) = (new_queue(0), status_array(1));
        enqueue(
            queue,
            &request(0, title.as_mut_ptr().cast(), 4096, file, 0, 4096),
        );
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(first.told().len(), 1, "the first buffer is told");
        void(queue, 0x40);
        drop(first);
        let second = Registered::new(&mut title, 4096);
        assert_eq!(second.told(), [], "nothing told yet");
    }

    #[test]
    fn a_read_buffer_released_while_a_request_is_in_flight_keeps_its_memory() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let mut title = vec![0x77_u8; 4096];
        let buffer = Registered::new(&mut title, 4096);
        let (queue, array) = (new_queue(0), status_array(1));
        enqueue(
            queue,
            &request(0, title.as_mut_ptr().cast(), 4096, file, 0, 4096),
        );
        enqueue_status(queue, array, 0);
        buffer.release();
        assert_eq!(
            buffer.bytes().len(),
            4096,
            "the request's hold keeps the memory"
        );
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        let landed = Told::Landed {
            at: buffer.at,
            from: 0,
            len: 4096,
            ok: true,
            bytes: contents,
        };
        assert_eq!(buffer.told(), [landed]);
        assert!(buffer.bytes().is_empty(), "freed with the hold");
        assert!(title.iter().all(|&b| b == 0x77));
        void(queue, 0x40);

        let mut title = vec![0x77_u8; 4096];
        let buffer = Registered::new(&mut title, 4096);
        let (queue, array) = (new_queue(0), status_array(1));
        enqueue(
            queue,
            &request(0, title.as_mut_ptr().cast(), 4096, file, 0, 4096),
        );
        enqueue_status(queue, array, 0);
        buffer.release();
        void(queue, 0x40);
        void(queue, 0x30);
        assert_eq!(
            buffer.told(),
            [Told::Dropped {
                at: buffer.at,
                from: 0
            }]
        );
        assert!(buffer.bytes().is_empty(), "freed with the hold");
        assert_eq!(result(array, 0), E_PENDING);
        assert!(title.iter().all(|&b| b == 0x77));
        assert_eq!(title_landings(buffer.at, 4096), []);
    }

    #[test]
    fn a_title_memory_request_runs_as_before() {
        let plain = pattern(70_000);
        let packed = compress_zlib(&plain);
        let (_dir, file) = file_with(&packed);
        let mut unrelated = vec![0u8; 16];
        let _registered = Registered::new(&mut unrelated, 16);
        let mut title = vec![0u8; plain.len()];
        let at = title.as_mut_ptr() as usize;
        forget(at, title.len());
        let r = request(
            ZLIB,
            title.as_mut_ptr().cast(),
            plain.len(),
            file,
            0,
            packed.len(),
        );
        let (queue, array) = (new_queue(0), status_array(1));
        enqueue(queue, &r);
        assert!(lock(&TEST_BUFFERS.asked).contains(&(at, plain.len())));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(title, plain);
        assert_eq!(title_landings(at, plain.len()), [(at, plain.len())]);
        assert!(
            !lock(&TEST_BUFFERS.told)
                .iter()
                .any(|t| matches!(t, Told::Landed { at: a, .. } if *a == at))
        );
        void(queue, 0x40);

        let mut direct = vec![0u8; plain.len()];
        forget(direct.as_ptr() as usize, direct.len());
        let d = request(
            ZLIB,
            direct.as_mut_ptr().cast(),
            plain.len(),
            file,
            0,
            packed.len(),
        );
        assert_eq!(execute(&d), Ok(()));
        assert_eq!(direct, title);
        let direct_at = direct.as_ptr() as usize;
        assert_eq!(
            title_landings(direct_at, plain.len()),
            [(direct_at, plain.len())]
        );

        let pages = request(
            PAGE_DESTINATION,
            unrelated.as_mut_ptr().cast(),
            0x1_2345,
            file,
            0,
            16,
        );
        assert!(matches!(destination_of(&pages), Destination::Title));
        assert!(matches!(
            read_buffers::destination(0, 16),
            Destination::Title
        ));
        let asked = lock(&TEST_BUFFERS.asked);
        assert!(
            !asked.contains(&(unrelated.as_ptr() as usize, 0x1_2345)),
            "a page destination is never asked"
        );
        assert!(!asked.iter().any(|&(a, _)| a == 0), "nor a null address");
    }
}
