//! - Every `CommandList` has `put == limit == 0` in its Xbox ABI header so the
//!   title invokes all out-of-line vtable methods directly into Rust on the
//!   title's own thread, recording straight into its `VkCommandBuffer`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

const PIPE_CACHE_SLOTS: usize = 8;
use std::mem::offset_of;
use std::sync::Arc;
use pengvin_probe::Mutex;

use crate::d3d12x::backend::{
    self, NativeImageHandle, QueueKind, UnifiedArena, VK_ATTACHMENT_LOAD_OP_CLEAR,
    VK_ATTACHMENT_LOAD_OP_LOAD,
    VK_ATTACHMENT_STORE_OP_STORE, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_ASPECT_DEPTH_BIT,
    VK_IMAGE_ASPECT_STENCIL_BIT, VK_IMAGE_LAYOUT_GENERAL, VK_NULL_HANDLE,
    VK_PIPELINE_BIND_POINT_COMPUTE, VK_PIPELINE_BIND_POINT_GRAPHICS,
    VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT, VK_SHADER_STAGE_ALL,
    VK_STENCIL_FACE_BACK_BIT, VK_STENCIL_FACE_FRONT_BIT,
    VK_STRUCTURE_TYPE_BIND_INDEX_BUFFER_3_INFO_KHR, VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_IMAGE_INFO_KHR,
    VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR, VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR,
    VK_STRUCTURE_TYPE_DEVICE_MEMORY_IMAGE_COPY_KHR, VK_STRUCTURE_TYPE_MEMORY_MARKER_INFO_AMD, VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
    VK_STRUCTURE_TYPE_RENDERING_INFO, VkBindIndexBuffer3Info, VkClearAttachment,
    VkClearColorValue, VkClearDepthStencilValue, VkClearRect, VkClearValue, VkCommandBuffer,
    VkCopyDeviceMemoryImageInfo, VkCopyDeviceMemoryInfo, VkDeviceAddressRange,
    VkDeviceMemoryCopy, VkDeviceMemoryImageCopy, VkExtent2D, VkExtent3D, VkImageCopy, VkImageResolve,
    VkImageSubresourceLayers, VkImageSubresourceRange, VkImageView, VkMemoryMarkerInfo,
    VkOffset2D, VkOffset3D, VkRect2D, VkRenderingAttachmentInfo, VkRenderingInfo,
    VkStridedDeviceAddressRange, VkViewport,
};
use crate::d3d12x::barriers::{self, D3d12BarrierGroup, D3d12ResourceBarrier};
use crate::d3d12x::marks::{self, InternalSite};
use crate::d3d12x::objects::{Bound, BoundId};
use crate::d3d12x::queue::{Gate, Hold};
use crate::d3d12x::{RootLayout, RootLocation, bound, crumbs, draw_state, heap, indirect, kernels, pipeline, sample_mask, textures, views};
use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::resource::{self, PAGEABLE_IIDS};
use crate::um::to_gpu_va;
use crate::vk::NativeImage;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const FIRST_UPLOAD: usize = UPLOAD_CHUNK / 2;
const UPLOAD_CHUNK: usize = 256 << 10;

/// AMD small-copy packing (larp `copyheaps`): a copy of up to `PACK_MOST`
/// bytes is packed into a shared `PACK_SLAB` slab with other small copies
/// instead of taking a slab of its own. On an AMD card a committed buffer
/// of 64 KiB takes a 256 KiB allocation, so per-copy slabs waste most of
/// the card's memory (`PENGVIN_PACK_COPIES=0` restores legacy behaviour;
/// there is no D3D12 residency-priority analogue on Vulkan/amdgpu).
const PACK_SLAB: usize = 256 << 10;
/// The step a copy is placed on in the D3D12 original
/// (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`); PengVIn places by the
/// caller's alignment instead, so this only bounds `PACK_MOST`.
const PACK_STEP: usize = 64 << 10;
/// The largest copy packed: one of a whole slab's bytes saves nothing.
const PACK_MOST: usize = PACK_SLAB - PACK_STEP;

fn pack_copies_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_PACK_COPIES").map_or(true, |v| v != "0"))
}

/// Take a recycled slab that fits `need`. Packed allocations prefer the
/// smallest slab of at most `PACK_SLAB` (leaving larger slabs for larger
/// allocations), then the smallest slab overall; unpacked allocations keep
/// the legacy first-fit choice.
fn take_recycled_slab(free: &mut Vec<(usize, usize)>, need: usize, packed: bool) -> Option<(usize, usize)> {
    let idx = if packed {
        let smallest = |limit: usize| {
            free.iter()
                .enumerate()
                .filter(|(_, (_, cap))| *cap >= need && *cap <= limit)
                .min_by_key(|(_, (_, cap))| *cap)
                .map(|(i, _)| i)
        };
        smallest(PACK_SLAB).or_else(|| {
            free.iter()
                .enumerate()
                .filter(|(_, (_, cap))| *cap >= need)
                .min_by_key(|(_, (_, cap))| *cap)
                .map(|(i, _)| i)
        })
    } else {
        free.iter().position(|&(_, cap)| cap >= need)
    };
    idx.map(|i| free.swap_remove(i))
}

static UPLOAD_ARENA: UnifiedArena = UnifiedArena::new(true, UPLOAD_CHUNK);
// The feed's CPU shadow cannot see GPU writes. Never recycle their bytes as CPU uploads.
#[derive(Clone, Copy)]
enum Writer {
    Cpu,
    Gpu,
}

static UPLOAD_FREE_SLABS: [Mutex<Vec<(usize, usize)>>; 2] = [const { Mutex::new(Vec::new()) }; 2];

macro_rules! warn_once {
    ($what:expr $(,)?) => {{
        static SEEN: std::sync::Once = std::sync::Once::new();
        SEEN.call_once(|| tracing::warn!("{}", $what));
    }};
}

pub(crate) mod a8_copy;
mod ambient;
mod commands;
pub(crate) mod deferred;
pub(crate) mod thin;
mod stock;

pub(crate) use commands::{Records, report_refused};
use deferred::DrawCall;

struct AllocatorPool {
    query_pools: Vec<commands::QuerySlab>,
    family: Option<u32>,
    unsettled_cmds: Vec<(crate::d3d12x::sync::Points, Vec<VkCommandBuffer>)>,
    held_cmds: Vec<VkCommandBuffer>,
    used_cmds: Vec<VkCommandBuffer>,
    uploads: [Slabs; 2],
}

#[derive(Default)]
struct Slabs {
    free: Vec<(usize, usize)>,
    used: Vec<(usize, usize, usize)>,
}

#[repr(C)]
pub(crate) struct CommandAllocator {
    object: Object,
    kind: u32,
    pool: Mutex<AllocatorPool>,
}

const RESET_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

fn gpu_passed(cmds: &[VkCommandBuffer]) -> crate::d3d12x::sync::Passed {
    use crate::d3d12x::sync::Passed;
    static EARLY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let passed = crate::d3d12x::sync::passed(cmds, RESET_WAIT);
    if matches!(passed, Passed::Already) {
        return passed;
    }
    let times = EARLY.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if times > 8 && !times.is_power_of_two() {
        return passed;
    }
    match &passed {
        Passed::Already => {}
        Passed::Waited(took) => tracing::warn!(times, ?took, "a command allocator was reset while the GPU still ran its lists: the reset waited for them"),
        Passed::Late => tracing::error!(times, ?RESET_WAIT, "a command allocator was reset while the GPU still ran its lists, and they did not end in time: its command buffers are put aside until the GPU passes them, its upload memory is handed out again under them"),
        Passed::Queued => tracing::error!(times, "a command allocator was reset while its lists still waited to be submitted: its command buffers are put aside until it is released, its upload memory is handed out again under them"),
    }
    passed
}

impl Drop for CommandAllocator {
    fn drop(&mut self) {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let freed = gpu_passed(&pool.used_cmds);
        let used = std::mem::take(&mut pool.used_cmds);
        let mut gone = std::mem::take(&mut pool.held_cmds);
        let mut back = Vec::new();
        for (points, cmds) in pool.unsettled_cmds.drain(..) {
            if crate::d3d12x::sync::points_passed(&points) {
                back.extend(cmds);
            } else {
                gone.extend(cmds);
            }
        }
        crate::d3d12x::sync::discarded(&used);
        crate::d3d12x::sync::discarded(&gone);
        crate::d3d12x::sync::discarded(&back);
        if matches!(freed, crate::d3d12x::sync::Passed::Already | crate::d3d12x::sync::Passed::Waited(_)) {
            back.extend(used);
        } else {
            gone.extend(used);
        }
        if let Some(family) = pool.family {
            stock::give(family, back);
        }
        stock::destroy(&gone);
        commands::destroy_query_pools(&mut pool);
        for (slabs, free) in pool.uploads.iter_mut().zip(&UPLOAD_FREE_SLABS) {
            slabs.reset();
            free.lock().unwrap_or_else(|e| e.into_inner()).append(&mut slabs.free);
        }
    }
}

fn allocator<'a>(this: This) -> Option<&'a CommandAllocator> {
    (!this.is_null()).then(|| unsafe { &*this.cast::<CommandAllocator>() })
}

fn alloc_upload_slab(arena: &UnifiedArena, need: usize) -> Option<(usize, usize)> {
    let size = need.checked_next_multiple_of(pengvin_linux::mem::PAGE)?;
    let base = arena.alloc(size, pengvin_linux::mem::PAGE)?;
    Some((base, size))
}

impl CommandAllocator {
    pub(super) fn family(&self) -> Option<u32> {
        self.pool.lock().unwrap_or_else(|e| e.into_inner()).family
    }

    fn acquire_cmd(&self) -> VkCommandBuffer {
        let mut p = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cmd) = p.family.and_then(stock::take) else {
            return 0;
        };
        p.used_cmds.push(cmd);
        cmd
    }

    fn bump(&self, writer: Writer, bytes: usize, align: usize) -> Option<u64> {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        pool.uploads[writer as usize].bump(bytes, align, &UPLOAD_FREE_SLABS[writer as usize])
    }
}

impl Slabs {
    fn reset(&mut self) {
        self.free.extend(self.used.drain(..).map(|(base, cap, _)| (base, cap)));
    }

    fn bump(&mut self, bytes: usize, align: usize, global: &Mutex<Vec<(usize, usize)>>) -> Option<u64> {
        let align = align.max(16).next_power_of_two();
        let bytes = bytes.max(16);
        let fit = |next: usize, limit: usize| {
            let at = next.checked_next_multiple_of(align)?;
            (at.checked_add(bytes)? <= limit).then_some(at)
        };
        for (base, cap, next) in self.used.iter_mut().rev().take(4) {
            if let Some(at) = fit(*next, *base + *cap) {
                *next = at + bytes;
                return Some(at as u64);
            }
        }
        let need = bytes.saturating_add(align);
        // Packed only within the larp bound; the raw-size check comes
        // first, so a size near `usize::MAX` is refused here and cannot
        // overflow anything (`need` above is saturating).
        let packed = pack_copies_on() && bytes <= PACK_MOST && need <= PACK_SLAB;
        let slab = {
            let recycled = {
                let mut global_free = global.lock().unwrap_or_else(|e| e.into_inner());
                take_recycled_slab(&mut global_free, need, packed)
            };
            if let Some(s) = recycled {
                s
            } else {
                let size = if packed { PACK_SLAB } else { need.max(UPLOAD_CHUNK) };
                let base = UPLOAD_ARENA.alloc(size, 256)?;
                (base, size)
            }
        };
        // Residency moves a page of the arena back to the card only if the card used it lately.
        crate::um::used("an upload arena's slab", slab.0 as u64, slab.1 as u64);
        let at = slab.0.next_multiple_of(align);
        self.used.push((slab.0, slab.1, at + bytes));
        Some(at as u64)
    }
}

pub(crate) extern "win64" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(family) = QueueKind::from_d3d12(kind) else {
        tracing::warn!(kind, "a command allocator of a list type there is no queue for is refused");
        return E_INVALIDARG;
    };
    let family = backend::get().map(|vk| vk.queue_family(family));
    let a = Box::new(CommandAllocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
        pool: Mutex::new(AllocatorPool {
            query_pools: Vec::new(),
            family,
            unsettled_cmds: Vec::new(),
            held_cmds: Vec::new(),
            used_cmds: Vec::new(),
            uploads: Default::default(),
        }),
    });
    object::hand_out(ALLOCATOR, a, iid, &ALLOCATOR_IIDS, out)
}

extern "win64" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        ALLOCATOR,
        iid,
        object::is(iid, &ALLOCATOR_IIDS).then_some(this),
        out,
    )
}

extern "win64" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<CommandAllocator>(this)
}

extern "win64" fn allocator_reset(this: This) -> HRESULT {
    let Some(a) = allocator(this) else {
        return E_INVALIDARG;
    };
    let mut p = a.pool.lock().unwrap_or_else(|e| e.into_inner());
    let freed = gpu_passed(&p.used_cmds);
    let unsettled = std::mem::take(&mut p.unsettled_cmds);
    let (settled, unsettled): (Vec<_>, Vec<_>) = unsettled.into_iter().partition(|(points, _)| crate::d3d12x::sync::points_passed(points));
    p.unsettled_cmds = unsettled;
    let mut back: Vec<VkCommandBuffer> = settled.into_iter().flat_map(|(_, cmds)| cmds).collect();
    commands::reset_query_pools(&mut p);
    let used = std::mem::take(&mut p.used_cmds);
    let points = matches!(freed, crate::d3d12x::sync::Passed::Late).then(|| crate::d3d12x::sync::points(&used));
    match (freed, points) {
        (crate::d3d12x::sync::Passed::Queued, _) => {
            crate::d3d12x::sync::discarded_queued(&used);
            p.held_cmds.extend(used);
        }
        (_, Some(points)) => {
            crate::d3d12x::sync::discarded(&used);
            p.unsettled_cmds.push((points, used));
        }
        _ => {
            crate::d3d12x::sync::discarded(&used);
            back.extend(used);
        }
    }
    if let Some(family) = p.family {
        stock::give(family, back);
    }
    for slabs in &mut p.uploads {
        slabs.reset();
    }
    S_OK
}

extern "win64" fn allocator_memory_callback(_: This, _callback: usize, _context: usize) {}

pub(crate) static ALLOCATOR_FUNCTIONS: Table<16> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 16>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = allocator_reset as *const ();
    f[9] = allocator_memory_callback as *const ();
    Table(f)
};

const USER_DATA: usize = crate::d3d12x::GRAPHICS_USER_LIMIT as usize + 64;
const VB_SLOTS: usize = 32;

const AMPLIFICATION_LEAD: usize = (crate::d3d12x::GRAPHICS_USER_LIMIT - crate::d3d12x::COMPUTE_USER_LIMIT) as usize;

fn spilled(point: &BindPoint) -> bool {
    point
        .root
        .is_some_and(|r| r.spill > 0 || (r.memory && point.flags & 0xc00 != 0))
}

fn spill_start(graphics: bool) -> usize {
    if graphics {
        crate::d3d12x::GRAPHICS_USER_LIMIT as usize
    } else {
        crate::d3d12x::COMPUTE_USER_LIMIT as usize
    }
}

pub(super) fn param_set(given: u64, param: usize) -> bool {
    given.checked_shr(param as u32).is_some_and(|g| g & 1 != 0)
}

#[derive(Clone, Copy, Debug)]
struct BoundAttachment {
    va: u64,
    native: Option<NativeImageHandle>,
    view: VkImageView,
    width: u32,
    height: u32,
    dxgi_format: u32,
    format: backend::VkFormat,
    mip: u32,
    first_layer: u32,
    layer_count: u32,
    twin: Option<NativeImageHandle>,
    stencil_twin: Option<NativeImageHandle>,
    packed4: Option<textures::Packed4Target>,
}

fn mark_rendered_inner(rtvs: &[Option<BoundAttachment>], dsv: Option<BoundAttachment>, clear_dirty: bool) {
    for att in rtvs.iter().flatten().chain(dsv.iter()) {
        if att.view != VK_NULL_HANDLE
            && let Some(n) = att.native
            && clear_dirty
        {
            textures::clear_dirty(att.va, n.image);
        }
    }
}

fn rendering_targets(rtvs: &[Option<BoundAttachment>], dsv: Option<BoundAttachment>) -> pipeline::Targets {
    let mut targets = pipeline::Targets {
        count: rtvs.len() as u8,
        samples: 1,
        ..pipeline::Targets::default()
    };
    for (k, att) in rtvs.iter().enumerate() {
        if let Some(att) = att
            && att.view != VK_NULL_HANDLE
        {
            targets.colors[k] = att.format;
            targets.samples = att.native.map_or(1, |n| n.samples.max(1));
        }
    }
    if let Some(dsv) = dsv
        && dsv.view != VK_NULL_HANDLE
    {
        targets.depth = dsv.format;
        targets.samples = dsv.native.map_or(1, |n| n.samples.max(1));
        if backend::vk_format_aspect(dsv.format) & VK_IMAGE_ASPECT_STENCIL_BIT != 0 {
            targets.stencil = dsv.format;
        }
    }
    targets
}

fn begin_rendering(cmd: VkCommandBuffer, rtvs: &[Option<BoundAttachment>], dsv: Option<BoundAttachment>) {
    let Some(vk) = backend::get() else {
        return;
    };
    let Some(begin_fn) = vk.fns.cmd_begin_rendering else {
        return;
    };
    let (mut w, mut h, mut layers) = (u32::MAX, u32::MAX, u32::MAX);
    let mut colors = [CommandList::attachment_info(VK_NULL_HANDLE); 8];
    let color_count = rtvs.len().min(8);
    for (dst, att) in colors[..color_count].iter_mut().zip(rtvs) {
        if let Some(att) = att
            && att.view != VK_NULL_HANDLE
        {
            w = w.min(att.width);
            h = h.min(att.height);
            layers = layers.min(att.layer_count.max(1));
            dst.image_view = att.view;
        }
    }
    let mut depth = None;
    let mut stencil = None;
    if let Some(dsv) = dsv
        && dsv.view != VK_NULL_HANDLE
    {
        w = w.min(dsv.width);
        h = h.min(dsv.height);
        layers = layers.min(dsv.layer_count.max(1));
        depth = Some(CommandList::attachment_info(dsv.view));
        if backend::vk_format_aspect(dsv.format) & VK_IMAGE_ASPECT_STENCIL_BIT != 0 {
            stencil = depth;
        }
    }
    if w == u32::MAX {
        // No target: the pixel program only writes memory, so the viewport and scissor alone
        // bound the pixels. The area must not cut them (see `no_target_area`).
        (w, h) = vk.no_target_area();
        layers = 1;
    }
    let info = VkRenderingInfo {
        s_type: VK_STRUCTURE_TYPE_RENDERING_INFO,
        p_next: std::ptr::null(),
        flags: 0,
        render_area: VkRect2D {
            offset: VkOffset2D { x: 0, y: 0 },
            extent: VkExtent2D { width: w.max(1), height: h.max(1) },
        },
        layer_count: layers.max(1),
        view_mask: 0,
        color_attachment_count: color_count as u32,
        p_color_attachments: if color_count == 0 { std::ptr::null() } else { colors.as_ptr() },
        p_depth_attachment: depth.as_ref().map_or(std::ptr::null(), |d| d as *const _),
        p_stencil_attachment: stencil.as_ref().map_or(std::ptr::null(), |s| s as *const _),
    };
    unsafe { begin_fn(cmd, &info) };
}

