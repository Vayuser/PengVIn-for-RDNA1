use super::*;

const MIB: u64 = 1 << 20;
const HEAP: u64 = 0x2_0000_0000;
/// Series X's slot 2: 2,199 MiB, 34 chunks and a short one of 23 MiB.
const SERIES_X: u64 = 0x8970_0000;

#[derive(Default)]
struct Fake {
    commits: Vec<(u64, u64, bool)>,
    releases: Vec<(u64, u64, bool)>,
    refuse: bool,
}

impl Backing for Fake {
    fn commit(&mut self, at: u64, len: u64, cpu_only: bool) -> bool {
        if self.refuse {
            return false;
        }
        self.commits.push((at, len, cpu_only));
        true
    }

    fn release(&mut self, at: u64, len: u64, cpu_only: bool) {
        self.releases.push((at, len, cpu_only));
    }
}

/// A `sysMemPool2Allocator`: 0xa0 bytes, base at +0x20, capacity at +0x30.
struct Guest(Box<[u64; 20]>);

impl Guest {
    fn new(base: u64, capacity: u64) -> Self {
        let mut g = Box::new([0u64; 20]);
        g[BASE / 8] = base;
        g[CAPACITY / 8] = capacity;
        Guest(g)
    }

    fn at(&self) -> usize {
        self.0.as_ptr() as usize
    }

    fn field(&self, at: usize) -> u64 {
        // SAFETY: the box is live.
        unsafe { read(self.at(), at) }
    }
}

fn heap(capacity: u64) -> (Heap<Fake>, Guest) {
    let mut h = Heap::new(Fake::default());
    h.reserved(HEAP, capacity);
    (h, Guest::new(HEAP, capacity))
}

fn low(h: &mut Heap<Fake>, g: &Guest, size: u64, align: u64) -> u64 {
    // SAFETY: the guest object is live.
    unsafe { h.alloc_low(g.at(), size, align, false) }
}

#[test]
fn small_allocations_share_one_chunk_backed_once_and_given_back_with_the_last() {
    let (mut h, g) = heap(SERIES_X);
    let a = low(&mut h, &g, 0x1000, 0x100);
    let b = low(&mut h, &g, 3 * MIB, 0x10000);
    assert_eq!(a, HEAP);
    assert!(b >= a + 0x1000 && b % 0x10000 == 0 && b + 3 * MIB <= HEAP + CHUNK);
    assert_eq!(h.backing.commits, [(HEAP, CHUNK, false)]);
    assert_eq!(g.field(ALLOCATED), 0x1000 + 3 * MIB);
    assert_eq!(g.field(END_OFFSET), SERIES_X);

    // SAFETY: the guest object is live.
    unsafe { h.free(g.at(), a) };
    assert!(h.backing.releases.is_empty(), "b still lives in the chunk");
    // SAFETY: as above.
    unsafe { h.free(g.at(), b) };
    assert_eq!(h.backing.releases, [(HEAP, CHUNK, false)]);
    assert_eq!(g.field(ALLOCATED), 0);
    let s = h.stats();
    assert_eq!((s.gpu_bytes, s.gpu_peak, s.live), (0, CHUNK, 0));
    assert_eq!(
        low(&mut h, &g, 0x1000, 0x100),
        HEAP,
        "the freed chunk is the first again"
    );
}

#[test]
fn a_freed_hole_is_reused_and_the_chunk_fills_before_another_is_backed() {
    let (mut h, g) = heap(SERIES_X);
    let a = low(&mut h, &g, 16 * MIB, 0x100);
    let b = low(&mut h, &g, 16 * MIB, 0x100);
    let c = low(&mut h, &g, 16 * MIB, 0x100);
    // SAFETY: the guest object is live.
    unsafe { h.free(g.at(), b) };
    let d = low(&mut h, &g, 8 * MIB, 0x100);
    assert_eq!(d, b, "the hole wastes less than the chunk's tail");
    let e = low(&mut h, &g, 20 * MIB, 0x100);
    assert_eq!(
        e,
        HEAP + CHUNK,
        "the first chunk has 8 and 16 MiB left, in two pieces"
    );
    assert_eq!(h.backing.commits.len(), 2);
    assert!(a < c);
}

