//! Thin-list deferred translation, Phase 1 (08 Blueprint 1 / 09 Rank 7).
//!
//! When enabled (env PENGVIN_DEFER_LISTS=1; default OFF and behavior-identical),
//! the record_draw / record_draw_indexed / record_dispatch /
//! record_dispatch_threads / record_dispatch_mesh / record_indirect shims in
//! list.rs do not translate inline. Each captures a deep-copy Snapshot (draw
//! word-stream + the API state draw()/dispatch() read) onto a per-list Stream;
//! a worker pool replays chunks of CHUNK snapshots onto the ORIGINAL list.
//! Barriers, copies, resolves and every state setter stay inline on the title
//! thread: they drain the stream first (see choke points in list.rs).
//!
//! Env: PENGVIN_DEFER_LISTS=1 enables. PENGVIN_THIN_THREADS: worker count
//! (unset = (cpus/2).clamp(2,8); parsed value clamped to 1..32).
//! PENGVIN_THIN_PRIORITY=0 disables the worker nice raise (default raise to -5
//! via pengvin_linux::thread::raise_current, which exists beside lower_current).
//!
//! Replay target = the original CommandList, by necessity: stock.rs hands a
//! single VkCommandBuffer to the title list and queue.rs submits only that
//! list's cmd/gates (recorded_gates), so a worker-owned hidden list's cmd
//! would never be submitted without queue changes (out of scope). Safety:
//! the title thread never touches CommandList fields while a chunk is in
//! flight. Every record_* shim calls before_capture first, which waits for
//! any in-flight chunk to ack before capture reads (or mark_used_range in
//! record_indirect writes) list state; every non-shim extern entry drains
//! the whole stream at the list() choke point before mutating; and
//! free_list (from CommandList::drop) tombstones the stream, discards the
//! queue and waits for the ack before the Box is freed, so list storage is
//! never touched after free and a reused address gets a fresh stream. The
//! cost is that a title draw that finds a chunk in flight stalls until it
//! acks (chunks stay ordered and one-at-a-time per list); a hidden-list or
//! split-state follow-up removes that stall.
//!
//! Omitted from snapshots, deliberately (recorder-owned, coherent because one
//! thread records at a time): cmd_pushed / cmd_pushed_bytes / applied_dynamic,
//! pipe caches, mesh_batch (retained on the list across chunks; flushed by the
//! existing draw/dispatch/leave_pass/close triggers), twin_same, rendering,
//! allocator, gates, queries, readback, upload_cur, used_pages. bound/resolved
//! are stored as BoundId (Copy) not Arc<Bound>: Bound has no Sync impl, so an
//! Arc cannot be proven Send here; replay clears bound per apply and clears
//! resolved on pso/key change, letting the existing pipe-cache /
//! graphics_bound / compute_bound paths recompute. vb_dirty / ib_dirty /
//! spill_dirty are forced true on apply (restage) for the same reason: the
//! capture-time table VAs are title-timeline values that may not match the
//! replay-timeline command buffer contents.
use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};

use super::deferred::DrawCall;
use super::{BindPoint, BoundAttachment, BoundIndexBuffer, CommandList, RootLayoutCopy, USER_DATA, VB_SLOTS};
use crate::d3d12x::backend::{VkRect2D, VkViewport};
use crate::d3d12x::draw_state::DrawState;
use crate::d3d12x::objects::BoundId;
use crate::d3d12x::pipeline::Targets;
use crate::d3d12x::RootLayout;

pub(crate) const CHUNK: usize = 384;
const POOL_CAP: usize = 64;

static SNAPSHOTS_APPENDED: AtomicU64 = AtomicU64::new(0);
static SNAPSHOTS_REPLAYED: AtomicU64 = AtomicU64::new(0);
static CHUNKS_SENT: AtomicU64 = AtomicU64::new(0);
static DRAINS: AtomicU64 = AtomicU64::new(0);
static SNAPSHOTS_DROPPED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static REPLAYING: Cell<bool> = const { Cell::new(false) };
    static SUPPRESS_DRAIN: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("PENGVIN_DEFER_LISTS").map_or(false, |v| v == "1"))
}