fn bind_index(cmd: VkCommandBuffer, ib: BoundIndexBuffer) {
    let Some(vk) = backend::get() else {
        return;
    };
    crate::um::reach("an index buffer", ib.va, u64::from(ib.size));
    let info = VkBindIndexBuffer3Info {
        s_type: VK_STRUCTURE_TYPE_BIND_INDEX_BUFFER_3_INFO_KHR,
        p_next: std::ptr::null(),
        range: VkDeviceAddressRange {
            address: to_gpu_va(ib.va),
            size: u64::from(ib.size),
        },
        flags: backend::TITLE_ADDRESS,
        index_type: index_type(ib.format),
    };
    unsafe { (vk.fns.cmd_bind_index_buffer3)(cmd, &info) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TwinSame {
    cmd: VkCommandBuffer,
    twin: backend::VkImage,
    mip: u32,
    first_layer: u32,
    layer_count: u32,
}

impl TwinSame {
    fn of(cmd: VkCommandBuffer, att: &BoundAttachment) -> Option<Self> {
        let twin = att.twin.or(att.stencil_twin)?;
        att.native?;
        Some(Self { cmd, twin: twin.image, mip: att.mip, first_layer: att.first_layer, layer_count: att.layer_count })
    }
}

fn twin_sync_planes(has_depth: bool, has_stencil: bool, to_depth: bool, uav_mask: u8) -> (bool, bool, bool) {
    let copy_depth = has_depth && (!to_depth || (uav_mask & 1) != 0);
    let copy_stencil = has_stencil && (!to_depth || (uav_mask & 2) != 0);
    let copied_all = (copy_depth || copy_stencil)
        && (!has_depth || copy_depth)
        && (!has_stencil || copy_stencil);
    (copy_depth, copy_stencil, copied_all)
}

fn missing_twin_mip(mip: u32, depth_mips: u32, twins: [Option<u32>; 2]) -> Option<u32> {
    let mips = twins.into_iter().flatten().fold(depth_mips, u32::min);
    (mip >= mips).then_some(mips)
}

fn sync_twin(cmd: VkCommandBuffer, att: &BoundAttachment, to_depth: bool) -> bool {
    let Some(depth) = att.native else {
        return false;
    };
    if att.twin.is_none() && att.stencil_twin.is_none() {
        return false;
    }
    let uav_mask = if to_depth {
        textures::twin_uav_mask(att.va, depth.image)
    } else {
        0b11
    };
    let (copy_depth, copy_stencil, copied_all) =
        twin_sync_planes(att.twin.is_some(), att.stencil_twin.is_some(), to_depth, uav_mask);
    let depth_twin = att.twin.filter(|_| copy_depth);
    let stencil_twin = att.stencil_twin.filter(|_| copy_stencil);
    if depth_twin.is_none() && stencil_twin.is_none() {
        return false;
    }
    let twin_mips = [depth_twin, stencil_twin].map(|twin| twin.map(|image| image.mip_levels));
    if let Some(mips) = missing_twin_mip(att.mip, depth.mip_levels, twin_mips) {
        static SEEN: std::sync::Once = std::sync::Once::new();
        SEEN.call_once(|| tracing::warn!(mip = att.mip, mips, "depth twin copy outside image mip range (#948)"));
        return false;
    }
    let Some(vk) = backend::get() else {
        return false;
    };
    let layers = |aspect_mask| VkImageSubresourceLayers {
        aspect_mask,
        mip_level: att.mip,
        base_array_layer: att.first_layer,
        layer_count: att.layer_count.max(1),
    };
    let extent = VkExtent3D {
        width: (depth.width >> att.mip).max(1),
        height: (depth.height >> att.mip).max(1),
        depth: 1,
    };
    let sub_range = |aspect_mask| VkImageSubresourceRange {
        aspect_mask,
        base_mip_level: att.mip,
        level_count: 1,
        base_array_layer: att.first_layer,
        layer_count: att.layer_count.max(1),
    };
    let mut pre_imgs = [barriers::image_barrier(0, 0, 0, 0, 0, sub_range(0)); 2];
    let mut pre_len = 0usize;
    if to_depth {
        for twin in [depth_twin, stencil_twin].into_iter().flatten() {
            pre_imgs[pre_len] = barriers::image_barrier(
                backend::VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
                    | backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
                    | backend::VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                backend::VK_ACCESS_2_SHADER_WRITE_BIT | backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
                backend::VK_PIPELINE_STAGE_2_COPY_BIT,
                backend::VK_ACCESS_2_TRANSFER_READ_BIT,
                twin.image,
                sub_range(VK_IMAGE_ASPECT_COLOR_BIT),
            );
            pre_len += 1;
        }
    } else {
        let mut ds_aspect = 0u32;
        if depth_twin.is_some() {
            ds_aspect |= VK_IMAGE_ASPECT_DEPTH_BIT;
        }
        if stencil_twin.is_some() {
            ds_aspect |= VK_IMAGE_ASPECT_STENCIL_BIT;
        }
        pre_imgs[0] = barriers::image_barrier(
            backend::VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
                | backend::VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT,
            backend::VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COPY_BIT,
            backend::VK_ACCESS_2_TRANSFER_READ_BIT,
            depth.image,
            sub_range(ds_aspect),
        );
        pre_len = 1;
    }
    barriers::emit_images(cmd, &pre_imgs[..pre_len]);
    for (twin, ds_aspect) in [
        (depth_twin, VK_IMAGE_ASPECT_DEPTH_BIT),
        (stencil_twin, VK_IMAGE_ASPECT_STENCIL_BIT),
    ] {
        let Some(twin) = twin else {
            continue;
        };
        let (src, dst, src_aspect, dst_aspect) = if to_depth {
            (twin, depth, VK_IMAGE_ASPECT_COLOR_BIT, ds_aspect)
        } else {
            (depth, twin, ds_aspect, VK_IMAGE_ASPECT_COLOR_BIT)
        };
        let region = VkImageCopy {
            src_subresource: layers(src_aspect),
            src_offset: VkOffset3D::default(),
            dst_subresource: layers(dst_aspect),
            dst_offset: VkOffset3D::default(),
            extent,
        };
        let mark = marks::begin_internal(cmd, InternalSite::SyncTwin);
        unsafe {
            (vk.fns.cmd_copy_image)(cmd, src.image, VK_IMAGE_LAYOUT_GENERAL, dst.image, VK_IMAGE_LAYOUT_GENERAL, 1, &region);
        }
        marks::end(cmd, mark);
    }
    let mut post_imgs = [barriers::image_barrier(0, 0, 0, 0, 0, sub_range(0)); 2];
    let mut post_len = 0usize;
    if to_depth {
        let mut ds_aspect = 0u32;
        if depth_twin.is_some() {
            ds_aspect |= VK_IMAGE_ASPECT_DEPTH_BIT;
        }
        if stencil_twin.is_some() {
            ds_aspect |= VK_IMAGE_ASPECT_STENCIL_BIT;
        }
        post_imgs[0] = barriers::image_barrier(
            backend::VK_PIPELINE_STAGE_2_COPY_BIT,
            backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_EARLY_FRAGMENT_TESTS_BIT
                | backend::VK_PIPELINE_STAGE_2_LATE_FRAGMENT_TESTS_BIT,
            backend::VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_READ_BIT
                | backend::VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
            depth.image,
            sub_range(ds_aspect),
        );
        post_len = 1;
    } else {
        for twin in [depth_twin, stencil_twin].into_iter().flatten() {
            post_imgs[post_len] = barriers::image_barrier(
                backend::VK_PIPELINE_STAGE_2_COPY_BIT,
                backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
                backend::VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
                    | backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT
                    | backend::VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
                backend::VK_ACCESS_2_SHADER_READ_BIT
                    | backend::VK_ACCESS_2_SHADER_WRITE_BIT
                    | backend::VK_ACCESS_2_TRANSFER_READ_BIT
                    | backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
                twin.image,
                sub_range(VK_IMAGE_ASPECT_COLOR_BIT),
            );
            post_len += 1;
        }
    }
    barriers::emit_images(cmd, &post_imgs[..post_len]);
    copied_all
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BoundIndexBuffer {
    pub va: u64,
    pub size: u32,
    pub format: u32,
}

const LIST_UPLOAD_CHUNK: usize = 8 << 10;
const GRAPHICS_RESOLVED: usize = 32;
const COMPUTE_RESOLVED: usize = 16;
const UNRESOLVED: u8 = u8::MAX;
const USED_PAGE_SLOTS: usize = 16;

struct Held {
    bound: Arc<Bound>,
    id: BoundId,
    draw: Option<draw_state::DrawState>,
}

struct Slot<K> {
    pso: usize,
    key: K,
    held: Option<Held>,
}

struct Resolved<K, const N: usize> {
    slots: Box<[Slot<K>; N]>,
    newer: u64,
}

impl<K: Copy + PartialEq + Default, const N: usize> Resolved<K, N> {
    fn new() -> Self {
        const { assert!(N.is_power_of_two() && N <= 128) };
        Self { slots: Box::new(std::array::from_fn(|_| Slot { pso: 0, key: K::default(), held: None })), newer: 0 }
    }

    fn set_of(pso: usize) -> usize {
        ((pso as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as usize & (N - 1) & !1
    }

    fn held(&self, at: u8) -> Option<&Held> {
        self.slots.get(usize::from(at)).and_then(|slot| slot.held.as_ref())
    }

    fn key(&self, at: u8) -> Option<&K> {
        self.slots.get(usize::from(at)).filter(|slot| slot.held.is_some()).map(|slot| &slot.key)
    }

    fn used(&mut self, at: usize) {
        let bit = 1u64 << (at / 2);
        self.newer = if at & 1 == 0 { self.newer & !bit } else { self.newer | bit };
    }

    fn find(&mut self, pso: usize, key: &K) -> Option<u8> {
        let set = Self::set_of(pso);
        let at = (set..set + 2).find(|&at| {
            let slot = &self.slots[at];
            slot.held.is_some() && slot.pso == pso && slot.key == *key
        })?;
        self.used(at);
        Some(at as u8)
    }

    fn place(&mut self, pso: usize, key: K, held: Held, kept: &mut Vec<Arc<Bound>>) -> u8 {
        let set = Self::set_of(pso);
        let at = match (&self.slots[set].held, &self.slots[set + 1].held) {
            (None, _) => set,
            (_, None) => set + 1,
            _ if self.newer & (1u64 << (set / 2)) != 0 => set,
            _ => set + 1,
        };
        let slot = &mut self.slots[at];
        if let Some(old) = slot.held.replace(held) {
            kept.push(old.bound);
        }
        (slot.pso, slot.key) = (pso, key);
        self.used(at);
        at as u8
    }

    fn empty_into(&mut self, kept: &mut Vec<Arc<Bound>>) {
        kept.extend(self.slots.iter_mut().filter_map(|slot| slot.held.take()).map(|held| held.bound));
    }
}

const DYN_VIEWPORT: u16 = 1 << 0;
const DYN_SCISSOR: u16 = 1 << 1;
const DYN_TOPOLOGY: u16 = 1 << 2;
const DYN_CULL: u16 = 1 << 3;
const DYN_BLEND: u16 = 1 << 4;
const DYN_STENCIL: u16 = 1 << 5;
const DYN_DEPTH_BOUNDS: u16 = 1 << 6;
const DYN_DEPTH_BIAS: u16 = 1 << 7;
const DYN_DRAW: u16 = 1 << 8;
const DYN_ALL: u16 = u16::MAX;

struct BindPoint {
    pso: usize,
    serial: usize,
    bound: Option<BoundId>,
    /// The program of a merged object the last dispatch ran ([`super::objects::Bound::variant`]).
    variant: Option<u32>,
    resolved: u8,
    has_vertex: bool,
    cull: (u32, u32),
    depth_bounds: bool,
    depth_bias: (f32, f32, f32),
    root_obj: usize,
    root: Option<RootLayoutCopy>,
    layout_end: u8,
    param_bases: [u8; 64],
    flags: u32,
    spill_va: u64,
    spill_dirty: bool,
    given: u64,
    resolved_key: pipeline::Targets,
    resolved_counted: bool,
    draw: Option<draw_state::DrawState>,
    draw_for: (usize, pipeline::Targets),
}

impl Default for BindPoint {
    fn default() -> Self {
        Self {
            pso: 0,
            serial: 0,
            bound: None,
            variant: None,
            resolved: UNRESOLVED,
            resolved_key: pipeline::Targets::default(),
            resolved_counted: false,
            draw: None,
            draw_for: (0, pipeline::Targets::default()),
            has_vertex: false,
            cull: (0, 0),
            depth_bounds: false,
            depth_bias: (0.0, 0.0, 0.0),
            root_obj: 0,
            root: None,
            layout_end: u8::MAX,
            param_bases: [u8::MAX; 64],
            flags: 0,
            spill_va: 0,
            spill_dirty: false,
            given: 0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct AppliedDynamic {
    viewports: [VkViewport; 16],
    viewport_count: usize,
    scissors: [VkRect2D; 16],
    scissor_count: usize,
    topology: Option<u32>,
    cull: Option<(u32, u32)>,
    blend: Option<[u32; 4]>,
    stencil_front: Option<u32>,
    stencil_back: Option<u32>,
    depth_bounds_enable: Option<bool>,
    depth_bounds: Option<(u32, u32)>,
    bias: Option<(u32, u32, u32)>,
    draw: Option<draw_state::DrawState>,
    fixed: bool,
}

#[inline]
fn viewport_bits(v: VkViewport) -> [u32; 6] {
    [
        v.x.to_bits(),
        v.y.to_bits(),
        v.width.to_bits(),
        v.height.to_bits(),
        v.min_depth.to_bits(),
        v.max_depth.to_bits(),
    ]
}

#[inline]
fn viewports_eq(a: &[VkViewport], b: &[VkViewport]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(&x, &y)| viewport_bits(x) == viewport_bits(y))
}

#[inline]
fn rects_eq(a: &[VkRect2D], b: &[VkRect2D]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.offset.x == y.offset.x
                && x.offset.y == y.offset.y
                && x.extent.width == y.extent.width
                && x.extent.height == y.extent.height
        })
}

#[inline]
fn root_const_span_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_ROOT_CONST_SPAN").is_none_or(|v| v != "0"))
}

fn defer_fixed_replay_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_DEFER_FIXED_REPLAY").is_none_or(|v| v != "0"))
}

/// First/last differing dword of two equal-length spans, `None` when identical (B9).
fn const_span(old: &[u32], new: &[u32]) -> Option<(usize, usize)> {
    debug_assert_eq!(old.len(), new.len());
    let first = old.iter().zip(new).position(|(a, b)| a != b)?;
    let last = old.iter().zip(new).rposition(|(a, b)| a != b).unwrap_or(first);
    Some((first, last))
}

fn push_diff_range<const N: usize>(cmd_pushed: &[u32; 64], valid_bytes: u32, next: &[u32; N], bytes: u32) -> Option<(u32, u32)> {
    let n = ((bytes / 4) as usize).min(64);
    if n == 0 {
        return None;
    }
    let valid = ((valid_bytes / 4) as usize).min(n);
    let mut diff = if valid < n {
        let span_mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
        let valid_mask = if valid == 0 { 0 } else { (1u64 << valid) - 1 };
        span_mask & !valid_mask
    } else {
        0u64
    };
    let mut i = 0usize;
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2"))]
    {
        use std::arch::x86_64::{
            _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_loadu_si256, _mm256_movemask_ps,
        };
        while i + 8 <= valid {
            unsafe {
                let a = _mm256_loadu_si256(cmd_pushed.as_ptr().add(i).cast());
                let b = _mm256_loadu_si256(next.as_ptr().add(i).cast());
                let eq = _mm256_cmpeq_epi32(a, b);
                let eq_mask = _mm256_movemask_ps(_mm256_castsi256_ps(eq)) as u32;
                diff |= u64::from((!eq_mask) & 0xff) << i;
            }
            i += 8;
        }
    }
    while i < valid {
        if next[i] != cmd_pushed[i] {
            diff |= 1u64 << i;
        }
        i += 1;
    }
    if diff == 0 {
        None
    } else {
        Some((diff.trailing_zeros(), 63 - diff.leading_zeros()))
    }
}

const MESH_BATCH_SLOTS: usize = 16;
const MESH_INDIRECT_SLICE: u64 = 16 * 1024 * 1024;

/// Bytes reserved in the mesh-fallback output buffer for one queued draw.
///
/// Direct draws reserve exactly what their group count and actual per-group layout need
/// (plus the trailing sink group).  Indirect draws reserve a fixed, generous slice because
/// their group count is not known until the compute shader reads the title's arguments.
fn mesh_fallback_slice_bytes(group_bytes: u32, direct_groups: Option<[u32; 3]>, out_bytes: u64) -> Option<u64> {
    match direct_groups {
        Some([x, y, z]) => {
            let req = x.saturating_mul(y).saturating_mul(z);
            if req == 0 {
                return None;
            }
            let stride = u64::from(group_bytes.max(16));
            let need = (u64::from(req) + 1).saturating_mul(stride).next_multiple_of(256);
            Some(need.min(out_bytes))
        }
        None => Some(MESH_INDIRECT_SLICE.min(out_bytes)),
    }
}

struct PendingMeshDraw {
    bound: Arc<Bound>,
    pso_addr: usize,
    resolved_key: pipeline::Targets,
    cull: (u32, u32),
    depth_bounds: bool,
    depth_bias: (f32, f32, f32),
    draw_state: Option<draw_state::DrawState>,
    compute_shader: crate::vk::ffi::VkShaderEXT,
    vk_topo: u32,
    vertex_count: u32,
    groups_cap: u32,
    cs_pc: [u32; 64],
    vs_pc: [u32; 64],
    direct_groups: Option<[u32; 3]>,
    indirect_src: Option<u64>,
    indirect_dst: u64,
}

#[derive(Clone, Copy, Default)]
struct RootLayoutCopy {
    spill: u32,
    memory: bool,
}

#[repr(C)]
pub(crate) struct CommandList {
    // --- Exact Xbox ABI Header: put == limit == 0 forces out-of-line vtable calls ---
    object: Object,
    kind: u32,
    put: *mut u32,
    limit: *mut u32,
    limit_draw: *mut u32,
    limit_api: *mut u32,
    unbiased: *mut u32,
    reserved: [u32; 64],
    cpu: [u8; 4],
    graphics_headers: [u32; 128],
    compute_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    newer: [u32; 256],

    allocator: This,
    cmd: VkCommandBuffer,
    closed: bool,
    rendering: bool,
    twin_same: Option<TwinSame>,
    targets: pipeline::Targets,

    graphics: BindPoint,
    compute: BindPoint,
    graphics_layout: Option<Arc<RootLayout>>,
    compute_layout: Option<Arc<RootLayout>>,
    graphics_user: [u32; USER_DATA],
    compute_user: [u32; USER_DATA],
    descriptor_heaps: [u64; 2],
    cmd_pushed: [u32; 64],
    cmd_pushed_bytes: u32,
    cmd_pushed_pso: usize,
    mesh_rows: Option<MeshRows>,
    applied_dynamic: AppliedDynamic,
    dynamic_dirty: u16,
    upload_cur: [(usize, usize); 2],

    vertex_buffers: [[u32; 4]; VB_SLOTS],
    vertex_buffer_sizes: [u32; VB_SLOTS],
    vb_table_va: u64,
    vb_dirty: bool,
    index_buffer: BoundIndexBuffer,
    ib_dirty: bool,

    rtvs: [Option<BoundAttachment>; 8],
    rtv_count: usize,
    dsv: Option<BoundAttachment>,
    has_rtv: bool,
    targets_dirty_cleared: bool,
    /// Deferred `targets()` handles (B10): resolved by `flush_replay` at the first
    /// draw that needs them; compute-only lists never resolve them.
    pending_replay: bool,
    pending_rtvs: [u64; 8],
    pending_rtv_count: u8,
    pending_dsv: Option<u64>,

    viewports: [VkViewport; 16],
    viewport_count: usize,
    scissors: [VkRect2D; 16],
    scissor_count: usize,
    /// `None` while the title's topology is the console's rect list and the card has none.
    topology: Option<u32>,
    rect_stage: bool,
    blend_constants: [f32; 4],
    stencil_ref_front: u32,
    stencil_ref_back: u32,
    sample_mask: u64,
    pipeline_after_mask: bool,
    quad_hidden: u8,
    /// The mask `vkCmdSetQuadMaskPENGVIN` last gave `cmd`. It is set back to every sample only where `cmd`
    /// begins: ClearState and our own recordings into `cmd` leave the card's mask as it was.
    quad_on_card: u64,
    depth_bounds_min: f32,
    depth_bounds_max: f32,
    depth_bias: Option<(f32, f32, f32)>,

    draws_recorded: u64,
    dispatches_recorded: u64,
    calls: u32,
    pass: u64,
    recording: u64,
    queries: commands::Queries,
    predicate: commands::Predicate,
    restart: Option<bool>,
    kept: Vec<Arc<Bound>>,
    gates: Vec<(VkCommandBuffer, Option<Hold>)>,
    batch: Option<commands::Batch>,
    spare_records: Vec<commands::Recorded>,
    seg_work: bool,
    opened: Vec<(VkCommandBuffer, u64)>,
    barriers: u64,
    dirty_stages: barriers::DirtyStages,
    mesh_batch: Vec<PendingMeshDraw>,
    /// Bytes claimed in the current disjoint mesh-fallback output slices.
    mesh_batch_cursor: u64,
    used_pages: [u64; USED_PAGE_SLOTS],
    compute_resolved: Resolved<bool, COMPUTE_RESOLVED>,
    graphics_resolved: Resolved<pipeline::Targets, GRAPHICS_RESOLVED>,
    readback: ReadbackListState,
    binds: Arc<super::last_binds::Binds>,
    /// Watermarks for the per-list counts flush: deltas past these go to the globals at close/reset/drop.
    draws_flushed: u64,
    dispatches_flushed: u64,
    /// Set by every helper that records commands into `cmd`; false means the buffer was begun and ended empty.
    work_recorded: bool,
    bounds: crate::d3d12x::slot_map::FastMap<BoundId, Arc<Bound>>,
    graphics_pipe_cache: [(usize, pipeline::Targets, Option<Arc<Bound>>); PIPE_CACHE_SLOTS],
    compute_pipe_cache: [(usize, bool, Option<Arc<Bound>>); PIPE_CACHE_SLOTS],
}

const _: () = assert!(offset_of!(CommandList, put) == 0x18);
const _: () = assert!(offset_of!(CommandList, limit) == 0x20);
const _: () = assert!(offset_of!(CommandList, cpu) == 0x140);
const _: () = assert!(offset_of!(CommandList, graphics_headers) == 0x144);
const _: () = assert!(offset_of!(CommandList, compute_headers) == 0x344);
const _: () = assert!(offset_of!(CommandList, pipeline_shadow) == 0x544);

unsafe impl Send for CommandList {}

static SHADOW_DRAWS_SAVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn shadow_draws_saved() -> Option<u64> {
    (pengvin_probe::ON && super::SHADOW_BATCH.load(std::sync::atomic::Ordering::Relaxed))
        .then(|| SHADOW_DRAWS_SAVED.load(std::sync::atomic::Ordering::Relaxed))
}

struct MeshRows {
    vk: &'static backend::VkBackend,
    address: u64,
    grid: Option<commands::MeshGrid>,
    resolved: u8,
    serial: usize,
    count: u32,
    tag: u32,
    words: [u32; 64],
}

fn staging<'a>(this: This) -> &'a mut CommandList {
    let list = unsafe { &mut *(this as *mut CommandList) };
    if pengvin_probe::ON {
        list.called();
    }
    list
}

fn list<'a>(this: This) -> &'a mut CommandList {
    if thin::enabled() && !thin::drain_suppressed() {
        thin::drain_ptr(this as *mut CommandList as usize);
    }
    let list = unsafe { &mut *(this as *mut CommandList) };
    if pengvin_probe::ON {
        list.called();
    }
    list
}

pub(crate) fn record_foreign<R>(this: This, f: impl FnOnce(VkCommandBuffer) -> R) -> Option<R> {
    if this.is_null() {
        return None;
    }
    let l = list(this);
    if l.cmd == 0 || l.closed {
        return None;
    }
    l.run_batch();
    l.end_rendering();
    crate::d3d12x::sync::memory_barrier(l.cmd);
    let out = f(l.cmd);
    crate::d3d12x::sync::memory_barrier(l.cmd);
    l.reset_cmd_vulkan_state();
    l.seg_work = true;
    l.work_recorded = true;
    Some(out)
}

pub(crate) fn recorded_cmd(this: This) -> Option<VkCommandBuffer> {
    if this.is_null() {
        return None;
    }
    let l = list(this);
    l.closed.then_some(l.cmd)
}

pub(crate) fn recorded_gates(this: This) -> Vec<(VkCommandBuffer, Option<Hold>)> {
    if this.is_null() {
        return Vec::new();
    }
    let l = list(this);
    if l.closed && !l.gates.is_empty() { l.gates.clone() } else { Vec::new() }
}

/// A closed list that recorded nothing into its command buffer (begun and immediately ended),
/// so submitting it would be pure overhead. Multi-signal by design: any recorded draws or
/// dispatches, barriers, segment/query/foreign work (`seg_work`), gated segments, or an
/// explicit recording-helper flag all mean the list is submitted exactly as before.
pub(crate) fn closed_untouched(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let l = list(this);
    l.closed
        && l.cmd != 0
        && !l.work_recorded
        && !l.seg_work
        && l.draws_recorded == 0
        && l.dispatches_recorded == 0
        && l.barriers == 0
        && l.gates.is_empty()
}

/// `D3d12GraphicsCommandList6_DispatchMesh` reports "ThreadGroupCountY and Z should be 1" and
/// emits a packet (0x4003d500, `xgs12_pc_xs+0xab700`) that carries x and the payload address only.
fn console_mesh_groups(x: u32, _y: u32, _z: u32) -> [u32; 3] {
    [x, 1, 1]
}

impl Drop for CommandList {
    fn drop(&mut self) {
        self.flush_draw_counts();
        // Free-without-close path (list_release to the last ref): tombstone
        // and unregister the thin stream and wait out any in-flight chunk
        // before abandon/free, so no worker touches this storage after free.
        // No-op when thin lists are disabled.
        thin::free_list(self as *mut CommandList as usize);
        self.abandon();
    }
}

impl CommandList {
    fn barrier_queue(&self) -> QueueKind {
        let kind = QueueKind::from_d3d12(self.kind).unwrap_or(QueueKind::Graphics);
        backend::get().map_or(kind, |vk| vk.barrier_queue_kind(kind))
    }
    fn abandon(&mut self) {
        for (cmd, turn) in std::mem::take(&mut self.opened) {
            crate::d3d12x::sync::abandoned(cmd, turn);
        }
    }

    pub(super) fn open(&mut self, cmd: VkCommandBuffer) {
        let turn = crate::d3d12x::sync::opened(cmd);
        self.opened.push((cmd, turn));
    }

    fn note_readback_image(&mut self, img: backend::VkImage) {
        if super::readback::has_targets() && super::readback::is_target(img) {
            self.readback.written(img);
        }
    }

    fn note_compute_uav_readbacks(&mut self) {
        let Some(layout) = self.compute_layout.as_deref() else {
            return;
        };
        self.readback.dispatch(
            layout,
            &self.compute_user,
            self.compute.given,
            crumbs::peek,
            super::readback::image_at_va,
            super::readback::image_for_uav_descriptor,
            super::readback::note_uav_range_cut,
        );
    }

    fn record_readbacks(&mut self) {
        self.record_readbacks_with(
            super::readback::has_targets,
            super::readback::uav_targets,
            |cmd, values| {
                if let Some(vk) = backend::get() {
                    super::readback::record_values_for_cmd(vk, cmd, values);
                }
            },
            |cmd, marked| {
                if let Some(vk) = backend::get() {
                    super::readback::record_copies_marked_for_cmd(vk, cmd, marked);
                }
            },
        );
    }

    fn record_readbacks_with(
        &mut self,
        has_targets: impl FnOnce() -> bool,
        uav_targets: impl FnOnce() -> Vec<backend::VkImage>,
        record_values: impl FnOnce(VkCommandBuffer, &[(u64, u64)]),
        record_copies: impl FnOnce(VkCommandBuffer, &[(backend::VkImage, bool)]),
    ) {
        if self.cmd != 0 && !self.readback.values.is_empty() {
            record_values(self.cmd, &self.readback.values);
        }
        self.readback.values.clear();
        if self.cmd == 0 || !has_targets() {
            self.readback.clear();
            return;
        }
        let marked = self.readback.finish(uav_targets);
        if !marked.is_empty() {
            record_copies(self.cmd, &marked);
        }
        debug_assert!(self.readback.is_empty());
    }

    /// Flushes this recording session's per-list draw/dispatch deltas into the global counters.
    /// In legacy mode (`PENGVIN_PER_LIST_COUNTS=0`) draws already counted themselves one by one,
    /// so this only keeps the watermarks caught up. Called at close, at reset (before the counts
    /// are zeroed, covering reset-without-close), and at drop.
    fn flush_draw_counts(&mut self) {
        if crate::d3d12x::per_list_counts() {
            crate::d3d12x::add_draws(self.draws_recorded.saturating_sub(self.draws_flushed));
            crate::d3d12x::add_dispatches(self.dispatches_recorded.saturating_sub(self.dispatches_flushed));
        }
        self.draws_flushed = self.draws_recorded;
        self.dispatches_flushed = self.dispatches_recorded;
    }

    fn reset_state(&mut self, alloc: This, initial_pso: This) {
        self.flush_draw_counts();
        // Belt and braces beside the reset extern's list() drain: no thin
        // snapshot for the old recording may survive into the new one.
        thin::drain(self);
        self.abandon();
        self.gates.clear();
        self.readback.clear();
        self.batch = None;
        self.mesh_batch_cursor = 0;
        self.spare_records.clear();
        self.allocator = alloc;
        self.upload_cur = [(0, 0); 2];
        self.used_pages = [0; USED_PAGE_SLOTS];
        self.compute_resolved.empty_into(&mut self.kept);
        self.graphics_resolved.empty_into(&mut self.kept);
        self.kept.clear();
        self.put = std::ptr::null_mut();
        self.limit = std::ptr::null_mut();
        self.limit_draw = std::ptr::null_mut();
        self.limit_api = std::ptr::null_mut();
        self.unbiased = std::ptr::null_mut();
        self.closed = false;
        self.rendering = false;
        self.twin_same = None;
        self.targets = pipeline::Targets::default();
        self.reset_api_state();
        self.reset_cmd_vulkan_state();
        self.draws_recorded = 0;
        self.dispatches_recorded = 0;
        self.draws_flushed = 0;
        self.dispatches_flushed = 0;
        self.bounds.clear();
        self.seg_work = false;
        self.barriers = 0;
        self.work_recorded = false;
        self.reset_commands();
        if self.kind == 1 {
            warn_once!("bundle command lists are not supported: their commands are not recorded");
            self.cmd = 0;
            return;
        }
        self.cmd = allocator(alloc).map_or(0, |a| a.acquire_cmd());
        if self.cmd != 0
            && let Some(vk) = backend::get()
        {
            self.calls = 0;
            self.recording = pengvin_probe::id();
            vk.begin_command_buffer_for(self.cmd, self.owner());
            self.quad_on_card = sample_mask::ALL;
            self.open(self.cmd);
        }
        if !initial_pso.is_null() {
            self.set_pipeline(initial_pso);
        }
    }

    fn owner(&self) -> u64 {
        self.recording
    }

    #[inline]
    fn called(&mut self) {
        if self.closed || self.cmd == 0 {
            return;
        }
        self.calls = self.calls.wrapping_add(1);
        crate::vk::probe::tag(self.cmd, self.calls);
    }

    fn pass_begins(&mut self) {
        if !pengvin_probe::attached() {
            return;
        }
        let (mut width, mut height, mut colors) = (u32::MAX, u32::MAX, 0u64);
        for (at, rtv) in self.rtvs[..self.rtv_count].iter().enumerate() {
            if let Some(rtv) = rtv.filter(|rtv| rtv.view != VK_NULL_HANDLE) {
                (width, height) = (width.min(rtv.width), height.min(rtv.height));
                colors |= u64::from(rtv.dxgi_format as u8) << (8 * at.min(7));
            }
        }
        let depth = self.dsv.filter(|dsv| dsv.view != VK_NULL_HANDLE).map_or(0, |dsv| {
            (width, height) = (width.min(dsv.width), height.min(dsv.height));
            dsv.dxgi_format
        });
        if width == u32::MAX {
            (width, height) = (0, 0);
        }
        let id = pengvin_probe::id();
        self.pass = id;
        let list = crate::vk::probe::list_of(self.cmd);
        pengvin_probe::emit!(Pass { id, list, first: self.calls, width, height, colors, depth });
    }

    fn pass_ends(&mut self) {
        let pass = std::mem::take(&mut self.pass);
        if pass != 0 {
            pengvin_probe::emit!(PassEnd { pass, end: self.calls });
        }
    }

    fn reset_api_state(&mut self) {
        self.graphics = BindPoint::default();
        self.compute = BindPoint::default();
        self.graphics_layout = None;
        self.compute_layout = None;
        self.graphics_user = [0; USER_DATA];
        self.compute_user = [0; USER_DATA];
        self.descriptor_heaps = [0; 2];
        self.cmd_pushed_pso = 0;
        self.dynamic_dirty = DYN_ALL;
        self.vertex_buffers = [[0; 4]; VB_SLOTS];
        self.vertex_buffer_sizes = [0; VB_SLOTS];
        self.vb_table_va = 0;
        self.vb_dirty = true;
        self.index_buffer = BoundIndexBuffer::default();
        self.ib_dirty = true;
        self.rtvs = [None; 8];
        self.rtv_count = 0;
        self.dsv = None;
        self.has_rtv = false;
        self.targets_dirty_cleared = false;
        self.targets = pipeline::Targets::default();
        self.pending_replay = false;
        self.pending_rtvs = [0; 8];
        self.pending_rtv_count = 0;
        self.pending_dsv = None;
        self.viewport_count = 0;
        self.scissor_count = 0;
        self.topology = Some(backend::VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST);
        self.rect_stage = false;
        self.blend_constants = [1.0; 4];
        self.stencil_ref_front = 0;
        self.stencil_ref_back = 0;
        self.sample_mask = sample_mask::ALL;
        self.pipeline_after_mask = false;
        self.quad_hidden = 0;
        self.depth_bounds_min = 0.0;
        self.depth_bounds_max = 1.0;
        self.depth_bias = None;
        self.restart = None;
    }

    #[inline]
    fn mark_used_page64(&mut self, va: u64) {
        if va == 0 {
            return;
        }
        let page = va >> 16;
        let slot = ((page ^ (page >> 4)) as usize) & (USED_PAGE_SLOTS - 1);
        if self.used_pages[slot] != page {
            self.used_pages[slot] = page;
            crate::um::used("a page a recorded call names", va, 1);
        }
    }

    #[inline]
    fn mark_used_range(&mut self, va: u64, len: u64) {
        if va == 0 {
            return;
        }
        let end = va.saturating_add(len.max(1) - 1);
        if (va >> 16) == (end >> 16) {
            self.mark_used_page64(va);
        } else {
            crate::um::used("a range a recorded call names", va, len);
        }
    }

    fn alloc_list_upload(&mut self, writer: Writer, bytes: usize, align: usize) -> u64 {
        let cur = &mut self.upload_cur[writer as usize];
        let align = align.max(16).next_power_of_two();
        let size = bytes.max(16);
        if cur.0 != 0 {
            let at = cur.0.next_multiple_of(align);
            if at.checked_add(size).is_some_and(|e| e <= cur.1) {
                cur.0 = at + size;
                return at as u64;
            }
        }
        if size <= LIST_UPLOAD_CHUNK / 2
            && align <= 256
            && let Some(a) = allocator(self.allocator)
            && let Some(base) = a.bump(writer, LIST_UPLOAD_CHUNK, 256)
        {
            let base = base as usize;
            let at = base.next_multiple_of(align);
            *cur = (at + size, base + LIST_UPLOAD_CHUNK);
            return at as u64;
        }
        allocator(self.allocator).and_then(|a| a.bump(writer, bytes, align)).unwrap_or(0)
    }

    fn transient(&mut self, bytes: usize) -> u64 {
        self.alloc_list_upload(Writer::Cpu, bytes, 256)
    }

    fn gpu_output(&mut self, bytes: usize) -> u64 {
        self.alloc_list_upload(Writer::Gpu, bytes, 256)
    }

    pub(crate) fn end_rendering(&mut self) {
        self.leave_pass(true);
    }

    pub(crate) fn pause_rendering(&mut self) {
        self.leave_pass(false);
    }

    fn leave_pass(&mut self, work: bool) {
        thin::drain(self);
        if !self.mesh_batch.is_empty() {
            self.flush_mesh_batch();
        }
        self.seg_work = true;
        if self.rendering {
            self.close_pass();
        }
        if work {
            self.twin_same = None;
        }
    }

    fn twin_to(&mut self, att: &BoundAttachment, to_depth: bool) {
        self.work_recorded = true;
        let same = TwinSame::of(self.cmd, att);
        if same.is_some() && same == self.twin_same {
            return;
        }
        let copied = sync_twin(self.cmd, att, to_depth);
        if copied {
            self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
        }
        if copied {
            self.twin_same = same;
        } else if !to_depth {
            self.twin_same = None;
        }
    }

    fn close_pass(&mut self) {
        if self.cmd != 0
            && let Some(vk) = backend::get()
            && let Some(end_fn) = vk.fns.cmd_end_rendering
        {
            self.leave_rendering();
            unsafe { end_fn(self.cmd) };
            self.pass_ends();
            self.rendering = false;
            self.flush_pending_clocks(vk);
            if let Some(dsv) = self.dsv {
                self.twin_to(&dsv, false);
            }
            self.packed4_to(false);
        }
        self.rendering = false;
    }

    fn packed4_to(&mut self, to_proxy: bool) {
        let mut bound = false;
        for att in self.rtvs[..self.rtv_count].iter().flatten() {
            if att.view != VK_NULL_HANDLE {
                bound |= commands::sync_packed4(self.cmd, att, to_proxy);
            }
        }
        if bound {
            self.compute_clobbered();
            self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
        }
    }

    fn attachment_info(view: VkImageView) -> VkRenderingAttachmentInfo {
        VkRenderingAttachmentInfo {
            s_type: VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
            p_next: std::ptr::null(),
            image_view: view,
            image_layout: VK_IMAGE_LAYOUT_GENERAL,
            resolve_mode: 0,
            resolve_image_view: VK_NULL_HANDLE,
            resolve_image_layout: 0,
            load_op: VK_ATTACHMENT_LOAD_OP_LOAD,
            store_op: VK_ATTACHMENT_STORE_OP_STORE,
            clear_value: VkClearValue::default(),
        }
    }

    /// Resolves deferred `targets()` handles into `rtvs`/`dsv`/`targets` (B10).
    /// Draws call this before reading attachment state; compute-only lists never do,
    /// so their attachment resolution is skipped entirely.
    fn flush_replay(&mut self) {
        if !self.pending_replay {
            return;
        }
        self.pending_replay = false;
        debug_assert!(!self.rendering, "pending targets while rendering");
        self.rtvs = [None; 8];
        let n = usize::from(self.pending_rtv_count).min(8);
        self.rtv_count = n;
        let mut has_rtv = false;
        for k in 0..n {
            let att = bound_attachment(self.pending_rtvs[k], false);
            has_rtv |= att.is_some();
            self.rtvs[k] = att;
        }
        self.has_rtv = has_rtv;
        self.dsv = self.pending_dsv.and_then(|h| bound_attachment(h, true));
        let next_targets = rendering_targets(&self.rtvs[..self.rtv_count], self.dsv);
        if self.targets != next_targets {
            self.targets = next_targets;
            self.graphics.resolved = UNRESOLVED;
        }
        self.targets_dirty_cleared = false;
    }

    pub(crate) fn ensure_rendering(&mut self) {
        if self.rendering || self.cmd == 0 {
            return;
        }
        self.flush_replay();
        self.seg_work = true;
        if backend::get().and_then(|vk| vk.fns.cmd_begin_rendering).is_none() {
            return;
        }
        mark_rendered_inner(&self.rtvs[..self.rtv_count], self.dsv, !self.targets_dirty_cleared);
        if super::readback::has_targets() {
            for i in 0..self.rtv_count {
                if let Some(att) = self.rtvs[i]
                    && att.view != VK_NULL_HANDLE
                    && let Some(n) = att.native
                {
                    self.note_readback_image(n.image);
                }
            }
        }
        self.targets_dirty_cleared = true;
        if let Some(dsv) = self.dsv
            && dsv.view != VK_NULL_HANDLE
        {
            self.twin_to(&dsv, true);
        }
        self.before_rendering();
        // After predication closes: a false predicate must not skip the unpack's kernel (#573).
        self.packed4_to(true);
        self.pass_begins();
        begin_rendering(self.cmd, &self.rtvs[..self.rtv_count], self.dsv);
        self.rendering = true;
        if self.targets.stencil != 0 {
            self.dynamic_dirty |= DYN_STENCIL;
        }
        if self.targets.depth != 0 {
            self.dynamic_dirty |= DYN_DEPTH_BOUNDS;
        }
        self.entered_rendering();
    }

    pub(super) fn reset_cmd_vulkan_state(&mut self) {
        self.graphics.bound = None;
        self.compute.bound = None;
        self.cmd_pushed_bytes = 0;
        self.cmd_pushed_pso = 0;
        self.applied_dynamic = AppliedDynamic::default();
        self.dynamic_dirty = DYN_ALL;
        self.restart = None;
        self.ib_dirty = true;
        self.dirty_stages = barriers::DirtyStages::ALL;
        self.queries.reset_clock_pool();
    }

    #[inline]
    fn sync_dynamic_state(&mut self, vk: &backend::VkBackend, mesh: bool) {
        if self.dynamic_dirty == 0 {
            return;
        }
        let deferred = self.deferred_dynamic(mesh);
        let active = self.dynamic_dirty & !deferred;
        if active != 0 || !self.applied_dynamic.fixed {
            self.apply_dynamic_state(vk, active);
            self.dynamic_dirty &= deferred;
        }
    }

    fn deferred_dynamic(&self, mesh: bool) -> u16 {
        (u16::from(mesh) * DYN_TOPOLOGY)
            | (u16::from(self.targets.stencil == 0) * DYN_STENCIL)
            | (u16::from(self.targets.depth == 0) * DYN_DEPTH_BOUNDS)
    }

    fn apply_dynamic_state(&mut self, vk: &backend::VkBackend, dirty: u16) {
        let a = &mut self.applied_dynamic;
        if !a.fixed {
            draw_state::set_fixed_state(self.cmd);
            a.fixed = true;
        }
        unsafe {
            if dirty & DYN_VIEWPORT != 0 {
                let vn = self.viewport_count;
                if vn > 0
                    && (a.viewport_count != vn || !viewports_eq(&a.viewports[..vn], &self.viewports[..vn]))
                    && let Some(f) = vk.fns.cmd_set_viewport_with_count
                {
                    f(self.cmd, vn as u32, self.viewports.as_ptr());
                    a.viewports[..vn].copy_from_slice(&self.viewports[..vn]);
                    a.viewport_count = vn;
                }
            }
            if dirty & DYN_SCISSOR != 0 {
                let sn = self.scissor_count;
                if sn > 0
                    && (a.scissor_count != sn || !rects_eq(&a.scissors[..sn], &self.scissors[..sn]))
                    && let Some(f) = vk.fns.cmd_set_scissor_with_count
                {
                    f(self.cmd, sn as u32, self.scissors.as_ptr());
                    a.scissors[..sn].copy_from_slice(&self.scissors[..sn]);
                    a.scissor_count = sn;
                }
            }
            if dirty & DYN_TOPOLOGY != 0
                && let Some(topology) = self.topology
                && a.topology != Some(topology)
                && let Some(f) = vk.fns.cmd_set_primitive_topology
            {
                f(self.cmd, topology);
                a.topology = Some(topology);
            }
            if dirty & DYN_CULL != 0 {
                let cull = self.graphics.cull;
                if a.cull != Some(cull) {
                    (vk.fns.cmd_set_cull_mode)(self.cmd, cull.0);
                    (vk.fns.cmd_set_front_face)(self.cmd, cull.1);
                    a.cull = Some(cull);
                }
            }
            if dirty & DYN_BLEND != 0 {
                let blend = self.blend_constants.map(f32::to_bits);
                if a.blend != Some(blend) {
                    (vk.fns.cmd_set_blend_constants)(self.cmd, &self.blend_constants);
                    a.blend = Some(blend);
                }
            }
            if dirty & DYN_STENCIL != 0 {
                let front_diff = a.stencil_front != Some(self.stencil_ref_front);
                let back_diff = a.stencil_back != Some(self.stencil_ref_back);
                if front_diff && back_diff && self.stencil_ref_front == self.stencil_ref_back {
                    (vk.fns.cmd_set_stencil_reference)(
                        self.cmd,
                        VK_STENCIL_FACE_FRONT_BIT | VK_STENCIL_FACE_BACK_BIT,
                        self.stencil_ref_front,
                    );
                    a.stencil_front = Some(self.stencil_ref_front);
                    a.stencil_back = Some(self.stencil_ref_back);
                } else {
                    if front_diff {
                        (vk.fns.cmd_set_stencil_reference)(self.cmd, VK_STENCIL_FACE_FRONT_BIT, self.stencil_ref_front);
                        a.stencil_front = Some(self.stencil_ref_front);
                    }
                    if back_diff {
                        (vk.fns.cmd_set_stencil_reference)(self.cmd, VK_STENCIL_FACE_BACK_BIT, self.stencil_ref_back);
                        a.stencil_back = Some(self.stencil_ref_back);
                    }
                }
            }
            if dirty & DYN_DEPTH_BOUNDS != 0 {
                let depth_bounds = self.graphics.depth_bounds;
                if a.depth_bounds_enable != Some(depth_bounds)
                    && let Some(f) = vk.fns.cmd_set_depth_bounds_test_enable
                {
                    f(self.cmd, u32::from(depth_bounds));
                    a.depth_bounds_enable = Some(depth_bounds);
                }
                let bounds = (self.depth_bounds_min.to_bits(), self.depth_bounds_max.to_bits());
                if a.depth_bounds != Some(bounds) {
                    (vk.fns.cmd_set_depth_bounds)(self.cmd, self.depth_bounds_min, self.depth_bounds_max);
                    a.depth_bounds = Some(bounds);
                }
            }
            if dirty & DYN_DEPTH_BIAS != 0 {
                let bias = self.depth_bias.unwrap_or(self.graphics.depth_bias);
                let bias_bits = (bias.0.to_bits(), bias.1.to_bits(), bias.2.to_bits());
                if a.bias != Some(bias_bits) {
                    (vk.fns.cmd_set_depth_bias)(self.cmd, bias.0, bias.1, bias.2);
                    a.bias = Some(bias_bits);
                }
            }
            if dirty & DYN_DRAW != 0
                && let Some(draw) = self.graphics_resolved.held(self.graphics.resolved).and_then(|held| held.draw.as_ref())
            {
                draw.apply(self.cmd, &mut a.draw);
            }
        }
    }

    pub(crate) fn set_pipeline(&mut self, pso_ptr: This) {
        let Some(pso) = pipeline::inspect(pso_ptr) else {
            warn_once!("a pipeline state the device did not create was set: draws and dispatches are skipped until a valid one is set");
            for point in [&mut self.graphics, &mut self.compute] {
                point.pso = 0;
                point.resolved = UNRESOLVED;
            }
            self.cmd_pushed_pso = 0;
            return;
        };
        let point = if pso.compute { &mut self.compute } else { &mut self.graphics };
        let changed = point.pso != pso_ptr as usize || point.serial != pso.serial;
        if changed {
            point.pso = pso_ptr as usize;
            point.serial = pso.serial;
            point.resolved = UNRESOLVED;
            if !pso.compute {
                point.has_vertex = !pso.mesh && pso.users.iter().any(|u| u.kind == pipeline::StageKind::Vertex);
                point.cull = pso.cull_and_front_face();
                point.depth_bounds = pso.depth_bounds;
                point.depth_bias = pso.depth_bias;
            }
            self.cmd_pushed_pso = 0;
        }
        if !pso.compute {
            if self.depth_bias.take().is_some() {
                self.dynamic_dirty |= DYN_DEPTH_BIAS;
            }
            if changed {
                self.dynamic_dirty |= DYN_CULL | DYN_DEPTH_BOUNDS | DYN_DEPTH_BIAS;
            }
            self.pipeline_after_mask = true;
        }
    }

    fn set_root_signature(&mut self, graphics: bool, root_obj: This) {
        let point = if graphics { &mut self.graphics } else { &mut self.compute };
        if !root_obj.is_null() && point.root_obj == root_obj as usize {
            return;
        }
        let (layout, flags) = crate::root::cached_layout(root_obj, !graphics);
        let limit = spill_start(graphics);
        let point = if graphics { &mut self.graphics } else { &mut self.compute };
        point.root_obj = root_obj as usize;
        point.root = layout.as_ref().map(|l| RootLayoutCopy {
            spill: l.spill_dwords,
            memory: l.memory,
        });
        point.param_bases.fill(u8::MAX);
        if let Some(l) = &layout {
            point.layout_end = l.end.min(u8::MAX as u32) as u8;
            for (idx, slot) in l.params.iter().enumerate().take(64) {
                let base = match slot.location {
                    RootLocation::UserSgpr(at) => at as usize,
                    RootLocation::Spill(at) => limit + at as usize,
                };
                if base < USER_DATA {
                    point.param_bases[idx] = base as u8;
                }
            }
        } else {
            point.layout_end = u8::MAX;
        }
        point.flags = flags;
        point.spill_dirty = true;
        point.given = 0;
        self.cmd_pushed_pso = 0;
        if graphics {
            self.graphics_layout = layout;
        } else {
            self.compute_layout = layout;
        }
    }

    #[inline]
    fn root_param_base(&self, graphics: bool, param_idx: u32) -> Option<usize> {
        let point = if graphics { &self.graphics } else { &self.compute };
        if let Some(&base) = point.param_bases.get(param_idx as usize) {
            return (base != u8::MAX).then_some(base as usize);
        }
        let layout = if graphics { &self.graphics_layout } else { &self.compute_layout };
        let slot = layout.as_ref()?.params.get(param_idx as usize)?;
        let limit = spill_start(graphics);
        Some(match slot.location {
            RootLocation::UserSgpr(at) => at as usize,
            RootLocation::Spill(at) => limit + at as usize,
        })
    }

    #[inline]
    fn set_root_u32(&mut self, graphics: bool, param_idx: u32, dest_offset: u32, value: u32) {
        let Some(base) = self.root_param_base(graphics, param_idx) else {
            return;
        };
        let start = base + dest_offset as usize;
        if start >= USER_DATA {
            let point = if graphics { &mut self.graphics } else { &mut self.compute };
            point.given |= 1u64.checked_shl(param_idx).unwrap_or(0);
            return;
        }
        let data = if graphics { &mut self.graphics_user } else { &mut self.compute_user };
        let changed = data[start] != value;
        if changed {
            data[start] = value;
            self.cmd_pushed_pso = 0;
        }
        let dirty_from = crate::d3d12x::COMPUTE_USER_LIMIT as usize;
        let point = if graphics { &mut self.graphics } else { &mut self.compute };
        point.given |= 1u64.checked_shl(param_idx).unwrap_or(0);
        if changed && start >= dirty_from {
            point.spill_dirty = true;
        }
    }

    pub(crate) fn set_root_constants(&mut self, graphics: bool, param_idx: u32, dest_offset: u32, values: &[u32]) {
        let Some(base) = self.root_param_base(graphics, param_idx) else {
            return;
        };
        let start = base + dest_offset as usize;
        let data = if graphics { &mut self.graphics_user } else { &mut self.compute_user };
        let n = values.len().min(USER_DATA.saturating_sub(start));
        let span = if root_const_span_on() {
            const_span(&data[start..start + n], &values[..n])
        } else if n > 0 && data[start..start + n] != values[..n] {
            Some((0, n - 1))
        } else {
            None
        };
        if let Some((lo, hi)) = span {
            data[start + lo..=start + hi].copy_from_slice(&values[lo..=hi]);
            self.cmd_pushed_pso = 0;
        }
        let dirty_from = crate::d3d12x::COMPUTE_USER_LIMIT as usize;
        let point = if graphics { &mut self.graphics } else { &mut self.compute };
        point.given |= 1u64.checked_shl(param_idx).unwrap_or(0);
        if span.is_some_and(|(_, hi)| start + hi + 1 > dirty_from) {
            point.spill_dirty = true;
        }
    }

    pub(crate) fn set_root_descriptor(&mut self, graphics: bool, param_idx: u32, gpu_va: u64) {
        let Some(base) = self.root_param_base(graphics, param_idx) else {
            self.mark_used_page64(gpu_va);
            return;
        };
        let lo = gpu_va as u32;
        let hi = (gpu_va >> 32) as u32;
        let data = if graphics { &mut self.graphics_user } else { &mut self.compute_user };
        let changed = if base + 1 < USER_DATA {
            let diff = data[base] != lo || data[base + 1] != hi;
            if diff {
                data[base] = lo;
                data[base + 1] = hi;
                self.cmd_pushed_pso = 0;
            }
            diff
        } else if base < USER_DATA {
            let diff = data[base] != lo;
            if diff {
                data[base] = lo;
                self.cmd_pushed_pso = 0;
            }
            diff
        } else {
            false
        };
        let dirty_from = crate::d3d12x::COMPUTE_USER_LIMIT as usize;
        let point = if graphics { &mut self.graphics } else { &mut self.compute };
        point.given |= 1u64.checked_shl(param_idx).unwrap_or(0);
        if changed {
            if base + 2 > dirty_from {
                point.spill_dirty = true;
            }
            self.mark_used_page64(gpu_va);
        }
    }

    /// A descriptor table is the 32-bit address of its first descriptor: the console keeps its
    /// heaps in the low 4 GiB (`heap::HEAP_ARENA`).
    pub(crate) fn set_root_table(&mut self, graphics: bool, param_idx: u32, table_va: u64) {
        self.set_root_u32(graphics, param_idx, 0, table_va as u32);
    }

    pub(crate) fn set_vertex_buffer_single(&mut self, slot: u32, va: u64, size: u32, stride: u32) {
        let Some(entry) = self.vertex_buffers.get_mut(slot as usize) else {
            return;
        };
        let encoded = super::descriptors::encode_vertex_buffer_vsharp(va, size, stride);
        let new_size = if va != 0 { size } else { 0 };
        if *entry == encoded && self.vertex_buffer_sizes[slot as usize] == new_size {
            return;
        }
        *entry = encoded;
        self.vertex_buffer_sizes[slot as usize] = new_size;
        self.vb_dirty = true;
        self.mark_used_range(va, u64::from(size));
    }

    pub(crate) fn set_index_buffer_raw(&mut self, va: u64, size: u32, format: u32) {
        let next = BoundIndexBuffer { va, size, format };
        if self.index_buffer == next {
            return;
        }
        self.index_buffer = next;
        self.ib_dirty = true;
        self.mark_used_range(va, u64::from(size));
    }

    fn stage_vertex_table(&mut self) -> bool {
        if !self.vb_dirty && self.vb_table_va != 0 {
            return true;
        }
        let va = self.transient(VB_SLOTS * 20);
        if va == 0 {
            warn_once!("a draw could not stage its vertex buffer table and is skipped");
            return false;
        }
        unsafe {
            let out = va as *mut [u32; 4];
            std::ptr::copy_nonoverlapping(self.vertex_buffers.as_ptr(), out, VB_SLOTS);
            std::ptr::copy_nonoverlapping(self.vertex_buffer_sizes.as_ptr(), out.add(VB_SLOTS).cast::<u32>(), VB_SLOTS);
        }
        if self.vb_table_va != va {
            self.vb_table_va = va;
            self.cmd_pushed_pso = 0;
        }
        self.vb_dirty = false;
        true
    }

    fn fill_stage_file(&mut self, f: &mut [u32], user: pipeline::StageUser, graphics: bool) {
        let n = usize::from(user.sgprs).min(32);
        let data = if graphics { &self.graphics_user } else { &self.compute_user };
        f[..n].copy_from_slice(&data[..n]);
        let point = if graphics { &self.graphics } else { &self.compute };
        let (flags, root, layout_end, spills) = (point.flags, point.root, point.layout_end, spilled(point));
        match user.kind {
            pipeline::StageKind::Vertex => {
                f[0] = self.vb_table_va as u32;
                f[1] = (self.vb_table_va >> 32) as u32;
                f[2] = 0;
            }
            pipeline::StageKind::Pixel | pipeline::StageKind::Compute | pipeline::StageKind::Mesh => {
                if spills {
                    let va = self.spill_table(graphics);
                    f[0] = va as u32;
                    f[1] = (va >> 32) as u32;
                }
            }
            pipeline::StageKind::Geometry | pipeline::StageKind::Amplification => {}
        }
        let views = flags & 0x400 != 0;
        let samplers = flags & 0x800 != 0;
        let memory = root.is_some_and(|r| r.memory);
        let mut at = if layout_end != u8::MAX {
            layout_end as usize
        } else {
            n.saturating_sub(usize::from(views) + usize::from(samplers))
        };
        if !memory {
            for (indexed, heap) in [(views, self.descriptor_heaps[0]), (samplers, self.descriptor_heaps[1])] {
                if indexed {
                    if let Some(word) = f.get_mut(at) {
                        *word = heap as u32;
                    }
                    at += 1;
                }
            }
        }
    }

    fn spill_table(&mut self, graphics: bool) -> u64 {
        let point = if graphics { &self.graphics } else { &self.compute };
        if !point.spill_dirty && point.spill_va != 0 {
            return point.spill_va;
        }
        let (root, flags) = (point.root, point.flags);
        let start = spill_start(graphics);
        let lead = if graphics { AMPLIFICATION_LEAD } else { 0 };
        let dwords = (root.map_or(0, |r| r.spill) as usize).min(USER_DATA - start);
        let mut heaps = [0u32; 2];
        let mut n = 0;
        if root.is_some_and(|r| r.memory) {
            for (bit, heap) in [(0x400, self.descriptor_heaps[0]), (0x800, self.descriptor_heaps[1])] {
                if flags & bit != 0 {
                    heaps[n] = heap as u32;
                    n += 1;
                }
            }
        }
        let base = self.transient((lead + dwords + n).max(1) * 4);
        let va = if base != 0 { base + 4 * lead as u64 } else { 0 };
        if base != 0 {
            let data = if graphics { &self.graphics_user } else { &self.compute_user };
            unsafe {
                std::ptr::copy_nonoverlapping(data[start - lead..].as_ptr(), base as *mut u32, lead + dwords);
                std::ptr::copy_nonoverlapping(heaps.as_ptr(), (va as *mut u32).add(dwords), n);
            }
        }
        let point = if graphics { &mut self.graphics } else { &mut self.compute };
        if point.spill_va != va {
            point.spill_va = va;
            self.cmd_pushed_pso = 0;
        }
        point.spill_dirty = false;
        va
    }

    fn push_words_into(&mut self, pc: &mut [u32; 64], graphics: bool, pso: &pipeline::PipelineState, threads: Option<[u32; 3]>) -> u32 {
        // Diagnostic (run83_r18b): LiveX probe ring VA at words 36/37 (Evaluate only).
        if std::env::var_os("PENGVIN_R18B_PROBE").is_some_and(|v| !v.is_empty() && v != "0") {
            let ring = crate::d3d12x::ambient::R18B_RING_AT as u64;
            pc[36] = ring as u32;
            pc[37] = (ring >> 32) as u32;
        }
        let mut low_filled = false;
        let mut has_low_stage = false;
        let mut has_amp = false;
        for &user in pso.users.iter() {
            if user.kind == pipeline::StageKind::Amplification {
                has_amp = true;
                continue;
            }
            let at = if user.kind == pipeline::StageKind::Pixel { 32 } else { 0 };
            if at == 0 && user.kind != pipeline::StageKind::Compute {
                if low_filled {
                    if !has_low_stage {
                        has_low_stage = pc[..32].iter().any(|&w| w != 0);
                    }
                    if has_low_stage {
                        continue;
                    }
                }
                low_filled = true;
            }
            self.fill_stage_file(&mut pc[at..at + 32], user, true);
        }
        if has_amp {
            let va = self.spill_table(true);
            if va != 0 {
                let table = va - 4 * AMPLIFICATION_LEAD as u64;
                let at = pengvin_shader::spirv::AMPLIFICATION_TABLE as usize;
                pc[at] = table as u32;
                pc[at + 1] = (table >> 32) as u32;
            }
        }
        pc[pengvin_shader::spirv::QUAD_HIDDEN as usize] = u32::from(self.quad_hidden);
    
        0}

    fn push(
        &mut self,
        vk: &backend::VkBackend,
        graphics: bool,
        pso: &pipeline::PipelineState,
        threads: Option<[u32; 3]>,
        variant: Option<u32>,
    ) {
        let point = if graphics { &self.graphics } else { &self.compute };
        let mesh_only = graphics && matches!(&*pso.users, [pipeline::StageUser { kind: pipeline::StageKind::Mesh, .. }]);
        let bytes = if mesh_only && vk.quad_mask_on_card().is_some() {
            128
        } else if graphics {
            256
        } else if variant.is_some() {
            4 * (pengvin_shader::spirv::VARIANT + 1)
        } else if threads.is_some() {
            4 * (pengvin_shader::spirv::DISPATCH_THREADS + 3)
        } else {
            128
        };
        if threads.is_none()
            && point.pso != 0
            && self.cmd_pushed_pso == point.pso
            && self.cmd_pushed_bytes >= bytes
            && (!point.spill_dirty || (mesh_only && !spilled(point)))
        {
            return;
        }
        let single = match pso.dispatch {
            Some(args) => Some(args.user),
            None if mesh_only && bytes == 128 => pso.users.first().copied(),
            None => None,
        };
        if let Some(user) = single {
            if threads.is_some() || variant.is_some() {
                // The counted dispatch's threads, then a merged program's variant past them.
                const AT: usize = pengvin_shader::spirv::DISPATCH_THREADS as usize;
                const VARIANT: usize = pengvin_shader::spirv::VARIANT as usize;
                let mut pc = [0u32; VARIANT + 1];
                self.fill_stage_file(&mut pc[..32], user, false);
                if let Some(threads) = threads {
                    pc[AT..AT + 3].copy_from_slice(&threads);
                }
                if let Some(variant) = variant {
                    pc[VARIANT] = variant;
                }
                self.push_changed(vk, &pc, bytes);
            } else {
                let mut pc = [0u32; 32];
                self.fill_stage_file(&mut pc, user, graphics);
                self.push_changed(vk, &pc, 128);
            }
        } else {
            let mut pc = [0u32; 64];
            self.graphics_words_into(&mut pc, pso);
            if let Some(variant) = variant {
                pc[pengvin_shader::spirv::VARIANT as usize] = variant;
            }
            self.push_changed(vk, &pc, 256);
        }
        let point_pso = if graphics { self.graphics.pso } else { self.compute.pso };
        self.cmd_pushed_pso = if threads.is_none() { point_pso } else { 0 };
    }

    #[inline]
    fn push_changed<const N: usize>(&mut self, vk: &backend::VkBackend, pc: &[u32; N], bytes: u32) {
        if let Some((first, last)) = push_diff_range(&self.cmd_pushed, self.cmd_pushed_bytes, pc, bytes) {
            let offset = first * 4;
            let size = (last - first + 1) * 4;
            unsafe {
                (vk.fns.cmd_push_constants)(
                    self.cmd,
                    vk.pipeline_layout,
                    VK_SHADER_STAGE_ALL,
                    offset,
                    size,
                    pc[first as usize..].as_ptr().cast(),
                );
            }
            self.cmd_pushed[first as usize..=last as usize].copy_from_slice(&pc[first as usize..=last as usize]);
            self.cmd_pushed_bytes = self.cmd_pushed_bytes.max(bytes);
        }
    }

    fn resolve_graphics(&mut self, pso: &pipeline::PipelineState, topology_type: u32, masked: bool, mesh_rows: bool) -> bool {
        let rect = self.rect_stage && !pso.mesh;
        if self
            .graphics_resolved
            .key(self.graphics.resolved)
            .is_some_and(|key| key.topology_type == topology_type && key.rect == rect && key.masked == masked && key.mesh_rows == mesh_rows)
        {
            return true;
        }
        let mesh_statistics = pso.mesh && self.counting_statistics()
            && backend::shader_target().native_lanes();
        let key = pipeline::Targets { topology_type, rect, masked, mesh_statistics, mesh_rows, ..self.targets };
        let at = match self.graphics_resolved.find(pso.serial, &key) {
            Some(found) => found,
            None => {
                let Some((bound, draw)) = pso.graphics_bound(&key) else {
                    return false;
                };
                let held = Held { id: bound.id(), draw: Some(draw), bound };
                self.graphics_resolved.place(pso.serial, key, held, &mut self.kept)
            }
        };
        self.graphics.resolved = at;
        self.dynamic_dirty |= DYN_DRAW;
        true
    }

    fn resolve_compute(&mut self, pso: &pipeline::PipelineState, counted: bool) -> bool {
        if self.compute_resolved.key(self.compute.resolved) == Some(&counted) {
            return true;
        }
        let at = match self.compute_resolved.find(pso.serial, &counted) {
            Some(found) => found,
            None => {
                let Some(bound) = pso.compute_bound(counted) else {
                    return false;
                };
                let held = Held { id: bound.id(), draw: None, bound };
                self.compute_resolved.place(pso.serial, counted, held, &mut self.kept)
            }
        };
        self.compute.resolved = at;
        true
    }

    /// A draw of the console's rect list on a card with neither rect lists nor geometry stages is
    /// not recorded (README, Debt).
    fn refuse_rect_list(&self) {
        let Some(vk) = backend::get() else {
            return;
        };
        let device = &vk.ctx.device_name;
        static REFUSED: std::sync::Once = std::sync::Once::new();
        REFUSED.call_once(|| tracing::error!(%device, kind = self.kind, "a draw of the console's rect list is skipped: this card has no rect lists and no geometry stages"));
    }

    fn bind_resolved_graphics(&mut self, vk: &backend::VkBackend, resolved: u8) -> Option<[u32; 4]> {
        let held = self.graphics_resolved.held(resolved).expect("resolved graphics state");
        let programs = marks::enabled().then(|| held.bound.programs());
        if let Some(first) = held.id.bind_start(self.graphics.bound.as_ref()) {
            held.bound.bind_from(vk, self.cmd, first);
            self.binds.bound(held.id.word(), true, self.draws_recorded, held.bound.programs());
            if self.graphics.bound.is_none() {
                vk.descriptors.bind(self.cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, vk.pipeline_layout);
            }
            self.graphics.bound = Some(held.id);
        }
        programs
    }

    fn flush_mesh_rows(&mut self) {
        let Some(mut rows) = self.mesh_rows.take() else { return };
        let address = if let Some(grid) = rows.grid {
            let (address, ends) = self.finish_mesh_grid(grid, rows.count);
            if pengvin_probe::ON {
                SHADOW_DRAWS_SAVED.fetch_add(u64::from(rows.count - 1), std::sync::atomic::Ordering::Relaxed);
            }
            rows.words[pengvin_shader::spirv::MESH_ROW_PREFIX].copy_from_slice(&ends);
            address
        } else {
            rows.address
        };
        if pengvin_probe::ON {
            crate::vk::probe::tag(self.cmd, rows.tag);
        }
        let programs = self.bind_resolved_graphics(rows.vk, rows.resolved);
        let bytes = if rows.count == 1 && rows.vk.quad_mask_on_card().is_some() { 128 } else { 256 };
        self.push_changed(rows.vk, &rows.words, bytes);
        self.cmd_pushed_pso = 0;
        let call = DrawCall::Indirect {
            kind: indirect::ARG_DISPATCH_MESH,
            range: VkStridedDeviceAddressRange { address, stride: 12, size: 12 },
            count: VkDeviceAddressRange { address: 0, size: 4 },
            max: 1,
        };
        deferred::emit(self.cmd, call);
        if pengvin_probe::ON {
            crate::vk::probe::tag(self.cmd, self.calls);
        }
    }

    fn append_mesh_row(&mut self, pso: &pipeline::PipelineState, call: DrawCall) -> bool {
        use pengvin_shader::spirv::{MESH_ROW_COUNT, MESH_ROW_WORDS, mesh_row};
        let DrawCall::Indirect { kind: indirect::ARG_DISPATCH_MESH, range, count, max: 1 } = call else { return false };
        let Some(rows) = &self.mesh_rows else { return false };
        if rows.serial != pso.serial || !self.rendering || self.graphics.resolved == UNRESOLVED
            || self.dynamic_dirty & !self.deferred_dynamic(true) != 0
            || (!self.pipeline_after_mask && self.sample_mask != sample_mask::ALL)
            || count.address != 0 || range.size != 12 || !self.mesh_rows_allowed()
            || rows.resolved != self.graphics.resolved
            || rows.grid.as_ref().is_some_and(|grid| !self.follows_mesh_grid(grid, rows.count, range.address))
        {
            return false;
        }
        let mut words = [0; 32];
        self.fill_stage_file(&mut words, pso.users[0], true);
        let Some(rows) = &self.mesh_rows else { return false };
        if words[..MESH_ROW_WORDS.start] != rows.words[..MESH_ROW_WORDS.start]
            || words[MESH_ROW_WORDS.end..mesh_row(1).start] != rows.words[MESH_ROW_WORDS.end..mesh_row(1).start]
        {
            return false;
        }
        if rows.count == 1 {
            let Some(grid) = self.reserve_mesh_grid(rows.address, range.address) else { return false };
            if !self.resolve_graphics(pso, 0, false, true) {
                return false;
            }
            let rows = self.mesh_rows.as_mut().unwrap();
            rows.grid = Some(grid);
            rows.resolved = self.graphics.resolved;
            let vk = rows.vk;
            self.sync_dynamic_state(vk, true);
        }
        let rows = self.mesh_rows.as_mut().unwrap();
        rows.words[mesh_row(rows.count)].copy_from_slice(&words[MESH_ROW_WORDS]);
        rows.count += 1;
        if rows.count == MESH_ROW_COUNT {
            self.flush_mesh_rows();
        }
        true
    }

    fn draw(&mut self, mesh: bool, call: DrawCall) {
        self.draws_recorded += 1;
        self.work_recorded = true;
        if !crate::d3d12x::per_list_counts() {
            crate::d3d12x::count_draw();
        }
        if self.cmd == 0 {
            return;
        }
        let Some(pso) = pipeline::inspect(self.graphics.pso as This) else {
            return;
        };
        if pso.compute {
            return;
        }
        if pso.mesh != mesh {
            if mesh {
                warn_once!("a mesh dispatch with a vertex pipeline bound is skipped");
            } else {
                warn_once!("a draw with a mesh-shader pipeline bound is skipped: D3D12 draws one only with DispatchMesh");
            }
            return;
        }
        if ambient::va_trace_on() {
            self.va_trace_watch(&pso);
        }
        if call.indexed() && self.index_buffer.va == 0 {
            return;
        }
        let Some(vk) = backend::get() else {
            return;
        };
        if self.mesh_rows.is_some() {
            if self.append_mesh_row(pso, call) {
                return;
            }
            self.flush_mesh_rows();
        }
        let topology_type = if mesh {
            0
        } else if self.rect_stage {
            if !vk.ctx.geometry_shader {
                self.refuse_rect_list();
                return;
            }
            backend::topology_type(backend::VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST)
        } else if let Some(topology) = self.topology {
            backend::topology_type(topology)
        } else {
            self.refuse_rect_list();
            return;
        };
        if self.graphics.has_vertex && (self.vb_dirty || self.vb_table_va == 0) && !self.stage_vertex_table() {
            return;
        }
        self.flush_replay();
        let mut draw_dirty = barriers::DirtyStages::GFX_SHADERS;
        if self.has_rtv {
            draw_dirty |= barriers::DirtyStages::COLOR_ATT;
        }
        if self.dsv.is_some() {
            draw_dirty |= barriers::DirtyStages::DEPTH_ATT;
        }
        self.dirty_stages.mark(draw_dirty);
        if bound::sampling() {
            let stage = if mesh { bound::Stage::Mesh } else { bound::Stage::Vertex };
            self.bound_work(stage, pso, call.indexed());
        }
        // The pipeline's own sample mask is written to the same register as the title's mask.
        let quad_mask = if self.pipeline_after_mask { sample_mask::ALL } else { self.sample_mask };
        let quad_on_card = vk.quad_mask_on_card();
        let new_quad_hidden = if quad_mask == sample_mask::ALL { 0 } else { sample_mask::hidden_pixels(quad_mask, self.targets.samples) };
        if self.quad_hidden != new_quad_hidden {
            self.quad_hidden = new_quad_hidden;
            if quad_on_card.is_none() {
                self.cmd_pushed_pso = 0;
            }
        }
        let masked = quad_on_card.is_none() && self.quad_hidden != 0;
        let packed = match call {
            DrawCall::Indirect { kind: indirect::ARG_DISPATCH_MESH, range, count, max: 1 }
                if count.address == 0 && range.size == 12 && quad_mask == sample_mask::ALL
                    && self.targets.count == 0 && self.targets.samples == 1
                    && self.targets.depth == crate::vk::ffi::VK_FORMAT_D16_UNORM as u32
                    && pso.mesh_rows() && pso.writes_depth() && self.mesh_rows_allowed() => Some(range.address),
            _ => None,
        };
        let mut from_cache = false;
        let bound = if let Some(held) = self.graphics_resolved.held(self.graphics.resolved) {
            from_cache = true;
            Arc::clone(&held.bound)
        } else {
            let key = pipeline::Targets {
                topology_type,
                ..self.targets
            };
            let slot = Self::pipe_cache_slot(self.graphics.pso);
            let cached = &self.graphics_pipe_cache[slot];
            let found = match &cached.2 {
                Some(bound) if cached.0 == self.graphics.pso && cached.1 == key => {
                    from_cache = true;
                    Some(Arc::clone(bound))
                }
                _ => pso.graphics_bound(&key).map(|(bound, _)| bound),
            };
            let Some(bound) = found else {
                return;
            };
            self.graphics.resolved_key = key;
            bound
        };
        if mesh
            && let Some(vk) = backend::get()
            && let Some(mf) = bound.mesh_fallback()
            && let Some(res) = vk.mesh_fallback.as_ref()
        {
            if !from_cache {
                self.keep_bound(&bound);
                let slot = Self::pipe_cache_slot(self.graphics.pso);
                self.graphics_pipe_cache[slot] = (self.graphics.pso, self.graphics.resolved_key, Some(Arc::clone(&bound)));
            }
            self.draw_mesh_fallback(vk, pso, &bound, mf, res, call);
            return;
        }
        if !self.mesh_batch.is_empty() {
            self.flush_mesh_batch();
        }
        if !self.rendering {
            self.ensure_rendering();
        }
        if self.twin_same.is_some() {
            let on_target = pso.tests_depth_or_stencil()
                && self.dsv.and_then(|d| TwinSame::of(self.cmd, &d)) == self.twin_same;
            let writes_stencil = self.dsv.is_some_and(|d| d.stencil_twin.is_some()) && pso.writes_stencil();
            if pso.writes_depth() || writes_stencil || !on_target {
                self.twin_same = None;
            }
        }
        if let Some(set) = quad_on_card
            && self.quad_on_card != quad_mask
        {
            // SAFETY: `self.cmd` is recording, and the call only stores the mask in its state.
            unsafe { set(self.cmd, quad_mask) };
            self.quad_on_card = quad_mask;
        }
        let programs = if packed.is_none() {
            self.bind_resolved_graphics(vk, self.graphics.resolved)
        } else {
            None
        };
        self.sync_dynamic_state(vk, mesh);
        if !mesh {
            self.apply_restart(pso.strip_cut, call.indexed());
        }
        if let Some(address) = packed {
            let mut words = [0; 64];
            self.fill_stage_file(&mut words[..32], pso.users[0], true);
            self.mesh_rows = Some(MeshRows {
                vk,
                address,
                grid: None,
                resolved: self.graphics.resolved,
                serial: pso.serial,
                count: 1,
                tag: self.calls,
                words,
            });
            return;
        }
        self.push(vk, true, pso, None, None);
        if call.indexed() && !self.bind_index_buffer() {
            return;
        }
        deferred::emit(self.cmd, call);
    }

    fn bound_work(&mut self, stage: bound::Stage, pso: &pipeline::PipelineState, indexed: bool) {
        let started = std::time::Instant::now();
        let graphics = stage != bound::Stage::Compute;
        let mut given = bound::Given::default();
        let (layout, user, set) = if graphics {
            (&self.graphics_layout, &self.graphics_user, self.graphics.given)
        } else {
            (&self.compute_layout, &self.compute_user, self.compute.given)
        };
        let params = layout.iter().flat_map(|l| l.params.iter()).enumerate();
        for (_, slot) in params.filter(|&(param, _)| param_set(set, param)) {
            let at = match slot.location {
                RootLocation::UserSgpr(at) => at as usize,
                RootLocation::Spill(at) => spill_start(graphics) + at as usize,
            };
            match slot.kind {
                0 => {
                    if let (RootLocation::UserSgpr(sgpr), Some(&table)) = (slot.location, user.get(at))
                        && let Some(offsets) = pso.table_offsets(sgpr as u8)
                    {
                        given.table(u64::from(table), offsets);
                    }
                }
                2..=4 => {
                    if let (Some(&lo), Some(&hi)) = (user.get(at), user.get(at + 1)) {
                        given.root(u64::from(hi) << 32 | u64::from(lo));
                    }
                }
                _ => {}
            }
        }
        if indexed {
            given.index(self.index_buffer.va, u64::from(self.index_buffer.size));
        }
        if stage == bound::Stage::Vertex {
            for (words, bytes) in self.vertex_buffers.into_iter().zip(self.vertex_buffer_sizes) {
                given.vertex(words, bytes);
            }
        }
        if graphics {
            let targets = self.rtvs[..self.rtv_count].iter().flatten().chain(self.dsv.iter());
            for att in targets.filter(|a| a.view != VK_NULL_HANDLE) {
                if let Some(native) = att.native {
                    given.target(att.va, native.image);
                }
            }
        }
        bound::call(stage, given);
    }

    fn draw_mesh_fallback(
        &mut self,
        _vk: &backend::VkBackend,
        pso: &pipeline::PipelineState,
        bound: &Arc<Bound>,
        mf: &super::objects::MeshFallbackBound,
        res: &backend::MeshFallbackResources,
        call: deferred::DrawCall,
    ) {
        let vertex_count = mf.layout.max_p * mf.layout.verts_per_prim;
        let vk_topo: u32 = match mf.layout.topology {
            pengvin_shader::spirv::MeshTopology::Points => 0,
            pengvin_shader::spirv::MeshTopology::Lines => 1,
            pengvin_shader::spirv::MeshTopology::Triangles => 3,
        };

        let mut base_pc = [0u32; 64];
        self.push_words_into(&mut base_pc, true, pso, None);
        let cs_base = pengvin_shader::spirv::MESH_OUT_CS_DWORD as usize;
        let vs_base = pengvin_shader::spirv::MESH_OUT_VS_DWORD as usize;
        let pso_addr = self.graphics.pso;
        let resolved_key = self.graphics.resolved_key;
        let draw_state = if self.graphics.draw_for == (pso_addr, resolved_key) {
            self.graphics.draw
        } else {
            pso.draw_state(&resolved_key)
        };
        let cull = self.graphics.cull;
        let depth_bounds = self.graphics.depth_bounds;
        let depth_bias = self.graphics.depth_bias;
        let compute_shader = mf.compute.shader();

        let enqueue = |this: &mut Self, indirect_src: Option<u64>, direct_groups: Option<[u32; 3]>| {
            let Some(slice_bytes) = mesh_fallback_slice_bytes(mf.layout.group_bytes, direct_groups, res.out_bytes) else {
                return;
            };
            let groups_cap = mf.layout.groups_cap(slice_bytes);
            if groups_cap == 0 {
                return;
            }
            if this.mesh_batch.len() >= MESH_BATCH_SLOTS
                || this.mesh_batch_cursor.saturating_add(slice_bytes) > res.out_bytes
            {
                this.flush_mesh_batch();
            }
            let slot = this.mesh_batch.len() as u64;
            let out_va = res.out_va + this.mesh_batch_cursor;
            this.mesh_batch_cursor += slice_bytes;
            let indirect_dst = res.indirect_va + slot * 16;
            let va_lo = out_va as u32;
            let va_hi = (out_va >> 32) as u32;

            let mut cs_pc = base_pc;
            cs_pc[cs_base] = va_lo;
            cs_pc[cs_base + 1] = va_hi;
            cs_pc[cs_base + 2] = groups_cap;

            let mut vs_pc = base_pc;
            vs_pc[vs_base] = va_lo;
            vs_pc[vs_base + 1] = va_hi;
            vs_pc[vs_base + 2] = groups_cap;

            this.mesh_batch.push(PendingMeshDraw {
                bound: Arc::clone(bound),
                pso_addr,
                resolved_key,
                cull,
                depth_bounds,
                depth_bias,
                draw_state,
                compute_shader,
                vk_topo,
                vertex_count,
                groups_cap,
                cs_pc,
                vs_pc,
                direct_groups,
                indirect_src,
                indirect_dst,
            });
        };

        match call {
            deferred::DrawCall::Mesh(xyz) => {
                enqueue(self, None, Some(xyz));
            }
            deferred::DrawCall::Indirect { range, max, .. } => {
                crate::um::reach("indirect mesh arguments", range.address, range.size);
                for i in 0..max {
                    enqueue(self, Some(range.address + range.stride * u64::from(i)), None);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn flush_mesh_batch(&mut self) {
        if self.mesh_batch.is_empty() {
            return;
        }
        self.work_recorded = true;
        let mut batch = std::mem::take(&mut self.mesh_batch);
        self.mesh_batch_cursor = 0;
        let Some(vk) = backend::get() else {
            batch.clear();
            self.mesh_batch = batch;
            return;
        };
        let Some(res) = vk.mesh_fallback.as_ref() else {
            batch.clear();
            self.mesh_batch = batch;
            return;
        };
        let cmd = self.cmd;
        if cmd == 0 {
            batch.clear();
            self.mesh_batch = batch;
            return;
        }

        // Save current graphics BindPoint state (in case set_pipeline was called after enqueueing).
        let saved_cull = self.graphics.cull;
        let saved_depth_bounds = self.graphics.depth_bounds;
        let saved_depth_bias = self.graphics.depth_bias;
        let saved_draw = self.graphics.draw;
        let saved_draw_for = self.graphics.draw_for;

        // 1. Single VS->CS barrier + leave dynamic rendering once for the whole batch.
        crate::d3d12x::sync::mesh_vs_to_cs_barrier(cmd);
        if self.rendering || self.twin_same.is_some() {
            self.end_rendering();
        }
        vk.descriptors.bind(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, vk.pipeline_layout);

        // 2. Dispatch all compute mesh shaders back-to-back into disjoint output slices.
        let mut last_cs: crate::vk::ffi::VkShaderEXT = 0;
        let mut any_indirect = false;
        for item in &batch {
            if item.compute_shader != last_cs {
                vk.cmd_bind_shaders(cmd, &[backend::VK_SHADER_STAGE_COMPUTE_BIT], &[item.compute_shader]);
                last_cs = item.compute_shader;
            }
            unsafe {
                (vk.fns.cmd_push_constants)(
                    cmd,
                    vk.pipeline_layout,
                    VK_SHADER_STAGE_ALL,
                    0,
                    256,
                    item.cs_pc.as_ptr().cast(),
                );
            }
            if let Some(src_va) = item.indirect_src {
                any_indirect = true;
                let gpu_src = crate::um::to_gpu_va(src_va);
                let dinfo = backend::VkDispatchIndirect2Info {
                    s_type: backend::VK_STRUCTURE_TYPE_DISPATCH_INDIRECT_2_INFO_KHR,
                    p_next: std::ptr::null(),
                    range: backend::VkDeviceAddressRange { address: gpu_src, size: 12 },
                    flags: backend::TITLE_ADDRESS,
                };
                unsafe { (vk.fns.cmd_dispatch_indirect2)(cmd, &dinfo) };
            } else if let Some([x, y, z]) = item.direct_groups {
                unsafe { (vk.fns.cmd_dispatch)(cmd, x, y, z) };
            }
        }

        // 3. Convert all indirect dispatch records to VkDrawIndirectCommand in one bind.
        if any_indirect {
            vk.cmd_bind_shaders(cmd, &[backend::VK_SHADER_STAGE_COMPUTE_BIT], &[res.prep_shader]);
            for item in &batch {
                if let Some(src_va) = item.indirect_src {
                    let gpu_src = crate::um::to_gpu_va(src_va);
                    let prep_pc: [u32; 6] = [
                        gpu_src as u32,
                        (gpu_src >> 32) as u32,
                        item.indirect_dst as u32,
                        (item.indirect_dst >> 32) as u32,
                        item.vertex_count,
                        item.groups_cap,
                    ];
                    unsafe {
                        (vk.fns.cmd_push_constants)(
                            cmd,
                            vk.pipeline_layout,
                            VK_SHADER_STAGE_ALL,
                            0,
                            24,
                            prep_pc.as_ptr().cast(),
                        );
                        (vk.fns.cmd_dispatch)(cmd, 1, 1, 1);
                    }
                }
            }
        }

        // 4. Single CS->VS barrier + enter dynamic rendering once for the whole batch.
        crate::d3d12x::sync::mesh_cs_to_vs_barrier(cmd, any_indirect);
        self.flush_replay();
        if !self.rendering {
            self.ensure_rendering();
        }
        vk.descriptors.bind(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, vk.pipeline_layout);
        unsafe { (vk.fns.cmd_set_primitive_restart_enable)(cmd, 0) };

        // 5. Issue all graphics draws back-to-back inside the same render pass.
        let mut last_bound_id = None;
        let mut last_topo = u32::MAX;
        for item in &batch {
            if last_bound_id != Some(item.bound.id()) {
                item.bound.bind(vk, cmd);
                last_bound_id = Some(item.bound.id());
            }
            if self.graphics.cull != item.cull {
                self.graphics.cull = item.cull;
                self.dynamic_dirty |= DYN_CULL;
            }
            if self.graphics.depth_bounds != item.depth_bounds {
                self.graphics.depth_bounds = item.depth_bounds;
                self.dynamic_dirty |= DYN_DEPTH_BOUNDS;
            }
            if self.graphics.depth_bias != item.depth_bias {
                self.graphics.depth_bias = item.depth_bias;
                self.dynamic_dirty |= DYN_DEPTH_BIAS;
            }
            if self.graphics.draw_for != (item.pso_addr, item.resolved_key) {
                self.graphics.draw_for = (item.pso_addr, item.resolved_key);
                self.graphics.draw = item.draw_state;
                self.dynamic_dirty |= DYN_DRAW;
            }
            if self.dynamic_dirty != 0 {
                if let Some(pso) = pipeline::inspect(item.pso_addr as This) {
                    self.sync_dynamic_state(vk, pso.mesh_rows());
                }
            }
            if item.vk_topo != last_topo {
                if let Some(f) = vk.fns.cmd_set_primitive_topology {
                    unsafe { f(cmd, item.vk_topo) };
                }
                last_topo = item.vk_topo;
            }
            unsafe {
                (vk.fns.cmd_push_constants)(
                    cmd,
                    vk.pipeline_layout,
                    VK_SHADER_STAGE_ALL,
                    0,
                    256,
                    item.vs_pc.as_ptr().cast(),
                );
            }
            if item.indirect_src.is_some() {
                let dinfo = backend::VkDrawIndirect2Info {
                    s_type: backend::VK_STRUCTURE_TYPE_DRAW_INDIRECT_2_INFO_KHR,
                    p_next: std::ptr::null(),
                    range: backend::VkStridedDeviceAddressRange {
                        address: item.indirect_dst,
                        size: 16,
                        stride: 16,
                    },
                    flags: 0,
                    draw_count: 1,
                };
                unsafe { (vk.fns.cmd_draw_indirect2)(cmd, &dinfo) };
            } else if let Some([x, y, z]) = item.direct_groups {
                let req = x.saturating_mul(y).saturating_mul(z);
                if req > item.groups_cap {
                    static CLAMPED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if CLAMPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
                        tracing::warn!(req, cap = item.groups_cap, x, y, z, "mesh_fallback direct draw clamped by groups_cap");
                    }
                }
                let instances = req.min(item.groups_cap);
                unsafe { (vk.fns.cmd_draw)(cmd, item.vertex_count, instances, 0, 0) };
            }
        }

        // Restore live BindPoint state and mark dynamic state dirty for subsequent draws.
        self.graphics.cull = saved_cull;
        self.graphics.depth_bounds = saved_depth_bounds;
        self.graphics.depth_bias = saved_depth_bias;
        self.graphics.draw = saved_draw;
        self.graphics.draw_for = saved_draw_for;
        self.cmd_pushed_pso = 0;
        self.cmd_pushed_bytes = 0;
        self.compute.bound = None;
        self.graphics.bound = last_bound_id;
        self.applied_dynamic.topology = None;
        self.restart = Some(false);
        self.dynamic_dirty |= DYN_CULL | DYN_DEPTH_BOUNDS | DYN_DEPTH_BIAS | DYN_DRAW | DYN_TOPOLOGY;

        batch.clear();
        self.mesh_batch = batch;
    }

    fn keep_bound(&mut self, bound: &Arc<Bound>) {
        self.bounds.entry(bound.id()).or_insert_with(|| Arc::clone(bound));
    }

    fn restart_for(&self, cut: u32, indexed: bool) -> bool {
        let strip = cut != 0 && self.topology.is_some_and(backend::is_strip);
        let matches = cut == restart_index(self.index_buffer.format);
        if strip && indexed && !matches {
            warn_once!("an indexed strip draw's index format does not match its pipeline's strip cut value: strips are not cut");
        }
        strip && matches
    }

    fn apply_restart(&mut self, cut: u32, indexed: bool) {
        let restart = self.restart_for(cut, indexed);
        if self.restart == Some(restart) {
            return;
        }
        let Some(vk) = backend::get() else {
            return;
        };
        unsafe { (vk.fns.cmd_set_primitive_restart_enable)(self.cmd, u32::from(restart)) };
        self.restart = Some(restart);
    }

    fn bind_index_buffer(&mut self) -> bool {
        if self.index_buffer.va == 0 {
            return false;
        }
        if self.ib_dirty {
            bind_index(self.cmd, self.index_buffer);
            self.ib_dirty = false;
        }
        true
    }

    pub(super) fn dispatch(&mut self, threads: Option<[u32; 3]>, call: DrawCall) {
        thin::drain(self);
        if !self.mesh_batch.is_empty() {
            self.flush_mesh_batch();
        }
        self.dispatches_recorded += 1;
        self.work_recorded = true;
        if self.cmd == 0 {
            return;
        }
        let Some(pso) = pipeline::inspect(self.compute.pso as This).filter(|p| p.compute) else {
            return;
        };
        self.dirty_stages.mark(barriers::DirtyStages::COMPUTE);
        if super::readback::has_targets() {
            self.note_compute_uav_readbacks();
        }
        if bound::sampling() {
            self.bound_work(bound::Stage::Compute, pso, false);
        }
        let resolved = self.resolve_compute(pso, threads.is_some());
        if self.rendering || self.twin_same.is_some() {
            self.end_rendering();
        } else {
            self.seg_work = true;
        }
        if !resolved {
            return;
        }
        let Some(vk) = backend::get() else {
            return;
        };
        let Some(held) = self.compute_resolved.held(self.compute.resolved) else {
            return;
        };
        let programs = marks::enabled().then(|| held.bound.programs());
        let variant = held.bound.variant();
        let changed = self.compute.bound != Some(held.id);
        if changed {
            held.bound.bind(vk, self.cmd);
            if self.compute.bound.is_none() {
                vk.descriptors.bind(self.cmd, VK_PIPELINE_BIND_POINT_COMPUTE, vk.pipeline_layout);
            }
            self.compute.bound = Some(held.id);
        }
        // Programs merged into one object share its id: another of them is bound by its variant alone.
        if changed || variant != self.compute.variant {
            self.binds.bound(held.id.word(), false, self.draws_recorded, held.bound.programs());
            self.compute.variant = variant;
        }
        self.push(vk, false, pso, threads, variant);
        self.title_work_outside();
        deferred::emit(self.cmd, call);
        if matches!(call, DrawCall::Dispatch(_)) {
            self.ambient_after();
        }
    }

    fn compute_clobbered(&mut self) {
        self.compute.bound = None;
        self.cmd_pushed_bytes = 0;
        self.cmd_pushed_pso = 0;
        self.dirty_stages.mark_all();
    }

    pub(crate) fn record_draw(&mut self, vertex_count: u32, instance_count: u32, start_vertex: u32, start_instance: u32) {
        thin::before_capture(self);
        if thin::enabled() {
            self.flush_replay();
            thin::append(self, thin::Snapshot::Draw { mesh: false, call: DrawCall::Vertices { count: vertex_count, instances: instance_count, first: start_vertex, first_instance: start_instance }, state: thin::capture(self) });
            thin::maybe_hand_over(self);
            return;
        }
        self.draw(
            false,
            DrawCall::Vertices {
                count: vertex_count,
                instances: instance_count,
                first: start_vertex,
                first_instance: start_instance,
            },
        );
    }

    pub(crate) fn record_draw_indexed(
        &mut self,
        index_count: u32,
        instance_count: u32,
        start_index: u32,
        base_vertex: i32,
        start_instance: u32,
    ) {
        thin::before_capture(self);
        if thin::enabled() {
            self.flush_replay();
            thin::append(self, thin::Snapshot::Draw { mesh: false, call: DrawCall::Indexed { count: index_count, instances: instance_count, first: start_index, base_vertex, first_instance: start_instance }, state: thin::capture(self) });
            thin::maybe_hand_over(self);
            return;
        }
        self.draw(
            false,
            DrawCall::Indexed {
                count: index_count,
                instances: instance_count,
                first: start_index,
                base_vertex,
                first_instance: start_instance,
            },
        );
    }

    pub(crate) fn record_dispatch_threads(&mut self, threads: [u32; 3], wave32: bool) {
        thin::before_capture(self);
        let pso = pipeline::inspect(self.compute.pso as This);
        if pso.is_some_and(|p| p.compute && p.wave32 != wave32) {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!(wave32, "a DispatchX's wave size differs from its pipeline's"));
        }
        let size = pso.and_then(|p| p.dispatch).map_or([1; 3], |args| args.threads);
        let groups: [u32; 3] = std::array::from_fn(|c| threads[c].div_ceil(size[c].max(1)));
        if thin::enabled() {
            thin::append(self, thin::Snapshot::Dispatch { threads: Some(threads), call: DrawCall::Dispatch(groups), state: thin::capture(self) });
            thin::maybe_hand_over(self);
            return;
        }
        self.dispatch(Some(threads), DrawCall::Dispatch(groups));
    }

    pub(crate) fn record_dispatch(&mut self, x: u32, y: u32, z: u32) {
        thin::before_capture(self);
        if thin::enabled() {
            thin::append(self, thin::Snapshot::Dispatch { threads: None, call: DrawCall::Dispatch([x, y, z]), state: thin::capture(self) });
            thin::maybe_hand_over(self);
            return;
        }
        self.dispatch(None, DrawCall::Dispatch([x, y, z]));
    }

    pub(crate) fn record_dispatch_mesh(&mut self, x: u32, y: u32, z: u32) {
        thin::before_capture(self);
        if (y, z) != (1, 1) {
            warn_once!("DispatchMesh with ThreadGroupCountY or Z not 1: run with 1, as the console does");
        }
        if thin::enabled() {
            self.flush_replay();
            thin::append(self, thin::Snapshot::Draw { mesh: true, call: DrawCall::Mesh(console_mesh_groups(x, y, z)), state: thin::capture(self) });
            thin::maybe_hand_over(self);
            return;
        }
        self.draw(true, DrawCall::Mesh(console_mesh_groups(x, y, z)));
    }

    pub(crate) fn record_indirect(&mut self, kind: u32, va: u64, stride: u32, max: u32, count_va: u64) {
        thin::before_capture(self);
        self.mark_used_range(va, u64::from(stride) * u64::from(max.max(1)));
        if count_va != 0 {
            self.mark_used_range(count_va, 4);
        }
        if thin::enabled() {
            if matches!(kind, indirect::ARG_DRAW | indirect::ARG_DRAW_INDEXED) {
                self.flush_replay();
            }
            thin::append(self, thin::Snapshot::Indirect { kind, va, stride, max, count_va, state: thin::capture(self) });
            thin::maybe_hand_over(self);
            return;
        }
        self.record_indirect_calls(kind, va, stride, max, count_va);
    }

    pub(super) fn record_indirect_calls(&mut self, kind: u32, va: u64, stride: u32, max: u32, count_va: u64) {
        let stride = u64::from(stride);
        let direct = can_direct_indirect(kind, va, stride, count_va);
        match kind {
            indirect::ARG_DISPATCH | indirect::ARG_DISPATCH_SINGLE => {
                if pipeline::inspect(self.compute.pso as This).is_none_or(|p| !p.compute) {
                    return;
                }
                if self.cmd == 0 {
                    return;
                }
                if direct {
                    for i in 0..max {
                        self.dispatch(None, DrawCall::DispatchIndirect { va: va + stride * u64::from(i), stride: 0, count: 1 });
                    }
                    self.ambient_after();
                    return;
                }
                let kinds = if kind == indirect::ARG_DISPATCH { Records::Dispatch } else { Records::Single };
                let Some(records) = self.dispatch_records(va, stride as u32, max, count_va, kinds) else {
                    warn_once!("an indirect dispatch whose records could not be read is not run");
                    return;
                };
                for i in 0..max {
                    self.dispatch(None, DrawCall::DispatchIndirect { va: records + 12 * u64::from(i), stride: 0, count: 1 });
                }
                self.ambient_after();
            }
            indirect::ARG_DISPATCH_MESH => {
                if self.cmd == 0 || pipeline::inspect(self.graphics.pso as This).is_none_or(|p| p.compute || !p.mesh) {
                    return;
                }
                let Some(records) = self.mesh_records(va, stride as u32, max, count_va) else {
                    warn_once!("an indirect mesh dispatch whose records could not be read is not run");
                    return;
                };
                let call = DrawCall::Indirect {
                    kind,
                    range: VkStridedDeviceAddressRange { address: records, size: 12 * u64::from(max), stride: 12 },
                    count: VkDeviceAddressRange { address: 0, size: 4 },
                    max,
                };
                self.draw(true, call);
            }
            indirect::ARG_DRAW | indirect::ARG_DRAW_INDEXED => {
                if self.cmd == 0 || pipeline::inspect(self.graphics.pso as This).is_none_or(|p| p.compute || p.mesh) {
                    return;
                }
                if direct {
                    crate::um::reach("indirect draw arguments", va, stride * u64::from(max));
                    crate::um::reach("an indirect draw count", count_va, 4);
                    let call = DrawCall::Indirect {
                        kind,
                        range: VkStridedDeviceAddressRange { address: va, size: stride * u64::from(max), stride },
                        count: VkDeviceAddressRange { address: count_va, size: 4 },
                        max,
                    };
                    self.draw(false, call);
                    return;
                }
                let words = if kind == indirect::ARG_DRAW { 4 } else { 5 };
                let Some(records) = self.draw_records(va, stride as u32, max, count_va, words) else {
                    warn_once!("an indirect draw whose records could not be read is not run");
                    return;
                };
                let call = DrawCall::Indirect {
                    kind,
                    range: VkStridedDeviceAddressRange {
                        address: records,
                        size: kernels::DRAW_RECORD * u64::from(max),
                        stride: kernels::DRAW_RECORD,
                    },
                    count: VkDeviceAddressRange { address: 0, size: 4 },
                    max,
                };
                self.draw(false, call);
            }
            _ => {}
        }
    }

    fn copy_memory(&mut self, dst: u64, src: u64, bytes: u64) {
        self.copy_into(dst, src, bytes);
    }

    fn copy_into(&mut self, dst: u64, src: u64, bytes: u64) {
        if dst == 0 || src == 0 || bytes == 0 || self.cmd == 0 {
            return;
        }
        self.work_recorded = true;
        thin::drain(self);
        crate::um::used("a copy's destination", dst, bytes);
        crate::um::used("a copy's source", src, bytes);
        crate::um::reach("a copy's destination", dst, bytes);
        crate::um::reach("a copy's source", src, bytes);
        self.run_batch();
        self.end_rendering();
        let Some(vk) = backend::get() else {
            return;
        };
        let region = VkDeviceMemoryCopy {
            s_type: VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR,
            p_next: std::ptr::null(),
            src: VkDeviceAddressRange { address: to_gpu_va(src), size: bytes },
            src_flags: backend::TITLE_ADDRESS,
            dst: VkDeviceAddressRange { address: to_gpu_va(dst), size: bytes },
            dst_flags: backend::TITLE_ADDRESS,
        };
        let info = VkCopyDeviceMemoryInfo {
            s_type: VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR,
            p_next: std::ptr::null(),
            region_count: 1,
            regions: &region,
        };
        let mark = marks::begin_internal(self.cmd, InternalSite::CopyMemory);
        unsafe { (vk.fns.cmd_copy_memory)(self.cmd, &info) };
        marks::end(self.cmd, mark);
        self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
        self.gpu_wrote(dst, bytes);
    }

    fn fill_memory(&mut self, dst: u64, bytes: u64, pattern: &[u32]) {
        if dst == 0 || bytes < 4 || self.cmd == 0 || pattern.is_empty() {
            return;
        }
        thin::drain(self);
        crate::um::used("a fill's destination", dst, bytes);
        crate::um::reach("a fill's destination", dst, bytes);
        self.run_batch();
        self.end_rendering();
        let Some(vk) = backend::get() else {
            return;
        };
        let unit = 4 * pattern.len() as u64;
        let bytes = bytes / unit * unit;
        if pattern.iter().all(|&w| w == pattern[0]) {
            let range = VkDeviceAddressRange { address: to_gpu_va(dst), size: bytes };
            let mark = marks::begin_internal(self.cmd, InternalSite::FillMemory);
            unsafe { (vk.fns.cmd_fill_memory)(self.cmd, &range, 0, pattern[0]) };
            marks::end(self.cmd, mark);
        } else {
            let first = bytes.min(65536 / unit * unit);
            let words: Vec<u32> = pattern.iter().copied().cycle().take((first / 4) as usize).collect();
            let range = VkDeviceAddressRange { address: to_gpu_va(dst), size: first };
            let mark = marks::begin_internal(self.cmd, InternalSite::UpdateMemory);
            unsafe {
                (vk.fns.cmd_update_memory)(self.cmd, &range, 0, first, words.as_ptr().cast());
            }
            marks::end(self.cmd, mark);
            let mut filled = first;
            while filled < bytes {
                crate::d3d12x::sync::memory_barrier(self.cmd);
                let n = filled.min(bytes - filled);
                let region = VkDeviceMemoryCopy {
                    s_type: VK_STRUCTURE_TYPE_DEVICE_MEMORY_COPY_KHR,
                    p_next: std::ptr::null(),
                    src: VkDeviceAddressRange { address: to_gpu_va(dst), size: n },
                    src_flags: backend::TITLE_ADDRESS,
                    dst: VkDeviceAddressRange { address: to_gpu_va(dst + filled), size: n },
                    dst_flags: backend::TITLE_ADDRESS,
                };
                let info = VkCopyDeviceMemoryInfo {
                    s_type: VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_INFO_KHR,
                    p_next: std::ptr::null(),
                    region_count: 1,
                    regions: &region,
                };
                let mark = marks::begin_internal(self.cmd, InternalSite::FillCopyMemory);
                unsafe { (vk.fns.cmd_copy_memory)(self.cmd, &info) };
                marks::end(self.cmd, mark);
                filled += n;
            }
        }
        self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
        self.gpu_wrote(dst, bytes);
    }

    fn write_marker(&mut self, dst: u64, values: &[u32], bottom: bool) {
        if dst == 0 || self.cmd == 0 {
            return;
        }
        self.seg_work = true;
        self.run_batch();
        if self.queries.has_pending_clocks() {
            self.end_rendering();
        }
        let Some(vk) = backend::get() else {
            return;
        };
        let stage = if bottom {
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT
        } else {
            VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT
        };
        crate::um::reach("a marker's destination", dst, 4 * values.len() as u64);
        for (k, &v) in values.iter().enumerate() {
            let info = VkMemoryMarkerInfo {
                s_type: VK_STRUCTURE_TYPE_MEMORY_MARKER_INFO_AMD,
                p_next: std::ptr::null(),
                stage,
                dst: VkDeviceAddressRange { address: to_gpu_va(dst + 4 * k as u64), size: 4 },
                flags: backend::TITLE_ADDRESS,
                marker: v,
            };
            unsafe { (vk.fns.cmd_write_marker)(self.cmd, &info) };
        }
        self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
        self.readback.value_written(dst, 4 * values.len() as u64);
        let mark = match *values {
            [value] => Some((u64::from(value), false)),
            [low, high] => Some((u64::from(low) | u64::from(high) << 32, true)),
            _ => None,
        };
        if let Some((value, wide)) = mark {
            crate::d3d12x::queue::marked(self.cmd, dst, value, wide);
        }
    }

    /// `D3D12XBOX_WRITE_VALUE_BOP_FLAG_GPU_TIMESTAMP`: the card's clock, 64 bits at `dst`, taken when
    /// the work before it has finished. False where the driver cannot write it.
    fn write_clock(&mut self, dst: u64) -> bool {
        if dst == 0 || self.cmd == 0 {
            return true;
        }
        self.seg_work = true;
        self.run_batch();
        let Some(vk) = backend::get() else {
            return true;
        };
        match self.record_clock(vk, dst) {
            commands::ClockWriteOutcome::Written => {
                self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
                self.readback.value_written(dst, 8);
                crate::um::reach("a marker's destination", dst, 8);
                true
            }
            commands::ClockWriteOutcome::SkippedInvalidDestination => true,
            commands::ClockWriteOutcome::Fallback(why) => {
                static SEEN: std::sync::Once = std::sync::Once::new();
                SEEN.call_once(|| tracing::error!(%why, "the driver does not write the card's clock: a GPU timestamp the title asks for is the value it passed, 0"));
                false
            }
        }
    }

    fn on_dma(&self) -> bool {
        self.kind == 3 && backend::get().is_some_and(|vk| vk.copies_on_dma())
    }

    fn gate(&mut self, gate: Gate) -> bool {
        if self.cmd == 0 {
            return false;
        }
        if !self.cut(Hold::Memory(gate)) {
            tracing::error!(?gate, kind = self.kind, "a memory wait has no command buffer to continue in: it waits on the GPU");
            return false;
        }
        static SEEN: [std::sync::Once; 4] = [const { std::sync::Once::new() }; 4];
        SEEN[(self.kind & 3) as usize].call_once(|| tracing::info!(?gate, kind = self.kind, "a list waits on memory: the rest of the list is submitted after the marker that writes the value, or once the CPU sees it there"));
        true
    }

    fn cut(&mut self, hold: Hold) -> bool {
        if self.cmd == 0 {
            return false;
        }
        self.run_batch();
        let Some(vk) = backend::get() else {
            return false;
        };
        let next = allocator(self.allocator).map_or(0, |a| a.acquire_cmd());
        if next == 0 {
            return false;
        }
        self.end_rendering();
        self.quiesce();
        self.record_readbacks();
        vk.end_command_buffer(self.cmd);
        crate::d3d12x::sync::closed(self.cmd);
        self.gates.push((self.cmd, Some(hold)));
        self.go_on(next);
        true
    }

    fn go_on(&mut self, next: VkCommandBuffer) {
        if let Some(vk) = backend::get() {
            vk.begin_command_buffer_for(next, self.owner());
        }
        self.switch_cmd(next, |list, cmd| {
            list.open(cmd);
            crate::vk::probe::tag(cmd, list.calls);
        });
    }

    fn switch_cmd(&mut self, next: VkCommandBuffer, on_open: impl FnOnce(&mut Self, VkCommandBuffer)) {
        self.cmd = next;
        self.quad_on_card = sample_mask::ALL;
        on_open(self, next);
        self.reset_cmd_vulkan_state();
    }

    fn gpu_wrote(&mut self, at: u64, len: u64) {
        self.gpu_wrote_spans([(at, len)]);
    }

    fn gpu_wrote_spans(&mut self, spans: impl IntoIterator<Item = (u64, u64)>) {
        let jobs = textures::gpu_write_jobs(spans);
        if jobs.is_empty() {
            return;
        }
        if self.on_dma() {
            static SEEN: std::sync::Once = std::sync::Once::new();
            SEEN.call_once(|| tracing::info!("a copy list wrote texture memory: its retile runs on a compute lane once the copy is done"));
            crate::d3d12x::sync::retile_after(self.cmd, jobs);
            return;
        }
        self.quiesce();
        crate::d3d12x::sync::memory_barrier(self.cmd);
        let used: Vec<_> = jobs
            .into_iter()
            .map(|job| textures::record_retile(self.cmd, job))
            .filter(|h| !h.is_empty())
            .collect();
        if !used.is_empty() {
            crate::d3d12x::sync::hold(self.cmd, used);
        }
        crate::d3d12x::sync::memory_barrier(self.cmd);
        self.compute_clobbered();
    }

    fn copy_buffer_texture(&mut self, to_image: bool, image: NativeImageHandle, region: VkDeviceMemoryImageCopy, copy: PlacedCopy) {
        if self.cmd == 0 {
            return;
        }
        self.work_recorded = true;
        self.run_batch();
        self.end_rendering();
        let Some(vk) = backend::get() else {
            return;
        };
        let va = region.range.address;
        let card = VkDeviceMemoryImageCopy { range: VkDeviceAddressRange { address: to_gpu_va(va), ..region.range }, ..region };
        let info = VkCopyDeviceMemoryImageInfo {
            s_type: VK_STRUCTURE_TYPE_COPY_DEVICE_MEMORY_IMAGE_INFO_KHR,
            p_next: std::ptr::null(),
            image: image.image,
            region_count: 1,
            regions: &card,
        };
        unsafe {
            if to_image {
                let mark = marks::begin_internal(self.cmd, InternalSite::CopyMemoryToImage);
                (vk.fns.cmd_copy_memory_to_image)(self.cmd, &info);
                marks::end(self.cmd, mark);
            } else {
                let mark = marks::begin_internal(self.cmd, InternalSite::CopyImageToMemory);
                (vk.fns.cmd_copy_image_to_memory)(self.cmd, &info);
                marks::end(self.cmd, mark);
            }
        }
        self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
        if !to_image && textures::held(region.range.address, region.range.size) {
            self.gpu_wrote_spans(copy.spans(region.range.address));
        }
    }

    fn copy_images(
        &mut self,
        (src_dxgi, (src, src_image)): (u32, (NativeImageHandle, Arc<NativeImage>)),
        (dst_va, dst_dxgi, (dst, dst_image)): (u64, u32, (NativeImageHandle, Arc<NativeImage>)),
        regions: &[VkImageCopy],
    ) {
        if self.cmd == 0 || regions.is_empty() {
            return;
        }
        self.work_recorded = true;
        if a8_copy::needs_staging(src_dxgi, dst_dxgi, src, dst) {
            let Some(packed) = a8_copy::pack(src, dst, regions) else {
                a8_copy::invalid();
                return;
            };
            let copy = a8_copy::Copy::new(src_image, dst_image, packed, src, dst);
            if self.cut(Hold::A8Copy(Arc::new(copy))) {
                textures::clear_dirty(dst_va, dst.image);
                self.note_readback_image(dst.image);
            } else {
                crate::d3d12x::report_failure("no command buffer to continue a list at an A8 texture copy", false);
            }
            return;
        }
        textures::clear_dirty(dst_va, dst.image);
        self.note_readback_image(dst.image);
        self.run_batch();
        self.end_rendering();
        let Some(vk) = backend::get() else {
            return;
        };
        let mark = marks::begin_internal(self.cmd, InternalSite::CopyImage);
        unsafe {
            (vk.fns.cmd_copy_image)(
                self.cmd,
                src.image,
                VK_IMAGE_LAYOUT_GENERAL,
                dst.image,
                VK_IMAGE_LAYOUT_GENERAL,
                regions.len() as u32,
                regions.as_ptr(),
            );
        }
        marks::end(self.cmd, mark);
        self.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
    }

    #[cfg(test)]
    pub(crate) fn graphics_user(&self) -> &[u32; USER_DATA] {
        &self.graphics_user
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> (u64, u64, bool) {
        (self.draws_recorded, self.dispatches_recorded, self.rendering)
    }

fn pipe_cache_slot(pso: usize) -> usize {
        ((pso >> 6) ^ (pso >> 12)) & (PIPE_CACHE_SLOTS - 1)
    }

fn graphics_words_into(&mut self, pc: &mut [u32; 64], pso: &pipeline::PipelineState) {
        let mut low_filled = false;
        let mut has_low_stage = false;
        let mut has_amp = false;
        for &user in pso.users.iter() {
            if user.kind == pipeline::StageKind::Amplification {
                has_amp = true;
                continue;
            }
            let at = if user.kind == pipeline::StageKind::Pixel { 32 } else { 0 };
            if at == 0 && user.kind != pipeline::StageKind::Compute {
                if low_filled {
                    if !has_low_stage {
                        has_low_stage = pc[..32].iter().any(|&w| w != 0);
                    }
                    if has_low_stage {
                        continue;
                    }
                }
                low_filled = true;
            }
            self.fill_stage_file(&mut pc[at..at + 32], user, true);
        }
        if has_amp {
            let va = self.spill_table(true);
            if va != 0 {
                let table = va - 4 * AMPLIFICATION_LEAD as u64;
                let at = pengvin_shader::spirv::AMPLIFICATION_TABLE as usize;
                pc[at] = table as u32;
                pc[at + 1] = (table >> 32) as u32;
            }
        }
        pc[pengvin_shader::spirv::QUAD_HIDDEN as usize] = u32::from(self.quad_hidden);
    }
}

fn restart_index(format: u32) -> u32 {
    match index_type(format) {
        backend::VK_INDEX_TYPE_UINT16 => 0xffff,
        backend::VK_INDEX_TYPE_UINT8 => 0xff,
        _ => 0xffff_ffff,
    }
}

fn index_type(format: u32) -> u32 {
    match format {
        57 => backend::VK_INDEX_TYPE_UINT16,
        62 => backend::VK_INDEX_TYPE_UINT8,
        _ => backend::VK_INDEX_TYPE_UINT32,
    }
}

fn index_bytes(format: u32) -> u32 {
    match format {
        57 => 2,
        62 => 1,
        _ => 4,
    }
}

impl CommandList {
    fn new_boxed(kind: u32) -> Box<Self> {
        let table = if crate::device::newer() {
            &NEWER_FUNCTIONS
        } else {
            &FUNCTIONS
        };
        Box::new(CommandList {
            object: Object::new(table),
            kind,
            put: std::ptr::null_mut(),
            limit: std::ptr::null_mut(),
            limit_draw: std::ptr::null_mut(),
            limit_api: std::ptr::null_mut(),
            unbiased: std::ptr::null_mut(),
            reserved: [0; 64],
            cpu: [0; 4],
            graphics_headers: [0; 128],
            compute_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            allocator: std::ptr::null(),
            cmd: 0,
            closed: true,
            rendering: false,
            twin_same: None,
            targets: pipeline::Targets::default(),
            graphics: BindPoint::default(),
            compute: BindPoint::default(),
            graphics_layout: None,
            compute_layout: None,
            graphics_user: [0; USER_DATA],
            compute_user: [0; USER_DATA],
            descriptor_heaps: [0; 2],
            cmd_pushed: [0; 64],
            cmd_pushed_bytes: 0,
            cmd_pushed_pso: 0,
            mesh_rows: None,
            applied_dynamic: AppliedDynamic::default(),
            dynamic_dirty: DYN_ALL,
            upload_cur: [(0, 0); 2],
            vertex_buffers: [[0; 4]; VB_SLOTS],
            vertex_buffer_sizes: [0; VB_SLOTS],
            vb_table_va: 0,
            vb_dirty: true,
            index_buffer: BoundIndexBuffer::default(),
            ib_dirty: true,
            rtvs: [None; 8],
            rtv_count: 0,
            dsv: None,
            has_rtv: false,
            targets_dirty_cleared: false,
            viewports: [VkViewport::default(); 16],
            viewport_count: 0,
            scissors: [VkRect2D::default(); 16],
            scissor_count: 0,
            topology: Some(backend::VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST),
            rect_stage: false,
            blend_constants: [0.0; 4],
            stencil_ref_front: 0,
            stencil_ref_back: 0,
            sample_mask: sample_mask::ALL,
            pipeline_after_mask: false,
            quad_hidden: 0,
            quad_on_card: sample_mask::ALL,
            depth_bounds_min: 0.0,
            depth_bounds_max: 1.0,
            depth_bias: None,
            draws_recorded: 0,
            dispatches_recorded: 0,
            calls: 0,
            pass: 0,
            recording: 0,
            queries: Default::default(),
            predicate: Default::default(),
            restart: None,
            kept: Vec::new(),
            gates: Vec::new(),
            batch: None,
            spare_records: Vec::new(),
            seg_work: false,
            opened: Vec::new(),
            barriers: 0,
            dirty_stages: barriers::DirtyStages::ALL,
            used_pages: [0; USED_PAGE_SLOTS],
            compute_resolved: Resolved::new(),
            graphics_resolved: Resolved::new(),
            readback: ReadbackListState::default(),
        graphics_pipe_cache: std::array::from_fn(|_| (0, pipeline::Targets::default(), None)),
            binds: super::last_binds::Binds::kept(),
                bounds: Default::default(),
        mesh_batch: Vec::new(),
        compute_pipe_cache: std::array::from_fn(|_| (0, false, None)),
})
    }
}

pub(crate) extern "win64" fn create_list(
    _: This,
    _node_mask: u32,
    kind: u32,
    allocator_ptr: This,
    initial_pso: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator_ptr.is_null() {
        return E_INVALIDARG;
    }
    let mut l = CommandList::new_boxed(kind);
    l.reset_state(allocator_ptr, initial_pso);
    object::hand_out(LIST, l, iid, &LIST_IIDS, out)
}

#[repr(C)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "win64" fn create_list_x(
    this: This,
    desc: *const ListDesc,
    allocator_ptr: This,
    initial_pso: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    create_list(this, desc.nodes, desc.kind, allocator_ptr, initial_pso, iid, out)
}

extern "win64" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}

extern "win64" fn list_release(this: This) -> u32 {
    object::release_boxed::<CommandList>(this)
}

extern "win64" fn list_type(this: This) -> u32 {
    list(this).kind
}

extern "win64" fn close(this: This) -> HRESULT {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let _closing = pengvin_probe::span!("d3d12x: a command list closes");
    let l = list(this);
    thin::drain(l);
    l.run_batch();
    l.gather_queries();
    l.end_rendering();
    l.quiesce();
    l.record_readbacks();
    if l.cmd != 0
        && let Some(vk) = backend::get()
    {
        vk.end_command_buffer(l.cmd);
    }
    l.flush_draw_counts();
    l.closed = true;
    l.upload_cur = [(0, 0); 2];
    if !l.bounds.is_empty() {
        crate::d3d12x::sync::hold(l.cmd, std::mem::take(&mut l.bounds));
    }
    l.closed = true;
    l.upload_cur = [(0, 0); 2];
    let mut kept = std::mem::take(&mut l.kept);
    kept.reserve(COMPUTE_RESOLVED + GRAPHICS_RESOLVED);
    l.compute_resolved.empty_into(&mut kept);
    l.graphics_resolved.empty_into(&mut kept);
    if !kept.is_empty() {
        crate::d3d12x::sync::hold(l.cmd, kept);
    }
    l.binds.closed(crate::d3d12x::sync::closed(l.cmd));
    S_OK
}

extern "win64" fn reset(this: This, allocator_ptr: This, pipeline_ptr: This) -> HRESULT {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    if allocator_ptr.is_null() {
        return E_INVALIDARG;
    }
    let l = list(this);
    if !l.closed {
        crate::d3d12x::count_draws(l.draws_recorded);
        l.run_batch();
        l.end_rendering();
        if l.cmd != 0
            && let Some(vk) = backend::get()
        {
            vk.end_command_buffer(l.cmd);
        }
    }
    l.reset_state(allocator_ptr, pipeline_ptr);
    S_OK
}

extern "win64" fn reset_x(this: This, allocator_ptr: This, pipeline_ptr: This, _flags: u32) -> HRESULT {
    reset(this, allocator_ptr, pipeline_ptr)
}

extern "win64" fn clear_state(this: This, pipeline_ptr: This) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    l.end_rendering();
    l.clear_predication();
    l.reset_api_state();
    if !pipeline_ptr.is_null() {
        l.set_pipeline(pipeline_ptr);
    }
}

extern "win64" fn draw(this: This, count: u32, instances: u32, first: u32, start: u32) {
    let _suppress = thin::suppress_drain();
    let l = list(this);
    l.record_draw(count, instances, first, start);
}

extern "win64" fn draw_indexed(this: This, count: u32, instances: u32, first: u32, base: i32, start: u32) {
    let _suppress = thin::suppress_drain();
    let l = list(this);
    l.record_draw_indexed(count, instances, first, base, start);
}

extern "win64" fn draw_indexed_x(this: This, va: u64, format: u32, count: u32, offset: u32) {
    let l = list(this);
    l.set_index_buffer_raw(va, count.saturating_add(offset).saturating_mul(index_bytes(format)), format);
    l.record_draw_indexed(count, 1, offset, 0, 0);
}

extern "win64" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    let _suppress = thin::suppress_drain();
    let l = list(this);
    l.record_dispatch(x, y, z);
}

extern "win64" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    const USE_THREAD_DIMENSIONS: u32 = 0x20;
    const W32: u32 = 0x8000;
    let _suppress = thin::suppress_drain();
    let l = list(this);
    if flags & USE_THREAD_DIMENSIONS != 0 {
        l.record_dispatch_threads([x, y, z], flags & W32 != 0);
    } else {
        l.record_dispatch(x, y, z);
    }
}

extern "win64" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
    let _suppress = thin::suppress_drain();
    let l = list(this);
    l.record_dispatch_mesh(x, y, z);
}

