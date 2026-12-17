//! Card memory for the NV05 pager's blocks of placed chunks (`dev.pager_vram`).
//!
//! A block of placed chunks (2 MiB, the pager backing's block) has its window-B view moved to card
//! memory once, when the block is made or first holds placed chunks ([`bind`]), and kept so for as
//! long as it holds them: the card reads its own memory at the title's B addresses, the title's
//! CPU keeps its RAM at window A (`um::map_gpu_only_keep_cpu`). The card memory comes in slabs of
//! up to [`SLAB`] bytes of resizable-BAR memory with a CPU mapping (`um::pager_memory`) and a
//! buffer over it for copies; a block takes one [`BLOCK`] of a slab, aligned. [`unbind`] shows the
//! card the RAM again and gives the block's card memory back once the submissions active then have
//! finished, and the uploads staged before then are done.
//!
//! The bytes reach card memory by the card's copies at the next prologue, before the next
//! submission's work and after the earlier work of the prologue's lane ([`record`]); every
//! submission with work waits for the prologue before it.
//! - At a placement ([`place`]) the card copies the chunk from window A, which it reads through
//!   the identity buffers (the app shows it A, which the title asked for without GPU access), as
//!   it is when the copy runs: nothing of the card reads a chunk's extent before its placement
//!   (the pager hands an extent out again only after the submissions active at its release
//!   finish and the uploads taken by then are done). The title's threads copy nothing. Some pieces
//!   are copied on the CPU through the slab's mapping at once instead ([`copy_fenced`]): a piece
//!   the card cannot read at A (CPU-only, or under no identity buffer, or whose show at A the
//!   driver refused); and every piece placed while a list with a memory wait the card runs was
//!   sent and the card has not passed it (`d3d12x::queue::card_waits_running`), since a memory
//!   write the title makes after the placement may let that list run with no prologue between.
//!   The title may reset or drop such a list while the card still holds it, so the queue counts it
//!   until the card reaches its point. Every other list goes with a prologue recorded at its send,
//!   after the placements before it.
//! - A write of the title's after placement is [`stage`]d (its bytes snapshotted), so earlier work
//!   of the lane reads the old bytes and later work the new ones. While a list with a memory wait
//!   the card runs is out, the bytes also go to card memory at once, as a placement's do.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::d3d12x::accounts::BudgetSample;
use crate::um::PagerHeap;

/// A block of the pager's backing, moved whole.
pub const BLOCK: usize = 2 << 20;
/// Card memory made at once.
pub const SLAB: usize = 64 << 20;
const BLOCKS_PER_SLAB: u32 = (SLAB / BLOCK) as u32;
const GROWTH: u64 = SLAB as u64;
pub const SPARE_BLOCKS: usize = GROWTH as usize / BLOCK;
/// The smallest staging buffer made for an upload.
const STAGING_MIN: u64 = 4 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pressure {
    Open,
    #[default]
    Tight,
    Drain,
}

#[derive(Default)]
struct Budget {
    pressure: Pressure,
    sampled: Option<Instant>,
    recovering: Option<Instant>,
    ceiling: u64,
}

impl Budget {
    fn update(&mut self, now: Instant, sample: BudgetSample, heap: Option<PagerHeap>, issued: u64) {
        let cold = self.sampled.replace(now).is_none();
        self.ceiling = issued;
        let (room, urgent) = heap.map_or((0, false), |heap| {
            let free = if sample.vram_total == 0 {
                heap.free
            } else {
                heap.free.min(sample.vram_total.saturating_sub(sample.vram_used))
            };
            (free.saturating_sub(heap.reserve), free < heap.headroom + GROWTH)
        });
        if sample.evicted_vram != 0 || urgent {
            self.pressure = Pressure::Drain;
            self.recovering = None;
            return;
        }
        let restart = !cold && self.pressure != Pressure::Open;
        if room < BLOCK as u64 || sample.gtt_deficit() != 0 || (restart && room / GROWTH <= 2) {
            self.pressure = Pressure::Tight;
            self.recovering = None;
            return;
        }
        if restart {
            self.pressure = Pressure::Tight;
            let since = *self.recovering.get_or_insert(now);
            if now.duration_since(since) < Duration::from_secs(1) {
                return;
            }
        }
        self.pressure = Pressure::Open;
        if self.recovering.is_some_and(|t| now.duration_since(t) >= Duration::from_secs(3)) {
            self.recovering = None;
        }
        self.ceiling += if self.recovering.is_some() { room.min(GROWTH) } else { room };
    }

    fn admits(&self, after: u64) -> bool {
        after <= self.ceiling && self.sampled.is_some_and(|at| at.elapsed() < Duration::from_millis(500))
    }
}

/// One block of a slab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Grant {
    slab: u32,
    index: u32,
}

struct Slab {
    blocks: u32,
    memory: u64,
    cpu: usize,
    buffer: u64,
    /// Its blocks whose CPU mapping was faulted in ([`prefault`]), a bit each: a block's before the
    /// CPU's first copy into it, not when the slab is made, since the card makes most copies and
    /// the CPU may make none, and only that block, since a copy never crosses a block's end.
    faulted: u32,
    /// Given back to the driver ([`release_free_slabs`]): its memory and buffer are gone and none
    /// of its blocks is free, bound or retiring.
    gone: bool,
}

const _: () = assert!(BLOCKS_PER_SLAB <= u32::BITS, "a bit of `Slab::faulted` per block");

/// A page of the CPU mapping: the unit of its first-touch faults.
const PAGE: usize = 4 << 10;

/// This thread's minor page faults so far (`getrusage(RUSAGE_THREAD)`); 0 if the call fails.
fn minor_faults() -> u64 {
    // SAFETY: an all-zero `rusage` is valid, and `getrusage` only writes it.
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `u` is a valid out pointer for the call.
    if unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut u) } != 0 {
        return 0;
    }
    u.ru_minflt as u64
}

/// Reads one byte of each page of `[at, at + len)`, lowest first, so the whole CPU mapping is
/// faulted in before any copy. The kernel maps card memory a page per fault and maps ahead only
/// upward (TTM's fault-around), while glibc's copy for some offsets walks downward: unfaulted,
/// such a copy takes a fault per 4 KiB. Returns the faults taken.
///
/// # Safety
/// `[at, at + len)` is readable.
unsafe fn prefault(at: usize, len: usize) -> u64 {
    let before = minor_faults();
    let mut page = at;
    while page < at + len {
        // SAFETY: the caller's; a byte read takes any address.
        std::hint::black_box(unsafe { std::ptr::read_volatile(page as *const u8) });
        page += PAGE;
    }
    minor_faults().saturating_sub(before)
}

/// A copy waiting for the card: what it copies and where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Write {
    /// Window-B address of its first byte.
    b: usize,
    slab: u32,
    /// Offset in the slab.
    offset: u64,
    data: Data,
}

/// What a waiting copy copies.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Data {
    /// A title write's bytes as they were when staged, copied from a staging buffer.
    Bytes(Vec<u8>),
    /// A placed chunk's piece: the bytes at window-A address `a` as they are when the copy runs,
    /// read through the identity buffer `buffer` at `offset`.
    Title { a: usize, buffer: u64, offset: u64, len: usize },
}

impl Write {
    fn len(&self) -> usize {
        match &self.data {
            Data::Bytes(bytes) => bytes.len(),
            Data::Title { len, .. } => *len,
        }
    }

