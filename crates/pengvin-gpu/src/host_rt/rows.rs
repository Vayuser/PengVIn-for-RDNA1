//! Keys are written in the stream, an element's structure at once from the host: a retired element is held for [`RETIRE_LAG_SUBS`]
//! submissions, an assumption shared with `pool::Retirement` (a list recorded that many calls ago has executed).
//! A top level probes only [`TOP_LEVEL_PROBE`] rows from its home row, so a full window gives [`Assign::Overflow`] while others are free.

use std::collections::VecDeque;
use std::sync::Arc;

use super::pool::{OwnedAs, PinnedResources, RETIRE_LAG_SUBS, tlas_table_publish_barrier_scope};
use crate::d3d12x::descriptors::top_levels::{self, TopLevelRows};
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use pengvin_shader::indexed_abi::{
    TOP_LEVEL_PROBE, TOP_LEVEL_ROWS, TOP_LEVEL_STRUCTURES, top_level_home, top_level_key,
};

pub(crate) const ROWS: usize = TOP_LEVEL_ROWS as usize;
pub(crate) const ELEMENTS: usize = TOP_LEVEL_STRUCTURES as usize;

pub(crate) fn window(va: u64) -> impl Iterator<Item = usize> {
    let home = top_level_home(va) as usize;
    (0..TOP_LEVEL_PROBE as usize).map(move |p| (home + p) & (ROWS - 1))
}

#[derive(Clone, Copy)]
struct Key {
    va: u64,
    element: u32,
}

