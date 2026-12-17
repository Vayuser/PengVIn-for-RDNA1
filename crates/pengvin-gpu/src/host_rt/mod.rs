//! Structures built into the title's structure memory live in place in the identity-mapped host buffers, named by their card address;
//! only prebuilt/rehydrated ones live in `AsSlabPool` and resolve on the TLAS build's own list via `PrepKernel::RemapInstances`.
//! A structure follows its memory, never a resource: a buffer resource going away ends it only when it owned the memory (`buffer_destroyed`).

pub(crate) mod blocks;
pub use blocks::{note_backing, note_free};
pub mod bvh_cache;
pub mod instance_filter;
pub mod kernels;
pub mod pool;
pub mod types;
pub mod console_blas;
pub mod gone;
pub mod hidden;
pub(crate) mod remap;
pub(crate) mod rows;
mod steps;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use pengvin_probe::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::d3d12x::{list, sync};
use crate::object::This;
use crate::vk::context::VkContext;
use crate::vk::ffi::*;

pub mod console_tlas;
use kernels::{
    CopyDwordsArgs, DecodeMeshletIbArgs, DecodeQuant24Args, HostRtPipelines, PrepKernel,
    RemapInstancesArgs,
};
use pool::{
    AsSlabPool, BlasEntry, BlasGeomMeta, BlasHistory, CompactedSizeRing, CompactedSizeSlot,
    DeviceRing, OwnedAs, PinnedResources, QueryPoolRing, RemapTableBuf, RemapTablePool,
    Retirement, TlasTable, create_as_in_block, create_as_in_place, create_as_in_pool, make_scratch_ring,
    make_staging_ring,
};
pub use gone::{Freed, Gone, Held, Hider, Holds, Order, When};
pub use types::{
    D3D12_AS_TYPE_BOTTOM_LEVEL, D3D12_AS_TYPE_TOP_LEVEL, D3D12_BUILD_FLAG_PERFORM_UPDATE,
    D3D12_COPY_MODE_CLONE, D3D12_COPY_MODE_COMPACT, D3D12_ELEMENTS_LAYOUT_ARRAY,
    D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS, D3D12_POSTBUILD_COMPACTED_SIZE,
    D3D12_POSTBUILD_CURRENT_SIZE, D3D12_POSTBUILD_SERIALIZATION, MESHLET_FLIP_WINDING_BIT,
    OwnedBuild, OwnedGeometry, ROCKSTAR_MESHLET_IFMT, ROCKSTAR_QUANT24_VFMT, XboxBatchedBuildDesc2,
    XboxBuildDesc, XboxBuildInputs, XboxGeometryDesc, XboxPostbuildDesc, XboxPrebuildInfo,
    align_prebuild_sizes, read_batched_desc2, read_build_desc, read_geometries, read_inputs,
};
use types::{
    triangle_primitive_count, vk_build_flags, vk_geometry_flags, vk_index_type, vk_vertex_format,
    vk_vertex_min_stride,
};

pub const MAX_BLAS_BATCH: usize = 64;
const SCRATCH_BATCH_BUDGET: u64 = 16 << 20;
const STATS_LOG_INTERVAL: Duration = Duration::from_secs(10);

/// A lifted walk reads nothing in the console's nodes and the console's walk nothing in the host's structures: the two never mix.
pub(crate) fn ray_nodes(stands_in: bool, had: pengvin_shader::RayNodes) -> pengvin_shader::RayNodes {
    if stands_in { pengvin_shader::RayNodes::Structures } else { had }
}

/// One answer per process, read by the builder boundary, [`ray_nodes`] and the barriers' access bits; made by whoever asks first.
pub(crate) struct Decision(OnceLock<bool>);

impl Decision {
    pub(crate) const fn new() -> Self {
        Self(OnceLock::new())
    }

    pub(crate) fn settle(&self, decide: impl FnOnce() -> bool) -> bool {
        *self.0.get_or_init(decide)
    }

    /// Made "the console's" if none was yet, for whoever binds the title's imports before the host was asked.
    pub(crate) fn settle_on_the_console(&self) -> bool {
        self.settle(|| false)
    }

    pub(crate) fn get(&self) -> Option<bool> {
        self.0.get().copied()
    }
}

static STANDS_IN: Decision = Decision::new();

pub fn probe() -> bool {
    STANDS_IN.settle(|| {
        VkContext::global().is_ok_and(|ctx| {
            let host = ctx.host();
            if let Some(why) = host.host_rt_refusal() {
                tracing::info!("host_rt: the console's BVH and its walks stay, the host's structures do not stand in: {why}");
            }
            host.host_rt()
        })
    })
}

/// [`probe`]'s answer without asking the host (false until asked); never opens the device, so CPU-only tests stay without one.
pub fn active() -> bool {
    STANDS_IN.get().unwrap_or(false)
}

/// Settles an unasked process on the console's builder: a later [`probe`] must not move the programs to the host's structures.
pub fn settled_for_the_registry() -> bool {
    STANDS_IN.settle_on_the_console()
}

fn geom_meta_from_vk(
    g: &VkAccelerationStructureGeometryKHR,
    r: &VkAccelerationStructureBuildRangeInfoKHR,
) -> BlasGeomMeta {
    if g.geometryType == VK_GEOMETRY_TYPE_TRIANGLES_KHR {
        let t = unsafe { &g.geometry.triangles };
        BlasGeomMeta {
            geom_type: g.geometryType,
            geom_flags: g.flags,
            vertex_format: t.vertexFormat,
            index_type: t.indexType,
            max_vertex: t.maxVertex,
            prim_count: r.primitiveCount,
        }
    } else {
        BlasGeomMeta {
            geom_type: g.geometryType,
            geom_flags: g.flags,
            vertex_format: 0,
            index_type: VK_INDEX_TYPE_NONE_KHR,
            max_vertex: 0,
            prim_count: r.primitiveCount,
        }
    }
}

pub fn ray_nodes_now(had: pengvin_shader::RayNodes) -> pengvin_shader::RayNodes {
    ray_nodes(active(), had)
}

#[derive(Default, Debug, Clone, Copy)]
pub struct HostRtStatsSnapshot {
    pub prebuild_calls: u64,
    pub blas_builds: u64,
    pub blas_updates: u64,
    pub blas_rehydrates: u64,
    pub tlas_builds: u64,
    pub copies: u64,
    pub compact_blas: CompactionTally,
    pub compact_tlas: CompactionTally,
    pub vk_blas_calls: u64,
    pub quant24_dispatches: u64,
    pub meshlet_dispatches: u64,
    pub transform_copies: u64,
    pub postbuild_queries: u64,
    pub failures: u64,
    pub oversized_builds: u64,
    pub unknown_update_sources: u64,
    pub update_flag_mismatches: u64,
    pub live_blases: usize,
    pub in_place_blases: usize,
    pub redirected_blases: usize,
    pub left_blases: usize,
    pub left_slab_bytes: u64,
    pub left_ever: u64,
    pub left_freed: u64,
    pub left_built_over: u64,
    pub left_named: u64,
    pub hidden_blases: u64,
    pub hidden_no_view: u64,
    pub hidden_rebuilt: u64,
    pub hidden_same_back: u64,
    pub hidden_others_back: u64,
    pub hidden_same_shown: u64,
    pub placed_block: u64,
    pub placed_identity: u64,
    pub placed_pool: u64,
    pub straddle: u64,
    pub blocks_made: u64,
    pub blocks_refused: u64,
    pub blocks_retired: u64,
    pub block_notes_lost: u64,
    pub live_tlas_slots: usize,
    pub peak_tlas_slots: usize,
    pub slot_rows: rows::RowStats,
    pub live_as_bytes: u64,
    pub compact_src_live_bytes: u64,
    pub slab_count: usize,
    pub slab_bytes: u64,
    pub missing_structures: u64,
    pub masked_unbuilt: u64,
    pub first_missing: Option<MissingStructure>,
    pub presents: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingStructure {
    pub tlas_va: u64,
    pub instances: u32,
    pub first_index: u32,
    pub first_blas_va: u64,
    pub gone: Option<Gone>,
    pub order: Option<Order>,
    pub buffer_now: bool,
    pub shown_now: bool,
    pub pages: Option<hidden::Seen>,
}

#[derive(Default, Debug)]
struct MissingTally {
    missing: u64,
    masked_unbuilt: u64,
    left_named: u64,
    first: Option<MissingStructure>,
}

impl MissingTally {
    fn add(
        &mut self,
        tail: remap::Tail,
        gone: impl FnOnce(u64) -> Option<gone::Kept>,
        now: impl FnOnce(u64) -> (bool, bool, Option<hidden::Seen>),
    ) -> Option<(MissingStructure, bool)> {
        let s = tail.stats;
        self.masked_unbuilt += u64::from(s.misses.saturating_sub(s.missing));
        self.left_named += u64::from(s.left_named);
        let (first_index, first_blas_va) = s.first_missing?;
        self.missing += u64::from(s.missing);
        let kept = gone(first_blas_va);
        let (buffer_now, shown_now, pages) = now(first_blas_va);
        let m = MissingStructure {
            tlas_va: tail.tlas_va,
            instances: s.missing,
            first_index,
            first_blas_va,
            gone: kept.map(|kept| kept.gone),
            order: kept.map(|kept| Order {
                built: kept.built,
                noted: kept.when,
                recorded: tail.recorded,
                filled: tail.filled,
                given: tail.given,
                waited_us: tail.waited_us,
                held: tail.held,
            }),
            buffer_now,
            shown_now,
            pages,
        };
        let first = self.first.is_none();
        if first {
            self.first = Some(m);
        }
        Some((m, first))
    }
}

#[derive(Default)]
struct Stats {
    prebuild_calls: AtomicU64,
    blas_builds: AtomicU64,
    blas_updates: AtomicU64,
    blas_rehydrates: AtomicU64,
    left_ever: AtomicU64,
    left_freed: AtomicU64,
    left_built_over: AtomicU64,
    tlas_builds: AtomicU64,
    copies: AtomicU64,
    compact_blas: CompactionTally,
    compact_tlas: CompactionTally,
    vk_blas_calls: AtomicU64,
    quant24_dispatches: AtomicU64,
    meshlet_dispatches: AtomicU64,
    transform_copies: AtomicU64,
    postbuild_queries: AtomicU64,
    failures: AtomicU64,
    oversized_builds: AtomicU64,
    unknown_update_sources: AtomicU64,
    update_flag_mismatches: AtomicU64,
    placed_block: AtomicU64,
    placed_identity: AtomicU64,
    placed_pool: AtomicU64,
    straddle: AtomicU64,
    blocks_made: AtomicU64,
    blocks_refused: AtomicU64,
    blocks_retired: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactOutcome {
    NotAllowed,
    SizeUnknown,
    NotSmaller,
    Shrunk,
}

/// `src_bytes - dst_bytes` is what compaction saved in the copies alone; it says nothing about the source being freed.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionTally {
    pub requests: u64,
    pub not_allowed: u64,
    pub size_unknown: u64,
    pub not_smaller: u64,
    pub shrunk: u64,
    pub src_bytes: u64,
    pub dst_bytes: u64,
}

impl CompactionTally {
    pub fn record(&mut self, outcome: CompactOutcome, src_size: u64, dst_size: u64) {
        self.requests += 1;
        self.src_bytes += src_size;
        self.dst_bytes += dst_size;
        match outcome {
            CompactOutcome::NotAllowed => self.not_allowed += 1,
            CompactOutcome::SizeUnknown => self.size_unknown += 1,
            CompactOutcome::NotSmaller => self.not_smaller += 1,
            CompactOutcome::Shrunk => self.shrunk += 1,
        }
    }

    pub fn kept(&self) -> u64 {
        self.not_allowed + self.size_unknown + self.not_smaller
    }

