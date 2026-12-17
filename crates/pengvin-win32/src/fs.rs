
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]
#![allow(clippy::too_many_arguments)]

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, OsStr, OsString, c_char, c_void};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use pengvin_probe::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};


pub type HANDLE = *mut c_void;
pub type BOOL = i32;

pub const INVALID_HANDLE_VALUE: HANDLE = usize::MAX as HANDLE;
pub const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
pub const INVALID_SET_FILE_POINTER: u32 = u32::MAX;
pub const INVALID_FILE_SIZE: u32 = u32::MAX;
pub const INFINITE: u32 = u32::MAX;
pub const MAX_PATH: usize = 260;

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_PATH_NOT_FOUND: u32 = 3;
pub const ERROR_TOO_MANY_OPEN_FILES: u32 = 4;
pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_INVALID_HANDLE: u32 = 6;
pub const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
pub const ERROR_NO_MORE_FILES: u32 = 18;
pub const ERROR_SHARING_VIOLATION: u32 = 32;
pub const ERROR_HANDLE_EOF: u32 = 38;
pub const ERROR_FILE_EXISTS: u32 = 80;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_DISK_FULL: u32 = 112;
pub const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub const ERROR_INVALID_NAME: u32 = 123;
pub const ERROR_DIR_NOT_EMPTY: u32 = 145;
pub const ERROR_ALREADY_EXISTS: u32 = 183;
pub const ERROR_FILENAME_EXCED_RANGE: u32 = 206;
pub const ERROR_MORE_DATA: u32 = 234;
pub const ERROR_WAIT_TIMEOUT: u32 = 258;
pub const ERROR_DIRECTORY: u32 = 267;
pub const ERROR_IO_PENDING: u32 = 997;
pub const ERROR_NOT_FOUND: u32 = 1168;

const STATUS_SUCCESS: usize = 0;
const STATUS_END_OF_FILE: usize = 0xC000_0011;

pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
pub const GENERIC_EXECUTE: u32 = 0x2000_0000;
pub const GENERIC_ALL: u32 = 0x1000_0000;
pub const FILE_READ_DATA: u32 = 0x0001;
pub const FILE_WRITE_DATA: u32 = 0x0002;
pub const FILE_APPEND_DATA: u32 = 0x0004;
pub const FILE_READ_ATTRIBUTES: u32 = 0x0080;
pub const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
pub const DELETE: u32 = 0x0001_0000;

pub const CREATE_NEW: u32 = 1;
pub const CREATE_ALWAYS: u32 = 2;
pub const OPEN_EXISTING: u32 = 3;
pub const OPEN_ALWAYS: u32 = 4;
pub const TRUNCATE_EXISTING: u32 = 5;

pub const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x0000_0020;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
pub const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x0000_0100;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

pub const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
pub const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
pub const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
pub const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
pub const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
pub const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
pub const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

pub const FILE_TYPE_UNKNOWN: u32 = 0;
pub const FILE_TYPE_DISK: u32 = 1;
pub const FILE_TYPE_CHAR: u32 = 2;
pub const FILE_TYPE_PIPE: u32 = 3;

pub const FILE_BEGIN: u32 = 0;
pub const FILE_CURRENT: u32 = 1;
pub const FILE_END: u32 = 2;

pub const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
pub const MOVEFILE_COPY_ALLOWED: u32 = 0x0000_0002;

pub const COPY_FILE_FAIL_IF_EXISTS: u32 = 0x0000_0001;
pub const SYMBOLIC_LINK_FLAG_DIRECTORY: u32 = 0x1;
pub const SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE: u32 = 0x2;

pub const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
pub const PIPE_READMODE_MESSAGE: u32 = 0x0000_0002;
pub const PIPE_WAIT: u32 = 0x0000_0000;
pub const PIPE_NOWAIT: u32 = 0x0000_0001;

pub const GetFileExInfoStandard: i32 = 0;

pub const FileBasicInfo: i32 = 0;
pub const FileStandardInfo: i32 = 1;
pub const FileNameInfo: i32 = 2;
pub const FileDispositionInfo: i32 = 4;
pub const FileEndOfFileInfo: i32 = 6;

pub const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
pub const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
pub const STD_ERROR_HANDLE: u32 = (-12i32) as u32;

// Windows FILETIME ticks (100 ns) between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;


#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FILETIME {
    pub dwLowDateTime: u32,
    pub dwHighDateTime: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WIN32_FILE_ATTRIBUTE_DATA {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BY_HANDLE_FILE_INFORMATION {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub dwVolumeSerialNumber: u32,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub nNumberOfLinks: u32,
    pub nFileIndexHigh: u32,
    pub nFileIndexLow: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WIN32_FIND_DATAW {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub dwReserved0: u32,
    pub dwReserved1: u32,
    pub cFileName: [u16; MAX_PATH],
    pub cAlternateFileName: [u16; 14],
}

impl Default for WIN32_FIND_DATAW {
    fn default() -> Self {
        // SAFETY: plain integer fields; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WIN32_FIND_DATAA {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub dwReserved0: u32,
    pub dwReserved1: u32,
    pub cFileName: [u8; MAX_PATH],
    pub cAlternateFileName: [u8; 14],
}

impl Default for WIN32_FIND_DATAA {
    fn default() -> Self {
        // SAFETY: plain integer fields; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OVERLAPPED_0_0 {
    pub Offset: u32,
    pub OffsetHigh: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union OVERLAPPED_0 {
    pub Anonymous: OVERLAPPED_0_0,
    pub Pointer: *mut c_void,
}

impl Default for OVERLAPPED_0 {
    fn default() -> Self {
        Self {
            Anonymous: OVERLAPPED_0_0::default(),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OVERLAPPED {
    pub Internal: usize,
    pub InternalHigh: usize,
    pub Anonymous: OVERLAPPED_0,
    pub hEvent: HANDLE,
}

impl Default for OVERLAPPED {
    fn default() -> Self {
        // SAFETY: plain integers and raw pointers; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OVERLAPPED_ENTRY {
    pub lpCompletionKey: usize,
    pub lpOverlapped: *mut OVERLAPPED,
    pub Internal: usize,
    pub dwNumberOfBytesTransferred: u32,
}

impl Default for OVERLAPPED_ENTRY {
    fn default() -> Self {
        // SAFETY: plain integers and raw pointers; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CREATEFILE2_EXTENDED_PARAMETERS {
    pub dwSize: u32,
    pub dwFileAttributes: u32,
    pub dwFileFlags: u32,
    pub dwSecurityQosFlags: u32,
    pub lpSecurityAttributes: *mut c_void,
    pub hTemplateFile: HANDLE,
}

impl Default for CREATEFILE2_EXTENDED_PARAMETERS {
    fn default() -> Self {
        // SAFETY: plain integers and raw pointers; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FILE_BASIC_INFO {
    pub CreationTime: i64,
    pub LastAccessTime: i64,
    pub LastWriteTime: i64,
    pub ChangeTime: i64,
    pub FileAttributes: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FILE_STANDARD_INFO {
    pub AllocationSize: i64,
    pub EndOfFile: i64,
    pub NumberOfLinks: u32,
    pub DeletePending: u8,
    pub Directory: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FILE_DISPOSITION_INFO {
    pub DeleteFile: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FILE_END_OF_FILE_INFO {
    pub EndOfFile: i64,
}


pub fn last_error() -> u32 {
    crate::thread::last_error()
}

pub fn set_last_error(code: u32) {
    crate::thread::set_last_error(code);
}

pub fn errno_to_win32(errno: i32) -> u32 {
    match errno {
        0 => ERROR_SUCCESS,
        libc::ENOENT => ERROR_FILE_NOT_FOUND,
        libc::ENOTDIR => ERROR_PATH_NOT_FOUND,
        libc::EACCES | libc::EPERM | libc::EROFS | libc::EISDIR => ERROR_ACCESS_DENIED,
        libc::EEXIST => ERROR_ALREADY_EXISTS,
        libc::EBADF => ERROR_INVALID_HANDLE,
        libc::ENOMEM => ERROR_NOT_ENOUGH_MEMORY,
        libc::EMFILE | libc::ENFILE => ERROR_TOO_MANY_OPEN_FILES,
        libc::EINVAL => ERROR_INVALID_PARAMETER,
        libc::ENOSPC | libc::EDQUOT => ERROR_DISK_FULL,
        libc::ENOTEMPTY => ERROR_DIR_NOT_EMPTY,
        libc::ENAMETOOLONG => ERROR_FILENAME_EXCED_RANGE,
        libc::ETIMEDOUT => ERROR_WAIT_TIMEOUT,
        _ => ERROR_INVALID_PARAMETER,
    }
}

pub fn io_error_to_win32(error: &io::Error) -> u32 {
    if let Some(code) = error.raw_os_error() {
        return errno_to_win32(code);
    }
    match error.kind() {
        io::ErrorKind::NotFound => ERROR_FILE_NOT_FOUND,
        io::ErrorKind::PermissionDenied => ERROR_ACCESS_DENIED,
        io::ErrorKind::AlreadyExists => ERROR_ALREADY_EXISTS,
        io::ErrorKind::InvalidInput => ERROR_INVALID_PARAMETER,
        io::ErrorKind::TimedOut => ERROR_WAIT_TIMEOUT,
        io::ErrorKind::UnexpectedEof => ERROR_HANDLE_EOF,
        _ => ERROR_INVALID_PARAMETER,
    }
}


/// `Z:` defaults to `/` (matching Wine) unless remounted with [`mount_at`].
static DRIVES: LazyLock<Mutex<HashMap<char, PathBuf>>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    map.insert('Z', PathBuf::from("/"));
    Mutex::new(map)
});

fn drives() -> MutexGuard<'static, HashMap<char, PathBuf>> {
    DRIVES.lock().unwrap_or_else(|e| e.into_inner())
}

fn canonical_root(root: &Path) -> PathBuf {
    let base = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    };
    let abs = std::path::absolute(base).unwrap_or_else(|_| base.to_owned());
    let bytes = abs.as_os_str().as_bytes();
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    PathBuf::from(OsStr::from_bytes(&bytes[..end]))
}

pub fn mount(root: &Path) -> Option<char> {
    let root = canonical_root(root);
    let mut table = drives();
    if let Some((&letter, _)) = table.iter().find(|(_, r)| **r == root) {
        return Some(letter);
    }
    let letter = (b'D'..=b'Z')
        .rev()
        .map(char::from)
        .find(|l| !table.contains_key(l))?;
    table.insert(letter, root);
    Some(letter)
}

pub fn mount_at(letter: char, root: &Path) {
    let letter = letter.to_ascii_uppercase();
    if !letter.is_ascii_uppercase() {
        return;
    }
    let root = canonical_root(root);
    drives().insert(letter, root);
}

pub fn unmount(letter: char) -> Option<PathBuf> {
    drives().remove(&letter.to_ascii_uppercase())
}

pub fn drive_root(letter: char) -> Option<PathBuf> {
    drives().get(&letter.to_ascii_uppercase()).cloned()
}

pub fn logical_drives_mask() -> u32 {
    let table = drives();
    let mut mask = 0u32;
    for &letter in table.keys() {
        if let Some(bit) = (letter as u32).checked_sub('A' as u32)
            && bit < 26
        {
            mask |= 1u32 << bit;
        }
    }
    mask
}

const DIR_CACHE_CAP: usize = 4096;

#[cfg(test)]
static DIR_CACHE_SCANS: LazyLock<Mutex<HashMap<PathBuf, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct CachedDir {
    /// Any lookup against a cached directory whose `mtime` still matches is
    /// authoritative for both positive hits and negative misses.
    mtime: (i64, i64),
    entries: HashMap<String, OsString>,
}

struct DirCache {
    entries: HashMap<PathBuf, CachedDir>,
}

impl DirCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    fn invalidate(&mut self, dir: &Path) {
        self.entries.remove(dir);
    }

    fn insert(&mut self, dir: PathBuf, cached: CachedDir) {
        if self.entries.len() >= DIR_CACHE_CAP && !self.entries.contains_key(&dir) {
            self.entries.clear();
        }
        self.entries.insert(dir, cached);
    }
}

static DIR_CACHE: LazyLock<Mutex<DirCache>> = LazyLock::new(|| Mutex::new(DirCache::new()));

fn dir_mtime(dir: &Path) -> Option<(i64, i64)> {
    let meta = std::fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    Some((meta.mtime(), meta.mtime_nsec()))
}

fn lookup_dir_entry(dir: &Path, component: &str) -> Option<OsString> {
    let mtime = dir_mtime(dir)?;
    let key = component.to_lowercase();

    {
        let cache = DIR_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.entries.get(dir)
            && cached.mtime == mtime
        {
            return cached.entries.get(&key).cloned();
        }
    }

    // Scan outside the global cache mutex.
    #[cfg(test)]
    {
        *DIR_CACHE_SCANS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(dir.to_owned())
            .or_insert(0) += 1;
    }
    let mut map = HashMap::new();
    let rd = std::fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_lowercase();
        map.entry(lower).or_insert(name);
    }
    let found = map.get(&key).cloned();
    // Re-read mtime after scanning so a concurrent mutation during `read_dir`
    // is not cached under a stale timestamp.
    let mtime_after = dir_mtime(dir).unwrap_or(mtime);
    if mtime_after == mtime {
        DIR_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(
            dir.to_owned(),
            CachedDir {
                mtime,
                entries: map,
            },
        );
    }
    found
}

pub fn invalidate_parent_cache(path: &Path) {
    if let Some(parent) = path.parent() {
        DIR_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .invalidate(parent);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    Existing,
    /// Parent directories must exist (resolved case-insensitively); the final
    /// leaf resolves to an existing case-variant if present, else keeps the
    /// caller's casing.
    Create,
}

/// `..` never escapes past `anchor_root`.
fn parse_win_path(raw: &str) -> Result<(PathBuf, Vec<String>), u32> {
    if raw.is_empty() {
        return Err(ERROR_PATH_NOT_FOUND);
    }
    let s = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\??\"))
        .or_else(|| raw.strip_prefix(r"\\.\"))
        .unwrap_or(raw);

    let bytes = s.as_bytes();
    let (anchor, tail) = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        let root = drive_root(letter).ok_or(ERROR_PATH_NOT_FOUND)?;
        (root, &s[2..])
    } else if let Some(rest) = s.strip_prefix('/') {
        (PathBuf::from("/"), rest)
    } else if let Some(rest) = s.strip_prefix('\\') {
        (PathBuf::from("/"), rest)
    } else {
        let cwd = std::env::current_dir().map_err(|e| io_error_to_win32(&e))?;
        (cwd, s)
    };

    let mut parts: Vec<String> = Vec::new();
    for seg in tail.split(['\\', '/']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other.to_owned()),
        }
    }
    Ok((anchor, parts))
}

/// The one settings shadow installed before the title starts. In a normal run path resolution
/// checks an empty slot without taking a lock or doing any extra filesystem work.
static SHADOW: std::sync::OnceLock<Shadow> = std::sync::OnceLock::new();

struct Shadow {
    original: PathBuf,
    copy: PathBuf,
}

impl Shadow {
    fn maps(&self, host: &Path) -> bool {
        host == self.original || host.canonicalize().is_ok_and(|path| path == self.original)
    }
}

/// Install an existing file as the title's private copy, including for aliases of `from`.
pub fn redirect(from: &Path, to: &Path) -> io::Result<()> {
    let shadow = Shadow { original: from.canonicalize()?, copy: to.canonicalize()? };
    if shadow.original == shadow.copy {
        return Err(io::Error::other("the shadow names the original file"));
    }
    SHADOW.set(shadow).map_err(|_| io::Error::other("a settings shadow is already installed"))
}

pub fn resolve_path(win_path: &str, mode: ResolveMode) -> Result<PathBuf, u32> {
    resolve_with(win_path, mode, SHADOW.get())
}

fn resolve_with(win_path: &str, mode: ResolveMode, shadow: Option<&Shadow>) -> Result<PathBuf, u32> {
    let host = resolve_on_disk(win_path, mode)?;
    if let Some(shadow) = shadow.filter(|s| s.maps(&host)) {
        if mode == ResolveMode::Existing && !shadow.copy.exists() {
            return Err(ERROR_FILE_NOT_FOUND);
        }
        return Ok(shadow.copy.clone());
    }
    Ok(host)
}

fn resolve_on_disk(win_path: &str, mode: ResolveMode) -> Result<PathBuf, u32> {
    let (anchor, parts) = parse_win_path(win_path)?;
    if parts.is_empty() {
        return if anchor.exists() {
            Ok(anchor)
        } else {
            Err(ERROR_PATH_NOT_FOUND)
        };
    }

    let mut exact = anchor.clone();
    for part in &parts {
        exact.push(part);
    }
    if exact.symlink_metadata().is_ok() {
        return Ok(exact);
    }

    let mut cur = anchor;
    let last_idx = parts.len() - 1;
    for (idx, part) in parts.iter().enumerate() {
        let direct = cur.join(part);
        if direct.symlink_metadata().is_ok() {
            cur = direct;
            continue;
        }
        let found = lookup_dir_entry(&cur, part);
        if let Some(actual) = found {
            cur.push(actual);
            continue;
        }
        if idx == last_idx && mode == ResolveMode::Create {
            if !cur.is_dir() {
                return Err(ERROR_PATH_NOT_FOUND);
            }
            cur.push(part);
            return Ok(cur);
        }
        // Missing intermediate component -> PATH_NOT_FOUND; missing leaf -> FILE_NOT_FOUND.
        return Err(if idx < last_idx {
            ERROR_PATH_NOT_FOUND
        } else {
            ERROR_FILE_NOT_FOUND
        });
    }
    Ok(cur)
}

/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated UTF-16 string.
pub unsafe fn wide_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller promises NUL-terminated UTF-16.
    let slice = unsafe {
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(ptr, len)
    };
    Some(String::from_utf16_lossy(slice))
}

/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated C string.
pub unsafe fn narrow_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller promises NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    Some(match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    })
}

pub fn host_to_win_path(path: &Path) -> String {
    let table = drives();
    let mut best: Option<(char, usize, &Path)> = None;
    for (&letter, root) in table.iter() {
        if let Ok(rel) = path.strip_prefix(root) {
            let root_len = root.as_os_str().as_bytes().len();
            if best.is_none_or(|(_, len, _)| root_len > len) {
                best = Some((letter, root_len, rel));
            }
        }
    }
    if let Some((letter, _, rel)) = best {
        let tail = rel.to_string_lossy().replace('/', "\\");
        if tail.is_empty() {
            format!("{letter}:\\")
        } else {
            format!("{letter}:\\{tail}")
        }
    } else {
        let s = path.to_string_lossy().replace('/', "\\");
        format!("Z:{s}")
    }
}


struct StdHandle(RawFd);

static STD_IN_HANDLE: LazyLock<usize> = LazyLock::new(|| {
    crate::sync::register_external_handle(Arc::new(StdHandle(libc::STDIN_FILENO)))
        .unwrap_or(INVALID_HANDLE_VALUE) as usize
});
static STD_OUT_HANDLE: LazyLock<usize> = LazyLock::new(|| {
    crate::sync::register_external_handle(Arc::new(StdHandle(libc::STDOUT_FILENO)))
        .unwrap_or(INVALID_HANDLE_VALUE) as usize
});
static STD_ERR_HANDLE: LazyLock<usize> = LazyLock::new(|| {
    crate::sync::register_external_handle(Arc::new(StdHandle(libc::STDERR_FILENO)))
        .unwrap_or(INVALID_HANDLE_VALUE) as usize
});

struct CompletionPacket {
    key: usize,
    overlapped: *mut OVERLAPPED,
    bytes: u32,
}

// SAFETY: `overlapped` is a caller-owned pointer passed through IOCP, matching
// Win32's cross-thread IOCP completion semantics.
unsafe impl Send for CompletionPacket {}

struct Iocp {
    queue: Mutex<VecDeque<CompletionPacket>>,
    ready: Condvar,
}

impl Iocp {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
        })
    }

    fn post(&self, packet: CompletionPacket) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(packet);
        self.ready.notify_one();
    }

    fn pop(&self, timeout_ms: u32) -> Option<CompletionPacket> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pkt) = q.pop_front() {
            return Some(pkt);
        }
        if timeout_ms == 0 {
            return None;
        }
        if timeout_ms == INFINITE {
            loop {
                q = self.ready.wait(q).unwrap_or_else(|e| e.into_inner());
                if let Some(pkt) = q.pop_front() {
                    return Some(pkt);
                }
            }
        }
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, result) = self
                .ready
                .wait_timeout(q, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
            if let Some(pkt) = q.pop_front() {
                return Some(pkt);
            }
            if result.timed_out() {
                return None;
            }
        }
    }

    fn pop_many(&self, max: usize, timeout_ms: u32) -> Vec<CompletionPacket> {
        let mut out = Vec::new();
        if max == 0 {
            return out;
        }
        let Some(first) = self.pop(timeout_ms) else {
            return out;
        };
        out.push(first);
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        while out.len() < max {
            let Some(pkt) = q.pop_front() else {
                break;
            };
            out.push(pkt);
        }
        out
    }
}

