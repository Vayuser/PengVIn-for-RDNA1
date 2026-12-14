use super::OutOfWindow;
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const WORDS: usize = 1024;
pub(crate) const BRANCHES: usize = 1024;
const SHIFT: usize = 12;
const PAGES: usize = WORDS * 32;
pub(crate) type Bits = [u32; WORDS];
pub(crate) type Delta = Vec<(usize, Option<Arc<Bits>>)>;

#[derive(Default)]
pub(crate) struct Resident {
    version: u64,
    blocks: BTreeMap<usize, Arc<Bits>>,
    changed: BTreeMap<usize, u64>,
}

impl Resident {
    pub(crate) fn change(
        &mut self,
        start: usize,
        len: usize,
        resident: bool,
    ) -> Result<(), OutOfWindow> {
        if len == 0 {
            return Ok(());
        }
        let end_bytes = super::in_window(start, len)?;
        let first = start >> SHIFT;
        let last = end_bytes.div_ceil(1 << SHIFT);
        if first >= last {
            return Ok(());
        }
        let version = self.version.checked_add(1).unwrap();
        for page in first / PAGES..last.div_ceil(PAGES) {
            if !resident && !self.blocks.contains_key(&page) {
                continue;
            }
            let lo = first.saturating_sub(page * PAGES);
            let hi = (last - page * PAGES).min(PAGES);
            let block = self
                .blocks
                .entry(page)
                .or_insert_with(|| Arc::new([0; WORDS]));
            let mut changed = false;
            for w in lo / 32..hi.div_ceil(32) {
                let mask = (u32::MAX << lo.saturating_sub(w * 32))
                    & (u32::MAX >> (32 - (hi - w * 32).min(32)));
                let old = block[w];
                let new = if resident { old | mask } else { old & !mask };
                if new != old {
                    Arc::make_mut(block)[w] = new;
                    changed = true;
                }
            }
            if changed {
                if !resident && block.iter().all(|&w| w == 0) {
                    self.blocks.remove(&page);
                }
                self.changed.insert(page, version);
                self.version = version;
            }
        }
        Ok(())
    }

    pub(crate) fn since(&self, version: u64) -> (u64, Delta) {
        (
            self.version,
            if self.version == version {
                Vec::new()
            } else {
                self.changed
                    .iter()
                    .filter(|(_, v)| **v > version)
                    .map(|(&i, _)| (i, self.blocks.get(&i).cloned()))
                    .collect()
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title_memory::WINDOW_BYTES;

    #[test]
    fn resident_sets_clears_and_compacts_across_word_and_branch_boundaries() {
        let mut r = Resident::default();
        let branch_bytes = PAGES << SHIFT;
        r.change(branch_bytes - 3 * 4096, 5 * 4096, true).unwrap();
        let (v1, d1) = r.since(0);
        assert_eq!(v1, 1);
        assert_eq!(d1.len(), 2);
        assert_eq!(d1[0].0, 0);
        assert_eq!(d1[0].1.as_ref().unwrap()[WORDS - 1], 0xe000_0000);
        assert_eq!(d1[1].0, 1);
        assert_eq!(d1[1].1.as_ref().unwrap()[0], 0x0000_0003);

        r.change(branch_bytes - 3 * 4096, 5 * 4096, true).unwrap();
        let (v_same, d_empty) = r.since(v1);
        assert_eq!(v_same, v1);
        assert!(d_empty.is_empty());

        r.change(branch_bytes, 2 * 4096, false).unwrap();
        let (v2, d2) = r.since(v1);
        assert_eq!(v2, 2);
        assert_eq!(d2, vec![(1, None)]);
    }

    #[test]
    fn resident_past_window_or_overflowing_returns_error_without_mutation() {
        let mut r = Resident::default();
        let err = r.change(WINDOW_BYTES - 4096, 8192, true).unwrap_err();
        assert_eq!(
            err,
            OutOfWindow {
                start: WINDOW_BYTES - 4096,
                len: 8192,
                limit: WINDOW_BYTES,
            }
        );
        assert_eq!(r.since(0), (0, Vec::new()));

        let overflow = r.change(usize::MAX - 16, 64, true).unwrap_err();
        assert_eq!(overflow.limit, WINDOW_BYTES);
        assert_eq!(r.since(0), (0, Vec::new()));
    }
}
