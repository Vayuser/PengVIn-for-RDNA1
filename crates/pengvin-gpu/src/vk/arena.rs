
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::context::VkQueueHandle;
use super::feed::Change;
use super::ffi::*;
use super::host::{ArenaFacts, ArenaMissing};

pub const SPAN: u64 = pengvin_linux::mem::SPACE.end as u64;

pub const IDLE: Duration = Duration::from_secs(2);

pub const CHUNK: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub memory: VkDeviceMemory,
    pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bind {
    pub at: u64,
    pub size: u64,
    pub piece: Option<Piece>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Copy {
    pub at: u64,
    pub size: u64,
    pub to: Piece,
}

/// Disjoint ranges `[from, to)` of one buffer by their start, those that touch
/// joined. Ported from yotikz `host.rs` (`Spans`, pre-Y2) for the legacy
/// copy-runs path below.
#[derive(Default)]
struct Spans(std::collections::BTreeMap<u64, u64>);

impl Spans {
    /// Whether one range holds all of `[from, to)`.
    fn covers(&self, from: u64, to: u64) -> bool {
        self.0.range(..=from).next_back().is_some_and(|(_, &end)| end >= to)
    }

    /// Whether a range shares a byte with `[from, to)`.
    fn meets(&self, from: u64, to: u64) -> bool {
        self.0.range(..to).next_back().is_some_and(|(_, &end)| end > from)
    }

    fn add(&mut self, mut from: u64, mut to: u64) {
        if let Some((&a, &b)) = self.0.range(..=from).next_back()
            && b >= from
        {
            from = a;
            to = to.max(b);
        }
        let inside: Vec<u64> = self.0.range(from..=to).map(|(&a, _)| a).collect();
        for a in inside {
            if let Some(b) = self.0.remove(&a) {
                to = to.max(b);
            }
        }
        self.0.insert(from, to);
    }
}

/// `PENGVIN_COPY_RUNS_SGS`: unset (or anything but `0`) runs the sort+sweep
/// copy-runs path below; `0` is the pre-port in-order path, byte-identical.
/// Read once.
fn copy_runs_sgs_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| copy_runs_sgs_value(std::env::var("PENGVIN_COPY_RUNS_SGS").ok().as_deref()))
}

