//! The feed sends changed 4-byte words in full so a CPU pointer cannot keep part of a card
//! counter, and a card byte in a word the CPU changed takes RAM's value. What it does not do:
//! a word the CPU rewrites with its last sent value can keep the card's; and what the card writes
//! never comes back to RAM.

use std::collections::{BTreeMap, HashMap, HashSet, btree_map::Entry};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

use super::ffi::*;

mod card;
mod shadows;
pub(crate) mod watch;

pub use card::{On, VkCopies};
use shadows::Shadows;
pub use watch::Dirty;

pub const PAGE: u64 = pengvin_linux::mem::PAGE as u64;

const MAX_REGIONS: usize = 4096;

const MAX_PAGE_RUNS: usize = 16;

/// Minimum contiguous all-zero run that uses `vkCmdFillBuffer` instead of the single
/// `vkCmdCopyBuffer` staging path, preventing scattered single-page fills (e.g. RADV SDMA).
const MIN_ZERO_FILL: u64 = 16 * PAGE;

const MAX_ZERO_FILL: u64 = 256 << 20;

const READ_CHUNK_PAGES: usize = 64;

const SAY: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub at: u64,
    pub end: u64,
    pub pool: u64,
    pub delta: u64,
}

impl View {
    fn offset(&self, at: u64) -> u64 {
        at.wrapping_add(self.delta)
    }
}

fn shared(views: &[View]) -> (u64, u64) {
    let shown = views.iter().map(|v| v.end - v.at).sum();
    let mut runs: Vec<(u64, u64, u64)> = views
        .iter()
        .map(|v| (v.pool, v.offset(v.at), v.offset(v.at) + (v.end - v.at)))
        .collect();
    runs.sort_unstable();
    let mut distinct = 0;
    let mut open: Option<(u64, u64, u64)> = None;
    for (pool, from, to) in runs {
        match &mut open {
            Some((p, _, end)) if *p == pool && from <= *end => *end = (*end).max(to),
            _ => {
                if let Some((_, f, e)) = open {
                    distinct += e - f;
                }
                open = Some((pool, from, to));
            }
        }
    }
    if let Some((_, f, e)) = open {
        distinct += e - f;
    }
    (shown, distinct)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Given(u64, u64),
    /// `[at, at + len)` is bound to the piece `[from, from + len)` holds: a page that takes
    /// `from`'s shadow is not sent whole over what the card wrote through `from`.
    Joined { at: u64, from: u64, len: u64 },
    Fresh(u64, u64),
    Taken(u64, u64),
}

pub trait Title {
    fn cpu_generation(&self) -> Option<(u64, u64)> {
        None
    }
    fn cpu(&self) -> Vec<View>;
    /// Equal `Some` generations must identify the same card views for this feed.
    /// `None` disables caching.
    fn card_generation(&self) -> Option<u64> {
        None
    }
    fn card(&self, at: u64, end: u64) -> Vec<View>;
    fn read(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult>;
    fn read_changed(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
        self.read(pool, offset, out)
    }
    /// For a pool range `[offset, end)`, returns `Some((is_hole, run_end))` where
    /// `[offset, run_end)` is either a sparse hole of guaranteed zeros (`is_hole = true`) or
    /// resident data (`is_hole = false`), or `None` if `pool` is no longer present.
    fn sparse_run(&self, _pool: u64, _offset: u64, end: u64) -> Option<(bool, u64)> {
        Some((false, end))
    }
    fn write_pool(&self, _pool: u64, _offset: u64, _bytes: &[u8]) -> Result<bool, VkResult> {
        Ok(false)
    }
    /// The card memory and offset in it that `page` is bound to, the same for every address that
    /// shares the piece.
    fn piece_of(&self, _page: u64) -> Option<(u64, u64)> {
        None
    }
    /// If `page` is bound to card memory, returns `(end, memory, delta)` where every address `a`
    /// in `[page, end)` maps to `(memory, a.wrapping_add(delta))`.
    fn piece_run(&self, page: u64) -> Option<(u64, u64, u64)> {
        let (memory, offset) = self.piece_of(page)?;
        Some((page.saturating_add(PAGE), memory, offset.wrapping_sub(page)))
    }
    /// Bytes of card memory bound to addresses when `card` was last published.
    fn piece_bytes(&self) -> u64 {
        0
    }
}

pub type Held<'a> = &'a dyn Fn(&mut dyn FnMut(&dyn Title));

pub type Lanes<'a> = &'a dyn Fn() -> Result<Vec<(VkSemaphore, u64)>, VkResult>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    Pages(Vec<u64>),
    All,
}

pub struct WatchRun {
    at: u64,
    end: u64,
    listed: Option<u64>,
}

impl WatchRun {
    pub fn range(&self) -> Range<u64> {
        self.at..self.end
    }

    fn new(at: u64, end: u64) -> Self {
        Self { at, end, listed: None }
    }
}