    pub fn saved_bytes(&self) -> u64 {
        self.src_bytes.saturating_sub(self.dst_bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PrebuildKey {
    pub is_tlas: bool,
    pub num_descs: u32,
    pub prim_total: u64,
    pub vk_flags: VkFlags,
}

#[derive(Default, Debug)]
pub(crate) struct PrebuildBudgetTracker {
    prebuilds: HashMap<PrebuildKey, XboxPrebuildInfo>,
    buffers: BTreeMap<u64, u64>,
}

impl PrebuildBudgetTracker {
    pub(crate) fn record_prebuild(&mut self, key: PrebuildKey, info: XboxPrebuildInfo) {
        self.prebuilds.insert(key, info);
    }

    pub(crate) fn note_buffer(&mut self, start: u64, len: u64) {
        if start != 0 && len != 0 {
            self.buffers.insert(start, len);
        }
    }

    pub(crate) fn release_range(&mut self, start: u64, len: u64) {
        if len == 0 {
            return;
        }
        self.buffers.retain(|&va, _| !range_contains(start, len, va));
    }

    fn buffer_containing(&self, va: u64) -> Option<(u64, u64)> {
        let (&start, &len) = self.buffers.range(..=va).next_back()?;
        (va < start.saturating_add(len)).then_some((start, len))
    }

    fn lookup_prebuild(&self, key: PrebuildKey) -> Option<XboxPrebuildInfo> {
        if let Some(&info) = self.prebuilds.get(&key) {
            return Some(info);
        }
        if key.is_tlas {
            // The title typically queries prebuild for a TLAS's max instance count and
            // builds with `num_inst <= max_instances`.
            return self
                .prebuilds
                .iter()
                .filter(|(k, _)| {
                    k.is_tlas && k.vk_flags == key.vk_flags && k.num_descs >= key.num_descs
                })
                .min_by_key(|(k, _)| k.num_descs)
                .map(|(_, &info)| info);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_build(
        &self,
        key: PrebuildKey,
        is_update: bool,
        dest_va: u64,
        needed_as: u64,
        dest_bytes: u64,
        scratch_va: u64,
        needed_scratch: u64,
        check_dest_bounds: bool,
    ) -> Result<(), String> {
        let kind = if key.is_tlas { "TLAS" } else { "BLAS" };
        if let Some(told) = self.lookup_prebuild(key) {
            if needed_as > told.result_data_max_size {
                return Err(format!(
                    "{kind} build at {dest_va:#x} needs {needed_as}B > prebuild budget {}B (descs={} prims={} flags={:#x})",
                    told.result_data_max_size, key.num_descs, key.prim_total, key.vk_flags
                ));
            }
            let told_scratch = if is_update {
                told.update_scratch_data_size
            } else {
                told.scratch_data_size
            };
            if needed_scratch > told_scratch {
                return Err(format!(
                    "{kind} {} at {dest_va:#x} needs {needed_scratch}B scratch > prebuild budget {told_scratch}B (descs={} prims={} flags={:#x})",
                    if is_update { "update" } else { "build" },
                    key.num_descs,
                    key.prim_total,
                    key.vk_flags
                ));
            }
        }
        if check_dest_bounds
            && dest_va != 0
            && let Some((b_start, b_len)) = self.buffer_containing(dest_va)
        {
            let b_end = b_start.saturating_add(b_len);
            if dest_va.saturating_add(dest_bytes) > b_end {
                return Err(format!(
                    "{kind} dest {dest_va:#x} + {dest_bytes}B exceeds buffer [{b_start:#x}, {b_end:#x})"
                ));
            }
        }
        if scratch_va != 0
            && let Some((b_start, b_len)) = self.buffer_containing(scratch_va)
        {
            let b_end = b_start.saturating_add(b_len);
            if scratch_va.saturating_add(needed_scratch) > b_end {
                return Err(format!(
                    "{kind} scratch {scratch_va:#x} + {needed_scratch}B exceeds buffer [{b_start:#x}, {b_end:#x})"
                ));
            }
        }
        Ok(())
    }
}

/// `Ok(true)`: in-place update reusing `src`; `Ok(false)`: dest disjoint from src;
/// `Err`: in-place exceeds `src_size` or out-of-place overlaps `src` (VUID-vkCmdBuildAccelerationStructuresKHR-pInfos-03668).
pub(crate) fn validate_update_placement(
    is_tlas: bool,
    dest_va: u64,
    src_key: u64,
    src_size: u64,
    needed_as: u64,
) -> Result<bool, String> {
    let kind = if is_tlas { "TLAS" } else { "BLAS" };
    if dest_va == src_key {
        if src_size >= needed_as {
            return Ok(true);
        }
        return Err(format!(
            "{kind} in-place UPDATE at {dest_va:#x} needs {needed_as}B > source AS size {src_size}B (VUID-03668)"
        ));
    }
    let src_end = src_key.saturating_add(src_size);
    let dst_end = dest_va.saturating_add(needed_as);
    if dest_va < src_end && src_key < dst_end {
        return Err(format!(
            "{kind} out-of-place UPDATE dest [{dest_va:#x}, {dst_end:#x}) overlaps source [{src_key:#x}, {src_end:#x}) (VUID-03668)"
        ));
    }
    Ok(false)
}

/// Verifies an `UPDATE` request has a known, updatable source; never silently falls back to `BUILD`.
pub(crate) fn check_update_source(
    is_tlas: bool,
    wants_update: bool,
    src_key: u64,
    src_vk_flags: Option<VkFlags>,
) -> Result<bool, String> {
    if !wants_update {
        return Ok(false);
    }
    let kind = if is_tlas { "TLAS" } else { "BLAS" };
    match src_vk_flags {
        None => Err(format!(
            "{kind} UPDATE requested for unknown source {src_key:#x}"
        )),
        Some(f) if (f & VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR) == 0 => Err(format!(
            "{kind} UPDATE requested for source {src_key:#x} built without ALLOW_UPDATE (vk_flags={f:#x})"
        )),
        Some(_) => Ok(true),
    }
}

pub struct HostRtEngine {
    ctx: &'static VkContext,
    scratch_align: u64,
    in_place_mode: bool,
    position_fetch: bool,
    pipelines: HostRtPipelines,
    as_pool: AsSlabPool,
    scratch: DeviceRing,
    staging: DeviceRing,
    compacted_sizes: CompactedSizeRing,
    query_pools: QueryPoolRing,
    blases: HashMap<u64, BlasEntry>,
    /// Disjoint live in-place BLAS ranges (`va -> size`), in sync with `blases`, for O(log N) overlap checks.
    in_place_blases: BTreeMap<u64, u64>,
    /// Structures whose host BDA differs from their title VA, in order: a build in place asks which start inside it.
    redirects: BTreeMap<u64, u64>,
    tlas_table: TlasTable,
    /// Set 0's rows for structures in `dev.portable`; separate from `tlas_table`, whose buffer moves when it grows.
    slot_rows: rows::SlotRows,
    budgets: Mutex<PrebuildBudgetTracker>,
    compact_sources: HashMap<usize, Weak<OwnedAs>>,
    retirement: Retirement,
    blocks: blocks::Blocks<Arc<blocks::BlockBuf>>,
    block_refusals_said: std::collections::HashSet<&'static str>,
    block_overflow_said: bool,
    block_host_said: bool,
    sub: u64,
    stats: Stats,
    remap: Arc<Remap>,
    remap_pool: RemapTablePool,
    missing: MissingTally,
    unplaced_said: bool,
    postbuild_failure_said: bool,
    gones: gone::Gones,
    last_log: Option<Instant>,
}

impl HostRtEngine {
    pub fn new(ctx: &'static VkContext) -> Result<Self, String> {
        if !ctx.extensions.acceleration_structure {
            return Err("VK_KHR_acceleration_structure not enabled on VkContext".into());
        }
        let pipelines = HostRtPipelines::new(ctx)?;
        let tlas_table = TlasTable::new(ctx)?;
        let scratch_align = u64::from(
            ctx.acceleration_structure_props
                .minAccelerationStructureScratchOffsetAlignment,
        )
        .max(256);
        let in_place_mode = crate::um::identity_type().is_some();
        let position_fetch = ctx.extensions.ray_tracing_position_fetch;
        let mut budgets = PrebuildBudgetTracker::default();
        if let Some(m) = BUFFER_ALLOCS.get() {
            let map = m.lock().unwrap_or_else(|e| e.into_inner());
            for (&start, &len) in map.iter() {
                budgets.note_buffer(start, len);
            }
        }
        Ok(Self {
            ctx,
            scratch_align,
            in_place_mode,
            position_fetch,
            pipelines,
            as_pool: AsSlabPool::new(ctx),
            scratch: make_scratch_ring(ctx),
            staging: make_staging_ring(ctx),
            compacted_sizes: CompactedSizeRing::new(ctx),
            query_pools: QueryPoolRing::new(ctx),
            blases: HashMap::new(),
            in_place_blases: BTreeMap::new(),
            redirects: BTreeMap::new(),
            tlas_table,
            slot_rows: rows::SlotRows::new(),
            budgets: Mutex::new(budgets),
            compact_sources: HashMap::new(),
            retirement: Retirement::new(),
            blocks: blocks::Blocks::default(),
            block_refusals_said: std::collections::HashSet::new(),
            block_overflow_said: false,
            block_host_said: false,
            sub: 0,
            stats: Stats::default(),
            remap: Arc::default(),
            remap_pool: RemapTablePool::default(),
            missing: MissingTally::default(),
            unplaced_said: false,
            postbuild_failure_said: false,
            gones: gone::Gones::default(),
            last_log: None,
        })
    }

    pub fn lookup_blas(&self, console_va: u64) -> Option<Arc<OwnedAs>> {
        self.blases.get(&console_va).map(|e| Arc::clone(&e.as_obj))
    }

    pub fn lookup_tlas(&self, console_va: u64) -> Option<Arc<OwnedAs>> {
        self.tlas_table
            .find(console_va)
            .and_then(|(_, slot)| slot.as_obj.as_ref().map(Arc::clone))
    }

    pub fn tlas_table_bda(&self) -> u64 {
        self.tlas_table.buf.alloc.device_address
    }

    pub fn stats(&self) -> HostRtStatsSnapshot {
        let (slab_count, slab_bytes) = self.as_pool.stats();
        let (mut left_blases, mut left_slab_bytes) = (0usize, 0u64);
        for e in self.blases.values().filter(|e| e.left) {
            left_blases += 1;
            if !e.as_obj.is_in_place() {
                left_slab_bytes += e.as_obj.size;
            }
        }
        let live_as_bytes =
            self.blases.values().map(|e| e.as_obj.size).sum::<u64>() + self.tlas_table.live_bytes();
        let compact_src_live_bytes = self
            .compact_sources
            .values()
            .filter_map(Weak::upgrade)
            .map(|a| a.size)
            .sum();
        let hid = hidden().tally();
        HostRtStatsSnapshot {
            prebuild_calls: self.stats.prebuild_calls.load(Ordering::Relaxed),
            blas_builds: self.stats.blas_builds.load(Ordering::Relaxed),
            blas_updates: self.stats.blas_updates.load(Ordering::Relaxed),
            blas_rehydrates: self.stats.blas_rehydrates.load(Ordering::Relaxed),
            tlas_builds: self.stats.tlas_builds.load(Ordering::Relaxed),
            copies: self.stats.copies.load(Ordering::Relaxed),
            compact_blas: self.stats.compact_blas,
            compact_tlas: self.stats.compact_tlas,
            vk_blas_calls: self.stats.vk_blas_calls.load(Ordering::Relaxed),
            quant24_dispatches: self.stats.quant24_dispatches.load(Ordering::Relaxed),
            meshlet_dispatches: self.stats.meshlet_dispatches.load(Ordering::Relaxed),
            transform_copies: self.stats.transform_copies.load(Ordering::Relaxed),
            postbuild_queries: self.stats.postbuild_queries.load(Ordering::Relaxed),
            failures: self.stats.failures.load(Ordering::Relaxed),
            oversized_builds: self.stats.oversized_builds.load(Ordering::Relaxed),
            unknown_update_sources: self.stats.unknown_update_sources.load(Ordering::Relaxed),
            update_flag_mismatches: self.stats.update_flag_mismatches.load(Ordering::Relaxed),
            live_blases: self.blases.len(),
            in_place_blases: self.in_place_blases.len(),
            redirected_blases: self.redirects.len(),
            left_blases,
            left_slab_bytes,
            left_ever: self.stats.left_ever.load(Ordering::Relaxed),
            left_freed: self.stats.left_freed.load(Ordering::Relaxed),
            left_built_over: self.stats.left_built_over.load(Ordering::Relaxed),
            left_named: self.missing.left_named,
            hidden_blases: hid.ended,
            hidden_no_view: hid.no_view,
            hidden_rebuilt: hid.rebuilt,
            hidden_same_back: hid.same_back,
            hidden_others_back: hid.others_back,
            hidden_same_shown: hid.same_shown,
            placed_block: self.stats.placed_block.load(Ordering::Relaxed),
            placed_identity: self.stats.placed_identity.load(Ordering::Relaxed),
            placed_pool: self.stats.placed_pool.load(Ordering::Relaxed),
            straddle: self.stats.straddle.load(Ordering::Relaxed),
            blocks_made: self.stats.blocks_made.load(Ordering::Relaxed),
            blocks_refused: self.stats.blocks_refused.load(Ordering::Relaxed),
            blocks_retired: self.stats.blocks_retired.load(Ordering::Relaxed),
            block_notes_lost: blocks::notes_lost(),
            live_tlas_slots: self.tlas_table.live_slots(),
            peak_tlas_slots: self.tlas_table.peak_slots(),
            slot_rows: self.slot_rows.stats(),
            live_as_bytes,
            compact_src_live_bytes,
            slab_count,
            slab_bytes,
            missing_structures: self.missing.missing,
            masked_unbuilt: self.missing.masked_unbuilt,
            first_missing: self.missing.first,
            presents: crate::d3d12x::backend::presents_completed(),
        }
    }

    /// Logs the first missing structure from finished TLAS builds' stats tails.
    pub fn collect_remap_stats(&mut self) {
        let mut ledger = self.remap.lock();
        let unplaced = ledger.unplaced();
        if unplaced != 0 && !self.unplaced_said {
            self.unplaced_said = true;
            tracing::warn!(rows = unplaced, "host_rt: a TLAS's address table had no room for some structures; instances on them count as missing");
        }
        let (read, tables) = ledger.collect_with_tables(&RunCard);
        drop(ledger);
        for table in tables {
            self.remap_pool.retire(table);
        }
        for tail in read {
            if let Some((m, first)) = self.missing.add(tail, |va| self.gones.of(va), |va| (buffer_over(va), shown(va), hidden_seen(va))) {
                if first {
                    log_missing(&m);
                }
            }
        }
    }

    fn next_sub(&mut self) -> u64 {
        self.sub = self.sub.wrapping_add(1);
        self.retirement.gc(self.sub);
        self.slot_rows.gc(self.sub);
        self.take_block_notes();
        self.sub
    }

    /// Runs on the record thread, so the title's thread only ever writes the queue.
    fn take_block_notes(&mut self) {
        self.apply_block_notes();
        if !self.in_place_mode {
            if !self.block_host_said && self.blocks.has_pending() {
                self.block_host_said = true;
                tracing::info!("host_rt: this host has no identity memory; the title's arena blocks get no buffer");
            }
            return;
        }
        for (va, len) in self.blocks.pending() {
            match blocks::BlockBuf::make(self.ctx, va, len) {
                Ok(buf) => {
                    self.blocks.made(va, blocks::Made::Made(Arc::new(buf)));
                    self.stats.blocks_made.fetch_add(1, Ordering::Relaxed);
                    tracing::info!(va = format_args!("{va:#x}"), mib = len >> 20, "host_rt: an arena block has its buffer");
                }
                Err(why) => {
                    self.blocks.made(va, blocks::Made::Refused);
                    self.stats.blocks_refused.fetch_add(1, Ordering::Relaxed);
                    if self.block_refusals_said.insert(why.kind) {
                        tracing::warn!(kind = why.kind, why = %why.detail, "host_rt: an arena block is refused a buffer; its structures are placed in the identity buffer as before");
                    }
                }
            }
        }
    }

    /// Drains the note queue with no Vulkan call; call it before anything that reads or ends blocks by address so no older note applies after.
    fn apply_block_notes(&mut self) {
        let drain = blocks::take_notes();
        for note in &drain.notes {
            if let blocks::Note::Backing { va, len } = note {
                tracing::info!(va = format_args!("{va:#x}"), mib = len >> 20, "host_rt: the title took an arena block");
            }
        }
        if drain.overflowed && !self.block_overflow_said {
            self.block_overflow_said = true;
            tracing::warn!(lost = blocks::notes_lost(), "host_rt: the arena note queue overflowed; every arena block is dropped, new structures placed as before blocks");
        }
        let applied = self.blocks.apply_all(drain);
        self.end_blocks(applied.ended);
        self.retire_blocks(applied.dropped);
    }

    /// A block's memory is heap that stays mapped, so only the engine's own records end here; the rest of [`release_range`] has nothing to do.
    fn end_blocks(&mut self, ended: Vec<blocks::Block<Arc<blocks::BlockBuf>>>) {
        for block in &ended {
            self.end_structures(block.va, block.len, Freed::Span, &mut Vec::new());
        }
        self.retire_blocks(ended);
    }

    /// A buffer waits out the retire lag, since command lists in flight may name it.
    fn retire_blocks(&mut self, ended: Vec<blocks::Block<Arc<blocks::BlockBuf>>>) {
        for block in ended {
            self.stats.blocks_retired.fetch_add(1, Ordering::Relaxed);
            if let blocks::Made::Made(buf) = block.made {
                self.retirement.retire_block(self.sub, buf);
            }
        }
    }

    /// In live runtime (`in_place_mode`) non-rehydrated structures MUST live in place in the identity-mapped host memory; there is no fallback.
    fn create_as_for_va(
        &self,
        dest_va: u64,
        as_type: u32,
        size: u64,
        is_rehydrate: bool,
    ) -> Result<OwnedAs, String> {
        let alloc_size = size.max(256).next_multiple_of(256);
        let found = if is_rehydrate || !self.in_place_mode {
            blocks::Found::Outside
        } else {
            self.blocks.find(dest_va, alloc_size)
        };
        let stat = match blocks::place(is_rehydrate, self.in_place_mode, found) {
            blocks::Placement::Pool => {
                let made = create_as_in_pool(self.ctx, &self.as_pool, as_type, alloc_size)?;
                self.stats.placed_pool.fetch_add(1, Ordering::Relaxed);
                return Ok(made);
            }
            blocks::Placement::Block { va } => {
                let block = self.blocks.get(va).ok_or_else(|| format!("arena block {va:#x} has no buffer"))?;
                let made = create_as_in_block(self.ctx, block, dest_va - block.va, as_type, alloc_size)?;
                self.stats.placed_block.fetch_add(1, Ordering::Relaxed);
                return Ok(made);
            }
            blocks::Placement::Identity { straddle } => straddle,
        };
        if dest_va == 0 || !dest_va.is_multiple_of(256) {
            return Err(format!(
                "in-place AS dest_va {dest_va:#x} is null or not 256-byte aligned"
            ));
        }
        let (buffer, offset) = crate::um::identity_buffer_at(dest_va, alloc_size).ok_or_else(
            || format!("in-place AS dest_va {dest_va:#x} ({alloc_size}B) outside identity buffers"),
        )?;
        if !offset.is_multiple_of(256) {
            return Err(format!(
                "in-place AS offset {offset:#x} for {dest_va:#x} is not 256-byte aligned"
            ));
        }
        let made = create_as_in_place(self.ctx, buffer, offset, as_type, alloc_size)?;
        self.stats.placed_identity.fetch_add(1, Ordering::Relaxed);
        if stat {
            self.stats.straddle.fetch_add(1, Ordering::Relaxed);
        }
        Ok(made)
    }

    fn alloc_scratch(
        &mut self,
        title_scratch_va: u64,
        size: u64,
        sub: u64,
        pinned: &mut PinnedResources,
    ) -> Result<u64, String> {
        let size = size.max(256);
        if title_scratch_va != 0
            && title_scratch_va.is_multiple_of(self.scratch_align)
            && crate::um::identity_buffer_at(title_scratch_va, size).is_some()
        {
            return Ok(title_scratch_va);
        }
        let (scratch_va, scratch_buf, retired) = self.scratch.alloc(size, self.scratch_align)?;
        pinned.push_buf(scratch_buf);
        if let Some(r) = retired {
            self.retirement.retire_buf(sub, r);
        }
        Ok(scratch_va)
    }

    fn insert_blas(
        &mut self,
        cmd: VkCommandBuffer,
        console_va: u64,
        as_obj: Arc<OwnedAs>,
        vk_flags: VkFlags,
        compacted_slot: Option<CompactedSizeSlot>,
        history: Option<BlasHistory>,
    ) {
        let turn = sync::turn(cmd);
        // Fast path for in-place updates reusing the same live `OwnedAs`: range already registered, BDA unchanged.
        if as_obj.is_in_place()
            && let Some(existing) = self.blases.get_mut(&console_va)
            && Arc::ptr_eq(&existing.as_obj, &as_obj)
        {
            existing.vk_flags = vk_flags;
            existing.compacted_slot = compacted_slot;
            existing.history = history;
            let recorded = self.remap.lock().built(cmd, turn, console_va, as_obj);
            self.gones.built(console_va, recorded);
            return;
        }
        hidden_built(console_va);
        let left = self.blases.get(&console_va).is_some_and(|e| e.left && Arc::ptr_eq(&e.as_obj, &as_obj));
        // A build or rehydration landing over a structure ends it; this keeps standing structures disjoint.
        let landing = Extent::of(console_va, known_bytes(&as_obj));
        let mut overwritten = landing.lands_on(&self.in_place_blases, |&bytes| bytes);
        overwritten.extend(landing.lands_on(&self.redirects, |_| 0));
        if !overwritten.is_empty() {
            let mut remap = self.remap.lock();
            let when = remap.tick();
            for va in overwritten {
                self.in_place_blases.remove(&va);
                if self.blases.remove(&va).is_some_and(|e| e.left) {
                    self.stats.left_built_over.fetch_add(1, Ordering::Relaxed);
                }
                self.redirects.remove(&va);
                remap.unbuilt(cmd, turn, va);
                self.gones.note(va, Gone::Overbuilt, when);
            }
        }
        if as_obj.is_in_place() {
            self.in_place_blases.insert(console_va, as_obj.size);
        } else {
            self.in_place_blases.remove(&console_va);
        }
        let recorded = self.remap.lock().built(cmd, turn, console_va, Arc::clone(&as_obj));
        self.gones.built(console_va, recorded);
        if as_obj.bda != console_va {
            self.redirects.insert(console_va, as_obj.bda);
        } else {
            self.redirects.remove(&console_va);
        }
        // Command lists still referencing the replaced `OwnedAs` hold their own `Arc`, so no retire lag is needed.
        let replaced = self.blases.insert(
            console_va,
            BlasEntry {
                as_obj,
                vk_flags,
                compacted_slot,
                history,
                left,
            },
        );
        if !left && replaced.is_some_and(|e| e.left) {
            self.stats.left_built_over.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Only a resource that owned the memory takes its structures with it; one in a heap or over an address it only named ends nothing.
    pub fn buffer_destroyed(&mut self, start: u64, len: u64, held: Held) -> usize {
        if held.owns() {
            return self.release_range(start, len, Freed::Buffer);
        }
        if len == 0 {
            return 0;
        }
        self.budgets.lock().unwrap_or_else(|e| e.into_inner()).release_range(start, len);
        let mut newly = 0;
        let mut remap = None;
        for (&va, entry) in &mut self.blases {
            if range_contains(start, len, va) && !entry.left {
                newly += 1;
                entry.left = true;
                remap.get_or_insert_with(|| self.remap.lock()).left(va, Arc::clone(&entry.as_obj));
            }
        }
        self.stats.left_ever.fetch_add(newly, Ordering::Relaxed);
        0
    }

    pub fn release_range(&mut self, start: u64, len: u64, by: Freed) -> usize {
        self.release_range_naming(start, len, by, &mut Vec::new())
    }

    pub fn release_range_naming(&mut self, start: u64, len: u64, by: Freed, ended: &mut Vec<u64>) -> usize {
        if len == 0 {
            return 0;
        }
        // Drain first: an older note applied after this release would bring back a block it ended.
        self.apply_block_notes();
        // A block this release covers whole retires, whoever let go; its structures end below with the range.
        let ended_blocks = self.blocks.release(start, len);
        self.retire_blocks(ended_blocks);
        self.end_structures(start, len, by, ended)
    }

    fn end_structures(&mut self, start: u64, len: u64, by: Freed, ended: &mut Vec<u64>) -> usize {
        if len == 0 {
            return 0;
        }
        let before = self.blases.len();
        let when = self.remap.lock().freed(start, len);
        let (gones, left_freed) = (&mut self.gones, &self.stats.left_freed);
        let in_place = &mut self.in_place_blases;
        self.blases.retain(|&va, e| {
            let stays = !range_contains(start, len, va);
            if !stays {
                in_place.remove(&va);
                gones.note(va, Gone::Freed(by), when);
                left_freed.fetch_add(u64::from(e.left), Ordering::Relaxed);
                ended.push(va);
            }
            stays
        });
        self.redirects.retain(|&va, _| !range_contains(start, len, va));
        self.budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release_range(start, len);
        let removed_blas = before - self.blases.len();
        let removed_tlas = self.tlas_table.remove_in_range(start, len);
        self.slot_rows.release_range(start, len);
        removed_blas + removed_tlas
    }

    fn maybe_log_stats(&mut self) {
        let now = Instant::now();
        if self
            .last_log
            .is_some_and(|t| now.duration_since(t) < STATS_LOG_INTERVAL)
        {
            return;
        }
        self.last_log = Some(now);
        self.collect_remap_stats();
        log_stats(&self.stats());
        // Taken under its lock, said after: a line is not written while it is held.
        let said = hidden().said();
        said.iter().for_each(log_hidden);
    }

    pub fn prebuild_info(
        &self,
        inputs: &XboxBuildInputs,
        geometries: &[OwnedGeometry],
    ) -> Result<XboxPrebuildInfo, String> {
        let get_sizes = self
            .ctx
            .dev
            .get_acceleration_structure_build_sizes_khr
            .ok_or("missing vkGetAccelerationStructureBuildSizesKHR")?;

        let is_tlas = inputs.kind == D3D12_AS_TYPE_TOP_LEVEL;
        let (vk_flags, _) = vk_build_flags(inputs.flags, !is_tlas, self.position_fetch);
        let mut sizes = VkAccelerationStructureBuildSizesInfoKHR {
            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR,
            pNext: std::ptr::null_mut(),
            accelerationStructureSize: 0,
            updateScratchSize: 0,
            buildScratchSize: 0,
        };

        let (num_descs, prim_total) = if is_tlas {
            let geom = VkAccelerationStructureGeometryKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
                pNext: std::ptr::null(),
                geometryType: VK_GEOMETRY_TYPE_INSTANCES_KHR,
                geometry: VkAccelerationStructureGeometryDataKHR {
                    instances: VkAccelerationStructureGeometryInstancesDataKHR {
                        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_INSTANCES_DATA_KHR,
                        pNext: std::ptr::null(),
                        arrayOfPointers: VK_FALSE,
                        data: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                    },
                },
                flags: 0,
            };
            let bgi = VkAccelerationStructureBuildGeometryInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
                pNext: std::ptr::null(),
                r#type: VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
                flags: vk_flags,
                mode: VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR,
                srcAccelerationStructure: VK_NULL_HANDLE,
                dstAccelerationStructure: VK_NULL_HANDLE,
                geometryCount: 1,
                pGeometries: &geom,
                ppGeometries: std::ptr::null(),
                scratchData: VkDeviceOrHostAddressKHR { deviceAddress: 0 },
            };
            let prim = inputs.num_descs;
            unsafe {
                get_sizes(
                    self.ctx.device,
                    VK_ACCELERATION_STRUCTURE_BUILD_TYPE_DEVICE_KHR,
                    &bgi,
                    &prim,
                    &mut sizes,
                );
            }
            (prim, u64::from(prim))
        } else {
            let mut vk_geoms = Vec::with_capacity(geometries.len());
            let mut prim_counts = Vec::with_capacity(geometries.len());
            for g in geometries {
                match *g {
                    OwnedGeometry::Triangles {
                        flags,
                        index_format,
                        vertex_format,
                        index_count,
                        vertex_count,
                        vertex_stride,
                        ..
                    } => {
                        let Some((vk_vfmt, _)) = vk_vertex_format(vertex_format) else {
                            continue;
                        };
                        let (eff_stride, _) =
                            OwnedGeometry::effective_vertex_stride(index_format, vertex_stride);
                        let stride = if vertex_format == ROCKSTAR_QUANT24_VFMT {
                            12
                        } else {
                            eff_stride.max(vk_vertex_min_stride(vk_vfmt))
                        };
                        let prims =
                            triangle_primitive_count(index_format, index_count, vertex_count);
                        vk_geoms.push(VkAccelerationStructureGeometryKHR {
                            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
                            pNext: std::ptr::null(),
                            geometryType: VK_GEOMETRY_TYPE_TRIANGLES_KHR,
                            geometry: VkAccelerationStructureGeometryDataKHR {
                                triangles: VkAccelerationStructureGeometryTrianglesDataKHR {
                                    sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR,
                                    pNext: std::ptr::null(),
                                    vertexFormat: vk_vfmt,
                                    vertexData: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                                    vertexStride: stride,
                                    maxVertex: vertex_count.saturating_sub(1),
                                    indexType: vk_index_type(index_format),
                                    indexData: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                                    transformData: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                                },
                            },
                            flags: vk_geometry_flags(flags),
                        });
                        prim_counts.push(prims);
                    }
                    OwnedGeometry::Aabbs {
                        flags,
                        count,
                        stride,
                        ..
                    } => {
                        vk_geoms.push(VkAccelerationStructureGeometryKHR {
                            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
                            pNext: std::ptr::null(),
                            geometryType: VK_GEOMETRY_TYPE_AABBS_KHR,
                            geometry: VkAccelerationStructureGeometryDataKHR {
                                aabbs: VkAccelerationStructureGeometryAabbsDataKHR {
                                    sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_AABBS_DATA_KHR,
                                    pNext: std::ptr::null(),
                                    data: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                                    stride: stride.max(24),
                                },
                            },
                            flags: vk_geometry_flags(flags),
                        });
                        prim_counts.push(count.min(u64::from(u32::MAX)) as u32);
                    }
                }
            }
            if !vk_geoms.is_empty() {
                let bgi = VkAccelerationStructureBuildGeometryInfoKHR {
                    sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
                    pNext: std::ptr::null(),
                    r#type: VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
                    flags: vk_flags,
                    mode: VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR,
                    srcAccelerationStructure: VK_NULL_HANDLE,
                    dstAccelerationStructure: VK_NULL_HANDLE,
                    geometryCount: vk_geoms.len() as u32,
                    pGeometries: vk_geoms.as_ptr(),
                    ppGeometries: std::ptr::null(),
                    scratchData: VkDeviceOrHostAddressKHR { deviceAddress: 0 },
                };
                unsafe {
                    get_sizes(
                        self.ctx.device,
                        VK_ACCELERATION_STRUCTURE_BUILD_TYPE_DEVICE_KHR,
                        &bgi,
                        prim_counts.as_ptr(),
                        &mut sizes,
                    );
                }
            }
            let prim_total = prim_counts.iter().map(|&c| u64::from(c)).sum();
            (vk_geoms.len() as u32, prim_total)
        };

        self.stats.prebuild_calls.fetch_add(1, Ordering::Relaxed);
        let aligned = align_prebuild_sizes(
            sizes.accelerationStructureSize,
            sizes.buildScratchSize,
            sizes.updateScratchSize,
            self.scratch_align,
        );
        self.budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_prebuild(
                PrebuildKey {
                    is_tlas,
                    num_descs,
                    prim_total,
                    vk_flags,
                },
                aligned,
            );
        Ok(aligned)
    }

    pub fn record_build(
        &mut self,
        cmd: VkCommandBuffer,
        build: &OwnedBuild,
    ) -> Result<(Option<Arc<OwnedAs>>, PinnedResources), String> {
        let mut pinned = PinnedResources::default();
        if build.dest_va == 0 {
            return Ok((None, pinned));
        }
        let sub = self.next_sub();
        let res = if build.is_tlas {
            self.record_tlas(cmd, build, sub, &mut pinned).map(Some)
        } else {
            let mut prepared = Vec::with_capacity(1);
            let mut need_prep = false;
            if let Some(p) = self.prepare_blas(cmd, build, sub, &mut pinned, &mut need_prep)? {
                let dst = Arc::clone(&p.dst_as);
                prepared.push(p);
                self.flush_blas_batch(cmd, &mut prepared, &mut need_prep, sub, &mut pinned)?;
                Ok(Some(dst))
            } else {
                Ok(None)
            }
        };
        if res.is_err() {
            self.stats.failures.fetch_add(1, Ordering::Relaxed);
            if !build.is_tlas {
                let when = self.remap.lock().tick();
                self.gones.note(build.dest_va, Gone::Failed, when);
            }
        }
        self.maybe_log_stats();
        res.map(|obj| (obj, pinned))
    }

    pub fn record_build_batch(
        &mut self,
        cmd: VkCommandBuffer,
        builds: &[OwnedBuild],
    ) -> Result<(usize, PinnedResources), String> {
        let mut pinned = PinnedResources::default();
        let recorded = self.record_build_batch_into(cmd, builds, &mut pinned)?;
        Ok((recorded, pinned))
    }

    pub fn record_build_batch_into(
        &mut self,
        cmd: VkCommandBuffer,
        builds: &[OwnedBuild],
        pinned: &mut PinnedResources,
    ) -> Result<usize, String> {
        if builds.is_empty() {
            return Ok(0);
        }
        let sub = self.next_sub();
        let mut recorded = 0usize;
        let runs = partition_blas_batches(builds);

        for run in runs {
            if run.len() == 1 && builds[run.start].is_tlas {
                let build = &builds[run.start];
                if build.dest_va == 0 {
                    continue;
                }
                let res = self.record_tlas(cmd, build, sub, pinned);
                match res {
                    Ok(_) => recorded += 1,
                    Err(_) => {
                        self.stats.failures.fetch_add(1, Ordering::Relaxed);
                        self.tlas_table.remove_in_range(build.dest_va, 1);
                    }
                }
                continue;
            }

            let mut prepared: Vec<PreparedBlas<'_>> = Vec::with_capacity(run.len());
            let mut batch_scratch = 0u64;
            let mut need_prep = false;

            for build in &builds[run] {
                if build.dest_va == 0 {
                    continue;
                }
                let prep = self.prepare_blas(cmd, build, sub, pinned, &mut need_prep);
                match prep {
                    Ok(Some(p)) => {
                        let s = p.scratch_size;
                        prepared.push(p);
                        batch_scratch = batch_scratch.saturating_add(s);
                        if batch_scratch >= SCRATCH_BATCH_BUDGET {
                            recorded += prepared.len();
                            let flush_res = self.flush_blas_batch(
                                cmd,
                                &mut prepared,
                                &mut need_prep,
                                sub,
                                pinned,
                            );
                            flush_res?;
                            batch_scratch = 0;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        self.stats.failures.fetch_add(1, Ordering::Relaxed);
                        // Remove any stale BLAS at dest_va so a TLAS cannot reference an unbuilt target.
                        if self.blases.remove(&build.dest_va).is_some_and(|e| e.left) {
                            self.stats.left_built_over.fetch_add(1, Ordering::Relaxed);
                        }
                        self.in_place_blases.remove(&build.dest_va);
                        self.redirects.remove(&build.dest_va);
                        let when = self.remap.lock().tick();
                        self.gones.note(build.dest_va, Gone::Failed, when);
                        let turn = sync::turn(cmd);
                        self.remap.lock().unbuilt(cmd, turn, build.dest_va);
                    }
                }
            }

            if !prepared.is_empty() {
                recorded += prepared.len();
                let flush_res = self.flush_blas_batch(cmd, &mut prepared, &mut need_prep, sub, pinned);
                flush_res?;
            }
        }

        self.maybe_log_stats();
        Ok(recorded)
    }

    fn note_compact_source(&mut self, src: &Arc<OwnedAs>) {
        self.compact_sources.retain(|_, w| w.strong_count() > 0);
        self.compact_sources
            .insert(Arc::as_ptr(src) as usize, Arc::downgrade(src));
    }

    pub fn record_copy(
        &mut self,
        cmd: VkCommandBuffer,
        dest_va: u64,
        src_va: u64,
        mode: u32,
    ) -> Result<(Arc<OwnedAs>, PinnedResources), String> {
        let res = self.record_copy_inner(cmd, dest_va, src_va, mode);
        res
    }

    fn record_copy_inner(
        &mut self,
        cmd: VkCommandBuffer,
        dest_va: u64,
        src_va: u64,
        mode: u32,
    ) -> Result<(Arc<OwnedAs>, PinnedResources), String> {
        let cmd_copy = self
            .ctx
            .dev
            .cmd_copy_acceleration_structure_khr
            .ok_or("missing vkCmdCopyAccelerationStructureKHR")?;
        let vk_mode = match mode {
            D3D12_COPY_MODE_CLONE => VK_COPY_ACCELERATION_STRUCTURE_MODE_CLONE_KHR,
            D3D12_COPY_MODE_COMPACT => VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR,
            _ => return Err(format!("unsupported copy mode {mode}")),
        };
        let sub = self.next_sub();
        let mut pinned = PinnedResources::default();

        if let Some((src_as, src_flags, src_compacted, src_history)) = self
            .blases
            .get(&src_va)
            .map(|e| {
                (
                    Arc::clone(&e.as_obj),
                    e.vk_flags,
                    e.compacted_slot.clone(),
                    e.history.clone(),
                )
            })
        {
            let can_compact = vk_mode == VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR
                && (src_flags & VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR) != 0;
            let eff_mode = if can_compact {
                VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR
            } else {
                VK_COPY_ACCELERATION_STRUCTURE_MODE_CLONE_KHR
            };
            let (dst_size, outcome) = match compacted_dest_size(
                can_compact,
                src_as.size,
                src_compacted.as_ref().map(CompactedSizeSlot::read_size),
            ) {
                Ok(v) => v,
                Err(why) => {
                    self.stats
                        .compact_blas
                        .record(CompactOutcome::SizeUnknown, src_as.size, 0);
                    self.stats.failures.fetch_add(1, Ordering::Relaxed);
                    let msg = format!(
                        "COMPACT copy of BLAS {src_va:#x} -> {dest_va:#x} refused: {why} (slot_present={})",
                        src_compacted.is_some()
                    );
                    tracing::error!("host_rt: {msg}");
                    return Err(msg);
                }
            };
            let dst_as = Arc::new(self.create_as_for_va(
                dest_va,
                VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
                dst_size,
                false,
            )?);
            let info = VkCopyAccelerationStructureInfoKHR {
                sType: VK_STRUCTURE_TYPE_COPY_ACCELERATION_STRUCTURE_INFO_KHR,
                pNext: std::ptr::null(),
                src: src_as.handle,
                dst: dst_as.handle,
                mode: eff_mode,
            };
            steps::reach_copy(placed(&src_as), placed(&dst_as));
            unsafe { cmd_copy(cmd, &info) };
            // Orders only subsequent AS build/copy/query work; the title's own barriers order compute shader readers.
            barrier2(
                self.ctx,
                cmd,
                VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
                VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
                VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
                VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
                    | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
            );
            // Preserve the source's build flags across copies so a later UPDATE matches the original build (VUID-03667).
            let dst_flags = src_flags;
            self.stats.copies.fetch_add(1, Ordering::Relaxed);
            if vk_mode == VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR {
                self.stats
                    .compact_blas
                    .record(outcome, src_as.size, dst_as.size);
                self.note_compact_source(&src_as);
            }
            let dst_history = src_history.map(|mut h| {
                h.current_vk_flags = dst_flags;
                if can_compact {
                    h.compacted_since_build = true;
                } else {
                    h.copied_since_build = true;
                }
                h
            });
            let dst_compacted = if can_compact { None } else { src_compacted };
            self.insert_blas(
                cmd,
                dest_va,
                Arc::clone(&dst_as),
                dst_flags,
                dst_compacted,
                dst_history,
            );
            pinned.push_as(src_as);
            pinned.push_as(Arc::clone(&dst_as));
            return Ok((dst_as, pinned));
        }

        if let Some((_, slot)) = self.tlas_table.find(src_va)
            && let Some(src_as) = slot.as_obj.as_ref().map(Arc::clone)
        {
            let src_flags = slot.vk_flags;
            let src_compacted = slot.compacted_slot.clone();
            let can_compact = vk_mode == VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR
                && (src_flags & VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR) != 0;
            let eff_mode = if can_compact {
                VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR
            } else {
                VK_COPY_ACCELERATION_STRUCTURE_MODE_CLONE_KHR
            };
            let (dst_size, outcome) = match compacted_dest_size(
                can_compact,
                src_as.size,
                src_compacted.as_ref().map(CompactedSizeSlot::read_size),
            ) {
                Ok(v) => v,
                Err(why) => {
                    self.stats
                        .compact_tlas
                        .record(CompactOutcome::SizeUnknown, src_as.size, 0);
                    self.stats.failures.fetch_add(1, Ordering::Relaxed);
                    let msg = format!(
                        "COMPACT copy of TLAS {src_va:#x} -> {dest_va:#x} refused: {why} (slot_present={})",
                        src_compacted.is_some()
                    );
                    tracing::error!("host_rt: {msg}");
                    return Err(msg);
                }
            };
            let dst_as = Arc::new(self.create_as_for_va(
                dest_va,
                VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
                dst_size,
                false,
            )?);
            let info = VkCopyAccelerationStructureInfoKHR {
                sType: VK_STRUCTURE_TYPE_COPY_ACCELERATION_STRUCTURE_INFO_KHR,
                pNext: std::ptr::null(),
                src: src_as.handle,
                dst: dst_as.handle,
                mode: eff_mode,
            };
            steps::reach_copy(placed(&src_as), placed(&dst_as));
            unsafe { cmd_copy(cmd, &info) };
            let dst_flags = src_flags;
            let dst_compacted = if can_compact { None } else { src_compacted };
            barrier2(
                self.ctx,
                cmd,
                VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
                VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
            );
            self.tlas_table.publish(
                self.ctx,
                cmd,
                dest_va,
                Arc::clone(&dst_as),
                dst_flags,
                dst_compacted,
                sub,
                &mut pinned,
                &mut self.retirement,
            )?;
            self.slot_rows.publish(self.ctx, cmd, dest_va, &dst_as, sub, &mut pinned);
            // `publish` emits only the table barrier; reader ordering for the copied TLAS stays on the title's barriers.
            self.stats.copies.fetch_add(1, Ordering::Relaxed);
            if vk_mode == VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR {
                self.stats
                    .compact_tlas
                    .record(outcome, src_as.size, dst_as.size);
                self.note_compact_source(&src_as);
            }
            pinned.push_as(src_as);
            pinned.push_as(Arc::clone(&dst_as));
            return Ok((dst_as, pinned));
        }

        self.stats.failures.fetch_add(1, Ordering::Relaxed);
        Err(format!(
            "source AS {src_va:#x} not found in BLAS pool or TLAS table"
        ))
    }

    fn prepare_blas<'a>(
        &mut self,
        cmd: VkCommandBuffer,
        build: &'a OwnedBuild,
        sub: u64,
        pinned: &mut PinnedResources,
        need_prep_barrier: &mut bool,
    ) -> Result<Option<PreparedBlas<'a>>, String> {
        let get_sizes = self
            .ctx
            .dev
            .get_acceleration_structure_build_sizes_khr
            .ok_or("missing vkGetAccelerationStructureBuildSizesKHR")?;

        let mut vk_geoms = Vec::with_capacity(build.geometries.len());
        let mut build_ranges = Vec::with_capacity(build.geometries.len());
        let mut prim_counts = Vec::with_capacity(build.geometries.len());

        for g in &build.geometries {
            match *g {
                OwnedGeometry::Triangles {
                    flags,
                    transform3x4,
                    index_format,
                    vertex_format,
                    index_count,
                    vertex_count,
                    index_buffer,
                    vertex_buffer,
                    vertex_stride,
                } => {
                    if vertex_count == 0 || vertex_buffer == 0 {
                        continue;
                    }
                    let Some((vk_vfmt, _)) = vk_vertex_format(vertex_format) else {
                        continue;
                    };
                    let (eff_stride, flip_winding) =
                        OwnedGeometry::effective_vertex_stride(index_format, vertex_stride);

                    let (vb_va, vb_stride) = if vertex_format == ROCKSTAR_QUANT24_VFMT {
                        let out_bytes = u64::from(vertex_count).saturating_mul(12);
                        let (dst_va, buf, retired) = self.staging.alloc(out_bytes, 16)?;
                        pinned.push_buf(buf);
                        if let Some(r) = retired {
                            self.retirement.retire_buf(sub, r);
                        }
                        let args = DecodeQuant24Args {
                            src_vb: vertex_buffer,
                            dst_vb: dst_va,
                            vertex_count,
                            src_stride: (eff_stride.max(8)) as u32,
                        };
                        self.pipelines.dispatch(
                            cmd,
                            PrepKernel::DecodeQuant24,
                            &args,
                            vertex_count.div_ceil(64),
                        )?;
                        self.stats
                            .quant24_dispatches
                            .fetch_add(1, Ordering::Relaxed);
                        *need_prep_barrier = true;
                        (dst_va, 12u64)
                    } else {
                        (vertex_buffer, eff_stride.max(vk_vertex_min_stride(vk_vfmt)))
                    };

                    let prim_count =
                        triangle_primitive_count(index_format, index_count, vertex_count);
                    if prim_count == 0 {
                        continue;
                    }
                    let (vk_itype, ib_va) = if index_format == ROCKSTAR_MESHLET_IFMT {
                        if index_buffer == 0 {
                            continue;
                        }
                        let out_bytes = u64::from(prim_count).saturating_mul(12);
                        let (dst_va, buf, retired) = self.staging.alloc(out_bytes, 16)?;
                        pinned.push_buf(buf);
                        if let Some(r) = retired {
                            self.retirement.retire_buf(sub, r);
                        }
                        let args = DecodeMeshletIbArgs {
                            src_ib: index_buffer,
                            dst_ib: dst_va,
                            tri_count: prim_count,
                            vertex_count,
                            flip_winding: u32::from(flip_winding),
                            _pad: 0,
                        };
                        self.pipelines.dispatch(
                            cmd,
                            PrepKernel::DecodeMeshletIb,
                            &args,
                            prim_count.div_ceil(64),
                        )?;
                        self.stats
                            .meshlet_dispatches
                            .fetch_add(1, Ordering::Relaxed);
                        *need_prep_barrier = true;
                        (VK_INDEX_TYPE_UINT32, dst_va)
                    } else {
                        let itype = vk_index_type(index_format);
                        let ib = if itype == VK_INDEX_TYPE_NONE_KHR {
                            0
                        } else {
                            index_buffer
                        };
                        (itype, ib)
                    };

                    // VUID-vkCmdBuildAccelerationStructuresKHR-pInfos-03810: transformData.deviceAddress must be a multiple of 16.
                    let xfm_va = if transform3x4 != 0 && (transform3x4 & 15) != 0 {
                        let (dst_va, buf, retired) = self.staging.alloc(48, 16)?;
                        pinned.push_buf(buf);
                        if let Some(r) = retired {
                            self.retirement.retire_buf(sub, r);
                        }
                        let args = CopyDwordsArgs {
                            src_va: transform3x4,
                            dst_va,
                            count: 12,
                            _pad: 0,
                        };
                        self.pipelines
                            .dispatch(cmd, PrepKernel::CopyDwords, &args, 1)?;
                        self.stats.transform_copies.fetch_add(1, Ordering::Relaxed);
                        *need_prep_barrier = true;
                        dst_va
                    } else {
                        transform3x4
                    };

                    vk_geoms.push(VkAccelerationStructureGeometryKHR {
                        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
                        pNext: std::ptr::null(),
                        geometryType: VK_GEOMETRY_TYPE_TRIANGLES_KHR,
                        geometry: VkAccelerationStructureGeometryDataKHR {
                            triangles: VkAccelerationStructureGeometryTrianglesDataKHR {
                                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_TRIANGLES_DATA_KHR,
                                pNext: std::ptr::null(),
                                vertexFormat: vk_vfmt,
                                vertexData: VkDeviceOrHostAddressConstKHR { deviceAddress: vb_va },
                                vertexStride: vb_stride,
                                maxVertex: vertex_count - 1,
                                indexType: vk_itype,
                                indexData: VkDeviceOrHostAddressConstKHR { deviceAddress: ib_va },
                                transformData: VkDeviceOrHostAddressConstKHR { deviceAddress: xfm_va },
                            },
                        },
                        flags: vk_geometry_flags(flags),
                    });
                    build_ranges.push(VkAccelerationStructureBuildRangeInfoKHR {
                        primitiveCount: prim_count,
                        primitiveOffset: 0,
                        firstVertex: 0,
                        transformOffset: 0,
                    });
                    prim_counts.push(prim_count);
                }
                OwnedGeometry::Aabbs {
                    flags,
                    count,
                    start_address,
                    stride,
                } => {
                    if count == 0 || start_address == 0 {
                        continue;
                    }
                    let prim = count.min(u64::from(u32::MAX)) as u32;
                    vk_geoms.push(VkAccelerationStructureGeometryKHR {
                        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
                        pNext: std::ptr::null(),
                        geometryType: VK_GEOMETRY_TYPE_AABBS_KHR,
                        geometry: VkAccelerationStructureGeometryDataKHR {
                            aabbs: VkAccelerationStructureGeometryAabbsDataKHR {
                                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_AABBS_DATA_KHR,
                                pNext: std::ptr::null(),
                                data: VkDeviceOrHostAddressConstKHR { deviceAddress: start_address },
                                stride: stride.max(24),
                            },
                        },
                        flags: vk_geometry_flags(flags),
                    });
                    build_ranges.push(VkAccelerationStructureBuildRangeInfoKHR {
                        primitiveCount: prim,
                        primitiveOffset: 0,
                        firstVertex: 0,
                        transformOffset: 0,
                    });
                    prim_counts.push(prim);
                }
            }
        }

        if vk_geoms.is_empty() {
            let when = self.remap.lock().tick();
            self.gones.note(build.dest_va, Gone::Nothing { asked: build.geometries.len() as u32 }, when);
            return Ok(None);
        }

        let wants_update_hint = (build.flags & D3D12_BUILD_FLAG_PERFORM_UPDATE) != 0;
        let src_key = if build.source_va != 0 {
            build.source_va
        } else {
            build.dest_va
        };
        let src_entry = self.blases.get(&src_key);
        let can_update = match check_update_source(
            false,
            wants_update_hint,
            src_key,
            src_entry.map(|e| e.vk_flags),
        ) {
            Ok(can) => can,
            Err(why) => {
                self.stats
                    .unknown_update_sources
                    .fetch_add(1, Ordering::Relaxed);
                return Err(why);
            }
        };
        let src_as_opt = can_update.then(|| Arc::clone(&src_entry.unwrap().as_obj));
        let src_history = if can_update {
            src_entry.and_then(|e| e.history.clone())
        } else {
            None
        };
        let src_compacted_slot = if can_update {
            src_entry.and_then(|e| e.compacted_slot.clone())
        } else {
            None
        };
        let title_vk_flags = vk_build_flags(build.flags, true, self.position_fetch).0;
        if can_update {
            let src_vk_flags = src_entry.unwrap().vk_flags;
            if check_update_flags(false, src_key, title_vk_flags, src_vk_flags).is_err() {
                self.stats
                    .update_flag_mismatches
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        let vk_flags = title_vk_flags;
        let mode = if can_update {
            VK_BUILD_ACCELERATION_STRUCTURE_MODE_UPDATE_KHR
        } else {
            VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR
        };

        let bgi = VkAccelerationStructureBuildGeometryInfoKHR {
            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
            pNext: std::ptr::null(),
            r#type: VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
            flags: vk_flags,
            mode,
            srcAccelerationStructure: src_as_opt.as_ref().map_or(VK_NULL_HANDLE, |s| s.handle),
            dstAccelerationStructure: VK_NULL_HANDLE,
            geometryCount: vk_geoms.len() as u32,
            pGeometries: vk_geoms.as_ptr(),
            ppGeometries: std::ptr::null(),
            scratchData: VkDeviceOrHostAddressKHR { deviceAddress: 0 },
        };
        let mut sizes = VkAccelerationStructureBuildSizesInfoKHR {
            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR,
            pNext: std::ptr::null_mut(),
            accelerationStructureSize: 0,
            updateScratchSize: 0,
            buildScratchSize: 0,
        };
        unsafe {
            get_sizes(
                self.ctx.device,
                VK_ACCELERATION_STRUCTURE_BUILD_TYPE_DEVICE_KHR,
                &bgi,
                prim_counts.as_ptr(),
                &mut sizes,
            );
        }

        let needed_as = sizes.accelerationStructureSize.max(256).next_multiple_of(256);
        // BuildSizes ignores `srcAccelerationStructure` and returns the uncompacted size; a compacted update stays within its `src.size`.
        let dst_needed = match (&src_as_opt, &src_history) {
            (Some(src), Some(h)) if h.compacted_since_build && needed_as <= h.initial_size => {
                src.size
            }
            _ => needed_as,
        };
        let scratch_size = if can_update {
            sizes.updateScratchSize.max(256)
        } else {
            sizes.buildScratchSize.max(256)
        };
        if !build.is_rehydrate {
            let prim_total: u64 = prim_counts.iter().map(|&c| u64::from(c)).sum();
            let check = self
                .budgets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .check_build(
                    PrebuildKey {
                        is_tlas: false,
                        num_descs: vk_geoms.len() as u32,
                        prim_total,
                        vk_flags,
                    },
                    can_update,
                    build.dest_va,
                    needed_as,
                    dst_needed,
                    build.scratch_va,
                    scratch_size,
                    self.in_place_mode,
                );
            if let Err(why) = check {
                self.stats.oversized_builds.fetch_add(1, Ordering::Relaxed);
                return Err(why);
            }
        }

        let dst_as = if can_update {
            let src = src_as_opt.as_ref().unwrap();
            let reuse_in_place = match validate_update_placement(
                false,
                build.dest_va,
                src_key,
                src.size,
                dst_needed,
            ) {
                Ok(reuse) => reuse,
                Err(why) => {
                    return Err(why);
                }
            };
            if reuse_in_place {
                Arc::clone(src)
            } else {
                Arc::new(self.create_as_for_va(
                    build.dest_va,
                    VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
                    dst_needed,
                    build.is_rehydrate,
                )?)
            }
        } else {
            Arc::new(self.create_as_for_va(
                build.dest_va,
                VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
                sizes.accelerationStructureSize,
                build.is_rehydrate,
            )?)
        };

        let scratch_va = self.alloc_scratch(build.scratch_va, scratch_size, sub, pinned)?;

        Ok(Some(PreparedBlas {
            build,
            vk_geoms,
            build_ranges,
            vk_flags,
            mode,
            can_update,
            src_as_opt,
            src_history,
            src_compacted_slot,
            dst_as,
            scratch_va,
            scratch_size,
        }))
    }

    fn flush_blas_batch(
        &mut self,
        cmd: VkCommandBuffer,
        prepared: &mut Vec<PreparedBlas<'_>>,
        need_prep_barrier: &mut bool,
        sub: u64,
        pinned: &mut PinnedResources,
    ) -> Result<(), String> {
        if prepared.is_empty() {
            return Ok(());
        }
        let cmd_build = self
            .ctx
            .dev
            .cmd_build_acceleration_structures_khr
            .ok_or("missing vkCmdBuildAccelerationStructuresKHR")?;

        if *need_prep_barrier {
            barrier2(
                self.ctx,
                cmd,
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_SHADER_WRITE_BIT | VK_ACCESS_2_TRANSFER_WRITE_BIT,
                VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
                VK_ACCESS_2_SHADER_READ_BIT | VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR,
            );
            *need_prep_barrier = false;
        }

        let infos: Vec<VkAccelerationStructureBuildGeometryInfoKHR> = prepared
            .iter()
            .map(|p| VkAccelerationStructureBuildGeometryInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
                pNext: std::ptr::null(),
                r#type: VK_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL_KHR,
                flags: p.vk_flags,
                mode: p.mode,
                srcAccelerationStructure: p
                    .src_as_opt
                    .as_ref()
                    .map_or(VK_NULL_HANDLE, |s| s.handle),
                dstAccelerationStructure: p.dst_as.handle,
                geometryCount: p.vk_geoms.len() as u32,
                pGeometries: p.vk_geoms.as_ptr(),
                ppGeometries: std::ptr::null(),
                scratchData: VkDeviceOrHostAddressKHR {
                    deviceAddress: p.scratch_va,
                },
            })
            .collect();
        let range_ptrs: Vec<*const VkAccelerationStructureBuildRangeInfoKHR> =
            prepared.iter().map(|p| p.build_ranges.as_ptr()).collect();

        for p in prepared.iter() {
            pinned.push_as(Arc::clone(&p.dst_as));
            if let Some(src) = &p.src_as_opt {
                pinned.push_as(Arc::clone(src));
            }
            steps::reach(p.build, placed(&p.dst_as), p.src_as_opt.as_deref().map(placed), (p.scratch_va, p.scratch_size));
        }

        // Refuse overlapping in-place structures before submit: within a batch, and an UPDATE over another live one.
        {
            let batch_in_place: Vec<(usize, u64, u64, bool)> = prepared
                .iter()
                .enumerate()
                .filter(|(_, p)| p.dst_as.is_in_place())
                .map(|(k, p)| (k, p.dst_as.bda, p.dst_as.size, p.can_update))
                .collect();
            let overlap_res = if !batch_in_place.is_empty() {
                let live_tlases = self.live_in_place_tlases();
                check_in_place_overlaps_indexed(&self.in_place_blases, &live_tlases, &batch_in_place)
            } else {
                Ok(())
            };
            if let Err(why) = overlap_res {
                tracing::error!("host_rt: BLAS batch refused before submit: {why}");
                prepared.clear();
                return Err(why);
            }
        }
        unsafe { cmd_build(cmd, infos.len() as u32, infos.as_ptr(), range_ptrs.as_ptr()) };
        self.stats.vk_blas_calls.fetch_add(1, Ordering::Relaxed);

        // Orders only post-build queries and same-batch TLAS builds; the title's own barriers order compute readers.
        barrier2(
            self.ctx,
            cmd,
            VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
            VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
            VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
            VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
                | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
        );

        let any_postbuild = prepared.iter().any(|p| !p.build.postbuild.is_empty());
        let mut compacted_slots = if any_postbuild {
            let items: Vec<PostbuildItem<'_>> = prepared
                .iter()
                .map(|p| PostbuildItem {
                    dst_as: &p.dst_as,
                    vk_flags: p.vk_flags,
                    postbuild: &p.build.postbuild,
                })
                .collect();
            let slots = self.record_postbuild_batch(cmd, &items, sub, pinned);
            slots
        } else {
            vec![None; prepared.len()]
        };
        if any_postbuild {
            barrier2(
                self.ctx,
                cmd,
                VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_TRANSFER_WRITE_BIT,
                VK_PIPELINE_STAGE_2_HOST_BIT
                    | VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
                    | VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                VK_ACCESS_2_HOST_READ_BIT
                    | VK_ACCESS_2_SHADER_READ_BIT
                    | VK_ACCESS_2_TRANSFER_READ_BIT,
            );
        }

        for (idx, p) in prepared.drain(..).enumerate() {
            if p.can_update {
                self.stats.blas_updates.fetch_add(1, Ordering::Relaxed);
            } else if p.build.is_rehydrate {
                self.stats.blas_rehydrates.fetch_add(1, Ordering::Relaxed);
            } else {
                self.stats.blas_builds.fetch_add(1, Ordering::Relaxed);
            }
            let history = if p.can_update {
                p.src_history.map(|mut h| {
                    h.current_vk_flags = p.vk_flags;
                    h.update_count = h.update_count.saturating_add(1);
                    h
                })
            } else {
                let initial_geoms: Vec<BlasGeomMeta> = p
                    .vk_geoms
                    .iter()
                    .zip(&p.build_ranges)
                    .map(|(g, r)| geom_meta_from_vk(g, r))
                    .collect();
                Some(BlasHistory {
                    initial_vk_flags: p.vk_flags,
                    current_vk_flags: p.vk_flags,
                    initial_geoms,
                    initial_size: p.dst_as.size,
                    initial_va: p.build.dest_va,
                    copied_since_build: false,
                    compacted_since_build: false,
                    update_count: 0,
                })
            };
            let compacted_slot = compacted_slots[idx]
                .take()
                .or_else(|| p.src_compacted_slot.clone());
            self.insert_blas(
                cmd,
                p.build.dest_va,
                p.dst_as,
                p.vk_flags,
                compacted_slot,
                history,
            );
        }
        Ok(())
    }

    fn live_in_place_tlases(&self) -> Vec<(u64, u64)> {
        let mut ranges = Vec::new();
        for slot in self.tlas_table.slots() {
            if let Some(obj) = &slot.as_obj
                && obj.is_in_place()
            {
                ranges.push((slot.console_va, obj.size));
            }
        }
        ranges
    }

    fn record_postbuild_batch(
        &mut self,
        cmd: VkCommandBuffer,
        items: &[PostbuildItem<'_>],
        sub: u64,
        pinned: &mut PinnedResources,
    ) -> Vec<Option<CompactedSizeSlot>> {
        let cmd_write = self.ctx.dev.cmd_write_acceleration_structures_properties_khr;
        let mut compacted_slots: Vec<Option<CompactedSizeSlot>> = vec![None; items.len()];

        struct CompactedReq {
            item_idx: usize,
            handle: VkAccelerationStructureKHR,
            dest_buffers: Vec<u64>,
        }
        struct SerializationReq {
            handle: VkAccelerationStructureKHR,
            dest_buffer: u64,
        }

        let mut compacted_reqs: Vec<CompactedReq> = Vec::new();
        let mut serialization_reqs: Vec<SerializationReq> = Vec::new();

        for (item_idx, item) in items.iter().enumerate() {
            let mut item_compacted_dests: Option<Vec<u64>> = None;
            for &(dest_buffer, info_type) in item.postbuild {
                match info_type {
                    D3D12_POSTBUILD_COMPACTED_SIZE => {
                        if (item.vk_flags & VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR)
                            == 0
                        {
                            if dest_buffer != 0
                                && let Some((dst_buf, dst_off)) =
                                    crate::um::identity_buffer_at(dest_buffer, 8)
                            {
                                let sz = item.dst_as.size;
                                unsafe {
                                    (self.ctx.dev.cmd_update_buffer)(
                                        cmd,
                                        dst_buf,
                                        dst_off,
                                        8,
                                        (&raw const sz).cast(),
                                    );
                                }
                            }
                            continue;
                        }
                        let dests = item_compacted_dests.get_or_insert_with(Vec::new);
                        if dest_buffer != 0 {
                            dests.push(dest_buffer);
                        }
                    }
                    D3D12_POSTBUILD_SERIALIZATION => {
                        serialization_reqs.push(SerializationReq {
                            handle: item.dst_as.handle,
                            dest_buffer,
                        });
                    }
                    D3D12_POSTBUILD_CURRENT_SIZE => {
                        if dest_buffer != 0
                            && let Some((dst_buf, dst_off)) =
                                crate::um::identity_buffer_at(dest_buffer, 8)
                        {
                            let sz = item.dst_as.size;
                            unsafe {
                                (self.ctx.dev.cmd_update_buffer)(
                                    cmd,
                                    dst_buf,
                                    dst_off,
                                    8,
                                    (&raw const sz).cast(),
                                );
                            }
                            self.stats.postbuild_queries.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(dest_buffers) = item_compacted_dests {
                compacted_reqs.push(CompactedReq {
                    item_idx,
                    handle: item.dst_as.handle,
                    dest_buffers,
                });
            }
        }

        let Some(cmd_write) = cmd_write else {
            return compacted_slots;
        };
        for chunk in compacted_reqs.chunks(pool::QUERY_SLAB_CAP as usize) {
            let handles: Vec<VkAccelerationStructureKHR> = chunk.iter().map(|r| r.handle).collect();
            let Some((slot_buf, base_off)) = self.query_round(
                cmd,
                cmd_write,
                VK_QUERY_TYPE_ACCELERATION_STRUCTURE_COMPACTED_SIZE_KHR,
                &handles,
                sub,
                pinned,
            ) else {
                continue;
            };
            let mut copies = Vec::new();
            for (i, req) in chunk.iter().enumerate() {
                let src_off = base_off + (i as u64) * 8;
                compacted_slots[req.item_idx] = Some(CompactedSizeSlot { buf: Arc::clone(&slot_buf), offset: src_off });
                copies.extend(req.dest_buffers.iter().map(|&dest| (src_off, dest)));
            }
            self.copy_slots_to_title(cmd, &slot_buf, copies);
            pinned.push_buf(slot_buf);
        }

        for chunk in serialization_reqs.chunks(pool::QUERY_SLAB_CAP as usize) {
            let handles: Vec<VkAccelerationStructureKHR> = chunk.iter().map(|r| r.handle).collect();
            let Some((slot_buf, base_off)) = self.query_round(
                cmd,
                cmd_write,
                VK_QUERY_TYPE_ACCELERATION_STRUCTURE_SERIALIZATION_SIZE_KHR,
                &handles,
                sub,
                pinned,
            ) else {
                continue;
            };
            let copies = chunk
                .iter()
                .enumerate()
                .filter(|(_, req)| req.dest_buffer != 0)
                .map(|(i, req)| (base_off + (i as u64) * 8, req.dest_buffer));
            self.copy_slots_to_title(cmd, &slot_buf, copies);
            for req in chunk.iter().filter(|req| req.dest_buffer != 0) {
                if let Some((dst_buf, dst_off)) = crate::um::identity_buffer_at(req.dest_buffer, 16) {
                    let zero_ptrs = 0u64;
                    unsafe {
                        (self.ctx.dev.cmd_update_buffer)(cmd, dst_buf, dst_off + 8, 8, (&raw const zero_ptrs).cast());
                    }
                }
            }
            pinned.push_buf(slot_buf);
        }

        compacted_slots
    }

    fn query_round(
        &mut self,
        cmd: VkCommandBuffer,
        cmd_write: PFN_vkCmdWriteAccelerationStructuresPropertiesKHR,
        query_type: u32,
        handles: &[VkAccelerationStructureKHR],
        sub: u64,
        pinned: &mut PinnedResources,
    ) -> Option<(Arc<pool::OwnedBuf>, u64)> {
        let n = handles.len() as u32;
        let slots = self
            .query_pools
            .alloc(query_type, n)
            .and_then(|(slab, first_q)| self.compacted_sizes.alloc_batch(handles.len()).map(|s| (slab, first_q, s)));
        let (slab, first_q, (slot_buf, base_off, retired)) = match slots {
            Ok(got) => got,
            Err(why) => {
                self.stats.failures.fetch_add(1, Ordering::Relaxed);
                if !self.postbuild_failure_said {
                    self.postbuild_failure_said = true;
                    tracing::warn!(%why, queries = n, "host_rt: a postbuild the title asked for is not written: no query or result slot was to be had");
                }
                return None;
            }
        };
        if let Some(r) = retired {
            self.retirement.retire_buf(sub, r);
        }
        unsafe {
            (self.ctx.dev.cmd_reset_query_pool)(cmd, slab.pool, first_q, n);
            cmd_write(cmd, n, handles.as_ptr(), query_type, slab.pool, first_q);
            (self.ctx.dev.cmd_copy_query_pool_results)(
                cmd,
                slab.pool,
                first_q,
                n,
                slot_buf.alloc.buffer,
                base_off,
                8,
                VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT,
            );
        }
        pinned.push_query_slab(slab);
        self.stats.postbuild_queries.fetch_add(u64::from(n), Ordering::Relaxed);
        Some((slot_buf, base_off))
    }

    fn copy_slots_to_title(&self, cmd: VkCommandBuffer, slot_buf: &pool::OwnedBuf, copies: impl IntoIterator<Item = (u64, u64)>) {
        let mut by_dst_buf: Vec<(VkBuffer, Vec<VkBufferCopy>)> = Vec::new();
        for (src_off, dest) in copies {
            let Some((dst_buf, dst_off)) = crate::um::identity_buffer_at(dest, 8) else {
                continue;
            };
            let region = VkBufferCopy { srcOffset: src_off, dstOffset: dst_off, size: 8 };
            match by_dst_buf.iter_mut().find(|(b, _)| *b == dst_buf) {
                Some((_, regions)) => match regions.last_mut() {
                    Some(last) if last.srcOffset + last.size == src_off && last.dstOffset + last.size == dst_off => {
                        last.size += 8;
                    }
                    _ => regions.push(region),
                },
                None => by_dst_buf.push((dst_buf, vec![region])),
            }
        }
        if by_dst_buf.is_empty() {
            return;
        }
        barrier2(
            self.ctx,
            cmd,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            VK_ACCESS_2_TRANSFER_WRITE_BIT,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            VK_ACCESS_2_TRANSFER_READ_BIT,
        );
        for (dst_buf, regions) in &by_dst_buf {
            unsafe {
                (self.ctx.dev.cmd_copy_buffer)(cmd, slot_buf.alloc.buffer, *dst_buf, regions.len() as u32, regions.as_ptr());
            }
        }
    }

    /// Everything that can fail comes first and records nothing, so a failed build leaves no instance pass or table.
    fn record_tlas(
        &mut self,
        cmd: VkCommandBuffer,
        build: &OwnedBuild,
        sub: u64,
        pinned: &mut PinnedResources,
    ) -> Result<Arc<OwnedAs>, String> {
        let get_sizes = self
            .ctx
            .dev
            .get_acceleration_structure_build_sizes_khr
            .ok_or("missing vkGetAccelerationStructureBuildSizesKHR")?;
        let cmd_build = self
            .ctx
            .dev
            .cmd_build_acceleration_structures_khr
            .ok_or("missing vkCmdBuildAccelerationStructuresKHR")?;

        let (build_vk_flags, wants_update) = vk_build_flags(build.flags, false, false);
        let num_inst = build.num_descs;

        let src_key = if build.source_va != 0 {
            build.source_va
        } else {
            build.dest_va
        };
        let src_slot = self.tlas_table.find(src_key).map(|(_, slot)| slot);
        let src_vk_flags = src_slot.and_then(|s| s.as_obj.as_ref().map(|_| s.vk_flags));
        let can_update = match check_update_source(true, wants_update, src_key, src_vk_flags) {
            Ok(can) => can,
            Err(why) => {
                self.stats
                    .unknown_update_sources
                    .fetch_add(1, Ordering::Relaxed);
                return Err(why);
            }
        };
        let src_tlas_opt = can_update
            .then(|| src_slot.and_then(|s| s.as_obj.as_ref().map(Arc::clone)))
            .flatten();
        let src_compacted_slot = if can_update {
            src_slot.and_then(|s| s.compacted_slot.clone())
        } else {
            None
        };
        if can_update {
            let recorded_flags = src_vk_flags.unwrap();
            if check_update_flags(true, src_key, build_vk_flags, recorded_flags).is_err() {
                self.stats
                    .update_flag_mismatches
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        let vk_flags = build_vk_flags;
        let mode = if can_update {
            VK_BUILD_ACCELERATION_STRUCTURE_MODE_UPDATE_KHR
        } else {
            VK_BUILD_ACCELERATION_STRUCTURE_MODE_BUILD_KHR
        };

        // The instances' address is set once the instance pass's output is allocated; build sizes do not read it.
        let mut tlas_geom = VkAccelerationStructureGeometryKHR {
            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_KHR,
            pNext: std::ptr::null(),
            geometryType: VK_GEOMETRY_TYPE_INSTANCES_KHR,
            geometry: VkAccelerationStructureGeometryDataKHR {
                instances: VkAccelerationStructureGeometryInstancesDataKHR {
                    sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_GEOMETRY_INSTANCES_DATA_KHR,
                    pNext: std::ptr::null(),
                    arrayOfPointers: VK_FALSE,
                    data: VkDeviceOrHostAddressConstKHR { deviceAddress: 0 },
                },
            },
            flags: 0,
        };
        let mut sizes = VkAccelerationStructureBuildSizesInfoKHR {
            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_SIZES_INFO_KHR,
            pNext: std::ptr::null_mut(),
            accelerationStructureSize: 0,
            updateScratchSize: 0,
            buildScratchSize: 0,
        };
        {
            let bgi = VkAccelerationStructureBuildGeometryInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
                pNext: std::ptr::null(),
                r#type: VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
                flags: vk_flags,
                mode,
                srcAccelerationStructure: src_tlas_opt
                    .as_ref()
                    .map_or(VK_NULL_HANDLE, |s| s.handle),
                dstAccelerationStructure: VK_NULL_HANDLE,
                geometryCount: 1,
                pGeometries: &tlas_geom,
                ppGeometries: std::ptr::null(),
                scratchData: VkDeviceOrHostAddressKHR { deviceAddress: 0 },
            };
            unsafe {
                get_sizes(
                    self.ctx.device,
                    VK_ACCELERATION_STRUCTURE_BUILD_TYPE_DEVICE_KHR,
                    &bgi,
                    &num_inst,
                    &mut sizes,
                );
            }
        }

        let needed_as = sizes.accelerationStructureSize.max(256).next_multiple_of(256);
        let scratch_size = if can_update {
            sizes.updateScratchSize.max(256)
        } else {
            sizes.buildScratchSize.max(256)
        };
        let check = self
            .budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .check_build(
                PrebuildKey {
                    is_tlas: true,
                    num_descs: num_inst,
                    prim_total: u64::from(num_inst),
                    vk_flags,
                },
                can_update,
                build.dest_va,
                needed_as,
                needed_as,
                build.scratch_va,
                scratch_size,
                self.in_place_mode,
            );
        if let Err(why) = check {
            self.stats.oversized_builds.fetch_add(1, Ordering::Relaxed);
            return Err(why);
        }

        let tlas = if can_update {
            let src = src_tlas_opt.as_ref().unwrap();
            let reuse_in_place =
                match validate_update_placement(true, build.dest_va, src_key, src.size, needed_as) {
                    Ok(reuse) => reuse,
                    Err(why) => {
                        return Err(why);
                    }
                };
            if reuse_in_place {
                Arc::clone(src)
            } else {
                Arc::new(self.create_as_for_va(
                    build.dest_va,
                    VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
                    sizes.accelerationStructureSize,
                    false,
                )?)
            }
        } else {
            Arc::new(self.create_as_for_va(
                build.dest_va,
                VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
                sizes.accelerationStructureSize,
                false,
            )?)
        };
        let scratch_va = self.alloc_scratch(build.scratch_va, scratch_size, sub, pinned)?;

        let instance_pass = if num_inst > 0 && build.instance_descs_va != 0 {
            let pipe = self.pipelines.pipeline(PrepKernel::RemapInstances)?;
            let remapped_bytes = u64::from(num_inst).saturating_mul(64);
            let (dst_va, buf, retired) = self.staging.alloc(remapped_bytes, 16)?;
            pinned.push_buf(buf);
            if let Some(r) = retired {
                self.retirement.retire_buf(sub, r);
            }
            // Made even when no BLAS is live, so the instance pass always has a stats tail to count into.
            let room = self.blases.len().max(self.remap.lock().visible());
            let table = match self.remap_pool.try_acquire(room) {
                Some(t) => Ok(t),
                None => {
                    self.collect_remap_stats();
                    match self.remap_pool.try_acquire(room) {
                        Some(t) => Ok(t),
                        None => RemapTableBuf::create(self.ctx, room),
                    }
                }
            };
            Some((pipe, dst_va, table?))
        } else {
            None
        };
        self.tlas_table.reserve(self.ctx, build.dest_va)?;
        if tlas.is_in_place() && can_update {
            let live_tlases = self.live_in_place_tlases();
            let overlap_res = check_in_place_overlaps_indexed(
                &self.in_place_blases,
                &live_tlases,
                &[(0, tlas.bda, tlas.size, true)],
            );
            if let Err(why) = overlap_res {
                tracing::error!("host_rt: TLAS update at {:#x} refused before submit: {why}", build.dest_va);
                return Err(why);
            }
        }
        {
            steps::reach(build, placed(&tlas), src_tlas_opt.as_deref().map(placed), (scratch_va, scratch_size));
        }

        // Nothing below can fail but the publication, which `reserve` made sure of.
        let instances_gpu_va = if let Some((pipe, dst_va, table)) = &instance_pass {
            pinned.push_buf(Arc::clone(&table.buf));
            // Never pass unbuilt/failed/freed addresses to RADV: only ledger-filled BLASes resolve, anything else is neutralized.
            let args = RemapInstancesArgs {
                src_va: build.instance_descs_va,
                dst_va: *dst_va,
                table_va: table.table_va(),
                stats_va: table.stats_va(),
                num_instances: num_inst,
                table_mask: table.cap - 1,
                passthrough_unmapped: 0,
                _pad: 0,
            };
            self.pipelines
                .dispatch_pipeline(cmd, *pipe, &args, num_inst.div_ceil(64));
            barrier2(
                self.ctx,
                cmd,
                VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                VK_ACCESS_2_SHADER_WRITE_BIT,
                VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR
                    | VK_PIPELINE_STAGE_2_HOST_BIT,
                VK_ACCESS_2_SHADER_READ_BIT
                    | VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
                    | VK_ACCESS_2_HOST_READ_BIT,
            );
            *dst_va
        } else {
            0
        };
        tlas_geom.geometry.instances.data = VkDeviceOrHostAddressConstKHR {
            deviceAddress: instances_gpu_va,
        };
        let bgi = VkAccelerationStructureBuildGeometryInfoKHR {
            sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_BUILD_GEOMETRY_INFO_KHR,
            pNext: std::ptr::null(),
            r#type: VK_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL_KHR,
            flags: vk_flags,
            mode,
            srcAccelerationStructure: src_tlas_opt
                .as_ref()
                .map_or(VK_NULL_HANDLE, |s| s.handle),
            dstAccelerationStructure: tlas.handle,
            geometryCount: 1,
            pGeometries: &tlas_geom,
            ppGeometries: std::ptr::null(),
            scratchData: VkDeviceOrHostAddressKHR {
                deviceAddress: scratch_va,
            },
        };
        if let Some(src) = src_tlas_opt {
            pinned.push_as(src);
        }
        let range = VkAccelerationStructureBuildRangeInfoKHR {
            primitiveCount: num_inst,
            primitiveOffset: 0,
            firstVertex: 0,
            transformOffset: 0,
        };
        let range_ptr: *const VkAccelerationStructureBuildRangeInfoKHR = &range;
        unsafe { cmd_build(cmd, 1, &bgi, &range_ptr) };

        barrier2(
            self.ctx,
            cmd,
            VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
            VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT
                | VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR,
            VK_ACCESS_2_TRANSFER_WRITE_BIT | VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR,
        );

        let compacted_slot = if !build.postbuild.is_empty() {
            let item = PostbuildItem {
                dst_as: &tlas,
                vk_flags,
                postbuild: &build.postbuild,
            };
            let slot = self.record_postbuild_batch(cmd, &[item], sub, pinned)
                .into_iter()
                .next()
                .flatten();
            slot
        } else {
            None
        }
        .or(src_compacted_slot);

        let published = self.tlas_table.publish(
            self.ctx,
            cmd,
            build.dest_va,
            Arc::clone(&tlas),
            vk_flags,
            compacted_slot,
            sub,
            pinned,
            &mut self.retirement,
        );
        self.slot_rows.publish(self.ctx, cmd, build.dest_va, &tlas, sub, pinned);
        // `publish` emits only the table barrier; reader ordering for the built TLAS stays on the title's barriers.
        self.stats.tlas_builds.fetch_add(1, Ordering::Relaxed);
        pinned.push_as(Arc::clone(&tlas));
        // The table holds the structures it resolves until the pass ran, so a freed slab is not reused under it.
        if let Some((_, _, table)) = instance_pass {
            let turn = sync::turn(cmd);
            self.remap.lock().tlas(cmd, turn, build.dest_va, table);
        }
        published?;
        Ok(tlas)
    }
}

fn log_stats(s: &HostRtStatsSnapshot) {
    tracing::info!(
        prebuild = s.prebuild_calls,
        blas = s.blas_builds,
        updates = s.blas_updates,
        rehydrates = s.blas_rehydrates,
        tlas = s.tlas_builds,
        copies = s.copies,
        compact_blas_requests = s.compact_blas.requests,
        compact_blas_shrunk = s.compact_blas.shrunk,
        compact_blas_kept = s.compact_blas.kept(),
        compact_blas_not_allowed = s.compact_blas.not_allowed,
        compact_blas_size_unknown = s.compact_blas.size_unknown,
        compact_blas_not_smaller = s.compact_blas.not_smaller,
        compact_blas_src_kib = s.compact_blas.src_bytes >> 10,
        compact_blas_dst_kib = s.compact_blas.dst_bytes >> 10,
        compact_tlas_requests = s.compact_tlas.requests,
        compact_tlas_shrunk = s.compact_tlas.shrunk,
        compact_tlas_src_kib = s.compact_tlas.src_bytes >> 10,
        compact_tlas_dst_kib = s.compact_tlas.dst_bytes >> 10,
        compact_src_live_kib = s.compact_src_live_bytes >> 10,
        live_as_kib = s.live_as_bytes >> 10,
        vk_blas_calls = s.vk_blas_calls,
        quant24 = s.quant24_dispatches,
        meshlet = s.meshlet_dispatches,
        xfm_copies = s.transform_copies,
        postbuild_q = s.postbuild_queries,
        failures = s.failures,
        oversized = s.oversized_builds,
        unknown_updates = s.unknown_update_sources,
        update_flag_mismatches = s.update_flag_mismatches,
        live_blases = s.live_blases,
        in_place_blases = s.in_place_blases,
        redirected_blases = s.redirected_blases,
        left_blases = s.left_blases,
        left_slab_kib = s.left_slab_bytes >> 10,
        left_ever = s.left_ever,
        left_freed = s.left_freed,
        left_built_over = s.left_built_over,
        left_named = s.left_named,
        hidden_blases = s.hidden_blases,
        hidden_no_view = s.hidden_no_view,
        hidden_rebuilt = s.hidden_rebuilt,
        hidden_same_back = s.hidden_same_back,
        hidden_others_back = s.hidden_others_back,
        hidden_same_shown = s.hidden_same_shown,
        placed_block = s.placed_block,
        placed_identity = s.placed_identity,
        placed_pool = s.placed_pool,
        straddle = s.straddle,
        blocks_made = s.blocks_made,
        blocks_refused = s.blocks_refused,
        blocks_retired = s.blocks_retired,
        block_notes_lost = s.block_notes_lost,
        live_tlas = s.live_tlas_slots,
        peak_tlas = s.peak_tlas_slots,
        slot_rows_live = s.slot_rows.live,
        slot_rows_clearing = s.slot_rows.clearing,
        slot_rows_retiring = s.slot_rows.retiring,
        slot_rows_peak = s.slot_rows.peak,
        slot_overflow = s.slot_rows.overflow,
        slot_exhausted = s.slot_rows.exhausted,
        slot_assigned = s.slot_rows.assigned,
        slot_clears = s.slot_rows.clears,
        slot_bda_mismatch = s.slot_rows.bda_mismatch,
        slabs = s.slab_count,
        slab_mib = s.slab_bytes >> 20,
        missing_structures = s.missing_structures,
        masked_unbuilt = s.masked_unbuilt,
        presents = s.presents,
        "host_rt: host acceleration structure stats"
    );
}

fn log_missing(m: &MissingStructure) {
    tracing::error!(
        tlas = format_args!("{:#x}", m.tlas_va),
        instances = m.instances,
        first_index = m.first_index,
        first_blas = format_args!("{:#x}", m.first_blas_va),
        became = %became(m),
        "host_rt: a TLAS names a structure that is not built; its instances are neutralized"
    );
}

/// Written with the stats line and when the run ends, never from a show.
fn log_hidden(said: &hidden::Said) {
    match *said {
        hidden::Said::Back { va, pages, after } => tracing::warn!(
            va = format_args!("{va:#x}"),
            pool = pages.pool,
            offset = format_args!("{:#x}", pages.offset),
            after_ms = after.ms,
            after_frames = after.frames,
            "host_rt: the title showed a structure's own pages at its address again after hiding them, with nothing built there"
        ),
        hidden::Said::Over { va, stood, by } => tracing::warn!(
            va = format_args!("{va:#x}"),
            for_ms = stood.ms,
            for_frames = stood.frames,
            until = %by.says(),
            "host_rt: a structure's own pages stood at its address again with nothing built there, until what `until` says"
        ),
    }
}

fn became(m: &MissingStructure) -> String {
    let mut text = gone::says(m.gone);
    if let Some(order) = m.order {
        text.push_str(", ");
        text.push_str(&order.says());
    }
    text.push_str(&format!(
        "; when this was counted {} buffer resource stood over the address and the card was {}shown its page",
        if m.buffer_now { "a" } else { "no" },
        if m.shown_now { "" } else { "not " }
    ));
    if let Some(pages) = m.pages {
        text.push_str("; ");
        text.push_str(&pages.says());
    }
    text
}

/// The console header that says how far the title's bytes reach is not memory the process can read when the title asks for a rehydration.
fn known_bytes(structure: &OwnedAs) -> u64 {
    if structure.is_in_place() { structure.size } else { 0 }
}

/// Where the extent is unknown the structure is its first byte: only a build starting on or covering it lands over it.
#[derive(Clone, Copy, Debug)]
struct Extent {
    at: u64,
    bytes: u64,
}

impl Extent {
    fn of(at: u64, known_bytes: u64) -> Self {
        Extent { at, bytes: known_bytes.max(1) }
    }

    fn end(self) -> u64 {
        self.at.saturating_add(self.bytes)
    }

    /// What stands at the same address is replaced by the build itself, not ended here.
    fn lands_over(self, standing: Extent) -> bool {
        standing.at != self.at && self.at < standing.end() && standing.at < self.end()
    }

    /// Standing structures never overlap, so at most one that starts before this build reaches into it (the nearest); the others start inside.
    fn lands_on<T>(self, standing: &BTreeMap<u64, T>, known_bytes: impl Fn(&T) -> u64) -> Vec<u64> {
        let before = standing.range(..self.at).next_back();
        let inside = standing.range(self.at..self.end());
        before
            .into_iter()
            .chain(inside)
            .filter(|&(&va, e)| self.lands_over(Extent::of(va, known_bytes(e))))
            .map(|(&va, _)| va)
            .collect()
    }
}

fn shown(va: u64) -> bool {
    crate::um::mapped((va & !0xfff) as usize, 0x1000)
}

fn buffer_over(va: u64) -> bool {
    BUFFER_ALLOCS.get().is_some_and(|m| covers(&m.lock().unwrap_or_else(|e| e.into_inner()), va))
}

/// One buffer can lie inside another, so every buffer starting at or below the address is looked at.
fn covers(buffers: &BTreeMap<u64, u64>, va: u64) -> bool {
    buffers.range(..=va).rev().any(|(&start, &len)| range_contains(start, len, va))
}

struct PostbuildItem<'a> {
    dst_as: &'a OwnedAs,
    vk_flags: VkFlags,
    postbuild: &'a [(u64, u32)],
}

struct PreparedBlas<'a> {
    build: &'a OwnedBuild,
    vk_geoms: Vec<VkAccelerationStructureGeometryKHR>,
    build_ranges: Vec<VkAccelerationStructureBuildRangeInfoKHR>,
    vk_flags: VkFlags,
    mode: u32,
    can_update: bool,
    src_as_opt: Option<Arc<OwnedAs>>,
    src_history: Option<BlasHistory>,
    src_compacted_slot: Option<CompactedSizeSlot>,
    dst_as: Arc<OwnedAs>,
    scratch_va: u64,
    scratch_size: u64,
}

fn placed(structure: &OwnedAs) -> steps::Placed {
    steps::Placed { at: structure.bda, size: structure.size, in_place: structure.is_in_place() }
}

#[inline]
pub fn range_contains(start: u64, len: u64, va: u64) -> bool {
    len > 0 && va >= start && va < start.saturating_add(len)
}

/// Splits `builds` into runs: each TLAS alone; a BLAS run flushes on WAW/RAW/WAR dest, duplicate scratch, or `MAX_BLAS_BATCH`.
pub fn partition_blas_batches(builds: &[OwnedBuild]) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut run_start: Option<usize> = None;
    let mut dests: HashSet<u64> = HashSet::new();
    let mut srcs: HashSet<u64> = HashSet::new();
    let mut scratches: HashSet<u64> = HashSet::new();

    for (i, b) in builds.iter().enumerate() {
        if b.is_tlas || b.dest_va == 0 {
            if let Some(s) = run_start.take() {
                runs.push(s..i);
                dests.clear();
                srcs.clear();
                scratches.clear();
            }
            if b.is_tlas && b.dest_va != 0 {
                runs.push(i..i + 1);
            }
            continue;
        }

        let is_update = (b.flags & D3D12_BUILD_FLAG_PERFORM_UPDATE) != 0;
        let src_key = if b.source_va != 0 {
            b.source_va
        } else {
            b.dest_va
        };
        let conflict = run_start.is_some_and(|s| {
            (i - s) >= MAX_BLAS_BATCH
                || dests.contains(&b.dest_va)
                || (is_update && dests.contains(&src_key))
                || srcs.contains(&b.dest_va)
                || (b.scratch_va != 0 && scratches.contains(&b.scratch_va))
        });

        if conflict && let Some(s) = run_start.take() {
            runs.push(s..i);
            dests.clear();
            srcs.clear();
            scratches.clear();
        }

        if run_start.is_none() {
            run_start = Some(i);
        }
        dests.insert(b.dest_va);
        if is_update {
            srcs.insert(src_key);
        }
        if b.scratch_va != 0 {
            scratches.insert(b.scratch_va);
        }
    }

    if let Some(s) = run_start {
        runs.push(s..builds.len());
    }
    runs
}

/// Never falls back to `src_size` on `COMPACT` when no compacted size was recorded.
fn compacted_dest_size(
    can_compact: bool,
    src_size: u64,
    reported: Option<u64>,
) -> Result<(u64, CompactOutcome), String> {
    if !can_compact {
        return Ok((src_size, CompactOutcome::NotAllowed));
    }
    let Some(reported) = reported.filter(|&r| r > 0) else {
        return Err(format!(
            "no recorded compacted size (reported={reported:?}, src_size={src_size:#x})"
        ));
    };
    let dst = reported.max(256).next_multiple_of(256).min(src_size);
    if dst < src_size {
        Ok((dst, CompactOutcome::Shrunk))
    } else {
        Ok((src_size, CompactOutcome::NotSmaller))
    }
}

pub(crate) fn check_update_flags(
    is_tlas: bool,
    src_key: u64,
    title_vk_flags: VkFlags,
    recorded_vk_flags: VkFlags,
) -> Result<(), String> {
    if title_vk_flags == recorded_vk_flags {
        return Ok(());
    }
    let kind = if is_tlas { "TLAS" } else { "BLAS" };
    Err(format!(
        "{kind} UPDATE at {src_key:#x}: title vk_flags={title_vk_flags:#x} != recorded build vk_flags={recorded_vk_flags:#x}"
    ))
}

fn first_in_place_overlap(live: &BTreeMap<u64, u64>, start: u64, len: u64) -> Option<(u64, u64)> {
    let end = start.saturating_add(len);
    if let Some((&prev_va, &prev_len)) = live.range(..start).next_back()
        && prev_va.saturating_add(prev_len) > start
    {
        return Some((prev_va, prev_len));
    }
    for (&va, &l) in live.range(start..end) {
        if va != start {
            return Some((va, l));
        }
    }
    None
}

pub(crate) fn check_in_place_overlaps_indexed(
    live_blases: &BTreeMap<u64, u64>,
    live_tlases: &[(u64, u64)],
    batch_in_place: &[(usize, u64, u64, bool)],
) -> Result<(), String> {
    let mut sorted: Vec<(usize, u64, u64, bool)> = batch_in_place.to_vec();
    sorted.sort_unstable_by_key(|&(idx, start, _, _)| (start, idx));
    for w in sorted.windows(2) {
        let (i0, s0, l0, _) = w[0];
        let (i1, s1, l1, _) = w[1];
        let e0 = s0.saturating_add(l0);
        if e0 > s1 {
            let e1 = s1.saturating_add(l1);
            return Err(format!(
                "in-place AS batch overlap: entry [{i0}] [{s0:#x}, {e0:#x}) overlaps entry [{i1}] [{s1:#x}, {e1:#x})"
            ));
        }
    }
    for &(idx, start, len, is_update) in &sorted {
        if !is_update {
            continue;
        }
        let end = start.saturating_add(len);
        if let Some((live_va, live_len)) = first_in_place_overlap(live_blases, start, len) {
            let live_end = live_va.saturating_add(live_len);
            return Err(format!(
                "in-place AS overlap: update entry [{idx}] [{start:#x}, {end:#x}) overlaps live structure [{live_va:#x}, {live_end:#x})"
            ));
        }
        for &(live_va, live_len) in live_tlases {
            if live_va == start {
                continue;
            }
            let live_end = live_va.saturating_add(live_len);
            if start < live_end && live_va < end {
                return Err(format!(
                    "in-place AS overlap: update entry [{idx}] [{start:#x}, {end:#x}) overlaps live structure [{live_va:#x}, {live_end:#x})"
                ));
            }
        }
    }
    Ok(())
}

/// Refuses batch-internal overlaps and an `UPDATE` over another live in-place structure;
/// fresh `BUILD`s may reclaim freed arena ranges, which `insert_blas` evicts from the live set.
#[cfg(test)]
pub(crate) fn check_in_place_overlaps(
    live_in_place: &[(u64, u64)],
    batch_in_place: &[(usize, u64, u64, bool)],
) -> Result<(), String> {
    let mut sorted: Vec<(usize, u64, u64, bool)> = batch_in_place.to_vec();
    sorted.sort_unstable_by_key(|&(idx, start, _, _)| (start, idx));
    for w in sorted.windows(2) {
        let (i0, s0, l0, _) = w[0];
        let (i1, s1, l1, _) = w[1];
        let e0 = s0.saturating_add(l0);
        if e0 > s1 {
            let e1 = s1.saturating_add(l1);
            return Err(format!(
                "in-place AS batch overlap: entry [{i0}] [{s0:#x}, {e0:#x}) overlaps entry [{i1}] [{s1:#x}, {e1:#x})"
            ));
        }
    }
    for &(idx, start, len, is_update) in &sorted {
        if !is_update {
            continue;
        }
        let end = start.saturating_add(len);
        for &(live_va, live_len) in live_in_place {
            if live_va == start {
                continue;
            }
            let live_end = live_va.saturating_add(live_len);
            if start < live_end && live_va < end {
                return Err(format!(
                    "in-place AS overlap: update entry [{idx}] [{start:#x}, {end:#x}) overlaps live structure [{live_va:#x}, {live_end:#x})"
                ));
            }
        }
    }
    Ok(())
}

fn barrier2(
    ctx: &VkContext,
    cmd: VkCommandBuffer,
    src_stage: VkFlags64,
    src_access: VkFlags64,
    dst_stage: VkFlags64,
    dst_access: VkFlags64,
) {
    let b = VkMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: src_stage,
        srcAccessMask: src_access,
        dstStageMask: dst_stage,
        dstAccessMask: dst_access,
    };
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 1,
        pMemoryBarriers: &b,
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: 0,
        pImageMemoryBarriers: std::ptr::null(),
    };
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}

struct RunCard;

impl remap::Card for RunCard {
    fn reached(&self, lane: usize) -> u64 {
        sync::lane_reached(lane).and_then(Result::ok).unwrap_or(0)
    }

    fn current(&self, cmd: VkCommandBuffer) -> u64 {
        sync::turn(cmd)
    }

    fn micros(&self) -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_micros() as u64
    }
}

type Remap = remap::Shared<Arc<OwnedAs>, RemapTableBuf>;

static SUBMITS: OnceLock<Arc<Remap>> = OnceLock::new();

/// Called with the lane's clock held, before they are sent; returns at once, without a lock, when no recording waits.
pub(crate) fn submitting(lane: usize, cmds: &[VkCommandBuffer], point: u64) {
    let Some(remap) = SUBMITS.get() else { return };
    if cmds.is_empty() || !remap.waiting() {
        return;
    }
    remap.lock().submitting(lane, cmds, point, &RunCard);
}

/// Returns at once, without a lock, when no recording with host structure work waits.
pub(crate) fn lists_given(cmds: &[VkCommandBuffer]) -> bool {
    let Some(remap) = SUBMITS.get() else { return false };
    if cmds.is_empty() || !remap.waiting() {
        return false;
    }
    remap.lock().given(cmds, &RunCard)
}

/// Returns at once, without a lock, when no recording with host structure work waits.
pub(crate) fn held(cmds: &[VkCommandBuffer], by: Holds) {
    let Some(remap) = SUBMITS.get() else { return };
    if cmds.is_empty() || !remap.waiting() {
        return;
    }
    remap.lock().held(cmds, by);
}

static RUNTIME: OnceLock<Option<Mutex<HostRtEngine>>> = OnceLock::new();

static BUFFER_ALLOCS: OnceLock<Mutex<BTreeMap<u64, u64>>> = OnceLock::new();

/// Unified memory's show path reaches it under that module's lock and the builder under its own: take nothing else while held.
static HIDDEN: Mutex<hidden::Hidden> = Mutex::new(hidden::Hidden::new());
static HIDDEN_KEPT: AtomicUsize = AtomicUsize::new(0);
static HIDDEN_OPEN: AtomicUsize = AtomicUsize::new(0);

fn hidden() -> MutexGuard<'static, hidden::Hidden> {
    HIDDEN.lock().unwrap_or_else(|e| e.into_inner())
}

fn hidden_counts(hidden: &hidden::Hidden) {
    HIDDEN_KEPT.store(hidden.kept(), Ordering::Relaxed);
    HIDDEN_OPEN.store(hidden.open(), Ordering::Relaxed);
}

fn hidden_now() -> hidden::Now {
    static START: OnceLock<Instant> = OnceLock::new();
    hidden::Now {
        ms: START.get_or_init(Instant::now).elapsed().as_millis() as u64,
        frame: crate::d3d12x::backend::presents_completed(),
    }
}

/// Called on every show: one load unless a hide ended a structure and nothing was built there since.
pub fn pages_shown(at: u64, len: u64, pool: u32, offset: u64) {
    if HIDDEN_KEPT.load(Ordering::Relaxed) != 0 {
        let mut hidden = hidden();
        hidden.shown(at, len, pool, offset, hidden_now());
        HIDDEN_OPEN.store(hidden.open(), Ordering::Relaxed);
    }
}

/// Asks unified memory, so not under the builder's lock.
fn hidden_under(ended: &[u64]) {
    let under = crate::um::pages_at_each(ended);
    let now = hidden_now();
    let mut hidden = hidden();
    for (&va, under) in ended.iter().zip(under) {
        hidden.hid(va, under.map(|under| hidden::Pages { pool: under.pool, offset: under.offset }), now);
    }
    hidden_counts(&hidden);
}

fn hidden_built(va: u64) {
    if HIDDEN_KEPT.load(Ordering::Relaxed) != 0 {
        let mut hidden = hidden();
        hidden.built(va, hidden_now());
        hidden_counts(&hidden);
    }
}

fn hidden_let_go(start: u64, len: u64, by: hidden::Ended) {
    if HIDDEN_OPEN.load(Ordering::Relaxed) != 0 {
        let mut hidden = hidden();
        hidden.let_go(start, len, by, hidden_now());
        hidden_counts(&hidden);
    }
}

pub(crate) fn run_ends() {
    let said = {
        let mut hidden = hidden();
        hidden.ends(hidden_now());
        hidden_counts(&hidden);
        hidden.said()
    };
    said.iter().for_each(log_hidden);
}

pub(crate) fn hidden_seen(va: u64) -> Option<hidden::Seen> {
    if HIDDEN_KEPT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    hidden().of(va)
}

/// bounds enforcement. Zero-cost no-op when host RT is inactive.
pub fn note_buffer_allocation(start: u64, len: u64) {
    if start == 0 || len == 0 || !active() {
        return;
    }
    BUFFER_ALLOCS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(start, len);
    if let Some(Some(m)) = RUNTIME.get() {
        let engine = m.lock().unwrap_or_else(|e| e.into_inner());
        engine
            .budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_buffer(start, len);
    }
}

fn runtime() -> Option<&'static Mutex<HostRtEngine>> {
    if !active() {
        return None;
    }
    RUNTIME
        .get_or_init(|| {
            let ctx = match VkContext::global() {
                Ok(ctx) => ctx,
                Err(why) => {
                    tracing::warn!(%why, "host_rt: VkContext unavailable");
                    return None;
                }
            };
            match HostRtEngine::new(ctx) {
                Ok(engine) => {
                    tracing::info!(
                        device = %ctx.device_name,
                        scratch_align = engine.scratch_align,
                        in_place = engine.in_place_mode,
                        tlas_table_va = format_args!("{:#x}", engine.tlas_table_bda()),
                        "host_rt: host BLAS/TLAS builder active"
                    );
                    let _ = SUBMITS.set(Arc::clone(&engine.remap));
                    Some(Mutex::new(engine))
                }
                Err(why) => {
                    tracing::warn!(%why, "host_rt: failed to initialize host AS engine");
                    None
                }
            }
        })
        .as_ref()
}

/// Called once a present; skipped while a build holds the engine.
pub fn report() {
    let Some(Some(m)) = RUNTIME.get() else {
        return;
    };
    let mut engine = match m.try_lock() {
        Ok(engine) => engine,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    engine.collect_remap_stats();
}

/// `held` says: see [`HostRtEngine::buffer_destroyed`]. The buffer's own record goes either way.
pub fn buffer_destroyed(start: u64, len: u64, held: Held) {
    if held.owns() {
        return release_range(start, len, Freed::Buffer);
    }
    if len == 0 {
        return;
    }
    if let Some(m) = BUFFER_ALLOCS.get() {
        m.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&va, _| !range_contains(start, len, va));
    }
    let Some(Some(m)) = RUNTIME.get() else {
        return;
    };
    m.lock().unwrap_or_else(|e| e.into_inner()).buffer_destroyed(start, len, held);
    hidden_let_go(start, len, hidden::Ended::Destroyed);
}

/// Zero-cost no-op if `HostRtEngine` has not been initialized.
pub fn release_range(start: u64, len: u64, by: Freed) {
    if len == 0 {
        return;
    }
    // The queue's marks and published words over this memory no longer describe it.
    crate::d3d12x::queue::released(start, len);
    if let Some(m) = BUFFER_ALLOCS.get() {
        m.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&va, _| !range_contains(start, len, va));
    }
    let Some(Some(m)) = RUNTIME.get() else {
        return;
    };
    let mut ended = Vec::new();
    m.lock().unwrap_or_else(|e| e.into_inner()).release_range_naming(start, len, by, &mut ended);
    hidden_let_go(start, len, if by == Freed::Buffer { hidden::Ended::Destroyed } else { hidden::Ended::Hidden });
    if matches!(by, Freed::Pages(_)) && !ended.is_empty() {
        hidden_under(&ended);
    }
}

pub fn prebuild_info_runtime(inputs: *const XboxBuildInputs) -> Option<XboxPrebuildInfo> {
    if !active() {
        return None;
    }
    let Some(inp) = read_inputs(inputs) else {
        return None;
    };
    let geometries = read_geometries(&inp);
    let Some(m) = runtime() else {
        return None;
    };
    let engine = m.lock().unwrap_or_else(|e| e.into_inner());
    engine.prebuild_info(&inp, &geometries).ok()
}

pub fn record_builds_runtime(list_ptr: *mut c_void, builds: &[OwnedBuild]) -> bool {
    if builds.is_empty() {
        return true;
    }
    if !active() || list_ptr.is_null() {
        return false;
    }
    let Some(m) = runtime() else {
        return false;
    };
    let recorded = list::record_foreign(list_ptr.cast::<crate::object::Object>() as This, |cmd| {
        let mut engine = m.lock().unwrap_or_else(|e| e.into_inner());
        let fails_before = engine.stats.failures.load(Ordering::Relaxed);
        let mut pinned = PinnedResources::default();
        let recorded = engine.record_build_batch_into(cmd, builds, &mut pinned);
        // What was recorded before an error stays in `cmd`, and so does what it reads.
        sync::hold(cmd, pinned);
        match recorded {
            Ok(_) => engine.stats.failures.load(Ordering::Relaxed) == fails_before,
            Err(_) => false,
        }
    });
    match recorded {
        Some(ok) => ok,
        None => {
            false
        }
    }
}

pub fn record_copy_runtime(list_ptr: *mut c_void, dest_va: u64, src_va: u64, mode: u32) {
    if !active() || list_ptr.is_null() || dest_va == 0 || src_va == 0 {
        return;
    }
    let Some(m) = runtime() else {
        return;
    };
    list::record_foreign(list_ptr.cast::<crate::object::Object>() as This, |cmd| {
        let mut engine = m.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok((_, pinned)) = engine.record_copy(cmd, dest_va, src_va, mode) {
            sync::hold(cmd, pinned);
        }
    });
}

pub fn record_rehydrate_cpu_runtime(build: &OwnedBuild) -> bool {
    if !active() || build.dest_va == 0 {
        return false;
    }
    let Some(m) = runtime() else {
        return false;
    };
    // Read `ctx` without holding the engine mutex across `submit_one_shot`'s queue submit
    // and fence wait: the lock is only held while recording into `cmd`.
    let ctx = m.lock().unwrap_or_else(|e| e.into_inner()).ctx;
    let mut held = PinnedResources::default();
    let mut built = false;
    let res = ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
        let mut engine = m.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok((_, pinned)) = engine.record_build(cmd, build) {
            held = pinned;
            built = true;
        }
        Ok(())
    });
    drop(held);
    built && res.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_blas(dest_va: u64, source_va: u64, scratch_va: u64, update: bool) -> OwnedBuild {
        OwnedBuild {
            dest_va,
            source_va,
            scratch_va,
            is_tlas: false,
            is_rehydrate: false,
            flags: if update {
                D3D12_BUILD_FLAG_PERFORM_UPDATE | 1
            } else {
                4
            },
            num_descs: 1,
            instance_descs_va: 0,
            geometries: Vec::new(),
            postbuild: Vec::new(),
        }
    }