    fn is_title(&self) -> bool {
        matches!(self.data, Data::Title { .. })
    }
}

/// Where [`place`] sent a placed chunk's bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    /// Bytes the card will copy from window A at the next prologue.
    pub card: u64,
    /// Bytes copied on the CPU at once: the card cannot read them at window A.
    pub cpu: u64,
    /// Bytes in no bound block: the card reads RAM there.
    pub outside: u64,
}

/// What the card memory did and holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Slabs made (total) and the bytes of those held now; slabs given back to the driver
    /// (total), and slabs made inside [`bind`] (on the binding thread: the reserve ran out).
    pub slabs: u64,
    pub slab_bytes: u64,
    pub slabs_freed: u64,
    pub slabs_made_in_bind: u64,
    pub pressure: Pressure,
    pub budget_skips: u64,
    /// The blocks' prefaults, made before the CPU's first copy into each: first-touch faults taken
    /// (one per 64 KiB expected: the kernel maps ahead 16 pages) and the time they took, in all.
    pub prefault_faults: u64,
    pub prefault_us: u64,
    /// Blocks bound now, and free in the slabs, and waiting for the card before reuse.
    pub bound: u64,
    pub free: u64,
    pub retiring: u64,
    /// Binds and unbinds made (totals), binds the driver refused, slabs that could not be made,
    /// and unbinds the driver refused. The card memory of each refused bind and refused unbind is
    /// kept out of use for good, a block each.
    pub binds: u64,
    pub unbinds: u64,
    pub refused: u64,
    pub no_memory: u64,
    pub stuck: u64,
    /// Writes staged and their bytes (totals), dropped by a release before they were sent, and
    /// staged now.
    pub staged: u64,
    pub staged_bytes: u64,
    pub cancelled: u64,
    pub pending: u64,
    /// Uploads recorded (prologues carrying waiting copies) and the bytes they copy, title writes'
    /// and placed chunks' (totals), and uploads whose staging buffer could not be made (their
    /// copies wait for the next).
    pub uploads: u64,
    pub uploaded_bytes: u64,
    pub upload_failed: u64,
    /// Placed chunks' pieces (totals) and their bytes: waiting for the card's copy, and copied on
    /// the CPU at once (the card cannot read them at A, or a card memory wait was out).
    pub placed_card: u64,
    pub placed_card_bytes: u64,
    pub placed_cpu: u64,
    pub placed_cpu_bytes: u64,
}

#[derive(Default)]
struct Store {
    budget: Budget,
    issued: u64,
    allocating: u64,
    slabs: Vec<Slab>,
    /// Free blocks, by slab and index.
    free: BTreeSet<(u32, u32)>,
    /// Bound blocks by window-B address.
    bound: BTreeMap<usize, Grant>,
    pending: Vec<Write>,
    /// Uploads taken and not done yet, by id; the next id.
    outstanding: BTreeSet<u64>,
    /// The window-B ranges released while each upload not done yet was out: a recording that
    /// fails puts back only the writes none of them covers.
    cut: BTreeMap<u64, Vec<(usize, usize)>>,
    next_upload: u64,
    /// Blocks unbound whose submissions finished, waiting for uploads up to an id.
    parked: Vec<(Grant, u64)>,
    /// Staging buffers free for the next upload.
    staging: Vec<crate::vk::VkBufferAlloc>,
    counts: Counts,
}

impl Store {
    fn next_slab(&self) -> Option<usize> {
        let issued = self.issued + self.allocating;
        let room = self.budget.ceiling.saturating_sub(issued);
        let bytes = (room.min(SLAB as u64) as usize / BLOCK) * BLOCK;
        (bytes != 0 && self.budget.admits(issued + bytes as u64)).then_some(bytes)
    }

    fn reserve_slab(&mut self) -> Option<usize> {
        let bytes = self.next_slab()?;
        self.allocating += bytes as u64;
        Some(bytes)
    }

    fn finish_slab(&mut self, bytes: usize, slab: Option<Slab>) -> bool {
        self.allocating -= bytes as u64;
        if let Some(slab) = slab {
            self.add_slab(slab);
            true
        } else {
            self.counts.no_memory += 1;
            self.budget.ceiling = self.issued;
            false
        }
    }

    fn add_slab(&mut self, slab: Slab) {
        let blocks = slab.blocks;
        let id = if let Some(i) = self.slabs.iter().position(|s| s.gone) {
            self.slabs[i] = slab;
            i as u32
        } else {
            self.slabs.push(slab);
            (self.slabs.len() - 1) as u32
        };
        self.free.extend((0..blocks).map(|i| (id, i)));
        self.counts.slabs += 1;
        let bytes = u64::from(blocks) * BLOCK as u64;
        self.counts.slab_bytes += bytes;
        self.issued += bytes;
    }

    fn take(&mut self, pressure: Pressure) -> Option<Grant> {
        if pressure == Pressure::Drain {
            return None;
        }
        let mut best = None;
        let mut free = self.free.iter().map(|&(slab, _)| slab).peekable();
        while let Some(slab) = free.next() {
            let mut n = 1;
            while free.next_if_eq(&slab).is_some() {
                n += 1;
            }
            let empty = n == self.slabs[slab as usize].blocks;
            if empty && pressure == Pressure::Tight {
                continue;
            }
            let rank = (empty, n, slab);
            if best.is_none_or(|current| rank < current) {
                best = Some(rank);
            }
            if !empty && n == 1 {
                break;
            }
        }
        let (_, _, slab) = best?;
        let &(slab, index) = self.free.range((slab, 0)..(slab + 1, 0)).next()?;
        self.free.remove(&(slab, index));
        Some(Grant { slab, index })
    }

    /// After the driver bound block `g` under window-B `b`, or refused to. Refused, `g` is kept
    /// out of use for good: the redirect waits for a later flush of the card's binds, which may
    /// still put it under `b`, so `g` must back nothing else and its slab must stay.
    fn after_bind(&mut self, b: usize, g: Grant, bound: bool) {
        if bound {
            assert!(self.bound.insert(b, g).is_none(), "pager vram: {b:#x} bound twice");
            self.counts.binds += 1;
        } else {
            self.counts.refused += 1;
        }
    }

    fn give(&mut self, g: Grant) {
        assert!(self.free.insert((g.slab, g.index)), "pager vram: block {g:?} given back twice");
    }

    fn offset(g: Grant) -> u64 {
        u64::from(g.index) * BLOCK as u64
    }

    fn holding(&self, b: usize) -> Option<(usize, Grant)> {
        self.bound.range(..=b).next_back().filter(|&(&at, _)| b < at + BLOCK).map(|(&at, &g)| (at, g))
    }

    /// The pieces of `[b, b + len)` that bound blocks hold, split at block ends, as `(window-B
    /// address, length, slab, offset in the slab)`; bytes in no bound block are left out.
    fn held_pieces(&self, b: usize, len: usize) -> Vec<(usize, usize, u32, u64)> {
        let mut pieces = Vec::new();
        let mut at = b;
        let end = b + len;
        while at < end {
            let Some((start, g)) = self.holding(at) else {
                at = self.bound.range(at + 1..end).next().map_or(end, |(&s, _)| s);
                continue;
            };
            let piece_end = end.min(start + BLOCK);
            pieces.push((at, piece_end - at, g.slab, Self::offset(g) + (at - start) as u64));
            at = piece_end;
        }
        pieces
    }

