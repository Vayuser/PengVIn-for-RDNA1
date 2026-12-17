#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]

use std::cell::{Cell, UnsafeCell};
use std::ffi::{CStr, CString, c_char, c_double, c_float, c_int, c_longlong, c_uint, c_ulonglong, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::Instant;

thread_local! {
    static CRT_ERRNO: Cell<c_int> = const { Cell::new(0) };
    static CRT_DOSERRNO: Cell<u32> = const { Cell::new(0) };
    static RAND_SEED: Cell<u32> = const { Cell::new(1) };
}

pub(crate) unsafe extern "win64" fn _errno() -> *mut c_int {
    CRT_ERRNO.with(|e| e.as_ptr())
}

/// MSVC's `errno` value for a host (glibc) one: the two agree up to `ERANGE` (34), past it MSVC
/// numbers its own (`ENAMETOOLONG` 38, `ENOTEMPTY` 41, the POSIX supplement from 100).
pub fn msvc_errno(host: c_int) -> c_int {
    match host {
        libc::ETXTBSY => 139,
        0..=34 => host,
        libc::EDEADLK => 36,
        libc::ENAMETOOLONG => 38,
        libc::ENOLCK => 39,
        libc::ENOSYS => 40,
        libc::ENOTEMPTY => 41,
        libc::EILSEQ => 42,
        libc::EADDRINUSE => 100,
        libc::EADDRNOTAVAIL => 101,
        libc::EAFNOSUPPORT => 102,
        libc::EALREADY => 103,
        libc::EBADMSG => 104,
        libc::ECANCELED => 105,
        libc::ECONNABORTED => 106,
        libc::ECONNREFUSED => 107,
        libc::ECONNRESET => 108,
        libc::EDESTADDRREQ => 109,
        libc::EHOSTUNREACH => 110,
        libc::EIDRM => 111,
        libc::EINPROGRESS => 112,
        libc::EISCONN => 113,
        libc::ELOOP => 114,
        libc::EMSGSIZE => 115,
        libc::ENETDOWN => 116,
        libc::ENETRESET => 117,
        libc::ENETUNREACH => 118,
        libc::ENOBUFS => 119,
        libc::ENODATA => 120,
        libc::ENOLINK => 121,
        libc::ENOMSG => 122,
        libc::ENOPROTOOPT => 123,
        libc::ENOTCONN => 126,
        libc::ENOTRECOVERABLE => 127,
        libc::ENOTSOCK => 128,
        libc::EOPNOTSUPP => 130,
        libc::EOVERFLOW => 132,
        libc::EOWNERDEAD => 133,
        libc::EPROTO => 134,
        libc::EPROTONOSUPPORT => 135,
        libc::EPROTOTYPE => 136,
        libc::ETIME => 137,
        libc::ETIMEDOUT => 138,
        _ => 131,
    }
}

pub fn set_host_errno(host: c_int) {
    CRT_ERRNO.with(|e| e.set(msvc_errno(host)));
}

pub fn errno() -> c_int {
    CRT_ERRNO.with(Cell::get)
}

pub(crate) unsafe extern "win64" fn __doserrno() -> *mut u32 {
    CRT_DOSERRNO.with(|e| e.as_ptr())
}

const MSVC_ERRLIST: [&str; 43] = [
    "No error",
    "Operation not permitted",
    "No such file or directory",
    "No such process",
    "Interrupted function call",
    "Input/output error",
    "No such device or address",
    "Arg list too long",
    "Exec format error",
    "Bad file descriptor",
    "No child processes",
    "Resource temporarily unavailable",
    "Not enough space",
    "Permission denied",
    "Bad address",
    "Unknown error",
    "Resource device",
    "File exists",
    "Improper link",
    "No such device",
    "Not a directory",
    "Is a directory",
    "Invalid argument",
    "Too many open files in system",
    "Too many open files",
    "Inappropriate I/O control operation",
    "Unknown error",
    "File too large",
    "No space left on device",
    "Invalid seek",
    "Read-only file system",
    "Too many links",
    "Broken pipe",
    "Domain error",
    "Result too large",
    "Unknown error",
    "Resource deadlock avoided",
    "Unknown error",
    "Filename too long",
    "No locks available",
    "Function not implemented",
    "Directory not empty",
    "Illegal byte sequence",
];

fn msvc_error_text(errnum: c_int) -> &'static str {
    usize::try_from(errnum)
        .ok()
        .and_then(|i| MSVC_ERRLIST.get(i))
        .copied()
        .unwrap_or("Unknown error")
}

thread_local! {
    static STRERROR: UnsafeCell<[u8; 64]> = const { UnsafeCell::new([0; 64]) };
}

pub(crate) unsafe extern "win64" fn strerror(errnum: c_int) -> *mut c_char {
    let text = msvc_error_text(errnum).as_bytes();
    STRERROR.with(|buf| {
        let p = buf.get().cast::<u8>();
        // SAFETY: every message is shorter than the buffer; only this thread uses it.
        unsafe {
            std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
            p.add(text.len()).write(0);
        }
        p.cast()
    })
}

pub(crate) unsafe extern "win64" fn malloc(size: usize) -> *mut c_void {
    // SAFETY: standard libc allocator call.
    unsafe { libc::malloc(size.max(1)) }
}

pub(crate) unsafe extern "win64" fn calloc(count: usize, size: usize) -> *mut c_void {
    // SAFETY: standard libc allocator call.
    unsafe { libc::calloc(count.max(1), size.max(1)) }
}

pub(crate) unsafe extern "win64" fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: standard libc allocator call.
    unsafe { libc::realloc(ptr, size) }
}

pub(crate) unsafe extern "win64" fn _recalloc(ptr: *mut c_void, count: usize, size: usize) -> *mut c_void {
    let Some(total) = count.checked_mul(size) else {
        CRT_ERRNO.with(|e| e.set(libc::ENOMEM));
        return null_mut();
    };
    if ptr.is_null() {
        // SAFETY: `total` checked.
        return unsafe { calloc(1, total) };
    }
    // SAFETY: `ptr` was allocated by `malloc`/`calloc`/`realloc`.
    let old = unsafe { libc::malloc_usable_size(ptr) };
    // SAFETY: standard libc realloc.
    let next = unsafe { libc::realloc(ptr, total.max(1)) };
    if !next.is_null() && total > old {
        // SAFETY: newly grown tail is valid writable memory.
        unsafe {
            std::ptr::write_bytes(next.cast::<u8>().add(old), 0, total - old);
        }
    }
    next
}

pub(crate) unsafe extern "win64" fn free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: caller passes a pointer returned by `malloc`/`calloc`/`realloc`.
        unsafe { libc::free(ptr) };
    }
}

pub(crate) unsafe extern "win64" fn _msize(ptr: *mut c_void) -> usize {
    if ptr.is_null() {
        return 0;
    }
    // SAFETY: caller passes a live heap allocation.
    unsafe { libc::malloc_usable_size(ptr) }
}

/// Header stored immediately before the aligned pointer returned by `_aligned_malloc`.
#[repr(C)]
struct AlignedHeader {
    raw: *mut u8,
    size: usize,
}

pub(crate) unsafe extern "win64" fn _aligned_malloc(size: usize, alignment: usize) -> *mut c_void {
    let align = alignment.max(align_of::<AlignedHeader>());
    if !align.is_power_of_two() {
        CRT_ERRNO.with(|e| e.set(libc::EINVAL));
        return null_mut();
    }
    let header_sz = size_of::<AlignedHeader>();
    let Some(total) = size
        .checked_add(align)
        .and_then(|v| v.checked_add(header_sz))
    else {
        CRT_ERRNO.with(|e| e.set(libc::ENOMEM));
        return null_mut();
    };
    // SAFETY: standard libc malloc.
    let raw = unsafe { libc::malloc(total) }.cast::<u8>();
    if raw.is_null() {
        return null_mut();
    }
    let start = (raw as usize) + header_sz;
    let aligned = (start + align - 1) & !(align - 1);
    let hdr = (aligned - header_sz) as *mut AlignedHeader;
    // SAFETY: `aligned - header_sz >= raw` and fits within `total`.
    unsafe {
        hdr.write_unaligned(AlignedHeader { raw, size });
    }
    aligned as *mut c_void
}

pub(crate) unsafe extern "win64" fn _aligned_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let hdr = ((ptr as usize) - size_of::<AlignedHeader>()) as *const AlignedHeader;
    // SAFETY: `ptr` was returned by `_aligned_malloc`.
    let raw = unsafe { hdr.read_unaligned().raw };
    // SAFETY: `raw` was allocated by `libc::malloc`.
    unsafe { libc::free(raw.cast()) };
}

pub(crate) unsafe extern "win64" fn _aligned_msize(
    ptr: *mut c_void,
    _alignment: usize,
    _offset: usize,
) -> usize {
    if ptr.is_null() {
        return 0;
    }
    let hdr = ((ptr as usize) - size_of::<AlignedHeader>()) as *const AlignedHeader;
    // SAFETY: `ptr` was returned by `_aligned_malloc`.
    unsafe { hdr.read_unaligned().size }
}

pub(crate) unsafe extern "win64" fn _aligned_realloc(
    ptr: *mut c_void,
    size: usize,
    alignment: usize,
) -> *mut c_void {
    if ptr.is_null() {
        // SAFETY: forwarded.
        return unsafe { _aligned_malloc(size, alignment) };
    }
    if size == 0 {
        // SAFETY: forwarded.
        unsafe { _aligned_free(ptr) };
        return null_mut();
    }
    // SAFETY: `ptr` was returned by `_aligned_malloc`.
    let old_size = unsafe { _aligned_msize(ptr, alignment, 0) };
    // SAFETY: allocate replacement block.
    let next = unsafe { _aligned_malloc(size, alignment) };
    if next.is_null() {
        return null_mut();
    }
    // SAFETY: non-overlapping valid buffers of at least `old_size.min(size)` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), next.cast::<u8>(), old_size.min(size));
        _aligned_free(ptr);
    }
    next
}

pub(crate) unsafe extern "win64" fn memcpy_s(
    dst: *mut c_void,
    dst_size: usize,
    src: *const c_void,
    count: usize,
) -> c_int {
    if count == 0 {
        return 0;
    }
    if dst.is_null() || src.is_null() || count > dst_size {
        if !dst.is_null() && dst_size > 0 {
            // SAFETY: clear destination on bounds error per Annex K / MSVC CRT.
            unsafe { std::ptr::write_bytes(dst.cast::<u8>(), 0, dst_size) };
        }
        return if count > dst_size {
            libc::ERANGE
        } else {
            libc::EINVAL
        };
    }
    // SAFETY: bounds checked above.
    unsafe { std::ptr::copy(src.cast::<u8>(), dst.cast::<u8>(), count) };
    0
}

pub(crate) unsafe extern "win64" fn memmove_s(
    dst: *mut c_void,
    dst_size: usize,
    src: *const c_void,
    count: usize,
) -> c_int {
    // SAFETY: `memcpy_s` already uses overlap-safe `ptr::copy`.
    unsafe { memcpy_s(dst, dst_size, src, count) }
}

pub(crate) unsafe extern "win64" fn strlen(s: *const c_char) -> usize {
    // SAFETY: caller passes a NUL-terminated C string.
    unsafe { libc::strlen(s) }
}

pub(crate) unsafe extern "win64" fn strnlen(s: *const c_char, max: usize) -> usize {
    // SAFETY: caller passes a readable string up to `max` bytes.
    unsafe { libc::strnlen(s, max) }
}

