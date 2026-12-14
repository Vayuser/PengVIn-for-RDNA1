#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Once, OnceLock};
use pengvin_probe::{Condvar, Mutex, MutexGuard};

use crate::vk::host::{ProviderFacts, TitleMemory};

use pengvin_win32::winmem as mem;

pub(crate) mod bind_stats;
pub(crate) mod binds;

const K64: usize = 64 << 10;

pub const CELL: usize = 4 << 20;
pub const SPACE: (usize, usize) = (pengvin_linux::mem::SPACE.start, pengvin_linux::mem::SPACE.end);
pub const SECTIONS: usize = 0x7556_0000_0000;

const APPLICATION_INFO: u32 = 0;
const INSTANCE_CREATE_INFO: u32 = 1;
const DEVICE_QUEUE_CREATE_INFO: u32 = 2;
const DEVICE_CREATE_INFO: u32 = 3;
const MEMORY_ALLOCATE_INFO: u32 = 5;
const EXTERNAL_MEMORY_BUFFER_CREATE_INFO: u32 = 1_000_072_000;
const EXPORT_MEMORY_ALLOCATE_INFO: u32 = 1_000_072_002;
const MEMORY_ALLOCATE_FLAGS_INFO: u32 = 1_000_060_000;
const MEMORY_ALLOCATE_DEVICE_ADDRESS: u32 = 0x2;
const MEMORY_ALLOCATE_DEVICE_ADDRESS_CAPTURE_REPLAY: u32 = 0x4;
const MEMORY_OPAQUE_CAPTURE_ADDRESS_ALLOCATE_INFO: u32 = 1_000_257_003;
const TIMELINE_FEATURES: u32 = 1_000_207_000;
const SYNCHRONIZATION2_FEATURES: u32 = 1_000_314_007;
const DYNAMIC_RENDERING_FEATURES: u32 = 1_000_044_003;
const BUFFER_DEVICE_ADDRESS_FEATURES: u32 = 1_000_257_004;
const QUEUE_GRAPHICS: u32 = 1;
const QUEUE_COMPUTE: u32 = 2;
const API_1_4: u32 = (1 << 22) | (4 << 12);
const OPAQUE_FD: u32 = 1;
const DEVICE_LOCAL: u32 = 1;
const HOST_VISIBLE: u32 = 2;
const HOST_COHERENT: u32 = 4;
const HOST_CACHED: u32 = 8;
const READ_WRITE: u32 = 3;
const ALIAS_SPACE: u32 = 0x8000_0000;
const ALIAS_IDENTITY: u32 = 0x0400_0000;
const RAW_INFO: u32 = 0x0100_0000;
const PAGED: u32 = 0x0800_0000;
const ON_CARD: u32 = 0x0200_0000;
const PLACE: u32 = 0x0080_0000;
const GIVE: u32 = 0x0040_0000;
const TAKE: u32 = 0x0020_0000;
const GRAIN: u64 = 2 << 20;
const OBJECT_TYPE_DEVICE: u32 = 3;

#[repr(C)]
struct ApplicationInfo {
    kind: u32,
    next: *const c_void,
    name: *const u8,
    version: u32,
    engine: *const u8,
    engine_version: u32,
    api: u32,
}

#[repr(C)]
struct InstanceCreateInfo {
    kind: u32,
    next: *const c_void,
    flags: u32,
    application: *const ApplicationInfo,
    layers: u32,
    layer_names: *const *const u8,
    extensions: u32,
    extension_names: *const *const u8,
}

#[repr(C)]
struct DeviceProperties {
    api: u32,
    driver: u32,
    vendor: u32,
    device: u32,
    kind: u32,
    name: [u8; 256],
    rest: [u64; 128],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MemoryType {
    flags: u32,
    heap: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MemoryHeap {
    size: u64,
    flags: u32,
}

#[repr(C)]
struct MemoryProperties {
    types: u32,
    kinds: [MemoryType; 32],
    heaps: u32,
    heap: [MemoryHeap; 16],
}

#[repr(C)]
struct QueueCreateInfo {
    kind: u32,
    next: *const c_void,
    flags: u32,
    family: u32,
    count: u32,
    priorities: *const f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct QueueFamily {
    flags: u32,
    count: u32,
    timestamp_bits: u32,
    granularity: [u32; 3],
}

#[repr(C)]
struct OneFeature {
    kind: u32,
    next: *const c_void,
    on: u32,
}

#[repr(C)]
struct DeviceCreateInfo {
    kind: u32,
    next: *const c_void,
    flags: u32,
    queues: u32,
    queue_infos: *const QueueCreateInfo,
    layers: u32,
    layer_names: *const *const u8,
    extensions: u32,
    extension_names: *const *const u8,
    features: *const c_void,
}

#[repr(C)]
struct ExportInfo {
    kind: u32,
    next: *const c_void,
    handles: u32,
}

#[repr(C)]
struct CaptureAddress {
    kind: u32,
    next: *const c_void,
    address: u64,
}

#[repr(C)]
struct AllocateFlags {
    kind: u32,
    next: *const c_void,
    flags: u32,
    device_mask: u32,
}

#[repr(C)]
struct AllocateInfo {
    kind: u32,
    next: *const c_void,
    size: u64,
    memory_type: u32,
}

type CreateInstance =
    unsafe extern "system" fn(*const InstanceCreateInfo, *const c_void, *mut usize) -> i32;
type EnumerateDevices = unsafe extern "system" fn(usize, *mut u32, *mut usize) -> i32;
type GetProperties = unsafe extern "system" fn(usize, *mut DeviceProperties);
type GetMemoryProperties = unsafe extern "system" fn(usize, *mut MemoryProperties);
type GetQueueFamilies = unsafe extern "system" fn(usize, *mut u32, *mut QueueFamily);
pub(crate) type GetDeviceProcAddr =
    unsafe extern "system" fn(usize, *const u8) -> Option<unsafe extern "system" fn()>;
type CreateDevice =
    unsafe extern "system" fn(usize, *const DeviceCreateInfo, *const c_void, *mut usize) -> i32;
type Allocate =
    unsafe extern "system" fn(usize, *const AllocateInfo, *const c_void, *mut u64) -> i32;
type Free = unsafe extern "system" fn(usize, u64, *const c_void);
type Map = unsafe extern "system" fn(usize, u64, u64, u64, u32, *mut *mut c_void) -> i32;

#[derive(Clone, Copy)]
struct Page {
    card: bool,
    gone: bool,
    had_title_view: bool,
    last: u32,
    asked: u32,
    how: Asked,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Never,
    BeforeMapped,
    QueuesIdle,
    Forced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    TitleCommitted,
    TitlePages,
    TitleResources,
    Images,
    Ours,
}

pub const ORIGINS: [Origin; 5] = [Origin::TitleCommitted, Origin::TitlePages, Origin::TitleResources, Origin::Images, Origin::Ours];

struct Pool {
    origin: Origin,
    vram: bool,
    paged: bool,
    /// Whether this pool's RAM pages are counted in the driver's `VK_EXT_memory_budget` heap usage (false for `radv_um` paged pools).
    in_driver_heap: bool,
    memory: u64,
    window: usize,
    cpu: usize,
    bytes: u64,
    views: u64,
    dead: bool,
    places: Vec<(usize, usize)>,
    want_card: bool,
    pages: Vec<Page>,
}

fn pages_of(bytes: u64, card: bool) -> Vec<Page> {
    vec![Page { card, gone: false, had_title_view: false, last: 0, asked: 0, how: Asked::Never }; bytes.div_ceil(GRAIN) as usize]
}

/// Also indexed by pool and offset, so `all_views` finds the views over a pool range without walking every view under unified memory's lock.
#[derive(Default)]
struct Views {
    by_at: BTreeMap<usize, (usize, u32, u64)>,
    by_pool: HashMap<u32, PoolViews>,
    physical: crate::title_memory::physical::Physical,
    resident: crate::title_memory::resident::Resident,
    tracked: bool,
}

/// One pool's views: those of at most `SHORT` bytes by `(offset, address)`, so the ones over a range
/// start at most `SHORT` before it, and the longer ones, which are few, in a list.
#[derive(Default)]
struct PoolViews {
    short: BTreeMap<(u64, usize), usize>,
    long: Vec<(u64, usize, usize)>,
}

const SHORT: usize = 2 << 20;

impl Views {
    fn insert(&mut self, at: usize, view: (usize, u32, u64)) -> Option<(usize, u32, u64)> {
        let old = self.by_at.insert(at, view);
        if let Some(old) = old {
            self.unindex(at, old);
            self.note(at, old.0, None, "previous view unmap");
        }
        let (bytes, pool, offset) = view;
        self.note(at, bytes, Some((pool, offset)), "view map");
        let pool = self.by_pool.entry(pool).or_default();
        if bytes <= SHORT {
            pool.short.insert((offset, at), bytes);
        } else {
            pool.long.push((offset, at, bytes));
        }
        old
    }

    fn remove(&mut self, at: &usize) -> Option<(usize, u32, u64)> {
        let view = self.by_at.remove(at)?;
        self.unindex(*at, view);
        self.note(*at, view.0, None, "view removal");
        Some(view)
    }

    fn note(&mut self, at: usize, bytes: usize, backing: Option<(u32, u64)>, what: &'static str) {
        let result = if self.tracked {
            let physical = self.physical.mapping(at, bytes, backing);
            let resident = self.resident.change(at, bytes, backing.is_some());
            physical.and(resident)
        } else {
            crate::title_memory::in_window(at, bytes).map(|_| ())
        };
        if let Err(err) = result {
            tracing::error!(%err, what, "title_memory: a view outside the 128 GiB window");
        }
    }

    fn unindex(&mut self, at: usize, (bytes, pool, offset): (usize, u32, u64)) {
        let Some(views) = self.by_pool.get_mut(&pool) else {
            return;
        };
        if bytes <= SHORT {
            views.short.remove(&(offset, at));
        } else {
            views.long.retain(|&(_, base, _)| base != at);
        }
        if views.short.is_empty() && views.long.is_empty() {
            self.by_pool.remove(&pool);
        }
    }

    fn over(
        &self,
        pool: u32,
        from: u64,
        to: u64,
    ) -> impl Iterator<Item = (usize, usize, u64)> + '_ {
        let views = self.by_pool.get(&pool);
        let short = views.into_iter().flat_map(move |v| {
            v.short
                .range((from.saturating_sub(SHORT as u64), 0)..(to, 0))
                .map(|(&(offset, at), &bytes)| (at, bytes, offset))
        });
        let long = views.into_iter().flat_map(|v| {
            v.long
                .iter()
                .map(|&(offset, at, bytes)| (at, bytes, offset))
        });
        short
            .chain(long)
            .filter(move |&(_, bytes, offset)| offset < to && offset + bytes as u64 > from)
    }
}

impl std::ops::Deref for Views {
    type Target = BTreeMap<usize, (usize, u32, u64)>;

    fn deref(&self) -> &Self::Target {
        &self.by_at
    }
}

impl<'a> IntoIterator for &'a Views {
    type Item = (&'a usize, &'a (usize, u32, u64));
    type IntoIter = std::collections::btree_map::Iter<'a, usize, (usize, u32, u64)>;

    fn into_iter(self) -> Self::IntoIter {
        self.by_at.iter()
    }
}

struct State {
    pools: Vec<Option<Pool>>,
    views: Views,
    spans: BTreeMap<usize, usize>,
    refused: bool,
    seq: u64,
    changed: VecDeque<(u64, usize, usize)>,
    kept: BTreeMap<usize, KeptCpu>,
}

#[derive(Debug)]
struct KeptCpu {
    len: usize,
    memory: u64,
    offset: u64,
    /// The pools the CPU's view of the range shows, each pinned by one count of `views` until
    /// [`restore_gpu_identity`], so a title unmap cannot free them under the redirect.
    pools: Vec<u32>,
    shown: bool,
    broken: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepCpuRefusal {
    Misaligned,
    Outside,
    NoMemory,
    NotShown,
    Overlap,
}

const CHANGES: usize = 1 << 16;

impl State {
    fn touched(&mut self, at: usize, len: usize) {
        self.seq += 1;
        if self.changed.len() == CHANGES {
            self.changed.pop_front();
        }
        self.changed.push_back((self.seq, at, len));
    }
}

struct Um {
    device: usize,
    device_proc: GetDeviceProcAddr,
    gives: bool,
    families: [u32; 2],
    compute_queues: u32,
    name: String,
    allocate: Allocate,
    free: Free,
    map: Map,
    door: &'static crate::vk::provider::Provider,
    ram: Option<u32>,
    vram: Option<u32>,
    anchor: u64,
    memory: TitleMemory,
    provider: ProviderFacts,
    identity: (Vec<(u64, u64)>, u32),
    addressed: Vec<u64>,
    state: Mutex<State>,
}

unsafe impl Send for Um {}
unsafe impl Sync for Um {}

/// The card's address of title address 0: [`TitleMemory::card_base`] of the provider, stored once
/// by `load` before any title memory exists. Zero, its value before then, is identity.
static CARD_BASE: AtomicU64 = AtomicU64::new(0);

/// Null stays null, so a zero address keeps meaning "none".
#[inline]
pub fn to_gpu_va(va: u64) -> u64 {
    card_address(CARD_BASE.load(Ordering::Relaxed), va)
}

#[inline]
const fn card_address(base: u64, va: u64) -> u64 {
    if va == 0 { 0 } else { va.wrapping_add(base) }
}

#[cfg(test)]
mod card_address_tests {
    use super::*;

    const TITLE: [u64; 5] = [1, SPACE.0 as u64, 0x12_3456_7000, SPACE.1 as u64 - K64 as u64, SPACE.1 as u64 - 1];

    fn card(memory: TitleMemory, va: u64) -> u64 {
        card_address(memory.card_base(), va)
    }

    #[test]
    fn identity_title_addresses_are_the_cards() {
        let memory = TitleMemory::Identity;
        assert_eq!(card(memory, 0), 0);
        for va in TITLE.into_iter().chain([u64::MAX]) {
            assert_eq!(card(memory, va), va);
        }
    }

    #[test]
    fn rebased_title_addresses_are_offsets_into_the_arena() {
        let base = 0x7ffc_0000_0000;
        let memory = TitleMemory::Rebased { base, size: SPACE.1 as u64 };
        assert!(memory.holds(SPACE.0 as u64, (SPACE.1 - SPACE.0) as u64));
        assert_eq!(card(memory, 0), 0);
        for va in TITLE {
            assert_eq!(card(memory, va), base + va);
        }
        assert_eq!(card(memory, SPACE.1 as u64 - 1), base + SPACE.1 as u64 - 1);
        assert_eq!(card(memory, SPACE.1 as u64), base + SPACE.1 as u64);
        assert!(!memory.holds(SPACE.1 as u64, 1));
    }
}

static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// Bytes of pages of ours that no pool in `state.pools` holds while the kernel may, per origin (as
/// [`ORIGINS`] lists them), in RAM (`[0]`) or asked for the card (`[1]`) (#1741):
/// - a pool being made: the driver makes every page, a buffer the kernel counts, before
///   `state.pools` holds the pool (the title's 6236 MiB pool of physical pages took up to 2 s on
///   an RX 7800 XT), and [`pool_to_card`]'s card copy before the swap;
/// - the pages [`pool_to_card`] swapped out, until they are given back.
///
/// Changed under the state lock where a pool goes in or its pages out, so [`accounts`] finds the
/// bytes in one place.
static UNPOOLED: [[AtomicU64; 2]; ORIGINS.len()] = [const { [const { AtomicU64::new(0) }; 2] }; ORIGINS.len()];
static STORES: Mutex<BTreeMap<(u64, usize), pengvin_linux::mem::Store>> = Mutex::new(BTreeMap::new());

fn stores() -> MutexGuard<'static, BTreeMap<(u64, usize), pengvin_linux::mem::Store>> {
    STORES.lock().unwrap_or_else(|e| e.into_inner())
}
static LIVE_VRAM: AtomicU64 = AtomicU64::new(0);

const PAGES: usize = 1 << 21;
static COVER: [AtomicU64; PAGES / 64] = [const { AtomicU64::new(0) }; PAGES / 64];
static VIEWED: [AtomicU64; PAGES / 64] = [const { AtomicU64::new(0) }; PAGES / 64];
static CARD: [AtomicU64; PAGES / 64] = [const { AtomicU64::new(0) }; PAGES / 64];
static USED: [AtomicU64; PAGES / 64] = [const { AtomicU64::new(0) }; PAGES / 64];
/// What the title asked of its memory, range by range: write-combined or write-back, and whether as the graphics heap (`XMemVirtualAlloc` flags `0x27`).
/// A later ask over a range replaces the earlier one there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AskedRange {
    len: usize,
    combined: bool,
    heap: bool,
}

#[derive(Default)]
pub(crate) struct Requested(BTreeMap<usize, AskedRange>);

impl Requested {
    pub(crate) fn ask(&mut self, at: usize, len: usize, combined: bool, heap: bool) {
        let end = at.saturating_add(len);
        if end == at {
            return;
        }
        let over: Vec<(usize, AskedRange)> = self
            .0
            .range(..end)
            .rev()
            .take_while(|&(&start, range)| start.saturating_add(range.len) > at)
            .map(|(&start, &kept)| (start, kept))
            .collect();
        for (start, was) in over {
            self.0.remove(&start);
            if start < at {
                self.0.insert(start, AskedRange { len: at - start, ..was });
            }
            let kept_end = start.saturating_add(was.len);
            if kept_end > end {
                self.0.insert(end, AskedRange { len: kept_end - end, ..was });
            }
        }
        self.0.insert(at, AskedRange { len, combined, heap });
    }

    pub(crate) fn at(&self, at: usize, len: usize) -> Option<bool> {
        let end = at.saturating_add(len);
        let from = self.0.range(..=at).next_back().map_or(at, |(&start, _)| start);
        let mut covered = at;
        let mut how = None;
        for (&start, range) in self.0.range(from..end) {
            let kept_end = start.saturating_add(range.len);
            if kept_end <= covered {
                continue;
            }
            if start > covered || *how.get_or_insert(range.combined) != range.combined {
                return None;
            }
            covered = kept_end;
            if covered >= end {
                return how;
            }
        }
        None
    }

    pub(crate) fn combined(&self) -> Vec<(u64, u64)> {
        self.0
            .iter()
            .filter(|&(_, range)| range.combined)
            .map(|(&at, range)| (at as u64, at.saturating_add(range.len) as u64))
            .collect()
    }

    pub(crate) fn heap(&self) -> Vec<(u64, u64)> {
        self.0
            .iter()
            .filter(|&(_, range)| range.heap)
            .map(|(&at, range)| (at as u64, at.saturating_add(range.len) as u64))
            .collect()
    }
}

static ASKED: Mutex<Requested> = Mutex::new(Requested(BTreeMap::new()));

pub fn asked(at: usize, len: usize, combined: bool, heap: bool) {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).ask(at, len, combined, heap);
}

pub(crate) fn asked_combined() -> Vec<(u64, u64)> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).combined()
}

pub fn asked_heap() -> Vec<(u64, u64)> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).heap()
}

pub fn cpu_only(at: usize, len: usize) -> bool {
    crate::cpu_only::REGISTRY.add(at, len)
}

pub fn cpu_only_holds(at: usize, len: usize) -> bool {
    crate::cpu_only::REGISTRY.holds(at, len)
}

pub fn cpu_only_touches(at: usize, len: usize) -> bool {
    crate::cpu_only::REGISTRY.touches(at, len)
}

pub fn cpu_only_gone(at: usize, len: usize, why: &str) {
    if len == 0 || !crate::cpu_only::REGISTRY.touches(at, len) {
        return;
    }
    // Under the state lock, as mappings decide (`cpu_only`): a mapping after this reveals itself.
    let (gone, shown) = match get() {
        Some(um) => {
            let state = um.state();
            let gone = crate::cpu_only::REGISTRY.carve(at, len);
            let shown: Vec<(usize, usize)> = gone
                .iter()
                .flat_map(|&(start, bytes)| runs_of(start, bytes, true))
                .collect();
            for &(start, bytes) in &shown {
                for entry in title_entries(&state, start, bytes) {
                    WAITING.stage(entry, binds::Order::Next, None);
                }
            }
            (gone, shown)
        }
        None => (crate::cpu_only::REGISTRY.carve(at, len), Vec::new()),
    };
    let mb = shown.iter().map(|r| r.1).sum::<usize>() >> 20;
    for &(start, bytes) in &gone {
        tracing::warn!(
            at = format_args!("{start:#x}"),
            mb = bytes >> 20,
            shown_mb = mb,
            why,
            "title memory asked for without GPU access is shown to the card from now on"
        );
    }
    flush_pending_reveals();
}

pub fn cpu_only_released(at: usize, len: usize) {
    if len == 0 || !crate::cpu_only::REGISTRY.touches(at, len) {
        return;
    }
    match get() {
        Some(um) => {
            let _state = um.state();
            let _ = crate::cpu_only::REGISTRY.carve(at, len);
        }
        None => {
            let _ = crate::cpu_only::REGISTRY.carve(at, len);
        }
    }
}

pub(crate) fn asked_each(ranges: &[(usize, usize)]) -> Vec<Option<bool>> {
    let asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    ranges.iter().map(|&(at, len)| asked.at(at, len)).collect()
}

pub(crate) fn mapped(at: usize, len: usize) -> bool {
    pengvin_linux::mem::shown(at, len)
}

static REFUSED: AtomicBool = AtomicBool::new(false);

fn pages(at: usize, len: usize) -> std::ops::Range<usize> {
    (at >> 16)..(at.saturating_add(len).saturating_add(K64 - 1) >> 16).min(PAGES)
}

fn mark(map: &[AtomicU64], at: usize, len: usize, on: bool) {
    for page in pages(at, len) {
        let bit = 1u64 << (page % 64);
        if on {
            map[page / 64].fetch_or(bit, Ordering::Release);
        } else {
            map[page / 64].fetch_and(!bit, Ordering::Release);
        }
    }
}

fn marked(map: &[AtomicU64], at: usize, len: usize) -> impl Iterator<Item = bool> + '_ {
    pages(at, len.max(1)).map(|page| map[page / 64].load(Ordering::Acquire) & 1 << (page % 64) != 0)
}

fn shown_pages(at: usize, len: usize) -> impl Iterator<Item = bool> {
    pages(at, len.max(1)).map(|page| pengvin_linux::mem::shown_any(page << 16, K64))
}

fn inside(at: usize, len: usize) -> bool {
    at >= SPACE.0 && at.checked_add(len.max(1)).is_some_and(|end| end <= SPACE.1)
}

fn card(pool: &Pool) {
    let alone = pool.vram && !pool.dead && pool.places.len() == 1;
    for &(at, len) in &pool.places {
        mark(&CARD, at, len, alone);
    }
}

fn recover(state: &State, at: usize, len: usize) {
    let first = at >> 16;
    let last = (at.saturating_add(len).saturating_add(K64 - 1) >> 16).min(PAGES);
    for page in first..last {
        let bit = 1u64 << (page % 64);
        if covered(state, page << 16, (page + 1) << 16) {
            COVER[page / 64].fetch_or(bit, Ordering::Release);
        } else {
            COVER[page / 64].fetch_and(!bit, Ordering::Release);
        }
    }
}

pub(crate) fn own(bytes: usize, card: bool, origin: Origin) -> Option<usize> {
    own_leaving(None, bytes, card, !card, 0, origin)
}

pub(crate) fn own_leaving_reserve(bytes: usize) -> Option<usize> {
    own_leaving(None, bytes, true, false, card_reserve(), Origin::Images)
}

/// Memory of ours below 4 GiB that the card reads and the CPU only writes: on the card when it has room past twice the driver's headroom, else in RAM.
/// Its 2 MiB pages are residency's after.
pub(crate) fn own_low_card(bytes: usize) -> Option<usize> {
    own_leaving(None, bytes, true, true, card_reserve(), Origin::Ours)
}

pub(crate) fn own_at(at: usize, bytes: usize) -> Option<usize> {
    (at.is_multiple_of(CELL) && inside(at, bytes)).then(|| own_leaving(Some(at), bytes, false, true, 0, Origin::Ours)).flatten()
}

pub(crate) fn own_at_card(at: usize, bytes: usize) -> Option<usize> {
    (at.is_multiple_of(CELL) && inside(at, bytes)).then(|| own_leaving(Some(at), bytes, true, true, 0, Origin::Ours)).flatten()
}

/// `low`: below 4 GiB, where a 32-bit address reaches it.
fn own_leaving(placed: Option<usize>, bytes: usize, card: bool, low: bool, spare: u64, origin: Origin) -> Option<usize> {
    use mem::GetCurrentProcess;
    const REACH: usize = 0xE000_0000;
    get()?;
    let (lowest, highest) = if low {
        (SPACE.0, REACH)
    } else {
        (REACH, SPACE.1)
    };
    let mut requirements = mem::MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: (highest - 1) as *mut c_void,
        Alignment: CELL,
    };
    let mut parameter = mem::MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = mem::MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let bytes = bytes.next_multiple_of(CELL);
    let at = unsafe {
        match placed {
            Some(at) => mem::VirtualAlloc2(
                GetCurrentProcess(),
                at as *mut c_void,
                bytes,
                mem::MEM_RESERVE | mem::MEM_COMMIT,
                mem::PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            ),
            None => mem::VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null_mut(),
                bytes,
                mem::MEM_RESERVE | mem::MEM_COMMIT,
                mem::PAGE_READWRITE,
                &mut parameter,
                1,
            ),
        }
    } as usize;
    if at == 0 || placed.is_some_and(|asked| asked != at) {
        return None;
    }
    let pool = {
        let _pooling = pengvin_probe::span!("unified memory: the driver makes a pool of pages");
        pool_leaving(bytes as u64, card, card, spare, origin)
    };
    let Some((id, _)) = pool else {
        unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
        return None;
    };
    if !map_timed(id, 0, bytes, at, READ_WRITE, true, false, false) {
        pool_gone(id);
        unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
        return None;
    }
    span(at, bytes);
    Some(at)
}

