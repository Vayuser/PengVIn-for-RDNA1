//! Physical chunks the card never reads from its own memory, handed out in RAM
//! (`dev.pager_vram`): external allocations' and texture dictionaries'.
//!
//! **Texture dictionaries.** The texture dictionary store's placements are `host_only`: no card
//! copy is made of them, because the title's textures are read from the title's own memory (our
//! images are filled from it), never at window B. In a block bound to card memory such a chunk
//! holds card memory nobody fills or reads. Its request is the store's
//! (`fwTxdStore`, [`pengvin_game::hooks::TxdStore`]) when its streaming index lies in the store's
//! range, the same test as below, and every physical chunk of its map is handed out in a CPU
//! block, where window B shows the title's bytes as on the stock pager.
//!
//! **External allocations.**
//! `strStreamingRequest_InitExternalAllocation` with mode 3 (the cracked-glass vertex buffer, the
//! texture streamer's backing textures and readback, Bink's frame planes, three more callers) asks
//! for a physical chunk: the loader's branch for the store writes a map of one physical chunk for
//! any mode but 1, the CPU-only one (packs, saves, animation pages). The ExternalAllocationsStore never places
//! it: its place slot is an empty stub, so the place function never names the chunk, the ledger
//! holds no record of it and no card copy is made, nor are the title's later writes staged. In a
//! block bound to card memory the card would read memory nothing fills; in a CPU block, as on the
//! stock pager, it reads the title's bytes at window B, whichever code writes them.
//!
//! Which requests are the external store's: a request's streaming index (the request `+0`) is
//! the store's when it lies in the store's range of global indices, from its
//! `first_global_index` (`+8`) for its `slot_count` (`+0x10`). That is the loader's own test: it
//! writes such a request's map in a branch it takes when the module ranges classify the index as
//! the store's ([`pengvin_game::hooks::ExternalMaps`]).
//!
//! Which allocation is such a request's: the pager's map allocation never sees a request's map.
//! The streaming allocator ([`ExternalMaps::allocator`](pengvin_game::hooks::ExternalMaps)) takes
//! the request's map (the request `+8`) and allocates its chunks one by one, each through a map of
//! one chunk it builds on its stack, or from the tiny slab; those are all the pager is given. The
//! allocator's first call, with the request's map in `rcx`, goes to [`allocating`]: a map of one
//! physical chunk whose request's index is the store's announces that chunk for the thread, and
//! the thread's next chunk allocation (the pager's map allocation or its tiny one, nothing else
//! being called in between) takes it when it is a physical chunk of that size, and is handed out
//! as a CPU block's ([`StreamPagerOwner::allocate`](super::StreamPagerOwner::allocate) `in_ram`).
//! Its return gives it back as the kind it was handed out as. Every other request's entry clears
//! what the thread announced, so no announcement outlives its request.
//!
//! Counted on the `stats: pager_vram` line: `external_asked`, `external_in_ram`,
//! `external_in_ram_tiny`, and `external_dropped` (a chunk announced that the thread's next
//! allocation was not: left in card memory, where the `unplaced_in_vram_*` counts show it).

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// The first chunk's size in a map ([`super::MAP_HEADER`], [`super::MAP_CHUNK`]).
const SIZE: usize = super::MAP_HEADER + 16;

/// The request's resource map; its streaming index is the request's first field.
const REQUEST_MAP: usize = 8;
/// The streaming index's bits (`strStreamingRequest_SetIndex` keeps flags above them).
const INDEX: u32 = 0x0FFF_FFFF;
/// A streaming module's `first_global_index` and `slot_count` (`strStreamingModule`).
const MODULE_FIRST: usize = 8;
const MODULE_SLOTS: usize = 0x10;

/// The largest chunk the streaming allocator takes from the tiny slab.
const TINY: u64 = 0x800;

