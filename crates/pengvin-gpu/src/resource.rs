
use std::alloc::Layout;
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, LazyLock, RwLock};

use pengvin_formats::texture;

use crate::object::{
    self, E_INVALIDARG, E_OUTOFMEMORY, HEAP, HRESULT, Iid, Object, RESOURCE, S_OK, Table, This,
    guid,
};

pub(crate) const PAGEABLE_IIDS: [Iid; 3] = [
    guid(
        0x63ee58fb,
        0x1268,
        0x4835,
        [0x86, 0xda, 0xf0, 0x08, 0xce, 0x62, 0xf0, 0xd6],
    ),
    guid(
        0x905db94b,
        0xa00c,
        0x4140,
        [0x9d, 0xf5, 0x2b, 0x64, 0xca, 0x9e, 0xa3, 0x57],
    ),
    guid(
        0xc4fec28f,
        0x7966,
        0x4e95,
        [0x9f, 0x94, 0xf4, 0x31, 0xcb, 0x56, 0xc3, 0xb8],
    ),
];
const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x6b3b2502,
        0x6e51,
        0x45b3,
        [0x90, 0xee, 0x98, 0x84, 0x26, 0x5e, 0x8d, 0xf3],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];
const RESOURCE_IIDS: [Iid; 4] = [
    guid(
        0x696442be,
        0xa72e,
        0x4059,
        [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const KIB_64: u64 = 64 << 10;
const MIB_4: u64 = 4 << 20;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapProperties {
    kind: u32,
    cpu_pages: u32,
    pool: u32,
    creation_nodes: u32,
    visible_nodes: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    size: u64,
    properties: HeapProperties,
    alignment: u64,
    flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResourceDesc {
    pub(crate) dimension: u32,
    pub(crate) alignment: u64,
    pub(crate) width: u64,
    pub(crate) height: u32,
    pub(crate) depth_or_array_size: u16,
    pub(crate) mip_levels: u16,
    pub(crate) format: u32,
    pub(crate) sample_count: u32,
    pub(crate) sample_quality: u32,
    pub(crate) layout: u32,
    pub(crate) flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AllocationInfo {
    size: u64,
    alignment: u64,
}

const _: () = assert!(size_of::<HeapProperties>() == 20);
const _: () = assert!(size_of::<HeapDesc>() == 48);
const _: () = assert!(size_of::<ResourceDesc>() == 56);

const BUFFER: u32 = 1;
const TEXTURE_2D: u32 = 3;
const TEXTURE_3D: u32 = 4;
const HOST_UAV_MIN_WIDTH: u64 = 1280;
const HOST_UAV_MIN_BYTES: u64 = 2 << 20;
const ACCELERATION_STRUCTURE_STATE: u32 = 0x40_0000;
const ACCELERATION_STRUCTURE_FLAG: u32 = 0x100;
/// `None` for 1-bit and video formats; the console adds 116-120 and 189-191.
pub(crate) fn element(format: u32) -> Option<(u64, u64)> {
    Some(match format {
        1..=4 => (16, 1),
        5..=8 => (12, 1),
        9..=22 => (8, 1),
        23..=47 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1),
        118..=120 => (3, 1),
        48..=59 | 68 | 69 | 85 | 86 | 115 => (2, 1),
        60..=65 | 190 => (1, 1),
        70..=72 | 79..=81 => (8, 4),
        73..=78 | 82..=84 | 94..=99 => (16, 4),
        _ => return None,
    })
}

const LAYOUTS_KEPT: usize = 8192;

type Layouts = crate::d3d12x::slot_map::FastMap<(texture::Resource, texture::Pipes), Option<Arc<texture::Texture>>>;

static LAYOUTS: LazyLock<RwLock<Layouts>> = LazyLock::new(|| RwLock::new(Layouts::default()));

pub(crate) fn texture_layout(desc: &ResourceDesc) -> Option<Arc<texture::Texture>> {
    use texture::{Dimension, Resource};
    let dimension = match desc.dimension {
        2 => Dimension::Tex1d,
        3 => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let resource = Resource {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array_size),
        mips: u32::from(desc.mip_levels),
        format: desc.format,
        samples: desc.sample_count,
        layout: desc.layout,
        flags: desc.flags,
    };
    let key = (resource, crate::console::current().pipes());
    if let Some(known) = LAYOUTS.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return known.clone();
    }
    let made = texture::Texture::of(&key.0, key.1).ok().map(Arc::new);
    let mut layouts = LAYOUTS.write().unwrap_or_else(|e| e.into_inner());
    if layouts.len() >= LAYOUTS_KEPT {
        layouts.clear();
    }
    layouts.entry(key).or_insert(made).clone()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleLinearLayout {
    pub width: u32,
    pub height: u32,
    pub element_bytes: u32,
    pub pitch_texels: u32,
    pub pitch_bytes: u64,
    pub copy_bytes: u64,
    pub buffer_bytes: u64,
}

pub(crate) fn console_linear_layout(desc: &ResourceDesc) -> Option<ConsoleLinearLayout> {
    if desc.flags & 0x2 != 0 || desc.flags & 0x5 == 0 || desc.sample_count > 1 {
        return None;
    }
    let t = texture_layout(desc)?;
    let [plane] = t.planes.as_slice() else {
        return None;
    };
    let l = &plane.layout;
    let [mip] = l.mips.as_slice() else {
        return None;
    };
    if !(plane.offset == 0
        && l.desc.dimension == texture::Dimension::Tex2d
        && l.desc.swizzle == texture::Swizzle::LINEAR
        && l.desc.block == 1
        && l.slices == 1)
    {
        return None;
    }
    let width = u32::try_from(desc.width).ok()?;
    let height = desc.height;
    let element_bytes = l.desc.element_bytes;
    let pitch_texels = mip.pitch;
    if width == 0 || height == 0 || element_bytes == 0 || pitch_texels < width {
        return None;
    }
    let pitch_bytes = u64::from(pitch_texels).checked_mul(u64::from(element_bytes))?;
    let row_bytes = u64::from(width).checked_mul(u64::from(element_bytes))?;
    let copy_bytes = u64::from(height - 1)
        .checked_mul(pitch_bytes)?
        .checked_add(row_bytes)?;
    let buffer_bytes = u64::from(height).checked_mul(pitch_bytes)?;
    Some(ConsoleLinearLayout {
        width,
        height,
        element_bytes,
        pitch_texels,
        pitch_bytes,
        copy_bytes,
        buffer_bytes,
    })
}

pub(crate) fn console_linear_row_pitch(desc: &ResourceDesc) -> Option<u64> {
    console_linear_layout(desc).map(|l| l.pitch_bytes)
}

const HEAP_FLAG_ALLOW_DISPLAY: u32 = 0x8;

const fn allow_host_rt_size(heap_flags: u32) -> bool {
    (heap_flags & HEAP_FLAG_ALLOW_DISPLAY) == 0
}

/// Color render targets (`flags & 0x1`) are never streamed; UAV-only ones (`flags & 0x4`) only when 2D, `width >= 1280` and `base_size >= 2 MiB`.
pub(crate) const fn needs_host_footprint(desc: &ResourceDesc, base_size: u64) -> bool {
    if desc.dimension < 2 || desc.flags & 0x2 != 0 {
        return false;
    }
    if desc.flags & 0x1 != 0 {
        return true;
    }
    desc.flags & 0x4 != 0
        && desc.dimension == TEXTURE_2D
        && desc.depth_or_array_size <= 1
        && desc.width >= HOST_UAV_MIN_WIDTH
        && base_size >= HOST_UAV_MIN_BYTES
}

fn footprint(desc: &ResourceDesc) -> Option<AllocationInfo> {
    footprint_with(desc, true)
}

fn footprint_with(desc: &ResourceDesc, allow_host_rt_size: bool) -> Option<AllocationInfo> {
    footprint_with_host_rt(desc, allow_host_rt_size, |d| {
        crate::d3d12x::backend::get().and_then(|vk| vk.render_target_memory_requirements(d))
    })
}

fn footprint_with_host_rt(
    desc: &ResourceDesc,
    allow_host_rt_size: bool,
    host_rt_reqs: impl FnOnce(&ResourceDesc) -> Option<(u64, u64)>,
) -> Option<AllocationInfo> {
    if desc.dimension != BUFFER
        && let Some(t) = texture_layout(desc)
    {
        // The title's streaming asserts when its texture-table sizes disagree with the streamed layout.
        let mut alignment = desc.alignment.max(t.alignment);
        let mut size = t.size;
        // Reserve room for host DCC / tile padding so `create_bound` can bind in place.
        if allow_host_rt_size
            && needs_host_footprint(desc, size)
            && let Some((vk_size, vk_align)) = host_rt_reqs(desc)
        {
            alignment = alignment.max(vk_align);
            size = size.max(vk_size);
        }
        if !alignment.is_power_of_two() {
            return None;
        }
        return Some(AllocationInfo {
            size: size.checked_next_multiple_of(alignment)?,
            alignment,
        });
    }
    let bytes = if desc.dimension == BUFFER {
        desc.width
    } else {
        let (element, block) = element(desc.format)?;
        let (depth, slices) = if desc.dimension == TEXTURE_3D {
            (u64::from(desc.depth_or_array_size), 1)
        } else {
            (1, u64::from(desc.depth_or_array_size))
        };
        let height = u64::from(desc.height);
        let mips = mip_count(desc);
        let mut chain = 0u64;
        for mip in 0..mips.min(64) {
            let w = (desc.width >> mip).max(1).div_ceil(block);
            let h = (height >> mip).max(1).div_ceil(block);
            let d = (depth >> mip).max(1);
            chain = chain.checked_add(w.checked_mul(h)?.checked_mul(d)?.checked_mul(element)?)?;
        }
        chain
            .checked_mul(slices)?
            .checked_mul(u64::from(desc.sample_count.max(1)))?
    };
    if bytes == 0 {
        return None;
    }
    let minimum = if desc.sample_count > 1 { MIB_4 } else { KIB_64 };
    let alignment = desc.alignment.max(minimum);
    if !alignment.is_power_of_two() {
        return None;
    }
    Some(AllocationInfo {
        size: bytes.checked_next_multiple_of(KIB_64)?,
        alignment,
    })
}

/// A format as the host has it. The console's 16-bit depth with stencil
/// (and its typeless views) has no PC format: the 24-bit ones stand in.
fn mip_count(desc: &ResourceDesc) -> u32 {
    let depth = if desc.dimension == TEXTURE_3D {
        u64::from(desc.depth_or_array_size)
    } else {
        1
    };
    match desc.mip_levels {
        0 => {
            64 - desc
                .width
                .max(u64::from(desc.height))
                .max(depth)
                .max(1)
                .leading_zeros()
        }
        n => u32::from(n),
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlacedFootprint {
    pub(crate) offset: u64,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    row_pitch: u32,
}

impl PlacedFootprint {}
const _: () = assert!(size_of::<PlacedFootprint>() == 32);

const NO_FOOTPRINT: PlacedFootprint = PlacedFootprint {
    offset: u64::MAX,
    format: 0,
    width: 0,
    height: 0,
    depth: 0,
    row_pitch: 0,
};

fn subresource(desc: &ResourceDesc, index: u32) -> Option<(PlacedFootprint, u32, u64)> {
    const PITCH: u64 = 256;
    if desc.dimension == BUFFER {
        let footprint = PlacedFootprint {
            offset: 0,
            format: 0,
            width: u32::try_from(desc.width).ok()?,
            height: 1,
            depth: 1,
            row_pitch: u32::try_from(desc.width.next_multiple_of(PITCH)).ok()?,
        };
        return (index == 0).then_some((footprint, 1, desc.width));
    }
    let mips = mip_count(desc);
    let slices = if desc.dimension == TEXTURE_3D {
        1
    } else {
        u32::from(desc.depth_or_array_size).max(1)
    };
    let mip = index % mips;
    let plane = index / mips / slices;
    let depth_stencil = matches!(desc.format, 19..=22 | 44..=47);
    // Each plane contains all the mip levels and array slices. Depth and
    // stencil copies use separate formats and 512-byte row alignment.
    let (format, pitch_alignment) = match (depth_stencil, plane) {
        (true, 0) => (39, 512), // DXGI_FORMAT_R32_TYPELESS
        (true, 1) => (60, 512), // DXGI_FORMAT_R8_TYPELESS
        (false, 0) => (desc.format, PITCH),
        _ => return None,
    };
    let (element, block) = element(format)?;
    let width = (desc.width >> mip).max(1).next_multiple_of(block);
    let height = (u64::from(desc.height) >> mip)
        .max(1)
        .next_multiple_of(block);
    let depth = if desc.dimension == TEXTURE_3D {
        (u32::from(desc.depth_or_array_size) >> mip).max(1)
    } else {
        1
    };
    let row_size = width / block * element;
    let footprint = PlacedFootprint {
        offset: 0,
        format,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        depth,
        row_pitch: u32::try_from(row_size.next_multiple_of(pitch_alignment)).ok()?,
    };
    Some((footprint, u32::try_from(height / block).ok()?, row_size))
}

pub(crate) extern "win64" fn copyable_footprints(
    _: This,
    desc: *const ResourceDesc,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut PlacedFootprint,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    const PLACEMENT: u64 = 512;
    // SAFETY: the title passes a description (null is tolerated).
    let desc = unsafe { desc.as_ref() };
    let mut end = base;
    let mut known = desc.is_some();
    for i in 0..count {
        let one = desc.and_then(|d| subresource(d, first + i));
        let (layout, row_count, row_size) = match one {
            Some((mut footprint, row_count, row_size)) => {
                footprint.offset = end.next_multiple_of(PLACEMENT);
                let pitch = u64::from(footprint.row_pitch);
                let lines = u64::from(row_count) * u64::from(footprint.depth);
                end = footprint.offset + pitch * lines.saturating_sub(1) + row_size;
                (footprint, row_count, row_size)
            }
            None => {
                known = false;
                (NO_FOOTPRINT, u32::MAX, u64::MAX)
            }
        };
        let i = i as usize;
        // SAFETY: each output is null or holds `count` entries.
        unsafe {
            if !layouts.is_null() {
                layouts.add(i).write(layout);
            }
            if !rows.is_null() {
                rows.add(i).write(row_count);
            }
            if !row_sizes.is_null() {
                row_sizes.add(i).write(row_size);
            }
        }
    }
    if !known {
        tracing::warn!(?desc, "no footprint for this resource");
    }
    if !total.is_null() {
        // SAFETY: checked non-null.
        unsafe { total.write(if known { end - base } else { u64::MAX }) };
    }
}

/// Returns a 16-byte value through a hidden first argument.
pub(crate) extern "win64" fn allocation_info(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        // SAFETY: the title passes `count` descriptions.
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    // SAFETY: the caller passes room for the value.
    unsafe { out.write(place(descs.iter(), |_, _| ())) };
    out
}

#[repr(C)]
pub(crate) struct ResourceDesc1 {
    desc: ResourceDesc,
    mip_region: [u32; 3],
}
const _: () = assert!(size_of::<ResourceDesc1>() == 72);

#[repr(C)]
pub(crate) struct AllocationInfo1 {
    offset: u64,
    alignment: u64,
    size: u64,
}

pub(crate) extern "win64" fn allocation_info2(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc1,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    let descs = if descs.is_null() {
        &[][..]
    } else {
        // SAFETY: the title passes `count` descriptions.
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    let total = place(descs.iter().map(|d| &d.desc), |i, info| {
        if !each.is_null() {
            // SAFETY: the title passes room for `count` entries.
            unsafe { each.add(i).write(info) };
        }
    });
    // SAFETY: the caller passes room for the value.
    unsafe { out.write(total) };
    out
}

fn place<'a>(
    descs: impl Iterator<Item = &'a ResourceDesc>,
    mut each: impl FnMut(usize, AllocationInfo1),
) -> AllocationInfo {
    let mut total = AllocationInfo {
        size: 0,
        alignment: KIB_64,
    };
    for (i, desc) in descs.enumerate() {
        let Some(one) = footprint(desc) else {
            tracing::warn!(?desc, "no size for this resource");
            each(
                i,
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size: u64::MAX,
                },
            );
            return AllocationInfo {
                size: u64::MAX,
                alignment: 0,
            };
        };
        tracing::debug!(?desc, ?one, "allocation info");
        let offset = total.size.next_multiple_of(one.alignment);
        each(
            i,
            AllocationInfo1 {
                offset,
                alignment: one.alignment,
                size: one.size,
            },
        );
        total.size = offset + one.size;
        total.alignment = total.alignment.max(one.alignment);
    }
    total
}

pub(crate) struct Memory {
    ptr: NonNull<u8>,
    attributes: Option<u64>,
}

pub(crate) type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
pub(crate) type FreeRoutine = extern "system" fn(*mut c_void, u64);
static ALLOCATOR: std::sync::OnceLock<(AllocRoutine, FreeRoutine)> = std::sync::OnceLock::new();

/// Committed resources take memory from the title's general allocator, which the runtime names before the device exists.
pub fn use_allocator(alloc: AllocRoutine, free: FreeRoutine) {
    let _ = ALLOCATOR.set((alloc, free));
}

/// `from` 0 unmaps; returns false on failure.
pub(crate) type PagePlanner = fn(&[(u64, u64, u64)]) -> PagePlan;

pub struct PagePlan {
    pub apply: Box<dyn FnOnce() -> bool + Send>,
}

static PAGE_PLANNER: std::sync::OnceLock<PagePlanner> = std::sync::OnceLock::new();

pub fn use_page_planner(planner: PagePlanner) {
    let _ = PAGE_PLANNER.set(planner);
}

pub(crate) fn page_planner() -> Option<PagePlanner> {
    PAGE_PLANNER.get().copied()
}

/// Allocation attributes: page size (bits 14-15: 2 MiB pages from 2 MiB up, else 64 KiB), alignment log2 (bits 24-28),
/// memory type (bits 29-32: write-combined for GPU-only heaps, cacheable otherwise); the console runtime's own choice is unknown.
const DEFAULT_HEAP: u32 = 1;

fn resource_attributes(info: AllocationInfo, heap_kind: u32) -> u64 {
    const GRAPHICS_ALLOCATOR: u64 = 128 << 16;
    let pages: u64 = if info.size >= 2 << 20 { 2 } else { 1 };
    let memory: u64 = if heap_kind == DEFAULT_HEAP { 1 } else { 3 };
    let alignment = u64::from(info.alignment.max(1).trailing_zeros());
    GRAPHICS_ALLOCATOR | pages << 14 | alignment << 24 | memory << 29
}

impl Memory {
    fn for_resource(info: AllocationInfo, heap_kind: u32) -> Result<Memory, HRESULT> {
        let Some(&(alloc, _)) = ALLOCATOR.get() else {
            return Memory::new(info, heap_kind == DEFAULT_HEAP);
        };
        let layout = Layout::from_size_align(info.size as usize, info.alignment as usize)
            .ok()
            .ok_or(E_INVALIDARG)?;
        let attributes = resource_attributes(info, heap_kind);
        let ptr =
            NonNull::new(alloc(layout.size(), attributes).cast::<u8>()).ok_or(E_OUTOFMEMORY)?;
        // SAFETY: the allocator handed out `size` bytes.
        unsafe { ptr.as_ptr().write_bytes(0, layout.size()) };
        Ok(Memory {
            ptr,
            attributes: Some(attributes),
        })
    }

    fn new(info: AllocationInfo, card: bool) -> Result<Memory, HRESULT> {
        let size = usize::try_from(info.size)
            .ok()
            .filter(|&n| n > 0)
            .ok_or(E_INVALIDARG)?;
        if !info.alignment.is_power_of_two() || info.alignment > crate::um::CELL as u64 {
            return Err(E_INVALIDARG);
        }
        let at = crate::um::own(size, card, crate::um::Origin::TitleResources).ok_or(E_OUTOFMEMORY)?;
        unsafe { std::ptr::write_bytes(at as *mut u8, 0, size) };
        Ok(Memory {
            ptr: NonNull::new(at as *mut u8).ok_or(E_OUTOFMEMORY)?,
            attributes: None,
        })
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        match (self.attributes, ALLOCATOR.get()) {
            (Some(attributes), Some(&(_, free))) => free(self.ptr.as_ptr().cast(), attributes),
            _ => crate::um::disown(self.ptr.as_ptr() as usize),
        }
    }
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: HeapDesc,
    memory: Memory,
}

pub(crate) extern "win64" fn create_heap(
    _: This,
    desc: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(
        size = desc.size,
        kind = desc.properties.kind,
        flags = format_args!("{:#x}", desc.flags),
        "heap"
    );
    if desc.alignment != 0 && !desc.alignment.is_power_of_two() {
        return E_INVALIDARG;
    }
    let info = AllocationInfo {
        size: desc.size,
        alignment: desc.alignment.max(KIB_64),
    };
    let memory = match Memory::new(info, desc.properties.kind == DEFAULT_HEAP) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    let heap = Box::new(Heap {
        object: Object::new(&HEAP_FUNCTIONS),
        desc,
        memory,
    });
    object::hand_out(HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "win64" fn heap_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(HEAP, iid, object::is(iid, &HEAP_IIDS).then_some(this), out)
}
extern "win64" fn heap_release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "win64" fn heap_desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: `this` is a heap; the title passes room for a description.
        unsafe { out.write((*this.cast::<Heap>()).desc) };
    }
}

enum Backing {
    Committed(Memory),
    Placed { heap: This, offset: u64 },
    Address(*mut u8),
}

impl Drop for Backing {
    fn drop(&mut self) {
        if let Backing::Placed { heap, .. } = *self {
            heap_release(heap);
        }
    }
}

#[repr(C)]
struct Resource {
    object: Object,
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: u32,
    backing: Backing,
    clear: Option<[u32; 5]>,
    residency: u64,
    _hud_usage: Option<crate::d3d12x::usage::Charge>,
}

impl Resource {
    fn data(&self) -> *mut u8 {
        match self.backing {
            Backing::Committed(ref memory) => memory.ptr.as_ptr(),
            Backing::Placed { heap, offset } => unsafe {
                (*heap.cast::<Heap>())
                    .memory
                    .ptr
                    .as_ptr()
                    .add(offset as usize)
            },
            Backing::Address(at) => at,
        }
    }
}

impl Drop for Resource {
    fn drop(&mut self) {
        if self.residency != 0 {
            crate::um::unkeep(self.residency);
        }
        let va = self.data() as u64;
        if self.desc.dimension == BUFFER && self.desc.width != 0 {
            let held = match self.backing {
                Backing::Committed(_) => crate::host_rt::Held::Committed,
                Backing::Placed { .. } => crate::host_rt::Held::Placed,
                Backing::Address(_) => crate::host_rt::Held::Address,
            };
            crate::host_rt::buffer_destroyed(va, self.desc.width, held);
        }
        crate::d3d12x::textures::destroyed(va, &self.desc);
    }
}

fn resource<'a>(this: This) -> &'a Resource {
    unsafe { &*this.cast::<Resource>() }
}

pub(crate) struct Made {
    pub(crate) address: u64,
    pub(crate) desc: ResourceDesc,
}

pub(crate) fn made(this: This) -> Option<Made> {
    if this.is_null()
        || unsafe { *this.cast::<*const ()>() } != RESOURCE_FUNCTIONS.0.as_ptr().cast()
    {
        return None;
    }
    let r = resource(this);
    Some(Made {
        address: r.data() as u64,
        desc: r.desc,
    })
}

#[allow(clippy::too_many_arguments)]
fn hand_out_resource(
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: u32,
    backing: Backing,
    clear: *const c_void,
    state: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let mut resource = Box::new(Resource {
        object: Object::new(&RESOURCE_FUNCTIONS),
        desc,
        heap,
        heap_flags,
        backing,
        clear: (!clear.is_null()).then(|| unsafe { clear.cast::<[u32; 5]>().read_unaligned() }),
        residency: 0,
        _hud_usage: None,
    });
    let acceleration = state & ACCELERATION_STRUCTURE_STATE != 0 || desc.flags & ACCELERATION_STRUCTURE_FLAG != 0;
    if desc.dimension == BUFFER && desc.width != 0 {
        crate::host_rt::note_buffer_allocation(resource.data() as u64, desc.width);
    }
    if desc.dimension == BUFFER && acceleration && desc.width != 0 {
        resource.residency = crate::um::keep(resource.data() as usize, desc.width as usize, crate::um::Keep::Card);
    }
    let info = footprint_with(&resource.desc, allow_host_rt_size(heap_flags));
    resource._hud_usage = info.map(|info| {
        crate::d3d12x::usage::Charge::resource(&desc, acceleration, info.size)
    });
    crate::d3d12x::textures::created_with_size(
        resource.data() as u64,
        &resource.desc,
        info.map(|f| f.size),
    );
    object::hand_out(RESOURCE, resource, iid, &RESOURCE_IIDS, out)
}

pub(crate) extern "win64" fn create_committed(
    _: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    _state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes both descriptions (null is tolerated).
    let (Some(&heap), Some(&desc)) = (unsafe { (heap.as_ref(), desc.as_ref()) }) else {
        return E_INVALIDARG;
    };
    let Some(info) = footprint_with(&desc, allow_host_rt_size(heap_flags)) else {
        tracing::warn!(?desc, "no size for this resource");
        return E_INVALIDARG;
    };

    tracing::debug!(
        dimension = desc.dimension,
        size = info.size,
        heap = heap.kind,
        "committed resource"
    );
    let memory = match Memory::for_resource(info, heap.kind) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    hand_out_resource(
        desc,
        heap,
        heap_flags,
        Backing::Committed(memory),
        clear,
        _state,
        iid,
        out,
    )
}

/// Device method 0x3f8, inferred from the title's calls (title+0x193e1b4): committed resource creation for enhanced barriers.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "win64" fn create_committed3(
    this: This,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    _layout: u32,
    clear: *const c_void,
    _protected: This,
    _castable_count: u32,
    _castable: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    const COMMON: u32 = 0;
    create_committed(this, heap, heap_flags, desc, COMMON, clear, iid, out)
}

struct PagePools {
    last: usize,
    live: BTreeSet<usize>,
}

static PAGE_POOLS: pengvin_probe::Mutex<PagePools> = pengvin_probe::Mutex::new(PagePools {
    last: 0,
    live: BTreeSet::new(),
});

fn page_pools() -> pengvin_probe::MutexGuard<'static, PagePools> {
    PAGE_POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) extern "win64" fn register_page_pool(
    _: This,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> HRESULT {
    if out.is_null() || pages == 0 || !address.is_multiple_of(KIB_64) {
        return E_INVALIDARG;
    }
    tracing::debug!(address = format_args!("{address:#x}"), pages, "page pool");
    let mut pools = page_pools();
    let Some(handle) = pools.last.checked_add(1) else {
        return E_OUTOFMEMORY;
    };
    pools.last = handle;
    pools.live.insert(handle);
    // SAFETY: checked non-null; the title passes room for a handle.
    unsafe { out.write(handle) };
    S_OK
}

pub(crate) extern "win64" fn unregister_page_pool(_: This, handle: usize) -> HRESULT {
    if page_pools().live.remove(&handle) {
        S_OK
    } else {
        E_INVALIDARG
    }
}

/// Device method 0x428: a resource at a title-mapped address, as `CreatePlacedResourceX` with enhanced barriers.
pub(crate) extern "win64" fn create_at_address(
    _: This,
    address: u64,
    desc: *const ResourceDesc,
    layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if address == 0 {
        return E_INVALIDARG;
    }
    if crate::d3d12x::streamed::is_handle(address) {
        let answer = crate::d3d12x::streamed::at_handle(address);
        return object_at_handle(answer, desc, layout, clear, iid, out);
    }
    tracing::debug!(
        address = format_args!("{address:#x}"),
        dimension = desc.dimension,
        width = desc.width,
        layout,
        "resource at an address"
    );
    hand_out_at(desc, Backing::Address(address as *mut u8), clear, iid, out)
}

/// [`create_at_address`] at a streamed texture's handle: a mip handle succeeds with no object; a loaded handle gets the resource at its title memory.
pub(crate) fn object_at_handle(
    answer: crate::d3d12x::streamed::AtHandle,
    desc: ResourceDesc,
    layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    use crate::d3d12x::streamed::AtHandle;
    match answer {
        AtHandle::Mip => {
            if !out.is_null() {
                // SAFETY: the title's out pointer.
                unsafe { out.write(std::ptr::null()) };
            }
            S_OK
        }
        AtHandle::Loaded { memory } => {
            tracing::debug!(
                memory = format_args!("{memory:#x}"),
                dimension = desc.dimension,
                width = desc.width,
                layout,
                "resource at a loaded handle's title memory"
            );
            hand_out_at(desc, Backing::Address(memory as *mut u8), clear, iid, out)
        }
        AtHandle::Refused => E_OUTOFMEMORY,
        AtHandle::Dead => E_INVALIDARG,
    }
}

fn hand_out_at(
    desc: ResourceDesc,
    backing: Backing,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    const DEFAULT: HeapProperties = HeapProperties {
        kind: 1,
        cpu_pages: 0,
        pool: 0,
        creation_nodes: 1,
        visible_nodes: 1,
    };
    hand_out_resource(desc, DEFAULT, 0, backing, clear, 0, iid, out)
}

fn placed_fits_in_heap(
    desc: &ResourceDesc,
    heap_size: u64,
    heap_flags: u32,
    offset: u64,
    host_rt_reqs: impl FnOnce(&ResourceDesc) -> Option<(u64, u64)>,
) -> bool {
    footprint_with_host_rt(desc, allow_host_rt_size(heap_flags), host_rt_reqs).is_some_and(|info| {
        offset.is_multiple_of(info.alignment)
            && offset
                .checked_add(info.size)
                .is_some_and(|end| end <= heap_size)
    })
}

pub(crate) extern "win64" fn create_placed(
    _: This,
    heap: This,
    offset: u64,
    desc: *const ResourceDesc,
    _state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if heap.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our heaps.
    let h = unsafe { &*heap.cast::<Heap>() };
    let fits = placed_fits_in_heap(&desc, h.desc.size, h.desc.flags, offset, |d| {
        crate::d3d12x::backend::get().and_then(|vk| vk.render_target_memory_requirements(d))
    });
    if !fits {
        tracing::warn!(
            ?desc,
            offset,
            heap = h.desc.size,
            "placed resource does not fit"
        );
        return E_INVALIDARG;
    }
    object::add_ref(heap);
    let backing = Backing::Placed { heap, offset };
    hand_out_resource(
        desc,
        h.desc.properties,
        h.desc.flags,
        backing,
        clear,
        _state,
        iid,
        out,
    )
}

extern "win64" fn resource_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        RESOURCE,
        iid,
        object::is(iid, &RESOURCE_IIDS).then_some(this),
        out,
    )
}
extern "win64" fn resource_release(this: This) -> u32 {
    object::release_boxed::<Resource>(this)
}
/// Memory is always mapped; a null `out` only asks for residency.
extern "win64" fn map(this: This, _sub: u32, _read: *const c_void, out: *mut *mut u8) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(resource(this).data()) };
    }
    S_OK
}
extern "win64" fn unmap(this: This, sub: u32, written: *const [usize; 2]) {
    let r = resource(this);
    let at = r.data() as u64;
    let range = unsafe { written.as_ref() }.copied();
    if range.is_some_and(|[begin, end]| end <= begin) {
        return;
    }
    if r.desc.dimension == BUFFER {
        let [begin, end] = range.unwrap_or([0, r.desc.width as usize]);
        crate::d3d12x::textures::rewritten(at + begin as u64, (end - begin) as u64);
    } else {
        crate::d3d12x::textures::subresource_written(at, &r.desc, sub);
    }
}
extern "win64" fn resource_desc(this: This, out: *mut ResourceDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(resource(this).desc) };
    }
}
/// Hidden first argument returns the struct. Memory is unified and cache-coherent: every type is pool L0, default heaps are not CPU-visible.
pub(crate) extern "win64" fn custom_heap_properties(
    out: *mut HeapProperties,
    _: This,
    nodes: u32,
    kind: u32,
) -> *mut HeapProperties {
    const CUSTOM: u32 = 4;
    const NOT_AVAILABLE: u32 = 1;
    const WRITE_BACK: u32 = 3;
    const L0: u32 = 1;
    let nodes = nodes.max(1);
    let cpu_pages = match kind {
        1 => NOT_AVAILABLE,
        2 | 3 => WRITE_BACK,
        _ => 0,
    };
    let properties = HeapProperties {
        kind: CUSTOM,
        cpu_pages,
        pool: if cpu_pages == 0 { 0 } else { L0 },
        creation_nodes: nodes,
        visible_nodes: nodes,
    };
    // SAFETY: the title passes room for the result (null is tolerated).
    if let Some(out) = unsafe { out.as_mut() } {
        *out = properties;
    }
    out
}

