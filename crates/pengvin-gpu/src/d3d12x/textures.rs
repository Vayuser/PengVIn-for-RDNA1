#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};
use pengvin_probe::Mutex;

use pengvin_formats::texture;

use crate::d3d12x::backend::{
    self, NativeImageHandle, VkCommandBuffer, VkComponentMapping, VkFormat, VkImage, VkImageSubresourceRange,
    VkImageView,
};
use crate::d3d12x::sync;
use crate::resource::{self, ResourceDesc};
use crate::vk::NativeImage;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ImageViewKey {
    pub dxgi_format: u32,
    pub view_type: u32,
    pub base_mip: u32,
    pub mip_count: u32,
    pub base_layer: u32,
    pub layer_count: u32,
    pub swizzle_mapping: u32,
    pub usage: u32,
    pub min_lod: u32,
    pub plane_slice: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Claim {
    pub call: &'static str,
    pub mip: u32,
}

impl Claim {
    fn told(&self) -> String {
        format!("{}, which touched mip {}", self.call, self.mip)
    }
}

pub(crate) fn mip_of(desc: &ResourceDesc, subresource: u32) -> u32 {
    subresource % mip_count(desc).max(1)
}

impl ImageViewKey {
    pub(crate) fn first_read(&self) -> u32 {
        self.base_mip.max(f32::from_bits(self.min_lod) as u32)
    }

    pub(crate) fn is_stencil(&self) -> bool {
        self.plane_slice == 1 || crate::vk::image::is_stencil_view(self.dxgi_format)
    }
}

struct ResidencyPins(u64, Vec<u64>);

impl Drop for ResidencyPins {
    fn drop(&mut self) {
        if self.0 != 0 {
            crate::um::unkeep(self.0);
        }
        for &id in &self.1 {
            crate::um::unkeep(id);
        }
    }
}

struct View(VkImageView, VkFormat);

impl Drop for View {
    fn drop(&mut self) {
        if let Some(vk) = backend::get() {
            vk.destroy_image_view(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Shape {
    dimension: u32,
    width: u64,
    height: u32,
    depth_or_array: u16,
    mips: u32,
    samples: u32,
    layout: u32,
    texel: u64,
    family: u8,
}

fn compression_family(format: u32) -> u8 {
    match format {
        70..=72 => 1,
        73..=75 => 2,
        76..=78 => 3,
        79..=81 => 4,
        82..=84 => 5,
        94..=96 => 6,
        97..=99 => 7,
        _ => 0,
    }
}

fn mip_count(desc: &ResourceDesc) -> u32 {
    if desc.mip_levels != 0 {
        return u32::from(desc.mip_levels);
    }
    let deep = if desc.dimension == 4 { u64::from(desc.depth_or_array_size) } else { 1 };
    let largest = desc.width.max(u64::from(desc.height)).max(deep).max(1);
    64 - largest.leading_zeros()
}

fn shape(desc: &ResourceDesc) -> Shape {
    Shape {
        dimension: desc.dimension,
        width: desc.width,
        height: desc.height,
        depth_or_array: desc.depth_or_array_size,
        mips: mip_count(desc),
        samples: desc.sample_count.max(1),
        layout: desc.layout,
        texel: resource::element(desc.format).map_or(1 << 40 | u64::from(desc.format), |(bytes, block)| bytes << 8 | block),
        family: compression_family(desc.format),
    }
}

fn wants_depth(desc: &ResourceDesc) -> bool {
    desc.flags & 0x2 != 0 || crate::vk::dxgi_format_info(desc.format).is_some_and(|f| f.is_depth_stencil())
}

fn refusal(held: &ResourceDesc, want: &ResourceDesc) -> Option<crate::vk::image::AliasIncompatibility> {
    if held.flags == want.flags && held.format == want.format {
        return None;
    }
    let held = backend::VkBackend::native_image_desc(held)?;
    let want = backend::VkBackend::native_image_desc(want)?;
    crate::vk::image::entry_alias_incompatibility(&held, &want)
}

#[derive(Clone)]
struct Spans {
    offset: u64,
    slice_size: u64,
    slices: u32,
    mips: Vec<(u64, u64)>,
}

impl Spans {
    fn of(layout: &texture::Texture) -> Option<Spans> {
        let plane = layout.planes.first()?;
        let l = &plane.layout;
        let starts: Vec<u64> = l.mips.iter().map(|m| m.offset).collect();
        let mips = starts
            .iter()
            .map(|&lo| {
                let hi = starts.iter().copied().filter(|&o| o > lo).min().unwrap_or(l.slice_size);
                (lo, hi.min(l.slice_size))
            })
            .collect();
        Some(Spans {
            offset: plane.offset,
            slice_size: l.slice_size.max(1),
            slices: l.slices.max(1),
            mips,
        })
    }

    fn subresource_span(&self, va: u64, three_d: bool, mip: u32, layer: u32) -> Option<(u64, u64)> {
        let &(lo, hi) = self.mips.get(mip as usize)?;
        let plane = va.saturating_add(self.offset);
        let (at, len) = if three_d {
            (plane, self.slice_size.saturating_mul(u64::from(self.slices)))
        } else {
            (
                plane.saturating_add(u64::from(layer) * self.slice_size).saturating_add(lo),
                hi.saturating_sub(lo),
            )
        };
        Some((at, len.max(1)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceReach {
    Whole,
    Partial,
    Unshown,
}

fn classify_reach(shown: usize, total: usize) -> SourceReach {
    if total == 0 || shown >= total {
        SourceReach::Whole
    } else if shown == 0 {
        SourceReach::Unshown
    } else {
        SourceReach::Partial
    }
}

fn layout_mip_span(va: u64, three_d: bool, plane: &texture::Plane, mip: u32, layer: u32) -> Option<(u64, u64)> {
    let l = &plane.layout;
    let m = l.mips.get(mip as usize)?;
    let lo = m.offset;
    let hi = l
        .mips
        .iter()
        .map(|x| x.offset)
        .filter(|&o| o > lo)
        .min()
        .unwrap_or(l.slice_size)
        .min(l.slice_size);
    let base = va.saturating_add(plane.offset);
    let (at, len) = if three_d {
        (base, l.slice_size.saturating_mul(u64::from(l.slices.max(1))))
    } else {
        (
            base.saturating_add(u64::from(layer) * l.slice_size.max(1)).saturating_add(lo),
            hi.saturating_sub(lo),
        )
    };
    Some((at, len.max(1)))
}

mod retile_reach_stats {
    use std::sync::atomic::{AtomicU64, Ordering};

    static WHOLE: AtomicU64 = AtomicU64::new(0);
    static PARTIAL: AtomicU64 = AtomicU64::new(0);
    static PARTIAL_FIRST_BYTE_SHOWN: AtomicU64 = AtomicU64::new(0);
    static UNSHOWN: AtomicU64 = AtomicU64::new(0);
    static KEPT_WHOLE_UNSHOWN: AtomicU64 = AtomicU64::new(0);
    static GAP_RETILED: AtomicU64 = AtomicU64::new(0);
    static GAP_UNSHOWN: AtomicU64 = AtomicU64::new(0);
    static PARKED: AtomicU64 = AtomicU64::new(0);
    static PARKED_CLEARED: AtomicU64 = AtomicU64::new(0);

    pub(super) struct Snapshot {
        pub whole: u64,
        pub partial: u64,
        pub partial_first_byte_shown: u64,
        pub unshown: u64,
        pub kept_whole_unshown: u64,
        pub gap_retiled: u64,
        pub gap_unshown: u64,
        pub parked: u64,
        pub parked_cleared: u64,
    }

    pub(super) fn note_whole() {
        WHOLE.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn note_not_whole(at: u64, len: u64) {
        let (shown, total) = crate::um::shown_page_counts(at as usize, len.max(1) as usize);
        if shown == 0 {
            UNSHOWN.fetch_add(1, Ordering::Relaxed);
        } else if shown < total {
            PARTIAL.fetch_add(1, Ordering::Relaxed);
            if crate::um::holds(at as usize, 1) {
                PARTIAL_FIRST_BYTE_SHOWN.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            WHOLE.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn note_parked() {
        PARKED.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn note_parked_cleared() {
        PARKED_CLEARED.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn note_kept_whole_unshown() {
        KEPT_WHOLE_UNSHOWN.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn note_gap_retiled(levels: u64) {
        GAP_RETILED.fetch_add(levels, Ordering::Relaxed);
    }

    pub(super) fn note_gap_unshown(levels: u64) {
        GAP_UNSHOWN.fetch_add(levels, Ordering::Relaxed);
    }

    pub(super) fn snapshot() -> Snapshot {
        Snapshot {
            whole: WHOLE.load(Ordering::Relaxed),
            partial: PARTIAL.load(Ordering::Relaxed),
            partial_first_byte_shown: PARTIAL_FIRST_BYTE_SHOWN.load(Ordering::Relaxed),
            unshown: UNSHOWN.load(Ordering::Relaxed),
            kept_whole_unshown: KEPT_WHOLE_UNSHOWN.load(Ordering::Relaxed),
            gap_retiled: GAP_RETILED.load(Ordering::Relaxed),
            gap_unshown: GAP_UNSHOWN.load(Ordering::Relaxed),
            parked: PARKED.load(Ordering::Relaxed),
            parked_cleared: PARKED_CLEARED.load(Ordering::Relaxed),
        }
    }
}

pub(crate) struct TrackedTexture {
    pub va: u64,
    pub size: u64,
    pub desc: ResourceDesc,
    shape: Shape,
    depth: bool,
    pub console_layout: Option<Arc<texture::Texture>>,
    spans: Option<Spans>,
    pub native: Option<NativeImageHandle>,
    pub vk_image: Option<Arc<NativeImage>>,
    twin: Option<(NativeImageHandle, Arc<NativeImage>)>,
    stencil_twin: Option<(NativeImageHandle, Arc<NativeImage>)>,
    packed4: Option<Packed4>,
    views: HashMap<ImageViewKey, View>,
    unmade_aliases: HashSet<ImageViewKey>,
    dirty: Vec<std::sync::atomic::AtomicU64>,
    retiled_whole: Vec<u64>,
    deferred: Vec<std::sync::atomic::AtomicU64>,
    owed: Vec<std::sync::atomic::AtomicU64>,
    defer_floor: std::sync::atomic::AtomicU32,
    direct: std::sync::atomic::AtomicBool,
    floor_wanted: std::sync::atomic::AtomicBool,
    queued: std::sync::atomic::AtomicBool,
    owners: u32,
    residency: u64,
    pinned: Vec<u64>,
    born: u64,
    made_in: u64,
    retiles: u64,
    retiled_in: u64,
    first: u32,
    reach: u64,
    whole: bool,
    named: std::sync::atomic::AtomicU64,
    refreshes: std::sync::atomic::AtomicU64,
    stored: std::sync::atomic::AtomicBool,
    over_store: std::sync::atomic::AtomicU64,
    retiled: std::sync::atomic::AtomicBool,
    claim: Option<Claim>,
    covered: std::sync::atomic::AtomicBool,
    evicted: std::sync::atomic::AtomicBool,
    seq: std::sync::atomic::AtomicU64,
    rewritten_seq: std::sync::atomic::AtomicU64,
    died_rel: u8,
    named_first: std::sync::atomic::AtomicU32,
    named_reach: std::sync::atomic::AtomicU64,
    evicted_in: u64,
    evicted_newest: bool,
    evicted_bytes: u64,
    told_since_evicted: std::sync::atomic::AtomicBool,
    husk: bool,
    released: bool,
    told_since_covered: std::sync::atomic::AtomicBool,
    cover_named: std::sync::atomic::AtomicU8,
    gpu_writes: std::sync::atomic::AtomicU64,
    gpu_write_pending: Arc<std::sync::atomic::AtomicUsize>,
    unsynced: std::sync::atomic::AtomicU64,
    dormant: std::sync::atomic::AtomicBool,
    dormant_dirty: std::sync::atomic::AtomicBool,
    twin_uav_mask: std::sync::atomic::AtomicU8,
    touched_frame: std::sync::atomic::AtomicU64,
    bound_reason: &'static str,
}

impl TrackedTexture {
    fn new(va: u64, desc: &ResourceDesc) -> TrackedTexture {
        let console_layout = resource::texture_layout(desc);
        let size = compute_size(desc, &console_layout);
        let spans = console_layout.as_ref().and_then(Spans::of);
        let console_layout = console_layout.map(Arc::new);
        let mut t = TrackedTexture {
            va,
            size,
            desc: *desc,
            shape: shape(desc),
            depth: wants_depth(desc),
            console_layout,
            spans,
            native: None,
            vk_image: None,
            twin: None,
            stencil_twin: None,
            packed4: None,
            views: HashMap::new(),
            unmade_aliases: HashSet::new(),
            dirty: Vec::new(),
            retiled_whole: Vec::new(),
            deferred: Vec::new(),
            owed: Vec::new(),
            defer_floor: std::sync::atomic::AtomicU32::new(0),
            direct: std::sync::atomic::AtomicBool::new(false),
            floor_wanted: std::sync::atomic::AtomicBool::new(false),
            queued: std::sync::atomic::AtomicBool::new(false),
            owners: 0,
            residency: 0,
            pinned: Vec::new(),
            born: 0,
            made_in: 0,
            retiles: 0,
            retiled_in: 0,
            first: 0,
            reach: size,
            whole: false,
            named: std::sync::atomic::AtomicU64::new(named_now()),
            refreshes: std::sync::atomic::AtomicU64::new(0),
            stored: std::sync::atomic::AtomicBool::new(false),
            over_store: std::sync::atomic::AtomicU64::new(0),
            retiled: std::sync::atomic::AtomicBool::new(false),
            claim: None,
            covered: std::sync::atomic::AtomicBool::new(false),
            evicted: std::sync::atomic::AtomicBool::new(false),
            seq: std::sync::atomic::AtomicU64::new(liveness::next_seq()),
            rewritten_seq: std::sync::atomic::AtomicU64::new(0),
            died_rel: NO_RELATION,
            named_first: std::sync::atomic::AtomicU32::new(0),
            named_reach: std::sync::atomic::AtomicU64::new(0),
            evicted_in: 0,
            evicted_newest: false,
            evicted_bytes: 0,
            told_since_evicted: std::sync::atomic::AtomicBool::new(false),
            husk: false,
            released: false,
            told_since_covered: std::sync::atomic::AtomicBool::new(false),
            cover_named: std::sync::atomic::AtomicU8::new(0),
            gpu_writes: std::sync::atomic::AtomicU64::new(0),
            gpu_write_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            unsynced: std::sync::atomic::AtomicU64::new(liveness::next_seq()),
            dormant: std::sync::atomic::AtomicBool::new(false),
            dormant_dirty: std::sync::atomic::AtomicBool::new(false),
            twin_uav_mask: std::sync::atomic::AtomicU8::new(0),
            touched_frame: std::sync::atomic::AtomicU64::new(crate::frame::current()),
            bound_reason: "",
        };
        t.dirty = (0..t.subresources().div_ceil(64)).map(|_| std::sync::atomic::AtomicU64::new(!0)).collect();
        t.retiled_whole = vec![0; t.dirty.len()];
        t.deferred = (0..t.dirty.len()).map(|_| std::sync::atomic::AtomicU64::new(0)).collect();
        t.owed = (0..t.dirty.len()).map(|_| std::sync::atomic::AtomicU64::new(0)).collect();
        t.reach = t.reach_from(0);
        t.named_from(0);
        t
    }

    fn named_from(&self, first: u32) {
        let first = first.min(self.shape.mips.saturating_sub(1));
        self.named_first
            .store(first, std::sync::atomic::Ordering::Relaxed);
        self.named_reach
            .store(self.reach_from(first), std::sync::atomic::Ordering::Relaxed);
    }

    fn live_reach(&self) -> u64 {
        self.named_reach.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn live_reaches(&self, at: u64, end: u64) -> bool {
        self.va < end && self.va.saturating_add(self.live_reach()) > at
    }

    fn reach_from(&self, first: u32) -> u64 {
        match &self.console_layout {
            Some(t) if t.planes.len() == 1 => {
                let plane = &t.planes[0];
                plane.offset.saturating_add(plane.layout.bytes_from(first)).clamp(1, self.size)
            }
            Some(t) => t.size.clamp(1, self.size),
            None => self.size,
        }
    }

    fn set_first(&mut self, first: u32) {
        self.first = first;
        self.reach = self.reach_from(first);
        if self.residency != 0 {
            crate::um::unkeep(self.residency);
            self.residency = crate::um::keep(self.va as usize, self.reach as usize, self.keep());
        }
    }

    fn keep(&self) -> crate::um::Keep {
        if self.vk_image.as_ref().is_some_and(|i| i.owns_memory()) { crate::um::Keep::Host } else { crate::um::Keep::Card }
    }

    fn touch_audit(&self, frame: u64) {
        if backend::texture_sweep_policy().is_some() {
            self.touched_frame
                .store(frame, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn name(&self, id: u64) -> bool {
        let frame = crate::frame::current();
        self.touch_audit(frame);
        self.seq
            .store(liveness::next_seq(), std::sync::atomic::Ordering::SeqCst);
        self.dormant
            .store(false, std::sync::atomic::Ordering::SeqCst);
        if self.covered.load(std::sync::atomic::Ordering::Relaxed) {
            liveness::renamed_after_cover(self);
            self.covered
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
        if !self.evicted.load(std::sync::atomic::Ordering::Acquire) {
            if self
                .dormant_dirty
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                push_dirty_one(id);
            }
            return false;
        }
        self.dormant_dirty
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let mut dirty = DIRTY.lock().unwrap_or_else(|e| e.into_inner());
        let back = self.evicted.swap(false, std::sync::atomic::Ordering::AcqRel);
        if back {
            liveness::came_back(self, frame);
            dirty.push(id);
            DIRTY_ANY.store(true, std::sync::atomic::Ordering::Release);
        }
        back
    }

    fn mortal(&self) -> bool {
        self.owners == 0
            && self.from_memory()
            && self.desc.flags & 0x4 == 0
            && !self.whole
            && !self.evicted.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn reaches(&self, at: u64, end: u64) -> bool {
        self.va < end && self.va.saturating_add(self.reach) > at
    }

    fn told_rewritten(&self, at: u64, len: u64, seq: u64) {
        if !self.live_reaches(at, at.saturating_add(len.max(1))) {
            return;
        }
        self.rewritten_seq
            .fetch_max(seq, std::sync::atomic::Ordering::Relaxed);
        if self.evicted.load(std::sync::atomic::Ordering::Relaxed) {
            self.told_since_evicted
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if self.covered.load(std::sync::atomic::Ordering::Relaxed) {
            self.told_since_covered
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn layers(&self) -> u32 {
        if self.desc.dimension == 4 { 1 } else { u32::from(self.desc.depth_or_array_size.max(1)) }
    }

    fn subresources(&self) -> usize {
        self.shape.mips as usize * self.layers() as usize
    }

    fn written_by_gpu(&self) -> bool {
        self.desc.flags & 0x3 != 0 || self.depth
    }

    fn bound_in_place(&self) -> bool {
        self.vk_image.as_ref().is_some_and(|i| !i.owns_memory())
    }

    fn place_target(&self) -> Option<(u64, u64)> {
        let eligible = self.written_by_gpu() || (self.owners != 0 && self.desc.flags & 0x4 != 0);
        eligible.then_some((self.va, self.size))
    }

    fn from_memory(&self) -> bool {
        self.desc.flags & 0x3 == 0
            && !self.depth
            && self.shape.samples <= 1
            && !self.bound_in_place()
    }

    fn bound_target(&self) -> bool {
        (self.written_by_gpu() || self.desc.flags & 0x4 != 0) && self.bound_in_place()
    }

    fn storage_view_asked(&self) {
        self.mark_unsynced();
    }

    fn by_level(&self) -> bool {
        self.from_memory() && self.desc.flags & 0x4 == 0
    }

    fn source_span(&self, mip: u32, layer: u32) -> Option<(u64, u64)> {
        self.spans.as_ref()?.subresource_span(self.va, self.desc.dimension == 4, mip, layer)
    }

    fn source_shown(&self, mip: u32, layer: u32) -> bool {
        let Some((at, len)) = self.source_span(mip, layer) else {
            return true;
        };
        crate::um::shown_page_counts(at as usize, len as usize).0 != 0
    }

    fn subresource_bit(&self, mip: u32, layer: u32) -> usize {
        mip as usize * self.layers() as usize + layer as usize
    }

    fn is_retiled_whole(&self, mip: u32, layer: u32) -> bool {
        let bit = self.subresource_bit(mip, layer);
        self.retiled_whole.get(bit / 64).is_some_and(|w| w & (1 << (bit % 64)) != 0)
    }

    fn set_retiled_whole(&mut self, mip: u32, layer: u32, whole: bool) {
        let bit = self.subresource_bit(mip, layer);
        if let Some(w) = self.retiled_whole.get_mut(bit / 64) {
            if whole {
                *w |= 1 << (bit % 64);
            } else {
                *w &= !(1 << (bit % 64));
            }
        }
    }

    fn clear_retiled_whole_all(&mut self) {
        self.retiled_whole.fill(0);
    }

    fn resident(&self) -> u32 {
        (self.first..self.shape.mips).find(|&mip| self.source_shown(mip, 0)).unwrap_or(self.shape.mips)
    }

    fn dirty_bit(&self, bit: usize) -> bool {
        self.marked_bit(bit) || self.deferred_bit(bit) || self.owed_bit(bit)
    }

    fn marked_bit(&self, bit: usize) -> bool {
        self.dirty
            .get(bit / 64)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Relaxed) & (1 << (bit % 64)) != 0)
    }

    fn deferred_bit(&self, bit: usize) -> bool {
        self.deferred
            .get(bit / 64)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Relaxed) & (1 << (bit % 64)) != 0)
    }

    fn owed_bit(&self, bit: usize) -> bool {
        self.owed
            .get(bit / 64)
            .is_some_and(|w| w.load(std::sync::atomic::Ordering::Relaxed) & (1 << (bit % 64)) != 0)
    }

    fn park_owed(&self, bit: usize) {
        if !self.owed_bit(bit) {
            retile_reach_stats::note_parked();
        }
        if let (Some(o), Some(w)) = (self.owed.get(bit / 64), self.dirty.get(bit / 64)) {
            o.fetch_or(1 << (bit % 64), std::sync::atomic::Ordering::Relaxed);
            w.fetch_and(!(1 << (bit % 64)), std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn clear_dirty_bit(&self, bit: usize) {
        if self.owed_bit(bit) {
            retile_reach_stats::note_parked_cleared();
        }
        for words in [&self.dirty, &self.deferred, &self.owed] {
            if let Some(w) = words.get(bit / 64) {
                w.fetch_and(!(1 << (bit % 64)), std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    fn defer_bit(&self, bit: usize) {
        if let (Some(d), Some(w)) = (self.deferred.get(bit / 64), self.dirty.get(bit / 64)) {
            d.fetch_or(1 << (bit % 64), std::sync::atomic::Ordering::Relaxed);
            w.fetch_and(!(1 << (bit % 64)), std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn fill_dirty(&self, value: u64) {
        for w in &self.dirty {
            w.store(value, std::sync::atomic::Ordering::Relaxed);
        }
        if value == 0 {
            for w in &self.deferred {
                w.store(0, std::sync::atomic::Ordering::Relaxed);
            }
            for w in &self.owed {
                w.store(0, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    fn any_dirty(&self) -> bool {
        self.dirty_words().iter().any(|&w| w != 0)
    }

    fn dirty_words(&self) -> Vec<u64> {
        use std::sync::atomic::Ordering::Relaxed;
        self.dirty
            .iter()
            .zip(&self.deferred)
            .zip(&self.owed)
            .map(|((w, d), o)| w.load(Relaxed) | d.load(Relaxed) | o.load(Relaxed))
            .collect()
    }

    fn dirty_from(&self, first: u32) -> bool {
        (first as usize * self.layers() as usize..self.subresources()).any(|bit| self.dirty_bit(bit))
    }

    fn first_taken(&self) -> u32 {
        self.first.max(self.defer_floor.load(std::sync::atomic::Ordering::Acquire))
    }

    fn lower_defer(&self, first: u32) -> bool {
        let was = self.defer_floor.fetch_min(first, std::sync::atomic::Ordering::AcqRel);
        was > first && self.dirty_from(first.max(self.first))
    }

    fn named_for_use(&self, first: u32, direct: bool) -> bool {
        if direct {
            self.direct.store(true, std::sync::atomic::Ordering::Release);
        }
        self.lower_defer(if direct { 0 } else { first })
    }

    fn deferrable(&self) -> Result<(), defer_finer::NotDeferred> {
        let plain = self.from_memory()
            && !self.written_by_gpu()
            && self.desc.flags & 0x4 == 0
            && self.twin.is_none()
            && self.stencil_twin.is_none()
            && self.packed4.is_none()
            && !self.whole;
        if !plain {
            Err(defer_finer::NotDeferred::TargetOrUav)
        } else if self.direct.load(std::sync::atomic::Ordering::Acquire) {
            Err(defer_finer::NotDeferred::DirectUse)
        } else {
            Ok(())
        }
    }

    fn defer_verdict(
        &self,
        named: u32,
        ask: bool,
        floor: &mut dyn FnMut() -> Result<u32, defer_finer::NotDeferred>,
    ) -> (u32, defer_finer::NotDeferred) {
        use std::sync::atomic::Ordering;
        if let Err(why) = self.deferrable() {
            self.defer_floor.store(0, Ordering::Release);
            return (0, why);
        }
        let kept = self.defer_floor.load(Ordering::Acquire);
        if !ask {
            return (kept, defer_finer::NotDeferred::SlotNames);
        }
        match floor() {
            Ok(f) => {
                let below = f.min(named).min(self.shape.mips);
                self.defer_floor.store(below, Ordering::Release);
                (below, defer_finer::NotDeferred::SlotNames)
            }
            Err(why) => (kept, why),
        }
    }

    fn queued(&self) -> bool {
        self.queued.load(std::sync::atomic::Ordering::Acquire)
    }

    fn set_queued(&self, queued: bool) {
        self.queued.store(queued, std::sync::atomic::Ordering::Release);
    }

    fn try_queue(&self) -> bool {
        self.queued
            .compare_exchange(false, true, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire)
            .is_ok()
    }

    fn mark(&self, mip: u32, layer: u32) {
        let bit = mip as usize * self.layers() as usize + layer as usize;
        if let Some(w) = self.dirty.get(bit / 64) {
            w.fetch_or(1 << (bit % 64), std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn mark_bytes(&self, at: u64, len: u64) {
        let Some(hits) = self.byte_hits(at, len) else {
            self.fill_dirty(!0);
            return;
        };
        for (mip, layer) in hits {
            self.mark(mip, layer);
        }
    }

    fn byte_hits(&self, at: u64, len: u64) -> Option<Vec<(u32, u32)>> {
        let spans = self.spans.as_ref()?;
        let from = at.saturating_sub(self.va).saturating_sub(spans.offset);
        let to = at.saturating_add(len).saturating_sub(self.va).saturating_sub(spans.offset);
        if to <= from {
            return Some(Vec::new());
        }
        let three_d = self.desc.dimension == 4;
        let layers = self.layers();
        let mips = (self.shape.mips as usize).min(spans.mips.len());
        let first = (from / spans.slice_size).min(u64::from(spans.slices));
        let last = ((to - 1) / spans.slice_size).min(u64::from(spans.slices.saturating_sub(1)));
        let mut hits = Vec::new();
        for s in first..=last {
            let layer = if three_d { 0 } else { s as u32 };
            if layer >= layers {
                continue;
            }
            let base = s * spans.slice_size;
            for (m, &(lo, hi)) in spans.mips[..mips].iter().enumerate() {
                if base + lo < to && base + hi > from {
                    hits.push((m as u32, layer));
                }
            }
        }
        Some(hits)
    }

    fn first_reachable_dirty_mip(&self) -> Option<u32> {
        let layers = self.layers();
        for mip in self.first_taken()..self.shape.mips {
            for layer in 0..layers {
                let bit = mip as usize * layers as usize + layer as usize;
                if !self.dirty_bit(bit) {
                    continue;
                }
                let reach = self.source_span(mip, layer).map_or(SourceReach::Whole, |(at, len)| {
                    let (shown, total) = crate::um::shown_page_counts(at as usize, len as usize);
                    classify_reach(shown, total)
                });
                if reach != SourceReach::Unshown {
                    return Some(mip);
                }
            }
        }
        None
    }

    fn take_dirty(&mut self, id: u64, paged: bool) -> Vec<(u32, u32, u32)> {
        let (image, va) = (self.native.map(|n| n.image), self.va);
        let mut unknown = false;
        let runs = self.take_dirty_with_defer(
            paged,
            |at, len| {
                let (shown, total) = crate::um::shown_page_counts(at as usize, len as usize);
                classify_reach(shown, total)
            },
            || {
                let floor = slot_floor(image, va);
                unknown |= floor == Err(defer_finer::NotDeferred::FloorUnknown);
                floor
            },
        );
        if unknown {
            want_floor(id, self);
        }
        runs
    }

    #[cfg(test)]
    fn take_dirty_with(
        &mut self,
        paged: bool,
        probe: impl FnMut(u64, u64) -> SourceReach,
    ) -> Vec<(u32, u32, u32)> {
        self.take_dirty_with_defer(paged, probe, || Err(defer_finer::NotDeferred::SlotRulesOff))
    }

    fn take_dirty_with_defer(
        &mut self,
        paged: bool,
        mut probe: impl FnMut(u64, u64) -> SourceReach,
        mut floor: impl FnMut() -> Result<u32, defer_finer::NotDeferred>,
    ) -> Vec<(u32, u32, u32)> {
        let layers = self.layers();
        let named = self.named_first.load(std::sync::atomic::Ordering::Relaxed);
        let (mut below, mut why) = (0, defer_finer::NotDeferred::SlotNames);
        let kept = self.defer_floor.load(std::sync::atomic::Ordering::Acquire);
        let ask = (self.first.max(kept)..named.min(self.shape.mips))
            .any(|mip| (0..layers).any(|layer| self.dirty_bit(self.subresource_bit(mip, layer))));
        if kept != 0 || ask {
            (below, why) = self.defer_verdict(named, ask, &mut floor);
        }
        let mut runs: Vec<(u32, u32, u32)> = Vec::new();
        for mip in self.first..self.shape.mips {
            for layer in 0..layers {
                let bit = mip as usize * layers as usize + layer as usize;
                let (marked, left) = (self.marked_bit(bit), self.deferred_bit(bit));
                let owed = self.owed_bit(bit);
                if !marked && !left && !owed {
                    continue;
                }
                let span = self.source_span(mip, layer);
                let len = span.map_or(0, |(_, len)| len);
                if mip < below {
                    if marked && span.is_none_or(|(at, len)| probe(at, len) != SourceReach::Unshown) {
                        defer_finer::note_deferred(len);
                    }
                    if marked {
                        self.defer_bit(bit);
                    }
                    continue;
                }
                let not_left = (mip < named && mip >= below).then_some(why);
                let retiled = |not_left: Option<defer_finer::NotDeferred>| {
                    if left {
                        defer_finer::note_promoted(len);
                    }
                    if let Some(why) = not_left {
                        defer_finer::note_not_deferred(why, len);
                    }
                };
                let reach = span.map_or(SourceReach::Whole, |(at, len)| probe(at, len));
                match reach {
                    SourceReach::Unshown => {
                        if left || owed {
                            continue;
                        }
                        if self.is_retiled_whole(mip, layer) {
                            self.clear_dirty_bit(bit);
                            retile_reach_stats::note_kept_whole_unshown();
                            continue;
                        }
                        if paged {
                            continue;
                        }
                        self.park_owed(bit);
                        continue;
                    }
                    SourceReach::Partial => {
                        self.clear_dirty_bit(bit);
                        self.set_retiled_whole(mip, layer, false);
                        append_retile_run(&mut runs, mip, layer);
                        retiled(not_left);
                    }
                    SourceReach::Whole => {
                        self.clear_dirty_bit(bit);
                        self.set_retiled_whole(mip, layer, true);
                        append_retile_run(&mut runs, mip, layer);
                        retiled(not_left);
                    }
                }
            }
        }
        runs
    }

    fn reachable_dirty(&self) -> bool {
        self.dirty_from(self.first_taken())
    }

    fn mark_unsynced(&self) {
        self.unsynced.fetch_max(liveness::next_seq(), std::sync::atomic::Ordering::Release);
    }

    fn in_sync_since(&self, at: u64, len: u64, since: u64, image: bool) -> bool {
        use std::sync::atomic::Ordering;
        if !image
            || !self.from_memory()
            || self.written_by_gpu()
            || self.desc.flags & 0x4 != 0
            || self.twin.is_some()
            || self.stencil_twin.is_some()
            || self.evicted.load(Ordering::Acquire)
            || self.dormant.load(Ordering::Acquire)
            || self.gpu_write_pending.load(Ordering::Acquire) != 0
            || self.unsynced.load(Ordering::Acquire) >= since
        {
            return false;
        }
        let Some(hits) = self.byte_hits(at, len) else {
            return false;
        };
        hits.into_iter().all(|(mip, layer)| {
            mip >= self.first && !self.dirty_bit(self.subresource_bit(mip, layer)) && self.is_retiled_whole(mip, layer)
        })
    }
}

fn append_retile_run(runs: &mut Vec<(u32, u32, u32)>, mip: u32, layer: u32) {
    match runs.last_mut() {
        Some((m, first, n)) if *m == mip && *first + *n == layer => *n += 1,
        _ => runs.push((mip, layer, 1)),
    }
}

fn with_uncovered_levels(
    runs: &[(u32, u32, u32)],
    uncovered: std::ops::Range<u32>,
    mut shown: impl FnMut(u32) -> bool,
) -> Vec<(u32, u32, u32)> {
    let mut out = runs.to_vec();
    let mut added = 0;
    for mip in uncovered {
        if runs.iter().any(|&(m, first, _)| m == mip && first == 0) || !shown(mip) {
            continue;
        }
        out.push((mip, 0, 1));
        added += 1;
    }
    if added != 0 {
        out.sort_unstable();
        retile_reach_stats::note_gap_retiled(added);
    }
    out
}

#[derive(Clone)]
struct GpuWriteGuard {
    _inner: Arc<GpuWriteGuardInner>,
}

struct GpuWriteGuardInner(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for GpuWriteGuardInner {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}

impl GpuWriteGuard {
    fn begin(entry: &TrackedTexture) -> Self {
        use std::sync::atomic::Ordering;
        entry.gpu_write_pending.fetch_add(1, Ordering::AcqRel);
        entry.gpu_writes.fetch_add(1, Ordering::Release);
        Self {
            _inner: Arc::new(GpuWriteGuardInner(Arc::clone(&entry.gpu_write_pending))),
        }
    }
}

pub(crate) struct RetileHold {
    _images: Vec<Arc<NativeImage>>,
    _gpu_write: Option<GpuWriteGuard>,
}

impl RetileHold {
    pub(crate) fn is_empty(&self) -> bool {
        self._images.is_empty() && self._gpu_write.is_none()
    }
}

#[derive(Clone)]
pub(crate) struct RetileJob {
    va: u64,
    desc: ResourceDesc,
    image: Arc<NativeImage>,
    layout: Arc<texture::Texture>,
    runs: Vec<(u32, u32, u32)>,
    gpu_write: Option<GpuWriteGuard>,
}

#[derive(Default)]
struct Store {
    next: u64,
    entries: crate::d3d12x::slot_map::FastMap<u64, TrackedTexture>,
    at: BTreeMap<u64, Vec<u64>>,
    buckets: crate::d3d12x::slot_map::FastMap<u64, Vec<u64>>,
    gone_dead: HashMap<(u64, Shape), (u64, u8)>,
    unmapped_whole: std::collections::VecDeque<(std::time::Instant, u64, u64)>,
}

const GONE_DEAD_KEPT: usize = 1 << 17;
const UNMAPPED_FOR: std::time::Duration = std::time::Duration::from_secs(1);

fn is_unmapped_sweep_candidate(
    e: &TrackedTexture,
    now: u64,
    idle_frames: u64,
    has_shown_pages: impl Fn(u64, u64) -> bool,
) -> bool {
    e.native.is_some()
        && e.from_memory()
        && now.saturating_sub(e.touched_frame.load(std::sync::atomic::Ordering::Relaxed))
            >= idle_frames
        && !has_shown_pages(e.va, e.reach.min(64 << 20))
}

fn whole_unmapped(e: &TrackedTexture) -> bool {
    e.mortal()
        && !e.released
        && e.vk_image
            .as_ref()
            .is_some_and(|i| !i.paged() && i.owns_memory())
        && crate::um::shown_page_counts(e.va as usize, e.live_reach().max(1) as usize).0 == 0
}

fn same_texture(a: &TrackedTexture, b: &TrackedTexture) -> bool {
    a.va == b.va && a.shape == b.shape
}

fn layout_key(e: &TrackedTexture) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    e.shape.hash(&mut h);
    h.finish()
}

const REL_SAME_VA_SAME_LAYOUT: u8 = 0;
const REL_SAME_VA_OTHER_LAYOUT: u8 = 1;
const REL_INSIDE: u8 = 2;
const REL_CONTAINS: u8 = 3;
const REL_PARTIAL: u8 = 4;
const RELATIONS: usize = 5;
const NO_RELATION: u8 = u8::MAX;

fn relation(dead: &TrackedTexture, witness: &TrackedTexture) -> u8 {
    let (d0, d1) = (dead.va, dead.va.saturating_add(dead.live_reach()));
    let (w0, w1) = (witness.va, witness.va.saturating_add(witness.live_reach()));
    if d0 == w0 {
        if dead.shape == witness.shape {
            REL_SAME_VA_SAME_LAYOUT
        } else {
            REL_SAME_VA_OTHER_LAYOUT
        }
    } else if w0 >= d0 && w1 <= d1 {
        REL_INSIDE
    } else if d0 >= w0 && d1 <= w1 {
        REL_CONTAINS
    } else {
        REL_PARTIAL
    }
}

const BUCKET: u32 = 21;

fn buckets(at: u64, size: u64) -> std::ops::RangeInclusive<u64> {
    (at >> BUCKET)..=(at.saturating_add(size.max(1) - 1) >> BUCKET)
}

impl Store {
    fn find(&self, va: u64, desc: &ResourceDesc) -> Option<u64> {
        let ids = self.at.get(&va)?;
        let want = shape(desc);
        let want_depth = wants_depth(desc);
        let pick = |test: &dyn Fn(&TrackedTexture) -> bool| {
            ids.iter().copied().find(|id| self.entries.get(id).is_some_and(|e| e.shape == want && test(e)))
        };
        pick(&|e| e.desc.flags == desc.flags && e.desc.format == desc.format)
            .or_else(|| pick(&|e| e.depth == want_depth && refusal(&e.desc, desc).is_none()))
            .or_else(|| pick(&|e| refusal(&e.desc, desc).is_none()))
    }

    fn overlapping(&self, at: u64, len: u64) -> Vec<u64> {
        if len == 0 {
            return Vec::new();
        }
        let end = at.saturating_add(len);
        let mut ids: Vec<u64> = buckets(at, len)
            .filter_map(|b| self.buckets.get(&b))
            .flatten()
            .copied()
            .filter(|id| self.entries.get(id).is_some_and(|e| e.va < end && e.va.saturating_add(e.size) > at))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    fn has_other_overlapping(&self, id: u64, at: u64, len: u64) -> bool {
        if len == 0 {
            return false;
        }
        let end = at.saturating_add(len);
        for b in buckets(at, len) {
            let Some(list) = self.buckets.get(&b) else {
                continue;
            };
            for &other in list {
                if other != id
                    && self
                        .entries
                        .get(&other)
                        .is_some_and(|e| e.va < end && e.va.saturating_add(e.size) > at)
                {
                    return true;
                }
            }
        }
        false
    }

    fn targets_over(&self, id: u64, at: u64, len: u64, drawn: impl Fn(&TrackedTexture) -> bool) -> usize {
        self.overlapping(at, len)
            .into_iter()
            .filter(|&o| o != id)
            .filter(|o| self.entries.get(o).is_some_and(&drawn))
            .count()
    }

    fn gpu_write_runs(
        &self,
        spans: impl IntoIterator<Item = (u64, u64)>,
    ) -> Vec<(u64, Vec<(u32, u32, u32)>)> {
        let mut by_texture = BTreeMap::<u64, BTreeSet<(u32, u32)>>::new();
        let seq = liveness::next_seq();
        for (at, len) in spans {
            for id in self.overlapping(at, len) {
                let entry = &self.entries[&id];
                entry.told_rewritten(at, len, seq);
                if entry.from_memory()
                    && !entry.evicted.load(std::sync::atomic::Ordering::Relaxed)
                    && let Some(hits) = entry.byte_hits(at, len)
                {
                    by_texture.entry(id).or_default().extend(
                        hits.into_iter().filter(|&(mip, _)| mip >= entry.first),
                    );
                }
            }
        }
        by_texture.into_iter()
            .filter_map(|(id, hits)| {
                let mut runs = Vec::new();
                for (mip, layer) in hits {
                    append_retile_run(&mut runs, mip, layer);
                }
                if runs.is_empty() {
                    return None;
                }
                Some((id, runs))
            })
            .collect()
    }

    fn dead_by(&self, id: u64, witness: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if id == witness {
            return false;
        }
        let (Some(o), Some(n)) = (self.entries.get(&id), self.entries.get(&witness)) else {
            return false;
        };
        let rewritten = o.rewritten_seq.load(Relaxed);
        rewritten > o.seq.load(Relaxed)
            && n.seq.load(Relaxed) > rewritten
            && !same_texture(o, n)
            && n.live_reaches(o.va, o.va.saturating_add(o.live_reach()))
    }

    fn witness_of(&self, id: u64) -> Option<u64> {
        use std::sync::atomic::Ordering::Relaxed;
        let o = self.entries.get(&id)?;
        let rewritten = o.rewritten_seq.load(Relaxed);
        if rewritten <= o.seq.load(Relaxed) {
            return None;
        }
        let reach = o.live_reach();
        if reach == 0 {
            return None;
        }
        let end = o.va.saturating_add(reach);
        for b in buckets(o.va, reach) {
            let Some(list) = self.buckets.get(&b) else {
                continue;
            };
            for &n in list {
                if n != id
                    && self.entries.get(&n).is_some_and(|x| {
                        x.va < end
                            && x.va.saturating_add(x.size) > o.va
                            && !same_texture(o, x)
                            && x.live_reaches(o.va, end)
                            && x.seq.load(Relaxed) > rewritten
                    })
                {
                    return Some(n);
                }
            }
        }
        None
    }

    fn release_dead(
        &mut self,
        candidates: &[(u64, u64)],
        frame: u64,
    ) -> Vec<(Release, u64)> {
        use std::sync::atomic::Ordering;
        let mut releases = Vec::new();
        for &(id, witness) in candidates {
            if !self
                .entries
                .get(&id)
                .is_some_and(|e| e.mortal() && !e.covered.load(Ordering::Relaxed))
                || !self.dead_by(id, witness)
            {
                liveness::found_live();
                continue;
            }
            let rel = match (self.entries.get(&id), self.entries.get(&witness)) {
                (Some(o), Some(n)) => relation(o, n),
                _ => continue,
            };
            let Some(e) = self.entries.get_mut(&id) else {
                continue;
            };
            e.covered.store(true, Ordering::Relaxed);
            e.told_since_covered.store(false, Ordering::Relaxed);
            e.died_rel = rel;
            ANY_COVERED.store(true, Ordering::Relaxed);
            liveness::died(rel);
            let Some(image) = e.vk_image.clone() else {
                continue;
            };
            if !image.paged() {
                if image.owns_memory() {
                    let bytes = self.retire_dead(id, frame, "dead: its bytes were rewritten after the title last named it, and another shape was named over them since");
                    liveness::released_whole(bytes, false);
                }
                continue;
            }
            let level = e.shape.mips;
            let held = image.held();
            if held == 0 {
                continue;
            }
            if let Some(ticket) = image.plan_release(level) {
                for mip in 0..level {
                    e.mark(mip, 0);
                }
                e.clear_retiled_whole_all();
                e.evicted.store(true, Ordering::Release);
                e.mark_unsynced();
                liveness::evicted(e, frame, false, held);
                releases.push((
                    Release(ReleaseJob {
                        image,
                        level,
                        ticket,
                        va: e.va,
                        evicted: true,
                        guarded_id: None,
                    }),
                    e.born,
                ));
            }
        }
        releases
    }

    fn retire_dead(&mut self, id: u64, frame: u64, why: &'static str) -> u64 {
        let Some(e) = self.entries.get(&id) else {
            return 0;
        };
        let bytes = e
            .vk_image
            .iter()
            .chain(e.twin.iter().map(|(_, t)| t))
            .chain(e.stencil_twin.iter().map(|(_, t)| t))
            .filter(|i| i.owns_memory())
            .map(|i| i.held())
            .sum();
        if self.gone_dead.len() >= GONE_DEAD_KEPT {
            self.gone_dead.clear();
        }
        self.gone_dead.insert((e.va, e.shape), (frame, e.died_rel));
        self.retire_after(id, None, &|| why.into());
        bytes
    }

    fn note_unmapped(&mut self, ids: &[u64], now: std::time::Instant) {
        for &id in ids {
            if let Some(e) = self.entries.get(&id).filter(|e| whole_unmapped(e)) {
                self.unmapped_whole.push_back((
                    now,
                    id,
                    e.seq.load(std::sync::atomic::Ordering::Relaxed),
                ));
            }
        }
    }

    fn collect_unmapped_sweep_candidates(
        &self,
        cursor: &std::sync::atomic::AtomicUsize,
        budget: usize,
        now: u64,
        idle_frames: u64,
        has_shown_pages: impl Fn(u64, u64) -> bool,
    ) -> Vec<u64> {
        use std::sync::atomic::Ordering;
        if budget == 0 {
            return Vec::new();
        }
        let len = self.entries.len();
        if len == 0 {
            return Vec::new();
        }
        let start = cursor.load(Ordering::Relaxed) % len;
        let next = if start.saturating_add(budget) >= len {
            0
        } else {
            start + budget
        };
        cursor.store(next, Ordering::Relaxed);
        let mut evict = Vec::new();
        for (&id, e) in self.entries.iter().skip(start).take(budget) {
            if is_unmapped_sweep_candidate(e, now, idle_frames, &has_shown_pages) {
                evict.push(id);
            }
        }
        evict
    }

    fn retire_unmapped_sweep_candidates(
        &mut self,
        candidates: &[u64],
        now: u64,
        idle_frames: u64,
        has_shown_pages: impl Fn(u64, u64) -> bool,
    ) -> usize {
        use std::sync::atomic::Ordering;
        let mut evicted = 0usize;
        for &id in candidates {
            let still_unmapped = self.entries.get(&id).is_some_and(|e| {
                is_unmapped_sweep_candidate(e, now, idle_frames, &has_shown_pages)
                    && (!super::slot_map::rules()
                        || claim_entry(e, e.seq.load(Ordering::Relaxed))
                            == super::slot_map::Verdict::Go)
            });
            if still_unmapped {
                self.retire(id, &|| "unmapped texture sweep".into());
                evicted += 1;
            }
        }
        evicted
    }

    fn retire_unmapped(&mut self, now: std::time::Instant, budget: usize, frame: u64) {
        let mut looked = 0;
        while looked < budget
            && let Some(&(at, id, seq)) = self.unmapped_whole.front()
            && now.duration_since(at) >= UNMAPPED_FOR
        {
            self.unmapped_whole.pop_front();
            looked += 1;
            let dead = self.entries.get(&id).is_some_and(|e| {
                e.seq.load(std::sync::atomic::Ordering::Relaxed) == seq && whole_unmapped(e)
            });
            if dead {
                if super::slot_map::rules()
                    && claim_entry(&self.entries[&id], seq) != super::slot_map::Verdict::Go
                {
                    self.unmapped_whole.push_back((now, id, seq));
                    continue;
                }
                if let Some(e) = self.entries.get_mut(&id) {
                    e.died_rel = NO_RELATION;
                }
                let bytes = self.retire_dead(
                    id,
                    frame,
                    "dead: the title unmapped every page of its range",
                );
                liveness::released_whole(bytes, true);
            }
        }
    }

    #[cfg(test)]
    fn newest_over_bytes(&self, id: u64) -> bool {
        let Some(e) = self.entries.get(&id) else {
            return false;
        };
        let (at, end) = (e.va, e.va.saturating_add(e.live_reach()));
        let seq = e.seq.load(std::sync::atomic::Ordering::Relaxed);
        !self.overlapping(at, e.live_reach()).into_iter().any(|o| {
            o != id
                && self.entries.get(&o).is_some_and(|x| {
                    x.live_reaches(at, end)
                        && x.seq.load(std::sync::atomic::Ordering::Relaxed) > seq
                })
        })
    }

    fn widen(&mut self, id: u64, first: u32, claim: Claim) -> bool {
        let Some(e) = self.entries.get_mut(&id) else {
            return false;
        };
        if first >= e.first {
            return false;
        }
        e.set_first(first);
        e.claim = Some(claim);
        e.vk_image.is_some() && e.from_memory() && e.reachable_dirty() && e.try_queue()
    }

    fn bucket_insert(&mut self, id: u64, va: u64, size: u64) {
        for b in buckets(va, size) {
            let list = self.buckets.entry(b).or_default();
            if !list.contains(&id) {
                list.push(id);
            }
        }
    }

    fn bucket_remove(&mut self, id: u64, va: u64, size: u64) {
        for b in buckets(va, size) {
            if let Some(ids) = self.buckets.get_mut(&b) {
                ids.retain(|&k| k != id);
                if ids.is_empty() {
                    self.buckets.remove(&b);
                }
            }
        }
    }

    fn un_husk(&mut self, id: u64) -> bool {
        let Some((va, size)) = self.entries.get_mut(&id).and_then(|e| {
            std::mem::take(&mut e.husk).then_some((e.va, e.size))
        }) else {
            return false;
        };
        self.bucket_insert(id, va, size);
        true
    }

    fn visit_chunk(
        &self,
        cursor: Option<u64>,
        step: usize,
        mut visit: impl FnMut(u64, &TrackedTexture),
    ) -> Option<u64> {
        let step = step.max(1);
        let range = match cursor {
            Some(va) => (std::ops::Bound::Excluded(va), std::ops::Bound::Unbounded),
            None => (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded),
        };
        let mut visited = 0usize;
        for (&va, ids) in self.at.range(range) {
            for &id in ids {
                if let Some(e) = self.entries.get(&id) {
                    visited += 1;
                    visit(id, e);
                }
            }
            if visited >= step {
                return Some(va);
            }
        }
        None
    }

    fn insert(&mut self, entry: TrackedTexture) -> u64 {
        self.next += 1;
        let id = self.next;
        if !self.gone_dead.is_empty()
            && let Some((gone, rel)) = self.gone_dead.remove(&(entry.va, entry.shape))
        {
            liveness::whole_back(crate::frame::current().saturating_sub(gone), rel);
        }
        self.at.entry(entry.va).or_default().push(id);
        spans::set(id, entry.va, Some(entry.size));
        if !entry.husk {
            for b in buckets(entry.va, entry.size) {
                self.buckets.entry(b).or_default().push(id);
            }
        }
        self.entries.insert(id, entry);
        id
    }

    fn retire(&mut self, id: u64, why: &dyn Fn() -> String) {
        self.retire_after(id, None, why);
    }

    fn husk(&mut self, id: u64, frame: u64) -> u64 {
        use std::sync::atomic::Ordering;
        let (va, size, was_husk, held, gone, pins, born) = {
            let Some(e) = self.entries.get_mut(&id) else {
                return 0;
            };
            let held = e.vk_image.as_ref().map_or(0, |i| i.held());
            for mip in 0..e.shape.mips {
                for layer in 0..e.layers() {
                    e.mark(mip, layer);
                }
            }
            e.clear_retiled_whole_all();
            e.evicted.store(true, Ordering::Release);
            e.mark_unsynced();
            liveness::evicted(e, frame, false, held);
            let was_husk = std::mem::replace(&mut e.husk, true);
            let pins = ResidencyPins(
                std::mem::take(&mut e.residency),
                std::mem::take(&mut e.pinned),
            );
            e.native = None;
            e.defer_floor.store(0, Ordering::Release);
            e.twin_uav_mask.store(0, Ordering::Relaxed);
            e.unmade_aliases.clear();
            let gone = (
                std::mem::take(&mut e.views),
                e.vk_image.take(),
                e.twin.take(),
                e.stencil_twin.take(),
                e.packed4.take(),
            );
            (e.va, e.size, was_husk, held, gone, pins, e.born)
        };
        if !was_husk {
            self.bucket_remove(id, va, size);
        }
        crate::d3d12x::slot_map::gone(&images_of(&gone.1, &gone.2, &gone.3));
        sync::retire_since((gone, pins), born);
        if held == 0 {
            crate::d3d12x::slot_map::res_pass(|r| r.husks_empty += 1);
        }
        held
    }

    fn retire_after(&mut self, id: u64, since: Option<u64>, why: &dyn Fn() -> String) {
        let Some(e) = self.entries.remove(&id) else {
            return;
        };
        if e.released {
            RELEASED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
        }
        if let Some(native) = e.native {
            crate::d3d12x::slot_map::destroyed_any(native.image, &why());
        }
        crate::d3d12x::slot_map::gone(&images_of(&e.vk_image, &e.twin, &e.stencil_twin));
        if let Some(ids) = self.at.get_mut(&e.va) {
            ids.retain(|&k| k != id);
            if ids.is_empty() {
                self.at.remove(&e.va);
            }
        }
        spans::set(id, e.va, None);
        if !e.husk {
            self.bucket_remove(id, e.va, e.size);
        }
        let pins = ResidencyPins(e.residency, e.pinned);
        sync::retire_since(
            (e.views, e.vk_image, e.twin, e.stencil_twin, e.packed4, pins),
            since.unwrap_or(e.born),
        );
    }

    fn get_or_insert(&mut self, va: u64, desc: &ResourceDesc, first: u32, claim: Claim) -> (u64, bool) {
        match self.find(va, desc) {
            Some(id) => (id, self.widen(id, first, claim)),
            None => {
                self.note_parted(va, desc);
                let mut entry = TrackedTexture::new(va, desc);
                entry.first = first.min(entry.shape.mips.saturating_sub(1));
                entry.reach = entry.reach_from(entry.first);
                entry.named_from(entry.first);
                entry.claim = Some(claim);
                (self.insert(entry), false)
            }
        }
    }

    fn note_parted(&self, va: u64, desc: &ResourceDesc) {
        let want = shape(desc);
        let Some((held, reason)) = self.at.get(&va).into_iter().flatten().find_map(|id| {
            let e = self.entries.get(id).filter(|e| e.shape == want)?;
            Some((e.desc, refusal(&e.desc, desc)?))
        }) else {
            return;
        };
        note_alias_parted(va, &held, desc, reason);
    }
}

static TEXTURES: OnceLock<RwLock<Store>> = OnceLock::new();
static PENDING_RETILES: Mutex<Vec<(u64, u64, u64)>> = Mutex::new(Vec::new());
static PENDING_RETILES_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static DIRTY: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static DIRTY_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static UNMAPPED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static UNMAPPED_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
fn push_dirty_one(id: u64) {
    let mut dirty = DIRTY.lock().unwrap_or_else(|e| e.into_inner());
    dirty.push(id);
    DIRTY_ANY.store(true, std::sync::atomic::Ordering::Release);
}

#[inline]
fn extend_dirty(ids: impl IntoIterator<Item = u64>) {
    let mut dirty = DIRTY.lock().unwrap_or_else(|e| e.into_inner());
    let before = dirty.len();
    dirty.extend(ids);
    if dirty.len() > before {
        DIRTY_ANY.store(true, std::sync::atomic::Ordering::Release);
    }
}

#[inline]
fn extend_pending_retiles(notices: impl IntoIterator<Item = (u64, u64, u64)>) {
    let mut pending = PENDING_RETILES.lock().unwrap_or_else(|e| e.into_inner());
    let before = pending.len();
    pending.extend(notices);
    if pending.len() > before {
        PENDING_RETILES_ANY.store(true, std::sync::atomic::Ordering::Release);
    }
}
static PAGE_OWNERS: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);
static ALIAS_FIND_WOULD_REFUSE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ALIAS_FIND_MISSING_STORAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ALIAS_FIND_MISSING_COLOR_RT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ALIAS_FIND_INCOMPATIBLE_FORMAT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static VIEW_USAGE_REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AliasCompatStats {
    pub find_would_refuse: u64,
    pub find_missing_storage: u64,
    pub find_missing_color_rt: u64,
    pub find_incompatible_format: u64,
    pub view_usage_refused: u64,
}

#[cfg(test)]
pub(crate) fn alias_compat_stats() -> AliasCompatStats {
    use std::sync::atomic::Ordering;
    AliasCompatStats {
        find_would_refuse: ALIAS_FIND_WOULD_REFUSE.load(Ordering::Relaxed),
        find_missing_storage: ALIAS_FIND_MISSING_STORAGE.load(Ordering::Relaxed),
        find_missing_color_rt: ALIAS_FIND_MISSING_COLOR_RT.load(Ordering::Relaxed),
        find_incompatible_format: ALIAS_FIND_INCOMPATIBLE_FORMAT.load(Ordering::Relaxed),
        view_usage_refused: VIEW_USAGE_REFUSED.load(Ordering::Relaxed),
    }
}

fn note_alias_parted(va: u64, entry_desc: &ResourceDesc, want_desc: &ResourceDesc, reason: crate::vk::image::AliasIncompatibility) {
    use crate::vk::image::AliasIncompatibility;
    use std::sync::atomic::Ordering;
    let total = ALIAS_FIND_WOULD_REFUSE.fetch_add(1, Ordering::Relaxed) + 1;
    match reason {
        AliasIncompatibility::MissingStorageUsage => {
            ALIAS_FIND_MISSING_STORAGE.fetch_add(1, Ordering::Relaxed);
        }
        AliasIncompatibility::MissingColorAttachmentUsage => {
            ALIAS_FIND_MISSING_COLOR_RT.fetch_add(1, Ordering::Relaxed);
        }
        AliasIncompatibility::IncompatibleViewFormat { .. } => {
            ALIAS_FIND_INCOMPATIBLE_FORMAT.fetch_add(1, Ordering::Relaxed);
        }
    }
    let key = (
        entry_desc.dimension,
        entry_desc.format,
        entry_desc.flags,
        entry_desc.sample_count,
        want_desc.dimension,
        want_desc.format,
        want_desc.flags,
        want_desc.sample_count,
    );
    static SEEN: std::sync::LazyLock<Mutex<std::collections::HashSet<(u32, u32, u32, u32, u32, u32, u32, u32)>>> =
        std::sync::LazyLock::new(Mutex::default);
    let newly_seen = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.len() < 128 && seen.insert(key)
    };
    if newly_seen || total.is_power_of_two() {
        tracing::info!(
            va = format_args!("{va:#x}"),
            total,
            ?reason,
            entry = ?entry_desc,
            want = ?want_desc,
            "an alias of a texture's shape gets an image of its own: the texture's image cannot take its views"
        );
    }
}

fn disallowed_view_usage(resolved_view_usage: u32, image_effective_usage: u32) -> u32 {
    resolved_view_usage & !image_effective_usage
}

fn refuses_view_usage(resolved_view_usage: u32, image_effective_usage: u32, note: impl FnOnce(u64, u32)) -> bool {
    let missing = disallowed_view_usage(resolved_view_usage, image_effective_usage);
    if missing == 0 {
        return false;
    }
    note(VIEW_USAGE_REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1, missing);
    true
}

fn shape_text(d: &ResourceDesc) -> String {
    format!("dimension {} {}x{}x{} mips {} format {}", d.dimension, d.width, d.height, d.depth_or_array_size, d.mip_levels, d.format)
}

const PAGE: u64 = 64 << 10;

fn textures() -> &'static RwLock<Store> {
    TEXTURES.get_or_init(|| RwLock::new(Store::default()))
}

fn read_store() -> std::sync::RwLockReadGuard<'static, Store> {
    textures().read().unwrap_or_else(|e| e.into_inner())
}

fn write_store() -> std::sync::RwLockWriteGuard<'static, Store> {
    textures().write().unwrap_or_else(|e| e.into_inner())
}

fn visit_entries_chunked(step: usize, mut visit: impl FnMut(u64, &TrackedTexture)) {
    let mut cursor = None;
    loop {
        let next = {
            let store = read_store();
            store.visit_chunk(cursor, step, &mut visit)
        };
        match next {
            Some(va) => cursor = Some(va),
            None => break,
        }
    }
}

fn compute_size(desc: &ResourceDesc, layout: &Option<texture::Texture>) -> u64 {
    let base = if let Some(t) = layout {
        t.size.max(4096)
    } else {
        let (elem, block) = resource::element(desc.format).unwrap_or((4, 1));
        let w = desc.width.max(1).div_ceil(block);
        let h = u64::from(desc.height.max(1)).div_ceil(block);
        let d = u64::from(desc.depth_or_array_size.max(1));
        w.saturating_mul(h).saturating_mul(d).saturating_mul(elem).max(4096)
    };
    if resource::needs_host_footprint(desc, base)
        && let Some((vk_size, _)) = backend::get().and_then(|vk| vk.render_target_memory_requirements(desc))
    {
        return base.max(vk_size);
    }
    base
}

struct Packed4 {
    views: HashMap<ImageViewKey, View>,
    handle: NativeImageHandle,
    image: Arc<NativeImage>,
    scratch: Packed4Scratch,
}

struct Packed4Scratch(Option<crate::vk::context::VkBufferAlloc>);

impl Drop for Packed4Scratch {
    fn drop(&mut self) {
        if let (Some(alloc), Ok(ctx)) = (self.0.take(), crate::vk::VkContext::global()) {
            ctx.destroy_buffer_alloc(alloc);
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Packed4Target {
    pub proxy: NativeImageHandle,
    pub view: VkImageView,
    pub format: VkFormat,
    pub scratch: crate::d3d12x::backend::VkBuffer,
    pub scratch_va: u64,
    pub packed_at: u64,
    pub rgb9e5: bool,
}

pub(crate) const PACKED4_DXGI: u32 = 115;
const PACKED4_PROXY_DXGI: u32 = 28;
pub(crate) const RGB9E5_DXGI: u32 = 67;
const RGB9E5_PROXY_DXGI: u32 = 10;

fn packed4_desc(desc: &ResourceDesc) -> Option<ResourceDesc> {
    let plain = desc.sample_count <= 1 && desc.dimension != 4;
    (plain && desc.format == PACKED4_DXGI && desc.flags & 0x1 != 0).then_some(ResourceDesc {
        format: PACKED4_PROXY_DXGI,
        flags: 0x1,
        ..*desc
    })
}

fn packed4_layout(desc: &ResourceDesc) -> (u64, u64) {
    let layers = u64::from(desc.depth_or_array_size.max(1));
    let texels = (desc.width.max(1) * u64::from(desc.height.max(1)) * layers).next_multiple_of(2);
    let packed_at = (texels * 4).next_multiple_of(256);
    (packed_at, packed_at + texels * 2)
}

fn proxy_rt_desc(desc: &ResourceDesc, key_dxgi: u32, elem_bytes: u32) -> Option<(ResourceDesc, bool)> {
    if key_dxgi == RGB9E5_DXGI {
        let plain = desc.sample_count <= 1 && desc.dimension != 4 && elem_bytes == 4;
        return plain.then_some((
            ResourceDesc {
                format: RGB9E5_PROXY_DXGI,
                flags: 0x1,
                ..*desc
            },
            true,
        ));
    }
    packed4_desc(desc).map(|d| (d, false))
}

fn proxy_rt_layout(desc: &ResourceDesc, rgb9e5: bool) -> (u64, u64) {
    if rgb9e5 {
        let layers = u64::from(desc.depth_or_array_size.max(1));
        let texels = desc.width.max(1) * u64::from(desc.height.max(1)) * layers;
        let packed_at = (texels * 8).next_multiple_of(256);
        return (packed_at, packed_at + texels * 4);
    }
    packed4_layout(desc)
}

pub(crate) fn packed4_target(va: u64, image: VkImage, key: ImageViewKey) -> Option<Packed4Target> {
    let rgb9e5 = key.dxgi_format == RGB9E5_DXGI;
    let find = |store: &Store| {
        store.at.get(&va)?.iter().copied().find(|id| {
            store
                .entries
                .get(id)
                .is_some_and(|e| e.native.is_some_and(|n| n.image == image))
        })
    };
    let (desc, format, elem_bytes, linear) = {
        let store = read_store();
        let entry = store.entries.get(&find(&store)?)?;
        if let Some(p) = &entry.packed4
            && let Some(view) = p.views.get(&key)
        {
            let (packed_at, _) = proxy_rt_layout(&entry.desc, rgb9e5);
            let alloc = p.scratch.0.as_ref()?;
            return Some(Packed4Target {
                proxy: p.handle,
                view: view.0,
                format: view.1,
                scratch: alloc.buffer,
                scratch_va: alloc.device_address,
                packed_at,
                rgb9e5,
            });
        }
        let image = entry.vk_image.as_ref()?;
        (entry.desc, image.format_info.vk_format, image.format_info.element_bytes, image.linear)
    };
    let ctx = crate::vk::VkContext::global().ok()?;
    let check_fmt = if rgb9e5 { crate::vk::ffi::VK_FORMAT_E5B9G9R9_UFLOAT_PACK32 } else { format };
    if crate::vk::image::blends_into(ctx, check_fmt, linear) {
        return None;
    }
    let Some((proxy_desc, rgb9e5)) = proxy_rt_desc(&desc, key.dxgi_format, elem_bytes) else {
        if rgb9e5 {
            tracing::warn!(
                va = format!("{va:#x}"),
                dim = desc.dimension,
                w = desc.width,
                h = desc.height,
                d = desc.depth_or_array_size,
                samples = desc.sample_count,
                src_fmt = desc.format,
                elem_bytes,
                "RGB9E5 render target could not use RGBA16F stand-in"
            );
        }
        return None;
    };
    let made = {
        let store = read_store();
        store.entries.get(&find(&store)?)?.packed4.is_none()
    };
    let fresh = if made {
        use super::kernels::{self, Kernel};
        let pair = if rgb9e5 {
            [Kernel::PackRgb9e5, Kernel::UnpackRgb9e5]
        } else {
            [Kernel::Pack4, Kernel::Unpack4]
        };
        if pair.into_iter().any(|kernel| kernels::bound(kernel).is_none()) {
            return None;
        }
        let (_, bytes) = proxy_rt_layout(&desc, rgb9e5);
        let usage = crate::vk::ffi::VK_BUFFER_USAGE_TRANSFER_SRC_BIT
            | crate::vk::ffi::VK_BUFFER_USAGE_TRANSFER_DST_BIT
            | crate::vk::ffi::VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
        let scratch = match ctx.create_buffer(
            bytes,
            usage,
            crate::vk::ffi::VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
            true,
        ) {
            Ok(alloc) => alloc,
            Err(why) => {
                tracing::warn!(%why, bytes, "the scratch of a 4-bit target's stand-in could not be made (#573)");
                return None;
            }
        };
        let scratch = Packed4Scratch(Some(scratch));
        let (handle, image, init) = allocate_native_image(&proxy_desc, None, false, false)?;
        Some((
            Packed4 {
                views: HashMap::new(),
                handle,
                image,
                scratch,
            },
            init,
            bytes,
        ))
    } else {
        None
    };
    let mut store = write_store();
    let Some(entry) = find(&store).and_then(|id| store.entries.get_mut(&id)) else {
        return None;
    };
    if let Some((packed4, init, bytes)) = fresh {
        if entry.packed4.is_none() {
            sync::init_image(init);
            entry.packed4 = Some(packed4);
            static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let count = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if rgb9e5 && count <= 24 {
                tracing::info!(
                    va = format!("{va:#x}"),
                    count,
                    width = desc.width,
                    height = desc.height,
                    layers = desc.depth_or_array_size,
                    mips = desc.mip_levels,
                    src_fmt = desc.format,
                    flags = format!("{:#x}", desc.flags),
                    scratch_bytes = bytes,
                    "RGB9E5 render target uses RGBA16F stand-in"
                );
            } else if count == 1 {
                tracing::info!(
                    va = format!("{va:#x}"),
                    width = desc.width,
                    height = desc.height,
                    layers = desc.depth_or_array_size,
                    mips = desc.mip_levels,
                    scratch_bytes = bytes,
                    "a 4-bit render target is drawn through an 8-bit stand-in (#573); later ones are counted at debug level"
                );
            } else {
                tracing::debug!(va = format!("{va:#x}"), count, rgb9e5, "another packed render target gets a stand-in");
            }
        }
    }
    let dimension = entry.desc.dimension;
    let (packed_at, _) = proxy_rt_layout(&entry.desc, rgb9e5);
    let p = entry.packed4.as_mut()?;
    if !p.views.contains_key(&key) {
        let proxy_key = ImageViewKey {
            dxgi_format: if rgb9e5 { RGB9E5_PROXY_DXGI } else { PACKED4_PROXY_DXGI },
            ..key
        };
        let (view, format) = make_view(p.handle, &p.image, dimension, proxy_key, true, false)?;
        p.views.insert(key, View(view, format));
    }
    let view = p.views.get(&key)?;
    let alloc = p.scratch.0.as_ref()?;
    Some(Packed4Target {
        proxy: p.handle,
        view: view.0,
        format: view.1,
        scratch: alloc.buffer,
        scratch_va: alloc.device_address,
        packed_at,
        rgb9e5,
    })
}

fn twin_desc(desc: &ResourceDesc) -> Option<ResourceDesc> {
    twin_desc_for(desc, crate::vk::image::format_support())
}

fn twin_desc_for(desc: &ResourceDesc, support: crate::vk::image::FormatSupport) -> Option<ResourceDesc> {
    if desc.flags & 0x6 != 0x6 {
        return None;
    }
    let format = match crate::vk::image::depth_family(desc.format)? {
        118 if !support.d16_unorm_s8_uint => 41,
        55 | 118 => 56,
        _ => 41,
    };
    Some(ResourceDesc { format, flags: 0x4, ..*desc })
}

fn stencil_twin_desc(desc: &ResourceDesc) -> Option<ResourceDesc> {
    if desc.flags & 0x6 != 0x6 {
        return None;
    }
    match crate::vk::image::depth_family(desc.format)? {
        20 | 45 | 118 => Some(ResourceDesc { format: 62, flags: 0x4, ..*desc }),
        _ => None,
    }
}

fn finish_native_image(
    desc: &ResourceDesc,
    mut img: Arc<NativeImage>,
    twin: bool,
) -> (NativeImageHandle, Arc<NativeImage>, sync::ImageInit) {
    if twin && !img.is_shared_alias() {
        match Arc::get_mut(&mut img) {
            Some(image) => image.mark_twin(),
            None => {
                tracing::warn!("a twin image was shared before it could be marked; its memory is not in the twin total");
                debug_assert!(false, "a twin image was shared before it could be marked");
            }
        }
    }
    let handle = NativeImageHandle {
        image: img.image,
        format: img.format_info.vk_format as u32,
        width: img.desc.width,
        height: img.desc.height,
        depth: img.desc.depth,
        mip_levels: img.desc.mip_levels,
        array_layers: img.desc.array_layers,
        samples: img.desc.samples,
        dimension: desc.dimension,
    };
    let init = sync::ImageInit {
        image: img.clone(),
        aspect: img.format_info.aspect_mask(),
        mips: handle.mip_levels,
        layers: if desc.dimension == 4 { 1 } else { handle.array_layers },
    };
    (handle, img, init)
}

fn allocate_native_image_with_reason(
    desc: &ResourceDesc,
    place: Option<(u64, u64)>,
    by_level: bool,
    twin: bool,
) -> Option<(NativeImageHandle, Arc<NativeImage>, sync::ImageInit, &'static str)> {
    let vk = backend::get()?;
    let (img, reason) = vk.create_native_image_with_reason(desc, place, by_level)?;
    let (handle, img, init) = finish_native_image(desc, img, twin);
    Some((handle, img, init, reason))
}

fn consider_alias_candidate(
    current: &mut Option<Arc<crate::vk::memory::Allocation>>,
    candidate: Option<Arc<crate::vk::memory::Allocation>>,
) {
    if let Some(alloc) = candidate
        && alloc.is_aliasable()
        && current.as_ref().is_none_or(|cur| alloc.size > cur.size)
    {
        *current = Some(alloc);
    }
}

fn allocate_native_image_aliased_from(
    desc: &ResourceDesc,
    allocation: Arc<crate::vk::memory::Allocation>,
    twin: bool,
) -> Option<(NativeImageHandle, Arc<NativeImage>, sync::ImageInit)> {
    let vk = backend::get()?;
    let img = vk.create_native_image_aliased_from(desc, allocation)?;
    backend::note_target_place(desc, &img, "aliased");
    Some(finish_native_image(desc, img, twin))
}

fn allocate_native_image_aliased_min(
    desc: &ResourceDesc,
    place: Option<(u64, u64)>,
    sibling_descs: &[ResourceDesc],
    twin: bool,
) -> Option<(NativeImageHandle, Arc<NativeImage>, sync::ImageInit, &'static str)> {
    let vk = backend::get()?;
    let (img, reason) = vk.create_native_image_aliased_min(desc, place, sibling_descs)?;
    backend::note_target_place(desc, &img, if reason == "bound" { reason } else { "aliased" });
    let (handle, img, init) = finish_native_image(desc, img, twin);
    Some((handle, img, init, reason))
}

fn allocate_native_image(
    desc: &ResourceDesc,
    place: Option<(u64, u64)>,
    by_level: bool,
    twin: bool,
) -> Option<(NativeImageHandle, Arc<NativeImage>, sync::ImageInit)> {
    let (handle, img, init, _) = allocate_native_image_with_reason(desc, place, by_level, twin)?;
    Some((handle, img, init))
}

#[cfg(test)]
pub(crate) fn created(va: u64, desc: &ResourceDesc) {
    created_with_size(va, desc, None);
}

pub(crate) fn created_with_size(va: u64, desc: &ResourceDesc, allocated_size: Option<u64>) {
    if va == 0 || desc.dimension < 2 {
        return;
    }
    if desc.format == RGB9E5_DXGI {
        static CREATED67: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if CREATED67.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 40 {
            tracing::info!(
                va = format!("{va:#x}"),
                flags = format!("{:#x}", desc.flags),
                dim = desc.dimension,
                w = desc.width,
                h = desc.height,
                d = desc.depth_or_array_size,
                mips = desc.mip_levels,
                "dxgi67 texture created"
            );
        }
    }
    let mut store = write_store();
    let (id, queue) = store.get_or_insert(va, desc, 0, Claim { call: "the creation of its resource", mip: 0 });
    if let Some(e) = store.entries.get_mut(&id) {
        e.named_from(0);
        e.owners += 1;
        if let Some(room) = allocated_size
            && e.native.is_none()
            && room < e.size
        {
            e.size = room;
            spans::set(id, va, Some(room));
            e.reach = e.reach.min(room);
        }
        if std::mem::take(&mut e.released) {
            spans::set(id, e.va, Some(e.size));
            RELEASED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            crate::d3d12x::slot_map::res_pass(|r| r.adopted += 1);
        }
        if e.native.is_none() && wants_depth(desc) && !e.depth {
            e.depth = true;
            e.desc.flags |= 0x2;
        }
    }
    drop(store);
    if queue {
        enqueue(id);
    }
}

fn images_of(
    image: &Option<Arc<NativeImage>>,
    twin: &Option<(NativeImageHandle, Arc<NativeImage>)>,
    stencil_twin: &Option<(NativeImageHandle, Arc<NativeImage>)>,
) -> Vec<u64> {
    image
        .iter()
        .map(|i| i.image)
        .chain(twin.iter().chain(stencil_twin).map(|(n, _)| n.image))
        .collect()
}

pub(crate) fn texture_in(at: u64, len: u64) -> bool {
    if len == 0 {
        return false;
    }
    let spans = spans::SPANS.read().unwrap_or_else(|e| e.into_inner());
    let covers = spans.range(..=at).rev().take(64).flat_map(|(_, ends)| ends.iter()).any(|&(_, end)| end > at);
    covers || spans.range(at + 1..at.saturating_add(len)).next().is_some()
}

mod spans {
    use std::collections::BTreeMap;
    use std::sync::RwLock;

    pub(super) static SPANS: RwLock<BTreeMap<u64, Vec<(u64, u64)>>> = RwLock::new(BTreeMap::new());

    pub(super) fn set(id: u64, va: u64, size: Option<u64>) {
        let mut spans = SPANS.write().unwrap_or_else(|e| e.into_inner());
        let ends = spans.entry(va).or_default();
        ends.retain(|&(k, _)| k != id);
        if let Some(size) = size {
            ends.push((id, va.saturating_add(size)));
        }
        if ends.is_empty() {
            spans.remove(&va);
        }
        drop(spans);
        if let Some(size) = size {
            crate::um::hide_card_kept(va as usize, size as usize);
        }
    }
}

fn claim_entry(e: &TrackedTexture, since: u64) -> super::slot_map::Verdict {
    let handles = images_of(&e.vk_image, &e.twin, &e.stencil_twin);
    super::slot_map::claim_all(
        &handles,
        since,
        e.seq.load(std::sync::atomic::Ordering::Relaxed),
    )
}

pub(crate) fn destroyed(va: u64, desc: &ResourceDesc) {
    if va == 0 || desc.dimension < 2 {
        return;
    }
    let mut store = write_store();
    let Some(id) = store.find(va, desc) else {
        return;
    };
    let gone = store.entries.get_mut(&id).is_some_and(|e| {
        e.owners = e.owners.saturating_sub(1);
        e.owners == 0
    });
    if gone {
        let e = &store.entries[&id];
        let seen = super::slot_map::sources_seen();
        let held = seen
            && e.native.is_some()
            && claim_entry(e, e.seq.load(std::sync::atomic::Ordering::Relaxed))
                != super::slot_map::Verdict::Go;
        if held {
            if e.vk_image.as_ref().is_some_and(|i| !i.owns_memory()) {
                let n =
                    super::slot_map::counts_of(&images_of(&e.vk_image, &e.twin, &e.stencil_twin))
                        .into_iter()
                        .max()
                        .unwrap_or(0);
                super::slot_map::res_pass(|r| {
                    r.released_borrowed_kept += 1;
                    r.borrowed_named_max = r.borrowed_named_max.max(n);
                });
            }
            if !title_mapped(e) {
                super::slot_map::res_pass(|r| r.released_unmapped_at_release += 1);
            }
            let e = store.entries.get_mut(&id).unwrap();
            e.released = true;
            spans::set(id, e.va, None);
            RELEASED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id);
            super::slot_map::res_pass(|r| r.released_kept += 1);
            return;
        }
        store.retire(id, &|| "its last resource was released".into());
    }
}

pub(crate) fn owners_of(at: u64, len: u64) -> Option<Vec<String>> {
    let end = at.saturating_add(len.max(1));
    let store = match textures().try_read() {
        Ok(store) => store,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    let mut out = Vec::new();
    for e in store.entries.values() {
        let images = [
            ("image", e.vk_image.as_ref()),
            ("depth twin", e.twin.as_ref().map(|(_, i)| i)),
            ("stencil twin", e.stencil_twin.as_ref().map(|(_, i)| i)),
        ];
        for (which, image) in images {
            let Some(image) = image else { continue };
            let Some((from, size)) = image.span() else { continue };
            if from >= end || from.saturating_add(size) <= at {
                continue;
            }
            let offset = at.saturating_sub(from);
            let held = match image.try_held() {
                Some(held) => format!(
                    "it holds {held:#x} bytes{}",
                    if image.paged() && offset >= held { ", so that part is not held now (let go)" } else { "" }
                ),
                None => "the bytes it holds are unavailable (another thread holds its pages' lock, not waited for)".to_owned(),
            };
            out.push(format!(
                "the {which} of the texture at {:#x}, {}, spans {from:#x}+{size:#x}: the overlap begins at offset {offset:#x}, {held}; {} owners, retiled {} times",
                e.va,
                shape_text(&e.desc),
                e.owners,
                e.retiles
            ));
            if out.len() >= 4 {
                return Some(out);
            }
        }
    }
    Some(out)
}

fn retire_released(frame: u64) {
    use super::slot_map;
    let ids: Vec<_> = RELEASED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .copied()
        .collect();
    for chunk in ids.chunks(256) {
        let entries: Vec<_> = {
            let store = read_store();
            chunk
                .iter()
                .filter_map(|&id| {
                    let e = store.entries.get(&id).filter(|e| e.released)?;
                    Some((id, e.native?.image))
                })
                .collect()
        };
        let counts =
            slot_map::counts_of(&entries.iter().map(|&(_, image)| image).collect::<Vec<_>>());
        for ((id, _), count) in entries.into_iter().zip(counts) {
            if count != 0 {
                continue;
            }
            let mut store = write_store();
            let Some(e) = store.entries.get(&id).filter(|e| e.released) else {
                continue;
            };
            let seq = e.seq.load(std::sync::atomic::Ordering::Relaxed);
            if claim_entry(e, seq) == slot_map::Verdict::Go {
                store.retire_dead(
                    id,
                    frame,
                    "the title released the resource and its last descriptor is gone",
                );
                slot_map::res_pass(|r| r.retired_on_last_slot += 1);
            }
        }
    }
}

static RELEASED: Mutex<std::collections::BTreeSet<u64>> =
    Mutex::new(std::collections::BTreeSet::new());

fn title_mapped(e: &TrackedTexture) -> bool {
    crate::um::shown_page_counts(e.va as usize, e.live_reach().max(1) as usize).0 > 0
}

pub(crate) fn whose(va: u64, desc: &ResourceDesc) -> String {
    if desc.dimension < 2 {
        return "a buffer".into();
    }
    let store = read_store();
    let Some(e) = store.find(va, desc).and_then(|id| store.entries.get(&id)) else {
        return "NO TEXTURE OF THIS SHAPE IS TRACKED THERE NOW".into();
    };
    let image = match e.vk_image.as_ref().map(|i| i.address()) {
        Some(Some((at, len))) => format!("its image owns {at:#x}+{len:#x}"),
        Some(None) => "its image is bound at the title's address".into(),
        None => "it has no image".into(),
    };
    let retiled = match (e.retiles, e.from_memory()) {
        (_, false) => "never retiled: the card writes it".to_owned(),
        (0, true) => format!("made in frame {}, never retiled from title memory", e.made_in),
        (n, true) => format!("made in frame {}, retiled from title memory {n} times, the last in frame {}", e.made_in, e.retiled_in),
    };
    format!("tracked now with {} owners, born at clock {}, first mip {}, {image}, {retiled}", e.owners, e.born, e.first)
}

fn enqueue(id: u64) {
    push_dirty_one(id);
}

pub(crate) fn ensure_registered(va: u64, desc: &ResourceDesc, claim: Claim) -> Option<NativeImageHandle> {
    ensure_reaching(va, desc, 0, claim, true)
}

pub(crate) fn whole(va: u64, desc: &ResourceDesc) -> bool {
    let (image, already) = {
        let store = read_store();
        let Some(e) = store.find(va, desc).and_then(|id| store.entries.get(&id)) else {
            return true;
        };
        match e.vk_image.as_ref().filter(|i| i.paged()) {
            Some(image) => (image.clone(), e.whole),
            None => return true,
        }
    };
    if !already {
        let mut store = write_store();
        if let Some(e) = store
            .find(va, desc)
            .and_then(|id| store.entries.get_mut(&id))
        {
            e.whole = true;
        }
        drop(store);
        WHOLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if image.reach(0) {
        return true;
    }
    static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let times = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::warn!(
            va = format_args!("{va:#x}"),
            times,
            "no memory for every level of an image the card writes: the copy or resolve into it is not recorded, or its storage view not made, and the image is asked for again at the next"
        );
    }
    false
}

static WHOLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn made_whole() -> u64 {
    WHOLE.load(std::sync::atomic::Ordering::Relaxed)
}

fn ensure_reaching(va: u64, desc: &ResourceDesc, first: u32, claim: Claim, direct: bool) -> Option<NativeImageHandle> {
    ensure_reaching_urgent(va, desc, first, claim, false, direct).map(|(native, _)| native)
}

pub(crate) type UrgentRetile = (sync::ImageInit, RetileJob);

fn ensure_reaching_urgent(
    va: u64,
    desc: &ResourceDesc,
    first: u32,
    claim: Claim,
    want_urgent: bool,
    direct: bool,
) -> Option<(NativeImageHandle, Option<UrgentRetile>)> {
    if va == 0 || desc.dimension < 2 {
        return None;
    }
    {
        let store = read_store();
        if let Some(id) = store.find(va, desc)
            && let Some(e) = store.entries.get(&id)
            && let Some(native) = e.native
            && e.first <= first
        {
            e.named_from(first);
            let wait = e.named_for_use(first, direct);
            let queue = wait && e.try_queue();
            e.name(id);
            drop(store);
            if wait {
                promoted(id);
            }
            if queue {
                enqueue(id);
            }
            return Some((native, None));
        }
    }
    let (id, image_desc, place, by_level, alias_primary, alias_twin, sib_descs, sib_twin_descs) = {
        let mut store = write_store();
        let (id, queue) = store.get_or_insert(va, desc, first, claim);
        let e = store.entries.get(&id)?;
        e.named_from(first);
        let wait = e.named_for_use(first, direct) && e.native.is_some();
        if wait {
            promoted(id);
        }
        let queue = (wait && e.try_queue()) || queue;
        e.name(id);
        if let Some(native) = e.native {
            drop(store);
            if queue {
                enqueue(id);
            }
            return Some((native, None));
        }
        let image_desc = e.desc;
        let place = e.place_target();
        let by_level = e.by_level();
        let is_owned_dsv = e.owners != 0 && (e.depth || e.desc.flags & 0x2 != 0);
        let mut alias_primary: Option<Arc<crate::vk::memory::Allocation>> = None;
        let mut alias_twin: Option<Arc<crate::vk::memory::Allocation>> = None;
        let mut sib_descs = Vec::new();
        let mut sib_twin_descs = Vec::new();
        if is_owned_dsv
            && let Some(ids) = store.at.get(&va)
            && ids.len() > 1
        {
            for &sib_id in ids {
                if sib_id == id {
                    continue;
                }
                let Some(sib) = store.entries.get(&sib_id) else {
                    continue;
                };
                if sib.owners == 0 || !(sib.depth || sib.desc.flags & 0x2 != 0) {
                    continue;
                }
                sib_descs.push(sib.desc);
                if let Some(td) = twin_desc(&sib.desc) {
                    sib_twin_descs.push(td);
                }
                consider_alias_candidate(
                    &mut alias_primary,
                    sib.vk_image.as_ref().and_then(|i| i.shared_allocation()),
                );
                consider_alias_candidate(
                    &mut alias_twin,
                    sib.twin.as_ref().and_then(|(_, i)| i.shared_allocation()),
                );
            }
        }
        (id, image_desc, place, by_level, alias_primary, alias_twin, sib_descs, sib_twin_descs)
    };
    let made_with_reason = if let Some(alloc) = alias_primary
        && let Some((h, i, init)) = allocate_native_image_aliased_from(&image_desc, alloc, false)
    {
        Some((h, i, init, "aliased_dsv"))
    } else if !sib_descs.is_empty() {
        allocate_native_image_aliased_min(&image_desc, place, &sib_descs, false)
    } else {
        allocate_native_image_with_reason(&image_desc, place, by_level, false)
    };
    let bound_reason = made_with_reason.as_ref().map_or("", |(_, _, _, r)| *r);
    let made = made_with_reason.map(|(h, i, init, _)| (h, i, init));
    let twin = made.as_ref().and_then(|_| twin_desc(&image_desc)).and_then(|d| {
        if let Some(alloc) = alias_twin
            && let Some(aliased) = allocate_native_image_aliased_from(&d, alloc, true)
        {
            return Some(aliased);
        }
        if !sib_twin_descs.is_empty() {
            allocate_native_image_aliased_min(&d, None, &sib_twin_descs, true).map(|(h, i, init, _)| (h, i, init))
        } else {
            allocate_native_image(&d, None, false, true)
        }
    });
    let stencil_twin =
        made.as_ref().and_then(|_| stencil_twin_desc(&image_desc)).and_then(|d| allocate_native_image(&d, None, false, true));
    let mut store = write_store();
    if !store.entries.contains_key(&id) {
        sync::retire_unrecorded((
            made.map(|(h, i, _)| (h, i)),
            twin.map(|(h, i, _)| (h, i)),
            stencil_twin.map(|(h, i, _)| (h, i)),
        ));
        return None;
    }
    if let Some(native) = store.entries[&id].native {
        sync::retire_unrecorded((
            made.map(|(h, i, _)| (h, i)),
            twin.map(|(h, i, _)| (h, i)),
            stencil_twin.map(|(h, i, _)| (h, i)),
        ));
        return Some((native, None));
    }
    let (native, image, primary_init) = made?;
    let (twin, twin_init) = match twin {
        Some((h, i, init)) => (Some((h, i)), Some(init)),
        None => (None, None),
    };
    let (stencil_twin, stencil_init) = match stencil_twin {
        Some((h, i, init)) => (Some((h, i)), Some(init)),
        None => (None, None),
    };
    if store.un_husk(id) {
        crate::d3d12x::slot_map::res_pass(|r| r.husks_remade += 1);
    }
    let e = store.entries.get_mut(&id)?;
    e.born = sync::now();
    e.made_in = crate::frame::current();
    e.touched_frame.store(e.made_in, std::sync::atomic::Ordering::Relaxed);
    e.bound_reason = bound_reason;
    e.native = Some(native);
    e.defer_floor.store(0, std::sync::atomic::Ordering::Release);
    for h in std::iter::once(native.image)
        .chain(twin.iter().chain(stencil_twin.iter()).map(|(h, _)| h.image))
    {
        crate::d3d12x::slot_map::image_born(h);
    }
    e.vk_image = Some(image);
    e.mark_unsynced();
    e.twin = twin;
    e.stencil_twin = stencil_twin;
    e.residency = crate::um::keep(e.va as usize, e.reach as usize, e.keep());
    if e.written_by_gpu() || e.desc.flags & 0x4 != 0 {
        let mirrors = e
            .vk_image
            .iter()
            .chain(e.twin.iter().map(|(_, t)| t))
            .chain(e.stencil_twin.iter().map(|(_, t)| t))
            .filter_map(|i| i.address());
        e.pinned = mirrors.map(|(at, len)| crate::um::keep(at as usize, len as usize, crate::um::Keep::Card)).collect();
    }
    if let Some(init) = twin_init {
        sync::init_image(init);
    }
    if let Some(init) = stencil_init {
        sync::init_image(init);
    }
    let urgent = if want_urgent {
        match take_urgent(id, e, || Some(primary_init)) {
            Some(urgent) => Some(urgent),
            None => None,
        }
    } else {
        sync::init_image(primary_init);
        None
    };
    let queue = urgent.is_none() && e.from_memory() && e.reachable_dirty() && e.try_queue();
    drop(store);
    if queue {
        enqueue(id);
    }
    Some((native, urgent))
}

fn take_urgent(
    id: u64,
    e: &mut TrackedTexture,
    take_init: impl FnOnce() -> Option<sync::ImageInit>,
) -> Option<UrgentRetile> {
    if notices_held_now()
        || !e.from_memory()
        || e.queued()
        || e.twin.is_some()
        || e.stencil_twin.is_some()
        || e.evicted.load(std::sync::atomic::Ordering::Relaxed)
        || e.dormant.load(std::sync::atomic::Ordering::Acquire)
        || !e.reachable_dirty()
    {
        if let Some(init) = take_init() {
            sync::init_image(init);
        }
        return None;
    }
    let (Some(image), Some(layout)) = (e.vk_image.clone(), e.console_layout.clone()) else {
        if let Some(init) = take_init() {
            sync::init_image(init);
        }
        return None;
    };
    let init = take_init()?;
    let runs = e.take_dirty(id, image.paged());
    if runs.is_empty() {
        sync::init_image(init);
        return None;
    }
    image.set_urgent_init_pending(true);
    e.retiles += 1;
    e.retiled_in = crate::frame::current();
    Some((init, RetileJob { va: e.va, desc: e.desc, image, layout, runs, gpu_write: None }))
}

pub(crate) struct Tracked {
    pub va: u64,
    pub desc: ResourceDesc,
    pub size: u64,
    pub image: Option<(u64, u64)>,
    pub has_image: bool,
    pub owns: bool,
    pub twin: Option<(u64, u64)>,
    pub twin_owns: bool,
    pub gpu_written: bool,
    pub owners: u32,
    pub first: u32,
    pub queued: bool,
    pub dirty: Vec<u64>,
}

pub(crate) fn tracked() -> Vec<Tracked> {
    let store = read_store();
    store
        .entries
        .values()
        .map(|e| Tracked {
            va: e.va,
            desc: e.desc,
            size: e.size,
            image: e.vk_image.as_ref().and_then(|i| i.address()),
            has_image: e.vk_image.is_some(),
            owns: e.vk_image.as_ref().is_some_and(|i| i.owns_memory()),
            twin: e.twin.as_ref().and_then(|(_, t)| t.address()),
            twin_owns: e.twin.as_ref().is_some_and(|(_, t)| t.owns_memory()),
            gpu_written: !e.from_memory(),
            owners: e.owners,
            first: e.first,
            queued: e.queued(),
            dirty: e.dirty_words(),
        })
        .collect()
}

pub(crate) fn image_memory() -> Vec<(u64, u64)> {
    let store = read_store();
    let mut out = Vec::new();
    for e in store.entries.values() {
        if let Some(image) = &e.vk_image {
            match (image.address(), image.owns_memory()) {
                (Some(own), _) => out.push(own),
                (None, false) => out.push((e.va, image.memory_size)),
                (None, true) => {}
            }
        }
        if let Some(own) = e.twin.as_ref().and_then(|(_, twin)| twin.address()) {
            out.push(own);
        }
        if let Some(own) = e.stencil_twin.as_ref().and_then(|(_, twin)| twin.address()) {
            out.push(own);
        }
    }
    drop(store);
    out.sort_unstable();
    out.dedup();
    out
}

pub(crate) fn source_memory() -> Vec<(u64, u64)> {
    read_store()
        .entries
        .values()
        .filter(|e| e.from_memory())
        .map(|e| (e.va, e.va.saturating_add(e.size)))
        .collect()
}

pub(crate) fn target_memory(va: u64, image: VkImage) -> Option<(u64, u64)> {
    let (native, _) = native_at(va, image)?;
    match (native.address(), native.owns_memory()) {
        (Some(own), _) => Some(own),
        (None, false) => Some((va, native.memory_size)),
        (None, true) => None,
    }
}

pub(crate) struct OwnImage {
    pub start: u64,
    pub bytes: u64,
    pub held: u64,
    pub id: u64,
    pub owned: bool,
    pub shown: (usize, usize),
}

pub(crate) fn own_images() -> Vec<OwnImage> {
    let store = read_store();
    let mut out = Vec::new();
    for (&id, e) in &store.entries {
        let shown = crate::um::shown_page_counts(e.va as usize, e.reach.max(1) as usize);
        let images = e
            .vk_image
            .iter()
            .chain(e.twin.iter().map(|(_, t)| t))
            .chain(e.stencil_twin.iter().map(|(_, t)| t));
        for image in images.filter(|i| i.owns_memory()) {
            if let Some((start, bytes)) = image.address() {
                out.push(OwnImage { start, bytes, held: image.held(), id, owned: e.owners != 0, shown });
            }
        }
    }
    drop(store);
    out.sort_unstable_by_key(|i| i.start);
    out
}

static NAMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn named_now() -> u64 {
    NAMED.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}

pub(crate) fn sweep_unmapped(budget: usize, idle_frames: u64) -> usize {
    use std::sync::atomic::AtomicUsize;
    static CURSOR: AtomicUsize = AtomicUsize::new(0);

    if budget == 0 {
        return 0;
    }
    let now = crate::frame::current();
    let has_shown = |va: u64, len: u64| {
        crate::um::shown_page_counts(va as usize, len as usize).0 != 0
    };
    let candidates = {
        let store = read_store();
        store.collect_unmapped_sweep_candidates(&CURSOR, budget, now, idle_frames, has_shown)
    };
    if candidates.is_empty() {
        return 0;
    }
    let mut store = write_store();
    store.retire_unmapped_sweep_candidates(&candidates, now, idle_frames, has_shown)
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Unowned {
    pub images: u64,
    pub bytes: u64,
    pub unmapped: u64,
    pub unmapped_bytes: u64,
}

pub(crate) fn unowned() -> Unowned {
    let store = read_store();
    let mut u = Unowned::default();
    for e in store.entries.values().filter(|e| e.owners == 0) {
        let Some(image) = e.vk_image.as_ref().filter(|i| i.owns_memory()) else {
            continue;
        };
        u.images += 1;
        u.bytes += image.held();
        if !crate::um::holds(e.va as usize, e.reach.max(1) as usize) {
            u.unmapped += 1;
            u.unmapped_bytes += image.held();
        }
    }
    u
}

pub(crate) fn ensure_view(
    va: u64,
    desc: &ResourceDesc,
    key: ImageViewKey,
) -> Option<(NativeImageHandle, VkImageView, VkFormat)> {
    ensure_reaching(va, desc, key.first_read(), view_claim(key), true)?;
    view_of(va, desc, key, None, |native, view, format, _| (native, view, format))
}

pub(crate) fn with_view<R>(
    va: u64,
    desc: &ResourceDesc,
    key: ImageViewKey,
    use_view: impl FnOnce(NativeImageHandle, VkImageView, VkFormat) -> R,
) -> Option<R> {
    ensure_reaching(va, desc, key.first_read(), view_claim(key), false)?;
    view_of(va, desc, key, None, |native, view, format, _| use_view(native, view, format))
}

pub(crate) fn with_view_and_alias<R>(
    va: u64,
    desc: &ResourceDesc,
    key: ImageViewKey,
    alias: ImageViewKey,
    use_view: impl FnOnce(NativeImageHandle, VkImageView, VkFormat, Option<VkImageView>) -> R,
) -> Option<R> {
    ensure_reaching(va, desc, key.first_read(), view_claim(key), false)?;
    view_of(va, desc, key, Some(alias), use_view)
}

pub(crate) fn with_view_urgent<R>(
    va: u64,
    desc: &ResourceDesc,
    key: ImageViewKey,
    use_view: impl FnOnce(NativeImageHandle, VkImageView, VkFormat, Option<UrgentRetile>) -> R,
) -> Option<R> {
    let (_, mut urgent) = ensure_reaching_urgent(va, desc, key.first_read(), view_claim(key), true, false)?;
    let out = view_of(va, desc, key, None, |native, view, format, _| use_view(native, view, format, urgent.take()));
    if let Some(urgent) = urgent {
        give_back_urgent(urgent);
    }
    out
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn has_native(va: u64, desc: &ResourceDesc) -> bool {
    let store = read_store();
    store.find(va, desc).and_then(|id| store.entries.get(&id)).is_some_and(|e| e.native.is_some())
}

pub(crate) fn give_back_urgent((init, job): UrgentRetile) {
    sync::init_image(init);
    job.image.set_urgent_init_pending(false);
    requeue_runs(job.va, &job.image, &job.runs);
}

fn view_claim(key: ImageViewKey) -> Claim {
    let call = if key.usage & crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT != 0 {
        "an unordered-access view"
    } else if key.usage & crate::vk::ffi::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT != 0 {
        "a render target bound"
    } else if key.usage & crate::vk::ffi::VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT != 0 {
        "a depth target bound"
    } else {
        "a shader resource view"
    };
    Claim { call, mip: key.first_read() }
}

fn view_of<R>(
    va: u64,
    desc: &ResourceDesc,
    key: ImageViewKey,
    alias: Option<ImageViewKey>,
    use_view: impl FnOnce(NativeImageHandle, VkImageView, VkFormat, Option<VkImageView>) -> R,
) -> Option<R> {
    {
        let store = read_store();
        let entry = store.entries.get(&store.find(va, desc)?)?;
        if key.usage & crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT != 0 {
            entry.storage_view_asked();
        }
        let alias_view = match alias {
            Some(alias) => entry.alias_held(alias),
            None => Some(None),
        };
        if let Some(view) = entry.views.get(&key)
            && let Some(alias_view) = alias_view
        {
            let (owner, image, attachment, stencil) = entry.view_owner(key)?;
            if !attachment && key.usage & crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT != 0 {
                entry.twin_uav_mask.fetch_or(1u8 << u8::from(stencil), std::sync::atomic::Ordering::Release);
            }
            if super::slot_map::rules() {
                image.keep_levels(key.base_mip);
            }
            return Some(use_view(owner, view.0, view.1, alias_view));
        }
    }
    if key.usage & crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT != 0 && !whole(va, desc) {
        return None;
    }
    let mut store = write_store();
    let id = store.find(va, desc)?;
    let entry = store.entries.get_mut(&id)?;
    let (native, image, attachment, stencil) = entry.view_owner(key)?;
    if !attachment && key.usage & crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT != 0 {
        entry.twin_uav_mask.fetch_or(1u8 << u8::from(stencil), std::sync::atomic::Ordering::Release);
    }
    if super::slot_map::rules() {
        image.keep_levels(key.base_mip);
    }
    let (view, format) = entry.view(desc, native, &image, key, attachment, stencil)?;
    let alias = alias.and_then(|alias| {
        entry.alias(alias, |entry| {
            entry.view(desc, native, &image, alias, attachment, stencil)
        })
    });
    Some(use_view(native, view, format, alias))
}

impl TrackedTexture {
    fn alias_held(&self, key: ImageViewKey) -> Option<Option<VkImageView>> {
        if let Some(view) = self.views.get(&key) {
            return Some(Some(view.0));
        }
        self.unmade_aliases.contains(&key).then_some(None)
    }

    fn alias(
        &mut self,
        key: ImageViewKey,
        make: impl FnOnce(&mut Self) -> Option<(VkImageView, VkFormat)>,
    ) -> Option<VkImageView> {
        if let Some(view) = self.views.get(&key) {
            return Some(view.0);
        }
        if self.unmade_aliases.contains(&key) {
            return None;
        }
        let made = make(self).map(|(view, _)| view);
        if made.is_none() {
            self.unmade_aliases.insert(key);
        }
        made
    }

    fn view(
        &mut self,
        desc: &ResourceDesc,
        native: NativeImageHandle,
        image: &NativeImage,
        key: ImageViewKey,
        attachment: bool,
        stencil: bool,
    ) -> Option<(VkImageView, VkFormat)> {
        if let Some(view) = self.views.get(&key) {
            return Some((view.0, view.1));
        }
        if !attachment && !stencil && self.twin.is_some() {
            twin_view_resized(desc, image, key.dxgi_format);
        }
        let made = make_view(native, image, desc.dimension, key, attachment, stencil);
        let (view, format) = made?;
        self.made(key, view, format);
        Some((view, format))
    }

    fn made(&mut self, key: ImageViewKey, view: VkImageView, format: VkFormat) {
        self.views.insert(key, View(view, format));
        self.unmade_aliases.remove(&key);
    }

    fn view_owner(
        &self,
        key: ImageViewKey,
    ) -> Option<(NativeImageHandle, Arc<NativeImage>, bool, bool)> {
        let native = self.native?;
        let attachment = key.usage
            & (crate::vk::ffi::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
                | crate::vk::ffi::VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT)
            != 0;
        let has_stencil = self.stencil_twin.is_some()
            || self
                .vk_image
                .as_ref()
                .is_some_and(|i| i.format_info.has_stencil);
        let stencil = key.is_stencil() || (has_stencil && matches!(key.dxgi_format, 60..=62));
        let (native, image) = if !attachment && stencil {
            match &self.stencil_twin {
                Some((handle, twin)) => (*handle, twin.clone()),
                None => (native, self.vk_image.clone()?),
            }
        } else if !attachment {
            match &self.twin {
                Some((handle, twin)) => (*handle, twin.clone()),
                None => (native, self.vk_image.clone()?),
            }
        } else {
            (native, self.vk_image.clone()?)
        };
        Some((native, image, attachment, stencil))
    }
}

fn stencil_in_green(dxgi_format: u32, mapping: u32) -> u32 {
    if !crate::vk::image::is_stencil_view(dxgi_format) {
        return mapping;
    }
    (0..4).fold(mapping, |m, c| match (mapping >> (3 * c)) & 7 {
        1 => m & !(7 << (3 * c)),
        0 => m & !(7 << (3 * c)) | 4 << (3 * c),
        _ => m,
    })
}

fn twin_view_resized(desc: &ResourceDesc, twin: &NativeImage, view_dxgi: u32) {
    let Some(view) = crate::vk::image::dxgi_format_info(view_dxgi) else {
        return;
    };
    if view.element_bytes == twin.format_info.element_bytes {
        return;
    }
    static SEEN: Mutex<Option<BTreeSet<(u32, u32)>>> = Mutex::new(None);
    if SEEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(BTreeSet::new)
        .insert((desc.format, view_dxgi))
    {
        tracing::warn!(
            resource_format = desc.format,
            view_format = view_dxgi,
            twin_format = twin.format_info.dxgi_format,
            "a view of a depth twin with another texel size is made in the twin's format"
        );
    }
}

fn make_view(
    native: NativeImageHandle,
    image: &NativeImage,
    dimension: u32,
    key: ImageViewKey,
    attachment: bool,
    stencil: bool,
) -> Option<(VkImageView, VkFormat)> {
    let vk = backend::get()?;
    let (vk_format, aspect_mask) = crate::vk::image::view_format(&image.format_info, key.dxgi_format, attachment, stencil);
    if !image.allows_view_format(vk_format) {
        tracing::warn!(
            res_dxgi = image.desc.dxgi_format,
            res_vk = image.format_info.vk_format,
            view_dxgi = key.dxgi_format,
            view_vk = vk_format,
            usage = format_args!("{:#x}", key.usage),
            img_flags = format_args!("{:#x}", image.effective_flags),
            view_formats = ?&image.view_formats[..image.view_format_count as usize],
            "view format excluded by narrowed color RT flags"
        );
        return None;
    }
    let resolved_usage = crate::vk::image::view_usage(vk.ctx, vk_format, key.usage, image.linear);
    if refuses_view_usage(resolved_usage, image.effective_usage, |times, missing_usage| {
        if times <= 32 || times.is_power_of_two() {
            tracing::warn!(
                times,
                res_dxgi = image.desc.dxgi_format,
                res_vk = image.format_info.vk_format,
                view_dxgi = key.dxgi_format,
                view_vk = vk_format,
                raw_usage = format_args!("{:#x}", key.usage),
                view_usage = format_args!("{:#x}", resolved_usage),
                img_usage = format_args!("{:#x}", image.effective_usage),
                missing_usage = format_args!("{:#x}", missing_usage),
                img_flags = format_args!("{:#x}", image.effective_flags),
                "view usage excluded by image effective_usage"
            );
        }
    }) {
        return None;
    }
    let format = vk_format as VkFormat;
    let mips = native.mip_levels.max(1);
    let layers = if dimension == 4 { 1 } else { native.array_layers.max(1) };
    let base_mip = key.base_mip.min(mips - 1);
    let base_layer = key.base_layer.min(layers - 1);
    let mut layer_count = key.layer_count.max(1).min(layers - base_layer);
    match key.view_type {
        3 => layer_count = 6,
        6 => layer_count = layer_count / 6 * 6,
        _ => {}
    }
    if layer_count == 0 || base_layer + layer_count > layers {
        return None;
    }
    let range = VkImageSubresourceRange {
        aspect_mask,
        base_mip_level: base_mip,
        level_count: key.mip_count.max(1).min(mips - base_mip),
        base_array_layer: base_layer,
        layer_count,
    };
    let components: VkComponentMapping = backend::d3d12_swizzle_to_vk(view_mapping(&image.format_info, &key, attachment, stencil));
    let view =
        vk.create_image_view(native.image, key.view_type, format, components, range, key.usage, f32::from_bits(key.min_lod), image.linear);
    if view.is_none() {
        tracing::warn!(
            res_dxgi = image.desc.dxgi_format,
            res_vk = image.format_info.vk_format,
            view_dxgi = key.dxgi_format,
            view_vk = format,
            usage = format_args!("{:#x}", key.usage),
            img_usage = format_args!("{:#x}", image.effective_usage),
            img_flags = format_args!("{:#x}", image.effective_flags),
            width = image.desc.width,
            height = image.desc.height,
            "vkCreateImageView failed"
        );
    }
    Some((view?, format))
}

pub(crate) fn view_mapping(format_info: &crate::vk::image::FormatInfo, key: &ImageViewKey, attachment: bool, stencil: bool) -> u32 {
    if crate::vk::image::alpha_in_red(format_info, key.dxgi_format) {
        (0..4).fold(key.swizzle_mapping & !0xfff, |m, c| {
            let source = match (key.swizzle_mapping >> (3 * c)) & 7 {
                0..=2 => 4,
                3 => 0,
                s => s,
            };
            m | (source << (3 * c))
        })
    } else if stencil && !attachment && key.usage & crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT == 0 {
        stencil_in_green(key.dxgi_format, key.swizzle_mapping)
    } else {
        key.swizzle_mapping
    }
}

struct Zero {
    native: NativeImageHandle,
    image: Arc<NativeImage>,
    views: HashMap<ImageViewKey, View>,
}

static ZEROS: std::sync::LazyLock<Mutex<HashMap<(u32, u32, bool), Option<Zero>>>> = std::sync::LazyLock::new(Mutex::default);

fn make_zero(desc: &ResourceDesc, depth: bool) -> Option<Zero> {
    let side = resource::element(desc.format).map_or(1, |(_, block)| block.max(1));
    let tiny = ResourceDesc {
        width: side,
        height: if desc.dimension == 2 { 1 } else { side as u32 },
        depth_or_array_size: if desc.dimension == 3 { 6 } else { 1 },
        mip_levels: 1,
        sample_count: 1,
        sample_quality: 0,
        flags: if depth { 0x2 } else { 0 },
        ..*desc
    };
    let (image, _) = backend::get()?.create_native_image(&tiny, None, false)?;
    let native = NativeImageHandle {
        image: image.image,
        format: image.format_info.vk_format as u32,
        width: image.desc.width,
        height: image.desc.height,
        depth: image.desc.depth,
        mip_levels: image.desc.mip_levels,
        array_layers: image.desc.array_layers,
        samples: image.desc.samples,
        dimension: tiny.dimension,
    };
    sync::init_image(sync::ImageInit {
        image: image.clone(),
        aspect: image.format_info.aspect_mask(),
        mips: 1,
        layers: if tiny.dimension == 4 { 1 } else { native.array_layers },
    });
    sync::zero_image(image.clone());
    Some(Zero { native, image, views: HashMap::new() })
}

pub(crate) fn zero_view(desc: &ResourceDesc, key: ImageViewKey) -> Option<VkImageView> {
    if desc.sample_count > 1 || key.usage & crate::vk::ffi::VK_IMAGE_USAGE_STORAGE_BIT != 0 {
        return None;
    }
    let depth = wants_depth(desc);
    let mut zeros = ZEROS.lock().unwrap_or_else(|e| e.into_inner());
    let zero = zeros.entry((desc.format, desc.dimension, depth)).or_insert_with(|| make_zero(desc, depth)).as_mut()?;
    let key = ImageViewKey {
        base_mip: 0,
        mip_count: 1,
        base_layer: 0,
        layer_count: if matches!(key.view_type, 3 | 6) { 6 } else { 1 },
        min_lod: 0,
        plane_slice: 0,
        ..key
    };
    if let Some(view) = zero.views.get(&key) {
        return Some(view.0);
    }
    let (view, format) = make_view(zero.native, &zero.image, desc.dimension, key, false, key.is_stencil())?;
    zero.views.insert(key, View(view, format));
    Some(view)
}

pub(crate) fn twins(va: u64, image: VkImage) -> (Option<NativeImageHandle>, Option<NativeImageHandle>) {
    let store = read_store();
    let Some(entry) = store
        .at
        .get(&va)
        .and_then(|ids| ids.iter().filter_map(|id| store.entries.get(id)).find(|e| e.native.is_some_and(|n| n.image == image)))
    else {
        return (None, None);
    };
    entry.touch_audit(crate::frame::current());
    (entry.twin.as_ref().map(|(h, _)| *h), entry.stencil_twin.as_ref().map(|(h, _)| *h))
}

pub(crate) fn twin_uav_mask(va: u64, image: VkImage) -> u8 {
    let store = read_store();
    let Some(entry) = store
        .at
        .get(&va)
        .and_then(|ids| ids.iter().filter_map(|id| store.entries.get(id)).find(|e| e.native.is_some_and(|n| n.image == image)))
    else {
        return 0b11;
    };
    entry.twin_uav_mask.load(std::sync::atomic::Ordering::Acquire)
}

impl TrackedTexture {
    fn note_twin_uav(&self, stencil: bool) {
        self.twin_uav_mask
            .fetch_or(1u8 << u8::from(stencil), std::sync::atomic::Ordering::Release);
    }

    fn twin_uav_bits(&self) -> u8 {
        self.twin_uav_mask.load(std::sync::atomic::Ordering::Acquire)
    }

    fn select_twin_for_descriptor(
        &self,
        descriptor_va: u64,
        depth_handle: Option<NativeImageHandle>,
        stencil: Option<(NativeImageHandle, Option<u64>)>,
    ) -> Option<NativeImageHandle> {
        if descriptor_va != 0
            && let Some((handle, Some(at))) = stencil
            && at == descriptor_va
        {
            self.note_twin_uav(true);
            return Some(handle);
        }
        depth_handle.inspect(|_| self.note_twin_uav(false))
    }
}

pub(crate) fn twin_for_descriptor(va: u64, image: VkImage, descriptor_va: u64) -> Option<NativeImageHandle> {
    let store = read_store();
    let entry = store
        .at
        .get(&va)?
        .iter()
        .filter_map(|id| store.entries.get(id))
        .find(|e| e.native.is_some_and(|n| n.image == image))?;
    entry.touch_audit(crate::frame::current());
    let depth_handle = entry.twin.as_ref().map(|(handle, _)| *handle);
    let stencil = entry
        .stencil_twin
        .as_ref()
        .map(|(handle, stwin)| (*handle, stwin.address().map(|(at, _)| at)));
    entry.select_twin_for_descriptor(descriptor_va, depth_handle, stencil)
}

pub(crate) fn twin_for_plane(va: u64, image: VkImage, stencil: bool) -> Option<NativeImageHandle> {
    let store = read_store();
    let entry = store
        .at
        .get(&va)?
        .iter()
        .filter_map(|id| store.entries.get(id))
        .find(|e| e.native.is_some_and(|n| n.image == image))?;
    entry.touch_audit(crate::frame::current());
    if stencil && let Some((handle, _)) = &entry.stencil_twin {
        entry.note_twin_uav(true);
        return Some(*handle);
    }
    entry.twin.as_ref().map(|(handle, _)| *handle).inspect(|_| entry.note_twin_uav(false))
}

pub(crate) fn native_at(va: u64, image: VkImage) -> Option<(Arc<NativeImage>, u64)> {
    let store = read_store();
    let e = store.at.get(&va)?.iter().filter_map(|id| store.entries.get(id)).find(|e| e.native.is_some_and(|n| n.image == image))?;
    Some((e.vk_image.clone()?, e.size))
}

pub(crate) fn resolve_base(base: u64) -> (String, Option<(Arc<NativeImage>, u64)>) {
    use std::fmt::Write as _;
    let store = read_store();
    let start = |image: &Arc<NativeImage>, va: u64| image.address().map_or(va, |(at, _)| at);
    let mut found: Vec<(&'static str, &TrackedTexture, Arc<NativeImage>)> = Vec::new();
    for e in store.entries.values() {
        let images = [("own", e.vk_image.as_ref()), ("depth twin", e.twin.as_ref().map(|t| &t.1)), ("stencil twin", e.stencil_twin.as_ref().map(|t| &t.1))];
        for (which, image) in images {
            if let Some(image) = image.filter(|i| start(i, e.va) == base) {
                found.push((which, e, image.clone()));
            }
        }
    }
    let Some((which, e, image)) = found.first().cloned() else {
        return (format!("no image of ours starts at {base:#x}"), None);
    };
    let first = store.at.get(&e.va).and_then(|ids| ids.iter().filter_map(|id| store.entries.get(id)).find_map(|t| t.vk_image.clone()));
    let same = first.as_ref().is_some_and(|f| Arc::ptr_eq(f, &image));
    let d = &e.desc;
    let mut text = format!(
        "our {which} image {:#x} at {base:#x} of the texture at title {:#x} (dxgi {} {}x{} mips {} flags {:#x}), {} the image the end-of-frame capture takes there (-0)",
        image.image, e.va, d.format, d.width, d.height, d.mip_levels, d.flags, if same { "the same as" } else { "NOT" }
    );
    if found.len() > 1 {
        let _ = write!(text, ", and {} more images start at {base:#x}", found.len() - 1);
    }
    let ids = store.at.get(&e.va).map_or(&[][..], |v| &v[..]);
    let _ = write!(text, "; {} textures at {:#x}:", ids.len(), e.va);
    for (k, t) in ids.iter().filter_map(|id| store.entries.get(id)).enumerate() {
        let d = &t.desc;
        let at = t.vk_image.as_ref().map_or("no image".to_owned(), |i| match i.address() {
            Some((at, _)) => format!("image {:#x} in our memory at {at:#x}", i.image),
            None => format!("image {:#x} bound at the title address", i.image),
        });
        let _ = write!(
            text,
            " [{k}] dxgi {} {}x{} mips {} flags {:#x}, {at}, born at clock {}, made in frame {}, retiled from title memory {} times (last in frame {});",
            d.format, d.width, d.height, d.mip_levels, d.flags, t.born, t.made_in, t.retiles, t.retiled_in
        );
    }
    (text, Some((image, e.va)))
}

/// The texture of the title's that holds the address `at`, as it was made, with the address the
/// runtime knows it by: one known by that address, else one that spans it (a record may name where
/// a part of a texture begins).
pub(crate) fn tracked_spanning(at: u64) -> Option<(u64, ResourceDesc)> {
    let store = read_store();
    let at_key = |ids: &Vec<u64>| ids.iter().filter_map(|id| store.entries.get(id)).find(|e| at >= e.va && at - e.va < e.size.max(1));
    if let Some(ids) = store.at.get(&at) {
        if let Some(e) = at_key(ids).or_else(|| ids.iter().find_map(|id| store.entries.get(id))) {
            return Some((at, e.desc));
        }
    }
    for (&va, ids) in store.at.range(..at).rev().take(256) {
        if let Some(e) = at_key(ids) {
            return Some((va, e.desc));
        }
    }
    None
}

/// What the runtime knows nearest below and nearest above the address `at`: of each, the address,
/// the size, the format (DXGI), the width and the height.
pub(crate) fn tracked_around(at: u64) -> [(u64, u64, u32, u64, u32); 2] {
    let store = read_store();
    let none = (0, 0, 0, 0, 0);
    let one = |ids: Option<&Vec<u64>>| {
        ids.and_then(|ids| ids.iter().find_map(|id| store.entries.get(id)))
            .map_or(none, |e| (e.va, e.size, e.desc.format, e.desc.width, e.desc.height))
    };
    [one(store.at.range(..at).rev().next().map(|(_, ids)| ids)), one(store.at.range(at..).next().map(|(_, ids)| ids))]
}

pub(crate) fn natives_at(va: u64) -> Vec<(Arc<NativeImage>, u64)> {
    let store = read_store();
    let Some(ids) = store.at.get(&va) else {
        return Vec::new();
    };
    ids.iter().filter_map(|id| store.entries.get(id)).filter_map(|e| Some((e.vk_image.clone()?, e.size))).collect()
}

pub(crate) fn lookup(va: u64, desc: &ResourceDesc) -> Option<(NativeImageHandle, ResourceDesc)> {
    let store = read_store();
    let entry = store.entries.get(&store.find(va, desc)?)?;
    entry.touch_audit(crate::frame::current());
    Some((entry.native?, entry.desc))
}

pub(crate) fn lookup_kept(va: u64, desc: &ResourceDesc) -> Option<(NativeImageHandle, Arc<NativeImage>)> {
    let store = read_store();
    let entry = store.entries.get(&store.find(va, desc)?)?;
    entry.touch_audit(crate::frame::current());
    Some((entry.native?, entry.vk_image.clone()?))
}

pub(crate) fn lookup_native(va: u64, desc: &ResourceDesc) -> Option<Arc<NativeImage>> {
    let store = read_store();
    let entry = store.entries.get(&store.find(va, desc)?)?;
    entry.touch_audit(crate::frame::current());
    entry.vk_image.clone()
}

pub(crate) fn clear_dirty(va: u64, image: VkImage) {
    if va == 0 {
        return;
    }
    let store = read_store();
    let Some(ids) = store.at.get(&va) else {
        return;
    };
    let frame = crate::frame::current();
    for id in ids {
        if let Some(e) = store.entries.get(id)
            && e.native.is_some_and(|n| n.image == image)
        {
            e.fill_dirty(0);
            e.mark_unsynced();
            e.touch_audit(frame);
        }
    }
}

pub(crate) fn sort_retile_jobs(jobs: &mut [RetileJob]) {
    if jobs.len() > 1 {
        jobs.sort_unstable_by_key(|j| {
            let is_multi_2d = j.image.desc.image_type == crate::vk::ffi::VK_IMAGE_TYPE_2D
                && j.image.desc.array_layers <= 1
                && j.runs.len() >= 2;
            (
                is_multi_2d,
                j.image.desc.image_type,
                j.image.desc.array_layers > 1,
                j.image.format_info.element_bytes,
            )
        });
    }
}

pub(crate) fn prepare_retile_job(job: &RetileJob) {
    let Some(plane) = job.layout.planes.first() else {
        return;
    };
    let src_va = job.va.wrapping_add(plane.offset);
    let source_len = plane.layout.slice_size.saturating_mul(u64::from(plane.layout.slices.max(1))).max(1);
    if job.desc.dimension == 4 {
        if !job.runs.is_empty() && src_va != 0 {
            crate::um::flush_pending_reveals_overlapping(src_va as usize, source_len.max(1) as usize);
        }
    } else if src_va != 0 {
        let mut lo = u64::MAX;
        let mut hi = 0u64;
        for &(mip, base_layer, count) in &job.runs {
            if let Some((at, len)) = layout_mip_span(job.va, false, plane, mip, base_layer) {
                let slice_stride = plane.layout.slice_size.max(1);
                let end = at
                    .saturating_add(u64::from(count.saturating_sub(1)) * slice_stride)
                    .saturating_add(len);
                lo = lo.min(at);
                hi = hi.max(end);
            } else {
                lo = lo.min(src_va);
                hi = hi.max(src_va.saturating_add(source_len));
            }
        }
        if lo < hi {
            crate::um::flush_pending_reveals_overlapping(lo as usize, (hi - lo).max(1) as usize);
        }
    }
    if job.image.paged()
        && let Some(min_mip) = job.runs.iter().map(|r| r.0).min()
    {
        let _ = job.image.prepare_reach(min_mip);
    }
}

pub(crate) fn prepare_pending_unlocked() {
    if PENDING_RETILES_ANY.load(std::sync::atomic::Ordering::Acquire)
        || UNMAPPED_ANY.load(std::sync::atomic::Ordering::Acquire)
    {
        settle_pending();
    }
    if !DIRTY_ANY.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let ids = DIRTY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if ids.is_empty() {
        return;
    }
    let mut reveal_spans: Vec<(u64, u64)> = Vec::new();
    let mut to_reach: Vec<(Arc<NativeImage>, u32)> = Vec::new();
    {
        let store = read_store();
        for id in ids {
            let Some(entry) = store.entries.get(&id) else {
                continue;
            };
            if !entry.from_memory()
                || entry.evicted.load(std::sync::atomic::Ordering::Relaxed)
                || entry.dormant.load(std::sync::atomic::Ordering::Acquire)
            {
                continue;
            }
            let Some(image) = entry.vk_image.as_ref().filter(|i| !i.urgent_init_pending()) else {
                continue;
            };
            if entry.va != 0 && entry.size != 0 && entry.any_dirty() {
                reveal_spans.push((entry.va, entry.size));
            }
            if image.paged()
                && let Some(min_mip) = entry.first_reachable_dirty_mip()
            {
                to_reach.push((Arc::clone(image), min_mip));
            }
        }
    }
    for (va, size) in reveal_spans {
        crate::um::flush_pending_reveals_overlapping(va as usize, size.max(1) as usize);
    }
    for (image, min_mip) in to_reach {
        let _ = image.prepare_reach(min_mip);
    }
}

fn slot_floor(image: Option<VkImage>, va: u64) -> Result<u32, defer_finer::NotDeferred> {
    use crate::d3d12x::slot_map;
    if !slot_map::rules() || !crate::d3d12x::bindless_split::mirrored() {
        return Err(defer_finer::NotDeferred::SlotRulesOff);
    }
    image.and_then(|image| slot_map::watch_floor(image, va)).ok_or(defer_finer::NotDeferred::FloorUnknown)
}

static PROMOTED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static PROMOTED_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn promoted(id: u64) {
    let mut g = PROMOTED.lock().unwrap_or_else(|e| e.into_inner());
    g.push(id);
    PROMOTED_ANY.store(true, std::sync::atomic::Ordering::Release);
}

pub(crate) fn read_through_unmirrored_slot(va: u64) {
    if !crate::d3d12x::bindless_split::mirrored() {
        return;
    }
    let mut queued = Vec::new();
    {
        let store = read_store();
        for id in store.at.get(&va).into_iter().flatten() {
            if let Some(e) = store.entries.get(id)
                && e.named_for_use(0, true)
            {
                promoted(*id);
                if e.native.is_some() && e.try_queue() {
                    queued.push(*id);
                }
            }
        }
    }
    if !queued.is_empty() {
        extend_dirty(queued);
    }
}

pub(crate) fn take_promoted() -> Vec<RetileJob> {
    use std::sync::atomic::Ordering;
    promote_lowered();
    if !PROMOTED_ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut ids = {
        let mut g = PROMOTED.lock().unwrap_or_else(|e| e.into_inner());
        PROMOTED_ANY.store(false, Ordering::Release);
        std::mem::take(&mut *g)
    };
    if ids.is_empty() {
        return Vec::new();
    }
    ids.sort_unstable();
    ids.dedup();
    let mut jobs = Vec::new();
    let mut store = write_store();
    let mut took = retile_take::Took::default();
    took.drew(ids.len());
    for id in ids {
        let Some(entry) = store.entries.get_mut(&id) else {
            took.add(retile_take::GONE);
            continue;
        };
        if !entry.from_memory() {
            took.add(retile_take::NOT_MEMORY);
            continue;
        }
        if entry.evicted.load(Ordering::Relaxed) {
            took.add(retile_take::EVICTED);
            continue;
        }
        if entry.dormant.load(Ordering::Acquire) {
            took.add(retile_take::DORMANT);
            continue;
        }
        let (Some(image), Some(layout)) = (entry.vk_image.clone(), entry.console_layout.clone()) else {
            took.add(retile_take::IMAGELESS);
            continue;
        };
        if image.urgent_init_pending() {
            took.add(retile_take::URGENT);
            continue;
        }
        let runs = entry.take_dirty(id, image.paged());
        if runs.is_empty() {
            took.add(retile_take::NO_RUNS);
        } else {
            took.add(retile_take::JOB);
            entry.retiles += 1;
            entry.retiled_in = crate::frame::current();
            jobs.push(RetileJob { va: entry.va, desc: entry.desc, image, layout, runs, gpu_write: None });
        }
    }
    drop(store);
    took.tally(retile_take::PROMOTED);
    sort_retile_jobs(&mut jobs);
    jobs
}

static FLOOR_WANTED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static FLOOR_WANTED_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn want_floor(id: u64, e: &TrackedTexture) {
    use std::sync::atomic::Ordering;
    if e.floor_wanted.swap(true, Ordering::AcqRel) {
        return;
    }
    {
        let mut g = FLOOR_WANTED.lock().unwrap_or_else(|e| e.into_inner());
        g.push(id);
        FLOOR_WANTED_ANY.store(true, Ordering::Release);
    }
    crate::d3d12x::slot_map::wake();
}

pub(crate) fn service_floors() {
    use crate::d3d12x::slot_map;
    use std::sync::atomic::Ordering;
    if !FLOOR_WANTED_ANY.load(Ordering::Acquire) {
        return;
    }
    let ids = {
        let mut g = FLOOR_WANTED.lock().unwrap_or_else(|e| e.into_inner());
        FLOOR_WANTED_ANY.store(false, Ordering::Release);
        std::mem::take(&mut *g)
    };
    if ids.is_empty() {
        return;
    }
    slot_map::drain_tables();
    for chunk in ids.chunks(64) {
        let store = write_store();
        for id in chunk {
            let Some(e) = store.entries.get(id) else {
                continue;
            };
            e.floor_wanted.store(false, Ordering::Release);
            let Some(native) = e.native.filter(|_| e.deferrable().is_ok()) else {
                continue;
            };
            if let Some(floor) = slot_map::watch_floor(native.image, e.va) {
                let below = floor.min(e.named_first.load(Ordering::Relaxed)).min(e.shape.mips);
                e.defer_floor.fetch_max(below, Ordering::AcqRel);
            }
        }
    }
}

fn promote_lowered() {
    static PROMOTING: Mutex<()> = Mutex::new(());
    let _one = PROMOTING.lock().unwrap_or_else(|e| e.into_inner());
    let lowered = crate::d3d12x::slot_map::take_lowered();
    if lowered.is_empty() {
        return;
    }
    let mut queued = Vec::new();
    {
        let store = read_store();
        for (va, image, first) in lowered {
            for id in store.at.get(&va).into_iter().flatten() {
                if let Some(e) = store.entries.get(id)
                    && e.native.is_some_and(|n| n.image == image)
                    && e.lower_defer(first)
                {
                    promoted(*id);
                    if e.try_queue() {
                        queued.push(*id);
                    }
                }
            }
        }
    }
    if !queued.is_empty() {
        extend_dirty(queued);
    }
}

pub(crate) fn take_pending() -> (Vec<RetileJob>, bool) {
    promote_lowered();
    note_flush_before_reveal();
    settle_pending();
    if !DIRTY_ANY.load(std::sync::atomic::Ordering::Acquire) {
        return (Vec::new(), false);
    }
    let ids = {
        let mut dirty = DIRTY.lock().unwrap_or_else(|e| e.into_inner());
        DIRTY_ANY.store(false, std::sync::atomic::Ordering::Release);
        std::mem::take(&mut *dirty)
    };
    if ids.is_empty() {
        return (Vec::new(), false);
    }
    let mut store = write_store();
    let mut jobs = Vec::new();
    let mut deferred_urgent = Vec::new();
    let mut took = retile_take::Took::default();
    took.drew(ids.len());
    for id in ids {
        let Some(entry) = store.entries.get_mut(&id) else {
            took.add(retile_take::GONE);
            continue;
        };
        if entry.vk_image.as_ref().is_some_and(|i| i.urgent_init_pending()) {
            took.add(retile_take::URGENT);
            entry.set_queued(true);
            deferred_urgent.push(id);
            continue;
        }
        entry.set_queued(false);
        if !entry.from_memory() {
            took.add(retile_take::NOT_MEMORY);
            continue;
        }
        if entry.evicted.load(std::sync::atomic::Ordering::Relaxed) {
            took.add(retile_take::EVICTED);
            continue;
        }
        if entry.dormant.load(std::sync::atomic::Ordering::Acquire) {
            took.add(retile_take::DORMANT);
            if entry.reachable_dirty() {
                entry
                    .dormant_dirty
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            continue;
        }
        let (Some(image), Some(layout)) = (entry.vk_image.clone(), entry.console_layout.clone()) else {
            took.add(retile_take::IMAGELESS);
            continue;
        };
        let runs = entry.take_dirty(id, image.paged());
        if runs.is_empty() {
            took.add(retile_take::NO_RUNS);
        } else {
            took.add(retile_take::JOB);
            entry.retiles += 1;
            entry.retiled_in = crate::frame::current();
            jobs.push(RetileJob { va: entry.va, desc: entry.desc, image, layout, runs, gpu_write: None });
        }
    }
    drop(store);
    took.tally(retile_take::PENDING);
    let has_deferred_urgent = !deferred_urgent.is_empty();
    if has_deferred_urgent {
        extend_dirty(deferred_urgent);
    }
    sort_retile_jobs(&mut jobs);
    (jobs, has_deferred_urgent)
}

pub(crate) fn gpu_write_jobs(spans: impl IntoIterator<Item = (u64, u64)>) -> Vec<RetileJob> {
    let store = read_store();
    store.gpu_write_runs(spans).into_iter()
        .filter_map(|(id, runs)| {
            let entry = &store.entries[&id];
            let image = entry.vk_image.as_ref()?.clone();
            let layout = entry.console_layout.as_ref()?.clone();
            let gpu_write = GpuWriteGuard::begin(entry);
            entry.mark_unsynced();
            let job = RetileJob {
                va: entry.va,
                desc: entry.desc,
                image,
                layout,
                runs,
                gpu_write: Some(gpu_write),
            };
            Some(job)
        })
        .collect()
}

pub(crate) struct RetileBatchHold {
    _images: Vec<Arc<NativeImage>>,
    _gpu_writes: Vec<GpuWriteGuard>,
}

impl RetileBatchHold {
    pub(crate) fn with_capacity(cap: usize) -> Self {
        Self { _images: Vec::with_capacity(cap), _gpu_writes: Vec::new() }
    }
}

pub(crate) fn record_retile(cmd: VkCommandBuffer, job: RetileJob) -> RetileHold {
    let mut hold = RetileBatchHold::with_capacity(1);
    let mut last_pipeline = crate::vk::ffi::VK_NULL_HANDLE;
    record_retile_batched(cmd, job, &mut last_pipeline, &mut hold);
    RetileHold { _images: hold._images, _gpu_write: hold._gpu_writes.pop() }
}

pub(crate) fn record_retile_batched(
    cmd: VkCommandBuffer,
    job: RetileJob,
    last_pipeline: &mut crate::vk::ffi::VkPipeline,
    hold: &mut RetileBatchHold,
) {
    record_retile_job(cmd, job, last_pipeline, hold);
}

fn record_retile_job(
    cmd: VkCommandBuffer,
    mut job: RetileJob,
    last_pipeline: &mut crate::vk::ffi::VkPipeline,
    hold: &mut RetileBatchHold,
) {
    let Some(vk) = backend::get() else {
        return;
    };
    let Some(retiler) = vk.retiler() else {
        return;
    };
    let Some(plane) = job.layout.planes.first() else {
        return;
    };
    let src_va = job.va.wrapping_add(plane.offset);
    let source_len = plane.layout.slice_size.saturating_mul(u64::from(plane.layout.slices.max(1))).max(1);
    let three_d = job.desc.dimension == 4;
    if three_d && std::env::var_os("PENGVIN_LOG_3D").is_some() {
        static SEEN_3D: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u64>>> = std::sync::OnceLock::new();
        let mut seen = SEEN_3D.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new())).lock().unwrap_or_else(|e| e.into_inner());
        if seen.insert(job.va) {
            let direct = crate::vk::retile::writes_directly(&job.image);
            tracing::info!(
                va = format_args!("{:#x}", job.va),
                src_va = format_args!("{:#x}", src_va),
                w = job.desc.width,
                h = job.desc.height,
                d = job.desc.depth_or_array_size,
                mips = job.desc.mip_levels,
                dxgi = job.desc.format,
                direct,
                runs = job.runs.len(),
                "LOG_3D: retile 3D texture"
            );
        }
    }
    let reach_source = |at: u64, len: u64| crate::um::reach("a retile's source", at, len);
    let mut unshown_span: Option<(u64, u64)> = None;
    if three_d {
        let total_checks = job.runs.len() as u64;
        if total_checks > 0 {
            if reach_source(src_va, source_len) {
                for _ in 0..total_checks {
                    retile_reach_stats::note_whole();
                }
            } else {
                for _ in 0..total_checks {
                    retile_reach_stats::note_not_whole(src_va, source_len);
                }
                unshown_span = Some((src_va, source_len));
            }
        }
    } else {
        let l = &plane.layout;
        let slice_stride = l.slice_size.max(1);
        let mut mip_spans = [(0u64, 1u64); 16];
        let mip_n = l.mips.len().min(mip_spans.len());
        for m_idx in 0..mip_n {
            let lo = l.mips[m_idx].offset;
            let hi = l
                .mips
                .iter()
                .map(|x| x.offset)
                .filter(|&o| o > lo)
                .min()
                .unwrap_or(l.slice_size)
                .min(l.slice_size);
            mip_spans[m_idx] = (lo, hi.saturating_sub(lo).max(1));
        }
        let mut merged: Option<(u64, u64, u64)> = None;
        let flush = |span: (u64, u64, u64), unshown: &mut Option<(u64, u64)>| {
            let (at, end, count) = span;
            let len = end.saturating_sub(at).max(1);
            if reach_source(at, len) {
                for _ in 0..count {
                    retile_reach_stats::note_whole();
                }
            } else {
                for _ in 0..count {
                    retile_reach_stats::note_not_whole(at, len);
                }
                if unshown.is_none() {
                    *unshown = Some((at, len));
                }
            }
        };
        for &(mip, base_layer, count) in &job.runs {
            let (lo, len) = if (mip as usize) < mip_n {
                mip_spans[mip as usize]
            } else if let Some((at, len)) = layout_mip_span(job.va, false, plane, mip, 0) {
                (at.saturating_sub(src_va), len)
            } else {
                (0, source_len)
            };
            for offset in 0..count {
                let layer = base_layer + offset;
                let at = src_va.saturating_add(u64::from(layer) * slice_stride).saturating_add(lo);
                let end = at.saturating_add(len);
                match merged {
                    Some((m_at, m_end, m_cnt))
                        if at >= m_at
                            && (at <= m_end || ((m_end.saturating_sub(1)) >> 16) == (at >> 16)) =>
                    {
                        merged = Some((m_at, m_end.max(end), m_cnt + 1));
                    }
                    Some(prev) => {
                        flush(prev, &mut unshown_span);
                        merged = Some((at, end, 1));
                    }
                    None => {
                        merged = Some((at, end, 1));
                    }
                }
            }
        }
        if let Some(last) = merged {
            flush(last, &mut unshown_span);
        }
    }
    if let Some((at, len)) = unshown_span
        && crate::um::outside_window(at, len)
    {
        tracing::error!(
            va = format_args!("{:#x}", job.va),
            plane_offset = format_args!("{:#x}", plane.offset),
            at = format_args!("{at:#x}"),
            len = format_args!("{len:#x}"),
            format = job.desc.format,
            dimension = job.desc.dimension,
            width = job.desc.width,
            height = job.desc.height,
            depth_or_layers = job.desc.depth_or_array_size,
            mips = job.desc.mip_levels,
            "a retile reads its source past the title's window, and is recorded anyway"
        );
    }
    if let Some((at, len)) = job.image.address() {
        crate::um::used("an image a retile or copy job writes", at, len);
    }
    let direct = crate::vk::retile::writes_directly(&job.image);
    let card_src = crate::um::to_gpu_va(src_va);
    let mut flips_va = None;
    let min_mip = job.runs.iter().map(|r| r.0).min();
    let uncovered = min_mip.and_then(|m| job.image.reach_uncovering(m));
    let all_reached = uncovered.is_some();
    if let Some(levels) = uncovered
        && levels.len() > 1
    {
        let mut unshown = 0;
        job.runs = with_uncovered_levels(&job.runs, levels, |mip| {
            let shown = layout_mip_span(job.va, false, plane, mip, 0)
                .is_none_or(|(at, len)| crate::um::shown_page_counts(at as usize, len as usize).0 != 0);
            unshown += u64::from(!shown);
            shown
        });
        retile_reach_stats::note_gap_unshown(unshown);
    }
    let can_multi_2d = direct
        && all_reached
        && job.image.desc.image_type == crate::vk::ffi::VK_IMAGE_TYPE_2D
        && job.image.desc.array_layers <= 1
        && job.runs.len() >= 2;
    let mut i = 0;
    while i < job.runs.len() {
        if can_multi_2d {
            let mut batch = [0u32; crate::vk::retile::MULTI_MAX_MIPS];
            let mut batch_len = 0usize;
            let mut batch_wgs = 0u32;
            let mut j = i;
            while j < job.runs.len() && batch_len < crate::vk::retile::MULTI_MAX_MIPS {
                let (mip, layer, count) = job.runs[j];
                if layer != 0 || count != 1 {
                    break;
                }
                let Some(wgs) = crate::vk::retile::GpuRetiler::multi_2d_mip_wgs(&plane.layout, mip) else {
                    break;
                };
                if batch_wgs + wgs > 65_535 {
                    break;
                }
                batch[batch_len] = mip;
                batch_len += 1;
                batch_wgs += wgs;
                j += 1;
            }
            if batch_len >= 2 {
                let mips = &batch[..batch_len];
                let done = retiler.record_retile_multi_2d(
                    cmd,
                    card_src,
                    &job.image,
                    mips,
                    &plane.layout,
                    &mut flips_va,
                    last_pipeline,
                );
                if let Err(why) = done {
                    tracing::warn!(%why, va = format_args!("{:#x}", job.va), ?mips, "multi retile not recorded");
                    break;
                }
                i = j;
                continue;
            }
        }
        let (mip, layer, count) = job.runs[i];
        if !all_reached {
            retile_again(&job, &job.runs[i..]);
            break;
        }
        let done = if direct {
            retiler.record_retile_layout(
                cmd,
                card_src,
                &job.image,
                mip,
                layer,
                mip,
                layer,
                count,
                &plane.layout,
                &mut flips_va,
                last_pipeline,
            )
        } else {
            record_staged_retile(cmd, retiler, card_src, &job.image, mip, layer, count, &plane.layout, &mut flips_va, last_pipeline, &mut hold._images)
        };
        if let Err(why) = done {
            tracing::warn!(%why, va = format_args!("{:#x}", job.va), mip, "retile not recorded");
            break;
        }
        i += 1;
    }
    hold._images.push(job.image);
    if let Some(g) = job.gpu_write {
        hold._gpu_writes.push(g);
    }
}

fn retile_again(job: &RetileJob, runs: &[(u32, u32, u32)]) {
    static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let times = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::warn!(
            va = format_args!("{:#x}", job.va),
            mip = runs.first().map_or(0, |r| r.0),
            times,
            "retile not recorded: no memory for the level; it is asked for again at the next prologue"
        );
    }
    requeue_runs(job.va, &job.image, runs);
}

pub(crate) fn requeue_runs(va: u64, image: &Arc<NativeImage>, runs: &[(u32, u32, u32)]) {
    let queued = {
        let mut store = write_store();
        let Some(id) = store.at.get(&va).and_then(|ids| {
            ids.iter().copied().find(|id| {
                store.entries.get(id).is_some_and(|e| e.vk_image.as_ref().is_some_and(|i| Arc::ptr_eq(i, image)))
            })
        }) else {
            return;
        };
        let Some(e) = store.entries.get_mut(&id) else {
            return;
        };
        for &(mip, layer, count) in runs {
            for layer in layer..layer + count {
                e.mark(mip, layer);
                e.set_retiled_whole(mip, layer, false);
            }
        }
        e.try_queue().then_some(id)
    };
    if let Some(id) = queued {
        enqueue(id);
    }
}

#[allow(clippy::too_many_arguments)]
fn record_staged_retile(
    cmd: VkCommandBuffer,
    retiler: &crate::vk::GpuRetiler,
    card_src: u64,
    image: &Arc<NativeImage>,
    mip: u32,
    layer: u32,
    count: u32,
    layout: &pengvin_formats::texture::Layout,
    flips_va: &mut Option<u64>,
    last_pipeline: &mut crate::vk::ffi::VkPipeline,
    used: &mut Vec<Arc<NativeImage>>,
) -> Result<(), crate::vk::VkError> {
    backend::get().ok_or_else(|| {
        crate::vk::VkError::Unsupported(format!("no staging retile for DXGI format {}", image.desc.dxgi_format))
    })?;
    retiler.record_staged_retile_layout(
        cmd,
        card_src,
        image,
        mip,
        layer,
        mip,
        layer,
        count,
        layout,
        flips_va,
        last_pipeline,
        &mut |staging| {
            let d = &staging.desc;
            let layers = d.array_layers;
            used.push(staging.clone());
            sync::record_inits(
                cmd,
                &[sync::ImageInit { image: staging, aspect: backend::VK_IMAGE_ASPECT_COLOR_BIT, mips: 1, layers }],
            );
        },
        &mut || sync::memory_barrier(cmd),
    )
}

pub(crate) fn notify_mapped(at: u64, len: u64) -> [u64; 2] {
    notify_mapped_at(at, len, liveness::next_seq())
}

fn notify_mapped_at(at: u64, len: u64, seq: u64) -> [u64; 2] {
    if len == 0 {
        return [0, 0];
    }
    notify_mapped_batch(&[(at, len, seq)])
}

impl Store {
    fn notify_mapped_spans(&self, spans: &[(u64, u64, u64)]) -> Vec<u64> {
        self.notify_mapped_spans_counted(spans, &mut 0)
    }

    fn notify_mapped_spans_counted(&self, spans: &[(u64, u64, u64)], marked: &mut u64) -> Vec<u64> {
        let mut queued = Vec::new();
        for &(at, len, seq) in spans {
            if len == 0 {
                continue;
            }
            let end = at.saturating_add(len);
            for b in buckets(at, len) {
                let Some(list) = self.buckets.get(&b) else {
                    continue;
                };
                for &id in list {
                    let Some(e) = self.entries.get(&id) else {
                        continue;
                    };
                    if e.va >= end || e.va.saturating_add(e.size) <= at {
                        continue;
                    }
                    e.told_rewritten(at, len, seq);
                    if e.from_memory() {
                        e.mark_bytes(at, len);
                        *marked += u64::from(e.vk_image.is_some() && b == e.va.max(at) >> BUCKET);
                        if e.vk_image.is_some()
                            && !e.evicted.load(std::sync::atomic::Ordering::Relaxed)
                            && e.try_queue()
                        {
                            queued.push(id);
                        }
                    }
                }
            }
        }
        queued
    }

    fn unmapped_hits(
        &self,
        gone: &[(u64, u64)],
        rules: bool,
    ) -> (BTreeSet<u64>, BTreeSet<u64>) {
        let mut seen = BTreeSet::new();
        let mut whole_gone = BTreeSet::new();
        for &(at, len) in gone {
            if len == 0 {
                continue;
            }
            let end = at.saturating_add(len);
            for b in buckets(at, len) {
                let Some(list) = self.buckets.get(&b) else {
                    continue;
                };
                for &id in list {
                    let Some(e) = self.entries.get(&id) else {
                        continue;
                    };
                    if e.va >= end || e.va.saturating_add(e.size) <= at {
                        continue;
                    }
                    if !e.whole && e.vk_image.as_ref().is_some_and(|i| i.paged()) {
                        seen.insert(id);
                    } else if !rules && whole_unmapped(e) {
                        whole_gone.insert(id);
                    }
                }
            }
        }
        (seen, whole_gone)
    }
}

fn notify_mapped_batch(spans: &[(u64, u64, u64)]) -> [u64; 2] {
    if spans.is_empty() {
        return [0, 0];
    }
    let mut marked = 0;
    let queued = read_store().notify_mapped_spans_counted(spans, &mut marked);
    let counts = [marked, queued.len() as u64];
    if !queued.is_empty() {
        extend_dirty(queued);
    }
    counts
}

pub(crate) fn subresource_written(va: u64, desc: &ResourceDesc, sub: u32) {
    let queued = {
        let mut store = write_store();
        let Some(id) = store.find(va, desc) else {
            return;
        };
        let Some(e) = store.entries.get_mut(&id) else {
            return;
        };
        e.told_rewritten(e.va, e.reach, liveness::next_seq());
        if !e.from_memory() {
            return;
        }
        let mips = e.shape.mips.max(1);
        e.mark(sub % mips, (sub / mips) % e.layers());
        (e.vk_image.is_some() && e.try_queue()).then_some(id)
    };
    if let Some(id) = queued {
        enqueue(id);
    }
}


static ANY_COVERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn covering() -> bool {
    ANY_COVERED.load(std::sync::atomic::Ordering::Relaxed)
}


const DEATHS_PER_PASS: usize = 2048;

const SPACE_BUDGET: u64 = 40 << 30;

fn release_dead() {
    liveness::tick();
    let candidates = liveness::take_candidates(DEATHS_PER_PASS);
    let now = std::time::Instant::now();
    let ripe = {
        let store = read_store();
        store
            .unmapped_whole
            .front()
            .is_some_and(|&(at, _, _)| now.duration_since(at) >= UNMAPPED_FOR)
    };
    if candidates.is_empty() && !ripe {
        return;
    }
    let frame = crate::frame::current();
    let mut store = write_store();
    let releases = store.release_dead(&candidates, frame);
    if ripe {
        store.retire_unmapped(now, DEATHS_PER_PASS, frame);
    }
    drop(store);
    liveness::classify_took(now.elapsed());
    for (release, born) in releases {
        sync::retire_since(release, born);
    }
}

fn residency_judged(e: &TrackedTexture) -> Option<(u64, bool, u64)> {
    let image = e.vk_image.as_ref().filter(|i| i.owns_memory())?;
    let native = e.native?;
    let ok = e.owners == 0
        && e.from_memory()
        && e.desc.flags & 0x4 == 0
        && !e.whole
        && !e.evicted.load(std::sync::atomic::Ordering::Relaxed);
    let bytes = image.held();
    (ok && (bytes != 0 || image.paged())).then_some((native.image, image.paged(), bytes))
}

pub(crate) fn residency_census() {
    use crate::d3d12x::slot_map;
    const STORE_SCAN_CHUNK: usize = 512;
    const CENSUS_CHUNK: usize = 256;
    let started = std::time::Instant::now();
    let mut cands: Vec<(u64, u64, u64, u32, u64)> = Vec::new();
    visit_entries_chunked(STORE_SCAN_CHUNK, |id, e| {
        if let Some((image, _, bytes)) = residency_judged(e) {
            cands.push((id, image, bytes, e.first, e.va));
        }
    });
    let images: Vec<u64> = cands.iter().map(|c| c.1).collect();
    let named = slot_map::named_of(&images);
    let mut g = [0u64; 8];
    let mut zero = Vec::new();
    let mut zero_ids = Vec::new();
    let mut finer = Vec::new();
    for (&(id, image, bytes, first, va), &(count, only_outside, finest)) in cands.iter().zip(&named) {
        if count > 0 {
            g[0] += 1;
            g[1] += bytes;
            if only_outside {
                g[4] += 1;
                g[5] += bytes;
            }
            if let Some(f) = finest
                && f > first
            {
                finer.push((id, first, f));
            }
        } else {
            g[2] += 1;
            g[3] += bytes;
            zero.push((va, image));
            zero_ids.push((id, bytes));
        }
    }
    let mut finer_paged_held = 0u64;
    let mut finer_paged_unmapped = 0u64;
    let mut finer_trim_ids = Vec::new();
    let mut unnamed_shown_no_witness = 0u64;
    let mut unnamed_shown_no_witness_bytes = 0u64;
    let mut unnamed_overlaps_other = 0u64;
    let mut unnamed_overlaps_other_bytes = 0u64;
    let mut unnamed_unmapped_bytes = 0u64;
    let mut unnamed_witness_bytes = 0u64;
    let mut finer_checks = Vec::new();
    for chunk in finer.chunks(CENSUS_CHUNK) {
        finer_checks.clear();
        {
            let store = read_store();
            for &(id, first, f) in chunk {
                if let Some(e) = store.entries.get(&id) {
                    g[6] += 1;
                    g[7] += e.reach_from(first).saturating_sub(e.reach_from(f));
                    if let Some(img) = e.vk_image.as_ref()
                        && let Some(want) = img.level_bytes(f)
                    {
                        let held = img.held();
                        let save = held.saturating_sub(want);
                        if save > 0 {
                            finer_paged_held += save;
                            if f < e.shape.mips {
                                finer_trim_ids.push(id);
                            }
                            if f > 0 {
                                finer_checks.push((
                                    e.va,
                                    e.desc.dimension == 4,
                                    e.layers(),
                                    e.shape.mips,
                                    f,
                                    held,
                                    Arc::clone(img),
                                    e.spans.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        }
        for &(va, three_d, layers, mips, f, held, ref img, ref spans) in &finer_checks {
            let limit = f.min(mips);
            let unmapped_level = (0..limit)
                .find(|&m| {
                    (0..layers).any(|l| {
                        spans
                            .as_ref()
                            .and_then(|s| s.subresource_span(va, three_d, m, l))
                            .is_none_or(|(at, len)| {
                                crate::um::shown_page_counts(at as usize, len as usize).0 != 0
                            })
                    })
                })
                .unwrap_or(limit);
            if unmapped_level > 0
                && let Some(want_u) = img.level_bytes(unmapped_level)
            {
                finer_paged_unmapped += held.saturating_sub(want_u);
            }
        }
    }
    let mut zero_spans = Vec::with_capacity(CENSUS_CHUNK);
    let mut zero_shown = Vec::with_capacity(CENSUS_CHUNK);
    for chunk in zero_ids.chunks(CENSUS_CHUNK) {
        zero_spans.clear();
        {
            let store = read_store();
            for &(id, bytes) in chunk {
                if let Some(e) = store.entries.get(&id)
                    && !e.released
                {
                    zero_spans.push((id, e.va, e.size.max(1), bytes));
                }
            }
        }
        zero_shown.clear();
        for &(id, va, len, bytes) in &zero_spans {
            if crate::um::shown_page_counts(va as usize, len as usize).0 == 0 {
                unnamed_unmapped_bytes += bytes;
            } else {
                zero_shown.push((id, va, len, bytes));
            }
        }
        if !zero_shown.is_empty() {
            let store = read_store();
            for &(id, va, len, bytes) in &zero_shown {
                let Some(e) = store.entries.get(&id) else {
                    continue;
                };
                if e.released {
                    continue;
                }
                if store.witness_of(id).is_some() {
                    unnamed_witness_bytes += bytes;
                } else {
                    unnamed_shown_no_witness += 1;
                    unnamed_shown_no_witness_bytes += bytes;
                    if store.has_other_overlapping(id, va, len) {
                        unnamed_overlaps_other += 1;
                        unnamed_overlaps_other_bytes += bytes;
                    }
                }
            }
        }
    }
    let (kept_n, kept_bytes, unmapped_n, unmapped_bytes) = {
        let released_ids: Vec<u64> = RELEASED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .copied()
            .collect();
        let mut k = (0u64, 0u64, 0u64, 0u64);
        let mut released_spans = Vec::with_capacity(CENSUS_CHUNK);
        for chunk in released_ids.chunks(CENSUS_CHUNK) {
            released_spans.clear();
            {
                let store = read_store();
                for &id in chunk {
                    let Some(e) = store.entries.get(&id).filter(|e| e.released) else {
                        continue;
                    };
                    if let Some((_, _, bytes)) = residency_judged(e) {
                        k.0 += 1;
                        k.1 += bytes;
                    }
                    let held = e.vk_image.as_ref().map_or(0, |i| i.held());
                    released_spans.push((e.va, e.live_reach().max(1), held));
                }
            }
            for &(va, reach, held) in &released_spans {
                if crate::um::shown_page_counts(va as usize, reach as usize).0 == 0 {
                    k.2 += 1;
                    k.3 += held;
                }
            }
        }
        k
    };
    slot_map::res_pass(|r| {
        r.released_named = kept_n;
        r.released_named_bytes = kept_bytes;
        r.kept_unmapped = unmapped_n;
        r.kept_unmapped_bytes = unmapped_bytes;
        r.held_named = g[0];
        r.held_named_bytes = g[1];
        r.held_unnamed = g[2];
        r.held_unnamed_bytes = g[3];
        r.outside_only = g[4];
        r.outside_only_bytes = g[5];
        r.finer_than_named = g[6];
        r.finer_than_named_bytes = g[7];
        r.finer_paged_held_bytes = finer_paged_held;
        r.finer_paged_unmapped_bytes = finer_paged_unmapped;
        r.unnamed_shown_no_witness = unnamed_shown_no_witness;
        r.unnamed_shown_no_witness_bytes = unnamed_shown_no_witness_bytes;
        r.unnamed_overlaps_other = unnamed_overlaps_other;
        r.unnamed_overlaps_other_bytes = unnamed_overlaps_other_bytes;
        r.unnamed_unmapped_bytes = unnamed_unmapped_bytes;
        r.unnamed_witness_bytes = unnamed_witness_bytes;
    });
    slot_map::queue_zeroed(zero);
    if !finer_trim_ids.is_empty() && slot_map::rules() {
        defer_trims(finer_trim_ids);
    }
    slot_map::res_pass(|r| r.full_ns_max = r.full_ns_max.max(started.elapsed().as_nanos() as u64));
}

pub(crate) fn residency_pass() {
    use crate::d3d12x::slot_map;
    let _passing = pengvin_probe::span!("textures: a residency pass");
    use std::sync::atomic::Ordering;
    struct Pass {
        last: Option<std::time::Instant>,
        zero: HashMap<u64, (std::time::Instant, u64, u64, u64)>,
    }
    static PASS: Mutex<Option<Pass>> = Mutex::new(None);
    service_trims();
    slot_map::refresh_budget();
    compact_pages_pass();
    let judged = residency_judged;
    let now = std::time::Instant::now();
    let mut pass = PASS.lock().unwrap_or_else(|e| e.into_inner());
    let p = pass.get_or_insert_with(|| Pass {
        last: None,
        zero: HashMap::new(),
    });
    if p.last
        .is_some_and(|t| now.duration_since(t) < std::time::Duration::from_millis(250))
    {
        return;
    }
    p.last = Some(now);
    let zeroed = slot_map::take_zeroed();
    {
        let store = read_store();
        for (va, image) in zeroed {
            let Some(ids) = store.at.get(&va) else {
                continue;
            };
            for &id in ids {
                if let Some(e) = store.entries.get(&id)
                    && let Some((i, ..)) = judged(e)
                    && i == image
                {
                    p.zero
                        .entry(id)
                        .or_insert((now, e.seq.load(Ordering::Relaxed), image, 0));
                }
            }
        }
    }
    const ZERO_CHECK_CHUNK: usize = 512;
    let ids: Vec<u64> = p.zero.keys().copied().collect();
    for chunk in ids.chunks(ZERO_CHECK_CHUNK) {
        let store = read_store();
        for &id in chunk {
            let Some(w) = p.zero.get_mut(&id) else {
                continue;
            };
            match store.entries.get(&id).and_then(|e| judged(e).map(|j| (e, j))) {
                Some((e, (image, _, bytes))) if image == w.2 => {
                    let seq = e.seq.load(Ordering::Relaxed);
                    if seq != w.1 {
                        *w = (now, seq, image, bytes);
                    }
                    w.3 = bytes;
                }
                _ => {
                    p.zero.remove(&id);
                }
            }
        }
    }
    let mut waiting: Vec<(u64, (std::time::Instant, u64, u64, u64))> =
        p.zero.iter().map(|(&id, &w)| (id, w)).collect();
    let released: BTreeSet<u64> = {
        let kept = RELEASED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        waiting
            .iter()
            .map(|w| w.0)
            .filter(|id| kept.contains(id))
            .collect()
    };
    waiting.sort_by_key(|w| w.1.0);
    let counts = slot_map::counts_of(&waiting.iter().map(|w| w.1.2).collect::<Vec<_>>());
    let mut over = slot_map::room_wanted();
    static REFUSED_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let refused = crate::vk::memory::space_refused();
    let pressure = REFUSED_SEEN.swap(refused, Ordering::Relaxed) != refused
        || crate::vk::memory::space_gauge().is_some_and(|(used, _, _)| used > SPACE_BUDGET);
    if pressure {
        over = u64::MAX;
    }
    let mut ripe = Vec::new();
    let mut ages = Vec::new();
    let mut make_dormant = Vec::new();
    let mut wake_dormant = Vec::new();
    for ((id, (since, seq, image, bytes)), count) in waiting.into_iter().zip(counts) {
        if count > 0 {
            p.zero.remove(&id);
            wake_dormant.push(id);
        } else if (over > 0 || bytes == 0 || released.contains(&id))
            && now.duration_since(since) >= slot_map::GRACE
            && ripe.len() < DEATHS_PER_PASS
        {
            p.zero.remove(&id);
            ripe.push((id, image, seq, since));
            ages.push(now.duration_since(since).as_millis() as u64);
            over = over.saturating_sub(bytes.max(1));
        } else if now.duration_since(since) >= slot_map::GRACE {
            make_dormant.push((id, seq));
        }
    }
    drop(pass);
    if !wake_dormant.is_empty() || !make_dormant.is_empty() {
        let mut requeue = Vec::new();
        for chunk in wake_dormant.chunks(ZERO_CHECK_CHUNK) {
            let store = read_store();
            for &id in chunk {
                if let Some(e) = store.entries.get(&id) {
                    e.dormant.store(false, Ordering::SeqCst);
                    if e.dormant_dirty.swap(false, Ordering::AcqRel)
                        && !e.evicted.load(Ordering::Acquire)
                    {
                        requeue.push(id);
                    }
                }
            }
        }
        for chunk in make_dormant.chunks(ZERO_CHECK_CHUNK) {
            let store = read_store();
            for &(id, seq) in chunk {
                if let Some(e) = store.entries.get(&id)
                    && !e.dormant.load(Ordering::Relaxed)
                    && e.seq.load(Ordering::Acquire) == seq
                {
                    e.dormant.store(true, Ordering::SeqCst);
                    if e.seq.load(Ordering::SeqCst) != seq {
                        e.dormant.store(false, Ordering::Release);
                        if e.dormant_dirty.swap(false, Ordering::AcqRel)
                            && !e.evicted.load(Ordering::Acquire)
                        {
                            requeue.push(id);
                        }
                    }
                }
            }
        }
        if !requeue.is_empty() {
            extend_dirty(requeue);
        }
    }
    let frame = crate::frame::current();
    retire_released(frame);
    let mut counted = [0u64; 6];
    let mut again = Vec::new();
    if !ripe.is_empty() {
        slot_map::drain_tables();
        for (id, image, seq, since) in ripe {
            let mut store = write_store();
            let Some(e) = store.entries.get(&id) else {
                continue;
            };
            let Some((i, paged, bytes)) = judged(e) else {
                continue;
            };
            if i != image {
                counted[4] += 1;
                continue;
            }
            let Some(vk) = e.vk_image.clone() else {
                continue;
            };
            let mut verdict = claim_entry(e, seq);
            if verdict == slot_map::Verdict::Behind {
                drop(store);
                slot_map::drain_tables();
                store = write_store();
                let Some(e) = store.entries.get(&id) else {
                    continue;
                };
                if judged(e).is_none_or(|(i2, ..)| i2 != image) {
                    counted[4] += 1;
                    continue;
                }
                verdict = claim_entry(e, seq);
            }
            let Some(e) = store.entries.get(&id) else {
                continue;
            };
            match verdict {
                slot_map::Verdict::Go => {}
                slot_map::Verdict::Named => continue,
                slot_map::Verdict::Recent => {
                    counted[4] += 1;
                    again.push((id, (since, seq, image, bytes)));
                    continue;
                }
                slot_map::Verdict::Unsure | slot_map::Verdict::Behind => {
                    again.push((id, (since, seq, image, bytes)));
                    continue;
                }
            }
            if e.released {
                store.retire_dead(
                    id,
                    frame,
                    "keep rule: released by the title, its last slot went",
                );
                slot_map::res_pass(|r| r.retired_on_last_slot += 1);
                continue;
            }
            if !paged {
                let bytes = store.retire_dead(id, frame, "slot residency: no slot names it");
                liveness::released_whole(bytes, false);
                counted[2] += 1;
                counted[3] += bytes;
                continue;
            }
            drop(vk);
            let held = store.husk(id, frame);
            counted[0] += 1;
            counted[1] += held;
        }
    }
    if !again.is_empty() {
        let mut pass = PASS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = pass.as_mut() {
            for (id, w) in again {
                p.zero.entry(id).or_insert(w);
            }
        }
    }
    let ns = now.elapsed().as_nanos() as u64;
    slot_map::res_pass(|r| {
        r.releases_paged += counted[0];
        r.releases_paged_bytes += counted[1];
        r.releases_whole += counted[2];
        r.releases_whole_bytes += counted[3];
        r.skipped_named_since += counted[4];
        r.pass_skipped_shown += counted[5];
        r.release_age_ms_sum += ages.iter().sum::<u64>();
        r.release_age_ms_max = r
            .release_age_ms_max
            .max(ages.iter().copied().max().unwrap_or(0));
        r.husks_pass += counted[0];
        r.pressure_passes += u64::from(pressure);
        r.passes += 1;
        r.pass_ns_max = r.pass_ns_max.max(ns);
    });
}

pub(crate) fn drawn(images: &[u64]) {
    if images.is_empty() {
        return;
    }
    let starts: std::collections::HashSet<u64> = images.iter().copied().collect();
    let store = read_store();
    for (&id, e) in &store.entries {
        if e.covered.load(std::sync::atomic::Ordering::Relaxed)
            && e.vk_image
                .as_ref()
                .and_then(|i| i.address())
                .is_some_and(|(at, _)| starts.contains(&at))
        {
            e.name(id);
        }
    }
}

pub(crate) fn settle_pending() {
    let list = if PENDING_RETILES_ANY.load(std::sync::atomic::Ordering::Acquire) {
        let mut pending = PENDING_RETILES.lock().unwrap_or_else(|e| e.into_inner());
        PENDING_RETILES_ANY.store(false, std::sync::atomic::Ordering::Release);
        std::mem::take(&mut *pending)
    } else {
        Vec::new()
    };
    if !list.is_empty() {
        notify_mapped_batch(&list);
    }
    if !crate::d3d12x::slot_map::rules() {
        release_dead();
    }
    if UNMAPPED_ANY.load(std::sync::atomic::Ordering::Acquire) {
        settle_unmapped();
    }
}

fn settle_unmapped() {
    let gone = {
        let mut unmapped = UNMAPPED.lock().unwrap_or_else(|e| e.into_inner());
        UNMAPPED_ANY.store(false, std::sync::atomic::Ordering::Release);
        std::mem::take(&mut *unmapped)
    };
    if gone.is_empty() {
        return;
    }
    let rules = super::slot_map::rules();
    let mut releases: Vec<(Release, u64)> = Vec::new();
    let (seen, whole_gone) = read_store().unmapped_hits(&gone, rules);
    if !whole_gone.is_empty() {
        let ids: Vec<u64> = whole_gone.into_iter().collect();
        write_store().note_unmapped(&ids, std::time::Instant::now());
    }
    if seen.is_empty() {
        return;
    }
    if rules {
        defer_trims(seen);
        return;
    }
    HIDDEN[0].fetch_add(seen.len() as u64, std::sync::atomic::Ordering::Relaxed);
    let mut store = write_store();
    for id in seen {
        let Some(e) = store.entries.get_mut(&id).filter(|e| !e.whole) else {
            continue;
        };
        let (level, Some(image)) = (e.resident(), e.vk_image.clone()) else {
            continue;
        };
        if let Some(ticket) = image.plan_release(level) {
            for mip in 0..level.min(e.shape.mips) {
                e.mark(mip, 0);
                for layer in 0..e.layers() {
                    e.set_retiled_whole(mip, layer, false);
                }
            }
            releases.push((
                Release(ReleaseJob {
                    image,
                    level,
                    ticket,
                    va: e.va,
                    evicted: false,
                    guarded_id: None,
                }),
                e.born,
            ));
        }
    }
    drop(store);
    HIDDEN[1].fetch_add(releases.len() as u64, std::sync::atomic::Ordering::Relaxed);
    for (release, born) in releases {
        sync::retire_since(release, born);
    }
}

#[derive(Default)]
struct Trims {
    waiting: std::collections::VecDeque<u64>,
    pending: BTreeSet<u64>,
}

fn trims() -> &'static Mutex<Trims> {
    static TRIMS: OnceLock<Mutex<Trims>> = OnceLock::new();
    TRIMS.get_or_init(Default::default)
}

fn defer_trims(ids: impl IntoIterator<Item = u64>) {
    let mut q = trims().lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        if q.pending.insert(id) {
            q.waiting.push_back(id);
        }
    }
}

fn service_trims() {
    let batch = {
        let mut q = trims().lock().unwrap_or_else(|e| e.into_inner());
        let n = q.waiting.len().min(512);
        let batch: Vec<_> = q.waiting.drain(..n).collect();
        for id in &batch {
            q.pending.remove(id);
        }
        batch
    };
    if batch.is_empty() {
        return;
    }
    super::slot_map::drain_tables();
    let mut later = Vec::new();
    let candidates = batch.len() as u64;
    let mut scheduled = 0;
    let mut skip_unmapped_zero = 0u64;
    let mut skip_floor_none = 0u64;
    let mut skip_floor_zero = 0u64;
    let mut skip_no_plan = 0u64;
    for id in batch {
        let mut store = write_store();
        let Some(e) = store.entries.get_mut(&id).filter(|e| !e.whole) else {
            continue;
        };
        let Some(image) = e.vk_image.clone().filter(|i| i.paged()) else {
            continue;
        };
        let judged = residency_judged(e).is_some();
        let unmapped = (0..e.shape.mips)
            .find(|&m| (0..e.layers()).any(|l| e.source_shown(m, l)))
            .unwrap_or(e.shape.mips);
        let mut floor_opt = super::slot_map::trim_floor(image.image);
        if floor_opt.is_none() {
            drop(store);
            super::slot_map::drain_tables();
            store = write_store();
            let Some(e) = store.entries.get_mut(&id).filter(|e| !e.whole) else {
                continue;
            };
            if e.vk_image.as_ref().is_none_or(|i| i.image != image.image) {
                continue;
            }
            floor_opt = super::slot_map::trim_floor(image.image);
        }
        let Some(e) = store.entries.get_mut(&id).filter(|e| !e.whole) else {
            continue;
        };
        let floor = match floor_opt {
            Some(f) => f,
            None => {
                skip_floor_none += 1;
                later.push(id);
                continue;
            }
        };
        let level = if judged && floor < e.shape.mips {
            floor
        } else {
            unmapped.min(floor)
        };
        if level < unmapped {
            later.push(id);
        }
        if level == 0 {
            if unmapped == 0 {
                skip_unmapped_zero += 1;
            } else {
                skip_floor_zero += 1;
            }
            continue;
        }
        let Some(ticket) = image.plan_release(level) else {
            skip_no_plan += 1;
            continue;
        };
        scheduled += 1;
        for mip in 0..level {
            for layer in 0..e.layers() {
                e.mark(mip, layer);
                e.set_retiled_whole(mip, layer, false);
            }
        }
        if judged && level < e.shape.mips && e.first < level {
            e.set_first(level);
        }
        let job = ReleaseJob {
            image,
            level,
            ticket,
            va: e.va,
            evicted: false,
            guarded_id: Some(id),
        };
        let born = e.born;
        drop(store);
        sync::retire_since(Release(job), born);
    }
    super::slot_map::res_pass(|r| {
        r.trim_candidates += candidates;
        r.trim_scheduled += scheduled;
        r.trim_skip_unmapped_zero += skip_unmapped_zero;
        r.trim_skip_floor_none += skip_floor_none;
        r.trim_skip_floor_zero += skip_floor_zero;
        r.trim_skip_no_plan += skip_no_plan;
    });
    defer_trims(later);
}

const COMPACT_WAVE_BYTES: u64 = 64 << 20;
const COMPACT_PIECE_WAVE_BYTES: u64 = 32 << 20;
const COMPACT_SUBMIT_BYTES: u64 = 16 << 20;
const COMPACT_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

struct CompactJob {
    id: u64,
    image: Arc<NativeImage>,
    retiles: u64,
    gpu_writes: u64,
    plan: crate::vk::image::RelocatePlan,
}

pub(crate) struct CompactDone {
    job: Option<CompactJob>,
    recorded: bool,
    submitted: bool,
}

impl CompactDone {
    pub(crate) fn mark_submitted(&mut self) {
        if self.recorded {
            self.submitted = true;
        }
    }
}

struct RetiredCompactRuns(Vec<crate::vk::memory::Allocation>);

impl Drop for RetiredCompactRuns {
    fn drop(&mut self) {
        let runs = std::mem::take(&mut self.0);
        crate::vk::memory::retire_zero(runs);
        let left = COMPACT_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::Release) - 1;
        crate::vk::memory::set_compact_in_flight(left as u64);
    }
}

impl Drop for CompactDone {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            if self.submitted {
                let (lock, bell) = compact_worker();
                lock.lock().unwrap_or_else(|e| e.into_inner()).push(job);
                bell.notify_one();
            } else {
                COMPACT_WAVE_ABORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                crate::vk::memory::note_compact_abort(crate::vk::memory::CompactAbort::NotSubmitted);
                let left = COMPACT_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::Release) - 1;
                crate::vk::memory::set_compact_in_flight(left as u64);
            }
        }
    }
}

static COMPACT_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static COMPACT_WAVE_ABORTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static COMPACT_WAVE_INVALID_ABORTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static COMPACT_READY_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static COMPACT_READY: Mutex<std::collections::VecDeque<CompactJob>> =
    Mutex::new(std::collections::VecDeque::new());

type CompactWorkerQueue = (Mutex<Vec<CompactJob>>, pengvin_probe::Condvar);

fn compact_snapshot(e: &TrackedTexture) -> Option<(u64, u64)> {
    use std::sync::atomic::Ordering;
    if e.whole
        || e.queued()
        || e.desc.flags & 0x7 != 0
        || e.stored.load(Ordering::Relaxed)
        || e.evicted.load(Ordering::Relaxed)
    {
        return None;
    }
    let gpu_writes = e.gpu_writes.load(Ordering::Acquire);
    if e.gpu_write_pending.load(Ordering::Acquire) != 0 {
        return None;
    }
    Some((e.retiles, gpu_writes))
}

fn compact_still_valid(e: &TrackedTexture, retiles: u64, gpu_writes: u64) -> bool {
    compact_snapshot(e) == Some((retiles, gpu_writes))
}

fn compact_worker() -> &'static CompactWorkerQueue {
    static QUEUE: OnceLock<CompactWorkerQueue> = OnceLock::new();
    static THREAD: OnceLock<()> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| (Mutex::new(Vec::new()), pengvin_probe::Condvar::new()));
    THREAD.get_or_init(|| {
        let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "image compact", 0, move || {
            crate::topology::pin_background_worker();
            let (lock, bell) = queue;
            loop {
                let batch = {
                    let mut waiting = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while waiting.is_empty() {
                        waiting = bell.wait(waiting).unwrap_or_else(|e| e.into_inner());
                    }
                    std::mem::take(&mut *waiting)
                };
                for mut job in batch {
                    let total = job.plan.total_bytes();
                    if !job.plan.unmap_scratch() {
                        COMPACT_WAVE_ABORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        crate::vk::memory::note_compact_abort(crate::vk::memory::CompactAbort::Unmap);
                        let left = COMPACT_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::Release) - 1;
                        crate::vk::memory::set_compact_in_flight(left as u64);
                        continue;
                    }
                    // Strict lock order: `STORE` (write) -> `paged.held()` -> `um.state()`.
                    let (valid, committed) = {
                        let store = write_store();
                        let valid = store.entries.get(&job.id).is_some_and(|e| {
                            e.vk_image
                                .as_ref()
                                .is_some_and(|i| Arc::ptr_eq(i, &job.image))
                                && compact_still_valid(e, job.retiles, job.gpu_writes)
                        });
                        let committed = if valid {
                            job.image.commit_relocate(&mut job.plan)
                        } else {
                            None
                        };
                        (valid, committed)
                    };
                    drop(job);
                    match committed {
                        Some(old_runs) => {
                            crate::vk::memory::note_compact_moved(total);
                            sync::retire_after_active_submits(RetiredCompactRuns(old_runs));
                        }
                        None => {
                            COMPACT_WAVE_ABORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            COMPACT_WAVE_INVALID_ABORTS
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            crate::vk::memory::note_compact_abort(if valid {
                                crate::vk::memory::CompactAbort::Commit
                            } else {
                                crate::vk::memory::CompactAbort::Invalidated
                            });
                            let left = COMPACT_IN_FLIGHT
                                .fetch_sub(1, std::sync::atomic::Ordering::Release)
                                - 1;
                            crate::vk::memory::set_compact_in_flight(left as u64);
                        }
                    }
                }
            }
        });
        if let Err(why) = spawned {
            tracing::warn!(%why, "no image compact thread; paged block compaction disabled");
        }
    });
    queue
}

fn compact_pages_pass() {
    use std::sync::atomic::Ordering;
    let _passing = pengvin_probe::span!("textures: a page compaction pass");
    struct State {
        active: Option<crate::vk::memory::DrainTarget>,
        last: Option<std::time::Instant>,
    }
    static STATE: Mutex<State> = Mutex::new(State {
        active: None,
        last: None,
    });
    if COMPACT_IN_FLIGHT.load(Ordering::Acquire) != 0 {
        crate::vk::memory::note_compact_skip_in_flight();
        return;
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(done) = st.active.take() {
        let had_aborts = COMPACT_WAVE_ABORTS.swap(0, Ordering::AcqRel) > 0;
        let had_invalid_aborts = COMPACT_WAVE_INVALID_ABORTS.swap(0, Ordering::AcqRel) > 0;
        crate::vk::memory::finish_drain_target(&done, had_aborts, had_invalid_aborts);
    }
    let now = std::time::Instant::now();
    if st.last.is_some_and(|t| now.duration_since(t) < COMPACT_EVERY) {
        return;
    }
    let Some(target) =
        crate::vk::memory::pick_drain_target(COMPACT_WAVE_BYTES, COMPACT_PIECE_WAVE_BYTES)
    else {
        return;
    };
    st.last = Some(now);
    COMPACT_WAVE_ABORTS.store(0, Ordering::Release);
    COMPACT_WAVE_INVALID_ABORTS.store(0, Ordering::Release);
    const COMPACT_SCAN_CHUNK: usize = 256;
    let mut candidates: Vec<(u64, Arc<NativeImage>, u64, u64)> = Vec::new();
    visit_entries_chunked(COMPACT_SCAN_CHUNK, |id, e| {
        let Some(image) = e.vk_image.as_ref().filter(|i| i.paged()) else {
            return;
        };
        if !image.has_runs_in(&target) {
            return;
        }
        let Some((retiles, gpu_writes)) = compact_snapshot(e) else {
            crate::vk::memory::note_compact_unmovable(image.held());
            return;
        };
        candidates.push((id, Arc::clone(image), retiles, gpu_writes));
    });
    let mut prepared = Vec::new();
    let mut prep_failed = false;
    for (id, image, retiles, gpu_writes) in candidates {
        if let Some(plan) = image.prepare_relocate(&target) {
            prepared.push(CompactJob {
                id,
                image,
                retiles,
                gpu_writes,
                plan,
            });
        } else {
            prep_failed = true;
            crate::vk::memory::note_compact_prep_fail();
        }
    }
    if prepared.is_empty() {
        crate::vk::memory::note_compact_skip_no_prepared();
        crate::vk::memory::finish_drain_target(&target, prep_failed, false);
        return;
    }
    let count = prepared.len();
    let in_flight = COMPACT_IN_FLIGHT.fetch_add(count, Ordering::AcqRel) + count;
    crate::vk::memory::set_compact_in_flight(in_flight as u64);
    {
        let mut q = COMPACT_READY.lock().unwrap_or_else(|e| e.into_inner());
        q.extend(prepared);
        COMPACT_READY_COUNT.store(q.len(), Ordering::Release);
    }
    st.active = Some(target);
}

pub(crate) fn take_compactions() -> Vec<CompactDone> {
    use std::sync::atomic::Ordering;
    if COMPACT_READY_COUNT.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut q = COMPACT_READY.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    let mut bytes = 0u64;
    while let Some(front) = q.front() {
        let sz = front.plan.total_bytes();
        if !out.is_empty() && bytes + sz > COMPACT_SUBMIT_BYTES {
            break;
        }
        let job = q.pop_front().unwrap();
        bytes += sz;
        out.push(CompactDone {
            job: Some(job),
            recorded: false,
            submitted: false,
        });
    }
    COMPACT_READY_COUNT.store(q.len(), Ordering::Release);
    out
}

pub(crate) fn record_compactions(cmd: VkCommandBuffer, jobs: &mut [CompactDone]) {
    let Some(vk) = backend::get() else {
        return;
    };
    let mut any = false;
    for done in jobs.iter_mut() {
        let Some(job) = done.job.as_ref() else {
            continue;
        };
        let resolved: Option<Vec<(u64, u64, backend::VkBufferCopy)>> = job
            .plan
            .copies()
            .iter()
            .map(|&(src_va, dst_va, size)| {
                let (src_buf, src_offset) = crate::um::identity_buffer_at(src_va, size)?;
                let (dst_buf, dst_offset) = crate::um::identity_buffer_at(dst_va, size)?;
                Some((
                    src_buf,
                    dst_buf,
                    backend::VkBufferCopy {
                        src_offset,
                        dst_offset,
                        size,
                    },
                ))
            })
            .collect();
        let Some(copies) = resolved else {
            continue;
        };
        for (src_buf, dst_buf, region) in copies {
            unsafe { (vk.fns.cmd_copy_buffer)(cmd, src_buf, dst_buf, 1, &region) };
        }
        done.recorded = true;
        any = true;
    }
    if any {
        let mem = crate::d3d12x::backend::VkMemoryBarrier2 {
            s_type: crate::d3d12x::backend::VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
            p_next: std::ptr::null(),
            src_stage_mask: crate::vk::ffi::VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            src_access_mask: crate::vk::ffi::VK_ACCESS_2_TRANSFER_WRITE_BIT,
            dst_stage_mask: crate::vk::ffi::VK_PIPELINE_STAGE_2_HOST_BIT
                | crate::vk::ffi::VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            dst_access_mask: crate::vk::ffi::VK_ACCESS_2_HOST_READ_BIT
                | crate::d3d12x::backend::VK_ACCESS_2_MEMORY_READ_BIT
                | crate::d3d12x::backend::VK_ACCESS_2_MEMORY_WRITE_BIT,
        };
        let dep = crate::d3d12x::backend::VkDependencyInfo {
            s_type: crate::d3d12x::backend::VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            p_next: std::ptr::null(),
            dependency_flags: 0,
            memory_barrier_count: 1,
            p_memory_barriers: &mem,
            buffer_memory_barrier_count: 0,
            p_buffer_memory_barriers: std::ptr::null(),
            image_memory_barrier_count: 0,
            p_image_memory_barriers: std::ptr::null(),
        };
        unsafe { (vk.fns.cmd_pipeline_barrier2)(cmd, &dep) };
    }
}

struct Release(ReleaseJob);

fn husk_emptied(va: u64, image: &Arc<NativeImage>) {
    use crate::d3d12x::slot_map;
    if !slot_map::rules() {
        return;
    }
    let mut store = write_store();
    let found = store.at.get(&va).and_then(|ids| {
        ids.iter().copied().find(|id| {
            store
                .entries
                .get(id)
                .and_then(|e| e.vk_image.as_ref())
                .is_some_and(|i| Arc::ptr_eq(i, image))
        })
    });
    let Some(id) = found else {
        return;
    };
    let e = &store.entries[&id];
    if e.owners != 0 || !e.from_memory() || e.desc.flags & 0x4 != 0 || e.whole || image.held() != 0
    {
        return;
    }
    let seq = e.seq.load(std::sync::atomic::Ordering::Relaxed);
    if claim_entry(e, seq) != slot_map::Verdict::Go {
        return;
    }
    if e.released {
        store.retire_dead(
            id,
            crate::frame::current(),
            "keep rule: released by the title, its last slot went",
        );
        slot_map::res_pass(|r| r.retired_on_last_slot += 1);
        return;
    }
    store.husk(id, crate::frame::current());
    slot_map::res_pass(|r| r.husks_other += 1);
}

#[derive(Clone)]
struct ReleaseJob {
    image: Arc<NativeImage>,
    level: u32,
    ticket: u64,
    va: u64,
    evicted: bool,
    guarded_id: Option<u64>,
}

impl ReleaseJob {
    fn finish(self) {
        let result = if let Some(id) = self.guarded_id {
            if super::slot_map::trim_floor(self.image.image).is_none() {
                super::slot_map::drain_tables();
            }
            let result = self.image.release_if(self.level, self.ticket, || {
                super::slot_map::trim_floor(self.image.image).is_some_and(|f| f >= self.level)
            });
            if result.is_none() {
                defer_trims([id]);
            }
            result
        } else {
            self.image.release(self.level, self.ticket)
        };
        if result.is_some() && self.image.paged() && self.image.held() == 0 {
            husk_emptied(self.va, &self.image);
        }
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        let (lock, bell) = let_go();
        lock.lock().unwrap_or_else(|e| e.into_inner()).push(self.0.clone());
        bell.notify_one();
    }
}

type LetGo = (Mutex<Vec<ReleaseJob>>, pengvin_probe::Condvar);

fn let_go() -> &'static LetGo {
    static QUEUE: OnceLock<LetGo> = OnceLock::new();
    static THREAD: OnceLock<()> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| (Mutex::new(Vec::new()), pengvin_probe::Condvar::new()));
    THREAD.get_or_init(|| {
        let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "image levels", 0, move || {
            crate::topology::pin_background_worker();
            let (lock, bell) = queue;
            loop {
                let mut waiting = lock.lock().unwrap_or_else(|e| e.into_inner());
                while waiting.is_empty() {
                    waiting = bell.wait(waiting).unwrap_or_else(|e| e.into_inner());
                }
                let batch = std::mem::take(&mut *waiting);
                drop(waiting);
                for job in batch {
                    job.finish();
                }
            }
        });
        if let Err(why) = spawned {
            tracing::warn!(%why, "no thread to let image levels go: images keep the levels the title hides");
        }
    });
    queue
}

pub(crate) fn notify_unmapped(at: u64, len: u64) {
    if len != 0 {
        let mut unmapped = UNMAPPED.lock().unwrap_or_else(|e| e.into_inner());
        unmapped.push((at, len));
        UNMAPPED_ANY.store(true, std::sync::atomic::Ordering::Release);
    }
}

static HIDDEN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) fn hidden_under_images() -> [u64; 2] {
    std::array::from_fn(|k| HIDDEN[k].load(std::sync::atomic::Ordering::Relaxed))
}

pub fn held(at: u64, len: u64) -> bool {
    !read_store().overlapping(at, len).is_empty()
}

pub fn held_bytes(at: u64, len: u64) -> u64 {
    let store = read_store();
    let images: Vec<(u64, u64)> = store
        .overlapping(at, len)
        .iter()
        .filter_map(|id| store.entries.get(id))
        .map(|e| (e.va, e.size))
        .collect();
    drop(store);
    clipped_union(&images, at, len)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeldState {
    Gone,
    Evicted,
    Dormant,
    Live,
}

impl HeldState {
    pub fn text(self) -> &'static str {
        match self {
            HeldState::Gone => "gone",
            HeldState::Evicted => "evicted",
            HeldState::Dormant => "dormant",
            HeldState::Live => "live",
        }
    }
}

pub fn held_state(at: u64, len: u64) -> HeldState {
    use std::sync::atomic::Ordering;
    let store = read_store();
    store
        .overlapping(at, len)
        .iter()
        .filter_map(|id| store.entries.get(id))
        .map(|e| {
            if e.vk_image.is_none() || e.evicted.load(Ordering::Relaxed) || e.covered.load(Ordering::Relaxed) {
                HeldState::Evicted
            } else if e.dormant.load(Ordering::Acquire) {
                HeldState::Dormant
            } else {
                HeldState::Live
            }
        })
        .max()
        .unwrap_or(HeldState::Gone)
}

fn clipped_union(spans: &[(u64, u64)], at: u64, len: u64) -> u64 {
    let end = at.saturating_add(len);
    let mut clipped: Vec<(u64, u64)> = spans
        .iter()
        .map(|&(va, size)| (va.max(at), va.saturating_add(size).min(end)))
        .collect();
    clipped.sort_unstable();
    let (mut total, mut reached) = (0, 0);
    for &(lo, hi) in &clipped {
        let lo = lo.max(reached);
        if hi > lo {
            total += hi - lo;
            reached = hi;
        }
    }
    total
}

static REFUSED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn refused(k: usize, at: usize, len: usize, why: &dyn std::fmt::Display) {
    let times = REFUSED[k].fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if !times.is_power_of_two() {
        return;
    }
    let at = format_args!("{at:#x}");
    match k {
        0 => tracing::warn!(%at, len, %why, times, "a read of title memory that is not readable: refused"),
        1 => tracing::warn!(%at, len, %why, times, "a write into title memory that is not mapped writable: refused"),
        _ => tracing::warn!(%at, len, times, "a write into memory the table does not hold, outside the title's space: written unpinned"),
    }
}

pub fn read(at: u64, dst: &mut [u8]) -> bool {
    if dst.is_empty() || at == 0 {
        return true;
    }
    match pengvin_linux::mem::read(at as usize, dst) {
        Ok(()) => true,
        Err(why) => {
            refused(0, at as usize, dst.len(), &why);
            false
        }
    }
}

pub fn write(at: u64, src: &[u8]) -> bool {
    use pengvin_linux::mem::{Access, Refused, SPACE, pin};
    if src.is_empty() || at == 0 {
        return true;
    }
    let to = at as usize;
    let pinned = match pin(to, src.len(), Access::ReadWrite) {
        Ok(pinned) => Some(pinned),
        Err(Refused::NotReserved) if to.saturating_add(src.len()) <= SPACE.start || to >= SPACE.end => {
            refused(2, to, src.len(), &Refused::NotReserved);
            None
        }
        Err(why) => {
            refused(1, to, src.len(), &why);
            return false;
        }
    };
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr(), to as *mut u8, src.len());
    }
    drop(pinned);
    notify_mapped(at, src.len() as u64);
    true
}

pub fn rewritten(at: u64, len: u64) -> [u64; 2] {
    notify_mapped(at, len)
}

pub fn stamp() -> u64 {
    liveness::next_seq()
}

pub fn in_sync(at: u64, len: u64, since: u64) -> bool {
    if len == 0 {
        return true;
    }
    if PENDING_RETILES_ANY.load(std::sync::atomic::Ordering::Acquire) || notices_held_now() {
        return false;
    }
    let store = read_store();
    store.overlapping(at, len).into_iter().all(|id| {
        store.entries.get(&id).is_some_and(|e| e.in_sync_since(at, len, since, e.vk_image.is_some()))
    })
}

pub fn landed_unchanged(at: u64, len: u64) {
    if len == 0 {
        return;
    }
    let seq = liveness::next_seq();
    let store = read_store();
    for id in store.overlapping(at, len) {
        if let Some(e) = store.entries.get(&id) {
            e.told_rewritten(at, len, seq);
        }
    }
}

pub fn page_landed(number: u64, shown: &[(usize, usize)]) -> [u64; 2] {
    let mut guard = PAGE_OWNERS.lock().unwrap_or_else(|e| e.into_inner());
    let owners = guard.get_or_insert_with(HashMap::new);
    let mut counts = [0, 0];
    for &(at, len) in shown {
        let va = at as u64;
        owners.insert(number, va);
        let [marked, queued] = notify_mapped(va, len.max(PAGE as usize) as u64);
        counts[0] += marked;
        counts[1] += queued;
    }
    counts
}

pub fn pages_mapped(pages: &[(u64, u64)]) {
    for &(va, _page_num) in pages {
        notify_mapped(va, PAGE);
    }
}

pub fn pages_mapped_later(pages: &[(u64, u64)]) {
    let seq = liveness::next_seq();
    let notices: Vec<(u64, u64, u64)> = pages
        .iter()
        .map(|&(va, _page_num)| {
            (va, PAGE, seq)
        })
        .collect();
    let held = HELD_NOTICES.with(|h| match h.borrow_mut().as_mut() {
        Some(held) => {
            held.extend_from_slice(&notices);
            NOTICES_HELD_NOW.fetch_add(notices.len() as u64, std::sync::atomic::Ordering::Relaxed);
            true
        }
        None => false,
    });
    if !held {
        extend_pending_retiles(notices);
    }
}

thread_local! {
    static HELD_NOTICES: std::cell::RefCell<Option<Vec<(u64, u64, u64)>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct HeldNotices(Vec<(u64, u64, u64)>);

impl HeldNotices {
    pub(crate) fn publish(self) {}
}

impl Drop for HeldNotices {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            NOTICES_HELD_NOW.fetch_sub(self.0.len() as u64, std::sync::atomic::Ordering::Relaxed);
            extend_pending_retiles(self.0.drain(..));
        }
    }
}

pub(crate) fn notices_held_now() -> bool {
    NOTICES_HELD_NOW.load(std::sync::atomic::Ordering::Relaxed) != 0
}

static NOTICES_HELD_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FLUSHES_BEFORE_REVEAL: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn note_flush_before_reveal() {
    use std::sync::atomic::Ordering;
    let held = NOTICES_HELD_NOW.load(Ordering::Relaxed);
    if held == 0 {
        return;
    }
    let flushes = FLUSHES_BEFORE_REVEAL[0].fetch_add(1, Ordering::Relaxed) + 1;
    let notices = FLUSHES_BEFORE_REVEAL[1].fetch_add(held, Ordering::Relaxed) + held;
    if flushes.is_power_of_two() {
        tracing::info!(
            flushes,
            notices,
            held_now = held,
            frame = crate::frame::current(),
            "page-mapping copies: flushes that ran while a copy's page notices waited for its reveal, and the notices waiting then (before #755 P39b these flushes took them and retiled from sources the card read as zero)"
        );
    }
}

pub(crate) fn hold_notices<T>(f: impl FnOnce() -> T) -> (T, HeldNotices) {
    struct Restore(Option<Vec<(u64, u64, u64)>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let left = HELD_NOTICES.with(|h| std::mem::replace(&mut *h.borrow_mut(), self.0.take()));
            drop(left.map(HeldNotices));
        }
    }
    let restore = Restore(HELD_NOTICES.with(|h| h.borrow_mut().replace(Vec::new())));
    let out = f();
    let held = HELD_NOTICES.with(|h| h.borrow_mut().take()).unwrap_or_default();
    drop(restore);
    (out, HeldNotices(held))
}

pub(crate) mod liveness {
    use pengvin_probe::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{TrackedTexture, read_store};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    pub(super) fn next_seq() -> u64 {
        SEQ.fetch_add(1, Ordering::Relaxed)
    }

    const EVICTIONS_NEWEST: usize = 0;
    const EVICTIONS_NEWEST_BYTES: usize = 1;
    const EVICTIONS_OLDER: usize = 2;
    const EVICTIONS_OLDER_BYTES: usize = 3;
    const COMEBACKS_SAME: usize = 4;
    const COMEBACKS_SAME_NEWEST: usize = 5;
    const COMEBACKS_REWRITTEN: usize = 6;
    const BLACK_SUM: usize = 7;
    const BLACK_MAX: usize = 8;
    const RENAMED_REWRITTEN: usize = 9;
    const RENAMED_SAME: usize = 10;
    const RENAMED_REWRITTEN_ENTRIES: usize = 11;
    const RENAMED_SAME_ENTRIES: usize = 12;
    const CLASSIFY_NS: usize = 13;
    pub(super) const DEATHS: usize = 14;
    pub(super) const FOUND_LIVE: usize = 15;
    pub(super) const WHOLE_DEAD: usize = 16;
    pub(super) const WHOLE_DEAD_BYTES: usize = 17;
    pub(super) const UNMAPPED_DEAD: usize = 18;
    pub(super) const UNMAPPED_DEAD_BYTES: usize = 19;
    pub(super) const WHOLE_BACK: usize = 20;
    pub(super) const WHOLE_BACK_FRAMES: usize = 21;
    pub(super) const REL_DEATHS: usize = 22;
    pub(super) const REL_BACK_SAME: usize = REL_DEATHS + super::RELATIONS;
    pub(super) const REL_WHOLE_BACK: usize = REL_BACK_SAME + super::RELATIONS;
    const COUNTS: usize = REL_WHOLE_BACK + super::RELATIONS;

    static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

    pub(crate) fn counts() -> [u64; COUNTS] {
        std::array::from_fn(|k| COUNT[k].load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn releases() -> (u64, u64, u64) {
        let k = counts();
        (
            k[EVICTIONS_NEWEST_BYTES] + k[EVICTIONS_OLDER_BYTES],
            k[COMEBACKS_REWRITTEN],
            k[COMEBACKS_SAME],
        )
    }

    pub(super) fn classify_took(took: std::time::Duration) {
        COUNT[CLASSIFY_NS].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    }

    fn by_relation(base: usize, rel: u8) {
        if usize::from(rel) < super::RELATIONS {
            COUNT[base + usize::from(rel)].fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn died(rel: u8) {
        COUNT[DEATHS].fetch_add(1, Ordering::Relaxed);
        by_relation(REL_DEATHS, rel);
    }

    pub(super) fn found_live() {
        COUNT[FOUND_LIVE].fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn released_whole(bytes: u64, unmapped: bool) {
        let (n, b) = if unmapped {
            (UNMAPPED_DEAD, UNMAPPED_DEAD_BYTES)
        } else {
            (WHOLE_DEAD, WHOLE_DEAD_BYTES)
        };
        COUNT[n].fetch_add(1, Ordering::Relaxed);
        COUNT[b].fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn whole_back(frames: u64, rel: u8) {
        COUNT[WHOLE_BACK].fetch_add(1, Ordering::Relaxed);
        COUNT[WHOLE_BACK_FRAMES].fetch_add(frames, Ordering::Relaxed);
        by_relation(REL_WHOLE_BACK, rel);
    }

    pub(super) fn evicted(e: &mut TrackedTexture, frame: u64, newest: bool, bytes: u64) {
        e.evicted_in = frame;
        e.evicted_newest = newest;
        e.evicted_bytes = bytes;
        *e.told_since_evicted.get_mut() = false;
        let (n, b) = if newest {
            (EVICTIONS_NEWEST, EVICTIONS_NEWEST_BYTES)
        } else {
            (EVICTIONS_OLDER, EVICTIONS_OLDER_BYTES)
        };
        COUNT[n].fetch_add(1, Ordering::Relaxed);
        COUNT[b].fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn came_back(e: &TrackedTexture, frame: u64) {
        if e.told_since_evicted.load(Ordering::Relaxed) {
            COUNT[COMEBACKS_REWRITTEN].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let black = frame.saturating_sub(e.evicted_in);
        COUNT[COMEBACKS_SAME].fetch_add(1, Ordering::Relaxed);
        COUNT[BLACK_SUM].fetch_add(black, Ordering::Relaxed);
        COUNT[BLACK_MAX].fetch_max(black, Ordering::Relaxed);
        if e.evicted_newest {
            COUNT[COMEBACKS_SAME_NEWEST].fetch_add(1, Ordering::Relaxed);
        }
        by_relation(REL_BACK_SAME, e.died_rel);
    }

    pub(super) fn renamed_after_cover(e: &TrackedTexture) {
        let rewritten = e.told_since_covered.load(Ordering::Relaxed);
        let (all, entries, bit) = if rewritten {
            (RENAMED_REWRITTEN, RENAMED_REWRITTEN_ENTRIES, 2u8)
        } else {
            (RENAMED_SAME, RENAMED_SAME_ENTRIES, 1u8)
        };
        COUNT[all].fetch_add(1, Ordering::Relaxed);
        if e.cover_named.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
            COUNT[entries].fetch_add(1, Ordering::Relaxed);
        }
    }

    const CHUNK: usize = 4096;

    pub(super) fn latest_over(spans: &[(u64, u64, u64)]) -> Vec<(u64, usize)> {
        let n = spans.len();
        let mut by_start: Vec<usize> = (0..n).collect();
        by_start.sort_unstable_by_key(|&i| spans[i].0);
        let starts: Vec<u64> = by_start.iter().map(|&i| spans[i].0).collect();
        let mut ends: Vec<u64> = spans.iter().map(|s| s.1).collect();
        ends.sort_unstable();
        ends.dedup();
        let m = ends.len();
        let mut tree = vec![(0u64, 0usize); m + 1];
        let mut asks: Vec<(usize, usize)> = (0..n)
            .map(|i| (starts.partition_point(|&s| s < spans[i].1), i))
            .collect();
        asks.sort_unstable();
        let mut out = vec![(0u64, 0usize); n];
        let mut put = 0;
        for (before, i) in asks {
            while put < before {
                let j = by_start[put];
                let (_, end, seq) = spans[j];
                let mut k = m - ends.partition_point(|&e| e < end);
                while k <= m {
                    tree[k] = tree[k].max((seq, j));
                    k += k.isolate_lowest_one();
                }
                put += 1;
            }
            let mut k = m - ends.partition_point(|&e| e <= spans[i].0);
            let mut latest = (0, i);
            while k > 0 {
                latest = latest.max(tree[k]);
                k -= k.isolate_lowest_one();
            }
            out[i] = latest;
        }
        out
    }

    pub(super) fn newest_of(spans: &[(u64, u64, u64)]) -> Vec<bool> {
        latest_over(spans)
            .iter()
            .zip(spans)
            .map(|(&(latest, _), s)| latest <= s.2)
            .collect()
    }

    #[allow(clippy::type_complexity)]
    fn snapshot<T>(
        keyed: bool,
        pick: impl Fn(u64, &TrackedTexture) -> Option<T>,
    ) -> (
        Vec<(u64, u64, u64)>,
        Vec<u64>,
        Vec<u64>,
        Vec<(usize, T)>,
        f64,
    ) {
        let ids: Vec<u64> = read_store().entries.keys().copied().collect();
        let mut spans = Vec::with_capacity(ids.len());
        let mut kept = Vec::with_capacity(ids.len());
        let mut keys = Vec::with_capacity(if keyed { ids.len() } else { 0 });
        let mut picked = Vec::new();
        let mut hold_ms: f64 = 0.0;
        for chunk in ids.chunks(CHUNK) {
            let held = std::time::Instant::now();
            let store = read_store();
            for id in chunk {
                let Some(e) = store.entries.get(id) else {
                    continue;
                };
                if let Some(v) = pick(*id, e) {
                    picked.push((spans.len(), v));
                }
                spans.push((
                    e.va,
                    e.va.saturating_add(e.live_reach().max(1)),
                    e.seq.load(Ordering::Relaxed),
                ));
                kept.push(*id);
                if keyed {
                    keys.push(super::layout_key(e));
                }
            }
            drop(store);
            hold_ms = hold_ms.max(held.elapsed().as_secs_f64() * 1e3);
        }
        (spans, kept, keys, picked, hold_ms)
    }

    #[derive(Clone, Copy, Default)]
    pub(crate) struct Sweep {
        pub sweeps: u64,
        pub entries: u64,
        pub live: u64,
        pub live_bytes: u64,
        pub waiting: u64,
        pub waiting_bytes: u64,
        pub kept: u64,
        pub kept_bytes: u64,
        pub kept_newest: u64,
        pub narrowed: u64,
        pub narrowed_bytes: u64,
        pub ms: f64,
        pub hold_ms: f64,
    }

    static SWEEP: Mutex<Sweep> = Mutex::new(Sweep {
        sweeps: 0,
        entries: 0,
        live: 0,
        live_bytes: 0,
        waiting: 0,
        waiting_bytes: 0,
        kept: 0,
        kept_bytes: 0,
        kept_newest: 0,
        narrowed: 0,
        narrowed_bytes: 0,
        ms: 0.0,
        hold_ms: 0.0,
    });
    static CANDIDATES: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

    pub(crate) fn sweep_last() -> Sweep {
        *SWEEP.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn take_candidates(n: usize) -> Vec<(u64, u64)> {
        let mut c = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
        let from = c.len().saturating_sub(n);
        c.split_off(from)
    }

    const SWEEP_EVERY_MS: u64 = 1000;

    pub(super) fn tick() {
        static START: std::sync::LazyLock<std::time::Instant> =
            std::sync::LazyLock::new(std::time::Instant::now);
        static LAST: AtomicU64 = AtomicU64::new(0);
        static SWEEPER: std::sync::OnceLock<Option<crate::d3d12x::accounts::Aside<()>>> =
            std::sync::OnceLock::new();
        static ENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let now = START.elapsed().as_millis() as u64 + SWEEP_EVERY_MS;
        let last = LAST.load(Ordering::Relaxed);
        if now < last + SWEEP_EVERY_MS
            || LAST
                .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let Some(sweeper) = SWEEPER
            .get_or_init(|| crate::d3d12x::accounts::Aside::new("texture deaths", |()| sweep()))
        else {
            return;
        };
        if let crate::d3d12x::accounts::Given::Gone(()) = sweeper.give(()) {
            if !ENDED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "texture deaths: the sweep's thread ended (its work panicked), so no texture is found dead any more"
                );
            }
        }
    }

    struct Look {
        narrowed: u64,
        rewritten: u64,
        mortal: bool,
        marked: bool,
        evicted: bool,
        bytes: u64,
    }

    pub(super) fn sweep() {
        let _sweeping = pengvin_probe::span!("textures: a sweep");
        let started = std::time::Instant::now();
        let (spans, ids, keys, picked, hold_ms) = snapshot(true, |_, e| {
            (e.owners == 0 && e.from_memory()).then(|| Look {
                narrowed: e.reach.saturating_sub(e.live_reach()),
                rewritten: e.rewritten_seq.load(Ordering::Relaxed),
                mortal: e.mortal(),
                marked: e.covered.load(Ordering::Relaxed),
                evicted: e.evicted.load(Ordering::Relaxed),
                bytes: e
                    .vk_image
                    .as_ref()
                    .filter(|i| i.owns_memory())
                    .map_or(0, |i| i.held()),
            })
        });
        let (mut s, mut candidates, exact) = judge(&spans, &ids, &keys, picked);
        for chunk in exact.chunks(256) {
            let store = read_store();
            for &(id, bytes) in chunk {
                if let Some(witness) = store.witness_of(id) {
                    candidates.push((id, witness));
                    s.waiting += 1;
                    s.waiting_bytes += bytes;
                } else if bytes != 0 {
                    s.live += 1;
                    s.live_bytes += bytes;
                }
            }
        }
        s.hold_ms = hold_ms;
        s.ms = started.elapsed().as_secs_f64() * 1e3;
        *CANDIDATES.lock().unwrap_or_else(|e| e.into_inner()) = candidates;
        let mut last = SWEEP.lock().unwrap_or_else(|e| e.into_inner());
        s.sweeps = last.sweeps + 1;
        *last = s;
    }

    #[allow(clippy::type_complexity)]
    fn judge(
        spans: &[(u64, u64, u64)],
        ids: &[u64],
        keys: &[u64],
        picked: Vec<(usize, Look)>,
    ) -> (Sweep, Vec<(u64, u64)>, Vec<(u64, u64)>) {
        let latest = latest_over(spans);
        let mut s = Sweep {
            entries: spans.len() as u64,
            ..Sweep::default()
        };
        let mut candidates = Vec::new();
        let mut exact = Vec::new();
        for (k, l) in picked {
            let named = spans[k].2;
            let (top, witness) = latest[k];
            if l.narrowed != 0 {
                s.narrowed += 1;
                s.narrowed_bytes += l.narrowed;
            }
            if l.marked {
                if !l.evicted && l.bytes != 0 {
                    s.kept += 1;
                    s.kept_bytes += l.bytes;
                    s.kept_newest += u64::from(top <= named);
                }
                continue;
            }
            if l.evicted {
                continue;
            }
            if l.mortal && l.rewritten > named && top > l.rewritten {
                if spans[witness].0 == spans[k].0 && keys[witness] == keys[k] {
                    exact.push((ids[k], l.bytes));
                    continue;
                }
                candidates.push((ids[k], ids[witness]));
                s.waiting += 1;
                s.waiting_bytes += l.bytes;
            } else if l.bytes != 0 {
                s.live += 1;
                s.live_bytes += l.bytes;
            }
        }
        (s, candidates, exact)
    }

    #[cfg(test)]
    pub(super) fn candidates_in(store: &super::Store) -> Vec<(u64, u64)> {
        let mut spans = Vec::new();
        let mut ids = Vec::new();
        let mut keys = Vec::new();
        let mut picked = Vec::new();
        for (&id, e) in &store.entries {
            if e.owners == 0 && e.from_memory() {
                picked.push((
                    spans.len(),
                    Look {
                        narrowed: e.reach.saturating_sub(e.live_reach()),
                        rewritten: e.rewritten_seq.load(Ordering::Relaxed),
                        mortal: e.mortal(),
                        marked: e.covered.load(Ordering::Relaxed),
                        evicted: e.evicted.load(Ordering::Relaxed),
                        bytes: 0,
                    },
                ));
            }
            spans.push((
                e.va,
                e.va.saturating_add(e.live_reach().max(1)),
                e.seq.load(Ordering::Relaxed),
            ));
            ids.push(id);
            keys.push(super::layout_key(e));
        }
        let (_, mut candidates, exact) = judge(&spans, &ids, &keys, picked);
        candidates.extend(
            exact
                .into_iter()
                .filter_map(|(id, _)| store.witness_of(id).map(|w| (id, w))),
        );
        candidates
    }

    pub(crate) fn tell(when: &str) {
        let c = sweep_last();
        let k = counts();
        let mb = |b: u64| b >> 20;
        let same = k[COMEBACKS_SAME];
        tracing::info!(
            when,
            sweeps = c.sweeps,
            sweep_entries = c.entries,
            live_unowned = c.live,
            live_unowned_mb = mb(c.live_bytes),
            dead_waiting = c.waiting,
            dead_waiting_mb = mb(c.waiting_bytes),
            dead_kept = c.kept,
            dead_kept_mb = mb(c.kept_bytes),
            dead_kept_newest = c.kept_newest,
            census_ms = format_args!("{:.1}", c.ms),
            census_hold_ms = format_args!("{:.1}", c.hold_ms),
            deaths = k[DEATHS],
            found_live = k[FOUND_LIVE],
            released_dead_whole = k[WHOLE_DEAD],
            released_dead_whole_mb = mb(k[WHOLE_DEAD_BYTES]),
            dead_unmapped = k[UNMAPPED_DEAD],
            dead_unmapped_mb = mb(k[UNMAPPED_DEAD_BYTES]),
            whole_back = k[WHOLE_BACK],
            retiring = crate::d3d12x::sync::retiring(),
            reach_narrowed = c.narrowed,
            reach_narrowed_mb = mb(c.narrowed_bytes),
            grown_inline = crate::vk::memory::grown_inline(),
            rel_same_va_same_layout = k[REL_DEATHS],
            rel_same_va_other_layout = k[REL_DEATHS + 1],
            rel_inside = k[REL_DEATHS + 2],
            rel_contains = k[REL_DEATHS + 3],
            rel_partial = k[REL_DEATHS + 4],
            back_same_rel_same_va_same_layout = k[REL_BACK_SAME],
            back_same_rel_same_va_other_layout = k[REL_BACK_SAME + 1],
            back_same_rel_inside = k[REL_BACK_SAME + 2],
            back_same_rel_contains = k[REL_BACK_SAME + 3],
            back_same_rel_partial = k[REL_BACK_SAME + 4],
            whole_back_rel_same_va_same_layout = k[REL_WHOLE_BACK],
            whole_back_rel_same_va_other_layout = k[REL_WHOLE_BACK + 1],
            whole_back_rel_inside = k[REL_WHOLE_BACK + 2],
            whole_back_rel_contains = k[REL_WHOLE_BACK + 3],
            whole_back_rel_partial = k[REL_WHOLE_BACK + 4],
            whole_back_frames_mean = format_args!(
                "{:.1}",
                if k[WHOLE_BACK] == 0 {
                    0.0
                } else {
                    k[WHOLE_BACK_FRAMES] as f64 / k[WHOLE_BACK] as f64
                }
            ),
            evictions_newest = k[EVICTIONS_NEWEST],
            evictions_newest_mb = mb(k[EVICTIONS_NEWEST_BYTES]),
            evictions_older = k[EVICTIONS_OLDER],
            evictions_older_mb = mb(k[EVICTIONS_OLDER_BYTES]),
            evict_classify_ms_total = format_args!("{:.1}", k[CLASSIFY_NS] as f64 / 1e6),
            comebacks_same_bytes = same,
            comebacks_same_bytes_newest = k[COMEBACKS_SAME_NEWEST],
            comebacks_rewritten = k[COMEBACKS_REWRITTEN],
            black_frames_sum = k[BLACK_SUM],
            black_frames_max = k[BLACK_MAX],
            black_frames_mean = format_args!(
                "{:.1}",
                if same == 0 {
                    0.0
                } else {
                    k[BLACK_SUM] as f64 / same as f64
                }
            ),
            renamed_after_cover_rewritten = k[RENAMED_REWRITTEN],
            renamed_after_cover_same = k[RENAMED_SAME],
            renamed_after_cover_rewritten_entries = k[RENAMED_REWRITTEN_ENTRIES],
            renamed_after_cover_same_entries = k[RENAMED_SAME_ENTRIES],
            slot_heaps = super::super::release_slots::heaps_now().0,
            slot_heaps_mb = mb(super::super::release_slots::heaps_now().1),
            slot_views_known = super::super::release_slots::heaps_now().2,
            "texture liveness: the last death sweep's gauges (live unowned images, dead ones not let go yet, dead ones holding memory still), entries found dead and the memory they gave back (levels: evictions_*, whole: released_dead_whole, unmapped ranges: dead_unmapped), comebacks over the same bytes (black between) or rewritten ones, namings of dead entries, and the CBV/SRV/UAV heaps and views known"
        );
        let rr = super::retile_reach_stats::snapshot();
        if rr.whole + rr.partial + rr.unshown + rr.kept_whole_unshown + rr.gap_retiled + rr.gap_unshown != 0
            || rr.parked != rr.parked_cleared
        {
            tracing::info!(
                when,
                whole = rr.whole,
                partial = rr.partial,
                partial_first_byte_shown = rr.partial_first_byte_shown,
                unshown = rr.unshown,
                kept_whole_unshown = rr.kept_whole_unshown,
                gap_retiled = rr.gap_retiled,
                gap_unshown = rr.gap_unshown,
                parked = rr.parked,
                parked_cleared = rr.parked_cleared,
                "retile source reach: page-by-page level reads, preserved already-whole-retiled levels on unmap, and coarser levels a reach mapped outside the job's runs (gap_retiled: retiled with it, gap_unshown: left reading 0; parked: levels left owed for an unshown source, #755 P168b)"
            );
        }
        super::defer_finer::tell(when);
        super::retile_take::tell(when);
    }
}

mod retile_take {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) const PENDING: usize = 0;
    pub(super) const PROMOTED: usize = 1;
    pub(super) const GONE: usize = 0;
    pub(super) const URGENT: usize = 1;
    pub(super) const NOT_MEMORY: usize = 2;
    pub(super) const EVICTED: usize = 3;
    pub(super) const DORMANT: usize = 4;
    pub(super) const IMAGELESS: usize = 5;
    pub(super) const NO_RUNS: usize = 6;
    pub(super) const JOB: usize = 7;
    const NAMES: [&str; 8] = ["gone", "urgent", "not_memory", "evicted", "dormant", "imageless", "no_runs", "jobs"];

    static COUNTS: [[AtomicU64; NAMES.len() + 1]; 2] = [const { [const { AtomicU64::new(0) }; NAMES.len() + 1] }; 2];

    #[derive(Default)]
    pub(super) struct Took([u64; NAMES.len()], u64);

    impl Took {
        pub(super) fn drew(&mut self, ids: usize) {
            self.1 = ids as u64;
        }

        pub(super) fn add(&mut self, outcome: usize) {
            self.0[outcome] += 1;
        }

        pub(super) fn tally(self, queue: usize) {
            for (count, n) in COUNTS[queue].iter().zip(self.0.into_iter().chain([self.1])) {
                if n != 0 {
                    count.fetch_add(n, Ordering::Relaxed);
                }
            }
        }
    }

    fn line(queue: usize) -> String {
        let load = |k: usize| COUNTS[queue][k].load(Ordering::Relaxed);
        text(std::array::from_fn(load), load(NAMES.len()))
    }

    fn text(counts: [u64; NAMES.len()], drawn: u64) -> String {
        let mut text = format!("ids={drawn}");
        for (name, n) in NAMES.iter().zip(counts) {
            if n != 0 {
                text += &format!(" {name}={n}");
            }
        }
        text
    }

    pub(super) fn tell(when: &str) {
        if COUNTS.iter().flatten().all(|c| c.load(Ordering::Relaxed) == 0) {
            return;
        }
        tracing::info!(
            when,
            pending = %line(PENDING),
            promoted = %line(PROMOTED),
            "retile take: what the ids the prologue's takes drew from the dirty queue (pending) and the promoted queue came to since the start: ids drawn, then a retile job or why none, which sum to ids (#755 P168)"
        );
    }
}

mod defer_finer {
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum NotDeferred {
        SlotNames,
        FloorUnknown,
        SlotRulesOff,
        DirectUse,
        TargetOrUav,
    }

    const NOT_DEFERRED: [&str; 5] = [
        "slot_names",
        "floor_unknown",
        "slot_rules_off",
        "direct_use",
        "target_or_uav",
    ];

    static COUNTS: [AtomicU64; (2 + NOT_DEFERRED.len()) * 2] =
        [const { AtomicU64::new(0) }; (2 + NOT_DEFERRED.len()) * 2];

    fn add(pair: usize, bytes: u64) {
        COUNTS[pair * 2].fetch_add(1, Ordering::Relaxed);
        COUNTS[pair * 2 + 1].fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn note_deferred(bytes: u64) {
        add(0, bytes);
    }

    pub(super) fn note_promoted(bytes: u64) {
        add(1, bytes);
    }

    pub(super) fn note_not_deferred(why: NotDeferred, bytes: u64) {
        add(2 + why as usize, bytes);
    }

    pub(super) fn tell(when: &str) {
        let pair = |k: usize| {
            (
                COUNTS[k * 2].load(Ordering::Relaxed),
                COUNTS[k * 2 + 1].load(Ordering::Relaxed),
            )
        };
        let deferred = pair(0);
        let promoted = pair(1);
        let not_deferred: [(u64, u64); 5] = std::array::from_fn(|k| pair(2 + k));
        let any_not = not_deferred.iter().any(|(c, _)| *c != 0);
        if deferred.0 == 0 && promoted.0 == 0 && !any_not {
            return;
        }
        let why: Vec<String> = not_deferred
            .iter()
            .zip(NOT_DEFERRED)
            .filter(|(k, _)| k.0 != 0)
            .map(|(k, name)| format!("{name}={}/{}", k.0, k.1 >> 20))
            .collect();
        let not_deferred_why = if why.is_empty() { "none".to_string() } else { why.join(" ") };
        tracing::info!(
            when,
            deferred_finer = deferred.0,
            deferred_finer_mb = deferred.1 >> 20,
            promoted_finer = promoted.0,
            promoted_finer_mb = promoted.1 >> 20,
            not_deferred_why = %not_deferred_why,
            "retile defer: dirty levels finer than every live descriptor slot deferred until named, promoted once named, and finer-than-latest-view levels retiled by reason (count/MiB)"
        );
    }
}

#[cfg(test)]
mod retile_ownership_tests {
    use super::*;

    static ISOLATION: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());

    fn isolate() -> pengvin_probe::MutexGuard<'static, ()> {
        ISOLATION.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn tracked_texture(store: &mut Store, va: u64) -> u64 {
        tracked_texture_as(store, va, 28)
    }

    fn tracked_texture_as(store: &mut Store, va: u64, format: u32) -> u64 {
        let desc = ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 4,
            height: 4,
            depth_or_array_size: 2,
            mip_levels: 2,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 1,
            flags: 0,
        };
        let mut entry = TrackedTexture::new(va, &desc);
        entry.spans = Some(Spans {
            offset: 0,
            slice_size: 256,
            slices: 2,
            mips: vec![(0, 64), (128, 144)],
        });
        entry.fill_dirty(0);
        store.insert(entry)
    }

    #[test]
    fn an_image_is_in_sync_with_a_landing_only_if_retiled_after_it_and_untouched_since() {
        use std::sync::atomic::Ordering;
        let mut store = Store::default();
        let id = tracked_texture(&mut store, 0x10000);
        let e = store.entries.get_mut(&id).unwrap();
        for (mip, layer) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            e.set_retiled_whole(mip, layer, true);
        }
        let since = stamp();
        let e = &store.entries[&id];
        assert!(e.in_sync_since(0x10000, 64, since, true));
        assert!(!e.in_sync_since(0x10000, 64, since, false), "no image");
        assert!(!e.in_sync_since(0x10000, 64, e.unsynced.load(Ordering::Relaxed), true), "made at or after the landing");
        e.mark(1, 1);
        assert!(e.in_sync_since(0x10000, 64, since, true), "a level the bytes don't reach");
        assert!(!e.in_sync_since(0x10000 + 256 + 128, 16, since, true), "a level they reach is dirty");
        e.mark(0, 0);
        assert!(!e.in_sync_since(0x10000, 64, since, true), "dirty");
        e.clear_dirty_bit(0);
        assert!(e.in_sync_since(0x10000, 64, since, true));
        e.mark_unsynced();
        assert!(!e.in_sync_since(0x10000, 64, since, true), "a write by the card, a view or a remake since");
        let later = stamp();
        assert!(e.in_sync_since(0x10000, 64, later, true));
        e.evicted.store(true, Ordering::Relaxed);
        assert!(!e.in_sync_since(0x10000, 64, later, true), "evicted");
        e.evicted.store(false, Ordering::Relaxed);
        let e = store.entries.get_mut(&id).unwrap();
        e.set_retiled_whole(0, 0, false);
        assert!(!e.in_sync_since(0x10000, 64, later, true), "last retiled from a source partly shown");
        e.set_retiled_whole(0, 0, true);
        e.desc.flags = 0x4;
        assert!(!e.in_sync_since(0x10000, 64, later, true), "the card may store into it");
        e.desc.flags = 0;
        e.spans = None;
        assert!(!e.in_sync_since(0x10000, 64, later, true), "which subresources the bytes reach is not known");
    }

    #[test]
    fn compressed_aliases_find_only_their_own_family() {
        let _guard = isolate();
        let va = 0x10000;
        for (first, second) in [([70, 71, 72], [79, 80, 81]), ([73, 74, 75], [76, 77, 78])] {
            let mut store = Store::default();
            let first_id = tracked_texture_as(&mut store, va, first[0]);
            let second_id = tracked_texture_as(&mut store, va, second[0]);
            assert_ne!(first_id, second_id);
            let desc = |format| ResourceDesc { format, ..store.entries[&first_id].desc };
            for format in first {
                assert_eq!(store.find(va, &desc(format)), Some(first_id), "format {format}");
            }
            for format in second {
                assert_eq!(store.find(va, &desc(format)), Some(second_id), "format {format}");
            }
        }
    }

    #[test]
    fn narrowed_pure_rt_keeps_uav_and_incompatible_format_aliases_separate() {
        let _guard = isolate();
        let va = 0x2_0000;
        let claim = Claim { call: "test", mip: 0 };
        let base_rt = ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 1280,
            height: 720,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: 10,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0x1,
        };
        let mut store = Store::default();
        let (rt_id, _) = store.get_or_insert(va, &base_rt, 0, claim);

        let before = alias_compat_stats();
        let srv_same = ResourceDesc { flags: 0, ..base_rt };
        assert_eq!(store.find(va, &srv_same), Some(rt_id));
        assert_eq!(store.get_or_insert(va, &srv_same, 0, claim).0, rt_id);
        assert_eq!(alias_compat_stats(), before);

        let uav_same = ResourceDesc { flags: 0x4, ..base_rt };
        assert_eq!(store.find(va, &uav_same), None);
        let (uav_id, _) = store.get_or_insert(va, &uav_same, 0, claim);
        assert_ne!(uav_id, rt_id);
        let s1 = alias_compat_stats();
        assert_eq!(s1.find_would_refuse - before.find_would_refuse, 1);
        assert_eq!(s1.find_missing_storage - before.find_missing_storage, 1);
        assert_eq!(store.find(va, &base_rt), Some(rt_id));
        assert_eq!(store.find(va, &uav_same), Some(uav_id));
        assert_eq!(store.get_or_insert(va, &uav_same, 0, claim).0, uav_id);
        assert_eq!(alias_compat_stats(), s1);

        let cross_rt = ResourceDesc { format: 12, flags: 0x1, ..base_rt };
        assert_eq!(store.find(va, &cross_rt), None);
        let (cross_id, _) = store.get_or_insert(va, &cross_rt, 0, claim);
        assert_ne!(cross_id, rt_id);
        assert_ne!(cross_id, uav_id);
        assert_eq!(store.find(va, &cross_rt), Some(cross_id));
        let s2 = alias_compat_stats();
        assert_eq!(s2.find_incompatible_format - s1.find_incompatible_format, 1);

        let va2 = 0x3_0000;
        let rgba_rt = ResourceDesc { format: 28, flags: 0x1, ..base_rt };
        let (rgba_id, _) = store.get_or_insert(va2, &rgba_rt, 0, claim);
        assert_eq!(store.find(va2, &ResourceDesc { format: 29, flags: 0, ..base_rt }), Some(rgba_id));
        assert_eq!(store.find(va2, &ResourceDesc { format: 29, flags: 0x1, ..base_rt }), Some(rgba_id));
        assert_eq!(store.find(va2, &ResourceDesc { format: 30, flags: 0, ..base_rt }), None);
        assert_eq!(store.find(va2, &ResourceDesc { format: 28, flags: 0x4, ..base_rt }), None);

        let va3 = 0x4_0000;
        let bc3_3d = ResourceDesc {
            dimension: 4,
            width: 16,
            height: 16,
            depth_or_array_size: 4,
            format: 77,
            flags: 0,
            ..base_rt
        };
        let (bc3_id, _) = store.get_or_insert(va3, &bc3_3d, 0, claim);
        assert_eq!(store.find(va3, &ResourceDesc { flags: 0x4, ..bc3_3d }), Some(bc3_id));

        let va4 = 0x5_0000;
        let non_rt = ResourceDesc { flags: 0, ..base_rt };
        let (non_rt_id, _) = store.get_or_insert(va4, &non_rt, 0, claim);
        let s3 = alias_compat_stats();
        let (rt_alias_id, _) = store.get_or_insert(va4, &ResourceDesc { flags: 0x1, ..base_rt }, 0, claim);
        assert_ne!(rt_alias_id, non_rt_id);
        assert_eq!(alias_compat_stats().find_missing_color_rt - s3.find_missing_color_rt, 1);
    }

    fn counts_since(before: &[u64], k: usize) -> u64 {
        liveness::counts()[k] - before[k]
    }

    fn rewrite(store: &mut Store, va: u64) {
        let seq = liveness::next_seq();
        for id in store.overlapping(va, 8) {
            store.entries[&id].told_rewritten(va, 8, seq);
        }
    }

    fn dead(store: &Store) -> Vec<u64> {
        let mut ids: Vec<u64> = liveness::candidates_in(store)
            .into_iter()
            .filter(|&(id, witness)| store.dead_by(id, witness))
            .map(|(id, _)| id)
            .collect();
        ids.sort_unstable();
        ids
    }

    fn marked(store: &Store, id: u64) -> bool {
        store.entries[&id]
            .covered
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[test]
    fn a_kept_released_texture_is_adopted_by_its_address_and_layout_only() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x40_0000;
        let kept = tracked_texture(&mut store, va);
        store.entries.get_mut(&kept).unwrap().released = true;
        let desc = store.entries[&kept].desc;
        let claim = || Claim {
            call: "test",
            mip: 0,
        };
        let (again, _) = store.get_or_insert(va, &desc, 0, claim());
        assert_eq!(
            again, kept,
            "the same address and layout adopt the kept entry"
        );
        let mut wider = desc;
        wider.width = 8;
        let (other, _) = store.get_or_insert(va, &wider, 0, claim());
        assert_ne!(other, kept, "another layout is another texture");
        assert!(store.entries.contains_key(&kept) && store.entries[&kept].released);
        assert!(!whole_unmapped(&store.entries[&kept]));
    }

    #[test]
    fn the_newest_named_shape_over_bytes_is_the_last_one_made_or_named() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x40_0000;
        let old = tracked_texture(&mut store, va);
        let new = tracked_texture(&mut store, va);
        let apart = tracked_texture(&mut store, va + 0x10_0000);
        assert!(!store.newest_over_bytes(old));
        assert!(store.newest_over_bytes(new));
        assert!(store.newest_over_bytes(apart));
        assert!(!store.entries[&old].name(old));
        assert!(store.newest_over_bytes(old));
        assert!(!store.newest_over_bytes(new));
        assert!(!marked(&store, old) && !marked(&store, new));
        store.retire(new, &|| "test".into());
        assert!(store.newest_over_bytes(old));
        assert!(!store.newest_over_bytes(new));
    }

    #[test]
    fn the_census_sweep_agrees_with_the_lookup_of_one_entry() {
        let _isolation = isolate();
        let mut store = Store::default();
        let base = 0x1_0000_0000u64;
        let mut ids = Vec::new();
        for k in 0..60u64 {
            ids.push(tracked_texture(
                &mut store,
                base + (k * 0x2a0) % 0x4000 + (k / 30) * 0x40_0000,
            ));
        }
        for &id in ids.iter().step_by(7) {
            store.entries[&id].name(id);
        }
        let spans: Vec<(u64, u64, u64)> = ids
            .iter()
            .map(|id| {
                let e = &store.entries[id];
                (
                    e.va,
                    e.va + e.reach.max(1),
                    e.seq.load(std::sync::atomic::Ordering::Relaxed),
                )
            })
            .collect();
        let swept = liveness::newest_of(&spans);
        let looked: Vec<bool> = ids.iter().map(|&id| store.newest_over_bytes(id)).collect();
        assert_eq!(swept, looked);
        assert!(
            looked.iter().any(|&n| n) && looked.iter().any(|&n| !n),
            "both kinds present"
        );
        for (i, &(latest, w)) in liveness::latest_over(&spans).iter().enumerate() {
            assert_eq!(spans[w].2, latest);
            assert!(spans[w].0 < spans[i].1 && spans[w].1 > spans[i].0);
        }
        assert_eq!(
            liveness::newest_of(&[(0, 10, 1), (10, 20, 2), (0, 5, 3)]),
            vec![false, true, true]
        );
    }

    #[test]
    fn an_address_reused_for_another_shape_kills_the_old_shape_in_either_order() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x100_0000;
        let old = tracked_texture(&mut store, va);
        rewrite(&mut store, va);
        let new = tracked_texture_as(&mut store, va, 10);
        assert_eq!(dead(&store), vec![old]);
        let va2 = 0x200_0000;
        let old2 = tracked_texture(&mut store, va2);
        let new2 = tracked_texture_as(&mut store, va2, 10);
        assert_eq!(
            dead(&store),
            vec![old],
            "two shapes with no rewrite between: aliases, both live"
        );
        rewrite(&mut store, va2);
        assert_eq!(
            dead(&store),
            vec![old],
            "the data landed, nothing named since: not yet"
        );
        store.entries[&new2].name(new2);
        assert_eq!(dead(&store), vec![old, old2]);
        assert!(
            !dead(&store).contains(&new) && !dead(&store).contains(&new2),
            "the new shapes live"
        );
        let stamp = store.entries[&old2]
            .rewritten_seq
            .load(std::sync::atomic::Ordering::Relaxed);
        store.entries[&old2].told_rewritten(va2, 8, 1);
        assert_eq!(
            store.entries[&old2]
                .rewritten_seq
                .load(std::sync::atomic::Ordering::Relaxed),
            stamp
        );
    }

    #[test]
    fn aliases_and_shapes_not_named_for_long_stay_live() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x300_0000;
        let a = tracked_texture(&mut store, va);
        let b = tracked_texture(&mut store, va);
        for _ in 0..100 {
            store.entries[&a].name(a);
            store.entries[&b].name(b);
        }
        assert!(
            dead(&store).is_empty(),
            "two shapes named over the same bytes with no rewrite: both live"
        );
        let lone = tracked_texture(&mut store, va + 0x100_0000);
        rewrite(&mut store, va + 0x100_0000);
        for _ in 0..10_000 {
            liveness::next_seq();
        }
        assert!(dead(&store).is_empty());
        let c = liveness::candidates_in(&store);
        store.release_dead(&c, 1 << 20);
        assert!(!marked(&store, lone) && !marked(&store, a) && !marked(&store, b));
    }

    #[test]
    fn a_dead_entry_named_again_is_live_and_queued_for_its_retile() {
        let _isolation = isolate();
        use std::sync::atomic::Ordering;
        let mut store = Store::default();
        let va = 0x400_0000;
        let old = tracked_texture(&mut store, va);
        rewrite(&mut store, va);
        let new = tracked_texture_as(&mut store, va, 10);
        let c = liveness::candidates_in(&store);
        assert_eq!(
            c,
            vec![(old, new)],
            "the witness is the shape named over its bytes"
        );
        let before = liveness::counts();
        assert!(
            store.release_dead(&c, 0).is_empty(),
            "no image here: nothing to give back"
        );
        assert!(marked(&store, old) && !marked(&store, new));
        assert_eq!(counts_since(&before, liveness::DEATHS), 1);
        store.release_dead(&c, 0);
        assert_eq!(counts_since(&before, liveness::DEATHS), 1);
        assert_eq!(counts_since(&before, liveness::FOUND_LIVE), 1);
        assert!(liveness::candidates_in(&store).is_empty());
        store.entries[&old].evicted.store(true, Ordering::Relaxed);
        DIRTY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&id| id != old);
        assert!(
            store.entries[&old].name(old),
            "naming undoes the release"
        );
        assert!(!marked(&store, old), "live again");
        assert!(
            DIRTY
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&old),
            "queued for its retile"
        );
        assert!(
            dead(&store).is_empty(),
            "named last, and the other shape's bytes not rewritten since it was named"
        );
    }

    #[test]
    fn the_shape_named_last_lives_when_an_older_one_is_named_after_a_rewrite() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x500_0000;
        let a = tracked_texture(&mut store, va);
        let b = tracked_texture_as(&mut store, va, 10);
        rewrite(&mut store, va);
        store.entries[&a].name(a);
        assert_eq!(
            dead(&store),
            vec![b],
            "B, made after A but named before the rewrite, is the dead one"
        );
    }

    #[test]
    fn one_texture_through_two_formats_is_never_the_witness_of_its_own_death() {
        let _isolation = isolate();
        use std::sync::atomic::Ordering;
        let mut store = Store::default();
        let va = 0x600_0000;
        let unorm = tracked_texture_as(&mut store, va, 28);
        let srgb = tracked_texture_as(&mut store, va, 29);
        assert!(same_texture(&store.entries[&unorm], &store.entries[&srgb]));
        assert_eq!(
            layout_key(&store.entries[&unorm]),
            layout_key(&store.entries[&srgb])
        );
        rewrite(&mut store, va);
        store.entries[&unorm].name(unorm);
        assert!(dead(&store).is_empty());
        assert!(!store.dead_by(srgb, unorm));
        let other = tracked_texture_as(&mut store, va, 10);
        assert!(!same_texture(&store.entries[&srgb], &store.entries[&other]));
        assert_eq!(liveness::candidates_in(&store), vec![(srgb, other)]);
        assert_eq!(
            relation(&store.entries[&srgb], &store.entries[&other]),
            REL_SAME_VA_OTHER_LAYOUT
        );
        let before = liveness::counts();
        store.release_dead(&liveness::candidates_in(&store), 0);
        assert!(marked(&store, srgb) && !marked(&store, unorm));
        assert_eq!(
            counts_since(
                &before,
                liveness::REL_DEATHS + usize::from(REL_SAME_VA_OTHER_LAYOUT)
            ),
            1
        );
        assert_eq!(
            counts_since(
                &before,
                liveness::REL_DEATHS + usize::from(REL_SAME_VA_SAME_LAYOUT)
            ),
            0
        );
        let e = store.entries.get_mut(&srgb).unwrap();
        e.evicted.store(true, Ordering::Relaxed);
        liveness::evicted(e, 0, false, 0);
        assert!(store.entries[&srgb].name(srgb));
        assert_eq!(
            counts_since(
                &before,
                liveness::REL_BACK_SAME + usize::from(REL_SAME_VA_OTHER_LAYOUT)
            ),
            1
        );
    }

    fn laid_out_texture(store: &mut Store, va: u64, format: u32, size: u32, mips: u16) -> u64 {
        let desc = ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: u64::from(size),
            height: size,
            depth_or_array_size: 1,
            mip_levels: mips,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 1,
            flags: 0,
        };
        let entry = TrackedTexture::new(va, &desc);
        entry.fill_dirty(0);
        store.insert(entry)
    }

    #[test]
    fn the_death_rule_reads_the_reach_of_the_latest_naming_not_the_high_water_one() {
        let _isolation = isolate();
        use std::sync::atomic::Ordering;
        let mut store = Store::default();
        let va = 0x8000_0000;
        let a = laid_out_texture(&mut store, va, 71, 1024, 11);
        let full = store.entries[&a].reach;
        store.entries[&a].named_from(6);
        store.entries[&a].name(a);
        let tail = store.entries[&a].live_reach();
        assert!(
            tail < full,
            "the tail ({tail}) is shorter than the whole chain ({full})"
        );
        assert_eq!(
            store.entries[&a].reach, full,
            "the high-water reach, what the image holds, stays"
        );
        let b_va = va + ((tail + full) / 2) / 256 * 256;
        let b = tracked_texture_as(&mut store, b_va, 10);
        rewrite(&mut store, b_va);
        store.entries[&b].name(b);
        assert_eq!(
            store.entries[&a].rewritten_seq.load(Ordering::Relaxed),
            0,
            "a landing outside A's latest-named reach does not stamp it"
        );
        assert!(
            dead(&store).is_empty(),
            "B's landing and naming do not kill tail-only A"
        );
        rewrite(&mut store, b_va);
        store.entries[&a].named_from(0);
        store.entries[&a].name(a);
        assert_eq!(store.entries[&a].live_reach(), full);
        assert_eq!(liveness::candidates_in(&store), vec![(b, a)]);
        assert_eq!(dead(&store), vec![b]);
    }

    #[test]
    fn gpu_retile_planning_preserves_the_cpu_prologue_work() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x10000;
        let id = tracked_texture(&mut store, va);
        let entry = store.entries.get_mut(&id).unwrap();
        entry.mark_bytes(va, 8);
        entry.set_queued(true);

        let writes = [(va + 128, 8), (va + 132, 8), (va + 384, 16)];
        let producer = store.gpu_write_runs(writes);
        let abandoned = store.gpu_write_runs(writes);
        drop(abandoned);

        let entry = store.entries.get_mut(&id).unwrap();
        assert!(entry.queued());
        assert!(entry.take_dirty(0, false).is_empty());
        assert!(entry.reachable_dirty());
        assert_eq!(producer, [(id, vec![(1, 0, 2)])]);
    }

    #[test]
    fn gpu_write_in_padding_selects_no_texture_subresource() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x10000;
        tracked_texture(&mut store, va);
        assert!(store.gpu_write_runs([(va + 64, 64), (va + 144, 112)]).is_empty());
    }

    #[test]
    fn stencil_twin_desc_and_view_formats_match_depth_stencil_uav_planes() {
        let _isolation = isolate();
        use crate::vk::ffi::{
            VK_FORMAT_D16_UNORM_S8_UINT, VK_FORMAT_D32_SFLOAT_S8_UINT, VK_FORMAT_R8_UINT, VK_IMAGE_ASPECT_COLOR_BIT,
            VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_ASPECT_STENCIL_BIT,
        };
        use crate::vk::image::{dxgi_format_info, dxgi_format_info_for, view_format, FormatSupport};

        let make_desc = |format, flags| ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 2560,
            height: 1440,
            depth_or_array_size: 1,
            mip_levels: 1,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags,
        };

        for fmt in [20, 45, 118] {
            let stwin = stencil_twin_desc(&make_desc(fmt, 0x6)).expect("depth+stencil+UAV needs stencil twin");
            assert_eq!(stwin.format, 62);
            assert_eq!(stwin.flags, 0x4);
            assert!(stencil_twin_desc(&make_desc(fmt, 0x2)).is_none());
        }
        assert!(stencil_twin_desc(&make_desc(40, 0x6)).is_none());
        assert!(stencil_twin_desc(&make_desc(55, 0x6)).is_none());

        let native = FormatSupport { d16_unorm_s8_uint: true };
        let fallback = FormatSupport { d16_unorm_s8_uint: false };
        for (support, ds_format) in
            [(native, VK_FORMAT_D16_UNORM_S8_UINT), (fallback, VK_FORMAT_D32_SFLOAT_S8_UINT)]
        {
            let ds_info = dxgi_format_info_for(118, support).unwrap();
            assert_eq!(view_format(&ds_info, 56, false, false), (ds_format, VK_IMAGE_ASPECT_DEPTH_BIT));
            assert_eq!(view_format(&ds_info, 62, false, true), (ds_format, VK_IMAGE_ASPECT_STENCIL_BIT));
            assert_eq!(view_format(&ds_info, 118, false, true), (ds_format, VK_IMAGE_ASPECT_STENCIL_BIT));
        }

        let r8_info = dxgi_format_info(62).unwrap();
        for view_fmt in [62, 118, 120] {
            assert_eq!(view_format(&r8_info, view_fmt, false, true), (VK_FORMAT_R8_UINT, VK_IMAGE_ASPECT_COLOR_BIT));
        }

        assert_eq!(twin_desc_for(&make_desc(118, 0x6), native).unwrap().format, 56);
        assert_eq!(twin_desc_for(&make_desc(118, 0x6), fallback).unwrap().format, 41);
        assert_eq!(twin_desc_for(&make_desc(55, 0x6), native).unwrap().format, 56);
        assert_eq!(twin_desc_for(&make_desc(55, 0x6), fallback).unwrap().format, 56);
        assert_eq!(twin_desc_for(&make_desc(45, 0x6), native).unwrap().format, 41);
        assert_eq!(twin_desc_for(&make_desc(45, 0x6), fallback).unwrap().format, 41);
        assert!(twin_desc_for(&make_desc(118, 0x2), native).is_none());
        assert!(twin_desc_for(&make_desc(118, 0x2), fallback).is_none());

        let twin_f32 = dxgi_format_info(41).unwrap();
        assert_eq!(
            view_format(&twin_f32, 56, false, false),
            (crate::vk::ffi::VK_FORMAT_R32_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT),
        );
    }

    #[test]
    fn a_sampled_stencil_view_gives_the_stencil_where_the_title_reads_green() {
        let _isolation = isolate();
        use crate::d3d12x::backend::d3d12_swizzle_to_vk;
        let view = |dxgi, mapping| {
            let c = d3d12_swizzle_to_vk(stencil_in_green(dxgi, mapping));
            [c.r, c.g, c.b, c.a]
        };
        for dxgi in [22, 47, 120] {
            assert_eq!(view(dxgi, 0x1688), [1, 3, 5, 6], "format {dxgi}");
        }
        for dxgi in [60, 61, 62] {
            assert_eq!(view(dxgi, 0x1688), [3, 4, 5, 6], "format {dxgi}");
        }
        let parts = |mapping| view(120, mapping);
        assert_eq!(parts(0x1688), [1, 3, 5, 6]);
        assert_eq!(parts(0x1000 | 1 | (1 << 3) | (1 << 6) | (5 << 9)), [3, 3, 3, 2]);
        assert_eq!(parts(0x1000 | (4 << 3) | (4 << 6) | (5 << 9)), [1, 1, 1, 2]);
    }

    #[test]
    fn page_by_page_reach_classifies_partial_mips_and_matches_spans() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x8000_0000;
        let id = laid_out_texture(&mut store, va, 71, 1024, 11);
        let e = &store.entries[&id];
        let plane = &e.console_layout.as_ref().unwrap().planes[0];
        let (m0_at, m0_len) = e.source_span(0, 0).expect("mip 0 span");
        assert!(
            m0_len > 65536,
            "1024x1024 BC1 mip 0 should span multiple 64 KiB pages (got {m0_len})"
        );
        for mip in 0..e.shape.mips {
            assert_eq!(
                e.source_span(mip, 0),
                layout_mip_span(va, false, plane, mip, 0),
                "layout_mip_span must match Spans::subresource_span for mip {mip}"
            );
        }
        assert_eq!(classify_reach(9, 9), SourceReach::Whole);
        assert_eq!(classify_reach(2, 9), SourceReach::Partial);
        assert_eq!(classify_reach(1, 9), SourceReach::Partial);
        assert_eq!(classify_reach(0, 9), SourceReach::Unshown);
        assert_eq!(classify_reach(0, 0), SourceReach::Whole);
        assert!(m0_at >= va);
    }

    #[test]
    fn only_one_caller_queues_an_entry_and_dirty_bits_mark_under_a_shared_borrow() {
        let _isolation = isolate();
        let mut store = Store::default();
        let id = laid_out_texture(&mut store, 0x9c00_0000, 71, 1024, 4);
        let e = &store.entries[&id];
        e.fill_dirty(0);
        assert!(!e.any_dirty());
        e.mark(1, 0);
        assert!(e.dirty_bit(e.subresource_bit(1, 0)) && !e.dirty_bit(e.subresource_bit(0, 0)));
        e.clear_dirty_bit(e.subresource_bit(1, 0));
        assert!(!e.any_dirty());
        assert!(!e.queued());
        assert!(e.try_queue());
        assert!(!e.try_queue(), "already queued: the second caller must not enqueue it again");
        e.set_queued(false);
        assert!(e.try_queue());
    }

    #[test]
    fn already_whole_retiled_level_is_preserved_when_source_pages_unmap() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0x9000_0000;
        let id = laid_out_texture(&mut store, va, 71, 1024, 4);
        let e = store.entries.get_mut(&id).unwrap();
        let (m0_at, m0_len) = e.source_span(0, 0).unwrap();

        e.mark(0, 0);
        let runs = e.take_dirty_with(false, |at, len| {
            assert_eq!((at, len), (m0_at, m0_len));
            SourceReach::Whole
        });
        assert_eq!(runs, vec![(0, 0, 1)]);
        assert!(e.is_retiled_whole(0, 0));

        e.mark(0, 0);
        let runs = e.take_dirty_with(false, |_, _| SourceReach::Unshown);
        assert!(runs.is_empty(), "whole-retiled level must not be overwritten with zeros on unmap");
        assert!(!e.reachable_dirty(), "skipped whole-retiled unshown level should clear dirty");
        assert!(e.is_retiled_whole(0, 0));

        e.mark(0, 0);
        let runs = e.take_dirty_with(false, |_, _| SourceReach::Partial);
        assert_eq!(runs, vec![(0, 0, 1)]);
        assert!(!e.is_retiled_whole(0, 0));

        e.mark(0, 0);
        let runs = e.take_dirty_with(false, |_, _| SourceReach::Unshown);
        assert!(runs.is_empty());
        assert!(e.reachable_dirty(), "the parked level stays owed");
        assert!(!e.is_retiled_whole(0, 0));
        let runs = e.take_dirty_with(false, |_, _| SourceReach::Partial);
        assert_eq!(runs, vec![(0, 0, 1)]);
    }

    #[test]
    fn never_whole_retiled_unshown_and_release_invalidation_semantics() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0xa000_0000;
        let id = laid_out_texture(&mut store, va, 71, 512, 4);
        let e = store.entries.get_mut(&id).unwrap();

        e.mark(0, 0);
        let runs = e.take_dirty_with(true, |_, _| SourceReach::Unshown);
        assert!(runs.is_empty());
        assert!(e.reachable_dirty());
        assert!(!e.is_retiled_whole(0, 0));

        e.mark(0, 0);
        let runs = e.take_dirty_with(false, |_, _| SourceReach::Unshown);
        assert!(runs.is_empty());
        assert!(e.reachable_dirty(), "the parked level stays owed");
        assert!(!e.is_retiled_whole(0, 0));

        e.mark(0, 0);
        assert_eq!(e.take_dirty_with(false, |_, _| SourceReach::Whole), vec![(0, 0, 1)]);
        assert!(e.is_retiled_whole(0, 0));
        e.clear_retiled_whole_all();
        assert!(!e.is_retiled_whole(0, 0));
        e.mark(0, 0);
        assert!(e.take_dirty_with(false, |_, _| SourceReach::Unshown).is_empty());
        assert!(e.reachable_dirty());
    }

    #[test]
    fn dormant_entry_defers_retile_until_named_again() {
        let _isolation = isolate();
        use std::sync::atomic::Ordering;
        let mut store = Store::default();
        let va = 0xb000_0000;
        let id = laid_out_texture(&mut store, va, 71, 512, 4);
        let e = store.entries.get_mut(&id).unwrap();
        e.fill_dirty(0);
        e.dormant.store(true, Ordering::Release);
        e.dormant_dirty.store(false, Ordering::Release);

        DIRTY.lock().unwrap().clear();
        assert!(!e.name(id));
        assert!(!e.dormant.load(Ordering::Acquire));
        assert!(DIRTY.lock().unwrap().is_empty());

        e.dormant.store(true, Ordering::Release);
        e.mark(0, 0);
        e.dormant_dirty.store(true, Ordering::Release);
        assert!(!e.name(id));
        assert!(!e.dormant.load(Ordering::Acquire));
        assert!(!e.dormant_dirty.load(Ordering::Acquire));
        assert_eq!(*DIRTY.lock().unwrap(), vec![id]);
        DIRTY.lock().unwrap().clear();
    }

    #[test]
    fn a_notice_counts_only_images_it_could_retile() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0xc000_0000;
        let a = laid_out_texture(&mut store, va, 71, 1024, 6);
        let mut marked = 0;
        let queued = store.notify_mapped_spans_counted(&[(va, 0x2000, liveness::next_seq())], &mut marked);
        assert!(store.entries[&a].reachable_dirty());
        assert_eq!((marked, queued.len()), (0, 0));
    }

    #[test]
    fn husk_prunes_spatial_buckets_and_remake_restores_exact_semantics() {
        let _isolation = isolate();
        use std::sync::atomic::Ordering;
        let mut store = Store::default();
        let va = 0xc000_0000;
        let a = laid_out_texture(&mut store, va, 71, 1024, 6);
        let b = laid_out_texture(&mut store, va + 0x1000, 98, 512, 4);
        let desc_a = store.entries[&a].desc;
        let size_a = store.entries[&a].size;

        assert_eq!(store.overlapping(va, 0x2000), vec![a, b]);
        assert!(store.has_other_overlapping(b, va + 0x1000, 0x1000));

        assert_eq!(store.husk(a, 10), 0);
        assert!(store.entries[&a].husk);
        assert!(store.entries[&a].evicted.load(Ordering::Acquire));
        assert!(store.entries[&a].reachable_dirty());
        assert_eq!(store.find(va, &desc_a), Some(a));
        assert_eq!(store.overlapping(va, size_a), vec![b]);
        assert!(!store.has_other_overlapping(b, va + 0x1000, 0x1000));
        for bucket in buckets(va, size_a) {
            assert!(
                store.buckets.get(&bucket).is_none_or(|ids| !ids.contains(&a)),
                "evicted husk must be pruned from bucket {bucket}"
            );
        }

        let lone_va = 0xd000_0000;
        let lone = laid_out_texture(&mut store, lone_va, 71, 512, 4);
        let lone_bucket = lone_va >> BUCKET;
        assert!(store.buckets.contains_key(&lone_bucket));
        store.husk(lone, 11);
        assert!(
            !store.buckets.contains_key(&lone_bucket),
            "empty bucket Vec must be removed when its last entry becomes a husk"
        );

        store.entries.get_mut(&b).unwrap().fill_dirty(0);
        let seq = liveness::next_seq();
        assert!(store.notify_mapped_spans(&[(va, 0x2000, seq), (lone_va, 0x1000, seq)]).is_empty());
        assert!(store.entries[&b].reachable_dirty());
        assert_eq!(store.entries[&a].rewritten_seq.load(Ordering::Relaxed), 0);
        assert_eq!(
            store.unmapped_hits(&[(va, 0x2000), (lone_va, 0x1000)], true),
            (BTreeSet::new(), BTreeSet::new())
        );

        let claim = Claim { call: "test remake", mip: 2 };
        store.entries.get_mut(&a).unwrap().set_first(4);
        let (found, _) = store.get_or_insert(va, &desc_a, 2, claim);
        assert_eq!(found, a);
        assert_eq!(store.entries[&a].first, 2);
        assert!(store.entries[&a].name(a));
        assert!(store.un_husk(a));
        assert!(!store.un_husk(a), "un_husk must be idempotent");
        assert!(!store.entries[&a].husk);
        assert_eq!(store.overlapping(va, 0x2000), vec![a, b]);
        assert!(store.has_other_overlapping(b, va + 0x1000, 0x1000));

        store.entries.get_mut(&a).unwrap().fill_dirty(0);
        let seq2 = liveness::next_seq();
        store.notify_mapped_spans(&[(va, 64, seq2)]);
        assert!(store.entries[&a].reachable_dirty());
        assert_eq!(store.entries[&a].rewritten_seq.load(Ordering::Relaxed), seq2);

        let span_va = 0xe000_0000;
        let big = laid_out_texture(&mut store, span_va, 98, 2048, 4);
        store.entries.get_mut(&big).unwrap().size = 4 << 20;
        store.bucket_insert(big, span_va, 4 << 20);
        store.husk(big, 12);
        assert!(!store.buckets.contains_key(&(span_va >> BUCKET)));
        assert!(!store.buckets.contains_key(&((span_va >> BUCKET) + 1)));
        store.entries.get_mut(&big).unwrap().size = 64 << 10;
        assert!(store.un_husk(big));
        assert!(store.buckets.contains_key(&(span_va >> BUCKET)));
        assert!(!store.buckets.contains_key(&((span_va >> BUCKET) + 1)));

        store.retire(lone, &|| "test retire husk".into());
        store.retire(big, &|| "test retire remade".into());
        assert!(!store.entries.contains_key(&lone) && !store.at.contains_key(&lone_va));
        assert!(!store.entries.contains_key(&big) && !store.at.contains_key(&span_va));
        assert!(!store.buckets.contains_key(&(span_va >> BUCKET)));
        DIRTY.lock().unwrap().clear();
    }

    #[test]
    fn visit_chunk_walks_all_entries_once_including_siblings_husks_and_endpoints() {
        let _isolation = isolate();
        let mut store = Store::default();
        let mut expected = BTreeSet::new();

        expected.insert(tracked_texture(&mut store, 0x1000));
        for k in 0..90u64 {
            let va = 0x1_0000_0000 + (k / 3) * 0x4000;
            let fmt = match k % 3 {
                0 => 28,
                1 => 10,
                _ => 71,
            };
            let id = tracked_texture_as(&mut store, va, fmt);
            if k % 5 == 0 {
                store.husk(id, 1);
            }
            expected.insert(id);
        }
        expected.insert(tracked_texture(&mut store, u64::MAX - 0x4000));

        for step in [1usize, 7, 64, 512] {
            let mut visited = Vec::new();
            let mut chunks = 0usize;
            let mut cursor = None;
            loop {
                let mut batch = 0usize;
                let next = store.visit_chunk(cursor, step, |id, _| {
                    visited.push(id);
                    batch += 1;
                });
                if batch > 0 {
                    chunks += 1;
                    assert!(batch <= step + 2, "step={step} batch={batch}");
                }
                match next {
                    Some(va) => cursor = Some(va),
                    None => break,
                }
            }
            assert_eq!(visited.len(), expected.len(), "step={step}");
            let unique: BTreeSet<u64> = visited.into_iter().collect();
            assert_eq!(unique, expected, "step={step}");
            if step == 7 {
                assert!(chunks > 8, "small chunk step must split scan across many holds");
            }
        }
        assert_eq!(store.visit_chunk(Some(u64::MAX), 16, |_, _| panic!("past MAX")), None);
    }

    fn take_page_notices() -> Vec<u64> {
        std::mem::take(&mut *PENDING_RETILES.lock().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .map(|(va, _, _)| va)
            .collect()
    }

    #[test]
    fn a_flush_during_a_copy_takes_none_of_its_page_notices_until_its_reveal() {
        let _g = isolate();
        take_page_notices();
        let ((), notices) = hold_notices(|| {
            pages_mapped_later(&[(0x7_0000_0000, 1), (0x7_0001_0000, 2)]);
            let before = FLUSHES_BEFORE_REVEAL[1].load(std::sync::atomic::Ordering::Relaxed);
            let taken = std::thread::spawn(|| {
                note_flush_before_reveal();
                take_page_notices()
            })
            .join()
            .unwrap();
            assert!(taken.is_empty(), "a flush before the reveal took {taken:#x?}");
            assert_eq!(FLUSHES_BEFORE_REVEAL[1].load(std::sync::atomic::Ordering::Relaxed) - before, 2);
        });
        assert!(take_page_notices().is_empty());
        notices.publish();
        assert_eq!(NOTICES_HELD_NOW.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(take_page_notices(), vec![0x7_0000_0000, 0x7_0001_0000]);
    }

    #[test]
    fn page_notices_outside_a_copy_and_of_a_copy_that_unwinds_are_not_lost() {
        let _g = isolate();
        take_page_notices();
        pages_mapped_later(&[(0x7_0002_0000, 3)]);
        assert_eq!(take_page_notices(), vec![0x7_0002_0000]);
        let unwound = std::panic::catch_unwind(|| {
            hold_notices(|| {
                pages_mapped_later(&[(0x7_0003_0000, 4)]);
                panic!("the copy's apply failed");
            })
        });
        assert!(unwound.is_err());
        assert_eq!(NOTICES_HELD_NOW.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(take_page_notices(), vec![0x7_0003_0000]);
        pages_mapped_later(&[(0x7_0004_0000, 5)]);
        assert_eq!(take_page_notices(), vec![0x7_0004_0000], "the thread holds no notices after the unwind");
    }

    #[test]
    fn an_urgent_retile_waits_for_a_copys_reveal_and_for_an_image() {
        let _g = isolate();
        take_page_notices();
        let mut store = Store::default();
        let id = laid_out_texture(&mut store, 0x7_1000_0000, 71, 256, 4);
        let e = store.entries.get_mut(&id).unwrap();
        e.mark(0, 0);
        assert!(e.from_memory() && e.reachable_dirty());
        assert!(take_urgent(id, e, || None).is_none());
        let ((), notices) = hold_notices(|| {
            pages_mapped_later(&[(0x7_1000_0000, 1)]);
            assert!(notices_held_now());
            assert!(take_urgent(id, e, || None).is_none());
        });
        drop(notices);
        assert!(!notices_held_now());
        assert!(e.reachable_dirty() && !e.queued() && e.retiles == 0, "a refused urgent retile leaves the entry as it was");
        assert_eq!(take_page_notices(), vec![0x7_1000_0000]);
    }

    #[test]
    fn a_card_write_names_only_the_level_written_though_a_coarser_one_waits_dirty() {
        let _isolation = isolate();
        let mut store = Store::default();
        let va = 0xb000_0000;
        let id = laid_out_texture(&mut store, va, 71, 1024, 11);
        let e = store.entries.get_mut(&id).unwrap();
        e.mark(0, 0);
        e.mark(1, 0);
        let (at, len) = e.source_span(0, 0).expect("level 0's span");
        let jobs = store.gpu_write_runs([(at, len)]);
        assert_eq!(jobs, vec![(id, vec![(0, 0, 1)])]);
        assert!(store.entries[&id].reachable_dirty(), "level 1 waits dirty, not queued");
    }

    #[test]
    fn a_reach_past_unheld_coarser_levels_retiles_them_in_the_same_job() {
        let _isolation = isolate();
        let before = retile_reach_stats::snapshot().gap_retiled;
        assert_eq!(with_uncovered_levels(&[(0, 0, 1)], 0..2, |_| true), vec![(0, 0, 1), (1, 0, 1)]);
        assert_eq!(
            with_uncovered_levels(&[(0, 0, 1), (3, 0, 1)], 0..5, |_| true),
            vec![(0, 0, 1), (1, 0, 1), (2, 0, 1), (3, 0, 1), (4, 0, 1)]
        );
        assert_eq!(retile_reach_stats::snapshot().gap_retiled - before, 4);
        assert_eq!(with_uncovered_levels(&[(0, 0, 1), (1, 0, 1)], 0..2, |_| true), vec![(0, 0, 1), (1, 0, 1)]);
        assert_eq!(with_uncovered_levels(&[(2, 0, 1)], 2..2, |_| true), vec![(2, 0, 1)]);
    }

    #[test]
    fn a_mapped_coarser_level_without_source_is_left_for_its_pages() {
        let _isolation = isolate();
        let mut asked = Vec::new();
        let runs = with_uncovered_levels(&[(0, 0, 1)], 0..3, |mip| {
            asked.push(mip);
            mip != 1
        });
        assert_eq!(runs, vec![(0, 0, 1), (2, 0, 1)]);
        assert_eq!(asked, vec![1, 2], "only the levels the job does not name are asked about");
    }
}

#[cfg(test)]
mod packed4_tests {
    use super::*;

    fn target(width: u64, height: u32, layers: u16) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array_size: layers,
            mip_levels: 1,
            format: PACKED4_DXGI,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0x1,
        }
    }

    #[test]
    fn a_plain_4_bit_render_target_gets_an_8_bit_render_target_stand_in() {
        let desc = ResourceDesc { mip_levels: 3, flags: 0x1 | 0x8, ..target(1280, 720, 2) };
        let proxy = packed4_desc(&desc).expect("a stand-in");
        assert_eq!(proxy.format, PACKED4_PROXY_DXGI);
        assert_eq!(proxy.flags, 0x1, "a render target and nothing else");
        assert_eq!(
            (proxy.dimension, proxy.width, proxy.height, proxy.depth_or_array_size, proxy.mip_levels, proxy.sample_count),
            (3, 1280, 720, 2, 3, 1),
        );
    }

    #[test]
    fn other_images_keep_their_format() {
        assert!(packed4_desc(&ResourceDesc { flags: 0, ..target(64, 64, 1) }).is_none(), "not a render target");
        assert!(packed4_desc(&ResourceDesc { format: 28, ..target(64, 64, 1) }).is_none(), "not 4-bit");
        assert!(packed4_desc(&ResourceDesc { sample_count: 4, ..target(64, 64, 1) }).is_none(), "multisampled");
        assert!(packed4_desc(&ResourceDesc { dimension: 4, ..target(64, 64, 1) }).is_none(), "3D");
    }

    #[test]
    fn the_4_bit_texels_start_aligned_after_the_8_bit_ones() {
        assert_eq!(packed4_layout(&target(1280, 720, 1)), (3_686_400, 3_686_400 + 1_843_200));
        assert_eq!(packed4_layout(&target(3, 3, 1)), (256, 256 + 20));
        assert_eq!(packed4_layout(&target(3, 3, 2)), (256, 256 + 36));
        assert_eq!(packed4_layout(&target(0, 0, 0)), (256, 256 + 4));
    }
}

#[cfg(test)]
mod defer_finer_tests {
    use super::defer_finer::NotDeferred;
    use super::*;
    use std::sync::atomic::Ordering;

    fn desc(flags: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width: 1024,
            height: 1024,
            depth_or_array_size: 1,
            mip_levels: 4,
            format: 71,
            sample_count: 1,
            sample_quality: 0,
            layout: 1,
            flags,
        }
    }

    fn texture(va: u64, flags: u32, named: u32) -> TrackedTexture {
        let e = TrackedTexture::new(va, &desc(flags));
        e.fill_dirty(0);
        e.named_from(named);
        e
    }

    fn take(
        e: &mut TrackedTexture,
        reach: SourceReach,
        floor: Result<u32, NotDeferred>,
    ) -> (Vec<(u32, u32, u32)>, bool) {
        let mut asked = false;
        let runs = e.take_dirty_with_defer(false, |_, _| reach, || {
            asked = true;
            floor
        });
        (runs, asked)
    }

    fn floor(e: &TrackedTexture) -> u32 {
        e.defer_floor.load(Ordering::Relaxed)
    }

    #[test]
    fn marks_of_a_level_no_slot_names_are_left_and_become_one_retile_once_it_is_named() {
        let mut e = texture(0x31_0000_0000, 0, 3);
        for _ in 0..3 {
            e.mark(0, 0);
            assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)).0, []);
            assert!(e.dirty_bit(0), "left, and dirty to every reader");
        }
        assert_eq!(floor(&e), 3);
        assert!(!e.reachable_dirty(), "nothing a take would retile");
        e.mark(0, 0);
        e.mark(1, 0);
        let (runs, asked) = take(&mut e, SourceReach::Whole, Err(NotDeferred::FloorUnknown));
        assert_eq!((runs, asked), (vec![], false));
        e.named_from(0);
        assert!(e.named_for_use(0, false), "levels left wait there: the caller queues it");
        assert_eq!(floor(&e), 0);
        assert!(e.reachable_dirty());
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(0)).0, [(0, 0, 1), (1, 0, 1)]);
        assert!(!e.any_dirty());
    }

    #[test]
    fn a_level_an_older_slot_still_names_is_retiled_whatever_the_latest_view_starts_at() {
        let mut e = texture(0x32_0000_0000, 0, 3);
        for mip in 0..3 {
            e.mark(mip, 0);
        }
        let (runs, asked) = take(&mut e, SourceReach::Whole, Ok(1));
        assert_eq!((runs, asked), (vec![(1, 0, 1), (2, 0, 1)], true));
        assert!(e.dirty_bit(0), "only the level under every slot is left");
        assert_eq!(floor(&e), 1);
        assert!(e.lower_defer(0));
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(0)).0, [(0, 0, 1)]);
        let mut e = texture(0x32_1000_0000, 0, 1);
        e.mark(0, 0);
        e.mark(2, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(u32::MAX)).0, [(2, 0, 1)]);
        assert_eq!(floor(&e), 1);
    }

    #[test]
    fn an_answer_under_the_floor_kept_retiles_the_levels_between_in_that_take() {
        let mut e = texture(0x33_0000_0000, 0, 2);
        e.mark(0, 0);
        e.mark(1, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(2)).0, []);
        e.named_from(3);
        e.mark(2, 0);
        let (runs, asked) = take(&mut e, SourceReach::Whole, Ok(1));
        assert_eq!((runs, asked), (vec![(1, 0, 1), (2, 0, 1)], true));
        assert!(e.dirty_bit(0) && floor(&e) == 1);
        assert!(!e.lower_defer(1), "the telling, applied late, finds nothing left there");
    }

    #[test]
    fn nothing_is_left_without_an_answer_or_of_a_texture_read_without_a_slot() {
        for why in [NotDeferred::FloorUnknown, NotDeferred::SlotRulesOff] {
            let mut e = texture(0x34_0000_0000, 0, 3);
            e.mark(0, 0);
            assert_eq!(take(&mut e, SourceReach::Whole, Err(why)), (vec![(0, 0, 1)], true));
            assert_eq!(floor(&e), 0);
        }
        for flags in [0x1, 0x2, 0x4] {
            let mut e = texture(0x34_1000_0000, flags, 3);
            e.mark(0, 0);
            assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)), (vec![(0, 0, 1)], false), "flags {flags:#x}");
        }
        let mut e = texture(0x34_2000_0000, 0, 3);
        e.whole = true;
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)), (vec![(0, 0, 1)], false));
        let mut e = texture(0x34_3000_0000, 0, 3);
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)).0, []);
        assert!(e.named_for_use(0, true));
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)), (vec![(0, 0, 1)], false));
        e.named_from(3);
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)), (vec![(0, 0, 1)], false));
        assert_eq!(e.deferrable(), Err(NotDeferred::DirectUse));
    }

    #[test]
    fn a_level_left_whose_pages_went_stays_dirty_until_they_return() {
        let mut e = texture(0x35_0000_0000, 0, 3);
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)).0, []);
        e.named_from(0);
        assert!(e.named_for_use(0, false));
        assert_eq!(take(&mut e, SourceReach::Unshown, Ok(0)).0, []);
        assert!(e.dirty_bit(0));
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(0)).0, [(0, 0, 1)]);

        let mut e = texture(0x35_1000_0000, 0, 0);
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(0)).0, [(0, 0, 1)]);
        assert!(e.is_retiled_whole(0, 0) && !e.dirty_bit(0));
        e.named_from(3);
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)).0, []);
        e.named_from(0);
        assert!(e.named_for_use(0, false));
        assert_eq!(take(&mut e, SourceReach::Unshown, Ok(0)).0, []);
        assert!(e.dirty_bit(0));
        let mut e = texture(0x35_2000_0000, 0, 3);
        e.mark(0, 0);
        assert_eq!(take(&mut e, SourceReach::Unshown, Ok(3)).0, []);
        assert!(e.dirty_bit(0));
    }

    #[test]
    fn a_card_write_clears_what_was_left() {
        let mut e = texture(0x36_0000_0000, 0, 3);
        e.mark(0, 0);
        e.mark(3, 0);
        assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)).0, [(3, 0, 1)]);
        assert_eq!(e.dirty_words(), [1], "left reads as dirty");
        e.fill_dirty(0);
        assert!(!e.dirty_bit(0));
    }

    #[test]
    fn a_view_from_a_level_left_queues_the_texture_before_its_slot_is_written() {
        let va = 0x37_0000_0000;
        let native = NativeImageHandle {
            image: Default::default(),
            format: Default::default(),
            width: 1024,
            height: 1024,
            depth: 1,
            mip_levels: 4,
            array_layers: 1,
            samples: 1,
            dimension: 3,
        };
        let id = {
            let mut e = texture(va, 0, 3);
            e.native = Some(native);
            e.owners = 1;
            e.mark(0, 0);
            assert_eq!(take(&mut e, SourceReach::Whole, Ok(3)).0, []);
            write_store().insert(e)
        };
        let claim = |mip| Claim { call: "a test's view", mip };
        assert!(ensure_reaching(va, &desc(0), 3, claim(3), false).is_some());
        {
            let store = read_store();
            assert!(!store.entries[&id].queued() && floor(&store.entries[&id]) == 3);
        }
        assert!(ensure_reaching(va, &desc(0), 0, claim(0), false).is_some());
        let mut store = write_store();
        let e = store.entries.get_mut(&id).expect("the entry");
        assert!(e.queued(), "in the queue the next prologue takes");
        assert_eq!(floor(e), 0);
        assert_eq!(take(e, SourceReach::Whole, Ok(0)).0, [(0, 0, 1)]);
        store.entries.remove(&id);
    }
}
