
use std::collections::{BTreeMap, BTreeSet, HashMap, btree_map::Entry};

use super::{PAGE, Segment};

const BLOCK: u64 = 1 << 16;
const BLOCK_PAGES: usize = (BLOCK / PAGE) as usize;

const CHUNK: usize = 512;

const NONE: u32 = u32::MAX;

const ZERO: u32 = u32::MAX - 1;

static ZEROS: [u8; PAGE as usize] = [0; PAGE as usize];

#[derive(Clone, Copy, Default)]
struct Slot {
    pool: u64,
    offset: u64,
    holders: u32,
}

const LEAF_PAGES: u64 = u64::BITS as u64;
const LEAF_BYTES: u64 = PAGE * LEAF_PAGES;

struct Leaf {
    slots: Box<[u32; LEAF_PAGES as usize]>,
    // Only set bits own slots. A removed page can leave a stale slot number.
    present: u64,
}

#[derive(Default)]
struct Sent {
    leaves: BTreeMap<u64, Leaf>,
    // Keep unaligned addresses distinct from the aligned page containing them.
    unaligned: BTreeMap<u64, u32>,
    aligned_len: usize,
}

impl Sent {
    fn get(&self, page: u64) -> Option<u32> {
        if !page.is_multiple_of(PAGE) {
            return self.unaligned.get(&page).copied();
        }
        let leaf = self.leaves.get(&(page / LEAF_BYTES))?;
        let i = page % LEAF_BYTES / PAGE;
        (leaf.present & (1 << i) != 0).then(|| leaf.slots[i as usize])
    }

    fn insert(&mut self, page: u64, slot: u32) -> Option<u32> {
        if !page.is_multiple_of(PAGE) {
            return self.unaligned.insert(page, slot);
        }
        let leaf = self
            .leaves
            .entry(page / LEAF_BYTES)
            .or_insert_with(|| Leaf {
                slots: Box::new([NONE; LEAF_PAGES as usize]),
                present: 0,
            });
        let i = page % LEAF_BYTES / PAGE;
        let old = std::mem::replace(&mut leaf.slots[i as usize], slot);
        if leaf.present & (1 << i) != 0 {
            return Some(old);
        }
        leaf.present |= 1 << i;
        self.aligned_len += 1;
        None
    }

    fn remove(&mut self, page: u64) -> Option<u32> {
        if !page.is_multiple_of(PAGE) {
            return self.unaligned.remove(&page);
        }
        let Entry::Occupied(mut entry) = self.leaves.entry(page / LEAF_BYTES) else {
            return None;
        };
        let leaf = entry.get_mut();
        let i = page % LEAF_BYTES / PAGE;
        if leaf.present & (1 << i) == 0 {
            return None;
        }
        let old = leaf.slots[i as usize];
        leaf.present &= !(1 << i);
        self.aligned_len -= 1;
        if leaf.present == 0 {
            entry.remove();
        }
        Some(old)
    }

    fn over(&self, at: u64, end: Option<u64>) -> impl Iterator<Item = u64> + '_ {
        use std::ops::Bound::{Excluded, Included, Unbounded};

        let limit = end.unwrap_or(u64::MAX);
        let mut aligned = self
            .leaves
            .range(at / LEAF_BYTES..limit.div_ceil(LEAF_BYTES))
            .flat_map(move |(&key, leaf)| {
                let base = key * LEAF_BYTES;
                let mut bits = leaf.present;
                std::iter::from_fn(move || {
                    if bits == 0 {
                        return None;
                    }
                    let page = base + u64::from(bits.trailing_zeros()) * PAGE;
                    bits &= bits - 1;
                    Some(page)
                })
            })
            .filter(move |&page| page >= at && page < limit)
            .peekable();
        let mut other = self
            .unaligned
            .range((Included(at), end.map_or(Unbounded, Excluded)))
            .map(|(&page, _)| page)
            .peekable();
        std::iter::from_fn(move || match (aligned.peek(), other.peek()) {
            (Some(a), Some(b)) if b < a => other.next(),
            (Some(_), _) => aligned.next(),
            _ => other.next(),
        })
    }
}

#[derive(Default)]
pub(super) struct Shadows {
    sent: Sent,
    made: HashMap<(u64, u64), [u32; BLOCK_PAGES]>,
    chunks: Vec<Option<Box<[u8]>>>,
    spare: Option<usize>,
    live: Vec<u32>,
    slots: Vec<Slot>,
    free: BTreeSet<u32>,
    copies: usize,
    zeros: usize,
}

