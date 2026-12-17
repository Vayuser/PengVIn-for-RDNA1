
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;
use pengvin_probe::Mutex;


pub type HANDLE = *mut c_void;
pub type BOOL = i32;
pub type HRESULT = i32;
pub type NTSTATUS = i32;

const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const STATUS_SUCCESS: NTSTATUS = 0;
const STATUS_INVALID_PARAMETER: NTSTATUS = 0xC000_000D_u32 as i32;
const STATUS_INVALID_HANDLE: NTSTATUS = 0xC000_0008_u32 as i32;
const STATUS_NOT_SUPPORTED: NTSTATUS = 0xC000_00BB_u32 as i32;

const ERROR_SUCCESS: u32 = 0;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_ENVVAR_NOT_FOUND: u32 = 203;
const ERROR_NO_DATA: u32 = 232;
const ERROR_WINHTTP_INVALID_URL: u32 = 12005;
const ERROR_WINHTTP_UNRECOGNIZED_SCHEME: u32 = 12006;
const CRYPT_E_NOT_FOUND: u32 = 0x8009_2004;
const ERROR_NO_WORK_DONE: u32 = 235;
const ERROR_MR_MID_NOT_FOUND: u32 = 317;
const ERROR_INVALID_FLAGS: u32 = 1004;
const ERROR_RESOURCE_TYPE_NOT_FOUND: u32 = 1813;
const ERROR_RESOURCE_LANG_NOT_FOUND: u32 = 15100;

pub const CP_ACP: u32 = 0;
pub const CP_OEMCP: u32 = 1;
pub const CP_MACCP: u32 = 2;
pub const CP_THREAD_ACP: u32 = 3;
pub const CP_UTF7: u32 = 65000;
pub const CP_UTF8: u32 = 65001;

const CSTR_LESS_THAN: c_int = 1;
const CSTR_EQUAL: c_int = 2;
const CSTR_GREATER_THAN: c_int = 3;

use crate::thread::set_last_error;

unsafe fn wide_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller passes NUL-terminated UTF-16 string.
    let slice = unsafe {
        let len = crate::crt::wcslen(ptr);
        std::slice::from_raw_parts(ptr, len)
    };
    Some(String::from_utf16_lossy(slice))
}

unsafe fn narrow_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller passes NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    Some(String::from_utf8_lossy(bytes).into_owned())
}

unsafe fn wide_slice<'a>(ptr: *const u16, len: c_int) -> Option<&'a [u16]> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller's contract.
    unsafe {
        let count = if len < 0 {
            let mut n = 0usize;
            while *ptr.add(n) != 0 {
                n += 1;
            }
            n
        } else {
            len as usize
        };
        Some(std::slice::from_raw_parts(ptr, count))
    }
}


pub(crate) unsafe extern "win64" fn MultiByteToWideChar(
    code_page: u32,
    _flags: u32,
    src: *const c_char,
    src_len: c_int,
    dst: *mut u16,
    dst_len: c_int,
) -> c_int {
    if src.is_null() || src_len == 0 || dst_len < 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: `src` is valid for `src_len` bytes or NUL-terminated.
    let (bytes, include_nul) = unsafe {
        if src_len < 0 {
            let len = libc::strlen(src);
            (std::slice::from_raw_parts(src.cast::<u8>(), len), true)
        } else {
            (
                std::slice::from_raw_parts(src.cast::<u8>(), src_len as usize),
                false,
            )
        }
    };
    let text: String = match code_page {
        CP_UTF8 => String::from_utf8_lossy(bytes).into_owned(),
        _ => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => bytes.iter().map(|&b| b as char).collect(),
        },
    };
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if include_nul {
        wide.push(0);
    }
    if dst_len == 0 {
        return wide.len() as c_int;
    }
    if dst.is_null() || (dst_len as usize) < wide.len() {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    // SAFETY: `dst` has at least `wide.len()` writable UTF-16 code units.
    unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len()) };
    wide.len() as c_int
}

pub(crate) unsafe extern "win64" fn WideCharToMultiByte(
    _code_page: u32,
    _flags: u32,
    src: *const u16,
    src_len: c_int,
    dst: *mut c_char,
    dst_len: c_int,
    _default_char: *const c_char,
    used_default: *mut BOOL,
) -> c_int {
    if !used_default.is_null() {
        // SAFETY: caller's writable pointer.
        unsafe { *used_default = 0 };
    }
    if src.is_null() || src_len == 0 || dst_len < 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: caller passes valid UTF-16 string.
    let (units, include_nul) = unsafe {
        if src_len < 0 {
            let len = crate::crt::wcslen(src);
            (std::slice::from_raw_parts(src, len), true)
        } else {
            (std::slice::from_raw_parts(src, src_len as usize), false)
        }
    };
    let mut out = String::from_utf16_lossy(units).into_bytes();
    if include_nul {
        out.push(0);
    }
    if dst_len == 0 {
        return out.len() as c_int;
    }
    if dst.is_null() || (dst_len as usize) < out.len() {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    // SAFETY: `dst` has at least `out.len()` writable bytes.
    unsafe { std::ptr::copy_nonoverlapping(out.as_ptr(), dst.cast::<u8>(), out.len()) };
    out.len() as c_int
}

pub(crate) unsafe extern "win64" fn CompareStringOrdinal(
    s1: *const u16,
    c1: c_int,
    s2: *const u16,
    c2: c_int,
    ignore_case: BOOL,
) -> c_int {
    // SAFETY: caller's contract.
    let (Some(a), Some(b)) = (unsafe { wide_slice(s1, c1) }, unsafe { wide_slice(s2, c2) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let fold = |u: u16| {
        if ignore_case != 0 && (b'a' as u16..=b'z' as u16).contains(&u) {
            u - 32
        } else {
            u
        }
    };
    for (&x, &y) in a.iter().zip(b.iter()) {
        let (fx, fy) = (fold(x), fold(y));
        if fx < fy {
            return CSTR_LESS_THAN;
        }
        if fx > fy {
            return CSTR_GREATER_THAN;
        }
    }
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Less => CSTR_LESS_THAN,
        std::cmp::Ordering::Equal => CSTR_EQUAL,
        std::cmp::Ordering::Greater => CSTR_GREATER_THAN,
    }
}

pub(crate) unsafe extern "win64" fn CompareStringEx(
    _locale: *const u16,
    flags: u32,
    s1: *const u16,
    c1: c_int,
    s2: *const u16,
    c2: c_int,
    _ver: *const c_void,
    _reserved: *const c_void,
    _lparam: isize,
) -> c_int {
    const NORM_IGNORECASE: u32 = 1;
    // SAFETY: forwarded.
    unsafe { CompareStringOrdinal(s1, c1, s2, c2, BOOL::from(flags & NORM_IGNORECASE != 0)) }
}

/// `text` and its NUL into `buf` of `cap` characters, as the locale queries answer: the length
/// with the NUL, the length needed for a `cap` of 0, or 0 when it does not fit.
fn locale_text(text: &str, buf: *mut u16, cap: c_int) -> c_int {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    if cap <= 0 {
        return wide.len() as c_int;
    }
    if buf.is_null() || (cap as usize) < wide.len() {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    // SAFETY: `cap >= wide.len()`.
    unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), buf, wide.len()) };
    wide.len() as c_int
}

pub(crate) unsafe extern "win64" fn GetUserDefaultLocaleName(buf: *mut u16, cap: c_int) -> c_int {
    locale_text("en-US", buf, cap)
}

pub(crate) unsafe extern "win64" fn GetUserDefaultGeoName(buf: *mut u16, cap: c_int) -> c_int {
    locale_text("US", buf, cap)
}

pub(crate) unsafe extern "win64" fn GetSystemDefaultLocaleName(buf: *mut u16, cap: c_int) -> c_int {
    // SAFETY: forwarded.
    unsafe { GetUserDefaultLocaleName(buf, cap) }
}

pub(crate) unsafe extern "win64" fn IsValidLocaleName(locale: *const u16) -> BOOL {
    BOOL::from(!locale.is_null())
}

pub(crate) unsafe extern "win64" fn LocaleNameToLCID(_locale: *const u16, _flags: u32) -> u32 {
    0x0409 // en-US
}

pub(crate) unsafe extern "win64" fn GetACP() -> u32 {
    CP_UTF8
}

pub(crate) unsafe extern "win64" fn GetOEMCP() -> u32 {
    CP_UTF8
}

pub(crate) unsafe extern "win64" fn lstrlenW(s: *const u16) -> c_int {
    if s.is_null() {
        return 0;
    }
    // SAFETY: NUL-terminated UTF-16 string.
    unsafe { crate::crt::wcslen(s) as c_int }
}

pub(crate) unsafe extern "win64" fn lstrlenA(s: *const c_char) -> c_int {
    if s.is_null() {
        return 0;
    }
    // SAFETY: NUL-terminated C string.
    unsafe { libc::strlen(s) as c_int }
}

pub(crate) unsafe extern "win64" fn lstrcpynW(dst: *mut u16, src: *const u16, max: c_int) -> *mut u16 {
    if dst.is_null() || src.is_null() || max <= 0 {
        return null_mut();
    }
    let cap = (max as usize) - 1;
    // SAFETY: `src` readable, `dst` writable for `max` units.
    unsafe {
        let len = crate::crt::wcsnlen(src, cap);
        std::ptr::copy(src, dst, len);
        *dst.add(len) = 0;
    }
    dst
}

pub(crate) unsafe extern "win64" fn lstrcpynA(
    dst: *mut c_char,
    src: *const c_char,
    max: c_int,
) -> *mut c_char {
    if dst.is_null() || src.is_null() || max <= 0 {
        return null_mut();
    }
    let cap = (max as usize) - 1;
    // SAFETY: `src` readable, `dst` writable for `max` bytes.
    unsafe {
        let len = libc::strnlen(src, cap);
        std::ptr::copy(src, dst, len);
        *dst.add(len) = 0;
    }
    dst
}

/// Windows' `lstrcmpW`: `CompareStringW` in the user's locale (not ordinal), as -1/0/1; a NULL
/// string sorts before any other.
pub(crate) unsafe extern "win64" fn lstrcmpW(s1: *const u16, s2: *const u16) -> c_int {
    match (s1.is_null(), s2.is_null()) {
        (true, true) => 0,
        (true, false) => -1,
        (false, true) => 1,
        // SAFETY: both NUL-terminated.
        _ => unsafe { CompareStringEx(null(), 0, s1, -1, s2, -1, null(), null(), 0) - 2 },
    }
}


const FORMAT_MESSAGE_ALLOCATE_BUFFER: u32 = 0x100;
const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x200;
const FORMAT_MESSAGE_FROM_STRING: u32 = 0x400;
const FORMAT_MESSAGE_FROM_HMODULE: u32 = 0x800;
const FORMAT_MESSAGE_FROM_SYSTEM: u32 = 0x1000;
const FORMAT_MESSAGE_ARGUMENT_ARRAY: u32 = 0x2000;
const FORMAT_MESSAGE_MAX_WIDTH_MASK: u32 = 0xff;

fn system_message(code: u32) -> Option<&'static str> {
    Some(match code {
        0 => "The operation completed successfully.\r\n",
        1 => "Incorrect function.\r\n",
        2 => "The system cannot find the file specified.\r\n",
        3 => "The system cannot find the path specified.\r\n",
        4 => "The system cannot open the file.\r\n",
        5 => "Access is denied.\r\n",
        6 => "The handle is invalid.\r\n",
        8 => "Not enough memory resources are available to process this command.\r\n",
        11 => "An attempt was made to load a program with an incorrect format.\r\n",
        13 => "The data is invalid.\r\n",
        14 => "Not enough memory resources are available to complete this operation.\r\n",
        15 => "The system cannot find the drive specified.\r\n",
        18 => "There are no more files.\r\n",
        19 => "The media is write protected.\r\n",
        21 => "The device is not ready.\r\n",
        31 => "A device attached to the system is not functioning.\r\n",
        32 => {
            "The process cannot access the file because it is being used by another process.\r\n"
        }
        33 => {
            "The process cannot access the file because another process has locked a portion of the file.\r\n"
        }
        38 => "Reached the end of the file.\r\n",
        39 => "The disk is full.\r\n",
        50 => "The request is not supported.\r\n",
        80 => "The file exists.\r\n",
        87 => "The parameter is incorrect.\r\n",
        109 => "The pipe has been ended.\r\n",
        112 => "There is not enough space on the disk.\r\n",
        120 => "This function is not supported on this system.\r\n",
        121 => "The semaphore timeout period has expired.\r\n",
        122 => "The data area passed to a system call is too small.\r\n",
        123 => "The filename, directory name, or volume label syntax is incorrect.\r\n",
        145 => "The directory is not empty.\r\n",
        170 => "The requested resource is in use.\r\n",
        183 => "Cannot create a file when that file already exists.\r\n",
        206 => "The filename or extension is too long.\r\n",
        234 => "More data is available.\r\n",
        258 => "The wait operation timed out.\r\n",
        259 => "No more data is available.\r\n",
        317 => {
            "The system cannot find message text for message number 0x%1 in the message file for %2.\r\n"
        }
        487 => "Attempt to access invalid address.\r\n",
        534 => "Arithmetic result exceeded 32 bits.\r\n",
        995 => {
            "The I/O operation has been aborted because of either a thread exit or an application request.\r\n"
        }
        997 => "Overlapped I/O operation is in progress.\r\n",
        1004 => "Invalid flags.\r\n",
        1113 => {
            "No mapping for the Unicode character exists in the target multi-byte code page.\r\n"
        }
        1167 => "The device is not connected.\r\n",
        1168 => "Element not found.\r\n",
        1223 => "The operation was canceled by the user.\r\n",
        1460 => "This operation returned because the timeout period expired.\r\n",
        _ => return None,
    })
}

struct InsertArgs {
    array: *const usize,
    list: *mut *const u64,
    last: usize,
    fetched: Vec<u64>,
}

impl InsertArgs {
    unsafe fn list_arg(&mut self, nr: isize) -> u64 {
        let nr = if nr == -1 { self.last as isize + 1 } else { nr };
        if nr <= 0 {
            return 0;
        }
        let nr = nr as usize;
        while nr > self.last {
            // SAFETY: the caller's `va_list` holds an argument for each insert.
            let v = unsafe {
                let p = *self.list;
                *self.list = p.add(1);
                p.read_unaligned()
            };
            if self.last < self.fetched.len() {
                self.fetched[self.last] = v;
            } else {
                self.fetched.push(v);
            }
            self.last += 1;
        }
        self.fetched[nr - 1]
    }
}

