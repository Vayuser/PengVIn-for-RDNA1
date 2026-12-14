use super::OutOfWindow;
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const REGION_BITS: usize = 24;
pub(crate) const PAGE_BITS: usize = 12;
pub(crate) const PAGES: usize = 1 << (REGION_BITS - PAGE_BITS);
pub(crate) const REGIONS: usize = 1 << (37 - REGION_BITS);
pub(crate) type Key = (u64, u64);
pub(crate) type Region = BTreeMap<usize, (usize, Key)>;
pub(crate) type Delta = Vec<(usize, Option<Arc<Region>>)>;

#[derive(Default)]
pub(crate) struct Physical {
    identities: BTreeMap<u32, u64>,
    serial: u64,
    regions: BTreeMap<usize, Arc<Region>>,
    revisions: BTreeMap<usize, u64>,
    version: u64,
}

impl Physical {
    /// Required whenever a pool slot is created or recycled, so stale identities never alias.
    pub(crate) fn new_pool(&mut self, id: u32) {
        self.serial = self.serial.checked_add(1).unwrap();
        self.identities.insert(id, self.serial);
    }

    pub(crate) fn mapping(
        &mut self,
        va: usize,
        bytes: usize,
        backing: Option<(u32, u64)>,
    ) -> Result<(), OutOfWindow> {
        if bytes == 0 {
            return Ok(());
        }
        let end_bytes = super::in_window(va, bytes)?;
        let base = va >> PAGE_BITS;
        let end = end_bytes.div_ceil(1 << PAGE_BITS);
        if end <= base {
            return Ok(());
        }
        let key = backing.map(|(id, offset)| {
            if !self.identities.contains_key(&id) {
                self.new_pool(id);
            }
            (self.identities[&id], offset >> PAGE_BITS)
        });
        self.version = self.version.checked_add(1).unwrap();
        for region in base / PAGES..end.div_ceil(PAGES) {
            let lo = base.max(region * PAGES);
            let hi = end.min((region + 1) * PAGES);
            let at = lo - region * PAGES;
            let len = hi - lo;
            if key.is_none() && !self.regions.contains_key(&region) {
                continue;
            }
            let runs = self.regions.entry(region).or_default();
            let runs = Arc::make_mut(runs);
            clear_range(runs, at, at + len);
            if let Some(key) = key {
                runs.insert(at, (len, (key.0, key.1 + (lo - base) as u64)));
            }
            if runs.is_empty() {
                self.regions.remove(&region);
            }
            self.revisions.insert(region, self.version);
        }
        Ok(())
    }

    pub(crate) fn since(&self, version: u64) -> (u64, Delta) {
        let delta = if self.version == version {
            Vec::new()
        } else {
            self.revisions
                .iter()
                .filter(|(_, v)| **v > version)
                .map(|(&r, _)| (r, self.regions.get(&r).cloned()))
                .collect()
        };
        (self.version, delta)
    }
}

fn clear_range(runs: &mut Region, lo: usize, hi: usize) {
    let first = runs
        .range(..=lo)
        .next_back()
        .filter(|&(&start, &(len, _))| start + len > lo)
        .map(|(&start, _)| start)
        .unwrap_or(lo);
    let overlapping: Vec<(usize, usize, Key)> = runs
        .range(first..hi)
        .map(|(&start, &(len, key))| (start, len, key))
        .collect();
    for (start, len, key) in overlapping {
        runs.remove(&start);
        if start < lo {
            runs.insert(start, (lo - start, key));
        }
        let end = start + len;
        if end > hi {
            let skip = (hi - start) as u64;
            runs.insert(hi, (end - hi, (key.0, key.1 + skip)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_memory::WINDOW_BYTES;

    #[test]
    fn mapping_tracks_pool_identities_and_incremental_deltas() {
        let mut p = Physical::default();
        p.new_pool(1);
        p.mapping(0x10_0000, 0x4000, Some((1, 0x2000))).unwrap();
        let (v1, d1) = p.since(0);
        assert_eq!(v1, 1);
        assert_eq!(d1.len(), 1);
        assert_eq!(d1[0].0, 0);
        let reg = d1[0].1.as_ref().unwrap();
        assert_eq!(reg.get(&0x100), Some(&(4, (1, 2))));

        let (v1_again, d_empty) = p.since(v1);
        assert_eq!(v1_again, v1);
        assert!(d_empty.is_empty());

        p.new_pool(1);
        p.mapping(0x10_0000, 0x4000, Some((1, 0x2000))).unwrap();
        let (v2, d2) = p.since(v1);
        assert_eq!(v2, 2);
        let reg2 = d2[0].1.as_ref().unwrap();
        assert_eq!(reg2.get(&0x100), Some(&(4, (2, 2))));
    }

    #[test]
    fn partial_unmap_splits_run_and_preserves_page_offsets() {
        let mut p = Physical::default();
        p.new_pool(7);
        p.mapping(0x10000, 8 * 4096, Some((7, 0x5000))).unwrap();
        p.mapping(0x12000, 2 * 4096, None).unwrap();
        let (_, delta) = p.since(0);
        let reg = delta[0].1.as_ref().unwrap();
        assert_eq!(reg.len(), 2);
        assert_eq!(reg.get(&16), Some(&(2, (1, 5))));
        assert_eq!(reg.get(&20), Some(&(4, (1, 9))));

        p.mapping(0x10000, 8 * 4096, None).unwrap();
        let (_, delta) = p.since(1);
        assert_eq!(delta, vec![(0, None)]);
    }

    #[test]
    fn mapping_across_region_boundary_advances_page_offset() {
        let mut p = Physical::default();
        p.new_pool(2);
        let boundary = 1usize << REGION_BITS;
        p.mapping(boundary - 2 * 4096, 5 * 4096, Some((2, 0x10_0000))).unwrap();
        let (_, delta) = p.since(0);
        assert_eq!(delta.len(), 2);
        let r0 = delta[0].1.as_ref().unwrap();
        let r1 = delta[1].1.as_ref().unwrap();
        assert_eq!(delta[0].0, 0);
        assert_eq!(r0.get(&(PAGES - 2)), Some(&(2, (1, 0x100))));
        assert_eq!(delta[1].0, 1);
        assert_eq!(r1.get(&0), Some(&(3, (1, 0x102))));
    }

    #[test]
    fn mapping_past_window_or_overflowing_returns_error_without_mutation() {
        let mut p = Physical::default();
        p.new_pool(1);
        let err = p.mapping(WINDOW_BYTES - 4096, 8192, Some((1, 0))).unwrap_err();
        assert_eq!(
            err,
            OutOfWindow {
                start: WINDOW_BYTES - 4096,
                len: 8192,
                limit: WINDOW_BYTES,
            }
        );
        assert_eq!(p.since(0), (0, Vec::new()));

        let overflow = p.mapping(usize::MAX - 16, 64, Some((1, 0))).unwrap_err();
        assert_eq!(overflow.limit, WINDOW_BYTES);
        assert_eq!(p.since(0), (0, Vec::new()));
    }
}