    /// Splits `[b, b + bytes.len())` into the pieces bound blocks hold and stages them; bytes in
    /// no bound block are left. Returns the bytes staged.
    fn stage(&mut self, b: usize, bytes: &[u8]) -> u64 {
        let mut staged = 0;
        for (at, len, slab, offset) in self.held_pieces(b, bytes.len()) {
            let piece = &bytes[at - b..at - b + len];
            self.pending.push(Write { b: at, slab, offset, data: Data::Bytes(piece.to_vec()) });
            staged += len as u64;
        }
        if staged != 0 {
            self.counts.staged += 1;
            self.counts.staged_bytes += staged;
        }
        staged
    }

    /// The placed chunk at window-B `[b, b + len)`, window-A `a`: each piece a bound block holds
    /// waits for the card's copy from A, read through the identity buffer `source` gives for the
    /// piece's A range; a piece without one is copied on the CPU now.
    ///
    /// # Safety
    /// `[a, a + len)` is readable, and each slab's CPU mapping writable.
    unsafe fn place(
        &mut self,
        a: usize,
        b: usize,
        len: usize,
        source: impl Fn(usize, usize) -> Option<(u64, u64)>,
    ) -> Placed {
        let mut placed = Placed::default();
        for (at, piece, slab, offset) in self.held_pieces(b, len) {
            let from = a + (at - b);
            if let Some((buffer, at_buffer)) = source(from, piece) {
                let data = Data::Title { a: from, buffer, offset: at_buffer, len: piece };
                self.pending.push(Write { b: at, slab, offset, data });
                placed.card += piece as u64;
                self.counts.placed_card += 1;
                self.counts.placed_card_bytes += piece as u64;
            } else {
                // SAFETY: the caller's.
                unsafe { self.copy_on_cpu(from, slab, offset, piece) };
                placed.cpu += piece as u64;
                self.counts.placed_cpu += 1;
                self.counts.placed_cpu_bytes += piece as u64;
            }
        }
        placed.outside = len as u64 - placed.card - placed.cpu;
        placed
    }

    /// Copies `len` bytes from `from` into slab `slab` at `offset` through its CPU mapping,
    /// faulting the block's mapping in first if the CPU never copied into that block.
    ///
    /// # Safety
    /// `[from, from + len)` is readable, the slab's CPU mapping writable, and the piece in one block.
    unsafe fn copy_on_cpu(&mut self, from: usize, slab: u32, offset: u64, len: usize) {
        let block = (offset / BLOCK as u64) as u32;
        let s = &mut self.slabs[slab as usize];
        if s.faulted & (1 << block) == 0 {
            let started = std::time::Instant::now();
            let faults = unsafe { prefault(s.cpu + block as usize * BLOCK, BLOCK) };
            s.faulted |= 1 << block;
            self.counts.prefault_faults += faults;
            self.counts.prefault_us += started.elapsed().as_micros() as u64;
        }
        let to = self.slabs[slab as usize].cpu + offset as usize;
        // SAFETY: the caller's; `to` lies in the slab, which spans the piece (pieces end at blocks).
        unsafe { copy_fenced(from, to, len) };
    }

    /// Before an upload takes the waiting placed pieces: a block's first commit stages the card's
    /// half of its show at A for the next queue point, and a placement can come after that queue
    /// point's flush and before the upload, so each piece's A range is bound for the card first
    /// (`reveal`, true when the card maps all of it). A piece the driver would not show the card
    /// is copied on the CPU now instead, since the card's copy would read nothing there. Returns
    /// those pieces.
    ///
    /// # Safety
    /// Each waiting piece's window-A range is readable (a release drops it first), and each slab's
    /// CPU mapping writable.
    unsafe fn reveal_sources(&mut self, reveal: impl Fn(usize, usize) -> bool) -> u64 {
        let mut refused = 0;
        let mut i = 0;
        while i < self.pending.len() {
            let w = &self.pending[i];
            match w.data {
                Data::Title { a, len, .. } if !reveal(a, len) => {
                    let (slab, offset) = (w.slab, w.offset);
                    self.pending.remove(i);
                    // SAFETY: the caller's.
                    unsafe { self.copy_on_cpu(a, slab, offset, len) };
                    self.counts.placed_card -= 1;
                    self.counts.placed_card_bytes -= len as u64;
                    self.counts.placed_cpu += 1;
                    self.counts.placed_cpu_bytes += len as u64;
                    refused += 1;
                }
                _ => i += 1,
            }
        }
        refused
    }

    fn cancel(&mut self, b: usize, len: usize) -> u64 {
        let over = |w: &Write| w.b < b + len && b < w.b + w.len();
        for &id in &self.outstanding {
            self.cut.entry(id).or_default().push((b, len));
        }
        let before = self.pending.len();
        self.pending.retain(|w| !over(w));
        let gone = (before - self.pending.len()) as u64;
        self.counts.cancelled += gone;
        gone
    }

    /// Upload `id`'s recording failed: its `writes` wait again, in front of any staged since (the
    /// order of the copies holds), less those over a range released meanwhile.
    fn requeue(&mut self, id: u64, writes: Vec<Write>) {
        let cut = self.cut.remove(&id).unwrap_or_default();
        let mut writes = writes;
        let before = writes.len();
        writes.retain(|w| !cut.iter().any(|&(b, len)| w.b < b + len && b < w.b + w.len()));
        self.counts.cancelled += (before - writes.len()) as u64;
        let later = std::mem::replace(&mut self.pending, writes);
        self.pending.extend(later);
    }

    /// Whether every upload taken before id `upto` is done.
    fn done_through(&self, upto: u64) -> bool {
        self.outstanding.first().is_none_or(|&first| first >= upto)
    }

    /// Frees the parked blocks whose uploads are done.
    fn unpark(&mut self) {
        let mut i = 0;
        while i < self.parked.len() {
            let (g, upto) = self.parked[i];
            if self.done_through(upto) {
                self.parked.swap_remove(i);
                self.counts.retiring -= 1;
                self.give(g);
            } else {
                i += 1;
            }
        }
    }
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
/// Whether writes are staged (a prologue has work).
static STAGED: AtomicBool = AtomicBool::new(false);

fn store<T>(f: impl FnOnce(&mut Store) -> T) -> T {
    f(STORE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Store::default))
}

/// Makes a slab: card memory with a CPU mapping and a copy buffer over it.
fn make_slab(bytes: usize) -> Option<Slab> {
    let (memory, cpu) = crate::um::pager_memory(bytes)?;
    let blocks = (bytes / BLOCK) as u32;
    match crate::um::keep_cpu_buffer(memory, bytes as u64, crate::vk::ffi::VK_BUFFER_USAGE_TRANSFER_DST_BIT) {
        Some(buffer) => Some(Slab { blocks, memory, cpu, buffer, faulted: 0, gone: false }),
        None => {
            crate::um::free_card_memory_for_keep_cpu(memory);
            None
        }
    }
}

/// What [`bind`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bind {
    /// The card reads a block of card memory there.
    Bound,
    Budget,
    /// No free block and no card memory for a slab: nothing was asked of the driver, and the card
    /// reads the RAM there.
    NoMemory,
    /// The driver refused the redirect, which may still land at a later flush of the card's binds:
    /// what the card reads there is not known until the RAM is shown again, and that card memory
    /// is kept out of use.
    Refused,
}