/// The gate's value for an env string (`None`: unset): on unless `0`.
fn copy_runs_sgs_value(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// The copies of `copies` that `run` names, as copy calls: in order of their
/// destination, a copy that goes on where the one before it ends in both
/// buffers (the next source bytes into the next destination bytes) is joined
/// to it. The same bytes go to the same places, in one driver call where there
/// were several. Each call: its first copy's index in `copies` and its length.
/// Adapted from yotikz `joined()` (Y2, `10f0735`): there the copies name D3D12
/// resources; here a [`Copy`]'s destination is its piece (chunk memory +
/// offset) and its source is the card buffer at `at - origin`, so a
/// continuation is the piece's memory and offset together with `at`.
fn joined(copies: &[Copy], run: &[usize]) -> Vec<(usize, u64)> {
    let mut order = run.to_vec();
    order.sort_unstable_by_key(|&i| (copies[i].to.memory as usize, copies[i].to.offset, copies[i].at));
    let mut calls: Vec<(usize, u64)> = Vec::with_capacity(order.len());
    for i in order {
        let c = &copies[i];
        if let Some((first, len)) = calls.last_mut() {
            let f = &copies[*first];
            if f.to.memory == c.to.memory
                && f.to.offset + *len == c.to.offset
                && f.at + *len == c.at
            {
                *len += c.size;
                continue;
            }
        }
        calls.push((i, c.size));
    }
    calls
}

/// The copies `copies` ((destination key, destination offset, bytes) per
/// copy), in the order they were taken, as copy runs: indices into `copies`,
/// in order. The same bytes are the same offsets of the same destination. A
/// copy all of whose bytes later copies write is left out (those hold later
/// bytes); a copy that writes a byte an earlier copy of the run writes begins
/// the next run, which is recorded after it.
///
/// Worked out from the copies sorted by place, once (yotikz Y2, `10f0735`): a
/// copy is kept where it is the last to write some stretch of bytes, and a run
/// ends before a kept copy that shares a byte with an earlier kept copy of the
/// run. The same as [`copy_runs_by_spans`]; that one still does a send with an
/// empty copy, or whose copies overlap so much that the pairs outnumber them
/// several times.
fn copy_runs(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
    let n = copies.len();
    if copies.iter().any(|&(_, _, len)| len == 0) {
        return copy_runs_by_spans(copies);
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by_key(|&i| (copies[i].0, copies[i].1));
    let groups: Vec<&[usize]> = order.chunk_by(|&a, &b| copies[a].0 == copies[b].0).collect();
    // Kept: the last writer of a stretch between two of the group's ends.
    let mut kept = vec![false; n];
    let mut ends: Vec<u64> = Vec::new();
    let mut open: std::collections::BinaryHeap<(usize, u64)> = std::collections::BinaryHeap::new();
    for group in &groups {
        ends.clear();
        ends.extend(group.iter().flat_map(|&i| [copies[i].1, copies[i].1 + copies[i].2]));
        ends.sort_unstable();
        ends.dedup();
        open.clear();
        let mut next = 0;
        for stretch in ends.windows(2) {
            while let Some(&i) = group.get(next).filter(|&&i| copies[i].1 <= stretch[0]) {
                open.push((i, copies[i].1 + copies[i].2));
                next += 1;
            }
            while open.peek().is_some_and(|&(_, end)| end <= stretch[0]) {
                open.pop();
            }
            if let Some(&(i, _)) = open.peek() {
                kept[i] = true;
            }
        }
    }
    // For each kept copy, the latest earlier kept copy it shares a byte with.
    let mut before: Vec<Option<usize>> = vec![None; n];
    let mut pairs = 0usize;
    let mut reaching: Vec<(u64, usize)> = Vec::new();
    for group in &groups {
        reaching.clear();
        for &i in group.iter().filter(|&&i| kept[i]) {
            let (_, at, len) = copies[i];
            reaching.retain(|&(end, _)| end > at);
            pairs += reaching.len();
            for &(_, j) in &reaching {
                let (first, last) = (i.min(j), i.max(j));
                before[last] = before[last].max(Some(first));
            }
            reaching.push((at + len, i));
        }
        if pairs > 4 * n + 4096 {
            return copy_runs_by_spans(copies);
        }
    }
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut start = 0;
    for i in (0..n).filter(|&i| kept[i]) {
        if runs.is_empty() || before[i].is_some_and(|j| j >= start) {
            runs.push(Vec::new());
            start = i;
        }
        if let Some(last) = runs.last_mut() {
            last.push(i);
        }
    }
    runs
}

/// [`copy_runs`] with a tree of the bytes written per destination: walked for
/// every copy, from the last back for what is kept, then from the first for
/// the runs. The legacy path before Y2 (yotikz pre-`10f0735`).
fn copy_runs_by_spans(copies: &[(usize, u64, u64)]) -> Vec<Vec<usize>> {
    let mut later: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
    let mut kept = vec![false; copies.len()];
    for (i, &(to, at, len)) in copies.iter().enumerate().rev() {
        let later = later.entry(to).or_default();
        if !later.covers(at, at + len) {
            kept[i] = true;
            later.add(at, at + len);
        }
    }
    let mut runs: Vec<Vec<usize>> = Vec::new();
    let mut run: std::collections::HashMap<usize, Spans> = std::collections::HashMap::new();
    for (i, &(to, at, len)) in copies.iter().enumerate().filter(|(i, _)| kept[*i]) {
        if runs.is_empty() || run.get(&to).is_some_and(|s| s.meets(at, at + len)) {
            runs.push(Vec::new());
            run.clear();
        }
        run.entry(to).or_default().add(at, at + len);
        if let Some(last) = runs.last_mut() {
            last.push(i);
        }
    }
    runs
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PoolPage {
    pub pool: u64,
    pub offset: u64,
}

struct Held {
    piece: Piece,
    pool: Option<PoolPage>,
    stale: Option<Instant>,
    copy_on_renew: bool,
}

struct Shared {
    piece: Piece,
    pages: BTreeSet<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FreshPage {
    page: u64,
    piece: Piece,
    pool: Option<PoolPage>,
    copied: bool,
    allocated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DemotedPage {
    page: u64,
    old_pool: PoolPage,
}

#[derive(Debug, Default)]
pub(super) struct Plan {
    fresh: Vec<FreshPage>,
    reclaimed: Vec<u64>,
    demoted: Vec<DemotedPage>,
    promoted: Vec<(u64, PoolPage)>,
    /// `(at, from, len)` in bytes, one for each other holder of the piece `at` is bound to: a
    /// holder that hid a slice, or left in this bind, still has the shadow of what was sent there.
    joined: Vec<(u64, u64, u64)>,
    cleared: Vec<u64>,
    pub behind_lanes: bool,
}

impl Plan {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        !self.needs_bind()
            && self.reclaimed.is_empty()
            && self.demoted.is_empty()
            && self.promoted.is_empty()
            && self.joined.is_empty()
    }

    pub fn needs_bind(&self) -> bool {
        !self.fresh.is_empty() || !self.cleared.is_empty()
    }

    /// Every `Fresh` comes before every `Joined`, so a page bound anew forgets what it showed
    /// before and only then takes its holders' shadows.
    fn changes(&self, page: u64) -> impl Iterator<Item = Change> + '_ {
        let fresh = self
            .fresh
            .iter()
            .filter(|f| !f.copied)
            .map(move |f| Change::Fresh(f.page * page, page));
        let joined = self
            .joined
            .iter()
            .map(|&(at, from, len)| Change::Joined { at, from, len });
        let taken = self
            .cleared
            .iter()
            .map(move |&at| Change::Taken(at * page, page));
        fresh.chain(joined).chain(taken)
    }

    pub fn copies(&self, page: u64) -> Vec<Copy> {
        self.fresh
            .iter()
            .filter(|f| f.copied)
            .map(|f| Copy {
                at: f.page * page,
                size: page,
                to: f.piece,
            })
            .collect()
    }

    pub fn binds(&self, page: u64) -> Vec<Bind> {
        let mut pages: Vec<(u64, Option<Piece>)> = self
            .fresh
            .iter()
            .map(|f| (f.page, Some(f.piece)))
            .collect();
        pages.extend(self.cleared.iter().map(|&at| (at, None)));
        pages.sort_unstable_by_key(|&(at, _)| at);
        let mut binds: Vec<Bind> = Vec::new();
        for (index, piece) in pages {
            let at = index * page;
            if let Some(last) = binds.last_mut()
                && last.at + last.size == at
                && match (last.piece, piece) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a.memory == b.memory && a.offset + last.size == b.offset,
                    _ => false,
                }
            {
                last.size += page;
            } else {
                binds.push(Bind {
                    at,
                    size: page,
                    piece,
                });
            }
        }
        binds
    }
}

/// The arena's pieces (64 KiB each) by list. `held` has one `(title address, stale)` for each held
/// piece: a piece shared by pool pages is told once, at its lowest address; `stale` means the
/// title unmapped it and it waits out the idle window.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    pub chunks: u64,
    pub free: u64,
    pub leaving: u64,
    pub pooled: u64,
    pub held: Vec<(u64, bool)>,
    pub wait: Duration,
    pub copy: Duration,
}

impl Footprint {
    pub fn in_no_list(&self) -> u64 {
        self.chunks.saturating_sub(self.held.len() as u64 + self.free + self.leaving)
    }

    /// `[held, stale]` for each of `buckets` buckets of title addresses.
    pub fn by_bucket(&self, buckets: usize, bucket: impl Fn(u64) -> usize) -> Vec<[u64; 2]> {
        let mut rows = vec![[0; 2]; buckets];
        for &(at, stale) in &self.held {
            let row = &mut rows[bucket(at).min(buckets.saturating_sub(1))];
            row[0] += 1;
            row[1] += u64::from(stale);
        }
        rows
    }
}

/// What `Table::footprint` copies under the lock: each held page as `(title address, pool page,
/// stale)`, in address order. `split` groups the pool-backed ones outside it.
pub struct Counted {
    chunks: u64,
    free: u64,
    leaving: u64,
    pooled: u64,
    pages: Vec<(u64, Option<PoolPage>, bool)>,
}

impl Counted {
    pub fn split(self) -> Footprint {
        let mut held = Vec::with_capacity(self.pages.len());
        let mut shared: HashMap<PoolPage, (u64, bool)> = HashMap::new();
        for (at, pool, stale) in self.pages {
            match pool {
                None => held.push((at, stale)),
                Some(pool) => {
                    let piece = shared.entry(pool).or_insert((at, true));
                    piece.1 &= stale;
                }
            }
        }
        held.extend(shared.into_values());
        Footprint {
            chunks: self.chunks,
            free: self.free,
            leaving: self.leaving,
            pooled: self.pooled,
            held,
            wait: Duration::ZERO,
            copy: Duration::ZERO,
        }
    }
}

pub(super) struct Table {
    span: u64,
    page: u64,
    idle: Duration,
    mapped: BTreeMap<u64, u64>,
    held: BTreeMap<u64, Held>,
    shared: HashMap<PoolPage, Shared>,
    unmapped: VecDeque<(Instant, u64)>,
    free: Vec<Piece>,
    leaving: VecDeque<(u64, Piece)>,
    chunks: HashMap<VkDeviceMemory, usize>,
}

pub(super) struct BatchUndo {
    mapped: Vec<(u64, u64, Vec<(u64, u64)>)>,
    held: Vec<(u64, Option<Instant>, bool)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum BatchOp {
    Unmap(u64, u64),
    Replaced(u64, u64),
    Map(u64, u64),
}

impl Table {
    pub fn new(span: u64, page: u64, idle: Duration) -> Self {
        Self {
            span,
            page,
            idle,
            mapped: BTreeMap::new(),
            held: BTreeMap::new(),
            shared: HashMap::new(),
            unmapped: VecDeque::new(),
            free: Vec::new(),
            leaving: VecDeque::new(),
            chunks: HashMap::new(),
        }
    }

    pub fn page(&self) -> u64 {
        self.page
    }

    pub fn footprint(&self) -> Counted {
        let pages = self
            .held
            .iter()
            .map(|(page, held)| (page * self.page, held.pool, held.stale.is_some()))
            .collect();
        Counted {
            chunks: self.chunks.values().sum::<usize>() as u64,
            free: self.free.len() as u64,
            leaving: self.leaving.len() as u64,
            pooled: self.shared.len() as u64,
            pages,
        }
    }

    fn pages(&self, at: u64, len: u64) -> std::ops::Range<u64> {
        let end = at.saturating_add(len).min(self.span);
        if len == 0 || at >= end {
            return 0..0;
        }
        at / self.page..end.div_ceil(self.page)
    }

    fn covered(&self, page: u64) -> bool {
        let (start, end) = (page * self.page, (page + 1) * self.page);
        self.mapped
            .range(..end)
            .next_back()
            .is_some_and(|(_, &to)| to > start)
    }

    pub fn map(&mut self, at: u64, len: u64) {
        let (mut start, mut end) = (at, at.saturating_add(len).min(self.span));
        if start >= end {
            return;
        }
        let touching: Vec<u64> = self
            .mapped
            .range(..=end)
            .rev()
            .take_while(|&(_, &to)| to >= start)
            .map(|(&from, _)| from)
            .collect();
        for from in touching {
            let to = self.mapped.remove(&from).unwrap_or(from);
            start = start.min(from);
            end = end.max(to);
        }
        self.mapped.insert(start, end);
    }

    pub fn unmap(&mut self, at: u64, len: u64, now: Instant) {
        let (start, end) = (at, at.saturating_add(len).min(self.span));
        if start >= end {
            return;
        }
        let over: Vec<(u64, u64)> = self
            .mapped
            .range(..end)
            .rev()
            .take_while(|&(_, &to)| to > start)
            .map(|(&from, &to)| (from, to))
            .collect();
        for (from, to) in over {
            self.mapped.remove(&from);
            if from < start {
                self.mapped.insert(from, start);
            }
            if to > end {
                self.mapped.insert(end, to);
            }
        }
        for page in self.pages(start, end - start) {
            if !self.covered(page) {
                self.leave(page, now, false);
            }
        }
    }

    pub fn replaced(&mut self, at: u64, len: u64, now: Instant) {
        for page in self.pages(at, len) {
            self.leave(page, now, true);
        }
    }

    fn leave(&mut self, page: u64, now: Instant, copy_on_renew: bool) {
        if let Some(held) = self.held.get_mut(&page) {
            if held.stale.is_none() {
                held.stale = Some(now);
                self.unmapped.push_back((now, page));
            }
            held.copy_on_renew = copy_on_renew;
        }
    }

    pub fn stock(&mut self, memory: VkDeviceMemory, bytes: u64) {
        let count = (bytes / self.page) as usize;
        *self.chunks.entry(memory).or_insert(0) += count;
        let pieces = (0..bytes / self.page).rev();
        self.free.extend(pieces.map(|k| Piece {
            memory,
            offset: k * self.page,
        }));
    }

    pub fn oldest_leaving(&self) -> Option<u64> {
        self.leaving.front().map(|&(value, _)| value)
    }

    pub fn reclaim_chunks(&mut self, keep_spare: usize) -> Vec<VkDeviceMemory> {
        if self.chunks.len() <= keep_spare {
            return Vec::new();
        }
        let mut counts: HashMap<VkDeviceMemory, usize> = HashMap::new();
        for piece in &self.free {
            *counts.entry(piece.memory).or_insert(0) += 1;
        }
        let mut empty: Vec<VkDeviceMemory> = self
            .chunks
            .iter()
            .filter_map(|(&mem, &total)| {
                (total > 0 && counts.get(&mem).copied() == Some(total)).then_some(mem)
            })
            .collect();
        if empty.len() <= keep_spare {
            return Vec::new();
        }
        empty.sort_unstable();
        let drop_count = empty.len() - keep_spare;
        let freed: Vec<VkDeviceMemory> = empty.into_iter().take(drop_count).collect();
        for &mem in &freed {
            self.chunks.remove(&mem);
        }
        self.free.retain(|piece| !freed.contains(&piece.memory));
        freed
    }

    pub fn apply_batch(&mut self, ops: &[BatchOp], now: Option<Instant>) -> BatchUndo {
        let mut undo = BatchUndo {
            mapped: Vec::new(),
            held: Vec::new(),
        };
        let mut seen_held: HashMap<u64, ()> = HashMap::new();
        let record_held = |table: &Table,
                           page: u64,
                           seen: &mut HashMap<u64, ()>,
                           saved: &mut Vec<(u64, Option<Instant>, bool)>| {
            if seen.contains_key(&page) {
                return;
            }
            if let Some(held) = table.held.get(&page) {
                seen.insert(page, ());
                saved.push((page, held.stale, held.copy_on_renew));
            }
        };
        for &op in ops {
            match op {
                BatchOp::Unmap(at, len) => {
                    let (start, end) = (at, at.saturating_add(len).min(self.span));
                    if start >= end {
                        continue;
                    }
                    let prev: Vec<(u64, u64)> = self
                        .mapped
                        .range(..end)
                        .rev()
                        .take_while(|&(_, &to)| to > start)
                        .map(|(&from, &to)| (from.max(start), to.min(end)))
                        .collect();
                    undo.mapped.push((start, end, prev));
                    for page in self.pages(start, end - start) {
                        record_held(self, page, &mut seen_held, &mut undo.held);
                    }
                    self.unmap(at, len, now.expect("unmap needs time"));
                }
                BatchOp::Replaced(at, len) => {
                    for page in self.pages(at, len) {
                        record_held(self, page, &mut seen_held, &mut undo.held);
                    }
                    self.replaced(at, len, now.expect("replaced needs time"));
                }
                BatchOp::Map(at, len) => {
                    let (start, end) = (at, at.saturating_add(len).min(self.span));
                    if start >= end {
                        continue;
                    }
                    let prev: Vec<(u64, u64)> = self
                        .mapped
                        .range(..end)
                        .rev()
                        .take_while(|&(_, &to)| to > start)
                        .map(|(&from, &to)| (from.max(start), to.min(end)))
                        .collect();
                    undo.mapped.push((start, end, prev));
                    self.map(at, len);
                }
            }
        }
        undo
    }

    pub fn rollback_batch(&mut self, undo: BatchUndo) {
        for (start, end, prev) in undo.mapped.into_iter().rev() {
            let over: Vec<(u64, u64)> = self
                .mapped
                .range(..end)
                .rev()
                .take_while(|&(_, &to)| to > start)
                .map(|(&from, &to)| (from, to))
                .collect();
            for (from, to) in over {
                self.mapped.remove(&from);
                if from < start {
                    self.mapped.insert(from, start);
                }
                if to > end {
                    self.mapped.insert(end, to);
                }
            }
            for (from, to) in prev {
                self.map(from, to - from);
            }
        }
        for (page, stale, copy_on_renew) in undo.held {
            if let Some(held) = self.held.get_mut(&page) {
                held.stale = stale;
                held.copy_on_renew = copy_on_renew;
            }
        }
        while let Some(&(since, page)) = self.unmapped.front() {
            if self
                .held
                .get(&page)
                .is_some_and(|held| held.stale == Some(since))
            {
                break;
            }
            self.unmapped.pop_front();
        }
    }

    pub fn settle(&mut self, reached: u64) {
        while let Some(&(value, piece)) = self.leaving.front() {
            if value > reached {
                break;
            }
            self.leaving.pop_front();
            self.free.push(piece);
        }
    }

    pub fn plan_with_card(
        &mut self,
        give: &[(u64, u64)],
        pools: &HashMap<u64, PoolPage>,
        now: Instant,
        card: &mut impl Card,
    ) -> Result<Plan, VkResult> {
        let mut plan = Plan::default();
        let mut wanted: Vec<(u64, Option<PoolPage>, bool)> = Vec::new();
        let mut reclaimed: Vec<(u64, PoolPage)> = Vec::new();
        let mut demoting: Vec<(u64, PoolPage)> = Vec::new();
        let mut promoting: Vec<(u64, PoolPage)> = Vec::new();
        let mut renewed: HashSet<PoolPage> = HashSet::new();
        let has_other_holder = |table: &Table, pool: PoolPage, page: u64| -> bool {
            table
                .shared
                .get(&pool)
                .is_some_and(|s| s.pages.iter().any(|&p| p != page))
        };
        for &(at, len) in give {
            for page in self.pages(at, len) {
                if !self.covered(page) {
                    continue;
                }
                let wanted_pool = pools.get(&page).copied();
                match self.held.get(&page) {
                    Some(held) if held.stale.is_none() && held.pool == wanted_pool => {
                        if let Some(shared) = wanted_pool.and_then(|pool| self.shared.get(&pool)) {
                            let from = at.max(page * self.page);
                            let end = at.saturating_add(len).min((page + 1) * self.page);
                            let shift = from - page * self.page;
                            for &other in shared.pages.iter().filter(|&&p| p != page) {
                                plan.joined
                                    .push((from, other * self.page + shift, end - from));
                            }
                        }
                    }
                    Some(held) if held.stale.is_none() && held.pool.is_none() => {
                        if let Some(pool) = wanted_pool {
                            promoting.push((page, pool));
                        }
                    }
                    Some(held)
                        if held.stale.is_none()
                            && wanted_pool.is_none()
                            && held
                                .pool
                                .is_some_and(|p| !has_other_holder(self, p, page)) =>
                    {
                        if let Some(old_pool) = held.pool {
                            demoting.push((page, old_pool));
                        }
                    }
                    Some(held)
                        if held.pool.is_some()
                            && held.pool == wanted_pool
                            && held
                                .pool
                                .is_some_and(|p| has_other_holder(self, p, page)) =>
                    {
                        if let Some(pool) = wanted_pool {
                            reclaimed.push((page, pool));
                        }
                    }
                    Some(held) => {
                        plan.behind_lanes = true;
                        let copy_if_new =
                            held.copy_on_renew || (held.stale.is_none() && wanted_pool.is_none());
                        if let Some(pool) = held.pool.filter(|&p| Some(p) == wanted_pool) {
                            renewed.insert(pool);
                        }
                        wanted.push((page, wanted_pool, copy_if_new));
                    }
                    None => wanted.push((page, wanted_pool, false)),
                }
            }
        }
        let asked: HashSet<PoolPage> = wanted.iter().filter_map(|&(_, pool, _)| pool).collect();
        demoting.sort_unstable_by_key(|&(page, _)| page);
        demoting.dedup_by_key(|&mut (page, _)| page);
        for (page, old_pool) in demoting {
            if asked.contains(&old_pool) {
                // Another address takes the piece, so this one copies out of it.
                plan.behind_lanes = true;
                wanted.push((page, None, true));
            } else {
                plan.demoted.push(DemotedPage { page, old_pool });
            }
        }

        // Each pool page asked for in this batch: its piece (`None` until one is allocated) and
        // the pages whose shadows every other address bound to it takes. A new piece's is the
        // page whose bytes are copied into it, if any.
        let mut decided: HashMap<PoolPage, (Option<Piece>, Vec<u64>)> = HashMap::new();
        promoting.sort_unstable_by_key(|&(page, _)| page);
        promoting.dedup_by_key(|&mut (page, _)| page);
        for (page, pool) in promoting {
            let kept = self.shared.contains_key(&pool) && !renewed.contains(&pool);
            // Rebinding a private page to a piece the pool page already has would drop what the
            // card wrote through it, so it stays private.
            if kept || decided.contains_key(&pool) {
                continue;
            }
            decided.insert(pool, (Some(self.held[&page].piece), vec![page]));
            plan.promoted.push((page, pool));
        }
        wanted.sort_unstable_by_key(|&(page, _, _)| page);
        wanted.dedup_by_key(|&mut (page, _, _)| page);
        reclaimed.sort_unstable_by_key(|&(page, _)| page);
        reclaimed.dedup_by_key(|&mut (page, _)| page);

        for &(page, pool) in &reclaimed {
            plan.reclaimed.push(page);
            if let Some(shared) = self.shared.get(&pool) {
                for &other in shared.pages.iter().filter(|&&p| p != page) {
                    plan.joined
                        .push((page * self.page, other * self.page, self.page));
                }
            }
        }

        let mut copying: HashSet<PoolPage> = HashSet::new();
        for &(page, pool, copy_if_new) in &wanted {
            let Some(pool) = pool else { continue };
            let kept = self.shared.get(&pool).filter(|_| !renewed.contains(&pool));
            let decision = decided.entry(pool).or_insert_with(|| match kept {
                Some(shared) => (Some(shared.piece), shared.pages.iter().copied().collect()),
                None => (None, Vec::new()),
            });
            // Only the first page copied into a new shared piece keeps what the card wrote
            // through it: keeping every one would take a copy per range.
            if copy_if_new && decision.0.is_none() && copying.insert(pool) {
                decision.1 = vec![page];
            }
        }
        for &(page, pool, copy_if_new) in &wanted {
            let own = [page];
            let (known, sources) = match pool.and_then(|pool| decided.get(&pool)) {
                Some((known, sources)) => (*known, sources.as_slice()),
                None => (None, &own[..]),
            };
            let copied = copy_if_new && sources == own;
            for &from in sources.iter().filter(|&&from| from != page) {
                plan.joined
                    .push((page * self.page, from * self.page, self.page));
            }
            let (piece, allocated) = match known {
                Some(piece) => (piece, false),
                None => match self.piece(card) {
                    Ok(piece) => (piece, true),
                    Err(result) => {
                        self.undo(plan);
                        return Err(result);
                    }
                },
            };
            if let Some(decision) = pool.and_then(|pool| decided.get_mut(&pool)) {
                decision.0 = Some(piece);
            }
            plan.fresh.push(FreshPage {
                page,
                piece,
                pool,
                copied,
                allocated,
            });
        }
        for &(since, page) in &self.unmapped {
            if now.saturating_duration_since(since) < self.idle {
                break;
            }
            let idle = self
                .held
                .get(&page)
                .is_some_and(|held| held.stale == Some(since));
            if idle
                && wanted.binary_search_by_key(&page, |&(p, _, _)| p).is_err()
                && reclaimed.binary_search_by_key(&page, |&(p, _)| p).is_err()
            {
                plan.behind_lanes = true;
                plan.cleared.push(page);
            }
        }
        plan.cleared.sort_unstable();
        plan.cleared.dedup();
        Ok(plan)
    }

    fn piece(&mut self, card: &mut impl Card) -> Result<Piece, VkResult> {
        if self.free.is_empty() {
            let bytes = CHUNK.div_ceil(self.page) * self.page;
            match card.memory(bytes) {
                Ok(memory) => self.stock(memory, bytes),
                Err(result) => {
                    while self.free.is_empty() {
                        let leaving_at = self.oldest_leaving().ok_or(result)?;
                        let reached = card.wait_for(leaving_at).ok().ok_or(result)?;
                        self.settle(reached);
                    }
                }
            }
        }
        self.free.pop().ok_or(VK_ERROR_OUT_OF_DEVICE_MEMORY)
    }

    fn release(&mut self, page: u64, old: Held, value: u64, left: &mut Vec<PoolPage>) {
        match old.pool {
            Some(pool) => {
                if let Some(shared) = self.shared.get_mut(&pool) {
                    shared.pages.remove(&page);
                }
                left.push(pool);
            }
            None => self.leaving.push_back((value, old.piece)),
        }
    }

    fn attach(&mut self, pool: PoolPage, page: u64, piece: Piece, value: u64) {
        match self.shared.entry(pool) {
            Entry::Occupied(mut entry) if entry.get().piece == piece => {
                entry.get_mut().pages.insert(page);
            }
            Entry::Occupied(mut entry) => {
                debug_assert!(entry.get().pages.is_empty());
                let shared = Shared {
                    piece,
                    pages: BTreeSet::from([page]),
                };
                let old = std::mem::replace(entry.get_mut(), shared);
                self.leaving.push_back((value, old.piece));
            }
            Entry::Vacant(entry) => {
                entry.insert(Shared {
                    piece,
                    pages: BTreeSet::from([page]),
                });
            }
        }
    }

    #[cfg(test)]
    pub fn plan(
        &mut self,
        give: &[(u64, u64)],
        now: Instant,
        more: &mut dyn FnMut(u64) -> Result<VkDeviceMemory, VkResult>,
    ) -> Result<Plan, VkResult> {
        self.plan_aliased(give, &HashMap::new(), now, more)
    }

    #[cfg(test)]
    pub fn plan_aliased(
        &mut self,
        give: &[(u64, u64)],
        pools: &HashMap<u64, PoolPage>,
        now: Instant,
        more: &mut dyn FnMut(u64) -> Result<VkDeviceMemory, VkResult>,
    ) -> Result<Plan, VkResult> {
        struct More<'a>(&'a mut dyn FnMut(u64) -> Result<VkDeviceMemory, VkResult>);
        impl Card for More<'_> {
            fn memory(&mut self, bytes: u64) -> Result<VkDeviceMemory, VkResult> {
                (self.0)(bytes)
            }
            fn copy(&mut self, _: &[Copy], _: &[(VkSemaphore, u64)], _: u64) -> Result<(), VkResult> {
                unreachable!()
            }
            fn bind(&mut self, _: &[Bind], _: &[(VkSemaphore, u64)], _: u64) -> Result<(), VkResult> {
                unreachable!()
            }
            fn reached(&self) -> Result<u64, VkResult> {
                unreachable!()
            }
            fn now(&self) -> Instant {
                unreachable!()
            }
        }
        self.plan_with_card(give, pools, now, &mut More(more))
    }

    /// `plan` was bound by the bind with `value` on the arena's clock. Every page lets go of what
    /// it held before any takes its new piece, so a shared piece retires only once no page of
    /// the batch holds it.
    pub fn done(&mut self, plan: Plan, value: u64) {
        let mut left = Vec::new();
        for f in &plan.fresh {
            let next = Held {
                piece: f.piece,
                pool: f.pool,
                stale: None,
                copy_on_renew: false,
            };
            if let Some(old) = self.held.insert(f.page, next) {
                self.release(f.page, old, value, &mut left);
            }
        }
        for &page in &plan.cleared {
            if let Some(old) = self.held.remove(&page) {
                self.release(page, old, value, &mut left);
            }
        }
        for f in &plan.fresh {
            if let Some(pool) = f.pool {
                self.attach(pool, f.page, f.piece, value);
            }
        }
        for &(page, pool) in &plan.promoted {
            if let Some(held) = self.held.get_mut(&page) {
                held.pool = Some(pool);
                let piece = held.piece;
                self.attach(pool, page, piece, value);
            }
        }
        for page in plan.reclaimed {
            if let Some(held) = self.held.get_mut(&page) {
                held.stale = None;
                held.copy_on_renew = false;
            }
        }
        for d in plan.demoted {
            if let Some(held) = self.held.get_mut(&d.page) {
                held.pool = None;
            }
            if let Some(shared) = self.shared.get_mut(&d.old_pool) {
                shared.pages.remove(&d.page);
                if shared.pages.is_empty() {
                    self.shared.remove(&d.old_pool);
                }
            }
        }
        for pool in left {
            if let Entry::Occupied(entry) = self.shared.entry(pool)
                && entry.get().pages.is_empty()
            {
                self.leaving.push_back((value, entry.remove().piece));
            }
        }
        while let Some(&(since, page)) = self.unmapped.front() {
            if self
                .held
                .get(&page)
                .is_some_and(|held| held.stale == Some(since))
            {
                break;
            }
            self.unmapped.pop_front();
        }
        debug_assert_eq!(self.pieces(), self.in_use());
    }

    pub fn undo(&mut self, plan: Plan) {
        self.free.extend(
            plan.fresh
                .into_iter()
                .rev()
                .filter(|f| f.allocated)
                .map(|f| f.piece),
        );
    }

    pub fn undo_at(&mut self, plan: Plan, value: u64) {
        for f in plan.fresh {
            if f.allocated {
                self.leaving.push_back((value, f.piece));
            }
        }
    }

    #[cfg(test)]
    pub fn bound(&self, at: u64) -> Option<Piece> {
        self.held.get(&(at / self.page)).map(|held| held.piece)
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        (self.held.len(), self.free.len(), self.leaving.len())
    }

    pub fn pieces(&self) -> usize {
        let private = self.held.values().filter(|h| h.pool.is_none()).count();
        private + self.shared.len()
    }

    fn in_use(&self) -> usize {
        self.chunks.values().sum::<usize>() - self.free.len() - self.leaving.len()
    }
}

