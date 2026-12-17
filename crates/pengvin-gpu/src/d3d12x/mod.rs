pub(crate) mod accounts;
pub(crate) mod ambient;
pub(crate) mod backend;
pub(crate) mod barriers;
pub(crate) mod bindless_split;
pub(crate) mod bound;
pub(crate) mod last_binds;
pub(crate) mod marks;
pub(crate) mod capture;
pub(crate) mod compiler;
pub(crate) mod crumbs;
pub(crate) mod descriptors;
pub mod discard_zero;
pub(crate) mod draw_state;
pub(crate) mod dxgi;
pub(crate) mod fence;
pub(crate) mod first_use;
pub(crate) mod heap;
pub(crate) mod card_formats;
pub(crate) mod indirect;
pub(crate) mod list;
pub(crate) mod object_store;
pub(crate) mod objects;
pub(crate) mod readback;
pub(crate) mod rq_null_tlas;
pub(crate) mod ray_diag;
pub(crate) mod sample_mask;
pub(crate) mod streamed_textures;
pub(crate) mod host_textures;
pub mod streamed;
pub(crate) mod kernels;
pub(crate) mod pipeline;
pub mod precompile;
pub(crate) mod queue;
pub(crate) mod sends;
pub(crate) mod shipped;
pub(crate) mod sync;
pub(crate) mod textures;
pub(crate) mod release_slots;
pub(crate) mod slot_map;
pub(crate) mod usage;
pub(crate) mod views;
pub use descriptors::{encode_typed_buffer_vsharp, encode_vertex_buffer_vsharp};

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub use backend::set_compile_concurrency;
#[doc(hidden)]
pub use compiler::{drain_pool, set_pool_workers};
#[doc(hidden)]
pub use pipeline::{
    DumpCompile, DumpStage, PooledPso, census_shipped_stencil_back_masks,
    compile_dump_pso_radv, measure_compute_object, set_translate_only,
    compile_shipped_compute_indices_radv, create_dump_pso,
};

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

use crate::object::HRESULT;