extern "win64" fn set_pipeline(this: This, pso: This) {
    staging(this).set_pipeline(pso);
}

extern "win64" fn compute_root_signature(this: This, root: This) {
    list(this).set_root_signature(false, root);
}

extern "win64" fn graphics_root_signature(this: This, root: This) {
    staging(this).set_root_signature(true, root);
}

extern "win64" fn compute_table(this: This, i: u32, handle: u64) {
    list(this).set_root_table(false, i, handle);
}

extern "win64" fn graphics_table(this: This, i: u32, handle: u64) {
    staging(this).set_root_table(true, i, handle);
}

extern "win64" fn compute_constant(this: This, i: u32, v: u32, at: u32) {
    list(this).set_root_u32(false, i, at, v);
}

extern "win64" fn graphics_constant(this: This, i: u32, v: u32, at: u32) {
    staging(this).set_root_u32(true, i, at, v);
}

extern "win64" fn compute_constants(this: This, i: u32, n: u32, v: *const u32, at: u32) {
    if !v.is_null() && n > 0 {
        let slice = unsafe { std::slice::from_raw_parts(v, n as usize) };
        list(this).set_root_constants(false, i, at, slice);
    }
}

extern "win64" fn graphics_constants(this: This, i: u32, n: u32, v: *const u32, at: u32) {
    if !v.is_null() && n > 0 {
        let slice = unsafe { std::slice::from_raw_parts(v, n as usize) };
        staging(this).set_root_constants(true, i, at, slice);
    }
}

