//! Where the card's memory goes: every device-local `vkAllocateMemory` by the place that asked
//! for it and the arena's pages by the title range they back. The diagnostics build installs
//! the ledger and logs it next to `card memory:`; image allocations by use are in `vk::memory`.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::panic::Location;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use crate::d3d12x::accounts::mb;
use crate::vk::ffi::*;

pub(crate) const ON: bool = cfg!(feature = "diagnostics");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Site {
    Untagged,
    ArenaChunk,
    ImageBlock,
    UmPool,
    PagerSlab,
    BindlessPool,
    TextureHeap,
    SharedHeap,
    FeedCopies,
    Buffer,
    DescriptorHeap,
    ComposeGrid,
    Capture,
    Anchor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Tag {
    site: Site,
    file: &'static str,
    line: u32,
}

#[derive(Default)]
struct Ledger {
    live: HashMap<u64, (Tag, u64)>,
    held: HashMap<Tag, u64>,
}

impl Ledger {
    fn took(&mut self, tag: Tag, memory: u64, bytes: u64) {
        self.gave(memory);
        self.live.insert(memory, (tag, bytes));
        *self.held.entry(tag).or_default() += bytes;
    }

    fn gave(&mut self, memory: u64) {
        if let Some((tag, bytes)) = self.live.remove(&memory)
            && let Some(held) = self.held.get_mut(&tag)
        {
            *held -= bytes;
        }
    }

    fn site(&self, site: Site) -> u64 {
        self.held.iter().filter(|(tag, _)| tag.site == site).map(|(_, bytes)| bytes).sum()
    }

    fn total(&self) -> u64 {
        self.held.values().sum()
    }
}

static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(Default::default);
static REAL: OnceLock<(PFN_vkAllocateMemory, PFN_vkFreeMemory)> = OnceLock::new();
static DEVICE_LOCAL_TYPES: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static NEXT: Cell<Tag> = const { Cell::new(Tag { site: Site::Untagged, file: "", line: 0 }) };
}

/// Names what the next `vkAllocateMemory` on this thread is for.
pub fn site(site: Site) {
    if ON {
        NEXT.set(Tag { site, file: "", line: 0 });
    }
}

/// Like [`site`] for a buffer, told apart by the line that asked for it.
#[track_caller]
pub fn buffer() {
    if ON {
        let at = Location::caller();
        NEXT.set(Tag { site: Site::Buffer, file: at.file(), line: at.line() });
    }
}

pub(crate) fn memory_types(props: &VkPhysicalDeviceMemoryProperties) {
    let count = (props.memoryTypeCount as usize).min(32);
    let local = (0..count)
        .filter(|&k| props.memoryHeaps[props.memoryTypes[k].heapIndex as usize].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT != 0)
        .fold(0u32, |mask, k| mask | 1 << k);
    DEVICE_LOCAL_TYPES.store(local, Ordering::Relaxed);
}

/// Puts the ledger between the title's layers and the driver's `vkAllocateMemory` and `vkFreeMemory`.
pub(crate) fn intercept(dev: &mut VkDeviceFns) {
    if ON && REAL.set((dev.allocate_memory, dev.free_memory)).is_ok() {
        dev.allocate_memory = allocate;
        dev.free_memory = free;
    }
}

unsafe extern "system" fn allocate(device: VkDevice, info: *const VkMemoryAllocateInfo, host: *const c_void, out: *mut VkDeviceMemory) -> VkResult {
    let Some(&(real, _)) = REAL.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    let res = unsafe { real(device, info, host, out) };
    let tag = NEXT.replace(Tag { site: Site::Untagged, file: "", line: 0 });
    if res == VK_SUCCESS {
        let info = unsafe { &*info };
        if info.memoryTypeIndex < 32 && DEVICE_LOCAL_TYPES.load(Ordering::Relaxed) >> info.memoryTypeIndex & 1 != 0 {
            LEDGER.lock().unwrap_or_else(|e| e.into_inner()).took(tag, unsafe { *out }, info.allocationSize);
        }
    }
    res
}

