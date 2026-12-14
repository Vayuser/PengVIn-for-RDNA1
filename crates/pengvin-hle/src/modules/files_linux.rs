#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::{CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use pengvin_win32::fs::{self, ResolveMode};

use super::xgameruntime::put;
use crate::{HleExport, HleModule, hle_export};

type Handle = *mut c_void;
type File = *mut c_void;

pub(crate) fn mount(root: &Path) -> Option<char> {
    let letter = fs::mount(root)?;
    tracing::info!(drive = %letter, root = %root.display(), "virtual drive");
    Some(letter)
}

/// Fixed drive letter: `G:` for the title package, `T:` for temporary files.
pub fn mount_at(letter: char, root: &Path) {
    let letter = letter.to_ascii_uppercase();
    if !letter.is_ascii_uppercase() {
        return;
    }
    tracing::info!(drive = %letter, root = %root.display(), "virtual drive");
    fs::mount_at(letter, root);
}


// Their Win32 forms, exported as they are: the title calls them with the Win32 contract their
// `unsafe` states.
use pengvin_win32::fs::{
    CreateDirectoryW, CreateFile2, CreateFileA, DeleteFileA, DeleteFileW, FindFirstFileExW,
    FindFirstFileW, GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetFileAttributesA,
    GetFileAttributesW, MoveFileExW, RemoveDirectoryW, SetCurrentDirectoryA, SetFileAttributesW,
};

/// For our own modules too (DirectStorage opens the title's files with it).
pub(crate) extern "win64" fn CreateFileW(
    path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flags: u32,
    template: Handle,
) -> Handle {
    // SAFETY: forwarded from title/HLE caller with Win32 contract.
    unsafe { fs::CreateFileW(path, access, share, security, disposition, flags, template) }
}

pub(crate) extern "win64" fn GetFileAttributesExW(
    path: *const u16,
    level: i32,
    info: *mut c_void,
) -> i32 {
    // SAFETY: forwarded from title/HLE caller with Win32 contract.
    unsafe { fs::GetFileAttributesExW(path, level, info) }
}


const WIN_O_WRONLY: i32 = 0x0001;
const WIN_O_RDWR: i32 = 0x0002;
const WIN_O_APPEND: i32 = 0x0008;
const WIN_O_CREAT: i32 = 0x0100;
const WIN_O_TRUNC: i32 = 0x0200;
const WIN_O_EXCL: i32 = 0x0400;

const WIN_S_IWRITE: i32 = 0x0080;

/// MSVC x64 `struct _stat64` (56 bytes).
#[repr(C)]
#[derive(Default)]
struct WinStat64 {
    st_dev: u32,
    st_ino: u16,
    st_mode: u16,
    st_nlink: i16,
    st_uid: i16,
    st_gid: i16,
    st_rdev: u32,
    st_size: i64,
    st_atime: i64,
    st_mtime: i64,
    st_ctime: i64,
}

/// MSVC x64 `struct _stat64i32` (48 bytes).
#[repr(C)]
#[derive(Default)]
struct WinStat64i32 {
    st_dev: u32,
    st_ino: u16,
    st_mode: u16,
    st_nlink: i16,
    st_uid: i16,
    st_gid: i16,
    st_rdev: u32,
    st_size: i32,
    st_atime: i64,
    st_mtime: i64,
    st_ctime: i64,
}

/// MSVC x64 `struct __utimbuf64` (16 bytes).
#[repr(C)]
struct WinUtimbuf64 {
    actime: i64,
    modtime: i64,
}

/// Only for a string pointer the title passed to one of this file's exports, which the CRT makes NUL-terminated.
fn title_wide(at: *const u16) -> Option<String> {
    // SAFETY: null or a NUL-terminated UTF-16 string per the CRT's contract (this fn's doc).
    unsafe { fs::wide_to_string(at) }
}

fn title_narrow(at: *const c_char) -> Option<String> {
    // SAFETY: null or a NUL-terminated C string per the CRT's contract (see [`title_wide`]).
    unsafe { fs::narrow_to_string(at) }
}

