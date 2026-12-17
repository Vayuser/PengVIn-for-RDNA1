use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use pengvin_probe::{Condvar, Mutex};
use smallvec::SmallVec;

use crate::d3d12x::textures::RetileJob;
use crate::vk::NativeImage;

use crate::d3d12x::backend::{
    self, QueueKind, VK_ACCESS_2_MEMORY_READ_BIT, VK_ACCESS_2_MEMORY_WRITE_BIT,
    VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_UNDEFINED, VK_NULL_HANDLE,
    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_QUEUE_FAMILY_IGNORED,
    VK_STRUCTURE_TYPE_DEPENDENCY_INFO, VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
    VK_STRUCTURE_TYPE_MEMORY_BARRIER_2, VkCommandBuffer, VkCommandPool, VkDependencyInfo,
    VkImageMemoryBarrier2, VkImageSubresourceRange, VkMemoryBarrier2, VkResult,
    VkSemaphore,
};
use crate::vk::ffi::VK_ERROR_INITIALIZATION_FAILED;
use crate::d3d12x::backend::VkBuffer;

pub(crate) const GRAPHICS: usize = 0;
pub(crate) const LANES: usize =
    1 + crate::vk::context::MAX_FAMILY_QUEUES as usize + crate::vk::context::MAX_TRANSFER_QUEUES as usize;

static LAST: [AtomicU64; LANES] = [const { AtomicU64::new(0) }; LANES];
static OPEN: std::sync::LazyLock<Mutex<HashMap<VkCommandBuffer, Open>>> = std::sync::LazyLock::new(Mutex::default);
// Serialises generation replacement with removal of handle-indexed recording state.
static RECORDING_CLEANUP: Mutex<()> = Mutex::new(());
static OPENED: AtomicU64 = AtomicU64::new(0);
static SEQ: AtomicU64 = AtomicU64::new(0);
const RECORDING: u64 = u64::MAX;
static RETIRED: Mutex<Vec<Retired>> = Mutex::new(Vec::new());
static RETIRED_COUNT: AtomicUsize = AtomicUsize::new(0);
static PENDING_SINCE: Mutex<Vec<PendingSince>> = Mutex::new(Vec::new());
static PENDING_SINCE_COUNT: AtomicUsize = AtomicUsize::new(0);
static DEFERRED_PENDING: AtomicUsize = AtomicUsize::new(0);
static KEPT: std::sync::LazyLock<Mutex<HashMap<VkCommandBuffer, Kept>>> = std::sync::LazyLock::new(Mutex::default);
static INITS: Mutex<Vec<ImageInit>> = Mutex::new(Vec::new());
static INITS_ANY: AtomicBool = AtomicBool::new(false);
static ZEROS: Mutex<Vec<Arc<NativeImage>>> = Mutex::new(Vec::new());
static ZEROS_ANY: AtomicBool = AtomicBool::new(false);
static AFTER: std::sync::LazyLock<Mutex<HashMap<VkCommandBuffer, Vec<RetileJob>>>> =
    std::sync::LazyLock::new(Mutex::default);
static AFTER_LEN: AtomicUsize = AtomicUsize::new(0);
static MARKED: std::sync::LazyLock<Mutex<HashMap<VkCommandBuffer, Vec<Marked>>>> =
    std::sync::LazyLock::new(Mutex::default);
static MARKED_LEN: AtomicUsize = AtomicUsize::new(0);
static GPU_WAITS: std::sync::LazyLock<Mutex<std::collections::HashSet<VkCommandBuffer>>> =
    std::sync::LazyLock::new(Mutex::default);
static GPU_WAITS_LEN: AtomicUsize = AtomicUsize::new(0);
static CLOCK_IN_FLIGHT: std::sync::LazyLock<ClockOrderTracker> =
    std::sync::LazyLock::new(ClockOrderTracker::new);
static RETIRING: AtomicU64 = AtomicU64::new(0);
type SubmissionPoints = HashMap<VkCommandBuffer, [u64; LANES]>;
static SENT: std::sync::LazyLock<Mutex<SubmissionPoints>> = std::sync::LazyLock::new(Mutex::default);
type Then = Box<dyn FnOnce() + Send>;
static THEN: std::sync::LazyLock<Mutex<HashMap<VkCommandBuffer, Vec<Then>>>> = std::sync::LazyLock::new(Mutex::default);
static THEN_LEN: AtomicUsize = AtomicUsize::new(0);

struct Done(Vec<Then>);

impl Drop for Done {
    fn drop(&mut self) {
        for then in self.0.drain(..) {
            then();
        }
    }
}

pub(crate) enum Passed {
    Already,
    Waited(std::time::Duration),
    Late,
    Queued,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Marked {
    pub at: u64,
    pub value: u64,
    pub wide: bool,
}

struct Open {
    closed: u64,
    turn: u64,
    // A completed submission still owns cleanup, but no longer counts as open.
    cleanup_pending: bool,
    scratch: Option<crate::host_rt::ListScratch>,
}

#[derive(Default)]
struct Kept {
    pending: usize,
    submitting: usize,
    submitting_points: [u64; LANES],
    gone: bool,
    discarded: bool,
    things: Vec<Box<dyn Any + Send>>,
}

struct Retired {
    points: [u64; LANES],
    _thing: Box<dyn Any + Send>,
}

struct PendingSince {
    born: u64,
    max_turn: u64,
    thing: Box<dyn Any + Send>,
}

struct RetireGuard<T>(T);

impl<T> Drop for RetireGuard<T> {
    fn drop(&mut self) {
        RETIRING.fetch_sub(1, Ordering::Relaxed);
    }
}

struct OpenSnapshot {
    watermark: u64,
    entries: Vec<(u64, u64)>,
}

impl OpenSnapshot {
    fn build(entries: &mut [(u64, u64)]) {
        entries.sort_unstable_by_key(|&(turn, _)| turn);
        let mut max_closed = 0u64;
        for &mut (_, ref mut closed) in entries.iter_mut() {
            max_closed = max_closed.max(*closed);
            *closed = max_closed;
        }
    }

    fn is_clear(&self, born: u64, max_turn: u64) -> bool {
        if max_turn > self.watermark {
            return false;
        }
        let idx = self.entries.partition_point(|&(turn, _)| turn <= max_turn);
        idx == 0 || self.entries[idx - 1].1 <= born
    }
}

pub(crate) struct ImageInit {
    pub image: Arc<NativeImage>,
    pub aspect: u32,
    pub mips: u32,
    pub layers: u32,
}

struct LaneState {
    sem: VkSemaphore,
    lock: Mutex<u64>,
    completed: AtomicU64,
    waited_prologue: AtomicU64,
}

#[cfg(debug_assertions)]
thread_local! {
    static LANES_HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct LaneHold<'a>(pengvin_probe::MutexGuard<'a, u64>);

impl LaneState {
    fn new(sem: VkSemaphore, last: u64) -> Self {
        Self {
            sem,
            lock: Mutex::new(last),
            completed: AtomicU64::new(0),
            waited_prologue: AtomicU64::new(0),
        }
    }

    fn confirm(&self, value: u64) {
        if value > self.completed.load(Ordering::Relaxed) {
            self.completed.fetch_max(value, Ordering::Release);
        }
    }

    fn read(&self, vk: &backend::VkBackend) -> Result<u64, VkResult> {
        let value = vk.semaphore_read(self.sem)?;
        self.confirm(value);
        Ok(value)
    }

    fn through(&self, vk: &backend::VkBackend, point: u64) -> u64 {
        let done = self.completed.load(Ordering::Acquire);
        if done >= point { done } else { self.read(vk).unwrap_or(done) }
    }

    fn hold(&self) -> LaneHold<'_> {
        let held = LaneHold(self.lock.lock().unwrap_or_else(|e| e.into_inner()));
        #[cfg(debug_assertions)]
        LANES_HELD.with(|n| n.set(n.get() + 1));
        held
    }
}

impl std::ops::Deref for LaneHold<'_> {
    type Target = u64;

    fn deref(&self) -> &u64 {
        &self.0
    }
}

impl std::ops::DerefMut for LaneHold<'_> {
    fn deref_mut(&mut self) -> &mut u64 {
        &mut self.0
    }
}

impl Drop for LaneHold<'_> {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        LANES_HELD.with(|n| n.set(n.get() - 1));
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static PROLOGUE_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn holds_submit_locks() -> bool {
    #[cfg(debug_assertions)]
    {
        LANES_HELD.with(|n| n.get() > 0) || PROLOGUE_HELD.with(|h| h.get())
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

struct PrologueState {
    last: u64,
    pools: [VkCommandPool; LANES],
    spare: Vec<(usize, VkCommandBuffer, u64)>,
}

/// Lock order (strictly acyclic):
///   `PROLOGUE` (`clocks.prologue`) -> single `clocks.lanes[l].lock` -> `VkQueueHandle::lock` -> leaf locks.
struct UrgentPoolState {
    pool: VkCommandPool,
    spare: Vec<(VkCommandBuffer, u64)>,
}

struct Clocks {
    lanes: Vec<LaneState>,
    prologue_sem: VkSemaphore,
    prologue: Mutex<PrologueState>,
    urgent_pool: Mutex<UrgentPoolState>,
    queues: Mutex<[u32; LANES]>,
}

struct PrologueGuard {
    guard: pengvin_probe::MutexGuard<'static, PrologueState>,
}

impl Drop for PrologueGuard {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        PROLOGUE_HELD.with(|h| h.set(false));
    }
}

impl std::ops::Deref for PrologueGuard {
    type Target = PrologueState;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for PrologueGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Clocks {
    fn lock_prologue(&'static self) -> PrologueGuard {
        let guard = self.prologue.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(debug_assertions)]
        PROLOGUE_HELD.with(|h| h.set(true));
        PrologueGuard { guard }
    }
}

unsafe impl Send for Clocks {}
unsafe impl Sync for Clocks {}

static CLOCKS: OnceLock<Option<Clocks>> = OnceLock::new();
static PROLOGUE_LAST: AtomicU64 = AtomicU64::new(0);
static PROLOGUE_DONE: AtomicU64 = AtomicU64::new(0);
static MOVER_LOCK: Mutex<()> = Mutex::new(());

fn clocks() -> Option<&'static Clocks> {
    CLOCKS
        .get_or_init(|| {
            let vk = backend::get()?;
            let lanes_n = vk.lanes().clamp(1, LANES);
            let lanes = (0..lanes_n)
                .map(|_| vk.create_timeline_semaphore(0).map(|sem| LaneState::new(sem, 0)))
                .collect::<Option<Vec<_>>>()?;
            let prologue_sem = vk.create_timeline_semaphore(0)?;
            Some(Clocks {
                lanes,
                prologue_sem,
                prologue: Mutex::new(PrologueState {
                    last: 0,
                    pools: [VK_NULL_HANDLE; LANES],
                    spare: Vec::new(),
                }),
                urgent_pool: Mutex::new(UrgentPoolState {
                    pool: VK_NULL_HANDLE,
                    spare: Vec::new(),
                }),
                queues: Mutex::new([0; LANES]),
            })
        })
        .as_ref()
}

fn prologue_wait_needed(point: u64, cached_done: &AtomicU64, read: impl FnOnce() -> u64) -> bool {
    if point == 0 || cached_done.load(Ordering::Acquire) >= point {
        return false;
    }
    let done = read();
    if done != 0 {
        cached_done.fetch_max(done, Ordering::Release);
    }
    done < point
}

fn prologue_pending(vk: &backend::VkBackend, sem: VkSemaphore, point: u64) -> bool {
    prologue_wait_needed(point, &PROLOGUE_DONE, || vk.semaphore_read(sem).unwrap_or(0))
}

pub(crate) fn init_image(init: ImageInit) {
    let mut inits = INITS.lock().unwrap_or_else(|e| e.into_inner());
    inits.push(init);
    INITS_ANY.store(true, Ordering::Release);
}

pub(crate) fn zero_image(image: Arc<NativeImage>) {
    let mut zeros = ZEROS.lock().unwrap_or_else(|e| e.into_inner());
    zeros.push(image);
    ZEROS_ANY.store(true, Ordering::Release);
}

fn take_inits() -> Vec<ImageInit> {
    if !INITS_ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut inits = INITS.lock().unwrap_or_else(|e| e.into_inner());
    INITS_ANY.store(false, Ordering::Release);
    std::mem::take(&mut *inits)
}

fn take_zeros() -> Vec<Arc<NativeImage>> {
    if !ZEROS_ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut zeros = ZEROS.lock().unwrap_or_else(|e| e.into_inner());
    ZEROS_ANY.store(false, Ordering::Release);
    std::mem::take(&mut *zeros)
}

// Image init must precede any retile: urgent worker clears this right after publishing `URGENT_LAST` (before GPU completion) because later prologues wait on that point; stolen inits order in their own prologue and failure paths also clear it.
fn clear_urgent_init_pending(inits: &[ImageInit]) {
    for init in inits {
        if init.image.urgent_init_pending() {
            init.image.set_urgent_init_pending(false);
        }
    }
}

fn zero_buffer() -> Option<backend::VkBuffer> {
    static BUFFER: OnceLock<Option<crate::vk::VkBufferAlloc>> = OnceLock::new();
    BUFFER
        .get_or_init(|| {
            let alloc = backend::get()?
                .ctx
                .create_buffer(
                    ZERO_BYTES,
                    crate::vk::ffi::VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                    crate::vk::ffi::VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | crate::vk::ffi::VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                    false,
                )
                .ok()?;
            if alloc.mapped.is_null() {
                return None;
            }
            unsafe { std::ptr::write_bytes(alloc.mapped, 0, ZERO_BYTES as usize) };
            Some(alloc)
        })
        .as_ref()
        .map(|a| a.buffer)
}

const ZERO_BYTES: u64 = 4096;

fn needs_graphics(image: &NativeImage) -> bool {
    image.format_info.is_depth_stencil()
}

fn record_zeros(cmd: VkCommandBuffer, zeros: &[Arc<NativeImage>]) {
    if zeros.is_empty() {
        return;
    }
    let (Some(vk), Some(buffer)) = (backend::get(), zero_buffer()) else {
        return;
    };
    for image in zeros {
        let info = &image.format_info;
        let d = &image.desc;
        let layers = if d.image_type == crate::vk::ffi::VK_IMAGE_TYPE_3D { 1 } else { d.array_layers.max(1) };
        let block = info.block_dim.max(1);
        let texels = u64::from(d.width.div_ceil(block)) * u64::from(d.height.div_ceil(block)) * u64::from(d.depth.max(1));
        if texels * u64::from(layers) * u64::from(info.element_bytes.max(4)) > ZERO_BYTES {
            continue;
        }
        let aspects = match (info.has_depth, info.has_stencil) {
            (false, false) => vec![backend::VK_IMAGE_ASPECT_COLOR_BIT],
            (depth, stencil) => [(depth, backend::VK_IMAGE_ASPECT_DEPTH_BIT), (stencil, backend::VK_IMAGE_ASPECT_STENCIL_BIT)]
                .into_iter()
                .filter_map(|(has, bit)| has.then_some(bit))
                .collect(),
        };
        let regions: Vec<backend::VkBufferImageCopy> = aspects
            .into_iter()
            .map(|aspect_mask| backend::VkBufferImageCopy {
                buffer_offset: 0,
                buffer_row_length: 0,
                buffer_image_height: 0,
                image_subresource: backend::VkImageSubresourceLayers {
                    aspect_mask,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: layers,
                },
                image_offset: backend::VkOffset3D { x: 0, y: 0, z: 0 },
                image_extent: backend::VkExtent3D { width: d.width, height: d.height, depth: d.depth.max(1) },
            })
            .collect();
        unsafe {
            (vk.fns.cmd_copy_buffer_to_image)(
                cmd,
                buffer,
                image.image,
                VK_IMAGE_LAYOUT_GENERAL,
                regions.len() as u32,
                regions.as_ptr(),
            )
        };
    }
}

pub(crate) fn opened(cmd: VkCommandBuffer) -> u64 {
    if cmd == 0 {
        return 0;
    }
    let cleanup = RECORDING_CLEANUP.lock().unwrap_or_else(|e| e.into_inner());
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let turn = OPENED.fetch_add(1, Ordering::AcqRel) + 1;
    let before = open.insert(
        cmd,
        Open {
            closed: RECORDING,
            turn,
            scratch: None,
            cleanup_pending: false,
        },
    );
    drop(open);
    drop(cleanup);
    drop(before);
    turn
}

pub(crate) fn closed(cmd: VkCommandBuffer) -> u64 {
    if cmd == 0 {
        return 0;
    }
    let (closed, scratch) = {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(open) = open.get_mut(&cmd).filter(|o| !o.cleanup_pending) else {
            return 0;
        };
        open.closed = SEQ.fetch_add(1, Ordering::AcqRel) + 1;
        (open.closed, open.scratch.take())
    };
    drop(scratch);
    closed
}

pub(crate) fn take_scratch(cmd: VkCommandBuffer) -> (u64, Option<crate::host_rt::ListScratch>) {
    if cmd == 0 {
        return (0, None);
    }
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    open.get_mut(&cmd)
        .filter(|o| !o.cleanup_pending && o.closed == RECORDING)
        .map_or((0, None), |o| (o.turn, o.scratch.take()))
}

pub(crate) fn keep_scratch(cmd: VkCommandBuffer, turn: u64, scratch: crate::host_rt::ListScratch) {
    let refused = {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        match open.get_mut(&cmd) {
            Some(o) if o.turn == turn && !o.cleanup_pending && o.closed == RECORDING => o.scratch.replace(scratch),
            _ => Some(scratch),
        }
    };
    drop(refused);
}

pub(crate) fn turn(cmd: VkCommandBuffer) -> u64 {
    OPEN.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cmd)
        .filter(|o| !o.cleanup_pending)
        .map_or(0, |o| o.turn)
}

pub(crate) fn now() -> u64 {
    SEQ.load(Ordering::Acquire)
}

pub(crate) fn abandoned(cmd: VkCommandBuffer, turn: u64) {
    if cmd == 0 {
        return;
    }
    {
        let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        if open
            .get(&cmd)
            .is_none_or(|o| o.turn != turn || o.cleanup_pending)
        {
            return;
        }
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = kept.get_mut(&cmd).filter(|k| k.pending + k.submitting > 0) {
            k.gone = true;
            return;
        }
    }
    forget_generation(&[(cmd, turn)], false, false);
}

pub(crate) fn deferred(cmds: &[VkCommandBuffer]) {
    if cmds.is_empty() {
        return;
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    for &cmd in cmds {
        kept.entry(cmd).or_default().pending += 1;
    }
    DEFERRED_PENDING.fetch_add(cmds.len(), Ordering::Release);
}

pub(crate) fn hold<T: Send + 'static>(cmd: VkCommandBuffer, thing: T) {
    if cmd == 0 {
        retire_unrecorded(thing);
        return;
    }
    KEPT.lock().unwrap_or_else(|e| e.into_inner()).entry(cmd).or_default().things.push(Box::new(thing));
}

