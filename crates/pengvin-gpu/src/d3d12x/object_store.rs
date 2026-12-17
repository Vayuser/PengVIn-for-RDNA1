use std::fs::File;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const FILE_MAGIC: &[u8; 8] = b"PVSHOBJ\0";
const FORMAT_VERSION: u32 = 1;
const CHECKSUM_LEN: usize = 16;
/// magic + format version + payload length + first bytes of blake3(payload)
const HEADER_LEN: usize = 8 + 4 + 8 + CHECKSUM_LEN;
const ENTRY_EXT: &str = "sobj";
const LOAD_SLOW_US: u64 = 2_000;

struct ObjectIoStats {
    disk_reads: AtomicU64,
    disk_us: AtomicU64,
    disk_max_us: AtomicU64,
    disk_slow_2ms: AtomicU64,
    title_reads: AtomicU64,
    title_us: AtomicU64,
    title_max_us: AtomicU64,
    title_slow_2ms: AtomicU64,
    preload_hits: AtomicU64,
}

static OBJECT_IO: ObjectIoStats = ObjectIoStats::new();

impl ObjectIoStats {
    const fn new() -> Self {
        Self {
            disk_reads: AtomicU64::new(0),
            disk_us: AtomicU64::new(0),
            disk_max_us: AtomicU64::new(0),
            disk_slow_2ms: AtomicU64::new(0),
            title_reads: AtomicU64::new(0),
            title_us: AtomicU64::new(0),
            title_max_us: AtomicU64::new(0),
            title_slow_2ms: AtomicU64::new(0),
            preload_hits: AtomicU64::new(0),
        }
    }

