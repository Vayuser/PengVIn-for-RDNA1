//! Not seen, so a frame's lines are a lower bound: heap-indexed slots, spill-table tables, tables of vertex, geometry and amplification programs, indirect argument buffers, and pipelines not parsed yet (`tables_cold`).
//! Recording threads only gather addresses and never parse a pipeline's programs; sizes and placement are looked up on a thread of this module's, in pieces so unified memory's lock is never held long.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

use pengvin_probe::facts::{Binding, Place};

use crate::d3d12x::crumbs;
use crate::d3d12x::descriptors::{Held, held};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stage {
    Mesh,
    Vertex,
    Compute,
}

const STAGES: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Buffer,
    Slots,
    Root,
    Index,
    VertexBuffer,
    Unsized,
}

const KINDS: usize = 6;

const fn binding(kind: usize) -> Binding {
    match kind {
        0 => Binding::Buffer,
        1 => Binding::Descriptors,
        2 => Binding::Root,
        3 => Binding::Index,
        4 => Binding::Vertex,
        _ => Binding::Unsized,
    }
}

const EVERY: Duration = Duration::from_secs(1);
const CAP: u64 = 256 << 20;
const ROOT: u64 = 4 << 10;
const SLOT: u64 = 32;
const BACK: usize = 64;

static SAMPLING: AtomicBool = AtomicBool::new(false);
static DEEP_ON: AtomicBool = AtomicBool::new(false);

pub(crate) fn sampling() -> bool {
    SAMPLING.load(Ordering::Acquire) || DEEP_ON.load(Ordering::Acquire)
}

#[derive(Default)]
pub(crate) struct Given {
    tables: Vec<(u64, Arc<Vec<u32>>)>,
    roots: Vec<u64>,
    index: Option<(u64, u64)>,
    vertex: Vec<(u64, u64)>,
    targets: Vec<(u64, u64)>,
    cold: u64,
}

impl Given {
    pub(crate) fn table(&mut self, table: u64, offsets: Arc<Vec<u32>>) {
        if table != 0 && !offsets.is_empty() {
            self.tables.push((table, offsets));
        }
    }

    pub(crate) fn cold(&mut self) {
        self.cold += 1;
    }

    pub(crate) fn root(&mut self, va: u64) {
        if va != 0 {
            self.roots.push(va);
        }
    }

    pub(crate) fn index(&mut self, va: u64, bytes: u64) {
        if va != 0 {
            self.index = Some((va, bytes));
        }
    }

    pub(crate) fn target(&mut self, va: u64, image: u64) {
        if image != 0 {
            self.targets.push((va, image));
        }
    }

    pub(crate) fn vertex(&mut self, words: [u32; 4], bytes: u32) {
        let base = u64::from(words[0]) | u64::from(words[1] & 0xffff) << 32;
        if base != 0 && bytes != 0 {
            self.vertex.push((base, u64::from(bytes)));
        }
    }
}

#[derive(Default)]
struct Window {
    calls: [u64; 3],
    seen: HashSet<(usize, u64, usize)>,
    ranges: [[Vec<(u64, u64)>; KINDS]; STAGES],
    images: [Vec<u64>; 3],
    targets: [HashSet<(u64, u64)>; 3],
    unread: u64,
    cold: u64,
    gathered_ns: u64,
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);
static DEEP: Mutex<Option<(u64, Window)>> = Mutex::new(None);

enum Closed {
    Used(Window),
    Deep(u64, Window),
}

fn named(words: &[u32; 8]) -> Option<Named> {
    if words[..4].iter().all(|&w| w == 0) {
        return None;
    }
    match held(words) {
        Held::Tsharp => {
            let base = u64::from(words[0]) << 8 | u64::from(words[1] & 0xff) << 40;
            return (base != 0).then_some(Named::Image(base));
        }
        Held::ImageHandle => return None,
        Held::Buffer => {}
    }
    let base = u64::from(words[0]) | u64::from(words[1] & 0xffff) << 32;
    let stride = u64::from(words[1] >> 16 & 0x3fff);
    let records = u64::from(words[2]);
    let bytes = match words[3] >> 28 & 3 {
        3 => records,
        2 if records != 0 => u64::MAX,
        _ => records * stride.max(1),
    };
    (base != 0 && bytes != 0).then_some(Named::Buffer(base, bytes.min(CAP)))
}

#[derive(Debug, PartialEq, Eq)]
enum Named {
    Buffer(u64, u64),
    Image(u64),
}