pub(super) fn zero(bytes: &[u8]) -> bool {
    let (words, rest) = bytes.as_chunks::<8>();
    words.iter().all(|&word| u64::from_ne_bytes(word) == 0) && rest.iter().all(|&b| b == 0)
}

fn place(pool: u64, offset: u64) -> ((u64, u64), usize) {
    ((pool, offset / BLOCK), (offset % BLOCK / PAGE) as usize)
}

impl Shadows {
    pub fn contains(&self, page: u64) -> bool {
        self.slot(page).is_some()
    }

    pub fn get(&self, page: u64) -> Option<&[u8]> {
        self.slot(page).map(|slot| self.bytes(slot))
    }

    fn bytes(&self, slot: u32) -> &[u8] {
        if slot == ZERO {
            return &ZEROS;
        }
        let chunk = self.chunks[slot as usize / CHUNK]
            .as_deref()
            .expect("a held slot's chunk is there");
        let at = slot as usize % CHUNK * PAGE as usize;
        &chunk[at..at + PAGE as usize]
    }

    fn bytes_mut(&mut self, slot: u32) -> &mut [u8] {
        let chunk = self.chunks[slot as usize / CHUNK]
            .as_deref_mut()
            .expect("a held slot's chunk is there");
        let at = slot as usize % CHUNK * PAGE as usize;
        &mut chunk[at..at + PAGE as usize]
    }

    pub fn insert_zero(&mut self, page: u64) {
        match self.sent.insert(page, ZERO) {
            Some(ZERO) => {}
            was => {
                self.zeros += 1;
                if let Some(was) = was {
                    self.let_go(was);
                }
            }
        }
    }

    fn exclusive(&self, slot: u32, shows: (u64, u64)) -> bool {
        if slot == ZERO {
            return false;
        }
        let held = self.slots[slot as usize];
        held.holders == 1 && (held.pool, held.offset) == shows
    }

    pub fn patch(&mut self, page: u64, shows: (u64, u64), segments: &[Segment], staged: &[u8]) {
        if let &[(0, PAGE, from)] = segments {
            self.insert(page, shows, &staged[from..from + PAGE as usize]);
            return;
        }
        let apply = |bytes: &mut [u8]| {
            for &(start, end, from) in segments {
                let len = (end - start) as usize;
                bytes[start as usize..end as usize].copy_from_slice(&staged[from..from + len]);
            }
        };
        let was = self.slot(page);
        let (block, k) = place(shows.0, shows.1);
        if let Some(slot) = was
            && self.exclusive(slot, shows)
            && self.made.get(&block).is_some_and(|made| made[k] == slot)
        {
            apply(self.bytes_mut(slot));
            if zero(self.bytes(slot)) {
                self.insert_zero(page);
            }
            return;
        }

        // Rebuild split first uploads, shared or ZERO slots and moved views. If another
        // slot is current at made[k], insert can share it when the two copies converge.
        let mut bytes = [0; PAGE as usize];
        if let Some(slot) = was.filter(|&slot| slot != ZERO) {
            bytes.copy_from_slice(self.bytes(slot));
        }
        apply(&mut bytes);
        self.insert(page, shows, &bytes);
    }

    pub fn insert(&mut self, page: u64, (pool, offset): (u64, u64), bytes: &[u8]) {
        if zero(bytes) {
            self.insert_zero(page);
            return;
        }
        let (block, k) = place(pool, offset);
        let made = self.made.get(&block).map_or(NONE, |made| made[k]);
        let was = self.slot(page);
        let slot = if made != NONE
            && self.slots[made as usize].offset == offset
            && self.bytes(made) == bytes
        {
            self.slots[made as usize].holders += 1;
            made
        } else if let Some(was) = was.filter(|&slot| self.exclusive(slot, (pool, offset))) {
            self.bytes_mut(was).copy_from_slice(bytes);
            self.made.entry(block).or_insert([NONE; BLOCK_PAGES])[k] = was;
            return;
        } else {
            let slot = self.take(pool, offset, bytes);
            self.made.entry(block).or_insert([NONE; BLOCK_PAGES])[k] = slot;
            slot
        };
        if let Some(was) = self.sent.insert(page, slot) {
            self.let_go(was);
        }
    }

    pub fn remove(&mut self, page: u64) {
        if let Some(was) = self.sent.remove(page) {
            self.let_go(was);
        }
    }

    pub fn slot(&self, page: u64) -> Option<u32> {
        self.sent.get(page)
    }

    /// Caller must pair each returned slot with [`Self::let_go`].
    pub fn hold(&mut self, page: u64) -> Option<u32> {
        let slot = self.slot(page)?;
        self.share(slot);
        Some(slot)
    }