    fn dummy_tlas(dest_va: u64) -> OwnedBuild {
        OwnedBuild {
            dest_va,
            source_va: 0,
            scratch_va: 0,
            is_tlas: true,
            is_rehydrate: false,
            flags: 4,
            num_descs: 1,
            instance_descs_va: 0x1000,
            geometries: Vec::new(),
            postbuild: Vec::new(),
        }
    }

    #[test]
    fn align_prebuild_sizes_respects_as_and_scratch_alignment() {
        let info = align_prebuild_sizes(1, 100, 300, 128);
        assert_eq!(info.result_data_max_size, 256);
        assert_eq!(info.scratch_data_size, 256);
        assert_eq!(info.update_scratch_data_size, 512);

        let info_512 = align_prebuild_sizes(1000, 600, 0, 512);
        assert_eq!(info_512.result_data_max_size, 1024);
        assert_eq!(info_512.scratch_data_size, 1024);
        assert_eq!(info_512.update_scratch_data_size, 512);
    }

    #[test]
    fn partition_blas_batches_splits_on_tlas_waw_raw_war_scratch_and_cap() {
        let indep = vec![
            dummy_blas(0x1000, 0, 0x8000, false),
            dummy_blas(0x2000, 0, 0x9000, false),
            dummy_blas(0x3000, 0, 0xA000, false),
        ];
        assert_eq!(partition_blas_batches(&indep), vec![0..3]);

        let mixed = vec![
            dummy_blas(0x1000, 0, 0, false),
            dummy_tlas(0x5000),
            dummy_blas(0x2000, 0, 0, false),
        ];
        assert_eq!(partition_blas_batches(&mixed), vec![0..1, 1..2, 2..3]);

        let waw = vec![
            dummy_blas(0x1000, 0, 0, false),
            dummy_blas(0x1000, 0, 0, false),
        ];
        assert_eq!(partition_blas_batches(&waw), vec![0..1, 1..2]);

        let raw = vec![
            dummy_blas(0x1000, 0, 0, false),
            dummy_blas(0x2000, 0x1000, 0, true),
        ];
        assert_eq!(partition_blas_batches(&raw), vec![0..1, 1..2]);

        let war = vec![
            dummy_blas(0x2000, 0x1000, 0, true),
            dummy_blas(0x1000, 0, 0, false),
        ];
        assert_eq!(partition_blas_batches(&war), vec![0..1, 1..2]);

        let shared_scratch = vec![
            dummy_blas(0x1000, 0, 0x9000, false),
            dummy_blas(0x2000, 0, 0x9000, false),
        ];
        assert_eq!(partition_blas_batches(&shared_scratch), vec![0..1, 1..2]);

        let many: Vec<OwnedBuild> = (0..MAX_BLAS_BATCH + 3)
            .map(|i| dummy_blas(0x1_0000 + (i as u64) * 0x1000, 0, 0, false))
            .collect();
        assert_eq!(
            partition_blas_batches(&many),
            vec![0..MAX_BLAS_BATCH, MAX_BLAS_BATCH..MAX_BLAS_BATCH + 3]
        );
    }