/// The stores whose requests' physical chunks are handed out in RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Store {
    /// The external allocations' store: one physical chunk no placement names.
    External = 0,
    /// The texture dictionary store: chunks placed `host_only`, never copied to the card.
    Txd = 1,
}

const STORES: usize = 2;

/// The size of the one physical chunk of `map`, if that is all it holds.
fn one_physical(map: &[u8]) -> Option<u64> {
    let size = u64::from_le_bytes(map.get(SIZE..SIZE + 8)?.try_into().ok()?);
    (map.first() == Some(&0) && map.get(1) == Some(&1) && size != 0).then_some(size)
}

/// Whether `map` is one virtual chunk: what the allocator passes on for a virtual chunk of a
/// request's map, which the CPU's memory takes whatever was announced.
fn one_virtual(map: &[u8]) -> bool {
    map.first() == Some(&1) && map.get(1) == Some(&0)
}

/// Whether streaming index `index` (flags and all, as the request holds it) is one of the
/// `slots` global indices from `first`: the store's.
fn in_module(index: u32, first: u32, slots: u32) -> bool {
    (index & INDEX).checked_sub(first).is_some_and(|slot| slot < slots)
}

/// The sizes of the physical chunks of the request of `index` with `map` to hand out in RAM, in
/// the order the allocator allocates them, and whose store the request is: an external
/// request's one physical chunk, or every physical chunk of a texture dictionary's request.
/// `ranges` are the stores' (`first`, `slots`), by [`Store`].
fn in_ram(index: u32, map: &[u8], ranges: [(u32, u32); STORES]) -> Option<(Store, Vec<u64>)> {
    let (external, txd) = (ranges[Store::External as usize], ranges[Store::Txd as usize]);
    if in_module(index, external.0, external.1) {
        return one_physical(map).map(|size| (Store::External, vec![size]));
    }
    if !in_module(index, txd.0, txd.1) {
        return None;
    }
    let virtuals = usize::from(*map.first()?);
    let sizes: Vec<u64> = super::map_chunks(map)?.skip(virtuals).map(|(_, size)| size).collect();
    (!sizes.is_empty()).then_some((Store::Txd, sizes))
}

/// What a chunk allocation took of what its thread announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taken {
    /// Nothing was announced, or a virtual chunk: any other chunk.
    Nothing,
    /// The next chunk announced: to hand out in RAM.
    InRam(Store),
    /// Chunks were announced and this is not the next of them (another size, another class): the
    /// rest are dropped and stay in card memory.
    Other(Store),
}

/// What the request the streaming allocator was entered for announced for its thread: its store
/// and the sizes of its physical chunks not allocated yet, in order.
#[derive(Default)]
struct Announced {
    store: Option<Store>,
    sizes: Vec<u64>,
    next: usize,
}

impl Announced {
    fn left(&self) -> bool {
        self.store.is_some() && self.next < self.sizes.len()
    }

    /// The thread's next physical chunk allocation; `is_it` says whether it is a chunk of the
    /// size announced next.
    fn take(&mut self, is_it: impl FnOnce(u64) -> bool) -> Taken {
        let Some(store) = self.store.filter(|_| self.next < self.sizes.len()) else {
            return Taken::Nothing;
        };
        if is_it(self.sizes[self.next]) {
            self.next += 1;
            Taken::InRam(store)
        } else {
            self.store = None;
            Taken::Other(store)
        }
    }
}

struct Next(RefCell<Announced>);

impl Next {
    const fn new() -> Self {
        Next(RefCell::new(Announced { store: None, sizes: Vec::new(), next: 0 }))
    }

    /// The streaming allocator was entered for a request whose physical chunks `announced` are
    /// to go to RAM (`None`: any other request). The store of chunks announced before that were
    /// never allocated, if any.
    fn announce(&self, announced: Option<(Store, Vec<u64>)>) -> Option<Store> {
        let mut a = self.0.borrow_mut();
        let left = a.left().then_some(a.store).flatten();
        match announced {
            Some((store, sizes)) => *a = Announced { store: Some(store), sizes, next: 0 },
            None => {
                a.store = None;
                a.sizes.clear();
                a.next = 0;
            }
        }
        left
    }

