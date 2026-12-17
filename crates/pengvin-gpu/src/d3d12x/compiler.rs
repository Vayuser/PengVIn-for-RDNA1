use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use pengvin_probe::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Queues {
    urgent: VecDeque<Job>,
    first: VecDeque<Job>,
    later: VecDeque<Job>,
    running: usize,
}

struct Pool {
    queue: Mutex<Queues>,
    ready: Condvar,
    idle: Condvar,
}

static POOL: OnceLock<Pool> = OnceLock::new();
static WORKERS: AtomicUsize = AtomicUsize::new(0);
static FULL_WIDTH: AtomicBool = AtomicBool::new(false);

const TITLE_PROCESSORS: usize = 0x3fff;

thread_local! {
    static WORKER: Cell<bool> = const { Cell::new(false) };
    static FIRST_LANE: Cell<bool> = const { Cell::new(false) };
    static HEAVY_JOB: Cell<bool> = const { Cell::new(false) };
    static HEAVY_PERMIT_HELD: Cell<bool> = const { Cell::new(false) };
}

struct Tally {
    ahead_hits: AtomicU64,
    ahead_compiles: AtomicU64,
    urgent_hits: AtomicU64,
    urgent_compiles: AtomicU64,
    first_builds: AtomicU64,
    busy_us: AtomicU64,
    built_total: AtomicU64,
    pso_wait_us: AtomicU64,
    pso_waits: AtomicU64,
    pso_wait_longest_us: AtomicU64,
    pso_dropped: AtomicU64,
    in_play_blob_n: AtomicU64,
    in_play_blob_us: AtomicU64,
    in_play_compiled_n: AtomicU64,
    in_play_compiled_us: AtomicU64,
    // Cumulative hitch-attribution mirrors: `take()` swaps the window
    // tally above to zero every 5 s, which would lose a present-gap
    // delta across a window boundary. These are only ever added to.
    h_pso_wait_us: AtomicU64,
    h_pso_waits: AtomicU64,
    h_pso_dropped: AtomicU64,
    h_blob_n: AtomicU64,
    h_blob_us: AtomicU64,
    h_compiled_n: AtomicU64,
    h_compiled_us: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) ahead_hits: u64,
    pub(crate) ahead_compiles: u64,
    pub(crate) urgent_hits: u64,
    pub(crate) urgent_compiles: u64,
    pub(crate) first_builds: u64,
    pub(crate) queued: [usize; 3],
    pub(crate) window_ms: u64,
    pub(crate) busy_ms: u64,
    pub(crate) built_total: u64,
    pub(crate) pso_waits: u64,
    pub(crate) pso_wait_ms: u64,
    pub(crate) pso_wait_longest_ms: u64,
    pub(crate) pso_dropped: u64,
    pub(crate) in_play_blob: u64,
    pub(crate) in_play_blob_ms: u64,
    pub(crate) in_play_compiled: u64,
    pub(crate) in_play_compiled_ms: u64,
}

impl Tally {
    const fn new() -> Self {
        Tally {
            ahead_hits: AtomicU64::new(0),
            ahead_compiles: AtomicU64::new(0),
            urgent_hits: AtomicU64::new(0),
            urgent_compiles: AtomicU64::new(0),
            first_builds: AtomicU64::new(0),
            busy_us: AtomicU64::new(0),
            built_total: AtomicU64::new(0),
            pso_wait_us: AtomicU64::new(0),
            pso_waits: AtomicU64::new(0),
            pso_wait_longest_us: AtomicU64::new(0),
            pso_dropped: AtomicU64::new(0),
            in_play_blob_n: AtomicU64::new(0),
            in_play_blob_us: AtomicU64::new(0),
            in_play_compiled_n: AtomicU64::new(0),
            in_play_compiled_us: AtomicU64::new(0),
            h_pso_wait_us: AtomicU64::new(0),
            h_pso_waits: AtomicU64::new(0),
            h_pso_dropped: AtomicU64::new(0),
            h_blob_n: AtomicU64::new(0),
            h_blob_us: AtomicU64::new(0),
            h_compiled_n: AtomicU64::new(0),
            h_compiled_us: AtomicU64::new(0),
        }
    }

