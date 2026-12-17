use super::{AllocatorPool, CommandList, allocator, list, warn_once};
use crate::d3d12x::backend::{
    self, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
    VK_SHADER_STAGE_ALL, VkCommandBuffer, VkDeviceAddressRange, VkQueryPool,
    VkStridedDeviceAddressRange,
};
use crate::d3d12x::barriers;
use crate::d3d12x::kernels::{self, Kernel};
use crate::object::This;
use crate::um::to_gpu_va;
use crate::vk::ffi::VkUmWaitTagRADV;
use crate::{query, resource};

const OCCLUSION_SLOTS: u32 = 1024;
const STATISTICS_SLOTS: u32 = 64;
const GRAPHICS_STATISTICS: u32 = 0x7ff;
const COMPUTE_STATISTICS: u32 = 0x400;
const COMPUTE_FIELD: u64 = 10;

const QUERY_OCCLUSION: u32 = 0;
const QUERY_BINARY_OCCLUSION: u32 = 1;
const QUERY_PIPELINE_STATISTICS: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Counter {
    Occlusion,
    GraphicsStatistics,
    ComputeStatistics,
}

impl Counter {
    fn width(self) -> u64 {
        match self {
            Counter::GraphicsStatistics => query::STATISTICS_FIELDS,
            _ => 1,
        }
    }
}

pub(super) struct QuerySlab {
    counter: Counter,
    pool: VkQueryPool,
    size: u32,
    next: u32,
}

pub(super) type Slot = (VkQueryPool, u32);

struct Active {
    heap: usize,
    index: u32,
    binary: bool,
    segments: Vec<Slot>,
}

struct Ended {
    destination: u64,
    counter: Counter,
    binary: bool,
    segments: Vec<Slot>,
}

#[derive(Default)]
pub(super) struct Queries {
    occlusion: Vec<Active>,
    statistics: Vec<Active>,
    occlusion_open: Option<Slot>,
    statistics_open: Option<Slot>,
    ended: Vec<Ended>,
}

#[derive(Default)]
pub(super) struct Predicate {
    value: u64,
    open: bool,
}

const RECORD_ARGS_CAP: usize = 64;
const _: () = assert!(size_of::<kernels::RecordArgs>() <= RECORD_ARGS_CAP);
const _: () = assert!(size_of::<kernels::MeshArgs>() <= RECORD_ARGS_CAP);

pub(super) struct Recorded {
    kernel: Kernel,
    args: [u8; RECORD_ARGS_CAP],
    args_len: u8,
    max: u32,
}

pub(super) struct Batch {
    cmd: VkCommandBuffer,
    vk: &'static backend::VkBackend,
    records: Vec<Recorded>,
}

pub(super) fn reset_query_pools(pool: &mut AllocatorPool) {
    let Some(vk) = backend::get() else {
        return;
    };
    for slab in &mut pool.query_pools {
        if slab.next > 0 {
            vk.reset_query_pool(slab.pool, slab.size);
            slab.next = 0;
        }
    }
}

pub(super) fn destroy_query_pools(pool: &mut AllocatorPool) {
    let Some(vk) = backend::get() else {
        return;
    };
    for slab in pool.query_pools.drain(..) {
        vk.destroy_query_pool(slab.pool);
    }
}

impl super::CommandAllocator {
    fn query_slot(&self, counter: Counter) -> Option<Slot> {
        let mut p = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slab) = p.query_pools.iter_mut().find(|s| s.counter == counter && s.next < s.size) {
            slab.next += 1;
            return Some((slab.pool, slab.next - 1));
        }
        let vk = backend::get()?;
        let (kind, size, statistics) = match counter {
            Counter::Occlusion => (backend::VK_QUERY_TYPE_OCCLUSION, OCCLUSION_SLOTS, 0),
            Counter::GraphicsStatistics => {
                (backend::VK_QUERY_TYPE_PIPELINE_STATISTICS, STATISTICS_SLOTS, GRAPHICS_STATISTICS)
            }
            Counter::ComputeStatistics => {
                (backend::VK_QUERY_TYPE_PIPELINE_STATISTICS, STATISTICS_SLOTS, COMPUTE_STATISTICS)
            }
        };
        let pool = vk.create_query_pool(kind, size, statistics)?;
        p.query_pools.push(QuerySlab {
            counter,
            pool,
            size,
            next: 1,
        });
        Some((pool, 0))
    }
}