fn release(freed: Vec<Kept>) {
    if freed.is_empty() {
        return;
    }
    retire_submitted(freed);
}

pub(crate) fn lane_reached(lane: usize) -> Option<Result<u64, VkResult>> {
    let clock = CLOCKS.get()?.as_ref()?.lanes.get(lane)?;
    Some(clock.read(backend::initialized()?))
}

pub(crate) fn retile_after(cmd: VkCommandBuffer, jobs: Vec<RetileJob>) {
    if cmd != 0 && !jobs.is_empty() {
        let mut map = AFTER.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(cmd).or_default().extend(jobs);
        AFTER_LEN.store(map.len(), Ordering::Release);
    }
}

pub(crate) fn marked(cmd: VkCommandBuffer, mark: Marked) {
    if cmd != 0 {
        let mut map = MARKED.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(cmd).or_default().push(mark);
        MARKED_LEN.store(map.len(), Ordering::Release);
    }
}

pub(crate) fn gpu_wait(cmd: VkCommandBuffer) {
    if cmd != 0 {
        let mut waits = GPU_WAITS.lock().unwrap_or_else(|e| e.into_inner());
        waits.insert(cmd);
        GPU_WAITS_LEN.store(waits.len(), Ordering::Release);
    }
}

struct ClockOrderEntry {
    generation: u64,
    points: [u64; LANES],
    submitting: usize,
}

struct ClockOrderState {
    next_gen: u64,
    map: HashMap<VkCommandBuffer, ClockOrderEntry>,
}

struct ClockOrderTracker {
    state: std::sync::Mutex<ClockOrderState>,
    len: AtomicUsize,
    cv: std::sync::Condvar,
}

impl ClockOrderTracker {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(ClockOrderState {
                next_gen: 1,
                map: HashMap::new(),
            }),
            len: AtomicUsize::new(0),
            cv: std::sync::Condvar::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len.load(Ordering::Acquire) == 0
    }

    fn record(&self, cmd: VkCommandBuffer) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.map.contains_key(&cmd) {
            let generation = state.next_gen;
            state.next_gen = generation.wrapping_add(1).max(1);
            state.map.insert(
                cmd,
                ClockOrderEntry {
                    generation,
                    points: [0; LANES],
                    submitting: 0,
                },
            );
            self.len.store(state.map.len(), Ordering::Release);
        }
    }

    fn remove(&self, cmds: &[VkCommandBuffer]) {
        if self.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.map.is_empty() {
            for c in cmds {
                state.map.remove(c);
            }
            self.len.store(state.map.len(), Ordering::Release);
            self.cv.notify_all();
        }
    }

    fn begin(
        &self,
        cmds: &[VkCommandBuffer],
        lane: usize,
    ) -> ([u64; LANES], Vec<(VkCommandBuffer, u64)>) {
        self.begin_with_on_wait(cmds, lane, || {})
    }

    fn begin_with_on_wait(
        &self,
        cmds: &[VkCommandBuffer],
        lane: usize,
        mut on_wait: impl FnMut(),
    ) -> ([u64; LANES], Vec<(VkCommandBuffer, u64)>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let busy = cmds
                .iter()
                .any(|c| state.map.get(c).is_some_and(|e| e.submitting > 0));
            if !busy {
                break;
            }
            on_wait();
            state = self.cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        let mut waits = [0u64; LANES];
        let mut held = Vec::new();
        for &cmd in cmds {
            let Some(entry) = state.map.get_mut(&cmd) else {
                continue;
            };
            if held.iter().any(|&(c, _)| c == cmd) {
                continue;
            }
            for (other, &pt) in entry.points.iter().enumerate() {
                if other != lane && pt > waits[other] {
                    waits[other] = pt;
                }
            }
            entry.submitting += 1;
            held.push((cmd, entry.generation));
        }
        (waits, held)
    }

    fn finish(&self, held: &[(VkCommandBuffer, u64)], lane: usize, value: u64, ok: bool) {
        if held.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for &(cmd, generation) in held {
            if let Some(entry) = state.map.get_mut(&cmd)
                && entry.generation == generation
            {
                entry.submitting = entry.submitting.saturating_sub(1);
                if ok {
                    entry.points[lane] = entry.points[lane].max(value);
                }
            }
        }
        self.cv.notify_all();
    }
}

pub(crate) fn clocks_available() -> bool {
    clocks().is_some()
}

pub(crate) fn clock_query_recorded(cmd: VkCommandBuffer) {
    if cmd != 0 {
        CLOCK_IN_FLIGHT.record(cmd);
    }
}

pub(crate) fn waits_on_gpu(cmds: &[VkCommandBuffer]) -> bool {
    if GPU_WAITS_LEN.load(Ordering::Acquire) == 0 {
        return false;
    }
    let waits = GPU_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    !waits.is_empty() && cmds.iter().any(|c| waits.contains(c))
}

pub(crate) fn marks_in(cmds: &[VkCommandBuffer]) -> Vec<Marked> {
    if MARKED_LEN.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let marked = MARKED.lock().unwrap_or_else(|e| e.into_inner());
    if marked.is_empty() {
        return Vec::new();
    }
    cmds.iter().filter_map(|c| marked.get(c)).flatten().copied().collect()
}

fn retiles_after(cmds: &[VkCommandBuffer]) -> Vec<RetileJob> {
    if AFTER_LEN.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
    cmds.iter().filter_map(|c| after.get(c)).flatten().cloned().collect()
}

pub(crate) fn discarded(cmds: &[VkCommandBuffer]) {
    forget(cmds, true);
}

pub(crate) fn discarded_queued(cmds: &[VkCommandBuffer]) {
    if cmds.is_empty() {
        return;
    }
    let immediate: Vec<VkCommandBuffer> = {
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let mut immediate = Vec::new();
        for &c in cmds {
            if let Some(k) = kept.get_mut(&c).filter(|k| k.pending + k.submitting > 0) {
                k.gone = true;
                k.discarded = true;
            } else {
                immediate.push(c);
            }
        }
        immediate
    };
    if !immediate.is_empty() {
        forget(&immediate, true);
    }
}

fn forget(cmds: &[VkCommandBuffer], sent: bool) {
    if !cmds.is_empty() {
        let cleanup = RECORDING_CLEANUP.lock().unwrap_or_else(|e| e.into_inner());
        forget_locked(cmds, sent, cleanup);
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_GENERATION_CLEANUP: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

fn forget_generation(recordings: &[(VkCommandBuffer, u64)], submitted: bool, sent: bool) {
    if recordings.is_empty() {
        return;
    }
    #[cfg(test)]
    if let Some(before) = BEFORE_GENERATION_CLEANUP.with(|hook| hook.borrow_mut().take()) {
        before();
    }

    let cleanup = RECORDING_CLEANUP.lock().unwrap_or_else(|e| e.into_inner());
    let current = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    let cmds: Vec<_> = recordings
        .iter()
        .filter_map(|&(cmd, turn)| {
            current
                .get(&cmd)
                .is_some_and(|open| open.turn == turn && open.cleanup_pending == submitted)
                .then_some(cmd)
        })
        .collect();
    drop(current);
    forget_locked(&cmds, sent, cleanup);
}

fn forget_locked(cmds: &[VkCommandBuffer], sent: bool, cleanup: pengvin_probe::MutexGuard<'_, ()>) {
    if cmds.is_empty() {
        return;
    }
    super::readback::discard_cmds(cmds);
    if AFTER_LEN.load(Ordering::Acquire) != 0 {
        let mut after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
        if !after.is_empty() {
            for c in cmds {
                after.remove(c);
            }
            AFTER_LEN.store(after.len(), Ordering::Release);
        }
    }
    if MARKED_LEN.load(Ordering::Acquire) != 0 {
        let mut marked = MARKED.lock().unwrap_or_else(|e| e.into_inner());
        if !marked.is_empty() {
            for c in cmds {
                marked.remove(c);
            }
            MARKED_LEN.store(marked.len(), Ordering::Release);
        }
    }
    if GPU_WAITS_LEN.load(Ordering::Acquire) != 0 {
        let mut waits = GPU_WAITS.lock().unwrap_or_else(|e| e.into_inner());
        if !waits.is_empty() {
            for c in cmds {
                waits.remove(c);
            }
            GPU_WAITS_LEN.store(waits.len(), Ordering::Release);
        }
    }
    CLOCK_IN_FLIGHT.remove(cmds);
    if sent {
        let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        for c in cmds {
            sent.remove(c);
        }
    }
    if THEN_LEN.load(Ordering::Acquire) != 0 {
        let mut then = THEN.lock().unwrap_or_else(|e| e.into_inner());
        if !then.is_empty() {
            for c in cmds {
                then.remove(c);
            }
            THEN_LEN.store(then.len(), Ordering::Release);
        }
    }
    let mut ended = Vec::new();
    let freed: Vec<Kept> = {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed_pending = 0usize;
        let mut freed = Vec::new();
        for c in cmds {
            ended.extend(open.remove(c).and_then(|o| o.scratch));
            if let Some(k) = kept.remove(c) {
                removed_pending += k.pending + k.submitting;
                if !k.things.is_empty() {
                    freed.push(k);
                }
            }
        }
        if removed_pending != 0 {
            DEFERRED_PENDING.fetch_sub(removed_pending, Ordering::Release);
        }
        freed
    };
    drop(cleanup);
    drop(ended);
    release(freed);
}

fn record_points(
    points: &mut SubmissionPoints,
    cmds: &[VkCommandBuffer],
    lane: usize,
    value: u64,
) -> Vec<(VkCommandBuffer, [u64; LANES])> {
    let mut second = Vec::new();
    for &cmd in cmds {
        let held = points.entry(cmd).or_default();
        if held[lane] == 0 && held.iter().any(|&v| v != 0) {
            second.push((cmd, *held));
        }
        held[lane] = held[lane].max(value);
    }
    second
}

fn unfinished_elsewhere(
    before: &[u64; LANES],
    lane: usize,
    reached: impl Fn(usize) -> u64,
) -> Vec<(usize, u64, u64)> {
    before
        .iter()
        .enumerate()
        .filter(|&(l, &point)| l != lane && point != 0)
        .filter_map(|(l, &point)| {
            let at = reached(l);
            (at < point).then_some((l, point, at))
        })
        .collect()
}

static TWO_LANES: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];

fn two_lanes_told() -> bool {
    TWO_LANES.iter().all(std::sync::Once::is_completed)
}

fn two_lanes(
    cmd: VkCommandBuffer,
    (lane, value): (usize, u64),
    before: &[u64; LANES],
    unfinished: impl FnOnce() -> Vec<(usize, u64, u64)>,
) {
    TWO_LANES[0].call_once(|| {
        let others: Vec<(usize, u64)> = before
            .iter()
            .enumerate()
            .filter(|&(l, &point)| l != lane && point != 0)
            .map(|(l, &point)| (l, point))
            .collect();
        tracing::warn!(
            cmd = format_args!("{cmd:#x}"),
            lane,
            value,
            ?others,
            "a command buffer was sent on a second lane while it held a point on another (lane, point): its completion waits for every lane it was sent on (cmds_on_two_lanes)"
        );
    });
    if TWO_LANES[1].is_completed() {
        return;
    }
    let unfinished = unfinished();
    if !unfinished.is_empty() {
        TWO_LANES[1].call_once(|| {
            tracing::warn!(
                cmd = format_args!("{cmd:#x}"),
                lane,
                value,
                ?unfinished,
                "a command buffer was sent on a second lane before the card reached its point on another (lane, point, reached): one point per buffer would have lost that one (cmds_on_two_lanes_unfinished)"
            );
        });
    }
}

fn submitted_points(points: &SubmissionPoints, cmds: &[VkCommandBuffer]) -> [u64; LANES] {
    let mut last = [0; LANES];
    for submitted in cmds.iter().filter_map(|cmd| points.get(cmd)) {
        for (point, &value) in last.iter_mut().zip(submitted) {
            *point = (*point).max(value);
        }
    }
    last
}

pub(crate) fn points(cmds: &[VkCommandBuffer]) -> Points {
    let sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
    submitted_points(&sent, cmds)
}

pub(crate) type Points = [u64; LANES];

pub(crate) fn points_passed(points: &Points) -> bool {
    let clocks = CLOCKS.get().and_then(Option::as_ref);
    points.iter().enumerate().all(|(k, &point)| {
        point == 0 || clocks.and_then(|c| c.lanes.get(k)).is_some_and(|lane| {
            backend::initialized().is_some_and(|vk| lane.through(vk, point) >= point)
        })
    })
}

fn passed_points(cmds: &[VkCommandBuffer]) -> Result<[u64; LANES], ()> {
    let mut in_submit = [0; LANES];
    if DEFERRED_PENDING.load(Ordering::Acquire) != 0 {
        let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        for &c in cmds {
            if let Some(k) = kept.get(&c) {
                if k.pending > 0 {
                    return Err(());
                }
                if k.submitting > 0 {
                    for (dst, &src) in in_submit.iter_mut().zip(&k.submitting_points) {
                        *dst = (*dst).max(src);
                    }
                }
            }
        }
    }
    let mut last = {
        let sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        submitted_points(&sent, cmds)
    };
    for (dst, src) in last.iter_mut().zip(in_submit) {
        *dst = (*dst).max(src);
    }
    Ok(last)
}

pub(crate) fn passed(cmds: &[VkCommandBuffer], timeout: std::time::Duration) -> Passed {
    if cmds.is_empty() {
        return Passed::Already;
    }
    let _passing = pengvin_probe::span!("sync: lists are awaited on the card");
    let Ok(last) = passed_points(cmds) else {
        return Passed::Queued;
    };
    let Some(vk) = backend::get() else {
        return Passed::Already;
    };
    let Some(clocks) = clocks() else {
        return Passed::Already;
    };
    let mut points = [(VK_NULL_HANDLE, 0); LANES];
    let mut count = 0;
    for (lane, point) in clocks.lanes.iter().zip(last) {
        if point != 0 && lane.through(vk, point) < point {
            points[count] = (lane.sem, point);
            count += 1;
        }
    }
    if count == 0 {
        return Passed::Already;
    }
    let started = std::time::Instant::now();
    if vk.wait_semaphores(&points[..count], false, nanos(timeout)) {
        for (lane, point) in clocks.lanes.iter().zip(last) {
            lane.confirm(point);
        }
        Passed::Waited(started.elapsed())
    } else {
        Passed::Late
    }
}

pub(crate) fn retire_submitted<T: Send + 'static>(thing: T) {
    let points = std::array::from_fn(|k| LAST[k].load(Ordering::Acquire));
    push_retired(Retired {
        points,
        _thing: Box::new(thing),
    });
}

fn push_retired(item: Retired) {
    let was_empty = {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let was_empty = retired.is_empty();
        retired.push(item);
        RETIRED_COUNT.store(retired.len(), Ordering::SeqCst);
        was_empty
    };
    if was_empty {
        wake_reaper();
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_LANE_LOCKS: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
}

fn active_lane_points(lanes: &[LaneState]) -> [u64; LANES] {
    #[cfg(test)]
    if let Some(reached) = BEFORE_LANE_LOCKS.with(|tx| tx.borrow_mut().take()) {
        let _ = reached.send(());
    }
    std::array::from_fn(|k| match lanes.get(k) {
        Some(lane) => *lane.lock.lock().unwrap_or_else(|e| e.into_inner()),
        None => LAST[k].load(Ordering::Acquire),
    })
}

enum Lanes<'a> {
    None,
    Unclocked,
    Clocked(&'a [LaneState]),
}

pub(crate) fn lanes_stopped(then: &mut dyn FnMut(&[(VkSemaphore, u64)])) -> Result<(), VkResult> {
    #[cfg(debug_assertions)]
    assert!(LANES_HELD.get() == 0, "lanes_stopped takes every lane's submit lock, and this thread holds one");
    // Before the backend is made `backend::get()` would re-enter `BACKEND`'s `OnceLock` and deadlock.
    let lanes = match backend::initialized() {
        None => Lanes::None,
        Some(_) => clocks().map_or(Lanes::Unclocked, |clocks| Lanes::Clocked(&clocks.lanes)),
    };
    stopped(lanes, then)
}

fn stopped(lanes: Lanes<'_>, then: &mut dyn FnMut(&[(VkSemaphore, u64)])) -> Result<(), VkResult> {
    let lanes = match lanes {
        Lanes::None => &[][..],
        Lanes::Unclocked => return Err(VK_ERROR_INITIALIZATION_FAILED),
        Lanes::Clocked(lanes) => lanes,
    };
    let held: Vec<_> = lanes.iter().map(LaneState::hold).collect();
    let points: Vec<(VkSemaphore, u64)> =
        lanes.iter().zip(&held).filter(|&(_, last)| **last != 0).map(|(lane, last)| (lane.sem, **last)).collect();
    then(&points);
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct QueuedFeed {
    pub given: Option<u64>,
    pub covered: u64,
}

impl QueuedFeed {
    fn for_submission(mut self, inline_prologue: bool) -> Self {
        // Retiles picked up after enqueue may read RAM written after the covering scan.
        if inline_prologue {
            self.given = None;
        }
        self
    }
}

/// A covered read keeps the standing waits. Release the lane before waiting for ring space.
fn hold_lane_for_feed<'a>(
    lane: &'a LaneState,
    needs_feed: bool,
    queued: Option<(QueuedFeed, &Mutex<crate::vk::arena::FeedState>)>,
    card_waits: &dyn Fn() -> Result<crate::vk::provider::CardWaits, VkResult>,
    standing_waits: &dyn Fn() -> Vec<(VkSemaphore, u64)>,
    wait_card: &dyn Fn(VkSemaphore, u64) -> Result<(), VkResult>,
) -> Result<(LaneHold<'a>, Vec<(VkSemaphore, u64)>), VkResult> {
    if !needs_feed {
        let guard = lane.hold();
        return Ok((guard, standing_waits()));
    }
    loop {
        let guard = lane.hold();
        let scan = if let Some((batch, coverage)) = queued {
            let state = coverage.lock().unwrap_or_else(|e| e.into_inner());
            let Some(generation) = state.begin(batch.given) else {
                return Ok((guard, standing_waits()));
            };
            Some((batch.covered, coverage, generation))
        } else {
            None
        };
        match card_waits()? {
            crate::vk::provider::CardWaits::Ready(waits) => {
                if let Some((covered, coverage, generation)) = scan {
                    coverage.lock().unwrap_or_else(|e| e.into_inner()).ready(generation, covered);
                }
                return Ok((guard, waits));
            }
            crate::vk::provider::CardWaits::Wait(sem, val) => {
                drop(guard);
                wait_card(sem, val)?;
            }
        }
    }
}

/// A submission reads title memory when it records commands (including an inserted A8 copy) or presents an image composed from it.
fn submission_reads_title(cmds: &[VkCommandBuffer], present: bool) -> bool {
    !cmds.is_empty() || present
}

fn hold_lane_and_feed<'a>(
    vk: &backend::VkBackend,
    lane: &'a LaneState,
) -> Result<(LaneHold<'a>, Vec<(VkSemaphore, u64)>), VkResult> {
    hold_lane_for_feed(
        lane,
        true,
        None,
        &|| vk.ctx.card_waits(),
        &Vec::new,
        &|sem, val| vk.ctx.wait_card(sem, val),
    )
}