fn card_reserve() -> u64 {
    let Some(kind) = get().and_then(|um| um.vram) else {
        return 0;
    };
    crate::vk::VkContext::global()
        .map(|ctx| ctx.heap_headroom(ctx.memory_properties.memoryTypes[kind as usize].heapIndex))
        .unwrap_or(0)
}

pub(crate) fn disown(at: usize) {
    let Some(um) = get() else {
        return;
    };
    let Some((len, id, _)) = um.state().views.get(&at).copied() else {
        return;
    };
    unalias_ours(at, len);
    pool_gone(id);
    span_gone(at);
    unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
}

fn symbol_unused_guard() {}

fn card_memory_vk(memory: &crate::vk::ffi::VkPhysicalDeviceMemoryProperties) -> Option<u32> {
    let kinds = &memory.memoryTypes[..memory.memoryTypeCount as usize];
    let kind = kinds
        .iter()
        .position(|k| k.propertyFlags == DEVICE_LOCAL | HOST_VISIBLE | HOST_COHERENT)?;
    let reached = memory.memoryHeaps[kinds[kind].heapIndex as usize].size;
    if reached < 4 << 30 {
        tracing::warn!(
            mb = reached >> 20,
            "unified memory: the CPU reaches too little of the card's own memory (resizable BAR off); title memory stays in RAM"
        );
        return None;
    }
    Some(kind as u32)
}

/// The driver's givePages says its door can take pages back; an arena's door only declares the space.
const fn gives_pages(caps: bool, provider: ProviderFacts) -> bool {
    caps && provider.shows_device_memory
}

fn load() -> Result<Um, String> {
    // Nothing else may map where the driver maps title pages with MAP_FIXED; `main` claims the space first, this covers tests and other binaries.
    pengvin_linux::mem::hold(pengvin_linux::mem::SPACE).map_err(|why| format!("the title's addresses are not ours: {why}"))?;
    let ctx = crate::vk::VkContext::global().map_err(|e| e.to_string())?;
    let name = ctx.device_name.clone();
    let provider = ctx.host().provider;
    let memory = ctx.host().title_memory();
    let ram = ram_type(provider, &ctx.memory_properties).map_err(|why| format!("{name}: {why}"))?;
    let vram = pool_card_type(memory, || card_memory_vk(&ctx.memory_properties));

    let device = ctx.device;
    let device_proc: GetDeviceProcAddr =
        unsafe { std::mem::transmute(ctx.inst.get_device_proc_addr) };
    let allocate: Allocate = unsafe { std::mem::transmute(ctx.dev.allocate_memory) };
    let free: Free = unsafe { std::mem::transmute(ctx.dev.free_memory) };
    let map: Map = unsafe { std::mem::transmute(ctx.dev.map_memory) };
    let door = ctx.title_provider().map_err(|why| match why {
        crate::vk::host::Refusal::NoEntry { .. } => why.to_string(),
        _ => format!("{name}: {why}"),
    })?;

    let graphics = ctx.graphics_queue().family();
    let compute = ctx.compute_queue().family();
    let compute_count = 1u32;

    if !memory.holds(SPACE.0 as u64, (SPACE.1 - SPACE.0) as u64) {
        return Err(format!(
            "{name}: the arena ({memory:?}) does not hold the title's addresses [{:#x}, {:#x})",
            SPACE.0, SPACE.1
        ));
    }

    let mut um = Um {
        device,
        device_proc,
        gives: gives_pages(ctx.um_caps().give_pages, provider),
        families: [graphics, compute],
        compute_queues: compute_count,
        name: name.clone(),
        allocate,
        free,
        map,
        door,
        ram,
        vram,
        anchor: 0,
        memory,
        provider,
        identity: (Vec::new(), 0),
        addressed: Vec::new(),
        state: Mutex::new(State {
            pools: Vec::new(),
            views: Views::default(),
            spans: BTreeMap::new(),
            refused: false,
            seq: 0,
            changed: VecDeque::new(),
            kept: BTreeMap::new(),
        }),
    };
    let (anchor, window) = anchor_memory(provider, || um.memory(K64 as u64, false, Origin::Ours).map(|(memory, window, _)| (memory, window)))
        .ok_or(format!("{name}: no exportable host memory"))?;
    um.anchor = anchor;
    probe_anchor(provider, || {
        let probe = unsafe {
            mem::VirtualAlloc(
                std::ptr::null(),
                K64,
                mem::MEM_RESERVE | mem::MEM_COMMIT,
                mem::PAGE_READWRITE,
            )
        };
        if probe.is_null() {
            return Err("no 64 KiB of address space for the probe".into());
        }
        let shown = um.show(anchor, 0, K64, probe as usize)
            && unsafe {
                (window as *mut u64).write_volatile(0x756e_6966_6965_6421);
                (probe as *const u64).read_volatile() == 0x756e_6966_6965_6421
            };
        um.hide(probe as usize, K64);
        unsafe { mem::VirtualFree(probe, 0, mem::MEM_RELEASE) };
        if !shown {
            return Err(format!(
                "{name}: the driver does not show its memory at an address of ours"
            ));
        }
        Ok(())
    })?;
    if !um.declare(SPACE.0, SPACE.1 - SPACE.0, ALIAS_SPACE | ALIAS_IDENTITY) {
        return Err(format!(
            "{name}: the driver does not map title memory at the title's own addresses on the card"
        ));
    }
    if !um.pages_shown_in_place() {
        return Err(format!(
            "{name}: the driver does not show a title page from inside a pool's 2 MiB buffer"
        ));
    }
    if binds_identity_windows(provider) {
        let (windows, kind) = identity_memory(ctx, &um)
            .ok_or_else(|| format!("{name}: no memory to bind objects at title addresses"))?;
        um.addressed = address_buffers(ctx, &windows)
            .map_err(|why| format!("{name}: title addresses are not buffer device addresses: {why}"))?;
        um.identity = (windows, kind);
    }
    CARD_BASE.store(memory.card_base(), Ordering::Relaxed);
    tracing::info!(
        ram,
        vram = ?vram,
        budget_mb = ?vram.and_then(|kind| ctx.heap_budget(ctx.memory_properties.memoryTypes[kind as usize].heapIndex)).map(|(b, u)| (b >> 20, u >> 20)),
        ?memory,
        "unified memory: title VA [4 MiB, 128 GiB) bound to single VkContext VkDevice"
    );
    Ok(um)
}

fn request_with(send: impl FnOnce(*mut *mut c_void) -> crate::vk::ffi::VkResult) -> Result<*mut c_void, crate::vk::ffi::VkResult> {
    let mut out = std::ptr::null_mut();
    let result = send(&mut out);
    if result == crate::vk::ffi::VK_SUCCESS { Ok(out) } else { Err(result) }
}

fn ram_type(provider: ProviderFacts, memory: &crate::vk::ffi::VkPhysicalDeviceMemoryProperties) -> Result<Option<u32>, &'static str> {
    if !provider.shows_device_memory {
        return Ok(None);
    }
    let kinds = &memory.memoryTypes[..memory.memoryTypeCount as usize];
    let ram = kinds.iter().position(|k| k.propertyFlags == HOST_VISIBLE | HOST_COHERENT | HOST_CACHED);
    ram.map(|kind| Some(kind as u32)).ok_or("no cached host-visible memory type")
}

fn pool_card_type(memory: TitleMemory, find: impl FnOnce() -> Option<u32>) -> Option<u32> {
    if memory.pools_on_card() { find() } else { None }
}

pub(crate) fn pool_pages(
    from: crate::vk::provider::PagesFrom,
    bytes: u64,
    described: &[crate::vk::ffi::VkUnifiedMemoryPagePENGVIN],
) -> pengvin_linux::mem::Pages {
    pengvin_linux::mem::Pages {
        kind: if from.card { pengvin_linux::mem::Kind::Card } else { pengvin_linux::mem::Kind::Ram },
        fd: from.fd,
        ours: false,
        bytes: bytes as usize,
        grain: GRAIN as usize,
        offsets: described.iter().map(|page| (page.present != 0).then_some(page.mapOffset)).collect(),
        whole: from.card,
        window: true,
    }
}

fn anchor_memory(provider: ProviderFacts, make: impl FnOnce() -> Option<(u64, usize)>) -> Option<(u64, usize)> {
    if provider.shows_device_memory { make() } else { Some((0, 0)) }
}

fn probe_anchor(provider: ProviderFacts, probe: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if provider.shows_device_memory { probe() } else { Ok(()) }
}

const fn binds_identity_windows(provider: ProviderFacts) -> bool {
    provider.shows_device_memory
}

static UM: OnceLock<Result<Um, String>> = OnceLock::new();

fn loaded() -> &'static Result<Um, String> {
    static RESIDENCY: Once = Once::new();
    let um = UM.get_or_init(load);
    if um.is_ok() {
        RESIDENCY.call_once(|| {
            if let Err(why) = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "title memory residency", 0, || {
                crate::topology::pin_background_worker();
                residency();
            })
            {
                tracing::warn!(%why, "unified memory: no residency thread; title memory stays where it is first placed");
            }
        });
    }
    um
}

fn get() -> Option<&'static Um> {
    loaded().as_ref().ok()
}

fn initialized() -> Option<&'static Um> {
    UM.get()?.as_ref().ok()
}

pub(crate) fn up() -> bool {
    get().is_some()
}

pub(crate) fn shows_device_memory() -> Option<bool> {
    initialized().map(|um| um.provider.shows_device_memory)
}

#[allow(dead_code)] // Wired in U34 Part 2.
pub(crate) fn track_title_pages() {
    let Some(um) = get() else {
        return;
    };
    let mut state = um.state();
    if state.views.tracked {
        return;
    }
    state.views.tracked = true;
    let views: Vec<(usize, (usize, u32, u64))> = state.views.by_at.iter().map(|(&at, &view)| (at, view)).collect();
    for (at, (bytes, pool, offset)) in views {
        state.views.note(at, bytes, Some((pool, offset)), "view map");
    }
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) fn title_page_deltas(
    prev_residency: u64,
    prev_physical: u64,
) -> (
    (u64, crate::title_memory::resident::Delta),
    (u64, crate::title_memory::physical::Delta),
) {
    let Some(um) = get() else {
        return ((0, Vec::new()), (0, Vec::new()));
    };
    let state = um.state();
    (
        state.views.resident.since(prev_residency),
        state.views.physical.since(prev_physical),
    )
}

/// Outside `#[cfg(test)]`, only [`flush_and_snapshot_title_pages`] can construct this type.
#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) struct TitlePageDelta {
    residency_version: u64,
    residency_delta: crate::title_memory::resident::Delta,
    physical_version: u64,
    physical_delta: crate::title_memory::physical::Delta,
    remap_epoch: u64,
}

#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
impl TitlePageDelta {
    pub(crate) fn remap_epoch(&self) -> u64 {
        self.remap_epoch
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        u64,
        crate::title_memory::resident::Delta,
        u64,
        crate::title_memory::physical::Delta,
        u64,
    ) {
        (
            self.residency_version,
            self.residency_delta,
            self.physical_version,
            self.physical_delta,
            self.remap_epoch,
        )
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        residency_version: u64,
        residency_delta: crate::title_memory::resident::Delta,
        physical_version: u64,
        physical_delta: crate::title_memory::physical::Delta,
        remap_epoch: u64,
    ) -> Self {
        Self {
            residency_version,
            residency_delta,
            physical_version,
            physical_delta,
            remap_epoch,
        }
    }
}

/// Lock order: `views` (`um.state()`) -> the queue's lock (a leaf). The map and unmap paths stage their entries under `um.state()`,
/// so a view a snapshot reads under it has its entry staged, being bound, or applied.
#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
fn flush_and_snapshot_views(
    queue: &binds::Pending,
    mut flush: impl FnMut() -> Result<(), binds::BindFailed>,
    mut read_views: impl FnMut(&mut dyn FnMut(&Views)),
    prev_residency: u64,
    prev_physical: u64,
) -> Result<TitlePageDelta, binds::BindFailed> {
    loop {
        flush()?;
        let mut out = None;
        read_views(&mut |views| {
            if let Some(remap_epoch) = queue.settled() {
                let (residency_version, residency_delta) = views.resident.since(prev_residency);
                let (physical_version, physical_delta) = views.physical.since(prev_physical);
                out = Some(TitlePageDelta {
                    residency_version,
                    residency_delta,
                    physical_version,
                    physical_delta,
                    remap_epoch,
                });
            }
        });
        if let Some(delta) = out {
            return Ok(delta);
        }
        std::thread::yield_now();
    }
}

/// A failed bind gives no delta: the caller keeps its old map and hands the error up.
#[allow(dead_code)] // Wired into live submissions in U34 Part 3.
pub(crate) fn flush_and_snapshot_title_pages(
    prev_residency: u64,
    prev_physical: u64,
) -> Result<TitlePageDelta, binds::BindFailed> {
    track_title_pages();
    let Some(um) = get() else {
        return Ok(TitlePageDelta {
            residency_version: 0,
            residency_delta: Vec::new(),
            physical_version: 0,
            physical_delta: Vec::new(),
            remap_epoch: 0,
        });
    };
    flush_and_snapshot_views(
        &WAITING,
        || {
            WAITING
                .flush(
                    None,
                    |o| o == binds::Order::Next,
                    binds::Effect::Now,
                    |batch, effect| bind_batch(batch, effect, bind_stats::Why::Other),
                    bound,
                )
                .map(drop)
        },
        |visit| {
            let state = um.state();
            visit(&state.views);
        },
        prev_residency,
        prev_physical,
    )
}

impl Um {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn memory(&self, bytes: u64, combined: bool, origin: Origin) -> Option<(u64, usize, bool)> {
        if combined && let Some((memory, window)) = self.card_memory(bytes, origin) {
            return Some((memory, window, true));
        }
        self.memory_of(bytes, self.ram?)
            .map(|(memory, window)| (memory, window, false))
    }

    fn paged_memory(&self, bytes: u64, card: bool, spare: u64, origin: Origin) -> Option<(usize, usize, bool)> {
        if card
            && self.card_room(bytes, spare, origin)
            && let Some((window, cpu)) = self.paged(bytes, true)
        {
            LIVE_VRAM.fetch_add(bytes, Ordering::Relaxed);
            return Some((window, cpu, true));
        }
        self.paged(bytes, false).map(|(window, cpu)| (window, cpu, false))
    }

    fn pages_shown_in_place(&self) -> bool {
        const MARK: u64 = 0x7061_6765_696e_706c;
        let Some((window, cpu)) = self.paged(2 * GRAIN, false) else {
            return false;
        };
        let at = unsafe {
            mem::VirtualAlloc(
                std::ptr::null(),
                K64,
                mem::MEM_RESERVE | mem::MEM_COMMIT,
                mem::PAGE_READWRITE,
            )
        };
        let offset = GRAIN - K64 as u64;
        let shown = !at.is_null()
            && self.show_as((0, window), offset, K64, at as usize, READ_WRITE)
            && unsafe {
                ((cpu + offset as usize) as *mut u64).write_volatile(MARK);
                (at as *const u64).read_volatile() == MARK
            };
        if !at.is_null() {
            self.hide(at as usize, K64);
            unsafe { mem::VirtualFree(at, 0, mem::MEM_RELEASE) };
        }
        self.paged_gone(window);
        shown
    }

    fn paged(&self, bytes: u64, card: bool) -> Option<(usize, usize)> {
        use crate::vk::ffi::{VK_SUCCESS, VkUnifiedMemoryPagePENGVIN};
        let mut name = 0u64;
        let made = self.door.make_pages(GRAIN, bytes, card, &mut name);
        if made != VK_SUCCESS || name == 0 {
            tracing::warn!(mb = bytes >> 20, card, result = made, "unified memory: the driver gave no pool of pages");
            return None;
        }
        let count = bytes.div_ceil(GRAIN) as usize;
        let mut described = vec![VkUnifiedMemoryPagePENGVIN::default(); count];
        let got = self.door.pages(name, 0, &mut described);
        let store = self
            .door
            .pages_from(name)
            .filter(|_| got == VK_SUCCESS)
            .map(|from| pengvin_linux::mem::store(pool_pages(from, bytes, &described)));
        let cpu = match store {
            Some(Ok(store)) => pengvin_linux::mem::window(store).map(|cpu| (store, cpu)),
            _ => None,
        };
        let Some((store, cpu)) = cpu else {
            tracing::warn!(mb = bytes >> 20, card, result = got, store = ?store, "unified memory: a pool of pages the table could not map");
            let mut bound = 0u32;
            self.door.free_pages(name, &mut bound);
            return None;
        };
        stores().insert((0, name as usize), store);
        self.door.stored(name, store);
        Some((name as usize, cpu))
    }

    fn paged_gone(&self, window: usize) {
        if let Some(store) = stores().remove(&(0, window))
            && let Err(why) = pengvin_linux::mem::close(store)
        {
            tracing::error!(pool = format_args!("{window:#x}"), %why, "unified memory: a pool of pages is freed while the table still shows it; kept");
            stores().insert((0, window), store);
            return;
        }
        let mut bound = 0u32;
        let freed = self.door.free_pages(window as u64, &mut bound);
        if freed != crate::vk::ffi::VK_SUCCESS {
            tracing::error!(pool = format_args!("{window:#x}"), result = freed, page = bound, "unified memory: the driver did not free a pool of pages");
        }
    }

    fn pages_gone(&self, window: usize, pages: std::ops::Range<usize>) -> bool {
        let Some(store) = stores().get(&(0, window)).copied() else {
            return false;
        };
        for page in pages.clone() {
            if pengvin_linux::mem::page_gone(store, page).is_err() {
                self.pages_back(window, pages.start..page);
                return false;
            }
        }
        true
    }

    fn pages_back(&self, window: usize, pages: std::ops::Range<usize>) {
        let Some(store) = stores().get(&(0, window)).copied() else {
            return;
        };
        if pages.is_empty() {
            return;
        }
        let mut described = vec![crate::vk::ffi::VkUnifiedMemoryPagePENGVIN::default(); pages.len()];
        let got = self.door.pages(window as u64, pages.start as u32, &mut described);
        if got != crate::vk::ffi::VK_SUCCESS {
            tracing::error!(pool = format_args!("{window:#x}"), result = got, "unified memory: the driver did not say where a pool's pages map");
            return;
        }
        for (page, described) in pages.zip(described) {
            if described.present != 0
                && let Err(why) = pengvin_linux::mem::page_back(store, page, described.mapOffset)
            {
                tracing::error!(pool = format_args!("{window:#x}"), page, %why, "unified memory: a page made again is not mapped in its pool's window");
            }
        }
    }

    fn stored(&self, memory: u64, bytes: u64, card: bool) -> bool {
        let mut fd = -1;
        let got = self.door.memory_fd(memory, &mut fd);
        if got != crate::vk::ffi::VK_SUCCESS || fd < 0 {
            tracing::warn!(mb = bytes >> 20, result = got, "unified memory: the driver's memory has no descriptor to map it from");
            return false;
        }
        let store = pengvin_linux::mem::store(pengvin_linux::mem::Pages {
            kind: if card { pengvin_linux::mem::Kind::Card } else { pengvin_linux::mem::Kind::Ram },
            fd,
            ours: true,
            bytes: (bytes as usize).next_multiple_of(pengvin_linux::mem::PAGE),
            grain: (bytes as usize).next_power_of_two().max(pengvin_linux::mem::PAGE),
            offsets: vec![Some(0)],
            whole: false,
            window: false,
        });
        match store {
            Ok(store) => {
                stores().insert((memory, 0), store);
                true
            }
            Err(why) => {
                tracing::warn!(mb = bytes >> 20, %why, "unified memory: the driver's memory is not a store of the table");
                false
            }
        }
    }

    fn free_memory(&self, memory: u64) {
        if let Some(store) = stores().remove(&(memory, 0))
            && let Err(why) = pengvin_linux::mem::close(store)
        {
            tracing::error!(memory = format_args!("{memory:#x}"), %why, "unified memory: memory is freed while the table still shows it; kept");
            stores().insert((memory, 0), store);
            return;
        }
        unsafe { (self.free)(self.device, memory, std::ptr::null()) };
    }

    fn request(
        &self,
        memory: u64,
        offset: u64,
        size: u64,
        address: *mut c_void,
        alias_size: u64,
        protection: u32,
        unmap: bool,
    ) -> Result<*mut c_void, crate::vk::ffi::VkResult> {
        let done = request_with(|out| {
            let request = crate::vk::ffi::VkUmTagRADV {
                offset,
                size,
                pAddress: address,
                aliasSize: alias_size,
                protection,
                unmap: u32::from(unmap),
                ppData: out,
            };
            unsafe { self.door.request(memory, &request) }
        });
        done
    }

    fn free_pool(&self, pool: &Pool) {
        let on_card = if pool.paged {
            let grains = pool.pages.iter().enumerate().filter(|(_, page)| page.card);
            grains.map(|(i, _)| GRAIN.min(pool.bytes - i as u64 * GRAIN)).sum()
        } else if pool.vram {
            pool.bytes
        } else {
            0
        };
        LIVE_VRAM.fetch_sub(on_card, Ordering::Relaxed);
        if pool.paged {
            self.paged_gone(pool.window);
        } else {
            self.free_memory(pool.memory);
        }
    }

    fn card_room(&self, bytes: u64, spare: u64, origin: Origin) -> bool {
        let Some(kind) = self.vram else {
            return false;
        };
        let fits = crate::vk::VkContext::global().is_ok_and(|ctx| ctx.device_local_fits(kind, bytes.saturating_add(spare)));
        if !fits {
            static LEFT: [AtomicU64; ORIGINS.len()] = [const { AtomicU64::new(0) }; ORIGINS.len()];
            let k = ORIGINS.iter().position(|&o| o == origin).unwrap_or(0);
            let times = LEFT[k].fetch_add(1, Ordering::Relaxed) + 1;
            if times.is_power_of_two() {
                tracing::info!(
                    mb = bytes >> 20,
                    whose = ?origin,
                    pools_on_card_mb = LIVE_VRAM.load(Ordering::Relaxed) >> 20,
                    times,
                    "unified memory: a pool meant for the card starts in RAM, the card's memory budget is taken"
                );
            }
        }
        fits
    }

    fn card_memory(&self, bytes: u64, origin: Origin) -> Option<(u64, usize)> {
        let kind = self.vram?;
        if !self.card_room(bytes, 0, origin) {
            return None;
        }
        let got = self.memory_of(bytes, kind)?;
        LIVE_VRAM.fetch_add(bytes, Ordering::Relaxed);
        Some(got)
    }

    fn memory_of(&self, bytes: u64, memory_type: u32) -> Option<(u64, usize)> {
        let export = ExportInfo {
            kind: EXPORT_MEMORY_ALLOCATE_INFO,
            next: std::ptr::null(),
            handles: OPAQUE_FD,
        };
        let info = AllocateInfo {
            kind: MEMORY_ALLOCATE_INFO,
            next: (&raw const export).cast(),
            size: bytes,
            memory_type,
        };
        let mut memory = 0u64;
        let allocated =
            unsafe { (self.allocate)(self.device, &info, std::ptr::null(), &mut memory) };
        if allocated != 0 {
            tracing::warn!(
                mb = bytes >> 20,
                memory_type,
                result = allocated,
                "unified memory: the driver gave no memory"
            );
            return None;
        }
        let mut window = std::ptr::null_mut();
        let mapped = unsafe { (self.map)(self.device, memory, 0, u64::MAX, 0, &mut window) };
        if mapped != 0 || window.is_null() {
            tracing::warn!(
                mb = bytes >> 20,
                memory_type,
                result = mapped,
                "unified memory: the driver's memory not mapped"
            );
            unsafe { (self.free)(self.device, memory, std::ptr::null()) };
            return None;
        }
        if !self.stored(memory, bytes, Some(memory_type) == self.vram) {
            unsafe { (self.free)(self.device, memory, std::ptr::null()) };
            return None;
        }
        Some((memory, window as usize))
    }

    fn show(&self, memory: u64, offset: u64, len: usize, at: usize) -> bool {
        self.show_as((memory, 0), offset, len, at, READ_WRITE)
    }

    fn bind(&self, batch: &[binds::Bind], effect: binds::Effect) -> Result<(), (usize, i32)> {
        use crate::vk::ffi::*;
        if pengvin_probe::attached() {
            for b in batch {
                let (step, pool) = match b.source {
                    binds::Source::Nothing => (pengvin_probe::facts::PageStep::Hidden, 0),
                    binds::Source::Pages { shadow: binds::Shadow::Zero, name, .. } => (pengvin_probe::facts::PageStep::Zeroed, name.id()),
                    binds::Source::Pages { name, .. } => (pengvin_probe::facts::PageStep::Shown, name.id()),
                };
                pengvin_probe::emit!(Pages { step, address: b.at, pages: b.len.div_ceil(4096), bytes: b.len, pool });
            }
        }
        let entries: Vec<VkUnifiedMemoryBindPENGVIN> = batch
            .iter()
            .map(|b| {
                let (pool, offset, flags) = match b.source {
                    binds::Source::Nothing => (0, 0, 0),
                    binds::Source::Pages { name, offset, shadow } => {
                        let (pool, memory) = match name {
                            binds::Name::Pool(window) => (window, 0),
                            binds::Name::Memory(memory) => (memory, VK_UNIFIED_MEMORY_BIND_DEVICE_MEMORY_BIT_PENGVIN),
                        };
                        let zero = if shadow == binds::Shadow::Zero { VK_UNIFIED_MEMORY_BIND_NO_SHADOW_BIT_PENGVIN } else { 0 };
                        (pool, offset, memory | zero)
                    }
                };
                VkUnifiedMemoryBindPENGVIN { address: b.at, size: b.len, pool, offset, flags, _pad: 0 }
            })
            .collect();
        let effect = match effect {
            binds::Effect::Now => VK_UNIFIED_MEMORY_EFFECT_NOW_PENGVIN,
            binds::Effect::WithNextSubmit => VK_UNIFIED_MEMORY_EFFECT_NEXT_SUBMIT_PENGVIN,
        };
        self.door.bind(&entries, effect, &crate::d3d12x::sync::lanes_stopped)
    }

