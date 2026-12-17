//! Ordering: writer stores slot then marks block dirty (a Release store to its own thread's word, or `fetch_or` on the shared one); a prologue swap (Acquire) that sees the dirty bit also sees the slot bytes.
//! Lock order: `clocks.prologue` -> `URGENT_QUEUE` (leaf) / `ENGINE` (leaf) -> lane / queue locks -> ring lock (leaf).
//! Urgent worker never takes `clocks.prologue` and drops `ENGINE` before `clocks.urgent_pool` or urgent lane lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use pengvin_probe::{Mutex, MutexGuard};

pub(crate) use crate::d3d12x::sync::UrgentSlotCopy;
use crate::d3d12x::backend::{
    self, VK_ACCESS_2_MEMORY_READ_BIT, VK_ACCESS_2_SHADER_READ_BIT, VK_ACCESS_2_TRANSFER_WRITE_BIT,
    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_2_COPY_BIT,
    VK_STRUCTURE_TYPE_DEPENDENCY_INFO, VK_STRUCTURE_TYPE_MEMORY_BARRIER_2, VkBuffer, VkBufferCopy,
    VkCommandBuffer, VkDependencyInfo, VkMemoryBarrier2,
};
use crate::vk::host::ProviderFacts;

// Mirror covers only MiB 0..10 of the placed shader-visible CBV/SRV/UAV heap; MiB 10.. is untouched (card writes / unhooked title writes).
pub(crate) const BINDLESS_POOL_BYTES: u64 = 10 << 20;
const BLOCK_SHIFT: u32 = 11;
const BLOCK: u64 = 1 << BLOCK_SHIFT;
const BLOCKS: usize = (BINDLESS_POOL_BYTES >> BLOCK_SHIFT) as usize;
const WORDS: usize = BLOCKS / 64;
const SLOT: u64 = 32;
const STAGING_BYTES: u64 = 16 << 20;
const REGION_ALIGN: u64 = 256;
const MAP_ALIGN: u64 = 64 << 10;

const _: () = assert!(BLOCKS == 5120 && WORDS == 80 && BLOCKS.is_multiple_of(64));
const _: () = assert!(BLOCK.is_multiple_of(SLOT) && STAGING_BYTES >= BINDLESS_POOL_BYTES);

const SUMMARY: usize = WORDS.div_ceil(64);

struct Mine {
    words: [AtomicU64; WORDS],
    summary: [AtomicU64; SUMMARY],
}

impl Mine {
    #[inline]
    fn mark_block(&self, block: u64) {
        let w = (block >> 6) as usize;
        let Some(word) = self.words.get(w) else {
            return;
        };
        word.store(word.load(Ordering::Relaxed) | 1 << (block & 63), Ordering::Release);
        let summary = &self.summary[w >> 6];
        summary.store(summary.load(Ordering::Relaxed) | 1 << (w & 63), Ordering::Release);
    }
}

struct Dirty {
    words: [AtomicU64; WORDS],
    threads: Mutex<Vec<Arc<Mine>>>,
}

thread_local! {
    static MINE: Arc<Mine> = {
        let mine = Arc::new(Mine {
            words: [const { AtomicU64::new(0) }; WORDS],
            summary: [const { AtomicU64::new(0) }; SUMMARY],
        });
        DIRTY.threads.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::clone(&mine));
        mine
    };
}

impl Dirty {
    const fn new() -> Self {
        Self {
            words: [const { AtomicU64::new(0) }; WORDS],
            threads: Mutex::new(Vec::new()),
        }
    }

    #[inline]
    fn mark_slot_here(&self, off: u64) {
        let first = off >> BLOCK_SHIFT;
        let last = (off + SLOT - 1).min(BINDLESS_POOL_BYTES - 1) >> BLOCK_SHIFT;
        let marked = MINE.try_with(|mine| {
            mine.mark_block(first);
            if last != first {
                mine.mark_block(last);
            }
        });
        if marked.is_err() {
            self.mark_slot(off);
        }
    }

    #[inline]
    fn mark_block(&self, block: u64) {
        if let Some(w) = self.words.get((block >> 6) as usize) {
            w.fetch_or(1 << (block & 63), Ordering::Release);
        }
    }

    #[inline]
    fn mark_slot(&self, off: u64) {
        let first = off >> BLOCK_SHIFT;
        let last = (off + SLOT - 1).min(BINDLESS_POOL_BYTES - 1) >> BLOCK_SHIFT;
        self.mark_block(first);
        if last != first {
            self.mark_block(last);
        }
    }

    fn mark_span(&self, from: u64, to: u64) {
        if from >= to {
            return;
        }
        let (first, last) = (from >> BLOCK_SHIFT, (to - 1) >> BLOCK_SHIFT);
        let mut b = first;
        while b <= last {
            let word = (b >> 6) as usize;
            let lo = b & 63;
            let hi = (last - (b & !63)).min(63);
            let mask = if hi - lo == 63 { u64::MAX } else { ((1u64 << (hi - lo + 1)) - 1) << lo };
            self.words[word].fetch_or(mask, Ordering::Release);
            b = (b & !63) + hi + 1;
        }
    }

