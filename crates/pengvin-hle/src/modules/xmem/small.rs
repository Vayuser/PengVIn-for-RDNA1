//! Power-of-two blocks aligned to their own size, carved out of cells; each pool keeps one emptied cell for the next carve and gives back the others.

use std::collections::BTreeMap;

use super::PAGE;
use pengvin_gpu::um::CELL;

const MIN_CLASS: u32 = 5;
/// Half a cell: a bigger block takes cells of its own.
const MAX_CLASS: u32 = CELL.trailing_zeros() - 1;

pub(super) fn class(size: usize, total: usize) -> Option<u32> {
    (size < PAGE && total <= 1 << MAX_CLASS).then(|| total.next_power_of_two().trailing_zeros().max(MIN_CLASS))
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stats {
    pub(super) allocs: u64,
    pub(super) frees: u64,
    pub(super) live: u64,
    pub(super) peak_live: u64,
    pub(super) cells_taken: u64,
    pub(super) cells_returned: u64,
    pub(super) cells_live: u64,
    pub(super) cells_peak: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct NotOut;

pub(super) struct Pool {
    free: [Vec<usize>; (MAX_CLASS + 1) as usize],
    out: BTreeMap<usize, u32>,
    /// Live block count per `CELL`-aligned cell base.
    live: BTreeMap<usize, usize>,
    next: usize,
    end: usize,
    spare: Option<usize>,
    stats: Stats,
}

impl Pool {
    pub(super) const fn new() -> Pool {
        Pool {
            free: [const { Vec::new() }; (MAX_CLASS + 1) as usize],
            out: BTreeMap::new(),
            live: BTreeMap::new(),
            next: 0,
            end: 0,
            spare: None,
            stats: Stats {
                allocs: 0,
                frees: 0,
                live: 0,
                peak_live: 0,
                cells_taken: 0,
                cells_returned: 0,
                cells_live: 0,
                cells_peak: 0,
            },
        }
    }

    pub(super) fn take(&mut self, class: u32, cell: impl FnOnce() -> Option<usize>) -> Option<usize> {
        let at = if let Some(at) = self.free[class as usize].pop() {
            let base = at & !(CELL - 1);
            *self.live.entry(base).or_default() += 1;
            at
        } else {
            let len = 1usize << class;
            let mut at = self.next.next_multiple_of(len);
            if at.checked_add(len).is_none_or(|end| end > self.end) {
                at = match self.spare.take() {
                    Some(spare) => spare,
                    None => {
                        let new = cell()?;
                        self.stats.cells_taken += 1;
                        new
                    }
                };
                debug_assert_eq!(at % CELL, 0);
                self.end = at + CELL;
            }
            self.next = at + len;
            let base = at & !(CELL - 1);
            *self.live.entry(base).or_default() += 1;
            self.stats.cells_live = self.mapped();
            self.stats.cells_peak = self.stats.cells_peak.max(self.stats.cells_live);
            at
        };
        self.out.insert(at, class);
        self.stats.allocs += 1;
        self.stats.live += 1;
        self.stats.peak_live = self.stats.peak_live.max(self.stats.live);
        Some(at)
    }

    fn mapped(&self) -> u64 {
        (self.live.len() + usize::from(self.spare.is_some())) as u64
    }

    /// Returns a block, or the base of a cell to give back (no live blocks left while a spare is kept); anything but a block that is out changes nothing, or a cell under blocks in use would be given back.
    pub(super) fn give(&mut self, class: u32, at: usize) -> Result<Option<usize>, NotOut> {
        if self.out.get(&at) != Some(&class) {
            return Err(NotOut);
        }
        self.out.remove(&at);
        let base = at & !(CELL - 1);
        let count = self.live.get_mut(&base).expect("a block that is out has its cell");
        *count -= 1;
        self.stats.frees += 1;
        self.stats.live -= 1;
        if *count == 0 {
            self.live.remove(&base);
            for list in &mut self.free {
                list.retain(|&addr| addr & !(CELL - 1) != base);
            }
            if self.end == base + CELL {
                self.next = 0;
                self.end = 0;
            }
            if self.spare.is_none() {
                self.spare = Some(base);
                return Ok(None);
            }
            self.stats.cells_returned += 1;
            self.stats.cells_live = self.mapped();
            Ok(Some(base))
        } else {
            self.free[class as usize].push(at);
            Ok(None)
        }
    }

    pub(super) fn stats(&self) -> Stats {
        self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_aligned_apart_and_reused() {
        let mut pool = Pool::new();
        let mut cells = 0;
        let mut cell = || {
            cells += 1;
            Some(cells * CELL)
        };
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for class in [MIN_CLASS, 9, MIN_CLASS, MAX_CLASS, MAX_CLASS, 16] {
            let at = pool.take(class, &mut cell).unwrap();
            let len = 1 << class;
            assert_eq!(at % len, 0);
            assert!(taken.iter().all(|&(a, l)| at + len <= a || a + l <= at), "{at:#x} overlaps");
            taken.push((at, len));
        }
        let (at, _) = taken[1];
        assert_eq!(pool.give(9, at), Ok(None));
        assert_eq!(pool.take(9, || None), Some(at));
        assert_eq!(pool.take(MAX_CLASS, || None), None, "no cell left to carve");
    }

    #[test]
    fn one_emptied_cell_is_kept_and_the_others_given_back() {
        let mut pool = Pool::new();
        let mut cells = 0;
        let mut cell = || {
            cells += 1;
            Some(cells * CELL)
        };
        let a = pool.take(MIN_CLASS, &mut cell).unwrap();
        let b = pool.take(MAX_CLASS, &mut cell).unwrap();
        let c = pool.take(MAX_CLASS, &mut cell).unwrap();
        assert_eq!([a, b, c].map(|at| at & !(CELL - 1)), [CELL, CELL, 2 * CELL]);

        assert_eq!(pool.give(MIN_CLASS, a), Ok(None));
        assert_eq!(pool.give(MAX_CLASS, b), Ok(None));
        assert_eq!(pool.give(MAX_CLASS, c), Ok(Some(2 * CELL)));
        assert_eq!(
            pool.stats(),
            Stats {
                allocs: 3,
                frees: 3,
                live: 0,
                peak_live: 3,
                cells_taken: 2,
                cells_returned: 1,
                cells_live: 1,
                cells_peak: 2,
            }
        );
        for class in [MIN_CLASS, MAX_CLASS, 9, 9] {
            let at = pool.take(class, || None).unwrap();
            assert_eq!(at, CELL);
            assert_eq!(pool.give(class, at), Ok(None));
        }
        assert_eq!((pool.stats().cells_taken, pool.stats().cells_returned), (2, 1));
        assert_eq!(pool.give(9, CELL), Err(NotOut));
    }

    #[test]
    fn a_double_free_never_empties_a_cell_in_use() {
        let mut pool = Pool::new();
        let a = pool.take(MIN_CLASS, || Some(CELL)).unwrap();
        let b = pool.take(MIN_CLASS, || None).unwrap();
        assert_eq!(pool.give(MIN_CLASS, a), Ok(None));
        let before = pool.stats();
        assert_eq!(pool.give(MIN_CLASS, a), Err(NotOut));
        assert_eq!(pool.stats(), before);
        assert_eq!(pool.take(MIN_CLASS, || None), Some(a));
        assert_ne!(pool.take(MIN_CLASS, || None), Some(a), "a was on the free list twice");
        assert_ne!(a, b);
    }

    #[test]
    fn a_free_of_nothing_the_pool_has_out_is_refused() {
        let mut pool = Pool::new();
        let a = pool.take(MIN_CLASS, || Some(CELL)).unwrap();
        let before = pool.stats();
        assert_eq!(pool.give(MIN_CLASS, 7 * CELL), Err(NotOut));
        assert_eq!(pool.give(MIN_CLASS, a + (1 << MIN_CLASS)), Err(NotOut));
        assert_eq!(pool.give(MIN_CLASS + 1, a), Err(NotOut));
        assert_eq!(pool.give(u32::from(u8::MAX), a), Err(NotOut));
        assert_eq!(pool.stats(), before);
        assert_eq!(pool.give(MIN_CLASS, a), Ok(None));
    }

    #[test]
    fn only_small_blocks_share_cells() {
        assert_eq!(class(0, 16), Some(MIN_CLASS));
        assert_eq!(class(0x100, 0x200), Some(9));
        assert_eq!(class(PAGE - 1, 2 * PAGE - 1), Some(17));
        assert_eq!(class(PAGE, PAGE + 16), None);
        assert_eq!(class(16, CELL + 16), None);
    }
}
