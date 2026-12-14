//! Words name one handle: the slot map tells copies apart only by their words, so placeholders get distinct `MIN_LOD` clamps ([`Placeholders`]) lest two handles' views share copies.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use pengvin_probe::{Mutex, MutexGuard};

use pengvin_linux::title::{self, Bits};
use pengvin_shader::HostGfx;

use super::HandleView;
use super::seam::{Card, Gone, HandleViews};
use crate::d3d12x::descriptors::ImageSlotWords;
use crate::d3d12x::descriptors::native::NativeDescriptors;
use crate::d3d12x::host_textures::HostTexture;
use crate::d3d12x::textures::ImageViewKey;
use crate::resource::ResourceDesc;
use crate::vk::NativeImage;
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use crate::vk::image::{NativeImageDesc, dxgi_format_info, view_format};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub rewritten: u64,
    pub refused: u64,
    pub cleared: u64,
    pub unmirrored: u64,
    pub placeholders: u64,
    pub pools: u64,
    pub not_unique: u64,
    pub swept: u64,
    pub pinned: u64,
    pub unpinned: u64,
    pub drained: u64,
}

const REWRITTEN: usize = 0;
const REFUSED: usize = 1;
const CLEARED: usize = 2;
const UNMIRRORED: usize = 3;
const PLACEHOLDERS: usize = 4;
const POOLS: usize = 5;
const NOT_UNIQUE: usize = 6;
const SWEPT: usize = 7;
const PINNED: usize = 8;
const UNPINNED: usize = 9;
const DRAINED: usize = 10;
const COUNTS: usize = 11;

const SWEEPS: usize = 2;

struct Show {
    since: u64,
    by_words: Option<HashMap<[u32; 8], Vec<u64>>>,
    moved: Vec<Moved>,
}

#[derive(Clone, Copy, Debug)]
struct Moved {
    view: VkImageView,
    words: [u32; 8],
    now: Option<(ImageSlotWords, u32)>,
}

struct Pin {
    handle: u64,
    moved: Moved,
    texture: Option<Arc<HostTexture>>,
    since: u64,
    destroyed: bool,
}

pub(crate) struct Unpinned {
    ctx: &'static VkContext,
    view: Option<VkImageView>,
    texture: Option<Arc<HostTexture>>,
    since: u64,
}

impl Unpinned {
    pub(crate) fn since(&self) -> u64 {
        self.since
    }
}

impl Drop for Unpinned {
    fn drop(&mut self) {
        if let Some(view) = self.view.take() {
            // SAFETY: a view made here, which no slot holds and no list reads any more.
            unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
        }
        // the texture goes after its view
        self.texture = None;
    }
}

pub(crate) struct NativeViews {
    ctx: &'static VkContext,
    native: &'static NativeDescriptors,
    host_gfx: HostGfx,
    placeholders: Mutex<Placeholders>,
    shows: Mutex<HashMap<u64, Show>>,
    pins: Mutex<Vec<Pin>>,
    retire: Box<dyn Fn(Unpinned) + Send + Sync>,
    counts: [AtomicU64; COUNTS],
    #[cfg(test)]
    after_read: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn split_by_words(handle: u64) -> HashMap<[u32; 8], Vec<u64>> {
    let mut by_words: HashMap<[u32; 8], Vec<u64>> = HashMap::new();
    for (at, held) in crate::d3d12x::slot_map::held_by(handle) {
        by_words.entry(held).or_default().push(at);
    }
    by_words
}

impl NativeViews {
    /// What a pin lets go is dropped at once: [`HandleViews::native_after_lists`] retires it after
    /// the lists.
    pub(crate) fn new(
        ctx: &'static VkContext,
        native: &'static NativeDescriptors,
        host_gfx: HostGfx,
    ) -> Self {
        Self {
            ctx,
            native,
            host_gfx,
            placeholders: Mutex::new(Placeholders::default()),
            shows: Mutex::new(HashMap::new()),
            pins: Mutex::new(Vec::new()),
            retire: Box::new(drop),
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
            #[cfg(test)]
            after_read: Mutex::new(None),
        }
    }

    pub(crate) fn counts(&self) -> Counts {
        let c = |i: usize| self.counts[i].load(Relaxed);
        Counts {
            rewritten: c(REWRITTEN),
            refused: c(REFUSED),
            cleared: c(CLEARED),
            unmirrored: c(UNMIRRORED),
            placeholders: c(PLACEHOLDERS),
            pools: c(POOLS),
            not_unique: c(NOT_UNIQUE),
            swept: c(SWEPT),
            pinned: c(PINNED),
            unpinned: c(UNPINNED),
            drained: c(DRAINED),
        }
    }

