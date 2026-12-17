use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use pengvin_probe::Mutex;

use crate::host_rt::types::{hash_u64, remap_table_cap_for};
use crate::host_rt::kernels::{REMAP_ROW_LEFT, REMAP_STATS_WORDS, RemapStats};
use crate::vk::context::{VkBufferAlloc, VkContext};
use crate::vk::ffi::*;

pub const RETIRE_LAG_SUBS: u64 = 128;

const AS_SLAB_BYTES: u64 = 16 << 20;
const AS_ALIGN: u64 = 256;
const AS_SPARE_BYTES: u64 = 3 * AS_SLAB_BYTES;
const AS_SPARE_TIME: Duration = Duration::from_millis(250);

const SCRATCH_CHUNK_BYTES: u64 = 8 << 20;
const STAGING_CHUNK_BYTES: u64 = 8 << 20;
const COMPACTED_CHUNK_BYTES: u64 = 64 << 10;
const RING_MIN_SPARES: usize = 2;
const RING_KEEP: Duration = Duration::from_secs(10);
const RING_KEEP_PRESSED: Duration = Duration::from_secs(1);
const RING_TRIM_EVERY: Duration = Duration::from_millis(250);

pub const QUERY_SLAB_CAP: u32 = 256;
const QUERY_RING_MAX_IDLE: usize = 2;

pub const TLAS_TABLE_MAX: usize = 32;
pub const TLAS_TABLE_BYTES: u64 = (TLAS_TABLE_MAX as u64) * 16;

fn create_device_or_sysmem_buffer(
    ctx: &'static VkContext,
    size: u64,
    usage: VkFlags,
    label: &str,
) -> Result<VkBufferAlloc, String> {
    match ctx.create_buffer(size, usage, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, true) {
        Ok(buf) => Ok(buf),
        Err(dev_err) => {
            tracing::warn!(
                label,
                size,
                err = %dev_err,
                "host_rt: device-local allocation failed; falling back to system memory"
            );
            ctx.create_buffer(size, usage, 0, true)
                .map_err(|sys_err| format!("{label} ({size}B): dev={dev_err}, sys={sys_err}"))
        }
    }
}

pub struct OwnedBuf {
    ctx: &'static VkContext,
    pub alloc: VkBufferAlloc,
}

impl OwnedBuf {
    pub fn new(ctx: &'static VkContext, alloc: VkBufferAlloc) -> Self {
        Self { ctx, alloc }
    }
}

impl Drop for OwnedBuf {
    fn drop(&mut self) {
        let alloc = VkBufferAlloc {
            buffer: std::mem::replace(&mut self.alloc.buffer, VK_NULL_HANDLE),
            memory: std::mem::replace(&mut self.alloc.memory, VK_NULL_HANDLE),
            size: self.alloc.size,
            device_address: self.alloc.device_address,
            mapped: std::mem::replace(&mut self.alloc.mapped, std::ptr::null_mut()),
        };
        if alloc.buffer != VK_NULL_HANDLE || alloc.memory != VK_NULL_HANDLE {
            self.ctx.destroy_buffer_alloc(alloc);
        }
    }
}

// SAFETY: Managed explicitly with Vulkan command-buffer lifetime pinning.
unsafe impl Send for OwnedBuf {}
unsafe impl Sync for OwnedBuf {}

struct AsSlab {
    id: u64,
    buf: VkBufferAlloc,
    free: Vec<(u64, u64)>,
    used_bytes: u64,
}

struct AsSlabPoolInner {
    ctx: &'static VkContext,
    next_id: u64,
    slabs: Vec<AsSlab>,
    large: VecDeque<(Instant, OwnedBuf)>,
    total_slab_bytes: u64,
}

enum AsBacking {
    /// In place in the title's identity-mapped host buffer: dropping destroys only the `VkAccelerationStructureKHR` handle.
    InPlace,
    Block { _held: Arc<crate::host_rt::blocks::BlockBuf> },
    Slab {
        pool: Arc<Mutex<AsSlabPoolInner>>,
        slab_id: u64,
        buffer: VkBuffer,
        offset: u64,
        size: u64,
    },
    Dedicated {
        pool: Arc<Mutex<AsSlabPoolInner>>,
        buf: Option<OwnedBuf>,
    },
}

impl AsBacking {
    fn buffer_and_offset(&self) -> (VkBuffer, u64) {
        match self {
            Self::InPlace | Self::Block { .. } => (VK_NULL_HANDLE, 0),
            Self::Slab { buffer, offset, .. } => (*buffer, *offset),
            Self::Dedicated { buf, .. } => (buf.as_ref().unwrap().alloc.buffer, 0),
        }
    }
}

impl Drop for AsBacking {
    fn drop(&mut self) {
        match self {
            Self::InPlace | Self::Block { .. } => {}
            Self::Slab {
                pool,
                slab_id,
                offset,
                size,
                ..
            } => {
                let mut inner = pool.lock().unwrap_or_else(|e| e.into_inner());
                let gone = inner.free_slice(*slab_id, *offset, *size);
                drop(inner);
                drop(gone);
            }
            Self::Dedicated { pool, buf } => {
                let Some(buf) = buf.take() else {
                    return;
                };
                if buf.alloc.size > AS_SPARE_BYTES {
                    return;
                }
                let mut inner = pool.lock().unwrap_or_else(|e| e.into_inner());
                inner.large.push_back((Instant::now(), buf));
                let mut total = inner.large.iter().map(|(_, b)| b.alloc.size).sum::<u64>();
                let mut gone = Vec::new();
                while total > AS_SPARE_BYTES {
                    let (_, old) = inner.large.pop_front().unwrap();
                    total -= old.alloc.size;
                    gone.push(old);
                }
                drop(inner);
                drop(gone);
            }
        }
    }
}

