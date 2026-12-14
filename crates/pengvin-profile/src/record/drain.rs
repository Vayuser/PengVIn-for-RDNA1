use std::panic::Location;
use std::sync::Arc;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::time::{Duration, Instant};

use pengvin_probe::facts::{self, Kind};
use pengvin_probe::layout::{
    ARGS_MOST, BEGIN, CALL, END, FACT, FRAME, FREE, LEAVING, LIVE, META_BOUNDARY, META_CODE, META_IMAGE, META_NAME, META_THUNKS,
    RING, THREADS, WAIT, unword,
};

use super::Shared;
use super::clock::Clock;
use super::streams::Totals;
use crate::format::Rows;
use crate::schema;

const FLUSH_ROWS: usize = 16384;
const FLUSH_AFTER: Duration = Duration::from_millis(500);
const NAP: u64 = 250_000;
pub const NAME_WAIT_PLACE: u64 = 1;
pub const NAME_PROGRAM: u64 = 2;
pub const NAME_SITE: u64 = 5;

const THREAD_ARGS: usize = 4;

#[derive(Clone, Copy)]
struct Raw {
    t: u64,
    end: u64,
    kind: u8,
    site: u32,
    argc: u8,
    args: [u64; THREAD_ARGS],
}

struct Block {
    generation: u32,
    stream: u32,
    totals: Arc<Totals>,
    named: bool,
    events: Vec<Raw>,
    open: Vec<Raw>,
    carried: usize,
    tallies: Vec<(u64, u64)>,
}

fn written(shared: &Shared, block: &mut Block) {
    if block.events.len() <= block.carried {
        return;
    }
    let (carried, real) = block.events.split_at_mut(block.carried);
    real.sort_by_key(|event| event.t);
    let first = real.iter().map(|event| event.t).min().unwrap_or(0);
    let last = real.iter().map(|event| event.end).max().unwrap_or(0);
    let mut rows = Rows::new(&schema::EVENTS);
    for (event, kind) in carried.iter().map(|event| (event, schema::EVENT_CARRIED)).chain(real.iter().map(|event| (event, event.kind))) {
        rows.bytes(0).push(kind);
        rows.numbers(1).push(u64::from(event.site));
        rows.numbers(2).push(event.t);
        rows.bytes(3).push(event.argc);
        rows.numbers(4).extend_from_slice(&event.args[..event.argc as usize]);
        rows.count += 1;
    }
    shared.write(&rows, block.stream, first, last);
    block.events.clear();
    block.events.extend_from_slice(&block.open);
    block.carried = block.open.len();
}

pub struct Drained {
    pub events: u64,
    pub lost: u64,
    pub frames: u64,
    pub marks: u64,
    pub frame_stream: Option<u32>,
}

pub struct Drain {
    shared: Arc<Shared>,
    clock: Clock,
    blocks: Vec<Option<Block>>,
    meta_at: usize,
    frame: u64,
    tallies: Rows,
    frames: Rows,
    names: Rows,
    boundaries: Rows,
    marks: Rows,
    waits: (std::collections::HashMap<(u8, u32, u64), u32>, Rows),
    places: std::collections::HashSet<u32>,
    sites: std::collections::HashMap<u64, u64>,
    image: (usize, usize),
    scratch: Vec<u64>,
    flushed: Instant,
    written: u64,
    synced: Instant,
    out: Drained,
}

fn own_image() -> (usize, usize) {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let exe = std::fs::read_link("/proc/self/exe").unwrap_or_default();
    let exe = exe.to_string_lossy();
    let mut range = (usize::MAX, 0);
    for line in maps.lines().filter(|line| line.ends_with(&*exe)) {
        if let Some((start, end)) = line.split(' ').next().and_then(|range| range.split_once('-'))
            && let (Ok(start), Ok(end)) = (usize::from_str_radix(start, 16), usize::from_str_radix(end, 16))
        {
            range = (range.0.min(start), range.1.max(end));
        }
    }
    range
}

impl Drain {
    pub fn new(shared: Arc<Shared>, clock: Clock) -> Self {
        Self {
            shared,
            clock,
            blocks: (0..THREADS).map(|_| None).collect(),
            meta_at: 0,
            frame: 0,
            tallies: Rows::new(&schema::TALLIES),
            frames: Rows::new(&schema::FRAME_INDEX),
            names: Rows::new(&schema::NAMES),
            boundaries: Rows::new(&schema::BOUNDARIES),
            marks: Rows::new(&schema::MARKS),
            waits: (std::collections::HashMap::new(), Rows::new(&schema::WAITS)),
            places: std::collections::HashSet::new(),
            sites: std::collections::HashMap::new(),
            image: own_image(),
            scratch: vec![0; ARGS_MOST],
            flushed: Instant::now(),
            written: 0,
            synced: Instant::now(),
            out: Drained { events: 0, lost: 0, frames: 0, marks: 0, frame_stream: None },
        }
    }

