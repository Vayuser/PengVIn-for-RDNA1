
use super::{VkBufferAlloc, VkContext, VkError, ffi::*};
use crate::um::TitlePageDelta;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    mem::ManuallyDrop,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

mod stamps;
#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) use stamps::Stamps;
use stamps::StampBook;

pub(crate) const WIDTH: usize = 128;

const MIX: u32 = 0x9e37_79b1;

/// Masks out the mutable selector/mip bits (`t[1] & !0xfff00`, `t[3] & !0xfffff`) so views that
/// differ only in those bits land in the same bucket.
pub(crate) fn slot(t: &[u32; 8]) -> usize {
    let h = (t[0] ^ (t[1] & !0xfff00) ^ t[2] ^ (t[3] & !0xfffff)).wrapping_mul(MIX);
    ((h ^ (h >> 16)) as usize) & (WIDTH * WIDTH - 1)
}

static DIRECTORY_MISSES: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) fn directory_misses() -> u64 {
    DIRECTORY_MISSES.load(Ordering::Relaxed)
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) fn record_directory_miss(title: [u32; 8]) -> u64 {
    let misses = DIRECTORY_MISSES.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::warn!(
        misses,
        title = ?title.map(|w| format!("{w:#010x}")),
        "console-descriptor directory miss"
    );
    misses
}

type Words = [u32; 8];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) enum SlabTag {
    Directory,
    PageMap,
    PrivateWords,
}