unsafe extern "system" fn free(device: VkDevice, memory: VkDeviceMemory, host: *const c_void) {
    let Some(&(_, real)) = REAL.get() else { return };
    LEDGER.lock().unwrap_or_else(|e| e.into_inner()).gave(memory);
    unsafe { real(device, memory, host) };
}

/// What the driver says each heap holds before anything of ours is allocated.
pub(crate) fn device_created(inst: &VkInstanceFns, physical: VkPhysicalDevice, props: &VkPhysicalDeviceMemoryProperties, budget: bool) {
    if !ON {
        return;
    }
    let mut usage = VkPhysicalDeviceMemoryBudgetPropertiesEXT {
        sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
        pNext: std::ptr::null_mut(),
        heapBudget: [0; 16],
        heapUsage: [0; 16],
    };
    let mut query = VkPhysicalDeviceMemoryProperties2 {
        sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
        pNext: (&raw mut usage).cast(),
        memoryProperties: unsafe { std::mem::zeroed() },
    };
    if budget {
        unsafe { (inst.get_physical_device_memory_properties2)(physical, &mut query) };
    }
    for heap in 0..(props.memoryHeapCount as usize).min(16) {
        tracing::info!(
            heap,
            device_local = props.memoryHeaps[heap].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT != 0,
            size_mb = mb(props.memoryHeaps[heap].size),
            budget_mb = budget.then(|| mb(usage.heapBudget[heap])),
            used_mb = budget.then(|| mb(usage.heapUsage[heap])),
            "card memory: driver heap right after device creation, before any allocation of ours"
        );
    }
}

static RANGES: Mutex<BTreeMap<(u64, u64), String>> = Mutex::new(BTreeMap::new());

/// A range of title addresses and what the title or we made it for.
pub fn note_range(start: u64, len: u64, label: &str) {
    if ON && len > 0 {
        let mut ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner());
        let held = ranges.entry((start, len)).or_default();
        if !held.split("; ").any(|known| known == label) {
            if !held.is_empty() {
                held.push_str("; ");
            }
            held.push_str(label);
        }
    }
}

/// Forgets the range that starts at `start` and the ranges inside it.
pub fn forget_range(start: u64) {
    if !ON {
        return;
    }
    let mut ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let len = ranges.range((start, 0)..=(start, u64::MAX)).next_back().map_or(0, |(&(_, len), _)| len);
    let inside: Vec<_> = ranges.range((start, 0)..(start.saturating_add(len), 0)).map(|(&key, _)| key).collect();
    for key in inside {
        ranges.remove(&key);
    }
}

/// The ranges as disjoint `(start, end, index)` segments sorted by start, each address in the
/// innermost range holding it. Ranges nest or stand apart; of two that cross, the later start wins.
fn segments(ranges: &[(u64, u64)]) -> Vec<(u64, u64, usize)> {
    fn fill(out: &mut Vec<(u64, u64, usize)>, from: u64, to: u64, index: usize) {
        if from < to {
            out.push((from, to, index));
        }
    }
    let mut order: Vec<usize> = (0..ranges.len()).collect();
    order.sort_by_key(|&i| (ranges[i].0, std::cmp::Reverse(ranges[i].1)));
    let (mut out, mut open, mut at): (Vec<_>, Vec<(usize, u64)>, u64) = (Vec::new(), Vec::new(), 0);
    for i in order {
        let (start, len) = ranges[i];
        while let Some(&(parent, end)) = open.last()
            && end <= start
        {
            fill(&mut out, at, end, parent);
            at = at.max(end);
            open.pop();
        }
        if let Some(&(parent, _)) = open.last() {
            fill(&mut out, at, start, parent);
        }
        at = at.max(start);
        open.push((i, start.saturating_add(len)));
    }
    while let Some((parent, end)) = open.pop() {
        fill(&mut out, at, end, parent);
        at = at.max(end);
    }
    out
}

/// The index of the range `segments` give `addr`, or `none` for an address in no range.
fn range_of(segments: &[(u64, u64, usize)], addr: u64, none: usize) -> usize {
    let after = segments.partition_point(|&(start, ..)| start <= addr);
    after.checked_sub(1).map(|i| segments[i]).filter(|&(_, end, _)| addr < end).map_or(none, |(.., index)| index)
}

