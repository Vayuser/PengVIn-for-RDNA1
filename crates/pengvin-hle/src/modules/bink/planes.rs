//! The DLL writes decoded planes with the CPU (`clwb`, `+0x532f140`) and no graphics call tells of it, so each decoded frame's planes are told rewritten (#45).

use std::collections::HashMap;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Export, Movie};

const REGISTER: usize = 0;
const DO_FRAME: usize = 1;
const DO_FRAME_ASYNC_WAIT: usize = 2;
const CLOSE: usize = 3;
const NAMES: [&str; 4] = ["BinkRegisterFrameBuffers", "BinkDoFrame", "BinkDoFrameAsyncWait", "BinkClose"];
const WRAPPERS: [Export; 4] = [register, do_frame, do_frame_async_wait, close];
static ORIGINALS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

/// The title's `BINKFRAMEBUFFERS`, as `+0x442f760` and `+0x1bc2de0` read it: a header of six
/// words, then up to three sets of five planes (Y, cR, cB, A, H) of 16 bytes each.
const SETS_AT: usize = 0x18;
const SET: usize = 0x50;
const PLANE: usize = 0x10;
const MOST_SETS: u32 = 3;
const PLANES: usize = 5;

static PLAYING: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

pub(super) fn wrap(dll: &str, name: &str, address: usize) -> usize {
    let is_bink = dll.get(..4).is_some_and(|start| start.eq_ignore_ascii_case("bink"));
    if !is_bink || address == 0 {
        return address;
    }
    let Some(i) = NAMES.iter().position(|&n| n == name) else {
        return address;
    };
    if ORIGINALS[i].compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire).is_err_and(|bound| bound != address) {
        tracing::warn!(dll, name, "a second Bink DLL: its decoded frames are not told to our images");
        return address;
    }
    WRAPPERS[i] as usize
}

fn forward(i: usize, movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    // SAFETY: a wrapper is bound only once its original is stored; every export here takes the
    // movie and at most three integer or pointer arguments (see `bink`'s module comment).
    let original: Export = unsafe { std::mem::transmute::<usize, Export>(ORIGINALS[i].load(Ordering::Acquire)) };
    original(movie, a, b, c)
}

fn playing() -> pengvin_probe::MutexGuard<'static, Option<HashMap<usize, usize>>> {
    PLAYING.lock().unwrap_or_else(|e| e.into_inner())
}

fn word(at: usize) -> u32 {
    // SAFETY: a field of the title's frame buffers, which stay valid while the movie is open.
    unsafe { (at as *const u32).read_volatile() }
}

fn qword(at: usize) -> u64 {
    // SAFETY: as above.
    unsafe { (at as *const u64).read_unaligned() }
}

struct Plane {
    buffer: u64,
    bytes: u64,
}

fn planes(buffers: usize, set: u32) -> impl Iterator<Item = Plane> {
    let (ya_height, crcb_height) = (word(buffers + 8), word(buffers + 0x10));
    (0..PLANES).map(move |p| {
        let at = buffers + SETS_AT + set as usize * SET + p * PLANE;
        let (buffer, pitch) = (qword(at), word(at + 0xc));
        let height = if p == 1 || p == 2 { crcb_height } else { ya_height };
        Plane { buffer, bytes: u64::from(pitch) * u64::from(height) }
    })
}

extern "win64" fn register(movie: *mut Movie, buffers: usize, b: usize, c: usize) -> usize {
    let result = forward(REGISTER, movie, buffers, b, c);
    if movie.is_null() || buffers == 0 {
        return result;
    }
    playing().get_or_insert_with(HashMap::new).insert(movie as usize, buffers);
    result
}

fn refresh(buffers: usize, set: u32) {
    for plane in planes(buffers, set).filter(|p| p.buffer != 0 && p.bytes != 0) {
        pengvin_gpu::rewritten_all_views(plane.buffer, plane.bytes);
    }
}

fn decoded(movie: *mut Movie) {
    let Some(buffers) = playing().as_ref().and_then(|m| m.get(&(movie as usize)).copied()) else {
        return;
    };
    let set = word(buffers + 0x14);
    if set < word(buffers).min(MOST_SETS) {
        refresh(buffers, set);
    }
}

extern "win64" fn do_frame(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let result = forward(DO_FRAME, movie, a, b, c);
    if !super::skips(movie) {
        decoded(movie);
    }
    result
}

extern "win64" fn do_frame_async_wait(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let result = forward(DO_FRAME_ASYNC_WAIT, movie, a, b, c);
    if result as u32 != 0 && !super::skips(movie) {
        decoded(movie);
    }
    result
}

extern "win64" fn close(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    if let Some(m) = playing().as_mut() {
        m.remove(&(movie as usize));
    }
    forward(CLOSE, movie, a, b, c)
}