pub(crate) fn call(stage: Stage, given: Given, started: Instant) {
    let s = stage as usize;
    let Given { tables, roots, index, vertex, targets, cold } = given;
    let fresh: Vec<(u64, Arc<Vec<u32>>)> = {
        let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let mut deep = DEEP.lock().unwrap_or_else(|e| e.into_inner());
        if window.is_none() && deep.is_none() {
            return;
        }
        tables
            .into_iter()
            .filter(|(table, offsets)| {
                let key = (s, *table, Arc::as_ptr(offsets) as usize);
                let used = window.as_mut().is_some_and(|w| w.seen.insert(key));
                let deep = deep.as_mut().is_some_and(|(_, w)| w.seen.insert(key));
                used || deep
            })
            .collect()
    };
    let mut rows = Vec::new();
    let mut unread = 0;
    for (table, offsets) in &fresh {
        let (Some(&first), Some(&last)) = (offsets.first(), offsets.last()) else {
            continue;
        };
        let mut raw = vec![0u8; (last - first + 32) as usize];
        if !crumbs::peek(table + u64::from(first), &mut raw) {
            unread += 1;
            continue;
        }
        for &offset in offsets.iter() {
            let row = &raw[(offset - first) as usize..][..32];
            let words = std::array::from_fn::<u32, 8, _>(|k| {
                u32::from_le_bytes(row[4 * k..4 * k + 4].try_into().unwrap())
            });
            rows.push((table + u64::from(offset), words));
        }
    }
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let mut deep = DEEP.lock().unwrap_or_else(|e| e.into_inner());
    for w in window.iter_mut().chain(deep.iter_mut().map(|(_, w)| w)) {
        w.calls[s] += 1;
        w.unread += unread;
        w.cold += cold;
        for &(at, words) in &rows {
            w.ranges[s][Kind::Slots as usize].push((at, SLOT));
            match named(&words) {
                Some(Named::Buffer(base, CAP)) => w.ranges[s][Kind::Unsized as usize].push((base, CAP)),
                Some(Named::Buffer(base, bytes)) => w.ranges[s][Kind::Buffer as usize].push((base, bytes)),
                Some(Named::Image(base)) => w.images[s].push(base),
                None => {}
            }
        }
        for &va in &roots {
            w.ranges[s][Kind::Root as usize].push((va, ROOT));
        }
        if let Some(index) = index {
            w.ranges[s][Kind::Index as usize].push(index);
        }
        for &(base, bytes) in &vertex {
            w.ranges[s][Kind::VertexBuffer as usize].push((base, bytes.min(CAP)));
        }
        w.targets[s].extend(targets.iter().copied());
        w.gathered_ns += started.elapsed().as_nanos() as u64;
    }
}

pub(crate) fn deep_frame(frame: u64, chosen: bool) {
    let closed = {
        let mut deep = DEEP.lock().unwrap_or_else(|e| e.into_inner());
        let closed = deep.take();
        if chosen {
            *deep = Some((frame, Window::default()));
        }
        DEEP_ON.store(chosen, Ordering::Release);
        closed
    };
    if let Some((frame, w)) = closed
        && let Some(lookup) = lookup()
    {
        let _ = lookup.lock().unwrap_or_else(|e| e.into_inner()).send(Closed::Deep(frame, w));
    }
}

struct State {
    started: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { started: None });

pub(crate) fn presented() {
    if !crate::um::pressed()
        && !crate::d3d12x::textures::covering()
        && !SAMPLING.load(Ordering::Acquire)
    {
        return;
    }
    let now = Instant::now();
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    SAMPLING.store(false, Ordering::Release);
    let closed = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(w) = closed
        && let Some(lookup) = lookup()
    {
        let _ = lookup.lock().unwrap_or_else(|e| e.into_inner()).send(Closed::Used(w));
    }
    let wanted = crate::um::pressed() || crate::d3d12x::textures::covering();
    if wanted && s.started.is_none_or(|t| now.duration_since(t) >= EVERY) {
        *WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(Window::default());
        s.started = Some(now);
        SAMPLING.store(true, Ordering::Release);
    }
}

fn lookup() -> Option<&'static Mutex<mpsc::Sender<Closed>>> {
    static SENDER: OnceLock<Option<Mutex<mpsc::Sender<Closed>>>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Closed>();
            pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "bound placement", 0, move || {
                crate::topology::pin_background_worker();
                for closed in rx {
                    let images = crate::d3d12x::textures::image_memory();
                    match closed {
                        Closed::Used(w) => used(&w, &images, &crate::d3d12x::textures::target_memory),
                        Closed::Deep(frame, w) => lives(frame, &w, &images, &crate::d3d12x::textures::target_memory),
                    }
                }
            })
            .ok()?;
            Some(Mutex::new(tx))
        })
        .as_ref()
}

fn used(w: &Window, images: &[(u64, u64)], target: &dyn Fn(u64, u64) -> Option<(u64, u64)>) {
    let mut sampled = Vec::new();
    for s in 0..STAGES {
        for &(at, bytes) in w.ranges[s].iter().flatten() {
            crate::um::used("a bound table, root descriptor, index or vertex buffer", at, bytes);
        }
        for &base in &w.images[s] {
            if let Some((at, bytes)) = image_at(images, base) {
                crate::um::used("an image a bound table names", at, bytes);
                sampled.push(at);
            }
        }
        for &(va, image) in &w.targets[s] {
            if let Some((at, bytes)) = target(va, image) {
                crate::um::used("a render target", at, bytes);
            }
        }
    }
    crate::d3d12x::textures::drawn(&sampled);
}