    pub fn adopt(&mut self, page: u64, slot: u32) {
        self.share(slot);
        if let Some(was) = self.sent.insert(page, slot) {
            self.let_go(was);
        }
    }

    fn share(&mut self, slot: u32) {
        if slot == ZERO {
            self.zeros += 1;
        } else {
            self.slots[slot as usize].holders += 1;
        }
    }

    fn take(&mut self, pool: u64, offset: u64, bytes: &[u8]) -> u32 {
        let slot = if let Some(slot) = self.free.pop_first() {
            slot
        } else {
            let chunk = if let Some(chunk) = self.spare.take() {
                chunk
            } else {
                let chunk = match self.chunks.iter().position(Option::is_none) {
                    Some(chunk) => chunk,
                    None => {
                        self.chunks.push(None);
                        self.live.push(0);
                        self.slots.resize(self.slots.len() + CHUNK, Slot::default());
                        self.chunks.len() - 1
                    }
                };
                self.chunks[chunk] = Some(vec![0; CHUNK * PAGE as usize].into_boxed_slice());
                chunk
            };
            let first = (chunk * CHUNK) as u32;
            self.free.extend(first + 1..first + CHUNK as u32);
            first
        };
        self.bytes_mut(slot).copy_from_slice(bytes);
        let chunk = slot as usize / CHUNK;
        self.live[chunk] += 1;
        self.slots[slot as usize] = Slot {
            pool,
            offset,
            holders: 1,
        };
        self.copies += 1;
        slot
    }

    pub fn let_go(&mut self, slot: u32) {
        if slot == ZERO {
            self.zeros -= 1;
            return;
        }
        let held = &mut self.slots[slot as usize];
        held.holders -= 1;
        if held.holders != 0 {
            return;
        }
        let (block, k) = place(held.pool, held.offset);
        self.copies -= 1;
        if let Some(made) = self.made.get_mut(&block) {
            if made[k] == slot {
                made[k] = NONE;
            }
            if made.iter().all(|&copy| copy == NONE) {
                self.made.remove(&block);
            }
        }
        let chunk = slot as usize / CHUNK;
        self.live[chunk] -= 1;
        if self.live[chunk] == 0 {
            let first = (chunk * CHUNK) as u32;
            for free in first..first + CHUNK as u32 {
                self.free.remove(&free);
            }
            if self.spare.is_none() {
                self.spare = Some(chunk);
            } else {
                self.chunks[chunk] = None;
            }
        } else {
            self.free.insert(slot);
        }
    }