fn bind_kernel(cmd: VkCommandBuffer, kernel: Kernel, args: &[u8]) -> bool {
    let Some(vk) = backend::get() else {
        return false;
    };
    let Some(bound) = kernels::bound(kernel) else {
        return false;
    };
    bound.bind(vk, cmd);
    unsafe {
        (vk.fns.cmd_push_constants)(
            cmd,
            vk.pipeline_layout,
            VK_SHADER_STAGE_ALL,
            0,
            args.len() as u32,
            args.as_ptr().cast(),
        );
    }
    true
}

pub(super) fn begin_predicate(cmd: VkCommandBuffer, at: u64) -> bool {
    let Some(vk) = backend::get() else {
        return false;
    };
    let Some(begin) = vk.fns.cmd_begin_conditional_rendering else {
        return false;
    };
    crate::um::reach("a predicate", at, 4);
    let info = backend::VkConditionalRenderingBeginInfo2 {
        s_type: backend::VK_STRUCTURE_TYPE_CONDITIONAL_RENDERING_BEGIN_INFO_2_EXT,
        p_next: std::ptr::null(),
        range: VkDeviceAddressRange { address: to_gpu_va(at), size: 4 },
        address_flags: backend::TITLE_ADDRESS,
        flags: 0,
    };
    unsafe { begin(cmd, &info) };
    true
}

pub(super) fn sync_packed4(
    cmd: VkCommandBuffer,
    att: &super::BoundAttachment,
    to_proxy: bool,
) -> bool {
    let (Some(p), Some(image)) = (att.packed4, att.native) else {
        return false;
    };
    let Some(vk) = backend::get() else {
        return false;
    };
    let (width, height) = (
        (image.width >> att.mip).max(1),
        (image.height >> att.mip).max(1),
    );
    let layers = att.layer_count.max(1);
    let texels = u64::from(width) * u64::from(height) * u64::from(layers);
    let need_bytes = if p.rgb9e5 { texels * 8 } else { texels.next_multiple_of(2) * 4 };
    if need_bytes > p.packed_at {
        warn_once(
            "a packed target's level is larger than its stand-in's scratch: it is not synced (#573)",
        );
        return false;
    }
    let pairs = if p.rgb9e5 { texels as u32 } else { texels.div_ceil(2) as u32 };
    let region = |buffer_offset: u64| backend::VkBufferImageCopy {
        buffer_offset,
        buffer_row_length: 0,
        buffer_image_height: 0,
        image_subresource: backend::VkImageSubresourceLayers {
            aspect_mask: backend::VK_IMAGE_ASPECT_COLOR_BIT,
            mip_level: att.mip,
            base_array_layer: att.first_layer,
            layer_count: layers,
        },
        image_offset: backend::VkOffset3D { x: 0, y: 0, z: 0 },
        image_extent: backend::VkExtent3D {
            width,
            height,
            depth: 1,
        },
    };
    let (unpack_k, pack_k) = if p.rgb9e5 {
        (Kernel::UnpackRgb9e5, Kernel::PackRgb9e5)
    } else {
        (Kernel::Unpack4, Kernel::Pack4)
    };
    let (from, to, read_at, write_at, kernel) = if to_proxy {
        (image.image, p.proxy.image, p.packed_at, 0, unpack_k)
    } else {
        (p.proxy.image, image.image, 0, p.packed_at, pack_k)
    };
    let (source, destination) = (p.scratch_va + read_at, p.scratch_va + write_at);
    let args = kernels::Packed4Args {
        source,
        destination,
        pairs,
        pad: 0,
    };
    if !bind_kernel(cmd, kernel, bytes_of(&args)) {
        return false;
    }
    let general = backend::VK_IMAGE_LAYOUT_GENERAL;
    crate::d3d12x::sync::memory_barrier(cmd);
    let read = region(read_at);
    unsafe { (vk.fns.cmd_copy_image_to_buffer)(cmd, from, general, p.scratch, 1, &read) };
    crate::d3d12x::sync::memory_barrier(cmd);
    unsafe { (vk.fns.cmd_dispatch)(cmd, pairs.div_ceil(64), 1, 1) };
    crate::d3d12x::sync::memory_barrier(cmd);
    let write = region(write_at);
    unsafe { (vk.fns.cmd_copy_buffer_to_image)(cmd, p.scratch, to, general, 1, &write) };
    crate::d3d12x::sync::memory_barrier(cmd);
    true
}

fn bytes_of<T>(value: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts((value as *const T).cast(), size_of::<T>()) }
}

impl CommandList {
    fn statistics_counter(&self) -> Counter {
        if self.kind == 2 {
            Counter::ComputeStatistics
        } else {
            Counter::GraphicsStatistics
        }
    }