const BINDINGS: usize = Binding::NAMES.len();

fn lives(frame: u64, w: &Window, images: &[(u64, u64)], target: &dyn Fn(u64, u64) -> Option<(u64, u64)>) {
    let mut bound: [Vec<(usize, usize)>; BINDINGS] = Default::default();
    for s in 0..STAGES {
        for (kind, ranges) in w.ranges[s].iter().enumerate() {
            bound[binding(kind) as usize].extend(ranges.iter().map(|&(at, bytes)| (at as usize, bytes as usize)));
        }
        for &base in &w.images[s] {
            if let Some((at, bytes)) = image_at(images, base) {
                bound[Binding::Image as usize].push((at as usize, bytes as usize));
            }
        }
        for &(va, image) in &w.targets[s] {
            if let Some((at, bytes)) = target(va, image) {
                bound[Binding::Target as usize].push((at as usize, bytes as usize));
            }
        }
    }
    for (at, ranges) in bound.iter_mut().enumerate() {
        let Some(binding) = Binding::from_value(at as u64) else {
            continue;
        };
        let merged = merged(ranges);
        let mut places = [(0u64, 0u64); Place::NAMES.len()];
        for lives in crate::um::lives_each(&merged) {
            for (place, bytes) in [(Place::Vram, lives.vram), (Place::Gtt, lives.gtt), (Place::Ram, lives.ram), (Place::Nowhere, lives.nowhere)] {
                if bytes > 0 {
                    places[place as usize].0 += bytes;
                    places[place as usize].1 += 1;
                }
            }
        }
        for (place, &(bytes, ranges)) in places.iter().enumerate() {
            if let (Some(place), true) = (Place::from_value(place as u64), bytes > 0) {
                pengvin_probe::emit!(Lives { frame, place, bound: binding, bytes, ranges });
            }
        }
    }
}

fn merged(ranges: &mut [(usize, usize)]) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for &(at, bytes) in ranges.iter().filter(|&&(_, bytes)| bytes > 0) {
        let end = at.saturating_add(bytes);
        match out.last_mut() {
            Some((start, len)) if at <= *start + *len => *len = end.max(*start + *len) - *start,
            _ => out.push((at, end - at)),
        }
    }
    out
}

fn image_at(images: &[(u64, u64)], base: u64) -> Option<(u64, u64)> {
    let k = images.partition_point(|&(at, _)| at <= base);
    images[..k]
        .iter()
        .rev()
        .take(BACK)
        .find(|&&(at, bytes)| base < at.saturating_add(bytes))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_words_name_a_buffer_or_an_image() {
        assert_eq!(named(&[0; 8]), None);
        let v = [
            0x0bb1_a360,
            0x01a0_0000,
            0x0000_0960,
            0x1101_4fac,
            0,
            0,
            0,
            0,
        ];
        assert_eq!(
            named(&v),
            Some(Named::Buffer(0x0bb1_a360, 0x1a0 * 0x960))
        );
        let raw = [0x1000, 0x0000_0001, 0xffff_ffff, 0x1101_4fac, 0, 0, 0, 0];
        assert_eq!(named(&raw), Some(Named::Buffer(0x1_0000_1000, CAP)));
        let t = [
            0x0fe6_637a,
            0xc03c_4000,
            0x001f_c01f,
            0x9032_03ac,
            0,
            0x0040_0000,
            0x0024_8000,
            0,
        ];
        assert_eq!(named(&t), Some(Named::Image(0xf_e663_7a00)));
        let high = [0x1234_5600, 0x0000_0012, 0, 0x9000_0000, 0, 0, 0, 0];
        assert_eq!(named(&high), Some(Named::Image(0x1212_3456_0000)));
    }

    #[test]
    fn a_buffer_reaches_as_its_out_of_range_check_says() {
        let raw = [0x2000, 0x0010_0000, 0x100, 0x3101_4fac, 0, 0, 0, 0];
        assert_eq!(named(&raw), Some(Named::Buffer(0x2000, 0x100)));
        let structured = [0x2000, 0x0010_0000, 0x100, 0x1101_4fac, 0, 0, 0, 0];
        assert_eq!(
            named(&structured),
            Some(Named::Buffer(0x2000, 0x1000))
        );
        let unchecked = [0x2000, 0x0010_0000, 0x100, 0x2101_4fac, 0, 0, 0, 0];
        assert_eq!(named(&unchecked), Some(Named::Buffer(0x2000, CAP)));
    }

}