unsafe fn format_insert(
    src: &[u16],
    i: &mut usize,
    nr: usize,
    args: &mut InsertArgs,
    wide: bool,
) -> Result<Vec<u16>, u32> {
    let mut spec = vec![b'%'];
    let mut stars = 0;
    if src.get(*i) == Some(&u16::from(b'!')) {
        let start = *i + 1;
        let Some(len) = src[start..].iter().position(|&u| u == u16::from(b'!')) else {
            return Err(ERROR_INVALID_PARAMETER);
        };
        let Ok(inner) = src[start..start + len].iter().map(|&u| u8::try_from(u)).collect::<Result<Vec<u8>, _>>() else {
            return Err(ERROR_INVALID_PARAMETER);
        };
        let inner = inner.as_slice();
        if len > 30 || inner.contains(&b'%') {
            return Err(ERROR_INVALID_PARAMETER);
        }
        stars = inner
            .iter()
            .take_while(|b| b"0123456789 +-*#.".contains(b))
            .filter(|&&b| b == b'*')
            .count();
        if stars > 2 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        spec.extend_from_slice(inner);
        *i = start + len + 1;
    } else {
        spec.push(b's');
    }
    let mut slots = [0u64; 5];
    if !args.list.is_null() {
        // SAFETY: the caller's `va_list`.
        unsafe {
            args.list_arg(nr as isize - 1);
            let mut at = nr as isize;
            for slot in slots.iter_mut().take(stars) {
                *slot = args.list_arg(at);
                at = -1;
            }
            // As Windows: a `*` width or precision read from a `va_list` drops an argument.
            if at == -1 {
                args.last -= 1;
            }
            slots[stars] = args.list_arg(at);
        }
    } else if !args.array.is_null() {
        // SAFETY: the caller's array holds every argument its inserts name.
        unsafe {
            slots[0] = *args.array.add(nr - 1) as u64;
            args.last = args.last.max(nr);
            for slot in slots.iter_mut().skip(1).take(stars) {
                *slot = *args.array.add(args.last) as u64;
                args.last += 1;
            }
        }
    } else {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let text = if wide {
        crate::printf::format_insert_wide(&spec, &slots)
    } else {
        crate::printf::format_insert(&spec, &slots).map(|b| b.into_iter().map(u16::from).collect())
    };
    text.ok_or(ERROR_INVALID_PARAMETER)
}

unsafe fn format_message(
    src: &[u16],
    width: usize,
    ignore_inserts: bool,
    args: &mut InsertArgs,
    wide: bool,
) -> Result<Vec<u16>, u32> {
    const CR: u16 = b'\r' as u16;
    const LF: u16 = b'\n' as u16;
    const SPACE: u16 = b' ' as u16;
    const TAB: u16 = b'\t' as u16;
    const PERCENT: u16 = b'%' as u16;
    let crlf = [CR, LF];
    let mut out = Vec::new();
    let mut line = 0usize;
    let mut space: Option<usize> = None;
    let mut i = 0usize;
    while i < src.len() {
        let c = src[i];
        i += 1;
        match c {
            CR | LF => {
                if c == CR && src.get(i) == Some(&LF) {
                    i += 1;
                }
                if width == 0 {
                    out.extend_from_slice(&crlf);
                    line = out.len();
                    space = None;
                } else {
                    space = Some(out.len());
                    out.push(SPACE);
                }
            }
            SPACE => {
                space = Some(out.len());
                out.push(SPACE);
            }
            TAB => {
                if space.is_some_and(|s| s + 1 == out.len()) {
                    space = Some(out.len());
                }
                out.push(TAB);
            }
            PERCENT => {
                let Some(&e) = src.get(i) else {
                    return Err(ERROR_INVALID_PARAMETER);
                };
                i += 1;
                match u8::try_from(e).unwrap_or(0) {
                    b't' if width == 0 => out.push(TAB),
                    b't' | b'n' => {
                        out.extend_from_slice(&crlf);
                        line = out.len();
                        space = None;
                    }
                    b'r' => {
                        out.push(CR);
                        line = out.len();
                        space = None;
                    }
                    // `%0` ends the message without a line break.
                    b'0' => break,
                    b'1'..=b'9' if !ignore_inserts => {
                        let mut nr = usize::from(e - u16::from(b'0'));
                        if let Some(&d) = src.get(i).filter(|&&d| (u16::from(b'0')..=u16::from(b'9')).contains(&d)) {
                            nr = nr * 10 + usize::from(d - u16::from(b'0'));
                            i += 1;
                        }
                        // SAFETY: the caller's arguments.
                        let text = unsafe { format_insert(src, &mut i, nr, args, wide) }?;
                        out.extend_from_slice(&text);
                    }
                    _ if ignore_inserts => out.extend_from_slice(&[PERCENT, e]),
                    _ => out.push(e),
                }
            }
            _ => out.push(c),
        }
        if width != 0 && out.len() - line >= width {
            let (at, next) = match space {
                Some(s) => {
                    let mut at = s;
                    while at > line && matches!(out[at - 1], SPACE | TAB) {
                        at -= 1;
                    }
                    (at, s + 1)
                }
                None => (out.len(), out.len()),
            };
            let tail = out.split_off(next);
            out.truncate(at);
            out.extend_from_slice(&crlf);
            out.extend_from_slice(&tail);
            line = at + 2;
            space = None;
        }
    }
    Ok(out)
}

fn local_buffer(bytes: usize) -> *mut u8 {
    crate::winmem::local_alloc(bytes, true).cast()
}

unsafe fn format_message_units(
    flags: u32,
    source: *const c_void,
    msg_id: u32,
    lang_id: u32,
    size: u32,
    args: *mut *const u64,
    wide: bool,
) -> Result<Vec<u16>, u32> {
    if size >= 32768 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let width = match flags & FORMAT_MESSAGE_MAX_WIDTH_MASK {
        0xff => usize::MAX,
        w => w as usize,
    };
    let text: Vec<u16> = if flags & FORMAT_MESSAGE_FROM_STRING != 0 {
        if source.is_null() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if wide {
            // SAFETY: FROM_STRING: `source` is a NUL-terminated wide string.
            unsafe { std::slice::from_raw_parts(source.cast::<u16>(), crate::crt::wcslen(source.cast())) }.to_vec()
        } else {
            // SAFETY: FROM_STRING: `source` is a NUL-terminated string.
            unsafe { CStr::from_ptr(source.cast()) }.to_bytes().iter().map(|&b| u16::from(b)).collect()
        }
    } else if flags & FORMAT_MESSAGE_FROM_SYSTEM != 0 {
        // A Win32 HRESULT (0x8007xxxx) folds to its error code.
        let code = if msg_id & 0xffff_0000 == 0x8007_0000 {
            msg_id & 0xffff
        } else {
            msg_id
        };
        // The table is English: neutral (0) or any English sublanguage.
        if !matches!(lang_id & 0x3ff, 0x00 | 0x09) {
            return Err(ERROR_RESOURCE_LANG_NOT_FOUND);
        }
        let Some(message) = system_message(code) else {
            return Err(ERROR_MR_MID_NOT_FOUND);
        };
        message.encode_utf16().collect()
    } else if flags & FORMAT_MESSAGE_FROM_HMODULE != 0 {
        // No module carries a message table here.
        return Err(ERROR_RESOURCE_TYPE_NOT_FOUND);
    } else {
        return Err(ERROR_INVALID_PARAMETER);
    };
    let mut inserts = InsertArgs {
        array: null(),
        list: null_mut(),
        last: 0,
        fetched: Vec::new(),
    };
    if flags & FORMAT_MESSAGE_ARGUMENT_ARRAY != 0 {
        inserts.array = args.cast();
    } else {
        inserts.list = args;
    }
    let ignore_inserts = flags & FORMAT_MESSAGE_IGNORE_INSERTS != 0;
    // SAFETY: the caller's arguments.
    let out = unsafe { format_message(&text, width, ignore_inserts, &mut inserts, wide) }?;
    // kernelbase formats into a 64 KiB scratch buffer.
    if out.len() >= 32768 {
        return Err(ERROR_INSUFFICIENT_BUFFER);
    }
    if out.is_empty() {
        return Err(ERROR_NO_WORK_DONE);
    }
    Ok(out)
}

unsafe fn store_message<T: Copy>(out: &[T], allocate: bool, buffer: *mut T, size: u32) -> u32 {
    let unit = std::mem::size_of::<T>();
    if allocate {
        let buf = local_buffer((out.len() + 1).max(size as usize) * unit);
        if buf.is_null() {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            return 0;
        }
        // SAFETY: `buf` holds `out.len() + 1` zeroed units; `buffer` takes its address.
        unsafe {
            std::ptr::copy_nonoverlapping(out.as_ptr(), buf.cast::<T>(), out.len());
            *buffer.cast::<*mut u8>() = buf;
        }
    } else {
        if out.len() + 1 > size as usize {
            set_last_error(ERROR_INSUFFICIENT_BUFFER);
            return 0;
        }
        if buffer.is_null() {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        // SAFETY: `buffer` holds `size > out.len()` units; the one after the text is zeroed.
        unsafe {
            std::ptr::copy_nonoverlapping(out.as_ptr(), buffer, out.len());
            std::ptr::write_bytes(buffer.add(out.len()), 0, 1);
        }
    }
    out.len() as u32
}

pub(crate) unsafe extern "win64" fn FormatMessageA(
    flags: u32,
    source: *const c_void,
    msg_id: u32,
    lang_id: u32,
    buffer: *mut c_char,
    size: u32,
    args: *mut *const u64,
) -> u32 {
    let allocate = flags & FORMAT_MESSAGE_ALLOCATE_BUFFER != 0;
    if allocate {
        if buffer.is_null() {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            return 0;
        }
        // SAFETY: with ALLOCATE_BUFFER, `buffer` is where the new buffer's address goes.
        unsafe { *buffer.cast::<*mut u8>() = null_mut() };
    }
    // SAFETY: the caller's source and arguments.
    match unsafe { format_message_units(flags, source, msg_id, lang_id, size, args, false) } {
        Ok(out) => {
            let bytes: Vec<u8> = out.iter().map(|&u| u as u8).collect();
            // SAFETY: the caller's buffer.
            unsafe { store_message(&bytes, allocate, buffer.cast::<u8>(), size) }
        }
        Err(e) => {
            set_last_error(e);
            0
        }
    }
}

pub(crate) unsafe extern "win64" fn FormatMessageW(
    flags: u32,
    source: *const c_void,
    msg_id: u32,
    lang_id: u32,
    buffer: *mut u16,
    size: u32,
    args: *mut *const u64,
) -> u32 {
    let allocate = flags & FORMAT_MESSAGE_ALLOCATE_BUFFER != 0;
    if allocate {
        if buffer.is_null() {
            set_last_error(ERROR_NOT_ENOUGH_MEMORY);
            return 0;
        }
        // SAFETY: with ALLOCATE_BUFFER, `buffer` is where the new buffer's address goes.
        unsafe { *buffer.cast::<*mut u8>() = null_mut() };
    }
    // SAFETY: the caller's source and arguments.
    match unsafe { format_message_units(flags, source, msg_id, lang_id, size, args, true) } {
        // SAFETY: the caller's buffer.
        Ok(out) => unsafe { store_message(&out, allocate, buffer, size) },
        Err(e) => {
            set_last_error(e);
            0
        }
    }
}


#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CPINFO {
    pub MaxCharSize: u32,
    pub DefaultChar: [u8; 2],
    pub LeadByte: [u8; 12],
}

const NO_LEAD_BYTES: &[u8] = &[];
const LEAD_BYTES_932: &[u8] = &[0x81, 0x9f, 0xe0, 0xfc];
const LEAD_BYTES_DBCS: &[u8] = &[0x81, 0xfe];

/// CP_ACP and CP_OEMCP are what `GetACP`/`GetOEMCP` answer (UTF-8).
fn code_page_info(code_page: u32) -> Option<(u32, &'static [u8])> {
    let code_page = match code_page {
        // SAFETY: plain getters.
        CP_ACP | CP_THREAD_ACP => unsafe { GetACP() },
        // SAFETY: as above.
        CP_OEMCP => unsafe { GetOEMCP() },
        CP_MACCP => 10000,
        cp => cp,
    };
    Some(match code_page {
        CP_UTF8 => (4, NO_LEAD_BYTES),
        CP_UTF7 => (5, NO_LEAD_BYTES),
        932 => (2, LEAD_BYTES_932),
        936 | 949 | 950 => (2, LEAD_BYTES_DBCS),
        437 | 737 | 775 | 850 | 852 | 855 | 857 | 858 | 860..=866 | 869 | 874 | 1250..=1258
        | 10000 | 20127 | 20866 | 21866 | 28591..=28599 | 28603 | 28605 => (1, NO_LEAD_BYTES),
        _ => return None,
    })
}

pub(crate) unsafe extern "win64" fn GetCPInfo(code_page: u32, info: *mut CPINFO) -> BOOL {
    let Some((max, lead)) = code_page_info(code_page).filter(|_| !info.is_null()) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let mut lead_bytes = [0u8; 12];
    lead_bytes[..lead.len()].copy_from_slice(lead);
    // SAFETY: caller's writable `CPINFO`.
    unsafe {
        *info = CPINFO {
            MaxCharSize: max,
            DefaultChar: [b'?', 0],
            LeadByte: lead_bytes,
        };
    }
    1
}


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Locale {
    EnUs,
    Invariant,
}

/// The locale a name names: NULL (`LOCALE_NAME_USER_DEFAULT`), `LOCALE_NAME_SYSTEM_DEFAULT`
/// and `en-US` are en-US; "" is `LOCALE_NAME_INVARIANT`. Other names have no data here.
unsafe fn locale_by_name(name: *const u16) -> Option<Locale> {
    // SAFETY: NULL or a NUL-terminated name.
    let Some(name) = (unsafe { wide_to_string(name) }) else {
        return Some(Locale::EnUs);
    };
    let en_us = ["en-US", "!x-sys-default-locale"];
    if name.is_empty() {
        Some(Locale::Invariant)
    } else if en_us.iter().any(|n| name.eq_ignore_ascii_case(n)) {
        Some(Locale::EnUs)
    } else {
        None
    }
}

const LCMAP_LOWERCASE: u32 = 0x100;
const LCMAP_UPPERCASE: u32 = 0x200;
const LCMAP_SORTKEY: u32 = 0x400;
const LCMAP_BYTEREV: u32 = 0x800;
const LCMAP_LINGUISTIC_CASING: u32 = 0x0100_0000;
const LOCALE_USE_CP_ACP: u32 = 0x4000_0000;
const NORM_IGNORECASE: u32 = 0x1;
const SORTKEY_FLAGS: u32 = 0x3f | 0x1000 | 0x1_0000 | 0x2_0000 | 0x0800_0000 | LCMAP_BYTEREV;

fn single_char(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// Windows' simple case mapping: one UTF-16 unit to one (a unit whose mapping is longer or
/// leaves the BMP, and a surrogate, stays as it is).
fn map_case(unit: u16, upper: bool) -> u16 {
    let Some(c) = char::from_u32(u32::from(unit)) else {
        return unit;
    };
    let mapped = if upper {
        single_char(c.to_uppercase())
    } else {
        single_char(c.to_lowercase())
    };
    mapped
        .and_then(|m| u16::try_from(u32::from(m)).ok())
        .unwrap_or(unit)
}

/// A sort key whose byte order is `CompareStringEx`'s order: each UTF-16 unit, folded as
/// `CompareStringEx` folds it, as three bytes of 2..=129 (so a shorter string's key sorts
/// first), then Windows' empty diacritic, case and special sections (`01 01 01 01 00`).
fn sort_key(units: &[u16], ignore_case: bool) -> Vec<u8> {
    let mut key = Vec::with_capacity(units.len() * 3 + 5);
    for &u in units {
        let u = if ignore_case && (u16::from(b'a')..=u16::from(b'z')).contains(&u) {
            u - 32
        } else {
            u
        };
        key.extend_from_slice(&[
            (u >> 14) as u8 + 2,
            ((u >> 7) & 0x7f) as u8 + 2,
            (u & 0x7f) as u8 + 2,
        ]);
    }
    key.extend_from_slice(&[1, 1, 1, 1, 0]);
    key
}

pub(crate) unsafe extern "win64" fn LCMapStringEx(
    locale: *const u16,
    flags: u32,
    src: *const u16,
    src_len: c_int,
    dst: *mut u16,
    dst_len: c_int,
    _ver: *const c_void,
    _reserved: *const c_void,
    _sort_handle: isize,
) -> c_int {
    let bad_dst = dst_len < 0 || (dst_len > 0 && dst.is_null());
    if src.is_null() || src_len == 0 || src_len < -1 || bad_dst {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: NULL or a NUL-terminated name.
    if unsafe { locale_by_name(locale) }.is_none() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let flags = flags & !LOCALE_USE_CP_ACP;
    if std::ptr::eq(src, dst) && flags & !(LCMAP_LOWERCASE | LCMAP_UPPERCASE) != 0 {
        set_last_error(ERROR_INVALID_FLAGS);
        return 0;
    }
    // SAFETY: `src` holds `src_len` units, or is NUL-terminated (its NUL counted).
    let units = unsafe {
        let len = if src_len < 0 {
            crate::crt::wcslen(src) + 1
        } else {
            src_len as usize
        };
        std::slice::from_raw_parts(src, len)
    };

    if flags & LCMAP_SORTKEY != 0 {
        if flags & !(LCMAP_SORTKEY | SORTKEY_FLAGS) != 0 {
            set_last_error(ERROR_INVALID_FLAGS);
            return 0;
        }
        // A NUL-terminated string's key stops at its NUL, as `CompareStringEx` does.
        let units = if src_len < 0 {
            &units[..units.len() - 1]
        } else {
            units
        };
        let mut key = sort_key(units, flags & NORM_IGNORECASE != 0);
        if flags & LCMAP_BYTEREV != 0 {
            for pair in key.as_chunks_mut::<2>().0 {
                pair.swap(0, 1);
            }
        }
        if dst_len == 0 {
            return key.len() as c_int;
        }
        if (dst_len as usize) < key.len() {
            set_last_error(ERROR_INSUFFICIENT_BUFFER);
            return 0;
        }
        // SAFETY: `dst` holds `dst_len >= key.len()` bytes.
        unsafe { std::ptr::copy_nonoverlapping(key.as_ptr(), dst.cast::<u8>(), key.len()) };
        return key.len() as c_int;
    }

    let case = flags & (LCMAP_LOWERCASE | LCMAP_UPPERCASE);
    let byterev = flags & LCMAP_BYTEREV != 0;
    let mapping = LCMAP_LOWERCASE | LCMAP_UPPERCASE | LCMAP_LINGUISTIC_CASING | LCMAP_BYTEREV;
    let rest = flags & !mapping;
    // Title case (both) and the kana, width, Chinese and NORM_* mappings are not here.
    if rest != 0 || case == LCMAP_LOWERCASE | LCMAP_UPPERCASE || (case == 0 && !byterev) {
        set_last_error(ERROR_INVALID_FLAGS);
        return 0;
    }
    let mapped: Vec<u16> = units
        .iter()
        .map(|&u| {
            let u = match case {
                LCMAP_LOWERCASE => map_case(u, false),
                LCMAP_UPPERCASE => map_case(u, true),
                _ => u,
            };
            if byterev { u.swap_bytes() } else { u }
        })
        .collect();
    if dst_len == 0 {
        return mapped.len() as c_int;
    }
    if (dst_len as usize) < mapped.len() {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    // SAFETY: `dst` holds `dst_len >= mapped.len()` units (it may be `src`).
    unsafe { std::ptr::copy(mapped.as_ptr(), dst, mapped.len()) };
    mapped.len() as c_int
}

const LOCALE_RETURN_NUMBER: u32 = 0x2000_0000;

enum LocaleValue {
    Text(&'static str),
    Number(u32),
    LangId(u32),
}

const DAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const ABBREV_DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const SHORTEST_DAY_NAMES: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];
const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const ABBREV_MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn locale_value(locale: Locale, lctype: u32) -> Option<LocaleValue> {
    use LocaleValue::{LangId, Number, Text};
    let inv = locale == Locale::Invariant;
    let pick = |en_us, invariant| Text(if inv { invariant } else { en_us });
    let pick_number = |en_us: u32, invariant: u32| Number(if inv { invariant } else { en_us });
    Some(match lctype {
        0x0001 => LangId(if inv { 0x007f } else { 0x0409 }), // ILANGUAGE
        0x0009 => LangId(if inv { 0x007f } else { 0x0409 }), // IDEFAULTLANGUAGE
        0x000b => Number(437),                              // IDEFAULTCODEPAGE (OEM)
        0x1004 => Number(1252),                             // IDEFAULTANSICODEPAGE
        0x1011 => Number(10000),                            // IDEFAULTMACCODEPAGE
        0x000c => Text(","),                                // SLIST
        0x000d => pick_number(1, 0),                        // IMEASURE (1: U.S.)
        0x000e => Text("."),                                // SDECIMAL
        0x000f => Text(","),                                // STHOUSAND
        0x0010 => Text("3;0"),                              // SGROUPING
        0x0011 => Number(2),                                // IDIGITS
        0x0012 => Number(1),                                // ILZERO
        0x0013 => Text("0123456789"),                       // SNATIVEDIGITS
        0x0014 => pick("$", "\u{a4}"),                      // SCURRENCY
        0x0015 => pick("USD", "XDR"),                       // SINTLSYMBOL
        0x0016 => Text("."),                                // SMONDECIMALSEP
        0x0017 => Text(","),                                // SMONTHOUSANDSEP
        0x0018 => Text("3;0"),                              // SMONGROUPING
        0x0019 => Number(2),                                // ICURRDIGITS
        0x001d => Text("/"),                                // SDATE
        0x001e => Text(":"),                                // STIME
        0x001f => pick("M/d/yyyy", "MM/dd/yyyy"),           // SSHORTDATE
        0x0020 => pick("dddd, MMMM d, yyyy", "dddd, dd MMMM yyyy"), // SLONGDATE
        0x0021 => Number(0),                                // IDATE (M/D/Y)
        0x0022 => pick_number(0, 1),                        // ILDATE
        0x0023 => pick_number(0, 1),                        // ITIME (1: 24-hour)
        0x0028 => Text("AM"),                               // S1159
        0x0029 => Text("PM"),                               // S2359
        0x002a..=0x0030 => Text(DAY_NAMES[(lctype - 0x2a) as usize]), // SDAYNAME1 (Monday)..
        0x0031..=0x0037 => Text(ABBREV_DAY_NAMES[(lctype - 0x31) as usize]),
        0x0038..=0x0043 => Text(MONTH_NAMES[(lctype - 0x38) as usize]),
        0x0044..=0x004f => Text(ABBREV_MONTH_NAMES[(lctype - 0x44) as usize]),
        0x100e | 0x100f => Text(""), // SMONTHNAME13, SABBREVMONTHNAME13
        0x0050 => Text(""),          // SPOSITIVESIGN
        0x0051 => Text("-"),         // SNEGATIVESIGN
        0x0059 => pick("en", "iv"),  // SISO639LANGNAME
        0x005a => pick("US", "IV"),  // SISO3166CTRYNAME
        0x005c => pick("en-US", ""), // SNAME
        0x0060..=0x0066 => Text(SHORTEST_DAY_NAMES[(lctype - 0x60) as usize]),
        0x0067 => pick("eng", "ivl"), // SISO639LANGNAME2
        0x0068 => pick("USA", "ivc"), // SISO3166CTRYNAME2
        0x0072 => pick(
            "English (United States)",
            "Invariant Language (Invariant Country)",
        ),
        0x0079 => pick("h:mm tt", "HH:mm"), // SSHORTTIME
        0x1001 => pick("English", "Invariant Language"), // SENGLISHLANGUAGENAME
        0x1002 => pick("United States", "Invariant Country"), // SENGLISHCOUNTRYNAME
        0x1003 => pick("h:mm:ss tt", "HH:mm:ss"), // STIMEFORMAT
        0x1006 => pick("MMMM yyyy", "yyyy MMMM"), // SYEARMONTH
        0x1009 => Number(1),          // ICALENDARTYPE (Gregorian)
        0x100a => pick_number(1, 9),  // IPAPERSIZE (letter / A4)
        0x100c => Number(6),          // IFIRSTDAYOFWEEK (Sunday)
        0x100d => Number(0),          // IFIRSTWEEKOFYEAR
        0x1010 => Number(1),          // INEGNUMBER
        0x1014 => Number(1),          // IDIGITSUBSTITUTION
        _ => return None,
    })
}

pub(crate) unsafe extern "win64" fn GetLocaleInfoEx(
    name: *const u16,
    lctype: u32,
    buf: *mut u16,
    len: c_int,
) -> c_int {
    // SAFETY: NULL or a NUL-terminated name.
    let Some(locale) = (unsafe { locale_by_name(name) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    if len < 0 || (len > 0 && buf.is_null()) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // The high word holds flags (NOUSEROVERRIDE, USE_CP_ACP, RETURN_NUMBER, ...).
    let Some(value) = locale_value(locale, lctype & 0xffff) else {
        set_last_error(ERROR_INVALID_FLAGS);
        return 0;
    };
    let units: Vec<u16> = match (value, lctype & LOCALE_RETURN_NUMBER != 0) {
        (LocaleValue::Text(_), true) => {
            set_last_error(ERROR_INVALID_FLAGS);
            return 0;
        }
        (LocaleValue::Number(n) | LocaleValue::LangId(n), true) => vec![n as u16, (n >> 16) as u16],
        (LocaleValue::Text(s), false) => s.encode_utf16().chain([0]).collect(),
        (LocaleValue::Number(n), false) => n.to_string().encode_utf16().chain([0]).collect(),
        (LocaleValue::LangId(n), false) => format!("{n:04x}").encode_utf16().chain([0]).collect(),
    };
    if len == 0 {
        return units.len() as c_int;
    }
    if (len as usize) < units.len() {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    // SAFETY: `buf` holds `len >= units.len()` units.
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), buf, units.len()) };
    units.len() as c_int
}

// GetStringTypeW: ASCII and Latin-1 as Windows' tables have them; past Latin-1 from Rust's
// char properties and the main punctuation and format blocks (unassigned code points read as
// defined, combining marks as letters where Unicode counts them alphabetic).

const CT_CTYPE1: u32 = 1;
const CT_CTYPE2: u32 = 2;
const CT_CTYPE3: u32 = 4;

const C1_UPPER: u16 = 0x1;
const C1_LOWER: u16 = 0x2;
const C1_DIGIT: u16 = 0x4;
const C1_SPACE: u16 = 0x8;
const C1_PUNCT: u16 = 0x10;
const C1_CNTRL: u16 = 0x20;
const C1_BLANK: u16 = 0x40;
const C1_XDIGIT: u16 = 0x80;
const C1_ALPHA: u16 = 0x100;
const C1_DEFINED: u16 = 0x200;

const C2_LEFTTORIGHT: u16 = 1;
const C2_RIGHTTOLEFT: u16 = 2;
const C2_EUROPENUMBER: u16 = 3;
const C2_EUROPESEPARATOR: u16 = 4;
const C2_EUROPETERMINATOR: u16 = 5;
const C2_ARABICNUMBER: u16 = 6;
const C2_COMMONSEPARATOR: u16 = 7;
const C2_BLOCKSEPARATOR: u16 = 8;
const C2_SEGMENTSEPARATOR: u16 = 9;
const C2_WHITESPACE: u16 = 10;
const C2_OTHERNEUTRAL: u16 = 11;

const C3_NONSPACING: u16 = 0x1;
const C3_DIACRITIC: u16 = 0x2;
const C3_SYMBOL: u16 = 0x8;
const C3_KATAKANA: u16 = 0x10;
const C3_HIRAGANA: u16 = 0x20;
const C3_HALFWIDTH: u16 = 0x40;
const C3_FULLWIDTH: u16 = 0x80;
const C3_IDEOGRAPH: u16 = 0x100;
const C3_LEXICAL: u16 = 0x400;
const C3_HIGHSURROGATE: u16 = 0x800;
const C3_LOWSURROGATE: u16 = 0x1000;
const C3_ALPHA: u16 = 0x8000;

fn is_format(u: u16) -> bool {
    matches!(
        u,
        0xad | 0x600..=0x605
            | 0x61c
            | 0x6dd
            | 0x70f
            | 0x8e2
            | 0x180e
            | 0x200b..=0x200f
            | 0x202a..=0x202e
            | 0x2060..=0x2064
            | 0x2066..=0x206f
            | 0xfeff
            | 0xfff9..=0xfffb
    )
}

fn is_punctuation(u: u16) -> bool {
    matches!(
        u,
        0x37e | 0x387 | 0x55a..=0x55f | 0x589 | 0x58a | 0x5be | 0x5c0 | 0x5c3 | 0x5c6
            | 0x5f3 | 0x5f4 | 0x609 | 0x60a | 0x60c | 0x60d | 0x61b | 0x61d..=0x61f
            | 0x66a..=0x66d | 0x6d4 | 0x700..=0x70d | 0x964 | 0x965 | 0x970 | 0xe4f
            | 0xe5a | 0xe5b | 0x2010..=0x2027 | 0x2030..=0x2043 | 0x2045..=0x2051
            | 0x2053..=0x205e | 0x207d | 0x207e | 0x208d | 0x208e | 0x2308..=0x230b
            | 0x2329 | 0x232a | 0x2768..=0x2775 | 0x27c5 | 0x27c6 | 0x27e6..=0x27ef
            | 0x2983..=0x2998 | 0x29d8..=0x29db | 0x29fc | 0x29fd | 0x2e00..=0x2e2e
            | 0x2e30..=0x2e4f | 0x3001..=0x3003 | 0x3008..=0x3011 | 0x3014..=0x301f
            | 0x3030 | 0x303d | 0x30a0 | 0x30fb | 0xfe10..=0xfe19 | 0xfe30..=0xfe52
            | 0xfe54..=0xfe61 | 0xfe63 | 0xfe68 | 0xfe6a | 0xfe6b | 0xff01..=0xff03
            | 0xff05..=0xff0a | 0xff0c..=0xff0f | 0xff1a | 0xff1b | 0xff1f | 0xff20
            | 0xff3b..=0xff3d | 0xff3f | 0xff5b | 0xff5d | 0xff5f..=0xff65
    )
}

fn is_noncharacter(u: u16) -> bool {
    matches!(u, 0xfdd0..=0xfdef | 0xfffe | 0xffff)
}

/// Latin-1 letters whose canonical decomposition starts with an ASCII letter: Windows gives
/// them that letter's types too (so `é` is a hex digit, as `e` is).
fn decomposes_from_ascii(u: u16) -> bool {
    matches!(
        u,
        0xc0..=0xc5 | 0xc7..=0xcf | 0xd1..=0xd6 | 0xd9..=0xdd | 0xe0..=0xe5 | 0xe7..=0xef
            | 0xf1..=0xf6 | 0xf9..=0xfd | 0xff
    )
}

fn ascii_base(u: u16) -> u16 {
    let lower = u >= 0xe0;
    let base = match u | 0x20 {
        0xe0..=0xe5 => b'a',
        0xe7 => b'c',
        0xe8..=0xeb => b'e',
        0xec..=0xef => b'i',
        0xf1 => b'n',
        0xf2..=0xf6 => b'o',
        0xf9..=0xfc => b'u',
        _ => b'y',
    };
    u16::from(if lower { base } else { base.to_ascii_uppercase() })
}

fn ctype1(u: u16) -> u16 {
    const D: u16 = C1_DEFINED;
    match u {
        0x09 => D | C1_CNTRL | C1_SPACE | C1_BLANK,
        0x0a..=0x0d | 0x85 => D | C1_CNTRL | C1_SPACE,
        0x00..=0x1f | 0x7f..=0x9f => D | C1_CNTRL,
        0x20 | 0xa0 | 0x3000 => D | C1_SPACE | C1_BLANK,
        0x30..=0x39 => D | C1_DIGIT | C1_XDIGIT,
        0x41..=0x46 => D | C1_ALPHA | C1_UPPER | C1_XDIGIT,
        0x47..=0x5a | 0xc6 | 0xd0 | 0xd8 | 0xde => D | C1_ALPHA | C1_UPPER,
        0x61..=0x66 => D | C1_ALPHA | C1_LOWER | C1_XDIGIT,
        0x67..=0x7a | 0xdf | 0xe6 | 0xf0 | 0xf8 | 0xfe => D | C1_ALPHA | C1_LOWER,
        0x21..=0x7e => D | C1_PUNCT,
        // Latin-1 signs are all punctuation to Windows, some more as well.
        0xaa | 0xb5 | 0xba => D | C1_PUNCT | C1_ALPHA | C1_LOWER,
        0xad => D | C1_PUNCT | C1_CNTRL,
        0xb2 | 0xb3 | 0xb9 => D | C1_PUNCT | C1_DIGIT,
        0xa1..=0xbf | 0xd7 | 0xf7 => D | C1_PUNCT,
        _ if decomposes_from_ascii(u) => ctype1(ascii_base(u)),
        0xd800..=0xdfff => D,
        0x2028 | 0x2029 => D | C1_SPACE,
        0xfeff => D | C1_CNTRL | C1_BLANK,
        0xff10..=0xff19 => D | C1_DIGIT | C1_XDIGIT,
        0xff21..=0xff26 => D | C1_ALPHA | C1_UPPER | C1_XDIGIT,
        0xff41..=0xff46 => D | C1_ALPHA | C1_LOWER | C1_XDIGIT,
        _ if is_noncharacter(u) => 0,
        _ if is_format(u) => D | C1_CNTRL,
        _ if is_punctuation(u) => D | C1_PUNCT,
        _ => {
            let Some(c) = char::from_u32(u32::from(u)) else {
                return 0;
            };
            if c.is_whitespace() {
                D | C1_SPACE | C1_BLANK
            } else if c.is_alphabetic() {
                let (upper, lower) = (c.is_uppercase(), c.is_lowercase());
                // Titlecase letters (`ǅ`) are both.
                let title = !upper
                    && !lower
                    && single_char(c.to_uppercase()) != Some(c)
                    && single_char(c.to_lowercase()) != Some(c);
                let mut t = D | C1_ALPHA;
                if upper || title {
                    t |= C1_UPPER;
                }
                if lower || title {
                    t |= C1_LOWER;
                }
                t
            } else if c.is_numeric() {
                D | C1_DIGIT
            } else {
                D
            }
        }
    }
}

fn ctype2(u: u16) -> u16 {
    match u {
        0x09 | 0x0b | 0x1f => C2_SEGMENTSEPARATOR,
        0x0a | 0x0d | 0x1c..=0x1e | 0x85 | 0x2029 => C2_BLOCKSEPARATOR,
        0x0c | 0x20 | 0x2028 => C2_WHITESPACE,
        0x00..=0x1f | 0x7f..=0x9f | 0xad => 0,
        0x23..=0x25 | 0xa2..=0xa5 | 0xb0 | 0xb1 => C2_EUROPETERMINATOR,
        0x2b | 0x2d => C2_EUROPESEPARATOR,
        0x2c | 0x2e | 0x2f | 0x3a | 0xa0 => C2_COMMONSEPARATOR,
        0x30..=0x39 | 0xb2 | 0xb3 | 0xb9 => C2_EUROPENUMBER,
        0x41..=0x5a | 0x61..=0x7a | 0xaa | 0xb5 | 0xba => C2_LEFTTORIGHT,
        0xc0..=0xd6 | 0xd8..=0xf6 | 0xf8..=0xff => C2_LEFTTORIGHT,
        0x21..=0xbf | 0xd7 | 0xf7 => C2_OTHERNEUTRAL,
        0xd800..=0xdfff | 0x200e => C2_LEFTTORIGHT,
        0x200f => C2_RIGHTTOLEFT,
        0x0660..=0x0669 | 0x066b | 0x066c | 0x0600..=0x0605 => C2_ARABICNUMBER,
        0x06f0..=0x06f9 | 0x2070 | 0x2074..=0x2079 | 0x2080..=0x2089 | 0xff10..=0xff19 => {
            C2_EUROPENUMBER
        }
        0x202a..=0x202e | 0x2066..=0x2069 => C2_OTHERNEUTRAL,
        _ if is_noncharacter(u) || is_format(u) => 0,
        _ => {
            let Some(c) = char::from_u32(u32::from(u)) else {
                return 0;
            };
            let rtl = matches!(u, 0x0590..=0x08ff | 0xfb1d..=0xfdff | 0xfe70..=0xfefe);
            if c.is_whitespace() {
                C2_WHITESPACE
            } else if c.is_alphanumeric() {
                if rtl { C2_RIGHTTOLEFT } else { C2_LEFTTORIGHT }
            } else {
                C2_OTHERNEUTRAL
            }
        }
    }
}

fn ctype3(u: u16) -> u16 {
    const SH: u16 = C3_SYMBOL | C3_HALFWIDTH;
    const LEX: u16 = C3_LEXICAL | C3_HALFWIDTH;
    match u {
        0x09..=0x0d => C3_SYMBOL,
        0x00..=0x1f | 0x7f..=0x9f => 0,
        0x30..=0x39 => C3_HALFWIDTH,
        0x41..=0x5a | 0x61..=0x7a => C3_ALPHA | C3_HALFWIDTH,
        // ASCII signs: symbols, but `'` and `-` are only lexical.
        0x27 | 0x2d => LEX,
        0x22 | 0x24 | 0x2f | 0x3d | 0x40 | 0x5c | 0x5f | 0x7e => SH | LEX,
        0x5e | 0x60 => SH | LEX | C3_DIACRITIC,
        0x20..=0x7e => SH,
        0xa2 | 0xa3 | 0xa5 | 0xa6 | 0xac => SH,
        0xa8 | 0xb4 | 0xb8 => C3_SYMBOL | C3_LEXICAL | C3_DIACRITIC,
        0xaf => SH | C3_LEXICAL | C3_DIACRITIC,
        0xad => C3_SYMBOL | C3_LEXICAL,
        0xb7 => C3_SYMBOL | C3_DIACRITIC,
        0xaa | 0xba => C3_ALPHA | C3_LEXICAL,
        0xb5 | 0xc6 | 0xd0 | 0xde | 0xdf | 0xe6 | 0xf0 | 0xfe => C3_ALPHA,
        0xd8 | 0xf8 => C3_ALPHA | C3_NONSPACING | C3_DIACRITIC,
        0xb2 | 0xb3 | 0xb9 | 0xbc..=0xbe => 0,
        0xa0..=0xbf | 0xd7 | 0xf7 => C3_SYMBOL,
        _ if decomposes_from_ascii(u) => C3_ALPHA | C3_HALFWIDTH | C3_NONSPACING,
        0xd800..=0xdbff => C3_HIGHSURROGATE,
        0xdc00..=0xdfff => C3_LOWSURROGATE,
        0x0300..=0x036f => C3_NONSPACING | C3_DIACRITIC,
        0x3041..=0x3096 | 0x309d..=0x309f => C3_HIRAGANA | C3_ALPHA,
        0x30a1..=0x30fa | 0x30fd..=0x30ff => C3_KATAKANA | C3_ALPHA,
        0xff66..=0xff9d => C3_KATAKANA | C3_HALFWIDTH | C3_ALPHA,
        0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff => C3_IDEOGRAPH | C3_ALPHA,
        0xff01..=0xff5e => {
            let alpha = char::from_u32(u32::from(u)).is_some_and(char::is_alphabetic);
            C3_FULLWIDTH | if alpha { C3_ALPHA } else { 0 }
        }
        _ => {
            let alpha = char::from_u32(u32::from(u)).is_some_and(char::is_alphabetic);
            if alpha && !is_noncharacter(u) { C3_ALPHA } else { 0 }
        }
    }
}

pub(crate) unsafe extern "win64" fn GetStringTypeW(
    info_type: u32,
    src: *const u16,
    count: c_int,
    types: *mut u16,
) -> BOOL {
    let classify: fn(u16) -> u16 = match info_type {
        CT_CTYPE1 => ctype1,
        CT_CTYPE2 => ctype2,
        CT_CTYPE3 => ctype3,
        _ => {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
    };
    if src.is_null() || types.is_null() || count < -1 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: `src` holds `count` units or is NUL-terminated (its NUL typed too); `types`
    // holds as many.
    unsafe {
        let len = if count == -1 {
            crate::crt::wcslen(src) + 1
        } else {
            count as usize
        };
        for i in 0..len {
            *types.add(i) = classify(*src.add(i));
        }
    }
    1
}


fn fill_random(mut out: &mut [u8]) -> bool {
    while !out.is_empty() {
        // SAFETY: Linux `getrandom` into valid mutable slice.
        let n = unsafe { libc::getrandom(out.as_mut_ptr().cast(), out.len(), 0) };
        if n < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
        out = &mut out[n as usize..];
    }
    true
}

pub(crate) unsafe extern "win64" fn BCryptGenRandom(
    _alg: HANDLE,
    buf: *mut u8,
    len: u32,
    _flags: u32,
) -> NTSTATUS {
    if buf.is_null() && len > 0 {
        return STATUS_INVALID_PARAMETER;
    }
    if len == 0 {
        return STATUS_SUCCESS;
    }
    // SAFETY: caller promises `buf` is writable for `len` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(buf, len as usize) };
    // `getrandom(2)` writes into the title's buffer: write-watched card pages are opened for it.
    let _opened = pengvin_linux::mem::dirty::open(buf as usize, len as usize);
    if fill_random(slice) {
        STATUS_SUCCESS
    } else {
        STATUS_INVALID_PARAMETER
    }
}

#[derive(Clone, Copy)]
enum BcryptAlg {
    Rng,
    Sha256,
}

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                Self::compress(&mut self.state, &blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let blk: [u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, &blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..].fill(0);
            let blk = self.buf;
            Self::compress(&mut self.state, &blk);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let blk = self.buf;
        Self::compress(&mut self.state, &blk);
        let mut out = [0u8; 32];
        for (i, w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }
}

static NEXT_BCRYPT: AtomicUsize = AtomicUsize::new(0x5000_0000);
static BCRYPT_ALGS: LazyLock<Mutex<HashMap<usize, BcryptAlg>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static BCRYPT_HASHES: LazyLock<Mutex<HashMap<usize, Sha256>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) unsafe extern "win64" fn BCryptOpenAlgorithmProvider(
    out: *mut HANDLE,
    alg_id: *const u16,
    _impl: *const u16,
    _flags: u32,
) -> NTSTATUS {
    if out.is_null() || alg_id.is_null() {
        return STATUS_INVALID_PARAMETER;
    }
    // SAFETY: NUL-terminated UTF-16 algorithm id.
    let Some(name) = (unsafe { wide_to_string(alg_id) }) else {
        return STATUS_INVALID_PARAMETER;
    };
    let alg = match name.to_ascii_uppercase().as_str() {
        "RNG" => BcryptAlg::Rng,
        "SHA256" => BcryptAlg::Sha256,
        _ => return STATUS_NOT_SUPPORTED,
    };
    let id = NEXT_BCRYPT.fetch_add(4, Ordering::Relaxed);
    BCRYPT_ALGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, alg);
    // SAFETY: caller's writable handle pointer.
    unsafe { *out = id as HANDLE };
    STATUS_SUCCESS
}

pub(crate) unsafe extern "win64" fn BCryptCloseAlgorithmProvider(alg: HANDLE, _flags: u32) -> NTSTATUS {
    let removed = BCRYPT_ALGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(alg as usize));
    if removed.is_some() {
        STATUS_SUCCESS
    } else {
        STATUS_INVALID_HANDLE
    }
}

pub(crate) unsafe extern "win64" fn BCryptGetProperty(
    obj: HANDLE,
    prop: *const u16,
    out: *mut u8,
    out_len: u32,
    written: *mut u32,
    _flags: u32,
) -> NTSTATUS {
    if prop.is_null() || written.is_null() {
        return STATUS_INVALID_PARAMETER;
    }
    let Some(&BcryptAlg::Sha256) = BCRYPT_ALGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(obj as usize))
    else {
        return STATUS_INVALID_HANDLE;
    };
    // SAFETY: NUL-terminated UTF-16 property name.
    let Some(name) = (unsafe { wide_to_string(prop) }) else {
        return STATUS_INVALID_PARAMETER;
    };
    let val: u32 = match name.as_str() {
        "HashDigestLength" => 32,
        "ObjectLength" => 128,
        _ => return STATUS_NOT_SUPPORTED,
    };
    // SAFETY: caller's writable pointers.
    unsafe {
        *written = 4;
        if !out.is_null() && out_len >= 4 {
            std::ptr::copy_nonoverlapping(val.to_le_bytes().as_ptr(), out, 4);
        }
    }
    STATUS_SUCCESS
}

pub(crate) unsafe extern "win64" fn BCryptCreateHash(
    alg: HANDLE,
    out: *mut HANDLE,
    _obj_buf: *mut u8,
    _obj_len: u32,
    _secret: *const u8,
    _secret_len: u32,
    _flags: u32,
) -> NTSTATUS {
    if out.is_null() {
        return STATUS_INVALID_PARAMETER;
    }
    let Some(&BcryptAlg::Sha256) = BCRYPT_ALGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(alg as usize))
    else {
        return STATUS_INVALID_HANDLE;
    };
    let id = NEXT_BCRYPT.fetch_add(4, Ordering::Relaxed);
    BCRYPT_HASHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, Sha256::new());
    // SAFETY: caller's writable handle pointer.
    unsafe { *out = id as HANDLE };
    STATUS_SUCCESS
}