struct OpenFile {
    file: File,
    path: PathBuf,
    is_dir: bool,
    delete_on_close: AtomicBool,
    iocp: Mutex<Option<(Arc<Iocp>, usize)>>,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        if self.delete_on_close.load(Ordering::Acquire) {
            if self.is_dir {
                let _ = std::fs::remove_dir(&self.path);
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
            invalidate_parent_cache(&self.path);
        }
    }
}

struct FindEntry {
    name: OsString,
    meta: Metadata,
}

struct FindHandle {
    entries: Vec<FindEntry>,
    index: usize,
}

fn register_file_handle(open: OpenFile) -> HANDLE {
    match crate::sync::register_external_handle(Arc::new(open)) {
        Some(h) => h,
        None => {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            INVALID_HANDLE_VALUE
        }
    }
}

fn register_iocp_handle(port: Arc<Iocp>) -> HANDLE {
    match crate::sync::register_external_handle(port) {
        Some(h) => h,
        None => {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            std::ptr::null_mut()
        }
    }
}

fn register_find_handle(find: FindHandle) -> HANDLE {
    match crate::sync::register_external_handle(Arc::new(Mutex::new(find))) {
        Some(h) => h,
        None => {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            INVALID_HANDLE_VALUE
        }
    }
}

pub fn is_fs_handle(handle: HANDLE) -> bool {
    std_fd(handle).is_some()
        || get_file(handle).is_some()
        || get_iocp(handle).is_some()
        || get_find(handle).is_some()
}

fn get_file(handle: HANDLE) -> Option<Arc<OpenFile>> {
    crate::sync::lookup_external_handle::<OpenFile>(handle)
}

fn get_iocp(handle: HANDLE) -> Option<Arc<Iocp>> {
    crate::sync::lookup_external_handle::<Iocp>(handle)
}

fn get_find(handle: HANDLE) -> Option<Arc<Mutex<FindHandle>>> {
    crate::sync::lookup_external_handle::<Mutex<FindHandle>>(handle)
}

fn std_fd(handle: HANDLE) -> Option<RawFd> {
    crate::sync::lookup_external_handle::<StdHandle>(handle).map(|s| s.0)
}

pub fn take_std_file(handle: HANDLE) -> Option<File> {
    let arc = get_file(handle)?;
    let cloned = arc.file.try_clone().ok()?;
    drop(arc);
    crate::sync::CloseHandle(handle);
    Some(cloned)
}

pub fn open_std_file_read(win_path: &str) -> Result<File, u32> {
    let host = resolve_path(win_path, ResolveMode::Existing)?;
    File::open(&host).map_err(|e| io_error_to_win32(&e))
}


fn unix_timespec_to_filetime(secs: i64, nsecs: i64) -> FILETIME {
    let ticks = secs
        .saturating_mul(10_000_000)
        .saturating_add(nsecs / 100)
        .saturating_add(FILETIME_UNIX_EPOCH as i64);
    let ticks = ticks.max(0) as u64;
    FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    }
}

fn filetime_to_timespec(ft: FILETIME) -> libc::timespec {
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    if ticks <= FILETIME_UNIX_EPOCH {
        return libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
    }
    let delta = ticks - FILETIME_UNIX_EPOCH;
    libc::timespec {
        tv_sec: (delta / 10_000_000) as libc::time_t,
        tv_nsec: ((delta % 10_000_000) * 100) as libc::c_long,
    }
}

fn filetime_to_i64(ft: FILETIME) -> i64 {
    ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i64
}

fn metadata_attributes(meta: &Metadata, name: Option<&OsStr>) -> u32 {
    let mut attrs = 0u32;
    if meta.is_dir() {
        attrs |= FILE_ATTRIBUTE_DIRECTORY;
    }
    if meta.file_type().is_symlink() {
        attrs |= FILE_ATTRIBUTE_REPARSE_POINT;
    }
    if meta.permissions().readonly() && !meta.is_dir() {
        attrs |= FILE_ATTRIBUTE_READONLY;
    }
    if let Some(n) = name
        && n.as_bytes().starts_with(b".")
        && n != "."
        && n != ".."
    {
        attrs |= FILE_ATTRIBUTE_HIDDEN;
    }
    if attrs == 0 {
        attrs = FILE_ATTRIBUTE_NORMAL;
    }
    attrs
}

fn metadata_times(meta: &Metadata) -> (FILETIME, FILETIME, FILETIME) {
    let ctime = unix_timespec_to_filetime(meta.ctime(), meta.ctime_nsec());
    let atime = unix_timespec_to_filetime(meta.atime(), meta.atime_nsec());
    let mtime = unix_timespec_to_filetime(meta.mtime(), meta.mtime_nsec());
    (ctime, atime, mtime)
}

fn fill_find_data_w(entry: &FindEntry, out: &mut WIN32_FIND_DATAW) {
    *out = WIN32_FIND_DATAW::default();
    let (ctime, atime, mtime) = metadata_times(&entry.meta);
    let size = if entry.meta.is_dir() {
        0
    } else {
        entry.meta.len()
    };
    out.dwFileAttributes = metadata_attributes(&entry.meta, Some(&entry.name));
    out.ftCreationTime = ctime;
    out.ftLastAccessTime = atime;
    out.ftLastWriteTime = mtime;
    out.nFileSizeHigh = (size >> 32) as u32;
    out.nFileSizeLow = size as u32;
    let name_str = entry.name.to_string_lossy();
    for (slot, unit) in out.cFileName[..MAX_PATH - 1]
        .iter_mut()
        .zip(name_str.encode_utf16())
    {
        *slot = unit;
    }
}

fn fill_find_data_a(entry: &FindEntry, out: &mut WIN32_FIND_DATAA) {
    *out = WIN32_FIND_DATAA::default();
    let (ctime, atime, mtime) = metadata_times(&entry.meta);
    let size = if entry.meta.is_dir() {
        0
    } else {
        entry.meta.len()
    };
    out.dwFileAttributes = metadata_attributes(&entry.meta, Some(&entry.name));
    out.ftCreationTime = ctime;
    out.ftLastAccessTime = atime;
    out.ftLastWriteTime = mtime;
    out.nFileSizeHigh = (size >> 32) as u32;
    out.nFileSizeLow = size as u32;
    let bytes = entry.name.as_bytes();
    let n = bytes.len().min(MAX_PATH - 1);
    out.cFileName[..n].copy_from_slice(&bytes[..n]);
}

pub fn wildcard_matches(pattern: &str, name: &str) -> bool {
    if pattern == "*" || pattern == "*.*" {
        return true;
    }
    let pat: Vec<char> = pattern.to_lowercase().chars().collect();
    let txt: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    // Windows quirk: trailing `.*` matches a filename without an extension.
    while pi < pat.len() {
        if pat[pi] == '*' {
            pi += 1;
        } else if pat[pi] == '.' && pi + 1 < pat.len() && pat[pi + 1] == '*' && !txt.contains(&'.')
        {
            pi += 2;
        } else {
            break;
        }
    }
    pi == pat.len()
}


fn create_file_inner(path: &str, access: u32, disposition: u32, flags: u32) -> HANDLE {
    let want_read = access & (GENERIC_READ | GENERIC_ALL | FILE_READ_DATA) != 0;
    let want_write = access
        & (GENERIC_WRITE
            | GENERIC_ALL
            | FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_ATTRIBUTES
            | DELETE)
        != 0;
    let want_append = access & FILE_APPEND_DATA != 0
        && access & (GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA) == 0;

    let mode = match disposition {
        CREATE_NEW | CREATE_ALWAYS | OPEN_ALWAYS => ResolveMode::Create,
        OPEN_EXISTING | TRUNCATE_EXISTING => ResolveMode::Existing,
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            return INVALID_HANDLE_VALUE;
        }
    };

    let host = match resolve_path(path, mode) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return INVALID_HANDLE_VALUE;
        }
    };

    let existed = host.symlink_metadata().is_ok();
    let is_dir = existed && host.is_dir();

    if is_dir {
        if flags & FILE_FLAG_BACKUP_SEMANTICS == 0 {
            set_last_error(ERROR_ACCESS_DENIED);
            return INVALID_HANDLE_VALUE;
        }
        if !matches!(disposition, OPEN_EXISTING | OPEN_ALWAYS) {
            set_last_error(ERROR_ACCESS_DENIED);
            return INVALID_HANDLE_VALUE;
        }
        let mut opts = OpenOptions::new();
        opts.read(true).custom_flags(libc::O_DIRECTORY);
        match opts.open(&host) {
            Ok(file) => {
                set_last_error(if disposition == OPEN_ALWAYS {
                    ERROR_ALREADY_EXISTS
                } else {
                    ERROR_SUCCESS
                });
                return register_file_handle(OpenFile {
                    file,
                    path: host,
                    is_dir: true,
                    delete_on_close: AtomicBool::new(flags & FILE_FLAG_DELETE_ON_CLOSE != 0),
                    iocp: Mutex::new(None),
                });
            }
            Err(e) => {
                set_last_error(io_error_to_win32(&e));
                return INVALID_HANDLE_VALUE;
            }
        }
    }

    let mut opts = OpenOptions::new();
    // Attribute-only opens (access == 0) open read-only on Linux so fstat works.
    if want_write {
        opts.write(true);
        if want_read {
            opts.read(true);
        }
        if want_append {
            opts.append(true);
        }
    } else {
        opts.read(true);
    }

    match disposition {
        CREATE_NEW => {
            opts.create_new(true).write(true);
        }
        CREATE_ALWAYS => {
            opts.create(true).truncate(true).write(true);
        }
        OPEN_EXISTING => {}
        OPEN_ALWAYS => {
            if want_write || !existed {
                opts.create(true);
                if !want_write {
                    opts.write(true);
                }
            }
        }
        TRUNCATE_EXISTING => {
            if !want_write {
                set_last_error(ERROR_INVALID_PARAMETER);
                return INVALID_HANDLE_VALUE;
            }
            opts.truncate(true);
        }
        _ => unreachable!(),
    }

    if flags & FILE_FLAG_WRITE_THROUGH != 0 {
        opts.custom_flags(libc::O_SYNC);
    }

    match opts.open(&host) {
        Ok(file) => {
            if !existed {
                invalidate_parent_cache(&host);
            }
            if existed && matches!(disposition, CREATE_ALWAYS | OPEN_ALWAYS) {
                set_last_error(ERROR_ALREADY_EXISTS);
            } else {
                set_last_error(ERROR_SUCCESS);
            }
            register_file_handle(OpenFile {
                file,
                path: host,
                is_dir: false,
                delete_on_close: AtomicBool::new(flags & FILE_FLAG_DELETE_ON_CLOSE != 0),
                iocp: Mutex::new(None),
            })
        }
        Err(e) => {
            let code = if disposition == CREATE_NEW && e.kind() == io::ErrorKind::AlreadyExists {
                ERROR_FILE_EXISTS
            } else {
                io_error_to_win32(&e)
            };
            set_last_error(code);
            INVALID_HANDLE_VALUE
        }
    }
}

