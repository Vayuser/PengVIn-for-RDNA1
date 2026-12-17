//! Lock order: `g_tex_mip_lock -> gate -> model handles -> model queue`; `gate -> views registry -> set 0 slots -> release_slots view shard -> slot map shard -> split-heap dirty blocks -> host registry`.
//! The cached levels' table comes before the model's handles; the other per-handle tables and counters are leaves.
//! A blocking `level` read must hold no `Recorded`, lane submit lock or `clocks.prologue`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use pengvin_probe::{Mutex, MutexGuard};

use pengvin_formats::texture::{Layout, Texture};

pub use crate::d3d12x::host_textures::Counts as HostCounts;
pub use crate::d3d12x::host_textures::readback::{Plain, PlainLayout, ReadError};
pub use crate::d3d12x::streamed_textures::handles::{HANDLE, is_handle};
pub use crate::d3d12x::streamed_textures::kept::{Content, Room, Stats as KeptStats};
pub use crate::d3d12x::streamed_textures::{Destination, Hold, Kind, Premise, Range, Unshown, UnshownWhy};

use crate::d3d12x::descriptors::handle_views::HandleView;
use crate::d3d12x::descriptors::handle_views::card::CardViews;
use crate::d3d12x::descriptors::handle_views::native::NativeViews;
use crate::d3d12x::descriptors::handle_views::seam::{Card, HandleViews};
use crate::d3d12x::descriptors::slot;
use crate::d3d12x::host_textures::send::{Recorded, Sent, Shows};
use crate::d3d12x::host_textures::{HostTexture, HostTextures, Model, Shown, pieces, readback};
use crate::vk::ffi::VkCommandBuffer;
use crate::vk::image::{NativeImageDesc, dxgi_format_info};
use crate::vk::retile::GpuRetiler;

/// The console description of a texture, 56 bytes (a D3D12 resource description).
pub type Desc = [u32; 14];


static FRONT: OnceLock<Box<dyn Facade>> = OnceLock::new();

fn front() -> Option<&'static dyn Facade> {
    FRONT.get().map(|f| &**f)
}

fn front_asserted(entry: &str) -> Option<&'static dyn Facade> {
    let front = front();
    debug_assert!(
        front.is_some(),
        "streamed::{entry} before streamed::start: the install checks streamed::started() first"
    );
    front
}

pub fn start() -> Result<(), String> {
    if FRONT.get().is_some() {
        return Ok(());
    }
    let backend = crate::d3d12x::backend::get().ok_or("no Vulkan backend")?;
    backend.retiler().ok_or("no compute retiler")?;
    let ctx = backend.ctx;
    let front: Box<dyn Facade> = match &backend.descriptors {
        crate::d3d12x::descriptors::DescriptorBackend::Indexed(indexed) => {
            let views = HandleViews::after_lists(CardViews::new(ctx, indexed));
            let hosts = HostTextures::after_submissions(ctx);
            let front = Front::new(hosts, views, range_shape).making_by(maker());
            front.keep(kept_cap(), true, card_room);
            Box::new(front)
        }
        crate::d3d12x::descriptors::DescriptorBackend::Native(native) => {
            let views =
                HandleViews::native_after_lists(NativeViews::new(ctx, native, native.host_gfx()));
            let hosts = HostTextures::after_submissions(ctx);
            let front = Front::new(hosts, views, range_shape).making_by(maker());
            front.keep(kept_cap(), false, card_room);
            Box::new(front)
        }
    };
    let _ = FRONT.set(front);
    Ok(())
}

pub fn started() -> bool {
    FRONT.get().is_some()
}

pub(crate) fn retry_pins() {
    if let Some(front) = front() {
        front.retry_pins();
    }
}

pub(crate) fn footprint() -> Option<(crate::vk::texture_heap::Stats, u64)> {
    let front = front()?;
    Some((front.heap_stats(), front.model().read_bytes()))
}

pub(crate) fn trim_heap(heap: u32, urgent: bool) -> bool {
    front().is_some_and(|front| front.trim_heap(heap, urgent))
}

type Unmade = (u64, u64, Arc<HostTexture>);

enum Maker {
    Here,
    Worker(std::sync::mpsc::Sender<Unmade>),
}

fn maker() -> Maker {
    let (send, taken) = std::sync::mpsc::channel::<Unmade>();
    let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "streamed textures", 0, move || {
        crate::topology::pin_background_worker();
        for (handle, change, texture) in taken {
            if let Some(front) = front() {
                front.made(handle, change, &texture);
            }
        }
    });
    match spawned {
        Ok(_) => Maker::Worker(send),
        Err(why) => {
            tracing::warn!(%why, "streamed: no textures' worker; a change that waits for no read has its image made by the thread that issues it");
            Maker::Here
        }
    }
}

fn kept_cap() -> u64 {
    crate::d3d12x::streamed_textures::kept::cap_of(crate::settings::settings().kept_mb.get())
}

fn kept_bytes(texture: &HostTexture) -> Option<u64> {
    // A texture a submitted recording left something out of is never shown: not kept or given,
    // so its content is read again.
    Some(texture.bytes()).filter(|&b| b > 0 && !texture.unwritten())
}

fn kept_given(texture: &HostTexture) -> bool {
    matches!(texture.shown(), Shown::Submitted | Shown::Made) && !texture.unwritten()
}

fn card_room(hosts: &HostTextures) -> Option<Room> {
    use crate::vk::ffi::VK_MEMORY_HEAP_DEVICE_LOCAL_BIT;
    let ctx = hosts.ctx();
    let props = &ctx.memory_properties;
    let heaps = &props.memoryHeaps[..props.memoryHeapCount as usize];
    let heap = (0..heaps.len())
        .filter(|&h| heaps[h].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT != 0)
        .max_by_key(|&h| heaps[h].size)?;
    let (target, used) = ctx.heap_budget(heap as u32)?;
    if target == 0 {
        return None;
    }
    let blocks = hosts.heap().stats();
    Some(Room {
        used,
        target,
        reserve: crate::d3d12x::accounts::vram_reserve_bytes(target),
        heaps: blocks.block_bytes,
        taken: blocks.used_bytes,
    })
}


#[derive(Clone, Debug)]
pub struct Shape {
    pub dxgi: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub levels: u32,
    pub slices: u32,
    pub cube: bool,
    pub volume: bool,
    pub size: u64,
    pub(crate) full: NativeImageDesc,
}

