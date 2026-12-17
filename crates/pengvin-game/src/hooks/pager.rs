//! The title's pager and what it leaves in streamed memory (NV05).
//! Adapted from Vesuvite `larp-game` `hooks/writes.rs` and `hooks/systems.rs` at `08f1e73`.

use super::{CallSite, Check, Checks, Function};

/// The streaming pager's statements about its physical chunks, the bytes
/// the GPU reads of a streamed resource.
#[derive(Debug, Clone, Copy)]
pub struct StreamedChunks {
    /// `xmem_pager_writeback_ranges_if_unaliased_q(map)`: every store's
    /// place function ends with it, on the resource's map, once the
    /// resource is built. It walks the map's physical chunks and on the
    /// console writes their cache lines back only when the pager's two
    /// windows are one: the title's own point at which those chunks are
    /// final. The map: byte +0 the virtual chunks' count, +1 the physical
    /// chunks', chunks of 24 bytes `{source, destination, size}` from +16,
    /// the physical ones after the virtual ones; a destination is an
    /// address in window A.
    pub place: Function,
    /// A retail caller that passes the map in RCX and clears it after placement.
    pub place_caller: CallSite,
    /// `xmem_stream_free_single_chunk_q(address, size, is_physical)`:
    /// gives one chunk's range back to the pager (its address space is
    /// free at once, for the next hand-out).
    pub release: Function,
    /// `xmem_resource_map_release_q(manager, map)`: releases a resource's
    /// chunks, the last first. Chunks under 0x801 bytes go back to the tiny
    /// slab one by one (`release` sees only a slab block that empties),
    /// and a map with a page count at +2 goes back whole
    /// (`xmem_stream_free_resource_map`), neither through `release`.
    pub release_map: Function,
    /// Direct call to the tiny-slab return, bypassing the pager free entry.
    pub release_tiny: CallSite,
    /// The matching tiny-slab allocator call, before it can subdivide a pager slot.
    pub allocate_tiny: CallSite,
    /// The call, in the walk over a placed resource's map chunks, of the tiny slab's
    /// `fn(slab, address, size, is_physical)`: for a chunk of 0x800 bytes or less it finds the
    /// slab page holding `address` in the slab's per-class page table and marks it done (+0xc),
    /// assuming the chunk came from the slab. A chunk the replacement handed out itself has no
    /// slab page, and a slab class never filled has no table to look in (NV05's first run read
    /// that null table and stopped).
    pub mark_tiny: CallSite,
    /// The tiny slab's free, `fn(slab, address)`, which finds the slab page of `address` in the
    /// slab's per-class page table. Every generic free of a slab chunk reaches it through the slab
    /// class's table of functions, at `slab_free_slot` (an offset in the image whose eight bytes
    /// hold the function's address).
    pub slab_free: Function,
    pub slab_free_slot: usize,
    /// Offsets in the image of the title's globals: window A's base (the
    /// CPU's), the windows' size, window B's base (the GPU's).
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    /// The three functions that write the vertices of a vertex-buffer
    /// editor copy, each `fn(owner, ...)` of at most four integer
    /// arguments: `gbuf_vertex_copy_fill_q`,
    /// `gbuf_vertex_copy_fill_from_editor_q`, `gbuf_vertex_copy_fill_b_q`.
    /// The copy's memory is an allocation in the pager's windows that its
    /// vertex buffer uses in place (made before any vertex is written); the
    /// bytes are final when the function returns, with the copy at
    /// owner +32 and its memory at copy +24.
    pub vertex_copy_fills: [Function; 3],
}

