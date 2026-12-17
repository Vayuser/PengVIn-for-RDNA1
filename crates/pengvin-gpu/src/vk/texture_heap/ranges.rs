use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

pub const BLOCK: u64 = 16 << 20;

/// Texture-block size for a card budget: 32 MiB under 10 GiB, 128 MiB over 12 GiB,
/// 64 MiB between (and when the budget is unknown). `PENGVIN_TEX_BLOCK_MB` overrides,
/// clamped to 8..=256 MiB. Chosen once at `TextureHeap::new`; existing blocks keep
/// their size for the session.
pub fn block_for_budget(budget: u64) -> u64 {
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    let override_mb = *OVERRIDE.get_or_init(|| match std::env::var("PENGVIN_TEX_BLOCK_MB") {
        Ok(v) => v.trim().parse::<u64>().ok().filter(|&mb| mb > 0),
        Err(_) => None,
    });
    if let Some(mb) = override_mb {
        return mb.clamp(8, 256) << 20;
    }
    const GIB: u64 = 1 << 30;
    if budget == 0 || budget < 10 * GIB {
        32 << 20
    } else if budget > 12 * GIB {
        128 << 20
    } else {
        BLOCK
    }
}

pub const SMALL_MOST: u64 = 128 << 10;

/// Small streamed textures get blocks of their own: mixed with large ones, their churn leaves free gaps no large texture fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Small,
    Large,
}

impl Class {
    pub const fn of(size: u64) -> Self {
        if size <= SMALL_MOST {
            Self::Small
        } else {
            Self::Large
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub memory_type: u32,
    pub class: Class,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub block: usize,
    pub offset: u64,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Placed(Place),
    NewBlock(Key),
    Own,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub blocks: u64,
    pub small_blocks: u64,
    pub block_bytes: u64,
    pub used_bytes: u64,
    pub empty_bytes: u64,
    pub reclaimable_bytes: u64,
    pub trimmed_bytes: u64,
    pub largest_free: u64,
    pub own: u64,
    pub own_bytes: u64,
}

struct Gap {
    start: u64,
    len: u64,
    at: u64,
}

struct Block {
    key: Key,
    retired: bool,
    used: u64,
    by_offset: BTreeMap<u64, u64>,
    by_size: BTreeSet<(u64, u64)>,
}

impl Block {
    fn new(key: Key, size: u64) -> Self {
        let mut block = Self {
            key,
            retired: false,
            used: 0,
            by_offset: BTreeMap::new(),
            by_size: BTreeSet::new(),
        };
        block.insert(0, size);
        block
    }

    fn insert(&mut self, start: u64, len: u64) {
        self.by_offset.insert(start, len);
        self.by_size.insert((len, start));
    }

    fn remove(&mut self, start: u64, len: u64) {
        self.by_offset.remove(&start);
        self.by_size.remove(&(len, start));
    }

    fn gap(&self, size: u64, align: u64) -> Option<Gap> {
        self.by_size.range((size, 0)..).find_map(|&(len, start)| {
            let at = start.next_multiple_of(align);
            (at + size <= start + len).then_some(Gap { start, len, at })
        })
    }

    fn take(&mut self, size: u64, align: u64) -> Option<u64> {
        let gap = self.gap(size, align)?;
        Some(self.occupy(gap, size))
    }

    fn occupy(&mut self, gap: Gap, size: u64) -> u64 {
        let Gap { start, len, at } = gap;
        self.remove(start, len);
        if at > start {
            self.insert(start, at - start);
        }
        let end = at + size;
        if end < start + len {
            self.insert(end, start + len - end);
        }
        self.used += size;
        at
    }
}

pub struct Ranges {
    block: u64,
    blocks: Vec<Block>,
    trimmed_bytes: u64,
    own: u64,
    own_bytes: u64,
}

impl Ranges {
    pub fn new(block: u64) -> Self {
        Self {
            block,
            blocks: Vec::new(),
            trimmed_bytes: 0,
            own: 0,
            own_bytes: 0,
        }
    }

    pub fn block_size(&self) -> u64 {
        self.block
    }

    pub fn blocks(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self, block: usize) -> bool {
        self.blocks[block].used == 0
    }

    pub fn empty_blocks(&self) -> usize {
        self.empty().count()
    }

    pub(super) fn empty(&self) -> impl Iterator<Item = (usize, Key)> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (!b.retired && b.used == 0).then_some((i, b.key)))
    }

