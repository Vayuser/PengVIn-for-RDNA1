use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

type Tsharp = [u32; 8];

const SLOT: u64 = 32;
const EVERY: Duration = Duration::from_secs(5);
const SHARDS: usize = 64;
const PEEK_SLOTS: usize = 2048;
const ZEROED_PER_SHARD_CAP: usize = (1 << 20) / SHARDS;
static READER: AtomicBool = AtomicBool::new(false);
/// Epoch bumped with `SeqCst` at the start of every compact ring drain BEFORE reading shard counters; each write of ours stamps its 2 KiB block with it after `bump_view_gen`,
/// so a block with no stamp `>= prev_epoch` is exact in the ring's CPU-cached `(dst, words)` and needs no PCIe WC readback.
static DRAIN_EPOCH: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(crate) fn begin_table_drain() -> u64 {
    DRAIN_EPOCH.fetch_add(1, Ordering::SeqCst) + 1
}

#[derive(Default)]
pub(crate) struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in chunks.by_ref() {
            let w = u64::from_ne_bytes(chunk.try_into().unwrap());
            h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        for &b in chunks.remainder() {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

/// A map hashed by `FastHasher` (a multiply-rotate over the key's words): for keys that are our own addresses, handles and ids, where SipHash's protection buys nothing.
pub(crate) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;
type FastSet<K> = HashSet<K, BuildHasherDefault<FastHasher>>;

#[repr(align(128))]
struct Padded<T>(T);

/// Maps a 32-byte slot address to one of `SHARDS` buckets: all 64 slots in an aligned 2 KiB block share a shard, so contiguous descriptor writes lock one shard per block.
#[inline]
fn slot_shard_index(at: u64) -> usize {
    let block = at >> 11;
    ((block ^ (block >> 6) ^ (block >> 12)) as usize) & (SHARDS - 1)
}

#[inline]
fn image_shard_index(id: u64) -> usize {
    (id as usize) & (SHARDS - 1)
}

#[inline]
fn handle_shard_index(handle: u64) -> usize {
    let mixed = handle.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ((mixed >> 58) as usize) & (SHARDS - 1)
}

pub(crate) fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        tracing::info!(
            grace_ms = GRACE.as_millis() as u64,
            "tracking descriptor slots and their image generations; images no resource owns are kept while a heap slot or a slot our view calls wrote names them, and let go once none has for the grace"
        );
        match pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "slot map", 0, || {
            crate::topology::pin_background_worker();
            looks();
        }) {
            Ok(_) => READER.store(true, Ordering::Release),
            Err(why) => {
                tracing::warn!(%why, "no residency worker; slot-based reclamation is disabled")
            }
        }
    });
}

/// Whether the map's sources (the title's descriptor frees and its six table writers) are all hooked, set once before the title runs: with either missing every rule that judges by slots is off. False until the loader says otherwise.
static SOURCES_SEEN: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_sources_seen(frees: bool, tables: bool) {
    SOURCES_SEEN.store(frees && tables, Ordering::Release);
    if !(frees && tables) {
        tracing::warn!(
            frees,
            tables,
            "the slot map does not see every write that names an image (a hook of the title is not installed): the rules that judge by slots are off, the inferred death rule lets images go and a released texture goes at release; the slot map still never writes a title slot"
        );
    }
}

pub(crate) fn sources_seen() -> bool {
    SOURCES_SEEN.load(Ordering::Acquire) && READER.load(Ordering::Acquire)
}

pub(crate) fn rules() -> bool {
    sources_seen()
}

/// The card reads MiB 0..9 of the split bindless heap from a copy that trails the CPU heap until the next prologue commits the dirty blocks, so a rewritten slot still names its old image on the card until then.
/// Every release goes through `sync::retire_since(_, born)`, which waits for every submission already sent and pins every list open since the image was born, so neither the grace nor the trims need the card heap's epoch;
/// that holds while every title submission waits on the last pending prologue point (`sync::submit_inner`) and the urgent lane is one `retire_submitted` waits for.
pub(crate) const GRACE: Duration = Duration::from_secs(1);

static TABLE_DRAIN: OnceLock<(fn(), fn() -> u64)> = OnceLock::new();

pub(crate) fn set_table_drain(drain: fn(), issued: fn() -> u64) {
    let _ = TABLE_DRAIN.set((drain, issued));
}

fn issued() -> Option<u64> {
    let (_, issued) = TABLE_DRAIN.get()?;
    std::sync::atomic::fence(Ordering::SeqCst);
    Some(issued())
}

#[inline]
fn could_name(words: &Tsharp) -> bool {
    crate::d3d12x::descriptors::held(words).is_image()
}

static INDEXED: AtomicBool = AtomicBool::new(false);

pub(crate) fn heaps_hold_indexed_handles() {
    INDEXED.store(true, Ordering::Relaxed);
}

pub(crate) fn heaps_hold_indexed() -> bool {
    INDEXED.load(Ordering::Relaxed)
}

static HANDLE_ENTRIES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn handle_entries() -> u64 {
    HANDLE_ENTRIES.load(Ordering::Relaxed)
}

/// Drains the title's table-write log now, residency rule on or not: the split bindless heap's prologue must see every slot the title wrote before the submission.
pub(crate) fn drain_table_log() {
    if let Some((drain, _)) = TABLE_DRAIN.get() {
        drain();
    }
}

pub(crate) fn drain_tables() {
    if let Some((drain, _)) = TABLE_DRAIN.get() {
        drain();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Verdict {
    Go,
    Named,
    Recent,
    Unsure,
    Behind,
}

/// The count shards some images lie in, locked in shard order: `guards[i]` holds `shards[i]`.
struct LockedCounts<'a> {
    shards: Vec<usize>,
    guards: Vec<pengvin_probe::MutexGuard<'a, CountShard>>,
}

impl LockedCounts<'_> {
    fn guard(&self, id: u64) -> usize {
        self.shards.binary_search(&image_shard_index(id)).expect("its shard is locked")
    }

    fn entry(&self, id: u64) -> Option<&ImageEntry> {
        self.guards[self.guard(id)].entries.get(&id)
    }

    fn entry_mut(&mut self, id: u64) -> &mut ImageEntry {
        let at = self.guard(id);
        self.guards[at].entries.entry(id).or_default()
    }
}

#[derive(Clone, Copy)]
struct SlotWrite {
    at: u64,
    now: Option<Slot>,
    in_heap: bool,
}

pub(crate) fn may_go(
    count: u32,
    zero_since: Instant,
    seq_then: u64,
    seq_now: u64,
    now: Instant,
) -> bool {
    count == 0 && seq_now == seq_then && now.duration_since(zero_since) >= GRACE
}

const MIB: u64 = 1 << 20;
const DEFAULT_CACHE_CAP: u64 = 4096 * MIB;
const CACHE_CAP_GRANULE: u64 = 64 * MIB;
const POOL_SLACK_RESERVE: u64 = 512 * MIB;
const EVICTED_PRESSURE_BYTES: u64 = 64 * MIB;
const SMALL_VRAM_THRESHOLD: u64 = 15 * 1024 * MIB;
const SMALL_VRAM_MAX_CAP: u64 = 5120 * MIB;
const SMALL_GTT_THRESHOLD: u64 = 16 * 1024 * MIB;
const GTT_MIN_FREE_BYTES: u64 = 3072 * MIB;
const GTT_MIN_FREE_SMALL_GTT_BYTES: u64 = 4096 * MIB;
const GTT_HIGH_WATER_BYTES: u64 = 12288 * MIB;
const CAP_UP_DEADBAND: u64 = 384 * MIB;
const CAP_DOWN_DEADBAND_CALM: u64 = 256 * MIB;
const CAP_DOWN_DEADBAND_PRESSURED: u64 = 64 * MIB;
const CAP_MAX_STEP_UP: u64 = 512 * MIB;
const CAP_MAX_STEP_DOWN_CALM: u64 = 256 * MIB;
const CAP_MAX_STEP_DOWN_PRESSURED: u64 = 1024 * MIB;
const BUDGET_REFRESH_EVERY: Duration = Duration::from_millis(250);

/// Feedback uses `non_pool_vram = vram_used - pools_resident`, invariant to eviction and piece-return lag, so the steady-state cap is `(vram_total - vram_reserve - non_pool_vram) - POOL_SLACK_RESERVE`.
#[derive(Debug, Clone, Copy)]
struct DynamicCacheBudget {
    cap: u64,
}

impl Default for DynamicCacheBudget {
    fn default() -> Self {
        Self {
            cap: DEFAULT_CACHE_CAP,
        }
    }
}

impl DynamicCacheBudget {
    fn step(
        &mut self,
        pools_used: u64,
        pools_resident: u64,
        sample: crate::d3d12x::accounts::BudgetSample,
    ) -> u64 {
        // Y6 small-card tier (see `vk::host::tex_tier`): frame generation is known here by
        // `vk::framegen::wanted()` (the title asked for it, or AMD's DLL serves it), the
        // same signal `copy_cap_for` uses. The tier only lowers `max_cap` below; the
        // governor's reserve, deficit, deadband and step rules still decide the cap.
        let fg = crate::vk::framegen::wanted();
        let tex_tier = crate::vk::host::tex_tier(sample.vram_total, fg);
        if let Some(tier) = tex_tier {
            crate::vk::host::log_tex_tier_once(sample.vram_total, fg, tier >> 20);
        }
        if sample.vram_total == 0 {
            self.cap = tex_tier.map_or(DEFAULT_CACHE_CAP, |tier| DEFAULT_CACHE_CAP.min(tier));
            return self.cap;
        }
        let pools_resident = pools_resident.max(pools_used);
        let vram_reserve = crate::d3d12x::accounts::vram_reserve_bytes(sample.vram_total);
        let vram_free = sample.vram_total.saturating_sub(sample.vram_used);
        let small_vram = sample.vram_total < SMALL_VRAM_THRESHOLD;
        let min_cap_pressured = (sample.vram_total / 4).clamp(1024 * MIB, 2048 * MIB);
        let max_cap = if small_vram {
            ((sample.vram_total * 2 / 5) / CACHE_CAP_GRANULE * CACHE_CAP_GRANULE)
                .clamp(min_cap_pressured, SMALL_VRAM_MAX_CAP)
        } else {
            (sample.vram_total / 2).max(DEFAULT_CACHE_CAP)
        };
        // The tier is a ceiling, never a floor: a card already under it keeps its cap.
        let max_cap = tex_tier.map_or(max_cap, |tier| max_cap.min(tier));
        // A forced/FG tier can sit under the pressured floor; lower the floor with the
        // ceiling so no clamp below sees `min > max`.
        let min_cap_pressured = min_cap_pressured.min(max_cap);
        let min_cap_calm = (sample.vram_total / 2)
            .clamp(min_cap_pressured, DEFAULT_CACHE_CAP)
            .min(max_cap);

        let vram_deficit = vram_reserve.saturating_sub(vram_free);
        let evict_deficit = if sample.evicted_vram > EVICTED_PRESSURE_BYTES {
            sample.evicted_vram.max(256 * MIB)
        } else {
            0
        };
        let gtt_deficit = if sample.gtt_total > 0 {
            let gtt_free = sample.gtt_total.saturating_sub(sample.gtt_used);
            let small_gtt = sample.gtt_total <= SMALL_GTT_THRESHOLD;
            let gtt_min_free = if small_gtt {
                GTT_MIN_FREE_SMALL_GTT_BYTES
            } else {
                GTT_MIN_FREE_BYTES
            };
            let gtt_high_water = if small_gtt {
                sample.gtt_total.saturating_sub(gtt_min_free)
            } else {
                GTT_HIGH_WATER_BYTES
            };
            let free_short = gtt_min_free.saturating_sub(gtt_free);
            let high_over = sample.gtt_used.saturating_sub(gtt_high_water);
            free_short.max(high_over)
        } else {
            0
        };
        let other_deficit = evict_deficit.max(gtt_deficit);
        let pressured = vram_deficit > 0 || other_deficit > 0;

        let non_pool_vram = sample.vram_used.saturating_sub(pools_resident);
        let allowed_resident = sample
            .vram_total
            .saturating_sub(vram_reserve)
            .saturating_sub(non_pool_vram);
        let vram_target = allowed_resident.saturating_sub(POOL_SLACK_RESERVE);

        if pressured {
            let raw = if other_deficit > 0 {
                let other_target = pools_resident
                    .saturating_sub(POOL_SLACK_RESERVE)
                    .min(self.cap)
                    .saturating_sub(other_deficit);
                vram_target.min(other_target)
            } else {
                vram_target
            };
            let target = (raw / CACHE_CAP_GRANULE * CACHE_CAP_GRANULE)
                .clamp(min_cap_pressured, max_cap)
                .min(self.cap);
            if target < self.cap {
                let delta = self.cap - target;
                if delta >= CAP_DOWN_DEADBAND_PRESSURED
                    || sample.evicted_vram > EVICTED_PRESSURE_BYTES
                    || target == min_cap_pressured
                {
                    let step = delta.min(CAP_MAX_STEP_DOWN_PRESSURED);
                    self.cap = self.cap.saturating_sub(step).max(target);
                }
            }
        } else {
            let target = (vram_target / CACHE_CAP_GRANULE * CACHE_CAP_GRANULE)
                .clamp(min_cap_calm, max_cap);
            if target > self.cap {
                let delta = target - self.cap;
                if delta >= CAP_UP_DEADBAND {
                    let step = delta.min(CAP_MAX_STEP_UP);
                    self.cap = self.cap.saturating_add(step).min(target);
                }
            } else if target < self.cap {
                let delta = self.cap - target;
                if delta >= CAP_DOWN_DEADBAND_CALM {
                    let step = delta.min(CAP_MAX_STEP_DOWN_CALM);
                    self.cap = self.cap.saturating_sub(step).max(target);
                }
            }
        }
        self.cap
    }
}

static DYNAMIC_CACHE_CAP: AtomicU64 = AtomicU64::new(DEFAULT_CACHE_CAP);
static DYNAMIC_BUDGET: Mutex<DynamicCacheBudget> = Mutex::new(DynamicCacheBudget {
    cap: DEFAULT_CACHE_CAP,
});

fn update_dynamic_cache_cap(pools_used: u64, pools_resident: u64) -> u64 {
    let sample = crate::d3d12x::accounts::refresh_budget_sample(BUDGET_REFRESH_EVERY);
    let mut budget = DYNAMIC_BUDGET
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cap = budget.step(pools_used, pools_resident, sample);
    DYNAMIC_CACHE_CAP.store(cap, Ordering::Relaxed);
    cap
}

pub(crate) fn refresh_budget() {
    let _ = crate::d3d12x::accounts::refresh_budget_sample(BUDGET_REFRESH_EVERY);
}

/// What the image pools may hold before count-0 images are let go: it tracks physical VRAM and GTT headroom and falls back to 4096 MiB when sysfs reports `vram_total == 0`.
pub(crate) fn cache_cap() -> u64 {
    DYNAMIC_CACHE_CAP.load(Ordering::Relaxed)
}

pub(crate) fn room_wanted() -> u64 {
    let (used, resident) = crate::vk::memory::images_used_and_resident();
    let cap = update_dynamic_cache_cap(used, resident);
    map().with_meta(|m| m.res.pools_used = used);
    used.saturating_sub(cap)
}

#[derive(Clone, Copy)]
struct Heap {
    bytes: u64,
    visible: bool,
    placed: bool,
}

#[derive(Clone, Copy, Default)]
struct Named {
    slots: u32,
    outside: u32,
    firsts: u32,
}

#[inline]
fn first_bit(first: u32) -> u32 {
    1 << first.min(31)
}

const LOOKUPS: usize = 4096;

#[derive(Clone, Copy)]
struct Slot {
    va: u64,
    image: u64,
    first: u32,
}

/// Running totals; `[k]` of the by-heap arrays: shader-visible * 2 + placed.
#[derive(Default, Clone, Copy)]
struct Totals {
    view_writes: u64,
    view_writes_image: u64,
    view_writes_outside: u64,
    view_writes_outside_image: u64,
    copy_slots: u64,
    copy_slots_image: u64,
    copy_slots_outside: u64,
    heaps_made: u64,
    heaps_placed: u64,
    heaps_gone: u64,
    dropped: u64,
    table_copies: u64,
    table_in_heap: u64,
    table_image: u64,
    table_lost: u64,
    table_reread: u64,
    outside_dropped: u64,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Res {
    pub held_named: u64,
    pub held_named_bytes: u64,
    pub held_unnamed: u64,
    pub held_unnamed_bytes: u64,
    pub outside_only: u64,
    pub outside_only_bytes: u64,
    pub finer_than_named: u64,
    pub finer_than_named_bytes: u64,
    pub finer_paged_held_bytes: u64,
    pub finer_paged_unmapped_bytes: u64,
    pub unnamed_shown_no_witness: u64,
    pub unnamed_shown_no_witness_bytes: u64,
    pub unnamed_overlaps_other: u64,
    pub unnamed_overlaps_other_bytes: u64,
    pub unnamed_unmapped_bytes: u64,
    pub unnamed_witness_bytes: u64,
    pub pass_skipped_shown: u64,
    pub releases_paged: u64,
    pub releases_paged_bytes: u64,
    pub releases_whole: u64,
    pub releases_whole_bytes: u64,
    pub skipped_named_since: u64,
    pub claims_named: u64,
    pub claims_recent: u64,
    pub claims_unsure: u64,
    pub claims_behind: u64,
    pub rescans: u64,
    pub rescan_us_max: u64,
    pub rescan_fixed: u64,
    pub unsure_us: u64,
    pub lookup_us_max: u64,
    pub free_ns: u64,
    pub free_ns_max: u64,
    pub view_ns_max: u64,
    pub drains: u64,
    pub drain_ns: u64,
    pub drain_ns_max: u64,
    pub drain_records_max: u64,
    pub view_refused: u64,
    copied_dead_whole: u64,
    pub passes: u64,
    pub pass_ns_max: u64,
    pub full_ns_max: u64,
    pub release_age_ms_sum: u64,
    pub trim_candidates: u64,
    pub trim_scheduled: u64,
    pub trim_skip_unmapped_zero: u64,
    pub trim_skip_floor_none: u64,
    pub trim_skip_floor_zero: u64,
    pub trim_skip_no_plan: u64,
    pub borrowed_named_max: u32,
    pub destroyed_named_any: u64,
    pub released_kept: u64,
    pub released_named: u64,
    pub released_named_bytes: u64,
    pub adopted: u64,
    pub retired_on_last_slot: u64,
    pub released_unmapped_at_release: u64,
    pub released_borrowed_kept: u64,
    pub title_frees: u64,
    pub title_freed_named: u64,
    pub reuse_while_freed: u64,
    pub kept_unmapped: u64,
    pub kept_unmapped_bytes: u64,
    pub reuse_while_named: u64,
    pub reuse_while_named_images: u64,
    pub reuse_named_any_slots: u64,
    pub release_age_ms_max: u64,
    pub pools_used: u64,
    pub husks_pass: u64,
    pub husks_other: u64,
    pub husks_remade: u64,
    pub husks_empty: u64,
    pub pressure_passes: u64,
}


#[derive(Default, Clone, Copy)]
struct ShardStats {
    view_writes: u64,
    view_writes_image: u64,
    view_writes_outside: u64,
    view_writes_outside_image: u64,
    copy_slots: u64,
    copy_slots_image: u64,
    copy_slots_outside: u64,
    table_in_heap: u64,
    table_image: u64,
    dropped: u64,
    outside_dropped: u64,
    title_frees: u64,
    title_freed_named: u64,
    free_ns: u64,
    free_ns_max: u64,
    view_ns_max: u64,
    copied_dead_whole: u64,
}

#[inline]
fn slot_block(at: u64) -> u64 {
    at >> 11
}

#[inline]
fn slot_bit(at: u64) -> u64 {
    1u64 << ((at >> 5) & 63)
}

struct SlotShard {
    heaps: Arc<Vec<(u64, Heap)>>,
    slots: FastMap<u64, Slot>,
    block_mask: FastMap<u64, u64>,
    /// Count of non-32-byte-aligned keys currently in `slots` (0 in normal title heaps; guards
    /// `block_mask` against synthetic unaligned test addresses).
    unaligned_slots: usize,
    written_blocks: FastMap<u64, Written>,
    all_written_epoch: u64,
    outside: FastMap<u64, Slot>,
    freed: FastMap<u64, u64>,
    unknown_slots: FastSet<u64>,
    /// NV06's reverse index: for each streamed handle the slots, in heaps or outside, that name it, as a set so an entry going is O(1).
    holders: FastMap<u64, FastMap<u64, u32>>,
    stats: ShardStats,
}

impl SlotShard {
    fn new(heaps: Arc<Vec<(u64, Heap)>>) -> Self {
        Self {
            heaps,
            slots: FastMap::default(),
            block_mask: FastMap::default(),
            unaligned_slots: 0,
            written_blocks: FastMap::default(),
            all_written_epoch: 0,
            outside: FastMap::default(),
            freed: FastMap::default(),
            unknown_slots: FastSet::default(),
            holders: FastMap::default(),
            stats: ShardStats::default(),
        }
    }

    #[inline]
    fn track(&mut self, at: u64, old: Option<Slot>, new: Option<Slot>) {
        let o = old.map_or(0, |s| s.image);
        let n = new.map_or(0, |s| s.image);
        if (o | n) & HANDLE_IMAGE == 0 || o == n {
            return;
        }
        if o & HANDLE_IMAGE != 0
            && let Some(v) = self.holders.get_mut(&o)
        {
            if let Some(entries) = v.get_mut(&at) {
                *entries -= 1;
                if *entries == 0 {
                    v.remove(&at);
                }
            }
            if v.is_empty() {
                self.holders.remove(&o);
            }
        }
        if n & HANDLE_IMAGE != 0 {
            *self.holders.entry(n).or_default().entry(at).or_default() += 1;
            HANDLE_ENTRIES.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    fn insert_outside(&mut self, at: u64, slot: Slot) -> Option<Slot> {
        let old = self.outside.insert(at, slot);
        self.track(at, old, Some(slot));
        old
    }

    #[inline]
    fn remove_outside(&mut self, at: u64) -> Option<Slot> {
        if self.outside.is_empty() {
            return None;
        }
        let old = self.outside.remove(&at);
        self.track(at, old, None);
        old
    }

    #[inline]
    fn set_block_mask(&mut self, blk: u64, mask: u64) {
        if mask == 0 {
            self.block_mask.remove(&blk);
        } else {
            self.block_mask.insert(blk, mask);
        }
    }

    #[inline]
    fn insert_slot(&mut self, at: u64, slot: Slot) -> Option<Slot> {
        let old = self.slots.insert(at, slot);
        self.track(at, old, Some(slot));
        if old.is_none() {
            if at & (SLOT - 1) == 0 {
                *self.block_mask.entry(slot_block(at)).or_insert(0) |= slot_bit(at);
            } else {
                self.unaligned_slots += 1;
            }
        }
        old
    }

    #[inline]
    fn remove_slot(&mut self, at: u64) -> Option<Slot> {
        if self.slots.is_empty() {
            return None;
        }
        if at & (SLOT - 1) == 0 {
            let blk = slot_block(at);
            let bit = slot_bit(at);
            let mask = self.block_mask.get_mut(&blk)?;
            if *mask & bit == 0 {
                return None;
            }
            *mask &= !bit;
            if *mask == 0 {
                self.block_mask.remove(&blk);
            }
            let old = self.slots.remove(&at);
            self.track(at, old, None);
            old
        } else {
            let old = self.slots.remove(&at);
            if old.is_some() {
                self.unaligned_slots -= 1;
            }
            self.track(at, old, None);
            old
        }
    }

    #[inline]
    fn get_slot(&self, at: u64) -> Option<Slot> {
        if self.slots.is_empty() {
            return None;
        }
        if at & (SLOT - 1) == 0 {
            let mask = self.block_mask.get(&slot_block(at)).copied()?;
            if mask & slot_bit(at) == 0 {
                return None;
            }
        }
        self.slots.get(&at).copied()
    }

    #[inline]
    fn contains_slot(&self, at: u64) -> bool {
        if self.slots.is_empty() {
            return false;
        }
        if at & (SLOT - 1) == 0 {
            return self
                .block_mask
                .get(&slot_block(at))
                .is_some_and(|&mask| mask & slot_bit(at) != 0);
        }
        self.slots.contains_key(&at)
    }

    #[inline]
    fn mark_written(&mut self, at: u64) {
        self.mark_written_range(at, at + SLOT);
    }

    fn mark_written_range(&mut self, start: u64, end: u64) {
        let ep = DRAIN_EPOCH.load(Ordering::Acquire);
        let mut at = start & !(SLOT - 1);
        while at < end {
            let blk = slot_block(at);
            let stop = end.min((blk + 1) << 11);
            let mut bits = 0u64;
            while at < stop {
                bits |= slot_bit(at);
                at += SLOT;
            }
            self.written_blocks.entry(blk).or_default().mark(ep, bits);
        }
    }

    #[inline]
    fn mark_all_written(&mut self) {
        self.all_written_epoch = DRAIN_EPOCH.load(Ordering::Acquire);
    }

    #[inline]
    fn raced_slots(&mut self, blk: u64, prev_epoch: u64) -> u64 {
        if self.all_written_epoch >= prev_epoch {
            return u64::MAX;
        }
        self.written_blocks
            .get_mut(&blk)
            .map_or(0, |w| w.since(prev_epoch))
    }
}

/// Our writes to one 2 KiB block: a superset of the slots written at or after any later `prev_epoch`; bits only leave when their epoch is older than the one asked for.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Written {
    ep: u64,
    mask: u64,
    older_ep: u64,
    older: u64,
}

impl Written {
    fn mark(&mut self, ep: u64, bits: u64) {
        if ep > self.ep {
            if self.mask != 0 {
                self.older |= self.mask;
                self.older_ep = self.ep;
            }
            self.ep = ep;
            self.mask = 0;
        }
        self.mask |= bits;
    }