pub(crate) unsafe extern "win64" fn BCryptHashData(
    hash: HANDLE,
    input: *const u8,
    len: u32,
    _flags: u32,
) -> NTSTATUS {
    if input.is_null() && len > 0 {
        return STATUS_INVALID_PARAMETER;
    }
    let mut table = BCRYPT_HASHES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = table.get_mut(&(hash as usize)) else {
        return STATUS_INVALID_HANDLE;
    };
    if len > 0 {
        // SAFETY: caller promises `input` is readable for `len` bytes.
        state.update(unsafe { std::slice::from_raw_parts(input, len as usize) });
    }
    STATUS_SUCCESS
}

pub(crate) unsafe extern "win64" fn BCryptFinishHash(
    hash: HANDLE,
    out: *mut u8,
    len: u32,
    _flags: u32,
) -> NTSTATUS {
    if out.is_null() || len < 32 {
        return STATUS_INVALID_PARAMETER;
    }
    let mut table = BCRYPT_HASHES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = table.remove(&(hash as usize)) else {
        return STATUS_INVALID_HANDLE;
    };
    let digest = state.finish();
    // SAFETY: `len >= 32`.
    unsafe { std::ptr::copy_nonoverlapping(digest.as_ptr(), out, 32) };
    STATUS_SUCCESS
}