    pub fn retire(&mut self, block: usize) {
        let b = &mut self.blocks[block];
        assert!(!b.retired, "block {block} is retired already");
        assert_eq!(b.used, 0, "block {block} holds ranges");
        b.retired = true;
        self.trimmed_bytes += self.block;
    }

    pub fn fit(&mut self, memory_type: u32, size: u64, align: u64) -> Fit {
        self.place(memory_type, size, align, false)
    }

    pub(super) fn pack(&mut self, memory_type: u32, size: u64, align: u64) -> Fit {
        self.place(memory_type, size, align, true)
    }

    pub(super) fn pack_any_class(&mut self, memory_type: u32, size: u64, align: u64) -> Option<Place> {
        self.blocks.iter_mut().enumerate().find_map(|(block, b)| {
            if b.retired || b.key.memory_type != memory_type {
                return None;
            }
            let offset = b.take(size, align.max(1))?;
            Some(Place { block, offset, size })
        })
    }

    fn place(&mut self, memory_type: u32, size: u64, align: u64, pack: bool) -> Fit {
        if size > self.block {
            return Fit::Own;
        }
        let key = Key {
            memory_type,
            class: Class::of(size),
        };
        let align = align.max(1);
        let mut best = None;
        let mut fullest = 0;
        for (block, b) in self.blocks.iter().enumerate() {
            if b.retired || b.key.memory_type != memory_type || self.block - b.used < size {
                continue;
            }
            if b.key.class != key.class && !(pack && b.used == 0) {
                continue;
            }
            if best.is_some() && b.used <= fullest {
                continue;
            }
            if let Some(gap) = b.gap(size, align) {
                best = Some((block, gap));
                fullest = b.used;
                if !pack || fullest + size == self.block {
                    break;
                }
            }
        }
        let Some((block, gap)) = best else {
            return Fit::NewBlock(key);
        };
        let b = &mut self.blocks[block];
        b.key = key;
        let offset = b.occupy(gap, size);
        Fit::Placed(Place { block, offset, size })
    }

    pub fn add_block(&mut self, key: Key) -> usize {
        let block = Block::new(key, self.block);
        if let Some(at) = self.blocks.iter().position(|b| b.retired) {
            self.blocks[at] = block;
            return at;
        }
        self.blocks.push(block);
        self.blocks.len() - 1
    }

    pub fn take_in(&mut self, block: usize, size: u64, align: u64) -> Option<Place> {
        let offset = self.blocks[block].take(size, align.max(1))?;
        Some(Place {
            block,
            offset,
            size,
        })
    }

    pub fn give(&mut self, place: Place) {
        let end = place.offset + place.size;
        assert!(end <= self.block, "{place:?} reaches past its block");
        let b = &mut self.blocks[place.block];
        let (mut start, mut len) = (place.offset, place.size);
        if let Some((&before, &before_len)) = b.by_offset.range(..place.offset).next_back() {
            assert!(
                before + before_len <= place.offset,
                "{place:?} is free already"
            );
            if before + before_len == place.offset {
                b.remove(before, before_len);
                start = before;
                len += before_len;
            }
        }
        if let Some((&after, &after_len)) = b.by_offset.range(place.offset..).next() {
            assert!(end <= after, "{place:?} is free already");
            if after == end {
                b.remove(after, after_len);
                len += after_len;
            }
        }
        b.insert(start, len);
        b.used -= place.size;
    }

    pub fn own(&mut self, size: u64) {
        self.own += 1;
        self.own_bytes += size;
    }

    pub fn own_gone(&mut self, size: u64) {
        self.own -= 1;
        self.own_bytes -= size;
    }

