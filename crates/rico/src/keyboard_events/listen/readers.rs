
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy)]
enum Route {
    Call,
    Jmp,
    Ptr,
}

/// The readers (image offsets); index = counter. The last is the aiming look component
/// (0x4232ca0), for reference (the normal one's entry, 0x98a67c, is the mouse turn's hook).
const LOOK_READERS: [usize; 33] = [
    0x4f2820, 0x7c8450, 0x954cf0, 0x954f70, 0xb60d00, 0xb69ce0, 0xc23f20, 0xda7b70, 0x129e990,
    0x1698080, 0x18a83f0, 0x2109040, 0x2819610, 0x2822a50, 0x283e7b0, 0x2c6b2f0, 0x2f8e290,
    0x2f8e380, 0x3085970, 0x35185c0, 0x3522e00, 0x3529ad0, 0x38209f0, 0x4228f80, 0x4229780,
    0x4263870, 0x4318630, 0x460bc30, 0x465f5d0, 0x4a20480, 0x52d2b30, 0x582b960, 0x4232ca0,
];
const LOOK_SITES: [(usize, Route, usize); 76] = [
    (0, Route::Call, 0x4f1be8),
    (1, Route::Call, 0x7c817f),
    (1, Route::Call, 0x103a28a),
    (1, Route::Call, 0x352e9c1),
    (2, Route::Call, 0x954613),
    (3, Route::Call, 0x954d58),
    (3, Route::Call, 0x352d0df),
    (3, Route::Call, 0x352d9c1),
    (3, Route::Call, 0x5d5bb18),
    (4, Route::Call, 0xb60cde),
    (4, Route::Call, 0x2251b6c),
    (4, Route::Call, 0x30853c6),
    (5, Route::Call, 0xb69ab7),
    (6, Route::Call, 0xc23190),
    (7, Route::Call, 0xda5aa5),
    (8, Route::Call, 0x129d612),
    (9, Route::Call, 0x1536cd1),
    (9, Route::Call, 0x169803d),
    (9, Route::Jmp, 0x1778686),
    (9, Route::Call, 0x1779029),
    (9, Route::Call, 0x2037388),
    (10, Route::Call, 0x18a5932),
    (11, Route::Call, 0x464a715),
    (12, Route::Call, 0x2815a80),
    (12, Route::Call, 0x281b022),
    (13, Route::Call, 0xb5fb96),
    (14, Route::Call, 0x38c4d46),
    (14, Route::Call, 0x4701c6a),
    (14, Route::Call, 0x4701edf),
    (15, Route::Call, 0x2c5b9c7),
    (16, Route::Call, 0x2f8dc2e),
    (17, Route::Call, 0x183081c),
    (17, Route::Call, 0x2026c95),
    (17, Route::Call, 0x2c4ff77),
    (17, Route::Call, 0x2f8e10e),
    (18, Route::Call, 0x30858b0),
    (19, Route::Call, 0x3515f24),
    (20, Route::Call, 0xa8aa6a),
    (20, Route::Call, 0x35227ba),
    (20, Route::Call, 0x38caa88),
    (21, Route::Jmp, 0x3529a51),
    (21, Route::Jmp, 0x352c38e),
    (22, Route::Ptr, 0x6511fa0),
    (23, Route::Call, 0x42295e4),
    (24, Route::Call, 0x422f2d4),
    (25, Route::Call, 0x4262529),
    (26, Route::Call, 0x2c3d872),
    (26, Route::Call, 0x2c5fab8),
    (26, Route::Call, 0x2c60263),
    (26, Route::Call, 0x2c60935),
    (26, Route::Call, 0x2c610b4),
    (26, Route::Call, 0x2c611ee),
    (26, Route::Call, 0x2c6122f),
    (26, Route::Call, 0x2c6133a),
    (26, Route::Call, 0x2c61791),
    (26, Route::Call, 0x2c6f44d),
    (26, Route::Call, 0x2c6f65b),
    (26, Route::Call, 0x2c6fb22),
    (26, Route::Call, 0x2c7015e),
    (26, Route::Call, 0x2c704be),
    (26, Route::Call, 0x2c704ff),
    (26, Route::Call, 0x2c706ef),
    (26, Route::Call, 0x4317e88),
    (27, Route::Ptr, 0x664cf50),
    (28, Route::Call, 0x465f4f2),
    (29, Route::Call, 0x4a20451),
    (29, Route::Call, 0x4a20826),
    (29, Route::Call, 0x4a208b9),
    (30, Route::Call, 0x4d87a4),
    (30, Route::Call, 0x4d8bb6),
    (30, Route::Call, 0x4d8c83),
    (30, Route::Call, 0x4d9617),
    (30, Route::Call, 0x4d9645),
    (31, Route::Call, 0x4ac6e26),
    (31, Route::Call, 0x582b5c2),
    (32, Route::Call, 0x20b9ad3),
];