/// Note: Linux `open(2)` does not enforce Win32 `dwShareMode` sharing
/// conflicts, so `_dwShareMode` is intentionally ignored and
/// `ERROR_SHARING_VIOLATION` is not returned.
/// # Safety
/// `lpFileName` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn CreateFileW(
    lpFileName: *const u16,
    dwDesiredAccess: u32,
    _dwShareMode: u32,
    _lpSecurityAttributes: *const c_void,
    dwCreationDisposition: u32,
    dwFlagsAndAttributes: u32,
    _hTemplateFile: HANDLE,
) -> HANDLE {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    };
    create_file_inner(
        &path,
        dwDesiredAccess,
        dwCreationDisposition,
        dwFlagsAndAttributes,
    )
}

/// # Safety
/// `lpFileName` must be null or point to a NUL-terminated C string.
pub unsafe extern "win64" fn CreateFileA(
    lpFileName: *const c_char,
    dwDesiredAccess: u32,
    _dwShareMode: u32,
    _lpSecurityAttributes: *const c_void,
    dwCreationDisposition: u32,
    dwFlagsAndAttributes: u32,
    _hTemplateFile: HANDLE,
) -> HANDLE {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    };
    create_file_inner(
        &path,
        dwDesiredAccess,
        dwCreationDisposition,
        dwFlagsAndAttributes,
    )
}

/// # Safety
/// `lpFileName` must be null or point to a NUL-terminated UTF-16 string;
/// `pCreateExParams` must be null or point to a readable
/// [`CREATEFILE2_EXTENDED_PARAMETERS`].
pub unsafe extern "win64" fn CreateFile2(
    lpFileName: *const u16,
    dwDesiredAccess: u32,
    _dwShareMode: u32,
    dwCreationDisposition: u32,
    pCreateExParams: *const CREATEFILE2_EXTENDED_PARAMETERS,
) -> HANDLE {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    };
    let flags = if pCreateExParams.is_null() {
        0
    } else {
        // SAFETY: caller's promise.
        let p = unsafe { &*pCreateExParams };
        p.dwFileFlags | p.dwFileAttributes
    };
    create_file_inner(&path, dwDesiredAccess, dwCreationDisposition, flags)
}

fn reset_overlapped_event(h_event: HANDLE) {
    let raw = ((h_event as usize) & !1) as HANDLE;
    if !raw.is_null() {
        let _ = crate::sync::ResetEvent(raw);
    }
}

fn signal_overlapped_event(h_event: HANDLE) {
    let raw = ((h_event as usize) & !1) as HANDLE;
    if !raw.is_null() {
        let _ = crate::sync::SetEvent(raw);
    }
}

/// # Safety
/// `lpBuffer` must be writable for `nNumberOfBytesToRead` bytes; non-null
/// `lpNumberOfBytesRead` and `lpOverlapped` must be valid writable pointers.
pub unsafe extern "win64" fn ReadFile(
    hFile: HANDLE,
    lpBuffer: *mut c_void,
    nNumberOfBytesToRead: u32,
    lpNumberOfBytesRead: *mut u32,
    lpOverlapped: *mut OVERLAPPED,
) -> BOOL {
    if !lpNumberOfBytesRead.is_null() {
        // SAFETY: caller's promise.
        unsafe { *lpNumberOfBytesRead = 0 };
    }
    if lpBuffer.is_null() && nNumberOfBytesToRead > 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let len = nNumberOfBytesToRead as usize;
    // SAFETY: caller promises `lpBuffer` is writable for `len` bytes.
    let buf = if len == 0 {
        &mut [][..]
    } else {
        unsafe { std::slice::from_raw_parts_mut(lpBuffer.cast::<u8>(), len) }
    };
    // The kernel writes into the title's buffer: write-watched card pages are opened for it.
    let _opened = pengvin_linux::mem::dirty::open(lpBuffer as usize, len);

    if let Some(fd) = std_fd(hFile) {
        // SAFETY: valid POSIX stdio fd and writable buffer.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            set_last_error(io_error_to_win32(&io::Error::last_os_error()));
            return 0;
        }
        if !lpNumberOfBytesRead.is_null() {
            // SAFETY: caller's promise.
            unsafe { *lpNumberOfBytesRead = n as u32 };
        }
        set_last_error(ERROR_SUCCESS);
        return 1;
    }

    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };

    if !lpOverlapped.is_null() {
        // SAFETY: caller's promise.
        let ov = unsafe { &mut *lpOverlapped };
        let h_event = ov.hEvent;
        reset_overlapped_event(h_event);
        // SAFETY: reading Offset/OffsetHigh fields of the union.
        let offset = unsafe {
            (u64::from(ov.Anonymous.Anonymous.OffsetHigh) << 32)
                | u64::from(ov.Anonymous.Anonymous.Offset)
        };
        let read = {
            let _reading = pengvin_probe::waiting(pengvin_probe::Wait::Io, 0, 0);
            open.file.read_at(buf, offset)
        };
        match read {
            Ok(n) => {
                if n == 0 && len > 0 {
                    ov.Internal = STATUS_END_OF_FILE;
                    ov.InternalHigh = 0;
                    signal_overlapped_event(h_event);
                    set_last_error(ERROR_HANDLE_EOF);
                    return 0;
                }
                ov.Internal = STATUS_SUCCESS;
                ov.InternalHigh = n;
                if !lpNumberOfBytesRead.is_null() {
                    // SAFETY: caller's promise.
                    unsafe { *lpNumberOfBytesRead = n as u32 };
                }
                signal_overlapped_event(h_event);
                if (h_event as usize) & 1 == 0
                    && let Some((port, key)) =
                        open.iocp.lock().unwrap_or_else(|e| e.into_inner()).clone()
                {
                    port.post(CompletionPacket {
                        key,
                        overlapped: lpOverlapped,
                        bytes: n as u32,
                    });
                }
                set_last_error(ERROR_SUCCESS);
                1
            }
            Err(e) => {
                set_last_error(io_error_to_win32(&e));
                0
            }
        }
    } else {
        let read = {
            let _reading = pengvin_probe::waiting(pengvin_probe::Wait::Io, 0, 0);
            (&open.file).read(buf)
        };
        match read {
            Ok(n) => {
                if !lpNumberOfBytesRead.is_null() {
                    // SAFETY: caller's promise.
                    unsafe { *lpNumberOfBytesRead = n as u32 };
                }
                set_last_error(ERROR_SUCCESS);
                1
            }
            Err(e) => {
                set_last_error(io_error_to_win32(&e));
                0
            }
        }
    }
}

/// # Safety
/// `lpBuffer` must be readable for `nNumberOfBytesToWrite` bytes; non-null
/// `lpNumberOfBytesWritten` and `lpOverlapped` must be valid writable pointers.
pub unsafe extern "win64" fn WriteFile(
    hFile: HANDLE,
    lpBuffer: *const c_void,
    nNumberOfBytesToWrite: u32,
    lpNumberOfBytesWritten: *mut u32,
    lpOverlapped: *mut OVERLAPPED,
) -> BOOL {
    if !lpNumberOfBytesWritten.is_null() {
        // SAFETY: caller's promise.
        unsafe { *lpNumberOfBytesWritten = 0 };
    }
    if lpBuffer.is_null() && nNumberOfBytesToWrite > 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let len = nNumberOfBytesToWrite as usize;
    // SAFETY: caller promises `lpBuffer` is readable for `len` bytes.
    let buf = if len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(lpBuffer.cast::<u8>(), len) }
    };

    if let Some(fd) = std_fd(hFile) {
        // SAFETY: valid POSIX stdio fd and readable buffer.
        let n = unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) };
        if n < 0 {
            set_last_error(io_error_to_win32(&io::Error::last_os_error()));
            return 0;
        }
        if !lpNumberOfBytesWritten.is_null() {
            // SAFETY: caller's promise.
            unsafe { *lpNumberOfBytesWritten = n as u32 };
        }
        set_last_error(ERROR_SUCCESS);
        return 1;
    }

    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };

    if !lpOverlapped.is_null() {
        // SAFETY: caller's promise.
        let ov = unsafe { &mut *lpOverlapped };
        let h_event = ov.hEvent;
        reset_overlapped_event(h_event);
        // SAFETY: reading Offset/OffsetHigh fields of the union.
        let (off_lo, off_hi) = unsafe {
            (
                ov.Anonymous.Anonymous.Offset,
                ov.Anonymous.Anonymous.OffsetHigh,
            )
        };
        let res = if off_lo == u32::MAX && off_hi == u32::MAX {
            // Win32 convention: Offset == 0xFFFF_FFFF_FFFF_FFFF appends to EOF.
            let end = open.file.metadata().map(|m| m.len());
            end.and_then(|pos| open.file.write_at(buf, pos))
        } else {
            let offset = (u64::from(off_hi) << 32) | u64::from(off_lo);
            open.file.write_at(buf, offset)
        };
        match res {
            Ok(n) => {
                ov.Internal = STATUS_SUCCESS;
                ov.InternalHigh = n;
                if !lpNumberOfBytesWritten.is_null() {
                    // SAFETY: caller's promise.
                    unsafe { *lpNumberOfBytesWritten = n as u32 };
                }
                signal_overlapped_event(h_event);
                if (h_event as usize) & 1 == 0
                    && let Some((port, key)) =
                        open.iocp.lock().unwrap_or_else(|e| e.into_inner()).clone()
                {
                    port.post(CompletionPacket {
                        key,
                        overlapped: lpOverlapped,
                        bytes: n as u32,
                    });
                }
                set_last_error(ERROR_SUCCESS);
                1
            }
            Err(e) => {
                set_last_error(io_error_to_win32(&e));
                0
            }
        }
    } else {
        match (&open.file).write(buf) {
            Ok(n) => {
                if !lpNumberOfBytesWritten.is_null() {
                    // SAFETY: caller's promise.
                    unsafe { *lpNumberOfBytesWritten = n as u32 };
                }
                set_last_error(ERROR_SUCCESS);
                1
            }
            Err(e) => {
                set_last_error(io_error_to_win32(&e));
                0
            }
        }
    }
}

