//! Slot 2 on demand (`dev.slot2_demand`): the title's pool-2 GPU heap
//! (`mem_pool2_allocator`, 2,199 MiB on Series X unless `pool_sizes` grows it) is only reserved,
//! and the card backs it in 64 MiB chunks while something lives in them.
//!
//! The heap's five allocator functions (vtable `0x1461883a0` slots 0, 2, 9, 16 and 39, the only
//! ones that take `g_MemPool2Lock`) are replaced whole by [`alloc_low`], [`free`], [`get_size`],
//! [`largest_free`] and [`alloc_high`]. Small allocations stay inside one 64 MiB chunk of their
//! class; one larger than a chunk, or CPU-only, gets a span of whole chunks of its own. A chunk is
//! given back when its last allocation is freed.
//!
//! A CPU-only allocation lives in plain RAM the card is never shown: the pipeline cache's shader
//! code (`gfxPipelineCache_Load`, about 246 MiB), which only our translator reads. The title's
//! other CPU-side slot-2 users (tiled texture sources, the shadow cache's backing) are read by the
//! card at their title addresses here, so they stay card memory.
//!
//! The same vtable serves the sub-heap the title carves for ray-tracing structures
//! (`gfx_pool2_subheap`): its arena hands out offsets in memory that is already backed (the carve,
//! one allocation of the heap's) and commits nothing.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

/// The span the card backs at once.
pub const CHUNK: u64 = 64 << 20;

/// Sub-heap failures logged one by one, the first ones.
const SUB_FAILURES_TOLD: u64 = 20;

/// Fields of the title's `sysMemPool2Allocator` (constructor `0x145b1a7d0`, 0xa0 bytes).
const BASE: usize = 0x20;
const CAPACITY: usize = 0x30;
/// `sysMemExtentAllocator` at +0x38: bytes handed out at the low end (read by slot 12,
/// `GetMemoryUsed`), the end of the low end's room (slot 14 `GetMemoryAvailable` returns it less
/// the former) and the bytes handed out at the high end.
const ALLOCATED: usize = 0x58;
const END_OFFSET: usize = 0x60;
const HIGH_BYTES: usize = 0x70;