impl Shape {
    pub fn plain(&self, level: u32, slice: u32) -> Result<PlainLayout, ReadError> {
        let info = dxgi_format_info(self.dxgi).ok_or(ReadError::Format {
            dxgi: self.dxgi,
            why: "no format information",
        })?;
        readback::plain(&self.full, &info, self.full.usage, 0, level, slice)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShapeError {
    Dimension(u32),
    Format(u32),
    Layout(String),
}

pub fn shape(desc: &Desc) -> Result<Shape, ShapeError> {
    describe(desc).map(|(shape, _)| shape)
}

pub fn can_hold(desc: &Desc) -> bool {
    describe(desc).is_ok()
}

fn resource_desc(desc: &Desc) -> crate::resource::ResourceDesc {
    // SAFETY: 56 bytes of a description of integers into one.
    unsafe {
        desc.as_ptr()
            .cast::<crate::resource::ResourceDesc>()
            .read_unaligned()
    }
}

fn shaped(desc: &Desc) -> Result<(Shape, Arc<Layout>), ShapeError> {
    let (shape, console) = describe(desc)?;
    Ok((shape, shared_layout(console)))
}

fn describe(desc: &Desc) -> Result<(Shape, Arc<Texture>), ShapeError> {
    use crate::vk::ffi::VK_SAMPLE_COUNT_1_BIT;
    let d = resource_desc(desc);
    let (line, volume) = match d.dimension {
        2 => (true, false),
        3 => (false, false),
        4 => (false, true),
        other => return Err(ShapeError::Dimension(other)),
    };
    if d.sample_count > VK_SAMPLE_COUNT_1_BIT {
        return Err(ShapeError::Layout(format!(
            "{} samples: a streamed texture has one",
            d.sample_count
        )));
    }
    let dxgi = crate::vk::image::resource_format(d.format, d.flags);
    if dxgi_format_info(dxgi).is_none() {
        return Err(ShapeError::Format(d.format));
    }
    let width = u32::try_from(d.width)
        .ok()
        .filter(|&w| w > 0)
        .ok_or_else(|| ShapeError::Layout(format!("width {}", d.width)))?;
    let height = if line { 1 } else { d.height.max(1) };
    let pieces = u32::from(d.depth_or_array_size.max(1));
    let levels = u32::from(d.mip_levels);
    if levels == 0 {
        return Err(ShapeError::Layout("no level count".into()));
    }
    let mut full = if volume {
        NativeImageDesc::tex3d(dxgi, width, height, pieces, levels)
    } else if line {
        NativeImageDesc {
            image_type: crate::vk::ffi::VK_IMAGE_TYPE_1D,
            ..NativeImageDesc::tex2d_array(dxgi, width, 1, pieces, levels)
        }
    } else {
        NativeImageDesc::tex2d_array(dxgi, width, height, pieces, levels)
    };
    full.is_cube = !volume && !line && pieces >= 6 && width == height;
    let console = crate::resource::texture_layout(&d)
        .ok_or_else(|| ShapeError::Layout("the layout library gives none".into()))?;
    let layout = one_plane(&console)?;
    if layout.desc.mips != levels {
        return Err(ShapeError::Layout(format!(
            "{} levels in the console layout, {levels} in the description",
            layout.desc.mips
        )));
    }
    let shape = Shape {
        dxgi,
        width,
        height,
        depth: if volume { pieces } else { 1 },
        levels,
        slices: if volume { 1 } else { pieces },
        cube: full.is_cube,
        volume,
        size: layout.size,
        full,
    };
    Ok((shape, console))
}

fn shifted_layout(desc: &Desc, first: u32) -> Result<Arc<Layout>, ShapeError> {
    let mut d = resource_desc(desc);
    if first >= u32::from(d.mip_levels) {
        return Err(ShapeError::Layout(format!(
            "shifted by {first}: past its {} levels",
            d.mip_levels
        )));
    }
    d.width = (d.width >> first).max(1);
    d.height = (d.height >> first).max(1);
    d.mip_levels -= first as u16;
    let console = crate::resource::texture_layout(&d).ok_or_else(|| {
        ShapeError::Layout(format!("the layout library gives none shifted by {first}"))
    })?;
    one_plane(&console)?;
    Ok(shared_layout(console))
}

fn one_plane(console: &Texture) -> Result<&Layout, ShapeError> {
    let [plane] = console.planes.as_slice() else {
        return Err(ShapeError::Layout(format!(
            "{} planes: a host texture has one",
            console.planes.len()
        )));
    };
    Ok(&plane.layout)
}

fn shared_layout(console: Arc<Texture>) -> Arc<Layout> {
    thread_local! {
        static PLANES: std::cell::RefCell<[Option<(Arc<Texture>, Arc<Layout>)>; 64]> =
            const { std::cell::RefCell::new([const { None }; 64]) };
    }
    PLANES.with_borrow_mut(|cache| {
        let address = Arc::as_ptr(&console).addr();
        let index = ((address >> 5) ^ (address >> 11)) % cache.len();
        let slot = &mut cache[index];
        if let Some((known, layout)) = slot
            && Arc::ptr_eq(known, &console)
        {
            return layout.clone();
        }
        let layout = Arc::new(console.planes[0].layout.clone());
        *slot = Some((console, layout.clone()));
        layout
    })
}

pub(crate) struct RangeShape {
    pub(crate) shape: Shape,
    pub(crate) layout: Arc<Layout>,
    pub(crate) shift: u32,
}

fn range_shape(range: &Range) -> Result<RangeShape, ShapeError> {
    // A whole range's levels from `first` are a prefix of the full layout (smallest levels first per slice),
    // but where the title views the range shifted, its bytes are the shifted description's image.
    if matches!(range.kind, Kind::Whole) && range.shifted && range.first > 0 {
        return Ok(RangeShape {
            shape: shape(&range.desc)?,
            layout: shifted_layout(&range.desc, range.first)?,
            shift: range.first,
        });
    }
    let (shape, layout) = shaped(&range.desc)?;
    Ok(RangeShape {
        shape,
        layout,
        shift: 0,
    })
}


pub fn hand_out(range: &Range) -> u64 {
    front().map_or(HANDLE, |f| f.hand_out(range))
}

pub fn set_levels(handle: u64, first: u32) {
    if let Some(f) = front_asserted("set_levels") {
        f.set_levels(handle, first)
    }
}

pub fn hand_out_named(range: &Range, content: Content) -> u64 {
    front().map_or(HANDLE, |f| f.hand_out_named(range, content))
}

pub fn wants_reads(handle: u64) -> bool {
    front().is_none_or(|f| f.wants_reads(handle))
}

pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    front()
        .expect("streamed::read_into before streamed::start: the install checks streamed::started() first")
        .read_into(handle, offset, len)
}

pub fn issued(handle: u64) {
    if let Some(f) = front_asserted("issued") {
        f.issued(handle)
    }
}

pub fn reads_pending(handle: u64) -> bool {
    front().is_some_and(|f| f.model().reads_pending(handle))
}

pub fn shown(handle: u64) -> Option<u32> {
    front()?.model().shown(handle).map(|(first, _)| first)
}

pub fn kind(handle: u64) -> Option<Kind> {
    front()?.model().kind(handle)
}

pub fn release(handle: u64) {
    if let Some(f) = front_asserted("release") {
        f.release(handle)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Loaded<'a> {
    pub texture: usize,
    pub desc: Desc,
    pub bytes: &'a [u8],
    pub row_prefix: usize,
}

pub fn hand_out_loaded(loaded: &Loaded) -> u64 {
    front().map_or(HANDLE, |f| f.hand_out_loaded(loaded))
}


pub fn destination(at: usize, len: usize) -> Destination {
    front().map_or(Destination::Title, |f| f.model().destination(at, len))
}

pub fn landed(into: Destination, ok: bool) {
    match front() {
        Some(f) => f.landed(into, ok),
        None => debug_assert!(!matches!(into, Destination::Buffer(_))),
    }
}


pub fn level(handle: u64, level: u32, slice: u32) -> Result<Plain, ReadError> {
    match front() {
        Some(f) => f.level(handle, level, slice),
        None => Err(ReadError::NotShown { handle }),
    }
}

pub fn try_level(handle: u64, level: u32, slice: u32) -> Result<Option<Plain>, ReadError> {
    match front() {
        Some(f) => f.try_level(handle, level, slice),
        None => Err(ReadError::NotShown { handle }),
    }
}

pub fn cached_level0(handle: u64) -> Result<Arc<Plain>, ReadError> {
    match front() {
        Some(f) => f.cached_level0(handle),
        None => Err(ReadError::NotShown { handle }),
    }
}

pub fn row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    front()?.row_prefix(handle, len)
}


pub(crate) fn publish_view(view: &HandleView, at: u64) -> Option<[u32; 8]> {
    front()?.publish_view(view, at)
}

/// What a resource object asked at a handle is (device method 0x428, `resource::create_at_address`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtHandle {
    Mip,
    /// A live loaded handle: the title promotes a loaded texture it placed with no object (`tex_ensure_d3d_resource_at_address` 0x56F7FC0); the object is the Store path's at `memory`.
    Loaded { memory: u64 },
    Refused,
    Dead,
}

