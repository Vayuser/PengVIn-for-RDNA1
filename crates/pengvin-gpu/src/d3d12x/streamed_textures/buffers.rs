use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Weak};
use pengvin_probe::Mutex;

use super::{Premise, Premises, locked};

pub(super) struct Memory {
    at: *mut u8,
    len: usize,
    cap: usize,
    shelf: Weak<Shelf>,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read once out of
// its `Arc`, when no request holds it and requests that did not fail have
// covered every byte ([`Buffers::ended`]): what no request wrote is never read.
unsafe impl Send for Memory {}
// SAFETY: as above.
unsafe impl Sync for Memory {}

impl Memory {
    pub(super) fn taken(len: usize, shelf: Weak<Shelf>) -> Arc<Memory> {
        let at = super::spare::take(len);
        let cap = super::spare::capacity(len);
        if let Some(shelf) = shelf.upgrade() {
            shelf.read_bytes.fetch_add(len as u64, Relaxed);
        }
        Arc::new(Memory { at, len, cap, shelf })
    }

    pub(super) fn at(&self) -> *mut u8 {
        self.at
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// # Safety
    /// No request writes them: `self` is out of its `Arc`, so no [`Hold`]
    /// names it. Requests have written every byte: the memory is not zeroed
    /// when taken.
    pub(super) unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `taken`'s allocation, live while `self` is; the caller's
        // word that nothing writes it and every byte was written.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        let raw = Raw {
            at: self.at,
            len: self.len,
            cap: self.cap,
        };
        match self.shelf.upgrade() {
            Some(shelf) => {
                shelf.read_bytes.fetch_sub(self.len as u64, Relaxed);
                shelf.bury(raw)
            }
            None => drop(raw),
        }
    }
}

struct Raw {
    at: *mut u8,
    len: usize,
    cap: usize,
}

// SAFETY: plain heap memory no one writes or reads any more, only freed.
unsafe impl Send for Raw {}

impl Drop for Raw {
    fn drop(&mut self) {
        super::spare::give(self.at, self.cap);
    }
}

pub(super) const KEPT: usize = 1024;
pub(super) const KEPT_BYTES: usize = 64 << 20;

pub(super) const GONE_RANGES: usize = 4096;

#[derive(Default)]
pub(super) struct Gone {
    at: BTreeMap<usize, usize>,
}

impl Gone {
    pub(super) fn add(&mut self, start: usize, len: usize) {
        let end = start.saturating_add(len);
        cover(&mut self.at, start, end);
        if self.at.len() <= GONE_RANGES {
            return;
        }
        let (&s, &e) = self.at.range(..=start).next_back().expect("just added");
        let before = self.at.range(..s).next_back().map(|(&a, &b)| (a, b));
        let after = self.at.range(e..).next().map(|(&a, &b)| (a, b));
        let (from, to) = match (before, after) {
            (Some(b), Some(a)) if s - b.1 <= a.0 - e => (b.0, e),
            (Some(_), Some(a)) => (s, a.1),
            (Some(b), None) => (b.0, e),
            (None, Some(a)) => (s, a.1),
            (None, None) => return,
        };
        cover(&mut self.at, from, to);
    }

    pub(super) fn meets(&self, at: usize, end: usize) -> bool {
        self.at
            .range(..end)
            .next_back()
            .is_some_and(|(_, &e)| e > at)
    }

    pub(super) fn len(&self) -> usize {
        self.at.len()
    }
}

#[derive(Default)]
struct Graves {
    at: BTreeMap<usize, Grave>,
    kept: VecDeque<usize>,
    bytes: usize,
    gone: Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Past {
    No,
    Grave,
    Gone,
}

struct Grave {
    len: usize,
    raw: Option<Raw>,
}

pub struct Hold {
    pub(super) shelf: Arc<Shelf>,
    pub(super) memory: Option<Arc<Memory>>,
    pub(super) from: usize,
    pub(super) len: usize,
}

impl Hold {
    pub fn at(&self) -> *mut u8 {
        self.memory
            .as_ref()
            .map_or(std::ptr::null_mut(), |m| m.at.wrapping_add(self.from))
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(memory) = self.memory.take() {
            self.shelf.unrun(memory, self.from, self.len);
        }
    }
}

pub enum Destination {
    Title,
    Buffer(Hold),
    Refused,
}

pub(super) const BUFFER_SHARDS: usize = 64;

pub(super) fn buffer_shard_of(start: usize) -> usize {
    ((start >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15u64 as usize) >> (usize::BITS - 6))
        & (BUFFER_SHARDS - 1)
}

#[inline]
fn span_excludes(min: usize, max: usize, at: usize, len: usize) -> bool {
    if min >= max {
        return true;
    }
    let end = at.saturating_add(len);
    (len > 0 && end <= min) || (len == 0 && at < min) || at >= max
}

#[repr(align(64))]
pub(super) struct BufferShard {
    count: AtomicUsize,
    min_addr: AtomicUsize,
    max_end: AtomicUsize,
    pub(super) buffers: Mutex<Buffers>,
}

impl BufferShard {
    fn new() -> Self {
        Self {
            count: AtomicUsize::new(0),
            min_addr: AtomicUsize::new(usize::MAX),
            max_end: AtomicUsize::new(0),
            buffers: Mutex::new(Buffers::default()),
        }
    }