    fn count(&self, what: usize, n: u64) {
        self.counts[what].fetch_add(n, Relaxed);
    }

    /// Drains the title's table-write log before the holders are read, so a slot its writers filled since the last drain is a holder too.
    fn drain(&self) {
        let before = crate::d3d12x::slot_map::handle_entries();
        crate::d3d12x::slot_map::drain_table_log();
        let entered = crate::d3d12x::slot_map::handle_entries().saturating_sub(before);
        self.count(DRAINED, entered);
    }

    fn slot_words(&self, view: VkImageView) -> Option<ImageSlotWords> {
        let host = self.native.sampled_image_tsharp(view)?;
        Some(ImageSlotWords {
            slot: self.host_gfx.title_tsharp(host),
        })
    }

    fn holders(&self, handle: u64, words: &[u32; 8]) -> Vec<u64> {
        {
            let mut shows = locked(&self.shows);
            match shows.get_mut(&handle) {
                None => {
                    drop(shows);
                    self.drain();
                    return split_by_words(handle).remove(words).unwrap_or_default();
                }
                Some(show) => {
                    if let Some(by) = show.by_words.as_mut() {
                        return by.remove(words).unwrap_or_default();
                    }
                }
            }
        }
        self.drain();
        let mut by = split_by_words(handle);
        self.after_read();
        let out = by.remove(words).unwrap_or_default();
        if let Some(show) = locked(&self.shows).get_mut(&handle) {
            show.by_words = Some(by);
        }
        out
    }

    #[cfg(test)]
    fn after_read(&self) {
        if let Some(after) = locked(&self.after_read).as_mut() {
            after();
        }
    }

    #[cfg(not(test))]
    fn after_read(&self) {}

    fn moved(&self, handle: u64, moved: Moved) {
        if let Some(show) = locked(&self.shows).get_mut(&handle) {
            show.moved.push(moved);
        }
        for pin in locked(&self.pins).iter_mut() {
            if pin.handle == handle && pin.moved.now.is_some_and(|(w, _)| w.slot == moved.words) {
                pin.moved.now = moved.now;
            }
        }
    }

    fn rewrite(
        &self,
        handle: u64,
        holders: &[u64],
        old: &[u32; 8],
        now: Option<(ImageSlotWords, u32)>,
    ) -> usize {
        let mut done = 0;
        for &at in holders {
            let slot = now.map_or([0; 8], |(w, _)| w.slot);
            let wrote = crate::d3d12x::slot_map::rewrite_handle_slot(
                at,
                old,
                now.map(|(w, first)| (w.slot, handle, first)),
                handle,
                || {
                    // Guarded: the title may have made the holder's page read-only since it was
                    // read (#1838's review); a refused store leaves the slot as it is.
                    // SAFETY: a holder is a descriptor slot of the title's, which it named in a
                    // view call: title memory (in its heap or not), never a Rust object.
                    unsafe { title::write_unchecked(at as usize, slot.as_bytes()) }.is_ok()
                },
            );
            if !wrote {
                self.count(REFUSED, 1);
                continue;
            }
            done += 1;
            if crate::d3d12x::bindless_split::mirrored() {
                crate::d3d12x::bindless_split::mark_dirty_slot(at);
            } else {
                self.count(UNMIRRORED, 1);
            }
        }
        done
    }

    fn sweep(&self, handle: u64, targets: &[Moved]) -> HashSet<[u32; 8]> {
        for sweep in 0..=SWEEPS {
            self.drain();
            let found: Vec<(u64, Moved)> = crate::d3d12x::slot_map::held_by(handle)
                .into_iter()
                .filter_map(|(at, held)| {
                    let target = targets.iter().find(|m| m.words == held)?;
                    Some((at, *target))
                })
                .collect();
            self.after_read();
            if found.is_empty() {
                break;
            }
            if sweep == SWEEPS {
                return found.iter().map(|(_, m)| m.words).collect();
            }
            for (at, m) in found {
                let done = self.rewrite(handle, &[at], &m.words, m.now);
                self.count(SWEPT, done as u64);
            }
        }
        HashSet::new()
    }
}

impl Card for NativeViews {
    type Texture = HostTexture;
    type View = VkImageView;

