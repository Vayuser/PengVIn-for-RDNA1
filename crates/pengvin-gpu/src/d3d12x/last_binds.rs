//! A fetch fault (`SQC (inst)`) names no work; these are the candidates.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

const SLOTS: usize = 64;

struct Slot {
    handle: AtomicU64,
    draws: AtomicU64,
    ids: [AtomicU64; 2],
}

static RING: [Slot; SLOTS] = [const {
    Slot { handle: AtomicU64::new(0), draws: AtomicU64::new(0), ids: [AtomicU64::new(0), AtomicU64::new(0)] }
}; SLOTS];
static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn bound(id: super::objects::BoundId, graphics: bool, ids: [u32; 4]) {
    note(id.word(), graphics, ids);
}

/// `handle` has its top bit clear: it carries `graphics` in the slot.
fn note(handle: u64, graphics: bool, ids: [u32; 4]) {
    let slot = &RING[NEXT.fetch_add(1, Relaxed) % SLOTS];
    slot.handle
        .store(handle | u64::from(graphics) << 63, Relaxed);
    slot.draws.store(super::drawn(), Relaxed);
    slot.ids[0].store(u64::from(ids[0]) | u64::from(ids[1]) << 32, Relaxed);
    slot.ids[1].store(u64::from(ids[2]) | u64::from(ids[3]) << 32, Relaxed);
}

pub(crate) fn recent() -> Vec<(u64, bool, u64, [u32; 4])> {
    let end = NEXT.load(Relaxed);
    (0..end.min(SLOTS))
        .map(|back| &RING[(end - 1 - back) % SLOTS])
        .map(|s| {
            let handle = s.handle.load(Relaxed);
            let (a, b) = (s.ids[0].load(Relaxed), s.ids[1].load(Relaxed));
            (
                handle & !(1 << 63),
                handle >> 63 != 0,
                s.draws.load(Relaxed),
                [a as u32, (a >> 32) as u32, b as u32, (b >> 32) as u32],
            )
        })
        .collect()
}

pub(crate) fn tell(why: &str) {
    let binds = recent();
    if binds.is_empty() {
        return;
    }
    let mut text = String::new();
    for (handle, graphics, draws, ids) in binds.iter().take(32) {
        let ids: Vec<String> = ids
            .iter()
            .filter(|i| **i != 0)
            .map(|i| format!("{i:08x}"))
            .collect();
        text.push_str(&format!(
            "\n  {} {handle:#x} after {draws} draws: programs {}",
            if *graphics { "graphics" } else { "compute " },
            ids.join("/")
        ));
    }
    tracing::error!(
        why,
        "device fault: the last {} of {} stage object binds, newest first:{text}",
        binds.len().min(32),
        binds.len()
    );
}