/// Where chunks come from: card memory at the title address, or RAM the card is not shown.
pub trait Backing {
    fn commit(&mut self, at: u64, len: u64, cpu_only: bool) -> bool;
    fn release(&mut self, at: u64, len: u64, cpu_only: bool);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Free,
    GpuSmall,
    CpuSmall,
    LargeGpu,
    LargeCpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Extent {
    off: u64,
    len: u64,
}

#[derive(Debug, Clone)]
struct Chunk {
    kind: Kind,
    /// Allocations in a small chunk, low and high end.
    live: u32,
    /// Bytes committed, on the first chunk of what was committed at once.
    commit: u64,
    /// The longest of `free`, offsets from the chunk's start.
    max_free: u64,
    free: Vec<Extent>,
}

impl Chunk {
    const FREE: Chunk = Chunk {
        kind: Kind::Free,
        live: 0,
        commit: 0,
        max_free: 0,
        free: Vec::new(),
    };
}

#[derive(Debug, Clone, Copy)]
struct Live {
    bytes: u64,
    chunk: u32,
    chunks: u32,
    large: bool,
    /// From the high end: never freed (the title's own allocator ignores frees of them too).
    permanent: bool,
    cpu_only: bool,
}

#[derive(Debug)]
struct Arena {
    guest: usize,
    base: u64,
    capacity: u64,
    root: bool,
    /// A sub-heap's: the bytes of the heap's allocation it lies on (the ray-tracing carve).
    carve: u64,
    low: u64,
    high: u64,
    /// The most of `low + high` at once.
    peak: u64,
    /// The heap's own arena only.
    chunks: Vec<Chunk>,
    /// A sub-heap's.
    flat: Vec<Extent>,
    live: BTreeMap<u64, Live>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub heap_bytes: u64,
    pub gpu_bytes: u64,
    pub gpu_peak: u64,
    pub cpu_bytes: u64,
    pub cpu_peak: u64,
    pub commits: u64,
    pub releases: u64,
    pub refused: u64,
    /// Allocations that returned no memory: from the heap's own arena, and from a sub-heap's
    /// (the ray-tracing carve's flat arena, whose callers skip the structure when it is full).
    pub failed_root: u64,
    pub failed_sub: u64,
    pub live: u64,
    pub cpu_only_allocations: u64,
    pub subheaps: u64,
    pub subheaps_dropped: u64,
    /// The carves live sub-heaps lie on, backed whole.
    pub carve_bytes: u64,
    /// What live sub-heaps hand out now, and the most any sub-heap held at once (dropped ones too).
    pub subheap_used: u64,
    pub subheap_peak: u64,
}

fn align_up(v: u64, a: u64) -> Option<u64> {
    Some(v.checked_add(a - 1)? & !(a - 1))
}

fn max_len(free: &[Extent]) -> u64 {
    free.iter().map(|e| e.len).max().unwrap_or(0)
}

/// Takes `[at, at + len)` out of `free[i]`, which holds it.
fn take(free: &mut Vec<Extent>, i: usize, at: u64, len: u64) {
    let Extent { off, len: flen } = free[i];
    let (left, right) = (at > off, at + len < off + flen);
    match (left, right) {
        (true, true) => {
            free[i].len = at - off;
            free.insert(
                i + 1,
                Extent {
                    off: at + len,
                    len: off + flen - (at + len),
                },
            );
        }
        (true, false) => free[i].len = at - off,
        (false, true) => {
            free[i] = Extent {
                off: at + len,
                len: off + flen - (at + len),
            }
        }
        (false, false) => {
            free.remove(i);
        }
    }
}

/// Puts `[off, off + len)` back, joined with its neighbours.
fn give(free: &mut Vec<Extent>, off: u64, len: u64) {
    let mut i = free.partition_point(|e| e.off < off);
    free.insert(i, Extent { off, len });
    if i > 0 && free[i - 1].off + free[i - 1].len == off {
        free[i - 1].len += len;
        free.remove(i);
        i -= 1;
    }
    if i + 1 < free.len() && free[i].off + free[i].len == free[i + 1].off {
        free[i].len += free[i + 1].len;
        free.remove(i + 1);
    }
}

/// The lowest-waste extent `need` bytes fit in at `align`: index and aligned offset.
fn best_fit(free: &[Extent], need: u64, align: u64) -> Option<(usize, u64)> {
    free.iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let at = align_up(e.off, align)?;
            (at.checked_add(need)? <= e.off + e.len).then(|| (i, at, e.len - need))
        })
        .min_by_key(|&(_, _, waste)| waste)
        .map(|(i, at, _)| (i, at))
}

/// The highest place `size` bytes fit at `align`, from the top: index and offset.
fn top_fit(free: &[Extent], size: u64, align: u64) -> Option<(usize, u64)> {
    free.iter().enumerate().rev().find_map(|(i, e)| {
        let end = e.off + e.len;
        let at = end.checked_sub(size)? & !(align - 1);
        (at >= e.off).then_some((i, at))
    })
}

/// # Safety
/// `guest` is a live allocator object of the title's.
unsafe fn read(guest: usize, at: usize) -> u64 {
    // SAFETY: the caller's.
    unsafe { ((guest + at) as *const u64).read_unaligned() }
}

/// # Safety
/// As [`read`]; the field is 8-byte aligned (the object is, `0x145b1a75a` asks for 8).
unsafe fn write(guest: usize, at: usize, value: u64) {
    // SAFETY: the caller's; the title reads these fields without its lock, so whole stores.
    unsafe { AtomicU64::from_ptr((guest + at) as *mut u64) }.store(value, Ordering::Release);
}

impl Arena {
    fn chunk_len(&self, c: u32) -> u64 {
        CHUNK.min(self.capacity - u64::from(c) * CHUNK)
    }

    /// The title's own fields, as its allocator would leave them: the free bytes are the room
    /// between the low and high ends, which is at least the largest free run.
    ///
    /// # Safety
    /// `self.guest` is live.
    unsafe fn sync(&self) {
        let end = self.capacity.saturating_sub(self.high);
        // SAFETY: the caller's.
        unsafe {
            write(self.guest, END_OFFSET, end);
            write(self.guest, ALLOCATED, self.low.min(end));
            write(self.guest, HIGH_BYTES, self.high);
        }
    }

