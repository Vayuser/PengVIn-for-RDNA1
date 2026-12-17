use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed},
};
use std::sync::{Arc, OnceLock};
use pengvin_probe::{Condvar, Mutex};

pub mod pieces;
pub mod readback;
pub mod send;
mod staged;
mod staging;

pub use staged::Staged;
pub use staging::Stats as StagingStats;

use crate::d3d12x::streamed_textures::{Op, Streamed};
use crate::d3d12x::textures::ImageViewKey;
use crate::vk::VkError;
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use crate::vk::image::{NativeImage, NativeImageDesc, dxgi_format_info};
use crate::vk::retile::{writes_directly, writes_staged};
use crate::vk::texture_heap::{HeapImage, TextureHeap};

type AheadJob = (std::sync::Weak<HostTextures>, NativeImageDesc, u32);

const AHEAD_PREMADE_CAP: usize = 32;
/// Hard byte bound on premade duplicates: 32 entries of unbounded size must
/// not pin an unbounded slice of an 8 GiB HBM2 heap.
const AHEAD_PREMADE_MAX_BYTES: u64 = 256 << 20;
const AHEAD_DEFAULT_PLACES: usize = 16384;

/// `PENGVIN_TEXTURES_AHEAD` default ON (die58 dedup validated: ON route 16.39 vs OFF 15.67,
/// snap 20261214165939; prior default-ON -9% was pre-dedup).
/// Unset -> on; `0`/`off`/`false` kill-switch; `1`/`on`/`true` explicit on (identical).
fn ahead_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("PENGVIN_TEXTURES_AHEAD") {
        Ok(v) => {
            let v = v.trim().to_ascii_lowercase();
            !(v == "0" || v == "off" || v == "false")
        }
        Err(_) => true,
    })
}