    fn outside_span(&self, at: usize, len: usize) -> bool {
        if self.count.load(Acquire) == 0 {
            return true;
        }
        span_excludes(
            self.min_addr.load(Acquire),
            self.max_end.load(Acquire),
            at,
            len,
        )
    }
}

pub(super) enum Lookup {
    Buffer(Hold),
    Title,
    Refused { freed: bool, landed: bool },
}

#[derive(Default)]
pub(super) struct Buffers {
    pub(super) open: BTreeMap<usize, Buffer>,
    pub(super) draining: BTreeMap<usize, Buffer>,
}

pub(super) struct Whole {
    pub(super) handle: u64,
    pub(super) change: Option<u64>,
    pub(super) offset: u64,
    pub(super) memory: Memory,
    pub(super) failed: bool,
    pub(super) unrun: bool,
}

impl Buffers {
    pub(super) fn get_mut(&mut self, start: usize) -> Option<(&mut Buffer, bool)> {
        match self.open.get_mut(&start) {
            Some(b) => Some((b, false)),
            None => self.draining.get_mut(&start).map(|b| (b, true)),
        }
    }

    pub(super) fn ended(&mut self, start: usize) -> (Option<Whole>, usize) {
        let mut waits = 0;
        if self
            .open
            .get(&start)
            .is_some_and(|b| b.covered >= b.memory.len())
            && let Some(b) = self.open.remove(&start)
        {
            waits = Arc::strong_count(&b.memory) - 1;
            self.draining.insert(start, b);
        }
        let Some(b) = self.draining.remove(&start) else {
            return (None, 0);
        };
        match Arc::try_unwrap(b.memory) {
            Ok(memory) => (
                Some(Whole {
                    handle: b.handle,
                    change: b.change,
                    offset: b.offset,
                    memory,
                    failed: b.failed,
                    unrun: b.unrun,
                }),
                0,
            ),
            Err(memory) => {
                self.draining.insert(start, Buffer { memory, ..b });
                (None, waits)
            }
        }
    }

    fn span(&self) -> (usize, usize) {
        let mut min = usize::MAX;
        let mut max = 0usize;
        for (&a, b) in self.open.iter().chain(self.draining.iter()) {
            min = min.min(a);
            max = max.max(a.saturating_add(b.memory.len()));
        }
        (min, max)
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.open.is_empty() && self.draining.is_empty()
    }

