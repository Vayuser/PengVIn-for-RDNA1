use std::sync::atomic::{AtomicI32, Ordering};

const PUSH_UNLOCK: usize = 0x43c_3cc8;
const UNLOCK: usize = 0x4e9_b630;
const RING: usize = 0x9c3_ba30;
const LOCK: usize = 0x9c3_be30;
const PUSHED: usize = 0x9c3_be48;
const TAKEN: usize = 0x9c3_be4c;
const QUEUED: usize = 0x9c3_be50;
const JOBS: usize = 0x9c3_be60;
const SPARE: usize = 0x9c3_d7ec;
const SLOT_BYTES: usize = 48;
const CAPACITY: usize = 128;
const LIGHTING: u32 = 1;
const MIN_SPARE: i32 = 16;

unsafe fn prioritize(base: usize) {
    let read = |offset: usize| unsafe { *((base + offset) as *const u32) as usize };
    let count = read(QUEUED);
    let tail = read(PUSHED);
    let taken = read(TAKEN);
    if !(2..=CAPACITY).contains(&count) || taken >= CAPACITY || tail != (taken + count) % CAPACITY {
        return;
    }
    let ring = unsafe { &mut *((base + RING) as *mut [usize; CAPACITY]) };
    let job = ring[tail];
    let index = job.wrapping_sub(base + JOBS);
    if index >= CAPACITY * SLOT_BYTES
        || !index.is_multiple_of(SLOT_BYTES)
        || unsafe { *((job + 8) as *const u32) } != LIGHTING
    {
        return;
    }
    let spare = unsafe { &*((base + SPARE) as *const AtomicI32) };
    if spare.load(Ordering::Relaxed) < MIN_SPARE {
        return;
    }
    let at = |i: usize| (taken + i) % CAPACITY;
    if (1..count).any(|i| ring[at(i)] == 0) {
        return;
    }
    for i in (2..=count).rev() {
        ring[at(i)] = ring[at(i - 1)];
    }
    ring[at(1)] = job;
}

extern "win64" fn release(lock: usize) {
    let base = lock - LOCK;
    unsafe { prioritize(base) };
    let unlock: extern "win64" fn(usize) = unsafe { std::mem::transmute(base + UNLOCK) };
    unlock(lock);
}

/// # Safety
///
/// `base` and `size` must describe the loaded title image identified by `hash`. Install before
/// its recording threads start and keep the image mapped until those threads have stopped.
pub unsafe fn install(base: usize, size: usize, hash: &str) -> std::io::Result<()> {
    if super::for_build(hash).is_none() || size < SPARE + 4 {
        return Err(std::io::Error::other(
            "lighting first needs the retail build",
        ));
    }
    let site = (PUSH_UNLOCK, UNLOCK, release as *const () as usize);
    unsafe { crate::near::redirect_calls(base, size, &[site]) }
}
