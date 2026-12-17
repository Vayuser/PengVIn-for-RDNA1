//! An allocator of streamed memory, in place of the title's pager (NV05, #1260).
//!
//! Adapted from Vesuvite `larp-gpu` `pager.rs` at `896443e` (GPL-3.0-or-later, credited
//! in `THIRD-PARTY.md`), with the title, the system and the storage queue behind the
//! [`Counters`] and [`Host`] traits so that the hand-out rules run in a test without a
//! title or a reservation.
//!
//! **What it replaces.** The title's pager hands streamed resources address ranges in two
//! windows (A for the CPU, B for the GPU) and maps pool pages under them with page-mapping
//! calls on its own copy queue. Here the windows are one arena of ordinary title memory
//! and nothing is mapped or unmapped in it: the title's entry points (`xmem_pager_alloc_resource_map`,
//! `xmem_pager_free_resource_map`) are replaced whole and call this module; the front end
//! publishes the arena as both windows, so every address the title derives from them is the
//! arena's own.
//!
//! **The arena.** A reservation of the window's size, committed where the title's pager
//! mapped pool pages and decommitted where it unmapped them: a block's first pages (as
//! many as its chunk's size rounded to 64 KiB, the title maps no more of a block) and a
//! small page, at the hand-out; all of them when the block or the emptied small page goes
//! back to the free ones.
//!
//! **The shapes**, as the title's pager hands them out:
//! - A chunk of [`BIG`] bytes or more gets a block of its own: 64 KiB pages, a power of two
//!   of them, aligned to the block's size, from a buddy allocator over the arena's pages
//!   ([`Buddy`]); the block owns only its chunk's pages, and the rest of it goes back to the free
//!   space at once, as the aligned blocks that make it up. A chunk of the CPU (a resource map's
//!   virtual chunk) takes the lowest free
//!   address that fits, one of the GPU (a physical chunk) the highest: each kind packs at its
//!   own end of the arena, so the space either has touched stays as small as what it holds at
//!   its peak, and the two kinds rarely share a stretch of the host's backing.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16 slots); a
//!   chunk of the CPU and one of the GPU never share a page. The first run of free slots that
//!   fits is taken, in the page nearest its kind's end that has one.
//! - A map with a page count (`kept`, the trim of its last virtual chunk) gives back all
//!   of that chunk but its first slots: its page becomes a small page whose first `kept`
//!   slots stay handed out.
//!
//! **The budget.** The title's counter `g_mem_stream_pool_used` is kept as the title's
//! pager keeps it, under the title's own lock (the caller's, around each call): a block
//! adds its chunk's size rounded to 64 KiB at the map's success, a new small page adds
//! 64 KiB, a small page emptied takes it back. A map whose estimate does not fit under
//! `g_mem_stream_pool_budget` is refused and sets `g_mem_stream_starved`; a new small
//! page is refused when the counter stands at the budget. The peak is kept.
//!
//! **Reads in flight.** The title's pager counts a block's users: a storage read into a
//! block holds it from its enqueue to its batch's poll, so a block released meanwhile is
//! not handed out again until the read is done. Here a block or an emptied small page that
//! a read still writes ([`Host::written`]) rests until the read is done. If the host
//! cannot decommit the range, it also rests. Both are retried before taking a new block.
//!
//! **Backing the host keeps.** A hand-out whose commit the host refuses for good
//! ([`Host::refuses`]) passes over it: the parts the host refuses leave the free space for good,
//! the rest goes back, and the hand-out takes the next extent. Given back, such an extent was the
//! first the next hand-out took, and was refused again. A commit refused otherwise refuses the
//! hand-out, and its extent is free again for the next.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is taken from
//! free space only, so two live ones cannot overlap; every release is checked against what
//! is live there (a block of that shape, or slots all handed out), and one that does not
//! match is refused and recorded ([`Pager::breaches`]), never acted on.

//!
//! **Kinds kept apart** (`dev.pager_vram`, [`Pager::segregate`]): the hand-outs of each
//! [`Kind`] (virtual chunks, placed physical chunks, the GPU sub-allocator's ranges) take 2 MiB
//! regions of their own ([`space`]), so that no backing block holds two kinds. Without it the
//! space is the one buddy allocator above and a range is a physical hand-out like any other.

use std::collections::{BTreeMap, BTreeSet};

mod map;
mod space;
#[cfg(test)]
mod tests;

use space::Space;

pub use map::{FreedMap, MapShape};