    #[test]
    fn compacted_dest_size_clamps_and_aligns_and_refuses_unknown() {
        use CompactOutcome::*;
        assert_eq!(
            compacted_dest_size(false, 4096, Some(1024)),
            Ok((4096, NotAllowed))
        );
        assert!(compacted_dest_size(true, 4096, None).is_err());
        assert!(compacted_dest_size(true, 4096, Some(0)).is_err());
        assert_eq!(
            compacted_dest_size(true, 4096, Some(1000)),
            Ok((1024, Shrunk))
        );
        assert_eq!(compacted_dest_size(true, 4096, Some(10)), Ok((256, Shrunk)));
        assert_eq!(
            compacted_dest_size(true, 4096, Some(3900)),
            Ok((4096, NotSmaller))
        );
        assert_eq!(
            compacted_dest_size(true, 4096, Some(4096)),
            Ok((4096, NotSmaller))
        );
        assert_eq!(
            compacted_dest_size(true, 4096, Some(9000)),
            Ok((4096, NotSmaller))
        );
    }

    #[test]
    fn compact_copy_preserves_build_flags_for_subsequent_update() {
        let (build_flags, wants_update) = vk_build_flags(0x0b, true, true);
        assert!(!wants_update);
        assert_eq!(build_flags, 0x80b);
        let after_compact_flags = build_flags;
        let (update_flags, wants_update) = vk_build_flags(0x2b, true, true);
        assert!(wants_update);
        assert_eq!(update_flags, 0x80b);
        assert!(check_update_flags(false, 0xdbc008500, update_flags, after_compact_flags).is_ok());
        let stripped = build_flags & !VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR;
        assert_eq!(stripped, 0x809);
        let err = check_update_flags(false, 0xdbc008500, update_flags, stripped).unwrap_err();
        assert!(err.contains("0x80b") && err.contains("0x809"), "{err}");
    }

