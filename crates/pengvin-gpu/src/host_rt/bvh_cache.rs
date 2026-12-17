#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ops::Bound;

pub const CONSOLE_BVH_HEADER_SIZE: usize = 64;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlasHandle(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlasKey {
    pub bvh_va: u64,
    pub byte_len: u64,
    pub header_fingerprint: u64,
}

impl BlasKey {
    #[inline]
    pub const fn new(bvh_va: u64, byte_len: u64, header_fingerprint: u64) -> Self {
        Self {
            bvh_va,
            byte_len,
            header_fingerprint,
        }
    }

    #[inline]
    pub const fn end_va(self) -> Option<u64> {
        self.bvh_va.checked_add(self.byte_len)
    }

    #[inline]
    pub const fn validate(self) -> Result<u64, InvalidKeyReason> {
        if self.bvh_va == 0 {
            return Err(InvalidKeyReason::ZeroVa);
        }
        if self.byte_len == 0 {
            return Err(InvalidKeyReason::ZeroLength);
        }
        match self.bvh_va.checked_add(self.byte_len) {
            Some(end_va) => Ok(end_va),
            None => Err(InvalidKeyReason::AddressOverflow),
        }
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.validate().is_ok()
    }
}

#[inline]
pub fn header_fingerprint(header: &[u8]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut hash = FNV_OFFSET_BASIS;
    for &byte in header {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[inline]
pub fn header_fingerprint_64(header: &[u8; CONSOLE_BVH_HEADER_SIZE]) -> u64 {
    header_fingerprint(header)
}

#[inline]
pub fn header_fingerprint_from_slice(bvh_bytes: &[u8]) -> Option<u64> {
    let header = bvh_bytes.get(..CONSOLE_BVH_HEADER_SIZE)?;
    Some(header_fingerprint(header))
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InvalidKeyReason {
    ZeroVa,
    ZeroLength,
    AddressOverflow,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LookupResult<'a, H> {
    Hit {
        handle: &'a H,
        last_used_serial: u64,
    },
    Build {
        key: BlasKey,
        replaced_stale: bool,
    },
    Invalid(InvalidKeyReason),
}

#[derive(Debug, PartialEq, Eq)]
pub struct InsertError<H> {
    pub reason: InvalidKeyReason,
    pub handle: H,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RetireReason {
    Replaced,
    VaInvalidated,
    OverlapReplaced,
    Cleared,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResidentBlas<H> {
    pub key: BlasKey,
    pub handle: H,
    pub last_used_serial: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetiredBlas<H> {
    pub key: BlasKey,
    pub handle: H,
    pub last_used_serial: u64,
    pub reason: RetireReason,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BlasCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub rebuilds: u64,
    pub invalidations: u64,
    pub resident_count: usize,
    pub resident_bytes: u64,
    pub pending_retire_count: usize,
    pub retired_collected: u64,
}

#[derive(Debug)]
pub struct BlasCache<H = BlasHandle> {
    /// Resident BLASes indexed by `key.bvh_va`. Invariant: resident intervals
    /// `[bvh_va, bvh_va + byte_len)` are valid and pairwise disjoint.
    resident: BTreeMap<u64, ResidentBlas<H>>,
    /// Multiset of resident `byte_len` values so `max_byte_len()` stays exact on removal.
    len_counts: BTreeMap<u64, usize>,
    pending_retire: Vec<RetiredBlas<H>>,
    resident_bytes: u64,
    hits: u64,
    misses: u64,
    rebuilds: u64,
    invalidations: u64,
    retired_collected: u64,
}

impl<H> Default for BlasCache<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> BlasCache<H> {
    pub fn new() -> Self {
        Self {
            resident: BTreeMap::new(),
            len_counts: BTreeMap::new(),
            pending_retire: Vec::new(),
            resident_bytes: 0,
            hits: 0,
            misses: 0,
            rebuilds: 0,
            invalidations: 0,
            retired_collected: 0,
        }
    }

    pub fn lookup_or_plan(&mut self, key: BlasKey, frame_serial: u64) -> LookupResult<'_, H> {
        if let Err(reason) = key.validate() {
            return LookupResult::Invalid(reason);
        }

        let is_exact_hit = self
            .resident
            .get(&key.bvh_va)
            .is_some_and(|entry| entry.key == key);

        if is_exact_hit {
            let entry = self
                .resident
                .get_mut(&key.bvh_va)
                .expect("checked resident entry exists");
            entry.last_used_serial = entry.last_used_serial.max(frame_serial);
            self.hits += 1;
            return LookupResult::Hit {
                handle: &entry.handle,
                last_used_serial: entry.last_used_serial,
            };
        }

        if let Some(stale) = self.remove_resident(key.bvh_va) {
            self.push_retired(stale, RetireReason::Replaced);
            self.rebuilds += 1;
            return LookupResult::Build {
                key,
                replaced_stale: true,
            };
        }

        self.misses += 1;
        LookupResult::Build {
            key,
            replaced_stale: false,
        }
    }

    pub fn insert(
        &mut self,
        key: BlasKey,
        handle: H,
        frame_serial: u64,
    ) -> Result<usize, InsertError<H>> {
        if let Err(reason) = key.validate() {
            return Err(InsertError { reason, handle });
        }

        let retired = self.retire_overlapping(key.bvh_va, key.byte_len, RetireReason::OverlapReplaced);
        if retired > 0 {
            self.invalidations += retired as u64;
        }

        self.resident_bytes = self.resident_bytes.saturating_add(key.byte_len);
        *self.len_counts.entry(key.byte_len).or_insert(0) += 1;
        self.resident.insert(
            key.bvh_va,
            ResidentBlas {
                key,
                handle,
                last_used_serial: frame_serial,
            },
        );
        Ok(retired)
    }

    pub fn invalidate_va_range(&mut self, va: u64, len: u64) -> usize {
        if len == 0 || self.resident.is_empty() {
            return 0;
        }
        let retired = self.retire_overlapping(va, len, RetireReason::VaInvalidated);
        self.invalidations += retired as u64;
        retired
    }

    pub fn collect_retired(&mut self, completed_serial: u64) -> Vec<RetiredBlas<H>> {
        if self.pending_retire.is_empty() {
            return Vec::new();
        }
        let mut ready = Vec::new();
        let mut still_pending = Vec::new();
        for entry in self.pending_retire.drain(..) {
            if entry.last_used_serial <= completed_serial {
                ready.push(entry);
            } else {
                still_pending.push(entry);
            }
        }
        self.pending_retire = still_pending;
        self.retired_collected += ready.len() as u64;
        ready
    }

    pub fn touch(&mut self, bvh_va: u64, frame_serial: u64) -> bool {
        if let Some(entry) = self.resident.get_mut(&bvh_va) {
            entry.last_used_serial = entry.last_used_serial.max(frame_serial);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) -> usize {
        let count = self.resident.len();
        if count == 0 {
            return 0;
        }
        let entries = std::mem::take(&mut self.resident);
        self.len_counts.clear();
        self.resident_bytes = 0;
        for (_, entry) in entries {
            self.push_retired(entry, RetireReason::Cleared);
        }
        count
    }

    pub fn drain_all_retired(&mut self) -> Vec<RetiredBlas<H>> {
        let drained = std::mem::take(&mut self.pending_retire);
        self.retired_collected += drained.len() as u64;
        drained
    }

    pub fn stats(&self) -> BlasCacheStats {
        BlasCacheStats {
            hits: self.hits,
            misses: self.misses,
            rebuilds: self.rebuilds,
            invalidations: self.invalidations,
            resident_count: self.resident.len(),
            resident_bytes: self.resident_bytes,
            pending_retire_count: self.pending_retire.len(),
            retired_collected: self.retired_collected,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.resident.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.resident.is_empty()
    }

    #[inline]
    pub fn resident_bytes(&self) -> u64 {
        self.resident_bytes
    }

    #[inline]
    pub fn pending_retire_count(&self) -> usize {
        self.pending_retire.len()
    }

    #[inline]
    pub fn max_byte_len(&self) -> u64 {
        self.len_counts.keys().next_back().copied().unwrap_or(0)
    }

    #[inline]
    pub fn get(&self, bvh_va: u64) -> Option<&ResidentBlas<H>> {
        self.resident.get(&bvh_va)
    }

    #[inline]
    pub fn contains_va(&self, bvh_va: u64) -> bool {
        self.resident.contains_key(&bvh_va)
    }

    pub fn iter_resident(&self) -> impl Iterator<Item = &ResidentBlas<H>> {
        self.resident.values()
    }

    #[inline]
    pub fn pending_retired(&self) -> &[RetiredBlas<H>] {
        &self.pending_retire
    }

    fn retire_overlapping(&mut self, va: u64, len: u64, reason: RetireReason) -> usize {
        if len == 0 || self.resident.is_empty() {
            return 0;
        }
        let max_len = self.max_byte_len();
        let lower = va.saturating_sub(max_len);
        let upper = match va.checked_add(len) {
            Some(end_va) => Bound::Excluded(end_va),
            None => Bound::Unbounded,
        };

        let query_start = u128::from(va);
        let query_end = query_start + u128::from(len);

        let mut victims = Vec::new();
        for (&entry_va, entry) in self.resident.range((Bound::Included(lower), upper)) {
            let entry_start = u128::from(entry_va);
            let entry_end = entry_start + u128::from(entry.key.byte_len);
            if entry_start < query_end && query_start < entry_end {
                victims.push(entry_va);
            }
        }

        let count = victims.len();
        for victim_va in victims {
            if let Some(entry) = self.remove_resident(victim_va) {
                self.push_retired(entry, reason);
            }
        }
        count
    }

    fn remove_resident(&mut self, bvh_va: u64) -> Option<ResidentBlas<H>> {
        let entry = self.resident.remove(&bvh_va)?;
        self.resident_bytes = self.resident_bytes.saturating_sub(entry.key.byte_len);
        if let Some(count) = self.len_counts.get_mut(&entry.key.byte_len) {
            *count -= 1;
            if *count == 0 {
                self.len_counts.remove(&entry.key.byte_len);
            }
        }
        Some(entry)
    }

    fn push_retired(&mut self, entry: ResidentBlas<H>, reason: RetireReason) {
        self.pending_retire.push(RetiredBlas {
            key: entry.key,
            handle: entry.handle,
            last_used_serial: entry.last_used_serial,
            reason,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(va: u64, len: u64, fp: u64) -> BlasKey {
        BlasKey::new(va, len, fp)
    }

    #[test]
    fn static_blas_never_age_evicts_across_10000_plus_frames() {
        let mut cache = BlasCache::new();
        let k_static = key(0x1_0000_0000, 4096, 0xaaaa);
        let k_active = key(0x2_0000_0000, 4096, 0xbbbb);

        assert_eq!(
            cache.lookup_or_plan(k_static, 1),
            LookupResult::Build {
                key: k_static,
                replaced_stale: false,
            }
        );
        assert_eq!(cache.insert(k_static, BlasHandle(10), 1), Ok(0));

        assert_eq!(
            cache.lookup_or_plan(k_active, 1),
            LookupResult::Build {
                key: k_active,
                replaced_stale: false,
            }
        );
        assert_eq!(cache.insert(k_active, BlasHandle(20), 1), Ok(0));

        for frame in [2, 3, 4, 10_002, 12_001, 1 << 40] {
            assert_eq!(
                cache.lookup_or_plan(k_active, frame),
                LookupResult::Hit {
                    handle: &BlasHandle(20),
                    last_used_serial: frame,
                }
            );
            assert!(cache.collect_retired(frame).is_empty());
        }

        assert_eq!(cache.len(), 2);
        assert_eq!(
            cache.lookup_or_plan(k_static, (1 << 40) + 1),
            LookupResult::Hit {
                handle: &BlasHandle(10),
                last_used_serial: (1 << 40) + 1,
            }
        );
        let st = cache.stats();
        assert_eq!(st.hits, 7);
        assert_eq!(st.misses, 2);
        assert_eq!(st.rebuilds, 0);
        assert_eq!(st.invalidations, 0);
        assert_eq!(st.resident_count, 2);
        assert_eq!(st.resident_bytes, 8192);
        assert_eq!(st.pending_retire_count, 0);
    }

    #[test]
    fn va_range_invalidation_exact_partial_straddling_and_adjacent() {
        let mut cache = BlasCache::new();
        assert_eq!(cache.insert(key(0x1000, 0x1000, 1), BlasHandle(1), 10), Ok(0));
        assert_eq!(cache.insert(key(0x2000, 0x1000, 2), BlasHandle(2), 11), Ok(0));
        assert_eq!(cache.insert(key(0x4000, 0x2000, 3), BlasHandle(3), 12), Ok(0));
        assert_eq!(cache.insert(key(0x8000, 0x1000, 4), BlasHandle(4), 13), Ok(0));

        assert_eq!(cache.invalidate_va_range(0x1000, 0), 0);
        assert_eq!(cache.len(), 4);

        assert_eq!(cache.invalidate_va_range(0x0800, 0x0800), 0);
        assert_eq!(cache.invalidate_va_range(0x3000, 0x1000), 0);
        assert_eq!(cache.invalidate_va_range(0x9000, 0x1000), 0);
        assert_eq!(cache.len(), 4);

        assert_eq!(cache.invalidate_va_range(0x5ff0, 0x0020), 1);
        assert!(!cache.contains_va(0x4000));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.max_byte_len(), 0x1000);

        assert_eq!(cache.invalidate_va_range(0x1800, 0x1000), 2);
        assert!(!cache.contains_va(0x1000));
        assert!(!cache.contains_va(0x2000));
        assert!(cache.contains_va(0x8000));
        assert_eq!(cache.len(), 1);

        assert_eq!(cache.invalidate_va_range(0x8000, 0x1000), 1);
        assert!(cache.is_empty());
        assert_eq!(cache.resident_bytes(), 0);
        assert_eq!(cache.max_byte_len(), 0);
        assert_eq!(cache.pending_retire_count(), 4);
        assert_eq!(cache.stats().invalidations, 4);
    }

    #[test]
    fn va_range_invalidation_handles_u64_max_overflow_safely() {
        let mut cache = BlasCache::new();
        let top = key(u64::MAX - 0x1000, 0x1000, 99);
        assert_eq!(cache.insert(top, BlasHandle(99), 5), Ok(0));

        assert_eq!(cache.invalidate_va_range(u64::MAX, 0x1000), 0);
        assert_eq!(cache.len(), 1);

        assert_eq!(cache.invalidate_va_range(u64::MAX - 1, u64::MAX), 1);
        assert!(cache.is_empty());
        assert_eq!(cache.pending_retire_count(), 1);
    }

    #[test]
    fn in_place_rebuild_on_fingerprint_or_length_change_retires_old() {
        let mut cache = BlasCache::new();
        let mut header = [0; 64];
        let k1 = key(0x10_0000, 4096, header_fingerprint(&header));
        assert_eq!(cache.insert(k1, BlasHandle(1), 50), Ok(0));

        assert_eq!(
            cache.lookup_or_plan(k1, 60),
            LookupResult::Hit {
                handle: &BlasHandle(1),
                last_used_serial: 60,
            }
        );

        header[0x10..0x14].copy_from_slice(&(-1.0f32).to_le_bytes());
        let k2 = key(0x10_0000, 4096, header_fingerprint(&header));
        assert_eq!(
            cache.lookup_or_plan(k2, 65),
            LookupResult::Build {
                key: k2,
                replaced_stale: true,
            }
        );
        assert_eq!(cache.insert(k2, BlasHandle(2), 65), Ok(0));

        let k3 = BlasKey { byte_len: 8192, ..k2 };
        assert_eq!(
            cache.lookup_or_plan(k3, 70),
            LookupResult::Build {
                key: k3,
                replaced_stale: true,
            }
        );
        assert_eq!(cache.insert(k3, BlasHandle(3), 70), Ok(0));

        assert_eq!(cache.stats().rebuilds, 2);
        assert_eq!(cache.pending_retire_count(), 2);

        assert!(cache.collect_retired(59).is_empty());

        let r1 = cache.collect_retired(60);
        assert_eq!(r1.len(), 1);
        assert_eq!(r1[0].handle, BlasHandle(1));
        assert_eq!(r1[0].last_used_serial, 60);
        assert_eq!(r1[0].reason, RetireReason::Replaced);

        assert!(cache.collect_retired(64).is_empty());

        let r2 = cache.collect_retired(65);
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].handle, BlasHandle(2));
        assert_eq!(r2[0].last_used_serial, 65);
        assert_eq!(r2[0].reason, RetireReason::Replaced);
        assert_eq!(cache.stats().retired_collected, 2);
    }

    #[test]
    fn fence_serial_ordering_holds_in_flight_entries_until_completed() {
        let mut cache = BlasCache::new();
        assert_eq!(cache.insert(key(0x1000, 0x100, 1), BlasHandle(1), 100), Ok(0));
        assert_eq!(cache.insert(key(0x2000, 0x100, 2), BlasHandle(2), 50), Ok(0));
        assert_eq!(cache.insert(key(0x3000, 0x100, 3), BlasHandle(3), 200), Ok(0));

        assert_eq!(
            cache.lookup_or_plan(key(0x1000, 0x100, 1), 80),
            LookupResult::Hit {
                handle: &BlasHandle(1),
                last_used_serial: 100,
            }
        );

        assert_eq!(cache.invalidate_va_range(0x1000, 0x3000), 3);
        assert_eq!(cache.pending_retire_count(), 3);

        assert!(cache.collect_retired(49).is_empty());

        let batch1 = cache.collect_retired(99);
        assert_eq!(batch1.len(), 1);
        assert_eq!(batch1[0].handle, BlasHandle(2));

        let batch2 = cache.collect_retired(150);
        assert_eq!(batch2.len(), 1);
        assert_eq!(batch2[0].handle, BlasHandle(1));

        let batch3 = cache.collect_retired(200);
        assert_eq!(batch3.len(), 1);
        assert_eq!(batch3[0].handle, BlasHandle(3));

        assert_eq!(cache.pending_retire_count(), 0);
        assert_eq!(cache.stats().retired_collected, 3);
    }

    #[test]
    fn overlapping_insert_preserves_disjoint_invariant() {
        let mut cache = BlasCache::new();
        assert_eq!(cache.insert(key(0x1000, 0x1000, 1), BlasHandle(1), 10), Ok(0));
        assert_eq!(cache.insert(key(0x2000, 0x1000, 2), BlasHandle(2), 11), Ok(0));

        assert_eq!(cache.insert(key(0x1800, 0x1000, 3), BlasHandle(3), 12), Ok(2));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.resident_bytes(), 0x1000);
        assert_eq!(cache.pending_retire_count(), 2);
        assert!(cache
            .pending_retired()
            .iter()
            .all(|r| r.reason == RetireReason::OverlapReplaced));
    }

    #[test]
    fn stress_many_blases_matches_brute_force_oracle() {
        let mut cache = BlasCache::new();
        let mut oracle: Vec<(u64, u64, u64, u64)> = Vec::new();

        let mut cursor = 0x1000_0000u64;
        for i in 0..200u64 {
            let len = 256 * (1 + (i % 17));
            let fp = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let serial = 1 + (i % 50);
            assert_eq!(cache.insert(key(cursor, len, fp), BlasHandle(i), serial), Ok(0));
            oracle.push((cursor, len, fp, serial));
            cursor += len + 512;
        }
        assert_eq!(cache.len(), 200);

        let mut lcg = 0x1234_5678_9abc_def0u64;
        let next_u64 = |state: &mut u64| {
            *state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *state
        };

        let span = cursor - 0x1000_0000;
        let mut total_invalidated = 0usize;
        for _ in 0..20 {
            let va = 0x1000_0000 + (next_u64(&mut lcg) % span);
            let len = 1 + (next_u64(&mut lcg) % 32_768);
            let q_start = u128::from(va);
            let q_end = q_start + u128::from(len);

            let before = oracle.len();
            oracle.retain(|&(e_va, e_len, _, _)| {
                let e_start = u128::from(e_va);
                let e_end = e_start + u128::from(e_len);
                !(e_start < q_end && q_start < e_end)
            });
            let expected = before - oracle.len();
            let got = cache.invalidate_va_range(va, len);
            assert_eq!(got, expected, "mismatch for range [{va:#x}, +{len:#x})");
            total_invalidated += got;
        }

        assert!(total_invalidated > 0 && !oracle.is_empty(), "the queries must drop some entries and leave some");
        assert_eq!(cache.len(), oracle.len());
        let expected_bytes: u64 = oracle.iter().map(|&(_, len, _, _)| len).sum();
        assert_eq!(cache.resident_bytes(), expected_bytes);
        let expected_max: u64 = oracle.iter().map(|&(_, len, _, _)| len).max().unwrap_or(0);
        assert_eq!(cache.max_byte_len(), expected_max);

        for &(va, len, fp, _) in &oracle {
            let entry = cache.get(va).expect("oracle entry missing from cache");
            assert_eq!(entry.key, key(va, len, fp));
        }

        let mut collected = 0usize;
        for s in 0..=50 {
            collected += cache.collect_retired(s).len();
        }
        assert_eq!(collected, total_invalidated);
        assert_eq!(cache.pending_retire_count(), 0);
    }
}