pub(crate) unsafe extern "win64" fn BCryptDestroyHash(hash: HANDLE) -> NTSTATUS {
    BCRYPT_HASHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(hash as usize));
    STATUS_SUCCESS
}


#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

pub(crate) unsafe extern "win64" fn CoInitialize(_reserved: *mut c_void) -> HRESULT {
    S_OK
}

pub(crate) unsafe extern "win64" fn CoInitializeEx(_reserved: *mut c_void, _coinit: u32) -> HRESULT {
    S_OK
}

pub(crate) unsafe extern "win64" fn CoUninitialize() {}

pub(crate) unsafe extern "win64" fn RoInitialize(_init_type: c_int) -> HRESULT {
    S_OK
}

pub(crate) unsafe extern "win64" fn RoUninitialize() {}

pub(crate) unsafe extern "win64" fn CoCreateGuid(out: *mut GUID) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut bytes = [0u8; 16];
    if !fill_random(&mut bytes) {
        return E_INVALIDARG;
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    // SAFETY: caller's writable `GUID`.
    unsafe {
        *out = GUID {
            data1: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            data2: u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
            data3: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
            data4: bytes[8..16].try_into().unwrap(),
        };
    }
    S_OK
}

pub(crate) unsafe extern "win64" fn StringFromGUID2(
    guid: *const GUID,
    out: *mut u16,
    cap: c_int,
) -> c_int {
    if guid.is_null() || out.is_null() || cap < 39 {
        return 0;
    }
    // SAFETY: readable `guid`.
    let g = unsafe { &*guid };
    let text = format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}\0",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    );
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `cap >= 39 == units.len()`.
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len()) };
    units.len() as c_int
}