    #[test]
    fn in_place_overlap_refuses_intra_batch_and_live_collisions() {
        let err = check_in_place_overlaps(
            &[],
            &[
                (4, 0xdbc008500, 0xbc7800, true),
                (15, 0xdbc018200, 0x57100, false),
            ],
        )
        .unwrap_err();
        assert!(err.contains("[4]") && err.contains("[15]"), "{err}");

        let err = check_in_place_overlaps(
            &[(0xdbc018200, 0x57100)],
            &[(4, 0xdbc008500, 0xbc7800, true)],
        )
        .unwrap_err();
        assert!(err.contains("0xdbc008500") && err.contains("0xdbc018200"), "{err}");

        assert!(check_in_place_overlaps(
            &[(0xdbc008500, 0xfd00), (0xdbc070000, 0x10000)],
            &[
                (4, 0xdbc008500, 0xfd00, true),
                (15, 0xdbc018200, 0x57100, false),
            ],
        )
        .is_ok());

        let mut live = BTreeMap::new();
        live.insert(0x1000, 0x2000);
        live.insert(0x4000, 0x1000);
        live.insert(0x6000, 0x1000);
        let err = check_in_place_overlaps_indexed(&live, &[], &[(0, 0x2800, 0x1000, true)]).unwrap_err();
        assert!(err.contains("0x1000"), "{err}");
        let err = check_in_place_overlaps_indexed(&live, &[], &[(1, 0x3800, 0x0a00, true)]).unwrap_err();
        assert!(err.contains("0x4000"), "{err}");
        let err = check_in_place_overlaps_indexed(&live, &[(0x9000, 0x1000)], &[(2, 0x9800, 0x1000, true)]).unwrap_err();
        assert!(err.contains("0x9000"), "{err}");
        let ended = |at, len| Extent::of(at, len).lands_on(&live, |&bytes| bytes);
        assert_eq!(ended(0x2800, 0x4000), vec![0x1000, 0x4000, 0x6000]);
        assert_eq!(ended(0x4000, 0x1000), Vec::<u64>::new());
        assert!(check_in_place_overlaps_indexed(
            &live,
            &[(0x9000, 0x1000)],
            &[(0, 0x4000, 0x1000, true), (1, 0x3000, 0x1000, false)],
        )
        .is_ok());
    }