    fn largest_free(&self) -> u64 {
        if !self.root {
            return max_len(&self.flat);
        }
        let mut best = 0;
        let mut run = 0;
        for (c, chunk) in self.chunks.iter().enumerate() {
            if chunk.kind == Kind::Free {
                run += self.chunk_len(c as u32);
                best = best.max(run);
            } else {
                run = 0;
                if chunk.kind == Kind::GpuSmall {
                    best = best.max(chunk.max_free);
                }
            }
        }
        best
    }

    fn insert(&mut self, va: u64, live: Live) {
        assert!(
            self.live.insert(va, live).is_none(),
            "slot 2: {va:#x} handed out twice"
        );
        if live.permanent {
            self.high += live.bytes;
        } else {
            self.low += live.bytes;
        }
        self.peak = self.peak.max(self.low + self.high);
    }
}

pub struct Heap<B> {
    backing: B,
    base: u64,
    bytes: u64,
    /// The heap's own allocator object, the first one called at the heap's base (the title
    /// builds it at boot, before any sub-heap; a carve can start at the same address).
    root: Option<usize>,
    arenas: HashMap<usize, Arena>,
    stats: Stats,
}

impl<B: Backing> Heap<B> {
    pub fn new(backing: B) -> Self {
        Heap {
            backing,
            base: 0,
            bytes: 0,
            root: None,
            arenas: HashMap::new(),
            stats: Stats::default(),
        }
    }

    /// The reservation the heap's allocator is built over.
    pub fn reserved(&mut self, base: u64, bytes: u64) {
        assert!(
            self.base == 0,
            "slot 2: a second heap at {base:#x}, the first at {:#x}",
            self.base
        );
        self.base = base;
        self.bytes = bytes;
        self.stats.heap_bytes = bytes;
    }

    pub fn stats(&self) -> Stats {
        let mut s = self.stats;
        s.live = self.arenas.values().map(|a| a.live.len() as u64).sum();
        for a in self.arenas.values().filter(|a| a.carve != 0) {
            s.carve_bytes += a.carve;
            s.subheap_used += a.low + a.high;
            s.subheap_peak = s.subheap_peak.max(a.peak);
        }
        s
    }

    fn in_heap(&self, at: u64) -> bool {
        self.base != 0 && (self.base..self.base + self.bytes).contains(&at)
    }

    /// The arena of the allocator at `guest`, made on its first call.
    ///
    /// # Safety
    /// `guest` is a live allocator object of the title's.
    unsafe fn arena(&mut self, guest: usize) -> &mut Arena {
        // SAFETY: the caller's.
        let (base, capacity) = unsafe { (read(guest, BASE), read(guest, CAPACITY)) };
        if let Some(a) = self.arenas.get(&guest) {
            if a.root {
                assert!(
                    a.base == base && a.capacity == capacity,
                    "slot 2: the heap's allocator moved to {base:#x}+{capacity:#x} from {:#x}+{:#x}",
                    a.base,
                    a.capacity
                );
            } else if a.base != base || a.capacity != capacity {
                // A sub-heap destroyed and another one built in its place: the title frees the
                // old one's carve first, which drops its arena; this one outlived it.
                tracing::warn!(
                    guest = format_args!("{guest:#x}"),
                    from = format_args!("{:#x}+{:#x}", a.base, a.capacity),
                    to = format_args!("{base:#x}+{capacity:#x}"),
                    live = a.live.len(),
                    "slot 2: a sub-heap is built again in place"
                );
                if let Some(gone) = self.arenas.remove(&guest).filter(|a| a.carve != 0) {
                    self.stats.subheap_peak = self.stats.subheap_peak.max(gone.peak);
                }
                self.stats.subheaps_dropped += 1;
            }
        }
        if !self.arenas.contains_key(&guest) {
            let root = match self.root {
                Some(r) => r == guest,
                None => base == self.base && self.base != 0,
            };
            let mut carve = 0;
            if root {
                self.root = Some(guest);
                assert!(
                    capacity <= self.bytes,
                    "slot 2: the heap's allocator holds {capacity:#x} bytes of a {:#x}-byte reservation",
                    self.bytes
                );
            } else if self.in_heap(base) {
                let inside = self.arenas.values().find(|a| a.root).and_then(|r| {
                    r.live
                        .range(..=base)
                        .next_back()
                        .filter(|(va, l)| base + capacity <= **va + l.bytes)
                });
                let Some((_, on)) = inside else {
                    panic!(
                        "slot 2: an allocator at {base:#x}+{capacity:#x} lies in the heap outside anything it handed out"
                    );
                };
                carve = on.bytes;
                self.stats.subheaps += 1;
            }
            let chunks = if root {
                vec![Chunk::FREE; capacity.div_ceil(CHUNK) as usize]
            } else {
                Vec::new()
            };
            let flat = if root || capacity == 0 {
                Vec::new()
            } else {
                vec![Extent {
                    off: 0,
                    len: capacity,
                }]
            };
            self.arenas.insert(
                guest,
                Arena {
                    guest,
                    base,
                    capacity,
                    root,
                    carve,
                    low: 0,
                    high: 0,
                    peak: 0,
                    chunks,
                    flat,
                    live: BTreeMap::new(),
                },
            );
        }
        self.arenas.get_mut(&guest).expect("just made")
    }