    fn levels(&self, texture: &HostTexture) -> u32 {
        texture.image().desc.mip_levels.max(1)
    }

    fn make(&self, texture: &HostTexture, key: &ImageViewKey) -> Option<VkImageView> {
        super::card::sampled_view(self.ctx, texture.image(), key)
    }

    fn placeholder(&self, key: &ImageViewKey) -> Option<VkImageView> {
        let made = locked(&self.placeholders).make(self.ctx, key, &|what| self.count(what, 1));
        if made.is_some() {
            self.count(PLACEHOLDERS, 1);
        }
        made
    }

    fn words(
        &self,
        host: VkImageView,
        _: Option<&Arc<HostTexture>>,
        _: &HandleView,
        _: u64,
    ) -> Option<ImageSlotWords> {
        self.slot_words(host)
    }

    /// The words are entered in the slot map under the handle's key, under its shard lock, with
    /// the write.
    fn store(
        &self,
        at: u64,
        view: &HandleView,
        texture: Option<&Arc<HostTexture>>,
        words: &[u32; 8],
        store: &mut dyn FnMut(),
    ) {
        let first = texture.map_or(0, |t| t.first());
        crate::d3d12x::slot_map::publish_handle_view(
            at,
            *words,
            view.handle,
            first,
            view.handle,
            store,
        );
    }

    fn repoint(
        &self,
        handle: u64,
        old: VkImageView,
        new: VkImageView,
        _: Option<&Arc<HostTexture>>,
        texture: &Arc<HostTexture>,
    ) -> usize {
        let (Some(was), Some(now)) = (self.slot_words(old), self.slot_words(new)) else {
            return 0;
        };
        let now = Some((now, texture.first()));
        let holders = self.holders(handle, &was.slot);
        let done = self.rewrite(handle, &holders, &was.slot, now);
        self.count(REWRITTEN, done as u64);
        self.moved(handle, Moved { view: old, words: was.slot, now });
        done
    }

    fn unregister(&self, handle: u64, view: VkImageView) {
        let Some(was) = self.slot_words(view) else {
            return;
        };
        let holders = self.holders(handle, &was.slot);
        let done = self.rewrite(handle, &holders, &was.slot, None);
        self.count(CLEARED, done as u64);
        self.moved(handle, Moved { view, words: was.slot, now: None });
    }

    fn begin(&self, handle: u64, since: u64) {
        locked(&self.shows).insert(
            handle,
            Show {
                since,
                by_words: None,
                moved: Vec::new(),
            },
        );
    }

    fn end(&self, handle: u64, old_texture: Option<&Arc<HostTexture>>) {
        let show = locked(&self.shows).remove(&handle);
        let since = show.as_ref().map_or(0, |s| s.since);
        let moved = show.map(|s| s.moved).unwrap_or_default();
        let pinned: Vec<Moved> = locked(&self.pins)
            .iter()
            .filter(|p| p.handle == handle)
            .map(|p| p.moved)
            .collect();
        if moved.is_empty() && pinned.is_empty() {
            return;
        }
        let targets: Vec<Moved> = moved.iter().chain(&pinned).copied().collect();
        let left = self.sweep(handle, &targets);
        let unpinned: Vec<Pin> = {
            let mut pins = locked(&self.pins);
            let (gone, kept) = std::mem::take(&mut *pins)
                .into_iter()
                .partition(|p| p.handle == handle && !left.contains(&p.moved.words));
            *pins = kept;
            for m in moved.iter().filter(|m| left.contains(&m.words)) {
                if !pinned.iter().any(|p| p.words == m.words) {
                    self.count(PINNED, 1);
                    pins.push(Pin {
                        handle,
                        moved: *m,
                        texture: old_texture.cloned(),
                        destroyed: false,
                        since,
                    });
                }
            }
            gone
        };
        for pin in unpinned {
            self.count(UNPINNED, 1);
            if pin.destroyed {
                locked(&self.placeholders).given_back(pin.moved.view);
            }
            (self.retire)(Unpinned {
                ctx: self.ctx,
                view: pin.destroyed.then_some(pin.moved.view),
                texture: pin.texture,
                since: pin.since,
            });
        }
    }

    fn arm_counts(&self) -> Vec<(&'static str, u64)> {
        let c = self.counts();
        vec![
            ("native_rewritten", c.rewritten),
            ("native_refused", c.refused),
            ("native_cleared", c.cleared),
            ("native_unmirrored", c.unmirrored),
            ("native_swept", c.swept),
            ("native_pinned", c.pinned),
            ("native_unpinned", c.unpinned),
            ("native_not_unique", c.not_unique),
            ("native_drained", c.drained),
        ]
    }

