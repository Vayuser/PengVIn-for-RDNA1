//! On `Provider::Driver` targets bind at their title VA, `TARGET_COUNT` stays 0 and every hook here is one atomic check.
//! Elsewhere closing a list appends a copy into a pooled staging buffer; the CPU writes its rows into title RAM once the submission's point is reached, before its fence is published.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use pengvin_probe::Mutex;

use crate::d3d12x::backend::{
    self, VK_ACCESS_2_MEMORY_WRITE_BIT, VK_ACCESS_2_TRANSFER_READ_BIT,
    VK_ACCESS_2_TRANSFER_WRITE_BIT, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_GENERAL,
    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_2_COPY_BIT,
    VK_STRUCTURE_TYPE_DEPENDENCY_INFO, VK_STRUCTURE_TYPE_MEMORY_BARRIER_2, VkBackend,
    VkBufferImageCopy, VkCommandBuffer, VkCopyDeviceMemoryInfo, VkDependencyInfo,
    VkDeviceAddressRange, VkDeviceMemoryCopy, VkExtent3D, VkImage, VkImageSubresourceLayers,
    VkMemoryBarrier2, VkOffset3D, VkSemaphore, TITLE_ADDRESS,
    VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR, VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR,
};
use crate::resource::{ConsoleLinearLayout, ResourceDesc};
use crate::vk::ffi::{
    VK_BUFFER_USAGE_TRANSFER_DST_BIT, VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
    VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
};
use crate::vk::{NativeImage, VkBufferAlloc, VkContext};

const VK_PIPELINE_STAGE_2_HOST_BIT: u64 = 0x0000_4000;
const VK_ACCESS_2_HOST_READ_BIT: u64 = 0x0000_2000;

const POOL_MAX_BUFFERS: usize = 32;
const POOL_MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone)]
struct RegisteredTarget {
    seq: u64,
    va: u64,
    format: u32,
    flags: u32,
    layout: ConsoleLinearLayout,
    image: Weak<NativeImage>,
}

struct PendingCopy {
    va: u64,
    layout: ConsoleLinearLayout,
    staging: Option<VkBufferAlloc>,
    image: Weak<NativeImage>,
    in_flight: AtomicUsize,
}

// SAFETY: `VkBufferAlloc` contains a raw mapped pointer that is immutable while shared via `Arc`,
// read on the CPU only after a submission's timeline semaphore reaches its point (serialized by
// `DRAIN_LOCK`), and recycled/destroyed only in `Drop` when the last `Arc` is gone.
unsafe impl Send for PendingCopy {}
unsafe impl Sync for PendingCopy {}

impl Drop for PendingCopy {
    fn drop(&mut self) {
        if let Some(staging) = self.staging.take() {
            let ctx = (staging.memory != 0)
                .then(|| backend::get().map(|vk| vk.ctx))
                .flatten();
            recycle_staging(staging, ctx);
        }
    }
}

struct InFlightCopy {
    sem: VkSemaphore,
    point: u64,
    copy: Arc<PendingCopy>,
    _image: Option<Arc<NativeImage>>,
}

#[derive(Default)]
struct StagingPool {
    buffers: Vec<VkBufferAlloc>,
    total_bytes: u64,
}

// SAFETY: Pooled `VkBufferAlloc`s are idle and exclusively owned while inside `STAGING_POOL`.
unsafe impl Send for StagingPool {}

impl StagingPool {
    fn take(&mut self, min_bytes: u64) -> Option<VkBufferAlloc> {
        let max_bytes = min_bytes.saturating_mul(2).max(4096);
        let best = self
            .buffers
            .iter()
            .enumerate()
            .filter(|(_, b)| b.size >= min_bytes && b.size <= max_bytes)
            .min_by_key(|(_, b)| b.size)
            .map(|(idx, _)| idx)?;
        let buf = self.buffers.swap_remove(best);
        self.total_bytes = self.total_bytes.saturating_sub(buf.size);
        Some(buf)
    }

    fn recycle(&mut self, buf: VkBufferAlloc, ctx: Option<&VkContext>) {
        if self.buffers.len() < POOL_MAX_BUFFERS
            && self.total_bytes.saturating_add(buf.size) <= POOL_MAX_BYTES
        {
            self.total_bytes += buf.size;
            self.buffers.push(buf);
        } else if let Some(ctx) = ctx {
            ctx.destroy_buffer_alloc(buf);
        }
    }
}

static TARGET_COUNT: AtomicUsize = AtomicUsize::new(0);
static TARGETS_EVER_REGISTERED: AtomicU64 = AtomicU64::new(0);
static NEXT_TARGET_SEQ: AtomicU64 = AtomicU64::new(1);
static TARGETS: LazyLock<Mutex<HashMap<VkImage, RegisteredTarget>>> = LazyLock::new(Mutex::default);
static UAV_DESCRIPTORS: LazyLock<Mutex<HashMap<[u32; 8], VkImage>>> = LazyLock::new(Mutex::default);
static LOGGED_TARGETS: LazyLock<Mutex<HashSet<LoggedTarget>>> = LazyLock::new(Mutex::default);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LoggedTarget {
    va: u64,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
}
static LAST_REPORT_AT: LazyLock<Mutex<Option<std::time::Instant>>> = LazyLock::new(Mutex::default);

static RECORDED_COUNT: AtomicUsize = AtomicUsize::new(0);
static RECORDED: LazyLock<Mutex<HashMap<VkCommandBuffer, Vec<Arc<PendingCopy>>>>> =
    LazyLock::new(Mutex::default);

static IN_FLIGHT_COUNT: AtomicUsize = AtomicUsize::new(0);
static IN_FLIGHT: LazyLock<Mutex<VecDeque<InFlightCopy>>> = LazyLock::new(Mutex::default);
static DRAIN_LOCK: LazyLock<Mutex<()>> = LazyLock::new(Mutex::default);

static STAGING_POOL: LazyLock<Mutex<StagingPool>> = LazyLock::new(Mutex::default);

static COPIES_RECORDED: AtomicU64 = AtomicU64::new(0);
static COPIES_DRAINED: AtomicU64 = AtomicU64::new(0);
static COPIES_SKIPPED_UNMAPPED: AtomicU64 = AtomicU64::new(0);
static COPIES_DISPATCH_NO_BARRIER: AtomicU64 = AtomicU64::new(0);
static COPIES_CONCURRENT_REEXECS: AtomicU64 = AtomicU64::new(0);
static UAV_RANGES_CUT: AtomicU64 = AtomicU64::new(0);
static POOL_HITS: AtomicU64 = AtomicU64::new(0);
static POOL_MISSES: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn has_targets() -> bool {
    TARGET_COUNT.load(Ordering::Acquire) != 0
}

pub(crate) fn note_uav_range_cut(param: usize, declared: u32, cap: u32) {
    let prev = UAV_RANGES_CUT.fetch_add(1, Ordering::Relaxed);
    if prev == 0 {
        tracing::info!(
            param,
            declared,
            cap,
            "compute UAV descriptor range exceeded readback walk cap; uav ranges cut (#1260 NV08a)"
        );
    }
}

pub(crate) fn report() {
    report_values();
    if TARGETS_EVER_REGISTERED.load(Ordering::Relaxed) == 0 {
        return;
    }
    let now = std::time::Instant::now();
    {
        let mut last = LAST_REPORT_AT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = *last
            && now.duration_since(prev) < std::time::Duration::from_secs(10)
        {
            return;
        }
        *last = Some(now);
    }
    let targets = TARGET_COUNT.load(Ordering::Relaxed);
    let recorded = COPIES_RECORDED.load(Ordering::Relaxed);
    let drained = COPIES_DRAINED.load(Ordering::Relaxed);
    let skipped = COPIES_SKIPPED_UNMAPPED.load(Ordering::Relaxed);
    let dispatch_only = COPIES_DISPATCH_NO_BARRIER.load(Ordering::Relaxed);
    let concurrent_reexecs = COPIES_CONCURRENT_REEXECS.load(Ordering::Relaxed);
    let cut = UAV_RANGES_CUT.load(Ordering::Relaxed);
    let hits = POOL_HITS.load(Ordering::Relaxed);
    let misses = POOL_MISSES.load(Ordering::Relaxed);
    tracing::info!(
        targets,
        copies_recorded = recorded,
        copies_drained = drained,
        copies_skipped_unmapped = skipped,
        copies_only_from_dispatch_marking = dispatch_only,
        concurrent_reexecs,
        uav_ranges_cut = cut,
        pool_hits = hits,
        pool_misses = misses,
        "readback stats: targets={targets} copies_recorded={recorded} copies_drained={drained} copies_skipped_unmapped={skipped} copies only from dispatch marking={dispatch_only} concurrent_reexecs={concurrent_reexecs} uav ranges cut={cut} pool_hits={hits} pool_misses={misses} (#1260 NV08a)"
    );
}