    fn commit(backing: &mut B, stats: &mut Stats, at: u64, len: u64, cpu_only: bool) -> bool {
        if !backing.commit(at, len, cpu_only) {
            stats.refused += 1;
            tracing::error!(
                at = format_args!("{at:#x}"),
                mb = len >> 20,
                cpu_only,
                "slot 2: a chunk could not be backed; the allocation fails"
            );
            return false;
        }
        stats.commits += 1;
        let (now, peak) = if cpu_only {
            (&mut stats.cpu_bytes, &mut stats.cpu_peak)
        } else {
            (&mut stats.gpu_bytes, &mut stats.gpu_peak)
        };
        *now += len;
        *peak = (*peak).max(*now);
        true
    }

    fn release(backing: &mut B, stats: &mut Stats, at: u64, len: u64, cpu_only: bool) {
        backing.release(at, len, cpu_only);
        stats.releases += 1;
        let now = if cpu_only {
            &mut stats.cpu_bytes
        } else {
            &mut stats.gpu_bytes
        };
        *now -= len;
    }

    /// Bytes from `at` to the end of `count` chunks, cut at the heap's end.
    fn commit_len(a: &Arena, c: u32, count: u32) -> u64 {
        let start = u64::from(c) * CHUNK;
        (start + u64::from(count) * CHUNK).min(a.capacity) - start
    }

    /// A small allocation in a chunk of its class: the lowest-waste fit (`high`: the highest place
    /// in the highest chunk), or a fresh chunk.
    fn small(&mut self, guest: usize, size: u64, align: u64, cpu_only: bool, high: bool) -> u64 {
        let want = if cpu_only {
            Kind::CpuSmall
        } else {
            Kind::GpuSmall
        };
        let Heap {
            backing,
            stats,
            arenas,
            ..
        } = self;
        let a = arenas.get_mut(&guest).expect("made by the caller");
        let mut found: Option<(u32, usize, u64)> = None;
        if high {
            for c in (0..a.chunks.len() as u32).rev() {
                let chunk = &a.chunks[c as usize];
                if chunk.kind == want && chunk.max_free >= size {
                    if let Some((i, at)) = top_fit(&chunk.free, size, align) {
                        found = Some((c, i, at));
                        break;
                    }
                } else if chunk.kind == Kind::Free && a.chunk_len(c) >= size {
                    break;
                }
            }
        } else {
            let mut waste = u64::MAX;
            for (c, chunk) in a.chunks.iter().enumerate() {
                if chunk.kind != want || chunk.max_free < size {
                    continue;
                }
                if let Some((i, at)) = best_fit(&chunk.free, size, align) {
                    let w = chunk.free[i].len - size;
                    if w < waste {
                        waste = w;
                        found = Some((c as u32, i, at));
                    }
                }
            }
        }
        let (c, i, at) = match found {
            Some(f) => f,
            None => {
                let mut free = (0..a.chunks.len() as u32)
                    .filter(|&c| a.chunks[c as usize].kind == Kind::Free && a.chunk_len(c) >= size);
                let Some(c) = (if high { free.next_back() } else { free.next() }) else {
                    return 0;
                };
                let len = a.chunk_len(c);
                if !Self::commit(backing, stats, a.base + u64::from(c) * CHUNK, len, cpu_only) {
                    return 0;
                }
                a.chunks[c as usize] = Chunk {
                    kind: want,
                    live: 0,
                    commit: len,
                    max_free: len,
                    free: vec![Extent { off: 0, len }],
                };
                let at = if high { (len - size) & !(align - 1) } else { 0 };
                (c, 0, at)
            }
        };
        let chunk = &mut a.chunks[c as usize];
        // From the high end the room above the allocation goes with it, as the title's own does.
        let bytes = if high {
            chunk.free[i].off + chunk.free[i].len - at
        } else {
            size
        };
        take(&mut chunk.free, i, at, bytes);
        chunk.max_free = max_len(&chunk.free);
        chunk.live += 1;
        let va = a.base + u64::from(c) * CHUNK + at;
        a.insert(
            va,
            Live {
                bytes,
                chunk: c,
                chunks: 1,
                large: false,
                permanent: high,
                cpu_only,
            },
        );
        if cpu_only {
            stats.cpu_only_allocations += 1;
        }
        va
    }