pub trait Watch {
    fn written(&mut self, run: &mut WatchRun) -> Written;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub from: u64,
    pub at: u64,
    pub len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendResult {
    Ok,
    Wait(VkSemaphore, u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flushed {
    Ready(Option<(VkSemaphore, u64)>),
    Wait(VkSemaphore, u64),
}

pub trait Copies {
    fn budget(&self) -> usize;

    fn send(
        &mut self,
        staged: &[u8],
        regions: &[Region],
        zeros: &[(u64, u64)],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<SendResult, VkResult>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Whole,
    Handoff,
    Announced,
    Changed {
        pool: u64,
        offset: u64,
        unwatched: bool,
    },
}

impl Kind {
    fn batched(self) -> bool {
        matches!(self, Self::Whole | Self::Handoff | Self::Changed { unwatched: true, .. })
    }
}

pub struct FeedSnapshot {
    pub shadowed: Vec<(u64, u64)>,
    pub held: Duration,
}

#[derive(Default)]
struct WholePages {
    leaves: BTreeMap<u64, u64>,
    len: usize,
}

impl WholePages {
    const SPAN: u64 = 64 * PAGE;

    fn leaf(page: u64) -> u64 {
        page - page % Self::SPAN
    }

    fn bit(page: u64) -> u64 {
        1 << (page % Self::SPAN / PAGE)
    }

    fn insert(&mut self, page: u64) {
        debug_assert!(page.is_multiple_of(PAGE));
        let mask = self.leaves.entry(Self::leaf(page)).or_default();
        let bit = Self::bit(page);
        self.len += usize::from(*mask & bit == 0);
        *mask |= bit;
    }

    fn remove(&mut self, page: u64) {
        if !page.is_multiple_of(PAGE) {
            return;
        }
        if let Entry::Occupied(mut leaf) = self.leaves.entry(Self::leaf(page)) {
            let bit = Self::bit(page);
            let mask = leaf.get_mut();
            self.len -= usize::from(*mask & bit != 0);
            *mask &= !bit;
            if *mask == 0 {
                leaf.remove();
            }
        }
    }

    fn contains(&self, page: u64) -> bool {
        page.is_multiple_of(PAGE)
            && self
                .leaves
                .get(&Self::leaf(page))
                .is_some_and(|mask| mask & Self::bit(page) != 0)
    }

    fn is_empty(&self) -> bool {
        self.leaves.is_empty()
    }

    fn over(&self, at: u64, end: u64) -> impl Iterator<Item = u64> + '_ {
        self.leaves
            .range(Self::leaf(at)..=Self::leaf(end))
            .flat_map(|(&base, &bits)| {
                let mut mask = bits;
                std::iter::from_fn(move || {
                    if mask == 0 {
                        return None;
                    }
                    let page = base + u64::from(mask.trailing_zeros()) * PAGE;
                    mask &= mask - 1;
                    Some(page)
                })
            })
            .filter(move |&page| at <= page && page < end)
    }
}

#[derive(Default)]
struct Pages {
    shadows: Shadows,
    claimed: Ranges,
    initialized: Ranges,
    announced: Ranges,
    whole: WholePages,
    carry: Marked,
    cpu_generation: Option<(u64, u64)>,
    views: Vec<View>,
    card_views: Option<(u64, Vec<View>)>,
    asks: Vec<(WatchRun, Range<usize>)>,
    counts: Counts,
    interval_unwatched_preads: u64,
    interval_unwatched_lookups: u64,
    interval_unwatched_subs: u64,
    interval_watch_flushes: u64,
    interval_watch_asks: u64,
    interval_watch: Duration,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Kinds {
    pub heap: u64,
    pub textures: u64,
    pub combined: u64,
    pub rest: u64,
}

impl Kinds {
    pub fn of(
        shadowed: &[(u64, u64)],
        heap: &[(u64, u64)],
        textures: &[(u64, u64)],
        combined: &[(u64, u64)],
    ) -> Self {
        let shadowed = page_runs(shadowed);
        let heap = overlap(&shadowed, &page_runs(heap));
        let textures = subtract(&overlap(&shadowed, &page_runs(textures)), &heap);
        let combined = subtract(
            &subtract(&overlap(&shadowed, &page_runs(combined)), &heap),
            &textures,
        );
        let in_heap = count(&heap);
        let in_textures = count(&textures);
        let in_combined = count(&combined);
        Self {
            heap: in_heap,
            textures: in_textures,
            combined: in_combined,
            rest: count(&shadowed) - in_heap - in_textures - in_combined,
        }
    }
}

#[derive(Default)]
struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    fn insert(&mut self, at: u64, end: u64) {
        if at >= end {
            return;
        }
        let first = self.0.partition_point(|&(_, to)| to < at);
        let last = first + self.0[first..].partition_point(|&(from, _)| from <= end);
        let mut range = (at, end);
        if first < last {
            range = (at.min(self.0[first].0), end.max(self.0[last - 1].1));
        }
        self.0.splice(first..last, [range]);
    }

    fn remove(&mut self, at: u64, end: u64) {
        if at >= end {
            return;
        }
        let first = self.0.partition_point(|&(_, to)| to <= at);
        let last = first + self.0[first..].partition_point(|&(from, _)| from < end);
        if first < last {
            let from = self.0[first].0;
            let to = self.0[last - 1].1;
            let left = (from < at).then_some((from, at));
            let right = (to > end).then_some((end, to));
            self.0.splice(first..last, left.into_iter().chain(right));
        }
    }

    fn over(&self, at: u64, end: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        let first = self.0.partition_point(|&(_, to)| to <= at);
        self.0[first..]
            .iter()
            .take_while(move |&&(from, _)| from < end)
            .map(move |&(from, to)| (from.max(at), to.min(end)))
    }

    fn contains(&self, at: u64) -> bool {
        let first = self.0.partition_point(|&(_, to)| to <= at);
        self.0.get(first).is_some_and(|&(from, _)| from <= at)
    }
}

fn page_runs(ranges: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut sorted: Vec<_> = ranges
        .iter()
        .filter_map(|&(at, end)| page_range(at, end))
        .collect();
    sorted.sort_unstable();
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for (at, end) in sorted {
        match runs.last_mut() {
            Some(last) if last.1 >= at => last.1 = last.1.max(end),
            _ => runs.push((at, end)),
        }
    }
    runs
}

fn page_range(at: u64, end: u64) -> Option<(u64, u64)> {
    (end > at).then_some((at & !(PAGE - 1), end.saturating_add(PAGE - 1) & !(PAGE - 1)))
}

fn overlap(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        let (at, end) = (a[i].0.max(b[j].0), a[i].1.min(b[j].1));
        if at < end {
            out.push((at, end));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn subtract(a: &[(u64, u64)], b: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut j = 0;
    for &(mut at, end) in a {
        while j < b.len() && b[j].1 <= at {
            j += 1;
        }
        while j < b.len() && b[j].0 < end {
            if b[j].0 > at {
                out.push((at, b[j].0));
            }
            at = b[j].1.max(at);
            if at >= end {
                break;
            }
            j += 1;
        }
        if at < end {
            out.push((at, end));
        }
    }
    out
}

fn count(runs: &[(u64, u64)]) -> u64 {
    runs.iter().map(|&(at, end)| (end - at) / PAGE).sum()
}

pub(crate) fn tell(when: &str) {
    if !pengvin_probe::ON && when != crate::AT_DEVICE_LOSS {
        return;
    }
    let Some(provider) =
        crate::d3d12x::backend::initialized().and_then(|vk| vk.ctx.title_provider().ok())
    else {
        return;
    };
    let Some(snap) = provider.feed_snapshot() else {
        return;
    };
    let heap = crate::um::asked_heap();
    let textures = crate::d3d12x::textures::source_memory();
    let combined = crate::um::asked_combined();
    let kinds = Kinds::of(&snap.shadowed, &heap, &textures, &combined);
    let mib = |pages: u64| (pages * PAGE) >> 20;
    let held_us = snap.held.as_micros() as u64;
    tracing::info!(
        when,
        shadow_mib = mib(kinds.heap + kinds.textures + kinds.combined + kinds.rest),
        heap_mib = mib(kinds.heap),
        textures_mib = mib(kinds.textures),
        combined_mib = mib(kinds.combined),
        rest_mib = mib(kinds.rest),
        held_us,
        "title memory: the feed's shadow by kind"
    );
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub copies: u64,
    pub whole: u64,
    pub compared: u64,
    pub bytes: u64,
    pub unwatched: u64,
    pub unwatched_preads: u64,
    pub unwatched_lookups: u64,
    pub unwatched_subs: u64,
    pub unread: u64,
}

// Page range and the start of its bytes in Batch::staged.
type Segment = (u64, u64, usize);

struct Shadow {
    page: u64,
    shows: (u64, u64),
    segments: Range<usize>,
}

#[derive(Default)]
struct Batch {
    staged: Vec<u8>,
    regions: Vec<Region>,
    zeros: Vec<(u64, u64)>,
    zero_bytes: u64,
    shadows: Vec<Shadow>,
    segments: Vec<Segment>,
    zero_shadows: Vec<(u64, u64)>,
    initialized: Vec<u64>,
    dropped: Vec<u64>,
    whole: u64,
    compared: u64,
    unwatched_preads: u64,
    unwatched_lookups: u64,
    unread: u64,
}

#[derive(Default)]
struct Scratch {
    batch: Batch,
    stage: StageScratch,
    read_buf: Vec<u8>,
    now: Vec<u8>,
}

#[derive(Default)]
struct Planned {
    card: Vec<View>,
    card_generation: Option<u64>,
    work: Vec<(u64, Kind)>,
    saw_unwatched: bool,
    unwatched_ranges: u64,
    unwatched_lookups: u64,
}

impl Planned {
    fn refresh_card(&mut self, title: &dyn Title) {
        // A bind can change both the view and its piece between batches.
        let generation = title.card_generation();
        if generation.is_none() || generation != self.card_generation {
            self.card = title.card(0, u64::MAX);
            self.card_generation = generation;
        }
    }
}

#[derive(Default)]
struct StageScratch {
    /// End of the current contiguous `Kind::Whole` run in `work`, cached across batches of one
    /// flush so multi-batch uploads do not re-scan remaining work.
    whole_run_end: u64,
    staged: HashMap<(u64, u64), Range<usize>>,
    staged_zeros: HashMap<u64, Ranges>,
    staged_nonzeros: HashMap<u64, Ranges>,
}

struct StagePage<'a> {
    view: &'a View,
    page: u64,
    kind: Kind,
    unwatched: bool,
    piece: Option<(u64, u64)>,
    runs: &'a [(u64, u64)],
}

struct StageOut<'a> {
    budget: usize,
    batch: &'a mut Batch,
    scratch: &'a mut StageScratch,
    saw_unwatched: &'a mut bool,
    read_unwatched_counted: &'a mut bool,
}

impl StageScratch {
    fn clear_batch(&mut self) {
        self.staged.clear();
        for ranges in self.staged_zeros.values_mut() {
            ranges.0.clear();
        }
        for ranges in self.staged_nonzeros.values_mut() {
            ranges.0.clear();
        }
    }

    fn has_zero_page(&self, memory: u64, offset: u64) -> bool {
        self.staged_zeros
            .get(&memory)
            .is_some_and(|ranges| ranges.contains(offset))
    }

    fn overlaps_any(&self, memory: u64, lo: u64, hi: u64) -> bool {
        self.staged_zeros
            .get(&memory)
            .is_some_and(|ranges| ranges.over(lo, hi).next().is_some())
            || self
                .staged_nonzeros
                .get(&memory)
                .is_some_and(|ranges| ranges.over(lo, hi).next().is_some())
    }

    fn record_zero(&mut self, memory: u64, lo: u64, hi: u64) {
        self.staged_zeros.entry(memory).or_default().insert(lo, hi);
    }

    fn record_nonzero(&mut self, memory: u64, offset: u64) {
        self.staged_nonzeros
            .entry(memory)
            .or_default()
            .insert(offset, offset + PAGE);
    }
}

impl Batch {
    fn clear(&mut self) {
        let Self {
            staged, regions, zeros, zero_bytes, shadows, segments, zero_shadows,
            initialized, dropped, whole, compared, unwatched_preads, unwatched_lookups, unread,
        } = self;
        staged.clear();
        regions.clear();
        zeros.clear();
        *zero_bytes = 0;
        shadows.clear();
        segments.clear();
        zero_shadows.clear();
        initialized.clear();
        dropped.clear();
        *whole = 0;
        *compared = 0;
        *unwatched_preads = 0;
        *unwatched_lookups = 0;
        *unread = 0;
    }

    fn has_card_work(&self) -> bool {
        !self.regions.is_empty() || !self.zeros.is_empty()
    }

    fn region_count(&self) -> usize {
        self.regions.len() + self.zeros.len()
    }

    fn extends_zero(&self, at: u64) -> bool {
        self.zeros
            .last()
            .is_some_and(|&(prev, len)| prev + len == at && len < MAX_ZERO_FILL)
    }

    /// Maximum zero-fill bytes that can be appended starting at `at` without exceeding
    /// `MAX_REGIONS` or the per-batch zero-fill cap (4x staging budget, minimum `MIN_ZERO_FILL`),
    /// bounding both single-submit size and `Shown` lock hold time on resident-zero runs.
    fn zero_room(&self, at: u64, budget: usize) -> u64 {
        let tail = self
            .zeros
            .last()
            .filter(|&&(prev, len)| prev + len == at && len < MAX_ZERO_FILL)
            .map_or(0, |&(_, len)| MAX_ZERO_FILL - len);
        let extra_slots = MAX_REGIONS.saturating_sub(self.region_count()) as u64;
        let region_room = tail.saturating_add(extra_slots.saturating_mul(MAX_ZERO_FILL));
        let cap = (budget as u64).saturating_mul(4).max(MIN_ZERO_FILL);
        let budget_room = cap.saturating_sub(self.zero_bytes);
        region_room.min(budget_room)
    }

    fn push_zero(&mut self, mut at: u64, mut len: u64) {
        self.zero_bytes = self.zero_bytes.saturating_add(len);
        while len > 0 {
            if let Some(last) = self.zeros.last_mut()
                && last.0 + last.1 == at
                && last.1 < MAX_ZERO_FILL
            {
                let add = len.min(MAX_ZERO_FILL - last.1);
                last.1 += add;
                at += add;
                len -= add;
                continue;
            }
            let chunk = len.min(MAX_ZERO_FILL);
            self.zeros.push((at, chunk));
            at += chunk;
            len -= chunk;
        }
    }

    fn push_zero_shadow(&mut self, at: u64, end: u64) {
        match self.zero_shadows.last_mut() {
            Some(last) if last.1 == at => last.1 = end,
            _ => self.zero_shadows.push((at, end)),
        }
    }

    fn push(&mut self, bytes: &[u8], at: u64) {
        let from = self.staged.len() as u64;
        let len = bytes.len() as u64;
        self.staged.extend_from_slice(bytes);
        match self.regions.last_mut() {
            Some(last) if last.from + last.len == from && last.at + last.len == at => {
                last.len += len
            }
            _ => self.regions.push(Region { from, at, len }),
        }
    }
}

fn pages(at: u64, end: u64) -> impl Iterator<Item = u64> {
    let first = at - at % PAGE;
    (first..end).step_by(PAGE as usize)
}

fn changed_capped(was: &[u8], now: &[u8], max_runs: Option<usize>, runs: &mut Vec<(u64, u64)>) {
    debug_assert_eq!(was.len(), now.len());
    runs.clear();
    #[cfg(target_arch = "x86_64")]
    if was.len() == PAGE as usize && now.len() == PAGE as usize && is_x86_feature_detected!("avx2")
    {
        // SAFETY: the CPU supports AVX2 and both inputs are complete pages.
        return unsafe { changed_page_avx2(was, now, max_runs, runs) };
    }

    let mut collapsed = false;
    let mut refine = |base: usize, old: &[u8], new: &[u8]| {
        for (i, (a, b)) in old.chunks(4).zip(new.chunks(4)).enumerate() {
            if a == b {
                continue;
            }
            let start = (base + i * 4) as u64;
            let end = start + b.len() as u64;
            if let Some(last) = runs.last_mut()
                && (collapsed || last.1 == start)
            {
                last.1 = end;
            } else if max_runs == Some(runs.len()) {
                runs.truncate(1);
                runs[0].1 = end;
                collapsed = true;
            } else {
                runs.push((start, end));
            }
        }
    };
    let (old, old_tail) = was.as_chunks::<32>();
    let (new, new_tail) = now.as_chunks::<32>();
    for (i, (a, b)) in old.iter().zip(new).enumerate() {
        if a != b {
            refine(i * 32, a, b);
        }
    }
    refine(new.len() * 32, old_tail, new_tail);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn changed_page_avx2(
    was: &[u8],
    now: &[u8],
    max_runs: Option<usize>,
    runs: &mut Vec<(u64, u64)>,
) {
    use std::arch::x86_64::{
        _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256, _mm256_movemask_ps,
    };

    let mut collapsed = false;
    let (old, _) = was.as_chunks::<128>();
    let (new, _) = now.as_chunks::<128>();
    for (i, (a, b)) in old.iter().zip(new).enumerate() {
        let mut equal = 0u32;
        for j in 0..4 {
            // SAFETY: each unaligned 32-byte load stays within its 128-byte chunk.
            let (x, y) = unsafe {
                (
                    _mm256_loadu_si256(a.as_ptr().add(j * 32).cast()),
                    _mm256_loadu_si256(b.as_ptr().add(j * 32).cast()),
                )
            };
            let lanes = _mm256_cmpeq_epi32(x, y);
            equal |= (_mm256_movemask_ps(_mm256_castsi256_ps(lanes)) as u32) << (j * 8);
        }

        let mut changed = !equal;
        let base = (i * 128) as u64;
        while changed != 0 {
            if collapsed {
                runs[0].1 = base + u64::from(32 - changed.leading_zeros()) * 4;
                break;
            }
            let first = changed.trailing_zeros();
            let last = first + (changed >> first).trailing_ones();
            let start = base + u64::from(first) * 4;
            let end = base + u64::from(last) * 4;
            if let Some(prev) = runs.last_mut()
                && prev.1 == start
            {
                prev.1 = end;
            } else if max_runs == Some(runs.len()) {
                runs.truncate(1);
                runs[0].1 = end;
                collapsed = true;
            } else {
                runs.push((start, end));
            }
            changed &= u32::MAX.unbounded_shl(last);
        }
    }
}

/// The pool offsets the CPU wrote since the last flush, by pool, each with whether it was found
/// without the watch.
type Marked = Vec<(u64, u64, bool)>;

/// The bytes of pages that may join an initialized piece, read before the CPU's writes are
/// scanned, with the pool page each shows.
type Baselines = HashMap<u64, ((u64, u64), Vec<u8>)>;

/// What a `Taken` earlier in a bind would wipe from the source of a later `Joined`, and the
/// sources the bind gives a new piece.
#[derive(Default)]
struct Kept {
    slots: HashMap<u64, u32>,
    initialized: HashSet<u64>,
    fresh: Ranges,
}

fn runs(views: &[View]) -> Vec<(u64, u64)> {
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for view in views {
        match runs.last_mut() {
            Some(last) if last.1 >= view.at => last.1 = last.1.max(view.end),
            _ => runs.push((view.at, view.end)),
        }
    }
    runs
}

fn read_view(card: &[View], page: u64) -> Option<View> {
    let i = card.partition_point(|view| view.end <= page);
    card.get(i).copied().filter(|view| view.at <= page)
}

impl Pages {
    fn changes(
        &mut self,
        changes: &[Change],
        title: &dyn Title,
        written: &Marked,
        baselines: &Baselines,
    ) {
        // Holds are kept to one bind, which ends with its `Given` entries, so an earlier bind's
        // `Taken` cannot lend a replaced pool's shadow to a later one.
        let mut start = 0;
        while start < changes.len() {
            let mut end = start;
            while end < changes.len() && !matches!(changes[end], Change::Given(..)) {
                end += 1;
            }
            while end < changes.len() && matches!(changes[end], Change::Given(..)) {
                end += 1;
            }
            self.change_batch(&changes[start..end], title, written, baselines);
            start = end;
        }
    }

    fn change_batch(
        &mut self,
        changes: &[Change],
        title: &dyn Title,
        written: &Marked,
        baselines: &Baselines,
    ) {
        // The piece still holds what was sent through a source its bind took away. A source the
        // bind gives a new piece lends nothing it holds by its `Joined`: an earlier `Joined` may
        // have given it its new piece's shadow, which the old piece's joiners must not take.
        let mut wiped = Ranges::default();
        let mut kept = Kept::default();
        for &change in changes {
            match change {
                Change::Taken(at, len) => {
                    wiped.insert(at, at.saturating_add(len));
                }
                Change::Joined { from, len, .. } => {
                    for src in (from..from + len).step_by(PAGE as usize) {
                        if kept.slots.contains_key(&src)
                            || kept.initialized.contains(&src)
                            || wiped.over(src, src + PAGE).next().is_none()
                        {
                            continue;
                        }
                        if let Some(slot) = self.shadows.hold(src) {
                            kept.slots.insert(src, slot);
                        } else if self.initialized.contains(src) {
                            kept.initialized.insert(src);
                        }
                    }
                }
                Change::Fresh(at, len) => kept.fresh.insert(at, at.saturating_add(len)),
                Change::Given(..) => {}
            }
        }
        for &change in changes {
            self.change(change, title, &kept, written, baselines);
        }
        for slot in kept.slots.into_values() {
            self.shadows.let_go(slot);
        }
    }

    fn change(
        &mut self,
        change: Change,
        title: &dyn Title,
        kept: &Kept,
        written: &Marked,
        baselines: &Baselines,
    ) {
        match change {
            Change::Given(at, len) => {
                for view in title.card(at, at.saturating_add(len)) {
                    for page in pages(view.at, view.end) {
                        if !self.shadows.contains(page) && !self.initialized.contains(page) {
                            self.whole.insert(page);
                        }
                    }
                }
            }
            Change::Joined { at, from, len } => {
                // A page another holder already gave a shadow keeps it, so a page bound to a piece
                // with several holders takes, slice by slice, the first that has one.
                for offset in (0..len).step_by(PAGE as usize) {
                    let (src, dst) = (from + offset, at + offset);
                    if self.shadows.contains(dst) || self.initialized.contains(dst) {
                        continue;
                    }
                    let fresh = kept.fresh.over(src, src + PAGE).next().is_some();
                    let slot = match kept.slots.get(&src) {
                        Some(&slot) => Some(slot),
                        None if fresh => None,
                        None => self.shadows.slot(src),
                    };
                    if let Some(slot) = slot {
                        self.shadows.adopt(dst, slot);
                        self.whole.remove(dst);
                    } else if kept.initialized.contains(&src)
                        || (!fresh && self.initialized.contains(src))
                    {
                        if self.claimed.contains(dst) {
                            self.initialized.insert(dst, dst + PAGE);
                            self.whole.remove(dst);
                        } else {
                            self.taken_as_sent(dst, written, baselines);
                        }
                    }
                }
            }
            Change::Fresh(at, len) => {
                let end = at.saturating_add(len);
                self.forget(at, end);
                for view in title.card(at, end) {
                    for page in pages(view.at, view.end) {
                        self.whole.insert(page);
                    }
                }
            }
            Change::Taken(at, len) => {
                let end = at.saturating_add(len);
                self.forget(at, end);
                self.announced.remove(at, end);
                let owed: Vec<u64> = self.whole.over(at, end).collect();
                for page in owed {
                    self.whole.remove(page);
                }
            }
        }
    }

    /// `page` joined a piece whose bytes the feed keeps no copy of: the pool's bytes read before
    /// the scan are taken as sent, so the CPU's later writes are compared with them. A write
    /// before the read is found by the scan, and such a page is left to be sent whole.
    fn taken_as_sent(&mut self, page: u64, written: &Marked, baselines: &Baselines) {
        let Some(((pool, offset), bytes)) = baselines.get(&page) else {
            return;
        };
        let pending = written
            .binary_search_by_key(&(*pool, *offset), |&(pool, offset, _)| (pool, offset))
            .is_ok();
        if pending || self.announced.over(page, page + PAGE).next().is_some() {
            return;
        }
        self.shadows.insert(page, (*pool, *offset), bytes);
        self.whole.remove(page);
    }

    fn baselines(&self, changes: &[Change], title: &dyn Title) -> Baselines {
        let mut read = Baselines::new();
        if self.initialized.0.is_empty() {
            return read;
        }
        // A page that keeps its copy through the changes takes no holder's.
        let mut cleared = Ranges::default();
        for &change in changes {
            if let Change::Fresh(at, len) | Change::Taken(at, len) = change {
                cleared.insert(at, at.saturating_add(len));
            }
        }
        let mut now = [0u8; PAGE as usize];
        for &change in changes {
            let Change::Joined { at, from, len } = change else {
                continue;
            };
            for offset in (0..len).step_by(PAGE as usize) {
                let (src, dst) = (from + offset, at + offset);
                if read.contains_key(&dst)
                    || ((self.shadows.contains(dst) || self.initialized.contains(dst))
                        && !cleared.contains(dst))
                    || self.claimed.contains(dst)
                    || !self.initialized.contains(src)
                {
                    continue;
                }
                let views = title.card(dst, dst + PAGE);
                let [view] = views.as_slice() else { continue };
                if view.at != dst || view.end != dst + PAGE {
                    continue;
                }
                if let Ok(true) = title.read(view.pool, view.offset(dst), &mut now) {
                    read.insert(dst, ((view.pool, view.offset(dst)), now.to_vec()));
                }
            }
        }
        read
    }

    fn forget(&mut self, at: u64, end: u64) {
        self.initialized.remove(at, end);
        let gone: Vec<u64> = self.shadows.over(at, end).collect();
        for page in gone {
            self.shadows.remove(page);
        }
    }

    fn watch_views(&self, views: Vec<View>) -> Vec<View> {
        if self.claimed.0.is_empty() {
            return views;
        }
        let mut kept = Vec::new();
        for mut view in views {
            for (at, end) in self.claimed.over(view.at, view.end) {
                if view.at < at {
                    kept.push(View { end: at, ..view });
                }
                view.at = end;
            }
            if view.at < view.end {
                kept.push(view);
            }
        }
        kept
    }

    fn written(&mut self, title: &dyn Title, watch: &mut dyn Watch) -> (Marked, bool, u64) {
        let mut found = std::mem::take(&mut self.carry);
        let mut saw_unwatched = found.iter().any(|&(_, _, unwatched)| unwatched);
        let mut unwatched_ranges = 0u64;
        let generation = title.cpu_generation();
        if generation.is_none() || generation != self.cpu_generation {
            self.views = self.watch_views(title.cpu());
            self.asks.clear();
            let mut next = 0;
            for (at, end) in runs(&self.views) {
                let first = next;
                while next < self.views.len() && self.views[next].at < end {
                    next += 1;
                }
                self.asks.push((WatchRun::new(at, end), first..next));
            }
            self.cpu_generation = generation;
        }
        if pengvin_probe::ON && !self.views.is_empty() {
            self.interval_watch_flushes += 1;
        }
        for (run, range) in &mut self.asks {
            let started = pengvin_probe::ON.then(Instant::now);
            let listed = watch.written(run);
            if let Some(started) = started {
                self.interval_watch += started.elapsed();
                self.interval_watch_asks += 1;
            }
            let views = &self.views[range.clone()];
            let mut mark = |view: &View, page: u64, unwatched: bool| {
                found.push((view.pool, view.offset(page), unwatched));
            };
            match listed {
                Written::All => {
                    saw_unwatched = true;
                    unwatched_ranges += 1;
                    for view in views {
                        pages(view.at, view.end).for_each(|page| mark(view, page, true));
                    }
                }
                Written::Pages(listed) => {
                    let mut views = views.iter().peekable();
                    for page in listed {
                        while views.next_if(|view| view.end <= page).is_some() {}
                        if let Some(view) = views.peek().filter(|view| view.at <= page) {
                            mark(view, page, false);
                        }
                    }
                }
            }
        }
        found.sort_unstable_by_key(|&(pool, offset, _)| (pool, offset));
        found.dedup_by(|a, b| {
            let same = (a.0, a.1) == (b.0, b.1);
            if same {
                b.2 |= a.2;
            }
            same
        });
        (found, saw_unwatched, unwatched_ranges)
    }

    fn patch_shadow(&mut self, page: u64, shows: (u64, u64), at: usize, wrote: &[u8]) {
        let mut bytes = self
            .shadows
            .get(page)
            .expect("a page with a copy")
            .to_vec();
        bytes[at..at + wrote.len()].copy_from_slice(wrote);
        self.shadows.insert(page, shows, &bytes);
    }

    fn take_card_views(&mut self, generation: Option<u64>) -> Option<Vec<View>> {
        self.card_views
            .take()
            .filter(|(cached, _)| Some(*cached) == generation)
            .map(|(_, views)| views)
    }

    fn card_wrote(&mut self, title: &dyn Title, view: View, from: u64, src: &[u8]) {
        let to = from + src.len() as u64;
        let generation = title.card_generation();
        let mut card = self.take_card_views(generation);
        let mut page = from - from % PAGE;
        while page < to {
            let (lo, hi) = (from.max(page), to.min(page + PAGE));
            let wrote = &src[(lo - from) as usize..(hi - from) as usize];
            let shows = (view.pool, view.offset(page));
            // `stage` compares a page only through its first view (`view.at <= page`), so patch a
            // copy only when that read view shows `(view.pool, view.offset(page))`.
            if self.shadows.contains(page) {
                let matches_read = view.at <= page
                    || read_view(card.get_or_insert_with(|| title.card(0, u64::MAX)), page)
                        .is_some_and(|first| (first.pool, first.offset(page)) == shows);
                if matches_read {
                    self.patch_shadow(page, shows, (lo - page) as usize, wrote);
                }
            }
            if let Some(piece) = title.piece_of(page) {
                let card = card.get_or_insert_with(|| title.card(0, u64::MAX));
                for other in card.iter().filter(|other| other.pool == view.pool) {
                    let alias = shows.1.wrapping_sub(other.delta);
                    let Some(alias_hi) = alias.checked_add(hi - page) else {
                        continue;
                    };
                    let alias_lo = alias + (lo - page);
                    let clip_lo = alias_lo.max(other.at);
                    let clip_hi = alias_hi.min(other.end);
                    if alias != page
                        && alias.is_multiple_of(PAGE)
                        && clip_lo < clip_hi
                        && self.shadows.contains(alias)
                        && read_view(card, alias)
                            .is_some_and(|first| (first.pool, first.offset(alias)) == shows)
                        && title.piece_of(alias) == Some(piece)
                    {
                        let start = (clip_lo - alias_lo) as usize;
                        let end = (clip_hi - alias_lo) as usize;
                        self.patch_shadow(
                            alias,
                            shows,
                            (clip_lo - alias) as usize,
                            &wrote[start..end],
                        );
                    }
                }
            }
            page += PAGE;
        }
        self.card_views = generation.zip(card);
    }

    /// A page joining a piece is read before the CPU's writes are scanned, and the changes run
    /// after: a write lands in the scan, which leaves the page whole, or after the read, where
    /// the next scan finds it different from what was taken as sent.
    fn work(&mut self, changes: &[Change], title: &dyn Title, watch: &mut dyn Watch) -> Planned {
        let baselines = self.baselines(changes, title);
        let (mut written, saw_unwatched, unwatched_ranges) = self.written(title, watch);
        self.changes(changes, title, &written, &baselines);
        let mut work = Vec::with_capacity(self.whole.len);
        work.extend(self.whole.over(0, u64::MAX).map(|page| (page, Kind::Whole)));
        for &(at, end) in &self.claimed.0 {
            work.extend(self.shadows.over(at, end).map(|page| (page, Kind::Handoff)));
        }
        let card_generation = title.card_generation();
        let card_views = self
            .take_card_views(card_generation)
            .unwrap_or_else(|| title.card(0, u64::MAX));
        let unwatched_lookups = u64::from(saw_unwatched);
        let key = |&(pool, offset, _): &(u64, u64, bool)| (pool, offset);
        let sparse = written.len() < card_views.len();
        let mut lower = (0, 0);
        let mut upper = (0, 0);
        for view in &card_views {
            let from = view.offset(view.at);
            let end = from + (view.end - view.at);
            // A miss leaves a clean gap between dirty keys. Views can revisit it in any order.
            if sparse && (view.pool, from) > lower && (view.pool, end) <= upper {
                continue;
            }
            let first = written.partition_point(|mark| key(mark) < (view.pool, from));
            if sparse
                && written
                    .get(first)
                    .is_none_or(|mark| key(mark) >= (view.pool, end))
            {
                lower = written[..first].last().map_or((0, 0), key);
                upper = written.get(first).map_or((u64::MAX, u64::MAX), key);
                continue;
            }
            for &(pool, offset, unwatched) in &written[first..] {
                if pool != view.pool || offset >= end {
                    break;
                }
                let page = offset.wrapping_sub(view.delta);
                if self.shadows.contains(page)
                    && !self.whole.contains(page)
                    && !self.claimed.contains(page)
                {
                    work.push((
                        page,
                        Kind::Changed {
                            pool,
                            offset,
                            unwatched,
                        },
                    ));
                }
            }
        }
        written.clear();
        self.carry = written;
        if !self.announced.0.is_empty() {
            self.announced = Ranges(overlap(&self.announced.0, &runs(&card_views)));
            for (at, end) in page_runs(&self.announced.0) {
                work.extend(pages(at, end).map(|page| (page, Kind::Announced)));
            }
        }
        work.sort_unstable_by_key(|&(page, kind)| (page, matches!(kind, Kind::Announced)));
        work.dedup_by_key(|&mut (page, _)| page);
        Planned {
            card: card_views,
            card_generation,
            work,
            saw_unwatched,
            unwatched_ranges,
            unwatched_lookups,
        }
    }

    fn read_announced(
        &self,
        title: &dyn Title,
        view: &View,
        page: u64,
        now: &mut [u8],
    ) -> Result<Option<Ranges>, VkResult> {
        let mut runs = Vec::new();
        for (at, end) in self.announced.over(page, page + PAGE) {
            let (start, stop) = (at - page, end - page);
            if !title.read(
                view.pool,
                view.offset(at),
                &mut now[start as usize..stop as usize],
            )? {
                return Ok(None);
            }
            runs.push((start, stop));
        }
        Ok(Some(Ranges(runs)))
    }

    fn diff_page<'a>(
        &self,
        page: u64,
        kind: Kind,
        now: &[u8],
        runs: &'a mut Ranges,
    ) -> &'a [(u64, u64)] {
        if matches!(kind, Kind::Whole) {
            return &[(0, PAGE)];
        }
        let was = self
            .shadows
            .get(page)
            .expect("a compared page has a shadow");
        let max_runs = matches!(kind, Kind::Changed { .. }).then_some(MAX_PAGE_RUNS);
        changed_capped(was, now, max_runs, &mut runs.0);
        if !self.announced.0.is_empty() {
            for (at, end) in self.announced.over(page, page + PAGE) {
                runs.insert(at - page, end - page);
            }
        }
        &runs.0
    }

    fn stage(
        &mut self,
        title: &dyn Title,
        planned: &mut Planned,
        mut next: usize,
        budget: usize,
        buffers: &mut Scratch,
    ) -> Result<usize, VkResult> {
        let Scratch { batch, stage: scratch, read_buf, now: page_copy } = buffers;
        let Some(&(first_page, _)) = planned.work.get(next) else {
            return Ok(next);
        };
        planned.refresh_card(title);
        let work = &planned.work;
        let first = planned.card.partition_point(|view| view.end <= first_page);
        let mut views = planned.card[first..].iter().copied().peekable();
        let mut saw_unwatched = false;
        // Two regions of one copy must not write the same card bytes, so a run already staged
        // through another address of the same piece is not staged again. That address's copy
        // takes the staged bytes, which a CPU write between the two reads may have changed.
        scratch.clear_batch();
        let mut diff = Ranges::default();
        let mut read_pool = 0u64;
        let mut read_delta = 0u64;
        let mut read_base = 0u64;
        let mut read_pages = 0usize;
        let mut read_unwatched_counted = false;
        let mut sparse_pool = 0u64;
        let mut sparse_start = 0u64;
        let mut sparse_end = 0u64;
        let mut sparse_is_hole = false;
        let mut piece_run = None;
        while let Some(&(page, kind)) = work.get(next) {
            let unwatched = matches!(
                kind,
                Kind::Changed {
                    unwatched: true,
                    ..
                }
            );
            while views.next_if(|view| view.end <= page).is_some() {}
            let Some(&view) = views.peek().filter(|view| view.at <= page) else {
                saw_unwatched |= unwatched;
                batch.dropped.push(page);
                next += 1;
                continue;
            };

            // Fast path for contiguous `Kind::Whole` sparse memfd holes: skip `pread` and emit
            // coalesced GPU zero-fills for runs >= `MIN_ZERO_FILL` (or extending an active fill).
            // `scratch.whole_run_end` persists across batches so multi-batch flushes stay O(N).
            if matches!(kind, Kind::Whole) {
                if page >= scratch.whole_run_end {
                    let mut whole_count = 1usize;
                    while let Some(&(p, k)) = work.get(next + whole_count) {
                        if matches!(k, Kind::Whole) && p == page + (whole_count as u64) * PAGE {
                            whole_count += 1;
                        } else {
                            break;
                        }
                    }
                    scratch.whole_run_end = page + (whole_count as u64) * PAGE;
                }
                let view_whole_end = scratch.whole_run_end.min(view.end);
                let pool_off = view.offset(page);
                let run_info = if sparse_pool == view.pool
                    && pool_off >= sparse_start
                    && pool_off < sparse_end
                {
                    Some((sparse_is_hole, sparse_end))
                } else {
                    let span_end = pool_off + (view_whole_end - page);
                    match title.sparse_run(view.pool, pool_off, span_end) {
                        None => None,
                        Some((is_hole, run_end)) => {
                            sparse_pool = view.pool;
                            sparse_start = pool_off;
                            sparse_end = run_end;
                            sparse_is_hole = is_hole;
                            Some((is_hole, run_end))
                        }
                    }
                };
                if let Some((true, hole_pool_end)) = run_info
                    && hole_pool_end.saturating_sub(pool_off) >= PAGE
                {
                    let hole_pages = (hole_pool_end - pool_off) / PAGE;
                    let mut chunk_end = (page + hole_pages * PAGE)
                        .min(view_whole_end)
                        .min(page.saturating_add(MAX_ZERO_FILL));
                    let claimed_here = self.claimed.contains(page);
                    if claimed_here {
                        if let Some((_, end)) = self.claimed.over(page, chunk_end).next() {
                            chunk_end = chunk_end.min(end);
                        }
                    } else if let Some((at, _)) = self.claimed.over(page, chunk_end).next() {
                        chunk_end = chunk_end.min(at);
                    }
                    // Round down to whole pages in case a claimed boundary or end was unaligned.
                    chunk_end = page + ((chunk_end - page) / PAGE) * PAGE;
                    let piece_info = title.piece_run(page);
                    let mut try_fill = false;
                    let mut fill_piece: Option<(u64, u64, u64)> = None;
                    match piece_info {
                        None => {
                            // Unbound piece: only fill if this extends an active fill or reaches
                            // `MIN_ZERO_FILL` (not possible for a single unbound page unless
                            // extending an active fill).
                            if batch.extends_zero(page) {
                                chunk_end = page + PAGE;
                                try_fill = true;
                            }
                        }
                        Some((piece_end, mem, delta)) => {
                            chunk_end = page + ((chunk_end.min(piece_end) - page) / PAGE) * PAGE;
                            let run_len = chunk_end - page;
                            let piece_lo = page.wrapping_add(delta);
                            let piece_hi = piece_lo.wrapping_add(run_len);
                            if scratch.has_zero_page(mem, piece_lo) {
                                batch.whole += 1;
                                if claimed_here {
                                    batch.initialized.push(page);
                                } else {
                                    batch.push_zero_shadow(page, page + PAGE);
                                }
                                next += 1;
                                continue;
                            }
                            if run_len >= PAGE
                                && (run_len >= MIN_ZERO_FILL || batch.extends_zero(page))
                                && !scratch.overlaps_any(mem, piece_lo, piece_hi)
                            {
                                try_fill = true;
                                fill_piece = Some((mem, piece_lo, piece_hi));
                            }
                        }
                    }
                    if try_fill {
                        let room = (batch.zero_room(page, budget) / PAGE) * PAGE;
                        if room == 0 {
                            if batch.has_card_work() {
                                break;
                            }
                        } else {
                            let fill_len = (chunk_end - page).min(room);
                            if fill_len >= MIN_ZERO_FILL || batch.extends_zero(page) {
                                let fill_end = page + fill_len;
                                if let Some((mem, piece_lo, _)) = fill_piece {
                                    scratch.record_zero(mem, piece_lo, piece_lo + fill_len);
                                }
                                batch.push_zero(page, fill_len);
                                let count = fill_len / PAGE;
                                batch.whole += count;
                                if claimed_here {
                                    batch.initialized.extend(pages(page, fill_end));
                                } else {
                                    batch.push_zero_shadow(page, fill_end);
                                }
                                next += count as usize;
                                continue;
                            } else if batch.has_card_work() {
                                break;
                            }
                        }
                    }
                    // Small (< MIN_ZERO_FILL) hole or alias overlap: stage zero bytes through the
                    // normal single `vkCmdCopyBuffer` path without calling `title.read`.
                    let piece = piece_info.map(|(_, mem, delta)| (mem, page.wrapping_add(delta)));
                    page_copy.fill(0);
                    let mut no_read_counted = false;
                    let mut out = StageOut {
                        budget,
                        batch,
                        scratch,
                        saw_unwatched: &mut saw_unwatched,
                        read_unwatched_counted: &mut no_read_counted,
                    };
                    if !self.stage_one(
                        StagePage {
                            view: &view,
                            page,
                            kind,
                            unwatched,
                            piece,
                            runs: &[(0, PAGE)],
                        },
                        page_copy,
                        &mut out,
                    ) {
                        break;
                    }
                    next += 1;
                    continue;
                }
            }

            if piece_run.is_none_or(|(end, _, _)| page >= end) {
                piece_run = title.piece_run(page);
            }
            let piece = piece_run.map(|(_, mem, delta)| (mem, page.wrapping_add(delta)));

            if !kind.batched() {
                let announced;
                let runs = if matches!(kind, Kind::Announced) {
                    announced = self.read_announced(title, &view, page, page_copy)?;
                    announced.as_ref().map(|runs| runs.0.as_slice())
                } else {
                    title.read_changed(view.pool, view.offset(page), page_copy)?
                        .then(|| self.diff_page(page, kind, page_copy, &mut diff))
                };
                let Some(runs) = runs else {
                    batch.unread += 1;
                    batch.dropped.push(page);
                    next += 1;
                    continue;
                };
                let mut out = StageOut {
                    budget,
                    batch,
                    scratch,
                    saw_unwatched: &mut saw_unwatched,
                    read_unwatched_counted: &mut read_unwatched_counted,
                };
                if !self.stage_one(
                    StagePage {
                        view: &view,
                        page,
                        kind,
                        unwatched,
                        piece,
                        runs,
                    },
                    page_copy,
                    &mut out,
                ) {
                    break;
                }
                next += 1;
                continue;
            }

            // Batched contiguous `title.read` into `read_buf`.
            let in_cache = read_pages > 0
                && view.pool == read_pool
                && view.delta == read_delta
                && page >= read_base
                && page < read_base + (read_pages as u64) * PAGE;
            if !in_cache {
                let mut run = 1usize;
                while run < READ_CHUNK_PAGES {
                    let Some(&(p, k)) = work.get(next + run) else {
                        break;
                    };
                    if p != page + (run as u64) * PAGE
                        || !k.batched()
                        || p + PAGE > view.end
                    {
                        break;
                    }
                    if matches!(k, Kind::Whole)
                        && sparse_pool == view.pool
                        && !sparse_is_hole
                        && view.offset(p) >= sparse_end
                    {
                        break;
                    }
                    if matches!(k, Kind::Whole)
                        && sparse_pool == view.pool
                        && sparse_is_hole
                        && view.offset(p) >= sparse_start
                        && view.offset(p) < sparse_end
                    {
                        break;
                    }
                    run += 1;
                }
                let need = run * PAGE as usize;
                if read_buf.len() < need {
                    read_buf.resize(need, 0);
                }
                read_unwatched_counted = false;
                if title.read(view.pool, view.offset(page), &mut read_buf[..need])? {
                    read_pool = view.pool;
                    read_delta = view.delta;
                    read_base = page;
                    read_pages = run;
                    if unwatched {
                        saw_unwatched = true;
                        read_unwatched_counted = true;
                        batch.unwatched_preads += 1;
                    }
                } else if run > 1
                    && title.read(
                        view.pool,
                        view.offset(page),
                        &mut read_buf[..PAGE as usize],
                    )?
                {
                    read_pool = view.pool;
                    read_delta = view.delta;
                    read_base = page;
                    read_pages = 1;
                    if unwatched {
                        saw_unwatched = true;
                        read_unwatched_counted = true;
                        batch.unwatched_preads += 1;
                    }
                } else {
                    read_pages = 0;
                    if unwatched {
                        saw_unwatched = true;
                        batch.unwatched_preads += 1;
                    }
                    batch.unread += 1;
                    batch.dropped.push(page);
                    next += 1;
                    continue;
                }
            }
            let buf_at = (page - read_base) as usize;
            let now_slice = &read_buf[buf_at..buf_at + PAGE as usize];

            // Resident all-zero `Kind::Whole` run: emit GPU zero-fill only when extending an
            // active fill or covering >= `MIN_ZERO_FILL` contiguous all-zero pages, so scattered
            // single zero pages stay on the single `vkCmdCopyBuffer` path.
            if matches!(kind, Kind::Whole) && shadows::zero(now_slice) {
                let has_nonzero_alias = piece.is_some_and(|p| scratch.staged.contains_key(&p));
                if !has_nonzero_alias {
                    if piece.is_some_and(|(mem, off)| scratch.has_zero_page(mem, off)) {
                        batch.whole += 1;
                        if self.claimed.contains(page) {
                            batch.initialized.push(page);
                        } else {
                            batch.push_zero_shadow(page, page + PAGE);
                        }
                        next += 1;
                        continue;
                    }
                    let mut use_fill = batch.extends_zero(page);
                    if !use_fill {
                        let min_pages = (MIN_ZERO_FILL / PAGE) as usize;
                        let avail = read_pages - ((page - read_base) / PAGE) as usize;
                        if avail >= min_pages {
                            let mut contiguous = 1usize;
                            while contiguous < min_pages {
                                let Some(&(p, Kind::Whole)) = work.get(next + contiguous) else {
                                    break;
                                };
                                if p != page + (contiguous as u64) * PAGE {
                                    break;
                                }
                                let off = buf_at + contiguous * PAGE as usize;
                                if !shadows::zero(&read_buf[off..off + PAGE as usize]) {
                                    break;
                                }
                                if let Some(look_piece) = title.piece_of(p)
                                    && (scratch.staged.contains_key(&look_piece)
                                        || scratch.has_zero_page(look_piece.0, look_piece.1))
                                {
                                    break;
                                }
                                contiguous += 1;
                            }
                            use_fill = contiguous >= min_pages;
                        }
                    }
                    if use_fill {
                        let room = (batch.zero_room(page, budget) / PAGE) * PAGE;
                        if room == 0 && batch.has_card_work() {
                            break;
                        }
                        if room >= PAGE {
                            if let Some((mem, off)) = piece {
                                scratch.record_zero(mem, off, off + PAGE);
                            }
                            batch.push_zero(page, PAGE);
                            batch.whole += 1;
                            if self.claimed.contains(page) {
                                batch.initialized.push(page);
                            } else {
                                batch.push_zero_shadow(page, page + PAGE);
                            }
                            next += 1;
                            continue;
                        }
                    }
                }
            }

            let runs = self.diff_page(page, kind, now_slice, &mut diff);
            let mut out = StageOut {
                budget,
                batch,
                scratch,
                saw_unwatched: &mut saw_unwatched,
                read_unwatched_counted: &mut read_unwatched_counted,
            };
            if !self.stage_one(
                StagePage {
                    view: &view,
                    page,
                    kind,
                    unwatched,
                    piece,
                    runs,
                },
                now_slice,
                &mut out,
            ) {
                break;
            }
            next += 1;
        }
        if saw_unwatched {
            batch.unwatched_lookups += 1;
        }
        Ok(next)
    }

    fn stage_one(&self, input: StagePage<'_>, now: &[u8], out: &mut StageOut<'_>) -> bool {
        let StagePage {
            view,
            page,
            kind,
            unwatched,
            piece,
            runs,
        } = input;
        let keep_shadow = || !matches!(kind, Kind::Announced) || self.shadows.contains(page);
        if piece.is_some_and(|(mem, off)| out.scratch.has_zero_page(mem, off)) {
            if unwatched {
                *out.saw_unwatched = true;
                if !*out.read_unwatched_counted {
                    *out.read_unwatched_counted = true;
                    out.batch.unwatched_preads += 1;
                }
            }
            match kind {
                Kind::Whole => out.batch.whole += 1,
                Kind::Changed { .. } | Kind::Handoff => out.batch.compared += 1,
                Kind::Announced => {}
            }
            if matches!(kind, Kind::Handoff)
                || (matches!(kind, Kind::Whole) && self.claimed.contains(page))
            {
                out.batch.initialized.push(page);
            } else if keep_shadow() {
                out.batch.push_zero_shadow(page, page + PAGE);
            }
            return true;
        }
        let before = piece.and_then(|p| out.scratch.staged.get(&p));
        let remaining;
        let send = match before {
            Some(before) => {
                let mut prev: Vec<_> = out.batch.segments[before.clone()]
                    .iter()
                    .map(|&(start, end, _)| (start, end))
                    .collect();
                prev.sort_unstable();
                remaining = subtract(runs, &prev);
                remaining.as_slice()
            }
            None => runs,
        };
        let bytes: usize = send
            .iter()
            .map(|&(start, end)| (end - start) as usize)
            .sum();
        if unwatched {
            *out.saw_unwatched = true;
            if !*out.read_unwatched_counted {
                *out.read_unwatched_counted = true;
                out.batch.unwatched_preads += 1;
            }
        }
        if out.batch.has_card_work()
            && (out.batch.staged.len() + bytes > out.budget
                || out.batch.region_count() + send.len() > MAX_REGIONS)
        {
            return false;
        }
        match kind {
            Kind::Whole => out.batch.whole += 1,
            Kind::Changed { .. } | Kind::Handoff => out.batch.compared += 1,
            Kind::Announced => {}
        }
        let segments = if send.is_empty() {
            before.cloned().unwrap_or(0..0)
        } else {
            let first = out.batch.segments.len();
            if let Some(before) = before {
                out.batch.segments.extend_from_within(before.clone());
            }
            for &(start, end) in send {
                out.batch.segments.push((start, end, out.batch.staged.len()));
                out.batch.push(&now[start as usize..end as usize], page + start);
            }
            let segments = first..out.batch.segments.len();
            if let Some((mem, off)) = piece {
                // A later sparse fill can alias any copy. Its page stays in whole until sent().
                if !self.whole.is_empty() {
                    out.scratch.record_nonzero(mem, off);
                }
                out.scratch.staged.insert((mem, off), segments.clone());
            }
            segments
        };
        if matches!(kind, Kind::Handoff)
            || (matches!(kind, Kind::Whole) && self.claimed.contains(page))
        {
            out.batch.initialized.push(page);
        } else if !segments.is_empty() && keep_shadow() {
            out.batch.shadows.push(Shadow {
                page,
                shows: (view.pool, view.offset(page)),
                segments,
            });
        }
        true
    }

    fn sent(&mut self, batch: &mut Batch) {
        self.counts.whole += batch.whole;
        self.counts.unread += batch.unread;
        self.counts.compared += batch.compared;
        self.counts.bytes += batch.staged.len() as u64;
        self.counts.unwatched_preads += batch.unwatched_preads;
        self.interval_unwatched_preads += batch.unwatched_preads;
        self.counts.unwatched_lookups += batch.unwatched_lookups;
        self.interval_unwatched_lookups += batch.unwatched_lookups;
        let mut had_whole = !self.whole.is_empty();
        for page in batch.dropped.drain(..) {
            if had_whole {
                self.whole.remove(page);
            }
            if self.claimed.contains(page) {
                self.shadows.remove(page);
            }
        }
        for page in batch.initialized.drain(..) {
            if had_whole {
                self.whole.remove(page);
            }
            self.shadows.remove(page);
            self.initialized.insert(page, page + PAGE);
        }
        for (at, end) in batch.zero_shadows.drain(..) {
            if had_whole {
                for page in pages(at, end) {
                    self.whole.remove(page);
                }
                had_whole = !self.whole.is_empty();
            }
            for page in pages(at, end) {
                self.shadows.insert_zero(page);
            }
        }
        for shadow in batch.shadows.drain(..) {
            if had_whole {
                self.whole.remove(shadow.page);
            }
            self.shadows.patch(
                shadow.page,
                shadow.shows,
                &batch.segments[shadow.segments],
                &batch.staged,
            );
        }
    }

    fn say(
        &mut self,
        sub_preads: u64,
        sub_lookups: u64,
        (shown, distinct, pieces): (u64, u64, u64),
    ) {
        let c = self.counts;
        let interval_preads = std::mem::take(&mut self.interval_unwatched_preads);
        let interval_lookups = std::mem::take(&mut self.interval_unwatched_lookups);
        let interval_subs = std::mem::take(&mut self.interval_unwatched_subs);
        let watch_flushes = std::mem::take(&mut self.interval_watch_flushes);
        let watch_asks = std::mem::take(&mut self.interval_watch_asks);
        let watch_elapsed = std::mem::take(&mut self.interval_watch);
        tracing::info!(
            shadow_mib = (self.shadows.len() as u64 * PAGE) >> 20,
            shadow_held_mib = self.shadows.held() >> 20,
            shadow_zero_mib = self.shadows.zeros() >> 20,
            shadow_chunks_mib = self.shadows.chunks_held() >> 20,
            card_shown_mib = shown >> 20,
            card_distinct_mib = distinct >> 20,
            card_pieces_mib = pieces >> 20,
            owed_pages = self.whole.len,
            copies = c.copies,
            sent_mib = c.bytes >> 20,
            whole_pages = c.whole,
            compared_pages = c.compared,
            unwatched = c.unwatched,
            unwatched_preads = c.unwatched_preads,
            unwatched_lookups = c.unwatched_lookups,
            unwatched_preads_sub = sub_preads,
            unwatched_lookups_sub = sub_lookups,
            unwatched_preads_10s = interval_preads,
            unwatched_lookups_10s = interval_lookups,
            unwatched_subs_10s = interval_subs,
            unread_pages = c.unread,
            watch_flushes_10s = watch_flushes,
            watch_asks_10s = watch_asks,
            watch_ms_10s = watch_elapsed.as_secs_f64() * 1000.0,
            "title memory: the feed"
        );
    }

    fn unsent(&mut self, work: &[(u64, Kind)]) {
        self.announced.remove(0, work[0].0);
        for &(_, kind) in work {
            if let Kind::Changed {
                pool,
                offset,
                unwatched,
            } = kind
            {
                self.carry.push((pool, offset, unwatched));
            }
        }
    }
}

struct Inner<C, W> {
    copies: C,
    watch: W,
    pages: Pages,
    scratch: Scratch,
    value: u64,
    said: Option<Instant>,
}

pub struct Feed<C: Copies = VkCopies, W: Watch = Dirty> {
    clock: VkSemaphore,
    last: Arc<AtomicU64>,
    inner: Mutex<Inner<C, W>>,
    announced: Mutex<Ranges>,
}

#[derive(Clone)]
pub(super) struct Point {
    clock: VkSemaphore,
    last: Arc<AtomicU64>,
}

impl Point {
    pub fn wait(&self) -> Option<(VkSemaphore, u64)> {
        let value = self.last.load(Ordering::Acquire);
        (value != 0).then_some((self.clock, value))
    }
}

impl<C: Copies, W: Watch> Feed<C, W> {
    pub fn new(copies: C, watch: W, clock: VkSemaphore) -> Self {
        assert!(copies.budget() >= PAGE as usize, "a copy holds a page");
        Self {
            clock,
            last: Arc::new(AtomicU64::new(0)),
            announced: Mutex::default(),
            inner: Mutex::new(Inner {
                copies,
                watch,
                pages: Pages::default(),
                scratch: Scratch {
                    now: vec![0; PAGE as usize],
                    ..Scratch::default()
                },
                value: 0,
                said: None,
            }),
        }
    }

    fn inner(&self) -> pengvin_probe::MutexGuard<'_, Inner<C, W>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn claim(&self, at: u64, end: u64) {
        assert!(at.is_multiple_of(PAGE) && end.is_multiple_of(PAGE));
        let mut inner = self.inner();
        inner.pages.claimed.insert(at, end);
        inner.pages.cpu_generation = None;
    }

    pub fn card_wrote(&self, at: u64, bytes: &[u8], held: Held<'_>) -> Result<u64, VkResult> {
        let end = at.saturating_add(bytes.len() as u64);
        let mut inner = self.inner();
        let pages = &mut inner.pages;
        let mut stored = 0;
        let mut result = Ok(());
        held(&mut |title| {
            for view in title.card(at, end) {
                let (from, to) = (view.at.max(at), view.end.min(end));
                if from >= to {
                    continue;
                }
                let src = &bytes[(from - at) as usize..(to - at) as usize];
                match title.write_pool(view.pool, view.offset(from), src) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        result = Err(error);
                        return;
                    }
                }
                stored += to - from;
                pages.card_wrote(title, view, from, src);
            }
        });
        result.map(|()| stored)
    }

    pub fn announce(&self, at: u64, end: u64) {
        self.announced
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(at, end);
    }

    pub(super) fn point(&self) -> Point {
        Point {
            clock: self.clock,
            last: self.last.clone(),
        }
    }

    pub fn wait(&self) -> Option<(VkSemaphore, u64)> {
        match self.last.load(Ordering::Acquire) {
            0 => None,
            value => Some((self.clock, value)),
        }
    }

    pub fn flush(
        &self,
        changes: &dyn Fn() -> (Vec<Change>, Option<(VkSemaphore, u64)>),
        lanes: Lanes<'_>,
        held: Held<'_>,
    ) -> Result<Flushed, VkResult> {
        let _flushing = pengvin_probe::span!("feed: title memory goes to the card");
        let mut inner = self.inner();
        let (changes, bind) = changes();
        let announced =
            std::mem::take(&mut *self.announced.lock().unwrap_or_else(|e| e.into_inner()));
        let Inner {
            copies,
            watch,
            pages,
            scratch,
            value,
            said,
        } = &mut *inner;
        let retry = std::mem::replace(&mut pages.announced, announced);
        for (at, end) in retry.0 {
            pages.announced.insert(at, end);
        }
        let mut planned = Planned::default();
        let mut sub_unwatched_preads = 0u64;
        let mut sub_unwatched_lookups = 0u64;
        {
            let _working = pengvin_probe::span!("feed: the pages owed are worked out");
            held(&mut |title| planned = pages.work(&changes, title, watch));
        }
        let budget = copies.budget();
        let mut behind: Option<Vec<(VkSemaphore, u64)>> = None;
        let mut sent_any = false;
        let mut next = 0;
        scratch.stage.whole_run_end = 0;
        scratch.stage.staged_zeros.clear();
        scratch.stage.staged_nonzeros.clear();
        scratch.read_buf.clear();
        scratch.read_buf.shrink_to(2 * budget);
        while next < planned.work.len() {
            let first = next;
            scratch.batch.clear();
            let mut staged = Ok(first);
            let asked = pengvin_probe::now();
            {
                let _staging = pengvin_probe::span!("feed: a batch of pages is staged");
                held(&mut |title| {
                    staged = pages.stage(title, &mut planned, first, budget, scratch)
                });
            }
            match staged {
                Ok(after) => next = after,
                Err(result) => {
                    pages.unsent(&planned.work[first..]);
                    return Err(result);
                }
            }
            let batch = &mut scratch.batch;
            if !batch.has_card_work() {
                sub_unwatched_preads += batch.unwatched_preads;
                sub_unwatched_lookups += batch.unwatched_lookups;
                let _keeping = pengvin_probe::span!("feed: a batch's pages are kept as sent");
                pages.sent(batch);
                continue;
            }
            if behind.is_none() {
                match lanes() {
                    Ok(points) => behind = Some(points),
                    Err(result) => {
                        pages.unsent(&planned.work[first..]);
                        return Err(result);
                    }
                }
            }
            let mut waits: Vec<(VkSemaphore, u64)> = bind.into_iter().collect();
            waits.extend(behind.iter().flatten().copied());
            if *value != 0 {
                waits.push((self.clock, *value));
            }
            let sent = {
                let _sending = pengvin_probe::span!("feed: a batch of pages is sent");
                copies.send(&batch.staged, &batch.regions, &batch.zeros, &waits, *value + 1)
            };
            match sent {
                Ok(SendResult::Ok) => {}
                Ok(SendResult::Wait(sem, val)) => {
                    pages.unsent(&planned.work[first..]);
                    return Ok(Flushed::Wait(sem, val));
                }
                Err(result) => {
                    pages.unsent(&planned.work[first..]);
                    return Err(result);
                }
            }
            *value += 1;
            self.last.store(*value, Ordering::Release);
            pages.counts.copies += 1;
            sent_any = true;
            if !batch.staged.is_empty() {
                pengvin_probe::emit!(Move {
                    cause: pengvin_probe::facts::Cause::Upload,
                    what: *value,
                    bytes: batch.staged.len() as u64,
                    from: pengvin_probe::facts::Place::Ram,
                    to: pengvin_probe::facts::Place::Vram,
                    asked,
                    done: 0,
                });
            }
            sub_unwatched_preads += batch.unwatched_preads;
            sub_unwatched_lookups += batch.unwatched_lookups;
            let _keeping = pengvin_probe::span!("feed: a batch's pages are kept as sent");
            pages.sent(batch);
        }
        pages.announced = Ranges::default();
        if planned.saw_unwatched {
            pages.counts.unwatched += planned.unwatched_ranges;
            pages.counts.unwatched_subs += 1;
            pages.interval_unwatched_subs += 1;
            pages.counts.unwatched_lookups += planned.unwatched_lookups;
            pages.interval_unwatched_lookups += planned.unwatched_lookups;
            sub_unwatched_lookups += planned.unwatched_lookups;
        }
        if pengvin_probe::ON && (sent_any || planned.saw_unwatched) && said.is_none_or(|said| said.elapsed() >= SAY) {
            *said = Some(Instant::now());
            let mut shown = (0, 0, 0);
            held(&mut |title| {
                planned.refresh_card(title);
                let (all, distinct) = shared(&planned.card);
                shown = (all, distinct, title.piece_bytes());
            });
            pages.say(sub_unwatched_preads, sub_unwatched_lookups, shown);
        }
        pages.card_views = planned.card_generation.map(|generation| (generation, planned.card));
        Ok(Flushed::Ready(self.wait()))
    }

    pub fn counts(&self) -> (usize, usize, Counts) {
        let inner = self.inner();
        let pages = &inner.pages;
        (pages.shadows.len(), pages.whole.len, pages.counts)
    }

    pub fn shadowed(&self) -> (Vec<(u64, u64)>, Duration) {
        let inner = self.inner();
        let started = Instant::now();
        let runs = inner.pages.shadows.runs();
        (runs, started.elapsed())
    }

    pub fn snapshot(&self) -> FeedSnapshot {
        let inner = self.inner();
        let started = Instant::now();
        let shadowed = inner.pages.shadows.runs();
        FeedSnapshot {
            shadowed,
            held: started.elapsed(),
        }
    }

    #[cfg(test)]
    pub(crate) fn shadow_held(&self) -> u64 {
        self.inner().pages.shadows.held()
    }

    #[cfg(test)]
    pub(crate) fn is_locked(&self) -> bool {
        self.inner.try_lock().is_err()
    }
}

impl<W: Watch> Feed<VkCopies, W> {
    /// # Safety
    ///
    /// As [`VkCopies::destroy`].
    pub unsafe fn destroy(&self) {
        self.last.store(0, Ordering::Release);
        unsafe { self.inner().copies.destroy() };
    }
}

#[cfg(test)]
mod tests;
