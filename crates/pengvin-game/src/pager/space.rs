//! The arena's free pages, as the hand-outs take and give them.
//!
//! [`Space::Plain`] is the one buddy allocator over every page: a CPU chunk takes the lowest block
//! that fits, a GPU chunk (and a range of the title's GPU sub-allocator) the highest.
//!
//! [`Space::Split`] (`dev.pager_vram`) keeps the three kinds of [`Kind`] in 2 MiB regions of
//! their own (32 pages, the backing's block): a region holds the hand-outs of one kind only, so the
//! backing can give a region of placed chunks card memory at window B and keep the others RAM.
//! Whole regions, and blocks of a region or more, come from a buddy allocator over whole regions;
//! a block under a region's size comes from a region its kind already holds, by a page bitmap,
//! else from a fresh region. A region whose pages are all free again goes back to the buddy, for
//! any kind. CPU chunks and ranges pack from the bottom (both stay RAM at both windows, so a region
//! passing from one to the other costs the backing nothing), placed chunks from the top. The pages
//! of a last region shorter than 2 MiB are not used.

use super::{Buddy, Kind, MAX_ORDER};
use std::collections::{BTreeMap, BTreeSet};

/// A region's order (32 pages of 64 KiB: 2 MiB).
pub(crate) const REGION_ORDER: usize = 5;
const REGION_PAGES: u32 = 1 << REGION_ORDER;
const ALL: u32 = u32::MAX;

pub(crate) enum Space {
    Plain(Buddy),
    Split(Box<Split>),
}

impl Space {
    pub(crate) fn plain(pages: u32) -> Space {
        Space::Plain(Buddy::new(pages))
    }

    pub(crate) fn split(pages: u32) -> Space {
        Space::Split(Box::new(Split {
            top: Buddy::new(pages & !(REGION_PAGES - 1)),
            regions: BTreeMap::new(),
            index: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
        }))
    }

    pub(crate) fn segregated(&self) -> bool {
        matches!(self, Space::Split(_))
    }

    /// A block of 2^`order` pages for a hand-out of `kind`.
    pub(crate) fn take(&mut self, order: usize, kind: Kind) -> Option<u32> {
        match self {
            Space::Plain(buddy) => buddy.take(order, kind != Kind::Cpu),
            Space::Split(split) => split.take(order, kind),
        }
    }

    /// Gives back the block at `page` of 2^`order` pages that [`Self::take`] gave for `kind`.
    pub(crate) fn give(&mut self, page: u32, order: usize, kind: Kind) {
        match self {
            Space::Plain(buddy) => buddy.give(page, order),
            Space::Split(split) => split.give_run(page, 1 << order.min(MAX_ORDER), kind),
        }
    }

    /// Gives back `[page, page + pages)`, pages of hand-outs of `kind`.
    pub(crate) fn give_run(&mut self, page: u32, pages: u32, kind: Kind) {
        match self {
            Space::Plain(buddy) => buddy.give_run(page, pages),
            Space::Split(split) => split.give_run(page, pages, kind),
        }
    }

    pub(crate) fn free_pages(&self) -> u64 {
        match self {
            Space::Plain(buddy) => buddy.free_pages(),
            Space::Split(split) => {
                split.top.free_pages()
                    + split
                        .regions
                        .values()
                        .map(|r| u64::from(r.free.count_ones()))
                        .sum::<u64>()
            }
        }
    }

    /// Regions held by each kind now, in part (`Split` only; the regions a block holds whole are
    /// not in it).
    pub(crate) fn partial_regions(&self) -> [u64; 3] {
        let mut n = [0; 3];
        if let Space::Split(split) = self {
            for r in split.regions.values() {
                n[r.kind.class()] += 1;
            }
        }
        n
    }

    /// The kind of the region holding `page`, if a kind holds part of it (`Split` only).
    #[cfg(test)]
    pub(crate) fn region_kind(&self, page: u32) -> Option<Kind> {
        match self {
            Space::Plain(_) => None,
            Space::Split(split) => split.regions.get(&(page / REGION_PAGES)).map(|r| r.kind),
        }
    }
}

/// A region a kind holds in part: its free pages, bit per page.
#[derive(Clone, Copy, Debug)]
struct Region {
    kind: Kind,
    free: u32,
}