pub trait Card {
    fn memory(&mut self, bytes: u64) -> Result<VkDeviceMemory, VkResult>;

    fn free_memory(&mut self, _memory: VkDeviceMemory) {}

    fn wait_for(&mut self, _value: u64) -> Result<u64, VkResult> {
        Err(VK_ERROR_OUT_OF_DEVICE_MEMORY)
    }

    fn copy(
        &mut self,
        copies: &[Copy],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult>;

    fn bind(
        &mut self,
        binds: &[Bind],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult>;

    fn reached(&self) -> Result<u64, VkResult>;

    fn now(&self) -> Instant;
}

pub type Stopped<'a> = &'a dyn Fn(&mut dyn FnMut(&[(VkSemaphore, u64)])) -> Result<(), VkResult>;

struct Inner<C> {
    table: Table,
    card: C,
    value: u64,
}

#[derive(Default)]
pub(crate) struct FeedState {
    changes: Vec<Change>,
    generation: u64,
    fed_through: u64,
}

impl FeedState {
    /// None means a successful scan already covered this submission.
    pub(crate) fn begin(&self, given: Option<u64>) -> Option<u64> {
        if given.is_some_and(|n| n != 0 && n <= self.fed_through) {
            return None;
        }
        Some(self.generation)
    }

    pub(crate) fn ready(&mut self, generation: u64, covered: u64) {
        // Other lanes can finish out of order or race a mapping change during the scan.
        if generation == self.generation {
            self.fed_through = self.fed_through.max(covered);
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.generation += 1;
        self.fed_through = 0;
    }
}

pub struct Arena<C: Card = VkCard> {
    base: u64,
    origin: u64,
    span: u64,
    page: u64,
    clock: VkSemaphore,
    last: AtomicU64,
    inner: Mutex<Inner<C>>,
    /// Pending binds and the last queued issue covered by a scan. A generation change
    /// invalidates completed and in-flight scans. Taken after inner, never with it by the feed.
    pub(crate) feed: Mutex<FeedState>,
    pub(super) copies: Option<super::feed::Point>,
}

impl<C: Card> Arena<C> {
    fn with(
        card: C,
        clock: VkSemaphore,
        base: u64,
        origin: u64,
        span: u64,
        page: u64,
        idle: Duration,
    ) -> Self {
        Self {
            base,
            origin,
            span,
            page,
            clock,
            last: AtomicU64::new(0),
            inner: Mutex::new(Inner {
                table: Table::new(span, page, idle),
                card,
                value: 0,
            }),
            feed: Mutex::new(FeedState::default()),
            copies: None,
        }
    }

    fn inner(&self) -> pengvin_probe::MutexGuard<'_, Inner<C>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn origin(&self) -> u64 {
        self.origin
    }

    pub fn identity(&self) -> bool {
        self.base == 0
    }

    pub fn span(&self) -> u64 {
        self.span
    }

    pub fn holds(&self, at: u64, len: u64) -> bool {
        at.checked_add(len).is_some_and(|end| end <= self.span)
    }

    fn feed_state(&self) -> pengvin_probe::MutexGuard<'_, FeedState> {
        self.feed.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn invalidate_feed(&self) {
        self.feed_state().invalidate();
    }

    pub fn changes(&self) -> Vec<Change> {
        std::mem::take(&mut self.feed_state().changes)
    }

    /// `table` keeps `plan`, and `shown` publishes the bind's views with the bytes of pieces it
    /// leaves bound. The bind's value `last` is stored before the feed is told of the bind, so a
    /// flush that takes its changes waits for it.
    #[allow(clippy::too_many_arguments)]
    fn committed(
        &self,
        table: &mut Table,
        plan: Plan,
        value: u64,
        last: Option<u64>,
        extra: &[Change],
        give: &[(u64, u64)],
        shown: impl FnOnce(u64),
    ) {
        let told: Vec<Change> = extra
            .iter()
            .copied()
            .chain(plan.changes(self.page))
            .chain(give.iter().map(|&(at, len)| Change::Given(at, len)))
            .collect();
        table.done(plan, value);
        shown(table.in_use() as u64 * table.page());
        let mut feed = self.feed_state();
        feed.invalidate();
        if let Some(last) = last {
            self.last.store(last, Ordering::Release);
        }
        feed.changes.extend(told);
    }

    pub fn wait(&self) -> Option<(VkSemaphore, u64)> {
        match self.last.load(Ordering::Acquire) {
            0 => None,
            value => Some((self.clock, value)),
        }
    }

    pub fn map(&self, at: u64, len: u64) {
        self.inner().table.map(at, len);
    }

    pub fn unmap(&self, at: u64, len: u64) {
        let mut inner = self.inner();
        let now = inner.card.now();
        inner.table.unmap(at, len, now);
        self.invalidate(Change::Taken(at, len));
    }

    pub(super) fn invalidate(&self, change: Change) {
        let mut feed = self.feed_state();
        feed.invalidate();
        feed.changes.push(change);
    }

    pub fn replaced(&self, at: u64, len: u64) {
        let mut inner = self.inner();
        let now = inner.card.now();
        inner.table.replaced(at, len, now);
    }

    pub fn page(&self) -> u64 {
        self.page
    }

    pub(super) fn apply_batch(&self, ops: &[BatchOp]) -> BatchUndo {
        let mut inner = self.inner();
        let needs_time = ops
            .iter()
            .any(|op| matches!(op, BatchOp::Unmap(..) | BatchOp::Replaced(..)));
        let now = needs_time.then(|| inner.card.now());
        inner.table.apply_batch(ops, now)
    }

    pub(super) fn rollback_batch(&self, undo: BatchUndo) {
        self.inner().table.rollback_batch(undo);
    }

    #[cfg(test)]
    pub fn flush(&self, give: &[(u64, u64)], stopped: Stopped<'_>) -> Result<u64, VkResult> {
        self.flush_with_commit(give, &HashMap::new(), &[], stopped, |_, _| {})
    }

    /// `pools` names each arena page index covered whole by a single view from a page-aligned
    /// pool offset. `on_commit` is given what the bind bound and the bytes of pieces bound
    /// after it, before the feed is told of it.
    pub(super) fn flush_with_commit(
        &self,
        give: &[(u64, u64)],
        pools: &HashMap<u64, PoolPage>,
        extra: &[Change],
        stopped: Stopped<'_>,
        mut on_commit: impl FnMut(&[Bind], u64),
    ) -> Result<u64, VkResult> {
        let mut inner = self.inner();
        let Inner { table, card, value } = &mut *inner;
        table.settle(card.reached()?);
        for chunk in table.reclaim_chunks(1) {
            card.free_memory(chunk);
        }
        let now = card.now();
        let plan = table.plan_with_card(give, pools, now, card)?;
        if !plan.needs_bind() {
            self.committed(table, plan, *value, None, extra, give, |pieces| {
                on_commit(&[], pieces)
            });
            return Ok(*value);
        }
        let page = self.page;
        let copies = plan.copies(page);
        let binds = plan.binds(page);
        let behind_lanes = plan.behind_lanes;
        let copy_val = (!copies.is_empty()).then_some(*value + 1);
        let bind_val = copy_val.unwrap_or(*value) + 1;
        let mut waits = Vec::new();
        if *value != 0 {
            waits.push((self.clock, *value));
        }
        let mut copied_at = None;
        let mut sent = None;
        let mut plan = Some(plan);
        let mut send = |lanes: &[(VkSemaphore, u64)]| {
            waits.extend_from_slice(lanes);
            waits.extend(self.copies.as_ref().and_then(super::feed::Point::wait));
            let bound = if let Some(copy_val) = copy_val {
                match card.copy(&copies, &waits, copy_val) {
                    Ok(()) => {
                        copied_at = Some(copy_val);
                        card.bind(&binds, &[(self.clock, copy_val)], bind_val)
                    }
                    Err(result) => Err(result),
                }
            } else {
                card.bind(&binds, &waits, bind_val)
            };
            if bound.is_ok() {
                let plan = plan.take().expect("a bind is sent once");
                self.committed(
                    table,
                    plan,
                    bind_val,
                    Some(bind_val),
                    extra,
                    give,
                    |pieces| on_commit(&binds, pieces),
                );
            }
            sent = Some(bound);
        };
        let stop = if behind_lanes {
            stopped(&mut send)
        } else {
            send(&[]);
            Ok(())
        };
        let unsent = stop.err().unwrap_or(VK_ERROR_INITIALIZATION_FAILED);
        match sent.unwrap_or(Err(unsent)) {
            Ok(()) => {
                *value = bind_val;
                Ok(bind_val)
            }
            Err(result) => {
                let plan = plan.expect("a refused bind keeps its plan");
                if let Some(copy_val) = copied_at {
                    table.undo_at(plan, copy_val);
                    *value = copy_val;
                } else {
                    table.undo(plan);
                }
                Err(result)
            }
        }
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        self.inner().table.counts()
    }

    pub fn footprint(&self) -> Footprint {
        let asked = Instant::now();
        let (counted, wait, copy) = {
            let inner = self.inner();
            let locked = Instant::now();
            (inner.table.footprint(), locked - asked, locked.elapsed())
        };
        Footprint { wait, copy, ..counted.split() }
    }

    #[cfg(test)]
    pub fn piece_bytes(&self) -> u64 {
        let table = &self.inner().table;
        table.in_use() as u64 * table.page()
    }

    #[cfg(test)]
    pub fn pieces(&self) -> usize {
        self.inner().table.pieces()
    }

    #[cfg(test)]
    pub fn bound(&self, at: u64) -> Option<Piece> {
        self.inner().table.bound(at)
    }
}

const fn usage(acceleration_structure: bool) -> VkFlags {
    if acceleration_structure {
        USAGE | VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR
    } else {
        USAGE
    }
}

const USAGE: VkFlags = VK_BUFFER_USAGE_TRANSFER_SRC_BIT
    | VK_BUFFER_USAGE_TRANSFER_DST_BIT
    | VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT
    | VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT
    | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT
    | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
    | VK_BUFFER_USAGE_INDEX_BUFFER_BIT
    | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT
    | VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT
    | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT;

const PAGE: u64 = 64 << 10;

pub struct VkCard {
    origin: u64,
    device: VkDevice,
    queue: VkQueueHandle,
    copy_queue: VkQueueHandle,
    buffer: VkBuffer,
    clock: VkSemaphore,
    memory_type: u32,
    chunks: HashMap<VkDeviceMemory, VkBuffer>,
    copy_pool: VkCommandPool,
    copy_running: VecDeque<(u64, VkCommandBuffer)>,
    copy_spare: Vec<VkCommandBuffer>,
    create_buffer: PFN_vkCreateBuffer,
    get_buffer_memory_requirements: PFN_vkGetBufferMemoryRequirements,
    bind_buffer_memory: PFN_vkBindBufferMemory,
    allocate_memory: PFN_vkAllocateMemory,
    free_memory: PFN_vkFreeMemory,
    queue_bind_sparse: PFN_vkQueueBindSparse,
    get_semaphore_counter_value: PFN_vkGetSemaphoreCounterValue,
    wait_semaphores: PFN_vkWaitSemaphores,
    destroy_buffer: PFN_vkDestroyBuffer,
    destroy_semaphore: PFN_vkDestroySemaphore,
    destroy_command_pool: PFN_vkDestroyCommandPool,
    allocate_command_buffers: PFN_vkAllocateCommandBuffers,
    reset_command_buffer: PFN_vkResetCommandBuffer,
    begin_command_buffer: PFN_vkBeginCommandBuffer,
    end_command_buffer: PFN_vkEndCommandBuffer,
    cmd_copy_buffer: PFN_vkCmdCopyBuffer,
    queue_submit2: PFN_vkQueueSubmit2,
}

impl VkCard {
    fn offset(&self, at: u64) -> Result<u64, VkResult> {
        at.checked_sub(self.origin)
            .ok_or(VK_ERROR_INITIALIZATION_FAILED)
    }

    fn copy_command(&mut self) -> Result<VkCommandBuffer, VkResult> {
        let reached = self.reached()?;
        while self
            .copy_running
            .front()
            .is_some_and(|&(value, _)| value <= reached)
        {
            if let Some((_, cmd)) = self.copy_running.pop_front() {
                self.copy_spare.push(cmd);
            }
        }
        if let Some(cmd) = self.copy_spare.pop() {
            let reset = unsafe { (self.reset_command_buffer)(cmd, 0) };
            return if reset == VK_SUCCESS {
                Ok(cmd)
            } else {
                self.copy_spare.push(cmd);
                Err(reset)
            };
        }
        let info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: self.copy_pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        let made = unsafe { (self.allocate_command_buffers)(self.device, &info, &mut cmd) };
        if made == VK_SUCCESS {
            Ok(cmd)
        } else {
            Err(made)
        }
    }

    fn record_copies(&self, cmd: VkCommandBuffer, copies: &[Copy]) -> Result<(), VkResult> {
        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        let begun = unsafe { (self.begin_command_buffer)(cmd, &begin) };
        if begun != VK_SUCCESS {
            return Err(begun);
        }
        crate::vk::probe::began(cmd, 0);
        if copy_runs_sgs_on() {
            // Sort+sweep runs, then joined calls (Y2): within a run the
            // destinations are disjoint, so recording in destination order
            // writes the same bytes to the same places; runs keep their order
            // in this one command buffer. A plan's copies name distinct
            // pieces, so in practice this is one run whose continuations join.
            let places: Vec<(usize, u64, u64)> = copies
                .iter()
                .map(|c| (c.to.memory as usize, c.to.offset, c.size))
                .collect();
            for run in copy_runs(&places) {
                for (first, len) in joined(copies, &run) {
                    let copy = &copies[first];
                    let Some(&dst) = self.chunks.get(&copy.to.memory) else {
                        return Err(VK_ERROR_MEMORY_MAP_FAILED);
                    };
                    let region = VkBufferCopy {
                        srcOffset: self.offset(copy.at)?,
                        dstOffset: copy.to.offset,
                        size: len,
                    };
                    unsafe { (self.cmd_copy_buffer)(cmd, self.buffer, dst, 1, &region) };
                }
            }
        } else {
            for copy in copies {
                let Some(&dst) = self.chunks.get(&copy.to.memory) else {
                    return Err(VK_ERROR_MEMORY_MAP_FAILED);
                };
                let region = VkBufferCopy {
                    srcOffset: self.offset(copy.at)?,
                    dstOffset: copy.to.offset,
                    size: copy.size,
                };
                unsafe { (self.cmd_copy_buffer)(cmd, self.buffer, dst, 1, &region) };
            }
        }
        crate::vk::probe::ending(cmd);
        let ended = unsafe { (self.end_command_buffer)(cmd) };
        if ended == VK_SUCCESS {
            Ok(())
        } else {
            Err(ended)
        }
    }

    fn submit_copies(
        &self,
        cmd: VkCommandBuffer,
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult> {
        let point = |semaphore, value| VkSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            semaphore,
            value,
            stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            deviceIndex: 0,
        };
        let wait_infos: Vec<VkSemaphoreSubmitInfo> = waits
            .iter()
            .map(|&(semaphore, value)| point(semaphore, value))
            .collect();
        let signal_info = point(self.clock, signal);
        let cmd_info = VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: std::ptr::null(),
            commandBuffer: cmd,
            deviceMask: 0,
        };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: wait_infos.len() as u32,
            pWaitSemaphoreInfos: if wait_infos.is_empty() {
                std::ptr::null()
            } else {
                wait_infos.as_ptr()
            },
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_info,
            signalSemaphoreInfoCount: 1,
            pSignalSemaphoreInfos: &signal_info,
        };
        let queue = self.copy_queue.lock();
        let sent = unsafe { (self.queue_submit2)(*queue, 1, &submit, VK_NULL_HANDLE) };
        if sent == VK_SUCCESS {
            crate::vk::probe::submitted_batches(*queue, self.copy_queue.family(), self.copy_queue.index(), std::slice::from_ref(&submit));
        }
        drop(queue);
        if sent == VK_SUCCESS {
            Ok(())
        } else {
            Err(sent)
        }
    }
}