/// The `n` buckets holding the most, each with its `[held, stale]`, and the sum of the rest.
fn top(by_bucket: &[[u64; 2]], n: usize) -> (Vec<(usize, [u64; 2])>, [u64; 2]) {
    let mut order: Vec<usize> = (0..by_bucket.len()).filter(|&i| by_bucket[i][0] > 0).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(by_bucket[i][0]));
    let rest = order.split_off(n.min(order.len()));
    let other = rest.iter().fold([0; 2], |sum, &i| [sum[0] + by_bucket[i][0], sum[1] + by_bucket[i][1]]);
    (order.into_iter().map(|i| (i, by_bucket[i])).collect(), other)
}

fn tell_arena(when: &str) {
    const RANKED: usize = 20;
    let Some(vk) = crate::d3d12x::backend::initialized() else { return };
    let Some(arena) = vk.ctx.title_provider().ok().and_then(|provider| provider.arena()) else { return };
    let started = std::time::Instant::now();
    let split = arena.footprint();
    let ranges: Vec<_> = RANGES.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(&key, label)| (key, label.clone())).collect();
    let spans: Vec<(u64, u64)> = ranges.iter().map(|&(key, _)| key).collect();
    let segments = segments(&spans);
    let by_bucket = split.by_bucket(spans.len() + 1, |at| range_of(&segments, at, spans.len()));
    let page = arena.page();
    let pages_mb = |pages: u64| mb(pages * page);
    let (ranked, other) = top(&by_bucket, RANKED);
    tracing::info!(
        when,
        arena_chunks_mb = pages_mb(split.chunks),
        arena_held_mb = pages_mb(split.held.len() as u64),
        arena_held_leaving_the_title_mb = pages_mb(by_bucket.iter().map(|row| row[1]).sum()),
        arena_held_pool_backed_mb = pages_mb(split.pooled),
        arena_free_mb = pages_mb(split.free),
        arena_leaving_mb = pages_mb(split.leaving),
        arena_in_no_list_mb = pages_mb(split.in_no_list()),
        arena_ranges_held = ranked.len(),
        lock_wait_us = split.wait.as_micros() as u64,
        copy_us = split.copy.as_micros() as u64,
        bucket_us = (started.elapsed() - split.wait - split.copy).as_micros() as u64,
        "card memory: the arena's pages on the card, by list"
    );
    for (rank, (index, [held, stale])) in ranked.into_iter().enumerate() {
        let (start, len, label) = ranges.get(index).map_or((0, 0, "title memory with no recorded range"), |((start, len), label)| (*start, *len, label));
        tracing::info!(
            when,
            rank,
            start = format_args!("{start:#x}"),
            range_mb = mb(len),
            held_mb = pages_mb(held),
            held_leaving_the_title_mb = pages_mb(stale),
            what = label,
            "card memory: arena pages under a title range"
        );
    }
    tracing::info!(
        when,
        held_mb = pages_mb(other[0]),
        held_leaving_the_title_mb = pages_mb(other[1]),
        "card memory: arena pages under all other title ranges"
    );
}

/// The driver's device-local use less all we allocated, in MiB.
fn unexplained_mb(heap_used: u64, allocated: u64) -> i64 {
    (heap_used as i64 - allocated as i64) / (1 << 20)
}

