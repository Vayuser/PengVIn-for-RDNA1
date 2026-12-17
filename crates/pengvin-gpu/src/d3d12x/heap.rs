//! 32-byte `CBV_SRV_UAV` slots, 16-byte `SAMPLER`, 64-byte `RTV`/`DSV` (`RtvDsvRecord`); `GPU VA == CPU VA`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::d3d12x::backend::UnifiedArena;
use crate::d3d12x::descriptors::slot;
use crate::object::{
    self, DESCRIPTOR_HEAP, E_INVALIDARG, E_OUTOFMEMORY, HRESULT, Iid, Object, Table, This, guid,
};
use crate::resource::PAGEABLE_IIDS;

pub(crate) use crate::d3d12x::descriptors::{RTV_INCREMENT, increment};

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

static HEAP_ARENA: UnifiedArena = UnifiedArena::new(false, 64 << 20);

#[repr(C)]
struct DescriptorHeap {
    object: Object,
    desc: [u32; 4],
    start: u64,
}

impl Drop for DescriptorHeap {
    fn drop(&mut self) {
        slot::heap_destroyed(self.desc, self.start);
    }
}

fn heap<'a>(this: This) -> &'a DescriptorHeap {
    unsafe { &*this.cast::<DescriptorHeap>() }
}

pub(crate) fn heap_kind_and_start(this: This) -> Option<(u32, u64)> {
    if this.is_null() {
        return None;
    }
    let h = heap(this);
    Some((h.desc[0], h.start))
}

extern "win64" fn heap_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        DESCRIPTOR_HEAP,
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}

extern "win64" fn heap_release(this: This) -> u32 {
    object::release_boxed::<DescriptorHeap>(this)
}

extern "win64" fn heap_desc(this: This, out: *mut [u32; 4]) {
    if !out.is_null() {
        unsafe { out.write(heap(this).desc) };
    }
}

extern "win64" fn heap_start(this: This) -> u64 {
    heap(this).start
}

pub(crate) static HEAP_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = heap_query as *const ();
    f[2] = heap_release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = heap_desc as *const ();
    f[9] = heap_start as *const ();
    f[10] = heap_start as *const ();
    Table(f)
};

pub(crate) extern "win64" fn create_heap(
    _: This,
    desc_ptr: *const [u32; 4],
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(step) = increment(desc[0]) else {
        return E_INVALIDARG;
    };
    let size = u64::from(step) * u64::from(desc[1].max(1));
    // Xbox placed-heap extension: two u64s (va, size) follow the 16-byte `D3D12_DESCRIPTOR_HEAP_DESC` when non-zero.
    let placement = unsafe { desc_ptr.add(1).cast::<[u64; 2]>().read_unaligned() };
    let placed = placement[0] >= 0x1_0000 && placement[1] == size;
    let start = if placed {
        if desc[0] <= 1 && placement[0] >= 1 << 32 {
            static ABOVE: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
            ABOVE[desc[0] as usize].call_once(|| {
                tracing::warn!(
                    kind = desc[0],
                    va = format_args!("{:#x}", placement[0]),
                    size,
                    "a shader-visible descriptor heap is placed above 4 GiB: shaders receive only its low 32 bits"
                );
            });
        }
        placement[0]
    } else {
        match HEAP_ARENA.alloc(size as usize, 256) {
            Some(at) => {
                unsafe { std::ptr::write_bytes(at as *mut u8, 0, size as usize) };
                at as u64
            }
            None => return E_OUTOFMEMORY,
        }
    };
    slot::heap_created(desc, start, size, placed);
    let h = Box::new(DescriptorHeap {
        object: Object::new(&HEAP_FUNCTIONS),
        desc,
        start,
    });
    object::hand_out(DESCRIPTOR_HEAP, h, iid, &HEAP_IIDS, out)
}

pub(crate) extern "win64" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind).unwrap_or(0)
}

pub(crate) extern "win64" fn copy_simple(
    _: This,
    count: u32,
    dst: u64,
    src: u64,
    kind: u32,
) {
    slot::copy_slots_simple(count, dst, src, kind);
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "win64" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    if increment(kind).is_none()
        || dst_starts.is_null()
        || src_starts.is_null()
        || dst_ranges == 0
        || src_ranges == 0
    {
        return;
    }
    let (dst_starts, src_starts) = unsafe {
        (
            std::slice::from_raw_parts(dst_starts, dst_ranges as usize),
            std::slice::from_raw_parts(src_starts, src_ranges as usize),
        )
    };
    let sizes = |ptr: *const u32, n: usize| -> Vec<u32> {
        if ptr.is_null() {
            vec![1; n]
        } else {
            unsafe { std::slice::from_raw_parts(ptr, n) }.to_vec()
        }
    };
    let dst_sizes = sizes(dst_sizes, dst_starts.len());
    let src_sizes = sizes(src_sizes, src_starts.len());
    slot::copy_slot_ranges(dst_starts, &dst_sizes, src_starts, &src_sizes, kind);
}