pub(crate) fn worker_count() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        if let Ok(v) = std::env::var("PENGVIN_THIN_THREADS") {
            if let Ok(n) = v.trim().parse::<usize>() {
                return n.clamp(1, 32);
            }
        }
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        (cpus / 2).clamp(2, 8)
    })
}

fn priority_raise() -> bool {
    static P: OnceLock<bool> = OnceLock::new();
    *P.get_or_init(|| std::env::var("PENGVIN_THIN_PRIORITY").map_or(true, |v| v != "0"))
}

fn replaying() -> bool {
    REPLAYING.with(|c| c.get())
}

/// RAII drain suppression for the record_* extern shims: while alive, the
/// list() choke point skips its full drain (before_capture inside the shim
/// still waits for any in-flight chunk before touching list state). Drop
/// restores the previous depth, so nesting or a panic cannot strand the
/// thread left suppressed (the old set-true/set-false bool could).
pub(crate) struct DrainSuppressor;

impl Drop for DrainSuppressor {
    fn drop(&mut self) {
        SUPPRESS_DRAIN.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

pub(crate) fn suppress_drain() -> DrainSuppressor {
    SUPPRESS_DRAIN.with(|c| c.set(c.get() + 1));
    DrainSuppressor
}

pub(crate) fn drain_suppressed() -> bool {
    SUPPRESS_DRAIN.with(|c| c.get() > 0)
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
struct BindSnapshot {
    pso: usize,
    bound_id: Option<BoundId>,
    resolved_id: Option<BoundId>,
    resolved_key: Targets,
    resolved_counted: bool,
    has_vertex: bool,
    cull: (u32, u32),
    depth_bounds: bool,
    depth_bias: (f32, f32, f32),
    draw: Option<DrawState>,
    draw_for: (usize, Targets),
    root_obj: usize,
    root: Option<(u32, bool)>,
    layout_end: u8,
    param_bases: [u8; 64],
    flags: u32,
    spill_va: u64,
    spill_dirty: bool,
    given: u64,
}

/// Deep copy of everything draw()/dispatch()/record_indirect_calls() read.
#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct StateSnapshot {
    list_ptr: usize,
    cmd: usize,
    graphics: BindSnapshot,
    compute: BindSnapshot,
    graphics_layout: Option<Arc<RootLayout>>,
    compute_layout: Option<Arc<RootLayout>>,
    graphics_user: [u32; USER_DATA],
    compute_user: [u32; USER_DATA],
    descriptor_heaps: [u64; 2],
    vertex_buffers: [[u32; 4]; VB_SLOTS],
    vertex_buffer_sizes: [u32; VB_SLOTS],
    vb_table_va: u64,
    vb_dirty: bool,
    index_buffer: BoundIndexBuffer,
    ib_dirty: bool,
    rtvs: [Option<BoundAttachment>; 8],
    rtv_count: usize,
    dsv: Option<BoundAttachment>,
    has_rtv: bool,
    targets_dirty_cleared: bool,
    targets: Targets,
    viewports: [VkViewport; 16],
    viewport_count: usize,
    scissors: [VkRect2D; 16],
    scissor_count: usize,
    topology: Option<u32>,
    rect_stage: bool,
    blend_constants: [f32; 4],
    stencil_ref_front: u32,
    stencil_ref_back: u32,
    sample_mask: u64,
    pipeline_after_mask: bool,
    quad_hidden: u8,
    depth_bounds_min: f32,
    depth_bounds_max: f32,
    depth_bias: Option<(f32, f32, f32)>,
    restart: Option<bool>,
    dynamic_dirty: u16,
}

pub(crate) enum Snapshot {
    Draw { mesh: bool, call: DrawCall, state: StateSnapshot },
    Dispatch { threads: Option<[u32; 3]>, call: DrawCall, state: StateSnapshot },
    Indirect { kind: u32, va: u64, stride: u32, max: u32, count_va: u64, state: StateSnapshot },
}

fn capture_bind(point: &BindPoint) -> BindSnapshot {
    BindSnapshot {
        pso: point.pso,
        bound_id: point.bound,
        resolved_id: point.resolved.as_ref().map(|b| b.id()),
        resolved_key: point.resolved_key,
        resolved_counted: point.resolved_counted,
        has_vertex: point.has_vertex,
        cull: point.cull,
        depth_bounds: point.depth_bounds,
        depth_bias: point.depth_bias,
        draw: point.draw,
        draw_for: point.draw_for,
        root_obj: point.root_obj,
        root: point.root.map(|r| (r.spill, r.memory)),
        layout_end: point.layout_end,
        param_bases: point.param_bases,
        flags: point.flags,
        spill_va: point.spill_va,
        spill_dirty: point.spill_dirty,
        given: point.given,
    }
}

pub(crate) fn capture(list: &CommandList) -> StateSnapshot {
    StateSnapshot {
        list_ptr: list as *const CommandList as usize,
        cmd: list.cmd,
        graphics: capture_bind(&list.graphics),
        compute: capture_bind(&list.compute),
        graphics_layout: list.graphics_layout.clone(),
        compute_layout: list.compute_layout.clone(),
        graphics_user: list.graphics_user,
        compute_user: list.compute_user,
        descriptor_heaps: list.descriptor_heaps,
        vertex_buffers: list.vertex_buffers,
        vertex_buffer_sizes: list.vertex_buffer_sizes,
        vb_table_va: list.vb_table_va,
        vb_dirty: list.vb_dirty,
        index_buffer: list.index_buffer,
        ib_dirty: list.ib_dirty,
        rtvs: list.rtvs,
        rtv_count: list.rtv_count,
        dsv: list.dsv,
        has_rtv: list.has_rtv,
        targets_dirty_cleared: list.targets_dirty_cleared,
        targets: list.targets,
        viewports: list.viewports,
        viewport_count: list.viewport_count,
        scissors: list.scissors,
        scissor_count: list.scissor_count,
        topology: list.topology,
        rect_stage: list.rect_stage,
        blend_constants: list.blend_constants,
        stencil_ref_front: list.stencil_ref_front,
        stencil_ref_back: list.stencil_ref_back,
        sample_mask: list.sample_mask,
        pipeline_after_mask: list.pipeline_after_mask,
        quad_hidden: list.quad_hidden,
        depth_bounds_min: list.depth_bounds_min,
        depth_bounds_max: list.depth_bounds_max,
        depth_bias: list.depth_bias,
        restart: list.restart,
        dynamic_dirty: list.dynamic_dirty,
    }
}

fn apply_bind(point: &mut BindPoint, snap: &BindSnapshot) {
    let changed = point.pso != snap.pso
        || point.resolved_key != snap.resolved_key
        || point.resolved_counted != snap.resolved_counted;
    if changed {
        point.resolved = None;
    }
    point.pso = snap.pso;
    point.bound = None;
    point.resolved_key = snap.resolved_key;
    point.resolved_counted = snap.resolved_counted;
    point.has_vertex = snap.has_vertex;
    point.cull = snap.cull;
    point.depth_bounds = snap.depth_bounds;
    point.depth_bias = snap.depth_bias;
    point.draw = snap.draw;
    point.draw_for = snap.draw_for;
    point.root_obj = snap.root_obj;
    point.root = snap.root.map(|(spill, memory)| RootLayoutCopy { spill, memory });
    point.layout_end = snap.layout_end;
    point.param_bases = snap.param_bases;
    point.flags = snap.flags;
    point.spill_va = snap.spill_va;
    point.spill_dirty = true;
    point.given = snap.given;
}

fn apply(list: &mut CommandList, s: &StateSnapshot) {
    apply_bind(&mut list.graphics, &s.graphics);
    apply_bind(&mut list.compute, &s.compute);
    list.graphics_layout = s.graphics_layout.clone();
    list.compute_layout = s.compute_layout.clone();
    list.graphics_user = s.graphics_user;
    list.compute_user = s.compute_user;
    list.descriptor_heaps = s.descriptor_heaps;
    list.vertex_buffers = s.vertex_buffers;
    list.vertex_buffer_sizes = s.vertex_buffer_sizes;
    list.vb_table_va = s.vb_table_va;
    list.vb_dirty = true;
    list.index_buffer = s.index_buffer;
    list.ib_dirty = true;
    list.cmd_pushed_pso = 0;
    list.rtvs = s.rtvs;
    list.rtv_count = s.rtv_count;
    list.dsv = s.dsv;
    list.has_rtv = s.has_rtv;
    list.targets_dirty_cleared = s.targets_dirty_cleared;
    list.targets = s.targets;
    list.viewports = s.viewports;
    list.viewport_count = s.viewport_count;
    list.scissors = s.scissors;
    list.scissor_count = s.scissor_count;
    list.topology = s.topology;
    list.rect_stage = s.rect_stage;
    list.blend_constants = s.blend_constants;
    list.stencil_ref_front = s.stencil_ref_front;
    list.stencil_ref_back = s.stencil_ref_back;
    list.sample_mask = s.sample_mask;
    list.pipeline_after_mask = s.pipeline_after_mask;
    list.quad_hidden = s.quad_hidden;
    list.depth_bounds_min = s.depth_bounds_min;
    list.depth_bounds_max = s.depth_bounds_max;
    list.depth_bias = s.depth_bias;
    list.restart = s.restart;
    list.dynamic_dirty = s.dynamic_dirty;
}

#[derive(Default)]
struct Inner {
    queue: VecDeque<Snapshot>,
    in_flight_gen: Option<u64>,
    generation: u64,
    /// Set by free_list: replay drops every remaining snapshot without
    /// dereferencing the (being-freed) list.
    dead: bool,
}

struct Stream {
    list_ptr: usize,
    inner: Mutex<Inner>,
    drained: Condvar,
}

struct Job {
    list_ptr: usize,
    generation: u64,
    stream: Arc<Stream>,
    chunk: Vec<Snapshot>,
}

fn registry() -> &'static Mutex<HashMap<usize, Arc<Stream>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<usize, Arc<Stream>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn list_ptr(list: &CommandList) -> usize {
    list as *const CommandList as usize
}

fn stream_for(ptr: usize) -> Arc<Stream> {
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(ptr)
        .or_insert_with(|| {
            Arc::new(Stream {
                list_ptr: ptr,
                inner: Mutex::new(Inner::default()),
                drained: Condvar::new(),
            })
        })
        .clone()
}

fn stream_get(ptr: usize) -> Option<Arc<Stream>> {
    registry().lock().unwrap_or_else(|e| e.into_inner()).get(&ptr).cloned()
}

fn stream_remove(ptr: usize) -> Option<Arc<Stream>> {
    registry().lock().unwrap_or_else(|e| e.into_inner()).remove(&ptr)
}

fn stream_dead(stream: &Stream) -> bool {
    lock_inner(stream).dead
}

fn lock_inner(stream: &Stream) -> std::sync::MutexGuard<'_, Inner> {
    stream.inner.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn append(list: &CommandList, snap: Snapshot) {
    let stream = stream_for(list_ptr(list));
    lock_inner(&stream).queue.push_back(snap);
    SNAPSHOTS_APPENDED.fetch_add(1, Ordering::Relaxed);
}

/// Hands one CHUNK to the pool when the queue is full. If a chunk is already in
/// flight, blocks on the drained condvar first: at most one chunk per list is
/// ever in flight (bounded backpressure; the pool channel send below is the
/// second backpressure point, taken only at chunk boundaries and never while
/// holding the stream lock, which the worker needs to ack). A returned
/// in-flight chunk may still be running; the title thread next touches list
/// state only after before_capture or a full drain waits for its ack.
pub(crate) fn maybe_hand_over(list: &CommandList) {
    if replaying() {
        return;
    }
    let Some(stream) = stream_get(list_ptr(list)) else {
        return;
    };
    loop {
        let mut inner = lock_inner(&stream);
        if inner.queue.len() < CHUNK {
            return;
        }
        if inner.in_flight_gen.is_some() {
            inner = stream.drained.wait(inner).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        let chunk: Vec<Snapshot> = inner.queue.drain(..CHUNK).collect();
        let generation = inner.generation;
        inner.generation += 1;
        inner.in_flight_gen = Some(generation);
        drop(inner);
        send_job(Arc::clone(&stream), generation, chunk);
        return;
    }
}

/// Waits until the stream is empty and no chunk is in flight, handing over any
/// queued remainder itself. No-op when disabled, replaying, or untouched.
pub(crate) fn drain(list: &CommandList) {
    if !enabled() || replaying() {
        return;
    }
    let Some(stream) = stream_get(list_ptr(list)) else {
        return;
    };
    drain_stream(&stream);
}

pub(crate) fn drain_ptr(ptr: usize) {
    if !enabled() || replaying() {
        return;
    }
    let Some(stream) = stream_get(ptr) else {
        return;
    };
    drain_stream(&stream);
}

/// Waits only for an in-flight chunk to ack (queued snapshots stay queued).
/// Called by every record_* shim before it reads or writes any list field,
/// so capture never races a worker apply on the same list.
pub(crate) fn before_capture(list: &CommandList) {
    if !enabled() || replaying() {
        return;
    }
    let Some(stream) = stream_get(list_ptr(list)) else {
        return;
    };
    loop {
        let mut inner = lock_inner(&stream);
        if inner.in_flight_gen.is_none() {
            return;
        }
        inner = stream.drained.wait(inner).unwrap_or_else(|e| e.into_inner());
    }
}

/// Free-without-close cleanup, called from CommandList::drop: tombstones the
/// stream, discards queued snapshots and unregisters it (a later list at the
/// same address gets a fresh stream), then waits for any in-flight chunk to
/// ack so no worker touches the list after its Box is freed. Queued snapshots
/// are discarded rather than replayed: a list freed without close is never
/// submitted, matching abandon(). When called on a replay worker itself (a
/// list released from within a replayed draw) it tombstones only and returns
/// without waiting, which would deadlock on its own ack; that stream's
/// remaining snapshots then drop via the dead check in replay_one.
pub(crate) fn free_list(ptr: usize) {
    if !enabled() {
        return;
    }
    let Some(stream) = stream_remove(ptr) else {
        return;
    };
    {
        let mut inner = lock_inner(&stream);
        inner.dead = true;
        let dropped = inner.queue.len() as u64;
        inner.queue.clear();
        if dropped > 0 {
            SNAPSHOTS_DROPPED.fetch_add(dropped, Ordering::Relaxed);
        }
    }
    stream.drained.notify_all();
    if replaying() {
        return;
    }
    loop {
        let mut inner = lock_inner(&stream);
        if inner.in_flight_gen.is_none() {
            return;
        }
        inner = stream.drained.wait(inner).unwrap_or_else(|e| e.into_inner());
    }
}

fn drain_stream(stream: &Arc<Stream>) {
    let mut counted = false;
    loop {
        let mut inner = lock_inner(stream);
        if inner.queue.is_empty() && inner.in_flight_gen.is_none() {
            return;
        }
        if !counted {
            DRAINS.fetch_add(1, Ordering::Relaxed);
            counted = true;
        }
        if inner.in_flight_gen.is_some() {
            inner = stream.drained.wait(inner).unwrap_or_else(|e| e.into_inner());
            continue;
        }
        let chunk: Vec<Snapshot> = inner.queue.drain(..).collect();
        let generation = inner.generation;
        inner.generation += 1;
        inner.in_flight_gen = Some(generation);
        drop(inner);
        send_job(Arc::clone(stream), generation, chunk);
    }
}

fn ack(stream: &Stream, generation: u64) {
    {
        let mut inner = lock_inner(stream);
        if inner.in_flight_gen == Some(generation) {
            inner.in_flight_gen = None;
        }
    }
    stream.drained.notify_all();
}

fn send_job(stream: Arc<Stream>, generation: u64, chunk: Vec<Snapshot>) {
    CHUNKS_SENT.fetch_add(1, Ordering::Relaxed);
    let job = Job { list_ptr: stream.list_ptr, generation, stream: Arc::clone(&stream), chunk };
    match pool_sender() {
        Some(tx) => match tx.send(job) {
            Ok(()) => {}
            Err(err) => {
                let job = err.0;
                run_chunk_guarded(&stream, job.chunk);
                ack(&stream, job.generation);
            }
        },
        None => {
            run_chunk_guarded(&stream, job.chunk);
            ack(&stream, job.generation);
        }
    }
}

fn pool_sender() -> Option<mpsc::SyncSender<Job>> {
    static POOL: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    POOL.get_or_init(init_pool).clone()
}

fn init_pool() -> Option<mpsc::SyncSender<Job>> {
    let (tx, rx) = mpsc::sync_channel(POOL_CAP);
    let rx = Arc::new(Mutex::new(rx));
    let n = worker_count();
    let mut spawned = 0usize;
    for i in 0..n {
        let worker_rx = Arc::clone(&rx);
        let name = format!("pengvin-thin-{i}");
        match pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, &name, 0, move || {
            worker_loop(worker_rx);
        }) {
            Ok(_) => spawned += 1,
            Err(why) => tracing::warn!(?why, i, "a thin-list worker did not start"),
        }
    }
    if spawned == 0 {
        tracing::error!("no thin-list worker started: chunks replay on the title thread");
        return None;
    }
    tracing::info!(workers = spawned, requested = n, chunk = CHUNK, cap = POOL_CAP, "thin-list deferred translation pool");
    Some(tx)
}

fn worker_loop(rx: Arc<Mutex<mpsc::Receiver<Job>>>) {
    if priority_raise() {
        let _ = pengvin_linux::thread::raise_current(-5);
    }
    loop {
        let job = {
            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
            guard.recv()
        };
        let Ok(job) = job else {
            break;
        };
        run_chunk_guarded(&job.stream, job.chunk);
        ack(&job.stream, job.generation);
    }
}

fn run_chunk_guarded(stream: &Stream, chunk: Vec<Snapshot>) {
    REPLAYING.with(|c| c.set(true));
    for snap in chunk {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| replay_one(stream, snap)));
        if r.is_err() {
            SNAPSHOTS_DROPPED.fetch_add(1, Ordering::Relaxed);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::error!("a thin-list replay panicked: that snapshot is dropped"));
        }
    }
    REPLAYING.with(|c| c.set(false));
}

