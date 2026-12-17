//! The placement's callers, by what is done with their chunks (`dev.pager_vram`: which placed
//! chunks get a card copy, and when).
//!
//! Every store's place function ends with a direct call of `StreamedChunks::place`
//! (`pgResourceMap_WritebackPhysical`, `0x1450f75c0`) on the resource's map. The retail image holds
//! 31 such calls and no other reference to it (no jump, no stored address): the one NV05 already
//! rewrites (`StreamedChunks::place_caller`, the drawable dictionary's) and the 30 here. Each call
//! names its caller by where it returns, as the other developer's caller table does
//! (`game_events.cpp` `kPlacedCallers`): the same twelve bytes before each return.

use super::{CallSite, Check, Checks};

/// What a caller's placed physical chunks are, after the other developer's measurements
/// (Gate 1: bytes changed after placement, by caller).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaceFamily {
    /// Final at placement (0 B changed after it): fragment, drawable, drawable dictionary,
    /// particle and four unnamed stores.
    Commit,
    /// Read from the title's own memory only (texture dictionary; ray-tracing structures, 3,555 B
    /// changed after placement): never given a card copy.
    HostOnly,
    /// Map data: pointers inside the chunks are fixed after placement (20,665 B changed), at the
    /// store's fix-up site, after which the chunks are final.
    MapData,
    /// Map types and meta data: placed, then fixed up as map data are (the other developer holds
    /// them to their fix-up sites too but gives them no card copy).
    PostFixup,
    /// Every other caller (not measured).
    Other,
}

pub const PLACE_FAMILIES: [PlaceFamily; 5] = [
    PlaceFamily::Commit,
    PlaceFamily::HostOnly,
    PlaceFamily::MapData,
    PlaceFamily::PostFixup,
    PlaceFamily::Other,
];

