//! Runtime ownership of streamed pager memory under the default feed.

mod backing;
mod external;
pub(crate) mod ledger;
mod held;
pub(crate) mod startup;
mod title_writes;
pub(crate) mod vram;
#[cfg(test)]
use backing::GRAIN;
mod stats;

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
};

use pengvin_game::{
    hooks::StreamedChunks,
    pager::{self, Counters, FreedMap, Host, MapShape, PAGE, Pager, SLOT},
};
use pengvin_hle::{PagerAllocation, PagerAllocations};

/// Check the entire exact-build hook table before preparing any pager write.
pub(crate) fn preflight(
    hash: &str,
    image: &dyn pengvin_game::hooks::Image,
) -> anyhow::Result<(
    &'static pengvin_game::hooks::StreamPager,
    &'static StreamedChunks,
)> {
    let hooks = pengvin_game::hooks::for_build(hash, image)?;
    let pager = hooks
        .stream_pager
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing stream pager hook group"))?;
    let placement = hooks
        .streamed
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing streamed placement hook group"))?;
    Ok((pager, placement))
}

const MAP_HEADER: usize = 16;
const MAP_CHUNK: usize = 24;

fn map_len(bytes: &[u8]) -> Option<usize> {
    Some(MAP_HEADER + MAP_CHUNK * (usize::from(*bytes.first()?) + usize::from(*bytes.get(1)?)))
}

fn map_chunks(bytes: &[u8]) -> Option<impl Iterator<Item = (usize, u64)> + '_> {
    Some(
        bytes
            .get(MAP_HEADER..map_len(bytes)?)?
            .as_chunks::<MAP_CHUNK>().0.iter()
            .map(|chunk| {
                let address = usize::from_le_bytes(chunk[8..16].try_into().unwrap());
                let size = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
                (address, size)
            }),
    )
}

struct Handout {
    id: PagerAllocation,
    len: usize,
    size: u64,
    gpu: bool,
    /// The kind its blocks were taken as, which its return gives back as: a virtual chunk's CPU;
    /// a physical chunk's GPU (in card memory with `dev.pager_vram`), range, or CPU for an
    /// external allocation's or a texture dictionary's ([`StreamPagerOwner::allocate`]).
    kind: pager::Kind,
    direct_tiny: bool,
    /// Counted in the title's streaming budget (`g_mem_stream_pool_used`): every hand-out of a
    /// resource map; not a range the title's GPU sub-allocator takes from the window.
    budgeted: bool,
    /// Parts the title gave back while the rest stays in use, `(start, end)`, merged. The
    /// hand-out goes back whole once they cover it.
    released: Vec<(usize, usize)>,
    /// The committed length the title's size asks for: `len` but for a reserved range, which the
    /// owner rounds up to whole backing blocks so that it owns them alone.
    asked_len: usize,
}

/// The counters a hand-out outside the title's streaming budget is made and given back under: the
/// title's own pager never counted those ranges, so neither its used count nor its budget is
/// touched.
#[derive(Default)]
struct Unbudgeted(u64);

impl Counters for Unbudgeted {
    fn used(&self) -> u64 {
        self.0
    }
    fn set_used(&mut self, used: u64) {
        self.0 = used;
    }
    fn budget(&self) -> u64 {
        u64::MAX
    }
    fn starve(&mut self) {}
    fn peak(&mut self) {}
}

/// Adds `[start, end)` to merged, sorted `parts`; false when it overlaps a part already there.
fn add_part(parts: &mut Vec<(usize, usize)>, start: usize, end: usize) -> bool {
    if parts.iter().any(|&(s, e)| start < e && s < end) {
        return false;
    }
    parts.push((start, end));
    parts.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(parts.len());
    for &(s, e) in parts.iter() {
        match merged.last_mut() {
            Some(last) if last.1 == s => last.1 = e,
            _ => merged.push((s, e)),
        }
    }
    *parts = merged;
    true
}

/// Why a released chunk was left with the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Its address is 0.
    Null,
    /// No live hand-out starts at its address.
    NotHandedOut,
    /// The map names it twice.
    Twice,
    /// It was handed out as the other kind (virtual against physical).
    OtherKind,
    /// Its size needs another committed extent than the one handed out.
    OtherSize,
    /// Its size is in the other size class (slots against a block).
    OtherSizeClass,
    /// Its page count does not fit the hand-out.
    Trim,
    /// The map has a page count and no virtual chunk (the count is not read).
    PageCountWithoutVirtual,
}

/// A live hand-out, as a refusal names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Holder {
    pub start: usize,
    pub len: usize,
    pub size: u64,
    pub gpu: bool,
    pub tiny: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RefusedChunk {
    /// The chunk's place in the map (virtuals first).
    pub index: usize,
    pub at: usize,
    pub size: u64,
    pub gpu: bool,
    pub why: Refused,
    /// The live hand-out holding `at`, if any.
    pub holder: Option<Holder>,
}

/// What [`StreamPagerOwner::free_map_reporting`] gave back and left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReleaseReport {
    pub returned: usize,
    /// Parts of live hand-outs given back (each counted once; one that completed its hand-out
    /// also counts that hand-out in `returned`).
    pub parts: usize,
    pub refused: Vec<RefusedChunk>,
}

struct Return {
    at: usize,
    id: PagerAllocation,
    keep: usize,
    map: FreedMap,
    budgeted: bool,
    /// The kind it was handed out as.
    kind: pager::Kind,
    /// A placed physical chunk's (`dev.pager_vram`): true once the card's work that may read
    /// its card copy has finished, so the extent may be handed out and copied over again.
    fence: Option<Passed>,
    /// Whether it ever waited for its fence.
    waited: bool,
}

/// Whether a reuse fence has passed.
pub(crate) type Passed = Box<dyn Fn() -> bool + Send>;
/// Makes a reuse fence at a release: it passes once the card's work active then has finished.
pub(crate) type Fence = Box<dyn Fn() -> Passed + Send>;

/// What [`StreamPagerOwner::census`] counts.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Census {
    pub tally: pager::Tally,
    /// The allocator's own count of what is handed out (blocks rounded to 64 KiB, small pages).
    pub counted: u64,
    /// Bytes of the arena in no hand-out and in no resting block.
    pub free: u64,
    /// Live hand-outs, their committed bytes, how many are the GPU's and how many tiny.
    pub handouts: u64,
    pub handout_bytes: u64,
    pub gpu: u64,
    pub tiny: u64,
    /// Returns waiting for their writers to drain, and blocks waiting for a decommit.
    pub retiring: u64,
    pub resting: u64,
    pub breaches: u64,
    /// Hand-outs partly given back, the bytes given back of them (held until the rest goes),
    /// and the ranges handed out to the title's GPU sub-allocator.
    pub partial: u64,
    pub part_bytes: u64,
    pub ranges: u64,
    /// Returns of placed chunks that waited for the card before reuse (total), and waiting now.
    pub reuse_waits: u64,
    pub fenced: u64,
    /// 2 MiB regions held in part by each kind (CPU, placed, range; kinds kept apart only).
    pub regions: [u64; 3],
}