pub fn refresh_budget() -> Pressure {
    let issued = store(|s| s.issued);
    let sample = crate::d3d12x::slot_map::refresh_budget();
    let heap = crate::um::pager_heap();
    store(|s| {
        s.budget.update(Instant::now(), sample, heap, issued);
        s.budget.pressure
    })
}

pub fn can_pregrow() -> bool {
    store(|s| {
        s.budget.pressure == Pressure::Open
            && (!s.free.is_empty() || s.next_slab().is_some())
    })
}

fn grant() -> Result<Grant, Bind> {
    enum Source {
        Free(Grant),
        Grow(usize),
        Budget,
    }
    let source = store(|s| {
        if let Some(g) = s.take(s.budget.pressure) {
            Source::Free(g)
        } else if let Some(bytes) = s.reserve_slab() {
            Source::Grow(bytes)
        } else {
            s.counts.budget_skips += 1;
            Source::Budget
        }
    });
    let bytes = match source {
        Source::Free(g) => return Ok(g),
        Source::Grow(bytes) => bytes,
        Source::Budget => return Err(Bind::Budget),
    };
    let slab = make_slab(bytes);
    store(|s| {
        if !s.finish_slab(bytes, slab) {
            return Err(Bind::NoMemory);
        }
        s.counts.slabs_made_in_bind += 1;
        s.take(s.budget.pressure).ok_or_else(|| {
            s.counts.budget_skips += 1;
            Bind::Budget
        })
    })
}

pub fn bind(b: usize) -> Bind {
    let g = match grant() {
        Ok(g) => g,
        Err(why) => return why,
    };
    let memory = store(|s| s.slabs[g.slab as usize].memory);
    // Card binds staged over the block (its show at B, staged for the queue point) go first, so
    // none lands after the redirect and undoes it.
    crate::um::flush_pending_reveals_overlapping(b, BLOCK);
    let bound = crate::um::map_gpu_only_keep_cpu(memory, Store::offset(g), BLOCK, b);
    let refused = store(|s| {
        s.after_bind(b, g, bound);
        s.counts.refused
    });
    if bound {
        return Bind::Bound;
    }
    if refused <= 32 || refused.is_power_of_two() {
        tracing::error!(
            b = format_args!("{b:#x}"),
            times = refused,
            "pager vram: the driver refused to bind card memory under a block of placed chunks; that card memory is kept out of use"
        );
    }
    Bind::Refused
}

/// Makes slabs until at least `blocks` blocks are free, off the threads that bind: a bind then
/// takes a free block and makes no slab ([`bind`] makes one only when none is free). Returns the
/// slabs made; stops at the first that could not be made.
pub fn keep_free(blocks: usize) -> u64 {
    let mut made = 0;
    while let Some(bytes) = store(|s| {
        if s.free.len() >= blocks { return None; }
        s.reserve_slab()
    }) {
        let slab = make_slab(bytes);
        if !store(|s| s.finish_slab(bytes, slab)) {
            break;
        }
        made += 1;
    }
    made
}

/// The slabs to give back: those every block of which is free (none bound, none retiring), from
/// the last slot, while at least `keep` free blocks stay. Taken out of the free list and marked
/// gone; their memory and buffer are returned for the caller to free.
fn take_free_slabs(s: &mut Store, keep: usize, most: usize) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for id in (0..s.slabs.len() as u32).rev() {
        if out.len() == most || s.free.len() <= keep {
            break;
        }
        let blocks = s.slabs[id as usize].blocks;
        if s.slabs[id as usize].gone
            || s.free.len() - keep < blocks as usize
            || s.free.range((id, 0)..(id + 1, 0)).count() != blocks as usize
        {
            continue;
        }
        for i in 0..blocks {
            s.free.remove(&(id, i));
        }
        let slab = &mut s.slabs[id as usize];
        slab.gone = true;
        out.push((slab.memory, slab.buffer));
        s.counts.slabs_freed += 1;
        s.counts.slab_bytes -= u64::from(blocks) * BLOCK as u64;
    }
    out
}

/// Gives back to the driver up to `most` slabs whose blocks are all free, keeping at least `keep`
/// free blocks for binds. A block reaches the free list only once the submissions active at its
/// unbind have finished and the uploads taken by then are done ([`unbind`]), so nothing of the
/// card reads or writes a slab given back. Returns the slabs given back.
pub fn release_free_slabs(keep: usize, most: usize) -> usize {
    let gone = store(|s| take_free_slabs(s, keep, most));
    for &(memory, buffer) in &gone {
        crate::um::destroy_keep_cpu_buffer(buffer);
        crate::um::free_card_memory_for_keep_cpu(memory);
    }
    gone.len()
}

/// Card memory of a block unbound, given back once the card is done with it.
struct Retired(Grant, u64);

impl Drop for Retired {
    fn drop(&mut self) {
        let (g, upto) = (self.0, self.1);
        store(|s| {
            s.parked.push((g, upto));
            s.unpark();
        });
    }
}

/// What [`unbind`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unbound {
    /// The card reads the RAM there again.
    Restored,
    /// No block was bound there.
    NotBound,
    /// The driver refused: the card still reads the card memory, kept out of use for good.
    Refused,
}

/// Shows the card the RAM again at the block at `b` ([`bind`]'s), its staged writes dropped; the
/// card memory is reused once the submissions active now have finished and the uploads taken by
/// now are done. A refused unbind is counted and logged.
pub fn unbind(b: usize) -> Unbound {
    let Some(g) = store(|s| {
        let g = s.bound.remove(&b)?;
        s.cancel(b, BLOCK);
        STAGED.store(!s.pending.is_empty(), Ordering::Release);
        Some(g)
    }) else {
        return Unbound::NotBound;
    };
    let restored = crate::um::restore_gpu_identity(b, BLOCK);
    let upto = store(|s| {
        s.counts.unbinds += 1;
        if restored {
            s.counts.retiring += 1;
        } else {
            s.counts.stuck += 1;
        }
        s.next_upload
    });
    if restored {
        crate::d3d12x::sync::retire_after_active_submits(Retired(g, upto));
        Unbound::Restored
    } else {
        tracing::error!(
            b = format_args!("{b:#x}"),
            "pager vram: the card could not be given the RAM back under a block; its card memory is kept out of use"
        );
        Unbound::Refused
    }
}

/// The CPU address (write-combined) of window-B byte `b` in its bound block, if one holds it.
pub fn cpu_of(b: usize) -> Option<usize> {
    store(|s| {
        let (start, g) = s.holding(b)?;
        Some(s.slabs[g.slab as usize].cpu + Store::offset(g) as usize + (b - start))
    })
}

/// Whether a bound block holds window-B address `va`.
pub fn covers(va: usize) -> bool {
    store(|s| s.holding(va).is_some())
}

/// Copies `len` bytes from `from` into write-combined memory at `to`, then fences the stores so
/// they are seen before whatever follows (a submission).
///
/// # Safety
/// Both ranges are mapped, readable and writable respectively, and do not overlap.
unsafe fn copy_fenced(from: usize, to: usize, len: usize) {
    // SAFETY: the caller's.
    unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, len) };
    // SAFETY: a store fence has no precondition (x86_64 always has SSE).
    unsafe { std::arch::x86_64::_mm_sfence() };
}