impl fmt::Display for SlabTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory => f.write_str("directory"),
            Self::PageMap => f.write_str("page_map"),
            Self::PrivateWords => f.write_str("private_words"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlabMatch {
    Live(SlabRecord),
    Freed(SlabRecord),
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlabRecord {
    pub tag: SlabTag,
    pub base: u64,
    pub bytes: u64,
    pub unit: u64,
    pub alloc_seq: u64,
    pub drop_seq: Option<u64>,
}

impl fmt::Display for SlabRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let end = self.base.saturating_add(self.bytes);
        match self.drop_seq {
            Some(dropped) => write!(
                f,
                "tag={} range={:#x}..{:#x} unit={} alloc={} drop={}",
                self.tag, self.base, end, self.unit, self.alloc_seq, dropped
            ),
            None => write!(
                f,
                "tag={} range={:#x}..{:#x} unit={} alloc={}",
                self.tag, self.base, end, self.unit, self.alloc_seq
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlockMatch {
    Live(BlockRecord),
    DroppedPendingRetire(BlockRecord),
    Retired(BlockRecord),
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockRecord {
    pub tag: SlabTag,
    pub slab_seq: u64,
    pub index: u64,
    pub base: u64,
    pub unit: u64,
    pub alloc_seq: u64,
    pub drop_seq: Option<u64>,
    pub retire_seq: Option<u64>,
}

impl fmt::Display for BlockRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let end = self.base.saturating_add(self.unit);
        write!(
            f,
            "tag={} slab={} idx={} range={:#x}..{:#x} unit={} alloc={} drop={:?} retire={:?}",
            self.tag,
            self.slab_seq,
            self.index,
            self.base,
            end,
            self.unit,
            self.alloc_seq,
            self.drop_seq,
            self.retire_seq
        )
    }
}

const FREED_RING_CAP: usize = 65_536;

type SlotSeqs = Arc<[[AtomicU64; 3]]>;

struct LiveSlab {
    record: SlabRecord,
    slots: SlotSeqs,
}

struct FreedSlab {
    record: SlabRecord,
    slots: Vec<[u64; 3]>,
}

#[derive(Default)]
struct SlabTracker {
    live: HashMap<u64, LiveSlab>,
    freed: VecDeque<FreedSlab>,
}

static SLAB_SEQ: AtomicU64 = AtomicU64::new(1);
static BLOCK_SEQ: AtomicU64 = AtomicU64::new(1);
static SLAB_TRACKER: LazyLock<Mutex<SlabTracker>> = LazyLock::new(Default::default);

fn new_slot_seqs(count: usize) -> SlotSeqs {
    let mut v = Vec::with_capacity(count);
    for _ in 0..count {
        v.push([AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)]);
    }
    Arc::from(v)
}

fn record_slab_alloc(tag: SlabTag, base: u64, bytes: u64, unit: u64, slots: SlotSeqs) -> u64 {
    let alloc_seq = SLAB_SEQ.fetch_add(1, Ordering::Relaxed);
    let record = SlabRecord {
        tag,
        base,
        bytes,
        unit,
        alloc_seq,
        drop_seq: None,
    };
    let mut tracker = SLAB_TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    tracker.live.insert(alloc_seq, LiveSlab { record, slots });
    alloc_seq
}

fn record_slab_drop(alloc_seq: u64) {
    let drop_seq = SLAB_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tracker = SLAB_TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut live) = tracker.live.remove(&alloc_seq) {
        live.record.drop_seq = Some(drop_seq);
        let slots = live
            .slots
            .iter()
            .map(|t| {
                [
                    t[0].load(Ordering::Acquire),
                    t[1].load(Ordering::Acquire),
                    t[2].load(Ordering::Acquire),
                ]
            })
            .collect();
        if tracker.freed.len() == FREED_RING_CAP {
            tracker.freed.pop_front();
        }
        tracker.freed.push_back(FreedSlab {
            record: live.record,
            slots,
        });
    }
}

/// Called from `d3d12x::report_failure` on `VK_EXT_device_fault`; uses `try_lock` so a fault
/// during a slab mutation never deadlocks crash reporting.
pub(crate) fn slabs_over(at: u64, len: u64) -> Vec<SlabMatch> {
    let Some(end) = at.checked_add(len).filter(|&e| e > at) else {
        return Vec::new();
    };
    let Ok(tracker) = SLAB_TRACKER.try_lock() else {
        return vec![SlabMatch::Skipped];
    };
    let overlaps = |r: &SlabRecord| r.base < end && r.base.saturating_add(r.bytes) > at;
    let mut out = Vec::new();
    for live in tracker.live.values().filter(|s| overlaps(&s.record)) {
        out.push(SlabMatch::Live(live.record));
    }
    for freed in tracker
        .freed
        .iter()
        .rev()
        .filter(|s| overlaps(&s.record))
        .take(8)
    {
        out.push(SlabMatch::Freed(freed.record));
    }
    out
}

fn push_slot_matches(
    out: &mut Vec<BlockMatch>,
    rec: &SlabRecord,
    at: u64,
    end: u64,
    slot_count: usize,
    mut read_triple: impl FnMut(usize) -> [u64; 3],
) {
    if rec.unit == 0 || slot_count == 0 {
        return;
    }
    let lo_va = at.max(rec.base);
    let hi_va = end.min(rec.base.saturating_add(rec.bytes));
    if lo_va >= hi_va {
        return;
    }
    let lo_idx = ((lo_va - rec.base) / rec.unit) as usize;
    let hi_idx = (((hi_va - rec.base).div_ceil(rec.unit)) as usize).min(slot_count);
    for idx in lo_idx..hi_idx {
        let [alloc, drop_s, retire] = read_triple(idx);
        if alloc == 0 {
            continue;
        }
        let block = BlockRecord {
            tag: rec.tag,
            slab_seq: rec.alloc_seq,
            index: idx as u64,
            base: rec.base + (idx as u64) * rec.unit,
            unit: rec.unit,
            alloc_seq: alloc,
            drop_seq: (drop_s != 0).then_some(drop_s),
            retire_seq: (retire != 0).then_some(retire),
        };
        if retire != 0 {
            out.push(BlockMatch::Retired(block));
        } else if drop_s != 0 {
            out.push(BlockMatch::DroppedPendingRetire(block));
        } else {
            out.push(BlockMatch::Live(block));
        }
    }
}

pub(crate) fn blocks_over(at: u64, len: u64) -> Vec<BlockMatch> {
    let Some(end) = at.checked_add(len).filter(|&e| e > at) else {
        return Vec::new();
    };
    let Ok(tracker) = SLAB_TRACKER.try_lock() else {
        return vec![BlockMatch::Skipped];
    };
    let overlaps = |r: &SlabRecord| r.base < end && r.base.saturating_add(r.bytes) > at;
    let mut out = Vec::new();
    for live in tracker.live.values().filter(|s| overlaps(&s.record)) {
        push_slot_matches(&mut out, &live.record, at, end, live.slots.len(), |idx| {
            let t = &live.slots[idx];
            let alloc = t[0].load(Ordering::Acquire);
            let drop_s = t[1].load(Ordering::Acquire);
            let retire = t[2].load(Ordering::Acquire);
            [alloc, drop_s, retire]
        });
    }
    for freed in tracker
        .freed
        .iter()
        .rev()
        .filter(|s| overlaps(&s.record))
        .take(8)
    {
        push_slot_matches(&mut out, &freed.record, at, end, freed.slots.len(), |idx| {
            freed.slots[idx]
        });
    }
    out
}

struct RetireWork(Option<Box<dyn FnOnce() + Send + 'static>>);

impl Drop for RetireWork {
    fn drop(&mut self) {
        if let Some(work) = self.0.take() {
            work();
        }
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) trait SlabBacking: Copy + Send + Sync + 'static {
    type Alloc: Send + Sync + 'static;

    fn alloc_slab(self, bytes: u64) -> Result<Self::Alloc, VkError>;
    fn free_slab(self, alloc: Self::Alloc);
    fn retire(self, work: Box<dyn FnOnce() + Send + 'static>);
    fn device_address(alloc: &Self::Alloc) -> u64;
    fn mapped_ptr(alloc: &Self::Alloc) -> *mut u8;
    fn vk_buffer(alloc: &Self::Alloc) -> VkBuffer;
}

impl SlabBacking for &'static VkContext {
    type Alloc = VkBufferAlloc;

    fn alloc_slab(self, bytes: u64) -> Result<Self::Alloc, VkError> {
        self.create_shared_buffer(
            bytes,
            VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                | VK_BUFFER_USAGE_TRANSFER_DST_BIT
                | VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
            true,
        )
    }

    fn free_slab(self, alloc: Self::Alloc) {
        self.destroy_buffer_alloc(alloc);
    }

    fn retire(self, work: Box<dyn FnOnce() + Send + 'static>) {
        crate::d3d12x::sync::retire_submitted(RetireWork(Some(work)));
    }

    fn device_address(alloc: &Self::Alloc) -> u64 {
        alloc.device_address
    }

    fn mapped_ptr(alloc: &Self::Alloc) -> *mut u8 {
        alloc.mapped
    }

    fn vk_buffer(alloc: &Self::Alloc) -> VkBuffer {
        alloc.buffer
    }
}

struct Slab<B: SlabBacking = &'static VkContext> {
    backing: B,
    buffer: Option<B::Alloc>,
    unit: u64,
    alloc_seq: u64,
    slots: SlotSeqs,
    free: Mutex<Vec<u64>>,
}

impl<B: SlabBacking> Drop for Slab<B> {
    fn drop(&mut self) {
        record_slab_drop(self.alloc_seq);
        if let Some(alloc) = self.buffer.take() {
            self.backing.free_slab(alloc);
        }
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) struct Block<B: SlabBacking = &'static VkContext> {
    slab: ManuallyDrop<Arc<Slab<B>>>,
    index: u64,
    alloc_seq: u64,
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl<B: SlabBacking> Block<B> {
    fn buffer(&self) -> &B::Alloc {
        self.slab.buffer.as_ref().unwrap()
    }

    pub(crate) fn info(&self) -> VkDescriptorBufferInfo {
        VkDescriptorBufferInfo {
            buffer: B::vk_buffer(self.buffer()),
            offset: self.offset(),
            range: 16,
        }
    }

    fn offset(&self) -> u64 {
        self.index * self.slab.unit
    }

    pub(crate) fn address(&self) -> u64 {
        B::device_address(self.buffer()) + self.offset()
    }
}

impl<B: SlabBacking> Drop for Block<B> {
    fn drop(&mut self) {
        let drop_seq = BLOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `self.slab` is never read again after `Drop` takes ownership of the `Arc`.
        let slab = unsafe { ManuallyDrop::take(&mut self.slab) };
        let backing = slab.backing;
        let index = self.index;
        slab.slots[index as usize][1].store(drop_seq, Ordering::Release);
        backing.retire(Box::new(move || {
            let retire_seq = BLOCK_SEQ.fetch_add(1, Ordering::Relaxed);
            slab.slots[index as usize][2].store(retire_seq, Ordering::Release);
            slab.free
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(index);
            drop(slab);
        }));
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) fn private_words<T: Copy>(
    ctx: &'static VkContext,
    words: &[T],
    align: u64,
) -> Result<Arc<Block>, VkError> {
    static LOCAL: LazyLock<Mutex<Arena>> =
        LazyLock::new(|| Mutex::new(Arena::new(SlabTag::PrivateWords)));
    Arena::put_with_mutex(&LOCAL, ctx, words, align).map(Arc::new)
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
struct Arena<B: SlabBacking = &'static VkContext> {
    tag: SlabTag,
    classes: HashMap<u64, Vec<Weak<Slab<B>>>>,
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl<B: SlabBacking> Arena<B> {
    fn new(tag: SlabTag) -> Self {
        Self {
            tag,
            classes: HashMap::new(),
        }
    }

    fn try_pop(&mut self, unit: u64) -> Option<(Arc<Slab<B>>, u64)> {
        let class = self.classes.entry(unit).or_default();
        class.retain(|s| s.strong_count() != 0);
        class.iter().filter_map(Weak::upgrade).find_map(|s| {
            let index = s.free.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
            Some((s, index))
        })
    }

    fn finish_put<T: Copy>(slab: Arc<Slab<B>>, index: u64, data: &[T]) -> Block<B> {
        let size = std::mem::size_of_val(data);
        let offset = index * slab.unit;
        let buffer = slab.buffer.as_ref().unwrap();
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                B::mapped_ptr(buffer).add(offset as usize),
                size,
            )
        };
        let alloc_seq = BLOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        let triple = &slab.slots[index as usize];
        triple[1].store(0, Ordering::Relaxed);
        triple[2].store(0, Ordering::Relaxed);
        triple[0].store(alloc_seq, Ordering::Release);
        Block {
            slab: ManuallyDrop::new(slab),
            index,
            alloc_seq,
        }
    }

    fn alloc_new_slab(tag: SlabTag, backing: B, unit: u64) -> Result<Arc<Slab<B>>, VkError> {
        let bytes = (128 << 10).max(unit);
        let buffer = backing.alloc_slab(bytes)?;
        let slot_count = (bytes / unit) as usize;
        let slots = new_slot_seqs(slot_count);
        let alloc_seq = record_slab_alloc(tag, B::device_address(&buffer), bytes, unit, slots.clone());
        Ok(Arc::new(Slab {
            backing,
            buffer: Some(buffer),
            unit,
            alloc_seq,
            slots,
            free: Mutex::new((1..bytes / unit).rev().collect()),
        }))
    }

    fn put<T: Copy>(&mut self, backing: B, data: &[T], align: u64) -> Result<Block<B>, VkError> {
        let size = std::mem::size_of_val(data) as u64;
        let unit = size.max(align).checked_next_power_of_two().ok_or_else(|| {
            VkError::InvalidArgument("image directory exceeds address space".into())
        })?;
        let (slab, index) = match self.try_pop(unit) {
            Some(found) => found,
            None => {
                let slab = Self::alloc_new_slab(self.tag, backing, unit)?;
                self.classes.entry(unit).or_default().push(Arc::downgrade(&slab));
                (slab, 0)
            }
        };
        Ok(Self::finish_put(slab, index, data))
    }

    fn put_with_mutex<T: Copy>(
        arena: &Mutex<Self>,
        backing: B,
        data: &[T],
        align: u64,
    ) -> Result<Block<B>, VkError> {
        let size = std::mem::size_of_val(data) as u64;
        let unit = size.max(align).checked_next_power_of_two().ok_or_else(|| {
            VkError::InvalidArgument("image directory exceeds address space".into())
        })?;
        let (tag, found) = {
            let mut guard = arena.lock().unwrap_or_else(|e| e.into_inner());
            (guard.tag, guard.try_pop(unit))
        };
        let (slab, index) = match found {
            Some(found) => found,
            None => {
                let slab = Self::alloc_new_slab(tag, backing, unit)?;
                {
                    let mut guard = arena.lock().unwrap_or_else(|e| e.into_inner());
                    guard
                        .classes
                        .entry(unit)
                        .or_default()
                        .push(Arc::downgrade(&slab));
                }
                (slab, 0)
            }
        };
        Ok(Self::finish_put(slab, index, data))
    }
}

struct Entry<L, B: SlabBacking = &'static VkContext> {
    title: Words,
    channels: u32,
    host: Words,
    image: u64,
    lease: Arc<L>,
    geometry: Option<Arc<Block<B>>>,
}

struct Bucket<L, B: SlabBacking = &'static VkContext> {
    data: Block<B>,
    _leases: Vec<Arc<L>>,
    _geometry: Vec<Arc<Block<B>>>,
}