fn ahead_cap() -> usize {
    std::env::var("PENGVIN_AHEAD_PLACES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(AHEAD_DEFAULT_PLACES, |n| n.clamp(1024, 65536))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DescKey {
    dxgi_format: u32,
    image_type: u32,
    width: u32,
    height: u32,
    depth: u32,
    mip_levels: u32,
    array_layers: u32,
    samples: u32,
    usage: VkFlags,
    flags: VkFlags,
    is_cube: bool,
    exclusive: bool,
    first: u32,
}

impl DescKey {
    fn new(full: &NativeImageDesc, first: u32) -> Self {
        Self {
            dxgi_format: full.dxgi_format,
            image_type: full.image_type,
            width: full.width,
            height: full.height,
            depth: full.depth,
            mip_levels: full.mip_levels,
            array_layers: full.array_layers,
            samples: full.samples,
            usage: full.usage,
            flags: full.flags,
            is_cube: full.is_cube,
            exclusive: full.exclusive,
            first,
        }
    }
}

pub type Model = Streamed<HostTexture, Staged>;
pub type HostOp = Op<HostTexture, Staged>;

pub struct HostTextures {
    ctx: &'static VkContext,
    heap: TextureHeap,
    staging: staging::Pool<staging::VkBacking>,
    retire: Box<dyn Fn(Retiring) + Send + Sync>,
    title_lanes: bool,
    counts: [AtomicU64; COUNTS],
    ids: AtomicU64,
    shows: Mutex<()>,
    show_moved: Condvar,
    next_show: AtomicU64,
    ahead_tx: Option<std::sync::mpsc::SyncSender<AheadJob>>,
    premade: Mutex<Vec<(DescKey, Arc<HostTexture>)>>,
    /// DescKeys with a job already on the ahead channel / Io worker.
    /// Prevents N worker create_now for N try_sends of the same key.
    ahead_pending: Mutex<std::collections::HashSet<DescKey>>,
    ahead_enqueued: AtomicU64,
    ahead_dropped: AtomicU64,
    ahead_made: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub made: u64,
    pub destroyed: u64,
    pub staged: u64,
    pub staged_bytes: u64,
    pub staged_live: u64,
    pub unstaged: u64,
    pub uploads: u64,
    pub retiles: u64,
    pub copies: u64,
    pub regions: u64,
    pub shows: u64,
    pub not_recorded: u64,
    pub unshown: u64,
    pub reads: u64,
    pub read_bytes: u64,
    pub read_waits: u64,
    pub texture_bytes: u64,
    pub retiring_bytes: u64,
    pub staged_live_bytes: u64,
    pub refused: u64,
}

const COUNTS: usize = 20;
const MADE: usize = 0;
const DESTROYED: usize = 1;
const UPLOADS_STAGED: usize = 2;
const STAGED_BYTES: usize = 3;
const STAGED_LIVE: usize = 4;
const UPLOADS: usize = 5;
const RETILES: usize = 6;
const COPIES: usize = 7;
const REGIONS: usize = 8;
const SHOWS: usize = 9;
const NOT_RECORDED: usize = 10;
const READS: usize = 11;
const READ_BYTES: usize = 12;
const READ_WAITS: usize = 13;
const UNSTAGED: usize = 14;
const UNSHOWN: usize = 15;
const TEXTURE_BYTES: usize = 16;
const RETIRING_BYTES: usize = 17;
const STAGED_LIVE_BYTES: usize = 18;
const REFUSED: usize = 19;

struct Placed {
    image: NativeImage,
    heap_image: HeapImage,
}

pub struct HostTexture {
    // Weak, deliberately: the premade cache holds textures strongly
    // (HostTextures -> premade -> texture), so a strong owner here would
    // close an Arc cycle (texture -> owner) that keeps this HostTextures,
    // its heap images and its ahead channel alive forever once external
    // refs drop. Drop upgrades; see impl Drop for HostTexture.
    owner: std::sync::Weak<HostTextures>,
    placed: Option<Placed>,
    first: u32,
    id: u64,
    inited: AtomicBool,
    shown: AtomicU8,
    unwritten: AtomicU8,
    ready: Mutex<Ready>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PreparedView {
    pub view: VkImageView,
    pub words: Option<[u32; 8]>,
}

#[derive(Default)]
struct Ready {
    views: Vec<(ImageViewKey, PreparedView)>,
    begun: bool,
    closed: bool,
}

const WRITTEN: u8 = 0;
/// Left out of a recording not yet said submitted. Set at the recording, under `clocks.prologue`, so
/// a later recording leaves the texture's show out too, even when it is said submitted first (two
/// threads' prologues: each is said submitted after letting the lock go). Back to [`WRITTEN`] if
/// the recording is let go unsubmitted (its ops recorded again), which happens under the same lock
/// hold, before any other recording; [`UNWRITTEN`] once it is said submitted.
const RECORDED_UNWRITTEN: u8 = 1;
const UNWRITTEN: u8 = 2;

/// A reader of the texture's levels ([`readback`]) waits only while its show is
/// [`Shown::Recorded`], which ends promptly (the recording is submitted or let go): from
/// [`Shown::Submitted`] on it waits for the lanes' points itself, so it never waits for the show to
/// be made (which a device lost would never do).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Shown {
    No,
    Recorded,
    Submitted,
    Made,
}

pub struct Retiring {
    owner: Arc<HostTextures>,
    placed: Option<Placed>,
    #[cfg(test)]
    id: u64,
}

impl HostTextures {
    #[cfg(test)]
    pub fn new(
        ctx: &'static VkContext,
        retire: impl Fn(Retiring) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::made(ctx, Box::new(retire), false)
    }

    fn made(
        ctx: &'static VkContext,
        retire: Box<dyn Fn(Retiring) + Send + Sync>,
        title_lanes: bool,
    ) -> Arc<Self> {
        let (ahead_tx, rx) = if ahead_enabled() {
            let (tx, rx) = std::sync::mpsc::sync_channel::<AheadJob>(ahead_cap());
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let arc = Arc::new(Self {
            ctx,
            heap: TextureHeap::new(ctx),
            staging: staging::Pool::new(staging::VkBacking(ctx)),
            retire,
            title_lanes,
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
            ids: AtomicU64::new(0),
            shows: Mutex::new(()),
            show_moved: Condvar::new(),
            next_show: AtomicU64::new(0),
            ahead_tx,
            premade: Mutex::new(Vec::new()),
            ahead_pending: Mutex::new(std::collections::HashSet::new()),
            ahead_enqueued: AtomicU64::new(0),
            ahead_dropped: AtomicU64::new(0),
            ahead_made: AtomicU64::new(0),
        });
        if let Some(rx) = rx {
            // The closure holds only the receiver; jobs carry a Weak, so it
            // never keeps a HostTextures alive. When the owner drops, ahead_tx
            // drops, the channel closes and this loop ends.
            if let Err(why) = pengvin_linux::thread::spawn(
                pengvin_linux::thread::Class::Io,
                "pengvin-textures-ahead",
                0,
                move || {
                    while let Ok((weak, desc, first)) = rx.recv() {
                        let Some(owner) = weak.upgrade() else {
                            continue;
                        };
                        if let Ok(texture) = owner.create_now(&desc, first) {
                            let _ = owner.ahead_made.fetch_add(1, Relaxed);
                            owner.push_premade(&desc, first, texture);
                        }
                        owner.clear_ahead_pending(&desc, first);
                    }
                },
            ) {
                tracing::warn!(%why, "host textures: no ahead worker; textures made inline");
            }
        }
        arc
    }

    pub fn after_submissions(ctx: &'static VkContext) -> Arc<Self> {
        Self::made(ctx, Box::new(super::sync::retire_submitted), true)
    }

    pub fn create(
        self: &Arc<Self>,
        full: &NativeImageDesc,
        first: u32,
    ) -> Result<Arc<HostTexture>, VkError> {
        self.create_ahead(full, first)
    }

    // The premade cache holds Arc strongly (bounded count and bytes) because
    // a Weak-only premade would retire immediately; the queue hand-over
    // itself is Weak+try_send per blueprint. That strong hold cannot cycle
    // because HostTexture::owner is Weak (see the field), and evict_premade
    // (called from Drop) drops whatever is left. Builds happen ahead on the
    // worker; failures are never stored. Duplicate-desc bursts are the hit case.
    //
    // Die58 −9% route (wave2 bisect): unique-texture streaming paid
    // try_send+worker create_now *and* title create_now per create, and even
    // premade hits still try_sent another job. Fix: pop first; enqueue only if
    // that DescKey is not already pending (refill-on-hit still allowed).
    pub fn create_ahead(
        self: &Arc<Self>,
        full: &NativeImageDesc,
        first: u32,
    ) -> Result<Arc<HostTexture>, VkError> {
        if let Some(tx) = &self.ahead_tx {
            if let Some(texture) = self.pop_premade(full, first) {
                // Refill a spare for the next burst of this DescKey when idle.
                self.try_enqueue_ahead(tx, full, first);
                return Ok(texture);
            }
            self.try_enqueue_ahead(tx, full, first);
        }
        self.create_now(full, first)
    }

    /// Enqueue one ahead job for `full`/`first` unless that DescKey is already
    /// pending. Drop-on-full still increments `ahead_dropped` and clears the
    /// pending reservation so a later create can retry.
    fn try_enqueue_ahead(
        self: &Arc<Self>,
        tx: &std::sync::mpsc::SyncSender<AheadJob>,
        full: &NativeImageDesc,
        first: u32,
    ) {
        let key = DescKey::new(full, first);
        {
            let mut pending = self.ahead_pending.lock().unwrap_or_else(|e| e.into_inner());
            if !pending.insert(key) {
                return;
            }
        }
        match tx.try_send((Arc::downgrade(self), *full, first)) {
            Ok(()) => {
                let _ = self.ahead_enqueued.fetch_add(1, Relaxed);
            }
            Err(_) => {
                self.clear_ahead_pending(full, first);
                let _ = self.ahead_dropped.fetch_add(1, Relaxed);
            }
        }
    }

    fn clear_ahead_pending(&self, full: &NativeImageDesc, first: u32) {
        let key = DescKey::new(full, first);
        let mut pending = self.ahead_pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.remove(&key);
    }

    fn create_now(
        self: &Arc<Self>,
        full: &NativeImageDesc,
        first: u32,
    ) -> Result<Arc<HostTexture>, VkError> {
        let desc = shifted(full, first).ok_or_else(|| {
            VkError::InvalidArgument(format!(
                "a change from level {first} of a texture of {} levels",
                full.mip_levels
            ))
        })?;
        let info = dxgi_format_info(desc.dxgi_format).ok_or_else(|| {
            VkError::InvalidArgument(format!("unsupported DXGI format {}", desc.dxgi_format))
        })?;
        if !writes_staged(&info) {
            return Err(neither(&desc));
        }
        let (mut image, heap_image) = NativeImage::create_in_heap(self.ctx, desc, &self.heap)?;
        Ok(Arc::new(HostTexture {
            owner: Arc::downgrade(self),
            placed: Some(Placed { image, heap_image }),
            first,
            id: self.ids.fetch_add(1, Relaxed),
            inited: AtomicBool::new(false),
            shown: AtomicU8::new(Shown::No as u8),
            unwritten: AtomicU8::new(WRITTEN),
            ready: Mutex::new(Ready::default()),
        }))
    }

    fn push_premade(&self, full: &NativeImageDesc, first: u32, texture: Arc<HostTexture>) {
        let key = DescKey::new(full, first);
        let mut premade = self.premade.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = premade.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = texture;
            return;
        }
        premade.push((key, texture));
        let mut bytes: u64 = premade.iter().map(|(_, t)| t.bytes()).sum();
        while premade.len() > AHEAD_PREMADE_CAP
            || (premade.len() > 1 && bytes > AHEAD_PREMADE_MAX_BYTES)
        {
            let (_, evicted) = premade.remove(0);
            bytes = bytes.saturating_sub(evicted.bytes());
        }
    }

    /// Drops every premade duplicate. A solely-premade texture (the normal
    /// case: never handed out, never shown or recorded, so nothing is in
    /// flight on it) is destroyed straight through the heap, mirroring
    /// Retiring::drop; a shared one just loses this reference and retires
    /// normally at its last drop. Called from Drop, and available to
    /// explicit teardown.
    pub fn evict_premade(&self) {
        let mut taken: Vec<(DescKey, Arc<HostTexture>)> = {
            let mut premade = self.premade.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *premade)
        };
        for (_, mut texture) in taken.drain(..) {
            if let Some(tex) = Arc::get_mut(&mut texture)
                && let Some(placed) = tex.placed.take()
            {
                let Placed { mut image, heap_image } = placed;
                let bytes = heap_image.requirements.size;
                image.image = VK_NULL_HANDLE;
                drop(image);
                self.heap.destroy(heap_image);
                self.uncount(TEXTURE_BYTES, bytes);
                self.count(DESTROYED, 1);
            }
        }
    }

    fn pop_premade(&self, full: &NativeImageDesc, first: u32) -> Option<Arc<HostTexture>> {
        let key = DescKey::new(full, first);
        let mut premade = self.premade.lock().unwrap_or_else(|e| e.into_inner());
        premade
            .iter()
            .position(|(k, _)| *k == key)
            .map(|i| premade.remove(i).1)
    }

    pub fn heap(&self) -> &TextureHeap {
        &self.heap
    }

    pub fn ctx(&self) -> &'static VkContext {
        self.ctx
    }

    pub fn staging(&self) -> StagingStats {
        self.staging.stats()
    }

    pub fn counts(&self) -> Counts {
        let c = |i: usize| self.counts[i].load(Relaxed);
        Counts {
            made: c(MADE),
            destroyed: c(DESTROYED),
            staged: c(UPLOADS_STAGED),
            staged_bytes: c(STAGED_BYTES),
            staged_live: c(STAGED_LIVE),
            unstaged: c(UNSTAGED),
            uploads: c(UPLOADS),
            retiles: c(RETILES),
            copies: c(COPIES),
            regions: c(REGIONS),
            shows: c(SHOWS),
            not_recorded: c(NOT_RECORDED),
            unshown: c(UNSHOWN),
            reads: c(READS),
            read_bytes: c(READ_BYTES),
            read_waits: c(READ_WAITS),
            texture_bytes: c(TEXTURE_BYTES),
            retiring_bytes: c(RETIRING_BYTES),
            staged_live_bytes: c(STAGED_LIVE_BYTES),
            refused: c(REFUSED),
        }
    }

    fn count(&self, what: usize, n: u64) {
        self.counts[what].fetch_add(n, Relaxed);
    }

    fn uncount(&self, what: usize, n: u64) {
        self.counts[what].fetch_sub(n, Relaxed);
    }

    /// Where `texture`'s show is, once it is not [`Shown::Recorded`]: a show recorded is waited
    /// for, until the command buffer it is in is said submitted or let go (not until the show is
    /// made). The thread that holds that [`send::Recorded`] must not ask: it would wait for itself.
    pub fn wait_shown(&self, texture: &HostTexture) -> Shown {
        let mut shows = self.shows.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match texture.shown() {
                Shown::Recorded => {
                    shows = self
                        .show_moved
                        .wait(shows)
                        .unwrap_or_else(|e| e.into_inner());
                }
                shown => return shown,
            }
        }
    }

    pub(crate) fn move_shows<'a>(
        &self,
        textures: impl IntoIterator<Item = &'a HostTexture>,
        from: Shown,
        to: Shown,
    ) {
        for t in textures {
            let _ = t
                .shown
                .compare_exchange(from as u8, to as u8, AcqRel, Relaxed);
        }
        // Taken between the moves and the call, so a waiter that saw the show recorded is waiting
        // by then.
        drop(self.shows.lock().unwrap_or_else(|e| e.into_inner()));
        self.show_moved.notify_all();
    }
}

