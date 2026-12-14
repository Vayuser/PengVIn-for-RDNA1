use std::collections::BTreeMap;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::vk::context::VkContext;
use crate::vk::ffi::*;

const AS_OFFSET_ALIGN: u64 = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Note {
    Backing { va: u64, len: u64 },
    Free { va: u64 },
}

/// A note that finds the queue full is lost and marks it overflowed: it may have been a [`Note::Free`], so the drain drops every block.
const NOTE_ROOM: usize = 16;

pub struct Applied<B> {
    pub ended: Vec<Block<B>>,
    pub dropped: Vec<Block<B>>,
}

struct Queue {
    len: usize,
    overflowed: bool,
    notes: [Note; NOTE_ROOM],
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Drain {
    pub notes: Vec<Note>,
    pub overflowed: bool,
}

impl Queue {
    const fn new() -> Self {
        Self { len: 0, overflowed: false, notes: [Note::Free { va: 0 }; NOTE_ROOM] }
    }

    fn push(&mut self, note: Note) -> bool {
        if self.len == NOTE_ROOM {
            self.overflowed = true;
            return false;
        }
        self.notes[self.len] = note;
        self.len += 1;
        true
    }

    fn take(&mut self) -> Drain {
        let drain = Drain { notes: self.notes[..self.len].to_vec(), overflowed: self.overflowed };
        self.len = 0;
        self.overflowed = false;
        drain
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static LOST: AtomicU64 = AtomicU64::new(0);

fn push(note: Note) {
    // A poisoned queue is still a queue: the title's thread does not unwind through this.
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if !queue.push(note) {
        LOST.fetch_add(1, Ordering::Relaxed);
    }
}

/// Takes only the queue's lock, a leaf: no other lock is taken under it.
pub(crate) fn take_notes() -> Drain {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).take()
}

pub(crate) fn notes_lost() -> u64 {
    LOST.load(Ordering::Relaxed)
}

/// Runs on the title's thread: writes a fixed queue, takes no other lock and allocates nothing.
pub fn note_backing(va: u64, len: u64) {
    if va == 0 || len == 0 || super::STANDS_IN.get() == Some(false) {
        return;
    }
    push(Note::Backing { va, len });
}

pub fn note_free(va: u64) {
    if va == 0 || super::STANDS_IN.get() == Some(false) {
        return;
    }
    push(Note::Free { va });
}

pub struct BlockBuf {
    ctx: &'static VkContext,
    pub(crate) buffer: VkBuffer,
    pub(crate) va: u64,
}

// SAFETY: a handle and plain numbers; its lifetime is governed by the `Arc`s that hold it and
// by the retire lag.
unsafe impl Send for BlockBuf {}
unsafe impl Sync for BlockBuf {}

impl Drop for BlockBuf {
    fn drop(&mut self) {
        // SAFETY: the buffer is ours; every structure in it holds this `Arc`, so none is left.
        unsafe { (self.ctx.dev.destroy_buffer)(self.ctx.device, self.buffer, std::ptr::null()) };
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub kind: &'static str,
    pub detail: String,
}

impl Refusal {
    fn new(kind: &'static str, detail: String) -> Self {
        Self { kind, detail }
    }
}

impl BlockBuf {
    pub(crate) fn make(ctx: &'static VkContext, va: u64, len: u64) -> Result<Self, Refusal> {
        if !va.is_multiple_of(AS_OFFSET_ALIGN) {
            return Err(Refusal::new("unaligned", format!("block {va:#x} is not {AS_OFFSET_ALIGN}-byte aligned")));
        }
        let buffer = crate::um::addressed_buffer(ctx, len)
            .ok_or_else(|| Refusal::new("no buffer", format!("no buffer of {len}B for block {va:#x}")))?;
        let destroy = |why: Refusal| {
            // SAFETY: `buffer` is ours, unbound or bound, and nothing has used it.
            unsafe { (ctx.dev.destroy_buffer)(ctx.device, buffer, std::ptr::null()) };
            Err(why)
        };
        let mut needs = VkMemoryRequirements::default();
        // SAFETY: `buffer` is a live buffer of `ctx`'s device; `needs` is written by the call.
        unsafe { (ctx.dev.get_buffer_memory_requirements)(ctx.device, buffer, &mut needs) };
        // The bind takes `needs.size` from the offset, which may pass `len`: the window has to
        // hold that much.
        let Some((memory, offset, kind)) = crate::um::identity_memory_at(va, needs.size.max(len)) else {
            return destroy(Refusal::new(
                "no identity window",
                format!("block {va:#x} ({:#x} bytes bound) is not inside one identity window", needs.size.max(len)),
            ));
        };
        if needs.memoryTypeBits & (1 << kind) == 0 {
            return destroy(Refusal::new(
                "memory type",
                format!("block {va:#x}: the identity memory type {kind} does not suit the buffer"),
            ));
        }
        if needs.alignment == 0 || !offset.is_multiple_of(needs.alignment) {
            return destroy(Refusal::new(
                "offset alignment",
                format!(
                    "block {va:#x}: offset {offset:#x} in its window is not a multiple of the buffer's alignment {:#x}",
                    needs.alignment
                ),
            ));
        }
        // SAFETY: `memory` is the identity memory, live for the process; `offset + needs.size`
        // is inside it (checked above) and `offset` meets the buffer's alignment and type.
        let bound = unsafe { (ctx.dev.bind_buffer_memory)(ctx.device, buffer, memory, offset) };
        if bound != VK_SUCCESS {
            return destroy(Refusal::new("bind", format!("block {va:#x}: binding at {offset:#x} gave {bound}")));
        }
        let info = VkBufferDeviceAddressInfo {
            sType: VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
            pNext: std::ptr::null(),
            buffer,
        };
        // SAFETY: `buffer` is bound and was made with device-address usage.
        let address = unsafe { (ctx.dev.get_buffer_device_address)(ctx.device, &info) };
        if address != va {
            return destroy(Refusal::new(
                "device address",
                format!("block {va:#x}: its buffer's device address is {address:#x}"),
            ));
        }
        Ok(Self { ctx, buffer, va })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::enum_variant_names,
    reason = "keeps Made::Made stable while open PRs touch host_rt/mod.rs"
)]
pub(crate) enum Made<B> {
    Pending,
    Made(B),
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Block<B> {
    pub va: u64,
    pub len: u64,
    pub made: Made<B>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    Outside,
    Straddle,
    Unmade,
    Made { va: u64 },
}

#[derive(Debug)]
pub(crate) struct Blocks<B> {
    map: BTreeMap<u64, Block<B>>,
}

impl<B> Default for Blocks<B> {
    fn default() -> Self {
        Self { map: BTreeMap::new() }
    }
}

impl<B> Blocks<B> {
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn apply(&mut self, note: Note) -> Vec<Block<B>> {
        match note {
            Note::Backing { va, len } => {
                let Some(end) = va.checked_add(len).filter(|_| len != 0) else {
                    return Vec::new();
                };
                let ended = self.remove_overlapping(va, end);
                self.map.insert(va, Block { va, len, made: Made::Pending });
                ended
            }
            Note::Free { va } => self.map.remove(&va).into_iter().collect(),
        }
    }