fn set_errno(err: c_int) {
    pengvin_win32::crt::set_host_errno(err);
}

fn get_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn host_failed<T>(failed: T) -> T {
    set_errno(get_errno());
    failed
}

fn win32_to_errno(code: u32) -> c_int {
    match code {
        fs::ERROR_FILE_NOT_FOUND | fs::ERROR_PATH_NOT_FOUND => libc::ENOENT,
        fs::ERROR_ACCESS_DENIED => libc::EACCES,
        fs::ERROR_FILE_EXISTS | fs::ERROR_ALREADY_EXISTS => libc::EEXIST,
        fs::ERROR_INVALID_PARAMETER | fs::ERROR_INVALID_NAME => libc::EINVAL,
        fs::ERROR_DIR_NOT_EMPTY => libc::ENOTEMPTY,
        fs::ERROR_DISK_FULL => libc::ENOSPC,
        _ => libc::EIO,
    }
}

fn resolve_c_path(win_path: &str, mode: ResolveMode) -> Result<(PathBuf, CString), c_int> {
    let host = fs::resolve_path(win_path, mode).map_err(win32_to_errno)?;
    let c_path = CString::new(host.as_os_str().as_bytes()).ok().ok_or(libc::EINVAL)?;
    Ok((host, c_path))
}

fn parse_fopen_mode(raw: &str) -> Option<(CString, ResolveMode)> {
    let base = raw.split(',').next().unwrap_or(raw).trim();
    let mut posix = String::with_capacity(base.len());
    for ch in base.chars() {
        match ch {
            'r' | 'w' | 'a' | '+' | 'b' | 'x' => posix.push(ch),
            't' | 'c' | 'n' | 'S' | 'R' | 'T' | 'D' | ' ' => {}
            _ => return None,
        }
    }
    let resolve_mode = match posix.as_bytes().first().copied()? {
        b'r' => ResolveMode::Existing,
        b'w' | b'a' => ResolveMode::Create,
        _ => return None,
    };
    let c_mode = CString::new(posix).ok()?;
    Some((c_mode, resolve_mode))
}

fn fopen_inner(path: &str, mode: &str) -> File {
    let Some((c_mode, resolve_mode)) = parse_fopen_mode(mode) else {
        set_errno(libc::EINVAL);
        return std::ptr::null_mut();
    };
    let (host, c_path) = match resolve_c_path(path, resolve_mode) {
        Ok(pair) => pair,
        Err(err) => {
            set_errno(err);
            return std::ptr::null_mut();
        }
    };
    // SAFETY: `c_path` and `c_mode` are valid NUL-terminated C strings.
    let fp = unsafe { libc::fopen(c_path.as_ptr(), c_mode.as_ptr()) };
    if fp.is_null() {
        return host_failed(std::ptr::null_mut());
    }
    if !fp.is_null() && resolve_mode == ResolveMode::Create {
        fs::invalidate_parent_cache(&host);
    }
    fp.cast()
}

fn fopen_s_inner(out: *mut File, path: Option<String>, mode: Option<String>) -> i32 {
    if out.is_null() {
        set_errno(libc::EINVAL);
        return libc::EINVAL;
    }
    put(out, std::ptr::null_mut());
    let (Some(path), Some(mode)) = (path, mode) else {
        set_errno(libc::EINVAL);
        return libc::EINVAL;
    };
    let fp = fopen_inner(&path, &mode);
    if fp.is_null() {
        let err = pengvin_win32::crt::errno();
        return if err != 0 { err } else { libc::ENOENT };
    }
    put(out, fp);
    0
}