    fn note_disk(&self, title: bool, took_us: u64) {
        self.disk_reads.fetch_add(1, Ordering::Relaxed);
        self.disk_us.fetch_add(took_us, Ordering::Relaxed);
        self.disk_max_us.fetch_max(took_us, Ordering::Relaxed);
        if took_us >= LOAD_SLOW_US {
            self.disk_slow_2ms.fetch_add(1, Ordering::Relaxed);
        }
        if title {
            self.title_reads.fetch_add(1, Ordering::Relaxed);
            self.title_us.fetch_add(took_us, Ordering::Relaxed);
            self.title_max_us.fetch_max(took_us, Ordering::Relaxed);
            if took_us >= LOAD_SLOW_US {
                self.title_slow_2ms.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn note_preload_hit(&self) {
        self.preload_hits.fetch_add(1, Ordering::Relaxed);
    }

    fn any(&self) -> bool {
        self.disk_reads.load(Ordering::Relaxed) > 0 || self.preload_hits.load(Ordering::Relaxed) > 0
    }

    fn line(&self) -> String {
        format!(
            "obj_disk_reads={} obj_disk_us={} obj_disk_max_us={} obj_disk_slow_2ms={} \
             obj_title_reads={} obj_title_us={} obj_title_max_us={} obj_title_slow_2ms={} \
             obj_preload_hits={}",
            self.disk_reads.load(Ordering::Relaxed),
            self.disk_us.load(Ordering::Relaxed),
            self.disk_max_us.load(Ordering::Relaxed),
            self.disk_slow_2ms.load(Ordering::Relaxed),
            self.title_reads.load(Ordering::Relaxed),
            self.title_us.load(Ordering::Relaxed),
            self.title_max_us.load(Ordering::Relaxed),
            self.title_slow_2ms.load(Ordering::Relaxed),
            self.preload_hits.load(Ordering::Relaxed),
        )
    }
}

pub(crate) fn io_stats() -> Option<String> {
    OBJECT_IO.any().then(|| OBJECT_IO.line())
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

static SET_ASIDE: AtomicBool = AtomicBool::new(false);
static KEEPING_STOPPED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ObjectStoreIdentity {
    // A single RADV build can report the same shader binary UUID on incompatible GPUs.
    pub device: (u32, u32),
    pub shader_binary_uuid: [u8; 16],
    pub shader_binary_version: u32,
    pub translator: [u8; 32],
    pub layout: [u8; 32],
}

impl ObjectStoreIdentity {
    pub(crate) fn of(
        device: (u32, u32),
        shader_binary_uuid: [u8; 16],
        shader_binary_version: u32,
        layout: &[u8],
    ) -> Self {
        Self {
            device,
            shader_binary_uuid,
            shader_binary_version,
            translator: *blake3::hash(pengvin_shader::SOURCE_HASH.as_bytes()).as_bytes(),
            layout: *blake3::hash(layout).as_bytes(),
        }
    }

    fn hash_device(&self, h: &mut blake3::Hasher) {
        let (vendor, device) = self.device;
        h.update(&vendor.to_le_bytes());
        h.update(&device.to_le_bytes());
        h.update(&self.shader_binary_uuid);
        h.update(&self.shader_binary_version.to_le_bytes());
    }

    pub(crate) fn dir_name(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(b"pengvin-shader-objects-v2");
        self.hash_device(&mut h);
        h.update(&self.translator);
        h.update(&self.layout);
        let digest = h.finalize();
        let hex: String = digest.as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("v2-{hex}")
    }

    pub(crate) fn spirv_dir_name(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(b"pengvin-shader-objects-spirv-v1");
        self.hash_device(&mut h);
        h.update(&self.layout);
        let digest = h.finalize();
        let hex: String = digest.as_bytes()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("spirv-v1-{hex}")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ObjectStoreStats {
    pub loads: u64,
    pub hits: u64,
    pub delta_hits: u64,
    pub misses: u64,
    pub corrupt: u64,
    pub bytes_loaded: u64,
    pub saves: u64,
    pub bytes_saved: u64,
}

impl ObjectStoreStats {
    pub(crate) fn summary(&self) -> String {
        if self.delta_hits == 0 {
            format!(
                "shader objects: {} loads ({} hits, {} misses, {} corrupt, {} bytes), {} saves ({} bytes)",
                self.loads,
                self.hits,
                self.misses,
                self.corrupt,
                self.bytes_loaded,
                self.saves,
                self.bytes_saved
            )
        } else {
            format!(
                "shader objects: {} loads ({} hits, {} misses, of which {} delta, {} corrupt, {} bytes), {} saves ({} bytes)",
                self.loads,
                self.hits,
                self.misses,
                self.delta_hits,
                self.corrupt,
                self.bytes_loaded,
                self.saves,
                self.bytes_saved
            )
        }
    }
}

use pengvin_core::bench_stats::ShaderObjectCache;

static CACHE_OPENED: std::sync::OnceLock<fn(ShaderObjectCache)> = std::sync::OnceLock::new();

pub(super) fn on_cache_opened(report: fn(ShaderObjectCache)) {
    let _ = CACHE_OPENED.set(report);
}

fn report_cache_opened(root: &Path, listed: impl FnOnce() -> usize) {
    if let Some(report) = CACHE_OPENED.get()
        && let Some(cache) = cache_observation(root, listed())
    {
        report(cache);
    }
}

fn cache_observation(root: &Path, listed: usize) -> Option<ShaderObjectCache> {
    Some(ShaderObjectCache {
        key: root.file_name()?.to_str()?.to_owned(),
        listed,
    })
}

pub(crate) struct ObjectStore {
    root: PathBuf,
    spirv_root: PathBuf,
    merged_root: PathBuf,
    leases: [Option<File>; 3],
    hits: AtomicU64,
    delta_hits: AtomicU64,
    misses: AtomicU64,
    corrupt: AtomicU64,
    bytes_loaded: AtomicU64,
    saves: AtomicU64,
    bytes_saved: AtomicU64,
}

impl ObjectStore {
    pub(crate) fn open(base_dir: PathBuf, identity: ObjectStoreIdentity) -> Self {
        let root = base_dir.join(identity.dir_name());
        let spirv_root = base_dir.join(identity.spirv_dir_name());
        let merged_root = base_dir.join(format!("{}-merged", identity.dir_name()));
        let leases = [&root, &spirv_root, &merged_root].map(|dir| match hold_directory(dir) {
            Ok(file) => Some(file),
            Err(err) => {
                tracing::warn!(%err, path = %dir.display(), "could not protect shader cache from pruning");
                None
            }
        });
        if preload::on() {
            preload::start(&root);
        } else {
            report_cache_opened(&root, || preload::listed_count(&root));
        }
        Self {
            root,
            spirv_root,
            merged_root,
            leases,
            hits: AtomicU64::new(0),
            delta_hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            corrupt: AtomicU64::new(0),
            bytes_loaded: AtomicU64::new(0),
            saves: AtomicU64::new(0),
            bytes_saved: AtomicU64::new(0),
        }
    }

    /// Removes, on a thread of its own, the directories other identities left beside this store's.
    pub(crate) fn prune_other_identities(&self) {
        if self.leases.iter().any(Option::is_none) {
            return;
        }
        let Some(base) = self.root.parent().map(Path::to_path_buf) else {
            return;
        };
        let open = self.dir_names();
        let pruned = std::thread::Builder::new()
            .name("shader-objects-prune".into())
            .spawn(move || prune_other_identities(&base, &open));
        if let Err(err) = pruned {
            tracing::warn!(%err, "shader objects of other identities left on disk");
        }
    }

    /// The names of this store's own directories under the store base.
    fn dir_names(&self) -> Vec<String> {
        [&self.root, &self.spirv_root, &self.merged_root]
            .iter()
            .filter_map(|dir| dir.file_name()?.to_str().map(str::to_owned))
            .collect()
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn cache_observation(&self) -> Option<ShaderObjectCache> {
        cache_observation(&self.root, preload::listed_count(&self.root))
    }

    fn entry_path_in(dir: &Path, key: &[u8; 32]) -> PathBuf {
        let hex = hex_32(key);
        dir.join(&hex[..2]).join(format!("{hex}.{ENTRY_EXT}"))
    }

    fn entry_path(&self, key: &[u8; 32]) -> PathBuf {
        Self::entry_path_in(&self.root, key)
    }

    pub(crate) fn load_spirv(&self, spirv_key: &[u8; 32]) -> Option<Vec<u8>> {
        if SET_ASIDE.load(Ordering::Relaxed) {
            return None;
        }
        let path = Self::entry_path_in(&self.spirv_root, spirv_key);
        let start = pengvin_probe::ON.then(std::time::Instant::now);
        let mut raw = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                self.corrupt.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(path = %path.display(), %err, "failed to read spirv-keyed shader object entry");
                return None;
            }
        };
        let checked = check_entry(&raw);
        if let Some(start) = start {
            OBJECT_IO.note_disk(!super::compiler::on_worker(), start.elapsed().as_micros() as u64);
        }
        if let Err(why) = checked {
            self.corrupt.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(path = %path.display(), %why, "ignoring corrupt spirv-keyed shader object entry");
            return None;
        }
        raw.drain(..HEADER_LEN);
        self.bytes_loaded
            .fetch_add(raw.len() as u64, Ordering::Relaxed);
        Some(raw)
    }

    pub(crate) fn record_delta_hit(&self) {
        self.delta_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn contains_spirv(&self, spirv_key: &[u8; 32]) -> bool {
        !SET_ASIDE.load(Ordering::Relaxed) && Self::entry_path_in(&self.spirv_root, spirv_key).is_file()
    }

    pub(crate) fn save_spirv(&self, spirv_key: &[u8; 32], binary: &[u8]) -> std::io::Result<usize> {
        self.save_in(&self.spirv_root, spirv_key, binary)
    }

    /// Records that the object `key` is the merged object of translation `merged` run as
    /// program `variant` ([`pengvin_shader::merge`]).
    pub(crate) fn save_merged(&self, key: &[u8; 32], merged: &[u8; 32], variant: u32) -> std::io::Result<usize> {
        let mut record = merged.to_vec();
        record.extend_from_slice(&variant.to_le_bytes());
        self.save_in(&self.merged_root, key, &record)
    }

    /// The merged translation and the variant the object `key` runs as, when one was recorded.
    pub(crate) fn load_merged(&self, key: &[u8; 32]) -> Option<([u8; 32], u32)> {
        if SET_ASIDE.load(Ordering::Relaxed) {
            return None;
        }
        let raw = std::fs::read(Self::entry_path_in(&self.merged_root, key)).ok()?;
        check_entry(&raw).ok()?;
        let record = raw.get(HEADER_LEN..).filter(|r| r.len() == 36)?;
        let merged: [u8; 32] = record[..32].try_into().ok()?;
        let variant = u32::from_le_bytes(record[32..].try_into().ok()?);
        (variant < pengvin_shader::merge::MAX_PROGRAMS as u32).then_some((merged, variant))
    }

    pub(crate) fn load(&self, key: &[u8; 32]) -> Option<Vec<u8>> {
        if SET_ASIDE.load(Ordering::Relaxed) {
            return None;
        }
        if preload::on() {
            preload::start(&self.root);
            preload::used(key);
            if let Some(binary) = preload::take(key) {
                if pengvin_probe::ON {
                    OBJECT_IO.note_preload_hit();
                }
                self.hits.fetch_add(1, Ordering::Relaxed);
                self.bytes_loaded.fetch_add(binary.len() as u64, Ordering::Relaxed);
                return Some(binary);
            }
        }
        let path = self.entry_path(key);
        let start = pengvin_probe::ON.then(std::time::Instant::now);
        let mut raw = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            Err(err) => {
                self.corrupt.fetch_add(1, Ordering::Relaxed);
                self.misses.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(path = %path.display(), %err, "failed to read shader object entry");
                return None;
            }
        };
        let checked = check_entry(&raw);
        if let Some(start) = start {
            OBJECT_IO.note_disk(!super::compiler::on_worker(), start.elapsed().as_micros() as u64);
        }
        if let Err(why) = checked {
            self.corrupt.fetch_add(1, Ordering::Relaxed);
            self.misses.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(path = %path.display(), %why, "ignoring corrupt shader object entry");
            return None;
        }
        raw.drain(..HEADER_LEN);
        self.hits.fetch_add(1, Ordering::Relaxed);
        self.bytes_loaded
            .fetch_add(raw.len() as u64, Ordering::Relaxed);
        Some(raw)
    }

    pub(crate) fn contains(&self, key: &[u8; 32]) -> bool {
        !SET_ASIDE.load(Ordering::Relaxed) && self.entry_path(key).is_file()
    }

    pub(crate) fn keeps() -> bool {
        !SET_ASIDE.load(Ordering::Relaxed) && !KEEPING_STOPPED.load(Ordering::Relaxed)
    }

    pub(crate) fn save(&self, key: &[u8; 32], binary: &[u8]) -> std::io::Result<usize> {
        self.save_in(&self.root, key, binary)
    }

    fn save_in(&self, dir: &Path, key: &[u8; 32], binary: &[u8]) -> std::io::Result<usize> {
        if SET_ASIDE.load(Ordering::Relaxed) || KEEPING_STOPPED.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "the shader object store is not kept in this run",
            ));
        }
        if binary.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "empty shader object binary",
            ));
        }
        let final_path = Self::entry_path_in(dir, key);
        let parent = final_path
            .parent()
            .expect("entry path always has shard parent");
        std::fs::create_dir_all(parent)?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(
            "{}.{}.{seq}.tmp",
            hex_32(key),
            std::process::id()
        ));
        let header = entry_header(binary);
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp_path)?;
            f.write_all(&header)?;
            f.write_all(binary)?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&tmp_path, &final_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
        let written = HEADER_LEN + binary.len();
        self.saves.fetch_add(1, Ordering::Relaxed);
        self.bytes_saved.fetch_add(written as u64, Ordering::Relaxed);
        Ok(written)
    }

    pub(crate) fn entry_count(&self) -> usize {
        let Ok(shards) = std::fs::read_dir(&self.root) else {
            return 0;
        };
        shards
            .flatten()
            .filter_map(|shard| std::fs::read_dir(shard.path()).ok())
            .flat_map(|entries| entries.flatten())
            .filter(|entry| {
                Path::new(&entry.file_name())
                    .extension()
                    .is_some_and(|ext| ext == ENTRY_EXT)
            })
            .count()
    }

    pub(crate) fn stats(&self) -> ObjectStoreStats {
        let hits = self.hits.load(Ordering::Relaxed);
        let misses = self.misses.load(Ordering::Relaxed);
        ObjectStoreStats {
            loads: hits + misses,
            hits,
            delta_hits: self.delta_hits.load(Ordering::Relaxed),
            misses,
            corrupt: self.corrupt.load(Ordering::Relaxed),
            bytes_loaded: self.bytes_loaded.load(Ordering::Relaxed),
            saves: self.saves.load(Ordering::Relaxed),
            bytes_saved: self.bytes_saved.load(Ordering::Relaxed),
        }
    }
}

