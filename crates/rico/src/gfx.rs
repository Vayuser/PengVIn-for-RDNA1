//! Does not read compressed (`CFX`) movies, and does not interpret scripts, fonts, bitmaps or placement matrices.

use std::collections::HashMap;
use std::ops::Range;

const END: u16 = 0;
const SHOW_FRAME: u16 = 1;
const PLACE_OBJECT: u16 = 4;
const REMOVE_OBJECT: u16 = 5;
const DEFINE_BUTTON: u16 = 7;
const DEFINE_BUTTON_2: u16 = 34;
const PLACE_OBJECT_2: u16 = 26;
const REMOVE_OBJECT_2: u16 = 28;
const DEFINE_SHAPE_3: u16 = 32;
const DEFINE_SPRITE: u16 = 39;
const PLACE_OBJECT_3: u16 = 70;
const SYMBOL_CLASS: u16 = 76;
const EXPORT_ASSETS: u16 = 56;
const DO_ABC: u16 = 82;

const LONG_TAG: u16 = 0x3F;
const PLACE_MOVES: u8 = 1;
const PLACE_NAMES_CHARACTER: u8 = 2;
const PLACE_CLIPS: u8 = 0x40;
const MOVE_TO: u32 = 0b00001;
const FILL_STYLE_0: u32 = 0b00010;
pub const HEADER_BYTES: usize = 8;
const WIDEST_FIELD_BITS: u32 = 31;
const WIDEST_EDGE_BITS: u32 = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge<P = Point> {
    Line(P),
    Curve {
        control: P,
        to: P,
    },
}

impl<P: Copy> Edge<P> {
    pub fn points(self) -> [P; 2] {
        match self {
            Self::Line(to) => [to, to],
            Self::Curve { control, to } => [control, to],
        }
    }