fn open_inner(path: &str, flags: i32, mode: i32) -> i32 {
    let mut posix_flags = match flags & 3 {
        WIN_O_WRONLY => libc::O_WRONLY,
        WIN_O_RDWR => libc::O_RDWR,
        _ => libc::O_RDONLY,
    };
    if flags & WIN_O_APPEND != 0 {
        posix_flags |= libc::O_APPEND;
    }
    let creates = flags & WIN_O_CREAT != 0;
    if creates {
        posix_flags |= libc::O_CREAT;
    }
    if flags & WIN_O_TRUNC != 0 {
        posix_flags |= libc::O_TRUNC;
    }
    if flags & WIN_O_EXCL != 0 {
        posix_flags |= libc::O_EXCL;
    }
    let resolve_mode = if creates {
        ResolveMode::Create
    } else {
        ResolveMode::Existing
    };
    let (host, c_path) = match resolve_c_path(path, resolve_mode) {
        Ok(pair) => pair,
        Err(err) => {
            set_errno(err);
            return -1;
        }
    };
    // On Windows, `_S_IWRITE` selects writable vs read-only (all files remain
    // readable). Default to `0o644` when `_S_IWRITE` is set or `mode == 0`.
    let posix_mode: libc::c_uint = if creates {
        if mode == 0 || mode & WIN_S_IWRITE != 0 {
            0o644
        } else {
            0o444
        }
    } else {
        0
    };
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    let fd = unsafe { libc::open(c_path.as_ptr(), posix_flags, posix_mode) };
    if fd < 0 {
        return host_failed(-1);
    }
    if fd >= 0 && creates {
        fs::invalidate_parent_cache(&host);
    }
    fd
}

fn host_stat(path: &str) -> Result<std::fs::Metadata, c_int> {
    let (host, _) = resolve_c_path(path, ResolveMode::Existing)?;
    std::fs::metadata(host).map_err(io_errno)
}

/// The errno of a failed host call made through `std`.
fn io_errno(err: std::io::Error) -> c_int {
    err.raw_os_error().unwrap_or(libc::EIO)
}

fn unix_mode_to_win_stat_mode(mode: libc::mode_t) -> u16 {
    let file_type = match mode & libc::S_IFMT {
        libc::S_IFDIR => 0x4000u16,
        libc::S_IFCHR => 0x2000u16,
        libc::S_IFIFO => 0x1000u16,
        _ => 0x8000u16,
    };
    let perms = (mode & 0o777) as u16;
    file_type | perms
}

pub(crate) extern "win64" fn _wfopen(path: *const u16, mode: *const u16) -> File {
    let (Some(path), Some(mode)) = (title_wide(path), title_wide(mode)) else {
        set_errno(libc::EINVAL);
        return std::ptr::null_mut();
    };
    fopen_inner(&path, &mode)
}

pub(crate) extern "win64" fn _wfopen_s(out: *mut File, path: *const u16, mode: *const u16) -> i32 {
    let path = title_wide(path);
    let mode = title_wide(mode);
    fopen_s_inner(out, path, mode)
}

pub(crate) extern "win64" fn _wfsopen(path: *const u16, mode: *const u16, _share: i32) -> File {
    _wfopen(path, mode)
}

pub(crate) extern "win64" fn _fsopen(path: *const c_char, mode: *const c_char, _share: i32) -> File {
    fopen(path, mode)
}

fn win32_failed() -> i32 {
    set_errno(win32_to_errno(fs::last_error()));
    -1
}

pub(crate) extern "win64" fn _wchdir(path: *const u16) -> i32 {
    // SAFETY: title/HLE caller passes a NUL-terminated UTF-16 string (or null).
    if unsafe { fs::SetCurrentDirectoryW(path) } == 0 {
        return win32_failed();
    }
    0
}

pub(crate) extern "win64" fn _wremove(path: *const u16) -> i32 {
    // SAFETY: as above.
    if unsafe { fs::DeleteFileW(path) } == 0 {
        return win32_failed();
    }
    0
}

pub(crate) extern "win64" fn _wrmdir(path: *const u16) -> i32 {
    // SAFETY: as above.
    if unsafe { fs::RemoveDirectoryW(path) } == 0 {
        return win32_failed();
    }
    0
}

/// `_wrename`: fails when `to` exists, as the CRT's does.
pub(crate) extern "win64" fn _wrename(from: *const u16, to: *const u16) -> i32 {
    // SAFETY: as above, two paths.
    if unsafe { fs::MoveFileExW(from, to, 0) } == 0 {
        return win32_failed();
    }
    0
}

