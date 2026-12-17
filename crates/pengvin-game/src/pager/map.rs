//! The pager's two entry points over a resource map: every chunk of it gets its memory or
//! none does, and its chunks go back.

use super::{BIG, Counters, Host, Kind, PAGE, Pager, SLOT, round64k, slots_for};

/// A resource map's chunks as the hand-out sees them: the sizes of the virtual chunks (the
/// CPU's) and of the physical ones (the GPU's), in the map's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapShape {
    pub virtuals: Vec<u64>,
    pub physicals: Vec<u64>,
}

/// A resource map's chunks as the release sees them: `(address, size)` of each, virtual
/// ones then physical ones, and the map's page count (`kept`, 0 for none).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FreedMap {
    pub virtuals: Vec<(usize, u64)>,
    pub physicals: Vec<(usize, u64)>,
    pub kept: u16,
}

impl<H: Host> Pager<H> {
    /// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of the map gets
    /// its memory, or none does. The addresses, in the map's order (virtual chunks then
    /// physical ones), or `None` if the map is refused. The caller holds the title's lock.
    pub fn alloc_map(&mut self, t: &mut impl Counters, shape: &MapShape) -> Option<Vec<usize>> {
        self.alloc_map_as(t, shape, Kind::Gpu)
    }

    /// [`Self::alloc_map`] with the physical chunks handed out as `physical` (a range of the GPU
    /// sub-allocator: [`Pager::range_kind`]).
    pub fn alloc_map_as(
        &mut self,
        t: &mut impl Counters,
        shape: &MapShape,
        physical: Kind,
    ) -> Option<Vec<usize>> {
        let kind_of = |gpu: bool| if gpu { physical } else { Kind::Cpu };
        let virtuals = shape.virtuals.len();
        let sizes: Vec<u64> = shape
            .virtuals
            .iter()
            .chain(&shape.physicals)
            .copied()
            .collect();
        // The title's estimate before any hand-out: blocks by their 64 KiB, the slots of
        // the small chunks (4 KiB each, summed in 32 bits) by the 64 KiB pages they would
        // fill together.
        let (mut slots, mut blocks) = (0u32, 0u64);
        for &s in &sizes {
            if s.wrapping_add(4095) < 0x10000 {
                slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
            } else {
                blocks = blocks.wrapping_add(round64k(s));
            }
        }
        let total = blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
        if t.used().wrapping_add(total) > t.budget() {
            t.starve();
            self.refuse_budget(total);
            return None;
        }
        let mut at = Vec::with_capacity(sizes.len());
        for (i, &s) in sizes.iter().enumerate() {
            let gpu = i >= virtuals;
            let got = if s < BIG {
                self.slots(t, slots_for(s), kind_of(gpu))
            } else {
                self.block(round64k(s), kind_of(gpu))
            };
            let Some(got) = got else { break };
            at.push(got);
        }
        if at.len() < sizes.len() {
            // What was handed out goes back, the last first; the title's count keeps only
            // what its small pages did.
            for i in (0..at.len()).rev() {
                let s = sizes[i];
                if s < BIG {
                    self.unslot(t, at[i], slots_for(s), "a refused map's hand-out back");
                } else {
                    let _ = self.unblock(
                        at[i],
                        round64k(s),
                        kind_of(i >= virtuals),
                        "a refused map's hand-out back",
                    );
                }
            }
            self.tally.refused_maps += 1;
            return None;
        }
        for (i, &s) in sizes.iter().enumerate() {
            let kind = kind_of(i >= virtuals);
            if s >= BIG {
                t.set_used(t.used().wrapping_add(round64k(s)));
                match kind {
                    Kind::Cpu => self.tally.blocks_cpu += 1,
                    Kind::Gpu => self.tally.blocks_gpu += 1,
                    Kind::Range => self.tally.blocks_range += 1,
                }
            } else {
                match kind {
                    Kind::Cpu => self.tally.slots_cpu += 1,
                    Kind::Gpu => self.tally.slots_gpu += 1,
                    Kind::Range => self.tally.slots_range += 1,
                }
            }
        }
        t.peak();
        Some(at)
    }