fn entry_header(payload: &[u8]) -> [u8; HEADER_LEN] {
    let mut header = [0u8; HEADER_LEN];
    header[..8].copy_from_slice(FILE_MAGIC);
    header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    header[12..20].copy_from_slice(&(payload.len() as u64).to_le_bytes());
    header[20..].copy_from_slice(&blake3::hash(payload).as_bytes()[..CHECKSUM_LEN]);
    header
}

fn check_entry(raw: &[u8]) -> Result<(), &'static str> {
    if raw.len() < HEADER_LEN {
        return Err("truncated header");
    }
    if &raw[..8] != FILE_MAGIC {
        return Err("bad magic");
    }
    if raw[8..12] != FORMAT_VERSION.to_le_bytes() {
        return Err("unknown format version");
    }
    let payload = &raw[HEADER_LEN..];
    let stated = u64::from_le_bytes(raw[12..20].try_into().unwrap());
    if stated == 0 {
        return Err("empty payload");
    }
    if stated != payload.len() as u64 {
        return Err("payload length mismatch");
    }
    if blake3::hash(payload).as_bytes()[..CHECKSUM_LEN] != raw[20..HEADER_LEN] {
        return Err("checksum mismatch");
    }
    Ok(())
}

fn hold_directory(path: &Path) -> std::io::Result<File> {
    loop {
        std::fs::create_dir_all(path)?;
        let file = match File::open(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            result => result?,
        };
        file.lock_shared()?;
        if file.metadata()?.nlink() != 0 {
            return Ok(file);
        }
    }
}