impl Card for VkCard {
    fn memory(&mut self, bytes: u64) -> Result<VkDeviceMemory, VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let buf_info = VkBufferCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            size: bytes,
            usage: VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            sharingMode: VK_SHARING_MODE_EXCLUSIVE,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
        };
        let mut chunk_buf = VK_NULL_HANDLE;
        let made = unsafe {
            (self.create_buffer)(self.device, &buf_info, std::ptr::null(), &mut chunk_buf)
        };
        if made != VK_SUCCESS {
            return Err(made);
        }
        let mut needs = VkMemoryRequirements::default();
        unsafe { (self.get_buffer_memory_requirements)(self.device, chunk_buf, &mut needs) };
        if needs.memoryTypeBits & (1 << self.memory_type) == 0 || needs.size > bytes {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            return Err(VK_ERROR_FEATURE_NOT_PRESENT);
        }
        let flags = VkMemoryAllocateFlagsInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
            pNext: std::ptr::null(),
            flags: VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT,
            deviceMask: 0,
        };
        let info = VkMemoryAllocateInfo {
            sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            pNext: (&raw const flags).cast(),
            allocationSize: bytes,
            memoryTypeIndex: self.memory_type,
        };
        let mut memory = VK_NULL_HANDLE;
        crate::footprint::site(crate::footprint::Site::ArenaChunk);
        let made =
            unsafe { (self.allocate_memory)(self.device, &info, std::ptr::null(), &mut memory) };
        if made != VK_SUCCESS {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            return Err(made);
        }
        let bound = unsafe { (self.bind_buffer_memory)(self.device, chunk_buf, memory, 0) };
        if bound != VK_SUCCESS {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            unsafe { (self.free_memory)(self.device, memory, std::ptr::null()) };
            return Err(bound);
        }
        self.chunks.insert(memory, chunk_buf);
        Ok(memory)
    }

    fn free_memory(&mut self, memory: VkDeviceMemory) {
        if let Some(chunk_buf) = self.chunks.remove(&memory) {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            unsafe { (self.free_memory)(self.device, memory, std::ptr::null()) };
        }
    }

    fn wait_for(&mut self, value: u64) -> Result<u64, VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let info = VkSemaphoreWaitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            semaphoreCount: 1,
            pSemaphores: &self.clock,
            pValues: &value,
        };
        let waited = super::context::wait_gpu(u64::MAX, "VK_ERROR_DEVICE_LOST waiting for the arena", |ns| {
            unsafe { (self.wait_semaphores)(self.device, &info, ns) }
        });
        if waited != VK_SUCCESS {
            return Err(waited);
        }
        self.reached()
    }

    fn copy(
        &mut self,
        copies: &[Copy],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let cmd = self.copy_command()?;
        let sent = self
            .record_copies(cmd, copies)
            .and_then(|()| self.submit_copies(cmd, waits, signal));
        match sent {
            Ok(()) => {
                self.copy_running.push_back((signal, cmd));
                Ok(())
            }
            Err(result) => {
                self.copy_spare.push(cmd);
                Err(result)
            }
        }
    }

    fn bind(
        &mut self,
        binds: &[Bind],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<(), VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let pages = binds
            .iter()
            .map(|bind| {
                Ok(VkSparseMemoryBind {
                    resourceOffset: self.offset(bind.at)?,
                    size: bind.size,
                    memory: bind.piece.map_or(VK_NULL_HANDLE, |piece| piece.memory),
                    memoryOffset: bind.piece.map_or(0, |piece| piece.offset),
                    flags: 0,
                })
            })
            .collect::<Result<Vec<_>, VkResult>>()?;
        let buffer = VkSparseBufferMemoryBindInfo {
            buffer: self.buffer,
            bindCount: pages.len() as u32,
            pBinds: pages.as_ptr(),
        };
        let wait_semaphores: Vec<VkSemaphore> = waits.iter().map(|&(sem, _)| sem).collect();
        let wait_values: Vec<u64> = waits.iter().map(|&(_, value)| value).collect();
        let values = VkTimelineSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            waitSemaphoreValueCount: wait_values.len() as u32,
            pWaitSemaphoreValues: wait_values.as_ptr(),
            signalSemaphoreValueCount: 1,
            pSignalSemaphoreValues: &signal,
        };
        let info = VkBindSparseInfo {
            sType: VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,
            pNext: (&raw const values).cast(),
            waitSemaphoreCount: wait_semaphores.len() as u32,
            pWaitSemaphores: wait_semaphores.as_ptr(),
            bufferBindCount: 1,
            pBufferBinds: &buffer,
            imageOpaqueBindCount: 0,
            pImageOpaqueBinds: std::ptr::null(),
            imageBindCount: 0,
            pImageBinds: std::ptr::null(),
            signalSemaphoreCount: 1,
            pSignalSemaphores: &self.clock,
        };
        let queue = self.queue.lock();
        let sent = unsafe { (self.queue_bind_sparse)(*queue, 1, &info, VK_NULL_HANDLE) };
        drop(queue);
        if sent == VK_SUCCESS {
            Ok(())
        } else {
            Err(sent)
        }
    }

    fn reached(&self) -> Result<u64, VkResult> {
        if self.buffer == VK_NULL_HANDLE {
            return Err(VK_ERROR_DEVICE_LOST);
        }
        let mut value = 0;
        let read =
            unsafe { (self.get_semaphore_counter_value)(self.device, self.clock, &mut value) };
        if read == VK_SUCCESS {
            Ok(value)
        } else {
            Err(read)
        }
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

pub struct On<'a> {
    pub device: VkDevice,
    pub dev: &'a VkDeviceFns,
    pub get_device_proc_addr: PFN_vkGetDeviceProcAddr,
    pub queue: VkQueueHandle,
    pub copy: VkQueueHandle,
    pub families: &'a [u32],
    pub memory: &'a VkPhysicalDeviceMemoryProperties,
    pub acceleration_structure: bool,
    pub capture_replay: bool,
}

impl Arena<VkCard> {
    pub fn new(on: On<'_>, span: u64) -> Result<Self, ArenaMissing> {
        Self::make(on, span, IDLE)
    }

    fn make(on: On<'_>, span: u64, idle: Duration) -> Result<Self, ArenaMissing> {
        let On {
            device,
            dev,
            queue,
            copy,
            families,
            ..
        } = on;
        let failed = |call, result| ArenaMissing::Made { call, result };
        let Some(queue_bind_sparse): Option<PFN_vkQueueBindSparse> =
            (unsafe { load_device_fn(on.get_device_proc_addr, device, c"vkQueueBindSparse") })
        else {
            return Err(failed(
                "vkGetDeviceProcAddr (vkQueueBindSparse)",
                VK_ERROR_INITIALIZATION_FAILED,
            ));
        };
        let kind = VkSemaphoreTypeCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
            pNext: std::ptr::null(),
            semaphoreType: VK_SEMAPHORE_TYPE_TIMELINE,
            initialValue: 0,
        };
        let info = VkSemaphoreCreateInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
            pNext: (&raw const kind).cast(),
            flags: 0,
        };
        let mut clock = VK_NULL_HANDLE;
        let made = unsafe { (dev.create_semaphore)(device, &info, std::ptr::null(), &mut clock) };
        if made != VK_SUCCESS {
            return Err(failed("vkCreateSemaphore", made));
        }
        let sparse = VK_BUFFER_CREATE_SPARSE_BINDING_BIT
            | VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT
            | VK_BUFFER_CREATE_SPARSE_ALIASED_BIT;
        let create = |flags: VkFlags, size: u64, at: *const std::ffi::c_void| {
            let info = VkBufferCreateInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                pNext: at,
                flags,
                size,
                usage: usage(on.acceleration_structure),
                sharingMode: if families.len() > 1 {
                    VK_SHARING_MODE_CONCURRENT
                } else {
                    VK_SHARING_MODE_EXCLUSIVE
                },
                queueFamilyIndexCount: families.len() as u32,
                pQueueFamilyIndices: families.as_ptr(),
            };
            let mut buffer = VK_NULL_HANDLE;
            let made = unsafe { (dev.create_buffer)(device, &info, std::ptr::null(), &mut buffer) };
            (made, buffer)
        };
        let address_of = |buffer| {
            let info = VkBufferDeviceAddressInfo {
                sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
                pNext: std::ptr::null(),
                buffer,
            };
            unsafe { (dev.get_buffer_device_address)(device, &info) }
        };
        let origin_want = pengvin_linux::mem::SPACE.start as u64;
        let at = VkBufferOpaqueCaptureAddressCreateInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_OPAQUE_CAPTURE_ADDRESS_CREATE_INFO,
            pNext: std::ptr::null(),
            opaqueCaptureAddress: origin_want,
        };
        let mut origin = 0;
        let mut buffer = VK_NULL_HANDLE;
        if on.capture_replay && span > origin_want {
            let (made, b) = create(
                sparse | VK_BUFFER_CREATE_DEVICE_ADDRESS_CAPTURE_REPLAY_BIT,
                span - origin_want,
                (&raw const at).cast(),
            );
            if made == VK_SUCCESS && address_of(b) == origin_want {
                origin = origin_want;
                buffer = b;
            } else if made == VK_SUCCESS {
                unsafe { (dev.destroy_buffer)(device, b, std::ptr::null()) };
            }
        }
        if buffer == VK_NULL_HANDLE {
            let (made, b) = create(sparse, span, std::ptr::null());
            if made != VK_SUCCESS {
                unsafe { (dev.destroy_semaphore)(device, clock, std::ptr::null()) };
                return Err(failed("vkCreateBuffer", made));
            }
            buffer = b;
        }
        let size = span - origin;
        let give_up = |missing| {
            unsafe { (dev.destroy_buffer)(device, buffer, std::ptr::null()) };
            unsafe { (dev.destroy_semaphore)(device, clock, std::ptr::null()) };
            Err(missing)
        };
        let mut needs = VkMemoryRequirements::default();
        unsafe { (dev.get_buffer_memory_requirements)(device, buffer, &mut needs) };
        let Some(card_memory) = ArenaFacts::card_memory(on.memory, needs.memoryTypeBits) else {
            return give_up(ArenaMissing::CardMemory);
        };
        let page = needs.alignment.max(PAGE);
        if !size.is_multiple_of(page) || !origin.is_multiple_of(page) {
            return give_up(failed(
                "vkGetBufferMemoryRequirements (alignment)",
                VK_ERROR_INITIALIZATION_FAILED,
            ));
        }
        let address = address_of(buffer);
        let base = address.wrapping_sub(origin);
        // Out-of-range ray nodes read a uvec4 at the base with Aligned 16.
        // Subtracting the page-aligned origin preserves that alignment.
        if address == 0 || !address.is_multiple_of(16) {
            return give_up(failed(
                "vkGetBufferDeviceAddress",
                VK_ERROR_INITIALIZATION_FAILED,
            ));
        }
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
            queueFamilyIndex: copy.family(),
        };
        let mut copy_pool = VK_NULL_HANDLE;
        let made = unsafe {
            (dev.create_command_pool)(device, &pool_info, std::ptr::null(), &mut copy_pool)
        };
        if made != VK_SUCCESS {
            return give_up(failed("vkCreateCommandPool", made));
        }
        let card = VkCard {
            origin,
            device,
            queue,
            copy_queue: copy,
            buffer,
            clock,
            memory_type: card_memory,
            chunks: HashMap::new(),
            copy_pool,
            copy_running: VecDeque::new(),
            copy_spare: Vec::new(),
            create_buffer: dev.create_buffer,
            get_buffer_memory_requirements: dev.get_buffer_memory_requirements,
            bind_buffer_memory: dev.bind_buffer_memory,
            allocate_memory: dev.allocate_memory,
            free_memory: dev.free_memory,
            queue_bind_sparse,
            get_semaphore_counter_value: dev.get_semaphore_counter_value,
            wait_semaphores: dev.wait_semaphores,
            destroy_buffer: dev.destroy_buffer,
            destroy_semaphore: dev.destroy_semaphore,
            destroy_command_pool: dev.destroy_command_pool,
            allocate_command_buffers: dev.allocate_command_buffers,
            reset_command_buffer: dev.reset_command_buffer,
            begin_command_buffer: dev.begin_command_buffer,
            end_command_buffer: dev.end_command_buffer,
            cmd_copy_buffer: dev.cmd_copy_buffer,
            queue_submit2: dev.queue_submit2,
        };
        Ok(Self::with(card, clock, base, origin, span, page, idle))
    }

    pub fn buffer(&self) -> VkBuffer {
        self.inner().card.buffer
    }

    pub fn clock(&self) -> VkSemaphore {
        self.clock
    }

    /// # Safety
    ///
    /// The device still exists, has finished all work that names the buffer or the clock, and
    /// is given no more of it.
    pub unsafe fn destroy(&self) {
        let mut inner = self.inner();
        self.last.store(0, Ordering::Release);
        inner.card.destroy_resources();
    }
}