pub(crate) fn register(
    image: &Arc<NativeImage>,
    va: u64,
    room: u64,
    desc: &ResourceDesc,
    layout: ConsoleLinearLayout,
) -> Result<(), &'static str> {
    if va == 0 {
        return Err("target virtual address is null");
    }
    if layout.copy_bytes > room {
        return Err("console-linear footprint exceeds target room");
    }
    if image.effective_usage & VK_IMAGE_USAGE_TRANSFER_SRC_BIT == 0 {
        return Err("target image lacks VK_IMAGE_USAGE_TRANSFER_SRC_BIT");
    }
    let handle = image.image;
    let entry = RegisteredTarget {
        seq: NEXT_TARGET_SEQ.fetch_add(1, Ordering::Relaxed),
        va,
        format: desc.format,
        flags: desc.flags,
        layout,
        image: Arc::downgrade(image),
    };
    {
        let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
        targets.insert(handle, entry);
        TARGET_COUNT.store(targets.len(), Ordering::Release);
    }
    TARGETS_EVER_REGISTERED.fetch_add(1, Ordering::Relaxed);
    let mut logged = LOGGED_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if logged.insert(LoggedTarget { va, width: layout.width, height: layout.height, format: desc.format, flags: desc.flags }) {
        tracing::info!(
            va = format_args!("{va:#x}"),
            width = layout.width,
            height = layout.height,
            format = desc.format,
            flags = format_args!("{:#x}", desc.flags),
            pitch_bytes = layout.pitch_bytes,
            copy_bytes = layout.copy_bytes,
            "registered console-linear readback target on non-binding host (#1260 NV08a)"
        );
    }
    Ok(())
}

fn purge_uav_descriptors(images: &[VkImage]) {
    if images.is_empty() {
        return;
    }
    UAV_DESCRIPTORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|_, v| !images.contains(v));
}

#[inline]
pub(crate) fn unregister(image: VkImage) {
    if image == 0 || TARGET_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let removed = {
        let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
        let had = targets.remove(&image).is_some();
        if had {
            TARGET_COUNT.store(targets.len(), Ordering::Release);
        }
        had
    };
    if removed {
        purge_uav_descriptors(&[image]);
    }
}

pub(crate) fn register_uav_descriptor(words: [u32; 8], image: VkImage) {
    if image == 0 || words.iter().all(|&w| w == 0) {
        return;
    }
    UAV_DESCRIPTORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(words, image);
}

pub(crate) fn image_for_uav_descriptor(words: &[u32; 8]) -> Option<VkImage> {
    if words.iter().all(|&w| w == 0) || TARGET_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    if let Some(&img) = UAV_DESCRIPTORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(words)
        && is_target(img)
    {
        return Some(img);
    }
    // Fallback for raw RADV T# descriptors whose base VA sits in words 0..1.
    let base_va = (u64::from(words[0]) << 8) | (u64::from(words[1] & 0xff) << 40);
    image_at_va(base_va)
}

#[inline]
pub(crate) fn is_target(image: VkImage) -> bool {
    if image == 0 || TARGET_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    TARGETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&image)
}

pub(crate) fn image_at_va(va: u64) -> Option<VkImage> {
    if va == 0 || TARGET_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    let targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    targets
        .iter()
        .filter(|(_, t)| t.va == va && t.image.strong_count() > 0)
        .max_by_key(|(_, t)| t.seq)
        .map(|(&img, _)| img)
}

pub(crate) fn uav_targets() -> Vec<VkImage> {
    if TARGET_COUNT.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    targets
        .iter()
        .filter(|(_, t)| (t.flags & 0x4) != 0 && t.image.strong_count() > 0)
        .map(|(&img, _)| img)
        .collect()
}

fn acquire_staging(ctx: &VkContext, min_bytes: u64) -> Option<VkBufferAlloc> {
    let size = min_bytes.max(4096);
    {
        let mut pool = STAGING_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(buf) = pool.take(size) {
            POOL_HITS.fetch_add(1, Ordering::Relaxed);
            return Some(buf);
        }
    }
    POOL_MISSES.fetch_add(1, Ordering::Relaxed);
    let cached = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
        | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
        | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    let coherent = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    ctx.create_buffer(size, VK_BUFFER_USAGE_TRANSFER_DST_BIT, cached, false)
        .or_else(|_| ctx.create_buffer(size, VK_BUFFER_USAGE_TRANSFER_DST_BIT, coherent, false))
        .ok()
}

fn recycle_staging(buf: VkBufferAlloc, ctx: Option<&VkContext>) {
    STAGING_POOL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .recycle(buf, ctx);
}

pub(crate) fn record_copies_marked_for_cmd(
    vk: &VkBackend,
    cmd: VkCommandBuffer,
    images: &[(VkImage, bool)],
) -> usize {
    if cmd == 0 || images.is_empty() || TARGET_COUNT.load(Ordering::Acquire) == 0 {
        return 0;
    }

    let mut resolved: Vec<(RegisteredTarget, Arc<NativeImage>, bool)> = Vec::new();
    let mut seen: Vec<VkImage> = Vec::with_capacity(images.len());
    let stale: Vec<VkImage> = {
        let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
        let mut stale = Vec::new();
        for &(img, dispatch_only) in images {
            if img == 0 || seen.contains(&img) {
                continue;
            }
            seen.push(img);
            if let Some(t) = targets.get(&img) {
                if let Some(arc) = t.image.upgrade() {
                    resolved.push((t.clone(), arc, dispatch_only));
                } else {
                    stale.push(img);
                }
            }
        }
        for &img in &stale {
            targets.remove(&img);
        }
        TARGET_COUNT.store(targets.len(), Ordering::Release);
        stale
    };
    if !stale.is_empty() {
        purge_uav_descriptors(&stale);
    }
    if resolved.is_empty() {
        return 0;
    }

    let mut pending = Vec::with_capacity(resolved.len());
    let mut live_images = Vec::with_capacity(resolved.len());
    let mut recorded_dispatch_only = 0u64;
    for (target, arc, dispatch_only) in resolved {
        let Some(staging) = acquire_staging(vk.ctx, target.layout.buffer_bytes) else {
            tracing::warn!(
                va = format_args!("{:#x}", target.va),
                bytes = target.layout.buffer_bytes,
                format = target.format,
                "failed to allocate staging buffer for console-linear readback"
            );
            continue;
        };
        if dispatch_only {
            recorded_dispatch_only += 1;
        }
        pending.push(Arc::new(PendingCopy {
            va: target.va,
            layout: target.layout,
            staging: Some(staging),
            image: Arc::downgrade(&arc),
            in_flight: AtomicUsize::new(0),
        }));
        live_images.push(arc);
    }
    if pending.is_empty() {
        return 0;
    }

    record_barrier(
        vk,
        cmd,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
        VK_PIPELINE_STAGE_2_COPY_BIT,
        VK_ACCESS_2_TRANSFER_READ_BIT,
    );

    for (item, img) in pending.iter().zip(&live_images) {
        let region = VkBufferImageCopy {
            buffer_offset: 0,
            buffer_row_length: item.layout.pitch_texels,
            buffer_image_height: item.layout.height,
            image_subresource: VkImageSubresourceLayers {
                aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            },
            image_offset: VkOffset3D { x: 0, y: 0, z: 0 },
            image_extent: VkExtent3D {
                width: item.layout.width,
                height: item.layout.height,
                depth: 1,
            },
        };
        let Some(staging) = item.staging.as_ref() else {
            continue;
        };
        // SAFETY: `cmd` is recording outside a render pass; `img` is alive in
        // `VK_IMAGE_LAYOUT_GENERAL` with `TRANSFER_SRC_BIT`, and `staging.buffer` is at least
        // `item.layout.buffer_bytes` bytes with `TRANSFER_DST_BIT`.
        unsafe {
            (vk.fns.cmd_copy_image_to_buffer)(
                cmd,
                img.image,
                VK_IMAGE_LAYOUT_GENERAL,
                staging.buffer,
                1,
                &region,
            );
        }
    }
    drop(live_images);

    record_barrier(
        vk,
        cmd,
        VK_PIPELINE_STAGE_2_COPY_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_2_HOST_BIT | VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_HOST_READ_BIT,
    );

    let count = pending.len();
    COPIES_RECORDED.fetch_add(count as u64, Ordering::Relaxed);
    if recorded_dispatch_only > 0 {
        let prev = COPIES_DISPATCH_NO_BARRIER.fetch_add(recorded_dispatch_only, Ordering::Relaxed);
        if prev == 0 {
            tracing::info!(
                copies_only_from_dispatch_marking = recorded_dispatch_only,
                "console-linear UAV target readback recorded only from dispatch marking (#1260 NV08a)"
            );
        }
    }
    {
        let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        recorded.entry(cmd).or_default().extend(pending);
        RECORDED_COUNT.store(recorded.len(), Ordering::Release);
    }
    count
}

