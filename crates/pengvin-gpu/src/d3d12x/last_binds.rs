//! A fetch fault (`SQC (inst)`) names no work; these are the candidates.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Weak};

use pengvin_probe::Mutex;

const SLOTS: usize = 16;
const CLOSES: usize = 4;
const TOLD: usize = 32;
const RECORDING: u64 = u64::MAX;

#[derive(Default)]
struct Slot {
    handle: AtomicU64,
    at: AtomicU64,
    ids: [AtomicU64; 2],
}

#[derive(Default)]
pub(crate) struct Binds {
    slots: [Slot; SLOTS],
    next: AtomicUsize,
    recording: AtomicU64,
    closes: [[AtomicU64; 2]; CLOSES],
}

static LISTS: Mutex<Vec<Weak<Binds>>> = Mutex::new(Vec::new());

impl Binds {
    pub(crate) fn kept() -> Arc<Self> {
        let binds = Arc::new(Self::default());
        let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
        if lists.len().is_power_of_two() {
            lists.retain(|l| l.strong_count() > 0);
        }
        lists.push(Arc::downgrade(&binds));
        binds
    }

    pub(crate) fn began(&self) {
        self.recording.store(self.recording.load(Relaxed) + 1, Relaxed);
    }

    /// `handle` has its top bit clear: it carries `graphics` in the slot.
    pub(crate) fn bound(&self, handle: u64, graphics: bool, draws: u64, ids: [u32; 4]) {
        let n = self.next.load(Relaxed);
        let slot = &self.slots[n % SLOTS];
        slot.handle.store(handle | u64::from(graphics) << 63, Relaxed);
        slot.at.store(self.recording.load(Relaxed) << 32 | draws.min(u64::from(u32::MAX)), Relaxed);
        slot.ids[0].store(u64::from(ids[0]) | u64::from(ids[1]) << 32, Relaxed);
        slot.ids[1].store(u64::from(ids[2]) | u64::from(ids[3]) << 32, Relaxed);
        self.next.store(n + 1, Relaxed);
    }

    pub(crate) fn closed(&self, seq: u64) {
        let recording = self.recording.load(Relaxed);
        let close = &self.closes[recording as usize % CLOSES];
        close[0].store(recording, Relaxed);
        close[1].store(seq, Relaxed);
    }

    fn close_of(&self, recording: u64) -> Option<u64> {
        let close = &self.closes[recording as usize % CLOSES];
        if close[0].load(Relaxed) == recording {
            return Some(close[1].load(Relaxed));
        }
        (recording == self.recording.load(Relaxed)).then_some(RECORDING)
    }

    fn recent(&self, list: usize, out: &mut Vec<Recent>) {
        let end = self.next.load(Relaxed);
        for back in 0..end.min(SLOTS) {
            let s = &self.slots[(end - 1 - back) % SLOTS];
            let handle = s.handle.load(Relaxed);
            let at = s.at.load(Relaxed);
            let (a, b) = (s.ids[0].load(Relaxed), s.ids[1].load(Relaxed));
            let Some(closed) = self.close_of(at >> 32) else {
                continue;
            };
            out.push(Recent {
                closed,
                list,
                back,
                handle: handle & !(1 << 63),
                graphics: handle >> 63 != 0,
                draws: at & u64::from(u32::MAX),
                ids: [a as u32, (a >> 32) as u32, b as u32, (b >> 32) as u32],
            });
        }
    }
}

struct Recent {
    closed: u64,
    list: usize,
    back: usize,
    handle: u64,
    graphics: bool,
    draws: u64,
    ids: [u32; 4],
}

fn recent() -> Vec<Recent> {
    let lists: Vec<Arc<Binds>> = LISTS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    let mut out = Vec::new();
    for (list, binds) in lists.iter().enumerate() {
        binds.recent(list, &mut out);
    }
    out.sort_unstable_by(|a, b| b.closed.cmp(&a.closed).then(a.list.cmp(&b.list)).then(a.back.cmp(&b.back)));
    out
}

pub(crate) fn tell(why: &str) {
    let binds = recent();
    if binds.is_empty() {
        return;
    }
    let mut text = String::new();
    for b in binds.iter().take(TOLD) {
        let ids: Vec<String> = b.ids.iter().filter(|i| **i != 0).map(|i| format!("{i:08x}")).collect();
        let closed = if b.closed == RECORDING { "recording".to_owned() } else { format!("closed {}", b.closed) };
        text.push_str(&format!(
            "\n  {} {:#x} in list {} ({closed}) after {} of its draws: programs {}",
            if b.graphics { "graphics" } else { "compute " },
            b.handle,
            b.list,
            b.draws,
            ids.join("/")
        ));
    }
    tracing::error!(
        why,
        "device fault: the last {} of {} stage object binds the lists hold, newest close first:{text}",
        binds.len().min(TOLD),
        binds.len()
    );
}