pub(crate) unsafe extern "win64" fn strcpy(dst: *mut c_char, src: *const c_char) -> *mut c_char {
    // SAFETY: caller's contract.
    unsafe { libc::strcpy(dst, src) }
}

pub(crate) unsafe extern "win64" fn strncpy(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
) -> *mut c_char {
    // SAFETY: caller's contract.
    unsafe { libc::strncpy(dst, src, n) }
}

pub(crate) unsafe extern "win64" fn strcat(dst: *mut c_char, src: *const c_char) -> *mut c_char {
    // SAFETY: caller's contract.
    unsafe { libc::strcat(dst, src) }
}

pub(crate) unsafe extern "win64" fn strncat(
    dst: *mut c_char,
    src: *const c_char,
    n: usize,
) -> *mut c_char {
    // SAFETY: caller's contract.
    unsafe { libc::strncat(dst, src, n) }
}

pub(crate) unsafe extern "win64" fn strcmp(a: *const c_char, b: *const c_char) -> c_int {
    // SAFETY: caller's contract.
    unsafe { libc::strcmp(a, b) }
}

pub(crate) unsafe extern "win64" fn strncmp(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    // SAFETY: caller's contract.
    unsafe { libc::strncmp(a, b, n) }
}

pub(crate) unsafe extern "win64" fn _stricmp(a: *const c_char, b: *const c_char) -> c_int {
    // SAFETY: caller's contract.
    unsafe { libc::strcasecmp(a, b) }
}

pub(crate) unsafe extern "win64" fn _strnicmp(a: *const c_char, b: *const c_char, n: usize) -> c_int {
    // SAFETY: caller's contract.
    unsafe { libc::strncasecmp(a, b, n) }
}

pub(crate) unsafe extern "win64" fn strcpy_s(
    dst: *mut c_char,
    dst_size: usize,
    src: *const c_char,
) -> c_int {
    if dst.is_null() || dst_size == 0 {
        return libc::EINVAL;
    }
    if src.is_null() {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::EINVAL;
    }
    // SAFETY: caller passes a NUL-terminated `src`.
    let len = unsafe { libc::strlen(src) };
    if len + 1 > dst_size {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::ERANGE;
    }
    // SAFETY: bounds checked above.
    unsafe { std::ptr::copy(src, dst, len + 1) };
    0
}

pub(crate) unsafe extern "win64" fn strncpy_s(
    dst: *mut c_char,
    dst_size: usize,
    src: *const c_char,
    count: usize,
) -> c_int {
    if dst.is_null() || dst_size == 0 {
        return libc::EINVAL;
    }
    if count == 0 {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return 0;
    }
    if src.is_null() {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::EINVAL;
    }
    let truncate = count == usize::MAX;
    let limit = if truncate { dst_size - 1 } else { count };
    // SAFETY: reads up to `limit` bytes.
    let len = unsafe { libc::strnlen(src, limit) };
    if len + 1 > dst_size {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::ERANGE;
    }
    // SAFETY: bounds checked above.
    unsafe {
        std::ptr::copy(src, dst, len);
        *dst.add(len) = 0;
    }
    0
}

pub(crate) unsafe extern "win64" fn strcat_s(
    dst: *mut c_char,
    dst_size: usize,
    src: *const c_char,
) -> c_int {
    if dst.is_null() || dst_size == 0 || src.is_null() {
        return libc::EINVAL;
    }
    // SAFETY: `dst` readable up to `dst_size`, `src` NUL-terminated.
    let dlen = unsafe { libc::strnlen(dst, dst_size) };
    let slen = unsafe { libc::strlen(src) };
    if dlen + slen + 1 > dst_size {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::ERANGE;
    }
    // SAFETY: bounds checked above.
    unsafe { std::ptr::copy(src, dst.add(dlen), slen + 1) };
    0
}

pub(crate) unsafe extern "win64" fn wcslen(s: *const u16) -> usize {
    let mut n = 0usize;
    // SAFETY: caller passes a NUL-terminated UTF-16 string.
    unsafe {
        while *s.add(n) != 0 {
            n += 1;
        }
    }
    n
}

pub(crate) unsafe extern "win64" fn wcsnlen(s: *const u16, max: usize) -> usize {
    let mut n = 0usize;
    // SAFETY: caller promises readable memory up to `max` units.
    unsafe {
        while n < max && *s.add(n) != 0 {
            n += 1;
        }
    }
    n
}

pub(crate) unsafe extern "win64" fn wcscpy(dst: *mut u16, src: *const u16) -> *mut u16 {
    // SAFETY: caller's contract.
    unsafe {
        let len = wcslen(src);
        std::ptr::copy(src, dst, len + 1);
    }
    dst
}

pub(crate) unsafe extern "win64" fn wcsncpy(dst: *mut u16, src: *const u16, n: usize) -> *mut u16 {
    // SAFETY: caller's contract.
    unsafe {
        let len = wcsnlen(src, n);
        std::ptr::copy(src, dst, len);
        if len < n {
            std::ptr::write_bytes(dst.add(len), 0, n - len);
        }
    }
    dst
}

pub(crate) unsafe extern "win64" fn wcscat(dst: *mut u16, src: *const u16) -> *mut u16 {
    // SAFETY: caller's contract.
    unsafe {
        let dlen = wcslen(dst);
        let slen = wcslen(src);
        std::ptr::copy(src, dst.add(dlen), slen + 1);
    }
    dst
}

pub(crate) unsafe extern "win64" fn wcscmp(a: *const u16, b: *const u16) -> c_int {
    let mut i = 0usize;
    // SAFETY: both strings are NUL-terminated UTF-16.
    unsafe {
        loop {
            let ca = *a.add(i);
            let cb = *b.add(i);
            if ca != cb {
                return if ca < cb { -1 } else { 1 };
            }
            if ca == 0 {
                return 0;
            }
            i += 1;
        }
    }
}

pub(crate) unsafe extern "win64" fn wcsncmp(a: *const u16, b: *const u16, n: usize) -> c_int {
    // SAFETY: caller's contract.
    unsafe {
        for i in 0..n {
            let ca = *a.add(i);
            let cb = *b.add(i);
            if ca != cb {
                return if ca < cb { -1 } else { 1 };
            }
            if ca == 0 {
                return 0;
            }
        }
    }
    0
}

fn fold_u16(c: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&c) {
        c + 32
    } else {
        c
    }
}

pub(crate) unsafe extern "win64" fn _wcsicmp(a: *const u16, b: *const u16) -> c_int {
    let mut i = 0usize;
    // SAFETY: both strings are NUL-terminated UTF-16.
    unsafe {
        loop {
            let ca = fold_u16(*a.add(i));
            let cb = fold_u16(*b.add(i));
            if ca != cb {
                return if ca < cb { -1 } else { 1 };
            }
            if ca == 0 {
                return 0;
            }
            i += 1;
        }
    }
}

pub(crate) unsafe extern "win64" fn _wcsnicmp(a: *const u16, b: *const u16, n: usize) -> c_int {
    // SAFETY: caller's contract.
    unsafe {
        for i in 0..n {
            let ca = fold_u16(*a.add(i));
            let cb = fold_u16(*b.add(i));
            if ca != cb {
                return if ca < cb { -1 } else { 1 };
            }
            if ca == 0 {
                return 0;
            }
        }
    }
    0
}

pub(crate) unsafe extern "win64" fn wcscpy_s(dst: *mut u16, dst_size: usize, src: *const u16) -> c_int {
    if dst.is_null() || dst_size == 0 {
        return libc::EINVAL;
    }
    if src.is_null() {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::EINVAL;
    }
    // SAFETY: NUL-terminated UTF-16 `src`.
    let len = unsafe { wcslen(src) };
    if len + 1 > dst_size {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::ERANGE;
    }
    // SAFETY: bounds checked above.
    unsafe { std::ptr::copy(src, dst, len + 1) };
    0
}

pub(crate) unsafe extern "win64" fn wcsncpy_s(
    dst: *mut u16,
    dst_size: usize,
    src: *const u16,
    count: usize,
) -> c_int {
    if dst.is_null() || dst_size == 0 {
        return libc::EINVAL;
    }
    if count == 0 {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return 0;
    }
    if src.is_null() {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::EINVAL;
    }
    let limit = if count == usize::MAX {
        dst_size - 1
    } else {
        count
    };
    // SAFETY: readable up to `limit` units.
    let len = unsafe { wcsnlen(src, limit) };
    if len + 1 > dst_size {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::ERANGE;
    }
    // SAFETY: bounds checked above.
    unsafe {
        std::ptr::copy(src, dst, len);
        *dst.add(len) = 0;
    }
    0
}

pub(crate) unsafe extern "win64" fn wcscat_s(dst: *mut u16, dst_size: usize, src: *const u16) -> c_int {
    if dst.is_null() || dst_size == 0 || src.is_null() {
        return libc::EINVAL;
    }
    // SAFETY: `dst` readable up to `dst_size`, `src` NUL-terminated.
    let dlen = unsafe { wcsnlen(dst, dst_size) };
    let slen = unsafe { wcslen(src) };
    if dlen + slen + 1 > dst_size {
        // SAFETY: `dst_size > 0`.
        unsafe { *dst = 0 };
        return libc::ERANGE;
    }
    // SAFETY: bounds checked above.
    unsafe { std::ptr::copy(src, dst.add(dlen), slen + 1) };
    0
}

// Numbers are read as the UCRT reads them, not by glibc: Windows' `long` is 32 bits, a range
// error and a bad argument land in the title's `errno` (glibc's is another variable), a `0x` with
// no hex digit after it is no number at all, and nothing depends on the host's locale.

struct Number {
    negative: bool,
    value: u64,
    overflow: bool,
    end: usize,
}

fn digit(u: u32, base: u32) -> Option<u32> {
    char::from_u32(u)?.to_digit(base)
}

fn narrow_space(u: u32) -> bool {
    matches!(u, 0x20 | 0x09..=0x0d)
}

fn wide_space(u: u32) -> bool {
    char::from_u32(u).is_some_and(char::is_whitespace)
}

fn parse_number(at: impl Fn(usize) -> u32, space: fn(u32) -> bool, base: u32) -> Number {
    let mut i = 0;
    while space(at(i)) {
        i += 1;
    }
    let negative = at(i) == u32::from(b'-');
    if negative || at(i) == u32::from(b'+') {
        i += 1;
    }
    let mut base = base;
    // `at(i + 1)` is read only past a `0`, inside the string.
    let hex_prefix = at(i) == u32::from(b'0') && (at(i + 1) | 0x20) == u32::from(b'x');
    if (base == 0 || base == 16) && hex_prefix {
        base = 16;
        i += 2;
    }
    if base == 0 {
        base = if at(i) == u32::from(b'0') { 8 } else { 10 };
    }
    let start = i;
    let mut value: u64 = 0;
    let mut overflow = false;
    while let Some(d) = digit(at(i), base) {
        i += 1;
        match value
            .checked_mul(u64::from(base))
            .and_then(|v| v.checked_add(u64::from(d)))
        {
            Some(v) => value = v,
            None => {
                overflow = true;
                value = u64::MAX;
            }
        }
    }
    Number {
        negative,
        value,
        overflow,
        end: if i == start { 0 } else { i },
    }
}