    fn mark_all(&self) {
        for w in &self.words {
            w.store(u64::MAX, Ordering::Release);
        }
    }

    fn clear(&self) {
        for w in &self.words {
            w.store(0, Ordering::Release);
        }
        self.threads.lock().unwrap_or_else(|e| e.into_inner()).retain(|mine| {
            for w in mine.summary.iter().chain(&mine.words) {
                w.store(0, Ordering::Release);
            }
            Arc::strong_count(mine) > 1
        });
    }

    fn any(&self) -> bool {
        self.words.iter().any(|w| w.load(Ordering::Relaxed) != 0)
            || self
                .threads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|mine| mine.summary.iter().any(|w| w.load(Ordering::Relaxed) != 0))
    }

    fn take(&self) -> [u64; WORDS] {
        let mut taken = std::array::from_fn(|i| {
            let word = &self.words[i];
            if word.load(Ordering::Acquire) == 0 {
                0
            } else {
                word.swap(0, Ordering::AcqRel)
            }
        });
        self.threads.lock().unwrap_or_else(|e| e.into_inner()).retain(|mine| {
            let gone = Arc::strong_count(mine) == 1;
            if gone {
                std::sync::atomic::fence(Ordering::Acquire);
            }
            for (half, summary) in mine.summary.iter().enumerate() {
                if summary.load(Ordering::Acquire) == 0 {
                    continue;
                }
                let mut held = summary.swap(0, Ordering::AcqRel);
                while held != 0 {
                    let w = half * 64 + held.trailing_zeros() as usize;
                    held &= held - 1;
                    taken[w] |= mine.words[w].swap(0, Ordering::AcqRel);
                }
            }
            !gone
        });
        taken
    }

    fn put_back(&self, from: u64, len: u64) {
        self.mark_span(from, from + len);
    }
}

fn spans_of(words: &[u64; WORDS]) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (i, &word) in words.iter().enumerate() {
        let mut w = word;
        while w != 0 {
            let tz = w.trailing_zeros();
            let ones = (w >> tz).trailing_ones();
            let start = (i as u64 * 64 + u64::from(tz)) << BLOCK_SHIFT;
            let len = u64::from(ones) << BLOCK_SHIFT;
            match out.last_mut() {
                Some((at, n)) if *at + *n == start => *n += len,
                _ => out.push((start, len)),
            }
            let done = tz + ones;
            w = if done >= 64 { 0 } else { w & (u64::MAX << done) };
        }
    }
    out
}

/// # Safety
/// `pool_start..pool_start + len` must be readable, and if `card_cpu` is non-null,
/// `card_cpu..card_cpu + len` must be writable and non-overlapping with `pool_start`.
unsafe fn snapshot_initial_mirror(pool_start: *const u8, card_cpu: *mut u8, len: usize) {
    if !card_cpu.is_null() {
        // SAFETY: the caller's promise.
        unsafe { std::ptr::copy_nonoverlapping(pool_start, card_cpu, len) };
    }
}

struct Ring {
    cap: u64,
    head: u64,
    tail: u64,
    live: VecDeque<(u64, u64, bool)>,
}

impl Ring {
    fn new(cap: u64) -> Self {
        Self { cap, head: 0, tail: 0, live: VecDeque::new() }
    }

    fn free(&self) -> u64 {
        self.cap - (self.head - self.tail)
    }

    fn room(&self, align: u64) -> u64 {
        let free = self.free();
        let pos = self.head % self.cap;
        let aligned = pos.next_multiple_of(align);
        let here = if aligned <= self.cap {
            (self.cap - aligned).min(free.saturating_sub(aligned - pos))
        } else {
            0
        };
        let wrapped = free.saturating_sub(self.cap - pos);
        here.max(wrapped)
    }

    fn alloc(&mut self, bytes: u64, align: u64) -> Option<(u64, u64)> {
        if bytes == 0 || bytes > self.cap {
            return None;
        }
        let pos = self.head % self.cap;
        let aligned = pos.next_multiple_of(align);
        let (offset, total) = if aligned + bytes <= self.cap {
            (aligned, aligned - pos + bytes)
        } else {
            (0, self.cap - pos + bytes)
        };
        if total > self.free() {
            return None;
        }
        let start = self.head;
        self.live.push_back((start, start + total, false));
        self.head += total;
        Some((offset, start))
    }

    fn release(&mut self, ticket: u64) {
        if let Some(e) = self.live.iter_mut().find(|e| e.0 == ticket) {
            e.2 = true;
        }
        while let Some(&(_, end, true)) = self.live.front() {
            self.tail = end;
            self.live.pop_front();
        }
    }
}

struct CardBuffers {
    card: Option<crate::vk::VkBufferAlloc>,
    staging: Option<crate::vk::VkBufferAlloc>,
    card_buf: VkBuffer,
    card_mem: u64,
    card_cpu: *mut u8,
    staging_buf: VkBuffer,
    mapped: *mut u8,
    ring: Mutex<Ring>,
}

