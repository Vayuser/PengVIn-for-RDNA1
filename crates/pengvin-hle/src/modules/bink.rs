//! Skipping the title's Bink movies (`title.skip_bink`): a skipped movie is put on its last frame before its first is shown.
//! Wrappers take the movie first and at most three integer or pointer arguments, so all four argument registers pass on unchanged.
//! Wraps imports bound by the loader, not exports looked up with `GetProcAddress`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;

use pengvin_loader::{ImportResolver, Provenance, Resolution};
use pengvin_pe::ImportSymbol;

mod planes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum SkipBink {
    Off,
    #[default]
    Intro,
    NotLooping,
    All,
}

pengvin_core::choices!(SkipBink {
    SkipBink::Off => "Play all videos",
    SkipBink::Intro => "Skip intro",
    SkipBink::NotLooping => "Skip non-looping videos",
    SkipBink::All => "Skip all videos",
});

fn asked_mode() -> SkipBink {
    crate::settings::settings().skip_bink
}

#[repr(C)]
struct Movie {
    width: u32,
    height: u32,
    frames: u32,
    frame_num: u32,
    last_frame_num: u32,
    frame_rate: u32,
    frame_rate_div: u32,
    read_error: u32,
    open_flags: u32,
}
const _: () = assert!(std::mem::offset_of!(Movie, open_flags) == 0x20);

const WILL_LOOP: u32 = 0x80;

const NAMES: [&str; 9] = [
    "BinkClose",
    "BinkWait",
    "BinkShouldSkip",
    "BinkDoFrame",
    "BinkDoFrameAsync",
    "BinkDoFrameAsyncMulti",
    "BinkDoFrameAsyncWait",
    "BinkNextFrame",
    "BinkGoto",
];
const CLOSE: usize = 0;

type Export = extern "win64" fn(*mut Movie, usize, usize, usize) -> usize;

const WRAPPERS: [Export; 9] = [
    close,
    wait,
    should_skip,
    do_frame,
    do_frame_async,
    do_frame_async_multi,
    do_frame_async_wait,
    next_frame,
    goto,
];

static ORIGINALS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];
static MODE: AtomicU8 = AtomicU8::new(SkipBink::Off as u8);
static MOVIES: Mutex<Option<HashMap<usize, bool>>> = Mutex::new(None);

pub fn wrap(dll: &str, name: &str, address: usize) -> usize {
    static ASKED: OnceLock<SkipBink> = OnceLock::new();
    let mode = *ASKED.get_or_init(|| {
        let mode = asked_mode();
        if mode != SkipBink::Off {
            tracing::info!(?mode, "Bink movies are skipped");
        }
        mode
    });
    planes::wrap(dll, name, wrap_with(mode, dll, name, address))
}

fn wrap_with(mode: SkipBink, dll: &str, name: &str, address: usize) -> usize {
    let is_bink = dll
        .get(..4)
        .is_some_and(|start| start.eq_ignore_ascii_case("bink"));
    if mode == SkipBink::Off || !is_bink || address == 0 {
        return address;
    }
    let Some(i) = NAMES.iter().position(|&n| n == name) else {
        return address;
    };
    let first = ORIGINALS[i].compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire);
    if first.is_err_and(|bound| bound != address) {
        tracing::warn!(dll, name, "a second Bink DLL: its movies are not skipped");
        return address;
    }
    MODE.store(mode as u8, Ordering::Relaxed);
    WRAPPERS[i] as usize
}

fn forward(i: usize, movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let address = ORIGINALS[i].load(Ordering::Acquire);
    // SAFETY: only a wrapper calls this, and a wrapper is only bound once
    // its original is stored; every wrapped export has this shape (see the
    // module comment).
    let original: Export = unsafe { std::mem::transmute::<usize, Export>(address) };
    original(movie, a, b, c)
}

fn movies() -> pengvin_probe::MutexGuard<'static, Option<HashMap<usize, bool>>> {
    MOVIES.lock().unwrap_or_else(|e| e.into_inner())
}

fn skipped(movie: *mut Movie) -> bool {
    if movie.is_null() {
        return false;
    }
    let mut movies = movies();
    let movies = movies.get_or_insert_with(HashMap::new);
    let skip = *movies.entry(movie as usize).or_insert_with(|| {
        // SAFETY: the title passes the handle the DLL opened; it points at
        // the movie structure, which starts with `Movie`.
        let m = unsafe { &*movie };
        let looping = m.open_flags & WILL_LOOP != 0;
        let mode = MODE.load(Ordering::Relaxed);
        let skip = if mode == SkipBink::Intro as u8 {
            !looping && (m.width, m.height, m.frames) == (3840, 2160, 450)
        } else {
            m.frames > 0 && (!looping || mode == SkipBink::All as u8)
        };
        tracing::info!(
            width = m.width,
            height = m.height,
            frames = m.frames,
            looping,
            skip,
            "Bink movie"
        );
        skip
    });
    if skip {
        // SAFETY: as above; the title reads these fields, the DLL does not
        // run for this movie any more (except to close it).
        unsafe {
            let frames = (*movie).frames;
            (*movie).frame_num = frames;
            (*movie).last_frame_num = frames;
        }
    }
    skip
}

extern "win64" fn close(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    if let Some(movies) = movies().as_mut() {
        movies.remove(&(movie as usize));
    }
    forward(CLOSE, movie, a, b, c)
}

fn skips(movie: *mut Movie) -> bool {
    MODE.load(Ordering::Relaxed) != SkipBink::Off as u8 && skipped(movie)
}

macro_rules! wrapper {
    ($name:ident, $i:literal, $skipped:expr) => {
        extern "win64" fn $name(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
            if skipped(movie) {
                return $skipped;
            }
            forward($i, movie, a, b, c)
        }
    };
}

// A skipped movie: no waiting, nothing to skip, decoding done at once, no advancing or seeking off the last frame.
wrapper!(wait, 1, 0);
wrapper!(should_skip, 2, 0);
wrapper!(do_frame, 3, 0);
wrapper!(do_frame_async, 4, 1);
wrapper!(do_frame_async_multi, 5, 1);
wrapper!(do_frame_async_wait, 6, 1);
wrapper!(next_frame, 7, 0);
wrapper!(goto, 8, 0);

pub struct SkipMovies<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for SkipMovies<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        match (self.inner.resolve(dll, symbol), symbol) {
            (
                Resolution::Found {
                    address,
                    provenance: Provenance::Title,
                },
                ImportSymbol::Name { name, .. },
            ) => Resolution::Found {
                address: wrap(dll, name, address),
                provenance: Provenance::Title,
            },
            (found, _) => found,
        }
    }
}