/// # Safety
/// `s` is null or NUL-terminated; `end` is null or writable.
unsafe fn read_integer<T: Copy>(
    s: *const T,
    end: *mut *mut T,
    base: c_int,
    unit: fn(T) -> u32,
    space: fn(u32) -> bool,
) -> Option<Number> {
    if !end.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *end = s.cast_mut() };
    }
    if s.is_null() || !(base == 0 || (2..=36).contains(&base)) {
        CRT_ERRNO.with(|e| e.set(libc::EINVAL));
        // SAFETY: the CRT's handler for an invalid parameter.
        unsafe { _invalid_parameter_noinfo() };
        return None;
    }
    // SAFETY: the caller's NUL-terminated string, read no further than its NUL.
    let n = parse_number(|i| unit(unsafe { *s.add(i) }), space, base as u32);
    if !end.is_null() && n.end != 0 {
        // SAFETY: `n.end` units were read from `s`.
        unsafe { *end = s.add(n.end).cast_mut() };
    }
    Some(n)
}

fn integer_result(n: &Number, bits: u32, signed: bool) -> u64 {
    let max = u64::MAX >> (64 - bits);
    let limit = if !signed {
        max
    } else if n.negative {
        (max >> 1) + 1
    } else {
        max >> 1
    };
    if n.overflow || n.value > limit {
        CRT_ERRNO.with(|e| e.set(libc::ERANGE));
        return if signed && n.negative {
            (max >> 1) + 1
        } else {
            limit
        };
    }
    if n.negative {
        n.value.wrapping_neg() & max
    } else {
        n.value
    }
}

fn narrow_unit(c: c_char) -> u32 {
    u32::from(c as u8)
}

/// # Safety
/// As [`read_integer`].
unsafe fn narrow_integer(
    s: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
    bits: u32,
    signed: bool,
) -> u64 {
    // SAFETY: the caller's contract.
    unsafe { read_integer(s, end, base, narrow_unit, narrow_space) }
        .map_or(0, |n| integer_result(&n, bits, signed))
}

/// # Safety
/// As [`read_integer`].
unsafe fn wide_integer(
    s: *const u16,
    end: *mut *mut u16,
    base: c_int,
    bits: u32,
    signed: bool,
) -> u64 {
    // SAFETY: the caller's contract.
    unsafe { read_integer(s, end, base, u32::from, wide_space) }
        .map_or(0, |n| integer_result(&n, bits, signed))
}

pub(crate) unsafe extern "win64" fn strtol(s: *const c_char, end: *mut *mut c_char, base: c_int) -> i32 {
    // SAFETY: the caller's string and out pointer.
    unsafe { narrow_integer(s, end, base, 32, true) as u32 as i32 }
}

pub(crate) unsafe extern "win64" fn strtoul(s: *const c_char, end: *mut *mut c_char, base: c_int) -> u32 {
    // SAFETY: the caller's string and out pointer.
    unsafe { narrow_integer(s, end, base, 32, false) as u32 }
}

pub(crate) unsafe extern "win64" fn strtoll(
    s: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
) -> c_longlong {
    // SAFETY: the caller's string and out pointer.
    unsafe { narrow_integer(s, end, base, 64, true) as i64 }
}

pub(crate) unsafe extern "win64" fn strtoull(
    s: *const c_char,
    end: *mut *mut c_char,
    base: c_int,
) -> c_ulonglong {
    // SAFETY: the caller's string and out pointer.
    unsafe { narrow_integer(s, end, base, 64, false) }
}

/// `atoi`: the UCRT reads it as a `long` (32 bits), so out of range it is `INT_MIN`/`INT_MAX`
/// and `ERANGE`, not glibc's truncated 64-bit value.
pub(crate) unsafe extern "win64" fn atoi(s: *const c_char) -> c_int {
    // SAFETY: the caller's string.
    unsafe { strtol(s, null_mut(), 10) }
}

pub(crate) unsafe extern "win64" fn atol(s: *const c_char) -> i32 {
    // SAFETY: the caller's string.
    unsafe { strtol(s, null_mut(), 10) }
}

pub(crate) unsafe extern "win64" fn atoll(s: *const c_char) -> c_longlong {
    // SAFETY: the caller's string.
    unsafe { strtoll(s, null_mut(), 10) }
}

pub(crate) unsafe extern "win64" fn wcstol(s: *const u16, end: *mut *mut u16, base: c_int) -> i32 {
    // SAFETY: the caller's string and out pointer.
    unsafe { wide_integer(s, end, base, 32, true) as u32 as i32 }
}

pub(crate) unsafe extern "win64" fn wcstoul(s: *const u16, end: *mut *mut u16, base: c_int) -> u32 {
    // SAFETY: the caller's string and out pointer.
    unsafe { wide_integer(s, end, base, 32, false) as u32 }
}

pub(crate) unsafe extern "win64" fn wcstoll(s: *const u16, end: *mut *mut u16, base: c_int) -> c_longlong {
    // SAFETY: the caller's string and out pointer.
    unsafe { wide_integer(s, end, base, 64, true) as i64 }
}

/// `wcstoull`, `_wcstoui64`: past 64 bits it is `ULLONG_MAX` and `ERANGE`; a `-` negates the
/// value as an unsigned one. `end` gets the first unit not read, or `s` when there were no digits.
pub(crate) unsafe extern "win64" fn wcstoull(
    s: *const u16,
    end: *mut *mut u16,
    base: c_int,
) -> c_ulonglong {
    // SAFETY: the caller's string and out pointer.
    unsafe { wide_integer(s, end, base, 64, false) }
}

pub(crate) unsafe extern "win64" fn _wtoi(s: *const u16) -> c_int {
    // SAFETY: the caller's string.
    unsafe { wcstol(s, null_mut(), 10) }
}

pub(crate) unsafe extern "win64" fn _wtoll(s: *const u16) -> c_longlong {
    // SAFETY: the caller's string.
    unsafe { wcstoll(s, null_mut(), 10) }
}

unsafe extern "C" {
    fn strtod_l(s: *const c_char, end: *mut *mut c_char, locale: libc::locale_t) -> c_double;
    fn strtof_l(s: *const c_char, end: *mut *mut c_char, locale: libc::locale_t) -> c_float;
}

/// The title's CRT is always in "C", so host number and date calls use it, not the process locale.
pub(crate) fn c_locale() -> libc::locale_t {
    static C: OnceLock<usize> = OnceLock::new();
    // SAFETY: `newlocale` with no base locale; the result is kept for the process.
    *C.get_or_init(
        || unsafe { libc::newlocale(libc::LC_ALL_MASK, c"C".as_ptr(), null_mut()) } as usize,
    ) as libc::locale_t
}

pub(crate) fn in_c_locale<R>(f: impl FnOnce() -> R) -> R {
    let c = c_locale();
    if c.is_null() {
        return f();
    }
    // SAFETY: a valid locale object; the previous one is restored below.
    let previous = unsafe { libc::uselocale(c) };
    let result = f();
    // SAFETY: what `uselocale` returned for this thread.
    unsafe { libc::uselocale(previous) };
    result
}

/// # Safety
/// `s` is null or NUL-terminated; `end` is null or writable.
unsafe fn read_float<T: Default>(
    s: *const c_char,
    end: *mut *mut c_char,
    parse: unsafe extern "C" fn(*const c_char, *mut *mut c_char, libc::locale_t) -> T,
    plain: unsafe extern "C" fn(*const c_char, *mut *mut c_char) -> T,
) -> T {
    if !end.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *end = s.cast_mut() };
    }
    if s.is_null() {
        CRT_ERRNO.with(|e| e.set(libc::EINVAL));
        // SAFETY: the CRT's handler for an invalid parameter.
        unsafe { _invalid_parameter_noinfo() };
        return T::default();
    }
    // SAFETY: this thread's glibc `errno`, put back below; the caller's string and out pointer.
    unsafe {
        let host = libc::__errno_location();
        let saved = *host;
        *host = 0;
        let locale = c_locale();
        let value = if locale.is_null() {
            plain(s, end)
        } else {
            parse(s, end, locale)
        };
        if *host == libc::ERANGE {
            CRT_ERRNO.with(|e| e.set(libc::ERANGE));
        }
        *host = saved;
        value
    }
}

pub(crate) unsafe extern "win64" fn strtod(s: *const c_char, end: *mut *mut c_char) -> c_double {
    // SAFETY: the caller's string and out pointer.
    unsafe { read_float(s, end, strtod_l, libc::strtod) }
}

pub(crate) unsafe extern "win64" fn strtof(s: *const c_char, end: *mut *mut c_char) -> c_float {
    // SAFETY: the caller's string and out pointer.
    unsafe { read_float(s, end, strtof_l, libc::strtof) }
}

pub(crate) unsafe extern "win64" fn atof(s: *const c_char) -> c_double {
    // SAFETY: the caller's string.
    unsafe { strtod(s, null_mut()) }
}

const TRUNCATE: usize = usize::MAX;
const STRUNCATE: c_int = 80;

pub(crate) unsafe extern "win64" fn wcstombs_s(
    converted: *mut usize,
    dst: *mut c_char,
    size: usize,
    src: *const u16,
    count: usize,
) -> c_int {
    let refuse = |code: c_int| {
        CRT_ERRNO.with(|e| e.set(code));
        // SAFETY: the CRT's handler for an invalid parameter.
        unsafe { _invalid_parameter_noinfo() };
        code
    };
    if !converted.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { *converted = 0 };
    }
    if dst.is_null() != (size == 0) || src.is_null() {
        return refuse(libc::EINVAL);
    }
    let mut text = Vec::new();
    // SAFETY: the caller's NUL-terminated wide string, read up to `count` characters.
    while text.len() < count
        && !(count == TRUNCATE && text.len() + 1 == size)
        && unsafe { *src.add(text.len()) } != 0
    {
        let u = unsafe { *src.add(text.len()) };
        if u > 0xFF {
            if !dst.is_null() {
                // SAFETY: `size > 0`.
                unsafe { *dst = 0 };
            }
            CRT_ERRNO.with(|e| e.set(libc::EILSEQ));
            return libc::EILSEQ;
        }
        text.push(u as c_char);
    }
    let write = |n: usize| {
        if !converted.is_null() {
            // SAFETY: the caller's out pointer.
            unsafe { *converted = n };
        }
    };
    if dst.is_null() {
        write(text.len() + 1);
        return 0;
    }
    let cut = count == TRUNCATE && text.len() + 1 == size && unsafe { *src.add(text.len()) } != 0;
    if text.len() + 1 > size {
        // SAFETY: `size > 0`.
        unsafe { *dst = 0 };
        return refuse(libc::ERANGE);
    }
    // SAFETY: `dst` holds `size > text.len()` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), dst, text.len());
        *dst.add(text.len()) = 0;
    }
    write(text.len() + 1);
    if cut { STRUNCATE } else { 0 }
}

pub(crate) unsafe extern "win64" fn wcstombs(dst: *mut c_char, src: *const u16, n: usize) -> usize {
    if src.is_null() {
        CRT_ERRNO.with(|e| e.set(libc::EINVAL));
        // SAFETY: the CRT's handler for an invalid parameter.
        unsafe { _invalid_parameter_noinfo() };
        return usize::MAX;
    }
    if dst.is_null() {
        // SAFETY: the caller's NUL-terminated wide string.
        return unsafe { wcslen(src) };
    }
    for i in 0..n {
        // SAFETY: `src` is read up to its NUL, `dst` written up to `n` bytes.
        unsafe {
            let u = *src.add(i);
            if u > 0xFF {
                set_host_errno(libc::EILSEQ);
                return usize::MAX;
            }
            *dst.add(i) = u as c_char;
            if u == 0 {
                return i;
            }
        }
    }
    n
}

