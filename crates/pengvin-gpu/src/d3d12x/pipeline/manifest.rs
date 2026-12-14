use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use pengvin_probe::Mutex;

use crate::d3d12x::object_store::{self, ObjectStoreIdentity};

pub(crate) const FILE_NAME: &str = "warm-manifest-v2.bin";
pub(crate) const MAGIC: &[u8; 8] = b"PVWMAN02";
pub(crate) const VERSION: u32 = 2;
pub(crate) const HEADER_LEN: usize = 64;
pub(crate) const RECORD_LEN: usize = 64;
pub(crate) const SCOPE_LEN: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    On,
    Verify,
}

pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("PENGVIN_WARM_MANIFEST") {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" => Mode::Off,
            "verify" => Mode::Verify,
            _ => Mode::On,
        },
        Err(_) => Mode::On,
    })
}

/// Runtime-only knobs are exempt from the global identity: changing one
/// between runs must not invalidate every warmed entry. Exempt are
/// PENGVIN_WARM_MANIFEST itself, the prefixes PENGVIN_HITCH_, PENGVIN_LOG_,
/// PENGVIN_THIN_ and PENGVIN_DEFER_, and the exact Wave2 runtime knobs
/// PENGVIN_TEXTURES_AHEAD, PENGVIN_AHEAD_PLACES and PENGVIN_INDIRECT_CLAMP.
fn runtime_only_exempt(key: &str) -> bool {
    key == "PENGVIN_WARM_MANIFEST"
        || key == "PENGVIN_TEXTURES_AHEAD"
        || key == "PENGVIN_AHEAD_PLACES"
        || key == "PENGVIN_INDIRECT_CLAMP"
        || key.starts_with("PENGVIN_HITCH_")
        || key.starts_with("PENGVIN_LOG_")
        || key.starts_with("PENGVIN_THIN_")
        || key.starts_with("PENGVIN_DEFER_")
}

fn hash_env(h: &mut blake3::Hasher) {
    let mut vars: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| {
            let k = k.to_string_lossy().into_owned();
            k.starts_with("PENGVIN_")
                .then(|| (k, v.to_string_lossy().into_owned()))
        })
        .filter(|(k, _)| !runtime_only_exempt(k))
        .collect();
    vars.sort();
    for (k, v) in &vars {
        h.update(k.as_bytes());
        h.update(b"=");
        h.update(v.as_bytes());
        h.update(b"\n");
    }
    if let Some(flags) = std::env::var_os("CARGO_ENCODED_RUSTFLAGS") {
        h.update(b"CARGO_ENCODED_RUSTFLAGS=");
        h.update(flags.to_string_lossy().as_bytes());
        h.update(b"\n");
    }
}

fn exe_fingerprint() -> [u8; 32] {
    static FP: OnceLock<[u8; 32]> = OnceLock::new();
    *FP.get_or_init(|| {
        let mut h = blake3::Hasher::new();
        match std::env::current_exe() {
            Ok(path) => {
                h.update(path.to_string_lossy().as_bytes());
                if let Ok(meta) = std::fs::metadata(&path) {
                    h.update(&meta.len().to_le_bytes());
                }
                if let Ok(mut file) = std::fs::File::open(&path) {
                    let mut buf = vec![0u8; 1 << 20];
                    loop {
                        match file.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => { h.update(&buf[..n]); },
                            Err(_) => break,
                        }
                    }
                }
            }
            Err(_) => { h.update(b"no-exe"); },
        }
        *h.finalize().as_bytes()
    })
}

fn identity_digest(identity: Option<&ObjectStoreIdentity>) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"pengvin-warm-manifest-v2");
    if let Some(id) = identity {
        h.update(id.dir_name().as_bytes());
        h.update(&id.shader_binary_uuid);
        h.update(&id.shader_binary_version.to_le_bytes());
        h.update(&id.translator);
        h.update(&id.layout);
    }
    h.update(pengvin_shader::SOURCE_HASH.as_bytes());
    h.update(&exe_fingerprint());
    hash_env(&mut h);
    *h.finalize().as_bytes()
}

/// Global identity for callers that hold an ObjectStoreIdentity (driver
/// shader-binary cache UUID + version, translator and layout hashes).
/// This digest is written only into the file header (bytes 24..56); records
/// carry key+scope only, and scope_for mixes in neither the UUID nor the
/// version, so driver-cache identity is strictly a header property: a
/// different driver invalidates the whole manifest at load, never an entry.
/// Phase 1 create-time wiring uses default_identity instead; see there.
#[allow(dead_code)]
pub(crate) fn global_identity(identity: &ObjectStoreIdentity) -> [u8; 32] {
    identity_digest(Some(identity))
}