/// The pager's page and a small page's slot.
pub const PAGE: usize = 64 << 10;
/// A small page's slot.
pub const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
pub const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^`MAX_ORDER` pages.
const MAX_ORDER: usize = 20;
/// Slots in a small page.
const SLOTS: u32 = 16;
/// How many broken invariants keep their message.
const KEPT_BREACHES: usize = 64;

/// The title's counters and flag the allocator keeps, read and written by the caller
/// under the title's own pager lock (`g_xmem_pager_lock`).
pub trait Counters {
    /// `g_mem_stream_pool_used`.
    fn used(&self) -> u64;
    /// Sets `g_mem_stream_pool_used`.
    fn set_used(&mut self, used: u64);
    /// `g_mem_stream_pool_budget`.
    fn budget(&self) -> u64;
    /// Sets `g_mem_stream_starved`.
    fn starve(&mut self);
    /// Raises the peak of the used count to the used count.
    fn peak(&mut self);
}

/// What the allocator asks of the process around it.
pub trait Host {
    /// Commits `[at, at + len)` of the arena for a chunk of `kind`, none of it committed; false
    /// if the system refused.
    fn commit(&mut self, at: usize, len: usize, kind: Kind) -> bool;
    /// Gives `[at, at + len)` of the arena back to the system. Returns true once the
    /// whole range is decommitted. On false, the allocator retains the range and may
    /// retry the same request. Implementations must serialize this transition with DStorage
    /// writer admission and refuse while any accepted writer can still land in the range;
    /// `written` is only a snapshot and cannot by itself close the admission/decommit race.
    fn decommit(&mut self, at: usize, len: usize) -> bool;
    /// Whether a storage read not finished still writes any of `[at, at + len)`. This query is
    /// advisory unless writer admission and `decommit` share an atomic exclusion gate; it is not
    /// a lifetime lease.
    fn written(&self, at: usize, len: usize) -> bool;
    /// Whether the host refuses every commit over `[at, at + len)`, now and from now on: backing
    /// there it keeps for good. The allocator leaves such an extent out of its free space.
    fn refuses(&self, at: usize, len: usize) -> bool;
    /// `[at, at + len)` stopped being handed out: whatever was made from its bytes (buffers
    /// of the card, ray-tracing structures) ends.
    fn released(&mut self, at: usize, len: usize);
    /// The title's pager would unmap `[at, at + len)` of window B here (a physical chunk
    /// given back, a small page emptied): texture events hear it.
    fn unmapped(&mut self, at: usize, len: usize);
}

/// Counts of what the allocator did, for the frame line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub blocks_cpu: u64,
    pub blocks_gpu: u64,
    pub slots_cpu: u64,
    pub slots_gpu: u64,
    pub freed_cpu: u64,
    pub freed_gpu: u64,
    pub freed_slots_cpu: u64,
    pub freed_slots_gpu: u64,
    pub small_pages: u64,
    pub small_emptied: u64,
    pub made_small: u64,
    pub trims: u64,
    pub rested: u64,
    pub commits: u64,
    pub decommits: u64,
    /// Hand-outs refused for the title's budget, and the bytes they asked for.
    pub refused_budget: u64,
    pub refused_budget_bytes: u64,
    /// Hand-outs refused for room in the arena, and the bytes they asked for.
    pub refused_room: u64,
    pub refused_room_bytes: u64,
    /// Maps refused whole after some of their chunks were handed out.
    pub refused_maps: u64,
    /// Blocks and small chunks handed out as ranges of the GPU sub-allocator (kinds kept apart
    /// only; else they count as the GPU's), and those given back.
    pub blocks_range: u64,
    pub slots_range: u64,
    pub freed_range: u64,
    pub freed_slots_range: u64,
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk of a resource map (a placed resource's): the GPU's.
    Gpu,
    /// A range of the title's GPU sub-allocator, when kinds are kept apart ([`Pager::segregate`]);
    /// without, a range is handed out as [`Kind::Gpu`].
    Range,
}

impl Kind {
    /// Its index among the three: CPU 0, GPU 1, range 2.
    pub fn class(self) -> usize {
        match self {
            Kind::Cpu => 0,
            Kind::Gpu => 1,
            Kind::Range => 2,
        }
    }