pub(crate) extern "win64" fn _wgetcwd(buf: *mut u16, size: i32) -> *mut u16 {
    // SAFETY: asking the length only.
    let needed = unsafe { fs::GetCurrentDirectoryW(0, std::ptr::null_mut()) } as usize;
    if needed == 0 {
        win32_failed();
        return std::ptr::null_mut();
    }
    let (out, room) = if buf.is_null() {
        let room = needed.max(size.max(0) as usize);
        // SAFETY: a block the caller frees.
        (unsafe { libc::malloc(room * 2) }.cast::<u16>(), room)
    } else {
        (buf, size.max(0) as usize)
    };
    if out.is_null() {
        set_errno(libc::ENOMEM);
        return std::ptr::null_mut();
    }
    if room < needed {
        set_errno(libc::ERANGE);
        return std::ptr::null_mut();
    }
    // SAFETY: `out` holds `room` units, enough for the path and its NUL.
    if unsafe { fs::GetCurrentDirectoryW(room as u32, out) } == 0 {
        win32_failed();
        return std::ptr::null_mut();
    }
    out
}

pub(crate) extern "win64" fn fopen(path: *const c_char, mode: *const c_char) -> File {
    let (Some(path), Some(mode)) = (title_narrow(path), title_narrow(mode)) else {
        set_errno(libc::EINVAL);
        return std::ptr::null_mut();
    };
    fopen_inner(&path, &mode)
}

pub(crate) extern "win64" fn fopen_s(
    out: *mut File,
    path: *const c_char,
    mode: *const c_char,
) -> i32 {
    let path = title_narrow(path);
    let mode = title_narrow(mode);
    fopen_s_inner(out, path, mode)
}

/// `_open(path, flags[, mode])` is variadic; on x64 the optional integer
/// travels in the third register either way.
pub(crate) extern "win64" fn _open(path: *const c_char, flags: i32, mode: i32) -> i32 {
    let Some(path) = title_narrow(path) else {
        set_errno(libc::EINVAL);
        return -1;
    };
    open_inner(&path, flags, mode)
}

pub(crate) extern "win64" fn _wopen(path: *const u16, flags: i32, mode: i32) -> i32 {
    let Some(path) = title_wide(path) else {
        set_errno(libc::EINVAL);
        return -1;
    };
    open_inner(&path, flags, mode)
}

pub(crate) extern "win64" fn _wstat64(path: *const u16, stat: *mut c_void) -> i32 {
    if stat.is_null() {
        set_errno(libc::EINVAL);
        return -1;
    }
    let Some(path) = title_wide(path) else {
        set_errno(libc::EINVAL);
        return -1;
    };
    let st = match host_stat(&path) {
        Ok(s) => s,
        Err(err) => {
            set_errno(err);
            return -1;
        }
    };
    put(
        stat.cast(),
        WinStat64 {
            st_dev: st.dev() as u32,
            st_ino: st.ino() as u16,
            st_mode: unix_mode_to_win_stat_mode(st.mode()),
            st_nlink: st.nlink().min(i16::MAX as u64) as i16,
            st_uid: 0,
            st_gid: 0,
            st_rdev: st.rdev() as u32,
            st_size: st.size() as i64,
            st_atime: st.atime(),
            st_mtime: st.mtime(),
            st_ctime: st.ctime(),
        },
    );
    0
}

pub(crate) extern "win64" fn _stat64i32(path: *const c_char, stat: *mut c_void) -> i32 {
    if stat.is_null() {
        set_errno(libc::EINVAL);
        return -1;
    }
    let Some(path) = title_narrow(path) else {
        set_errno(libc::EINVAL);
        return -1;
    };
    let st = match host_stat(&path) {
        Ok(s) => s,
        Err(err) => {
            set_errno(err);
            return -1;
        }
    };
    put(
        stat.cast(),
        WinStat64i32 {
            st_dev: st.dev() as u32,
            st_ino: st.ino() as u16,
            st_mode: unix_mode_to_win_stat_mode(st.mode()),
            st_nlink: st.nlink().min(i16::MAX as u64) as i16,
            st_uid: 0,
            st_gid: 0,
            st_rdev: st.rdev() as u32,
            st_size: st.size().min(i32::MAX as u64) as i32,
            st_atime: st.atime(),
            st_mtime: st.mtime(),
            st_ctime: st.ctime(),
        },
    );
    0
}