pub(crate) unsafe extern "win64" fn tolower(c: c_int) -> c_int {
    if (b'A' as c_int..=b'Z' as c_int).contains(&c) {
        c + 32
    } else {
        c
    }
}

pub(crate) unsafe extern "win64" fn toupper(c: c_int) -> c_int {
    if (b'a' as c_int..=b'z' as c_int).contains(&c) {
        c - 32
    } else {
        c
    }
}

pub(crate) unsafe extern "win64" fn towlower(c: u16) -> u16 {
    fold_u16(c)
}

pub(crate) unsafe extern "win64" fn towupper(c: u16) -> u16 {
    if (b'a' as u16..=b'z' as u16).contains(&c) {
        c - 32
    } else {
        c
    }
}

pub(crate) unsafe extern "win64" fn isdigit(c: c_int) -> c_int {
    c_int::from((b'0' as c_int..=b'9' as c_int).contains(&c))
}

pub(crate) unsafe extern "win64" fn isspace(c: c_int) -> c_int {
    c_int::from(matches!(c, 0x20 | 0x09..=0x0d))
}

pub(crate) unsafe extern "win64" fn isalpha(c: c_int) -> c_int {
    c_int::from(
        (b'A' as c_int..=b'Z' as c_int).contains(&c)
            || (b'a' as c_int..=b'z' as c_int).contains(&c),
    )
}

pub(crate) unsafe extern "win64" fn isalnum(c: c_int) -> c_int {
    c_int::from(unsafe { isalpha(c) != 0 || isdigit(c) != 0 })
}

pub(crate) unsafe extern "win64" fn isxdigit(c: c_int) -> c_int {
    c_int::from(
        (b'0' as c_int..=b'9' as c_int).contains(&c)
            || (b'A' as c_int..=b'F' as c_int).contains(&c)
            || (b'a' as c_int..=b'f' as c_int).contains(&c),
    )
}

pub(crate) unsafe extern "win64" fn isprint(c: c_int) -> c_int {
    c_int::from((0x20..=0x7e).contains(&c))
}

pub(crate) unsafe extern "win64" fn isupper(c: c_int) -> c_int {
    c_int::from((b'A' as c_int..=b'Z' as c_int).contains(&c))
}

pub(crate) unsafe extern "win64" fn islower(c: c_int) -> c_int {
    c_int::from((b'a' as c_int..=b'z' as c_int).contains(&c))
}

pub(crate) unsafe extern "win64" fn qsort(
    base: *mut c_void,
    num: usize,
    size: usize,
    compar: unsafe extern "win64" fn(*const c_void, *const c_void) -> c_int,
) {
    if base.is_null() || num <= 1 || size == 0 {
        return;
    }
    let bytes = base.cast::<u8>();
    if num > isize::MAX as usize / (2 * size_of::<usize>())
        || num.checked_mul(size).is_none_or(|len| len > isize::MAX as usize)
    {
        return;
    }
    thread_local! {
        static SORT_SPACE: Cell<(Vec<usize>, Vec<u8>)> = const { Cell::new((Vec::new(), Vec::new())) };
    }
    let (mut work, mut sorted) = SORT_SPACE.try_with(Cell::take).unwrap_or_default();
    if work.len() < 2 * num {
        work.resize(2 * num, 0);
    }
    let (mut indices, mut scratch) = work[..2 * num].split_at_mut(num);
    for (i, slot) in indices.iter_mut().enumerate() {
        *slot = i;
    }
    // A merge sort of our own, not `sort_by`: Rust's sort panics on a comparator that is not a total order,
    // which a title's may not be (a float compare meeting a NaN), and the panic would end the process.
    // MSVC's qsort returns some order for any comparator; so does this.
    // SAFETY: `ia, ib < num`, each element is `size` bytes inside `base`.
    let less_or_equal = |ia: usize, ib: usize| unsafe { compar(bytes.add(ia * size).cast(), bytes.add(ib * size).cast()) } <= 0;
    let mut width = 1;
    while width < num {
        for lo in (0..num).step_by(2 * width) {
            let mid = (lo + width).min(num);
            let hi = (lo + 2 * width).min(num);
            let (mut i, mut j) = (lo, mid);
            for slot in &mut scratch[lo..hi] {
                let take_left = j >= hi || (i < mid && less_or_equal(indices[i], indices[j]));
                if take_left {
                    *slot = indices[i];
                    i += 1;
                } else {
                    *slot = indices[j];
                    j += 1;
                }
            }
        }
        std::mem::swap(&mut indices, &mut scratch);
        width *= 2;
    }
    let len = num * size;
    sorted.reserve(len);
    let dst = sorted.as_mut_ptr();
    for (i, &src) in indices.iter().enumerate() {
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.add(src * size), dst.add(i * size), size);
        }
    }
    unsafe {
        std::ptr::copy_nonoverlapping(dst, bytes, len);
    }
    if work.capacity() * size_of::<usize>() + sorted.capacity() <= 65536 {
        let _ = SORT_SPACE.try_with(|space| space.set((work, sorted)));
    }
}