fn record_barrier(
    vk: &VkBackend,
    cmd: VkCommandBuffer,
    src_stage: u64,
    src_access: u64,
    dst_stage: u64,
    dst_access: u64,
) {
    let mem = VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: src_stage,
        src_access_mask: src_access,
        dst_stage_mask: dst_stage,
        dst_access_mask: dst_access,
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
    // SAFETY: `cmd` is open and outside a render pass; pointers remain valid for this call.
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

pub(crate) fn discard_cmds(cmds: &[VkCommandBuffer]) {
    discard_values(cmds);
    if cmds.is_empty() || RECORDED_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let taken: Vec<Arc<PendingCopy>> = {
        let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        let out = cmds
            .iter()
            .filter_map(|c| recorded.remove(c))
            .flatten()
            .collect();
        RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        out
    };
    drop(taken);
}

pub(crate) fn recorded_on(cmds: &[VkCommandBuffer]) -> bool {
    if values_recorded_on(cmds) {
        return true;
    }
    if cmds.is_empty() || RECORDED_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    cmds.iter().any(|c| recorded.contains_key(c))
}

pub(crate) fn on_submitted(cmds: &[VkCommandBuffer], point: (VkSemaphore, u64)) {
    values_submitted(cmds, point);
    if cmds.is_empty() || RECORDED_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut queued: Vec<Arc<PendingCopy>> = Vec::new();
    let mut overlapped_cmds: Vec<VkCommandBuffer> = Vec::new();
    {
        let recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        for &c in cmds {
            if let Some(copies) = recorded.get(&c) {
                let mut overlap = false;
                for copy in copies {
                    if copy.in_flight.fetch_add(1, Ordering::AcqRel) > 0 {
                        overlap = true;
                    }
                    queued.push(Arc::clone(copy));
                }
                if overlap {
                    overlapped_cmds.push(c);
                }
            }
        }
    }
    if !overlapped_cmds.is_empty() {
        let prev = COPIES_CONCURRENT_REEXECS.fetch_add(overlapped_cmds.len() as u64, Ordering::Relaxed);
        if prev == 0 {
            tracing::warn!(
                cmd = format_args!("{:#x}", overlapped_cmds[0]),
                point = point.1,
                "command list with readback copies re-executed while an earlier execution has not drained, sharing one staging buffer (#1833)"
            );
        }
    }
    if queued.is_empty() {
        return;
    }
    let added = queued.len();
    let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    for copy in queued {
        let image = copy.image.upgrade();
        in_flight.push_back(InFlightCopy {
            sem: point.0,
            point: point.1,
            copy,
            _image: image,
        });
    }
    IN_FLIGHT_COUNT.fetch_add(added, Ordering::Release);
}

fn copy_linear_rows(src: &[u8], dst: &mut [u8], layout: ConsoleLinearLayout) {
    let row_bytes = layout.width as usize * layout.element_bytes as usize;
    let pitch = layout.pitch_bytes as usize;
    let height = layout.height as usize;
    if row_bytes == pitch {
        let total = height * pitch;
        dst[..total].copy_from_slice(&src[..total]);
        return;
    }
    for y in 0..height {
        let off = y * pitch;
        dst[off..off + row_bytes].copy_from_slice(&src[off..off + row_bytes]);
    }
}

fn write_to_title_ram(va: u64, layout: ConsoleLinearLayout, src: &[u8]) -> bool {
    let total = layout.copy_bytes as usize;
    let Ok(pinned) = pengvin_linux::mem::pin(va as usize, total, pengvin_linux::mem::Access::ReadWrite) else {
        return false;
    };
    // SAFETY: the pin holds `[va, va + total)` mapped read-write until it drops, and
    // `copy_linear_rows` writes only the exact console-linear pixel rows within `total` bytes.
    let dst = unsafe { std::slice::from_raw_parts_mut(va as *mut u8, total) };
    copy_linear_rows(src, dst, layout);
    drop(pinned);
    true
}

#[inline]
pub(crate) fn drain_completed() {
    if IN_FLIGHT_COUNT.load(Ordering::Acquire) == 0 && VALUES_IN_FLIGHT_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(vk) = backend::get() else {
        return;
    };
    drain_values_with(|sem, target| vk.semaphore_value(sem) >= target, store_in_title_ram);
    if IN_FLIGHT_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    drain_with(
        |sem, target| vk.semaphore_value(sem) >= target,
        write_to_title_ram,
    );
}

/// preserving per-VA submission order: if an earlier submission for `va` is still in flight, later
/// submissions for the same `va` stay in `remaining` so older GPU writes can never overwrite newer
/// ones.
fn partition_ready<T>(
    queue: &mut VecDeque<(u64, VkSemaphore, u64, T)>,
    mut reached: impl FnMut(VkSemaphore, u64) -> bool,
) -> Vec<T> {
    let mut ready = Vec::new();
    let mut remaining = VecDeque::with_capacity(queue.len());
    let mut blocked_vas = HashSet::new();
    while let Some((va, sem, point, payload)) = queue.pop_front() {
        if !blocked_vas.contains(&va) && reached(sem, point) {
            ready.push(payload);
        } else {
            blocked_vas.insert(va);
            remaining.push_back((va, sem, point, payload));
        }
    }
    *queue = remaining;
    ready
}

type HeldCopy = (Arc<PendingCopy>, Option<Arc<NativeImage>>);

fn drain_with(
    mut reached: impl FnMut(VkSemaphore, u64) -> bool,
    mut write_rows: impl FnMut(u64, ConsoleLinearLayout, &[u8]) -> bool,
) -> usize {
    let _serial = DRAIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let completed: Vec<HeldCopy> = {
        let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let mut keyed: VecDeque<(u64, VkSemaphore, u64, HeldCopy)> = in_flight
            .drain(..)
            .map(|item| (item.copy.va, item.sem, item.point, (item.copy, item._image)))
            .collect();
        let ready = partition_ready(&mut keyed, &mut reached);
        for (_, sem, point, (copy, image)) in keyed {
            in_flight.push_back(InFlightCopy { sem, point, copy, _image: image });
        }
        // Keep `IN_FLIGHT_COUNT` elevated until all ready rows have been written into title RAM
        // below so a concurrent caller of `drain_completed()` cannot take the zero fast-path and
        // return while this thread is still copying rows (#1260 NV08a).
        ready
    };

    let completed_len = completed.len();
    let mut drained = 0usize;
    for (item, _image) in completed {
        if let Some(staging) = item.staging.as_ref()
            && !staging.mapped.is_null()
            && staging.size >= item.layout.copy_bytes
        {
            let len = item.layout.copy_bytes as usize;
            // SAFETY: the GPU timeline semaphore reached `point` with a COPY->HOST barrier and
            // `staging` is host-coherent and mapped for `staging.size` bytes.
            let src = unsafe { std::slice::from_raw_parts(staging.mapped, len) };
            if write_rows(item.va, item.layout, src) {
                COPIES_DRAINED.fetch_add(1, Ordering::Relaxed);
                drained += 1;
            } else {
                COPIES_SKIPPED_UNMAPPED.fetch_add(1, Ordering::Relaxed);
            }
        }
        item.in_flight.fetch_sub(1, Ordering::AcqRel);
        drop(item);
        drop(_image);
    }
    if completed_len > 0 {
        IN_FLIGHT_COUNT.fetch_sub(completed_len, Ordering::Release);
    }
    drained
}

// What the title has the card write as a value into its memory (markers, the card's clock, query answers) on hosts whose card writes never reach title RAM: one copy per merged range at Close, stored at the title addresses once the submission's point is reached, before any fence of it is published.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ValueSpan {
    va: u64,
    offset: u64,
    len: u64,
}

