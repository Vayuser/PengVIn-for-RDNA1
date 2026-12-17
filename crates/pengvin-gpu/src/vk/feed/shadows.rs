
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::PAGE;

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

#[derive(Default)]
pub(super) struct Shadows {
    sent: BTreeMap<u64, u32>,
    made: HashMap<(u64, u64), [u32; BLOCK_PAGES]>,
    chunks: Vec<Option<Box<[u8]>>>,
    spare: Option<usize>,
    live: Vec<u32>,
    slots: Vec<Slot>,
    free: BTreeSet<u32>,
    copies: usize,
    zeros: usize,
}

fn zero(bytes: &[u8]) -> bool {
    bytes
        .chunks(64)
        .all(|part| part.iter().fold(0, |any, &byte| any | byte) == 0)
}

fn place(pool: u64, offset: u64) -> ((u64, u64), usize) {
    ((pool, offset / BLOCK), (offset % BLOCK / PAGE) as usize)
}

impl Shadows {
    pub fn contains(&self, page: u64) -> bool {
        self.sent.contains_key(&page)
    }

    pub fn get(&self, page: u64) -> Option<&[u8]> {
        self.sent.get(&page).map(|&slot| self.bytes(slot))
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

    pub fn insert(&mut self, page: u64, (pool, offset): (u64, u64), bytes: &[u8]) {
        if zero(bytes) {
            match self.sent.insert(page, ZERO) {
                Some(ZERO) => {}
                was => {
                    self.zeros += 1;
                    if let Some(was) = was {
                        self.let_go(was);
                    }
                }
            }
            return;
        }
        let (block, k) = place(pool, offset);
        let made = self.made.get(&block).map_or(NONE, |made| made[k]);
        let was = self.sent.get(&page).copied();
        let slot = if made != NONE
            && self.slots[made as usize].offset == offset
            && self.bytes(made) == bytes
        {
            self.slots[made as usize].holders += 1;
            made
        } else if let Some(was) = was.filter(|&was| {
            if was == ZERO {
                return false;
            }
            let held = self.slots[was as usize];
            held.holders == 1 && (held.pool, held.offset) == (pool, offset)
        }) {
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
        if let Some(was) = self.sent.remove(&page) {
            self.let_go(was);
        }
    }

    pub fn slot(&self, page: u64) -> Option<u32> {
        self.sent.get(&page).copied()
    }

    /// Caller must pair each returned slot with [`Self::let_go`].
    pub fn hold(&mut self, page: u64) -> Option<u32> {
        let slot = *self.sent.get(&page)?;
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
        self.sent.range(at..end).map(|(&page, _)| page)
    }

    pub fn len(&self) -> usize {
        self.sent.len()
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
        for &page in self.sent.keys() {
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
    }

    #[test]
    fn runs_join_pages_that_touch() {
        let mut shadows = Shadows::default();
        for at in [A, A + PAGE, A + 3 * PAGE] {
            shadows.insert(at, (1, at - A), &page(1));
        }
        assert_eq!(
            shadows.runs(),
            vec![(A, A + 2 * PAGE), (A + 3 * PAGE, A + 4 * PAGE)]
        );
        let over: Vec<u64> = shadows.over(A + PAGE, A + 4 * PAGE).collect();
        assert_eq!(over, vec![A + PAGE, A + 3 * PAGE]);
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
        assert_eq!(shadows.sent[&A], shadows.sent[&B]);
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
        let slot = shadows.sent[&A];
        shadows.insert(A, (1, 0), &page(0));
        shadows.insert(B, (2, 0), &page(9));
        assert_eq!(shadows.sent[&B], slot, "the freed slot is taken again");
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