pub(crate) unsafe extern "win64" fn CoTaskMemAlloc(size: usize) -> *mut c_void {
    // SAFETY: standard allocator.
    unsafe { crate::crt::malloc(size) }
}

pub(crate) unsafe extern "win64" fn CoTaskMemRealloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: standard allocator.
    unsafe { crate::crt::realloc(ptr, size) }
}

pub(crate) unsafe extern "win64" fn CoTaskMemFree(ptr: *mut c_void) {
    // SAFETY: standard allocator.
    unsafe { crate::crt::free(ptr) }
}

/// `PROPVARIANT` (24 bytes on x64): the type, three reserved words, then the value, whose
/// counted forms (`CA*`, `BLOB`) are a `u32` count at 8 and a pointer at 16.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PROPVARIANT {
    pub vt: u16,
    pub reserved: [u16; 3],
    pub value: [u64; 2],
}

const STG_E_INVALIDPARAMETER: HRESULT = 0x8003_0057_u32 as i32;

const VT_BSTR: u16 = 8;
const VT_DISPATCH: u16 = 9;
const VT_VARIANT: u16 = 12;
const VT_UNKNOWN: u16 = 13;
const VT_LPSTR: u16 = 30;
const VT_LPWSTR: u16 = 31;
const VT_BLOB: u16 = 65;
const VT_STREAM: u16 = 66;
const VT_STORAGE: u16 = 67;
const VT_STREAMED_OBJECT: u16 = 68;
const VT_STORED_OBJECT: u16 = 69;
const VT_BLOB_OBJECT: u16 = 70;
const VT_CF: u16 = 71;
const VT_CLSID: u16 = 72;
const VT_VECTOR: u16 = 0x1000;
const VT_ARRAY: u16 = 0x2000;

fn propvariant_type_valid(vt: u16) -> bool {
    let scalar = matches!(vt, 0..=11 | 13 | 14 | 16..=23);
    let pointer = matches!(vt, VT_LPSTR | VT_LPWSTR | VT_BLOB..=VT_CLSID) || vt == 64;
    let vector = vt & VT_VECTOR != 0
        && matches!(vt & !VT_VECTOR, 2..=8 | 10..=12 | 16..=21 | 30 | 31 | 64 | 71 | 72);
    let array = vt & VT_ARRAY != 0 && matches!(vt & !VT_ARRAY, 2..=14 | 16..=19 | 22 | 23);
    scalar || pointer || vector || array
}

unsafe fn release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    // SAFETY: a COM object: its first word is its vtable.
    unsafe {
        let vtable = *obj.cast::<*const usize>();
        let release =
            std::mem::transmute::<usize, extern "win64" fn(*mut c_void) -> u32>(*vtable.add(2));
        release(obj);
    }
}

/// `PropVariantClear` (combase): frees what the value owns by its type, then zeroes it (type
/// VT_EMPTY). An unknown type is zeroed too, with STG_E_INVALIDPARAMETER, as Windows does.
/// BSTRs and SAFEARRAYs are left alone: nothing here allocates them (no `SysAllocString` or
/// `SafeArrayCreate`), so there is no allocator to give them back to.
pub(crate) unsafe extern "win64" fn PropVariantClear(pv: *mut PROPVARIANT) -> HRESULT {
    if pv.is_null() {
        return S_OK;
    }
    // SAFETY: caller's `PROPVARIANT`.
    let var = unsafe { &mut *pv };
    let vt = var.vt;
    if !propvariant_type_valid(vt) {
        *var = PROPVARIANT::default();
        return STG_E_INVALIDPARAMETER;
    }
    let ptr = var.value[0] as *mut c_void;
    let count = var.value[0] as u32 as usize;
    let elems = var.value[1] as *mut c_void;
    // SAFETY: the value is what its type says, allocated with CoTaskMemAlloc where it owns
    // memory.
    unsafe {
        match vt {
            VT_DISPATCH | VT_UNKNOWN | VT_STREAM | VT_STORAGE | VT_STREAMED_OBJECT
            | VT_STORED_OBJECT => release(ptr),
            VT_LPSTR | VT_LPWSTR | VT_CLSID => CoTaskMemFree(ptr),
            VT_BLOB | VT_BLOB_OBJECT => CoTaskMemFree(elems),
            VT_CF => {
                if !ptr.is_null() {
                    CoTaskMemFree(*ptr.cast::<*mut c_void>().add(1));
                    CoTaskMemFree(ptr);
                }
            }
            _ if vt & VT_VECTOR != 0 => {
                match vt & !VT_VECTOR {
                    VT_VARIANT => {
                        for i in 0..count {
                            PropVariantClear(elems.cast::<PROPVARIANT>().add(i));
                        }
                    }
                    VT_LPSTR | VT_LPWSTR => {
                        for i in 0..count {
                            CoTaskMemFree(*elems.cast::<*mut c_void>().add(i));
                        }
                    }
                    VT_CF => {
                        // CLIPDATA is 16 bytes: its data pointer at 8.
                        for i in 0..count {
                            CoTaskMemFree(*elems.cast::<*mut c_void>().add(i * 2 + 1));
                        }
                    }
                    _ => {}
                }
                CoTaskMemFree(elems);
            }
            VT_BSTR => {}
            _ => {}
        }
    }
    *var = PROPVARIANT::default();
    S_OK
}


pub(crate) unsafe extern "win64" fn EventRegister(
    _provider: *const GUID,
    _cb: *const c_void,
    _ctx: *mut c_void,
    handle: *mut u64,
) -> u32 {
    if !handle.is_null() {
        // SAFETY: caller's writable handle pointer.
        unsafe { *handle = 1 };
    }
    ERROR_SUCCESS
}

pub(crate) unsafe extern "win64" fn EventUnregister(_handle: u64) -> u32 {
    ERROR_SUCCESS
}

pub(crate) unsafe extern "win64" fn EventWrite(
    _handle: u64,
    _desc: *const c_void,
    _count: u32,
    _data: *const c_void,
) -> u32 {
    ERROR_SUCCESS
}

pub(crate) unsafe extern "win64" fn EventWriteTransfer(
    _handle: u64,
    _desc: *const c_void,
    _act: *const GUID,
    _rel: *const GUID,
    _count: u32,
    _data: *const c_void,
) -> u32 {
    ERROR_SUCCESS
}

pub(crate) unsafe extern "win64" fn EventEnabled(_handle: u64, _desc: *const c_void) -> u8 {
    0
}

pub(crate) unsafe extern "win64" fn EventProviderEnabled(_handle: u64, _level: u8, _kw: u64) -> u8 {
    0
}

pub(crate) unsafe extern "win64" fn EventSetInformation(
    _handle: u64,
    _class: u32,
    _info: *const c_void,
    _len: u32,
) -> u32 {
    ERROR_SUCCESS
}

pub(crate) unsafe extern "win64" fn GetAdaptersAddresses(
    _family: u32,
    _flags: u32,
    _reserved: *mut c_void,
    _addrs: *mut c_void,
    _size: *mut u32,
) -> u32 {
    ERROR_NO_DATA
}

// WinHTTP offline, as the Wine path's network guard leaves it (`pengvin-hle` `net`): a session
// opens, no proxy is used, and a connection to any server fails with
// `ERROR_WINHTTP_CANNOT_CONNECT`, so no connect or request handle ever exists.

const ERROR_WINHTTP_INCORRECT_HANDLE_TYPE: u32 = 12018;
const ERROR_WINHTTP_CANNOT_CONNECT: u32 = 12029;
const WINHTTP_ACCESS_TYPE_NO_PROXY: u32 = 1;
const WINHTTP_OPTION_CONTEXT_VALUE: u32 = 45;
const WINHTTP_OPTION_PROXY: u32 = 38;
const WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING: u32 = 0x800;

type WinHttpCallback = unsafe extern "win64" fn(HANDLE, usize, u32, *mut c_void, u32);

#[derive(Default)]
struct HttpSession {
    callback: usize,
    notify: u32,
    options: HashMap<u32, Vec<u8>>,
}

static HTTP_SESSIONS: LazyLock<Mutex<HashMap<usize, HttpSession>>> = LazyLock::new(Mutex::default);
static NEXT_HTTP_SESSION: AtomicUsize = AtomicUsize::new(0x5100_0000);

fn http_sessions() -> pengvin_probe::MutexGuard<'static, HashMap<usize, HttpSession>> {
    HTTP_SESSIONS.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_http_session(handle: HANDLE) -> bool {
    http_sessions().contains_key(&(handle as usize))
}

/// A call on a handle that is not what it takes: a session where a connect or request handle
/// belongs is `ERROR_WINHTTP_INCORRECT_HANDLE_TYPE`; anything else is no handle, as in Wine
/// when `grab_object` fails.
fn winhttp_bad_handle(handle: HANDLE) -> BOOL {
    set_last_error(if is_http_session(handle) {
        ERROR_WINHTTP_INCORRECT_HANDLE_TYPE
    } else {
        ERROR_INVALID_HANDLE
    });
    0
}

fn winhttp_once(what: &str, detail: String) {
    static SEEN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    if SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert(format!("{what}: {detail}")) {
        tracing::info!(detail, "{what}");
    }
}

pub(crate) unsafe extern "win64" fn WinHttpOpen(
    _agent: *const u16,
    access: u32,
    _proxy: *const u16,
    _bypass: *const u16,
    _flags: u32,
) -> HANDLE {
    if access != WINHTTP_ACCESS_TYPE_NO_PROXY {
        winhttp_once("HTTP proxy ignored", format!("access type {access}"));
    }
    let handle = NEXT_HTTP_SESSION.fetch_add(4, Ordering::Relaxed);
    http_sessions().insert(handle, HttpSession::default());
    handle as HANDLE
}

/// No server is reachable: `ERROR_WINHTTP_CANNOT_CONNECT`, as the Wine path gives for any
/// server that is not loopback (nothing answers on loopback natively).
pub(crate) unsafe extern "win64" fn WinHttpConnect(
    session: HANDLE,
    server: *const u16,
    port: u16,
    _reserved: u32,
) -> HANDLE {
    if server.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return null_mut();
    }
    if !is_http_session(session) {
        set_last_error(ERROR_INVALID_HANDLE);
        return null_mut();
    }
    // SAFETY: a NUL-terminated server name.
    let name = unsafe { wide_to_string(server) }.unwrap_or_default();
    winhttp_once("HTTP connection refused, offline", format!("{name}:{port}"));
    set_last_error(ERROR_WINHTTP_CANNOT_CONNECT);
    null_mut()
}