extern "win64" fn compute_view(this: This, i: u32, va: u64) {
    list(this).set_root_descriptor(false, i, va);
}

extern "win64" fn graphics_view(this: This, i: u32, va: u64) {
    staging(this).set_root_descriptor(true, i, va);
}

extern "win64" fn descriptor_heaps(this: This, n: u32, heaps_ptr: *const This) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    if heaps_ptr.is_null() {
        return;
    }
    let l = staging(this);
    let heaps = unsafe { std::slice::from_raw_parts(heaps_ptr, n as usize) };
    let mut changed = false;
    for &h in heaps {
        if let Some((kind, start)) = heap::heap_kind_and_start(h) {
            match kind {
                0 if l.descriptor_heaps[0] != start => {
                    l.descriptor_heaps[0] = start;
                    changed = true;
                }
                1 if l.descriptor_heaps[1] != start => {
                    l.descriptor_heaps[1] = start;
                    changed = true;
                }
                _ => {}
            }
        }
    }
    if changed {
        l.graphics.spill_dirty = true;
        l.compute.spill_dirty = true;
        l.cmd_pushed_pso = 0;
    }
}

fn drawn_topology(topology: u32, provider: crate::vk::host::ProviderFacts) -> (Option<u32>, bool) {
    match backend::d3d12_topology_to_vk(topology, provider) {
        None if topology == 17 => (Some(backend::VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST), true),
        next => (next, false),
    }
}

