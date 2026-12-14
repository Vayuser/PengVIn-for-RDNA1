use std::alloc::Layout;
use std::collections::VecDeque;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) const SMALLEST: usize = 4 << 10;
pub(super) const LARGEST: usize = 16 << 20;
pub(super) const KEPT_BYTES: usize = 256 << 20;
const CLASSES: usize = (LARGEST / SMALLEST).trailing_zeros() as usize + 1;

/// Blocks kept, by class, and their bytes. First in, first out: the block whose grave just went is
/// the last of its class handed out again, so the kept bytes also stand between a grave's eviction
/// and the block's next owner.
struct Classes {
    free: [VecDeque<usize>; CLASSES],
    bytes: usize,
}

struct Store {
    kept: Mutex<Classes>,
    made: AtomicU64,
    taken: AtomicU64,
    kept_n: AtomicU64,
    freed: AtomicU64,
    limit: usize,
}

static STORE: Store = Store::new(KEPT_BYTES);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub made: u64,
    pub taken: u64,
    pub kept: u64,
    pub freed: u64,
    pub kept_bytes: u64,
}

pub fn counts() -> Counts {
    STORE.counts()
}

pub(super) fn capacity(len: usize) -> usize {
    if len > LARGEST {
        len
    } else {
        len.max(SMALLEST).next_power_of_two()
    }
}

fn class(cap: usize) -> Option<usize> {
    (cap.is_power_of_two() && (SMALLEST..=LARGEST).contains(&cap))
        .then(|| (cap / SMALLEST).trailing_zeros() as usize)
}

/// A block's layout: the allocator's own alignment, so a new block is `calloc`'s, as main's
/// buffer (`vec![0u8; len]`) was.
fn layout(cap: usize) -> Layout {
    Layout::from_size_align(cap, 16).expect("a block's layout")
}

pub(super) fn take(len: usize) -> *mut u8 {
    STORE.take(len)
}

pub(super) fn give(at: *mut u8, cap: usize) {
    STORE.give(at, cap)
}

impl Store {
    const fn new(limit: usize) -> Self {
        Self {
            kept: Mutex::new(Classes {
                free: [const { VecDeque::new() }; CLASSES],
                bytes: 0,
            }),
            made: AtomicU64::new(0),
            taken: AtomicU64::new(0),
            kept_n: AtomicU64::new(0),
            freed: AtomicU64::new(0),
            limit,
        }
    }

    fn lock(&self) -> pengvin_probe::MutexGuard<'_, Classes> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn counts(&self) -> Counts {
        Counts {
            made: self.made.load(Relaxed),
            taken: self.taken.load(Relaxed),
            kept: self.kept_n.load(Relaxed),
            freed: self.freed.load(Relaxed),
            kept_bytes: self.lock().bytes as u64,
        }
    }

    fn take(&self, len: usize) -> *mut u8 {
        let cap = capacity(len);
        let kept = class(cap).and_then(|c| {
            let mut k = self.lock();
            let at = k.free[c].pop_front()?;
            k.bytes -= cap;
            Some(at)
        });
        match kept {
            Some(at) => {
                self.taken.fetch_add(1, Relaxed);
                // SAFETY: a block of `cap >= len` bytes kept here, ours alone.
                unsafe { std::ptr::write_bytes(at as *mut u8, 0, len) };
                at as *mut u8
            }
            None => {
                self.made.fetch_add(1, Relaxed);
                // SAFETY: a layout of more than zero bytes.
                let at = unsafe { std::alloc::alloc_zeroed(layout(cap)) };
                if at.is_null() {
                    std::alloc::handle_alloc_error(layout(cap));
                }
                at
            }
        }
    }

    fn give(&self, at: *mut u8, cap: usize) {
        if let Some(c) = class(cap) {
            let mut k = self.lock();
            if k.bytes + cap <= self.limit {
                k.free[c].push_back(at as usize);
                k.bytes += cap;
                self.kept_n.fetch_add(1, Relaxed);
                return;
            }
        }
        self.freed.fetch_add(1, Relaxed);
        // SAFETY: `take`'s block of this layout, given back once.
        unsafe { std::alloc::dealloc(at, layout(cap)) };
    }
}