    /// Not a pinned view (destroyed with its pin), nor the shared zero view.
    fn destroy(&self, view: VkImageView) {
        if let Some(pin) = locked(&self.pins)
            .iter_mut()
            .find(|p| p.moved.view == view)
        {
            pin.destroyed = true;
            return;
        }
        {
            let mut placeholders = locked(&self.placeholders);
            if placeholders.shared.contains(&view) {
                return;
            }
            placeholders.given_back(view);
        }
        // SAFETY: a view made here, which no slot holds and no list reads any more.
        unsafe { (self.ctx.dev.destroy_image_view)(self.ctx.device, view, std::ptr::null()) };
    }
}

impl HandleViews<NativeViews> {
    /// Retired only after every command buffer open then, or closed since its views began to be made ([`Gone::since`], [`Unpinned::since`]), has retired.
    /// Not since 0: a list the title closed once and keeps would hold every view and texture let go after it was opened.
    pub(crate) fn native_after_lists(mut card: NativeViews) -> Self {
        card.retire = Box::new(|unpinned| {
            let since = unpinned.since();
            crate::d3d12x::sync::retire_since(unpinned, since)
        });
        Self::new(card, |gone: Gone<NativeViews>| {
            let since = gone.since();
            crate::d3d12x::sync::retire_since(gone, since)
        })
    }
}


const SIDE_2D: u32 = 64;
const SIDE_1D: u32 = 4096;
const SIDE_3D: u32 = 32;

/// The clamp of a placeholder, in 1/256 of a level: the `T#`'s `MIN_LOD` is 8 fractional bits.
const STEPS: u32 = 256;

struct Clamps {
    most: u32,
    free: Vec<u32>,
    next: u32,
}

impl Clamps {
    fn new(levels: u32) -> Self {
        Self {
            most: levels.saturating_sub(1) * STEPS,
            free: Vec::new(),
            next: 0,
        }
    }

    fn take(&mut self) -> Option<u32> {
        self.free.pop().or_else(|| {
            (self.next <= self.most).then(|| {
                self.next += 1;
                self.next - 1
            })
        })
    }

    fn give_back(&mut self, step: u32) {
        self.free.push(step);
    }
}

struct Pool {
    image: Arc<NativeImage>,
    clamps: Clamps,
}

#[derive(Default)]
struct Placeholders {
    pools: HashMap<(u32, u32), Vec<Pool>>,
    given: HashMap<VkImageView, ((u32, u32), usize, u32)>,
    shared: HashSet<VkImageView>,
}

/// The kind of image a view kind is of: its D3D12 dimension (2: 1D, 3: 2D, 4: 3D).
fn pool_shape(view_type: u32) -> u32 {
    match view_type {
        VK_IMAGE_VIEW_TYPE_1D | VK_IMAGE_VIEW_TYPE_1D_ARRAY => 2,
        VK_IMAGE_VIEW_TYPE_3D => 4,
        _ => 3,
    }
}

fn pool_desc(key: &ImageViewKey) -> NativeImageDesc {
    let levels = |side: u32| 32 - side.leading_zeros();
    match pool_shape(key.view_type) {
        2 => NativeImageDesc {
            image_type: VK_IMAGE_TYPE_1D,
            ..NativeImageDesc::tex2d_array(key.dxgi_format, SIDE_1D, 1, 6, levels(SIDE_1D))
        },
        4 => NativeImageDesc::tex3d(key.dxgi_format, SIDE_3D, SIDE_3D, SIDE_3D, levels(SIDE_3D)),
        _ => NativeImageDesc {
            flags: VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT,
            is_cube: true,
            ..NativeImageDesc::tex2d_array(key.dxgi_format, SIDE_2D, SIDE_2D, 6, levels(SIDE_2D))
        },
    }
}

impl Placeholders {
    fn make(
        &mut self,
        ctx: &'static VkContext,
        key: &ImageViewKey,
        count: &dyn Fn(usize),
    ) -> Option<VkImageView> {
        let pool_key = (key.dxgi_format, key.view_type);
        let pools = self.pools.entry(pool_key).or_default();
        let mut found = pools
            .iter_mut()
            .enumerate()
            .find_map(|(i, p)| p.clamps.take().map(|step| (i, step)));
        if found.is_none() {
            let Some(pool) = new_pool(ctx, key) else {
                count(NOT_UNIQUE);
                let view = crate::d3d12x::textures::zero_view(&zero_desc(key), *key)?;
                self.shared.insert(view);
                return Some(view);
            };
            count(POOLS);
            pools.push(pool);
            let i = pools.len() - 1;
            found = pools[i].clamps.take().map(|step| (i, step));
        }
        let (i, step) = found?;
        if !ctx.extensions.image_view_min_lod && step != 0 {
            count(NOT_UNIQUE);
        }
        let Some(view) = placeholder_view(ctx, &pools[i].image, key, step) else {
            pools[i].clamps.give_back(step);
            return None;
        };
        self.given.insert(view, (pool_key, i, step));
        Some(view)
    }