impl PlaceFamily {
    pub fn name(self) -> &'static str {
        match self {
            PlaceFamily::Commit => "commit",
            PlaceFamily::HostOnly => "host_only",
            PlaceFamily::MapData => "map_data",
            PlaceFamily::PostFixup => "post_fixup",
            PlaceFamily::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PlaceCaller {
    /// The `call` of the place function; it returns at `call.rva + 5`.
    pub call: CallSite,
    pub family: PlaceFamily,
}

#[derive(Debug, Clone, Copy)]
pub struct PlaceCount {
    /// Every direct call of the place function but `StreamedChunks::place_caller`.
    pub callers: [PlaceCaller; 30],
    /// The family of `StreamedChunks::place_caller` (the drawable dictionary's).
    pub nv05_caller: PlaceFamily,
    /// The call that follows each fix-up site, `strStreamingModule_MakeHandleIndex(ecx, rdx, r8d)`
    /// (`0x144d9edb0`, a leaf that writes one u32 at rdx): map data (after `0x140465a39`), map
    /// types (after `0x144e8b332`), meta data (after `0x142221646`). The placed chunks are final
    /// here, on the thread that placed them.
    pub post_fixup_calls: [CallSite; 3],
    /// The external allocations' store, whose physical chunks no placement names.
    pub external_maps: ExternalMaps,
    /// The texture dictionary store, whose placed chunks the card never reads at window B.
    pub txd_store: TxdStore,
}

/// The texture dictionary store, `fwTxdStore` (`0x14ab42e88`): a static streaming module, its
/// `first_global_index` at `+8` and its `slot_count` at `+0x10` as every module's (the external
/// store's too). Its place slot (vtable `+0x18`) is `fwTxdStore_PlaceResource` (`0x1423c5540`),
/// whose call of the place function is the `host_only` caller at `0x1423c55c3`: a texture
/// dictionary's chunks are read from the title's own memory, never given a card copy.
#[derive(Debug, Clone, Copy)]
pub struct TxdStore {
    /// The store's static initializer from its vtable on (`0x145bc3fc9`): `lea rax, [rip +
    /// vtable]; vxorps xmm0, xmm0, xmm0; mov [rip + store], rax`.
    pub init: usize,
    pub init_code: &'static [u8],
    /// The vtable's place slot as the image holds it (`fwTxdStore_PlaceResource`).
    pub place_slot: &'static [u8; 8],
}

/// In [`TxdStore::init_code`]: the vtable's `lea` displacement and where it counts from, the
/// store's `mov` displacement and where it counts from.
const TXD_VTABLE_DISP: usize = 3;
const TXD_VTABLE_NEXT: usize = 7;
const TXD_STORE_DISP: usize = 14;
const TXD_STORE_NEXT: usize = 18;
/// The place slot's offset in a streaming module's vtable.
pub const MODULE_PLACE_SLOT: usize = 0x18;

impl TxdStore {
    fn disp(&self, at: usize, next: usize) -> usize {
        let disp = i32::from_le_bytes(self.init_code[at..at + 4].try_into().unwrap());
        (self.init + next).wrapping_add_signed(disp as isize)
    }

    /// The store, as the initializer's `mov` names it.
    pub fn store(&self) -> usize {
        self.disp(TXD_STORE_DISP, TXD_STORE_NEXT)
    }

    /// Its vtable, as the initializer's `lea` names it.
    pub fn vtable(&self) -> usize {
        self.disp(TXD_VTABLE_DISP, TXD_VTABLE_NEXT)
    }
}

/// `strStreamingRequest_InitExternalAllocation` (the cracked-glass vertex buffer's
/// `0x141420e40`, six more callers with mode 3, one with a mode read from memory) adds a record
/// to the ExternalAllocationsStore (`0x14764a920`; record `+0` the resource, `+8` its size, `+0x10`
/// its mode). Its place slot (`+0x18`) is an empty stub: the place function is never called on
/// it, so its physical chunk gets no placement.
///
/// The loader (`0x142593560`) fills each request's resource map (the request `+8`) with
/// `0x144efc720` (called at `0x14259373b` and `0x142593779`). For a request of the external store
/// (module type `0x10`, its index in [`ExternalMaps::store`]'s range), and only for one, that
/// function takes [`ExternalMaps::branch`]: it looks the record up (`0x140f83cd0`) and writes the map
/// itself: mode 1 a virtual chunk, any other mode one physical chunk (`map[1] = 1`, descriptor
/// `0x60000000`) of the record's size. The store's own map builder (vtable `0x1461cea40` slot
/// `+0x70`, `0x141f6e790`) is not on this path: the only call of that slot (`0x14258b7ac`) builds
/// a map on the stack for a request already issued.
///
/// The request's map is not what the pager is asked to allocate. The streaming update
/// (`0x142592c50`, which calls the loader too) sweeps its requests (`0x142590e60`: every live
/// request of the pool, sorted, by state) and has the streaming allocator
/// ([`ExternalMaps::allocator`]) allocate each one's map, the request `+8`
/// ([`ExternalMaps::request_call`], the allocator's one call). The allocator walks the map's
/// chunks and allocates each by itself: a chunk of `0x800` bytes or less of a map its first call
/// (`0x1400f7bd0(map)`, [`ExternalMaps::allocating_call`]) answers true for, from the tiny slab
/// (`StreamedChunks::allocate_tiny`); every other one through [`ExternalMaps::chunk_alloc`], which
/// builds a map of that one chunk in its own frame (counts and size only, no descriptor) and
/// passes it on to the pager's map allocation. So the pager sees one stack map per chunk, the
/// same for every store, and a request allocated again (state 7) is swept again.
#[derive(Debug, Clone, Copy)]
pub struct ExternalMaps {
    /// The branch, from the record lookup's arguments to its jump back (`0x144efc836`).
    pub branch: usize,
    /// Its whole code, checked: `mov edx, [rsp+0x2c]; lea rcx, store; call lookup;
    /// cmp byte [rax+0x10], 1; je virtual; mov ecx, 0x60000000; mov byte [rsi+9], 1;
    /// mov [rsi+0x18], rcx; mov rax, [rax+8]; mov [rsi+0x28], rax; jmp back`, then the virtual
    /// chunk's `mov byte [r14], 1; mov ecx, 0x50000000; jmp`. `rsi` is the request, `r14` its map.
    pub code: &'static [u8],
    /// The streaming allocator, `fn(streamer, map, pending: *mut u8) -> bool` (`0x1450141e0`).
    pub allocator: usize,
    /// Its code up to the tiny slab's call (`StreamedChunks::allocate_tiny`, checked there):
    /// `mov rsi, rdx` (the map, kept), the return for a map of no chunk, `mov rcx, rsi;
    /// call 0x1400f7bd0` ([`ExternalMaps::allocating_call`]), then the loop with the slab: a
    /// chunk of `0x801` bytes or more to `call chunk_alloc` (`rcx` its size, `dl` whether it is
    /// physical), a smaller one to the slab with its class byte set.
    pub allocator_head: &'static [u8],
    /// Its code after that call: the loop without the slab (each chunk to `call chunk_alloc`),
    /// and the returns. Nothing else is called between the first call and a chunk's allocation.
    pub allocator_tail: &'static [u8],
    /// The allocator's one call, in the sweep: `mov r12, [r14]` (the request); its first chunk's
    /// size padded for the call (`[r12+0x28] += byte [r12+0x8b]`); `lea rdx, [r12+8]` (its map);
    /// `call allocator` (`0x1425912f5`).
    pub request_call: usize,
    pub request_call_code: &'static [u8],
    /// `fn(size, physical) -> address` (`0x145014330`): a map of one chunk in its frame
    /// (`[rsp+0x20]`: byte 0 `!physical`, byte 1 `physical`, `+0x20` the size), passed to the
    /// budgeted map allocation (`0x145014370`, which no other code calls).
    pub chunk_alloc: usize,
    pub chunk_alloc_code: &'static [u8],
}

/// The `lea rcx, [rip + disp]` of the external allocations' store in [`ExternalMaps::branch`]'s
/// code, and where its displacement counts from.
pub const EXTERNAL_STORE_DISP: usize = 7;
pub const EXTERNAL_STORE_NEXT: usize = 0xB;

/// The allocator's first call (`0x1400f7bd0`), in [`ExternalMaps::allocator_head`].
pub const EXTERNAL_ALLOCATING_CALL: usize = 0x2B;

/// The tiny slab's call in the allocator, between its head and its tail.
pub const EXTERNAL_ALLOCATOR_TINY_CALL: usize = 0xCC;

impl ExternalMaps {
    /// The external allocations' store (`0x14764a920`, a streaming module), as the branch's own
    /// `lea` names it. The loader takes the branch for a request whose streaming index (the
    /// request `+0`) the module ranges classify as this store's
    /// (`strStreamingModuleMgr_ClassifyIndex(index) == 0x10`, `0x144efc793`): an index from the
    /// store's `first_global_index` (`+8`) for its `slot_count` (`+0x10`).
    pub fn store(&self) -> usize {
        let d = EXTERNAL_STORE_DISP;
        let disp = i32::from_le_bytes(self.code[d..d + 4].try_into().unwrap());
        (self.branch + EXTERNAL_STORE_NEXT).wrapping_add_signed(disp as isize)
    }

    /// The allocator's first call, made once for every request it allocates, with the request's
    /// map in `rcx` (and kept in `rsi`), before any of the map's chunks is allocated.
    pub fn allocating_call(&self) -> CallSite {
        let at = EXTERNAL_ALLOCATING_CALL;
        CallSite {
            rva: self.allocator + at,
            bytes: self.allocator_head[at..at + 5].try_into().unwrap(),
        }
    }

    /// Where [`ExternalMaps::allocator_tail`] starts: after the tiny slab's call.
    pub fn allocator_tail_rva(&self) -> usize {
        self.allocator + EXTERNAL_ALLOCATOR_TINY_CALL + 5
    }
}

impl Checks for PlaceCount {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            callers,
            nv05_caller: _,
            post_fixup_calls,
            external_maps,
            txd_store,
        } = self;
        for (i, c) in callers.iter().enumerate() {
            c.call.push(group, &format!("callers[{i}]"), out);
        }
        for (i, c) in post_fixup_calls.iter().enumerate() {
            c.push(group, &format!("post_fixup_calls[{i}]"), out);
        }
        for (entry, rva, expect) in [
            ("external_maps.branch", external_maps.branch, external_maps.code),
            ("external_maps.allocator_head", external_maps.allocator, external_maps.allocator_head),
            (
                "external_maps.allocator_tail",
                external_maps.allocator_tail_rva(),
                external_maps.allocator_tail,
            ),
            (
                "external_maps.request_call",
                external_maps.request_call,
                external_maps.request_call_code,
            ),
            ("external_maps.chunk_alloc", external_maps.chunk_alloc, external_maps.chunk_alloc_code),
            ("txd_store.init", txd_store.init, txd_store.init_code),
            ("txd_store.place_slot", txd_store.vtable() + MODULE_PLACE_SLOT, txd_store.place_slot),
        ] {
            out.push(Check { group, entry: entry.into(), rva, expect });
        }
    }
}