struct PendingValues {
    spans: Vec<ValueSpan>,
    staging: Option<VkBufferAlloc>,
    submitted: AtomicBool,
    in_flight: AtomicUsize,
}

// SAFETY: as `PendingCopy`: the mapped staging is immutable while shared via `Arc`, read on the
// CPU only after a submission's timeline point is reached (serialized by `DRAIN_LOCK`), and
// recycled/destroyed only in `Drop` when the last `Arc` is gone.
unsafe impl Send for PendingValues {}
unsafe impl Sync for PendingValues {}

impl Drop for PendingValues {
    fn drop(&mut self) {
        if let Some(staging) = self.staging.take() {
            let ctx = (staging.memory != 0)
                .then(|| backend::get().map(|vk| vk.ctx))
                .flatten();
            recycle_values_staging(staging, ctx);
        }
    }
}

struct InFlightValues {
    sem: VkSemaphore,
    point: u64,
    values: Arc<PendingValues>,
}

static VALUES_RECORDED_COUNT: AtomicUsize = AtomicUsize::new(0);
static VALUES_RECORDED: LazyLock<Mutex<HashMap<VkCommandBuffer, Vec<Arc<PendingValues>>>>> =
    LazyLock::new(Mutex::default);
static VALUES_IN_FLIGHT_COUNT: AtomicUsize = AtomicUsize::new(0);
static VALUES_IN_FLIGHT: LazyLock<Mutex<VecDeque<InFlightValues>>> = LazyLock::new(Mutex::default);
static VALUES_POOL: LazyLock<Mutex<StagingPool>> = LazyLock::new(Mutex::default);
static VALUE_SPANS_RECORDED: AtomicU64 = AtomicU64::new(0);
static VALUE_SPANS_STORED: AtomicU64 = AtomicU64::new(0);
static VALUE_SPANS_UNSTORED: AtomicU64 = AtomicU64::new(0);
static VALUE_SPANS_DISCARDED: AtomicU64 = AtomicU64::new(0);
static VALUE_STAGING_FAILED: AtomicU64 = AtomicU64::new(0);
static VALUE_CONCURRENT_REEXECS: AtomicU64 = AtomicU64::new(0);
static VALUES_LAST_REPORT_AT: LazyLock<Mutex<Option<std::time::Instant>>> = LazyLock::new(Mutex::default);

#[inline]
pub(crate) fn values_copied() -> bool {
    static COPIED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&copied) = COPIED.get() {
        return copied;
    }
    let Some(vk) = backend::get() else {
        return false;
    };
    *COPIED.get_or_init(|| {
        let copied = !vk.ctx.host().provider.shows_device_memory;
        if copied {
            tracing::info!("value writes (markers, the card's clock, query answers) are copied back and stored in title RAM when their submission has run: this host does not show the card's memory at the title's addresses (#1592 D16)");
        }
        copied
    })
}

fn merge_value_ranges(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut sorted: Vec<(u64, u64)> = ranges.iter().copied().filter(|&(va, len)| va != 0 && len != 0).collect();
    sorted.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(sorted.len());
    for (va, len) in sorted {
        let end = va.saturating_add(len);
        if let Some(last) = merged.last_mut()
            && va <= last.0 + last.1
        {
            last.1 = last.1.max(end - last.0);
            continue;
        }
        merged.push((va, end - va));
    }
    merged
}

fn value_spans(merged: &[(u64, u64)]) -> (Vec<ValueSpan>, u64) {
    let mut offset = 0u64;
    let spans = merged
        .iter()
        .map(|&(va, len)| {
            let span = ValueSpan { va, offset, len };
            offset += len.next_multiple_of(8);
            span
        })
        .collect();
    (spans, offset)
}

fn acquire_values_staging(ctx: &VkContext, min_bytes: u64) -> Option<VkBufferAlloc> {
    let size = min_bytes.max(4096);
    if let Some(buf) = VALUES_POOL.lock().unwrap_or_else(|e| e.into_inner()).take(size) {
        return Some(buf);
    }
    let cached = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
        | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
        | VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
    let coherent = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let buf = ctx
        .create_buffer(size, VK_BUFFER_USAGE_TRANSFER_DST_BIT, cached, true)
        .or_else(|_| ctx.create_buffer(size, VK_BUFFER_USAGE_TRANSFER_DST_BIT, coherent, true))
        .ok()?;
    if buf.device_address == 0 || buf.mapped.is_null() {
        ctx.destroy_buffer_alloc(buf);
        return None;
    }
    Some(buf)
}

fn recycle_values_staging(buf: VkBufferAlloc, ctx: Option<&VkContext>) {
    VALUES_POOL.lock().unwrap_or_else(|e| e.into_inner()).recycle(buf, ctx);
}

pub(crate) fn record_values_for_cmd(vk: &VkBackend, cmd: VkCommandBuffer, ranges: &[(u64, u64)]) -> usize {
    if cmd == 0 || ranges.is_empty() {
        return 0;
    }
    let merged = merge_value_ranges(ranges);
    if merged.is_empty() {
        return 0;
    }
    let (spans, bytes) = value_spans(&merged);
    let Some(staging) = acquire_values_staging(vk.ctx, bytes) else {
        if VALUE_STAGING_FAILED.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::warn!(bytes, spans = spans.len(), "no staging for value writes: this list's markers, clock and query answers do not reach title RAM (#1592 D16)");
        }
        return 0;
    };
    record_barrier(
        vk,
        cmd,
        VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_MEMORY_WRITE_BIT,
        VK_PIPELINE_STAGE_2_COPY_BIT,
        VK_ACCESS_2_TRANSFER_READ_BIT,
    );
    let regions: Vec<VkDeviceMemoryCopy> = spans
        .iter()
        .map(|span| VkDeviceMemoryCopy {
            s_type: VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR,
            p_next: std::ptr::null(),
            src: VkDeviceAddressRange { address: crate::um::to_gpu_va(span.va), size: span.len },
            src_flags: TITLE_ADDRESS,
            dst: VkDeviceAddressRange { address: staging.device_address + span.offset, size: span.len },
            dst_flags: 0,
        })
        .collect();
    let info = VkCopyDeviceMemoryInfo {
        s_type: VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR,
        p_next: std::ptr::null(),
        region_count: regions.len() as u32,
        regions: regions.as_ptr(),
    };
    // SAFETY: `cmd` is recording outside rendering; every source is a title range the list wrote,
    // and every destination lies inside `staging` (`value_spans` sized it).
    unsafe { (vk.fns.cmd_copy_memory)(cmd, &info) };
    record_barrier(
        vk,
        cmd,
        VK_PIPELINE_STAGE_2_COPY_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_2_HOST_BIT | VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        VK_ACCESS_2_HOST_READ_BIT,
    );
    let count = spans.len();
    VALUE_SPANS_RECORDED.fetch_add(count as u64, Ordering::Relaxed);
    let mut recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    recorded.entry(cmd).or_default().push(Arc::new(PendingValues {
        spans,
        staging: Some(staging),
        submitted: AtomicBool::new(false),
        in_flight: AtomicUsize::new(0),
    }));
    VALUES_RECORDED_COUNT.store(recorded.len(), Ordering::Release);
    count
}

fn take_recorded_values(cmds: &[VkCommandBuffer]) -> Vec<Arc<PendingValues>> {
    if cmds.is_empty() || VALUES_RECORDED_COUNT.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    let taken = cmds.iter().filter_map(|c| recorded.remove(c)).flatten().collect();
    VALUES_RECORDED_COUNT.store(recorded.len(), Ordering::Release);
    taken
}

fn discard_values(cmds: &[VkCommandBuffer]) {
    let taken = take_recorded_values(cmds);
    if taken.is_empty() {
        return;
    }
    for values in taken {
        if !values.submitted.load(Ordering::Relaxed) {
            VALUE_SPANS_DISCARDED.fetch_add(values.spans.len() as u64, Ordering::Relaxed);
        }
        drop(values);
    }
}

fn values_recorded_on(cmds: &[VkCommandBuffer]) -> bool {
    if cmds.is_empty() || VALUES_RECORDED_COUNT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    cmds.iter().any(|c| recorded.contains_key(c))
}