    fn hide_as(&self, at: usize, len: usize, _protection: u32) -> bool {
        pengvin_linux::mem::unmap(at, len).is_ok()
    }

    fn show_as(
        &self,
        (memory, paged): (u64, usize),
        offset: u64,
        len: usize,
        at: usize,
        protection: u32,
    ) -> bool {
        let key = (if paged != 0 { 0 } else { memory }, paged);
        let Some(store) = stores().get(&key).copied() else {
            return false;
        };
        let access = if protection & READ_WRITE != 0 {
            pengvin_linux::mem::Access::ReadWrite
        } else {
            pengvin_linux::mem::Access::None
        };
        // The table's shown bit waits for the caller, which publishes once the card's part is staged.
        pengvin_linux::mem::map_unpublished(at, len, store, offset, access).is_ok()
    }

    fn declare(&self, at: usize, len: usize, protection: u32) -> bool {
        self.request(self.anchor, 0, len as u64, at as *mut c_void, 0, protection, false).is_ok()
    }

    fn hide(&self, at: usize, len: usize) -> bool {
        self.hide_as(at, len, 0)
    }
}

pub(crate) struct Vulkan {
    pub device: usize,
    pub proc: GetDeviceProcAddr,
    pub families: [u32; 2],
    pub compute_queues: u32,
}

pub(crate) fn vulkan() -> Option<Vulkan> {
    get().map(|um| Vulkan {
        device: um.device,
        proc: um.device_proc,
        families: um.families,
        compute_queues: um.compute_queues,
    })
}

const NOT_A_TITLE_MAP: u32 = RAW_INFO | PLACE | GIVE | TAKE | PAGED | ALIAS_SPACE;

pub(crate) fn raw_info<T>(info: &mut T) -> bool {
    let Some(um) = get() else {
        return false;
    };
    um.request(um.anchor, 0, u64::MAX, (info as *mut T).cast(), size_of::<T>() as u64, RAW_INFO, false)
        .is_ok()
}

pub fn require() {
    let failed = match loaded() {
        Err(why) => Some(refusal(Err(why), Ok(()))),
        Ok(um) => crate::d3d12x::ready().err().map(|why| refusal(Ok(um.name.as_str()), Err(&why))),
    };
    if let Some(why) = failed {
        tracing::error!("{why}");
        std::process::exit(1);
    }
}

fn refusal(loaded: Result<&str, &str>, ready: Result<(), &str>) -> String {
    match (loaded, ready) {
        (Err(why), _) => format!(
            "{why}. The title's memory is not the card's: on a Radeon RX 6000 (RDNA2), RX 7000 (RDNA3) or RX 9000 (RDNA4) with resizable BAR on, the patched RADV (see 'Patched Mesa' in README.md) maps it; on any card, the host's own driver is given it where it has sparse buffers over the title's addresses. Without it the title does not start"
        ),
        (Ok(device), Err(why)) => format!(
            "{device}: {why}. The title's memory is the card's, but this port runs the console's own GPU code on the card and without the d3d12x backend nothing reaches it, so the title does not start"
        ),
        (Ok(device), Ok(())) => format!("{device}: the title's memory and the d3d12x backend are there"),
    }
}

pub fn pool(bytes: u64, combined: bool, paged: bool, origin: Origin) -> Option<(u32, usize)> {
    pool_leaving(bytes, combined, paged, 0, origin)
}

const fn pool_is_paged(asked: bool, provider: ProviderFacts) -> bool {
    asked || !provider.shows_device_memory
}

fn pool_leaving(bytes: u64, combined: bool, paged: bool, spare: u64, origin: Origin) -> Option<(u32, usize)> {
    let um = get()?;
    let paged = pool_is_paged(paged, um.provider);
    let (memory, window, cpu, vram, in_driver_heap) = if paged {
        let unpooled = &UNPOOLED[origin_index(origin)][usize::from(combined)];
        unpooled.fetch_add(bytes, Ordering::Relaxed);
        let Some((window, cpu, card)) = um.paged_memory(bytes, combined, spare, origin) else {
            unpooled.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        };
        // A pool of pages is outside the driver's `VK_EXT_memory_budget` heap usage.
        (0, window, cpu, card, false)
    } else {
        let (memory, window, vram) = um.memory(bytes, combined, origin)?;
        (memory, window, window, vram, true)
    };
    let mut state = um.state();
    if paged {
        UNPOOLED[origin_index(origin)][usize::from(combined)].fetch_sub(bytes, Ordering::Relaxed);
    }
    let id = state
        .pools
        .iter()
        .position(|p| p.is_none())
        .unwrap_or(state.pools.len());
    let pool = Some(Pool {
        origin,
        memory,
        window,
        cpu,
        paged,
        in_driver_heap,
        bytes,
        vram,
        views: 0,
        dead: false,
        places: Vec::new(),
        want_card: paged && combined,
        pages: if paged { pages_of(bytes, vram) } else { Vec::new() },
    });
    if id == state.pools.len() {
        state.pools.push(pool);
    } else {
        state.pools[id] = pool;
    }
    if state.views.tracked {
        state.views.physical.new_pool(id as u32);
    }
    STATS[if vram { 1 } else { 0 }].fetch_add(bytes, Ordering::Relaxed);
    drop(state);
    tracing::debug!(
        id,
        kb = bytes >> 10,
        vram,
        "unified memory: a pool of title memory in the card driver's own"
    );
    Some((id as u32, cpu))
}

/// Where a pool of physical pages lives is chosen once, before the title first maps it: the card for write-combined memory, RAM for the rest. Nothing moves after.
pub fn pool_to_card(id: u32) -> Option<usize> {
    let um = get()?;
    let state = um.state();
    let pool = state.pools.get(id as usize)?.as_ref()?;
    if pool.vram || pool.dead || pool.views != 0 {
        return None;
    }
    let (bytes, paged, origin) = (pool.bytes, pool.paged, pool.origin);
    drop(state);
    let (memory, window, cpu) = if paged {
        if !um.card_room(bytes, 0, origin) {
            if let Some(Some(pool)) = um.state().pools.get_mut(id as usize)
                && !pool.dead
            {
                pool.want_card = true;
            }
            tracing::info!(
                id,
                mb = bytes >> 20,
                "unified memory: a pool of physical pages starts in RAM for want of card room, the title maps it write-combined; residency may move its pages"
            );
            return None;
        }
        let unpooled = &UNPOOLED[origin_index(origin)][1];
        unpooled.fetch_add(bytes, Ordering::Relaxed);
        let Some((window, cpu)) = um.paged(bytes, true) else {
            unpooled.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        };
        (0, window, cpu)
    } else {
        let (memory, window) = um.card_memory(bytes, origin)?;
        LIVE_VRAM.fetch_sub(bytes, Ordering::Relaxed);
        (memory, window, window)
    };
    let mut state = um.state();
    let Some(pool) = state
        .pools
        .get_mut(id as usize)
        .and_then(Option::as_mut)
        .filter(|pool| !pool.vram && !pool.dead && pool.views == 0)
    else {
        drop(state);
        if paged {
            um.paged_gone(window);
            UNPOOLED[origin_index(origin)][1].fetch_sub(bytes, Ordering::Relaxed);
        } else {
            um.free_memory(memory);
        }
        return None;
    };
    let old = Pool {
        origin: pool.origin,
        memory: std::mem::replace(&mut pool.memory, memory),
        window: std::mem::replace(&mut pool.window, window),
        cpu: std::mem::replace(&mut pool.cpu, cpu),
        paged,
        in_driver_heap: pool.in_driver_heap,
        bytes,
        vram: false,
        views: 0,
        dead: true,
        places: Vec::new(),
        want_card: false,
        pages: pool.pages.clone(),
    };
    pool.vram = true;
    pool.want_card = paged;
    let tick = TICK.load(Ordering::Relaxed);
    for page in &mut pool.pages {
        page.card = true;
        page.asked = tick;
        page.how = Asked::BeforeMapped;
    }
    // The new pages are the pool's now, and the old ones no pool's until `free_pool` gives them back.
    let old_pages = paged.then(|| unpooled_pages(&old));
    if let Some((card, ram)) = old_pages {
        let unpooled = &UNPOOLED[origin_index(origin)];
        unpooled[1].fetch_sub(bytes, Ordering::Relaxed);
        unpooled[1].fetch_add(card, Ordering::Relaxed);
        unpooled[0].fetch_add(ram, Ordering::Relaxed);
    }
    drop(state);
    LIVE_VRAM.fetch_add(bytes, Ordering::Relaxed);
    STATS[0].fetch_sub(bytes, Ordering::Relaxed);
    STATS[1].fetch_add(bytes, Ordering::Relaxed);
    um.free_pool(&old);
    if let Some((card, ram)) = old_pages {
        let unpooled = &UNPOOLED[origin_index(origin)];
        unpooled[1].fetch_sub(card, Ordering::Relaxed);
        unpooled[0].fetch_sub(ram, Ordering::Relaxed);
    }
    tracing::info!(
        id,
        mb = bytes >> 20,
        "unified memory: a pool of physical pages starts on the card, the title maps it write-combined"
    );
    Some(cpu)
}

/// It changes only while the pool has no view (`pool_to_card`).
pub fn store_of(id: u32) -> Option<pengvin_linux::mem::Store> {
    let um = get()?;
    let key = {
        let state = um.state();
        let pool = state.pools.get(id as usize)?.as_ref()?;
        if pool.paged { (0, pool.window) } else { (pool.memory, 0) }
    };
    stores().get(&key).copied()
}

pub fn pool_gone(id: u32) {
    let Some(um) = get() else {
        return;
    };
    let mut state = um.state();
    let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
        return;
    };
    pool.dead = true;
    card(pool);
    // The card's entries left by a page-mapping copy's hide go with the pool, each giving back its count.
    let kept = take_card_kept_of(id);
    if let Some(Some(pool)) = state.pools.get_mut(id as usize) {
        pool.views -= kept.len() as u64;
    }
    let hidden: usize = kept.iter().map(|&(at, len)| {
        WAITING.stage(shows_nothing(at, len), binds::Order::Next, None);
        len
    }).sum();
    kept_hidden(KeptHidden::PoolGone, hidden);
    let gone = match &state.pools[id as usize] {
        Some(pool) if pool.views == 0 => state.pools[id as usize].take(),
        _ => None,
    };
    drop(state);
    if gone.is_none() && kept.is_empty() {
        return;
    }
    // Flush deferred GPU VA updates before destroying the backing BO so no pending unmap/remap leaves a stale GPU page table entry.
    // A pool the kept hides still wait for is freed when they bind.
    let failed = flush_pending_reveals();
    if let Some(pool) = gone {
        if failed == 0 {
            um.free_pool(&pool);
        } else {
            WAITING.keep(binds::Order::Next, Box::new(DeferredPoolFree(vec![pool])));
        }
    }
}

fn take_card_kept_of(id: u32) -> Vec<(usize, usize)> {
    let mut kept = card_kept_at();
    if kept.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    kept.retain(|&at, &mut (len, pool)| {
        let of = pool == id;
        if of {
            out.push((at, len));
        }
        !of
    });
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TitlePools {
    pub committed: u64,
    pub pages: u64,
    pub resources: u64,
}

impl TitlePools {
    pub fn total(&self) -> u64 {
        self.committed + self.pages + self.resources
    }
}

/// A pool let go of with views left counts until the last of them goes ([`pool_gone`]).
pub fn title_pool_bytes() -> TitlePools {
    let mut sum = TitlePools::default();
    let Some(um) = get() else {
        return sum;
    };
    for pool in um.state().pools.iter().flatten() {
        match pool.origin {
            Origin::TitleCommitted => sum.committed += pool.bytes,
            Origin::TitlePages => sum.pages += pool.bytes,
            Origin::TitleResources => sum.resources += pool.bytes,
            Origin::Images | Origin::Ours => {}
        }
    }
    sum
}

pub fn alias(id: u32, offset: u64, len: usize, at: usize) -> bool {
    map(id, offset, len, at, READ_WRITE, false)
}

fn map(id: u32, offset: u64, len: usize, at: usize, protection: u32, defer: bool) -> bool {
    let mapped = map_timed(id, offset, len, at, protection, true, true, defer);
    mapped
}

fn map_timed(id: u32, offset: u64, len: usize, at: usize, protection: u32, title: bool, counted: bool, defer: bool) -> bool {
    assert!(
        protection & READ_WRITE == 0 || !crate::gpu_only::touches(at, len),
        "CPU-readable alias would overlap the GPU-only twin at {at:#x}+{len:#x}"
    );
    let Some(um) = get() else {
        return false;
    };
    let mut state = um.state();
    let Some(Some(pool)) = state.pools.get(id as usize) else {
        drop(state);
        return false;
    };
    if offset.checked_add(len as u64).is_none_or(|end| end > pool.bytes) {
        drop(state);
        return false;
    }
    let from = (pool.memory, if pool.paged { pool.window } else { 0 });
    let (_, mut dead_pools) = forget(&mut state, at, len);
    // Before the show is staged, so a texture's hide of a kept range stages before it (`hide_card_kept`).
    dead_pools.extend(unkeep_card(&mut state, at, len).1);
    state.touched(at, len);
    // Under the state lock: see `cpu_only`.
    let cpu_only = crate::cpu_only::REGISTRY.holds(at, len);
    let shown = (protection == 0 && !counted) || {
        let _showing =
            pengvin_probe::span!("unified memory: the driver shows pages at title addresses");
        um.show_as(from, offset, len, at, protection)
    };
    if !shown {
        drop(state);
        for pool in &dead_pools {
            um.free_pool(pool);
        }
        return false;
    }
    // The card's part is staged under the state lock before the table's shown bit says the title shows it, so a reach that sees the bit sees the entry too.
    let step = crate::cpu_only::card_step(cpu_only, defer, true);
    let entry = shows(from, offset, at, len, binds::Shadow::Follows);
    let now = match step {
        crate::cpu_only::CardStep::Queue => {
            let kept = (!dead_pools.is_empty()).then(|| {
                Box::new(DeferredPoolFree(std::mem::take(&mut dead_pools))) as Box<dyn std::any::Any + Send>
            });
            WAITING.stage(entry, binds::Order::Next, kept);
            None
        }
        crate::cpu_only::CardStep::Keep => None,
        crate::cpu_only::CardStep::Reveal | crate::cpu_only::CardStep::Free => Some(stage_now([entry])),
    };
    let first = state.views.is_empty();
    state.views.insert(at, (len, id, offset));
    if first {
        let spans: Vec<(usize, usize)> = state.spans.iter().map(|(&at, &len)| (at, len)).collect();
        for (at, len) in spans {
            recover(&state, at, len);
        }
    }
    let _ = pengvin_linux::mem::publish(at, len);
    crate::host_rt::pages_shown(at as u64, len as u64, id, offset);
    if let Some(Some(pool)) = state.pools.get_mut(id as usize) {
        pool.views += 1;
        if pool.vram && !pool.paged {
            pool.places.push((at, len));
            card(pool);
        }
        if pool.paged && len != 0 {
            let tick = TICK.load(Ordering::Relaxed);
            let first = (offset / GRAIN) as usize;
            let last = ((offset + len as u64 - 1) / GRAIN) as usize;
            let title_page_view = pool.origin == Origin::TitlePages && counted && protection & NOT_A_TITLE_MAP == 0;
            for page in pool.pages.iter_mut().take(last + 1).skip(first) {
                page.last = tick;
                page.had_title_view |= title_page_view;
            }
        }
    }
    STATS[2].fetch_add(1, Ordering::Relaxed);
    drop(state);
    // `show_as` has the CPU mapping in the kernel once it returns, deferred or not, so a write watch over it reads it as written until its next reset.
    pengvin_linux::mem::dirty::remapped(at, len);
    if step == crate::cpu_only::CardStep::Keep {
        crate::cpu_only::left_out(true, len);
        if !dead_pools.is_empty() {
            keep_until_shown(DeferredPoolFree(dead_pools));
        }
    } else if let Some(order) = now {
        let bound = bind_staged(order, dead_pools, bind_stats::Site::Map);
        if !bound {
            return false;
        }
    }
    if title {
        notify_title_mapped(at, len);
    }
    true
}

fn notify_title_mapped(at: usize, len: usize) {
    notify_mapped(at as u64, len as u64);
}

pub fn notify_mapped(at: u64, len: u64) {
    crate::d3d12x::textures::notify_mapped(at, len);
}

/// Tells our images the title's CPU rewrote `[at, at + len)`, through every address that shows the same pool bytes:
/// the title may write through one view and have the card read through another.
pub fn rewritten_all_views(at: u64, len: u64) {
    if len == 0 {
        return;
    }
    let ranges = match get() {
        Some(um) => all_views(&um.state().views, at as usize, len as usize),
        None => Vec::new(),
    };
    // Without unified memory's lock: the textures' store is never taken under it.
    if ranges.is_empty() {
        notify_mapped(at, len);
    }
    for (at, len) in ranges {
        notify_mapped(at as u64, len as u64);
    }
}

fn all_views(views: &Views, at: usize, len: usize) -> Vec<(usize, usize)> {
    let end = at.saturating_add(len);
    let mut out = Vec::new();
    let mut cur = at;
    while cur < end {
        let covering = views.range(..=cur).next_back().filter(|(base, view)| *base + view.0 > cur);
        let Some((&base, &(bytes, id, offset))) = covering else {
            let next = views.range(cur + 1..end).next().map_or(end, |(&base, _)| base);
            out.push((cur, next - cur));
            cur = next;
            continue;
        };
        let piece_end = end.min(base + bytes);
        let from = offset + (cur - base) as u64;
        let to = from + (piece_end - cur) as u64;
        for (b, n, o) in views.over(id, from, to) {
            let (lo, hi) = (from.max(o), to.min(o + n as u64));
            out.push((b + (lo - o) as usize, (hi - lo) as usize));
        }
        cur = piece_end;
    }
    out
}

struct DeferredPoolFree(Vec<Pool>);

impl Drop for DeferredPoolFree {
    fn drop(&mut self) {
        if let Some(um) = get() {
            for pool in &self.0 {
                um.free_pool(pool);
            }
        }
    }
}

fn forget(state: &mut State, at: usize, len: usize) -> (bool, Vec<Pool>) {
    forget_pieces(state, at, len, None)
}

/// `removed`, when asked for, gets each removed part of a view: its address, length and pool.
fn forget_pieces(state: &mut State, at: usize, len: usize, mut removed: Option<&mut Vec<(usize, usize, u32)>>) -> (bool, Vec<Pool>) {
    let end = at + len;
    let first = state
        .views
        .range(..=at)
        .next_back()
        .filter(|(base, view)| *base + view.0 > at)
        .map(|(base, _)| *base);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(state.views.range(at + 1..end).map(|(base, _)| *base))
        .collect();
    let had_view = !hit.is_empty();
    if !state.kept.is_empty() {
        break_kept(&mut state.kept, at, len);
    }
    let mut dead_pools = Vec::new();
    for base in hit {
        let Some((bytes, id, offset)) = state.views.remove(&base) else {
            continue;
        };
        let mut pieces = 0;
        let mut left: [Option<(usize, usize)>; 2] = [None; 2];
        if base < at {
            state.views.insert(base, (at - base, id, offset));
            left[0] = Some((base, at - base));
            pieces += 1;
        }
        if base + bytes > end {
            state.views.insert(end, (base + bytes - end, id, offset + (end - base) as u64));
            left[1] = Some((end, base + bytes - end));
            pieces += 1;
        }
        let (from, to) = (base.max(at), (base + bytes).min(end));
        if let Some(removed) = removed.as_deref_mut() {
            removed.push((from, to - from, id));
        }
        let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
            continue;
        };
        if pool.vram {
            mark(&CARD, from, to - from, false);
            if !pool.paged {
                pool.places.retain(|&(place, _)| place != base);
                pool.places.extend(left.into_iter().flatten());
                card(pool);
            }
        }
        pool.views = pool.views + pieces - 1;
        if pool.dead && pool.views == 0 {
            if let Some(pool) = state.pools[id as usize].take() {
                dead_pools.push(pool);
            }
        }
    }
    (had_view, dead_pools)
}

pub fn unalias(at: usize, len: usize) {
    if len != 0 {
        crate::host_rt::release_range(at as u64, len as u64, crate::host_rt::Freed::Alias);
    }
    unmap(at, len, false, true);
}

fn unalias_ours(at: usize, len: usize) -> bool {
    unmap(at, len, false, true)
}

fn unmap(at: usize, len: usize, defer: bool, title: bool) -> bool {
    let Some(um) = get() else {
        return false;
    };
    let mut state = um.state();
    state.touched(at, len);
    let mut done = {
        um.hide_as(at, len, 0)
    };
    let keeps = CARD_KEEPS.with(std::cell::Cell::get);
    let mut pieces = Vec::new();
    let (had_view, mut dead_pools) = forget_pieces(&mut state, at, len, keeps.then_some(&mut pieces));
    // Under the state lock: see `cpu_only`.
    let cpu_only = crate::cpu_only::REGISTRY.holds(at, len);
    let step = crate::cpu_only::card_step(cpu_only, defer, done && had_view);
    // The card's page-table writes, not their count, are what a page-mapping copy costs at its queue point
    // (#1010 P118), and a burst after an aim press hides about as many pages as it shows (#1985). The title
    // reads no page it hid (the console faults there). Each part left on the card pins its pool, so the card
    // reads memory that is still ours until the address is shown again or the pool goes (`card_kept`).
    // Texture pages are hidden as before: a retile of a hidden page reads zero.
    let step = if keeps
        && dead_pools.is_empty()
        && matches!(step, crate::cpu_only::CardStep::Queue | crate::cpu_only::CardStep::Reveal)
        && pieces.iter().all(|&(_, _, id)| matches!(state.pools.get(id as usize), Some(Some(pool)) if !pool.dead))
    {
        card_kept(&mut state, &pieces);
        crate::cpu_only::CardStep::Free
    } else {
        step
    };
    let now = match step {
        crate::cpu_only::CardStep::Reveal => Some(stage_now([shows_nothing(at, len)])),
        crate::cpu_only::CardStep::Queue => {
            let kept = (!dead_pools.is_empty()).then(|| {
                Box::new(DeferredPoolFree(std::mem::take(&mut dead_pools))) as Box<dyn std::any::Any + Send>
            });
            WAITING.stage(shows_nothing(at, len), binds::Order::Next, kept);
            None
        }
        crate::cpu_only::CardStep::Free | crate::cpu_only::CardStep::Keep => None,
    };
    STATS[3].fetch_add(1, Ordering::Relaxed);
    drop(state);
    match step {
        crate::cpu_only::CardStep::Reveal => {
            done = now.is_some_and(|order| bind_staged(order, dead_pools, bind_stats::Site::Unmap));
        }
        crate::cpu_only::CardStep::Free => {
            for pool in &dead_pools {
                um.free_pool(pool);
            }
        }
        crate::cpu_only::CardStep::Queue => {}
        crate::cpu_only::CardStep::Keep => {
            if cpu_only {
                crate::cpu_only::left_out(false, len);
            }
            if !dead_pools.is_empty() {
                keep_until_shown(DeferredPoolFree(dead_pools));
            }
        }
    }
    if title {
        crate::d3d12x::textures::notify_unmapped(at as u64, len as u64);
    }
    done
}

pub(crate) fn image_pool(bytes: u64) -> Option<(u32, usize)> {
    pool_leaving(bytes, true, true, card_reserve(), Origin::Images)
}

/// Private alias of one page of the CPU mapping at capture setup; its extra view keeps the pool alive if the title remaps its address.
pub(crate) struct CapturePage {
    base: usize,
    pool: u32,
    pub address: u64,
}

static CAPTURE_ALIAS_FAILED: AtomicBool = AtomicBool::new(false);

pub(crate) fn capture_page(at: u64, bytes: u64) -> Option<CapturePage> {
    if CAPTURE_ALIAS_FAILED.load(Ordering::Acquire) { return None; }
    let um = get()?;
    let at = usize::try_from(at).ok()?;
    let page = at & !(K64 - 1);
    let within = at - page;
    if bytes == 0 || bytes > (K64 - within) as u64 { return None; }
    let mut state = um.state();
    let (&start, &(len, id, offset)) = state.views.range(..=page).next_back()?;
    if page.checked_add(K64)? > start.checked_add(len)? { return None; }
    let offset = offset.checked_add((page - start) as u64)?;
    let pool = state.pools.get_mut(id as usize)?.as_mut()?;
    let base = reserve(K64)?;
    let from = (pool.memory, if pool.paged { pool.window } else { 0 });
    pool.views += 1;
    let card = um
        .show_as(from, offset, K64, base, READ_WRITE)
        .then(|| stage_now([shows(from, offset, base, K64, binds::Shadow::Follows)]));
    drop(state);
    if !card.is_some_and(|order| bind_staged(order, Vec::new(), bind_stats::Site::Capture)) {
        CAPTURE_ALIAS_FAILED.store(true, Ordering::Release);
        tracing::warn!("capture: private alias setup failed; its reservation and backing are retained");
        return None;
    }
    Some(CapturePage { base, pool: id, address: (base + within) as u64 })
}