    fn since(&mut self, prev_epoch: u64) -> u64 {
        if self.older_ep < prev_epoch {
            self.older = 0;
        }
        self.older | if self.ep >= prev_epoch { self.mask } else { 0 }
    }
}

struct SlotShardSlot {
    /// Sequence counter bumped (Release) after every store / slot mutation in this shard so
    /// `table_copied` and `title_freed` can peek and resolve outside all locks and detect any
    /// concurrent mutation in the same 2 KiB block.
    view_gen: AtomicU64,
    inner: Mutex<SlotShard>,
}

#[derive(Default)]
struct HandleShard {
    live: FastMap<u64, u64>,
    births: FastMap<u64, u32>,
}

#[derive(Default)]
struct ImageEntry {
    handle: u64,
    birth: u32,
    single_first: u32,
    current: bool,
    destroyed: bool,
    multi_first: bool,
    named: Named,
    fell: Option<Instant>,
    watch: u32,
    watch_va: u64,
}

impl ImageEntry {
    #[inline]
    fn is_empty(&self) -> bool {
        !self.current && !self.destroyed && self.named.slots == 0 && self.fell.is_none()
    }
}

#[derive(Default)]
struct CountShard {
    entries: FastMap<u64, ImageEntry>,
    counts: FastMap<(u64, u32), u32>,
    zeroed: Vec<(u64, u64)>,
    lowered: Vec<(u64, u64, u32)>,
    lowered_any: Arc<AtomicBool>,
}

impl CountShard {
    fn inc(&mut self, id: u64, first: u32, outside: bool) {
        let e = self.entries.entry(id).or_default();
        if first < e.watch {
            // Under this shard's lock, as `watch_floor` reads the floor and sets the watch: every
            // slot counted after a floor was read is told.
            e.watch = first;
            self.lowered.push((e.watch_va, e.handle, first));
            self.lowered_any.store(true, Ordering::Release);
        }
        if e.named.slots == 0 {
            e.fell = None;
            e.named.slots = 1;
            e.named.outside = u32::from(outside);
            e.named.firsts = first_bit(first);
            e.single_first = first;
            e.multi_first = false;
            return;
        }
        if !e.multi_first {
            if e.single_first == first {
                e.named.slots += 1;
                e.named.outside += u32::from(outside);
                return;
            }
            self.counts.insert((id, e.single_first), e.named.slots);
            self.counts.insert((id, first), 1);
            e.multi_first = true;
            e.named.slots += 1;
            e.named.outside += u32::from(outside);
            e.named.firsts |= first_bit(first);
            return;
        }
        let c = self.counts.entry((id, first)).or_insert(0);
        *c += 1;
        if *c == 1 {
            e.named.firsts |= first_bit(first);
        }
        e.named.slots += 1;
        e.named.outside += u32::from(outside);
    }

    fn dec(&mut self, id: u64, va: u64, first: u32, outside: bool, now: &mut Option<Instant>) {
        let mut remove_entry = false;
        if let Some(e) = self.entries.get_mut(&id) {
            if e.named.slots > 0 {
                if !e.multi_first {
                    e.named.slots -= 1;
                    e.named.outside = e.named.outside.saturating_sub(u32::from(outside));
                    if e.named.slots == 0 {
                        e.named.firsts = 0;
                        e.fell = Some(*now.get_or_insert_with(Instant::now));
                        if self.zeroed.len() < ZEROED_PER_SHARD_CAP {
                            self.zeroed.push((va, id));
                        }
                    }
                } else {
                    let mut first_gone = false;
                    if let Some(c) = self.counts.get_mut(&(id, first)) {
                        *c -= 1;
                        if *c == 0 {
                            self.counts.remove(&(id, first));
                            first_gone = true;
                        }
                    }
                    e.named.slots -= 1;
                    e.named.outside = e.named.outside.saturating_sub(u32::from(outside));
                    if first_gone {
                        e.named.firsts &= !first_bit(first);
                    }
                    if e.named.slots == 0 {
                        e.multi_first = false;
                        e.named.firsts = 0;
                        e.fell = Some(*now.get_or_insert_with(Instant::now));
                        if self.zeroed.len() < ZEROED_PER_SHARD_CAP {
                            self.zeroed.push((va, id));
                        }
                    }
                }
            }
            remove_entry = e.is_empty();
        }
        if remove_entry {
            self.entries.remove(&id);
        }
    }

    fn move_outside_to_heap(&mut self, id: u64) {
        if let Some(e) = self.entries.get_mut(&id) {
            e.named.outside = e.named.outside.saturating_sub(1);
        }
    }

    #[inline]
    fn is_live_and_not_destroyed(&self, id: u64) -> bool {
        self.entries
            .get(&id)
            .is_some_and(|e| e.current && !e.destroyed)
    }

    #[inline]
    fn is_destroyed(&self, id: u64) -> bool {
        self.entries.get(&id).is_some_and(|e| e.destroyed)
    }

}

/// Strict lock hierarchy (outer -> inner):
/// 1. `meta` (`Mutex<Meta>`)
/// 2. `slots[0..64]` (`Mutex<SlotShard>`, at most one locked at a time)
/// 3. `handles[0..64]` (`RwLock<HandleShard>`, at most one locked at a time)
/// 4. `counts[0..64]` (`Mutex<CountShard>`, locked in strictly ascending shard order when > 1)
/// 5. `release_slots` (pure leaf, never re-enters `slot_map`)
struct Meta {
    heaps: BTreeMap<u64, Heap>,
    res: Res,
    named_why: BTreeMap<String, u64>,
    gone: VecDeque<(Instant, u64, u64)>,
    alias_of: HashMap<u64, u64>,
    members: HashMap<u64, HashSet<u64>>,
    unsure_since: Option<Instant>,
    t: Totals,
}

impl Meta {
    fn new() -> Self {
        Self {
            heaps: BTreeMap::new(),
            res: Res::default(),
            named_why: BTreeMap::new(),
            gone: VecDeque::new(),
            alias_of: HashMap::new(),
            members: HashMap::new(),
            unsure_since: None,
            t: Totals::default(),
        }
    }

    fn group(&self, id: u64) -> Vec<u64> {
        let mut out = vec![id];
        if let Some(g) = self.alias_of.get(&id)
            && let Some(members) = self.members.get(g)
        {
            for &h in members {
                if h != id {
                    out.push(h);
                }
            }
        }
        out
    }
}

struct SlotMap {
    meta: Mutex<Meta>,
    slots: Box<[Padded<SlotShardSlot>; SHARDS]>,
    handles: Box<[Padded<RwLock<HandleShard>>; SHARDS]>,
    counts: Box<[Padded<Mutex<CountShard>>; SHARDS]>,
    next_id: AtomicU64,
    topology: AtomicU64,
    has_aliases: AtomicBool,
    floor_lowered: Arc<AtomicBool>,
    incomplete_heaps: AtomicBool,
    lost_destinations: AtomicBool,
    behind: AtomicBool,
    drained: AtomicU64,
    sure_through: AtomicU64,
    table_lost: AtomicU64,
    table_copies: AtomicU64,
    table_reread: AtomicU64,
    loss_pending: AtomicBool,
    unknown_slots_count: AtomicUsize,
    destroyed_count: AtomicUsize,
    view_refused: AtomicU64,
    claims_named: AtomicU64,
    claims_recent: AtomicU64,
    claims_unsure: AtomicU64,
    claims_behind: AtomicU64,
    drains: AtomicU64,
    drain_ns: AtomicU64,
    drain_ns_max: AtomicU64,
    drain_records_max: AtomicU64,
    lookup_us_max: AtomicU64,
}

static MAP: OnceLock<Box<SlotMap>> = OnceLock::new();

fn map() -> &'static SlotMap {
    MAP.get_or_init(SlotMap::new)
}

const RESOLVE_CACHE_SETS: usize = 2048;

const CACHE_EMPTY: u8 = 0;
const CACHE_SOME: u8 = 1;
const CACHE_NONE: u8 = 2;

/// 64-byte cache line for `release_slots::view_of`, caching both positive `Some` hits
/// (validated by `VIEW_GEN`) and negative `None` hits (validated by `VIEW_ANY_GEN`).
#[derive(Clone, Copy)]
#[repr(C)]
struct ResolveCacheEntry {
    words: Tsharp,
    epoch: u64,
    va: u64,
    image: u64,
    first: u32,
    kind: u8,
}

impl Default for ResolveCacheEntry {
    fn default() -> Self {
        Self {
            words: [0; 8],
            epoch: 0,
            va: 0,
            image: 0,
            first: 0,
            kind: CACHE_EMPTY,
        }
    }
}

struct ResolveCache {
    some_epoch: u64,
    any_epoch: u64,
    last_valid: bool,
    replace_way: usize,
    last_words: Tsharp,
    last_result: Option<(u64, u64, u32)>,
    sets: Box<[[ResolveCacheEntry; 2]; RESOLVE_CACHE_SETS]>,
}

impl Default for ResolveCache {
    fn default() -> Self {
        Self {
            some_epoch: 0,
            any_epoch: 0,
            last_valid: false,
            replace_way: 0,
            last_words: [0; 8],
            last_result: None,
            sets: Box::new([[ResolveCacheEntry::default(); 2]; RESOLVE_CACHE_SETS]),
        }
    }
}

#[inline]
fn resolve_cache_index(w: &Tsharp) -> usize {
    let a = u64::from(w[0]) | (u64::from(w[1]) << 32);
    let b = u64::from(w[2]) | (u64::from(w[3]) << 32);
    let c = u64::from(w[4]) | (u64::from(w[5]) << 32);
    let d = u64::from(w[6]) | (u64::from(w[7]) << 32);
    let x = a
        ^ b.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ c.wrapping_mul(0xbf58_476d_1ce4_e5b9)
        ^ d.wrapping_mul(0x94d0_49bb_1331_11eb);
    ((x.wrapping_mul(0x517c_c1b7_2722_0a95) >> 53) as usize) & (RESOLVE_CACHE_SETS - 1)
}

impl ResolveCache {
    #[inline]
    fn sync(&mut self, (some_gen, any_gen): (u64, u64)) {
        if self.some_epoch != some_gen || self.any_epoch != any_gen {
            self.some_epoch = some_gen;
            self.any_epoch = any_gen;
            self.last_valid = false;
        }
    }

    #[inline]
    fn entry_hit(&self, e: &ResolveCacheEntry, words: &Tsharp) -> Option<Option<(u64, u64, u32)>> {
        match e.kind {
            CACHE_SOME if e.epoch == self.some_epoch && e.words == *words => {
                Some(Some((e.va, e.image, e.first)))
            }
            CACHE_NONE if e.epoch == self.any_epoch && e.words == *words => Some(None),
            _ => None,
        }
    }

    #[inline]
    fn resolve(&mut self, words: &Tsharp) -> Option<(u64, u64, u32)> {
        self.resolve_by(words, heaps_hold_indexed)
    }

    #[inline]
    fn resolve_by(
        &mut self,
        words: &Tsharp,
        indexed: impl FnOnce() -> bool,
    ) -> Option<(u64, u64, u32)> {
        if !crate::d3d12x::descriptors::held_by(words, indexed).is_image() {
            return None;
        }
        if self.last_valid && self.last_words == *words {
            return self.last_result;
        }
        let idx = resolve_cache_index(words);
        let some_epoch = self.some_epoch;
        let any_epoch = self.any_epoch;
        let res = if let Some(cached) = self.entry_hit(&self.sets[idx][0], words) {
            cached
        } else if let Some(cached) = self.entry_hit(&self.sets[idx][1], words) {
            cached
        } else {
            let r = crate::d3d12x::release_slots::view_of(words)
                .map(|(va, first, image)| (va, image, first));
            let set = &mut self.sets[idx];
            let way = if set[0].kind == CACHE_EMPTY {
                0
            } else if set[1].kind == CACHE_EMPTY {
                1
            } else {
                self.replace_way ^= 1;
                self.replace_way
            };
            let e = &mut set[way];
            e.words = *words;
            if let Some((va, image, first)) = r {
                e.epoch = some_epoch;
                e.va = va;
                e.image = image;
                e.first = first;
                e.kind = CACHE_SOME;
            } else {
                e.epoch = any_epoch;
                e.kind = CACHE_NONE;
            }
            r
        };
        self.last_valid = true;
        self.last_words = *words;
        self.last_result = res;
        res
    }
}

const RESOLVED_SOME_BIT: u32 = 1 << 31;

#[derive(Clone, Copy)]
struct ResolvedSlot {
    dst: u64,
    va: u64,
    image: u64,
    first: u32,
    off_and_some: u32,
}

impl ResolvedSlot {
    #[inline]
    fn none(dst: u64, off: usize) -> Self {
        Self {
            dst,
            va: 0,
            image: 0,
            first: 0,
            off_and_some: off as u32,
        }
    }

    #[inline]
    fn some(dst: u64, off: usize, va: u64, image: u64, first: u32) -> Self {
        Self {
            dst,
            va,
            image,
            first,
            off_and_some: (off as u32) | RESOLVED_SOME_BIT,
        }
    }

    #[inline]
    fn is_some(self) -> bool {
        self.off_and_some & RESOLVED_SOME_BIT != 0
    }
}

#[derive(Clone, Copy)]
struct CompactResolvedSlot {
    dst: u64,
    va: u64,
    image: u64,
    first: u32,
}

#[derive(Clone, Copy)]
struct BlockPlan {
    blk: u64,
    first_dst: u64,
    last_dst: u64,
    none_mask: u64,
    unaligned: u64,
    resolved_start: u32,
    resolved_end: u32,
    unaligned_none_start: u32,
    unaligned_none_end: u32,
    raw_start: u32,
    raw_end: u32,
    count: u32,
}

/// `shard_and_dec = (image_shard_index(id) << 1) | u8::from(is_dec)`: sorting groups operations by `CountShard` and orders every `inc` before every `dec` within it.
#[derive(Clone, Copy)]
struct CountOp {
    id: u64,
    va: u64,
    first: u32,
    shard_and_dec: u8,
    outside: bool,
}


struct DrainScratch {
    dirty: Vec<u64>,
    shard_buckets: Box<[Vec<(u64, u32)>; SHARDS]>,
    compact_resolved: Vec<CompactResolvedSlot>,
    unaligned_nones: Vec<u64>,
    block_plans: Vec<BlockPlan>,
    raced_dsts: Vec<u64>,
    buf: Vec<u8>,
    resolved: Vec<ResolvedSlot>,
    blocks: Vec<(usize, usize, usize, u64)>,
    deltas: Vec<(Option<Slot>, Option<Slot>, bool)>,
    count_ops: Vec<CountOp>,
    resolve_cache: ResolveCache,
    stragglers: Vec<u64>,
}

impl Default for DrainScratch {
    fn default() -> Self {
        Self {
            dirty: Vec::new(),
            shard_buckets: Box::new(std::array::from_fn(|_| Vec::new())),
            compact_resolved: Vec::new(),
            unaligned_nones: Vec::new(),
            block_plans: Vec::new(),
            raced_dsts: Vec::new(),
            buf: Vec::new(),
            resolved: Vec::new(),
            blocks: Vec::new(),
            deltas: Vec::new(),
            count_ops: Vec::new(),
            resolve_cache: ResolveCache::default(),
            stragglers: Vec::new(),
        }
    }
}

thread_local! {
    static DRAIN_SCRATCH: RefCell<DrainScratch> = RefCell::new(DrainScratch::default());
}

fn heap_of(heaps: &BTreeMap<u64, Heap>, at: u64) -> Option<(u64, Heap)> {
    let (&start, &h) = heaps.range(..=at).next_back()?;
    (at >= start && at + SLOT <= start + h.bytes).then_some((start, h))
}

#[inline]
fn heap_in_slice(heaps: &[(u64, Heap)], at: u64) -> Option<(u64, Heap)> {
    let idx = heaps.partition_point(|&(start, _)| start <= at);
    let (start, h) = *heaps.get(idx.checked_sub(1)?)?;
    (at >= start && at + SLOT <= start + h.bytes).then_some((start, h))
}

#[inline]
fn words_of(bytes: &[u8]) -> Tsharp {
    std::array::from_fn(|w| {
        u32::from_le_bytes([
            bytes[4 * w],
            bytes[4 * w + 1],
            bytes[4 * w + 2],
            bytes[4 * w + 3],
        ])
    })
}

#[inline]
fn resolve(words: &Tsharp) -> Option<Slot> {
    if !could_name(words) {
        return None;
    }
    let (va, first, image) = crate::d3d12x::release_slots::view_of(words)?;
    Some(Slot { va, image, first })
}

impl SlotMap {
    fn new() -> Box<Self> {
        let empty_heaps = Arc::new(Vec::new());
        let floor_lowered = Arc::new(AtomicBool::new(false));
        Box::new(Self {
            meta: Mutex::new(Meta::new()),
            slots: Box::new(std::array::from_fn(|_| {
                Padded(SlotShardSlot {
                    view_gen: AtomicU64::new(0),
                    inner: Mutex::new(SlotShard::new(Arc::clone(&empty_heaps))),
                })
            })),
            handles: Box::new(std::array::from_fn(|_| {
                Padded(RwLock::new(HandleShard::default()))
            })),
            counts: Box::new(std::array::from_fn(|_| {
                Padded(Mutex::new(CountShard { lowered_any: Arc::clone(&floor_lowered), ..Default::default() }))
            })),
            next_id: AtomicU64::new(0),
            topology: AtomicU64::new(0),
            has_aliases: AtomicBool::new(false),
            floor_lowered,
            incomplete_heaps: AtomicBool::new(false),
            lost_destinations: AtomicBool::new(false),
            behind: AtomicBool::new(false),
            drained: AtomicU64::new(0),
            sure_through: AtomicU64::new(0),
            table_lost: AtomicU64::new(0),
            table_copies: AtomicU64::new(0),
            table_reread: AtomicU64::new(0),
            loss_pending: AtomicBool::new(false),
            unknown_slots_count: AtomicUsize::new(0),
            destroyed_count: AtomicUsize::new(0),
            view_refused: AtomicU64::new(0),
            claims_named: AtomicU64::new(0),
            claims_recent: AtomicU64::new(0),
            claims_unsure: AtomicU64::new(0),
            claims_behind: AtomicU64::new(0),
            drains: AtomicU64::new(0),
            drain_ns: AtomicU64::new(0),
            drain_ns_max: AtomicU64::new(0),
            drain_records_max: AtomicU64::new(0),
            lookup_us_max: AtomicU64::new(0),
        })
    }

    #[inline]
    fn with_meta<R>(&self, f: impl FnOnce(&mut Meta) -> R) -> R {
        let mut g = self.meta.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut g)
    }

    #[inline]
    fn lock_slot(&self, idx: usize) -> pengvin_probe::MutexGuard<'_, SlotShard> {
        self.slots[idx]
            .0
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    fn lock_count(&self, idx: usize) -> pengvin_probe::MutexGuard<'_, CountShard> {
        self.counts[idx].0.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    fn bump_view_gen(&self, idx: usize) {
        self.slots[idx].0.view_gen.fetch_add(1, Ordering::SeqCst);
    }

    #[inline]
    fn sure(&self) -> bool {
        self.sure_through.load(Ordering::Acquire) == self.table_lost.load(Ordering::Acquire)
            && !self.incomplete_heaps.load(Ordering::Acquire)
            && self.unknown_slots_count.load(Ordering::Acquire) == 0
    }

    #[inline]
    fn caught_up(&self) -> bool {
        self.sure()
            && !self.lost_destinations.load(Ordering::Acquire)
            && !self.behind.load(Ordering::Acquire)
            && issued() == Some(self.drained.load(Ordering::Acquire))
    }

    fn note_unknown(&self, shard: &mut SlotShard, at: u64) {
        if shard.unknown_slots.insert(at) {
            self.unknown_slots_count.fetch_add(1, Ordering::Release);
        }
    }

    #[inline]
    fn clear_unknown(&self, shard: &mut SlotShard, at: u64) {
        if !shard.unknown_slots.is_empty() && shard.unknown_slots.remove(&at) {
            self.unknown_slots_count.fetch_sub(1, Ordering::Release);
        }
    }

    fn note_unsure_since(&self, when: Instant) {
        self.with_meta(|m| {
            m.unsure_since.get_or_insert(when);
        });
    }

    fn apply_count_delta(&self, old: Option<Slot>, now: Option<Slot>, outside: bool) {
        if old.map(|o| (o.image, o.first)) == now.map(|n| (n.image, n.first)) {
            return;
        }
        let mut ts = None;
        match (old, now) {
            (Some(o), Some(n)) if image_shard_index(o.image) == image_shard_index(n.image) => {
                let mut cs = self.lock_count(image_shard_index(n.image));
                cs.inc(n.image, n.first, outside);
                cs.dec(o.image, o.va, o.first, outside, &mut ts);
            }
            (old, now) => {
                if let Some(n) = now {
                    self.lock_count(image_shard_index(n.image))
                        .inc(n.image, n.first, outside);
                }
                if let Some(o) = old {
                    self.lock_count(image_shard_index(o.image))
                        .dec(o.image, o.va, o.first, outside, &mut ts);
                }
            }
        }
    }

    /// Increments run before decrements, so an image moving between slots never transiently drops to 0.
    fn apply_count_deltas(&self, deltas: &mut Vec<(Option<Slot>, Option<Slot>, bool)>) {
        if deltas.is_empty() {
            return;
        }
        if deltas.len() == 1 {
            let (old, now, outside) = deltas.pop().unwrap();
            self.apply_count_delta(old, now, outside);
            return;
        }
        let mut ops = Vec::with_capacity(deltas.len() * 2);
        self.apply_count_deltas_buffered(deltas, &mut ops);
    }

    fn apply_count_deltas_buffered(
        &self,
        deltas: &mut Vec<(Option<Slot>, Option<Slot>, bool)>,
        ops: &mut Vec<CountOp>,
    ) {
        if deltas.is_empty() {
            return;
        }
        if deltas.len() == 1 {
            let (old, now, outside) = deltas.pop().unwrap();
            self.apply_count_delta(old, now, outside);
            return;
        }
        ops.clear();
        for &(old, now, outside) in deltas.iter() {
            if let Some(n) = now {
                ops.push(CountOp {
                    id: n.image,
                    va: 0,
                    first: n.first,
                    shard_and_dec: (image_shard_index(n.image) as u8) << 1,
                    outside,
                });
            }
            if let Some(o) = old {
                ops.push(CountOp {
                    id: o.image,
                    va: o.va,
                    first: o.first,
                    shard_and_dec: ((image_shard_index(o.image) as u8) << 1) | 1,
                    outside,
                });
            }
        }
        ops.sort_unstable_by_key(|op| op.shard_and_dec);
        let mut now = None;
        let mut i = 0;
        while i < ops.len() {
            let s = (ops[i].shard_and_dec >> 1) as usize;
            let mut cs = self.lock_count(s);
            while i < ops.len() && (ops[i].shard_and_dec >> 1) as usize == s {
                let op = ops[i];
                if op.shard_and_dec & 1 == 0 {
                    cs.inc(op.id, op.first, op.outside);
                } else {
                    cs.dec(op.id, op.va, op.first, op.outside, &mut now);
                }
                i += 1;
            }
        }
        deltas.clear();
    }

    /// Run before writing copied T# bytes into the heap, so `trim_floor` never observes count 0 while the heap already holds the T#.
    fn apply_count_incs(
        &self,
        deltas: &[(Option<Slot>, Option<Slot>, bool)],
        ops: &mut Vec<CountOp>,
    ) {
        ops.clear();
        for &(_, now, outside) in deltas {
            if let Some(n) = now {
                ops.push(CountOp {
                    id: n.image,
                    va: 0,
                    first: n.first,
                    shard_and_dec: (image_shard_index(n.image) as u8) << 1,
                    outside,
                });
            }
        }
        if ops.is_empty() {
            return;
        }
        if ops.len() == 1 {
            let op = ops[0];
            self.lock_count((op.shard_and_dec >> 1) as usize)
                .inc(op.id, op.first, op.outside);
            return;
        }
        ops.sort_unstable_by_key(|op| op.shard_and_dec);
        let mut i = 0;
        while i < ops.len() {
            let s = (ops[i].shard_and_dec >> 1) as usize;
            let mut cs = self.lock_count(s);
            while i < ops.len() && (ops[i].shard_and_dec >> 1) as usize == s {
                let op = ops[i];
                cs.inc(op.id, op.first, op.outside);
                i += 1;
            }
        }
    }

    /// Run after writing, so overwritten targets stay counted until their bytes leave the heap.
    fn apply_count_decs(
        &self,
        deltas: &[(Option<Slot>, Option<Slot>, bool)],
        ops: &mut Vec<CountOp>,
    ) {
        ops.clear();
        for &(old, _, outside) in deltas {
            if let Some(o) = old {
                ops.push(CountOp {
                    id: o.image,
                    va: o.va,
                    first: o.first,
                    shard_and_dec: ((image_shard_index(o.image) as u8) << 1) | 1,
                    outside,
                });
            }
        }
        if ops.is_empty() {
            return;
        }
        let mut now = None;
        if ops.len() == 1 {
            let op = ops[0];
            self.lock_count((op.shard_and_dec >> 1) as usize)
                .dec(op.id, op.va, op.first, op.outside, &mut now);
            return;
        }
        ops.sort_unstable_by_key(|op| op.shard_and_dec);
        let mut i = 0;
        while i < ops.len() {
            let s = (ops[i].shard_and_dec >> 1) as usize;
            let mut cs = self.lock_count(s);
            while i < ops.len() && (ops[i].shard_and_dec >> 1) as usize == s {
                let op = ops[i];
                cs.dec(op.id, op.va, op.first, op.outside, &mut now);
                i += 1;
            }
        }
    }

    fn set_in_shard(&self, shard: &mut SlotShard, write: SlotWrite) {
        let SlotWrite { at, now, in_heap } = write;
        let old = if in_heap {
            if now.is_some() && !shard.freed.is_empty() {
                shard.freed.remove(&at);
            }
            match now {
                Some(slot) => shard.insert_slot(at, slot),
                None => shard.remove_slot(at),
            }
        } else {
            match now {
                Some(slot) => shard.insert_outside(at, slot),
                None => shard.remove_outside(at),
            }
        };
        self.apply_count_delta(old, now, !in_heap);
    }