    pub fn stats(&self) -> Stats {
        let live = || self.blocks.iter().filter(|b| !b.retired);
        let blocks = live().count() as u64;
        let small_blocks = live().filter(|b| b.key.class == Class::Small).count();
        Stats {
            blocks,
            small_blocks: small_blocks as u64,
            block_bytes: blocks * self.block,
            used_bytes: live().map(|b| b.used).sum(),
            empty_bytes: self.empty_blocks() as u64 * self.block,
            reclaimable_bytes: 0,
            trimmed_bytes: self.trimmed_bytes,
            largest_free: live()
                .filter_map(|b| b.by_size.last().map(|&(len, _)| len))
                .max()
                .unwrap_or(0),
            own: self.own,
            own_bytes: self.own_bytes,
        }
    }

    #[cfg(test)]
    fn free_ranges(&self, block: usize) -> Vec<(u64, u64)> {
        self.blocks[block]
            .by_offset
            .iter()
            .map(|(&s, &l)| (s, l))
            .collect()
    }

    #[cfg(test)]
    fn key(&self, block: usize) -> Key {
        self.blocks[block].key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1 << 10;

    fn placed(fit: Fit) -> Place {
        match fit {
            Fit::Placed(place) => place,
            other => panic!("not placed: {other:?}"),
        }
    }

    fn take(ranges: &mut Ranges, memory_type: u32, size: u64, align: u64) -> Place {
        match ranges.fit(memory_type, size, align) {
            Fit::Placed(place) => place,
            Fit::NewBlock(key) => {
                let block = ranges.add_block(key);
                ranges
                    .take_in(block, size, align)
                    .expect("a new block holds what fits a block")
            }
            Fit::Own => panic!("{size} is larger than a block"),
        }
    }

    #[test]
    fn a_freed_range_joins_both_free_neighbours() {
        let mut r = Ranges::new(BLOCK);
        let [a, b, c] = [0; 3].map(|_| take(&mut r, 1, 256 * KIB, 4 * KIB));
        assert_eq!((a.offset, b.offset, c.offset), (0, 256 * KIB, 512 * KIB));
        r.give(a);
        r.give(c);
        assert_eq!(
            r.free_ranges(0),
            vec![(0, 256 * KIB), (512 * KIB, BLOCK - 512 * KIB)]
        );
        r.give(b);
        assert_eq!(r.free_ranges(0), vec![(0, BLOCK)]);
        assert_eq!(r.stats().used_bytes, 0);
    }

    #[test]
    fn the_gap_an_alignment_leaves_stays_free_and_is_taken_again() {
        let mut r = Ranges::new(BLOCK);
        let first = take(&mut r, 1, 100 * KIB, 4 * KIB);
        let aligned = take(&mut r, 1, 120 * KIB, 64 * KIB);
        assert_eq!((first.offset, aligned.offset), (0, 128 * KIB));
        assert_eq!(r.free_ranges(0)[0], (100 * KIB, 28 * KIB));
        let into_gap = take(&mut r, 1, 20 * KIB, 4 * KIB);
        assert_eq!((into_gap.block, into_gap.offset), (0, 100 * KIB));
        r.give(aligned);
        assert_eq!(r.free_ranges(0), vec![(120 * KIB, BLOCK - 120 * KIB)]);
    }

    #[test]
    fn small_and_large_textures_and_memory_types_have_blocks_of_their_own() {
        let mut r = Ranges::new(BLOCK);
        let small = take(&mut r, 1, SMALL_MOST, 4 * KIB);
        let large = take(&mut r, 1, SMALL_MOST + 1, 4 * KIB);
        let other = take(&mut r, 2, SMALL_MOST + 1, 4 * KIB);
        assert_eq!((small.block, large.block, other.block), (0, 1, 2));
        assert_eq!(
            r.key(0),
            Key {
                memory_type: 1,
                class: Class::Small
            }
        );
        assert_eq!(
            r.key(1),
            Key {
                memory_type: 1,
                class: Class::Large
            }
        );
        assert_eq!(
            r.key(2),
            Key {
                memory_type: 2,
                class: Class::Large
            }
        );
        assert_eq!(r.stats().small_blocks, 1);
    }

    #[test]
    fn a_texture_larger_than_a_block_has_memory_of_its_own() {
        let mut r = Ranges::new(BLOCK);
        assert_eq!(
            r.fit(1, BLOCK, 64 * KIB),
            Fit::NewBlock(Key {
                memory_type: 1,
                class: Class::Large
            })
        );
        assert_eq!(r.fit(1, BLOCK + 1, 64 * KIB), Fit::Own);
        r.own(BLOCK + 1);
        assert_eq!(
            (r.stats().own, r.stats().own_bytes, r.stats().blocks),
            (1, BLOCK + 1, 0)
        );
        r.own_gone(BLOCK + 1);
        assert_eq!(r.stats(), Stats::default());
    }

    #[test]
    fn a_retired_block_takes_nothing_and_the_next_block_takes_its_place() {
        let mut r = Ranges::new(BLOCK);
        let a = take(&mut r, 1, 4 * KIB, 4 * KIB);
        let b = take(&mut r, 1, SMALL_MOST + 1, 4 * KIB);
        assert_eq!((a.block, b.block), (0, 1));
        r.give(a);
        assert!(r.is_empty(0) && !r.is_empty(1));
        assert_eq!(r.empty_blocks(), 1);
        r.retire(0);
        assert_eq!((r.stats().blocks, r.empty_blocks()), (1, 0));
        let key = Key {
            memory_type: 1,
            class: Class::Small,
        };
        assert_eq!(r.fit(1, 4 * KIB, 4 * KIB), Fit::NewBlock(key));
        assert_eq!(r.add_block(key), 0, "the retired block's place");
        assert_eq!(r.blocks(), 2);
        let c = r.take_in(0, 4 * KIB, 4 * KIB).expect("room");
        assert_eq!(r.stats().blocks, 2);
        r.give(c);
        r.give(b);
    }

    fn refused(call: impl FnOnce()) -> bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).is_err()
    }

    #[test]
    fn a_block_with_a_range_taken_is_not_retired() {
        let mut r = Ranges::new(BLOCK);
        let _a = take(&mut r, 1, 4 * KIB, 4 * KIB);
        assert!(refused(|| r.retire(0)));
    }

    #[test]
    fn an_emptied_block_stays_and_is_taken_before_a_new_one() {
        let mut r = Ranges::new(BLOCK);
        let whole = take(&mut r, 1, BLOCK, 64 * KIB);
        r.give(whole);
        assert_eq!((r.stats().blocks, r.stats().largest_free), (1, BLOCK));
        assert_eq!(placed(r.fit(1, 1 << 20, 64 * KIB)).block, 0);
    }

    #[test]
    fn a_range_given_back_twice_is_refused() {
        let mut r = Ranges::new(BLOCK);
        let a = take(&mut r, 1, 256 * KIB, 4 * KIB);
        let _b = take(&mut r, 1, 256 * KIB, 4 * KIB);
        r.give(a);
        assert!(refused(|| r.give(a)));
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn has_room(r: &Ranges, key: Key, size: u64, align: u64) -> bool {
        (0..r.blocks()).filter(|&b| r.key(b) == key).any(|b| {
            r.free_ranges(b)
                .iter()
                .any(|&(s, l)| s.next_multiple_of(align) + size <= s + l)
        })
    }

    fn check_tiling(r: &Ranges, live: &[(Place, u32)]) {
        for block in 0..r.blocks() {
            let mut pieces: Vec<(u64, u64, bool)> = r
                .free_ranges(block)
                .into_iter()
                .map(|(s, l)| (s, l, true))
                .collect();
            pieces.extend(
                live.iter()
                    .filter(|(p, _)| p.block == block)
                    .map(|(p, _)| (p.offset, p.size, false)),
            );
            pieces.sort_unstable();
            let mut at = 0;
            let mut free_before = false;
            for (start, len, free) in pieces {
                assert!(
                    start >= at,
                    "block {block}: {start:#x} overlaps what ends at {at:#x}"
                );
                assert_eq!(
                    start, at,
                    "block {block}: {at:#x}..{start:#x} is neither free nor taken"
                );
                assert!(
                    !(free && free_before),
                    "block {block}: free ranges touch at {start:#x}"
                );
                free_before = free;
                at = start + len;
            }
            assert_eq!(at, r.block_size(), "block {block} ends at {at:#x}");
        }
    }

    fn random_sequence(seed: u64, block: u64, steps: usize) {
        let mut rng = Rng(seed);
        let mut r = Ranges::new(block);
        let mut live: Vec<(Place, u32)> = Vec::new();
        let mut own: Vec<u64> = Vec::new();
        let mut blocks_before = 0;
        let (mut new_blocks, mut owned) = (0, 0);
        for step in 0..steps {
            let grow = live.len() < 8 || rng.below(100) < 55;
            if grow {
                let size =
                    (256u64 << rng.below(block.trailing_zeros() as u64 - 6)) + rng.below(4 * KIB);
                let align = 256u64 << rng.below(9);
                let memory_type = [1, 1, 1, 4][rng.below(4) as usize];
                let key = Key {
                    memory_type,
                    class: Class::of(size),
                };
                let room = has_room(&r, key, size, align);
                match r.fit(memory_type, size, align) {
                    Fit::Placed(place) => {
                        assert!(room, "step {step}: placed where the model sees no room");
                        assert_eq!(r.key(place.block), key);
                        assert_eq!(place.offset % align, 0, "step {step}: {place:?} at {align}");
                        assert!(place.offset + size <= block);
                        live.push((place, memory_type));
                    }
                    Fit::NewBlock(asked) => {
                        assert!(
                            !room,
                            "step {step}: a new block asked while one of {key:?} had room"
                        );
                        assert_eq!(asked, key);
                        let b = r.add_block(asked);
                        let place = r.take_in(b, size, align).expect("a new block holds it");
                        assert_eq!(place.offset, 0);
                        live.push((place, memory_type));
                        new_blocks += 1;
                    }
                    Fit::Own => {
                        assert!(size > block);
                        r.own(size);
                        own.push(size);
                        owned += 1;
                    }
                }
            } else if !own.is_empty() && rng.below(10) == 0 {
                let size = own.swap_remove(rng.below(own.len() as u64) as usize);
                r.own_gone(size);
            } else {
                let (place, _) = live.swap_remove(rng.below(live.len() as u64) as usize);
                r.give(place);
            }
            let stats = r.stats();
            assert!(
                stats.blocks >= blocks_before,
                "step {step}: the blocks went from {blocks_before} to {}",
                stats.blocks
            );
            blocks_before = stats.blocks;
            assert_eq!(
                stats.used_bytes,
                live.iter().map(|(p, _)| p.size).sum::<u64>()
            );
            assert_eq!(stats.block_bytes, stats.blocks * block);
            assert_eq!(
                (stats.own, stats.own_bytes),
                (own.len() as u64, own.iter().sum())
            );
            if step % 64 == 0 {
                check_tiling(&r, &live);
            }
        }
        check_tiling(&r, &live);
        assert!(
            new_blocks >= 4 && owned > 0,
            "{new_blocks} new blocks, {owned} with their own memory"
        );
        while !live.is_empty() {
            let (place, _) = live.swap_remove(rng.below(live.len() as u64) as usize);
            r.give(place);
        }
        for b in 0..r.blocks() {
            assert_eq!(r.free_ranges(b), vec![(0, block)], "block {b}");
        }
        let stats = r.stats();
        assert_eq!((stats.blocks, stats.used_bytes), (blocks_before, 0));
        assert_eq!(stats.largest_free, if stats.blocks > 0 { block } else { 0 });
    }

    #[test]
    fn random_takes_and_gives_match_the_model() {
        for seed in 1..=4 {
            random_sequence(seed, 4 << 20, 1_000);
        }
    }

    #[test]
    fn random_takes_and_gives_match_the_model_in_whole_blocks() {
        random_sequence(0x5eed, BLOCK, 1_000);
    }
}