// SAFETY: `mapped` is the persistent mapping of `staging`. Its bytes are written only inside a region
// the ring handed to one caller, under `ENGINE`. `card_cpu` is written only by `heap_made`, under
// `ENGINE`, before any copy of the card's can write the same bytes.
unsafe impl Send for CardBuffers {}
unsafe impl Sync for CardBuffers {}

impl CardBuffers {
    fn make(vk: &backend::VkBackend) -> Result<Self, String> {
        use crate::vk::ffi::{
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
            VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
        };
        let usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
        let staging = match vk.ctx.create_buffer(
            STAGING_BYTES,
            VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            false,
        ) {
            Ok(s) if !s.mapped.is_null() => s,
            Ok(s) => {
                vk.ctx.destroy_buffer_alloc(s);
                return Err("the staging ring is not mapped".into());
            }
            Err(e) => return Err(format!("the staging ring: {e:?}")),
        };
        let ring = Mutex::new(Ring::new(STAGING_BYTES));
        if let Some((memory, cpu)) = crate::um::card_memory_for_keep_cpu(BINDLESS_POOL_BYTES as usize, crate::footprint::Site::BindlessPool) {
            match crate::um::keep_cpu_buffer(memory, BINDLESS_POOL_BYTES, usage) {
                Some(buffer) => {
                    return Ok(Self {
                        card: None,
                        card_buf: buffer,
                        card_mem: memory,
                        card_cpu: cpu as *mut u8,
                        staging_buf: staging.buffer,
                        mapped: staging.mapped,
                        staging: Some(staging),
                        ring,
                    });
                }
                None => crate::um::free_card_memory_for_keep_cpu(memory),
            }
        }
        let card = match vk.ctx.create_buffer(BINDLESS_POOL_BYTES, usage, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, true) {
            Ok(c) => c,
            Err(e) => {
                vk.ctx.destroy_buffer_alloc(staging);
                return Err(format!("the card buffer: {e:?}"));
            }
        };
        Ok(Self {
            card_buf: card.buffer,
            card_mem: card.memory,
            card_cpu: std::ptr::null_mut(),
            staging_buf: staging.buffer,
            mapped: staging.mapped,
            card: Some(card),
            staging: Some(staging),
            ring,
        })
    }

    fn ring(&self) -> MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for CardBuffers {
    fn drop(&mut self) {
        let Some(vk) = backend::get() else {
            return;
        };
        if let Some(b) = self.staging.take() {
            vk.ctx.destroy_buffer_alloc(b);
        }
        if let Some(b) = self.card.take() {
            vk.ctx.destroy_buffer_alloc(b);
        } else if !self.card_cpu.is_null() {
            unsafe { (vk.ctx.dev.destroy_buffer)(vk.ctx.device, self.card_buf, std::ptr::null()) };
            crate::um::free_card_memory_for_keep_cpu(self.card_mem);
        }
    }
}

pub(crate) struct RingLease {
    bufs: Arc<CardBuffers>,
    ticket: u64,
}

impl Drop for RingLease {
    fn drop(&mut self) {
        self.bufs.ring().release(self.ticket);
    }
}

impl std::fmt::Debug for RingLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RingLease").field("ticket", &self.ticket).finish()
    }
}

#[derive(Default, Clone, Copy, Debug)]
struct Stats {
    prologues: u64,
    spans: u64,
    bytes: u64,
    deferred: u64,
    urgent: u64,
    urgent_failed: u64,
}

struct Engine {
    pool_start: u64,
    bufs: Arc<CardBuffers>,
    redirected: bool,
    stats: Stats,
}

struct Prepared {
    regions: Vec<VkBufferCopy>,
    bytes: u64,
    lease: Option<RingLease>,
}