    #[inline]
    fn observe_resolved_batched(
        &self,
        shard: &mut SlotShard,
        write: SlotWrite,
        deltas: &mut Vec<(Option<Slot>, Option<Slot>, bool)>,
    ) -> bool {
        let SlotWrite { at, now, in_heap } = write;
        self.clear_unknown(shard, at);
        let old = match now {
            Some(slot) => {
                if in_heap {
                    if let Some(existing) = shard.slots.get_mut(&at) {
                        if existing.image == slot.image
                            && existing.first == slot.first
                            && existing.va == slot.va
                        {
                            return true;
                        }
                        let o = std::mem::replace(existing, slot);
                        shard.track(at, Some(o), Some(slot));
                        Some(o)
                    } else {
                        if !shard.freed.is_empty() {
                            shard.freed.remove(&at);
                        }
                        shard.insert_slot(at, slot);
                        None
                    }
                } else if let Some(existing) = shard.outside.get_mut(&at) {
                    if existing.image == slot.image
                        && existing.first == slot.first
                        && existing.va == slot.va
                    {
                        return true;
                    }
                    let o = std::mem::replace(existing, slot);
                    shard.track(at, Some(o), Some(slot));
                    Some(o)
                } else {
                    shard.insert_outside(at, slot);
                    None
                }
            }
            None => {
                let old = if in_heap {
                    shard.remove_slot(at)
                } else {
                    shard.remove_outside(at)
                };
                let Some(old) = old else {
                    return false;
                };
                Some(old)
            }
        };
        if old.map(|o| (o.image, o.first)) != now.map(|n| (n.image, n.first)) {
            deltas.push((old, now, !in_heap));
        }
        now.is_some()
    }

    fn observe_locked(
        &self,
        shard: &mut SlotShard,
        at: u64,
        deltas: &mut Vec<(Option<Slot>, Option<Slot>, bool)>,
    ) -> (bool, bool) {
        let mut bytes = [0u8; SLOT as usize];
        if !crate::d3d12x::crumbs::peek(at, &mut bytes) {
            self.note_unknown(shard, at);
            return (false, false);
        }
        let words = words_of(&bytes);
        let in_heap = heap_in_slice(&shard.heaps, at).is_some();
        self.clear_unknown(shard, at);
        if !could_name(&words) {
            let has_old = if in_heap {
                shard.contains_slot(at)
            } else {
                shard.outside.contains_key(&at)
            };
            if !has_old {
                return (true, false);
            }
        }
        let now = resolve(&words);
        let has_image = self.observe_resolved_batched(shard, SlotWrite { at, now, in_heap }, deltas);
        (true, has_image)
    }

    fn written_impl(&self, handle: u64, words: &Tsharp, store: impl FnOnce()) -> bool {
        let started = Instant::now();
        let now = resolve(words);
        let s_idx = slot_shard_index(handle);
        let mut shard = self.lock_slot(s_idx);
        let ns = started.elapsed().as_nanos() as u64;
        shard.stats.view_ns_max = shard.stats.view_ns_max.max(ns);
        let in_heap = heap_in_slice(&shard.heaps, handle).is_some();
        let old = if in_heap {
            shard.get_slot(handle)
        } else if shard.outside.is_empty() {
            None
        } else {
            shard.outside.get(&handle).copied()
        };
        if let Some(n) = now {
            let count_same = old.is_some_and(|o| o.image == n.image && o.first == n.first);
            let mut cs = self.lock_count(image_shard_index(n.image));
            if !cs.is_live_and_not_destroyed(n.image) {
                self.view_refused.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            if !count_same {
                cs.inc(n.image, n.first, !in_heap);
                if let Some(o) = old
                    && image_shard_index(o.image) == image_shard_index(n.image)
                {
                    let mut ts = None;
                    cs.dec(o.image, o.va, o.first, !in_heap, &mut ts);
                }
            }
            drop(cs);
            if !count_same
                && let Some(o) = old
                && image_shard_index(o.image) != image_shard_index(n.image)
            {
                let mut ts = None;
                self.lock_count(image_shard_index(o.image)).dec(
                    o.image,
                    o.va,
                    o.first,
                    !in_heap,
                    &mut ts,
                );
            }
            if in_heap {
                shard.stats.view_writes += 1;
                shard.stats.view_writes_image += 1;
                if old.is_none() && !shard.freed.is_empty() {
                    shard.freed.remove(&handle);
                }
                shard.insert_slot(handle, n);
            } else {
                shard.stats.view_writes_outside += 1;
                shard.stats.view_writes_outside_image += 1;
                shard.insert_outside(handle, n);
            }
            store();
            self.bump_view_gen(s_idx);
            shard.mark_written(handle);
            self.clear_unknown(&mut shard, handle);
            return true;
        }

        if in_heap {
            shard.stats.view_writes += 1;
            if old.is_some() {
                shard.remove_slot(handle);
            }
        } else {
            shard.stats.view_writes_outside += 1;
            if old.is_some() {
                shard.remove_outside(handle);
            }
        }
        if let Some(o) = old {
            let mut ts = None;
            self.lock_count(image_shard_index(o.image)).dec(
                o.image,
                o.va,
                o.first,
                !in_heap,
                &mut ts,
            );
        }
        store();
        self.bump_view_gen(s_idx);
        shard.mark_written(handle);
        self.clear_unknown(&mut shard, handle);
        true
    }

    fn cleared_impl(&self, at: u64, store: impl FnOnce()) {
        let s_idx = slot_shard_index(at);
        let mut shard = self.lock_slot(s_idx);
        let in_heap = heap_in_slice(&shard.heaps, at).is_some();
        if in_heap {
            shard.stats.view_writes += 1;
        } else {
            shard.stats.view_writes_outside += 1;
        }
        self.set_in_shard(&mut shard, SlotWrite { at, now: None, in_heap });
        store();
        self.bump_view_gen(s_idx);
        shard.mark_written(at);
        self.clear_unknown(&mut shard, at);
    }

    fn rewrite_impl(
        &self,
        at: u64,
        id: u64,
        old: &Tsharp,
        now: Option<(Tsharp, Slot)>,
        store: impl FnOnce() -> bool,
    ) -> bool {
        let s_idx = slot_shard_index(at);
        let mut shard = self.lock_slot(s_idx);
        // A slot no longer recorded for the handle (written over, freed, its heap gone since the
        // holders were taken) is not read: its memory may be gone.
        if !shard.holders.get(&id).is_some_and(|v| v.contains_key(&at)) {
            return false;
        }
        // Read as every recorded slot is (`crumbs::peek`), under the shard's lock our writes of it
        // take: a holder outside the heaps (a table write or view call into the title's own
        // memory) stays recorded after that memory is unmapped or protected, since only a heap
        // going drops holders. A slot that cannot be read is marked unknown and not written.
        let mut bytes = [0u8; SLOT as usize];
        if !crate::d3d12x::crumbs::peek(at, &mut bytes) {
            self.note_unknown(&mut shard, at);
            return false;
        }
        let held = words_of(&bytes);
        if held != *old {
            return false;
        }
        // A page readable but no longer writable (the title protects its own) refuses the store;
        // the slot keeps its words and the map records nothing, as for a slot it cannot read.
        if !store() {
            self.note_unknown(&mut shard, at);
            return false;
        }
        let in_heap = heap_in_slice(&shard.heaps, at).is_some();
        self.set_in_shard(&mut shard, SlotWrite { at, now: now.map(|n| n.1), in_heap });
        self.bump_view_gen(s_idx);
        shard.mark_written(at);
        self.clear_unknown(&mut shard, at);
        true
    }

    fn publish_view_impl(
        &self,
        handle: u64,
        va: u64,
        first: u32,
        image: u64,
        store: impl FnOnce(),
    ) -> bool {
        let started = Instant::now();
        let slot = Slot { va, first, image };
        let s_idx = slot_shard_index(handle);
        let mut shard = self.lock_slot(s_idx);
        let ns = started.elapsed().as_nanos() as u64;
        shard.stats.view_ns_max = shard.stats.view_ns_max.max(ns);
        let heap = heap_in_slice(&shard.heaps, handle);
        let in_heap = heap.is_some();
        let visible = heap.is_some_and(|(_, h)| h.visible);
        if in_heap {
            shard.stats.view_writes += 1;
            shard.stats.view_writes_image += 1;
        } else {
            shard.stats.view_writes_outside += 1;
            shard.stats.view_writes_outside_image += 1;
        }
        self.set_in_shard(&mut shard, SlotWrite { at: handle, now: Some(slot), in_heap });
        store();
        self.bump_view_gen(s_idx);
        shard.mark_written(handle);
        self.clear_unknown(&mut shard, handle);
        visible
    }

    fn copy_impl(&self, dst: u64, src: u64, bytes: usize) {
        let n_slots = bytes / SLOT as usize;
        if n_slots == 0 {
            return;
        }
        const STACK_SLOTS: usize = 64;
        if n_slots <= STACK_SLOTS {
            let mut stack_buf = [0u8; STACK_SLOTS * SLOT as usize];
            let moved = &mut stack_buf[..bytes];
            unsafe {
                std::ptr::copy_nonoverlapping(src as *const u8, moved.as_mut_ptr(), bytes);
            }
            let mut resolved = [None; STACK_SLOTS];
            for (k, piece) in moved.chunks_exact(SLOT as usize).enumerate() {
                resolved[k] = resolve(&words_of(piece));
            }
            self.apply_copied_slots(dst, src, moved, &resolved[..n_slots]);
            return;
        }
        let mut moved = vec![0u8; bytes];
        unsafe {
            std::ptr::copy_nonoverlapping(src as *const u8, moved.as_mut_ptr(), bytes);
        }
        let resolved: Vec<Option<Slot>> = moved
            .chunks_exact(SLOT as usize)
            .map(|piece| resolve(&words_of(piece)))
            .collect();
        self.apply_copied_slots(dst, src, &moved, &resolved);
    }

    fn apply_copied_slots(
        &self,
        dst: u64,
        src: u64,
        moved: &[u8],
        resolved: &[Option<Slot>],
    ) {
        let mut k = 0usize;
        let mut deltas = Vec::new();
        let mut count_ops = Vec::new();
        let mut dead_warns: Vec<(u64, u64, u64)> = Vec::new();
        while k < resolved.len() {
            let start_at = dst + k as u64 * SLOT;
            let block = start_at >> 11;
            let mut end_k = k + 1;
            while end_k < resolved.len() && ((dst + end_k as u64 * SLOT) >> 11) == block {
                end_k += 1;
            }
            let s_idx = slot_shard_index(start_at);
            let mut shard = self.lock_slot(s_idx);
            let last_at = dst + (end_k - 1) as u64 * SLOT;
            let all_in_heap = heap_in_slice(&shard.heaps, start_at)
                .is_some_and(|(hs, hh)| last_at + SLOT <= hs + hh.bytes);
            deltas.clear();
            for (offset, &now) in resolved[k..end_k].iter().enumerate() {
                let idx = k + offset;
                let at = dst + idx as u64 * SLOT;
                shard.stats.copy_slots += 1;
                // Checked for every copied slot: counting a copy that leaves the slot naming the same image and level again cost a third of this function's CPU.
                let mut dead_check = |shard: &mut SlotShard, now: Option<Slot>| {
                    if let Some(n) = now
                        && self.lock_count(image_shard_index(n.image)).is_destroyed(n.image)
                    {
                        shard.stats.copied_dead_whole += 1;
                        if shard.stats.copied_dead_whole <= 16 {
                            dead_warns.push((at, src + idx as u64 * SLOT, n.image));
                        }
                    }
                };
                let in_heap = all_in_heap || heap_in_slice(&shard.heaps, at).is_some();
                if in_heap {
                    shard.stats.copy_slots_image += u64::from(now.is_some());
                    if now.is_some() && !shard.freed.is_empty() {
                        shard.freed.remove(&at);
                    }
                    let old = match now {
                        Some(slot) => shard.insert_slot(at, slot),
                        None => shard.remove_slot(at),
                    };
                    if old.map(|o| (o.image, o.first)) != now.map(|n| (n.image, n.first)) {
                        dead_check(&mut shard, now);
                        deltas.push((old, now, false));
                    }
                } else {
                    shard.stats.copy_slots_outside += 1;
                    let old = match now {
                        Some(slot) => shard.insert_outside(at, slot),
                        None => shard.remove_outside(at),
                    };
                    if old.map(|o| (o.image, o.first)) != now.map(|n| (n.image, n.first)) {
                        dead_check(&mut shard, now);
                        deltas.push((old, now, true));
                    }
                }
                self.clear_unknown(&mut shard, at);
            }
            // Increment before writing bytes into the heap and decrement overwritten T#s after, so `trim_floor` (CountShard without SlotShard) never sees count 0 while live T# bytes sit in the heap.
            self.apply_count_incs(&deltas, &mut count_ops);
            let byte_off = k * SLOT as usize;
            let byte_len = (end_k - k) * SLOT as usize;
            unsafe {
                std::ptr::copy_nonoverlapping(
                    moved.as_ptr().add(byte_off),
                    start_at as *mut u8,
                    byte_len,
                );
            }
            self.bump_view_gen(s_idx);
            shard.mark_written_range(start_at, start_at + byte_len as u64);
            self.apply_count_decs(&deltas, &mut count_ops);
            drop(shard);
            k = end_k;
        }
        if !dead_warns.is_empty() {
            static DEAD_LOGGED: AtomicU64 = AtomicU64::new(0);
            for (at, src_at, image) in dead_warns {
                if DEAD_LOGGED.fetch_add(1, Ordering::Relaxed) < 16 {
                    tracing::warn!(
                        dst = format_args!("{at:#x}"),
                        src = format_args!("{src_at:#x}"),
                        image = format_args!("{image:#x}"),
                        frame = crate::frame::current(),
                        "texture residency: a descriptor copy moves a T# of a whole image already destroyed"
                    );
                }
            }
        }
    }

    fn image_id_impl(&self, handle: u64) -> u64 {
        let hs = self.handles[handle_shard_index(handle)]
            .0
            .read()
            .unwrap_or_else(|e| e.into_inner());
        hs.live.get(&handle).copied().unwrap_or_default()
    }

    #[cfg(test)]
    fn holders_impl(&self, id: u64) -> Vec<u64> {
        let mut out = Vec::new();
        for s in 0..SHARDS {
            let shard = self.lock_slot(s);
            if let Some(v) = shard.holders.get(&id) {
                for (&at, &entries) in v {
                    out.extend(std::iter::repeat_n(at, entries as usize));
                }
            }
        }
        out
    }

    fn held_by_impl(&self, id: u64) -> Vec<(u64, Tsharp)> {
        let mut out = Vec::new();
        for s in 0..SHARDS {
            let mut shard = self.lock_slot(s);
            let Some(v) = shard.holders.get(&id) else {
                continue;
            };
            let at: Vec<u64> = v.keys().copied().collect();
            for at in at {
                // Read as every recorded slot is (`crumbs::peek`), under the lock our writes of it
                // take: a holder outside the heaps can outlive its memory (only a heap going drops
                // holders). One that cannot be read is marked unknown and is no holder here, so
                // no show or release writes it.
                let mut bytes = [0u8; SLOT as usize];
                if crate::d3d12x::crumbs::peek(at, &mut bytes) {
                    out.push((at, words_of(&bytes)));
                } else {
                    self.note_unknown(&mut shard, at);
                }
            }
        }
        out
    }

    fn holders_total(&self) -> (usize, usize) {
        let mut ids = FastSet::default();
        let mut slots = 0;
        for s in 0..SHARDS {
            let shard = self.lock_slot(s);
            for (&id, v) in &shard.holders {
                ids.insert(id);
                slots += v.values().map(|&n| n as usize).sum::<usize>();
            }
        }
        (ids.len(), slots)
    }

    fn image_born_impl(&self, handle: u64) -> u64 {
        let h_idx = handle_shard_index(handle);
        let mut hs = self.handles[h_idx]
            .0
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let birth = {
            let b = hs.births.entry(handle).or_insert(0);
            *b += 1;
            *b
        };
        let id = self
            .next_id
            .fetch_add(1, Ordering::Relaxed)
            .checked_add(1)
            .expect("image identity exhausted");
        let prev_id = hs.live.insert(handle, id);
        {
            let mut cs = self.lock_count(image_shard_index(id));
            let entry = cs.entries.entry(id).or_default();
            entry.handle = handle;
            entry.birth = birth;
            entry.current = true;
            entry.destroyed = false;
        }
        if let Some(old_id) = prev_id {
            let mut cs = self.lock_count(image_shard_index(old_id));
            if let Some(e) = cs.entries.get_mut(&old_id) {
                e.current = false;
            }
            if cs.entries.get(&old_id).is_some_and(ImageEntry::is_empty) {
                cs.entries.remove(&old_id);
            }
        }
        id
    }

    fn take_zeroed_impl(&self) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        for c in 0..SHARDS {
            let mut cs = self.lock_count(c);
            if cs.zeroed.is_empty() {
                continue;
            }
            let zeroed = std::mem::take(&mut cs.zeroed);
            for (va, id) in zeroed {
                if let Some(e) = cs.entries.get(&id)
                    && e.current
                {
                    out.push((va, e.handle));
                }
            }
        }
        out
    }

    fn queue_zeroed_impl(&self, images: Vec<(u64, u64)>) {
        for piece in images.chunks(LOOKUPS) {
            let mut by_shard: [Vec<(u64, u64)>; SHARDS] = std::array::from_fn(|_| Vec::new());
            for &(va, h) in piece {
                let id = self.image_id_impl(h);
                by_shard[image_shard_index(id)].push((va, id));
            }
            for (c, batch) in by_shard.into_iter().enumerate() {
                if !batch.is_empty() {
                    self.lock_count(c).zeroed.extend(batch);
                }
            }
        }
    }

    fn named_of_impl(&self, images: &[u64]) -> Vec<(u32, bool, Option<u32>)> {
        let mut out = vec![(0u32, false, None); images.len()];
        let mut ids = Vec::with_capacity(LOOKUPS.min(images.len()));
        for (chunk_start, piece) in images.chunks(LOOKUPS).enumerate() {
            let base = chunk_start * LOOKUPS;
            let started = Instant::now();
            ids.clear();
            for (i, &h) in piece.iter().enumerate() {
                let id = self.image_id_impl(h);
                if id != 0 {
                    ids.push((image_shard_index(id), id, base + i));
                }
            }
            ids.sort_unstable_by_key(|&(s, _, _)| s);
            let mut k = 0;
            while k < ids.len() {
                let s = ids[k].0;
                let cs = self.lock_count(s);
                while k < ids.len() && ids[k].0 == s {
                    let (_, id, out_idx) = ids[k];
                    if let Some(e) = cs.entries.get(&id) {
                        let n = e.named;
                        out[out_idx] = (
                            n.slots,
                            n.slots != 0 && n.outside == n.slots,
                            (n.firsts != 0).then(|| n.firsts.trailing_zeros()),
                        );
                    }
                    k += 1;
                }
            }
            let us = started.elapsed().as_micros() as u64;
            self.lookup_us_max.fetch_max(us, Ordering::Relaxed);
        }
        out
    }

    fn shared_descriptor_impl(&self, a: u64, b: u64) {
        if a == b {
            return;
        }
        self.with_meta(|m| {
            let a_ok = self.lock_count(image_shard_index(a)).is_live_and_not_destroyed(a);
            let b_ok = self.lock_count(image_shard_index(b)).is_live_and_not_destroyed(b);
            if !a_ok || !b_ok {
                return;
            }
            let mut x = m.alias_of.get(&a).copied().unwrap_or(a);
            let mut y = m.alias_of.get(&b).copied().unwrap_or(b);
            if x == y {
                return;
            }
            if m.members.get(&x).map_or(1, HashSet::len)
                < m.members.get(&y).map_or(1, HashSet::len)
            {
                std::mem::swap(&mut x, &mut y);
            }
            let joined = m.members.remove(&y).unwrap_or_else(|| HashSet::from([y]));
            let group = m.members.entry(x).or_insert_with(|| HashSet::from([x]));
            m.alias_of.insert(x, x);
            for h in joined {
                m.alias_of.insert(h, x);
                group.insert(h);
            }
            let all: Vec<u64> = group.iter().copied().collect();
            self.has_aliases.store(true, Ordering::Release);
            self.tell_watched(all);
        });
    }

    fn watch_floor_impl(&self, handle: u64, va: u64) -> Option<u32> {
        let id = self.image_id_impl(handle);
        if id == 0 {
            return None;
        }
        self.watch_image(id, va, || self.caught_up())
    }

    fn watch_image(&self, id: u64, va: u64, caught_up: impl Fn() -> bool) -> Option<u32> {
        let aliased = || self.has_aliases.load(Ordering::Acquire) && self.with_meta(|m| m.alias_of.contains_key(&id));
        if aliased() {
            return None;
        }
        let floor = {
            let mut cs = self.lock_count(image_shard_index(id));
            if !cs.is_live_and_not_destroyed(id) || !caught_up() {
                return None;
            }
            let e = cs.entries.get_mut(&id)?;
            let floor = if e.named.slots != 0 { e.named.firsts.trailing_zeros() } else { u32::MAX };
            e.watch = floor;
            e.watch_va = va;
            floor
        };
        // An image that came to share a descriptor since the first look: `shared_descriptor_impl`
        // tells the watches it finds set, and one set after it looked is refused here.
        (!aliased()).then_some(floor)
    }

    fn take_lowered_impl(&self) -> Vec<(u64, u64, u32)> {
        if !self.floor_lowered.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut out = Vec::new();
        for c in 0..SHARDS {
            out.append(&mut self.lock_count(c).lowered);
        }
        out
    }

    /// The images of a group that now share a descriptor: a slot counted for one may sample
    /// another, so every watch among them is told as a slot naming level 0.
    fn tell_watched(&self, images: impl IntoIterator<Item = u64>) {
        for id in images {
            let mut cs = self.lock_count(image_shard_index(id));
            let Some(e) = cs.entries.get_mut(&id).filter(|e| e.watch != 0) else {
                continue;
            };
            e.watch = 0;
            let told = (e.watch_va, e.handle, 0);
            cs.lowered.push(told);
            self.floor_lowered.store(true, Ordering::Release);
        }
    }

    fn trim_floor_impl(&self, handle: u64) -> Option<u32> {
        let id = self.image_id_impl(handle);
        if id == 0 {
            return None;
        }
        if !self.has_aliases.load(Ordering::Acquire) {
            let cs = self.lock_count(image_shard_index(id));
            if !cs.is_live_and_not_destroyed(id) || !self.caught_up() {
                return None;
            }
            let finest = cs
                .entries
                .get(&id)
                .filter(|e| e.named.slots != 0)
                .map(|e| e.named.firsts.trailing_zeros());
            return Some(finest.unwrap_or(u32::MAX));
        }
        self.with_meta(|m| {
            let group = m.group(id);
            let aliased = m.alias_of.contains_key(&id);
            let mut shards: Vec<usize> = group.iter().map(|&g| image_shard_index(g)).collect();
            shards.sort_unstable();
            shards.dedup();
            let guards: Vec<_> = shards.iter().map(|&s| self.lock_count(s)).collect();
            let get = |gid: u64| -> Option<&ImageEntry> {
                let s = image_shard_index(gid);
                let pos = shards.binary_search(&s).unwrap();
                guards[pos].entries.get(&gid)
            };
            let ok = get(id).is_some_and(|e| e.current && !e.destroyed);
            if !ok || !self.caught_up() {
                return None;
            }
            let finest = group
                .iter()
                .filter_map(|&h| get(h))
                .filter(|e| e.named.slots != 0)
                .map(|e| e.named.firsts.trailing_zeros())
                .min();
            Some(match finest {
                Some(_) if aliased => 0,
                other => other.unwrap_or(u32::MAX),
            })
        })
    }