/// Flush only for uncovered title reads. Every submission waits for standing binds and copies.
fn hold_title_lane<'a>(
    vk: &backend::VkBackend,
    lane: &'a LaneState,
    reads_title: bool,
    feed: Option<QueuedFeed>,
) -> Result<(LaneHold<'a>, Vec<(VkSemaphore, u64)>), VkResult> {
    #[cfg(test)]
    if let Some(res) = FAIL_TITLE_HOLD.with(std::cell::Cell::take) {
        return Err(res);
    }
    hold_lane_for_feed(
        lane,
        reads_title,
        feed.and_then(|batch| Some((batch, &vk.ctx.title_provider().ok()?.arena()?.feed))),
        &|| vk.ctx.card_waits(),
        &|| vk.ctx.standing_waits(),
        &|sem, val| vk.ctx.wait_card(sem, val),
    )
}

#[cfg(test)]
thread_local! {
    static FAIL_TITLE_HOLD: std::cell::Cell<Option<VkResult>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn lane_points() -> Result<Vec<(VkSemaphore, u64)>, VkResult> {
    let lanes = match backend::initialized() {
        None => Lanes::None,
        Some(_) => clocks().map_or(Lanes::Unclocked, |clocks| Lanes::Clocked(&clocks.lanes)),
    };
    last_points(lanes, |lane| LAST[lane].load(Ordering::Acquire))
}

fn last_points(
    lanes: Lanes<'_>,
    last: impl Fn(usize) -> u64,
) -> Result<Vec<(VkSemaphore, u64)>, VkResult> {
    let lanes = match lanes {
        Lanes::None => &[][..],
        Lanes::Unclocked => return Err(VK_ERROR_INITIALIZATION_FAILED),
        Lanes::Clocked(lanes) => lanes,
    };
    let points = lanes.iter().enumerate();
    let points = points.map(|(k, lane)| (lane.sem, last(k)));
    Ok(points.filter(|&(_, last)| last != 0).collect())
}

pub(crate) fn retire_after_active_submits<T: Send + 'static>(thing: T) {
    let points = match clocks() {
        Some(clocks) => active_lane_points(&clocks.lanes),
        None => std::array::from_fn(|k| LAST[k].load(Ordering::Acquire)),
    };
    push_retired(Retired {
        points,
        _thing: Box::new(thing),
    });
}

pub(crate) fn retire_unrecorded<T: Send + 'static>(thing: T) {
    retire_since(thing, now());
}

pub(crate) fn retire_since<T: Send + 'static>(thing: T, born: u64) {
    RETIRING.fetch_add(1, Ordering::Relaxed);
    let max_turn = OPENED.load(Ordering::Acquire);
    let was_empty = {
        let mut pending = PENDING_SINCE.lock().unwrap_or_else(|e| e.into_inner());
        let was_empty = pending.is_empty();
        pending.push(PendingSince {
            born,
            max_turn,
            thing: Box::new(RetireGuard(thing)),
        });
        PENDING_SINCE_COUNT.store(pending.len(), Ordering::SeqCst);
        was_empty
    };
    if was_empty {
        wake_reaper();
    }
}

pub(crate) fn retiring() -> u64 {
    RETIRING.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn waits_on<T: 'static>(cmds: &[VkCommandBuffer]) -> Vec<bool> {
    let mut entries: Vec<(u64, u64)> = {
        let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        cmds.iter()
            .filter_map(|c| open.get(c).filter(|o| !o.cleanup_pending))
            .map(|o| (o.turn, o.closed))
            .collect()
    };
    OpenSnapshot::build(&mut entries);
    let snapshot = OpenSnapshot {
        watermark: OPENED.load(Ordering::Acquire),
        entries,
    };
    let pending = PENDING_SINCE.lock().unwrap_or_else(|e| e.into_inner());
    pending
        .iter()
        .filter(|p| p.thing.is::<RetireGuard<T>>())
        .map(|p| !snapshot.is_clear(p.born, p.max_turn))
        .collect()
}

#[cfg(test)]
pub(crate) fn retire_passed<T: 'static>(cmds: &[VkCommandBuffer], ours: impl Fn(&T) -> bool) {
    let mut entries: Vec<(u64, u64)> = {
        let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        cmds.iter()
            .filter_map(|c| open.get(c).filter(|o| !o.cleanup_pending))
            .map(|o| (o.turn, o.closed))
            .collect()
    };
    OpenSnapshot::build(&mut entries);
    let snapshot = OpenSnapshot { watermark: OPENED.load(Ordering::Acquire), entries };
    let picked = |thing: &(dyn Any + Send)| thing.downcast_ref::<RetireGuard<T>>().is_some_and(|g| ours(&g.0));
    let mut gone: Vec<Box<dyn Any + Send>> = Vec::new();
    {
        let mut pending = PENDING_SINCE.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < pending.len() {
            if picked(&*pending[i].thing) && snapshot.is_clear(pending[i].born, pending[i].max_turn) {
                gone.push(pending.swap_remove(i).thing);
            } else {
                i += 1;
            }
        }
        PENDING_SINCE_COUNT.store(pending.len(), Ordering::SeqCst);
    }
    {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < retired.len() {
            if picked(&*retired[i]._thing) {
                gone.push(retired.swap_remove(i)._thing);
            } else {
                i += 1;
            }
        }
        RETIRED_COUNT.store(retired.len(), Ordering::SeqCst);
    }
    drop(gone);
}

fn begin_submit(cmds: &[VkCommandBuffer], lane: usize, value: u64) -> Vec<VkCommandBuffer> {
    if cmds.is_empty() || DEFERRED_PENDING.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let mut moved = Vec::new();
    for &c in cmds {
        if let Some(k) = kept.get_mut(&c)
            && k.pending > 0
        {
            k.pending -= 1;
            k.submitting += 1;
            k.submitting_points[lane] = k.submitting_points[lane].max(value);
            moved.push(c);
        }
    }
    moved
}

fn finish_submit(
    moved: &[VkCommandBuffer],
    lane: usize,
    value: u64,
    ok: bool,
) -> (Vec<(VkCommandBuffer, u64)>, Vec<(VkCommandBuffer, u64)>) {
    if moved.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut ended = Vec::new();
    let (freed, gone_abandoned, gone_discarded) = {
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let mut dec = 0usize;
        let mut freed = Vec::new();
        let mut gone_abandoned = Vec::new();
        let mut gone_discarded = Vec::new();
        for c in moved {
            let Some(k) = kept.get_mut(c) else {
                continue;
            };
            if k.submitting > 0 {
                k.submitting -= 1;
                if ok {
                    dec += 1;
                } else {
                    k.pending += 1;
                }
                if k.submitting == 0 {
                    k.submitting_points = [0; LANES];
                } else if k.submitting_points[lane] == value {
                    k.submitting_points[lane] = 0;
                }
            }
            if ok && k.gone && k.pending == 0 && k.submitting == 0 {
                // Keep the generation in OPEN until cleanup so an absent entry
                // cannot authorise deletion of another recording's state.
                let recording = open.entry(*c).or_insert_with(|| Open {
                    closed: RECORDING,
                    turn: OPENED.fetch_add(1, Ordering::AcqRel) + 1,
                    cleanup_pending: true,
                    scratch: None,
                });
                recording.cleanup_pending = true;
                ended.extend(recording.scratch.take());
                if k.discarded {
                    gone_discarded.push((*c, recording.turn));
                } else {
                    gone_abandoned.push((*c, recording.turn));
                }
                if let Some(k) = kept.remove(c)
                    && !k.things.is_empty()
                {
                    freed.push(k);
                }
            }
        }
        if dec != 0 {
            DEFERRED_PENDING.fetch_sub(dec, Ordering::Release);
        }
        (freed, gone_abandoned, gone_discarded)
    };
    drop(ended);
    release(freed);
    (gone_abandoned, gone_discarded)
}

fn complete_submitted_cmds(
    cmds: &[VkCommandBuffer],
    submitting: &[VkCommandBuffer],
    lane: usize,
    sent: (VkSemaphore, u64),
    post_readback: impl FnOnce(),
) {
    super::readback::on_submitted(cmds, sent);
    post_readback();
    let (gone_abandoned, gone_discarded) = finish_submit(submitting, lane, sent.1, true);
    forget_generation(&gone_abandoned, true, false);
    forget_generation(&gone_discarded, true, true);
}

#[cfg(test)]
pub(crate) fn finish_deferred_submit_for_test(
    cmds: &[VkCommandBuffer],
    lane: usize,
    point: (VkSemaphore, u64),
) {
    let moved = begin_submit(cmds, lane, point.1);
    {
        let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        record_points(&mut sent, cmds, lane, point.1);
    }
    complete_submitted_cmds(cmds, &moved, lane, point, || {});
}

fn completed_lanes(clocks: &Clocks) -> [u64; LANES] {
    let Some(vk) = backend::get() else {
        return [u64::MAX; LANES];
    };
    std::array::from_fn(|k| {
        clocks.lanes.get(k).map_or(u64::MAX, |lane| {
            lane.through(vk, LAST[k].load(Ordering::Acquire))
        })
    })
}

fn extract_completed(retired: &mut Vec<Retired>, done: &[u64; LANES], dead: &mut Vec<Retired>) {
    let mut i = 0;
    while i < retired.len() {
        if retired[i].points.iter().zip(done).all(|(&p, &d)| p <= d) {
            dead.push(retired.swap_remove(i));
        } else {
            i += 1;
        }
    }
}

fn promote_pending_since_with(
    pending: &mut Vec<PendingSince>,
    snapshot: &OpenSnapshot,
    now_points: [u64; LANES],
    promoted: &mut Vec<Retired>,
) {
    let mut i = 0;
    while i < pending.len() {
        if snapshot.is_clear(pending[i].born, pending[i].max_turn) {
            let item = pending.swap_remove(i);
            promoted.push(Retired {
                points: now_points,
                _thing: item.thing,
            });
        } else {
            i += 1;
        }
    }
}

fn snapshot_open(scratch: &mut Vec<(u64, u64)>) -> OpenSnapshot {
    scratch.clear();
    let watermark = {
        let open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let watermark = OPENED.load(Ordering::Acquire);
        scratch.extend(
            open.values()
                .filter(|o| !o.cleanup_pending)
                .map(|o| (o.turn, o.closed)),
        );
        watermark
    };
    OpenSnapshot::build(scratch);
    OpenSnapshot {
        watermark,
        entries: std::mem::take(scratch),
    }
}

fn sweep_pending_since(clocks: &Clocks, open_scratch: &mut Vec<(u64, u64)>, promoted: &mut Vec<Retired>) {
    if PENDING_SINCE_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let snapshot = snapshot_open(open_scratch);
    promote_clear(&PENDING_SINCE, &PENDING_SINCE_COUNT, &snapshot, &clocks.lanes, promoted);
    *open_scratch = snapshot.entries;
    if !promoted.is_empty() {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        retired.append(promoted);
        RETIRED_COUNT.store(retired.len(), Ordering::Release);
    }
}

/// Lane points are read under each lane's submit lock, so they are behind every submission inside `vkQueueSubmit2` that had not published to `LAST`: a closed list's submission may be in flight and the card may already read what it names.
/// Lock order: `pending` is let go before any lane's lock; lanes are taken one at a time, each only to read its point, with no other lock held.
fn promote_clear(
    pending: &Mutex<Vec<PendingSince>>,
    count: &AtomicUsize,
    snapshot: &OpenSnapshot,
    lanes: &[LaneState],
    promoted: &mut Vec<Retired>,
) {
    promoted.clear();
    {
        let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
        promote_pending_since_with(&mut pending, snapshot, [0; LANES], promoted);
        count.store(pending.len(), Ordering::Release);
    }
    if promoted.is_empty() {
        return;
    }
    let points = active_lane_points(lanes);
    for item in promoted.iter_mut() {
        item.points = points;
    }
}

fn collect_into(clocks: &Clocks, dead: &mut Vec<Retired>) {
    if RETIRED_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let done = completed_lanes(clocks);
    dead.clear();
    {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        if retired.is_empty() {
            RETIRED_COUNT.store(0, Ordering::Release);
            return;
        }
        extract_completed(&mut retired, &done, dead);
        RETIRED_COUNT.store(retired.len(), Ordering::Release);
    }
    dead.clear();
}

struct Reaper {
    parked: AtomicBool,
    lock: Mutex<bool>,
    wake: Condvar,
}

static REAPER: OnceLock<Option<Reaper>> = OnceLock::new();

fn reaper() -> Option<&'static Reaper> {
    clocks()?;
    REAPER
        .get_or_init(|| {
            match crate::host_thread::spawn(pengvin_linux::thread::Class::Io, "pengvin-retire", reaper_loop) {
                Ok(_) => Some(Reaper {
                    parked: AtomicBool::new(false),
                    lock: Mutex::new(true),
                    wake: Condvar::new(),
                }),
                Err(error) => {
                    tracing::error!(%error, "could not start the retirement reaper");
                    None
                }
            }
        })
        .as_ref()
}

fn wake_reaper() {
    let Some(r) = reaper() else {
        return;
    };
    if r.parked.load(Ordering::SeqCst) {
        let mut active = r.lock.lock().unwrap_or_else(|e| e.into_inner());
        *active = true;
        r.wake.notify_one();
    }
}

const REAPER_POLL: std::time::Duration = std::time::Duration::from_millis(2);

fn reaper_loop() {
    crate::topology::pin_background_worker();
    let (Some(clocks), Some(r)) = (clocks(), reaper()) else {
        return;
    };
    let mut open_scratch = Vec::new();
    let mut promoted = Vec::new();
    let mut dead = Vec::new();
    loop {
        sweep_pending_since(clocks, &mut open_scratch, &mut promoted);
        collect_into(clocks, &mut dead);
        super::readback::drain_completed();
        if PENDING_SINCE_COUNT.load(Ordering::Acquire) == 0
            && RETIRED_COUNT.load(Ordering::Acquire) == 0
            && !super::readback::values_in_flight()
        {
            let mut active = r.lock.lock().unwrap_or_else(|e| e.into_inner());
            r.parked.store(true, Ordering::SeqCst);
            while PENDING_SINCE_COUNT.load(Ordering::SeqCst) == 0
                && RETIRED_COUNT.load(Ordering::SeqCst) == 0
                && !super::readback::values_in_flight()
            {
                *active = false;
                active = r.wake.wait(active).unwrap_or_else(|e| e.into_inner());
            }
            r.parked.store(false, Ordering::Release);
        } else {
            std::thread::sleep(REAPER_POLL);
        }
    }
}

fn image_barriers(inits: &[ImageInit]) -> Vec<VkImageMemoryBarrier2> {
    inits
        .iter()
        .map(|i| VkImageMemoryBarrier2 {
            s_type: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
            p_next: std::ptr::null(),
            src_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            src_access_mask: 0,
            dst_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            dst_access_mask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
            old_layout: VK_IMAGE_LAYOUT_UNDEFINED,
            new_layout: VK_IMAGE_LAYOUT_GENERAL,
            src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            image: i.image.image,
            subresource_range: VkImageSubresourceRange {
                aspect_mask: i.aspect,
                base_mip_level: 0,
                level_count: i.mips,
                base_array_layer: 0,
                layer_count: i.layers,
            },
        })
        .collect()
}

pub(crate) fn last_point(lane: usize) -> Option<(VkSemaphore, u64)> {
    let clocks = clocks()?;
    let l = clocks.lanes.get(lane)?;
    let last = LAST[lane].load(Ordering::Acquire);
    (last != 0).then_some((l.sem, last))
}

pub(crate) fn assign(kind: QueueKind) -> usize {
    let Some(clocks) = clocks() else {
        return GRAPHICS;
    };
    let mut queues = clocks.queues.lock().unwrap_or_else(|e| e.into_inner());
    let vk = backend::get();
    let urgent = vk.and_then(|vk| vk.kept_lane());
    let lane = pick_lane(kind, &queues[..clocks.lanes.len()], |l| vk.is_some_and(|vk| vk.lane_is_dma(l)), urgent);
    queues[lane] += 1;
    lane
}

fn pick_lane(kind: QueueKind, assigned: &[u32], is_dma: impl Fn(usize) -> bool, urgent: Option<usize>) -> usize {
    let least = |dma: bool| {
        (1..assigned.len())
            .filter(|&l| Some(l) != urgent && is_dma(l) == dma)
            .min_by_key(|&l| assigned[l])
    };
    match kind {
        QueueKind::Graphics => GRAPHICS,
        QueueKind::Compute => least(false).unwrap_or(GRAPHICS),
        QueueKind::Transfer => least(true).or_else(|| least(false)).unwrap_or(GRAPHICS),
    }
}

pub(crate) fn unassign(lane: usize) {
    if let Some(clocks) = clocks() {
        let mut queues = clocks.queues.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = queues.get_mut(lane) {
            *n = n.saturating_sub(1);
        }
    }
}

pub(crate) fn record_inits(cmd: VkCommandBuffer, inits: &[ImageInit]) {
    let Some(vk) = backend::get() else {
        return;
    };
    if inits.is_empty() {
        return;
    }
    let barriers = image_barriers(inits);
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 0,
        p_memory_barriers: std::ptr::null(),
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: barriers.len() as u32,
        p_image_memory_barriers: barriers.as_ptr(),
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

pub(crate) enum Shift {
    Moved,
    Unmoved,
    Busy,
    Pending,
}

struct Mover {
    lane: usize,
    cmd: VkCommandBuffer,
    sem: VkSemaphore,
}

static MOVER: OnceLock<Option<Mover>> = OnceLock::new();
static MOVES: AtomicU64 = AtomicU64::new(0);

fn mover() -> Option<&'static Mover> {
    MOVER
        .get_or_init(|| {
            let vk = backend::get()?;
            let lane = mover_lane(vk.lanes().clamp(1, LANES), vk.kept_lane());
            let pool = vk.create_family_pool(vk.lane_family(lane))?;
            let cmd = vk.allocate_command_buffer(pool, false)?;
            let sem = vk.create_timeline_semaphore(0)?;
            (vk.begin_command_buffer(cmd) && vk.end_command_buffer(cmd)).then_some(Mover { lane, cmd, sem })
        })
        .as_ref()
}

fn mover_lane(lanes: usize, urgent: Option<usize>) -> usize {
    (1..lanes).rev().find(|&l| Some(l) != urgent).unwrap_or(GRAPHICS)
}

