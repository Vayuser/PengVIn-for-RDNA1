
use std::fmt::Debug;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use pengvin_probe::Mutex;
use smallvec::SmallVec;

use super::HandleView;
use crate::clock::Instant;
use crate::d3d12x::descriptors::ImageSlotWords;
use crate::d3d12x::slot_map::FastMap;
use crate::d3d12x::textures::ImageViewKey;

pub(crate) trait Card: Sized + Send + Sync + 'static {
    type Texture: Send + Sync + 'static;
    type View: Copy + Eq + Hash + Debug + Send + 'static;

    fn levels(&self, texture: &Self::Texture) -> u32;
    fn make(&self, texture: &Self::Texture, key: &ImageViewKey) -> Option<Self::View>;
    fn make_ready(&self, _texture: &Self::Texture, _keys: &[ImageViewKey]) {}
    fn unused_ready(&self, _texture: &Self::Texture) -> Vec<Self::View> {
        Vec::new()
    }
    fn placeholder(&self, key: &ImageViewKey) -> Option<Self::View>;
    fn words(
        &self,
        host: Self::View,
        texture: Option<&Arc<Self::Texture>>,
        view: &HandleView,
        at: u64,
    ) -> Option<ImageSlotWords>;
    fn store(
        &self,
        at: u64,
        view: &HandleView,
        texture: Option<&Arc<Self::Texture>>,
        words: &[u32; 8],
        store: &mut dyn FnMut(),
    );
    fn repoint(
        &self,
        handle: u64,
        old: Self::View,
        new: Self::View,
        old_texture: Option<&Arc<Self::Texture>>,
        texture: &Arc<Self::Texture>,
    ) -> usize;
    fn unregister(&self, handle: u64, view: Self::View);
    fn begin(&self, _handle: u64) {}
    fn end(&self, _handle: u64, _gone: &mut Gone<Self>) {}
    fn pinned_handles(&self) -> Vec<u64> {
        Vec::new()
    }
    fn released(&self, _handle: u64) {}
    fn arm_counts(&self) -> Vec<(&'static str, u64)> {
        Vec::new()
    }
    fn destroy(&self, view: Self::View);
}

pub(crate) fn host_key(key: &ImageViewKey, first: u32, levels: u32) -> (ImageViewKey, bool) {
    let levels = levels.max(1);
    let base = key
        .base_mip
        .max(first)
        .saturating_sub(first)
        .min(levels - 1);
    let end = key.base_mip.saturating_add(key.mip_count);
    let count = end
        .saturating_sub(first)
        .saturating_sub(base)
        .clamp(1, levels - base);
    let clamp = f32::from_bits(key.min_lod) - first as f32;
    let min_lod = if clamp > base as f32 {
        clamp.to_bits()
    } else {
        0
    };
    let host = ImageViewKey {
        base_mip: base,
        mip_count: count,
        min_lod,
        ..*key
    };
    (host, key.base_mip < first)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub made: u64,
    pub clamped: u64,
    pub unmade: u64,
    pub shows: u64,
    pub repointed: u64,
    pub repointed_pending: u64,
    pub stale_shows: u64,
    pub late_shows: u64,
    pub stale_views: u64,
    pub placeholders: u64,
    pub released_unshown: u64,
}

const COUNTS: usize = 11;
const MADE: usize = 0;
const CLAMPED: usize = 1;
const UNMADE: usize = 2;
const SHOWS: usize = 3;
const REPOINTED: usize = 4;
const STALE_SHOWS: usize = 5;
const STALE_VIEWS: usize = 6;
const PLACEHOLDERS: usize = 7;
const LATE_SHOWS: usize = 8;
const REPOINTED_PENDING: usize = 9;
const RELEASED_UNSHOWN: usize = 10;

struct Entry<C: Card> {
    shown: Option<(u32, Arc<C::Texture>)>,
    order: u64,
    views: Vec<(ImageViewKey, C::View)>,
    waiting: Option<Instant>,
    since: u64,
}

pub(crate) struct Gone<C: Card> {
    card: Arc<C>,
    pub(super) views: SmallVec<[C::View; 1]>,
    pub(super) textures: SmallVec<[Arc<C::Texture>; 1]>,
    pub(super) since: u64,
}

impl<C: Card> Gone<C> {
    fn is_empty(&self) -> bool {
        self.views.is_empty() && self.textures.is_empty()
    }

    pub(crate) fn since(&self) -> u64 {
        self.since
    }
}

impl<C: Card> Drop for Gone<C> {
    fn drop(&mut self) {
        for view in self.views.drain(..) {
            self.card.destroy(view);
        }
        self.textures.clear();
    }
}

const SHARDS: usize = 64;