#[test]
fn an_allocation_larger_than_a_chunk_takes_a_span_of_whole_chunks_backed_at_once() {
    let (mut h, g) = heap(SERIES_X);
    let small = low(&mut h, &g, 0x100, 0x100);
    let big = low(&mut h, &g, CHUNK + 1, 0x100);
    assert_eq!(small, HEAP);
    assert_eq!(big, HEAP + CHUNK);
    assert_eq!(h.backing.commits[1], (HEAP + CHUNK, 2 * CHUNK, false));
    assert_eq!(h.get_size(g.at(), big), 2 * CHUNK);
    // SAFETY: the guest object is live.
    unsafe { h.free(g.at(), big) };
    assert_eq!(h.backing.releases, [(HEAP + CHUNK, 2 * CHUNK, false)]);
    assert_eq!(h.get_size(g.at(), big), 0);
}

#[test]
fn the_last_short_chunk_is_backed_only_as_far_as_the_heap_goes() {
    let (mut h, g) = heap(SERIES_X);
    let all = low(&mut h, &g, SERIES_X, 0x100);
    assert_eq!(all, HEAP);
    assert_eq!(h.backing.commits, [(HEAP, SERIES_X, false)]);
    assert_eq!(low(&mut h, &g, 0x100, 0x100), 0, "nothing is left");
    assert_eq!((h.stats().failed_root, h.stats().failed_sub), (1, 0));
}

#[test]
fn a_full_sub_heap_fails_as_the_sub_heaps_and_a_full_heap_as_its_own() {
    let (mut h, g) = heap(SERIES_X);
    let carve = low(&mut h, &g, 2 * MIB, 0x100);
    let sub = Guest::new(carve, 2 * MIB);
    assert_ne!(low(&mut h, &sub, 2 * MIB, 0x100), 0);
    assert_eq!(low(&mut h, &sub, 0x100, 0x100), 0, "the carve is full");
    assert_eq!(low(&mut h, &sub, 4 * MIB, 0x100), 0, "larger than the carve");
    let s = h.stats();
    assert_eq!((s.failed_root, s.failed_sub), (0, 2));
    assert_eq!(low(&mut h, &g, SERIES_X, 0x100), 0, "larger than the heap's room");
    let s = h.stats();
    assert_eq!((s.failed_root, s.failed_sub), (1, 2));
}

#[test]
fn the_pipeline_caches_code_lives_in_ram_apart_from_card_chunks() {
    let (mut h, g) = heap(SERIES_X);
    let card = low(&mut h, &g, 0x1000, 0x100);
    // SAFETY: the guest object is live.
    let code = unsafe { h.alloc_low(g.at(), 246 * MIB, 0x100, true) };
    assert_eq!(code, HEAP + CHUNK);
    assert_eq!(
        h.backing.commits,
        [(HEAP, CHUNK, false), (code, 256 * MIB, true)]
    );
    let s = h.stats();
    assert_eq!(
        (s.gpu_bytes, s.cpu_bytes, s.cpu_only_allocations),
        (CHUNK, 256 * MIB, 1)
    );
    // Even a small CPU-only allocation gets no room in a card chunk.
    // SAFETY: as above.
    let small = unsafe { h.alloc_low(g.at(), 0x1000, 0x100, true) };
    assert_ne!(small / CHUNK, card / CHUNK);
    assert!(h.backing.commits.last().unwrap().2);
    // SAFETY: as above.
    unsafe { h.free(g.at(), code) };
    assert_eq!(h.backing.releases, [(code, 256 * MIB, true)]);
}

#[test]
fn high_end_allocations_are_permanent_at_the_top_of_the_heap() {
    let (mut h, g) = heap(4 * CHUNK);
    // SAFETY: the guest object is live.
    let top = unsafe { h.alloc_high(g.at(), 0x3000, 0x1000, false) };
    assert_eq!(top, HEAP + 4 * CHUNK - 0x3000);
    assert_eq!(h.backing.commits, [(HEAP + 3 * CHUNK, CHUNK, false)]);
    assert_eq!(g.field(HIGH_BYTES), 0x3000);
    assert_eq!(g.field(END_OFFSET), 4 * CHUNK - 0x3000);
    assert_eq!(
        h.get_size(g.at(), top),
        0,
        "the title's GetSize knows no high-end allocation"
    );
    // SAFETY: as above.
    unsafe { h.free(g.at(), top) };
    assert!(h.backing.releases.is_empty(), "a free of one is ignored");
    // The next one lands below it, in the same chunk, with the room above going with it.
    // SAFETY: as above.
    let next = unsafe { h.alloc_high(g.at(), 0x800, 0x1000, false) };
    assert_eq!(next, top - 0x1000);
    assert_eq!(g.field(HIGH_BYTES), 0x3000 + 0x1000);
}