extern "win64" fn topology(this: This, topo: u32) {
    let Some(vk) = backend::get() else {
        return;
    };
    let l = staging(this);
    let (next, rect_stage) = drawn_topology(topo, vk.ctx.host().provider);
    l.rect_stage = rect_stage;
    if l.topology != next {
        l.topology = next;
        l.dynamic_dirty |= DYN_TOPOLOGY;
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d12Viewport {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    min: f32,
    max: f32,
}

extern "win64" fn viewports(this: This, n: u32, vp_ptr: *const D3d12Viewport) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    if vp_ptr.is_null() {
        return;
    }
    let l = list(this);
    let n = (n as usize).min(16);
    let slice = unsafe { std::slice::from_raw_parts(vp_ptr, n) };
    for (k, v) in slice.iter().enumerate() {
        l.viewports[k] = VkViewport {
            x: v.x,
            y: v.y + v.h,
            width: v.w,
            height: -v.h,
            min_depth: v.min,
            max_depth: v.max,
        };
    }
    l.viewport_count = n;
    l.dynamic_dirty |= DYN_VIEWPORT;
}

extern "win64" fn scissors(this: This, n: u32, rect_ptr: *const [i32; 4]) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    if rect_ptr.is_null() {
        return;
    }
    let l = list(this);
    let n = (n as usize).min(16);
    let slice = unsafe { std::slice::from_raw_parts(rect_ptr, n) };
    for (k, r) in slice.iter().enumerate() {
        let x0 = r[0].max(0);
        let y0 = r[1].max(0);
        l.scissors[k] = VkRect2D {
            offset: VkOffset2D { x: x0, y: y0 },
            extent: VkExtent2D {
                width: (r[2] - x0).max(0) as u32,
                height: (r[3] - y0).max(0) as u32,
            },
        };
    }
    l.scissor_count = n;
    l.dynamic_dirty |= DYN_SCISSOR;
}