#[repr(align(64))]
struct Shard<C: Card>(Mutex<FastMap<u64, Entry<C>>>);

#[inline]
fn shard_index(handle: u64) -> usize {
    (handle.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) as usize
}

pub(crate) struct HandleViews<C: Card> {
    card: Arc<C>,
    retire: Box<dyn Fn(Gone<C>) + Send + Sync>,
    handles: [Shard<C>; SHARDS],
    counts: [AtomicU64; COUNTS],
    clock: fn() -> u64,
}

impl<C: Card> HandleViews<C> {
    pub(crate) fn new(card: C, retire: impl Fn(Gone<C>) + Send + Sync + 'static) -> Self {
        Self {
            card: Arc::new(card),
            retire: Box::new(retire),
            handles: std::array::from_fn(|_| Shard(Mutex::new(FastMap::default()))),
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
            clock: crate::d3d12x::sync::now,
        }
    }

    pub(crate) fn card(&self) -> &C {
        &self.card
    }

    pub(crate) fn counts(&self) -> Counts {
        let c = |i: usize| self.counts[i].load(Relaxed);
        Counts {
            made: c(MADE),
            clamped: c(CLAMPED),
            unmade: c(UNMADE),
            shows: c(SHOWS),
            repointed: c(REPOINTED),
            repointed_pending: c(REPOINTED_PENDING),
            stale_shows: c(STALE_SHOWS),
            late_shows: c(LATE_SHOWS),
            stale_views: c(STALE_VIEWS),
            placeholders: c(PLACEHOLDERS),
            released_unshown: c(RELEASED_UNSHOWN),
        }
    }

    fn count(&self, what: usize, n: u64) {
        self.counts[what].fetch_add(n, Relaxed);
    }

    fn gone(&self, since: u64) -> Gone<C> {
        Gone {
            card: self.card.clone(),
            views: SmallVec::new(),
            textures: SmallVec::new(),
            since,
        }
    }

    fn let_go(&self, gone: Gone<C>) {
        if !gone.is_empty() {
            (self.retire)(gone);
        }
    }

    fn locked(&self, handle: u64) -> pengvin_probe::MutexGuard<'_, FastMap<u64, Entry<C>>> {
        self.handles[shard_index(handle)]
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn open(&self, handle: u64) {
        let since = (self.clock)();
        self.locked(handle).entry(handle).or_insert_with(|| Entry {
            shown: None,
            order: 0,
            views: Vec::new(),
            waiting: None,
            since,
        });
    }

    pub(crate) fn release(&self, handle: u64) {
        let mut gone = self.gone(0);
        if let Some(entry) = self.locked(handle).remove(&handle) {
            if entry.shown.is_none() && !entry.views.is_empty() {
                self.count(RELEASED_UNSHOWN, 1);
            }
            gone.since = entry.since;
            self.card.begin(handle);
            for (_, view) in entry.views {
                self.card.unregister(handle, view);
                gone.views.push(view);
            }
            if let Some((_, old)) = entry.shown {
                gone.textures.push(old);
            }
            self.card.end(handle, &mut gone);
            self.card.released(handle);
        }
        self.let_go(gone);
    }

    pub(crate) fn retry_pins(&self) {
        for handle in self.card.pinned_handles() {
            let mut gone = self.gone((self.clock)());
            {
                let handles = self.locked(handle);
                self.card.end(handle, &mut gone);
                if !handles.contains_key(&handle) {
                    self.card.released(handle);
                }
            }
            self.let_go(gone);
        }
    }

    #[cfg(test)]
    pub(crate) fn view(&self, view: &HandleView) -> Option<C::View> {
        let mut handles = self.locked(view.handle);
        self.resolve(self.entry(&mut handles, view)?, view)
    }

    pub(crate) fn publish(
        &self,
        view: &HandleView,
        at: u64,
        write: impl FnOnce(ImageSlotWords, &mut dyn FnMut(&mut dyn FnMut())) -> [u32; 8],
    ) -> Option<[u32; 8]> {
        let mut handles = self.locked(view.handle);
        let entry = self.entry(&mut handles, view)?;
        let host = self.resolve(entry, view)?;
        let texture = entry.shown.as_ref().map(|(_, t)| t);
        let words = self.card.words(host, texture, view, at)?;
        let card = &self.card;
        Some(write(words, &mut |store: &mut dyn FnMut()| {
            card.store(at, view, texture, &words.slot, store)
        }))
    }

    pub(crate) fn unshown(&self) -> (usize, usize) {
        let mut out = (0, 0);
        for shard in &self.handles {
            let handles = shard.0.lock().unwrap_or_else(|e| e.into_inner());
            for entry in handles.values() {
                if entry.shown.is_none() && !entry.views.is_empty() {
                    out.0 += 1;
                    out.1 += entry.views.len();
                }
            }
        }
        out
    }