impl AsSlabPoolInner {
    fn alloc_slice(pool_arc: &Arc<Mutex<Self>>, alloc_size: u64) -> Result<AsBacking, String> {
        let alloc_size = alloc_size.max(AS_ALIGN).next_multiple_of(AS_ALIGN);
        let mut inner = pool_arc.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = inner.ctx;
        if alloc_size > AS_SLAB_BYTES {
            let best = inner
                .large
                .iter()
                .enumerate()
                .filter(|(_, (_, b))| b.alloc.size >= alloc_size)
                .min_by_key(|(_, (_, b))| b.alloc.size)
                .map(|(i, _)| i);
            let spare = best.and_then(|i| inner.large.remove(i));
            drop(inner);
            let buf = match spare {
                Some((_, buf)) => {
                    pengvin_probe::tally!("ray tracing: large structure bytes reused", alloc_size);
                    buf
                }
                None => {
                    let made = create_device_or_sysmem_buffer(
                        ctx,
                        alloc_size,
                        VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR,
                        "host_rt dedicated AS",
                    )?;
                    pengvin_probe::tally!(
                        "ray tracing: large structure bytes allocated",
                        alloc_size
                    );
                    OwnedBuf::new(ctx, made)
                }
            };
            return Ok(AsBacking::Dedicated {
                pool: Arc::clone(pool_arc),
                buf: Some(buf),
            });
        }

        let mut best: Option<(usize, usize, u64, u64)> = None;
        for (si, slab) in inner.slabs.iter().enumerate() {
            for (fi, &(_, len)) in slab.free.iter().enumerate() {
                if len >= alloc_size {
                    let better = match best {
                        None => true,
                        Some((_, _, best_len, best_used)) => {
                            len < best_len || (len == best_len && slab.used_bytes > best_used)
                        }
                    };
                    if better {
                        best = Some((si, fi, len, slab.used_bytes));
                    }
                }
            }
        }
        if let Some((si, fi, _, _)) = best {
            let slab = &mut inner.slabs[si];
            let (off, len) = slab.free[fi];
            if len == alloc_size {
                slab.free.remove(fi);
            } else {
                slab.free[fi] = (off + alloc_size, len - alloc_size);
            }
            slab.used_bytes += alloc_size;
            return Ok(AsBacking::Slab {
                pool: Arc::clone(pool_arc),
                slab_id: slab.id,
                buffer: slab.buf.buffer,
                offset: off,
                size: alloc_size,
            });
        }

        drop(inner);
        let buf = create_device_or_sysmem_buffer(
            ctx,
            AS_SLAB_BYTES,
            VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_STORAGE_BIT_KHR,
            "host_rt AS slab",
        )?;
        let mut inner = pool_arc.lock().unwrap_or_else(|e| e.into_inner());
        let id = inner.next_id;
        inner.next_id += 1;
        let buffer = buf.buffer;
        let rem = buf.size.saturating_sub(alloc_size);
        let free = if rem > 0 {
            vec![(alloc_size, rem)]
        } else {
            Vec::new()
        };
        inner.total_slab_bytes = inner.total_slab_bytes.saturating_add(buf.size);
        inner.slabs.push(AsSlab {
            id,
            buf,
            free,
            used_bytes: alloc_size,
        });
        Ok(AsBacking::Slab {
            pool: Arc::clone(pool_arc),
            slab_id: id,
            buffer,
            offset: 0,
            size: alloc_size,
        })
    }

    fn free_slice(&mut self, slab_id: u64, offset: u64, size: u64) -> Option<OwnedBuf> {
        let si = self.slabs.iter().position(|s| s.id == slab_id)?;
        let slab = &mut self.slabs[si];
        slab.used_bytes = slab.used_bytes.saturating_sub(size);

        let pos = slab.free.partition_point(|&(off, _)| off < offset);
        let new_off = offset;
        let mut new_len = size;
        let merge_right = pos < slab.free.len() && new_off + new_len == slab.free[pos].0;
        let merge_left = pos > 0 && slab.free[pos - 1].0 + slab.free[pos - 1].1 == new_off;
        match (merge_left, merge_right) {
            (true, true) => {
                let right_len = slab.free.remove(pos).1;
                slab.free[pos - 1].1 += new_len + right_len;
            }
            (true, false) => {
                slab.free[pos - 1].1 += new_len;
            }
            (false, true) => {
                new_len += slab.free[pos].1;
                slab.free[pos] = (new_off, new_len);
            }
            (false, false) => {
                slab.free.insert(pos, (new_off, new_len));
            }
        }

        if slab.used_bytes == 0 {
            let empty_count = self.slabs.iter().filter(|s| s.used_bytes == 0).count();
            if empty_count > 1 {
                let dead = self.slabs.swap_remove(si);
                self.total_slab_bytes = self.total_slab_bytes.saturating_sub(dead.buf.size);
                return Some(OwnedBuf::new(self.ctx, dead.buf));
            }
        }
        None
    }
}

impl Drop for AsSlabPoolInner {
    fn drop(&mut self) {
        for slab in self.slabs.drain(..) {
            if slab.buf.buffer != VK_NULL_HANDLE {
                self.ctx.destroy_buffer_alloc(slab.buf);
            }
        }
        self.total_slab_bytes = 0;
    }
}

#[derive(Clone)]
pub struct AsSlabPool(Arc<Mutex<AsSlabPoolInner>>);

impl AsSlabPool {
    pub fn new(ctx: &'static VkContext) -> Self {
        Self(Arc::new(Mutex::new(AsSlabPoolInner {
            ctx,
            next_id: 1,
            slabs: Vec::new(),
            large: VecDeque::new(),
            total_slab_bytes: 0,
        })))
    }

    pub(super) fn trim(&self) {
        let Ok(mut inner) = self.0.try_lock() else {
            return;
        };
        if inner.large.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut gone = Vec::new();
        while inner
            .large
            .front()
            .is_some_and(|(since, _)| now.duration_since(*since) >= AS_SPARE_TIME)
        {
            gone.push(inner.large.pop_front().unwrap().1);
        }
        drop(inner);
        if !gone.is_empty() {
            crate::d3d12x::sync::retire_submitted(gone);
        }
    }

    pub fn stats(&self) -> (usize, u64) {
        let inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        (inner.slabs.len(), inner.total_slab_bytes)
    }
}

/// `Drop` destroys `handle` BEFORE returning `_backing` to the pool (if pooled).
pub struct OwnedAs {
    pub(super) layout: super::UpdateLayout,
    ctx: &'static VkContext,
    pub handle: VkAccelerationStructureKHR,
    pub bda: u64,
    pub size: u64,
    _backing: AsBacking,
    _hud_usage: Option<crate::d3d12x::usage::Charge>,
}

impl OwnedAs {
    pub fn is_in_place(&self) -> bool {
        matches!(self._backing, AsBacking::InPlace | AsBacking::Block { .. })
    }
}

impl Drop for OwnedAs {
    fn drop(&mut self) {
        if self.handle != VK_NULL_HANDLE
            && let Some(destroy) = self.ctx.dev.destroy_acceleration_structure_khr
        {
            unsafe { destroy(self.ctx.device, self.handle, std::ptr::null()) };
            self.handle = VK_NULL_HANDLE;
        }
        // `_backing` drops automatically AFTER `destroy_acceleration_structure_khr`.
    }
}

// SAFETY: Lifetime governed by `sync::hold` and deferred retirement.
unsafe impl Send for OwnedAs {}
unsafe impl Sync for OwnedAs {}

pub fn create_as_in_place(
    ctx: &'static VkContext,
    buffer: VkBuffer,
    offset: u64,
    as_type: u32,
    size: u64,
) -> Result<OwnedAs, String> {
    create_as_on(ctx, buffer, offset, as_type, size, AsBacking::InPlace)
}

pub(crate) fn create_as_in_block(
    ctx: &'static VkContext,
    block: &Arc<crate::host_rt::blocks::BlockBuf>,
    offset: u64,
    as_type: u32,
    size: u64,
) -> Result<OwnedAs, String> {
    create_as_on(ctx, block.buffer, offset, as_type, size, AsBacking::Block { _held: Arc::clone(block) })
}