/// # Safety
/// Non-null `lpNewFilePointer` must be writable.
pub unsafe extern "win64" fn SetFilePointerEx(
    hFile: HANDLE,
    liDistanceToMove: i64,
    lpNewFilePointer: *mut i64,
    dwMoveMethod: u32,
) -> BOOL {
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let seek = match dwMoveMethod {
        FILE_BEGIN => {
            if liDistanceToMove < 0 {
                set_last_error(ERROR_INVALID_PARAMETER);
                return 0;
            }
            SeekFrom::Start(liDistanceToMove as u64)
        }
        FILE_CURRENT => SeekFrom::Current(liDistanceToMove),
        FILE_END => SeekFrom::End(liDistanceToMove),
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
    };
    match (&open.file).seek(seek) {
        Ok(pos) => {
            if !lpNewFilePointer.is_null() {
                // SAFETY: caller's promise.
                unsafe { *lpNewFilePointer = pos as i64 };
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// Non-null `lpDistanceToMoveHigh` must be readable and writable.
pub unsafe extern "win64" fn SetFilePointer(
    hFile: HANDLE,
    lDistanceToMove: i32,
    lpDistanceToMoveHigh: *mut i32,
    dwMoveMethod: u32,
) -> u32 {
    let dist = if lpDistanceToMoveHigh.is_null() {
        i64::from(lDistanceToMove)
    } else {
        // SAFETY: caller's promise.
        let hi = unsafe { *lpDistanceToMoveHigh };
        (i64::from(hi) << 32) | i64::from(lDistanceToMove as u32)
    };
    let mut new_pos = 0i64;
    // SAFETY: `new_pos` is a valid local pointer.
    if unsafe { SetFilePointerEx(hFile, dist, &mut new_pos, dwMoveMethod) } == 0 {
        return INVALID_SET_FILE_POINTER;
    }
    if !lpDistanceToMoveHigh.is_null() {
        // SAFETY: caller's promise.
        unsafe { *lpDistanceToMoveHigh = (new_pos >> 32) as i32 };
    }
    new_pos as u32
}

/// # Safety
/// `lpFileSize` must be a valid writable pointer.
pub unsafe extern "win64" fn GetFileSizeEx(hFile: HANDLE, lpFileSize: *mut i64) -> BOOL {
    if lpFileSize.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    match open.file.metadata() {
        Ok(meta) => {
            // SAFETY: caller's promise.
            unsafe { *lpFileSize = meta.len() as i64 };
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// Non-null `lpFileSizeHigh` must be writable.
pub unsafe extern "win64" fn GetFileSize(hFile: HANDLE, lpFileSizeHigh: *mut u32) -> u32 {
    let mut size = 0i64;
    // SAFETY: `size` is a valid local pointer.
    if unsafe { GetFileSizeEx(hFile, &mut size) } == 0 {
        return INVALID_FILE_SIZE;
    }
    if !lpFileSizeHigh.is_null() {
        // SAFETY: caller's promise.
        unsafe { *lpFileSizeHigh = ((size as u64) >> 32) as u32 };
    }
    size as u32
}

/// # Safety
/// `hFile` must be a valid handle (or invalid, which returns 0).
pub unsafe extern "win64" fn FlushFileBuffers(hFile: HANDLE) -> BOOL {
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    match open.file.sync_all() {
        Ok(()) => {
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `hFile` must be a valid handle (or invalid, which returns 0).
pub unsafe extern "win64" fn SetEndOfFile(hFile: HANDLE) -> BOOL {
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let pos = match (&open.file).stream_position() {
        Ok(p) => p,
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            return 0;
        }
    };
    match open.file.set_len(pos) {
        Ok(()) => {
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `hFile` must be a valid handle (or invalid, which returns `FILE_TYPE_UNKNOWN`).
pub unsafe extern "win64" fn GetFileType(hFile: HANDLE) -> u32 {
    let fd = if let Some(fd) = std_fd(hFile) {
        fd
    } else if let Some(open) = get_file(hFile) {
        open.file.as_raw_fd()
    } else {
        set_last_error(ERROR_INVALID_HANDLE);
        return FILE_TYPE_UNKNOWN;
    };
    // SAFETY: valid fd and zeroed stat buffer.
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        set_last_error(io_error_to_win32(&io::Error::last_os_error()));
        return FILE_TYPE_UNKNOWN;
    }
    set_last_error(ERROR_SUCCESS);
    match st.st_mode & libc::S_IFMT {
        libc::S_IFREG | libc::S_IFDIR => FILE_TYPE_DISK,
        libc::S_IFCHR => FILE_TYPE_CHAR,
        libc::S_IFIFO | libc::S_IFSOCK => FILE_TYPE_PIPE,
        _ => FILE_TYPE_UNKNOWN,
    }
}

/// # Safety
/// Non-null output pointers must be writable.
pub unsafe extern "win64" fn GetFileTime(
    hFile: HANDLE,
    lpCreationTime: *mut FILETIME,
    lpLastAccessTime: *mut FILETIME,
    lpLastWriteTime: *mut FILETIME,
) -> BOOL {
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    match open.file.metadata() {
        Ok(meta) => {
            let (c, a, m) = metadata_times(&meta);
            // SAFETY: caller's promise for each non-null pointer.
            unsafe {
                if !lpCreationTime.is_null() {
                    *lpCreationTime = c;
                }
                if !lpLastAccessTime.is_null() {
                    *lpLastAccessTime = a;
                }
                if !lpLastWriteTime.is_null() {
                    *lpLastWriteTime = m;
                }
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// Non-null timestamp pointers must be readable.
pub unsafe extern "win64" fn SetFileTime(
    hFile: HANDLE,
    _lpCreationTime: *const FILETIME,
    lpLastAccessTime: *const FILETIME,
    lpLastWriteTime: *const FILETIME,
) -> BOOL {
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let omit = libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_OMIT,
    };
    // SAFETY: caller's promise for non-null pointers.
    let atime = unsafe { lpLastAccessTime.as_ref() }.map_or(omit, |&ft| filetime_to_timespec(ft));
    let mtime = unsafe { lpLastWriteTime.as_ref() }.map_or(omit, |&ft| filetime_to_timespec(ft));
    let times = [atime, mtime];
    // SAFETY: valid fd and 2-element timespec array.
    if unsafe { libc::futimens(open.file.as_raw_fd(), times.as_ptr()) } != 0 {
        set_last_error(io_error_to_win32(&io::Error::last_os_error()));
        return 0;
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// `lpFileInformation` must be a valid writable pointer.
pub unsafe extern "win64" fn GetFileInformationByHandle(
    hFile: HANDLE,
    lpFileInformation: *mut BY_HANDLE_FILE_INFORMATION,
) -> BOOL {
    if lpFileInformation.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    match open.file.metadata() {
        Ok(meta) => {
            let (c, a, m) = metadata_times(&meta);
            let size = if meta.is_dir() { 0 } else { meta.len() };
            let ino = meta.ino();
            // SAFETY: caller's promise.
            unsafe {
                *lpFileInformation = BY_HANDLE_FILE_INFORMATION {
                    dwFileAttributes: metadata_attributes(&meta, open.path.file_name()),
                    ftCreationTime: c,
                    ftLastAccessTime: a,
                    ftLastWriteTime: m,
                    dwVolumeSerialNumber: meta.dev() as u32,
                    nFileSizeHigh: (size >> 32) as u32,
                    nFileSizeLow: size as u32,
                    nNumberOfLinks: meta.nlink() as u32,
                    nFileIndexHigh: (ino >> 32) as u32,
                    nFileIndexLow: ino as u32,
                };
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpFileInformation` must be writable for `dwBufferSize` bytes.
pub unsafe extern "win64" fn GetFileInformationByHandleEx(
    hFile: HANDLE,
    FileInformationClass: i32,
    lpFileInformation: *mut c_void,
    dwBufferSize: u32,
) -> BOOL {
    if lpFileInformation.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let meta = match open.file.metadata() {
        Ok(m) => m,
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            return 0;
        }
    };
    match FileInformationClass {
        FileBasicInfo => {
            if (dwBufferSize as usize) < size_of::<FILE_BASIC_INFO>() {
                set_last_error(ERROR_INSUFFICIENT_BUFFER);
                return 0;
            }
            let (c, a, m) = metadata_times(&meta);
            // SAFETY: buffer size checked above.
            unsafe {
                *lpFileInformation.cast::<FILE_BASIC_INFO>() = FILE_BASIC_INFO {
                    CreationTime: filetime_to_i64(c),
                    LastAccessTime: filetime_to_i64(a),
                    LastWriteTime: filetime_to_i64(m),
                    ChangeTime: filetime_to_i64(m),
                    FileAttributes: metadata_attributes(&meta, open.path.file_name()),
                };
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        FileStandardInfo => {
            if (dwBufferSize as usize) < size_of::<FILE_STANDARD_INFO>() {
                set_last_error(ERROR_INSUFFICIENT_BUFFER);
                return 0;
            }
            let size = if meta.is_dir() { 0 } else { meta.len() as i64 };
            // SAFETY: buffer size checked above.
            unsafe {
                *lpFileInformation.cast::<FILE_STANDARD_INFO>() = FILE_STANDARD_INFO {
                    AllocationSize: (meta.blocks() * 512) as i64,
                    EndOfFile: size,
                    NumberOfLinks: meta.nlink() as u32,
                    DeletePending: u8::from(open.delete_on_close.load(Ordering::Acquire)),
                    Directory: u8::from(meta.is_dir()),
                };
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        FileNameInfo => {
            let win = host_to_win_path(&open.path);
            let utf16: Vec<u16> = win.encode_utf16().collect();
            let byte_len = utf16.len() * 2;
            let needed = 4 + byte_len;
            if (dwBufferSize as usize) < needed {
                if dwBufferSize >= 4 {
                    // SAFETY: buffer has at least 4 bytes for the length field.
                    unsafe { *lpFileInformation.cast::<u32>() = byte_len as u32 };
                }
                set_last_error(ERROR_MORE_DATA);
                return 0;
            }
            // SAFETY: buffer has `needed` writable bytes.
            unsafe {
                *lpFileInformation.cast::<u32>() = byte_len as u32;
                std::ptr::copy_nonoverlapping(
                    utf16.as_ptr(),
                    lpFileInformation.cast::<u8>().add(4).cast::<u16>(),
                    utf16.len(),
                );
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            0
        }
    }
}

/// # Safety
/// `lpFileInformation` must be readable for `dwBufferSize` bytes.
pub unsafe extern "win64" fn SetFileInformationByHandle(
    hFile: HANDLE,
    FileInformationClass: i32,
    lpFileInformation: *const c_void,
    dwBufferSize: u32,
) -> BOOL {
    if lpFileInformation.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    match FileInformationClass {
        FileDispositionInfo => {
            if (dwBufferSize as usize) < size_of::<FILE_DISPOSITION_INFO>() {
                set_last_error(ERROR_INVALID_PARAMETER);
                return 0;
            }
            // SAFETY: size checked above.
            let info = unsafe { *lpFileInformation.cast::<FILE_DISPOSITION_INFO>() };
            open.delete_on_close
                .store(info.DeleteFile != 0, Ordering::Release);
            set_last_error(ERROR_SUCCESS);
            1
        }
        FileEndOfFileInfo => {
            if (dwBufferSize as usize) < size_of::<FILE_END_OF_FILE_INFO>() {
                set_last_error(ERROR_INVALID_PARAMETER);
                return 0;
            }
            // SAFETY: size checked above.
            let info = unsafe { *lpFileInformation.cast::<FILE_END_OF_FILE_INFO>() };
            if info.EndOfFile < 0 {
                set_last_error(ERROR_INVALID_PARAMETER);
                return 0;
            }
            match open.file.set_len(info.EndOfFile as u64) {
                Ok(()) => {
                    set_last_error(ERROR_SUCCESS);
                    1
                }
                Err(e) => {
                    set_last_error(io_error_to_win32(&e));
                    0
                }
            }
        }
        FileBasicInfo => {
            if (dwBufferSize as usize) < size_of::<FILE_BASIC_INFO>() {
                set_last_error(ERROR_INVALID_PARAMETER);
                return 0;
            }
            // SAFETY: size checked above.
            let info = unsafe { *lpFileInformation.cast::<FILE_BASIC_INFO>() };
            let omit = libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            };
            let to_ts = |v: i64| {
                if v <= 0 {
                    omit
                } else {
                    filetime_to_timespec(FILETIME {
                        dwLowDateTime: v as u32,
                        dwHighDateTime: ((v as u64) >> 32) as u32,
                    })
                }
            };
            let times = [to_ts(info.LastAccessTime), to_ts(info.LastWriteTime)];
            // SAFETY: valid fd and 2-element timespec array.
            if unsafe { libc::futimens(open.file.as_raw_fd(), times.as_ptr()) } != 0 {
                set_last_error(io_error_to_win32(&io::Error::last_os_error()));
                return 0;
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            0
        }
    }
}


fn delete_file_inner(path: &str) -> BOOL {
    let host = match resolve_path(path, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    match std::fs::remove_file(&host) {
        Ok(()) => {
            invalidate_parent_cache(&host);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpFileName` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn DeleteFileW(lpFileName: *const u16) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    delete_file_inner(&path)
}

/// # Safety
/// `lpFileName` must be null or point to a NUL-terminated C string.
pub unsafe extern "win64" fn DeleteFileA(lpFileName: *const c_char) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    delete_file_inner(&path)
}

fn create_dir_inner(path: &str) -> BOOL {
    let host = match resolve_path(path, ResolveMode::Create) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    match std::fs::create_dir(&host) {
        Ok(()) => {
            invalidate_parent_cache(&host);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpPathName` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn CreateDirectoryW(
    lpPathName: *const u16,
    _lpSecurityAttributes: *const c_void,
) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpPathName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    create_dir_inner(&path)
}

/// # Safety
/// `lpPathName` must be null or point to a NUL-terminated C string.
pub unsafe extern "win64" fn CreateDirectoryA(
    lpPathName: *const c_char,
    _lpSecurityAttributes: *const c_void,
) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpPathName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    create_dir_inner(&path)
}

fn remove_dir_inner(path: &str) -> BOOL {
    let host = match resolve_path(path, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    match std::fs::remove_dir(&host) {
        Ok(()) => {
            invalidate_parent_cache(&host);
            DIR_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate(&host);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpPathName` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn RemoveDirectoryW(lpPathName: *const u16) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpPathName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    remove_dir_inner(&path)
}

/// # Safety
/// `lpPathName` must be null or point to a NUL-terminated C string.
pub unsafe extern "win64" fn RemoveDirectoryA(lpPathName: *const c_char) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpPathName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    remove_dir_inner(&path)
}

// A temporary sibling in the title's storage can be on a different filesystem from the
// settings shadow. Stage beside the destination so replacing it still publishes a whole file.
fn rename_with_shadow(src: &Path, dst: &Path, shadow: Option<&Shadow>) -> io::Result<()> {
    match std::fs::rename(src, dst) {
        Err(e) if e.raw_os_error() == Some(libc::EXDEV)
            && shadow.is_some_and(|s| src == s.copy || dst == s.copy)
            && src.is_file() => {
            let Some(dir) = dst.parent() else { return Err(e) };
            let mut staged = tempfile::NamedTempFile::new_in(dir)?;
            io::copy(&mut File::open(src)?, staged.as_file_mut())?;
            staged.persist(dst).map_err(|err| err.error)?;
            std::fs::remove_file(src)
        }
        result => result,
    }
}

fn move_file_inner(from: &str, to: &str, flags: u32) -> BOOL {
    let src = match resolve_path(from, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    let dst = match resolve_path(to, ResolveMode::Create) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    if flags & MOVEFILE_REPLACE_EXISTING == 0 && dst.symlink_metadata().is_ok() && src != dst {
        set_last_error(ERROR_ALREADY_EXISTS);
        return 0;
    }
    match rename_with_shadow(&src, &dst, SHADOW.get()) {
        Ok(()) => {
            invalidate_parent_cache(&src);
            invalidate_parent_cache(&dst);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) && flags & MOVEFILE_COPY_ALLOWED != 0 => {
            if let Err(ce) = std::fs::copy(&src, &dst) {
                set_last_error(io_error_to_win32(&ce));
                return 0;
            }
            let _ = std::fs::remove_file(&src);
            invalidate_parent_cache(&src);
            invalidate_parent_cache(&dst);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpExistingFileName` and `lpNewFileName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn MoveFileExW(
    lpExistingFileName: *const u16,
    lpNewFileName: *const u16,
    dwFlags: u32,
) -> BOOL {
    // SAFETY: caller's promise.
    let (Some(from), Some(to)) = (unsafe { wide_to_string(lpExistingFileName) }, unsafe {
        wide_to_string(lpNewFileName)
    }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    move_file_inner(&from, &to, dwFlags)
}

/// # Safety
/// `lpExistingFileName` and `lpNewFileName` must be null or NUL-terminated C strings.
pub unsafe extern "win64" fn MoveFileExA(
    lpExistingFileName: *const c_char,
    lpNewFileName: *const c_char,
    dwFlags: u32,
) -> BOOL {
    // SAFETY: caller's promise.
    let (Some(from), Some(to)) = (unsafe { narrow_to_string(lpExistingFileName) }, unsafe {
        narrow_to_string(lpNewFileName)
    }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    move_file_inner(&from, &to, dwFlags)
}

/// # Safety
/// `lpExistingFileName` and `lpNewFileName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn MoveFileW(
    lpExistingFileName: *const u16,
    lpNewFileName: *const u16,
) -> BOOL {
    // SAFETY: forwarded with caller's pointers.
    unsafe { MoveFileExW(lpExistingFileName, lpNewFileName, MOVEFILE_COPY_ALLOWED) }
}

/// # Safety
/// `lpExistingFileName` and `lpNewFileName` must be null or NUL-terminated C strings.
pub unsafe extern "win64" fn MoveFileA(
    lpExistingFileName: *const c_char,
    lpNewFileName: *const c_char,
) -> BOOL {
    // SAFETY: forwarded with caller's pointers.
    unsafe { MoveFileExA(lpExistingFileName, lpNewFileName, MOVEFILE_COPY_ALLOWED) }
}

fn copy_file_inner(from: &str, to: &str, fail_if_exists: bool) -> BOOL {
    let src = match resolve_path(from, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    let dst = match resolve_path(to, ResolveMode::Create) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    if fail_if_exists && dst.symlink_metadata().is_ok() {
        set_last_error(ERROR_FILE_EXISTS);
        return 0;
    }
    // A file onto itself (or a hard link of it): `std::fs::copy` would
    // truncate it first. Wine (`copy_file`) refuses it as a sharing violation.
    if let (Ok(s), Ok(d)) = (std::fs::metadata(&src), std::fs::metadata(&dst))
        && (s.dev(), s.ino()) == (d.dev(), d.ino())
    {
        set_last_error(ERROR_SHARING_VIOLATION);
        return 0;
    }
    match std::fs::copy(&src, &dst) {
        Ok(_) => {
            invalidate_parent_cache(&dst);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpExistingFileName` and `lpNewFileName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn CopyFileW(
    lpExistingFileName: *const u16,
    lpNewFileName: *const u16,
    bFailIfExists: BOOL,
) -> BOOL {
    // SAFETY: caller's promise.
    let (Some(from), Some(to)) = (unsafe { wide_to_string(lpExistingFileName) }, unsafe {
        wide_to_string(lpNewFileName)
    }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    copy_file_inner(&from, &to, bFailIfExists != 0)
}

/// # Safety
/// `lpExistingFileName` and `lpNewFileName` must be null or NUL-terminated C strings.
pub unsafe extern "win64" fn CopyFileA(
    lpExistingFileName: *const c_char,
    lpNewFileName: *const c_char,
    bFailIfExists: BOOL,
) -> BOOL {
    // SAFETY: caller's promise.
    let (Some(from), Some(to)) = (unsafe { narrow_to_string(lpExistingFileName) }, unsafe {
        narrow_to_string(lpNewFileName)
    }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    copy_file_inner(&from, &to, bFailIfExists != 0)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct COPYFILE2_EXTENDED_PARAMETERS {
    pub dwSize: u32,
    pub dwCopyFlags: u32,
    pub pfCancel: *mut BOOL,
    pub pProgressRoutine: *const c_void,
    pub pvCallbackContext: *mut c_void,
}

impl Default for COPYFILE2_EXTENDED_PARAMETERS {
    fn default() -> Self {
        // SAFETY: plain integers and raw pointers; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

pub fn hresult_from_win32(code: u32) -> i32 {
    if code == 0 {
        0
    } else {
        ((code & 0xFFFF) | 0x8007_0000) as i32
    }
}

/// Native `CopyFile2`: [`CopyFileW`] with `COPY_FILE_FAIL_IF_EXISTS` from the
/// parameters, as an `HRESULT` (`S_OK`, or `HRESULT_FROM_WIN32` of the last
/// error). As Wine (`copy_file`), the progress routine is never called, the
/// cancel flag never read, and the other copy flags are ignored.
/// # Safety
/// `pwszExistingFileName` and `pwszNewFileName` must be null or NUL-terminated
/// UTF-16; `pExtendedParameters` null or readable.
pub unsafe extern "win64" fn CopyFile2(
    pwszExistingFileName: *const u16,
    pwszNewFileName: *const u16,
    pExtendedParameters: *const COPYFILE2_EXTENDED_PARAMETERS,
) -> i32 {
    let flags = if pExtendedParameters.is_null() {
        0
    } else {
        // SAFETY: caller's promise.
        unsafe { pExtendedParameters.read_unaligned() }.dwCopyFlags
    };
    // SAFETY: caller's promise.
    let (Some(from), Some(to)) = (unsafe { wide_to_string(pwszExistingFileName) }, unsafe {
        wide_to_string(pwszNewFileName)
    }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return hresult_from_win32(ERROR_INVALID_PARAMETER);
    };
    if copy_file_inner(&from, &to, flags & COPY_FILE_FAIL_IF_EXISTS != 0) != 0 {
        0
    } else {
        hresult_from_win32(last_error())
    }
}

/// `lpFileName`. Never replaces (`ERROR_ALREADY_EXISTS`, as Windows); a
/// directory cannot be linked (`ERROR_ACCESS_DENIED`). The security
/// attributes are ignored.
/// # Safety
/// `lpFileName` and `lpExistingFileName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn CreateHardLinkW(
    lpFileName: *const u16,
    lpExistingFileName: *const u16,
    _lpSecurityAttributes: *const c_void,
) -> BOOL {
    // SAFETY: caller's promise.
    let (Some(new), Some(existing)) = (unsafe { wide_to_string(lpFileName) }, unsafe {
        wide_to_string(lpExistingFileName)
    }) else {
        // Wine: a path that does not convert is `ERROR_PATH_NOT_FOUND`.
        set_last_error(ERROR_PATH_NOT_FOUND);
        return 0;
    };
    let src = match resolve_path(&existing, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    let dst = match resolve_path(&new, ResolveMode::Create) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    match std::fs::hard_link(&src, &dst) {
        Ok(()) => {
            invalidate_parent_cache(&dst);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// Where a symbolic link to the Windows path `target` points on Linux: a
/// relative target stays relative (`\` made `/`), as Wine keeps it; an
/// absolute one is resolved, or, if it does not exist (Windows allows a
/// dangling link), mapped component by component without the lookup.
fn symlink_target(target: &str) -> Result<PathBuf, u32> {
    let b = target.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    if !drive && !target.starts_with(['\\', '/']) {
        return Ok(PathBuf::from(target.replace('\\', "/")));
    }
    if let Ok(path) = resolve_path(target, ResolveMode::Existing) {
        return Ok(path);
    }
    let (mut path, parts) = parse_win_path(target)?;
    path.extend(parts);
    Ok(path)
}

/// Native `CreateSymbolicLinkW`: `symlink(2)` at `lpSymlinkFileName` to
/// `lpTargetFileName`. Returns a `BOOLEAN`. `SYMBOLIC_LINK_FLAG_DIRECTORY`
/// and `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE` are accepted (a Linux
/// link has no kind and needs no privilege); other flags are ignored, as
/// Wine does. An existing name is `ERROR_ALREADY_EXISTS`.
/// # Safety
/// `lpSymlinkFileName` and `lpTargetFileName` must be null or NUL-terminated
/// UTF-16.
pub unsafe extern "win64" fn CreateSymbolicLinkW(
    lpSymlinkFileName: *const u16,
    lpTargetFileName: *const u16,
    _dwFlags: u32,
) -> u8 {
    // SAFETY: caller's promise.
    let (Some(link), Some(target)) = (unsafe { wide_to_string(lpSymlinkFileName) }, unsafe {
        wide_to_string(lpTargetFileName)
    }) else {
        set_last_error(ERROR_PATH_NOT_FOUND);
        return 0;
    };
    let at = match resolve_path(&link, ResolveMode::Create) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    let to = match symlink_target(&target) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    match std::os::unix::fs::symlink(&to, &at) {
        Ok(()) => {
            invalidate_parent_cache(&at);
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// one `ERROR_INVALID_HANDLE`. As Wine, a null `lpMode` changes nothing and
/// succeeds, and the collection count and timeout are ignored.
/// # Safety
/// `lpMode` must be null or readable.
pub unsafe extern "win64" fn SetNamedPipeHandleState(
    hNamedPipe: HANDLE,
    lpMode: *const u32,
    _lpMaxCollectionCount: *const u32,
    _lpCollectDataTimeout: *const u32,
) -> BOOL {
    if lpMode.is_null() {
        return 1;
    }
    // SAFETY: caller's promise.
    let mode = unsafe { lpMode.read_unaligned() };
    let open = get_file(hNamedPipe);
    let fd = match (std_fd(hNamedPipe), &open) {
        (Some(fd), _) => fd,
        (None, Some(open)) => open.file.as_raw_fd(),
        (None, None) => {
            set_last_error(ERROR_INVALID_HANDLE);
            return 0;
        }
    };
    // SAFETY: valid fd and zeroed stat buffer.
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        set_last_error(io_error_to_win32(&io::Error::last_os_error()));
        return 0;
    }
    let pipe = matches!(st.st_mode & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK);
    // `PIPE_READMODE_BYTE | PIPE_WAIT` is 0: the one mode our pipes have.
    if !pipe || mode != 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    1
}

/// # Safety
/// `lpNamedPipeName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn WaitNamedPipeW(lpNamedPipeName: *const u16, _nTimeOut: u32) -> BOOL {
    // SAFETY: caller's promise.
    let Some(name) = (unsafe { wide_to_string(lpNamedPipeName) }) else {
        set_last_error(ERROR_PATH_NOT_FOUND);
        return 0;
    };
    let lower = name.to_ascii_lowercase();
    let is_pipe = [r"\\.\pipe\", r"\\?\pipe\"]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    set_last_error(if is_pipe {
        ERROR_FILE_NOT_FOUND
    } else {
        ERROR_PATH_NOT_FOUND
    });
    0
}

fn get_attrs_inner(path: &str) -> u32 {
    let host = match resolve_path(path, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return INVALID_FILE_ATTRIBUTES;
        }
    };
    match std::fs::metadata(&host) {
        Ok(meta) => {
            set_last_error(ERROR_SUCCESS);
            metadata_attributes(&meta, host.file_name())
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            INVALID_FILE_ATTRIBUTES
        }
    }
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn GetFileAttributesW(lpFileName: *const u16) -> u32 {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_FILE_ATTRIBUTES;
    };
    get_attrs_inner(&path)
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated C string.
pub unsafe extern "win64" fn GetFileAttributesA(lpFileName: *const c_char) -> u32 {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_FILE_ATTRIBUTES;
    };
    get_attrs_inner(&path)
}

fn get_attrs_ex_inner(path: &str, level: i32, out: *mut WIN32_FILE_ATTRIBUTE_DATA) -> BOOL {
    if level != GetFileExInfoStandard || out.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let host = match resolve_path(path, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    match std::fs::metadata(&host) {
        Ok(meta) => {
            let (c, a, m) = metadata_times(&meta);
            let size = if meta.is_dir() { 0 } else { meta.len() };
            // SAFETY: caller guarantees `out` is writable.
            unsafe {
                *out = WIN32_FILE_ATTRIBUTE_DATA {
                    dwFileAttributes: metadata_attributes(&meta, host.file_name()),
                    ftCreationTime: c,
                    ftLastAccessTime: a,
                    ftLastWriteTime: m,
                    nFileSizeHigh: (size >> 32) as u32,
                    nFileSizeLow: size as u32,
                };
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated UTF-16; `lpFileInformation`
/// must point to a writable [`WIN32_FILE_ATTRIBUTE_DATA`].
pub unsafe extern "win64" fn GetFileAttributesExW(
    lpFileName: *const u16,
    fInfoLevelId: i32,
    lpFileInformation: *mut c_void,
) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    get_attrs_ex_inner(&path, fInfoLevelId, lpFileInformation.cast())
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated C string; `lpFileInformation`
/// must point to a writable [`WIN32_FILE_ATTRIBUTE_DATA`].
pub unsafe extern "win64" fn GetFileAttributesExA(
    lpFileName: *const c_char,
    fInfoLevelId: i32,
    lpFileInformation: *mut c_void,
) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    get_attrs_ex_inner(&path, fInfoLevelId, lpFileInformation.cast())
}

fn set_attrs_inner(path: &str, attributes: u32) -> BOOL {
    let host = match resolve_path(path, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    let meta = match std::fs::metadata(&host) {
        Ok(m) => m,
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            return 0;
        }
    };
    if !meta.is_dir() {
        let mut perms = meta.permissions();
        let mode = perms.mode();
        let new_mode = if attributes & FILE_ATTRIBUTE_READONLY != 0 {
            mode & !0o222
        } else {
            mode | 0o200
        };
        perms.set_mode(new_mode);
        if let Err(e) = std::fs::set_permissions(&host, perms) {
            set_last_error(io_error_to_win32(&e));
            return 0;
        }
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn SetFileAttributesW(
    lpFileName: *const u16,
    dwFileAttributes: u32,
) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    set_attrs_inner(&path, dwFileAttributes)
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated C string.
pub unsafe extern "win64" fn SetFileAttributesA(
    lpFileName: *const c_char,
    dwFileAttributes: u32,
) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    set_attrs_inner(&path, dwFileAttributes)
}

pub fn disk_space(dir: &Path) -> Result<(u64, u64, u64), u32> {
    let c_path = CString::new(dir.as_os_str().as_bytes()).ok().ok_or(ERROR_INVALID_NAME)?;
    // SAFETY: NUL-terminated path and zeroed `statvfs` struct.
    let mut vfs: libc::statvfs = unsafe { core::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) } != 0 {
        return Err(io_error_to_win32(&io::Error::last_os_error()));
    }
    let frsize = if vfs.f_frsize > 0 {
        vfs.f_frsize
    } else {
        vfs.f_bsize
    };
    let avail = vfs.f_bavail.saturating_mul(frsize);
    let total = vfs.f_blocks.saturating_mul(frsize);
    let free = vfs.f_bfree.saturating_mul(frsize);
    Ok((avail, total, free))
}

fn disk_free_ex_inner(
    path: Option<&str>,
    available: *mut u64,
    total: *mut u64,
    free: *mut u64,
) -> BOOL {
    let dir = match path {
        Some(p) => match resolve_path(p, ResolveMode::Existing) {
            Ok(d) => d,
            Err(code) => {
                set_last_error(code);
                return 0;
            }
        },
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                set_last_error(io_error_to_win32(&e));
                return 0;
            }
        },
    };
    match disk_space(&dir) {
        Ok((a, t, f)) => {
            // SAFETY: caller promises non-null output pointers are writable.
            unsafe {
                if !available.is_null() {
                    *available = a;
                }
                if !total.is_null() {
                    *total = t;
                }
                if !free.is_null() {
                    *free = f;
                }
            }
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(code) => {
            set_last_error(code);
            0
        }
    }
}

/// # Safety
/// `lpDirectoryName` must be null or NUL-terminated UTF-16; non-null outputs
/// must be writable.
pub unsafe extern "win64" fn GetDiskFreeSpaceExW(
    lpDirectoryName: *const u16,
    lpFreeBytesAvailableToCaller: *mut u64,
    lpTotalNumberOfBytes: *mut u64,
    lpTotalNumberOfFreeBytes: *mut u64,
) -> BOOL {
    // SAFETY: caller's promise.
    let path = unsafe { wide_to_string(lpDirectoryName) };
    disk_free_ex_inner(
        path.as_deref(),
        lpFreeBytesAvailableToCaller,
        lpTotalNumberOfBytes,
        lpTotalNumberOfFreeBytes,
    )
}

/// # Safety
/// `lpDirectoryName` must be null or NUL-terminated C string; non-null outputs
/// must be writable.
pub unsafe extern "win64" fn GetDiskFreeSpaceExA(
    lpDirectoryName: *const c_char,
    lpFreeBytesAvailableToCaller: *mut u64,
    lpTotalNumberOfBytes: *mut u64,
    lpTotalNumberOfFreeBytes: *mut u64,
) -> BOOL {
    // SAFETY: caller's promise.
    let path = unsafe { narrow_to_string(lpDirectoryName) };
    disk_free_ex_inner(
        path.as_deref(),
        lpFreeBytesAvailableToCaller,
        lpTotalNumberOfBytes,
        lpTotalNumberOfFreeBytes,
    )
}

/// # Safety
/// `lpRootPathName` must be null or NUL-terminated UTF-16; non-null outputs
/// must be writable.
pub unsafe extern "win64" fn GetDiskFreeSpaceW(
    lpRootPathName: *const u16,
    lpSectorsPerCluster: *mut u32,
    lpBytesPerSector: *mut u32,
    lpNumberOfFreeClusters: *mut u32,
    lpTotalNumberOfClusters: *mut u32,
) -> BOOL {
    // SAFETY: caller's promise.
    let path = unsafe { wide_to_string(lpRootPathName) };
    let dir = match path.as_deref() {
        Some(p) => match resolve_path(p, ResolveMode::Existing) {
            Ok(d) => d,
            Err(code) => {
                set_last_error(code);
                return 0;
            }
        },
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                set_last_error(io_error_to_win32(&e));
                return 0;
            }
        },
    };
    let Ok((avail, total, _)) = disk_space(&dir) else {
        set_last_error(ERROR_PATH_NOT_FOUND);
        return 0;
    };
    const BYTES_PER_SECTOR: u32 = 512;
    const SECTORS_PER_CLUSTER: u32 = 8; // 4 KiB clusters
    let cluster = u64::from(BYTES_PER_SECTOR) * u64::from(SECTORS_PER_CLUSTER);
    // SAFETY: caller promises non-null outputs are writable.
    unsafe {
        if !lpSectorsPerCluster.is_null() {
            *lpSectorsPerCluster = SECTORS_PER_CLUSTER;
        }
        if !lpBytesPerSector.is_null() {
            *lpBytesPerSector = BYTES_PER_SECTOR;
        }
        if !lpNumberOfFreeClusters.is_null() {
            *lpNumberOfFreeClusters = (avail / cluster).min(u64::from(u32::MAX)) as u32;
        }
        if !lpTotalNumberOfClusters.is_null() {
            *lpTotalNumberOfClusters = (total / cluster).min(u64::from(u32::MAX)) as u32;
        }
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetLogicalDrives() -> u32 {
    logical_drives_mask()
}

fn write_wide_buf(s: &str, buf: *mut u16, cap: u32) -> u32 {
    let units: Vec<u16> = s.encode_utf16().collect();
    let needed = units.len() + 1;
    if buf.is_null() || (cap as usize) < needed {
        return needed as u32;
    }
    // SAFETY: caller guarantees `buf` holds at least `cap` UTF-16 code units.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buf, units.len());
        *buf.add(units.len()) = 0;
    }
    units.len() as u32
}

fn write_narrow_buf(s: &str, buf: *mut c_char, cap: u32) -> u32 {
    let bytes = s.as_bytes();
    let needed = bytes.len() + 1;
    if buf.is_null() || (cap as usize) < needed {
        return needed as u32;
    }
    // SAFETY: caller guarantees `buf` holds at least `cap` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    bytes.len() as u32
}

/// # Safety
/// `lpFileName` must be NUL-terminated UTF-16; `lpBuffer` writable for `nBufferLength`.
pub unsafe extern "win64" fn GetFullPathNameW(
    lpFileName: *const u16,
    nBufferLength: u32,
    lpBuffer: *mut u16,
    lpFilePart: *mut *mut u16,
) -> u32 {
    // SAFETY: caller's promise.
    let Some(raw) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let host = resolve_path(&raw, ResolveMode::Create)
        .or_else(|_| {
            let (anchor, parts) = parse_win_path(&raw)?;
            let mut p = anchor;
            for seg in parts {
                p.push(seg);
            }
            Ok::<PathBuf, u32>(p)
        })
        .unwrap_or_else(|_| PathBuf::from(&raw));
    let full = host_to_win_path(&host);
    let written = write_wide_buf(&full, lpBuffer, nBufferLength);
    if !lpFilePart.is_null() && !lpBuffer.is_null() && written < nBufferLength {
        let part_ptr =
            full.rfind('\\')
                .filter(|&i| i + 1 < full.len())
                .map_or(std::ptr::null_mut(), |i| {
                    let offset = full[..=i].encode_utf16().count();
                    // SAFETY: `offset < written < nBufferLength`.
                    unsafe { lpBuffer.add(offset) }
                });
        // SAFETY: caller's promise.
        unsafe { *lpFilePart = part_ptr };
    }
    set_last_error(ERROR_SUCCESS);
    written
}

/// # Safety
/// `lpFileName` must be NUL-terminated C string; `lpBuffer` writable for `nBufferLength`.
pub unsafe extern "win64" fn GetFullPathNameA(
    lpFileName: *const c_char,
    nBufferLength: u32,
    lpBuffer: *mut c_char,
    lpFilePart: *mut *mut c_char,
) -> u32 {
    // SAFETY: caller's promise.
    let Some(raw) = (unsafe { narrow_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let host = resolve_path(&raw, ResolveMode::Create).unwrap_or_else(|_| PathBuf::from(&raw));
    let full = host_to_win_path(&host);
    let written = write_narrow_buf(&full, lpBuffer, nBufferLength);
    if !lpFilePart.is_null() && !lpBuffer.is_null() && written < nBufferLength {
        let part_ptr =
            full.rfind('\\')
                .filter(|&i| i + 1 < full.len())
                .map_or(std::ptr::null_mut(), |i| {
                    // SAFETY: `i + 1 < full.len() == written < nBufferLength`.
                    unsafe { lpBuffer.add(i + 1) }
                });
        // SAFETY: caller's promise.
        unsafe { *lpFilePart = part_ptr };
    }
    set_last_error(ERROR_SUCCESS);
    written
}

/// # Safety
/// `lpszFilePath` must be writable for `cchFilePath` UTF-16 code units.
pub unsafe extern "win64" fn GetFinalPathNameByHandleW(
    hFile: HANDLE,
    lpszFilePath: *mut u16,
    cchFilePath: u32,
    _dwFlags: u32,
) -> u32 {
    let Some(open) = get_file(hFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let canon = std::fs::canonicalize(&open.path).unwrap_or_else(|_| open.path.clone());
    let full = format!(r"\\?\{}", host_to_win_path(&canon));
    set_last_error(ERROR_SUCCESS);
    write_wide_buf(&full, lpszFilePath, cchFilePath)
}

/// # Safety
/// `lpBuffer` must be writable for `nBufferLength` UTF-16 code units.
pub unsafe extern "win64" fn GetTempPathW(nBufferLength: u32, lpBuffer: *mut u16) -> u32 {
    let path = if drive_root('T').is_some() {
        r"T:\".to_owned()
    } else {
        let mut s = host_to_win_path(&std::env::temp_dir());
        if !s.ends_with('\\') {
            s.push('\\');
        }
        s
    };
    set_last_error(ERROR_SUCCESS);
    write_wide_buf(&path, lpBuffer, nBufferLength)
}

/// # Safety
/// `lpBuffer` must be writable for `nBufferLength` UTF-16 code units.
pub unsafe extern "win64" fn GetCurrentDirectoryW(nBufferLength: u32, lpBuffer: *mut u16) -> u32 {
    let cwd = match std::env::current_dir() {
        Ok(d) => host_to_win_path(&d),
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            return 0;
        }
    };
    set_last_error(ERROR_SUCCESS);
    write_wide_buf(&cwd, lpBuffer, nBufferLength)
}

/// # Safety
/// `lpBuffer` must be writable for `nBufferLength` bytes.
pub unsafe extern "win64" fn GetCurrentDirectoryA(
    nBufferLength: u32,
    lpBuffer: *mut c_char,
) -> u32 {
    let cwd = match std::env::current_dir() {
        Ok(d) => host_to_win_path(&d),
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            return 0;
        }
    };
    set_last_error(ERROR_SUCCESS);
    write_narrow_buf(&cwd, lpBuffer, nBufferLength)
}

fn set_current_dir_inner(path: &str) -> BOOL {
    let host = match resolve_path(path, ResolveMode::Existing) {
        Ok(p) => p,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    match std::env::set_current_dir(&host) {
        Ok(()) => {
            set_last_error(ERROR_SUCCESS);
            1
        }
        Err(e) => {
            set_last_error(io_error_to_win32(&e));
            0
        }
    }
}

/// # Safety
/// `lpPathName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn SetCurrentDirectoryW(lpPathName: *const u16) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpPathName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    set_current_dir_inner(&path)
}

/// # Safety
/// `lpPathName` must be null or NUL-terminated C string.
pub unsafe extern "win64" fn SetCurrentDirectoryA(lpPathName: *const c_char) -> BOOL {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpPathName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    set_current_dir_inner(&path)
}


fn start_find(pattern_path: &str) -> Result<FindHandle, u32> {
    find_with(pattern_path, SHADOW.get())
}

fn find_with(pattern_path: &str, shadow: Option<&Shadow>) -> Result<FindHandle, u32> {
    let (anchor, parts) = parse_win_path(pattern_path)?;
    let Some((pattern, dir_parts)) = parts.split_last() else {
        return Err(ERROR_FILE_NOT_FOUND);
    };

    let mut dir = anchor;
    for part in dir_parts {
        let direct = dir.join(part);
        if direct.symlink_metadata().is_ok() {
            dir = direct;
        } else if let Some(actual) = lookup_dir_entry(&dir, part) {
            dir.push(actual);
        } else {
            return Err(ERROR_PATH_NOT_FOUND);
        }
    }

    let rd = std::fs::read_dir(&dir).map_err(|e| io_error_to_win32(&e))?;
    let mut entries = Vec::new();
    for item in rd {
        let Ok(de) = item else {
            continue;
        };
        let name = de.file_name();
        let name_str = name.to_string_lossy();
        if !wildcard_matches(pattern, &name_str) {
            continue;
        }
        let metadata = match shadow {
            Some(shadow) if shadow.maps(&de.path()) => shadow.copy.metadata(),
            _ => de.metadata(),
        };
        if let Ok(meta) = metadata {
            entries.push(FindEntry { name, meta });
        }
    }
    if entries.is_empty() {
        return Err(ERROR_FILE_NOT_FOUND);
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(FindHandle { entries, index: 0 })
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated UTF-16; `lpFindFileData` must
/// be a valid writable pointer.
pub unsafe extern "win64" fn FindFirstFileW(
    lpFileName: *const u16,
    lpFindFileData: *mut WIN32_FIND_DATAW,
) -> HANDLE {
    if lpFindFileData.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    }
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { wide_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    };
    let mut handle = match start_find(&path) {
        Ok(h) => h,
        Err(code) => {
            set_last_error(code);
            return INVALID_HANDLE_VALUE;
        }
    };
    // SAFETY: caller's promise; `start_find` guarantees at least one entry.
    fill_find_data_w(&handle.entries[0], unsafe { &mut *lpFindFileData });
    handle.index = 1;
    set_last_error(ERROR_SUCCESS);
    register_find_handle(handle)
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated UTF-16; `lpFindFileData` must
/// point to a writable [`WIN32_FIND_DATAW`].
pub unsafe extern "win64" fn FindFirstFileExW(
    lpFileName: *const u16,
    _fInfoLevelId: i32,
    lpFindFileData: *mut c_void,
    _fSearchOp: i32,
    _lpSearchFilter: *const c_void,
    _dwAdditionalFlags: u32,
) -> HANDLE {
    // SAFETY: forwarded with caller's pointers.
    unsafe { FindFirstFileW(lpFileName, lpFindFileData.cast()) }
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated C string; `lpFindFileData` must
/// be a valid writable pointer.
pub unsafe extern "win64" fn FindFirstFileA(
    lpFileName: *const c_char,
    lpFindFileData: *mut WIN32_FIND_DATAA,
) -> HANDLE {
    if lpFindFileData.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    }
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { narrow_to_string(lpFileName) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return INVALID_HANDLE_VALUE;
    };
    let mut handle = match start_find(&path) {
        Ok(h) => h,
        Err(code) => {
            set_last_error(code);
            return INVALID_HANDLE_VALUE;
        }
    };
    // SAFETY: caller's promise; `start_find` guarantees at least one entry.
    fill_find_data_a(&handle.entries[0], unsafe { &mut *lpFindFileData });
    handle.index = 1;
    set_last_error(ERROR_SUCCESS);
    register_find_handle(handle)
}

/// # Safety
/// `lpFindFileData` must be a valid writable pointer.
pub unsafe extern "win64" fn FindNextFileW(
    hFindFile: HANDLE,
    lpFindFileData: *mut WIN32_FIND_DATAW,
) -> BOOL {
    if lpFindFileData.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(fh) = get_find(hFindFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let mut fh = fh.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = fh.entries.get(fh.index) else {
        set_last_error(ERROR_NO_MORE_FILES);
        return 0;
    };
    // SAFETY: caller's promise.
    fill_find_data_w(entry, unsafe { &mut *lpFindFileData });
    fh.index += 1;
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// `lpFindFileData` must be a valid writable pointer.
pub unsafe extern "win64" fn FindNextFileA(
    hFindFile: HANDLE,
    lpFindFileData: *mut WIN32_FIND_DATAA,
) -> BOOL {
    if lpFindFileData.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(fh) = get_find(hFindFile) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let mut fh = fh.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = fh.entries.get(fh.index) else {
        set_last_error(ERROR_NO_MORE_FILES);
        return 0;
    };
    // SAFETY: caller's promise.
    fill_find_data_a(entry, unsafe { &mut *lpFindFileData });
    fh.index += 1;
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// `hFindFile` must be a handle returned by `FindFirstFile*` (or invalid).
pub unsafe extern "win64" fn FindClose(hFindFile: HANDLE) -> BOOL {
    if get_find(hFindFile).is_none() {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    crate::sync::CloseHandle(hFindFile)
}


/// # Safety
/// `FileHandle` and `ExistingCompletionPort` must be valid handles, null, or
/// `INVALID_HANDLE_VALUE`.
pub unsafe extern "win64" fn CreateIoCompletionPort(
    FileHandle: HANDLE,
    ExistingCompletionPort: HANDLE,
    CompletionKey: usize,
    _NumberOfConcurrentThreads: u32,
) -> HANDLE {
    if FileHandle == INVALID_HANDLE_VALUE {
        if !ExistingCompletionPort.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return std::ptr::null_mut();
        }
        set_last_error(ERROR_SUCCESS);
        return register_iocp_handle(Iocp::new());
    }

    let Some(open) = get_file(FileHandle) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return std::ptr::null_mut();
    };
    let (port, handle) = if ExistingCompletionPort.is_null() {
        let port = Iocp::new();
        let h = register_iocp_handle(Arc::clone(&port));
        if h.is_null() {
            return std::ptr::null_mut();
        }
        (port, h)
    } else {
        let Some(port) = get_iocp(ExistingCompletionPort) else {
            set_last_error(ERROR_INVALID_HANDLE);
            return std::ptr::null_mut();
        };
        (port, ExistingCompletionPort)
    };
    *open.iocp.lock().unwrap_or_else(|e| e.into_inner()) = Some((port, CompletionKey));
    set_last_error(ERROR_SUCCESS);
    handle
}

/// # Safety
/// `CompletionPort` must be an IOCP handle; `lpOverlapped` is passed through
/// uninterpreted to `GetQueuedCompletionStatus`.
pub unsafe extern "win64" fn PostQueuedCompletionStatus(
    CompletionPort: HANDLE,
    dwNumberOfBytesTransferred: u32,
    dwCompletionKey: usize,
    lpOverlapped: *mut OVERLAPPED,
) -> BOOL {
    let Some(port) = get_iocp(CompletionPort) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    port.post(CompletionPacket {
        key: dwCompletionKey,
        overlapped: lpOverlapped,
        bytes: dwNumberOfBytesTransferred,
    });
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// `lpNumberOfBytesTransferred`, `lpCompletionKey`, and `lpOverlapped` must be
/// valid writable pointers.
pub unsafe extern "win64" fn GetQueuedCompletionStatus(
    CompletionPort: HANDLE,
    lpNumberOfBytesTransferred: *mut u32,
    lpCompletionKey: *mut usize,
    lpOverlapped: *mut *mut OVERLAPPED,
    dwMilliseconds: u32,
) -> BOOL {
    if lpNumberOfBytesTransferred.is_null() || lpCompletionKey.is_null() || lpOverlapped.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(port) = get_iocp(CompletionPort) else {
        // SAFETY: caller's promise.
        unsafe { *lpOverlapped = std::ptr::null_mut() };
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let Some(pkt) = port.pop(dwMilliseconds) else {
        // SAFETY: caller's promise.
        unsafe { *lpOverlapped = std::ptr::null_mut() };
        set_last_error(ERROR_WAIT_TIMEOUT);
        return 0;
    };
    // SAFETY: caller's promise.
    unsafe {
        *lpNumberOfBytesTransferred = pkt.bytes;
        *lpCompletionKey = pkt.key;
        *lpOverlapped = pkt.overlapped;
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// `lpCompletionPortEntries` must be writable for `ulCount` entries;
/// `ulNumEntriesRemoved` must be writable.
pub unsafe extern "win64" fn GetQueuedCompletionStatusEx(
    CompletionPort: HANDLE,
    lpCompletionPortEntries: *mut OVERLAPPED_ENTRY,
    ulCount: u32,
    ulNumEntriesRemoved: *mut u32,
    dwMilliseconds: u32,
    _fAlertable: BOOL,
) -> BOOL {
    if lpCompletionPortEntries.is_null() || ulNumEntriesRemoved.is_null() || ulCount == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(port) = get_iocp(CompletionPort) else {
        // SAFETY: caller's promise.
        unsafe { *ulNumEntriesRemoved = 0 };
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    let pkts = port.pop_many(ulCount as usize, dwMilliseconds);
    if pkts.is_empty() {
        // SAFETY: caller's promise.
        unsafe { *ulNumEntriesRemoved = 0 };
        set_last_error(ERROR_WAIT_TIMEOUT);
        return 0;
    }
    // SAFETY: caller promises `ulCount >= pkts.len()` writable entries.
    unsafe {
        for (i, pkt) in pkts.iter().enumerate() {
            *lpCompletionPortEntries.add(i) = OVERLAPPED_ENTRY {
                lpCompletionKey: pkt.key,
                lpOverlapped: pkt.overlapped,
                Internal: STATUS_SUCCESS,
                dwNumberOfBytesTransferred: pkt.bytes,
            };
        }
        *ulNumEntriesRemoved = pkts.len() as u32;
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// Returns the result of an `OVERLAPPED` operation (our `pread`/`pwrite`
/// operations complete synchronously, so this reads `Internal`/`InternalHigh`).
/// # Safety
/// `lpOverlapped` must be readable; `lpNumberOfBytesTransferred` writable.
pub unsafe extern "win64" fn GetOverlappedResult(
    _hFile: HANDLE,
    lpOverlapped: *const OVERLAPPED,
    lpNumberOfBytesTransferred: *mut u32,
    _bWait: BOOL,
) -> BOOL {
    if lpOverlapped.is_null() || lpNumberOfBytesTransferred.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: caller's promise.
    let ov = unsafe { &*lpOverlapped };
    // SAFETY: caller's promise.
    unsafe { *lpNumberOfBytesTransferred = ov.InternalHigh as u32 };
    if ov.Internal == STATUS_END_OF_FILE {
        set_last_error(ERROR_HANDLE_EOF);
        return 0;
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// Same as [`GetOverlappedResult`].
pub unsafe extern "win64" fn GetOverlappedResultEx(
    hFile: HANDLE,
    lpOverlapped: *const OVERLAPPED,
    lpNumberOfBytesTransferred: *mut u32,
    _dwMilliseconds: u32,
    _bAlertable: BOOL,
) -> BOOL {
    // SAFETY: forwarded with caller's pointers.
    unsafe { GetOverlappedResult(hFile, lpOverlapped, lpNumberOfBytesTransferred, 1) }
}

/// Native `CancelIo`: all `fs` I/O completes synchronously, so nothing is pending.
/// # Safety
/// `hFile` must be a valid handle (or invalid).
pub unsafe extern "win64" fn CancelIo(hFile: HANDLE) -> BOOL {
    if get_file(hFile).is_none() {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// Native `CancelIoEx`: no pending I/O to cancel -> `ERROR_NOT_FOUND` (matches Win32).
/// # Safety
/// `hFile` must be a valid handle (or invalid).
pub unsafe extern "win64" fn CancelIoEx(hFile: HANDLE, _lpOverlapped: *const OVERLAPPED) -> BOOL {
    if get_file(hFile).is_none() {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    set_last_error(ERROR_NOT_FOUND);
    0
}

/// # Safety
/// None needed; `unsafe` matches `windows-sys`.
pub unsafe extern "win64" fn GetStdHandle(nStdHandle: u32) -> HANDLE {
    match nStdHandle {
        STD_INPUT_HANDLE => (*STD_IN_HANDLE) as HANDLE,
        STD_OUTPUT_HANDLE => (*STD_OUT_HANDLE) as HANDLE,
        STD_ERROR_HANDLE => (*STD_ERR_HANDLE) as HANDLE,
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            INVALID_HANDLE_VALUE
        }
    }
}

pub fn from_std_file(file: File, path: PathBuf) -> HANDLE {
    let is_dir = file.metadata().is_ok_and(|m| m.is_dir());
    let fd = file.into_raw_fd();
    // SAFETY: `fd` was just produced by `into_raw_fd`.
    let file = unsafe { File::from_raw_fd(fd) };
    register_file_handle(OpenFile {
        file,
        path,
        is_dir,
        delete_on_close: AtomicBool::new(false),
        iocp: Mutex::new(None),
    })
}

/// `CloseHandle` lives in [`crate::sync::resolve`] (N04) and closes all handles
/// registered here through N04's unified handle table.
pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "CreateFileW" => CreateFileW as *const () as usize,
        "CreateFileA" => CreateFileA as *const () as usize,
        "CreateFile2" => CreateFile2 as *const () as usize,
        "ReadFile" => ReadFile as *const () as usize,
        "WriteFile" => WriteFile as *const () as usize,
        "SetFilePointerEx" => SetFilePointerEx as *const () as usize,
        "SetFilePointer" => SetFilePointer as *const () as usize,
        "GetFileSizeEx" => GetFileSizeEx as *const () as usize,
        "GetFileSize" => GetFileSize as *const () as usize,
        "FlushFileBuffers" => FlushFileBuffers as *const () as usize,
        "SetEndOfFile" => SetEndOfFile as *const () as usize,
        "GetFileType" => GetFileType as *const () as usize,
        "GetFileTime" => GetFileTime as *const () as usize,
        "SetFileTime" => SetFileTime as *const () as usize,
        "GetFileInformationByHandle" => GetFileInformationByHandle as *const () as usize,
        "GetFileInformationByHandleEx" => GetFileInformationByHandleEx as *const () as usize,
        "SetFileInformationByHandle" => SetFileInformationByHandle as *const () as usize,
        "DeleteFileW" => DeleteFileW as *const () as usize,
        "DeleteFileA" => DeleteFileA as *const () as usize,
        "CreateDirectoryW" => CreateDirectoryW as *const () as usize,
        "CreateDirectoryA" => CreateDirectoryA as *const () as usize,
        "RemoveDirectoryW" => RemoveDirectoryW as *const () as usize,
        "RemoveDirectoryA" => RemoveDirectoryA as *const () as usize,
        "MoveFileExW" => MoveFileExW as *const () as usize,
        "MoveFileExA" => MoveFileExA as *const () as usize,
        "MoveFileW" => MoveFileW as *const () as usize,
        "MoveFileA" => MoveFileA as *const () as usize,
        "CopyFileW" => CopyFileW as *const () as usize,
        "CopyFileA" => CopyFileA as *const () as usize,
        "CopyFile2" => CopyFile2 as *const () as usize,
        "CreateHardLinkW" => CreateHardLinkW as *const () as usize,
        "CreateSymbolicLinkW" => CreateSymbolicLinkW as *const () as usize,
        "SetNamedPipeHandleState" => SetNamedPipeHandleState as *const () as usize,
        "WaitNamedPipeW" => WaitNamedPipeW as *const () as usize,
        // `api-ms-win-core-file-l1-1-0` exports them; `time` has them.
        "FileTimeToLocalFileTime" => crate::time::FileTimeToLocalFileTime as *const () as usize,
        "LocalFileTimeToFileTime" => crate::time::LocalFileTimeToFileTime as *const () as usize,
        "GetFileAttributesW" => GetFileAttributesW as *const () as usize,
        "GetFileAttributesA" => GetFileAttributesA as *const () as usize,
        "GetFileAttributesExW" => GetFileAttributesExW as *const () as usize,
        "GetFileAttributesExA" => GetFileAttributesExA as *const () as usize,
        "SetFileAttributesW" => SetFileAttributesW as *const () as usize,
        "SetFileAttributesA" => SetFileAttributesA as *const () as usize,
        "GetDiskFreeSpaceExW" => GetDiskFreeSpaceExW as *const () as usize,
        "GetDiskFreeSpaceExA" => GetDiskFreeSpaceExA as *const () as usize,
        "GetDiskFreeSpaceW" => GetDiskFreeSpaceW as *const () as usize,
        "GetLogicalDrives" => GetLogicalDrives as *const () as usize,
        "GetFullPathNameW" => GetFullPathNameW as *const () as usize,
        "GetFullPathNameA" => GetFullPathNameA as *const () as usize,
        "GetFinalPathNameByHandleW" => GetFinalPathNameByHandleW as *const () as usize,
        "GetTempPathW" => GetTempPathW as *const () as usize,
        "GetCurrentDirectoryW" => GetCurrentDirectoryW as *const () as usize,
        "GetCurrentDirectoryA" => GetCurrentDirectoryA as *const () as usize,
        "SetCurrentDirectoryW" => SetCurrentDirectoryW as *const () as usize,
        "SetCurrentDirectoryA" => SetCurrentDirectoryA as *const () as usize,
        "FindFirstFileW" => FindFirstFileW as *const () as usize,
        "FindFirstFileExW" => FindFirstFileExW as *const () as usize,
        "FindFirstFileA" => FindFirstFileA as *const () as usize,
        "FindNextFileW" => FindNextFileW as *const () as usize,
        "FindNextFileA" => FindNextFileA as *const () as usize,
        "FindClose" => FindClose as *const () as usize,
        "CreateIoCompletionPort" => CreateIoCompletionPort as *const () as usize,
        "PostQueuedCompletionStatus" => PostQueuedCompletionStatus as *const () as usize,
        "GetQueuedCompletionStatus" => GetQueuedCompletionStatus as *const () as usize,
        "GetQueuedCompletionStatusEx" => GetQueuedCompletionStatusEx as *const () as usize,
        "GetOverlappedResult" => GetOverlappedResult as *const () as usize,
        "GetOverlappedResultEx" => GetOverlappedResultEx as *const () as usize,
        "CancelIo" => CancelIo as *const () as usize,
        "CancelIoEx" => CancelIoEx as *const () as usize,
        "GetStdHandle" => GetStdHandle as *const () as usize,
        _ => return None,
    };
    Some(addr)
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "pengvin-win32-fs-{tag}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn settings_aliases_and_directory_entries_see_the_replaced_shadow_only() {
        let dir = TempDir::new("redirect");
        let root = dir.path().join("real");
        std::fs::create_dir_all(root.join("settings")).unwrap();
        std::os::unix::fs::symlink(&root, dir.path().join("alias")).unwrap();
        let real = root.join("settings/settings.xml");
        let copy = dir.path().join("shadow.xml");
        std::fs::write(&real, b"real").unwrap();
        std::fs::write(&copy, b"overridden").unwrap();
        let shadow = Shadow { original: real.canonicalize().unwrap(), copy: copy.clone() };
        let path = format!("{}/alias/SETTINGS/Settings.XML", dir.path().display());
        let read = || resolve_with(&path, ResolveMode::Existing, Some(&shadow));
        assert_eq!(std::fs::read(read().unwrap()).unwrap(), b"overridden");
        let temp = root.join("settings/temp.xml");
        std::fs::write(&temp, b"replacement").unwrap();
        let dst = resolve_with(&path, ResolveMode::Create, Some(&shadow)).unwrap();
        rename_with_shadow(&temp, &dst, Some(&shadow)).unwrap();
        assert_eq!(std::fs::read(read().unwrap()).unwrap(), b"replacement");
        let found = || find_with(&path, Some(&shadow));
        assert_eq!(found().unwrap().entries[0].meta.len(), 11);
        std::fs::remove_file(copy).unwrap();
        assert_eq!(read(), Err(ERROR_FILE_NOT_FOUND));
        assert!(matches!(found(), Err(ERROR_FILE_NOT_FOUND)));
        assert_eq!(std::fs::read(real).unwrap(), b"real");
    }

    #[test]
    fn layout_matches_windows_x64() {
        assert_eq!(size_of::<FILETIME>(), 8);
        assert_eq!(size_of::<WIN32_FILE_ATTRIBUTE_DATA>(), 36);
        assert_eq!(size_of::<BY_HANDLE_FILE_INFORMATION>(), 52);
        assert_eq!(size_of::<WIN32_FIND_DATAW>(), 592);
        assert_eq!(size_of::<WIN32_FIND_DATAA>(), 320);
        assert_eq!(size_of::<OVERLAPPED>(), 32);
        assert_eq!(size_of::<OVERLAPPED_ENTRY>(), 32);
        assert_eq!(size_of::<CREATEFILE2_EXTENDED_PARAMETERS>(), 32);
        assert_eq!(size_of::<FILE_BASIC_INFO>(), 40);
        assert_eq!(size_of::<FILE_STANDARD_INFO>(), 24);
        assert_eq!(size_of::<FILE_DISPOSITION_INFO>(), 1);
        assert_eq!(size_of::<FILE_END_OF_FILE_INFO>(), 8);
    }

    #[test]
    fn mounts_drives_and_resolves_case_insensitively() {
        let dir = TempDir::new("case");
        std::fs::create_dir_all(dir.path().join("SubDir/Nested")).unwrap();
        std::fs::write(dir.path().join("SubDir/Nested/Data.RPF"), b"hello").unwrap();

        let letter = mount(dir.path()).unwrap();
        assert_eq!(mount(dir.path()), Some(letter));

        let p1 = resolve_path(
            &format!(r"{letter}:\subdir\NESTED\data.rpf"),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(p1, dir.path().join("SubDir/Nested/Data.RPF"));

        let p2 = resolve_path(
            &format!(r"\\?\{letter}:/../../SUBDIR/./nested/DATA.RPF"),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(p2, dir.path().join("SubDir/Nested/Data.RPF"));

        let p3 = resolve_path(
            &format!(r"{letter}:\SUBDIR\nested\NewFile.bin"),
            ResolveMode::Create,
        )
        .unwrap();
        assert_eq!(p3, dir.path().join("SubDir/Nested/NewFile.bin"));

        let z_path = resolve_path(
            &format!(
                "Z:{}",
                dir.path()
                    .join("SubDir/Nested/Data.RPF")
                    .to_string_lossy()
                    .replace('/', "\\")
            ),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(z_path, dir.path().join("SubDir/Nested/Data.RPF"));

        std::fs::write(dir.path().join("SubDir/Nested/Late.bin"), b"late").unwrap();
        let p4 = resolve_path(
            &format!(r"{letter}:\subdir\nested\LATE.BIN"),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(p4, dir.path().join("SubDir/Nested/Late.bin"));

        unmount(letter);
    }

    #[test]
    fn create_read_write_seek_and_overlapped_pread() {
        let dir = TempDir::new("rw");
        let letter = mount(dir.path()).unwrap();
        let path = w(&format!(r"{letter}:\io.bin"));

        unsafe {
            let h = CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);
            assert_eq!(last_error(), ERROR_SUCCESS);

            let dup = CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                CREATE_NEW,
                0,
                std::ptr::null_mut(),
            );
            assert_eq!(dup, INVALID_HANDLE_VALUE);
            assert_eq!(last_error(), ERROR_FILE_EXISTS);

            let data = b"0123456789ABCDEF";
            let mut written = 0u32;
            assert_eq!(
                WriteFile(
                    h,
                    data.as_ptr().cast(),
                    data.len() as u32,
                    &mut written,
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(written, 16);

            let mut size = 0i64;
            assert_eq!(GetFileSizeEx(h, &mut size), 1);
            assert_eq!(size, 16);

            let mut ov = OVERLAPPED::default();
            ov.Anonymous.Anonymous.Offset = 6;
            let mut buf = [0u8; 4];
            let mut read = 0u32;
            assert_eq!(
                ReadFile(h, buf.as_mut_ptr().cast(), 4, &mut read, &mut ov),
                1
            );
            assert_eq!(read, 4);
            assert_eq!(&buf, b"6789");

            let mut cur = 0i64;
            assert_eq!(SetFilePointerEx(h, 0, &mut cur, FILE_CURRENT), 1);
            assert_eq!(cur, 16);

            let mut eof_ov = OVERLAPPED::default();
            eof_ov.Anonymous.Anonymous.Offset = 32;
            assert_eq!(
                ReadFile(h, buf.as_mut_ptr().cast(), 4, &mut read, &mut eof_ov),
                0
            );
            assert_eq!(last_error(), ERROR_HANDLE_EOF);
            assert_eq!(GetOverlappedResult(h, &eof_ov, &mut read, 1), 0);
            assert_eq!(last_error(), ERROR_HANDLE_EOF);

            assert_eq!(SetFilePointerEx(h, 10, &mut cur, FILE_BEGIN), 1);
            assert_eq!(SetEndOfFile(h), 1);
            assert_eq!(GetFileSizeEx(h, &mut size), 1);
            assert_eq!(size, 10);

            assert_eq!(FlushFileBuffers(h), 1);
            assert_eq!(GetFileType(h), FILE_TYPE_DISK);
            assert_eq!(crate::sync::CloseHandle(h), 1);

            let h2 = CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                1,
                std::ptr::null(),
                OPEN_ALWAYS,
                0,
                std::ptr::null_mut(),
            );
            assert_ne!(h2, INVALID_HANDLE_VALUE);
            assert_eq!(last_error(), ERROR_ALREADY_EXISTS);
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            assert_eq!(GetFileInformationByHandle(h2, &mut info), 1);
            assert_eq!(info.nFileSizeLow, 10);
            assert_eq!(crate::sync::CloseHandle(h2), 1);
        }
        unmount(letter);
    }

    #[test]
    fn iocp_receives_overlapped_and_posted_completions() {
        let dir = TempDir::new("iocp");
        let letter = mount(dir.path()).unwrap();
        let path = w(&format!(r"{letter}:\async.bin"));
        std::fs::write(dir.path().join("async.bin"), b"abcdefgh").unwrap();

        unsafe {
            let h = CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                1,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);

            let port = CreateIoCompletionPort(h, std::ptr::null_mut(), 0xCAFE, 0);
            assert!(!port.is_null());

            let mut ov = OVERLAPPED::default();
            ov.Anonymous.Anonymous.Offset = 2;
            let mut out = [0u8; 4];
            let mut read = 0u32;
            assert_eq!(
                ReadFile(h, out.as_mut_ptr().cast(), 4, &mut read, &mut ov),
                1
            );
            assert_eq!(&out, b"cdef");

            let (mut bytes, mut key, mut got_ov) = (0u32, 0usize, std::ptr::null_mut());
            assert_eq!(
                GetQueuedCompletionStatus(port, &mut bytes, &mut key, &mut got_ov, 1000),
                1
            );
            assert_eq!((bytes, key, got_ov), (4, 0xCAFE, &raw mut ov));

            assert_eq!(
                GetQueuedCompletionStatus(port, &mut bytes, &mut key, &mut got_ov, 10),
                0
            );
            assert_eq!(last_error(), ERROR_WAIT_TIMEOUT);

            let port_addr = port as usize;
            let consumer = pengvin_linux::sys::tid();
            let producer = std::thread::spawn(move || {
                crate::sync::parked::on_futex(consumer);
                assert_eq!(
                    PostQueuedCompletionStatus(
                        port_addr as HANDLE,
                        77,
                        0xBEEF,
                        std::ptr::null_mut()
                    ),
                    1
                );
            });
            let mut entries = [OVERLAPPED_ENTRY::default(); 4];
            let mut removed = 0u32;
            assert_eq!(
                GetQueuedCompletionStatusEx(port, entries.as_mut_ptr(), 4, &mut removed, 2000, 0),
                1
            );
            producer.join().unwrap();
            assert_eq!(removed, 1);
            assert_eq!(entries[0].lpCompletionKey, 0xBEEF);
            assert_eq!(entries[0].dwNumberOfBytesTransferred, 77);

            assert_eq!(crate::sync::CloseHandle(h), 1);
            assert_eq!(crate::sync::CloseHandle(port), 1);
        }
        unmount(letter);
    }

    #[test]
    fn find_files_wildcards_and_directory_ops() {
        let dir = TempDir::new("find");
        let letter = mount(dir.path()).unwrap();
        let sub = w(&format!(r"{letter}:\Pack"));

        unsafe {
            assert_eq!(CreateDirectoryW(sub.as_ptr(), std::ptr::null()), 1);
            std::fs::write(dir.path().join("Pack/Alpha.rpf"), b"123").unwrap();
            std::fs::write(dir.path().join("Pack/beta.RPF"), b"4567").unwrap();
            std::fs::write(dir.path().join("Pack/readme"), b"ok").unwrap();

            let mut data = WIN32_FIND_DATAW::default();
            let pat = w(&format!(r"{letter}:\pack\*.rpf"));
            let fh = FindFirstFileW(pat.as_ptr(), &mut data);
            assert_ne!(fh, INVALID_HANDLE_VALUE);
            let mut names = Vec::new();
            loop {
                let end = data
                    .cFileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(MAX_PATH);
                names.push(String::from_utf16_lossy(&data.cFileName[..end]));
                if FindNextFileW(fh, &mut data) == 0 {
                    assert_eq!(last_error(), ERROR_NO_MORE_FILES);
                    break;
                }
            }
            assert_eq!(FindClose(fh), 1);
            assert_eq!(names, ["Alpha.rpf", "beta.RPF"]);

            assert!(wildcard_matches("*.*", "readme"));
            assert!(wildcard_matches("?lpha.*", "Alpha.rpf"));
            assert!(!wildcard_matches("*.txt", "Alpha.rpf"));

            let from = w(&format!(r"{letter}:\pack\alpha.rpf"));
            let to = w(&format!(r"{letter}:\pack\moved.rpf"));
            assert_eq!(
                MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING),
                1
            );
            assert_eq!(GetFileAttributesW(from.as_ptr()), INVALID_FILE_ATTRIBUTES);
            assert_ne!(GetFileAttributesW(to.as_ptr()), INVALID_FILE_ATTRIBUTES);

            let mut ex = WIN32_FILE_ATTRIBUTE_DATA::default();
            assert_eq!(
                GetFileAttributesExW(to.as_ptr(), GetFileExInfoStandard, (&raw mut ex).cast()),
                1
            );
            assert_eq!(ex.nFileSizeLow, 3);

            assert_eq!(DeleteFileW(to.as_ptr()), 1);
            assert_eq!(
                DeleteFileW(w(&format!(r"{letter}:\pack\beta.rpf")).as_ptr()),
                1
            );
            assert_eq!(
                DeleteFileW(w(&format!(r"{letter}:\pack\readme")).as_ptr()),
                1
            );
            assert_eq!(RemoveDirectoryW(sub.as_ptr()), 1);
        }
        unmount(letter);
    }

    #[test]
    fn disk_space_and_delete_on_close() {
        let dir = TempDir::new("disk");
        let letter = mount(dir.path()).unwrap();
        let root = w(&format!(r"{letter}:\"));

        unsafe {
            let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
            assert_eq!(
                GetDiskFreeSpaceExW(root.as_ptr(), &mut avail, &mut total, &mut free),
                1
            );
            assert!(total > 0);
            assert!(avail <= total);

            let tmp = w(&format!(r"{letter}:\ephemeral.tmp"));
            let h = CreateFileW(
                tmp.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_FLAG_DELETE_ON_CLOSE,
                std::ptr::null_mut(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);
            assert!(dir.path().join("ephemeral.tmp").is_file());
            assert_eq!(crate::sync::CloseHandle(h), 1);
            assert!(!dir.path().join("ephemeral.tmp").exists());
        }
        unmount(letter);
    }

    #[test]
    fn unified_handle_table_duplicate_and_delete_on_close() {
        let dir = TempDir::new("dup");
        let letter = mount(dir.path()).unwrap();
        let tmp = w(&format!(r"{letter}:\shared.tmp"));

        unsafe {
            let h = CreateFileW(
                tmp.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                CREATE_ALWAYS,
                FILE_FLAG_DELETE_ON_CLOSE,
                std::ptr::null_mut(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);
            assert!(is_fs_handle(h));

            let mut written = 0u32;
            assert_eq!(
                WriteFile(
                    h,
                    b"ping".as_ptr().cast(),
                    4,
                    &mut written,
                    std::ptr::null_mut()
                ),
                1
            );

            let mut dup: HANDLE = std::ptr::null_mut();
            let cur_proc = crate::sync::CURRENT_PROCESS_HANDLE;
            assert_eq!(
                crate::sync::DuplicateHandle(cur_proc, h, cur_proc, &mut dup, 0, 0, 2),
                1
            );
            assert_ne!(dup, h);
            assert!(is_fs_handle(dup));

            assert_eq!(crate::sync::CloseHandle(h), 1);
            assert!(!is_fs_handle(h));
            assert!(dir.path().join("shared.tmp").is_file());

            let mut ov = OVERLAPPED::default();
            let mut buf = [0u8; 4];
            let mut read = 0u32;
            assert_eq!(
                ReadFile(dup, buf.as_mut_ptr().cast(), 4, &mut read, &mut ov),
                1
            );
            assert_eq!(&buf, b"ping");

            assert_eq!(crate::sync::CloseHandle(dup), 1);
            assert!(!is_fs_handle(dup));
            assert!(!dir.path().join("shared.tmp").exists());
        }
        unmount(letter);
    }

    #[test]
    fn last_error_is_shared_with_thread_module() {
        let dir = TempDir::new("lasterr");
        let letter = mount(dir.path()).unwrap();
        let missing = w(&format!(r"{letter}:\does_not_exist.bin"));

        unsafe {
            let h = CreateFileW(
                missing.as_ptr(),
                GENERIC_READ,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            assert_eq!(h, INVALID_HANDLE_VALUE);
            assert_eq!(crate::thread::last_error(), ERROR_FILE_NOT_FOUND);
            assert_eq!(last_error(), ERROR_FILE_NOT_FOUND);
        }
        unmount(letter);
    }

    #[test]
    fn overlapped_hevent_signaling_and_iocp_suppression() {
        let dir = TempDir::new("ov_event");
        let letter = mount(dir.path()).unwrap();
        let path = w(&format!(r"{letter}:\ev.bin"));
        std::fs::write(dir.path().join("ev.bin"), b"ABCDEFGH").unwrap();

        unsafe {
            let h = CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            );
            assert_ne!(h, INVALID_HANDLE_VALUE);

            let port = CreateIoCompletionPort(h, std::ptr::null_mut(), 0x1234, 0);
            assert!(!port.is_null());

            let ev = crate::sync::CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
            assert!(!ev.is_null());
            assert_eq!(
                crate::sync::WaitForSingleObject(ev, 0),
                crate::sync::WAIT_TIMEOUT
            );

            let mut ov = OVERLAPPED {
                hEvent: ev,
                ..OVERLAPPED::default()
            };
            let mut buf = [0u8; 4];
            let mut n = 0u32;
            assert_eq!(ReadFile(h, buf.as_mut_ptr().cast(), 4, &mut n, &mut ov), 1);
            assert_eq!(&buf, b"ABCD");
            assert_eq!(
                crate::sync::WaitForSingleObject(ev, 0),
                crate::sync::WAIT_OBJECT_0
            );
            let (mut bytes, mut key, mut got_ov) = (0u32, 0usize, std::ptr::null_mut());
            assert_eq!(
                GetQueuedCompletionStatus(port, &mut bytes, &mut key, &mut got_ov, 100),
                1
            );
            assert_eq!((bytes, key, got_ov), (4, 0x1234, &raw mut ov));

            assert_eq!(crate::sync::ResetEvent(ev), 1);
            let mut ov2 = OVERLAPPED {
                hEvent: (ev as usize | 1) as HANDLE,
                ..OVERLAPPED::default()
            };
            ov2.Anonymous.Anonymous.Offset = 4;
            assert_eq!(
                WriteFile(h, b"wxyz".as_ptr().cast(), 4, &mut n, &mut ov2),
                1
            );
            assert_eq!(
                crate::sync::WaitForSingleObject(ev, 0),
                crate::sync::WAIT_OBJECT_0
            );
            assert_eq!(
                GetQueuedCompletionStatus(port, &mut bytes, &mut key, &mut got_ov, 10),
                0
            );
            assert_eq!(last_error(), ERROR_WAIT_TIMEOUT);

            assert_eq!(crate::sync::CloseHandle(ev), 1);
            assert_eq!(crate::sync::CloseHandle(port), 1);
            assert_eq!(crate::sync::CloseHandle(h), 1);
        }
        unmount(letter);
    }

    #[test]
    fn read_file_reads_into_the_card_driver_s_watched_pages() {
        use crate::winmem::tests::{DriverPages, serial};
        const PAGE: usize = pengvin_linux::mem::PAGE;
        let _serial = serial();
        let pages = DriverPages::new();
        let dir = TempDir::new("readwatched");
        let path = dir.path().join("data.bin");
        let data: Vec<u8> = (0..3 * PAGE).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let h = create_file_inner(path.to_str().unwrap(), GENERIC_READ, OPEN_EXISTING, 0);
        assert_ne!(h, INVALID_HANDLE_VALUE);
        let mut read = 0u32;
        let into = (pages.at + PAGE) as *mut c_void;
        // SAFETY: two committed read-write pages of the test.
        let ok = unsafe { ReadFile(h, into, 2 * PAGE as u32, &mut read, std::ptr::null_mut()) };
        assert_eq!((ok, last_error()), (1, ERROR_SUCCESS), "a sequential read");
        assert_eq!(read, 2 * PAGE as u32);
        // SAFETY: as above.
        let landed = unsafe { std::slice::from_raw_parts(into.cast::<u8>(), 2 * PAGE) };
        assert_eq!(landed, &data[..2 * PAGE]);
        assert_eq!(pages.listed(), [PAGE, 2 * PAGE], "the pages read into read as written");

        let mut ov = OVERLAPPED::default();
        ov.Anonymous.Anonymous.Offset = PAGE as u32;
        let into = (pages.at + 3 * PAGE + 100) as *mut c_void;
        // SAFETY: 64 bytes of a committed read-write page of the test.
        let ok = unsafe { ReadFile(h, into, 64, &mut read, &mut ov) };
        assert_eq!((ok, last_error()), (1, ERROR_SUCCESS), "an overlapped read");
        assert_eq!(read, 64);
        assert_eq!(pages.listed(), [PAGE, 2 * PAGE, 3 * PAGE]);
        assert_eq!(crate::sync::CloseHandle(h), 1);
    }
}