pub(crate) struct Split {
    top: Buddy,
    regions: BTreeMap<u32, Region>,
    /// Per kind (class) and largest free aligned block's order (0 to 4), the regions with it.
    index: [[BTreeSet<u32>; REGION_ORDER]; 3],
}

/// The mask of `n` pages from page `at` of a region.
fn mask(at: u32, n: u32) -> u32 {
    if n >= REGION_PAGES { ALL } else { ((1u32 << n) - 1) << at }
}

/// The largest order of an aligned run of free pages in `free`.
fn largest(free: u32) -> Option<usize> {
    (0..REGION_ORDER).rev().find(|&k| {
        let step = 1u32 << k;
        (0..REGION_PAGES).step_by(step as usize).any(|at| free & mask(at, step) == mask(at, step))
    })
}

impl Split {
    fn high(kind: Kind) -> bool {
        kind == Kind::Gpu
    }

    fn unindex(&mut self, region: u32) {
        if let Some(r) = self.regions.get(&region)
            && let Some(k) = largest(r.free)
        {
            self.index[r.kind.class()][k].remove(&region);
        }
    }

    fn reindex(&mut self, region: u32) {
        if let Some(r) = self.regions.get(&region)
            && let Some(k) = largest(r.free)
        {
            self.index[r.kind.class()][k].insert(region);
        }
    }

    fn take(&mut self, order: usize, kind: Kind) -> Option<u32> {
        let high = Self::high(kind);
        if order >= REGION_ORDER {
            return self.top.take(order.min(MAX_ORDER), high);
        }
        let held = (order..REGION_ORDER)
            .filter_map(|k| {
                let set = &self.index[kind.class()][k];
                if high { set.last() } else { set.first() }.copied()
            })
            .reduce(|a, b| if high { a.max(b) } else { a.min(b) });
        let region = match held {
            Some(region) => region,
            None => {
                let page = self.top.take(REGION_ORDER, high)?;
                let region = page / REGION_PAGES;
                self.regions.insert(region, Region { kind, free: ALL });
                region
            }
        };
        self.unindex(region);
        let free = self.regions[&region].free;
        let step = 1u32 << order;
        let mut spots = (0..REGION_PAGES).step_by(step as usize);
        let fits = |at: &u32| free & mask(*at, step) == mask(*at, step);
        let at = if high { spots.rev().find(fits) } else { spots.find(fits) }
            .expect("a region indexed by its largest free run has it");
        let r = self.regions.get_mut(&region).unwrap();
        r.free &= !mask(at, step);
        if r.free == 0 {
            // Wholly used: held by its hand-outs alone until one goes back.
            self.regions.remove(&region);
        } else {
            self.reindex(region);
        }
        Some(region * REGION_PAGES + at)
    }

    fn give_run(&mut self, mut page: u32, pages: u32, kind: Kind) {
        let end = page + pages;
        while page < end {
            let region = page / REGION_PAGES;
            let at = page % REGION_PAGES;
            if at == 0 && end - page >= REGION_PAGES {
                let whole = (end - page) & !(REGION_PAGES - 1);
                assert!(
                    !self.regions.contains_key(&region),
                    "pager space: a whole region {region} given back while held in part"
                );
                self.give_top(page, whole);
                page += whole;
                continue;
            }
            let n = (REGION_PAGES - at).min(end - page);
            self.unindex(region);
            let r = self.regions.entry(region).or_insert(Region { kind, free: 0 });
            assert!(
                r.kind == kind,
                "pager space: pages of region {region} ({:?}) given back as {kind:?}",
                r.kind
            );
            assert!(r.free & mask(at, n) == 0, "pager space: pages {page}+{n} given back twice");
            r.free |= mask(at, n);
            if r.free == ALL {
                self.regions.remove(&region);
                self.top.give(region * REGION_PAGES, REGION_ORDER);
            } else {
                self.reindex(region);
            }
            page += n;
        }
    }

    /// Gives whole regions back to the buddy, as the aligned blocks that make them up.
    fn give_top(&mut self, page: u32, pages: u32) {
        self.top.give_run(page, pages);
    }
}
