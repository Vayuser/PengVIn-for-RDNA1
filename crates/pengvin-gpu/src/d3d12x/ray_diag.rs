//! The lowered BVH walk's counters, for a card without the console's ray instructions, while
//! `PENGVIN_RAY_DIAG` is set: what each of the title's walking programs asks of the nodes it names at
//! each of its walks, one node test in 256, read at the first present of each second and cleared. The
//! counters are in a cell of ours, the same in a precompile step and in the title (two processes; a
//! translated shader carries its block's address in it), so a cache one filled is right for the
//! other, and a shader with a block's address in it is another key.
//!
//! The walk of a program at a site counts in a block of its own, chosen from the program's id and the
//! site's offset with no registry (`pengvin_shader::spirv::ray_diag_site_block`). Word 30 of every
//! block is the runtime's switch: set, every node answers "missed", which shows what the hits give the
//! picture; `PENGVIN_RAY_DIAG_FORCE_PERIOD=<seconds>` turns it by turns.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use pengvin_probe::Mutex;
use pengvin_shader::spirv::{RAY_DIAG_BLOCK, RAY_DIAG_BLOCKS};

/// A cell of ours, below the typed accesses' counts (`card_formats`) and the ray-query null-TLAS
/// counter (`rq_null_tlas`).
const COUNTER: u64 = (1 << 37) - (36 << 20);
const _: () = assert!(RAY_DIAG_BLOCKS * RAY_DIAG_BLOCK <= 8 << 20);
/// The node tests so far and the most a window asks for, ten counts, the first ray's flag, then
/// what the window keeps of one box node and of one ray, plus Run 2b per-kind/t_den/null counters.
const WORDS: usize = 64;
const _: () = assert!(4 * WORDS as u64 <= RAY_DIAG_BLOCK);
const FORCE: usize = 30;
const LIVE_BOX: usize = 31;
/// The most a block counts a window: node tests enough (they are one in 256) for a site's walk to be
/// known, and no more atomics of ours than that in a second.
const ASKED: u32 = 200_000;
const COUNTS: [&str; 10] = [
    "tri",
    "tri_hit",
    "box16",
    "box32",
    "box_hit",
    "children_hit",
    "other_kind",
    "low_at",
    "w0_zero",
    "w0_miss",
];
static FORCES: AtomicU32 = AtomicU32::new(0);
static START: OnceLock<Instant> = OnceLock::new();

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PENGVIN_RAY_DIAG").is_some())
}

pub(crate) fn counter(target: &pengvin_shader::Target) -> Option<u64> {
    (on() && target.ray_nodes == pengvin_shader::RayNodes::Lowered).then_some(COUNTER)
}

/// What a walking program of this id carries into its translation: the cell, and the id above it.
pub(crate) fn packed(program: u32) -> u64 {
    COUNTER | (u64::from(program) << 40)
}

fn force_period() -> Option<u64> {
    std::env::var("PENGVIN_RAY_DIAG_FORCE_PERIOD").ok().and_then(|v| v.parse().ok())
}

fn force_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("PENGVIN_RAY_DIAG_FORCE").is_ok_and(|v| v == "1"))
}

static READY: OnceLock<bool> = OnceLock::new();
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

pub(crate) fn start() {
    if counter(&super::backend::shader_target()).is_none() {
        return;
    }

    READY.get_or_init(|| {
        let bytes = (RAY_DIAG_BLOCKS * RAY_DIAG_BLOCK) as usize;
        let made = crate::um::own_at(COUNTER as usize, bytes).is_some();
        if !made {
            tracing::error!(address = format!("{COUNTER:#x}"), "RAY_DIAG: the counters' cell cannot be made; the walk is not counted");
            return false;
        }
        unsafe { std::ptr::write_bytes(COUNTER as *mut u8, 0, bytes) };
        if force_always() {
            let base = COUNTER as *mut u32;
            let stride = (RAY_DIAG_BLOCK / 4) as usize;
            unsafe {
                for b in 0..RAY_DIAG_BLOCKS {
                    let at = base.add(b as usize * stride);
                    std::ptr::write_volatile(at.add(1), ASKED);
                    std::ptr::write_volatile(at.add(FORCE), 1);
                }
            }
        }
        tracing::info!(address = format!("{COUNTER:#x}"), blocks = RAY_DIAG_BLOCKS, force_always = force_always(), "RAY_DIAG: counting the lowered BVH walk");
        true
    });
}