extern "win64" fn blend_factor(this: This, factor: *const [f32; 4]) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    l.blend_constants = unsafe { factor.as_ref() }.copied().unwrap_or([1.0; 4]);
    l.dynamic_dirty |= DYN_BLEND;
}

extern "win64" fn stencil_ref(this: This, reference: u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    stencil_refs(this, reference, reference);
}

extern "win64" fn stencil_refs(this: This, front: u32, back: u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    if l.stencil_ref_front != front || l.stencil_ref_back != back {
        l.stencil_ref_front = front;
        l.stencil_ref_back = back;
        l.dynamic_dirty |= DYN_STENCIL;
    }
}

extern "win64" fn depth_bounds(this: This, min: f32, max: f32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    if l.depth_bounds_min.to_bits() != min.to_bits() || l.depth_bounds_max.to_bits() != max.to_bits() {
        l.depth_bounds_min = min;
        l.depth_bounds_max = max;
        l.dynamic_dirty |= DYN_DEPTH_BOUNDS;
    }
}

extern "win64" fn depth_bias_x(this: This, bias: i32, clamp: f32, slope: f32, _clip: u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    l.depth_bias = Some((bias as f32, clamp, slope));
    l.dynamic_dirty |= DYN_DEPTH_BIAS;
}

#[repr(C)]
struct IndexView {
    va: u64,
    size: u32,
    format: u32,
}

#[repr(C)]
struct VertexView {
    va: u64,
    size: u32,
    stride: u32,
}

extern "win64" fn index_buffer(this: This, view: *const IndexView) {
    let l = list(this);
    match unsafe { view.as_ref() } {
        Some(v) => l.set_index_buffer_raw(v.va, v.size, v.format),
        None => l.set_index_buffer_raw(0, 0, 0),
    }
}

extern "win64" fn vertex_buffers(this: This, start: u32, n: u32, views_ptr: *const VertexView) {
    let l = list(this);
    if views_ptr.is_null() {
        for k in 0..n {
            l.set_vertex_buffer_single(start + k, 0, 0, 0);
        }
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(views_ptr, n as usize) };
    for (k, v) in slice.iter().enumerate() {
        l.set_vertex_buffer_single(start + k as u32, v.va, v.size, v.stride);
    }
}

pub(crate) fn sync_packed4_target(
    cmd: VkCommandBuffer,
    va: u64,
    native: NativeImageHandle,
    target: textures::Packed4Target,
    mip: u32,
    first_layer: u32,
    layer_count: u32,
) -> bool {
    // Pack a packed4 proxy into its real image now (proxy -> packed) for
    // writers outside pass processing (FSR output in external.rs). Mirrors
    // packed4_to(false) at close_pass.
    let att = BoundAttachment {
        va,
        native: Some(native),
        view: target.view,
        width: native.width,
        height: native.height,
        dxgi_format: 0,
        format: target.format,
        mip,
        first_layer,
        layer_count,
        twin: None,
        stencil_twin: None,
        packed4: Some(target),
    };
    commands::sync_packed4(cmd, &att, false)
}

fn bound_attachment(handle: u64, depth: bool) -> Option<BoundAttachment> {
    let (va, resolved, width, height, dxgi_format, mip, first_layer, layer_count, packed4) =
        views::resolve_rtv_dsv(handle)?;
    let (native, view, format) = match (resolved, packed4) {
        (Some((img, _, _)), Some(p)) => (Some(img), p.view, p.format),
        (Some((img, v, f)), None) => (Some(img), v, f),
        (None, _) => (None, VK_NULL_HANDLE, 0),
    };
    let (twin, stencil_twin) = if depth {
        native.map_or((None, None), |n| textures::twins(va, n.image))
    } else {
        (None, None)
    };
    Some(BoundAttachment {
        va,
        native,
        view,
        width,
        height,
        dxgi_format,
        format,
        mip,
        first_layer,
        layer_count,
        twin,
        stencil_twin,
        packed4,
    })
}

extern "win64" fn targets(this: This, count: u32, rtv_handles: *const u64, single_range: u32, dsv_handle: *const u64) {
    let l = list(this);
    l.pause_rendering();
    let n = (count as usize).min(8);
    if defer_fixed_replay_on() {
        // Deferred fixed-function replay (B10): keep the handles, resolve them at the
        // first draw that needs attachments. Repeated calls before a draw collapse
        // into one resolution; compute-only lists never resolve at all.
        l.pending_rtvs = [0; 8];
        if !rtv_handles.is_null() && n > 0 {
            let base = unsafe { *rtv_handles };
            for k in 0..n {
                l.pending_rtvs[k] = if single_range != 0 {
                    base.wrapping_add((k as u64) * u64::from(heap::RTV_INCREMENT))
                } else {
                    unsafe { *rtv_handles.add(k) }
                };
            }
        }
        l.pending_rtv_count = n as u8;
        l.pending_dsv = if dsv_handle.is_null() {
            None
        } else {
            Some(unsafe { *dsv_handle })
        };
        l.pending_replay = true;
        debug_assert!(!l.rendering, "pending targets while rendering");
        return;
    }
    l.rtvs = [None; 8];
    l.rtv_count = n;
    let mut has_rtv = false;
    if !rtv_handles.is_null() && n > 0 {
        let base = unsafe { *rtv_handles };
        for (k, rtv) in l.rtvs[..n].iter_mut().enumerate() {
            let handle = if single_range != 0 {
                base.wrapping_add((k as u64) * u64::from(heap::RTV_INCREMENT))
            } else {
                unsafe { *rtv_handles.add(k) }
            };
            let att = bound_attachment(handle, false);
            has_rtv |= att.is_some();
            *rtv = att;
        }
    }
    l.has_rtv = has_rtv;
    l.dsv = if dsv_handle.is_null() {
        None
    } else {
        bound_attachment(unsafe { *dsv_handle }, true)
    };
    let next_targets = rendering_targets(&l.rtvs[..l.rtv_count], l.dsv);
    if l.targets != next_targets {
        l.targets = next_targets;
        l.graphics.resolved = UNRESOLVED;
    }
    l.targets_dirty_cleared = false;
}

extern "win64" fn barrier(this: This, n: u32, ptr: *const D3d12ResourceBarrier) -> u32 {
    if n == 0 || ptr.is_null() {
        return 0;
    }
    let l = list(this);
    l.run_batch();
    l.pause_rendering();
    l.barriers += 1;
    l.work_recorded = true;
    let slice = unsafe { std::slice::from_raw_parts(ptr, n as usize) };
    if super::readback::has_targets() {
        const WRITE_STATES: u32 = barriers::STATE_RENDER_TARGET
            | barriers::STATE_UNORDERED_ACCESS
            | barriers::STATE_COPY_DEST
            | barriers::STATE_RESOLVE_DEST;
        for b in slice {
            match b.ty {
                0 if (b.transition.state_before & WRITE_STATES) != 0 => {
                    if let Some(made) = resource::made(b.transition.resource)
                        && let Some(img) = super::readback::image_at_va(made.address)
                    {
                        l.note_readback_image(img);
                    }
                }
                2 => {
                    if b.transition.resource.is_null() {
                        l.readback.null_barrier();
                    } else if let Some(made) = resource::made(b.transition.resource)
                        && let Some(img) = super::readback::image_at_va(made.address)
                    {
                        l.note_readback_image(img);
                    }
                }
                _ => {}
            }
        }
    }
    let queue = l.barrier_queue();
    barriers::record_resource_barriers(l.cmd, queue, slice, &mut l.dirty_stages);
    0
}

extern "win64" fn barrier_groups(this: This, n: u32, groups: *const D3d12BarrierGroup) {
    if n == 0 || groups.is_null() {
        return;
    }
    let l = list(this);
    l.run_batch();
    let paused_pass = l.rendering;
    let empty_range = VkImageSubresourceRange {
        aspect_mask: 0,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    let mut paused_imgs = [(0u64, empty_range, false); 9];
    let mut paused_len = 0usize;
    let mut color_fallback = false;
    let mut depth_fallback = false;
    if paused_pass {
        for att in l.rtvs[..l.rtv_count].iter().flatten() {
            if let Some(n) = att.native
                && n.image != 0
            {
                paused_imgs[paused_len] = (
                    n.image,
                    VkImageSubresourceRange {
                        aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
                        base_mip_level: att.mip,
                        level_count: 1,
                        base_array_layer: att.first_layer,
                        layer_count: att.layer_count.max(1),
                    },
                    false,
                );
                paused_len += 1;
            } else {
                color_fallback = true;
            }
        }
        if let Some(att) = l.dsv {
            if let Some(n) = att.native
                && n.image != 0
            {
                paused_imgs[paused_len] = (
                    n.image,
                    VkImageSubresourceRange {
                        aspect_mask: backend::vk_format_aspect(n.format),
                        base_mip_level: att.mip,
                        level_count: 1,
                        base_array_layer: att.first_layer,
                        layer_count: att.layer_count.max(1),
                    },
                    true,
                );
                paused_len += 1;
            } else {
                depth_fallback = true;
            }
        }
    }
    let paused = barriers::PausedPass {
        color_fallback,
        depth_fallback,
        images: &paused_imgs[..paused_len],
    };
    l.pause_rendering();
    l.barriers += 1;
    l.work_recorded = true;
    let slice = unsafe { std::slice::from_raw_parts(groups, n as usize) };
    let queue = if l.kind == 2 { QueueKind::Compute } else { l.barrier_queue() };
    let mut cleared = Vec::new();
    barriers::record_barrier_groups(l.cmd, slice, queue, paused, &mut l.dirty_stages, &mut cleared);
    if super::readback::has_targets() {
        for img in cleared {
            l.note_readback_image(img);
        }
    }
    // SAFETY: the title passes `n` groups, each of `count` barriers of its type.
}

extern "win64" fn sync_x(this: This, _: u32, _: u32, _: u64, _: u64) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    l.run_batch();
    l.pause_rendering();
    l.barriers += 1;
    l.work_recorded = true;
    barriers::full_barrier(l.cmd);
    l.dirty_stages.clear_all();
}

extern "win64" fn flush_pipeline_x(this: This, _: u32, _: u64, _: usize) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    l.run_batch();
    l.pause_rendering();
    l.barriers += 1;
    l.work_recorded = true;
    barriers::full_barrier(l.cmd);
    l.dirty_stages.clear_all();
}

fn clear_rects(rect_count: u32, rects: *const [i32; 4], w: u32, h: u32) -> Vec<VkRect2D> {
    if rect_count == 0 || rects.is_null() {
        return vec![VkRect2D {
            offset: VkOffset2D { x: 0, y: 0 },
            extent: VkExtent2D { width: w, height: h },
        }];
    }
    unsafe { std::slice::from_raw_parts(rects, rect_count as usize) }
        .iter()
        .filter_map(|r| {
            let x0 = r[0].max(0);
            let y0 = r[1].max(0);
            let x1 = r[2].min(w as i32);
            let y1 = r[3].min(h as i32);
            (x1 > x0 && y1 > y0).then_some(VkRect2D {
                offset: VkOffset2D { x: x0, y: y0 },
                extent: VkExtent2D {
                    width: (x1 - x0) as u32,
                    height: (y1 - y0) as u32,
                },
            })
        })
        .collect()
}

fn clear_attachment(
    l: &mut CommandList,
    att: BoundAttachment,
    depth: bool,
    aspect: u32,
    value: VkClearValue,
    rects: &[VkRect2D],
) -> bool {
    if rects.is_empty() {
        return false;
    }
    let Some(vk) = backend::get() else {
        return false;
    };
    let (Some(begin_fn), Some(end_fn)) = (vk.fns.cmd_begin_rendering, vk.fns.cmd_end_rendering) else {
        return false;
    };
    l.run_batch();
    l.pause_rendering();
    l.work_recorded = true;
    let full = matches!(rects, [r] if r.offset.x == 0 && r.offset.y == 0 && r.extent.width == att.width && r.extent.height == att.height);
    let layers = att.layer_count.max(1);
    let need_twin_in = !full
        || (att.twin.is_some() && aspect & VK_IMAGE_ASPECT_DEPTH_BIT == 0)
        || (att.stencil_twin.is_some() && aspect & VK_IMAGE_ASPECT_STENCIL_BIT == 0);
    if depth && need_twin_in {
        l.twin_to(&att, true);
    }
    l.twin_same = None;
    let packed4 = att.packed4.is_some();
    let predicated = packed4 && l.predicating();
    let mut packed4_bound = false;
    if packed4 {
        l.quiesce();
        packed4_bound = commands::sync_packed4(l.cmd, &att, true);
        if predicated {
            l.title_work_outside();
        }
    }
    if full && !predicated {
        let mut depth_att = CommandList::attachment_info(att.view);
        let mut stencil_att = CommandList::attachment_info(att.view);
        let mut color_att = CommandList::attachment_info(att.view);
        let has_stencil = depth && backend::vk_format_aspect(att.format) & VK_IMAGE_ASPECT_STENCIL_BIT != 0;
        if depth {
            if aspect & VK_IMAGE_ASPECT_DEPTH_BIT != 0 {
                depth_att.load_op = VK_ATTACHMENT_LOAD_OP_CLEAR;
                depth_att.clear_value = value;
            }
            if has_stencil && aspect & VK_IMAGE_ASPECT_STENCIL_BIT != 0 {
                stencil_att.load_op = VK_ATTACHMENT_LOAD_OP_CLEAR;
                stencil_att.clear_value = value;
            }
        } else {
            color_att.load_op = VK_ATTACHMENT_LOAD_OP_CLEAR;
            color_att.clear_value = value;
        }
        let info = VkRenderingInfo {
            s_type: VK_STRUCTURE_TYPE_RENDERING_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            render_area: VkRect2D {
                offset: VkOffset2D { x: 0, y: 0 },
                extent: VkExtent2D { width: att.width, height: att.height },
            },
            layer_count: layers,
            view_mask: 0,
            color_attachment_count: u32::from(!depth),
            p_color_attachments: if depth { std::ptr::null() } else { &color_att },
            p_depth_attachment: if depth { &depth_att } else { std::ptr::null() },
            p_stencil_attachment: if has_stencil { &stencil_att } else { std::ptr::null() },
        };
        unsafe {
            begin_fn(l.cmd, &info);
            end_fn(l.cmd);
        }
    } else {
        let info_att = CommandList::attachment_info(att.view);
        let has_stencil = depth && backend::vk_format_aspect(att.format) & VK_IMAGE_ASPECT_STENCIL_BIT != 0;
        let info = VkRenderingInfo {
            s_type: VK_STRUCTURE_TYPE_RENDERING_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            render_area: VkRect2D {
                offset: VkOffset2D { x: 0, y: 0 },
                extent: VkExtent2D { width: att.width, height: att.height },
            },
            layer_count: layers,
            view_mask: 0,
            color_attachment_count: u32::from(!depth),
            p_color_attachments: if depth { std::ptr::null() } else { &info_att },
            p_depth_attachment: if depth { &info_att } else { std::ptr::null() },
            p_stencil_attachment: if has_stencil { &info_att } else { std::ptr::null() },
        };
        let attachment = VkClearAttachment {
            aspect_mask: aspect,
            color_attachment: 0,
            clear_value: value,
        };
        let clear_rects: Vec<VkClearRect> = rects
            .iter()
            .map(|&rect| VkClearRect {
                rect,
                base_array_layer: 0,
                layer_count: layers,
            })
            .collect();
        unsafe {
            begin_fn(l.cmd, &info);
            let mark = marks::begin_internal(l.cmd, InternalSite::ClearAttachments);
            (vk.fns.cmd_clear_attachments)(l.cmd, 1, &attachment, clear_rects.len() as u32, clear_rects.as_ptr());
            marks::end(l.cmd, mark);
            end_fn(l.cmd);
        }
    }
    l.dirty_stages.mark(if depth {
        barriers::DirtyStages::DEPTH_ATT
    } else {
        barriers::DirtyStages::COLOR_ATT
    });
    if depth && sync_twin(l.cmd, &att, false) {
        l.twin_same = TwinSame::of(l.cmd, &att);
    }
    if packed4 {
        l.quiesce();
        packed4_bound |= commands::sync_packed4(l.cmd, &att, false);
    }
    if packed4_bound {
        l.compute_clobbered();
        l.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
    }
    true
}

extern "win64" fn clear_rtv(this: This, rtv: u64, color_ptr: *const [f32; 4], rect_count: u32, rects: *const [i32; 4]) {
    let l = list(this);
    let color = unsafe { color_ptr.as_ref() }.copied().unwrap_or([0.0; 4]);
    let Some(att) = bound_attachment(rtv, false) else {
        return;
    };
    if att.view == VK_NULL_HANDLE || l.cmd == 0 {
        return;
    }
    if let Some(n) = att.native {
        textures::clear_dirty(att.va, n.image);
        l.note_readback_image(n.image);
    }
    let value = match backend::vk_format_class(att.format) {
        1 => VkClearValue { color: VkClearColorValue { uint32: color.map(|c| c as u32) } },
        2 => VkClearValue { color: VkClearColorValue { int32: color.map(|c| c as i32) } },
        _ => VkClearValue { color: VkClearColorValue { float32: color } },
    };
    if rect_count == 0 || rects.is_null() {
        let full = [VkRect2D {
            offset: VkOffset2D { x: 0, y: 0 },
            extent: VkExtent2D { width: att.width, height: att.height },
        }];
        clear_attachment(l, att, false, VK_IMAGE_ASPECT_COLOR_BIT, value, &full);
    } else {
        let rects = clear_rects(rect_count, rects, att.width, att.height);
        clear_attachment(l, att, false, VK_IMAGE_ASPECT_COLOR_BIT, value, &rects);
    }
}

extern "win64" fn clear_dsv(
    this: This,
    dsv: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    rect_count: u32,
    rects: *const [i32; 4],
) {
    let l = list(this);
    let Some(att) = bound_attachment(dsv, true) else {
        return;
    };
    if att.view == VK_NULL_HANDLE || l.cmd == 0 {
        return;
    }
    let mut aspect = 0u32;
    if flags & 1 != 0 {
        aspect |= VK_IMAGE_ASPECT_DEPTH_BIT;
    }
    if flags & 2 != 0 && backend::vk_format_aspect(att.format) & VK_IMAGE_ASPECT_STENCIL_BIT != 0 {
        aspect |= VK_IMAGE_ASPECT_STENCIL_BIT;
    }
    if aspect == 0 {
        return;
    }
    if let Some(n) = att.native {
        textures::clear_dirty(att.va, n.image);
        l.note_readback_image(n.image);
    }
    let value = VkClearValue {
        depth_stencil: VkClearDepthStencilValue { depth, stencil: u32::from(stencil) },
    };
    if rect_count == 0 || rects.is_null() {
        let full = [VkRect2D {
            offset: VkOffset2D { x: 0, y: 0 },
            extent: VkExtent2D { width: att.width, height: att.height },
        }];
        clear_attachment(l, att, true, aspect, value, &full);
    } else {
        let rects = clear_rects(rect_count, rects, att.width, att.height);
        clear_attachment(l, att, true, aspect, value, &rects);
    }
}

fn clear_uav(l: &mut CommandList, cpu: u64, res: This, value: VkClearColorValue, raw: [u32; 4]) {
    l.work_recorded = true;
    l.run_batch();
    l.end_rendering();
    let Some(made) = resource::made(res) else {
        return;
    };
    let queue = l.barrier_queue();
    if made.desc.dimension < 2 {
        if let Some((va, bytes, stride)) = super::descriptors::read_uav_buffer_range(cpu) {
            let words = (stride / 4).clamp(1, 4) as usize;
            if bytes >= 4 * words as u64 && l.cmd != 0 {
                barriers::uav_pre_clear_barrier(l.cmd, queue, &mut l.dirty_stages);
                l.fill_memory(va, bytes, &raw[..words]);
                barriers::uav_clear_barrier(l.cmd, queue, &mut l.dirty_stages);
            }
        }
        return;
    }
    let Some((native, _)) = textures::lookup(made.address, &made.desc) else {
        return;
    };
    let (Some(vk), true) = (backend::get(), l.cmd != 0) else {
        return;
    };
    let native = vk.descriptors.resolve_uav_clear_image(made.address, native, cpu);
    textures::clear_dirty(made.address, native.image);
    l.note_readback_image(native.image);
    barriers::uav_pre_clear_barrier(l.cmd, queue, &mut l.dirty_stages);
    let range = VkImageSubresourceRange {
        aspect_mask: VK_IMAGE_ASPECT_COLOR_BIT,
        base_mip_level: 0,
        level_count: native.mip_levels,
        base_array_layer: 0,
        layer_count: native.array_layers,
    };
    let mark = marks::begin_internal(l.cmd, InternalSite::ClearColorImage);
    unsafe { (vk.fns.cmd_clear_color_image)(l.cmd, native.image, VK_IMAGE_LAYOUT_GENERAL, &value, 1, &range) };
    marks::end(l.cmd, mark);
    l.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
    barriers::uav_clear_image_barrier(l.cmd, queue, native.image, range, &mut l.dirty_stages);
}

extern "win64" fn clear_uav_uint(this: This, _gpu: u64, cpu: u64, res: This, v: *const [u32; 4], _n: u32, _r: *const [i32; 4]) {
    let vals = unsafe { v.as_ref() }.copied().unwrap_or([0; 4]);
    clear_uav(list(this), cpu, res, VkClearColorValue { uint32: vals }, vals);
}

extern "win64" fn clear_uav_float(this: This, _gpu: u64, cpu: u64, res: This, v: *const [f32; 4], _n: u32, _r: *const [i32; 4]) {
    let vals = unsafe { v.as_ref() }.copied().unwrap_or([0.0; 4]);
    clear_uav(list(this), cpu, res, VkClearColorValue { float32: vals }, vals.map(f32::to_bits));
}