fn idle_directory(dir: &Path) -> Option<File> {
    let file = File::open(dir).ok()?;
    file.try_lock().ok()?;
    (file.metadata().ok()?.nlink() != 0).then_some(file)
}

/// The directory name prefixes of each store layout, with how many identities other than the open one keep their
/// directories on disk. Two installed versions, or two cards in one machine, alternate identities, so the most
/// recently used other one of each kind is kept; `v1-` is a layout no build reads any more.
const IDENTITY_KINDS: [(&str, usize); 3] = [("v2-", 1), ("spirv-v1-", 1), ("v1-", 0)];

/// A `v2-<hex>` store keeps its merged records beside it in `v2-<hex>-merged`: the two are one identity.
const MERGED_SUFFIX: &str = "-merged";

/// Removes the directories of other identities under `base`, past the most recently used few of each kind, after
/// marking the open ones used. Every update that changes the translator or RADV starts new ones, at ~0.7 GB each.
fn prune_other_identities(base: &Path, open: &[String]) {
    let identity = |name: &str| name.strip_suffix(MERGED_SUFFIX).unwrap_or(name).to_owned();
    let now = std::time::SystemTime::now();
    for name in open {
        let _ = std::fs::File::open(base.join(name)).and_then(|dir| dir.set_modified(now));
    }
    let open: Vec<String> = open.iter().map(|name| identity(name)).collect();
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    // Each other identity with its kind, its most recent use over its directories, and the directories.
    let mut others: Vec<(String, usize, std::time::SystemTime, Vec<PathBuf>)> = Vec::new();
    for entry in entries.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())) {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let id = identity(&name);
        let Some(kind) = IDENTITY_KINDS.iter().position(|(prefix, _)| {
            id.strip_prefix(prefix).is_some_and(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        }) else {
            continue;
        };
        if open.contains(&id) || (id != name && !id.starts_with("v2-")) {
            continue;
        }
        let Ok(used) = entry.metadata().and_then(|meta| meta.modified()) else {
            return;
        };
        match others.iter_mut().find(|other| other.0 == id) {
            Some(other) => {
                other.2 = other.2.max(used);
                other.3.push(entry.path());
            }
            None => others.push((id, kind, used, vec![entry.path()])),
        }
    }
    others.sort_by(|a, b| b.2.cmp(&a.2));
    for (kind, (_, kept)) in IDENTITY_KINDS.iter().enumerate() {
        for (_, _, _, dirs) in others.iter().filter(|other| other.1 == kind).skip(*kept) {
            let Some(_leases) = dirs.iter().map(|dir| idle_directory(dir)).collect::<Option<Vec<_>>>() else {
                continue;
            };
            for dir in dirs {
                match std::fs::remove_dir_all(dir) {
                    Ok(()) => tracing::info!(dir = %dir.display(), "shader objects of another identity removed"),
                    Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                        tracing::warn!(%err, dir = %dir.display(), "shader objects of another identity not removed");
                    }
                    Err(_) => {}
                }
            }
        }
    }
}