pub(crate) unsafe extern "win64" fn WinHttpOpenRequest(
    connect: HANDLE,
    _verb: *const u16,
    _object: *const u16,
    _version: *const u16,
    _referrer: *const u16,
    _types: *const *const u16,
    _flags: u32,
) -> HANDLE {
    winhttp_bad_handle(connect);
    null_mut()
}

pub(crate) unsafe extern "win64" fn WinHttpSendRequest(
    request: HANDLE,
    _headers: *const u16,
    _headers_len: u32,
    _optional: *mut c_void,
    _optional_len: u32,
    _total_len: u32,
    _context: usize,
) -> BOOL {
    winhttp_bad_handle(request)
}

pub(crate) unsafe extern "win64" fn WinHttpReceiveResponse(
    request: HANDLE,
    _reserved: *mut c_void,
) -> BOOL {
    winhttp_bad_handle(request)
}

pub(crate) unsafe extern "win64" fn WinHttpReadData(
    request: HANDLE,
    _buf: *mut c_void,
    _to_read: u32,
    _read: *mut u32,
) -> BOOL {
    winhttp_bad_handle(request)
}

pub(crate) unsafe extern "win64" fn WinHttpWriteData(
    request: HANDLE,
    _buf: *const c_void,
    _to_write: u32,
    _written: *mut u32,
) -> BOOL {
    winhttp_bad_handle(request)
}

pub(crate) unsafe extern "win64" fn WinHttpQueryDataAvailable(
    request: HANDLE,
    _available: *mut u32,
) -> BOOL {
    winhttp_bad_handle(request)
}

pub(crate) unsafe extern "win64" fn WinHttpQueryHeaders(
    request: HANDLE,
    _level: u32,
    _name: *const u16,
    _buf: *mut c_void,
    _buf_len: *mut u32,
    _index: *mut u32,
) -> BOOL {
    winhttp_bad_handle(request)
}

/// A session's option as `WinHttpSetOption` set it; one it never set is
/// `ERROR_INVALID_PARAMETER`. Too small a buffer is `ERROR_INSUFFICIENT_BUFFER` with the size
/// it needs. NULL is no session (Wine takes no global option on it).
pub(crate) unsafe extern "win64" fn WinHttpQueryOption(
    handle: HANDLE,
    option: u32,
    buf: *mut c_void,
    buf_len: *mut u32,
) -> BOOL {
    let sessions = http_sessions();
    let Some(session) = sessions.get(&(handle as usize)) else {
        drop(sessions);
        return winhttp_bad_handle(handle);
    };
    if buf_len.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let Some(value) = session.options.get(&option) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    // SAFETY: the caller's size.
    let room = unsafe { *buf_len } as usize;
    // SAFETY: as above.
    unsafe { *buf_len = value.len() as u32 };
    if buf.is_null() || room < value.len() {
        set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    // SAFETY: `buf` holds `room >= value.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), buf.cast::<u8>(), value.len()) };
    1
}

pub(crate) unsafe extern "win64" fn WinHttpSetOption(
    handle: HANDLE,
    option: u32,
    buf: *mut c_void,
    buf_len: u32,
) -> BOOL {
    let mut sessions = http_sessions();
    let Some(session) = sessions.get_mut(&(handle as usize)) else {
        drop(sessions);
        return winhttp_bad_handle(handle);
    };
    if option == WINHTTP_OPTION_PROXY {
        winhttp_once("HTTP proxy ignored", "WINHTTP_OPTION_PROXY".into());
        return 1;
    }
    if buf.is_null() && buf_len != 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // The context value is a pointer, whatever length is given.
    let len = if option == WINHTTP_OPTION_CONTEXT_VALUE { size_of::<usize>() } else { buf_len as usize };
    let value = if buf.is_null() {
        Vec::new()
    } else {
        // SAFETY: the caller's `len` bytes.
        unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) }.to_vec()
    };
    session.options.insert(option, value);
    1
}

pub(crate) unsafe extern "win64" fn WinHttpSetTimeouts(
    handle: HANDLE,
    resolve: c_int,
    connect: c_int,
    send: c_int,
    receive: c_int,
) -> BOOL {
    if [resolve, connect, send, receive].iter().any(|&t| t < -1) {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if is_http_session(handle) {
        return 1;
    }
    winhttp_bad_handle(handle)
}

pub(crate) unsafe extern "win64" fn WinHttpAddRequestHeaders(
    request: HANDLE,
    headers: *const u16,
    len: u32,
    _flags: u32,
) -> BOOL {
    if headers.is_null() || len == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    winhttp_bad_handle(request)
}

/// Closes a session; a callback that asked for `HANDLE_CLOSING` hears of it first, on this
/// thread, with the session's context value.
pub(crate) unsafe extern "win64" fn WinHttpCloseHandle(handle: HANDLE) -> BOOL {
    let Some(session) = http_sessions().remove(&(handle as usize)) else {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    if session.callback != 0 && session.notify & WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING != 0 {
        let context = session
            .options
            .get(&WINHTTP_OPTION_CONTEXT_VALUE)
            .and_then(|v| v.get(..size_of::<usize>()))
            .map_or(0, |b| usize::from_le_bytes(b.try_into().unwrap_or_default()));
        let mut closed = handle;
        // SAFETY: the callback the title registered for this session.
        let callback: WinHttpCallback = unsafe { std::mem::transmute(session.callback) };
        // SAFETY: as Windows calls it: the handle, its context, the status and the handle as info.
        unsafe {
            callback(
                handle,
                context,
                WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING,
                (&raw mut closed).cast(),
                size_of::<HANDLE>() as u32,
            )
        };
    }
    1
}

// WebSockets. libHttpClient looks these up by name, not through its imports; natively
// `GetProcAddress` gave it NULL, under Wine the host's functions. No request handle exists here
// (connects fail), so no WebSocket handle can either: each answers as Wine's does for a handle
// that is not one, a session being the wrong kind of handle.

fn websocket_bad_handle(handle: HANDLE) -> u32 {
    if is_http_session(handle) {
        ERROR_WINHTTP_INCORRECT_HANDLE_TYPE
    } else {
        ERROR_INVALID_HANDLE
    }
}

pub(crate) unsafe extern "win64" fn WinHttpWebSocketCompleteUpgrade(
    request: HANDLE,
    _context: usize,
) -> HANDLE {
    set_last_error(websocket_bad_handle(request));
    null_mut()
}

pub(crate) unsafe extern "win64" fn WinHttpWebSocketSend(
    socket: HANDLE,
    _kind: u32,
    _buffer: *const c_void,
    _len: u32,
) -> u32 {
    websocket_bad_handle(socket)
}

pub(crate) unsafe extern "win64" fn WinHttpWebSocketReceive(
    socket: HANDLE,
    _buffer: *mut c_void,
    _len: u32,
    _read: *mut u32,
    _kind: *mut u32,
) -> u32 {
    websocket_bad_handle(socket)
}

pub(crate) unsafe extern "win64" fn WinHttpWebSocketShutdown(
    socket: HANDLE,
    _status: u16,
    _reason: *const c_void,
    _len: u32,
) -> u32 {
    websocket_bad_handle(socket)
}

pub(crate) unsafe extern "win64" fn WinHttpWebSocketClose(
    socket: HANDLE,
    _status: u16,
    _reason: *const c_void,
    _len: u32,
) -> u32 {
    websocket_bad_handle(socket)
}

pub(crate) unsafe extern "win64" fn WinHttpWebSocketQueryCloseStatus(
    socket: HANDLE,
    _status: *mut u16,
    _reason: *mut c_void,
    _len: u32,
    _consumed: *mut u32,
) -> u32 {
    websocket_bad_handle(socket)
}

const WINHTTP_INVALID_STATUS_CALLBACK: *mut c_void = usize::MAX as *mut c_void;

pub(crate) unsafe extern "win64" fn WinHttpSetStatusCallback(
    handle: HANDLE,
    callback: *mut c_void,
    flags: u32,
    _reserved: usize,
) -> *mut c_void {
    let mut sessions = http_sessions();
    let Some(session) = sessions.get_mut(&(handle as usize)) else {
        drop(sessions);
        winhttp_bad_handle(handle);
        return WINHTTP_INVALID_STATUS_CALLBACK;
    };
    let before = std::mem::replace(&mut session.callback, callback as usize);
    session.notify = flags;
    before as *mut c_void
}

const ICU_DECODE: u32 = 0x1000_0000;
const ICU_ESCAPE: u32 = 0x8000_0000;
const INTERNET_SCHEME_HTTP: c_int = 1;
const INTERNET_SCHEME_HTTPS: c_int = 2;

#[repr(C)]
pub struct URL_COMPONENTS {
    pub dwStructSize: u32,
    pub lpszScheme: *mut u16,
    pub dwSchemeLength: u32,
    pub nScheme: c_int,
    pub lpszHostName: *mut u16,
    pub dwHostNameLength: u32,
    pub nPort: u16,
    pub lpszUserName: *mut u16,
    pub dwUserNameLength: u32,
    pub lpszPassword: *mut u16,
    pub dwPasswordLength: u32,
    pub lpszUrlPath: *mut u16,
    pub dwUrlPathLength: u32,
    pub lpszExtraInfo: *mut u16,
    pub dwExtraInfoLength: u32,
}

const _: () = assert!(std::mem::size_of::<URL_COMPONENTS>() == 104);

const fn wch(c: u8) -> u16 {
    c as u16
}

fn find_wch(text: &[u16], c: u8, from: usize, to: usize) -> Option<usize> {
    let to = to.min(text.len());
    if from >= to {
        return None;
    }
    text[from..to]
        .iter()
        .position(|&u| u == wch(c))
        .map(|i| from + i)
}

fn ascii_ieq(text: &[u16], word: &str) -> bool {
    text.len() == word.len()
        && text
            .iter()
            .zip(word.bytes())
            .all(|(&u, b)| u < 128 && (u as u8).eq_ignore_ascii_case(&b))
}

fn hex_digit(u: Option<&u16>) -> Option<u32> {
    char::from_u32(u32::from(*u?))?.to_digit(16)
}

fn url_decode(src: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == wch(b'%')
            && let (Some(hi), Some(lo)) = (hex_digit(src.get(i + 1)), hex_digit(src.get(i + 2)))
        {
            out.push((hi * 16 + lo) as u16);
            i += 3;
        } else {
            out.push(src[i]);
            i += 1;
        }
    }
    out
}

fn url_needs_escape(u: u16) -> bool {
    const ESCAPED: &str = " \"#%<>[\\]^`{|}~";
    !(32..127).contains(&u) || ESCAPED.encode_utf16().any(|c| c == u)
}

// `escape_url` in Wine's url.c: escapes from the last `/` on; `None` for a
// code unit above 0xff.
fn url_escape(src: &[u16]) -> Option<Vec<u16>> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let Some(slash) = src.iter().rposition(|&u| u == wch(b'/')) else {
        return Some(src.to_vec());
    };
    let mut out = src[..slash].to_vec();
    for &u in &src[slash..] {
        if u > 0xff {
            return None;
        }
        if url_needs_escape(u) {
            out.extend([
                wch(b'%'),
                wch(HEX[usize::from(u >> 4)]),
                wch(HEX[usize::from(u & 0xf)]),
            ]);
        } else {
            out.push(u);
        }
    }
    Some(out)
}

struct CrackedUrl<'a> {
    text: &'a [u16],
    url: *const u16,
    url_len: usize,
    transformed: bool,
    flags: u32,
    overflow: bool,
}

impl CrackedUrl<'_> {
    // `set_component` in Wine's url.c. A zero length skips the part; a NULL
    // buffer gets a pointer into the caller's URL; a buffer gets a copy.
    unsafe fn set(
        &mut self,
        buf: &mut *mut u16,
        cap: &mut u32,
        at: Option<usize>,
        n: usize,
    ) -> u32 {
        if !buf.is_null() && *cap == 0 {
            return ERROR_INVALID_PARAMETER;
        }
        if *cap == 0 {
            return ERROR_SUCCESS;
        }
        if buf.is_null() {
            if n != 0 && self.flags & (ICU_DECODE | ICU_ESCAPE) != 0 {
                return ERROR_INVALID_PARAMETER;
            }
            // Wine points an empty part into its freed copy; the URL's end
            // is the same empty string and stays valid.
            *buf = match at {
                None => null_mut(),
                // SAFETY: within or one past the caller's URL.
                Some(_) if self.transformed => unsafe { self.url.add(self.url_len) }.cast_mut(),
                // SAFETY: as above.
                Some(i) => unsafe { self.url.add(i) }.cast_mut(),
            };
            *cap = n as u32;
        } else if n >= *cap as usize {
            *cap = n as u32 + 1;
            self.overflow = true;
        } else {
            // SAFETY: `text[at..at + n]` is in bounds and the caller's buffer
            // holds `*cap > n` code units.
            unsafe {
                std::ptr::copy_nonoverlapping(self.text.as_ptr().add(at.unwrap_or(0)), *buf, n);
                *buf.add(n) = 0;
            }
            *cap = n as u32;
        }
        ERROR_SUCCESS
    }
}

fn parse_port(text: &[u16], from: usize, to: usize) -> Result<u16, u32> {
    let mut port = 0u32;
    for &u in text.get(from..to.min(text.len())).unwrap_or(&[]) {
        if !(wch(b'0')..=wch(b'9')).contains(&u) {
            break;
        }
        port = port * 10 + u32::from(u - wch(b'0'));
        if port > 65535 {
            return Err(ERROR_WINHTTP_INVALID_URL);
        }
    }
    Ok(port as u16)
}

macro_rules! crack_set {
    ($c:expr, $buf:expr, $cap:expr, $at:expr, $n:expr) => {
        // SAFETY: `$buf` and `$cap` are the caller's component pair.
        match unsafe { $c.set(&mut $buf, &mut $cap, $at, $n) } {
            ERROR_SUCCESS => {}
            err => return Err(err),
        }
    };
}