extern "win64" fn copy_buffer_region(this: This, dst: This, dst_off: u64, src: This, src_off: u64, bytes: u64) {
    let (Some(d), Some(s)) = (resource::made(dst), resource::made(src)) else {
        return;
    };
    list(this).copy_memory(d.address.wrapping_add(dst_off), s.address.wrapping_add(src_off), bytes);
}

extern "win64" fn copy_memory_x(this: This, dst: u64, src: u64, bytes: u64, _flags: u32) {
    list(this).copy_memory(dst, src, bytes);
}

extern "win64" fn fill32_x(this: This, dst: u64, bytes: u64, value: u32, _flags: u32) {
    list(this).fill_memory(dst, bytes, &[value]);
}

extern "win64" fn fill64_x(this: This, dst: u64, bytes: u64, value: u64, _flags: u32) {
    list(this).fill_memory(dst, bytes, &[value as u32, (value >> 32) as u32]);
}

extern "win64" fn fill128_x(this: This, dst: u64, bytes: u64, value: *const [u32; 4], _flags: u32) {
    let v = unsafe { value.as_ref() }.copied().unwrap_or([0; 4]);
    list(this).fill_memory(dst, bytes, &v);
}

fn full_copy_regions(src: &NativeImageHandle, dst: &NativeImageHandle, aspect: u32) -> Vec<VkImageCopy> {
    let mips = dst.mip_levels.min(src.mip_levels);
    let layers = dst.array_layers.min(src.array_layers);
    (0..mips)
        .map(|mip| VkImageCopy {
            src_subresource: VkImageSubresourceLayers {
                aspect_mask: aspect,
                mip_level: mip,
                base_array_layer: 0,
                layer_count: layers,
            },
            src_offset: VkOffset3D::default(),
            dst_subresource: VkImageSubresourceLayers {
                aspect_mask: aspect,
                mip_level: mip,
                base_array_layer: 0,
                layer_count: layers,
            },
            dst_offset: VkOffset3D::default(),
            extent: VkExtent3D {
                width: (dst.width >> mip).max(1),
                height: (dst.height >> mip).max(1),
                depth: (dst.depth >> mip).max(1),
            },
        })
        .collect()
}

extern "win64" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    let l = list(this);
    let (Some(d), Some(s)) = (resource::made(dst), resource::made(src)) else {
        return;
    };
    if d.desc.dimension == 1 {
        l.copy_memory(d.address, s.address, d.desc.width.min(s.desc.width));
        return;
    }
    let (Some(_), Some(_)) = (
        textures::ensure_registered(d.address, &d.desc, textures::Claim { call: "a copy of a whole resource into it", mip: 0 }),
        textures::ensure_registered(s.address, &s.desc, textures::Claim { call: "a copy of it whole into a resource", mip: 0 }),
    ) else {
        return;
    };
    let (Some((d_img, d_kept)), Some((s_img, s_kept))) = (textures::lookup_kept(d.address, &d.desc), textures::lookup_kept(s.address, &s.desc)) else {
        return;
    };
    if !textures::whole(d.address, &d.desc) {
        return;
    }
    let regions = full_copy_regions(&s_img, &d_img, backend::vk_format_aspect(d_img.format));
    l.copy_images((s.desc.format, (s_img, s_kept)), (d.address, d.desc.format, (d_img, d_kept)), &regions);
}

extern "win64" fn copy_resource(this: This, dst: This, src: This) {
    copy_resource_x(this, dst, src, 0);
}

fn first_refusal(check: &'static str) -> bool {
    static SAID: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&check) {
        return false;
    }
    said.push(check);
    true
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Footprint {
    offset: u64,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    row_pitch: u32,
}

impl Footprint {
    fn copy_offset(self, [x, y, z]: [u32; 3], elem: u64, block: u32) -> Option<u64> {
        let row = u64::from(z) * u64::from(self.height.div_ceil(block)) + u64::from(y / block);
        let col = u64::from(x / block) * elem;
        self.offset.checked_add(row.checked_mul(u64::from(self.row_pitch))?)?.checked_add(col)
    }
}

#[derive(Clone, Copy)]
struct PlacedCopy {
    row_pitch: u64,
    row_bytes: u64,
    rows: u64,
    slice_pitch: u64,
    slices: u64,
    size: u64,
}

impl PlacedCopy {
    fn new(row_length: u32, image_height: u32, extent: VkExtent3D, elem: u64, block: u32) -> Option<Self> {
        let row_pitch = u64::from(row_length.div_ceil(block)) * elem;
        let row_bytes = u64::from(extent.width.div_ceil(block)) * elem;
        let rows = u64::from(extent.height.div_ceil(block));
        let footprint_rows = u64::from(image_height.div_ceil(block));
        let slices = u64::from(extent.depth);
        if row_bytes == 0 || rows == 0 || slices == 0 || row_bytes > row_pitch || rows > footprint_rows {
            return None;
        }
        let slice_pitch = row_pitch.checked_mul(footprint_rows)?;
        let size = slice_pitch.checked_mul(slices - 1)?
            .checked_add(row_pitch * (rows - 1))?
            .checked_add(row_bytes)?;
        Some(Self { row_pitch, row_bytes, rows, slice_pitch, slices, size })
    }

    fn spans(self, base: u64) -> impl Iterator<Item = (u64, u64)> {
        let (rows, bytes) = if self.row_bytes == self.row_pitch {
            (1, self.row_bytes * self.rows)
        } else {
            (self.rows, self.row_bytes)
        };
        let (slices, bytes) = if bytes == self.slice_pitch { (1, self.size) } else { (self.slices, bytes) };
        (0..slices).flat_map(move |slice| {
            let start = base + slice * self.slice_pitch;
            (0..rows).map(move |row| (start + row * self.row_pitch, bytes))
        })
    }
}

#[cfg(test)]
mod placed_copy_tests {
    use super::{PlacedCopy, VkExtent3D};

    #[test]
    fn cropped_3d_copy_reaches_the_last_slice() {
        let extent = VkExtent3D { width: 4, height: 2, depth: 2 };
        let copy = PlacedCopy::new(64, 8, extent, 4, 1).unwrap();
        assert_eq!(copy.size, 2320);
        assert_eq!(copy.spans(4096).collect::<Vec<_>>(), [(4096, 16), (4352, 16), (6144, 16), (6400, 16)]);
    }

    #[test]
    fn compressed_edge_uses_whole_blocks() {
        let extent = VkExtent3D { width: 8, height: 3, depth: 1 };
        let copy = PlacedCopy::new(64, 12, extent, 16, 4).unwrap();
        assert_eq!(copy.size, 32);
        assert_eq!(copy.spans(0).collect::<Vec<_>>(), [(0, 32)]);
    }

    #[test]
    fn packed_rows_keep_slice_padding_out_of_notifications() {
        let extent = VkExtent3D { width: 64, height: 2, depth: 2 };
        let copy = PlacedCopy::new(64, 8, extent, 4, 1).unwrap();
        assert_eq!(copy.spans(0).collect::<Vec<_>>(), [(0, 512), (2048, 512)]);
        let packed = PlacedCopy::new(64, 2, extent, 4, 1).unwrap();
        assert_eq!(packed.spans(0).collect::<Vec<_>>(), [(0, 1024)]);
    }

    #[test]
    fn invalid_or_overflowing_copy_has_no_range() {
        let extent = VkExtent3D { width: 4, height: 2, depth: 2 };
        assert!(PlacedCopy::new(3, 8, extent, 4, 1).is_none());
        assert!(PlacedCopy::new(u32::MAX, u32::MAX, extent, 4, 1).is_none());
    }
}

#[repr(C)]
struct TextureCopyLocation {
    resource: This,
    ty: u32,
    footprint: Footprint,
}

fn subresource(native: &NativeImageHandle, index: u32) -> (u32, u32, u32) {
    let mips = native.mip_levels.max(1);
    let per_plane = mips * if native.dimension == 4 { 1 } else { native.array_layers.max(1) };
    let all = backend::vk_format_aspect(native.format);
    let (aspect, index) = if all == VK_IMAGE_ASPECT_DEPTH_BIT | VK_IMAGE_ASPECT_STENCIL_BIT {
        if index / per_plane == 0 { (VK_IMAGE_ASPECT_DEPTH_BIT, index) } else { (VK_IMAGE_ASPECT_STENCIL_BIT, index % per_plane) }
    } else {
        (all, index % per_plane)
    };
    (index % mips, index / mips, aspect)
}

#[allow(clippy::too_many_arguments)]
extern "win64" fn copy_texture_region(
    this: This,
    dst: *const TextureCopyLocation,
    dst_x: u32,
    dst_y: u32,
    dst_z: u32,
    src: *const TextureCopyLocation,
    src_box: *const [u32; 6],
) {
    let l = list(this);
    let (Some(dst), Some(src)) = (unsafe { (dst.as_ref(), src.as_ref()) }) else {
        return;
    };
    let (Some(d), Some(s)) = (resource::made(dst.resource), resource::made(src.resource)) else {
        return;
    };
    let bx = unsafe { src_box.as_ref() }.copied();
    match (dst.ty, src.ty) {
        (0, 0) => {
            let (Some(_), Some(_)) = (
                textures::ensure_registered(
                    d.address,
                    &d.desc,
                    textures::Claim { call: "a copy into it from a texture", mip: textures::mip_of(&d.desc, dst.footprint.offset as u32) },
                ),
                textures::ensure_registered(
                    s.address,
                    &s.desc,
                    textures::Claim { call: "a copy from it into a texture", mip: textures::mip_of(&s.desc, src.footprint.offset as u32) },
                ),
            ) else {
                return;
            };
            let (Some((d_img, d_kept)), Some((s_img, s_kept))) = (textures::lookup_kept(d.address, &d.desc), textures::lookup_kept(s.address, &s.desc)) else {
                return;
            };
            let (s_mip, s_layer, _) = subresource(&s_img, src.footprint.offset as u32);
            let (d_mip, d_layer, aspect) = subresource(&d_img, dst.footprint.offset as u32);
            let (src_offset, extent) = match bx {
                Some(b) => (
                    VkOffset3D { x: b[0] as i32, y: b[1] as i32, z: b[2] as i32 },
                    VkExtent3D {
                        width: b[3].saturating_sub(b[0]),
                        height: b[4].saturating_sub(b[1]),
                        depth: b[5].saturating_sub(b[2]),
                    },
                ),
                None => (
                    VkOffset3D::default(),
                    VkExtent3D {
                        width: (s_img.width >> s_mip).max(1),
                        height: (s_img.height >> s_mip).max(1),
                        depth: (s_img.depth >> s_mip).max(1),
                    },
                ),
            };
            // D3D12 copies nothing for an empty box.
            if extent.width == 0 || extent.height == 0 || extent.depth == 0 {
                return;
            }
            if !textures::whole(d.address, &d.desc) {
                return;
            }
            let region = VkImageCopy {
                src_subresource: VkImageSubresourceLayers { aspect_mask: aspect, mip_level: s_mip, base_array_layer: s_layer, layer_count: 1 },
                src_offset,
                dst_subresource: VkImageSubresourceLayers { aspect_mask: aspect, mip_level: d_mip, base_array_layer: d_layer, layer_count: 1 },
                dst_offset: VkOffset3D { x: dst_x as i32, y: dst_y as i32, z: dst_z as i32 },
                extent,
            };
            l.copy_images((s.desc.format, (s_img, s_kept)), (d.address, d.desc.format, (d_img, d_kept)), &[region]);
        }
        (0, 1) | (1, 0) => {
            let to_image = dst.ty == 0;
            let (tex, tex_loc, buf, buf_loc) = if to_image { (d, dst, s, src) } else { (s, src, d, dst) };
            let call = if to_image { "a copy into it from a buffer" } else { "a copy from it into a buffer" };
            let claim = textures::Claim { call, mip: textures::mip_of(&tex.desc, tex_loc.footprint.offset as u32) };
            if textures::ensure_registered(tex.address, &tex.desc, claim).is_none() {
                return;
            }
            let Some((img, desc)) = textures::lookup(tex.address, &tex.desc) else {
                return;
            };
            if to_image && !textures::whole(tex.address, &tex.desc) {
                return;
            }
            let fp = buf_loc.footprint;
            let (mip, layer, aspect) = subresource(&img, tex_loc.footprint.offset as u32);
            let (elem, block) = resource::element(fp.format).or_else(|| resource::element(desc.format)).unwrap_or((4, 1));
            let block = block as u32;
            let (buf_origin, img_offset, extent) = match (to_image, bx) {
                (true, Some(b)) => {
                    (
                        [b[0], b[1], b[2]],
                        VkOffset3D { x: dst_x as i32, y: dst_y as i32, z: dst_z as i32 },
                        VkExtent3D {
                            width: b[3].saturating_sub(b[0]),
                            height: b[4].saturating_sub(b[1]),
                            depth: b[5].saturating_sub(b[2]),
                        },
                    )
                }
                (true, None) => (
                    [0; 3],
                    VkOffset3D { x: dst_x as i32, y: dst_y as i32, z: dst_z as i32 },
                    VkExtent3D { width: fp.width, height: fp.height, depth: fp.depth.max(1) },
                ),
                (false, Some(b)) => {
                    (
                        [dst_x, dst_y, dst_z],
                        VkOffset3D { x: b[0] as i32, y: b[1] as i32, z: b[2] as i32 },
                        VkExtent3D {
                            width: b[3].saturating_sub(b[0]),
                            height: b[4].saturating_sub(b[1]),
                            depth: b[5].saturating_sub(b[2]),
                        },
                    )
                }
                (false, None) => {
                    (
                        [dst_x, dst_y, dst_z],
                        VkOffset3D::default(),
                        VkExtent3D {
                            width: (img.width >> mip).max(1),
                            height: (img.height >> mip).max(1),
                            depth: (img.depth >> mip).max(1),
                        },
                    )
                }
            };
            let refuse = |check: &'static str, native: Option<(u64, u32)>| {
                if first_refusal(check) {
                    tracing::error!(
                        check,
                        to_image,
                        address = format_args!("{:#x}", buf.address),
                        offset = format_args!("{:#x}", fp.offset),
                        row_pitch = fp.row_pitch,
                        height = fp.height,
                        src_box = ?bx,
                        extent = ?(extent.width, extent.height, extent.depth),
                        elem,
                        block,
                        native_elem = ?native.map(|n| n.0),
                        native_block = ?native.map(|n| n.1),
                        frame = crate::frame::current(),
                        "a copy between a placed footprint and a texture is not recorded: a check refused its numbers"
                    );
                }
            };
            let Some(row_length) = (fp.row_pitch / elem as u32).checked_mul(block) else {
                refuse("the row length in texels overflows", None);
                return;
            };
            // The placed format gives the row length in texels. Vulkan uses its own image
            // aspect's element size to stride that row (in particular for stencil).
            let native_format = crate::vk::image::resource_format(desc.format, desc.flags);
            let Some(info) = crate::vk::image::dxgi_format_info(native_format) else {
                refuse("the texture's native format has no element size", None);
                return;
            };
            let native_elem = if aspect == VK_IMAGE_ASPECT_STENCIL_BIT { 1 } else { u64::from(info.element_bytes) };
            let native = Some((native_elem, info.block_dim));
            let Some(copy) = PlacedCopy::new(row_length, fp.height, extent, native_elem, info.block_dim) else {
                refuse("the extent does not fit the footprint, or its size overflows", native);
                return;
            };
            let Some(va) = fp.copy_offset(buf_origin, elem, block).and_then(|offset| buf.address.checked_add(offset)) else {
                refuse("the copy's start address overflows", native);
                return;
            };
            if va.checked_add(copy.size).is_none() {
                refuse("the copy's end address overflows", native);
                return;
            }
            crate::um::reach("the memory of a copy between a buffer and a texture", va, copy.size);
            let region = VkDeviceMemoryImageCopy {
                s_type: VK_STRUCTURE_TYPE_DEVICE_MEMORY_IMAGE_COPY_KHR,
                p_next: std::ptr::null(),
                range: VkDeviceAddressRange { address: va, size: copy.size },
                flags: backend::TITLE_ADDRESS,
                row_length,
                image_height: fp.height,
                subresource: VkImageSubresourceLayers {
                    aspect_mask: aspect,
                    mip_level: mip,
                    base_array_layer: layer,
                    layer_count: 1,
                },
                layout: VK_IMAGE_LAYOUT_GENERAL,
                offset: img_offset,
                extent,
            };
            if to_image {
                textures::clear_dirty(tex.address, img.image);
                l.note_readback_image(img.image);
            }
            if to_image && desc.dimension == 4 && std::env::var_os("PENGVIN_LOG_3D").is_some() {
                static SEEN_3D_CP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u64>>> = std::sync::OnceLock::new();
                let mut seen = SEEN_3D_CP.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new())).lock().unwrap_or_else(|e| e.into_inner());
                if seen.insert(tex.address) {
                    tracing::info!(
                        va = format_args!("{:#x}", tex.address),
                        w = desc.width,
                        h = desc.height,
                        d = desc.depth_or_array_size,
                        fmt = desc.format,
                        fp_fmt = fp.format,
                        row_pitch = fp.row_pitch,
                        fp_h = fp.height,
                        ext = ?(extent.width, extent.height, extent.depth),
                        "LOG_3D_COPY: CopyTextureRegion into 3D"
                    );
                }
            }
            l.copy_buffer_texture(to_image, img, region, copy);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
extern "win64" fn copy_texture_region_x(
    this: This,
    dst: *const TextureCopyLocation,
    dst_x: u32,
    dst_y: u32,
    dst_z: u32,
    src: *const TextureCopyLocation,
    src_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, dst_x, dst_y, dst_z, src, src_box);
}

extern "win64" fn resolve(this: This, dst: This, dst_sub: u32, src: This, src_sub: u32, _format: u32) {
    let l = list(this);
    l.work_recorded = true;
    l.run_batch();
    l.end_rendering();
    let (Some(d), Some(s)) = (resource::made(dst), resource::made(src)) else {
        return;
    };
    let (Some((d_img, _)), Some((s_img, _))) = (textures::lookup(d.address, &d.desc), textures::lookup(s.address, &s.desc)) else {
        return;
    };
    if !textures::whole(d.address, &d.desc) {
        return;
    }
    let (Some(vk), true) = (backend::get(), l.cmd != 0) else {
        return;
    };
    let (s_mip, s_layer, _) = subresource(&s_img, src_sub);
    let (d_mip, d_layer, aspect) = subresource(&d_img, dst_sub);
    textures::clear_dirty(d.address, d_img.image);
    l.note_readback_image(d_img.image);
    let region = VkImageResolve {
        src_subresource: VkImageSubresourceLayers { aspect_mask: aspect, mip_level: s_mip, base_array_layer: s_layer, layer_count: 1 },
        src_offset: VkOffset3D::default(),
        dst_subresource: VkImageSubresourceLayers { aspect_mask: aspect, mip_level: d_mip, base_array_layer: d_layer, layer_count: 1 },
        dst_offset: VkOffset3D::default(),
        extent: VkExtent3D {
            width: (d_img.width >> d_mip).max(1),
            height: (d_img.height >> d_mip).max(1),
            depth: 1,
        },
    };
    let mark = marks::begin_internal(l.cmd, InternalSite::ResolveImage);
    unsafe {
        (vk.fns.cmd_resolve_image)(l.cmd, s_img.image, VK_IMAGE_LAYOUT_GENERAL, d_img.image, VK_IMAGE_LAYOUT_GENERAL, 1, &region);
    }
    marks::end(l.cmd, mark);
    l.dirty_stages.mark(barriers::DirtyStages::TRANSFER);
}

extern "win64" fn execute_indirect_fn(
    this: This,
    signature: This,
    max: u32,
    args: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    indirect::execute_indirect(staging(this), signature, max, args, offset, count, count_offset);
}

const BOP_GPU_TIMESTAMP: u32 = 1;

extern "win64" fn write32(this: This, dst: u64, value: u32, _flush: u32, _flags: u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    list(this).write_marker(dst, &[value], true);
}

extern "win64" fn write64(this: This, dst: u64, value: u64, _flush: u32, flags: u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    if flags == BOP_GPU_TIMESTAMP {
        if list(this).write_clock(dst) {
            return;
        }
    }
    list(this).write_marker(dst, &[value as u32, (value >> 32) as u32], true);
}

extern "win64" fn write32_top(this: This, dst: u64, value: u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    list(this).write_marker(dst, &[value], false);
}

extern "win64" fn write64_top(this: This, dst: u64, value: u64) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    list(this).write_marker(dst, &[value as u32, (value >> 32) as u32], false);
}

extern "win64" fn write32_shader(this: This, dst: u64, value: u32, _stage: u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    list(this).write_marker(dst, &[value], true);
}

#[repr(C)]
struct WriteBufferImmediateParameter {
    dest: u64,
    value: u32,
}

const _: () = assert!(std::mem::size_of::<WriteBufferImmediateParameter>() == 16);
const _: () = assert!(std::mem::offset_of!(WriteBufferImmediateParameter, value) == 8);

extern "win64" fn write_buffer_immediate(this: This, n: u32, params: *const WriteBufferImmediateParameter, modes: *const u32) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    if params.is_null() {
        return;
    }
    let l = list(this);
    for (k, p) in unsafe { std::slice::from_raw_parts(params, n as usize) }.iter().enumerate() {
        let mode = if modes.is_null() { 0 } else { unsafe { *modes.add(k) } };
        l.write_marker(p.dest, &[p.value], mode != 1);
    }
}

// Xbox `AllocateFromCommandAllocatorX` takes two `UINT`s, not 64-bit sizes.
extern "win64" fn allocate_upload(this: This, size: u32, align: u32) -> *mut u8 {
    let l = list(this);
    let va = l.alloc_list_upload(Writer::Cpu, size as usize, align.max(256) as usize);
    if va == 0 {
        return std::ptr::null_mut();
    }
    va as usize as *mut u8
}

/// `D3D12_DISCARD_REGION`: rects (u32, then padding), the rects' address, first subresource, count.
#[repr(C)]
struct DiscardRegion {
    _rects: u32,
    _rect: *const [i32; 4],
    _first: u32,
    _count: u32,
}

/// Slot 55 is taken to be `DiscardResource` by position and arity (2); not proven. Nothing is done on the host.
extern "win64" fn discard_resource(_: This, _: This, _: *const DiscardRegion) {}

extern "win64" fn quiet(_: This) {}
extern "win64" fn quiet1(_: This, _: usize) {}
extern "win64" fn quiet2(_: This, _: usize, _: usize) {}
extern "win64" fn quiet3(_: This, _: usize, _: usize, _: usize) {}
extern "win64" fn quiet6(_: This, _: usize, _: usize, _: usize, _: usize, _: usize, _: usize) {}
extern "win64" fn zero(_: This) -> u32 {
    0
}
extern "win64" fn nop_x(_: This, _: u32) {}
extern "win64" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}
extern "win64" fn write_gds_x(_: This, _offset: u32, _count: u32, _values: *const u32, _flags: u32) {
    warn_once!("WriteGDSX is not supported: the global data share is not written");
}
extern "win64" fn read_gds_x(_: This, _offset: u32, _count: u32, _destination: u64, _flags: u32) {
    warn_once!("ReadGDSX is not supported: its destination is not written");
}
extern "win64" fn msaa_parameters_x(_: This, locations: *const u8, centroid: *const u8, parameters: *const u8) {
    if !locations.is_null() || !centroid.is_null() || !parameters.is_null() {
        warn_once!("RSSetMSAAParametersX is not applied: the standard sample locations stay");
    }
}
extern "win64" fn view_instance_mask(_: This, mask: u32) {
    if mask & !1 != 0 {
        warn_once!("SetViewInstanceMask is not applied: view instancing is not supported");
    }
}
extern "win64" fn shading_rate(_: This, rate: u32, combiners: *const [u32; 2]) {
    let combined = unsafe { combiners.as_ref() }.is_some_and(|c| c.iter().any(|&k| k != 0));
    if rate != 0 || combined {
        warn_once!("variable rate shading is not applied: every pixel is shaded");
    }
}
extern "win64" fn shading_rate_image(_: This, image: This) {
    if !image.is_null() {
        warn_once!("variable rate shading is not applied: every pixel is shaded");
    }
}
extern "win64" fn shading_rate_x(_: This, settings: *const u8) {
    if !settings.is_null() {
        warn_once!("RSSetShadingRateX is not applied: every pixel is shaded");
    }
}
extern "win64" fn sample_mask_x(this: This, mask: u64) {
    if !list(this).mesh_batch.is_empty() { list(this).flush_mesh_batch(); }
    let l = list(this);
    l.sample_mask = mask;
    l.pipeline_after_mask = false;
    if mask != sample_mask::ALL
        && !sample_mask::leaves_pixel_out(mask)
        && backend::get().is_some_and(|vk| vk.quad_mask_on_card().is_none())
    {
        warn_once!("OMSetSampleMaskX: a pixel is left out only where the mask leaves it no sample; a pixel with some of its samples masked is drawn whole");
    }
}