impl Engine {
    fn prepare(&mut self, dirty: &Dirty) -> Prepared {
        let taken = dirty.take();
        let spans = spans_of(&taken);
        let mut out = Prepared {
            regions: Vec::with_capacity(spans.len()),
            bytes: 0,
            lease: None,
        };
        if spans.is_empty() {
            return out;
        }
        let total: u64 = spans.iter().map(|s| s.1).sum();
        let mut ring = self.bufs.ring();
        let room = (ring.room(REGION_ALIGN).min(total) >> BLOCK_SHIFT) << BLOCK_SHIFT;
        let got = if room == 0 { None } else { ring.alloc(room, REGION_ALIGN) };
        drop(ring);
        let Some((base, ticket)) = got else {
            for &(at, len) in &spans {
                dirty.put_back(at, len);
            }
            self.stats.deferred += total;
            return out;
        };
        let mut used = 0u64;
        for &(at, len) in &spans {
            let take = len.min(room - used);
            if take != 0 {
                // SAFETY: `[pool_start + at, + take)` lies in the pool, which the title keeps mapped
                // while the heap lives (`heap_gone` runs under `ENGINE`). The ring region
                // `[base, base + room)` is ours alone until the lease is given back.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (self.pool_start + at) as *const u8,
                        self.bufs.mapped.add((base + used) as usize),
                        take as usize,
                    );
                }
                out.regions.push(VkBufferCopy { src_offset: base + used, dst_offset: at, size: take });
                used += take;
            }
            if take < len {
                dirty.put_back(at + take, len - take);
                self.stats.deferred += len - take;
            }
        }
        out.bytes = used;
        out.lease = Some(RingLease { bufs: Arc::clone(&self.bufs), ticket });
        self.stats.prologues += 1;
        self.stats.spans += out.regions.len() as u64;
        self.stats.bytes += used;
        out
    }

    fn urgent_lost(&mut self) {
        self.stats.urgent_failed += 1;
    }

    fn stage(&mut self, handle: u64, words: [u32; 8]) -> Option<StagedSlot> {
        let off = handle.checked_sub(self.pool_start).filter(|&o| o + SLOT <= BINDLESS_POOL_BYTES)?;
        let (at, ticket) = self.bufs.ring().alloc(SLOT, SLOT)?;
        // SAFETY: the 32-byte region at `at` was just handed to us by the ring.
        unsafe { (self.bufs.mapped.add(at as usize) as *mut [u32; 8]).write_unaligned(words) };
        self.stats.urgent += 1;
        Some(StagedSlot {
            copy: UrgentSlotCopy {
                src_buf: self.bufs.staging_buf,
                src_off: at,
                dst_buf: self.bufs.card_buf,
                dst_off: off,
                bytes: SLOT,
            },
            lease: RingLease { bufs: Arc::clone(&self.bufs), ticket },
        })
    }
}

static DIRTY: Dirty = Dirty::new();
static POOL_START: AtomicU64 = AtomicU64::new(0);
/// The commit order. Taken by prologues and by urgent staging and submission, never by markers.
/// A leaf.
static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

fn engine() -> MutexGuard<'static, Option<Engine>> {
    ENGINE.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
pub(crate) fn mirrored() -> bool {
    POOL_START.load(Ordering::Acquire) != 0
}

#[inline]
pub(crate) fn contains(va: u64) -> bool {
    let start = POOL_START.load(Ordering::Acquire);
    start != 0 && va.wrapping_sub(start) < BINDLESS_POOL_BYTES
}

#[inline]
pub(crate) fn mark_dirty_slot(handle: u64) {
    let start = POOL_START.load(Ordering::Acquire);
    let off = handle.wrapping_sub(start);
    if start != 0 && off < BINDLESS_POOL_BYTES {
        DIRTY.mark_slot_here(off);
    }
}

pub(crate) fn mark_dirty_range(start: u64, bytes: usize) {
    let pool = POOL_START.load(Ordering::Acquire);
    if pool == 0 || bytes == 0 {
        return;
    }
    if let Some((from, to)) = clamp(pool, start, bytes as u64) {
        DIRTY.mark_span(from, to);
    }
}

pub(crate) fn mark_all_dirty() {
    if POOL_START.load(Ordering::Acquire) != 0 {
        DIRTY.mark_all();
    }
}

fn clamp(pool: u64, start: u64, bytes: u64) -> Option<(u64, u64)> {
    let end = start.saturating_add(bytes);
    let from = start.max(pool);
    let to = end.min(pool + BINDLESS_POOL_BYTES);
    (from < to).then(|| (from - pool, to - pool))
}

static POOL_TABLE_SCAN: OnceLock<crate::PoolTableScan> = OnceLock::new();

pub(crate) fn set_pool_table_scan(scan: crate::PoolTableScan) {
    let _ = POOL_TABLE_SCAN.set(scan);
}

#[inline]
pub(crate) fn uses_direct_table_scan() -> bool {
    POOL_TABLE_SCAN.get().is_some()
}

pub(crate) fn sync_table_writes() {
    let start = POOL_START.load(Ordering::Acquire);
    if start == 0 {
        return;
    }
    if let Some(scan) = POOL_TABLE_SCAN.get() {
        scan(start, BINDLESS_POOL_BYTES, mark_dirty_slot, mark_all_dirty);
    } else {
        crate::d3d12x::slot_map::drain_table_log();
    }
}

#[inline]
pub(crate) fn any_dirty() -> bool {
    if POOL_START.load(Ordering::Acquire) == 0 {
        return false;
    }
    DIRTY.any()
}

pub(crate) fn heap_made(start: u64, size: u64, placed: bool) {
    if size < BINDLESS_POOL_BYTES || !placed {
        return;
    }
    if !crate::d3d12x::slot_map::sources_seen() {
        tracing::warn!(
            start = format_args!("{start:#x}"),
            "split bindless heap not engaged: the slot map does not see every title write that names a slot (a title hook missing), so the card copy could go stale"
        );
        return;
    }
    if !start.is_multiple_of(MAP_ALIGN) {
        tracing::warn!(
            start = format_args!("{start:#x}"),
            "split bindless heap not engaged: the heap does not start on a 64 KiB page"
        );
        return;
    }
    let Some(vk) = backend::get() else {
        tracing::warn!("split bindless heap not engaged: no device yet");
        return;
    };
    engage(start, size, vk.ctx.host().provider, || CardBuffers::make(vk));
}