#[test]
fn alignments_are_kept_relative_to_the_heap_and_small_ones_round_to_4() {
    let (mut h, g) = heap(SERIES_X);
    assert_eq!(
        low(&mut h, &g, 0, 0),
        HEAP,
        "size 0 takes 1 byte, alignment 0 takes 0x10"
    );
    let b = low(&mut h, &g, 1, 2);
    assert_eq!(b, HEAP + 0x10);
    let c = low(&mut h, &g, 1, 1);
    assert_eq!(c, HEAP + 0x14, "b took 4 bytes");
    let d = low(&mut h, &g, 0x10, 0x4000);
    assert_eq!(d % 0x4000, 0);
    assert_eq!(h.get_size(g.at(), b), 4);
}

#[test]
#[should_panic(expected = "no power of two")]
fn an_alignment_the_title_never_asks_stops() {
    let (mut h, g) = heap(SERIES_X);
    low(&mut h, &g, 0x100, 0x30);
}

#[test]
fn the_carve_and_what_its_sub_heap_uses_are_counted_with_the_peak_kept_past_the_carve() {
    let (mut h, g) = heap(SERIES_X);
    let other = low(&mut h, &g, 0x1000, 0x100);
    let carve = low(&mut h, &g, 300 * MIB, 0x100);
    let sub = Guest::new(carve, 300 * MIB);
    let a = low(&mut h, &sub, 40 * MIB, 0x100);
    let b = low(&mut h, &sub, 20 * MIB, 0x100);
    // SAFETY: the guest objects are live.
    let top = unsafe { h.alloc_high(sub.at(), 0x10_0000, 0x1000, false) };
    assert_ne!(top, 0);
    // SAFETY: as above.
    unsafe { h.free(sub.at(), a) };
    let s = h.stats();
    assert_eq!(
        s.carve_bytes,
        5 * CHUNK,
        "the carve's whole span, not what the heap's own small allocation took"
    );
    assert_eq!(s.subheap_used, 20 * MIB + MIB);
    assert_eq!(s.subheap_peak, 61 * MIB);
    // SAFETY: as above.
    unsafe { h.free(sub.at(), b) };
    // SAFETY: as above.
    unsafe { h.free(g.at(), carve) };
    let s = h.stats();
    assert_eq!(
        (s.carve_bytes, s.subheap_used, s.subheap_peak),
        (0, 0, 61 * MIB)
    );
    assert_ne!(other, 0);
}

#[test]
fn a_sub_heap_on_a_carve_commits_nothing_and_goes_with_the_carve() {
    let (mut h, g) = heap(SERIES_X);
    let carve = low(&mut h, &g, 300 * MIB, 0x100);
    assert_eq!(carve, HEAP, "a carve can start at the heap's own base");
    let commits = h.backing.commits.len();
    let sub = Guest::new(carve, 300 * MIB);
    let a = low(&mut h, &sub, 0x10000, 0x100);
    let b = low(&mut h, &sub, 0x10000, 0x100);
    assert_eq!((a, b), (carve, carve + 0x10000));
    assert_eq!(
        h.backing.commits.len(),
        commits,
        "the carve is backed already"
    );
    assert_eq!(sub.field(ALLOCATED), 0x20000);
    // SAFETY: the guest objects are live.
    assert_eq!(unsafe { h.largest_free(sub.at()) }, 300 * MIB - 0x20000);
    // SAFETY: as above.
    unsafe { h.free(sub.at(), a) };
    assert!(h.backing.releases.is_empty());
    assert_eq!(h.stats().subheaps, 1);
    // SAFETY: as above.
    unsafe { h.free(g.at(), carve) };
    assert_eq!(h.backing.releases, [(HEAP, 5 * CHUNK, false)]);
    assert_eq!(
        h.get_size(sub.at(), b),
        0,
        "the sub-heap's arena went with its carve"
    );
    assert_eq!(h.stats().subheaps_dropped, 1);
}