const fn table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    f[0] = list_query as *const ();
    f[2] = list_release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = list_type as *const ();
    f[9] = close as *const ();
    f[10] = reset as *const ();
    f[11] = clear_state as *const ();

    let methods: [(usize, *const ()); 79] = [
        (12, draw as *const ()),
        (13, draw_indexed as *const ()),
        (14, dispatch as *const ()),
        (15, copy_buffer_region as *const ()),
        (16, copy_texture_region as *const ()),
        (17, copy_resource as *const ()),
        (19, resolve as *const ()),
        (20, topology as *const ()),
        (21, viewports as *const ()),
        (22, scissors as *const ()),
        (23, blend_factor as *const ()),
        (24, stencil_ref as *const ()),
        (25, set_pipeline as *const ()),
        (26, barrier as *const ()),
        (27, commands::execute_bundle as *const ()),
        (28, commands::begin_query as *const ()),
        (29, commands::end_query as *const ()),
        (30, commands::resolve_queries as *const ()),
        (31, commands::predication as *const ()),
        (32, descriptor_heaps as *const ()),
        (33, compute_root_signature as *const ()),
        (34, graphics_root_signature as *const ()),
        (35, compute_table as *const ()),
        (36, graphics_table as *const ()),
        (37, compute_constant as *const ()),
        (38, graphics_constant as *const ()),
        (39, compute_constants as *const ()),
        (40, graphics_constants as *const ()),
        (41, compute_view as *const ()),
        (42, graphics_view as *const ()),
        (43, compute_view as *const ()),
        (44, graphics_view as *const ()),
        (45, compute_view as *const ()),
        (46, graphics_view as *const ()),
        (47, index_buffer as *const ()),
        (48, vertex_buffers as *const ()),
        (50, targets as *const ()),
        (51, clear_dsv as *const ()),
        (52, clear_rtv as *const ()),
        (53, clear_uav_uint as *const ()),
        (54, clear_uav_float as *const ()),
        (55, discard_resource as *const ()),
        (56, quiet3 as *const ()),
        (57, quiet3 as *const ()),
        (58, quiet as *const ()),
        (59, quiet3 as *const ()),
        (60, quiet1 as *const ()),
        (61, execute_indirect_fn as *const ()),
        (62, copy_memory_x as *const ()),
        (63, fill32_x as *const ()),
        (64, fill64_x as *const ()),
        (65, fill128_x as *const ()),
        (66, quiet1 as *const ()),
        (67, quiet1 as *const ()),
        (68, quiet1 as *const ()),
        (69, flush_pipeline_x as *const ()),
        (70, depth_bounds as *const ()),
        (71, write32 as *const ()),
        (72, write64 as *const ()),
        (73, commands::wait32 as *const ()),
        (74, commands::wait64 as *const ()),
        (75, quiet1 as *const ()),
        (78, write_gds_x as *const ()),
        (79, read_gds_x as *const ()),
        (80, dispatch_x as *const ()),
        (81, quiet2 as *const ()),
        (82, msaa_parameters_x as *const ()),
        (83, draw_indexed_x as *const ()),
        (84, nop_x as *const ()),
        (85, copy_texture_region_x as *const ()),
        (86, copy_resource_x as *const ()),
        (90, write32_top as *const ()),
        (91, write64_top as *const ()),
        (92, write32_shader as *const ()),
        (93, zero as *const ()),
        (95, quiet as *const ()),
        (96, depth_bias_x as *const ()),
        (97, quiet6 as *const ()),
        (101, driver_hint as *const ()),
    ];
    let mut i = 0;
    while i < methods.len() {
        let (slot, method) = methods[i];
        if newer || slot < 59 {
            f[slot] = method;
        } else if slot >= 61 {
            f[slot - 2] = method;
        }
        i += 1;
    }

    let more: [(usize, *const ()); 16] = [
        (106, quiet as *const ()),
        (109, depth_bounds as *const ()),
        (112, view_instance_mask as *const ()),
        (113, write_buffer_immediate as *const ()),
        (114, quiet1 as *const ()),
        (126, shading_rate as *const ()),
        (127, shading_rate_image as *const ()),
        (128, shading_rate_x as *const ()),
        (129, dispatch_mesh as *const ()),
        (131, sync_x as *const ()),
        (132, sync_x as *const ()),
        (135, quiet2 as *const ()),
        (136, quiet1 as *const ()),
        (137, write32 as *const ()),
        (138, write64 as *const ()),
        (139, reset_x as *const ()),
    ];
    let mut i = 0;
    while i < more.len() {
        let (slot, method) = more[i];
        f[if newer { slot } else { slot - 2 }] = method;
        i += 1;
    }

    if newer {
        f[142] = sample_mask_x as *const ();
        f[146] = barrier_groups as *const ();
        f[147] = stencil_refs as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

pub(crate) static FUNCTIONS: Table<160> = Table(table(false));
pub(crate) static NEWER_FUNCTIONS: Table<160> = Table(table(true));

/// Indirect mesh dispatches use the record kernel: the console runs X groups and ignores Y/Z, while Vulkan reads the title's `[x, 0, 0]` as zero workgroups.
fn can_direct_indirect(kind: u32, va: u64, stride: u64, count_va: u64) -> bool {
    if va == 0 || (va & 3) != 0 || (stride & 3) != 0 {
        return false;
    }
    match kind {
        indirect::ARG_DISPATCH | indirect::ARG_DISPATCH_SINGLE => count_va == 0 && stride >= 12,
        indirect::ARG_DISPATCH_MESH => false,
        indirect::ARG_DRAW => stride >= 16 && (count_va == 0 || (count_va & 3) == 0),
        indirect::ARG_DRAW_INDEXED => stride >= 20 && (count_va == 0 || (count_va & 3) == 0),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn direct_mesh_slices_fit_the_required_groups_and_never_overlap() {
        let out = 128 * 1024u64 * 1024;
        let layout = pengvin_shader::spirv::mesh_fallback::MeshFallbackLayout::new(
            192, 192, pengvin_shader::spirv::MeshTopology::Triangles, 0, 0, 9,
        );
        let stride = layout.group_bytes;
        assert_eq!(super::mesh_fallback_slice_bytes(stride, Some([0, 1, 1]), out), None);
        let req = 274u32;
        assert!(layout.groups_cap(out / 16) < req, "the old fixed 8 MiB slice clamped this draw");
        let slice = super::mesh_fallback_slice_bytes(stride, Some([req, 1, 1]), out).unwrap();
        assert_eq!(slice, (u64::from(req) + 1) * u64::from(stride));
        assert_eq!(layout.groups_cap(slice), req, "the bytes it asked for fit every requested group");
        let mut cursor = 0u64;
        let mut slices = 0;
        while cursor + slice <= out {
            cursor += slice;
            slices += 1;
        }
        assert!(slices >= 15 && cursor <= out);
        let capped = super::mesh_fallback_slice_bytes(stride, Some([10_000, 1, 1]), out).unwrap();
        assert_eq!(capped, out);
        assert_eq!(super::mesh_fallback_slice_bytes(stride, None, out), Some(16 * 1024 * 1024));
    }

    #[test]
    fn direct_indirect_accepts_aligned_native_layouts_and_rejects_unaligned_or_counted_dispatch() {
        use crate::d3d12x::indirect::*;
        assert!(super::can_direct_indirect(ARG_DISPATCH, 0x1000, 12, 0));
        assert!(super::can_direct_indirect(ARG_DISPATCH_SINGLE, 0x1000, 16, 0));
        assert!(!super::can_direct_indirect(ARG_DISPATCH, 0x1000, 12, 0x2000));
        assert!(!super::can_direct_indirect(ARG_DISPATCH, 0x1000, 8, 0));
        assert!(!super::can_direct_indirect(ARG_DISPATCH, 0x1002, 12, 0));

        assert!(!super::can_direct_indirect(ARG_DISPATCH_MESH, 0x1000, 12, 0));
        assert!(!super::can_direct_indirect(ARG_DISPATCH_MESH, 0x1000, 12, 0x2000));

        assert!(super::can_direct_indirect(ARG_DRAW, 0x1000, 16, 0));
        assert!(super::can_direct_indirect(ARG_DRAW, 0x1000, 16, 0x2000));
        assert!(!super::can_direct_indirect(ARG_DRAW, 0x1000, 12, 0));

        assert!(super::can_direct_indirect(ARG_DRAW_INDEXED, 0x1000, 20, 0));
        assert!(super::can_direct_indirect(ARG_DRAW_INDEXED, 0x1000, 20, 0x2000));
        assert!(!super::can_direct_indirect(ARG_DRAW_INDEXED, 0x1000, 16, 0));
        assert!(!super::can_direct_indirect(ARG_DRAW_INDEXED, 0, 20, 0));
    }
    #[test]
    fn a_mesh_dispatch_runs_the_groups_along_x_only() {
        assert_eq!(super::console_mesh_groups(7, 3, 2), [7, 1, 1]);
        assert_eq!(super::console_mesh_groups(5, 1, 1), [5, 1, 1]);
        assert_eq!(super::console_mesh_groups(0, 4, 4), [0, 1, 1]);
    }

    #[test]
    fn const_span_finds_first_and_last_changed_dword() {
        assert_eq!(super::const_span(&[1, 2, 3, 4], &[1, 2, 3, 4]), None);
        assert_eq!(super::const_span(&[], &[]), None);
        assert_eq!(super::const_span(&[1, 2, 3, 4], &[9, 2, 3, 4]), Some((0, 0)));
        assert_eq!(super::const_span(&[1, 2, 3, 4], &[1, 2, 3, 9]), Some((3, 3)));
        assert_eq!(super::const_span(&[1, 2, 3, 4], &[1, 9, 3, 9]), Some((1, 3)));
        assert_eq!(super::const_span(&[1, 2, 3, 4], &[9, 9, 9, 9]), Some((0, 3)));
    }

    #[test]
    fn push_diff_range_tracks_valid_bytes_and_minimal_dirty_span() {
        let mut cur = [0u32; 64];
        let mut next = [0u32; 64];
        next[0] = 10;
        next[5] = 20;

        assert_eq!(super::push_diff_range(&cur, 0, &next, 128), Some((0, 31)));
        assert_eq!(super::push_diff_range(&cur, 0, &next, 256), Some((0, 63)));

        cur[..32].copy_from_slice(&next[..32]);
        assert_eq!(super::push_diff_range(&cur, 128, &next, 128), None);

        assert_eq!(super::push_diff_range(&cur, 128, &next, 256), Some((32, 63)));

        next[4] = 99;
        assert_eq!(super::push_diff_range(&cur, 128, &next, 256), Some((4, 63)));

        cur = next;
        assert_eq!(super::push_diff_range(&cur, 256, &next, 256), None);
        assert_eq!(super::push_diff_range(&cur, 256, &next, 128), None);
        next[7] = 123;
        assert_eq!(super::push_diff_range(&cur, 256, &next, 256), Some((7, 7)));
        next[11] = 456;
        assert_eq!(super::push_diff_range(&cur, 256, &next, 256), Some((7, 11)));
    }

    #[test]
    fn compute_push_words_zeroes_stale_graphics_tail_beyond_compute_span() {
        let pushed: [u32; 64] = std::array::from_fn(|i| 0x100 + i as u32);
        let plain = super::compute_push_words_from(&pushed, None);
        assert_eq!(&plain[..32], &pushed[..32]);
        assert!(plain[32..].iter().all(|&w| w == 0));

        let counted = super::compute_push_words_from(&pushed, Some([64, 1, 1]));
        assert_eq!(&counted[..], &pushed[..35]);
    }

    #[test]
    fn push_diff_range_matches_scalar_across_all_spans_and_bit_positions() {
        fn scalar(cmd_pushed: &[u32; 64], valid_bytes: u32, next: &[u32; 64], bytes: u32) -> Option<(u32, u32)> {
            let n = ((bytes / 4) as usize).min(64);
            let valid = ((valid_bytes / 4) as usize).min(64);
            let mut first = None;
            let mut last = 0usize;
            for i in 0..n {
                if i >= valid || next[i] != cmd_pushed[i] {
                    if first.is_none() {
                        first = Some(i);
                    }
                    last = i;
                }
            }
            first.map(|f| (f as u32, last as u32))
        }

        let base = std::array::from_fn::<u32, 64, _>(|i| (i as u32).wrapping_mul(0x9e37_79b9));
        for bytes in [0u32, 4, 28, 32, 36, 128, 140, 252, 256] {
            for valid_bytes in [0u32, 4, 28, 32, 36, 128, 140, 252, 256] {
                assert_eq!(
                    super::push_diff_range(&base, valid_bytes, &base, bytes),
                    scalar(&base, valid_bytes, &base, bytes),
                    "equal arrays bytes={bytes} valid_bytes={valid_bytes}"
                );
                for bit in [0usize, 1, 7, 8, 15, 31, 32, 34, 62, 63] {
                    let mut next = base;
                    next[bit] ^= 1;
                    assert_eq!(
                        super::push_diff_range(&base, valid_bytes, &next, bytes),
                        scalar(&base, valid_bytes, &next, bytes),
                        "single diff bit={bit} bytes={bytes} valid_bytes={valid_bytes}"
                    );
                }
            }
        }
        for lo in [0usize, 7, 31, 32] {
            for hi in [lo, 8, 33, 63] {
                if hi < lo {
                    continue;
                }
                let mut next = base;
                next[lo] ^= 0x55;
                next[hi] ^= 0xaa;
                assert_eq!(
                    super::push_diff_range(&base, 256, &next, 256),
                    scalar(&base, 256, &next, 256),
                    "pair diff lo={lo} hi={hi}"
                );
            }
        }
    }

    #[test]
    fn dispatch_into_bound_compute_uav_target_with_no_barrier_records_copy() {
        use crate::d3d12x::{RootLayout, RootLocation, RootSlot, UavTableRange};

        let layout = RootLayout {
            params: vec![
                RootSlot {
                    kind: 0,
                    dwords: 1,
                    location: RootLocation::UserSgpr(2),
                },
                RootSlot {
                    kind: 4,
                    dwords: 2,
                    location: RootLocation::UserSgpr(3),
                },
            ],
            uav_tables: vec![UavTableRange {
                param: 0,
                offset: 1,
                count: 2,
            }],
            end: 5,
            spill_dwords: 0,
            memory: false,
        };

        let table_base: u32 = 0x0040_0000;
        let root_uav_va: u64 = 0x0000_0001_2000_0000;
        let mut user = [0u32; 64];
        user[2] = table_base;
        user[3] = root_uav_va as u32;
        user[4] = (root_uav_va >> 32) as u32;

        let target_words: [u32; 8] = [0x1111_2222, 0x0000_0001, 0, 0, 0, 0, 0, 0];
        let mut table_mem = [0u8; 4 * 32];
        for (i, w) in target_words.iter().enumerate() {
            table_mem[32 + i * 4..32 + (i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        let peek_table = |addr: u64, out: &mut [u8]| {
            let base = u64::from(table_base);
            if addr >= base && addr + out.len() as u64 <= base + table_mem.len() as u64 {
                let off = (addr - base) as usize;
                out.copy_from_slice(&table_mem[off..off + out.len()]);
                true
            } else {
                false
            }
        };

        let mut state = super::ReadbackListState::default();
        let mut cuts = Vec::new();
        state.dispatch(
            &layout,
            &user,
            0b11u64,
            peek_table,
            |va| (va == root_uav_va).then_some(0x2002),
            |words| (words == &target_words).then_some(0x1001),
            |param, declared, cap| cuts.push((param, declared, cap)),
        );
        assert!(cuts.is_empty());
        let marked = state.finish(|| vec![0x1001, 0x2002, 0x9999]);
        assert_eq!(marked, vec![(0x2002, true), (0x1001, true)]);

        state.dispatch(
            &layout,
            &user,
            0b11u64,
            peek_table,
            |va| (va == root_uav_va).then_some(0x2002),
            |words| (words == &target_words).then_some(0x1001),
            |_, _, _| {},
        );
        state.written(0x1001);
        let marked2 = state.finish(|| vec![0x1001, 0x2002, 0x9999]);
        assert_eq!(marked2, vec![(0x1001, false), (0x2002, true)]);

        state.dispatch(
            &layout,
            &user,
            0b11u64,
            peek_table,
            |va| (va == root_uav_va).then_some(0x2002),
            |words| (words == &target_words).then_some(0x1001),
            |_, _, _| {},
        );
        state.null_barrier();
        let marked3 = state.finish(|| vec![0x1001, 0x2002, 0x9999]);
        assert_eq!(marked3, vec![(0x1001, false), (0x2002, false), (0x9999, false)]);

        let cut_layout = RootLayout {
            params: vec![RootSlot {
                kind: 0,
                dwords: 1,
                location: RootLocation::UserSgpr(2),
            }],
            uav_tables: vec![
                UavTableRange {
                    param: 0,
                    offset: 0,
                    count: 300,
                },
                UavTableRange {
                    param: 0,
                    offset: 0,
                    count: u32::MAX,
                },
            ],
            end: 3,
            spill_dwords: 0,
            memory: false,
        };
        let mut cuts2 = Vec::new();
        state.dispatch(
            &cut_layout,
            &user,
            0b1u64,
            |_addr, out| {
                out.fill(0);
                true
            },
            |_| None,
            |_| None,
            |param, declared, cap| cuts2.push((param, declared, cap)),
        );
        assert_eq!(cuts2, vec![(0, 300, 256), (0, u32::MAX, 64)]);
    }
}

#[derive(Default)]
struct ReadbackListState {
    written: Vec<backend::VkImage>,
    dispatch_only: Vec<backend::VkImage>,
    null_uav_barrier: bool,
    values: Vec<(u64, u64)>,
}

impl ReadbackListState {
    fn is_empty(&self) -> bool {
        self.written.is_empty()
            && self.dispatch_only.is_empty()
            && !self.null_uav_barrier
            && self.values.is_empty()
    }

    fn clear(&mut self) {
        self.written.clear();
        self.dispatch_only.clear();
        self.null_uav_barrier = false;
        self.values.clear();
    }

    fn value_written(&mut self, dst: u64, bytes: u64) {
        if dst != 0 && bytes != 0 && super::readback::values_copied() {
            self.values.push((dst, bytes));
        }
    }

    fn written(&mut self, img: backend::VkImage) {
        if !self.written.contains(&img) {
            self.written.push(img);
        }
        self.dispatch_only.retain(|&x| x != img);
    }

    fn null_barrier(&mut self) {
        self.null_uav_barrier = true;
        self.dispatch_only.clear();
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        layout: &RootLayout,
        user: &[u32],
        given: u64,
        mut peek: impl FnMut(u64, &mut [u8]) -> bool,
        mut resolve_va: impl FnMut(u64) -> Option<backend::VkImage>,
        mut resolve_desc: impl FnMut(&[u32; 8]) -> Option<backend::VkImage>,
        mut on_uav_range_cut: impl FnMut(usize, u32, u32),
    ) {
        const MAX_BOUNDED_UAV_SLOTS: u32 = 256;
        const MAX_UNBOUNDED_UAV_SLOTS: u32 = 64;
        const DESCRIPTOR_BYTES: usize = 32;

        let mut note = |img: backend::VkImage| {
            if !self.written.contains(&img) && !self.dispatch_only.contains(&img) {
                self.dispatch_only.push(img);
            }
        };

        for (param, slot) in layout.params.iter().enumerate() {
            if slot.kind != 4 || !param_set(given, param) {
                continue;
            }
            let at = match slot.location {
                RootLocation::UserSgpr(at) => at as usize,
                RootLocation::Spill(at) => spill_start(false) + at as usize,
            };
            if let (Some(&lo), Some(&hi)) = (user.get(at), user.get(at + 1)) {
                let va = u64::from(hi) << 32 | u64::from(lo);
                if va != 0
                    && let Some(img) = resolve_va(va)
                {
                    note(img);
                }
            }
        }

        for range in &layout.uav_tables {
            if !param_set(given, range.param) {
                continue;
            }
            let Some(slot) = layout.params.get(range.param) else {
                continue;
            };
            let at = match slot.location {
                RootLocation::UserSgpr(at) => at as usize,
                RootLocation::Spill(at) => spill_start(false) + at as usize,
            };
            let Some(&table_lo) = user.get(at) else {
                continue;
            };
            let table_va = u64::from(table_lo);
            if table_va == 0 {
                continue;
            }
            let (count, bounded_cut) = if range.count == u32::MAX {
                (MAX_UNBOUNDED_UAV_SLOTS, false)
            } else if range.count > MAX_BOUNDED_UAV_SLOTS {
                (MAX_BOUNDED_UAV_SLOTS, true)
            } else {
                (range.count, false)
            };
            if bounded_cut {
                on_uav_range_cut(range.param, range.count, MAX_BOUNDED_UAV_SLOTS);
            }
            let mut stopped_early = false;
            for k in 0..count {
                let slot_va =
                    table_va + u64::from(range.offset.saturating_add(k)) * DESCRIPTOR_BYTES as u64;
                let mut raw = [0u8; DESCRIPTOR_BYTES];
                if !peek(slot_va, &mut raw) {
                    stopped_early = true;
                    break;
                }
                let words: [u32; 8] = std::array::from_fn(|i| {
                    u32::from_le_bytes(raw[4 * i..4 * i + 4].try_into().unwrap())
                });
                if let Some(img) = resolve_desc(&words) {
                    note(img);
                }
            }
            if range.count == u32::MAX && !stopped_early {
                let probe_va = table_va
                    + u64::from(range.offset.saturating_add(MAX_UNBOUNDED_UAV_SLOTS))
                        * DESCRIPTOR_BYTES as u64;
                let mut probe = [0u8; DESCRIPTOR_BYTES];
                if peek(probe_va, &mut probe) {
                    on_uav_range_cut(range.param, u32::MAX, MAX_UNBOUNDED_UAV_SLOTS);
                }
            }
        }
    }

    fn finish(
        &mut self,
        all_uav_targets: impl FnOnce() -> Vec<backend::VkImage>,
    ) -> Vec<(backend::VkImage, bool)> {
        let written = std::mem::take(&mut self.written);
        let dispatch_only = std::mem::take(&mut self.dispatch_only);
        let null_uav_barrier = std::mem::take(&mut self.null_uav_barrier);
        let mut out: Vec<(backend::VkImage, bool)> =
            written.into_iter().map(|img| (img, false)).collect();
        if null_uav_barrier {
            for img in all_uav_targets() {
                if !out.iter().any(|&(x, _)| x == img) {
                    out.push((img, false));
                }
            }
        }
        for img in dispatch_only {
            if !out.iter().any(|&(x, _)| x == img) {
                out.push((img, true));
            }
        }
        out
    }
}

#[cfg(test)]
mod queued_allocator_reset_tests {
    use super::*;

    #[test]
    fn allocator_reset_over_queued_list_keeps_readbacks_and_values_until_submitted_and_drained() {
        let cmd: VkCommandBuffer = 0x1842_0001;
        let (copy_va, val_va) = (0x1842_1000u64, 0x1842_2000u64);
        let (copy_id, val_id) = (0x1842_0011u64, 0x1842_0012u64);
        let sem: crate::d3d12x::backend::VkSemaphore = 0x0018_4201;
        let mut copy_buf = vec![0x55u8; 16];
        let mut val_buf = vec![0x77u8; 16];

        let mut alloc_this: This = std::ptr::null_mut();
        assert_eq!(create_allocator(std::ptr::null(), 0, &ALLOCATOR_IIDS[0], &mut alloc_this), S_OK);
        {
            let a = allocator(alloc_this).expect("allocator");
            let mut p = a.pool.lock().unwrap_or_else(|e| e.into_inner());
            p.family = None;
            p.used_cmds.push(cmd);
        }

        crate::d3d12x::sync::deferred(&[cmd]);
        crate::d3d12x::readback::record_synthetic_for_test(
            cmd,
            copy_va,
            copy_id,
            copy_buf.as_mut_ptr(),
            val_va,
            val_id,
            val_buf.as_mut_ptr(),
        );
        assert!(crate::d3d12x::readback::recorded_on(&[cmd]));

        assert_eq!(allocator_reset(alloc_this), S_OK);
        {
            let a = allocator(alloc_this).expect("allocator");
            let p = a.pool.lock().unwrap_or_else(|e| e.into_inner());
            assert!(p.held_cmds.contains(&cmd), "queued cmd must move to held_cmds");
        }
        assert!(
            crate::d3d12x::readback::recorded_on(&[cmd]),
            "queued allocator reset must keep readback and value recordings alive"
        );
        assert_eq!(
            crate::d3d12x::readback::pooled_counts_for_test(copy_id, val_id),
            (0, 0),
            "staging must not recycle before submission and drain"
        );

        crate::d3d12x::sync::finish_deferred_submit_for_test(&[cmd], 0, (sem, 1));
        assert!(
            !crate::d3d12x::readback::recorded_on(&[cmd]),
            "gone cmd recording is discarded right after on_submitted"
        );
        assert!(
            crate::d3d12x::sync::points(&[cmd]).iter().all(|&p| p == 0),
            "gone discarded cmd forgets SENT points once its deferred submit completes"
        );
        assert_eq!(
            crate::d3d12x::readback::pooled_counts_for_test(copy_id, val_id),
            (0, 0),
            "staging stays alive while submission point is in flight"
        );

        let early = crate::d3d12x::readback::drain_for_test(sem, 0);
        assert!(early.0.is_empty() && early.1.is_empty());
        assert_eq!(crate::d3d12x::readback::pooled_counts_for_test(copy_id, val_id), (0, 0));
        let (copies, vals) = crate::d3d12x::readback::drain_for_test(sem, 1);
        let pooled = crate::d3d12x::readback::pooled_counts_for_test(copy_id, val_id);
        crate::d3d12x::readback::purge_pooled_for_test(copy_id, val_id);
        assert_eq!(copies, [(copy_va, vec![0x55; 4])]);
        assert_eq!(vals, [(val_va, vec![0x77; 4])]);
        assert_eq!(pooled, (1, 1), "staging recycles once after drain");

        allocator_release(alloc_this);
        drop((copy_buf, val_buf));
    }

    #[test]
    fn go_on_preserves_pending_readbacks_until_record_readbacks_or_reset() {
        let mut l = CommandList::new_boxed(0);
        l.closed = false;
        l.cmd = 0x2165_0001;
        l.ib_dirty = false;
        l.cmd_pushed_bytes = 64;
        l.readback.values.push((0x2000_1000, 8));
        l.readback.written(0x1001);
        l.readback.dispatch_only.push(0x1002);

        // `open_batch()` switches `cmd` inside the same submission batch via `go_on()`.
        let mut opened = Vec::new();
        l.switch_cmd(0x2165_0002, |_, cmd| opened.push(cmd));
        assert_eq!(l.cmd, 0x2165_0002);
        assert_eq!(opened, [0x2165_0002]);
        assert!(l.ib_dirty, "per-command-buffer Vulkan state resets on go_on");
        assert_eq!(l.cmd_pushed_bytes, 0);
        assert_eq!(l.readback.values, [(0x2000_1000, 8)]);
        assert_eq!(l.readback.written, [0x1001]);
        assert_eq!(l.readback.dispatch_only, [0x1002]);
        assert!(!l.readback.null_uav_barrier);

        // A null UAV barrier and additional value writes also survive another intra-batch split.
        l.readback.null_barrier();
        l.readback.values.push((0x2000_2000, 4));
        l.switch_cmd(0x2165_0003, |_, cmd| opened.push(cmd));
        assert_eq!(l.cmd, 0x2165_0003);
        assert_eq!(opened, [0x2165_0002, 0x2165_0003]);
        assert!(l.readback.null_uav_barrier);
        assert_eq!(l.readback.values, [(0x2000_1000, 8), (0x2000_2000, 4)]);
        assert_eq!(l.readback.written, [0x1001]);

        // Flushing at `cut()`/`close()` records all accumulated values and targets on the tail cmd.
        let mut recorded_values: Vec<(VkCommandBuffer, Vec<(u64, u64)>)> = Vec::new();
        let mut recorded_copies: Vec<(VkCommandBuffer, Vec<(backend::VkImage, bool)>)> = Vec::new();
        l.record_readbacks_with(
            || true,
            || vec![0x1001, 0x1003],
            |cmd, vals| recorded_values.push((cmd, vals.to_vec())),
            |cmd, marked| recorded_copies.push((cmd, marked.to_vec())),
        );
        assert_eq!(
            recorded_values,
            [(0x2165_0003, vec![(0x2000_1000, 8), (0x2000_2000, 4)])]
        );
        assert_eq!(
            recorded_copies,
            [(0x2165_0003, vec![(0x1001, false), (0x1003, false)])]
        );
        assert!(l.readback.is_empty());

        // Switching after a cut starts clean and emits nothing on an empty flush.
        l.switch_cmd(0x2165_0004, |_, cmd| opened.push(cmd));
        l.record_readbacks_with(
            || true,
            || vec![0x1001, 0x1003],
            |cmd, vals| recorded_values.push((cmd, vals.to_vec())),
            |cmd, marked| recorded_copies.push((cmd, marked.to_vec())),
        );
        assert_eq!(recorded_values.len(), 1);
        assert_eq!(recorded_copies.len(), 1);
        assert!(l.readback.is_empty());

        // Without registered targets, value writes still record and image state clears cleanly.
        l.readback.values.push((0x2000_3000, 4));
        l.readback.written(0x1004);
        l.record_readbacks_with(
            || false,
            Vec::new,
            |cmd, vals| recorded_values.push((cmd, vals.to_vec())),
            |cmd, marked| recorded_copies.push((cmd, marked.to_vec())),
        );
        assert_eq!(recorded_values.last(), Some(&(0x2165_0004, vec![(0x2000_3000, 4)])));
        assert_eq!(recorded_copies.len(), 1);
        assert!(l.readback.is_empty());

        // `reset_state()` clears unrecorded readbacks on command list reset.
        l.readback.values.push((0x2000_4000, 4));
        l.readback.written(0x1005);
        l.reset_state(std::ptr::null(), std::ptr::null());
        assert!(l.readback.is_empty());
    }
}

#[cfg(test)]
pub(crate) fn recycled_upload_addresses(base: usize, table_bytes: usize) -> (u64, u64) {
    let mut alloc: This = std::ptr::null();
    let mut cmd: This = std::ptr::null();
    let null = std::ptr::null();
    assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut alloc), S_OK);
    let a = allocator(alloc).unwrap();
    {
        let mut pool = a.pool.lock().unwrap();
        pool.family = None;
        for (i, slabs) in pool.uploads.iter_mut().enumerate() {
            slabs.free.push((base + i * 16384, 16384));
        }
    }
    assert_eq!(create_list(null, 0, 0, alloc, null, &LIST_IIDS[0], &mut cmd), S_OK);
    let output = list(cmd).gpu_output(4096 + 12);
    assert_eq!(allocator_reset(alloc), S_OK);
    list(cmd).reset_state(alloc, null);
    let table = list(cmd).transient(table_bytes);
    a.pool.lock().unwrap().uploads = Default::default();
    list_release(cmd);
    allocator_release(alloc);
    (output, table)
}

fn warn_once(what: &'static str) {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&what) {
        seen.push(what);
        tracing::warn!("{what}");
    }
}
