//! shortcut: event offsets are ignored (every event is at the tick or the
//! flip).

use pengvin_probe::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::object::{E_INVALIDARG, E_POINTER, HRESULT, S_OK, This};
use crate::vk::{VkContext, ffi::*};

const ORIGIN: u32 = 0;
const FLIP: u32 = 2;
static LIVE_INTERVAL_NS: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn set_live_interval_ms(ms: Option<f64>) {
    let ns = match ms {
        None => u64::MAX,
        Some(v) => (v.clamp(0.0, 1000.0) * 1e6).round() as u64,
    };
    LIVE_INTERVAL_NS.store(ns, Ordering::SeqCst);
    let policy = crate::pacing::policy();
    policy.set_asked(asked().map(|d| d.as_nanos() as u64));
    tracing::info!(interval_ns = policy.interval(), "frame interval updated live from PengVIn menu");
}

fn asked() -> Option<Duration> {
    let live = LIVE_INTERVAL_NS.load(Ordering::Acquire);
    if live != u64::MAX {
        return Some(Duration::from_nanos(live));
    }
    pengvin_loader::frame_rate::asked_interval_ms().map(|ms| Duration::from_nanos((ms * 1e6).round() as u64))
}

pub(crate) fn present_limit() -> Option<u64> {
    crate::settings::settings().present_limit.map(std::num::NonZeroU64::get)
}

pengvin_core::bounded!(
    pub struct DrawRange([u64; 2]),
    draws if draws[0] <= draws[1],
    "[low, high] draws a frame, low not above high"
);

pub(crate) fn first_presented(flag: &std::sync::atomic::AtomicBool, presented: bool) -> bool {
    presented && !flag.swap(true, Ordering::Relaxed)
}

static WORLD: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub fn scripted_world() -> Option<std::time::Duration> {
    WORLD.get().map(std::time::Instant::elapsed)
}

