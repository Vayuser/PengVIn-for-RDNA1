
use std::collections::VecDeque;

use super::Premise;

pub const HANDLE: u64 = 1 << 62;

const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
pub const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

pub const INDICES: usize = 1 << INDEX_BITS;

pub const fn index_of(value: u64) -> usize {
    (value as usize) & (INDICES - 1)
}

pub(super) fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape: bit 62,
/// the generation in bits 24-39, the index in bits 0-23, every other bit 0.
pub fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some((
        (value & ((1 << INDEX_BITS) - 1)) as u32,
        (value >> INDEX_BITS) as u16,
    ))
}

#[cfg(test)]
pub fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

#[cfg(test)]
pub fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

struct Slot<R> {
    generation: u16,
    record: Option<R>,
}

/// An index goes to the back of a queue at its release and its generation moves on (never to 0); one released at its last generation is retired.
pub(super) struct Slots<R> {
    slots: Vec<Slot<R>>,
    free: VecDeque<u32>,
    base: u32,
    stride: u32,
    limit: usize,
}

impl<R> Slots<R> {
    pub(super) fn with_shard(base: u32, stride: u32, limit: usize) -> Self {
        debug_assert!(stride > 0 && base < stride);
        let max_index = (1usize << INDEX_BITS) - 1;
        let max_local = if (base as usize) > max_index {
            0
        } else {
            (max_index - base as usize) / (stride as usize) + 1
        };
        Self {
            slots: Vec::new(),
            free: VecDeque::new(),
            base,
            stride,
            limit: limit.min(max_local),
        }
    }

    pub(super) fn limit(&self) -> usize {
        self.limit
    }

    pub(super) fn has_free(&self) -> bool {
        !self.free.is_empty()
    }

    fn local_index(&self, index: u32) -> Option<u32> {
        let diff = index.checked_sub(self.base)?;
        (diff % self.stride == 0).then_some(diff / self.stride)
    }

    pub(super) fn insert(&mut self, record: R) -> Result<u64, R> {
        let local = match self.free.pop_front() {
            Some(i) => i,
            None if self.slots.len() < self.limit => {
                self.slots.push(Slot {
                    generation: 1,
                    record: None,
                });
                self.slots.len() as u32 - 1
            }
            None => return Err(record),
        };
        let slot = &mut self.slots[local as usize];
        slot.record = Some(record);
        Ok(handle_of(self.base + local * self.stride, slot.generation))
    }

    pub(super) fn get(&mut self, handle: u64) -> Result<&mut R, Premise> {
        let (index, generation) = parts(handle).ok_or(Premise::Unknown)?;
        let local = self.local_index(index).ok_or(Premise::Unknown)?;
        let slot = self.slots.get_mut(local as usize).ok_or(Premise::Unknown)?;
        if generation == 0 {
            return Err(Premise::Unknown);
        }
        if slot.generation != generation {
            return Err(Premise::Stale);
        }
        slot.record.as_mut().ok_or(Premise::Stale)
    }

    pub(super) fn remove(&mut self, handle: u64) -> Option<R> {
        self.get(handle).ok()?;
        let (index, _) = parts(handle)?;
        let local = self.local_index(index)?;
        let slot = &mut self.slots[local as usize];
        let record = slot.record.take();
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            self.free.push_back(local);
        }
        record
    }

    #[cfg(test)]
    pub(super) fn index(&self, index: u32) -> Option<(u16, bool)> {
        let local = self.local_index(index)?;
        self.slots.get(local as usize).map(|s| {
            (
                s.generation,
                s.record.is_none() && self.free.contains(&local),
            )
        })
    }

    #[cfg(test)]
    pub(super) fn records(&self) -> impl Iterator<Item = &R> {
        self.slots.iter().filter_map(|s| s.record.as_ref())
    }
}

#[cfg(test)]
const _: () = assert!(INDEX_BITS + GENERATION_BITS < 62);
