use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use pengvin_probe::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::VkError;
use super::context::VkContext;
use super::ffi::{
    VK_ERROR_OUT_OF_DEVICE_MEMORY, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,
    VK_MEMORY_PROPERTY_PROTECTED_BIT, VK_NULL_HANDLE,
    VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, VK_SUCCESS, VkDeviceMemory, VkDeviceSize,
    VkMemoryAllocateInfo, VkMemoryRequirements,
};

const PAGE: u64 = 64 << 10;
const PIECE: u64 = 512 << 10;
const GRANULE: u64 = 256;
const NEAR_MISSES: usize = 32;
const TEND_EVERY: Duration = Duration::from_millis(100);
const GIVE_PIECE: u64 = 2 << 20;
const GIVE_EVERY: Duration = Duration::from_secs(2);
const GIVE_MOST: u64 = 512 << 20;
const GIVE_RUN: u64 = 8 * GIVE_PIECE;
const COMPACT_MIN_FREE: u64 = 256 << 20;
const COMPACT_MIN_FREE_COMFORTABLE: u64 = 768 << 20;
const COMPACT_HEADROOM: u64 = 64 << 20;
const COMPACT_RETRY_COOLDOWN: Duration = Duration::from_secs(3);
const COMPACT_PINNED_COOLDOWN: Duration = Duration::from_secs(30);
const COMPACT_INVALID_BASE_COOLDOWN: Duration = Duration::from_secs(8);
const COMPACT_INVALID_MAX_COOLDOWN: Duration = Duration::from_secs(60);
const COMPACT_GTT_MIN_FREE: u64 = 3072 << 20;
const COMPACT_GTT_HIGH_WATER: u64 = 12288 << 20;
const CALLER_PAGES_MIN_BLOCK: u64 = 8 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CompactPolicy {
    min_free: u64,
    free_ratio_denom: u64,
    max_block_fill_tenths: u64,
}

impl CompactPolicy {
    const fn tight() -> Self {
        Self {
            min_free: COMPACT_MIN_FREE,
            free_ratio_denom: 8,
            max_block_fill_tenths: 7,
        }
    }

    const fn comfortable() -> Self {
        Self {
            min_free: COMPACT_MIN_FREE_COMFORTABLE,
            free_ratio_denom: 4,
            max_block_fill_tenths: 5,
        }
    }

    fn from_budget(sample: crate::d3d12x::accounts::BudgetSample) -> Self {
        if sample.vram_total == 0 {
            return Self::tight();
        }
        let vram_reserve = crate::d3d12x::accounts::vram_reserve_bytes(sample.vram_total);
        let vram_free = sample.vram_total.saturating_sub(sample.vram_used);
        let gtt_pressured = sample.gtt_total > 0
            && (sample.gtt_total.saturating_sub(sample.gtt_used) < COMPACT_GTT_MIN_FREE
                || sample.gtt_used > COMPACT_GTT_HIGH_WATER);
        if sample.evicted_vram == 0 && !gtt_pressured && vram_free >= (vram_reserve * 3) / 4 {
            Self::comfortable()
        } else {
            Self::tight()
        }
    }
}

fn compact_invalid_backoff(streak: u32) -> Duration {
    let shift = streak.saturating_sub(1).min(4);
    (COMPACT_INVALID_BASE_COOLDOWN * (1u32 << shift)).min(COMPACT_INVALID_MAX_COOLDOWN)
}

static COMPACT: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static COMPACT_DIAG: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];