/// The title placed the chunk at window-A `[a, a + len)`, whose window-B twin starts at `b`: the
/// card copies each piece a bound block holds from A at the next prologue. A piece is copied on
/// the CPU now instead when the card cannot read it at A (CPU-only, or under no identity buffer),
/// or while a list with a memory wait the card runs is out: the title may release that wait by a
/// memory write after this placement, and the list's prologue went before it. The title's writes
/// into it from now on must be [`stage`]d, after this.
///
/// # Safety
/// `[a, a + len)` is the live chunk, readable until a release [`cancel`]s it.
pub unsafe fn place(a: usize, b: usize, len: usize) -> Placed {
    // A CPU-only range is in no page table of the card's: an identity buffer over it reads nothing.
    let source = |at: usize, len: usize| {
        if crate::um::cpu_only_touches(at, len) {
            return None;
        }
        crate::um::identity_buffer_at(at as u64, len as u64)
    };
    store(|s| {
        // SAFETY: the caller's; slabs' CPU mappings are writable for the process.
        unsafe { place_in(s, &STAGED, crate::d3d12x::queue::card_waits_running, a, b, len, source) }
    })
}

/// [`place`] into `s`, `staged` its [`STAGED`] and `card_waits` its `card_waits_running`.
///
/// # Safety
/// `[a, a + len)` is readable, and each slab's CPU mapping in `s` writable.
unsafe fn place_in(
    s: &mut Store,
    staged: &AtomicBool,
    card_waits: impl FnOnce() -> bool,
    a: usize,
    b: usize,
    len: usize,
    source: impl Fn(usize, usize) -> Option<(u64, u64)>,
) -> Placed {
    // `staged` is set before the queue's count is read, and the queue counts a list with a memory
    // wait the card runs before its submission reads `STAGED` (all four SeqCst): either this
    // placement sees the list and copies on the CPU, or the list's submission sees these copies
    // staged and records them before its work.
    staged.store(true, Ordering::SeqCst);
    let card = !card_waits();
    if !card {
        // The CPU copies below stage nothing: a submission from now on records a prologue, which
        // waits for this lock, only for writes staged before.
        staged.store(!s.pending.is_empty(), Ordering::Release);
    }
    // SAFETY: the caller's.
    let placed = unsafe { s.place(a, b, len, |at, n| if card { source(at, n) } else { None }) };
    staged.store(!s.pending.is_empty(), Ordering::Release);
    placed
}

/// Stages `bytes`, the title's bytes of window-B range `[b, b + bytes.len())` now, for the card's
/// copy at the next prologue. While a list with a memory wait the card runs is out, they also go
/// to card memory now: the title may release that wait by a later memory write, with no prologue
/// between. Bytes in no bound block are left. Returns the bytes staged.
pub fn stage(b: usize, bytes: &[u8]) -> u64 {
    store(|s| {
        // SAFETY: slabs' CPU mappings are writable for the process.
        unsafe { stage_in(s, &STAGED, crate::d3d12x::queue::card_waits_running, b, bytes) }
    })
}

/// [`stage`] into `s`, `staged` its [`STAGED`] and `card_waits` its `card_waits_running`, with
/// [`place_in`]'s handshake: either this write sees the list counted and goes to card memory now,
/// or the list's submission sees the write staged and records its copy before its work.
///
/// # Safety
/// Each slab's CPU mapping in `s` is writable.
unsafe fn stage_in(
    s: &mut Store,
    staged: &AtomicBool,
    card_waits: impl FnOnce() -> bool,
    b: usize,
    bytes: &[u8],
) -> u64 {
    staged.store(true, Ordering::SeqCst);
    let card_waits = card_waits();
    let n = s.stage(b, bytes);
    if card_waits {
        // The write stays staged too, so card memory still ends at the latest bytes once copies
        // of the range taken earlier have landed.
        for (at, len, slab, offset) in s.held_pieces(b, bytes.len()) {
            // SAFETY: the piece lies in `bytes`; the caller's for the slab.
            unsafe { s.copy_on_cpu(bytes.as_ptr() as usize + (at - b), slab, offset, len) };
        }
    }
    staged.store(!s.pending.is_empty(), Ordering::Release);
    n
}

/// Drops the staged writes not sent yet over `[b, b + len)` (a release); returns how many.
pub fn cancel(b: usize, len: usize) -> u64 {
    store(|s| {
        let gone = s.cancel(b, len);
        STAGED.store(!s.pending.is_empty(), Ordering::Release);
        gone
    })
}

/// The id the next upload will take: every upload taken before a release has an id under it.
pub fn uploads_taken() -> u64 {
    store(|s| s.next_upload)
}

/// Whether every upload with an id under `upto` is done (its prologue finished on the card).
pub fn uploads_done_through(upto: u64) -> bool {
    store(|s| s.done_through(upto))
}

/// Keeps `thing` until the submissions active now have finished, then drops it (on whichever
/// thread retires them: its drop must be quick).
pub fn after_active_submits<T: Send + 'static>(thing: T) {
    crate::d3d12x::sync::retire_after_active_submits(thing);
}

pub fn counts() -> Counts {
    store(|s| Counts {
        pressure: s.budget.pressure,
        bound: s.bound.len() as u64,
        free: s.free.len() as u64,
        pending: s.pending.len() as u64,
        ..s.counts
    })
}

/// Whether writes wait for a prologue. SeqCst: see [`place_in`].
pub(crate) fn staged() -> bool {
    STAGED.load(Ordering::SeqCst)
}

/// A recorded upload: its staging buffer and id, kept until its prologue finished on the card.
pub(crate) struct Upload {
    id: u64,
    staging: Option<crate::vk::VkBufferAlloc>,
}

impl Drop for Upload {
    fn drop(&mut self) {
        let staging = self.staging.take();
        store(|s| {
            s.outstanding.remove(&self.id);
            s.cut.remove(&self.id);
            if let Some(b) = staging {
                s.staging.push(b);
            }
            s.unpark();
        });
    }
}

impl std::fmt::Debug for Upload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upload").field("id", &self.id).finish()
    }
}

/// One step of an upload's recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// A barrier: every earlier command's writes before every later command.
    Barrier,
    /// A copy of `len` bytes from `src` into slab `slab` at `to`.
    Copy { src: Src, slab: u32, to: u64, len: u64 },
}

/// Where a copy reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src {
    /// The upload's staging buffer at this offset: a title write's snapshot.
    Staging(u64),
    /// An identity buffer at this offset: a placed chunk's bytes at window A.
    Title { buffer: u64, offset: u64 },
}

/// The steps of an upload of `writes`, in order: a barrier first (the lane's earlier work, which
/// may read the old bytes, before the copies), a barrier between a copy and an earlier one it
/// overlaps (one copy's regions must not overlap, and the later write wins), and one last (the
/// copies before the work after). The staging buffer holds the title writes' bytes back to back;
/// the second number is their total, the third every byte copied.
fn plan(writes: &[Write]) -> (Vec<Step>, u64, u64) {
    let mut steps = vec![Step::Barrier];
    let mut since: Vec<(u32, u64, u64)> = Vec::new();
    let (mut from, mut all) = (0u64, 0u64);
    for w in writes {
        let len = w.len() as u64;
        let end = w.offset + len;
        if since.iter().any(|&(slab, at, e)| slab == w.slab && at < end && w.offset < e) {
            steps.push(Step::Barrier);
            since.clear();
        }
        since.push((w.slab, w.offset, end));
        let src = match w.data {
            Data::Bytes(_) => {
                from += len;
                Src::Staging(from - len)
            }
            Data::Title { buffer, offset, .. } => Src::Title { buffer, offset },
        };
        steps.push(Step::Copy { src, slab: w.slab, to: w.offset, len });
        all += len;
    }
    steps.push(Step::Barrier);
    (steps, from, all)
}