    /// On overflow every block is dropped from the table, not ended: its structures keep their own buffers over identity memory.
    pub fn apply_all(&mut self, drain: Drain) -> Applied<B> {
        let ended = drain.notes.into_iter().flat_map(|note| self.apply(note)).collect();
        let dropped = if drain.overflowed { std::mem::take(&mut self.map).into_values().collect() } else { Vec::new() };
        Applied { ended, dropped }
    }

    /// A partial release leaves the block: its buffer only aliases identity memory, which stays; the title's free ends it.
    pub fn release(&mut self, start: u64, len: u64) -> Vec<Block<B>> {
        let Some(end) = start.checked_add(len).filter(|_| len != 0) else {
            return Vec::new();
        };
        let vas: Vec<u64> = self
            .map
            .range(start..end)
            .filter(|(va, block)| va.checked_add(block.len).is_some_and(|block_end| block_end <= end))
            .map(|(&va, _)| va)
            .collect();
        vas.into_iter().filter_map(|va| self.map.remove(&va)).collect()
    }

    fn remove_overlapping(&mut self, start: u64, end: u64) -> Vec<Block<B>> {
        let vas: Vec<u64> = self
            .map
            .range(..end)
            .filter(|(va, block)| va.saturating_add(block.len) > start)
            .map(|(&va, _)| va)
            .collect();
        vas.into_iter().filter_map(|va| self.map.remove(&va)).collect()
    }