fn nanos(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

pub(crate) fn quiet(timeout: std::time::Duration) -> bool {
    let (Some(vk), Some(clocks)) = (backend::get(), clocks()) else {
        return true;
    };
    let points: Vec<(VkSemaphore, u64)> = clocks
        .lanes
        .iter()
        .enumerate()
        .filter_map(|(k, l)| {
            let v = LAST[k].load(Ordering::Acquire);
            (v != 0).then_some((l.sem, v))
        })
        .collect();
    vk.wait_semaphores(&points, false, nanos(timeout))
}

pub(crate) fn shift(force: bool, place: impl FnOnce() -> bool, timeout: std::time::Duration) -> Shift {
    let (Some(vk), Some(mover)) = (backend::get(), mover()) else {
        return Shift::Unmoved;
    };
    let value = {
        let _mover_guard = MOVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let last = MOVES.load(Ordering::Acquire);
        if vk.semaphore_value(mover.sem) < last {
            return Shift::Pending;
        }
        let busy = clocks().is_some_and(|c| {
            let done = completed_lanes(c);
            (0..c.lanes.len()).any(|k| done[k] < LAST[k].load(Ordering::Acquire))
        });
        if !force && busy {
            return Shift::Busy;
        }
        if !place() {
            return Shift::Unmoved;
        }
        let value = last + 1;
        let ready = if vk.ctx.title_provider().ok().and_then(crate::vk::provider::Provider::arena).is_some() {
            match clocks() {
                Some(clocks) => hold_lane_and_feed(vk, &clocks.lanes[mover.lane])
                    .map(|(guard, waits)| (Some(guard), waits)),
                None => vk.ctx.card_waits_unlocked().map(|waits| (None, waits)),
            }
        } else {
            Ok((None, Vec::new()))
        };
        let sent = match ready {
            Ok((_lane, card_waits)) => {
                let _named = super::sends::naming(super::sends::Kind::Mover);
                vk.queue_submit2_with_card(mover.lane, &[mover.cmd], &[], &[(mover.sem, value)], &card_waits)
            }
            Err(res) => Err(res),
        };
        if let Err(res) = sent {
            tracing::warn!(res, "title memory moves not started off the title's submissions");
            return Shift::Moved;
        }
        MOVES.store(value, Ordering::Release);
        value
    };
    vk.wait_semaphores(&[(mover.sem, value)], false, nanos(timeout));
    Shift::Moved
}

pub(crate) fn mesh_vs_to_cs_barrier(cmd: VkCommandBuffer) {
    let Some(vk) = backend::get() else { return; };
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: 0x0000_0008, // VERTEX_SHADER_BIT
        src_access_mask: 0,
        dst_stage_mask: 0x0000_0800, // COMPUTE_SHADER_BIT
        dst_access_mask: 0,
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: &mem,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

pub(crate) fn mesh_cs_to_vs_barrier(cmd: VkCommandBuffer, indirect: bool) {
    let Some(vk) = backend::get() else { return; };
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: 0x0000_0800, // COMPUTE_SHADER_BIT
        src_access_mask: 0x0000_0040, // SHADER_WRITE_BIT
        dst_stage_mask: 0x0000_0008 | if indirect { 0x0000_0002 } else { 0 }, // VERTEX_SHADER | DRAW_INDIRECT
        dst_access_mask: 0x0000_0020 | if indirect { 0x0000_0001 } else { 0 }, // SHADER_READ | INDIRECT_COMMAND_READ
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: &mem,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

pub(crate) fn memory_barrier(cmd: VkCommandBuffer) {
    let Some(vk) = backend::get() else {
        return;
    };
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        src_access_mask: VK_ACCESS_2_MEMORY_WRITE_BIT,
        dst_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dst_access_mask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: &mem,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

fn work_lane(clocks: &Clocks, done: &[u64; LANES], from: usize) -> usize {
    let vk = backend::get();
    choose_work_lane(
        clocks.lanes.len(),
        done,
        |l| LAST[l].load(Ordering::Acquire),
        |l| vk.is_some_and(|vk| vk.lane_is_dma(l)),
        vk.and_then(|vk| vk.kept_lane()),
        from,
    )
}

fn choose_work_lane(
    lanes: usize,
    done: &[u64; LANES],
    last_of: impl Fn(usize) -> u64,
    dma: impl Fn(usize) -> bool,
    urgent: Option<usize>,
    from: usize,
) -> usize {
    let usable = |l: usize| !dma(l) && Some(l) != urgent;
    (1..lanes)
        .chain([GRAPHICS])
        .filter(|&l| usable(l))
        .find(|&l| done[l] >= last_of(l))
        .or_else(|| usable(from).then_some(from))
        .or_else(|| (1..lanes).filter(|&l| usable(l)).min_by_key(|&l| last_of(l).saturating_sub(done[l])))
        .unwrap_or(GRAPHICS)
}

fn take_work<Z, I, R>(
    zeros: impl FnOnce() -> Z,
    inits: impl FnOnce() -> I,
    notices: impl FnOnce() -> R,
) -> (Z, I, R) {
    let notices = notices();
    let zeros = zeros();
    let inits = inits();
    (zeros, inits, notices)
}

struct RecordedPrologue {
    cmd: VkCommandBuffer,
    inits: Vec<ImageInit>,
    used: crate::d3d12x::textures::RetileBatchHold,
    zeros: Vec<Arc<NativeImage>>,
    compacts: Vec<crate::d3d12x::textures::CompactDone>,
    commits: Option<crate::d3d12x::bindless_split::RingLease>,
    /// The NV05 pager's staged title writes copied into its card memory (`pager_vram`).
    vram: Option<crate::pager_vram::Upload>,
    streamed: Option<crate::d3d12x::host_textures::send::Recorded<'static>>,
}

fn record_prologue_body(
    vk: &backend::VkBackend,
    cmd: VkCommandBuffer,
    inits: Vec<ImageInit>,
    zeros: Vec<Arc<NativeImage>>,
    retiles: Vec<RetileJob>,
    mut compacts: Vec<crate::d3d12x::textures::CompactDone>,
    tail: Tail,
    streamed: bool,
) -> RecordedPrologue {
    vk.begin_command_buffer(cmd);
    // Placed chunks' copies first: the retiles below may read a chunk placed since the last
    // prologue, from card memory. The upload ends with a barrier.
    let vram = match tail {
        Tail::Prologue => crate::pager_vram::record(vk, cmd),
        Tail::Streamed | Tail::Urgent(_) => None,
    };
    if !inits.is_empty() {
        record_inits(cmd, &inits);
    }
    if !zeros.is_empty() {
        record_zeros(cmd, &zeros);
    }
    let streamed = if streamed && crate::d3d12x::streamed::queued() {
        vk.retiler().map(|retiler| crate::d3d12x::streamed::record(retiler, cmd))
    } else {
        None
    };
    let mut used = crate::d3d12x::textures::RetileBatchHold::with_capacity(retiles.len());
    if !retiles.is_empty() {
        memory_barrier(cmd);
        let mut last_pipeline = VK_NULL_HANDLE;
        for r in retiles {
            crate::d3d12x::textures::record_retile_batched(cmd, r, &mut last_pipeline, &mut used);
        }
    }
    if !compacts.is_empty() {
        memory_barrier(cmd);
        crate::d3d12x::textures::record_compactions(cmd, &mut compacts);
    }
    memory_barrier(cmd);
    let mut commits = None;
    match tail {
        Tail::Prologue => {
            commits = crate::d3d12x::bindless_split::record_prologue_commits_synced(vk, cmd);
            let late = crate::d3d12x::textures::take_promoted();
            if !late.is_empty() {
                memory_barrier(cmd);
                let mut last_pipeline = VK_NULL_HANDLE;
                for r in late {
                    crate::d3d12x::textures::record_retile_batched(cmd, r, &mut last_pipeline, &mut used);
                }
                memory_barrier(cmd);
            }
        }
        Tail::Streamed => {}
        Tail::Urgent(copies) => {
            if !copies.is_empty() {
                record_slot_copies(cmd, &copies);
                URGENT_COPIES.fetch_add(copies.len() as u64, Ordering::Relaxed);
            }
        }
    }
    vk.end_command_buffer(cmd);
    RecordedPrologue {
        cmd,
        inits,
        used,
        zeros,
        compacts,
        commits,
        vram,
        streamed,
    }
}

fn record_prologue_cmd(
    vk: &backend::VkBackend,
    p: &mut PrologueState,
    lane: usize,
    done_lane: u64,
    inits: Vec<ImageInit>,
    zeros: Vec<Arc<NativeImage>>,
    retiles: Vec<RetileJob>,
    compacts: Vec<crate::d3d12x::textures::CompactDone>,
    tail: Tail,
) -> Option<RecordedPrologue> {
    if p.pools[lane] == VK_NULL_HANDLE {
        p.pools[lane] = vk.create_family_pool(vk.lane_family(lane)).unwrap_or(VK_NULL_HANDLE);
    }
    let cmd = match p.spare.iter().position(|&(l, _, at)| l == lane && at <= done_lane) {
        Some(i) => {
            let (_, cmd, _) = p.spare.swap_remove(i);
            vk.reset_command_buffer(cmd);
            cmd
        }
        None => match vk.allocate_command_buffer(p.pools[lane], false) {
            Some(cmd) => cmd,
            None => {
                clear_urgent_init_pending(&inits);
                return None;
            }
        },
    };
    let streamed = matches!(tail, Tail::Prologue | Tail::Streamed);
    debug_assert!(!(streamed && vk.lane_is_dma(lane)), "a prologue on DMA lane {lane}");
    Some(record_prologue_body(vk, cmd, inits, zeros, retiles, compacts, tail, streamed))
}

fn record_urgent_cmd(
    vk: &backend::VkBackend,
    up: &mut UrgentPoolState,
    lane: usize,
    done_lane: u64,
    inits: Vec<ImageInit>,
    retiles: Vec<RetileJob>,
    copies: Vec<UrgentSlotCopy>,
) -> Option<RecordedPrologue> {
    if up.pool == VK_NULL_HANDLE {
        up.pool = vk.create_family_pool(vk.lane_family(lane)).unwrap_or(VK_NULL_HANDLE);
    }
    let cmd = match up.spare.iter().position(|&(_, at)| at <= done_lane) {
        Some(i) => {
            let (cmd, _) = up.spare.swap_remove(i);
            vk.reset_command_buffer(cmd);
            cmd
        }
        None => match vk.allocate_command_buffer(up.pool, false) {
            Some(cmd) => cmd,
            None => {
                clear_urgent_init_pending(&inits);
                return None;
            }
        },
    };
    Some(record_prologue_body(
        vk,
        cmd,
        inits,
        Vec::new(),
        retiles,
        Vec::new(),
        Tail::Urgent(copies),
        false,
    ))
}

fn submit_standalone_prologue(
    clocks: &Clocks,
    vk: &backend::VkBackend,
    p: &mut PrologueState,
    lane: usize,
    mut rec: RecordedPrologue,
    after: Option<(VkSemaphore, u64)>,
) -> Result<Streamed, VkResult> {
    let prev = p.last;
    let point = prev + 1;
    let mut waits: Vec<(VkSemaphore, u64)> = Vec::new();
    if prologue_pending(vk, clocks.prologue_sem, prev) {
        waits.push((clocks.prologue_sem, prev));
    }
    if let Some(after) = after {
        waits.push(after);
    }
    waits.extend(urgent_pending(clocks, vk));
    let mut value = 0;
    let sent = match hold_lane_and_feed(vk, &clocks.lanes[lane]) {
        Ok((mut lane_last, card_waits)) => {
            value = *lane_last + 1;
            let signals = [(clocks.lanes[lane].sem, value), (clocks.prologue_sem, point)];
            let _named = super::sends::naming(super::sends::Kind::Prologue);
            let sent = vk.queue_submit2_with_card(lane, std::slice::from_ref(&rec.cmd), &waits, &signals, &card_waits);
            if sent.is_ok() {
                *lane_last = value;
                LAST[lane].store(value, Ordering::Release);
                p.last = point;
                PROLOGUE_LAST.store(point, Ordering::Release);
                p.spare.push((lane, rec.cmd, value));
            }
            drop(lane_last);
            sent
        }
        Err(res) => {
            p.spare.push((lane, rec.cmd, 0));
            Err(res)
        }
    };
    clear_urgent_init_pending(&rec.inits);
    if sent.is_ok() {
        for c in &mut rec.compacts {
            c.mark_submitted();
        }
    }
    let streamed = rec.streamed.take();
    retire_submitted((rec.inits, rec.used, rec.zeros, rec.compacts, rec.commits, rec.vram));
    sent.map(|()| Streamed { recorded: streamed, lane, value })
}

/// An inline prologue: the fields drop in order, so `rec` goes first while `clocks.prologue` is still held and its streamed ops requeue under the lock.
struct Inline<R, G> {
    rec: R,
    p: G,
}

#[must_use = "a prologue's streamed ops are given to streamed_submitted once clocks.prologue is let go"]
struct Streamed {
    recorded: Option<crate::d3d12x::host_textures::send::Recorded<'static>>,
    lane: usize,
    value: u64,
}

fn streamed_submitted(streamed: Streamed) {
    if let Some(recorded) = streamed.recorded {
        let (sent, shows) = crate::d3d12x::streamed::submitted(recorded);
        retire_submitted(sent);
        if shows.is_empty() {
            return;
        }
        let mut before: [u64; LANES] = std::array::from_fn(|k| LAST[k].load(Ordering::Acquire));
        let (first, rest) = crate::d3d12x::streamed::first_shows(shows);
        if !first.is_empty() {
            // A handle that shows no texture yet is shown now, not when the submission retires:
            // the title is told a read landed before this and draws with the new handle at once,
            // so a show held to the retire left those frames reading the zero placeholder (#1561:
            // the flicker with streaming on). The prologue's uploads end in an all-commands
            // barrier, and every later title submission waits on the prologue, so what the title
            // sends from now on reads the texels. Lists already sent, on the prologue's own lane
            // too, count as pending; the title does not sample a handle it was not yet told of.
            let mut now = before;
            now[streamed.lane] = streamed.value.saturating_sub(1);
            let done = clocks().map_or([u64::MAX; LANES], completed_lanes);
            crate::d3d12x::streamed::make_shows(first, pending_before(&now, &done));
        }
        if !rest.is_empty() {
            // A handle that shows a texture already is sampled by lists on the card: it moves to
            // the new one only once the upload into it has retired.
            before[streamed.lane] = 0;
            retire_at(streamed.lane, streamed.value, ShowsAtPoint { shows: Some(rest), before });
        }
    }
}

struct ShowsAtPoint {
    shows: Option<crate::d3d12x::host_textures::send::Shows>,
    before: [u64; LANES],
}

impl Drop for ShowsAtPoint {
    fn drop(&mut self) {
        if let Some(shows) = self.shows.take() {
            let done = clocks().map_or([u64::MAX; LANES], completed_lanes);
            crate::d3d12x::streamed::make_shows(shows, pending_before(&self.before, &done));
        }
    }
}

fn retire_at<T: Send + 'static>(lane: usize, value: u64, thing: T) {
    let mut points = [0; LANES];
    points[lane] = value;
    push_retired(Retired {
        points,
        _thing: Box::new(thing),
    });
}

fn pending_before(before: &[u64; LANES], done: &[u64; LANES]) -> bool {
    before.iter().zip(done).any(|(&b, &d)| b > d)
}

pub(crate) fn send_streamed_now() -> Result<(), VkResult> {
    let (Some(vk), Some(clocks)) = (backend::get(), clocks()) else {
        return Ok(());
    };
    let mut p = clocks.lock_prologue();
    if !crate::d3d12x::streamed::queued() {
        return Ok(());
    }
    let done = completed_lanes(clocks);
    let lane = work_lane(clocks, &done, GRAPHICS);
    let Some(rec) = record_prologue_cmd(vk, &mut p, lane, done[lane], Vec::new(), Vec::new(), Vec::new(), Vec::new(), Tail::Streamed) else {
        return Ok(());
    };
    let streamed = submit_standalone_prologue(clocks, vk, &mut p, lane, rec, None)?;
    drop(p);
    streamed_submitted(streamed);
    Ok(())
}

fn flush_after_dma(clocks: &'static Clocks, vk: &backend::VkBackend, from: usize, mut retiles: Vec<RetileJob>, after: (VkSemaphore, u64)) -> Result<(), VkResult> {
    for r in &retiles {
        crate::d3d12x::textures::prepare_retile_job(r);
    }
    crate::d3d12x::textures::prepare_pending_unlocked();
    crate::d3d12x::bindless_split::sync_table_writes();
    let mut p = clocks.lock_prologue();
    crate::d3d12x::bindless_split::sync_table_writes();
    let (stolen, popped_batch) = URGENT_QUEUE.steal();
    clear_urgent_init_pending_items(&stolen);
    let (zeros, mut inits, (mut pending, deferred_urgent)) = take_work(take_zeros, take_inits, take_notices);
    if deferred_urgent && URGENT_QUEUE.has_in_flight(popped_batch) {
        URGENT_QUEUE.wait_batch_submitted(popped_batch);
        let (more, _) = take_notices();
        pending.extend(more);
    }
    for item in stolen {
        inits.push(item.init);
        retiles.push(item.job);
    }
    retiles.extend(pending);
    crate::d3d12x::textures::sort_retile_jobs(&mut retiles);
    if inits.is_empty() && retiles.is_empty() && zeros.is_empty() {
        drop(p);
        URGENT_QUEUE.wait_batch_submitted(popped_batch);
        return Ok(());
    }
    let done = completed_lanes(clocks);
    let lane = if zeros.iter().any(|z| needs_graphics(z)) {
        GRAPHICS
    } else {
        work_lane(clocks, &done, from)
    };
    let tail = Tail::Prologue;
    let Some(rec) = record_prologue_cmd(vk, &mut p, lane, done[lane], inits, zeros, retiles, Vec::new(), tail) else {
        return Ok(());
    };
    URGENT_QUEUE.sync_before_submit(popped_batch, rec.commits.is_some());
    let streamed = submit_standalone_prologue(clocks, vk, &mut p, lane, rec, Some(after))?;
    drop(p);
    streamed_submitted(streamed);
    Ok(())
}

fn prologue_has_work(inits: bool, retiles: bool, zeros: bool, compacts: bool, dirty: impl FnOnce() -> bool) -> bool {
    inits || retiles || zeros || compacts || dirty()
}

// Ordering: `enqueue_urgent` precedes `commit_view_descriptor` so a dirty-block snapshot seeing the new descriptor cannot miss its older queued slot copy; `sync_before_submit` strips still-queued slot copies and waits for popped batches to publish their point, then the block copy waits on the urgent lane's point; view creation never takes `clocks.prologue`.
// Lock order, prologue path: `clocks.prologue` -> `URGENT_QUEUE.state` (leaf) / texture store / `ENGINE` (leaf) -> `clocks.lanes[lane].lock` -> `VkQueueHandle::lock`.
// Urgent worker: `URGENT_QUEUE.state`, then `ENGINE` (dropped before recording), then `clocks.urgent_pool` -> `clocks.lanes[urgent].lock` -> `VkQueueHandle::lock`.

#[derive(Clone, Copy, Debug)]
pub(crate) struct UrgentSlotCopy {
    pub src_buf: VkBuffer,
    pub src_off: u64,
    pub dst_buf: VkBuffer,
    pub dst_off: u64,
    pub bytes: u64,
}

enum Tail {
    Prologue,
    Streamed,
    Urgent(Vec<UrgentSlotCopy>),
}

const MAX_URGENT_BATCH: usize = 64;
const URGENT_BATCH_IMMEDIATE: usize = 16;
const URGENT_COALESCE_WINDOW: std::time::Duration = std::time::Duration::from_millis(1);

struct UrgentItem<I, J> {
    init: I,
    job: J,
    slot: Option<(u64, [u32; 8])>,
}

struct UrgentQueueState<I, J> {
    pending: std::collections::VecDeque<UrgentItem<I, J>>,
    popped_batch: u64,
    submitted_batch: u64,
    #[cfg(test)]
    parked: usize,
}

struct UrgentQueue<I, J> {
    state: Mutex<UrgentQueueState<I, J>>,
    work_cv: Condvar,
    done_cv: Condvar,
    submitted_fast: AtomicU64,
    #[cfg(test)]
    parked_cv: Condvar,
}

impl<I, J> UrgentQueue<I, J> {
    const fn new() -> Self {
        Self {
            state: Mutex::new(UrgentQueueState {
                pending: std::collections::VecDeque::new(),
                popped_batch: 0,
                submitted_batch: 0,
                #[cfg(test)]
                parked: 0,
            }),
            work_cv: Condvar::new(),
            done_cv: Condvar::new(),
            submitted_fast: AtomicU64::new(0),
            #[cfg(test)]
            parked_cv: Condvar::new(),
        }
    }

    #[cfg(test)]
    fn parking(&self, s: &mut UrgentQueueState<I, J>) {
        s.parked += 1;
        self.parked_cv.notify_all();
    }

    #[cfg(test)]
    fn unparked(&self, s: &mut UrgentQueueState<I, J>) {
        s.parked -= 1;
    }

    #[cfg(test)]
    fn await_parked(&self, at_least: usize) {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (_s, waited) = self
            .parked_cv
            .wait_timeout_while(s, std::time::Duration::from_secs(10), |s| s.parked < at_least)
            .unwrap_or_else(|e| e.into_inner());
        assert!(!waited.timed_out(), "{at_least} threads never parked on the urgent queue");
    }

    fn push(&self, item: UrgentItem<I, J>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.pending.push_back(item);
        let len = s.pending.len();
        drop(s);
        if len == 1 || len == URGENT_BATCH_IMMEDIATE {
            self.work_cv.notify_one();
        }
    }

    fn steal(&self) -> (Vec<UrgentItem<I, J>>, u64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let stolen = if s.pending.is_empty() {
            Vec::new()
        } else {
            s.pending.drain(..).collect()
        };
        (stolen, s.popped_batch)
    }

    fn has_in_flight(&self, target_batch: u64) -> bool {
        target_batch != 0 && self.submitted_fast.load(Ordering::Acquire) < target_batch
    }

    fn wait_batch_submitted(&self, target_batch: u64) {
        if target_batch == 0 || self.submitted_fast.load(Ordering::Acquire) >= target_batch {
            return;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while s.submitted_batch < target_batch {
            #[cfg(test)]
            self.parking(&mut s);
            s = self.done_cv.wait(s).unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            self.unparked(&mut s);
        }
        drop(s);
    }

    fn sync_before_submit(&self, popped_batch_at_steal: u64, had_commits: bool) {
        if !had_commits {
            self.wait_batch_submitted(popped_batch_at_steal);
            return;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for item in &mut s.pending {
            item.slot = None;
        }
        let wait_batch = popped_batch_at_steal.max(s.popped_batch);
        if s.submitted_batch >= wait_batch {
            return;
        }
        while s.submitted_batch < wait_batch {
            #[cfg(test)]
            self.parking(&mut s);
            s = self.done_cv.wait(s).unwrap_or_else(|e| e.into_inner());
            #[cfg(test)]
            self.unparked(&mut s);
        }
        drop(s);
    }

    fn pop_batch(
        &self,
        max_batch: usize,
        min_immediate: usize,
        coalesce_window: std::time::Duration,
    ) -> (Vec<UrgentItem<I, J>>, u64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            while s.pending.is_empty() {
                s = self.work_cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            if !coalesce_window.is_zero() && s.pending.len() < min_immediate {
                let deadline = std::time::Instant::now() + coalesce_window;
                while !s.pending.is_empty() && s.pending.len() < min_immediate {
                    let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                        break;
                    };
                    #[cfg(test)]
                    self.parking(&mut s);
                    let (guard, res) = self.work_cv.wait_timeout(s, rem).unwrap_or_else(|e| e.into_inner());
                    s = guard;
                    #[cfg(test)]
                    self.unparked(&mut s);
                    if res.timed_out() {
                        break;
                    }
                }
                if s.pending.is_empty() {
                    continue;
                }
            }
            let take = s.pending.len().min(max_batch.max(1));
            let batch: Vec<_> = s.pending.drain(..take).collect();
            s.popped_batch += 1;
            let batch_id = s.popped_batch;
            return (batch, batch_id);
        }
    }

    fn finish_batch(&self, batch_id: u64) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if batch_id > s.submitted_batch {
            s.submitted_batch = batch_id;
            self.submitted_fast.store(batch_id, Ordering::Release);
        }
        self.done_cv.notify_all();
    }
}

static URGENT_QUEUE: UrgentQueue<ImageInit, RetileJob> = UrgentQueue::new();
static URGENT_WORKER: OnceLock<()> = OnceLock::new();

fn clear_urgent_init_pending_items(items: &[UrgentItem<ImageInit, RetileJob>]) {
    for item in items {
        item.init.image.set_urgent_init_pending(false);
    }
}

static URGENT_LAST: AtomicU64 = AtomicU64::new(0);
static URGENT_RETRY: Mutex<Vec<RetileJob>> = Mutex::new(Vec::new());
static URGENT_RETRY_ANY: AtomicBool = AtomicBool::new(false);
static URGENT_SENT: AtomicU64 = AtomicU64::new(0);
static URGENT_COPIES: AtomicU64 = AtomicU64::new(0);
static URGENT_FALLBACKS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn urgent_stats() -> (u64, u64, u64) {
    (
        URGENT_SENT.load(Ordering::Relaxed),
        URGENT_COPIES.load(Ordering::Relaxed),
        URGENT_FALLBACKS.load(Ordering::Relaxed),
    )
}

fn note_urgent(counter: &AtomicU64, what: &'static str) {
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let (sent, copies, fallbacks) = urgent_stats();
        tracing::info!(what, sent, copies, fallbacks, "urgent lane: retiles sent on the kept compute queue");
    }
}

fn urgent_pending(clocks: &Clocks, vk: &backend::VkBackend) -> Option<(VkSemaphore, u64)> {
    let point = URGENT_LAST.load(Ordering::Acquire);
    if point == 0 {
        return None;
    }
    let lane = clocks.lanes.get(vk.kept_lane()?)?;
    (lane.through(vk, point) < point).then_some((lane.sem, point))
}

fn take_notices() -> (Vec<RetileJob>, bool) {
    let (mut jobs, deferred_urgent) = crate::d3d12x::textures::take_pending();
    if URGENT_RETRY_ANY.swap(false, Ordering::AcqRel) {
        jobs.append(&mut URGENT_RETRY.lock().unwrap_or_else(|e| e.into_inner()));
    }
    (jobs, deferred_urgent)
}

fn requeue_urgent_batch(inits: Vec<ImageInit>, jobs: Vec<RetileJob>) {
    let count = jobs.len();
    for init in inits {
        let image = Arc::clone(&init.image);
        init_image(init);
        image.set_urgent_init_pending(false);
    }
    if !jobs.is_empty() {
        URGENT_RETRY.lock().unwrap_or_else(|e| e.into_inner()).extend(jobs);
        URGENT_RETRY_ANY.store(true, Ordering::Release);
    }
    for _ in 0..count.max(1) {
        note_urgent(&URGENT_FALLBACKS, "fallback");
    }
}

fn urgent_target() -> Option<(&'static Clocks, &'static backend::VkBackend, usize)> {
    let vk = backend::get()?;
    let clocks = clocks()?;
    let lane = vk.urgent_lane()?;
    (lane < clocks.lanes.len()).then_some((clocks, vk, lane))
}

pub(crate) fn has_urgent_lane() -> bool {
    urgent_target().is_some()
}

pub(crate) fn record_slot_copies(cmd: VkCommandBuffer, copies: &[UrgentSlotCopy]) {
    let Some(vk) = backend::get() else {
        return;
    };
    if copies.is_empty() {
        return;
    }
    for c in copies {
        let region = backend::VkBufferCopy { src_offset: c.src_off, dst_offset: c.dst_off, size: c.bytes };
        unsafe { (vk.fns.cmd_copy_buffer)(cmd, c.src_buf, c.dst_buf, 1, &region) };
    }
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: backend::VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
        src_access_mask: backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
        dst_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dst_access_mask: backend::VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_MEMORY_READ_BIT,
    };
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: &mem,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

fn ensure_spare_urgent(vk: &backend::VkBackend, up: &mut UrgentPoolState, lane: usize, done: u64) -> bool {
    if up.spare.iter().any(|&(_, at)| at <= done) {
        return true;
    }
    if up.pool == VK_NULL_HANDLE {
        up.pool = vk.create_family_pool(vk.lane_family(lane)).unwrap_or(VK_NULL_HANDLE);
    }
    if up.pool == VK_NULL_HANDLE {
        return false;
    }
    match vk.allocate_command_buffer(up.pool, false) {
        Some(cmd) => {
            up.spare.push((cmd, 0));
            true
        }
        None => false,
    }
}

struct FinishBatchGuard(Option<u64>);

impl FinishBatchGuard {
    fn finish(&mut self) {
        if let Some(batch_id) = self.0.take() {
            URGENT_QUEUE.finish_batch(batch_id);
        }
    }
}

impl Drop for FinishBatchGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

fn submit_urgent_batch(
    clocks: &Clocks,
    vk: &backend::VkBackend,
    lane: usize,
    batch: Vec<UrgentItem<ImageInit, RetileJob>>,
    batch_id: u64,
) {
    let mut finish = FinishBatchGuard(Some(batch_id));
    let mut inits = Vec::with_capacity(batch.len());
    let mut jobs = Vec::with_capacity(batch.len());
    let mut slots = Vec::new();
    for item in batch {
        inits.push(item.init);
        jobs.push(item.job);
        if let Some(slot) = item.slot {
            slots.push(slot);
        }
    }
    crate::d3d12x::textures::sort_retile_jobs(&mut jobs);

    let mut up = clocks.urgent_pool.lock().unwrap_or_else(|e| e.into_inner());
    let sem = clocks.lanes[lane].sem;
    let done = clocks.lanes[lane].through(vk, LAST[lane].load(Ordering::Acquire));
    if !ensure_spare_urgent(vk, &mut up, lane, done) {
        drop(up);
        if !slots.is_empty() {
            let mut order = crate::d3d12x::bindless_split::lock_commit_order();
            for &(handle, _) in &slots {
                order.urgent_failed(handle);
            }
        }
        requeue_urgent_batch(inits, jobs);
        return;
    }

    let mut copies = Vec::with_capacity(slots.len());
    let mut leases = Vec::with_capacity(slots.len());
    let mut staged_handles = Vec::with_capacity(slots.len());
    if !slots.is_empty() {
        let mut order = crate::d3d12x::bindless_split::lock_commit_order();
        for (handle, words) in slots {
            match order.stage_single_slot(handle, words) {
                Some(staged) => {
                    copies.push(staged.copy);
                    leases.push(staged.lease);
                    staged_handles.push(handle);
                }
                None => order.urgent_failed(handle),
            }
        }
        drop(order);
    }

    let Some(rec) = record_urgent_cmd(vk, &mut up, lane, done, inits, jobs, copies) else {
        drop(up);
        if !staged_handles.is_empty() {
            let mut order = crate::d3d12x::bindless_split::lock_commit_order();
            for handle in staged_handles {
                order.urgent_failed(handle);
            }
        }
        note_urgent(&URGENT_FALLBACKS, "fallback");
        return;
    };

    let sent = match hold_lane_and_feed(vk, &clocks.lanes[lane]) {
        Ok((mut lane_last, card_waits)) => {
            let value = *lane_last + 1;
            let _named = super::sends::naming(super::sends::Kind::Urgent);
            let sent = vk.queue_submit2_with_card(lane, &[rec.cmd], &[], &[(sem, value)], &card_waits);
            if sent.is_ok() {
                *lane_last = value;
                LAST[lane].store(value, Ordering::Release);
                URGENT_LAST.store(value, Ordering::Release);
                up.spare.push((rec.cmd, value));
            } else {
                up.spare.push((rec.cmd, 0));
            }
            clear_urgent_init_pending(&rec.inits);
            drop(lane_last);
            sent
        }
        Err(res) => {
            up.spare.push((rec.cmd, 0));
            clear_urgent_init_pending(&rec.inits);
            Err(res)
        }
    };
    drop(up);

    finish.finish();

    match sent {
        Ok(()) => {
            note_urgent(&URGENT_SENT, "sent");
            if !leases.is_empty() {
                retire_submitted(leases);
            }
        }
        Err(res) => {
            tracing::error!(res, lane, "vkQueueSubmit2 failed for an urgent retile batch");
            if !staged_handles.is_empty() {
                let mut order = crate::d3d12x::bindless_split::lock_commit_order();
                for handle in staged_handles {
                    order.urgent_failed(handle);
                }
            }
            note_urgent(&URGENT_FALLBACKS, "fallback");
        }
    }
    retire_submitted((rec.inits, rec.used, rec.zeros, rec.compacts, rec.commits, rec.vram));
}

fn urgent_worker_loop() {
    loop {
        let (batch, batch_id) =
            URGENT_QUEUE.pop_batch(MAX_URGENT_BATCH, URGENT_BATCH_IMMEDIATE, URGENT_COALESCE_WINDOW);
        let _lent = crate::vk::framegen::lending();
        let Some((clocks, vk, lane)) = urgent_target() else {
            let mut inits = Vec::with_capacity(batch.len());
            let mut jobs = Vec::with_capacity(batch.len());
            for item in batch {
                inits.push(item.init);
                jobs.push(item.job);
            }
            requeue_urgent_batch(inits, jobs);
            URGENT_QUEUE.finish_batch(batch_id);
            continue;
        };
        submit_urgent_batch(clocks, vk, lane, batch, batch_id);
    }
}

fn ensure_urgent_worker() {
    URGENT_WORKER.get_or_init(|| {
        let _ = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Present, "urgent-retile", 0, urgent_worker_loop);
    });
}

pub(crate) fn enqueue_urgent(init: ImageInit, job: RetileJob, slot: Option<(u64, [u32; 8])>) {
    ensure_urgent_worker();
    URGENT_QUEUE.push(UrgentItem { init, job, slot });
}

pub(crate) fn submit_tracked_signal(
    lane: usize,
    waits: &[(VkSemaphore, u64)],
    signal: (VkSemaphore, u64),
) -> Result<Option<(VkSemaphore, u64)>, VkResult> {
    submit_inner(lane, &[], waits, &[signal], true, Vec::new(), false, None, false, None, None)
}

pub(crate) fn submit(
    lane: usize,
    cmds: &[VkCommandBuffer],
    waits: &[(VkSemaphore, u64)],
    signals: &[(VkSemaphore, u64)],
) -> Result<Option<(VkSemaphore, u64)>, VkResult> {
    submit_inner(lane, cmds, waits, signals, false, Vec::new(), false, None, false, None, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn submit_retaining_fences(
    lane: usize,
    cmds: &[VkCommandBuffer],
    waits: &[(VkSemaphore, u64)],
    fences: Vec<super::fence::FenceRef>,
    staged: Option<Arc<super::list::a8_copy::Copy>>,
    signal: Option<(VkSemaphore, u64)>,
    mark: Option<crate::frame::PresentMark>,
    feed: QueuedFeed,
) -> Result<Option<(VkSemaphore, u64)>, VkResult> {
    let ordered = !fences.is_empty() || signal.is_some();
    submit_inner(lane, cmds, waits, signal.as_slice(), ordered, fences, false, staged, true, mark, Some(feed))
}

pub(crate) fn submit_present(
    lane: usize,
    waits: &[(VkSemaphore, u64)],
    fences: Vec<super::fence::FenceRef>,
    feed: QueuedFeed,
) -> Result<Option<(VkSemaphore, u64)>, VkResult> {
    submit_inner(lane, &[], waits, &[], !fences.is_empty(), fences, true, None, false, None, Some(feed))
}

#[allow(clippy::too_many_arguments)]
fn submit_inner(
    lane: usize,
    cmds: &[VkCommandBuffer],
    waits: &[(VkSemaphore, u64)],
    signals: &[(VkSemaphore, u64)],
    ordered_completion: bool,
    wait_fences: Vec<super::fence::FenceRef>,
    present: bool,
    staged: Option<Arc<super::list::a8_copy::Copy>>,
    title: bool,
    mark: Option<crate::frame::PresentMark>,
    feed: Option<QueuedFeed>,
) -> Result<Option<(VkSemaphore, u64)>, VkResult> {
    let Some(vk) = backend::get() else {
        return Ok(None);
    };
    let _named = super::sends::naming(if present {
        super::sends::Kind::Present
    } else if cmds.is_empty() && staged.is_none() && !signals.is_empty() {
        super::sends::Kind::Signal
    } else {
        super::sends::Kind::Title
    });
    let Some(clocks) = clocks() else {
        if staged.is_some() {
            tracing::error!("cannot submit an A8 copy without a completion clock");
            return Err(-3);
        }
        crate::host_rt::submitting(lane, cmds, 0);
        if title && !cmds.is_empty()
            && let Some(mark) = mark
        {
            crate::frame::record_title_submission(mark, lane == GRAPHICS, None);
        }
        vk.queue_submit2(lane, cmds, waits, signals)?;
        super::readback::discard_cmds(cmds);
        super::fence::track_submitted_fences(wait_fences, None);
        return Ok(None);
    };
    let lane = lane.min(clocks.lanes.len() - 1);
    let prefixed;
    let transient = staged.as_ref().map(|copy| copy.record(lane)).transpose()?;
    let submission_cmds = if let Some(work) = &transient {
        prefixed = std::iter::once(work.cmd).chain(cmds.iter().copied()).collect::<Vec<_>>();
        &prefixed[..]
    } else {
        cmds
    };
    let lane_sem = clocks.lanes[lane].sem;
    let needs_prologue = submission_reads_title(submission_cmds, present);

    let mut inline_prologue: Option<Inline<RecordedPrologue, PrologueGuard>> = None;
    let mut standalone_streamed = None;

    if needs_prologue {
        crate::d3d12x::textures::prepare_pending_unlocked();
        crate::d3d12x::bindless_split::sync_table_writes();

        let mut p = clocks.lock_prologue();
        crate::d3d12x::bindless_split::sync_table_writes();
        let (stolen, wait_urgent_batch) = URGENT_QUEUE.steal();
        clear_urgent_init_pending_items(&stolen);
        let (zeros, mut inits, (mut pending, deferred_urgent)) = take_work(take_zeros, take_inits, take_notices);
        let compacts = crate::d3d12x::textures::take_compactions();
        if deferred_urgent && URGENT_QUEUE.has_in_flight(wait_urgent_batch) {
            URGENT_QUEUE.wait_batch_submitted(wait_urgent_batch);
            let (more, _) = take_notices();
            pending.extend(more);
        }
        if !stolen.is_empty() {
            inits.reserve(stolen.len());
            pending.reserve(stolen.len());
            for item in stolen {
                inits.push(item.init);
                pending.push(item.job);
            }
            crate::d3d12x::textures::sort_retile_jobs(&mut pending);
        }
        let has_work = prologue_has_work(
            !inits.is_empty(),
            !pending.is_empty(),
            !zeros.is_empty(),
            !compacts.is_empty(),
            crate::d3d12x::bindless_split::any_dirty,
        ) || crate::d3d12x::streamed::queued()
            || crate::pager_vram::staged();
        if !has_work {
            drop(p);
            URGENT_QUEUE.wait_batch_submitted(wait_urgent_batch);
        } else {
            let done = completed_lanes(clocks);
            let must_graphics = zeros.iter().any(|z| needs_graphics(z));
            let lane_idle = done[lane] >= LAST[lane].load(Ordering::Acquire);
            let can_inline = !vk.lane_is_dma(lane)
                && ((must_graphics && lane == GRAPHICS) || (!must_graphics && lane_idle));
            if can_inline {
                if let Some(rec) = record_prologue_cmd(vk, &mut p, lane, done[lane], inits, zeros, pending, compacts, Tail::Prologue) {
                    URGENT_QUEUE.sync_before_submit(wait_urgent_batch, rec.commits.is_some());
                    inline_prologue = Some(Inline { rec, p });
                } else {
                    drop(p);
                    URGENT_QUEUE.wait_batch_submitted(wait_urgent_batch);
                }
            } else {
                let target_lane = if must_graphics { GRAPHICS } else { work_lane(clocks, &done, lane) };
                if let Some(rec) = record_prologue_cmd(vk, &mut p, target_lane, done[target_lane], inits, zeros, pending, compacts, Tail::Prologue) {
                    URGENT_QUEUE.sync_before_submit(wait_urgent_batch, rec.commits.is_some());
                    let streamed = submit_standalone_prologue(clocks, vk, &mut p, target_lane, rec, None)?;
                    standalone_streamed = Some(streamed);
                } else {
                    drop(p);
                    URGENT_QUEUE.wait_batch_submitted(wait_urgent_batch);
                }
            }
        }
    }
    if let Some(streamed) = standalone_streamed {
        streamed_submitted(streamed);
    }

    let feed = feed.map(|batch| batch.for_submission(inline_prologue.is_some()));
    let (mut lane_last, card_waits) = match hold_title_lane(vk, &clocks.lanes[lane], needs_prologue, feed) {
        Ok(ready) => ready,
        Err(res) => {
            if let Some(Inline { mut p, mut rec }) = inline_prologue {
                p.spare.push((lane, rec.cmd, 0));
                drop(rec.streamed.take());
                drop(p);
                clear_urgent_init_pending(&rec.inits);
                retire_submitted((rec.inits, rec.used, rec.zeros, rec.compacts, rec.commits, rec.vram));
            }
            return Err(res);
        }
    };

    let mut all_waits = SmallVec::<[(VkSemaphore, u64); 4]>::from_slice(waits);
    let mirrored = crate::d3d12x::bindless_split::mirrored();
    let mut prologue_wait = 0;
    if (needs_prologue || mirrored) && inline_prologue.is_none() {
        let point = PROLOGUE_LAST.load(Ordering::Acquire);
        if point > clocks.lanes[lane].waited_prologue.load(Ordering::Relaxed)
            && prologue_pending(vk, clocks.prologue_sem, point)
        {
            all_waits.push((clocks.prologue_sem, point));
            prologue_wait = point;
        }
    }
    if needs_prologue || mirrored {
        all_waits.extend(urgent_pending(clocks, vk));
    }
    let value = *lane_last + 1;
    let mut all_signals = SmallVec::<[(VkSemaphore, u64); 2]>::from_slice(signals);
    all_signals.push((lane_sem, value));

    let clock_held = if !cmds.is_empty() && !CLOCK_IN_FLIGHT.is_empty() {
        let (clock_waits, held) = CLOCK_IN_FLIGHT.begin(cmds, lane);
        for (other, &pt) in clock_waits.iter().enumerate() {
            if pt != 0
                && let Some(clock) = clocks.lanes.get(other)
            {
                all_waits.push((clock.sem, pt));
            }
        }
        held
    } else {
        Vec::new()
    };

    let sent_res;
    let mut inline_retire = None;
    let mut inline_streamed = None;
    let submitting = begin_submit(cmds, lane, value);

    if let Some(Inline { mut p, mut rec }) = inline_prologue {
        let prev = p.last;
        let point = prev + 1;
        let mut p_waits = SmallVec::<[(VkSemaphore, u64); 2]>::new();
        if prologue_pending(vk, clocks.prologue_sem, prev) {
            p_waits.push((clocks.prologue_sem, prev));
        }
        p_waits.extend(urgent_pending(clocks, vk));
        let p_signals = [(clocks.prologue_sem, point)];
        crate::host_rt::submitting(lane, cmds, value);
        sent_res = vk.queue_submit2_with_prologue(
            lane,
            std::slice::from_ref(&rec.cmd),
            &p_waits,
            &p_signals,
            submission_cmds,
            &all_waits,
            &all_signals,
            ordered_completion,
            &card_waits,
            title,
            mark,
        );
        if sent_res.is_ok() {
            *lane_last = value;
            LAST[lane].store(value, Ordering::Release);
            p.last = point;
            PROLOGUE_LAST.store(point, Ordering::Release);
            p.spare.push((lane, rec.cmd, value));
            for c in &mut rec.compacts {
                c.mark_submitted();
            }
            inline_streamed = Some(Streamed { recorded: rec.streamed.take(), lane, value });
        }
        drop(rec.streamed.take());
        drop(lane_last);
        drop(p);
        clear_urgent_init_pending(&rec.inits);
        inline_retire = Some((rec.inits, rec.used, rec.zeros, rec.compacts, rec.commits, rec.vram));
    } else {
        crate::host_rt::submitting(lane, cmds, value);
        sent_res = vk.queue_submit_title_batch(
            lane, submission_cmds, &all_waits, &all_signals, &card_waits, ordered_completion, title,
            mark,
        );
        if sent_res.is_ok() {
            *lane_last = value;
            LAST[lane].store(value, Ordering::Release);
            if prologue_wait != 0 && !submission_cmds.is_empty() {
                clocks.lanes[lane].waited_prologue.store(prologue_wait, Ordering::Relaxed);
            }
        }
        drop(lane_last);
    }

    CLOCK_IN_FLIGHT.finish(&clock_held, lane, value, sent_res.is_ok());
    if let Some(retire) = inline_retire {
        retire_submitted(retire);
    }
    if let Some(streamed) = inline_streamed {
        streamed_submitted(streamed);
    }
    if sent_res.is_err() {
        finish_submit(&submitting, lane, value, false);
    }
    sent_res?;
    if let Some(work) = transient {
        let mut points = [0; LANES];
        points[lane] = value;
        push_retired(Retired {
            points,
            _thing: Box::new(work),
        });
    }
    let sent = (lane_sem, value);
    crate::vk::dlssg::submitted(cmds, sent);
    let second = {
        let mut points = SENT.lock().unwrap_or_else(|e| e.into_inner());
        record_points(&mut points, cmds, lane, value)
    };
    for (cmd, before) in second.into_iter().take_while(|_| !two_lanes_told()) {
        let reached = |l: usize| {
            clocks
                .lanes
                .get(l)
                .map_or(u64::MAX, |c| vk.semaphore_value(c.sem))
        };
        two_lanes(cmd, (lane, value), &before, || unfinished_elsewhere(&before, lane, reached));
    }
    let mut retiles = Vec::new();
    complete_submitted_cmds(cmds, &submitting, lane, sent, || {
        if super::readback::values_in_flight() {
            wake_reaper();
        }
        let then: Vec<Then> = if THEN_LEN.load(Ordering::Acquire) == 0 {
            Vec::new()
        } else {
            let mut then = THEN.lock().unwrap_or_else(|e| e.into_inner());
            if then.is_empty() {
                Vec::new()
            } else {
                let taken = cmds.iter().filter_map(|c| then.remove(c)).flatten().collect();
                THEN_LEN.store(then.len(), Ordering::Release);
                taken
            }
        };
        if !then.is_empty() {
            retire_submitted(Done(then));
        }
        if vk.lane_is_dma(lane) {
            retiles = retiles_after(cmds);
        }
    });
    let result = if !retiles.is_empty() {
        flush_after_dma(clocks, vk, lane, retiles, sent).map(|()| Some(sent))
    } else {
        Ok(Some(sent))
    };
    super::fence::track_submitted_fences(wait_fences, Some(sent));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inline_prologue_unwound_lets_its_recording_go_before_the_lock() {
        struct Says(&'static str, Arc<Mutex<Vec<&'static str>>>);
        impl Drop for Says {
            fn drop(&mut self) {
                self.1.lock().unwrap().push(self.0);
            }
        }
        let said = Arc::new(Mutex::new(Vec::new()));
        let inline = Some(Inline {
            p: Says("clocks.prologue let go", said.clone()),
            rec: Says("recording let go", said.clone()),
        });
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _held = inline;
            panic!("between the recording and the submission");
        }));
        assert!(unwound.is_err());
        assert_eq!(
            *said.lock().unwrap(),
            ["recording let go", "clocks.prologue let go"]
        );
    }

    #[test]
    fn a_list_before_a_prologue_is_pending_until_its_lane_completes_that_point() {
        let mut before = [0u64; LANES];
        assert!(!pending_before(&before, &[0; LANES]), "nothing sent before it");
        before[1] = 7;
        let mut done = [u64::MAX; LANES];
        done[1] = 6;
        assert!(pending_before(&before, &done));
        done[1] = 7;
        assert!(!pending_before(&before, &done));
    }

    #[test]
    fn passed_points_tracks_mid_submit_lists_instead_of_returning_queued() {
        let cmd: VkCommandBuffer = 0xD62B_1001;
        let lane = 0usize;
        let value = 42u64;

        deferred(&[cmd]);
        assert_eq!(passed_points(&[cmd]), Err(()), "queued list reports Queued before vkQueueSubmit2");

        let moved = begin_submit(&[cmd], lane, value);
        assert_eq!(moved, vec![cmd]);
        let pts = passed_points(&[cmd]).expect("mid-submit list must not report Queued");
        assert_eq!(pts[lane], value);

        finish_submit(&moved, lane, value, false);
        assert_eq!(passed_points(&[cmd]), Err(()), "failed submit restores Queued");

        let moved = begin_submit(&[cmd], lane, value);
        {
            let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
            record_points(&mut sent, &[cmd], lane, value);
        }
        finish_submit(&moved, lane, value, true);
        let pts = passed_points(&[cmd]).expect("submitted list reports its lane point");
        assert_eq!(pts[lane], value);

        discarded(&[cmd]);
    }

    #[test]
    fn completion_keeps_an_earlier_submission_on_another_lane() {
        let cmd = 1;
        let mut points = SubmissionPoints::new();
        record_points(&mut points, &[cmd], 0, 9);
        record_points(&mut points, &[cmd], 1, 5);
        let last = submitted_points(&points, &[cmd]);
        assert_eq!(last[..2], [9, 5]);
        assert!(last[0] > 8 && last[1] <= 5, "only the second lane has completed");
        assert!(last[0] <= 9 && last[1] <= 5, "both lanes have completed");
    }

    #[test]
    fn a_second_lane_is_told_with_the_points_held_on_the_first_and_whether_they_were_reached() {
        let cmd = 1;
        let mut points = SubmissionPoints::new();
        assert!(
            record_points(&mut points, &[cmd], 0, 9).is_empty(),
            "a first lane"
        );
        assert!(
            record_points(&mut points, &[cmd], 0, 10).is_empty(),
            "the same lane again"
        );
        let second = record_points(&mut points, &[cmd, 2], 1, 5);
        assert_eq!(
            second.len(),
            1,
            "only the buffer that held a point on another lane"
        );
        let (told, before) = second[0];
        assert_eq!(told, cmd);
        assert_eq!(before[..2], [10, 0]);
        assert!(
            record_points(&mut points, &[cmd], 0, 11).is_empty(),
            "back on a lane it holds a point on"
        );
        assert_eq!(
            unfinished_elsewhere(&before, 1, |_| 9),
            [(0, 10, 9)],
            "lane 0 had reached 9 of 10"
        );
        assert!(unfinished_elsewhere(&before, 1, |_| 10).is_empty());
    }

    #[test]
    fn completion_combines_latest_points_for_the_selected_buffers() {
        let mut points = SubmissionPoints::new();
        record_points(&mut points, &[1, 2], 0, 8);
        record_points(&mut points, &[1], 0, 9);
        record_points(&mut points, &[2], 0, 10);
        record_points(&mut points, &[3], 1, 12);
        assert_eq!(submitted_points(&points, &[1, 2, 4])[..2], [10, 0]);
    }

    #[test]
    fn prologue_wait_needed_skips_completed_points_and_caches_progress() {
        let cached = AtomicU64::new(0);
        let reads = std::cell::Cell::new(0u32);
        let read = |val: u64| {
            reads.set(reads.get() + 1);
            val
        };
        assert!(!prologue_wait_needed(0, &cached, || panic!("zero never reads")));
        assert!(prologue_wait_needed(5, &cached, || read(3)));
        assert_eq!((cached.load(Ordering::Acquire), reads.get()), (3, 1));
        assert!(!prologue_wait_needed(3, &cached, || panic!("cached point must not read")));
        assert!(!prologue_wait_needed(5, &cached, || read(5)));
        assert_eq!((cached.load(Ordering::Acquire), reads.get()), (5, 2));
        assert!(!prologue_wait_needed(5, &cached, || panic!("cached 5 must not read")));
    }

    fn take_by_stand_ins(
        inits: &std::cell::RefCell<Vec<u32>>,
        notices: &std::cell::RefCell<Vec<u32>>,
        made: Option<u32>,
    ) -> (Vec<u32>, Vec<u32>) {
        let made = std::cell::Cell::new(made);
        let create = || {
            if let Some(id) = made.take() {
                inits.borrow_mut().push(id);
                notices.borrow_mut().push(id);
            }
        };
        let take_then_create = |queue: &std::cell::RefCell<Vec<u32>>| {
            let taken = std::mem::take(&mut *queue.borrow_mut());
            create();
            taken
        };
        let (zeros, taken_inits, taken_notices) = take_work(
            Vec::<u32>::new,
            || take_then_create(inits),
            || take_then_create(notices),
        );
        assert!(zeros.is_empty());
        (taken_inits, taken_notices)
    }

    fn take_zeros_by_stand_ins(
        inits: &std::cell::RefCell<Vec<u32>>,
        zeros: &std::cell::RefCell<Vec<u32>>,
        made: Option<u32>,
    ) -> (Vec<u32>, Vec<u32>) {
        let made = std::cell::Cell::new(made);
        let create = || {
            if let Some(id) = made.take() {
                inits.borrow_mut().push(id);
                zeros.borrow_mut().push(id);
            }
        };
        let take_then_create = |queue: &std::cell::RefCell<Vec<u32>>| {
            let taken = std::mem::take(&mut *queue.borrow_mut());
            create();
            taken
        };
        let (taken_zeros, taken_inits, notices) = take_work(
            || take_then_create(zeros),
            || take_then_create(inits),
            Vec::<u32>::new,
        );
        assert!(notices.is_empty());
        (taken_inits, taken_zeros)
    }

    fn notices_before_their_inits(flushes: &[(Vec<u32>, Vec<u32>)]) -> Vec<u32> {
        let mut inited = std::collections::HashSet::new();
        let mut early = Vec::new();
        for (inits, notices) in flushes {
            inited.extend(inits.iter().copied());
            early.extend(notices.iter().copied().filter(|id| !inited.contains(id)));
        }
        early
    }

    #[test]
    fn take_work_a_notice_comes_with_its_images_init_or_after_it() {
        assert_eq!(
            notices_before_their_inits(&[(vec![], vec![7]), (vec![7], vec![])]),
            [7]
        );
        let (inits, notices) = (
            std::cell::RefCell::new(vec![3]),
            std::cell::RefCell::new(vec![3]),
        );
        let flushes = [
            take_by_stand_ins(&inits, &notices, Some(7)),
            take_by_stand_ins(&inits, &notices, None),
        ];
        let taken_inits: Vec<u32> = flushes.iter().flat_map(|f| f.0.iter().copied()).collect();
        let taken_notices: Vec<u32> = flushes.iter().flat_map(|f| f.1.iter().copied()).collect();
        assert_eq!(
            (taken_inits, taken_notices),
            (vec![3, 7], vec![3, 7]),
            "every init and notice taken once"
        );
        let early = notices_before_their_inits(&flushes);
        assert!(
            early.is_empty(),
            "notices taken before their image's init: {early:?}; (inits, notices) by flush: {flushes:?}"
        );
    }

    #[test]
    fn take_work_an_init_with_no_notice_comes_back_not_dropped() {
        let (inits, notices) = (
            std::cell::RefCell::new(vec![5]),
            std::cell::RefCell::new(Vec::new()),
        );
        assert_eq!(take_by_stand_ins(&inits, &notices, None), (vec![5], vec![]));
        assert_eq!(take_by_stand_ins(&inits, &notices, None), (vec![], vec![]));
        assert!(inits.borrow().is_empty() && notices.borrow().is_empty());
    }

    #[test]
    fn take_work_a_zero_comes_with_its_images_init_or_after_it() {
        let (inits, zeros) = (
            std::cell::RefCell::new(vec![4]),
            std::cell::RefCell::new(vec![4]),
        );
        let flushes = [
            take_zeros_by_stand_ins(&inits, &zeros, Some(8)),
            take_zeros_by_stand_ins(&inits, &zeros, None),
        ];
        let taken_inits: Vec<u32> = flushes.iter().flat_map(|f| f.0.iter().copied()).collect();
        let taken_zeros: Vec<u32> = flushes.iter().flat_map(|f| f.1.iter().copied()).collect();
        assert_eq!(
            (taken_inits, taken_zeros),
            (vec![4, 8], vec![4, 8]),
            "every init and zero taken once"
        );
        let early = notices_before_their_inits(&flushes);
        assert!(
            early.is_empty(),
            "zeros taken before their image's init: {early:?}; (inits, zeros) by flush: {flushes:?}"
        );
    }

    #[test]
    fn open_snapshot_blocks_recording_and_closed_after_born_only() {
        let mut entries = vec![(30, RECORDING), (10, 50), (40, 200), (20, 100)];
        OpenSnapshot::build(&mut entries);
        let snap = OpenSnapshot { watermark: 40, entries };

        assert!(snap.is_clear(1, 9));
        assert!(!snap.is_clear(49, 10));
        assert!(snap.is_clear(50, 10));
        assert!(snap.is_clear(60, 19));
        assert!(!snap.is_clear(99, 20));
        assert!(snap.is_clear(100, 20));
        assert!(!snap.is_clear(100, 30));
        assert!(!snap.is_clear(1_000_000, 35));
        assert!(!snap.is_clear(u64::MAX, 41));
    }

    #[test]
    fn promote_pending_since_defers_blocked_and_promotes_clear_items() {
        let mut entries = vec![(10, 50), (25, RECORDING)];
        OpenSnapshot::build(&mut entries);
        let snap = OpenSnapshot { watermark: 30, entries };

        let dropped = Arc::new(AtomicUsize::new(0));
        struct DropCount(Arc<AtomicUsize>);
        impl Drop for DropCount {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let mut pending = vec![
            PendingSince { born: 50, max_turn: 15, thing: Box::new(DropCount(Arc::clone(&dropped))) },
            PendingSince { born: 49, max_turn: 15, thing: Box::new(DropCount(Arc::clone(&dropped))) },
            PendingSince { born: 100, max_turn: 25, thing: Box::new(DropCount(Arc::clone(&dropped))) },
            PendingSince { born: 100, max_turn: 31, thing: Box::new(DropCount(Arc::clone(&dropped))) },
        ];
        let mut points = [0u64; LANES];
        points[0] = 77;
        let mut promoted = Vec::new();
        promote_pending_since_with(&mut pending, &snap, points, &mut promoted);
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].points[0], 77);
        assert_eq!(pending.len(), 3);
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        promoted.clear();
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_sweep_promotes_behind_a_submit_in_flight_when_the_thing_was_let_go() {
        let lanes = Arc::new(vec![
            LaneState::new(0, 4),
            LaneState::new(0, 9),
        ]);
        let pending = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::new(AtomicUsize::new(0));
        let mut in_flight = lanes[0].lock.lock().unwrap();
        let freed = Arc::new(AtomicBool::new(false));
        pending.lock().unwrap().push(PendingSince { born: 0, max_turn: 0, thing: Box::new(Held(freed.clone())) });
        count.store(1, Ordering::SeqCst);
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let sweep = {
            let (lanes, pending, count) = (Arc::clone(&lanes), Arc::clone(&pending), Arc::clone(&count));
            std::thread::spawn(move || {
                BEFORE_LANE_LOCKS.with(|tx| *tx.borrow_mut() = Some(reached_tx));
                let snapshot = OpenSnapshot { watermark: 0, entries: Vec::new() };
                let mut promoted = Vec::new();
                promote_clear(&pending, &count, &snapshot, &lanes, &mut promoted);
                promoted
            })
        };
        reached_rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the sweep reached the lane locks");
        assert!(!sweep.is_finished(), "promoted before the submission in flight published its point");
        assert!(pending.try_lock().is_ok(), "the sweep waits for a lane holding the pending list");
        *in_flight = 5;
        drop(in_flight);
        let mut promoted = sweep.join().unwrap();
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].points[0], 5, "promoted behind the point the submission in flight signals");
        assert_eq!(promoted[0].points[1], 9);
        assert_eq!(count.load(Ordering::SeqCst), 0);
        let mut at = [u64::MAX; LANES];
        at[0] = 4;
        let mut dead = Vec::new();
        extract_completed(&mut promoted, &at, &mut dead);
        assert!(dead.is_empty(), "freed before the card passed the submission in flight");
        at[0] = 5;
        extract_completed(&mut promoted, &at, &mut dead);
        dead.clear();
        assert!(freed.load(Ordering::SeqCst) && promoted.is_empty());
    }

    #[test]
    fn a_sweep_with_nothing_to_promote_takes_no_lane_lock() {
        let lanes = vec![LaneState::new(0, 4)];
        let _in_flight = lanes[0].lock.lock().unwrap();
        let pending = Mutex::new(vec![PendingSince { born: 0, max_turn: 1, thing: Box::new(()) }]);
        let count = AtomicUsize::new(1);
        let mut entries = vec![(1, RECORDING)];
        OpenSnapshot::build(&mut entries);
        let snapshot = OpenSnapshot { watermark: 1, entries };
        let mut promoted = Vec::new();
        promote_clear(&pending, &count, &snapshot, &lanes, &mut promoted);
        assert!(promoted.is_empty());
        assert_eq!(pending.lock().unwrap().len(), 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn extract_completed_splits_ready_items_and_keeps_pending_alive() {
        let mut p1 = [0u64; LANES];
        p1[0] = 5;
        let mut p2 = [0u64; LANES];
        p2[0] = 10;
        let mut p3 = [0u64; LANES];
        p3[0] = 5;
        p3[1] = 3;

        let mut retired = vec![
            Retired { points: p1, _thing: Box::new(1u32) },
            Retired { points: p2, _thing: Box::new(2u32) },
            Retired { points: p3, _thing: Box::new(3u32) },
        ];
        let mut done = [0u64; LANES];
        done[0] = 5;
        done[1] = 2;
        let mut dead = Vec::new();
        extract_completed(&mut retired, &done, &mut dead);
        assert_eq!(dead.len(), 1);
        assert_eq!(retired.len(), 2);

        done[1] = 3;
        dead.clear();
        extract_completed(&mut retired, &done, &mut dead);
        assert_eq!(dead.len(), 1);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].points[0], 10);
    }

    struct Held(Arc<AtomicBool>);

    impl Drop for Held {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn take_retired(flag: &Arc<AtomicBool>) -> Vec<Retired> {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let mut ours = Vec::new();
        let mut i = 0;
        while i < retired.len() {
            let carries = retired[i]
                ._thing
                .downcast_ref::<Vec<Kept>>()
                .is_some_and(|kept| {
                    kept.iter().flat_map(|k| &k.things).any(|t| {
                        t.downcast_ref::<Held>()
                            .is_some_and(|h| Arc::ptr_eq(&h.0, flag))
                    })
                });
            if carries {
                ours.push(retired.swap_remove(i));
            } else {
                i += 1;
            }
        }
        RETIRED_COUNT.store(retired.len(), Ordering::SeqCst);
        ours
    }

    fn all_done(ours: &mut Vec<Retired>, done: u64) -> bool {
        let mut at = [u64::MAX; LANES];
        at[0] = done;
        let mut dead = Vec::new();
        extract_completed(ours, &at, &mut dead);
        ours.is_empty()
    }

    #[test]
    fn what_a_list_holds_outlives_its_reset_and_its_queue_and_goes_once_the_card_passes_it() {
        LAST[0].fetch_max(7, Ordering::SeqCst);

        let cmd: VkCommandBuffer = 0xD174_8001;
        let dropped = Arc::new(AtomicBool::new(false));
        let turn = opened(cmd);
        hold(cmd, Held(dropped.clone()));
        closed(cmd);
        deferred(&[cmd]);
        abandoned(cmd, turn);
        assert!(
            !dropped.load(Ordering::SeqCst),
            "a reset while queued dropped what the list holds"
        );
        assert!(
            take_retired(&dropped).is_empty(),
            "a reset while queued retired what the list holds"
        );
        let moved = begin_submit(&[cmd], 0, 7);
        assert_eq!(moved, vec![cmd]);
        finish_submit(&moved, 0, 7, true);
        assert!(
            !dropped.load(Ordering::SeqCst),
            "the submit dropped what the list holds"
        );
        let mut ours = take_retired(&dropped);
        assert_eq!(
            ours.len(),
            1,
            "the submit of a reset list retires what it holds, once"
        );
        let point = ours[0].points[0];
        assert!(
            point >= 7,
            "retired before the lane point it was sent to: {point}"
        );
        assert!(!all_done(&mut ours, point - 1));
        assert!(
            !dropped.load(Ordering::SeqCst),
            "dropped before the card passed its point"
        );
        assert!(all_done(&mut ours, point));
        assert!(
            dropped.load(Ordering::SeqCst),
            "kept after the card passed its point"
        );
        discarded(&[cmd]);

        let cmd: VkCommandBuffer = 0xD174_8002;
        let dropped = Arc::new(AtomicBool::new(false));
        opened(cmd);
        hold(cmd, Held(dropped.clone()));
        closed(cmd);
        deferred(&[cmd]);
        let moved = begin_submit(&[cmd], 0, 7);
        finish_submit(&moved, 0, 7, true);
        assert!(
            take_retired(&dropped).is_empty(),
            "the submit retired what a live list holds"
        );
        discarded(&[cmd]);
        assert!(
            !dropped.load(Ordering::SeqCst),
            "the allocator's reset dropped what the list holds"
        );
        let mut ours = take_retired(&dropped);
        assert_eq!(ours.len(), 1);
        let point = ours[0].points[0];
        assert!(point >= 7);
        assert!(!all_done(&mut ours, point - 1));
        assert!(all_done(&mut ours, point));
        assert!(dropped.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod submission_observer_tests {
    use super::*;

    #[test]
    fn active_lane_points_serializes_past_in_flight_submit_lock() {
        let lanes = Arc::new(vec![
            LaneState::new(0, 4),
            LaneState::new(0, 9),
        ]);
        let mut guard = lanes[0].lock.lock().unwrap();
        let reader_lanes = Arc::clone(&lanes);
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            BEFORE_LANE_LOCKS.with(|tx| *tx.borrow_mut() = Some(reached_tx));
            active_lane_points(&reader_lanes)
        });
        reached_rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the reader reached the lane locks");
        assert!(!reader.is_finished(), "must wait for in-flight submit holding lane lock");
        *guard = 5;
        drop(guard);
        let points = reader.join().unwrap();
        assert_eq!(points[0], 5);
        assert_eq!(points[1], 9);
    }
}

#[cfg(test)]
mod lanes_stopped_tests {
    use super::*;

    fn lanes() -> Vec<LaneState> {
        vec![
            LaneState::new(0x1a0e, 7),
            LaneState::new(0x1a0f, 0),
            LaneState::new(0x1a10, 3),
        ]
    }

    #[test]
    fn every_lane_is_held_and_those_that_submitted_give_their_last_point() {
        let lanes = lanes();
        let mut given = None;
        let result = stopped(Lanes::Clocked(&lanes), &mut |points| {
            assert!(lanes.iter().all(|lane| lane.lock.try_lock().is_err()), "a lane could submit");
            given = Some(points.to_vec());
        });
        assert_eq!(result, Ok(()));
        assert_eq!(given, Some(vec![(0x1a0e, 7), (0x1a10, 3)]));
        assert!(lanes.iter().all(|lane| lane.lock.try_lock().is_ok()), "the lanes submit again");
    }

    #[test]
    fn the_last_points_are_read_with_no_lane_held_even_by_a_thread_that_holds_its_own() {
        let lanes = lanes();
        let _own = lanes[1].hold();
        let published = [7, 0, 3];
        let read = last_points(Lanes::Clocked(&lanes), |lane| {
            let free = |k: usize| lanes[k].lock.try_lock().is_ok();
            assert!(free(0) && free(2), "a lane was held");
            published[lane]
        });
        assert_eq!(read, Ok(vec![(0x1a0e, 7), (0x1a10, 3)]));
    }

    #[test]
    fn ring_full_wait_releases_both_feed_mutex_and_lane_submit_lock_without_duplicating_batches() {
        use crate::vk::feed::{Change, Copies, Feed, Flushed, PAGE, Region, SendResult, Title, View, Watch, Written};
        use crate::vk::provider::CardWaits;
        use std::cell::RefCell;
        use std::rc::Rc;

        const FEED_CLOCK: VkSemaphore = 0xfeed;
        const BASE: u64 = 0x10_0000;

        /// Each send's signal value and regions.
        type Sent = Vec<(u64, Vec<(u64, u64)>)>;

        struct RingLimited {
            in_flight: Rc<RefCell<Option<u64>>>,
            sent: Rc<RefCell<Sent>>,
        }
        impl Copies for RingLimited {
            fn budget(&self) -> usize {
                PAGE as usize
            }
            fn send(
                &mut self,
                _: &[u8],
                regions: &[Region],
                zeros: &[(u64, u64)],
                _: &[(VkSemaphore, u64)],
                signal: u64,
            ) -> Result<SendResult, VkResult> {
                if let Some(oldest) = *self.in_flight.borrow() {
                    return Ok(SendResult::Wait(FEED_CLOCK, oldest));
                }
                *self.in_flight.borrow_mut() = Some(signal);
                let mut sent: Vec<(u64, u64)> =
                    regions.iter().map(|r| (r.at, r.len)).collect();
                sent.extend_from_slice(zeros);
                self.sent.borrow_mut().push((signal, sent));
                Ok(SendResult::Ok)
            }
        }
        struct QuietWatch;
        impl Watch for QuietWatch {
            fn written(&mut self, _: &mut crate::vk::feed::WatchRun) -> Written {
                Written::Pages(Vec::new())
            }
        }
        struct StaticTitle;
        impl Title for StaticTitle {
            fn cpu(&self) -> Vec<View> {
                Vec::new()
            }
            fn card(&self, at: u64, end: u64) -> Vec<View> {
                let lo = at.max(BASE);
                let hi = end.min(BASE + 3 * PAGE);
                if lo >= hi {
                    return Vec::new();
                }
                vec![View {
                    at: lo,
                    end: hi,
                    pool: 1,
                    delta: 0u64.wrapping_sub(BASE),
                }]
            }
            fn read(&self, _: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
                out.fill((offset / PAGE) as u8 + 1);
                Ok(true)
            }
        }

        let lanes = lanes();
        let in_flight = Rc::new(RefCell::new(None));
        let sent = Rc::new(RefCell::new(Vec::new()));
        let feed = Feed::new(
            RingLimited {
                in_flight: in_flight.clone(),
                sent: sent.clone(),
            },
            QuietWatch,
            FEED_CLOCK,
        );
        let pending = RefCell::new(vec![Change::Given(BASE, 3 * PAGE)]);
        let waited = RefCell::new(Vec::new());

        let coverage = Mutex::new(crate::vk::arena::FeedState::default());
        let batch = QueuedFeed { given: Some(2), covered: 3 };
        let (guard, card_waits) = hold_lane_for_feed(
            &lanes[0],
            true,
            Some((batch, &coverage)),
            &|| {
                let changes = || (std::mem::take(&mut *pending.borrow_mut()), None);
                let held = |then: &mut dyn FnMut(&dyn Title)| then(&StaticTitle);
                match feed.flush(&changes, &|| Ok(Vec::new()), &held)? {
                    Flushed::Ready(point) => Ok(CardWaits::Ready(point.into_iter().collect())),
                    Flushed::Wait(sem, val) => Ok(CardWaits::Wait(sem, val)),
                }
            },
            &|| unreachable!("a fed submission takes its waits from the flush"),
            &|sem, val| {
                assert!(
                    lanes[0].lock.try_lock().is_ok(),
                    "lane submit lock must be unlocked during ring-full wait"
                );
                assert!(
                    !feed.is_locked(),
                    "Feed::inner must be unlocked during ring-full wait"
                );
                assert!(coverage.lock().unwrap().begin(Some(1)).is_some(), "a partial copy covered another lane");
                waited.borrow_mut().push((sem, val));
                assert_eq!(*in_flight.borrow(), Some(val));
                *in_flight.borrow_mut() = None;
                Ok(())
            },
        )
        .unwrap();

        assert!(lanes[0].lock.try_lock().is_err(), "lane lock stays held after Ready");
        drop(guard);
        assert!(lanes[0].lock.try_lock().is_ok());
        assert_eq!(card_waits, [(FEED_CLOCK, 3)]);
        assert_eq!(*waited.borrow(), [(FEED_CLOCK, 1), (FEED_CLOCK, 2)]);
        assert_eq!(
            *sent.borrow(),
            [
                (1, vec![(BASE, PAGE)]),
                (2, vec![(BASE + PAGE, PAGE)]),
                (3, vec![(BASE + 2 * PAGE, PAGE)]),
            ]
        );
        assert_eq!(feed.counts().2.copies, 3);

        for (given, inline, expected) in [(1, false, 3), (3, false, 3), (4, false, 4), (2, true, 4)] {
            let next = QueuedFeed { given: Some(given), covered: if inline { 5 } else { 4 } };
            let (_guard, waits) = hold_lane_for_feed(
                &lanes[1],
                true,
                Some((next.for_submission(inline), &coverage)),
                &|| Ok(CardWaits::Ready(vec![(FEED_CLOCK, 4)])),
                &|| feed.wait().into_iter().collect(),
                &|_, _| unreachable!(),
            ).unwrap();
            assert_eq!(waits, [(FEED_CLOCK, expected)], "submission {given}");
        }
        assert!(coverage.lock().unwrap().begin(Some(5)).is_none());
    }

    #[test]
    fn a_submission_flushes_the_feed_only_when_it_can_read_title_memory_and_always_waits_on_standing_binds() {
        use crate::vk::provider::CardWaits;
        use std::cell::Cell;

        let lanes = lanes();
        let cmd: VkCommandBuffer = 0xC0DE;
        let standing = [(0xB1AD, 3), (0xFEED, 6)];
        let fed = [(0xB1AD, 3), (0xFEED, 7)];
        let cases = [
            ("no commands, no present", &[][..], false, 0, &standing[..]),
            ("present", &[][..], true, 1, &fed[..]),
            ("one command", std::slice::from_ref(&cmd), false, 1, &fed[..]),
        ];
        for (name, cmds, present, want_flushes, want_waits) in cases {
            let flushes = Cell::new(0);
            let waited = Cell::new(0);
            let (guard, card_waits) = hold_lane_for_feed(
                &lanes[0],
                submission_reads_title(cmds, present),
                None,
                &|| {
                    flushes.set(flushes.get() + 1);
                    Ok(CardWaits::Ready(fed.to_vec()))
                },
                &|| {
                    assert!(
                        lanes[0].lock.try_lock().is_err(),
                        "standing waits are read outside the lane lock, case {name}"
                    );
                    standing.to_vec()
                },
                &|_, _| {
                    waited.set(waited.get() + 1);
                    Ok(())
                },
            )
            .unwrap();
            assert!(
                lanes[0].lock.try_lock().is_err(),
                "the lane lock is not held, case {name}"
            );
            drop(guard);
            assert!(lanes[0].lock.try_lock().is_ok(), "the lane lock stays held, case {name}");
            assert_eq!(flushes.get(), want_flushes, "feed flushes, case {name}");
            assert_eq!(waited.get(), 0, "unexpected ring-full wait, case {name}");
            assert_eq!(card_waits, want_waits, "the submission's card waits, case {name}");
        }
    }
}

#[cfg(test)]
mod urgent_lane_tests {
    use super::*;
    use crate::vk::context::{URGENT_MIN_COMPUTE_QUEUES, URGENT_QUEUE_INDEX};

    struct Layout {
        lanes: usize,
        compute: usize,
        urgent: Option<usize>,
    }

    impl Layout {
        fn new(compute: usize, transfer: usize) -> Self {
            let urgent = (compute >= URGENT_MIN_COMPUTE_QUEUES).then_some(1 + URGENT_QUEUE_INDEX as usize);
            Self { lanes: 1 + compute + transfer, compute, urgent }
        }

        fn is_dma(&self, lane: usize) -> bool {
            lane > self.compute
        }
    }

    #[test]
    fn title_compute_queues_never_get_the_urgent_lane() {
        for transfer in [0, 2] {
            for compute in [1, 2, 3, 4, 8] {
                let layout = Layout::new(compute, transfer);
                let mut assigned = vec![0u32; layout.lanes];
                for _ in 0..24 {
                    let lane = pick_lane(QueueKind::Compute, &assigned, |l| layout.is_dma(l), layout.urgent);
                    assert!(!layout.is_dma(lane) && lane != GRAPHICS);
                    assigned[lane] += 1;
                }
                if let Some(u) = layout.urgent {
                    assert_eq!(assigned[u], 0, "{compute} compute queues");
                }
                let title: Vec<u32> = (1..=compute).filter(|&l| Some(l) != layout.urgent).map(|l| assigned[l]).collect();
                let expected = if layout.urgent.is_some() { compute - 1 } else { compute };
                assert_eq!(title.len(), expected);
                assert!(title.iter().max().unwrap() - title.iter().min().unwrap() <= 1, "{compute}: {title:?}");
            }
        }
    }

    #[test]
    fn copy_queues_take_dma_lanes_and_without_them_never_the_urgent_lane() {
        let with_dma = Layout::new(4, 2);
        let assigned = vec![0u32; with_dma.lanes];
        assert!(with_dma.is_dma(pick_lane(QueueKind::Transfer, &assigned, |l| with_dma.is_dma(l), with_dma.urgent)));
        let without = Layout::new(4, 0);
        let mut assigned = vec![0u32; without.lanes];
        for _ in 0..12 {
            let lane = pick_lane(QueueKind::Transfer, &assigned, |l| without.is_dma(l), without.urgent);
            assert_ne!(Some(lane), without.urgent);
            assigned[lane] += 1;
        }
        assert_eq!(pick_lane(QueueKind::Graphics, &assigned, |l| without.is_dma(l), without.urgent), GRAPHICS);
    }

    #[test]
    fn the_mover_and_prologues_stay_off_the_urgent_lane() {
        assert_eq!(mover_lane(5, Some(4)), 3);
        assert_eq!(mover_lane(7, Some(4)), 6);
        assert_eq!(mover_lane(5, None), 4);
        assert_eq!(mover_lane(1, None), GRAPHICS);

        let layout = Layout::new(4, 0);
        let urgent = layout.urgent.unwrap();
        let mut done = [0u64; LANES];
        let mut last = [0u64; LANES];
        for l in 0..layout.lanes {
            last[l] = 10;
            done[l] = 5;
        }
        done[urgent] = 10;
        last[2] = 7;
        let lane = choose_work_lane(layout.lanes, &done, |l| last[l], |l| layout.is_dma(l), layout.urgent, urgent);
        assert_ne!(lane, urgent);
        assert_eq!(lane, 2, "the least behind of the usable lanes");
        done[3] = 10;
        assert_eq!(choose_work_lane(layout.lanes, &done, |l| last[l], |l| layout.is_dma(l), layout.urgent, 1), 3);
    }

    #[test]
    fn urgent_queue_steal_and_batch_cap() {
        let q: UrgentQueue<u32, u32> = UrgentQueue::new();
        for i in 0..10u32 {
            q.push(UrgentItem { init: i, job: i * 10, slot: Some((0x1000 + u64::from(i) * 32, [i; 8])) });
        }
        let (b1, id1) = q.pop_batch(4, 1, std::time::Duration::ZERO);
        assert_eq!(id1, 1);
        assert_eq!(b1.iter().map(|x| x.init).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert!(q.has_in_flight(id1));

        let (b2, id2) = q.pop_batch(4, 1, std::time::Duration::ZERO);
        assert_eq!(id2, 2);
        assert_eq!(b2.iter().map(|x| x.init).collect::<Vec<_>>(), vec![4, 5, 6, 7]);

        let (stolen, popped) = q.steal();
        assert_eq!(popped, 2);
        assert_eq!(stolen.iter().map(|x| x.init).collect::<Vec<_>>(), vec![8, 9]);

        let (empty, popped2) = q.steal();
        assert!(empty.is_empty());
        assert_eq!(popped2, 2);

        q.finish_batch(id1);
        assert!(q.has_in_flight(id2));
        q.finish_batch(id2);
        assert!(!q.has_in_flight(id2));
    }

    #[test]
    fn urgent_queue_sync_before_submit_waits_for_popped_batch() {
        let q = Arc::new(UrgentQueue::<u32, u32>::new());
        q.push(UrgentItem { init: 1, job: 2, slot: None });
        let (_batch, batch_id) = q.pop_batch(64, 1, std::time::Duration::ZERO);
        let (stolen, popped) = q.steal();
        assert!(stolen.is_empty());
        assert_eq!(popped, batch_id);

        let q_wait = Arc::clone(&q);
        let waiter = std::thread::spawn(move || {
            q_wait.sync_before_submit(popped, false);
        });
        q.await_parked(1);
        assert!(!waiter.is_finished(), "must wait until popped urgent batch publishes URGENT_LAST");
        q.finish_batch(batch_id);
        waiter.join().unwrap();
    }

    #[test]
    fn urgent_queue_sync_with_commits_strips_pending_slots_and_waits_for_newer_batch() {
        let q = Arc::new(UrgentQueue::<u32, u32>::new());
        let (stolen, popped_at_steal) = q.steal();
        assert!(stolen.is_empty());
        assert_eq!(popped_at_steal, 0);

        q.push(UrgentItem { init: 1, job: 10, slot: Some((0x2000, [1; 8])) });
        let (b1, id1) = q.pop_batch(64, 1, std::time::Duration::ZERO);
        assert_eq!(b1.len(), 1);
        assert_eq!(id1, 1);
        q.push(UrgentItem { init: 2, job: 20, slot: Some((0x2020, [2; 8])) });

        let q_wait = Arc::clone(&q);
        let waiter = std::thread::spawn(move || {
            q_wait.sync_before_submit(popped_at_steal, true);
        });
        q.await_parked(1);
        assert!(!waiter.is_finished(), "must wait for batch 1 popped after steal() when prologue has commits");
        q.finish_batch(id1);
        waiter.join().unwrap();

        let (b2, id2) = q.pop_batch(64, 1, std::time::Duration::ZERO);
        assert_eq!(id2, 2);
        assert_eq!(b2.len(), 1);
        assert_eq!(b2[0].init, 2);
        assert!(b2[0].slot.is_none(), "pending item's slot copy must be stripped when prologue has commits");
        q.finish_batch(id2);
    }

    #[test]
    fn urgent_queue_coalesces_until_threshold_or_steal() {
        let q = Arc::new(UrgentQueue::<u32, u32>::new());
        let q_w = Arc::clone(&q);
        let (popped_tx, popped_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = popped_tx.send(q_w.pop_batch(64, URGENT_BATCH_IMMEDIATE, std::time::Duration::from_secs(3600)));
        });
        q.push(UrgentItem { init: 99, job: 99, slot: None });
        q.await_parked(1);
        let (stolen, popped) = q.steal();
        assert_eq!(stolen.len(), 1);
        assert_eq!(popped, 0);
        assert!(popped_rx.try_recv().is_err(), "worker must not pop an empty batch after steal()");

        for i in 0..URGENT_BATCH_IMMEDIATE as u32 {
            q.push(UrgentItem { init: i, job: i, slot: None });
        }
        let (batch, id) = popped_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the threshold wakes the worker long before the coalesce window ends");
        worker.join().unwrap();
        assert_eq!(id, 1);
        assert_eq!(batch.len(), URGENT_BATCH_IMMEDIATE);
        q.finish_batch(id);
    }

    #[test]
    fn retired_lane_point_retains_scratch_until_lane_completes() {
        use std::sync::atomic::AtomicBool;
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let mut points = [0; LANES];
        points[1] = 5;
        let mut retired = vec![Retired {
            points,
            _thing: Box::new(DropFlag(Arc::clone(&dropped))),
        }];
        let mut dead = Vec::new();

        let mut done = [10; LANES];
        done[1] = 4;
        extract_completed(&mut retired, &done, &mut dead);
        assert_eq!(retired.len(), 1);
        assert!(dead.is_empty());
        assert!(!dropped.load(Ordering::SeqCst));

        done[1] = 5;
        extract_completed(&mut retired, &done, &mut dead);
        assert!(retired.is_empty());
        assert_eq!(dead.len(), 1);
        dead.clear();
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn clock_order_blocks_cross_lane_until_submit_outcome_and_ignores_failed_submit() {
        use std::sync::mpsc;

        let tracker = Arc::new(ClockOrderTracker::new());
        let clock_cmd: VkCommandBuffer = 0x9001;
        let other_cmd: VkCommandBuffer = 0x9002;
        tracker.record(clock_cmd);
        assert!(!tracker.is_empty());

        // Lane 0 begins submitting `clock_cmd`, holding its outcome undecided.
        let (waits_a0, held_a0) = tracker.begin(&[clock_cmd, other_cmd], 0);
        assert_eq!(waits_a0, [0; LANES]);
        assert_eq!(held_a0.len(), 1);
        assert_eq!(held_a0[0].0, clock_cmd);

        let (wait_tx, wait_rx) = mpsc::channel();
        let lane1_entered = Arc::new(AtomicBool::new(false));
        let t_tracker = Arc::clone(&tracker);
        let t_entered = Arc::clone(&lane1_entered);
        let handle = std::thread::spawn(move || {
            let mut signaled = false;
            let (waits_b, held_b) = t_tracker.begin_with_on_wait(&[clock_cmd], 1, || {
                if !signaled {
                    signaled = true;
                    let _ = wait_tx.send(());
                }
            });
            assert!(signaled, "lane 1 must observe lane 0's busy state and wait");
            t_entered.store(true, Ordering::Release);
            // Lane 0's submit failed, so lane 1 must observe zero wait on lane 0.
            assert_eq!(waits_b, [0; LANES]);
            // Lane 1 succeeds at value 4.
            t_tracker.finish(&held_b, 1, 4, true);
        });

        // Deterministic handshake: worker is proven to have hit the busy-wait branch.
        wait_rx.recv().expect("lane 1 must enter busy wait");
        assert!(!lane1_entered.load(Ordering::Acquire));

        // Lane 0's submit fails: it must not publish value 5 to lane 1.
        tracker.finish(&held_a0, 0, 5, false);
        handle.join().expect("lane 1 thread");
        assert!(lane1_entered.load(Ordering::Acquire));

        // Retrying on lane 0 now waits on lane 1's succeeded point 4 (no cycle).
        let (waits_a1, held_a1) = tracker.begin(&[clock_cmd], 0);
        let mut want = [0; LANES];
        want[1] = 4;
        assert_eq!(waits_a1, want);
        tracker.finish(&held_a1, 0, 6, true);

        // Same-lane replay adds no cross-lane wait beyond lane 1's point 4.
        let (waits_a2, held_a2) = tracker.begin(&[clock_cmd], 0);
        assert_eq!(waits_a2, want);
        tracker.finish(&held_a2, 0, 7, true);

        // Next lane 1 replay waits on lane 0's latest succeeded point 7.
        let (waits_b2, held_b2) = tracker.begin(&[clock_cmd], 1);
        let mut want_b = [0; LANES];
        want_b[0] = 7;
        assert_eq!(waits_b2, want_b);
        tracker.finish(&held_b2, 1, 8, true);

        tracker.remove(&[clock_cmd]);
        assert!(tracker.is_empty());
    }

    #[test]
    fn clock_order_ignores_stale_finish_after_handle_reuse() {
        use std::sync::mpsc;

        let tracker = Arc::new(ClockOrderTracker::new());
        let cmd: VkCommandBuffer = 0x9003;
        tracker.record(cmd);
        let (_, old_held) = tracker.begin(&[cmd], 0);

        // Old recording is retired and the same VkCommandBuffer handle is re-recorded.
        tracker.remove(&[cmd]);
        tracker.record(cmd);
        let (waits_new, new_held) = tracker.begin(&[cmd], 1);
        assert_eq!(waits_new, [0; LANES]);
        assert_ne!(old_held[0].1, new_held[0].1);

        // A concurrent replay on lane 0 must block while lane 1 holds the new recording.
        let (wait_tx, wait_rx) = mpsc::channel();
        let lane0_entered = Arc::new(AtomicBool::new(false));
        let t_tracker = Arc::clone(&tracker);
        let t_entered = Arc::clone(&lane0_entered);
        let handle = std::thread::spawn(move || {
            let mut signaled = false;
            let (waits_replay, held_replay) = t_tracker.begin_with_on_wait(&[cmd], 0, || {
                if !signaled {
                    signaled = true;
                    let _ = wait_tx.send(());
                }
            });
            assert!(signaled, "lane 0 replay must wait while lane 1 holds the new recording");
            t_entered.store(true, Ordering::Release);
            let mut want = [0; LANES];
            want[1] = 7;
            assert_eq!(waits_replay, want);
            t_tracker.finish(&held_replay, 0, 8, true);
        });

        wait_rx.recv().expect("lane 0 replay must enter busy wait");
        // Stale finish from the old recording arrives late: it must neither release the new
        // recording's reservation nor publish its stale lane-0 point.
        tracker.finish(&old_held, 0, 99, true);
        assert!(
            !lane0_entered.load(Ordering::Acquire),
            "stale finish must not unblock waiters of the reused handle"
        );
        {
            let state = tracker.state.lock().unwrap_or_else(|e| e.into_inner());
            let entry = state.map.get(&cmd).expect("reused entry");
            assert_eq!(entry.submitting, 1);
            assert_eq!(entry.points, [0; LANES]);
        }

        // Now lane 1 completes the new recording at point 7, unblocking lane 0 cleanly.
        tracker.finish(&new_held, 1, 7, true);
        handle.join().expect("lane 0 replay thread");
        assert!(lane0_entered.load(Ordering::Acquire));

        tracker.remove(&[cmd]);
        assert!(tracker.is_empty());
    }
}

#[cfg(test)]
mod recording_generation_tests {
    use super::*;

    #[test]
    fn old_submit_cleanup_preserves_a_reused_buffer() {
        // The allocator can return the handle between finish_submit and cleanup.
        // Exercise both cleanup branches, including the one that removes SENT.
        for (cmd, allocator_discarded) in [(0x2195_0001, false), (0x2195_0002, true)] {
            let old = opened(cmd);
            deferred(&[cmd]);
            if allocator_discarded {
                discarded_queued(&[cmd]);
            } else {
                abandoned(cmd, old);
            }
            let (copy_id, value_id) = (cmd as u64 + 0x10, cmd as u64 + 0x20);
            let next = std::rc::Rc::new(std::cell::Cell::new(0));
            let (mut copy_buffer, mut value_buffer) = ([0x55; 16], [0x77; 16]);
            let copy_ptr = copy_buffer.as_mut_ptr();
            let value_ptr = value_buffer.as_mut_ptr();
            let next_in_hook = next.clone();
            BEFORE_GENERATION_CLEANUP.with(|hook| {
                hook.replace(Some(Box::new(move || {
                    assert_eq!(passed_points(&[cmd]).map(|points| points[0]), Ok(42));
                    discarded(&[cmd]);
                    next_in_hook.set(opened(cmd));
                    super::super::readback::record_synthetic_for_test(
                        cmd,
                        cmd as u64 + 0x100,
                        copy_id,
                        copy_ptr,
                        cmd as u64 + 0x200,
                        value_id,
                        value_ptr,
                    );
                    deferred(&[cmd]);
                })));
            });

            finish_deferred_submit_for_test(&[cmd], 0, (0, 42));

            let preserved = (
                next.get() > old && turn(cmd) == next.get(),
                super::super::readback::recorded_on(&[cmd]),
                passed_points(&[cmd]).is_err(),
                begin_submit(&[cmd], 0, 43),
            );
            discarded(&[cmd]);
            super::super::readback::purge_pooled_for_test(copy_id, value_id);
            assert_eq!(
                preserved,
                (true, true, true, vec![cmd]),
                "allocator discarded: {allocator_discarded}"
            );
        }
    }

    #[test]
    fn immediate_abandonment_rechecks_generation_after_reuse() {
        let cmd = 0x2195_0003;
        let old = opened(cmd);
        let next = std::rc::Rc::new(std::cell::Cell::new(0));
        let next_in_hook = next.clone();
        BEFORE_GENERATION_CLEANUP.with(|hook| {
            hook.replace(Some(Box::new(move || {
                discarded(&[cmd]);
                next_in_hook.set(opened(cmd));
                deferred(&[cmd]);
            })));
        });

        abandoned(cmd, old);

        let preserved = (
            next.get() > old && turn(cmd) == next.get(),
            passed_points(&[cmd]),
        );
        discarded(&[cmd]);
        assert_eq!(preserved, (true, Err(())));
    }

    #[test]
    fn missing_recording_does_not_authorise_old_cleanup_to_clear_a_new_point() {
        let cmd = 0x2195_0005;
        opened(cmd);
        deferred(&[cmd]);
        discarded_queued(&[cmd]);
        BEFORE_GENERATION_CLEANUP.with(|hook| {
            hook.replace(Some(Box::new(move || {
                discarded(&[cmd]);
                let new = opened(cmd);
                deferred(&[cmd]);
                abandoned(cmd, new);
                finish_deferred_submit_for_test(&[cmd], 0, (0, 43));
                assert_eq!(turn(cmd), 0);
            })));
        });

        finish_deferred_submit_for_test(&[cmd], 0, (0, 42));

        let point = passed_points(&[cmd]).map(|points| points[0]);
        discarded(&[cmd]);
        assert_eq!(point, Ok(43));
    }

    #[test]
    fn matching_generation_is_cleaned_up_after_submission() {
        let cmd = 0x2195_0004;
        let generation = opened(cmd);
        marked(
            cmd,
            Marked {
                at: 0x2195_1004,
                value: 1,
                wide: false,
            },
        );
        assert_eq!(marks_in(&[cmd]).len(), 1);
        closed(cmd);
        deferred(&[cmd]);
        abandoned(cmd, generation);

        finish_deferred_submit_for_test(&[cmd], 0, (0, 42));

        assert!(
            marks_in(&[cmd]).is_empty(),
            "submission cleanup left the recording's mark"
        );
        assert_eq!(
            (turn(cmd), passed_points(&[cmd]).map(|points| points[0])),
            (0, Ok(42))
        );
        discarded(&[cmd]);
    }
}
