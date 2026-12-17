//! Allocation identities shared by pager placement and DirectStorage admission.
//!
//! With a twin ([`PagerAllocations::set_twin`]) the arena is window A, the CPU's, and window B
//! shows the card the same pages at the same offsets. The title's streamed reads land in A while
//! its textures and buffers live at B, so a landing in A and a hand-out given back are told at B
//! too: a landing once, after it is told at its own address ([`PagerAllocations::landed`]), and a
//! return once its writers have drained ([`PagerAllocations::retire`], [`PagerAllocations::trim`]).

use std::{
    collections::BTreeMap,
    ops::Range,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Identifies a single hand-out even when its address is reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagerAllocation {
    at: usize,
    generation: u64,
}

/// Keeps one incarnation of an allocation alive through its last reader or writer.
#[derive(Debug)]
pub struct PagerAllocationHold(Arc<PagerAllocation>);

impl PagerAllocationHold {
    pub fn allocation(&self) -> PagerAllocation {
        *self.0
    }
}

struct Entry {
    end: usize,
    identity: Arc<PagerAllocation>,
    admitted_end: usize,
}

#[derive(Default)]
struct State {
    sealed: bool,
    entries: BTreeMap<usize, Entry>,
}

/// Bytes landed and bytes no longer handed out, each `(at, len)` in window B.
#[derive(Clone, Copy)]
pub(super) struct Notices {
    pub rewritten: fn(u64, u64),
    pub unmapped: fn(u64, u64),
}

impl Notices {
    const GPU: Self = Self {
        rewritten: pengvin_gpu::um::pager_landed,
        unmapped: pengvin_gpu::texture_unmapped,
    };
}

struct Twin {
    base: usize,
    notices: Notices,
}

/// The allocation table for one anonymous pager arena. The owner publishes
/// each committed hand-out before exposing its address to the title.
pub struct PagerAllocations {
    arena: Range<usize>,
    state: Mutex<State>,
    twin: OnceLock<Twin>,
    /// Landings and returns told at the twin too, since the start.
    told_twin: [AtomicU64; 2],
    cpu_views: AtomicU64,
}

impl PagerAllocations {
    pub fn new(arena: Range<usize>) -> Option<Self> {
        (arena.start < arena.end).then(|| Self {
            arena: {
                pengvin_gpu::footprint::note_range(arena.start as u64, arena.len() as u64, "stream pager window A");
                arena
            },
            state: Mutex::new(State::default()),
            twin: OnceLock::new(),
            told_twin: [const { AtomicU64::new(0) }; 2],
            cpu_views: AtomicU64::new(0),
        })
    }

    /// Names window B, which shows the card the arena's pages at the same offsets from `base`:
    /// landings in the arena and hand-outs given back are told there too. Set once, before the
    /// first hand-out. Refused for a second call and for a window that overlaps the arena (one
    /// shared window has no twin) or does not fit the address space.
    pub fn set_twin(&self, base: usize) -> bool {
        self.set_twin_telling(base, Notices::GPU)
    }

    pub(super) fn set_twin_telling(&self, base: usize, notices: Notices) -> bool {
        let Some(end) = base.checked_add(self.arena.len()) else {
            return false;
        };
        if base < self.arena.end && self.arena.start < end {
            return false;
        }
        let set = self.twin.set(Twin { base, notices }).is_ok();
        if set {
            pengvin_gpu::footprint::note_range(base as u64, self.arena.len() as u64, "stream pager window B");
        }
        set
    }

    /// The part of `range` inside the arena, at the same offsets in the twin.
    fn twin_of(&self, range: &Range<usize>) -> Option<(Range<usize>, Notices)> {
        let twin = self.twin.get()?;
        let start = range.start.max(self.arena.start);
        let end = range.end.min(self.arena.end);
        let at = |a: usize| twin.base + (a - self.arena.start);
        (start < end).then(|| (at(start)..at(end), twin.notices))
    }

    /// Bytes landed at `range`, told at their own address already: the part of them in the arena
    /// is told at the twin, once. Whether anything was told.
    pub(super) fn landed(&self, range: Range<usize>) -> bool {
        let Some((twin, notices)) = self.twin_of(&range) else {
            return false;
        };
        (notices.rewritten)(twin.start as u64, twin.len() as u64);
        self.told_twin[0].fetch_add(1, Ordering::Relaxed);
        true
    }

    /// The twin's range of the part of `[at, at + len)` inside the arena, if there is a twin.
    #[cfg(test)]
    fn twin_range(&self, at: usize, len: usize) -> Option<Range<usize>> {
        self.twin_of(&(at..at.checked_add(len)?)).map(|(twin, _)| twin)
    }

    /// The arena's address for `[at, at + len)` given wholly in the twin: the CPU view of the
    /// same pages, where a write by the CPU lands (the twin is the card's alone). Counted.
    pub(super) fn cpu_view(&self, at: usize, len: usize) -> Option<usize> {
        let twin = self.twin.get()?;
        let size = self.arena.end - self.arena.start;
        let end = at.checked_add(len)?;
        if at < twin.base || end > twin.base + size {
            return None;
        }
        self.cpu_views.fetch_add(1, Ordering::Relaxed);
        Some(self.arena.start + (at - twin.base))
    }

    /// How many destinations given in the twin were written at the arena instead.
    pub fn cpu_views(&self) -> u64 {
        self.cpu_views.load(Ordering::Relaxed)
    }

    /// How many landings and how many returns were told at the twin too.
    pub fn twin_notices(&self) -> [u64; 2] {
        self.told_twin
            .each_ref()
            .map(|n| n.load(Ordering::Relaxed))
    }

    /// A hand-out's bytes `range` went back: told at the twin, where the title's textures are.
    fn returned(&self, range: Range<usize>) {
        if let Some((twin, notices)) = self.twin_of(&range) {
            (notices.unmapped)(twin.start as u64, twin.len() as u64);
            self.told_twin[1].fetch_add(1, Ordering::Relaxed);
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn overlaps(&self, range: Range<usize>) -> bool {
        range.start < self.arena.end && self.arena.start < range.end
    }

    /// Publish a large block or one run of small slots. Its entire owned
    /// range must be disjoint from all live and retiring hand-outs.
    pub fn publish(&self, range: Range<usize>) -> Option<PagerAllocation> {
        if range.is_empty() || range.start < self.arena.start || range.end > self.arena.end {
            return None;
        }
        let mut state = self.lock();
        if state.sealed
            || state
                .entries
                .range(..range.end)
                .next_back()
                .is_some_and(|(_, entry)| entry.end > range.start)
        {
            return None;
        }
        let generation = NEXT_GENERATION
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .ok()?;
        let identity = PagerAllocation {
            at: range.start,
            generation,
        };
        state.entries.insert(
            range.start,
            Entry {
                end: range.end,
                identity: Arc::new(identity),
                admitted_end: range.end,
            },
        );
        Some(identity)
    }

    /// Resolve a current address at the placement or enqueue boundary. Every
    /// byte must lie in one live hand-out. Pass the returned hold, rather
    /// than the address alone, to any deferred consumer.
    pub fn hold_range(&self, range: Range<usize>) -> Option<PagerAllocationHold> {
        if range.is_empty() {
            return None;
        }
        let state = self.lock();
        if state.sealed {
            return None;
        }
        let (_, entry) = state.entries.range(..=range.start).next_back()?;
        (range.end <= entry.admitted_end).then(|| PagerAllocationHold(entry.identity.clone()))
    }

    /// Whether a hold (an accepted writer or an upload's reader) is still out on any hand-out
    /// overlapping `range`: what the title's pager asked of its per-page in-flight counts.
    pub fn busy(&self, range: Range<usize>) -> bool {
        let state = self.lock();
        state
            .entries
            .range(..range.end)
            .rev()
            .take_while(|(_, entry)| entry.end > range.start)
            .any(|(_, entry)| Arc::strong_count(&entry.identity) > 1)
    }

    /// Close the arena to every new hold and hand-out. Existing holds stay
    /// valid and the owner may drain them through normal retirement.
    pub fn seal(&self) {
        self.lock().sealed = true;
    }

    /// Close admission to the tail immediately. Existing holds may still use
    /// the old extent. The allocation owner must subsequently finish the
    /// trim or retirement before returning those bytes to the allocator.
    pub fn close_tail(&self, id: PagerAllocation, keep: usize) -> bool {
        let Some(end) = id.at.checked_add(keep) else {
            return false;
        };
        let mut state = self.lock();
        let Some(entry) = state.entries.get_mut(&id.at) else {
            return false;
        };
        if *entry.identity != id || end > entry.end {
            return false;
        }
        entry.admitted_end = entry.admitted_end.min(end);
        true
    }

    /// Shrink an allocation while keeping the prefix's identity. A hold may
    /// refer to the original extent, so finish only once those holds drain.
    pub fn trim(&self, id: PagerAllocation, keep: usize, release: impl FnOnce() -> bool) -> bool {
        keep != 0 && self.return_tail(id, keep, release)
    }

    /// Close admission and attempt to return the backing or slots. A live
    /// hold or refused return leaves the identity closed and unreusable.
    /// The callback runs under the admission lock and must not reenter it.
    /// A return is told at the twin after the lock is let go.
    pub fn retire(&self, id: PagerAllocation, release: impl FnOnce() -> bool) -> bool {
        self.return_tail(id, 0, release)
    }

    fn return_tail(
        &self,
        id: PagerAllocation,
        keep: usize,
        release: impl FnOnce() -> bool,
    ) -> bool {
        let Some(end) = id.at.checked_add(keep) else {
            return false;
        };
        let mut state = self.lock();
        let Some(entry) = state.entries.get_mut(&id.at) else {
            return false;
        };
        if *entry.identity != id || end > entry.end {
            return false;
        }
        entry.admitted_end = entry.admitted_end.min(end);
        if Arc::strong_count(&entry.identity) != 1 || !release() {
            return false;
        }
        let returned = end..entry.end;
        if keep == 0 {
            state.entries.remove(&id.at);
        } else {
            entry.end = end;
        }
        drop(state);
        self.returned(returned);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    #[test]
    fn pager_allocation_holds_small_slots_and_large_blocks_separately() {
        let table = PagerAllocations::new(0x10000..0x50000).unwrap();
        let small = table.publish(0x10000..0x11000).unwrap();
        let adjacent = table.publish(0x11000..0x12000).unwrap();
        let large = table.publish(0x20000..0x40000).unwrap();
        let writer = table.hold_range(0x10800..0x11000).unwrap();
        assert_eq!(writer.allocation(), small);
        assert!(table.hold_range(0x10800..0x11800).is_none());
        assert_eq!(
            table.hold_range(0x2f000..0x31000).unwrap().allocation(),
            large
        );
        assert!(!table.retire(small, || panic!("writer is still holding the slot")));
        assert!(table.hold_range(0x10000..0x10100).is_none());
        assert!(table.retire(adjacent, || true));

        drop(writer);
        assert!(!table.retire(small, || false));
        assert!(table.publish(0x10000..0x11000).is_none());
        assert!(table.retire(small, || true));
        let reused = table.publish(0x10000..0x11000).unwrap();
        assert_ne!(reused, small);
        assert!(!table.retire(small, || panic!("stale allocation identity")));
        assert_eq!(
            table.hold_range(0x10000..0x11000).unwrap().allocation(),
            reused
        );
    }

    #[test]
    fn a_destination_in_the_twin_is_written_at_the_arena() {
        let table = PagerAllocations::new(0x10000..0x20000).unwrap();
        assert_eq!(table.cpu_view(0x40000, 0x1000), None, "no twin yet");
        assert!(table.set_twin_telling(0x40000, Notices { rewritten: |_, _| {}, unmapped: |_, _| {} }));
        assert_eq!(table.cpu_view(0x40000, 0x1000), Some(0x10000));
        assert_eq!(table.cpu_view(0x4f000, 0x1000), Some(0x1f000));
        assert_eq!(table.cpu_view(0x4f000, 0x2000), None, "past the twin's end");
        assert_eq!(table.cpu_view(0x18000, 0x1000), None, "in the arena itself");
        assert_eq!(table.cpu_views(), 2);
    }

    #[test]
    fn a_range_is_busy_while_a_hold_on_a_hand_out_in_it_is_out() {
        let table = PagerAllocations::new(0x10000..0x50000).unwrap();
        table.publish(0x10000..0x11000).unwrap();
        table.publish(0x20000..0x30000).unwrap();
        assert!(!table.busy(0x10000..0x50000));
        let hold = table.hold_range(0x2f000..0x30000).unwrap();
        assert!(table.busy(0x28000..0x29000));
        assert!(table.busy(0x10000..0x20001));
        assert!(!table.busy(0x10000..0x20000));
        assert!(!table.busy(0x30000..0x40000));
        drop(hold);
        assert!(!table.busy(0x20000..0x30000));
    }

    #[test]
    fn pager_allocation_admission_waits_for_retirement_and_rejects_retired_address() {
        let table = PagerAllocations::new(0x10000..0x30000).unwrap();
        let id = table.publish(0x10000..0x20000).unwrap();
        std::thread::scope(|scope| {
            let (started, wait) = sync_channel(0);
            let (finished, outcome) = sync_channel(1);
            assert!(table.retire(id, || {
                let table = &table;
                scope.spawn(move || {
                    started.send(()).unwrap();
                    finished.send(table.hold_range(0x10000..0x10100)).unwrap();
                });
                wait.recv().unwrap();
                assert!(table.state.try_lock().is_err());
                true
            }));
            assert!(outcome.recv().unwrap().is_none());
        });
    }

    thread_local! {
        static TOLD: std::cell::RefCell<Vec<(&'static str, u64, u64)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    const RECORDED: Notices = Notices {
        rewritten: |at, len| TOLD.with(|t| t.borrow_mut().push(("landed", at, len))),
        unmapped: |at, len| TOLD.with(|t| t.borrow_mut().push(("returned", at, len))),
    };

    fn told() -> Vec<(&'static str, u64, u64)> {
        TOLD.with(|t| std::mem::take(&mut *t.borrow_mut()))
    }

    const A: usize = 0x10_0000;
    const B: usize = 0x80_0000;
    const WINDOW: usize = 0x10_0000;

    fn twinned() -> PagerAllocations {
        let table = PagerAllocations::new(A..A + WINDOW).unwrap();
        assert!(table.set_twin_telling(B, RECORDED));
        told();
        table
    }

    #[test]
    fn a_landing_in_window_a_is_told_once_at_its_twin_in_window_b() {
        let table = twinned();
        table.publish(A + 0x2_0000..A + 0x3_0000).unwrap();
        assert!(table.landed(A + 0x2_1000..A + 0x2_3000));
        assert_eq!(told(), [("landed", (B + 0x2_1000) as u64, 0x2000)]);
        assert_eq!(table.twin_notices(), [1, 0]);
        assert_eq!(
            table.twin_range(A + 0x2_1000, 0x2000),
            Some(B + 0x2_1000..B + 0x2_3000)
        );
    }

    #[test]
    fn a_landing_outside_the_windows_or_without_a_twin_tells_nothing_more() {
        let table = twinned();
        assert!(!table.landed(A - 0x1000..A));
        assert!(!table.landed(A + WINDOW..A + WINDOW + 0x1000));
        assert!(!table.landed(B..B + 0x1000));
        assert_eq!(table.twin_range(A + WINDOW, 0x1000), None);
        let lone = PagerAllocations::new(A..A + WINDOW).unwrap();
        assert!(!lone.landed(A..A + 0x1000));
        assert_eq!(told(), []);
        assert_eq!(table.twin_notices(), [0, 0]);
        assert_eq!(lone.twin_notices(), [0, 0]);
    }

    #[test]
    fn a_landing_across_a_hand_outs_end_is_told_whole_and_clipped_to_window_a() {
        let table = twinned();
        table.publish(A..A + 0x1_0000).unwrap();
        table.publish(A + 0x1_0000..A + 0x2_0000).unwrap();
        // Across the end of the first hand-out into the next: B mirrors A, one notice.
        assert!(table.landed(A + 0xf000..A + 0x1_2000));
        // Across the end of window A: only the part inside it has a twin.
        assert!(table.landed(A + WINDOW - 0x1000..A + WINDOW + 0x1000));
        // From below window A into it.
        assert!(table.landed(A - 0x1000..A + 0x800));
        assert_eq!(
            told(),
            [
                ("landed", (B + 0xf000) as u64, 0x3000),
                ("landed", (B + WINDOW - 0x1000) as u64, 0x1000),
                ("landed", B as u64, 0x800),
            ]
        );
        assert_eq!(table.twin_notices(), [3, 0]);
    }

    #[test]
    fn a_hand_out_given_back_is_told_at_its_twin_once_its_writers_drain() {
        let table = twinned();
        let block = table.publish(A + 0x4_0000..A + 0x6_0000).unwrap();
        let slots = table.publish(A..A + 0x4000).unwrap();

        let writer = table.hold_range(A + 0x4_0000..A + 0x4_1000).unwrap();
        assert!(!table.retire(block, || panic!("a writer still holds the block")));
        assert_eq!(told(), [], "nothing is told while a writer can still land");
        drop(writer);
        assert!(table.retire(block, || true));
        assert_eq!(told(), [("returned", (B + 0x4_0000) as u64, 0x2_0000)]);

        // A trim gives back only the tail; the prefix stays handed out.
        assert!(table.trim(slots, 0x1000, || true));
        assert_eq!(told(), [("returned", (B + 0x1000) as u64, 0x3000)]);
        // A refused return tells nothing.
        assert!(!table.retire(slots, || false));
        assert_eq!(told(), []);
        assert!(table.retire(slots, || true));
        assert_eq!(told(), [("returned", B as u64, 0x1000)]);
        assert_eq!(table.twin_notices(), [0, 3]);
    }

    #[test]
    fn a_twin_is_named_once_and_never_over_window_a() {
        let table = PagerAllocations::new(A..A + WINDOW).unwrap();
        assert!(!table.set_twin_telling(A, RECORDED), "one shared window has no twin");
        assert!(!table.set_twin_telling(A + WINDOW / 2, RECORDED));
        assert!(!table.set_twin_telling(A - WINDOW / 2, RECORDED));
        assert!(!table.set_twin_telling(usize::MAX - 0x1000, RECORDED));
        assert!(table.set_twin_telling(A + WINDOW, RECORDED), "adjacent is not overlapping");
        assert!(!table.set_twin_telling(B, RECORDED));
        let id = table.publish(A..A + 0x1000).unwrap();
        assert!(table.retire(id, || true));
        assert_eq!(told(), [("returned", (A + WINDOW) as u64, 0x1000)]);
    }
}