    /// The pager's map allocation of `map`: a virtual chunk takes nothing.
    fn map(&self, map: &[u8]) -> Taken {
        if one_virtual(map) {
            return Taken::Nothing;
        }
        self.0.borrow_mut().take(|size| one_physical(map) == Some(size))
    }

    /// The tiny slab's allocation of `asked` bytes of its `physical` class: a chunk of
    /// [`TINY`] bytes or less, which the allocator rounds up to the class's 256 bytes. A virtual
    /// one takes nothing.
    fn tiny(&self, asked: u64, physical: bool) -> Taken {
        if !physical {
            return Taken::Nothing;
        }
        self.0.borrow_mut().take(|size| size <= TINY && size.next_multiple_of(0x100) == asked)
    }
}

thread_local! {
    static NEXT: Next = const { Next::new() };
}

/// By [`Store`]: requests whose chunks were announced; chunks handed out in RAM by the map
/// allocation and by the tiny one, and their bytes; requests whose chunks were announced and not
/// all allocated as announced.
static COUNTS: [[AtomicU64; 5]; STORES] = [const { [const { AtomicU64::new(0) }; 5] }; STORES];
const ASKED: usize = 0;
const IN_RAM: usize = 1;
const IN_RAM_TINY: usize = 2;
const DROPPED: usize = 3;
const IN_RAM_BYTES: usize = 4;

fn count(store: Store, what: usize, n: u64) {
    COUNTS[store as usize][what].fetch_add(n, Relaxed);
}

fn taken(taken: Taken) -> Option<Store> {
    match taken {
        Taken::Nothing => None,
        Taken::InRam(store) => Some(store),
        Taken::Other(store) => {
            count(store, DROPPED, 1);
            None
        }
    }
}

/// Whose chunk to hand out in RAM `map` is, which the pager's map allocation is given on this
/// thread, if it is the next chunk announced. Takes the announcement either way.
pub(super) fn takes_map(map: &[u8]) -> Option<Store> {
    taken(NEXT.with(|n| n.map(map)))
}

/// [`takes_map`] for the tiny slab's allocation of `asked` bytes of its `physical` class.
pub(super) fn takes_tiny(asked: u64, physical: bool) -> Option<Store> {
    taken(NEXT.with(|n| n.tiny(asked, physical)))
}

/// A chunk of `store`'s of `bytes` was handed out in RAM, by the `tiny` allocation or the map one.
pub(super) fn handed_out_in_ram(store: Store, tiny: bool, bytes: u64) {
    count(store, if tiny { IN_RAM_TINY } else { IN_RAM }, 1);
    count(store, IN_RAM_BYTES, bytes);
}

/// By [`Store`]: requests announced, chunks handed out in RAM (map, tiny), requests announced and
/// not allocated as announced, and the bytes handed out in RAM (totals), for the
/// `stats: pager_vram` line.
pub(super) fn counts() -> [[u64; 5]; STORES] {
    COUNTS.each_ref().map(|c| c.each_ref().map(|n| n.load(Relaxed)))
}

/// The stores whose requests [`allocating`] looks for, by [`Store`], and the stock test the
/// streaming allocator starts with (`fn(map) -> bool`), set before the allocator's call is pointed
/// here.
static STORE_AT: [AtomicUsize; STORES] = [const { AtomicUsize::new(0) }; STORES];
static STOCK: AtomicUsize = AtomicUsize::new(0);