    fn build(&self, ahead: bool, hit: bool, first_lane: bool) {
        let count = match (ahead, hit) {
            (true, true) => &self.ahead_hits,
            (true, false) => &self.ahead_compiles,
            (false, true) => &self.urgent_hits,
            (false, false) => &self.urgent_compiles,
        };
        count.fetch_add(1, Ordering::Relaxed);
        self.built_total.fetch_add(1, Ordering::Relaxed);
        if first_lane {
            self.first_builds.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn busy(&self, took: Duration) {
        self.busy_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
    }

    fn pso_wait(&self, took: Duration, dropped: bool) {
        self.pso_waits.fetch_add(1, Ordering::Relaxed);
        self.pso_wait_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        self.pso_wait_longest_us.fetch_max(took.as_micros() as u64, Ordering::Relaxed);
        self.h_pso_waits.fetch_add(1, Ordering::Relaxed);
        self.h_pso_wait_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        if dropped {
            self.h_pso_dropped.fetch_add(1, Ordering::Relaxed);
        }
        if dropped {
            self.pso_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn in_play_split(&self, from_blob: bool, took: Duration) {
        let (n, us) = if from_blob {
            (&self.in_play_blob_n, &self.in_play_blob_us)
        } else {
            (&self.in_play_compiled_n, &self.in_play_compiled_us)
        };
        n.fetch_add(1, Ordering::Relaxed);
        us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        if from_blob {
            self.h_blob_n.fetch_add(1, Ordering::Relaxed);
            self.h_blob_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        } else {
            self.h_compiled_n.fetch_add(1, Ordering::Relaxed);
            self.h_compiled_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        }
    }

    fn take(&self) -> Counts {
        Counts {
            ahead_hits: self.ahead_hits.swap(0, Ordering::Relaxed),
            ahead_compiles: self.ahead_compiles.swap(0, Ordering::Relaxed),
            urgent_hits: self.urgent_hits.swap(0, Ordering::Relaxed),
            urgent_compiles: self.urgent_compiles.swap(0, Ordering::Relaxed),
            first_builds: self.first_builds.swap(0, Ordering::Relaxed),
            queued: [0; 3],
            window_ms: 0,
            busy_ms: self.busy_us.swap(0, Ordering::Relaxed) / 1000,
            built_total: self.built_total.load(Ordering::Relaxed),
            pso_waits: self.pso_waits.swap(0, Ordering::Relaxed),
            pso_wait_ms: self.pso_wait_us.swap(0, Ordering::Relaxed) / 1000,
            pso_wait_longest_ms: self.pso_wait_longest_us.swap(0, Ordering::Relaxed) / 1000,
            pso_dropped: self.pso_dropped.swap(0, Ordering::Relaxed),
            in_play_blob: self.in_play_blob_n.swap(0, Ordering::Relaxed),
            in_play_blob_ms: self.in_play_blob_us.swap(0, Ordering::Relaxed) / 1000,
            in_play_compiled: self.in_play_compiled_n.swap(0, Ordering::Relaxed),
            in_play_compiled_ms: self.in_play_compiled_us.swap(0, Ordering::Relaxed) / 1000,
        }
    }
}

static TALLY: Tally = Tally::new();
static STARTED_AT: OnceLock<std::time::Instant> = OnceLock::new();
static LAST_LOGGED_MS: AtomicU64 = AtomicU64::new(0);

const WINDOW_MS: u64 = 5_000;

fn window_due(now_ms: u64, last_ms: u64) -> bool {
    now_ms.saturating_sub(last_ms) >= WINDOW_MS
}

fn claim_window(last: &AtomicU64, now_ms: u64) -> Option<u64> {
    let prev = last.load(Ordering::Relaxed);
    if !window_due(now_ms, prev) {
        return None;
    }
    last.compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
        .ok()
        .map(|prev| now_ms - prev)
}

fn line(c: &Counts) -> String {
    format!(
        "ahead_hits={} ahead_compiles={} urgent_hits={} urgent_compiles={} \
         first_builds={} queued_urgent={} queued_first={} \
         queued_later={} window_ms={} busy_ms={} built_total={} \
         pso_waits={} pso_wait_ms={} pso_wait_longest_ms={} pso_dropped={} \
         in_play_blob={}/{}ms in_play_compiled={}/{}ms",
        c.ahead_hits,
        c.ahead_compiles,
        c.urgent_hits,
        c.urgent_compiles,
        c.first_builds,
        c.queued[0],
        c.queued[1],
        c.queued[2],
        c.window_ms,
        c.busy_ms,
        c.built_total,
        c.pso_waits,
        c.pso_wait_ms,
        c.pso_wait_longest_ms,
        c.pso_dropped,
        c.in_play_blob,
        c.in_play_blob_ms,
        c.in_play_compiled,
        c.in_play_compiled_ms
    )
}

fn window_from(tally: &Tally, window_ms: u64) -> Counts {
    let mut w = tally.take();
    w.window_ms = window_ms;
    if let Some(p) = POOL.get() {
        let q = lock(p);
        w.queued = [q.urgent.len(), q.first.len(), q.later.len()];
    }
    w
}

fn log_store_io() {
    match (crate::d3d12x::pipeline::spill_io_stats(), crate::d3d12x::object_store::io_stats()) {
        (Some(spill), Some(obj)) => tracing::info!("stats: store_io {spill} {obj}"),
        (Some(spill), None) => tracing::info!("stats: store_io {spill}"),
        (None, Some(obj)) => tracing::info!("stats: store_io {obj}"),
        (None, None) => {}
    }
}

fn maybe_log_window_at(tally: &Tally, last_ms: &AtomicU64, now_ms: u64) -> Option<Counts> {
    let window_ms = claim_window(last_ms, now_ms)?;
    let w = window_from(tally, window_ms);
    tracing::info!("stats: compile {} {}", line(&w), crate::d3d12x::pipeline::object_stats());
    log_store_io();
    Some(w)
}

fn log_window() {
    let Some(start) = STARTED_AT.get() else {
        return;
    };
    let now = start.elapsed().as_millis() as u64;
    let _ = maybe_log_window_at(&TALLY, &LAST_LOGGED_MS, now);
}

pub(crate) fn close_window() {
    let Some(start) = STARTED_AT.get() else {
        return;
    };
    let w = close_window_at(&TALLY, &LAST_LOGGED_MS, start.elapsed().as_millis() as u64);
    tracing::info!("stats: compile {} {}", line(&w), crate::d3d12x::pipeline::object_stats());
    log_store_io();
}

fn close_window_at(tally: &Tally, last_ms: &AtomicU64, now_ms: u64) -> Counts {
    let prev = last_ms.swap(now_ms, Ordering::Relaxed);
    window_from(tally, now_ms.saturating_sub(prev))
}

fn record_built(
    tally: &Tally,
    last_ms: &AtomicU64,
    (ahead, hit, first_lane): (bool, bool, bool),
    now_ms: u64,
) -> Option<Counts> {
    tally.build(ahead, hit, first_lane);
    maybe_log_window_at(tally, last_ms, now_ms)
}

pub(crate) fn built(ahead: bool, hit: bool) {
    if !ahead && !hit {
        crate::frame::benchmark_urgent_work(crate::frame::UrgentWork::Compile);
    }
    let start = STARTED_AT.get_or_init(std::time::Instant::now);
    let _ = record_built(
        &TALLY,
        &LAST_LOGGED_MS,
        (ahead, hit, FIRST_LANE.with(Cell::get)),
        start.elapsed().as_millis() as u64,
    );
}

pub(crate) fn pso_wait(took: Duration, dropped: bool) {
    TALLY.pso_wait(took, dropped);
}

pub(crate) fn in_play_split(from_blob: bool, took: Duration) {
    TALLY.in_play_split(from_blob, took);
}

/// Cumulative hitch-attribution counters (never window-swapped, unlike
/// the 5 s tally in `Tally::take`): `[pso_wait_us, pso_waits,
/// pso_dropped, blob_n, blob_us, compiled_n, compiled_us]`. Loads only.
pub(crate) fn hitch_snapshot() -> [u64; 7] {
    [
        TALLY.h_pso_wait_us.load(Ordering::Relaxed),
        TALLY.h_pso_waits.load(Ordering::Relaxed),
        TALLY.h_pso_dropped.load(Ordering::Relaxed),
        TALLY.h_blob_n.load(Ordering::Relaxed),
        TALLY.h_blob_us.load(Ordering::Relaxed),
        TALLY.h_compiled_n.load(Ordering::Relaxed),
        TALLY.h_compiled_us.load(Ordering::Relaxed),
    ]
}

pub(crate) fn on_worker() -> bool {
    WORKER.with(Cell::get)
}

pub(crate) fn host_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

fn worker_processors() -> usize {
    crate::topology::worker_cpus().map_or(0, |cpus| cpus.len())
}

pub(crate) fn full_width() {
    FULL_WIDTH.store(true, Ordering::Relaxed);
    WORKERS.store(host_threads(), Ordering::Relaxed);
}

pub(crate) fn is_full_width() -> bool {
    FULL_WIDTH.load(Ordering::Relaxed)
}

pub(crate) const HEAVY_SPIRV_WORDS_THRESHOLD: usize = 16_384;
pub(crate) const HEAVY_BARRIER_SPIRV_WORDS_THRESHOLD: usize = 8_192;
const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_OP_CONTROL_BARRIER: u16 = 224;
const GFX10_S_BARRIER: u32 = 0xBF8A_0000;
const GIB: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobWeight {
    Normal,
    Heavy,
}

pub(crate) fn spirv_has_control_barrier(words: &[u32]) -> bool {
    if words.len() < 5 || words[0] != SPIRV_MAGIC {
        return false;
    }
    let mut at = 5;
    while at < words.len() {
        let header = words[at];
        let count = (header >> 16) as usize;
        let opcode = (header & 0xffff) as u16;
        if count == 0 || at + count > words.len() {
            break;
        }
        if opcode == SPIRV_OP_CONTROL_BARRIER {
            return true;
        }
        at += count;
    }
    false
}

pub(crate) fn classify_spirv(words: &[u32]) -> JobWeight {
    StageSize::of(words).weight()
}

/// What a stage's translation came to, kept in place of its SPIR-V.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StageSize {
    pub words: usize,
    pub barrier: bool,
    /// `objects::spirv_object_key` when the stage has no literal samplers (so unpatched SPIR-V
    /// equals the final compiled SPIR-V byte-for-byte).
    pub spirv_key: Option<[u8; 32]>,
}

impl StageSize {
    pub(crate) fn of(spirv: &[u32]) -> Self {
        Self {
            words: spirv.len(),
            barrier: spirv_has_control_barrier(spirv),
            spirv_key: None,
        }
    }

    pub(crate) fn with_spirv_key(spirv: &[u32], spirv_key: Option<[u8; 32]>) -> Self {
        Self {
            spirv_key,
            ..Self::of(spirv)
        }
    }

    pub(crate) fn weight(self) -> JobWeight {
        classify_estimated(self.words, self.barrier)
    }
}

/// Scans aligned 32-bit GFX10 machine code words for `s_barrier` (`0xBF8A0000`).
pub(crate) fn gfx10_has_barrier(code: &[u8]) -> bool {
    code.as_chunks::<4>()
        .0
        .iter()
        .any(|w| u32::from_le_bytes(*w) == GFX10_S_BARRIER)
}

pub(crate) fn classify_estimated(spirv_words: usize, has_barrier: bool) -> JobWeight {
    if spirv_words >= HEAVY_SPIRV_WORDS_THRESHOLD
        || (has_barrier && spirv_words >= HEAVY_BARRIER_SPIRV_WORDS_THRESHOLD)
    {
        JobWeight::Heavy
    } else {
        JobWeight::Normal
    }
}

pub(crate) fn parse_memtotal_bytes(meminfo: &str) -> Option<u64> {
    for line in meminfo.lines() {
        let Some(rest) = line.strip_prefix("MemTotal:") else {
            continue;
        };
        let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        return kib.checked_mul(1024);
    }
    None
}

pub(crate) fn host_memory_bytes() -> Option<u64> {
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_memtotal_bytes(&text)
    }
}

/// Tiers by host RAM:
/// - `<= 24 GiB` (or unknown): `2` permits
/// - `<= 40 GiB`: `4` permits
/// - `> 40 GiB`: `8` permits
pub(crate) fn heavy_permits_for_ram(ram_bytes: Option<u64>, max_workers: usize) -> usize {
    let cap = max_workers.max(1);
    let scaled = match ram_bytes {
        None => 2,
        Some(bytes) if bytes <= 24 * GIB => 2,
        Some(bytes) if bytes <= 40 * GIB => 4,
        Some(_) => 8,
    };
    scaled.min(cap)
}

pub(crate) fn heavy_permits(memory_fallback: Option<u64>, max_workers: usize) -> usize {
    heavy_permits_for_ram(host_memory_bytes().or(memory_fallback), max_workers)
}

fn heavy_permits_for_budget(budget: u64, build_bytes: u64, max_workers: usize) -> usize {
    let cap = max_workers.max(1);
    usize::try_from(budget / build_bytes.max(1)).unwrap_or(usize::MAX).clamp(1, cap)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeavyAdmission {
    Fixed(usize),
    /// Admitted up to the RSS checkpoint `limit`, not the budget: past it the step would restart
    /// again and again; the room above is for what is in flight when it fires (#1562).
    ByRss {
        charge: HeavyCharge,
        budget: u64,
        limit: u64,
        cap: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeavyCharge {
    pub per_word: u64,
    pub min: u64,
    pub max: u64,
}

impl HeavyCharge {
    pub(crate) fn of_policy(policy: crate::vk::host::CompilePolicy) -> Self {
        Self {
            per_word: policy.precompile_heavy_bytes_per_word,
            min: policy.precompile_heavy_min_bytes,
            max: policy.precompile_heavy_build_bytes,
        }
    }

    pub(crate) fn of(self, words: usize) -> u64 {
        heavy_charge(words, self.per_word, self.min, self.max)
    }
}

pub(crate) fn heavy_charge(words: usize, per_word: u64, min: u64, max: u64) -> u64 {
    let bytes = u64::try_from(words)
        .unwrap_or(u64::MAX)
        .saturating_mul(per_word);
    bytes.clamp(min.min(max), max)
}

impl HeavyAdmission {
    pub(crate) fn cap(self) -> usize {
        match self {
            Self::Fixed(n) => n,
            Self::ByRss { cap, .. } => cap,
        }
    }
}

impl std::fmt::Display for HeavyAdmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Fixed(n) => write!(f, "{n}"),
            Self::ByRss {
                charge,
                budget,
                limit,
                cap,
            } => write!(
                f,
                "by RSS and size, {} B/word, {}..{} MiB each, budget {} MiB, admitted up to {} MiB, at most {cap}",
                charge.per_word,
                charge.min >> 20,
                charge.max >> 20,
                budget >> 20,
                limit >> 20
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeavyRoom {
    /// None is held: one of any charge.
    Any,
    Bytes(u64),
    Full,
}

impl HeavyRoom {
    pub(crate) fn fits(self, charge: u64) -> bool {
        match self {
            Self::Any => true,
            Self::Bytes(room) => charge <= room,
            Self::Full => false,
        }
    }
}

/// A charge `c` fits where `base + held_bytes + c <= limit`, `base` the RSS read with nothing
/// held so a running compile is counted once; `rss + c <= limit`; and `rss + held_bytes + c <=
/// budget`, which bounds a burst the first two miss while `base` is stale. One always may start.
pub(crate) fn heavy_room(
    rss: u64,
    base: Option<u64>,
    held: usize,
    held_bytes: u64,
    lines: HeavyLines,
    cap: usize,
) -> HeavyRoom {
    if held >= cap.max(1) {
        return HeavyRoom::Full;
    }
    if held == 0 {
        return HeavyRoom::Any;
    }
    let committed = base.unwrap_or(rss).saturating_add(held_bytes);
    let under_limit = lines.limit.checked_sub(committed.max(rss));
    let under_budget = lines.budget.checked_sub(rss.saturating_add(held_bytes));
    match under_limit.zip(under_budget) {
        Some((limit, budget)) => HeavyRoom::Bytes(limit.min(budget)),
        None => HeavyRoom::Full,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeavyLines {
    /// The step's RSS checkpoint.
    pub limit: u64,
    /// The step's `--memory` budget.
    pub budget: u64,
}

pub(crate) fn heavy_permits_for_step(budget: u64, policy: crate::vk::host::CompilePolicy, max_workers: usize) -> HeavyAdmission {
    let Some(limit) = policy.precompile_rss_checkpoint(budget) else {
        return HeavyAdmission::Fixed(heavy_permits_for_budget(budget, policy.precompile_heavy_build_bytes, max_workers));
    };
    HeavyAdmission::ByRss {
        charge: HeavyCharge::of_policy(policy),
        budget,
        limit,
        cap: max_workers.max(1),
    }
}

pub(crate) fn precompile_heavy_permits(
    memory: Option<u64>,
    policy: crate::vk::host::CompilePolicy,
    max_workers: usize,
) -> HeavyAdmission {
    let Some(budget) = memory else {
        return HeavyAdmission::Fixed(heavy_permits(None, max_workers));
    };
    heavy_permits_for_step(budget, policy, max_workers)
}

/// Builds finishing lower the RSS without a permit being released.
const HEAVY_RSS_RECHECK: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
struct ByRss {
    charge: HeavyCharge,
    lines: HeavyLines,
    rss: fn() -> Option<u64>,
    /// The RSS read when no permit was out.
    base: Option<u64>,
}

#[derive(Clone, Copy, Default)]
struct Held {
    count: usize,
    bytes: u64,
    /// Taken outside a heavy job: a stage heavy by its own words in a job the scheduler ran light.
    outside: usize,
    outside_bytes: u64,
    /// The ticket the next compile to wait for a permit takes.
    next_ticket: u64,
}

/// Bounded counting semaphore that caps simultaneous heavy shader compiles so
/// high-memory driver backends do not OOM 16-32 GiB hosts while lightweight
/// shaders continue running at full worker concurrency (#755 P71d).
pub(crate) struct HeavySemaphore {
    limit: AtomicUsize,
    in_use: Mutex<Held>,
    released: Condvar,
    /// Read while `in_use` is held.
    by_rss: Mutex<Option<ByRss>>,
    /// Tickets of the compiles waiting, in order; read while `in_use` is held.
    line: Mutex<VecDeque<u64>>,
    /// Woken under `in_use` whenever the permits out or the line change.
    #[cfg(test)]
    changed: Condvar,
}

pub(crate) struct HeavyPermit<'a> {
    sem: &'a HeavySemaphore,
    charge: u64,
    outside: bool,
}

pub(crate) struct ScopedHeavyPermit {
    _permit: HeavyPermit<'static>,
}

impl Drop for ScopedHeavyPermit {
    fn drop(&mut self) {
        HEAVY_PERMIT_HELD.with(|held| held.set(false));
    }
}

static GLOBAL_HEAVY_SEM: OnceLock<HeavySemaphore> = OnceLock::new();

pub(crate) fn global_heavy_semaphore() -> &'static HeavySemaphore {
    GLOBAL_HEAVY_SEM.get_or_init(|| HeavySemaphore::new(heavy_permits(None, workers())))
}

pub(crate) fn set_heavy_permits(admission: HeavyAdmission, rss: fn() -> Option<u64>) {
    if let Some(sem) = GLOBAL_HEAVY_SEM.get() {
        sem.set_admission(admission, rss);
    } else {
        let _ = GLOBAL_HEAVY_SEM.set(HeavySemaphore::new(admission.cap()));
        if let Some(sem) = GLOBAL_HEAVY_SEM.get() {
            sem.set_admission(admission, rss);
        }
    }
}

pub(crate) fn in_heavy_job() -> bool {
    HEAVY_JOB.with(Cell::get)
}

pub(crate) fn with_heavy_job<R>(heavy: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            HEAVY_JOB.with(|flag| flag.set(self.0));
        }
    }
    let prev = HEAVY_JOB.with(|flag| flag.replace(heavy));
    let _reset = Reset(prev);
    f()
}

pub(crate) fn acquire_heavy_permit(words: usize) -> Option<ScopedHeavyPermit> {
    if HEAVY_PERMIT_HELD.with(Cell::get) {
        return None;
    }
    let permit = heavy_permit_of(global_heavy_semaphore(), words);
    HEAVY_PERMIT_HELD.with(|held| held.set(true));
    Some(ScopedHeavyPermit { _permit: permit })
}

fn heavy_permit_of(sem: &HeavySemaphore, words: usize) -> HeavyPermit<'_> {
    sem.acquire_as(sem.charge(words), !in_heavy_job())
}

impl HeavySemaphore {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit: AtomicUsize::new(limit.max(1)),
            in_use: Mutex::new(Held::default()),
            released: Condvar::new(),
            by_rss: Mutex::new(None),
            line: Mutex::new(VecDeque::new()),
            #[cfg(test)]
            changed: Condvar::new(),
        }
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit.load(Ordering::Relaxed)
    }

    pub(crate) fn set_admission(&self, admission: HeavyAdmission, rss: fn() -> Option<u64>) {
        let _guard = self.in_use.lock().unwrap_or_else(|e| e.into_inner());
        self.limit.store(admission.cap().max(1), Ordering::Relaxed);
        *self.by_rss.lock().unwrap_or_else(|e| e.into_inner()) = match admission {
            HeavyAdmission::Fixed(_) => None,
            HeavyAdmission::ByRss {
                charge,
                budget,
                limit,
                ..
            } => Some(ByRss {
                charge,
                lines: HeavyLines { limit, budget },
                rss,
                base: rss(),
            }),
        };
        self.released.notify_all();
    }

    /// The room beside `held`, and whether it depends on the RSS. An unknown RSS lets one in alone.
    fn room(&self, held: Held) -> (HeavyRoom, bool) {
        let limit = self.limit.load(Ordering::Relaxed);
        let count_only = if held.count < limit {
            HeavyRoom::Any
        } else {
            HeavyRoom::Full
        };
        match *self.by_rss.lock().unwrap_or_else(|e| e.into_inner()) {
            None => (count_only, false),
            // One compile always runs and none past the cap: the RSS is not read for either.
            Some(_) if held.count == 0 || held.count >= limit => (count_only, true),
            Some(r) => {
                let rss = (r.rss)().unwrap_or(u64::MAX);
                let room = heavy_room(rss, r.base, held.count, held.bytes, r.lines, limit);
                (room, true)
            }
        }
    }

    pub(crate) fn charge(&self, words: usize) -> u64 {
        let by_rss = *self.by_rss.lock().unwrap_or_else(|e| e.into_inner());
        by_rss.map_or(0, |r| r.charge.of(words))
    }

    /// The room beside a caller's `count` jobs charged `bytes`, which count before they ask, plus
    /// the permits taken outside them; the max with all held, as the caller's own are among them.
    /// None while a compile waits: more let in would keep it waiting.
    pub(crate) fn room_beside(&self, count: usize, bytes: u64) -> HeavyRoom {
        let guard = self.in_use.lock().unwrap_or_else(|e| e.into_inner());
        if !self.line().is_empty() {
            return HeavyRoom::Full;
        }
        let held = *guard;
        let held = Held {
            count: held.count.max(count.saturating_add(held.outside)),
            bytes: held.bytes.max(bytes.saturating_add(held.outside_bytes)),
            ..held
        };
        self.room(held).0
    }

    pub(crate) fn would_admit_beside(&self, count: usize, bytes: u64, charge: u64) -> bool {
        self.room_beside(count, bytes).fits(charge)
    }

    /// Whether a compile is charged by its size; a fixed count charges nothing.
    pub(crate) fn charges(&self) -> bool {
        self.by_rss.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Whether one more permit of the least charge would be granted now.
    pub(crate) fn would_admit_one(&self) -> bool {
        if !self.charges() {
            return self.in_use() < self.limit();
        }
        self.would_admit_beside(0, 0, self.charge(0))
    }

    pub(crate) fn in_use(&self) -> usize {
        self.in_use.lock().unwrap_or_else(|e| e.into_inner()).count
    }

    /// By the RSS, first come first served, so small compiles cannot starve a large one waiting.
    pub(crate) fn acquire_as(&self, charge: u64, outside: bool) -> HeavyPermit<'_> {
        let mut held = self.in_use.lock().unwrap_or_else(|e| e.into_inner());
        // Declared after `held`, so an unwind leaves the line while the lock is still held.
        let mut place = InLine {
            sem: self,
            ticket: None,
            notify: true,
        };
        let by_rss = loop {
            let (room, by_rss) = self.room(*held);
            let first = !by_rss || {
                let line = self.line();
                place.ticket.map_or(line.is_empty(), |t| line.front() == Some(&t))
            };
            if first && room.fits(charge) {
                break by_rss;
            }
            if place.ticket.is_none() {
                place.ticket = Some(held.next_ticket);
                self.line().push_back(held.next_ticket);
                held.next_ticket += 1;
                #[cfg(test)]
                self.changed();
            }
            held = if by_rss {
                let waited = self.released.wait_timeout(held, HEAVY_RSS_RECHECK);
                waited.unwrap_or_else(|e| e.into_inner()).0
            } else {
                self.released.wait(held).unwrap_or_else(|e| e.into_inner())
            };
        };
        // By the RSS the next in line may fit too; a fixed count wakes one per release.
        place.notify = by_rss;
        drop(place);
        self.take(&mut held, charge, outside)
    }

    fn line(&self) -> MutexGuard<'_, VecDeque<u64>> {
        self.line.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    fn changed(&self) {
        self.changed.notify_all();
    }

    fn take(&self, held: &mut Held, charge: u64, outside: bool) -> HeavyPermit<'_> {
        held.count += 1;
        held.bytes = held.bytes.saturating_add(charge);
        if outside {
            held.outside += 1;
            held.outside_bytes = held.outside_bytes.saturating_add(charge);
        }
        #[cfg(test)]
        self.changed();
        HeavyPermit {
            sem: self,
            charge,
            outside,
        }
    }
}