    pub fn find(&self, dest: u64, size: u64) -> Found {
        let end = dest.saturating_add(size.max(1));
        if let Some((&va, block)) = self.map.range(..=dest).next_back()
            && dest < va.saturating_add(block.len)
        {
            return if end > va.saturating_add(block.len) {
                Found::Straddle
            } else if !(dest - va).is_multiple_of(AS_OFFSET_ALIGN) {
                // Not a place for a structure of ours: left to the identity path, which says so.
                Found::Unmade
            } else {
                match block.made {
                    Made::Made(_) => Found::Made { va },
                    Made::Pending | Made::Refused => Found::Unmade,
                }
            };
        }
        match self.map.range(dest.saturating_add(1)..end).next() {
            Some(_) => Found::Straddle,
            None => Found::Outside,
        }
    }

    pub fn get(&self, va: u64) -> Option<&B> {
        match &self.map.get(&va)?.made {
            Made::Made(buffer) => Some(buffer),
            _ => None,
        }
    }

    pub fn has_pending(&self) -> bool {
        self.map.values().any(|block| matches!(block.made, Made::Pending))
    }

    pub fn pending(&self) -> Vec<(u64, u64)> {
        self.map
            .iter()
            .filter(|(_, block)| matches!(block.made, Made::Pending))
            .map(|(&va, block)| (va, block.len))
            .collect()
    }