pub(crate) struct StreamPagerOwner<H: Host> {
    pager: Pager<H>,
    arena: Range<usize>,
    allocations: Arc<PagerAllocations>,
    live: BTreeMap<usize, Handout>,
    pending: Vec<Return>,
    stopping: bool,
    /// Live bytes of the ranges handed to the title's GPU sub-allocator: they come out of the
    /// stock pager's one physical pool too, so streaming is admitted only into what they leave.
    range_bytes: u64,
    /// The stock block allocator's totals (`+0x71bfaf8`, `+0x71bfb00`): the bytes of every block
    /// and range handed out, and what their power-of-two blocks left over.
    stock_totals: [u64; 2],
    /// With kinds kept apart (`dev.pager_vram`): a placed chunk given back is not handed out
    /// again before this fence, made at its release, passes.
    fence: Option<Fence>,
    reuse_waits: u64,
}

/// The stock block allocator's account of a block or range of `size` bytes: its bytes (64 KiB
/// rounded) and the rest of the power of two of pages it took.
fn stock_block(size: u64) -> [u64; 2] {
    let bytes = pager::round64k(size).max(PAGE as u64);
    let pow2 = (bytes / PAGE as u64).next_power_of_two() * PAGE as u64;
    [bytes, pow2 - bytes]
}

