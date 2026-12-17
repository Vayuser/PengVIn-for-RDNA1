//! What it does not do: a byte the CPU writes again with the value it had at the last copy, over
//! one the card wrote since, keeps the card's; and what the card writes never comes back to RAM.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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
    fn cpu(&self) -> Vec<View>;
    fn card(&self, at: u64, end: u64) -> Vec<View>;
    fn read(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult>;
    fn write_pool(&self, _pool: u64, _offset: u64, _bytes: &[u8]) -> Result<bool, VkResult> {
        Ok(false)
    }
    /// The card memory and offset in it that `page` is bound to, the same for every address that
    /// shares the piece.
    fn piece_of(&self, _page: u64) -> Option<(u64, u64)> {
        None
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

pub trait Watch {
    fn written(&mut self, at: u64, end: u64) -> Written;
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

pub struct FeedSnapshot {
    pub shadowed: Vec<(u64, u64)>,
    pub held: Duration,
}

#[derive(Default)]
struct Pages {
    shadows: Shadows,
    claimed: Ranges,
    initialized: Ranges,
    announced: Ranges,
    whole: BTreeSet<u64>,
    carry: BTreeMap<u64, BTreeMap<u64, bool>>,
    counts: Counts,
    interval_unwatched_preads: u64,
    interval_unwatched_lookups: u64,
    interval_unwatched_subs: u64,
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

#[derive(Default)]
struct Batch {
    staged: Vec<u8>,
    regions: Vec<Region>,
    shadows: Vec<(u64, (u64, u64))>,
    shadow_bytes: Vec<u8>,
    initialized: Vec<u64>,
    dropped: Vec<u64>,
    whole: u64,
    compared: u64,
    unwatched_preads: u64,
    unwatched_lookups: u64,
    unread: u64,
}

#[derive(Default)]
struct Planned {
    work: Vec<(u64, Kind)>,
    saw_unwatched: bool,
    unwatched_ranges: u64,
    unwatched_lookups: u64,
}

impl Batch {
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

fn changed(was: &[u8], now: &[u8]) -> Ranges {
    let mut runs = Vec::new();
    let mut k = 0;
    while k < now.len() {
        if k + 8 <= now.len() && was[k..k + 8] == now[k..k + 8] {
            k += 8;
            continue;
        }
        if was[k] == now[k] {
            k += 1;
            continue;
        }
        let start = k;
        while k < now.len() && was[k] != now[k] {
            k += 1;
        }
        runs.push((start as u64, k as u64));
    }
    Ranges(runs)
}

/// The pool offsets the CPU wrote since the last flush, by pool, each with whether it was found
/// without the watch.
type Marked = BTreeMap<u64, BTreeMap<u64, bool>>;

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
                        self.whole.remove(&dst);
                    } else if kept.initialized.contains(&src)
                        || (!fresh && self.initialized.contains(src))
                    {
                        if self.claimed.contains(dst) {
                            self.initialized.insert(dst, dst + PAGE);
                            self.whole.remove(&dst);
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
                    self.whole.extend(pages(view.at, view.end));
                }
            }
            Change::Taken(at, len) => {
                let end = at.saturating_add(len);
                self.forget(at, end);
                self.announced.remove(at, end);
                let owed: Vec<u64> = self.whole.range(at..end).copied().collect();
                for page in owed {
                    self.whole.remove(&page);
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
            .get(pool)
            .is_some_and(|offsets| offsets.contains_key(offset));
        if pending || self.announced.over(page, page + PAGE).next().is_some() {
            return;
        }
        self.shadows.insert(page, (*pool, *offset), bytes);
        self.whole.remove(&page);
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
        let mut saw_unwatched = found.values().any(|offsets| offsets.values().any(|&u| u));
        let mut unwatched_ranges = 0u64;
        let views = self.watch_views(title.cpu());
        let mut next = 0;
        for (at, end) in runs(&views) {
            let listed = watch.written(at, end);
            let first = next;
            while next < views.len() && views[next].at < end {
                next += 1;
            }
            let views = &views[first..next];
            let mut mark = |view: &View, page: u64, unwatched: bool| {
                let entry = found
                    .entry(view.pool)
                    .or_default()
                    .entry(view.offset(page))
                    .or_insert(false);
                *entry |= unwatched;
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

    fn card_wrote(&mut self, title: &dyn Title, view: View, from: u64, src: &[u8]) {
        let to = from + src.len() as u64;
        let mut card = None;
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
    }

    /// A page joining a piece is read before the CPU's writes are scanned, and the changes run
    /// after: a write lands in the scan, which leaves the page whole, or after the read, where
    /// the next scan finds it different from what was taken as sent.
    fn work(&mut self, changes: &[Change], title: &dyn Title, watch: &mut dyn Watch) -> Planned {
        let baselines = self.baselines(changes, title);
        let (written, saw_unwatched, unwatched_ranges) = self.written(title, watch);
        self.changes(changes, title, &written, &baselines);
        let mut work: Vec<(u64, Kind)> =
            self.whole.iter().map(|&page| (page, Kind::Whole)).collect();
        for &(at, end) in &self.claimed.0 {
            work.extend(self.shadows.over(at, end).map(|page| (page, Kind::Handoff)));
        }
        let card_views = title.card(0, u64::MAX);
        let unwatched_lookups = u64::from(saw_unwatched);
        for view in &card_views {
            let Some(offsets) = written.get(&view.pool) else {
                continue;
            };
            let from = view.offset(view.at);
            for (&offset, &unwatched) in offsets.range(from..from + (view.end - view.at)) {
                let page = offset.wrapping_sub(view.delta);
                if self.shadows.contains(page)
                    && !self.whole.contains(&page)
                    && !self.claimed.contains(page)
                {
                    let pool = view.pool;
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
        if !self.announced.0.is_empty() {
            self.announced = Ranges(overlap(&self.announced.0, &runs(&card_views)));
            for (at, end) in page_runs(&self.announced.0) {
                work.extend(pages(at, end).map(|page| (page, Kind::Announced)));
            }
        }
        work.sort_unstable_by_key(|&(page, kind)| (page, matches!(kind, Kind::Announced)));
        work.dedup_by_key(|&mut (page, _)| page);
        Planned {
            work,
            saw_unwatched,
            unwatched_ranges,
            unwatched_lookups,
        }
    }

    fn read_page(
        &self,
        title: &dyn Title,
        view: &View,
        page: u64,
        kind: Kind,
        now: &mut [u8],
    ) -> Result<Option<Ranges>, VkResult> {
        let announced = self.announced.over(page, page + PAGE);
        if matches!(kind, Kind::Announced) {
            if let Some(was) = self.shadows.get(page) {
                now.copy_from_slice(was);
            }
            let mut runs = Vec::new();
            for (at, end) in announced {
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
            return Ok(Some(Ranges(runs)));
        }
        if !title.read(view.pool, view.offset(page), now)? {
            return Ok(None);
        }
        if matches!(kind, Kind::Whole) {
            return Ok(Some(Ranges(vec![(0, PAGE)])));
        }
        let was = self
            .shadows
            .get(page)
            .expect("a compared page has a shadow");
        let mut runs = changed(was, now);
        if matches!(kind, Kind::Changed { .. }) && runs.0.len() > MAX_PAGE_RUNS {
            let spans = &runs.0;
            runs = Ranges(vec![(spans[0].0, spans[spans.len() - 1].1)]);
        }
        for (at, end) in announced {
            runs.insert(at - page, end - page);
        }
        Ok(Some(runs))
    }

    fn stage(
        &mut self,
        title: &dyn Title,
        work: &[(u64, Kind)],
        mut next: usize,
        budget: usize,
        batch: &mut Batch,
    ) -> Result<usize, VkResult> {
        let mut now = vec![0u8; PAGE as usize];
        let mut views = title.card(0, u64::MAX).into_iter().peekable();
        let mut saw_unwatched = false;
        // Two regions of one copy must not write the same card bytes, so a run already staged
        // through another address of the same piece is not staged again. That address's copy
        // takes the staged bytes, which a CPU write between the two reads may have changed.
        let mut staged: HashMap<(u64, u64), Vec<(u64, u64, usize)>> = HashMap::new();
        while let Some(&(page, kind)) = work.get(next) {
            let unwatched = matches!(
                kind,
                Kind::Changed {
                    unwatched: true,
                    ..
                }
            );
            while views.next_if(|view| view.end <= page).is_some() {}
            let Some(view) = views.peek().filter(|view| view.at <= page) else {
                saw_unwatched |= unwatched;
                batch.dropped.push(page);
                next += 1;
                continue;
            };
            let Some(runs) = self.read_page(title, view, page, kind, &mut now)? else {
                if unwatched {
                    saw_unwatched = true;
                    batch.unwatched_preads += 1;
                }
                batch.unread += 1;
                batch.dropped.push(page);
                next += 1;
                continue;
            };
            let piece = title.piece_of(page);
            let before = piece.and_then(|piece| staged.get(&piece));
            let changed = !runs.0.is_empty() || before.is_some_and(|before| !before.is_empty());
            let send = match before {
                Some(before) => {
                    let mut before: Vec<(u64, u64)> =
                        before.iter().map(|&(start, end, _)| (start, end)).collect();
                    before.sort_unstable();
                    subtract(&runs.0, &before)
                }
                None => runs.0,
            };
            let bytes: usize = send
                .iter()
                .map(|&(start, end)| (end - start) as usize)
                .sum();
            if !batch.staged.is_empty()
                && (batch.staged.len() + bytes > budget
                    || batch.regions.len() + send.len() > MAX_REGIONS)
            {
                break;
            }
            if unwatched {
                saw_unwatched = true;
                batch.unwatched_preads += 1;
            }
            match kind {
                Kind::Whole => batch.whole += 1,
                Kind::Changed { .. } | Kind::Handoff => batch.compared += 1,
                Kind::Announced => {}
            }
            let mut done = piece.map(|piece| staged.entry(piece).or_default());
            for &(start, end, from) in done.iter().flat_map(|done| done.iter()) {
                let len = (end - start) as usize;
                now[start as usize..end as usize].copy_from_slice(&batch.staged[from..from + len]);
            }
            for &(start, end) in &send {
                if let Some(done) = &mut done {
                    done.push((start, end, batch.staged.len()));
                }
                batch.push(&now[start as usize..end as usize], page + start);
            }
            if matches!(kind, Kind::Handoff)
                || (matches!(kind, Kind::Whole) && self.claimed.contains(page))
            {
                batch.initialized.push(page);
            } else if changed && (matches!(kind, Kind::Whole) || self.shadows.contains(page)) {
                batch.shadows.push((page, (view.pool, view.offset(page))));
                batch.shadow_bytes.extend_from_slice(&now);
            }
            next += 1;
        }
        if saw_unwatched {
            batch.unwatched_lookups += 1;
        }
        Ok(next)
    }

    fn sent(&mut self, batch: Batch) {
        self.counts.whole += batch.whole;
        self.counts.unread += batch.unread;
        self.counts.compared += batch.compared;
        self.counts.bytes += batch.staged.len() as u64;
        self.counts.unwatched_preads += batch.unwatched_preads;
        self.interval_unwatched_preads += batch.unwatched_preads;
        self.counts.unwatched_lookups += batch.unwatched_lookups;
        self.interval_unwatched_lookups += batch.unwatched_lookups;
        for page in batch.dropped {
            self.whole.remove(&page);
            if self.claimed.contains(page) {
                self.shadows.remove(page);
            }
        }
        for page in batch.initialized {
            self.whole.remove(&page);
            self.shadows.remove(page);
            self.initialized.insert(page, page + PAGE);
        }
        let bytes = batch.shadow_bytes.chunks_exact(PAGE as usize);
        for ((page, shows), bytes) in batch.shadows.into_iter().zip(bytes) {
            self.whole.remove(&page);
            self.shadows.insert(page, shows, bytes);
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
        tracing::info!(
            shadow_mib = (self.shadows.len() as u64 * PAGE) >> 20,
            shadow_held_mib = self.shadows.held() >> 20,
            shadow_zero_mib = self.shadows.zeros() >> 20,
            shadow_chunks_mib = self.shadows.chunks_held() >> 20,
            card_shown_mib = shown >> 20,
            card_distinct_mib = distinct >> 20,
            card_pieces_mib = pieces >> 20,
            owed_pages = self.whole.len(),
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
                let entry = self
                    .carry
                    .entry(pool)
                    .or_default()
                    .entry(offset)
                    .or_insert(false);
                *entry |= unwatched;
            }
        }
    }
}

struct Inner<C, W> {
    copies: C,
    watch: W,
    pages: Pages,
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
        self.inner().pages.claimed.insert(at, end);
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
            value,
            said,
        } = &mut *inner;
        let retry = std::mem::replace(&mut pages.announced, announced);
        for (at, end) in retry.0 {
            pages.announced.insert(at, end);
        }
        let started = Instant::now();
        let mut planned = Planned::default();
        let mut sub_unwatched_preads = 0u64;
        let mut sub_unwatched_lookups = 0u64;
        let t_work = Instant::now();
        held(&mut |title| planned = pages.work(&changes, title, watch));
        let work_d = t_work.elapsed();
        let mut stage_d = Duration::ZERO;
        let mut send_d = Duration::ZERO;
        let mut sent_d = Duration::ZERO;
        let mut batches = 0u64;
        let mut bytes_sent = 0u64;
        let budget = copies.budget();
        let mut behind: Option<Vec<(VkSemaphore, u64)>> = None;
        let mut sent_any = false;
        let mut next = 0;
        let log_slow = |batches: u64,
                        pages: usize,
                        bytes_sent: u64,
                        work_d: Duration,
                        stage_d: Duration,
                        send_d: Duration,
                        sent_d: Duration,
                        waited: bool| {
            let total = started.elapsed();
            if batches > 1 || total.as_millis() >= 50 {
                tracing::info!(
                    batches,
                    pages,
                    bytes_mib = bytes_sent >> 20,
                    work_ms = work_d.as_millis() as u64,
                    stage_ms = stage_d.as_millis() as u64,
                    send_ms = send_d.as_millis() as u64,
                    sent_ms = sent_d.as_millis() as u64,
                    total_ms = total.as_millis() as u64,
                    waited,
                    "title memory: the feed flush"
                );
            }
        };
        while next < planned.work.len() {
            let first = next;
            let mut batch = Batch::default();
            let mut staged = Ok(first);
            let asked = pengvin_probe::now();
            let t_stage = Instant::now();
            held(&mut |title| {
                staged = pages.stage(title, &planned.work, first, budget, &mut batch)
            });
            stage_d += t_stage.elapsed();
            batches += 1;
            match staged {
                Ok(after) => next = after,
                Err(result) => {
                    pages.unsent(&planned.work[first..]);
                    return Err(result);
                }
            }
            if batch.regions.is_empty() {
                sub_unwatched_preads += batch.unwatched_preads;
                sub_unwatched_lookups += batch.unwatched_lookups;
                let t_sent = Instant::now();
                pages.sent(batch);
                sent_d += t_sent.elapsed();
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
            let t_send = Instant::now();
            let sent = copies.send(&batch.staged, &batch.regions, &waits, *value + 1);
            send_d += t_send.elapsed();
            match sent {
                Ok(SendResult::Ok) => {}
                Ok(SendResult::Wait(sem, val)) => {
                    pages.unsent(&planned.work[first..]);
                    log_slow(
                        batches,
                        planned.work.len(),
                        bytes_sent,
                        work_d,
                        stage_d,
                        send_d,
                        sent_d,
                        true,
                    );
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
            bytes_sent += batch.staged.len() as u64;
            pengvin_probe::emit!(Move {
                cause: pengvin_probe::facts::Cause::Upload,
                what: *value,
                bytes: batch.staged.len() as u64,
                from: pengvin_probe::facts::Place::Ram,
                to: pengvin_probe::facts::Place::Vram,
                asked,
                done: 0,
            });
            sub_unwatched_preads += batch.unwatched_preads;
            sub_unwatched_lookups += batch.unwatched_lookups;
            let t_sent = Instant::now();
            pages.sent(batch);
            sent_d += t_sent.elapsed();
        }
        log_slow(
            batches,
            planned.work.len(),
            bytes_sent,
            work_d,
            stage_d,
            send_d,
            sent_d,
            false,
        );
        pages.announced = Ranges::default();
        if planned.saw_unwatched {
            pages.counts.unwatched += planned.unwatched_ranges;
            pages.counts.unwatched_subs += 1;
            pages.interval_unwatched_subs += 1;
            pages.counts.unwatched_lookups += planned.unwatched_lookups;
            pages.interval_unwatched_lookups += planned.unwatched_lookups;
            sub_unwatched_lookups += planned.unwatched_lookups;
        }
        if (sent_any || planned.saw_unwatched) && said.is_none_or(|said| said.elapsed() >= SAY) {
            *said = Some(Instant::now());
            let mut shown = (0, 0, 0);
            held(&mut |title| {
                let (all, distinct) = shared(&title.card(0, u64::MAX));
                shown = (all, distinct, title.piece_bytes());
            });
            pages.say(sub_unwatched_preads, sub_unwatched_lookups, shown);
        }
        Ok(Flushed::Ready(self.wait()))
    }

    pub fn counts(&self) -> (usize, usize, Counts) {
        let inner = self.inner();
        let pages = &inner.pages;
        (pages.shadows.len(), pages.whole.len(), pages.counts)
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