fn engage(start: u64, size: u64, provider: ProviderFacts, make: impl FnOnce() -> Result<CardBuffers, String>) {
    if !provider.shows_device_memory {
        tracing::info!(
            start = format_args!("{start:#x}"),
            "split bindless heap not engaged: the provider shows no memory of ours at title addresses, so no shader could read a card copy"
        );
        return;
    }
    let mut e = engine();
    if let Some(old) = e.as_ref() {
        tracing::warn!(
            start = format_args!("{start:#x}"),
            mirrored = format_args!("{:#x}", old.pool_start),
            "split bindless heap: a second shader-visible heap is not mirrored"
        );
        return;
    }
    let bufs = match make() {
        Ok(b) => Arc::new(b),
        Err(why) => {
            tracing::warn!(%why, "split bindless heap not engaged: a buffer was not made");
            return;
        }
    };
    // All under `ENGINE`, so no prologue copy can land between the steps. Writers see the pool from
    // the store on and mark what they write after it; the single CPU snapshot below reads after the
    // store, so every write is in the card copy, or marked, or both.
    let (memory, cpu) = (bufs.card_mem, bufs.card_cpu);
    POOL_START.store(start, Ordering::Release);
    // SAFETY: the pool is the title's mapped heap; if `cpu` is non-null it maps the whole 10 MiB
    // card copy, which no card work reads or writes yet.
    unsafe { snapshot_initial_mirror(start as *const u8, cpu, BINDLESS_POOL_BYTES as usize) };
    let redirected = if cpu.is_null() {
        false
    } else {
        // Drains the write-combined BAR writes before the card can read through the new mapping.
        std::sync::atomic::fence(Ordering::SeqCst);
        redirect(memory, start)
    };
    if !redirected {
        // The card copy was not filled from the CPU: the first prologue copies the whole pool (the
        // title's boot free-list chain too).
        DIRTY.mark_all();
    }
    *e = Some(Engine { pool_start: start, bufs, redirected, stats: Stats::default() });
    drop(e);
    tracing::info!(
        start = format_args!("{start:#x}"),
        pool_mib = BINDLESS_POOL_BYTES >> 20,
        heap_mib = size >> 20,
        staging_mib = STAGING_BYTES >> 20,
        redirected,
        "split bindless heap: the pool is mirrored on the card"
    );
}

fn redirect(memory: u64, start: u64) -> bool {
    let len = BINDLESS_POOL_BYTES as usize;
    let done = crate::um::map_gpu_only_keep_cpu(memory, 0, len, start as usize);
    let intact = crate::um::gpu_only_keep_cpu_intact(start as usize);
    if done {
        tracing::info!(
            start = format_args!("{start:#x}"),
            ?intact,
            "split bindless heap: the card reads MiB 0..9 of the heap from its own memory (map_gpu_only_keep_cpu)"
        );
    } else {
        tracing::warn!(
            start = format_args!("{start:#x}"),
            "split bindless heap: map_gpu_only_keep_cpu refused; shaders keep reading the CPU heap, the mirror is only kept current"
        );
    }
    done
}

fn restore(start: u64) {
    let intact = crate::um::gpu_only_keep_cpu_intact(start as usize);
    let restored = crate::um::restore_gpu_identity(start as usize, BINDLESS_POOL_BYTES as usize);
    tracing::info!(
        start = format_args!("{start:#x}"),
        ?intact,
        restored,
        "split bindless heap: the card reads the heap's own pages again (restore_gpu_identity)"
    );
}

pub(crate) fn heap_gone(start: u64) {
    let mut e = engine();
    if e.as_ref().is_none_or(|g| g.pool_start != start) {
        return;
    }
    POOL_START.store(0, Ordering::Release);
    DIRTY.clear();
    let gone = e.take().expect("checked above");
    if gone.redirected {
        restore(start);
    }
    drop(e);
    tracing::info!(
        start = format_args!("{start:#x}"),
        stats = ?gone.stats,
        "split bindless heap: the mirrored heap went"
    );
    crate::d3d12x::sync::retire_unrecorded(gone.bufs);
}