    /// A span of whole free chunks: the lowest-waste run (`high`: the highest), committed at once.
    fn large(&mut self, guest: usize, size: u64, align: u64, cpu_only: bool, high: bool) -> u64 {
        let Heap {
            backing,
            stats,
            arenas,
            ..
        } = self;
        let a = arenas.get_mut(&guest).expect("made by the caller");
        let align = align.max(CHUNK);
        let n = a.chunks.len() as u32;
        let Ok(need) = u32::try_from(size.div_ceil(CHUNK)) else {
            return 0;
        };
        if need == 0 || need > n {
            return 0;
        }
        let fits = |c: u32| {
            (u64::from(c) * CHUNK).is_multiple_of(align)
                && (c..c + need).all(|k| a.chunks[k as usize].kind == Kind::Free)
                && Self::commit_len(a, c, need) >= size
        };
        let chosen = if high {
            (0..=n - need).rev().find(|&c| fits(c))
        } else {
            // The run of free chunks wasting the fewest chunks.
            let mut best: Option<(u32, u32)> = None;
            let mut c = 0;
            while c < n {
                if a.chunks[c as usize].kind != Kind::Free {
                    c += 1;
                    continue;
                }
                let start = c;
                while c < n && a.chunks[c as usize].kind == Kind::Free {
                    c += 1;
                }
                if let Some(first) = (start..c).find(|&k| k + need <= c && fits(k)) {
                    let waste = (c - start) - need;
                    if best.is_none_or(|(_, w)| waste < w) {
                        best = Some((first, waste));
                    }
                }
            }
            best.map(|(c, _)| c)
        };
        let Some(c) = chosen else {
            return 0;
        };
        let len = Self::commit_len(a, c, need);
        let va = a.base + u64::from(c) * CHUNK;
        if !Self::commit(backing, stats, va, len, cpu_only) {
            return 0;
        }
        let kind = if cpu_only {
            Kind::LargeCpu
        } else {
            Kind::LargeGpu
        };
        for k in c..c + need {
            a.chunks[k as usize] = Chunk {
                kind,
                ..Chunk::FREE
            };
        }
        a.chunks[c as usize].commit = len;
        a.insert(
            va,
            Live {
                bytes: len,
                chunk: c,
                chunks: need,
                large: true,
                permanent: high,
                cpu_only,
            },
        );
        if cpu_only {
            stats.cpu_only_allocations += 1;
        }
        va
    }

    fn flat(&mut self, guest: usize, size: u64, align: u64, high: bool) -> u64 {
        let a = self.arenas.get_mut(&guest).expect("made by the caller");
        let fit = if high {
            top_fit(&a.flat, size, align)
        } else {
            best_fit(&a.flat, size, align)
        };
        let Some((i, at)) = fit else {
            return 0;
        };
        let bytes = if high {
            a.flat[i].off + a.flat[i].len - at
        } else {
            size
        };
        take(&mut a.flat, i, at, bytes);
        let va = a.base + at;
        a.insert(
            va,
            Live {
                bytes,
                chunk: 0,
                chunks: 0,
                large: false,
                permanent: high,
                cpu_only: false,
            },
        );
        va
    }