/// Sets the stores whose requests [`allocating`] looks for (the external allocations' and the
/// texture dictionaries') and the stock test it runs, before the allocator's first call is
/// pointed at [`entry`].
pub(super) fn set_stock(external: usize, txd: usize, slab_test: usize) {
    STORE_AT[Store::External as usize].store(external, Relaxed);
    STORE_AT[Store::Txd as usize].store(txd, Relaxed);
    STOCK.store(slab_test, Relaxed);
}

/// Where the streaming allocator's first call is pointed.
pub(super) fn entry() -> usize {
    allocating as *const () as usize
}

/// A store's range of global indices, as it is now: its first and its slot count (both 0 until
/// the module manager has added it).
fn store_range(store: Store) -> (u32, u32) {
    let at = STORE_AT[store as usize].load(Relaxed) as *const u8;
    if at.is_null() {
        return (0, 0);
    }
    // SAFETY: the title's static store (a streaming module), named by checked code of the image.
    unsafe {
        (
            at.add(MODULE_FIRST).cast::<u32>().read_unaligned(),
            at.add(MODULE_SLOTS).cast::<u32>().read_unaligned(),
        )
    }
}

/// In place of the streaming allocator's first call (`fn(map) -> bool`, whether the map's small
/// chunks go to the tiny slab), with the request's map: announces the physical chunks of an
/// external request or a texture dictionary's for this thread's next chunk allocations, clears
/// what was announced for any other request, then answers as the stock test does.
extern "win64" fn allocating(map: *const u8) -> u8 {
    // SAFETY: the map of a request (the allocator's one caller passes the request `+8`) of at
    // least one chunk (the allocator returns before this call for a map of none), whose counts
    // give its length.
    let (index, bytes) = unsafe {
        let len = super::map_len(std::slice::from_raw_parts(map, 2)).unwrap();
        (map.sub(REQUEST_MAP).cast::<u32>().read_unaligned(), std::slice::from_raw_parts(map, len))
    };
    let announced = in_ram(index, bytes, [store_range(Store::External), store_range(Store::Txd)]);
    if let Some((store, _)) = &announced {
        count(*store, ASKED, 1);
    }
    if let Some(store) = NEXT.with(|n| n.announce(announced)) {
        count(store, DROPPED, 1);
    }
    // SAFETY: the stock test, checked with the allocator's code before its call was pointed here.
    let stock: extern "win64" fn(*const u8) -> u8 = unsafe { std::mem::transmute(STOCK.load(Relaxed)) };
    stock(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bytes of a map of one chunk.
    const ONE_CHUNK: usize = super::super::MAP_HEADER + super::super::MAP_CHUNK;

    /// A map of one chunk: physical, or virtual (mode 1), of `size` bytes.
    fn map(physical: bool, size: u64) -> [u8; ONE_CHUNK] {
        let mut m = [0u8; ONE_CHUNK];
        m[usize::from(physical)] = 1;
        m[SIZE..SIZE + 8].copy_from_slice(&size.to_le_bytes());
        m
    }

    /// A request's map of `virtuals` then `physicals`, each by its size.
    fn map_of(virtuals: &[u64], physicals: &[u64]) -> Vec<u8> {
        let mut m = vec![0u8; super::super::MAP_HEADER];
        m[0] = virtuals.len() as u8;
        m[1] = physicals.len() as u8;
        for &size in virtuals.iter().chain(physicals) {
            let mut chunk = [0u8; super::super::MAP_CHUNK];
            chunk[16..24].copy_from_slice(&size.to_le_bytes());
            m.extend_from_slice(&chunk);
        }
        m
    }

    /// The stores' ranges as the tests lay them out: external from 0x5000, texture dictionaries
    /// from 0x7000, 0x200 slots each.
    const RANGES: [(u32, u32); STORES] = [(0x5000, 0x200), (0x7000, 0x200)];

    #[test]
    fn an_index_is_the_stores_from_its_first_for_its_slot_count_flags_aside() {
        let cases = [
            ("its first", 0x5000, true),
            ("its last", 0x5000 + 0x1FF, true),
            ("one past its last", 0x5000 + 0x200, false),
            ("the module before it", 0x4FFF, false),
            ("its first, the request busy", 0x8000_5000, true),
            ("its first, the request's other flag", 0x1000_5000, true),
            ("no index", 0x0FFF_FFFF, false),
        ];
        for (name, index, want) in cases {
            assert_eq!(in_module(index, 0x5000, 0x200), want, "{name}");
        }
        assert!(!in_module(0x5000, 0x5000, 0), "a store with no slots yet holds none");
    }

    #[test]
    fn an_external_requests_one_physical_chunk_and_a_texture_dictionarys_physical_chunks_go_to_ram() {
        type MapCase<'a> = (&'a str, u32, Vec<u8>, Option<(Store, Vec<u64>)>);
        let cases: [MapCase<'_>; 10] = [
            ("an external request's physical chunk", 0x5007, map_of(&[], &[0x6000]), Some((Store::External, vec![0x6000]))),
            ("another external request's", 0x5009, map_of(&[], &[0x7d0]), Some((Store::External, vec![0x7d0]))),
            ("an external request's virtual chunk", 0x5007, map_of(&[0x6000], &[]), None),
            ("an external request's empty chunk", 0x5007, map_of(&[], &[0]), None),
            ("an external request of two chunks", 0x5007, map_of(&[], &[0x6000, 0x6000]), None),
            ("a streamed resource's chunk of the same shape", 0x9008, map_of(&[], &[0x6000]), None),
            (
                "a texture dictionary's physical chunks, its virtual ones aside",
                0x7003,
                map_of(&[0x2000, 0x800], &[0x40000, 0x10000, 0x600]),
                Some((Store::Txd, vec![0x40000, 0x10000, 0x600])),
            ),
            ("a texture dictionary's, busy", 0x8000_7003, map_of(&[], &[0x8000]), Some((Store::Txd, vec![0x8000]))),
            ("a texture dictionary of virtual chunks only", 0x7003, map_of(&[0x2000], &[]), None),
            ("a drawable's chunks, beside the texture dictionaries", 0x7200, map_of(&[0x2000], &[0x40000]), None),
        ];
        for (name, index, built, want) in cases {
            assert_eq!(in_ram(index, &built, RANGES), want, "{name}");
        }
    }

    #[test]
    fn the_threads_next_physical_allocations_take_the_chunks_announced_in_order_and_only_those() {
        // What the map allocation is given: the allocator's own map of one chunk.
        let cases = [
            ("the chunk announced", map(true, 0x6000), Taken::InRam(Store::External)),
            ("another size", map(true, 0x7000), Taken::Other(Store::External)),
        ];
        for (name, given, want) in cases {
            let next = Next::new();
            assert_eq!(next.announce(Some((Store::External, vec![0x6000]))), None, "{name}");
            assert_eq!(next.map(&given), want, "{name}");
            // Taken either way: the allocation after it, of the same map, is no announced one.
            assert_eq!(next.map(&given), Taken::Nothing, "{name}");
        }
        let next = Next::new();
        assert_eq!(next.map(&map(true, 0x6000)), Taken::Nothing, "nothing announced: a streamed chunk of that size");

        // A texture dictionary's: its virtual chunks come first and take nothing, its physical
        // ones are taken in order, by the map allocation or the tiny slab.
        next.announce(Some((Store::Txd, vec![0x40000, 0x600, 0x10000])));
        assert_eq!(next.map(&map(false, 0x2000)), Taken::Nothing, "a virtual chunk");
        assert_eq!(next.tiny(0x800, false), Taken::Nothing, "a virtual tiny chunk");
        assert_eq!(next.map(&map(true, 0x40000)), Taken::InRam(Store::Txd));
        assert_eq!(next.tiny(0x600, true), Taken::InRam(Store::Txd));
        assert_eq!(next.map(&map(true, 0x10000)), Taken::InRam(Store::Txd));
        assert_eq!(next.map(&map(true, 0x10000)), Taken::Nothing, "all taken");
        // Out of order: the rest are dropped, not matched later.
        next.announce(Some((Store::Txd, vec![0x40000, 0x10000])));
        assert_eq!(next.map(&map(true, 0x10000)), Taken::Other(Store::Txd));
        assert_eq!(next.map(&map(true, 0x40000)), Taken::Nothing);

        // The tiny slab is asked for the chunk's size rounded up to its class's 256 bytes.
        let tiny = [
            ("a tiny chunk, rounded", 0x7d0, 0x800, Taken::InRam(Store::External)),
            ("a whole class size", 0x100, 0x100, Taken::InRam(Store::External)),
            ("another size", 0x7d0, 0x700, Taken::Other(Store::External)),
            ("a chunk too large for the slab", 0x6000, 0x6000, Taken::Other(Store::External)),
        ];
        for (name, announced, asked, want) in tiny {
            let next = Next::new();
            next.announce(Some((Store::External, vec![announced])));
            assert_eq!(next.tiny(asked, true), want, "{name}");
            assert_eq!(next.tiny(asked, true), Taken::Nothing, "{name}");
        }
    }

    #[test]
    fn a_request_entered_after_an_announcement_clears_it_and_tells_what_was_never_allocated() {
        let next = Next::new();
        assert_eq!(next.announce(Some((Store::Txd, vec![0x6000, 0x4000]))), None);
        assert_eq!(next.map(&map(true, 0x6000)), Taken::InRam(Store::Txd));
        // The next request, a streamed resource's of the same shape: nothing left to take.
        assert_eq!(next.announce(None), Some(Store::Txd), "a chunk announced was never allocated");
        assert_eq!(next.map(&map(true, 0x4000)), Taken::Nothing);
        assert_eq!(next.announce(None), None);
        // All allocated: nothing told at the next entry.
        next.announce(Some((Store::External, vec![0x6000])));
        assert_eq!(next.map(&map(true, 0x6000)), Taken::InRam(Store::External));
        assert_eq!(next.announce(None), None);
    }

    /// A streaming request's bytes: its index, its state and its map, contiguous as the title lays them out (the map at `+8`).
    fn request(index: u32, map: Vec<u8>) -> Vec<u8> {
        let mut r = Vec::with_capacity(REQUEST_MAP + map.len());
        r.extend_from_slice(&index.to_le_bytes());
        r.extend_from_slice(&0u32.to_le_bytes());
        r.extend_from_slice(&map);
        r
    }

    /// The stores as streaming modules lay them out: global indices from `+8`, slot count at
    /// `+0x10`.
    static EXTERNAL_MODULE: [u32; 6] = [0, 0, 0x5000, 7, 0x200, 0];
    static TXD_MODULE: [u32; 6] = [0, 0, 0x7000, 7, 0x200, 0];

    /// The stock test's stand-in: tells the map it was given by its first chunk's size.
    extern "win64" fn slab_test(map: *const u8) -> u8 {
        // SAFETY: a map of at least one chunk, as every caller here passes.
        u8::from(unsafe { map.add(SIZE).cast::<u64>().read_unaligned() } <= TINY)
    }

    /// The streaming allocator's first call, as the title makes it for `request`.
    fn enter_the_allocator(request: &[u8]) -> u8 {
        let entry: extern "win64" fn(*const u8) -> u8 = unsafe { std::mem::transmute(entry()) };
        entry(request[REQUEST_MAP..].as_ptr())
    }

    fn of(store: Store, what: usize) -> u64 {
        counts()[store as usize][what]
    }

    // The one test on the module's statics (the stores, the counts, the stock function).
    #[test]
    fn from_the_allocators_entry_only_the_announced_stores_chunks_are_handed_out_in_ram() {
        set_stock(EXTERNAL_MODULE.as_ptr() as usize, TXD_MODULE.as_ptr() as usize, slab_test as *const () as usize);
        // Three of the external store's requests (a physical chunk, a virtual one, another
        // physical one, the first busy) and a streamed resource's request of the first one's very
        // shape.
        let external = [
            request(0x8000_5001, map_of(&[], &[0x6000])),
            request(0x5002, map_of(&[0x2000], &[])),
            request(0x5003, map_of(&[], &[0x4000])),
        ];
        let streamed = request(0x9001, map_of(&[], &[0x6000]));

        // The allocator sorts its requests: the streamed one is allocated between the external
        // ones' allocations, with a map of one chunk of the same size.
        assert_eq!(enter_the_allocator(&streamed), 0, "the stock test's answer");
        assert_eq!(takes_map(&map(true, 0x6000)), None, "a streamed chunk stays in card memory");
        assert_eq!(enter_the_allocator(&external[0]), 0);
        assert_eq!(takes_map(&map(true, 0x6000)), Some(Store::External), "the external chunk goes to RAM");
        assert_eq!(takes_map(&map(true, 0x6000)), None, "and only it: the next one of that size does not");
        // A request allocated again (the title retries one it could not allocate) is told again.
        assert_eq!(enter_the_allocator(&external[0]), 0);
        assert_eq!(takes_map(&map(true, 0x6000)), Some(Store::External));
        // The virtual one announces nothing.
        assert_eq!(enter_the_allocator(&external[1]), 0);
        assert_eq!(takes_map(&map(false, 0x2000)), None);
        // A tiny external chunk reaches the tiny slab, asked for its rounded size.
        let tiny = request(0x5001, map_of(&[], &[0x7d0]));
        assert_eq!(enter_the_allocator(&tiny), 1, "the stock test's answer");
        assert_eq!(takes_tiny(0x800, true), Some(Store::External));
        assert_eq!(of(Store::External, ASKED), 3);
        assert_eq!(of(Store::External, DROPPED), 0);

        // An announcement the next allocation is not (another size) is dropped, not kept for a
        // later one; one never allocated is dropped at the thread's next request.
        assert_eq!(enter_the_allocator(&external[2]), 0);
        assert_eq!(takes_map(&map(true, 0x6000)), None);
        assert_eq!(takes_map(&map(true, 0x4000)), None);
        assert_eq!(of(Store::External, DROPPED), 1);
        assert_eq!(enter_the_allocator(&external[2]), 0);
        assert_eq!(enter_the_allocator(&streamed), 0);
        assert_eq!(takes_map(&map(true, 0x4000)), None);
        assert_eq!(of(Store::External, DROPPED), 2);

        // A texture dictionary: its virtual chunk to the CPU as always, its three physical ones,
        // one of them tiny, to RAM in order; the next request's chunk to card memory.
        let txd = request(0x7004, map_of(&[0x1000], &[0x40000, 0x10000, 0x300]));
        assert_eq!(enter_the_allocator(&txd), 0);
        assert_eq!(takes_map(&map(false, 0x1000)), None);
        assert_eq!(takes_map(&map(true, 0x40000)), Some(Store::Txd));
        handed_out_in_ram(Store::Txd, false, 0x40000);
        assert_eq!(takes_map(&map(true, 0x10000)), Some(Store::Txd));
        handed_out_in_ram(Store::Txd, false, 0x10000);
        assert_eq!(takes_tiny(0x300, true), Some(Store::Txd));
        handed_out_in_ram(Store::Txd, true, 0x300);
        assert_eq!(enter_the_allocator(&streamed), 0);
        assert_eq!(takes_map(&map(true, 0x6000)), None);
        assert_eq!(
            [ASKED, IN_RAM, IN_RAM_TINY, DROPPED, IN_RAM_BYTES].map(|w| of(Store::Txd, w)),
            [1, 2, 1, 0, 0x50300]
        );
    }
}