    /// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks go back, but
    /// with a page count (`kept`) the last virtual chunk keeps its first `kept` slots (as a
    /// small page), and the title's loop then walks one chunk fewer from the first. The
    /// caller holds the title's lock.
    pub fn free_map(&mut self, t: &mut impl Counters, map: &FreedMap) {
        self.free_map_as(t, map, Kind::Gpu);
    }

    /// [`Self::free_map`] for physical chunks handed out as `physical`.
    pub fn free_map_as(&mut self, t: &mut impl Counters, map: &FreedMap, physical: Kind) {
        let mut virtuals: &[(usize, u64)] = &map.virtuals;
        if map.kept != 0 {
            if let Some((&(at, size), rest)) = virtuals.split_last() {
                self.trim(t, at, size, map.kept);
                virtuals = rest;
            } else {
                self.breach(format_args!(
                    "a map with a page count and no virtual chunk; the count is not read"
                ));
            }
            if !map.physicals.is_empty() {
                self.breach(format_args!(
                    "a map with a page count and {} physical chunks: the title's release walks its chunks from the \
                     first to one before the last, as here",
                    map.physicals.len()
                ));
            }
        }
        let chunks = virtuals
            .iter()
            .map(|&c| (false, c))
            .chain(map.physicals.iter().map(|&c| (true, c)));
        for (gpu, (at, size)) in chunks {
            let kind = if gpu { physical } else { Kind::Cpu };
            if size < BIG {
                self.unslot(t, at, slots_for(size), "a map's small chunk");
                match kind {
                    Kind::Cpu => self.tally.freed_slots_cpu += 1,
                    Kind::Gpu => self.tally.freed_slots_gpu += 1,
                    Kind::Range => self.tally.freed_slots_range += 1,
                }
                continue;
            }
            let bytes = round64k(size);
            if self.unblock(at, bytes, kind, "a map's chunk").is_none() {
                continue;
            }
            t.set_used(t.used().wrapping_sub(bytes));
            match kind {
                Kind::Cpu => self.tally.freed_cpu += 1,
                Kind::Gpu => self.tally.freed_gpu += 1,
                Kind::Range => self.tally.freed_range += 1,
            }
            if gpu {
                self.host.unmapped(at, bytes as usize);
            }
        }
    }

    /// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots (the title's
    /// release of a map with a page count): the 64 KiB pages past the kept slots' go back
    /// (and leave the title's count), and the kept slots' last page becomes a small page
    /// whose slots past them go back.
    fn trim(&mut self, t: &mut impl Counters, at: usize, size: u64, kept: u16) {
        self.tally.trims += 1;
        let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
        let gone = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
        if size >= BIG {
            let block = self
                .page_of(at)
                .filter(|&p| self.address(p) == at)
                .and_then(|p| self.blocks.get(&p).copied());
            let Some(b) = block else {
                self.breach(format_args!(
                    "a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"
                ));
                return;
            };
            if b.committed != 1 || gone != 0 {
                // The title's trim writer trims chunks of at most 64 KiB, which are one
                // page.
                self.breach(format_args!(
                    "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; \
                     the chunk is kept whole",
                    b.committed
                ));
                return;
            }
            if kept & 0xF != 0 {
                self.unslot(
                    t,
                    at + (usize::from(kept) << 12),
                    16 - u32::from(kept & 0xF),
                    "a trim",
                );
            }
            return;
        }
        // A chunk of slots: the slots past the kept ones go back. Under 61441 bytes the
        // title's own arithmetic would also give back a range of pages that is not there
        // (its 64 KiB rounding of the size is 0 and of the kept slots is not).
        if gone != 0 {
            self.breach(format_args!(
                "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would \
                 mishandle; its slots past those go back"
            ));
        }
        let n = slots_for(size);
        if u32::from(kept) < n {
            self.unslot(
                t,
                at + (usize::from(kept) << 12),
                n - u32::from(kept),
                "a trim of a small chunk",
            );
        }
    }
}

const _: () = assert!(PAGE == 16 * SLOT);