    pub fn map<Q>(self, place: impl Fn(P) -> Q) -> Edge<Q> {
        match self {
            Self::Line(to) => Edge::Line(place(to)),
            Self::Curve { control, to } => Edge::Curve {
                control: place(control),
                to: place(to),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contour<P = Point> {
    pub start: P,
    pub edges: Vec<Edge<P>>,
}

impl<P: Copy> Contour<P> {
    pub fn points(&self) -> impl Iterator<Item = P> + '_ {
        std::iter::once(self.start).chain(self.edges.iter().flat_map(|edge| edge.points()))
    }

    pub fn map<Q>(&self, place: impl Fn(P) -> Q) -> Contour<Q> {
        Contour {
            start: place(self.start),
            edges: self.edges.iter().map(|edge| edge.map(&place)).collect(),
        }
    }

    fn closed(&self) -> bool
    where
        P: PartialEq,
    {
        self.edges
            .last()
            .is_some_and(|edge| edge.points()[1] == self.start)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapeBody {
    id: u16,
    bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Place(u16),
    Mask(u16),
    Replace(u16),
    Modify,
    Remove,
    Unread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Depth(pub u16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub frame: u16,
    pub depth: Depth,
    pub change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sprite {
    pub id: u16,
    pub placements: Vec<Placement>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Tag {
    code: u16,
    start: usize,
    body: Range<usize>,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

fn tags(bytes: &[u8], range: Range<usize>) -> Option<Vec<Tag>> {
    let mut found = Vec::new();
    let mut at = range.start;
    while at < range.end {
        let head = u16_at(bytes, at)?;
        let code = head >> 6;
        let (body, len) = match head & LONG_TAG {
            LONG_TAG => (
                at.checked_add(6)?,
                usize::try_from(u32_at(bytes, at.checked_add(2)?)?).ok()?,
            ),
            short => (at.checked_add(2)?, usize::from(short)),
        };
        let end = body.checked_add(len).filter(|&end| end <= range.end)?;
        found.push(Tag {
            code,
            start: at,
            body: body..end,
        });
        if code == END {
            break;
        }
        at = end;
    }
    Some(found)
}

fn placements(bytes: &[u8], tags: &[Tag]) -> Option<Vec<Placement>> {
    let mut found = Vec::new();
    let mut frame = 0u16;
    for tag in tags {
        let body = bytes.get(tag.body.clone())?;
        let (depth, change) = match tag.code {
            SHOW_FRAME => {
                frame = frame.saturating_add(1);
                continue;
            }
            PLACE_OBJECT => (u16_at(body, 2)?, Change::Place(u16_at(body, 0)?)),
            PLACE_OBJECT_2 => {
                let flags = *body.first()?;
                let moves = flags & PLACE_MOVES != 0;
                let change = match (moves, flags & PLACE_NAMES_CHARACTER != 0) {
                    (false, true) if flags & PLACE_CLIPS != 0 => Change::Mask(u16_at(body, 3)?),
                    (false, true) => Change::Place(u16_at(body, 3)?),
                    (true, true) => Change::Replace(u16_at(body, 3)?),
                    (_, false) => Change::Modify,
                };
                (u16_at(body, 1)?, change)
            }
            PLACE_OBJECT_3 => (u16_at(body, 2)?, Change::Unread),
            REMOVE_OBJECT => (u16_at(body, 2)?, Change::Remove),
            REMOVE_OBJECT_2 => (u16_at(body, 0)?, Change::Remove),
            _ => continue,
        };
        found.push(Placement {
            frame,
            depth: Depth(depth),
            change,
        });
    }
    Some(found)
}

#[must_use]
pub fn names_movie(header: &[u8; HEADER_BYTES], len: usize) -> bool {
    let [b'G', b'F', b'X', _, length @ ..] = *header else {
        return false;
    };
    usize::try_from(u32::from_le_bytes(length)).is_ok_and(|length| length == len)
}

pub struct Movie<'a> {
    bytes: &'a [u8],
    first: usize,
    tags: Vec<Tag>,
    shape_counts: HashMap<u16, usize>,
}

impl<'a> Movie<'a> {
    #[must_use]
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        if !names_movie(bytes.first_chunk()?, bytes.len()) {
            return None;
        }
        let field_bits = usize::from(bytes.get(8)? >> 3);
        let first = 8 + (5 + 4 * field_bits).div_ceil(8) + 4;
        let tags = tags(bytes, first..bytes.len())?;
        let mut shape_counts = HashMap::new();
        let shapes = tags.iter().filter(|tag| tag.code == DEFINE_SHAPE_3);
        for id in shapes.filter_map(|tag| u16_at(bytes.get(tag.body.clone())?, 0)) {
            *shape_counts.entry(id).or_insert(0) += 1;
        }
        Some(Self {
            bytes,
            first,
            tags,
            shape_counts,
        })
    }

    fn bodies(&self, code: u16) -> impl Iterator<Item = &'a [u8]> {
        let bytes = self.bytes;
        self.tags
            .iter()
            .filter(move |tag| tag.code == code)
            .filter_map(move |tag| bytes.get(tag.body.clone()))
    }

    #[must_use]
    pub fn shape_counts(&self) -> &HashMap<u16, usize> {
        &self.shape_counts
    }

    #[must_use]
    pub fn defines_buttons(&self) -> bool {
        self.tags
            .iter()
            .any(|tag| matches!(tag.code, DEFINE_BUTTON | DEFINE_BUTTON_2))
    }

    #[must_use]
    pub fn timeline(&self) -> Option<Vec<Placement>> {
        placements(self.bytes, &self.tags)
    }

    #[must_use]
    pub fn sprites(&self) -> Option<Vec<Sprite>> {
        self.bodies(DEFINE_SPRITE)
            .map(|body| {
                let own = tags(body, 4..body.len())?;
                Some(Sprite {
                    id: u16_at(body, 0)?,
                    placements: placements(body, &own)?,
                })
            })
            .collect()
    }

    #[must_use]
    pub fn classes(&self) -> Option<Vec<(u16, &'a [u8])>> {
        let mut found = Vec::new();
        for body in self.bodies(SYMBOL_CLASS) {
            let mut rest = body.get(2..)?;
            for _ in 0..u16_at(body, 0)? {
                let id = u16_at(rest, 0)?;
                let named = rest.get(2..)?;
                let end = named.iter().position(|&byte| byte == 0)?;
                found.push((id, named.get(..end)?));
                rest = named.get(end + 1..)?;
            }
        }
        Some(found)
    }

    #[must_use]
    pub fn replace_shapes(&self, bodies: &[ShapeBody]) -> Option<Vec<u8>> {
        let counts = &self.shape_counts;
        let mut by_id = HashMap::with_capacity(bodies.len());
        for body in bodies {
            if counts.get(&body.id) != Some(&1) || by_id.insert(body.id, body).is_some() {
                return None;
            }
        }
        let mut out = Vec::with_capacity(self.bytes.len());
        out.extend(self.bytes.get(..self.first)?);
        for tag in &self.tags {
            let id = (tag.code == DEFINE_SHAPE_3)
                .then(|| u16_at(self.bytes.get(tag.body.clone())?, 0))
                .flatten();
            match id.and_then(|id| by_id.get(&id)) {
                Some(body) => {
                    out.extend(((DEFINE_SHAPE_3 << 6) | LONG_TAG).to_le_bytes());
                    out.extend(u32::try_from(body.bytes.len()).ok()?.to_le_bytes());
                    out.extend(&body.bytes);
                }
                None => out.extend(self.bytes.get(tag.start..tag.body.end)?),
            }
        }
        let len = u32::try_from(out.len()).ok()?.to_le_bytes();
        out.get_mut(4..8)?.copy_from_slice(&len);
        Some(out)
    }
}

fn sprite_body(id: u16, frames: u16, shapes: &[u16]) -> Option<Vec<u8>> {
    let mut body = id.to_le_bytes().to_vec();
    body.extend(frames.to_le_bytes());
    for (depth, &shape) in shapes.iter().enumerate() {
        let depth = u16::try_from(depth + 1).ok()?;
        body.extend(((PLACE_OBJECT_2 << 6) | 6).to_le_bytes());
        body.push(PLACE_NAMES_CHARACTER | 0x04);
        body.extend(depth.to_le_bytes());
        body.extend(shape.to_le_bytes());
        body.push(0);
    }
    body.extend((SHOW_FRAME << 6).to_le_bytes());
    body.extend((END << 6).to_le_bytes());
    Some(body)
}

impl Movie<'_> {
    #[must_use]
    pub fn character_ids(&self) -> std::collections::HashSet<u16> {
        let mut ids: std::collections::HashSet<u16> = self.shape_counts.keys().copied().collect();
        for tag in &self.tags {
            if matches!(tag.code, DEFINE_SPRITE | DEFINE_BUTTON | DEFINE_BUTTON_2)
                && let Some(id) = self.bytes.get(tag.body.clone()).and_then(|b| u16_at(b, 0))
            {
                ids.insert(id);
            }
        }
        if let Some(classes) = self.classes() {
            ids.extend(classes.into_iter().map(|(id, _)| id));
        }
        ids
    }

    #[must_use]
    pub fn sprite_frames(&self, id: u16) -> Option<u16> {
        self.tags.iter().find_map(|tag| {
            let body = self.bytes.get(tag.body.clone())?;
            (tag.code == DEFINE_SPRITE && u16_at(body, 0) == Some(id))
                .then(|| u16_at(body, 2))
                .flatten()
        })
    }
}

pub struct NewIcon {
    pub class: String,
    pub sprite: u16,
    pub shapes: Vec<u16>,
    pub live: bool,
}

/// A class-table entry alone draws nothing (seen in the title), so each added icon gets an ActionScript class in its own script block.
#[must_use]
pub fn with_icons(
    bytes: &[u8],
    shapes: &[ShapeBody],
    replace: &HashMap<u16, Vec<u16>>,
    add: &[NewIcon],
    frames: u16,
) -> Option<Vec<u8>> {
    let movie = Movie::parse(bytes)?;
    let taken = movie.character_ids();
    if shapes
        .iter()
        .map(|s| s.id)
        .chain(add.iter().map(|a| a.sprite))
        .any(|id| taken.contains(&id))
    {
        return None;
    }
    let long_tag = |code: u16, body: &[u8], out: &mut Vec<u8>| -> Option<()> {
        out.extend(((code << 6) | LONG_TAG).to_le_bytes());
        out.extend(u32::try_from(body.len()).ok()?.to_le_bytes());
        out.extend(body);
        Some(())
    };
    let grown = |body: &[u8]| -> Option<Vec<u8>> {
        let count = u16_at(body, 0)?.checked_add(u16::try_from(add.len()).ok()?)?;
        let mut out = count.to_le_bytes().to_vec();
        out.extend(body.get(2..)?);
        for icon in add {
            out.extend(icon.sprite.to_le_bytes());
            out.extend(icon.class.as_bytes());
            out.push(0);
        }
        Some(out)
    };
    let mut out =
        Vec::with_capacity(bytes.len() + shapes.iter().map(|s| s.bytes.len() + 6).sum::<usize>());
    out.extend(bytes.get(..movie.first)?);
    let (mut shapes_written, mut added_written, mut tables) = (false, false, 0);
    for tag in &movie.tags {
        let body = bytes.get(tag.body.clone())?;
        if !shapes_written && matches!(tag.code, DEFINE_SHAPE_3 | DEFINE_SPRITE) {
            for shape in shapes {
                long_tag(DEFINE_SHAPE_3, &shape.bytes, &mut out)?;
            }
            for icon in add.iter().filter(|icon| icon.live) {
                long_tag(
                    DEFINE_SPRITE,
                    &sprite_body(icon.sprite, frames, &icon.shapes)?,
                    &mut out,
                )?;
            }
            shapes_written = true;
        }
        match tag.code {
            DEFINE_SPRITE if replace.contains_key(&u16_at(body, 0)?) => {
                let id = u16_at(body, 0)?;
                long_tag(
                    DEFINE_SPRITE,
                    &sprite_body(id, u16_at(body, 2)?, replace.get(&id)?)?,
                    &mut out,
                )?;
            }
            DO_ABC if !add.is_empty() => {
                out.extend(bytes.get(tag.start..tag.body.end)?);
                let names: Vec<(&str, bool)> =
                    add.iter().map(|a| (a.class.as_str(), a.live)).collect();
                let mut block = 1u32.to_le_bytes().to_vec();
                block.extend(b"rico_icons\0");
                block.extend(icon_classes_abc(&names)?);
                long_tag(DO_ABC, &block, &mut out)?;
            }
            EXPORT_ASSETS | SYMBOL_CLASS if !add.is_empty() => {
                if !added_written {
                    for icon in add.iter().filter(|icon| !icon.live) {
                        long_tag(
                            DEFINE_SPRITE,
                            &sprite_body(icon.sprite, frames, &icon.shapes)?,
                            &mut out,
                        )?;
                    }
                    added_written = true;
                }
                long_tag(tag.code, &grown(body)?, &mut out)?;
                tables += 1;
            }
            _ => out.extend(bytes.get(tag.start..tag.body.end)?),
        }
    }
    if !shapes_written || (!add.is_empty() && tables < 2) {
        return None;
    }
    let len = u32::try_from(out.len()).ok()?.to_le_bytes();
    out.get_mut(4..8)?.copy_from_slice(&len);
    Some(out)
}

/// An ABC 46.16 block defining `classes` as the title's icon movie defines its `Main_Button_N` ones (Series 1.0.2.1); a live class wraps `RicoLive.tick`.
#[must_use]
pub fn icon_classes_abc(classes: &[(&str, bool)]) -> Option<Vec<u8>> {
    fn u30(out: &mut Vec<u8>, mut v: u32) {
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }
    let n = u32::try_from(classes.len()).ok()?;
    let any_live = classes.iter().any(|&(_, live)| live);
    let split: Vec<(&str, &str)> = classes
        .iter()
        .map(|(c, _)| c.rsplit_once('.'))
        .collect::<Option<_>>()?;
    let mut strings: Vec<String> = [
        "",
        "flash.events",
        "EventDispatcher",
        "flash.display",
        "DisplayObject",
        "InteractiveObject",
        "DisplayObjectContainer",
        "Sprite",
        "mx.core",
        "SpriteAsset",
        "Object",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let string = |s: &str, strings: &mut Vec<String>| -> u32 {
        if let Some(i) = strings.iter().position(|t| t == s) {
            return i as u32 + 1;
        }
        strings.push(s.to_owned());
        strings.len() as u32
    };
    let mut namespaces: Vec<(u8, u32)> = vec![(0x16, 1), (0x16, 2), (0x16, 4), (0x16, 9)];
    let mut multinames: Vec<(u32, u32)> =
        vec![(1, 11), (2, 3), (3, 5), (3, 6), (3, 7), (3, 8), (4, 10)];
    let mut class_mn = Vec::new();
    let mut prot_ns = Vec::new();
    for (package, name) in &split {
        let pkg = string(package, &mut strings);
        namespaces.push((0x16, pkg));
        let pkg_ns = namespaces.len() as u32;
        let nm = string(name, &mut strings);
        multinames.push((pkg_ns, nm));
        class_mn.push(multinames.len() as u32);
        let full = string(&format!("{package}:{name}"), &mut strings);
        namespaces.push((0x18, full));
        prot_ns.push(namespaces.len() as u32);
    }
    let pool = (strings.len(), namespaces.len(), multinames.len());
    let mut package_ns = |package: &str, strings: &mut Vec<String>| -> u32 {
        let s = string(package, strings);
        namespaces.push((0x16, s));
        namespaces.len() as u32
    };
    let utils_ns = package_ns("flash.utils", &mut strings);
    let system_ns = package_ns("flash.system", &mut strings);
    let live_pkg_ns = package_ns("rico_live", &mut strings);
    let live_prot = {
        let s = string("rico_live:RicoLive", &mut strings);
        namespaces.push((0x18, s));
        namespaces.len() as u32
    };
    let mut qname = |ns: u32, name: &str, strings: &mut Vec<String>| -> u32 {
        let s = string(name, strings);
        multinames.push((ns, s));
        multinames.len() as u32
    };
    let public = 1;
    let mn_live = qname(live_pkg_ns, "RicoLive", &mut strings);
    let mn_tick = qname(public, "tick", &mut strings);
    let mn_target = qname(public, "currentTarget", &mut strings);
    let mn_listen = qname(public, "addEventListener", &mut strings);
    let mn_class_name = qname(utils_ns, "getQualifiedClassName", &mut strings);
    let mn_domains = qname(system_ns, "ApplicationDomain", &mut strings);
    let mn_current = qname(public, "currentDomain", &mut strings);
    let mn_definition = qname(public, "getDefinition", &mut strings);
    let mn_children = qname(public, "numChildren", &mut strings);
    let mn_child_at = qname(public, "getChildAt", &mut strings);
    let mn_constructor = qname(public, "constructor", &mut strings);
    let mn_remove_at = qname(public, "removeChildAt", &mut strings);
    let mn_add = qname(public, "addChild", &mut strings);
    let s_target = string("currentTarget", &mut strings);
    let s_enter_frame = string("enterFrame", &mut strings);
    let s_query = string("rico:", &mut strings);
    if !any_live {
        strings.truncate(pool.0);
        namespaces.truncate(pool.1);
        multinames.truncate(pool.2);
    }

    let mut out = Vec::new();
    out.extend(16u16.to_le_bytes());
    out.extend(46u16.to_le_bytes());
    u30(&mut out, 0);
    u30(&mut out, 0);
    u30(&mut out, 0);
    u30(&mut out, strings.len() as u32 + 1);
    for s in &strings {
        u30(&mut out, s.len() as u32);
        out.extend(s.as_bytes());
    }
    u30(&mut out, namespaces.len() as u32 + 1);
    for &(kind, name) in &namespaces {
        out.push(kind);
        u30(&mut out, name);
    }
    u30(&mut out, 0);
    u30(&mut out, multinames.len() as u32 + 1);
    for &(ns, name) in &multinames {
        out.push(0x07);
        u30(&mut out, ns);
        u30(&mut out, name);
    }
    let helper = 3 * n;
    let methods = 3 * n + if any_live { 4 } else { 0 };
    u30(&mut out, methods);
    for _ in 0..3 * n {
        out.extend([0, 0, 0, 0]);
    }
    if any_live {
        for _ in 0..3 {
            out.extend([0, 0, 0, 0]);
        }
        out.extend([1, 0, 0, 0, 0]);
    }
    u30(&mut out, 0);
    let instances = n + u32::from(any_live);
    u30(&mut out, instances);
    for i in 0..n as usize {
        u30(&mut out, class_mn[i]);
        u30(&mut out, 7);
        out.push(0x09);
        u30(&mut out, prot_ns[i]);
        u30(&mut out, 0);
        u30(&mut out, 3 * i as u32);
        u30(&mut out, 0);
    }
    if any_live {
        u30(&mut out, mn_live);
        u30(&mut out, 1);
        out.push(0x09);
        u30(&mut out, live_prot);
        u30(&mut out, 0);
        u30(&mut out, helper);
        u30(&mut out, 0);
    }
    for i in 0..n {
        u30(&mut out, 3 * i + 1);
        u30(&mut out, 0);
    }
    if any_live {
        u30(&mut out, helper + 1);
        u30(&mut out, 1);
        u30(&mut out, mn_tick);
        out.push(0x01);
        u30(&mut out, 0);
        u30(&mut out, helper + 3);
    }
    u30(&mut out, instances);
    for i in 0..n {
        u30(&mut out, 3 * i + 2);
        u30(&mut out, 1);
        u30(&mut out, class_mn[i as usize]);
        out.push(0x04);
        u30(&mut out, 1);
        u30(&mut out, i);
    }
    if any_live {
        u30(&mut out, helper + 2);
        u30(&mut out, 1);
        u30(&mut out, mn_live);
        out.push(0x04);
        u30(&mut out, 1);
        u30(&mut out, n);
    }
    let body = |out: &mut Vec<u8>,
                method: u32,
                stack: u32,
                locals: u32,
                init: u32,
                max: u32,
                code: &[u8]| {
        u30(out, method);
        u30(out, stack);
        u30(out, locals);
        u30(out, init);
        u30(out, max);
        u30(out, code.len() as u32);
        out.extend(code);
        u30(out, 0);
        u30(out, 0);
    };
    u30(&mut out, methods);
    for i in 0..n {
        if classes[i as usize].1 {
            let mut code = vec![0xd0, 0x30, 0xd0, 0x49, 0x00];
            code.push(0x60);
            u30(&mut code, mn_live);
            code.push(0x2c);
            u30(&mut code, s_target);
            code.extend([0xd0, 0x55, 0x01]);
            code.push(0x4f);
            u30(&mut code, mn_tick);
            code.push(0x01);
            code.push(0xd0);
            code.push(0x2c);
            u30(&mut code, s_enter_frame);
            code.push(0x60);
            u30(&mut code, mn_live);
            code.push(0x66);
            u30(&mut code, mn_tick);
            code.extend([0x27, 0x24, 0x00, 0x27]);
            code.push(0x4f);
            u30(&mut code, mn_listen);
            code.push(0x05);
            code.push(0x47);
            body(&mut out, 3 * i, 6, 1, 10, 11, &code);
        } else {
            body(
                &mut out,
                3 * i,
                1,
                1,
                10,
                11,
                &[0xd0, 0x30, 0xd0, 0x49, 0x00, 0x47],
            );
        }
        body(&mut out, 3 * i + 1, 1, 1, 9, 10, &[0xd0, 0x30, 0x47]);
        let mut code = vec![0xd0, 0x30, 0x5d];
        u30(&mut code, class_mn[i as usize]);
        for mn in 1..=7u32 {
            code.push(0x60);
            u30(&mut code, mn);
            code.push(0x30);
        }
        code.push(0x60);
        u30(&mut code, 7);
        code.push(0x58);
        u30(&mut code, i);
        code.extend([0x1d; 7]);
        code.push(0x68);
        u30(&mut code, class_mn[i as usize]);
        code.push(0x47);
        body(&mut out, 3 * i + 2, 2, 1, 1, 9, &code);
    }
    if any_live {
        body(
            &mut out,
            helper,
            1,
            1,
            4,
            5,
            &[0xd0, 0x30, 0xd0, 0x49, 0x00, 0x47],
        );
        body(&mut out, helper + 1, 1, 1, 3, 4, &[0xd0, 0x30, 0x47]);
        let mut code = vec![0xd0, 0x30, 0x5d];
        u30(&mut code, mn_live);
        code.extend([0x60, 0x01, 0x30, 0x60, 0x01, 0x58]);
        u30(&mut code, n);
        code.push(0x1d);
        code.push(0x68);
        u30(&mut code, mn_live);
        code.push(0x47);
        body(&mut out, helper + 2, 2, 1, 1, 3, &code);
        body(
            &mut out,
            helper + 3,
            4,
            6,
            3,
            4,
            &tick_code(
                &|code: &mut Vec<u8>, v: u32| u30(code, v),
                TickNames {
                    target: mn_target,
                    class_name: mn_class_name,
                    domains: mn_domains,
                    current: mn_current,
                    definition: mn_definition,
                    children: mn_children,
                    child_at: mn_child_at,
                    constructor: mn_constructor,
                    remove_at: mn_remove_at,
                    add: mn_add,
                    query: s_query,
                },
            ),
        );
    }
    Some(out)
}

struct TickNames {
    target: u32,
    class_name: u32,
    domains: u32,
    current: u32,
    definition: u32,
    children: u32,
    child_at: u32,
    constructor: u32,
    remove_at: u32,
    add: u32,
    query: u32,
}

/// `RicoLive.tick`'s locals: 1 the event, 2 the icon, 3 the class for now, 4 its new picture, 5 the query's name.
fn tick_code(u30: &dyn Fn(&mut Vec<u8>, u32), names: TickNames) -> Vec<u8> {
    // A branch's offset counts from the end of its three bytes.
    fn patch(code: &mut [u8], at: usize, target: usize) {
        let offset = target as i64 - (at as i64 + 3);
        let bytes = (offset as i32).to_le_bytes();
        code[at..at + 3].copy_from_slice(&bytes[..3]);
    }
    let op = |code: &mut Vec<u8>, opcode: u8, operand: u32| {
        code.push(opcode);
        u30(code, operand);
    };
    let mut c = Vec::new();
    c.push(0xd1);
    op(&mut c, 0x66, names.target);
    c.push(0xd6);
    op(&mut c, 0x2c, names.query);
    op(&mut c, 0x5d, names.class_name);
    c.push(0xd2);
    op(&mut c, 0x46, names.class_name);
    c.push(0x01);
    c.push(0xa0);
    c.extend([0x63, 0x05]);
    op(&mut c, 0x60, names.domains);
    op(&mut c, 0x66, names.current);
    c.extend([0x62, 0x05]);
    op(&mut c, 0x46, names.definition);
    c.push(0x01);
    c.push(0xd7);
    c.push(0xd2);
    op(&mut c, 0x66, names.children);
    c.extend([0x24, 0x01, 0x14]);
    let to_replace_1 = c.len();
    c.extend([0, 0, 0]);
    c.extend([0xd2, 0x24, 0x00]);
    op(&mut c, 0x46, names.child_at);
    c.push(0x01);
    op(&mut c, 0x66, names.constructor);
    c.extend([0xd3, 0x14]);
    let to_replace_2 = c.len();
    c.extend([0, 0, 0]);
    c.push(0x47);
    let replace = c.len();
    c.extend([0xd3, 0x42, 0x00, 0x63, 0x04]);
    let top = c.len();
    c.push(0x09);
    c.push(0xd2);
    op(&mut c, 0x66, names.children);
    c.extend([0x24, 0x00, 0x16]);
    let to_done = c.len();
    c.extend([0, 0, 0]);
    c.extend([0xd2, 0x24, 0x00]);
    op(&mut c, 0x4f, names.remove_at);
    c.push(0x01);
    c.push(0x10);
    let to_top = c.len();
    c.extend([0, 0, 0]);
    let done = c.len();
    c.extend([0xd2, 0x62, 0x04]);
    op(&mut c, 0x4f, names.add);
    c.push(0x01);
    c.push(0x47);
    patch(&mut c, to_replace_1, replace);
    patch(&mut c, to_replace_2, replace);
    patch(&mut c, to_done, done);
    patch(&mut c, to_top, top);
    c
}

struct Bits {
    bytes: Vec<u8>,
    free: u32,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for bit in (0..count).rev() {
            if self.free == 0 {
                self.bytes.push(0);
                self.free = 8;
            }
            self.free -= 1;
            if let Some(last) = self.bytes.last_mut() {
                *last |= u8::from((value >> bit) & 1 == 1) << self.free;
            }
        }
    }

    fn signed(&mut self, value: i32, count: u32) {
        self.put(value.cast_unsigned(), count);
    }
}

fn field_bits(values: &[i32]) -> u32 {
    values
        .iter()
        .map(|&value| 33 - (value ^ (value >> 31)).leading_zeros())
        .max()
        .unwrap_or(1)
}

fn delta(from: Point, to: Point) -> Option<[i32; 2]> {
    Some([to.x.checked_sub(from.x)?, to.y.checked_sub(from.y)?])
}

#[must_use]
pub fn shape(id: u16, rgba: [u8; 4], contours: &[Contour]) -> Option<ShapeBody> {
    if !contours.iter().all(Contour::closed) {
        return None;
    }
    let points = || contours.iter().flat_map(Contour::points);
    let bounds = [
        points().map(|p| p.x).min().unwrap_or(0),
        points().map(|p| p.x).max().unwrap_or(0),
        points().map(|p| p.y).min().unwrap_or(0),
        points().map(|p| p.y).max().unwrap_or(0),
    ];
    let mut bits = Bits {
        bytes: id.to_le_bytes().to_vec(),
        free: 0,
    };
    let count = field_bits(&bounds);
    if count > WIDEST_FIELD_BITS {
        return None;
    }
    bits.put(count, 5);
    for value in bounds {
        bits.signed(value, count);
    }
    bits.free = 0;
    bits.bytes.extend([1, 0]);
    bits.bytes.extend(rgba);
    bits.bytes.extend([0, 0x10]);
    for (index, contour) in contours.iter().enumerate() {
        let first = index == 0;
        bits.put(0, 1);
        bits.put(
            if first {
                FILL_STYLE_0 | MOVE_TO
            } else {
                MOVE_TO
            },
            5,
        );
        let count = field_bits(&[contour.start.x, contour.start.y]);
        bits.put(count, 5);
        bits.signed(contour.start.x, count);
        bits.signed(contour.start.y, count);
        if first {
            bits.put(1, 1);
        }
        let mut at = contour.start;
        for edge in &contour.edges {
            let (line, curve);
            let (straight, deltas, to): (bool, &[i32], Point) = match *edge {
                Edge::Line(to) => {
                    line = delta(at, to)?;
                    if line == [0, 0] {
                        continue;
                    }
                    (true, &line, to)
                }
                Edge::Curve { control, to } => {
                    let ([cx, cy], [x, y]) = (delta(at, control)?, delta(control, to)?);
                    curve = [cx, cy, x, y];
                    (false, &curve, to)
                }
            };
            let count = field_bits(deltas).max(2);
            if count > WIDEST_EDGE_BITS {
                return None;
            }
            bits.put(if straight { 0b11 } else { 0b10 }, 2);
            bits.put(count - 2, 4);
            if straight {
                bits.put(1, 1);
            }
            for &value in deltas {
                bits.signed(value, count);
            }
            at = to;
        }
    }
    bits.put(0, 6);
    Some(ShapeBody {
        id,
        bytes: bits.bytes,
    })
}