fn crack_url(c: &mut CrackedUrl, uc: &mut URL_COMPONENTS, colon: usize) -> Result<c_int, u32> {
    let t = c.text;
    let n = t.len();
    let ch = |i: usize| t.get(i).copied().unwrap_or(0);
    let (scheme, default_port) = if ascii_ieq(&t[..colon], "http") {
        (INTERNET_SCHEME_HTTP, 80)
    } else if ascii_ieq(&t[..colon], "https") {
        (INTERNET_SCHEME_HTTPS, 443)
    } else {
        return Err(ERROR_WINHTTP_UNRECOGNIZED_SCHEME);
    };
    crack_set!(c, uc.lpszScheme, uc.dwSchemeLength, Some(0), colon);

    let mut p = colon + 1;
    if ch(p) != wch(b'/') || ch(p + 1) != wch(b'/') {
        return Err(ERROR_WINHTTP_INVALID_URL);
    }
    p += 2;
    if ch(p) == 0 {
        return Err(ERROR_WINHTTP_INVALID_URL);
    }

    match find_wch(t, b'@', p, n) {
        Some(q) if find_wch(t, b'/', p, q).is_none() => {
            if let Some(r) = find_wch(t, b':', p, q) {
                crack_set!(c, uc.lpszUserName, uc.dwUserNameLength, Some(p), r - p);
                let r = r + 1;
                crack_set!(c, uc.lpszPassword, uc.dwPasswordLength, Some(r), q - r);
            } else {
                crack_set!(c, uc.lpszUserName, uc.dwUserNameLength, Some(p), q - p);
                crack_set!(c, uc.lpszPassword, uc.dwPasswordLength, None, 0);
            }
            p = q + 1;
        }
        _ => {
            crack_set!(c, uc.lpszUserName, uc.dwUserNameLength, None, 0);
            crack_set!(c, uc.lpszPassword, uc.dwPasswordLength, None, 0);
        }
    }

    if let Some(q) = find_wch(t, b'/', p, n) {
        if let Some(r) = find_wch(t, b':', p, q) {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), r - p);
            uc.nPort = if q == r + 1 {
                default_port
            } else {
                parse_port(t, r + 1, q)?
            };
        } else {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), q - p);
            uc.nPort = default_port;
        }
        if let Some(r) = find_wch(t, b'?', q, n) {
            // With no room asked for extra info the query stays in the path.
            if uc.dwExtraInfoLength != 0 {
                crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(q), r - q);
                crack_set!(c, uc.lpszExtraInfo, uc.dwExtraInfoLength, Some(r), n - r);
            } else {
                crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(q), n - q);
            }
        } else {
            crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(q), n - q);
            crack_set!(c, uc.lpszExtraInfo, uc.dwExtraInfoLength, Some(n), 0);
        }
    } else {
        if let Some(r) = find_wch(t, b':', p, n) {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), r - p);
            uc.nPort = if ch(r + 1) == 0 {
                default_port
            } else {
                parse_port(t, r + 1, n)?
            };
        } else {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), n - p);
            uc.nPort = default_port;
        }
        crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(n), 0);
        crack_set!(c, uc.lpszExtraInfo, uc.dwExtraInfoLength, Some(n), 0);
    }
    Ok(scheme)
}

pub(crate) unsafe extern "win64" fn WinHttpCrackUrl(
    url: *const u16,
    len: u32,
    flags: u32,
    uc: *mut URL_COMPONENTS,
) -> BOOL {
    // SAFETY: `uc` is null or the caller's `URL_COMPONENTS`.
    let Some(uc) = (unsafe { uc.as_mut() }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    if url.is_null() || uc.dwStructSize as usize != std::mem::size_of::<URL_COMPONENTS>() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let url_len = if len == 0 {
        // SAFETY: with no length the URL is NUL-terminated.
        unsafe { crate::crt::wcslen(url) }
    } else {
        len as usize
    };
    // SAFETY: the caller's URL holds `url_len` code units.
    let raw = unsafe { std::slice::from_raw_parts(url, url_len) };
    let owned = if flags & ICU_ESCAPE != 0 {
        let Some(escaped) = url_escape(raw) else {
            set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        };
        Some(escaped)
    } else if flags & ICU_DECODE != 0 {
        Some(url_decode(raw))
    } else {
        None
    };
    let text = owned.as_deref().unwrap_or(raw);
    let Some(colon) = find_wch(text, b':', 0, text.len()) else {
        set_last_error(ERROR_WINHTTP_UNRECOGNIZED_SCHEME);
        return 0;
    };
    let mut c = CrackedUrl {
        text,
        url,
        url_len,
        transformed: owned.is_some(),
        flags,
        overflow: false,
    };
    let err = match crack_url(&mut c, uc, colon) {
        Ok(scheme) => {
            uc.nScheme = scheme;
            if c.overflow {
                ERROR_INSUFFICIENT_BUFFER
            } else {
                ERROR_SUCCESS
            }
        }
        Err(err) => err,
    };
    set_last_error(err);
    BOOL::from(err == ERROR_SUCCESS)
}

static CERT_STORE_IDS: LazyLock<Mutex<HashSet<usize>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static NEXT_CERT_STORE: AtomicUsize = AtomicUsize::new(0x5300_0000);

pub(crate) unsafe extern "win64" fn CertOpenSystemStoreW(_prov: usize, protocol: *const u16) -> HANDLE {
    if protocol.is_null() {
        set_last_error(E_INVALIDARG as u32);
        return null_mut();
    }
    let id = NEXT_CERT_STORE.fetch_add(4, Ordering::Relaxed);
    CERT_STORE_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id);
    id as HANDLE
}

// An empty store holds no chain; Wine's is a bare stub that returns NULL.
pub(crate) unsafe extern "win64" fn CertFindChainInStore(
    _store: HANDLE,
    _encoding: u32,
    _find_flags: u32,
    _find_type: u32,
    _find_para: *const c_void,
    _prev: *const c_void,
) -> *const c_void {
    set_last_error(CRYPT_E_NOT_FOUND);
    std::ptr::null()
}

pub(crate) unsafe extern "win64" fn CertFreeCertificateChain(_chain: *const c_void) {}

pub(crate) unsafe extern "win64" fn CertCloseStore(store: HANDLE, _flags: u32) -> BOOL {
    if store.is_null() {
        return 1;
    }
    let closed = CERT_STORE_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(store as usize));
    BOOL::from(closed)
}

pub(crate) unsafe extern "win64" fn OutputDebugStringA(s: *const c_char) {
    if !s.is_null() {
        // SAFETY: NUL-terminated C string.
        let _ = unsafe { CStr::from_ptr(s) };
    }
}

pub(crate) unsafe extern "win64" fn OutputDebugStringW(s: *const u16) {
    if !s.is_null() {
        // SAFETY: NUL-terminated UTF-16 string.
        let _ = unsafe { wide_to_string(s) };
    }
}

pub(crate) unsafe extern "win64" fn IsDebuggerPresent() -> BOOL {
    0
}

/// `DebugBreak`: a breakpoint exception where it was called, as on Windows; with no debugger the
/// title's handlers see it, then the process ends on it.
pub(crate) unsafe extern "win64" fn DebugBreak() {
    // SAFETY: raises SIGTRAP, which the native exception dispatch reports as `STATUS_BREAKPOINT`.
    unsafe { std::arch::asm!("int3", options(nomem, nostack)) };
}

pub(crate) unsafe extern "win64" fn CheckRemoteDebuggerPresent(_proc: HANDLE, out: *mut BOOL) -> BOOL {
    if !out.is_null() {
        // SAFETY: caller's writable pointer.
        unsafe { *out = 0 };
    }
    1
}

const POINTER_COOKIE: usize = 0x5A3C_96E1_74D2_B805;

pub(crate) unsafe extern "win64" fn EncodePointer(ptr: *mut c_void) -> *mut c_void {
    ((ptr as usize) ^ POINTER_COOKIE) as *mut c_void
}

pub(crate) unsafe extern "win64" fn DecodePointer(ptr: *mut c_void) -> *mut c_void {
    ((ptr as usize) ^ POINTER_COOKIE) as *mut c_void
}

/// What the title set in its environment (`SetEnvironmentVariable`, `_putenv_s`), by upper-case
/// name as Windows matches names: a value, or `None` for one it removed. It reads it before the
/// process's own, which it never writes: our threads read that environment too.
static TITLE_ENV: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(Mutex::default);

fn env_var(key: &str) -> Option<String> {
    let key = key.to_uppercase();
    let set = TITLE_ENV.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
    match set {
        Some(value) => value,
        None => host_env_var(&key),
    }
}

