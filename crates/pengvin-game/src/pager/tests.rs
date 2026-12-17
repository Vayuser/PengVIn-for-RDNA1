use super::*;
use std::cell::RefCell;
use std::collections::BTreeSet;

const BASE: usize = 0x10_0000_0000;

#[derive(Default)]
struct Log {
    committed: BTreeSet<usize>,
    /// The kind each committed page was committed for.
    kinds: std::collections::BTreeMap<usize, Kind>,
    refuse_commit: bool,
    /// Pages the host refuses for good ([`Host::refuses`]), and a commit over one.
    cannot: BTreeSet<usize>,
    /// Pages a commit over which is refused and leaves them refused for good.
    stick: BTreeSet<usize>,
    refuse_decommit: bool,
    written: Vec<(usize, usize)>,
    released: Vec<(usize, usize)>,
    unmapped: Vec<(usize, usize)>,
}

struct Fake(RefCell<Log>);

impl Fake {
    fn new() -> Fake {
        Fake(RefCell::new(Log::default()))
    }
}

impl Host for Fake {
    fn commit(&mut self, at: usize, len: usize, kind: Kind) -> bool {
        let mut log = self.0.borrow_mut();
        let stuck: Vec<usize> = log.stick.range(at..at + len).copied().collect();
        if !stuck.is_empty() {
            log.cannot.extend(stuck);
            return false;
        }
        if log.refuse_commit || log.cannot.range(at..at + len).next().is_some() {
            return false;
        }
        for p in (at..at + len).step_by(PAGE) {
            assert!(log.committed.insert(p), "page {p:#x} committed twice");
            log.kinds.insert(p, kind);
        }
        true
    }
    fn decommit(&mut self, at: usize, len: usize) -> bool {
        let mut log = self.0.borrow_mut();
        if log.refuse_decommit {
            return false;
        }
        for p in (at..at + len).step_by(PAGE) {
            assert!(
                log.committed.remove(&p),
                "page {p:#x} decommitted but not committed"
            );
            log.kinds.remove(&p);
        }
        true
    }
    fn written(&self, at: usize, len: usize) -> bool {
        self.0
            .borrow()
            .written
            .iter()
            .any(|&(a, l)| at < a + l && a < at + len)
    }
    fn refuses(&self, at: usize, len: usize) -> bool {
        self.0.borrow().cannot.range(at..at + len).next().is_some()
    }
    fn released(&mut self, at: usize, len: usize) {
        self.0.borrow_mut().released.push((at, len));
    }
    fn unmapped(&mut self, at: usize, len: usize) {
        self.0.borrow_mut().unmapped.push((at, len));
    }
}

#[derive(Default)]
struct Title {
    used: u64,
    budget: u64,
    starved: bool,
    peak: u64,
}

impl Counters for Title {
    fn used(&self) -> u64 {
        self.used
    }
    fn set_used(&mut self, used: u64) {
        self.used = used;
    }
    fn budget(&self) -> u64 {
        self.budget
    }
    fn starve(&mut self) {
        self.starved = true;
    }
    fn peak(&mut self) {
        self.peak = self.peak.max(self.used);
    }
}

fn pager(pages: usize) -> Pager<Fake> {
    Pager::new(Fake::new(), BASE, pages * PAGE)
}

fn title(budget_pages: u64) -> Title {
    Title {
        budget: budget_pages * PAGE as u64,
        ..Title::default()
    }
}

fn committed(p: &Pager<Fake>) -> usize {
    p.host().0.borrow().committed.len()
}

fn one(virtuals: &[u64], physicals: &[u64]) -> MapShape {
    MapShape {
        virtuals: virtuals.to_vec(),
        physicals: physicals.to_vec(),
    }
}