    fn open_occlusion(&mut self) {
        if !self.rendering || self.queries.occlusion_open.is_some() {
            return;
        }
        let Some((slot, flags)) = self.reserve_occlusion() else {
            return;
        };
        let Some(vk) = backend::get() else {
            return;
        };
        unsafe { (vk.fns.cmd_begin_query)(self.cmd, slot.0, slot.1, flags) };
        self.queries.occlusion_open = Some(slot);
    }

    pub(super) fn reserve_occlusion(&mut self) -> Option<(Slot, u32)> {
        if self.queries.occlusion.is_empty() {
            return None;
        }
        let slot = allocator(self.allocator).and_then(|a| a.query_slot(Counter::Occlusion))?;
        let precise = self.queries.occlusion.iter().any(|q| !q.binary);
        for q in &mut self.queries.occlusion {
            q.segments.push(slot);
        }
        Some((slot, if precise { backend::VK_QUERY_CONTROL_PRECISE_BIT } else { 0 }))
    }

    pub(super) fn reserve_statistics(&mut self) -> Option<Slot> {
        if self.queries.statistics.is_empty() {
            return None;
        }
        let slot = allocator(self.allocator).and_then(|a| a.query_slot(self.statistics_counter()))?;
        for q in &mut self.queries.statistics {
            q.segments.push(slot);
        }
        Some(slot)
    }

    fn close_occlusion(&mut self) {
        if let Some((pool, index)) = self.queries.occlusion_open.take()
            && let Some(vk) = backend::get()
        {
            unsafe { (vk.fns.cmd_end_query)(self.cmd, pool, index) };
        }
    }

    fn open_statistics(&mut self) {
        if self.queries.statistics_open.is_some() {
            return;
        }
        let Some(slot) = self.reserve_statistics() else {
            return;
        };
        let Some(vk) = backend::get() else {
            return;
        };
        unsafe { (vk.fns.cmd_begin_query)(self.cmd, slot.0, slot.1, 0) };
        self.queries.statistics_open = Some(slot);
    }

    fn close_statistics(&mut self) {
        if let Some((pool, index)) = self.queries.statistics_open.take()
            && let Some(vk) = backend::get()
        {
            unsafe { (vk.fns.cmd_end_query)(self.cmd, pool, index) };
        }
    }

    fn open_predicate(&mut self) {
        if self.predicate.value == 0 || self.predicate.open {
            return;
        }
        self.predicate.open = begin_predicate(self.cmd, self.predicate.value);
    }

    fn close_predicate(&mut self) {
        if !self.predicate.open {
            return;
        }
        if let Some(vk) = backend::get()
            && let Some(end) = vk.fns.cmd_end_conditional_rendering
        {
            unsafe { end(self.cmd) };
        }
        self.predicate.open = false;
    }

    pub(super) fn leave_rendering(&mut self) {
        self.close_occlusion();
        self.close_statistics();
        self.close_predicate();
    }

    pub(super) fn before_rendering(&mut self) {
        self.close_statistics();
        self.close_predicate();
    }

    pub(super) fn entered_rendering(&mut self) {
        self.open_occlusion();
        self.open_statistics();
        self.open_predicate();
    }

    pub(super) fn title_work_outside(&mut self) {
        self.open_statistics();
        self.open_predicate();
    }

    pub(super) fn predicating(&self) -> bool {
        self.predicate.open
    }

    pub(super) fn quiesce(&mut self) {
        self.close_statistics();
        self.close_predicate();
    }

    pub(super) fn reset_commands(&mut self) {
        self.queries = Queries::default();
        self.predicate = Predicate::default();
    }

    pub(super) fn clear_predication(&mut self) {
        self.close_predicate();
        self.predicate = Predicate::default();
    }

    fn begin_query(&mut self, heap: This, kind: u32, index: u32) {
        self.seg_work = true;
        let Some((heap_kind, _, _)) = query::result(heap, index) else {
            return;
        };
        let q = Active {
            heap: heap as usize,
            index,
            binary: kind == QUERY_BINARY_OCCLUSION,
            segments: Vec::new(),
        };
        match (kind, heap_kind) {
            (QUERY_OCCLUSION | QUERY_BINARY_OCCLUSION, query::OCCLUSION) => {
                self.close_occlusion();
                self.queries.occlusion.retain(|a| (a.heap, a.index) != (q.heap, q.index));
                self.queries.occlusion.push(q);
                self.open_occlusion();
            }
            (QUERY_PIPELINE_STATISTICS, query::PIPELINE_STATISTICS) => {
                self.close_statistics();
                self.queries.statistics.retain(|a| (a.heap, a.index) != (q.heap, q.index));
                self.queries.statistics.push(q);
                if !self.rendering {
                    return;
                }
                self.open_statistics();
            }
            _ => warn_once("BeginQuery of a query type this heap kind does not count is skipped"),
        }
    }