fn replay_one(stream: &Stream, snap: Snapshot) {
    // Checked before any dereference of the list pointer: free_list
    // tombstones first and only then waits for this chunk's ack, so a
    // snapshot that starts after the free drops here instead of touching
    // freed storage, and one already running finishes before the free
    // completes.
    if stream_dead(stream) {
        SNAPSHOTS_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let (ptr, cmd) = match &snap {
        Snapshot::Draw { state, .. } | Snapshot::Dispatch { state, .. } | Snapshot::Indirect { state, .. } => {
            (state.list_ptr, state.cmd)
        }
    };
    // SAFETY (original-list fallback): the drain protocol guarantees the title
    // thread is blocked in drain/before_capture (never touching list fields)
    // while this chunk replays, REPLAYING suppresses nested drains on the
    // worker, and free_list waits for the ack before the Box is freed.
    let target = unsafe { &mut *(ptr as *mut CommandList) };
    if target.cmd != cmd || target.closed {
        SNAPSHOTS_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let state = match &snap {
        Snapshot::Draw { state, .. } | Snapshot::Dispatch { state, .. } | Snapshot::Indirect { state, .. } => state,
    };
    apply(target, state);
    match snap {
        Snapshot::Draw { mesh, call, .. } => target.draw(mesh, call),
        Snapshot::Dispatch { threads, call, .. } => target.dispatch(threads, call),
        Snapshot::Indirect { kind, va, stride, max, count_va, .. } => {
            target.record_indirect_calls(kind, va, stride, max, count_va)
        }
    }
    SNAPSHOTS_REPLAYED.fetch_add(1, Ordering::Relaxed);
}

#[allow(dead_code)]
pub(crate) fn stats_line() -> String {
    format!(
        "thin-lists enabled={} threads={} chunk={} appended={} replayed={} chunks={} drains={} dropped={}",
        enabled(),
        worker_count(),
        CHUNK,
        SNAPSHOTS_APPENDED.load(Ordering::Relaxed),
        SNAPSHOTS_REPLAYED.load(Ordering::Relaxed),
        CHUNKS_SENT.load(Ordering::Relaxed),
        DRAINS.load(Ordering::Relaxed),
        SNAPSHOTS_DROPPED.load(Ordering::Relaxed),
    )
}