    pub fn made(&mut self, va: u64, made: Made<B>) -> bool {
        match self.map.get_mut(&va) {
            Some(block) if matches!(block.made, Made::Pending) => {
                block.made = made;
                true
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placement {
    Pool,
    Block { va: u64 },
    Identity { straddle: bool },
}

pub(crate) fn place(rehydrate: bool, in_place_mode: bool, found: Found) -> Placement {
    if rehydrate || !in_place_mode {
        return Placement::Pool;
    }
    match found {
        Found::Made { va } => Placement::Block { va },
        Found::Straddle => Placement::Identity { straddle: true },
        Found::Outside | Found::Unmade => Placement::Identity { straddle: false },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Map = Blocks<u32>;

    fn backing(va: u64, len: u64) -> Note {
        Note::Backing { va, len }
    }

    fn made(map: &mut Map, va: u64, len: u64) {
        map.apply(backing(va, len));
        assert!(map.made(va, Made::Made(7)));
    }

    #[test]
    fn a_range_is_found_at_the_blocks_base_its_last_byte_and_just_past_it() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        assert_eq!(map.find(0x1000, 0x100), Found::Made { va: 0x1000 }, "at the base");
        assert_eq!(map.find(0x1f00, 0x100), Found::Made { va: 0x1000 }, "ending on the end");
        assert_eq!(map.find(0x1000, 0x1000), Found::Made { va: 0x1000 }, "the whole block");
        assert_eq!(map.find(0x1f00, 0x101), Found::Straddle, "one byte past the end");
        assert_eq!(map.find(0x2000, 0x100), Found::Outside, "at the end");
        assert_eq!(map.find(0xf00, 0x100), Found::Outside, "ending on the base");
        assert_eq!(map.find(0xf00, 0x101), Found::Straddle, "one byte into the block from below");
        assert_eq!(map.find(0x100, 0x100), Found::Outside);
    }

    #[test]
    fn a_range_that_swallows_a_block_straddles_it() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x100);
        assert_eq!(map.find(0x800, 0x1000), Found::Straddle);
    }

    #[test]
    fn no_blocks_and_an_empty_range_find_nothing_odd() {
        let mut map = Map::default();
        assert_eq!(map.find(0x1000, 0x100), Found::Outside);
        made(&mut map, 0x1000, 0x1000);
        assert_eq!(map.find(0x1100, 0), Found::Made { va: 0x1000 }, "an empty range counts as one byte");
        assert_eq!(map.find(0x2000, 0), Found::Outside);
        assert_eq!(map.find(u64::MAX, u64::MAX), Found::Outside, "no overflow");
    }

    #[test]
    fn two_blocks_are_told_apart_and_a_range_across_their_gap_straddles() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        map.apply(backing(0x4000, 0x1000));
        assert_eq!(map.find(0x1000, 0x100), Found::Made { va: 0x1000 });
        assert_eq!(map.find(0x4000, 0x100), Found::Unmade, "the second has no buffer yet");
        assert_eq!(map.find(0x3000, 0x100), Found::Outside, "in the gap");
        assert_eq!(map.find(0x3f00, 0x200), Found::Straddle, "into the second");
        assert_eq!(map.find(0x1f00, 0x2200), Found::Straddle, "out of the first, over the gap");
    }

    #[test]
    fn a_structure_off_the_alignment_of_a_structure_is_left_to_the_identity_path() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        assert_eq!(map.find(0x1080, 0x100), Found::Unmade);
    }

    #[test]
    fn a_block_waits_for_its_buffer_and_a_refused_one_is_not_tried_again() {
        let mut map = Map::default();
        map.apply(backing(0x1000, 0x1000));
        assert_eq!(map.pending(), vec![(0x1000, 0x1000)]);
        assert_eq!(map.find(0x1000, 0x100), Found::Unmade);
        assert!(map.made(0x1000, Made::Refused));
        assert!(map.pending().is_empty());
        assert!(!map.made(0x1000, Made::Made(1)), "a refusal stands");
        assert_eq!(map.find(0x1000, 0x100), Found::Unmade);
        assert!(!map.made(0x9000, Made::Refused), "no block there");
        assert_eq!(map.get(0x1000), None);
    }

    #[test]
    fn a_free_ends_the_block_that_starts_at_its_address_and_no_other() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        assert!(map.apply(Note::Free { va: 0x1100 }).is_empty(), "inside, not at the start");
        assert!(map.apply(Note::Free { va: 0x9000 }).is_empty());
        assert_eq!(map.len(), 1);
        let ended = map.apply(Note::Free { va: 0x1000 });
        assert_eq!(ended, vec![Block { va: 0x1000, len: 0x1000, made: Made::Made(7) }]);
        assert_eq!(map.find(0x1000, 0x100), Found::Outside);
        assert_eq!(map.len(), 0);
    }