    /// Slot 0, `sysMemPool2Allocator::Allocate` (`0x14221a620`).
    ///
    /// # Safety
    /// `guest` is a live allocator object of the title's.
    pub unsafe fn alloc_low(&mut self, guest: usize, size: u64, align: u64, cpu_only: bool) -> u64 {
        let size = size.max(1);
        // `0x1410ca6d0` takes an alignment under 5 as 4.
        let align = match align {
            0 => 0x10,
            1..5 => 4,
            a => a,
        };
        assert!(
            align.is_power_of_two(),
            "slot 2: Allocate({size:#x}, {align:#x}): the alignment is no power of two"
        );
        let Some(need) = align_up(size, align) else {
            return 0;
        };
        // SAFETY: the caller's.
        unsafe { self.alloc(guest, need, align, cpu_only, false) }
    }

    /// Slot 39, `AllocateHigh` (`0x14221a6e0`).
    ///
    /// # Safety
    /// As [`Heap::alloc_low`].
    pub unsafe fn alloc_high(
        &mut self,
        guest: usize,
        size: u64,
        align: u64,
        cpu_only: bool,
    ) -> u64 {
        assert!(
            align.is_power_of_two(),
            "slot 2: AllocateHigh({size:#x}, {align:#x}): the alignment is no power of two"
        );
        // SAFETY: the caller's.
        unsafe { self.alloc(guest, size.max(1), align, cpu_only, true) }
    }

    /// # Safety
    /// As [`Heap::alloc_low`].
    unsafe fn alloc(
        &mut self,
        guest: usize,
        size: u64,
        align: u64,
        cpu_only: bool,
        high: bool,
    ) -> u64 {
        // SAFETY: the caller's.
        let a = unsafe { self.arena(guest) };
        let (root, capacity) = (a.root, a.capacity);
        let va = if size > capacity {
            0
        } else if !root {
            self.flat(guest, size, align, high)
        } else if cpu_only || size > CHUNK || align > CHUNK {
            self.large(guest, size, align, cpu_only, high)
        } else {
            self.small(guest, size, align, cpu_only, high)
        };
        let a = &self.arenas[&guest];
        if va == 0 {
            if root {
                self.stats.failed_root += 1;
            } else {
                self.stats.failed_sub += 1;
                if self.stats.failed_sub <= SUB_FAILURES_TOLD {
                    tracing::info!(
                        size = format_args!("{size:#x}"),
                        align = format_args!("{align:#x}"),
                        high,
                        capacity_mb = a.capacity >> 20,
                        used_mb = (a.low + a.high) >> 20,
                        largest_free = format_args!("{:#x}", max_len(&a.flat)),
                        extents = a.flat.len(),
                        n = self.stats.failed_sub,
                        "slot 2: a sub-heap had no room (the title's callers skip the structure, as with its own allocator)"
                    );
                }
            }
        }
        // SAFETY: the caller's.
        unsafe { a.sync() };
        va
    }

    /// Slot 2, `Free` (`0x1453ea000`): unknown addresses and high-end ones are ignored, as the
    /// title's own allocator does.
    ///
    /// # Safety
    /// As [`Heap::alloc_low`].
    pub unsafe fn free(&mut self, guest: usize, va: u64) {
        let Heap {
            backing,
            stats,
            arenas,
            ..
        } = self;
        let Some(a) = arenas.get_mut(&guest) else {
            return;
        };
        let Some(live) = a.live.get(&va).copied().filter(|l| !l.permanent) else {
            return;
        };
        a.live.remove(&va);
        a.low -= live.bytes;
        if !a.root {
            give(&mut a.flat, va - a.base, live.bytes);
        } else if live.large {
            for k in live.chunk..live.chunk + live.chunks {
                a.chunks[k as usize] = Chunk::FREE;
            }
            Self::release(backing, stats, va, live.bytes, live.cpu_only);
        } else {
            let start = a.base + u64::from(live.chunk) * CHUNK;
            let chunk = &mut a.chunks[live.chunk as usize];
            chunk.live -= 1;
            if chunk.live == 0 {
                let (len, cpu) = (chunk.commit, chunk.kind == Kind::CpuSmall);
                *chunk = Chunk::FREE;
                Self::release(backing, stats, start, len, cpu);
            } else {
                give(&mut chunk.free, va - start, live.bytes);
                chunk.max_free = max_len(&chunk.free);
            }
        }
        // SAFETY: the caller's.
        unsafe { a.sync() };
        let root = a.root;
        if root {
            // A sub-heap on what was just freed goes with it.
            let gone: Vec<usize> = arenas
                .iter()
                .filter(|(_, s)| !s.root && (va..va + live.bytes).contains(&s.base))
                .map(|(&g, _)| g)
                .collect();
            for g in gone {
                if let Some(gone) = arenas.remove(&g).filter(|a| a.carve != 0) {
                    stats.subheap_peak = stats.subheap_peak.max(gone.peak);
                }
                stats.subheaps_dropped += 1;
            }
        }
    }