    #[test]
    fn prebuild_budget_tracker_enforces_told_sizes_and_buffer_bounds() {
        let mut tracker = PrebuildBudgetTracker::default();
        let blas_key = PrebuildKey {
            is_tlas: false,
            num_descs: 2,
            prim_total: 1000,
            vk_flags: VK_BUILD_ACCELERATION_STRUCTURE_PREFER_FAST_TRACE_BIT_KHR,
        };
        tracker.record_prebuild(
            blas_key,
            XboxPrebuildInfo {
                result_data_max_size: 4096,
                scratch_data_size: 2048,
                update_scratch_data_size: 512,
            },
        );
        tracker.note_buffer(0x10_0000, 4096);
        tracker.note_buffer(0x20_0000, 2048);

        assert!(tracker
            .check_build(blas_key, false, 0x10_0000, 4096, 4096, 0x20_0000, 2048, true)
            .is_ok());

        let err = tracker
            .check_build(blas_key, false, 0x10_0000, 4352, 4352, 0x20_0000, 2048, true)
            .unwrap_err();
        assert!(err.contains("prebuild budget"), "{err}");

        let err = tracker
            .check_build(blas_key, false, 0x10_0000, 4096, 4096, 0x20_0000, 2304, true)
            .unwrap_err();
        assert!(err.contains("scratch > prebuild budget"), "{err}");

        let err = tracker
            .check_build(blas_key, true, 0x10_0000, 4096, 4096, 0x20_0000, 768, true)
            .unwrap_err();
        assert!(err.contains("update") && err.contains("scratch"), "{err}");

        let err = tracker
            .check_build(blas_key, false, 0x10_0800, 4096, 4096, 0x20_0000, 2048, true)
            .unwrap_err();
        assert!(err.contains("exceeds buffer"), "{err}");

        assert!(tracker
            .check_build(blas_key, true, 0x10_0800, 4096, 2048, 0x20_0000, 512, true)
            .is_ok());

        let err = tracker
            .check_build(blas_key, false, 0x10_0000, 4096, 4096, 0x20_0400, 2048, true)
            .unwrap_err();
        assert!(err.contains("scratch") && err.contains("exceeds buffer"), "{err}");

        let tlas_prebuild = PrebuildKey {
            is_tlas: true,
            num_descs: 100,
            prim_total: 100,
            vk_flags: VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR,
        };
        tracker.record_prebuild(
            tlas_prebuild,
            XboxPrebuildInfo {
                result_data_max_size: 8192,
                scratch_data_size: 4096,
                update_scratch_data_size: 1024,
            },
        );
        let tlas_build = PrebuildKey {
            is_tlas: true,
            num_descs: 42,
            prim_total: 42,
            vk_flags: VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR,
        };
        assert!(tracker
            .check_build(tlas_build, true, 0x30_0000, 8192, 8192, 0, 1024, true)
            .is_ok());
        assert!(tracker
            .check_build(tlas_build, true, 0x30_0000, 8448, 8448, 0, 1024, true)
            .is_err());

        tracker.release_range(0x10_0000, 4096);
        assert!(tracker
            .check_build(blas_key, false, 0x10_0800, 4096, 4096, 0, 2048, true)
            .is_ok());
    }