pub(crate) fn record_prologue_commits_synced(vk: &backend::VkBackend, cmd: VkCommandBuffer) -> Option<RingLease> {
    if POOL_START.load(Ordering::Acquire) == 0 {
        return None;
    }
    let mut e = engine();
    let g = e.as_mut()?;
    let prepared = g.prepare(&DIRTY);
    if prepared.regions.is_empty() {
        return None;
    }
    let (staging, card) = (g.bufs.staging_buf, g.bufs.card_buf);
    let stats = g.stats;
    drop(e);
    unsafe {
        (vk.fns.cmd_copy_buffer)(cmd, staging, card, prepared.regions.len() as u32, prepared.regions.as_ptr());
    }
    copied_barrier(vk, cmd, &commit_barrier());
    if stats.prologues.is_power_of_two() {
        tracing::info!(
            prologues = stats.prologues,
            spans = stats.spans,
            kib = stats.bytes >> 10,
            deferred_kib = stats.deferred >> 10,
            urgent = stats.urgent,
            urgent_failed = stats.urgent_failed,
            "split bindless heap: prologue commits so far"
        );
    }
    tracing::trace!(spans = prepared.regions.len(), bytes = prepared.bytes, "split bindless heap: a prologue's commits");
    prepared.lease
}

fn commit_barrier() -> VkMemoryBarrier2 {
    VkMemoryBarrier2 {
        s_type: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        p_next: std::ptr::null(),
        src_stage_mask: VK_PIPELINE_STAGE_2_COPY_BIT,
        src_access_mask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
        dst_stage_mask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dst_access_mask: VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_MEMORY_READ_BIT,
    }
}

fn copied_barrier(vk: &backend::VkBackend, cmd: VkCommandBuffer, mem: &VkMemoryBarrier2) {
    let dep = VkDependencyInfo {
        s_type: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        p_next: std::ptr::null(),
        dependency_flags: 0,
        memory_barrier_count: 1,
        p_memory_barriers: mem,
        buffer_memory_barrier_count: 0,
        p_buffer_memory_barriers: std::ptr::null(),
        image_memory_barrier_count: 0,
        p_image_memory_barriers: std::ptr::null(),
    };
    unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
}

#[derive(Debug)]
pub(crate) struct StagedSlot {
    pub copy: UrgentSlotCopy,
    pub lease: RingLease,
}