impl<H: Host> StreamPagerOwner<H> {
    pub(crate) fn new(host: H, arena: Range<usize>) -> Option<Self> {
        let len = arena.end.checked_sub(arena.start)?;
        if !arena.start.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
            return None;
        }
        u32::try_from(len / PAGE).ok()?;
        Some(Self {
            pager: Pager::new(host, arena.start, len),
            allocations: Arc::new(PagerAllocations::new(arena.clone())?),
            arena,
            live: BTreeMap::new(),
            pending: Vec::new(),
            stopping: false,
            range_bytes: 0,
            stock_totals: [0; 2],
            fence: None,
            reuse_waits: 0,
        })
    }

    /// Keeps virtual chunks, placed chunks and ranges in 2 MiB blocks of their own
    /// (`dev.pager_vram`), and holds each placed chunk given back from reuse until `fence`'s
    /// fence passes. Only before the first hand-out: false after it.
    pub(crate) fn keep_kinds_apart(&mut self, fence: Fence) -> bool {
        if !self.pager.segregate() {
            return false;
        }
        self.fence = Some(fence);
        true
    }

    /// The kind physical chunks of a hand-out are made as: a range's, or a resource map's.
    fn physical_kind(&self, budgeted: bool) -> pager::Kind {
        if budgeted { pager::Kind::Gpu } else { self.pager.range_kind() }
    }

    /// The stock block allocator's totals as it would keep them: bytes and leftover.
    pub(crate) fn stock_totals(&self) -> [u64; 2] {
        self.stock_totals
    }

    /// Live bytes of the GPU sub-allocator's ranges.
    pub(crate) fn range_bytes(&self) -> u64 {
        self.range_bytes
    }

    fn count_out(&mut self, len: usize, size: u64, budgeted: bool, sign: i8) {
        let apply = |v: &mut u64, d: u64| {
            *v = if sign > 0 {
                v.saturating_add(d)
            } else {
                v.saturating_sub(d)
            };
        };
        if !budgeted {
            apply(&mut self.range_bytes, len as u64);
        }
        if !budgeted || size >= pager::BIG {
            let [bytes, waste] = stock_block(size);
            apply(&mut self.stock_totals[0], bytes);
            apply(&mut self.stock_totals[1], waste);
        }
    }

    /// What the owner holds now and what its allocator did so far, for the `stats: pager` line.
    pub(crate) fn census(&self) -> Census {
        let mut census = Census {
            tally: self.pager.tally(),
            counted: self.pager.counted(),
            free: self.pager.free_bytes(),
            retiring: self.pending.len() as u64,
            resting: self.pager.resting() as u64,
            breaches: self.pager.breaches().0,
            reuse_waits: self.reuse_waits,
            fenced: self.pending.iter().filter(|r| r.fence.as_ref().is_some_and(|f| !f())).count() as u64,
            regions: self.pager.partial_regions(),
            ..Census::default()
        };
        for handout in self.live.values() {
            census.handouts += 1;
            census.handout_bytes += handout.len as u64;
            census.gpu += u64::from(handout.gpu);
            census.tiny += u64::from(handout.direct_tiny);
            census.ranges += u64::from(!handout.budgeted);
            if !handout.released.is_empty() {
                census.partial += 1;
                census.part_bytes += handout
                    .released
                    .iter()
                    .map(|&(s, e)| (e - s) as u64)
                    .sum::<u64>();
            }
        }
        census
    }

    /// Register once, before the first map address is exposed to the title.
    pub(crate) fn register(&self) -> bool {
        pengvin_hle::register_pager_allocations(self.allocations.clone())
    }

    /// Decode the retail map, allocate its complete shape, then publish the
    /// destination fields and first-destination header alias together. `in_ram`: its physical
    /// chunks are ones the card never reads from its own memory (an external allocation's, which
    /// no placement names and so no card copy fills, or a texture dictionary's, placed `host_only`):
    /// they go to CPU blocks, never in card memory, where the card reads the title's bytes.
    pub(crate) fn allocate(&mut self, counters: &mut impl Counters, map: &mut [u8], in_ram: bool) -> bool {
        let Some(chunks) = map_chunks(map) else {
            return false;
        };
        let mut sizes = chunks.map(|(_, size)| size);
        let shape = MapShape {
            virtuals: sizes.by_ref().take(usize::from(map[0])).collect(),
            physicals: sizes.collect(),
        };
        if shape.virtuals.is_empty() && shape.physicals.is_empty() {
            return false;
        }
        self.settle(counters);
        let Some(addresses) = self.hand_out(counters, &shape, true, in_ram) else {
            return false;
        };
        map[8..16].copy_from_slice(&addresses[0].to_le_bytes());
        for (i, at) in addresses.into_iter().enumerate() {
            let field = MAP_HEADER + i * MAP_CHUNK + 8;
            map[field..field + 8].copy_from_slice(&at.to_le_bytes());
        }
        true
    }

    pub(crate) fn release(
        &mut self,
        counters: &mut impl Counters,
        map: &[u8],
    ) -> Option<ReleaseReport> {
        let mut chunks = map_chunks(map)?;
        Some(self.free_map_reporting(
            counters,
            &FreedMap {
                virtuals: chunks.by_ref().take(usize::from(map[0])).collect(),
                physicals: chunks.collect(),
                kept: u16::from_le_bytes(map[2..4].try_into().unwrap()),
            },
        ))
    }

    pub(crate) fn alloc_map(
        &mut self,
        counters: &mut impl Counters,
        shape: &MapShape,
    ) -> Option<Vec<usize>> {
        self.settle(counters);
        self.hand_out(counters, shape, true, false)
    }

    /// A range of `size` bytes for the title's GPU sub-allocator (in place of the stock
    /// pager's block allocator, `+0x43c4830`): a physical hand-out outside the streaming budget,
    /// a range whose pages the title maps itself, a part at a time,
    /// by recording mappings (as the stock pager mapped pool pages only there): a block-sized range
    /// is handed out as an address only, through `reserve`, which tells the host the next commit
    /// is one; a smaller one is backed whole like any slot hand-out.
    pub(crate) fn allocate_range(
        &mut self,
        counters: &mut impl Counters,
        size: u64,
        reserve: impl FnOnce(&mut H),
    ) -> Option<usize> {
        self.settle(counters);
        if size >= pager::BIG {
            reserve(self.pager.host_mut());
        }
        let shape = MapShape {
            physicals: vec![size],
            ..Default::default()
        };
        Some(self.hand_out(&mut Unbudgeted::default(), &shape, false, false)?[0])
    }

    /// The return of a range [`Self::allocate_range`] handed out (`+0x41dbe0`).
    pub(crate) fn release_range(
        &mut self,
        counters: &mut impl Counters,
        at: usize,
        size: u64,
    ) -> ReleaseReport {
        self.free_map_reporting(
            counters,
            &FreedMap {
                physicals: vec![(at, size)],
                ..Default::default()
            },
        )
    }

    /// Hands out `shape`'s chunks, its physical ones as a resource map's (`budgeted`) or as a
    /// range, or in CPU blocks (`in_ram`).
    fn hand_out(
        &mut self,
        counters: &mut impl Counters,
        shape: &MapShape,
        budgeted: bool,
        in_ram: bool,
    ) -> Option<Vec<usize>> {
        if self.stopping {
            return None;
        }
        let extents: Vec<_> = shape
            .virtuals
            .iter()
            .map(|size| (*size, false))
            .chain(shape.physicals.iter().map(|size| (*size, true)))
            .map(|(size, gpu)| Some((pager::backing_len(size)?, size, gpu)))
            .collect::<Option<_>>()?;
        if extents.iter().any(|&(len, _, _)| len > self.arena.len()) {
            return None;
        }
        let kind = if in_ram { pager::Kind::Cpu } else { self.physical_kind(budgeted) };
        let addresses = self.pager.alloc_map_as(counters, shape, kind)?;
        for (&at, (len, size, gpu)) in addresses.iter().zip(extents) {
            self.count_out(len, size, budgeted, 1);
            // The allocator owns the extent already. A disagreement means
            // two owners claim the same bytes and cannot be safely continued.
            let id = self
                .allocations
                .publish(at..at + len)
                .expect("pager hand-out must own an unused range");
            assert!(
                self.live
                    .insert(
                        at,
                        Handout {
                            id,
                            len,
                            size,
                            gpu,
                            kind: if gpu { kind } else { pager::Kind::Cpu },
                            direct_tiny: false,
                            budgeted,
                            released: Vec::new(),
                            asked_len: len,
                        }
                    )
                    .is_none()
            );
        }
        Some(addresses)
    }

    /// Allocate a tiny chunk directly, without giving stock slab code a page to subdivide.
    /// `in_ram`: a physical one the card never reads from its own memory, in a CPU block as
    /// [`Self::allocate`]'s are.
    fn allocate_tiny(
        &mut self,
        counters: &mut impl Counters,
        size: u64,
        gpu: bool,
        in_ram: bool,
    ) -> Option<usize> {
        if !(1..=0x800).contains(&size) {
            return None;
        }
        let mut shape = MapShape::default();
        if gpu {
            shape.physicals.push(size);
        } else {
            shape.virtuals.push(size);
        }
        let at = if in_ram {
            self.settle(counters);
            self.hand_out(counters, &shape, true, true)?[0]
        } else {
            self.alloc_map(counters, &shape)?[0]
        };
        self.live.get_mut(&at).unwrap().direct_tiny = true;
        Some(at)
    }

    /// None delegates an out-of-arena address to its stock owner. An in-arena
    /// return must name a direct tiny hand-out, never a slab backing or slot interior.
    fn release_tiny(&mut self, counters: &mut impl Counters, at: usize) -> Option<bool> {
        if !self.arena.contains(&at) {
            return None;
        }
        let Some(handout) = self.live.get(&at).filter(|handout| handout.direct_tiny) else {
            return Some(false);
        };
        let chunk = (at, handout.size);
        let mut map = FreedMap::default();
        if handout.gpu {
            map.physicals.push(chunk);
        } else {
            map.virtuals.push(chunk);
        }
        Some(self.free_map(counters, &map))
    }

    /// Returns each hand-out only after its writers and source readers drain.
    /// Trim closes the tail at once while the retained prefix keeps its identity.
    /// True when every chunk was given back as the map names it.
    pub(crate) fn free_map(&mut self, counters: &mut impl Counters, map: &FreedMap) -> bool {
        self.free_map_reporting(counters, map).refused.is_empty()
    }

    /// [`Self::free_map`], chunk by chunk: a chunk that does not name a live hand-out as it was
    /// given is left with the owner (a leak the stats show, never a reuse of bytes the title may
    /// still use) and reported with why and what the owner holds there; the others go back.
    pub(crate) fn free_map_reporting(
        &mut self,
        counters: &mut impl Counters,
        map: &FreedMap,
    ) -> ReleaseReport {
        let mut report = ReleaseReport::default();
        // A page count trims the last virtual chunk; with none, it names nothing.
        let mut kept_count = map.kept;
        if kept_count != 0 && map.virtuals.is_empty() {
            report.refused.push(RefusedChunk {
                index: 0,
                at: 0,
                size: u64::from(map.kept),
                gpu: false,
                why: Refused::PageCountWithoutVirtual,
                holder: None,
            });
            kept_count = 0;
        }
        let mut seen = BTreeSet::new();
        let mut returns = Vec::new();
        for (i, (&(at, size), gpu)) in map
            .virtuals
            .iter()
            .map(|chunk| (chunk, false))
            .chain(map.physicals.iter().map(|chunk| (chunk, true)))
            .enumerate()
        {
            let kept = if i + 1 == map.virtuals.len() && !gpu {
                kept_count
            } else {
                0
            };
            let keep = usize::from(kept) * SLOT;
            let mut why = match self.live.get(&at) {
                _ if at == 0 => Some(Refused::Null),
                None => Some(Refused::NotHandedOut),
                Some(_) if !seen.insert(at) => Some(Refused::Twice),
                Some(handout) if handout.gpu != gpu => Some(Refused::OtherKind),
                Some(handout) if pager::backing_len(size) != Some(handout.asked_len) => {
                    Some(Refused::OtherSize)
                }
                Some(handout) if (size < pager::BIG) != (handout.size < pager::BIG) => {
                    Some(Refused::OtherSizeClass)
                }
                Some(handout) if kept != 0 && (keep > handout.len || handout.len > PAGE) => {
                    Some(Refused::Trim)
                }
                Some(_) => None,
            };
            // A part of a live hand-out, given back while the rest stays in use: the title's pager
            // returns any page-aligned part of a chunk (the head, the tail, a middle piece).
            if kept == 0
                && matches!(
                    why,
                    Some(Refused::NotHandedOut | Refused::OtherSize | Refused::OtherSizeClass)
                )
            {
                match self.release_part(at, size, gpu) {
                    Ok(None) => {
                        report.parts += 1;
                        continue;
                    }
                    Ok(Some(start)) => {
                        report.parts += 1;
                        let handout = &self.live[&start];
                        let chunk = vec![(start, handout.size)];
                        let (virtuals, physicals) = if gpu {
                            (vec![], chunk)
                        } else {
                            (chunk, vec![])
                        };
                        seen.insert(start);
                        returns.push(Return {
                            at: start,
                            id: handout.id,
                            keep: 0,
                            map: FreedMap {
                                virtuals,
                                physicals,
                                kept: 0,
                            },
                            budgeted: handout.budgeted,
                            kind: handout.kind,
                            fence: self.reuse_fence(handout.kind),
                            waited: false,
                        });
                        continue;
                    }
                    Err(part) => why = Some(part),
                }
            }
            if let Some(why) = why {
                report.refused.push(RefusedChunk {
                    index: i,
                    at,
                    size,
                    gpu,
                    why,
                    holder: self.holder(at),
                });
                continue;
            }
            let handout = &self.live[&at];
            if keep == handout.len {
                continue;
            }
            let (virtuals, physicals) = if gpu {
                (vec![], vec![(at, handout.size)])
            } else {
                (vec![(at, handout.size)], vec![])
            };
            returns.push(Return {
                at,
                id: handout.id,
                keep,
                map: FreedMap {
                    virtuals,
                    physicals,
                    kept,
                },
                budgeted: handout.budgeted,
                kind: handout.kind,
                fence: self.reuse_fence(handout.kind),
                waited: false,
            });
        }
        report.returned = returns.len();
        for item in returns {
            assert!(self.allocations.close_tail(item.id, item.keep));
            if item.keep == 0 {
                if let Some(handout) = self.live.remove(&item.at) {
                    self.count_out(handout.len, handout.size, handout.budgeted, -1);
                }
            } else {
                let prefix = self.live.get_mut(&item.at).unwrap();
                prefix.len = item.keep;
                prefix.size = item.keep as u64;
                prefix.asked_len = item.keep;
            }
            self.pending.push(item);
        }
        self.settle(counters);
        report
    }

    /// Records `[at, at + size)` (rounded out to whole 4 KiB slots) as given back from the live
    /// hand-out holding it. `Some(start)` when the parts now cover that hand-out, which then goes
    /// back whole; `None` while some of it stays in use. A part outside one hand-out, of the other
    /// kind, not slot-aligned or given back twice is refused.
    fn release_part(&mut self, at: usize, size: u64, gpu: bool) -> Result<Option<usize>, Refused> {
        let holder = self.holder(at).ok_or(Refused::NotHandedOut)?;
        if holder.gpu != gpu {
            return Err(Refused::OtherKind);
        }
        let end = usize::try_from(size)
            .ok()
            .filter(|&len| len != 0 && at.is_multiple_of(SLOT))
            .and_then(|len| at.checked_add(len.next_multiple_of(SLOT)))
            .filter(|&end| end <= holder.start + holder.len)
            .ok_or(Refused::OtherSize)?;
        let handout = self.live.get_mut(&holder.start).unwrap();
        if handout.released.is_empty() && at == holder.start && end == holder.start + holder.len {
            // The whole hand-out named with another size: not a part.
            return Err(Refused::OtherSizeClass);
        }
        if !add_part(&mut handout.released, at, end) {
            return Err(Refused::Twice);
        }
        Ok(
            (handout.released == [(holder.start, holder.start + holder.len)])
                .then_some(holder.start),
        )
    }

    /// The live hand-out holding `at`: its start, committed length, size and kind.
    pub(crate) fn holder(&self, at: usize) -> Option<Holder> {
        let (&start, handout) = self.live.range(..=at).next_back()?;
        (at < start + handout.len).then_some(Holder {
            start,
            len: handout.len,
            size: handout.size,
            gpu: handout.gpu,
            tiny: handout.direct_tiny,
        })
    }

    /// The reuse fence of a chunk of `kind` given back now: a placed physical chunk's, with kinds
    /// kept apart (the card may still read its card copy).
    fn reuse_fence(&self, kind: pager::Kind) -> Option<Passed> {
        if kind == pager::Kind::Gpu { self.fence.as_ref().map(|make| make()) } else { None }
    }

    fn settle(&mut self, counters: &mut impl Counters) {
        // A subsequent free of a prefix must follow its pending trim.
        let mut waiting = BTreeSet::new();
        let mut waits = 0;
        self.pending.retain_mut(|item| {
            if waiting.contains(&item.at) {
                return true;
            }
            if item.fence.as_ref().is_some_and(|passed| !passed()) {
                waits += u64::from(!std::mem::replace(&mut item.waited, true));
                waiting.insert(item.at);
                return true;
            }
            let give_back = || {
                // Given back as the kind it was handed out as.
                if item.budgeted {
                    self.pager.free_map_as(counters, &item.map, item.kind);
                } else {
                    self.pager.free_map_as(&mut Unbudgeted::default(), &item.map, item.kind);
                }
                // A refused OS decommit remains reserved by Pager itself.
                // This completes logical retirement, without reopening admission.
                true
            };
            let returned = if item.keep == 0 {
                self.allocations.retire(item.id, give_back)
            } else {
                self.allocations.trim(item.id, item.keep, give_back)
            };
            if !returned {
                waiting.insert(item.at);
            }
            !returned
        });
        self.reuse_waits += waits;
    }

    fn seal(&mut self) {
        self.allocations.seal();
        self.stopping = true;
    }
}