struct Page<L, B: SlabBacking = &'static VkContext> {
    data: Block<B>,
    buckets: [Option<Arc<Bucket<L, B>>>; WIDTH],
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) struct Snapshot<L, B: SlabBacking = &'static VkContext> {
    pub(crate) version: u64,
    root: Block<B>,
    pages: [Option<Arc<Page<L, B>>>; WIDTH],
    _empty: Arc<Empty<B>>,
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl<L, B: SlabBacking> Snapshot<L, B> {
    pub(crate) fn leases(&self) -> impl Iterator<Item = &L> {
        self.pages
            .iter()
            .flatten()
            .flat_map(|page| page.buckets.iter().flatten())
            .flat_map(|bucket| bucket._leases.iter().map(Arc::as_ref))
    }

    pub(crate) fn address(&self) -> u64 {
        self.root.address()
    }
}

struct Empty<B: SlabBacking = &'static VkContext> {
    page: Block<B>,
    records: Block<B>,
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) struct Directory<L, B: SlabBacking = &'static VkContext> {
    arena: Arena<B>,
    slots: HashMap<usize, Vec<Entry<L, B>>>,
    by_image: HashMap<u64, HashSet<Words>>,
    dirty: HashMap<usize, HashSet<usize>>,
    geometry: HashMap<Vec<u32>, Weak<Block<B>>>,
    last: Option<Arc<Snapshot<L, B>>>,
}