pub(crate) struct CommitOrder(MutexGuard<'static, Option<Engine>>);

pub(crate) fn lock_commit_order() -> CommitOrder {
    CommitOrder(engine())
}

impl CommitOrder {
    /// the pool, or the ring is full. The block's dirty bit is left as it is: a prologue recorded
    /// later waits for this copy and then copies the block's newest bytes.
    pub(crate) fn stage_single_slot(&mut self, handle: u64, words: [u32; 8]) -> Option<StagedSlot> {
        if !contains(handle) {
            return None;
        }
        self.0.as_mut()?.stage(handle, words)
    }

    pub(crate) fn urgent_failed(&mut self, handle: u64) {
        if let Some(g) = self.0.as_mut() {
            g.urgent_lost();
        }
        mark_dirty_slot(handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1 << 10;

    fn blocks_of(words: &[u64; WORDS]) -> Vec<u64> {
        (0..BLOCKS as u64).filter(|&b| words[(b >> 6) as usize] >> (b & 63) & 1 != 0).collect()
    }

    fn marked(d: &Dirty, block: u64) -> bool {
        d.words[(block >> 6) as usize].load(Ordering::Acquire) >> (block & 63) & 1 != 0
    }

    fn fake_bufs(staging: &mut [u8]) -> Arc<CardBuffers> {
        Arc::new(CardBuffers {
            card: None,
            staging: None,
            card_buf: 0xCA4D,
            card_mem: 0x3E3,
            card_cpu: std::ptr::null_mut(),
            staging_buf: 0x57A6,
            mapped: staging.as_mut_ptr(),
            ring: Mutex::new(Ring::new(staging.len() as u64)),
        })
    }

    fn fake_engine(pool: &[u8], staging: &mut [u8]) -> Engine {
        Engine {
            pool_start: pool.as_ptr() as u64,
            bufs: fake_bufs(staging),
            redirected: false,
            stats: Stats::default(),
        }
    }

    #[test]
    fn a_slot_marks_its_2_kib_block() {
        let d = Dirty::new();
        d.mark_slot(0);
        d.mark_slot(2048 - 32);
        d.mark_slot(5 * 2048 + 64);
        d.mark_slot(BINDLESS_POOL_BYTES - 32);
        assert_eq!(blocks_of(&d.take()), vec![0, 5, BLOCKS as u64 - 1]);
        assert!(!d.any(), "the swap empties the set");
    }

    #[test]
    fn a_straddling_slot_marks_both_blocks() {
        let d = Dirty::new();
        d.mark_slot(2048 - 16);
        assert_eq!(blocks_of(&d.take()), vec![0, 1]);
        d.mark_slot(64 * 2048 - 8);
        assert_eq!(blocks_of(&d.take()), vec![63, 64], "across a word boundary too");
    }

    #[test]
    fn a_range_marks_every_block_it_covers_and_is_clamped_to_the_pool() {
        let pool = 0x10_0000_0000u64;
        assert_eq!(clamp(pool, pool - 4096, 8192), Some((0, 4096)));
        assert_eq!(clamp(pool, pool + BINDLESS_POOL_BYTES - 32, 4096), Some((BINDLESS_POOL_BYTES - 32, BINDLESS_POOL_BYTES)));
        assert_eq!(clamp(pool, pool + BINDLESS_POOL_BYTES, 4096), None, "MiB 10.. is never mirrored");
        assert_eq!(clamp(pool, pool + (20 << 20), 1 << 20), None);
        assert_eq!(clamp(pool, pool - 64, 64), None);

        let d = Dirty::new();
        d.mark_span(2048 + 100, 3 * 2048 + 1);
        assert_eq!(blocks_of(&d.take()), vec![1, 2, 3]);
        d.mark_span(60 * 2048, 200 * 2048);
        assert_eq!(blocks_of(&d.take()), (60..200).collect::<Vec<_>>());
        d.mark_span(0, BINDLESS_POOL_BYTES);
        assert!(d.take().iter().all(|&w| w == u64::MAX));
        d.mark_span(4096, 4096);
        assert!(!d.any(), "an empty range marks nothing");
    }

    #[test]
    fn adjacent_blocks_coalesce_into_spans() {
        let d = Dirty::new();
        for b in [0, 1, 2, 5, 6] {
            d.mark_block(b);
        }
        assert_eq!(spans_of(&d.take()), vec![(0, 6 * KIB), (10 * KIB, 4 * KIB)]);
        for b in 60..70 {
            d.mark_block(b);
        }
        d.mark_block(BLOCKS as u64 - 1);
        assert_eq!(
            spans_of(&d.take()),
            vec![(60 * 2 * KIB, 20 * KIB), ((BLOCKS as u64 - 1) * 2 * KIB, 2 * KIB)],
            "a run across a word boundary is one span"
        );
        d.mark_all();
        assert_eq!(spans_of(&d.take()), vec![(0, BINDLESS_POOL_BYTES)]);
        assert!(spans_of(&[0; WORDS]).is_empty());
    }

    #[test]
    fn the_ring_wraps_and_gives_back_in_order() {
        let mut r = Ring::new(64 * KIB);
        let (a_at, a) = r.alloc(40 * KIB, 256).unwrap();
        let (b_at, b) = r.alloc(20 * KIB, 256).unwrap();
        assert_eq!((a_at, b_at), (0, 40 * KIB));
        assert_eq!(r.room(256), 4 * KIB);
        assert!(r.alloc(8 * KIB, 256).is_none(), "full");
        r.release(b);
        assert_eq!(r.free(), 4 * KIB, "b waits behind a");
        r.release(a);
        assert_eq!(r.free(), 64 * KIB);
        let (c_at, c) = r.alloc(8 * KIB, 256).unwrap();
        assert_eq!(c_at, 0, "a region that does not fit before the end wraps to the start");
        assert_eq!(r.free(), 64 * KIB - 12 * KIB, "the 4 KiB of padding is counted until given back");
        r.release(c);
        assert_eq!(r.free(), 64 * KIB);
        assert!(r.alloc(65 * KIB, 256).is_none());
        assert!(r.alloc(0, 256).is_none());
    }

    #[test]
    fn the_ring_aligns_regions() {
        let mut r = Ring::new(4 * KIB);
        let (x, _) = r.alloc(32, 32).unwrap();
        let (y, _) = r.alloc(32, 256).unwrap();
        assert_eq!((x, y), (0, 256));
        assert_eq!(r.free(), 4 * KIB - 288);
    }

    #[test]
    fn a_prologue_stages_the_newest_bytes_of_each_dirty_span() {
        let mut pool = vec![0u8; BINDLESS_POOL_BYTES as usize];
        let mut staging = vec![0u8; STAGING_BYTES as usize];
        for (i, b) in pool.iter_mut().enumerate() {
            *b = (i * 7 + i / 2048) as u8;
        }
        let mut g = fake_engine(&pool, &mut staging);
        let d = Dirty::new();
        d.mark_all();
        let first = g.prepare(&d);
        assert_eq!(first.bytes, BINDLESS_POOL_BYTES, "the first prologue mirrors the whole pool");
        assert_eq!(first.regions.len(), 1);
        drop(first);

        pool[5 * 2048 + 64..5 * 2048 + 96].fill(0xAB);
        d.mark_slot(5 * 2048 + 64);
        d.mark_slot(6 * 2048);
        d.mark_slot(9 * 2048);
        let p = g.prepare(&d);
        assert_eq!(p.bytes, 6 * KIB);
        let spans: Vec<_> = p.regions.iter().map(|r| (r.dst_offset, r.size)).collect();
        assert_eq!(spans, vec![(10 * KIB, 4 * KIB), (18 * KIB, 2 * KIB)]);
        for r in &p.regions {
            let (s, o, n) = (r.src_offset as usize, r.dst_offset as usize, r.size as usize);
            assert_eq!(&staging[s..s + n], &pool[o..o + n]);
        }
        assert_eq!(&staging[p.regions[0].src_offset as usize + 64..][..32], &[0xAB; 32]);
        assert!(!d.any());
        assert!(g.prepare(&d).regions.is_empty(), "nothing dirty, nothing staged");
    }

    #[test]
    fn a_full_ring_defers_the_rest_to_the_next_prologue() {
        let pool = vec![1u8; (24 * KIB) as usize];
        let mut staging = vec![0u8; (16 * KIB) as usize];
        let mut g = fake_engine(&pool, &mut staging);
        let d = Dirty::new();
        d.mark_span(0, 24 * KIB);
        let held = g.prepare(&d);
        assert_eq!(held.bytes, 16 * KIB);
        assert_eq!(spans_of(&d.take()), vec![(16 * KIB, 8 * KIB)], "the part with no room stays dirty");
        d.mark_span(16 * KIB, 24 * KIB);
        let none = g.prepare(&d);
        assert!(none.lease.is_none() && none.regions.is_empty());
        assert!(d.any(), "nothing staged, all of it kept");
        drop(held);
        let next = g.prepare(&d);
        assert_eq!(next.bytes, 8 * KIB);
        assert_eq!(next.regions[0].dst_offset, 16 * KIB);
    }

    #[test]
    fn an_urgent_slot_stages_32_bytes_and_leaves_its_block_dirty() {
        let pool = [0u8; 32];
        let mut staging = vec![0u8; (4 * KIB) as usize];
        let mut g = fake_engine(&pool, &mut staging);
        let start = pool.as_ptr() as u64;
        let words = [1, 2, 3, 4, 5, 6, 7, 8];
        let d = Dirty::new();
        d.mark_slot(5 * 2048 + 64);
        let s = g.stage(start + 5 * 2048 + 64, words).unwrap();
        assert_eq!((s.copy.dst_off, s.copy.bytes), (5 * 2048 + 64, 32));
        assert_eq!((s.copy.src_buf, s.copy.dst_buf), (0x57A6, 0xCA4D));
        let at = s.copy.src_off as usize;
        let staged: Vec<u32> = staging[at..at + 32].chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(staged, words);
        assert_eq!(blocks_of(&d.take()), vec![5], "staging does not clear the block's bit");
        assert!(g.stage(start + BINDLESS_POOL_BYTES, words).is_none(), "MiB 10 is not mirrored");
        assert!(g.stage(start - 32, words).is_none());
        let next = g.stage(start, words).unwrap();
        assert_eq!(next.copy.dst_off, 0);
        assert_ne!(next.copy.src_off, s.copy.src_off, "each staged slot has its own region");
    }

    #[test]
    fn leases_keep_the_buffers_and_give_back_their_region() {
        let mut staging = vec![0u8; (8 * KIB) as usize];
        let bufs = fake_bufs(&mut staging);
        let (_, t) = bufs.ring().alloc(4 * KIB, 256).unwrap();
        let lease = RingLease { bufs: Arc::clone(&bufs), ticket: t };
        assert_eq!(Arc::strong_count(&bufs), 2);
        assert_eq!(bufs.ring().free(), 4 * KIB);
        drop(lease);
        assert_eq!(bufs.ring().free(), 8 * KIB);
        assert_eq!(Arc::strong_count(&bufs), 1);
    }

    #[test]
    fn prepare_keeps_unstaged_blocks_dirty_on_partial_and_zero_staging_then_drains_after_release() {
        let mut pool = vec![0u8; 8 * KIB as usize];
        // One 2 KiB block of staging room for two dirty blocks (4 KiB total).
        let mut staging = vec![0u8; BLOCK as usize];
        let mut g = fake_engine(&pool, &mut staging);
        let d = Dirty::new();

        // Block 0 has an older write; block 2 holds the new view slot.
        pool[0..32].fill(0x11);
        pool[2 * BLOCK as usize..2 * BLOCK as usize + 32].fill(0x22);
        d.mark_slot(0);
        d.mark_slot(2 * BLOCK);

        // Partial progress: block 0 is staged, block 2 is restored to `dirty`.
        let p1 = g.prepare(&d);
        assert!(p1.lease.is_some());
        assert_eq!(p1.bytes, BLOCK);
        assert_eq!(p1.regions.len(), 1);
        assert_eq!(p1.regions[0].dst_offset, 0);
        assert_eq!(&staging[0..32], &[0x11u8; 32]);
        assert!(!marked(&d, 0));
        assert!(marked(&d, 2), "deferred block must stay dirty");

        // Zero progress while `p1.lease` still holds the only 2 KiB of room.
        let p2 = g.prepare(&d);
        assert!(p2.lease.is_none());
        assert!(p2.regions.is_empty());
        assert!(marked(&d, 2), "zero-room deferral must keep block dirty");

        // Releasing the first lease frees the 2 KiB ring so the deferred view block stages cleanly.
        drop(p1);
        let p3 = g.prepare(&d);
        assert!(p3.lease.is_some());
        assert_eq!(p3.bytes, BLOCK);
        assert_eq!(p3.regions.len(), 1);
        assert_eq!(p3.regions[0].dst_offset, 2 * BLOCK);
        assert_eq!(&staging[0..32], &[0x22u8; 32]);
        assert!(!d.any());
    }
}