pub(crate) const GRAPHICS_FIRST_USER: u32 = 8;
pub(crate) const COMPUTE_FIRST_USER: u32 = 4;
pub(crate) const GRAPHICS_USER_LIMIT: u32 = 32;
pub(crate) const COMPUTE_USER_LIMIT: u32 = 16;
const FORCE_MEMORY_BASED_ABI: u32 = 0x0100_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootLocation {
    UserSgpr(u32),
    Spill(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RootSlot {
    pub kind: u32,
    pub dwords: u32,
    pub location: RootLocation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UavTableRange {
    pub param: usize,
    pub offset: u32,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RootLayout {
    pub params: Vec<RootSlot>,
    pub uav_tables: Vec<UavTableRange>,
    pub end: u32,
    pub spill_dwords: u32,
    pub memory: bool,
}

fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

pub(crate) fn root_layout(rts0: &[u8], compute: bool) -> Option<RootLayout> {
    let version = rd_u32(rts0, 0)?;
    let count = rd_u32(rts0, 4)? as usize;
    let table_at = rd_u32(rts0, 8)? as usize;
    let (mut user, limit) = if compute {
        (COMPUTE_FIRST_USER, COMPUTE_USER_LIMIT)
    } else {
        (GRAPHICS_FIRST_USER, GRAPHICS_USER_LIMIT)
    };
    let memory = rd_u32(rts0, 20).is_some_and(|f| f & FORCE_MEMORY_BASED_ABI != 0);
    if memory {
        user = limit;
    }
    let mut spill = 0u32;
    let mut params = Vec::with_capacity(count.min(128));
    let mut uav_tables = Vec::new();
    let range_stride = if version == 1 { 20usize } else { 24usize };
    let range_off_field = if version == 1 { 16usize } else { 20usize };
    for i in 0..count.min(128) {
        let kind = rd_u32(rts0, table_at + 12 * i)?;
        let data = rd_u32(rts0, table_at + 12 * i + 8)? as usize;
        let dwords = match kind {
            0 => {
                if let (Some(range_count), Some(range_off)) =
                    (rd_u32(rts0, data), rd_u32(rts0, data + 4))
                {
                    let mut running = 0u32;
                    for j in 0..(range_count as usize).min(256) {
                        let Some(at) = (range_off as usize).checked_add(range_stride * j) else {
                            break;
                        };
                        let (Some(range_type), Some(num_desc), Some(off_raw)) = (
                            rd_u32(rts0, at),
                            rd_u32(rts0, at + 4),
                            rd_u32(rts0, at + range_off_field),
                        ) else {
                            break;
                        };
                        let offset = if off_raw == u32::MAX { running } else { off_raw };
                        if range_type == 1 && num_desc != 0 {
                            uav_tables.push(UavTableRange {
                                param: i,
                                offset,
                                count: num_desc,
                            });
                        }
                        if num_desc != u32::MAX {
                            running = offset.saturating_add(num_desc);
                        }
                    }
                }
                1
            }
            1 => rd_u32(rts0, data + 8)?,
            _ => 2,
        };
        let location = if user + dwords <= limit {
            let loc = RootLocation::UserSgpr(user);
            user += dwords;
            loc
        } else {
            let loc = RootLocation::Spill(spill);
            spill += dwords;
            loc
        };
        params.push(RootSlot {
            kind,
            dwords,
            location,
        });
    }
    Some(RootLayout {
        params,
        uav_tables,
        end: user,
        spill_dwords: spill,
        memory,
    })
}

static FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();
static LOST_REASON: AtomicI32 = AtomicI32::new(0);
static DRAWS: AtomicU64 = AtomicU64::new(0);
static DISPATCHES: AtomicU64 = AtomicU64::new(0);
static GUARDED: AtomicBool = AtomicBool::new(false);
static SHADOW_BATCH: AtomicBool = AtomicBool::new(false);

pub fn enable_shadow_batch() {
    SHADOW_BATCH.store(true, Ordering::Relaxed);
}

pub(crate) fn on_failure(report: fn(&str) -> !) {
    let _ = FAILURE.set(report);
}

static ON_DEVICE_LOST: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

pub fn on_shader_object_cache_opened(report: fn(pengvin_core::bench_stats::ShaderObjectCache)) {
    object_store::on_cache_opened(report);
}

pub fn shader_object_cache() -> Option<pengvin_core::bench_stats::ShaderObjectCache> {
    backend::initialized()?.shader_object_cache()
}

pub fn on_device_lost(tell: fn(&str)) {
    let _ = ON_DEVICE_LOST.set(tell);
}

#[cold]
pub(crate) fn report_failure(why: &'static str, device_lost: bool) {
    if LOST_REASON.swap(0x887A_0006_u32 as i32, Ordering::AcqRel) != 0 {
        return;
    }
    GUARDED.store(true, Ordering::Release);
    if device_lost && let Some(tell) = ON_DEVICE_LOST.get() {
        tell(why);
    }
    let (send, done) = std::sync::mpsc::channel();
    let report = move || {
        report_diagnostics(why, device_lost);
        let _ = send.send(());
    };
    if std::thread::Builder::new().name("gpu loss".into()).spawn(report).is_err()
        || done.recv_timeout(std::time::Duration::from_secs(1)).is_err()
    {
        tracing::warn!("device fault: diagnostics did not finish");
    }
    if let Some(f) = FAILURE.get() {
        f(why);
    }
    tracing::error!(why, "d3d12x device failure");
}

fn report_diagnostics(why: &str, device_lost: bool) {
    let faults = if device_lost { crate::vk::context::report_device_fault() } else { Vec::new() };
    for (reported, precision) in faults {
        let (at, len) = crate::vk::context::fault_window(reported, precision);
        crate::host_rt::report_fault(at, len);
        let owners = textures::owners_of(at, len);
        let gone = crate::vk::image::let_go_over(at, len);
        let blocks = crate::vk::memory::whose(at, len);
        let slabs = crate::vk::directory::slabs_over(at, len);
        let dir_blocks = crate::vk::directory::blocks_over(at, len);
        let range = format!("{at:#x}..={:#x}", at + (len - 1));
        if owners.is_none() {
            tracing::error!(address = format_args!("{reported:#x}"), %range, "device fault: the texture store is held by another thread, our images not looked at");
        }
        if gone.is_none() {
            tracing::error!(address = format_args!("{reported:#x}"), %range, "device fault: the ring of image memory let go is held by another thread, not looked at");
        }
        let (textures_looked, ring_looked) = (owners.is_some(), gone.is_some());
        let (owners, gone) = (owners.unwrap_or_default(), gone.unwrap_or_default());
        for owner in &owners {
            tracing::error!(address = format_args!("{reported:#x}"), %range, %owner, "device fault: one of our images overlaps the possible fault range now");
        }
        for what in &gone {
            tracing::error!(address = format_args!("{reported:#x}"), %range, %what, "device fault: image memory let go recently overlaps the possible fault range");
        }
        for block in &blocks {
            match block {
                crate::vk::memory::Whose::Live(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a block of our heaps overlaps the possible fault range now"
                ),
                crate::vk::memory::Whose::Freed(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a block of our heaps given back recently overlapped the possible fault range"
                ),
                crate::vk::memory::Whose::Skipped(what) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %what,
                    "device fault: a part of our heaps was not looked at"
                ),
            }
        }
        for slab in &slabs {
            match slab {
                crate::vk::directory::SlabMatch::Live(slab) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %slab,
                    "device fault: a live directory slab overlaps the possible fault range now"
                ),
                crate::vk::directory::SlabMatch::Freed(slab) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %slab,
                    "device fault: a directory slab freed recently overlapped the possible fault range"
                ),
                crate::vk::directory::SlabMatch::Skipped => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    "device fault: the directory slab tracker is held by another thread, not looked at"
                ),
            }
        }
        for block in &dir_blocks {
            match block {
                crate::vk::directory::BlockMatch::Live(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a live directory block overlaps the possible fault range now"
                ),
                crate::vk::directory::BlockMatch::DroppedPendingRetire(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a dropped directory block awaiting GPU retire overlaps the possible fault range"
                ),
                crate::vk::directory::BlockMatch::Retired(block) => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    %block,
                    "device fault: a retired directory block overlapped the possible fault range"
                ),
                crate::vk::directory::BlockMatch::Skipped => tracing::error!(
                    address = format_args!("{reported:#x}"),
                    %range,
                    "device fault: the directory block tracker is held by another thread, not looked at"
                ),
            }
        }
        let looked = textures_looked && ring_looked;
        if looked && owners.is_empty() && gone.is_empty() {
            tracing::error!(
                address = format_args!("{reported:#x}"),
                %range,
                "device fault: no image of ours overlaps the possible fault range now, and none of the last 65,536 image ranges let go does"
            );
        }
    }
    if device_lost {
        last_binds::tell(why);
    }
    crate::host_rt::run_ends();
    accounts::tell(AT_DEVICE_LOSS);
}