/// Phase 1 default identity: the attached backend's ObjectStoreIdentity
/// (shader-binary UUID + version + translator + layout hashes, the same
/// identity that shards the object store) mixed with the exe fingerprint,
/// sorted non-exempt PENGVIN_* env, SOURCE_HASH and
/// CARGO_ENCODED_RUSTFLAGS. Falls back to no-ObjectStoreIdentity only when
/// no backend is attached yet (initialized() peeks; it never forces backend
/// init from manifest code). Cached once: the backend attaches once per
/// process before any PSO creation reaches the manifest.
pub(crate) fn default_identity() -> [u8; 32] {
    static ID: OnceLock<[u8; 32]> = OnceLock::new();
    *ID.get_or_init(|| match crate::d3d12x::backend::initialized() {
        Some(backend) => identity_digest(Some(&backend.object_store_identity())),
        None => identity_digest(None),
    })
}

pub(crate) fn scope_for(kind: u8, key: &[u8; 32], extra: &[u8]) -> [u8; SCOPE_LEN] {
    let mut h = blake3::Hasher::new();
    h.update(b"pengvin-manifest-scope");
    h.update(&[kind]);
    h.update(key);
    h.update(extra);
    h.update(pengvin_shader::SOURCE_HASH.as_bytes());
    let mut out = [0u8; SCOPE_LEN];
    out.copy_from_slice(&h.finalize().as_bytes()[..SCOPE_LEN]);
    out
}

/// Beside the object store root (resolve_object_store_dir), not inside an
/// identity shard: the header carries the global identity itself.
pub(crate) fn manifest_path() -> PathBuf {
    object_store::warm_manifest_path()
}

static WARM_HITS: AtomicU64 = AtomicU64::new(0);
static WARM_MISSES: AtomicU64 = AtomicU64::new(0);
static WARM_SAVED: AtomicU64 = AtomicU64::new(0);
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn note_hit() {
    if mode() != Mode::Off {
        WARM_HITS.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn note_miss() {
    if mode() != Mode::Off {
        WARM_MISSES.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn stats_line() -> String {
    format!(
        "warm hits={} misses={} saves={}",
        WARM_HITS.load(Ordering::Relaxed),
        WARM_MISSES.load(Ordering::Relaxed),
        WARM_SAVED.load(Ordering::Relaxed),
    )
}

fn file_header(count: u64, identity: &[u8; 32]) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    h[16..24].copy_from_slice(&count.to_le_bytes());
    h[24..56].copy_from_slice(identity);
    h
}

pub(crate) struct Manifest {
    entries: HashMap<[u8; 32], [u8; SCOPE_LEN]>,
}

impl Manifest {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub(crate) fn load(path: &Path, identity: &[u8; 32]) -> Option<Self> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                tracing::debug!(path = %path.display(), %err, "warm manifest unreadable; starting empty");
                return None;
            }
        };
        if bytes.len() < HEADER_LEN {
            tracing::debug!(path = %path.display(), "warm manifest truncated header; ignoring");
            return None;
        }
        if &bytes[..8] != MAGIC {
            tracing::debug!(path = %path.display(), "warm manifest bad magic; ignoring");
            return None;
        }
        if bytes[8..12] != VERSION.to_le_bytes() {
            tracing::debug!(path = %path.display(), "warm manifest unknown version; ignoring");
            return None;
        }
        if bytes[12..16] != (HEADER_LEN as u32).to_le_bytes() {
            tracing::debug!(path = %path.display(), "warm manifest bad header length; ignoring");
            return None;
        }
        if bytes[24..56] != *identity {
            tracing::debug!(path = %path.display(), "warm manifest identity mismatch; ignoring");
            return None;
        }
        let stated = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
        let available = ((bytes.len() - HEADER_LEN) / RECORD_LEN) as u64;
        let count = stated.min(available) as usize;
        let mut entries = HashMap::with_capacity(count);
        for i in 0..count {
            let at = HEADER_LEN + i * RECORD_LEN;
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes[at..at + 32]);
            let mut scope = [0u8; SCOPE_LEN];
            scope.copy_from_slice(&bytes[at + 32..at + 32 + SCOPE_LEN]);
            entries.insert(key, scope);
        }
        Some(Self { entries })
    }

    pub(crate) fn contains(&self, key: &[u8; 32], scope: &[u8; SCOPE_LEN]) -> bool {
        self.entries.get(key) == Some(scope)
    }

    pub(crate) fn record(&mut self, key: &[u8; 32], scope: &[u8; SCOPE_LEN]) {
        self.entries.insert(*key, *scope);
    }

    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn save(&self, path: &Path, identity: &[u8; 32]) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(FILE_NAME);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!("{file_name}.tmp-{seq}-{}", std::process::id()));
        let mut keys: Vec<[u8; 32]> = self.entries.keys().copied().collect();
        keys.sort();
        let header = file_header(keys.len() as u64, identity);
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp_path)?;
            f.write_all(&header)?;
            for key in &keys {
                let mut rec = [0u8; RECORD_LEN];
                rec[..32].copy_from_slice(key);
                if let Some(scope) = self.entries.get(key) {
                    rec[32..32 + SCOPE_LEN].copy_from_slice(scope);
                }
                f.write_all(&rec)?;
            }
            f.sync_data()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
        WARM_SAVED.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct ManifestStore {
    manifest: Manifest,
    identity: [u8; 32],
    dirty_since_save: usize,
}