impl StreamedChunks {
    /// Decode the physical chunks at the placement boundary, in map order.
    /// The caller supplies the live map bytes and the CPU arena for this pager.
    /// Returned ranges own their values and borrow neither the map nor the arena.
    pub fn placement_ranges(
        &self,
        map: &[u8],
        arena: std::ops::Range<usize>,
    ) -> Option<Box<[std::ops::Range<usize>]>> {
        // Vesuvite apps/larp/src/hooks/pager.rs (896443e): physical entries
        // follow virtual entries; the source field does not describe placement.
        let virtuals = usize::from(*map.first()?);
        let physicals = usize::from(*map.get(1)?);
        let start = 16 + 24 * virtuals;
        let end = start + 24 * physicals;
        let mut ranges = Vec::with_capacity(physicals);
        for chunk in map.get(start..end)?.as_chunks::<24>().0 {
            let at = usize::try_from(u64::from_le_bytes(chunk[8..16].try_into().ok()?)).ok()?;
            let len = usize::try_from(u64::from_le_bytes(chunk[16..24].try_into().ok()?)).ok()?;
            if len == 0 {
                continue;
            }
            let end = at.checked_add(len)?;
            if at == 0 || at < arena.start || end > arena.end {
                return None;
            }
            ranges.push(at..end);
        }
        Some(ranges.into_boxed_slice())
    }
}