    fn lock_counts(&self, ids: impl Iterator<Item = u64>) -> LockedCounts<'_> {
        let mut shards: Vec<usize> = ids.map(image_shard_index).collect();
        shards.sort_unstable();
        shards.dedup();
        let guards = shards.iter().map(|&s| self.lock_count(s)).collect();
        LockedCounts { shards, guards }
    }

    fn destroy(&self, counts: &mut LockedCounts<'_>, id: u64) {
        let e = counts.entry_mut(id);
        if !e.destroyed {
            e.destroyed = true;
            self.destroyed_count.fetch_add(1, Ordering::Relaxed);
        }
        e.fell = None;
    }

    fn verdict_with_guards(
        &self,
        id: u64,
        group: &[u64],
        counts: &LockedCounts<'_>,
        seq_then: u64,
        seq_now: u64,
        now: Instant,
    ) -> Verdict {
        let get = |gid: u64| counts.entry(gid);
        let is_current = id != 0 && get(id).is_some_and(|e| e.current);
        let count = u32::from(
            group
                .iter()
                .any(|&h| get(h).is_some_and(|e| e.named.slots != 0)),
        );
        let since = group
            .iter()
            .filter_map(|&h| get(h).and_then(|e| e.fell))
            .max()
            .unwrap_or_else(|| now.checked_sub(GRACE).unwrap_or(now));
        if !is_current || !self.sure() || self.lost_destinations.load(Ordering::Acquire) {
            Verdict::Unsure
        } else if count != 0 {
            Verdict::Named
        } else if !may_go(count, since, seq_then, seq_now, now) {
            Verdict::Recent
        } else if self.behind.load(Ordering::Acquire)
            || issued().is_none_or(|next| self.drained.load(Ordering::Acquire) != next)
        {
            Verdict::Behind
        } else {
            Verdict::Go
        }
    }

    fn claim_all_impl(&self, images: &[u64], seq_then: u64, seq_now: u64) -> Verdict {
        if images.is_empty() {
            return Verdict::Go;
        }
        let now = Instant::now();
        let ids: Vec<u64> = images.iter().map(|&h| self.image_id_impl(h)).collect();
        let has_aliases = self.has_aliases.load(Ordering::Acquire);
        let verdict = if !has_aliases {
            let mut counts = self.lock_counts(ids.iter().copied());
            let v = ids
                .iter()
                .map(|&id| self.verdict_with_guards(id, &[id], &counts, seq_then, seq_now, now))
                .find(|v| *v != Verdict::Go)
                .unwrap_or(Verdict::Go);
            if v == Verdict::Go {
                for &id in &ids {
                    self.destroy(&mut counts, id);
                }
            }
            v
        } else {
            self.with_meta(|m| {
                let groups: Vec<Vec<u64>> = ids.iter().map(|&id| m.group(id)).collect();
                let mut counts = self.lock_counts(groups.iter().flatten().copied());
                let v = ids
                    .iter()
                    .zip(&groups)
                    .map(|(&id, g)| self.verdict_with_guards(id, g, &counts, seq_then, seq_now, now))
                    .find(|v| *v != Verdict::Go)
                    .unwrap_or(Verdict::Go);
                if v == Verdict::Go {
                    for &id in &ids {
                        self.destroy(&mut counts, id);
                    }
                }
                v
            })
        };
        match verdict {
            Verdict::Go => {}
            Verdict::Named => {
                self.claims_named.fetch_add(1, Ordering::Relaxed);
            }
            Verdict::Recent => {
                self.claims_recent.fetch_add(1, Ordering::Relaxed);
            }
            Verdict::Unsure => {
                self.claims_unsure.fetch_add(1, Ordering::Relaxed);
            }
            Verdict::Behind => {
                self.claims_behind.fetch_add(1, Ordering::Relaxed);
            }
        }
        verdict
    }

    fn title_freed_impl(&self, at: u64) {
        let started = Instant::now();
        let s_idx = slot_shard_index(at);
        let gen_before = self.slots[s_idx].0.view_gen.load(Ordering::Acquire);
        let mut bytes = [0u8; SLOT as usize];
        let peeked = crate::d3d12x::crumbs::peek(at, &mut bytes);
        let words = if peeked { words_of(&bytes) } else { [0; 8] };
        let resolved = if peeked { resolve(&words) } else { None };
        let mut note_unsure = false;
        {
            let mut shard = self.lock_slot(s_idx);
            shard.stats.title_frees += 1;
            let old = shard.get_slot(at).map(|slot| slot.image);
            if old.is_some() {
                shard.stats.title_freed_named += 1;
            }
            let mut deltas = Vec::with_capacity(1);
            let observed = if self.slots[s_idx].0.view_gen.load(Ordering::Relaxed) == gen_before {
                if peeked {
                    let in_heap = heap_in_slice(&shard.heaps, at).is_some();
                    let _ = self.observe_resolved_batched(&mut shard, SlotWrite { at, now: resolved, in_heap }, &mut deltas);
                    true
                } else {
                    self.note_unknown(&mut shard, at);
                    note_unsure = true;
                    false
                }
            } else {
                let (ok, _) =
                    self.observe_locked(&mut shard, at, &mut deltas);
                if !ok {
                    note_unsure = true;
                }
                ok
            };
            self.apply_count_deltas(&mut deltas);
            if observed
                && !shard.contains_slot(at)
                && let Some(id) = old
            {
                shard.freed.insert(at, id);
            }
            self.bump_view_gen(s_idx);
            shard.mark_written(at);
            let ns = started.elapsed().as_nanos() as u64;
            shard.stats.free_ns += ns;
            shard.stats.free_ns_max = shard.stats.free_ns_max.max(ns);
        }
        if note_unsure {
            self.note_unsure_since(Instant::now());
        }
    }

    fn destroyed_any_impl(&self, image: u64, why: &str) -> (u32, u64) {
        let id = self.image_id_impl(image);
        let n = self
            .lock_count(image_shard_index(id))
            .entries
            .get(&id)
            .map_or(0, |e| e.named.slots);
        if n == 0 {
            return (0, 0);
        }
        let total = self.with_meta(|m| {
            m.res.destroyed_named_any += 1;
            *m.named_why.entry(why.to_owned()).or_default() += 1;
            m.res.destroyed_named_any
        });
        (n, total)
    }

    fn gone_impl(&self, images: &[u64]) {
        let now = Instant::now();
        let mut gone_items = Vec::with_capacity(images.len());
        for &handle in images {
            let id = self.image_id_impl(handle);
            {
                let mut cs = self.lock_count(image_shard_index(id));
                let entry = cs.entries.entry(id).or_default();
                if !entry.destroyed {
                    entry.destroyed = true;
                    self.destroyed_count.fetch_add(1, Ordering::Relaxed);
                }
            }
            gone_items.push((now, id, handle));
        }
        self.with_meta(|m| m.gone.extend(gone_items));
    }

    fn forget_gone_impl(&self) {
        let now = Instant::now();
        loop {
            let batch: Vec<(u64, u64)> = self.with_meta(|m| {
                let mut out = Vec::new();
                while out.len() < LOOKUPS
                    && let Some(&(at, id, handle)) = m.gone.front()
                    && now.duration_since(at) >= KEPT_GONE
                {
                    m.gone.pop_front();
                    if let Some(group) = m.alias_of.remove(&id)
                        && let Some(members) = m.members.get_mut(&group)
                    {
                        members.remove(&id);
                        if members.len() <= 1 {
                            if let Some(&last) = members.iter().next() {
                                m.alias_of.remove(&last);
                            }
                            m.members.remove(&group);
                        }
                    }
                    if m.alias_of.is_empty() {
                        self.has_aliases.store(false, Ordering::Release);
                    }
                    out.push((id, handle));
                }
                out
            });
            if batch.is_empty() {
                return;
            }
            let mut ids = Vec::with_capacity(batch.len());
            for (id, handle) in batch {
                if handle != 0 {
                    let mut hs = self.handles[handle_shard_index(handle)]
                        .0
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    if hs.live.get(&handle) == Some(&id) {
                        hs.live.remove(&handle);
                    }
                }
                {
                    let mut cs = self.lock_count(image_shard_index(id));
                    let mut remove_entry = false;
                    if let Some(e) = cs.entries.get_mut(&id) {
                        e.current = false;
                        if e.destroyed {
                            e.destroyed = false;
                            self.destroyed_count.fetch_sub(1, Ordering::Relaxed);
                        }
                        e.fell = None;
                        e.handle = 0;
                        remove_entry = e.is_empty();
                    }
                    if remove_entry {
                        cs.entries.remove(&id);
                    }
                }
                ids.push(id);
            }
            crate::d3d12x::release_slots::forget(&ids);
        }
    }

    fn heap_made_impl(&self, start: u64, heap: Heap) {
        self.with_meta(|m| {
            m.t.heaps_made += 1;
            m.t.heaps_placed += u64::from(heap.placed);
            m.heaps.insert(start, heap);
            self.topology.fetch_add(1, Ordering::Release);
            if heap.placed {
                self.incomplete_heaps.store(true, Ordering::Release);
            }
            let snapshot: Arc<Vec<(u64, Heap)>> =
                Arc::new(m.heaps.iter().map(|(&k, &v)| (k, v)).collect());
            let end = start + heap.bytes;
            for s in 0..SHARDS {
                let mut shard = self.lock_slot(s);
                shard.heaps = Arc::clone(&snapshot);
                self.bump_view_gen(s);
                shard.mark_all_written();
                if shard.outside.is_empty() {
                    continue;
                }
                let inside: Vec<u64> = shard
                    .outside
                    .keys()
                    .copied()
                    .filter(|&at| at >= start && at < end)
                    .collect();
                for at in inside {
                    if let Some(slot) = shard.remove_outside(at) {
                        if !shard.freed.is_empty() {
                            shard.freed.remove(&at);
                        }
                        let displaced = shard.insert_slot(at, slot);
                        self.lock_count(image_shard_index(slot.image))
                            .move_outside_to_heap(slot.image);
                        if let Some(d) = displaced {
                            let mut ts = None;
                            self.lock_count(image_shard_index(d.image)).dec(
                                d.image,
                                d.va,
                                d.first,
                                false,
                                &mut ts,
                            );
                        }
                    }
                }
            }
        });
    }

    fn heap_gone_impl(&self, start: u64) {
        self.with_meta(|m| {
            let Some(h) = m.heaps.remove(&start) else {
                return;
            };
            m.t.heaps_gone += 1;
            self.topology.fetch_add(1, Ordering::Release);
            let snapshot: Arc<Vec<(u64, Heap)>> =
                Arc::new(m.heaps.iter().map(|(&k, &v)| (k, v)).collect());
            let end = start + h.bytes;
            let mut deltas = Vec::new();
            for s in 0..SHARDS {
                let mut shard = self.lock_slot(s);
                shard.heaps = Arc::clone(&snapshot);
                self.bump_view_gen(s);
                shard.mark_all_written();
                if !shard.unknown_slots.is_empty() {
                    let before = shard.unknown_slots.len();
                    shard.unknown_slots.retain(|&at| at < start || at >= end);
                    let removed = before - shard.unknown_slots.len();
                    if removed != 0 {
                        self.unknown_slots_count
                            .fetch_sub(removed, Ordering::Release);
                    }
                }
                if shard.slots.is_empty() {
                    continue;
                }
                let gone: Vec<u64> = shard
                    .slots
                    .keys()
                    .copied()
                    .filter(|&at| at >= start && at < end)
                    .collect();
                deltas.clear();
                for at in gone {
                    shard.stats.dropped += 1;
                    if let Some(old) = shard.remove_slot(at) {
                        deltas.push((Some(old), None, false));
                    }
                }
                self.apply_count_deltas(&mut deltas);
            }
        });
    }

    #[cfg(test)]
    fn table_copied_compact_impl(
        &self,
        copies: &[(u64, Tsharp)],
        lost: u64,
        next: u64,
        behind: bool,
        prev_behind: bool,
        prev_epoch: u64,
    ) {
        self.table_copied_compact_with(copies, lost, next, behind, prev_behind, prev_epoch, &[]);
    }

    /// `stragglers` are destinations of records a stalled ring shard held back (claimed before the previous drain read its counter), read back from the heap, which holds the newest copy (the stub stores to the heap before the ring).
    #[allow(clippy::too_many_arguments)]
    fn table_copied_compact_with(
        &self,
        copies: &[(u64, Tsharp)],
        lost: u64,
        next: u64,
        behind: bool,
        prev_behind: bool,
        prev_epoch: u64,
        stragglers: &[u64],
    ) {
        let started = Instant::now();
        if lost != 0 {
            self.table_lost.fetch_add(lost, Ordering::Release);
            self.lost_destinations.store(true, Ordering::Release);
            self.note_unsure_since(started);
            wake_reader();
        }
        let raw_count = copies.len();
        if !prev_behind {
            self.loss_pending.store(false, Ordering::Relaxed);
        }
        let lossy = prev_behind && self.loss_pending.load(Ordering::Relaxed);
        let (reread_len, note_unsure) = DRAIN_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            if copies.is_empty() {
                return (0usize, false);
            }
            if lossy || prev_epoch == 0 {
                let mut dirty = std::mem::take(&mut scratch.dirty);
                dirty.clear();
                dirty.extend(copies.iter().map(|r| r.0));
                dirty.sort_unstable();
                dirty.dedup();
                let len = dirty.len();
                let unsure = self.drain_dirty_sorted(&dirty, &mut scratch);
                scratch.dirty = dirty;
                return (len, unsure);
            }
            self.drain_compact_copies(copies, &mut scratch, prev_epoch, stragglers)
        });
        if lost != 0 {
            self.loss_pending.store(true, Ordering::Relaxed);
        }
        self.finish_table_copied(started, raw_count, reread_len, next, behind, note_unsure);
    }

    fn drain_compact_copies(
        &self,
        copies: &[(u64, Tsharp)],
        scratch: &mut DrainScratch,
        prev_epoch: u64,
        stragglers: &[u64],
    ) -> (usize, bool) {
        const NON_IMG_BIT: u32 = 1 << 31;
        scratch.stragglers.clear();
        scratch.stragglers.extend_from_slice(stragglers);
        scratch.stragglers.sort_unstable();
        scratch.stragglers.dedup();

        let DrainScratch {
            shard_buckets,
            compact_resolved,
            unaligned_nones,
            block_plans,
            raced_dsts,
            deltas,
            count_ops,
            resolve_cache,
            stragglers: backlog,
            ..
        } = scratch;

        raced_dsts.clear();

        let mut last_blk = u64::MAX;
        let mut last_s = 0usize;
        for (i, &(dst, ref words)) in copies.iter().enumerate() {
            let blk = slot_block(dst);
            let s_idx = if blk == last_blk {
                last_s
            } else {
                last_blk = blk;
                last_s = slot_shard_index(dst);
                last_s
            };
            let tag = if could_name(words) {
                i as u32
            } else {
                (i as u32) | NON_IMG_BIT
            };
            shard_buckets[s_idx].push((dst, tag));
        }

        // Sync ResolveCache once after `drain_batch` observed every record's `seq` publication;
        // any `view_written` that happened-before the title copied a T# is already visible here.
        resolve_cache.sync(crate::d3d12x::release_slots::view_gens());

        for s_idx in 0..SHARDS {
            let bucket = &mut shard_buckets[s_idx];
            if bucket.is_empty() {
                continue;
            }
            bucket.sort_unstable_by_key(|&(dst, _)| dst);

            block_plans.clear();
            compact_resolved.clear();
            unaligned_nones.clear();

            let n = bucket.len();
            let mut idx = 0usize;
            while idx < n {
                let b_start = idx;
                let first_dst = bucket[b_start].0;
                let blk = slot_block(first_dst);
                let mut b_end = b_start + 1;
                while b_end < n && slot_block(bucket[b_end].0) == blk {
                    b_end += 1;
                }
                idx = b_end;

                let resolved_start = compact_resolved.len() as u32;
                let unaligned_none_start = unaligned_nones.len() as u32;
                let mut none_mask = 0u64;
                let mut unaligned = 0u64;
                let mut count = 0u32;

                let mut k = b_start;
                while k < b_end {
                    let (dst, tag) = bucket[k];
                    let mut k_end = k + 1;

                    // A stalled shard's record for this slot may be older than one already taken:
                    // the slot is read back from the heap, with every record of the batch for it.
                    if !backlog.is_empty() && backlog.binary_search(&dst).is_ok() {
                        while k_end < b_end && bucket[k_end].0 == dst {
                            k_end += 1;
                        }
                        k = k_end;
                        raced_dsts.push(dst);
                        continue;
                    }

                    let resolved_entry = if k_end < b_end && bucket[k_end].0 == dst {
                        // Only different resolved outcomes for the same `dst` need a WC reread; identical payloads or non-image writes resolve unambiguously.
                        let first_res = if tag & NON_IMG_BIT != 0 {
                            None
                        } else {
                            resolve_cache.resolve(&copies[(tag & !NON_IMG_BIT) as usize].1)
                        };
                        let mut conflict = false;
                        while k_end < b_end && bucket[k_end].0 == dst {
                            let t2 = bucket[k_end].1;
                            let r2 = if t2 & NON_IMG_BIT != 0 {
                                None
                            } else {
                                resolve_cache.resolve(&copies[(t2 & !NON_IMG_BIT) as usize].1)
                            };
                            if r2 != first_res {
                                conflict = true;
                            }
                            k_end += 1;
                        }
                        k = k_end;
                        if conflict {
                            raced_dsts.push(dst);
                            continue;
                        }
                        first_res
                    } else {
                        k = k_end;
                        if tag & NON_IMG_BIT != 0 {
                            None
                        } else {
                            resolve_cache.resolve(&copies[tag as usize].1)
                        }
                    };

                    count += 1;
                    let align = dst & (SLOT - 1);
                    unaligned |= align;
                    if let Some((va, image, first)) = resolved_entry {
                        compact_resolved.push(CompactResolvedSlot {
                            dst,
                            va,
                            image,
                            first,
                        });
                    } else if align == 0 {
                        none_mask |= slot_bit(dst);
                    } else {
                        unaligned_nones.push(dst);
                    }
                }

                if count > 0 {
                    block_plans.push(BlockPlan {
                        blk,
                        first_dst,
                        last_dst: bucket[b_end - 1].0,
                        none_mask,
                        unaligned,
                        resolved_start,
                        resolved_end: compact_resolved.len() as u32,
                        unaligned_none_start,
                        unaligned_none_end: unaligned_nones.len() as u32,
                        raw_start: b_start as u32,
                        raw_end: b_end as u32,
                        count,
                    });
                }
            }

            if !block_plans.is_empty() {
                let mut shard = self.lock_slot(s_idx);
                if shard.written_blocks.len() > 64 {
                    shard.written_blocks.retain(|_, w| w.ep >= prev_epoch);
                }
                deltas.clear();
                let shard_fast_ok = shard.unknown_slots.is_empty() && shard.unaligned_slots == 0;
                let mut cached_heap: Option<(u64, u64)> = None;

                for pi in 0..block_plans.len() {
                    let plan = block_plans[pi];
                    // Only the slots a write of ours touched since `prev_epoch` are read back; the
                    // block's other records hold what the heap holds. A whole-shard write, or
                    // slots not on 32-byte bounds, read the batch's whole block back.
                    let raced = shard.raced_slots(plan.blk, prev_epoch);
                    let mut skip = 0u64;
                    if raced != 0 {
                        let whole = raced == u64::MAX || plan.unaligned != 0;
                        let mut prev = u64::MAX;
                        for &(dst, _) in &bucket[plan.raw_start as usize..plan.raw_end as usize] {
                            if dst != prev && (whole || raced & slot_bit(dst) != 0) {
                                raced_dsts.push(dst);
                            }
                            prev = dst;
                        }
                        if whole {
                            continue;
                        }
                        skip = raced;
                    }

                    let all_in_heap = if let Some((hs, he)) = cached_heap
                        && plan.first_dst >= hs
                        && plan.last_dst + SLOT <= he
                    {
                        true
                    } else if let Some((hs, hh)) = heap_in_slice(&shard.heaps, plan.first_dst) {
                        let he = hs + hh.bytes;
                        cached_heap = Some((hs, he));
                        plan.last_dst + SLOT <= he
                    } else {
                        false
                    };

                    if all_in_heap && shard_fast_ok && plan.unaligned == 0 {
                        let r_start = plan.resolved_start as usize;
                        let r_end = plan.resolved_end as usize;
                        let initial_mask = shard.block_mask.get(&plan.blk).copied().unwrap_or(0);
                        let mut clear_mask = initial_mask & plan.none_mask & !skip;
                        if r_start == r_end && clear_mask == 0 {
                            shard.stats.table_in_heap += u64::from(plan.count);
                            continue;
                        }
                        let mut mask = initial_mask;
                        if clear_mask != 0 {
                            let blk_base = plan.blk << 11;
                            mask &= !clear_mask;
                            while clear_mask != 0 {
                                let bit_idx = clear_mask.trailing_zeros();
                                clear_mask &= clear_mask - 1;
                                let dst = blk_base + u64::from(bit_idx) * SLOT;
                                if let Some(old) = shard.slots.remove(&dst) {
                                    shard.track(dst, Some(old), None);
                                    deltas.push((Some(old), None, false));
                                }
                            }
                        }
                        let img_count = (r_end - r_start) as u64;
                        for &r in &compact_resolved[r_start..r_end] {
                            let bit = slot_bit(r.dst);
                            if skip & bit != 0 {
                                continue;
                            }
                            if mask & bit != 0
                                && let Some(existing) = shard.slots.get_mut(&r.dst)
                            {
                                if existing.image == r.image
                                    && existing.first == r.first
                                    && existing.va == r.va
                                {
                                    continue;
                                }
                                let slot = Slot {
                                    va: r.va,
                                    image: r.image,
                                    first: r.first,
                                };
                                let old = std::mem::replace(existing, slot);
                                shard.track(r.dst, Some(old), Some(slot));
                                if (old.image, old.first) != (r.image, r.first) {
                                    deltas.push((Some(old), Some(slot), false));
                                }
                                continue;
                            }
                            if !shard.freed.is_empty() {
                                shard.freed.remove(&r.dst);
                            }
                            let slot = Slot {
                                va: r.va,
                                image: r.image,
                                first: r.first,
                            };
                            shard.slots.insert(r.dst, slot);
                            shard.track(r.dst, None, Some(slot));
                            mask |= bit;
                            deltas.push((None, Some(slot), false));
                        }
                        if mask != initial_mask {
                            shard.set_block_mask(plan.blk, mask);
                        }
                        shard.stats.table_in_heap += u64::from(plan.count);
                        shard.stats.table_image += img_count;
                    } else {
                        let r_start = plan.resolved_start as usize;
                        let r_end = plan.resolved_end as usize;
                        for &r in &compact_resolved[r_start..r_end] {
                            if skip & slot_bit(r.dst) != 0 {
                                continue;
                            }
                            let in_heap =
                                all_in_heap || heap_in_slice(&shard.heaps, r.dst).is_some();
                            shard.stats.table_in_heap += u64::from(in_heap);
                            let now = Some(Slot {
                                va: r.va,
                                image: r.image,
                                first: r.first,
                            });
                            let has_img = self.observe_resolved_batched(&mut shard, SlotWrite { at: r.dst, now, in_heap }, deltas);
                            shard.stats.table_image += u64::from(has_img);
                        }
                        let mut nm = plan.none_mask & !skip;
                        if nm != 0 {
                            let blk_base = plan.blk << 11;
                            while nm != 0 {
                                let bit_idx = nm.trailing_zeros();
                                nm &= nm - 1;
                                let dst = blk_base + u64::from(bit_idx) * SLOT;
                                let in_heap =
                                    all_in_heap || heap_in_slice(&shard.heaps, dst).is_some();
                                shard.stats.table_in_heap += u64::from(in_heap);
                                let _ = self.observe_resolved_batched(&mut shard, SlotWrite { at: dst, now: None, in_heap }, deltas);
                            }
                        }
                        let u_start = plan.unaligned_none_start as usize;
                        let u_end = plan.unaligned_none_end as usize;
                        for &dst in &unaligned_nones[u_start..u_end] {
                            let in_heap =
                                all_in_heap || heap_in_slice(&shard.heaps, dst).is_some();
                            shard.stats.table_in_heap += u64::from(in_heap);
                            let _ = self.observe_resolved_batched(&mut shard, SlotWrite { at: dst, now: None, in_heap }, deltas);
                        }
                    }
                }

                self.apply_count_deltas_buffered(deltas, count_ops);
                self.bump_view_gen(s_idx);
            }

            bucket.clear();
        }

        let mut raced = std::mem::take(&mut scratch.raced_dsts);
        if !raced.is_empty() {
            raced.sort_unstable();
            raced.dedup();
        }
        let reread_len = raced.len();
        let note_unsure = if raced.is_empty() {
            false
        } else {
            self.drain_dirty_sorted(&raced, scratch)
        };
        scratch.raced_dsts = raced;
        (reread_len, note_unsure)
    }

    fn finish_table_copied(
        &self,
        started: Instant,
        raw_count: usize,
        dirty_len: usize,
        next: u64,
        behind: bool,
        note_unsure: bool,
    ) {
        if note_unsure {
            self.note_unsure_since(Instant::now());
        }
        self.table_copies
            .fetch_add(raw_count as u64, Ordering::Relaxed);
        self.table_reread
            .fetch_add(dirty_len as u64, Ordering::Relaxed);
        self.behind.store(behind, Ordering::Release);
        self.drained.store(next, Ordering::Release);
        let ns = started.elapsed().as_nanos() as u64;
        self.drains.fetch_add(1, Ordering::Relaxed);
        self.drain_ns.fetch_add(ns, Ordering::Relaxed);
        self.drain_ns_max.fetch_max(ns, Ordering::Relaxed);
        self.drain_records_max
            .fetch_max(raw_count as u64, Ordering::Relaxed);
    }

    fn drain_dirty_sorted(
        &self,
        dirty: &[u64],
        scratch: &mut DrainScratch,
    ) -> bool {
        let dirty_len = dirty.len();
        let mut note_unsure = false;


        let mut idx = 0usize;
        while idx < dirty_len {
            let run_start = idx;
            let base_addr = dirty[run_start];
            let max_end_addr = base_addr.saturating_add((PEEK_SLOTS as u64) * SLOT);
            let mut run_end = idx + 1;
            while run_end < dirty_len {
                let prev = dirty[run_end - 1];
                let next = dirty[run_end];
                let contiguous = prev.checked_add(SLOT) == Some(next);
                let same_page = (prev >> 12) == (next >> 12);
                if (contiguous || same_page) && next.saturating_add(SLOT) <= max_end_addr {
                    run_end += 1;
                } else {
                    break;
                }
            }
            idx = run_end;
            let run_len = run_end - run_start;
            let run_bytes = (dirty[run_end - 1] - base_addr + SLOT) as usize;
            if scratch.buf.len() < run_bytes {
                scratch.buf.resize(run_bytes, 0);
            }

            // Snapshot `view_gen` for each 2 KiB block spanned by this run BEFORE peeking live
            // memory outside all locks.
            scratch.blocks.clear();
            let mut b = 0usize;
            while b < run_len {
                let first_addr = dirty[run_start + b];
                let blk = first_addr >> 11;
                let mut b_end = b + 1;
                while b_end < run_len && (dirty[run_start + b_end] >> 11) == blk {
                    b_end += 1;
                }
                let s_idx = slot_shard_index(first_addr);
                let gen_before = self.slots[s_idx].0.view_gen.load(Ordering::Acquire);
                scratch.blocks.push((s_idx, b, b_end, gen_before));
                b = b_end;
            }

            let peeked = crate::d3d12x::crumbs::peek(base_addr, &mut scratch.buf[..run_bytes]);
            if peeked {
                // Sync generations AFTER peeking memory so any `view_written` that happened-before
                // a descriptor store we just read invalidates stale negative/positive cache lines.
                scratch
                    .resolve_cache
                    .sync(crate::d3d12x::release_slots::view_gens());
                scratch.resolved.clear();
                for k in 0..run_len {
                    let dst = dirty[run_start + k];
                    let off = (dst - base_addr) as usize;
                    let raw = &scratch.buf[off..off + SLOT as usize];
                    let words = words_of(raw);
                    let entry = match scratch.resolve_cache.resolve(&words) {
                        Some((va, image, first)) => ResolvedSlot::some(dst, off, va, image, first),
                        None => ResolvedSlot::none(dst, off),
                    };
                    scratch.resolved.push(entry);
                }

                let mut own_bumps = [0u64; SHARDS];
                for bi in 0..scratch.blocks.len() {
                    let (s_idx, b_start, b_end, gen_before) = scratch.blocks[bi];
                    let first_dst = scratch.resolved[b_start].dst;
                    let last_dst = scratch.resolved[b_end - 1].dst;
                    let blk = slot_block(first_dst);
                    let mut block_has_some = false;
                    let mut block_unaligned = 0u64;
                    for k in b_start..b_end {
                        let r = scratch.resolved[k];
                        block_has_some |= r.is_some();
                        block_unaligned |= r.dst & (SLOT - 1);
                    }
                    let mut shard = self.lock_slot(s_idx);
                    scratch.deltas.clear();
                    let all_in_heap = heap_in_slice(&shard.heaps, first_dst)
                        .is_some_and(|(hs, hh)| last_dst + SLOT <= hs + hh.bytes);
                    if self.slots[s_idx].0.view_gen.load(Ordering::Relaxed)
                        == gen_before.wrapping_add(own_bumps[s_idx])
                    {
                        if all_in_heap
                            && shard.unknown_slots.is_empty()
                            && block_unaligned == 0
                            && shard.unaligned_slots == 0
                        {
                            let initial_mask = shard.block_mask.get(&blk).copied().unwrap_or(0);
                            if !block_has_some && initial_mask == 0 {
                                shard.stats.table_in_heap += (b_end - b_start) as u64;
                                continue;
                            }
                            let mut mask = initial_mask;
                            let mut img_count = 0u64;
                            for k in b_start..b_end {
                                let r = scratch.resolved[k];
                                let bit = slot_bit(r.dst);
                                if r.is_some() {
                                    img_count += 1;
                                    if mask & bit != 0
                                        && let Some(existing) = shard.slots.get_mut(&r.dst)
                                    {
                                        if existing.image == r.image
                                            && existing.first == r.first
                                            && existing.va == r.va
                                        {
                                            continue;
                                        }
                                        let slot = Slot {
                                            va: r.va,
                                            image: r.image,
                                            first: r.first,
                                        };
                                        let old = std::mem::replace(existing, slot);
                                        shard.track(r.dst, Some(old), Some(slot));
                                        if (old.image, old.first) != (r.image, r.first) {
                                            scratch.deltas.push((Some(old), Some(slot), false));
                                        }
                                        continue;
                                    }
                                    if !shard.freed.is_empty() {
                                        shard.freed.remove(&r.dst);
                                    }
                                    let slot = Slot {
                                        va: r.va,
                                        image: r.image,
                                        first: r.first,
                                    };
                                    shard.slots.insert(r.dst, slot);
                                    shard.track(r.dst, None, Some(slot));
                                    mask |= bit;
                                    scratch.deltas.push((None, Some(slot), false));
                                } else if mask & bit != 0 {
                                    mask &= !bit;
                                    if let Some(old) = shard.slots.remove(&r.dst) {
                                        shard.track(r.dst, Some(old), None);
                                        scratch.deltas.push((Some(old), None, false));
                                    }
                                }
                            }
                            if mask != initial_mask {
                                shard.set_block_mask(blk, mask);
                            }
                            shard.stats.table_in_heap += (b_end - b_start) as u64;
                            shard.stats.table_image += img_count;
                        } else {
                            for k in b_start..b_end {
                                let r = scratch.resolved[k];
                                let in_heap =
                                    all_in_heap || heap_in_slice(&shard.heaps, r.dst).is_some();
                                shard.stats.table_in_heap += u64::from(in_heap);
                                let now = r.is_some().then_some(Slot {
                                    va: r.va,
                                    image: r.image,
                                    first: r.first,
                                });
                                let has_img = self.observe_resolved_batched(&mut shard, SlotWrite { at: r.dst, now, in_heap }, &mut scratch.deltas);
                                shard.stats.table_image += u64::from(has_img);
                            }
                        }
                    } else {
                        // Rare race: a view/copy/free mutated this 2 KiB block while we peeked.
                        // Re-peek just this block (<= 2 KiB) while holding only this 1 shard.
                        let blk_len = b_end - b_start;
                        let blk_bytes = (last_dst - first_dst + SLOT) as usize;
                        let mut re_buf = [0u8; 64 * SLOT as usize];
                        let re_read = blk_len > 1
                            && blk_bytes <= re_buf.len()
                            && crate::d3d12x::crumbs::peek(first_dst, &mut re_buf[..blk_bytes]);
                        for k in 0..blk_len {
                            let dst = dirty[run_start + b_start + k];
                            let in_heap =
                                all_in_heap || heap_in_slice(&shard.heaps, dst).is_some();
                            shard.stats.table_in_heap += u64::from(in_heap);
                            if re_read {
                                let off = (dst - first_dst) as usize;
                                let raw = &re_buf[off..off + SLOT as usize];
                                let words = words_of(raw);
                                if !could_name(&words)
                                    && !(if in_heap {
                                        shard.contains_slot(dst)
                                    } else {
                                        shard.outside.contains_key(&dst)
                                    })
                                {
                                    self.clear_unknown(&mut shard, dst);
                                } else {
                                    let now = resolve(&words);
                                    let has_img = self.observe_resolved_batched(&mut shard, SlotWrite { at: dst, now, in_heap }, &mut scratch.deltas);
                                    shard.stats.table_image += u64::from(has_img);
                                }
                            } else {
                                let (ok, has_img) = self.observe_locked(
                                    &mut shard,
                                    dst,
                                    &mut scratch.deltas,
                                );
                                if !ok {
                                    note_unsure = true;
                                }
                                shard.stats.table_image += u64::from(ok && has_img);
                            }
                        }
                    }
                    self.apply_count_deltas_buffered(&mut scratch.deltas, &mut scratch.count_ops);
                    self.bump_view_gen(s_idx);
                    own_bumps[s_idx] += 1;
                }
            } else {
                for bi in 0..scratch.blocks.len() {
                    let (s_idx, b_start, b_end, _) = scratch.blocks[bi];
                    let mut shard = self.lock_slot(s_idx);
                    scratch.deltas.clear();
                    for k in b_start..b_end {
                        let dst = dirty[run_start + k];
                        let in_heap = heap_in_slice(&shard.heaps, dst).is_some();
                        shard.stats.table_in_heap += u64::from(in_heap);
                        let (ok, has_img) = self.observe_locked(
                            &mut shard,
                            dst,
                            &mut scratch.deltas,
                        );
                        if !ok {
                            note_unsure = true;
                        }
                        shard.stats.table_image += u64::from(ok && has_img);
                    }
                    self.apply_count_deltas_buffered(&mut scratch.deltas, &mut scratch.count_ops);
                    self.bump_view_gen(s_idx);
                }
            }
        }
        note_unsure
    }

    fn snapshot_totals_and_res(&self) -> (Totals, Res, usize, usize, usize) {
        let mut t = self.with_meta(|m| m.t);
        let mut r = self.with_meta(|m| m.res);
        let mut map_slots = 0usize;
        let mut outside_slots = 0usize;
        for s in 0..SHARDS {
            let shard = self.lock_slot(s);
            map_slots += shard.slots.len();
            outside_slots += shard.outside.len();
            let st = shard.stats;
            t.view_writes += st.view_writes;
            t.view_writes_image += st.view_writes_image;
            t.view_writes_outside += st.view_writes_outside;
            t.view_writes_outside_image += st.view_writes_outside_image;
            t.copy_slots += st.copy_slots;
            t.copy_slots_image += st.copy_slots_image;
            t.copy_slots_outside += st.copy_slots_outside;
            t.table_in_heap += st.table_in_heap;
            t.table_image += st.table_image;
            t.dropped += st.dropped;
            t.outside_dropped += st.outside_dropped;
            r.title_frees += st.title_frees;
            r.title_freed_named += st.title_freed_named;
            r.free_ns += st.free_ns;
            r.free_ns_max = r.free_ns_max.max(st.free_ns_max);
            r.view_ns_max = r.view_ns_max.max(st.view_ns_max);
            r.copied_dead_whole += st.copied_dead_whole;
        }
        t.table_copies = self.table_copies.load(Ordering::Relaxed);
        t.table_reread = self.table_reread.load(Ordering::Relaxed);
        t.table_lost = self.table_lost.load(Ordering::Relaxed);
        r.view_refused = self.view_refused.load(Ordering::Relaxed);
        r.claims_named = self.claims_named.load(Ordering::Relaxed);
        r.claims_recent = self.claims_recent.load(Ordering::Relaxed);
        r.claims_unsure = self.claims_unsure.load(Ordering::Relaxed);
        r.claims_behind = self.claims_behind.load(Ordering::Relaxed);
        r.drains = self.drains.load(Ordering::Relaxed);
        r.drain_ns = self.drain_ns.load(Ordering::Relaxed);
        r.drain_ns_max = self.drain_ns_max.load(Ordering::Relaxed);
        r.drain_records_max = self.drain_records_max.load(Ordering::Relaxed);
        r.lookup_us_max = r
            .lookup_us_max
            .max(self.lookup_us_max.load(Ordering::Relaxed));
        let destroyed = self.destroyed_count.load(Ordering::Relaxed);
        (t, r, map_slots, outside_slots, destroyed)
    }

    fn rescan_impl(&self) -> bool {
        const RESCAN_CHUNK: usize = PEEK_SLOTS * SLOT as usize;
        let start = Instant::now();
        // Drain any in-flight `table_copied` batch through the loss point before snapshotting
        // `table_lost` and scanning `heaps`, so no pre-loss copy applies after reconciliation.
        drain_tables();
        let (loss, topology, heaps) = self.with_meta(|m| {
            (
                self.table_lost.load(Ordering::Acquire),
                self.topology.load(Ordering::Acquire),
                m.heaps.clone(),
            )
        });
        let mut outside = Vec::new();
        for s in 0..SHARDS {
            let shard = self.lock_slot(s);
            if shard.unknown_slots.is_empty() {
                continue;
            }
            for &at in &shard.unknown_slots {
                if heap_of(&heaps, at).is_none() {
                    outside.push(at);
                }
            }
        }
        let mut complete = true;
        let mut fixed = 0u64;
        let mut chunk_buf = vec![0u8; RESCAN_CHUNK];
        let mut block_buf = [0u8; 2048];
        let mut block_meta: Vec<(u64, usize, usize, u64)> = Vec::with_capacity(RESCAN_CHUNK / 2048 + 2);
        let mut resolved: Vec<Option<Slot>> = Vec::with_capacity(PEEK_SLOTS);
        let mut resolve_cache = ResolveCache::default();
        let mut deltas = Vec::new();

        'heaps: for (&base, h) in &heaps {
            let end = base + h.bytes;
            let mut at = base;
            while at < end {
                if self.topology.load(Ordering::Acquire) != topology {
                    complete = false;
                    break 'heaps;
                }
                let next_chunk = ((at >> 16) + 1) << 16;
                let chunk_end = end.min(next_chunk).min(at + RESCAN_CHUNK as u64);
                let chunk_len = (chunk_end - at) as usize;

                // Snapshot each 2 KiB block's `view_gen` BEFORE reading live memory outside locks.
                block_meta.clear();
                let mut blk_at = at;
                while blk_at < chunk_end {
                    let next_blk = ((blk_at >> 11) + 1) << 11;
                    let n = (chunk_end.min(next_blk) - blk_at).min(block_buf.len() as u64) as usize;
                    let s_idx = slot_shard_index(blk_at);
                    let gen_before = self.slots[s_idx].0.view_gen.load(Ordering::Acquire);
                    block_meta.push((blk_at, n, s_idx, gen_before));
                    blk_at += n as u64;
                }

                let chunk_ok = crate::d3d12x::crumbs::peek(at, &mut chunk_buf[..chunk_len]);

                if chunk_ok {
                    let slots_in_chunk = chunk_len / SLOT as usize;
                    let parts = if par_look_enabled() {
                        (slots_in_chunk / 512).clamp(1, 4)
                    } else {
                        1
                    };
                    let gens = crate::d3d12x::release_slots::view_gens();
                    resolve_cache.sync(gens);
                    resolved.clear();
                    if parts == 1 {
                        for b in chunk_buf[..chunk_len].chunks_exact(SLOT as usize) {
                            let words = words_of(b);
                            let slot = if !could_name(&words) {
                                None
                            } else {
                                resolve_cache
                                    .resolve(&words)
                                    .map(|(va, image, first)| Slot { va, image, first })
                            };
                            resolved.push(slot);
                        }
                    } else {
                        // Y1 (yotikz `look_at_slots`, adapted): the generation
                        // pair is read here, on this thread; each part then
                        // resolves its slots with a cache of its own, synced to
                        // those generations. Parts join in slot order, so
                        // `resolved` is what the serial loop above produced.
                        fn look_part(bytes: &[u8], gens: (u64, u64)) -> Vec<Option<Slot>> {
                            let mut cache = ResolveCache::default();
                            cache.sync(gens);
                            let mut out = Vec::with_capacity(bytes.len() / SLOT as usize);
                            for b in bytes.chunks_exact(SLOT as usize) {
                                let words = words_of(b);
                                out.push(if !could_name(&words) {
                                    None
                                } else {
                                    cache
                                        .resolve(&words)
                                        .map(|(va, image, first)| Slot { va, image, first })
                                });
                            }
                            out
                        }
                        let per_part = slots_in_chunk.div_ceil(parts);
                        let bytes = &chunk_buf[..slots_in_chunk * SLOT as usize];
                        std::thread::scope(|s| {
                            let mut rest = Vec::new();
                            let mut lo = per_part;
                            while lo < slots_in_chunk {
                                let hi = (lo + per_part).min(slots_in_chunk);
                                let part = &bytes[lo * SLOT as usize..hi * SLOT as usize];
                                rest.push(s.spawn(move || look_part(part, gens)));
                                lo = hi;
                            }
                            resolved.extend(look_part(
                                &bytes[..per_part.min(slots_in_chunk) * SLOT as usize],
                                gens,
                            ));
                            for part in rest {
                                resolved.extend(
                                    part.join().unwrap_or_else(|e| std::panic::resume_unwind(e)),
                                );
                            }
                        });
                    }
                }

                for &(b_at, n, s_idx, mut gen_before) in &block_meta {
                    let slot_count = n / SLOT as usize;
                    let mut fallback_resolved = [None; 64];
                    let piece_slice: &[u8];
                    let slot_slice: &[Option<Slot>];

                    if chunk_ok {
                        let off = (b_at - at) as usize;
                        piece_slice = &chunk_buf[off..off + n];
                        let s_off = off / SLOT as usize;
                        slot_slice = &resolved[s_off..s_off + slot_count];
                    } else {
                        gen_before = self.slots[s_idx].0.view_gen.load(Ordering::Acquire);
                        let ok = crate::d3d12x::crumbs::peek(b_at, &mut block_buf[..n]);
                        if !ok {
                            complete = false;
                            continue;
                        }
                        resolve_cache.sync(crate::d3d12x::release_slots::view_gens());
                        for (k, b) in block_buf[..n].chunks_exact(SLOT as usize).enumerate() {
                            let words = words_of(b);
                            fallback_resolved[k] = if !could_name(&words) {
                                None
                            } else {
                                resolve_cache
                                    .resolve(&words)
                                    .map(|(va, image, first)| Slot { va, image, first })
                            };
                        }
                        piece_slice = &block_buf[..n];
                        slot_slice = &fallback_resolved[..slot_count];
                    }

                    let block_has_some = slot_slice.iter().any(Option::is_some);
                    let mut shard = self.lock_slot(s_idx);
                    if self.topology.load(Ordering::Acquire) != topology {
                        complete = false;
                        break 'heaps;
                    }
                    let view_raced = self.slots[s_idx].0.view_gen.load(Ordering::Relaxed) != gen_before;
                    let blk = slot_block(b_at);

                    if !view_raced
                        && shard.unknown_slots.is_empty()
                        && shard.unaligned_slots == 0
                        && (b_at & (SLOT - 1)) == 0
                    {
                        let initial_mask = shard.block_mask.get(&blk).copied().unwrap_or(0);
                        if !block_has_some && initial_mask == 0 {
                            continue;
                        }
                        deltas.clear();
                        let mut mask = initial_mask;
                        let mut changed_bits = 0u64;
                        for (k, &now) in slot_slice.iter().enumerate() {
                            let a = b_at + k as u64 * SLOT;
                            let bit = slot_bit(a);
                            match now {
                                Some(slot) => {
                                    if mask & bit != 0
                                        && let Some(existing) = shard.slots.get_mut(&a)
                                    {
                                        if existing.image == slot.image
                                            && existing.first == slot.first
                                            && existing.va == slot.va
                                        {
                                            continue;
                                        }
                                        let old = std::mem::replace(existing, slot);
                                        shard.track(a, Some(old), Some(slot));
                                        changed_bits |= bit;
                                        fixed += u64::from(old.image != slot.image);
                                        if (old.image, old.first) != (slot.image, slot.first) {
                                            deltas.push((Some(old), Some(slot), false));
                                        }
                                        continue;
                                    }
                                    if !shard.freed.is_empty() {
                                        shard.freed.remove(&a);
                                    }
                                    shard.slots.insert(a, slot);
                                    shard.track(a, None, Some(slot));
                                    mask |= bit;
                                    changed_bits |= bit;
                                    fixed += 1;
                                    deltas.push((None, Some(slot), false));
                                }
                                None => {
                                    if mask & bit != 0 {
                                        mask &= !bit;
                                        if let Some(old) = shard.slots.remove(&a) {
                                            shard.track(a, Some(old), None);
                                            changed_bits |= bit;
                                            fixed += 1;
                                            deltas.push((Some(old), None, false));
                                        }
                                    }
                                }
                            }
                        }
                        if mask != initial_mask {
                            shard.set_block_mask(blk, mask);
                        }
                        if changed_bits != 0 {
                            self.apply_count_deltas(&mut deltas);
                            self.bump_view_gen(s_idx);
                            let ep = DRAIN_EPOCH.load(Ordering::Acquire);
                            shard.written_blocks.entry(blk).or_default().mark(ep, changed_bits);
                        }
                    } else {
                        let unknown_before = shard.unknown_slots.len();
                        let mut re_buf = [0u8; 2048];
                        let live_slice = if view_raced {
                            let ok = crate::d3d12x::crumbs::peek(b_at, &mut re_buf[..n]);
                            if !ok {
                                complete = false;
                                continue;
                            }
                            &re_buf[..n]
                        } else {
                            piece_slice
                        };
                        deltas.clear();
                        let mut changed_bits = 0u64;
                        let mut any_unaligned = false;
                        for (k, b) in live_slice.chunks_exact(SLOT as usize).enumerate() {
                            let a = b_at + k as u64 * SLOT;
                            let before = shard.slots.get(&a).map(|slot| slot.image);
                            let words = words_of(b);
                            let now = if view_raced {
                                if !could_name(&words) { None } else { resolve(&words) }
                            } else {
                                slot_slice[k]
                            };
                            let _ = self.observe_resolved_batched(
                                &mut shard,
                                SlotWrite {
                                    at: a,
                                    now,
                                    in_heap: true,
                                },
                                &mut deltas,
                            );
                            if before != shard.slots.get(&a).map(|slot| slot.image) {
                                fixed += 1;
                                if (a & (SLOT - 1)) == 0 {
                                    changed_bits |= slot_bit(a);
                                } else {
                                    any_unaligned = true;
                                }
                            }
                        }
                        let unknown_changed = shard.unknown_slots.len() != unknown_before;
                        self.apply_count_deltas(&mut deltas);
                        if changed_bits != 0 || any_unaligned || unknown_changed {
                            self.bump_view_gen(s_idx);
                            if any_unaligned || unknown_changed {
                                shard.mark_written_range(b_at, b_at + n as u64);
                            } else {
                                let ep = DRAIN_EPOCH.load(Ordering::Acquire);
                                shard.written_blocks.entry(blk).or_default().mark(ep, changed_bits);
                            }
                        }
                    }
                }
                at = chunk_end;
            }
        }
        for &at in &outside {
            let s_idx = slot_shard_index(at);
            let mut shard = self.lock_slot(s_idx);
            if shard.unknown_slots.contains(&at) {
                deltas.clear();
                let (ok, _) =
                    self.observe_locked(&mut shard, at, &mut deltas);
                self.apply_count_deltas(&mut deltas);
                self.bump_view_gen(s_idx);
                shard.mark_written(at);
                complete &= ok;
            }
        }
        let us = start.elapsed().as_micros() as u64;
        let sure = self.with_meta(|m| {
            m.res.rescans += 1;
            m.res.rescan_us_max = m.res.rescan_us_max.max(us);
            m.res.rescan_fixed += fixed;
            if self.topology.load(Ordering::Acquire) != topology
                || self.table_lost.load(Ordering::Acquire) != loss
            {
                return false;
            }
            self.incomplete_heaps.store(!complete, Ordering::Release);
            if !complete || self.unknown_slots_count.load(Ordering::Acquire) != 0 {
                return false;
            }
            self.sure_through.store(loss, Ordering::Release);
            self.lost_destinations.store(false, Ordering::Release);
            std::sync::atomic::fence(Ordering::SeqCst);
            if self.table_lost.load(Ordering::Acquire) != loss {
                self.lost_destinations.store(true, Ordering::Release);
                return false;
            }
            if let Some(since) = m.unsure_since.take() {
                m.res.unsure_us += since.elapsed().as_micros() as u64;
            }
            true
        });
        tracing::debug!(us, fixed, sure, "slot map: heap reconciliation");
        sure
    }
}