    /// Slot 9, `GetSize` (`0x145092470`): 0 for unknown and high-end addresses.
    pub fn get_size(&self, guest: usize, va: u64) -> u64 {
        self.arenas
            .get(&guest)
            .and_then(|a| a.live.get(&va))
            .filter(|l| !l.permanent)
            .map_or(0, |l| l.bytes)
    }

    /// Slot 16, `GetLargestAvailableBlock` (`0x144ee2960`): the longest run of free chunks or the
    /// largest hole in a card chunk.
    ///
    /// # Safety
    /// As [`Heap::alloc_low`].
    pub unsafe fn largest_free(&mut self, guest: usize) -> u64 {
        // SAFETY: the caller's.
        unsafe { self.arena(guest) }.largest_free()
    }
}

/// Chunks of card memory from unified memory's pools at the title address, and RAM.
#[derive(Default)]
pub struct Um {
    /// The pool behind each card chunk or span, by address.
    pools: HashMap<u64, u32>,
}

impl Backing for Um {
    fn commit(&mut self, at: u64, len: u64, cpu_only: bool) -> bool {
        if cpu_only {
            if let Err(refused) = pengvin_linux::mem::commit(
                at as usize,
                len as usize,
                pengvin_linux::mem::Access::ReadWrite,
            ) {
                tracing::error!(
                    at = format_args!("{at:#x}"),
                    ?refused,
                    "slot 2: RAM for a CPU-only span refused"
                );
                return false;
            }
            if !pengvin_gpu::um::cpu_only(at as usize, len as usize) {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    mb = len >> 20,
                    "slot 2: CPU-only RAM not registered as such (the registry is full); the card is not told when it is given an address there"
                );
            }
            return true;
        }
        let Some((id, _)) =
            pengvin_gpu::um::pool(len, true, true, pengvin_gpu::um::Origin::TitleCommitted)
        else {
            return false;
        };
        use pengvin_gpu::mapping_record as record;
        record::asked(
            record::Kind::Committed,
            [record::Range {
                to: at,
                len,
                source: record::Source::Pool(id),
            }],
        );
        // Staged in order with the title's work, as its page mappings are: a release of the
        // chunk before this one and its unmap still waiting cannot land after it.
        let shown = pengvin_gpu::um::defer_in_order(|| {
            pengvin_gpu::um::show_pages(id, 0, len as usize, at as usize)
        });
        if !shown {
            pengvin_gpu::um::pool_gone(id);
            return false;
        }
        self.pools.insert(at, id);
        true
    }

    fn release(&mut self, at: u64, len: u64, cpu_only: bool) {
        if cpu_only {
            pengvin_gpu::um::cpu_only_released(at as usize, len as usize);
            // The title freed it: nothing of its holds the pages any more.
            if let Err(refused) = pengvin_linux::mem::decommit(at as usize, len as usize) {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    ?refused,
                    "slot 2: a CPU-only span's RAM kept"
                );
            }
            return;
        }
        let Some(id) = self.pools.remove(&at) else {
            return;
        };
        use pengvin_gpu::mapping_record as record;
        record::asked(
            record::Kind::Released,
            [record::Range {
                to: at,
                len,
                source: record::Source::Hidden,
            }],
        );
        // The card may still read the chunk in work submitted before the title's free: its
        // unmap waits in order behind that work, and the pool, let go of first, goes with it.
        pengvin_gpu::um::pool_gone(id);
        pengvin_gpu::um::defer_in_order(|| {
            pengvin_gpu::um::hide_pages(
                at as usize,
                len as usize,
                pengvin_gpu::host_rt::Hider::Release,
            )
        });
    }
}

static HEAP: LazyLock<Mutex<Heap<Um>>> = LazyLock::new(|| Mutex::new(Heap::new(Um::default())));

fn heap() -> MutexGuard<'static, Heap<Um>> {
    HEAP.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// Set around the pipeline cache's code allocation: the next slot-2 allocation on this thread
    /// is CPU-only.
    static CPU_ONLY: Cell<bool> = const { Cell::new(false) };
}

