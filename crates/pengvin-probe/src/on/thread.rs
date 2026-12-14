use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::AtomicBool;

use super::region::Region;
use super::site::{anchor, sites};
use super::trampoline::{block, dummy, pvprobe_set_block};
use super::{boundary, emit, sys};
use crate::layout::{BLOCK, FREE, Header, LEAVING, LIVE, RING, THREADS};

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub expand: Vec<String>,
}

static REGION: OnceLock<Region> = OnceLock::new();
static ATTACHED: AtomicBool = AtomicBool::new(false);

struct Held(Cell<bool>);

impl Drop for Held {
    fn drop(&mut self) {
        if self.0.get() {
            release();
        }
    }
}

thread_local! {
    static HELD: Held = const { Held(Cell::new(false)) };
    static REFUSED: Cell<bool> = const { Cell::new(false) };
    static TID: Cell<u32> = const { Cell::new(0) };
}

pub fn tid() -> u32 {
    TID.try_with(|tid| {
        if tid.get() == 0 {
            tid.set(sys::gettid());
        }
        tid.get()
    })
    .unwrap_or_else(|_| sys::gettid())
}

pub(crate) fn region() -> Option<&'static Region> {
    REGION.get()
}

#[inline(always)]
pub fn attached() -> bool {
    ATTACHED.load(Relaxed)
}

#[inline]
pub fn bare() -> bool {
    REGION.get().is_some_and(|region| region.control().bare.load(Relaxed) != 0)
}

pub fn attach(fd: i32, options: Options) -> Result<(), String> {
    if REGION.get().is_some() {
        return Err("the probes are attached already".to_owned());
    }
    let region = Region::open(fd)?;
    let header = unsafe { &*dummy().cast::<Header>() };
    header.read.store(0u64.wrapping_sub(RING as u64), Release);
    header.limit.store(0, Release);
    let control = region.control();
    control.sites.store(sites().len() as u32, Release);
    let _ = control.slots.compare_exchange(0, sites().len() as u32, AcqRel, Acquire);
    control.anchor.store(anchor() as u64, Release);
    let watched = std::time::Instant::now();
    while control.recording.load(Acquire) < 2 && watched.elapsed() < std::time::Duration::from_secs(2) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let _ = REGION.set(region);
    boundary::start(options.expand)?;
    calibrate();
    ATTACHED.store(true, Release);
    let control = REGION.get().expect("set above").control();
    control.attached.store(1, Release);
    Ok(())
}

fn calibrate() {
    const ROUNDS: u64 = 20_000;
    let Some(region) = REGION.get() else {
        return;
    };
    let scratch = unsafe {
        sys::mmap(
            std::ptr::null_mut(),
            BLOCK,
            sys::PROT_READ | sys::PROT_WRITE,
            sys::MAP_PRIVATE | sys::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if scratch == sys::MAP_FAILED {
        return;
    }
    let header = unsafe { &*scratch.cast::<Header>() };
    let rewind = || {
        header.write.store(0, Relaxed);
        header.limit.store(RING as u64, Relaxed);
    };
    unsafe { pvprobe_set_block(scratch.cast()) };
    let span = crate::site!(Span, "probe: calibration");
    let timer = crate::site!(TallyTime, "probe: calibration");
    let best = |run: &dyn Fn()| {
        (0..5)
            .map(|_| {
                rewind();
                let began = emit::now();
                run();
                emit::now().wrapping_sub(began) / ROUNDS
            })
            .min()
            .unwrap_or(0)
    };
    let spans = best(&|| {
        for _ in 0..ROUNDS {
            drop(emit::begin(span));
        }
    });
    let tallies = best(&|| {
        for _ in 0..ROUNDS {
            drop(emit::tally_time(timer));
        }
    });
    let calls = boundary::calibrate(ROUNDS, &rewind);
    unsafe {
        pvprobe_set_block(dummy());
        sys::munmap(scratch, BLOCK);
    }
    let control = region.control();
    control.span_ticks.store(spans, Release);
    control.tally_ticks.store(tallies, Release);
    control.call_ticks.store(calls, Release);
}

pub(crate) fn claim() -> bool {
    let Some(region) = REGION.get() else {
        return false;
    };
    if !attached() || block() != dummy() || REFUSED.try_with(Cell::get).unwrap_or(true) {
        return block() != dummy();
    }
    if HELD.try_with(|_| ()).is_err() {
        return false;
    }
    for index in 0..THREADS {
        let header = region.header(index);
        if header.state.load(Relaxed) != FREE
            || header.state.compare_exchange(FREE, LIVE, AcqRel, Relaxed).is_err()
        {
            continue;
        }
        header.name_len.store(0, Relaxed);
        header.tid.store(tid(), Relaxed);
        header.limit.store(header.read.load(Acquire) + RING as u64, Relaxed);
        header.generation.fetch_add(1, Release);
        unsafe { pvprobe_set_block(region.block(index)) };
        let _ = HELD.try_with(|held| held.0.set(true));
        region.control().claimed.fetch_max(index as u32 + 1, Relaxed);
        return true;
    }
    let _ = REFUSED.try_with(|refused| refused.set(true));
    region.control().unclaimed.fetch_add(1, Relaxed);
    false
}

fn release() {
    let block = block();
    if block == dummy() {
        return;
    }
    unsafe { pvprobe_set_block(dummy()) };
    let header = unsafe { &*block.cast::<Header>() };
    header.state.store(LEAVING, Release);
}

pub fn enter(name: &str) {
    if !attached() || !claim() {
        return;
    }
    let header = block().cast::<Header>();
    let bytes = name.as_bytes();
    unsafe {
        let len = bytes.len().min((*header).name.len());
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), (&raw mut (*header).name).cast::<u8>(), len);
        (*header).name_len.store(len as u32, Release);
    }
}

pub fn leave() {
    if HELD.try_with(|held| held.0.replace(false)).unwrap_or(false) {
        release();
    }
}

pub(crate) fn frame(number: u64) {
    if let Some(region) = REGION.get() {
        let control = region.control();
        control.frame.store(number, Release);
        region.wake_frame();
        let every = u64::from(control.bare_every.load(Relaxed));
        if every > 0 {
            let bare = (number / every) % 2 == 1;
            if control.bare.swap(u32::from(bare), Relaxed) != u32::from(bare) {
                crate::facts::Bare { frame: number, bare }.emit();
            }
        }
    }
}