/// A view call of ours stores `words` at `handle`; `store` does the store, under the shard's lock.
/// Refused (false, nothing stored) when `words` name an image already let go ([`claim_all`]): the
/// caller makes the view again.
pub(crate) fn written(handle: u64, words: &Tsharp, store: impl FnOnce()) -> bool {
    map().written_impl(handle, words, store)
}

/// Stores at `at` words the map follows under no image (a streamed texture handle's set-0 index, NV06 g): what the map recorded there goes with its image's count, and the words are not resolved, since a Store view may have held the same index.
pub(crate) fn cleared(at: u64, store: impl FnOnce()) {
    map().cleared_impl(at, store)
}

pub(crate) fn publish_view(
    handle: u64,
    va: u64,
    first: u32,
    image: u64,
    store: impl FnOnce(),
) -> bool {
    map().publish_view_impl(handle, va, first, image, store)
}

/// The bit that marks a map key as a streamed handle (NV06): the reverse index ([`holders_of`]) is kept for these keys only; ids of [`image_born`] count up from 1 and never reach it.
pub(crate) const HANDLE_IMAGE: u64 = crate::d3d12x::streamed_textures::handles::HANDLE;

/// The map key of streamed handle `handle` is the handle itself: one key per handle, not per host texture, so a slot written before its first show is found at that show.
#[inline]
pub(crate) fn handle_image(handle: u64) -> u64 {
    debug_assert!(crate::d3d12x::streamed_textures::handles::is_handle(handle));
    handle
}

/// Entered under [`handle_image`], so the title's own copies of the words count for the handle too; `store` runs under the shard's lock so no copy is made between the write and its entry.
pub(crate) fn publish_handle_view(
    at: u64,
    words: Tsharp,
    va: u64,
    first: u32,
    handle: u64,
    store: impl FnOnce(),
) -> bool {
    let id = handle_image(handle);
    crate::d3d12x::release_slots::view_written(&words, va, first, id);
    publish_view(at, va, first, id, store)
}

/// Rewrites the slot at `at` only if it still holds `old` (the title may have written it since the holders were taken), compared under the shard's lock; a slot whose store is refused is marked unknown.
/// The title's table writers store without our lock, so a store of theirs between the compare and `store` is overwritten (not seen in any run; the bound checker reports such a slot).
pub(crate) fn rewrite_handle_slot(
    at: u64,
    old: &Tsharp,
    now: Option<(Tsharp, u64, u32)>,
    handle: u64,
    store: impl FnOnce() -> bool,
) -> bool {
    let id = handle_image(handle);
    let now = now.map(|(words, va, first)| {
        crate::d3d12x::release_slots::view_written(&words, va, first, id);
        (
            words,
            Slot {
                va,
                image: id,
                first,
            },
        )
    });
    map().rewrite_impl(at, id, old, now, store)
}

pub(crate) fn held_by(handle: u64) -> Vec<(u64, Tsharp)> {
    map().held_by_impl(handle_image(handle))
}

pub(crate) fn copy(dst: u64, src: u64, bytes: usize) {
    map().copy_impl(dst, src, bytes);
}

pub(crate) fn take_zeroed() -> Vec<(u64, u64)> {
    map().take_zeroed_impl()
}

pub(crate) fn queue_zeroed(images: Vec<(u64, u64)>) {
    map().queue_zeroed_impl(images);
}

pub(crate) fn counts_of(images: &[u64]) -> Vec<u32> {
    named_of(images).into_iter().map(|n| n.0).collect()
}

pub(crate) fn named_of(images: &[u64]) -> Vec<(u32, bool, Option<u32>)> {
    map().named_of_impl(images)
}

pub(crate) fn shared_descriptor(a: u64, b: u64) {
    if a == b {
        return;
    }
    map().shared_descriptor_impl(a, b);
}

pub(crate) fn trim_floor(handle: u64) -> Option<u32> {
    map().trim_floor_impl(handle)
}

/// The floor and the watch are set under one hold of the image's counts, so no slot is counted between the two. `None` when the image is not tracked, table writes are not all applied, a holder is not known, or it shares a descriptor.
pub(crate) fn watch_floor(handle: u64, va: u64) -> Option<u32> {
    map().watch_floor_impl(handle, va)
}

pub(crate) fn take_lowered() -> Vec<(u64, u64, u32)> {
    map().take_lowered_impl()
}

pub(crate) fn wake() {
    if let Some(t) = LOOKS.get() {
        t.unpark();
    }
}

pub(crate) fn claim_all(images: &[u64], seq_then: u64, seq_now: u64) -> Verdict {
    map().claim_all_impl(images, seq_then, seq_now)
}

/// A free slot names nothing. Called on the title's thread after its free-list publication.
pub(crate) fn title_freed(at: u64) {
    crate::d3d12x::bindless_split::mark_dirty_slot(at);
    map().title_freed_impl(at);
}

pub(crate) fn destroyed_any(image: u64, why: &str) {
    let (n, total) = map().destroyed_any_impl(image, why);
    if n != 0 && total <= 16 {
        tracing::warn!(
            image = format_args!("{image:#x}"),
            slots = n,
            why,
            "texture residency: an image a slot names is taken out"
        );
    }
}

const KEPT_GONE: Duration = Duration::from_secs(60);

pub(crate) fn gone(images: &[u64]) {
    map().gone_impl(images);
}

fn forget_gone() {
    map().forget_gone_impl();
}

pub(crate) fn image_born(image: u64) {
    let _ = map().image_born_impl(image);
}

pub(crate) fn image_id(handle: u64) -> u64 {
    map().image_id_impl(handle)
}

pub(crate) fn res_pass(f: impl FnOnce(&mut Res)) {
    map().with_meta(|m| f(&mut m.res));
}

pub(crate) fn heap_made(desc: [u32; 4], start: u64, bytes: u64, placed: bool) {
    if desc[0] != 0 || bytes == 0 {
        return;
    }
    let heap = Heap {
        bytes,
        visible: desc[2] & 1 != 0,
        placed,
    };
    tracing::info!(
        start = format_args!("{start:#x}"),
        end = format_args!("{:#x}", start + bytes),
        mb = bytes >> 20,
        shader_visible = heap.visible,
        placed,
        "slot map: a CBV/SRV/UAV heap"
    );
    map().heap_made_impl(start, heap);
    if placed {
        wake_reader();
    }
}

pub(crate) fn heap_gone(kind: u32, start: u64) {
    if kind != 0 {
        return;
    }
    map().heap_gone_impl(start);
}