pub(crate) fn resolve_object_store_dir() -> PathBuf {
    objects_in(&crate::settings::settings().cache)
}

pub(super) fn objects_in(cache: &Path) -> PathBuf {
    cache.join("shader-objects")
}

/// Warm Manifest v2 lives beside the identity-sharded object store root, never
/// inside a single identity shard (its own header carries the global identity).
pub(crate) fn warm_manifest_path() -> PathBuf {
    resolve_object_store_dir().join(super::pipeline::manifest::FILE_NAME)
}

pub(crate) fn shaders_dir() -> PathBuf {
    shaders_in(&crate::settings::settings().cache)
}

pub(crate) fn shaders_in(cache: &Path) -> PathBuf {
    cache.join("shaders")
}

pub(crate) fn forget() -> bool {
    forget_in(&resolve_object_store_dir())
}

fn forget_in(dir: &Path) -> bool {
    match std::fs::remove_dir_all(dir) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!(%err, "shader objects not forgotten on disk");
            false
        }
        _ => true,
    }
}

pub(crate) fn forget_here() {
    SET_ASIDE.store(true, Ordering::Relaxed);
}

/// Writes no binary to the store from now on: a program may read a literal sampler slot that is
/// not kept past this run.
pub(crate) fn stop_keeping() {
    tracing::warn!("shader objects no longer kept");
    KEEPING_STOPPED.store(true, Ordering::Relaxed);
}

