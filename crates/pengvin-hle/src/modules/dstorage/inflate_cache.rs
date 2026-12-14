//! Short-lived working set for ordinary zlib requests. Changing the camera can
//! repeatedly request the same compressed blocks, even when the file data is
//! already in the OS cache. BCPack uses its own tables/store path instead.
//!
//! Adapted from upstream `dstorage/inflate_cache.rs` with this tree's
//! semantics: only a completely decoded record (`n == destination size`) is
//! cached or served, and a miss that fails to read or decode falls through
//! to `execute_into`'s own path — there is no upstream replay/archive-retry,
//! because `land` here discards staging on error before anything is told,
//! so no partial write needs preserving. A hit skips the file read and the
//! inflate; the copy into the destination is the caller's `into_target`.
use super::{
    File, HRESULT, Instance, MEMORY_SOURCE, Request, Target, ZLIB, inflate, into_target, read_into,
    total_ram_gib,
};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;
const MAX_ENTRIES: usize = 4096;
const MAX_RECORD_BYTES: usize = 4 * MIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    File {
        generation: u64,
        offset: u64,
        bytes: u32,
    },
    Memory([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    source: Source,
    size: u32,
}

#[derive(Default)]
struct Shard {
    used: usize,
    order: VecDeque<Key>,
    data: HashMap<Key, (Arc<Vec<u8>>, bool)>,
}

impl Shard {
    fn get(&mut self, key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(value.clone())
    }

    // Second chance for frequently zoomed assets. A scan of unrelated world
    // data should evict cold entries first. One order entry per live key.
    fn insert(&mut self, key: Key, value: Arc<Vec<u8>>, budget: usize) {
        let cost = value.capacity();
        if cost > budget || self.data.contains_key(&key) {
            return;
        }
        while self.used + cost > budget || self.order.len() >= MAX_ENTRIES {
            let Some(old) = self.order.pop_front() else {
                return;
            };
            if let Some((_, referenced)) = self.data.get_mut(&old)
                && std::mem::take(referenced)
            {
                self.order.push_back(old);
                continue;
            }
            if let Some((old, _)) = self.data.remove(&old) {
                self.used -= old.capacity();
            }
        }
        self.order.push_back(key);
        self.used += cost;
        self.data.insert(key, (value, false));
    }
}

fn budget_mb(ram: Option<u64>) -> usize {
    match ram {
        Some(48..) => 768,
        Some(24..) => 512,
        Some(15..) => 192,
        _ => 0,
    }
}

fn budget() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("PENGVIN_INFLATE_CACHE_MB")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or_else(|| budget_mb(total_ram_gib()))
            .min(2048);
        tracing::info!(mb, "dstorage: decoded zlib working set");
        mb * MIB / SHARDS
    })
}

fn shard(key: &Key) -> &'static Mutex<Shard> {
    static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Mutex::default()));
    let seed = match key.source {
        Source::File {
            generation, offset, ..
        } => offset ^ generation.wrapping_mul(0x9e3779b97f4a7c15),
        Source::Memory(bytes) => u64::from_le_bytes(bytes[..8].try_into().unwrap()),
    };
    &shards[(seed.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize]
}

fn count(hit: bool, size: usize, memory: bool) {
    static REPORT: OnceLock<bool> = OnceLock::new();
    if !*REPORT.get_or_init(|| std::env::var("PENGVIN_INFLATE_CACHE_STATS").as_deref() == Ok("1")) {
        return;
    }
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    if hit {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
    }
    if memory {
        MEMORY.fetch_add(1, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests % 1024 == 0 {
        tracing::info!(
            requests,
            memory = MEMORY.load(Relaxed),
            hits = HITS.load(Relaxed),
            reused_mb = BYTES.load(Relaxed) >> 20,
            "dstorage: zlib reuse"
        );
    }
}

/// File reads are stable for the life of the open (read-only handle, one
/// descriptor shared by every worker). A new open always receives a fresh
/// generation, even at the same path and object address. Memory sources can
/// be overwritten between reads, so they key on their content hash.
///
/// `Some(Ok(..))` means the request was served (hit, or a miss decoded and
/// cached here); `None` means not eligible, cache off, or the miss could not
/// be read/decoded in full — the caller falls through to its own path, which
/// reports the failure exactly as it did before this cache existed.
pub(super) fn serve(request: &Request, target: Target, size: usize) -> Option<Result<(), HRESULT>> {
    let limit = budget();
    if limit == 0 {
        return None;
    }
    if request.options != ZLIB && request.options != (ZLIB | MEMORY_SOURCE) {
        return None;
    }
    if !(4096..=MAX_RECORD_BYTES).contains(&size)
        || size > limit
        || request.source_size == 0
        || request.source.is_null()
    {
        return None;
    }
    let memory = request.options & MEMORY_SOURCE != 0;
    let source = if memory {
        // SAFETY: request validation and lifetime are the same as `read_source`'s.
        let bytes = unsafe {
            std::slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize)
        };
        Source::Memory(*blake3::hash(bytes).as_bytes())
    } else {
        // SAFETY: the queued job holds a reference on this file until the
        // request completes (`FileRef` in the worker's `Job`).
        let file = unsafe { &*request.source.cast::<Instance<File>>() };
        Source::File {
            generation: file.state.generation,
            offset: request.offset,
            bytes: request.source_size,
        }
    };
    let key = Key {
        source,
        size: size as u32,
    };
    let bucket = shard(&key);
    let hit = bucket.lock().unwrap_or_else(|e| e.into_inner()).get(&key);
    count(hit.is_some(), size, memory);
    let entry = match hit {
        Some(data) => data,
        None => {
            // No lock held during reading, decoding or copying to the title.
            // Cache only successful, complete decodes: a short stream is
            // failed by the caller's own path, never remembered truncated.
            let mut compressed = vec![0; request.source_size as usize];
            read_into(request, &mut compressed).ok()?;
            let mut data = vec![0; size];
            let n = inflate(&compressed, &mut data).ok()?;
            if n != size {
                return None;
            }
            let decoded = Arc::new(data);
            bucket
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, decoded.clone(), limit);
            decoded
        }
    };
    Some(into_target(request, target, size, |out| {
        out.copy_from_slice(&entry);
        Ok(entry.len())
    }))
}