static COUNTERS: AtomicUsize = AtomicUsize::new(0);
static PREVIOUS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// # Safety
/// Before the title runs; `base` is the mapped image.
pub(super) unsafe fn install(base: usize) {
    use crate::hooks::{STUB_DATA, patch, rel32, seal_stubs, stub_pages};
    let page = stub_pages(base) as usize;
    if page == 0 {
        tracing::warn!(target: "rico::listen", "listen: no page near the image; look readers not counted");
        return;
    }
    let counters = page + STUB_DATA;
    for (i, &func) in LOOK_READERS.iter().enumerate() {
        let stub = page + 16 * i;
        let (Some(c), Some(j)) = (
            rel32(stub + 8, counters + 8 * i),
            rel32(stub + 13, base + func),
        ) else {
            continue;
        };
        let mut code = vec![0xf0, 0x48, 0xff, 0x05];
        code.extend_from_slice(&c);
        code.push(0xe9);
        code.extend_from_slice(&j);
        // SAFETY: our own page, still writable, 16 bytes per stub.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len()) };
    }
    if !seal_stubs(page) {
        tracing::warn!(target: "rico::listen", "listen: the stubs' page could not be sealed; look readers not counted");
        return;
    }
    let mut skipped = 0;
    for &(t, route, site) in &LOOK_SITES {
        let at = base + site;
        let target = base + LOOK_READERS[t];
        let stub = page + 16 * t;
        let ok = match route {
            Route::Call | Route::Jmp => {
                let op = if matches!(route, Route::Call) {
                    0xe8
                } else {
                    0xe9
                };
                match (rel32(at + 5, target), rel32(at + 5, stub)) {
                    (Some(old), Some(new)) => {
                        let expect = [&[op][..], &old[..]].concat();
                        let code = [&[op][..], &new[..]].concat();
                        // SAFETY: a 5-byte branch of the title, checked before it is changed.
                        unsafe { patch(at, &expect, &code) }
                    }
                    _ => false,
                }
            }
            // SAFETY: an 8-byte pointer in the title's data, checked before it is changed.
            Route::Ptr => unsafe { patch(at, &target.to_le_bytes(), &stub.to_le_bytes()) },
        };
        if !ok {
            skipped += 1;
        }
    }
    COUNTERS.store(counters, Ordering::Relaxed);
    tracing::info!(
        target: "rico::listen",
        readers = LOOK_READERS.len(),
        routes = LOOK_SITES.len() - skipped,
        skipped,
        "listen: look readers counted"
    );
}

pub(super) fn log_round(round: u32) {
    let counters = COUNTERS.load(Ordering::Relaxed);
    if counters == 0 {
        return;
    }
    // SAFETY: our own counters, read as the stubs bump them (a count may be one call behind).
    let now: Vec<u64> = (0..LOOK_READERS.len())
        .map(|i| unsafe { std::ptr::read_volatile((counters + 8 * i) as *const u64) })
        .collect();
    let mut previous = PREVIOUS.lock().unwrap_or_else(|p| p.into_inner());
    previous.resize(now.len(), 0);
    let ran: Vec<String> = LOOK_READERS
        .iter()
        .zip(now.iter().zip(previous.iter()))
        .filter(|(_, (n, p))| n > p)
        .map(|(f, (n, p))| format!("{:#x}:{}", 0x1_4000_0000 + f, n - p))
        .collect();
    tracing::info!(target: "rico::listen", round, ran = %ran.join(" "), "listen: look readers since the previous Pause");
    *previous = now;
}
