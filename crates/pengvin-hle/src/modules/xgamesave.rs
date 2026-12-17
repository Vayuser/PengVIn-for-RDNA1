//! An update writes a complete new `v<N>.new/` (unchanged blobs hard-linked), flushed, and one directory rename commits it to `v<N>`; the newest complete version is the container.
//! A container's folder is its name made safe plus a hash of the exact name, and its manifest holds the exact names, so no name reaches a file name.

use std::collections::VecDeque;
use std::ffi::{CString, c_char, c_void};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use pengvin_probe::{Condvar, Mutex};

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};
use super::{storage, xuser};
use crate::runtime;

pub(crate) const PROVIDER: Guid = Guid::new(
    0x704c_3f58,
    0xe629,
    0x4cc2,
    [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2],
);
/// As the title (2026) asks for it; its slots take the public API's arguments in the same order as under the provider's own id.
pub(crate) const IID_2026: Guid = Guid::new(
    0x1bff_f3af,
    0xf14a,
    0x40a3,
    [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9],
);

pub(crate) static OBJECT: Object = Object::new("game save", &VTABLE);
pub(crate) const INTERFACES: &[Interface] =
    &[(PROVIDER, PROVIDER, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

pub(crate) const INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
pub(crate) const NO_ACCESS: HRESULT = 0x8083_0002_u32 as i32;
pub(crate) const OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
pub(crate) const UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
pub(crate) const QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
pub(crate) const BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
pub(crate) const BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

const QUOTA: u64 = 256 << 20;
const MAX_UPDATE: usize = 16 << 20;
const MANIFEST: &str = "manifest";
const READABLE: usize = 100;

/// Every save operation, so none sees another's half-made version.
static SAVES: Mutex<SaveQueue> = Mutex::new(SaveQueue {
    busy: false,
    pending: VecDeque::new(),
});
static AVAILABLE: Condvar = Condvar::new();

struct SaveQueue {
    busy: bool,
    pending: VecDeque<PendingSave>,
}

struct PendingSave {
    call: xasync::PendingCommit,
    update: Update,
    deferral: pengvin_win32::psm::ExitDeferral,
}

impl PendingSave {
    fn enqueue(self) {
        let mut queue = SAVES.lock().unwrap_or_else(|e| e.into_inner());
        if queue.busy {
            queue.pending.push_back(self);
            return;
        }
        queue.busy = true;
        drop(queue);
        self.start(SaveGuard);
    }

    fn start(self, guard: SaveGuard) {
        self.call.start(move || {
            let _deferral = self.deferral;
            self.update.commit(guard)
        });
    }
}

struct SaveGuard;

fn saves_lock() -> SaveGuard {
    let queue = SAVES.lock().unwrap_or_else(|e| e.into_inner());
    let mut queue = AVAILABLE
        .wait_while(queue, |q| q.busy)
        .unwrap_or_else(|e| e.into_inner());
    queue.busy = true;
    SaveGuard
}

impl Drop for SaveGuard {
    fn drop(&mut self) {
        let mut queue = SAVES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(next) = queue.pending.pop_front() {
            drop(queue);
            next.start(SaveGuard);
        } else {
            queue.busy = false;
            AVAILABLE.notify_one();
        }
    }
}

/// Letters, digits, `-` and `_` stay, every other byte becomes `%XX`; never contains a dot.
fn file_name(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(file: &str) -> Option<String> {
    if file.contains('.') {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = file.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// Name made safe and cut short, then `~` and a 64-bit FNV-1a hash of the exact name (stable across builds).
fn container_dir(root: &Path, name: &str) -> PathBuf {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable = file_name(name);
    readable.truncate(READABLE);
    root.join(format!("{readable}~{hash:016x}"))
}

fn valid_container(name: &str) -> bool {
    let (path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

struct Version {
    dir: PathBuf,
    /// Highest version number in the container's folder, readable or not; the next commit goes above it.
    highest: u64,
    name: String,
    display: String,
    blobs: Vec<String>,
}

impl Version {
    fn blob(&self, i: usize) -> PathBuf {
        self.dir.join(i.to_string())
    }

    fn sizes(&self) -> Vec<(String, u64)> {
        let size = |i| std::fs::metadata(self.blob(i)).map_or(0, |m| m.len());
        let blobs = self.blobs.iter().enumerate();
        blobs.map(|(i, n)| (n.clone(), size(i))).collect()
    }
}

/// Length-prefixed strings (u32 LE): container name, display name, then each blob name.
fn manifest(name: &str, display: &str, blobs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in [name, display].into_iter().chain(blobs.iter().copied()) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

fn version_number(file: &str) -> Option<u64> {
    let n = file.strip_prefix('v')?.parse::<u64>().ok()?;
    (n > 0 && format!("v{n}") == file).then_some(n)
}

/// Metadata alone does not show a blob held without sharing on Windows; the open is the check, and the test seam fails it as a sharing denial would.
fn blob_readable(path: &Path) -> std::io::Result<bool> {
    if !std::fs::metadata(path)?.is_file() {
        return Ok(false);
    }
    #[cfg(test)]
    if tests::OPEN_FAILS.with(std::cell::Cell::get) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    std::fs::File::open(path)?;
    Ok(true)
}

/// `None` if the manifest is missing or does not parse, or a blob is not a file; only a confirmed absence makes a version incomplete, any other error is returned.
fn load(dir: &Path) -> std::io::Result<Option<(String, String, Vec<String>)>> {
    let bytes = match std::fs::read(dir.join(MANIFEST)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(mut names) = parse_manifest(&bytes) else {
        return Ok(None);
    };
    let blobs = names.split_off(2);
    for index in 0..blobs.len() {
        match blob_readable(&dir.join(index.to_string())) {
            Ok(true) => {}
            Ok(false) => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    let [name, display] = <[String; 2]>::try_from(names).expect("two names, checked by the parser");
    Ok(Some((name, display, blobs)))
}

/// Removes what a crash left. An incomplete newer folder is neither taken nor removed and never costs the version below it; an error other than a confirmed absence stops before any removal.
fn current(dir: &Path) -> std::io::Result<Option<Version>> {
    let mut committed = Vec::new();
    let mut highest = 0;
    for entry in std::fs::read_dir(dir)?.flatten() {
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if file.ends_with(".new") {
            // An unfinished version is never read, and a file another program holds (virus scanner, backup) must not make the container unreadable.
            if let Err(e) = std::fs::remove_dir_all(entry.path()) {
                tracing::debug!(dir = %entry.path().display(), %e, "an unfinished save version stays for now");
            }
        } else if let Some(n) = version_number(&file) {
            highest = highest.max(n);
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                committed.push(n);
            }
        }
    }
    committed.sort_unstable_by(|a, b| b.cmp(a));
    if committed.is_empty() {
        return Ok(None);
    }
    for (at, &number) in committed.iter().enumerate() {
        let version = dir.join(format!("v{number}"));
        let Some((name, display, blobs)) = load(&version)? else {
            continue;
        };
        // A file another program holds fails the removal; that must not fail the container, the newest complete version.
        for old in &committed[at + 1..] {
            let path = dir.join(format!("v{old}"));
            if let Err(e) = std::fs::remove_dir_all(&path) {
                tracing::info!(dir = %path.display(), %e, "an older save version stays for now; it goes at a later save");
            }
        }
        return Ok(Some(Version {
            dir: version,
            highest,
            name,
            display,
            blobs,
        }));
    }
    // Versions exist but none is complete: keep them all, and refuse.
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "no complete save version found",
    ))
}

fn current_named(dir: &Path, name: &str) -> std::io::Result<Option<Version>> {
    match current(dir) {
        Ok(v) => Ok(v.filter(|v| v.name == name)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn step() {
    #[cfg(test)]
    tests::crash_point();
}

/// NTFS allows 1024 links to a file; a test can make the link fail on its own thread.
fn link(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if tests::LINK_FAILS.with(std::cell::Cell::get) {
        tests::LINKS_FAILED.with(|n| n.set(n.get() + 1));
        return Err(std::io::ErrorKind::TooManyLinks.into());
    }
    std::fs::hard_link(from, to)
}

enum Source<'a> {
    Data(&'a [u8]),
    Kept(PathBuf),
}

fn commit(
    dir: &Path,
    number: u64,
    name: &str,
    display: &str,
    blobs: &[(&str, Source<'_>)],
) -> std::io::Result<()> {
    let staged = dir.join(format!("v{number}.new"));
    if staged.exists() {
        std::fs::remove_dir_all(&staged)?;
    }
    std::fs::create_dir_all(&staged)?;
    let write = |path: PathBuf, data: &[u8]| -> std::io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        file.write_all(data)?;
        file.sync_all()
    };
    for (i, (_, source)) in blobs.iter().enumerate() {
        let path = staged.join(i.to_string());
        match source {
            Source::Data(data) => write(path, data)?,
            // Files are never changed in place, so sharing one is safe.
            Source::Kept(from) => {
                link(from, &path).or_else(|_| write(path, &std::fs::read(from)?))?
            }
        }
        step();
    }
    let names: Vec<&str> = blobs.iter().map(|(n, _)| *n).collect();
    write(staged.join(MANIFEST), &manifest(name, display, &names))?;
    step();
    std::fs::rename(&staged, dir.join(format!("v{number}")))?;
    step();
    Ok(())
}

fn containers(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let file = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() {
            continue;
        }
        if file.ends_with(".gone") {
            let _ = std::fs::remove_dir_all(&path);
        } else if file.contains('~') {
            if let Ok(Some(v)) = current(&path) {
                out.push((v.name, path));
            }
        } else if let Some(name) = decode(&file)
            && let Some(dir) = migrate(root, &name, &path)
        {
            out.push((name, dir));
        }
    }
    out.sort();
    out
}

fn migrate(root: &Path, name: &str, old: &Path) -> Option<PathBuf> {
    let dir = container_dir(root, name);
    let done = current_named(&dir, name).ok()?.is_some();
    if !done {
        let display = match std::fs::read_to_string(old.join(".display")) {
            Ok(display) => display,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => return None,
        };
        // A blob that does not read now (another program holds it) keeps the
        // old folder for a later try: it is removed below.
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        for e in std::fs::read_dir(old).ok()? {
            let e = e.ok()?;
            let Some(blob) = e.file_name().to_str().and_then(decode) else {
                continue;
            };
            blobs.push((blob, std::fs::read(e.path()).ok()?));
        }
        blobs.sort();
        let sources: Vec<_> = blobs
            .iter()
            .map(|(n, d)| (n.as_str(), Source::Data(d)))
            .collect();
        commit(&dir, 1, name, &display, &sources).ok()?;
    }
    std::fs::remove_dir_all(old).ok()?;
    tracing::info!(container = name, "game save moved to the versioned layout");
    Some(dir)
}

fn used_bytes(root: &Path) -> u64 {
    containers(root)
        .iter()
        .filter_map(|(name, dir)| current_named(dir, name).ok().flatten())
        .map(|v| v.sizes().iter().map(|(_, size)| size).sum::<u64>())
        .sum()
}

struct Provider {
    root: PathBuf,
}
struct Container {
    name: String,
    dir: PathBuf,
}
#[derive(Clone)]
struct Update {
    name: String,
    dir: PathBuf,
    display: Option<String>,
    changes: Vec<(String, Option<Arc<[u8]>>)>,
}

fn get<'a, T>(handle: *const T) -> Option<&'a T> {
    // SAFETY: handles are boxes we created and the title has not closed.
    unsafe { handle.as_ref() }
}
fn give<T>(value: T) -> *mut T {
    Box::into_raw(Box::new(value))
}
fn take<T>(handle: *mut T) {
    if !handle.is_null() {
        // SAFETY: as in `get`; closing ends the handle.
        drop(unsafe { Box::from_raw(handle) });
    }
}

impl Provider {
    /// An empty configuration id names none: as a folder name it would be the user's folder itself, where the other configurations' folders are.
    fn open(saves: &Path, config: Option<&str>) -> Result<Provider, HRESULT> {
        let config = config.filter(|c| !c.is_empty()).unwrap_or("default");
        let root = saves
            .join(format!("{:016X}", xuser::XUID))
            .join(file_name(config));
        std::fs::create_dir_all(&root).map_err(|e| {
            tracing::warn!(dir = %root.display(), %e, "the save folder could not be made");
            NO_ACCESS
        })?;
        let _saves = saves_lock();
        containers(&root);
        Ok(Provider { root })
    }

    fn remaining(&self) -> u64 {
        let _saves = saves_lock();
        remaining(&self.root)
    }

    fn container(&self, name: &str) -> Container {
        Container {
            name: name.to_owned(),
            dir: container_dir(&self.root, name),
        }
    }
}

fn remaining(root: &Path) -> u64 {
    QUOTA
        .saturating_sub(used_bytes(root))
        .min(storage::disk_free(root))
}

/// Past the per-user quota, or past the host disk's `free` bytes (not the user's quota: the new version is written before the old goes, so what it replaces does not count there).
fn no_room(written: u64, replaced: u64, used: u64, free: u64) -> Option<HRESULT> {
    if written > QUOTA.saturating_sub(used) + replaced {
        Some(QUOTA_EXCEEDED)
    } else if written > free {
        Some(OUT_OF_LOCAL_STORAGE)
    } else {
        None
    }
}

fn io_error(dir: &Path, e: &std::io::Error) -> HRESULT {
    tracing::warn!(dir = %dir.display(), %e, "game save");
    if e.kind() == std::io::ErrorKind::StorageFull {
        OUT_OF_LOCAL_STORAGE
    } else {
        NO_ACCESS
    }
}

impl Update {
    fn commit(&self, _saves: SaveGuard) -> HRESULT {
        let current = match current(&self.dir) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return io_error(&self.dir, &e),
        };
        if current.as_ref().is_some_and(|v| v.name != self.name) {
            // Another container's name hashes alike: never mix the two.
            return NO_ACCESS;
        }
        let mut blobs: Vec<(&str, Source<'_>)> = current
            .iter()
            .flat_map(|v| {
                let kept = v.blobs.iter().enumerate();
                kept.map(|(i, n)| (n.as_str(), Source::Kept(v.blob(i))))
            })
            .collect();
        for (name, data) in &self.changes {
            blobs.retain(|(n, _)| n != name);
            if let Some(data) = data {
                blobs.push((name, Source::Data(data)));
            }
        }
        blobs.sort_by(|a, b| a.0.cmp(b.0));
        let written: usize = blobs
            .iter()
            .map(|(_, s)| match s {
                Source::Data(d) => d.len(),
                Source::Kept(_) => 0,
            })
            .sum();
        if written > MAX_UPDATE {
            return UPDATE_TOO_BIG;
        }
        let replaced: u64 = current.as_ref().map_or(0, |v| {
            let sizes = v.sizes();
            let changed = sizes
                .iter()
                .filter(|(n, _)| self.changes.iter().any(|(c, _)| c == n));
            changed.map(|(_, size)| size).sum()
        });
        let root = self.dir.parent().unwrap_or(&self.dir);
        let free = storage::disk_free(root);
        if let Some(hr) = no_room(written as u64, replaced, used_bytes(root), free) {
            return hr;
        }
        let display = self.display.as_deref();
        let display = display.or(current.as_ref().map(|v| v.display.as_str()));
        let number = current.as_ref().map_or(1, |v| v.highest + 1);
        if let Err(e) = commit(&self.dir, number, &self.name, display.unwrap_or(""), &blobs) {
            return io_error(&self.dir, &e);
        }
        pengvin_core::menu::story_save_committed(&self.name);
        // The old version is garbage now; a crash here leaves it for later.
        if let Some(old) = &current {
            let _ = std::fs::remove_dir_all(&old.dir);
            step();
        }
        S_OK
    }
}

fn delete(root: &Path, name: &str) -> HRESULT {
    let _saves = saves_lock();
    let dir = container_dir(root, name);
    match current_named(&dir, name) {
        Ok(Some(_)) => {}
        Ok(None) => return S_OK,
        Err(e) => return io_error(&dir, &e),
    }
    let gone = dir.with_extension("gone");
    let _ = std::fs::remove_dir_all(&gone);
    step();
    if let Err(e) = std::fs::rename(&dir, &gone) {
        return io_error(&dir, &e);
    }
    step();
    let _ = std::fs::remove_dir_all(&gone);
    S_OK
}

fn read(c: &Container, names: Option<Vec<String>>) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _saves = saves_lock();
    let version = current_named(&c.dir, &c.name)
        .map_err(|e| io_error(&c.dir, &e))
        .and_then(|v| v.ok_or(BLOB_NOT_FOUND))?;
    let names = names.unwrap_or_else(|| version.blobs.clone());
    names
        .into_iter()
        .map(|name| {
            version
                .blobs
                .iter()
                .position(|b| *b == name)
                .ok_or(BLOB_NOT_FOUND)
                .and_then(|i| std::fs::read(version.blob(i)).map_err(|e| io_error(&c.dir, &e)))
                .map(|data| (name, data))
        })
        .collect()
}

/// One blob as the public API lays it out: name, size, data.
const BLOB: usize = 24;

/// Blob array, then each name (NUL-terminated) and its data, with pointers `base` plus offset.
fn layout(blobs: &[(String, Vec<u8>)], base: usize) -> Vec<u8> {
    let mut out = vec![0u8; blobs.len() * BLOB];
    for (i, (name, data)) in blobs.iter().enumerate() {
        let name_at = base + out.len();
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        let data_at = base + out.len();
        out.extend_from_slice(data);
        let entry = &mut out[i * BLOB..(i + 1) * BLOB];
        entry[..8].copy_from_slice(&name_at.to_le_bytes());
        entry[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        entry[16..].copy_from_slice(&data_at.to_le_bytes());
    }
    out
}

fn names(names: *const *const c_char, count: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    // SAFETY: the title passes `count` strings.
    let names = unsafe { std::slice::from_raw_parts(names, count as usize) };
    Some(names.iter().map(|&n| text(n).unwrap_or_default()).collect())
}

type This = *const Object;
type ContainerCallback = extern "win64" fn(*const ContainerInfo, *mut c_void) -> bool;
type BlobCallback = extern "win64" fn(*const BlobInfo, *mut c_void) -> bool;

#[repr(C)]
pub(crate) struct ContainerInfo {
    pub name: *const c_char,
    pub display_name: *const c_char,
    pub blob_count: u32,
    pub total_size: u64,
    pub last_modified: i64,
    pub needs_sync: bool,
}

#[repr(C)]
pub(crate) struct BlobInfo {
    pub name: *const c_char,
    pub size: u32,
}

/// Never calls `callback` under our lock (it may call us).
fn report(
    root: &Path,
    keep: impl Fn(&str) -> bool,
    context: *mut c_void,
    callback: ContainerCallback,
) {
    let infos: Vec<(CString, CString, u32, u64, i64)> = {
        let _saves = saves_lock();
        containers(root)
            .into_iter()
            .filter(|(name, _)| keep(name))
            .filter_map(|(name, dir)| current_named(&dir, &name).ok().flatten())
            .map(|v| {
                let modified = std::fs::metadata(v.dir.join(MANIFEST))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                let size = v.sizes().iter().map(|(_, s)| s).sum();
                let count = v.blobs.len() as u32;
                (cstring(&v.name), cstring(&v.display), count, size, modified)
            })
            .collect()
    };
    for (name, display, blob_count, total_size, last_modified) in &infos {
        let info = ContainerInfo {
            name: name.as_ptr(),
            display_name: display.as_ptr(),
            blob_count: *blob_count,
            total_size: *total_size,
            last_modified: *last_modified,
            needs_sync: false,
        };
        if !callback(&info, context) {
            break;
        }
    }
}

fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

static INIT: u8 = 0;
static QUOTA_CALL: u8 = 0;
static DELETE: u8 = 0;
static READ: u8 = 0;
static SUBMIT: u8 = 0;

extern "win64" fn initialize_async(
    _: This,
    _user: *const c_void,
    config: *const c_char,
    _sync_on_demand: bool,
    block: *mut AsyncBlock,
) -> HRESULT {
    let saves = runtime::title().saves();
    let result = if saves.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        Err(NO_ACCESS)
    } else {
        Provider::open(&saves, text(config).as_deref()).map(|p| xasync::bytes(give(p)))
    };
    xasync::finished_with(block, (&raw const INIT).cast(), result)
}
extern "win64" fn initialize_result(
    _: This,
    block: *mut AsyncBlock,
    out: *mut *mut Provider,
) -> HRESULT {
    xasync::result(block, (&raw const INIT).cast(), out)
}
extern "win64" fn close_provider(_: This, provider: *mut Provider) {
    take(provider);
}

extern "win64" fn quota_async(
    _: This,
    provider: *const Provider,
    block: *mut AsyncBlock,
) -> HRESULT {
    let result = get(provider)
        .ok_or(E_INVALIDARG)
        .map(|p| xasync::bytes(p.remaining() as i64));
    xasync::finished_with(block, (&raw const QUOTA_CALL).cast(), result)
}
extern "win64" fn quota_result(_: This, block: *mut AsyncBlock, out: *mut i64) -> HRESULT {
    xasync::result(block, (&raw const QUOTA_CALL).cast(), out)
}

extern "win64" fn delete_async(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    block: *mut AsyncBlock,
) -> HRESULT {
    let hr = match (get(provider), text(name)) {
        (Some(p), Some(name)) if valid_container(&name) => delete(&p.root, &name),
        (Some(_), Some(_)) => INVALID_CONTAINER_NAME,
        _ => E_INVALIDARG,
    };
    xasync::finished(block, (&raw const DELETE).cast(), hr)
}
extern "win64" fn delete_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const DELETE).cast(), 0, none, none.cast())
}

extern "win64" fn container_info(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(name), Some(callback)) = (get(provider), text(name), callback) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    report(&p.root, |n| n == name, context, callback);
    S_OK
}

extern "win64" fn enumerate_containers(
    _: This,
    provider: *const Provider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(callback)) = (get(provider), callback) else {
        return E_INVALIDARG;
    };
    report(&p.root, |_| true, context, callback);
    S_OK
}

/// The container exists once an update to it is submitted.
extern "win64" fn create_container(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    out: *mut *mut Container,
) -> HRESULT {
    let (Some(p), Some(name)) = (get(provider), text(name)) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    put(out, give(p.container(&name)))
}
extern "win64" fn close_container(_: This, container: *mut Container) {
    take(container);
}

extern "win64" fn enumerate_blobs(
    _: This,
    container: *const Container,
    prefix: *const c_char,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> HRESULT {
    let (Some(c), Some(callback)) = (get(container), callback) else {
        return E_INVALIDARG;
    };
    let prefix = text(prefix).unwrap_or_default();
    let blobs = {
        let _saves = saves_lock();
        let version = current_named(&c.dir, &c.name).ok().flatten();
        version.map(|v| v.sizes()).unwrap_or_default()
    };
    for (name, size) in blobs.into_iter().filter(|(n, _)| n.starts_with(&prefix)) {
        let name = cstring(&name);
        let info = BlobInfo {
            name: name.as_ptr(),
            size: size as u32,
        };
        if !callback(&info, context) {
            break;
        }
    }
    S_OK
}

extern "win64" fn read_blobs(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: *mut u32,
    size: usize,
    out: *mut u8,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: the title passes its count.
    let wanted = unsafe { count.as_ref() }.copied().unwrap_or(0);
    let blobs = match read(c, names(blob_names, wanted)) {
        Ok(blobs) => blobs,
        Err(hr) => return hr,
    };
    let bytes = layout(&blobs, out as usize);
    if out.is_null() || size < bytes.len() {
        return BUFFER_TOO_SMALL;
    }
    // SAFETY: the buffer holds `size` bytes, checked above.
    unsafe { out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    put(count, blobs.len() as u32)
}

/// The layout has pointers relative to the title's buffer, fixed up when the title takes it.
extern "win64" fn read_async(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: u32,
    block: *mut AsyncBlock,
) -> HRESULT {
    let result = match get(container) {
        Some(c) => read(c, names(blob_names, count)).map(|blobs| layout(&blobs, 0)),
        None => Err(E_INVALIDARG),
    };
    xasync::finished_with(block, (&raw const READ).cast(), result)
}
extern "win64" fn read_result(
    _: This,
    block: *mut AsyncBlock,
    size: usize,
    out: *mut u8,
    count: *mut u32,
) -> HRESULT {
    let mut used = 0;
    let hr = xasync::XAsyncGetResult(block, (&raw const READ).cast(), size, out.cast(), &mut used);
    // The documented error for a small buffer; the result stays for a
    // retry with a larger one.
    if hr == xasync::E_NOT_SUFFICIENT_BUFFER {
        return BUFFER_TOO_SMALL;
    }
    if hr < 0 {
        return hr;
    }
    // The first name follows the blob array, so its offset gives the count.
    let blobs = if used == 0 {
        0
    } else {
        // SAFETY: the result holds at least one blob entry.
        unsafe { out.cast::<usize>().read_unaligned() / BLOB }
    };
    for i in 0..blobs {
        for field in [0, 16] {
            // SAFETY: within the blob array just written.
            unsafe {
                let p = out.add(i * BLOB + field).cast::<usize>();
                p.write_unaligned(p.read_unaligned() + out as usize);
            }
        }
    }
    put(count, blobs as u32)
}

extern "win64" fn create_update(
    _: This,
    container: *const Container,
    display: *const c_char,
    out: *mut *mut Update,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    put(
        out,
        give(Update {
            name: c.name.clone(),
            dir: c.dir.clone(),
            display: text(display),
            changes: Vec::new(),
        }),
    )
}
extern "win64" fn close_update(_: This, update: *mut Update) {
    take(update);
}

extern "win64" fn write_blob(
    _: This,
    update: *mut Update,
    name: *const c_char,
    data: *const u8,
    size: usize,
) -> HRESULT {
    // SAFETY: a handle we gave out; the title does not use it concurrently.
    let (Some(update), Some(name)) = (unsafe { update.as_mut() }, text(name)) else {
        return E_INVALIDARG;
    };
    if name.is_empty() || (data.is_null() && size > 0) {
        return E_INVALIDARG;
    }
    if size > MAX_UPDATE {
        return UPDATE_TOO_BIG;
    }
    let data = if size == 0 {
        Arc::default()
    } else {
        // SAFETY: the title passes `size` bytes.
        Arc::from(unsafe { std::slice::from_raw_parts(data, size) })
    };
    update.changes.push((name, Some(data)));
    S_OK
}

extern "win64" fn delete_blob(_: This, update: *mut Update, name: *const c_char) -> HRESULT {
    // SAFETY: as in `write_blob`.
    match (unsafe { update.as_mut() }, text(name)) {
        (Some(update), Some(name)) if !name.is_empty() => {
            update.changes.push((name, None));
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

extern "win64" fn submit_async(_: This, update: *const Update, block: *mut AsyncBlock) -> HRESULT {
    let identity = (&raw const SUBMIT).cast();
    let Some(update) = get(update).cloned() else {
        return xasync::finished(block, identity, E_INVALIDARG);
    };
    let Some(deferral) = pengvin_win32::psm::defer_exit() else {
        return xasync::E_ABORT;
    };
    let call = match xasync::PendingCommit::begin(block, identity) {
        Ok(call) => call,
        Err(hr) => return hr,
    };
    PendingSave {
        call,
        update,
        deferral,
    }
    .enqueue();
    S_OK
}
extern "win64" fn submit_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const SUBMIT).cast(), 0, none, none.cast())
}

static VTABLE: Methods<41> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),         // 0x18 initialize (blocking)
    initialize_async as *const (),     // 0x20
    initialize_result as *const (),    // 0x28
    close_provider as *const (),       // 0x30
    missing::<7> as *const (),         // 0x38 remaining quota (blocking)
    quota_async as *const (),          // 0x40
    quota_result as *const (),         // 0x48
    missing::<10> as *const (),        // 0x50 delete (blocking)
    delete_async as *const (),         // 0x58
    delete_result as *const (),        // 0x60
    container_info as *const (),       // 0x68
    enumerate_containers as *const (), // 0x70
    missing::<15> as *const (),        // 0x78 by name prefix
    create_container as *const (),     // 0x80
    close_container as *const (),      // 0x88
    missing::<18> as *const (),        // 0x90 all blob info
    enumerate_blobs as *const (),      // 0x98 by name prefix
    read_blobs as *const (),           // 0xa0
    read_async as *const (),           // 0xa8
    read_result as *const (),          // 0xb0
    create_update as *const (),        // 0xb8
    close_update as *const (),         // 0xc0
    write_blob as *const (),           // 0xc8
    delete_blob as *const (),          // 0xd0
    missing::<27> as *const (),        // 0xd8 submit (blocking)
    submit_async as *const (),         // 0xe0
    submit_result as *const (),        // 0xe8
    missing::<30> as *const (),
    missing::<31> as *const (),
    missing::<32> as *const (),
    missing::<33> as *const (),
    missing::<34> as *const (),
    missing::<35> as *const (),
    missing::<36> as *const (),
    missing::<37> as *const (),
    missing::<38> as *const (),
    missing::<39> as *const (),
    missing::<40> as *const (),
]);

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::modules::xgameruntime::method;

    fn block() -> AsyncBlock {
        AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        }
    }

    static STEPS: AtomicU32 = AtomicU32::new(0);

    thread_local! {
        pub(super) static LINK_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(super) static LINKS_FAILED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        pub(super) static OPEN_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn child_arg(marker: &str) -> Option<String> {
        std::env::args().find_map(|a| a.strip_prefix(marker).map(str::to_owned))
    }

    pub(super) fn crash_point() {
        let Some(stop) = child_arg("save-stop=") else {
            return;
        };
        if stop.parse() == Ok(STEPS.fetch_add(1, Ordering::SeqCst) + 1) {
            println!("STOPPED");
            let _ = std::io::stdout().flush();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
    }

    fn update(root: &Path, display: &str, changes: &[(&str, Option<&str>)]) -> HRESULT {
        Update {
            name: "Slot".into(),
            dir: container_dir(root, "Slot"),
            display: Some(display.into()),
            changes: changes
                .iter()
                .map(|(n, d)| (n.to_string(), d.map(|d| Arc::from(d.as_bytes()))))
                .collect(),
        }
        .commit(saves_lock())
    }

    fn state(root: &Path) -> Option<(String, Vec<(String, String)>)> {
        let c = Provider { root: root.into() }.container("Slot");
        let display = current_named(&c.dir, "Slot").unwrap()?.display;
        let blobs = read(&c, None).unwrap();
        let text = |(n, d): (String, Vec<u8>)| (n, String::from_utf8(d).unwrap());
        Some((display, blobs.into_iter().map(text).collect()))
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    }

    fn refuse_reading(path: &Path) {
        set_mode(path, 0o000);
        assert!(std::fs::File::open(path).is_err(), "the mode did not refuse the read (run as root?)");
    }

    fn old_state() -> Option<(String, Vec<(String, String)>)> {
        Some((
            "one".into(),
            vec![("a".into(), "old a".into()), ("b".into(), "old b".into())],
        ))
    }

    #[test]
    fn crash_child() {
        let (Some(root), Some(op)) = (child_arg("save-root="), child_arg("save-op=")) else {
            return;
        };
        let root = PathBuf::from(root);
        let hr = if op == "update" {
            update(
                &root,
                "two",
                &[("a", Some("new a")), ("b", None), ("c", Some("new c"))],
            )
        } else {
            delete(&root, "Slot")
        };
        assert_eq!(hr, S_OK);
        println!("FINISHED");
    }

    #[test]
    fn a_kill_at_any_step_leaves_old_or_new() {
        let new = Some((
            "two".into(),
            vec![("a".into(), "new a".into()), ("c".into(), "new c".into())],
        ));
        for (op, after) in [("update", new), ("delete", None)] {
            let mut seen = (0, 0);
            for stop in 1.. {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                assert_eq!(
                    update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]),
                    S_OK
                );
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "modules::xgamesave::tests::crash_child",
                        "--nocapture",
                    ])
                    .args(["--test-threads=1"])
                    .arg(format!("save-root={}", root.display()))
                    .arg(format!("save-op={op}"))
                    .arg(format!("save-stop={stop}"))
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let out = std::io::BufReader::new(child.stdout.take().unwrap());
                let mut finished = false;
                for line in out.lines() {
                    let line = line.unwrap();
                    if line.contains("STOPPED") {
                        break;
                    }
                    finished |= line.contains("FINISHED");
                }
                let _ = child.kill();
                child.wait().unwrap();
                let left = state(root);
                if left == old_state() {
                    seen.0 += 1;
                } else {
                    assert_eq!(left, after, "{op}, killed at step {stop}");
                    seen.1 += 1;
                }
                if finished {
                    break;
                }
            }
            assert!(seen.0 > 0 && seen.1 > 1, "{op}: {seen:?}");
        }
    }

    #[test]
    fn names_are_exact() {
        for name in ["Save_1", "slot/2", "a.b c%", "\u{e9}t\u{e9}"] {
            let file = file_name(name);
            assert!(!file.contains(['.', '/', ' ']), "{file}");
            assert_eq!(decode(&file).as_deref(), Some(name));
        }
        assert_eq!(decode("x.new"), None);
        for good in ["Profile/Slot_1", "a/b/Save-2.sav", "x", &"a".repeat(256)] {
            assert!(valid_container(good), "{good}");
        }
        for bad in [
            "a b",
            "",
            "a/",
            "a.",
            "a..b",
            "a.b/c",
            "a-b/c",
            &"a".repeat(257),
        ] {
            assert!(!valid_container(bad), "{bad}");
        }

        let dir = tempfile::tempdir().unwrap();
        let p = Provider {
            root: dir.path().into(),
        };
        let long = "n".repeat(300);
        let blobs = [
            "A",
            "a",
            "CON",
            "nul.txt",
            "x/y:z*?\"<>|",
            long.as_str(),
            "end. ",
        ];
        for container in ["Save", "save", "SAVE/CON.x"] {
            let c = p.container(container);
            let u = Update {
                name: c.name.clone(),
                dir: c.dir.clone(),
                display: None,
                changes: blobs
                    .iter()
                    .map(|b| (b.to_string(), Some(Arc::from(format!("{container}:{b}").as_bytes()))))
                    .collect(),
            };
            assert_eq!(u.commit(saves_lock()), S_OK, "{container}");
        }
        let _saves = saves_lock();
        let names: Vec<String> = containers(dir.path()).into_iter().map(|c| c.0).collect();
        drop(_saves);
        assert_eq!(names, ["SAVE/CON.x", "Save", "save"]);
        for container in ["Save", "save", "SAVE/CON.x"] {
            let read = read(&p.container(container), None).unwrap();
            let mut expected: Vec<_> = blobs
                .iter()
                .map(|b| (b.to_string(), format!("{container}:{b}").into_bytes()))
                .collect();
            expected.sort();
            assert_eq!(read, expected, "{container}");
        }
    }

    #[test]
    fn the_old_layout_moves_over() {
        let saves = tempfile::tempdir().unwrap();
        let root = saves
            .path()
            .join(format!("{:016X}", xuser::XUID))
            .join("scid");
        let old = root.join("Player");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("Save%20Game%20Data"), b"data").unwrap();
        std::fs::write(old.join("Save%20Game%20Header"), b"header").unwrap();
        std::fs::write(old.join("Save%20Game%20Data.new"), b"half").unwrap();
        std::fs::write(old.join(".display"), b"Chapter 1").unwrap();
        let p = Provider::open(saves.path(), Some("scid")).unwrap();
        assert!(!old.exists());
        let c = p.container("Player");
        let blobs = read(&c, None).unwrap();
        assert_eq!(
            blobs,
            [
                ("Save Game Data".into(), b"data".to_vec()),
                ("Save Game Header".into(), b"header".to_vec())
            ]
        );
        let v = current_named(&c.dir, "Player").unwrap().unwrap();
        assert_eq!(
            (v.dir.file_name(), v.display.as_str()),
            (Some("v1".as_ref()), "Chapter 1")
        );
    }

    #[test]
    fn an_empty_configuration_id_is_the_default_one() {
        let saves = tempfile::tempdir().unwrap();
        let scid = Provider::open(saves.path(), Some("scid")).unwrap();
        assert_eq!(update(&scid.root, "one", &[("a", Some("kept"))]), S_OK);
        let kept = Some(("one".into(), vec![("a".into(), "kept".into())]));
        assert_eq!(state(&scid.root), kept);

        let empty = Provider::open(saves.path(), Some("")).unwrap();
        assert!(scid.root.is_dir(), "another configuration's saves are gone");
        assert_eq!(state(&scid.root), kept);
        let default = Provider::open(saves.path(), None).unwrap();
        assert_eq!(empty.root, default.root);

        assert_ne!(empty.root, scid.root);
        assert_eq!(state(&empty.root), None);
        let other = Provider::open(saves.path(), Some("other")).unwrap();
        assert_eq!(state(&other.root), None);
        assert_eq!(state(&scid.root), kept);
    }

    #[test]
    fn saves_persist_across_providers() {
        let this: This = &OBJECT;
        let saves = tempfile::tempdir().unwrap();
        let provider = give(Provider::open(saves.path(), Some("scid")).unwrap());

        let mut container = std::ptr::null_mut();
        type Create = extern "win64" fn(
            This,
            *const Provider,
            *const c_char,
            *mut *mut Container,
        ) -> HRESULT;
        let create = method::<Create>(&OBJECT, 0x80);
        assert_eq!(
            create(this, provider, c"bad name".as_ptr(), &mut container),
            INVALID_CONTAINER_NAME
        );
        assert_eq!(
            create(this, provider, c"Slot_1".as_ptr(), &mut container),
            S_OK
        );
        let mut update = std::ptr::null_mut();
        type Update_ =
            extern "win64" fn(This, *const Container, *const c_char, *mut *mut Update) -> HRESULT;
        assert_eq!(
            method::<Update_>(&OBJECT, 0xb8)(this, container, c"Chapter 1".as_ptr(), &mut update),
            S_OK
        );
        type Write =
            extern "win64" fn(This, *mut Update, *const c_char, *const u8, usize) -> HRESULT;
        let write = method::<Write>(&OBJECT, 0xc8);
        assert_eq!(
            write(this, update, c"world".as_ptr(), b"hello".as_ptr(), 5),
            S_OK
        );
        assert_eq!(
            write(this, update, c"player.dat".as_ptr(), b"xy".as_ptr(), 2),
            S_OK
        );
        assert_eq!(
            write(this, update, c"gone".as_ptr(), b"z".as_ptr(), 1),
            S_OK
        );
        type Delete = extern "win64" fn(This, *mut Update, *const c_char) -> HRESULT;
        assert_eq!(
            method::<Delete>(&OBJECT, 0xd0)(this, update, c"gone".as_ptr()),
            S_OK
        );
        type Submit = extern "win64" fn(This, *const Update, *mut AsyncBlock) -> HRESULT;
        let mut b = block();
        assert_eq!(method::<Submit>(&OBJECT, 0xe0)(this, update, &mut b), S_OK);
        assert_eq!(xasync::XAsyncGetStatus(&mut b, true), S_OK);
        close_update(this, update);
        close_container(this, container);
        close_provider(this, provider);

        let provider = give(Provider::open(saves.path(), Some("scid")).unwrap());
        extern "win64" fn seen(info: *const ContainerInfo, context: *mut c_void) -> bool {
            // SAFETY: valid during the callback; the context is the test's vector.
            let (info, out) = unsafe {
                (
                    &*info,
                    &mut *context.cast::<Vec<(String, String, u32, u64)>>(),
                )
            };
            out.push((
                text(info.name).unwrap(),
                text(info.display_name).unwrap(),
                info.blob_count,
                info.total_size,
            ));
            true
        }
        let mut found: Vec<(String, String, u32, u64)> = Vec::new();
        let context = (&raw mut found).cast();
        assert_eq!(
            enumerate_containers(this, provider, context, Some(seen)),
            S_OK
        );
        assert_eq!(found, [("Slot_1".into(), "Chapter 1".into(), 2, 7)]);

        let mut container = std::ptr::null_mut();
        assert_eq!(
            create_container(this, provider, c"Slot_1".as_ptr(), &mut container),
            S_OK
        );
        let mut b = block();
        let wanted = [c"world".as_ptr(), c"player.dat".as_ptr()];
        assert_eq!(
            read_async(this, container, wanted.as_ptr(), 2, &mut b),
            S_OK
        );
        assert_eq!(xasync::XAsyncGetStatus(&mut b, true), S_OK);
        let mut size = 0;
        assert_eq!(xasync::XAsyncGetResultSize(&mut b, &mut size), S_OK);
        assert_eq!(
            size,
            2 * BLOB + "world\0hello".len() + "player.dat\0xy".len()
        );
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let mut count = 0;
        assert_eq!(
            read_result(this, &mut b, 8, buffer.as_mut_ptr().cast(), &mut count),
            BUFFER_TOO_SMALL
        );
        assert_eq!(
            read_result(this, &mut b, size, buffer.as_mut_ptr().cast(), &mut count),
            S_OK
        );
        assert_eq!(count, 2);
        let blob = |i: usize| {
            // SAFETY: the layout the call wrote.
            unsafe {
                let entry = buffer.as_ptr().cast::<u8>().add(i * BLOB);
                let name = text(entry.cast::<*const c_char>().read_unaligned()).unwrap();
                let len = entry.add(8).cast::<u32>().read_unaligned() as usize;
                let data = std::slice::from_raw_parts(
                    entry.add(16).cast::<*const u8>().read_unaligned(),
                    len,
                );
                (name, data.to_vec())
            }
        };
        assert_eq!(blob(0), ("world".into(), b"hello".to_vec()));
        assert_eq!(blob(1), ("player.dat".into(), b"xy".to_vec()));

        let missing = [c"nothing".as_ptr()];
        let mut one = 1;
        let mut small = [0u8; 8];
        let read_now = method::<
            extern "win64" fn(
                This,
                *const Container,
                *const *const c_char,
                *mut u32,
                usize,
                *mut u8,
            ) -> HRESULT,
        >(&OBJECT, 0xa0);
        assert_eq!(
            read_now(
                this,
                container,
                missing.as_ptr(),
                &mut one,
                8,
                small.as_mut_ptr()
            ),
            BLOB_NOT_FOUND
        );
        assert_eq!(
            read_now(
                this,
                container,
                wanted.as_ptr(),
                &mut 2,
                8,
                small.as_mut_ptr()
            ),
            BUFFER_TOO_SMALL
        );

        let mut b = block();
        assert_eq!(quota_async(this, provider, &mut b), S_OK);
        let mut left = 0i64;
        assert_eq!(quota_result(this, &mut b, &mut left), S_OK);
        assert!(left as u64 <= QUOTA - 7);
        let mut b = block();
        assert_eq!(
            delete_async(this, provider, c"Slot_1".as_ptr(), &mut b),
            S_OK
        );
        assert_eq!(delete_result(this, &mut b), S_OK);
        found.clear();
        let context = (&raw mut found).cast();
        assert_eq!(
            enumerate_containers(this, provider, context, Some(seen)),
            S_OK
        );
        assert!(found.is_empty());
        close_container(this, container);
        close_provider(this, provider);
    }

    #[test]
    fn a_noncanonical_folder_does_not_remove_a_committed_save() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]),
            S_OK
        );
        let slot = container_dir(root, "Slot");
        for stray in ["v01", "v001", "v+1", "v0", "v02"] {
            std::fs::create_dir(slot.join(stray)).unwrap();
        }
        assert_eq!(state(root), old_state());
        assert!(slot.join("v1").is_dir());
        for stray in ["v01", "v001", "v+1", "v0", "v02"] {
            assert!(slot.join(stray).exists(), "{stray} was removed");
        }
    }

    #[test]
    fn an_unreadable_newer_version_does_not_cost_the_save() {
        type Make = fn(&Path);
        let strays: [(&str, Make); 5] = [
            ("empty folder", |p| std::fs::create_dir(p).unwrap()),
            ("file", |p| std::fs::write(p, b"not a version").unwrap()),
            ("broken manifest", |p| {
                std::fs::create_dir(p).unwrap();
                std::fs::write(p.join(MANIFEST), [9, 0, 0, 0, b'x']).unwrap();
            }),
            ("missing blob", |p| {
                std::fs::create_dir(p).unwrap();
                std::fs::write(p.join(MANIFEST), manifest("Slot", "two", &["a", "b"])).unwrap();
                std::fs::write(p.join("0"), b"new a").unwrap();
            }),
            ("directory in a blob's place", |p| {
                std::fs::create_dir(p).unwrap();
                std::fs::write(p.join(MANIFEST), manifest("Slot", "two", &["a", "b"])).unwrap();
                std::fs::write(p.join("0"), b"new a").unwrap();
                std::fs::create_dir(p.join("1")).unwrap();
            }),
        ];
        for (what, make) in strays {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            assert_eq!(
                update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]),
                S_OK
            );
            let slot = container_dir(root, "Slot");
            make(&slot.join("v2"));

            assert_eq!(
                containers(root),
                [("Slot".into(), slot.clone())],
                "{what}: listing"
            );
            assert!(
                slot.join("v1/1").is_file(),
                "{what}: listing discarded old b"
            );
            assert_eq!(state(root), old_state(), "{what}: read");
            assert!(slot.join("v1").is_dir(), "{what}: v1 was removed");

            assert_eq!(
                update(root, "two", &[("a", Some("new a"))]),
                S_OK,
                "{what}: update"
            );
            let blobs = vec![("a".into(), "new a".into()), ("b".into(), "old b".into())];
            let after = Some(("two".into(), blobs));
            assert_eq!(state(root), after, "{what}: after the update");
            assert!(
                slot.join("v3").is_dir(),
                "{what}: the update did not go above v2"
            );
            assert_eq!(
                std::fs::read(slot.join("v3/1")).unwrap(),
                b"old b",
                "{what}: the untouched blob changed"
            );
            assert_eq!(state(root), after, "{what}: second read");
        }
    }

    #[test]
    fn a_zero_byte_blob_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            update(root, "one", &[("a", Some("")), ("b", Some("old b"))]),
            S_OK
        );
        let slot = container_dir(root, "Slot");
        let blobs = vec![("a".into(), String::new()), ("b".into(), "old b".into())];
        assert_eq!(state(root), Some(("one".into(), blobs.clone())));
        let v2 = slot.join("v2");
        std::fs::create_dir(&v2).unwrap();
        std::fs::write(v2.join(MANIFEST), manifest("Slot", "two", &["a", "b"])).unwrap();
        std::fs::write(v2.join("0"), b"").unwrap();
        std::fs::write(v2.join("1"), b"").unwrap();
        assert_eq!(
            state(root),
            Some((
                "two".into(),
                vec![("a".into(), String::new()), ("b".into(), String::new())]
            ))
        );
        assert!(
            !slot.join("v1").exists(),
            "the older version was not cleaned up"
        );
    }

    #[test]
    fn a_failed_check_of_a_newer_version_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]),
            S_OK
        );
        let slot = container_dir(root, "Slot");
        let v2 = slot.join("v2");
        std::fs::create_dir(&v2).unwrap();
        std::fs::write(v2.join(MANIFEST), manifest("Slot", "two", &["a", "b"])).unwrap();
        std::fs::write(v2.join("0"), b"new a").unwrap();
        std::fs::copy(slot.join("v1/1"), v2.join("1")).unwrap();
        let c = Provider { root: root.into() }.container("Slot");
        OPEN_FAILS.with(|f| f.set(true));
        let listed = containers(root);
        let read_failed = read(&c, None).err();
        let update_failed = update(root, "three", &[("a", Some("newer a"))]);
        OPEN_FAILS.with(|f| f.set(false));
        assert!(
            listed.is_empty(),
            "a failed check still listed the container"
        );
        assert_eq!(read_failed, Some(NO_ACCESS));
        assert_ne!(update_failed, S_OK);
        assert!(slot.join("v1").is_dir(), "v1 was removed");
        assert!(slot.join("v2").is_dir(), "v2 was removed");
        assert!(!slot.join("v3").exists(), "an update was committed");
        assert_eq!(
            state(root),
            Some((
                "two".into(),
                vec![("a".into(), "new a".into()), ("b".into(), "old b".into())]
            ))
        );
    }

    #[test]
    fn all_versions_incomplete_are_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]),
            S_OK
        );
        let slot = container_dir(root, "Slot");
        let v2 = slot.join("v2");
        std::fs::create_dir(&v2).unwrap();
        std::fs::write(v2.join(MANIFEST), manifest("Slot", "two", &["a", "b"])).unwrap();
        std::fs::write(v2.join("0"), b"new a").unwrap();
        std::fs::remove_file(slot.join("v1/1")).unwrap();

        let c = Provider { root: root.into() }.container("Slot");
        assert!(containers(root).is_empty());
        assert_eq!(read(&c, None).err(), Some(NO_ACCESS));
        assert_ne!(update(root, "three", &[("a", Some("x"))]), S_OK);
        assert!(slot.join("v1/0").is_file());
        assert!(v2.join("0").is_file());
        assert!(v2.join(MANIFEST).is_file());
        assert!(!slot.join("v3").exists());
    }

    #[test]
    fn no_readable_version_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(update(root, "one", &[("a", Some("old a"))]), S_OK);
        let slot = container_dir(root, "Slot");
        std::fs::write(slot.join("v1").join(MANIFEST), [1, 2, 3]).unwrap();
        let c = Provider { root: root.into() }.container("Slot");
        assert_eq!(read(&c, None).err(), Some(NO_ACCESS));
        assert_eq!(update(root, "two", &[("a", Some("new a"))]), NO_ACCESS);
        assert!(slot.join("v1").join("0").is_file());
        assert!(!slot.join("v2").exists());
    }

    #[test]
    fn an_older_version_that_cannot_be_removed_does_not_fail_the_saves_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(update(root, "one", &[("a", Some("first a"))]), S_OK);
        let slot = container_dir(root, "Slot");
        let v2 = slot.join("v2");
        std::fs::create_dir(&v2).unwrap();
        std::fs::write(v2.join(MANIFEST), manifest("Slot", "two", &["a"])).unwrap();
        std::fs::write(v2.join("0"), b"second a").unwrap();
        set_mode(&slot.join("v1"), 0o555);
        assert!(std::fs::remove_file(slot.join("v1/0")).is_err(), "the mode did not refuse the removal (run as root?)");
        assert_eq!(update(root, "three", &[("a", Some("third a"))]), S_OK);
        assert_eq!(
            state(root),
            Some(("three".into(), vec![("a".into(), "third a".into())]))
        );
        assert!(slot.join("v1/0").exists(), "the held file is still there");
        set_mode(&slot.join("v1"), 0o755);
        assert_eq!(update(root, "four", &[("a", Some("fourth a"))]), S_OK);
        assert_eq!(
            state(root),
            Some(("four".into(), vec![("a".into(), "fourth a".into())]))
        );
        let versions = std::fs::read_dir(&slot).unwrap().flatten();
        let versions = versions.filter(|e| e.file_name().to_string_lossy().starts_with('v'));
        assert_eq!(versions.count(), 1);
    }

    #[test]
    fn a_kept_blob_past_the_link_limit_is_copied() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]),
            S_OK
        );
        let old_b = container_dir(root, "Slot").join("v1").join("1");

        LINKS_FAILED.with(|n| n.set(0));
        LINK_FAILS.with(|f| f.set(true));
        let updated = update(root, "two", &[("a", Some("new a"))]);
        LINK_FAILS.with(|f| f.set(false));
        assert_eq!(updated, S_OK);
        assert_eq!(LINKS_FAILED.with(std::cell::Cell::get), 1);

        let new = (
            "two".into(),
            vec![("a".into(), "new a".into()), ("b".into(), "old b".into())],
        );
        assert_eq!(state(root), Some(new));
        assert!(!old_b.exists());
    }

    #[test]
    fn an_old_layout_blob_that_cannot_be_read_waits_for_a_later_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join(file_name("Slot"));
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join(".display"), "one").unwrap();
        std::fs::write(old.join(file_name("a")), "old a").unwrap();
        std::fs::write(old.join(file_name("b")), "old b").unwrap();
        refuse_reading(&old.join(file_name("b")));
        assert!(
            containers(dir.path()).is_empty(),
            "converted while a blob is held"
        );
        assert!(old.join(file_name("b")).exists());
        set_mode(&old.join(file_name("b")), 0o644);
        let found = containers(dir.path());
        assert_eq!(state(dir.path()), old_state());
        assert_eq!(found.len(), 1);
        assert!(!old.exists(), "the old folder goes once converted");
    }

    #[test]
    fn a_blob_held_without_sharing_keeps_the_older_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]),
            S_OK
        );
        let slot = container_dir(root, "Slot");
        let v2 = slot.join("v2");
        std::fs::create_dir(&v2).unwrap();
        std::fs::write(v2.join(MANIFEST), manifest("Slot", "two", &["a", "b"])).unwrap();
        std::fs::copy(slot.join("v1/0"), v2.join("0")).unwrap();
        std::fs::write(v2.join("1"), b"new b").unwrap();
        refuse_reading(&slot.join("v2/1"));
        let listed = containers(root);
        let c = Provider { root: root.into() }.container("Slot");
        let read_failed = read(&c, None).err();
        assert!(slot.join("v1").is_dir(), "v1 was removed while v2 was held");
        set_mode(&slot.join("v2/1"), 0o644);
        assert!(listed.is_empty(), "a held blob still listed the container");
        assert_eq!(read_failed, Some(NO_ACCESS));
        assert_eq!(
            state(root),
            Some((
                "two".into(),
                vec![("a".into(), "old a".into()), ("b".into(), "new b".into())]
            ))
        );
    }

    fn write_version(root: &Path, name: &str, number: u64) {
        let v = container_dir(root, name).join(format!("v{number}"));
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join(MANIFEST), manifest(name, "display", &["a"])).unwrap();
        std::fs::write(v.join("0"), b"blob").unwrap();
    }

    #[test]
    fn enumeration_lists_each_container_once_and_keeps_only_its_newest_version() {
        let dir = tempfile::tempdir().unwrap();
        let names = ["Container0", "Container1", "Container2"];
        for name in names {
            for number in 1..=3 {
                write_version(dir.path(), name, number);
            }
        }
        let found = containers(dir.path());
        assert_eq!(found.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), names);
        for (name, at) in &found {
            let kept = [1, 2, 3].map(|n| at.join(format!("v{n}")).exists());
            assert_eq!(kept, [false, false, true], "{name}");
        }
    }
}