fn create_as_on(
    ctx: &'static VkContext,
    buffer: VkBuffer,
    offset: u64,
    as_type: u32,
    size: u64,
    backing: AsBacking,
) -> Result<OwnedAs, String> {
    let create_as = ctx
        .dev
        .create_acceleration_structure_khr
        .ok_or("missing vkCreateAccelerationStructureKHR")?;
    let get_addr = ctx
        .dev
        .get_acceleration_structure_device_address_khr
        .ok_or("missing vkGetAccelerationStructureDeviceAddressKHR")?;

    let alloc_size = size.max(AS_ALIGN).next_multiple_of(AS_ALIGN);
    let info = VkAccelerationStructureCreateInfoKHR {
        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR,
        pNext: std::ptr::null(),
        createFlags: 0,
        buffer,
        offset,
        size: alloc_size,
        r#type: as_type,
        deviceAddress: 0,
    };
    let mut handle = VK_NULL_HANDLE;
    let res = unsafe { create_as(ctx.device, &info, std::ptr::null(), &mut handle) };
    if res != VK_SUCCESS || handle == VK_NULL_HANDLE {
        return Err(format!("vkCreateAccelerationStructureKHR(in-place) failed ({res})"));
    }
    let addr_info = VkAccelerationStructureDeviceAddressInfoKHR {
        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_DEVICE_ADDRESS_INFO_KHR,
        pNext: std::ptr::null(),
        accelerationStructure: handle,
    };
    let bda = unsafe { get_addr(ctx.device, &addr_info) };
    Ok(OwnedAs {
        layout: super::UpdateLayout::Fixed,
        ctx,
        handle,
        bda,
        size: alloc_size,
        _backing: backing,
        _hud_usage: None,
    })
}

pub fn create_as_in_pool(
    ctx: &'static VkContext,
    pool: &AsSlabPool,
    as_type: u32,
    size: u64,
) -> Result<OwnedAs, String> {
    let create_as = ctx
        .dev
        .create_acceleration_structure_khr
        .ok_or("missing vkCreateAccelerationStructureKHR")?;
    let get_addr = ctx
        .dev
        .get_acceleration_structure_device_address_khr
        .ok_or("missing vkGetAccelerationStructureDeviceAddressKHR")?;

    let alloc_size = size.max(AS_ALIGN).next_multiple_of(AS_ALIGN);
    let backing = AsSlabPoolInner::alloc_slice(&pool.0, alloc_size)?;
    let (buffer, offset) = backing.buffer_and_offset();
    let info = VkAccelerationStructureCreateInfoKHR {
        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_CREATE_INFO_KHR,
        pNext: std::ptr::null(),
        createFlags: 0,
        buffer,
        offset,
        size: alloc_size,
        r#type: as_type,
        deviceAddress: 0,
    };
    let mut handle = VK_NULL_HANDLE;
    let res = unsafe { create_as(ctx.device, &info, std::ptr::null(), &mut handle) };
    if res != VK_SUCCESS || handle == VK_NULL_HANDLE {
        return Err(format!("vkCreateAccelerationStructureKHR failed ({res})"));
    }
    let addr_info = VkAccelerationStructureDeviceAddressInfoKHR {
        sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_DEVICE_ADDRESS_INFO_KHR,
        pNext: std::ptr::null(),
        accelerationStructure: handle,
    };
    let bda = unsafe { get_addr(ctx.device, &addr_info) };
    Ok(OwnedAs {
        layout: super::UpdateLayout::Fixed,
        ctx,
        handle,
        bda,
        size: alloc_size,
        _backing: backing,
        _hud_usage: Some(crate::d3d12x::usage::Charge::acceleration_structure(alloc_size)),
    })
}

struct Chunk {
    buf: Arc<OwnedBuf>,
    reusable: bool,
    since: Instant,
}

impl Chunk {
    fn free(&mut self) -> bool {
        Arc::get_mut(&mut self.buf).is_some()
    }