    #[test]
    fn a_build_ends_the_structures_whose_title_bytes_it_overlaps() {
        let sized = Extent::of;
        let start_only = |at| Extent::of(at, 0);
        assert!(sized(0x1000, 0x800).lands_over(sized(0x1400, 0x800)));
        assert!(sized(0x1400, 0x800).lands_over(sized(0x1000, 0x800)));
        assert!(sized(0x1100, 0x40).lands_over(sized(0x1000, 0x800)), "inside it");
        assert!(sized(0x1000, 0x800).lands_over(sized(0x1100, 0x40)), "around it");
        assert!(!sized(0x1000, 0x800).lands_over(sized(0x1800, 0x800)), "they only touch");
        assert!(!sized(0x1800, 0x800).lands_over(sized(0x1000, 0x800)), "they only touch");
        assert!(sized(0x1000, 0x800).lands_over(start_only(0x1100)), "it starts inside the build");
        assert!(sized(0x1000, 0x800).lands_over(start_only(0x17ff)));
        assert!(!sized(0x1000, 0x800).lands_over(start_only(0x1800)));
        assert!(!sized(0x1000, 0x800).lands_over(start_only(0xf00)), "how far it reaches from 0xf00 is not known");
        assert!(start_only(0x1100).lands_over(sized(0x1000, 0x800)), "the build starts inside it");
        assert!(!start_only(0x1800).lands_over(sized(0x1000, 0x800)));
        assert!(!start_only(0x1000).lands_over(start_only(0x1100)), "two starts say nothing of each other");
        assert!(!sized(0x1000, 0x800).lands_over(sized(0x1000, 0x400)));
        assert!(!start_only(0x1000).lands_over(sized(0x1000, 0x400)));
        assert!(sized(u64::MAX - 0x10, 0x800).lands_over(start_only(u64::MAX - 1)));
    }