pub(crate) fn table_copied_compact(
    copies: &[(u64, Tsharp)],
    lost: u64,
    next: u64,
    behind: bool,
    prev_behind: bool,
    prev_epoch: u64,
    stragglers: &[u64],
) {
    if crate::d3d12x::bindless_split::mirrored()
        && !crate::d3d12x::bindless_split::uses_direct_table_scan()
    {
        if lost != 0 {
            crate::d3d12x::bindless_split::mark_all_dirty();
        }
        for r in copies {
            crate::d3d12x::bindless_split::mark_dirty_slot(r.0);
        }
    }
    map().table_copied_compact_with(
        copies,
        lost,
        next,
        behind,
        prev_behind,
        prev_epoch,
        stragglers,
    );
}

fn wake_reader() {
    if let Some(reader) = LOOKS.get() {
        reader.unpark();
    }
}

static LOOKS: OnceLock<std::thread::Thread> = OnceLock::new();

const RESCAN_RETRY_PRESSURED: Duration = Duration::from_millis(250);
const RESCAN_RETRY_PRESSURED_MAX: Duration = Duration::from_millis(500);
const RESCAN_RETRY_CALM_MIN: Duration = Duration::from_millis(250);
const RESCAN_RETRY_CALM_MAX: Duration = Duration::from_secs(2);

fn next_rescan_delay(streak: u32, pressured: bool) -> Duration {
    if pressured {
        if streak <= 4 {
            RESCAN_RETRY_PRESSURED
        } else {
            RESCAN_RETRY_PRESSURED_MAX
        }
    } else {
        let shift = streak.saturating_sub(1).min(3);
        (RESCAN_RETRY_CALM_MIN * (1u32 << shift)).min(RESCAN_RETRY_CALM_MAX)
    }
}

fn gtt_is_pressured() -> bool {
    let sample = crate::d3d12x::accounts::cached_budget_sample();
    if sample.gtt_total == 0 {
        return false;
    }
    let gtt_free = sample.gtt_total.saturating_sub(sample.gtt_used);
    let small_gtt = sample.gtt_total <= SMALL_GTT_THRESHOLD;
    let gtt_min_free = if small_gtt {
        GTT_MIN_FREE_SMALL_GTT_BYTES
    } else {
        GTT_MIN_FREE_BYTES
    };
    let gtt_high_water = if small_gtt {
        sample.gtt_total.saturating_sub(gtt_min_free)
    } else {
        GTT_HIGH_WATER_BYTES
    };
    gtt_free < gtt_min_free || sample.gtt_used > gtt_high_water
}

fn looks() {
    let _ = LOOKS.set(std::thread::current());
    let begun = Instant::now();
    let mut due = begun + EVERY;
    let mut rescan_due = begun;
    let mut rescan_streak = 0u32;
    let mut pass_due = begun;
    loop {
        if crate::d3d12x::lost().is_some() {
            return;
        }
        let now = Instant::now();
        let unsure = !map().sure() || map().lost_destinations.load(Ordering::Acquire);
        if !unsure {
            rescan_streak = 0;
        } else if now >= rescan_due {
            if rescan() {
                rescan_streak = 0;
            } else {
                rescan_streak = rescan_streak.saturating_add(1);
                let pressured = room_wanted() > 0 || gtt_is_pressured();
                rescan_due = Instant::now() + next_rescan_delay(rescan_streak, pressured);
            }
        }
        if now >= due {
            look(begun);
            forget_gone();
            due = Instant::now() + EVERY;
        }
        if now >= pass_due {
            if rules() {
                crate::d3d12x::textures::residency_pass();
            }
            pass_due = Instant::now() + Duration::from_millis(250);
            tell_totals();
        }
        if rules() {
            crate::d3d12x::textures::service_floors();
        }
        let still_unsure = !map().sure() || map().lost_destinations.load(Ordering::Acquire);
        let mut wake = due.min(pass_due);
        if still_unsure {
            wake = wake.min(rescan_due);
        }
        std::thread::park_timeout(wake.saturating_duration_since(Instant::now()));
    }
}

/// Whether a rescan's slot look spreads over threads (`PENGVIN_PAR_LOOK`, yotikz Y1
/// `look_at_slots` adapted): unset, or any value but `0` once trimmed, is on; `0` is
/// off, and the serial look then runs exactly as before.
fn par_look_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("PENGVIN_PAR_LOOK").map_or(true, |v| v.trim() != "0"))
}

fn rescan() -> bool {
    let m = map();
    if m.rescan_impl() {
        return true;
    }
    // If reconciliation failed only because a ring drop landed mid-scan (not unreadable pages),
    // try one immediate follow-up pass while the heap is already mostly reconciled.
    if m.incomplete_heaps.load(Ordering::Acquire)
        || m.unknown_slots_count.load(Ordering::Acquire) != 0
    {
        return false;
    }
    m.rescan_impl()
}

fn look(begun: Instant) {
    crate::d3d12x::textures::residency_census();
    tell_residency(begun);
}

fn tell_totals() {
    if !pengvin_probe::attached() {
        return;
    }
    let (t, r, ..) = map().snapshot_totals_and_res();
    pengvin_probe::total!("a table write noted", t.table_copies);
    pengvin_probe::total!("table copies reread", t.table_reread);
    pengvin_probe::total!("table copies lost", t.table_lost);
    pengvin_probe::total!("view writes", t.view_writes + t.view_writes_outside);
    pengvin_probe::total!("view writes naming an image", t.view_writes_image + t.view_writes_outside_image);
    pengvin_probe::total!("descriptor slots copied", t.copy_slots + t.copy_slots_outside);
    pengvin_probe::total!("table ring drains", r.drains);
    pengvin_probe::total!("table ring drain ns", r.drain_ns);
    pengvin_probe::total!("slot map rescans", r.rescans);
    pengvin_probe::total!("title frees", r.title_frees);
    pengvin_probe::total!("null views", crate::d3d12x::views::null_views());
}

fn tell_residency(begun: Instant) {
    let m = map();
    let (t, r, map_slots, outside, destroyed) = m.snapshot_totals_and_res();
    let (handle_images, handle_slots) = m.holders_total();
    let space = crate::vk::memory::space_gauge().unwrap_or_default();
    let named_why = m.with_meta(|meta| {
        meta.named_why
            .iter()
            .map(|(why, n)| format!("{why}: {n}"))
            .collect::<Vec<_>>()
            .join("; ")
    });
    let mb = |b: u64| b >> 20;
    let us = |ns: u64| ns / 1000;
    tracing::info!(
        seconds = begun.elapsed().as_secs(),
        frame = crate::frame::current(),
        held_named = r.held_named,
        held_named_mb = mb(r.held_named_bytes),
        held_unnamed = r.held_unnamed,
        held_unnamed_mb = mb(r.held_unnamed_bytes),
        outside_only = r.outside_only,
        outside_only_mb = mb(r.outside_only_bytes),
        finer_than_named = r.finer_than_named,
        finer_than_named_mb = mb(r.finer_than_named_bytes),
        finer_paged_held_mb = mb(r.finer_paged_held_bytes),
        finer_paged_unmapped_mb = mb(r.finer_paged_unmapped_bytes),
        unnamed_shown_no_witness = r.unnamed_shown_no_witness,
        unnamed_shown_no_witness_mb = mb(r.unnamed_shown_no_witness_bytes),
        unnamed_overlaps_other = r.unnamed_overlaps_other,
        unnamed_overlaps_other_mb = mb(r.unnamed_overlaps_other_bytes),
        unnamed_unmapped_mb = mb(r.unnamed_unmapped_bytes),
        unnamed_witness_mb = mb(r.unnamed_witness_bytes),
        pass_skipped_shown = r.pass_skipped_shown,
        releases_paged = r.releases_paged,
        releases_paged_mb = mb(r.releases_paged_bytes),
        releases_whole = r.releases_whole,
        releases_whole_mb = mb(r.releases_whole_bytes),
        destroyed_total = destroyed,
        skipped_named_since = r.skipped_named_since,
        claims_named = r.claims_named,
        claims_recent = r.claims_recent,
        claims_unsure = r.claims_unsure,
        claims_behind = r.claims_behind,
        rescans = r.rescans,
        rescan_ms_max = r.rescan_us_max / 1000,
        rescan_fixed = r.rescan_fixed,
        unsure_ms = r.unsure_us / 1000,
        lookup_us_max = r.lookup_us_max,
        free_us = r.free_ns / 1000,
        free_ns_max = r.free_ns_max,
        view_lock_ns_max = r.view_ns_max,
        drains = r.drains,
        drain_us = r.drain_ns / 1000,
        drain_us_max = r.drain_ns_max / 1000,
        drain_records_max = r.drain_records_max,
        table_copies = t.table_copies,
        table_reread = t.table_reread,
        table_lost = t.table_lost,
        view_refused = r.view_refused,
        destroyed_named_any = r.destroyed_named_any,
        reuse_while_named = r.reuse_while_named,
        reuse_while_named_images = r.reuse_while_named_images,
        reuse_named_any_slots = r.reuse_named_any_slots,
        trim_candidates = r.trim_candidates,
        trim_scheduled = r.trim_scheduled,
        trim_skip_unmapped_zero = r.trim_skip_unmapped_zero,
        trim_skip_floor_none = r.trim_skip_floor_none,
        trim_skip_floor_zero = r.trim_skip_floor_zero,
        trim_skip_no_plan = r.trim_skip_no_plan,
        borrowed_named_max = r.borrowed_named_max,
        copied_dead_whole = r.copied_dead_whole,
        passes = r.passes,
        pass_us_max = us(r.pass_ns_max),
        full_pass_us_max = us(r.full_ns_max),
        map_slots,
        outside_slots = outside,
        handle_images,
        handle_slots,
        view_writes = t.view_writes + t.view_writes_outside,
        copy_slots = t.copy_slots,
        pools_used_mb = mb(r.pools_used),
        cache_cap_mb = mb(cache_cap()),
        cache_mb = mb(r.held_unnamed_bytes),
        release_age_ms_mean = r
            .release_age_ms_sum
            .checked_div(r.releases_paged + r.releases_whole)
            .unwrap_or(0),
        release_age_ms_max = r.release_age_ms_max,
        husks_pass = r.husks_pass,
        husks_other = r.husks_other,
        husks_remade = r.husks_remade,
        husks_empty = r.husks_empty,
        null_views = crate::d3d12x::views::null_views(),
        released_kept = r.released_kept,
        released_named = r.released_named,
        released_named_mb = r.released_named_bytes >> 20,
        adopted = r.adopted,
        retired_on_last_slot = r.retired_on_last_slot,
        released_unmapped_at_release = r.released_unmapped_at_release,
        released_borrowed_kept = r.released_borrowed_kept,
        title_frees = r.title_frees,
        title_freed_named = r.title_freed_named,
        reuse_while_freed = r.reuse_while_freed,
        kept_unmapped = r.kept_unmapped,
        kept_unmapped_mb = mb(r.kept_unmapped_bytes),
        resolved_by_half = crate::d3d12x::release_slots::resolved_by_half(),
        destroyed_named_why = named_why,
        pressure_passes = r.pressure_passes,
        slot_claims_complete = m.sure() && !m.lost_destinations.load(Ordering::Acquire),
        unknown_slots = m.unknown_slots_count.load(Ordering::Acquire),
        heap_scan_complete = !m.incomplete_heaps.load(Ordering::Acquire),
        space_used_mb = space.0 >> 20,
        space_capacity_mb = space.1 >> 20,
        space_largest_free_mb = space.2 >> 20,
        space_refused = crate::vk::memory::space_refused(),
        "texture residency: held images named / unnamed by a slot, those only slots outside the heaps name, releases at count 0 and those refused, copies and bound tables naming images not held (by table place heap/outside), table ring losses and rescans, checker mismatches, NV06 streamed handles named and the slots naming them"
    );
}