    #[test]
    fn a_new_block_replaces_those_it_overlaps() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        made(&mut map, 0x3000, 0x1000);
        made(&mut map, 0x8000, 0x1000);
        let ended = map.apply(backing(0x1800, 0x2000));
        assert_eq!(ended.len(), 2);
        assert_eq!(map.len(), 2, "the new one and the far one stand");
        assert_eq!(map.find(0x1800, 0x100), Found::Unmade, "the new one, pending");
        assert_eq!(map.find(0x1000, 0x100), Found::Outside, "the first is gone");
        assert_eq!(map.find(0x8000, 0x100), Found::Made { va: 0x8000 });
        assert_eq!(map.apply(backing(0x1800, 0x2000)).len(), 1);
        assert!(map.apply(backing(0x9000, 0)).is_empty());
        assert_eq!(map.len(), 2);
        assert!(map.apply(backing(u64::MAX, 0x10)).is_empty(), "past the top of the space");
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn a_release_ends_only_the_blocks_it_covers_whole() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        made(&mut map, 0x3000, 0x1000);
        assert!(map.release(0x2000, 0x1000).is_empty(), "between, touching both ends");
        assert!(map.release(0x2000, 0).is_empty());
        assert!(map.release(0x1fff, 1).is_empty(), "the last byte of the first");
        assert!(map.release(0x1000, 0xfff).is_empty(), "all of the first but its last byte");
        assert!(map.release(0x1001, 0x1000).is_empty(), "past its start");
        assert_eq!(map.len(), 2);
        assert_eq!(map.release(0x1000, 0x1000).len(), 1, "the first, exactly");
        assert_eq!(map.len(), 1);
        assert_eq!(map.release(0x0, u64::MAX).len(), 1, "everything");
        assert_eq!(map.len(), 0);
    }

    #[test]
    fn eight_pairs_then_a_lost_free_leave_no_block_standing() {
        let mut map = Map::default();
        made(&mut map, 0x10_0000, 0x1000);
        let mut queue = Queue::new();
        for i in 0..8u64 {
            let va = 0x20_0000 + i * 0x1_0000;
            queue.push(backing(va, 0x1000));
            queue.push(Note::Free { va });
        }
        assert!(!queue.push(backing(0x90_0000, 0x1000)));
        assert!(!queue.push(Note::Free { va: 0x10_0000 }), "the old block's free is lost");
        let applied = map.apply_all(queue.take());
        assert_eq!(map.len(), 0, "nothing stands on the word of a queue that lost a note");
        assert!(
            applied.dropped.iter().any(|b| b.va == 0x10_0000 && b.made == Made::Made(7)),
            "dropped, not ended: its structures stay as they stood before blocks"
        );
        assert!(applied.ended.iter().all(|b| b.va != 0x10_0000));
        assert_eq!(map.find(0x10_0000, 0x100), Found::Outside);
    }

    #[test]
    fn a_drain_that_lost_nothing_keeps_the_blocks_it_did_not_end() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        made(&mut map, 0x4000, 0x1000);
        let drain = Drain { notes: vec![Note::Free { va: 0x1000 }, backing(0x8000, 0x1000)], overflowed: false };
        let applied = map.apply_all(drain);
        assert_eq!(applied.ended.iter().map(|b| b.va).collect::<Vec<_>>(), vec![0x1000]);
        assert!(applied.dropped.is_empty());
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn an_ended_block_names_the_range_its_structures_lie_in() {
        let mut map = Map::default();
        made(&mut map, 0x1000, 0x1000);
        made(&mut map, 0x3000, 0x2000);
        let freed = map.apply(Note::Free { va: 0x1000 });
        assert_eq!((freed[0].va, freed[0].len), (0x1000, 0x1000));
        let replaced = map.apply(backing(0x4000, 0x100));
        assert_eq!((replaced[0].va, replaced[0].len), (0x3000, 0x2000), "the whole old block, not the overlap");
        let released = map.release(0x0, u64::MAX);
        assert_eq!((released[0].va, released[0].len), (0x4000, 0x100));
    }

    #[test]
    fn a_release_after_the_drain_ends_the_block_an_older_take_made() {
        let mut map = Map::default();
        let mut queue = Queue::new();
        queue.push(backing(0x1000, 0x1000));
        map.apply_all(queue.take());
        assert_eq!(map.release(0x0, 0x10_0000).len(), 1);
        assert_eq!(map.len(), 0);
        let mut queue = Queue::new();
        queue.push(backing(0x1000, 0x1000));
        assert!(map.release(0x0, 0x10_0000).is_empty());
        map.apply_all(queue.take());
        assert_eq!(map.len(), 1, "why the engine drains before it releases");
    }
}