    fn end_query(&mut self, heap: This, kind: u32, index: u32) {
        self.seg_work = true;
        self.run_batch();
        let Some((_, destination, _)) = query::result(heap, index) else {
            return;
        };
        let key = (heap as usize, index);
        let statistics = kind == QUERY_PIPELINE_STATISTICS;
        let counter = if statistics { self.statistics_counter() } else { Counter::Occlusion };
        if statistics {
            self.close_statistics();
        } else if matches!(kind, QUERY_OCCLUSION | QUERY_BINARY_OCCLUSION) {
            self.close_occlusion();
        } else {
            warn_once("EndQuery of a query type without a counter (timestamps) is skipped");
            return;
        }
        let active = if statistics { &mut self.queries.statistics } else { &mut self.queries.occlusion };
        if let Some(at) = active.iter().position(|a| (a.heap, a.index) == key) {
            let q = active.remove(at);
            self.queries.ended.retain(|e| e.destination != destination);
            self.queries.ended.push(Ended {
                destination,
                counter,
                binary: q.binary,
                segments: q.segments,
            });
        }
        if statistics {
            if self.rendering {
                self.open_statistics();
            }
        } else {
            self.open_occlusion();
        }
    }

    pub(super) fn gather_queries(&mut self) {
        if self.queries.ended.is_empty() || self.cmd == 0 {
            return;
        }
        self.end_rendering();
        self.quiesce();
        let Some(vk) = backend::get() else {
            return;
        };
        let ended = std::mem::take(&mut self.queries.ended);
        let mut ranges: Vec<(VkQueryPool, Counter, u32, u32, u64)> = Vec::new();
        for e in &ended {
            for &(pool, slot) in &e.segments {
                match ranges.iter_mut().find(|r| r.0 == pool) {
                    Some(r) => {
                        r.2 = r.2.min(slot);
                        r.3 = r.3.max(slot);
                    }
                    None => ranges.push((pool, e.counter, slot, slot, 0)),
                }
            }
        }
        let mut words = 0u64;
        for r in &mut ranges {
            r.4 = words;
            words += u64::from(r.3 - r.2 + 1) * r.1.width();
        }
        let base = |slot: Slot| -> u64 {
            let r = ranges.iter().find(|r| r.0 == slot.0).unwrap();
            r.4 + u64::from(slot.1 - r.2) * r.1.width()
        };
        let mut lists: Vec<u32> = Vec::new();
        let mut entries: Vec<(u64, usize, u32, u32)> = Vec::new();
        for e in &ended {
            let fields = match e.counter {
                Counter::Occlusion => 1,
                _ => query::STATISTICS_FIELDS,
            };
            for f in 0..fields {
                let start = lists.len();
                let from = match e.counter {
                    Counter::Occlusion => Some(0),
                    Counter::GraphicsStatistics => Some(f),
                    Counter::ComputeStatistics => (f == COMPUTE_FIELD).then_some(0),
                };
                if let Some(from) = from {
                    lists.extend(e.segments.iter().map(|&s| (base(s) + from) as u32));
                }
                entries.push((e.destination + 8 * f, start, (lists.len() - start) as u32, u32::from(e.binary)));
            }
        }
        let scratch = self.transient((words * 8) as usize);
        let list_va = self.transient(lists.len().max(1) * 4);
        let table = self.transient(entries.len() * size_of::<kernels::GatherEntry>());
        if scratch == 0 || list_va == 0 || table == 0 {
            return;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(lists.as_ptr(), list_va as *mut u32, lists.len());
            let out = table as *mut kernels::GatherEntry;
            for (k, &(destination, start, count, binary)) in entries.iter().enumerate() {
                out.add(k).write(kernels::GatherEntry {
                    destination: to_gpu_va(destination),
                    list: to_gpu_va(list_va + 4 * start as u64),
                    count,
                    binary,
                });
            }
        }
        for &(pool, counter, first, last, at) in &ranges {
            let n = last - first + 1;
            let stride = 8 * counter.width();
            let results = scratch + 8 * at;
            let dst = VkStridedDeviceAddressRange {
                address: to_gpu_va(results),
                size: stride * u64::from(n),
                stride,
            };
            crate::um::reach("query results", results, dst.size);
            unsafe {
                (vk.fns.cmd_copy_query_results)(
                    self.cmd,
                    pool,
                    first,
                    n,
                    &dst,
                    backend::TITLE_ADDRESS,
                    backend::VK_QUERY_RESULT_64_BIT | backend::VK_QUERY_RESULT_WAIT_BIT,
                )
            };
        }
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COPY_BIT,
            backend::VK_ACCESS_2_TRANSFER_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
        let args = kernels::GatherArgs {
            table: to_gpu_va(table),
            scratch: to_gpu_va(scratch),
            entries: entries.len() as u32,
            pad: 0,
        };
        if bind_kernel(self.cmd, Kernel::GatherQueries, bytes_of(&args)) {
            unsafe { (vk.fns.cmd_dispatch)(self.cmd, (entries.len() as u32).div_ceil(64), 1, 1) };
        }
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_READ_BIT | backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
        );
        self.compute_clobbered();
    }

    fn resolve_queries(&mut self, heap: This, kind: u32, start: u32, n: u32, dst: u64) {
        if n == 0 || dst == 0 {
            return;
        }
        self.run_batch();
        let (Some((heap_kind, src, stride)), Some(_)) =
            (query::result(heap, start), query::result(heap, start + n - 1))
        else {
            return;
        };
        let counted = matches!(
            (kind, heap_kind),
            (QUERY_OCCLUSION | QUERY_BINARY_OCCLUSION, query::OCCLUSION)
                | (QUERY_PIPELINE_STATISTICS, query::PIPELINE_STATISTICS)
        );
        if !counted {
            warn_once("ResolveQueryData of a query type without a counter (timestamps) copies zeros");
        }
        self.gather_queries();
        self.copy_into(dst, src, stride * u64::from(n));
        if self.cmd != 0 {
            self.readback.value_written(dst, stride * u64::from(n));
        }
    }

    fn set_predicate(&mut self, at: u64, op: u32) {
        self.end_rendering();
        self.quiesce();
        self.predicate.value = 0;
        if at == 0 || self.cmd == 0 {
            return;
        }
        let Some(vk) = backend::get() else {
            return;
        };
        if vk.fns.cmd_begin_conditional_rendering.is_none() {
            warn_once("SetPredication without VK_EXT_conditional_rendering is not applied");
            return;
        }
        let value = self.transient(4);
        if value == 0 {
            return;
        }
        barriers::emit(
            self.cmd,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
        let args = kernels::PredicateArgs {
            source: to_gpu_va(at),
            destination: to_gpu_va(value),
            render_if_zero: u32::from(op != 0),
            pad: 0,
        };
        if !bind_kernel(self.cmd, Kernel::Predicate, bytes_of(&args)) {
            return;
        }
        unsafe { (vk.fns.cmd_dispatch)(self.cmd, 1, 1, 1) };
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_CONDITIONAL_RENDERING_BIT_EXT,
            backend::VK_ACCESS_2_CONDITIONAL_RENDERING_READ_BIT_EXT,
        );
        self.compute_clobbered();
        self.predicate.value = value;
    }

    pub(super) fn wait_memory(&mut self, at: u64, func: u32, reference: u64, mask: u64, wide: bool) {
        self.seg_work = true;
        self.run_batch();
        if !(2..=7).contains(&func) || at == 0 || self.cmd == 0 {
            return;
        }
        match crate::d3d12x::queue::Gate::new(at, func, reference, mask, wide) {
            Some(gate) if self.gate(gate) => return,
            Some(_) => {}
            None => {
                static SEEN: std::sync::Once = std::sync::Once::new();
                SEEN.call_once(|| tracing::error!(at, func, reference, wide, kind = self.kind, "a memory wait at an unaligned address cannot wait on the CPU: it waits on the GPU, and a page-mapping copy handed while it runs waits for it"));
            }
        }
        let Some(vk) = backend::get() else {
            return;
        };
        if !can_wait_memory_on_card(vk.ctx.host().provider) {
            static SKIPPED: std::sync::Once = std::sync::Once::new();
            SKIPPED.call_once(|| tracing::error!(at, func, reference, wide, kind = self.kind, "a memory wait the CPU cannot take is skipped: this host cannot wait on memory on the card"));
            return;
        }
        let wait = VkUmWaitTagRADV {
            address: to_gpu_va(at),
            reference,
            mask,
            compareOp: func - 1,
            wide: u32::from(wide),
        };
        match vk.ctx.cmd_wait_memory(self.cmd, wait) {
            Ok(_) => {
                crate::d3d12x::sync::gpu_wait(self.cmd);
            }
            Err(why) => tracing::error!(%why, at, func, reference, wide, "memory wait not recorded"),
        }
    }

    fn run_records(&mut self, kernel: Kernel, args: &[u8], max: u32) -> bool {
        if kernels::bound(kernel).is_none() || !self.open_batch() {
            return self.run_records_here(kernel, args, max);
        }
        if let Some(batch) = self.batch.as_mut() {
            debug_assert!(args.len() <= RECORD_ARGS_CAP);
            let mut inline_args = [0u8; RECORD_ARGS_CAP];
            let args_len = args.len().min(RECORD_ARGS_CAP);
            inline_args[..args_len].copy_from_slice(&args[..args_len]);
            batch.records.push(Recorded { kernel, args: inline_args, args_len: args_len as u8, max });
        }
        true
    }

    fn open_batch(&mut self) -> bool {
        if self.batch.is_some() {
            return true;
        }
        let (true, Some(vk)) = (self.cmd != 0, backend::get()) else {
            return false;
        };
        let next = allocator(self.allocator).map_or(0, |a| a.acquire_cmd());
        if next == 0 {
            return false;
        }
        self.pause_rendering();
        self.quiesce();
        self.seg_work = true;
        self.gates.push((self.cmd, None));
        let mut records = std::mem::take(&mut self.spare_records);
        records.clear();
        self.batch = Some(Batch { cmd: self.cmd, vk, records });
        self.go_on(next);
        true
    }

    pub(super) fn run_batch(&mut self) {
        let Some(mut batch) = self.batch.take() else {
            return;
        };
        let (cmd, vk) = (batch.cmd, batch.vk);
        barriers::emit(
            cmd,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
        for run in batch.records.chunk_by(|a, b| a.kernel as usize == b.kernel as usize) {
            // A ClampRecords chunk reads the previous chunk's records buffer in
            // place: the batch's bracketing barriers do not order producer ->
            // clamp (chunks were independent until now), so scope one here.
            if run.first().is_some_and(|r| matches!(r.kernel, Kernel::ClampRecords)) {
                barriers::emit(
                    cmd,
                    backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                    backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
                    backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
                    backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
                );
            }
            if !self.run_tabled(cmd, vk, run) {
                run_each(cmd, vk, run);
            }
        }
        barriers::emit(
            cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
            backend::VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT,
        );
        vk.end_command_buffer(cmd);
        crate::d3d12x::sync::closed(cmd);
        batch.records.clear();
        self.spare_records = batch.records;
    }

    /// Runs `run`, records of one kernel, as one dispatch a [`MAX_ROWS`] of them: their arguments go to a
    /// table, the workgroup's y picks the row, and a record's x past its own `max` does nothing.
    fn run_tabled(&mut self, cmd: VkCommandBuffer, vk: &backend::VkBackend, run: &[Recorded]) -> bool {
        const MAX_ROWS: usize = 65535;
        let row = kernels::RECORD_ROW as usize;
        let Some(kernel) = run.first().and_then(|r| kernels::bound_tabled(r.kernel)) else {
            return false;
        };
        let table = self.transient(run.len() * row);
        if table == 0 {
            return false;
        }
        for (k, r) in run.iter().enumerate() {
            debug_assert_eq!(usize::from(r.args_len), row);
            // SAFETY: `transient` gave `run.len() * row` bytes of the list's upload memory at `table`.
            unsafe { std::ptr::copy_nonoverlapping(r.args.as_ptr(), (table as *mut u8).add(k * row), row) };
        }
        kernel.bind(vk, cmd);
        for (k, rows) in run.chunks(MAX_ROWS).enumerate() {
            let at = to_gpu_va(table + (k * MAX_ROWS * row) as u64);
            let wide = rows.iter().map(|r| r.max.div_ceil(64)).max().unwrap_or(0);
            unsafe {
                (vk.fns.cmd_push_constants)(cmd, vk.pipeline_layout, VK_SHADER_STAGE_ALL, 0, 8, (&raw const at).cast());
                (vk.fns.cmd_dispatch)(cmd, wide, rows.len() as u32, 1);
            }
        }
        true
    }

    fn run_records_here(&mut self, kernel: Kernel, args: &[u8], max: u32) -> bool {
        let Some(vk) = backend::get() else {
            return false;
        };
        self.pause_rendering();
        self.quiesce();
        barriers::emit(
            self.cmd,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
        );
        if !bind_kernel(self.cmd, kernel, args) {
            return false;
        }
        unsafe { (vk.fns.cmd_dispatch)(self.cmd, max.div_ceil(64), 1, 1) };
        barriers::emit(
            self.cmd,
            backend::VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            backend::VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT,
            backend::VK_PIPELINE_STAGE_2_DRAW_INDIRECT_BIT,
            backend::VK_ACCESS_2_INDIRECT_COMMAND_READ_BIT,
        );
        self.compute_clobbered();
        true
    }

    pub(super) fn dispatch_records(&mut self, va: u64, stride: u32, max: u32, count_va: u64, kind: Records) -> Option<u64> {
        let stats = stats_block(kind);
        let out = self.transient(12 * max as usize);
        if out == 0 || stats == 0 {
            return None;
        }
        let args = kernels::RecordArgs { source: to_gpu_va(va), destination: to_gpu_va(out), count: to_gpu_va(count_va), stats: to_gpu_va(stats), stride, max, words: 3, pad: 0 };
        if !self.run_records(Kernel::DispatchRecords, bytes_of(&args), max) {
            return None;
        }
        self.clamp_records_in_place(out, 12, max, kernels::CLAMP_MOST_GROUPS);
        Some(out)
    }

    pub(super) fn draw_records(&mut self, va: u64, stride: u32, max: u32, count_va: u64, words: u32) -> Option<u64> {
        let stats = stats_block(if words == 4 { Records::Draw } else { Records::Indexed });
        let out = self.transient(kernels::DRAW_RECORD as usize * max as usize);
        if out == 0 || stats == 0 {
            return None;
        }
        let args = kernels::RecordArgs { source: to_gpu_va(va), destination: to_gpu_va(out), count: to_gpu_va(count_va), stats: to_gpu_va(stats), stride, max, words, pad: 0 };
        if !self.run_records(Kernel::DrawRecords, bytes_of(&args), max) {
            return None;
        }
        self.clamp_records_in_place(out, kernels::DRAW_RECORD as u32, max, kernels::CLAMP_MOST_DRAW);
        Some(out)
    }

    /// Wave2 lead wiring: clamp garbage per-record counts in the records buffer just
    /// written, in place, before the indirect issue reads it. `run_batch` scopes a
    /// compute-write -> compute-read barrier before each ClampRecords chunk (producer
    /// -> clamp) and its post barrier orders compute -> draw-indirect;
    /// `run_records_here` brackets inline runs the same way. Failure is ignored (the
    /// unclamped records remain valid). Mesh records are never clamped, and
    /// PENGVIN_INDIRECT_CLAMP=0 returns above before the kernel is ever bound.
    fn clamp_records_in_place(&mut self, records: u64, stride: u32, max: u32, most: u32) {
        if max == 0 || !crate::d3d12x::indirect::clamp_enabled() {
            return;
        }
        let args = kernels::ClampArgs {
            source: to_gpu_va(records),
            destination: to_gpu_va(records),
            count: 0,
            stats: 0,
            stride,
            max,
            most,
            pad: 0,
        };
        let _ = self.run_records(Kernel::ClampRecords, bytes_of(&args), max);
    }

    pub(super) fn mesh_records(&mut self, va: u64, stride: u32, max: u32, count_va: u64) -> Option<u64> {
        let stats = stats_block(Records::Mesh);
        let out = self.transient(12 * max as usize);
        if out == 0 || stats == 0 {
            return None;
        }
        let args = kernels::MeshArgs {
            source: to_gpu_va(va),
            destination: to_gpu_va(out),
            count: to_gpu_va(count_va),
            stats: to_gpu_va(stats),
            stride,
            max,
            most: kernels::MESH_GROUPS,
            pad: 0,
        };
        self.run_records(Kernel::MeshRecords, bytes_of(&args), max)
            .then_some(out)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Records {
    Dispatch,
    Single,
    Mesh,
    Draw,
    Indexed,
}

const KINDS: [(&str, &[&str]); 5] = [
    ("dispatch (2)", &["x", "y", "z"]),
    ("single dispatch (105)", &["x", "y", "z"]),
    ("mesh dispatch (10)", &["x", "y", "z"]),
    ("draw (0)", &["vertices", "instances", "first vertex", "first instance"]),
    ("indexed draw (1)", &["indices", "instances", "first index", "base vertex", "first instance"]),
];

const WIDE: [&str; 5] = ["y or z not 1", "y or z not 1", "y or z not 1 (run as 1)", "instances capped", "instances capped"];

static STATS: backend::UnifiedArena = backend::UnifiedArena::new(false, 4096);

fn stats_block(kind: Records) -> u64 {
    static BLOCKS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let bytes = 4 * kernels::stat::WORDS;
    let base = *BLOCKS.get_or_init(|| match STATS.alloc(bytes * KINDS.len(), 16) {
        Some(at) => {
            for k in 0..KINDS.len() {
                unsafe { std::ptr::write_volatile((at + k * bytes) as *mut [u32; kernels::stat::WORDS], [0; kernels::stat::WORDS]) };
            }
            at as u64
        }
        None => 0,
    });
    if base == 0 { 0 } else { base + (kind as usize * bytes) as u64 }
}

fn read_stats() -> Option<[[u32; kernels::stat::WORDS]; 5]> {
    let base = stats_block(Records::Dispatch);
    (base != 0).then(|| {
        std::array::from_fn(|k| unsafe {
            std::ptr::read_volatile((base as usize + k * 4 * kernels::stat::WORDS) as *const [u32; kernels::stat::WORDS])
        })
    })
}

fn record_text(block: &[u32; kernels::stat::WORDS], at: usize, first: usize, n: usize) -> String {
    let address = u64::from(block[at]) | u64::from(block[at + 1]) << 32;
    let words = block[first..first + n].iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(", ");
    format!("[{words}] at {address:#x}")
}

fn kind_text(k: usize, block: &[u32; kernels::stat::WORDS]) -> String {
    use kernels::stat;
    let (name, words) = KINDS[k];
    let odd = if block[stat::WIDE] == 0 && block[stat::REFUSED] == 0 {
        String::from("none odd")
    } else {
        format!("last odd {}", record_text(block, stat::ODD_AT, stat::ODD, words.len()))
    };
    format!("indirect {name}: {} {}, {} refused; {odd}", block[stat::WIDE], WIDE[k], block[stat::REFUSED])
}

pub(crate) fn report_refused() {
    use kernels::stat;
    use pengvin_probe::Mutex;
    static TOLD: Mutex<Option<[[u32; stat::WORDS]; 5]>> = Mutex::new(None);
    let Some(blocks) = read_stats() else {
        return;
    };
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let before = told.unwrap_or([[0; stat::WORDS]; 5]);
    *told = Some(blocks);
    drop(told);
    for (k, (block, was)) in blocks.iter().zip(&before).enumerate() {
        let refused = block[stat::REFUSED].wrapping_sub(was[stat::REFUSED]);
        let capped = if k >= Records::Draw as usize { block[stat::WIDE].wrapping_sub(was[stat::WIDE]) } else { 0 };
        if refused != 0 || capped != 0 {
            tracing::error!("{refused} records refused, {capped} capped since the last frame; {}", kind_text(k, block));
        }
    }
}

fn buffer_address(resource: This, offset: u64) -> u64 {
    resource::made(resource).map_or(0, |m| if m.address == 0 { 0 } else { m.address + offset })
}

pub(super) extern "win64" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    let l = list(this);
    if l.cmd != 0 {
        l.begin_query(heap, kind, index);
    }
}

pub(super) extern "win64" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    let l = list(this);
    if l.cmd != 0 {
        l.end_query(heap, kind, index);
    }
}