#[cfg(test)]
mod tests {
    use super::{
        Heap, SHARDS,
        Slot, SlotMap, SlotWrite, Verdict, heap_in_slice, heap_of, image_shard_index,
        slot_shard_index,
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    #[repr(align(32))]
    #[derive(Clone, Copy)]
    struct AlignedSlot([u32; 8]);

    fn set_slot(m: &SlotMap, at: u64, now: Option<Slot>, in_heap: bool) {
        let s = slot_shard_index(at);
        let mut shard = m.lock_slot(s);
        m.set_in_shard(&mut shard, SlotWrite { at, now, in_heap });
        m.bump_view_gen(s);
    }

    fn count_for(m: &SlotMap, image: u64, first: u32) -> u32 {
        let cs = m.lock_count(image_shard_index(image));
        let Some(e) = cs.entries.get(&image) else {
            return 0;
        };
        if !e.multi_first {
            if e.named.slots > 0 && e.single_first == first {
                e.named.slots
            } else {
                0
            }
        } else {
            cs.counts.get(&(image, first)).copied().unwrap_or(0)
        }
    }

    fn slots_for(m: &SlotMap, image: u64) -> u32 {
        m.lock_count(image_shard_index(image))
            .entries
            .get(&image)
            .map_or(0, |e| e.named.slots)
    }

    fn total_slots(m: &SlotMap) -> usize {
        (0..SHARDS).map(|s| m.lock_slot(s).slots.len()).sum()
    }

    fn total_counts_len(m: &SlotMap) -> usize {
        (0..SHARDS).map(|c| m.lock_count(c).counts.len()).sum()
    }

    fn total_named_images(m: &SlotMap) -> usize {
        (0..SHARDS)
            .map(|c| {
                m.lock_count(c)
                    .entries
                    .values()
                    .filter(|e| e.named.slots != 0)
                    .count()
            })
            .sum()
    }

    fn holders(m: &SlotMap, id: u64) -> Vec<u64> {
        let mut v = m.holders_impl(id);
        v.sort_unstable();
        v
    }

    #[test]
    fn a_handles_holders_follow_views_copies_tables_frees_and_heaps() {
        let m = SlotMap::new();
        let tex = super::handle_image(super::HANDLE_IMAGE | 0x1260_0001);
        let other = super::handle_image(super::HANDLE_IMAGE | 0x1260_0002);
        let w = [0x4e06_0001, 0x4e06_1001, 0x4e06_2001, 0x9000_0041, 1, 2, 3, 4];
        let w2 = [0x4e06_0002, 0x4e06_1002, 0x4e06_2002, 0x9000_0041, 5, 6, 7, 8];
        crate::d3d12x::release_slots::view_written(&w, 0x6_0000, 2, tex);
        crate::d3d12x::release_slots::view_written(&w2, 0x7_0000, 0, other);

        let mut heap = vec![AlignedSlot([0u32; 8]); 128];
        let base = heap.as_mut_ptr() as u64;
        let at = |i: u64| base + i * 32;
        m.heap_made_impl(base, Heap { bytes: 128 * 32, visible: true, placed: false });
        let mut outside = vec![AlignedSlot([0u32; 8]); 4];
        let out0 = outside.as_mut_ptr() as u64;

        assert!(m.publish_view_impl(at(0), 0x6_0000, 2, tex, || heap[0] = AlignedSlot(w)));
        assert_eq!(heap[0].0, w, "the publish ran its writer");
        assert!(!m.publish_view_impl(out0, 0x6_0000, 2, tex, || outside[0] = AlignedSlot(w)));
        assert_eq!(holders(&m, tex), { let mut v = vec![at(0), out0]; v.sort(); v });

        m.copy_impl(at(1), at(0), 32);
        let src = vec![AlignedSlot(w); 70];
        m.copy_impl(at(2), src.as_ptr() as u64, 70 * 32);
        heap[100] = AlignedSlot(w);
        m.table_copied_compact_impl(&[(at(100), w)], 0, 1, false, false, 0);
        assert_eq!(holders(&m, tex).len(), 2 + 1 + 70 + 1);
        assert_eq!(slots_for(&m, tex), 74, "the counts agree with the index");

        assert!(m.publish_view_impl(at(1), 0x7_0000, 0, other, || heap[1] = AlignedSlot(w2)));
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        heap[100] = AlignedSlot(vsharp);
        m.table_copied_compact_impl(&[(at(100), vsharp)], 0, 2, false, false, 0);
        heap[2] = AlignedSlot([0x1234, 0, 0, 0, 0, 0, 0, 0]);
        m.title_freed_impl(at(2));
        assert_eq!(holders(&m, other), vec![at(1)]);
        assert_eq!(holders(&m, tex).len(), 74 - 3);
        assert!(!holders(&m, tex).contains(&at(1)));
        assert!(!holders(&m, tex).contains(&at(2)));
        assert!(!holders(&m, tex).contains(&at(100)));

        m.heap_made_impl(out0, Heap { bytes: 4 * 32, visible: true, placed: false });
        assert_eq!(holders(&m, tex).iter().filter(|&&a| a == out0).count(), 1);

        m.heap_gone_impl(base);
        assert_eq!(holders(&m, tex), vec![out0]);
        assert!(holders(&m, other).is_empty());
        m.heap_gone_impl(out0);
        assert!(holders(&m, tex).is_empty());
        assert_eq!(m.holders_total(), (0, 0));
        assert_eq!(slots_for(&m, tex), 0);
        crate::d3d12x::release_slots::forget(&[tex, other]);
    }

    #[test]
    fn a_holder_whose_memory_is_gone_is_neither_read_nor_written() {
        let m = SlotMap::new();
        let tex = super::handle_image(super::HANDLE_IMAGE | 0x1260_0031);
        let w = [0x4e06_0031, 0x4e06_1031, 0x4e06_2031, 0x9000_0041, 1, 2, 3, 4];
        crate::d3d12x::release_slots::view_written(&w, 0x8_0000, 0, tex);

        // SAFETY: a fresh anonymous page of our own, unmapped below and touched by nothing else.
        let page = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(page, libc::MAP_FAILED);
        let at = page as u64 + 64;
        // SAFETY: 32 bytes inside the page just mapped.
        let store = || unsafe { (at as *mut [u32; 8]).write_unaligned(w) };
        assert!(!m.publish_view_impl(at, 0x8_0000, 0, tex, store));
        assert_eq!(m.held_by_impl(tex), vec![(at, w)], "readable: a holder with its words");

        // Revoked, not unmapped: a parallel test's mmap could reuse the address and make it readable again.
        // SAFETY: the page mapped above; nothing reads it but the slot map's peeks.
        assert_eq!(unsafe { libc::mprotect(page, 4096, libc::PROT_NONE) }, 0);
        assert!(m.held_by_impl(tex).is_empty(), "an unreadable slot is no holder");
        let wrote = std::cell::Cell::new(false);
        assert!(!m.rewrite_impl(at, tex, &w, None, || {
            wrote.set(true);
            true
        }));
        assert!(!wrote.get(), "nothing is stored at an unreadable slot");
        assert!(m.lock_slot(slot_shard_index(at)).unknown_slots.contains(&at));
        // SAFETY: the page mapped above; nothing reads it after this.
        assert_eq!(unsafe { libc::munmap(page, 4096) }, 0);
        crate::d3d12x::release_slots::forget(&[tex]);
    }

    #[test]
    fn a_holder_made_read_only_is_read_and_not_written() {
        let m = SlotMap::new();
        let tex = super::handle_image(super::HANDLE_IMAGE | 0x1260_0032);
        let w = [0x4e06_0032, 0x4e06_1032, 0x4e06_2032, 0x9000_0041, 1, 2, 3, 4];
        let w2: [u32; 8] = [0x4e06_0033, 0x4e06_1033, 0x4e06_2033, 0x9000_0041, 5, 6, 7, 8];
        crate::d3d12x::release_slots::view_written(&w, 0x9_0000, 0, tex);

        // SAFETY: a fresh anonymous page of our own, unmapped at the end.
        let page = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(page, libc::MAP_FAILED);
        let at = page as u64 + 96;
        // SAFETY: 32 bytes inside the page just mapped, still writable.
        let store = || unsafe { (at as *mut [u32; 8]).write_unaligned(w) };
        assert!(!m.publish_view_impl(at, 0x9_0000, 0, tex, store));

        // SAFETY: the page mapped above.
        assert_eq!(unsafe { libc::mprotect(page, 4096, libc::PROT_READ) }, 0);
        assert_eq!(m.held_by_impl(tex), vec![(at, w)], "still readable: still a holder");
        let bytes: Vec<u8> = w2.iter().flat_map(|v| v.to_le_bytes()).collect();
        // SAFETY: the page mapped above, which no reference of ours reaches.
        let guarded = || unsafe { pengvin_linux::title::write_unchecked(at as usize, &bytes) }.is_ok();
        assert!(!m.rewrite_impl(at, tex, &w, None, guarded), "the store is refused");
        // SAFETY: the page is readable.
        assert_eq!(unsafe { (at as *const [u32; 8]).read_unaligned() }, w, "the slot keeps its words");
        assert_eq!(m.held_by_impl(tex), vec![(at, w)], "the map records nothing new");
        assert!(m.lock_slot(slot_shard_index(at)).unknown_slots.contains(&at));

        // SAFETY: the page mapped above; nothing reads it after this.
        assert_eq!(unsafe { libc::munmap(page, 4096) }, 0);
        crate::d3d12x::release_slots::forget(&[tex]);
    }

    #[test]
    fn a_holder_is_rewritten_only_while_it_holds_the_old_view() {
        let m = SlotMap::new();
        let h = super::handle_image(super::HANDLE_IMAGE | 0x1260_0021);
        let old = [0x4e06_0021, 0x4e06_1021, 0x4e06_2021, 0x9000_0041, 1, 2, 3, 4];
        let new = [0x4e06_0022, 0x4e06_1022, 0x4e06_2022, 0x9000_0041, 1, 2, 3, 4];
        let other = [0x4e06_0023, 0x4e06_1023, 0x4e06_2023, 0x9000_0041, 1, 2, 3, 4];
        crate::d3d12x::release_slots::view_written(&old, 0x6_3000, 0, h);
        let mut heap = vec![AlignedSlot([0u32; 8]); 64];
        let base = heap.as_mut_ptr() as u64;
        let at = |i: u64| base + i * 32;
        m.heap_made_impl(base, Heap { bytes: 64 * 32, visible: true, placed: false });
        for i in 0..3 {
            assert!(m.publish_view_impl(at(i), 0x6_3000, 0, h, || {
                heap[i as usize] = AlignedSlot(old)
            }));
        }
        heap[1] = AlignedSlot(other);
        let now = Some((new, Slot { va: 0x6_3000, image: h, first: 0 }));
        let mut wrote = Vec::new();
        for i in 0..3u64 {
            if m.rewrite_impl(at(i), h, &old, now, || {
                wrote.push(i);
                true
            }) {
                heap[i as usize] = AlignedSlot(new);
            }
        }
        assert_eq!(wrote, [0, 2]);
        assert_eq!(holders(&m, h).len(), 3, "slot 1 is still recorded as the view it held");
        assert!(m.rewrite_impl(at(2), h, &new, None, || true));
        assert!(!m.rewrite_impl(at(0), h, &old, None, || true), "slot 0 holds the new view");
        assert_eq!(holders(&m, h), { let mut v = vec![at(0), at(1)]; v.sort(); v });
        assert!(!m.rewrite_impl(at(2), h, &[0; 8], None, || panic!("not a holder")));
        let mut held = m.held_by_impl(h);
        held.sort_unstable();
        assert_eq!(held, [(at(0), new), (at(1), other)]);
        m.heap_gone_impl(base);
        assert!(!m.rewrite_impl(at(0), h, &new, None, || panic!("its heap is gone")));
        assert!(m.held_by_impl(h).is_empty());
        crate::d3d12x::release_slots::forget(&[h]);
    }

    #[test]
    fn compact_table_copies_keep_the_index_and_born_images_stay_out_of_it() {
        let m = SlotMap::new();
        let tex = super::handle_image(super::HANDLE_IMAGE | 0x1260_0011);
        let born = m.image_born_impl(0x1260_9911);
        assert_eq!(born & super::HANDLE_IMAGE, 0);
        let w = [0x4e06_0011, 0x4e06_1011, 0x4e06_2011, 0x9000_0041, 1, 2, 3, 4];
        let wb = [0x4e06_0012, 0x4e06_1012, 0x4e06_2012, 0x9000_0041, 1, 2, 3, 4];
        crate::d3d12x::release_slots::view_written(&w, 0x6_1000, 0, tex);
        crate::d3d12x::release_slots::view_written(&wb, 0x6_2000, 0, born);
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        let mut heap = vec![AlignedSlot(vsharp); 128];
        let base = heap.as_mut_ptr() as u64;
        m.heap_made_impl(base, Heap { bytes: 128 * 32, visible: true, placed: false });
        let prev = super::begin_table_drain();
        let recs: Vec<(u64, [u32; 8])> = (0..8u64)
            .map(|i| (base + i * 32, if i < 5 { w } else { wb }))
            .chain((64..67u64).map(|i| (base + i * 32, w)))
            .collect();
        for &(a, words) in &recs {
            heap[((a - base) / 32) as usize] = AlignedSlot(words);
        }
        m.table_copied_compact_impl(&recs, 0, recs.len() as u64, false, false, prev);
        assert_eq!(holders(&m, tex).len(), 8);
        assert!(holders(&m, born).is_empty());
        assert_eq!(slots_for(&m, born), 3);
        let gone: Vec<(u64, [u32; 8])> = (0..5u64).map(|i| (base + i * 32, vsharp)).collect();
        for &(a, words) in &gone {
            heap[((a - base) / 32) as usize] = AlignedSlot(words);
        }
        m.table_copied_compact_impl(&gone, 0, (recs.len() + gone.len()) as u64, false, false, prev);
        assert_eq!(holders(&m, tex), (64..67u64).map(|i| base + i * 32).collect::<Vec<_>>());
        assert_eq!(m.holders_total(), (1, 3));
        crate::d3d12x::release_slots::forget(&[tex, born]);
    }

    #[test]
    fn a_watched_floor_is_every_slots_finest_level_and_finer_slots_after_it_are_told() {
        let m = SlotMap::new();
        let id = m.image_born_impl(0x77);
        let at = |first| Slot { va: 0x5000, image: id, first };
        assert_eq!(m.watch_image(id, 0x5000, || true), Some(u32::MAX), "no slot names it");
        set_slot(&m, 0x100, Some(at(3)), true);
        assert_eq!(m.take_lowered_impl(), [(0x5000, 0x77, 3)], "its first slot");
        set_slot(&m, 0x120, Some(at(1)), false);
        assert_eq!(m.take_lowered_impl(), [(0x5000, 0x77, 1)], "a slot outside the heaps counts");
        set_slot(&m, 0x140, Some(at(3)), true);
        assert_eq!(m.watch_image(id, 0x5000, || true), Some(1), "the finest of all, not the latest");
        set_slot(&m, 0x160, Some(at(2)), true);
        set_slot(&m, 0x180, Some(at(1)), true);
        assert!(m.take_lowered_impl().is_empty(), "none finer than the floor read");
        set_slot(&m, 0x120, None, false);
        set_slot(&m, 0x180, None, true);
        assert!(m.take_lowered_impl().is_empty());
        assert_eq!(m.watch_image(id, 0x5000, || true), Some(2));
        set_slot(&m, 0x1a0, Some(at(0)), true);
        set_slot(&m, 0x1c0, Some(at(0)), true);
        set_slot(&m, 0x1e0, Some(at(1)), true);
        assert_eq!(m.take_lowered_impl(), [(0x5000, 0x77, 0)], "told once, from the finest on");
        assert!(m.take_lowered_impl().is_empty());
    }

    #[test]
    fn no_floor_is_given_that_the_map_cannot_stand_for() {
        let m = SlotMap::new();
        let a = m.image_born_impl(0x77);
        let b = m.image_born_impl(0x88);
        set_slot(&m, 0x100, Some(Slot { va: 0x5000, image: a, first: 2 }), true);
        assert_eq!(m.watch_image(a, 0x5000, || false), None, "a table write is not applied");
        set_slot(&m, 0x120, Some(Slot { va: 0x5000, image: a, first: 0 }), true);
        assert!(m.take_lowered_impl().is_empty(), "no floor was given: nothing is watched");
        assert_eq!(m.watch_image(a + 100, 0x5000, || true), None, "not an image of the map's");
        set_slot(&m, 0x120, None, true);
        assert_eq!(m.watch_image(a, 0x5000, || true), Some(2));
        m.shared_descriptor_impl(a, b);
        assert_eq!(m.take_lowered_impl(), [(0x5000, 0x77, 0)], "a slot of the other may sample it");
        assert_eq!(m.watch_image(a, 0x5000, || true), None, "shares a descriptor");
        assert_eq!(m.watch_image(b, 0x6000, || true), None);
        m.destroyed_any_impl(0x77, "test");
        assert_eq!(m.watch_image(a, 0x5000, || true), None, "destroyed");
    }

    #[test]
    fn counts_follow_the_slots() {
        let m = SlotMap::new();
        let a = Slot {
            va: 0x5000,
            image: 7,
            first: 0,
        };
        let b = Slot {
            va: 0x5000,
            image: 7,
            first: 2,
        };
        set_slot(&m, 0x100, Some(a), true);
        set_slot(&m, 0x120, Some(a), true);
        assert_eq!(count_for(&m, 7, 0), 2);
        set_slot(&m, 0x120, Some(b), true);
        assert_eq!(count_for(&m, 7, 0), 1);
        assert_eq!(count_for(&m, 7, 2), 1);
        set_slot(&m, 0x100, None, true);
        set_slot(&m, 0x120, None, true);
        assert_eq!(total_counts_len(&m), 0);
        assert_eq!(total_slots(&m), 0);
        assert_eq!(total_named_images(&m), 0);
    }

    #[test]
    fn the_image_count_is_every_slot_naming_it_in_heaps_and_outside() {
        let m = SlotMap::new();
        let a = Slot {
            va: 0x5000,
            image: 7,
            first: 0,
        };
        let other = Slot {
            va: 0x5000,
            image: 9,
            first: 0,
        };
        set_slot(&m, 0x100, Some(a), true);
        set_slot(&m, 0x9000, Some(a), false);
        assert_eq!(slots_for(&m, 7), 2);
        set_slot(&m, 0x9000, Some(other), false);
        assert_eq!(slots_for(&m, 7), 1);
        assert_eq!(slots_for(&m, 9), 1);
        set_slot(&m, 0x100, None, true);
        assert_eq!(slots_for(&m, 7), 0, "no slot names it: count 0, it may go");
        set_slot(&m, 0x9000, None, false);
        assert_eq!(total_named_images(&m), 0);
    }

    #[test]
    fn the_last_slot_overwritten_queues_the_image_at_once() {
        let m = SlotMap::new();
        let id7 = m.image_born_impl(0x700);
        let id9 = m.image_born_impl(0x900);
        let named = Slot {
            va: 0x5000,
            image: id7,
            first: 0,
        };
        let other = Slot {
            va: 0x6000,
            image: id9,
            first: 0,
        };
        set_slot(&m, 0x100, Some(named), true);
        set_slot(&m, 0x120, Some(named), true);
        set_slot(&m, 0x100, Some(other), true);
        assert!(m.take_zeroed_impl().is_empty(), "one slot still names it");
        set_slot(&m, 0x120, Some(other), true);
        assert_eq!(m.take_zeroed_impl(), vec![(0x5000, 0x700)]);
    }

    #[test]
    fn a_slot_is_in_a_heap_only_whole() {
        let mut heaps = BTreeMap::new();
        let h = Heap {
            bytes: 0x100,
            visible: true,
            placed: false,
        };
        heaps.insert(0x1000, h);
        let slice = vec![(0x1000, h)];
        for (addr, expected) in [
            (0x1000, true),
            (0x10e0, true),
            (0x10f0, false),
            (0x0fe0, false),
            (0x1100, false),
        ] {
            assert_eq!(heap_of(&heaps, addr).is_some(), expected);
            assert_eq!(heap_in_slice(&slice, addr).is_some(), expected);
        }
    }

    #[test]
    fn a_slot_given_a_handles_words_names_its_old_image_no_longer() {
        let m = SlotMap::new();
        let id = m.image_born_impl(0xabd);
        let at = 0x20_0000;
        m.heap_made_impl(
            at,
            Heap {
                bytes: 0x1000,
                visible: true,
                placed: false,
            },
        );
        m.publish_view_impl(at, 0x6000, 0, id, || {});
        assert_eq!(m.named_of_impl(&[0xabd]), vec![(1, false, Some(0))]);
        let mut stored = false;
        m.cleared_impl(at, || stored = true);
        assert!(stored);
        assert!(m.lock_slot(slot_shard_index(at)).get_slot(at).is_none());
        assert_eq!(m.named_of_impl(&[0xabd]), vec![(0, false, None)]);
        assert_eq!(m.take_zeroed_impl(), vec![(0x6000, 0xabd)]);
        let mut stored = false;
        m.cleared_impl(at + 0x20, || stored = true);
        assert!(stored);
        assert!(
            m.lock_slot(slot_shard_index(at))
                .get_slot(at + 0x20)
                .is_none()
        );
    }

    #[test]
    fn a_copy_of_a_handles_slot_is_not_counted_for_the_store_view_that_held_its_index() {
        use pengvin_shader::spirv::indexed_abi::{SDIM_2D, encode_image_handle};
        super::heaps_hold_indexed_handles();
        let m = SlotMap::new();
        m.next_id.store(20_000, Ordering::Relaxed);
        let image = 0x4_1260;
        let id = m.image_born_impl(image);
        let index = 0x1267;
        let words = encode_image_handle(SDIM_2D, 0, false, false, index, 0, 0);
        assert!(crate::d3d12x::descriptors::held(&words).is_image());
        crate::d3d12x::release_slots::view_written(&words, 0xa_0000, 0, id);
        let mut clamped = words;
        clamped[4] = 0x100;
        let other = m.image_born_impl(image + 1);
        crate::d3d12x::release_slots::view_written(&clamped, 0xb_0000, 0, other);

        let mut mem = vec![[0u32; 8]; 4];
        let base = mem.as_mut_ptr() as u64;
        m.heap_made_impl(
            base,
            Heap {
                bytes: 4 * 32,
                visible: true,
                placed: false,
            },
        );
        let slot = mem.as_mut_ptr();
        crate::d3d12x::descriptors::handle_views::card::store_words(&words, || {
            m.cleared_impl(base, || {
                // SAFETY: slot 0 of `mem`, which the map's copy below reads under its lock.
                unsafe { slot.write(words) }
            })
        });
        m.copy_impl(base + 32, base, 32);
        assert_eq!(mem[1], words);
        assert_eq!(
            m.named_of_impl(&[image, image + 1]),
            vec![(0, false, None), (0, false, None)],
            "the copy names neither Store image"
        );
        assert_eq!(crate::d3d12x::release_slots::view_of(&words), None);
        crate::d3d12x::release_slots::forget(&[id, other]);
    }

    #[test]
    fn sharded_heap_migration_and_view_gen_bump() {
        let m = SlotMap::new();
        let id = m.image_born_impl(0xabc);
        let at1 = 0x10_0000;
        let at2 = 0x10_0800;
        assert_ne!(slot_shard_index(at1), slot_shard_index(at2));
        let g1 = m.slots[slot_shard_index(at1)]
            .0
            .view_gen
            .load(Ordering::Acquire);
        let g2 = m.slots[slot_shard_index(at2)]
            .0
            .view_gen
            .load(Ordering::Acquire);
        let mut stored = false;
        m.publish_view_impl(at1, 0x5000, 1, id, || stored = true);
        assert!(stored);
        assert!(
            m.slots[slot_shard_index(at1)]
                .0
                .view_gen
                .load(Ordering::Acquire)
                > g1
        );
        assert_eq!(
            m.slots[slot_shard_index(at2)]
                .0
                .view_gen
                .load(Ordering::Acquire),
            g2
        );
        m.publish_view_impl(at2, 0x5000, 1, id, || {});
        assert_eq!(m.named_of_impl(&[0xabc]), vec![(2, true, Some(1))]);
        m.heap_made_impl(
            0x10_0000,
            Heap {
                bytes: 0x1000,
                visible: true,
                placed: false,
            },
        );
        assert_eq!(m.named_of_impl(&[0xabc]), vec![(2, false, Some(1))]);
        assert!(m.take_zeroed_impl().is_empty());
        m.heap_gone_impl(0x10_0000);
        assert_eq!(m.named_of_impl(&[0xabc]), vec![(0, false, None)]);
        assert_eq!(m.take_zeroed_impl(), vec![(0x5000, 0xabc)]);
    }

    #[test]
    fn concurrent_sharded_view_writes_keep_exact_counts() {
        let m = std::sync::Arc::new(SlotMap::new());
        m.heap_made_impl(
            0x20_0000,
            Heap {
                bytes: 0x8000,
                visible: true,
                placed: false,
            },
        );
        let ids: Vec<(u64, u64)> = (0..16u64)
            .map(|i| {
                let h = 0x1000 + i;
                (h, m.image_born_impl(h))
            })
            .collect();
        std::thread::scope(|scope| {
            for t in 0..4u64 {
                let m = std::sync::Arc::clone(&m);
                let ids = ids.clone();
                scope.spawn(move || {
                    for i in 0..32u64 {
                        let slot = 0x20_0000 + (t * 256 + i) * 32;
                        let (_, id) = ids[(i as usize) % ids.len()];
                        m.publish_view_impl(slot, 0x5000 + i, 0, id, || {});
                    }
                    let buf_words = [0x1234, 0, 64, 0x3000_0000, 0, 0, 0, 0];
                    for i in 0..16u64 {
                        let slot = 0x20_0000 + (t * 256 + i) * 32;
                        assert!(m.written_impl(slot, &buf_words, || {}));
                    }
                });
            }
            let handles: Vec<u64> = ids.iter().map(|&(h, _)| h).collect();
            for _ in 0..4 {
                let _ = m.named_of_impl(&handles);
            }
        });
        let handles: Vec<u64> = ids.iter().map(|&(h, _)| h).collect();
        let total: u32 = m.named_of_impl(&handles).into_iter().map(|n| n.0).sum();
        assert_eq!(total, 4 * 16);
        assert_eq!(total_slots(&m), 4 * 16);
    }

    #[test]
    fn written_refuses_destroyed_and_copy_spans_shards() {
        let m = SlotMap::new();
        m.next_id.store(10_000, Ordering::Relaxed);
        let live_id = m.image_born_impl(0x4001);
        let dead_id = m.image_born_impl(0x4002);
        let live_w = [0x1010_0001, 0x2020_0001, 0x3030_0001, 0x9000_0011, 1, 2, 3, 4];
        let dead_w = [0x1010_0002, 0x2020_0002, 0x3030_0002, 0x9000_0012, 5, 6, 7, 8];
        crate::d3d12x::release_slots::view_written(&live_w, 0x8_0000, 0, live_id);
        crate::d3d12x::release_slots::view_written(&dead_w, 0x9_0000, 0, dead_id);
        m.gone_impl(&[0x4002]);

        let mut src_mem = vec![[0u32; 8]; 128];
        let mut dst_mem = vec![[0u32; 8]; 128];
        for s in src_mem.iter_mut().take(70) {
            *s = live_w;
        }
        let dst_addr = dst_mem.as_mut_ptr() as u64;
        let src_addr = src_mem.as_ptr() as u64;
        m.heap_made_impl(
            dst_addr,
            Heap {
                bytes: (128 * 32) as u64,
                visible: true,
                placed: false,
            },
        );

        let mut stored = false;
        assert!(!m.written_impl(dst_addr, &dead_w, || stored = true));
        assert!(!stored);
        let (_, r, _, _, _) = m.snapshot_totals_and_res();
        assert_eq!(r.view_refused, 1);

        m.copy_impl(dst_addr, src_addr, 70 * 32);
        assert_eq!(m.named_of_impl(&[0x4001]), vec![(70, false, Some(0))]);
        assert_eq!(dst_mem[0], live_w);
        assert_eq!(dst_mem[69], live_w);
        crate::d3d12x::release_slots::forget(&[live_id, dead_id]);
    }

    #[test]
    fn resolve_cache_caches_none_and_invalidates_on_brand_new_view_written() {
        let m = SlotMap::new();
        m.next_id.store(80_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x8001);
        let id2 = m.image_born_impl(0x8002);
        let t_existing = [0x4411_0001, 0x5522_0001, 0x6633_0001, 0x9000_0021, 1, 2, 3, 4];
        let t_late = [0x4411_0002, 0x5522_0002, 0x6633_0002, 0x9000_0021, 5, 6, 7, 8];
        crate::d3d12x::release_slots::view_written(&t_existing, 0xd_0000, 0, id1);

        let mut cache = super::ResolveCache::default();
        let g0 = crate::d3d12x::release_slots::view_gens();
        cache.sync(g0);
        assert_eq!(cache.resolve(&t_existing), Some((0xd_0000, id1, 0)));
        assert_eq!(cache.resolve(&t_late), None);

        crate::d3d12x::release_slots::view_written(&t_late, 0xe_0000, 1, id2);
        let g1 = crate::d3d12x::release_slots::view_gens();
        assert!(g1.1 > g0.1, "brand-new insert must bump negative None epoch");
        cache.sync(g1);
        assert_eq!(
            cache.resolve(&t_late),
            Some((0xe_0000, id2, 1)),
            "cached None must invalidate immediately when view_written publishes the T#"
        );
        assert_eq!(cache.resolve(&t_existing), Some((0xd_0000, id1, 0)));

        // The epoch is process-wide: a parallel test can move it, but not during all 64 inserts.
        let kept = (0..64u32).any(|i| {
            let fresh = [0x4411_1000 + i, 0x5522_0003, 0x6633_0003, 0x9000_0021, 5, 6, 7, 8];
            let before = crate::d3d12x::release_slots::view_gens().0;
            crate::d3d12x::release_slots::view_written(&fresh, 0xf_0000, 0, id2);
            crate::d3d12x::release_slots::view_gens().0 == before
        });
        assert!(kept, "brand-new insert must not invalidate positive Some epoch");

        crate::d3d12x::release_slots::forget(&[id1, id2]);
    }

    #[test]
    fn copied_indexed_image_handles_resolve_and_sampler_handles_do_not() {
        let m = SlotMap::new();
        m.next_id.store(81_000, Ordering::Relaxed);
        let srv_id = m.image_born_impl(0x8101);
        let uav_id = m.image_born_impl(0x8102);
        let srv = [0x4E56_0001, 5, 0, 0, 256, 0, 0, 0];
        let uav = [0x4E56_0151, 0, 6, 7, 0, 0, 0, 0];
        let sampler = [0x4E53_5052, 1024, 0xFF_F000, 0, 0, 0, 0, 0];
        let buffer = [0x10_0000, 0x0008_0000, 0x100, 0x0102_4FAC, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&srv, 0xf_0000, 0, srv_id);
        crate::d3d12x::release_slots::view_written(&uav, 0xf_1000, 2, uav_id);

        let mut cache = super::ResolveCache::default();
        cache.sync(crate::d3d12x::release_slots::view_gens());
        assert_eq!(cache.resolve_by(&srv, || false), None);
        assert_eq!(cache.resolve_by(&uav, || false), None);
        assert_eq!(cache.resolve_by(&srv, || true), Some((0xf_0000, srv_id, 0)));
        assert_eq!(cache.resolve_by(&uav, || true), Some((0xf_1000, uav_id, 2)));
        assert_eq!(cache.resolve_by(&sampler, || true), None);
        assert_eq!(cache.resolve_by(&[0; 8], || true), None);
        assert_eq!(cache.resolve_by(&buffer, || true), None);

        crate::d3d12x::release_slots::forget(&[srv_id, uav_id]);
    }

    #[test]
    fn block_mask_matches_slots_across_aligned_and_unaligned_mutations() {
        let m = SlotMap::new();
        let a = Slot {
            va: 0x5000,
            image: 71,
            first: 0,
        };
        let b = Slot {
            va: 0x6000,
            image: 72,
            first: 1,
        };
        let base = 0x40_0000u64;
        set_slot(&m, base, Some(a), true);
        set_slot(&m, base + 63 * 32, Some(b), true);
        {
            let shard = m.lock_slot(slot_shard_index(base));
            assert_eq!(shard.unaligned_slots, 0);
            assert_eq!(
                shard.block_mask.get(&(base >> 11)).copied(),
                Some(1u64 | (1u64 << 63))
            );
            assert!(shard.contains_slot(base));
            assert!(!shard.contains_slot(base + 32));
            assert!(shard.contains_slot(base + 63 * 32));
        }
        set_slot(&m, base + 32, None, true);
        set_slot(&m, base, None, true);
        set_slot(&m, base + 63 * 32, None, true);
        {
            let shard = m.lock_slot(slot_shard_index(base));
            assert!(!shard.block_mask.contains_key(&(base >> 11)));
            assert!(shard.slots.is_empty());
        }
        let unaligned = base + 16;
        set_slot(&m, unaligned, Some(a), true);
        {
            let shard = m.lock_slot(slot_shard_index(unaligned));
            assert_eq!(shard.unaligned_slots, 1);
            assert!(shard.contains_slot(unaligned));
            assert_eq!(shard.get_slot(unaligned).map(|s| s.image), Some(71));
        }
        set_slot(&m, unaligned, None, true);
        {
            let shard = m.lock_slot(slot_shard_index(unaligned));
            assert_eq!(shard.unaligned_slots, 0);
            assert!(!shard.contains_slot(unaligned));
        }
    }

    #[test]
    fn claim_all_returns_named_and_recent_before_behind() {
        let m = SlotMap::new();
        let h_named = 0x9101;
        let h_recent = 0x9102;
        let h_go = 0x9103;
        let id_named = m.image_born_impl(h_named);
        let id_recent = m.image_born_impl(h_recent);
        let _id_go = m.image_born_impl(h_go);
        let slot_named = Slot {
            va: 0x7000,
            image: id_named,
            first: 0,
        };
        let slot_recent = Slot {
            va: 0x8000,
            image: id_recent,
            first: 0,
        };
        set_slot(&m, 0x50_0000, Some(slot_named), true);
        set_slot(&m, 0x50_0020, Some(slot_recent), true);
        set_slot(&m, 0x50_0020, None, true);
        m.behind.store(true, Ordering::Release);
        assert_eq!(m.claim_all_impl(&[h_named], 1, 1), super::Verdict::Named);
        assert_eq!(m.claim_all_impl(&[h_recent], 1, 1), super::Verdict::Recent);
        assert_eq!(m.claim_all_impl(&[h_go], 1, 1), super::Verdict::Behind);
    }

    #[test]
    fn rescan_clears_lost_destinations_after_table_loss() {
        let m = SlotMap::new();
        let _id = m.image_born_impl(0x7001);

        m.table_copied_compact_impl(&[], 1_199, 100, false, false, 0);
        assert!(!m.sure());
        assert!(m.lost_destinations.load(Ordering::Acquire));
        assert_eq!(m.claim_all_impl(&[0x7001], 1, 1), Verdict::Unsure);

        {
            let mut shard = m.lock_slot(slot_shard_index(0xdead_0000));
            m.note_unknown(&mut shard, 0xdead_0000);
        }
        m.rescan_impl();
        assert!(!m.sure());
        assert!(m.lost_destinations.load(Ordering::Acquire));
        assert_eq!(m.claim_all_impl(&[0x7001], 1, 1), Verdict::Unsure);

        {
            let mut shard = m.lock_slot(slot_shard_index(0xdead_0000));
            m.clear_unknown(&mut shard, 0xdead_0000);
        }
        m.rescan_impl();
        assert!(m.sure());
        assert!(!m.lost_destinations.load(Ordering::Acquire));
        assert_eq!(m.sure_through.load(Ordering::Acquire), 1_199);
        assert_ne!(m.claim_all_impl(&[0x7001], 1, 1), Verdict::Unsure);
    }

    #[test]
    fn drain_compact_dedups_identical_and_non_image_duplicates_without_reread() {
        let m = SlotMap::new();
        m.next_id.store(96_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x9601);
        let id2 = m.image_born_impl(0x9602);
        let t1 = [0x6111_3200, 0x7222_4300, 0x8333_5400, 0x9000_0041, 1, 2, 3, 4];
        let t2 = [0x6111_3201, 0x7222_4301, 0x8333_5401, 0x9000_0041, 5, 6, 7, 8];
        let vsharp1 = [0x1111_1111, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        let vsharp2 = [0x2222_2222, 0, 128, 0x4000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&t1, 0x16_0000, 0, id1);
        crate::d3d12x::release_slots::view_written(&t2, 0x17_0000, 1, id2);

        let base = 0x9000_0000u64;
        m.heap_made_impl(
            base,
            Heap {
                bytes: 2048,
                visible: true,
                placed: false,
            },
        );
        let prev_epoch = super::begin_table_drain();

        let batch = vec![
            (base, t1),
            (base, t1),
            (base + 32, vsharp1),
            (base + 32, vsharp2),
            (base + 64, t2),
        ];
        m.table_copied_compact_impl(&batch, 0, 5, false, false, prev_epoch);
        assert_eq!(
            m.table_reread.load(Ordering::Relaxed),
            0,
            "identical image duplicates and differing non-image duplicates must need 0 rereads"
        );
        assert_eq!(
            m.named_of_impl(&[0x9601, 0x9602]),
            vec![(1, false, Some(0)), (1, false, Some(1))]
        );

        let conflict_batch = vec![(base, t1), (base, t2), (base + 64, vsharp1)];
        m.table_copied_compact_impl(&conflict_batch, 0, 8, false, false, prev_epoch);
        assert_eq!(
            m.table_reread.load(Ordering::Relaxed),
            1,
            "only the single conflicting duplicate slot should fall back to reread"
        );
        assert_eq!(
            m.named_of_impl(&[0x9602]),
            vec![(0, false, None)],
            "non-conflicting slot in the same 2 KiB block must still update via WB fast path"
        );

        crate::d3d12x::release_slots::forget(&[id1, id2]);
    }

    #[test]
    fn written_slots_are_kept_per_block_until_older_than_the_epoch_asked_for() {
        let mut w = super::Written::default();
        w.mark(5, 0b0001);
        w.mark(5, 0b0010);
        w.mark(7, 0b0100);
        assert_eq!(w.since(5), 0b0111);
        assert_eq!(w.since(6), 0b0100, "the epoch-5 slots are older than 6");
        assert_eq!(w.since(5), 0b0100, "and stay gone once dropped");
        w.mark(9, 0b1000);
        assert_eq!(w.since(8), 0b1000);
        assert_eq!(w.since(10), 0);

        let mut shard = super::SlotShard::new(std::sync::Arc::new(Vec::new()));
        let base = 0x9300_0000u64;
        let ep = super::DRAIN_EPOCH.load(Ordering::Acquire);
        shard.mark_written_range(base + 63 * 32, base + 66 * 32);
        assert_eq!(shard.raced_slots(base >> 11, ep), 1 << 63);
        assert_eq!(shard.raced_slots((base >> 11) + 1, ep), 0b11);
        shard.mark_written(base + 4096 + 40);
        assert_eq!(shard.raced_slots((base >> 11) + 2, ep), 0b110);
        assert_eq!(shard.raced_slots((base >> 11) + 3, ep), 0);
        shard.all_written_epoch = ep;
        assert_eq!(shard.raced_slots((base >> 11) + 3, ep), u64::MAX);
    }

    #[test]
    fn only_the_slots_we_wrote_in_a_block_are_read_back() {
        let m = SlotMap::new();
        m.next_id.store(99_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x9901);
        let id2 = m.image_born_impl(0x9902);
        let t1 = [0x6111_6200, 0x7222_7300, 0x8333_8400, 0x9000_0081, 1, 2, 3, 4];
        let t2 = [0x6111_6201, 0x7222_7301, 0x8333_8401, 0x9000_0081, 5, 6, 7, 8];
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&t1, 0x1c_0000, 0, id1);
        crate::d3d12x::release_slots::view_written(&t2, 0x1d_0000, 1, id2);
        let mut heap_mem = vec![AlignedSlot(vsharp); 192];
        let k0 = (0..64)
            .find(|k| (heap_mem.as_ptr() as u64 + k * 32).is_multiple_of(2048))
            .unwrap() as usize;
        let base = heap_mem.as_mut_ptr() as u64 + k0 as u64 * 32;
        m.heap_made_impl(
            base,
            Heap {
                bytes: (128 * 32) as u64,
                visible: true,
                placed: false,
            },
        );
        let prev_epoch = super::begin_table_drain();
        let slot64 = base + 64 * 32;
        assert!(m.written_impl(slot64, &t2, || {
            heap_mem[k0 + 64] = AlignedSlot(t2);
        }));
        let batch = vec![(slot64, t1), (slot64 + 32, t1)];
        m.table_copied_compact_impl(&batch, 0, 2, false, false, prev_epoch);
        assert_eq!(m.table_reread.load(Ordering::Relaxed), 1);
        assert_eq!(
            m.named_of_impl(&[0x9901, 0x9902]),
            vec![(1, false, Some(0)), (1, false, Some(1))]
        );
    }

    #[test]
    fn review2_a_record_claimed_inside_the_counter_reads_does_not_replace_a_newer_one() {
        let m = SlotMap::new();
        m.next_id.store(299_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x29901);
        let id2 = m.image_born_impl(0x29902);
        let t1 = [0x6111_b200, 0x7222_b300, 0x8333_b400, 0x9000_0071, 1, 2, 3, 4];
        let t2 = [0x6111_b201, 0x7222_b301, 0x8333_b401, 0x9000_0071, 5, 6, 7, 8];
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&t1, 0x2c_0000, 0, id1);
        crate::d3d12x::release_slots::view_written(&t2, 0x2d_0000, 1, id2);
        let mut heap_mem = vec![AlignedSlot(vsharp); 192];
        let k0 = (0..64)
            .find(|k| (heap_mem.as_ptr() as u64 + k * 32).is_multiple_of(2048))
            .unwrap() as usize;
        let base = heap_mem.as_mut_ptr() as u64 + k0 as u64 * 32;
        m.heap_made_impl(
            base,
            Heap {
                bytes: (128 * 32) as u64,
                visible: true,
                placed: false,
            },
        );
        let prev_epoch = super::begin_table_drain();
        heap_mem[k0] = AlignedSlot(t2);
        m.table_copied_compact_impl(&[(base, t2)], 0, 1, true, false, prev_epoch);
        let after_first = m.named_of_impl(&[0x29901, 0x29902]);
        assert_eq!(after_first, vec![(0, false, None), (1, false, Some(1))], "slot 0 names t2's image");
        m.table_copied_compact_with(&[(base, t1)], 0, 2, true, true, prev_epoch, &[base]);
        let after_second = m.named_of_impl(&[0x29901, 0x29902]);
        assert_eq!(
            after_second, after_first,
            "the heap holds the newer t2 in slot 0, the map took the older t1 record"
        );
    }