pub(crate) fn scripted_present() {
    static RANGE: std::sync::LazyLock<Option<(u64, u64)>> = std::sync::LazyLock::new(|| {
        let [low, high] = crate::settings::settings().world_draws?.get();
        Some((low, high))
    });
    static LAST: AtomicU64 = AtomicU64::new(0);
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static MATCHES: AtomicU64 = AtomicU64::new(0);
    let Some((min, max)) = *RANGE else { return };
    if WORLD.get().is_none() && FRAMES.fetch_add(1, Ordering::Relaxed).is_multiple_of(16) {
        let draws = crate::d3d12x::drawn();
        let prior = LAST.swap(draws, Ordering::Relaxed);
        let mean = draws.saturating_sub(prior) / 16;
        if prior != 0 && (min..=max).contains(&mean) {
            if MATCHES.fetch_add(1, Ordering::Relaxed) == 1 {
                WORLD.get_or_init(|| {
                    tracing::info!(mean, "scripted world ready");
                    std::time::Instant::now()
                });
            }
        } else {
            MATCHES.store(0, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    Accepted,
    Rejected,
    NoSurface,
}

impl PresentOutcome {
    fn from_wsi(result: crate::vk::VkResult) -> Self {
        use crate::vk::ffi::{VK_SUBOPTIMAL_KHR, VK_SUCCESS};
        match result {
            VK_SUCCESS | VK_SUBOPTIMAL_KHR => Self::Accepted,
            _ => Self::Rejected,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentTiming {
    pub cpu_busy_ns: Option<u64>,
    pub gpu_busy_ns: Option<u64>,
    pub gpu_span_ns: Option<u64>,
    pub gfx_busy_ns: Option<u64>,
    pub gpu_status: GpuTimingStatus,
    pub title_queries_lost: u64,
    pub composition_gpu_span_ns: Option<u64>,
    pub composition_query_lost: bool,
    pub hud_cpu_present_ns: Option<u64>,
    pub hud_gpu_compose_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuTimingStatus {
    Measured,
    #[default]
    IncompleteWindow,
    MissingQuery,
    NoCommonDomain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentSample {
    pub epoch: u64,
    pub seq: u64,
    pub at_ns: u64,
    pub present_id: u64,
    pub outcome: PresentOutcome,
    pub draws: u64,
    pub urgent_compiles: u64,
    pub urgent_links: u64,
    pub hold_ns: u64,
    pub timing: PresentTiming,
}

pub struct PresentSamples {
    pub samples: Vec<PresentSample>,
    pub hud_samples: Vec<HudSample>,
    pub hud_sampler_incomplete: bool,
    pub newly_lost_events: u64,
}

#[derive(Clone, Copy)]
pub struct HudSample {
    pub start_ns: u64,
    pub end_ns: u64,
}

pub(crate) fn begin_hud_sample() -> Option<(u64, u64)> {
    let generation = PRESENT_GENERATION.load(Ordering::Acquire);
    if generation == 0 {
        return None;
    }
    let mut slot = present_sampler();
    let sampler = slot.as_mut().filter(|sampler| {
        sampler.run.generation == generation && sampler.closing.is_none()
    })?;
    sampler.hud_in_flight += 1;
    Some((generation, monotonic_ns()))
}

pub(crate) fn finish_hud_sample(stamp: Option<(u64, u64)>) {
    let Some((generation, start)) = stamp else { return };
    let end = monotonic_ns();
    let mut slot = present_sampler();
    let Some(sampler) = slot.as_mut().filter(|sampler| sampler.run.generation == generation) else {
        return;
    };
    sampler.hud_in_flight -= 1;
    if sampler.hud_samples.len() >= PRESENT_BUFFER_CAPACITY {
        sampler.lost += 1;
    } else {
        sampler.hud_samples.push(HudSample {
            start_ns: start.saturating_sub(sampler.origin_ns),
            end_ns: end.saturating_sub(sampler.origin_ns),
        });
    }
}

const PRESENT_BUFFER_CAPACITY: usize = 4096;
const URGENT_WORK_BUFFER_CAPACITY: usize = 4096;
const QUERY_PRESENT_LIMIT: u64 = 8;
const TITLE_QUERY_LIMIT: usize = 256;
const CLOSE_LIMIT_NS: u64 = 500_000_000;
type ChildSampler = PresentSampler<fn() -> u64>;
static PRESENT_SAMPLER: Mutex<Option<ChildSampler>> = Mutex::new(None);
/// Held by a test that starts a sampling run, or presents while one could run: the sampler is the process's.
#[cfg(test)]
pub(crate) static SAMPLE_TEST: Mutex<()> = Mutex::new(());
static PRESENT_GENERATION: AtomicU64 = AtomicU64::new(0);
static CURRENT_PRESENT_ATTEMPT_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
static STALE_PRESENT_RESULTS: AtomicU64 = AtomicU64::new(0);

/// Start a fresh run using the loader's epoch and the collector's clock origin and sequence allocator.
pub fn start_present_sampling(
    run_id: &str,
    epoch: u64,
    origin_ns: u64,
    next_seq: fn() -> u64,
) -> bool {
    if run_id.is_empty() || origin_ns > monotonic_ns() {
        return false;
    }
    let mut slot = present_sampler();
    if slot.is_some() {
        return false;
    }
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    *slot = Some(PresentSampler::new(
        SamplingRun {
            id: run_id.into(),
            epoch,
            generation,
        },
        origin_ns,
        next_seq,
        PRESENT_BUFFER_CAPACITY,
        URGENT_WORK_BUFFER_CAPACITY,
        crate::d3d12x::drawn(),
    ));
    PRESENT_GENERATION.store(generation, Ordering::Release);
    true
}

/// Drain available presents and incremental losses for the matching run.
pub fn drain_present_samples(run_id: &str) -> Option<PresentSamples> {
    let mut slot = present_sampler();
    let sampler = sampler_for_run(&mut slot, run_id)?;
    Some(sampler.drain(monotonic_ns(), false))
}

/// Close the matching run's sampling window at MeasureClosed. Repeated calls keep the original deadline.
pub fn begin_present_drain(run_id: &str) -> bool {
    let mut slot = present_sampler();
    let Some(sampler) = sampler_for_run(&mut slot, run_id) else {
        return false;
    };
    sampler.closing.get_or_insert_with(|| Closing {
        at_ns: monotonic_ns(),
        later_presents: 0,
    });
    true
}

/// Poll for the terminal batch, or finish immediately when called with `flight_finished` at FlightFinished.
pub fn try_stop_present_sampling(run_id: &str, flight_finished: bool) -> Option<PresentSamples> {
    let mut slot = present_sampler();
    let sampler = sampler_for_run(&mut slot, run_id)?;
    if flight_finished {
        return Some(stop(&mut slot));
    }
    let closing = sampler.closing.as_ref()?;
    let now_ns = monotonic_ns();
    if closing.later_presents >= QUERY_PRESENT_LIMIT || now_ns - closing.at_ns >= CLOSE_LIMIT_NS {
        return Some(stop(&mut slot));
    }
    sampler.resolve_queries(now_ns, false);
    if sampler.pending.is_empty() && sampler.in_flight == 0 && sampler.queued == 0
        && sampler.hud_in_flight == 0
    {
        return Some(stop(&mut slot));
    }
    None
}

/// Stop the matching run immediately on an error path, keeping available CPU and GPU samples.
pub fn stop_present_sampling(run_id: &str) -> Option<PresentSamples> {
    let mut slot = present_sampler();
    sampler_for_run(&mut slot, run_id)?;
    Some(stop(&mut slot))
}

/// Latest assigned attempt ID in the active run, including pending and unsuccessful attempts.
pub fn current_present_attempt_id() -> Option<u64> {
    let id = CURRENT_PRESENT_ATTEMPT_ID.load(Ordering::Relaxed);
    (id != 0).then_some(id)
}

/// Latest assigned attempt ID in the active run.
pub fn latest_present_id() -> Option<u64> {
    current_present_attempt_id()
}

fn sampler_for_run<'a>(
    slot: &'a mut Option<ChildSampler>,
    run_id: &str,
) -> Option<&'a mut ChildSampler> {
    slot.as_mut()
        .filter(|sampler| sampler.run.id.as_ref() == run_id)
}

fn stop(slot: &mut Option<ChildSampler>) -> PresentSamples {
    let mut sampler = slot.take().expect("active present sampler");
    PRESENT_GENERATION.store(0, Ordering::Release);
    CURRENT_PRESENT_ATTEMPT_ID.store(0, Ordering::Relaxed);
    sampler.lost += sampler.in_flight + sampler.queued;
    sampler.drain(monotonic_ns(), true)
}

pub(crate) fn samples_presents() -> bool {
    PRESENT_GENERATION.load(Ordering::Acquire) != 0
}

/// Count discarded callbacks from retired epochs independently of any run's loss count.
pub fn stale_present_results() -> u64 {
    STALE_PRESENT_RESULTS.load(Ordering::Relaxed)
}

pub(crate) fn monotonic_ns() -> u64 {
    pengvin_linux::clock::monotonic().as_nanos() as u64
}

fn present_sampler() -> pengvin_probe::MutexGuard<'static, Option<ChildSampler>> {
    PRESENT_SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    static LAST_PRESENT_RETURN: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

pub(crate) struct PresentCall {
    epoch: u64,
    queued: Option<QueuedPresent>,
}

struct PresentBoundary {
    epoch: u64,
    id: u64,
    cpu_busy_ns: Option<u64>,
}

impl PresentCall {
    pub(crate) fn enter() -> Option<Self> {
        let epoch = PRESENT_GENERATION.load(Ordering::Acquire);
        if epoch == 0 {
            return None;
        }
        let now_ns = monotonic_ns();
        let cpu_busy_ns = LAST_PRESENT_RETURN.with(|last| {
            let (last_epoch, returned_ns) = last.get();
            (last_epoch == epoch).then(|| now_ns - returned_ns)
        });
        let mut slot = present_sampler();
        let sampler = slot.as_mut().filter(|sampler| sampler.run.generation == epoch)?;
        if let Some(closing) = sampler.closing.as_mut() {
            closing.later_presents += 1;
            return None;
        }
        let id = sampler.next_boundary;
        sampler.next_boundary += 1;
        sampler.prune_title_frames(id);
        sampler.queued += 1;
        let boundary = PresentBoundary {
            epoch,
            id,
            cpu_busy_ns,
        };
        Some(Self {
            epoch,
            queued: Some(QueuedPresent {
                boundary: Some(boundary),
                queued_at_ns: 0,
            }),
        })
    }

    pub(crate) fn queued(&mut self) -> Option<QueuedPresent> {
        self.queued.take()
    }
}

impl Drop for PresentCall {
    fn drop(&mut self) {
        LAST_PRESENT_RETURN.with(|last| last.set((self.epoch, monotonic_ns())));
    }
}

pub(crate) struct QueuedPresent {
    boundary: Option<PresentBoundary>,
    pub(crate) queued_at_ns: u64,
}

impl QueuedPresent {
    pub(crate) fn light() -> Option<Self> {
        crate::light::enabled().then_some(Self { boundary: None, queued_at_ns: 0 })
    }

    pub(crate) fn begin(mut self, hold_ns: u64) -> Option<PresentAttempt> {
        let boundary = self.boundary.take()?;
        let mut slot = present_sampler();
        let sampler = slot
            .as_mut()
            .filter(|sampler| sampler.run.generation == boundary.epoch)?;
        sampler.queued -= 1;
        let present_id = sampler.begin();
        CURRENT_PRESENT_ATTEMPT_ID.store(present_id, Ordering::Relaxed);
        Some(PresentAttempt { boundary, present_id, hold_ns })
    }
}

impl Drop for QueuedPresent {
    fn drop(&mut self) {
        if let Some(boundary) = &self.boundary
            && let Some(sampler) = present_sampler()
                .as_mut()
                .filter(|sampler| sampler.run.generation == boundary.epoch)
        {
            sampler.queued -= 1;
            sampler.title_frames.remove(&boundary.id);
        }
    }
}

pub(crate) struct PresentAttempt {
    boundary: PresentBoundary,
    present_id: u64,
    hold_ns: u64,
}

impl PresentAttempt {
    pub(crate) fn id(&self) -> u64 {
        self.present_id
    }

    pub(crate) fn key(&self) -> QueryKey {
        QueryKey { generation: self.boundary.epoch, present_id: self.present_id }
    }

    pub(crate) fn wsi(
        mut self,
        result: VkResult,
        composition: CompositionTiming,
        common_clock: bool,
        hud: HudPresent,
    ) {
        self.finish(
            Some(PresentOutcome::from_wsi(result)),
            composition,
            common_clock,
            hud,
        );
    }

    pub(crate) fn unobserved(mut self) {
        self.finish(None, CompositionTiming::Unavailable, false, HudPresent::default());
    }

    fn finish(
        &mut self,
        outcome: Option<PresentOutcome>,
        composition: CompositionTiming,
        common_clock: bool,
        hud: HudPresent,
    ) {
        let at_ns = monotonic_ns();
        let draws = crate::d3d12x::drawn();
        let present_id = std::mem::take(&mut self.present_id);
        let boundary = self.boundary.id;
        let mut slot = present_sampler();
        if let Some(sampler) = slot
            .as_mut()
            .filter(|sampler| sampler.run.generation == self.boundary.epoch)
        {
            // A batch enqueued under this boundary may still be waiting on a fence. Letting it
            // arrive after the timing is captured would leave it orphaned and this present short
            // of the GPU time it caused, so the sample waits for it instead.
            let deferred = (sampler.title_outstanding.get(&boundary).copied().unwrap_or(0) != 0)
                .then_some(DeferredTitle {
                    boundary,
                    common_clock,
                });
            let mut title = if deferred.is_some() {
                TitleTiming::default()
            } else {
                sampler.title_frames.remove(&boundary).unwrap_or_default()
            };
            title.common_clock = common_clock;
            let complete_window = boundary > 1
                && sampler.next_boundary - boundary <= QUERY_PRESENT_LIMIT + 1;
            sampler.finish(
                present_id,
                outcome,
                at_ns,
                draws,
                self.hold_ns,
                self.boundary.cpu_busy_ns,
                composition,
                title,
                complete_window,
                hud,
                deferred,
            );
        } else {
            STALE_PRESENT_RESULTS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn refresh_queries(&self) {
        let mut slot = present_sampler();
        if let Some(sampler) = slot
            .as_mut()
            .filter(|sampler| sampler.run.generation == self.boundary.epoch)
        {
            sampler.resolve_queries(monotonic_ns(), false);
        }
    }
}

impl Drop for PresentAttempt {
    fn drop(&mut self) {
        if self.present_id != 0 {
            self.finish(
                Some(PresentOutcome::NoSurface),
                CompositionTiming::Unavailable,
                false,
                HudPresent::default(),
            );
        }
    }
}

struct Closing {
    at_ns: u64,
    later_presents: u64,
}

pub(crate) enum CompositionTiming {
    Unavailable,
    Lost,
    Pending {
        query: Arc<CompositionQuery>,
        submitted_ns: u64,
        with_hud: bool,
    },
}

#[derive(Default)]
pub(crate) struct HudPresent {
    pub cpu_ns: Option<u64>,
    pub no_plane: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueryKey {
    generation: u64,
    present_id: u64,
}

impl QueryKey {
    fn read<T>(self, requested: Self, read: impl FnOnce() -> Result<T, ()>) -> Result<T, ()> {
        if self != requested {
            return Err(());
        }
        read()
    }
}

type ResetQueryPool = unsafe extern "system" fn(VkDevice, VkQueryPool, u32, u32);

pub(crate) struct CompositionClock {
    valid_bits: u32,
    reset: ResetQueryPool,
}

impl CompositionClock {
    pub(crate) fn for_queue(ctx: &VkContext, queue_family: u32) -> Option<Self> {
        let inst = &ctx.inst;
        let mut vk12: VkPhysicalDeviceVulkan12Features = unsafe { std::mem::zeroed() };
        vk12.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES;
        let mut features: VkPhysicalDeviceFeatures2 = unsafe { std::mem::zeroed() };
        features.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
        features.pNext = (&mut vk12 as *mut VkPhysicalDeviceVulkan12Features).cast();
        unsafe { (inst.get_physical_device_features2)(ctx.physical_device, &mut features) };
        if vk12.hostQueryReset == 0
            || !ctx.timestamp_period_ns.is_finite()
            || ctx.timestamp_period_ns <= 0.0
        {
            return None;
        }
        let mut count = 0;
        unsafe {
            (inst.get_physical_device_queue_family_properties)(
                ctx.physical_device,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        let mut families = vec![VkQueueFamilyProperties::default(); count as usize];
        unsafe {
            (inst.get_physical_device_queue_family_properties)(
                ctx.physical_device,
                &mut count,
                families.as_mut_ptr(),
            )
        };
        let valid_bits = families.get(queue_family as usize)?.timestampValidBits;
        if !(1..=64).contains(&valid_bits) {
            return None;
        }
        let reset =
            unsafe { load_device_fn(inst.get_device_proc_addr, ctx.device, c"vkResetQueryPool") }?;
        Some(Self { valid_bits, reset })
    }

    pub(crate) fn allocate(&self, ctx: &'static VkContext) -> Option<Arc<CompositionQuery>> {
        self.allocate_queries(ctx, 2)
    }

    pub(crate) fn allocate_present(&self, ctx: &'static VkContext) -> Option<Arc<CompositionQuery>> {
        self.allocate_queries(ctx, 4)
    }

    fn allocate_queries(&self, ctx: &'static VkContext, count: u32) -> Option<Arc<CompositionQuery>> {
        let info = VkQueryPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            queryType: VK_QUERY_TYPE_TIMESTAMP,
            queryCount: count,
            pipelineStatistics: 0,
        };
        let mut pool = VK_NULL_HANDLE;
        let result =
            unsafe { (ctx.dev.create_query_pool)(ctx.device, &info, std::ptr::null(), &mut pool) };
        (result == VK_SUCCESS).then(|| {
            Arc::new(CompositionQuery {
                key: QueryKey { generation: 0, present_id: 0 },
                observed: AtomicBool::new(false),
                ctx,
                pool,
                count,
                valid_bits: self.valid_bits,
            })
        })
    }

    pub(crate) fn reset(&self, query: &mut CompositionQuery, epoch: u64) {
        self.reset_present(query, QueryKey { generation: epoch, present_id: 0 });
    }

    pub(crate) fn reset_present(&self, query: &mut CompositionQuery, key: QueryKey) {
        if query.key.generation != 0
            && query.key.generation != key.generation
            && !*query.observed.get_mut()
            && matches!(query.read_values(0), Ok(Some(_)))
        {
            STALE_PRESENT_RESULTS.fetch_add(1, Ordering::Relaxed);
        }
        query.key = key;
        *query.observed.get_mut() = false;
        unsafe { (self.reset)(query.ctx.device, query.pool, 0, query.count) };
    }
}

pub(crate) struct CompositionQuery {
    key: QueryKey,
    observed: AtomicBool,
    ctx: &'static VkContext,
    pub(crate) pool: VkQueryPool,
    count: u32,
    valid_bits: u32,
}

impl CompositionQuery {
    pub(crate) fn duration_ns(&self, elapsed_ns: u64) -> Result<Option<u64>, ()> {
        self.read(self.key, 0, elapsed_ns)
    }

    fn read(&self, key: QueryKey, first: u32, elapsed_ns: u64) -> Result<Option<u64>, ()> {
        self.key.read(key, || {
            let Some(stamps) = self.read_values(first)? else {
                return Ok(None);
            };
            timestamp_span(stamps, self.valid_bits, f64::from(self.ctx.timestamp_period_ns), elapsed_ns)
                .map(Some)
                .ok_or(())
        })
    }

    fn read_values(&self, first: u32) -> Result<Option<[u64; 2]>, ()> {
        let mut stamps = [0u64; 2];
        let result = unsafe {
            (self.ctx.dev.get_query_pool_results)(
                self.ctx.device,
                self.pool,
                first,
                2,
                size_of_val(&stamps),
                stamps.as_mut_ptr().cast(),
                size_of::<u64>() as u64,
                VK_QUERY_RESULT_64_BIT,
            )
        };
        if result != VK_NOT_READY {
            self.observed.store(true, Ordering::Relaxed);
        }
        match result {
            VK_SUCCESS => Ok(Some(stamps)),
            VK_NOT_READY => Ok(None),
            _ => Err(()),
        }
    }
}

impl Drop for CompositionQuery {
    fn drop(&mut self) {
        unsafe { (self.ctx.dev.destroy_query_pool)(self.ctx.device, self.pool, std::ptr::null()) };
    }
}

fn timestamp_span(
    [start, end]: [u64; 2],
    valid_bits: u32,
    period_ns: f64,
    elapsed_ns: u64,
) -> Option<u64> {
    let mask = u64::MAX >> (64 - valid_bits);
    let wrap_ns = (mask as f64 + 1.0) * period_ns;
    let elapsed_ns = elapsed_ns as f64 + period_ns;
    let span_ns = (end.wrapping_sub(start) & mask) as f64 * period_ns;
    (elapsed_ns < wrap_ns && span_ns <= elapsed_ns).then(|| span_ns.round() as u64)
}

/// The present boundary a title batch enqueued now will be attributed to, if sampling is active.
///
/// A batch may sit behind a fence and be sent after the title has already presented, so the
/// submission must carry the epoch and boundary it was enqueued under, not the ones current when
/// it is sent. `batches` is how many submissions of that enqueue will report a title timing, so a
/// present whose batches are still outstanding is finalized only once they have all arrived.
pub(crate) fn present_boundary(batches: u64) -> Option<PresentMark> {
    let epoch = PRESENT_GENERATION.load(Ordering::Acquire);
    if epoch == 0 {
        return None;
    }
    let mut slot = present_sampler();
    let sampler = slot
        .as_mut()
        .filter(|sampler| sampler.run.generation == epoch && sampler.closing.is_none())?;
    let boundary = sampler.next_boundary;
    if batches != 0 {
        *sampler.title_outstanding.entry(boundary).or_default() += batches;
    }
    Some(PresentMark { epoch, boundary })
}

/// A title batch's place in the sampled run, captured when its command lists are enqueued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PresentMark {
    pub(crate) epoch: u64,
    pub(crate) boundary: u64,
}

pub(crate) fn record_title_submission(
    mark: PresentMark,
    graphics: bool,
    query: Option<Arc<CompositionQuery>>,
) -> bool {
    let now_ns = monotonic_ns();
    let mut slot = present_sampler();
    let Some(sampler) = slot
        .as_mut()
        .filter(|sampler| sampler.run.generation == mark.epoch)
    else {
        STALE_PRESENT_RESULTS.fetch_add(1, Ordering::Relaxed);
        return false;
    };
    // This enqueue has now reported, whether it is timed or dropped below.
    if let Some(outstanding) = sampler.title_outstanding.get_mut(&mark.boundary) {
        *outstanding = outstanding.saturating_sub(1);
        if *outstanding == 0 {
            sampler.title_outstanding.remove(&mark.boundary);
        }
    }
    if sampler.closing.is_some() && mark.boundary >= sampler.next_boundary {
        // A present that did not enter before the close is not part of the measured window; one
        // that did still is, and the closing drain keeps resolving its queries.
        return false;
    }
    let frame = sampler.title_frames.entry(mark.boundary).or_default();
    if let Some(query) = query.filter(|_| frame.pending.len() < TITLE_QUERY_LIMIT) {
        frame.pending.push(TitleQuery {
            graphics,
            query: TitleQuerySource::Device(query),
            submitted_ns: now_ns,
        });
    } else {
        frame.lose(graphics);
    }
    true
}

#[derive(Clone)]
struct TitleQuery {
    graphics: bool,
    query: TitleQuerySource,
    submitted_ns: u64,
}

#[derive(Clone)]
enum TitleQuerySource {
    Device(Arc<CompositionQuery>),
    #[cfg(test)]
    Waiting,
}

impl TitleQuery {
    fn read(&self) -> Result<Option<TickSpan>, ()> {
        let query = match &self.query {
            TitleQuerySource::Device(query) => query,
            #[cfg(test)]
            TitleQuerySource::Waiting => return Ok(None),
        };
        Ok(query.read_values(0)?.map(|values| TickSpan {
            values,
            graphics: self.graphics,
            submitted_ns: self.submitted_ns,
            valid_bits: query.valid_bits,
            period_ns: f64::from(query.ctx.timestamp_period_ns),
        }))
    }
}

#[derive(Default, Clone)]
struct TitleTiming {
    pending: Vec<TitleQuery>,
    spans: Vec<TickSpan>,
    queries_lost: u64,
    gfx_lost: bool,
    common_clock: bool,
}

impl TitleTiming {
    fn lose(&mut self, graphics: bool) {
        self.queries_lost += 1;
        self.gfx_lost |= graphics;
    }

    fn resolve(&mut self, expired: bool) -> bool {
        let mut lost = 0;
        let mut gfx_lost = false;
        self.pending.retain(|item| {
            match item.read() {
                Ok(Some(span)) => self.spans.push(span),
                Ok(None) if !expired => return true,
                _ => {
                    lost += 1;
                    gfx_lost |= item.graphics;
                }
            }
            false
        });
        self.queries_lost += lost;
        self.gfx_lost |= gfx_lost;
        self.pending.is_empty()
    }

    fn summarize(&self, now_ns: u64, complete_window: bool, timing: &mut PresentTiming) {
        timing.title_queries_lost = self.queries_lost;
        if !complete_window {
            return;
        }
        if !self.gfx_lost {
            let graphics: Vec<_> = self
                .spans
                .iter()
                .copied()
                .filter(|span| span.graphics)
                .collect();
            if self.common_clock || graphics.len() <= 1 {
                timing.gfx_busy_ns = union_timestamps(&graphics, now_ns).map(|(busy, _)| busy);
            }
        }
        if self.queries_lost != 0 {
            timing.gpu_status = GpuTimingStatus::MissingQuery;
        } else if self.common_clock {
            if let Some((busy, span)) = union_timestamps(&self.spans, now_ns) {
                timing.gpu_busy_ns = Some(busy);
                timing.gpu_span_ns = Some(span);
                timing.gpu_status = GpuTimingStatus::Measured;
            } else {
                timing.gpu_status = GpuTimingStatus::NoCommonDomain;
            }
        } else {
            timing.gpu_status = GpuTimingStatus::NoCommonDomain;
        }
    }
}

#[derive(Clone, Copy)]
struct TickSpan {
    values: [u64; 2],
    graphics: bool,
    submitted_ns: u64,
    valid_bits: u32,
    period_ns: f64,
}

fn union_timestamps(spans: &[TickSpan], now_ns: u64) -> Option<(u64, u64)> {
    let Some(first) = spans.first() else {
        return Some((0, 0));
    };
    let bits = spans.iter().map(|span| span.valid_bits).min()?;
    let earliest_submit = spans.iter().map(|span| span.submitted_ns).min()?;
    let elapsed_ns = now_ns.saturating_sub(earliest_submit) as f64 + first.period_ns;
    let modulus = 1i128 << bits;
    if elapsed_ns >= (modulus / 2) as f64 * first.period_ns {
        return None;
    }
    let mut ordered = Vec::with_capacity(spans.len());
    for span in spans {
        if span.period_ns != first.period_ns {
            return None;
        }
        let [start, end] = span.values.map(i128::from);
        let epoch = i128::from(first.values[0]);
        let relative = (start - epoch + modulus / 2).rem_euclid(modulus) - modulus / 2;
        ordered.push((relative, relative + (end - start).rem_euclid(modulus)));
    }
    ordered.sort_unstable();
    let (begin, mut end) = ordered[0];
    let mut busy = end - begin;
    for &(start, stop) in &ordered[1..] {
        busy += (stop - end.max(start)).max(0);
        end = end.max(stop);
    }
    let span_ns = (end - begin) as f64 * first.period_ns;
    (span_ns <= elapsed_ns).then(|| {
        (
            (busy as f64 * first.period_ns).round() as u64,
            span_ns.round() as u64,
        )
    })
}

struct BufferedSample {
    sample: PresentSample,
    composition: CompositionTiming,
    title: TitleTiming,
    complete_window: bool,
    /// Present whose title timing is still waiting for an enqueued batch to report.
    deferred: Option<DeferredTitle>,
}

/// A title timing whose batch was still enqueued when the present finished.
#[derive(Clone, Copy)]
struct DeferredTitle {
    boundary: u64,
    common_clock: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum UrgentWork {
    Compile,
    Link,
}

pub(crate) fn benchmark_urgent_work(work: UrgentWork) {
    match work {
        UrgentWork::Compile => crate::light::Counter::Compile,
        UrgentWork::Link => crate::light::Counter::Link,
    }.add(1);
    let epoch = PRESENT_GENERATION.load(Ordering::Acquire);
    if epoch != 0
        && let Some(sampler) = present_sampler()
            .as_mut()
            .filter(|sampler| sampler.run.generation == epoch && sampler.closing.is_none())
    {
        sampler.urgent_work(work, monotonic_ns());
    }
}

struct SamplingRun {
    id: Box<str>,
    epoch: u64,
    generation: u64,
}

struct PresentSampler<NextSequence> {
    hud_samples: Vec<HudSample>,
    hud_in_flight: usize,
    run: SamplingRun,
    closing: Option<Closing>,
    origin_ns: u64,
    next_seq: NextSequence,
    next_present_id: u64,
    next_boundary: u64,
    title_frames: BTreeMap<u64, TitleTiming>,
    /// Batches enqueued per boundary that have not reported a title timing yet.
    title_outstanding: BTreeMap<u64, u64>,
    in_flight: u64,
    queued: u64,
    last_draws: u64,
    work: VecDeque<(u64, UrgentWork)>,
    samples: Vec<PresentSample>,
    pending: VecDeque<BufferedSample>,
    capacity: usize,
    lost: u64,
}

impl<NextSequence: FnMut() -> u64> PresentSampler<NextSequence> {
    fn new(
        run: SamplingRun,
        origin_ns: u64,
        next_seq: NextSequence,
        capacity: usize,
        work_capacity: usize,
        draws: u64,
    ) -> Self {
        Self {
            hud_samples: Vec::new(),
            hud_in_flight: 0,
            run,
            closing: None,
            origin_ns,
            next_seq,
            next_present_id: 1,
            next_boundary: 1,
            title_frames: BTreeMap::new(),
            title_outstanding: BTreeMap::new(),
            in_flight: 0,
            queued: 0,
            last_draws: draws,
            work: VecDeque::with_capacity(work_capacity),
            samples: Vec::with_capacity(capacity),
            pending: VecDeque::with_capacity(QUERY_PRESENT_LIMIT as usize + 1),
            capacity,
            lost: 0,
        }
    }

    fn begin(&mut self) -> u64 {
        self.in_flight += 1;
        let id = self.next_present_id;
        self.next_present_id += 1;
        id
    }

    /// Drops title timings the present window has passed, keeping any a pending present is still
    /// waiting for. `next_boundary` runs ahead of `next_present_id` while presents are queued, so
    /// pruning a deferred count on that clock would clear it before `resolve_queries` expires the
    /// present, finalizing a sample as if its batch never existed.
    fn prune_title_frames(&mut self, id: u64) {
        let pending = &self.pending;
        let passed = |key: &u64| {
            id.saturating_sub(*key) > QUERY_PRESENT_LIMIT
                && !pending
                    .iter()
                    .any(|pending| pending.deferred.is_some_and(|d| d.boundary == *key))
        };
        self.title_frames.retain(|key, _| !passed(key));
        self.title_outstanding.retain(|key, _| !passed(key));
    }

    fn urgent_work(&mut self, work: UrgentWork, now_ns: u64) {
        if self.work.len() == self.work.capacity() {
            self.lost += 1;
        } else {
            self.work.push_back((now_ns, work));
        }
    }

    fn finish(
        &mut self,
        present_id: u64,
        outcome: Option<PresentOutcome>,
        now_ns: u64,
        draws: u64,
        hold_ns: u64,
        cpu_busy_ns: Option<u64>,
        composition: CompositionTiming,
        title: TitleTiming,
        complete_window: bool,
        hud: HudPresent,
        deferred: Option<DeferredTitle>,
    ) {
        self.in_flight -= 1;
        let (mut urgent_compiles, mut urgent_links) = (0, 0);
        while let Some((_, work)) = self.work.pop_front_if(|(at_ns, _)| *at_ns < now_ns) {
            match work {
                UrgentWork::Compile => urgent_compiles += 1,
                UrgentWork::Link => urgent_links += 1,
            }
        }
        let previous_draws = std::mem::replace(&mut self.last_draws, draws);
        let seq = (self.next_seq)();
        self.resolve_queries(now_ns, false);
        let Some(outcome) =
            outcome.filter(|_| self.samples.len() + self.pending.len() < self.capacity)
        else {
            self.lost += 1;
            return;
        };
        let sample = PresentSample {
            epoch: self.run.epoch,
            seq,
            at_ns: now_ns - self.origin_ns,
            present_id,
            outcome,
            draws: draws - previous_draws,
            urgent_compiles,
            urgent_links,
            hold_ns,
            timing: PresentTiming {
                cpu_busy_ns,
                hud_cpu_present_ns: hud.cpu_ns,
                hud_gpu_compose_ns: hud.no_plane.then_some(0),
                ..PresentTiming::default()
            },
        };
        self.pending.push_back(BufferedSample {
            sample,
            composition,
            title,
            complete_window,
            deferred,
        });
        if self.pending.len() == 1 {
            self.resolve_queries(now_ns, false);
        }
    }

    fn resolve_queries(&mut self, now_ns: u64, force: bool) {
        while let Some(pending) = self.pending.front_mut() {
            let expired =
                force || self.next_present_id - pending.sample.present_id > QUERY_PRESENT_LIMIT;
            if let Some(deferred) = pending.deferred {
                // A window closes once the batches enqueued under it have reported, or after the
                // same eight later presents an unfinished query gets.
                let outstanding = self
                    .title_outstanding
                    .get(&deferred.boundary)
                    .copied()
                    .unwrap_or(0);
                let adopted = if outstanding == 0 {
                    Some(self.title_frames.remove(&deferred.boundary).unwrap_or_default())
                } else if expired {
                    // Too late to wait: the outstanding batches are given up like a query that
                    // never completes, so this present cannot claim a measured GPU time it never
                    // saw. An entry a batch creates later is pruned by the present window.
                    let mut title = self
                        .title_frames
                        .get(&deferred.boundary)
                        .cloned()
                        .unwrap_or_default();
                    title.queries_lost = title.queries_lost.saturating_add(outstanding);
                    // The batches could have carried the graphics queue, so no partial graphics
                    // busy time may be reported either.
                    title.gfx_lost = true;
                    Some(title)
                } else {
                    None
                };
                let Some(mut title) = adopted else { break };
                title.common_clock = deferred.common_clock;
                pending.title = title;
                pending.deferred = None;
            }
            let timing = &mut pending.sample.timing;
            if !pending.title.resolve(expired) {
                break;
            }
            match &pending.composition {
                CompositionTiming::Unavailable => {}
                CompositionTiming::Lost => timing.composition_query_lost = true,
                CompositionTiming::Pending {
                    query,
                    submitted_ns,
                    with_hud,
                } => {
                    let key = QueryKey { generation: self.run.generation, present_id: pending.sample.present_id };
                    let elapsed = now_ns.saturating_sub(*submitted_ns);
                    match query.read(key, 0, elapsed) {
                        Ok(Some(span)) => timing.composition_gpu_span_ns = Some(span),
                        Ok(None) if !expired => break,
                        _ => timing.composition_query_lost = true,
                    }
                    if *with_hud {
                        match query.read(key, 2, elapsed) {
                            Ok(Some(span)) => timing.hud_gpu_compose_ns = Some(span),
                            Ok(None) if !expired => break,
                            _ => {}
                        }
                    }
                }
            }
            pending
                .title
                .summarize(now_ns, pending.complete_window, timing);
            self.samples
                .push(self.pending.pop_front().expect("pending front").sample);
        }
    }

    fn drain(&mut self, now_ns: u64, force: bool) -> PresentSamples {
        self.resolve_queries(now_ns, force);
        PresentSamples {
            samples: self.samples.drain(..).collect(),
            hud_samples: std::mem::take(&mut self.hud_samples),
            hud_sampler_incomplete: force && self.hud_in_flight != 0,
            newly_lost_events: std::mem::take(&mut self.lost),
        }
    }
}

static FRAME: AtomicU64 = AtomicU64::new(0);

/// Device method (slot 78): a frame every `length` microseconds, as the title asks; PengVIn's own interval, when its
/// settings ask one, in its place ([`asked`]). The period is how many intervals a frame may take to reach the screen,
/// not part of the rate.
pub(crate) extern "win64" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    period: u32,
    _flags: u32,
) -> HRESULT {
    let policy = crate::pacing::policy();
    policy.set_frame_interval(length);
    policy.set_asked(asked().map(|d| d.as_nanos() as u64));
    tracing::info!(interval_ns = policy.interval(), title_us = length, period, "frame interval");
    S_OK
}

pub(crate) extern "win64" fn schedule(
    _: This,
    kind: u32,
    offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    crate::pacing::policy().schedule_frame_event(kind, offset)
}

pub(crate) fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Device method (slot 80): the title's frame waits, as the pacing policy says ([`crate::pacing`]). An origin wait
/// begins a frame and hands out its token; a flip wait waits for the present of the token it is given.
pub(crate) extern "win64" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    if token.is_null() {
        return E_POINTER;
    }
    let _called = pengvin_probe::span!("the title's frame wait");
    let policy = crate::pacing::policy();
    match kind {
        ORIGIN => {
            let frame = policy.origin(timeout_ms, flags, || {
                let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
                pengvin_probe::frame(frame);
                frame
            });
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
            S_OK
        }
        FLIP => {
            // SAFETY: as above.
            let flip = unsafe { token.read() };
            policy.flip(flip, timeout_ms, flags, |point, left| match crate::d3d12x::backend::get() {
                Some(vk) => vk.wait_semaphores(&[point], false, left.unwrap_or(u64::MAX)),
                None => true,
            })
        }
        _ => E_INVALIDARG,
    }
}

/// Device method (slot 81): when a frame's origin and present happened, on the title's QueryPerformanceCounter.
pub(crate) extern "win64" fn statistics(
    _: This,
    token: u64,
    kinds: u32,
    count: *mut u32,
    out: *mut u8,
) -> HRESULT {
    crate::pacing::statistics(token, kinds, count, out.cast())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_hud_query_cannot_match_an_attempt_that_restarts_present_ids() {
        let old_attempt = QueryKey { generation: 1, present_id: 1 };
        let current_attempt = QueryKey { generation: 2, present_id: 1 };
        let late_hud_result = || Ok(Some(123));

        assert_eq!(old_attempt.read(current_attempt, late_hud_result), Err(()));
        assert_eq!(current_attempt.read(current_attempt, || Ok(Some(8))), Ok(Some(8)));
        assert_eq!(
            current_attempt.read(QueryKey { generation: 2, present_id: 2 }, late_hud_result),
            Err(())
        );
    }

    #[test]
    fn refused_and_lost_attempts_advance_boundaries_without_moving_work() {
        use crate::vk::ffi::{VK_ERROR_OUT_OF_DATE_KHR, VK_SUBOPTIMAL_KHR, VK_SUCCESS};

        let mut seq = 0;
        let mut sampler = PresentSampler::new(
            test_run(),
            1_000,
            || {
                seq += 1;
                seq
            },
            1,
            2,
            200,
        );
        let present = |sampler: &mut PresentSampler<_>, outcome, now, draws, hold| {
            let id = sampler.begin();
            sampler.finish(
                id,
                Some(outcome),
                now,
                draws,
                hold,
                None,
                CompositionTiming::Unavailable,
                TitleTiming::default(),
                false,
                HudPresent::default(),
                None,
            );
        };
        present(
            &mut sampler,
            PresentOutcome::from_wsi(VK_SUCCESS),
            1_010,
            207,
            3,
        );
        let first = sampler.drain(1_010, false);
        sampler.urgent_work(UrgentWork::Link, 1_015);
        sampler.urgent_work(UrgentWork::Compile, 1_020);
        sampler.urgent_work(UrgentWork::Link, 1_021);
        present(
            &mut sampler,
            PresentOutcome::from_wsi(VK_ERROR_OUT_OF_DATE_KHR),
            1_020,
            215,
            8,
        );
        let refused = sampler.drain(1_020, false);
        present(
            &mut sampler,
            PresentOutcome::from_wsi(VK_SUBOPTIMAL_KHR),
            1_030,
            221,
            1,
        );
        sampler.urgent_work(UrgentWork::Link, 1_035);
        present(&mut sampler, PresentOutcome::Accepted, 1_040, 225, 0);
        let overflow = sampler.drain(1_040, false);
        present(&mut sampler, PresentOutcome::NoSurface, 1_050, 230, 2);
        let last = sampler.drain(1_050, false);
        let unobserved_id = sampler.begin();
        sampler.finish(
            unobserved_id,
            None,
            1_060,
            232,
            4,
            None,
            CompositionTiming::Unavailable,
            TitleTiming::default(),
            false,
            HudPresent::default(),
            None,
        );
        let unobserved = sampler.drain(1_060, false);

        assert_eq!(first.samples[0].outcome, PresentOutcome::Accepted);
        assert_eq!(first.samples[0].draws, 7);
        assert_eq!(
            refused.newly_lost_events, 1,
            "urgent work overflow is visible even without a sequence gap"
        );
        let refused = refused.samples[0];
        assert_eq!(
            (refused.present_id, refused.at_ns, refused.hold_ns),
            (2, 20, 8)
        );
        assert_eq!(refused.outcome, PresentOutcome::Rejected);
        assert_eq!(
            (refused.draws, refused.urgent_compiles, refused.urgent_links),
            (8, 0, 1)
        );
        assert_eq!(overflow.newly_lost_events, 1);
        let third = overflow.samples[0];
        assert_eq!(third.outcome, PresentOutcome::Accepted);
        assert_eq!(
            (third.present_id, third.draws, third.urgent_compiles),
            (3, 6, 1)
        );
        assert_eq!(last.newly_lost_events, 0);
        let last = last.samples[0];
        assert_eq!(
            (last.present_id, last.seq, last.draws, last.urgent_links),
            (5, 5, 5, 0)
        );
        assert_eq!(last.outcome, PresentOutcome::NoSurface);
        assert_eq!(unobserved.newly_lost_events, 1);
        assert!(unobserved.samples.is_empty());
    }

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn sequence() -> u64 {
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    }

    fn start_test_run(run_id: &str, epoch: u64) -> u64 {
        TEST_SEQUENCE.store(1, Ordering::Relaxed);
        assert!(start_present_sampling(
            run_id,
            epoch,
            monotonic_ns(),
            sequence
        ));
        assert_eq!(latest_present_id(), None);
        PRESENT_GENERATION.load(Ordering::Acquire)
    }

    fn test_run() -> SamplingRun {
        SamplingRun {
            id: "fixture".into(),
            epoch: 1,
            generation: 1,
        }
    }

    fn test_call() -> PresentCall {
        PresentCall::enter().expect("active epoch")
    }

    fn no_surface(mut call: PresentCall) {
        drop(call.queued().unwrap().begin(0).unwrap());
    }

    #[test]
    fn epochs_restart_and_discard_late_attempts_and_queries_separately() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        let first = start_test_run("first", 0);
        let old_mark = present_boundary(0).expect("sampled");
        assert!(!start_present_sampling(
            "second",
            0,
            monotonic_ns(),
            sequence
        ));
        no_surface(test_call());
        assert_eq!(latest_present_id(), Some(1));
        let stale_count = stale_present_results();
        let pending = test_call().queued().unwrap().begin(0).unwrap();
        assert_eq!(latest_present_id(), Some(2));
        let stopped = stop_present_sampling("first").unwrap();
        assert_eq!(stopped.samples[0].epoch, 0);
        assert_eq!(stopped.newly_lost_events, 1);

        let second = start_test_run("second", 0);
        assert_ne!(first, second);
        assert!(!begin_present_drain("first"));
        assert!(try_stop_present_sampling("first", true).is_none());
        assert!(stop_present_sampling("first").is_none());
        assert!(drain_present_samples("first").is_none());
        record_title_submission(old_mark, true, None);
        drop(pending);
        assert_eq!(stale_present_results() - stale_count, 2);
        let first_call = test_call();
        assert_eq!(
            first_call
                .queued
                .as_ref()
                .unwrap()
                .boundary
                .as_ref()
                .unwrap()
                .cpu_busy_ns,
            None
        );
        no_surface(first_call);
        let second_call = test_call();
        assert!(
            second_call
                .queued
                .as_ref()
                .unwrap()
                .boundary
                .as_ref()
                .unwrap()
                .cpu_busy_ns
                .is_some()
        );
        no_surface(second_call);
        let stopped = stop_present_sampling("second").unwrap();
        assert_eq!(stopped.newly_lost_events, 0);
        assert_eq!(stopped.samples.len(), 2);
        assert_eq!(
            (
                stopped.samples[0].epoch,
                stopped.samples[0].seq,
                stopped.samples[0].present_id
            ),
            (0, 1, 1)
        );
        assert_eq!(stopped.samples[0].timing.title_queries_lost, 0);

        let third = start_test_run("third", 700);
        assert_ne!(third, second);
        no_surface(test_call());
        let batch = drain_present_samples("third").unwrap();
        assert_eq!(
            (batch.samples[0].epoch, batch.samples[0].present_id),
            (700, 1)
        );
        assert!(stop_present_sampling("third").unwrap().samples.is_empty());
        assert_eq!(latest_present_id(), None);
    }

    #[test]
    fn current_attempt_id_includes_failed_presents_and_resets_with_the_run() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        assert_eq!(current_present_attempt_id(), None);
        start_test_run("reader-first", 12);
        let queued = test_call().queued().unwrap();
        assert_eq!(current_present_attempt_id(), None);
        let attempt = queued.begin(0).unwrap();
        assert_eq!(current_present_attempt_id(), Some(1));
        attempt.wsi(VK_ERROR_OUT_OF_DATE_KHR, CompositionTiming::Unavailable, false, HudPresent::default());
        assert_eq!(current_present_attempt_id(), Some(1));
        no_surface(test_call());
        assert_eq!(current_present_attempt_id(), Some(2));

        let retired = test_call().queued().unwrap();
        let first = stop_present_sampling("reader-first").unwrap();
        assert_eq!(first.samples[0].outcome, PresentOutcome::Rejected);
        assert_eq!(first.samples[1].outcome, PresentOutcome::NoSurface);
        assert_eq!(current_present_attempt_id(), None);

        start_test_run("reader-second", 12);
        assert!(retired.begin(0).is_none());
        assert_eq!(current_present_attempt_id(), None);
        no_surface(test_call());
        assert_eq!(current_present_attempt_id(), Some(1));
        assert!(begin_present_drain("reader-second"));
        assert_eq!(current_present_attempt_id(), Some(1));
        let stopped = try_stop_present_sampling("reader-second", true).unwrap();
        assert_eq!(stopped.samples[0].present_id, 1);
        assert_eq!(current_present_attempt_id(), None);
    }

    #[test]
    fn closing_drains_outstanding_attempts_with_a_present_and_time_limit() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        start_test_run("closing", 44);
        let queued = test_call().queued().unwrap();
        assert!(begin_present_drain("closing"));
        assert!(present_sampler().as_ref().unwrap().closing.is_some());
        assert!(try_stop_present_sampling("closing", false).is_none());
        for _ in 0..QUERY_PRESENT_LIMIT - 1 {
            assert!(PresentCall::enter().is_none());
        }
        assert!(try_stop_present_sampling("closing", false).is_none());
        assert!(PresentCall::enter().is_none());
        assert_eq!(
            try_stop_present_sampling("closing", false)
                .unwrap()
                .newly_lost_events,
            1
        );
        drop(queued);

        start_test_run("resolved", 44);
        let queued = test_call().queued().unwrap();
        assert!(begin_present_drain("resolved"));
        drop(queued.begin(7).unwrap());
        let stopped = try_stop_present_sampling("resolved", false).unwrap();
        assert_eq!(stopped.samples[0].hold_ns, 7);
        assert_eq!(stopped.newly_lost_events, 0);

        start_test_run("deadline", 55);
        let _queued = test_call().queued().unwrap();
        assert!(begin_present_drain("deadline"));
        let deadline = monotonic_ns() - CLOSE_LIMIT_NS;
        present_sampler()
            .as_mut()
            .unwrap()
            .closing
            .as_mut()
            .unwrap()
            .at_ns = deadline;
        assert!(begin_present_drain("deadline"));
        assert_eq!(
            try_stop_present_sampling("deadline", false)
                .unwrap()
                .newly_lost_events,
            1
        );
    }

    #[test]
    fn flight_finished_finalizes_the_drain_once() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        start_test_run("finished", 66);
        no_surface(test_call());
        let unfinished = test_call().queued().unwrap();
        assert!(begin_present_drain("finished"));
        assert!(try_stop_present_sampling("finished", false).is_none());
        let batch = try_stop_present_sampling("finished", true).unwrap();
        assert_eq!(batch.samples.len(), 1);
        assert_eq!(batch.samples[0].epoch, 66);
        assert_eq!(batch.newly_lost_events, 1);
        assert!(try_stop_present_sampling("finished", true).is_none());
        assert!(stop_present_sampling("finished").is_none());
        drop(unfinished);
    }

    #[test]
    fn a_missing_query_expires_after_eight_later_presents_without_losing_the_cpu_sample() {
        let mut sampler = PresentSampler::new(test_run(), 100, || 1, 32, 1, 0);
        let title = TitleTiming {
            pending: vec![TitleQuery {
                graphics: true,
                query: TitleQuerySource::Waiting,
                submitted_ns: 105,
            }],
            common_clock: true,
            ..TitleTiming::default()
        };
        let id = sampler.begin();
        sampler.finish(
            id,
            Some(PresentOutcome::Accepted),
            110,
            0,
            0,
            Some(3),
            CompositionTiming::Unavailable,
            title,
            true,
            HudPresent::default(),
            None,
        );
        for _ in 0..QUERY_PRESENT_LIMIT - 1 {
            sampler.begin();
        }
        assert!(sampler.drain(120, false).samples.is_empty());
        sampler.begin();
        let batch = sampler.drain(121, false);
        assert_eq!(batch.newly_lost_events, 0);
        let timing = batch.samples[0].timing;
        assert_eq!(timing.cpu_busy_ns, Some(3));
        assert_eq!(timing.gpu_status, GpuTimingStatus::MissingQuery);
        assert_eq!(timing.title_queries_lost, 1);
        assert_eq!(timing.gpu_busy_ns, None);
        assert_eq!(timing.gfx_busy_ns, None);
    }

    #[test]
    fn a_deferred_title_batch_is_timed_against_the_present_boundary_it_was_enqueued_under() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        start_test_run("deferred", 77);
        // Enqueued before the title presents: the captured boundary is that present's.
        let captured = present_boundary(1).expect("sampled");
        assert_eq!(captured.boundary, 1);
        let first = test_call();
        // The send lands after the present returned and advanced the current boundary to 2.
        assert!(record_title_submission(captured, true, None));
        no_surface(first);
        // The later present carries no title submission.
        no_surface(test_call());
        let stopped = stop_present_sampling("deferred").unwrap();
        assert_eq!(stopped.samples.len(), 2);
        assert_eq!(stopped.samples[0].timing.title_queries_lost, 1);
        assert_eq!(stopped.samples[1].timing.title_queries_lost, 0);
    }

    #[test]
    fn a_batch_sent_after_its_present_finished_still_times_that_present() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        start_test_run("late", 88);
        let captured = present_boundary(1).expect("sampled");
        no_surface(test_call());
        // The present finished while its batch was still behind a fence: nothing may be final.
        assert!(drain_present_samples("late").unwrap().samples.is_empty());
        assert!(record_title_submission(captured, true, None));
        let batch = drain_present_samples("late").unwrap();
        assert_eq!(batch.samples.len(), 1);
        assert_eq!(batch.samples[0].present_id, 1);
        assert_eq!(
            batch.samples[0].timing.title_queries_lost, 1,
            "the late batch times the present it was enqueued under"
        );
        {
            let slot = present_sampler();
            assert!(
                !slot.as_ref().unwrap().title_frames.contains_key(&1),
                "no title timing is left behind after the sample took it"
            );
        }
        assert!(stop_present_sampling("late").unwrap().samples.is_empty());
    }

    #[test]
    fn a_batch_enqueued_in_a_stopped_run_cannot_time_the_next_runs_boundary() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        start_test_run("old", 5);
        let stale_mark = present_boundary(1).expect("sampled");
        stop_present_sampling("old").unwrap();
        let stale = stale_present_results();
        assert_ne!(stale_mark.epoch, start_test_run("new", 6));
        assert!(!record_title_submission(stale_mark, true, None));
        assert_eq!(stale_present_results() - stale, 1);
        no_surface(test_call());
        let stopped = stop_present_sampling("new").unwrap();
        assert_eq!(stopped.samples.len(), 1);
        assert_eq!(
            stopped.samples[0].timing.title_queries_lost, 0,
            "the old batch does not time the new run's boundary 1"
        );
        assert_eq!(
            stopped.samples[0].timing.gpu_status,
            GpuTimingStatus::IncompleteWindow
        );
    }

    #[test]
    fn a_preclose_batch_is_measured_during_the_close_and_a_later_one_is_not() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();

        // A present that entered before the close is still in the measured window: its batch is
        // timed even though MeasureClosed has already arrived, and the closing drain resolves it.
        start_test_run("closed", 21);
        no_surface(test_call());
        let mark = present_boundary(1).expect("sampled");
        no_surface(test_call());
        assert!(begin_present_drain("closed"));
        assert!(
            record_title_submission(mark, true, None),
            "a batch for a present that entered before the close is still timed"
        );
        let stopped = stop_present_sampling("closed").unwrap();
        let deferred = stopped
            .samples
            .iter()
            .find(|sample| sample.present_id == 2)
            .expect("the deferred present is reported");
        assert_eq!(
            deferred.timing.title_queries_lost, 1,
            "the timed batch reported no query and is counted, not finalized with no span"
        );
        assert_eq!(deferred.timing.gpu_status, GpuTimingStatus::MissingQuery);

        // A mark at the close boundary belongs to a present that never entered the window; it is
        // neither measured nor counted as a lost query of a sample.
        start_test_run("past", 22);
        no_surface(test_call());
        let later = present_boundary(1).expect("sampled");
        assert_eq!(later.boundary, 2);
        assert!(begin_present_drain("past"));
        assert!(
            !record_title_submission(later, true, None),
            "a batch at the close boundary is not measured"
        );
        {
            let slot = present_sampler();
            assert!(
                !slot.as_ref().unwrap().title_frames.contains_key(&2),
                "a batch past the close leaves no title timing behind"
            );
        }
        assert!(stop_present_sampling("past").unwrap().samples.len() == 1);
    }

    #[test]
    fn queued_presents_do_not_prune_a_deferred_batch_before_it_expires() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        start_test_run("prune", 31);
        no_surface(test_call());
        let _mark = present_boundary(1).expect("sampled");
        no_surface(test_call());

        // The title queues presents whose attempts have not begun: `next_boundary` runs ahead of
        // `next_present_id`, and pruning on that clock would drop the deferred batch's count.
        for _ in 0..QUERY_PRESENT_LIMIT + 1 {
            drop(PresentCall::enter());
        }
        let stopped = stop_present_sampling("prune").unwrap();
        let deferred = stopped
            .samples
            .iter()
            .find(|sample| sample.present_id == 2)
            .expect("the deferred present is reported");
        assert_eq!(
            deferred.timing.title_queries_lost, 1,
            "a deferred batch pruned early disappears instead of counting as lost"
        );
        assert_eq!(deferred.timing.gpu_status, GpuTimingStatus::MissingQuery);
    }

    #[test]
    fn a_deferred_title_batch_is_given_up_after_the_query_window_and_on_stop() {
        let _exclusive = SAMPLE_TEST.lock().unwrap();
        // Window: a batch still deferred after eight later presents is given up like a query that
        // never completes, so the presents behind it are not held forever.
        start_test_run("window", 9);
        no_surface(test_call());
        assert_eq!(present_boundary(1).expect("sampled").boundary, 2);
        no_surface(test_call());
        for _ in 0..QUERY_PRESENT_LIMIT {
            no_surface(test_call());
        }
        let batch = drain_present_samples("window").unwrap();
        assert_eq!(batch.samples.len(), QUERY_PRESENT_LIMIT as usize + 2);
        let deferred = batch
            .samples
            .iter()
            .find(|sample| sample.present_id == 2)
            .expect("the deferred present is reported with the samples around it");
        assert_eq!(
            deferred.timing.title_queries_lost, 1,
            "a batch given up at the window is lost, not silently missing"
        );
        assert_eq!(deferred.timing.gpu_status, GpuTimingStatus::MissingQuery);
        assert_eq!(
            deferred.timing.gfx_busy_ns, None,
            "a partial graphics busy time must not enter the average"
        );
        assert_eq!(
            batch.samples[0].timing.title_queries_lost, 0,
            "the present before it is untouched"
        );
        assert!(stop_present_sampling("window").unwrap().samples.is_empty());

        // Stop: the deferred present is still reported with the samples around it, and the batch it
        // gave up on counts as lost so the stop cannot look measured.
        start_test_run("stop", 10);
        no_surface(test_call());
        present_boundary(1).expect("sampled");
        no_surface(test_call());
        let stopped = stop_present_sampling("stop").unwrap();
        assert_eq!(stopped.samples.len(), 2);
        let deferred = stopped
            .samples
            .iter()
            .find(|sample| sample.present_id == 2)
            .expect("the deferred present survives the stop");
        assert_eq!(deferred.timing.title_queries_lost, 1);
        assert_ne!(deferred.timing.gpu_status, GpuTimingStatus::Measured);
    }

    #[test]
    fn gpu_time_unions_overlapping_intervals_across_wrap_only_in_a_common_domain() {
        let tick = |values, graphics| TickSpan {
            values,
            graphics,
            submitted_ns: 1_000,
            valid_bits: 8,
            period_ns: 2.0,
        };
        assert_eq!(timestamp_span([252, 3], 8, 2.0, 100), Some(14));
        assert_eq!(timestamp_span([252, 3], 8, 2.0, 600), None);
        let mut title = TitleTiming {
            spans: vec![
                tick([252, 3], true),
                tick([250, 254], false),
                tick([10, 14], false),
            ],
            ..TitleTiming::default()
        };
        let mut timing = PresentTiming::default();
        title.summarize(1_100, true, &mut timing);
        assert_eq!(timing.gpu_status, GpuTimingStatus::NoCommonDomain);
        assert_eq!(timing.gpu_busy_ns, None);
        assert_eq!(timing.gfx_busy_ns, Some(14));

        title.common_clock = true;
        title.summarize(1_100, true, &mut timing);
        assert_eq!(timing.gpu_status, GpuTimingStatus::Measured);
        assert_eq!(
            (timing.gpu_busy_ns, timing.gpu_span_ns),
            (Some(26), Some(40))
        );
        title.spans[0].period_ns = 3.0;
        let mut mismatched = PresentTiming::default();
        title.summarize(1_100, true, &mut mismatched);
        assert_eq!(mismatched.gpu_busy_ns, None);
        assert_eq!(mismatched.gpu_status, GpuTimingStatus::NoCommonDomain);
    }
}