pub(crate) fn at_handle(handle: u64) -> AtHandle {
    front().map_or(AtHandle::Dead, |f| f.at_handle(handle))
}

pub(crate) fn queued() -> bool {
    front().is_some_and(|f| f.queued())
}

pub(crate) fn record(retiler: &GpuRetiler, cmd: VkCommandBuffer) -> Recorded<'static> {
    front()
        .expect("streamed::record before streamed::start")
        .record(retiler, cmd)
}

pub(crate) fn submitted(recorded: Recorded<'_>) -> (Sent, Shows) {
    front()
        .expect("streamed::submitted before streamed::start")
        .submitted(recorded)
}

/// The shows of handles that show no texture yet (their views read the placeholder), then the
/// rest.
pub(crate) fn first_shows(shows: Shows) -> (Shows, Shows) {
    front()
        .expect("streamed::first_shows before streamed::start")
        .first_shows(shows)
}

pub(crate) fn make_shows(shows: Shows, pending: bool) {
    front()
        .expect("streamed::make_shows before streamed::start")
        .make_shows(shows, pending)
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reader {
    Fill,
    BcLevel0,
    WindLevels,
    RowsFromMemory,
    Ramp,
    ReadbackOnce,
    GpuAddress,
}

impl Reader {
    pub const ALL: [Reader; 7] = [
        Reader::Fill,
        Reader::BcLevel0,
        Reader::WindLevels,
        Reader::RowsFromMemory,
        Reader::Ramp,
        Reader::ReadbackOnce,
        Reader::GpuAddress,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Reader::Fill => "fill",
            Reader::BcLevel0 => "bc_level0",
            Reader::WindLevels => "wind_levels",
            Reader::RowsFromMemory => "rows",
            Reader::Ramp => "ramp",
            Reader::ReadbackOnce => "readback_once",
            Reader::GpuAddress => "gpu_address",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Note {
    MipAtReader(Reader),
    StaleAtReader(Reader),
    LevelMeasures { reader: Reader },
    NotForReader(Reader),
    TrackedLoadedOnStore,
    LoadedNoShapeOnStore,
    Format121To124 { dxgi: u32 },
    /// A resource object asked at a mip handle (class description byte 0xC bit 0x10 set): given none.
    ObjectAtMip,
}

pub fn note(what: Note) {
    if let Some(f) = front_asserted("note") {
        f.note(what)
    }
}

pub const REFUSALS: [&str; 6] = [
    "not_shown",
    "unsent",
    "not_held",
    "no_slice",
    "format",
    "card",
];

fn refusal(e: &ReadError) -> usize {
    match e {
        ReadError::NotShown { .. } => 0,
        ReadError::Unsent { .. } => 1,
        ReadError::NotHeld { .. } => 2,
        ReadError::NoSlice { .. } => 3,
        ReadError::Format { .. } => 4,
        ReadError::Card(_) => 5,
    }
}

pub const NO_TEXTURE: [&str; 2] = ["shape", "card"];

pub const VIEWS_REFUSED: [&str; 5] = ["shape", "buffer", "storage", "samples", "levels"];

pub const STUCK: [&str; 10] = [
    "dead",
    "no_texture",
    "not_issued",
    "reads",
    "no_change",
    "queued",
    "recorded",
    "submitted",
    "made",
    "left_out",
];

pub const STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub handed_out: [u64; 3],
    pub no_texture: [u64; 2],
    pub no_shape: Vec<(String, u64)>,
    pub released: u64,
    pub reads_asked: u64,
    pub issued: u64,
    pub set_levels: u64,
    pub mip_at_reader: [u64; 7],
    pub stale_at_reader: [u64; 7],
    pub level_measures: [u64; 7],
    pub not_for_reader: [u64; 7],
    pub reads: u64,
    pub reads_flushed: u64,
    pub not_yet: u64,
    pub refused: [u64; 6],
    pub tracked_loaded_on_store: u64,
    pub loaded_no_shape_on_store: u64,
    pub mip_no_shape: u64,
    pub formats_121_124: u64,
    pub objects_at_mip: u64,
    pub objects_at_loaded: u64,
    pub exhausted: u64,
    pub clamped: u64,
    pub shows: u64,
    pub repointed: u64,
    pub repointed_pending: Option<u64>,
    pub stale_shows: u64,
    pub late_shows: u64,
    pub stale_views: u64,
    pub placeholders: u64,
    pub keys_max: usize,
    pub keys_sum: usize,
    pub unshown_handles: usize,
    pub unshown_views: usize,
    pub released_unshown: u64,
    pub released_unshown_why: [u64; 7],
    pub released_unshown_life: [u64; 3],
    pub arm: Vec<(&'static str, u64)>,
    pub premises: [u64; 7],
    pub buffered: u64,
    pub freed_refused: u64,
    pub past_graves: u64,
    pub kept: Option<KeptStats>,
    pub hosts: HostCounts,
    pub heap_blocks: u64,
    pub heap_bytes: u64,
    pub heap_used_bytes: u64,
    pub heap_empty_bytes: u64,
    pub heap_reclaimable_bytes: u64,
    pub heap_trimmed_bytes: u64,
    pub heap_own_bytes: u64,
    pub staging: crate::d3d12x::host_textures::StagingStats,
    pub read_bytes: u64,
    pub grave_bytes: u64,
    pub read_blocks: crate::d3d12x::streamed_textures::spare::Counts,
    pub prefix_bytes: u64,
    pub level0_bytes: u64,
    pub loaded_title_bytes: u64,
    pub partial_shows: u64,
    pub views_unmade: u64,
    pub views_null: u64,
    pub views_refused: [u64; 5],
    pub waiting: u64,
    pub stuck: [u64; 10],
}

impl Stats {
    pub fn line(&self) -> String {
        let mut s = String::from("stats: streamed");
        let mut put = |name: &str, value: &dyn std::fmt::Display| {
            let _ = write!(s, " {name}={value}");
        };
        for (i, name) in ["whole", "in_place", "loaded"].iter().enumerate() {
            put(name, &self.handed_out[i]);
        }
        for (i, why) in NO_TEXTURE.iter().enumerate() {
            put(&format!("no_texture_{why}"), &self.no_texture[i]);
        }
        let no_shape: Vec<String> = self.no_shape.iter().map(|(k, n)| format!("{k}:{n}")).collect();
        put("no_shape", &if no_shape.is_empty() { "none".to_string() } else { no_shape.join(",") });
        put("released", &self.released);
        put("reads_asked", &self.reads_asked);
        put("issued", &self.issued);
        put("set_levels", &self.set_levels);
        for (i, r) in Reader::ALL.iter().enumerate() {
            put(&format!("mip_at_{}", r.name()), &self.mip_at_reader[i]);
        }
        for (i, r) in Reader::ALL.iter().enumerate() {
            put(&format!("stale_at_{}", r.name()), &self.stale_at_reader[i]);
        }
        for (i, r) in Reader::ALL.iter().enumerate() {
            put(
                &format!("level_measures_{}", r.name()),
                &self.level_measures[i],
            );
        }
        for (i, r) in Reader::ALL.iter().enumerate() {
            put(&format!("not_for_{}", r.name()), &self.not_for_reader[i]);
        }
        put("reads", &self.reads);
        put("flushed", &self.reads_flushed);
        put("not_yet", &self.not_yet);
        for (i, why) in REFUSALS.iter().enumerate() {
            put(&format!("refused_{why}"), &self.refused[i]);
        }
        put("tracked_loaded_on_store", &self.tracked_loaded_on_store);
        put("loaded_no_shape_on_store", &self.loaded_no_shape_on_store);
        put("mip_no_shape", &self.mip_no_shape);
        put("objects_at_mip", &self.objects_at_mip);
        put("objects_at_loaded", &self.objects_at_loaded);
        put("exhausted", &self.exhausted);
        put("formats_121_124", &self.formats_121_124);
        put("clamped", &self.clamped);
        put("shows", &self.shows);
        put("repointed", &self.repointed);
        match self.repointed_pending {
            Some(n) => put("repointed_pending", &n),
            None => put("repointed_pending", &"unmeasured"),
        }
        put("stale_shows", &self.stale_shows);
        put("late_shows", &self.late_shows);
        put("stale_views", &self.stale_views);
        put("placeholders", &self.placeholders);
        put("keys_max", &self.keys_max);
        put("keys_sum", &self.keys_sum);
        put("unshown_handles", &self.unshown_handles);
        put("unshown_views", &self.unshown_views);
        put("released_unshown", &self.released_unshown);
        for (i, u) in UnshownWhy::ALL.iter().enumerate() {
            put(&format!("released_unshown_{}", u.name()), &self.released_unshown_why[i]);
        }
        for (i, life) in ["under_1s", "under_10s", "longer"].iter().enumerate() {
            put(&format!("released_unshown_{life}"), &self.released_unshown_life[i]);
        }
        for (name, n) in &self.arm {
            put(name, n);
        }
        for (i, p) in Premise::ALL.iter().enumerate() {
            put(
                &format!("premise_{}", p.name().replace(' ', "_")),
                &self.premises[i],
            );
        }
        put("buffered", &self.buffered);
        put("freed_refused", &self.freed_refused);
        put("past_graves", &self.past_graves);
        match &self.kept {
            None => put("kept", &"off"),
            Some(k) => {
                put("kept", &k.kept);
                put("kept_mb", &(k.kept_bytes >> 20));
                put("kept_limit_mb", &(k.limit >> 20));
                put("kept_from_kept", &k.from_kept);
                put("kept_from_shown", &k.from_shown);
                put("kept_not_found", &k.not_found);
                put("kept_shown_not_shared", &k.shown_not_shared);
                put("kept_other_desc", &k.other_desc);
                put("kept_unwritten", &k.unwritten);
                put("kept_unsubmitted", &k.unsubmitted);
                put("kept_entered", &k.entered);
                put("kept_superseded", &k.superseded);
                put("kept_not_indexed", &k.not_indexed);
                put("kept_kept", &k.kept_entered);
                put("kept_dropped", &k.dropped);
                put("kept_dropped_mb", &(k.dropped_bytes >> 20));
                put("kept_no_budget", &k.no_budget);
            }
        }
        let h = &self.hosts;
        put("textures", &(h.made - h.destroyed));
        let mb = |bytes: u64| bytes >> 20;
        put("textures_mb", &mb(h.texture_bytes));
        put("retiring_mb", &mb(h.retiring_bytes));
        put("heap_blocks", &self.heap_blocks);
        put("heap_mb", &mb(self.heap_bytes));
        put("heap_used_mb", &mb(self.heap_used_bytes));
        put("heap_empty_mb", &mb(self.heap_empty_bytes));
        put("heap_reclaimable_mb", &mb(self.heap_reclaimable_bytes));
        put("heap_trimmed_mb", &mb(self.heap_trimmed_bytes));
        put("heap_own_mb", &mb(self.heap_own_bytes));
        put("staged_mb", &mb(h.staged_live_bytes));
        put("staging_blocks", &self.staging.blocks);
        put("staging_mb", &mb(self.staging.block_bytes));
        put("staging_used_mb", &mb(self.staging.used_bytes));
        put("staging_own", &self.staging.own);
        put("staging_own_mb", &mb(self.staging.own_bytes));
        put("staging_allocs", &self.staging.allocs);
        put("staging_frees", &self.staging.frees);
        put("read_mb", &mb(self.read_bytes));
        put("graves_mb", &mb(self.grave_bytes));
        put("read_blocks_made", &self.read_blocks.made);
        put("read_blocks_taken", &self.read_blocks.taken);
        put("read_blocks_freed", &self.read_blocks.freed);
        put("read_blocks_kept_mb", &mb(self.read_blocks.kept_bytes));
        put("prefix_mb", &mb(self.prefix_bytes));
        put("level0_mb", &mb(self.level0_bytes));
        put("loaded_title_mb", &mb(self.loaded_title_bytes));
        put("staged_live", &h.staged_live);
        put("unstaged", &h.unstaged);
        put("uploads", &h.uploads);
        put("copies", &h.copies);
        put("not_recorded", &h.not_recorded);
        put("unshown", &h.unshown);
        put("read_waits", &h.read_waits);
        put("partial_shows", &self.partial_shows);
        put("views_unmade", &self.views_unmade);
        put("views_null", &self.views_null);
        for (i, why) in VIEWS_REFUSED.iter().enumerate() {
            put(&format!("view_refused_{why}"), &self.views_refused[i]);
        }
        put("waiting", &self.waiting);
        put("stuck", &self.stuck.iter().sum::<u64>());
        for (i, why) in STUCK.iter().enumerate() {
            put(&format!("stuck_{why}"), &self.stuck[i]);
        }
        s
    }
}

pub fn stats() -> Stats {
    front().map_or_else(Stats::default, |f| f.stats())
}

pub(crate) fn window_line() -> Option<String> {
    started().then(|| stats().line())
}

fn locked<X>(lock: &Mutex<X>) -> MutexGuard<'_, X> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

struct Shaped {
    full: NativeImageDesc,
    layout: Arc<Layout>,
    shift: u32,
}

#[derive(Default)]
struct Counts {
    handed_out: [AtomicU64; 3],
    no_texture: [AtomicU64; 2],
    released_unshown_why: [AtomicU64; 7],
    released_unshown_life: [AtomicU64; 3],
    no_shape: Mutex<std::collections::HashMap<(char, u32), u64>>,
    released: AtomicU64,
    reads_asked: AtomicU64,
    issued: AtomicU64,
    set_levels: AtomicU64,
    mip_at_reader: [AtomicU64; 7],
    stale_at_reader: [AtomicU64; 7],
    level_measures: [AtomicU64; 7],
    not_for_reader: [AtomicU64; 7],
    reads: AtomicU64,
    reads_flushed: AtomicU64,
    not_yet: AtomicU64,
    refused: [AtomicU64; 6],
    tracked_loaded_on_store: AtomicU64,
    loaded_no_shape_on_store: AtomicU64,
    mip_no_shape: AtomicU64,
    formats_121_124: AtomicU64,
    objects_at_mip: AtomicU64,
    objects_at_loaded: AtomicU64,
    exhausted: AtomicU64,
    views_null: AtomicU64,
    prefix_bytes: AtomicU64,
    level0_bytes: AtomicU64,
    loaded_title_bytes: AtomicU64,
}

impl Counts {
    fn note(&self, what: Note) {
        let of = |r: Reader| Reader::ALL.iter().position(|&x| x == r).unwrap_or(0);
        let at = match what {
            Note::MipAtReader(r) => &self.mip_at_reader[of(r)],
            Note::StaleAtReader(r) => &self.stale_at_reader[of(r)],
            Note::LevelMeasures { reader } => &self.level_measures[of(reader)],
            Note::NotForReader(r) => &self.not_for_reader[of(r)],
            Note::TrackedLoadedOnStore => &self.tracked_loaded_on_store,
            Note::LoadedNoShapeOnStore => &self.loaded_no_shape_on_store,
            Note::Format121To124 { .. } => &self.formats_121_124,
            Note::ObjectAtMip => &self.objects_at_mip,
        };
        at.fetch_add(1, Relaxed);
    }
}

fn add(at: &AtomicU64) {
    at.fetch_add(1, Relaxed);
}

fn load<const N: usize>(at: &[AtomicU64; N]) -> [u64; N] {
    std::array::from_fn(|i| at[i].load(Relaxed))
}

pub(crate) trait Facade: Send + Sync {
    fn model(&self) -> &Model;
    fn hand_out(&self, range: &Range) -> u64;
    fn set_levels(&self, handle: u64, first: u32);
    fn hand_out_named(&self, range: &Range, content: Content) -> u64;
    fn wants_reads(&self, handle: u64) -> bool;
    fn read_into(&self, handle: u64, offset: u64, len: u64) -> *mut u8;
    fn issued(&self, handle: u64);
    fn made(&self, handle: u64, change: u64, texture: &HostTexture);
    fn release(&self, handle: u64);
    fn hand_out_loaded(&self, loaded: &Loaded) -> u64;
    fn landed(&self, into: Destination, ok: bool);
    fn level(&self, handle: u64, level: u32, slice: u32) -> Result<Plain, ReadError>;
    fn try_level(&self, handle: u64, level: u32, slice: u32) -> Result<Option<Plain>, ReadError>;
    fn cached_level0(&self, handle: u64) -> Result<Arc<Plain>, ReadError>;
    fn row_prefix(&self, handle: u64, len: usize) -> Option<Arc<[u8]>>;
    fn publish_view(&self, view: &HandleView, at: u64) -> Option<[u32; 8]>;
    fn at_handle(&self, handle: u64) -> AtHandle;
    fn queued(&self) -> bool;
    fn record(&self, retiler: &GpuRetiler, cmd: VkCommandBuffer) -> Recorded<'_>;
    fn submitted(&self, recorded: Recorded<'_>) -> (Sent, Shows);
    fn make_shows(&self, shows: Shows, pending: bool);
    fn first_shows(&self, shows: Shows) -> (Shows, Shows);
    fn note(&self, what: Note);
    fn stats(&self) -> Stats;
    fn retry_pins(&self);
    fn heap_stats(&self) -> crate::vk::texture_heap::Stats;
    fn trim_heap(&self, heap: u32, urgent: bool) -> bool;
}

impl<C: Card<Texture = HostTexture>> Facade for Front<C> {
    fn model(&self) -> &Model {
        &self.model
    }
    fn hand_out(&self, range: &Range) -> u64 {
        Front::hand_out(self, range)
    }
    fn set_levels(&self, handle: u64, first: u32) {
        Front::set_levels(self, handle, first)
    }
    fn hand_out_named(&self, range: &Range, content: Content) -> u64 {
        Front::hand_out_named(self, range, content)
    }
    fn wants_reads(&self, handle: u64) -> bool {
        Front::wants_reads(self, handle)
    }
    fn read_into(&self, handle: u64, offset: u64, len: u64) -> *mut u8 {
        Front::read_into(self, handle, offset, len)
    }
    fn issued(&self, handle: u64) {
        Front::issued(self, handle)
    }
    fn made(&self, handle: u64, change: u64, texture: &HostTexture) {
        Front::made(self, handle, change, texture)
    }
    fn release(&self, handle: u64) {
        Front::release(self, handle)
    }
    fn hand_out_loaded(&self, loaded: &Loaded) -> u64 {
        Front::hand_out_loaded(self, loaded)
    }
    fn landed(&self, into: Destination, ok: bool) {
        Front::landed(self, into, ok)
    }
    fn level(&self, handle: u64, level: u32, slice: u32) -> Result<Plain, ReadError> {
        Front::level(self, handle, level, slice)
    }
    fn try_level(&self, handle: u64, level: u32, slice: u32) -> Result<Option<Plain>, ReadError> {
        Front::try_level(self, handle, level, slice)
    }
    fn cached_level0(&self, handle: u64) -> Result<Arc<Plain>, ReadError> {
        Front::cached_level0(self, handle)
    }
    fn row_prefix(&self, handle: u64, len: usize) -> Option<Arc<[u8]>> {
        Front::row_prefix(self, handle, len)
    }
    fn publish_view(&self, view: &HandleView, at: u64) -> Option<[u32; 8]> {
        Front::publish_view(self, view, at)
    }
    fn at_handle(&self, handle: u64) -> AtHandle {
        Front::at_handle(self, handle)
    }
    fn queued(&self) -> bool {
        self.model.queued()
    }
    fn record(&self, retiler: &GpuRetiler, cmd: VkCommandBuffer) -> Recorded<'_> {
        Front::record(self, retiler, cmd)
    }
    fn submitted(&self, recorded: Recorded<'_>) -> (Sent, Shows) {
        Front::submitted(self, recorded)
    }
    fn make_shows(&self, shows: Shows, pending: bool) {
        Front::make_shows(self, shows, pending)
    }
    fn first_shows(&self, shows: Shows) -> (Shows, Shows) {
        shows.split(|handle| !self.views.showing(handle))
    }
    fn note(&self, what: Note) {
        self.counts.note(what)
    }
    fn stats(&self) -> Stats {
        Front::stats(self)
    }
    fn retry_pins(&self) {
        self.views.retry_pins();
    }
    fn heap_stats(&self) -> crate::vk::texture_heap::Stats {
        self.hosts.heap().stats()
    }
    fn trim_heap(&self, heap: u32, urgent: bool) -> bool {
        let mut freed = 0;
        while freed < 64 << 20 && self.hosts.heap().trim_one(heap, urgent) {
            freed += crate::vk::texture_heap::BLOCK;
        }
        freed != 0
    }
}

pub(crate) struct Front<C: Card<Texture = HostTexture>> {
    model: Model,
    hosts: Arc<HostTextures>,
    views: HandleViews<C>,
    shape: fn(&Range) -> Result<RangeShape, ShapeError>,
    gate: Mutex<()>,
    shaped: Mutex<HashMap<u64, Shaped>>,
    prefixes: Mutex<HashMap<u64, Arc<[u8]>>>,
    memories: Mutex<HashMap<u64, (u64, u64)>>,
    level0: Mutex<HashMap<u64, Arc<Plain>>>,
    counts: Counts,
    sender: Sender,
    maker: Maker,
    kept: OnceLock<fn(&HostTextures) -> Option<Room>>,
}

enum Sender {
    Prologue,
    #[cfg(test)]
    Test(TestSend),
}

#[cfg(test)]
type TestSend = Box<dyn Fn(&mut dyn FnMut(&GpuRetiler, VkCommandBuffer)) -> bool + Send + Sync>;

impl<C: Card<Texture = HostTexture>> Front<C> {
    pub(crate) fn new(
        hosts: Arc<HostTextures>,
        views: HandleViews<C>,
        shape: fn(&Range) -> Result<RangeShape, ShapeError>,
    ) -> Self {
        Self {
            model: Model::default(),
            hosts,
            views,
            shape,
            gate: Mutex::new(()),
            shaped: Mutex::new(HashMap::new()),
            prefixes: Mutex::new(HashMap::new()),
            memories: Mutex::new(HashMap::new()),
            level0: Mutex::new(HashMap::new()),
            counts: Counts::default(),
            sender: Sender::Prologue,
            maker: Maker::Here,
            kept: OnceLock::new(),
        }
    }

    fn making_by(mut self, maker: Maker) -> Self {
        self.maker = maker;
        self
    }

    #[cfg(test)]
    pub(crate) fn sending_by(
        mut self,
        send: impl Fn(&mut dyn FnMut(&GpuRetiler, VkCommandBuffer)) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.sender = Sender::Test(Box::new(send));
        self
    }

    pub(crate) fn keep(
        &self,
        cap: u64,
        share_shown: bool,
        room: fn(&HostTextures) -> Option<Room>,
    ) {
        if cap == 0 || self.kept.set(room).is_err() {
            return;
        }
        self.model.keep_textures(cap, kept_bytes, kept_given, share_shown);
        tracing::info!(mb = cap >> 20, share_shown, "streamed: kept textures on");
    }

    pub(crate) fn hand_out_named(&self, range: &Range, content: Content) -> u64 {
        // A name hash of 0 names nothing: treated as unnamed so nameless textures never share an entry.
        if range.kind == Kind::Loaded || self.kept.get().is_none() || content.name_hash == 0 {
            return self.hand_out(range);
        }
        if let Some(handle) = self.model.hand_out_kept(range, content) {
            self.views.open(handle);
            if let Ok(rs) = (self.shape)(range) {
                let shaped = Shaped {
                    full: rs.shape.full,
                    layout: rs.layout,
                    shift: rs.shift,
                };
                locked(&self.shaped).insert(handle, shaped);
            }
            self.handed(range.kind);
            return handle;
        }
        let handle = self.hand_out(range);
        if handle != HANDLE {
            self.model.named(handle, content);
        }
        handle
    }

    pub(crate) fn wants_reads(&self, handle: u64) -> bool {
        self.kept.get().is_none() || self.model.wants_reads(handle)
    }

    fn texture(&self, range: &Range, first: u32) -> (Option<Arc<HostTexture>>, Option<Shaped>) {
        let rs = match (self.shape)(range) {
            Ok(rs) => rs,
            Err(why) => {
                add(&self.counts.no_texture[0]);
                let key = match &why {
                    ShapeError::Dimension(d) => ('D', *d),
                    ShapeError::Format(f) => ('F', *f),
                    ShapeError::Layout(_) => ('L', 0),
                };
                let first = {
                    let mut by = locked(&self.counts.no_shape);
                    let n = by.entry(key).or_default();
                    *n += 1;
                    *n == 1
                };
                if first || key.0 == 'L' && locked(&self.counts.no_shape)[&key] <= 8 {
                    tracing::info!(
                        ?why,
                        kind = ?range.kind,
                        texinfo = range.texinfo,
                        desc = ?range.desc,
                        "streamed: a description with no shape (first of its kind)"
                    );
                }
                if let ShapeError::Format(dxgi @ 121..=124) = why {
                    self.counts.note(Note::Format121To124 { dxgi });
                }
                let texinfo = range.texinfo;
                tracing::debug!(?why, texinfo, "streamed: a description with no shape");
                return (None, None);
            }
        };
        let shaped = Shaped {
            full: rs.shape.full,
            layout: rs.layout,
            shift: rs.shift,
        };
        match self.hosts.create_ahead(&shaped.full, first) {
            Ok(t) => (Some(t), Some(shaped)),
            Err(why) => {
                add(&self.counts.no_texture[1]);
                tracing::debug!(%why, "streamed: the card refused a texture");
                (None, Some(shaped))
            }
        }
    }

    fn handed(&self, kind: Kind) {
        let i = match kind {
            Kind::Whole => 0,
            Kind::InPlace => 1,
            Kind::Loaded => 2,
        };
        add(&self.counts.handed_out[i]);
    }

    fn exhausted(&self) {
        add(&self.counts.exhausted);
    }

    fn mip_no_shape(&self) {
        add(&self.counts.mip_no_shape);
    }

    pub(crate) fn hand_out(&self, range: &Range) -> u64 {
        if range.kind == Kind::Loaded {
            return self.model.hand_out(range, None);
        }
        let (texture, shaped) = self.texture(range, range.first);
        if shaped.is_none() {
            self.mip_no_shape();
        }
        let handle = self.model.hand_out(range, texture);
        if handle == HANDLE {
            self.exhausted();
        } else {
            self.views.open(handle);
            if let Some(shaped) = shaped {
                locked(&self.shaped).insert(handle, shaped);
            }
            self.handed(range.kind);
        }
        handle
    }

    pub(crate) fn set_levels(&self, handle: u64, first: u32) {
        add(&self.counts.set_levels);
        if self.kept.get().is_some() && self.model.set_levels_kept(handle, first) {
            return;
        }
        let texture = match self.model.kind(handle) {
            Some(Kind::InPlace) => {
                let full = locked(&self.shaped).get(&handle).map(|s| s.full);
                full.and_then(|full| match self.hosts.create_ahead(&full, first) {
                    Ok(t) => Some(t),
                    Err(why) => {
                        add(&self.counts.no_texture[1]);
                        tracing::debug!(%why, "streamed: the card refused a texture");
                        None
                    }
                })
            }
            _ => None,
        };
        self.model.set_levels(handle, first, texture);
    }

    pub(crate) fn read_into(&self, handle: u64, offset: u64, len: u64) -> *mut u8 {
        add(&self.counts.reads_asked);
        self.model.read_into(handle, offset, len)
    }

    pub(crate) fn issued(&self, handle: u64) {
        add(&self.counts.issued);
        let Some((change, texture)) = self.model.issued_unless(handle, |t| !t.placed()) else {
            return;
        };
        let unmade = match &self.maker {
            Maker::Worker(send) => match send.send((handle, change, texture)) {
                Ok(()) => return,
                Err(unsent) => unsent.0,
            },
            Maker::Here => (handle, change, texture),
        };
        let (handle, change, texture) = unmade;
        self.made(handle, change, &texture);
    }

    fn made(&self, handle: u64, change: u64, texture: &HostTexture) {
        let ok = texture.image().is_some();
        if ok {
            self.views.make_ready(handle, texture.first(), texture);
        }
        self.model.made(handle, change, ok);
    }

    pub(crate) fn release(&self, handle: u64) {
        let live = self.model.kind(handle).is_some();
        if cfg!(feature = "diagnostics")
            && live
            && self.views.unshown_with_views(handle)
            && let Some((why, life)) = self.model.unshown_why(handle)
        {
            let i = UnshownWhy::ALL.iter().position(|u| *u == why).unwrap_or(0);
            add(&self.counts.released_unshown_why[i]);
            let secs = life.map_or(0, |life| life.as_secs());
            add(&self.counts.released_unshown_life[usize::from(secs >= 1) + usize::from(secs >= 10)]);
        }
        self.model.release(handle);
        self.views.release(handle);
        let shaped = locked(&self.shaped).remove(&handle);
        let prefix = locked(&self.prefixes).remove(&handle);
        let c = &self.counts;
        if let Some((_, len)) = locked(&self.memories).remove(&handle) {
            c.loaded_title_bytes.fetch_sub(len, Relaxed);
        }
        let level0 = locked(&self.level0).remove(&handle);
        if let Some(prefix) = &prefix {
            c.prefix_bytes.fetch_sub(prefix.len() as u64, Relaxed);
        }
        if let Some(level0) = &level0 {
            c.level0_bytes.fetch_sub(level0.bytes.len() as u64, Relaxed);
        }
        drop((shaped, prefix, level0));
        if live {
            add(&self.counts.released);
        }
    }

    pub(crate) fn hand_out_loaded(&self, loaded: &Loaded) -> u64 {
        let bytes = loaded.bytes;
        let mut range = Range {
            kind: Kind::Loaded,
            texinfo: loaded.texture,
            class: 0,
            desc: loaded.desc,
            first: 0,
            size: bytes.len() as u64,
            levels: 0,
            slices: 0,
            shifted: false,
        };
        let (mut texture, shaped) = self.texture(&range, 0);
        if texture.as_ref().is_some_and(|t| t.image().is_none()) {
            texture = None;
        }
        let mut staged = None;
        let mut unstaged = false;
        if let (Some(into), Some(s)) = (&texture, &shaped) {
            range.levels = s.full.mip_levels.max(1);
            range.slices = if s.full.image_type == crate::vk::ffi::VK_IMAGE_TYPE_3D {
                1
            } else {
                s.full.array_layers.max(1)
            };
            let len = bytes.len() as u64;
            let held = pieces::held(&s.layout, s.shift, (0, range.levels), 0, len);
            if held.misplaced {
                let at = loaded.texture;
                self.model.premise(Premise::Place, || {
                    format!(
                        "loaded texture {at:#x}: {len:#x} bytes hold some of its levels in part \
                         or none whole: those are not uploaded"
                    )
                });
            }
            if !held.pieces.is_empty() {
                staged = self
                    .hosts
                    .stage_bytes(bytes, &s.layout, s.shift, &held.pieces);
                if let Some(staged) = &staged {
                    into.make_retile_views(staged);
                }
                unstaged = staged.is_none();
            } else {
                let at = loaded.texture;
                self.model.premise(Premise::Unlanded, || {
                    format!("loaded texture {at:#x}: its bytes were not staged")
                });
            }
        }
        if unstaged {
            texture = None;
        }
        if texture.is_none() {
            return HANDLE;
        }
        let handle = {
            let _gate = locked(&self.gate);
            let handle = self.model.hand_out_loaded(&range, texture, staged);
            if handle != HANDLE {
                self.views.open(handle);
            }
            handle
        };
        if handle == HANDLE {
            self.exhausted();
        } else {
            if let Some(shaped) = shaped {
                locked(&self.shaped).insert(handle, shaped);
            }
            let c = &self.counts;
            if loaded.row_prefix > 0 {
                let prefix: Arc<[u8]> = bytes[..loaded.row_prefix.min(bytes.len())].into();
                c.prefix_bytes.fetch_add(prefix.len() as u64, Relaxed);
                if let Some(old) = locked(&self.prefixes).insert(handle, prefix) {
                    c.prefix_bytes.fetch_sub(old.len() as u64, Relaxed);
                }
            }
            if !bytes.is_empty() {
                let (at, len) = (bytes.as_ptr() as u64, bytes.len() as u64);
                c.loaded_title_bytes.fetch_add(len, Relaxed);
                if let Some((_, old)) = locked(&self.memories).insert(handle, (at, len)) {
                    c.loaded_title_bytes.fetch_sub(old, Relaxed);
                }
            }
            self.handed(Kind::Loaded);
        }
        handle
    }

    pub(crate) fn landed(&self, into: Destination, ok: bool) {
        let Some(landed) = self.model.landed(into, ok) else {
            return;
        };
        let layout = locked(&self.shaped)
            .get(&landed.handle)
            .map(|s| (s.layout.clone(), s.shift));
        match layout {
            Some((layout, shift)) => {
                self.views
                    .make_ready(landed.handle, landed.texture.first(), &landed.texture);
                self.hosts.stage(&self.model, landed, &layout, shift)
            }
            None => self.model.detiled(landed, std::iter::empty(), None),
        }
    }

    fn read(&self, read: Result<Plain, ReadError>) -> Result<Plain, ReadError> {
        match &read {
            Ok(_) => add(&self.counts.reads),
            Err(e) => add(&self.counts.refused[refusal(e)]),
        }
        read
    }

    pub(crate) fn level(&self, handle: u64, level: u32, slice: u32) -> Result<Plain, ReadError> {
        debug_assert!(
            !crate::d3d12x::host_textures::send::recorded_held(),
            "streamed::level with a Recorded held by this thread: its submission would wait for \
             the read"
        );
        debug_assert!(
            !crate::d3d12x::sync::holds_submit_locks(),
            "streamed::level with a lane's submit lock or clocks.prologue held by this thread"
        );
        match self.hosts.read_shown(&self.model, handle, level, slice) {
            Err(ReadError::Unsent { .. }) => {
                self.send_now();
                add(&self.counts.reads_flushed);
                let again = self.hosts.read_shown(&self.model, handle, level, slice);
                self.read(again)
            }
            read => self.read(read),
        }
    }

    fn send_now(&self) {
        match &self.sender {
            Sender::Prologue => {
                debug_assert!(
                    front().is_some_and(|f| std::ptr::addr_eq(f, self)),
                    "Front::send_now by the prologue on a front start did not make"
                );
                if let Err(res) = crate::d3d12x::sync::send_streamed_now() {
                    tracing::warn!(res, "streamed: the ops' own prologue was not sent");
                }
            }
            #[cfg(test)]
            Sender::Test(send) => {
                let mut recorded = None;
                let sent = send(&mut |retiler, cmd| recorded = Some(self.record(retiler, cmd)));
                match (sent, recorded) {
                    (true, Some(recorded)) => {
                        let (sent, shows) = self.submitted(recorded);
                        self.make_shows(shows, false);
                        drop(sent);
                    }
                    (_, recorded) => drop(recorded),
                }
            }
        }
    }

    pub(crate) fn try_level(
        &self,
        handle: u64,
        level: u32,
        slice: u32,
    ) -> Result<Option<Plain>, ReadError> {
        if self.model.kind(handle).is_none() {
            return self.read(Err(ReadError::NotShown { handle })).map(Some);
        }
        let Some((_, texture)) = self.model.shown(handle) else {
            add(&self.counts.not_yet);
            return Ok(None);
        };
        if !matches!(texture.shown(), Shown::Submitted | Shown::Made) {
            add(&self.counts.not_yet);
            return Ok(None);
        }
        self.read(self.hosts.read_level(&texture, level, slice))
            .map(Some)
    }

    pub(crate) fn cached_level0(&self, handle: u64) -> Result<Arc<Plain>, ReadError> {
        if let Some(plain) = locked(&self.level0).get(&handle) {
            return Ok(plain.clone());
        }
        let plain = Arc::new(self.level(handle, 0, 0)?);
        // Kept only for a handle still live, asked under the cache's lock (release drops the model's record, then the cached level). Lock order: cache, then model handles.
        let mut cache = locked(&self.level0);
        if self.model.kind(handle).is_none() {
            return Ok(plain);
        }
        let len = plain.bytes.len() as u64;
        let kept = cache.entry(handle).or_insert_with(|| {
            self.counts.level0_bytes.fetch_add(len, Relaxed);
            plain
        });
        Ok(kept.clone())
    }

    pub(crate) fn row_prefix(&self, handle: u64, len: usize) -> Option<Arc<[u8]>> {
        let prefix = locked(&self.prefixes).get(&handle).cloned()?;
        let size = locked(&self.shaped)
            .get(&handle)
            .map_or(usize::MAX, |s| s.layout.size as usize);
        (prefix.len() >= len.min(size)).then_some(prefix)
    }

    pub(crate) fn at_handle(&self, handle: u64) -> AtHandle {
        match self.model.kind(handle) {
            Some(Kind::Whole | Kind::InPlace) => {
                self.counts.note(Note::ObjectAtMip);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        "streamed: a resource object asked at mip handle {handle:#x}: none made \
                         (said once; counted as objects_at_mip)"
                    )
                });
                AtHandle::Mip
            }
            Some(Kind::Loaded) => {
                let Some((memory, _)) = locked(&self.memories).get(&handle).copied() else {
                    self.model.premise(Premise::OtherKind, || {
                        format!(
                            "a resource object asked at loaded handle {handle:#x}, which keeps no \
                             title memory: refused"
                        )
                    });
                    return AtHandle::Refused;
                };
                add(&self.counts.objects_at_loaded);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        "streamed: a resource object asked at loaded handle {handle:#x} (the \
                         title's promotion of a placed texture): made at its title memory \
                         {memory:#x} on the Store path, the handle kept (said once; counted as \
                         objects_at_loaded)"
                    )
                });
                AtHandle::Loaded { memory }
            }
            None => AtHandle::Dead,
        }
    }

    pub(crate) fn publish_view(&self, view: &HandleView, at: u64) -> Option<[u32; 8]> {
        let words = self.views.publish(view, at, |words, store| {
            slot::publish_handle_slot(at, words, store)
        });
        if words.is_none() {
            add(&self.counts.views_null);
        }
        words
    }

    /// Takes the views' registry, lets it go, then the model: never both locks at once.
    fn stuck(&self, longer: std::time::Duration) -> (u64, [u64; 10]) {
        let (waiting, stuck) = self.views.waiting(crate::clock::Instant::now(), longer);
        let mut by = [0u64; 10];
        for why in self.model.unshown(&stuck) {
            let i = match why {
                Unshown::Dead => 0,
                Unshown::NoTexture => 1,
                Unshown::NotIssued => 2,
                Unshown::Reads => 3,
                Unshown::NoChange => 4,
                Unshown::Shown(t) if t.left_out() => 9,
                Unshown::Shown(t) => match t.shown() {
                    Shown::No => 5,
                    Shown::Recorded => 6,
                    Shown::Submitted => 7,
                    Shown::Made => 8,
                },
            };
            by[i] += 1;
        }
        (waiting, by)
    }

    pub(crate) fn record(&self, retiler: &GpuRetiler, cmd: VkCommandBuffer) -> Recorded<'_> {
        if let Some(room) = self.kept.get() {
            self.model.kept_look(room(&self.hosts));
        }
        let ops = {
            let _gate = locked(&self.gate);
            self.model.take()
        };
        self.hosts.record(&self.model, retiler, cmd, ops)
    }

    pub(crate) fn submitted(&self, recorded: Recorded<'_>) -> (Sent, Shows) {
        recorded.submitted()
    }

    pub(crate) fn make_shows(&self, shows: Shows, pending: bool) {
        shows.made(&mut &self.views, pending)
    }

    pub(crate) fn stats(&self) -> Stats {
        self.stats_stuck_after(STUCK_AFTER)
    }

    pub(crate) fn stats_stuck_after(&self, longer: std::time::Duration) -> Stats {
        let c = &self.counts;
        let v = self.views.counts();
        let (keys_max, keys_sum) = self.views.keys();
        let heap = self.hosts.heap().stats();
        let (waiting, stuck) = self.stuck(longer);
        let (unshown_handles, unshown_views) = self.views.unshown();
        Stats {
            handed_out: load(&c.handed_out),
            no_texture: {
                let [shape, card] = load(&c.no_texture);
                [shape, card + self.hosts.counts().refused]
            },
            no_shape: {
                let mut by: Vec<(String, u64)> = locked(&c.no_shape)
                    .iter()
                    .map(|(&(k, v), &n)| (if k == 'L' { "L".into() } else { format!("{k}{v}") }, n))
                    .collect();
                by.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
                by.truncate(12);
                by
            },
            released: c.released.load(Relaxed),
            reads_asked: c.reads_asked.load(Relaxed),
            issued: c.issued.load(Relaxed),
            set_levels: c.set_levels.load(Relaxed),
            mip_at_reader: load(&c.mip_at_reader),
            stale_at_reader: load(&c.stale_at_reader),
            level_measures: load(&c.level_measures),
            not_for_reader: load(&c.not_for_reader),
            reads: c.reads.load(Relaxed),
            reads_flushed: c.reads_flushed.load(Relaxed),
            not_yet: c.not_yet.load(Relaxed),
            refused: load(&c.refused),
            tracked_loaded_on_store: c.tracked_loaded_on_store.load(Relaxed),
            loaded_no_shape_on_store: c.loaded_no_shape_on_store.load(Relaxed),
            mip_no_shape: c.mip_no_shape.load(Relaxed),
            objects_at_mip: c.objects_at_mip.load(Relaxed),
            objects_at_loaded: c.objects_at_loaded.load(Relaxed),
            exhausted: c.exhausted.load(Relaxed),
            formats_121_124: c.formats_121_124.load(Relaxed),
            clamped: v.clamped,
            shows: v.shows,
            repointed: v.repointed,
            repointed_pending: Some(v.repointed_pending),
            stale_shows: v.stale_shows,
            late_shows: v.late_shows,
            stale_views: v.stale_views,
            placeholders: v.placeholders,
            keys_max,
            keys_sum,
            unshown_handles,
            unshown_views,
            released_unshown: v.released_unshown,
            released_unshown_why: load(&c.released_unshown_why),
            released_unshown_life: load(&c.released_unshown_life),
            arm: self.views.card().arm_counts(),
            premises: self.model.premises(),
            buffered: self.model.buffered(),
            freed_refused: self.model.freed_refused(),
            past_graves: self.model.past_graves(),
            kept: self.model.kept_stats(),
            hosts: self.hosts.counts(),
            heap_blocks: heap.blocks,
            heap_bytes: heap.block_bytes,
            heap_used_bytes: heap.used_bytes,
            heap_empty_bytes: heap.empty_bytes,
            heap_reclaimable_bytes: heap.reclaimable_bytes,
            heap_trimmed_bytes: heap.trimmed_bytes,
            heap_own_bytes: heap.own_bytes,
            staging: self.hosts.staging(),
            read_bytes: self.model.read_bytes(),
            grave_bytes: self.model.grave_bytes(),
            read_blocks: crate::d3d12x::streamed_textures::spare::counts(),
            prefix_bytes: c.prefix_bytes.load(Relaxed),
            level0_bytes: c.level0_bytes.load(Relaxed),
            loaded_title_bytes: c.loaded_title_bytes.load(Relaxed),
            partial_shows: self.model.partial_shows(),
            views_unmade: v.unmade,
            views_null: c.views_null.load(Relaxed),
            views_refused: crate::d3d12x::views::placed_refused(),
            waiting,
            stuck,
        }
    }
}

#[cfg(test)]
mod tests;
