use super::{CallSite, Check, Checks, Function};

/// The title's pool-2 GPU heap (`mem_pool2_allocator` `0x1471c2808`, and the ray-tracing
/// sub-heap `gfx_pool2_subheap` `0x148420808`, both of vtable `0x1461883a0`), for
/// `dev.slot2_demand` (`pengvin_hle::slot2`).
#[derive(Debug, Clone, Copy)]
pub struct Slot2 {
    /// Vtable slots 0, 2, 9, 16 and 39, replaced whole: the only functions that take the heap's
    /// lock (`g_MemPool2Lock`, `0x1471bfa88`).
    pub alloc_low: Function,
    pub free: Function,
    pub get_size: Function,
    pub largest_free: Function,
    pub alloc_high: Function,
    /// `0x1461883a0`: its slots 0, 2, 9, 16 and 39, each the address of the function above.
    pub vtable: Words,
    /// `XMemVirtualAlloc(0, size, 0x20003000, 0x283, 0x2404)` at `0x141e1d4d6`, through the
    /// import's jump `0x145f3fcc0`: the heap itself.
    pub heap_call: CallSite,
    /// `call grcGpuHeap_AllocPool2` (`0x14221ad20`) at `0x14248ee5e` in `gfxPipelineCache_Load`:
    /// the shader code section, rcx its size and rdx 0x100.
    pub pipeline_cache_call: CallSite,
}

/// Eight-byte words of the image, at `rva + 8 * slot`.
#[derive(Debug, Clone, Copy)]
pub struct Words {
    pub rva: usize,
    pub slots: [(usize, &'static [u8; 8]); 5],
}

impl Checks for Slot2 {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            alloc_low,
            free,
            get_size,
            largest_free,
            alloc_high,
            vtable,
            heap_call,
            pipeline_cache_call,
        } = self;
        alloc_low.push(group, "alloc_low", out);
        free.push(group, "free", out);
        get_size.push(group, "get_size", out);
        largest_free.push(group, "largest_free", out);
        alloc_high.push(group, "alloc_high", out);
        for (slot, bytes) in vtable.slots {
            out.push(Check {
                group,
                entry: format!("vtable[{slot}]"),
                rva: vtable.rva + 8 * slot,
                expect: bytes,
            });
        }
        heap_call.push(group, "heap_call", out);
        pipeline_cache_call.push(group, "pipeline_cache_call", out);
    }
}