impl Drop for CapturePage {
    fn drop(&mut self) {
        let um = get().expect("capture page owns a unified-memory mapping");
        let state = um.state();
        let card = um.hide(self.base, K64).then(|| stage_now([shows_nothing(self.base, K64)]));
        drop(state);
        if !card.is_some_and(|order| bind_staged(order, Vec::new(), bind_stats::Site::Capture)) {
            CAPTURE_ALIAS_FAILED.store(true, Ordering::Release);
            tracing::warn!("capture: private alias could not be removed; its reservation and backing are retained");
            return;
        }
        let mut state = um.state();
        unreserve(self.base);
        let slot = &mut state.pools[self.pool as usize];
        let pool = slot.as_mut().expect("capture page holds its pool");
        pool.views -= 1;
        if pool.dead && pool.views == 0 {
            let pool = slot.take().unwrap();
            drop(state);
            um.free_pool(&pool);
        }
    }
}

pub(crate) fn reserve(bytes: usize) -> Option<usize> {
    use mem::GetCurrentProcess;
    const REACH: usize = 0xE000_0000;
    get()?;
    let mut requirements = mem::MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: REACH as *mut c_void,
        HighestEndingAddress: (SPACE.1 - 1) as *mut c_void,
        Alignment: CELL,
    };
    let mut parameter = mem::MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = mem::MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    let at = unsafe {
        mem::VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null_mut(),
            bytes.next_multiple_of(CELL),
            mem::MEM_RESERVE,
            mem::PAGE_NOACCESS,
            &mut parameter,
            1,
        )
    } as usize;
    (at != 0).then_some(at)
}

pub(crate) fn unreserve(at: usize) {
    unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ImagePageMap {
    pub id: u32,
    pub offset: u64,
    pub len: usize,
    pub at: usize,
    pub cpu: bool,
}

fn show_image_pages_batch_with(
    state_lock: &Mutex<State>,
    waiting: &binds::Pending,
    entries: &[ImagePageMap],
    mut show_as: impl FnMut((u64, usize), u64, usize, usize, u32) -> bool,
    mut hide_as: impl FnMut(usize, usize, u32) -> bool,
    bind: impl FnOnce(binds::Order) -> bool,
    mut free_pool: impl FnMut(&Pool),
) -> Result<(), Vec<usize>> {
    if entries.is_empty() {
        return Ok(());
    }
    struct Prepared {
        from: (u64, usize),
        prot: u32,
    }
    let mut prepared = Vec::with_capacity(entries.len());
    {
        let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
        for e in entries {
            let Some(Some(pool)) = state.pools.get(e.id as usize) else {
                drop(state);
                return Err(Vec::new());
            };
            if e.offset.checked_add(e.len as u64).is_none_or(|end| end > pool.bytes) {
                drop(state);
                return Err(Vec::new());
            }
            let prot = if e.cpu { READ_WRITE } else { 0 };
            let from = (pool.memory, if pool.paged { pool.window } else { 0 });
            prepared.push(Prepared { from, prot });
        }
        // Pin all target pools under one lock so concurrent `free_pool` cannot destroy them while `show_as` and the one `bind` run.
        for e in entries {
            if let Some(Some(pool)) = state.pools.get_mut(e.id as usize) {
                pool.views += 1;
            }
        }
    }

    let mut failed_at = None;
    {
        let _showing = pengvin_probe::span!("unified memory: the driver shows image pages");
        for (i, (e, prep)) in entries.iter().zip(&prepared).enumerate() {
            let shown = show_as(prep.from, e.offset, e.len, e.at, prep.prot);
            if !shown {
                failed_at = Some(i);
                break;
            }
        }
    }

    if let Some(k) = failed_at {
        let mut stuck = vec![false; entries.len()];
        let mut keep = Vec::new();
        for i in 0..k {
            let e = entries[i];
            let rolled_back = hide_as(e.at, e.len, 0);
            if !rolled_back {
                stuck[i] = true;
                keep.push(i);
            }
        }
        keep.push(k);

        let mut dead_pools = Vec::new();
        {
            let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
            for (i, e) in entries.iter().enumerate() {
                // Keep `pool.views` pinned for any entry whose rollback `hide_as` failed: `free_pool` must not destroy a BO RADV's alias table still references.
                if stuck[i] {
                    continue;
                }
                if let Some(Some(pool)) = state.pools.get_mut(e.id as usize) {
                    pool.views -= 1;
                    if pool.dead
                        && pool.views == 0
                        && let Some(dead) = state.pools[e.id as usize].take()
                    {
                        dead_pools.push(dead);
                    }
                }
            }
        }
        for pool in &dead_pools {
            free_pool(pool);
        }
        return Err(keep);
    }

    let mut dead_pools = Vec::new();
    let order = {
        let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
        let tick = TICK.load(Ordering::Relaxed);
        for e in entries {
            dead_pools.extend(unkeep_card(&mut state, e.at, e.len).1);
        }
        // Staged under the state lock before the shown bit is set; images are read through their image, so their pages' shadow reads zero.
        let runs = entries.iter().zip(&prepared);
        let order =
            stage_now_in(waiting, runs.map(|(e, prep)| shows(prep.from, e.offset, e.at, e.len, binds::Shadow::Zero)));
        for e in entries {
            let (_, gone) = forget(&mut state, e.at, e.len);
            dead_pools.extend(gone);
            state.touched(e.at, e.len);
            let first = state.views.is_empty();
            state.views.insert(e.at, (e.len, e.id, e.offset));
            if first {
                let spans: Vec<(usize, usize)> = state.spans.iter().map(|(&at, &len)| (at, len)).collect();
                for (at, len) in spans {
                    recover(&state, at, len);
                }
            }
            let _ = pengvin_linux::mem::publish(e.at, e.len);
            crate::host_rt::pages_shown(e.at as u64, e.len as u64, e.id, e.offset);
            if let Some(Some(pool)) = state.pools.get_mut(e.id as usize) {
                if pool.vram && !pool.paged {
                    pool.places.push((e.at, e.len));
                    card(pool);
                }
                if pool.paged && e.len != 0 {
                    let first = (e.offset / GRAIN) as usize;
                    let last = ((e.offset + e.len as u64 - 1) / GRAIN) as usize;
                    for page in pool.pages.iter_mut().take(last + 1).skip(first) {
                        page.last = tick;
                    }
                }
            }
        }
        STATS[2].fetch_add(entries.len() as u64, Ordering::Relaxed);
        order
    };
    let bound = {
        let _showing = pengvin_probe::span!("unified memory: the driver shows image pages");
        bind(order)
    };
    if bound {
        for pool in &dead_pools {
            free_pool(pool);
        }
    } else if !dead_pools.is_empty() {
        waiting.keep(binds::Order::Next, Box::new(DeferredPoolFree(dead_pools)));
    }
    Ok(())
}

pub(crate) fn show_image_pages_batch(entries: &[ImagePageMap]) -> Result<(), Vec<usize>> {
    if entries.is_empty() {
        return Ok(());
    }
    let Some(um) = get() else {
        return Err(Vec::new());
    };
    show_image_pages_batch_with(
        &um.state,
        &WAITING,
        entries,
        |from, offset, len, at, prot| um.show_as(from, offset, len, at, prot),
        |at, len, prot| um.hide_as(at, len, prot),
        |order| bind_staged(order, Vec::new(), bind_stats::Site::ImageShow),
        |pool| um.free_pool(pool),
    )
}

pub(crate) fn show_image_pages(id: u32, offset: u64, len: usize, at: usize, cpu: bool) -> bool {
    show_image_pages_batch(&[ImagePageMap { id, offset, len, at, cpu }]).is_ok()
}

fn has_view(state: &State, at: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let Some(end) = at.checked_add(len) else {
        return false;
    };
    state
        .views
        .range(..=at)
        .next_back()
        .is_some_and(|(base, view)| *base + view.0 > at)
        || state.views.range(at + 1..end).next().is_some()
}

fn hide_image_pages_with(
    state_lock: &Mutex<State>,
    waiting: &binds::Pending,
    at: usize,
    len: usize,
    hide_as: impl FnOnce(usize, usize) -> bool,
    bind: impl FnOnce(binds::Order) -> bool,
    mut free_pool: impl FnMut(&Pool),
) -> bool {
    let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
    if !has_view(&state, at, len) {
        state.touched(at, len);
        STATS[3].fetch_add(1, Ordering::Relaxed);
        return true;
    }
    drop(state);

    let done = {
        hide_as(at, len)
    };
    if !done {
        return false;
    }

    let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
    state.touched(at, len);
    let (_, dead_pools) = forget(&mut state, at, len);
    STATS[3].fetch_add(1, Ordering::Relaxed);
    let order = stage_now_in(waiting, [shows_nothing(at, len)]);
    drop(state);

    if bind(order) {
        for pool in &dead_pools {
            free_pool(pool);
        }
    } else if !dead_pools.is_empty() {
        waiting.keep(binds::Order::Next, Box::new(DeferredPoolFree(dead_pools)));
    }
    true
}

pub(crate) fn hide_image_pages(at: usize, len: usize) -> bool {
    let Some(um) = get() else {
        return false;
    };
    hide_image_pages_with(
        &um.state,
        &WAITING,
        at,
        len,
        |at, len| um.hide_as(at, len, 0),
        |order| bind_staged(order, Vec::new(), bind_stats::Site::ImageHide),
        |pool| um.free_pool(pool),
    )
}

/// Redirects the card's view of `[at, at + len)` to `memory` from `offset` in place (`AMDGPU_VA_OP_REPLACE`); the title's CPU mapping is unchanged.
/// `at`, `offset` and `len` are whole 64 KiB pages and every byte of the range must be shown to the title; a range already redirected in part is refused.
pub(crate) fn map_gpu_only_keep_cpu(memory: u64, offset: u64, len: usize, at: usize) -> bool {
    let Some(um) = get() else {
        return false;
    };
    map_gpu_only_keep_cpu_with(
        &um.state,
        memory,
        offset,
        len,
        at,
        || {
            let order = stage_now([shows((memory, 0), offset, at, len, binds::Shadow::Follows)]);
            if flush_waiting(None, |o| o == order, bind_stats::Why::List(bind_stats::Site::KeepCpu)) == 0 {
                return true;
            }
            let state = um.state();
            WAITING.requeue(order, binds::Order::Next);
            for entry in title_entries(&state, at, len) {
                WAITING.stage(entry, binds::Order::Next, None);
            }
            false
        },
        |pool| um.free_pool(pool),
    )
}

/// Undoes [`map_gpu_only_keep_cpu`] for the range redirected at `at` (`len` as given). False when no redirect starts there or the driver refused.
pub(crate) fn restore_gpu_identity(at: usize, len: usize) -> bool {
    let Some(um) = get() else {
        return false;
    };
    let give_back = || {
        let entries = title_entries(&um.state(), at, len);
        bind_staged(stage_now(entries), Vec::new(), bind_stats::Site::KeepCpu)
    };
    restore_gpu_identity_with(&um.state, at, len, give_back, |pool| um.free_pool(pool))
}

pub(crate) fn gpu_only_keep_cpu_intact(at: usize) -> Option<bool> {
    let um = get()?;
    um.state().kept.get(&at).map(|kept| !kept.broken)
}

/// Device-local, exportable, mapped memory from the host-visible card type (resizable BAR): `(VkDeviceMemory, CPU address)`.
/// None without room or where the driver shows no memory of ours at title addresses.
pub(crate) fn card_memory_for_keep_cpu(bytes: usize) -> Option<(u64, usize)> {
    let um = get()?;
    keep_cpu_memory(um.provider, || um.card_memory(bytes as u64, Origin::Ours))
}

fn keep_cpu_memory(provider: ProviderFacts, make: impl FnOnce() -> Option<(u64, usize)>) -> Option<(u64, usize)> {
    if provider.shows_device_memory { make() } else { None }
}

/// A `VkBuffer` over the first `bytes` of `memory`, exported as opaque fd and bound at offset 0; destroy it before the memory is freed.
pub(crate) fn keep_cpu_buffer(memory: u64, bytes: u64, usage: u32) -> Option<u64> {
    use crate::vk::ffi::*;
    let um = get()?;
    let kind = um.vram?;
    let ctx = crate::vk::VkContext::global().ok()?;
    let external = ExportInfo { kind: EXTERNAL_MEMORY_BUFFER_CREATE_INFO, next: std::ptr::null(), handles: OPAQUE_FD };
    let info = crate::vk::context::buffer_create_info(bytes, usage, &[], (&raw const external).cast());
    let mut buffer = VK_NULL_HANDLE;
    if unsafe { (ctx.dev.create_buffer)(ctx.device, &info, std::ptr::null(), &mut buffer) } != VK_SUCCESS {
        return None;
    }
    let mut reqs = VkMemoryRequirements::default();
    unsafe { (ctx.dev.get_buffer_memory_requirements)(ctx.device, buffer, &mut reqs) };
    let fits = reqs.memoryTypeBits & (1 << kind) != 0 && reqs.size <= bytes;
    if !fits || unsafe { (ctx.dev.bind_buffer_memory)(ctx.device, buffer, memory, 0) } != VK_SUCCESS {
        tracing::warn!(fits, bits = reqs.memoryTypeBits, kind, size = reqs.size, "unified memory: no buffer over the kept card memory");
        unsafe { (ctx.dev.destroy_buffer)(ctx.device, buffer, std::ptr::null()) };
        return None;
    }
    Some(buffer)
}

pub(crate) fn free_card_memory_for_keep_cpu(memory: u64, bytes: usize) {
    let Some(um) = get() else {
        return;
    };
    LIVE_VRAM.fetch_sub(bytes as u64, Ordering::Relaxed);
    um.free_memory(memory);
}

fn keep_cpu_plan(state: &State, memory: u64, offset: u64, len: usize, at: usize) -> Result<Vec<u32>, KeepCpuRefusal> {
    if len == 0 || (at | len) & (K64 - 1) != 0 || offset & (K64 as u64 - 1) != 0 {
        return Err(KeepCpuRefusal::Misaligned);
    }
    if !inside(at, len) {
        return Err(KeepCpuRefusal::Outside);
    }
    if memory == 0 || offset.checked_add(len as u64).is_none() {
        return Err(KeepCpuRefusal::NoMemory);
    }
    let end = at + len;
    if state.kept.range(..end).next_back().is_some_and(|(&base, kept)| base + kept.len > at) {
        return Err(KeepCpuRefusal::Overlap);
    }
    let first = state.views.range(..=at).next_back().filter(|(base, view)| **base + view.0 > at);
    let mut cur = at;
    let mut pools = Vec::new();
    for (&base, &(bytes, id, _)) in first.into_iter().chain(state.views.range(at + 1..end)) {
        if base > cur {
            return Err(KeepCpuRefusal::NotShown);
        }
        cur = cur.max(base + bytes);
        if !pools.contains(&id) {
            pools.push(id);
        }
    }
    if cur < end || pools.iter().any(|&id| !matches!(state.pools.get(id as usize), Some(Some(_)))) {
        return Err(KeepCpuRefusal::NotShown);
    }
    Ok(pools)
}

fn pin_pools(state: &mut State, pools: &[u32]) {
    for &id in pools {
        if let Some(Some(pool)) = state.pools.get_mut(id as usize) {
            pool.views += 1;
        }
    }
}

fn unpin_pools(state: &mut State, pools: &[u32]) -> Vec<Pool> {
    let mut dead = Vec::new();
    for &id in pools {
        let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
            continue;
        };
        pool.views = pool.views.saturating_sub(1);
        if pool.dead
            && pool.views == 0
            && let Some(pool) = state.pools[id as usize].take()
        {
            dead.push(pool);
        }
    }
    dead
}

fn break_kept(kept: &mut BTreeMap<usize, KeptCpu>, at: usize, len: usize) {
    let end = at.saturating_add(len);
    for (&base, redirect) in kept.range_mut(..end) {
        if base + redirect.len <= at || redirect.broken {
            continue;
        }
        redirect.broken = true;
        tracing::warn!(
            at = format_args!("{base:#x}"),
            len = redirect.len,
            memory = format_args!("{:#x}", redirect.memory),
            offset = redirect.offset,
            by = format_args!("{at:#x}+{len:#x}"),
            shown = redirect.shown,
            "unified memory: a title map or unmap came over a range the card sees in memory of ours; the driver ended that redirect there"
        );
    }
}

fn map_gpu_only_keep_cpu_with(
    state_lock: &Mutex<State>,
    memory: u64,
    offset: u64,
    len: usize,
    at: usize,
    show: impl FnOnce() -> bool,
    mut free_pool: impl FnMut(&Pool),
) -> bool {
    let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
    let pools = match keep_cpu_plan(&state, memory, offset, len, at) {
        Ok(pools) => pools,
        Err(why) => {
            drop(state);
            tracing::warn!(?why, at = format_args!("{at:#x}"), len, offset, "unified memory: no card-only redirect with the CPU's pages kept");
            return false;
        }
    };
    // Pinned and recorded before the lock is let go, so a title unmap cannot free the pools and a second redirect is refused.
    pin_pools(&mut state, &pools);
    state.kept.insert(at, KeptCpu { len, memory, offset, pools, shown: false, broken: false });
    drop(state);

    let shown = show();

    let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
    if !shown {
        let dead = match state.kept.remove(&at) {
            Some(kept) => unpin_pools(&mut state, &kept.pools),
            None => Vec::new(),
        };
        drop(state);
        for pool in &dead {
            free_pool(pool);
        }
        tracing::warn!(at = format_args!("{at:#x}"), len, offset, "unified memory: the driver refused a card-only redirect with the CPU's pages kept");
        return false;
    }
    if let Some(kept) = state.kept.get_mut(&at) {
        kept.shown = true;
    }
    state.touched(at, len);
    true
}

fn restore_gpu_identity_with(
    state_lock: &Mutex<State>,
    at: usize,
    len: usize,
    give_back: impl FnOnce() -> bool,
    mut free_pool: impl FnMut(&Pool),
) -> bool {
    let state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
    if !state.kept.get(&at).is_some_and(|kept| kept.len == len && kept.shown) {
        return false;
    }
    drop(state);

    if !give_back() {
        tracing::warn!(at = format_args!("{at:#x}"), len, "unified memory: the driver did not give the card the title's pages back");
        return false;
    }

    let mut state = state_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Some(kept) = state.kept.remove(&at) else {
        return true;
    };
    let dead = unpin_pools(&mut state, &kept.pools);
    state.touched(at, len);
    drop(state);
    for pool in &dead {
        free_pool(pool);
    }
    true
}

pub(crate) fn gives_image_pages() -> bool {
    get().is_some_and(|um| um.gives)
}

fn whole_grains(pool: &Pool, offset: u64, len: u64) -> bool {
    let end = offset.checked_add(len);
    len != 0 && offset % GRAIN == 0 && end.is_some_and(|end| end <= pool.bytes && (end % GRAIN == 0 || end == pool.bytes))
}

/// Gives the whole 2 MiB pages `[offset, offset + len)` of a pool back to the system: what they held is gone.
/// The driver refuses the range whole when any address still shows part of it.
pub(crate) fn give_image_pages(id: u32, offset: u64, len: u64) -> bool {
    let Some(um) = get() else {
        return false;
    };
    // The state's lock is not held over the driver's call (closing buffers takes milliseconds); the caller owns the range meanwhile and the driver refuses a give while an address shows part of it.
    let (window, want_card) = {
        let state = um.state();
        let Some(Some(pool)) = state.pools.get(id as usize) else {
            return false;
        };
        if !pool.paged || pool.dead || !whole_grains(pool, offset, len) {
            return false;
        }
        (pool.window as *mut c_void, pool.want_card)
    };
    let grains = (offset / GRAIN) as usize..(offset + len).div_ceil(GRAIN) as usize;
    if !um.pages_gone(window as usize, grains.clone()) {
        return false;
    }
    if um.request(um.anchor, offset, len, window, 0, GIVE, false).is_err() {
        // Refused before anything closed, or stopped part way: the second leaves pages without a buffer that we count as held, so they are made again.
        if um.request(um.anchor, offset, len, window, 0, TAKE | if want_card { ON_CARD } else { 0 }, false).is_err() {
            tracing::warn!(id, offset, len, "unified memory: pages of a pool neither given back nor made again");
        }
        um.pages_back(window as usize, grains);
        return false;
    }
    let mut state = um.state();
    let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
        return true;
    };
    let mut from_card = 0;
    let pages = (offset / GRAIN) as usize..(offset + len).div_ceil(GRAIN) as usize;
    for (i, page) in pool.pages.iter_mut().enumerate().take(pages.end).skip(pages.start) {
        if page.card && !page.gone {
            from_card += GRAIN.min(pool.bytes - i as u64 * GRAIN);
        }
        page.card = false;
        page.gone = true;
    }
    drop(state);
    LIVE_VRAM.fetch_sub(from_card.min(LIVE_VRAM.load(Ordering::Relaxed)), Ordering::Relaxed);
    true
}

thread_local! {
    /// Where this thread's last [`take_image_pages`] spent its time, in µs.
    static TAKE_PARTS: std::cell::Cell<[u64; 3]> = const { std::cell::Cell::new([0; 3]) };
}

pub(crate) fn last_take_parts() -> [u64; 3] {
    TAKE_PARTS.get()
}

struct TakeParts {
    began: std::time::Instant,
    lock: u64,
    room: u64,
    locked: u64,
}

impl Drop for TakeParts {
    fn drop(&mut self) {
        TAKE_PARTS.set([self.lock, self.room, (self.began.elapsed().as_micros() as u64).saturating_sub(self.locked)]);
    }
}

pub(crate) fn take_image_pages(id: u32, offset: u64, len: u64) -> bool {
    TAKE_PARTS.set([0; 3]);
    let Some(um) = get() else {
        return false;
    };
    let began = std::time::Instant::now();
    let (want_card, origin) = {
        let state = um.state();
        let Some(Some(pool)) = state.pools.get(id as usize) else {
            return false;
        };
        (pool.want_card, pool.origin)
    };
    let first_lock = began.elapsed();
    let card = want_card && um.card_room(len, card_reserve(), origin);
    let room = began.elapsed();
    let mut state = um.state();
    let locked = began.elapsed();
    let us = |d: std::time::Duration| d.as_micros() as u64;
    let _parts = TakeParts { began, lock: us(first_lock) + us(locked.saturating_sub(room)), room: us(room.saturating_sub(first_lock)), locked: us(locked) };
    let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
        return false;
    };
    if !pool.paged || pool.dead || !whole_grains(pool, offset, len) {
        return false;
    }
    let pages = (offset / GRAIN) as usize..(offset + len).div_ceil(GRAIN) as usize;
    if pool.pages[pages.clone()].iter().all(|p| !p.gone) {
        return true;
    }
    let window = pool.window as *mut c_void;
    if um.request(um.anchor, offset, len, window, 0, TAKE | if card { ON_CARD } else { 0 }, false).is_err() {
        return false;
    }
    um.pages_back(window as usize, pages.clone());
    let tick = TICK.load(Ordering::Relaxed);
    let mut to_card = 0;
    for (i, page) in pool.pages.iter_mut().enumerate().take(pages.end).skip(pages.start) {
        if !page.gone {
            continue;
        }
        page.gone = false;
        page.card = card;
        page.last = tick;
        if card {
            to_card += GRAIN.min(pool.bytes - i as u64 * GRAIN);
        }
    }
    drop(state);
    LIVE_VRAM.fetch_add(to_card, Ordering::Relaxed);
    true
}

const ADDRESSED_SIZE: u64 = (4 << 30) - (64 << 10);
const ADDRESSED_STRIDE: u64 = 2 << 30;

const ADDRESSED_USAGE: u32 = {
    use crate::vk::ffi::*;
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT
        | VK_BUFFER_USAGE_TRANSFER_DST_BIT
        | VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT
        | VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT
        | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT
        | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
        | VK_BUFFER_USAGE_INDEX_BUFFER_BIT
        | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT
        | VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT
        | VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT
};

pub(crate) fn addressed_buffer(ctx: &crate::vk::VkContext, size: u64) -> Option<u64> {
    use crate::vk::ffi::*;
    let mut usage = ADDRESSED_USAGE;
    if ctx.extensions.acceleration_structure {
        usage |= VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR
            | VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR;
    }
    let info = VkBufferCreateInfo {
        sType: VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        size,
        usage,
        sharingMode: VK_SHARING_MODE_EXCLUSIVE,
        queueFamilyIndexCount: 0,
        pQueueFamilyIndices: std::ptr::null(),
    };
    let mut buffer = VK_NULL_HANDLE;
    let made = unsafe { (ctx.dev.create_buffer)(ctx.device, &info, std::ptr::null(), &mut buffer) };
    (made == VK_SUCCESS).then_some(buffer)
}

fn identity_memory(ctx: &crate::vk::VkContext, um: &Um) -> Option<(Vec<(u64, u64)>, u32)> {
    use crate::vk::ffi::*;
    let probe = addressed_buffer(ctx, K64 as u64)?;
    let mut reqs = VkMemoryRequirements::default();
    unsafe { (ctx.dev.get_buffer_memory_requirements)(ctx.device, probe, &mut reqs) };
    unsafe { (ctx.dev.destroy_buffer)(ctx.device, probe, std::ptr::null()) };
    let kind = crate::vk::host::identity_type(&ctx.memory_properties)
        .filter(|&kind| reqs.memoryTypeBits & (1 << kind) != 0)?;
    let mut windows = Vec::new();
    let mut base = SPACE.0 as u64;
    while base < SPACE.1 as u64 {
        let size = ADDRESSED_SIZE.min(SPACE.1 as u64 - base);
        let at = CaptureAddress {
            kind: MEMORY_OPAQUE_CAPTURE_ADDRESS_ALLOCATE_INFO,
            next: std::ptr::null(),
            address: base,
        };
        let addressed = AllocateFlags {
            kind: MEMORY_ALLOCATE_FLAGS_INFO,
            next: (&raw const at).cast(),
            flags: MEMORY_ALLOCATE_DEVICE_ADDRESS | MEMORY_ALLOCATE_DEVICE_ADDRESS_CAPTURE_REPLAY,
            device_mask: 0,
        };
        let info = AllocateInfo {
            kind: MEMORY_ALLOCATE_INFO,
            next: (&raw const addressed).cast(),
            size,
            memory_type: kind,
        };
        let mut memory = 0u64;
        let allocated = unsafe { (um.allocate)(um.device, &info, std::ptr::null(), &mut memory) };
        if allocated != 0 {
            for &(_, memory) in &windows {
                unsafe { (um.free)(um.device, memory, std::ptr::null()) };
            }
            return None;
        }
        windows.push((base, memory));
        if base + size >= SPACE.1 as u64 {
            break;
        }
        base += ADDRESSED_STRIDE;
    }
    Some((windows, kind))
}