#[test]
fn a_block_is_a_power_of_two_of_pages_aligned_to_its_size_and_commits_its_chunks_pages() {
    let mut p = pager(64);
    let mut t = title(64);
    // 100,000 bytes round to two pages (128 KiB); 300,000 to five, in a block of eight.
    let at = p
        .alloc_map(&mut t, &one(&[100_000, 300_000], &[]))
        .expect("room");
    assert_eq!(at[0], BASE);
    assert_eq!(
        (at[1] - BASE) % (8 * PAGE),
        0,
        "a block of eight pages is aligned to eight"
    );
    assert_eq!(
        committed(&p),
        2 + 5,
        "only the chunk's own pages are committed"
    );
    assert_eq!(t.used, 7 * PAGE as u64);
    assert_eq!(t.peak, t.used);
    assert_eq!(p.counted(), t.used);
}

#[test]
fn a_blocks_tail_past_its_chunk_is_free_at_once_and_joins_again_when_it_goes() {
    let mut p = pager(16);
    let mut t = title(16);
    // Five pages in a block of eight at 0: pages 5 to 7 are free at once.
    let five = p.alloc_map(&mut t, &one(&[5 * PAGE as u64], &[])).unwrap()[0];
    assert_eq!(five, BASE);
    assert_eq!(p.free_bytes(), 11 * PAGE as u64);
    // Two pages take the tail's aligned pair, one page its first page.
    let two = p.alloc_map(&mut t, &one(&[2 * PAGE as u64], &[])).unwrap()[0];
    assert_eq!(two, BASE + 6 * PAGE);
    let one_page = p.alloc_map(&mut t, &one(&[PAGE as u64], &[])).unwrap()[0];
    assert_eq!(one_page, BASE + 5 * PAGE);
    for (at, pages) in [(five, 5), (two, 2), (one_page, 1)] {
        p.free_map(
            &mut t,
            &FreedMap {
                virtuals: vec![(at, (pages * PAGE) as u64)],
                ..FreedMap::default()
            },
        );
    }
    assert_eq!(p.free_bytes(), 16 * PAGE as u64);
    assert_eq!(committed(&p), 0);
    assert_eq!(p.breaches().0, 0);
    // Everything joined: the whole arena is one block again.
    assert!(p.alloc_map(&mut t, &one(&[16 * PAGE as u64], &[])).is_some());
}

#[test]
fn gpu_chunks_pack_from_the_top_and_cpu_chunks_from_the_bottom() {
    let mut p = pager(64);
    let mut t = title(64);
    // 100,000 bytes round to two pages, 300,000 to five in a block of eight: the highest that fit.
    let gpu = p.alloc_map(&mut t, &one(&[], &[100_000, 300_000])).unwrap();
    assert_eq!(gpu, vec![BASE + 62 * PAGE, BASE + 48 * PAGE]);
    let cpu = p.alloc_map(&mut t, &one(&[PAGE as u64], &[])).unwrap();
    assert_eq!(cpu, vec![BASE]);
    // A GPU block given back is the first taken again, and its slots' pages stay at the top.
    p.free_map(
        &mut t,
        &FreedMap {
            physicals: vec![(gpu[0], 100_000)],
            ..FreedMap::default()
        },
    );
    assert_eq!(
        p.alloc_map(&mut t, &one(&[], &[PAGE as u64])).unwrap()[0],
        BASE + 63 * PAGE
    );
    let slots = p.alloc_map(&mut t, &one(&[], &[SLOT as u64])).unwrap()[0];
    assert_eq!(slots, BASE + 62 * PAGE);
    let more = p.alloc_map(&mut t, &one(&[], &[SLOT as u64])).unwrap()[0];
    assert_eq!(
        more,
        BASE + 62 * PAGE + SLOT,
        "the same small page, first fit"
    );
    assert_eq!(p.breaches().0, 0);
}

