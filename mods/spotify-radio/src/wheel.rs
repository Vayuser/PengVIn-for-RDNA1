// SPDX-License-Identifier: GPL-3.0-or-later
// The title owns layout and text. The host paints artwork into the empty radio
// sprite's measured rectangle, clipped to the title's scrolling viewport.
use crate::{
    LIFETIME, Services,
    backend::{Info, PAUSED, WHEEL, now, radio_on, spotify_radio_artwork},
    title::{HOOK_GATE, station_identity},
};
use pengvin_mod::hud::Overlay;
use std::{
    cell::RefCell,
    ffi::c_void,
    sync::{Mutex, atomic::Ordering},
};
const SCREEN: u32 = 0x2c790e9c;
const TEXT: usize = 0x61a2c90;
const IMAGE: usize = 0x619dba0;
const LIST: usize = 0x631b060;
const NAMES: [u32; 3] = [0xf73ec61a, 0x9809dd82, 0x9cd9cb41];
const LOGO: &[u8] = include_bytes!("../spotify.png");
const LOGO_KEY: u64 = 0x53504f544c4f474f;
const COVER_KEY: u64 = 0x53504f54434f5645;
#[derive(Clone, Copy, Default)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}
impl Rect {
    fn read(s: &Services, widget: usize) -> Option<Self> {
        let mut bytes = [0; 16];
        s.bytes(widget + 0x118, &mut bytes)?;
        let f: [f32; 4] = std::array::from_fn(|i| {
            f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        });
        f.iter()
            .all(|v| v.is_finite() && v.abs() < 100000.)
            .then_some(Self {
                x: f[2],
                y: f[3],
                w: f[0],
                h: f[1],
            })
    }
    fn normalized(self, root: Self) -> Option<Self> {
        (root.w > 0. && root.h > 0. && self.w > 0. && self.h > 0.).then_some(Self {
            x: self.x / root.w,
            y: self.y / root.h,
            w: self.w / root.w,
            h: self.h / root.h,
        })
    }
}
struct Registry {
    context: usize,
    slots: usize,
    count: usize,
    fields: [Option<usize>; 3],
    list: usize,
    images: Vec<usize>,
}
thread_local! { static REGISTRY:RefCell<Option<Registry>>=const {RefCell::new(None)}; }
#[cfg(test)]
pub(crate) fn reset_cache() {
    REGISTRY.with(|r| *r.borrow_mut() = None);
}
fn widget(s: &Services, r: &Registry, index: usize, class: usize, name: u32) -> Option<usize> {
    if index >= r.count {
        return None;
    }
    let w = s.ptr(r.slots + index * 8)?;
    (s.ptr(w)? == s.host.base + class
        && s.u32(w + 0x80)? == SCREEN
        && s.u32(w + 0x130)? == index as u32
        && s.u32(w + 0x134)? == name)
        .then_some(w)
}
pub fn fields(
    s: &Services,
    context: usize,
    slots: usize,
    count: usize,
) -> Option<[Option<usize>; 3]> {
    // Ignore other screens before scanning. The active radio registry grows as
    // the vehicle carousel is created (over 2,200 entries on this title build).
    if s.u32(s.ptr(slots)? + 0x80)? != SCREEN {
        return None;
    }
    REGISTRY.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(r) = cache.as_ref()
            && (r.context, r.slots, r.count) == (context, slots, count)
            && NAMES.iter().enumerate().all(|(i, n)| {
                r.fields[i].is_some_and(|index| widget(s, r, index, TEXT, *n).is_some())
            })
        {
            return Some(r.fields);
        }
        let mut r = Registry {
            context,
            slots,
            count,
            fields: [None; 3],
            list: 0,
            images: Vec::new(),
        };
        for i in 0..count {
            let Some(w) = s.ptr(slots + i * 8) else {
                continue;
            };
            if s.u32(w + 0x80) != Some(SCREEN) || s.u32(w + 0x130) != Some(i as u32) {
                continue;
            }
            let class = s.ptr(w)?;
            let name = s.u32(w + 0x134)?;
            if class == s.host.base + TEXT {
                if let Some(f) = NAMES.iter().position(|n| *n == name)
                    && r.fields[f].replace(i).is_some()
                {
                    return None;
                }
            } else if class == s.host.base + LIST && name == 0x01d5b133 {
                r.list = i;
            } else if class == s.host.base + IMAGE && name == 0xfdfa48e7 {
                r.images.push(i);
            }
        }
        r.fields[0]?;
        let fields = r.fields;
        *cache = Some(r);
        Some(fields)
    })
}
#[derive(Clone, Copy, Default)]
struct Tile {
    rect: Rect,
    clip: Rect,
    selected: bool,
    visible: bool,
    at: u64,
}
fn visible(s: &Services, mut w: usize, root: usize) -> bool {
    // The native UI forwards +0x155 to its render object's visibility setter
    // (0x591980 / 0x5915b0). Layout and app activation alone do not imply
    // visibility: the radio carousel remains allocated behind the weapon menu.
    for _ in 0..64 {
        if s.u8(w + 0x155) != Some(1) {
            return false;
        }
        if w == root {
            return true;
        }
        let Some(parent) = s.ptr(w + 0x70) else {
            return false;
        };
        w = parent;
    }
    false
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TileError {
    Unavailable,
    Unverified,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ownership {
    Selected,
    NotSelected,
    Unavailable,
    Unverified,
}
#[derive(Clone, Copy, Default)]
struct Selection {
    tiles: [Tile; 2],
    count: usize,
    selected: bool,
}
fn tile(s: &Services, r: &Registry) -> Result<Selection, TileError> {
    let list = widget(s, r, r.list, LIST, 0x01d5b133).ok_or(TileError::Unavailable)?;
    let identity = station_identity(s).ok_or(TileError::Unverified)?;
    let selected_rank = identity.selected.ok_or(TileError::Unverified)?;
    let station_count = identity.unlocked;
    let count = s.u32(list + 0x1c4).ok_or(TileError::Unavailable)? as usize;
    if station_count < 2 || count != station_count + 2 {
        return Err(TileError::Unverified);
    }
    let viewport = s.ptr(list + 0x70).ok_or(TileError::Unavailable)?;
    if s.ptr(viewport) != Some(s.host.base + 0x6311690) {
        return Err(TileError::Unavailable);
    }
    let clip = Rect::read(s, viewport).ok_or(TileError::Unavailable)?;
    let scroll = Rect::read(s, list).ok_or(TileError::Unavailable)?;
    let root = Rect::read(s, r.context + 0x18).ok_or(TileError::Unavailable)?;
    let mut cells = Vec::new();
    for index in &r.images {
        let w = widget(s, r, *index, IMAGE, 0xfdfa48e7).ok_or(TileError::Unverified)?;
        let content = s.ptr(w + 0x70).ok_or(TileError::Unverified)?;
        let cell = s.ptr(content + 0x70).ok_or(TileError::Unverified)?;
        if s.ptr(cell + 0x70) != Some(list) {
            continue;
        }
        let rect = Rect::read(s, content).ok_or(TileError::Unverified)?;
        if rect.w <= 0. || rect.h <= 0. {
            return Err(TileError::Unverified);
        }
        cells.push((rect.x, w, rect));
    }
    if cells.len() != station_count + 2 {
        return Err(TileError::Unverified);
    }
    cells.sort_by(|a, b| a.0.total_cmp(&b.0));
    if cells.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(TileError::Unverified);
    }
    let texture = |index: usize| -> Result<u64, TileError> {
        s.u64(cells[index].1 + 0x178).ok_or(TileError::Unverified)
    };
    if texture(0)? != texture(station_count)? || texture(1)? != texture(station_count + 1)? {
        return Err(TileError::Unverified);
    }
    let mut chosen = [None; 2];
    let mut chosen_count = 0;
    for (slot, &(_, image, content_rect)) in cells.iter().enumerate() {
        let rank = (selected_rank + slot + 2 * station_count - 3) % station_count;
        if rank != identity.rank {
            continue;
        }
        if chosen_count >= chosen.len() {
            return Err(TileError::Unverified);
        }
        if s.u64(image + 0x178).ok_or(TileError::Unverified)? != 0 {
            return Err(TileError::Unverified);
        }
        let mut rect = content_rect;
        // Children retain their layout origin while the carousel scrolls its list.
        rect.x += scroll.x - clip.x;
        rect.y += scroll.y - clip.y;
        let selected = (rect.x + rect.w * 0.5 - (clip.x + clip.w * 0.5)).abs() < 2.;
        chosen[chosen_count] = Some(Tile {
            rect: rect.normalized(root).ok_or(TileError::Unverified)?,
            clip: clip.normalized(root).ok_or(TileError::Unverified)?,
            selected,
            visible: visible(s, image, r.context + 0x18),
            at: now(),
        });
        chosen_count += 1;
    }
    if chosen_count == 0 {
        return Err(TileError::Unverified);
    }
    let mut tiles = [Tile::default(); 2];
    for (tile, slot) in tiles.iter_mut().zip(chosen.iter().take(chosen_count)) {
        *tile = slot.unwrap();
    }
    Ok(Selection {
        tiles,
        count: chosen_count,
        selected: tiles[..chosen_count].iter().any(|tile| tile.selected),
    })
}
pub fn ownership(s: &Services, context: usize) -> Ownership {
    let result = REGISTRY.with(|cache| {
        let cache = cache.borrow();
        let Some(r) = cache.as_ref() else {
            return Err(TileError::Unavailable);
        };
        if r.context != context {
            return Err(TileError::Unavailable);
        }
        tile(s, r)
    });
    match result {
        Ok(selection) if selection.selected => Ownership::Selected,
        Ok(_) => Ownership::NotSelected,
        Err(TileError::Unavailable) => Ownership::Unavailable,
        Err(TileError::Unverified) => Ownership::Unverified,
    }
}
#[cfg(test)]
pub fn selected(s: &Services, context: usize) -> Option<bool> {
    match ownership(s, context) {
        Ownership::Selected => Some(true),
        Ownership::NotSelected => Some(false),
        Ownership::Unavailable | Ownership::Unverified => None,
    }
}
pub fn update(s: &Services, context: usize) -> Option<bool> {
    let result = REGISTRY.with(|r| {
        let r = r.borrow();
        let Some(r) = r.as_ref() else {
            return Err(TileError::Unavailable);
        };
        if r.context != context {
            return Err(TileError::Unavailable);
        }
        tile(s, r)
    });
    if let Ok(mut art) = ART.try_lock() {
        match &result {
            Ok(selection) => {
                art.tiles = selection.tiles;
                art.count = selection.count;
            }
            Err(_) => art.count = 0,
        }
    }
    result.ok().map(|selection| selection.selected)
}
const EMPTY_TILE: Tile = Tile {
    rect: Rect {
        x: 0.,
        y: 0.,
        w: 0.,
        h: 0.,
    },
    clip: Rect {
        x: 0.,
        y: 0.,
        w: 0.,
        h: 0.,
    },
    selected: false,
    visible: false,
    at: 0,
};
struct Art {
    revision: u64,
    bytes: Vec<u8>,
    uploaded: Option<u64>,
    cover: bool,
    logo: bool,
    flags: u32,
    tiles: [Tile; 2],
    count: usize,
}
impl Art {
    fn image_key(&self) -> u64 {
        if radio_on(self.flags) && self.cover {
            COVER_KEY
        } else {
            LOGO_KEY
        }
    }
}
static ART: Mutex<Art> = Mutex::new(Art {
    revision: 0,
    bytes: Vec::new(),
    uploaded: None,
    cover: false,
    logo: false,
    flags: 0,
    tiles: [EMPTY_TILE, EMPTY_TILE],
    count: 0,
});
pub fn publish(runtime: *mut c_void, info: Option<&Info>, flags: u32) {
    let Ok(mut art) = ART.try_lock() else { return };
    art.flags = flags;
    // Retain the cache for power-on, but show the logo while powered off.
    if !radio_on(flags) {
        return;
    }
    let Some(info) = info else { return };
    if art.revision == info.artwork_revision {
        return;
    }
    art.revision = info.artwork_revision;
    art.bytes.clear();
    if info.title[0] == 0 && info.artist[0] == 0 {
        return;
    }
    let n = unsafe { spotify_radio_artwork(runtime, art.revision, std::ptr::null_mut(), 0) };
    if n == 0 || n > 4 * 1024 * 1024 {
        return;
    }
    let mut bytes = vec![0; n];
    if unsafe { spotify_radio_artwork(runtime, art.revision, bytes.as_mut_ptr(), n) } == n {
        art.bytes = bytes;
    }
}
pub extern "C" fn draw(o: &Overlay) {
    let _ = std::panic::catch_unwind(|| {
        let Ok(_life) = LIFETIME.try_read() else {
            return;
        };
        if HOOK_GATE.load(Ordering::Acquire) == 0 {
            return;
        }
        let Ok(mut art) = ART.try_lock() else { return };
        let now = now();
        let fresh = |tile: &Tile| {
            tile.visible && tile.at != 0 && now.saturating_sub(tile.at) <= 200_000_000
        };
        let tiles = art.tiles;
        let count = art.count.min(tiles.len());
        if art.flags & (WHEEL | PAUSED) != WHEEL
            || !tiles[..count].iter().any(fresh)
        {
            return;
        }
        let mut w = 0;
        let mut h = 0;
        unsafe {
            if !art.logo {
                art.logo = (o.image_load_memory)(
                    o.ctx,
                    LOGO_KEY,
                    LOGO.as_ptr(),
                    LOGO.len(),
                    &mut w,
                    &mut h,
                ) != 0;
            }
            if art.uploaded != Some(art.revision) {
                (o.image_release_memory)(o.ctx, COVER_KEY);
                art.cover = !art.bytes.is_empty()
                    && (o.image_load_memory)(
                        o.ctx,
                        COVER_KEY,
                        art.bytes.as_ptr(),
                        art.bytes.len(),
                        &mut w,
                        &mut h,
                    ) != 0;
                art.uploaded = Some(art.revision);
            }
            let key = art.image_key();
            for tile in &tiles[..count] {
                if !fresh(tile) {
                    continue;
                }
                let r = tile.rect;
                let c = tile.clip;
                (o.push_clip)(
                    o.ctx,
                    c.x * o.width,
                    c.y * o.height,
                    c.w * o.width,
                    c.h * o.height,
                );
                (o.image_draw_memory)(
                    o.ctx,
                    key,
                    r.x * o.width,
                    r.y * o.height,
                    r.w * o.width,
                    r.h * o.height,
                    1.,
                    1.,
                    1.,
                    1.,
                    0,
                );
                (o.pop_clip)(o.ctx);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        clear_memory, mount_wheel, put, registry_services, slots_for_rank, TEST_LOCK,
    };
    #[test]
    fn radio_off_uses_logo_even_with_cached_album_art() {
        use crate::backend::{POWERED, SELECTED, VALID};
        let on = VALID | SELECTED | POWERED | WHEEL;
        let mut art = Art {
            revision: 42,
            bytes: vec![1],
            uploaded: Some(42),
            cover: true,
            logo: true,
            flags: on,
            tiles: [Tile::default(); 2],
            count: 0,
        };
        assert_eq!(art.image_key(), COVER_KEY);
        for flags in [on & !POWERED, on & !SELECTED, on & !VALID, 0] {
            art.flags = flags;
            assert_eq!(art.image_key(), LOGO_KEY);
        }
        // Power-on restores an unchanged cover without needing a new revision.
        art.flags = on;
        assert_eq!(art.image_key(), COVER_KEY);
        art.cover = false;
        assert_eq!(art.image_key(), LOGO_KEY);
    }
    fn word(at: usize, v: usize) {
        put(at, &(v as u64).to_le_bytes());
    }
    fn number(at: usize, v: u32) {
        put(at, &v.to_le_bytes());
    }
    fn rect(at: usize, x: f32, y: f32, w: f32, h: f32) {
        put(
            at + 0x118,
            &[w, h, x, y]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
        );
    }
    fn current(s: &Services) -> Selection {
        REGISTRY.with(|r| tile(s, r.borrow().as_ref().unwrap()).unwrap())
    }
    #[test]
    fn large_radio_registry_tracks_scrolling_and_refuses_ambiguous_or_recycled_tiles() {
        let _guard = TEST_LOCK.lock().unwrap();
        clear_memory();
        let s = registry_services();
        let context = 0x900000000;
        let mw = mount_wheel(&s, context, 23, 22, 22, None, false);
        assert_eq!(slots_for_rank(23, 22, 22), vec![3]);
        let slot = 3;
        assert_eq!(
            fields(&s, context, mw.slots, mw.count),
            Some([Some(1), Some(2), Some(3)])
        );
        assert_eq!(selected(&s, context), Some(true));
        let ancestors = [
            mw.images[slot],
            mw.contents[slot],
            mw.cells[slot],
            mw.list,
            mw.viewport,
            mw.root,
        ];
        REGISTRY.with(|r| {
            let r = r.borrow();
            let selection = tile(&s, r.as_ref().unwrap()).unwrap();
            assert_eq!(selection.count, 1);
            let t = selection.tiles[0];
            assert!((t.rect.x * 1280. - 604.).abs() < 0.01);
            assert!((t.rect.y * 720. - 24.).abs() < 0.01);
            assert!(t.visible);
            assert!(t.selected);
            for w in ancestors {
                put(w + 0x155, &[0]);
                let hidden = tile(&s, r.as_ref().unwrap()).unwrap();
                assert!(hidden.selected);
                assert!(!hidden.tiles[0].visible, "hidden ancestor {w:x}");
                put(w + 0x155, &[1]);
            }
            assert!(tile(&s, r.as_ref().unwrap()).unwrap().tiles[0].visible);
            word(mw.viewport + 0x70, context + 0x800000);
            assert!(!tile(&s, r.as_ref().unwrap()).unwrap().tiles[0].visible);
            word(mw.viewport + 0x70, mw.list);
            assert!(!tile(&s, r.as_ref().unwrap()).unwrap().tiles[0].visible);
            word(mw.viewport + 0x70, mw.root);
        });
        rect(mw.list, 1308., 64., 6184., 232.);
        assert_eq!(selected(&s, context), Some(false));
        word(mw.images[slot] + 0x178, 42);
        assert_eq!(selected(&s, context), None);
        word(mw.images[slot] + 0x178, 0);
        rect(mw.list, 1060., 64., 6184., 232.);
        let duplicate = context + 0x20000 + mw.spare * 0x400;
        put(duplicate, &[0; 0x220]);
        word(mw.slots + mw.spare * 8, duplicate);
        word(duplicate, s.host.base + IMAGE);
        number(duplicate + 0x80, SCREEN);
        number(duplicate + 0x130, mw.spare as u32);
        number(duplicate + 0x134, 0xfdfa48e7);
        word(duplicate + 0x70, mw.contents[slot]);
        REGISTRY.with(|r| *r.borrow_mut() = None);
        assert!(fields(&s, context, mw.slots, mw.count).is_some());
        assert_eq!(selected(&s, context), None);
        word(mw.slots + mw.spare * 8, 0);
        REGISTRY.with(|r| *r.borrow_mut() = None);
        assert!(fields(&s, context, mw.slots, mw.count).is_some());
        assert_eq!(selected(&s, context), Some(true));
        rect(mw.contents[0], 2060., 72., 216., 216.);
        assert_eq!(selected(&s, context), None);
        rect(mw.contents[0], 1316., 72., 216., 216.);
        assert_eq!(selected(&s, context), Some(true));
        word(mw.images[0] + 0x178, 123);
        assert_eq!(selected(&s, context), None);
        word(mw.images[0] + 0x178, 0x1000_0000 + 19);
        assert_eq!(selected(&s, context), Some(true));
        number(mw.list + 0x1c4, 24);
        assert_eq!(selected(&s, context), None);
        number(mw.list + 0x1c4, 25);
        let image_index = (mw.images[slot] - (context + 0x20000)) / 0x400;
        number(mw.images[slot] + 0x130, 77);
        assert_eq!(selected(&s, context), None);
        number(mw.images[slot] + 0x130, image_index as u32);
        assert_eq!(selected(&s, context), Some(true));
        let extra_text = context + 0x20000 + mw.spare * 0x400;
        put(extra_text, &[0; 0x220]);
        word(mw.slots + mw.spare * 8, extra_text);
        word(extra_text, s.host.base + TEXT);
        number(extra_text + 0x80, SCREEN);
        number(extra_text + 0x130, mw.spare as u32);
        number(extra_text + 0x134, NAMES[0]);
        REGISTRY.with(|r| *r.borrow_mut() = None);
        assert_eq!(fields(&s, context, mw.slots, mw.count), None);
    }
    #[test]
    fn two_order_registration_matches_ours_when_blank_cells_and_discovery_swap() {
        let _guard = TEST_LOCK.lock().unwrap();
        for (unlocked, ours, other, reverse) in [
            (24, 22, Some(23), false),
            (24, 22, Some(23), true),
            (24, 23, Some(22), false),
            (24, 23, Some(22), true),
        ] {
            let other = other.unwrap();
            for selected_rank in [ours, other] {
                clear_memory();
                let s = registry_services();
                let context = 0x900000000;
                let mw = mount_wheel(
                    &s,
                    context,
                    unlocked,
                    selected_rank,
                    ours,
                    Some(other),
                    reverse,
                );
                assert_eq!(
                    station_identity(&s).map(|i| (i.unlocked, i.rank, i.selected)),
                    Some((unlocked, ours, Some(selected_rank)))
                );
                assert!(fields(&s, context, mw.slots, mw.count).is_some());
                let our_slots = slots_for_rank(unlocked, selected_rank, ours);
                let other_slots = slots_for_rank(unlocked, selected_rank, other);
                assert!(!our_slots.is_empty() && !other_slots.is_empty());
                assert_eq!(
                    selected(&s, context),
                    Some(selected_rank == ours),
                    "order ours={ours} other={other} selected={selected_rank}"
                );
                for &slot in &other_slots {
                    put(mw.cells[slot] + 0x155, &[0]);
                }
                let selection = current(&s);
                assert_eq!(selection.selected, selected_rank == ours);
                assert!(selection.tiles[..selection.count].iter().all(|t| t.visible));
                for &slot in &our_slots {
                    put(mw.cells[slot] + 0x155, &[0]);
                }
                let selection = current(&s);
                assert!(selection.tiles[..selection.count].iter().all(|t| !t.visible));
                for &slot in &our_slots {
                    word(mw.images[slot] + 0x178, 42);
                }
                assert_eq!(selected(&s, context), None);
            }
        }
    }
    #[test]
    fn wrap_cells_and_unmatched_identity_fail_closed() {
        let _guard = TEST_LOCK.lock().unwrap();
        clear_memory();
        let s = registry_services();
        let context = 0x900000000;
        assert_eq!(slots_for_rank(23, 1, 22), vec![1, 24]);
        let mw = mount_wheel(&s, context, 23, 1, 22, None, true);
        assert!(fields(&s, context, mw.slots, mw.count).is_some());
        assert_eq!(selected(&s, context), Some(false));
        let mut selection = current(&s);
        assert_eq!(selection.count, 2);
        assert!(selection.tiles[..2].iter().all(|t| t.visible));
        put(mw.cells[1] + 0x155, &[0]);
        selection = current(&s);
        assert!(!selection.tiles[0].visible && selection.tiles[1].visible);
        put(mw.cells[1] + 0x155, &[1]);
        clear_memory();
        let s = registry_services();
        assert_eq!(slots_for_rank(23, 2, 22), vec![0, 23]);
        let mw = mount_wheel(&s, context, 23, 2, 22, None, false);
        assert!(fields(&s, context, mw.slots, mw.count).is_some());
        assert_eq!(current(&s).count, 2);
        number(mw.list + 0x1c4, 26);
        assert_eq!(selected(&s, context), None);
        number(mw.list + 0x1c4, 25);
        word(mw.images[0] + 0x178, 123);
        assert_eq!(selected(&s, context), None);
        word(mw.images[0] + 0x178, 0);
        let station = s.host.base + 0x40000 + 22 * 0x1000;
        let data = s.ptr(station + 0x360).unwrap();
        number(data + 8, 0x5555_6666);
        assert_eq!(station_identity(&s), None);
        assert_eq!(selected(&s, context), None);
        number(data + 8, crate::title::STATION_KEY);
        assert_eq!(selected(&s, context), Some(false));
        number(data + 12, 2000);
        assert_eq!(station_identity(&s), None);
        assert_eq!(selected(&s, context), None);
        number(data + 12, 23000);
        crate::title::set_current_station_index(crate::title::OFF_INDEX);
        assert_eq!(
            station_identity(&s).map(|i| i.selected),
            Some(None)
        );
        assert_eq!(selected(&s, context), None);
        crate::title::set_current_station_index(0);
        let mw0 = mount_wheel(&s, context, 23, 0, 22, None, false);
        assert!(fields(&s, context, mw0.slots, mw0.count).is_some());
        assert_eq!(slots_for_rank(23, 0, 22), vec![2]);
        assert_eq!(current(&s).count, 1);
        assert_eq!(selected(&s, context), Some(false));
    }
}