impl<H: Host> Drop for StreamPagerOwner<H> {
    fn drop(&mut self) {
        // Registered arenas stay reserved for process lifetime. Abrupt owner
        // loss must not admit a new writer against abandoned backing.
        self.allocations.seal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_linux::mem::{self, Access, Owner, Place};

    struct Backing {
        base: usize,
        refuse: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Drop for Backing {
        fn drop(&mut self) {
            mem::release(self.base).unwrap();
        }
    }

    impl Host for Backing {
        fn commit(&mut self, at: usize, len: usize, _: pager::Kind) -> bool {
            mem::commit(at, len, Access::ReadWrite).is_ok()
        }

        fn decommit(&mut self, at: usize, len: usize) -> bool {
            !self.refuse.load(std::sync::atomic::Ordering::Relaxed)
                && mem::decommit(at, len).is_ok()
        }

        fn written(&self, _: usize, _: usize) -> bool {
            false
        }

        fn refuses(&self, _: usize, _: usize) -> bool {
            false
        }

        fn released(&mut self, _: usize, _: usize) {}
        fn unmapped(&mut self, _: usize, _: usize) {}
    }

    #[derive(Default)]
    pub(super) struct Budget(u64);

    impl Counters for Budget {
        fn used(&self) -> u64 {
            self.0
        }
        fn set_used(&mut self, used: u64) {
            self.0 = used;
        }
        fn budget(&self) -> u64 {
            16 * PAGE as u64
        }
        fn starve(&mut self) {}
        fn peak(&mut self) {}
    }

    fn owner(pages: usize, refuse: bool) -> StreamPagerOwner<Backing> {
        let len = pages * PAGE;
        let base = mem::reserve(Place::Anywhere, len, PAGE, Owner::Title).unwrap();
        StreamPagerOwner::new(
            Backing {
                base,
                refuse: Arc::new(std::sync::atomic::AtomicBool::new(refuse)),
            },
            base..base + len,
        )
        .unwrap()
    }

    pub(super) fn streamed() -> StreamedChunks {
        StreamedChunks {
            place: dummy(),
            place_caller: pengvin_game::hooks::CallSite {
                rva: 0,
                bytes: &[0; 5],
            },
            release: dummy(),
            release_map: dummy(),
            allocate_tiny: pengvin_game::hooks::CallSite {
                rva: 0,
                bytes: &[0; 5],
            },
            release_tiny: pengvin_game::hooks::CallSite {
                rva: 0,
                bytes: &[0; 5],
            },
            mark_tiny: pengvin_game::hooks::CallSite {
                rva: 0,
                bytes: &[0; 5],
            },
            slab_free: dummy(),
            slab_free_slot: 0,
            window_a: 0,
            window_size: 0,
            window_b: 0,
            vertex_copy_fills: [dummy(); 3],
        }
    }

    fn dummy() -> pengvin_game::hooks::Function {
        pengvin_game::hooks::Function {
            rva: 0,
            entry: &[],
            rip_relative: &[],
        }
    }

    fn placed(at: usize, len: usize) -> [u8; 40] {
        let mut bytes = [0; 40];
        bytes[1] = 1;
        bytes[24..32].copy_from_slice(&at.to_le_bytes());
        bytes[32..40].copy_from_slice(&len.to_le_bytes());
        bytes
    }

    #[test]
    fn streamed_pager_tiny_release_requires_explicit_origin_and_drains_writers() {
        let mut owner = owner(1, false);
        let mut budget = Budget::default();
        let shape = MapShape {
            physicals: vec![0x800],
            ..Default::default()
        };
        let ordinary = owner.alloc_map(&mut budget, &shape).unwrap()[0];
        assert_eq!(owner.release_tiny(&mut budget, ordinary), Some(false));
        let at = owner.allocate_tiny(&mut budget, 0x800, true, false).unwrap();
        let hold = owner.allocations.hold_range(at..at + 0x800).unwrap();
        let id = hold.allocation();
        assert_eq!(owner.release_tiny(&mut budget, at + 0x100), Some(false));
        let outside = owner.arena.end;
        assert_eq!(owner.release_tiny(&mut budget, outside), None);
        assert_eq!(owner.release_tiny(&mut budget, at), Some(true));
        assert_eq!(owner.release_tiny(&mut budget, at), Some(false));
        assert!(owner.allocations.hold_range(at..at + 1).is_none());
        assert_ne!(owner.allocate_tiny(&mut budget, 0x800, true, false), Some(at));
        drop(hold);
        assert_eq!(owner.allocate_tiny(&mut budget, 0x800, true, false), Some(at));
        assert_ne!(
            owner
                .allocations
                .hold_range(at..at + 1)
                .unwrap()
                .allocation(),
            id
        );
    }

    #[test]
    fn streamed_pager_preflight_rejects_missing_image_bytes() {
        struct Missing;
        impl pengvin_game::hooks::Image for Missing {
            fn bytes_at(&self, _: usize, _: usize) -> Option<&[u8]> {
                None
            }
        }
        let error = preflight(pengvin_game::RETAIL_BLAKE3, &Missing).unwrap_err();
        let pengvin_game::hooks::HookError::Mismatch(mismatches) =
            error.downcast::<pengvin_game::hooks::HookError>().unwrap()
        else {
            panic!("expected the whole-table mismatch report");
        };
        assert!(
            mismatches
                .iter()
                .any(|m| m.group == "stream_pager" && m.entry == "init")
        );
        assert!(
            mismatches
                .iter()
                .any(|m| m.group == "streamed" && m.entry == "place_caller")
        );
    }

    #[test]
    fn streamed_pager_dropped_read_can_retry_until_release() {
        let mut owner = owner(1, false);
        let mut budget = Budget::default();
        let map = MapShape {
            physicals: vec![SLOT as u64],
            ..Default::default()
        };
        let at = owner.alloc_map(&mut budget, &map).unwrap()[0];
        let range = at..at + SLOT;
        let pending = owner.allocations.hold_range(range.clone()).unwrap();
        let id = pending.allocation();
        drop(pending);
        assert!(!owner.allocations.busy(range.clone()));
        let retry = owner.allocations.hold_range(range.clone()).unwrap();
        assert_eq!(retry.allocation(), id);
        owner.release(&mut budget, &placed(at, SLOT)).unwrap();
        assert!(owner.allocations.hold_range(range).is_none());
        drop(retry);
        owner.settle(&mut budget);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn streamed_pager_shutdown_closes_admission_and_drains_accepted_reads() {
        let mut owner = owner(2, false);
        let mut budget = Budget::default();
        let full = MapShape {
            physicals: vec![PAGE as u64],
            ..Default::default()
        };
        let at = owner.alloc_map(&mut budget, &full).unwrap()[0];
        let writer = owner.allocations.hold_range(at..at + PAGE).unwrap();
        let reader = owner.allocations.hold_range(at..at + PAGE).unwrap();
        owner.seal();
        assert!(owner.allocations.hold_range(at..at + 1).is_none());
        assert!(owner.alloc_map(&mut budget, &full).is_none());
        give_physical(&mut owner, &mut budget, at);
        drop(writer);
        owner.settle(&mut budget);
        assert_eq!(budget.used(), PAGE as u64);
        drop(reader);
        owner.settle(&mut budget);
        assert_eq!(owner.pager.free_bytes(), 2 * PAGE as u64);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn streamed_pager_gives_back_the_chunks_it_holds_and_reports_the_others() {
        let mut owner = owner(4, false);
        let mut budget = Budget::default();
        let shape = MapShape {
            virtuals: vec![PAGE as u64],
            physicals: vec![PAGE as u64],
        };
        let at = owner.alloc_map(&mut budget, &shape).unwrap();
        let outside = owner.arena.start + 2 * PAGE + SLOT;
        let report = owner.free_map_reporting(
            &mut budget,
            &FreedMap {
                virtuals: vec![(0, 0x1000), (at[0], PAGE as u64), (at[0], PAGE as u64)],
                physicals: vec![(at[1], 2 * PAGE as u64), (outside, 0x1000)],
                kept: 0,
            },
        );
        assert_eq!(report.returned, 1, "the virtual chunk went back once");
        let why: Vec<_> = report.refused.iter().map(|c| (c.index, c.why)).collect();
        assert_eq!(
            why,
            [
                (0, Refused::Null),
                (2, Refused::Twice),
                (3, Refused::OtherSize),
                (4, Refused::NotHandedOut),
            ]
        );
        // What the owner holds at a refused address is named.
        let holder = report.refused[2].holder.unwrap();
        assert_eq!((holder.start, holder.len, holder.gpu), (at[1], PAGE, true));
        assert!(report.refused[3].holder.is_none());
        // The physical chunk is still the owner's, and goes back when named as given.
        assert!(owner.free_map(
            &mut budget,
            &FreedMap {
                physicals: vec![(at[1], PAGE as u64)],
                ..Default::default()
            }
        ));
        // A page count with no virtual chunk is not read; the rest of the map is.
        let at = owner
            .alloc_map(
                &mut budget,
                &MapShape {
                    physicals: vec![PAGE as u64],
                    ..Default::default()
                },
            )
            .unwrap()[0];
        let report = owner.free_map_reporting(
            &mut budget,
            &FreedMap {
                physicals: vec![(at, PAGE as u64)],
                kept: 1,
                ..Default::default()
            },
        );
        assert_eq!(report.returned, 1);
        assert_eq!(report.refused[0].why, Refused::PageCountWithoutVirtual);
    }

    fn small(owner: &mut StreamPagerOwner<Backing>, budget: &mut Budget, slots: usize) -> usize {
        let shape = MapShape {
            virtuals: vec![(slots * SLOT) as u64],
            ..Default::default()
        };
        owner.alloc_map(budget, &shape).unwrap()[0]
    }

    fn give_back(
        owner: &mut StreamPagerOwner<Backing>,
        budget: &mut Budget,
        at: usize,
        slots: usize,
    ) -> ReleaseReport {
        owner.free_map_reporting(
            budget,
            &FreedMap {
                virtuals: vec![(at, (slots * SLOT) as u64)],
                ..Default::default()
            },
        )
    }

    #[test]
    fn streamed_pager_takes_back_parts_of_a_hand_out_in_any_order() {
        // Tail then head (run 20261209-200358: 0x18f420000+0xc000 given back as +0x5000+0x7000,
        // then +0+0x5000), head then tail, and a middle piece between them.
        for order in [[(5, 7), (0, 5)], [(0, 5), (5, 7)]] {
            let mut owner = owner(1, false);
            let mut budget = Budget::default();
            let at = small(&mut owner, &mut budget, 12);
            let (first, second) = (order[0], order[1]);
            let report = give_back(&mut owner, &mut budget, at + first.0 * SLOT, first.1);
            assert_eq!(
                (report.parts, report.returned, report.refused.len()),
                (1, 0, 0)
            );
            // Still in use: its other part is admitted, the slots are not handed out again.
            let rest = at + second.0 * SLOT;
            assert!(owner.allocations.hold_range(rest..rest + SLOT).is_some());
            assert_eq!(owner.census().partial, 1);
            assert_eq!(owner.census().part_bytes, (first.1 * SLOT) as u64);
            let report = give_back(&mut owner, &mut budget, rest, second.1);
            assert_eq!(
                (report.parts, report.returned, report.refused.len()),
                (1, 1, 0)
            );
            assert!(owner.allocations.hold_range(at..at + SLOT).is_none());
            assert_eq!(owner.census().handouts, 0);
            assert_eq!(budget.used(), 0);
            assert_eq!(
                small(&mut owner, &mut budget, 12),
                at,
                "its slots are free again"
            );
        }
        let mut owner = owner(1, false);
        let mut budget = Budget::default();
        let at = small(&mut owner, &mut budget, 12);
        for (from, slots) in [(4, 4), (0, 4)] {
            assert_eq!(
                give_back(&mut owner, &mut budget, at + from * SLOT, slots).returned,
                0
            );
        }
        assert_eq!(owner.census().part_bytes, (8 * SLOT) as u64);
        assert_eq!(
            give_back(&mut owner, &mut budget, at + 8 * SLOT, 4).returned,
            1
        );
        assert_eq!(owner.census().handouts, 0);
    }

    #[test]
    fn streamed_pager_refuses_parts_given_back_twice_or_past_their_hand_out() {
        let mut owner = owner(1, false);
        let mut budget = Budget::default();
        let at = small(&mut owner, &mut budget, 4);
        assert_eq!(give_back(&mut owner, &mut budget, at + SLOT, 2).parts, 1);
        let twice = give_back(&mut owner, &mut budget, at + 2 * SLOT, 1);
        assert_eq!(twice.refused[0].why, Refused::Twice);
        let past = give_back(&mut owner, &mut budget, at + 3 * SLOT, 2);
        assert_eq!(past.refused[0].why, Refused::OtherSize);
        let unaligned = owner.free_map_reporting(
            &mut budget,
            &FreedMap {
                virtuals: vec![(at + 0x800, 0x800)],
                ..Default::default()
            },
        );
        assert_eq!(unaligned.refused[0].why, Refused::OtherSize);
        let other_kind = owner.free_map_reporting(
            &mut budget,
            &FreedMap {
                physicals: vec![(at, SLOT as u64)],
                ..Default::default()
            },
        );
        assert_eq!(other_kind.refused[0].why, Refused::OtherKind);
        assert_eq!(owner.census().handouts, 1);
    }

    #[test]
    fn the_stock_totals_count_blocks_and_ranges_by_their_powers_of_two() {
        let mut owner = owner(64, false);
        let mut budget = Budget::default();
        let range = owner.allocate_range(&mut budget, 10 * PAGE as u64, |_| {}).unwrap();
        assert_eq!(owner.range_bytes(), 10 * PAGE as u64);
        let six = MapShape {
            virtuals: vec![6 * PAGE as u64],
            ..Default::default()
        };
        let at = owner.alloc_map(&mut budget, &six).unwrap()[0];
        assert_eq!(
            budget.used(),
            6 * PAGE as u64,
            "ranges stay off the used count"
        );
        // 10 pages (a power of two of 16) and 6 pages (of 8).
        assert_eq!(
            owner.stock_totals(),
            [16 * PAGE as u64, (6 + 2) * PAGE as u64]
        );
        owner.release_range(&mut budget, range, 10 * PAGE as u64);
        assert_eq!(owner.range_bytes(), 0);
        owner.free_map(
            &mut budget,
            &FreedMap {
                virtuals: vec![(at, 6 * PAGE as u64)],
                ..Default::default()
            },
        );
        assert_eq!(owner.stock_totals(), [0, 0]);
    }

    #[test]
    fn a_block_sized_range_is_reserved_and_a_small_one_is_not() {
        let mut owner = owner(4 * GRAIN / PAGE, false);
        let mut budget = Budget::default();
        let size = 3 * PAGE as u64;
        let mut told = false;
        let at = owner
            .allocate_range(&mut budget, size, |_| told = true)
            .unwrap();
        assert!(told);
        assert_eq!(
            owner.holder(at).unwrap().len,
            3 * PAGE,
            "no wider than asked"
        );
        let report = owner.release_range(&mut budget, at, size);
        assert_eq!((report.returned, report.refused.len()), (1, 0));
        let mut told = false;
        owner
            .allocate_range(&mut budget, 0x800, |_| told = true)
            .unwrap();
        assert!(!told);
    }

    #[test]
    fn streamed_pager_hands_the_sub_allocator_ranges_outside_the_budget() {
        let mut owner = owner(4, false);
        let mut budget = Budget::default();
        let at = owner.allocate_range(&mut budget, 2 * PAGE as u64, |_| {}).unwrap();
        assert_eq!(budget.used(), 0, "the title's pager never counted these");
        assert_eq!(owner.census().ranges, 1);
        assert!(owner.holder(at).unwrap().gpu);
        let report = owner.release_range(&mut budget, at, 2 * PAGE as u64);
        assert_eq!((report.returned, report.refused.len()), (1, 0));
        assert_eq!(budget.used(), 0);
        assert_eq!(owner.census().handouts, 0);
        assert_eq!(owner.allocate_range(&mut budget, 2 * PAGE as u64, |_| {}), Some(at));
    }

    #[test]
    fn a_trimmed_prefix_goes_back_by_its_own_size() {
        // Run 20261209-225238: 162 prefixes, given back whole by the size they were trimmed to,
        // were refused as another size class.
        let mut owner = owner(1, false);
        let mut budget = Budget::default();
        let at = owner
            .alloc_map(
                &mut budget,
                &MapShape {
                    virtuals: vec![PAGE as u64],
                    ..Default::default()
                },
            )
            .unwrap()[0];
        assert!(owner.free_map(
            &mut budget,
            &FreedMap {
                virtuals: vec![(at, PAGE as u64)],
                kept: 3,
                ..Default::default()
            }
        ));
        let report = owner.free_map_reporting(
            &mut budget,
            &FreedMap {
                virtuals: vec![(at, 3 * SLOT as u64)],
                ..Default::default()
            },
        );
        assert_eq!((report.returned, report.refused.len()), (1, 0));
    }

    #[test]
    fn streamed_pager_trims_the_last_virtual_chunk_beside_physical_ones() {
        let mut owner = owner(4, false);
        let mut budget = Budget::default();
        let at = owner
            .alloc_map(
                &mut budget,
                &MapShape {
                    virtuals: vec![PAGE as u64],
                    physicals: vec![PAGE as u64],
                },
            )
            .unwrap();
        let report = owner.free_map_reporting(
            &mut budget,
            &FreedMap {
                virtuals: vec![(at[0], PAGE as u64)],
                physicals: vec![(at[1], PAGE as u64)],
                kept: 2,
            },
        );
        assert_eq!((report.returned, report.refused.len()), (2, 0));
        assert!(
            owner
                .allocations
                .hold_range(at[0]..at[0] + 2 * SLOT)
                .is_some()
        );
        assert!(owner.allocations.hold_range(at[1]..at[1] + 1).is_none());
    }

    #[test]
    fn streamed_pager_refuses_a_release_from_the_other_size_class() {
        let mut owner = owner(1, false);
        let mut budget = Budget::default();
        let map = MapShape {
            physicals: vec![pager::BIG - 1],
            ..Default::default()
        };
        let at = owner.alloc_map(&mut budget, &map).unwrap()[0];
        assert!(!owner.free_map(
            &mut budget,
            &FreedMap {
                physicals: vec![(at, pager::BIG)],
                ..Default::default()
            }
        ));
        assert!(owner.allocations.hold_range(at..at + PAGE).is_some());
        assert!(owner.free_map(
            &mut budget,
            &FreedMap {
                physicals: vec![(at, pager::BIG - 1)],
                ..Default::default()
            }
        ));
        assert_eq!(owner.alloc_map(&mut budget, &map).unwrap()[0], at);
    }

    #[test]
    fn streamed_pager_round_trips_retail_map_fields() {
        let mut owner = owner(2, false);
        let mut budget = Budget::default();
        let mut map = [0u8; MAP_HEADER + 2 * MAP_CHUNK];
        map[..2].copy_from_slice(&[1, 1]);
        map[16..24].copy_from_slice(&123u64.to_le_bytes());
        map[32..40].copy_from_slice(&(SLOT as u64).to_le_bytes());
        map[56..64].copy_from_slice(&(SLOT as u64).to_le_bytes());
        assert!(owner.allocate(&mut budget, &mut map, false));
        let first = usize::from_le_bytes(map[24..32].try_into().unwrap());
        assert_eq!(map[8..16], first.to_le_bytes());
        assert_eq!(map[16..24], 123u64.to_le_bytes());
        let ranges = streamed().placement_ranges(&map, owner.arena.clone()).unwrap();
        assert_eq!(ranges.len(), 1);
        let range = ranges[0].clone();
        assert_ne!(range.start, first);
        assert_eq!(range.len(), SLOT);
        let handout = &owner.live[&range.start];
        assert!(handout.gpu);
        let placement = owner.allocations.hold_range(range).unwrap();
        assert_eq!(placement.allocation(), handout.id);
        assert_eq!(owner.release(&mut budget, &map).unwrap().refused, []);
        assert_eq!(budget.used(), PAGE as u64);
        drop(placement);
        owner.settle(&mut budget);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn streamed_pager_waits_for_writers_and_uploads_before_reusing_a_slot() {
        let (mut owner, uploads_done, _) = fenced_owner(3);
        let mut budget = Budget::default();
        let small = MapShape {
            physicals: vec![SLOT as u64],
            ..Default::default()
        };
        let at = owner.alloc_map(&mut budget, &small).unwrap()[0];
        let writer = owner.allocations.hold_range(at..at + SLOT).unwrap();
        let original = writer.allocation();
        assert!(owner.free_map(
            &mut budget,
            &FreedMap {
                physicals: vec![(at, SLOT as u64)],
                ..Default::default()
            }
        ));
        assert!(owner.allocations.hold_range(at..at + SLOT).is_none());
        let adjacent = owner.alloc_map(&mut budget, &small).unwrap()[0];
        assert_eq!(adjacent, at + SLOT);
        assert_eq!(owner.census().fenced, 1);
        uploads_done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            owner.alloc_map(&mut budget, &small).unwrap()[0],
            at + 2 * SLOT
        );
        drop(writer);
        assert_eq!(owner.alloc_map(&mut budget, &small).unwrap()[0], at);
        let reused = owner.allocations.hold_range(at..at + SLOT).unwrap();
        assert_ne!(reused.allocation(), original);
    }

    #[test]
    fn streamed_pager_trim_closes_tail_and_keeps_prefix_identity() {
        let mut owner = owner(1, false);
        let mut budget = Budget::default();
        let full = MapShape {
            virtuals: vec![PAGE as u64],
            ..Default::default()
        };
        let at = owner.alloc_map(&mut budget, &full).unwrap()[0];
        let writer = owner.allocations.hold_range(at + SLOT..at + PAGE).unwrap();
        let id = writer.allocation();
        assert!(owner.free_map(
            &mut budget,
            &FreedMap {
                virtuals: vec![(at, PAGE as u64)],
                kept: 1,
                ..Default::default()
            }
        ));
        assert!(
            owner
                .allocations
                .hold_range(at + SLOT..at + 2 * SLOT)
                .is_none()
        );
        assert_eq!(
            owner
                .allocations
                .hold_range(at..at + SLOT)
                .unwrap()
                .allocation(),
            id
        );
        let small = MapShape {
            virtuals: vec![SLOT as u64],
            ..Default::default()
        };
        assert!(owner.alloc_map(&mut budget, &small).is_none());
        drop(writer);
        assert_eq!(owner.alloc_map(&mut budget, &small).unwrap()[0], at + SLOT);
    }

    #[test]
    fn streamed_pager_refused_backing_stays_out_of_the_allocator() {
        let mut owner = owner(1, true);
        let refuse = owner.pager.host().refuse.clone();
        let mut budget = Budget::default();
        let full = MapShape {
            virtuals: vec![PAGE as u64],
            ..Default::default()
        };
        let at = owner.alloc_map(&mut budget, &full).unwrap()[0];
        assert!(owner.free_map(
            &mut budget,
            &FreedMap {
                virtuals: vec![(at, PAGE as u64)],
                ..Default::default()
            }
        ));
        assert!(owner.allocations.hold_range(at..at + PAGE).is_none());
        assert!(owner.alloc_map(&mut budget, &full).is_none());
        refuse.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(owner.alloc_map(&mut budget, &full).unwrap()[0], at);
    }

    /// An owner of `regions` 2 MiB regions keeping the kinds apart, its reuse fence passed when
    /// the gate is open; and how many fences were made.
    fn fenced_owner(
        regions: usize,
    ) -> (StreamPagerOwner<Backing>, Arc<std::sync::atomic::AtomicBool>, Arc<std::sync::atomic::AtomicU64>) {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
        let mut owner = owner(regions * GRAIN / PAGE, false);
        let gate = Arc::new(AtomicBool::new(false));
        let made = Arc::new(AtomicU64::new(0));
        let (g, m) = (gate.clone(), made.clone());
        assert!(owner.keep_kinds_apart(Box::new(move || {
            m.fetch_add(1, Relaxed);
            let g = g.clone();
            Box::new(move || g.load(Relaxed))
        })));
        (owner, gate, made)
    }

    fn physical(owner: &mut StreamPagerOwner<Backing>, budget: &mut Budget) -> usize {
        let shape = MapShape {
            physicals: vec![PAGE as u64],
            ..Default::default()
        };
        owner.alloc_map(budget, &shape).unwrap()[0]
    }

    fn give_physical(owner: &mut StreamPagerOwner<Backing>, budget: &mut Budget, at: usize) {
        assert!(owner.free_map(
            budget,
            &FreedMap {
                physicals: vec![(at, PAGE as u64)],
                ..Default::default()
            }
        ));
    }

    #[test]
    fn a_placed_chunk_given_back_is_handed_out_again_only_past_its_reuse_fence() {
        use std::sync::atomic::Ordering::Relaxed;
        // Three regions: one for each kind.
        let (mut owner, gate, made) = fenced_owner(3);
        let mut budget = Budget::default();
        let at = physical(&mut owner, &mut budget);
        give_physical(&mut owner, &mut budget, at);
        assert_eq!(made.load(Relaxed), 1, "a fence made at its release");
        let census = owner.census();
        assert_eq!((census.fenced, census.reuse_waits), (1, 1));
        // The title's no longer: not held, not handed out again either.
        assert!(owner.allocations.hold_range(at..at + PAGE).is_none());
        let other = physical(&mut owner, &mut budget);
        assert_ne!(other, at);
        assert_eq!(owner.census().reuse_waits, 1, "a wait is counted once per chunk");
        gate.store(true, Relaxed);
        let again = physical(&mut owner, &mut budget);
        assert_eq!(again, at, "past its fence it is free again");
        assert_eq!(owner.census().fenced, 0);
        // Virtual chunks and ranges are RAM the card never reads from card memory: no fence.
        gate.store(false, Relaxed);
        let shape = MapShape {
            virtuals: vec![PAGE as u64],
            ..Default::default()
        };
        let virt = owner.alloc_map(&mut budget, &shape).unwrap()[0];
        assert!(owner.free_map(
            &mut budget,
            &FreedMap {
                virtuals: vec![(virt, PAGE as u64)],
                ..Default::default()
            }
        ));
        assert_eq!(owner.alloc_map(&mut budget, &shape).unwrap()[0], virt);
        let range = owner.allocate_range(&mut budget, PAGE as u64, |_| {}).unwrap();
        owner.release_range(&mut budget, range, PAGE as u64);
        assert_eq!(owner.allocate_range(&mut budget, PAGE as u64, |_| {}), Some(range));
        assert_eq!(made.load(Relaxed), 1);
    }

    #[test]
    fn with_the_kinds_kept_apart_off_a_placed_chunk_is_reused_at_once() {
        let mut owner = owner(2 * GRAIN / PAGE, false);
        let mut budget = Budget::default();
        let at = physical(&mut owner, &mut budget);
        give_physical(&mut owner, &mut budget, at);
        assert_eq!(physical(&mut owner, &mut budget), at);
        let census = owner.census();
        assert_eq!((census.fenced, census.reuse_waits, census.regions), (0, 0, [0; 3]));
    }

    #[test]
    fn an_external_allocations_chunk_goes_to_a_cpu_block_and_back_as_one_with_no_fence() {
        use std::sync::atomic::Ordering::Relaxed;
        let (mut owner, _gate, made) = fenced_owner(3);
        let mut budget = Budget::default();
        let region = |at: usize, owner: &StreamPagerOwner<Backing>| (at - owner.arena.start) / GRAIN;
        // A map as the loader's branch for external allocations writes it: one physical chunk.
        let mut external = placed(0, 2 * PAGE);
        external[24..32].fill(0);
        assert!(owner.allocate(&mut budget, &mut external, true));
        let at = usize::from_le_bytes(external[24..32].try_into().unwrap());
        // The same map not marked: a placed chunk's, in the region kept for them (card memory).
        let mut unmarked = placed(0, 2 * PAGE);
        assert!(owner.allocate(&mut budget, &mut unmarked, false));
        let placed_at = usize::from_le_bytes(unmarked[24..32].try_into().unwrap());
        let shape = MapShape {
            virtuals: vec![PAGE as u64],
            ..Default::default()
        };
        let virt = owner.alloc_map(&mut budget, &shape).unwrap()[0];
        assert_eq!(region(placed_at, &owner), 2, "placed chunks pack from the top");
        assert_eq!(region(at, &owner), region(virt, &owner), "with the CPU's chunks");
        assert_eq!(owner.census().regions, [1, 1, 0]);
        // Given back as the CPU block's it is: no reuse fence (no card copy), no broken invariant,
        // and handed out at once again.
        let report = owner.release(&mut budget, &external).unwrap();
        assert_eq!((report.returned, report.refused.len()), (1, 0));
        assert_eq!(made.load(Relaxed), 0);
        assert_eq!(owner.census().breaches, 0);
        let mut again = placed(0, 2 * PAGE);
        assert!(owner.allocate(&mut budget, &mut again, true));
        assert_eq!(usize::from_le_bytes(again[24..32].try_into().unwrap()), at);
        assert_eq!(owner.census().breaches, 0);
        // A tiny one: with the CPU's chunks too, where an unmarked tiny physical chunk is with
        // the placed ones; back through the tiny return with no fence.
        let tiny = owner.allocate_tiny(&mut budget, 0x800, true, true).unwrap();
        let tiny_placed = owner.allocate_tiny(&mut budget, 0x800, true, false).unwrap();
        assert_eq!(region(tiny, &owner), region(virt, &owner));
        assert_eq!(region(tiny_placed, &owner), 2);
        assert_eq!(owner.release_tiny(&mut budget, tiny), Some(true));
        assert_eq!((made.load(Relaxed), owner.census().breaches), (0, 0));
    }

    #[test]
    fn placed_chunks_virtual_chunks_and_ranges_never_share_a_2_mib_region() {
        let (mut owner, ..) = fenced_owner(3);
        let mut budget = Budget::default();
        let region = |at: usize, owner: &StreamPagerOwner<Backing>| (at - owner.arena.start) / GRAIN;
        let placed = physical(&mut owner, &mut budget);
        let range = owner.allocate_range(&mut budget, PAGE as u64, |_| {}).unwrap();
        let shape = MapShape {
            virtuals: vec![PAGE as u64],
            ..Default::default()
        };
        let virt = owner.alloc_map(&mut budget, &shape).unwrap()[0];
        assert_eq!(region(placed, &owner), 2, "placed chunks pack from the top");
        assert_ne!(region(range, &owner), region(virt, &owner));
        assert_ne!(region(range, &owner), 2);
        assert_eq!(owner.census().regions, [1, 1, 1]);
        // Too late once anything was handed out.
        assert!(!owner.keep_kinds_apart(Box::new(|| Box::new(|| true))));
    }
}