fn address_buffers(ctx: &crate::vk::VkContext, windows: &[(u64, u64)]) -> Result<Vec<u64>, String> {
    use crate::vk::ffi::*;
    let mut buffers = Vec::new();
    let destroy = |buffers: &[u64]| {
        for &b in buffers {
            unsafe { (ctx.dev.destroy_buffer)(ctx.device, b, std::ptr::null()) };
        }
    };
    let space_end = SPACE.1 as u64;
    for &(at, memory) in windows {
        let size = ADDRESSED_SIZE.min(space_end - at);
        let Some(buffer) = addressed_buffer(ctx, size) else {
            destroy(&buffers);
            return Err(format!("no buffer at {at:#x}"));
        };
        buffers.push(buffer);
        let bound = unsafe { (ctx.dev.bind_buffer_memory)(ctx.device, buffer, memory, 0) };
        let address_info = VkBufferDeviceAddressInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
            pNext: std::ptr::null(),
            buffer,
        };
        let address = if bound == VK_SUCCESS {
            unsafe { (ctx.dev.get_buffer_device_address)(ctx.device, &address_info) }
        } else {
            0
        };
        if address != at {
            destroy(&buffers);
            return Err(format!("bound {bound}, buffer for {at:#x} at {address:#x}"));
        }
    }
    Ok(buffers)
}

pub(crate) fn identity_type() -> Option<u32> {
    get().filter(|um| !um.identity.0.is_empty()).map(|um| um.identity.1)
}

pub(crate) fn identity_memory_at(at: u64, len: u64) -> Option<(u64, u64, u32)> {
    let um = get()?;
    let (windows, kind) = &um.identity;
    let i = windows.partition_point(|&(base, _)| base <= at).checked_sub(1)?;
    windows[i.saturating_sub(1)..=i]
        .iter()
        .find(|&&(base, _)| at >= base && at + len <= base + ADDRESSED_SIZE.min(SPACE.1 as u64 - base))
        .map(|&(base, memory)| (memory, at - base, *kind))
}

/// The title address of `offset` in `memory`, when `memory` is an identity window.
pub(crate) fn identity_address_of(memory: u64, offset: u64) -> Option<u64> {
    let um = get()?;
    um.identity.0.iter().find(|&&(_, window)| window == memory).and_then(|&(base, _)| base.checked_add(offset))
}