    #[test]
    fn a_build_finds_what_it_lands_over_among_the_structures_standing() {
        let standing = BTreeMap::from([(0x1000u64, 0x800u64), (0x1800, 0), (0x2000, 0x400), (0x3000, 0)]);
        let ended = |at, known_bytes| Extent::of(at, known_bytes).lands_on(&standing, |&bytes| bytes);
        assert_eq!(ended(0x1400, 0x1000), [0x1000, 0x1800, 0x2000], "the one reaching in, and those starting inside");
        assert_eq!(ended(0x2400, 0x100), [0u64; 0], "the one before ends where this starts");
        assert_eq!(ended(0x2100, 0), [0x2000], "a start inside one whose bytes are known");
        assert_eq!(ended(0x1900, 0x100), [0u64; 0], "the nearest before is only its start");
        assert_eq!(ended(0x1000, 0x100), [0u64; 0], "its own address is replaced, not ended");
        assert_eq!(ended(0x1000, 0x1001), [0x1800, 0x2000], "its own address is replaced, the others it covers end");
        assert_eq!(ended(0x2ff0, 0x20), [0x3000]);
        assert_eq!(ended(0x4000, 0x1000), [0u64; 0]);
        assert_eq!(ended(0x800, 0x400), [0u64; 0], "nothing stands before it, and it ends where the first starts");
    }

    #[test]
    fn a_buffer_resource_covers_an_address_inside_it_though_another_starts_nearer() {
        let buffers = BTreeMap::from([(0x1000, 0x1000), (0x4000, 0x8000), (0x5000, 0x100)]);
        assert!(covers(&buffers, 0x1000));
        assert!(covers(&buffers, 0x1fff));
        assert!(!covers(&buffers, 0x2000), "past the end of the nearest");
        assert!(!covers(&buffers, 0xfff), "below every start");
        assert!(covers(&buffers, 0x5080), "in both");
        assert!(covers(&buffers, 0x6000), "past the nearer one, inside the one it lies in");
        assert!(!covers(&buffers, 0xc000));
        assert!(!covers(&BTreeMap::new(), 0x1000));
    }

    #[test]
    fn validate_update_placement_enforces_vuid_03668() {
        assert!(validate_update_placement(false, 0x10_0000, 0x10_0000, 4096, 4096).unwrap());
        assert!(validate_update_placement(true, 0x10_0000, 0x10_0000, 4096, 2048).unwrap());

        let err = validate_update_placement(false, 0x10_0000, 0x10_0000, 4096, 4352).unwrap_err();
        assert!(err.contains("VUID-03668"), "{err}");

        let err = validate_update_placement(false, 0x10_0800, 0x10_0000, 4096, 4096).unwrap_err();
        assert!(err.contains("VUID-03668"), "{err}");
        let err = validate_update_placement(true, 0x0F_F800, 0x10_0000, 4096, 4096).unwrap_err();
        assert!(err.contains("VUID-03668"), "{err}");

        assert!(!validate_update_placement(false, 0x10_1000, 0x10_0000, 4096, 4096).unwrap());
        assert!(!validate_update_placement(true, 0x0F_F000, 0x10_0000, 4096, 4096).unwrap());
    }
}