/// Records the waiting copies into `cmd` (a prologue's, recorded before the submission it goes
/// with): `None` when none wait, or when the title writes' staging buffer could not be made (they
/// all stay waiting).
pub(crate) fn record(vk: &crate::d3d12x::backend::VkBackend, cmd: crate::vk::ffi::VkCommandBuffer) -> Option<Upload> {
    if !staged() {
        return None;
    }
    let (writes, spare, id, buffers) = store(|s| {
        // SAFETY: a waiting piece's chunk is live (a release cancels its piece under this lock);
        // slabs' CPU mappings are writable.
        unsafe { s.reveal_sources(|a, len| crate::um::flush_pending_reveals_overlapping(a, len) == 0) };
        let writes = std::mem::take(&mut s.pending);
        STAGED.store(false, Ordering::Release);
        let total: u64 = writes.iter().filter(|w| !w.is_title()).map(|w| w.len() as u64).sum();
        let spare = (total != 0)
            .then(|| s.staging.iter().position(|b| b.size >= total).map(|i| s.staging.swap_remove(i)))
            .flatten();
        let id = s.next_upload;
        s.next_upload += 1;
        s.outstanding.insert(id);
        let buffers: Vec<u64> = s.slabs.iter().map(|slab| slab.buffer).collect();
        (writes, spare, id, buffers)
    });
    if writes.is_empty() {
        drop(Upload { id, staging: spare });
        return None;
    }
    let (steps, total, all) = plan(&writes);
    let staging = match spare {
        Some(b) => Some(b),
        None if total == 0 => None,
        None => {
            use crate::vk::ffi::{VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT};
            let size = total.max(STAGING_MIN).next_power_of_two();
            match vk.ctx.create_buffer(
                size,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                false,
            ) {
                Ok(b) if !b.mapped.is_null() => Some(b),
                made => {
                    if let Ok(b) = made {
                        vk.ctx.destroy_buffer_alloc(b);
                    }
                    store(|s| {
                        s.requeue(id, writes);
                        STAGED.store(!s.pending.is_empty(), Ordering::Release);
                        s.counts.upload_failed += 1;
                    });
                    tracing::error!(bytes = total, "pager vram: no staging buffer for the title's writes; they wait for the next prologue");
                    drop(Upload { id, staging: None });
                    return None;
                }
            }
        }
    };
    if let Some(staging) = &staging {
        let mut at = 0usize;
        for w in &writes {
            if let Data::Bytes(bytes) = &w.data {
                // SAFETY: the staging buffer is mapped for at least `total` bytes and ours until
                // the upload drops, after its prologue finished.
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), staging.mapped.add(at), bytes.len()) };
                at += bytes.len();
            }
        }
    }
    for step in steps {
        match step {
            Step::Barrier => crate::d3d12x::sync::memory_barrier(cmd),
            Step::Copy { src, slab, to, len } => {
                let (buffer, src_offset) = match src {
                    Src::Staging(from) => (staging.as_ref().expect("a staging buffer for staged bytes").buffer, from),
                    Src::Title { buffer, offset } => (buffer, offset),
                };
                let region = crate::d3d12x::backend::VkBufferCopy { src_offset, dst_offset: to, size: len };
                // SAFETY: every buffer lives past the prologue (slabs and identity buffers for the
                // process, the staging buffer in the upload), and the region lies in each.
                unsafe { (vk.fns.cmd_copy_buffer)(cmd, buffer, buffers[slab as usize], 1, &region) };
            }
        }
    }
    store(|s| {
        s.counts.uploads += 1;
        s.counts.uploaded_bytes += all;
    });
    Some(Upload { id, staging })
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: usize = 0x1_8000_0000;

    fn store_with(bound: &[usize]) -> Store {
        let mut s = Store::default();
        s.add_slab(Slab { blocks: BLOCKS_PER_SLAB, memory: 1, cpu: 0x7000_0000, buffer: 9, faulted: 0, gone: false });
        for &b in bound {
            let g = s.take(Pressure::Open).unwrap();
            s.bound.insert(b, g);
        }
        s
    }

    #[test]
    fn a_bind_takes_a_block_of_the_fullest_slab() {
        let mut s = Store::default();
        for m in 1..=3 {
            s.add_slab(Slab { blocks: BLOCKS_PER_SLAB, memory: m, cpu: 0x7000_0000, buffer: m + 100, faulted: 0, gone: false });
        }
        let per = BLOCKS_PER_SLAB;
        // Slab 1 with 2 blocks left, slab 2 with 1, slab 0 all free.
        for i in 0..per - 2 {
            s.free.remove(&(1, i));
        }
        for i in 1..per {
            s.free.remove(&(2, i));
        }
        let mut order = Vec::new();
        while let Some(g) = s.take(Pressure::Open) {
            order.push((g.slab, g.index));
        }
        let mut want = vec![(2, 0), (1, per - 2), (1, per - 1)];
        want.extend((0..per).map(|i| (0, i)));
        assert_eq!(order, want);
    }

    #[test]
    fn only_slabs_with_every_block_free_go_back_and_the_kept_free_blocks_stay() {
        let slab = |memory| Slab { blocks: BLOCKS_PER_SLAB, memory, cpu: 0x7000_0000, buffer: memory + 100, faulted: 0, gone: false };
        let mut s = Store::default();
        for m in 1..=3 {
            s.add_slab(slab(m));
        }
        let per = BLOCKS_PER_SLAB as usize;
        // A block of slab 0 bound, one of slab 2 retiring (out of the free list): only slab 1 is
        // all free.
        let g = s.take(Pressure::Open).unwrap();
        assert_eq!(g.slab, 0);
        s.bound.insert(B, g);
        assert!(s.free.remove(&(2, 5)));
        assert_eq!(take_free_slabs(&mut s, 0, 8), [(2, 102)]);
        assert_eq!(s.free.len(), 3 * per - 2 - per);
        assert!(s.slabs[1].gone && !s.slabs[2].gone);
        assert_eq!((s.counts.slabs_freed, s.counts.slab_bytes), (1, 2 * SLAB as u64));
        assert!(take_free_slabs(&mut s, 0, 8).is_empty(), "a slab goes once");
        // Slab 2 all free again: kept while the free blocks would fall under `keep`.
        s.free.insert((2, 5));
        assert!(take_free_slabs(&mut s, per, 8).is_empty());
        assert_eq!(take_free_slabs(&mut s, 0, 8), [(3, 103)]);
        // A bind never takes a block of a slab gone.
        while let Some(g) = s.take(Pressure::Open) {
            assert_eq!(g.slab, 0);
        }
    }

    #[test]
    fn a_block_whose_bind_the_driver_refused_is_never_taken_again_and_its_slab_stays() {
        let mut s = store_with(&[]);
        let g = s.take(Pressure::Open).unwrap();
        s.after_bind(B, g, false);
        assert!(s.bound.is_empty());
        assert_eq!((s.counts.binds, s.counts.refused), (0, 1));
        // A second slab with a block bound: free blocks are then plenty to give a slab back, so only
        // the rule that a slab goes with every block free decides. Slab 0 lacks only the refused
        // block, whose redirect may still land under B, and stays.
        s.add_slab(Slab { blocks: BLOCKS_PER_SLAB, memory: 2, cpu: 0x7400_0000, buffer: 10, faulted: 0, gone: false });
        assert!(s.free.remove(&(1, 0)));
        s.after_bind(B + BLOCK, Grant { slab: 1, index: 0 }, true);
        assert!(take_free_slabs(&mut s, 0, 8).is_empty());
        // No bind takes the refused block.
        let mut taken = Vec::new();
        while let Some(other) = s.take(Pressure::Open) {
            taken.push(other);
        }
        assert_eq!(taken.len(), 2 * (BLOCKS_PER_SLAB as usize - 1));
        assert!(!taken.contains(&g));
        // A bound block is held under its address.
        assert_eq!(s.holding(B + BLOCK + 64), Some((B + BLOCK, Grant { slab: 1, index: 0 })));
    }

    #[test]
    fn the_prefault_maps_every_page_so_a_second_pass_takes_no_fault() {
        const PAGES: usize = 64;
        // SAFETY: a fresh private anonymous mapping; unmapped below.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGES * PAGE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(at, libc::MAP_FAILED);
        // SAFETY: the mapping is readable for its length.
        let first = unsafe { prefault(at as usize, PAGES * PAGE) };
        // SAFETY: as above.
        let second = unsafe { prefault(at as usize, PAGES * PAGE) };
        // SAFETY: the mapping made above.
        unsafe { libc::munmap(at, PAGES * PAGE) };
        // A private anonymous page faults on first read (the zero page); a stray fault of the
        // thread's own (its stack) may add one.
        assert!(first >= PAGES as u64, "the first pass faults every page in: {first}");
        assert_eq!(second, 0, "every page was mapped by the first pass");
    }

    #[test]
    fn a_write_is_staged_only_where_a_bound_block_holds_it_and_split_at_block_ends() {
        // Blocks at B and B + 2 blocks: the block between is RAM.
        let mut s = store_with(&[B, B + 2 * BLOCK]);
        let bytes: Vec<u8> = (0..=255u8).cycle().take(3 * BLOCK).collect();
        let staged = s.stage(B + BLOCK - 16, &bytes[..2 * BLOCK]);
        assert_eq!(staged, 16 + (BLOCK as u64 - 16), "the block's tail and the third block's head");
        let ends: Vec<(usize, u32, u64, usize)> =
            s.pending.iter().map(|w| (w.b, w.slab, w.offset, w.len())).collect();
        assert_eq!(
            ends,
            [(B + BLOCK - 16, 0, BLOCK as u64 - 16, 16), (B + 2 * BLOCK, 0, BLOCK as u64, BLOCK - 16)]
        );
        let Data::Bytes(kept) = &s.pending[1].data else { panic!("a title write stages its bytes") };
        assert_eq!(kept[..4], bytes[BLOCK + 16..BLOCK + 20], "the bytes as they were when staged");
        assert_eq!(s.stage(B + BLOCK, &bytes[..BLOCK]), 0, "a RAM block stages nothing");
        assert_eq!(s.cancel(B + 2 * BLOCK + 100, 1), 1, "a release drops the writes it overlaps");
        assert_eq!(s.pending.len(), 1);
    }

    #[test]
    fn an_upload_is_fenced_before_and_after_and_between_overlapping_copies() {
        let w = |slab, offset, len| Write { b: 0, slab, offset, data: Data::Bytes(vec![0; len]) };
        let title = |slab, offset, len| Write {
            b: 0,
            slab,
            offset,
            data: Data::Title { a: 0x1000, buffer: 7, offset: 0x40, len: len as usize },
        };
        let (steps, total, all) =
            plan(&[w(0, 0, 16), title(1, 0, 16), w(0, 32, 8), title(0, 8, 8), w(0, 100, 4), w(1, 4, 4)]);
        use Step::*;
        let t = Src::Title { buffer: 7, offset: 0x40 };
        assert_eq!(
            steps,
            [
                Barrier,
                Copy { src: Src::Staging(0), slab: 0, to: 0, len: 16 },
                Copy { src: t, slab: 1, to: 0, len: 16 },
                Copy { src: Src::Staging(16), slab: 0, to: 32, len: 8 },
                Barrier,
                Copy { src: t, slab: 0, to: 8, len: 8 },
                Copy { src: Src::Staging(24), slab: 0, to: 100, len: 4 },
                Copy { src: Src::Staging(28), slab: 1, to: 4, len: 4 },
                Barrier,
            ]
        );
        assert_eq!((total, all), (32, 56), "only title writes take staging room");
    }

    #[test]
    fn a_placed_piece_waits_for_the_card_only_under_an_identity_buffer_and_with_no_card_memory_wait() {
        let a: Vec<u8> = (0..=255u8).cycle().take(3 * BLOCK).collect();
        let a0 = a.as_ptr() as usize;
        // An identity buffer (7) covers A's first block only.
        let source = |at: usize, len: usize| (at + len <= a0 + BLOCK).then_some((7, (at - a0) as u64));
        // Blocks at B and B + 2 blocks in card memory (slab blocks 0 and 1); the block between is
        // RAM. The chunk runs from block 0's last 16 bytes, across the RAM block, to block 2's
        // first 16. `card_waits` is what the queue's count says.
        let place = |card_waits: bool| {
            let mut card = vec![0u8; 2 * BLOCK];
            let mut s = store_with(&[B, B + 2 * BLOCK]);
            s.slabs[0].cpu = card.as_mut_ptr() as usize;
            s.slabs[0].faulted = u32::MAX;
            let staged = AtomicBool::new(false);
            let count = || {
                assert!(staged.load(Ordering::SeqCst), "shown staged before the count is read");
                card_waits
            };
            // SAFETY: the A range lies in `a`, the card copy in `card`.
            let placed = unsafe { place_in(&mut s, &staged, count, a0 + BLOCK - 16, B + BLOCK - 16, BLOCK + 32, source) };
            (s, card, placed, staged.into_inner())
        };

        let (mut s, card, placed, staged) = place(false);
        assert_eq!(placed, Placed { card: 16, cpu: 16, outside: BLOCK as u64 });
        assert!(staged, "the next submission records the card's copy");
        assert_eq!(
            s.pending,
            [Write {
                b: B + BLOCK - 16,
                slab: 0,
                offset: BLOCK as u64 - 16,
                data: Data::Title { a: a0 + BLOCK - 16, buffer: 7, offset: BLOCK as u64 - 16, len: 16 },
            }]
        );
        assert!(card[BLOCK - 16..BLOCK].iter().all(|&b| b == 0), "the card's piece is not copied on the CPU");
        assert_eq!(card[BLOCK..BLOCK + 16], a[2 * BLOCK..2 * BLOCK + 16], "the piece no identity buffer covers is");
        assert_eq!(s.cancel(B + BLOCK - 1, 1), 1, "a release drops the waiting piece");
        assert!(s.pending.is_empty());

        // A list waiting on memory on the card may run: nothing waits for a prologue.
        let (s, card, placed, staged) = place(true);
        assert_eq!(placed, Placed { card: 0, cpu: 32, outside: BLOCK as u64 });
        assert!(s.pending.is_empty(), "no piece waits for the card");
        assert!(!staged);
        assert_eq!(card[BLOCK - 16..BLOCK], a[BLOCK - 16..BLOCK], "the piece under the identity buffer is copied now");
        assert_eq!(card[BLOCK..BLOCK + 16], a[2 * BLOCK..2 * BLOCK + 16]);
    }

    #[test]
    fn a_write_staged_while_a_card_memory_wait_may_run_goes_to_card_memory_now_and_stays_staged() {
        for card_waits in [false, true] {
            let mut card = vec![0u8; BLOCK];
            let mut s = store_with(&[B]);
            s.slabs[0].cpu = card.as_mut_ptr() as usize;
            s.slabs[0].faulted = u32::MAX;
            let staged = AtomicBool::new(false);
            let count = || {
                assert!(staged.load(Ordering::SeqCst), "shown staged before the count is read");
                card_waits
            };
            // SAFETY: the slab's mapping is `card`.
            assert_eq!(unsafe { stage_in(&mut s, &staged, count, B + 64, &[5; 16]) }, 16);
            assert!(staged.into_inner(), "the next submission records the card's copy");
            assert_eq!(s.pending, [Write { b: B + 64, slab: 0, offset: 64, data: Data::Bytes(vec![5; 16]) }]);
            let now = card[64..80].iter().all(|&b| b == 5);
            assert_eq!(now, card_waits, "in card memory now only while a card memory wait may run");
        }
    }

    #[test]
    fn a_failed_recording_puts_back_its_writes_less_those_released_meanwhile_ahead_of_later_ones() {
        let mut s = store_with(&[B]);
        let identity = |at: usize, _| Some((7, at as u64));
        s.stage(B, &[1; 4]);
        // SAFETY: the card copies nothing here: every piece waits for the card.
        unsafe { s.place(0x1000, B + 64, 16, identity) };
        s.stage(B + 128, &[2; 4]);
        // Taken by upload 1, as `record` takes them before making its staging buffer.
        let writes = std::mem::take(&mut s.pending);
        s.outstanding.insert(1);
        // Released while out: nothing waits there, so only the cut keeps it from coming back.
        assert_eq!(s.cancel(B + 64, 16), 0);
        s.stage(B + 256, &[3; 4]);
        s.requeue(1, writes);
        assert_eq!(s.pending.iter().map(|w| w.b).collect::<Vec<_>>(), [B, B + 128, B + 256], "the released placement does not come back");
        assert!(s.cut.is_empty());
    }

    #[test]
    fn a_cpu_copy_faults_in_the_pages_of_its_block_alone_and_only_before_its_first_copy() {
        // A slab's span of fresh memory stands in for its CPU mapping: a page of it is mapped only
        // once touched, and alone (no huge pages).
        // SAFETY: a fresh private anonymous mapping; unmapped below.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SLAB,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        assert_ne!(at, libc::MAP_FAILED);
        // SAFETY: the mapping made above.
        assert_eq!(unsafe { libc::madvise(at, SLAB, libc::MADV_NOHUGEPAGE) }, 0);
        let mapped = |page: usize| {
            let mut v = 0u8;
            // SAFETY: one page of the mapping; one byte out.
            assert_eq!(unsafe { libc::mincore(at.cast::<u8>().add(page * PAGE).cast(), PAGE, &mut v) }, 0);
            v & 1 != 0
        };
        let pages = BLOCK / PAGE;
        let mut s = store_with(&[]);
        s.slabs[0].cpu = at as usize;
        let bytes = [7u8; 64];
        // SAFETY: `bytes` is readable; the copy lands in the mapping's block 1.
        unsafe { s.copy_on_cpu(bytes.as_ptr() as usize, 0, BLOCK as u64 + 128, 64) };
        assert!(mapped(2 * pages - 1), "block 1's last page, which the copy does not write, is faulted in");
        assert!(!mapped(pages - 1) && !mapped(2 * pages), "blocks 0 and 2 are not");
        // Block 1's pages dropped: a later copy into it faults nothing in first.
        // SAFETY: the mapping's block 1.
        assert_eq!(unsafe { libc::madvise(at.cast::<u8>().add(BLOCK).cast(), BLOCK, libc::MADV_DONTNEED) }, 0);
        // SAFETY: as above.
        unsafe { s.copy_on_cpu(bytes.as_ptr() as usize, 0, BLOCK as u64 + 2 * PAGE as u64, 64) };
        assert!(!mapped(2 * pages - 1), "block 1 was faulted in once");
        // SAFETY: the mapping made above.
        unsafe { libc::munmap(at, SLAB) };
    }

    #[test]
    fn a_piece_whose_window_a_the_card_cannot_be_shown_is_copied_on_the_cpu_and_the_rest_wait_in_order() {
        let mut card = vec![0u8; BLOCK];
        let mut s = store_with(&[B]);
        s.slabs[0].cpu = card.as_mut_ptr() as usize;
        let a: Vec<u8> = (1..=255u8).cycle().take(BLOCK).collect();
        let a0 = a.as_ptr() as usize;
        let identity = |at: usize, _| Some((7, (at - a0) as u64));
        // SAFETY: the A ranges lie in `a`; nothing is copied on the CPU here.
        unsafe { s.place(a0 + 64, B + 64, 32, identity) };
        s.stage(B, &[9; 4]);
        // SAFETY: as above.
        unsafe { s.place(a0 + 256, B + 256, 16, identity) };
        let refused = a0 + 256;
        let asked = std::cell::RefCell::new(Vec::new());
        // SAFETY: the A ranges lie in `a`, the card copies in `card`.
        let copied = unsafe {
            s.reveal_sources(|at, len| {
                asked.borrow_mut().push((at, len));
                at != refused
            })
        };
        assert_eq!(copied, 1);
        assert_eq!(asked.into_inner(), [(a0 + 64, 32), (a0 + 256, 16)], "each placed piece's A range, staged writes not");
        assert_eq!(card[256..272], a[256..272], "the refused piece, copied now");
        assert!(card[64..96].iter().all(|&b| b == 0), "the shown piece is the card's to copy");
        assert_eq!(s.pending.iter().map(|w| (w.b, w.is_title())).collect::<Vec<_>>(), [(B + 64, true), (B, false)]);
        assert_eq!((s.counts.placed_card, s.counts.placed_cpu), (1, 1));
        assert_eq!((s.counts.placed_card_bytes, s.counts.placed_cpu_bytes), (32, 16));
    }

    #[test]
    fn unbound_card_memory_is_reused_only_after_the_uploads_taken_before_are_done() {
        let mut s = store_with(&[B]);
        let free = s.free.len();
        s.outstanding.extend([3, 5]);
        s.next_upload = 6;
        let g = s.bound.remove(&B).unwrap();
        s.counts.retiring = 1;
        s.parked.push((g, 6));
        s.unpark();
        assert_eq!(s.free.len(), free, "uploads 3 and 5 may still write it");
        s.outstanding.remove(&3);
        s.unpark();
        assert_eq!(s.free.len(), free);
        s.outstanding.remove(&5);
        s.unpark();
        assert_eq!((s.free.len(), s.counts.retiring), (free + 1, 0));
        assert!(s.done_through(6));
        s.outstanding.insert(6);
        assert!(s.done_through(6), "an upload taken after does not hold it");
    }
}