pub(crate) fn identity_buffer_at(at: u64, len: u64) -> Option<(u64, u64)> {
    let um = get()?;
    let (windows, _) = &um.identity;
    let i = windows.partition_point(|&(base, _)| base <= at).checked_sub(1)?;
    (i.saturating_sub(1)..=i)
        .find(|&idx| {
            let base = windows[idx].0;
            at >= base && at + len <= base + ADDRESSED_SIZE.min(SPACE.1 as u64 - base)
        })
        .and_then(|idx| um.addressed.get(idx).map(|&buf| (buf, at - windows[idx].0)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keep {
    Card,
    Host,
}

static MARKS: Mutex<(u64, BTreeMap<u64, (usize, usize, Keep)>)> = Mutex::new((0, BTreeMap::new()));
static TICK: AtomicU32 = AtomicU32::new(1);

pub(crate) fn tick() -> u32 {
    TICK.load(Ordering::Relaxed)
}
static PRESSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn pressed() -> bool {
    PRESSED.load(Ordering::Relaxed)
}
const RESIDENCY_PERIOD: std::time::Duration = std::time::Duration::from_millis(100);
const RESIDENCY_STEP: u64 = 64 << 20;
const RESIDENCY_URGENT_STEP: u64 = 128 << 20;
const RECENT_TICKS: u32 = 20;
const IDLE_TICKS: u32 = 200;

pub(crate) fn used(what: &str, at: u64, len: u64) {
    if crate::cpu_only::REGISTRY.touches(at as usize, len as usize) {
        crate::cpu_only::reached(what, at, len);
    }
    let at = at as usize;
    if !(SPACE.0..SPACE.1).contains(&at) {
        return;
    }
    let range = pages(at, (len.max(1) as usize).min(SPACE.1 - at));
    let (first, end) = (range.start, range.end);
    for i in first / 64..end.div_ceil(64) {
        let lo = first.saturating_sub(i * 64);
        let hi = (end - i * 64).min(64);
        let mask = (u64::MAX << lo) & (u64::MAX >> (64 - hi));
        if USED[i].load(Ordering::Relaxed) & mask != mask {
            USED[i].fetch_or(mask, Ordering::Relaxed);
        }
    }
}

pub(crate) fn keep(at: usize, len: usize, keep: Keep) -> u64 {
    let mut marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
    marks.0 += 1;
    let id = marks.0;
    marks.1.insert(id, (at, len, keep));
    id
}

pub fn keep_on_card(at: usize, len: usize) -> u64 {
    keep(at, len, Keep::Card)
}

pub fn unkeep(id: u64) {
    MARKS.lock().unwrap_or_else(|e| e.into_inner()).1.remove(&id);
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Account {
    pub card: u64,
    pub ram: u64,
    pub ram_paged_in_driver_heap: u64,
    pub ram_without_title_view: u64,
    pub given: u64,
    pub let_go: u64,
    pub vulkan_card: u64,
    pub vulkan_ram: u64,
    pub live_vulkan_card: u64,
    pub live_vulkan_ram: u64,
    /// Pages no pool holds yet or any more ([`UNPOOLED`]), asked for the card and in RAM: in none
    /// of the above. The kernel holds anything from none to all of them, the card's in VRAM or GTT.
    pub unpooled_card: u64,
    pub unpooled_ram: u64,
}

/// A pool of pages' bytes on the card and in RAM, as [`account_page`] has them; given pages are in
/// neither.
fn unpooled_pages(pool: &Pool) -> (u64, u64) {
    let mut a = Account::default();
    for (i, page) in pool.pages.iter().enumerate() {
        account_page(&mut a, pool.origin, page, GRAIN.min(pool.bytes - i as u64 * GRAIN), false);
    }
    (a.card, a.ram)
}

fn account_page(a: &mut Account, origin: Origin, page: &Page, bytes: u64, in_driver_heap: bool) {
    if page.gone {
        a.given += bytes;
    } else if page.card {
        a.card += bytes;
    } else {
        a.ram += bytes;
        if in_driver_heap {
            a.ram_paged_in_driver_heap += bytes;
        }
        if origin == Origin::TitlePages && !page.had_title_view {
            a.ram_without_title_view += bytes;
        }
    }
}

fn account_pool(
    a: &mut Account,
    origin: Origin,
    bytes: u64,
    vram: bool,
    paged: bool,
    in_driver_heap: bool,
    dead: bool,
    pages: &[Page],
) {
    if !paged {
        if vram {
            a.vulkan_card += bytes;
        } else {
            a.vulkan_ram += bytes;
        }
    }
    if dead {
        a.let_go += bytes;
        return;
    }
    if paged {
        for (i, page) in pages.iter().enumerate() {
            let page_bytes = GRAIN.min(bytes - i as u64 * GRAIN);
            account_page(a, origin, page, page_bytes, in_driver_heap);
        }
    } else if vram {
        a.card += bytes;
        a.live_vulkan_card += bytes;
    } else {
        a.ram += bytes;
        a.live_vulkan_ram += bytes;
    }
}

pub(crate) fn accounts() -> [Account; ORIGINS.len()] {
    let mut out = [Account::default(); ORIGINS.len()];
    let Some(um) = initialized() else {
        return out;
    };
    let state = um.state();
    for (a, unpooled) in out.iter_mut().zip(&UNPOOLED) {
        a.unpooled_ram = unpooled[0].load(Ordering::Relaxed);
        a.unpooled_card = unpooled[1].load(Ordering::Relaxed);
    }
    for pool in state.pools.iter().flatten() {
        let Some(k) = ORIGINS.iter().position(|&o| o == pool.origin) else {
            continue;
        };
        account_pool(
            &mut out[k],
            pool.origin,
            pool.bytes,
            pool.vram,
            pool.paged,
            pool.in_driver_heap,
            pool.dead,
            &pool.pages,
        );
    }
    out
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Placed {
    pub card: u64,
    pub ram: u64,
    pub ram_kept: u64,
    pub elsewhere: u64,
}

pub(crate) fn placed(at: usize, len: usize) -> Placed {
    placed_each(&[(at, len)])[0]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Under {
    pub pool: u32,
    pub offset: u64,
}

pub(crate) fn pages_at_each(at: &[u64]) -> Vec<Option<Under>> {
    let Some(um) = get() else {
        return vec![None; at.len()];
    };
    let state = um.state();
    at.iter().map(|&at| under(&state, at as usize)).collect()
}

fn under(state: &State, at: usize) -> Option<Under> {
    let (pool, offset) = pages_in(&state.views, at)?;
    Some(Under { pool, offset })
}

fn pages_in(views: &BTreeMap<usize, (usize, u32, u64)>, at: usize) -> Option<(u32, u64)> {
    let (&start, &(bytes, id, offset)) = views.range(..=at).next_back()?;
    (at - start < bytes).then(|| (id, offset + (at - start) as u64))
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Lives {
    pub vram: u64,
    pub gtt: u64,
    pub ram: u64,
    pub nowhere: u64,
}

pub(crate) fn lives_each(ranges: &[(usize, usize)]) -> Vec<Lives> {
    let mut out = vec![Lives::default(); ranges.len()];
    let mut gaps: Vec<(usize, usize, usize)> = Vec::new();
    match get() {
        Some(um) => {
            let state = um.state();
            for (index, &(at, len)) in ranges.iter().enumerate() {
                lives_in(&state, index, at, len, &mut out[index], &mut gaps);
            }
        }
        None => gaps.extend(ranges.iter().enumerate().map(|(index, &(at, len))| (index, at, len))),
    }
    let seen = identity_type().is_some();
    for (index, at, len) in gaps {
        let ram = if seen && !crate::cpu_only::REGISTRY.touches(at, len) { shown_bytes(at, len) } else { 0 };
        out[index].ram += ram;
        out[index].nowhere += len as u64 - ram;
    }
    out
}

fn shown_bytes(at: usize, len: usize) -> u64 {
    let end = at.saturating_add(len);
    let mut page = at & !(K64 - 1);
    let mut bytes = 0;
    while page < end {
        let next = page.saturating_add(K64);
        if pengvin_linux::mem::shown_any(page, K64) {
            bytes += (next.min(end) - page.max(at)) as u64;
        }
        page = next;
    }
    bytes
}

fn lives_in(state: &State, index: usize, at: usize, len: usize, lives: &mut Lives, gaps: &mut Vec<(usize, usize, usize)>) {
    let end = at.saturating_add(len);
    let from = state.views.range(..=at).next_back().map_or(at, |(&start, _)| start);
    let mut done = at;
    for (&start, &(bytes, id, offset)) in state.views.range(from..end) {
        let (lo, hi) = (start.max(done), start.saturating_add(bytes).min(end));
        if lo >= hi {
            continue;
        }
        if lo > done {
            gaps.push((index, done, lo - done));
        }
        done = hi;
        let Some(Some(pool)) = state.pools.get(id as usize) else {
            lives.nowhere += (hi - lo) as u64;
            continue;
        };
        if !pool.paged {
            if pool.vram {
                lives.vram += (hi - lo) as u64;
            } else {
                lives.gtt += (hi - lo) as u64;
            }
            continue;
        }
        let mut within = offset + (lo - start) as u64;
        let stop = offset + (hi - start) as u64;
        while within < stop {
            let next = ((within / GRAIN + 1) * GRAIN).min(stop);
            match pool.pages.get((within / GRAIN) as usize) {
                Some(page) if page.card => lives.vram += next - within,
                Some(_) => lives.gtt += next - within,
                None => lives.nowhere += next - within,
            }
            within = next;
        }
    }
    if end > done {
        gaps.push((index, done, end - done));
    }
}

pub(crate) fn placed_each(ranges: &[(usize, usize)]) -> Vec<Placed> {
    let Some(um) = get() else {
        return ranges.iter().map(|&(_, len)| Placed { elsewhere: len as u64, ..Placed::default() }).collect();
    };
    let state = um.state();
    ranges.iter().map(|&(at, len)| placed_in(&state, at, len)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RamPage {
    pub va_2m: u64,
    pub pool_id: u32,
    pub pool_page: u32,
    pub origin: Origin,
    pub paged: bool,
    pub want_card: bool,
    pub pool_bytes: u64,
    pub bytes: u64,
    pub ram_kept: bool,
}

pub(crate) fn ram_pages_each(ranges: &[(usize, usize)]) -> Vec<(usize, RamPage)> {
    let Some(um) = get() else {
        return Vec::new();
    };
    let state = um.state();
    let mut out = Vec::new();
    for (idx, &(at, len)) in ranges.iter().enumerate() {
        ram_pages_in(&state, idx, at, len, &mut out);
    }
    out
}

pub(crate) fn pool_page_extents(keys: &[(u32, u32)]) -> HashMap<(u32, u32), (u64, u64, u64)> {
    let mut out: HashMap<(u32, u32), (u64, u64, u64)> = keys
        .iter()
        .map(|&k| (k, (0u64, u64::MAX, 0u64)))
        .collect();
    let Some(um) = get() else {
        return out;
    };
    let state = um.state();
    for (&start, &(bytes, id, offset)) in &state.views {
        let mut cur = start;
        let end = start.saturating_add(bytes);
        while cur < end {
            let within = offset + (cur - start) as u64;
            let page = (within / GRAIN) as u32;
            let step = ((within / GRAIN + 1) * GRAIN - within).min((end - cur) as u64) as usize;
            if let Some(entry) = out.get_mut(&(id, page)) {
                entry.0 += step as u64;
                entry.1 = entry.1.min(cur as u64);
                entry.2 = entry.2.max((cur + step) as u64);
            }
            cur += step;
        }
    }
    out
}

fn ram_pages_in(state: &State, idx: usize, at: usize, len: usize, out: &mut Vec<(usize, RamPage)>) {
    let end = at.saturating_add(len);
    let from = state.views.range(..=at).next_back().map_or(at, |(&start, _)| start);
    let mut done = at;
    for (&start, &(bytes, id, offset)) in state.views.range(from..end) {
        let (lo, hi) = (start.max(done), start.saturating_add(bytes).min(end));
        if lo >= hi {
            continue;
        }
        done = hi;
        let Some(Some(pool)) = state.pools.get(id as usize) else {
            continue;
        };
        if !pool.paged && pool.vram {
            continue;
        }
        let mut cur = lo;
        while cur < hi {
            let within = offset + (cur - start) as u64;
            let pool_page = (within / GRAIN) as u32;
            let next_pool_grain = ((within / GRAIN + 1) * GRAIN - within) as usize;
            let va_2m = (cur as u64) & !(GRAIN - 1);
            let next_va_grain = ((va_2m + GRAIN) - cur as u64) as usize;
            let step = (hi - cur).min(next_pool_grain).min(next_va_grain);
            let (in_ram, ram_kept) = if pool.paged {
                match pool.pages.get(pool_page as usize) {
                    Some(page) if !page.card => (true, !pool.want_card),
                    _ => (false, false),
                }
            } else {
                (true, true)
            };
            if in_ram {
                out.push((
                    idx,
                    RamPage {
                        va_2m,
                        pool_id: id,
                        pool_page,
                        origin: pool.origin,
                        paged: pool.paged,
                        want_card: pool.want_card,
                        pool_bytes: pool.bytes,
                        bytes: step as u64,
                        ram_kept,
                    },
                ));
            }
            cur += step;
        }
    }
}

fn placed_in(state: &State, at: usize, len: usize) -> Placed {
    let mut placed = Placed::default();
    let end = at.saturating_add(len);
    let from = state.views.range(..=at).next_back().map_or(at, |(&start, _)| start);
    let mut done = at;
    for (&start, &(bytes, id, offset)) in state.views.range(from..end) {
        let (lo, hi) = (start.max(done), start.saturating_add(bytes).min(end));
        if lo >= hi {
            continue;
        }
        placed.elsewhere += (lo - done) as u64;
        done = hi;
        let Some(Some(pool)) = state.pools.get(id as usize) else {
            placed.elsewhere += (hi - lo) as u64;
            continue;
        };
        if !pool.paged {
            if pool.vram {
                placed.card += (hi - lo) as u64;
            } else {
                placed.ram += (hi - lo) as u64;
                placed.ram_kept += (hi - lo) as u64;
            }
            continue;
        }
        let mut within = offset + (lo - start) as u64;
        let stop = offset + (hi - start) as u64;
        while within < stop {
            let next = ((within / GRAIN + 1) * GRAIN).min(stop);
            match pool.pages.get((within / GRAIN) as usize) {
                Some(page) if page.card => placed.card += next - within,
                Some(_) => {
                    placed.ram += next - within;
                    if !pool.want_card {
                        placed.ram_kept += next - within;
                    }
                }
                None => placed.elsewhere += next - within,
            }
            within = next;
        }
    }
    placed.elsewhere += end.saturating_sub(done) as u64;
    placed
}

fn residency() {
    let pace = (Mutex::new(()), Condvar::new());
    loop {
        let idle = pace.0.lock().unwrap_or_else(|e| e.into_inner());
        drop(pace.1.wait_timeout(idle, RESIDENCY_PERIOD));
        TICK.fetch_add(1, Ordering::Relaxed);
        if let Some(um) = get()
            && let Some(moves) = um.settle_residency()
        {
            um.carry(&moves);
        }
    }
}

#[derive(Clone, Copy)]
struct Run {
    card: bool,
    id: u32,
    window: usize,
    offset: u64,
    len: u64,
}

struct Moves {
    urgent: bool,
    runs: Vec<Run>,
}

impl Moves {
    fn batches(&self) -> Vec<Vec<Run>> {
        if self.urgent {
            let (down, up): (Vec<Run>, Vec<Run>) = self.runs.iter().partition(|r| !r.card);
            return [down, up].into_iter().filter(|b| !b.is_empty()).collect();
        }
        let mut batches = Vec::new();
        for run in &self.runs {
            let end = run.offset + run.len;
            let mut at = run.offset;
            while at < end {
                let next = ((at / GRAIN + 1) * GRAIN).min(end);
                batches.push(vec![Run { offset: at, len: next - at, ..*run }]);
                at = next;
            }
        }
        batches
    }
}

#[derive(Default)]
struct PageUse {
    shown: Vec<(u64, u64)>,
    host: Vec<(u64, u64)>,
    card: Vec<(u64, u64)>,
}

#[derive(Clone, Copy)]
struct Pick {
    class: u8,
    last: u32,
    id: u32,
    page: u32,
    bytes: u64,
}

struct Snapshot {
    pools: Vec<Option<(bool, u64, usize, Vec<Page>)>>,
    views: Vec<(usize, usize, u32, u64)>,
}

fn each_page(offset: u64, len: u64, mut f: impl FnMut(u32, u64, u64)) {
    if len == 0 {
        return;
    }
    let end = offset + len;
    for page in offset / GRAIN..end.div_ceil(GRAIN) {
        let (lo, hi) = ((page * GRAIN).max(offset), ((page + 1) * GRAIN).min(end));
        f(page as u32, lo, hi);
    }
}

fn within_union(parts: &[(u64, u64)], by: &mut [(u64, u64)]) -> bool {
    by.sort_unstable();
    let mut union: Vec<(u64, u64)> = Vec::with_capacity(by.len());
    for &(lo, hi) in by.iter() {
        match union.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => union.push((lo, hi)),
        }
    }
    parts.iter().all(|&(lo, hi)| {
        let i = union.partition_point(|&(start, _)| start <= lo);
        i > 0 && union[i - 1].1 >= hi
    })
}

fn runs_of_picks(picks: &mut [Pick], card: bool, snapshot: &Snapshot) -> Vec<Run> {
    picks.sort_unstable_by_key(|p| (p.id, p.page));
    let mut runs: Vec<Run> = Vec::new();
    for p in picks.iter() {
        let offset = u64::from(p.page) * GRAIN;
        let window = snapshot.pools.get(p.id as usize).and_then(Option::as_ref).map_or(0, |p| p.2);
        match runs.last_mut() {
            Some(run) if run.id == p.id && run.offset + run.len == offset => run.len += p.bytes,
            _ => runs.push(Run { card, id: p.id, window, offset, len: p.bytes }),
        }
    }
    runs
}

impl Um {
    fn note_use(&self) {
        let tick = TICK.load(Ordering::Relaxed);
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for (i, word) in USED.iter().enumerate() {
            if word.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let mut bits = word.swap(0, Ordering::Relaxed);
            while bits != 0 {
                let at = (i * 64 + bits.trailing_zeros() as usize) << 16;
                match runs.last_mut() {
                    Some((start, len)) if *start + *len == at => *len += K64,
                    _ => runs.push((at, K64)),
                }
                bits &= bits - 1;
            }
        }
        if runs.is_empty() {
            return;
        }
        let mut state = self.state();
        let mut hits: Vec<(u32, u64, u64)> = Vec::new();
        for (at, len) in runs {
            let end = at + len;
            for (&base, &(bytes, id, offset)) in state.views.range(..end).rev() {
                if base + bytes <= at {
                    break;
                }
                let (lo, hi) = (at.max(base), end.min(base + bytes));
                hits.push((id, offset + (lo - base) as u64, (hi - lo) as u64));
            }
        }
        for (id, from, len) in hits {
            let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
                continue;
            };
            if !pool.paged {
                continue;
            }
            each_page(from, len, |page, _, _| {
                if let Some(page) = pool.pages.get_mut(page as usize) {
                    page.last = tick;
                }
            });
        }
    }

    fn snapshot(&self) -> Snapshot {
        let state = self.state();
        let pools: Vec<Option<(bool, u64, usize, Vec<Page>)>> = state
            .pools
            .iter()
            .map(|p| p.as_ref().filter(|p| p.paged && !p.dead).map(|p| (p.want_card, p.bytes, p.window, p.pages.clone())))
            .collect();
        let views = state
            .views
            .iter()
            .filter(|(_, (_, id, _))| pools.get(*id as usize).is_some_and(Option::is_some))
            .map(|(&at, &(len, id, offset))| (at, len, id, offset))
            .collect();
        Snapshot { pools, views }
    }

    fn settle_residency(&self) -> Option<Moves> {
        self.note_use();
        let kind = self.vram?;
        let ctx = crate::vk::VkContext::global().ok()?;
        let heap = ctx.memory_properties.memoryTypes[kind as usize].heapIndex;
        let (budget, usage) = ctx.heap_budget(heap)?;
        let free = budget.saturating_sub(usage);
        let headroom = ctx.heap_headroom(heap);
        let reserve = 2 * headroom;
        let urgent = free < headroom / 2;
        let tick = TICK.load(Ordering::Relaxed);
        let marks: Vec<(usize, usize, Keep)> =
            MARKS.lock().unwrap_or_else(|e| e.into_inner()).1.values().copied().collect();
        let snapshot = self.snapshot();
        let wants = |id: u32| snapshot.pools.get(id as usize).and_then(Option::as_ref).map(|p| p.0);
        let mut uses: HashMap<(u32, u32), PageUse> = HashMap::new();
        for &(_, len, id, offset) in &snapshot.views {
            if wants(id) == Some(true) {
                each_page(offset, len as u64, |page, lo, hi| uses.entry((id, page)).or_default().shown.push((lo, hi)));
            }
        }
        for (at, len, keep) in marks {
            let end = at.saturating_add(len);
            let below = snapshot.views.partition_point(|v| v.0 < end);
            for &(base, bytes, id, offset) in snapshot.views[..below].iter().rev() {
                if base + bytes <= at {
                    break;
                }
                if keep == Keep::Host && wants(id) != Some(true) {
                    continue;
                }
                let (lo, hi) = (at.max(base), end.min(base + bytes));
                let from = offset + (lo - base) as u64;
                each_page(from, (hi - lo) as u64, |page, lo, hi| {
                    let used = uses.entry((id, page)).or_default();
                    match keep {
                        Keep::Card => used.card.push((lo, hi)),
                        Keep::Host => used.host.push((lo, hi)),
                    }
                });
            }
        }
        let mut wanted: Vec<Pick> = Vec::new();
        let mut victims: Vec<Pick> = Vec::new();
        let mut left_out = false;
        for (id, pool) in snapshot.pools.iter().enumerate() {
            let Some((want_card, bytes, _, pages)) = pool.as_ref() else {
                continue;
            };
            for (i, page) in pages.iter().enumerate() {
                let span = (i as u64 * GRAIN, (i as u64 * GRAIN + GRAIN).min(*bytes));
                let class = uses.get_mut(&(id as u32, i as u32)).map_or(0, |used| {
                    if !used.card.is_empty() && (*want_card || within_union(&[span], &mut used.card)) {
                        2
                    } else {
                        u8::from(*want_card && !used.shown.is_empty() && !within_union(&used.shown, &mut used.host))
                    }
                });
                let pick = Pick { class, last: page.last, id: id as u32, page: i as u32, bytes: span.1 - span.0 };
                left_out |= !page.card && class != 0;
                if page.card {
                    victims.push(pick);
                } else if class == 2 {
                    wanted.push(pick);
                } else if class == 1 && tick.wrapping_sub(page.last) <= RECENT_TICKS {
                    wanted.push(pick);
                }
            }
        }
        PRESSED.store(left_out || free < 2 * reserve, Ordering::Relaxed);
        if wanted.is_empty() && free >= reserve {
            return None;
        }
        victims.sort_unstable_by_key(|p| (p.class, p.last));
        wanted.sort_unstable_by_key(|p| std::cmp::Reverse((p.class, p.last)));
        let step = if urgent { RESIDENCY_URGENT_STEP } else { RESIDENCY_STEP };
        let mut room = free as i64 - reserve as i64;
        let (mut down, mut up): (Vec<Pick>, Vec<Pick>) = (Vec::new(), Vec::new());
        let mut moved = 0u64;
        let mut next = victims.iter().copied().peekable();
        while room < 0 && moved < step {
            let Some(p) = next.next_if(|p| p.class < 2 || urgent) else {
                break;
            };
            room += p.bytes as i64;
            moved += p.bytes;
            down.push(p);
        }
        for &c in &wanted {
            if moved + c.bytes > step {
                break;
            }
            while room < c.bytes as i64 {
                let yields = |p: &Pick| {
                    moved + p.bytes + c.bytes <= step
                        && (p.class < c.class || (p.class == 1 && c.class == 1 && tick.wrapping_sub(p.last) >= IDLE_TICKS))
                };
                let Some(p) = next.next_if(yields) else {
                    break;
                };
                room += p.bytes as i64;
                moved += p.bytes;
                down.push(p);
            }
            if room < c.bytes as i64 {
                break;
            }
            room -= c.bytes as i64;
            moved += c.bytes;
            up.push(c);
        }
        let mut runs = runs_of_picks(&mut down, false, &snapshot);
        runs.extend(runs_of_picks(&mut up, true, &snapshot));
        (!runs.is_empty()).then_some(Moves { urgent, runs })
    }

    fn carry(&self, moves: &Moves) {
        use crate::d3d12x::sync::{self, Shift};
        let start = std::time::Instant::now();
        let batches = moves.batches();
        let count = batches.len().max(1) as u32;
        for (k, batch) in batches.iter().enumerate() {
            let slot = start + RESIDENCY_PERIOD * (k as u32 + 1) / count;
            let failed = std::cell::Cell::new(false);
            loop {
                let left = slot.saturating_duration_since(std::time::Instant::now());
                if !moves.urgent && !left.is_zero() {
                    sync::quiet(left);
                }
                let force = moves.urgent || std::time::Instant::now() >= slot;
                match sync::shift(force, || self.place(batch, &failed, force), RESIDENCY_PERIOD) {
                    Shift::Moved | Shift::Unmoved => break,
                    Shift::Pending => return,
                    Shift::Busy => {}
                }
            }
            if failed.get() && batch.iter().any(|r| !r.card) {
                return;
            }
        }
    }

    fn place(&self, runs: &[Run], failed: &std::cell::Cell<bool>, forced: bool) -> bool {
        let tick = TICK.load(Ordering::Relaxed);
        let mut state = self.state();
        let (mut promoted, mut demoted) = (0u64, 0u64);
        for run in runs {
            let Some(Some(pool)) = state.pools.get_mut(run.id as usize) else {
                continue;
            };
            if pool.dead || pool.window != run.window {
                continue;
            }
            let pages = (run.offset / GRAIN) as usize..(run.offset + run.len).div_ceil(GRAIN) as usize;
            if pool.pages[pages.clone()].iter().all(|p| p.card == run.card) {
                continue;
            }
            if pool.pages[pages.clone()].iter().any(|p| p.gone) {
                continue;
            }
            let at = run.window as *mut c_void;
            let place = PLACE | if run.card { ON_CARD } else { 0 };
            if self.request(self.anchor, run.offset, run.len, at, 0, place, false).is_err() {
                failed.set(true);
                continue;
            }
            let Some(Some(pool)) = state.pools.get_mut(run.id as usize) else {
                continue;
            };
            for page in &mut pool.pages[pages] {
                page.card = run.card;
                page.asked = tick;
                page.how = if forced { Asked::Forced } else { Asked::QueuesIdle };
            }
            if run.card {
                promoted += run.len;
            } else {
                demoted += run.len;
            }
        }
        drop(state);
        LIVE_VRAM.fetch_add(promoted, Ordering::Relaxed);
        LIVE_VRAM.fetch_sub(demoted.min(LIVE_VRAM.load(Ordering::Relaxed)), Ordering::Relaxed);
        promoted + demoted != 0
    }
}

pub fn tell(at: usize) -> String {
    let Some(um) = get() else {
        return "no unified memory".into();
    };
    told(at, &um.state())
}

pub fn tell_now(at: usize) -> String {
    let Some(um) = get() else {
        return "no unified memory".into();
    };
    match um.state.try_lock() {
        Ok(state) => told(at, &state),
        Err(std::sync::TryLockError::Poisoned(state)) => told(at, &state.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => format!("{}; its view and mapping changes not read: unified memory's state is held", marks(at)),
    }
}

fn marks(at: usize) -> String {
    let page = at >> 16;
    let bit = |map: &[AtomicU64]| map.get(page / 64).is_some_and(|w| w.load(Ordering::Relaxed) >> (page % 64) & 1 != 0);
    let shown = pengvin_linux::mem::shown_any(page << 16, K64);
    format!("covered {} shown {shown} viewed {} card {} used {}", bit(&COVER), bit(&VIEWED), bit(&CARD), bit(&USED))
}

fn told(at: usize, state: &State) -> String {
    let mut text = marks(at);
    match state.views.range(..=at).next_back().filter(|&(&start, &(len, ..))| at < start + len) {
        Some((&start, &(len, id, offset))) => {
            let within = offset + (at - start) as u64;
            text += &format!("; view {start:#x}+{len:#x} of pool {id} from {offset:#x}");
            if let Some(Some(pool)) = state.pools.get(id as usize) {
                let grain = pool.pages.get((within / GRAIN) as usize);
                text += &format!(
                    ", pool of {:#x} bytes vram {} paged {} dead {} wants card {} views {} window {:#x}, its page requested on card {:?} last used at tick {:?}, {} (now {})",
                    pool.bytes,
                    pool.vram,
                    pool.paged,
                    pool.dead,
                    pool.want_card,
                    pool.views,
                    pool.window,
                    grain.map(|p| p.card),
                    grain.map(|p| p.last),
                    match grain.map(|p| (p.asked, p.how)) {
                        Some((tick, how)) if how != Asked::Never => format!(
                            "card or RAM last requested at tick {tick}{} (the kernel moves it at the title's next submission, \
                             after all its work in flight, and may leave it in RAM)",
                            match how {
                                Asked::BeforeMapped => ", before the title mapped the pool",
                                Asked::QueuesIdle => ", with the title's queues idle",
                                _ => ", while the title's queues ran",
                            }
                        ),
                        Some(_) => "no card or RAM placement requested since it was made".to_owned(),
                        None => "no page there".to_owned(),
                    },
                    TICK.load(Ordering::Relaxed)
                );
            }
        }
        None => text += "; in no view",
    }
    let touched: Vec<String> = state
        .changed
        .iter()
        .filter(|&&(_, start, len)| at >= start && at < start + len)
        .map(|&(seq, start, len)| format!("{seq}: {start:#x}+{len:#x}"))
        .collect();
    text += &format!("; mapping changes there (of {} so far): {}", state.seq, touched.join(", "));
    text
}

fn origin_index(origin: Origin) -> usize {
    ORIGINS.iter().position(|&o| o == origin).unwrap_or(0)
}

pub(crate) fn census_pools() -> Vec<(u32, u64, bool, bool, usize)> {
    let Some(um) = get() else {
        return Vec::new();
    };
    let state = um.state();
    state
        .pools
        .iter()
        .enumerate()
        .filter_map(|(id, p)| p.as_ref().filter(|p| !p.dead || p.views > 0).map(|p| (id as u32, p.bytes, p.vram, p.paged, origin_index(p.origin))))
        .collect()
}

pub(crate) fn census() -> (Vec<(u32, u64, bool)>, Vec<(usize, usize, u32, u64)>) {
    let Some(um) = get() else {
        return (Vec::new(), Vec::new());
    };
    let state = um.state();
    let pools = state
        .pools
        .iter()
        .enumerate()
        .filter_map(|(id, p)| p.as_ref().map(|p| (id as u32, p.bytes, p.vram)))
        .collect();
    let views = state
        .views
        .iter()
        .map(|(&at, &(len, id, offset))| (at, len, id, offset))
        .collect();
    (pools, views)
}

const VA_STRIPES: u32 = 64;
const VA_STRIPE_SHIFT: u32 = 25; // 32 MiB per stripe, matching RADV_AMDGPU_UM_VA_STRIPE_SHIFT
/// The most VA stripes one `bind` call locks, so a wide flush does not hold all 64 stripes across concurrent maps.
const MAX_BIND_STRIPES: u32 = 4;
const MAX_WAITING: usize = 64;

fn va_stripes_mask(at: usize, len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    let start = at as u64;
    let end = start.saturating_add(len as u64);
    let first = start >> VA_STRIPE_SHIFT;
    let last = end.saturating_sub(1) >> VA_STRIPE_SHIFT;
    if last.saturating_sub(first) + 1 >= u64::from(VA_STRIPES) {
        return u64::MAX;
    }
    let lo = (first & u64::from(VA_STRIPES - 1)) as u32;
    let hi = (last & u64::from(VA_STRIPES - 1)) as u32;
    if lo <= hi {
        let n = hi - lo + 1;
        if n == 64 { u64::MAX } else { ((1u64 << n) - 1) << lo }
    } else {
        let low_bits = if hi + 1 == 64 { u64::MAX } else { (1u64 << (hi + 1)) - 1 };
        let high_bits = u64::MAX << lo;
        low_bits | high_bits
    }
}

static WAITING: binds::Pending = binds::Pending::new();

/// The 64 KiB pages the last applied `bind` showed pages at; written only by [`bound`], under the lock the entries leave [`WAITING`] under.
static BOUND: [AtomicU64; PAGES / 64] = [const { AtomicU64::new(0) }; PAGES / 64];

fn bound(batch: &[binds::Bind]) {
    for b in batch {
        mark(&BOUND, b.at as usize, b.len as usize, b.source != binds::Source::Nothing);
    }
}

fn card_shows(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len.max(1));
    WAITING.will_show(at as u64, end as u64, |a, b| {
        marked(&BOUND, a as usize, (b - a) as usize).all(|on| on)
    })
}

fn name_of((memory, window): (u64, usize)) -> binds::Name {
    if window != 0 { binds::Name::Pool(window as u64) } else { binds::Name::Memory(memory) }
}

fn pool_name(pool: &Pool) -> binds::Name {
    name_of((pool.memory, if pool.paged { pool.window } else { 0 }))
}

fn shows(from: (u64, usize), offset: u64, at: usize, len: usize, shadow: binds::Shadow) -> binds::Bind {
    let source = binds::Source::Pages { name: name_of(from), offset, shadow };
    binds::Bind { at: at as u64, len: len as u64, source }
}

fn shows_nothing(at: usize, len: usize) -> binds::Bind {
    binds::Bind { at: at as u64, len: len as u64, source: binds::Source::Nothing }
}

fn title_entries(state: &State, at: usize, len: usize) -> Vec<binds::Bind> {
    let end = at.saturating_add(len);
    let first = state.views.by_at.range(..at).next_back().filter(|(s, v)| **s + v.0 > at);
    let views = first.into_iter().chain(state.views.by_at.range(at..end));
    let mut out = Vec::new();
    let mut cur = at;
    for (&start, &(n, id, offset)) in views {
        let (a, b) = (start.max(at), (start + n).min(end));
        if a > cur {
            out.push(shows_nothing(cur, a - cur));
        }
        out.push(match state.pools.get(id as usize) {
            Some(Some(pool)) => {
                let source = binds::Source::Pages {
                    name: pool_name(pool),
                    offset: offset + (a - start) as u64,
                    shadow: binds::Shadow::Follows,
                };
                binds::Bind { at: a as u64, len: (b - a) as u64, source }
            }
            _ => shows_nothing(a, b - a),
        });
        cur = b;
    }
    if cur < end {
        out.push(shows_nothing(cur, end - cur));
    }
    out
}

fn stripe_chunk_end(batch: &[binds::Bind], from: usize) -> usize {
    let mut mask = va_stripes_mask(batch[from].at as usize, batch[from].len as usize);
    let mut end = from + 1;
    while end < batch.len() {
        let next = mask | va_stripes_mask(batch[end].at as usize, batch[end].len as usize);
        if next.count_ones() > MAX_BIND_STRIPES {
            break;
        }
        mask = next;
        end += 1;
    }
    end
}

fn bind_batch(batch: &[binds::Bind], effect: binds::Effect, why: bind_stats::Why) -> Result<(), (usize, i32)> {
    let Some(um) = get() else {
        return Ok(());
    };
    let who = bind_stats::who();
    let mut i = 0;
    while i < batch.len() {
        let j = stripe_chunk_end(batch, i);
        let chunk = &batch[i..j];
        let started = std::time::Instant::now();
        let done = um.bind(chunk, effect);
        BINDS.add(why, who, chunk.len() as u64, started.elapsed().as_nanos() as u64);
        done.map_err(|(k, result)| (i + k, result))?;
        i = j;
    }
    Ok(())
}

fn bind_failed(failed: binds::BindFailed) {
    static TIMES: AtomicU64 = AtomicU64::new(0);
    let times = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
    let (at, len, result) = (failed.entry.at, failed.entry.len, failed.result);
    if failed.lost() {
        tracing::error!(
            at = format_args!("{at:#x}"),
            len = format_args!("{len:#x}"),
            "unified memory: a bind failed and the driver could not take back what it had changed; the device is lost"
        );
    } else if times.is_power_of_two() {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            len = format_args!("{len:#x}"),
            result,
            times,
            "unified memory: a bind changed nothing; its entries wait for the next queue point"
        );
    }
}

fn flush_waiting_in(
    waiting: &binds::Pending,
    over: Option<(usize, usize)>,
    which: impl Fn(binds::Order) -> bool,
    bind: impl FnMut(&[binds::Bind], binds::Effect) -> Result<(), (usize, i32)>,
    on_bound: impl FnMut(&[binds::Bind]),
) -> u64 {
    let over = over.map(|(at, len)| (at as u64, at.saturating_add(len.max(1)) as u64));
    match waiting.flush(over, which, binds::Effect::Now, bind, on_bound) {
        Ok(_) => 0,
        Err(failed) => {
            bind_failed(failed);
            failed.entry.len.div_ceil(K64 as u64).max(1)
        }
    }
}

fn flush_waiting(over: Option<(usize, usize)>, which: impl Fn(binds::Order) -> bool, why: bind_stats::Why) -> u64 {
    let bind = |batch: &[binds::Bind], effect| bind_batch(batch, effect, why);
    flush_waiting_in(&WAITING, over, which, bind, bound)
}

static LISTS: AtomicU64 = AtomicU64::new(1);

fn stage_now(entries: impl IntoIterator<Item = binds::Bind>) -> binds::Order {
    stage_now_in(&WAITING, entries)
}

fn stage_now_in(waiting: &binds::Pending, entries: impl IntoIterator<Item = binds::Bind>) -> binds::Order {
    let order = binds::Order::List(LISTS.fetch_add(1, Ordering::Relaxed));
    for entry in entries {
        waiting.stage(entry, order, None);
    }
    order
}

fn bind_staged_in(
    waiting: &binds::Pending,
    order: binds::Order,
    dead: Vec<Pool>,
    bind: impl FnMut(&[binds::Bind], binds::Effect) -> Result<(), (usize, i32)>,
    on_bound: impl FnMut(&[binds::Bind]),
) -> bool {
    // A queue point or a reach may have bound them first: then nothing of `order` waits, and that is success.
    if flush_waiting_in(waiting, None, |o| o == order, bind, on_bound) == 0 {
        drop(DeferredPoolFree(dead));
        return true;
    }
    waiting.requeue(order, binds::Order::Next);
    if !dead.is_empty() {
        waiting.keep(binds::Order::Next, Box::new(DeferredPoolFree(dead)));
    }
    false
}

fn bind_staged(order: binds::Order, dead: Vec<Pool>, site: bind_stats::Site) -> bool {
    let bind = |batch: &[binds::Bind], effect| bind_batch(batch, effect, bind_stats::Why::List(site));
    bind_staged_in(&WAITING, order, dead, bind, bound)
}

/// Entries a mapping thread staged to bind at once are bound here too: `card_shows` counts them as shown from staging,
/// so work submitted before their own `bind` must not run ahead of them.
pub fn flush_pending_reveals() -> u64 {
    flush_waiting(None, |_| true, bind_stats::Why::Other)
}

pub fn flush_at_queue_point() -> u64 {
    flush_waiting(None, |_| true, bind_stats::Why::QueuePoint)
}

pub(crate) fn flush_pending_reveals_overlapping(at: usize, len: usize) -> u64 {
    flush_waiting(Some((at, len)), |_| true, bind_stats::Why::Other)
}

static BINDS: bind_stats::Tally = bind_stats::Tally::new();

pub(crate) fn log_binds(frames: u64, window_ms: u64) {
    tracing::info!("stats: binds {}", BINDS.take_line(frames, window_ms));
}

thread_local! {
    static DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn defer_in_order<T>(f: impl FnOnce() -> T) -> T {
    struct Put(bool);
    impl Drop for Put {
        fn drop(&mut self) {
            DEFERRED.with(|d| d.set(self.0));
        }
    }
    let put = Put(DEFERRED.with(|d| d.replace(true)));
    let out = f();
    drop(put);
    if WAITING.len() > MAX_WAITING {
        flush_pending_reveals();
    }
    out
}

fn is_deferred() -> bool {
    DEFERRED.with(std::cell::Cell::get)
}

pub fn keep_until_shown(things: impl Send + 'static) {
    if is_deferred() {
        WAITING.keep(binds::Order::Next, Box::new(things));
    }
}

fn runs_of(at: usize, len: usize, want: bool) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (k, shown) in shown_pages(at, len).enumerate() {
        if shown != want {
            continue;
        }
        let page = at + k * K64;
        match runs.last_mut() {
            Some((start, n)) if *start + *n == page => *n += K64,
            _ => runs.push((page, K64)),
        }
    }
    runs
}

pub fn show_pages(id: u32, offset: u64, len: usize, at: usize) -> bool {
    if (at | len | offset as usize) & (K64 - 1) != 0 || len == 0 {
        return false;
    }
    if !inside(at, len) {
        return false;
    }
    let gpu_only = crate::gpu_only::contains(at, len);
    assert!(
        gpu_only || !crate::gpu_only::touches(at, len),
        "page mapping crosses the GPU-only twin boundary at {at:#x}+{len:#x}"
    );
    let protection = if gpu_only { 0 } else { READ_WRITE };
    if !map(id, offset, len, at, protection, is_deferred()) {
        return false;
    }
    mark(&VIEWED, at, len, true);
    true
}

/// [`show_pages`] for consecutive title addresses whose `pieces` `(pool, offset, bytes)` follow each other virtually.
/// Returns how many leading pieces were shown; the next was refused and nothing after it touched.
pub fn show_span(at: usize, pieces: &[(u32, u64, usize)]) -> usize {
    let one_by_one = || {
        let mut to = at;
        pieces
            .iter()
            .take_while(|&&(id, offset, len)| {
                let shown = show_pages(id, offset, len, to);
                to += len;
                shown
            })
            .count()
    };
    if pieces.len() <= 1 || get().is_none() {
        return one_by_one();
    }
    let len = pieces.iter().try_fold(0usize, |sum, &(_, _, len)| sum.checked_add(len));
    let Some(len) = len.filter(|&len| {
        at & (K64 - 1) == 0
            && inside(at, len)
            && pieces.iter().all(|&(_, offset, len)| len != 0 && (len | offset as usize) & (K64 - 1) == 0)
    }) else {
        return one_by_one();
    };
    let gpu_only = crate::gpu_only::contains(at, len);
    if !gpu_only && crate::gpu_only::touches(at, len) {
        return one_by_one();
    }
    let protection = if gpu_only { 0 } else { READ_WRITE };
    let defer = is_deferred();
    let mut shown = 0;
    let mut to = at;
    for &(id, offset, n) in pieces {
        if !map_timed(id, offset, n, to, protection, false, true, defer) {
            break;
        }
        shown += 1;
        to += n;
    }
    if to > at {
        notify_title_mapped(at, to - at);
        mark(&VIEWED, at, to - at, true);
    }
    shown
}

pub fn hide_pages(at: usize, len: usize, by: crate::host_rt::Hider) -> bool {
    if (at | len) & (K64 - 1) != 0 || len == 0 || !inside(at, len) {
        return false;
    }
    crate::host_rt::release_range(at as u64, len as u64, crate::host_rt::Freed::Pages(by));
    let held = runs_of(at, len, true);
    if held.is_empty() {
        return true;
    }
    let deferred = is_deferred();
    mark(&VIEWED, at, len, false);
    // Before `unmap` takes the state lock: the texture spans have their own.
    let keep = by == crate::host_rt::Hider::Copy && !crate::d3d12x::textures::texture_in(at as u64, len as u64);
    let was = CARD_KEEPS.with(|c| c.replace(keep));
    let done = unmap(at, len, deferred, true);
    CARD_KEEPS.with(|c| c.set(was));
    done
}

thread_local! {
    /// A page-mapping copy's hide of buffer pages: the card keeps its entry (`unmap`).
    static CARD_KEEPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The ranges whose hide `unmap` left on the card, by address: their length and the pool the card still
/// reads there. Each holds one count of that pool's `views`, so no pool is freed while the card shows it.
/// Taken under the state lock where both are held; the lock order is the state, then this, then `WAITING`.
static CARD_KEPT_AT: Mutex<BTreeMap<usize, (usize, u32)>> = Mutex::new(BTreeMap::new());

fn card_kept_at() -> MutexGuard<'static, BTreeMap<usize, (usize, u32)>> {
    CARD_KEPT_AT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hides left on the card and their bytes, then the kept bytes later hidden because their pool went, a
/// texture was placed over them, or their reservation was released.
static CARD_KEPT: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

#[derive(Clone, Copy)]
enum KeptHidden {
    PoolGone = 2,
    Texture = 3,
    Released = 4,
}

fn card_kept(state: &mut State, pieces: &[(usize, usize, u32)]) {
    let mut kept = card_kept_at();
    for &(at, len, id) in pieces {
        // The card still reads the old page there; what the title holds and `reach` check no longer count it as shown.
        mark(&BOUND, at, len, false);
        if let Some(Some(pool)) = state.pools.get_mut(id as usize) {
            pool.views += 1;
        }
        kept.insert(at, (len, id));
    }
    drop(kept);
    let len: usize = pieces.iter().map(|p| p.1).sum();
    let n = CARD_KEPT[0].fetch_add(1, Ordering::Relaxed) + 1;
    let pages = (CARD_KEPT[1].fetch_add(len as u64, Ordering::Relaxed) + len as u64) >> 16;
    if n.is_power_of_two() {
        let [_, _, pool_gone, texture, released] = std::array::from_fn(|i| CARD_KEPT[i].load(Ordering::Relaxed) >> 16);
        tracing::info!(
            hides = n,
            pages,
            hidden_pool_gone = pool_gone,
            hidden_texture = texture,
            hidden_released = released,
            "page-mapping copies' hides of buffer pages left in the card's page table, and the pages hidden later (#1985)"
        );
    }
}

fn kept_hidden(why: KeptHidden, len: usize) {
    CARD_KEPT[why as usize].fetch_add(len as u64, Ordering::Relaxed);
}

/// Cuts the kept ranges' parts over `at..at + len` out of the record and gives the pools back the counts
/// they held: a range cut in two keeps one count per side. Under the state lock. A pool left with no view is
/// already dead (`pool_gone` takes a dying pool's kept ranges first), so it is returned for the caller to
/// free once the card no longer shows it.
fn unkeep_card(state: &mut State, at: usize, len: usize) -> (Vec<(usize, usize)>, Vec<Pool>) {
    let mut kept = card_kept_at();
    if kept.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let end = at.saturating_add(len);
    let first = kept.range(..at).next_back().filter(|(base, r)| *base + r.0 > at).map(|(base, _)| *base);
    let hit: Vec<usize> = first.into_iter().chain(kept.range(at..end).map(|(base, _)| *base)).collect();
    let mut cut = Vec::new();
    let mut dead = Vec::new();
    for base in hit {
        let Some((bytes, id)) = kept.remove(&base) else {
            continue;
        };
        let mut pieces = 0;
        if base < at {
            kept.insert(base, (at - base, id));
            pieces += 1;
        }
        if base + bytes > end {
            kept.insert(end, (base + bytes - end, id));
            pieces += 1;
        }
        let (from, to) = (base.max(at), (base + bytes).min(end));
        cut.push((from, to - from));
        let Some(Some(pool)) = state.pools.get_mut(id as usize) else {
            continue;
        };
        pool.views = pool.views + pieces - 1;
        if pool.dead
            && pool.views == 0
            && let Some(pool) = state.pools[id as usize].take()
        {
            dead.push(pool);
        }
    }
    (cut, dead)
}

/// Stages a hide of the kept ranges over `at..at + len` for the next queue point, which binds before any work
/// that could read them is submitted; a later show at the same address stages after it and wins. The ranges
/// stay recorded, and keep their pools, until they are shown again or their pool goes.
pub(crate) fn hide_card_kept(at: usize, len: usize) {
    let kept = card_kept_at();
    if kept.is_empty() {
        return;
    }
    let end = at.saturating_add(len);
    let first = kept.range(..at).next_back().filter(|(base, r)| *base + r.0 > at);
    let mut hidden = 0;
    for (&base, &(bytes, _)) in first.into_iter().chain(kept.range(at..end)) {
        let (from, to) = (base.max(at), (base + bytes).min(end));
        WAITING.stage(shows_nothing(from, to - from), binds::Order::Next, None);
        hidden += to - from;
    }
    drop(kept);
    kept_hidden(KeptHidden::Texture, hidden);
}

pub fn on_card(at: usize, len: usize) -> bool {
    touches_card(at, len)
}

pub fn put(at: usize, data: &[u8]) -> bool {
    if data.is_empty() {
        return true;
    }
    if !holds(at, data.len()) {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), at as *mut u8, data.len()) };
    true
}

pub fn window_on_card(at: usize, len: usize) -> bool {
    let Some(um) = get() else {
        return false;
    };
    let state = um.state();
    state.pools.iter().flatten().any(|pool| {
        pool.vram
            && pool.cpu != 0
            && at >= pool.cpu
            && at.saturating_add(len) <= pool.cpu + pool.bytes as usize
    })
}

pub fn span(at: usize, len: usize) {
    let Some(um) = get() else {
        return;
    };
    let mut state = um.state();
    state.spans.insert(at, len);
    recover(&state, at, len);
    drop(state);
    tracing::debug!(
        at = format_args!("{at:#x}"),
        kb = len >> 10,
        "unified memory: a stretch of title addresses"
    );
}

pub fn span_gone(at: usize) -> Option<usize> {
    let um = get()?;
    let mut state = um.state();
    let len = state.spans.remove(&at)?;
    recover(&state, at, len);
    // The addresses may go to other memory now: the card stops reading the old pool's pages there first.
    let (cut, dead) = unkeep_card(&mut state, at, len);
    for &(at, len) in &cut {
        WAITING.stage(shows_nothing(at, len), binds::Order::Next, None);
        kept_hidden(KeptHidden::Released, len);
    }
    if !dead.is_empty() {
        WAITING.keep(binds::Order::Next, Box::new(DeferredPoolFree(dead)));
    }
    drop(state);
    crate::host_rt::release_range(at as u64, len as u64, crate::host_rt::Freed::Span);
    Some(len)
}

static UNSHOWN_REACHES: AtomicU64 = AtomicU64::new(0);
static OUTSIDE_REACHES: AtomicU64 = AtomicU64::new(0);
static CARD_BEHIND_REACHES: AtomicU64 = AtomicU64::new(0);

pub fn outside_reaches() -> u64 {
    OUTSIDE_REACHES.load(Ordering::Relaxed)
}

pub(crate) fn outside_window(at: u64, len: u64) -> bool {
    !inside(at as usize, len.max(1) as usize)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtualAllocShape {
    CommittedPage,
    CommitUnderPage,
    ReserveOnly,
    OtherProtection,
    NamedAddress,
    OtherKind,
    WindowRefused,
}

impl VirtualAllocShape {
    pub const COUNT: usize = 7;

    pub const ALL: [VirtualAllocShape; VirtualAllocShape::COUNT] = [
        VirtualAllocShape::CommittedPage,
        VirtualAllocShape::CommitUnderPage,
        VirtualAllocShape::ReserveOnly,
        VirtualAllocShape::OtherProtection,
        VirtualAllocShape::NamedAddress,
        VirtualAllocShape::OtherKind,
        VirtualAllocShape::WindowRefused,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VirtualAllocShape::CommittedPage => "a commit at or over a page, read-write",
            VirtualAllocShape::CommitUnderPage => "a commit under a page",
            VirtualAllocShape::ReserveOnly => "reserve-only",
            VirtualAllocShape::OtherProtection => "another protection",
            VirtualAllocShape::NamedAddress => "an address the title named",
            VirtualAllocShape::OtherKind => "another allocation type",
            VirtualAllocShape::WindowRefused => "the window refused",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

static VIRTUAL_ALLOC_CALLS: [AtomicU64; VirtualAllocShape::COUNT] =
    [const { AtomicU64::new(0) }; VirtualAllocShape::COUNT];
static OUTSIDE_ASKED_BLOCKS: [AtomicU64; VirtualAllocShape::COUNT] =
    [const { AtomicU64::new(0) }; VirtualAllocShape::COUNT];
static OUTSIDE_ASKED_BYTES: [AtomicU64; VirtualAllocShape::COUNT] =
    [const { AtomicU64::new(0) }; VirtualAllocShape::COUNT];
static OUTSIDE_LIVE_BLOCKS: [AtomicU64; VirtualAllocShape::COUNT] =
    [const { AtomicU64::new(0) }; VirtualAllocShape::COUNT];
static OUTSIDE_LIVE_BYTES: [AtomicU64; VirtualAllocShape::COUNT] =
    [const { AtomicU64::new(0) }; VirtualAllocShape::COUNT];

pub fn virtual_alloc_called(shape: VirtualAllocShape) {
    VIRTUAL_ALLOC_CALLS[shape.index()].fetch_add(1, Ordering::Relaxed);
}

static OUTSIDE_BLOCKS: Mutex<BTreeMap<usize, (usize, &'static str, VirtualAllocShape)>> =
    Mutex::new(BTreeMap::new());

pub fn outside_block(at: usize, len: usize, origin: &'static str, shape: VirtualAllocShape) {
    if at == 0 || inside(at, len) {
        return;
    }
    let mut blocks = OUTSIDE_BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((old_len, _, old_shape)) = blocks.insert(at, (len, origin, shape)) {
        OUTSIDE_LIVE_BLOCKS[old_shape.index()].fetch_sub(1, Ordering::Relaxed);
        OUTSIDE_LIVE_BYTES[old_shape.index()].fetch_sub(old_len as u64, Ordering::Relaxed);
    } else {
        OUTSIDE_ASKED_BLOCKS[shape.index()].fetch_add(1, Ordering::Relaxed);
        OUTSIDE_ASKED_BYTES[shape.index()].fetch_add(len as u64, Ordering::Relaxed);
    }
    OUTSIDE_LIVE_BLOCKS[shape.index()].fetch_add(1, Ordering::Relaxed);
    OUTSIDE_LIVE_BYTES[shape.index()].fetch_add(len as u64, Ordering::Relaxed);
}

pub fn outside_block_gone(at: usize) {
    let Some((len, _, shape)) =
        OUTSIDE_BLOCKS.lock().unwrap_or_else(|e| e.into_inner()).remove(&at)
    else {
        return;
    };
    OUTSIDE_LIVE_BLOCKS[shape.index()].fetch_sub(1, Ordering::Relaxed);
    OUTSIDE_LIVE_BYTES[shape.index()].fetch_sub(len as u64, Ordering::Relaxed);
}

pub fn virtual_alloc_report() -> String {
    let calls: u64 = VirtualAllocShape::ALL
        .iter()
        .map(|shape| VIRTUAL_ALLOC_CALLS[shape.index()].load(Ordering::Relaxed))
        .sum();
    let by_shape = VirtualAllocShape::ALL
        .iter()
        .filter_map(|shape| {
            let n = VIRTUAL_ALLOC_CALLS[shape.index()].load(Ordering::Relaxed);
            (n > 0).then(|| format!("{}: {n}", shape.label()))
        })
        .collect::<Vec<_>>()
        .join(", ");
    let head = if calls == 0 {
        "VirtualAlloc: no call".to_string()
    } else if calls == 1 {
        format!("VirtualAlloc: 1 call ({by_shape})")
    } else {
        format!("VirtualAlloc: {calls} calls ({by_shape})")
    };
    let mut parts: Vec<String> = Vec::new();
    for shape in VirtualAllocShape::ALL {
        let i = shape.index();
        let asked = OUTSIDE_ASKED_BLOCKS[i].load(Ordering::Relaxed);
        if asked == 0 {
            continue;
        }
        parts.push(format!(
            "{}: {asked} block{}, {} asked, {} now",
            shape.label(),
            if asked == 1 { "" } else { "s" },
            bytes_of(OUTSIDE_ASKED_BYTES[i].load(Ordering::Relaxed)),
            live(
                OUTSIDE_LIVE_BLOCKS[i].load(Ordering::Relaxed),
                OUTSIDE_LIVE_BYTES[i].load(Ordering::Relaxed),
            ),
        ));
    }
    let outside = if parts.is_empty() {
        "blocks outside the title's window: none".to_string()
    } else {
        format!("blocks outside the title's window: {}", parts.join("; "))
    };
    format!("{head}; {outside}")
}

static REPORTED: Mutex<Option<String>> = Mutex::new(None);

pub fn virtual_alloc_changed() -> Option<String> {
    let report = virtual_alloc_report();
    let mut last = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_deref() == Some(report.as_str()) {
        return None;
    }
    *last = Some(report.clone());
    Some(report)
}

fn live(blocks: u64, bytes: u64) -> String {
    format!("{blocks} block{} {}", if blocks == 1 { "" } else { "s" }, bytes_of(bytes))
}

fn bytes_of(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.1} KiB", n as f64 / (1u64 << 10) as f64)
    } else {
        format!("{n} B")
    }
}

fn outside_origin(at: usize) -> &'static str {
    OUTSIDE_BLOCKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .range(..=at)
        .next_back()
        .filter(|&(&base, &(len, _, _))| at < base.saturating_add(len))
        .map_or("not a host allocation the title made through us", |(_, &(_, origin, _))| origin)
}

pub fn unshown_reaches() -> u64 {
    UNSHOWN_REACHES.load(Ordering::Relaxed)
}

pub(crate) fn reach(what: &'static str, at: u64, len: u64) -> bool {
    // A retile reads its source now: bind what waits over it first.
    if what == "a retile's source" && at != 0 {
        flush_pending_reveals_overlapping(at as usize, len.max(1) as usize);
    }
    if at != 0 && crate::cpu_only::REGISTRY.touches(at as usize, len as usize) {
        crate::cpu_only::reached(what, at, len);
    }
    // The title's state first: a mapping stages its card entry before it publishes the shown bit.
    let title = at != 0 && holds(at as usize, len.max(1) as usize);
    if at == 0 || get().is_none() || (inside(at as usize, len.max(1) as usize) && card_shows(at as usize, len.max(1) as usize)) {
        return true;
    }
    let times = UNSHOWN_REACHES.fetch_add(1, Ordering::Relaxed) + 1;
    let inside = inside(at as usize, len.max(1) as usize);
    if !inside {
        let outside = OUTSIDE_REACHES.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::error!(
            what,
            at = format_args!("{at:#x}"),
            len = format_args!("{len:#x}"),
            window_end = format_args!("{:#x}", SPACE.1),
            from = outside_origin(at as usize),
            frame = crate::frame::current(),
            outside,
            "the card is given an address range past the title's window: nothing can be mapped for the card there"
        );
    } else if title {
        // Title memory shows every page and the card does not, and no entry waits that would show it.
        let behind = CARD_BEHIND_REACHES.fetch_add(1, Ordering::Relaxed) + 1;
        if behind <= 32 || behind.is_power_of_two() {
            tracing::error!(
                what,
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                frame = crate::frame::current(),
                behind,
                "the card is given an address range title memory shows but the card does not"
            );
        }
    } else if times.is_power_of_two() {
        // Title memory does not map it either: the card reads zero there until the title maps it and the range is retiled again.
        tracing::info!(
            what,
            at = format_args!("{at:#x}"),
            len = format_args!("{len:#x}"),
            frame = crate::frame::current(),
            times,
            "the card is given an address range title memory does not map (all of); it reads zero there"
        );
    }
    false
}

/// Only the views starting nearest below and above `at` are looked at: a walk of every view per retile took most of the drain thread's CPU under the state lock.
fn maps_hold(maps: &str, at: usize, perms: &str) -> bool {
    maps.lines().any(|line| {
        let mut words = line.split_whitespace();
        let range = words.next().and_then(|r| r.split_once('-'));
        let parsed = range.and_then(|(lo, hi)| Some((usize::from_str_radix(lo, 16).ok()?, usize::from_str_radix(hi, 16).ok()?)));
        parsed.is_some_and(|(lo, hi)| lo <= at && at < hi) && words.next() == Some(perms)
    })
}

pub(crate) fn holds(at: usize, len: usize) -> bool {
    inside(at, len) && shown_pages(at, len).all(|shown| shown)
}

pub(crate) fn shown_page_counts(at: usize, len: usize) -> (usize, usize) {
    let first = at >> 16;
    let last = at.saturating_add(len.max(1)).saturating_add(K64 - 1) >> 16;
    let total = last.saturating_sub(first);
    let shown = (first.min(PAGES)..last.min(PAGES))
        .filter(|&page| pengvin_linux::mem::shown_any(page << 16, K64))
        .count();
    (shown, total)
}

/// A span crossing pools can still be used directly when its whole GPU mirror exists.
pub(crate) fn touches_card(at: usize, len: usize) -> bool {
    placed(at, len).card != 0
}

fn covered(state: &State, start: usize, end: usize) -> bool {
    if start < SPACE.0 || end > SPACE.1 || state.views.is_empty() {
        return false;
    }
    let mut at = start;
    while at < end {
        match state.spans.range(..=at).next_back() {
            Some((&base, &len)) if at < base + len => at = base + len,
            _ => return false,
        }
    }
    true
}

pub fn refuse() {
    let Some(um) = get() else {
        return;
    };
    let mut state = um.state();
    REFUSED.store(true, Ordering::Release);
    if !state.refused {
        state.refused = true;
        tracing::warn!(
            "unified memory: title memory the driver could not back; what is asked for from here on is shown to the card as zeros"
        );
    }
}

#[cfg(test)]
mod asked_tests {
    use super::Requested;

    #[test]
    fn a_range_says_how_it_was_asked_only_when_all_of_it_was_asked_one_way() {
        let mut asked = Requested::default();
        asked.ask(0x10_0000, 0x4_0000, true, false);
        assert_eq!(asked.at(0x10_0000, 0x1_0000), Some(true));
        assert_eq!(asked.at(0x13_0000, 0x1_0000), Some(true), "the last page of the range");
        assert_eq!(asked.at(0x14_0000, 0x1_0000), None, "past the range nothing was asked");
        assert_eq!(asked.at(0x0f_8000, 0x1_0000), None, "a page that starts before the range");
        asked.ask(0x14_0000, 0x1_0000, true, true);
        assert_eq!(asked.at(0x13_8000, 0x1_0000), Some(true), "two ranges asked alike join");
        asked.ask(0x15_0000, 0x1_0000, false, false);
        assert_eq!(asked.at(0x14_8000, 0x1_0000), None, "a page across both ways");
        assert_eq!(asked.at(0x15_0000, 0x1_0000), Some(false));
    }

    #[test]
    fn a_later_ask_over_part_of_a_range_replaces_only_that_part() {
        let mut asked = Requested::default();
        asked.ask(0x100_0000, 0x10_0000, false, false);
        asked.ask(0x104_0000, 0x2_0000, true, false);
        assert_eq!(asked.at(0x100_0000, 0x1_0000), Some(false));
        assert_eq!(asked.at(0x104_0000, 0x1_0000), Some(true));
        assert_eq!(asked.at(0x105_0000, 0x1_0000), Some(true));
        assert_eq!(asked.at(0x106_0000, 0x1_0000), Some(false), "the placeholder's rest keeps its ask");
        assert_eq!(asked.at(0x10f_0000, 0x1_0000), Some(false));
        asked.ask(0x100_0000, 0x10_0000, true, false);
        assert_eq!(asked.at(0x106_0000, 0x1_0000), Some(true));
        assert_eq!(asked.0.len(), 1, "the parts it covered are gone");
    }

    #[test]
    fn only_what_was_last_asked_write_combined_is_combined() {
        let mut asked = Requested::default();
        asked.ask(0x100_0000, 0x10_0000, false, false);
        asked.ask(0x104_0000, 0x2_0000, true, false);
        asked.ask(0x200_0000, 0x1_0000, true, false);
        asked.ask(0x200_0000, 0x1_0000, false, false);
        assert_eq!(asked.combined(), [(0x104_0000, 0x106_0000)]);
    }

    #[test]
    fn graphics_heap_ranges_track_commits_and_partial_replacements() {
        let mut asked = Requested::default();
        asked.ask(0x4000_0000, 0x40_0000, false, false);
        asked.ask(0x4010_0000, 0x20_0000, true, true);
        assert_eq!(asked.heap(), [(0x4010_0000, 0x4030_0000)]);
        assert_eq!(asked.combined(), [(0x4010_0000, 0x4030_0000)]);
        assert_eq!(asked.at(0x4010_0000, 0x10_0000), Some(true));
        asked.ask(0x4018_0000, 0x08_0000, false, false);
        assert_eq!(
            asked.heap(),
            [(0x4010_0000, 0x4018_0000), (0x4020_0000, 0x4030_0000)]
        );
        assert_eq!(
            asked.combined(),
            [(0x4010_0000, 0x4018_0000), (0x4020_0000, 0x4030_0000)]
        );
        asked.ask(0x5000_0000, 0x10_0000, false, true);
        assert_eq!(
            asked.heap(),
            [
                (0x4010_0000, 0x4018_0000),
                (0x4020_0000, 0x4030_0000),
                (0x5000_0000, 0x5010_0000),
            ]
        );
        assert_eq!(asked.at(0x5000_0000, 0x10_0000), Some(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pool_pages_under_an_address_are_those_of_the_view_over_it() {
        let views = BTreeMap::from([(0x10_0000usize, (0x2_0000usize, 3u32, 0x40_0000u64)), (0x20_0000, (0x1_0000, 5, 0))]);
        assert_eq!(pages_in(&views, 0x10_0000), Some((3, 0x40_0000)));
        assert_eq!(pages_in(&views, 0x11_0100), Some((3, 0x41_0100)), "the byte of the pool under it");
        assert_eq!(pages_in(&views, 0x12_0000), None, "past the end of the view before it");
        assert_eq!(pages_in(&views, 0xf_ffff), None, "below every view");
        assert_eq!(pages_in(&views, 0x20_ffff), Some((5, 0xffff)));
        assert_eq!(pages_in(&BTreeMap::new(), 0x10_0000), None);
    }

    #[test]
    fn the_views_by_pool_follow_every_insert_and_remove() {
        let mut views = Views::default();
        views.insert(0x10_0000, (0x4_0000, 3, 0));
        views.insert(0x20_0000, (0x4_0000, 4, 0));
        views.insert(0x30_0000, (0x1_0000, 3, 0x1_0000));
        views.insert(0x1_0000_0000, (SHORT + 0x10_0000, 3, 0));
        views.insert(0x30_0000, (0x1_0000, 4, 0));
        let over = |views: &Views, pool, from, to| {
            let mut got: Vec<_> = views.over(pool, from, to).map(|(at, ..)| at).collect();
            got.sort();
            got
        };
        assert_eq!(
            over(&views, 3, 0x1_0000, 0x2_0000),
            vec![0x10_0000, 0x1_0000_0000]
        );
        assert_eq!(
            over(&views, 3, SHORT as u64, SHORT as u64 + 1),
            vec![0x1_0000_0000]
        );
        assert_eq!(over(&views, 4, 0, 0x1000), vec![0x20_0000, 0x30_0000]);
        assert_eq!(over(&views, 4, 0x4_0000, 0x5_0000), Vec::<usize>::new());
        assert_eq!(views.remove(&0x10_0000), Some((0x4_0000, 3, 0)));
        assert_eq!(
            views.remove(&0x1_0000_0000),
            Some((SHORT + 0x10_0000, 3, 0))
        );
        assert!(
            !views.by_pool.contains_key(&3),
            "an empty pool leaves the index"
        );
        assert_eq!(views.remove(&0x10_0000), None);
        assert_eq!(views.len(), 2);
    }

    #[test]
    fn a_rewrite_reaches_every_view_of_the_same_pool_bytes() {
        let mut views = Views::default();
        views.insert(0x10_0000, (0x4_0000, 3, 0));
        views.insert(0x6_0010_0000, (0x4_0000, 3, 0));
        views.insert(0x50_0000, (0x2_0000, 3, 0x2_0000));
        views.insert(0x20_0000, (0x4_0000, 4, 0));
        let mut got = all_views(&views, 0x11_0000, 0x2_0000);
        got.sort();
        assert_eq!(
            got,
            vec![(0x11_0000, 0x2_0000), (0x50_0000, 0x1_0000), (0x6_0011_0000, 0x2_0000)],
            "the range's own view, the alias, and the part the third view shows"
        );
        let mut back = all_views(&views, 0x6_0011_0000, 0x2_0000);
        back.sort();
        assert_eq!(back, got);
        assert_eq!(all_views(&views, 0x30_0000, 0x1000), vec![(0x30_0000, 0x1000)]);
        let mut edge = all_views(&views, 0x23_f000, 0x2000);
        edge.sort();
        assert_eq!(edge, vec![(0x23_f000, 0x1000), (0x24_0000, 0x1000)]);
    }

    #[test]
    fn a_queue_point_binds_what_a_mapping_thread_staged_to_bind_at_once() {
        let waiting = binds::Pending::new();
        let at = SPACE.1 - 3 * K64;
        let entry = shows((0, 0x7a00_0000), 0, at, K64, binds::Shadow::Follows);
        let order = stage_now_in(&waiting, [entry]);

        let mut bound_ranges: Vec<(u64, u64)> = Vec::new();
        let is_bound = |ranges: &[(u64, u64)], a: u64, b: u64| {
            ranges.iter().any(|&(s, e)| s <= a && e >= b)
        };
        assert!(
            waiting.will_show(at as u64, (at + K64) as u64, |a, b| is_bound(&bound_ranges, a, b)),
            "a staged map reads as shown"
        );
        assert!(bound_ranges.is_empty(), "and is not bound yet");

        let mut driver_calls = 0usize;
        assert_eq!(
            flush_waiting_in(
                &waiting,
                None,
                |_| true,
                |batch, _| {
                    driver_calls += batch.len();
                    Ok(())
                },
                |batch| {
                    for b in batch {
                        bound_ranges.push((b.at, b.at + b.len));
                    }
                },
            ),
            0
        );
        assert_eq!(driver_calls, 1, "the queue point bound it through the driver");
        assert!(is_bound(&bound_ranges, at as u64, (at + K64) as u64), "the queue point marked it bound");
        assert!(
            bind_staged_in(
                &waiting,
                order,
                Vec::new(),
                |batch, _| {
                    driver_calls += batch.len();
                    Ok(())
                },
                |batch| {
                    for b in batch {
                        bound_ranges.push((b.at, b.at + b.len));
                    }
                },
            ),
            "the thread's own bind finds nothing left: success"
        );
        assert_eq!(driver_calls, 1, "the thread's own bind makes no second driver call");
    }

    /// ABI 2's entry, as `radv_um.h` pins it with a static assert.
    #[test]
    fn a_bind_entry_is_forty_bytes_laid_out_as_the_driver_reads_it() {
        use crate::vk::ffi::VkUnifiedMemoryBindPENGVIN as Entry;
        use std::mem::{align_of, offset_of, size_of};
        assert_eq!((size_of::<Entry>(), align_of::<Entry>()), (40, 8));
        let offsets = [
            offset_of!(Entry, address),
            offset_of!(Entry, size),
            offset_of!(Entry, pool),
            offset_of!(Entry, offset),
            offset_of!(Entry, flags),
            offset_of!(Entry, _pad),
        ];
        assert_eq!(offsets, [0, 8, 16, 24, 32, 36]);
    }

    const PAGE: usize = 4096;
    const MEM_WRITE_WATCH: mem::VIRTUAL_ALLOCATION_TYPE = 0x0020_0000;

    fn reserve_watched(bytes: usize) -> usize {
        reserve(bytes, MEM_WRITE_WATCH)
    }

    fn reserve(bytes: usize, watch: mem::VIRTUAL_ALLOCATION_TYPE) -> usize {
        use mem::GetCurrentProcess;
        let mut requirements = mem::MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: SPACE.0 as *mut c_void,
            HighestEndingAddress: (0xE000_0000usize - 1) as *mut c_void,
            Alignment: CELL,
        };
        let mut parameter = mem::MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = mem::MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        let kind = mem::MEM_RESERVE | mem::MEM_COMMIT | watch;
        let at = unsafe { mem::VirtualAlloc2(GetCurrentProcess(), std::ptr::null_mut(), bytes, kind, mem::PAGE_READWRITE, &mut parameter, 1) };
        assert!(!at.is_null(), "{}", std::io::Error::last_os_error());
        at as usize
    }

    fn written(at: usize, bytes: usize) -> Vec<usize> {
        let mut pages = vec![std::ptr::null_mut(); bytes / PAGE];
        let (mut count, mut granularity) = (pages.len(), 0u32);
        let failed = unsafe { mem::GetWriteWatch(0, at as *const c_void, bytes, pages.as_mut_ptr(), &mut count, &mut granularity) };
        assert_eq!(failed, 0, "{}", std::io::Error::last_os_error());
        pages[..count].iter().map(|&p| p as usize - at).collect()
    }

    fn reset(at: usize, bytes: usize) {
        assert_eq!(unsafe { mem::ResetWriteWatch(at as *const c_void, bytes) }, 0);
    }

    fn write(at: usize, offsets: &[usize], value: u8) {
        for &o in offsets {
            unsafe { std::ptr::write_volatile((at + o) as *mut u8, value) };
        }
    }

    fn kernel_prot(at: usize) -> String {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        for line in maps.lines() {
            let mut parts = line.split_whitespace();
            let (start, end) = parts.next().unwrap().split_once('-').unwrap();
            let (start, end) = (usize::from_str_radix(start, 16).unwrap(), usize::from_str_radix(end, 16).unwrap());
            if (start..end).contains(&at) {
                return parts.next().unwrap().to_owned();
            }
        }
        panic!("{at:#x} is not mapped")
    }

    fn queried(at: usize) -> (u32, u32, usize) {
        let mut m = mem::MEMORY_BASIC_INFORMATION::default();
        assert_ne!(unsafe { mem::VirtualQuery(at as *const c_void, &mut m, size_of_val(&m)) }, 0, "query {at:#x}");
        (m.State, m.Protect, m.AllocationBase as usize)
    }

    #[test]
    fn write_watch_sees_writes_to_a_plain_reservation() {
        let bytes = CELL;
        let offsets = [0, 3 * PAGE + 5, GRAIN as usize + PAGE, bytes - 1];
        let expected: Vec<usize> = offsets.iter().map(|o| o / PAGE * PAGE).collect();
        let at = reserve_watched(bytes);
        reset(at, bytes);
        write(at, &offsets, 2);
        assert_eq!(written(at, bytes), expected);
        unsafe { mem::VirtualFree(at as *mut c_void, 0, mem::MEM_RELEASE) };
    }

    fn watch_readout(at: usize, bytes: usize) -> String {
        use pengvin_linux::mem::dirty;
        let listed = match dirty::written(at, bytes, false, usize::MAX) {
            Ok(found) => format!("{} pages listed, {} blind", found.pages.len(), found.blind),
            Err(why) => format!("listing refused: {why}"),
        };
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        let over: Vec<&str> = maps
            .lines()
            .filter(|line| {
                let span = line.split_whitespace().next().and_then(|span| span.split_once('-'));
                let span = span.and_then(|(lo, hi)| Some((usize::from_str_radix(lo, 16).ok()?, usize::from_str_radix(hi, 16).ok()?)));
                span.is_some_and(|(lo, hi)| lo < at + bytes && hi > at)
            })
            .collect();
        let shown = over.iter().take(16).copied().collect::<Vec<_>>().join("\n");
        format!(
            "method(at)={:?} method(at+GRAIN)={:?}; {listed}; mprotect refused {} resets ({:?}); {} mappings over [{at:#x}, {:#x}):\n{shown}",
            dirty::method(at),
            dirty::method(at + GRAIN as usize),
            dirty::unprotected(),
            dirty::unprotected_why(),
            over.len(),
            at + bytes,
        )
    }

    fn blind(at: usize, bytes: usize) -> usize {
        pengvin_linux::mem::dirty::written(at, bytes, false, usize::MAX).map_or(usize::MAX, |found| found.blind)
    }

    fn state_with_dead_pool_view(at: usize, len: usize) -> Mutex<State> {
        let mut views = Views::default();
        views.insert(at, (len, 0, 0));
        let pool = Pool {
            origin: Origin::Images,
            vram: false,
            paged: true,
            in_driver_heap: false,
            memory: 0xdead_beef,
            window: 0,
            cpu: 0,
            bytes: len as u64,
            views: 1,
            dead: true,
            places: Vec::new(),
            want_card: false,
            pages: pages_of(len as u64, false),
        };
        Mutex::new(State {
            pools: vec![Some(pool)],
            views,
            spans: BTreeMap::new(),
            refused: false,
            seq: 0,
            changed: VecDeque::new(),
            kept: BTreeMap::new(),
        })
    }

    #[test]
    fn hide_image_pages_commits_forget_and_pool_free_only_when_hide_as_succeeds() {
        let waiting = binds::Pending::new();
        let at = 0x1_0000_0000usize;
        let len = K64;
        let state = state_with_dead_pool_view(at, len);

        let mut freed = 0usize;
        let mut hide_calls = 0usize;
        let ok = hide_image_pages_with(
            &state,
            &waiting,
            at,
            len,
            |_, _| {
                hide_calls += 1;
                false
            },
            |_| panic!("no bind when the CPU's part was not taken back"),
            |_| freed += 1,
        );
        assert!(!ok);
        assert_eq!(hide_calls, 1);
        assert_eq!(freed, 0);
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.views.get(&at), Some(&(len, 0, 0)));
            let pool = guard.pools[0].as_ref().expect("dead pool must remain pinned");
            assert_eq!(pool.views, 1);
        }

        let mut seen = Vec::new();
        let ok = hide_image_pages_with(
            &state,
            &waiting,
            at,
            len,
            |_, _| {
                hide_calls += 1;
                true
            },
            |order| bind_recorded(&waiting, order, &mut seen, true),
            |_| freed += 1,
        );
        assert!(ok);
        assert_eq!(hide_calls, 2);
        assert_eq!(freed, 1);
        assert_eq!(seen, vec![shows_nothing(at, len)]);
        {
            let guard = state.lock().unwrap();
            assert!(guard.views.get(&at).is_none());
            assert!(guard.pools[0].is_none());
        }

        let ok = hide_image_pages_with(
            &state,
            &waiting,
            at,
            len,
            |_, _| {
                hide_calls += 1;
                false
            },
            |_| panic!("no bind without a view"),
            |_| freed += 1,
        );
        assert!(ok);
        assert_eq!(hide_calls, 2);
        assert_eq!(freed, 1);
    }

    fn bind_recorded(waiting: &binds::Pending, order: binds::Order, seen: &mut Vec<binds::Bind>, ok: bool) -> bool {
        let done = waiting.flush(
            None,
            |o| o == order,
            binds::Effect::Now,
            |batch, _| {
                seen.extend_from_slice(batch);
                if ok { Ok(()) } else { Err((0, -2)) }
            },
            |_| {},
        );
        if done.is_err() {
            let again = waiting.flush(None, |o| o == order, binds::Effect::Now, |_, _| Ok(()), |_| {});
            assert!(again.is_ok());
        }
        done.is_ok()
    }

    #[test]
    fn flush_and_snapshot_title_pages_orders_concurrent_stages_under_the_queue_lock() {
        use std::collections::HashSet;
        use std::sync::Arc;

        let page = |at: usize, k: usize| binds::Bind {
            at: at as u64,
            len: K64 as u64,
            source: binds::Source::Pages {
                name: binds::Name::Pool(1),
                offset: (k * K64) as u64,
                shadow: binds::Shadow::Follows,
            },
        };
        let queue = Arc::new(binds::Pending::new());
        let views = Arc::new(Mutex::new({
            let mut v = Views {
                tracked: true,
                ..Default::default()
            };
            v.physical.new_pool(1);
            v
        }));
        let bound_pages = Arc::new(Mutex::new(HashSet::<u64>::new()));
        let record = |set: &Mutex<HashSet<u64>>, batch: &[binds::Bind]| {
            let mut set = set.lock().unwrap();
            for b in batch {
                set.extend((b.at..b.end()).step_by(K64));
            }
        };

        const WRITES: usize = 64;
        let (q, v) = (queue.clone(), views.clone());
        let writer = std::thread::spawn(move || {
            for i in 0..WRITES {
                let va = 0x1000_0000 + i * K64;
                {
                    let mut v = v.lock().unwrap();
                    v.insert(va, (K64, 1, (i * K64) as u64));
                    q.stage(page(va, i), binds::Order::Next, None);
                }
                std::thread::yield_now();
            }
        });
        const LISTED: usize = 32;
        let (q, v, b) = (queue.clone(), views.clone(), bound_pages.clone());
        let lister = std::thread::spawn(move || {
            for i in 0..LISTED {
                let va = 0x2000_0000 + i * K64;
                let order = binds::Order::List(1 + i as u64);
                {
                    let mut v = v.lock().unwrap();
                    v.insert(va, (K64, 1, ((WRITES + i) * K64) as u64));
                    q.stage(page(va, WRITES + i), order, None);
                }
                std::thread::yield_now();
                q.flush(None, |o| o == order, binds::Effect::Now, |batch, _| { record(&b, batch); Ok(()) }, |_| {})
                    .expect("the list's own bind");
            }
        });
        let q = queue.clone();
        let keeper = std::thread::spawn(move || {
            for i in 0..32usize {
                q.keep(binds::Order::Next, Box::new(i));
            }
        });

        let (mut prev_res, mut prev_phys, mut last_epoch) = (0u64, 0u64, 0u64);
        let mut staged_late = false;
        loop {
            let done = writer.is_finished() && lister.is_finished();
            let delta = flush_and_snapshot_views(
                &queue,
                || {
                    queue
                        .flush(None, |o| o == binds::Order::Next, binds::Effect::Now, |batch, _| {
                            record(&bound_pages, batch);
                            Ok(())
                        }, |_| {})?;
                    // A map staged between the flush and the read: the snapshot has to flush again.
                    if !std::mem::replace(&mut staged_late, true) {
                        let (va, k) = (0x3000_0000, WRITES + LISTED);
                        let mut v = views.lock().unwrap();
                        v.insert(va, (K64, 1, (k * K64) as u64));
                        queue.stage(page(va, k), binds::Order::Next, None);
                    }
                    Ok(())
                },
                |visit| visit(&views.lock().unwrap()),
                prev_res,
                prev_phys,
            )
            .expect("no bind fails here");
            let (rv, _rd, pv, pd, epoch) = delta.into_parts();
            assert!(epoch >= last_epoch, "the count of binds told only grows");
            last_epoch = epoch;
            let bound_now = bound_pages.lock().unwrap();
            for (region, maybe_runs) in pd {
                for &page_in_region in maybe_runs.iter().flat_map(|runs| runs.keys()) {
                    let va = ((region * crate::title_memory::physical::PAGES + page_in_region)
                        << crate::title_memory::physical::PAGE_BITS) as u64;
                    assert!(bound_now.contains(&va), "snapshot saw {va:#x} before the card was told");
                }
            }
            drop(bound_now);
            (prev_res, prev_phys) = (rv, pv);
            if done {
                break;
            }
        }
        writer.join().unwrap();
        lister.join().unwrap();
        keeper.join().unwrap();
        assert_eq!(bound_pages.lock().unwrap().len(), WRITES + LISTED + 1);
        assert!(last_epoch >= 1);
    }

    #[test]
    fn a_failed_bind_ends_the_snapshot_with_its_error() {
        let queue = binds::Pending::new();
        let views = Mutex::new(Views {
            tracked: true,
            ..Default::default()
        });
        queue.stage(
            binds::Bind { at: 0x1000_0000, len: K64 as u64, source: binds::Source::Nothing },
            binds::Order::Next,
            None,
        );
        let mut tries = 0;
        let out = flush_and_snapshot_views(
            &queue,
            || {
                tries += 1;
                queue.flush(None, |o| o == binds::Order::Next, binds::Effect::Now, |_, _| Err((0, -4)), |_| {}).map(drop)
            },
            |visit| visit(&views.lock().unwrap()),
            0,
            0,
        );
        let failed = out.err().expect("a bind that keeps failing gives no delta");
        assert_eq!((failed.result, tries), (-4, 1), "the first failure ends it");
        assert!(queue.settled().is_none(), "the entry waits again for the next queue point");
    }

    fn state_with_two_image_pools(bytes: u64) -> Mutex<State> {
        let make = |mem: u64, win: usize| Pool {
            origin: Origin::Images,
            vram: true,
            paged: true,
            in_driver_heap: false,
            memory: mem,
            window: win,
            cpu: win,
            bytes,
            views: 0,
            dead: false,
            places: Vec::new(),
            want_card: true,
            pages: pages_of(bytes, true),
        };
        Mutex::new(State {
            pools: vec![Some(make(0x1111, 0x1000_0000)), Some(make(0x2222, 0x2000_0000))],
            views: Views::default(),
            spans: BTreeMap::new(),
            refused: false,
            seq: 0,
            changed: VecDeque::new(),
            kept: BTreeMap::new(),
        })
    }

    #[test]
    fn show_image_pages_batch_binds_every_run_in_one_call() {
        let waiting = binds::Pending::new();
        let state = state_with_two_image_pools(4 * K64 as u64);
        let entries = [
            ImagePageMap { id: 0, offset: 0, len: K64, at: 0x1_0000_0000, cpu: false },
            ImagePageMap { id: 1, offset: K64 as u64, len: 2 * K64, at: 0x1_0001_0000, cpu: false },
            ImagePageMap { id: 0, offset: 2 * K64 as u64, len: K64, at: 0x1_0003_0000, cpu: true },
        ];
        let mut shown_calls = Vec::new();
        let mut seen = Vec::new();
        let mut binds = 0;
        let res = show_image_pages_batch_with(
            &state,
            &waiting,
            &entries,
            |from, offset, len, at, prot| {
                shown_calls.push((from, offset, len, at, prot));
                true
            },
            |_, _, _| panic!("unexpected rollback hide_as"),
            |order| {
                binds += 1;
                bind_recorded(&waiting, order, &mut seen, true)
            },
            |_| panic!("unexpected free_pool"),
        );
        assert_eq!(res, Ok(()));
        assert_eq!(
            shown_calls,
            vec![
                ((0x1111, 0x1000_0000), 0, K64, 0x1_0000_0000, 0),
                ((0x2222, 0x2000_0000), K64 as u64, 2 * K64, 0x1_0001_0000, 0),
                ((0x1111, 0x1000_0000), 2 * K64 as u64, K64, 0x1_0003_0000, READ_WRITE),
            ],
            "every run is a row of the table, the CPU's access only where it asked"
        );
        let zero = |name, offset| binds::Source::Pages { name, offset, shadow: binds::Shadow::Zero };
        let pool = |window| binds::Name::Pool(window);
        assert_eq!(binds, 1);
        assert_eq!(
            seen,
            vec![
                binds::Bind { at: 0x1_0000_0000, len: K64 as u64, source: zero(pool(0x1000_0000), 0) },
                binds::Bind { at: 0x1_0001_0000, len: 2 * K64 as u64, source: zero(pool(0x2000_0000), K64 as u64) },
                binds::Bind { at: 0x1_0003_0000, len: K64 as u64, source: zero(pool(0x1000_0000), 2 * K64 as u64) },
            ],
            "one bind, every run, the shadow reading zero"
        );

        let guard = state.lock().unwrap();
        assert_eq!(guard.pools[0].as_ref().unwrap().views, 2);
        assert_eq!(guard.pools[1].as_ref().unwrap().views, 1);
        assert_eq!(guard.views.get(&0x1_0000_0000), Some(&(K64, 0, 0)));
        assert_eq!(guard.views.get(&0x1_0001_0000), Some(&(2 * K64, 1, K64 as u64)));
        assert_eq!(guard.views.get(&0x1_0003_0000), Some(&(K64, 0, 2 * K64 as u64)));
    }

    #[test]
    fn show_image_pages_batch_validation_rollback_and_bind_failures() {
        let waiting = binds::Pending::new();
        let state = state_with_two_image_pools(2 * K64 as u64);

        let oob = [
            ImagePageMap { id: 0, offset: 0, len: K64, at: 0x1_0000_0000, cpu: true },
            ImagePageMap { id: 1, offset: 2 * K64 as u64, len: K64, at: 0x1_0001_0000, cpu: true },
        ];
        let res = show_image_pages_batch_with(
            &state,
            &waiting,
            &oob,
            |_, _, _, _, _| panic!("must not call show_as after validation failure"),
            |_, _, _| panic!("must not call hide_as"),
            |_| panic!("must not bind"),
            |_| panic!("must not free pool"),
        );
        assert_eq!(res, Err(Vec::new()));
        assert_eq!(state.lock().unwrap().pools[0].as_ref().unwrap().views, 0);

        let entries = [
            ImagePageMap { id: 0, offset: 0, len: K64, at: 0x1_0000_0000, cpu: true },
            ImagePageMap { id: 1, offset: 0, len: K64, at: 0x1_0001_0000, cpu: true },
            ImagePageMap { id: 0, offset: K64 as u64, len: K64, at: 0x1_0002_0000, cpu: true },
            ImagePageMap { id: 1, offset: K64 as u64, len: K64, at: 0x1_0003_0000, cpu: true },
        ];
        let mut hide_calls = Vec::new();
        let res = show_image_pages_batch_with(
            &state,
            &waiting,
            &entries,
            |_, _, _, at, _| at != 0x1_0002_0000,
            |at, len, prot| {
                assert_eq!(prot, 0);
                hide_calls.push((at, len));
                at != 0x1_0000_0000
            },
            |_| panic!("must not bind after the CPU's part failed"),
            |_| {},
        );
        assert_eq!(res, Err(vec![0, 2]));
        assert_eq!(hide_calls, vec![(0x1_0000_0000, K64), (0x1_0001_0000, K64)]);
        {
            let guard = state.lock().unwrap();
            assert_eq!(guard.pools[0].as_ref().unwrap().views, 1, "entry 0 keeps pool 0 pinned");
            assert_eq!(guard.pools[1].as_ref().unwrap().views, 0, "taken-back entry 1 & untouched 3 unpinned");
            assert!(guard.views.is_empty());
        }

        let state2 = state_with_two_image_pools(2 * K64 as u64);
        let two = [
            ImagePageMap { id: 0, offset: 0, len: K64, at: 0x1_0000_0000, cpu: false },
            ImagePageMap { id: 1, offset: 0, len: K64, at: 0x1_0001_0000, cpu: false },
        ];
        let mut seen = Vec::new();
        let res = show_image_pages_batch_with(
            &state2,
            &waiting,
            &two,
            |_, _, _, _, prot| prot == 0,
            |_, _, _| panic!("must not hide_as on a failed bind"),
            |order| bind_recorded(&waiting, order, &mut seen, false),
            |_| panic!("must not free pinned pools"),
        );
        assert_eq!(res, Ok(()));
        assert_eq!(seen.len(), 2, "both runs were in the one failed bind");
        {
            let guard = state2.lock().unwrap();
            assert_eq!(guard.pools[0].as_ref().unwrap().views, 1);
            assert_eq!(guard.pools[1].as_ref().unwrap().views, 1);
            assert_eq!(guard.views.len(), 2);
        }
    }

    fn pool_of(bytes: u64, dead: bool) -> Pool {
        Pool {
            origin: Origin::TitlePages,
            vram: false,
            paged: true,
            in_driver_heap: false,
            memory: 0,
            window: 0,
            cpu: 0,
            bytes,
            views: 0,
            dead,
            places: Vec::new(),
            want_card: false,
            pages: pages_of(bytes, false),
        }
    }

    fn heap_state(at: usize, half: usize) -> Mutex<State> {
        let mut views = Views::default();
        views.insert(at, (half, 0, 0));
        views.insert(at + half, (half, 1, 0));
        let mut pools = vec![Some(pool_of(half as u64, false)), Some(pool_of(half as u64, false))];
        for pool in pools.iter_mut().flatten() {
            pool.views = 1;
        }
        Mutex::new(State {
            pools,
            views,
            spans: BTreeMap::new(),
            refused: false,
            seq: 0,
            changed: VecDeque::new(),
            kept: BTreeMap::new(),
        })
    }

    /// #2002: a page-mapping copy's hide the card keeps must keep its pool alive, or the pool is freed
    /// (or its free refused by the driver) while the card's page table still points into it.
    #[test]
    fn a_hide_the_card_keeps_pins_its_pool_until_its_last_part_is_shown_again() {
        let at = 0x7_4000_0000;
        let state = heap_state(at, 8 * MIB);
        let mut state = state.lock().unwrap();
        let (_, dead) = forget_pieces(&mut state, at, 4 * MIB, Some(&mut Vec::new()));
        assert!(dead.is_empty());
        let mut removed = Vec::new();
        let _ = forget_pieces(&mut state, at + 4 * MIB, 4 * MIB, Some(&mut removed));
        assert_eq!(removed, vec![(at + 4 * MIB, 4 * MIB, 0)]);
        card_kept(&mut state, &removed);
        assert_eq!(state.pools[0].as_ref().unwrap().views, 1, "the kept range holds the pool");
        state.pools[0].as_mut().unwrap().dead = true;

        let (cut, dead) = unkeep_card(&mut state, at + 5 * MIB, MIB);
        assert_eq!(cut, vec![(at + 5 * MIB, MIB)]);
        assert!(dead.is_empty(), "the two sides left kept still hold the pool");
        assert_eq!(state.pools[0].as_ref().unwrap().views, 2);

        let (_, dead) = unkeep_card(&mut state, at + 4 * MIB, MIB);
        assert!(dead.is_empty());
        let (cut, dead) = unkeep_card(&mut state, at, 8 * MIB);
        assert_eq!(cut, vec![(at + 6 * MIB, 2 * MIB)]);
        assert_eq!(dead.len(), 1, "the last kept part gone, the dead pool is the caller's to free");
        assert!(state.pools[0].is_none());
        assert!(card_kept_at().range(at..at + 8 * MIB).next().is_none());
    }

    const HEAP: usize = 0xa00_0000;
    const MIB: usize = 1 << 20;

    #[test]
    fn a_redirect_pins_its_pools_refuses_overlap_and_restores_once() {
        let state = heap_state(HEAP, 8 * MIB);
        let mut freed = 0;
        let mut shows = 0;
        assert!(map_gpu_only_keep_cpu_with(&state, 7, 0, 10 * MIB, HEAP, || { shows += 1; true }, |_| freed += 1));
        {
            let s = state.lock().unwrap();
            let kept = &s.kept[&HEAP];
            assert!(kept.shown && !kept.broken);
            assert_eq!((kept.len, kept.memory, kept.offset, kept.pools.as_slice()), (10 * MIB, 7, 0, &[0, 1][..]));
            assert_eq!(s.pools[0].as_ref().unwrap().views, 2);
            assert_eq!(s.pools[1].as_ref().unwrap().views, 2);
            assert_eq!(s.views.get(&HEAP), Some(&(8 * MIB, 0, 0)));
        }
        assert!(!map_gpu_only_keep_cpu_with(&state, 7, 0, K64, HEAP + 10 * MIB - K64, || { shows += 1; true }, |_| freed += 1));
        assert_eq!(shows, 1);
        let mut gives = 0;
        assert!(!restore_gpu_identity_with(&state, HEAP, 8 * MIB, || { gives += 1; true }, |_| freed += 1));
        assert!(!restore_gpu_identity_with(&state, HEAP + K64, 10 * MIB, || { gives += 1; true }, |_| freed += 1));
        assert_eq!(gives, 0);
        assert!(!restore_gpu_identity_with(&state, HEAP, 10 * MIB, || { gives += 1; false }, |_| freed += 1));
        assert_eq!(state.lock().unwrap().pools[0].as_ref().unwrap().views, 2);
        assert!(restore_gpu_identity_with(&state, HEAP, 10 * MIB, || { gives += 1; true }, |_| freed += 1));
        assert_eq!(gives, 2);
        {
            let s = state.lock().unwrap();
            assert!(s.kept.is_empty());
            assert_eq!(s.pools[0].as_ref().unwrap().views, 1);
            assert_eq!(s.pools[1].as_ref().unwrap().views, 1);
        }
        assert!(!restore_gpu_identity_with(&state, HEAP, 10 * MIB, || { gives += 1; true }, |_| freed += 1));
        assert_eq!((gives, freed), (2, 0));
    }

    #[test]
    fn a_refused_redirect_lets_go_of_its_pins_and_frees_a_pool_that_died_meanwhile() {
        let state = heap_state(HEAP, 8 * MIB);
        let mut freed = 0;
        let ok = map_gpu_only_keep_cpu_with(
            &state,
            7,
            0,
            8 * MIB,
            HEAP,
            || {
                let mut s = state.lock().unwrap();
                let _ = forget(&mut s, HEAP, 8 * MIB);
                s.pools[0].as_mut().unwrap().dead = true;
                assert_eq!(s.pools[0].as_ref().unwrap().views, 1, "the redirect's pin holds the pool");
                false
            },
            |_| freed += 1,
        );
        assert!(!ok);
        assert_eq!(freed, 1);
        let s = state.lock().unwrap();
        assert!(s.kept.is_empty());
        assert!(s.pools[0].is_none());
    }

    #[test]
    fn a_title_unmap_under_a_redirect_breaks_it_but_frees_nothing_until_restore() {
        let state = heap_state(HEAP, 8 * MIB);
        let mut freed = 0;
        assert!(map_gpu_only_keep_cpu_with(&state, 7, 0, 10 * MIB, HEAP, || true, |_| freed += 1));
        {
            let mut s = state.lock().unwrap();
            let _ = forget(&mut s, HEAP + 12 * MIB, K64);
            assert!(!s.kept[&HEAP].broken);
            let (_, dead) = forget(&mut s, HEAP + 2 * MIB, MIB);
            assert!(dead.is_empty());
            assert!(s.kept[&HEAP].broken);
            let (_, dead) = forget(&mut s, HEAP, 16 * MIB);
            assert!(dead.is_empty());
            s.pools[0].as_mut().unwrap().dead = true;
            assert_eq!(s.pools[0].as_ref().unwrap().views, 1);
        }
        assert!(restore_gpu_identity_with(&state, HEAP, 10 * MIB, || true, |_| freed += 1));
        assert_eq!(freed, 1);
        let s = state.lock().unwrap();
        assert!(s.pools[0].is_none());
        assert_eq!(s.pools[1].as_ref().unwrap().views, 0);
    }
}

#[cfg(test)]
mod provider_gate_tests {
    use super::*;

    const PATCHED_RADV: ProviderFacts = ProviderFacts {
        memory_waits_on_card: true,
        rect_lists_on_card: true,
        shows_device_memory: true,
    };
    const ARENA: ProviderFacts = ProviderFacts { shows_device_memory: false, ..PATCHED_RADV };

    fn memory_types(flags: &[u32]) -> crate::vk::ffi::VkPhysicalDeviceMemoryProperties {
        let mut memory: crate::vk::ffi::VkPhysicalDeviceMemoryProperties = unsafe { std::mem::zeroed() };
        memory.memoryTypeCount = flags.len() as u32;
        for (kind, &flags) in memory.memoryTypes.iter_mut().zip(flags) {
            kind.propertyFlags = flags;
        }
        memory
    }
}