    pub fn over(&self, at: u64, end: u64) -> impl Iterator<Item = u64> + '_ {
        self.sent.over(at, Some(end))
    }

    pub fn len(&self) -> usize {
        self.sent.aligned_len + self.sent.unaligned.len()
    }

    pub fn zeros(&self) -> u64 {
        self.zeros as u64 * PAGE
    }

    pub fn held(&self) -> u64 {
        self.copies as u64 * PAGE
    }

    pub fn chunks_held(&self) -> u64 {
        let chunks = self.chunks.iter().filter(|chunk| chunk.is_some()).count();
        (chunks * CHUNK) as u64 * PAGE
    }

    pub fn runs(&self) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for page in self.sent.over(0, None) {
            match runs.last_mut() {
                Some(last) if last.1 == page => last.1 += PAGE,
                _ => runs.push((page, page + PAGE)),
            }
        }
        runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u64 = 0x1000_0000;
    const B: u64 = 0x7000_0000;
    const C: u64 = 0x9000_0000;

    fn page(fill: u8) -> Vec<u8> {
        vec![fill; PAGE as usize]
    }

    fn copy(k: u64) -> Vec<u8> {
        page((k % 255 + 1) as u8)
    }

    #[test]
    fn two_addresses_of_one_pool_page_hold_one_copy_while_their_bytes_are_equal() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(7));
        assert_eq!((shadows.len(), shadows.held()), (2, PAGE));
        assert_eq!(shadows.get(A), shadows.get(B));
    }

    #[test]
    fn an_address_sent_other_bytes_holds_its_own_copy_until_they_are_equal_again() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(7));
        shadows.insert(A, (1, 0), &page(9));
        assert_eq!(shadows.held(), 2 * PAGE);
        assert_eq!(shadows.get(A), Some(&page(9)[..]));
        assert_eq!(
            shadows.get(B),
            Some(&page(7)[..]),
            "B was not sent the new bytes"
        );
        shadows.insert(B, (1, 0), &page(9));
        assert_eq!(shadows.held(), PAGE);
    }

    #[test]
    fn pages_of_other_pools_and_other_offsets_share_nothing_though_their_bytes_are_equal() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (2, 0), &page(7));
        shadows.insert(B + PAGE, (1, PAGE), &page(7));
        shadows.insert(C, (1, BLOCK), &page(7));
        assert_eq!(shadows.held(), 4 * PAGE);
    }

    #[test]
    fn every_page_of_a_block_is_shared_by_its_own_place() {
        let mut shadows = Shadows::default();
        for k in 0..BLOCK_PAGES as u64 {
            shadows.insert(A + k * PAGE, (1, BLOCK + k * PAGE), &copy(k));
        }
        for k in 0..BLOCK_PAGES as u64 {
            shadows.insert(B + k * PAGE, (1, BLOCK + k * PAGE), &copy(k));
        }
        assert_eq!((shadows.len(), shadows.held()), (32, 16 * PAGE));
        assert_eq!(shadows.made.len(), 1);
    }

    #[test]
    fn a_copy_is_held_until_the_last_address_that_shares_it_goes() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(7));
        shadows.remove(A);
        assert_eq!((shadows.len(), shadows.held()), (1, PAGE));
        assert_eq!(shadows.get(B), Some(&page(7)[..]));
        shadows.remove(B);
        assert_eq!((shadows.len(), shadows.held()), (0, 0));
        shadows.remove(B);
        assert_eq!(shadows.held(), 0);
    }

    #[test]
    fn an_address_that_comes_after_the_first_holder_went_still_shares_the_copy() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(7));
        shadows.remove(A);
        shadows.insert(C, (1, 0), &page(7));
        assert_eq!((shadows.len(), shadows.held()), (2, PAGE));
        shadows.remove(B);
        shadows.insert(A, (1, 0), &page(7));
        assert_eq!((shadows.len(), shadows.held()), (2, PAGE));
    }

    #[test]
    fn an_address_shown_another_pool_page_leaves_the_copy_it_held_to_the_others() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(7));
        shadows.insert(A, (2, 0), &page(7));
        assert_eq!(shadows.held(), 2 * PAGE, "pool 2's page is another page");
        shadows.insert(C, (1, 0), &page(7));
        assert_eq!((shadows.len(), shadows.held()), (3, 2 * PAGE));
    }

    #[test]
    fn a_copy_let_go_while_a_later_one_of_its_page_is_held_leaves_the_later_one_found() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(9));
        shadows.remove(A);
        shadows.insert(C, (1, 0), &page(9));
        assert_eq!((shadows.len(), shadows.held()), (2, PAGE));
    }

    #[test]
    fn no_place_is_kept_for_a_block_with_no_copy() {
        let mut shadows = Shadows::default();
        for k in 0..4u64 {
            shadows.insert(A, (k + 1, 0), &copy(k));
        }
        assert_eq!((shadows.len(), shadows.held()), (1, PAGE));
        assert_eq!(shadows.made.len(), 1);
        shadows.remove(A);
        assert!(shadows.made.is_empty());
        assert!(shadows.sent.leaves.is_empty());
    }

    #[test]
    fn runs_join_pages_that_touch() {
        let mut shadows = Shadows::default();
        let a = A - PAGE;
        for at in [a, A, A + 2 * PAGE] {
            shadows.insert(at, (1, at - a), &page(1));
        }
        assert_eq!(
            shadows.runs(),
            vec![(a, A + PAGE), (A + 2 * PAGE, A + 3 * PAGE)]
        );
        shadows.insert(A + 1, (2, 0), &ZEROS);
        assert_eq!(
            shadows.over(a + 1, A + 2 * PAGE).collect::<Vec<_>>(),
            [A, A + 1]
        );
        shadows.remove(A);
        let last = u64::MAX - PAGE + 1;
        shadows.insert(last, (3, 0), &ZEROS);
        assert_eq!(
            shadows.over(A, u64::MAX).collect::<Vec<_>>(),
            [A + 1, A + 2 * PAGE, last]
        );
        shadows.insert(A, (4, 0), &ZEROS);
        assert_eq!(shadows.get(A), Some(&page(0)[..]));
    }

    #[test]
    fn addresses_sent_the_same_bytes_in_a_batch_share_one_copy_after_each_held_its_own() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(9));
        assert_eq!(shadows.held(), 2 * PAGE);
        shadows.insert(A, (1, 0), &page(3));
        shadows.insert(B, (1, 0), &page(3));
        assert_eq!((shadows.len(), shadows.held()), (2, PAGE));
        assert_eq!(shadows.get(A), Some(&page(3)[..]));
        assert_eq!(shadows.slot(A).unwrap(), shadows.slot(B).unwrap());
        shadows.insert(C, (1, 0), &page(3));
        assert_eq!((shadows.len(), shadows.held()), (3, PAGE));
    }

    #[test]
    fn a_page_sent_all_zeros_holds_no_copy_and_is_compared_with_zeros() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(0));
        shadows.insert(A + PAGE, (1, PAGE), &page(0));
        assert_eq!(shadows.len(), 2);
        assert_eq!(
            (shadows.held(), shadows.zeros(), shadows.chunks_held()),
            (0, 2 * PAGE, 0),
            "no chunk is made for zeros"
        );
        assert_eq!(shadows.get(A), Some(&page(0)[..]));
        assert!(shadows.contains(A + PAGE));
        assert_eq!(shadows.runs(), vec![(A, A + 2 * PAGE)]);
    }

    #[test]
    fn a_page_sent_bytes_after_zeros_takes_a_copy_and_lets_it_go_when_sent_zeros_again() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(0));
        shadows.insert(A, (1, 0), &page(7));
        assert_eq!((shadows.held(), shadows.zeros()), (PAGE, 0));
        assert_eq!(shadows.get(A), Some(&page(7)[..]));
        shadows.insert(A, (1, 0), &page(0));
        assert_eq!(
            (shadows.len(), shadows.held(), shadows.zeros()),
            (1, 0, PAGE)
        );
        assert_eq!(shadows.get(A), Some(&page(0)[..]));
        assert!(
            shadows.made.is_empty(),
            "no place is kept for a copy let go"
        );
        shadows.insert(A, (1, 0), &page(0));
        assert_eq!(shadows.zeros(), PAGE, "sent zeros again: still one page");
        shadows.remove(A);
        assert_eq!((shadows.len(), shadows.held(), shadows.zeros()), (0, 0, 0));
        shadows.remove(A);
        assert_eq!(shadows.zeros(), 0);
    }

    #[test]
    fn a_page_of_one_pool_page_sent_zeros_leaves_the_copy_to_the_address_still_holding_it() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        shadows.insert(B, (1, 0), &page(7));
        shadows.insert(A, (1, 0), &page(0));
        assert_eq!((shadows.held(), shadows.zeros()), (PAGE, PAGE));
        assert_eq!(shadows.get(A), Some(&page(0)[..]));
        assert_eq!(shadows.get(B), Some(&page(7)[..]));
        shadows.insert(C, (1, 0), &page(7));
        assert_eq!((shadows.len(), shadows.held()), (3, PAGE));
        shadows.insert(B, (1, 0), &page(0));
        shadows.insert(C, (1, 0), &page(0));
        assert_eq!((shadows.held(), shadows.zeros()), (0, 3 * PAGE));
    }

    #[test]
    fn a_page_alone_on_its_copy_sent_zeros_frees_the_slot_for_the_next_copy() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(7));
        let slot = shadows.slot(A).unwrap();
        shadows.insert(A, (1, 0), &page(0));
        shadows.insert(B, (2, 0), &page(9));
        assert_eq!(
            shadows.slot(B).unwrap(),
            slot,
            "the freed slot is taken again"
        );
        assert_eq!(shadows.get(B), Some(&page(9)[..]));
        assert_eq!(shadows.get(A), Some(&page(0)[..]));
    }

    #[test]
    fn a_page_with_one_byte_set_is_not_zeros() {
        for at in [0, 63, 64, PAGE as usize - 1] {
            let mut bytes = page(0);
            bytes[at] = 1;
            assert!(!zero(&bytes), "byte {at}");
        }
        assert!(zero(&page(0)));
    }

    #[test]
    fn an_address_joining_a_page_of_zeros_is_a_page_of_zeros_with_no_copy() {
        let mut shadows = Shadows::default();
        shadows.insert(A, (1, 0), &page(0));
        shadows.insert(B, (2, 0), &page(7));
        let zeros = shadows.slot(A).unwrap();
        shadows.adopt(B, zeros);
        assert_eq!((shadows.len(), shadows.held(), shadows.zeros()), (2, 0, 2 * PAGE));
        assert_eq!(shadows.get(B), Some(&page(0)[..]));
        shadows.adopt(B, zeros);
        assert_eq!(shadows.zeros(), 2 * PAGE);
        shadows.remove(A);
        shadows.remove(B);
        assert_eq!((shadows.len(), shadows.zeros()), (0, 0));
    }
}