pub(crate) fn report() {
    if READY.get() != Some(&true) {
        return;
    }

    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());

    let now = Instant::now();

    if last.is_some_and(|prev| now.duration_since(prev).as_millis() < 1000) {
        return;
    }

    *last = Some(now);
    let began = *START.get_or_init(|| now);
    let force = if force_always() {
        1
    } else {
        force_period().map_or(0, |period| ((now.duration_since(began).as_secs() / period) % 2 == 1) as u32)
    };
    let base = COUNTER as *mut u32;
    let stride = (RAY_DIAG_BLOCK / 4) as usize;
    let mut total = [0u32; WORDS];
    let mut rows = String::new();
    let mut details = String::new();
    let mut top = [0u32; WORDS];
    unsafe {
        for b in 0..RAY_DIAG_BLOCKS {
            let at = base.add(b as usize * stride);
            let v = std::ptr::read_volatile(at.cast::<[u32; WORDS]>());
            std::ptr::write_bytes(at as *mut u8, 0, 4 * WORDS);
            std::ptr::write_volatile(at.add(1), ASKED);
            std::ptr::write_volatile(at.add(FORCE), force);
            if v[0] < 3 {
                continue;
            }
            for k in [0, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, LIVE_BOX] {
                total[k] = total[k].wrapping_add(v[k]);
            }
            // A block: its counted tests, triangle tests of rays that go anywhere, hits, box tests,
            // boxes with a child hit, tests of other kinds; then the reach and the node's kind of
            // the ray the window kept.
            rows += &format!(
                " {}:{}/{}/{}/{}/{}/{}~{}:{}",
                b,
                v[0],
                v[2],
                v[3],
                v[4] + v[5],
                v[6],
                v[8],
                f32::from_bits(v[17]),
                v[29]
            );
            details += &format!(
                " {}:{}/{}/{}/{}/{}/{}/{}:{},{}:{},{}:{},{}:{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}/{}",
                b,
                v[0],
                v[2],
                v[3],
                v[4],
                v[5],
                v[6],
                v[32], v[36],
                v[33], v[37],
                v[34], v[38],
                v[35], v[39],
                v[40],
                v[41],
                v[42],
                v[43],
                v[44],
                v[45],
                v[46],
                v[47],
                v[48],
                v[49],
                v[50],
                v[51],
                v[52],
                v[53],
            );
            if v[0] > top[0] {
                top = v;
            }
        }
    }
    if force != FORCES.swap(force, Ordering::Relaxed) {
        tracing::info!(force, "RAY_DIAG switch");
    }

    let f = f32::from_bits;
    let counts = COUNTS
        .iter()
        .zip(total[2..12].iter())
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(
        tests = total[0],
        counts,
        live_box = total[LIVE_BOX],
        box_at = format!("{:#x}", (u64::from(top[14]) << 32) | u64::from(top[13])),
        box_w0 = format!("{:#010x}", top[15]),
        box_w4 = format!("{:#010x}", top[16]),
        ray_tmax = %f(top[17]),
        ray_origin = ?[f(top[18]), f(top[19]), f(top[20])],
        ray_dir = ?[f(top[21]), f(top[22]), f(top[23])],
        ray_inv = ?[f(top[24]), f(top[25]), f(top[26])],
        ray_at = format!("{:#x}", (u64::from(top[28]) << 32) | u64::from(top[27])),
        ray_kind = top[29],
        "RAY_DIAG counters"
    );
    tracing::info!(force, blocks = rows, "RAY_DIAG programs");
    tracing::info!(force, detail = details, "RAY_DIAG detail");
}