fn noted(counter: &AtomicU64, n: u64) {
    if pengvin_probe::ON {
        counter.fetch_add(n, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
pub enum CompactAbort {
    NotSubmitted,
    Unmap,
    Invalidated,
    Commit,
}

pub fn note_compact_moved(bytes: u64) {
    noted(&COMPACT[1], bytes);
}

pub fn note_compact_abort(why: CompactAbort) {
    noted(&COMPACT[4], 1);
    let idx = match why {
        CompactAbort::NotSubmitted => 7,
        CompactAbort::Unmap => 8,
        CompactAbort::Invalidated => 9,
        CompactAbort::Commit => 10,
    };
    noted(&COMPACT_DIAG[idx], 1);
}

pub fn note_compact_skip_in_flight() {
    noted(&COMPACT_DIAG[0], 1);
}

pub fn note_compact_skip_no_prepared() {
    noted(&COMPACT_DIAG[4], 1);
}

pub fn note_compact_unmovable(bytes: u64) {
    noted(&COMPACT_DIAG[11], 1);
    noted(&COMPACT_DIAG[12], bytes);
}

pub fn note_compact_prep_fail() {
    noted(&COMPACT_DIAG[13], 1);
}

pub fn set_compact_in_flight(count: u64) {
    if pengvin_probe::ON {
        COMPACT_DIAG[14].store(count, Ordering::Relaxed);
    }
}

static GIVES: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

fn runs_of(pieces: impl IntoIterator<Item = u64>, most: u64) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for piece in pieces {
        match runs.last_mut() {
            Some((start, len)) if *start + *len == piece && *len + GIVE_PIECE <= most => *len += GIVE_PIECE,
            _ => runs.push((piece, GIVE_PIECE)),
        }
    }
    runs
}

static GROWN_ZEROED: AtomicU64 = AtomicU64::new(0);

pub fn grown_zeroed() -> u64 {
    GROWN_ZEROED.load(Ordering::Relaxed)
}

fn split_unknown(ranges: &[(u64, u64)], keep: u64) -> (Vec<(u64, u64)>, Vec<(u64, u64)>) {
    let (mut mine, mut theirs) = (Vec::new(), Vec::new());
    for &(at, len) in ranges {
        let end = at + len;
        if at < keep {
            mine.push((at, end.min(keep) - at));
        }
        if end > keep {
            let from = at.max(keep);
            theirs.push((from - keep, end - from));
        }
    }
    (mine, theirs)
}

fn cut_out(set: &mut BTreeMap<u64, u64>, at: u64, size: u64) -> Vec<(u64, u64)> {
    let end = at + size;
    let mut cut: Vec<(u64, u64)> = Vec::new();
    if let Some((&start, &len)) = set.range(..at).next_back()
        && start + len > at
    {
        cut.push((start, len));
    }
    cut.extend(set.range(at..end).map(|(&s, &l)| (s, l)));
    let mut missing = Vec::new();
    let mut next = at;
    for (start, len) in cut {
        set.remove(&start);
        let (from, to) = (start.max(at), (start + len).min(end));
        if start < at {
            set.insert(start, at - start);
        }
        if start + len > end {
            set.insert(end, start + len - end);
        }
        if from > next {
            missing.push((next - at, from - next));
        }
        next = next.max(to);
    }
    if next < end {
        missing.push((next - at, end - next));
    }
    missing
}

fn join_in(set: &mut BTreeMap<u64, u64>, at: u64, size: u64) {
    cut_out(set, at, size);
    let (mut start, mut len) = (at, size);
    if let Some((&before, &n)) = set.range(..at).next_back()
        && before + n == at
    {
        set.remove(&before);
        start = before;
        len += n;
    }
    if let Some(n) = set.remove(&(at + size)) {
        len += n;
    }
    set.insert(start, len);
}

pub struct Allocation {
    pub memory: VkDeviceMemory,
    pub offset: VkDeviceSize,
    pub size: VkDeviceSize,
    pub memory_type: u32,
    pub address: u64,
    pub window: usize,
    block: u64,
    unknown: Vec<(u64, u64)>,
    zeroed: bool,
    aliasable: bool,
    used_for: Option<ImageUse>,
}

impl Allocation {
    pub fn block_id(&self) -> u64 {
        self.block
    }

    pub fn is_aliasable(&self) -> bool {
        self.aliasable
    }

    pub(crate) fn mark_aliasable(&mut self) {
        self.aliasable = true;
    }

    #[cfg(test)]
    pub(crate) fn for_test(size: VkDeviceSize, aliasable: bool) -> Self {
        Self {
            memory: 1,
            offset: 0,
            size,
            memory_type: 0,
            address: 0,
            window: 0,
            block: u64::MAX,
            unknown: Vec::new(),
            zeroed: false,
            aliasable,
            used_for: None,
        }
    }

    pub fn unknown(&self) -> &[(u64, u64)] {
        &self.unknown
    }

    pub fn is_zeroed(&self) -> bool {
        self.zeroed
    }

    pub fn mark_dirty(&mut self) {
        self.zeroed = false;
    }

    pub fn zeroed(&mut self) {
        self.zeroed = true;
        self.unknown.clear();
    }

    pub fn can_merge_with(&self, next: &Self) -> bool {
        self.memory_type == next.memory_type
            && self.block == next.block
            && self.memory == next.memory
            && self.offset.checked_add(self.size) == Some(next.offset)
            && (self.address == 0) == (next.address == 0)
            && (self.address == 0 || self.address.checked_add(self.size) == Some(next.address))
            && (self.window == 0) == (next.window == 0)
            && (self.window == 0 || self.window.checked_add(self.size as usize) == Some(next.window))
    }

    pub fn merge_adjacent(&mut self, next: Self) {
        debug_assert!(self.can_merge_with(&next));
        // Its bytes are this one's from here on: `next` must not give them back.
        let mut next = std::mem::ManuallyDrop::new(next);
        let shift = self.size;
        for (off, len) in std::mem::take(&mut next.unknown) {
            let shifted = shift + off;
            if let Some(last) = self.unknown.last_mut()
                && last.0 + last.1 == shifted
            {
                last.1 += len;
            } else {
                self.unknown.push((shifted, len));
            }
        }
        let before = self.size;
        self.size += next.size;
        if let Some(used_for) = self.used_for {
            IN_USE.sub(used_for, before);
        }
        if let Some(used_for) = next.used_for {
            IN_USE.sub(used_for, next.size);
        }
        self.used_for = self.used_for.or(next.used_for);
        if let Some(used_for) = self.used_for {
            IN_USE.add(used_for, self.size);
        }
        self.zeroed &= next.zeroed;
        let kind = next.memory_type as usize;
        if let Some(heap) = HEAP.get() {
            locked(&heap.kinds[kind]).allocations -= 1;
        }
    }

    pub fn split(&mut self, keep: u64) -> Option<Allocation> {
        if keep == 0 || keep >= self.size {
            return None;
        }
        let (mine, theirs) = split_unknown(&self.unknown, keep);
        let rest = Allocation {
            memory: self.memory,
            offset: self.offset + keep,
            size: self.size - keep,
            memory_type: self.memory_type,
            address: if self.address != 0 { self.address + keep } else { 0 },
            window: if self.window != 0 { self.window + keep as usize } else { 0 },
            block: self.block,
            unknown: theirs,
            zeroed: self.zeroed,
            aliasable: false,
            used_for: self.used_for,
        };
        if let Some(used_for) = self.used_for {
            IN_USE.sub(used_for, self.size);
            IN_USE.add(used_for, keep);
            IN_USE.add(used_for, rest.size);
        }
        self.unknown = mine;
        self.size = keep;
        if let Some(heap) = HEAP.get() {
            locked(&heap.kinds[self.memory_type as usize]).allocations += 1;
        }
        Some(rest)
    }
}

impl Allocation {
    fn uncount(&mut self) {
        if let Some(used_for) = self.used_for.take() {
            IN_USE.sub(used_for, self.size);
        }
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        self.uncount();
        if let Some(heap) = HEAP.get() {
            heap.give_back(self);
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Usage {
    pub card_bytes: u64,
    pub card_used: u64,
    pub host_bytes: u64,
    pub host_used: u64,
    pub title_bytes: u64,
    pub title_used: u64,
    pub pages_bytes: u64,
    pub pages_used: u64,
    pub space_bytes: u64,
    pub space_used: u64,
    pub blocks: u64,
    pub allocations: u64,
}

#[derive(Clone, Copy)]
struct Backing {
    memory: VkDeviceMemory,
    base: u64,
    address: usize,
    window: usize,
}

struct Block {
    backing: Backing,
    size: u64,
    free: BTreeMap<u64, u64>,
    used: u64,
    whole: bool,
    zero: BTreeMap<u64, u64>,
    idle: BTreeSet<u64>,
    gone: BTreeSet<u64>,
    waking: BTreeSet<u64>,
    leaving: BTreeSet<u64>,
    draining: bool,
    drain_start_used: u64,
    skip_drain_until: Option<Instant>,
    churn_backoff_until: Option<Instant>,
    invalid_streak: u32,
    draining_pieces: BTreeMap<u64, u64>,
    skip_piece_until: BTreeMap<u64, Instant>,
    piece_churn_until: BTreeMap<u64, (Instant, u32)>,
}

#[derive(Debug, Clone)]
pub enum DrainTarget {
    Blocks(std::collections::HashSet<u64>),
    Pieces(HashMap<u64, BTreeSet<u64>>),
}

impl DrainTarget {
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Blocks(b) => b.is_empty(),
            Self::Pieces(p) => p.is_empty(),
        }
    }

    pub fn matches(&self, block_id: u64, offset: u64, size: u64) -> bool {
        match self {
            Self::Blocks(b) => b.contains(&block_id),
            Self::Pieces(p) => p.get(&block_id).is_some_and(|pieces| {
                let first = offset / GIVE_PIECE * GIVE_PIECE;
                pieces.range(first..offset.saturating_add(size)).next().is_some()
            }),
        }
    }
}

#[derive(Default)]
struct Kind {
    given: u64,
    scanned: Option<Instant>,
    blocks: HashMap<u64, Block>,
    ranges: BTreeSet<(u64, u64, u64)>,
    capacity: u64,
    used: u64,
    allocations: u64,
    growing: u32,
    wanted: bool,
    next: u64,
    taken: u64,
    spare: u64,
    quiet_for: Duration,
    pace: Option<(Instant, u64)>,
    grow_cost: Duration,
    refused: Option<(u64, Instant, u64)>,
}

static FREED: Mutex<std::collections::VecDeque<(u64, u64, u64)>> = Mutex::new(std::collections::VecDeque::new());
const FREED_KEPT: usize = 4096;

fn note_freed(address: u64, size: u64) {
    if address == 0 {
        return;
    }
    let mut ring = locked(&FREED);
    if ring.len() >= FREED_KEPT {
        ring.pop_front();
    }
    ring.push_back((address, size, crate::frame::current()));
}

fn free_at(free: &BTreeMap<u64, u64>, offset: u64) -> bool {
    free.range(..=offset).next_back().is_some_and(|(&at, &len)| offset < at + len)
}

pub enum Whose {
    Live(String),
    Freed(String),
    Skipped(String),
}

fn without_waiting<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

pub fn whose(at: u64, len: u64) -> Vec<Whose> {
    let Some(heap) = HEAP.get() else {
        return Vec::new();
    };
    let end = at.saturating_add(len.max(1));
    let mut out = Vec::new();
    for (k, kind) in heap.kinds.iter().enumerate() {
        let k = k as u32;
        let name = if k == heap.space {
            "address space for images held by pages".to_string()
        } else if k == heap.pages {
            "pages of images held by pages".to_string()
        } else if Some(k) == heap.title {
            "title memory".to_string()
        } else {
            format!("memory type {k}")
        };
        let Some(kind) = without_waiting(kind) else {
            out.push(Whose::Skipped(format!("{name}: another thread holds its lock, not looked at")));
            continue;
        };
        for (&id, b) in &kind.blocks {
            let from = b.backing.address as u64;
            if from == 0 || from >= end || from.saturating_add(b.size) <= at {
                continue;
            }
            let offset = at.saturating_sub(from);
            out.push(Whose::Live(format!(
                "block {id} of {name} at {from:#x}+{:#x}: the overlap begins at offset {offset:#x}, {}; the block has {:#x} bytes in use{}",
                b.size,
                if b.whole || !free_at(&b.free, offset) { "in use" } else { "free (no allocation there)" },
                b.used,
                if b.whole { ", one allocation" } else { "" }
            )));
        }
    }
    match without_waiting(&FREED) {
        Some(ring) => {
            for &(from, size, frame) in ring.iter().rev().filter(|&&(from, size, _)| from < end && from.saturating_add(size) > at).take(4) {
                out.push(Whose::Freed(format!("a block at {from:#x}+{size:#x}, given back in frame {frame} (now {})", crate::frame::current())));
            }
        }
        None => out.push(Whose::Skipped("blocks given back recently: another thread holds their lock, not looked at".to_string())),
    }
    out
}

static LET_GO: AtomicU64 = AtomicU64::new(0);

const REFUSED_FOR: Duration = Duration::from_millis(100);

static SPACE_REFUSED: AtomicU64 = AtomicU64::new(0);

pub fn space_refused() -> u64 {
    SPACE_REFUSED.load(Ordering::Relaxed)
}

pub fn space_gauge() -> Option<(u64, u64, u64)> {
    let heap = HEAP.get()?;
    let k = locked(&heap.kinds[heap.space as usize]);
    Some((
        k.used,
        k.capacity,
        k.ranges.last().map_or(0, |&(len, _, _)| len),
    ))
}

impl Kind {
    fn add(&mut self, backing: Backing, size: u64, whole: bool) -> u64 {
        let id = self.next;
        self.next += 1;
        let mut free = BTreeMap::new();
        if !whole {
            free.insert(0, size);
            self.ranges.insert((size, id, 0));
        }
        self.capacity += size;
        self.blocks.insert(
            id,
            Block {
                backing,
                size,
                free,
                used: 0,
                whole,
                idle: BTreeSet::new(),
                gone: BTreeSet::new(),
                waking: BTreeSet::new(),
                leaving: BTreeSet::new(),
                zero: BTreeMap::new(),
                draining: false,
                drain_start_used: 0,
                skip_drain_until: None,
                churn_backoff_until: None,
                invalid_streak: 0,
                draining_pieces: BTreeMap::new(),
                skip_piece_until: BTreeMap::new(),
                piece_churn_until: BTreeMap::new(),
            },
        );
        id
    }

    fn take_zero(&mut self, id: u64, at: u64, size: u64) -> Vec<(u64, u64)> {
        match self.blocks.get_mut(&id) {
            Some(block) if !block.zero.is_empty() => cut_out(&mut block.zero, at, size),
            _ => vec![(0, size)],
        }
    }

    fn put_zero(&mut self, id: u64, at: u64, size: u64) {
        if let Some(block) = self.blocks.get_mut(&id)
            && !block.whole
        {
            join_in(&mut block.zero, at, size);
        }
    }

    fn fit(&mut self, size: u64, align: u64) -> Option<(u64, u64)> {
        let mut found = self
            .ranges
            .range((size, 0, 0)..)
            .take(NEAR_MISSES)
            .find(|&&(len, _, offset)| offset.next_multiple_of(align) + size <= offset + len)
            .copied();
        if found.is_none() {
            found = self.ranges.range((size + align - GRANULE, 0, 0)..).next().copied();
        }
        let (len, id, offset) = found?;
        let at = offset.next_multiple_of(align);
        let block = self.blocks.get_mut(&id)?;
        self.ranges.remove(&(len, id, offset));
        block.free.remove(&offset);
        if at > offset {
            block.free.insert(offset, at - offset);
            self.ranges.insert((at - offset, id, offset));
        }
        let (end, tail) = (at + size, offset + len - (at + size));
        if tail > 0 {
            block.free.insert(end, tail);
            self.ranges.insert((tail, id, end));
        }
        block.used += size;
        self.used += size;
        self.taken += size;
        self.allocations += 1;
        Some((id, at))
    }

    fn for_each_clean_span(block: &Block, offset: u64, len: u64, allow_gone: bool, mut f: impl FnMut(u64, u64)) {
        let end = offset + len;
        if block.draining_pieces.is_empty() && (allow_gone || block.gone.is_empty()) {
            f(offset, end);
            return;
        }
        let mut cur = offset;
        let mut piece = offset / GIVE_PIECE * GIVE_PIECE;
        while piece < end {
            let blocked = block.draining_pieces.contains_key(&piece)
                || (!allow_gone && block.gone.contains(&piece));
            if blocked {
                if piece > cur {
                    f(cur, piece);
                }
                cur = (piece + GIVE_PIECE).min(end);
            }
            piece += GIVE_PIECE;
        }
        if cur < end {
            f(cur, end);
        }
    }

    fn newly_dirtied_pieces(offset: u64, len: u64, at: u64, size: u64) -> u64 {
        let full_start = offset.next_multiple_of(GIVE_PIECE);
        let full_end = (offset + len) / GIVE_PIECE * GIVE_PIECE;
        if full_end <= full_start {
            return 0;
        }
        let first_piece = at / GIVE_PIECE * GIVE_PIECE;
        let last_piece_end = (at + size - 1) / GIVE_PIECE * GIVE_PIECE + GIVE_PIECE;
        let ov_start = first_piece.max(full_start);
        let ov_end = last_piece_end.min(full_end);
        ov_end.saturating_sub(ov_start) / GIVE_PIECE
    }

    fn commit_fit(&mut self, len: u64, id: u64, offset: u64, at: u64, size: u64) -> Option<(u64, u64)> {
        let block = self.blocks.get_mut(&id)?;
        self.ranges.remove(&(len, id, offset));
        block.free.remove(&offset);
        if at > offset {
            block.free.insert(offset, at - offset);
            self.ranges.insert((at - offset, id, offset));
        }
        let (end, tail) = (at + size, offset + len - (at + size));
        if tail > 0 {
            block.free.insert(end, tail);
            self.ranges.insert((tail, id, end));
        }
        block.used += size;
        self.used += size;
        self.taken += size;
        self.allocations += 1;
        Some((id, at))
    }

    fn fit_packed(&mut self, size: u64, align: u64, piece_aware: bool, allow_gone: bool) -> Option<(u64, u64)> {
        let scan_limit = if piece_aware { 1024 } else { 512 };
        /// How good a fit is: the greatest wins.
        type Rank = (bool, bool, bool, std::cmp::Reverse<u64>, u128, u64);
        /// The range's length, block and offset, and where in it the allocation starts.
        type Fit = (u64, u64, u64, u64);
        let mut best: Option<(Rank, Fit)> = None;
        for (scanned, &(len, id, offset)) in self.ranges.range((size, 0, 0)..).enumerate() {
            if scanned >= scan_limit && best.is_some() {
                break;
            }
            let Some(block) = self.blocks.get(&id) else {
                continue;
            };
            let dense = block.used * 2 >= block.size;
            let ratio = (block.used as u128 * 10_000) / block.size.max(1) as u128;
            if !piece_aware {
                let at = offset.next_multiple_of(align);
                if at + size > offset + len {
                    continue;
                }
                // For whole-image blocks (`kind 7`), bucket by quartile density (`0..=3`) so sparse
                // blocks drain, while keeping best-fit hole tightness (`u64::MAX - len`) first within
                // a tier so small textures never chop up large contiguous holes needed by RTs/cubes.
                let tier = ((block.used * 4) / block.size.max(1)).min(3) as u128;
                let score = (true, true, tier >= 2, std::cmp::Reverse(3 - tier as u64), u64::MAX as u128 - len as u128, ratio as u64);
                if best.is_none_or(|(b, _)| score > b) {
                    best = Some((score, (len, id, offset, at)));
                    if tier >= 3 {
                        break;
                    }
                }
                continue;
            }
            let mut hit_ideal = false;
            Self::for_each_clean_span(block, offset, len, allow_gone, |span_start, span_end| {
                if span_end - span_start < size {
                    return;
                }
                let at_front = span_start.next_multiple_of(align);
                let at_back = (span_end - size) & !(align - 1);
                let candidates = if at_back >= span_start && at_back != at_front {
                    [Some(at_front), Some(at_back)]
                } else {
                    [Some(at_front), None]
                };
                for at in candidates.into_iter().flatten() {
                    if at + size > span_end {
                        continue;
                    }
                    let first_piece = at / GIVE_PIECE * GIVE_PIECE;
                    let last_piece_end = (at + size - 1) / GIVE_PIECE * GIVE_PIECE + GIVE_PIECE;
                    let resident = block.gone.range(first_piece..last_piece_end).next().is_none();
                    if !allow_gone && !resident {
                        continue;
                    }
                    let not_idle = block.idle.range(first_piece..last_piece_end).next().is_none();
                    let dirtied = Self::newly_dirtied_pieces(offset, len, at, size);
                    let score = (resident, not_idle, dense, std::cmp::Reverse(dirtied), ratio, u64::MAX - len);
                    if best.is_none_or(|(b, _)| score > b) {
                        best = Some((score, (len, id, offset, at)));
                        if resident && not_idle && dense && dirtied == 0 && ratio >= 8500 {
                            hit_ideal = true;
                        }
                    }
                }
            });
            if hit_ideal {
                break;
            }
        }
        let (len, id, offset, at) = best.map(|(_, r)| r)?;
        self.commit_fit(len, id, offset, at, size)
    }

    fn fit_packed_chunk(&mut self, max_size: u64, min_size: u64, align: u64, allow_gone: bool) -> Option<(u64, u64, u64)> {
        /// How good a chunk is: the greatest wins.
        type Rank = (bool, bool, bool, u64, bool, bool, std::cmp::Reverse<u64>, u64, u128);
        /// The range's length, block and offset, and the chunk's start and size.
        type Chunk = (u64, u64, u64, u64, u64);
        let mut best: Option<(Rank, Chunk)> = None;
        let want_large = max_size.min(PIECE);
        for &(len, id, offset) in self.ranges.range((min_size, 0, 0)..).rev().take(512) {
            let Some(block) = self.blocks.get(&id) else {
                continue;
            };
            let dense = block.used * 2 >= block.size;
            let ratio = (block.used as u128 * 10_000) / block.size.max(1) as u128;
            Self::for_each_clean_span(block, offset, len, allow_gone, |span_start, span_end| {
                let at_front = span_start.next_multiple_of(align);
                if at_front >= span_end {
                    return;
                }
                let avail = (span_end - at_front) / align * align;
                let chunk = avail.min(max_size);
                if chunk < min_size {
                    return;
                }
                let at_back = (span_end - chunk) & !(align - 1);
                let candidates = if at_back >= span_start && at_back != at_front {
                    [Some(at_front), Some(at_back)]
                } else {
                    [Some(at_front), None]
                };
                for at in candidates.into_iter().flatten() {
                    if at + chunk > span_end {
                        continue;
                    }
                    let first_piece = at / GIVE_PIECE * GIVE_PIECE;
                    let last_piece_end = (at + chunk - 1) / GIVE_PIECE * GIVE_PIECE + GIVE_PIECE;
                    let resident = block.gone.range(first_piece..last_piece_end).next().is_none();
                    if !allow_gone && !resident {
                        continue;
                    }
                    let not_idle = block.idle.range(first_piece..last_piece_end).next().is_none();
                    let dirtied = Self::newly_dirtied_pieces(offset, len, at, chunk);
                    let full_fit = chunk == max_size;
                    let size_tier = if max_size > PIECE { chunk } else { 0 };
                    let score = (resident, not_idle, full_fit, size_tier, chunk >= want_large, dense, std::cmp::Reverse(dirtied), chunk, ratio);
                    if best.is_none_or(|(b, _)| score > b) {
                        best = Some((score, (len, id, offset, at, chunk)));
                    }
                }
            });
        }
        let (len, id, offset, at, chunk) = best.map(|(_, r)| r)?;
        let (id, at) = self.commit_fit(len, id, offset, at, chunk)?;
        Some((id, at, chunk))
    }

    fn spare_wanted(&self, low_water: u64) -> u64 {
        self.spare.max(if self.quiet_for >= GIVE_EVERY { low_water / 2 } else { low_water })
    }

    fn reserve(&self, pool: &super::host::PoolPolicy, limit: u64) -> u64 {
        let floor = if self.quiet_for >= GIVE_EVERY { pool.low_water } else { pool.spare };
        self.spare.max(floor).min(limit)
    }

    fn resident_free(&self) -> u64 {
        self.capacity.saturating_sub(self.used).saturating_sub(self.given)
    }

    fn idle_runs(&mut self, most: u64, keep: u64) -> Vec<(u64, u64, u64)> {
        let mut left = most.min(self.resident_free().saturating_sub(keep)) / GIVE_PIECE;
        let mut order: Vec<(u64, u64)> =
            self.blocks.iter().filter(|(_, b)| !b.whole && !b.draining && b.used != 0).map(|(&id, b)| (b.used, id)).collect();
        order.sort_unstable();
        let mut runs = Vec::new();
        for (_, id) in order {
            let Some(block) = self.blocks.get_mut(&id) else {
                continue;
            };
            let mut chosen = Vec::new();
            for (&start, &len) in &block.free {
                let mut piece = start.next_multiple_of(GIVE_PIECE);
                while piece + GIVE_PIECE <= start + len {
                    if !block.draining_pieces.contains_key(&piece)
                        && !block.gone.contains(&piece)
                        && !block.idle.insert(piece)
                        && left > 0
                    {
                        chosen.push(piece);
                        left -= 1;
                    }
                    piece += GIVE_PIECE;
                }
            }
            runs.extend(runs_of(chosen, GIVE_RUN).into_iter().map(|(offset, len)| (id, offset, len)));
        }
        runs
    }

    fn leave(&mut self, id: u64, offset: u64, len: u64) -> (u64, Vec<(u64, u64, u64)>) {
        let Some(block) = self.blocks.get_mut(&id) else {
            return (0, Vec::new());
        };
        let still: Vec<u64> = block.idle.range(offset..offset + len).copied().collect();
        for piece in &still {
            block.idle.remove(piece);
            block.leaving.insert(*piece);
        }
        let base = block.backing.base;
        (block.backing.memory, runs_of(still, u64::MAX).into_iter().map(|(start, bytes)| (base + start, start, bytes)).collect())
    }

    fn left(&mut self, id: u64, start: u64, bytes: u64, done: bool) -> u64 {
        let Some(block) = self.blocks.get_mut(&id) else {
            return 0;
        };
        let mut given = 0;
        for piece in (start..start + bytes).step_by(GIVE_PIECE as usize) {
            if block.leaving.remove(&piece) && done {
                block.gone.insert(piece);
                cut_out(&mut block.zero, piece, GIVE_PIECE);
                given += GIVE_PIECE;
            }
        }
        self.given += given;
        given
    }

    fn claim(&mut self, id: u64, at: u64, size: u64) -> Vec<(u64, u64)> {
        let Some(block) = self.blocks.get_mut(&id) else {
            return Vec::new();
        };
        if block.idle.is_empty() && block.gone.is_empty() {
            return Vec::new();
        }
        let pieces = at / GIVE_PIECE * GIVE_PIECE..at + size;
        let idle: Vec<u64> = block.idle.range(pieces.clone()).copied().collect();
        for piece in idle {
            block.idle.remove(&piece);
        }
        let mine: Vec<u64> = block.gone.range(pieces).copied().collect();
        for piece in &mine {
            block.gone.remove(piece);
            block.waking.insert(*piece);
        }
        runs_of(mine, u64::MAX)
    }

    fn moving_over(&self, id: u64, at: u64, size: u64) -> bool {
        let pieces = at / GIVE_PIECE * GIVE_PIECE..at + size;
        self.blocks.get(&id).is_some_and(|b| b.waking.range(pieces.clone()).next().is_some() || b.leaving.range(pieces).next().is_some())
    }

    fn made(&mut self, id: u64, offset: u64, len: u64) {
        let Some(block) = self.blocks.get_mut(&id) else {
            return;
        };
        for piece in (offset..offset + len).step_by(GIVE_PIECE as usize) {
            if block.waking.remove(&piece) {
                self.given -= GIVE_PIECE;
            }
        }
    }

    fn unmade(&mut self, id: u64, offset: u64, len: u64) {
        let Some(block) = self.blocks.get_mut(&id) else {
            return;
        };
        for piece in (offset..offset + len).step_by(GIVE_PIECE as usize) {
            if block.waking.remove(&piece) {
                block.gone.insert(piece);
            }
        }
    }

    fn ahead(&self, block_size: u64) -> u64 {
        self.resident_free() + u64::from(self.growing) * block_size
    }

    fn grown(&mut self, took: Duration) {
        self.grow_cost = took.max((self.grow_cost * 3 + took) / 4);
    }

    fn pace(&mut self, most_spare: u64, quiet_below: u64) {
        let now = Instant::now();
        let Some((since, taken)) = self.pace else {
            self.pace = Some((now, self.taken));
            return;
        };
        let elapsed = now.duration_since(since);
        let bytes = self.taken - taken;
        let busy = self.wanted || self.growing != 0 || bytes >= quiet_below;
        if busy {
            self.quiet_for = Duration::ZERO;
        }
        if elapsed < TEND_EVERY {
            return;
        }
        let rate = bytes as f64 / elapsed.as_secs_f64();
        let lead = (rate * (self.grow_cost + TEND_EVERY).as_secs_f64()) as u64;
        self.spare = if lead > self.spare { lead } else { (self.spare + lead) / 2 }.min(most_spare);
        if self.spare >= quiet_below {
            self.quiet_for = Duration::ZERO;
        } else if !busy {
            self.quiet_for += elapsed;
        }
        self.pace = Some((now, self.taken));
    }

    fn take_whole(&mut self, backing: Backing, size: u64) -> u64 {
        let id = self.add(backing, size, true);
        if let Some(block) = self.blocks.get_mut(&id) {
            block.used = size;
        }
        self.used += size;
        self.taken += size;
        self.allocations += 1;
        id
    }

    fn put(&mut self, id: u64, offset: u64, size: u64) {
        let Some(block) = self.blocks.get_mut(&id) else {
            return;
        };
        block.used -= size;
        self.used -= size;
        self.allocations -= 1;
        block.skip_drain_until = None;
        if !block.skip_piece_until.is_empty() {
            let first = offset / GIVE_PIECE * GIVE_PIECE;
            let end = offset + size;
            let clear: Vec<u64> = block.skip_piece_until.range(first..end).map(|(&p, _)| p).collect();
            for p in clear {
                block.skip_piece_until.remove(&p);
            }
        }
        if block.whole {
            return;
        }
        let (mut start, mut len) = (offset, size);
        let draining = block.draining;
        if let Some((&before, &n)) = block.free.range(..offset).next_back()
            && before + n == offset
        {
            block.free.remove(&before);
            if !draining {
                self.ranges.remove(&(n, id, before));
            }
            start = before;
            len += n;
        }
        if let Some(n) = block.free.remove(&(offset + size)) {
            if !draining {
                self.ranges.remove(&(n, id, offset + size));
            }
            len += n;
        }
        block.free.insert(start, len);
        if !draining {
            self.ranges.insert((len, id, start));
        }
    }

    fn start_drain(&mut self, id: u64) {
        let Some(block) = self.blocks.get_mut(&id) else {
            return;
        };
        if block.whole || block.draining {
            return;
        }
        for (&offset, &len) in &block.free {
            self.ranges.remove(&(len, id, offset));
        }
        block.drain_start_used = block.used;
        block.draining = true;
    }

    fn undrain(&mut self, id: u64, cooldown: Option<Duration>) {
        let Some(block) = self.blocks.get_mut(&id) else {
            return;
        };
        if !block.draining {
            return;
        }
        block.draining = false;
        if let Some(d) = cooldown {
            block.skip_drain_until = Some(Instant::now() + d);
        }
        if !block.whole {
            for (&offset, &len) in &block.free {
                self.ranges.insert((len, id, offset));
            }
        }
    }

    fn piece_used(block: &Block, piece: u64) -> u64 {
        let end = (piece + GIVE_PIECE).min(block.size);
        let span = end.saturating_sub(piece);
        let mut free = 0u64;
        if let Some((&s, &l)) = block.free.range(..piece).next_back()
            && s + l > piece
        {
            free += (s + l).min(end) - piece;
        }
        for (&s, &l) in block.free.range(piece..end) {
            free += (s + l).min(end) - s;
        }
        span.saturating_sub(free)
    }

    #[cfg(test)]
    fn pick_drain(&mut self, max_move_bytes: u64) -> Vec<u64> {
        self.pick_drain_with_policy(max_move_bytes, CompactPolicy::tight())
    }

    fn pick_drain_with_policy(&mut self, max_move_bytes: u64, policy: CompactPolicy) -> Vec<u64> {
        let now = Instant::now();
        let resident_cap = self.capacity.saturating_sub(self.given);
        let resident_free = resident_cap.saturating_sub(self.used);
        if resident_free <= policy.min_free || resident_free * policy.free_ratio_denom <= resident_cap {
            noted(&COMPACT_DIAG[1], 1);
            return Vec::new();
        }
        let mut non_draining_free: u64 = self
            .blocks
            .values()
            .filter(|b| !b.whole && !b.draining)
            .map(|b| (b.size - b.used).saturating_sub(b.gone.len() as u64 * GIVE_PIECE))
            .sum();
        let mut candidates: Vec<(std::cmp::Reverse<u128>, std::cmp::Reverse<u64>, u64, u64, u64)> = self
            .blocks
            .iter()
            .filter(|(_, b)| {
                !b.whole
                    && !b.draining
                    && b.draining_pieces.is_empty()
                    && b.used > 0
                    && b.leaving.is_empty()
                    && b.waking.is_empty()
                    && b.used * 10 < b.size * policy.max_block_fill_tenths
                    && b.skip_drain_until.is_none_or(|until| now >= until)
                    && b.churn_backoff_until.is_none_or(|until| now >= until)
            })
            .filter_map(|(&id, b)| {
                let free = (b.size - b.used).saturating_sub(b.gone.len() as u64 * GIVE_PIECE);
                let min_free = if b.size >= 32 * GIVE_PIECE { 2 * GIVE_PIECE } else { GIVE_PIECE };
                if free < min_free {
                    return None;
                }
                let eff = (free as u128 * 10_000) / b.used.max(1) as u128;
                Some((std::cmp::Reverse(eff), std::cmp::Reverse(free), b.used, free, id))
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        candidates.sort_unstable();
        let mut picked = Vec::new();
        let mut picked_used = 0u64;
        for (_, _, used, free, id) in candidates {
            if picked_used > 0 && picked_used + used > max_move_bytes {
                continue;
            }
            let remaining_free = non_draining_free.saturating_sub(free);
            if remaining_free < picked_used + used + COMPACT_HEADROOM {
                continue;
            }
            non_draining_free = remaining_free;
            picked_used += used;
            picked.push(id);
            if picked_used >= max_move_bytes {
                break;
            }
        }
        for &id in &picked {
            self.start_drain(id);
        }
        picked
    }

    fn pick_drain_pieces_with_policy(&mut self, max_move_bytes: u64, policy: CompactPolicy) -> HashMap<u64, BTreeSet<u64>> {
        let now = Instant::now();
        let resident_cap = self.capacity.saturating_sub(self.given);
        let resident_free = resident_cap.saturating_sub(self.used);
        if resident_free <= policy.min_free || resident_free * policy.free_ratio_denom <= resident_cap {
            return HashMap::new();
        }
        let mut non_draining_free: u64 = self
            .blocks
            .values()
            .filter(|b| !b.whole && !b.draining)
            .map(|b| (b.size - b.used).saturating_sub(b.gone.len() as u64 * GIVE_PIECE))
            .sum();
        let mut candidates: Vec<(u64, u64, u64)> = Vec::new();
        let mut piece_free: Vec<u64> = Vec::new();
        for (&id, b) in &self.blocks {
            if b.whole
                || b.draining
                || !b.draining_pieces.is_empty()
                || b.used == 0
                || !b.leaving.is_empty()
                || !b.waking.is_empty()
            {
                continue;
            }
            let count = (b.size / GIVE_PIECE) as usize;
            if count == 0 {
                continue;
            }
            piece_free.clear();
            piece_free.resize(count, 0);
            for (&start, &len) in &b.free {
                let mut pos = start;
                let end = start + len;
                while pos < end {
                    let idx = (pos / GIVE_PIECE) as usize;
                    if idx >= count {
                        break;
                    }
                    let stop = ((idx as u64 + 1) * GIVE_PIECE).min(end);
                    piece_free[idx] += stop - pos;
                    pos = stop;
                }
            }
            for (idx, &free_bytes) in piece_free.iter().enumerate() {
                let piece_off = idx as u64 * GIVE_PIECE;
                if b.gone.contains(&piece_off)
                    || b.idle.contains(&piece_off)
                    || b.skip_piece_until.get(&piece_off).is_some_and(|&u| now < u)
                    || b.piece_churn_until.get(&piece_off).is_some_and(|&(u, _)| now < u)
                {
                    continue;
                }
                let used = GIVE_PIECE.saturating_sub(free_bytes);
                if used > 0 && used * 4 <= GIVE_PIECE {
                    candidates.push((used, id, piece_off));
                }
            }
        }
        if candidates.is_empty() {
            return HashMap::new();
        }
        candidates.sort_unstable();
        let mut picked: HashMap<u64, BTreeSet<u64>> = HashMap::new();
        let mut picked_used = 0u64;
        for (used, id, piece_off) in candidates {
            if picked_used > 0 && picked_used + used > max_move_bytes {
                continue;
            }
            let free = GIVE_PIECE - used;
            let remaining_free = non_draining_free.saturating_sub(free);
            if remaining_free < picked_used + used + COMPACT_HEADROOM {
                continue;
            }
            non_draining_free = remaining_free;
            picked_used += used;
            if let Some(b) = self.blocks.get_mut(&id) {
                b.draining_pieces.insert(piece_off, used);
            }
            picked.entry(id).or_default().insert(piece_off);
            if picked_used >= max_move_bytes {
                break;
            }
        }
        picked
    }

    #[cfg(test)]
    fn pick_drain_target(&mut self, max_block_move_bytes: u64, max_piece_move_bytes: u64) -> Option<DrainTarget> {
        self.pick_drain_target_with_policy(max_block_move_bytes, max_piece_move_bytes, CompactPolicy::tight())
    }

    fn pick_drain_target_with_policy(
        &mut self,
        max_block_move_bytes: u64,
        max_piece_move_bytes: u64,
        policy: CompactPolicy,
    ) -> Option<DrainTarget> {
        let resident_cap = self.capacity.saturating_sub(self.given);
        let resident_free = resident_cap.saturating_sub(self.used);
        if resident_free <= policy.min_free || resident_free * policy.free_ratio_denom <= resident_cap {
            noted(&COMPACT_DIAG[1], 1);
            return None;
        }
        let blocks = self.pick_drain_with_policy(max_block_move_bytes, policy);
        if !blocks.is_empty() {
            return Some(DrainTarget::Blocks(blocks.into_iter().collect()));
        }
        let pieces = self.pick_drain_pieces_with_policy(max_piece_move_bytes, policy);
        if !pieces.is_empty() {
            return Some(DrainTarget::Pieces(pieces));
        }
        noted(&COMPACT_DIAG[2], 1);
        None
    }

    fn finish_drain_target(&mut self, target: &DrainTarget, had_aborts: bool, had_invalid_aborts: bool) -> bool {
        let now = Instant::now();
        let mut ring = false;
        match target {
            DrainTarget::Blocks(blocks) => {
                for &id in blocks {
                    let Some(b) = self.blocks.get_mut(&id) else {
                        continue;
                    };
                    if b.used == 0 {
                        b.invalid_streak = 0;
                        b.churn_backoff_until = None;
                        ring = true;
                    } else {
                        let left = b.used;
                        let progressed = left < b.drain_start_used;
                        noted(&COMPACT_DIAG[5], 1);
                        noted(&COMPACT_DIAG[6], left);
                        if had_invalid_aborts {
                            b.invalid_streak = b.invalid_streak.saturating_add(1).min(5);
                            b.churn_backoff_until = Some(now + compact_invalid_backoff(b.invalid_streak));
                            self.undrain(id, None);
                        } else {
                            b.invalid_streak = 0;
                            b.churn_backoff_until = None;
                            let cooldown = if progressed || had_aborts {
                                COMPACT_RETRY_COOLDOWN
                            } else {
                                COMPACT_PINNED_COOLDOWN
                            };
                            self.undrain(id, Some(cooldown));
                        }
                    }
                }
            }
            DrainTarget::Pieces(pieces_map) => {
                for (&id, pieces) in pieces_map {
                    let Some(block) = self.blocks.get_mut(&id) else {
                        continue;
                    };
                    for &off in pieces {
                        let start_used = block.draining_pieces.remove(&off).unwrap_or(GIVE_PIECE);
                        let now_used = Kind::piece_used(block, off);
                        if now_used == 0 {
                            block.piece_churn_until.remove(&off);
                            if !block.gone.contains(&off) {
                                block.idle.insert(off);
                            }
                            ring = true;
                        } else if had_invalid_aborts {
                            let prev = block.piece_churn_until.get(&off).map_or(0, |&(_, s)| s);
                            let streak = prev.saturating_add(1).min(5);
                            block
                                .piece_churn_until
                                .insert(off, (now + compact_invalid_backoff(streak), streak));
                        } else {
                            block.piece_churn_until.remove(&off);
                            let progressed = now_used < start_used;
                            let cooldown = if progressed || had_aborts {
                                COMPACT_RETRY_COOLDOWN
                            } else {
                                COMPACT_PINNED_COOLDOWN
                            };
                            block.skip_piece_until.insert(off, now + cooldown);
                        }
                    }
                    if block.used == 0 {
                        ring = true;
                    }
                }
            }
        }
        ring
    }

    fn surplus(&mut self, keep_spare: u64, pressure_high: bool) -> Vec<Backing> {
        let mut gone = Vec::new();
        let mut empty: Vec<_> = self
            .blocks
            .iter()
            .filter(|(_, b)| b.used == 0 && b.leaving.is_empty() && b.draining_pieces.is_empty())
            .map(|(&id, b)| (id, b.size, b.size - b.gone.len() as u64 * GIVE_PIECE, b.whole))
            .collect();
        empty.sort_unstable_by_key(|&(id, _, resident, whole)| (!whole, resident, std::cmp::Reverse(id)));
        for (id, size, resident, whole) in empty {
            if !whole && !pressure_high && resident != 0 && self.resident_free() < keep_spare + resident {
                self.undrain(id, None);
                continue;
            }
            if let Some(block) = self.blocks.remove(&id) {
                if !whole && !block.draining {
                    self.ranges.remove(&(size, id, 0));
                }
                if block.draining {
                    noted(&COMPACT[2], 1);
                    noted(&COMPACT[3], size);
                }
                self.capacity -= size;
                note_freed(block.backing.address as u64, block.size);
                self.given -= block.gone.len() as u64 * GIVE_PIECE;
                gone.push(block.backing);
            }
        }
        gone
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageUse {
    Target,
    Depth,
    Storage,
    Sampled,
}

impl ImageUse {
    pub const ALL: [ImageUse; 4] = [ImageUse::Target, ImageUse::Depth, ImageUse::Storage, ImageUse::Sampled];

    pub fn of(usage: u32) -> Self {
        use super::ffi::{
            VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT,
            VK_IMAGE_USAGE_STORAGE_BIT,
        };
        if usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT != 0 {
            Self::Target
        } else if usage & VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT != 0 {
            Self::Depth
        } else if usage & VK_IMAGE_USAGE_STORAGE_BIT != 0 {
            Self::Storage
        } else {
            Self::Sampled
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    fn name(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Depth => "depth",
            Self::Storage => "storage",
            Self::Sampled => "sampled",
        }
    }
}

const SIZE_CLASSES: [(&str, u64); 6] = [
    ("under_64k", 64 << 10),
    ("under_1m", 1 << 20),
    ("under_4m", 4 << 20),
    ("under_16m", 16 << 20),
    ("under_64m", 64 << 20),
    ("from_64m", u64::MAX),
];

/// Image allocations in card blocks as `[count, bytes]` by what the image is for and its size class.
struct InUse([AtomicU64; ImageUse::ALL.len() * SIZE_CLASSES.len() * 2]);

static IN_USE: InUse = InUse([const { AtomicU64::new(0) }; ImageUse::ALL.len() * SIZE_CLASSES.len() * 2]);

impl InUse {
    fn cell(what: ImageUse, class: usize) -> usize {
        (what.index() * SIZE_CLASSES.len() + class) * 2
    }

    fn class(size: u64) -> usize {
        SIZE_CLASSES.partition_point(|&(_, below)| size >= below)
    }

    fn add(&self, what: ImageUse, size: u64) {
        let cell = Self::cell(what, Self::class(size));
        self.0[cell].fetch_add(1, Ordering::Relaxed);
        self.0[cell + 1].fetch_add(size, Ordering::Relaxed);
    }

    fn sub(&self, what: ImageUse, size: u64) {
        let cell = Self::cell(what, Self::class(size));
        self.0[cell].fetch_sub(1, Ordering::Relaxed);
        self.0[cell + 1].fetch_sub(size, Ordering::Relaxed);
    }

    fn get(&self, what: ImageUse, class: usize) -> (u64, u64) {
        let cell = Self::cell(what, class);
        (self.0[cell].load(Ordering::Relaxed), self.0[cell + 1].load(Ordering::Relaxed))
    }
}

pub(crate) fn tell_images(when: &str) {
    for what in ImageUse::ALL {
        let classes: Vec<_> = (0..SIZE_CLASSES.len()).map(|class| IN_USE.get(what, class)).collect();
        let by_size = SIZE_CLASSES
            .iter()
            .zip(&classes)
            .map(|(&(name, _), &(n, bytes))| format!("{name}_n={n} {name}_mb={}", bytes >> 20))
            .collect::<Vec<_>>()
            .join(" ");
        tracing::info!(
            when,
            image_use = what.name(),
            images = classes.iter().map(|c| c.0).sum::<u64>(),
            mb = classes.iter().map(|c| c.1).sum::<u64>() >> 20,
            by_size,
            "card memory: image allocations in card blocks, by what the title asked the image for"
        );
    }
}

#[derive(Default)]
struct Spilled {
    total: AtomicU64,
    bytes: [AtomicU64; 4],
    images: [AtomicU64; 4],
    largest: [AtomicU64; 4],
}

impl Spilled {
    fn note(&self, bytes: u64, what: ImageUse) -> (u64, u64) {
        let i = what.index();
        self.bytes[i].fetch_add(bytes, Ordering::Relaxed);
        self.images[i].fetch_add(1, Ordering::Relaxed);
        self.largest[i].fetch_max(bytes, Ordering::Relaxed);
        let before = self.total.fetch_add(bytes, Ordering::Relaxed);
        (before, before + bytes)
    }

    fn line(&self) -> String {
        ImageUse::ALL
            .iter()
            .map(|&what| {
                let i = what.index();
                let name = what.name();
                format!(
                    "{name}_mb={} {name}_images={} {name}_largest_mb={}",
                    self.bytes[i].load(Ordering::Relaxed) >> 20,
                    self.images[i].load(Ordering::Relaxed),
                    self.largest[i].load(Ordering::Relaxed) >> 20
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Clone, Copy)]
enum Growth {
    Existing,
    Budgeted,
    Required,
}

struct Heap {
    ctx: &'static VkContext,
    title: Option<u32>,
    pages: u32,
    space: u32,
    kinds: Vec<Mutex<Kind>>,
    card_room: Vec<AtomicBool>,
    card_growth: Mutex<()>,
    bell: (Mutex<bool>, Condvar),
    woke: Condvar,
    grown_on_caller: AtomicU64,
    spilled: Spilled,
}

static HEAP: OnceLock<Heap> = OnceLock::new();

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn heap(ctx: &'static VkContext) -> &'static Heap {
    HEAP.get_or_init(|| {
        let count = ctx.memory_properties.memoryTypeCount as usize;
        let card_block = ctx.host().pool.card_block;
        let heap = Heap {
            ctx,
            title: crate::um::identity_type(),
            pages: count as u32,
            space: count as u32 + 1,
            kinds: (0..count + 2).map(|_| Mutex::new(Kind::default())).collect(),
            card_growth: Mutex::new(()),
            card_room: (0..count as u32 + 2)
                .map(|k| AtomicBool::new(k as usize >= count || !device_local(ctx, k) || ctx.device_local_fits(k, card_block)))
                .collect(),
            bell: (Mutex::new(false), Condvar::new()),
            woke: Condvar::new(),
            grown_on_caller: AtomicU64::new(0),
            spilled: Spilled::default(),
        };
        if let Err(why) = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "image memory", 0, || {
            crate::topology::pin_background_worker();
            tend();
        }) {
            tracing::warn!(%why, "no image memory thread; image blocks grow on the threads that need them");
        }
        heap
    })
}

fn device_local(ctx: &VkContext, kind: u32) -> bool {
    (kind as usize) < ctx.memory_properties.memoryTypeCount as usize
        && ctx.memory_properties.memoryTypes[kind as usize].propertyFlags
            & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT
            != 0
}

pub fn granted(size: u64) -> u64 {
    size.max(1).next_multiple_of(GRANULE)
}

pub fn allocate(ctx: &'static VkContext, reqs: &VkMemoryRequirements, what: ImageUse) -> Result<Allocation, VkError> {
    let heap = heap(ctx);
    let size = granted(reqs.size);
    let align = reqs.alignment.max(GRANULE).next_power_of_two();
    if let Some(kind) = heap.title {
        if reqs.memoryTypeBits & (1 << kind) == 0 {
            return Err(VkError::Unsupported(format!(
                "image memory types {:#x} exclude title memory (type {kind})",
                reqs.memoryTypeBits
            )));
        }
        return heap
            .take(kind, size, align, Growth::Required)
            .ok_or(VkError::Vulkan("image block in title memory", VK_ERROR_OUT_OF_DEVICE_MEMORY));
    }
    let card = ctx.find_memory_type(reqs.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0);
    let spill = ctx.host().pool.spill_types.select(reqs.memoryTypeBits);
    let first = if card.is_some_and(|k| heap.room(k)) { Growth::Required } else { Growth::Existing };
    let tries = [(card, first), (spill, Growth::Required), (card, Growth::Required)];
    for (kind, grow) in tries {
        let Some(kind) = kind else {
            continue;
        };
        if let Some(allocation) = heap.take(kind, size, align, grow).map(|allocation| heap.counted(allocation, what)) {
            if Some(kind) == spill && spill != card {
                heap.note_spill(size, what);
            }
            return Ok(allocation);
        }
    }
    Err(VkError::Vulkan("vkAllocateMemory(image block)", VK_ERROR_OUT_OF_DEVICE_MEMORY))
}

/// A card memory type the CPU cannot map (no HOST_VISIBLE, not protected) among `bits`: RADV makes its buffers
/// with no CPU access, and on GFX12 asks the kernel for compressible pages there (PTE.D), so the card compresses
/// the colour and depth written into images placed in it. Title memory never has that: its pages are mapped by the CPU.
pub fn card_only_type(ctx: &VkContext, bits: u32) -> Option<u32> {
    let count = (ctx.memory_properties.memoryTypeCount as usize).min(32);
    card_only_among(ctx.memory_properties.memoryTypes[..count].iter().map(|t| t.propertyFlags), bits)
}

/// The first memory type of `flags` (one entry a type) allowed by `bits` that is card-only.
fn card_only_among(flags: impl Iterator<Item = u32>, bits: u32) -> Option<u32> {
    flags.zip(0u32..32).find_map(|(flags, k)| {
        (bits & (1 << k) != 0
            && flags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT != 0
            && flags & (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_PROTECTED_BIT) == 0)
            .then_some(k)
    })
}

/// Whether memory of `kind` is a card-only type (see [`card_only_type`]) and not title memory.
pub fn is_card_only(ctx: &'static VkContext, kind: u32) -> bool {
    let heap = heap(ctx);
    Some(kind) != heap.title && kind != heap.pages && kind != heap.space && card_only_type(ctx, 1 << kind.min(31)) == Some(kind)
}

/// An image block in card-only memory (`dev.targets_on_card`), or None when there is no such type for the image
/// or the card has no room: the caller then takes title memory as before. Never spills to RAM.
pub fn allocate_card_only(ctx: &'static VkContext, reqs: &VkMemoryRequirements, what: ImageUse) -> Option<Allocation> {
    let kind = card_only_type(ctx, reqs.memoryTypeBits)?;
    let heap = heap(ctx);
    let align = reqs.alignment.max(GRANULE).next_power_of_two();
    heap.take(kind, granted(reqs.size), align, Growth::Budgeted)
        .map(|allocation| heap.counted(allocation, what))
}

pub fn sparse(ctx: &'static VkContext) -> bool {
    static BY_LEVEL: OnceLock<bool> = OnceLock::new();
    heap(ctx).title.is_some()
        && *BY_LEVEL.get_or_init(|| {
            ctx.host().images_by_level()
        })
}

pub fn reserve(ctx: &'static VkContext, size: u64, align: u64) -> Option<Allocation> {
    let heap = heap(ctx);
    heap.title?;
    heap.take(heap.space, size.next_multiple_of(PAGE), align.max(PAGE).next_power_of_two(), Growth::Required)
}

fn coalesce_runs(mut runs: Vec<Allocation>) -> Vec<Allocation> {
    if runs.len() <= 1 {
        return runs;
    }
    runs.sort_unstable_by_key(|r| (r.memory_type, r.block, r.memory, r.offset));
    let mut out: Vec<Allocation> = Vec::with_capacity(runs.len());
    for run in runs {
        if let Some(prev) = out.last_mut()
            && prev.can_merge_with(&run)
        {
            prev.merge_adjacent(run);
        } else {
            out.push(run);
        }
    }
    out
}

const ZERO_QUEUE_CAP: u64 = 128 << 20;

struct ZeroQueue {
    runs: std::collections::VecDeque<Allocation>,
    pending_bytes: u64,
}

fn zero_worker() -> Option<&'static (Mutex<ZeroQueue>, Condvar)> {
    static WORKER: OnceLock<Option<&'static (Mutex<ZeroQueue>, Condvar)>> = OnceLock::new();
    *WORKER.get_or_init(|| {
        let pair: &'static (Mutex<ZeroQueue>, Condvar) = Box::leak(Box::new((
            Mutex::new(ZeroQueue {
                runs: std::collections::VecDeque::new(),
                pending_bytes: 0,
            }),
            Condvar::new(),
        )));
        let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "image zero", 0, move || {
            crate::topology::pin_background_worker();
            loop {
            let run = {
                let mut q = locked(&pair.0);
                while q.runs.is_empty() {
                    q = pair.1.wait(q).unwrap_or_else(|e| e.into_inner());
                }
                q.runs.pop_front().unwrap()
            };
            let size = run.size;
            let mut run = run;
            if run.window != 0 && !run.is_zeroed() {
                unsafe { std::ptr::write_bytes(run.window as *mut u8, 0, size as usize) };
                super::image::note_drop_zeroed(size);
                run.zeroed();
            }
            drop(run);
            let mut q = locked(&pair.0);
            q.pending_bytes = q.pending_bytes.saturating_sub(size);
            }
        })
            .is_ok();
        spawned.then_some(pair)
    })
}

pub(crate) fn retire_zero(runs: Vec<Allocation>) {
    if runs.is_empty() {
        return;
    }
    let mut to_queue = Vec::new();
    for run in runs {
        if run.window != 0 && !run.is_zeroed() {
            to_queue.push(run);
        }
    }
    if to_queue.is_empty() {
        return;
    }
    let Some((lock, bell)) = zero_worker() else {
        return;
    };
    let mut overflow = Vec::new();
    let mut queued_any = false;
    {
        let mut q = locked(lock);
        for run in to_queue {
            if q.pending_bytes + run.size <= ZERO_QUEUE_CAP {
                q.pending_bytes += run.size;
                q.runs.push_back(run);
                queued_any = true;
            } else {
                overflow.push(run);
            }
        }
    }
    if queued_any {
        bell.notify_one();
    }
    drop(overflow);
}

pub fn pages(ctx: &'static VkContext, bytes: u64) -> Option<Vec<Allocation>> {
    let heap = heap(ctx);
    heap.title?;
    let bytes = bytes.next_multiple_of(PAGE);
    if let Some(whole) = heap.take_packed(heap.pages, bytes, PAGE, false, true) {
        return Some(vec![whole]);
    }
    let mut runs = Vec::new();
    let mut left = bytes;
    while left > 0 {
        let min_chunk = left.min(PIECE);
        let Some(run) = heap.take_packed_chunk(heap.pages, left, min_chunk, PAGE, false, true) else {
            break;
        };
        left -= run.size;
        runs.push(run);
    }
    if left > 0
        && let Some(whole) = heap.take_packed(heap.pages, left, PAGE, true, true)
    {
        runs.push(whole);
        return Some(coalesce_runs(runs));
    }
    while left > 0 {
        let min_chunk = left.min(PIECE);
        let Some(run) = heap.take_packed_chunk(heap.pages, left, min_chunk, PAGE, true, true) else {
            break;
        };
        left -= run.size;
        runs.push(run);
    }
    if left > 0 {
        runs.push(heap.take(heap.pages, left, PAGE, Growth::Required)?);
    }
    Some(coalesce_runs(runs))
}

pub fn pages_into_existing(ctx: &'static VkContext, bytes: u64) -> Option<Vec<Allocation>> {
    let heap = heap(ctx);
    heap.title?;
    let bytes = bytes.next_multiple_of(PAGE);
    if let Some(whole) = heap.take_packed(heap.pages, bytes, PAGE, false, false) {
        return Some(vec![whole]);
    }
    let mut runs = Vec::new();
    let mut left = bytes;
    while left > 0 {
        let run = heap.take_packed_chunk(heap.pages, left, PAGE, PAGE, false, false)?;
        left -= run.size;
        runs.push(run);
    }
    Some(coalesce_runs(runs))
}

pub fn pick_drain_target(max_block_move_bytes: u64, max_piece_move_bytes: u64) -> Option<DrainTarget> {
    let heap = HEAP.get()?;
    let policy = CompactPolicy::from_budget(crate::d3d12x::accounts::cached_budget_sample());
    let target = locked(&heap.kinds[heap.pages as usize])
        .pick_drain_target_with_policy(max_block_move_bytes, max_piece_move_bytes, policy);
    if target.is_some() {
        noted(&COMPACT[0], 1);
    }
    target
}

pub fn finish_drain_target(target: &DrainTarget, had_aborts: bool, had_invalid_aborts: bool) {
    let Some(heap) = HEAP.get() else {
        return;
    };
    let ring = locked(&heap.kinds[heap.pages as usize]).finish_drain_target(
        target,
        had_aborts,
        had_invalid_aborts,
    );
    if ring {
        heap.ring();
    }
}

pub fn grown_inline() -> u64 {
    HEAP.get()
        .map_or(0, |heap| heap.grown_on_caller.load(Ordering::Relaxed))
}

pub fn images_used() -> u64 {
    images_used_and_resident().0
}

pub fn images_used_and_resident() -> (u64, u64) {
    let Some(heap) = HEAP.get() else {
        return (0, 0);
    };
    let mut used = 0u64;
    let mut resident = 0u64;
    for (kind, lock) in heap.kinds.iter().enumerate() {
        if kind as u32 == heap.space {
            continue;
        }
        let k = locked(lock);
        used += k.used;
        resident += k.capacity.saturating_sub(k.given);
    }
    (used, resident)
}

pub fn card_pressure_high() -> bool {
    let Some(heap) = HEAP.get() else {
        return false;
    };
    heap.card_room.iter().any(|r| !r.load(Ordering::Acquire))
}

pub fn usage_peek() -> Usage {
    let Some(heap) = HEAP.get() else {
        return Usage::default();
    };
    let mut usage = Usage::default();
    for (kind, lock) in heap.kinds.iter().enumerate() {
        let k = locked(lock);
        let (bytes, used) = if kind as u32 == heap.space {
            usage.space_bytes += k.capacity;
            usage.space_used += k.used;
            continue;
        } else if kind as u32 == heap.pages {
            (&mut usage.pages_bytes, &mut usage.pages_used)
        } else if heap.title == Some(kind as u32) {
            (&mut usage.title_bytes, &mut usage.title_used)
        } else if device_local(heap.ctx, kind as u32) {
            (&mut usage.card_bytes, &mut usage.card_used)
        } else {
            (&mut usage.host_bytes, &mut usage.host_used)
        };
        *bytes += k.capacity;
        *used += k.used;
        usage.blocks += k.blocks.len() as u64;
        usage.allocations += k.allocations;
    }
    usage
}

#[derive(Debug, Default, PartialEq)]
struct Occupancy {
    empty: u64,
    under_25: u64,
    from_25: u64,
    from_50: u64,
    from_75: u64,
    low_bytes: u64,
    low_free: u64,
    low_largest: u64,
    under_half_used: u64,
    blocks_small: u64,
    blocks_small_bytes: u64,
    free_under_512k: u64,
    free_512k_to_2m: u64,
    free_2m_up: u64,
    free_under_1m: u64,
    free_1m_to_8m: u64,
    free_8m_up: u64,
}

#[derive(Debug, Default, PartialEq)]
struct PieceOccupancy {
    total: u64,
    empty: u64,
    under_25: u64,
    from_25: u64,
    from_50: u64,
    from_75: u64,
    under_25_used: u64,
    under_25_free: u64,
}

fn occupancy<B, R>(blocks: B, block_size: u64) -> Occupancy
where
    B: IntoIterator<Item = (u64, u64, R)>,
    R: IntoIterator<Item = u64>,
{
    let mut o = Occupancy::default();
    for (size, used, ranges) in blocks {
        if size < block_size {
            o.blocks_small += 1;
            o.blocks_small_bytes += size;
        }
        let low = used != 0 && used * 4 < size;
        if used == 0 {
            o.empty += 1;
        } else if low {
            o.under_25 += 1;
            o.low_bytes += size;
            o.low_free += size - used;
            o.under_half_used += used;
        } else if used * 2 < size {
            o.from_25 += 1;
            o.under_half_used += used;
        } else if used * 4 < size * 3 {
            o.from_50 += 1;
        } else {
            o.from_75 += 1;
        }
        for len in ranges {
            if low {
                o.low_largest = o.low_largest.max(len);
            }
            if len < PIECE {
                o.free_under_512k += len;
            } else if len < GIVE_PIECE {
                o.free_512k_to_2m += len;
            } else {
                o.free_2m_up += len;
            }
            if len < 1 << 20 {
                o.free_under_1m += len;
            } else if len < 8 << 20 {
                o.free_1m_to_8m += len;
            } else {
                o.free_8m_up += len;
            }
        }
    }
    o
}

fn piece_occupancy<'a>(blocks: impl IntoIterator<Item = (u64, &'a BTreeMap<u64, u64>)>) -> PieceOccupancy {
    let mut p = PieceOccupancy::default();
    let mut piece_free: Vec<u64> = Vec::new();
    for (size, free) in blocks {
        let count = (size / GIVE_PIECE) as usize;
        if count == 0 {
            continue;
        }
        piece_free.clear();
        piece_free.resize(count, 0);
        for (&start, &len) in free {
            let mut pos = start;
            let end = start + len;
            while pos < end {
                let idx = (pos / GIVE_PIECE) as usize;
                if idx >= count {
                    break;
                }
                let stop = ((idx as u64 + 1) * GIVE_PIECE).min(end);
                piece_free[idx] += stop - pos;
                pos = stop;
            }
        }
        p.total += count as u64;
        for &free_bytes in &piece_free {
            let used = GIVE_PIECE.saturating_sub(free_bytes);
            if used == 0 {
                p.empty += 1;
            } else if used * 4 < GIVE_PIECE {
                p.under_25 += 1;
                p.under_25_used += used;
                p.under_25_free += free_bytes;
            } else if used * 2 < GIVE_PIECE {
                p.from_25 += 1;
            } else if used * 4 < GIVE_PIECE * 3 {
                p.from_50 += 1;
            } else {
                p.from_75 += 1;
            }
        }
    }
    p
}

pub fn tell(when: &str) {
    if !pengvin_probe::ON && when != crate::AT_DEVICE_LOSS {
        return;
    }
    let Some(heap) = HEAP.get() else {
        return;
    };
    for (kind, lock) in heap.kinds.iter().enumerate() {
        let k = locked(lock);
        if k.capacity == 0 && k.growing == 0 {
            continue;
        }
        let place = if kind as u32 == heap.space {
            "addresses of images held by pages"
        } else if kind as u32 == heap.pages {
            "pages"
        } else if heap.title == Some(kind as u32) {
            "title memory"
        } else if device_local(heap.ctx, kind as u32) {
            "card"
        } else {
            "ram"
        };
        let empty = k.blocks.values().filter(|b| b.used == 0).count();
        let (under_half, free_under_half) = k
            .blocks
            .values()
            .filter(|b| b.used * 2 < b.size)
            .fold((0u64, 0u64), |(n, free), b| (n + 1, free + b.size - b.used));
        let pool = heap.ctx.host().pool;
        let block_size = heap.block_size_for(kind as u32);
        let o = occupancy(k.blocks.values().map(|b| (b.size, b.used, b.free.values().copied())), block_size);
        let p = if kind as u32 == heap.pages {
            piece_occupancy(k.blocks.values().map(|b| (b.size, &b.free)))
        } else {
            PieceOccupancy::default()
        };
        let now = Instant::now();
        let blocks_draining = k.blocks.values().filter(|b| b.draining).count();
        let (blocks_cooldown, blocks_cooldown_free) = k
            .blocks
            .values()
            .filter(|b| {
                b.skip_drain_until.is_some_and(|u| now < u)
                    || b.churn_backoff_until.is_some_and(|u| now < u)
            })
            .fold((0u64, 0u64), |(n, free), b| {
                (n + 1, free + (b.size - b.used).saturating_sub(b.gone.len() as u64 * GIVE_PIECE))
            });
        let is_pages = kind as u32 == heap.pages;
        let cd = |i: usize| if is_pages { COMPACT_DIAG[i].load(Ordering::Relaxed) } else { 0 };
        tracing::info!(
            when,
            kind,
            place,
            blocks = k.blocks.len(),
            blocks_small = o.blocks_small,
            blocks_small_mb = o.blocks_small_bytes >> 20,
            capacity_mb = k.capacity >> 20,
            used_mb = k.used >> 20,
            free_mb = (k.capacity - k.used) >> 20,
            resident_free_mb = k.resident_free() >> 20,
            reserve_mb = k.reserve(&pool, heap.spare_limit(kind as u32)) >> 20,
            paced_spare_mb = k.spare >> 20,
            empty_blocks = empty,
            blocks_draining,
            blocks_cooldown,
            blocks_cooldown_free_mb = blocks_cooldown_free >> 20,
            blocks_under_half_used = under_half,
            blocks_under_half_used_mb = o.under_half_used >> 20,
            free_in_blocks_under_half_used_mb = free_under_half >> 20,
            largest_free_mb = k.ranges.last().map_or(0, |&(len, _, _)| len) >> 20,
            allocations = k.allocations,
            growing = k.growing,
            blocks_used_0 = o.empty,
            blocks_used_under_25 = o.under_25,
            blocks_used_25_to_50 = o.from_25,
            blocks_used_50_to_75 = o.from_50,
            blocks_used_75_up = o.from_75,
            blocks_under_25_held_mb = o.low_bytes >> 20,
            blocks_under_25_free_mb = o.low_free >> 20,
            blocks_under_25_largest_free_mb = o.low_largest >> 20,
            free_in_ranges_under_512k_mb = o.free_under_512k >> 20,
            free_in_ranges_512k_to_2m_mb = o.free_512k_to_2m >> 20,
            free_in_ranges_2m_up_mb = o.free_2m_up >> 20,
            free_in_ranges_under_1mb_mb = o.free_under_1m >> 20,
            free_in_ranges_1_to_8mb_mb = o.free_1m_to_8m >> 20,
            free_in_ranges_8mb_up_mb = o.free_8m_up >> 20,
            pieces_total = p.total,
            pieces_used_0 = p.empty,
            pieces_used_under_25 = p.under_25,
            pieces_used_25_to_50 = p.from_25,
            pieces_used_50_to_75 = p.from_50,
            pieces_used_75_up = p.from_75,
            pieces_under_25_used_mb = p.under_25_used >> 20,
            pieces_under_25_free_mb = p.under_25_free >> 20,
            free_given_back_mb = k.given >> 20,
            pieces_given_back = GIVES[0].load(Ordering::Relaxed),
            pieces_made_again = GIVES[1].load(Ordering::Relaxed),
            give_runs_refused = GIVES[2].load(Ordering::Relaxed),
            takes_failed_for_a_piece_not_made = GIVES[3].load(Ordering::Relaxed),
            make_again_us_max = if is_pages { GIVES[4].swap(0, Ordering::Relaxed) } else { 0 },
            make_again_pieces_at_max = if is_pages { GIVES[5].swap(0, Ordering::Relaxed) } else { 0 },
            make_again_lock_us_at_max = if is_pages { GIVES[6].swap(0, Ordering::Relaxed) } else { 0 },
            make_again_room_us_at_max = if is_pages { GIVES[7].swap(0, Ordering::Relaxed) } else { 0 },
            make_again_driver_us_at_max = if is_pages { GIVES[8].swap(0, Ordering::Relaxed) } else { 0 },
            give_run_held_us_max = if is_pages { GIVES[9].swap(0, Ordering::Relaxed) } else { 0 },
            give_run_us_max = if is_pages { GIVES[10].swap(0, Ordering::Relaxed) } else { 0 },
            compact_waves = if is_pages { COMPACT[0].load(Ordering::Relaxed) } else { 0 },
            compact_moved_mb = if is_pages { COMPACT[1].load(Ordering::Relaxed) >> 20 } else { 0 },
            compact_blocks_freed = if is_pages { COMPACT[2].load(Ordering::Relaxed) } else { 0 },
            compact_bytes_freed_mb = if is_pages { COMPACT[3].load(Ordering::Relaxed) >> 20 } else { 0 },
            compact_aborts = if is_pages { COMPACT[4].load(Ordering::Relaxed) } else { 0 },
            compact_in_flight = cd(14),
            compact_skip_in_flight = cd(0),
            compact_skip_threshold = cd(1),
            compact_skip_no_candidates = cd(2),
            compact_skip_headroom = cd(3),
            compact_skip_no_prepared = cd(4),
            compact_undrained_blocks = cd(5),
            compact_undrained_used_mb = cd(6) >> 20,
            compact_abort_not_submitted = cd(7),
            compact_abort_unmap = cd(8),
            compact_abort_invalid = cd(9),
            compact_abort_commit = cd(10),
            compact_unmovable_images = cd(11),
            compact_unmovable_mb = cd(12) >> 20,
            compact_prep_fail = cd(13),
            "image memory: one memory type's blocks; only a wholly empty block beyond the reserve is given back"
        );
    }
}

fn tend() {
    let heap = loop {
        if let Some(heap) = HEAP.get() {
            break heap;
        }
        std::thread::yield_now();
    };
    loop {
        {
            let (lock, bell) = &heap.bell;
            let rung = locked(lock);
            let (mut rung, _) = bell
                .wait_timeout_while(rung, TEND_EVERY, |rung| !*rung)
                .unwrap_or_else(|e| e.into_inner());
            *rung = false;
        }
        heap.tend();
    }
}

impl Heap {
    fn ring(&self) {
        *locked(&self.bell.0) = true;
        self.bell.1.notify_one();
    }

    fn note_spill(&self, bytes: u64, what: ImageUse) {
        let (before, total) = self.spilled.note(bytes, what);
        if (total >> 28) != (before >> 28) {
            tracing::info!(
                spilled_mb = total >> 20,
                "images placed in system memory, the card's memory budget is taken: {}",
                self.spilled.line()
            );
        }
    }

    fn ours(&self, kind: u32) -> bool {
        self.title == Some(kind) || kind >= self.pages
    }

    fn spare_limit(&self, kind: u32) -> u64 {
        let pool = self.ctx.host().pool;
        let unified = kind == self.pages || self.title == Some(kind);
        if (unified && crate::d3d12x::accounts::cached_budget_sample().vram_low())
            || (crate::um::tight() && (unified || device_local(self.ctx, kind)))
        {
            pool.most_spare.min(pool.block)
        } else {
            pool.most_spare
        }
    }

    fn room(&self, kind: u32) -> bool {
        self.ours(kind) || self.card_room[kind as usize].load(Ordering::Acquire)
    }

    fn block_size_for(&self, kind: u32) -> u64 {
        let pool = &self.ctx.host().pool;
        if self.ours(kind) {
            pool.block
        } else {
            pool.block_size(false, device_local(self.ctx, kind))
        }
    }

    fn vram_pressure_high(&self, kind: u32) -> bool {
        if !self.ctx.host().pool.drop_spares_under_pressure
            || self.ours(kind)
            || !device_local(self.ctx, kind)
        {
            return false;
        }
        let heap = self.ctx.memory_properties.memoryTypes[kind as usize].heapIndex;
        let Some((budget, usage)) = self.ctx.heap_budget(heap) else {
            return false;
        };
        budget > 0 && usage.saturating_add(self.ctx.heap_headroom(heap)) >= budget
    }

    fn granule(&self, kind: u32) -> u64 {
        if self.title == Some(kind) || kind == self.space {
            crate::um::CELL as u64
        } else if kind == self.pages {
            GIVE_PIECE
        } else {
            self.ctx.host().pool.step
        }
    }

    fn make_block(&self, kind: u32, size: u64) -> Option<Backing> {
        if kind == self.space {
            let address = crate::um::reserve(size as usize)?;
            return Some(Backing { memory: VK_NULL_HANDLE, base: 0, address, window: 0 });
        }
        if kind == self.pages {
            let (pool, window) = crate::um::image_pool(size)?;
            return Some(Backing { memory: u64::from(pool), base: 0, address: 0, window });
        }
        if self.title == Some(kind) {
            let address = crate::um::own_leaving_reserve(size as usize)?;
            return match crate::um::identity_memory_at(address as u64, size) {
                Some((memory, base, _)) => Some(Backing { memory, base, address, window: 0 }),
                None => {
                    tracing::warn!(at = format_args!("{address:#x}"), mb = size >> 20, "image block outside title memory's address windows");
                    crate::um::disown(address);
                    None
                }
            };
        }
        let info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: size,
            memoryTypeIndex: kind,
        };
        let mut memory = VK_NULL_HANDLE;
        crate::footprint::site(crate::footprint::Site::ImageBlock);
        let res = unsafe { (self.ctx.dev.allocate_memory)(self.ctx.device, &info, std::ptr::null(), &mut memory) };
        if res != VK_SUCCESS {
            tracing::warn!(kind, mb = size >> 20, res, "no image memory block");
            if device_local(self.ctx, kind) {
                self.card_room[kind as usize].store(false, Ordering::Release);
            }
            return None;
        }
        Some(Backing { memory, base: 0, address: 0, window: 0 })
    }

    /// Counts an image allocation in card blocks (the memory `usage_peek` calls `card_`) by what the image is for.
    fn counted(&self, mut allocation: Allocation, what: ImageUse) -> Allocation {
        let kind = allocation.memory_type;
        if crate::footprint::ON && kind != self.space && kind != self.pages && self.title != Some(kind) && device_local(self.ctx, kind) {
            allocation.used_for = Some(what);
            IN_USE.add(what, allocation.size);
        }
        allocation
    }

    fn release(&self, kind: u32, backing: Backing) {
        LET_GO.fetch_add(1, Ordering::Relaxed);
        if kind == self.space {
            crate::um::unreserve(backing.address);
        } else if kind == self.pages {
            crate::um::pool_gone(backing.memory as u32);
        } else if backing.address != 0 {
            crate::um::disown(backing.address);
        } else {
            unsafe { (self.ctx.dev.free_memory)(self.ctx.device, backing.memory, std::ptr::null()) };
        }
    }

    fn allocation(&self, k: &Kind, kind: u32, block: u64, at: u64, size: u64, unknown: Vec<(u64, u64)>) -> Option<Allocation> {
        let backing = k.blocks.get(&block)?.backing;
        let address = if backing.address != 0 { backing.address as u64 + at } else { 0 };
        let window = if backing.window != 0 { backing.window + at as usize } else { 0 };
        let zeroed = kind == self.pages && unknown.is_empty();
        Some(Allocation { memory: backing.memory, offset: backing.base + at, size, memory_type: kind, address, window, block, unknown, zeroed, aliasable: false, used_for: None })
    }

    fn finish_packed_take(
        &'static self,
        mut k: MutexGuard<'static, Kind>,
        kind: u32,
        block: u64,
        at: u64,
        size: u64,
        may_ring: bool,
    ) -> Option<Allocation> {
        let lock = &self.kinds[kind as usize];
        if kind == self.pages {
            let woke;
            (k, woke) = self.wake(lock, k, block, at, size);
            if !woke {
                k.put(block, at, size);
                return None;
            }
        }
        let unknown = if kind == self.pages { k.take_zero(block, at, size) } else { vec![(0, size)] };
        let allocation = self.allocation(&k, kind, block, at, size, unknown);
        let pool = self.ctx.host().pool;
        let block_size = self.block_size_for(kind);
        if may_ring && k.ahead(block_size) < k.spare_wanted(pool.low_water) && !k.wanted && self.room(kind) {
            k.wanted = true;
            drop(k);
            self.ring();
        }
        allocation
    }

    fn take_packed(&'static self, kind: u32, size: u64, align: u64, allow_gone: bool, may_ring: bool) -> Option<Allocation> {
        let lock = &self.kinds[kind as usize];
        let mut k = locked(lock);
        let piece_aware = kind == self.pages;
        let (block, at) = k.fit_packed(size, align, piece_aware, allow_gone)?;
        self.finish_packed_take(k, kind, block, at, size, may_ring)
    }

    fn take_packed_chunk(
        &'static self,
        kind: u32,
        max_size: u64,
        min_size: u64,
        align: u64,
        allow_gone: bool,
        may_ring: bool,
    ) -> Option<Allocation> {
        let lock = &self.kinds[kind as usize];
        let mut k = locked(lock);
        let (block, at, chunk) = k.fit_packed_chunk(max_size, min_size, align, allow_gone)?;
        self.finish_packed_take(k, kind, block, at, chunk, may_ring)
    }

    fn card_block(&self, kind: u32, bytes: u64, reclaim: bool) -> Option<Backing> {
        let _growth = locked(&self.card_growth);
        if !self.ctx.device_local_fits(kind, bytes) {
            self.card_room[kind as usize].store(false, Ordering::Release);
            let heap = self.ctx.memory_properties.memoryTypes[kind as usize].heapIndex;
            if !reclaim || !crate::d3d12x::streamed::trim_heap(heap, true) || !self.ctx.device_local_fits(kind, bytes) {
                return None;
            }
        }
        self.make_block(kind, bytes)
    }

    fn take(&'static self, kind: u32, size: u64, align: u64, grow: Growth) -> Option<Allocation> {
        let lock = &self.kinds[kind as usize];
        let pool = self.ctx.host().pool;
        let block_size = self.block_size_for(kind);
        let mut k = locked(lock);
        let pack_title = self.title == Some(kind);
        loop {
            let fitted = if kind == self.pages {
                k.fit_packed(size, align, true, true)
            } else if pack_title {
                k.fit_packed(size, align, false, true)
            } else {
                k.fit(size, align)
            };
            if let Some((block, at)) = fitted {
                if kind == self.pages {
                    let woke;
                    (k, woke) = self.wake(lock, k, block, at, size);
                    if !woke {
                        k.put(block, at, size);
                        return None;
                    }
                }
                let unknown = if kind == self.pages { k.take_zero(block, at, size) } else { vec![(0, size)] };
                let allocation = self.allocation(&k, kind, block, at, size, unknown);
                if k.ahead(block_size) < k.spare_wanted(pool.low_water) && !k.wanted && self.room(kind) {
                    k.wanted = true;
                    drop(k);
                    self.ring();
                }
                return allocation;
            }
            if matches!(grow, Growth::Existing) {
                return None;
            }
            let whole = size > block_size / 2;
            let min_caller = if whole {
                0
            } else if kind == self.pages {
                CALLER_PAGES_MIN_BLOCK
            } else if self.ours(kind) {
                0
            } else {
                pool.caller_min_block(false, device_local(self.ctx, kind), size)
            };
            let bytes = size.max(align).max(min_caller).next_multiple_of(self.granule(kind));
            let let_go = LET_GO.load(Ordering::Relaxed);
            if let Some((refused, at, then)) = k.refused
                && bytes >= refused
                && then == let_go
                && at.elapsed() < REFUSED_FOR
            {
                if kind == self.space {
                    SPACE_REFUSED.fetch_add(1, Ordering::Relaxed);
                }
                return None;
            }
            k.wanted = true;
            drop(k);
            self.ring();
            self.grown_on_caller.fetch_add(1, Ordering::Relaxed);
            let made = {
                let _growing = pengvin_probe::span!("image memory: a block grows on the thread that needs it");
                if matches!(grow, Growth::Budgeted) {
                    self.card_block(kind, bytes, true)
                } else {
                    self.make_block(kind, bytes)
                }
            };
            k = locked(lock);
            let Some(backing) = made else {
                if matches!(grow, Growth::Budgeted) {
                    return None;
                }
                let least = k
                    .refused
                    .filter(|&(_, _, then)| then == let_go)
                    .map_or(bytes, |(r, _, _)| r.min(bytes));
                k.refused = Some((least, Instant::now(), let_go));
                if kind == self.space {
                    SPACE_REFUSED.fetch_add(1, Ordering::Relaxed);
                }
                return None;
            };
            k.refused = None;
            if whole {
                let block = k.take_whole(backing, bytes);
                return self.allocation(&k, kind, block, 0, bytes, vec![(0, bytes)]);
            }
            k.add(backing, bytes, false);
        }
    }

    fn wake<'a>(&self, lock: &'a Mutex<Kind>, mut k: MutexGuard<'a, Kind>, block: u64, at: u64, size: u64) -> (MutexGuard<'a, Kind>, bool) {
        let started = pengvin_probe::ON.then(Instant::now);
        let mut pieces = 0;
        let mut parts = [0u64; 3];
        loop {
            let runs = k.claim(block, at, size);
            if runs.is_empty() {
                if !k.moving_over(block, at, size) {
                    break;
                }
                k = self.woke.wait(k).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            let Some(pool) = k.blocks.get(&block).map(|b| b.backing.memory as u32) else {
                return (k, false);
            };
            drop(k);
            let made: Vec<bool> = {
                let _making = pengvin_probe::span!("image memory: pieces given back are made again");
                runs.iter()
                    .map(|&(offset, len)| {
                        let done = crate::um::take_image_pages(pool, offset, len);
                        if pengvin_probe::ON {
                            for (sum, part) in parts.iter_mut().zip(crate::um::last_take_parts()) {
                                *sum += part;
                            }
                        }
                        done
                    })
                    .collect()
            };
            k = locked(lock);
            for (&(offset, len), &done) in runs.iter().zip(&made) {
                if done {
                    k.made(block, offset, len);
                    pieces += len / GIVE_PIECE;
                } else {
                    k.unmade(block, offset, len);
                    tracing::warn!(pool, offset, mb = len >> 20, "image memory: pieces given back could not be made again");
                }
            }
            self.woke.notify_all();
            if made.contains(&false) {
                noted(&GIVES[3], 1);
                return (k, false);
            }
        }
        if pieces != 0
            && let Some(started) = started
        {
            noted(&GIVES[1], pieces);
            let took = started.elapsed().as_micros() as u64;
            if GIVES[4].fetch_max(took, Ordering::Relaxed) < took {
                GIVES[5].store(pieces, Ordering::Relaxed);
                for (i, part) in parts.into_iter().enumerate() {
                    GIVES[6 + i].store(part, Ordering::Relaxed);
                }
            }
        }
        (k, true)
    }

    fn give_idle(&self, lock: &Mutex<Kind>) {
        if !crate::um::gives_image_pages() {
            static TOLD: std::sync::Once = std::sync::Once::new();
            TOLD.call_once(|| {
                tracing::info!("image memory: the card driver has no call to give pages back, so free pieces stay")
            });
            return;
        }
        let pool = self.ctx.host().pool;
        let (keep, runs) = {
            let mut k = locked(lock);
            if k.scanned.is_some_and(|at| at.elapsed() < GIVE_EVERY) {
                return;
            }
            k.scanned = Some(Instant::now());
            let keep = k.reserve(&pool, self.spare_limit(self.pages));
            (keep, k.idle_runs(GIVE_MOST, keep))
        };
        let since = |at: Option<Instant>| at.map_or(0, |at| at.elapsed().as_micros() as u64);
        for (block, offset, len) in runs {
            let mut k = locked(lock);
            if k.wanted || k.resident_free() < keep + len {
                break;
            }
            let mut held = pengvin_probe::ON.then(Instant::now);
            let (pool, leaving) = k.leave(block, offset, len);
            drop(k);
            let mut locked_us = since(held);
            let began = pengvin_probe::ON.then(Instant::now);
            for (in_pool, start, bytes) in leaving {
                let done = crate::um::give_image_pages(pool as u32, in_pool, bytes);
                let mut k = locked(lock);
                held = pengvin_probe::ON.then(Instant::now);
                let given = k.left(block, start, bytes, done);
                self.woke.notify_all();
                drop(k);
                locked_us = locked_us.max(since(held));
                noted(&GIVES[0], given / GIVE_PIECE);
                noted(&GIVES[2], u64::from(!done));
            }
            if pengvin_probe::ON {
                GIVES[9].fetch_max(locked_us, Ordering::Relaxed);
                GIVES[10].fetch_max(since(began), Ordering::Relaxed);
            }
        }
    }

    fn give_back(&self, allocation: &Allocation) {
        let lock = &self.kinds[allocation.memory_type as usize];
        let mut k = locked(lock);
        let at = allocation.offset - k.blocks.get(&allocation.block).map_or(0, |b| b.backing.base);
        k.put(allocation.block, at, allocation.size);
        if allocation.zeroed && allocation.memory_type == self.pages {
            k.put_zero(allocation.block, at, allocation.size);
        }
        let empty = k.blocks.get(&allocation.block).is_some_and(|b| b.used == 0);
        drop(k);
        if empty {
            self.ring();
        }
    }

    fn tend(&'static self) {
        let pool = self.ctx.host().pool;
        let mut budget: HashMap<u32, bool> = HashMap::new();
        let mut pressure: HashMap<u32, bool> = HashMap::new();
        let low = self.title.is_some() && crate::d3d12x::accounts::cached_budget_sample().vram_low();
        for (kind, lock) in self.kinds.iter().enumerate() {
            let kind = kind as u32;
            let block_size = self.block_size_for(kind);
            let active = {
                let k = locked(lock);
                k.capacity > 0 || k.wanted
            };
            if !active {
                continue;
            }
            let pressure_high = if low && !self.ours(kind) && device_local(self.ctx, kind) {
                true
            } else if pool.drop_spares_under_pressure
                && !self.ours(kind)
                && device_local(self.ctx, kind)
            {
                let heap = self.ctx.memory_properties.memoryTypes[kind as usize].heapIndex;
                *pressure
                    .entry(heap)
                    .or_insert_with(|| self.vram_pressure_high(kind))
            } else {
                false
            };
            let (gone, blocks) = {
                let mut k = locked(lock);
                if k.capacity == 0 && !k.wanted {
                    continue;
                }
                let limit = self.spare_limit(kind);
                let physical = kind == self.pages || self.title == Some(kind) || device_local(self.ctx, kind);
                let quiet_below = if self.ctx.host().unified_memory() && physical { pool.low_water / 2 } else { 0 };
                k.pace(limit, quiet_below);
                let want = k.spare_wanted(pool.low_water).min(limit);
                let keep = k.reserve(&pool, limit);
                let gone = k.surplus(keep, pressure_high);
                let ahead = k.ahead(block_size);
                let blocks = if !pressure_high && (k.wanted || k.spare > pool.low_water) && ahead < want {
                    (want - ahead).div_ceil(block_size)
                } else {
                    0
                };
                k.wanted = false;
                (gone, blocks)
            };
            for backing in gone {
                self.release(kind, backing);
            }
            if kind == self.pages {
                self.give_idle(lock);
            }
            let room = if self.ours(kind) {
                true
            } else if device_local(self.ctx, kind) {
                let heap = self.ctx.memory_properties.memoryTypes[kind as usize].heapIndex;
                let room = *budget.entry(heap).or_insert_with(|| self.ctx.device_local_fits(kind, block_size));
                self.card_room[kind as usize].store(room, Ordering::Release);
                room
            } else {
                true
            };
            if blocks == 0 || !room {
                continue;
            }
            locked(lock).growing += blocks as u32;
            for _ in 0..blocks {
                let grower = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "image memory grower", 0, move || self.grow(kind));
                if let Err(why) = grower {
                    tracing::warn!(%why, "no thread to grow image memory ahead of use");
                    locked(lock).growing -= 1;
                }
            }
        }
    }

    fn grow(&self, kind: u32) {
        crate::topology::pin_background_worker();
        let block_size = self.block_size_for(kind);
        let started = Instant::now();
        let made = {
            let _growing = pengvin_probe::span!("image memory: a block grows ahead of use");
            if self.ours(kind) || !device_local(self.ctx, kind) {
                self.make_block(kind, block_size)
            } else {
                self.card_block(kind, block_size, false)
            }
        };
        let zero = made.is_some_and(|b| kind == self.pages && b.window != 0);
        if let Some(backing) = made.filter(|_| zero) {
            let _zeroing = pengvin_probe::span!("image memory: a new pool of pages is zeroed");
            unsafe { std::ptr::write_bytes(backing.window as *mut u8, 0, block_size as usize) };
            GROWN_ZEROED.fetch_add(block_size, Ordering::Relaxed);
        }
        let took = started.elapsed();
        let mut k = locked(&self.kinds[kind as usize]);
        k.growing -= 1;
        if let Some(backing) = made {
            let id = k.add(backing, block_size, false);
            if zero {
                k.put_zero(id, 0, block_size);
            }
            k.grown(took);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::vk::host::PoolPolicy;

    #[test]
    fn card_only_memory_is_the_first_allowed_card_type_the_cpu_cannot_map() {
        const LOCAL: u32 = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
        const VISIBLE: u32 = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT;
        const PROTECTED: u32 = VK_MEMORY_PROPERTY_PROTECTED_BIT;
        // RADV on a discrete card: VRAM, GTT, VRAM mapped by the CPU (BAR), then a protected VRAM type.
        let radv = [LOCAL, VISIBLE, LOCAL | VISIBLE, LOCAL | PROTECTED];
        let cases: [(&str, &[u32], u32, Option<u32>); 5] = [
            ("VRAM allowed", &radv, 0b1111, Some(0)),
            ("VRAM not allowed by the image", &radv, 0b1110, None),
            ("only CPU-visible or protected types", &[VISIBLE, LOCAL | VISIBLE, LOCAL | PROTECTED], 0b111, None),
            ("a card type after the mapped ones", &[LOCAL | VISIBLE, VISIBLE, LOCAL], 0b111, Some(2)),
            ("no types", &[], u32::MAX, None),
        ];
        for (name, types, bits, want) in cases {
            assert_eq!(card_only_among(types.iter().copied(), bits), want, "case {name}");
        }
    }

    const MIB: u64 = 1 << 20;
    const BLOCK: u64 = PoolPolicy::UNIFIED.block;
    const LOW_WATER: u64 = PoolPolicy::UNIFIED.low_water;
    const SPARE: u64 = PoolPolicy::UNIFIED.spare;

    fn kind_of(blocks: u64) -> Kind {
        let mut k = Kind::default();
        for n in 0..blocks {
            k.add(Backing { memory: 100 + n, base: 0, address: 0, window: 0 }, BLOCK, false);
        }
        k
    }

    fn default_idle_runs(k: &mut Kind, most: u64) -> Vec<(u64, u64, u64)> {
        let keep = SPARE.max(k.spare_wanted(LOW_WATER));
        k.idle_runs(most, keep)
    }

    fn default_surplus(k: &mut Kind) -> Vec<Backing> {
        let keep = SPARE.max(k.spare_wanted(LOW_WATER));
        k.surplus(keep, false)
    }

    fn take(k: &mut Kind, size: u64) -> (u64, u64, Vec<(u64, u64)>) {
        let (block, at) = k.fit(size, PAGE).expect("fits");
        let woken = k.claim(block, at, size);
        (block, at, woken)
    }

    fn bytes(runs: &[(u64, u64, u64)]) -> u64 {
        runs.iter().map(|r| r.2).sum()
    }

    impl Kind {
        fn give(&mut self, id: u64, offset: u64, len: u64, mut give: impl FnMut(u64, u64, u64) -> bool) -> (u64, u64) {
            let (memory, leaving) = self.leave(id, offset, len);
            let (mut given, mut refused) = (0, 0);
            for (in_memory, start, bytes) in leaving {
                let done = give(memory, in_memory, bytes);
                given += self.left(id, start, bytes, done);
                refused += u64::from(!done);
            }
            (given, refused)
        }
    }

    #[test]
    fn a_take_over_a_leaving_piece_claims_nothing_until_it_has_left_and_then_makes_it() {
        let mut k = kind_of(4);
        take(&mut k, PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        let (block, offset, len) = default_idle_runs(&mut k, GIVE_MOST)[0];
        let (memory, leaving) = k.leave(block, offset, len);
        assert_eq!((memory, leaving.clone()), (100, vec![(GIVE_PIECE, GIVE_PIECE, GIVE_RUN)]));
        assert_eq!(k.given, 0, "a leaving piece is not given yet");
        let (_, at, mine) = take(&mut k, 2 * MIB);
        assert_eq!(mine, vec![], "a piece the pass is giving was claimed");
        assert!(k.moving_over(block, at, 2 * MIB));
        assert_eq!(k.left(block, GIVE_PIECE, GIVE_RUN, true), GIVE_RUN);
        assert!(!k.moving_over(block, at, 2 * MIB));
        assert_eq!(k.claim(block, at, 2 * MIB), vec![(GIVE_PIECE, GIVE_PIECE)], "the taker makes the piece that left under it");
    }

    #[test]
    fn a_refused_leaving_run_stays_resident_and_a_block_with_one_is_not_released() {
        let mut k = kind_of(3);
        let (a, ..) = take(&mut k, BLOCK);
        let (b, ..) = take(&mut k, BLOCK);
        let (block, at, _) = take(&mut k, PAGE);
        assert_eq!((a, b, block), (0, 1, 2));
        k.put(a, 0, BLOCK);
        k.put(b, 0, BLOCK);
        default_idle_runs(&mut k, GIVE_MOST);
        let (run_block, offset, len) = default_idle_runs(&mut k, GIVE_MOST)[0];
        assert_eq!(run_block, block);
        k.leave(block, offset, len);
        k.put(block, at, PAGE);
        assert_eq!(default_surplus(&mut k).iter().filter(|b| b.memory == 102).count(), 0, "a block with a piece in the driver's hands was released");
        assert_eq!(k.left(block, offset, len, false), 0);
        assert_eq!(k.given, 0);
        assert!(!k.moving_over(block, 0, BLOCK));
        assert_eq!(k.claim(block, 0, BLOCK), vec![], "a refused piece was counted as given back");
    }

    #[test]
    fn a_piece_is_chosen_only_when_free_at_two_passes_and_never_one_partly_used() {
        let mut k = kind_of(4);
        let (block, at, _) = take(&mut k, PAGE);
        assert_eq!((block, at), (0, 0));
        assert_eq!(default_idle_runs(&mut k, GIVE_MOST), vec![], "pieces were chosen at the first pass that saw them free");
        let runs = default_idle_runs(&mut k, GIVE_MOST);
        assert_eq!(bytes(&runs), BLOCK - GIVE_PIECE);
        assert!(runs.iter().all(|&(block, offset, len)| block == 0 && offset >= GIVE_PIECE && len <= GIVE_RUN));
        assert_eq!(runs[0], (0, GIVE_PIECE, GIVE_RUN));
    }

    #[test]
    fn a_piece_taken_between_two_passes_waits_two_passes_again() {
        let mut k = kind_of(4);
        take(&mut k, PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        let (block, at, woken) = take(&mut k, 3 * MIB);
        assert_eq!((block, at, woken), (0, PAGE, vec![]));
        k.put(block, at, 3 * MIB);
        let runs = default_idle_runs(&mut k, GIVE_MOST);
        assert_eq!(runs[0].1, 2 * GIVE_PIECE, "the piece taken since the last pass was chosen");
        assert_eq!(bytes(&runs), BLOCK - 2 * GIVE_PIECE);
        for (block, offset, len) in runs {
            k.give(block, offset, len, |_, _, _| true);
        }
        assert_eq!(default_idle_runs(&mut k, GIVE_MOST), vec![(0, GIVE_PIECE, GIVE_PIECE)]);
    }

    #[test]
    fn the_reserve_of_free_memory_stays_resident() {
        let mut k = kind_of(2);
        take(&mut k, PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        assert_eq!(default_idle_runs(&mut k, GIVE_MOST), vec![]);
        let mut k = kind_of(3);
        take(&mut k, PAGE);
        let (filler, at, _) = take(&mut k, BLOCK - PAGE);
        let (second, ..) = take(&mut k, PAGE);
        assert_eq!((filler, at, second), (0, PAGE, 1));
        k.put(0, PAGE, BLOCK - PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        let runs = default_idle_runs(&mut k, GIVE_MOST);
        assert_eq!(SPARE.max(k.spare_wanted(LOW_WATER)), 2 * BLOCK);
        assert_eq!(bytes(&runs), 31 * GIVE_PIECE);
    }

    #[test]
    fn one_pass_gives_no_more_than_it_is_allowed_and_from_the_emptiest_block_first() {
        let mut k = kind_of(5);
        let (first, ..) = take(&mut k, BLOCK / 2);
        let (filler, at, _) = take(&mut k, BLOCK / 2);
        let (second, ..) = take(&mut k, PAGE);
        assert_eq!((first, filler, at, second), (0, 0, BLOCK / 2, 1));
        k.put(0, BLOCK / 2, BLOCK / 2);
        default_idle_runs(&mut k, 2 * GIVE_PIECE);
        assert_eq!(default_idle_runs(&mut k, 2 * GIVE_PIECE), vec![(1, GIVE_PIECE, 2 * GIVE_PIECE)]);
    }

    #[test]
    fn a_take_over_given_pieces_names_them_to_be_made_again() {
        let mut k = kind_of(4);
        take(&mut k, PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        let mut asked = Vec::new();
        for (block, offset, len) in default_idle_runs(&mut k, GIVE_MOST) {
            let (given, refused) = k.give(block, offset, len, |memory, offset, len| {
                asked.push((memory, offset, len));
                true
            });
            assert_eq!((given, refused), (len, 0));
        }
        assert_eq!(asked[0], (100, GIVE_PIECE, GIVE_RUN), "the driver is asked by the block's memory and offset");
        assert_eq!(k.given, BLOCK - GIVE_PIECE);
        let (block, at, woken) = take(&mut k, 5 * MIB);
        assert_eq!((block, at), (0, PAGE));
        assert_eq!(woken, vec![(GIVE_PIECE, 2 * GIVE_PIECE)]);
        k.made(block, woken[0].0, woken[0].1);
        assert_eq!(k.given, BLOCK - 3 * GIVE_PIECE);
        k.put(block, at, 5 * MIB);
        assert_eq!(default_idle_runs(&mut k, GIVE_MOST), vec![]);
        assert_eq!(default_idle_runs(&mut k, GIVE_MOST), vec![(0, GIVE_PIECE, 2 * GIVE_PIECE)]);
    }

    #[test]
    fn a_second_take_over_a_piece_being_made_claims_nothing_and_sees_it_until_it_is_made() {
        let mut k = kind_of(4);
        take(&mut k, PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        for (block, offset, len) in default_idle_runs(&mut k, GIVE_MOST) {
            k.give(block, offset, len, |_, _, _| true);
        }
        let (block, first, mine) = take(&mut k, 2 * MIB);
        assert_eq!(mine, vec![(GIVE_PIECE, GIVE_PIECE)]);
        let (_, second, theirs) = take(&mut k, MIB);
        assert_eq!(second, first + 2 * MIB);
        assert_eq!(theirs, vec![], "a piece another take is making was claimed twice");
        assert!(k.moving_over(block, second, MIB));
        assert_eq!(k.given, BLOCK - GIVE_PIECE, "a piece counts as given until it is made");
        k.made(block, GIVE_PIECE, GIVE_PIECE);
        assert!(!k.moving_over(block, second, MIB));
        assert_eq!(k.given, BLOCK - 2 * GIVE_PIECE);
    }

    #[test]
    fn a_piece_that_could_not_be_made_is_given_back_still_and_the_next_take_claims_it() {
        let mut k = kind_of(4);
        take(&mut k, PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        for (block, offset, len) in default_idle_runs(&mut k, GIVE_MOST) {
            k.give(block, offset, len, |_, _, _| true);
        }
        let (block, at, mine) = take(&mut k, 2 * MIB);
        assert_eq!(mine, vec![(GIVE_PIECE, GIVE_PIECE)]);
        k.unmade(block, GIVE_PIECE, GIVE_PIECE);
        k.put(block, at, 2 * MIB);
        assert!(!k.moving_over(block, at, 2 * MIB));
        assert_eq!(k.given, BLOCK - GIVE_PIECE);
        assert_eq!(take(&mut k, 2 * MIB).2, vec![(GIVE_PIECE, GIVE_PIECE)]);
    }

    #[test]
    fn a_run_the_driver_refuses_is_not_counted_as_given_and_waits_again() {
        let mut k = kind_of(4);
        take(&mut k, PAGE);
        default_idle_runs(&mut k, GIVE_MOST);
        let runs = default_idle_runs(&mut k, GIVE_MOST);
        let (block, offset, len) = runs[0];
        assert_eq!(k.give(block, offset, len, |_, _, _| false), (0, 1));
        assert_eq!(k.given, 0);
        assert_eq!(take(&mut k, 5 * MIB).2, vec![], "a refused piece was named as given");
        let again = default_idle_runs(&mut k, GIVE_MOST);
        assert!(again.iter().all(|&(_, o, l)| o + l <= offset || o >= offset + len));
    }

    #[test]
    fn a_block_given_back_whole_takes_its_given_pieces_out_of_the_count() {
        let mut k = kind_of(5);
        let (a, a_at, _) = take(&mut k, BLOCK);
        let (b, b_at, _) = take(&mut k, BLOCK);
        let (c, c_at, _) = take(&mut k, PAGE);
        assert_eq!((a, b, c), (0, 1, 2));
        default_idle_runs(&mut k, GIVE_MOST);
        for (block, offset, len) in default_idle_runs(&mut k, GIVE_MOST) {
            k.give(block, offset, len, |_, _, _| true);
        }
        assert_eq!(k.given, BLOCK - GIVE_PIECE);
        k.put(a, a_at, BLOCK);
        k.put(b, b_at, BLOCK);
        k.put(c, c_at, PAGE);
        let gone = default_surplus(&mut k);
        assert!(gone.iter().any(|backing| backing.memory == 102), "the block with given pieces was kept");
        assert_eq!(k.given, 0);
    }

    #[test]
    fn draining_block_hides_ranges_from_fit_and_frees_on_surplus() {
        let mut k = kind_of(10);
        let mut allocs = Vec::new();
        for b in 0..10u64 {
            let fill = if b == 0 { MIB } else if b == 1 { 2 * MIB } else { 32 * MIB };
            let (blk, at, _) = take(&mut k, fill);
            assert_eq!(blk, b);
            allocs.push((blk, at, fill));
            let (blk2, at2, _) = take(&mut k, BLOCK - fill);
            assert_eq!(blk2, b);
            allocs.push((blk2, at2, BLOCK - fill));
        }
        for &(blk, at, sz) in allocs.iter().skip(1).step_by(2) {
            k.put(blk, at, sz);
        }
        let picked = k.pick_drain(4 * MIB);
        assert_eq!(picked, vec![0, 1], "emptiest blocks picked up to max_move_bytes");
        assert!(k.blocks[&0].draining && k.blocks[&1].draining);
        for _ in 0..8 {
            let (blk, at, _) = take(&mut k, MIB);
            assert!(blk != 0 && blk != 1, "allocated into draining block {blk}");
            k.put(blk, at, MIB);
        }
        k.put(0, 0, MIB);
        k.put(1, 0, 2 * MIB);
        assert_eq!(k.blocks[&0].used, 0);
        assert_eq!(k.blocks[&1].used, 0);
        assert!(!k.ranges.iter().any(|&(_, id, _)| id == 0 || id == 1));
        let gone = default_surplus(&mut k);
        let gone_mems: Vec<u64> = gone.iter().map(|b| b.memory).collect();
        assert!(gone_mems.contains(&100) && gone_mems.contains(&101), "both emptied draining blocks released");
        assert_eq!(k.capacity, 8 * BLOCK);
    }

    #[test]
    fn emptied_draining_block_kept_for_reserve_is_undrained_back_into_ranges() {
        let mut k = kind_of(3);
        let (a, ..) = take(&mut k, BLOCK);
        let (b, ..) = take(&mut k, MIB);
        assert_eq!((a, b), (0, 1));
        k.start_drain(1);
        assert!(!k.ranges.iter().any(|&(_, id, _)| id == 1));
        k.put(1, 0, MIB);
        let gone = default_surplus(&mut k);
        assert!(gone.is_empty());
        assert!(!k.blocks[&1].draining, "retained reserve block was left draining");
        assert!(k.ranges.contains(&(BLOCK, 1, 0)), "retained reserve block missing from ranges");
    }

    #[test]
    fn fit_packed_prefers_fuller_resident_block_over_sparser_or_given_back_block() {
        let mut k = kind_of(3);
        let (b0, ..) = take(&mut k, MIB);
        let (f0, ..) = take(&mut k, BLOCK - MIB);
        let (b1, ..) = take(&mut k, 48 * MIB);
        let (f1, ..) = take(&mut k, BLOCK - 48 * MIB);
        let (b2, ..) = take(&mut k, 60 * MIB);
        assert_eq!((b0, f0, b1, f1, b2), (0, 0, 1, 1, 2));
        k.put(0, MIB, BLOCK - MIB);
        k.put(1, 48 * MIB, BLOCK - 48 * MIB);
        k.blocks.get_mut(&2).unwrap().gone.insert(60 * MIB);
        k.blocks.get_mut(&2).unwrap().gone.insert(62 * MIB);
        k.given = 4 * MIB;
        let (picked, _) = k.fit_packed(MIB, PAGE, true, true).expect("fits");
        assert_eq!(picked, 1, "should pack into the fuller resident block 1, avoiding sparse block 0 and gone block 2");
    }

    #[test]
    fn fit_packed_packs_into_partial_piece_at_back_of_range_leaving_empty_piece_clean() {
        let mut k = kind_of(1);
        let (b, a0) = k.fit(3 * MIB + 512 * 1024, PAGE).unwrap();
        let (_, _a1) = k.fit(BLOCK - (3 * MIB + 512 * 1024), PAGE).unwrap();
        assert_eq!(b, 0);
        k.put(0, a0, 3 * MIB + 512 * 1024);
        let (picked, at) = k.fit_packed(256 * 1024, PAGE, true, false).expect("fits");
        assert_eq!(picked, 0);
        assert_eq!(at, 3 * MIB + 256 * 1024, "should pack into partial piece 1 instead of dirtying empty piece 0");
        assert_eq!(Kind::piece_used(&k.blocks[&0], 0), 0);
    }

    #[test]
    fn fit_packed_never_wakes_gone_when_disallowed_and_avoids_draining_pieces() {
        let mut k = kind_of(1);
        for piece in (0..62 * MIB).step_by(GIVE_PIECE as usize) {
            k.blocks.get_mut(&0).unwrap().gone.insert(piece);
        }
        k.given = 62 * MIB;
        let (blk, at) = k.fit_packed(2 * MIB, PAGE, true, false).expect("fits resident tail");
        assert_eq!((blk, at), (0, 62 * MIB));
        assert_eq!(k.fit_packed(PAGE, PAGE, true, false), None);
        k.put(0, 62 * MIB, 2 * MIB);
        k.blocks.get_mut(&0).unwrap().draining_pieces.insert(62 * MIB, PAGE);
        assert_eq!(k.fit_packed(PAGE, PAGE, true, false), None);
    }

    #[test]
    fn fit_packed_chunk_splits_around_gone_pieces_without_waking() {
        let mut k = kind_of(1);
        for piece in (2 * MIB..62 * MIB).step_by(GIVE_PIECE as usize) {
            k.blocks.get_mut(&0).unwrap().gone.insert(piece);
        }
        k.given = 60 * MIB;
        let (b1, at1, sz1) = k.fit_packed_chunk(4 * MIB, PAGE, PAGE, false).expect("first resident chunk");
        let (b2, at2, sz2) = k.fit_packed_chunk(4 * MIB - sz1, PAGE, PAGE, false).expect("second resident chunk");
        assert_eq!((b1, b2, sz1, sz2), (0, 0, 2 * MIB, 2 * MIB));
        assert!(at1 == 0 || at1 == 62 * MIB);
        assert!(at2 == 0 || at2 == 62 * MIB);
        assert_ne!(at1, at2);
        assert_eq!(k.fit_packed_chunk(PAGE, PAGE, PAGE, false), None, "no resident space remains");
    }

    #[test]
    fn pick_drain_ranks_by_resident_reclaim_efficiency_over_already_given_blocks() {
        let mut k = kind_of(8);
        let fills = [2 * MIB, 8 * MIB, 16 * MIB, 32 * MIB, 32 * MIB, 32 * MIB, 32 * MIB, 32 * MIB];
        let mut temp = Vec::new();
        for (b, &fill) in fills.iter().enumerate() {
            let (blk, _) = k.fit(fill, PAGE).unwrap();
            assert_eq!(blk, b as u64);
            let (blk2, at2) = k.fit(BLOCK - fill, PAGE).unwrap();
            assert_eq!(blk2, b as u64);
            temp.push((blk2, at2, BLOCK - fill));
        }
        for (blk, at, sz) in temp {
            k.put(blk, at, sz);
        }
        for piece in (4 * MIB..64 * MIB).step_by(GIVE_PIECE as usize) {
            k.blocks.get_mut(&0).unwrap().gone.insert(piece);
        }
        k.given = 60 * MIB;
        let picked = k.pick_drain(64 * MIB);
        assert!(!picked.contains(&0), "block with only 2 MiB resident free (60 MiB already given) must not be picked");
        assert_eq!(picked[0], 1, "highest resident-reclaim-per-byte-moved block picked first");
        assert_eq!(picked[1], 2, "second highest efficiency block picked second");
    }

    #[test]
    fn pick_drain_pieces_evacuates_sparse_pieces_inside_dense_blocks_and_put_clears_cooldown() {
        let mut k = kind_of(16);
        for b in 0..16u64 {
            let (blk, _) = k.fit(46 * MIB, PAGE).unwrap();
            assert_eq!(blk, b);
            for p in 23..32u64 {
                let (blk_p, at_p) = k.fit(PAGE, PAGE).unwrap();
                assert_eq!((blk_p, at_p), (b, p * GIVE_PIECE));
                let (_, at_fill) = k.fit(GIVE_PIECE - PAGE, PAGE).unwrap();
                assert_eq!(at_fill, p * GIVE_PIECE + PAGE);
            }
        }
        for b in 0..16u64 {
            for p in 23..32u64 {
                k.put(b, p * GIVE_PIECE + PAGE, GIVE_PIECE - PAGE);
            }
        }
        let target = k.pick_drain_target(64 * MIB, 32 * MIB).expect("picks sparse pieces");
        let DrainTarget::Pieces(map) = target else {
            panic!("expected piece-level drain when all blocks are >70% full");
        };
        assert!(!map.is_empty(), "should pick sparse <=25% pieces");
        for (&id, pieces) in &map {
            for &off in pieces {
                assert!(k.blocks[&id].draining_pieces.contains_key(&off));
                assert!(DrainTarget::Pieces(map.clone()).matches(id, off, PAGE));
                assert!(!DrainTarget::Pieces(map.clone()).matches(id, 0, PAGE));
            }
        }
        let (first_blk, first_piece) = {
            let (&id, ps) = map.iter().next().unwrap();
            (id, *ps.iter().next().unwrap())
        };
        k.blocks.get_mut(&first_blk).unwrap().skip_drain_until = Some(Instant::now() + COMPACT_PINNED_COOLDOWN);
        k.blocks.get_mut(&first_blk).unwrap().skip_piece_until.insert(first_piece, Instant::now() + COMPACT_PINNED_COOLDOWN);
        k.put(first_blk, first_piece, PAGE);
        assert!(k.blocks[&first_blk].skip_drain_until.is_none());
        assert!(!k.blocks[&first_blk].skip_piece_until.contains_key(&first_piece));
    }

    #[test]
    fn fit_packed_whole_blocks_preserves_large_holes_within_dense_tier_while_avoiding_sparse_blocks() {
        let mut k = kind_of(3);
        let (b0, _) = k.fit(4 * 1024, 4 * 1024).unwrap();
        let (_, _) = k.fit(2 * MIB, 4 * 1024).unwrap();
        let (_, f0) = k.fit(BLOCK - 2 * MIB - 4 * 1024, 4 * 1024).unwrap();
        let (b1, _) = k.fit(4 * 1024, 4 * 1024).unwrap();
        let (_, _) = k.fit(52 * MIB, 4 * 1024).unwrap();
        let (_, f1) = k.fit(BLOCK - 52 * MIB - 4 * 1024, 4 * 1024).unwrap();
        let (b2, _) = k.fit(58 * MIB, 4 * 1024).unwrap();
        assert_eq!((b0, b1, b2), (0, 1, 2));
        k.put(0, 0, 4 * 1024);
        k.put(0, f0, BLOCK - 2 * MIB - 4 * 1024);
        k.put(1, 0, 4 * 1024);
        k.put(1, f1, BLOCK - 52 * MIB - 4 * 1024);
        let (picked, at) = k.fit_packed(4 * 1024, 4 * 1024, false, true).expect("fits");
        assert_eq!((picked, at), (1, 0), "should pick exact hole in >=75% dense block 1 over sparse block 0 and large hole in block 2");
    }

    #[test]
    fn pick_drain_skips_blocks_with_waking_pieces() {
        let mut k = kind_of(8);
        let (b0, _) = k.fit(MIB, PAGE).unwrap();
        let (f0, _) = k.fit(BLOCK - MIB, PAGE).unwrap();
        let (b1, _) = k.fit(2 * MIB, PAGE).unwrap();
        let (f1, _) = k.fit(BLOCK - 2 * MIB, PAGE).unwrap();
        assert_eq!((b0, f0, b1, f1), (0, 0, 1, 1));
        k.put(0, MIB, BLOCK - MIB);
        k.put(1, 2 * MIB, BLOCK - 2 * MIB);
        k.blocks.get_mut(&0).unwrap().waking.insert(GIVE_PIECE);
        let picked = k.pick_drain(64 * MIB);
        assert!(!picked.contains(&0), "block with waking piece must not be marked draining");
        assert!(picked.contains(&1), "other sparse block without waking pieces should be picked");
    }

    #[test]
    fn invalidation_abort_backs_off_block_and_survives_put_churn() {
        let mut k = kind_of(8);
        let (_, a0) = k.fit(MIB, PAGE).unwrap();
        let (_, a1) = k.fit(MIB, PAGE).unwrap();
        let (_, f0) = k.fit(BLOCK - 2 * MIB, PAGE).unwrap();
        let (_, _) = k.fit(4 * MIB, PAGE).unwrap();
        let (_, f1) = k.fit(BLOCK - 4 * MIB, PAGE).unwrap();
        let mut fillers = vec![(0, f0, BLOCK - 2 * MIB), (1, f1, BLOCK - 4 * MIB)];
        for b in 2..8u64 {
            let (blk, _) = k.fit(32 * MIB, PAGE).unwrap();
            assert_eq!(blk, b);
            let (_, fb) = k.fit(32 * MIB, PAGE).unwrap();
            fillers.push((b, fb, 32 * MIB));
        }
        for (b, at, sz) in fillers {
            k.put(b, at, sz);
        }

        let target = k.pick_drain_target_with_policy(2 * MIB, 2 * MIB, CompactPolicy::tight()).unwrap();
        let DrainTarget::Blocks(ref blocks) = target else {
            panic!("expected whole-block drain target");
        };
        assert!(blocks.contains(&0));

        k.finish_drain_target(&target, true, true);
        assert_eq!(k.blocks[&0].invalid_streak, 1);
        assert!(k.blocks[&0].churn_backoff_until.is_some());

        k.put(0, a1, MIB);
        let _ = a0;
        assert!(
            k.blocks[&0].churn_backoff_until.is_some(),
            "streaming put() must not clear invalidation churn backoff"
        );
        let picked_next = k.pick_drain(4 * MIB);
        assert!(
            !picked_next.contains(&0),
            "backed-off churning block 0 must not be immediately re-picked"
        );
        assert!(picked_next.contains(&1), "non-churning sparse block 1 remains eligible");

        assert_eq!(compact_invalid_backoff(1), Duration::from_secs(8));
        assert_eq!(compact_invalid_backoff(2), Duration::from_secs(16));
        assert_eq!(compact_invalid_backoff(3), Duration::from_secs(32));
        assert_eq!(compact_invalid_backoff(4), Duration::from_secs(60));
        assert_eq!(compact_invalid_backoff(5), Duration::from_secs(60));
    }

    #[test]
    fn pressure_high_releases_all_empty_spares() {
        let block = 16 * MIB;
        let spare = 32 * MIB;
        let mut k = Kind::default();
        k.add(Backing { memory: 1, base: 0, address: 0, window: 0 }, block, false);
        k.add(Backing { memory: 2, base: 0, address: 0, window: 0 }, block, false);

        let gone_normal = k.surplus(spare, false);
        assert!(gone_normal.is_empty());
        assert_eq!(k.blocks.len(), 2);

        let gone_high = k.surplus(spare, true);
        assert_eq!(gone_high.len(), 2);
        assert!(k.blocks.is_empty());
        assert_eq!(k.capacity, 0);
    }
}

#[cfg(test)]
mod whose_tests {
    use super::free_at;
    use std::collections::BTreeMap;

    #[test]
    fn an_offset_is_free_only_inside_a_free_range() {
        let free: BTreeMap<u64, u64> = [(0x1000, 0x1000), (0x4000, 0x2000)].into();
        assert!(!free_at(&free, 0x0fff));
        assert!(free_at(&free, 0x1000));
        assert!(free_at(&free, 0x1fff));
        assert!(!free_at(&free, 0x2000));
        assert!(free_at(&free, 0x5fff));
        assert!(!free_at(&free, 0x6000));
    }
}

#[cfg(test)]
mod zero_tests {
    use super::*;

    const BLOCK: u64 = crate::vk::host::PoolPolicy::UNIFIED.block;

    fn set(ranges: &[(u64, u64)]) -> BTreeMap<u64, u64> {
        ranges.iter().copied().collect()
    }

    fn one_block() -> (Kind, u64) {
        let mut k = Kind::default();
        let id = k.add(Backing { memory: 7, base: 0, address: 0, window: 0 }, BLOCK, false);
        (k, id)
    }

    #[test]
    fn cut_out_removes_the_range_and_returns_what_was_not_in_the_set() {
        let mut s = set(&[(0, 10), (20, 10), (40, 10)]);
        assert_eq!(cut_out(&mut s, 5, 40), vec![(5, 10), (25, 10)], "gaps 10..20 and 30..40, from 5");
        assert_eq!(s, set(&[(0, 5), (45, 5)]), "the ends outside the range stay");
        let mut empty = BTreeMap::new();
        assert_eq!(cut_out(&mut empty, 7, 3), vec![(0, 3)]);
        let mut whole = set(&[(0, 100)]);
        assert_eq!(cut_out(&mut whole, 10, 20), vec![], "all of it was in the set");
        assert_eq!(whole, set(&[(0, 10), (30, 70)]));
    }

    #[test]
    fn join_in_joins_neighbours_and_overlaps() {
        let mut s = set(&[(0, 10), (20, 10)]);
        join_in(&mut s, 10, 10);
        assert_eq!(s, set(&[(0, 30)]));
        join_in(&mut s, 25, 20);
        assert_eq!(s, set(&[(0, 45)]), "an overlap is not counted twice");
        join_in(&mut s, 60, 5);
        assert_eq!(s, set(&[(0, 45), (60, 5)]));
    }

    #[test]
    fn image_counts_return_to_zero_through_split_merge_and_uncount() {
        // Sizes in the largest class, which no lavapipe test allocates, and only split pieces are
        // merged, so the heap's counts that other tests share are left as they were.
        const BIG: u64 = 1 << 30;
        let large = SIZE_CLASSES.len() - 1;
        let counted = |what| {
            let mut a = Allocation::for_test(2 * BIG, false);
            a.used_for = Some(what);
            IN_USE.add(what, a.size);
            a
        };
        let what = ImageUse::Storage;
        let mut a = counted(what);
        let rest = a.split(BIG).unwrap();
        assert_eq!(IN_USE.get(what, large), (2, 2 * BIG));
        a.merge_adjacent(rest);
        assert_eq!(IN_USE.get(what, large), (1, 2 * BIG));
        a.uncount();
        assert_eq!(IN_USE.get(what, large), (0, 0));

        let other = ImageUse::Depth;
        let mut plain = Allocation::for_test(2 * BIG, false);
        let mut next = plain.split(BIG).unwrap();
        next.used_for = Some(other);
        IN_USE.add(other, next.size);
        plain.merge_adjacent(next);
        assert_eq!(IN_USE.get(other, large), (1, 2 * BIG));
        plain.uncount();
        assert_eq!(IN_USE.get(other, large), (0, 0));
        let _fake = [a, plain].map(std::mem::ManuallyDrop::new);
    }

    #[test]
    fn split_unknown_moves_the_part_after_keep_to_zero() {
        let (mine, theirs) = split_unknown(&[(0, 4), (6, 6), (14, 2)], 8);
        assert_eq!(mine, vec![(0, 4), (6, 2)]);
        assert_eq!(theirs, vec![(0, 4), (6, 2)]);
        assert_eq!(split_unknown(&[], 8), (vec![], vec![]));
    }

    #[test]
    fn a_new_block_is_not_known_zero_and_a_range_given_back_zeroed_is() {
        let (mut k, _) = one_block();
        let (block, at) = k.fit(4 * PAGE, PAGE).unwrap();
        assert_eq!(k.take_zero(block, at, 4 * PAGE), vec![(0, 4 * PAGE)], "new memory is not known zero");
        k.put(block, at, 4 * PAGE);
        k.put_zero(block, at, 4 * PAGE);
        let (block, again) = k.fit(6 * PAGE, PAGE).unwrap();
        assert_eq!(again, at, "the same range comes back first");
        assert_eq!(k.take_zero(block, again, 6 * PAGE), vec![(4 * PAGE, 2 * PAGE)], "only the part never zeroed is unknown");
        k.put(block, again, 6 * PAGE);
        let (block, third) = k.fit(4 * PAGE, PAGE).unwrap();
        assert_eq!(k.take_zero(block, third, 4 * PAGE), vec![(0, 4 * PAGE)], "a range given back without zeroing is not zero");
    }

    #[test]
    fn a_block_marked_zero_hands_out_zero_until_given_back_unzeroed() {
        let (mut k, id) = one_block();
        k.put_zero(id, 0, BLOCK);
        let (block, at) = k.fit(BLOCK / 2, PAGE).unwrap();
        assert_eq!(k.take_zero(block, at, BLOCK / 2), vec![], "a zeroed new block is zero");
        k.put(block, at, BLOCK / 2);
        let (block, at) = k.fit(BLOCK, PAGE).unwrap();
        assert_eq!(k.take_zero(block, at, BLOCK), vec![(0, BLOCK / 2)], "the half given back unzeroed is not zero");
    }

    #[test]
    fn a_split_allocation_keeps_its_unknown_bytes_and_zeroed_mark_per_part() {
        let mut a = Allocation { memory: 1, offset: 0, size: 8 * PAGE, memory_type: 0, address: 0, window: 0x1000_0000, block: 0, unknown: vec![(PAGE, 2 * PAGE), (6 * PAGE, PAGE)], zeroed: false, aliasable: false, used_for: None };
        let mut rest = a.split(4 * PAGE).unwrap();
        assert_eq!(a.window, 0x1000_0000);
        assert_eq!(rest.window, 0x1000_0000 + (4 * PAGE) as usize);
        assert_eq!(a.unknown(), &[(PAGE, 2 * PAGE)]);
        assert_eq!(rest.unknown(), &[(2 * PAGE, PAGE)]);
        rest.zeroed();
        assert!(rest.zeroed && rest.unknown().is_empty() && !a.zeroed);
        // Made up above: neither is the heap's to take back.
        let _fake = [a, rest].map(std::mem::ManuallyDrop::new);
    }

    #[test]
    fn merge_adjacent_coalesces_contiguous_runs_and_unknown_spans() {
        let mut a = Allocation {
            memory: 7,
            offset: 0x10000,
            size: 4 * PAGE,
            memory_type: 0,
            address: 0,
            window: 0x2000_0000,
            block: 3,
            unknown: vec![(2 * PAGE, 2 * PAGE)],
            zeroed: false,
            aliasable: false,
            used_for: None,
        };
        let b = Allocation {
            memory: 7,
            offset: 0x10000 + 4 * PAGE,
            size: 4 * PAGE,
            memory_type: 0,
            address: 0,
            window: 0x2000_0000 + (4 * PAGE) as usize,
            block: 3,
            unknown: vec![(0, PAGE), (3 * PAGE, PAGE)],
            zeroed: false,
            aliasable: false,
            used_for: None,
        };
        assert!(a.can_merge_with(&b));
        a.merge_adjacent(b);
        assert_eq!(a.size, 8 * PAGE);
        assert_eq!(a.unknown(), &[(2 * PAGE, 3 * PAGE), (7 * PAGE, PAGE)]);
        assert!(!a.is_zeroed());
        let _fake = std::mem::ManuallyDrop::new(a);
    }

    #[test]
    fn fit_packed_chunk_prefers_large_contiguous_hole_for_multi_piece_request() {
        let (mut k, id) = one_block();
        let (_, a0) = k.fit(1 << 20, PAGE).unwrap();
        assert_eq!(a0, 0);
        let (_, a1) = k.fit(GIVE_PIECE, PAGE).unwrap();
        assert_eq!(a1, 1 << 20);
        k.put(id, 1 << 20, 1 << 20);
        let (_, at, chunk) = k.fit_packed_chunk(4 << 20, PIECE, PAGE, false).unwrap();
        assert_eq!(chunk, 4 << 20, "multi-piece chunk request should take 4 MiB contiguous span");
        assert!(at >= 3 << 20);
    }
}