/// The streaming pager's entry points, which the layer's allocator
/// (`larp_gpu::pager`) replaces whole: every call the rest of the title
/// makes into the pager for memory, and the readback's destination, which
/// decides between a copy and a read in place by the pager's windows. Each
/// `entry` is the function's first whole instructions, compared before the
/// replacement's jump is written over them.
#[derive(Debug, Clone, Copy)]
pub struct StreamPager {
    /// `xmem_pager_init(window_size, pool_size) -> bool`: reserves (or takes
    /// the prereserved) windows, the pool's physical pages, its view and the
    /// pager's copy queue; 0 if window A is already set. Its one caller is
    /// `xmem_pager_init_from_budget`, at the graphics init, after the device.
    pub init: Function,
    /// `xmem_pager_alloc_resource_map(cmds, map) -> bool` and
    /// `xmem_pager_free_resource_map(cmds, map)`, under `g_xmem_pager_lock`;
    /// reached through the stream devices' vfns.
    pub alloc_map: Function,
    pub free_map: Function,
    /// `xmem_pager_span_encode(address, size) -> u64`: a read's destination
    /// as a span of pool pages, 0 for none (the read then names the address).
    pub span_encode: Function,
    /// Records physical page operations in a title command context.
    pub record_mapping: Function,
    /// `fn(size) -> address`: a range of the window for the title's GPU sub-allocator (lock
    /// `+0x9c3e0e8`), taken from the pager's block allocator and given as its window-B address;
    /// the caller then records a mapping of it (operation 2) in a command context. And
    /// `fn(address, size)`, its return (window-B address, after an operation 5), straight to the
    /// pager's block free. Both stock functions read the pager's page table, which only the stock
    /// init makes.
    pub range_alloc: Function,
    pub range_free: Function,
    /// `fn(address, size) -> bool`: whether a read still lands in any page of the range (in
    /// window A or B), from the pager's per-page in-flight counts and page table. Asked by the
    /// title's resource state walker (`+0x4fd22d0`) of streamed resources.
    pub range_busy: Function,
    /// Stock journal consumer's empty-range branch and cursor/counter reset.
    pub mapping_journal_checks: [(usize, &'static [u8]); 2],
    /// The read producer's page-list probe. It returns zero before consulting
    /// the pager windows if the title's physical pool handle is null.
    pub page_list_probe: Function,
    /// Physical pool handle for the page-list probe. The stock init sets it.
    pub pool_handle: usize,
    /// `xmem_readback_item_alloc_dest_q(item) -> i64`, and the title
    /// functions it calls: the format substitution, the blocks of a
    /// dimension, the bits per element, the getter's make and set, whether
    /// a copy is wanted, `xmem_new16`, the size of a plain texture.
    pub readback_dest: Function,
    pub readback_calls: ReadbackCalls,
    /// The stock readback branch that compares window A and B and skips the
    /// copy decision when both names refer to the same address.
    pub readback_window_check: (usize, &'static [u8]),
    /// The stock block allocator's totals: bytes of every block and range handed out, and the
    /// rest of their powers of two (`+0x71bfaf8`, `+0x71bfb00`).
    pub block_totals: [usize; 2],
    /// Offsets in the image of `g_xmem_pager_lock` and the functions that
    /// take and give it.
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget`,
    /// `g_mem_stream_starved`, the used count's peak.
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: ten budgets of eight bytes each,
    /// set with the pool's by `xmem_set_stream_budgets`.
    pub categories: usize,
    /// `g_mem_pager_window_A_prereserved` and
    /// `g_mem_pager_window_size_prereserved`: the windows the boot reserved
    /// (`xmem_init_memtype_heaps`), whose size overrides the init's argument.
    pub prereserved: usize,
    /// Window B base reserved alongside A by boot.
    pub prereserved_b: usize,
    /// The RIP-relative load of the boot-reserved B base in stock init.
    pub prereserved_b_load: (usize, &'static [u8]),
    pub prereserved_size: usize,
    /// The windows' bases and size.
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
}

/// Title functions `xmem_readback_item_alloc_dest_q` calls, by offset.
#[derive(Debug, Clone, Copy)]
pub struct ReadbackCalls {
    /// `fn(format) -> format`, for formats 20, 40, 55 and 118.
    pub substitute: usize,
    /// `fn(dimension, format, 0) -> blocks`.
    pub blocks: usize,
    /// `d3dx_format_bits_per_element_q(format)`.
    pub bits: usize,
    /// `fn(&block) -> getter` and `fn(item, getter)`.
    pub getter: usize,
    pub set_getter: usize,
    /// `tex_readback_copy_wanted_q(attributes, flags)`.
    pub copy_wanted: usize,
    /// `xmem_new16(size)`.
    pub new16: usize,
    /// `fn(&item.desc) -> bytes`.
    pub plain_size: usize,
}

impl Checks for StreamedChunks {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        // Every field is named, as in `Pieces`.
        let Self {
            place,
            place_caller,
            release,
            release_map,
            release_tiny,
            allocate_tiny,
            mark_tiny,
            slab_free,
            slab_free_slot: _,
            window_a: _,
            window_size: _,
            window_b: _,
            vertex_copy_fills,
        } = self;
        place.push(group, "place", out);
        place_caller.push(group, "place_caller", out);
        release.push(group, "release", out);
        release_map.push(group, "release_map", out);
        release_tiny.push(group, "release_tiny", out);
        allocate_tiny.push(group, "allocate_tiny", out);
        mark_tiny.push(group, "mark_tiny", out);
        slab_free.push(group, "slab_free", out);
        for (i, f) in vertex_copy_fills.iter().enumerate() {
            f.push(group, &format!("vertex_copy_fills[{i}]"), out);
        }
    }
}

impl Checks for StreamPager {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        // Every field is named, as in `Pieces`.
        let Self {
            init,
            alloc_map,
            free_map,
            span_encode,
            record_mapping,
            range_alloc,
            range_free,
            range_busy,
            mapping_journal_checks,
            page_list_probe,
            pool_handle: _,
            readback_dest,
            readback_calls: _,
            readback_window_check,
            block_totals: _,
            lock: _,
            lock_fn: _,
            unlock_fn: _,
            used: _,
            budget: _,
            starved: _,
            peak: _,
            categories: _,
            prereserved: _,
            prereserved_b: _,
            prereserved_b_load,
            prereserved_size: _,
            window_a: _,
            window_size: _,
            window_b: _,
        } = self;
        init.push(group, "init", out);
        out.push(Check {
            group,
            entry: "prereserved_b_load".into(),
            rva: prereserved_b_load.0,
            expect: prereserved_b_load.1,
        });
        alloc_map.push(group, "alloc_map", out);
        free_map.push(group, "free_map", out);
        span_encode.push(group, "span_encode", out);
        record_mapping.push(group, "record_mapping", out);
        range_alloc.push(group, "range_alloc", out);
        range_free.push(group, "range_free", out);
        range_busy.push(group, "range_busy", out);
        for (index, &(rva, expect)) in mapping_journal_checks.iter().enumerate() {
            out.push(Check {
                group,
                entry: format!("mapping_journal_checks[{index}]"),
                rva,
                expect,
            });
        }
        page_list_probe.push(group, "page_list_probe", out);
        readback_dest.push(group, "readback_dest", out);
        out.push(Check {
            group,
            entry: "readback_window_check".into(),
            rva: readback_window_check.0,
            expect: readback_window_check.1,
        });
    }
}

#[cfg(test)]
mod placement_tests {
    use crate::{RETAIL_BLAKE3, hooks::table::HOOKS};

    fn map() -> Vec<u8> {
        let mut bytes = vec![0; 16 + 3 * 24];
        bytes[0] = 1;
        bytes[1] = 2;
        // The virtual entry and the physical sources are outside the arena.
        bytes[16..40].fill(0xff);
        for (i, address) in [0x3800u64, 0x2000].into_iter().enumerate() {
            let entry = 40 + i * 24;
            bytes[entry..entry + 8].fill(0xff);
            bytes[entry + 8..entry + 16].copy_from_slice(&address.to_le_bytes());
            bytes[entry + 16..entry + 24].copy_from_slice(&0x800u64.to_le_bytes());
        }
        bytes
    }

    fn streamed() -> super::StreamedChunks {
        HOOKS
            .iter()
            .find(|hooks| hooks.blake3 == RETAIL_BLAKE3)
            .unwrap()
            .streamed
            .unwrap()
    }

    #[test]
    fn page_list_probe_checks_the_declared_pool_handle() {
        let pager = HOOKS[0].stream_pager.unwrap();
        let probe = pager.page_list_probe;
        let displacement = i32::from_le_bytes(probe.entry[3..7].try_into().unwrap());
        assert_eq!(
            (probe.rva + 8).wrapping_add_signed(displacement as isize),
            pager.pool_handle
        );
    }

    #[test]
    fn the_range_allocator_calls_the_pagers_block_allocator() {
        let pager = HOOKS[0].stream_pager.unwrap();
        let entry = pager.range_alloc.entry;
        let displacement = i32::from_le_bytes(entry[5..9].try_into().unwrap());
        assert_eq!(
            (pager.range_alloc.rva + 9).wrapping_add_signed(displacement as isize),
            0x221_B9E0
        );
        // The free adds window A to its argument: the displacement names the window_a global.
        let entry = pager.range_free.entry;
        let displacement = i32::from_le_bytes(entry[3..7].try_into().unwrap());
        assert_eq!(
            (pager.range_free.rva + 7).wrapping_add_signed(displacement as isize),
            pager.window_a
        );
    }

    #[test]
    fn the_tiny_mark_call_reaches_the_slab_page_marker() {
        // 0x75_7FC7 + 5 + 0x04C5_E2D4: the marker, past the walk's own entry at 0x75_7F80.
        assert_eq!(streamed().mark_tiny.target(), 0x53B_62A0);
    }

    #[test]
    fn placement_caller_targets_the_verified_entry() {
        let streamed = streamed();
        assert_eq!(streamed.place_caller.target(), streamed.place.rva);
    }

    #[test]
    fn placement_copies_physical_destinations_in_map_order() {
        let mut bytes = map();
        let ranges = streamed().placement_ranges(&bytes, 0x2000..0x4000).unwrap();
        bytes.fill(0);
        assert_eq!(&*ranges, &[0x3800..0x4000, 0x2000..0x2800]);
    }

    #[test]
    fn placement_rejects_truncated_outside_and_wrapping_destinations() {
        let mut bytes = map();
        let streamed = streamed();
        assert!(
            streamed
                .placement_ranges(&bytes[..bytes.len() - 1], 0x2000..0x4000)
                .is_none()
        );
        assert!(streamed.placement_ranges(&bytes, 0x2000..0x3fff).is_none());
        bytes[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(streamed.placement_ranges(&bytes, 0..usize::MAX).is_none());
    }
}