fn take_cpu_only() -> bool {
    CPU_ONLY.with(|c| c.replace(false))
}

/// `grcGpuHeap_AllocPool2` (`0x14221ad20`), called by [`pipeline_cache_alloc`].
static ALLOC_POOL2: AtomicUsize = AtomicUsize::new(0);

pub fn set_alloc_pool2(at: usize) {
    ALLOC_POOL2.store(at, Ordering::Release);
}

/// In place of `gfxPipelineCache_Load`'s call of `grcGpuHeap_AllocPool2` for its shader code
/// (`0x14248ee5e`, rcx = the code section's size, rdx = 0x100).
pub extern "win64" fn pipeline_cache_alloc(size: u64, align: u64) -> u64 {
    // SAFETY: the title's function, by `set_alloc_pool2`, with this signature.
    let alloc = unsafe {
        std::mem::transmute::<usize, extern "win64" fn(u64, u64) -> u64>(
            ALLOC_POOL2.load(Ordering::Acquire),
        )
    };
    let before = CPU_ONLY.with(|c| c.replace(true));
    let va = alloc(size, align);
    CPU_ONLY.with(|c| c.set(before));
    va
}

/// In place of the call at `0x141e1d4d6` that makes the heap: `XMemVirtualAlloc` with the
/// heap's own arguments, reserved only.
pub extern "win64" fn reserve_heap(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let at = crate::modules::xmem::virtual_alloc(base, size, kind, flags, protect, true);
    if !at.is_null() {
        heap().reserved(at as u64, size as u64);
        tracing::info!(
            at = format_args!("{at:p}"),
            mb = size >> 20,
            "slot 2: the heap is reserved; the card backs it chunk by chunk (dev.slot2_demand)"
        );
    }
    at
}

pub extern "win64" fn alloc_low(guest: usize, size: u64, align: u64) -> u64 {
    let cpu_only = take_cpu_only();
    // SAFETY: the title calls it on its allocator object.
    unsafe { heap().alloc_low(guest, size, align, cpu_only) }
}

pub extern "win64" fn alloc_high(guest: usize, size: u64, align: u64) -> u64 {
    let cpu_only = take_cpu_only();
    // SAFETY: as in `alloc_low`.
    unsafe { heap().alloc_high(guest, size, align, cpu_only) }
}

pub extern "win64" fn free(guest: usize, va: u64) {
    if va != 0 {
        // SAFETY: as in `alloc_low`.
        unsafe { heap().free(guest, va) }
    }
}

pub extern "win64" fn get_size(guest: usize, va: u64) -> u64 {
    if va == 0 {
        return 0;
    }
    heap().get_size(guest, va)
}

pub extern "win64" fn largest_free(guest: usize) -> u64 {
    // SAFETY: as in `alloc_low`.
    unsafe { heap().largest_free(guest) }
}

pub fn stats() -> Stats {
    heap().stats()
}

/// A `slot2:` line in the log every 5 s.
pub fn tell_every_5s() {
    let spawned = std::thread::Builder::new()
        .name("slot2-stats".into())
        .spawn(|| {
            let mut last = Stats::default();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(5));
                let s = stats();
                if s == last {
                    continue;
                }
                last = s;
                let mb = |b: u64| b >> 20;
                tracing::info!(
                    heap_mb = mb(s.heap_bytes),
                    card_mb = mb(s.gpu_bytes),
                    card_peak_mb = mb(s.gpu_peak),
                    ram_mb = mb(s.cpu_bytes),
                    ram_peak_mb = mb(s.cpu_peak),
                    unbacked_mb = mb(s.heap_bytes.saturating_sub(s.gpu_bytes + s.cpu_bytes)),
                    live = s.live,
                    commits = s.commits,
                    releases = s.releases,
                    refused = s.refused,
                    failed_root = s.failed_root,
                    failed_sub = s.failed_sub,
                    cpu_only_allocations = s.cpu_only_allocations,
                    subheaps = s.subheaps,
                    subheaps_dropped = s.subheaps_dropped,
                    carve_mb = mb(s.carve_bytes),
                    subheap_used_mb = mb(s.subheap_used),
                    subheap_peak_mb = mb(s.subheap_peak),
                    "slot2:"
                );
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(%e, "slot 2: no stats thread");
    }
}

#[cfg(test)]
mod tests;