pub(crate) extern "win64" fn remove(path: *const c_char) -> i32 {
    let Some(path) = title_narrow(path) else {
        set_errno(libc::EINVAL);
        return -1;
    };
    let host = match resolve_c_path(&path, ResolveMode::Existing) {
        Ok((host, _)) => host,
        Err(err) => {
            set_errno(err);
            return -1;
        }
    };
    // As the C library's `remove`: a file, else an empty directory.
    let removed = std::fs::remove_file(&host).or_else(|err| match err.raw_os_error() {
        Some(libc::EISDIR) => std::fs::remove_dir(&host),
        _ => Err(err),
    });
    if let Err(err) = removed {
        set_errno(io_errno(err));
        return -1;
    }
    fs::invalidate_parent_cache(&host);
    0
}

pub(crate) extern "win64" fn _wchmod(path: *const u16, mode: i32) -> i32 {
    let Some(path) = title_wide(path) else {
        set_errno(libc::EINVAL);
        return -1;
    };
    let host = match resolve_c_path(&path, ResolveMode::Existing) {
        Ok((host, _)) => host,
        Err(err) => {
            set_errno(err);
            return -1;
        }
    };
    let st = match std::fs::metadata(&host) {
        Ok(st) => st,
        Err(err) => {
            set_errno(io_errno(err));
            return -1;
        }
    };
    let current = st.mode() & 0o777;
    let next = if mode & WIN_S_IWRITE != 0 {
        current | 0o200
    } else {
        current & !0o222
    };
    match std::fs::set_permissions(host, std::fs::Permissions::from_mode(next)) {
        Ok(()) => 0,
        Err(err) => {
            set_errno(io_errno(err));
            -1
        }
    }
}

pub(crate) extern "win64" fn _wutime64(path: *const u16, times: *mut c_void) -> i32 {
    let Some(path) = title_wide(path) else {
        set_errno(libc::EINVAL);
        return -1;
    };
    let (_, c_path) = match resolve_c_path(&path, ResolveMode::Existing) {
        Ok(pair) => pair,
        Err(err) => {
            set_errno(err);
            return -1;
        }
    };
    if times.is_null() {
        // SAFETY: NULL `times` updates atime/mtime to the current time.
        if unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), std::ptr::null(), 0) } != 0 {
            return host_failed(-1);
        }
        return 0;
    }
    // SAFETY: caller guarantees non-null `times` points to `struct __utimbuf64`.
    let ut = unsafe { &*times.cast::<WinUtimbuf64>() };
    let ts = [
        libc::timespec {
            tv_sec: ut.actime,
            tv_nsec: 0,
        },
        libc::timespec {
            tv_sec: ut.modtime,
            tv_nsec: 0,
        },
    ];
    // SAFETY: `c_path` is NUL-terminated and `ts` has 2 valid entries.
    if unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), ts.as_ptr(), 0) } != 0 {
        return host_failed(-1);
    }
    0
}


const FIOPEN: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEBDHH@Z";
const FIOPEN_WIDE: &str = "?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z";

fn fiopen_mode(mode: i32) -> Option<&'static str> {
    const IN: i32 = 0x01;
    const OUT: i32 = 0x02;
    const APP: i32 = 0x08;
    const TRUNC: i32 = 0x10;
    const BINARY: i32 = 0x20;
    let bin = mode & BINARY != 0;
    match mode & (IN | OUT | APP | TRUNC) {
        0x02 | 0x12 => Some(if bin { "wb" } else { "w" }),
        0x08 | 0x0A => Some(if bin { "ab" } else { "a" }),
        0x01 => Some(if bin { "rb" } else { "r" }),
        0x03 => Some(if bin { "r+b" } else { "r+" }),
        0x13 => Some(if bin { "w+b" } else { "w+" }),
        0x09 | 0x0B => Some(if bin { "a+b" } else { "a+" }),
        _ => None,
    }
}