#[test]
#[should_panic(expected = "outside anything it handed out")]
fn an_allocator_on_unbacked_heap_memory_stops() {
    let (mut h, g) = heap(SERIES_X);
    low(&mut h, &g, 0x100, 0x100);
    let stray = Guest::new(HEAP + 10 * CHUNK, CHUNK);
    low(&mut h, &stray, 0x100, 0x100);
}

#[test]
fn an_allocator_outside_the_heap_hands_out_its_own_memory_unbacked() {
    let (mut h, _) = heap(SERIES_X);
    let other = Guest::new(0x9_0000_0000, 8 * MIB);
    assert_eq!(low(&mut h, &other, 0x100, 0x100), 0x9_0000_0000);
    assert!(h.backing.commits.is_empty());
}

#[test]
fn largest_free_is_the_longest_free_run_or_a_card_chunks_largest_hole() {
    let (mut h, g) = heap(4 * CHUNK);
    // SAFETY: the guest object is live.
    assert_eq!(unsafe { h.largest_free(g.at()) }, 4 * CHUNK);
    let a = low(&mut h, &g, CHUNK + 1, 0x100);
    let small = low(&mut h, &g, 0x1000, 0x100);
    assert_eq!((a, small), (HEAP, HEAP + 2 * CHUNK));
    // SAFETY: as above.
    assert_eq!(
        unsafe { h.largest_free(g.at()) },
        CHUNK,
        "the last chunk, free; the third has a hole of CHUNK - 0x1000"
    );
    // SAFETY: as above.
    let cpu = unsafe { h.alloc_low(g.at(), 0x10, 0x10, true) };
    assert_eq!(cpu, HEAP + 3 * CHUNK);
    // SAFETY: as above.
    assert_eq!(unsafe { h.largest_free(g.at()) }, CHUNK - 0x1000);
}

#[test]
fn a_chunk_the_card_cannot_back_fails_the_allocation_and_leaves_nothing_live() {
    let (mut h, g) = heap(SERIES_X);
    h.backing.refuse = true;
    assert_eq!(low(&mut h, &g, 0x100, 0x100), 0);
    let s = h.stats();
    assert_eq!((s.refused, s.failed_root, s.failed_sub, s.live, s.gpu_bytes), (1, 1, 0, 0, 0));
    h.backing.refuse = false;
    assert_eq!(low(&mut h, &g, 0x100, 0x100), HEAP);
}

#[test]
#[should_panic(expected = "the heap's allocator moved")]
fn the_heaps_allocator_never_moves() {
    let (mut h, mut g) = heap(SERIES_X);
    low(&mut h, &g, 0x100, 0x100);
    g.0[BASE / 8] = HEAP + CHUNK;
    low(&mut h, &g, 0x100, 0x100);
}

#[test]
fn extents_join_their_neighbours_when_given_back() {
    let mut free = vec![Extent { off: 0, len: 100 }];
    take(&mut free, 0, 10, 20);
    assert_eq!(
        free,
        [Extent { off: 0, len: 10 }, Extent { off: 30, len: 70 }]
    );
    take(&mut free, 1, 30, 70);
    assert_eq!(free, [Extent { off: 0, len: 10 }]);
    give(&mut free, 30, 70);
    give(&mut free, 10, 20);
    assert_eq!(free, [Extent { off: 0, len: 100 }]);
    assert_eq!(
        best_fit(
            &[Extent { off: 1, len: 64 }, Extent { off: 96, len: 16 }],
            16,
            16
        ),
        Some((1, 96))
    );
    assert_eq!(
        best_fit(
            &[Extent { off: 1, len: 64 }, Extent { off: 100, len: 16 }],
            16,
            16
        ),
        Some((0, 16)),
        "100 aligns past the end"
    );
    assert_eq!(
        top_fit(&[Extent { off: 0, len: 100 }], 16, 32),
        Some((0, 64))
    );
}
