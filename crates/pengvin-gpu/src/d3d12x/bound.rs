//! Not seen, so a frame's lines are a lower bound: heap-indexed slots, spill-table tables, tables of vertex, geometry and amplification programs, indirect argument buffers, and pipelines not parsed yet.
//! Recording threads only gather addresses and never parse a pipeline's programs; sizes and placement are looked up on a thread of this module's, in pieces so unified memory's lock is never held long.

use std::collections::HashSet;
use std::hash::BuildHasherDefault;
use crate::d3d12x::slot_map::FastHasher;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, mpsc};
use smallvec::SmallVec;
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

static SAMPLING: Capture = Capture::new();
static DEEP: Capture = Capture::new();
static DEEP_FRAME: Mutex<Option<u64>> = Mutex::new(None);

pub(crate) fn sampling() -> bool {
    SAMPLING.active() || DEEP.active()
}

#[derive(Default)]
pub(crate) struct Given<'a> {
    tables: SmallVec<[(u64, &'a crumbs::Offsets); 4]>,
    roots: SmallVec<[u64; 4]>,
    index: Option<(u64, u64)>,
    vertex: SmallVec<[(u64, u64); 4]>,
    targets: SmallVec<[(u64, u64); 5]>,
}

impl<'a> Given<'a> {
    pub(super) fn table(&mut self, table: u64, offsets: &'a crumbs::Offsets) {
        if table != 0 && !offsets.words.is_empty() {
            self.tables.push((table, offsets));
        }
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

type AddressSet<T> = HashSet<T, BuildHasherDefault<FastHasher<32>>>;

#[derive(Default)]
struct Window {
    lane: usize,
    seen: AddressSet<(usize, u64, u64)>,
    scratch: Vec<u8>,
    ranges: [[Vec<(u64, u64)>; KINDS]; STAGES],
    images: [Vec<u64>; 3],
    targets: [AddressSet<(u64, u64)>; STAGES],
}

const LANES: usize = 16;

struct Lane {
    current: Option<Window>,
    spare: Option<Window>,
}

struct Capture {
    on: AtomicBool,
    lanes: [Mutex<Lane>; LANES],
}

impl Capture {
    const fn new() -> Self {
        Self { on: AtomicBool::new(false), lanes: [const { Mutex::new(Lane { current: None, spare: None }) }; LANES] }
    }

    fn active(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    fn open(&self) {
        self.on.store(true, Ordering::Release);
    }

    fn close(&self) -> Vec<Window> {
        self.on.store(false, Ordering::Release);
        self.lanes.iter().filter_map(|lane| lane.lock().unwrap_or_else(|e| e.into_inner()).current.take()).collect()
    }

    fn capture(&self, stage: Stage, given: &Given<'_>) {
        if !self.active() {
            return;
        }
        let lane = pengvin_linux::wait::thread_id() as usize % LANES;
        let mut slot = self.lanes[lane].lock().unwrap_or_else(|e| e.into_inner());
        if self.active() {
            let Lane { current, spare } = &mut *slot;
            let w = current.get_or_insert_with(|| spare.take().unwrap_or_else(|| Window { lane, ..Window::default() }));
            w.gather(stage as usize, given);
        }
    }

    fn recycle(&self, windows: Vec<Window>) {
        for mut w in windows {
            if w.reset() && let Ok(mut slot) = self.lanes[w.lane].try_lock() && slot.spare.is_none() {
                slot.spare = Some(w);
            }
        }
    }
}

enum Closed {
    Used(Vec<Window>),
    Deep(u64, Vec<Window>),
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

pub(crate) fn call(stage: Stage, given: Given<'_>) {
    SAMPLING.capture(stage, &given);
    DEEP.capture(stage, &given);
}

impl Window {
    fn reset(&mut self) -> bool {
        let ranges = self.ranges.iter().flatten().map(Vec::capacity).sum::<usize>();
        let images = self.images.iter().map(Vec::capacity).sum::<usize>();
        let targets = self.targets.iter().map(HashSet::capacity).sum::<usize>();
        if self.scratch.capacity() + ranges * 16 + images * 8 + (self.seen.capacity() + targets) * 48 > 2 << 20 {
            return false;
        }
        self.seen.clear();
        self.scratch.clear();
        self.ranges.iter_mut().flatten().for_each(Vec::clear);
        self.images.iter_mut().for_each(Vec::clear);
        self.targets.iter_mut().for_each(HashSet::clear);
        true
    }

    fn gather(&mut self, s: usize, given: &Given<'_>) {
        for (table, offsets) in &given.tables {
            let key = (s, *table, offsets.id);
            let offsets = &offsets.words;
            if !self.seen.insert(key) {
                continue;
            }
            let (Some(&first), Some(&last)) = (offsets.first(), offsets.last()) else {
                continue;
            };
            let len = (last - first + 32) as usize;
            if self.scratch.len() < len {
                self.scratch.resize(len, 0);
            }
            if !crumbs::peek(table + u64::from(first), &mut self.scratch[..len]) {
                continue;
            }
            self.ranges[s][Kind::Slots as usize].reserve(offsets.len());
            for &offset in offsets.iter() {
                let row = &self.scratch[(offset - first) as usize..][..32];
                let words = std::array::from_fn(|k| u32::from_le_bytes(row[4 * k..4 * k + 4].try_into().unwrap()));
                self.ranges[s][Kind::Slots as usize].push((table + u64::from(offset), SLOT));
                match named(&words) {
                    Some(Named::Buffer(base, CAP)) => self.ranges[s][Kind::Unsized as usize].push((base, CAP)),
                    Some(Named::Buffer(base, bytes)) => self.ranges[s][Kind::Buffer as usize].push((base, bytes)),
                    Some(Named::Image(base)) => self.images[s].push(base),
                    None => {}
                }
            }
        }
        self.ranges[s][Kind::Root as usize].extend(given.roots.iter().map(|&va| (va, ROOT)));
        self.ranges[s][Kind::Index as usize].extend(given.index);
        self.ranges[s][Kind::VertexBuffer as usize].extend(given.vertex.iter().map(|&(base, bytes)| (base, bytes.min(CAP))));
        for &target in &given.targets {
            self.targets[s].insert(target);
        }
    }
}

pub(crate) fn deep_frame(frame: u64, chosen: bool) {
    let closed = {
        let mut deep = DEEP_FRAME.lock().unwrap_or_else(|e| e.into_inner());
        let closed = deep.take().map(|frame| (frame, DEEP.close()));
        if chosen {
            *deep = Some(frame);
            DEEP.open();
        }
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
        && !SAMPLING.active()
    {
        return;
    }
    let now = Instant::now();
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if SAMPLING.active() {
        let w = SAMPLING.close();
        if !w.is_empty() && let Some(lookup) = lookup() {
            let _ = lookup.lock().unwrap_or_else(|e| e.into_inner()).send(Closed::Used(w));
        }
    }
    let wanted = crate::um::pressed() || crate::d3d12x::textures::covering();
    if wanted && s.started.is_none_or(|t| now.duration_since(t) >= EVERY) {
        s.started = Some(now);
        SAMPLING.open();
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
                        Closed::Used(w) => {
                            used(&w, &images, &crate::d3d12x::textures::target_memory);
                            SAMPLING.recycle(w);
                        }
                        Closed::Deep(frame, w) => {
                            lives(frame, &w, &images, &crate::d3d12x::textures::target_memory);
                            DEEP.recycle(w);
                        }
                    }
                }
            })
            .ok()?;
            Some(Mutex::new(tx))
        })
        .as_ref()
}

fn used(lanes: &[Window], images: &[(u64, u64)], target: &dyn Fn(u64, u64) -> Option<(u64, u64)>) {
    let mut sampled = Vec::new();
    for w in lanes {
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
    }
    crate::d3d12x::textures::drawn(&sampled);
}

const BINDINGS: usize = Binding::NAMES.len();

fn lives(frame: u64, lanes: &[Window], images: &[(u64, u64)], target: &dyn Fn(u64, u64) -> Option<(u64, u64)>) {
    let mut bound: [Vec<(usize, usize)>; BINDINGS] = Default::default();
    for w in lanes {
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