fn hex_32(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

mod preload {
    use std::collections::{HashMap, HashSet};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::sync::OnceLock;
    use pengvin_probe::Mutex;

    const CAP: u64 = 256 << 20;
    const MAX_KEYS: usize = 16_384;
    const FILE: &str = "used.keys";

    #[derive(Default)]
    struct UsedKeys {
        seen: HashSet<[u8; 32]>,
        order: Vec<[u8; 32]>,
    }

    impl UsedKeys {
        fn record(&mut self, key: [u8; 32]) {
            if self.seen.insert(key) {
                self.order.push(key);
            }
        }

        fn contains(&self, key: &[u8; 32]) -> bool {
            self.seen.contains(key)
        }
    }

    // Lock order: KEPT before USED (USED is a leaf lock).
    static KEPT: Mutex<Option<HashMap<[u8; 32], Vec<u8>>>> = Mutex::new(None);
    static USED: OnceLock<Mutex<UsedKeys>> = OnceLock::new();
    static STARTED: OnceLock<()> = OnceLock::new();

    fn used_keys() -> &'static Mutex<UsedKeys> {
        USED.get_or_init(|| Mutex::new(UsedKeys::default()))
    }

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n == "pengvin")).unwrap_or(false)
        })
    }

    pub(super) fn used(key: &[u8; 32]) {
        used_keys().lock().unwrap_or_else(|e| e.into_inner()).record(*key);
    }

    fn is_used(key: &[u8; 32]) -> bool {
        used_keys().lock().unwrap_or_else(|e| e.into_inner()).contains(key)
    }

    pub(super) fn take(key: &[u8; 32]) -> Option<Vec<u8>> {
        KEPT.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|k| k.remove(key))
    }

    pub(super) fn start(root: &Path) {
        if STARTED.set(()).is_err() {
            return;
        }
        let worker_root = root.to_path_buf();
        if let Err(why) = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "pengvin-objects-preload", 0, move || run(worker_root)) {
            tracing::warn!(%why, "shader objects: no thread to preload with");
            super::report_cache_opened(root, || listed_count(root));
        }
    }

    fn keys_of(bytes: &[u8]) -> Vec<[u8; 32]> {
        bytes.as_chunks::<32>().0.to_vec()
    }

    fn dedup_and_cap_slice(raw: &[[u8; 32]], max_keys: usize) -> Vec<[u8; 32]> {
        if max_keys == 0 {
            return Vec::new();
        }
        let mut seen = HashSet::with_capacity(raw.len().min(max_keys));
        let mut unique = Vec::with_capacity(raw.len().min(max_keys));
        for &key in raw.iter().rev() {
            if seen.insert(key) {
                unique.push(key);
                if unique.len() == max_keys {
                    break;
                }
            }
        }
        unique.reverse();
        unique
    }

    fn dedup_and_cap_keys(bytes: &[u8], max_keys: usize) -> (Vec<[u8; 32]>, bool) {
        let raw = keys_of(bytes);
        let unique = dedup_and_cap_slice(&raw, max_keys);
        let changed = bytes.len() != unique.len() * 32;
        (unique, changed)
    }

    fn listed_keys(root: &Path, max_keys: usize) -> (Vec<[u8; 32]>, bool) {
        std::fs::read(root.join(FILE))
            .map(|bytes| dedup_and_cap_keys(&bytes, max_keys))
            .unwrap_or_default()
    }

    pub(super) fn listed_count(root: &Path) -> usize {
        listed_keys(root, MAX_KEYS).0.len()
    }

    fn rewrite_keys(root: &Path, keys: &[[u8; 32]]) {
        let _ = std::fs::create_dir_all(root);
        let final_path = root.join(FILE);
        let seq = super::TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = root.join(format!("{FILE}.{}.{seq}.tmp", std::process::id()));
        let bytes: Vec<u8> = keys.iter().flatten().copied().collect();
        if std::fs::write(&tmp_path, &bytes).is_ok()
            && std::fs::rename(&tmp_path, &final_path).is_err()
        {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }

    struct KeyLog {
        root: PathBuf,
        max_keys: usize,
        // Per-run dedup set: every key used in this run is appended once even if an earlier
        // run already recorded it, keeping the file ordered by last use rather than first use.
        written_this_run: HashSet<[u8; 32]>,
        on_disk: Vec<[u8; 32]>,
    }

    impl KeyLog {
        fn open(root: PathBuf, max_keys: usize) -> (Self, Vec<[u8; 32]>) {
            let (listed, needs_rewrite) = listed_keys(&root, max_keys);
            if needs_rewrite {
                rewrite_keys(&root, &listed);
            }
            let on_disk = listed.clone();
            (
                Self {
                    root,
                    max_keys,
                    written_this_run: HashSet::new(),
                    on_disk,
                },
                listed,
            )
        }

        fn record(&mut self, keys: &[[u8; 32]]) {
            if self.max_keys == 0 {
                return;
            }
            let fresh: Vec<[u8; 32]> = keys
                .iter()
                .copied()
                .filter(|k| self.written_this_run.insert(*k))
                .collect();
            if fresh.is_empty() {
                return;
            }
            self.on_disk.extend_from_slice(&fresh);
            // Bound on-disk growth during long sessions to at most 2 * max_keys; startup
            // trims back to the newest max_keys.
            if self.on_disk.len() > self.max_keys.saturating_mul(2) {
                let compacted = dedup_and_cap_slice(&self.on_disk, self.max_keys);
                rewrite_keys(&self.root, &compacted);
                self.on_disk = compacted;
            } else {
                let _ = std::fs::create_dir_all(&self.root);
                let bytes: Vec<u8> = fresh.iter().flatten().copied().collect();
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.root.join(FILE))
                    .and_then(|mut f| f.write_all(&bytes));
            }
        }
    }

    fn run(root: PathBuf) {
        let (mut key_log, listed) = KeyLog::open(root.clone(), MAX_KEYS);
        super::report_cache_opened(&root, || listed.len());
        *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = Some(HashMap::new());
        let started = std::time::Instant::now();
        let (mut read, mut bytes) = (0u64, 0u64);
        for key in &listed {
            if bytes >= CAP {
                break;
            }
            if is_used(key) {
                continue;
            }
            let Ok(mut raw) = std::fs::read(super::ObjectStore::entry_path_in(&root, key)) else {
                continue;
            };
            if super::check_entry(&raw).is_err() {
                continue;
            }
            raw.drain(..super::HEADER_LEN);
            let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
            if !is_used(key)
                && let Some(map) = kept.as_mut()
            {
                bytes += raw.len() as u64;
                read += 1;
                map.insert(*key, raw);
            }
        }
        tracing::info!(listed = listed.len(), read, mb = bytes >> 20, ms = started.elapsed().as_millis() as u64, "shader objects: preloaded into RAM");
        let mut written = 0usize;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let batch: Vec<[u8; 32]> = {
                let used = used_keys().lock().unwrap_or_else(|e| e.into_inner());
                let batch = used.order[written..].to_vec();
                written = used.order.len();
                batch
            };
            if !batch.is_empty() {
                key_log.record(&batch);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_identity() -> ObjectStoreIdentity {
        ObjectStoreIdentity {
            device: (0x1002, 0x7550),
            shader_binary_uuid: [0x11; 16],
            shader_binary_version: 3,
            translator: [0x22; 32],
            layout: [0x33; 32],
        }
    }

    fn key(first: u8, rest: u8) -> [u8; 32] {
        let mut k = [rest; 32];
        k[0] = first;
        k
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "pengvin-sobj-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn store(&self) -> ObjectStore {
            ObjectStore::open(self.0.clone(), test_identity())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn load_after(label: &str, damage: impl FnOnce(&mut Vec<u8>)) -> (Option<Vec<u8>>, ObjectStoreStats) {
        let scratch = Scratch::new(label);
        let k = key(0x5a, 0x01);
        let writer = scratch.store();
        writer.save(&k, b"radv-shader-binary-bytes").expect("save");
        let path = writer.entry_path(&k);
        let mut raw = std::fs::read(&path).expect("entry file");
        damage(&mut raw);
        std::fs::write(&path, &raw).expect("rewrite");
        let reader = scratch.store();
        let loaded = reader.load(&k);
        (loaded, reader.stats())
    }

    #[test]
    fn pruning_removes_other_identities_past_the_most_recent_of_each_kind() {
        let scratch = Scratch::new("prune");
        let hours_ago = |hours: u64| std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
        let age = |dir: &Path, hours: u64| std::fs::File::open(dir).unwrap().set_modified(hours_ago(hours)).unwrap();
        let store = scratch.store();
        let (k, merged) = (key(0x5a, 0x01), key(0x77, 0x01));
        store.save(&k, b"radv-shader-binary-bytes").unwrap();
        store.save_spirv(&k, b"spirv-bytes").unwrap();
        store.save_merged(&k, &merged, 3).unwrap();
        let open = store.dir_names();
        for name in &open {
            age(&scratch.0.join(name), 5);
        }
        // An identity's `-merged` directory goes with its store, and its most recent use counts for both.
        let others = [
            ("v2-aaaaaaaaaaaaaaaa", 1, true),
            ("v2-aaaaaaaaaaaaaaaa-merged", 6, true),
            ("spirv-v1-aaaaaaaaaaaaaaaa", 1, true),
            ("v2-bbbbbbbbbbbbbbbb", 2, false),
            ("v2-bbbbbbbbbbbbbbbb-merged", 2, false),
            ("spirv-v1-bbbbbbbbbbbbbbbb", 2, false),
            ("v1-cccccccccccccccc", 0, false),
            ("unrelated", 9, true),
        ];
        for (name, hours, _) in others {
            let dir = scratch.0.join(name);
            std::fs::create_dir_all(dir.join("ab")).unwrap();
            std::fs::write(dir.join("ab").join("entry.sobj"), b"x").unwrap();
            age(&dir, hours);
        }
        std::fs::write(scratch.0.join("v2-a-file"), b"x").unwrap();

        prune_other_identities(&scratch.0, &open);

        for name in &open {
            assert!(scratch.0.join(name).is_dir(), "the open store's {name}");
        }
        assert_eq!(store.load_merged(&k), Some((merged, 3)));
        for (name, _, kept) in others {
            assert_eq!(scratch.0.join(name).is_dir(), kept, "{name}");
        }
        assert!(scratch.0.join("v2-a-file").is_file());
        let open_used = std::fs::metadata(store.root()).unwrap().modified().unwrap();
        assert!(open_used > hours_ago(1), "the open store is marked used, so another identity's run keeps it");
    }

    #[test]
    fn benchmark_lists_distinct_preload_keys_for_the_active_store_only() {
        let scratch = Scratch::new("benchmark-cache");
        let store = scratch.store();
        let other_identity = ObjectStoreIdentity { shader_binary_version: 99, ..test_identity() };
        let other = ObjectStore::open(scratch.0.clone(), other_identity);
        std::fs::create_dir_all(other.root()).unwrap();
        std::fs::write(other.root().join("used.keys"), [1; 32]).unwrap();

        let cold = store.cache_observation().unwrap();
        assert_eq!(cold.key, test_identity().dir_name());
        assert_eq!(cold.listed, 0);

        std::fs::create_dir_all(store.root()).unwrap();
        std::fs::write(store.root().join("used.keys"), [[1; 32], [2; 32], [1; 32]].concat()).unwrap();
        let warm = store.cache_observation().unwrap();
        assert_eq!(warm.key, cold.key);
        assert_eq!(warm.listed, 2);
    }

    #[test]
    fn a_merged_record_loads_only_as_it_was_saved() {
        let scratch = Scratch::new("merged");
        let store = scratch.store();
        let merged = key(0x77, 0x01);
        let cases: [(&str, u32, Option<&[u8]>, Option<([u8; 32], u32)>); 3] = [
            ("a record as saved", 3, None, Some((merged, 3))),
            ("a variant past the last program", pengvin_shader::merge::MAX_PROGRAMS as u32, None, None),
            ("a record with a word more", 3, Some(&[0, 0, 0, 0]), None),
        ];
        for (k, (what, variant, extra, want)) in cases.into_iter().enumerate() {
            // Arrange
            let member = key(0x10, k as u8);
            match extra {
                None => store.save_merged(&member, &merged, variant).map(drop),
                Some(extra) => store.save_in(&store.merged_root, &member, &[merged.as_slice(), &variant.to_le_bytes(), extra].concat()).map(drop),
            }
            .expect("saved");

            // Act
            let got = store.load_merged(&member);

            // Assert
            assert_eq!(got, want, "{what}");
        }
    }

    #[test]
    fn another_identity_does_not_see_the_entries() {
        let scratch = Scratch::new("identity");
        let k = key(0x01, 0x02);
        scratch.store().save(&k, b"driver-a").expect("save");

        let mut uuid = test_identity();
        uuid.shader_binary_uuid[15] ^= 1;
        let mut version = test_identity();
        version.shader_binary_version += 1;
        let mut translator = test_identity();
        translator.translator[0] ^= 1;
        let mut layout = test_identity();
        layout.layout[0] ^= 1;
        for other in [uuid, version, translator, layout] {
            let store = ObjectStore::open(scratch.0.clone(), other);
            assert_ne!(store.root(), scratch.store().root());
            assert!(!store.contains(&k));
            assert_eq!(store.load(&k), None);
            assert_eq!(store.entry_count(), 0);
            assert_eq!(store.stats().corrupt, 0);
        }
        assert_eq!(scratch.store().load(&k).as_deref(), Some(b"driver-a".as_slice()));
    }

    #[test]
    fn a_damaged_entry_file_is_one_corrupt_miss() {
        type Damage = fn(&mut Vec<u8>);
        let cases: [(&str, Damage); 7] = [
            ("truncated", |raw| raw.truncate(raw.len() - 5)),
            ("truncated-header", |raw| raw.truncate(HEADER_LEN - 1)),
            ("flipped", |raw| raw[HEADER_LEN + 4] ^= 0x01),
            ("magic", |raw| raw[0] = b'X'),
            ("version", |raw| raw[8] = 2),
            ("empty", |raw| raw.clear()),
            ("trailing", |raw| raw.push(0)),
        ];
        for (name, damage) in cases {
            let (loaded, stats) = load_after(name, damage);
            assert_eq!(loaded, None, "case {name}");
            assert_eq!(stats, ObjectStoreStats { loads: 1, misses: 1, corrupt: 1, ..Default::default() }, "case {name}");
        }
    }

    #[test]
    fn concurrent_saves_of_one_key_leave_one_whole_entry() {
        let scratch = Scratch::new("same-key");
        let store = scratch.store();
        let k = key(0xdd, 0x01);
        let binary = vec![0x5a; 4096];
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..8 {
                        store.save(&k, &binary).expect("save");
                    }
                });
            }
        });
        assert_eq!(store.load(&k), Some(binary));
        assert_eq!(store.entry_count(), 1);
        let shard = store.entry_path(&k).parent().unwrap().to_path_buf();
        assert_eq!(std::fs::read_dir(shard).unwrap().count(), 1, "no temp file left behind");
    }

    #[test]
    fn spirv_delta_store_reuses_binary_across_translator_builds_and_isolates_driver_or_layout() {
        let scratch = Scratch::new("spirv-delta");
        let id_a = ObjectStoreIdentity {
            device: (0x1002, 0x7550),
            shader_binary_uuid: [0x22; 16],
            shader_binary_version: 1,
            translator: [0xAA; 32],
            layout: [0x11; 32],
        };
        let id_b = ObjectStoreIdentity { translator: [0xBB; 32], ..id_a };
        let id_other_driver = ObjectStoreIdentity { shader_binary_uuid: [0x33; 16], ..id_a };
        let id_other_layout = ObjectStoreIdentity { layout: [0x44; 32], ..id_a };

        assert_ne!(id_a.dir_name(), id_b.dir_name());
        assert_eq!(id_a.spirv_dir_name(), id_b.spirv_dir_name());
        assert_ne!(id_a.spirv_dir_name(), id_other_driver.spirv_dir_name());
        assert_ne!(id_a.spirv_dir_name(), id_other_layout.spirv_dir_name());

        let store_a = ObjectStore::open(scratch.0.clone(), id_a);
        let key = [0x01; 32];
        let spirv_key = [0x99; 32];
        let binary = b"compiled-driver-binary".to_vec();
        store_a.save(&key, &binary).unwrap();
        store_a.save_spirv(&spirv_key, &binary).unwrap();

        let other_gpu = ObjectStoreIdentity { device: (0x1002, 0x73df), ..id_a };
        let other = ObjectStore::open(scratch.0.clone(), other_gpu);
        assert_eq!(other.load(&key), None);
        assert_eq!(other.load_spirv(&spirv_key), None);

        let store_b = ObjectStore::open(scratch.0.clone(), id_b);
        assert_eq!(store_b.load(&key), None);
        assert_eq!(store_b.load_spirv(&spirv_key), Some(binary));
        assert_eq!(store_b.stats().delta_hits, 0);
        store_b.record_delta_hit();
        assert_eq!(store_b.stats().delta_hits, 1);

        let store_other = ObjectStore::open(scratch.0.clone(), id_other_driver);
        assert_eq!(store_other.load_spirv(&spirv_key), None);
        let store_layout = ObjectStore::open(scratch.0.clone(), id_other_layout);
        assert_eq!(store_layout.load_spirv(&spirv_key), None);
    }

}