/// `heap_used` is the driver's device-local heap use (`heap_usage`).
pub(crate) fn tell(when: &str, heap_used: Option<u64>) {
    if !ON {
        return;
    }
    let ledger = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    let total = ledger.total();
    let site = |site| mb(ledger.site(site));
    tracing::info!(
        when,
        arena_chunks_mb = site(Site::ArenaChunk),
        image_blocks_mb = site(Site::ImageBlock),
        title_pools_mb = site(Site::UmPool),
        pager_slabs_mb = site(Site::PagerSlab),
        bindless_pool_mb = site(Site::BindlessPool),
        texture_heap_mb = site(Site::TextureHeap),
        shared_heap_mb = site(Site::SharedHeap),
        feed_copies_mb = site(Site::FeedCopies),
        buffers_mb = site(Site::Buffer),
        descriptor_heaps_mb = site(Site::DescriptorHeap),
        compose_grid_mb = site(Site::ComposeGrid),
        capture_mb = site(Site::Capture),
        radv_anchor_mb = site(Site::Anchor),
        untagged_mb = site(Site::Untagged),
        allocated_by_us_mb = mb(total),
        unexplained_mb = heap_used.map(|used| unexplained_mb(used, total)),
        "card memory: device-local allocations by the place that made them; unexplained_mb is the driver's heap use less all of them: its own memory, the paged pools (`make_pages`) and the frame generation DLL, which allocate outside this ledger"
    );
    let mut buffers: Vec<_> = ledger.held.iter().filter(|(tag, held)| tag.site == Site::Buffer && **held > 0).map(|(tag, held)| (*tag, *held)).collect();
    drop(ledger);
    buffers.sort_by_key(|&(_, held)| std::cmp::Reverse(held));
    for (tag, held) in buffers.into_iter().take(12) {
        tracing::info!(when, at = format_args!("{}:{}", tag.file, tag.line), mb = mb(held), "card memory: device-local buffers by the line that asked for them");
    }
    tell_arena(when);
    crate::vk::memory::tell_images(when);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(site: Site) -> Tag {
        Tag { site, file: "", line: 0 }
    }

    #[test]
    fn a_ledger_holds_what_was_taken_and_not_yet_given_back_by_site() {
        let mut ledger = Ledger::default();
        ledger.took(tag(Site::ArenaChunk), 1, 64);
        ledger.took(tag(Site::ArenaChunk), 2, 64);
        ledger.took(tag(Site::TextureHeap), 3, 10);
        ledger.gave(1);
        ledger.gave(99);
        assert_eq!((ledger.site(Site::ArenaChunk), ledger.site(Site::TextureHeap), ledger.total()), (64, 10, 74));
    }

    #[test]
    fn the_innermost_range_holding_an_address_names_it_however_many_lie_inside() {
        let mut ranges = vec![(0x1000, 0x100000)];
        ranges.extend((0..100).map(|i| (0x2000 + i * 0x1000, 0x800)));
        ranges.push((0x200000, 0x1000));
        let segments = segments(&ranges);
        let none = ranges.len();
        assert_eq!(range_of(&segments, 0x2000 + 99 * 0x1000 + 0x10, none), 100);
        assert_eq!(range_of(&segments, 0x2000 + 0x900, none), 0);
        assert_eq!(range_of(&segments, 0x1000 + 0xfff00, none), 0);
        assert_eq!(range_of(&segments, 0x200800, none), 101);
        assert_eq!([range_of(&segments, 0x100, none), range_of(&segments, 0x101000, none)], [none, none]);
    }

    #[test]
    #[cfg(feature = "diagnostics")]
    fn a_range_noted_again_keeps_its_first_label_and_adds_only_new_ones() {
        note_range(0x7000_0000_0000, 0x1000, "a");
        note_range(0x7000_0000_0000, 0x1000, "a");
        note_range(0x7000_0000_0000, 0x1000, "b");
        let held = RANGES.lock().unwrap().get(&(0x7000_0000_0000, 0x1000)).cloned();
        forget_range(0x7000_0000_0000);
        assert_eq!(held.as_deref(), Some("a; b"));
    }

    #[test]
    fn what_the_driver_holds_beyond_our_allocations_is_the_unexplained_figure() {
        assert_eq!(unexplained_mb(10 << 20, 7 << 20), 3);
        assert_eq!(unexplained_mb(7 << 20, 10 << 20), -3);
    }

    #[test]
    fn the_ranked_ranges_and_the_rest_add_up_to_what_is_held() {
        let by_bucket = [[5, 1], [0, 0], [9, 2], [1, 1], [3, 0]];
        let (ranked, other) = top(&by_bucket, 2);
        assert_eq!(ranked, [(2, [9, 2]), (0, [5, 1])]);
        assert_eq!(other, [4, 1]);
        let held: u64 = ranked.iter().map(|(_, [held, _])| held).sum::<u64>() + other[0];
        assert_eq!(held, by_bucket.iter().map(|[held, _]| held).sum::<u64>());
    }
}