/// A compile's place among those waiting for a permit, given up on drop, an unwind included.
struct InLine<'a> {
    sem: &'a HeavySemaphore,
    ticket: Option<u64>,
    notify: bool,
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        if let Some(t) = self.ticket {
            self.sem.line().retain(|&w| w != t);
            #[cfg(test)]
            self.sem.changed();
            if self.notify {
                self.sem.released.notify_all();
            }
        }
    }
}

struct TrimGate {
    trimming: std::sync::atomic::AtomicBool,
    /// Stores `elapsed_ms + 1` after the last completed trim (`0` = never trimmed).
    last_ms: std::sync::atomic::AtomicU64,
}

impl TrimGate {
    const COOLDOWN_MS: u64 = 500;

    const fn new() -> Self {
        Self {
            trimming: std::sync::atomic::AtomicBool::new(false),
            last_ms: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn try_run(&self, now_ms: impl Fn() -> u64, force: bool, trim: impl FnOnce()) -> bool {
        if self
            .trimming
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return false;
        }
        let last_ms = self.last_ms.load(Ordering::Relaxed);
        if !force && last_ms != 0 && now_ms().saturating_sub(last_ms - 1) < Self::COOLDOWN_MS {
            self.trimming.store(false, Ordering::Release);
            return false;
        }
        trim();
        self.last_ms
            .store(now_ms().saturating_add(1), Ordering::Relaxed);
        self.trimming.store(false, Ordering::Release);
        true
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_glibc_heaps(force: bool) {
    use std::time::Instant;

    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    static GATE: TrimGate = TrimGate::new();

    let origin = *ORIGIN.get_or_init(Instant::now);
    let _ = GATE.try_run(
        || origin.elapsed().as_millis() as u64,
        force,
        || {
            // SAFETY: `libc::malloc_trim(0)` is thread-safe in glibc and returns freed arena pages
            // to the OS via `madvise(MADV_DONTNEED)` without affecting live allocations.
            unsafe {
                let _ = libc::malloc_trim(0);
            }
        },
    );
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_glibc_heaps(_force: bool) {}

impl Drop for HeavyPermit<'_> {
    fn drop(&mut self) {
        let (has_by_rss, drained_all) = {
            let mut held = self.sem.in_use.lock().unwrap_or_else(|e| e.into_inner());
            debug_assert!(held.count > 0);
            held.count = held.count.saturating_sub(1);
            held.bytes = held.bytes.saturating_sub(self.charge);
            if self.outside {
                held.outside = held.outside.saturating_sub(1);
                held.outside_bytes = held.outside_bytes.saturating_sub(self.charge);
            }
            #[cfg(test)]
            self.sem.changed();
            let mut by_rss = self.sem.by_rss.lock().unwrap_or_else(|e| e.into_inner());
            let has_by_rss = by_rss.is_some();
            if held.count == 0
                && let Some(r) = by_rss.as_mut()
            {
                // Refresh `base` before releasing the locks so a concurrent arrival while
                // `trim_glibc_heaps` runs still sees a fresh baseline.
                r.base = (r.rss)();
            }
            drop(by_rss);
            if !has_by_rss {
                self.sem.released.notify_one();
            }
            (has_by_rss, held.count == 0)
        };
        if has_by_rss {
            // Return freed glibc per-thread arena pages from finished driver compiles outside the
            // semaphore locks, then refresh `base` again if still idle so it reflects post-trim RSS.
            trim_glibc_heaps(drained_all);
            let held = self.sem.in_use.lock().unwrap_or_else(|e| e.into_inner());
            if drained_all && held.count == 0 {
                let mut by_rss = self.sem.by_rss.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(r) = by_rss.as_mut() {
                    r.base = (r.rss)();
                }
            }
            drop(held);
            // Smaller compiles may fit where this one was, more than one of them.
            self.sem.released.notify_all();
        }
    }
}

pub(crate) fn workers() -> usize {
    let n = match WORKERS.load(Ordering::Relaxed) {
        0 => match worker_processors() {
            0 => host_threads()
                .saturating_sub(TITLE_PROCESSORS.count_ones() as usize)
                .max(1),
            n => n,
        },
        n => n,
    };
    crate::d3d12x::backend::compile_policy().clamp_workers(
        n,
        host_threads(),
        is_full_width(),
        crate::d3d12x::backend::compile_limit_override(),
    )
}

pub(crate) fn inline_limit() -> usize {
    host_threads().saturating_sub(workers()).max(1)
}

#[doc(hidden)]
pub fn set_pool_workers(n: usize) {
    WORKERS.store(n.max(1), Ordering::Relaxed);
}

#[doc(hidden)]
pub fn drain_pool() {
    let p = pool();
    let mut q = lock(p);
    while !q.urgent.is_empty() || !q.first.is_empty() || !q.later.is_empty() || q.running > 0 {
        q = p.idle.wait(q).unwrap_or_else(|e| e.into_inner());
    }
}

fn lock(p: &Pool) -> MutexGuard<'_, Queues> {
    p.queue.lock().unwrap_or_else(|e| e.into_inner())
}

/// A compile worker's place beside the title (#1627 N23d): on the workers' processors where the
/// host partitions them, and at the lowest nice, so a burst of compiles takes only what the
/// title's threads leave. Full width (the title waits on the pool) keeps both.
fn beside_the_title() {
    if FULL_WIDTH.load(Ordering::Relaxed) {
        return;
    }
    crate::topology::pin_background_worker();
    say_nice("a pipeline compile worker", pengvin_linux::thread::lower_current(WORKER_NICE), WORKER_NICE);
}

const WORKER_NICE: i32 = 19;

fn say_nice(who: &str, now: i32, asked: i32) {
    static SAID: std::sync::Once = std::sync::Once::new();
    if now < asked {
        SAID.call_once(|| tracing::warn!(now, asked, "{who} kept a priority above the one asked"));
    }
}

fn work(pool: &'static Pool) {
    WORKER.with(|w| w.set(true));
    beside_the_title();
    loop {
        let (job, first) = {
            let mut q = lock(pool);
            loop {
                let taken = q.urgent.pop_front().map(|job| (job, false))
                    .or_else(|| q.first.pop_front().map(|job| (job, true)))
                    .or_else(|| q.later.pop_front().map(|job| (job, false)));
                if let Some(taken) = taken {
                    q.running += 1;
                    break taken;
                }
                q = pool.ready.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        run(pool, job, first);
    }
}

fn run(pool: &Pool, job: Job, first: bool) {
    FIRST_LANE.with(|f| f.set(first));
    let started = std::time::Instant::now();
    let compiling = pengvin_probe::span!("pipeline: a compile job");
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
    compiling.end();
    TALLY.busy(started.elapsed());
    FIRST_LANE.with(|f| f.set(false));
    log_window();
    let mut q = lock(pool);
    q.running -= 1;
    if q.running == 0 && q.urgent.is_empty() && q.first.is_empty() && q.later.is_empty() {
        pool.idle.notify_all();
    }
}

fn pool() -> &'static Pool {
    POOL.get_or_init(|| Pool {
        queue: Mutex::new(Queues::default()),
        ready: Condvar::new(),
        idle: Condvar::new(),
    })
}

pub(crate) fn submit(job: impl FnOnce() + Send + 'static) {
    push(Box::new(job), Lane::First);
}

pub(crate) fn submit_later(job: impl FnOnce() + Send + 'static) {
    push(Box::new(job), Lane::Later);
}

pub(crate) fn submit_urgent(job: impl FnOnce() + Send + 'static) {
    push(Box::new(job), Lane::Urgent);
}

enum Lane {
    Urgent,
    First,
    Later,
}

fn push(job: Job, lane: Lane) {
    static STARTED: OnceLock<()> = OnceLock::new();
    let p = pool();
    STARTED.get_or_init(|| {
        let _ = STARTED_AT.set(std::time::Instant::now());
        let n = workers();
        tracing::info!(
            workers = n,
            processors = %crate::topology::worker_cpus().map_or_else(|| "any".to_string(), |cpus| cpus.to_string()),
            inline = inline_limit(),
            "pipeline compile pool"
        );
        for i in 0..n {
            let _ = crate::host_thread::spawn(pengvin_linux::thread::Class::Compile, format!("pengvin-compile-{i}"), move || work(pool()));
        }
    });
    {
        let mut q = lock(p);
        match lane {
            Lane::Urgent => q.urgent.push_back(job),
            Lane::First => q.first.push_back(job),
            Lane::Later => q.later.push_back(job),
        }
    }
    p.ready.notify_one();
}

#[cfg(test)]
mod trim_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    #[test]
    fn trim_gate_enforces_cooldown_force_and_exclusion() {
        let gate = TrimGate::new();
        let now = AtomicU64::new(0);
        let calls = AtomicUsize::new(0);
        let run = |force: bool| {
            gate.try_run(
                || now.load(Ordering::Relaxed),
                force,
                || {
                    calls.fetch_add(1, Ordering::Relaxed);
                },
            )
        };

        assert!(run(false), "first non-forced trim runs");
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        now.store(499, Ordering::Relaxed);
        assert!(!run(false), "non-forced trim within 500 ms cooldown is skipped");
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        now.store(100, Ordering::Relaxed);
        assert!(run(true), "forced trim runs regardless of cooldown");
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        now.store(599, Ordering::Relaxed);
        assert!(!run(false), "cooldown resets from the forced trim completion");
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        now.store(600, Ordering::Relaxed);
        assert!(run(false), "non-forced trim runs once cooldown elapses");
        assert_eq!(calls.load(Ordering::Relaxed), 3);

        // A concurrent caller arriving while a trim is in flight must bail out immediately.
        now.store(2000, Ordering::Relaxed);
        let mut inner_ran = true;
        assert!(gate.try_run(
            || now.load(Ordering::Relaxed),
            false,
            || {
                inner_ran = gate.try_run(
                    || now.load(Ordering::Relaxed),
                    true,
                    || {
                        calls.fetch_add(1, Ordering::Relaxed);
                    },
                );
                calls.fetch_add(1, Ordering::Relaxed);
            },
        ));
        assert!(!inner_ran, "concurrent caller must not bypass trimming exclusion");
        assert_eq!(calls.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn heavy_permit_drop_refreshes_base_before_and_after_trim() {
        static STEP: AtomicUsize = AtomicUsize::new(0);
        fn fake_rss() -> Option<u64> {
            const SAMPLES: [u64; 4] = [500, 400, 300, 200];
            let i = STEP.fetch_add(1, Ordering::SeqCst);
            Some(SAMPLES[i.min(SAMPLES.len() - 1)])
        }

        STEP.store(0, Ordering::SeqCst);
        let sem = HeavySemaphore::new(4);
        sem.set_admission(
            HeavyAdmission::ByRss {
                charge: HeavyCharge {
                    per_word: 1,
                    min: 1,
                    max: 100,
                },
                budget: 10_000,
                limit: 10_000,
                cap: 4,
            },
            fake_rss,
        );
        assert_eq!(sem.by_rss.lock().unwrap().unwrap().base, Some(500));

        // While a second permit remains held, dropping the first must not overwrite `base`.
        let p1 = sem.acquire_as(10, false);
        let p2 = sem.acquire_as(10, false);
        drop(p1);
        assert_eq!(sem.by_rss.lock().unwrap().unwrap().base, Some(500));

        // Dropping the last permit refreshes `base` pre-trim under the locks and again post-trim
        // while still idle, consuming two RSS readings (300 -> 200).
        let calls_before = STEP.load(Ordering::SeqCst);
        drop(p2);
        let calls_after = STEP.load(Ordering::SeqCst);
        assert_eq!(calls_after - calls_before, 2, "expected pre-trim and post-trim base refresh");
        assert_eq!(sem.by_rss.lock().unwrap().unwrap().base, Some(200));
    }
}