fn default_store() -> &'static Mutex<ManifestStore> {
    static STORE: OnceLock<Mutex<ManifestStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        let identity = default_identity();
        let path = manifest_path();
        let manifest = Manifest::load(&path, &identity).unwrap_or_else(Manifest::new);
        Mutex::new(ManifestStore {
            manifest,
            identity,
            dirty_since_save: 0,
        })
    })
}

pub(crate) fn contains_default(key: &[u8; 32], scope: &[u8; SCOPE_LEN]) -> bool {
    if mode() == Mode::Off {
        return false;
    }
    let store = default_store().lock().unwrap_or_else(|e| e.into_inner());
    store.manifest.contains(key, scope)
}

pub(crate) fn record_default(key: &[u8; 32], scope: &[u8; SCOPE_LEN]) {
    if mode() == Mode::Off {
        return;
    }
    let mut store = default_store().lock().unwrap_or_else(|e| e.into_inner());
    if store.manifest.contains(key, scope) {
        return;
    }
    store.manifest.record(key, scope);
    store.dirty_since_save += 1;
    if store.dirty_since_save >= 32 {
        store.dirty_since_save = 0;
        let path = manifest_path();
        let identity = store.identity;
        if let Err(err) = store.manifest.save(&path, &identity) {
            tracing::debug!(path = %path.display(), %err, "warm manifest save failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_is_stable_and_scoped() {
        let key = [3u8; 32];
        let a = scope_for(3, &key, &[]);
        assert_eq!(a, scope_for(3, &key, &[]));
        assert_ne!(a, scope_for(4, &key, &[]));
        assert_ne!(a, scope_for(3, &key, b"extra"));
        let other = [4u8; 32];
        assert_ne!(a, scope_for(3, &other, &[]));
    }

    #[test]
    fn runtime_only_exemptions() {
        assert!(runtime_only_exempt("PENGVIN_WARM_MANIFEST"));
        assert!(runtime_only_exempt("PENGVIN_HITCH_X"));
        assert!(runtime_only_exempt("PENGVIN_LOG_X"));
        assert!(runtime_only_exempt("PENGVIN_THIN_X"));
        assert!(runtime_only_exempt("PENGVIN_DEFER_X"));
        assert!(runtime_only_exempt("PENGVIN_TEXTURES_AHEAD"));
        assert!(runtime_only_exempt("PENGVIN_AHEAD_PLACES"));
        assert!(runtime_only_exempt("PENGVIN_INDIRECT_CLAMP"));
        assert!(!runtime_only_exempt("PENGVIN_SOMETHING_ELSE"));
    }

    #[test]
    fn save_load_roundtrip() {
        use std::io::Write as _;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "pengvin-warm-manifest-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let identity = global_identity(&ObjectStoreIdentity::of([7u8; 16], 3, b"test-layout"));
        let path = dir.join("sub").join(FILE_NAME);
        let k1 = [1u8; 32];
        let k2 = [2u8; 32];
        let mut m = Manifest::new();
        m.record(&k2, &[9u8; SCOPE_LEN]);
        m.record(&k1, &[8u8; SCOPE_LEN]);
        m.save(&path, &identity).expect("save");
        let loaded = Manifest::load(&path, &identity).expect("load");
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains(&k1, &[8u8; SCOPE_LEN]));
        assert!(loaded.contains(&k2, &[9u8; SCOPE_LEN]));
        assert!(!loaded.contains(&k1, &[9u8; SCOPE_LEN]));
        assert!(Manifest::load(&path, &[0u8; 32]).is_none());
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append");
        f.write_all(&[0xffu8; 10]).expect("torn tail");
        drop(f);
        let loaded = Manifest::load(&path, &identity).expect("load torn tail");
        assert_eq!(loaded.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