    fn given_back(&mut self, view: VkImageView) {
        if let Some((pool_key, i, step)) = self.given.remove(&view)
            && let Some(pool) = self.pools.get_mut(&pool_key).and_then(|p| p.get_mut(i))
        {
            pool.clamps.give_back(step);
        }
    }
}

fn zero_desc(key: &ImageViewKey) -> ResourceDesc {
    ResourceDesc {
        dimension: pool_shape(key.view_type),
        alignment: 0,
        width: 1,
        height: 1,
        depth_or_array_size: 1,
        mip_levels: 1,
        format: key.dxgi_format,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0,
    }
}

fn new_pool(ctx: &'static VkContext, key: &ImageViewKey) -> Option<Pool> {
    let image = Arc::new(NativeImage::create(ctx, pool_desc(key)).ok()?);
    let levels = image.desc.mip_levels.max(1);
    let layers = if image.desc.image_type == VK_IMAGE_TYPE_3D {
        1
    } else {
        image.desc.array_layers
    };
    crate::d3d12x::sync::init_image(crate::d3d12x::sync::ImageInit {
        image: image.clone(),
        aspect: image.format_info.aspect_mask(),
        mips: levels,
        layers,
    });
    crate::d3d12x::sync::zero_image(image.clone());
    Some(Pool {
        image,
        clamps: Clamps::new(levels),
    })
}

fn placeholder_view(
    ctx: &'static VkContext,
    image: &NativeImage,
    key: &ImageViewKey,
    step: u32,
) -> Option<VkImageView> {
    let (format, aspect) =
        view_format(&image.format_info, key.dxgi_format, false, key.is_stencil());
    if !image.allows_view_format(format) || dxgi_format_info(key.dxgi_format).is_none() {
        return None;
    }
    let layers = if image.desc.image_type == VK_IMAGE_TYPE_3D {
        1
    } else {
        image.desc.array_layers.max(1)
    };
    let layer_count = match key.view_type {
        VK_IMAGE_VIEW_TYPE_CUBE | VK_IMAGE_VIEW_TYPE_CUBE_ARRAY => 6,
        VK_IMAGE_VIEW_TYPE_1D_ARRAY | VK_IMAGE_VIEW_TYPE_2D_ARRAY => {
            key.layer_count.clamp(1, layers)
        }
        _ => 1,
    };
    let clamp = VkImageViewMinLodCreateInfoEXT {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,
        pNext: std::ptr::null(),
        minLod: step as f32 / STEPS as f32,
    };
    let clamped = step != 0 && ctx.extensions.image_view_min_lod;
    let usage = VkImageViewUsageCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,
        pNext: if clamped {
            (&raw const clamp).cast()
        } else {
            std::ptr::null()
        },
        usage: VK_IMAGE_USAGE_SAMPLED_BIT,
    };
    let zero = VK_COMPONENT_SWIZZLE_ZERO;
    let info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: (&raw const usage).cast(),
        flags: 0,
        image: image.image,
        viewType: key.view_type,
        format,
        components: VkComponentMapping {
            r: zero,
            g: zero,
            b: zero,
            a: zero,
        },
        subresourceRange: VkImageSubresourceRange {
            aspectMask: aspect,
            baseMipLevel: 0,
            levelCount: image.desc.mip_levels.max(1),
            baseArrayLayer: 0,
            layerCount: layer_count,
        },
    };
    let mut view = VK_NULL_HANDLE;
    // SAFETY: a view of a live image, of levels and layers inside it.
    let res =
        unsafe { (ctx.dev.create_image_view)(ctx.device, &info, std::ptr::null(), &mut view) };
    (res == VK_SUCCESS && view != VK_NULL_HANDLE).then_some(view)
}
