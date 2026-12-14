use super::*;
use crate::title_memory::physical::{Delta, PAGES, REGIONS};

const PER_BLOCK: usize = 64;

#[allow(dead_code)] // Wired in U34 Part 2.
struct StampLeaf<B: SlabBacking = &'static VkContext> {
    words: Block<B>,
    _chunks: Vec<Arc<Block<B>>>,
}

#[allow(dead_code)] // Wired in U34 Part 2.
pub(crate) struct Stamps<B: SlabBacking = &'static VkContext> {
    root: Block<B>,
    leaves: Vec<Option<Arc<StampLeaf<B>>>>,
    empty: Arc<Block<B>>,
    version: u64,
}

#[allow(dead_code)] // Wired in U34 Part 2.
impl<B: SlabBacking> Stamps<B> {
    pub(super) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn address(&self) -> u64 {
        self.root.address()
    }

    #[cfg(test)]
    pub(super) fn entry_for_test(&self, region: usize, page: usize) -> Option<(u64, [u64; 2])> {
        let leaf = self.leaves.get(region)?.as_ref()?;
        let root_off = self.root.offset() as usize + region * 8;
        let root_ptr = unsafe {
            let p = B::mapped_ptr(self.root.buffer()).add(root_off);
            u64::from_le_bytes(*(p as *const [u8; 8]))
        };
        assert_eq!(root_ptr, leaf.words.address());
        let word_off = leaf.words.offset() as usize + page * 8;
        let ptr = unsafe {
            let p = B::mapped_ptr(leaf.words.buffer()).add(word_off);
            u64::from_le_bytes(*(p as *const [u8; 8]))
        };
        if ptr == 0 {
            return None;
        }
        let chunk = leaf._chunks.iter().find(|c| {
            let base = c.address();
            ptr >= base && ptr + 16 <= base + (PER_BLOCK as u64) * 16
        })?;
        let off = chunk.offset() as usize + (ptr - chunk.address()) as usize;
        let pair = unsafe {
            let p = B::mapped_ptr(chunk.buffer()).add(off);
            [
                u64::from_le_bytes(*(p as *const [u8; 8])),
                u64::from_le_bytes(*(p.add(8) as *const [u8; 8])),
            ]
        };
        Some((ptr, pair))
    }
}

#[allow(dead_code)] // Wired in U34 Part 2.
pub(super) struct StampBook<B: SlabBacking = &'static VkContext> {
    serial: u64,
    chunks: HashMap<(u64, u64), Weak<Block<B>>>,
}

impl<B: SlabBacking> Default for StampBook<B> {
    fn default() -> Self {
        Self {
            serial: 0,
            chunks: HashMap::new(),
        }
    }
}

#[allow(dead_code)] // Wired in U34 Part 2.
impl<B: SlabBacking> StampBook<B> {
    pub(super) fn publish(
        &mut self,
        backing: B,
        arena: &mut Arena<B>,
        last: Option<&Arc<Stamps<B>>>,
        version: u64,
        delta: Delta,
    ) -> Result<Arc<Stamps<B>>, VkError> {
        if let Some(old) = last
            && old.version == version
        {
            return Ok(old.clone());
        }
        let empty = match last {
            Some(old) => old.empty.clone(),
            None => Arc::new(arena.put(backing, &[0u64; PAGES], 8)?),
        };
        let mut leaves = last.map_or_else(|| vec![None; REGIONS], |s| s.leaves.clone());
        if self.chunks.len() >= self.chunks.capacity() {
            self.chunks.retain(|_, b| b.strong_count() > 0);
        }
        for (i, region) in delta {
            let Some(region) = region else {
                leaves[i] = None;
                continue;
            };
            let mut words = vec![0u64; PAGES];
            let mut held = HashMap::new();
            for (&start, &(n, (pool, index))) in region.iter() {
                let mut j = 0;
                while j < n {
                    let page = index + j as u64;
                    let key = (pool, page / PER_BLOCK as u64);
                    let chunk = match self.chunks.get(&key).and_then(Weak::upgrade) {
                        Some(b) => b,
                        None => {
                            self.serial = self.serial.checked_add(PER_BLOCK as u64).unwrap();
                            let values: [[u64; 2]; PER_BLOCK] =
                                std::array::from_fn(|i| [0, self.serial + i as u64]);
                            let b = Arc::new(arena.put(backing, &values, 16)?);
                            self.chunks.insert(key, Arc::downgrade(&b));
                            b
                        }
                    };
                    let off = page as usize % PER_BLOCK;
                    let end = (n - j).min(PER_BLOCK - off);
                    let addr = chunk.address();
                    for k in 0..end {
                        words[start + j + k] = addr + 16 * (off + k) as u64;
                    }
                    j += end;
                    held.insert(key, chunk);
                }
            }
            leaves[i] = Some(Arc::new(StampLeaf {
                words: arena.put(backing, &words, 8)?,
                _chunks: held.into_values().collect(),
            }));
        }
        let rows: Vec<_> = leaves
            .iter()
            .map(|l| {
                l.as_ref()
                    .map_or_else(|| empty.address(), |l| l.words.address())
            })
            .collect();
        let root = arena.put(backing, &rows, 8)?;
        Ok(Arc::new(Stamps {
            root,
            leaves,
            empty,
            version,
        }))
    }
}