#[cfg(test)]
thread_local!(static TEST_HOST_ENV: std::cell::Cell<Option<&'static [(&'static str, &'static str)]>> = const { std::cell::Cell::new(None) });

fn host_env_var(key: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(vars) = TEST_HOST_ENV.get() {
        return find_env(vars.iter().map(|&(k, v)| (k.into(), v.into())), key);
    }
    find_env(std::env::vars_os(), key)
}

fn find_env(mut vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>, key: &str) -> Option<String> {
    vars.find(|(k, _)| k.to_string_lossy().to_uppercase() == key)?.1.into_string().ok()
}

/// Sets (or with `None` removes) the title's environment variable `key`; false for a name
/// Windows refuses (empty, or with `=` past its first character).
fn set_env_var(key: &str, value: Option<String>) -> bool {
    if key.is_empty() || key.chars().skip(1).any(|c| c == '=') {
        return false;
    }
    TITLE_ENV.lock().unwrap_or_else(|e| e.into_inner()).insert(key.to_uppercase(), value);
    true
}

pub(crate) unsafe extern "win64" fn SetEnvironmentVariableA(name: *const c_char, value: *const c_char) -> BOOL {
    // SAFETY: NUL-terminated C strings or null.
    let (key, value) = unsafe { (narrow_to_string(name), narrow_to_string(value)) };
    if key.is_some_and(|key| set_env_var(&key, value)) {
        return 1;
    }
    set_last_error(ERROR_INVALID_PARAMETER);
    0
}

pub(crate) unsafe extern "win64" fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> BOOL {
    // SAFETY: NUL-terminated UTF-16 strings or null.
    let (key, value) = unsafe { (wide_to_string(name), wide_to_string(value)) };
    if key.is_some_and(|key| set_env_var(&key, value)) {
        return 1;
    }
    set_last_error(ERROR_INVALID_PARAMETER);
    0
}

pub(crate) unsafe extern "win64" fn _putenv_s(name: *const c_char, value: *const c_char) -> c_int {
    // SAFETY: NUL-terminated C strings or null.
    let (key, value) = unsafe { (narrow_to_string(name), narrow_to_string(value)) };
    if let (Some(key), Some(value)) = (key, value)
        && set_env_var(&key, Some(value).filter(|v| !v.is_empty()))
    {
        return 0;
    }
    crate::crt::set_host_errno(libc::EINVAL);
    libc::EINVAL
}

/// The CRT's `getenv_s` over the title's environment: the value and its NUL into `buffer`, and
/// `*required` its size with the NUL (0 and "" for a variable that is not set); `ERANGE` with ""
/// when `count` is short, `EINVAL` for a null name or `required`.
pub(crate) unsafe extern "win64" fn getenv_s(required: *mut usize, buffer: *mut c_char, count: usize, name: *const c_char) -> c_int {
    // SAFETY: a NUL-terminated C string or null.
    let value = unsafe { narrow_to_string(name) }.and_then(|key| env_var(&key));
    // SAFETY: the caller's contract.
    unsafe { copy_env(value.map(String::into_bytes), name.is_null(), required, buffer.cast(), count) }
}

pub(crate) unsafe extern "win64" fn _wgetenv_s(required: *mut usize, buffer: *mut u16, count: usize, name: *const u16) -> c_int {
    // SAFETY: a NUL-terminated UTF-16 string or null.
    let value = unsafe { wide_to_string(name) }.and_then(|key| env_var(&key));
    let value = value.map(|v| v.encode_utf16().collect());
    // SAFETY: the caller's contract.
    unsafe { copy_env(value, name.is_null(), required, buffer, count) }
}

/// # Safety
/// `required` is null or writable; `buffer` holds `count` elements or is null.
unsafe fn copy_env<T: Copy + Default>(value: Option<Vec<T>>, no_name: bool, required: *mut usize, buffer: *mut T, count: usize) -> c_int {
    if no_name || required.is_null() || (buffer.is_null() && count != 0) {
        crate::crt::set_host_errno(libc::EINVAL);
        return libc::EINVAL;
    }
    let need = value.as_ref().map_or(0, |v| v.len() + 1);
    // SAFETY: the caller's contract.
    unsafe { *required = need };
    if count == 0 {
        return 0;
    }
    let value = value.unwrap_or_default();
    // SAFETY: `count` > 0 elements at `buffer`; `need` <= `count` before the copy.
    unsafe {
        *buffer = T::default();
        if need > count {
            return libc::ERANGE;
        }
        std::ptr::copy_nonoverlapping(value.as_ptr(), buffer, value.len());
        *buffer.add(value.len()) = T::default();
    }
    0
}

pub(crate) unsafe extern "win64" fn GetEnvironmentVariableW(
    name: *const u16,
    buf: *mut u16,
    size: u32,
) -> u32 {
    // SAFETY: NUL-terminated UTF-16 name.
    let Some(key) = (unsafe { wide_to_string(name) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let Some(val) = env_var(&key) else {
        set_last_error(ERROR_ENVVAR_NOT_FOUND);
        return 0;
    };
    let units: Vec<u16> = val.encode_utf16().collect();
    if buf.is_null() || (size as usize) < units.len() + 1 {
        return (units.len() + 1) as u32;
    }
    // SAFETY: `size >= units.len() + 1`.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), buf, units.len());
        *buf.add(units.len()) = 0;
    }
    units.len() as u32
}

pub(crate) unsafe extern "win64" fn GetEnvironmentVariableA(
    name: *const c_char,
    buf: *mut c_char,
    size: u32,
) -> u32 {
    // SAFETY: NUL-terminated C string.
    let Some(key) = (unsafe { narrow_to_string(name) }) else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    let Some(val) = env_var(&key) else {
        set_last_error(ERROR_ENVVAR_NOT_FOUND);
        return 0;
    };
    let bytes = val.as_bytes();
    if buf.is_null() || (size as usize) < bytes.len() + 1 {
        return (bytes.len() + 1) as u32;
    }
    // SAFETY: `size >= bytes.len() + 1`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    bytes.len() as u32
}

#[repr(C)]
pub struct SYSTEM_INFO {
    pub wProcessorArchitecture: u16,
    pub wReserved: u16,
    pub dwPageSize: u32,
    pub lpMinimumApplicationAddress: *mut c_void,
    pub lpMaximumApplicationAddress: *mut c_void,
    pub dwActiveProcessorMask: usize,
    pub dwNumberOfProcessors: u32,
    pub dwProcessorType: u32,
    pub dwAllocationGranularity: u32,
    pub wProcessorLevel: u16,
    pub wProcessorRevision: u16,
}

pub(crate) unsafe extern "win64" fn GetSystemInfo(out: *mut SYSTEM_INFO) {
    if out.is_null() {
        return;
    }
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let mask = if cpus >= 64 {
        usize::MAX
    } else {
        (1usize << cpus) - 1
    };
    // SAFETY: caller's writable `SYSTEM_INFO`.
    unsafe {
        *out = SYSTEM_INFO {
            wProcessorArchitecture: 9, // PROCESSOR_ARCHITECTURE_AMD64
            wReserved: 0,
            dwPageSize: 4096,
            lpMinimumApplicationAddress: 0x1_0000 as *mut c_void,
            lpMaximumApplicationAddress: 0x0000_7fff_fffe_ffffusize as *mut c_void,
            dwActiveProcessorMask: mask,
            dwNumberOfProcessors: cpus,
            dwProcessorType: 8664,
            dwAllocationGranularity: 65536,
            wProcessorLevel: 6,
            wProcessorRevision: 0,
        };
    }
}

pub(crate) unsafe extern "win64" fn SymInitialize(
    _proc: HANDLE,
    _search_path: *const c_char,
    _invade: BOOL,
) -> BOOL {
    1
}

pub(crate) unsafe extern "win64" fn SymCleanup(_proc: HANDLE) -> BOOL {
    1
}

const RRF_RT_REG_EXPAND_SZ: u32 = 0x4;
const RRF_RT_ANY: u32 = 0xffff;
const RRF_WOW64_MASK: u32 = 0x3_0000;
const RRF_NOEXPAND: u32 = 0x1000_0000;

/// No key has a value, as in the Wine path's prefix (`ERROR_FILE_NOT_FOUND`); arguments Wine's
/// kernelbase refuses before opening the key are `ERROR_INVALID_PARAMETER`.
///
/// # Safety
///
/// Nothing is dereferenced; the arguments are those of Windows' `RegGetValueW`.
pub unsafe extern "win64" fn RegGetValueW(
    _key: HANDLE,
    _sub_key: *const u16,
    _value: *const u16,
    flags: u32,
    _kind: *mut u32,
    data: *mut c_void,
    size: *mut u32,
) -> u32 {
    let expands = flags & RRF_RT_REG_EXPAND_SZ != 0 && flags & RRF_NOEXPAND == 0;
    if (!data.is_null() && size.is_null())
        || (expands && flags & RRF_RT_ANY != RRF_RT_ANY)
        || flags & RRF_WOW64_MASK == RRF_WOW64_MASK
    {
        return ERROR_INVALID_PARAMETER;
    }
    ERROR_FILE_NOT_FOUND
}

/// `GetPackagesByPackageFamily`: no package of any family is installed, as in the Wine path's
/// prefix: no names and no buffer needed. Only missing counts are refused, as in Wine's
/// kernelbase.
///
/// # Safety
///
/// `count` and `buffer_len` are each null or valid to write.
pub unsafe extern "win64" fn GetPackagesByPackageFamily(
    _family: *const u16,
    count: *mut u32,
    _names: *mut *mut u16,
    buffer_len: *mut u32,
    _buffer: *mut u16,
) -> u32 {
    if count.is_null() || buffer_len.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    // SAFETY: the caller's two counts.
    unsafe {
        *count = 0;
        *buffer_len = 0;
    }
    ERROR_SUCCESS
}

const APPMODEL_ERROR_NO_PACKAGE: u32 = 15700;

/// `GetCurrentPackageId`: the process has no package identity, as in the Wine path's prefix.
/// `msvcp140` looks it up by name to ask whether it runs packaged; natively `GetProcAddress`
/// gave it NULL. Neither count nor buffer is touched.
pub(crate) unsafe extern "win64" fn GetCurrentPackageId(_buffer_len: *mut u32, _buffer: *mut u8) -> u32 {
    APPMODEL_ERROR_NO_PACKAGE
}

pub(crate) unsafe extern "win64" fn MiniDumpWriteDump(
    _proc: HANDLE,
    _pid: u32,
    _file: HANDLE,
    _kind: u32,
    _exc: *const c_void,
    _user: *const c_void,
    _cb: *const c_void,
) -> BOOL {
    0
}


/// Whether `dll` has a function called `name` among N08's: a whole DLL only its own family
/// (`advapi32.dll` has no `socket`, `dbghelp.dll` no `malloc`), so `GetProcAddress` misses there
/// as on Windows. API sets and `kernel32`/`kernelbase`/`ntdll` are sorted by name by `owner`.
pub fn exports(dll: &str, name: &str) -> bool {
    let has = |prefixes: &[&str]| prefixes.iter().any(|p| name.starts_with(p));
    match dll.to_ascii_lowercase().as_str() {
        "ws2_32.dll" => crate::winsock::resolve(dll, name).is_some(),
        "winhttp.dll" => has(&["WinHttp"]),
        "crypt32.dll" => has(&["Cert", "Crypt"]),
        "bcrypt.dll" => has(&["BCrypt"]),
        "advapi32.dll" => has(&["Event", "Reg"]),
        "dbghelp.dll" => has(&["Sym", "MiniDump"]),
        "iphlpapi.dll" => name == "GetAdaptersAddresses",
        "vulkan-1.dll" => has(&["vk"]),
        _ => true,
    }
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    if let Some(address) = crate::winsock::resolve(dll, name) {
        return Some(address);
    }
    if name.starts_with('#') {
        return None;
    }
    let addr = match name {
        "MultiByteToWideChar" => MultiByteToWideChar as *const () as usize,
        "WideCharToMultiByte" => WideCharToMultiByte as *const () as usize,
        "CompareStringOrdinal" => CompareStringOrdinal as *const () as usize,
        "CompareStringEx" => CompareStringEx as *const () as usize,
        "GetUserDefaultLocaleName" => GetUserDefaultLocaleName as *const () as usize,
        "GetUserDefaultGeoName" => GetUserDefaultGeoName as *const () as usize,
        "GetSystemDefaultLocaleName" => GetSystemDefaultLocaleName as *const () as usize,
        "IsValidLocaleName" => IsValidLocaleName as *const () as usize,
        "LocaleNameToLCID" => LocaleNameToLCID as *const () as usize,
        "GetACP" => GetACP as *const () as usize,
        "GetOEMCP" => GetOEMCP as *const () as usize,
        "lstrlenW" => lstrlenW as *const () as usize,
        "lstrlenA" => lstrlenA as *const () as usize,
        "lstrcpynW" => lstrcpynW as *const () as usize,
        "lstrcpynA" => lstrcpynA as *const () as usize,
        "lstrcmpW" => lstrcmpW as *const () as usize,
        "FormatMessageA" => FormatMessageA as *const () as usize,
        "FormatMessageW" => FormatMessageW as *const () as usize,
        "GetCPInfo" => GetCPInfo as *const () as usize,
        "LCMapStringEx" => LCMapStringEx as *const () as usize,
        "GetLocaleInfoEx" => GetLocaleInfoEx as *const () as usize,
        "GetStringTypeW" => GetStringTypeW as *const () as usize,
        "BCryptGenRandom" => BCryptGenRandom as *const () as usize,
        "BCryptOpenAlgorithmProvider" => BCryptOpenAlgorithmProvider as *const () as usize,
        "BCryptCloseAlgorithmProvider" => BCryptCloseAlgorithmProvider as *const () as usize,
        "BCryptGetProperty" => BCryptGetProperty as *const () as usize,
        "BCryptCreateHash" => BCryptCreateHash as *const () as usize,
        "BCryptHashData" => BCryptHashData as *const () as usize,
        "BCryptFinishHash" => BCryptFinishHash as *const () as usize,
        "BCryptDestroyHash" => BCryptDestroyHash as *const () as usize,
        "CoInitialize" => CoInitialize as *const () as usize,
        "CoInitializeEx" => CoInitializeEx as *const () as usize,
        "CoUninitialize" => CoUninitialize as *const () as usize,
        "RoInitialize" => RoInitialize as *const () as usize,
        "RoUninitialize" => RoUninitialize as *const () as usize,
        "CoCreateGuid" => CoCreateGuid as *const () as usize,
        "StringFromGUID2" => StringFromGUID2 as *const () as usize,
        "CoTaskMemAlloc" => CoTaskMemAlloc as *const () as usize,
        "CoTaskMemRealloc" => CoTaskMemRealloc as *const () as usize,
        "CoTaskMemFree" => CoTaskMemFree as *const () as usize,
        "PropVariantClear" => PropVariantClear as *const () as usize,
        "EventRegister" => EventRegister as *const () as usize,
        "EventUnregister" => EventUnregister as *const () as usize,
        "EventWrite" => EventWrite as *const () as usize,
        "EventWriteTransfer" => EventWriteTransfer as *const () as usize,
        "EventEnabled" => EventEnabled as *const () as usize,
        "EventProviderEnabled" => EventProviderEnabled as *const () as usize,
        "EventSetInformation" => EventSetInformation as *const () as usize,
        "GetAdaptersAddresses" => GetAdaptersAddresses as *const () as usize,
        "WinHttpOpen" => WinHttpOpen as *const () as usize,
        "WinHttpConnect" => WinHttpConnect as *const () as usize,
        "WinHttpOpenRequest" => WinHttpOpenRequest as *const () as usize,
        "WinHttpSendRequest" => WinHttpSendRequest as *const () as usize,
        "WinHttpReceiveResponse" => WinHttpReceiveResponse as *const () as usize,
        "WinHttpReadData" => WinHttpReadData as *const () as usize,
        "WinHttpWriteData" => WinHttpWriteData as *const () as usize,
        "WinHttpQueryDataAvailable" => WinHttpQueryDataAvailable as *const () as usize,
        "WinHttpQueryHeaders" => WinHttpQueryHeaders as *const () as usize,
        "WinHttpQueryOption" => WinHttpQueryOption as *const () as usize,
        "WinHttpSetOption" => WinHttpSetOption as *const () as usize,
        "WinHttpSetTimeouts" => WinHttpSetTimeouts as *const () as usize,
        "WinHttpAddRequestHeaders" => WinHttpAddRequestHeaders as *const () as usize,
        "WinHttpCloseHandle" => WinHttpCloseHandle as *const () as usize,
        "WinHttpSetStatusCallback" => WinHttpSetStatusCallback as *const () as usize,
        "WinHttpCrackUrl" => WinHttpCrackUrl as *const () as usize,
        "WinHttpWebSocketCompleteUpgrade" => WinHttpWebSocketCompleteUpgrade as *const () as usize,
        "WinHttpWebSocketSend" => WinHttpWebSocketSend as *const () as usize,
        "WinHttpWebSocketReceive" => WinHttpWebSocketReceive as *const () as usize,
        "WinHttpWebSocketShutdown" => WinHttpWebSocketShutdown as *const () as usize,
        "WinHttpWebSocketClose" => WinHttpWebSocketClose as *const () as usize,
        "WinHttpWebSocketQueryCloseStatus" => {
            WinHttpWebSocketQueryCloseStatus as *const () as usize
        }
        "CertOpenSystemStoreW" => CertOpenSystemStoreW as *const () as usize,
        "CertFindChainInStore" => CertFindChainInStore as *const () as usize,
        "CertFreeCertificateChain" => CertFreeCertificateChain as *const () as usize,
        "CertCloseStore" => CertCloseStore as *const () as usize,
        "OutputDebugStringA" => OutputDebugStringA as *const () as usize,
        "OutputDebugStringW" => OutputDebugStringW as *const () as usize,
        "IsDebuggerPresent" => IsDebuggerPresent as *const () as usize,
        "DebugBreak" => DebugBreak as *const () as usize,
        "CheckRemoteDebuggerPresent" => CheckRemoteDebuggerPresent as *const () as usize,
        "EncodePointer" => EncodePointer as *const () as usize,
        "DecodePointer" => DecodePointer as *const () as usize,
        "GetEnvironmentVariableW" => GetEnvironmentVariableW as *const () as usize,
        "GetEnvironmentVariableA" => GetEnvironmentVariableA as *const () as usize,
        "SetEnvironmentVariableA" => SetEnvironmentVariableA as *const () as usize,
        "SetEnvironmentVariableW" => SetEnvironmentVariableW as *const () as usize,
        "_putenv_s" => _putenv_s as *const () as usize,
        "getenv_s" => getenv_s as *const () as usize,
        "_wgetenv_s" => _wgetenv_s as *const () as usize,
        "GetSystemInfo" => GetSystemInfo as *const () as usize,
        "SymInitialize" => SymInitialize as *const () as usize,
        "SymCleanup" => SymCleanup as *const () as usize,
        "MiniDumpWriteDump" => MiniDumpWriteDump as *const () as usize,
        "RegGetValueW" => RegGetValueW as *const () as usize,
        "GetPackagesByPackageFamily" => GetPackagesByPackageFamily as *const () as usize,
        "GetCurrentPackageId" => GetCurrentPackageId as *const () as usize,
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ptr::null;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn utf8_utf16_and_ordinal_compare_round_trip() {
        unsafe {
            let src = c"PengVIn-N08";
            let needed = MultiByteToWideChar(CP_UTF8, 0, src.as_ptr(), -1, null_mut(), 0);
            assert_eq!(needed, 12);
            let mut wide = vec![0u16; needed as usize];
            assert_eq!(
                MultiByteToWideChar(CP_UTF8, 0, src.as_ptr(), -1, wide.as_mut_ptr(), needed),
                12
            );
            assert_eq!(
                CompareStringOrdinal(wide.as_ptr(), -1, w("pengvin-n08").as_ptr(), -1, 1),
                CSTR_EQUAL
            );
            assert_ne!(
                CompareStringOrdinal(wide.as_ptr(), -1, w("pengvin-n08").as_ptr(), -1, 0),
                CSTR_EQUAL
            );

            let nb = WideCharToMultiByte(
                CP_UTF8,
                0,
                wide.as_ptr(),
                -1,
                null_mut(),
                0,
                null(),
                null_mut(),
            );
            let mut back = vec![0 as c_char; nb as usize];
            assert_eq!(
                WideCharToMultiByte(
                    CP_UTF8,
                    0,
                    wide.as_ptr(),
                    -1,
                    back.as_mut_ptr(),
                    nb,
                    null(),
                    null_mut()
                ),
                12
            );
            assert_eq!(CStr::from_ptr(back.as_ptr()), src);
        }
    }

    #[test]
    fn bcrypt_gen_random_fills_the_card_driver_s_watched_pages() {
        use crate::winmem::tests::{DriverPages, serial};
        const PAGE: usize = pengvin_linux::mem::PAGE;
        let _serial = serial();
        let pages = DriverPages::new();
        let at = (pages.at + 2 * PAGE + 16) as *mut u8;
        // SAFETY: 32 bytes of a committed read-write page of the test.
        let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), at, 32, 0) };
        assert_eq!(status, STATUS_SUCCESS);
        assert_eq!(pages.listed(), [2 * PAGE]);
    }
}