    #[cfg(test)]
    pub(super) fn values(&self) -> impl Iterator<Item = &Buffer> {
        self.open.values().chain(self.draining.values())
    }
}

pub(super) struct Buffer {
    pub(super) handle: u64,
    pub(super) change: Option<u64>,
    pub(super) offset: u64,
    pub(super) memory: Arc<Memory>,
    pub(super) landed: BTreeMap<usize, usize>,
    pub(super) covered: usize,
    pub(super) failed: bool,
    pub(super) unrun: bool,
}

pub(super) struct Shelf {
    pub(super) shards: [BufferShard; BUFFER_SHARDS],
    min_addr: AtomicUsize,
    max_end: AtomicUsize,
    pub(super) buffered: AtomicU64,
    unrun: AtomicBool,
    unrun_list: Mutex<Vec<(u64, u64)>>,
    pub(super) premises: Premises,
    graves: Mutex<Graves>,
    pub(super) graves_len: AtomicU64,
    pub(super) gone: AtomicBool,
    pub(super) freed_refused: AtomicU64,
    pub(super) past_graves: AtomicU64,
    pub(super) read_bytes: AtomicU64,
    pub(super) grave_bytes: AtomicU64,
}

impl Shelf {
    pub(super) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| BufferShard::new()),
            min_addr: AtomicUsize::new(usize::MAX),
            max_end: AtomicUsize::new(0),
            buffered: AtomicU64::new(0),
            unrun: AtomicBool::new(false),
            unrun_list: Mutex::new(Vec::new()),
            premises: Premises::new(),
            graves: Mutex::new(Graves::default()),
            graves_len: AtomicU64::new(0),
            gone: AtomicBool::new(false),
            freed_refused: AtomicU64::new(0),
            past_graves: AtomicU64::new(0),
            read_bytes: AtomicU64::new(0),
            grave_bytes: AtomicU64::new(0),
        }
    }

    pub(super) fn insert(&self, start: usize, buffer: Buffer) {
        let end = start.saturating_add(buffer.memory.len());
        self.min_addr.fetch_min(start, Release);
        self.max_end.fetch_max(end, Release);
        let shard = &self.shards[buffer_shard_of(start)];
        {
            let mut buffers = locked(&shard.buffers);
            buffers.open.insert(start, buffer);
            shard.min_addr.fetch_min(start, Release);
            shard.max_end.fetch_max(end, Release);
            shard.count.fetch_add(1, Release);
        }
        self.buffered.fetch_add(1, Release);
    }

    fn outside_span(&self, at: usize, len: usize) -> bool {
        span_excludes(
            self.min_addr.load(Acquire),
            self.max_end.load(Acquire),
            at,
            len,
        )
    }

    fn probe_shard(
        self: &Arc<Self>,
        buffers: &Buffers,
        at: usize,
        len: usize,
        end: usize,
    ) -> Option<Lookup> {
        // A buffer whose every byte has landed and that waits for a
        // request still holding it is named by no new request.
        let draining = buffers
            .draining
            .range(..end)
            .next_back()
            .is_some_and(|(&a, b)| a + b.memory.len() > at);
        if draining {
            return Some(Lookup::Refused {
                freed: false,
                landed: true,
            });
        }
        let open = &buffers.open;
        let before = open
            .range(..=at)
            .next_back()
            .filter(|&(&a, b)| a + b.memory.len() > at);
        let after = open.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len() => Some(Lookup::Buffer(Hold {
                shelf: self.clone(),
                memory: Some(b.memory.clone()),
                from: at - a,
                len,
            })),
            (None, None) => None,
            _ => Some(Lookup::Refused {
                freed: false,
                landed: false,
            }),
        }
    }

    pub(super) fn lookup(self: &Arc<Self>, at: usize, len: usize) -> Lookup {
        if self.outside_span(at, len) {
            return Lookup::Title;
        }
        let end = at.saturating_add(len);
        let primary = buffer_shard_of(at);
        if !self.shards[primary].outside_span(at, len) {
            let buffers = locked(&self.shards[primary].buffers);
            if let Some(hit) = self.probe_shard(&buffers, at, len, end) {
                return hit;
            }
        }
        if self.buffered.load(Acquire) > 0 {
            for (s, shard) in self.shards.iter().enumerate() {
                if s == primary || shard.outside_span(at, len) {
                    continue;
                }
                let buffers = locked(&shard.buffers);
                if let Some(hit) = self.probe_shard(&buffers, at, len, end) {
                    return hit;
                }
            }
        }
        match self.past(at, end.max(at.saturating_add(1))) {
            Past::Grave => Lookup::Refused {
                freed: true,
                landed: false,
            },
            Past::Gone => {
                self.past_graves.fetch_add(1, Relaxed);
                Lookup::Title
            }
            Past::No => Lookup::Title,
        }
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.shards.iter().all(|s| locked(&s.buffers).is_empty())
    }

    #[cfg(test)]
    pub(super) fn buffers_of_handle(&self, handle: u64) -> usize {
        self.shards
            .iter()
            .map(|s| {
                locked(&s.buffers)
                    .values()
                    .filter(|b| b.handle == handle)
                    .count()
            })
            .sum()
    }

    #[cfg(test)]
    pub(super) fn shard(&self, start: usize) -> &Mutex<Buffers> {
        &self.shards[buffer_shard_of(start)].buffers
    }

    pub(super) fn past(&self, at: usize, end: usize) -> Past {
        if self.graves_len.load(Relaxed) == 0 && !self.gone.load(Relaxed) {
            return Past::No;
        }
        let graves = locked(&self.graves);
        if graves
            .at
            .range(..end)
            .next_back()
            .is_some_and(|(&a, g)| a + g.len > at)
        {
            Past::Grave
        } else if graves.gone.meets(at, end) {
            Past::Gone
        } else {
            Past::No
        }
    }

    fn mourn(&self, start: usize, len: usize) {
        let mut graves = locked(&self.graves);
        graves.at.insert(start, Grave { len, raw: None });
        self.graves_len.store(graves.at.len() as u64, Release);
    }

    fn bury(&self, raw: Raw) {
        let mut freed = Vec::new();
        {
            let mut graves = locked(&self.graves);
            let Graves {
                at,
                kept,
                bytes,
                gone,
            } = &mut *graves;
            match at.get_mut(&(raw.at as usize)) {
                Some(grave @ Grave { raw: None, .. }) => {
                    kept.push_back(raw.at as usize);
                    *bytes += raw.len;
                    grave.raw = Some(raw);
                }
                _ => freed.push(raw),
            }
            while kept.len() > KEPT || *bytes > KEPT_BYTES {
                let Some(start) = kept.pop_front() else { break };
                if let Some(raw) = at.remove(&start).and_then(|g| g.raw) {
                    *bytes -= raw.len;
                    gone.add(start, raw.len);
                    freed.push(raw);
                }
            }
            self.gone.store(gone.len() > 0, Release);
            self.graves_len.store(at.len() as u64, Release);
            self.grave_bytes.store(*bytes as u64, Relaxed);
        }
        drop(freed);
    }

    pub(super) fn end(
        &self,
        memory: Arc<Memory>,
        from: usize,
        len: usize,
        ok: Option<bool>,
    ) -> Option<Whole> {
        let start = memory.at() as usize;
        let shard = &self.shards[buffer_shard_of(start)];
        let (whole, handle, size, past, twice, waits) = {
            let mut buffers = locked(&shard.buffers);
            let Some((b, draining)) = buffers.get_mut(start) else {
                drop(buffers);
                drop(memory);
                self.premises.count(Premise::Outside, || {
                    format!("a request of {len:#x} bytes at {from:#x} ended in no buffer of ours")
                });
                return None;
            };
            let (size, handle) = (b.memory.len(), b.handle);
            let past = from + len > size;
            let mut twice = false;
            if !past && len > 0 {
                let (added, again) = cover(&mut b.landed, from, from + len);
                b.covered += added;
                b.failed |= ok != Some(true);
                b.unrun |= ok.is_none();
                twice = again && !draining && ok.is_some();
            }
            drop(memory);
            let (whole, waits) = buffers.ended(start);
            if whole.is_some() {
                self.mourn(start, size);
                let (min, max) = buffers.span();
                shard.min_addr.store(min, Release);
                shard.max_end.store(max, Release);
                shard.count.fetch_sub(1, Release);
            }
            (whole, handle, size, past, twice, waits)
        };
        if past {
            self.premises.count(Premise::Outside, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of \
                     {size:#x} runs past it"
                )
            });
        }
        if twice {
            self.premises.count(Premise::Outside, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of \
                     {size:#x} brings bytes that had landed (requests that overlap): counted once"
                )
            });
        }
        if waits > 0 {
            self.premises.count(Premise::Outside, || {
                format!(
                    "every byte of handle {handle:#x}'s buffer of {size:#x} landed while {waits} \
                     request(s) bringing bytes of it again still hold it (requests that overlap): \
                     it waits for them"
                )
            });
        }
        let whole = whole?;
        self.buffered.fetch_sub(1, Release);
        match (whole.failed, whole.unrun) {
            (true, true) => self.premises.count(Premise::Unlanded, || {
                format!(
                    "a request into handle {handle:#x}'s buffer was dropped unrun: its levels \
                     are not uploaded"
                )
            }),
            (true, false) => self.premises.count(Premise::Unlanded, || {
                format!(
                    "a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"
                )
            }),
            (false, _) => {}
        }
        Some(whole)
    }

    fn unrun(&self, memory: Arc<Memory>, from: usize, len: usize) {
        let Some(whole) = self.end(memory, from, len, None) else {
            return;
        };
        if let Some(change) = whole.change {
            let mut unrun = locked(&self.unrun_list);
            unrun.push((whole.handle, change));
            self.unrun.store(true, Release);
        }
        drop(whole);
    }

    pub(super) fn take_unrun(&self) -> Vec<(u64, u64)> {
        if !self.unrun.load(Acquire) {
            return Vec::new();
        }
        let mut unrun = locked(&self.unrun_list);
        self.unrun.store(false, Relaxed);
        std::mem::take(&mut *unrun)
    }
}

pub(super) fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> = landed
        .range(..=to)
        .rev()
        .take_while(|&(_, &end)| end >= from)
        .map(|(&s, &e)| (s, e))
        .collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}