fn values_submitted(cmds: &[VkCommandBuffer], point: (VkSemaphore, u64)) {
    if cmds.is_empty() || VALUES_RECORDED_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut queued: Vec<Arc<PendingValues>> = Vec::new();
    let mut overlapped_cmds: Vec<VkCommandBuffer> = Vec::new();
    {
        let recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        for &c in cmds {
            if let Some(batches) = recorded.get(&c) {
                let mut overlap = false;
                for values in batches {
                    values.submitted.store(true, Ordering::Relaxed);
                    if values.in_flight.fetch_add(1, Ordering::AcqRel) > 0 {
                        overlap = true;
                    }
                    queued.push(Arc::clone(values));
                }
                if overlap {
                    overlapped_cmds.push(c);
                }
            }
        }
    }
    if !overlapped_cmds.is_empty() {
        let prev = VALUE_CONCURRENT_REEXECS.fetch_add(overlapped_cmds.len() as u64, Ordering::Relaxed);
        if prev == 0 {
            tracing::warn!(
                cmd = format_args!("{:#x}", overlapped_cmds[0]),
                point = point.1,
                "command list with value writes re-executed while an earlier execution has not drained, sharing one staging buffer (#1833)"
            );
        }
    }
    if queued.is_empty() {
        return;
    }
    let added = queued.len();
    let mut in_flight = VALUES_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    for values in queued {
        in_flight.push_back(InFlightValues { sem: point.0, point: point.1, values });
    }
    VALUES_IN_FLIGHT_COUNT.fetch_add(added, Ordering::SeqCst);
}

pub(crate) fn values_in_flight() -> bool {
    VALUES_IN_FLIGHT_COUNT.load(Ordering::SeqCst) != 0
}

fn store_in_title_ram(va: u64, src: &[u8]) -> bool {
    let Some(provider) = backend::get().and_then(|vk| vk.ctx.title_provider().ok()) else {
        return false;
    };
    match provider.card_wrote(va, src) {
        Ok(stored) => stored == src.len() as u64,
        Err(result) => {
            static SEEN: std::sync::Once = std::sync::Once::new();
            SEEN.call_once(|| tracing::warn!(result, va = format_args!("{va:#x}"), "a value the card wrote could not be stored in title RAM (#1592 D16)"));
            false
        }
    }
}

