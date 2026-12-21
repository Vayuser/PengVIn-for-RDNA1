// SPDX-License-Identifier: GPL-3.0-or-later
// The title owns layout and text. The host paints artwork into the empty radio
// sprite's measured rectangle, clipped to the title's scrolling viewport.
use crate::{
    LIFETIME, Services,
    backend::{Info, PAUSED, WHEEL, now, radio_on, spotify_radio_artwork},
    title::HOOK_GATE,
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
fn tile(s: &Services, r: &Registry) -> Option<Tile> {
    let list = widget(s, r, r.list, LIST, 0x01d5b133)?;
    // 23 broadcast stations plus the two wraparound cells. A different list is
    // not the new station's carousel and must not be painted or rebound.
    if s.u32(list + 0x1c4)? < 25 {
        return None;
    }
    let viewport = s.ptr(list + 0x70)?;
    if s.ptr(viewport)? != s.host.base + 0x6311690 {
        return None;
    }
    let clip = Rect::read(s, viewport)?;
    let scroll = Rect::read(s, list)?;
    let root = Rect::read(s, r.context + 0x18)?;
    let mut empty = None;
    for index in &r.images {
        let w = widget(s, r, *index, IMAGE, 0xfdfa48e7)?;
        // This private station is the only broadcast icon with no texture
        // binding. An absent/ambiguous binding fails closed.
        if s.u64(w + 0x178)? != 0 {
            continue;
        }
        let content = s.ptr(w + 0x70)?;
        let cell = s.ptr(content + 0x70)?;
        if s.ptr(cell + 0x70) != Some(list) {
            continue;
        }
        // Pick the first unbound broadcast icon cell (Spotify Radio is added
        // at the first custom slot before any later custom station).
        if empty.is_none() {
            empty = Some((w, content));
        }
    }
    let (image, content) = empty?;
    let mut rect = Rect::read(s, content)?;
    // Children retain their layout origin while the carousel scrolls its list.
    rect.x += scroll.x - clip.x;
    rect.y += scroll.y - clip.y;
    let selected = (rect.x + rect.w * 0.5 - (clip.x + clip.w * 0.5)).abs() < 2.;
    Some(Tile {
        rect: rect.normalized(root)?,
        clip: clip.normalized(root)?,
        selected,
        visible: visible(s, image, r.context + 0x18),
        at: now(),
    })
}
pub fn selected(s: &Services, context: usize) -> Option<bool> {
    REGISTRY.with(|r| {
        let r = r.borrow();
        let r = r.as_ref()?;
        (r.context == context).then_some(())?;
        Some(tile(s, r)?.selected)
    })
}
pub fn update(s: &Services, context: usize) -> Option<bool> {
    let tile = REGISTRY.with(|r| {
        let r = r.borrow();
        let r = r.as_ref()?;
        (r.context == context).then_some(())?;
        tile(s, r)
    });
    if let Ok(mut art) = ART.try_lock() {
        art.tile = tile.unwrap_or_default();
    }
    tile.map(|t| t.selected)
}
struct Art {
    revision: u64,
    bytes: Vec<u8>,
    uploaded: Option<u64>,
    cover: bool,
    logo: bool,
    flags: u32,
    tile: Tile,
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
    tile: Tile {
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
    },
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
        if art.flags & (WHEEL | PAUSED) != WHEEL
            || !art.tile.visible
            || art.tile.at == 0
            || now().saturating_sub(art.tile.at) > 200_000_000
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
            let r = art.tile.rect;
            let c = art.tile.clip;
            (o.push_clip)(
                o.ctx,
                c.x * o.width,
                c.y * o.height,
                c.w * o.width,
                c.h * o.height,
            );
            (o.image_draw_memory)(
                o.ctx,
                art.image_key(),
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
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{put, registry_services};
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
            tile: Tile::default(),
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
    #[test]
    fn large_radio_registry_tracks_scrolling_and_refuses_ambiguous_or_recycled_tiles() {
        let s = registry_services();
        let context = 0x900000000;
        let slots = context + 0x10000;
        let count = 2223;
        put(slots, &vec![0; count * 8]);
        let make = |index: usize, class: usize, name: u32| {
            let w = context + 0x20000 + index * 0x400;
            put(w, &[0; 0x220]);
            word(slots + index * 8, w);
            word(w, s.host.base + class);
            number(w + 0x80, SCREEN);
            number(w + 0x130, index as u32);
            number(w + 0x134, name);
            w
        };
        make(0, 0x619f590, 0xd07eca29);
        for (i, n) in NAMES.iter().enumerate() {
            make(2100 + i, TEXT, *n);
        }
        let list = make(2200, LIST, 0x01d5b133);
        let viewport = make(2201, 0x6311690, 0x36f95c45);
        let cell = make(2202, 0x6310470, 1);
        let content = make(2203, 0x6310470, 0x9b7884f6);
        let image = make(2204, IMAGE, 0xfdfa48e7);
        word(image + 0x70, content);
        word(content + 0x70, cell);
        word(cell + 0x70, list);
        word(list + 0x70, viewport);
        word(viewport + 0x70, context + 0x18);
        let ancestors = [image, content, cell, list, viewport, context + 0x18];
        for w in ancestors {
            put(w + 0x155, &[1]);
        }
        number(list + 0x1c4, 25);
        rect(context + 0x18, 0., 0., 3840., 2160.);
        rect(viewport, 1308., 64., 1224., 232.);
        rect(list, 1060., 64., 6184., 232.);
        rect(content, 2060., 72., 216., 216.);
        assert_eq!(
            fields(&s, context, slots, count),
            Some([Some(2100), Some(2101), Some(2102)])
        );
        assert_eq!(selected(&s, context), Some(true));
        REGISTRY.with(|r| {
            let r = r.borrow();
            let t = tile(&s, r.as_ref().unwrap()).unwrap();
            assert!((t.rect.x * 1280. - 604.).abs() < 0.01);
            assert!((t.rect.y * 720. - 24.).abs() < 0.01);
            assert!(t.visible);
            // Tab can hide a carousel ancestor while retaining its geometry,
            // station selection and active radio app. Never paint through it.
            for w in ancestors {
                put(w + 0x155, &[0]);
                let hidden = tile(&s, r.as_ref().unwrap()).unwrap();
                assert!(hidden.selected);
                assert!(!hidden.visible, "hidden ancestor {w:x}");
                put(w + 0x155, &[1]);
            }
            assert!(tile(&s, r.as_ref().unwrap()).unwrap().visible);
            // Unreadable parents and malformed cycles fail closed.
            word(viewport + 0x70, context + 0x800000);
            assert!(!tile(&s, r.as_ref().unwrap()).unwrap().visible);
            word(viewport + 0x70, list);
            assert!(!tile(&s, r.as_ref().unwrap()).unwrap().visible);
            word(viewport + 0x70, context + 0x18);
        });
        rect(list, 812., 64., 6184., 232.);
        assert_eq!(selected(&s, context), Some(false));
        word(image + 0x178, 42);
        assert_eq!(selected(&s, context), None); // stock artwork
        word(image + 0x178, 0);
        let duplicate = make(2205, IMAGE, 0xfdfa48e7);
        word(duplicate + 0x70, content);
        REGISTRY.with(|r| *r.borrow_mut() = None);
        assert!(fields(&s, context, slots, count).is_some());
        assert_eq!(selected(&s, context), Some(false));
        word(duplicate + 0x178, 42);
        number(image + 0x130, 77);
        assert_eq!(selected(&s, context), None);
        number(image + 0x130, 2204);
        make(2206, TEXT, NAMES[0]);
        REGISTRY.with(|r| *r.borrow_mut() = None);
        assert_eq!(fields(&s, context, slots, count), None);
    }
}
