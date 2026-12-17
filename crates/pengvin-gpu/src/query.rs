#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::d3d12x::backend::UnifiedArena;
use crate::object::{self, E_INVALIDARG, E_OUTOFMEMORY, HRESULT, Iid, Object, QUERY_HEAP, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x0d9658ae,
        0xed45,
        0x469e,
        [0xa6, 0x1d, 0x97, 0x0e, 0xc5, 0x83, 0xca, 0xb4],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Desc {
    kind: u32,
    count: u32,
    nodes: u32,
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: Desc,
    results: u64,
}

pub(crate) const OCCLUSION: u32 = 0;
pub(crate) const PIPELINE_STATISTICS: u32 = 2;
pub(crate) const STATISTICS_FIELDS: u64 = 11;

static RESULTS: UnifiedArena = UnifiedArena::new(false, 1 << 20);

fn stride(kind: u32) -> u64 {
    match kind {
        PIPELINE_STATISTICS => 8 * STATISTICS_FIELDS,
        3 => 16,
        7 => 8 * 14,
        _ => 8,
    }
}

pub(crate) fn result(this: This, index: u32) -> Option<(u32, u64, u64)> {
    if this.is_null() {
        return None;
    }
    let heap = unsafe { &*this.cast::<Heap>() };
    if index >= heap.desc.count || heap.results == 0 {
        return None;
    }
    let stride = stride(heap.desc.kind);
    Some((heap.desc.kind, heap.results + stride * u64::from(index), stride))
}

pub(crate) extern "win64" fn create(
    _: This,
    desc: *const Desc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "query heap");
    let bytes = stride(desc.kind) * u64::from(desc.count);
    let Some(results) = RESULTS.alloc(bytes.max(8) as usize, 256) else {
        return E_OUTOFMEMORY;
    };
    unsafe { std::ptr::write_bytes(results as *mut u8, 0, bytes as usize) };
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        results: results as u64,
    });
    object::hand_out(QUERY_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "win64" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUERY_HEAP,
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}
extern "win64" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

pub(crate) static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<QUERY_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};