impl VkCard {
    fn destroy_resources(&mut self) {
        if self.buffer == VK_NULL_HANDLE {
            return;
        }
        if self.copy_pool != VK_NULL_HANDLE {
            unsafe { (self.destroy_command_pool)(self.device, self.copy_pool, std::ptr::null()) };
            self.copy_pool = VK_NULL_HANDLE;
        }
        self.copy_running.clear();
        self.copy_spare.clear();
        unsafe { (self.destroy_buffer)(self.device, self.buffer, std::ptr::null()) };
        for (memory, chunk_buf) in self.chunks.drain() {
            unsafe { (self.destroy_buffer)(self.device, chunk_buf, std::ptr::null()) };
            unsafe { (self.free_memory)(self.device, memory, std::ptr::null()) };
        }
        unsafe { (self.destroy_semaphore)(self.device, self.clock, std::ptr::null()) };
        self.buffer = VK_NULL_HANDLE;
        self.clock = VK_NULL_HANDLE;
    }
}

impl Drop for VkCard {
    fn drop(&mut self) {
        self.destroy_resources();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::vk::VkContext;

    pub const PAGE: u64 = 64 << 10;
    pub const SMALL: u64 = 256 << 20;

    fn table() -> Table {
        Table::new(SMALL, PAGE, IDLE)
    }

    fn plan(table: &mut Table, give: &[(u64, u64)], now: Instant) -> Plan {
        let mut next = table.counts().1 as u64 + 100;
        table
            .plan(give, now, &mut |_| {
                next += 1;
                Ok(next)
            })
            .expect("memory is given")
    }

    fn give(table: &mut Table, give: &[(u64, u64)], now: Instant, value: u64) -> (Vec<Bind>, bool) {
        let plan = plan(table, give, now);
        let out = (plan.binds(PAGE), plan.behind_lanes);
        table.done(plan, value);
        out
    }

    #[test]
    fn held_free_and_leaving_pieces_add_up_to_the_chunks_and_the_held_split_by_bucket() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, 8 * PAGE);
        give(&mut t, &[(0, 8 * PAGE)], now, 1);
        t.unmap(0, 2 * PAGE, now);
        let split = t.footprint().split();
        assert_eq!(split.by_bucket(2, |at| usize::from(at >= 4 * PAGE)), [[4, 2], [4, 0]]);
        assert_eq!(split.held.len(), t.pieces());
        assert_eq!(split.held.len() as u64 + split.free + split.leaving, split.chunks);
        assert_eq!(split.in_no_list(), 0);
    }

    #[test]
    fn a_piece_shared_by_two_pool_addresses_is_held_once_under_the_lowest() {
        let mut t = table();
        let now = Instant::now();
        let pool = PoolPage { pool: 7, offset: 2 * PAGE };
        let (a, b) = (PAGE, 5 * PAGE);
        t.map(a, PAGE);
        t.map(b, PAGE);
        let mut next = 100u64;
        let mut more = |_| {
            next += 1;
            Ok(next)
        };
        for (at, id) in [(a, 1), (b, 5)] {
            let plan = t.plan_aliased(&[(at, PAGE)], &HashMap::from([(id, pool)]), now, &mut more).unwrap();
            t.done(plan, 1);
        }
        let split = t.footprint().split();
        assert_eq!((split.held.len(), split.pooled), (1, 1));
        let rows = split.by_bucket(2, |at| usize::from(at >= 3 * PAGE));
        assert_eq!(rows, [[1, 0], [0, 0]]);
        assert_eq!(rows.iter().map(|row| row[0]).sum::<u64>(), t.pieces() as u64);
        assert_eq!(split.in_no_list(), 0);
        t.unmap(a, PAGE, now);
        assert_eq!(t.footprint().split().held, [(a, false)]);
        t.unmap(b, PAGE, now);
        assert_eq!(t.footprint().split().held, [(a, true)]);
    }

    #[test]
    fn a_mapped_address_given_to_the_card_gets_a_piece_and_waits_for_no_lane() {
        let mut t = table();
        let now = Instant::now();
        t.map(4 * PAGE, 3 * PAGE);
        let (binds, behind) = give(&mut t, &[(4 * PAGE, 3 * PAGE)], now, 1);
        assert_eq!(binds.len(), 1);
        assert_eq!((binds[0].at, binds[0].size), (4 * PAGE, 3 * PAGE));
        assert!(binds[0].piece.is_some());
        assert!(!behind, "nothing was under these pages");
        assert_eq!(t.counts().0, 3);
        assert!(plan(&mut t, &[(4 * PAGE, 3 * PAGE)], now).is_empty());
    }

    #[test]
    fn a_page_is_given_whole_when_a_view_covers_part_of_it() {
        let mut t = table();
        let now = Instant::now();
        t.map(PAGE + 4096, 4096);
        t.map(10 * PAGE - 4096, 8192);
        let (binds, _) = give(&mut t, &[(0, 16 * PAGE)], now, 1);
        let pages: Vec<u64> = binds.iter().map(|b| b.at / PAGE).collect();
        assert_eq!(pages, [1, 9]);
        assert_eq!(binds[1].size, 2 * PAGE);
    }

    #[test]
    fn what_is_given_with_no_view_over_it_sends_nothing() {
        let mut t = table();
        assert!(plan(&mut t, &[(0, 64 * PAGE)], Instant::now()).is_empty());
        t.map(0, SMALL);
        assert!(plan(&mut t, &[(SMALL, PAGE), (5 * PAGE, 0)], Instant::now()).is_empty());
    }

    #[test]
    fn an_unmap_sends_nothing_and_the_piece_stays_with_its_address() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, 2 * PAGE);
        give(&mut t, &[(0, 2 * PAGE)], now, 1);
        let (first, second) = (t.bound(0), t.bound(PAGE));
        t.unmap(0, 2 * PAGE, now);
        assert!(plan(&mut t, &[(0, 2 * PAGE)], now + IDLE / 2).is_empty());
        assert_eq!((t.bound(0), t.bound(PAGE)), (first, second));
        t.map(8 * PAGE, 2 * PAGE);
        give(&mut t, &[(8 * PAGE, 2 * PAGE)], now + IDLE / 2, 2);
        for at in [8 * PAGE, 9 * PAGE] {
            assert!(t.bound(at).is_some());
            assert!(t.bound(at) != first && t.bound(at) != second);
        }
    }

    #[test]
    fn an_address_given_again_within_the_window_is_one_replace_behind_the_lanes() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, PAGE);
        give(&mut t, &[(0, PAGE)], now, 1);
        let old = t.bound(0).expect("bound");
        t.unmap(0, PAGE, now);
        t.map(0, PAGE);
        let (binds, behind) = give(&mut t, &[(0, PAGE)], now + IDLE / 2, 2);
        assert_eq!(
            binds.len(),
            1,
            "one bind entry puts the new piece in place of the old"
        );
        let new = binds[0].piece.expect("a piece, not a hole");
        assert_ne!(new, old);
        assert!(behind, "work the card has reads the old piece");
        assert_eq!(t.bound(0), Some(new));
        assert_eq!(t.counts().2, 1);
    }

    #[test]
    fn what_stays_unmapped_past_the_window_goes_with_the_next_flush_behind_the_lanes() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, 2 * PAGE);
        t.map(4 * PAGE, PAGE);
        give(&mut t, &[(0, 2 * PAGE), (4 * PAGE, PAGE)], now, 1);
        t.unmap(0, 2 * PAGE, now);
        assert!(plan(&mut t, &[], now + IDLE.saturating_sub(Duration::from_millis(1))).is_empty());
        let (binds, behind) = give(&mut t, &[], now + IDLE, 2);
        assert_eq!(
            binds,
            [Bind {
                at: 0,
                size: 2 * PAGE,
                piece: None
            }]
        );
        assert!(behind);
        assert_eq!((t.bound(0), t.bound(PAGE)), (None, None));
        assert!(t.bound(4 * PAGE).is_some());
        assert!(plan(&mut t, &[], now + 10 * IDLE).is_empty());
    }

    #[test]
    fn a_page_keeps_its_piece_while_another_view_is_over_it() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, 4096);
        t.map(8192, 4096);
        give(&mut t, &[(0, PAGE)], now, 1);
        let piece = t.bound(0);
        t.unmap(0, 4096, now);
        assert!(
            plan(&mut t, &[(0, PAGE)], now + 10 * IDLE).is_empty(),
            "the second view holds it"
        );
        t.unmap(8192, 4096, now + 10 * IDLE);
        assert_eq!(t.bound(0), piece);
        let (binds, _) = give(&mut t, &[], now + 11 * IDLE, 2);
        assert_eq!(
            binds,
            [Bind {
                at: 0,
                size: PAGE,
                piece: None
            }]
        );
    }

    #[test]
    fn a_piece_taken_from_an_address_is_free_only_once_that_bind_has_finished() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, PAGE);
        give(&mut t, &[(0, PAGE)], now, 1);
        let old = t.bound(0).expect("bound");
        t.unmap(0, PAGE, now);
        give(&mut t, &[], now + IDLE, 2);
        let free = t.counts().1;
        t.settle(1);
        assert_eq!(t.counts(), (0, free, 1));
        t.map(PAGE, PAGE);
        let (binds, _) = give(&mut t, &[(PAGE, PAGE)], now + IDLE, 3);
        assert_ne!(binds[0].piece, Some(old), "not handed to another address");
        t.settle(2);
        assert_eq!(t.counts().2, 0);
        t.map(2 * PAGE, PAGE);
        let (binds, _) = give(&mut t, &[(2 * PAGE, PAGE)], now + IDLE, 4);
        assert_eq!(binds[0].piece, Some(old));
    }

    #[test]
    fn a_plan_that_is_not_bound_changes_nothing() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, 2 * PAGE);
        let first = plan(&mut t, &[(0, 2 * PAGE)], now);
        let free = t.counts().1;
        t.undo(first);
        assert_eq!(t.counts(), (0, free + 2, 0));
        assert_eq!(t.bound(0), None);
        assert!(!plan(&mut t, &[(0, 2 * PAGE)], now).is_empty());
    }

    #[test]
    fn a_driver_with_no_memory_left_fails_the_plan_and_changes_nothing() {
        let mut t = table();
        t.map(0, PAGE);
        let refused = t.plan(&[(0, PAGE)], Instant::now(), &mut |_| Err(-2));
        assert_eq!(refused.map(|_| ()).unwrap_err(), -2);
        assert_eq!(t.counts(), (0, 0, 0));
    }

    #[test]
    fn memory_is_asked_for_a_chunk_at_a_time() {
        let mut t = table();
        let mut asked = Vec::new();
        t.map(0, SMALL);
        let pages = (CHUNK / PAGE) + 1;
        let made = t
            .plan(&[(0, pages * PAGE)], Instant::now(), &mut |bytes| {
                asked.push(bytes);
                Ok(asked.len() as u64)
            })
            .expect("memory is given");
        assert_eq!(asked, [CHUNK, CHUNK]);
        let binds = made.binds(PAGE);
        assert_eq!(binds.len(), 2);
        assert_eq!(binds[0].size, CHUNK);
        assert_eq!(
            binds[1],
            Bind {
                at: CHUNK,
                size: PAGE,
                piece: Some(Piece {
                    memory: 2,
                    offset: 0
                })
            }
        );
    }

    #[test]
    fn mapped_ranges_join_and_split() {
        let mut t = table();
        t.map(0, PAGE);
        t.map(PAGE, PAGE);
        t.map(4 * PAGE, PAGE);
        assert_eq!(
            t.mapped.iter().map(|(&a, &b)| (a, b)).collect::<Vec<_>>(),
            [(0, 2 * PAGE), (4 * PAGE, 5 * PAGE)]
        );
        t.map(PAGE, 3 * PAGE);
        assert_eq!(
            t.mapped.iter().map(|(&a, &b)| (a, b)).collect::<Vec<_>>(),
            [(0, 5 * PAGE)]
        );
        t.unmap(PAGE, PAGE, Instant::now());
        assert_eq!(
            t.mapped.iter().map(|(&a, &b)| (a, b)).collect::<Vec<_>>(),
            [(0, PAGE), (2 * PAGE, 5 * PAGE)]
        );
        assert!(t.covered(0) && !t.covered(1) && t.covered(2));
    }

    #[test]
    fn a_piece_whose_view_went_is_swept_though_another_view_came_and_was_not_given() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, PAGE);
        t.map(4 * PAGE, PAGE);
        give(&mut t, &[(0, PAGE), (4 * PAGE, PAGE)], now, 1);
        t.unmap(0, PAGE, now);
        t.map(0, PAGE);
        t.unmap(4 * PAGE, PAGE, now + Duration::from_millis(1));
        let (binds, behind) = give(&mut t, &[], now + 2 * IDLE, 2);
        let cleared = |at| Bind {
            at,
            size: PAGE,
            piece: None,
        };
        assert_eq!(binds, [cleared(0), cleared(4 * PAGE)]);
        assert!(behind);
        assert_eq!(t.counts(), (0, t.counts().1, 2));
        assert!(t.unmapped.is_empty());
        let (binds, behind) = give(&mut t, &[(0, PAGE)], now + 2 * IDLE, 3);
        assert_eq!((binds.len(), binds[0].at), (1, 0));
        assert!(binds[0].piece.is_some() && !behind);
    }

    #[test]
    fn pages_replaced_with_no_unmap_get_new_pieces_behind_the_lanes() {
        let mut t = table();
        let now = Instant::now();
        t.map(0, 2 * PAGE);
        give(&mut t, &[(0, 2 * PAGE)], now, 1);
        let (first, second) = (t.bound(0), t.bound(PAGE));
        t.replaced(PAGE, PAGE, now);
        let (binds, behind) = give(&mut t, &[(0, 2 * PAGE)], now, 2);
        assert_eq!((binds.len(), binds[0].at), (1, PAGE));
        assert!(binds[0].piece.is_some() && binds[0].piece != second);
        assert!(behind, "work the card has reads the old pages' piece");
        assert_eq!(t.bound(0), first);
        t.replaced(0, PAGE, now);
        let (binds, _) = give(&mut t, &[], now + IDLE, 3);
        assert_eq!(
            binds,
            [Bind {
                at: 0,
                size: PAGE,
                piece: None
            }]
        );
    }

    #[derive(Default)]
    pub struct Recorded {
        pub copies: Vec<(Vec<Copy>, Vec<(VkSemaphore, u64)>, u64)>,
        pub binds: Vec<(Vec<Bind>, Vec<(VkSemaphore, u64)>, u64)>,
        pub chunks: u64,
        pub freed: Vec<VkDeviceMemory>,
        pub waited_for: Vec<u64>,
        pub reached: u64,
        pub refuse_memory: Option<VkResult>,
        pub refuse_copy: Option<VkResult>,
        pub refuse: Option<VkResult>,
        pub lost: Option<VkResult>,
        pub later: Duration,
    }

    #[derive(Clone)]
    pub struct Stub(pub std::sync::Arc<Mutex<Recorded>>, Instant);

    impl Stub {
        pub fn at(&self, later: Duration) {
            self.0.lock().unwrap().later = later;
        }
    }

    impl Card for Stub {
        fn memory(&mut self, _bytes: u64) -> Result<VkDeviceMemory, VkResult> {
            let mut card = self.0.lock().unwrap();
            if let Some(result) = card.refuse_memory {
                return Err(result);
            }
            card.chunks += 1;
            Ok(card.chunks)
        }

        fn free_memory(&mut self, memory: VkDeviceMemory) {
            self.0.lock().unwrap().freed.push(memory);
        }

        fn wait_for(&mut self, value: u64) -> Result<u64, VkResult> {
            let mut card = self.0.lock().unwrap();
            if let Some(result) = card.lost {
                return Err(result);
            }
            card.waited_for.push(value);
            if card.reached < value {
                card.reached = value;
            }
            Ok(card.reached)
        }

        fn copy(
            &mut self,
            copies: &[Copy],
            waits: &[(VkSemaphore, u64)],
            signal: u64,
        ) -> Result<(), VkResult> {
            let mut card = self.0.lock().unwrap();
            if let Some(result) = card.refuse_copy {
                return Err(result);
            }
            card.copies.push((copies.to_vec(), waits.to_vec(), signal));
            Ok(())
        }

        fn bind(
            &mut self,
            binds: &[Bind],
            waits: &[(VkSemaphore, u64)],
            signal: u64,
        ) -> Result<(), VkResult> {
            let mut card = self.0.lock().unwrap();
            if let Some(result) = card.refuse {
                return Err(result);
            }
            card.binds.push((binds.to_vec(), waits.to_vec(), signal));
            Ok(())
        }

        fn reached(&self) -> Result<u64, VkResult> {
            let card = self.0.lock().unwrap();
            card.lost.map_or(Ok(card.reached), Err)
        }

        fn now(&self) -> Instant {
            self.1 + self.0.lock().unwrap().later
        }
    }

    pub const CLOCK: VkSemaphore = 0xc10c;
    pub const LANES: [(VkSemaphore, u64); 2] = [(0x1a0e, 7), (0x1a0f, 3)];

    pub fn arena() -> (Arena<Stub>, Stub) {
        let card = Stub(Default::default(), Instant::now());
        (arena_on(card.clone()), card)
    }

    pub fn arena_on<C: Card>(card: C) -> Arena<C> {
        Arena::with(card, CLOCK, 0x7f00_0000_0000, 0, SMALL, PAGE, IDLE)
    }

    /// What runs with the lanes' waits.
    pub type Then<'a> = dyn FnMut(&[(VkSemaphore, u64)]) + 'a;

    pub fn lanes(stops: &std::cell::Cell<u32>) -> impl Fn(&mut Then<'_>) -> Result<(), VkResult> + '_ {
        move |then| {
            stops.set(stops.get() + 1);
            then(&LANES);
            Ok(())
        }
    }

    #[test]
    fn a_first_bind_waits_for_nothing_and_later_submissions_wait_for_it() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        assert_eq!(
            arena.wait(),
            None,
            "no bind yet: a submission waits for none"
        );
        arena.map(0, 2 * PAGE);
        assert_eq!(arena.flush(&[(0, 2 * PAGE)], &lanes(&stops)), Ok(1));
        let sent = card.0.lock().unwrap();
        assert_eq!(sent.binds.len(), 1, "one flush is one bind");
        let (binds, waits, signal) = &sent.binds[0];
        assert_eq!(binds.len(), 1);
        assert!(waits.is_empty(), "an add reads nothing the card is using");
        assert_eq!(*signal, 1);
        assert_eq!(stops.get(), 0, "the lanes are not stopped for an add");
        assert_eq!(arena.wait(), Some((CLOCK, 1)));
    }

    #[test]
    fn a_replace_waits_for_the_bind_before_it_and_for_every_lane() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        arena.map(0, PAGE);
        arena.flush(&[(0, PAGE)], &lanes(&stops)).unwrap();
        arena.unmap(0, PAGE);
        arena.map(0, PAGE);
        assert_eq!(arena.flush(&[(0, PAGE)], &lanes(&stops)), Ok(2));
        let sent = card.0.lock().unwrap();
        let (_, waits, signal) = &sent.binds[1];
        assert_eq!(waits, &[(CLOCK, 1), LANES[0], LANES[1]]);
        assert_eq!(*signal, 2);
        assert_eq!(
            stops.get(),
            1,
            "the lanes are stopped once, around the bind"
        );
        assert_eq!(arena.wait(), Some((CLOCK, 2)));
    }

    #[test]
    fn a_removal_past_the_window_waits_for_every_lane() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        arena.map(0, PAGE);
        arena.flush(&[(0, PAGE)], &lanes(&stops)).unwrap();
        arena.unmap(0, PAGE);
        card.at(IDLE / 2);
        assert_eq!(arena.flush(&[(0, PAGE)], &lanes(&stops)), Ok(1));
        assert_eq!(card.0.lock().unwrap().binds.len(), 1);
        card.at(IDLE);
        assert_eq!(arena.flush(&[], &lanes(&stops)), Ok(2));
        let sent = card.0.lock().unwrap();
        let (binds, waits, _) = &sent.binds[1];
        assert_eq!(
            binds,
            &[Bind {
                at: 0,
                size: PAGE,
                piece: None
            }]
        );
        assert_eq!(waits, &[(CLOCK, 1), LANES[0], LANES[1]]);
    }

    #[test]
    fn pages_are_unmapped_at_the_time_the_arena_reads_when_it_is_told() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        arena.map(0, 2 * PAGE);
        arena.flush(&[(0, 2 * PAGE)], &lanes(&stops)).unwrap();
        arena.unmap(0, PAGE);
        card.at(IDLE / 2);
        arena.unmap(PAGE, PAGE);
        card.at(IDLE);
        arena.flush(&[], &lanes(&stops)).unwrap();
        let cleared = |sent: &Recorded, bind: usize| {
            let entries = &sent.binds[bind].0;
            entries.iter().map(|b| (b.at, b.piece)).collect::<Vec<_>>()
        };
        assert_eq!(cleared(&card.0.lock().unwrap(), 1), [(0, None)]);
        card.at(IDLE + IDLE / 2);
        arena.flush(&[], &lanes(&stops)).unwrap();
        assert_eq!(cleared(&card.0.lock().unwrap(), 2), [(PAGE, None)]);
    }

    #[test]
    fn many_ranges_given_together_are_one_bind() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        let ranges: Vec<(u64, u64)> = (0..40).map(|k| (k * 4 * PAGE, PAGE)).collect();
        for &(at, len) in &ranges {
            arena.map(at, len);
        }
        arena.flush(&ranges, &lanes(&stops)).unwrap();
        let sent = card.0.lock().unwrap();
        assert_eq!(sent.binds.len(), 1);
        assert_eq!(sent.binds[0].0.len(), 40);
    }

    #[test]
    fn a_bind_the_card_refuses_changes_nothing_and_no_submission_waits_for_it() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        arena.map(0, PAGE);
        card.0.lock().unwrap().refuse = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert_eq!(
            arena.flush(&[(0, PAGE)], &lanes(&stops)),
            Err(VK_ERROR_OUT_OF_DEVICE_MEMORY)
        );
        assert_eq!(arena.wait(), None);
        assert_eq!(arena.counts().0, 0);
        card.0.lock().unwrap().refuse = None;
        assert_eq!(arena.flush(&[(0, PAGE)], &lanes(&stops)), Ok(1));
        assert_eq!(arena.counts().0, 1);
    }

    #[test]
    fn lanes_that_cannot_be_stopped_send_no_bind_that_takes_a_piece_away() {
        let (arena, card) = arena();
        arena.map(0, PAGE);
        arena.map(PAGE, PAGE);
        let untracked = |_: &mut dyn FnMut(&[(VkSemaphore, u64)])| Err(VK_ERROR_DEVICE_LOST);
        assert_eq!(arena.flush(&[(0, PAGE)], &untracked), Ok(1));
        arena.unmap(0, PAGE);
        card.at(IDLE);
        assert_eq!(
            arena.flush(&[(PAGE, PAGE)], &untracked),
            Err(VK_ERROR_DEVICE_LOST)
        );
        assert_eq!(
            arena.flush(&[], &|_| Ok(())),
            Err(VK_ERROR_INITIALIZATION_FAILED)
        );
        assert_eq!(card.0.lock().unwrap().binds.len(), 1);
        assert_eq!(arena.counts().0, 1);
        assert_eq!(arena.wait(), Some((CLOCK, 1)));
    }

    #[test]
    fn a_clock_that_cannot_be_read_fails_the_flush_with_its_result() {
        let (arena, card) = arena();
        arena.map(0, PAGE);
        card.0.lock().unwrap().lost = Some(VK_ERROR_DEVICE_LOST);
        assert_eq!(
            arena.flush(&[(0, PAGE)], &|_| Ok(())),
            Err(VK_ERROR_DEVICE_LOST)
        );
        assert_eq!(arena.flush(&[], &|_| Ok(())), Err(VK_ERROR_DEVICE_LOST));
        assert!(card.0.lock().unwrap().binds.is_empty());
    }

    #[test]
    fn a_piece_is_handed_on_only_after_the_clock_reaches_its_bind() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        arena.map(0, PAGE);
        arena.flush(&[(0, PAGE)], &lanes(&stops)).unwrap();
        let old = card.0.lock().unwrap().binds[0].0[0].piece;
        arena.unmap(0, PAGE);
        card.at(IDLE);
        arena.flush(&[], &lanes(&stops)).unwrap();
        assert_eq!(arena.counts().2, 1);
        card.0.lock().unwrap().reached = 1;
        arena.map(PAGE, PAGE);
        arena.flush(&[(PAGE, PAGE)], &lanes(&stops)).unwrap();
        assert_ne!(card.0.lock().unwrap().binds[2].0[0].piece, old);
        card.0.lock().unwrap().reached = 2;
        arena.map(2 * PAGE, PAGE);
        arena.flush(&[(2 * PAGE, PAGE)], &lanes(&stops)).unwrap();
        assert_eq!(card.0.lock().unwrap().binds[3].0[0].piece, old);
        assert_eq!(arena.counts().2, 0);
    }

    #[test]
    fn each_bind_tells_the_feed_what_it_gave_renewed_and_took_once_it_is_sent() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        arena.map(0, 2 * PAGE);
        arena.flush(&[(0, 2 * PAGE)], &lanes(&stops)).unwrap();
        assert_eq!(
            arena.changes(),
            [
                Change::Fresh(0, PAGE),
                Change::Fresh(PAGE, PAGE),
                Change::Given(0, 2 * PAGE)
            ]
        );
        assert!(arena.changes().is_empty(), "each change is told once");
        let scan = arena.feed_state().begin(Some(1)).unwrap();
        arena.feed_state().ready(scan, 2);
        arena.map(PAGE + 4096, 4096);
        arena.flush(&[(PAGE + 4096, 4096)], &lanes(&stops)).unwrap();
        assert_eq!(arena.changes(), [Change::Given(PAGE + 4096, 4096)]);
        arena.feed_state().ready(scan, 3);
        assert!(arena.feed_state().begin(Some(2)).is_some(), "a late scan restored stale coverage");
        arena.unmap(0, PAGE);
        arena.map(0, PAGE);
        arena.flush(&[(0, PAGE)], &lanes(&stops)).unwrap();
        assert_eq!(
            arena.changes(),
            [
                Change::Taken(0, PAGE),
                Change::Fresh(0, PAGE),
                Change::Given(0, PAGE)
            ]
        );
        arena.unmap(0, PAGE);
        card.at(IDLE);
        arena.flush(&[], &lanes(&stops)).unwrap();
        assert_eq!(
            arena.changes(),
            [Change::Taken(0, PAGE), Change::Taken(0, PAGE)]
        );
        arena.map(8 * PAGE, PAGE);
        card.0.lock().unwrap().refuse = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert!(arena.flush(&[(8 * PAGE, PAGE)], &lanes(&stops)).is_err());
        assert!(arena.changes().is_empty());
    }

    #[test]
    fn a_destructive_bind_publishes_changes_before_releasing_stopped_lanes() {
        let (arena, card) = arena();
        arena.map(0, PAGE);
        arena
            .flush(&[(0, PAGE)], &|send| {
                send(&[]);
                Ok(())
            })
            .unwrap();
        arena.changes();
        arena.replaced(0, PAGE);
        arena
            .flush(&[(0, PAGE)], &|send| {
                send(&LANES);
                assert_eq!(arena.wait(), Some((CLOCK, 3)));
                assert_eq!(arena.changes(), [Change::Given(0, PAGE)]);
                Ok(())
            })
            .unwrap();
        let sent = card.0.lock().unwrap();
        assert_eq!(sent.copies.len(), 1);
        assert_eq!(sent.copies[0].1, [(CLOCK, 1), LANES[0], LANES[1]]);
        assert_eq!(sent.copies[0].2, 2);
        assert_eq!(sent.binds[1].1, [(CLOCK, 2)]);
        assert_eq!(sent.binds[1].2, 3);
    }

    #[test]
    fn replacing_a_view_copies_old_piece_before_binding_new_piece_and_handles_failures() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        arena.map(0, PAGE);
        arena.flush(&[(0, PAGE)], &lanes(&stops)).unwrap();
        let old = card.0.lock().unwrap().binds[0].0[0].piece.unwrap();
        arena.replaced(0, 4096);
        card.0.lock().unwrap().refuse_copy = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert_eq!(
            arena.flush(&[(0, 4096)], &lanes(&stops)),
            Err(VK_ERROR_OUT_OF_DEVICE_MEMORY)
        );
        assert_eq!(arena.wait(), Some((CLOCK, 1)));
        assert_eq!(arena.counts().2, 0);
        card.0.lock().unwrap().refuse_copy = None;
        card.0.lock().unwrap().refuse = Some(VK_ERROR_DEVICE_LOST);
        assert_eq!(
            arena.flush(&[(0, 4096)], &lanes(&stops)),
            Err(VK_ERROR_DEVICE_LOST)
        );
        assert_eq!(arena.wait(), Some((CLOCK, 1)));
        assert_eq!(arena.counts().2, 1);
        assert_eq!(card.0.lock().unwrap().copies.len(), 1);
        assert_eq!(card.0.lock().unwrap().copies[0].2, 2);
        card.0.lock().unwrap().refuse = None;
        assert_eq!(arena.flush(&[(0, 4096)], &lanes(&stops)), Ok(4));
        let sent = card.0.lock().unwrap();
        assert_eq!(sent.copies.len(), 2);
        let new = sent.binds[1].0[0].piece.unwrap();
        assert_ne!(new, old);
        assert_eq!(
            sent.copies[1].0,
            [Copy {
                at: 0,
                size: PAGE,
                to: new
            }]
        );
        assert_eq!(sent.copies[1].1, [(CLOCK, 2), LANES[0], LANES[1]]);
        assert_eq!(sent.copies[1].2, 3);
        assert_eq!(sent.binds[1].1, [(CLOCK, 3)]);
        assert_eq!(sent.binds[1].2, 4);
        assert_eq!(arena.counts().2, 2);
    }

    pub fn on_the_card(span: u64, idle: Duration) -> (&'static VkContext, Arena, u64) {
        let ctx = VkContext::global().expect("VkContext::global");
        let facts = ctx
            .arena_facts()
            .expect("an arena: this driver maps the title's memory itself");
        if let Some(missing) = facts.missing(span) {
            panic!("no arena of {span:#x} on this host: {missing}");
        }
        let on = ctx
            .arena_host()
            .expect("a device with every fact has the arena's queue");
        let arena = Arena::make(on, span, idle).expect("a host with every fact makes the arena");
        let page = arena.inner().table.page();
        (ctx, arena, page)
    }

    pub fn no_lanes(then: &mut dyn FnMut(&[(VkSemaphore, u64)])) -> Result<(), VkResult> {
        then(&[]);
        Ok(())
    }

    const TIMEOUT_NS: u64 = 10_000_000_000;
    const SOURCE: VkFlags = VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
    pub const DESTINATION: VkFlags = VK_BUFFER_USAGE_TRANSFER_DST_BIT;

    pub fn host_buffer(
        ctx: &VkContext,
        len: u64,
        usage: VkFlags,
    ) -> crate::vk::context::VkBufferAlloc {
        let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        ctx.create_buffer(len, usage, host, false)
            .expect("a buffer the CPU reaches")
    }

    fn pattern(len: u64, step: u64) -> Vec<u8> {
        (0..len).map(|k| (k * step + (k >> 8)) as u8).collect()
    }

    fn fill(buffer: &crate::vk::context::VkBufferAlloc, bytes: &[u8]) {
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.mapped, bytes.len()) };
    }

    pub fn read(buffer: &crate::vk::context::VkBufferAlloc, len: u64) -> &[u8] {
        unsafe { std::slice::from_raw_parts(buffer.mapped, len as usize) }
    }

    pub fn copy(
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        (from, source): (VkBuffer, u64),
        (to, destination): (VkBuffer, u64),
        size: u64,
    ) {
        let region = VkBufferCopy {
            srcOffset: source,
            dstOffset: destination,
            size,
        };
        unsafe { (ctx.dev.cmd_copy_buffer)(cmd, from, to, 1, &region) };
    }

    fn written(ctx: &VkContext, cmd: VkCommandBuffer, stage: VkFlags64, access: VkFlags64) {
        let barrier = VkMemoryBarrier2 {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            pNext: std::ptr::null(),
            srcStageMask: VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
            dstStageMask: stage,
            dstAccessMask: access,
        };
        let info = VkDependencyInfo {
            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            pNext: std::ptr::null(),
            dependencyFlags: 0,
            memoryBarrierCount: 1,
            pMemoryBarriers: &barrier,
            bufferMemoryBarrierCount: 0,
            pBufferMemoryBarriers: std::ptr::null(),
            imageMemoryBarrierCount: 0,
            pImageMemoryBarriers: std::ptr::null(),
        };
        unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &info) };
    }

    pub fn for_a_copy(ctx: &VkContext, cmd: VkCommandBuffer) {
        let (stage, access) = (
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            VK_ACCESS_2_TRANSFER_READ_BIT,
        );
        written(ctx, cmd, stage, access);
    }

    pub fn for_the_cpu(ctx: &VkContext, cmd: VkCommandBuffer) {
        written(
            ctx,
            cmd,
            VK_PIPELINE_STAGE_2_HOST_BIT,
            VK_ACCESS_2_HOST_READ_BIT,
        );
    }

    pub struct Sent {
        pool: VkCommandPool,
        fence: VkFence,
    }

    pub fn send(
        ctx: &VkContext,
        queue: &VkQueueHandle,
        waits: &[(VkSemaphore, u64)],
        signals: &[(VkSemaphore, u64)],
        record: impl FnOnce(VkCommandBuffer),
    ) -> Sent {
        let (device, dev) = (ctx.device, &ctx.dev);
        let pool_info = VkCommandPoolCreateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_POOL_CREATE_TRANSIENT_BIT,
            queueFamilyIndex: queue.family(),
        };
        let mut pool = VK_NULL_HANDLE;
        let made =
            unsafe { (dev.create_command_pool)(device, &pool_info, std::ptr::null(), &mut pool) };
        assert_eq!(made, VK_SUCCESS, "vkCreateCommandPool");
        let alloc_info = VkCommandBufferAllocateInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: pool,
            level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            commandBufferCount: 1,
        };
        let mut cmd: VkCommandBuffer = 0;
        let made = unsafe { (dev.allocate_command_buffers)(device, &alloc_info, &mut cmd) };
        assert_eq!(made, VK_SUCCESS, "vkAllocateCommandBuffers");
        let begin = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            pInheritanceInfo: std::ptr::null(),
        };
        let begun = unsafe { (dev.begin_command_buffer)(cmd, &begin) };
        assert_eq!(begun, VK_SUCCESS, "vkBeginCommandBuffer");
        record(cmd);
        let ended = unsafe { (dev.end_command_buffer)(cmd) };
        assert_eq!(ended, VK_SUCCESS, "vkEndCommandBuffer");
        let fence_info = VkFenceCreateInfo {
            sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        let mut fence = VK_NULL_HANDLE;
        let made = unsafe { (dev.create_fence)(device, &fence_info, std::ptr::null(), &mut fence) };
        assert_eq!(made, VK_SUCCESS, "vkCreateFence");
        let point = |&(semaphore, value): &(VkSemaphore, u64)| VkSemaphoreSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            pNext: std::ptr::null(),
            semaphore,
            value,
            stageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            deviceIndex: 0,
        };
        let wait_infos: Vec<VkSemaphoreSubmitInfo> = waits.iter().map(point).collect();
        let signal_infos: Vec<VkSemaphoreSubmitInfo> = signals.iter().map(point).collect();
        let cmd_info = VkCommandBufferSubmitInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            pNext: std::ptr::null(),
            commandBuffer: cmd,
            deviceMask: 0,
        };
        let submit = VkSubmitInfo2 {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            pNext: std::ptr::null(),
            flags: 0,
            waitSemaphoreInfoCount: wait_infos.len() as u32,
            pWaitSemaphoreInfos: wait_infos.as_ptr(),
            commandBufferInfoCount: 1,
            pCommandBufferInfos: &cmd_info,
            signalSemaphoreInfoCount: signal_infos.len() as u32,
            pSignalSemaphoreInfos: signal_infos.as_ptr(),
        };
        queue
            .submit2(ctx, &[submit], fence)
            .expect("vkQueueSubmit2");
        Sent { pool, fence }
    }

    pub fn finish(ctx: &VkContext, sent: Sent) {
        let ran =
            unsafe { (ctx.dev.wait_for_fences)(ctx.device, 1, &sent.fence, VK_TRUE, TIMEOUT_NS) };
        assert_eq!(ran, VK_SUCCESS, "what was sent has run");
        unsafe { (ctx.dev.destroy_fence)(ctx.device, sent.fence, std::ptr::null()) };
        unsafe { (ctx.dev.destroy_command_pool)(ctx.device, sent.pool, std::ptr::null()) };
    }

    #[test]
    fn a_small_arena_on_the_card_is_a_copy_destination_under_the_titles_addresses() {
        let (ctx, arena, page) = on_the_card(SMALL, IDLE);
        assert_eq!(arena.span(), SMALL);
        assert_ne!(arena.base(), 0);
        let (at, len) = (3 * page, 2 * page);
        arena.map(at, len);
        assert_eq!(arena.flush(&[(at, len)], &no_lanes), Ok(1));
        let bind = arena.wait().expect("a submission waits for the bind");
        assert_eq!(bind, (arena.clock(), 1));

        let sent = host_buffer(ctx, len, SOURCE);
        let back = host_buffer(ctx, len, DESTINATION);
        let bytes = pattern(len, 31);
        fill(&sent, &bytes);
        let copies = send(ctx, ctx.graphics_queue(), &[bind], &[], |cmd| {
            copy(ctx, cmd, (sent.buffer, 0), (arena.buffer(), at), len);
            for_a_copy(ctx, cmd);
            copy(ctx, cmd, (arena.buffer(), at), (back.buffer, 0), len);
            for_the_cpu(ctx, cmd);
        });
        finish(ctx, copies);
        assert!(
            read(&back, len) == bytes.as_slice(),
            "the card's pieces hold what was copied under the title's addresses"
        );

        ctx.destroy_buffer_alloc(sent);
        ctx.destroy_buffer_alloc(back);
        unsafe { arena.destroy() };
    }

    #[test]
    fn binds_on_the_card_finish_in_the_order_they_were_made_and_pieces_retire_after_theirs() {
        let (ctx, arena, page) = on_the_card(SMALL, Duration::ZERO);
        let (at, len) = (16 * page, 4 * page);
        let chunk = CHUNK.div_ceil(page) as usize;
        arena.map(at, len);
        assert_eq!(arena.flush(&[(at, len)], &no_lanes), Ok(1));
        arena.unmap(at, len);
        arena.map(at, len);
        assert_eq!(arena.flush(&[(at, len)], &no_lanes), Ok(2));
        assert_eq!(arena.counts(), (4, chunk - 8, 4));
        arena.unmap(at, len);
        assert_eq!(arena.flush(&[], &no_lanes), Ok(3));
        assert!(
            ctx.wait_timeline(arena.clock(), 3, TIMEOUT_NS)
                .expect("the clock")
        );
        assert_eq!(arena.flush(&[], &no_lanes), Ok(3));
        assert_eq!(arena.counts(), (0, chunk, 0));
        unsafe { arena.destroy() };
        unsafe { arena.destroy() };
        assert_eq!(arena.buffer(), VK_NULL_HANDLE);
        assert_eq!(arena.wait(), None);
        arena.map(at, len);
        assert_eq!(
            arena.flush(&[(at, len)], &no_lanes),
            Err(VK_ERROR_DEVICE_LOST)
        );
    }

    #[test]
    fn a_bind_waits_for_a_lanes_work_and_a_later_submission_waits_for_the_bind() {
        let (ctx, arena, page) = on_the_card(SMALL, IDLE);
        let (at, len) = (8 * page, page);
        let queue = ctx.graphics_queue();
        let lane = ctx.create_timeline_semaphore(0).expect("a lane's clock");
        let gate = ctx.create_timeline_semaphore(0).expect("the gate");
        let [first, second] = [31, 131].map(|step| {
            let buffer = host_buffer(ctx, len, SOURCE);
            let bytes = pattern(len, step);
            fill(&buffer, &bytes);
            (buffer, bytes)
        });
        let [old, new] = [(); 2].map(|()| host_buffer(ctx, len, DESTINATION));

        arena.map(at, len);
        assert_eq!(arena.flush(&[(at, len)], &no_lanes), Ok(1));
        let write = send(ctx, queue, &[(arena.clock(), 1)], &[], |cmd| {
            copy(ctx, cmd, (first.0.buffer, 0), (arena.buffer(), at), len);
        });
        finish(ctx, write);

        let reader = send(ctx, queue, &[(gate, 1)], &[(lane, 1)], |cmd| {
            copy(ctx, cmd, (arena.buffer(), at), (old.buffer, 0), len);
            for_the_cpu(ctx, cmd);
        });
        arena.unmap(at, len);
        arena.map(at, len);
        let behind_the_lane = |then: &mut dyn FnMut(&[(VkSemaphore, u64)])| {
            then(&[(lane, 1)]);
            Ok(())
        };
        assert_eq!(arena.flush(&[(at, len)], &behind_the_lane), Ok(2));
        let bind = arena.wait().expect("a submission waits for the bind");
        assert_eq!(bind, (arena.clock(), 2));
        let writer = send(ctx, queue, &[bind], &[], |cmd| {
            copy(ctx, cmd, (second.0.buffer, 0), (arena.buffer(), at), len);
            for_a_copy(ctx, cmd);
            copy(ctx, cmd, (arena.buffer(), at), (new.buffer, 0), len);
            for_the_cpu(ctx, cmd);
        });

        let bound = ctx.wait_timeline(arena.clock(), 2, 100_000_000);
        assert!(!bound.expect("the clock"), "the bind ran ahead of the lane");
        assert_eq!(ctx.get_timeline_value(lane).expect("the lane's clock"), 0);
        ctx.signal_timeline(gate, 1).expect("the gate opens");
        finish(ctx, reader);
        finish(ctx, writer);
        assert_eq!(ctx.get_timeline_value(arena.clock()).expect("the clock"), 2);
        assert!(
            read(&old, len) == first.1.as_slice(),
            "the lane's work read the piece that was there when it was submitted"
        );
        assert!(
            read(&new, len) == second.1.as_slice(),
            "the later submission wrote and read the piece the bind put there"
        );

        for buffer in [first.0, second.0, old, new] {
            ctx.destroy_buffer_alloc(buffer);
        }
        ctx.destroy_semaphore(lane);
        ctx.destroy_semaphore(gate);
        unsafe { arena.destroy() };
    }

    #[test]
    fn aliased_pool_pages_share_one_piece_until_the_last_holder_leaves() {
        let mut t = table();
        let now = Instant::now();
        let pool = PoolPage {
            pool: 7,
            offset: 2 * PAGE,
        };
        let (a, b) = (PAGE, 5 * PAGE);
        t.map(a, PAGE);
        t.map(b, PAGE);

        let mut next = 100u64;
        let mut more = |_| {
            next += 1;
            Ok(next)
        };

        let p1 = t
            .plan_aliased(&[(a, PAGE)], &HashMap::from([(1, pool)]), now, &mut more)
            .unwrap();
        let piece = p1.binds(PAGE)[0].piece.unwrap();
        t.done(p1, 1);
        let free_after_first = t.counts().1;
        assert_eq!(t.pieces(), 1);

        let p2 = t
            .plan_aliased(&[(b, PAGE)], &HashMap::from([(5, pool)]), now, &mut more)
            .unwrap();
        assert_eq!(p2.binds(PAGE)[0].piece, Some(piece));
        assert_eq!(
            p2.changes(PAGE).collect::<Vec<_>>(),
            [
                Change::Fresh(b, PAGE),
                Change::Joined {
                    at: b,
                    from: a,
                    len: PAGE,
                }
            ]
        );
        t.done(p2, 2);
        assert_eq!(t.counts(), (2, free_after_first, 0));
        assert_eq!(t.pieces(), 1);
        assert_eq!(t.bound(a), Some(piece));
        assert_eq!(t.bound(b), Some(piece));

        t.unmap(a, PAGE, now);
        let later = now + IDLE + Duration::from_secs(1);
        let p3 = t.plan_aliased(&[], &HashMap::new(), later, &mut more).unwrap();
        assert_eq!(
            p3.binds(PAGE),
            [Bind {
                at: a,
                size: PAGE,
                piece: None,
            }]
        );
        t.done(p3, 3);
        assert_eq!(t.counts(), (1, free_after_first, 0));
        assert_eq!(t.pieces(), 1);

        t.unmap(b, PAGE, later);
        let end = later + IDLE + Duration::from_secs(1);
        let p4 = t.plan_aliased(&[], &HashMap::new(), end, &mut more).unwrap();
        t.done(p4, 4);
        assert_eq!(t.counts(), (0, free_after_first, 1));
        assert_eq!(t.pieces(), 0);
        t.settle(4);
        assert_eq!(t.counts(), (0, free_after_first + 1, 0));
    }

    #[test]
    fn reclaiming_a_stale_alias_keeps_the_shared_piece_and_undo_never_frees_it() {
        let mut t = table();
        let now = Instant::now();
        let pool = PoolPage { pool: 9, offset: 0 };
        let (a, b, c) = (PAGE, 2 * PAGE, 3 * PAGE);
        t.map(a, PAGE);
        t.map(b, PAGE);
        t.map(c, PAGE);
        let mut next = 200u64;
        let mut more = |_| {
            next += 1;
            Ok(next)
        };

        let p1 = t
            .plan_aliased(
                &[(a, 2 * PAGE)],
                &HashMap::from([(1, pool), (2, pool)]),
                now,
                &mut more,
            )
            .unwrap();
        let piece = p1.binds(PAGE)[0].piece.unwrap();
        assert_eq!(p1.binds(PAGE).len(), 2);
        assert_eq!(p1.binds(PAGE)[1].piece, Some(piece));
        t.done(p1, 1);
        let free = t.counts().1;
        assert_eq!(t.pieces(), 1);

        let p_undo = t
            .plan_aliased(&[(c, PAGE)], &HashMap::from([(3, pool)]), now, &mut more)
            .unwrap();
        assert_eq!(p_undo.binds(PAGE)[0].piece, Some(piece));
        t.undo(p_undo);
        assert_eq!(t.counts().1, free);

        t.unmap(a, PAGE, now);
        t.map(a, PAGE);
        let p_reclaim = t
            .plan_aliased(
                &[(a, PAGE)],
                &HashMap::from([(1, pool)]),
                now + IDLE / 2,
                &mut more,
            )
            .unwrap();
        assert!(!p_reclaim.needs_bind());
        assert!(!p_reclaim.behind_lanes);
        assert_eq!(
            p_reclaim.changes(PAGE).collect::<Vec<_>>(),
            [Change::Joined {
                at: a,
                from: b,
                len: PAGE,
            }]
        );
        t.done(p_reclaim, 1);
        assert_eq!(t.counts(), (2, free, 0));
        assert_eq!(t.pieces(), 1);
    }

    #[test]
    fn a_piece_is_not_retired_while_an_address_joining_in_the_same_batch_is_bound_to_it() {
        let pool = PoolPage { pool: 3, offset: 0 };
        let (a, b, c) = (PAGE, 5 * PAGE, 9 * PAGE);
        let mut next = 300u64;
        let mut more = |_| {
            next += 1;
            Ok(next)
        };

        let mut t = table();
        let now = Instant::now();
        t.map(a, PAGE);
        let p = t
            .plan_aliased(&[(a, PAGE)], &HashMap::from([(1, pool)]), now, &mut more)
            .unwrap();
        t.done(p, 1);
        let old = t.bound(a);
        t.unmap(a, PAGE, now);
        t.map(a, PAGE);
        t.map(b, PAGE);
        let both = HashMap::from([(1, pool), (5, pool)]);
        let later = now + IDLE / 2;
        let counts = t.counts();
        let p = t
            .plan_aliased(&[(a, PAGE), (b, PAGE)], &both, later, &mut more)
            .unwrap();
        let binds = p.binds(PAGE);
        assert_eq!(binds.len(), 2);
        assert_eq!(binds[0].piece, binds[1].piece);
        assert_ne!(binds[0].piece, old);
        assert_eq!(
            p.changes(PAGE).collect::<Vec<_>>(),
            [Change::Fresh(a, PAGE), Change::Fresh(b, PAGE)]
        );
        t.undo(p);
        assert_eq!(t.counts(), counts);
        assert_eq!(t.bound(a), old);
        let p = t
            .plan_aliased(&[(a, PAGE), (b, PAGE)], &both, later, &mut more)
            .unwrap();
        t.done(p, 2);
        assert_eq!(t.bound(a), t.bound(b));
        assert_eq!(t.pieces(), 1);
        assert_eq!(t.counts().2, 1);
        t.settle(2);
        t.map(c, PAGE);
        let p = t
            .plan_aliased(&[(c, PAGE)], &HashMap::new(), later, &mut more)
            .unwrap();
        assert_ne!(p.binds(PAGE)[0].piece, t.bound(b));

        let mut t = table();
        t.map(a, PAGE);
        t.map(b, PAGE);
        let p = t
            .plan_aliased(&[(a, PAGE)], &HashMap::from([(1, pool)]), now, &mut more)
            .unwrap();
        t.done(p, 1);
        let old = t.bound(a);
        let p = t
            .plan_aliased(
                &[(a, PAGE), (b, PAGE)],
                &HashMap::from([(5, pool)]),
                now,
                &mut more,
            )
            .unwrap();
        let fresh = p.binds(PAGE)[0].piece.unwrap();
        assert_eq!(
            p.binds(PAGE),
            [
                Bind {
                    at: a,
                    size: PAGE,
                    piece: Some(fresh),
                },
                Bind {
                    at: b,
                    size: PAGE,
                    piece: old,
                },
            ]
        );
        assert_eq!(
            p.copies(PAGE),
            [Copy {
                at: a,
                size: PAGE,
                to: fresh,
            }]
        );
        assert!(p.behind_lanes);
        assert_eq!(
            p.changes(PAGE).collect::<Vec<_>>(),
            [
                Change::Fresh(b, PAGE),
                Change::Joined {
                    at: b,
                    from: a,
                    len: PAGE,
                }
            ]
        );
        t.done(p, 2);
        assert_ne!(t.bound(a), t.bound(b));
        assert_eq!(t.pieces(), 2);
        t.unmap(a, PAGE, now);
        let p = t
            .plan_aliased(&[], &HashMap::new(), now + IDLE, &mut more)
            .unwrap();
        t.done(p, 3);
        assert_eq!(t.bound(b), old);
        assert_eq!(t.pieces(), 1);
        assert_eq!(t.counts().2, 1);
    }

    #[test]
    fn a_private_page_whose_pool_page_already_has_a_piece_keeps_its_own() {
        let pool = PoolPage { pool: 4, offset: 0 };
        let (a, b, c) = (PAGE, 5 * PAGE, 9 * PAGE);
        let mut t = table();
        let now = Instant::now();
        let mut next = 400u64;
        let mut more = |_| {
            next += 1;
            Ok(next)
        };
        t.map(a, PAGE);
        t.map(b, PAGE);
        t.map(c, PAGE);
        let p = t
            .plan_aliased(
                &[(a, PAGE), (b, PAGE), (c, PAGE)],
                &HashMap::new(),
                now,
                &mut more,
            )
            .unwrap();
        t.done(p, 1);
        let before = [t.bound(a), t.bound(b), t.bound(c)];

        let p = t
            .plan_aliased(
                &[(a, PAGE), (b, PAGE)],
                &HashMap::from([(1, pool), (5, pool)]),
                now,
                &mut more,
            )
            .unwrap();
        assert!(!p.needs_bind());
        t.done(p, 2);
        let p = t
            .plan_aliased(&[(c, PAGE)], &HashMap::from([(9, pool)]), now, &mut more)
            .unwrap();
        assert!(!p.needs_bind());
        t.done(p, 3);
        assert_eq!([t.bound(a), t.bound(b), t.bound(c)], before);
        assert_eq!(t.pieces(), 3);
    }

    #[test]
    fn empty_chunks_beyond_one_spare_are_returned_to_the_card() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        let no_lanes = lanes(&stops);
        let len = CHUNK + PAGE;
        arena.map(0, len);
        assert_eq!(arena.flush(&[(0, len)], &no_lanes), Ok(1));
        assert_eq!(card.0.lock().unwrap().chunks, 2);
        assert_eq!(arena.piece_bytes(), len);

        arena.unmap(0, len);
        card.at(IDLE);
        assert_eq!(arena.flush(&[], &no_lanes), Ok(2));
        assert_eq!(arena.counts().0, 0);
        assert_eq!(arena.piece_bytes(), 0);
        assert!(card.0.lock().unwrap().freed.is_empty());

        card.0.lock().unwrap().reached = 2;
        assert_eq!(arena.flush(&[], &no_lanes), Ok(2));
        assert_eq!(card.0.lock().unwrap().freed.len(), 1);
        assert_eq!(arena.counts(), (0, (CHUNK / PAGE) as usize, 0));
    }

    #[test]
    fn more_failing_waits_on_leaving_pieces_before_giving_up() {
        let (arena, card) = arena();
        let stops = std::cell::Cell::new(0);
        let no_lanes = lanes(&stops);
        arena.map(0, CHUNK);
        assert_eq!(arena.flush(&[(0, CHUNK)], &no_lanes), Ok(1));
        assert_eq!(arena.counts(), ((CHUNK / PAGE) as usize, 0, 0));

        arena.unmap(0, PAGE);
        card.at(IDLE);
        assert_eq!(arena.flush(&[], &no_lanes), Ok(2));
        assert_eq!(arena.counts(), ((CHUNK / PAGE) as usize - 1, 0, 1));

        card.0.lock().unwrap().refuse_memory = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
        arena.map(CHUNK, PAGE);
        assert_eq!(arena.flush(&[(CHUNK, PAGE)], &no_lanes), Ok(3));
        assert_eq!(card.0.lock().unwrap().waited_for, vec![2]);
        assert_eq!(card.0.lock().unwrap().chunks, 1);
        assert_eq!(arena.counts(), ((CHUNK / PAGE) as usize, 0, 0));
    }

    /// Places as copy runs take them: a few destinations, mostly in order,
    /// some touching, some overlapping, nested or repeated (yotikz Y2's fuzz
    /// generator, for the sort+sweep port).
    fn place_copies(seed: &mut u64, n: usize, span: u64) -> Vec<(usize, u64, u64)> {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let mut out = Vec::with_capacity(n);
        let mut at = 0;
        for _ in 0..n {
            let to = (next() % 3) as usize * 0x1000;
            at = match next() % 4 {
                0 => next() % span,
                1 => at,
                _ => at + next() % 64,
            } % span;
            out.push((to, at, 1 + next() % 96));
        }
        out
    }

    #[test]
    fn the_runs_are_those_of_the_tree_of_bytes() {
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        for round in 0..4000 {
            let n = 1 + round % 300;
            let span = [64, 512, 4096, 1 << 20][round % 4];
            let c = place_copies(&mut seed, n, span);
            assert_eq!(copy_runs(&c), copy_runs_by_spans(&c), "copies {c:?}");
        }
    }

    #[test]
    fn a_copy_all_later_ones_write_is_left_out_and_an_overlap_begins_a_run() {
        let c = [(1, 0, 10), (1, 0, 4), (1, 4, 6), (1, 20, 5), (1, 22, 5), (2, 22, 5)];
        assert_eq!(copy_runs(&c), vec![vec![1, 2, 3], vec![4, 5]]);
        assert_eq!(copy_runs_by_spans(&c), vec![vec![1, 2, 3], vec![4, 5]]);
    }

    #[test]
    fn joined_merges_only_continuations() {
        let piece = |memory, offset| Piece { memory, offset };
        let copies = [
            Copy { at: 0x1000, size: 0x100, to: piece(7, 0x0) },
            Copy { at: 0x1100, size: 0x100, to: piece(7, 0x100) },
            Copy { at: 0x2000, size: 0x50, to: piece(7, 0x300) },
            Copy { at: 0x1200, size: 0x100, to: piece(9, 0x0) },
        ];
        let calls = joined(&copies, &[2, 1, 0, 3]);
        assert_eq!(calls, vec![(0, 0x200), (2, 0x50), (3, 0x100)]);
    }

    #[test]
    fn copy_runs_sgs_gate_defaults_on() {
        assert!(copy_runs_sgs_value(None));
        assert!(copy_runs_sgs_value(Some("1")));
        assert!(copy_runs_sgs_value(Some("off")));
        assert!(!copy_runs_sgs_value(Some("0")));
        assert!(!copy_runs_sgs_value(Some(" 0 ")));
    }
}