pub(crate) unsafe extern "win64" fn bsearch(
    key: *const c_void,
    base: *const c_void,
    num: usize,
    size: usize,
    compar: unsafe extern "win64" fn(*const c_void, *const c_void) -> c_int,
) -> *mut c_void {
    if base.is_null() || num == 0 || size == 0 {
        return null_mut();
    }
    let bytes = base.cast::<u8>();
    let (mut lo, mut hi) = (0usize, num);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < num`.
        let elem = unsafe { bytes.add(mid * size) };
        // SAFETY: caller's comparator.
        let cmp = unsafe { compar(key, elem.cast()) };
        if cmp < 0 {
            hi = mid;
        } else if cmp > 0 {
            lo = mid + 1;
        } else {
            return elem.cast_mut().cast();
        }
    }
    null_mut()
}

macro_rules! math_unary_f64 {
    ($($name:ident => $method:ident),* $(,)?) => {
        $(
            pub(crate) unsafe extern "win64" fn $name(x: f64) -> f64 {
                x.$method()
            }
        )*
    };
}

macro_rules! math_unary_f32 {
    ($($name:ident => $method:ident),* $(,)?) => {
        $(
            pub(crate) unsafe extern "win64" fn $name(x: f32) -> f32 {
                x.$method()
            }
        )*
    };
}

math_unary_f64!(
    sin => sin, cos => cos, tan => tan,
    asin => asin, acos => acos, atan => atan,
    sinh => sinh, cosh => cosh, tanh => tanh,
    exp => exp, exp2 => exp2, log => ln, log2 => log2, log10 => log10,
    sqrt => sqrt, cbrt => cbrt,
    ceil => ceil, floor => floor, trunc => trunc, round => round, fabs => abs,
);

math_unary_f32!(
    sinf => sin, cosf => cos, tanf => tan,
    asinf => asin, acosf => acos, atanf => atan,
    sinhf => sinh, coshf => cosh, tanhf => tanh,
    expf => exp, exp2f => exp2, logf => ln, log2f => log2, log10f => log10,
    sqrtf => sqrt, cbrtf => cbrt,
    ceilf => ceil, floorf => floor, truncf => trunc, roundf => round, fabsf => abs,
);

pub(crate) unsafe extern "win64" fn atan2(y: f64, x: f64) -> f64 {
    y.atan2(x)
}
pub(crate) unsafe extern "win64" fn atan2f(y: f32, x: f32) -> f32 {
    y.atan2(x)
}
pub(crate) unsafe extern "win64" fn pow(x: f64, y: f64) -> f64 {
    x.powf(y)
}
pub(crate) unsafe extern "win64" fn powf(x: f32, y: f32) -> f32 {
    x.powf(y)
}
pub(crate) unsafe extern "win64" fn fmod(x: f64, y: f64) -> f64 {
    x % y
}
pub(crate) unsafe extern "win64" fn fmodf(x: f32, y: f32) -> f32 {
    x % y
}
pub(crate) unsafe extern "win64" fn copysign(x: f64, y: f64) -> f64 {
    x.copysign(y)
}
pub(crate) unsafe extern "win64" fn copysignf(x: f32, y: f32) -> f32 {
    x.copysign(y)
}
pub(crate) unsafe extern "win64" fn hypot(x: f64, y: f64) -> f64 {
    x.hypot(y)
}
pub(crate) unsafe extern "win64" fn hypotf(x: f32, y: f32) -> f32 {
    x.hypot(y)
}
pub(crate) unsafe extern "win64" fn fma(a: f64, b: f64, c: f64) -> f64 {
    a.mul_add(b, c)
}
pub(crate) unsafe extern "win64" fn fmaf(a: f32, b: f32, c: f32) -> f32 {
    a.mul_add(b, c)
}
pub(crate) unsafe extern "win64" fn ldexp(x: f64, exp: c_int) -> f64 {
    x * 2.0f64.powi(exp)
}
pub(crate) unsafe extern "win64" fn ldexpf(x: f32, exp: c_int) -> f32 {
    x * 2.0f32.powi(exp)
}
pub(crate) unsafe extern "win64" fn _isnan(x: f64) -> c_int {
    c_int::from(x.is_nan())
}
pub(crate) unsafe extern "win64" fn _isnanf(x: f32) -> c_int {
    c_int::from(x.is_nan())
}
pub(crate) unsafe extern "win64" fn _finite(x: f64) -> c_int {
    c_int::from(x.is_finite())
}
pub(crate) unsafe extern "win64" fn _finitef(x: f32) -> c_int {
    c_int::from(x.is_finite())
}
pub(crate) unsafe extern "win64" fn _dsign(x: f64) -> c_int {
    c_int::from(x.is_sign_negative())
}
pub(crate) unsafe extern "win64" fn _fdsign(x: f32) -> c_int {
    c_int::from(x.is_sign_negative())
}
pub(crate) unsafe extern "win64" fn _dclass(x: f64) -> i16 {
    // MSVC FP_* constants: FP_INFINITE=1, FP_NAN=2, FP_NORMAL=-1, FP_SUBNORMAL=-2, FP_ZERO=0
    match x.classify() {
        std::num::FpCategory::Nan => 2,
        std::num::FpCategory::Infinite => 1,
        std::num::FpCategory::Zero => 0,
        std::num::FpCategory::Subnormal => -2,
        std::num::FpCategory::Normal => -1,
    }
}
pub(crate) unsafe extern "win64" fn _fdclass(x: f32) -> i16 {
    match x.classify() {
        std::num::FpCategory::Nan => 2,
        std::num::FpCategory::Infinite => 1,
        std::num::FpCategory::Zero => 0,
        std::num::FpCategory::Subnormal => -2,
        std::num::FpCategory::Normal => -1,
    }
}

#[repr(C)]
pub struct _onexit_table_t {
    pub _first: *mut usize,
    pub _last: *mut usize,
    pub _end: *mut usize,
}

pub(crate) unsafe extern "win64" fn _initterm(
    first: *const Option<unsafe extern "win64" fn()>,
    last: *const Option<unsafe extern "win64" fn()>,
) {
    if first.is_null() || last.is_null() {
        return;
    }
    let mut cur = first;
    while cur < last {
        // SAFETY: `cur` is inside `[first, last)`.
        if let Some(f) = unsafe { *cur } {
            // SAFETY: initializer table entry.
            unsafe { f() };
        }
        // SAFETY: advancing within `[first, last)`.
        cur = unsafe { cur.add(1) };
    }
}

pub(crate) unsafe extern "win64" fn _initterm_e(
    first: *const Option<unsafe extern "win64" fn() -> c_int>,
    last: *const Option<unsafe extern "win64" fn() -> c_int>,
) -> c_int {
    if first.is_null() || last.is_null() {
        return 0;
    }
    let mut cur = first;
    while cur < last {
        // SAFETY: `cur` is inside `[first, last)`.
        if let Some(f) = unsafe { *cur } {
            // SAFETY: initializer table entry.
            let rc = unsafe { f() };
            if rc != 0 {
                return rc;
            }
        }
        // SAFETY: advancing within `[first, last)`.
        cur = unsafe { cur.add(1) };
    }
    0
}

pub(crate) unsafe extern "win64" fn _initialize_onexit_table(table: *mut _onexit_table_t) -> c_int {
    if table.is_null() {
        return -1;
    }
    // SAFETY: caller passes a valid table pointer.
    unsafe {
        (*table)._first = null_mut();
        (*table)._last = null_mut();
        (*table)._end = null_mut();
    }
    0
}

pub(crate) unsafe extern "win64" fn _register_onexit_function(
    table: *mut _onexit_table_t,
    func: Option<unsafe extern "win64" fn() -> c_int>,
) -> c_int {
    let (Some(func), false) = (func, table.is_null()) else {
        return -1;
    };
    let _held = ONEXIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the caller's table, laid out as `_initialize_onexit_table` left it.
    unsafe {
        let t = &mut *table;
        let used = if t._first.is_null() { 0 } else { t._last.offset_from(t._first) as usize };
        let room = if t._first.is_null() { 0 } else { t._end.offset_from(t._first) as usize };
        if used == room {
            let grown = (room * 2).max(32);
            let first = libc::realloc(t._first.cast(), grown * size_of::<usize>()).cast::<usize>();
            if first.is_null() {
                return -1;
            }
            t._first = first;
            t._last = first.add(used);
            t._end = first.add(grown);
        }
        t._last.write(func as usize);
        t._last = t._last.add(1);
    }
    0
}

pub(crate) unsafe extern "win64" fn _execute_onexit_table(table: *mut _onexit_table_t) -> c_int {
    if table.is_null() {
        return -1;
    }
    let (first, mut last) = {
        let _held = ONEXIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the caller's table; it is emptied before any function runs, as the CRT does.
        unsafe {
            let t = &mut *table;
            let range = (t._first, t._last);
            t._first = null_mut();
            t._last = null_mut();
            t._end = null_mut();
            range
        }
    };
    while !first.is_null() && last > first {
        // SAFETY: entries `_register_onexit_function` wrote.
        unsafe {
            last = last.sub(1);
            let f: unsafe extern "win64" fn() -> c_int = std::mem::transmute(last.read());
            f();
        }
    }
    // SAFETY: allocated with `realloc` above (or null).
    unsafe { libc::free(first.cast()) };
    0
}

static ONEXIT_LOCK: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());

static ATEXIT: pengvin_probe::Mutex<Vec<usize>> = pengvin_probe::Mutex::new(Vec::new());

pub(crate) unsafe extern "win64" fn _crt_atexit(func: Option<unsafe extern "win64" fn()>) -> c_int {
    let Some(func) = func else {
        return -1;
    };
    ATEXIT.lock().unwrap_or_else(|e| e.into_inner()).push(func as usize);
    0
}

fn run_atexit() {
    loop {
        let Some(f) = ATEXIT.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
            return;
        };
        // SAFETY: a function `_crt_atexit` was given.
        unsafe {
            let f: unsafe extern "win64" fn() = std::mem::transmute(f);
            f();
        }
    }
}

static AT_QUICK_EXIT: pengvin_probe::Mutex<Vec<usize>> = pengvin_probe::Mutex::new(Vec::new());

pub(crate) unsafe extern "win64" fn _crt_at_quick_exit(func: Option<unsafe extern "win64" fn()>) -> c_int {
    let Some(func) = func else {
        return -1;
    };
    AT_QUICK_EXIT.lock().unwrap_or_else(|e| e.into_inner()).push(func as usize);
    0
}

fn run_at_quick_exit() {
    loop {
        let Some(f) = AT_QUICK_EXIT.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
            return;
        };
        // SAFETY: a function `_crt_at_quick_exit` was given.
        unsafe {
            let f: unsafe extern "win64" fn() = std::mem::transmute(f);
            f();
        }
    }
}

pub(crate) unsafe extern "win64" fn quick_exit(code: c_int) -> ! {
    run_at_quick_exit();
    pengvin_linux::sys::exit_now(code)
}

static THREAD_EXIT_CALLBACK: AtomicUsize = AtomicUsize::new(0);

pub(crate) unsafe extern "win64" fn _register_thread_local_exe_atexit_callback(callback: usize) {
    THREAD_EXIT_CALLBACK.store(callback, Ordering::Release);
}

pub fn thread_local_exit_callback() -> Option<usize> {
    Some(THREAD_EXIT_CALLBACK.load(Ordering::Acquire)).filter(|&f| f != 0)
}

struct CommandLine {
    narrow: CString,
    wide: Vec<u16>,
    narrow_ptr: AtomicUsize,
    wide_ptr: AtomicUsize,
}

static COMMAND_LINE: OnceLock<CommandLine> = OnceLock::new();

pub fn set_command_line(line: &str) {
    let narrow = CString::new(line.replace('\0', " ")).unwrap_or_default();
    let wide: Vec<u16> = line.encode_utf16().chain([0]).collect();
    let cmd = COMMAND_LINE.get_or_init(|| CommandLine {
        narrow,
        wide,
        narrow_ptr: AtomicUsize::new(0),
        wide_ptr: AtomicUsize::new(0),
    });
    cmd.narrow_ptr.store(cmd.narrow.as_ptr() as usize, Ordering::Release);
    cmd.wide_ptr.store(cmd.wide.as_ptr() as usize, Ordering::Release);
}

fn command_line() -> &'static CommandLine {
    if COMMAND_LINE.get().is_none() {
        set_command_line("");
    }
    COMMAND_LINE.get().expect("set above")
}

pub(crate) unsafe extern "win64" fn _get_narrow_winmain_command_line() -> *const c_char {
    let line = command_line().narrow.as_bytes_with_nul();
    let mut at = 0;
    let mut quoted = false;
    while at < line.len() - 1 && (quoted || line[at] > b' ') {
        if line[at] == b'"' {
            quoted = !quoted;
        }
        at += 1;
    }
    while at < line.len() - 1 && line[at] <= b' ' {
        at += 1;
    }
    // SAFETY: `at` is inside the NUL-terminated command line.
    unsafe { command_line().narrow.as_ptr().add(at) }
}

pub(crate) unsafe extern "win64" fn GetCommandLineA() -> *const c_char {
    command_line().narrow.as_ptr()
}

pub(crate) unsafe extern "win64" fn GetCommandLineW() -> *const u16 {
    command_line().wide.as_ptr()
}

pub(crate) unsafe extern "win64" fn __p__acmdln() -> *mut usize {
    command_line().narrow_ptr.as_ptr()
}

pub(crate) unsafe extern "win64" fn __p__wcmdln() -> *mut usize {
    command_line().wide_ptr.as_ptr()
}

pub(crate) unsafe extern "win64" fn _configure_narrow_argv(_mode: c_int) -> c_int {
    0
}

pub(crate) unsafe extern "win64" fn _configure_wide_argv(_mode: c_int) -> c_int {
    0
}

pub(crate) unsafe extern "win64" fn _initialize_narrow_environment() -> c_int {
    0
}

pub(crate) unsafe extern "win64" fn _initialize_wide_environment() -> c_int {
    0
}

pub(crate) unsafe extern "win64" fn _c_exit() {}

pub(crate) unsafe extern "win64" fn _cexit() {
    run_atexit();
}

pub(crate) unsafe extern "win64" fn exit(code: c_int) -> ! {
    run_atexit();
    std::process::exit(code)
}

pub(crate) unsafe extern "win64" fn _exit(code: c_int) -> ! {
    pengvin_linux::sys::exit_now(code)
}

pub(crate) unsafe extern "win64" fn abort() -> ! {
    // SAFETY: standard abort.
    unsafe { libc::abort() }
}

pub(crate) unsafe extern "win64" fn terminate() -> ! {
    // SAFETY: abort on C++ terminate.
    unsafe { libc::abort() }
}

/// # Safety
/// `s` is null or NUL-terminated.
unsafe fn wide_text(s: *const u16) -> String {
    if s.is_null() {
        return "(null)".to_owned();
    }
    // SAFETY: the caller's NUL-terminated string.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, wcslen(s)) })
}

/// # Safety
/// `expr` and `file` are null or NUL-terminated.
unsafe fn assert_message(expr: *const u16, file: *const u16, line: c_uint) -> String {
    // SAFETY: the caller's contract.
    let (expr, file) = unsafe { (wide_text(expr), wide_text(file)) };
    format!("Assertion failed: {expr}, file {file}, line {line}\n\n")
}

pub(crate) unsafe extern "win64" fn _wassert(expr: *const u16, file: *const u16, line: c_uint) -> ! {
    // SAFETY: the title's wide strings.
    let text = unsafe { assert_message(expr, file, line) };
    let _ = std::io::Write::write_all(&mut std::io::stderr(), text.as_bytes());
    // SAFETY: the CRT aborts after the report.
    unsafe { abort() }
}

pub(crate) unsafe extern "win64" fn _invoke_watson(
    _expr: *const u16,
    _func: *const u16,
    _file: *const u16,
    _line: c_uint,
    _reserved: usize,
) -> ! {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        b"[crt] _invoke_watson: an invalid parameter ended the process (fast fail)\n",
    );
    // SAFETY: as the CRT's fast fail ends the process.
    unsafe { libc::abort() }
}

type InvalidParameterHandler =
    unsafe extern "win64" fn(*const u16, *const u16, *const u16, c_uint, usize);

static INVALID_PARAMETER_HANDLER: AtomicUsize = AtomicUsize::new(0);

pub(crate) unsafe extern "win64" fn _set_invalid_parameter_handler(handler: usize) -> usize {
    INVALID_PARAMETER_HANDLER.swap(handler, Ordering::AcqRel)
}

pub(crate) unsafe extern "win64" fn _get_invalid_parameter_handler() -> usize {
    INVALID_PARAMETER_HANDLER.load(Ordering::Acquire)
}

pub(crate) unsafe extern "win64" fn _invalid_parameter_noinfo() {
    match INVALID_PARAMETER_HANDLER.load(Ordering::Acquire) {
        0 => {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"[crt] an invalid parameter reached the CRT and the title set no handler - aborting\n",
            );
            // SAFETY: as the CRT's default handler ends the process.
            unsafe { libc::abort() }
        }
        // SAFETY: the handler the title registered.
        h => unsafe {
            let h: InvalidParameterHandler = std::mem::transmute(h);
            h(null(), null(), null(), 0, 0);
        },
    }
}

pub(crate) unsafe extern "win64" fn _invalid_parameter_noinfo_noreturn() -> ! {
    // SAFETY: as above, then the CRT ends the process.
    unsafe {
        _invalid_parameter_noinfo();
        libc::abort()
    }
}

static APP_TYPE: AtomicUsize = AtomicUsize::new(0);

pub(crate) unsafe extern "win64" fn _set_app_type(kind: c_int) {
    APP_TYPE.store(kind as usize, Ordering::Relaxed);
}

static NEW_MODE: AtomicUsize = AtomicUsize::new(0);

pub(crate) unsafe extern "win64" fn _set_new_mode(mode: c_int) -> c_int {
    NEW_MODE.swap(mode as usize, Ordering::Relaxed) as c_int
}

pub(crate) unsafe extern "win64" fn _get_errno(out: *mut c_int) -> c_int {
    if out.is_null() {
        return libc::EINVAL;
    }
    // SAFETY: caller's writable pointer.
    unsafe { *out = errno() };
    0
}

pub(crate) unsafe extern "win64" fn _set_errno(value: c_int) -> c_int {
    CRT_ERRNO.with(|e| e.set(value));
    0
}

pub(crate) unsafe extern "win64" fn _seh_filter_exe(_code: u32, _info: *mut c_void) -> c_int {
    const EXCEPTION_CONTINUE_SEARCH: c_int = 0;
    EXCEPTION_CONTINUE_SEARCH
}

pub(crate) unsafe extern "win64" fn setlocale(_cat: c_int, locale: *const c_char) -> *const c_char {
    if locale.is_null() {
        return c"C".as_ptr();
    }
    // SAFETY: the caller's NUL-terminated name.
    match unsafe { CStr::from_ptr(locale) }.to_bytes() {
        b"" | b"C" => c"C".as_ptr(),
        _ => null(),
    }
}

pub(crate) unsafe extern "win64" fn _time64(out: *mut i64) -> i64 {
    // SAFETY: standard POSIX `time(NULL)`.
    let now = unsafe { libc::time(null_mut()) } as i64;
    if !out.is_null() {
        // SAFETY: caller's writable pointer.
        unsafe { *out = now };
    }
    now
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WinTm {
    pub tm_sec: c_int,
    pub tm_min: c_int,
    pub tm_hour: c_int,
    pub tm_mday: c_int,
    pub tm_mon: c_int,
    pub tm_year: c_int,
    pub tm_wday: c_int,
    pub tm_yday: c_int,
    pub tm_isdst: c_int,
}

impl WinTm {
    pub const ZERO: Self = Self {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
    };
}

pub(crate) unsafe extern "win64" fn _gmtime64_s(out: *mut WinTm, timer: *const i64) -> c_int {
    if out.is_null() || timer.is_null() {
        return libc::EINVAL;
    }
    // SAFETY: readable `timer`.
    let t = unsafe { *timer } as libc::time_t;
    // SAFETY: zeroed `libc::tm` populated by `gmtime_r`.
    let mut tm: libc::tm = unsafe { core::mem::zeroed() };
    if unsafe { libc::gmtime_r(&t, &mut tm) }.is_null() {
        return libc::EINVAL;
    }
    // SAFETY: caller's writable `out`.
    unsafe {
        *out = WinTm {
            tm_sec: tm.tm_sec,
            tm_min: tm.tm_min,
            tm_hour: tm.tm_hour,
            tm_mday: tm.tm_mday,
            tm_mon: tm.tm_mon,
            tm_year: tm.tm_year,
            tm_wday: tm.tm_wday,
            tm_yday: tm.tm_yday,
            tm_isdst: tm.tm_isdst,
        };
    }
    0
}

pub(crate) unsafe extern "win64" fn _localtime64_s(out: *mut WinTm, timer: *const i64) -> c_int {
    if out.is_null() || timer.is_null() {
        return libc::EINVAL;
    }
    // SAFETY: readable `timer`.
    let t = unsafe { *timer } as libc::time_t;
    // SAFETY: zeroed `libc::tm` populated by `localtime_r`.
    let mut tm: libc::tm = unsafe { core::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return libc::EINVAL;
    }
    // SAFETY: caller's writable `out`.
    unsafe {
        *out = WinTm {
            tm_sec: tm.tm_sec,
            tm_min: tm.tm_min,
            tm_hour: tm.tm_hour,
            tm_mday: tm.tm_mday,
            tm_mon: tm.tm_mon,
            tm_year: tm.tm_year,
            tm_wday: tm.tm_wday,
            tm_yday: tm.tm_yday,
            tm_isdst: tm.tm_isdst,
        };
    }
    0
}

static PROCESS_START: LazyLock<Instant> = LazyLock::new(Instant::now);

pub(crate) unsafe extern "win64" fn clock() -> i32 {
    // Windows CLOCKS_PER_SEC is 1000.
    PROCESS_START.elapsed().as_millis() as i32
}

pub(crate) unsafe extern "win64" fn srand(seed: c_uint) {
    RAND_SEED.with(|s| s.set(seed));
}

pub(crate) unsafe extern "win64" fn rand() -> c_int {
    RAND_SEED.with(|s| {
        let next = s.get().wrapping_mul(214_013).wrapping_add(2_531_011);
        s.set(next);
        ((next >> 16) & 0x7fff) as c_int
    })
}

pub(crate) unsafe extern "win64" fn rand_s(out: *mut c_uint) -> c_int {
    if out.is_null() {
        return libc::EINVAL;
    }
    let mut val = 0u32;
    // SAFETY: 4-byte stack buffer passed to Linux `getrandom`.
    let n = unsafe { libc::getrandom((&raw mut val).cast(), 4, 0) };
    if n != 4 {
        return libc::EIO;
    }
    // SAFETY: caller's writable pointer.
    unsafe { *out = val };
    0
}

/// `msvcp140*`, `vcruntime140*` and `concrt140` are the title's own DLLs; nothing here answers them.
pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "_errno" => _errno as *const () as usize,
        "__doserrno" => __doserrno as *const () as usize,
        "malloc" => malloc as *const () as usize,
        "calloc" => calloc as *const () as usize,
        "realloc" => realloc as *const () as usize,
        "_recalloc" => _recalloc as *const () as usize,
        "free" => free as *const () as usize,
        "_msize" => _msize as *const () as usize,
        "_aligned_malloc" => _aligned_malloc as *const () as usize,
        "_aligned_free" => _aligned_free as *const () as usize,
        "_aligned_msize" => _aligned_msize as *const () as usize,
        "_aligned_realloc" => _aligned_realloc as *const () as usize,
        "memcpy_s" => memcpy_s as *const () as usize,
        "memmove_s" => memmove_s as *const () as usize,
        "strlen" => strlen as *const () as usize,
        "strnlen" => strnlen as *const () as usize,
        "strcpy" => strcpy as *const () as usize,
        "strncpy" => strncpy as *const () as usize,
        "strcat" => strcat as *const () as usize,
        "strncat" => strncat as *const () as usize,
        "strcmp" => strcmp as *const () as usize,
        "strncmp" => strncmp as *const () as usize,
        "_stricmp" => _stricmp as *const () as usize,
        "_strnicmp" => _strnicmp as *const () as usize,
        "strcpy_s" => strcpy_s as *const () as usize,
        "strncpy_s" => strncpy_s as *const () as usize,
        "strcat_s" => strcat_s as *const () as usize,
        "wcslen" => wcslen as *const () as usize,
        "wcsnlen" => wcsnlen as *const () as usize,
        "wcscpy" => wcscpy as *const () as usize,
        "wcsncpy" => wcsncpy as *const () as usize,
        "wcscat" => wcscat as *const () as usize,
        "wcscmp" => wcscmp as *const () as usize,
        "wcsncmp" => wcsncmp as *const () as usize,
        "_wcsicmp" => _wcsicmp as *const () as usize,
        "_wcsnicmp" => _wcsnicmp as *const () as usize,
        "wcscpy_s" => wcscpy_s as *const () as usize,
        "wcsncpy_s" => wcsncpy_s as *const () as usize,
        "wcscat_s" => wcscat_s as *const () as usize,
        "strtol" => strtol as *const () as usize,
        "strtoul" => strtoul as *const () as usize,
        "strtoll" | "_strtoi64" => strtoll as *const () as usize,
        "strtoull" | "_strtoui64" => strtoull as *const () as usize,
        "strtod" => strtod as *const () as usize,
        "strtof" => strtof as *const () as usize,
        "atoi" => atoi as *const () as usize,
        "atol" => atol as *const () as usize,
        "atoll" | "_atoi64" => atoll as *const () as usize,
        "atof" => atof as *const () as usize,
        "_wtoi" | "_wtol" => _wtoi as *const () as usize,
        "_wtoll" | "_wtoi64" => _wtoll as *const () as usize,
        "wcstol" => wcstol as *const () as usize,
        "wcstoul" => wcstoul as *const () as usize,
        "wcstoll" | "_wcstoi64" => wcstoll as *const () as usize,
        "wcstoull" | "_wcstoui64" => wcstoull as *const () as usize,
        "wcstombs" => wcstombs as *const () as usize,
        "wcstombs_s" => wcstombs_s as *const () as usize,
        "tolower" => tolower as *const () as usize,
        "toupper" => toupper as *const () as usize,
        "towlower" => towlower as *const () as usize,
        "towupper" => towupper as *const () as usize,
        "isdigit" => isdigit as *const () as usize,
        "isspace" => isspace as *const () as usize,
        "isalpha" => isalpha as *const () as usize,
        "isalnum" => isalnum as *const () as usize,
        "isxdigit" => isxdigit as *const () as usize,
        "isprint" => isprint as *const () as usize,
        "isupper" => isupper as *const () as usize,
        "islower" => islower as *const () as usize,
        "qsort" => qsort as *const () as usize,
        "bsearch" => bsearch as *const () as usize,
        "sin" => sin as *const () as usize,
        "cos" => cos as *const () as usize,
        "tan" => tan as *const () as usize,
        "asin" => asin as *const () as usize,
        "acos" => acos as *const () as usize,
        "atan" => atan as *const () as usize,
        "atan2" => atan2 as *const () as usize,
        "sinh" => sinh as *const () as usize,
        "cosh" => cosh as *const () as usize,
        "tanh" => tanh as *const () as usize,
        "exp" => exp as *const () as usize,
        "exp2" => exp2 as *const () as usize,
        "log" => log as *const () as usize,
        "log2" => log2 as *const () as usize,
        "log10" => log10 as *const () as usize,
        "pow" => pow as *const () as usize,
        "sqrt" => sqrt as *const () as usize,
        "cbrt" => cbrt as *const () as usize,
        "ceil" => ceil as *const () as usize,
        "floor" => floor as *const () as usize,
        "trunc" => trunc as *const () as usize,
        "round" => round as *const () as usize,
        "fmod" => fmod as *const () as usize,
        "fabs" => fabs as *const () as usize,
        "copysign" => copysign as *const () as usize,
        "hypot" => hypot as *const () as usize,
        "fma" => fma as *const () as usize,
        "ldexp" => ldexp as *const () as usize,
        "sinf" => sinf as *const () as usize,
        "cosf" => cosf as *const () as usize,
        "tanf" => tanf as *const () as usize,
        "asinf" => asinf as *const () as usize,
        "acosf" => acosf as *const () as usize,
        "atanf" => atanf as *const () as usize,
        "atan2f" => atan2f as *const () as usize,
        "sinhf" => sinhf as *const () as usize,
        "coshf" => coshf as *const () as usize,
        "tanhf" => tanhf as *const () as usize,
        "expf" => expf as *const () as usize,
        "exp2f" => exp2f as *const () as usize,
        "logf" => logf as *const () as usize,
        "log2f" => log2f as *const () as usize,
        "log10f" => log10f as *const () as usize,
        "powf" => powf as *const () as usize,
        "sqrtf" => sqrtf as *const () as usize,
        "cbrtf" => cbrtf as *const () as usize,
        "ceilf" => ceilf as *const () as usize,
        "floorf" => floorf as *const () as usize,
        "truncf" => truncf as *const () as usize,
        "roundf" => roundf as *const () as usize,
        "fmodf" => fmodf as *const () as usize,
        "fabsf" => fabsf as *const () as usize,
        "copysignf" => copysignf as *const () as usize,
        "hypotf" => hypotf as *const () as usize,
        "fmaf" => fmaf as *const () as usize,
        "ldexpf" => ldexpf as *const () as usize,
        "_isnan" => _isnan as *const () as usize,
        "_isnanf" => _isnanf as *const () as usize,
        "_finite" => _finite as *const () as usize,
        "_finitef" => _finitef as *const () as usize,
        "_dsign" => _dsign as *const () as usize,
        // MSVC's `long double` is `double`.
        "_ldsign" => _dsign as *const () as usize,
        "_fdsign" => _fdsign as *const () as usize,
        "_dclass" => _dclass as *const () as usize,
        // MSVC's `long double` is `double`.
        "_ldclass" => _dclass as *const () as usize,
        "_fdclass" => _fdclass as *const () as usize,
        "_initterm" => _initterm as *const () as usize,
        "_initterm_e" => _initterm_e as *const () as usize,
        "_initialize_onexit_table" => _initialize_onexit_table as *const () as usize,
        "_register_onexit_function" => _register_onexit_function as *const () as usize,
        "_execute_onexit_table" => _execute_onexit_table as *const () as usize,
        "_crt_atexit" => _crt_atexit as *const () as usize,
        "_crt_at_quick_exit" => _crt_at_quick_exit as *const () as usize,
        "quick_exit" => quick_exit as *const () as usize,
        "_register_thread_local_exe_atexit_callback" => _register_thread_local_exe_atexit_callback as *const () as usize,
        "_get_narrow_winmain_command_line" => _get_narrow_winmain_command_line as *const () as usize,
        "__p__acmdln" => __p__acmdln as *const () as usize,
        "GetCommandLineA" => GetCommandLineA as *const () as usize,
        "GetCommandLineW" => GetCommandLineW as *const () as usize,
        "__p__wcmdln" => __p__wcmdln as *const () as usize,
        "_set_invalid_parameter_handler" => _set_invalid_parameter_handler as *const () as usize,
        "_get_invalid_parameter_handler" => _get_invalid_parameter_handler as *const () as usize,
        "_set_app_type" => _set_app_type as *const () as usize,
        "_set_new_mode" => _set_new_mode as *const () as usize,
        "_get_errno" => _get_errno as *const () as usize,
        "_set_errno" => _set_errno as *const () as usize,
        "_seh_filter_exe" => _seh_filter_exe as *const () as usize,
        "_configure_narrow_argv" => _configure_narrow_argv as *const () as usize,
        "_configure_wide_argv" => _configure_wide_argv as *const () as usize,
        "_initialize_narrow_environment" => _initialize_narrow_environment as *const () as usize,
        "_initialize_wide_environment" => _initialize_wide_environment as *const () as usize,
        "_c_exit" => _c_exit as *const () as usize,
        "_cexit" => _cexit as *const () as usize,
        "exit" => exit as *const () as usize,
        "_exit" => _exit as *const () as usize,
        "abort" => abort as *const () as usize,
        "terminate" => terminate as *const () as usize,
        "_wassert" => _wassert as *const () as usize,
        "_invoke_watson" => _invoke_watson as *const () as usize,
        "strerror" => strerror as *const () as usize,
        "_invalid_parameter_noinfo" => _invalid_parameter_noinfo as *const () as usize,
        "_invalid_parameter_noinfo_noreturn" => {
            _invalid_parameter_noinfo_noreturn as *const () as usize
        }
        "setlocale" => setlocale as *const () as usize,
        "time" | "_time64" => _time64 as *const () as usize,
        "gmtime_s" | "_gmtime64_s" => _gmtime64_s as *const () as usize,
        "localtime_s" | "_localtime64_s" => _localtime64_s as *const () as usize,
        "clock" => clock as *const () as usize,
        "srand" => srand as *const () as usize,
        "rand" => rand as *const () as usize,
        "rand_s" => rand_s as *const () as usize,
        _ => return crate::printf::resolve(_dll, name),
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qsort_takes_a_comparator_that_is_not_a_total_order() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static CALLS: AtomicU32 = AtomicU32::new(0);
        unsafe extern "win64" fn inconsistent(_: *const c_void, _: *const c_void) -> c_int {
            (CALLS.fetch_add(1, Ordering::Relaxed) % 3) as c_int - 1
        }
        unsafe extern "win64" fn by_value(a: *const c_void, b: *const c_void) -> c_int {
            let (a, b) = unsafe { (*a.cast::<u32>(), *b.cast::<u32>()) };
            a.cmp(&b) as c_int
        }
        for n in [2usize, 7, 20, 33, 64, 500] {
            let mut v: Vec<u32> = (0..n as u32).map(|i| i.wrapping_mul(2_654_435_761) % 97).collect();
            let mut want = v.clone();
            want.sort();
            unsafe { qsort(v.as_mut_ptr().cast(), n, 4, inconsistent) };
            let mut got = v.clone();
            got.sort();
            assert_eq!(got, want, "a permutation of what was given (n={n})");
            unsafe { qsort(v.as_mut_ptr().cast(), n, 4, by_value) };
            assert_eq!(v, want, "a total order still sorts (n={n})");
        }
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn aligned_alloc_realloc_and_free() {
        unsafe {
            let p = _aligned_malloc(100, 256);
            assert!(!p.is_null());
            assert_eq!(p as usize % 256, 0);
            assert_eq!(_aligned_msize(p, 256, 0), 100);
            std::ptr::write_bytes(p.cast::<u8>(), 0xAB, 100);

            let p2 = _aligned_realloc(p, 512, 256);
            assert!(!p2.is_null());
            assert_eq!(p2 as usize % 256, 0);
            assert_eq!(_aligned_msize(p2, 256, 0), 512);
            let kept = std::slice::from_raw_parts(p2.cast::<u8>(), 100);
            assert!(kept.iter().all(|&b| b == 0xAB));
            _aligned_free(p2);
        }
    }

    #[test]
    fn utf16_wide_strings_and_qsort_win64_abi() {
        unsafe {
            let a = w("HelloWorld");
            let b = w("helloworld");
            assert_eq!(wcslen(a.as_ptr()), 10);
            assert_ne!(wcscmp(a.as_ptr(), b.as_ptr()), 0);
            assert_eq!(_wcsicmp(a.as_ptr(), b.as_ptr()), 0);

            let mut buf = [0u16; 16];
            assert_eq!(wcscpy_s(buf.as_mut_ptr(), 16, w("foo").as_ptr()), 0);
            assert_eq!(wcscat_s(buf.as_mut_ptr(), 16, w("bar").as_ptr()), 0);
            assert_eq!(wcscmp(buf.as_ptr(), w("foobar").as_ptr()), 0);

            unsafe extern "win64" fn cmp_i32(a: *const c_void, b: *const c_void) -> c_int {
                let va = unsafe { *a.cast::<i32>() };
                let vb = unsafe { *b.cast::<i32>() };
                va.cmp(&vb) as c_int
            }
            let mut vals = [42i32, -5, 17, 0, 99, 3];
            qsort(
                vals.as_mut_ptr().cast(),
                vals.len(),
                size_of::<i32>(),
                cmp_i32,
            );
            assert_eq!(vals, [-5, 0, 3, 17, 42, 99]);

            let needle = 17i32;
            let hit = bsearch(
                (&raw const needle).cast(),
                vals.as_ptr().cast(),
                vals.len(),
                size_of::<i32>(),
                cmp_i32,
            );
            assert_eq!(hit, vals.as_ptr().add(3).cast_mut().cast());
        }
    }

    #[test]
    fn wcstoull_reads_bases_signs_and_overflow() {
        let read = |s: &str, base: c_int| {
            let s = w(s);
            let mut end: *mut u16 = null_mut();
            // SAFETY: a NUL-terminated string and an out pointer.
            let v = unsafe { wcstoull(s.as_ptr(), &mut end, base) };
            // SAFETY: `end` points into `s`.
            (v, unsafe { end.offset_from(s.as_ptr()) })
        };
        assert_eq!(read("  0x1fZ", 0), (0x1f, 6));
        assert_eq!(read("0X1f", 16), (0x1f, 4));
        assert_eq!(read("0755", 0), (0o755, 4));
        assert_eq!(read("42abc", 0), (42, 2));
        assert_eq!(read("1012", 2), (5, 3));
        assert_eq!(read("zz", 36), (35 * 36 + 35, 2));
        assert_eq!(read("+7", 10), (7, 2));
        assert_eq!(read("-1", 10), (u64::MAX, 2), "negated as unsigned");
        assert_eq!(read("  xyz", 10), (0, 0));
        assert_eq!(read("0x", 16), (0, 0));
        // SAFETY: plain errno setter.
        unsafe { _set_errno(0) };
        assert_eq!(read("18446744073709551615", 10), (u64::MAX, 20));
        assert_eq!(errno(), 0);
        assert_eq!(read("-123456789012345678901", 10), (u64::MAX, 22));
        assert_eq!(errno(), libc::ERANGE);
    }

    #[test]
    fn wtoi_reads_a_32_bit_int() {
        let wtoi = |s: &str| {
            let s = w(s);
            // SAFETY: plain errno setter, then a NUL-terminated string.
            unsafe {
                _set_errno(0);
                (_wtoi(s.as_ptr()), errno())
            }
        };
        assert_eq!(wtoi(" -42abc"), (-42, 0));
        assert_eq!(wtoi("2147483647"), (i32::MAX, 0));
        assert_eq!(wtoi("-2147483648"), (i32::MIN, 0));
        assert_eq!(wtoi("2147483648"), (i32::MAX, libc::ERANGE));
        assert_eq!(wtoi("-2147483649"), (i32::MIN, libc::ERANGE));
        assert_eq!(wtoi("99999999999999999999999"), (i32::MAX, libc::ERANGE));
        assert_eq!(wtoi("0x10"), (0, 0), "base 10 only");
    }

    #[test]
    fn wcstombs_narrows_in_the_c_locale() {
        let s = w("caf\u{e9}");
        let mut buf: [c_char; 8] = [0x7f; 8];
        let bytes = |b: &[c_char]| b.iter().map(|&c| c as u8).collect::<Vec<u8>>();
        // SAFETY: NUL-terminated strings and a buffer of 8 bytes.
        unsafe {
            assert_eq!(wcstombs(null_mut(), s.as_ptr(), 0), 4, "the length it needs");
            assert_eq!(wcstombs(buf.as_mut_ptr(), s.as_ptr(), 8), 4);
            assert_eq!(bytes(&buf[..6]), [b'c', b'a', b'f', 0xe9, 0, 0x7f]);
            let mut short: [c_char; 4] = [0x7f; 4];
            assert_eq!(wcstombs(short.as_mut_ptr(), s.as_ptr(), 2), 2);
            assert_eq!(bytes(&short[..]), [b'c', b'a', 0x7f, 0x7f], "no NUL past `n`");
            _set_errno(0);
            let euro = w("a\u{20ac}");
            assert_eq!(wcstombs(buf.as_mut_ptr(), euro.as_ptr(), 8), usize::MAX);
            assert_eq!(errno(), 42, "MSVC's EILSEQ");
        }
    }

    fn narrow_long(text: &CStr, base: c_int) -> (i32, usize, c_int) {
        let mut end: *mut c_char = null_mut();
        // SAFETY: a NUL-terminated string and an out pointer.
        unsafe {
            _set_errno(1234);
            let v = strtol(text.as_ptr(), &mut end, base);
            (v, end.offset_from(text.as_ptr()) as usize, errno())
        }
    }

    fn narrow_ulong(text: &CStr, base: c_int) -> (u32, usize, c_int) {
        let mut end: *mut c_char = null_mut();
        // SAFETY: as above.
        unsafe {
            _set_errno(1234);
            let v = strtoul(text.as_ptr(), &mut end, base);
            (v, end.offset_from(text.as_ptr()) as usize, errno())
        }
    }

    #[test]
    fn strtol_is_a_32_bit_long_with_erange_in_the_titles_errno() {
        assert_eq!(narrow_long(c"2147483647", 10), (i32::MAX, 10, 1234));
        assert_eq!(narrow_long(c"2147483648", 10), (i32::MAX, 10, libc::ERANGE));
        assert_eq!(narrow_long(c"-2147483648", 10), (i32::MIN, 11, 1234));
        assert_eq!(
            narrow_long(c"-2147483649", 10),
            (i32::MIN, 11, libc::ERANGE)
        );
        assert_eq!(
            narrow_long(c"99999999999999999999999x", 10),
            (i32::MAX, 23, libc::ERANGE)
        );
        assert_eq!(narrow_long(c" \t\n+42abc", 10), (42, 6, 1234));
        assert_eq!(narrow_long(c"-0x1F", 0), (-31, 5, 1234));
        assert_eq!(narrow_long(c"0x1f", 16), (31, 4, 1234));
        assert_eq!(narrow_long(c"017", 0), (15, 3, 1234));
        assert_eq!(narrow_long(c"019", 0), (1, 2, 1234), "octal stops at 9");
        assert_eq!(narrow_long(c"zZ", 36), (1295, 2, 1234));
        assert_eq!(
            narrow_long(c"0x", 16),
            (0, 0, 1234),
            "a 0x with no hex digit is no number"
        );
        assert_eq!(narrow_long(c"0xg", 0), (0, 0, 1234));
        assert_eq!(narrow_long(c"  -", 10), (0, 0, 1234));
        assert_eq!(
            narrow_long(c"- 1", 10),
            (0, 0, 1234),
            "no blank after the sign"
        );
        assert_eq!(
            narrow_long(c"\xa01", 10),
            (0, 0, 1234),
            "only the C locale's blanks"
        );
        assert_eq!(narrow_long(c"\xb2", 10), (0, 0, 1234), "only ASCII digits");
    }

    #[test]
    fn strtoul_negates_in_32_bits_and_saturates_at_ulong_max() {
        assert_eq!(narrow_ulong(c"4294967295", 10), (u32::MAX, 10, 1234));
        assert_eq!(
            narrow_ulong(c"4294967296", 10),
            (u32::MAX, 10, libc::ERANGE)
        );
        assert_eq!(narrow_ulong(c"-1", 10), (u32::MAX, 2, 1234));
        assert_eq!(narrow_ulong(c"-2", 10), (0xFFFF_FFFE, 2, 1234));
        assert_eq!(narrow_ulong(c"-4294967295", 10), (1, 11, 1234));
        assert_eq!(
            narrow_ulong(c"-4294967296", 10),
            (u32::MAX, 11, libc::ERANGE)
        );
        assert_eq!(narrow_ulong(c"0xFFFFFFFF", 0), (u32::MAX, 10, 1234));
    }

    #[test]
    fn the_64_bit_and_ato_conversions_saturate_with_erange() {
        // SAFETY: NUL-terminated strings.
        unsafe {
            _set_errno(0);
            assert_eq!(
                strtoll(c"9223372036854775807".as_ptr(), null_mut(), 10),
                i64::MAX
            );
            assert_eq!(
                strtoll(c"-9223372036854775808".as_ptr(), null_mut(), 10),
                i64::MIN
            );
            assert_eq!(errno(), 0);
            assert_eq!(
                strtoll(c"9223372036854775808".as_ptr(), null_mut(), 10),
                i64::MAX
            );
            assert_eq!(errno(), libc::ERANGE);
            _set_errno(0);
            assert_eq!(strtoull(c"-1".as_ptr(), null_mut(), 10), u64::MAX);
            assert_eq!(
                strtoull(c"18446744073709551615".as_ptr(), null_mut(), 10),
                u64::MAX
            );
            assert_eq!(errno(), 0);
            assert_eq!(
                strtoull(c"18446744073709551616".as_ptr(), null_mut(), 10),
                u64::MAX
            );
            assert_eq!(errno(), libc::ERANGE);
            _set_errno(0);
            assert_eq!(atoi(c"4294967297".as_ptr()), i32::MAX);
            assert_eq!(errno(), libc::ERANGE);
            assert_eq!(atol(c"-4294967297".as_ptr()), i32::MIN);
            assert_eq!(atoi(c"  -12x".as_ptr()), -12);
            assert_eq!(atoi(c"012".as_ptr()), 12, "base 10, not octal");
            assert_eq!(atoll(c"-9223372036854775809".as_ptr()), i64::MIN);
            for name in [
                "atoll",
                "_atoi64",
                "wcstol",
                "wcstoul",
                "wcstoll",
                "_wcstoi64",
                "_wcstoui64",
                "_wtol",
                "_wtoi64",
            ] {
                assert!(
                    resolve("api-ms-win-crt-convert-l1-1-0.dll", name).is_some(),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn wide_conversions_read_as_the_narrow_ones() {
        let wide = |s: &str| w(s);
        // SAFETY: NUL-terminated wide strings and out pointers.
        unsafe {
            let mut end: *mut u16 = null_mut();
            let s = wide(" -2147483649z");
            _set_errno(0);
            assert_eq!(wcstol(s.as_ptr(), &mut end, 10), i32::MIN);
            assert_eq!(errno(), libc::ERANGE);
            assert_eq!(end.offset_from(s.as_ptr()), 12);
            let s = wide("-2");
            _set_errno(0);
            assert_eq!(wcstoul(s.as_ptr(), &mut end, 10), 0xFFFF_FFFE);
            assert_eq!(errno(), 0);
            let s = wide("0x");
            assert_eq!(wcstoul(s.as_ptr(), &mut end, 0), 0);
            assert_eq!(end.cast_const(), s.as_ptr());
            let s = wide("7fffffffffffffff");
            assert_eq!(wcstoll(s.as_ptr(), &mut end, 16), i64::MAX);
            assert_eq!(errno(), 0);
            assert_eq!(_wtoi(wide("2147483648").as_ptr()), i32::MAX);
            assert_eq!(errno(), libc::ERANGE);
            assert_eq!(_wtoll(wide("-42").as_ptr()), -42);
        }
    }

    #[test]
    fn strtod_puts_its_range_errors_in_the_titles_errno_and_leaves_glibcs_alone() {
        let read = |text: &CStr| {
            let mut end: *mut c_char = null_mut();
            // SAFETY: a NUL-terminated string, an out pointer, this thread's glibc `errno`.
            unsafe {
                _set_errno(1234);
                *libc::__errno_location() = 77;
                let v = strtod(text.as_ptr(), &mut end);
                assert_eq!(*libc::__errno_location(), 77, "glibc's errno is put back");
                (v, end.offset_from(text.as_ptr()) as usize, errno())
            }
        };
        assert_eq!(read(c"1.5e3x"), (1500.0, 5, 1234));
        assert_eq!(read(c"0x1.8p1"), (3.0, 7, 1234));
        assert_eq!(read(c"-INFINITY"), (f64::NEG_INFINITY, 9, 1234));
        assert_eq!(read(c"1e400"), (f64::INFINITY, 5, libc::ERANGE));
        assert_eq!(read(c"-1e400"), (f64::NEG_INFINITY, 6, libc::ERANGE));
        assert_eq!(read(c"1e-400"), (0.0, 6, libc::ERANGE));
        assert_eq!(read(c"x"), (0.0, 0, 1234));
        let (nan, n, _) = read(c"nan(1)");
        assert!(nan.is_nan() && n == 6);
        // SAFETY: NUL-terminated strings.
        unsafe {
            _set_errno(0);
            assert_eq!(strtof(c"1e39".as_ptr(), null_mut()), f32::INFINITY);
            assert_eq!(errno(), libc::ERANGE);
            assert_eq!(atof(c" 2.25".as_ptr()), 2.25);
        }
    }

    #[test]
    #[ignore = "kernel: needs the de_AT.UTF-8 locale installed on the host"]
    fn numbers_and_dates_are_the_c_locales_whatever_the_hosts() {
        // SAFETY: a locale object made, used by this thread only, and freed.
        unsafe {
            let german = libc::newlocale(libc::LC_ALL_MASK, c"de_AT.UTF-8".as_ptr(), null_mut());
            assert!(!german.is_null(), "no de_AT.UTF-8 locale");
            struct Restore(libc::locale_t, libc::locale_t);
            impl Drop for Restore {
                fn drop(&mut self) {
                    // SAFETY: puts this thread's locale back before freeing the one it replaced.
                    unsafe {
                        libc::uselocale(self.0);
                        libc::freelocale(self.1);
                    }
                }
            }
            let _restore = Restore(libc::uselocale(german), german);
            assert_eq!(libc::strtod(c"0.5".as_ptr(), null_mut()), 0.0);

            assert_eq!(strtod(c"0.5".as_ptr(), null_mut()), 0.5);
            assert_eq!(strtof(c"0.25".as_ptr(), null_mut()), 0.25);
            let mut buf = [0 as c_char; 32];
            let args = [2.5f64.to_bits()];
            let n = crate::printf::__stdio_common_vsprintf(
                0,
                buf.as_mut_ptr(),
                buf.len(),
                c"%.2f".as_ptr(),
                null_mut(),
                args.as_ptr(),
            );
            assert_eq!(CStr::from_ptr(buf.as_ptr()).to_bytes(), b"2.50", "{n}");
            let mut v = 0f64;
            let out = [(&raw mut v) as u64];
            let read = crate::printf::__stdio_common_vsscanf(
                0,
                c"1.75".as_ptr(),
                usize::MAX,
                c"%lf".as_ptr(),
                null_mut(),
                out.as_ptr(),
            );
            assert_eq!((read, v), (1, 1.75));
            let tm = WinTm {
                tm_sec: 0,
                tm_min: 0,
                tm_hour: 0,
                tm_mday: 1,
                tm_mon: 0,
                tm_year: 124,
                tm_wday: 1,
                tm_yday: 0,
                tm_isdst: 0,
            };
            let n = crate::ucrt::win_strftime(buf.as_mut_ptr(), buf.len(), c"%a %b".as_ptr(), &tm);
            assert_eq!(CStr::from_ptr(buf.as_ptr()).to_bytes(), b"Mon Jan", "{n}");
        }
    }

    thread_local!(static INVALID: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });
}
