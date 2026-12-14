use std::panic::Location;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};

use super::site::{Site, site_id};
use super::thread;
use super::trampoline::{block, dummy};
use crate::Wait;
use crate::layout::{ARGS_MOST, BEGIN, END, FACT, FRAME, Header, RING, RING_AT, TALLY_AT, WAIT, word};

#[inline(always)]
pub fn now() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub fn raw_ns() -> u64 {
    #[repr(C)]
    struct Timespec {
        seconds: i64,
        nanos: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, out: *mut Timespec) -> i32;
    }
    const MONOTONIC_RAW: i32 = 4;
    let mut at = Timespec { seconds: 0, nanos: 0 };
    unsafe { clock_gettime(MONOTONIC_RAW, &mut at) };
    at.seconds as u64 * 1_000_000_000 + at.nanos as u64
}

#[inline(always)]
unsafe fn put<const N: usize>(block: *mut u8, at: u64, tsc: u64, word: u64, args: &[u64; N]) {
    unsafe {
        let record = block.add(RING_AT + (at as usize & (RING - 1))).cast::<u64>();
        record.write(tsc);
        record.add(1).write(word);
        let mut i = 0;
        while i < N {
            record.add(2 + i).write(args[i]);
            i += 1;
        }
    }
}

#[inline(always)]
fn emit<const N: usize>(tsc: Option<u64>, word: u64, args: [u64; N]) {
    let block = block();
    let header = unsafe { &*block.cast::<Header>() };
    let at = header.write.load(Relaxed);
    let end = at + 16 + 8 * N as u64;
    if end > header.limit.load(Relaxed) {
        return slow(tsc, word, &args);
    }
    unsafe { put(block, at, tsc.unwrap_or_else(now), word, &args) };
    header.write.store(end, Release);
}

#[cold]
#[inline(never)]
fn slow(tsc: Option<u64>, word: u64, args: &[u64]) {
    let mut block = block();
    if block == dummy() {
        if !thread::claim() {
            return;
        }
        block = self::block();
    }
    let header = unsafe { &*block.cast::<Header>() };
    let at = header.write.load(Relaxed);
    let end = at + 16 + 8 * args.len() as u64;
    let limit = header.read.load(Acquire) + RING as u64;
    header.limit.store(limit, Relaxed);
    if end > limit {
        header.lost.fetch_add(1, Relaxed);
        return;
    }
    unsafe {
        let record = block.add(RING_AT + (at as usize & (RING - 1))).cast::<u64>();
        record.write(tsc.unwrap_or_else(now));
        record.add(1).write(word);
        for (i, arg) in args.iter().enumerate() {
            record.add(2 + i).write(*arg);
        }
    }
    header.write.store(end, Release);
}

#[must_use = "the span ends when this is dropped"]
pub struct Span(u32);

impl Span {
    #[inline(always)]
    pub fn end(self) {}
}

impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        emit(None, word(END, self.0, 0), []);
    }
}

#[inline(always)]
pub fn begin(site: &'static Site) -> Span {
    let id = site_id(site);
    emit(None, word(BEGIN, id, 0), []);
    Span(id)
}

#[inline(always)]
pub fn begin_with(site: &'static Site, arg: u64) -> Span {
    let id = site_id(site);
    emit(None, word(BEGIN, id, 1), [arg]);
    Span(id)
}

#[inline(always)]
pub(crate) fn fact<const N: usize>(code: u16, args: [u64; N]) {
    if !thread::attached() {
        return;
    }
    emit(None, word(FACT, u32::from(code), N), args);
}

pub(crate) fn fact_list(code: u16, fixed: &[u64], list: &[u64]) {
    if !thread::attached() || fixed.is_empty() {
        return;
    }
    let room = ARGS_MOST - fixed.len();
    let mut args = [0u64; ARGS_MOST];
    args[..fixed.len()].copy_from_slice(fixed);
    let first = fixed[fixed.len() - 1];
    let mut done = 0;
    loop {
        let take = (list.len() - done).min(room);
        args[fixed.len() - 1] = first + done as u64;
        args[fixed.len()..fixed.len() + take].copy_from_slice(&list[done..done + take]);
        slow(None, word(FACT, u32::from(code), fixed.len() + take), &args[..fixed.len() + take]);
        done += take;
        if done >= list.len() {
            return;
        }
    }
}

pub fn driver_fact(code: u32, fields: &[u64]) {
    if !thread::attached() || fields.len() > ARGS_MOST {
        return;
    }
    slow(None, word(FACT, code, fields.len()), fields);
}

#[inline(always)]
pub fn counter(site: &'static Site, value: u64) {
    if thread::attached() {
        emit(None, word(FACT, u32::from(crate::facts::Counter::CODE), 2), [u64::from(site_id(site)), value]);
    }
}

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline(always)]
pub fn id() -> u64 {
    NEXT_ID.fetch_add(1, Relaxed)
}

pub fn frame(number: u64) {
    emit(None, word(FRAME, 0, 1), [number]);
    thread::frame(number);
}

#[must_use = "the wait ends when this is dropped"]
pub struct Waiting {
    kind: Wait,
    at: &'static Location<'static>,
    began: u64,
    holder: u32,
    object: u64,
}

impl Waiting {
    #[inline(always)]
    pub fn by(&mut self, tid: u32) {
        if tid != 0 {
            self.holder = tid;
        }
    }
}

impl Drop for Waiting {
    #[inline]
    fn drop(&mut self) {
        wait_at(self.kind, self.at, self.began, self.holder, self.object);
    }
}

#[track_caller]
#[inline(always)]
pub fn waiting(kind: Wait, holder: u32, object: usize) -> Waiting {
    Waiting { kind, at: Location::caller(), began: now(), holder, object: object as u64 }
}

#[inline(always)]
pub(crate) fn wait_at(kind: Wait, at: &'static Location<'static>, began: u64, holder: u32, object: u64) {
    let place = (at as *const Location<'static> as usize).wrapping_sub(super::site::anchor()) as u32;
    let ticks = now().wrapping_sub(began);
    emit(Some(began), word(WAIT, place, 3), [ticks, u64::from(holder) | (kind as u64) << 32, object]);
}

#[inline(always)]
fn slot(site: &'static Site) -> *mut u64 {
    let mut block = block();
    if block == dummy() {
        block = unclaimed();
    }
    unsafe { block.add(TALLY_AT + site_id(site) as usize * 16).cast::<u64>() }
}

#[cold]
#[inline(never)]
fn unclaimed() -> *mut u8 {
    thread::claim();
    block()
}

#[inline(always)]
pub fn tally(site: &'static Site, value: u64) {
    let slot = slot(site);
    unsafe {
        slot.write(slot.read().wrapping_add(1));
        slot.add(1).write(slot.add(1).read().wrapping_add(value));
    }
}

#[must_use = "the time is tallied when this is dropped"]
pub struct Timer {
    site: &'static Site,
    began: u64,
}

impl Drop for Timer {
    #[inline(always)]
    fn drop(&mut self) {
        tally(self.site, now().wrapping_sub(self.began));
    }
}

#[inline(always)]
pub fn tally_time(site: &'static Site) -> Timer {
    Timer { site, began: now() }
}