    fn bytes(&self) -> u64 {
        self.buf.alloc.size
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct RingStats {
    pub made: u64,
    pub reused: u64,
    pub given_back: u64,
    pub off_card: u64,
    pub bytes: u64,
    pub peak_bytes: u64,
}

pub struct DeviceRing {
    ctx: &'static VkContext,
    usage: VkFlags,
    chunk_bytes: u64,
    upload: bool,
    label: &'static str,
    current: Option<Chunk>,
    offset: u64,
    spares: Vec<Chunk>,
    trimmed: Option<Instant>,
    stats: RingStats,
}

impl DeviceRing {
    pub fn new(
        ctx: &'static VkContext,
        usage: VkFlags,
        chunk_bytes: u64,
        label: &'static str,
    ) -> Self {
        Self {
            ctx,
            usage,
            chunk_bytes,
            upload: false,
            label,
            current: None,
            offset: 0,
            spares: Vec::new(),
            trimmed: None,
            stats: RingStats::default(),
        }
    }

    pub(super) fn decode_tables(ctx: &'static VkContext) -> Self {
        let mut ring = Self::new(ctx, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, 256 << 10, "host_rt decode tables");
        ring.upload = true;
        ring
    }

    pub(super) fn alloc_pinned(&mut self, bytes: u64, pinned: &mut PinnedResources) -> Result<u64, String> {
        let (va, buf) = self.reserve(bytes, 16)?;
        if pinned.buffers.last().is_none_or(|last| !Arc::ptr_eq(last, buf)) {
            pinned.buffers.push(Arc::clone(buf));
        }
        Ok(va)
    }

    pub fn alloc(&mut self, bytes: u64, align: u64) -> Result<(u64, Arc<OwnedBuf>), String> {
        let (va, buf) = self.reserve(bytes, align)?;
        Ok((va, Arc::clone(buf)))
    }

    fn reserve(&mut self, bytes: u64, align: u64) -> Result<(u64, &Arc<OwnedBuf>), String> {
        let align = align.max(16);
        let bytes = bytes.max(16);
        let aligned = self.offset.next_multiple_of(align);
        let offset = if self.current.as_ref().is_some_and(|cur| aligned.saturating_add(bytes) <= cur.bytes()) {
            aligned
        } else {
            self.grow(bytes)?;
            0
        };
        self.offset = offset + bytes;
        let buf = &self.current.as_ref().unwrap().buf;
        Ok((buf.alloc.device_address + offset, buf))
    }

    fn grow(&mut self, bytes: u64) -> Result<(), String> {
        let need = bytes
            .checked_next_multiple_of(self.chunk_bytes)
            .ok_or_else(|| format!("{}: {bytes}B does not fit a chunk", self.label))?;
        let next = match self.take_free(need) {
            Some(chunk) => {
                self.stats.reused += 1;
                chunk
            }
            None => self.make(need)?,
        };
        if let Some(prev) = self.current.replace(next) {
            self.put_back(prev);
        }
        Ok(())
    }

    pub(super) fn buffers(&self) -> impl Iterator<Item = (&'static str, &VkBufferAlloc)> {
        self.current.iter().chain(&self.spares).map(|chunk| (self.label, &chunk.buf.alloc))
    }

    pub fn stats(&self) -> RingStats {
        self.stats
    }

    pub fn chunk_bytes(&self) -> u64 {
        self.chunk_bytes
    }

    pub fn trim(&mut self, pressed: bool) {
        if self.spares.len() <= RING_MIN_SPARES && self.spares.iter().all(|c| c.bytes() == self.chunk_bytes) {
            return;
        }
        let now = Instant::now();
        if self.trimmed.is_some_and(|at| now.duration_since(at) < RING_TRIM_EVERY) {
            return;
        }
        self.trimmed = Some(now);
        let keep = if pressed { RING_KEEP_PRESSED } else { RING_KEEP };
        self.spares.sort_unstable_by_key(|c| std::cmp::Reverse(c.since));
        let mut floor = 0;
        let mut gone = Vec::new();
        gone.extend(self.spares.extract_if(.., |chunk| {
            if !chunk.free() {
                return false;
            }
            if chunk.bytes() == self.chunk_bytes && floor < RING_MIN_SPARES {
                floor += 1;
                return false;
            }
            now.duration_since(chunk.since) >= keep
        }).map(|chunk| chunk.buf));
        self.gave_back(gone.iter().map(|b| b.alloc.size).sum(), gone.len());
        if !gone.is_empty() {
            crate::d3d12x::sync::retire_submitted(gone);
        }
    }

    fn take_free(&mut self, need: u64) -> Option<Chunk> {
        let mut best: Option<usize> = None;
        for i in 0..self.spares.len() {
            if self.spares[i].bytes() < need || !self.spares[i].free() {
                continue;
            }
            let better = best.is_none_or(|b| {
                let (c, b) = (&self.spares[i], &self.spares[b]);
                (c.bytes(), std::cmp::Reverse(c.since)) < (b.bytes(), std::cmp::Reverse(b.since))
            });
            if better {
                best = Some(i);
            }
        }
        best.map(|i| self.spares.swap_remove(i))
    }

    fn put_back(&mut self, mut chunk: Chunk) {
        if chunk.reusable {
            chunk.since = Instant::now();
            self.spares.push(chunk);
        } else {
            self.gave_back(chunk.bytes(), 1);
            crate::d3d12x::sync::retire_submitted(chunk.buf);
        }
    }

    fn gave_back(&mut self, bytes: u64, n: usize) {
        self.stats.given_back += n as u64;
        self.stats.bytes = self.stats.bytes.saturating_sub(bytes);
    }

    fn drop_free(&mut self) -> usize {
        let before = self.spares.len();
        let mut freed = 0;
        self.spares.retain_mut(|c| {
            let go = c.free();
            if go {
                freed += c.bytes();
            }
            !go
        });
        let n = before - self.spares.len();
        self.gave_back(freed, n);
        n
    }

    fn make(&mut self, need: u64) -> Result<Chunk, String> {
        let allocate = |ring: &Self| {
            if ring.upload {
                ring.ctx.create_shared_buffer(
                    need,
                    ring.usage,
                    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                    true,
                )
            } else {
                ring.ctx.create_buffer(need, ring.usage, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, true)
            }
        };
        let made = match allocate(self) {
            Err(_) if self.drop_free() > 0 => allocate(self),
            made => made,
        };
        let (alloc, reusable) = match made {
            Ok(alloc) => (alloc, true),
            Err(err) if self.upload => return Err(format!("{} ({need}B): {err}", self.label)),
            Err(dev_err) => {
                tracing::warn!(
                    label = self.label,
                    size = need,
                    err = %dev_err,
                    "host_rt: device-local allocation failed; falling back to system memory"
                );
                let alloc = self
                    .ctx
                    .create_buffer(need, self.usage, 0, true)
                    .map_err(|sys_err| format!("{} ({need}B): dev={dev_err}, sys={sys_err}", self.label))?;
                self.stats.off_card += 1;
                (alloc, false)
            }
        };
        self.stats.made += 1;
        self.stats.bytes += alloc.size;
        self.stats.peak_bytes = self.stats.peak_bytes.max(self.stats.bytes);
        Ok(Chunk { buf: Arc::new(OwnedBuf::new(self.ctx, alloc)), reusable, since: Instant::now() })
    }
}

#[derive(Clone)]
pub struct CompactedSizeSlot {
    pub buf: Arc<OwnedBuf>,
    pub offset: u64,
}

impl CompactedSizeSlot {
    /// Reads the GPU-written 64-bit compacted size from coherent host memory (0 if not ready).
    pub fn read_size(&self) -> u64 {
        if self.buf.alloc.mapped.is_null() || self.offset + 8 > self.buf.alloc.size {
            return 0;
        }
        unsafe {
            std::ptr::read_volatile(
                self.buf
                    .alloc
                    .mapped
                    .add(self.offset as usize)
                    .cast::<u64>(),
            )
        }
    }
}

pub struct CompactedSizeRing {
    ctx: &'static VkContext,
    current: Option<Arc<OwnedBuf>>,
    offset: u64,
}

impl CompactedSizeRing {
    pub fn new(ctx: &'static VkContext) -> Self {
        Self {
            ctx,
            current: None,
            offset: 0,
        }
    }

    pub fn alloc(&mut self) -> Result<(CompactedSizeSlot, Option<Arc<OwnedBuf>>), String> {
        let (buf, offset, retired) = self.alloc_batch(1)?;
        Ok((CompactedSizeSlot { buf, offset }, retired))
    }

    pub fn alloc_batch(
        &mut self,
        count: usize,
    ) -> Result<(Arc<OwnedBuf>, u64, Option<Arc<OwnedBuf>>), String> {
        let bytes = (count as u64)
            .checked_mul(8)
            .filter(|&b| b > 0)
            .ok_or_else(|| format!("invalid compacted-size batch count {count}"))?;
        let aligned = self.offset.next_multiple_of(8);
        if let Some(cur) = &self.current
            && aligned.saturating_add(bytes) <= cur.alloc.size
        {
            unsafe {
                std::ptr::write_bytes(cur.alloc.mapped.add(aligned as usize), 0, bytes as usize);
            }
            self.offset = aligned + bytes;
            return Ok((Arc::clone(cur), aligned, None));
        }

        let chunk_size = COMPACTED_CHUNK_BYTES.max(bytes);
        let alloc = self
            .ctx
            .create_buffer(
                chunk_size,
                VK_BUFFER_USAGE_TRANSFER_SRC_BIT
                    | VK_BUFFER_USAGE_TRANSFER_DST_BIT
                    | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                true,
            )
            .map_err(|e| format!("host_rt compacted-size ring: {e}"))?;
        unsafe { std::ptr::write_bytes(alloc.mapped, 0, alloc.size as usize) };
        let next = Arc::new(OwnedBuf::new(self.ctx, alloc));
        let retired = self.current.replace(Arc::clone(&next));
        self.offset = bytes;
        Ok((next, 0, retired))
    }
}

const REMAP_TAIL_BYTES: u64 = (REMAP_STATS_WORDS * 4) as u64;
const REMAP_TAILS: u64 = 8;

#[derive(Clone)]
pub struct RemapTableBuf {
    pub buf: Arc<OwnedBuf>,
    pub cap: u32,
    pub stats_offset: u64,
}

impl RemapTableBuf {
    pub fn create(ctx: &'static VkContext, blas_count: usize) -> Result<Self, String> {
        let cap = remap_table_cap_for(blas_count);
        let table_bytes = u64::from(cap) * 16;
        let total_bytes = table_bytes + REMAP_TAILS * REMAP_TAIL_BYTES;
        let alloc = ctx
            .create_buffer(
                total_bytes,
                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                true,
            )
            .map_err(|e| format!("host_rt BLAS address table ({total_bytes}B): {e}"))?;
        unsafe { std::ptr::write_bytes(alloc.mapped, 0, total_bytes as usize) };
        Ok(Self {
            buf: Arc::new(OwnedBuf::new(ctx, alloc)),
            cap,
            stats_offset: table_bytes,
        })
    }

    pub(super) fn next_tail(&self, blas_count: usize) -> Option<Self> {
        let stats_offset = self.stats_offset + REMAP_TAIL_BYTES;
        (self.cap == remap_table_cap_for(blas_count)
            && stats_offset < u64::from(self.cap) * 16 + REMAP_TAILS * REMAP_TAIL_BYTES)
            .then(|| Self { buf: Arc::clone(&self.buf), cap: self.cap, stats_offset })
    }

    fn owns_rows(&self) -> bool {
        self.stats_offset == u64::from(self.cap) * 16
    }

    /// Streams a pre-hashed table into the mapped buffer and zeroes the stats tail; never reads the mapped (WC) memory.
    pub fn write_hashed(&self, slots: &[[u64; 2]]) {
        let mapped = self.buf.alloc.mapped;
        if mapped.is_null() {
            return;
        }
        assert_eq!(slots.len(), self.cap as usize);
        unsafe {
            if self.owns_rows() {
                std::ptr::copy_nonoverlapping(slots.as_ptr().cast::<u8>(), mapped, std::mem::size_of_val(slots));
            }
            std::ptr::write_bytes(mapped.add(self.stats_offset as usize), 0, REMAP_STATS_WORDS * 4);
        }
    }

    pub fn alone(&self) -> bool {
        Arc::strong_count(&self.buf) == 1 && Arc::weak_count(&self.buf) == 0
    }

    pub fn table_va(&self) -> u64 {
        self.buf.alloc.device_address
    }

    pub fn stats_va(&self) -> u64 {
        self.buf.alloc.device_address + self.stats_offset
    }

    /// The stats tail as the card left it; meaningful only once every command buffer that ran the instance pass over it has finished.
    pub fn read_stats(&self) -> RemapStats {
        if self.buf.alloc.mapped.is_null() {
            return RemapStats::default();
        }
        let mut words = [0u32; REMAP_STATS_WORDS];
        unsafe {
            let ptr = self
                .buf
                .alloc
                .mapped
                .add(self.stats_offset as usize)
                .cast::<u32>();
            for (k, w) in words.iter_mut().enumerate() {
                *w = std::ptr::read_volatile(ptr.add(k));
            }
        }
        RemapStats::from_words(&words)
    }
}

pub fn hash_remap_rows(slots: &mut [[u64; 2]], rows: impl Iterator<Item = (u64, u64)>) -> usize {
    debug_assert!(slots.len().is_power_of_two());
    let mask = (slots.len() as u32) - 1;
    let mut unplaced = 0;
    for (console_va, bda) in rows {
        if console_va == 0 {
            continue;
        }
        debug_assert_eq!(bda & REMAP_ROW_LEFT, 0, "a structure address {bda:#x} that is not 256-byte aligned");
        let base = hash_u64(console_va);
        let placed = (0..128u32).any(|step| {
            let slot = (base.wrapping_add(step) & mask) as usize;
            let free = slots[slot][0] == 0 || slots[slot][0] == console_va;
            if free {
                slots[slot] = [console_va, bda];
            }
            free
        });
        unplaced += usize::from(!placed);
    }
    unplaced
}

pub fn remap_row(slots: &[[u64; 2]], console_va: u64) -> Option<usize> {
    let mask = (slots.len() as u32).checked_sub(1)?;
    let base = hash_u64(console_va);
    (0..128u32)
        .map(|step| (base.wrapping_add(step) & mask) as usize)
        .take_while(|&slot| slots[slot][0] != 0)
        .find(|&slot| slots[slot][0] == console_va)
}

const MAX_POOLED_REMAP_TABLES: usize = 64;

/// Completed tables may still be pinned by their command buffer; they wait in `retired` until `alone()`, so no buffer is reused while referenced.
#[derive(Default)]
pub struct RemapTablePool {
    free: Vec<RemapTableBuf>,
    retired: Vec<RemapTableBuf>,
}

impl RemapTablePool {
    /// The ledger's hashed table is kept for one size, so a table of another size rehashes it.
    pub fn try_acquire(&mut self, blas_count: usize) -> Option<RemapTableBuf> {
        self.reclaim();
        let needed = remap_table_cap_for(blas_count);
        let idx = self.free.iter().position(|t| t.cap == needed && t.alone())?;
        Some(self.free.swap_remove(idx))
    }

    pub fn retire(&mut self, table: RemapTableBuf) {
        if !table.owns_rows() {
            return;
        }
        if table.alone() {
            if self.free.len() < MAX_POOLED_REMAP_TABLES {
                self.free.push(table);
            }
        } else if self.retired.len() < MAX_POOLED_REMAP_TABLES * 2
            && !self.retired.iter().any(|t| Arc::ptr_eq(&t.buf, &table.buf))
        {
            self.retired.push(table);
        }
    }

    fn reclaim(&mut self) {
        let mut i = 0;
        while i < self.retired.len() {
            if self.retired[i].alone() {
                let t = self.retired.swap_remove(i);
                if self.free.len() < MAX_POOLED_REMAP_TABLES {
                    self.free.push(t);
                }
            } else {
                i += 1;
            }
        }
    }
}

pub struct QuerySlab {
    ctx: &'static VkContext,
    pub pool: VkQueryPool,
    pub query_type: u32,
    pub capacity: u32,
}

impl Drop for QuerySlab {
    fn drop(&mut self) {
        if self.pool != VK_NULL_HANDLE {
            unsafe {
                (self.ctx.dev.destroy_query_pool)(self.ctx.device, self.pool, std::ptr::null())
            };
            self.pool = VK_NULL_HANDLE;
        }
    }
}

unsafe impl Send for QuerySlab {}
unsafe impl Sync for QuerySlab {}

struct QueryTypeRing {
    current: Option<(Arc<QuerySlab>, u32)>,
    idle: VecDeque<Arc<QuerySlab>>,
}

pub struct QueryPoolRing {
    ctx: &'static VkContext,
    by_type: HashMap<u32, QueryTypeRing>,
}

impl QueryPoolRing {
    pub fn new(ctx: &'static VkContext) -> Self {
        Self {
            ctx,
            by_type: HashMap::new(),
        }
    }

    pub fn alloc(&mut self, query_type: u32, count: u32) -> Result<(Arc<QuerySlab>, u32), String> {
        if count == 0 || count > QUERY_SLAB_CAP {
            return Err(format!(
                "query batch size {count} exceeds slab capacity {QUERY_SLAB_CAP}"
            ));
        }
        let ring = self
            .by_type
            .entry(query_type)
            .or_insert_with(|| QueryTypeRing {
                current: None,
                idle: VecDeque::new(),
            });
        if let Some((slab, next)) = &mut ring.current
            && *next + count <= slab.capacity
        {
            let first = *next;
            *next += count;
            return Ok((Arc::clone(slab), first));
        }

        let slab = if let Some(pos) = ring.idle.iter().position(|s| Arc::strong_count(s) == 1) {
            ring.idle.remove(pos).unwrap()
        } else {
            let info = VkQueryPoolCreateInfo {
                sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                pNext: std::ptr::null(),
                flags: 0,
                queryType: query_type,
                queryCount: QUERY_SLAB_CAP,
                pipelineStatistics: 0,
            };
            let mut pool = VK_NULL_HANDLE;
            let res = unsafe {
                (self.ctx.dev.create_query_pool)(
                    self.ctx.device,
                    &info,
                    std::ptr::null(),
                    &mut pool,
                )
            };
            if res != VK_SUCCESS || pool == VK_NULL_HANDLE {
                return Err(format!(
                    "vkCreateQueryPool(type={query_type}) failed ({res})"
                ));
            }
            Arc::new(QuerySlab {
                ctx: self.ctx,
                pool,
                query_type,
                capacity: QUERY_SLAB_CAP,
            })
        };

        if let Some((prev, _)) = ring.current.replace((Arc::clone(&slab), count))
            && ring.idle.len() < QUERY_RING_MAX_IDLE
        {
            ring.idle.push_back(prev);
        }
        Ok((slab, 0))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BlasHistory {
    pub initial_size: u64,
    pub compacted_since_build: bool,
}

pub struct BlasEntry {
    pub as_obj: Arc<OwnedAs>,
    pub vk_flags: VkFlags,
    pub compacted_slot: Option<CompactedSizeSlot>,
    pub history: BlasHistory,
    /// The title destroyed a buffer resource over the structure's address that did not own the memory; the structure stands on and follows it.
    pub left: bool,
}

pub struct TlasSlot<T = Arc<OwnedAs>> {
    pub console_va: u64,
    pub as_obj: Option<T>,
    pub vk_flags: VkFlags,
    pub compacted_slot: Option<CompactedSizeSlot>,
    pub last_sub: u64,
}

/// Never evicts a live slot: overwrites a matching `console_va`, reuses a freed slot, or grows.
pub struct TlasSlotBook<T = Arc<OwnedAs>> {
    slots: Vec<TlasSlot<T>>,
    live: usize,
    peak: usize,
}

impl<T> TlasSlotBook<T> {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
            live: 0,
            peak: 0,
        }
    }

    pub fn live_slots(&self) -> usize {
        self.live
    }

    pub fn peak_slots(&self) -> usize {
        self.peak
    }

    pub fn slots(&self) -> &[TlasSlot<T>] {
        &self.slots
    }

    pub fn find(&self, console_va: u64) -> Option<(usize, &TlasSlot<T>)> {
        self.slots
            .iter()
            .enumerate()
            .find(|(_, s)| s.as_obj.is_some() && s.console_va == console_va)
    }

    pub fn remove_in_range(&mut self, start: u64, len: u64) -> usize {
        let end = start.saturating_add(len);
        let mut removed = 0usize;
        for slot in &mut self.slots {
            if slot.as_obj.is_some() && slot.console_va >= start && slot.console_va < end {
                slot.as_obj = None;
                slot.compacted_slot = None;
                slot.console_va = 0;
                self.live = self.live.saturating_sub(1);
                removed += 1;
            }
        }
        removed
    }

    pub fn slot_for(&self, console_va: u64) -> usize {
        self.slots
            .iter()
            .position(|s| s.as_obj.is_some() && s.console_va == console_va)
            .or_else(|| self.slots.iter().position(|s| s.as_obj.is_none()))
            .unwrap_or(self.slots.len())
    }

    pub fn upsert(
        &mut self,
        console_va: u64,
        as_obj: T,
        vk_flags: VkFlags,
        compacted_slot: Option<CompactedSizeSlot>,
        sub: u64,
    ) -> (usize, Option<T>) {
        if let Some(idx) = self
            .slots
            .iter()
            .position(|s| s.as_obj.is_some() && s.console_va == console_va)
        {
            let slot = &mut self.slots[idx];
            let old = slot.as_obj.replace(as_obj);
            slot.vk_flags = vk_flags;
            slot.compacted_slot = compacted_slot;
            slot.last_sub = sub;
            return (idx, old);
        }
        if let Some(idx) = self.slots.iter().position(|s| s.as_obj.is_none()) {
            let slot = &mut self.slots[idx];
            slot.console_va = console_va;
            slot.as_obj = Some(as_obj);
            slot.vk_flags = vk_flags;
            slot.compacted_slot = compacted_slot;
            slot.last_sub = sub;
            self.live += 1;
            self.peak = self.peak.max(self.live);
            return (idx, None);
        }
        let idx = self.slots.len();
        self.slots.push(TlasSlot {
            console_va,
            as_obj: Some(as_obj),
            vk_flags,
            compacted_slot,
            last_sub: sub,
        });
        self.live += 1;
        self.peak = self.peak.max(self.live);
        (idx, None)
    }
}

/// Carries no AS stage or access bits: ordering for the TLAS itself is left to the title's own barriers.
pub(crate) fn tlas_table_publish_barrier_scope() -> (VkFlags64, VkFlags64, VkFlags64, VkFlags64) {
    (
        VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
        VK_ACCESS_2_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
        VK_ACCESS_2_SHADER_STORAGE_READ_BIT,
    )
}

fn record_tlas_table_publish(
    mut offset: u64,
    data: &[u8],
    mut write_chunk: impl FnMut(u64, &[u8]),
    mut emit_barrier: impl FnMut(VkFlags64, VkFlags64, VkFlags64, VkFlags64),
) {
    // `vkCmdUpdateBuffer` caps each call at 65536 bytes.
    for chunk in data.chunks(65536) {
        write_chunk(offset, chunk);
        offset += chunk.len() as u64;
    }
    let (src_stage, src_access, dst_stage, dst_access) = tlas_table_publish_barrier_scope();
    emit_barrier(src_stage, src_access, dst_stage, dst_access);
}

pub struct TlasTable {
    pub buf: Arc<OwnedBuf>,
    cap: usize,
    book: TlasSlotBook<Arc<OwnedAs>>,
    grown: Option<(usize, Arc<OwnedBuf>)>,
}

impl TlasTable {
    fn alloc_table_buf(ctx: &'static VkContext, cap: usize) -> Result<Arc<OwnedBuf>, String> {
        let bytes = (cap as u64) * 16;
        let alloc = ctx
            .create_buffer(
                bytes,
                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                    | VK_BUFFER_USAGE_TRANSFER_DST_BIT
                    | VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                true,
            )
            .or_else(|_| {
                ctx.create_buffer(
                    bytes,
                    VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
                        | VK_BUFFER_USAGE_TRANSFER_DST_BIT
                        | VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                    0,
                    true,
                )
            })
            .map_err(|e| format!("host_rt TLAS table buffer ({cap} slots): {e}"))?;
        Ok(Arc::new(OwnedBuf::new(ctx, alloc)))
    }

    pub fn new(ctx: &'static VkContext) -> Result<Self, String> {
        let buf = Self::alloc_table_buf(ctx, TLAS_TABLE_MAX)?;
        let table = Self {
            buf,
            cap: TLAS_TABLE_MAX,
            book: TlasSlotBook::with_capacity(TLAS_TABLE_MAX),
            grown: None,
        };
        table.clear(ctx)?;
        Ok(table)
    }

    /// Zeroes every row: shaders scan all rows, so one no build has written must match no console address (device memory is not zeroed).
    pub fn clear(&self, ctx: &'static VkContext) -> Result<(), String> {
        let zeros = vec![0u8; self.cap * 16];
        ctx.submit_one_shot(ctx.compute_queue(), |cmd| {
            Self::upload_bytes(ctx, cmd, self.buf.alloc.buffer, 0, &zeros);
            Ok(())
        })
        .map_err(|e| format!("host_rt TLAS table clear: {e}"))
    }

    fn upload_bytes(
        ctx: &VkContext,
        cmd: VkCommandBuffer,
        buffer: VkBuffer,
        mut offset: u64,
        data: &[u8],
    ) {
        // `vkCmdUpdateBuffer` caps each call at 65536 bytes.
        for chunk in data.chunks(65536) {
            unsafe {
                (ctx.dev.cmd_update_buffer)(
                    cmd,
                    buffer,
                    offset,
                    chunk.len() as u64,
                    chunk.as_ptr().cast(),
                );
            }
            offset += chunk.len() as u64;
        }
    }

    pub fn live_bytes(&self) -> u64 {
        self.book
            .slots()
            .iter()
            .filter_map(|s| s.as_obj.as_ref())
            .map(|a| a.size)
            .sum()
    }

    pub fn live_slots(&self) -> usize {
        self.book.live_slots()
    }

    pub fn peak_slots(&self) -> usize {
        self.book.peak_slots()
    }

    pub fn find(&self, console_va: u64) -> Option<(usize, &TlasSlot)> {
        self.book.find(console_va)
    }

    pub fn slots(&self) -> &[TlasSlot] {
        self.book.slots()
    }

    pub fn remove_in_range(&mut self, start: u64, len: u64) -> usize {
        self.book.remove_in_range(start, len)
    }

    /// What can fail in [`Self::publish`], for a build to do before it records anything.
    pub fn reserve(&mut self, ctx: &'static VkContext, console_va: u64) -> Result<(), String> {
        let slot_idx = self.book.slot_for(console_va);
        if slot_idx < self.cap || self.grown.as_ref().is_some_and(|(cap, _)| slot_idx < *cap) {
            return Ok(());
        }
        let new_cap = (slot_idx + 1).next_power_of_two().max(self.cap * 2);
        self.grown = Some((new_cap, Self::alloc_table_buf(ctx, new_cap)?));
        Ok(())
    }

    /// Cannot fail after [`Self::reserve`] for the same address.
    #[allow(clippy::too_many_arguments)]
    pub fn publish(
        &mut self,
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        console_va: u64,
        as_obj: Arc<OwnedAs>,
        vk_flags: VkFlags,
        compacted_slot: Option<CompactedSizeSlot>,
        sub: u64,
        pinned: &mut PinnedResources,
        retirement: &mut Retirement,
    ) -> Result<usize, String> {
        let bda = as_obj.bda;
        let (slot_idx, _replaced_same_va) =
            self.book
                .upsert(console_va, as_obj, vk_flags, compacted_slot, sub);
        let emit_barrier = |src_stage, src_access, dst_stage, dst_access| {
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
        };
        if slot_idx >= self.cap {
            let (new_cap, new_buf) = match self.grown.take() {
                Some((cap, buf)) if slot_idx < cap => (cap, buf),
                _ => {
                    let new_cap = (slot_idx + 1).next_power_of_two().max(self.cap * 2);
                    (new_cap, Self::alloc_table_buf(ctx, new_cap)?)
                }
            };
            let old_buf = std::mem::replace(&mut self.buf, new_buf);
            self.cap = new_cap;
            pinned.push_buf(Arc::clone(&old_buf));
            retirement.retire_buf(sub, old_buf);

            let mut rows = vec![[0u64; 2]; self.cap];
            for (i, slot) in self.book.slots().iter().enumerate() {
                if let Some(obj) = &slot.as_obj {
                    rows[i] = [slot.console_va, obj.bda];
                }
            }
            let bytes = unsafe {
                std::slice::from_raw_parts(rows.as_ptr().cast::<u8>(), self.cap * 16)
            };
            let buffer = self.buf.alloc.buffer;
            record_tlas_table_publish(
                0,
                bytes,
                |off, chunk| unsafe {
                    (ctx.dev.cmd_update_buffer)(
                        cmd,
                        buffer,
                        off,
                        chunk.len() as u64,
                        chunk.as_ptr().cast(),
                    );
                },
                emit_barrier,
            );
        } else {
            let entry: [u64; 2] = [console_va, bda];
            let bytes = unsafe { std::slice::from_raw_parts(entry.as_ptr().cast::<u8>(), 16) };
            let buffer = self.buf.alloc.buffer;
            record_tlas_table_publish(
                (slot_idx as u64) * 16,
                bytes,
                |off, chunk| unsafe {
                    (ctx.dev.cmd_update_buffer)(
                        cmd,
                        buffer,
                        off,
                        chunk.len() as u64,
                        chunk.as_ptr().cast(),
                    );
                },
                emit_barrier,
            );
        }
        pinned.push_buf(Arc::clone(&self.buf));
        Ok(slot_idx)
    }
}

#[derive(Default)]
pub struct PinnedResources {
    pub accel_structs: Vec<Arc<OwnedAs>>,
    pub buffers: Vec<Arc<OwnedBuf>>,
    pub query_slabs: Vec<Arc<QuerySlab>>,
}

impl PinnedResources {
    pub fn push_as(&mut self, obj: Arc<OwnedAs>) {
        self.accel_structs.push(obj);
    }

    pub fn push_buf(&mut self, buf: Arc<OwnedBuf>) {
        if self.buffers.last().is_none_or(|last| !Arc::ptr_eq(last, &buf)) {
            self.buffers.push(buf);
        }
    }

    pub fn push_query_slab(&mut self, slab: Arc<QuerySlab>) {
        if !self.query_slabs.iter().any(|s| Arc::ptr_eq(s, &slab)) {
            self.query_slabs.push(slab);
        }
    }

    pub fn extend(&mut self, mut other: Self) {
        self.accel_structs.append(&mut other.accel_structs);
        self.buffers.append(&mut other.buffers);
        for s in other.query_slabs {
            self.push_query_slab(s);
        }
    }
}

#[derive(Default)]
pub struct Retirement {
    retired_as: VecDeque<(u64, Arc<OwnedAs>)>,
    retired_bufs: VecDeque<(u64, Arc<OwnedBuf>)>,
    retired_blocks: VecDeque<(u64, Arc<crate::host_rt::blocks::BlockBuf>)>,
}

impl Retirement {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn retire_as(&mut self, sub: u64, obj: Arc<OwnedAs>) {
        self.retired_as.push_back((sub, obj));
    }

    pub fn retire_buf(&mut self, sub: u64, buf: Arc<OwnedBuf>) {
        self.retired_bufs.push_back((sub, buf));
    }

    /// A block the title gave back: command lists in flight may still name its buffer.
    pub(crate) fn retire_block(&mut self, sub: u64, block: Arc<crate::host_rt::blocks::BlockBuf>) {
        self.retired_blocks.push_back((sub, block));
    }

    pub fn gc(&mut self, sub: u64) {
        while let Some((s, _)) = self.retired_blocks.front() {
            if sub.saturating_sub(*s) >= RETIRE_LAG_SUBS {
                self.retired_blocks.pop_front();
            } else {
                break;
            }
        }
        while let Some((s, _)) = self.retired_as.front() {
            if sub.saturating_sub(*s) >= RETIRE_LAG_SUBS {
                self.retired_as.pop_front();
            } else {
                break;
            }
        }
        while let Some((s, _)) = self.retired_bufs.front() {
            if sub.saturating_sub(*s) >= RETIRE_LAG_SUBS {
                self.retired_bufs.pop_front();
            } else {
                break;
            }
        }
    }
}

pub fn make_scratch_ring(ctx: &'static VkContext) -> DeviceRing {
    DeviceRing::new(
        ctx,
        VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
        SCRATCH_CHUNK_BYTES,
        "host_rt scratch ring",
    )
}

pub fn make_staging_ring(ctx: &'static VkContext) -> DeviceRing {
    DeviceRing::new(
        ctx,
        VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
            | VK_BUFFER_USAGE_ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_BIT_KHR,
        STAGING_CHUNK_BYTES,
        "host_rt staging ring",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tlas_slot_book_names_the_slot_an_upsert_takes_before_it_does() {
        let mut book = TlasSlotBook::<u64>::with_capacity(4);
        for i in 0..4u64 {
            let va = 0x1000 * (i + 1);
            let at = book.slot_for(va);
            assert_eq!(book.upsert(va, i, 0, None, 0).0, at);
        }
        assert_eq!(book.slot_for(0x2000), 1);
        book.remove_in_range(0x3000, 1);
        assert_eq!(book.slot_for(0x9000), 2);
        assert_eq!(book.upsert(0x9000, 9, 0, None, 0).0, 2);
        assert_eq!(book.slot_for(0xa000), 4);
    }

    #[test]
    fn tlas_slot_book_grows_without_evicting_live_slots_and_tracks_peak() {
        let mut book = TlasSlotBook::<u64>::with_capacity(TLAS_TABLE_MAX);
        assert_eq!((book.live_slots(), book.peak_slots()), (0, 0));

        for i in 0..64u64 {
            let va = 0x1000_0000 + i * 0x1000;
            let (idx, displaced) = book.upsert(va, i + 1, 0, None, i);
            assert_eq!(idx, i as usize);
            assert!(displaced.is_none());
        }
        assert_eq!(book.live_slots(), 64);
        assert_eq!(book.peak_slots(), 64);
        for i in 0..64u64 {
            let va = 0x1000_0000 + i * 0x1000;
            let (idx, slot) = book.find(va).expect("live TLAS must not be evicted");
            assert_eq!(idx, i as usize);
            assert_eq!(slot.as_obj, Some(i + 1));
        }

        let (idx, replaced) = book.upsert(0x1000_0000 + 5 * 0x1000, 999, 1, None, 100);
        assert_eq!(idx, 5);
        assert_eq!(replaced, Some(6));
        assert_eq!((book.live_slots(), book.peak_slots()), (64, 64));

        let removed = book.remove_in_range(0x1000_0000 + 10 * 0x1000, 0x2000);
        assert_eq!(removed, 2);
        assert_eq!((book.live_slots(), book.peak_slots()), (62, 64));
        assert!(book.find(0x1000_0000 + 10 * 0x1000).is_none());
        assert!(book.find(0x1000_0000 + 11 * 0x1000).is_none());

        let (idx_a, displaced_a) = book.upsert(0x2000_0000, 700, 0, None, 101);
        let (idx_b, displaced_b) = book.upsert(0x2000_1000, 701, 0, None, 102);
        assert_eq!((idx_a, idx_b), (10, 11));
        assert!(displaced_a.is_none() && displaced_b.is_none());
        assert_eq!((book.live_slots(), book.peak_slots()), (64, 64));

        let (idx_c, displaced_c) = book.upsert(0x2000_2000, 702, 0, None, 103);
        assert_eq!(idx_c, 64);
        assert!(displaced_c.is_none());
        assert_eq!((book.live_slots(), book.peak_slots()), (65, 65));
    }

    #[test]
    fn tlas_table_publish_barrier_orders_transfer_to_shader_read_without_as_access() {
        let (ss, sa, ds, da) = tlas_table_publish_barrier_scope();
        assert_eq!(ss, VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT);
        assert_eq!(sa, VK_ACCESS_2_TRANSFER_WRITE_BIT);
        assert_eq!(
            ds,
            VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT
        );
        assert_eq!(da, VK_ACCESS_2_SHADER_STORAGE_READ_BIT);

        let as_stages =
            VK_PIPELINE_STAGE_2_ACCELERATION_STRUCTURE_BUILD_BIT_KHR | VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT;
        let as_access = VK_ACCESS_2_ACCELERATION_STRUCTURE_READ_BIT_KHR
            | VK_ACCESS_2_ACCELERATION_STRUCTURE_WRITE_BIT_KHR;
        assert_eq!(ss & as_stages, 0);
        assert_eq!(ds & as_stages, 0);
        assert_eq!(sa & as_access, 0);
        assert_eq!(da & as_access, 0);
    }

    #[test]
    fn tlas_table_publish_records_write_then_transfer_to_shader_read_barrier() {
        #[derive(Debug, PartialEq, Eq)]
        enum Op {
            Write(u64, usize),
            Barrier(VkFlags64, VkFlags64, VkFlags64, VkFlags64),
        }

        let ops = std::cell::RefCell::new(Vec::new());
        record_tlas_table_publish(
            3 * 16,
            &[0u8; 16],
            |off, chunk| ops.borrow_mut().push(Op::Write(off, chunk.len())),
            |ss, sa, ds, da| ops.borrow_mut().push(Op::Barrier(ss, sa, ds, da)),
        );
        let (ss, sa, ds, da) = tlas_table_publish_barrier_scope();
        assert_eq!(
            ops.into_inner(),
            vec![Op::Write(48, 16), Op::Barrier(ss, sa, ds, da)]
        );

        let grow_ops = std::cell::RefCell::new(Vec::new());
        let big = vec![0u8; 65536 + 32];
        record_tlas_table_publish(
            0,
            &big,
            |off, chunk| grow_ops.borrow_mut().push(Op::Write(off, chunk.len())),
            |ss, sa, ds, da| grow_ops.borrow_mut().push(Op::Barrier(ss, sa, ds, da)),
        );
        assert_eq!(
            grow_ops.into_inner(),
            vec![
                Op::Write(0, 65536),
                Op::Write(65536, 32),
                Op::Barrier(ss, sa, ds, da),
            ]
        );
    }
}