impl<L, B: SlabBacking> Default for Directory<L, B> {
    fn default() -> Self {
        Self {
            arena: Arena::new(SlabTag::Directory),
            slots: HashMap::new(),
            by_image: HashMap::new(),
            dirty: HashMap::new(),
            geometry: HashMap::new(),
            last: None,
        }
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl<L, B: SlabBacking> Directory<L, B> {
    pub(crate) fn header(&mut self, backing: B) -> Result<Block<B>, VkError> {
        self.arena.put(backing, &[0u64; 2], 256)
    }

    fn changed(&mut self, at: usize) {
        self.dirty.entry(at / WIDTH).or_default().insert(at % WIDTH);
    }

    pub(crate) fn lookup(&self, mut title: Words) -> Option<Words> {
        title[3] &= !0xfff;
        let at = slot(&title);
        if let Some(entry) = self
            .slots
            .get(&at)
            .and_then(|b| b.iter().find(|e| e.title == title))
        {
            return Some(entry.host);
        }
        record_directory_miss(title);
        None
    }

    pub(crate) fn set(
        &mut self,
        mut title: Words,
        channels: u32,
        host: Words,
        image: u64,
        lease: Arc<L>,
        geometry: Option<Arc<Block<B>>>,
    ) {
        title[3] &= !0xfff;
        let at = slot(&title);
        let b = self.slots.entry(at).or_default();
        if let Some(e) = b.iter_mut().find(|e| e.title == title) {
            if e.image == image
                && e.channels == channels
                && e.host == host
                && e.geometry.as_ref().map(|x| x.address())
                    == geometry.as_ref().map(|x| x.address())
            {
                return;
            }
            if e.image != image
                && let Some(old) = self.by_image.get_mut(&e.image)
            {
                old.remove(&title);
                if old.is_empty() {
                    self.by_image.remove(&e.image);
                }
            }
            *e = Entry {
                title,
                host,
                image,
                lease,
                geometry,
                channels,
            };
        } else {
            b.push(Entry {
                title,
                host,
                image,
                lease,
                geometry,
                channels,
            });
        }
        self.by_image.entry(image).or_default().insert(title);
        self.changed(at);
    }

    pub(crate) fn geometry(&mut self, backing: B, words: Vec<u32>) -> Result<Arc<Block<B>>, VkError> {
        if let Some(b) = self.geometry.get(&words).and_then(Weak::upgrade) {
            return Ok(b);
        }
        if self.geometry.len() >= self.geometry.capacity() {
            self.geometry.retain(|_, w| w.strong_count() != 0);
        }
        let b = Arc::new(self.arena.put(backing, &words, 16)?);
        self.geometry.insert(words, Arc::downgrade(&b));
        Ok(b)
    }

    pub(crate) fn remove(&mut self, image: u64) {
        let Some(keys) = self.by_image.remove(&image) else {
            return;
        };
        for key in keys {
            let at = slot(&key);
            if let Some(b) = self.slots.get_mut(&at) {
                b.retain(|e| e.image != image);
                if b.is_empty() {
                    self.slots.remove(&at);
                }
            }
            self.changed(at);
        }
    }

    pub(crate) fn snapshot(&mut self, backing: B) -> Result<Arc<Snapshot<L, B>>, VkError> {
        if let Some(last) = &self.last
            && self.dirty.is_empty()
        {
            return Ok(last.clone());
        }
        let empty = match &self.last {
            Some(x) => x._empty.clone(),
            None => {
                let records = self.arena.put(backing, &[[0u32; 20]], 16)?;
                let page = self.arena.put(backing, &[records.address(); WIDTH], 8)?;
                Arc::new(Empty { page, records })
            }
        };
        let mut pages = self
            .last
            .as_ref()
            .map(|r| r.pages.clone())
            .unwrap_or_else(|| std::array::from_fn(|_| None));
        for (&hi, lows) in &self.dirty {
            let mut buckets = pages[hi]
                .as_ref()
                .map(|p| p.buckets.clone())
                .unwrap_or_else(|| std::array::from_fn(|_| None));
            for &lo in lows {
                let at = hi * WIDTH + lo;
                buckets[lo] = match self.slots.get(&at) {
                    None => None,
                    Some(entries) => {
                        let mut rows = Vec::with_capacity(entries.len() + 1);
                        let mut leases = Vec::with_capacity(entries.len());
                        let mut geometry = Vec::new();
                        for e in entries {
                            let mut row = [0; 20];
                            row[..8].copy_from_slice(&e.title);
                            row[8..16].copy_from_slice(&e.host);
                            row[18] = e.channels;
                            if let Some(g) = &e.geometry {
                                let at = g.address();
                                row[16] = at as u32;
                                row[17] = (at >> 32) as u32;
                                geometry.push(g.clone());
                            }
                            rows.push(row);
                            leases.push(e.lease.clone());
                        }
                        rows.push([0; 20]);
                        Some(Arc::new(Bucket {
                            data: self.arena.put(backing, &rows, 16)?,
                            _leases: leases,
                            _geometry: geometry,
                        }))
                    }
                };
            }
            pages[hi] = if buckets.iter().all(Option::is_none) {
                None
            } else {
                let words = buckets.each_ref().map(|b| {
                    b.as_ref()
                        .map_or(empty.records.address(), |b| b.data.address())
                });
                Some(Arc::new(Page {
                    data: self.arena.put(backing, &words, 8)?,
                    buckets,
                }))
            };
        }
        let words = pages.each_ref().map(|p| {
            p.as_ref()
                .map_or(empty.page.address(), |p| p.data.address())
        });
        let root = self.arena.put(backing, &words, 8)?;
        let snapshot = Arc::new(Snapshot {
            version: self.last.as_ref().map_or(1, |s| {
                s.version
                    .checked_add(1)
                    .expect("image directory generation exhausted")
            }),
            root,
            pages,
            _empty: empty,
        });
        self.last = Some(snapshot.clone());
        self.dirty.clear();
        Ok(snapshot)
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) struct PageMap<B: SlabBacking = &'static VkContext> {
    stamps: Arc<Stamps<B>>,
    residency: u64,
    root: Block<B>,
    pointer: Block<B>,
    leaves: Vec<Option<Arc<Block<B>>>>,
    empty: Arc<Block<B>>,
    pub(crate) version: u64,
    pub(crate) remap_epoch: u64,
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl<B: SlabBacking> PageMap<B> {
    pub(crate) fn pointer(&self) -> u64 {
        self.pointer.address()
    }

    pub(crate) fn address(&self) -> u64 {
        self.root.address()
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) struct PageMaps<B: SlabBacking = &'static VkContext> {
    stamps: StampBook<B>,
    arena: Arena<B>,
    last: Option<Arc<PageMap<B>>>,
}

impl<B: SlabBacking> Default for PageMaps<B> {
    fn default() -> Self {
        Self {
            stamps: StampBook::default(),
            arena: Arena::new(SlabTag::PageMap),
            last: None,
        }
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl PageMaps<&'static VkContext> {
    pub(crate) fn snapshot(&mut self, ctx: &'static VkContext) -> Result<Arc<PageMap>, VkError> {
        let old = self.last.as_ref();
        let prev = old.map_or(0, |s| s.residency);
        let previous = old.map_or(0, |s| s.stamps.version());
        let delta = crate::um::flush_and_snapshot_title_pages(prev, previous)
            .map_err(|failed| VkError::Vulkan("vkBindUnifiedMemoryPENGVIN", failed.result))?;
        self.snapshot_from_delta(ctx, delta)
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl<B: SlabBacking> PageMaps<B> {
    pub(crate) fn snapshot_from_delta(
        &mut self,
        backing: B,
        delta: TitlePageDelta,
    ) -> Result<Arc<PageMap<B>>, VkError> {
        use crate::title_memory::resident::{BRANCHES, WORDS};
        let (residency_version, residency_delta, physical_version, physical_delta, remap_epoch) =
            delta.into_parts();
        let old = self.last.as_ref();
        let prev = old.map_or(0, |s| s.residency);
        let previous = old.map_or(0, |s| s.stamps.version());
        if let Some(old) = old
            && prev == residency_version
            && previous == physical_version
            && old.remap_epoch == remap_epoch
        {
            return Ok(old.clone());
        }
        let empty = if let Some(old) = old {
            old.empty.clone()
        } else {
            Arc::new(self.arena.put(backing, &[0u32; WORDS], 16)?)
        };
        let mut leaves = old.map_or_else(|| vec![None; BRANCHES], |s| s.leaves.clone());
        for (i, bits) in residency_delta {
            leaves[i] = bits
                .map(|b| self.arena.put(backing, &b[..], 16).map(Arc::new))
                .transpose()?;
        }
        let mut rows = leaves
            .iter()
            .map(|l| l.as_ref().unwrap_or(&empty).address())
            .collect::<Vec<_>>();
        let stamps = self.stamps.publish(
            backing,
            &mut self.arena,
            old.map(|s| &s.stamps),
            physical_version,
            physical_delta,
        )?;
        rows.extend([0, 0, stamps.address()]);
        let root = self.arena.put(backing, &rows, 16)?;
        let pointer = self.arena.put(backing, &[root.address()], 8)?;
        let view = Arc::new(PageMap {
            root,
            pointer,
            leaves,
            empty,
            residency: residency_version,
            version: old.map_or(1, |s| s.version.checked_add(1).unwrap()),
            remap_epoch,
            stamps,
        });
        self.last = Some(view.clone());
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_memory::{physical::Physical, resident::Resident};

    struct TestAlloc {
        bytes: Box<[u8]>,
        va: u64,
    }

    // SAFETY: Tests only read/write through the owning TestAlloc or synchronized snapshots.
    unsafe impl Send for TestAlloc {}
    unsafe impl Sync for TestAlloc {}

    struct TestRetireHarness {
        pending: Mutex<VecDeque<Box<dyn FnOnce() + Send + 'static>>>,
        freed_slabs: AtomicU64,
    }

    impl TestRetireHarness {
        fn new() -> &'static Self {
            Box::leak(Box::new(Self {
                pending: Mutex::new(VecDeque::new()),
                freed_slabs: AtomicU64::new(0),
            }))
        }

        fn pending_count(&self) -> usize {
            self.pending.lock().unwrap().len()
        }

        fn freed_slabs(&self) -> u64 {
            self.freed_slabs.load(Ordering::Acquire)
        }

        fn flush_retires(&self) {
            loop {
                let next = self.pending.lock().unwrap().pop_front();
                match next {
                    Some(work) => work(),
                    None => break,
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    struct TestBacking {
        harness: &'static TestRetireHarness,
    }

    static NEXT_TEST_VA: AtomicU64 = AtomicU64::new(0xffff_8001_0000_0000);

    impl SlabBacking for TestBacking {
        type Alloc = TestAlloc;

        fn alloc_slab(self, bytes: u64) -> Result<Self::Alloc, VkError> {
            let aligned = bytes.next_multiple_of(4096);
            let va = NEXT_TEST_VA.fetch_add(aligned + 0x10_0000, Ordering::Relaxed);
            Ok(TestAlloc {
                bytes: vec![0u8; bytes as usize].into_boxed_slice(),
                va,
            })
        }

        fn free_slab(self, _alloc: Self::Alloc) {
            self.harness.freed_slabs.fetch_add(1, Ordering::Release);
        }

        fn retire(self, work: Box<dyn FnOnce() + Send + 'static>) {
            self.harness.pending.lock().unwrap().push_back(work);
        }

        fn device_address(alloc: &Self::Alloc) -> u64 {
            alloc.va
        }

        fn mapped_ptr(alloc: &Self::Alloc) -> *mut u8 {
            alloc.bytes.as_ptr().cast_mut()
        }

        fn vk_buffer(_alloc: &Self::Alloc) -> VkBuffer {
            0
        }
    }

    fn wait_slabs_over(at: u64, len: u64) -> Vec<SlabMatch> {
        loop {
            let res = slabs_over(at, len);
            if !matches!(res.as_slice(), [SlabMatch::Skipped]) {
                return res;
            }
            std::thread::yield_now();
        }
    }

    fn wait_blocks_over(at: u64, len: u64) -> Vec<BlockMatch> {
        loop {
            let res = blocks_over(at, len);
            if !matches!(res.as_slice(), [BlockMatch::Skipped]) {
                return res;
            }
            std::thread::yield_now();
        }
    }

    fn read_u64<B: SlabBacking>(block: &Block<B>, byte_off: usize) -> u64 {
        let off = block.offset() as usize + byte_off;
        unsafe {
            let p = B::mapped_ptr(block.buffer()).add(off);
            u64::from_le_bytes(*(p as *const [u8; 8]))
        }
    }

    fn read_u32<B: SlabBacking>(block: &Block<B>, byte_off: usize) -> u32 {
        let off = block.offset() as usize + byte_off;
        unsafe {
            let p = B::mapped_ptr(block.buffer()).add(off);
            u32::from_le_bytes(*(p as *const [u8; 4]))
        }
    }

    fn read_row<B: SlabBacking>(block: &Block<B>, row_idx: usize) -> [u32; 20] {
        std::array::from_fn(|i| read_u32(block, (row_idx * 20 + i) * 4))
    }

    #[test]
    fn directory_serializes_raw_and_indexed_buckets_handles_collisions_replace_and_misses() {
        let harness = TestRetireHarness::new();
        let backing = TestBacking { harness };
        let mut dir: Directory<u32, TestBacking> = Directory::default();
        let title_raw = [0x1111_2222, 0x3333_4444, 0x5555_6666, 0x7777_8fff, 1, 2, 3, 4];
        let mut expected_title_raw = title_raw;
        expected_title_raw[3] &= !0xfff;
        let host_raw = [0xaaaa_0001, 2, 3, 4, 5, 6, 7, 8];

        let title_collide = [0x1111_2222, 0x3333_4444, 0x5555_6666, 0x7777_8123, 99, 2, 3, 4];
        let mut expected_title_collide = title_collide;
        expected_title_collide[3] &= !0xfff;
        assert_eq!(slot(&expected_title_raw), slot(&expected_title_collide));
        let host_idx = [0x4e56_0001, 42, 0, 0, 0, 0, 0, 0];

        let geom_a = dir.geometry(backing, vec![10, 20, 30, 40]).unwrap();
        let geom_b = dir.geometry(backing, vec![10, 20, 30, 40]).unwrap();
        assert_eq!(geom_a.address(), geom_b.address());
        let geom_va = geom_a.address();

        dir.set(title_raw, 0x1234, host_raw, 100, Arc::new(100), Some(geom_a));
        dir.set(title_collide, 0x5678, host_idx, 200, Arc::new(200), None);

        let snap1 = dir.snapshot(backing).unwrap();
        assert_eq!(snap1.version, 1);

        let at = slot(&expected_title_raw);
        let (hi, lo) = (at / WIDTH, at % WIDTH);
        let page = snap1.pages[hi].as_ref().unwrap();
        assert_eq!(read_u64(&snap1.root, hi * 8), page.data.address());
        let bucket = page.buckets[lo].as_ref().unwrap();
        assert_eq!(read_u64(&page.data, lo * 8), bucket.data.address());

        let row0 = read_row(&bucket.data, 0);
        assert_eq!(&row0[..8], &expected_title_raw);
        assert_eq!(&row0[8..16], &host_raw);
        assert_eq!(u64::from(row0[16]) | (u64::from(row0[17]) << 32), geom_va);
        assert_eq!(row0[18], 0x1234);

        let row1 = read_row(&bucket.data, 1);
        assert_eq!(&row1[..8], &expected_title_collide);
        assert_eq!(&row1[8..16], &host_idx);
        assert_eq!(row1[16], 0);
        assert_eq!(row1[17], 0);
        assert_eq!(row1[18], 0x5678);

        let term = read_row(&bucket.data, 2);
        assert_eq!(term, [0u32; 20]);

        let snap1_again = dir.snapshot(backing).unwrap();
        assert_eq!(snap1_again.version, 1);
        assert_eq!(snap1_again.address(), snap1.address());

        let host_replaced = [0xbbbb_9999, 9, 8, 7, 6, 5, 4, 3];
        dir.set(title_raw, 0x9abc, host_replaced, 300, Arc::new(300), None);
        let snap2 = dir.snapshot(backing).unwrap();
        assert_eq!(snap2.version, 2);
        let mut leases: Vec<u32> = snap2.leases().copied().collect();
        leases.sort_unstable();
        assert_eq!(leases, vec![200, 300]);
        let bucket2 = snap2.pages[hi].as_ref().unwrap().buckets[lo].as_ref().unwrap();
        let replaced_row = read_row(&bucket2.data, 0);
        assert_eq!(&replaced_row[8..16], &host_replaced);
        assert_eq!(replaced_row[18], 0x9abc);

        dir.remove(100);
        assert_eq!(dir.lookup(title_raw), Some(host_replaced));

        let misses_before = directory_misses();
        dir.remove(300);
        assert_eq!(dir.lookup(title_raw), None);
        assert_eq!(directory_misses(), misses_before + 1);
        assert_eq!(dir.lookup(title_collide), Some(host_idx));
        assert_eq!(directory_misses(), misses_before + 1);

        let mut old_leases: Vec<u32> = snap1.leases().copied().collect();
        old_leases.sort_unstable();
        assert_eq!(old_leases, vec![100, 200]);

        drop(snap1);
        drop(snap1_again);
        drop(snap2);
        drop(dir);
        harness.flush_retires();
    }

    #[test]
    fn page_map_and_stamps_encode_residency_zero_fallback_and_stamp_entries() {
        let harness = TestRetireHarness::new();
        let backing = TestBacking { harness };
        let mut resident = Resident::default();
        let mut physical = Physical::default();
        let mut maps: PageMaps<TestBacking> = PageMaps::default();

        physical.new_pool(3);
        let va = 0x0020_0000usize;
        resident.change(va, 2 * 4096, true).unwrap();
        physical.mapping(va, 2 * 4096, Some((3, 0x4000))).unwrap();

        let (residency_version, residency_delta) = resident.since(0);
        let (physical_version, physical_delta) = physical.since(0);
        let pm = maps
            .snapshot_from_delta(
                backing,
                TitlePageDelta::for_test(
                    residency_version,
                    residency_delta,
                    physical_version,
                    physical_delta,
                    1,
                ),
            )
            .unwrap();
        assert_eq!(pm.version, 1);
        assert_eq!(pm.remap_epoch, 1);
        assert_eq!(read_u64(&pm.pointer, 0), pm.address());
        assert_eq!(read_u64(&pm.root, 8192), 0);
        assert_eq!(read_u64(&pm.root, 8200), 0);
        assert_eq!(read_u64(&pm.root, 8208), pm.stamps.address());
        let leaf0 = pm.leaves[0].as_ref().unwrap();
        assert_eq!(read_u64(&pm.root, 0), leaf0.address());
        assert_eq!(read_u32(leaf0, 16 * 4), 0b11);

        let (ptr_512, pair_512) = pm.stamps.entry_for_test(0, 512).unwrap();
        let (ptr_513, pair_513) = pm.stamps.entry_for_test(0, 513).unwrap();
        assert_eq!(ptr_513, ptr_512 + 16);
        assert_eq!(pair_512[0], 0);
        assert_eq!(pair_513[0], 0);
        assert_ne!(pair_512[1], 0);
        assert_eq!(pair_513[1], pair_512[1] + 1);
        assert!(pm.stamps.entry_for_test(0, 514).is_none());

        drop(pm);
        drop(maps);
        harness.flush_retires();
    }

    #[test]
    fn block_return_is_retire_gated_and_per_slab_tracker_distinguishes_live_pending_and_retired() {
        let harness = TestRetireHarness::new();
        let backing = TestBacking { harness };
        let mut arena: Arena<TestBacking> = Arena::new(SlabTag::Directory);

        let b0 = arena.put(backing, &[0x1111_u64; 4], 32).unwrap();
        let addr0 = b0.address();
        let seq0 = b0.alloc_seq;

        assert!(wait_blocks_over(addr0, 32).iter().any(|m| matches!(
            m,
            BlockMatch::Live(r)
                if r.alloc_seq == seq0
                    && r.base == addr0
                    && r.drop_seq.is_none()
                    && r.retire_seq.is_none()
        )));

        drop(b0);
        assert_eq!(harness.pending_count(), 1);
        assert!(wait_blocks_over(addr0, 32).iter().any(|m| matches!(
            m,
            BlockMatch::DroppedPendingRetire(r)
                if r.alloc_seq == seq0
                    && r.base == addr0
                    && r.drop_seq.is_some()
                    && r.retire_seq.is_none()
        )));

        let b1 = arena.put(backing, &[0x2222_u64; 4], 32).unwrap();
        assert_ne!(b1.address(), addr0, "slot reused before retire point!");
        assert_eq!(b1.index, 1);

        harness.flush_retires();
        assert!(wait_blocks_over(addr0, 32).iter().any(|m| matches!(
            m,
            BlockMatch::Retired(r)
                if r.alloc_seq == seq0
                    && r.base == addr0
                    && r.drop_seq.is_some()
                    && r.retire_seq.is_some()
        )));

        let b2 = arena.put(backing, &[0x3333_u64; 4], 32).unwrap();
        assert_eq!(b2.address(), addr0);
        assert!(b2.alloc_seq > seq0);
        assert!(wait_blocks_over(addr0, 32).iter().any(|m| matches!(
            m,
            BlockMatch::Live(r)
                if r.alloc_seq == b2.alloc_seq
                    && r.drop_seq.is_none()
                    && r.retire_seq.is_none()
        )));

        let seq2 = b2.alloc_seq;
        drop(b1);
        drop(b2);
        harness.flush_retires();

        assert!(wait_blocks_over(addr0, 32).iter().any(|m| matches!(
            m,
            BlockMatch::Retired(r)
                if r.alloc_seq == seq2
                    && r.base == addr0
                    && r.drop_seq.is_some()
                    && r.retire_seq.is_some()
        )));
    }

    #[test]
    fn slab_free_is_retire_gated_and_never_runs_on_dropping_thread() {
        let harness = TestRetireHarness::new();
        let backing = TestBacking { harness };
        let mut arena: Arena<TestBacking> = Arena::new(SlabTag::PageMap);

        let block = arena.put(backing, &[0xdead_beef_u64; 4], 16).unwrap();
        let addr = block.address();

        assert!(wait_slabs_over(addr, 4096).iter().any(|m| matches!(
            m,
            SlabMatch::Live(r) if r.tag == SlabTag::PageMap && r.base == addr
        )));

        drop(block);
        assert_eq!(harness.freed_slabs(), 0, "slab freed on dropping thread before retire!");
        assert!(wait_slabs_over(addr, 4096).iter().any(|m| matches!(
            m,
            SlabMatch::Live(r) if r.tag == SlabTag::PageMap && r.base == addr
        )));

        harness.flush_retires();
        assert_eq!(harness.freed_slabs(), 1);
        assert!(wait_slabs_over(addr, 4096).iter().any(|m| matches!(
            m,
            SlabMatch::Freed(r) if r.tag == SlabTag::PageMap && r.base == addr && r.drop_seq.is_some()
        )));
    }

    #[test]
    fn private_words_allocates_slab_without_holding_arena_mutex() {
        #[derive(Clone, Copy)]
        struct LockCheckBacking {
            harness: &'static TestRetireHarness,
            mutex_ptr: usize,
        }

        impl SlabBacking for LockCheckBacking {
            type Alloc = TestAlloc;

            fn alloc_slab(self, bytes: u64) -> Result<Self::Alloc, VkError> {
                let mutex = unsafe { &*(self.mutex_ptr as *const Mutex<Arena<LockCheckBacking>>) };
                assert!(
                    mutex.try_lock().is_ok(),
                    "alloc_slab was called while the global Arena mutex was held!"
                );
                let aligned = bytes.next_multiple_of(4096);
                let va = NEXT_TEST_VA.fetch_add(aligned + 0x10_0000, Ordering::Relaxed);
                Ok(TestAlloc {
                    bytes: vec![0u8; bytes as usize].into_boxed_slice(),
                    va,
                })
            }

            fn free_slab(self, _alloc: Self::Alloc) {
                self.harness.freed_slabs.fetch_add(1, Ordering::Release);
            }

            fn retire(self, work: Box<dyn FnOnce() + Send + 'static>) {
                self.harness.pending.lock().unwrap().push_back(work);
            }

            fn device_address(alloc: &Self::Alloc) -> u64 {
                alloc.va
            }

            fn mapped_ptr(alloc: &Self::Alloc) -> *mut u8 {
                alloc.bytes.as_ptr().cast_mut()
            }

            fn vk_buffer(_alloc: &Self::Alloc) -> VkBuffer {
                0
            }
        }

        let harness = TestRetireHarness::new();
        let arena = Box::new(Mutex::new(Arena::<LockCheckBacking>::new(
            SlabTag::PrivateWords,
        )));
        let backing = LockCheckBacking {
            harness,
            mutex_ptr: (&*arena as *const Mutex<Arena<LockCheckBacking>>) as usize,
        };

        let b0 = Arena::put_with_mutex(&arena, backing, &[1u64, 2, 3, 4], 16).unwrap();
        assert_eq!(read_u64(&b0, 0), 1);
        assert_eq!(read_u64(&b0, 24), 4);
        drop(b0);
        harness.flush_retires();
    }

    #[test]
    fn page_map_snapshot_records_and_advances_remap_epoch() {
        let harness = TestRetireHarness::new();
        let backing = TestBacking { harness };
        let mut resident = Resident::default();
        let mut physical = Physical::default();
        let mut maps: PageMaps<TestBacking> = PageMaps::default();

        physical.new_pool(1);
        resident.change(0x10_0000, 4096, true).unwrap();
        physical.mapping(0x10_0000, 4096, Some((1, 0))).unwrap();
        let (rv, rd) = resident.since(0);
        let (pv, pd) = physical.since(0);

        let pm1 = maps
            .snapshot_from_delta(backing, TitlePageDelta::for_test(rv, rd, pv, pd, 3))
            .unwrap();
        assert_eq!(pm1.remap_epoch, 3);
        assert_eq!(pm1.version, 1);

        let pm1_same = maps
            .snapshot_from_delta(
                backing,
                TitlePageDelta::for_test(rv, Vec::new(), pv, Vec::new(), 3),
            )
            .unwrap();
        assert_eq!(pm1_same.address(), pm1.address());
        assert_eq!(pm1_same.version, 1);

        let pm2 = maps
            .snapshot_from_delta(
                backing,
                TitlePageDelta::for_test(rv, Vec::new(), pv, Vec::new(), 4),
            )
            .unwrap();
        assert_eq!(pm2.remap_epoch, 4);
        assert_eq!(pm2.version, 2);

        drop(pm1);
        drop(pm1_same);
        drop(pm2);
        drop(maps);
        harness.flush_retires();
    }
}