enum Element<T> {
    Free,
    Live { handle: u64, held: T },
    Clearing { held: T },
    /// The key is written (its submission is in `RowBook::retiring`); earlier lists may still read the element.
    Retiring { _held: T },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Assign {
    Kept(u32),
    Taken { row: u32, element: u32 },
    Overflow,
    Exhausted,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowStats {
    pub live: usize,
    pub clearing: usize,
    pub retiring: usize,
    pub peak: usize,
    pub overflow: u64,
    pub exhausted: u64,
    pub assigned: u64,
    pub clears: u64,
    pub bda_mismatch: u64,
}

pub(crate) struct RowBook<T> {
    rows: Vec<Option<Key>>,
    elements: Vec<Element<T>>,
    free: Vec<u32>,
    clearing: Vec<u32>,
    retiring: VecDeque<(u64, u32)>,
    /// Key writes for the next list that publishes, one a row: two writes of the same bytes in one list would need a barrier.
    writes: Vec<(u32, u64)>,
    peak: usize,
    overflow: u64,
    exhausted: u64,
    assigned: u64,
    clears: u64,
}

impl<T: Clone> RowBook<T> {
    pub(crate) fn new() -> Self {
        Self {
            rows: vec![None; ROWS],
            elements: (0..ELEMENTS).map(|_| Element::Free).collect(),
            free: (0..ELEMENTS as u32).rev().collect(),
            clearing: Vec::new(),
            retiring: VecDeque::new(),
            writes: Vec::new(),
            peak: 0,
            overflow: 0,
            exhausted: 0,
            assigned: 0,
            clears: 0,
        }
    }

    pub(crate) fn live(&self) -> usize {
        self.rows.iter().filter(|r| r.is_some()).count()
    }

    pub(crate) fn gc(&mut self, sub: u64) {
        while let Some(&(since, e)) = self.retiring.front()
            && sub.saturating_sub(since) >= RETIRE_LAG_SUBS
        {
            self.retiring.pop_front();
            self.elements[e as usize] = Element::Free;
            self.free.push(e);
        }
    }

    fn unname(&mut self, element: u32) {
        let e = &mut self.elements[element as usize];
        if let Element::Live { held, .. } = std::mem::replace(e, Element::Free) {
            *e = Element::Clearing { held };
            self.clearing.push(element);
        }
    }

    /// A rebuild in place makes a new structure at the same address: it takes a new element (descriptors name the object) and keeps its row.
    pub(crate) fn assign(&mut self, va: u64, handle: u64, held: &T, sub: u64) -> Assign {
        debug_assert!(va != 0 && va.is_multiple_of(256) && va < 1 << 56, "a top level's title address: {va:#x}");
        self.gc(sub);
        let own = window(va).find(|&k| self.rows[k].is_some_and(|key| key.va == va));
        if let Some(k) = own {
            let old = self.rows[k].map(|key| key.element).unwrap_or_default();
            if matches!(self.elements[old as usize], Element::Live { handle: h, .. } if h == handle) {
                return Assign::Kept(k as u32);
            }
        }
        let Some(k) = own.or_else(|| window(va).find(|&k| self.rows[k].is_none())) else {
            self.overflow += 1;
            return Assign::Overflow;
        };
        let Some(element) = self.free.pop() else {
            self.exhausted += 1;
            if let Some(key) = self.rows[k].take() {
                self.unname(key.element);
                self.write(k, 0);
                self.clears += 1;
            }
            return Assign::Exhausted;
        };
        if let Some(key) = self.rows[k] {
            self.unname(key.element);
        }
        self.rows[k] = Some(Key { va, element });
        self.elements[element as usize] = Element::Live { handle, held: held.clone() };
        self.write(k, top_level_key(va, element));
        self.assigned += 1;
        self.peak = self.peak.max(ELEMENTS - self.free.len());
        Assign::Taken { row: k as u32, element }
    }

    pub(crate) fn release_range(&mut self, start: u64, len: u64) -> usize {
        let end = start.saturating_add(len);
        let mut released = 0;
        for k in 0..ROWS {
            if let Some(key) = self.rows[k]
                && (start..end).contains(&key.va)
            {
                self.rows[k] = None;
                self.unname(key.element);
                self.write(k, 0);
                self.clears += 1;
                released += 1;
            }
        }
        released
    }

    pub(crate) fn take_writes(&mut self, sub: u64) -> Vec<(u32, u64)> {
        for e in std::mem::take(&mut self.clearing) {
            let element = &mut self.elements[e as usize];
            if let Element::Clearing { held } = std::mem::replace(element, Element::Free) {
                *element = Element::Retiring { _held: held };
                self.retiring.push_back((sub, e));
            }
        }
        std::mem::take(&mut self.writes)
    }

    fn write(&mut self, row: usize, key: u64) {
        let row = row as u32;
        match self.writes.iter_mut().find(|(r, _)| *r == row) {
            Some(queued) => queued.1 = key,
            None => self.writes.push((row, key)),
        }
    }

    pub(crate) fn stats(&self) -> RowStats {
        RowStats {
            live: self.live(),
            clearing: self.clearing.len(),
            retiring: self.retiring.len(),
            peak: self.peak,
            overflow: self.overflow,
            exhausted: self.exhausted,
            assigned: self.assigned,
            clears: self.clears,
            bda_mismatch: 0,
        }
    }
}

pub(crate) struct SlotRows {
    book: RowBook<Arc<OwnedAs>>,
    bda_mismatch: u64,
    overflow_said: bool,
    exhausted_said: bool,
}

impl SlotRows {
    pub(crate) fn new() -> Self {
        Self { book: RowBook::new(), bda_mismatch: 0, overflow_said: false, exhausted_said: false }
    }

    pub(crate) fn stats(&self) -> RowStats {
        RowStats { bda_mismatch: self.bda_mismatch, ..self.book.stats() }
    }

    pub(crate) fn gc(&mut self, sub: u64) {
        self.book.gc(sub);
    }

    pub(crate) fn release_range(&mut self, start: u64, len: u64) {
        self.book.release_range(start, len);
    }

    pub(crate) fn publish(
        &mut self,
        ctx: &'static VkContext,
        cmd: VkCommandBuffer,
        va: u64,
        obj: &Arc<OwnedAs>,
        sub: u64,
        pinned: &mut PinnedResources,
    ) {
        let Some(rows) = top_levels::current() else {
            return;
        };
        let taken = if va == 0 {
            None
        } else {
            match self.book.assign(va, obj.handle, obj, sub) {
                Assign::Taken { element, .. } => Some(element),
                Assign::Kept(_) => None,
                Assign::Overflow => {
                    if !std::mem::replace(&mut self.overflow_said, true) {
                        tracing::warn!(
                            va = format_args!("{va:#x}"),
                            "host_rt: no free top-level row in the address's window; programs find no top level at this address"
                        );
                    }
                    None
                }
                Assign::Exhausted => {
                    if !std::mem::replace(&mut self.exhausted_said, true) {
                        tracing::warn!(
                            va = format_args!("{va:#x}"),
                            "host_rt: no free top-level structure element; programs find no top level at this address"
                        );
                    }
                    None
                }
            }
        };
        let writes = self.book.take_writes(sub);
        if let Some(element) = taken {
            self.write_structure(ctx, &rows, element, va, obj);
        }
        if writes.is_empty() {
            return;
        }
        // Lists before this one may still read the keys it writes.
        super::barrier2(
            ctx,
            cmd,
            VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_2_ALL_GRAPHICS_BIT,
            0,
            VK_PIPELINE_STAGE_2_ALL_TRANSFER_BIT,
            0,
        );
        for (row, key) in writes {
            unsafe {
                (ctx.dev.cmd_update_buffer)(cmd, rows.keys(), u64::from(row) * 8, 8, (&raw const key).cast());
            }
        }
        let (src_stage, src_access, dst_stage, dst_access) = tlas_table_publish_barrier_scope();
        super::barrier2(ctx, cmd, src_stage, src_access, dst_stage, dst_access);
        pinned.push_as(Arc::clone(obj));
    }

    fn write_structure(&mut self, ctx: &'static VkContext, rows: &TopLevelRows, element: u32, va: u64, obj: &OwnedAs) {
        if let Some(get_address) = ctx.dev.get_acceleration_structure_device_address_khr {
            let info = VkAccelerationStructureDeviceAddressInfoKHR {
                sType: VK_STRUCTURE_TYPE_ACCELERATION_STRUCTURE_DEVICE_ADDRESS_INFO_KHR,
                pNext: std::ptr::null(),
                accelerationStructure: obj.handle,
            };
            let address = unsafe { get_address(ctx.device, &info) };
            let identity = crate::um::identity_type().is_some() && obj.is_in_place();
            if mismatch(address, obj.bda, va, identity) {
                self.bda_mismatch += 1;
                tracing::error!(
                    element,
                    va = format_args!("{va:#x}"),
                    address = format_args!("{address:#x}"),
                    expected = format_args!("{:#x}", obj.bda),
                    "host_rt: a top level's structure has another device address than expected"
                );
            }
        }
        rows.write_structure(element, obj.handle);
    }
}

fn mismatch(address: u64, expected: u64, va: u64, identity: bool) -> bool {
    address != expected || (identity && address != va)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAG: u64 = RETIRE_LAG_SUBS;

    fn book() -> RowBook<u32> {
        RowBook::new()
    }

    fn colliding(home: usize, n: usize) -> Vec<u64> {
        (1u64..)
            .map(|i| i * 0x100)
            .filter(|&va| top_level_home(va) as usize == home)
            .take(n)
            .collect()
    }

    fn taken(row: usize, element: u32) -> Assign {
        Assign::Taken { row: row as u32, element }
    }

    #[test]
    fn a_top_level_takes_its_home_row_and_an_element_and_keeps_them() {
        let mut b = book();
        let (x, y) = (0x1000, 0x2_0000);
        let (hx, hy) = (top_level_home(x) as usize, top_level_home(y) as usize);
        assert_eq!(b.assign(x, 0xa0, &1, 1), taken(hx, 0));
        assert_eq!(b.assign(y, 0xb0, &2, 1), taken(hy, 1));
        assert_eq!(
            b.take_writes(1),
            vec![(hx as u32, top_level_key(x, 0)), (hy as u32, top_level_key(y, 1))]
        );
        assert_eq!(b.assign(x, 0xa0, &1, 2), Assign::Kept(hx as u32));
        assert_eq!(b.take_writes(2), vec![]);
        let s = b.stats();
        assert_eq!((s.live, s.peak, s.assigned, s.clears, s.overflow), (2, 2, 2, 0, 0));
    }

    #[test]
    fn a_collision_probes_on_to_the_next_rows() {
        let mut b = book();
        let vas = colliding(10, 3);
        for (i, &va) in vas.iter().enumerate() {
            assert_eq!(b.assign(va, i as u64 + 1, &(i as u32), 1), taken(10 + i, i as u32));
        }
        assert_eq!(b.assign(vas[2], 3, &2, 2), Assign::Kept(12));
    }

    #[test]
    fn a_window_that_wraps_past_the_last_row_continues_at_row_0() {
        let mut b = book();
        let vas = colliding(ROWS - 2, 4);
        let rows: Vec<_> = vas
            .iter()
            .map(|&va| match b.assign(va, va, &0, 1) {
                Assign::Taken { row, .. } => row,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(rows, [ROWS as u32 - 2, ROWS as u32 - 1, 0, 1]);
    }

    #[test]
    fn a_window_full_of_other_addresses_overflows_while_the_table_has_free_rows() {
        let mut b = book();
        let vas = colliding(100, TOP_LEVEL_PROBE as usize + 1);
        for (i, &va) in vas[..TOP_LEVEL_PROBE as usize].iter().enumerate() {
            assert_eq!(b.assign(va, va, &0, 1), taken(100 + i, i as u32));
        }
        let last = vas[TOP_LEVEL_PROBE as usize];
        assert_eq!(b.assign(last, last, &0, 1), Assign::Overflow);
        assert_eq!(b.assign(last, last, &0, 2), Assign::Overflow);
        let s = b.stats();
        assert_eq!((s.live, s.overflow, s.assigned), (TOP_LEVEL_PROBE as usize, 2, TOP_LEVEL_PROBE as u64));
        assert_eq!(b.assign(vas[0], vas[0], &0, 3), Assign::Kept(100));
    }

    #[test]
    fn a_top_level_rebuilt_every_publication_keeps_its_row_and_retires_its_old_elements() {
        let mut b = book();
        let va = 0xd_deea_4b00;
        let home = top_level_home(va) as usize;
        let n = 4 * TOP_LEVEL_PROBE as u64;
        for i in 0..n {
            assert_eq!(b.assign(va, 0x100 + i, &(i as u32), i), taken(home, i as u32));
            assert_eq!(b.take_writes(i), vec![(home as u32, top_level_key(va, i as u32))]);
        }
        let s = b.stats();
        assert_eq!((s.live, s.retiring, s.clearing, s.overflow, s.exhausted), (1, n as usize - 1, 0, 0, 0));
        assert_eq!(s.peak, n as usize);
        b.gc(1 + LAG - 1);
        assert_eq!(b.stats().retiring, n as usize - 1);
        b.gc(1 + LAG);
        assert_eq!(b.stats().retiring, n as usize - 2);
    }

    #[test]
    fn an_element_a_key_stopped_naming_is_given_again_only_after_the_retire_lag() {
        let mut b = book();
        let (va, other) = (0x1000, 0x10_0000);
        let home = top_level_home(va) as usize;
        assert_eq!(b.assign(va, 0xa0, &0, 1), taken(home, 0));
        b.take_writes(1);
        for e in 1..ELEMENTS as u64 {
            assert!(matches!(b.assign(other, e, &0, 2), Assign::Taken { .. }), "element {e}");
            b.take_writes(2);
        }
        assert_eq!(b.assign(va, 0xa1, &1, 3), Assign::Exhausted);
        assert_eq!(b.take_writes(3), vec![(home as u32, 0)]);
        assert_eq!(b.stats().retiring, ELEMENTS - 1);
        assert_eq!(b.assign(va, 0xa1, &1, 2 + LAG - 1), Assign::Exhausted);
        assert!(matches!(b.assign(va, 0xa1, &1, 2 + LAG), Assign::Taken { row, .. } if row as usize == home));
        assert_eq!(b.stats().retiring, 1);
        b.gc(3 + LAG);
        let s = b.stats();
        assert_eq!((s.retiring, s.exhausted, s.clears, s.peak), (0, 2, 1, ELEMENTS));
    }

    #[test]
    fn a_released_range_clears_the_rows_it_names_and_the_row_is_given_again_at_once() {
        let mut b = book();
        let (a, c, d) = (0x1000, 0x5000, 0x9000);
        b.assign(a, 1, &1, 1);
        b.assign(c, 2, &2, 1);
        b.assign(d, 3, &3, 1);
        b.take_writes(1);
        assert_eq!(b.release_range(a, 0x1000), 1, "[0x1000, 0x2000) names the first alone");
        assert_eq!(b.live(), 2);
        let home = top_level_home(a);
        assert_eq!(b.assign(a, 4, &4, 2), taken(home as usize, 3));
        assert_eq!(b.take_writes(3), vec![(home, top_level_key(a, 3))]);
        let s = b.stats();
        assert_eq!((s.live, s.clearing, s.retiring, s.clears), (3, 0, 1, 1));
        b.gc(3 + LAG);
        assert_eq!(b.stats().retiring, 0);
    }

    #[test]
    fn an_element_holds_its_structure_until_it_is_free() {
        let held = Arc::new(());
        let mut b: RowBook<Arc<()>> = RowBook::new();
        b.assign(0x1000, 1, &held, 1);
        assert_eq!(Arc::strong_count(&held), 2);
        b.release_range(0x1000, 1);
        assert_eq!(Arc::strong_count(&held), 2, "released, the key not yet cleared");
        b.take_writes(5);
        b.gc(5 + LAG - 1);
        assert_eq!(Arc::strong_count(&held), 2, "cleared, not yet past the lag");
        b.gc(5 + LAG);
        assert_eq!(Arc::strong_count(&held), 1);
    }

    #[test]
    fn the_device_address_is_checked_against_the_engine_and_the_title() {
        assert!(!mismatch(0x1000, 0x1000, 0x1000, true));
        assert!(!mismatch(0x2000, 0x2000, 0x1000, false), "a pooled structure is not at its title address");
        assert!(mismatch(0x2000, 0x1000, 0x1000, false));
        assert!(mismatch(0x2000, 0x2000, 0x1000, true), "built in place, it is where the title says");
    }
}