extern "win64" fn gpu_address(this: This) -> u64 {
    let r = resource(this);
    let at = r.data() as u64;
    // The console's GPU addresses fit in 40 bits; its ray-tracing builder refuses others.
    #[cfg(feature = "diagnostics")]
    if at >> 40 != 0 {
        static ONCE: [std::sync::Once; 2] = [std::sync::Once::new(), std::sync::Once::new()];
        let backing = match r.backing {
            Backing::Committed(ref m) => format!("committed, attributes {:?}", m.attributes),
            Backing::Placed { offset, .. } => format!("placed in a heap at {offset:#x}"),
            Backing::Address(_) => "at a title address".into(),
        };
        ONCE[usize::from(r.desc.dimension == BUFFER)].call_once(|| {
            tracing::warn!(address = format_args!("{at:#x}"), backing, desc = ?r.desc, "a GPU address above 40 bits")
        });
    }
    at
}
extern "win64" fn heap_properties(
    this: This,
    properties: *mut HeapProperties,
    flags: *mut u32,
) -> HRESULT {
    let r = resource(this);
    // SAFETY: either pointer may be null; otherwise the title passes room.
    unsafe {
        if let Some(p) = properties.as_mut() {
            *p = r.heap;
        }
        if let Some(f) = flags.as_mut() {
            *f = r.heap_flags;
        }
    }
    S_OK
}