pub const AT_DEVICE_LOSS: &str = "at the device's loss";

pub(crate) fn lost() -> Option<HRESULT> {
    let hr = LOST_REASON.load(Ordering::Acquire);
    (hr != 0).then_some(hr)
}

pub(crate) fn guarded() -> bool {
    GUARDED.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) struct GuardedForTest {
    was: bool,
    _turn: pengvin_probe::MutexGuard<'static, ()>,
}

#[cfg(test)]
pub(crate) fn guarded_for_test(on: bool) -> GuardedForTest {
    static TURN: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    GuardedForTest { was: GUARDED.swap(on, Ordering::AcqRel), _turn }
}

#[cfg(test)]
impl Drop for GuardedForTest {
    fn drop(&mut self) {
        GUARDED.store(self.was, Ordering::Release);
    }
}

pub(crate) fn ready() -> Result<(), String> {
    backend::ready()
}

pub(crate) fn drawn() -> u64 {
    DRAWS.load(Ordering::Relaxed)
}

pub(crate) fn dispatched() -> u64 {
    DISPATCHES.load(Ordering::Relaxed)
}


pub(crate) fn count_draw() {
    DRAWS.fetch_add(1, Ordering::Relaxed);
}

/// Batched per-list flush: one contended atomic per list instead of one per draw.
pub(crate) fn add_draws(n: u64) {
    if n != 0 {
        DRAWS.fetch_add(n, Ordering::Relaxed);
    }
}

pub(crate) fn add_dispatches(n: u64) {
    if n != 0 {
        DISPATCHES.fetch_add(n, Ordering::Relaxed);
    }
}

/// Default-on kill-switches: unset (or any value other than `0`) enables, `0` restores legacy behaviour.
fn on_unless_zero(name: &'static str) -> bool {
    std::env::var_os(name).map_or(true, |v| v != "0")
}

pub(crate) fn per_list_counts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on_unless_zero("PENGVIN_PER_LIST_COUNTS"))
}

pub(crate) fn skip_empty_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on_unless_zero("PENGVIN_SKIP_EMPTY_LISTS"))
}

pub(crate) fn indirect_bounds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on_unless_zero("PENGVIN_INDIRECT_BOUNDS"))
}

pub(crate) const fn device_methods(mut f: [*const (); 160]) -> [*const (); 160] {
    f[8] = queue::create as *const ();
    f[9] = list::create_allocator as *const ();
    f[10] = pipeline::create_graphics as *const ();
    f[11] = pipeline::create_compute as *const ();
    f[12] = list::create_list as *const ();
    f[14] = heap::create_heap as *const ();
    f[15] = heap::increment_size as *const ();
    f[17] = views::create_cbv as *const ();
    f[18] = views::create_srv as *const ();
    f[19] = views::create_uav as *const ();
    f[20] = views::create_rtv as *const ();
    f[21] = views::create_dsv as *const ();
    f[22] = views::create_sampler as *const ();
    f[23] = heap::copy as *const ();
    f[24] = heap::copy_simple as *const ();
    f[36] = fence::create as *const ();
    f[48] = queue::create_x as *const ();
    f[55] = pipeline::create_derived as *const ();
    f[57] = pipeline::create_native_graphics as *const ();
    f[61] = views::create_sampler_x as *const ();
    f[62] = pipeline::create_compute_x as *const ();
    f[67] = pipeline::create_native_compute as *const ();
    f[70] = views::create_placed_srv as *const ();
    f[71] = views::create_placed_uav as *const ();
    f[73] = list::create_list_x as *const ();
    f[86] = pipeline::create_stream as *const ();
    f[93] = pipeline::create_state_object as *const ();
    f
}

pub(crate) fn count_draws(draws: u64) {
    if draws != 0 {
        DRAWS.fetch_add(draws, Ordering::Relaxed);
    }
}