    fn place(&mut self, place: u32) {
        if !self.places.insert(place) {
            return;
        }
        let at = pengvin_probe::anchor().wrapping_add(place as i32 as isize as usize);
        let text = if at >= self.image.0 && at + size_of::<Location<'static>>() <= self.image.1 && at.is_multiple_of(align_of::<Location<'static>>()) {
            // SAFETY: `place` is what the probe wrote for a wait: the offset from its anchor of
            // a `&'static Location`. The process recorded runs this same executable, so the
            // offset names the same `Location` here; the checks above keep a stray one inside
            // our image and aligned.
            let location = unsafe { &*(at as *const Location<'static>) };
            let file = location.file();
            let short = file.split_once("crates/").map_or(file, |(_, rest)| rest);
            format!("{short}:{}", location.line())
        } else {
            format!("{place:#x}")
        };
        self.names.row(&[NAME_WAIT_PLACE, u64::from(place)], &[&text]);
    }

    fn meta(&mut self) {
        let shared = self.shared.clone();
        let bytes = shared.region.meta(self.meta_at);
        let mut at = 0;
        while at + 8 <= bytes.len() {
            let len = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize;
            let kind = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().expect("four bytes"));
            if len < 8 || at + len > bytes.len() {
                break;
            }
            let body = &bytes[at + 8..at + len];
            let long = |i: usize| body.get(i..i + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().expect("eight bytes")));
            let text = String::from_utf8_lossy(body.get(16..).unwrap_or_default()).into_owned();
            match kind {
                META_BOUNDARY => {
                    let slot = u32::from_le_bytes(body[..4].try_into().expect("four bytes"));
                    let frame = shared.modules.get().map_or(0, |modules| u64::from(modules.frame(long(8))) + 1);
                    self.boundaries.row(&[u64::from(slot), u64::from(body[4]), u64::from(body[5]), frame], &[&text]);
                }
                META_IMAGE => shared.images.lock().unwrap_or_else(|e| e.into_inner()).push(super::Image::Title(long(0), text)),
                META_THUNKS => shared.images.lock().unwrap_or_else(|e| e.into_inner()).push(super::Image::Thunks(long(0), long(8))),
                META_CODE => {
                    let what = String::from_utf8_lossy(body.get(24..).unwrap_or_default()).into_owned();
                    shared.images.lock().unwrap_or_else(|e| e.into_inner()).push(super::Image::Code(long(0), long(8), long(16), what));
                }
                META_NAME => {
                    let space = u32::from_le_bytes(body[..4].try_into().expect("four bytes"));
                    if space == pengvin_probe::NAME_THREAD {
                        let now = self.clock.at(pengvin_probe::now());
                        shared.streams.lock().unwrap_or_else(|e| e.into_inner()).of(long(8) as u32, Some((&text, 2)), now);
                    } else {
                        self.names.row(&[u64::from(space) + 16, long(8)], &[&text]);
                    }
                }
                _ => {}
            }
            at += len.next_multiple_of(8);
        }
        self.meta_at += at;
    }

    fn block(&mut self, index: usize) {
        let shared = self.shared.clone();
        let header = shared.region.header(index);
        let state = header.state.load(Acquire);
        if state == FREE {
            return;
        }
        let generation = header.generation.load(Acquire);
        let tid = header.tid.load(Relaxed);
        if self.blocks[index].as_ref().is_none_or(|block| block.generation != generation) {
            if let Some(old) = self.blocks[index].take() {
                self.flush_block(old);
            }
            let now = self.clock.at(pengvin_probe::now());
            let (stream, totals) = shared.streams.lock().unwrap_or_else(|e| e.into_inner()).of(tid, None, now);
            self.blocks[index] = Some(Block {
                generation,
                stream,
                totals,
                named: false,
                events: Vec::new(),
                open: Vec::new(),
                carried: 0,
                tallies: Vec::new(),
            });
        }
        let named = self.blocks[index].as_ref().is_some_and(|block| block.named);
        let name_len = header.name_len.load(Acquire) as usize;
        if !named && name_len > 0 {
            let name = String::from_utf8_lossy(&header.name[..name_len.min(header.name.len())]).into_owned();
            let now = self.clock.at(pengvin_probe::now());
            shared.streams.lock().unwrap_or_else(|e| e.into_inner()).of(tid, Some((&name, 2)), now);
            if let Some(block) = self.blocks[index].as_mut() {
                block.named = true;
            }
        }
        let (mut at, end) = (header.read.load(Relaxed), header.write.load(Acquire));
        let mut places = Vec::new();
        let mut facts = Vec::new();
        if let Some(block) = self.blocks[index].as_mut() {
            let mut count = 0u64;
            while at < end {
                let record = shared.region.ring(index, at);
                // SAFETY: `at < end`, so the thread has published this record and leaves it
                // until `read` passes it. Records are 8-aligned, and the slack after the ring
                // holds one that starts near its end.
                let (ticks, word) = unsafe { (record.read(), record.add(1).read()) };
                let (kind, site, argc) = unword(word);
                let known = matches!(kind, BEGIN | END | CALL | WAIT | FRAME) && argc <= THREAD_ARGS || kind == FACT;
                if !known || argc > ARGS_MOST || at + 16 + 8 * argc as u64 > end || end - at > RING as u64 {
                    block.totals.lost.fetch_add(1, Relaxed);
                    self.out.lost += 1;
                    at = end;
                    break;
                }
                for (i, arg) in self.scratch.iter_mut().enumerate().take(argc) {
                    // SAFETY: as above; `argc <= ARGS_MOST` keeps it within the slack.
                    *arg = unsafe { record.add(2 + i).read() };
                }
                at += 16 + 8 * argc as u64;
                let t = self.clock.at(ticks);
                count += 1;
                if kind == FACT {
                    facts.push((site as u16, t, self.scratch[..argc].to_vec()));
                    continue;
                }
                let mut args = [0u64; THREAD_ARGS];
                args[..argc].copy_from_slice(&self.scratch[..argc]);
                let (mut site, mut argc, mut end) = (site, argc, t);
                match kind {
                    CALL => {
                        args[0] = self.clock.span(args[0]);
                        end = t + args[0];
                    }
                    WAIT => {
                        let took = self.clock.span(args[0]);
                        let code = (args[1] >> 32) as u8;
                        let placed = pengvin_probe::Wait::from_code(code).is_some_and(pengvin_probe::Wait::placed);
                        if placed {
                            places.push(site);
                        }
                        if code == pengvin_probe::Wait::Mutex as u8 && args[2] != 0 {
                            places.push(args[2] as u32);
                        }
                        let key = (code, if placed { site } else { 0 }, args[2]);
                        let next = self.waits.0.len() as u32;
                        site = *self.waits.0.entry(key).or_insert_with(|| {
                            self.waits.1.row(&[u64::from(next), u64::from(key.0), u64::from(key.1), key.2], &[]);
                            next
                        });
                        args = [took, args[1] & 0xffff_ffff, 0, 0];
                        argc = 2;
                        end = t + took;
                    }
                    FRAME => {
                        self.frames.row(&[args[0], t], &[]);
                        self.out.frames += 1;
                        self.out.frame_stream = Some(block.stream);
                    }
                    _ => {}
                }
                let event = Raw { t, end, kind, site, argc: argc as u8, args };
                match kind {
                    BEGIN => block.open.push(event),
                    END => {
                        block.open.pop();
                    }
                    _ => {}
                }
                block.events.push(event);
            }
            header.read.store(at, Release);
            block.totals.events.fetch_add(count, Relaxed);
            self.out.events += count;
            let lost = header.lost.swap(0, Relaxed);
            block.totals.lost.fetch_add(lost, Relaxed);
            self.out.lost += lost;
        }
        for place in places {
            self.place(place);
        }
        if let Some(stream) = self.blocks[index].as_ref().map(|block| block.stream) {
            for (code, t, args) in facts {
                self.fact(code, t, stream, &args);
            }
        }
        if state == LEAVING && header.write.load(Acquire) == at {
            self.tally(index, true);
            if let Some(block) = self.blocks[index].take() {
                self.flush_block(block);
            }
            let slots = shared.region.control().slots.load(Relaxed) as usize;
            shared.region.clear_tallies(index, slots.min(pengvin_probe::layout::TALLIES));
            let _ = header.state.compare_exchange(LEAVING, FREE, Release, Relaxed);
        } else if self.blocks[index].as_ref().is_some_and(|block| block.events.len() >= FLUSH_ROWS) {
            self.flush_events(index);
        }
    }

    fn fact(&mut self, code: u16, t: u64, stream: u32, args: &[u64]) {
        let Some(fact) = facts::fact(code) else {
            self.out.lost += 1;
            return;
        };
        let fixed = fact.fields.len();
        if args.len() < fixed || (fact.list.is_none() && args.len() != fixed) {
            self.out.lost += 1;
            return;
        }
        let mut values = [0u64; ARGS_MOST];
        for (at, field) in fact.fields.iter().enumerate() {
            values[at] = match (field.kind, args[at]) {
                (Kind::At, 0) => 0,
                (Kind::At, ticks) => self.clock.at(ticks),
                (Kind::Took, ticks) => self.clock.span(ticks),
                (Kind::Raw, 0) => 0,
                (Kind::Raw, raw) => self.clock.since(raw),
                (_, value) => value,
            };
        }
        if code == facts::Marked::CODE {
            self.marks.row(&[t, u64::from(stream)], &[]);
            self.out.marks += 1;
        }
        let mut placed = Vec::new();
        if code == facts::Origins::CODE {
            let modules = self.shared.modules.get();
            placed.extend(args[fixed..].iter().map(|&word| {
                let (site, entry) = (word & facts::ORIGIN_SITE, word >> facts::ORIGIN_ENTRY);
                let frame = match (site, modules) {
                    (0, _) | (_, None) => 0,
                    (site, Some(modules)) => *self.sites.entry(site).or_insert_with(|| u64::from(modules.site(site)) + 1),
                };
                frame | entry << facts::ORIGIN_ENTRY
            }));
        }
        let list = fact.list.map(|_| if placed.is_empty() { &args[fixed..] } else { &placed[..] });
        let full = self.shared.facts.lock().unwrap_or_else(|e| e.into_inner()).add(code, t, stream, &values[..fixed], list);
        if let Some(super::sink::Full(code)) = full {
            self.shared.flush_fact(code);
        }
    }

    fn tally(&mut self, index: usize, always: bool) {
        let shared = self.shared.clone();
        let Some(block) = self.blocks[index].as_mut() else {
            return;
        };
        if !always && shared.sampling.load(Relaxed) && !block.totals.ran.swap(false, Relaxed) {
            return;
        }
        let slots = (shared.region.control().slots.load(Relaxed) as usize).min(pengvin_probe::layout::TALLIES);
        block.tallies.resize(slots, (0, 0));
        for (slot, last) in block.tallies.iter_mut().enumerate() {
            let now = shared.region.tally(index, slot);
            if now != *last {
                let (count, sum) = (now.0.wrapping_sub(last.0), now.1.wrapping_sub(last.1));
                *last = now;
                self.tallies.row(&[self.frame, u64::from(block.stream), slot as u64, count, sum], &[]);
            }
        }
    }

    fn flush_events(&mut self, index: usize) {
        if let Some(block) = self.blocks[index].as_mut() {
            written(&self.shared, block);
        }
    }

    fn flush_block(&mut self, mut block: Block) {
        written(&self.shared, &mut block);
    }

    fn flush(&mut self) {
        for index in 0..THREADS {
            self.flush_events(index);
        }
        let now = self.clock.at(pengvin_probe::now());
        for rows in [&mut self.tallies, &mut self.frames, &mut self.names, &mut self.boundaries, &mut self.marks, &mut self.waits.1] {
            self.shared.write(rows, 0, self.written, now);
            rows.clear();
        }
        self.written = now;
        self.shared.flush_facts();
        self.shared.flush_streams(now);
        self.flushed = Instant::now();
    }

    fn sweep(&mut self) {
        self.meta();
        let high = (self.shared.region.control().claimed.load(Relaxed) as usize).min(THREADS);
        let live = self.blocks.iter().rposition(Option::is_some).map_or(0, |last| last + 1);
        for index in 0..high.max(live) {
            self.block(index);
        }
        let frame = self.shared.region.control().frame.load(Acquire);
        if frame != self.frame {
            for index in 0..THREADS {
                if self.blocks[index].is_some() && self.shared.region.header(index).state.load(Relaxed) == LIVE {
                    self.tally(index, false);
                }
            }
            self.frame = frame;
        }
    }

    pub fn run(mut self) -> Drained {
        let mut seen = 0;
        while !self.shared.stop.load(Acquire) {
            seen = self.shared.region.wait_frame(seen, NAP);
            if self.synced.elapsed() >= Duration::from_millis(100) {
                self.clock.refresh();
                self.synced = Instant::now();
            }
            self.sweep();
            if self.flushed.elapsed() >= FLUSH_AFTER {
                self.flush();
            }
        }
        self.sweep();
        for index in 0..THREADS {
            if self.blocks[index].is_some() {
                self.tally(index, true);
            }
        }
        self.flush();
        self.out
    }
}