    fn of_class(class: u8) -> Kind {
        match class {
            0 => Kind::Cpu,
            1 => Kind::Gpu,
            _ => Kind::Range,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: the kind of its chunks ([`Kind::class`]), and which of its 16 slots are handed
/// out.
#[derive(Clone, Copy, Debug)]
struct Small {
    class: u8,
    used: u16,
}

/// The longest run of free slots in a small page's bitmap: its start and length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..SLOTS {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots (1 to 16) in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=SLOTS - n).find(|&slot| used & (mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order, each at a page
/// aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at.is_multiple_of(1 << k) && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits, or with `high` the highest
    /// (the free block that ends highest, split from its top).
    fn take(&mut self, order: usize, high: bool) -> Option<u32> {
        let (mut k, mut at) = if high {
            (order..=MAX_ORDER)
                .filter_map(|k| Some((k, *self.free[k].last()?)))
                .max_by_key(|&(k, at)| at as u64 + (1u64 << k))?
        } else {
            (order..=MAX_ORDER)
                .filter_map(|k| Some((k, *self.free[k].first()?)))
                .min_by_key(|&(_, at)| at)?
        };
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            if high {
                self.free[k].insert(at);
                at += 1 << k;
            } else {
                self.free[k].insert(at + (1 << k));
            }
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }

    /// Gives back `[page, page + pages)` as the aligned blocks that make it up, each joining its
    /// free buddy as far as it goes.
    fn give_run(&mut self, mut page: u32, pages: u32) {
        let end = page + pages;
        while page < end {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| page.is_multiple_of(1 << k) && page as u64 + (1u64 << k) <= end as u64)
                .unwrap_or(0);
            self.give(page, order as usize);
            page += 1 << order;
        }
    }

    /// Free pages, all orders.
    fn free_pages(&self) -> u64 {
        self.free
            .iter()
            .enumerate()
            .map(|(k, set)| (set.len() as u64) << k)
            .sum()
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds them.
fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages.next_power_of_two().trailing_zeros() as usize
}

/// `bytes` rounded up to 64 KiB, as the title's own arithmetic does (wrapping).
pub fn round64k(bytes: u64) -> u64 {
    bytes.wrapping_add(0xFFFF) & !0xFFFF
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes one, so that its
/// address is its own.
fn slots_for(size: u64) -> u32 {
    (size.wrapping_add(4095) >> 12).clamp(1, SLOTS as u64) as u32
}

/// The committed extent of a hand-out with this logical size.
pub fn backing_len(size: u64) -> Option<usize> {
    if size < BIG {
        Some(slots_for(size) as usize * SLOT)
    } else {
        usize::try_from(size.checked_add(PAGE as u64 - 1)? & !(PAGE as u64 - 1)).ok()
    }
}

/// The streamed-memory allocator over an arena of `pages` 64 KiB pages at `base`.
pub struct Pager<H: Host> {
    host: H,
    base: usize,
    pages: u32,
    space: Space,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class ([`Kind::class`]) and longest free run (1 to 16)
    /// the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 3],
    /// Released blocks awaiting storage completion or successful host decommit
    /// (first page, order, committed pages and kind).
    resting: Vec<(u32, usize, u32, Kind)>,
    /// What is handed out, by the allocator's own count: blocks of chunks (their chunks'
    /// bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
    tally: Tally,
    breaches: Vec<String>,
    breached: u64,
}

impl<H: Host> Pager<H> {
    /// An allocator over `[base, base + len)`, whole 64 KiB pages of it.
    pub fn new(host: H, base: usize, len: usize) -> Pager<H> {
        let pages = (len / PAGE) as u32;
        Pager {
            host,
            base,
            pages,
            space: Space::plain(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting: Vec::new(),
            counted: 0,
            tally: Tally::default(),
            breaches: Vec::new(),
            breached: 0,
        }
    }

    /// Keeps the three kinds of hand-out in 2 MiB regions of their own from now on
    /// (`dev.pager_vram`): ranges are handed out as [`Kind::Range`]. Only before the first
    /// hand-out; false (nothing changed) after it.
    pub fn segregate(&mut self) -> bool {
        if !self.blocks.is_empty() || !self.small.is_empty() || !self.resting.is_empty() {
            return false;
        }
        self.space = Space::split(self.pages);
        true
    }

    /// Whether the kinds are kept apart.
    pub fn segregated(&self) -> bool {
        self.space.segregated()
    }

    /// The kind a range of the GPU sub-allocator is handed out and given back as.
    pub fn range_kind(&self) -> Kind {
        if self.segregated() { Kind::Range } else { Kind::Gpu }
    }

    /// 2 MiB regions held in part now, by kind (CPU, GPU, range; kinds kept apart only).
    pub fn partial_regions(&self) -> [u64; 3] {
        self.space.partial_regions()
    }

    /// The host, for the caller's own questions.
    pub fn host(&self) -> &H {
        &self.host
    }

    /// The host, to tell it about what the allocator does not see.
    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    /// What the allocator did so far.
    pub fn tally(&self) -> Tally {
        self.tally
    }

    /// What is handed out by the allocator's own count: blocks of chunks (their chunks'
    /// bytes rounded to 64 KiB) and small pages (64 KiB each).
    pub fn counted(&self) -> u64 {
        self.counted
    }

    /// The arena's length in bytes, whole pages.
    pub fn len(&self) -> usize {
        self.pages as usize * PAGE
    }

    /// Whether the arena has no pages.
    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }

    /// Bytes of the arena in no hand-out and in no resting block.
    pub fn free_bytes(&self) -> u64 {
        self.space.free_pages() * PAGE as u64
    }

    /// Whether `[at, at + len)` lies in the arena.
    pub fn in_arena(&self, at: usize, len: usize) -> bool {
        at >= self.base
            && at
                .checked_add(len)
                .is_some_and(|end| end <= self.base + self.len())
    }

    /// How many invariants were found broken, and the first of their messages.
    pub fn breaches(&self) -> (u64, &[String]) {
        (self.breached, &self.breaches)
    }

    fn breach(&mut self, what: std::fmt::Arguments) {
        self.breached += 1;
        if self.breaches.len() < KEPT_BREACHES {
            self.breaches.push(what.to_string());
        }
    }

    fn refuse_budget(&mut self, bytes: u64) {
        self.tally.refused_budget += 1;
        self.tally.refused_budget_bytes = self.tally.refused_budget_bytes.saturating_add(bytes);
    }

    fn refuse_room(&mut self, bytes: u64) {
        self.tally.refused_room += 1;
        self.tally.refused_room_bytes = self.tally.refused_room_bytes.saturating_add(bytes);
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = (off / PAGE) as u32;
        (page < self.pages).then_some(page)
    }

    fn commit(&mut self, page: u32, pages: u32, kind: Kind) -> bool {
        let (at, len) = (self.address(page), pages as usize * PAGE);
        if !self.host.commit(at, len, kind) {
            return false;
        }
        self.tally.commits += 1;
        true
    }

    /// A released block can rejoin the free space once reads are done and its backing is gone.
    /// Only its committed pages are its own: the rest of its buddy block went back when it was
    /// handed out.
    fn recycle(&mut self, page: u32, order: usize, committed: u32, kind: Kind) -> bool {
        let at = self.address(page);
        let len = committed as usize * PAGE;
        let own = if committed == 0 { 1 << order } else { committed };
        if self.host.written(at, own as usize * PAGE) || !self.host.decommit(at, len) {
            return false;
        }
        self.tally.decommits += 1;
        self.space.give_run(page, own, kind);
        true
    }

    fn give(&mut self, page: u32, order: usize, committed: u32, kind: Kind) {
        if !self.recycle(page, order, committed, kind) {
            self.resting.push((page, order, committed, kind));
            self.tally.rested += 1;
        }
    }

    /// Retry blocks that could not be recycled when given back.
    fn settle(&mut self) {
        let mut i = 0;
        while i < self.resting.len() {
            let (page, order, committed, kind) = self.resting[i];
            if self.recycle(page, order, committed, kind) {
                // Resting blocks are independent; their order does not affect release.
                self.resting.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// A block of 2^`order` pages for a hand-out of `kind`, its first `pages` committed. A block
    /// whose commit the host refuses for good is passed over; a commit refused otherwise refuses
    /// the hand-out.
    fn take_committed(&mut self, order: usize, pages: u32, kind: Kind) -> Option<u32> {
        loop {
            let page = self.space.take(order, kind)?;
            if self.commit(page, pages, kind) {
                return Some(page);
            }
            if !self.host.refuses(self.address(page), pages as usize * PAGE) {
                self.space.give(page, order, kind);
                return None;
            }
            // Its parts the host does not refuse go back, a block of its backing at a time.
            let size = 1u32 << order.min(MAX_ORDER);
            let step = size.min(1 << space::REGION_ORDER);
            for first in (page..page + size).step_by(step as usize) {
                if !self.host.refuses(self.address(first), step as usize * PAGE) {
                    self.space.give_run(first, step, kind);
                }
            }
        }
    }

    /// Retry backing returns after the owner has closed writer admission.
    pub fn collect_returns(&mut self) {
        self.settle();
    }

    /// How many released blocks are still waiting to be recycled.
    pub fn resting(&self) -> usize {
        self.resting.len()
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes` (a multiple of
    /// 64 KiB).
    fn block(&mut self, bytes: u64, kind: Kind) -> Option<usize> {
        let order = order_for(bytes);
        self.settle();
        let committed = (round64k(bytes) / PAGE as u64) as u32;
        let Some(page) = self.take_committed(order, committed, kind) else {
            self.refuse_room(round64k(bytes));
            return None;
        };
        // The block keeps its alignment but owns only its chunk's pages: the rest of it is free
        // at once, for the next hand-outs (the host backs what is committed, so a power of two's
        // tail would otherwise hold backing no one can use until the block goes back).
        self.space.give_run(page + committed, (1u32 << order) - committed, kind);
        self.blocks.insert(
            page,
            Block {
                order: order as u8,
                kind,
                committed,
            },
        );
        self.counted += round64k(bytes);
        Some(self.address(page))
    }

    /// Gives back the block at `address` that was handed out as `kind` for `bytes`: its
    /// bytes counted, or None (recorded) if no such block is live.
    fn unblock(&mut self, address: usize, bytes: u64, kind: Kind, what: &str) -> Option<Block> {
        let page = self
            .page_of(address)
            .filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            self.breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"
            ));
            return None;
        };
        let committed = round64k(bytes) / PAGE as u64;
        if b.kind != kind || u64::from(b.committed) != committed {
            self.breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                u64::from(b.committed) * PAGE as u64
            ));
            return None;
        }
        self.blocks.remove(&page);
        self.give(page, b.order as usize, b.committed, b.kind);
        self.counted = self.counted.saturating_sub(round64k(bytes));
        self.host.released(address, b.committed as usize * PAGE);
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let run = if s.used == u16::MAX {
            0
        } else {
            longest_free(s.used).1
        } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.class)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    /// `n` slots (1 to 16) in a small page of `kind`, from an existing page if one has
    /// them; a new page adds 64 KiB to the title's count, unless it stands at the budget.
    fn slots(&mut self, t: &mut impl Counters, n: u32, kind: Kind) -> Option<usize> {
        let class = kind.class();
        // The end its kind packs at (ranges, kept apart, pack low with the CPU's).
        let high = if self.segregated() { kind == Kind::Gpu } else { kind != Kind::Cpu };
        if n <= 15 {
            let runs = (n as usize..=16).map(|run| &self.runs[class][run]);
            let found = if high {
                runs.filter_map(|pages| pages.last().copied()).max()
            } else {
                runs.filter_map(|pages| pages.first().copied()).min()
            };
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot =
                    first_fit(s.used, n).expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        let asked = u64::from(n) * SLOT as u64;
        // The title's own test is equality; at or past the budget is the same refusal when the
        // budget can shrink under the count (NV05's shared pool).
        if t.used() >= t.budget() {
            t.starve();
            self.refuse_budget(asked);
            return None;
        }
        self.settle();
        let Some(page) = self.take_committed(0, 1, kind) else {
            self.refuse_room(asked);
            return None;
        };
        t.set_used(t.used() + PAGE as u64);
        self.counted += PAGE as u64;
        self.set_small(
            page,
            Small {
                class: class as u8,
                used: ((1u32 << n) - 1) as u16,
            },
        );
        self.tally.small_pages += 1;
        Some(self.address(page))
    }

    /// Gives back `n` slots from `address` (the title's `xmem_pager_free_small`): a page
    /// handed out as a one-page block becomes a small page first, all of its slots handed
    /// out; a small page emptied goes back, and takes 64 KiB from the title's count.
    fn unslot(&mut self, t: &mut impl Counters, address: usize, n: u32, what: &str) {
        let Some(page) = self.page_of(address) else {
            self.breach(format_args!(
                "{what}: {address:#x} is outside the arena; nothing is given back"
            ));
            return;
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if n == 0 || slot + n > SLOTS || !address.is_multiple_of(SLOT) {
            self.breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return;
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.committed == 1 => {
                    let class = b.kind.class() as u8;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(
                        page,
                        Small {
                            class,
                            used: u16::MAX,
                        },
                    );
                    self.tally.made_small += 1;
                }
                _ => {
                    self.breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return;
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            self.breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return;
        }
        s.used &= !mask;
        self.host.released(address, (n as usize) << 12);
        if s.used != 0 {
            self.set_small(page, s);
            return;
        }
        let kind = Kind::of_class(self.small[&page].class);
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1, kind);
        t.set_used(t.used().wrapping_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        self.tally.small_emptied += 1;
        // The title's pager unmaps it for both processors.
        let at = self.address(page);
        self.host.unmapped(at, PAGE);
    }
}