pub(super) extern "win64" fn resolve_queries(
    this: This,
    heap: This,
    kind: u32,
    start: u32,
    n: u32,
    dst: This,
    offset: u64,
) {
    list(this).resolve_queries(heap, kind, start, n, buffer_address(dst, offset));
}

pub(super) extern "win64" fn predication(this: This, buffer: This, offset: u64, op: u32) {
    list(this).set_predicate(buffer_address(buffer, offset), op);
}

pub(super) extern "win64" fn execute_bundle(_this: This, _bundle: This) {
    warn_once("ExecuteBundle is not supported: the bundle's commands are not run");
}

pub(super) extern "win64" fn wait32(this: This, at: u64, func: u32, reference: u32, mask: u32, _flags: u32) {
    list(this).wait_memory(at, func, u64::from(reference), u64::from(mask), false);
}

pub(super) extern "win64" fn wait64(this: This, at: u64, func: u32, reference: u64, _flags: u32) {
    list(this).wait_memory(at, func, reference, u64::MAX, true);
}

const fn can_wait_memory_on_card(provider: crate::vk::host::ProviderFacts) -> bool {
    provider.memory_waits_on_card
}

fn run_each(cmd: VkCommandBuffer, vk: &backend::VkBackend, run: &[Recorded]) {
    let Some(kernel) = run.first().and_then(|r| kernels::bound(r.kernel)) else {
        return;
    };
    kernel.bind(vk, cmd);
    for r in run {
        unsafe {
            (vk.fns.cmd_push_constants)(cmd, vk.pipeline_layout, VK_SHADER_STAGE_ALL, 0, u32::from(r.args_len), r.args.as_ptr().cast());
            (vk.fns.cmd_dispatch)(cmd, r.max.div_ceil(64), 1, 1);
        }
    }
}