    pub(crate) fn showing(&self, handle: u64) -> bool {
        self.locked(handle).get(&handle).is_some_and(|e| e.shown.is_some())
    }

    pub(crate) fn unshown_with_views(&self, handle: u64) -> bool {
        self.locked(handle)
            .get(&handle)
            .is_some_and(|e| e.shown.is_none() && !e.views.is_empty())
    }

    pub(crate) fn keys(&self) -> (usize, usize) {
        let mut most = 0;
        let mut sum = 0;
        for shard in &self.handles {
            let handles = shard.0.lock().unwrap_or_else(|e| e.into_inner());
            for entry in handles.values() {
                let n = entry.views.len();
                most = most.max(n);
                sum += n;
            }
        }
        (most, sum)
    }

    pub(crate) fn waiting(&self, now: Instant, longer: std::time::Duration) -> (u64, Vec<u64>) {
        let mut count = 0;
        let mut stuck = Vec::new();
        for shard in &self.handles {
            let handles = shard.0.lock().unwrap_or_else(|e| e.into_inner());
            for (&handle, entry) in handles.iter() {
                let Some(since) = entry.waiting else { continue };
                count += 1;
                if now - since >= longer {
                    stuck.push(handle);
                }
            }
        }
        (count, stuck)
    }

    fn entry<'a>(
        &self,
        handles: &'a mut FastMap<u64, Entry<C>>,
        view: &HandleView,
    ) -> Option<&'a mut Entry<C>> {
        let entry = handles.get_mut(&view.handle);
        if entry.is_none() {
            self.count(STALE_VIEWS, 1);
        }
        entry
    }

    fn resolve(&self, entry: &mut Entry<C>, view: &HandleView) -> Option<C::View> {
        if let Some(&(_, made)) = entry.views.iter().find(|(key, _)| *key == view.key) {
            return Some(made);
        }
        let made = match &entry.shown {
            Some((first, texture)) => self.make(texture, *first, &view.key)?,
            None => {
                let Some(made) = self.card.placeholder(&view.key) else {
                    self.count(UNMADE, 1);
                    return None;
                };
                self.count(PLACEHOLDERS, 1);
                entry.waiting.get_or_insert_with(Instant::now);
                made
            }
        };
        if entry.views.is_empty() {
            entry.views.reserve_exact(1);
        }
        entry.views.push((view.key, made));
        Some(made)
    }

    pub(crate) fn make_ready(&self, handle: u64, first: u32, texture: &C::Texture) {
        let levels = self.card.levels(texture);
        let keys: SmallVec<[ImageViewKey; 1]> = match self.locked(handle).get(&handle) {
            Some(entry) => entry
                .views
                .iter()
                .map(|(key, _)| host_key(key, first, levels).0)
                .collect(),
            None => return,
        };
        self.card.make_ready(texture, &keys);
    }

    fn make(&self, texture: &C::Texture, first: u32, key: &ImageViewKey) -> Option<C::View> {
        let (host, clamped) = host_key(key, first, self.card.levels(texture));
        if clamped {
            self.count(CLAMPED, 1);
        }
        let made = self.card.make(texture, &host);
        self.count(if made.is_some() { MADE } else { UNMADE }, 1);
        made
    }

    pub(crate) fn show(
        &self,
        handle: u64,
        first: u32,
        texture: &Arc<C::Texture>,
        order: u64,
        pending: bool,
    ) {
        let mut gone = self.gone(0);
        {
            let mut handles = self.locked(handle);
            let Some(entry) = handles.get_mut(&handle) else {
                self.count(STALE_SHOWS, 1);
                return;
            };
            if order < entry.order {
                self.count(LATE_SHOWS, 1);
                return;
            }
            entry.order = order;
            self.count(SHOWS, 1);
            if entry
                .shown
                .as_ref()
                .is_some_and(|(f, t)| *f == first && Arc::ptr_eq(t, texture))
            {
                return;
            }
            gone.since = std::mem::replace(&mut entry.since, (self.clock)());
            let mut repointed = 0;
            let old_texture = entry.shown.as_ref().map(|(_, t)| t);
            self.card.begin(handle);
            entry.views.retain_mut(|(key, view)| {
                let old = *view;
                gone.views.push(old);
                match self.make(texture, first, key) {
                    Some(new) => {
                        repointed += self.card.repoint(handle, old, new, old_texture, texture);
                        *view = new;
                        true
                    }
                    None => {
                        self.card.unregister(handle, old);
                        false
                    }
                }
            });
            gone.views.extend(self.card.unused_ready(texture));
            self.count(REPOINTED, repointed as u64);
            if pending {
                self.count(REPOINTED_PENDING, repointed as u64);
            }
            if let Some((_, old)) = entry.shown.replace((first, texture.clone())) {
                gone.textures.push(old);
            }
            self.card.end(handle, &mut gone);
            entry.waiting = None;
        }
        self.let_go(gone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Debug)]
    struct Tex {
        id: u32,
        levels: u32,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Call {
        Make(u64, u32, u32, u32),
        Placeholder(u64),
        Words(u64, u32, u64),
        Store(u64, u32, u64),
        Repoint(u64, u64, u32),
        Of(u64, u32),
        Unregister(u64),
        Destroy(u64),
    }

    #[derive(Default)]
    struct Calls {
        calls: Mutex<Vec<Call>>,
        next: AtomicU64,
        slots: Mutex<HashMap<u64, usize>>,
        refuse: std::sync::atomic::AtomicBool,
        of: Mutex<Vec<(u64, Call)>>,
        brackets: Mutex<Vec<(u64, Option<u32>, usize)>>,
    }

    impl Card for Calls {
        type Texture = Tex;
        type View = u64;

        fn levels(&self, texture: &Tex) -> u32 {
            texture.levels
        }

        fn make(&self, texture: &Tex, key: &ImageViewKey) -> Option<u64> {
            if self.refuse.load(Relaxed) {
                return None;
            }
            let view = 100 + self.next.fetch_add(1, Relaxed);
            self.calls.lock().unwrap().push(Call::Make(
                view,
                texture.id,
                key.base_mip,
                key.mip_count,
            ));
            Some(view)
        }

        fn placeholder(&self, _: &ImageViewKey) -> Option<u64> {
            if self.refuse.load(Relaxed) {
                return None;
            }
            let view = 100 + self.next.fetch_add(1, Relaxed);
            self.calls.lock().unwrap().push(Call::Placeholder(view));
            Some(view)
        }

        fn words(
            &self,
            host: u64,
            texture: Option<&Arc<Tex>>,
            _: &HandleView,
            at: u64,
        ) -> Option<ImageSlotWords> {
            let id = texture.map_or(0, |t| t.id);
            self.calls.lock().unwrap().push(Call::Words(host, id, at));
            let mut slot = [0u32; 8];
            slot[0] = host as u32;
            Some(ImageSlotWords { slot })
        }

        fn store(
            &self,
            at: u64,
            _: &HandleView,
            texture: Option<&Arc<Tex>>,
            words: &[u32; 8],
            store: &mut dyn FnMut(),
        ) {
            let id = texture.map_or(0, |t| t.id);
            let call = Call::Store(at, id, u64::from(words[0]));
            self.calls.lock().unwrap().push(call);
            store();
        }

        fn repoint(
            &self,
            handle: u64,
            old: u64,
            new: u64,
            old_texture: Option<&Arc<Tex>>,
            texture: &Arc<Tex>,
        ) -> usize {
            let call = Call::Repoint(old, new, texture.id);
            self.calls.lock().unwrap().push(call);
            let of = Call::Of(handle, old_texture.map_or(0, |t| t.id));
            self.of.lock().unwrap().push((old, of));
            let mut slots = self.slots.lock().unwrap();
            let n = slots.remove(&old).unwrap_or(0);
            *slots.entry(new).or_default() += n;
            n
        }

        fn unregister(&self, handle: u64, view: u64) {
            self.calls.lock().unwrap().push(Call::Unregister(view));
            self.of.lock().unwrap().push((view, Call::Of(handle, 0)));
            self.slots.lock().unwrap().remove(&view);
        }

        fn begin(&self, handle: u64) {
            let made = self.of.lock().unwrap().len();
            self.brackets.lock().unwrap().push((handle, None, made));
        }

        fn end(&self, handle: u64, gone: &mut Gone<Self>) {
            let made = self.of.lock().unwrap().len();
            let old = gone.textures.first().map_or(0, |t| t.id);
            self.brackets.lock().unwrap().push((handle, Some(old), made));
        }

        fn destroy(&self, view: u64) {
            self.calls.lock().unwrap().push(Call::Destroy(view));
        }
    }

    impl Calls {
        fn take(&self) -> Vec<Call> {
            std::mem::take(&mut *self.calls.lock().unwrap())
        }

        fn slot(&self, view: u64) {
            *self.slots.lock().unwrap().entry(view).or_default() += 1;
        }
    }

    type Retired = Arc<Mutex<Vec<Gone<Calls>>>>;

    fn views() -> (HandleViews<Calls>, Retired) {
        let retired = Retired::default();
        let keep = retired.clone();
        let views = HandleViews::new(Calls::default(), move |g| keep.lock().unwrap().push(g));
        (views, retired)
    }

    fn key(base_mip: u32, mip_count: u32) -> ImageViewKey {
        ImageViewKey {
            dxgi_format: 71,
            view_type: 1,
            base_mip,
            mip_count,
            base_layer: 0,
            layer_count: 1,
            swizzle_mapping: 0x1688,
            usage: crate::vk::ffi::VK_IMAGE_USAGE_SAMPLED_BIT,
            min_lod: 0,
            plane_slice: 0,
        }
    }

    fn view(handle: u64, base_mip: u32, mip_count: u32) -> HandleView {
        HandleView {
            handle,
            key: key(base_mip, mip_count),
            levels: 12,
            // SAFETY: a description of integers only, all 0.
            desc: unsafe { std::mem::zeroed() },
        }
    }

    fn tex(id: u32, first: u32) -> Arc<Tex> {
        Arc::new(Tex {
            id,
            levels: 12 - first,
        })
    }

    fn show(views: &HandleViews<Calls>, handle: u64, first: u32, texture: &Arc<Tex>) {
        static ORDER: AtomicU64 = AtomicU64::new(0);
        views.show(handle, first, texture, ORDER.fetch_add(1, Relaxed) + 1, false);
    }

    const H: u64 = crate::d3d12x::streamed_textures::handles::HANDLE | 1 << 24 | 3;
    const OTHER: u64 = crate::d3d12x::streamed_textures::handles::HANDLE | 1 << 24 | 4;

    #[test]
    fn a_view_is_of_the_levels_the_texture_holds_in_its_own() {
        assert_eq!(host_key(&key(4, 8), 4, 8).0.base_mip, 0);
        assert_eq!(host_key(&key(4, 8), 4, 8).0.mip_count, 8);
        let (k, clamped) = host_key(&key(6, 3), 2, 10);
        assert_eq!((k.base_mip, k.mip_count, clamped), (4, 3, false));
        let (k, clamped) = host_key(&key(0, 12), 3, 9);
        assert_eq!((k.base_mip, k.mip_count, clamped), (0, 9, true));
        let (k, clamped) = host_key(&key(1, 2), 5, 7);
        assert_eq!((k.base_mip, k.mip_count, clamped), (0, 1, true));
        let (k, _) = host_key(&key(11, 4), 0, 12);
        assert_eq!((k.base_mip, k.mip_count), (11, 1));
        let (k, _) = host_key(&key(4, 8), 4, 8);
        assert_eq!(
            (k.dxgi_format, k.view_type, k.layer_count, k.swizzle_mapping),
            (71, 1, 1, 0x1688)
        );
    }

    #[test]
    fn the_clamp_is_shifted_with_the_levels() {
        let clamp = |lod: f32, base: u32, first: u32| {
            let k = ImageViewKey {
                min_lod: lod.to_bits(),
                ..key(base, 12 - base)
            };
            f32::from_bits(host_key(&k, first, 12 - first).0.min_lod)
        };
        assert_eq!(clamp(4.5, 2, 2), 2.5);
        assert_eq!(clamp(4.5, 2, 0), 4.5);
        assert_eq!(clamp(4.5, 2, 5), 0.0);
    }

    #[test]
    fn a_show_repoints_every_slot_that_shows_the_handle() {
        let (views, retired) = views();
        views.open(H);
        views.open(OTHER);
        let t1 = tex(1, 4);
        show(&views, H, 4, &t1);
        show(&views, OTHER, 4, &tex(9, 4));
        let all = views
            .view(&view(H, 4, 8))
            .expect("a view of the texture shown");
        let some = views.view(&view(H, 6, 3)).expect("a view of some levels");
        let other = views.view(&view(OTHER, 4, 8)).unwrap();
        assert_eq!(views.view(&view(H, 4, 8)), Some(all), "made once");
        views.card().slot(all);
        views.card().slot(all);
        views.card().slot(some);
        views.card().slot(other);
        let mut made = views.card().take();
        made.sort_by_key(|c| format!("{c:?}"));
        assert_eq!(
            made,
            [
                Call::Make(all, 1, 0, 8),
                Call::Make(some, 1, 2, 3),
                Call::Make(other, 9, 0, 8)
            ]
        );

        let t2 = tex(2, 2);
        show(&views, H, 2, &t2);
        let calls = views.card().take();
        let new_of = |old: u64| {
            calls.iter().find_map(|c| match *c {
                Call::Repoint(o, n, 2) if o == old => Some(n),
                _ => None,
            })
        };
        let (new_all, new_some) = (new_of(all).unwrap(), new_of(some).unwrap());
        assert!(calls.contains(&Call::Make(new_all, 2, 2, 8)), "{calls:?}");
        assert!(calls.contains(&Call::Make(new_some, 2, 4, 3)), "{calls:?}");
        assert_eq!(calls.len(), 4, "the other handle's view is left: {calls:?}");
        assert_eq!(views.counts().repointed, 3);
        assert_eq!(views.view(&view(H, 6, 3)), Some(new_some));

        let gone = retired.lock().unwrap().pop().expect("retired");
        assert!(retired.lock().unwrap().is_empty());
        assert_eq!(Arc::strong_count(&t1), 2);
        drop(gone);
        let mut destroyed = views.card().take();
        destroyed.sort_by_key(|c| format!("{c:?}"));
        assert_eq!(destroyed, [Call::Destroy(all), Call::Destroy(some)]);
        assert_eq!(
            Arc::strong_count(&t1),
            1,
            "the old texture let go after its views"
        );
        assert_eq!(Arc::strong_count(&t2), 2);
    }

    #[test]
    fn a_show_of_a_handle_released_is_left_alone() {
        let (views, retired) = views();
        views.open(H);
        let t1 = tex(1, 0);
        show(&views, H, 0, &t1);
        let v = views.view(&view(H, 0, 12)).unwrap();
        views.card().slot(v);
        views.card().take();

        views.release(H);
        assert_eq!(views.card().take(), [Call::Unregister(v)]);
        assert_eq!(retired.lock().unwrap().len(), 1);
        retired.lock().unwrap().clear();
        assert_eq!(views.card().take(), [Call::Destroy(v)]);
        assert_eq!(Arc::strong_count(&t1), 1);

        let t2 = tex(2, 0);
        show(&views, H, 0, &t2);
        assert_eq!(views.card().take(), []);
        assert_eq!(Arc::strong_count(&t2), 1, "nothing keeps it");
        assert!(retired.lock().unwrap().is_empty());
        assert_eq!(views.view(&view(H, 0, 12)), None);
        let c = views.counts();
        assert_eq!((c.stale_shows, c.stale_views, c.shows), (1, 1, 1));
        show(&views, OTHER, 0, &t2);
        assert_eq!(views.counts().stale_shows, 2);
        assert_eq!(views.card().take(), []);
    }

    #[test]
    fn a_view_before_the_first_texture_is_a_placeholder_until_it() {
        let (views, retired) = views();
        views.open(H);
        let p = views.view(&view(H, 4, 8)).expect("a placeholder");
        assert_eq!(views.view(&view(H, 4, 8)), Some(p), "given once");
        views.card().slot(p);
        assert_eq!(views.card().take(), [Call::Placeholder(p)]);
        assert_eq!(views.counts().placeholders, 1);
        show(&views, H, 4, &tex(1, 4));
        let calls = views.card().take();
        let Some(&Call::Make(made, 1, 0, 8)) = calls.first() else {
            panic!("{calls:?}");
        };
        assert_eq!(calls[1..], [Call::Repoint(p, made, 1)]);
        assert_eq!(views.counts().repointed, 1);
        assert_eq!(views.view(&view(H, 4, 8)), Some(made));
        retired.lock().unwrap().clear();
        assert_eq!(views.card().take(), [Call::Destroy(p)]);
        views.open(OTHER);
        views.card().refuse.store(true, Relaxed);
        assert_eq!(views.view(&view(OTHER, 0, 12)), None);
        assert_eq!(views.counts().unmade, 1);
    }

    #[test]
    fn a_view_the_card_cannot_make_again_goes_back_to_the_dummy() {
        let (views, retired) = views();
        views.open(H);
        show(&views, H, 0, &tex(1, 0));
        let v = views.view(&view(H, 0, 12)).unwrap();
        views.card().slot(v);
        views.card().take();
        views.card().refuse.store(true, Relaxed);
        show(&views, H, 2, &tex(2, 2));
        assert_eq!(views.card().take(), [Call::Unregister(v)]);
        assert_eq!(views.counts().unmade, 1);
        retired.lock().unwrap().clear();
        assert_eq!(views.card().take(), [Call::Destroy(v)]);
        views.card().refuse.store(false, Relaxed);
        let again = views.view(&view(H, 0, 12)).unwrap();
        assert_eq!(views.card().take(), [Call::Make(again, 2, 0, 10)]);
        assert_eq!(views.counts().clamped, 2);
    }

    #[test]
    fn a_show_or_release_on_another_thread_finds_the_slot_taken() {
        for release in [false, true] {
            let (views, _retired) = views();
            views.open(H);
            show(&views, H, 0, &tex(1, 0));
            let other = || {
                if release {
                    views.release(H);
                } else {
                    show(&views, H, 2, &tex(2, 2));
                }
            };
            let mut waited = false;
            let given = views.publish(&view(H, 0, 12), 0x40, |words, store| {
                match views.handles[shard_index(H)].0.try_lock() {
                    Ok(free) => {
                        drop(free);
                        other();
                    }
                    Err(_) => waited = true,
                }
                store(&mut || views.card().slot(u64::from(words.slot[0])));
                words.slot
            });
            assert!(given.is_some());
            if waited {
                other();
            }
            let live: Vec<u64> = views
                .locked(H)
                .get(&H)
                .map(|e| e.views.iter().map(|&(_, v)| v).collect())
                .unwrap_or_default();
            let slots = views.card().slots.lock().unwrap().clone();
            for (&v, &n) in &slots {
                assert!(
                    n == 0 || live.contains(&v),
                    "release {release}: {n} slot(s) name view {v}, which the entry no longer \
                     holds (it holds {live:?}): {:?}",
                    views.card().take()
                );
            }
        }
    }

    #[test]
    fn a_view_is_stored_at_the_titles_slot_by_the_card_with_its_texture() {
        let (views, _retired) = views();
        views.open(H);
        let mut stored = Vec::new();
        let words = views.publish(&view(H, 4, 8), 0x1000, |words, store| {
            store(&mut || stored.push(words.slot));
            words.slot
        });
        let p = views.view(&view(H, 4, 8)).unwrap();
        assert_eq!(words.map(|w| u64::from(w[0])), Some(p));
        assert_eq!(stored.len(), 1, "written once, by the card's store");
        assert_eq!(
            views.card().take(),
            [
                Call::Placeholder(p),
                Call::Words(p, 0, 0x1000),
                Call::Store(0x1000, 0, p)
            ]
        );
        views.card().slot(p);
        show(&views, H, 4, &tex(7, 4));
        let made = views.view(&view(H, 4, 8)).unwrap();
        assert!(views.card().take().contains(&Call::Repoint(p, made, 7)));
        views.publish(&view(H, 4, 8), 0x1020, |words, store| {
            store(&mut || {});
            words.slot
        });
        assert_eq!(
            views.card().take(),
            [Call::Words(made, 7, 0x1020), Call::Store(0x1020, 7, made)]
        );
        let mut wrote = false;
        let none = views.publish(&view(OTHER, 0, 12), 0x1040, |w, _| {
            wrote = true;
            w.slot
        });
        assert_eq!((none, wrote), (None, false));
    }

    #[test]
    fn a_repoint_or_unregister_names_the_handle_and_the_old_views_texture() {
        let (views, _retired) = views();
        views.open(H);
        views.open(OTHER);
        let p = views.view(&view(H, 0, 12)).unwrap();
        let o = views.view(&view(OTHER, 0, 12)).unwrap();
        show(&views, H, 0, &tex(1, 0));
        let v1 = views.view(&view(H, 0, 12)).unwrap();
        show(&views, H, 2, &tex(2, 2));
        let v2 = views.view(&view(H, 0, 12)).unwrap();
        views.release(H);
        views.release(OTHER);
        let of = std::mem::take(&mut *views.card().of.lock().unwrap());
        assert_eq!(
            of,
            [
                (p, Call::Of(H, 0)),
                (v1, Call::Of(H, 1)),
                (v2, Call::Of(H, 0)),
                (o, Call::Of(OTHER, 0)),
            ],
            "the handle's key is the handle, the same across shows"
        );
    }

    #[test]
    fn a_show_or_release_is_bracketed_by_begin_and_end() {
        let (views, _retired) = views();
        views.open(H);
        let _ = views.view(&view(H, 0, 12)).unwrap();
        let _ = views.view(&view(H, 1, 11)).unwrap();
        let t1 = tex(1, 0);
        show(&views, H, 0, &t1);
        show(&views, H, 0, &t1);
        show(&views, H, 2, &t1);
        views.release(H);
        let brackets = std::mem::take(&mut *views.card().brackets.lock().unwrap());
        assert_eq!(
            brackets,
            [
                (H, None, 0),
                (H, Some(0), 2),
                (H, None, 2),
                (H, Some(1), 4),
                (H, None, 4),
                (H, Some(1), 6),
            ],
            "the placeholders' show, the same texture at a new first, the release"
        );
    }

    #[test]
    fn the_same_texture_shown_again_changes_nothing() {
        let (views, retired) = views();
        views.open(H);
        let t = tex(1, 3);
        show(&views, H, 3, &t);
        let v = views.view(&view(H, 3, 9)).unwrap();
        views.card().take();
        show(&views, H, 3, &t);
        assert_eq!(views.card().take(), []);
        assert!(retired.lock().unwrap().is_empty());
        assert_eq!(views.view(&view(H, 3, 9)), Some(v));
    }

    #[test]
    fn a_show_retiring_after_a_later_one_of_its_handle_is_left_alone() {
        let (views, retired) = views();
        views.open(H);
        let p = views.view(&view(H, 0, 12)).unwrap();
        views.card().slot(p);
        views.card().take();
        let (t1, t2) = (tex(1, 0), tex(2, 2));
        views.show(H, 2, &t2, 8, false);
        let v2 = views.view(&view(H, 0, 12)).unwrap();
        assert!(views.card().take().contains(&Call::Repoint(p, v2, 2)));
        views.show(H, 0, &t1, 7, false);
        assert_eq!(views.card().take(), [], "the earlier show changes nothing");
        assert_eq!(views.view(&view(H, 0, 12)), Some(v2), "t2 stands");
        let c = views.counts();
        assert_eq!((c.shows, c.late_shows, c.repointed), (1, 1, 1));
        assert_eq!(
            Arc::strong_count(&t1),
            1,
            "nothing keeps the late show's texture"
        );
        assert_eq!(Arc::strong_count(&t2), 2, "the entry keeps the texture it shows");
        let t3 = tex(3, 0);
        views.show(H, 0, &t3, 9, false);
        let v3 = views.view(&view(H, 0, 12)).unwrap();
        assert!(views.card().take().contains(&Call::Repoint(v2, v3, 3)));
        retired.lock().unwrap().clear();
        assert_eq!(Arc::strong_count(&t2), 1, "t2 let go after the lists");
    }

    #[test]
    fn a_show_on_one_handle_does_not_block_publishing_another_shard() {
        use std::sync::mpsc;

        struct BlockingCard {
            inner: Calls,
            entered: Mutex<Option<mpsc::Sender<()>>>,
            release: Mutex<Option<mpsc::Receiver<()>>>,
        }

        impl Card for BlockingCard {
            type Texture = Tex;
            type View = u64;

            fn levels(&self, texture: &Tex) -> u32 {
                self.inner.levels(texture)
            }
            fn make(&self, texture: &Tex, key: &ImageViewKey) -> Option<u64> {
                if texture.id == 99 {
                    if let Some(tx) = self.entered.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = self.release.lock().unwrap().take() {
                        let _ = rx.recv();
                    }
                }
                self.inner.make(texture, key)
            }
            fn placeholder(&self, key: &ImageViewKey) -> Option<u64> {
                self.inner.placeholder(key)
            }
            fn words(
                &self,
                host: u64,
                texture: Option<&Arc<Tex>>,
                view: &HandleView,
                at: u64,
            ) -> Option<ImageSlotWords> {
                self.inner.words(host, texture, view, at)
            }
            fn store(
                &self,
                at: u64,
                view: &HandleView,
                texture: Option<&Arc<Tex>>,
                words: &[u32; 8],
                store: &mut dyn FnMut(),
            ) {
                self.inner.store(at, view, texture, words, store)
            }
            fn repoint(
                &self,
                handle: u64,
                old: u64,
                new: u64,
                old_texture: Option<&Arc<Tex>>,
                texture: &Arc<Tex>,
            ) -> usize {
                self.inner.repoint(handle, old, new, old_texture, texture)
            }
            fn unregister(&self, handle: u64, view: u64) {
                self.inner.unregister(handle, view)
            }
            fn destroy(&self, view: u64) {
                self.inner.destroy(view)
            }
        }

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let views = Arc::new(HandleViews::new(
            BlockingCard {
                inner: Calls::default(),
                entered: Mutex::new(Some(entered_tx)),
                release: Mutex::new(Some(release_rx)),
            },
            |_| {},
        ));
        let h_a = H;
        let h_b = (H + 1..)
            .find(|&h| shard_index(h) != shard_index(h_a))
            .unwrap();
        views.open(h_a);
        views.open(h_b);
        let _ = views.view(&view(h_a, 0, 12)).unwrap();

        let v_a = Arc::clone(&views);
        let worker = std::thread::spawn(move || {
            v_a.show(h_a, 0, &tex(99, 0), 1, false);
        });
        entered_rx.recv().unwrap();

        let published = views.publish(&view(h_b, 0, 12), 0x2000, |words, store| {
            store(&mut || {});
            words.slot
        });
        assert!(published.is_some(), "other shard publishes while h_a is in show");
        assert!(!views.showing(h_b));

        release_tx.send(()).unwrap();
        worker.join().unwrap();

        assert!(views.showing(h_a));
        assert_eq!(views.unshown(), (1, 1), "h_b unshown, h_a shown across shards");
        assert_eq!(views.keys(), (1, 2), "one view on each handle across shards");
    }
}