/// Stores every in-flight value batch whose point is reached, in submission order: a batch with a
/// span that overlaps one of an earlier batch still in flight waits for it, so an older value never
/// lands over a newer one.
fn drain_values_with(
    mut reached: impl FnMut(VkSemaphore, u64) -> bool,
    mut store: impl FnMut(u64, &[u8]) -> bool,
) -> usize {
    if VALUES_IN_FLIGHT_COUNT.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let _serial = DRAIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ready: Vec<Arc<PendingValues>> = {
        let mut in_flight = VALUES_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let mut blocked: Vec<(u64, u64)> = Vec::new();
        let mut ready = Vec::new();
        let mut remaining = VecDeque::with_capacity(in_flight.len());
        while let Some(item) = in_flight.pop_front() {
            let overlaps = item.values.spans.iter().any(|s| {
                blocked.iter().any(|&(va, end)| s.va < end && va < s.va.saturating_add(s.len))
            });
            if !overlaps && reached(item.sem, item.point) {
                ready.push(item.values);
            } else {
                blocked.extend(item.values.spans.iter().map(|s| (s.va, s.va.saturating_add(s.len))));
                remaining.push_back(item);
            }
        }
        *in_flight = remaining;
        ready
    };
    let ready_len = ready.len();
    let mut stored = 0;
    for values in ready {
        if let Some(staging) = values.staging.as_ref()
            && !staging.mapped.is_null()
        {
            for span in &values.spans {
                // SAFETY: the point is reached past a COPY->HOST barrier, and `staging` is mapped
                // and holds every span (`value_spans` sized it).
                let src = unsafe {
                    std::slice::from_raw_parts(staging.mapped.add(span.offset as usize), span.len as usize)
                };
                if store(span.va, src) {
                    VALUE_SPANS_STORED.fetch_add(1, Ordering::Relaxed);
                    stored += 1;
                } else {
                    VALUE_SPANS_UNSTORED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        values.in_flight.fetch_sub(1, Ordering::AcqRel);
        drop(values);
    }
    if ready_len > 0 {
        VALUES_IN_FLIGHT_COUNT.fetch_sub(ready_len, Ordering::Release);
    }
    stored
}

fn report_values() {
    let recorded = VALUE_SPANS_RECORDED.load(Ordering::Relaxed);
    if recorded == 0 {
        return;
    }
    let now = std::time::Instant::now();
    {
        let mut last = VALUES_LAST_REPORT_AT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = *last
            && now.duration_since(prev) < std::time::Duration::from_secs(10)
        {
            return;
        }
        *last = Some(now);
    }
    let stored = VALUE_SPANS_STORED.load(Ordering::Relaxed);
    let unstored = VALUE_SPANS_UNSTORED.load(Ordering::Relaxed);
    let discarded = VALUE_SPANS_DISCARDED.load(Ordering::Relaxed);
    let staging_failed = VALUE_STAGING_FAILED.load(Ordering::Relaxed);
    let concurrent_reexecs = VALUE_CONCURRENT_REEXECS.load(Ordering::Relaxed);
    tracing::info!(
        recorded,
        stored,
        unstored,
        discarded,
        staging_failed,
        concurrent_reexecs,
        "value writes stored in title RAM: recorded={recorded} stored={stored} unstored={unstored} discarded={discarded} staging_failed={staging_failed} concurrent_reexecs={concurrent_reexecs}; the rest are in flight (#1592 D16)"
    );
}

#[cfg(test)]
pub(crate) fn record_synthetic_for_test(
    cmd: VkCommandBuffer,
    copy_va: u64,
    copy_id: u64,
    copy_mapped: *mut u8,
    val_va: u64,
    val_id: u64,
    val_mapped: *mut u8,
) {
    let layout = ConsoleLinearLayout {
        width: 1,
        height: 1,
        element_bytes: 4,
        pitch_texels: 1,
        pitch_bytes: 4,
        copy_bytes: 4,
        buffer_bytes: 16,
    };
    {
        let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        recorded.insert(
            cmd,
            vec![Arc::new(PendingCopy {
                va: copy_va,
                layout,
                staging: Some(VkBufferAlloc {
                    buffer: copy_id,
                    memory: 0,
                    size: 16,
                    mapped: copy_mapped,
                    device_address: 0,
                }),
                image: Weak::new(),
                in_flight: AtomicUsize::new(0),
            })],
        );
        RECORDED_COUNT.store(recorded.len(), Ordering::Release);
    }
    {
        let mut recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
        recorded.insert(
            cmd,
            vec![Arc::new(PendingValues {
                spans: vec![ValueSpan { va: val_va, offset: 0, len: 4 }],
                staging: Some(VkBufferAlloc {
                    buffer: val_id,
                    memory: 0,
                    size: 16,
                    mapped: val_mapped,
                    device_address: 0,
                }),
                submitted: AtomicBool::new(false),
                in_flight: AtomicUsize::new(0),
            })],
        );
        VALUES_RECORDED_COUNT.store(recorded.len(), Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) fn pooled_counts_for_test(copy_id: u64, val_id: u64) -> (usize, usize) {
    let c = STAGING_POOL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .buffers
        .iter()
        .filter(|b| b.buffer == copy_id)
        .count();
    let v = VALUES_POOL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .buffers
        .iter()
        .filter(|b| b.buffer == val_id)
        .count();
    (c, v)
}

#[cfg(test)]
type Written = (u64, Vec<u8>);

#[cfg(test)]
pub(crate) fn drain_for_test(
    sem: VkSemaphore,
    point: u64,
) -> (Vec<Written>, Vec<Written>) {
    let mut copies = Vec::new();
    let mut vals = Vec::new();
    drain_with(
        |s, p| s == sem && p <= point,
        |va, _, src| {
            copies.push((va, src.to_vec()));
            true
        },
    );
    drain_values_with(
        |s, p| s == sem && p <= point,
        |va, src| {
            vals.push((va, src.to_vec()));
            true
        },
    );
    (copies, vals)
}

#[cfg(test)]
pub(crate) fn purge_pooled_for_test(copy_id: u64, val_id: u64) {
    let mut sp = STAGING_POOL.lock().unwrap_or_else(|e| e.into_inner());
    sp.buffers.retain(|b| b.buffer != copy_id);
    sp.total_bytes = sp.buffers.iter().map(|b| b.size).sum();
    drop(sp);
    let mut vp = VALUES_POOL.lock().unwrap_or_else(|e| e.into_inner());
    vp.buffers.retain(|b| b.buffer != val_id);
    vp.total_bytes = vp.buffers.iter().map(|b| b.size).sum();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linear_desc(width: u64, height: u32, format: u32, flags: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array_size: 1,
            mip_levels: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 1,
            flags,
        }
    }

    #[test]
    fn console_linear_layout_computes_tight_and_padded_pitch() {
        let ocean = linear_desc(256, 256, 41, 0x5);
        let l = crate::resource::console_linear_layout(&ocean).expect("256x256 R32_FLOAT linear");
        assert_eq!(l.width, 256);
        assert_eq!(l.height, 256);
        assert_eq!(l.element_bytes, 4);
        assert_eq!(l.pitch_texels, 256);
        assert_eq!(l.pitch_bytes, 1024);
        assert_eq!(l.copy_bytes, 256 * 1024);
        assert_eq!(l.buffer_bytes, 256 * 1024);

        let narrow = linear_desc(17, 8, 41, 0x1);
        let l2 = crate::resource::console_linear_layout(&narrow).expect("17x8 R32_FLOAT linear");
        assert_eq!(l2.width, 17);
        assert_eq!(l2.height, 8);
        assert_eq!(l2.element_bytes, 4);
        assert!(l2.pitch_bytes >= 17 * 4);
        assert_eq!(l2.pitch_bytes, u64::from(l2.pitch_texels) * 4);
        assert_eq!(l2.copy_bytes, 7 * l2.pitch_bytes + 17 * 4);
        assert_eq!(l2.buffer_bytes, 8 * l2.pitch_bytes);

        assert!(crate::resource::console_linear_layout(&linear_desc(256, 256, 41, 0x2)).is_none());
        assert!(crate::resource::console_linear_layout(&linear_desc(256, 256, 41, 0x0)).is_none());
    }

    #[test]
    fn copy_linear_rows_respects_padded_pitch_and_leaves_padding_intact() {
        let layout = ConsoleLinearLayout {
            width: 3,
            height: 2,
            element_bytes: 4,
            pitch_texels: 8,
            pitch_bytes: 32,
            copy_bytes: 32 + 12,
            buffer_bytes: 64,
        };
        let mut src = vec![0u8; 64];
        for y in 0..2usize {
            for x in 0..3usize {
                let v = ((y as u32 + 1) * 100 + x as u32).to_le_bytes();
                src[y * 32 + x * 4..y * 32 + x * 4 + 4].copy_from_slice(&v);
            }
        }
        let mut dst = vec![0xAAu8; layout.copy_bytes as usize];
        copy_linear_rows(&src, &mut dst, layout);

        for y in 0..2usize {
            for x in 0..3usize {
                let got =
                    u32::from_le_bytes(dst[y * 32 + x * 4..y * 32 + x * 4 + 4].try_into().unwrap());
                assert_eq!(got, (y as u32 + 1) * 100 + x as u32);
            }
        }
        assert!(
            dst[12..32].iter().all(|&b| b == 0xAA),
            "row-0 padding past width*element_bytes must stay untouched"
        );
    }

    #[test]
    fn partition_ready_preserves_per_va_fifo_when_older_write_is_pending() {
        let mut q = VecDeque::from([
            (0x1000, 1, 10, "va1_old"),
            (0x1000, 2, 1, "va1_new"),
            (0x2000, 2, 1, "va2_ready"),
        ]);
        let ready1 = partition_ready(&mut q, |sem, pt| sem == 2 && pt <= 1);
        assert_eq!(ready1, vec!["va2_ready"]);
        assert_eq!(q.len(), 2);

        let ready2 = partition_ready(&mut q, |_, _| true);
        assert_eq!(ready2, vec!["va1_old", "va1_new"]);
        assert!(q.is_empty());
    }

    #[test]
    fn drain_keeps_in_flight_count_nonzero_until_rows_are_written() {
        use std::sync::mpsc;
        use std::time::Duration;

        let layout = ConsoleLinearLayout {
            width: 4,
            height: 2,
            element_bytes: 4,
            pitch_texels: 64,
            pitch_bytes: 256,
            copy_bytes: 256 + 16,
            buffer_bytes: 512,
        };
        let mut src_buf = vec![0x5Au8; layout.buffer_bytes as usize];
        let src_ptr = src_buf.as_mut_ptr();
        let staging = VkBufferAlloc {
            buffer: 0,
            memory: 0,
            size: layout.buffer_bytes,
            mapped: src_ptr,
            device_address: 0,
        };
        let test_va = 0x7777_0000u64;
        {
            let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            in_flight.push_back(InFlightCopy {
                sem: 42,
                point: 1,
                copy: Arc::new(PendingCopy {
                    va: test_va,
                    layout,
                    staging: Some(staging),
                    image: Weak::new(),
                    in_flight: AtomicUsize::new(1),
                }),
                _image: None,
            });
            IN_FLIGHT_COUNT.fetch_add(1, Ordering::Release);
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (written_tx, written_rx) = mpsc::channel();
        let rows_written = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote = Arc::clone(&rows_written);
        let t1 = std::thread::spawn(move || {
            drain_with(
                |sem, pt| sem == 42 && pt == 1,
                |va, l, src| {
                    assert_eq!(va, test_va);
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    let mut dst = vec![0xCCu8; l.copy_bytes as usize];
                    copy_linear_rows(src, &mut dst, l);
                    wrote.store(true, Ordering::SeqCst);
                    written_tx.send(dst).unwrap();
                    true
                },
            )
        });

        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            IN_FLIGHT_COUNT.load(Ordering::Acquire) > 0,
            "IN_FLIGHT_COUNT dropped to 0 before rows finished writing"
        );

        assert!(
            matches!(DRAIN_LOCK.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
            "a second drain could pass while the first is still writing rows"
        );
        let (t2_done_tx, t2_done_rx) = mpsc::channel();
        let t2 = std::thread::spawn(move || {
            if IN_FLIGHT_COUNT.load(Ordering::Acquire) != 0 {
                drain_with(|_, _| false, |_, _, _| false);
            }
            t2_done_tx.send(rows_written.load(Ordering::SeqCst)).unwrap();
        });

        release_tx.send(()).unwrap();
        let dst = written_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(t1.join().unwrap(), 1);
        assert!(
            t2_done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "second thread returned before first thread finished writing rows"
        );
        t2.join().unwrap();

        assert!(dst[..16].iter().all(|&b| b == 0x5A));
        assert!(dst[16..256].iter().all(|&b| b == 0xCC));
        assert!(dst[256..272].iter().all(|&b| b == 0x5A));

        let mut pool = STAGING_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.buffers.retain(|b| b.buffer != 0);
        pool.total_bytes = pool.buffers.iter().map(|b| b.size).sum();
        drop(src_buf);
    }

    #[test]
    fn discard_cmds_recycles_recorded_staging_buffers() {
        let cmd = 0xDEAD_BEEFusize;
        let layout = ConsoleLinearLayout {
            width: 4,
            height: 2,
            element_bytes: 4,
            pitch_texels: 64,
            pitch_bytes: 256,
            copy_bytes: 272,
            buffer_bytes: 512,
        };
        let staging = VkBufferAlloc {
            buffer: 0x1234,
            memory: 0,
            size: 512,
            mapped: std::ptr::null_mut(),
            device_address: 0,
        };
        {
            let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                cmd,
                vec![Arc::new(PendingCopy {
                    va: 0x8888_0000,
                    layout,
                    staging: Some(staging),
                    image: Weak::new(),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }
        discard_cmds(&[cmd]);
        assert!(
            !RECORDED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&cmd),
            "discard_cmds must remove recorded entry"
        );
        let mut pool = STAGING_POOL.lock().unwrap_or_else(|e| e.into_inner());
        let found = pool.buffers.iter().any(|b| b.buffer == 0x1234);
        assert!(
            found,
            "discard_cmds must recycle staging buffer into STAGING_POOL"
        );
        pool.buffers.retain(|b| b.buffer != 0x1234);
        pool.total_bytes = pool.buffers.iter().map(|b| b.size).sum();
    }

    #[test]
    fn recorded_on_names_only_the_lists_with_a_recorded_readback() {
        let (with, without) = (0xFEED_0001usize, 0xFEED_0002usize);
        let layout = ConsoleLinearLayout {
            width: 4,
            height: 2,
            element_bytes: 4,
            pitch_texels: 64,
            pitch_bytes: 256,
            copy_bytes: 272,
            buffer_bytes: 512,
        };
        let staging = VkBufferAlloc {
            buffer: 0x4321,
            memory: 0,
            size: 512,
            mapped: std::ptr::null_mut(),
            device_address: 0,
        };
        {
            let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                with,
                vec![Arc::new(PendingCopy {
                    va: 0x7777_0000,
                    layout,
                    staging: Some(staging),
                    image: Weak::new(),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }
        assert!(
            recorded_on(&[without, with]),
            "one list of two has a readback"
        );
        assert!(!recorded_on(&[without]), "a list with none");
        assert!(!recorded_on(&[]));
        discard_cmds(&[with]);
        assert!(
            !recorded_on(&[with]),
            "once discarded or submitted it is no longer recorded"
        );
        let mut pool = STAGING_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.buffers.retain(|b| b.buffer != 0x4321);
        pool.total_bytes = pool.buffers.iter().map(|b| b.size).sum();
    }

    #[test]
    fn value_ranges_merge_where_they_touch_and_get_8_byte_aligned_places_in_one_staging() {
        let merged = merge_value_ranges(&[(0x200, 8), (0x100, 4), (0, 4), (0x104, 4), (0x1fc, 8), (0x300, 0)]);
        assert_eq!(merged, [(0x100, 8), (0x1fc, 0xc)]);
        let (spans, bytes) = value_spans(&merged);
        assert_eq!(
            spans,
            [ValueSpan { va: 0x100, offset: 0, len: 8 }, ValueSpan { va: 0x1fc, offset: 8, len: 0xc }]
        );
        assert_eq!(bytes, 24);
    }

    #[test]
    fn values_are_stored_once_their_point_is_reached_and_never_an_older_over_a_newer() {
        let (x, y) = (0x5151_0000u64, 0x5151_1000u64);
        let mut a = vec![1u8; 8];
        let mut b = vec![2u8; 8];
        let mut c = vec![3u8; 8];
        let staging = |id: u64, bytes: &mut Vec<u8>| VkBufferAlloc {
            buffer: id,
            memory: 0,
            size: 8,
            mapped: bytes.as_mut_ptr(),
            device_address: 0,
        };
        let batch = |va, staging| {
            Arc::new(PendingValues {
                spans: vec![ValueSpan { va, offset: 0, len: 4 }],
                staging: Some(staging),
                submitted: AtomicBool::new(true),
                in_flight: AtomicUsize::new(1),
            })
        };
        {
            let mut in_flight = VALUES_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            in_flight.push_back(InFlightValues { sem: 0x51, point: 1, values: batch(x, staging(0x5151_0001, &mut a)) });
            in_flight.push_back(InFlightValues { sem: 0x51, point: 2, values: batch(x, staging(0x5151_0002, &mut b)) });
            in_flight.push_back(InFlightValues { sem: 0x52, point: 1, values: batch(y, staging(0x5151_0003, &mut c)) });
            VALUES_IN_FLIGHT_COUNT.fetch_add(3, Ordering::Release);
        }
        let mut stores = Vec::new();
        let stored = drain_values_with(
            |sem, point| (sem, point) == (0x51, 2) || sem == 0x52,
            |va, src| {
                stores.push((va, src.to_vec()));
                true
            },
        );
        assert_eq!(stored, 1);
        assert_eq!(stores, [(y, vec![3; 4])]);
        stores.clear();
        let stored = drain_values_with(
            |sem, _| sem == 0x51,
            |va, src| {
                stores.push((va, src.to_vec()));
                true
            },
        );
        assert_eq!(stored, 2);
        assert_eq!(stores, [(x, vec![1; 4]), (x, vec![2; 4])], "submission order at one address");
        assert!(VALUES_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).iter().all(|v| v.sem != 0x51 && v.sem != 0x52));
        let mut pool = VALUES_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.buffers.retain(|b| b.buffer >> 16 != 0x5151);
        pool.total_bytes = pool.buffers.iter().map(|b| b.size).sum();
        drop((a, b, c));
    }

    #[test]
    fn a_list_s_values_ride_its_submission_or_go_with_it_when_it_is_discarded() {
        let (sent, dropped) = (0xFEED_0101usize, 0xFEED_0102usize);
        let staging = |id| VkBufferAlloc { buffer: id, memory: 0, size: 4096, mapped: std::ptr::null_mut(), device_address: 0 };
        {
            let mut recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            for (cmd, id) in [(sent, 0x5252_0001), (dropped, 0x5252_0002)] {
                recorded.insert(
                    cmd,
                    vec![Arc::new(PendingValues {
                        spans: vec![ValueSpan { va: 0x5252_0000, offset: 0, len: 4 }],
                        staging: Some(staging(id)),
                        submitted: AtomicBool::new(false),
                        in_flight: AtomicUsize::new(0),
                    })],
                );
            }
            VALUES_RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }
        assert!(values_recorded_on(&[0xFEED_0103, sent]));
        assert!(recorded_on(&[dropped]), "a list with values recorded rides no fence");
        discard_values(&[dropped]);
        assert!(!values_recorded_on(&[dropped]));
        values_submitted(&[sent], (0x53, 9));
        assert!(values_recorded_on(&[sent]));
        let taken: Vec<InFlightValues> = {
            let mut in_flight = VALUES_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
            let (ours, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *in_flight).into_iter().partition(|v| v.sem == 0x53);
            *in_flight = rest.into();
            ours
        };
        VALUES_IN_FLIGHT_COUNT.fetch_sub(taken.len(), Ordering::Release);
        assert_eq!(taken.len(), 1);
        assert_eq!(
            (taken[0].point, taken[0].values.staging.as_ref().unwrap().buffer),
            (9, 0x5252_0001)
        );
        drop(taken);
        discard_values(&[sent]);
        assert!(!values_recorded_on(&[sent]));
        let mut pool = VALUES_POOL.lock().unwrap_or_else(|e| e.into_inner());
        assert!(pool.buffers.iter().any(|b| b.buffer == 0x5252_0002), "the discarded list's staging is recycled");
        assert!(pool.buffers.iter().any(|b| b.buffer == 0x5252_0001), "the submitted list's staging recycles once discarded and drained");
        pool.buffers.retain(|b| b.buffer >> 16 != 0x5252);
        pool.total_bytes = pool.buffers.iter().map(|b| b.size).sum();
    }

    fn small_layout() -> ConsoleLinearLayout {
        ConsoleLinearLayout {
            width: 1,
            height: 1,
            element_bytes: 4,
            pitch_texels: 1,
            pitch_bytes: 4,
            copy_bytes: 4,
            buffer_bytes: 16,
        }
    }

    fn pool_count(pool: &LazyLock<Mutex<StagingPool>>, id: u64) -> usize {
        pool.lock()
            .unwrap_or_else(|e| e.into_inner())
            .buffers
            .iter()
            .filter(|b| b.buffer == id)
            .count()
    }

    fn purge_pool_id(pool: &LazyLock<Mutex<StagingPool>>, id: u64) {
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        p.buffers.retain(|b| b.buffer != id);
        p.total_bytes = p.buffers.iter().map(|b| b.size).sum();
    }

    #[test]
    fn list_executed_twice_stores_twice_and_recycles_once() {
        let cmd = 0x1833_0101usize;
        let (copy_va, val_va) = (0x1833_1000u64, 0x1833_2000u64);
        let (copy_id, val_id) = (0x1833_0001u64, 0x1833_0002u64);
        let sem = 0x18_3301_u64;
        let layout = small_layout();
        let mut copy_buf = vec![0x11u8; 16];
        let mut val_buf = vec![0xAAu8; 16];
        {
            let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                cmd,
                vec![Arc::new(PendingCopy {
                    va: copy_va,
                    layout,
                    staging: Some(VkBufferAlloc {
                        buffer: copy_id,
                        memory: 0,
                        size: 16,
                        mapped: copy_buf.as_mut_ptr(),
                        device_address: 0,
                    }),
                    image: Weak::new(),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }
        {
            let mut recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                cmd,
                vec![Arc::new(PendingValues {
                    spans: vec![ValueSpan { va: val_va, offset: 0, len: 4 }],
                    staging: Some(VkBufferAlloc {
                        buffer: val_id,
                        memory: 0,
                        size: 16,
                        mapped: val_buf.as_mut_ptr(),
                        device_address: 0,
                    }),
                    submitted: AtomicBool::new(false),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            VALUES_RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }

        on_submitted(&[cmd], (sem, 1));
        assert!(recorded_on(&[cmd]), "closed list stays recorded after first submit");
        let mut copy_writes = Vec::new();
        let mut val_writes = Vec::new();
        assert_eq!(
            drain_with(|s, p| s == sem && p <= 1, |va, _, src| {
                copy_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(
            drain_values_with(|s, p| s == sem && p <= 1, |va, src| {
                val_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 0, "staging must not recycle before reset");
        assert_eq!(pool_count(&VALUES_POOL, val_id), 0, "values staging must not recycle before reset");

        copy_buf[..4].fill(0x22);
        val_buf[..4].fill(0xBB);
        on_submitted(&[cmd], (sem, 2));
        assert_eq!(
            drain_with(|s, p| s == sem && p <= 2, |va, _, src| {
                copy_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(
            drain_values_with(|s, p| s == sem && p <= 2, |va, src| {
                val_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(copy_writes, [(copy_va, vec![0x11; 4]), (copy_va, vec![0x22; 4])]);
        assert_eq!(val_writes, [(val_va, vec![0xAA; 4]), (val_va, vec![0xBB; 4])]);
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 0, "still owned by recording until discard");
        assert_eq!(pool_count(&VALUES_POOL, val_id), 0, "still owned by recording until discard");

        discard_cmds(&[cmd]);
        assert!(!recorded_on(&[cmd]));
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 1);
        assert_eq!(pool_count(&VALUES_POOL, val_id), 1);

        purge_pool_id(&STAGING_POOL, copy_id);
        purge_pool_id(&VALUES_POOL, val_id);
        drop((copy_buf, val_buf));
    }

    #[test]
    fn reset_with_execution_in_flight_keeps_staging_until_point_reaches() {
        let cmd = 0x1833_0201usize;
        let (copy_va, val_va) = (0x1833_3000u64, 0x1833_4000u64);
        let (copy_id, val_id) = (0x1833_0003u64, 0x1833_0004u64);
        let sem = 0x18_3302_u64;
        let layout = small_layout();
        let mut copy_buf = vec![0x33u8; 16];
        let mut val_buf = vec![0xCCu8; 16];
        {
            let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                cmd,
                vec![Arc::new(PendingCopy {
                    va: copy_va,
                    layout,
                    staging: Some(VkBufferAlloc {
                        buffer: copy_id,
                        memory: 0,
                        size: 16,
                        mapped: copy_buf.as_mut_ptr(),
                        device_address: 0,
                    }),
                    image: Weak::new(),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }
        {
            let mut recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                cmd,
                vec![Arc::new(PendingValues {
                    spans: vec![ValueSpan { va: val_va, offset: 0, len: 4 }],
                    staging: Some(VkBufferAlloc {
                        buffer: val_id,
                        memory: 0,
                        size: 16,
                        mapped: val_buf.as_mut_ptr(),
                        device_address: 0,
                    }),
                    submitted: AtomicBool::new(false),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            VALUES_RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }

        on_submitted(&[cmd], (sem, 5));
        discard_cmds(&[cmd]);
        assert!(!recorded_on(&[cmd]));
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 0, "staging must stay alive while in flight");
        assert_eq!(pool_count(&VALUES_POOL, val_id), 0, "values staging must stay alive while in flight");

        assert_eq!(drain_with(|s, p| s == sem && p < 5, |_, _, _| true), 0);
        assert_eq!(drain_values_with(|s, p| s == sem && p < 5, |_, _| true), 0);
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 0);
        assert_eq!(pool_count(&VALUES_POOL, val_id), 0);

        let mut got_copy = Vec::new();
        let mut got_val = Vec::new();
        assert_eq!(
            drain_with(|s, p| s == sem && p <= 5, |va, _, src| {
                got_copy.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(
            drain_values_with(|s, p| s == sem && p <= 5, |va, src| {
                got_val.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(got_copy, [(copy_va, vec![0x33; 4])]);
        assert_eq!(got_val, [(val_va, vec![0xCC; 4])]);
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 1);
        assert_eq!(pool_count(&VALUES_POOL, val_id), 1);

        purge_pool_id(&STAGING_POOL, copy_id);
        purge_pool_id(&VALUES_POOL, val_id);
        drop((copy_buf, val_buf));
    }

    #[test]
    fn list_executed_twice_before_either_drains_counts_concurrent_reexec_and_stores_both() {
        let cmd = 0x1833_0301usize;
        let (copy_va, val_va) = (0x1833_5000u64, 0x1833_6000u64);
        let (copy_id, val_id) = (0x1833_0005u64, 0x1833_0006u64);
        let sem = 0x18_3303_u64;
        let layout = small_layout();
        let mut copy_buf = vec![0x44u8; 16];
        let mut val_buf = vec![0xDDu8; 16];
        {
            let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                cmd,
                vec![Arc::new(PendingCopy {
                    va: copy_va,
                    layout,
                    staging: Some(VkBufferAlloc {
                        buffer: copy_id,
                        memory: 0,
                        size: 16,
                        mapped: copy_buf.as_mut_ptr(),
                        device_address: 0,
                    }),
                    image: Weak::new(),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }
        {
            let mut recorded = VALUES_RECORDED.lock().unwrap_or_else(|e| e.into_inner());
            recorded.insert(
                cmd,
                vec![Arc::new(PendingValues {
                    spans: vec![ValueSpan { va: val_va, offset: 0, len: 4 }],
                    staging: Some(VkBufferAlloc {
                        buffer: val_id,
                        memory: 0,
                        size: 16,
                        mapped: val_buf.as_mut_ptr(),
                        device_address: 0,
                    }),
                    submitted: AtomicBool::new(false),
                    in_flight: AtomicUsize::new(0),
                })],
            );
            VALUES_RECORDED_COUNT.store(recorded.len(), Ordering::Release);
        }

        let copies_reexec_before = COPIES_CONCURRENT_REEXECS.load(Ordering::Relaxed);
        let values_reexec_before = VALUE_CONCURRENT_REEXECS.load(Ordering::Relaxed);

        on_submitted(&[cmd], (sem, 1));
        assert_eq!(COPIES_CONCURRENT_REEXECS.load(Ordering::Relaxed), copies_reexec_before);
        assert_eq!(VALUE_CONCURRENT_REEXECS.load(Ordering::Relaxed), values_reexec_before);

        on_submitted(&[cmd], (sem, 2));
        assert_eq!(COPIES_CONCURRENT_REEXECS.load(Ordering::Relaxed), copies_reexec_before + 1);
        assert_eq!(VALUE_CONCURRENT_REEXECS.load(Ordering::Relaxed), values_reexec_before + 1);

        let mut copy_writes = Vec::new();
        let mut val_writes = Vec::new();
        assert_eq!(
            drain_with(|s, p| s == sem && p <= 1, |va, _, src| {
                copy_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(
            drain_values_with(|s, p| s == sem && p <= 1, |va, src| {
                val_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 0);
        assert_eq!(pool_count(&VALUES_POOL, val_id), 0);

        copy_buf[..4].fill(0x55);
        val_buf[..4].fill(0xEE);
        assert_eq!(
            drain_with(|s, p| s == sem && p <= 2, |va, _, src| {
                copy_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(
            drain_values_with(|s, p| s == sem && p <= 2, |va, src| {
                val_writes.push((va, src.to_vec()));
                true
            }),
            1
        );
        assert_eq!(copy_writes, [(copy_va, vec![0x44; 4]), (copy_va, vec![0x55; 4])]);
        assert_eq!(val_writes, [(val_va, vec![0xDD; 4]), (val_va, vec![0xEE; 4])]);
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 0);
        assert_eq!(pool_count(&VALUES_POOL, val_id), 0);

        discard_cmds(&[cmd]);
        assert_eq!(pool_count(&STAGING_POOL, copy_id), 1);
        assert_eq!(pool_count(&VALUES_POOL, val_id), 1);

        purge_pool_id(&STAGING_POOL, copy_id);
        purge_pool_id(&VALUES_POOL, val_id);
        drop((copy_buf, val_buf));
    }
}