fn neither(desc: &NativeImageDesc) -> VkError {
    VkError::Unsupported(format!(
        "DXGI format {} ({}): the retiler writes it neither itself nor through a staging image",
        desc.dxgi_format,
        if desc.image_type == VK_IMAGE_TYPE_3D {
            "a volume"
        } else {
            "2D"
        },
    ))
}

fn shifted(full: &NativeImageDesc, first: u32) -> Option<NativeImageDesc> {
    let levels = full.mip_levels.max(1);
    (first < levels).then(|| NativeImageDesc {
        width: (full.width >> first).max(1),
        height: (full.height >> first).max(1),
        depth: if full.image_type == VK_IMAGE_TYPE_3D {
            (full.depth >> first).max(1)
        } else {
            full.depth
        },
        mip_levels: levels - first,
        ..*full
    })
}

impl HostTexture {
    pub fn image(&self) -> Option<&NativeImage> {
        self.placed
            .get_or_init(|| self.owner.place(self.desc))
            .as_ref()
            .map(|placed| &placed.image)
    }

    pub fn placed(&self) -> bool {
        self.placed.get().is_some()
    }

    pub fn desc(&self) -> &NativeImageDesc {
        &self.desc
    }

    pub fn first(&self) -> u32 {
        self.first
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn bytes(&self) -> u64 {
        self.placed
            .get()
            .and_then(Option::as_ref)
            .map_or(0, |p| p.heap_image.requirements.size)
    }

    pub fn shown(&self) -> Shown {
        // Acquire: a show said submitted after its submission is seen after it.
        match self.shown.load(Acquire) {
            0 => Shown::No,
            1 => Shown::Recorded,
            2 => Shown::Submitted,
            _ => Shown::Made,
        }
    }

    pub(crate) fn take_init(&self) -> bool {
        !self.inited.swap(true, Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn has_layout(&self) -> bool {
        self.inited.load(Relaxed)
    }

    pub(crate) fn forget_init(&self) {
        self.inited.store(false, Relaxed);
    }

    pub(crate) fn unwritten(&self) -> bool {
        self.unwritten.load(Relaxed) == UNWRITTEN
    }

    pub(crate) fn left_out(&self) -> bool {
        self.unwritten.load(Relaxed) != WRITTEN
    }

    pub(crate) fn take_unwritten(&self) -> bool {
        self.unwritten
            .compare_exchange(WRITTEN, RECORDED_UNWRITTEN, Relaxed, Relaxed)
            .is_ok()
    }

    pub(crate) fn mark_unwritten(&self) {
        self.unwritten.store(UNWRITTEN, Relaxed);
    }

    pub(crate) fn forget_unwritten(&self) {
        let _ = self
            .unwritten
            .compare_exchange(RECORDED_UNWRITTEN, WRITTEN, Relaxed, Relaxed);
    }

    fn ready(&self) -> pengvin_probe::MutexGuard<'_, Ready> {
        self.ready.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn make_ready(
        &self,
        keys: &[ImageViewKey],
        make: impl Fn(&NativeImage, &ImageViewKey) -> Option<PreparedView>,
    ) {
        if keys.is_empty() {
            return;
        }
        {
            let mut ready = self.ready();
            if ready.begun || ready.closed {
                return;
            }
            ready.begun = true;
            ready.views.reserve_exact(keys.len());
        }
        let Some(image) = self.image() else {
            return;
        };
        for key in keys {
            let Some(view) = make(image, key) else {
                continue;
            };
            let mut ready = self.ready();
            if ready.closed {
                drop(ready);
                self.owner.destroy_view(view.view);
                return;
            }
            ready.views.push((*key, view));
        }
    }

    pub(crate) fn take_ready(&self, key: &ImageViewKey) -> Option<PreparedView> {
        let mut ready = self.ready();
        let at = ready.views.iter().position(|(k, _)| k == key)?;
        Some(ready.views.swap_remove(at).1)
    }

    pub(crate) fn unused_ready(&self) -> Vec<PreparedView> {
        let mut ready = self.ready();
        ready.closed = true;
        std::mem::take(&mut ready.views).into_iter().map(|(_, view)| view).collect()
    }
}

impl Drop for HostTextures {
    fn drop(&mut self) {
        // Evict premade duplicates first, while the heap field is still
        // alive; ahead_tx drops with the fields, closing the channel and
        // ending the ahead worker (its jobs' Weak upgrades then fail).
        self.evict_premade();
    }
}

impl Drop for HostTexture {
    fn drop(&mut self) {
        if self.placed.is_none() {
            // Already destroyed by evict_premade's direct heap path.
            return;
        }
        let Some(owner) = self.owner.upgrade() else {
            // Owner already gone: premade evicted from HostTextures::drop
            // (strong count is 0 there, so upgrade fails by construction) or
            // this texture outlived its owner. Placed drops normally here:
            // NativeImage destroys its views and image, finishing before the
            // heap's own fields drop in the eviction case. HeapImage is a
            // plain record owned by the dead/dying heap, so nothing remains
            // to give back; retire accounting dies with the owner.
            drop(self.placed.take());
            return;
        };
        let bytes = self.bytes();
        owner.uncount(TEXTURE_BYTES, bytes);
        owner.count(RETIRING_BYTES, bytes);
        let retiring = Retiring {
            owner: owner.clone(),
            placed: self.placed.take(),
            #[cfg(test)]
            id: self.id,
        };
        (owner.retire)(retiring);
    }
}

impl Retiring {
    #[cfg(test)]
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Retiring {
    fn drop(&mut self) {
        let Some(Placed {
            mut image,
            heap_image,
        }) = self.placed.take()
        else {
            return;
        };
        image.image = VK_NULL_HANDLE;
        drop(image);
        let bytes = heap_image.requirements.size;
        self.owner.heap.destroy(heap_image);
        self.owner.count(DESTROYED, 1);
        self.owner.uncount(RETIRING_BYTES, bytes);
    }
}

#[cfg(test)]
mod tests;