/// IUnknown 3, object 4, device child 1, heap 1.
pub(crate) static HEAP_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<HEAP, 24>());
    f[0] = heap_query as *const ();
    f[2] = heap_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = heap_desc as *const (); // 0x40
    Table(f)
};

/// IUnknown 3, object 4, device child 1, resource 10 (7 as on PC, then 3
/// console ones).
pub(crate) static RESOURCE_FUNCTIONS: Table<32> = {
    let mut f = object::d3d12_object(object::missing_table::<RESOURCE, 32>());
    f[0] = resource_query as *const ();
    f[2] = resource_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = map as *const (); // 0x40
    f[9] = unmap as *const (); // 0x48
    f[10] = resource_desc as *const (); // 0x50
    f[11] = gpu_address as *const (); // 0x58
    f[14] = heap_properties as *const (); // 0x70
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(width: u64) -> ResourceDesc {
        ResourceDesc {
            dimension: BUFFER,
            alignment: 0,
            width,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: 0,
            sample_count: 1,
            sample_quality: 0,
            layout: 1,
            flags: 0,
        }
    }

    fn texture(width: u64, height: u32, format: u32, mips: u16) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            width,
            height,
            format,
            mip_levels: mips,
            layout: 0,
            ..buffer(0)
        }
    }

    #[test]
    fn sizes_cover_every_mip() {
        let size = |d: &ResourceDesc| footprint(d).map(|i| i.size);
        assert_eq!(size(&buffer(256)), Some(KIB_64));
        let layout = |d: &ResourceDesc| texture_layout(d).unwrap().size;
        let rgba = texture(256, 256, 28, 0);
        assert_eq!(size(&rgba), Some(layout(&rgba).next_multiple_of(4096)));
        let bc7 = footprint(&texture(512, 512, 98, 10));
        let console = AllocationInfo {
            size: 0x56000,
            alignment: 0x1000,
        };
        assert_eq!(bc7, Some(console));
        assert!(layout(&rgba) >= 4 * (256 * 256 * 4) / 3, "every mip");
        assert_eq!(size(&texture(1024, 1024, 71, 1)), Some(512 << 10));
        assert_eq!(size(&texture(16, 16, 66, 1)), None, "1-bit format");
        let linear = ResourceDesc {
            layout: 1,
            ..texture(100, 60, 28, 1)
        };
        assert_eq!(
            texture_layout(&linear).unwrap().planes[0]
                .layout
                .desc
                .swizzle
                .0,
            0
        );
        let display = ResourceDesc {
            layout: 0x10a,
            ..texture(100, 60, 28, 1)
        };
        assert_eq!(
            texture_layout(&display).unwrap().planes[0]
                .layout
                .desc
                .swizzle
                .0,
            10
        );

        let mut info = AllocationInfo {
            size: 0,
            alignment: 0,
        };
        let descs = [buffer(100), texture(256, 256, 28, 0)];
        allocation_info(&mut info, std::ptr::null(), 0, 2, descs.as_ptr());
        assert_eq!(
            info,
            AllocationInfo {
                size: KIB_64 + size(&descs[1]).unwrap(),
                alignment: KIB_64
            }
        );
        allocation_info(&mut info, std::ptr::null(), 0, 1, &texture(1, 1, 999, 1));
        assert_eq!(info.size, u64::MAX);
    }

    #[test]
    fn upload_footprints_follow_the_pc_rules() {
        let null = std::ptr::null();
        let mut layouts = [NO_FOOTPRINT; 2];
        let (mut rows, mut sizes, mut total) = ([0; 2], [0; 2], 0);
        let mut footprints = |desc: &ResourceDesc, first, count| {
            let (l, r, s) = (layouts.as_mut_ptr(), rows.as_mut_ptr(), sizes.as_mut_ptr());
            copyable_footprints(null, desc, first, count, 0, l, r, s, &mut total);
            (layouts, rows, sizes, total)
        };
        let (l, r, s, t) = footprints(&texture(100, 60, 28, 2), 0, 2);
        assert_eq!((l[0].row_pitch, r[0], s[0]), (512, 60, 400));
        assert_eq!(l[1].offset, (512 * 59 + 400u64).next_multiple_of(512));
        assert_eq!((l[1].width, l[1].height, r[1]), (50, 30, 30));
        assert_eq!(t, l[1].offset + 256 * 29 + 200);
        let (_, r, s, _) = footprints(&texture(64, 64, 71, 1), 0, 1);
        assert_eq!((r[0], s[0]), (16, 128));
        let (_, _, _, t) = footprints(&texture(64, 64, 71, 1), 1, 1);
        assert_eq!(t, u64::MAX, "no second subresource");
    }

    #[test]
    fn depth_stencil_footprints_follow_the_pc_plane_order() {
        let expected = [
            (512, 39, 16, 8),
            (4_608, 39, 8, 4),
            (6_656, 39, 16, 8),
            (10_752, 39, 8, 4),
            (12_800, 60, 16, 8),
            (16_896, 60, 8, 4),
            (18_944, 60, 16, 8),
            (23_040, 60, 8, 4),
        ];
        for format in (19..=22).chain(44..=47) {
            let desc = ResourceDesc {
                depth_or_array_size: 2,
                ..texture(16, 8, format, 2)
            };
            let mut layouts = [NO_FOOTPRINT; 8];
            let (mut rows, mut sizes, mut total) = ([0; 8], [0; 8], 0);
            copyable_footprints(
                std::ptr::null(),
                &desc,
                0,
                8,
                512,
                layouts.as_mut_ptr(),
                rows.as_mut_ptr(),
                sizes.as_mut_ptr(),
                &mut total,
            );

            assert_eq!(
                layouts.map(|l| (l.offset, l.format, l.width, l.height)),
                expected,
                "format {format}"
            );
            assert!(
                layouts.iter().all(|l| l.depth == 1 && l.row_pitch == 512),
                "format {format}"
            );
            assert_eq!(rows, [8, 4, 8, 4, 8, 4, 8, 4], "format {format}");
            assert_eq!(sizes, [64, 32, 64, 32, 16, 8, 16, 8], "format {format}");
            assert_eq!(total, 24_072, "format {format}");
            assert!(subresource(&desc, 8).is_none(), "format {format}");
        }
    }

    #[test]
    fn allow_display_placed_and_footprint_contract_match_at_64mib_boundary() {
        const HEAP_64MIB: u64 = 0x400_0000;
        const OFFSET: u64 = 0x202_0000;
        let host_dcc = |_: &ResourceDesc| Some((0x200_8000, 0x1_0000));

        for format in [28u32, 87u32] {
            let mut rt = texture(3840, 2160, format, 1);
            rt.flags = 0x1;

            let display_info = footprint_with_host_rt(&rt, allow_host_rt_size(HEAP_FLAG_ALLOW_DISPLAY), host_dcc)
                .expect("display footprint");
            assert_eq!(display_info.size, 0x1fe_0000, "format {format}");
            assert_eq!(display_info.alignment, 0x1_0000, "format {format}");
            assert!(
                placed_fits_in_heap(&rt, HEAP_64MIB, HEAP_FLAG_ALLOW_DISPLAY, OFFSET, host_dcc),
                "display heap placement at 0x2020000 must fit (format {format})"
            );

            let regular_info = footprint_with_host_rt(&rt, allow_host_rt_size(0), host_dcc)
                .expect("non-display footprint");
            assert_eq!(regular_info.size, 0x201_0000, "format {format}");
            assert_eq!(regular_info.alignment, 0x1_0000, "format {format}");
            assert!(
                !placed_fits_in_heap(&rt, HEAP_64MIB, 0, OFFSET, host_dcc),
                "non-display heap placement at 0x2020000 must reject overflow (format {format})"
            );
        }
    }
}