fn fiopen_inner(path: &str, mode: i32) -> File {
    const ATE: i32 = 0x04;
    let Some(mode_str) = fiopen_mode(mode) else {
        set_errno(libc::EINVAL);
        return std::ptr::null_mut();
    };
    let fp = fopen_inner(path, mode_str);
    if !fp.is_null() && mode & ATE != 0 {
        // SAFETY: `fp` was just returned by `libc::fopen`.
        if unsafe { libc::fseek(fp.cast(), 0, libc::SEEK_END) } != 0 {
            set_errno(get_errno());
            // SAFETY: `fp` is the open `FILE*` from `libc::fopen` above, closed only here.
            unsafe { libc::fclose(fp.cast()) };
            return std::ptr::null_mut();
        }
    }
    fp
}

/// `_Fiopen(const wchar_t* path, ios_base::openmode, int protection)`.
extern "win64" fn fiopen_wide(path: *const u16, mode: i32, _protection: i32) -> File {
    let Some(path) = title_wide(path) else {
        set_errno(libc::EINVAL);
        return std::ptr::null_mut();
    };
    fiopen_inner(&path, mode)
}

/// `_Fiopen(const char* path, ios_base::openmode, int protection)`.
extern "win64" fn fiopen(path: *const c_char, mode: i32, _protection: i32) -> File {
    let Some(path) = title_narrow(path) else {
        set_errno(libc::EINVAL);
        return std::ptr::null_mut();
    };
    fiopen_inner(&path, mode)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "files",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-file-*",
            "api-ms-win-core-processenvironment-*",
            "ucrtbase.dll",
            "api-ms-win-crt-stdio-*",
            "api-ms-win-crt-filesystem-*",
            "api-ms-win-crt-environment-*",
            "api-ms-win-crt-time-*",
            "msvcp140.dll",
        ],
        exports: vec![
            hle_export!(CreateFileW),
            hle_export!(CreateFileA),
            hle_export!(CreateFile2),
            hle_export!(DeleteFileA),
            hle_export!(DeleteFileW),
            hle_export!(RemoveDirectoryW),
            hle_export!(SetFileAttributesW),
            hle_export!(GetFileAttributesA),
            hle_export!(CreateDirectoryW),
            hle_export!(GetFileAttributesW),
            hle_export!(GetFileAttributesExW),
            hle_export!(GetDiskFreeSpaceExW),
            hle_export!(GetDiskFreeSpaceW),
            hle_export!(FindFirstFileW),
            hle_export!(FindFirstFileExW),
            hle_export!(MoveFileExW),
            hle_export!(SetCurrentDirectoryA),
            hle_export!(_wfopen),
            hle_export!(_wfopen_s),
            hle_export!(_wfsopen),
            hle_export!(fopen),
            hle_export!(fopen_s),
            hle_export!(_open),
            hle_export!(_wopen),
            hle_export!(_wstat64),
            hle_export!(_stat64i32),
            hle_export!(remove),
            hle_export!(_wchmod),
            hle_export!(_wutime64),
            hle_export!(_fsopen),
            hle_export!(_wchdir),
            hle_export!(_wremove),
            hle_export!(_wrmdir),
            hle_export!(_wrename),
            hle_export!(_wgetcwd),
            HleExport {
                name: FIOPEN,
                address: fiopen as *const () as usize,
            },
            HleExport {
                name: FIOPEN_WIDE,
                address: fiopen_wide as *const () as usize,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};
    use std::os::unix::fs::PermissionsExt;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn crt_struct_layouts_match_ucrt_x64() {
        assert_eq!(size_of::<WinStat64>(), 56);
        assert_eq!(offset_of!(WinStat64, st_rdev), 16);
        assert_eq!(offset_of!(WinStat64, st_size), 24);
        assert_eq!(offset_of!(WinStat64, st_atime), 32);
        assert_eq!(size_of::<WinStat64i32>(), 48);
        assert_eq!(offset_of!(WinStat64i32, st_rdev), 16);
        assert_eq!(offset_of!(WinStat64i32, st_size), 20);
        assert_eq!(offset_of!(WinStat64i32, st_atime), 24);
        assert_eq!(size_of::<WinUtimbuf64>(), 16);
    }

    #[test]
    fn title_file_calls_land_in_the_host_folder_natively() {
        let dir = tempfile::tempdir().unwrap();
        let letter = mount(dir.path()).unwrap();
        assert_eq!(mount(dir.path()), Some(letter));

        let sub = w(&format!(r"{letter}:\Assets"));
        // SAFETY: each call below passes NUL-terminated UTF-16 or C paths that outlive it, and
        // nulls where Win32 allows them.
        assert_ne!(unsafe { CreateDirectoryW(sub.as_ptr(), std::ptr::null()) }, 0);

        let file = w(&format!(r"{letter}:\assets\Test.bin"));
        let h = CreateFileW(
            file.as_ptr(),
            fs::GENERIC_WRITE,
            0,
            std::ptr::null(),
            fs::CREATE_ALWAYS,
            0,
            std::ptr::null_mut(),
        );
        assert_ne!(h, fs::INVALID_HANDLE_VALUE);
        assert_eq!(pengvin_win32::sync::CloseHandle(h), 1);
        assert!(dir.path().join("Assets/Test.bin").is_file());

        let narrow = format!("{letter}:/ASSETS/test.bin\0");
        // SAFETY: as above.
        let (attributes, h2) = unsafe {
            (
                GetFileAttributesA(narrow.as_ptr().cast()),
                CreateFile2(
                    w(&format!(r"{letter}:\ASSETS\TEST.BIN")).as_ptr(),
                    fs::GENERIC_READ,
                    1,
                    fs::OPEN_EXISTING,
                    std::ptr::null(),
                ),
            )
        };
        assert_ne!(attributes, fs::INVALID_FILE_ATTRIBUTES);
        assert_ne!(h2, fs::INVALID_HANDLE_VALUE);
        assert_eq!(pengvin_win32::sync::CloseHandle(h2), 1);

        let moved = w(&format!(r"{letter}:\Assets\Renamed.bin"));
        // SAFETY: as above.
        let renamed =
            unsafe { MoveFileExW(file.as_ptr(), moved.as_ptr(), fs::MOVEFILE_REPLACE_EXISTING) };
        assert_ne!(renamed, 0);
        assert!(dir.path().join("Assets/Renamed.bin").is_file());
        // SAFETY: as above.
        let (deleted, removed) =
            unsafe { (DeleteFileW(moved.as_ptr()), RemoveDirectoryW(sub.as_ptr())) };
        assert_ne!(deleted, 0);
        assert_ne!(removed, 0);

        fs::unmount(letter);
    }

    #[test]
    fn crt_path_exports_resolve_virtual_drives() {
        let dir = tempfile::tempdir().unwrap();
        let letter = mount(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("Sub")).unwrap();

        let narrow_path = format!("{letter}:/sub/CrtFile.txt\0");
        let fp = fopen(narrow_path.as_ptr().cast(), c"wb, ccs=UTF-8".as_ptr());
        assert!(!fp.is_null());
        // SAFETY: `fp` is a non-null open `FILE*` from `fopen`; the source holds 6 bytes.
        unsafe {
            assert_eq!(libc::fwrite(b"hello!".as_ptr().cast(), 1, 6, fp.cast()), 6);
            assert_eq!(libc::fclose(fp.cast()), 0);
        }
        assert!(dir.path().join("Sub/CrtFile.txt").is_file());

        let mut fp2: File = std::ptr::null_mut();
        assert_eq!(
            _wfopen_s(
                &mut fp2,
                w(&format!(r"{letter}:\SUB\crtfile.txt")).as_ptr(),
                w("rb").as_ptr(),
            ),
            0
        );
        assert!(!fp2.is_null());
        let mut buf = [0u8; 6];
        // SAFETY: `fp2` is a non-null open `FILE*` from `_wfopen_s`; `buf` holds 6 bytes.
        unsafe {
            assert_eq!(libc::fread(buf.as_mut_ptr().cast(), 1, 6, fp2.cast()), 6);
            assert_eq!(libc::fclose(fp2.cast()), 0);
        }
        assert_eq!(&buf, b"hello!");

        let mut st64 = WinStat64::default();
        assert_eq!(
            _wstat64(
                w(&format!(r"{letter}:\SUB\CRTFILE.TXT")).as_ptr(),
                (&raw mut st64).cast(),
            ),
            0
        );
        assert_eq!(st64.st_size, 6);
        assert_ne!(st64.st_mode & 0x8000, 0);

        let mut st32 = WinStat64i32::default();
        assert_eq!(
            _stat64i32(narrow_path.as_ptr().cast(), (&raw mut st32).cast()),
            0
        );
        assert_eq!(st32.st_size, 6);

        let mut ut = WinUtimbuf64 {
            actime: 1_700_000_000,
            modtime: 1_700_000_123,
        };
        assert_eq!(
            _wutime64(
                w(&format!(r"{letter}:\sub\crtfile.txt")).as_ptr(),
                (&raw mut ut).cast(),
            ),
            0
        );
        assert_eq!(
            _wstat64(
                w(&format!(r"{letter}:\sub\crtfile.txt")).as_ptr(),
                (&raw mut st64).cast(),
            ),
            0
        );
        assert_eq!(st64.st_mtime, 1_700_000_123);

        let wide_file = w(&format!(r"{letter}:\sub\crtfile.txt"));
        assert_eq!(_wchmod(wide_file.as_ptr(), 0x0100), 0);
        assert_eq!(
            std::fs::metadata(dir.path().join("Sub/CrtFile.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o222,
            0
        );
        assert_eq!(_wchmod(wide_file.as_ptr(), 0x0100 | WIN_S_IWRITE), 0);

        let low_path = format!("{letter}:/sub/low.bin\0");
        let fd = _open(
            low_path.as_ptr().cast(),
            WIN_O_WRONLY | WIN_O_CREAT,
            WIN_S_IWRITE,
        );
        assert!(fd >= 0);
        // SAFETY: `fd` is the open descriptor `_open` just returned; the source holds 3 bytes.
        unsafe {
            assert_eq!(libc::write(fd, b"xyz".as_ptr().cast(), 3), 3);
            assert_eq!(libc::close(fd), 0);
        }
        assert_eq!(
            std::fs::read(dir.path().join("Sub/low.bin")).unwrap(),
            b"xyz"
        );

        const OUT: i32 = 0x02;
        let stream_path = format!("{letter}:/sub/stream.txt\0");
        let f_s = fiopen(stream_path.as_ptr().cast(), OUT, 0x40);
        assert!(!f_s.is_null());
        // SAFETY: `f_s` is a non-null open `FILE*` from `fiopen`, closed once here.
        unsafe { libc::fclose(f_s.cast()) };
        assert!(dir.path().join("Sub/stream.txt").is_file());
        assert_eq!(remove(stream_path.as_ptr().cast()), 0);
        assert!(!dir.path().join("Sub/stream.txt").exists());

        let f_w = fiopen_wide(w(&format!(r"{letter}:\sub\wide.txt")).as_ptr(), OUT, 0x40);
        assert!(!f_w.is_null());
        // SAFETY: `f_w` is a non-null open `FILE*` from `fiopen_wide`, closed once here.
        unsafe { libc::fclose(f_w.cast()) };
        assert!(dir.path().join("Sub/wide.txt").is_file());

        let mut missing: File = std::ptr::null_mut();
        let err = fopen_s(
            &mut missing,
            format!("{letter}:/sub/nope.txt\0").as_ptr().cast(),
            c"rb".as_ptr(),
        );
        assert_ne!(err, 0);
        assert!(missing.is_null());

        fs::unmount(letter);
    }
}