    #[test]
    fn review_a_stalled_shard_s_older_record_does_not_replace_a_newer_one_already_drained() {
        let m = SlotMap::new();
        m.next_id.store(298_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x29801);
        let id2 = m.image_born_impl(0x29802);
        let t1 = [0x6111_a200, 0x7222_a300, 0x8333_a400, 0x9000_0071, 1, 2, 3, 4];
        let t2 = [0x6111_a201, 0x7222_a301, 0x8333_a401, 0x9000_0071, 5, 6, 7, 8];
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&t1, 0x2a_0000, 0, id1);
        crate::d3d12x::release_slots::view_written(&t2, 0x2b_0000, 1, id2);
        let mut heap_mem = vec![AlignedSlot(vsharp); 192];
        let k0 = (0..64)
            .find(|k| (heap_mem.as_ptr() as u64 + k * 32).is_multiple_of(2048))
            .unwrap() as usize;
        let base = heap_mem.as_mut_ptr() as u64 + k0 as u64 * 32;
        m.heap_made_impl(
            base,
            Heap {
                bytes: (128 * 32) as u64,
                visible: true,
                placed: false,
            },
        );
        let prev_epoch = super::begin_table_drain();
        heap_mem[k0] = AlignedSlot(t2);
        m.table_copied_compact_impl(&[(base, t2)], 0, 1, true, false, prev_epoch);
        let after_first = m.named_of_impl(&[0x29801, 0x29802]);
        assert_eq!(after_first, vec![(0, false, None), (1, false, Some(1))], "slot 0 names t2's image");
        m.table_copied_compact_with(&[(base, t1)], 0, 2, false, true, prev_epoch, &[base]);
        let after_second = m.named_of_impl(&[0x29801, 0x29802]);
        assert_eq!(
            after_second, after_first,
            "the heap holds the newer t2 in slot 0, the map took the older t1 record"
        );
    }

    #[test]
    fn count_shard_single_first_promotes_and_merged_move_never_zeroes() {
        let m = SlotMap::new();
        m.next_id.store(97_000, Ordering::Relaxed);
        let id = m.image_born_impl(0x9701);
        let t_mip0 = [0x6111_4200, 0x7222_5300, 0x8333_6400, 0x9000_0051, 1, 2, 3, 4];
        let t_mip2 = [0x6111_4200, 0x7222_5300, 0x8333_6400, 0x9000_0051, 9, 8, 7, 6];
        let vsharp = [0x1111_1111, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&t_mip0, 0x18_0000, 0, id);
        crate::d3d12x::release_slots::view_written(&t_mip2, 0x18_0000, 2, id);

        let base = 0x9100_0000u64;
        m.heap_made_impl(
            base,
            Heap {
                bytes: 2048,
                visible: true,
                placed: false,
            },
        );
        let prev_epoch = super::begin_table_drain();

        m.table_copied_compact_impl(
            &[(base, t_mip2), (base + 32, t_mip2)],
            0,
            2,
            false,
            false,
            prev_epoch,
        );
        assert_eq!(count_for(&m, id, 2), 2);
        assert_eq!(total_counts_len(&m), 0, "single-first fast path must not touch counts map");
        assert_eq!(m.named_of_impl(&[0x9701]), vec![(2, false, Some(2))]);

        m.table_copied_compact_impl(&[(base + 64, t_mip0)], 0, 3, false, false, prev_epoch);
        assert_eq!(count_for(&m, id, 0), 1);
        assert_eq!(count_for(&m, id, 2), 2);
        assert_eq!(m.named_of_impl(&[0x9701]), vec![(3, false, Some(0))]);

        m.table_copied_compact_impl(
            &[
                (base, vsharp),
                (base + 32, vsharp),
                (base + 64, vsharp),
                (base + 96, t_mip2),
            ],
            0,
            7,
            false,
            false,
            prev_epoch,
        );
        assert_eq!(m.named_of_impl(&[0x9701]), vec![(1, false, Some(2))]);
        assert!(m.take_zeroed_impl().is_empty(), "inc must run before dec within same CountShard");

        m.table_copied_compact_impl(&[(base + 96, vsharp)], 0, 8, false, false, prev_epoch);
        assert_eq!(m.named_of_impl(&[0x9701]), vec![(0, false, None)]);
        assert_eq!(total_counts_len(&m), 0);
        assert_eq!(m.take_zeroed_impl(), vec![(0x18_0000, 0x9701)]);

        crate::d3d12x::release_slots::forget(&[id]);
    }

    #[test]
    fn table_drain_bumps_view_gen_for_concurrent_title_freed() {
        let m = SlotMap::new();
        let mut heap_mem = vec![0u8; 4096];
        let base = heap_mem.as_mut_ptr() as u64;
        let aligned = (base + super::SLOT - 1) & !(super::SLOT - 1);
        let bytes = (base + heap_mem.len() as u64) - aligned;
        m.heap_made_impl(
            aligned,
            Heap {
                bytes,
                visible: true,
                placed: false,
            },
        );
        let id = m.image_born_impl(0x1_0000_0001);
        let words = [0x3333_4444, 0x5555_6666, 0x7777_8888, 0x9000_0033, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&words, 0x55_0000, 1, id);

        let s_idx = slot_shard_index(aligned);
        let g0 = m.slots[s_idx].0.view_gen.load(Ordering::Acquire);
        let ep = super::begin_table_drain();
        m.table_copied_compact_impl(&[(aligned, words)], 0, 0, false, false, ep);
        let g1 = m.slots[s_idx].0.view_gen.load(Ordering::Acquire);
        assert!(
            g1 > g0,
            "drain_compact_copies must bump view_gen so concurrent title_freed re-peeks"
        );
        assert_eq!(count_for(&m, id, 1), 1);

        let mut heap_mem2 = vec![0u8; 2048 * 128];
        let base2 = heap_mem2.as_mut_ptr() as u64;
        let a1 = (base2 + super::SLOT - 1) & !(super::SLOT - 1);
        let bytes2 = (base2 + heap_mem2.len() as u64) - a1;
        m.heap_made_impl(
            a1,
            Heap {
                bytes: bytes2,
                visible: true,
                placed: false,
            },
        );
        let s1 = slot_shard_index(a1);
        let a2 = (1u64..128)
            .map(|k| a1 + k * 2048)
            .find(|&addr| slot_shard_index(addr) == s1)
            .expect("two 2 KiB blocks in 128 blocks must share a shard");
        unsafe {
            (a1 as *mut [u32; 8]).write_unaligned(words);
            (a2 as *mut [u32; 8]).write_unaligned(words);
        }
        let mut scratch = super::DrainScratch::default();
        let g2 = m.slots[s1].0.view_gen.load(Ordering::Acquire);
        let unsure = m.drain_dirty_sorted(&[a1, a2], &mut scratch);
        let g3 = m.slots[s1].0.view_gen.load(Ordering::Acquire);
        assert!(
            g3 >= g2 + 2,
            "drain_dirty_sorted must bump view_gen for each mutated block"
        );
        if !unsure {
            assert_eq!(count_for(&m, id, 1), 3);
        }

        crate::d3d12x::release_slots::forget(&[id]);
    }

    #[test]
    fn apply_copied_slots_updates_counts_across_empty_replace_and_clear() {
        let m = SlotMap::new();
        let mut buf = vec![0u8; 4096];
        let base = ((buf.as_mut_ptr() as u64) + super::SLOT - 1) & !(super::SLOT - 1);
        let bytes = (buf.as_ptr() as u64 + buf.len() as u64) - base;
        m.heap_made_impl(
            base,
            Heap {
                bytes,
                visible: true,
                placed: false,
            },
        );
        let id_a = m.image_born_impl(0x2_0000_0001);
        let id_b = m.image_born_impl(0x2_0000_0002);
        let slot_a = Slot { va: 0xa_0000, first: 0, image: id_a };
        let slot_b = Slot { va: 0xb_0000, first: 2, image: id_b };
        let words_a = [0x1111_0001u32; 8];
        let words_b = [0x2222_0002u32; 8];
        let bytes_a: Vec<u8> = words_a.iter().flat_map(|w| w.to_le_bytes()).collect();
        let bytes_b: Vec<u8> = words_b.iter().flat_map(|w| w.to_le_bytes()).collect();
        let zeros = vec![0u8; super::SLOT as usize];

        m.apply_copied_slots(base, 0, &bytes_a, &[Some(slot_a)]);
        assert_eq!(count_for(&m, id_a, 0), 1);
        assert_eq!(unsafe { (base as *const [u32; 8]).read_unaligned() }, words_a);

        m.apply_copied_slots(base, 0, &bytes_b, &[Some(slot_b)]);
        assert_eq!(count_for(&m, id_a, 0), 0);
        assert_eq!(count_for(&m, id_b, 2), 1);
        assert_eq!(unsafe { (base as *const [u32; 8]).read_unaligned() }, words_b);

        m.apply_copied_slots(base, 0, &zeros, &[None]);
        assert_eq!(count_for(&m, id_b, 2), 0);
        assert_eq!(unsafe { (base as *const [u32; 8]).read_unaligned() }, [0u32; 8]);
    }

    fn reread_dsts(m: &SlotMap, dsts: &[u64], next: u64) {
        let copies: Vec<(u64, [u32; 8])> = dsts.iter().map(|&dst| (dst, [0; 8])).collect();
        m.table_copied_compact_impl(&copies, 0, next, false, false, 0);
    }

    #[test]
    fn a_slot_the_title_freed_names_nothing_until_written_again() {
        let m = SlotMap::new();
        let mut mem = vec![[7u32; 8]; 4];
        let at = |buf: &mut Vec<[u32; 8]>, i: usize| std::ptr::addr_of_mut!(buf[i]) as u64;
        let (a0, a1, a2, a3) = (
            at(&mut mem, 0),
            at(&mut mem, 1),
            at(&mut mem, 2),
            at(&mut mem, 3),
        );
        let named = Slot {
            va: 0x5000,
            image: 7,
            first: 0,
        };
        m.heap_made_impl(
            a0,
            Heap {
                bytes: 128,
                visible: true,
                placed: false,
            },
        );
        for a in [a0, a1, a2, a3] {
            set_slot(&m, a, Some(named), true);
        }
        assert_eq!(slots_for(&m, 7), 4);
        mem[0][0] = 0x1234;
        m.title_freed_impl(a0);
        mem[3][0] = 0x1234;
        m.title_freed_impl(a3);
        set_slot(&m, a3, Some(named), true);
        assert_eq!(slots_for(&m, 7), 3, "a freed slot names nothing");
        let (_, r, _, _, _) = m.snapshot_totals_and_res();
        assert_eq!(r.title_frees, 2);
        assert_eq!(r.title_freed_named, 2);
    }

    #[test]
    fn table_copied_peeks_contiguous_runs_across_shards() {
        let m = SlotMap::new();
        m.next_id.store(20_000, Ordering::Relaxed);
        let id = m.image_born_impl(0x5001);
        let tsharp = [0x1122_3344, 0x5566_7788, 0x99aa_bbcc, 0x9000_0021, 7, 8, 9, 10];
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&tsharp, 0xa_0000, 1, id);

        let mut heap_mem = vec![[0u32; 8]; 128];
        for s in heap_mem.iter_mut().take(80) {
            *s = tsharp;
        }
        let base = heap_mem.as_mut_ptr() as u64;
        m.heap_made_impl(
            base,
            Heap {
                bytes: (128 * 32) as u64,
                visible: true,
                placed: false,
            },
        );
        let copies: Vec<(u64, [u32; 8])> = (0..80u64).map(|i| (base + i * 32, tsharp)).collect();
        m.table_copied_compact_impl(&copies, 0, 80, false, false, 0);
        assert_eq!(m.named_of_impl(&[0x5001]), vec![(80, false, Some(1))]);
        assert_eq!(m.drained.load(Ordering::Acquire), 80);

        for s in heap_mem.iter_mut().skip(50).take(30) {
            *s = vsharp;
        }
        let copies2: Vec<(u64, [u32; 8])> = (50..80u64).map(|i| (base + i * 32, vsharp)).collect();
        m.table_copied_compact_impl(&copies2, 0, 160, false, false, 0);
        assert_eq!(m.named_of_impl(&[0x5001]), vec![(50, false, Some(1))]);
        assert_eq!(m.drained.load(Ordering::Acquire), 160);

        let mut unaligned = [0u8; 13];
        assert!(crate::d3d12x::crumbs::peek(base + 3, &mut unaligned));
        let raw_bytes: [u8; 32] = unsafe { std::mem::transmute(tsharp) };
        assert_eq!(&unaligned, &raw_bytes[3..16]);

        crate::d3d12x::release_slots::forget(&[id]);
    }

    #[test]
    fn table_copied_dsts_coalesces_same_page_and_invalidates_resolve_cache() {
        let m = SlotMap::new();
        m.next_id.store(60_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x6001);
        let id2 = m.image_born_impl(0x6002);
        let t1 = [0x3311_2200, 0x4455_6677, 0x8899_aabb, 0x9000_0021, 1, 2, 3, 4];
        let t_gap = [0x9988_7766, 0x1122_3344, 0x5566_7788, 0x9000_0021, 5, 6, 7, 8];
        crate::d3d12x::release_slots::view_written(&t1, 0xb_0000, 0, id1);
        crate::d3d12x::release_slots::view_written(&t_gap, 0xc_0000, 0, id2);

        let mut heap_mem = vec![t_gap; 256];
        for &idx in &[0usize, 5, 19, 63, 64, 130, 145] {
            heap_mem[idx] = t1;
        }
        let base = heap_mem.as_mut_ptr() as u64;
        m.heap_made_impl(
            base,
            Heap {
                bytes: (256 * 32) as u64,
                visible: true,
                placed: false,
            },
        );

        let dsts = vec![
            base + 145 * 32,
            base + 5 * 32,
            base + 19 * 32,
            base + 5 * 32,
            base,
            base + 64 * 32,
            base + 63 * 32,
            base + 130 * 32,
            base + 145 * 32,
        ];
        reread_dsts(&m, &dsts, 9);
        assert_eq!(m.named_of_impl(&[0x6001]), vec![(7, false, Some(0))]);
        assert_eq!(
            m.named_of_impl(&[0x6002]),
            vec![(0, false, None)],
            "gap slots between dirty addresses must not be observed"
        );
        assert_eq!(m.drained.load(Ordering::Acquire), 9);

        crate::d3d12x::release_slots::view_written(&t1, 0xc_0000, 2, id2);
        heap_mem[200] = t1;
        let dsts_new = vec![base + 200 * 32];
        reread_dsts(&m, &dsts_new, 10);
        assert_eq!(
            m.named_of_impl(&[0x6002]),
            vec![(1, false, Some(2))],
            "resolve cache must reflect updated view_written mapping"
        );

        crate::d3d12x::release_slots::forget(&[id1, id2]);
        heap_mem[201] = t1;
        let dsts_gone = vec![base + 201 * 32];
        reread_dsts(&m, &dsts_gone, 11);
        assert_eq!(
            m.named_of_impl(&[0x6002]),
            vec![(1, false, Some(2))],
            "resolve cache must invalidate on forget"
        );
    }

    #[test]
    fn table_copied_dsts_aligned_fast_path_skips_unchanged_and_none_slots() {
        let m = SlotMap::new();
        m.next_id.store(90_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x9201);
        let id2 = m.image_born_impl(0x9202);
        let t1 = [0x5111_2200, 0x6222_3300, 0x7333_4400, 0x9000_0021, 1, 2, 3, 4];
        let t1_alt_tail = [0x5111_2200, 0x6222_3300, 0x7333_4400, 0x9000_0021, 9, 9, 9, 9];
        let t2 = [0x5111_2201, 0x6222_3301, 0x7333_4401, 0x9000_0021, 5, 6, 7, 8];
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&t1, 0xf_0000, 0, id1);
        crate::d3d12x::release_slots::view_written(&t2, 0x10_0000, 1, id2);

        let mut heap_mem = vec![AlignedSlot(vsharp); 128];
        let base = heap_mem.as_mut_ptr() as u64;
        assert_eq!(base & 31, 0);
        m.heap_made_impl(
            base,
            Heap {
                bytes: (128 * 32) as u64,
                visible: true,
                placed: false,
            },
        );

        let all_none: Vec<u64> = (0..64u64).map(|i| base + i * 32).collect();
        reread_dsts(&m, &all_none, 64);
        assert_eq!(total_slots(&m), 0);

        for i in 0..4 {
            heap_mem[i] = AlignedSlot(t1);
        }
        let mixed: Vec<u64> = (0..64u64).map(|i| base + i * 32).collect();
        reread_dsts(&m, &mixed, 128);
        assert_eq!(m.named_of_impl(&[0x9201]), vec![(4, false, Some(0))]);

        heap_mem[1] = AlignedSlot(t1_alt_tail);
        let repeat: Vec<u64> = (0..64u64).map(|i| base + i * 32).collect();
        reread_dsts(&m, &repeat, 192);
        assert_eq!(m.named_of_impl(&[0x9201]), vec![(4, false, Some(0))]);
        assert!(m.take_zeroed_impl().is_empty());

        heap_mem[0] = AlignedSlot(t2);
        for i in 1..4 {
            heap_mem[i] = AlignedSlot(vsharp);
        }
        let update: Vec<u64> = (0..4u64).map(|i| base + i * 32).collect();
        reread_dsts(&m, &update, 196);
        assert_eq!(m.named_of_impl(&[0x9201]), vec![(0, false, None)]);
        assert_eq!(m.named_of_impl(&[0x9202]), vec![(1, false, Some(1))]);
        assert_eq!(m.take_zeroed_impl(), vec![(0xf_0000, 0x9201)]);

        crate::d3d12x::release_slots::forget(&[id1, id2]);
    }

    #[test]
    fn table_copied_compact_avoids_reread_for_unraced_blocks_and_rereads_raced_blocks() {
        let m = SlotMap::new();
        m.next_id.store(95_000, Ordering::Relaxed);
        let id1 = m.image_born_impl(0x9501);
        let id2 = m.image_born_impl(0x9502);
        let t1 = [0x6111_2200, 0x7222_3300, 0x8333_4400, 0x9000_0021, 1, 2, 3, 4];
        let t2 = [0x6111_2201, 0x7222_3301, 0x8333_4401, 0x9000_0021, 5, 6, 7, 8];
        let vsharp = [0x1234_5678, 0, 64, 0x3000_0000, 0, 0, 0, 0];
        crate::d3d12x::release_slots::view_written(&t1, 0x11_0000, 0, id1);
        crate::d3d12x::release_slots::view_written(&t2, 0x12_0000, 1, id2);

        let mut heap_mem = vec![AlignedSlot(vsharp); 128];
        let base = heap_mem.as_mut_ptr() as u64;
        assert_eq!(base & 31, 0);
        m.heap_made_impl(
            base,
            Heap {
                bytes: (128 * 32) as u64,
                visible: true,
                placed: false,
            },
        );
        let prev_epoch = super::begin_table_drain();

        let unraced: Vec<(u64, [u32; 8])> = (0..4u64)
            .map(|i| (base + i * 32, t1))
            .chain((4..16u64).map(|i| (base + i * 32, vsharp)))
            .collect();
        m.table_copied_compact_impl(&unraced, 0, 16, false, false, prev_epoch);
        assert_eq!(m.table_reread.load(Ordering::Relaxed), 0, "unraced block must do 0 rereads");
        assert_eq!(m.named_of_impl(&[0x9501]), vec![(4, false, Some(0))]);

        let slot64 = base + 64 * 32;
        assert!(m.written_impl(slot64, &t2, || {
            heap_mem[64] = AlignedSlot(t2);
        }));
        let raced_batch = vec![(slot64, t1)];
        m.table_copied_compact_impl(&raced_batch, 0, 17, false, false, prev_epoch);
        assert_eq!(
            m.table_reread.load(Ordering::Relaxed),
            1,
            "raced block must fall back to reread"
        );
        assert_eq!(
            m.named_of_impl(&[0x9501, 0x9502]),
            vec![(4, false, Some(0)), (1, false, Some(1))],
            "reread must preserve newer written_impl value t2 over stale ring record t1"
        );

        crate::d3d12x::release_slots::forget(&[id1, id2]);
    }

    #[test]
    fn rescan_reconciles_missed_heap_slot_and_clears_lost_destinations() {
        let m = SlotMap::new();
        m.next_id.store(30_000, Ordering::Relaxed);
        let named_id = m.image_born_impl(0x8001);
        let _unused_id = m.image_born_impl(0x8002);
        let tsharp = [0x2233_4455, 0x6677_8899, 0xaabb_ccdd, 0x9000_0031, 1, 2, 3, 4];
        crate::d3d12x::release_slots::view_written(&tsharp, 0xb_0000, 0, named_id);

        let mut heap_mem = vec![AlignedSlot([0u32; 8]); 64];
        let base = heap_mem.as_mut_ptr() as u64;
        assert_eq!(base & 31, 0);
        m.heap_made_impl(
            base,
            Heap {
                bytes: (64 * 32) as u64,
                visible: true,
                placed: false,
            },
        );

        heap_mem[7] = AlignedSlot(tsharp);
        m.table_copied_compact_impl(&[], 1_199, 100, false, false, 0);
        assert!(m.lost_destinations.load(Ordering::Acquire));
        assert_eq!(m.named_of_impl(&[0x8001, 0x8002]), vec![(0, false, None), (0, false, None)]);

        assert!(m.rescan_impl());
        assert!(m.sure());
        assert!(!m.lost_destinations.load(Ordering::Acquire));
        assert_eq!(
            m.named_of_impl(&[0x8001, 0x8002]),
            vec![(1, false, Some(0)), (0, false, None)]
        );

        crate::d3d12x::release_slots::forget(&[named_id]);
    }

    #[test]
    fn rescan_does_not_mark_unchanged_shards_all_written_and_repairs_only_changed_slots() {
        let m = SlotMap::new();
        m.next_id.store(31_000, Ordering::Relaxed);
        let id = m.image_born_impl(0x8101);
        let tsharp = [0x3344_5566, 0x7788_99aa, 0xbbcc_ddee, 0x9000_0031, 9, 8, 7, 6];
        crate::d3d12x::release_slots::view_written(&tsharp, 0xc_0000, 0, id);

        // 4 contiguous 2 KiB blocks -> 4 distinct SlotShards.
        let mut heap_mem = vec![AlignedSlot([0u32; 8]); 256];
        let base = heap_mem.as_mut_ptr() as u64;
        assert_eq!(base & 31, 0);
        m.heap_made_impl(
            base,
            Heap {
                bytes: (256 * 32) as u64,
                visible: true,
                placed: false,
            },
        );
        // Advance drain epoch past `heap_made_impl` so `all_written_epoch` is strictly older.
        let ep_after_heap = super::begin_table_drain();
        let ep_before_rescan = super::begin_table_drain();
        assert!(ep_before_rescan > ep_after_heap);

        // Simulate a lost write only in block 0, slot 7; blocks 1..3 remain unchanged/empty.
        heap_mem[7] = AlignedSlot(tsharp);
        m.table_copied_compact_impl(&[], 42, 10, false, false, 0);
        assert!(m.rescan_impl());
        assert!(m.sure());
        assert_eq!(m.named_of_impl(&[0x8101]), vec![(1, false, Some(0))]);

        let changed_addr = base + 7 * super::SLOT;
        let changed_blk = super::slot_block(changed_addr);
        let changed_shard = slot_shard_index(changed_addr);
        {
            let mut s = m.lock_slot(changed_shard);
            assert!(
                s.all_written_epoch < ep_before_rescan,
                "rescan must not mark the entire shard all_written"
            );
            assert_eq!(
                s.raced_slots(changed_blk, ep_before_rescan),
                super::slot_bit(changed_addr),
                "only the repaired slot bit should be marked raced"
            );
        }
        // Unchanged blocks in other shards must have zero raced slots.
        for blk_idx in 1..4u64 {
            let addr = base + blk_idx * 2048;
            let s_idx = slot_shard_index(addr);
            if s_idx != changed_shard {
                let mut s = m.lock_slot(s_idx);
                assert_eq!(
                    s.raced_slots(super::slot_block(addr), ep_before_rescan),
                    0,
                    "unchanged shard {s_idx} must not be marked written by rescan"
                );
            }
        }

        // Clearing the slot in heap memory and rescanning again drops the count back to 0.
        heap_mem[7] = AlignedSlot([0u32; 8]);
        m.table_copied_compact_impl(&[], 1, 11, false, false, 0);
        assert!(m.rescan_impl());
        assert_eq!(m.named_of_impl(&[0x8101]), vec![(0, false, None)]);

        crate::d3d12x::release_slots::forget(&[id]);
    }

}