#[test]
fn the_lowest_free_block_that_fits_is_taken_and_buddies_join_again() {
    let mut p = pager(8);
    let mut t = title(8);
    let a = p.alloc_map(&mut t, &one(&[PAGE as u64], &[])).unwrap()[0];
    let b = p.alloc_map(&mut t, &one(&[PAGE as u64], &[])).unwrap()[0];
    assert_eq!((a, b), (BASE, BASE + PAGE));
    let free = FreedMap {
        virtuals: vec![(a, PAGE as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &free);
    // The hole at page 0 is the lowest that fits one page.
    assert_eq!(
        p.alloc_map(&mut t, &one(&[PAGE as u64], &[])).unwrap()[0],
        BASE
    );
    for at in [BASE, b] {
        let free = FreedMap {
            virtuals: vec![(at, PAGE as u64)],
            ..FreedMap::default()
        };
        p.free_map(&mut t, &free);
    }
    assert_eq!(p.free_bytes(), 8 * PAGE as u64, "everything joined again");
    assert_eq!(committed(&p), 0);
    assert_eq!(t.used, 0);
    assert_eq!(p.breaches().0, 0);
    // A block of the whole arena fits again.
    assert!(p.alloc_map(&mut t, &one(&[], &[8 * PAGE as u64])).is_some());
}

#[test]
fn small_chunks_share_a_page_by_first_fit_and_the_cpu_and_the_gpu_never_share_one() {
    let mut p = pager(8);
    let mut t = title(8);
    // Three slots, then five: the same CPU page, back to back.
    let cpu = p
        .alloc_map(&mut t, &one(&[3 * SLOT as u64, 5 * SLOT as u64], &[]))
        .unwrap();
    assert_eq!(cpu, vec![BASE, BASE + 3 * SLOT]);
    // A GPU chunk takes a page of its own, though the CPU page has room: the arena's last.
    let gpu = p.alloc_map(&mut t, &one(&[], &[SLOT as u64])).unwrap();
    assert_eq!(gpu[0], BASE + 7 * PAGE);
    assert_eq!(t.used, 2 * PAGE as u64, "a small page counts 64 KiB");
    // A chunk of no bytes takes a slot, so its address is its own.
    let zero = p.alloc_map(&mut t, &one(&[0, 0], &[])).unwrap();
    assert_eq!(zero, vec![BASE + 8 * SLOT, BASE + 9 * SLOT]);
}

#[test]
fn the_last_small_chunk_and_first_block_follow_the_titles_size_cutoff() {
    let mut p = pager(4);
    let mut t = title(4);
    // 61441 bytes use all 16 slots of a small page; 61442 bytes get a block.
    let at = p
        .alloc_map(&mut t, &one(&[61_441, 61_442], &[]))
        .expect("both shapes fit");
    assert_eq!(at, vec![BASE, BASE + PAGE]);
    assert_eq!(committed(&p), 2);
    assert_eq!(t.used, 2 * PAGE as u64);
    assert_eq!(p.tally().small_pages, 1);
    assert_eq!(p.tally().blocks_cpu, 1);
    assert_eq!(p.tally().slots_cpu, 1);

    p.free_map(
        &mut t,
        &FreedMap {
            virtuals: vec![(at[0], 61_441), (at[1], 61_442)],
            ..FreedMap::default()
        },
    );
    assert_eq!(t.used, 0);
    assert_eq!(committed(&p), 0);
    assert_eq!(p.breaches().0, 0);
    assert_eq!(
        p.host().0.borrow().released,
        vec![(at[0], PAGE), (at[1], PAGE)]
    );
}

#[test]
fn a_small_page_emptied_goes_back_and_takes_its_64k_from_the_title() {
    let mut p = pager(4);
    let mut t = title(4);
    let at = p
        .alloc_map(&mut t, &one(&[], &[2 * SLOT as u64, 4 * SLOT as u64]))
        .unwrap();
    assert_eq!(committed(&p), 1);
    let free = FreedMap {
        physicals: vec![(at[0], 2 * SLOT as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &free);
    assert_eq!(t.used, PAGE as u64, "the page still holds four slots");
    let free = FreedMap {
        physicals: vec![(at[1], 4 * SLOT as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &free);
    assert_eq!(t.used, 0);
    assert_eq!(committed(&p), 0);
    // A GPU small page is the arena's last.
    assert_eq!(p.host().0.borrow().unmapped, vec![(BASE + 3 * PAGE, PAGE)]);
    assert_eq!(p.tally().small_emptied, 1);
}

#[test]
fn a_map_over_the_budget_is_refused_whole_and_the_title_is_told() {
    let mut p = pager(16);
    let mut t = title(3);
    assert!(
        p.alloc_map(&mut t, &one(&[PAGE as u64], &[3 * PAGE as u64]))
            .is_none()
    );
    assert!(t.starved);
    assert_eq!(t.used, 0);
    assert_eq!(committed(&p), 0);
    let tally = p.tally();
    assert_eq!(tally.refused_budget, 1);
    assert_eq!(tally.refused_budget_bytes, 4 * PAGE as u64);
    // One that fits is served.
    assert!(
        p.alloc_map(&mut t, &one(&[PAGE as u64], &[2 * PAGE as u64]))
            .is_some()
    );
}

#[test]
fn a_small_page_refused_during_a_mixed_map_marks_the_title_starved() {
    let mut p = pager(4);
    let mut t = title(1);
    // The estimate rounds both classes together to one page, but CPU and GPU slots cannot
    // share a page, so the second page is refused during the hand-out.
    let shape = one(&[8 * SLOT as u64], &[8 * SLOT as u64]);
    assert!(p.alloc_map(&mut t, &shape).is_none());
    assert!(t.starved);
    assert_eq!(t.used, 0, "the partial map is rolled back");
    assert_eq!(committed(&p), 0, "the partial map is decommitted");
    assert_eq!(p.tally().refused_budget, 1);
    assert_eq!(p.tally().refused_maps, 1);
}

#[test]
fn a_new_small_page_is_refused_when_the_count_stands_at_the_budget() {
    let mut p = pager(4);
    let mut t = title(1);
    t.used = t.budget;
    assert!(p.alloc_map(&mut t, &one(&[SLOT as u64], &[])).is_none());
    assert_eq!(p.tally().refused_budget, 1);
}

#[test]
fn a_map_the_arena_cannot_hold_gives_back_what_it_took() {
    let mut p = pager(4);
    let mut t = title(100);
    // Two pages fit, a block of four after them does not.
    let r = p.alloc_map(
        &mut t,
        &one(&[PAGE as u64, SLOT as u64], &[4 * PAGE as u64]),
    );
    assert!(r.is_none());
    assert_eq!(committed(&p), 0);
    assert_eq!(
        t.used, 0,
        "the title's count keeps nothing of a refused map"
    );
    assert_eq!(p.counted(), 0);
    assert_eq!(p.free_bytes(), 4 * PAGE as u64);
    let tally = p.tally();
    assert_eq!((tally.refused_maps, tally.refused_room), (1, 1));
    assert_eq!(p.breaches().0, 0);
}

#[test]
fn a_commit_the_system_refuses_refuses_the_hand_out() {
    let mut p = pager(4);
    let mut t = title(4);
    p.host().0.borrow_mut().refuse_commit = true;
    assert!(p.alloc_map(&mut t, &one(&[], &[PAGE as u64])).is_none());
    assert_eq!(p.free_bytes(), 4 * PAGE as u64);
    assert_eq!(p.tally().refused_room, 1);
}

#[test]
fn an_extent_the_host_refuses_for_good_is_passed_over_and_leaves_the_free_space() {
    let mut p = pager(4);
    let mut t = title(4);
    let gpu = one(&[], &[PAGE as u64]);
    let top = BASE + 3 * PAGE;
    p.host().0.borrow_mut().cannot.insert(top);
    assert_eq!(p.alloc_map(&mut t, &gpu).unwrap(), [top - PAGE]);
    assert_eq!(p.free_bytes(), 2 * PAGE as u64);
    assert_eq!(p.alloc_map(&mut t, &gpu).unwrap(), [top - 2 * PAGE]);
    assert_eq!(p.tally().refused_room, 0);
    assert_eq!(p.breaches().0, 0);
}

#[test]
fn a_commit_that_finds_backing_the_host_keeps_passes_over_it_in_the_same_hand_out() {
    let mut p = pager(4);
    let mut t = title(4);
    let gpu = one(&[], &[PAGE as u64]);
    let top = BASE + 3 * PAGE;
    p.host().0.borrow_mut().stick.insert(top);
    assert_eq!(p.alloc_map(&mut t, &gpu).unwrap(), [top - PAGE]);
    assert_eq!(p.tally().refused_room, 0);
    assert_eq!(p.alloc_map(&mut t, &gpu).unwrap(), [top - 2 * PAGE], "and in the next");
}

#[test]
fn a_release_that_matches_no_hand_out_is_recorded_and_changes_nothing() {
    let mut p = pager(8);
    let mut t = title(8);
    let at = p.alloc_map(&mut t, &one(&[], &[2 * PAGE as u64])).unwrap()[0];
    let before = (t.used, committed(&p));
    // The wrong address, the wrong size, the wrong class, an address outside.
    for (addr, size, gpu) in [
        (at + PAGE, 2 * PAGE as u64, true),
        (at, 4 * PAGE as u64, true),
        (at, 2 * PAGE as u64, false),
        (BASE + 100 * PAGE, 2 * PAGE as u64, true),
    ] {
        let chunk = vec![(addr, size)];
        let map = if gpu {
            FreedMap {
                physicals: chunk,
                ..FreedMap::default()
            }
        } else {
            FreedMap {
                virtuals: chunk,
                ..FreedMap::default()
            }
        };
        p.free_map(&mut t, &map);
    }
    assert_eq!((t.used, committed(&p)), before);
    assert_eq!(p.breaches().0, 4);
    assert!(p.host().0.borrow().released.is_empty());
    // The real one still goes.
    let map = FreedMap {
        physicals: vec![(at, 2 * PAGE as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &map);
    assert_eq!(t.used, 0);
    assert_eq!(p.host().0.borrow().released, vec![(at, 2 * PAGE)]);
    // Twice is a breach, not a second release.
    p.free_map(&mut t, &map);
    assert_eq!(p.breaches().0, 5);
    assert_eq!(t.used, 0);
}

#[test]
fn a_block_release_must_match_its_committed_page_count_not_just_buddy_capacity() {
    let mut p = pager(16);
    let mut t = title(16);
    // Five committed pages occupy an eight-page buddy block.
    let at = p.alloc_map(&mut t, &one(&[], &[5 * PAGE as u64])).unwrap()[0];
    let wrong = FreedMap {
        physicals: vec![(at, 4 * PAGE as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &wrong);
    assert_eq!(p.breaches().0, 1);
    assert_eq!(t.used, 5 * PAGE as u64);
    assert_eq!(committed(&p), 5);
    assert!(p.host().0.borrow().released.is_empty());

    let correct = FreedMap {
        physicals: vec![(at, 5 * PAGE as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &correct);
    assert_eq!(t.used, 0);
    assert_eq!(committed(&p), 0);
    assert_eq!(p.host().0.borrow().released, vec![(at, 5 * PAGE)]);
}

#[test]
fn slots_not_handed_out_are_not_given_back() {
    let mut p = pager(4);
    let mut t = title(4);
    let at = p.alloc_map(&mut t, &one(&[], &[2 * SLOT as u64])).unwrap()[0];
    let map = FreedMap {
        physicals: vec![(at + 2 * SLOT, 2 * SLOT as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &map);
    assert_eq!(p.breaches().0, 1);
    assert_eq!(t.used, PAGE as u64);
}

#[test]
fn a_block_a_read_still_writes_rests_until_the_read_is_done() {
    let mut p = pager(1);
    let mut t = title(1);
    let at = p.alloc_map(&mut t, &one(&[], &[PAGE as u64])).unwrap()[0];
    p.host().0.borrow_mut().written.push((at, 4096));
    let map = FreedMap {
        physicals: vec![(at, PAGE as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &map);
    // The title's count leaves at the release; the page stays committed and out of reach.
    assert_eq!(t.used, 0);
    assert_eq!(p.resting(), 1);
    assert_eq!(committed(&p), 1);
    assert!(p.alloc_map(&mut t, &one(&[], &[PAGE as u64])).is_none());
    assert_eq!(p.tally().refused_room, 1);
    // The read finishes: the next hand-out settles the block and takes the page.
    p.host().0.borrow_mut().written.clear();
    assert_eq!(
        p.alloc_map(&mut t, &one(&[], &[PAGE as u64])).unwrap()[0],
        at
    );
    assert_eq!(p.resting(), 0);
    assert_eq!(committed(&p), 1);
}

#[test]
fn backing_the_host_cannot_give_back_stays_out_of_the_free_space() {
    for size in [PAGE, SLOT] {
        let mut p = pager(1);
        let mut t = title(1);
        let shape = one(&[], &[size as u64]);
        let at = p.alloc_map(&mut t, &shape).unwrap()[0];
        p.host().0.borrow_mut().refuse_decommit = true;
        p.free_map(
            &mut t,
            &FreedMap {
                physicals: vec![(at, size as u64)],
                ..FreedMap::default()
            },
        );

        assert_eq!(t.used, 0);
        assert_eq!(p.counted(), 0);
        assert_eq!(committed(&p), 1);
        assert_eq!(p.free_bytes(), 0);
        assert_eq!(p.resting(), 1);
        assert_eq!(p.tally().decommits, 0);
        assert!(p.alloc_map(&mut t, &shape).is_none());

        p.host().0.borrow_mut().refuse_decommit = false;
        assert_eq!(p.alloc_map(&mut t, &shape).unwrap(), [at]);
        assert_eq!(p.resting(), 0);
        assert_eq!(p.tally().decommits, 1);
        assert_eq!(committed(&p), 1);
        let log = p.host().0.borrow();
        assert_eq!(log.released, [(at, size)]);
        assert_eq!(log.unmapped, [(at, PAGE)]);
    }
}

#[test]
fn a_map_with_a_page_count_keeps_its_first_slots_of_the_last_virtual_chunk() {
    let mut p = pager(8);
    let mut t = title(8);
    // A virtual chunk of one page, of which the title keeps three slots.
    let at = p.alloc_map(&mut t, &one(&[PAGE as u64], &[])).unwrap()[0];
    let map = FreedMap {
        virtuals: vec![(at, PAGE as u64)],
        kept: 3,
        ..FreedMap::default()
    };
    p.free_map(&mut t, &map);
    assert_eq!(p.breaches().0, 0, "{:?}", p.breaches());
    // The page is a small page now with three slots handed out and 64 KiB counted.
    assert_eq!(t.used, PAGE as u64);
    assert_eq!(p.tally().made_small, 1);
    let next = p.alloc_map(&mut t, &one(&[13 * SLOT as u64], &[])).unwrap()[0];
    assert_eq!(
        next,
        at + 3 * SLOT,
        "the freed slots are the next CPU slots"
    );
    // The three kept slots go back later as the small chunk they now are.
    let map = FreedMap {
        virtuals: vec![(at, 3 * SLOT as u64), (next, 13 * SLOT as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &map);
    assert_eq!(t.used, 0);
    assert_eq!(committed(&p), 0);
    assert_eq!(p.breaches().0, 0);
}

#[test]
fn gpu_chunks_given_back_tell_the_texture_events_and_every_release_tells_the_host() {
    let mut p = pager(8);
    let mut t = title(8);
    let at = p
        .alloc_map(&mut t, &one(&[2 * PAGE as u64], &[2 * PAGE as u64]))
        .unwrap();
    let map = FreedMap {
        virtuals: vec![(at[0], 2 * PAGE as u64)],
        physicals: vec![(at[1], 2 * PAGE as u64)],
        ..FreedMap::default()
    };
    p.free_map(&mut t, &map);
    let log = p.host().0.borrow();
    assert_eq!(log.released.len(), 2);
    assert_eq!(log.unmapped, vec![(at[1], 2 * PAGE)]);
}

/// 2 MiB: the backing's block, a region of the kept-apart space.
const REGION: usize = 32 * PAGE;

/// The regions whose committed pages were committed for more than one kind.
fn mixed_regions(p: &Pager<Fake>) -> Vec<usize> {
    let log = p.host().0.borrow();
    let mut by_region: std::collections::BTreeMap<usize, Kind> = Default::default();
    let mut mixed = Vec::new();
    for (&page, &kind) in &log.kinds {
        let region = (page - BASE) / REGION;
        match by_region.insert(region, kind) {
            Some(other) if other != kind && !mixed.contains(&region) => mixed.push(region),
            _ => {}
        }
    }
    mixed
}

fn hand_out(p: &mut Pager<Fake>, t: &mut Title, kind: Kind, size: u64) -> Option<usize> {
    let shape = if kind == Kind::Cpu { one(&[size], &[]) } else { one(&[], &[size]) };
    Some(p.alloc_map_as(t, &shape, if kind == Kind::Cpu { Kind::Gpu } else { kind })?[0])
}

fn give_back(p: &mut Pager<Fake>, t: &mut Title, kind: Kind, at: usize, size: u64) {
    let map = if kind == Kind::Cpu {
        FreedMap { virtuals: vec![(at, size)], ..FreedMap::default() }
    } else {
        FreedMap { physicals: vec![(at, size)], ..FreedMap::default() }
    };
    p.free_map_as(t, &map, if kind == Kind::Cpu { Kind::Gpu } else { kind });
}

#[test]
fn kinds_kept_apart_never_share_a_2_mib_region_and_join_again_when_given_back() {
    let mut p = pager(8 * 32);
    assert_eq!(p.range_kind(), Kind::Gpu, "a range is a physical hand-out until kinds are kept apart");
    assert!(p.segregate());
    assert_eq!(p.range_kind(), Kind::Range);
    let mut t = title(1 << 20);
    // Placed chunks pack from the top, ranges with the CPU's from the bottom, a region apart.
    let gpu = hand_out(&mut p, &mut t, Kind::Gpu, PAGE as u64).unwrap();
    assert_eq!(gpu, BASE + 8 * REGION - PAGE);
    let cpu = hand_out(&mut p, &mut t, Kind::Cpu, PAGE as u64).unwrap();
    assert_eq!(cpu, BASE);
    let range = hand_out(&mut p, &mut t, Kind::Range, PAGE as u64).unwrap();
    assert_eq!(range, BASE + REGION, "not in the CPU's region, though it has room");
    let small_range = hand_out(&mut p, &mut t, Kind::Range, SLOT as u64).unwrap();
    assert_eq!((small_range - BASE) / REGION, 1, "a range's small page stays in a range region");
    assert_eq!(p.partial_regions(), [1, 1, 1]);
    for (kind, at, size) in [
        (Kind::Gpu, gpu, PAGE as u64),
        (Kind::Cpu, cpu, PAGE as u64),
        (Kind::Range, range, PAGE as u64),
        (Kind::Range, small_range, SLOT as u64),
    ] {
        give_back(&mut p, &mut t, kind, at, size);
    }
    assert_eq!(p.breaches().0, 0);

    // A mixed churn of every kind and size: no region ever holds two kinds.
    let sizes = [0x800, 3 * SLOT as u64, 15 * SLOT as u64, PAGE as u64, 70_000, 3 * PAGE as u64, 5 * PAGE as u64, 40 * PAGE as u64];
    let kinds = [Kind::Cpu, Kind::Gpu, Kind::Range];
    let mut live: Vec<(Kind, usize, u64)> = Vec::new();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut kept_out = 0;
    for _ in 0..3000 {
        let r = next();
        if live.is_empty() || r % 3 != 0 {
            let kind = kinds[(r >> 8) as usize % 3];
            let size = sizes[(r >> 16) as usize % sizes.len()];
            match hand_out(&mut p, &mut t, kind, size) {
                Some(at) => live.push((kind, at, size)),
                None => kept_out += 1,
            }
        } else {
            let (kind, at, size) = live.swap_remove((r >> 8) as usize % live.len());
            give_back(&mut p, &mut t, kind, at, size);
        }
        assert_eq!(mixed_regions(&p), Vec::<usize>::new());
    }
    assert!(live.len() > 20 && kept_out < 3000, "the churn filled the arena in part: {} live", live.len());
    for (kind, at, size) in live.drain(..) {
        give_back(&mut p, &mut t, kind, at, size);
    }
    assert_eq!(p.breaches().0, 0);
    assert_eq!(committed(&p), 0);
    assert_eq!(p.partial_regions(), [0; 3]);
    assert_eq!(p.free_bytes(), (8 * REGION) as u64, "every page free again");
    assert!(
        hand_out(&mut p, &mut t, Kind::Gpu, (8 * REGION) as u64).is_some(),
        "every region joined again: one block of the whole arena fits"
    );
}

#[test]
fn kinds_are_kept_apart_only_from_before_the_first_hand_out() {
    let mut p = pager(64);
    let mut t = title(64);
    hand_out(&mut p, &mut t, Kind::Cpu, PAGE as u64).unwrap();
    assert!(!p.segregate());
    assert!(!p.segregated());
    // Without, a range is the GPU's and shares the GPU's end and pages.
    let range = hand_out(&mut p, &mut t, Kind::Gpu, SLOT as u64).unwrap();
    let placed = hand_out(&mut p, &mut t, Kind::Gpu, SLOT as u64).unwrap();
    assert_eq!(placed, range + SLOT);
    assert_eq!(p.partial_regions(), [0; 3]);
}

#[test]
fn a_block_over_regions_owns_them_and_its_tail_stays_its_kinds() {
    let mut p = pager(4 * 32);
    assert!(p.segregate());
    let mut t = title(1 << 20);
    // 40 pages: a block of 64 at the top, its last 24 pages free for placed chunks only.
    let big = hand_out(&mut p, &mut t, Kind::Gpu, (40 * PAGE) as u64).unwrap();
    assert_eq!(big, BASE + 2 * REGION);
    assert_eq!(p.space.region_kind(((big - BASE) / PAGE) as u32 + 40), Some(Kind::Gpu));
    let range = hand_out(&mut p, &mut t, Kind::Range, (16 * PAGE) as u64).unwrap();
    assert!(range < big, "a range takes a region of its own, not the block's tail");
    let placed = hand_out(&mut p, &mut t, Kind::Gpu, (8 * PAGE) as u64).unwrap();
    assert!(placed >= big + 40 * PAGE && placed < big + 2 * REGION, "the tail is the placed kind's");
    assert_eq!(mixed_regions(&p), Vec::<usize>::new());
}

#[test]
fn with_kinds_kept_apart_a_region_the_host_refuses_is_passed_over_and_a_block_over_it_keeps_the_rest() {
    let mut p = pager(4 * 32);
    assert!(p.segregate());
    let mut t = title(1 << 20);
    let region = |i: usize| BASE + i * REGION;
    // The host refuses the top region whole, as it backs regions whole.
    let cannot = |p: &Pager<Fake>| p.host().0.borrow_mut().cannot.extend((0..32).map(|k| region(3) + k * PAGE));
    // A small placed chunk takes the highest page: each of the top region's is passed over, and
    // the hand-out lands in the region below.
    cannot(&p);
    assert_eq!(hand_out(&mut p, &mut t, Kind::Gpu, PAGE as u64), Some(region(3) - PAGE));
    assert_eq!(p.free_bytes(), (3 * REGION - PAGE) as u64);
    assert_eq!(p.breaches().0, 0);
    // A block of two regions, one of which the host refuses: the other goes back, and serves the
    // next hand-out of a region.
    let mut p = pager(4 * 32);
    assert!(p.segregate());
    cannot(&p);
    assert_eq!(hand_out(&mut p, &mut t, Kind::Gpu, 2 * REGION as u64), Some(region(0)));
    assert_eq!(hand_out(&mut p, &mut t, Kind::Gpu, REGION as u64), Some(region(2)));
    assert_eq!(hand_out(&mut p, &mut t, Kind::Gpu, REGION as u64), None, "region 3 stays out");
}
