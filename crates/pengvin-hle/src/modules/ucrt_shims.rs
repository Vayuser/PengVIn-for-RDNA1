//! Small UCRT shims that Microsoft-built HelixSR's Vulkan upscaler imports directly.

#![allow(non_snake_case)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null_mut;

use crate::{HleModule, hle_export};

const MB_INCOMPLETE: usize = usize::MAX - 1;
const WIDE_BUF: usize = 64;

fn set_ilseq() {
    pengvin_win32::crt::set_host_errno(libc::EILSEQ);
}

unsafe fn text(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::from("(null)");
    }
    // SAFETY: the caller passes a NUL-terminated C string, or null (checked above).
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

pub(crate) unsafe extern "win64" fn memchr(ptr: *const c_void, value: c_int, count: usize) -> *const c_void {
    // SAFETY: the caller passes a readable range of `count` bytes (the C contract).
    unsafe { libc::memchr(ptr, value, count) as *const c_void }
}

pub(crate) unsafe extern "win64" fn getenv(name: *const c_char) -> *const c_char {
    if name.is_null() {
        return std::ptr::null();
    }
    // SAFETY: `name` is a NUL-terminated C string; libc reads the process environment.
    unsafe { libc::getenv(name) as *const c_char }
}

pub(crate) unsafe extern "win64" fn _assert(message: *const c_char, file: *const c_char, line: u32) {
    // SAFETY: `_assert`'s C arguments are NUL-terminated strings, or null.
    let message = unsafe { text(message) };
    // SAFETY: as above.
    let file = unsafe { text(file) };
    tracing::error!(message = %message, file = %file, line, "CRT assertion failed");
    eprintln!("Assertion failed: {message} ({file}:{line})");
    super::kernel::abort()
}

unsafe fn is_space(u: u16) -> bool {
    matches!(u, 0x09..=0x0d | 0x20)
}

unsafe fn is_digit(u: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&u)
}

unsafe fn unit_at(s: *const u16, at: usize) -> Option<u16> {
    // SAFETY: `s` is a NUL-terminated UTF-16 string and the scan stops at its first NUL.
    let unit = unsafe { *s.add(at) };
    (unit != 0).then_some(unit)
}

/// Units from `start` making one ASCII floating literal prefix, or `None` when no digits appear.
unsafe fn scan_float(s: *const u16, start: usize) -> Option<usize> {
    let mut at = start;
    // SAFETY: all reads go through `unit_at`, which stops at the terminator.
    if matches!(unsafe { unit_at(s, at) }, Some(0x2b | 0x2d)) {
        at += 1;
    }
    let mut digits = false;
    while let Some(u) = unsafe { unit_at(s, at) } {
        if !unsafe { is_digit(u) } {
            break;
        }
        digits = true;
        at += 1;
    }
    if matches!(unsafe { unit_at(s, at) }, Some(0x2e)) {
        at += 1;
        while let Some(u) = unsafe { unit_at(s, at) } {
            if !unsafe { is_digit(u) } {
                break;
            }
            digits = true;
            at += 1;
        }
    }
    if !digits {
        return None;
    }
    if matches!(unsafe { unit_at(s, at) }, Some(0x45 | 0x65)) {
        let mut end = at + 1;
        if matches!(unsafe { unit_at(s, end) }, Some(0x2b | 0x2d)) {
            end += 1;
        }
        let exp_start = end;
        while let Some(u) = unsafe { unit_at(s, end) } {
            if !unsafe { is_digit(u) } {
                break;
            }
            end += 1;
        }
        if end > exp_start {
            at = end;
        }
    }
    Some(at - start)
}

pub(crate) unsafe extern "win64" fn wcstod(nptr: *const u16, endptr: *mut *mut u16) -> f64 {
    let no_conversion = |endptr: *mut *mut u16| {
        if !endptr.is_null() {
            // SAFETY: the caller supplied a writable endptr.
            unsafe { *endptr = nptr as *mut u16 };
        }
        0.0
    };
    if nptr.is_null() {
        return no_conversion(endptr);
    }
    let mut at = 0;
    while let Some(u) = unsafe { unit_at(nptr, at) } {
        if !unsafe { is_space(u) } {
            break;
        }
        at += 1;
    }
    let Some(number) = (unsafe { scan_float(nptr, at) }) else {
        return no_conversion(endptr);
    };
    let consumed = at + number;
    let mut buf = [0u8; WIDE_BUF];
    let copy = consumed.min(WIDE_BUF - 1);
    for (slot, offset) in buf.iter_mut().zip(0..copy) {
        // SAFETY: all consumed units are ASCII space, sign, digit, dot or exponent letters.
        *slot = unsafe { *nptr.add(offset) } as u8;
    }
    let mut end = null_mut();
    // SAFETY: `buf` is NUL-terminated and fits in a C string.
    let value = unsafe { libc::strtod(buf.as_ptr().cast::<c_char>(), &mut end) };
    if !endptr.is_null() {
        // SAFETY: the caller supplied a writable endptr; `consumed` is within the NUL-terminated string.
        unsafe {
            *endptr = nptr.add(consumed).cast_mut();
        }
    }
    value
}

pub(crate) unsafe extern "win64" fn mbrtowc(
    pwc: *mut u16,
    s: *const c_char,
    n: usize,
    _ps: *mut c_void,
) -> usize {
    if s.is_null() {
        if !pwc.is_null() {
            // SAFETY: the caller supplied a writable wchar_t slot.
            unsafe { *pwc = 0 };
        }
        return 0;
    }
    if n == 0 {
        return MB_INCOMPLETE;
    }
    // SAFETY: `s` points to at least `n` readable bytes (the C contract).
    let bytes = s.cast::<u8>();
    // SAFETY: n > 0, so the first byte is readable.
    let first = unsafe { *bytes };
    if first == 0 {
        if !pwc.is_null() {
            // SAFETY: the caller supplied a writable wchar_t slot.
            unsafe { *pwc = 0 };
        }
        return 0;
    }
    if first < 0x80 {
        if !pwc.is_null() {
            // SAFETY: the caller supplied a writable wchar_t slot.
            unsafe { *pwc = u16::from(first) };
        }
        return 1;
    }
    let (need, mut code, minimum) = match first {
        0xc2..=0xdf => (2usize, u32::from(first & 0x1f), 0x80u32),
        0xe0..=0xef => (3, u32::from(first & 0x0f), 0x800),
        0xf0..=0xf4 => (4, u32::from(first & 0x07), 0x1_0000),
        _ => {
            set_ilseq();
            return usize::MAX;
        }
    };
    let mut at = 1;
    while at < need {
        if at >= n {
            return MB_INCOMPLETE;
        }
        // SAFETY: `at < n` and `s` has `n` readable bytes.
        let byte = unsafe { *bytes.add(at) };
        if byte & 0xc0 != 0x80 {
            set_ilseq();
            return usize::MAX;
        }
        code = (code << 6) | u32::from(byte & 0x3f);
        at += 1;
    }
    if code < minimum || code > 0x10_ffff || (0xd800..=0xdfff).contains(&code) || code > 0xffff {
        set_ilseq();
        return usize::MAX;
    }
    if !pwc.is_null() {
        // SAFETY: the caller supplied a writable wchar_t slot; Windows wchar_t is 16 bits.
        unsafe { *pwc = code as u16 };
    }
    need
}

pub(crate) unsafe extern "win64" fn wcrtomb(s: *mut c_char, wc: u16, _ps: *mut c_void) -> usize {
    if s.is_null() {
        return 1;
    }
    // SAFETY: `s` points to a buffer large enough for one UTF-8 sequence (the C contract).
    let out = s.cast::<u8>();
    if wc == 0 {
        // SAFETY: the buffer is writable.
        unsafe { *out = 0 };
        return 1;
    }
    if wc < 0x80 {
        // SAFETY: the buffer is writable.
        unsafe { *out = wc as u8 };
        return 1;
    }
    if (0xd800..=0xdfff).contains(&wc) {
        set_ilseq();
        return usize::MAX;
    }
    let code = u32::from(wc);
    if code < 0x800 {
        // SAFETY: the buffer is writable; two bytes fit.
        unsafe {
            *out = 0xc0 | (code >> 6) as u8;
            *out.add(1) = 0x80 | (code & 0x3f) as u8;
        }
        return 2;
    }
    // SAFETY: the buffer is writable; three bytes fit.
    unsafe {
        *out = 0xe0 | (code >> 12) as u8;
        *out.add(1) = 0x80 | ((code >> 6) & 0x3f) as u8;
        *out.add(2) = 0x80 | (code & 0x3f) as u8;
    }
    3
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "ucrt-shims",
        dlls: &[
            "api-ms-win-crt-private-*",
            "api-ms-win-crt-environment-*",
            "api-ms-win-crt-runtime-*",
            "api-ms-win-crt-convert-*",
        ],
        exports: vec![
            hle_export!(memchr),
            hle_export!(getenv),
            hle_export!(_assert),
            hle_export!(wcstod),
            hle_export!(mbrtowc),
            hle_export!(wcrtomb),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn memchr_finds_the_first_match() {
        let hay = b"hello world";
        // SAFETY: valid ranges for the lengths passed.
        let hit = unsafe { memchr(hay.as_ptr().cast(), c_int::from(b'l'), hay.len()) };
        // SAFETY: index 2 is inside `hay`.
        let expected = unsafe { hay.as_ptr().add(2) };
        assert_eq!(hit, expected.cast());
        // SAFETY: as above.
        assert!(unsafe { memchr(hay.as_ptr().cast(), c_int::from(b'z'), hay.len()) }.is_null());
        // SAFETY: zero bytes are searched.
        assert!(unsafe { memchr(hay.as_ptr().cast(), c_int::from(b'h'), 0) }.is_null());
    }

    #[test]
    fn getenv_returns_the_process_environment() {
        let path = std::env::var_os("PATH").expect("PATH is set");
        // SAFETY: c"PATH" is NUL-terminated.
        let got = unsafe { getenv(c"PATH".as_ptr()) };
        assert!(!got.is_null());
        // SAFETY: getenv returned a NUL-terminated value.
        let got = unsafe { CStr::from_ptr(got) };
        assert_eq!(got.to_bytes(), path.as_encoded_bytes());
        // SAFETY: null is handled without dereferencing.
        assert!(unsafe { getenv(std::ptr::null()) }.is_null());
    }

    #[test]
    fn wcstod_parses_ascii_and_advances_endptr_in_utf16_units() {
        let input = wide("  -12.5e2xyz");
        let mut end = null_mut();
        // SAFETY: `input` is NUL-terminated and `end` is writable.
        let value = unsafe { wcstod(input.as_ptr(), &mut end) };
        assert!((value + 1250.0).abs() < 1e-12, "{value}");
        // SAFETY: end points into `input`.
        assert_eq!(unsafe { end.offset_from(input.as_ptr()) }, 9);
        // SAFETY: end points at the 'x' inside `input`.
        assert_eq!(unsafe { *end }, u16::from(b'x'));

        for (text, consumed, value) in [
            (".5abc", 2, 0.5),
            ("1.e2z", 4, 100.0),
            ("1e+z", 1, 1.0),
            ("+3.", 3, 3.0),
            ("  \t7 ", 4, 7.0),
        ] {
            let input = wide(text);
            let mut end = null_mut();
            // SAFETY: as above.
            let got = unsafe { wcstod(input.as_ptr(), &mut end) };
            assert!((got - value).abs() < 1e-12, "{text}: {got}");
            // SAFETY: end points into `input`.
            assert_eq!(unsafe { end.offset_from(input.as_ptr()) }, consumed, "{text}");
        }

        let bad = wide("abc");
        let mut end = null_mut();
        // SAFETY: as above.
        let value = unsafe { wcstod(bad.as_ptr(), &mut end) };
        assert_eq!(value, 0.0);
        assert_eq!(end, bad.as_ptr().cast_mut());
        let plus = wide("+");
        // SAFETY: null endptr is allowed.
        assert_eq!(unsafe { wcstod(plus.as_ptr(), null_mut()) }, 0.0);
        // SAFETY: null input is handled.
        assert_eq!(unsafe { wcstod(std::ptr::null(), null_mut()) }, 0.0);
    }

    #[test]
    fn mbrtowc_decodes_utf8_into_utf16_units() {
        let ascii = b"A";
        let mut wc = 0xffff;
        // SAFETY: valid input buffer and writable output slot.
        assert_eq!(unsafe { mbrtowc(&mut wc, ascii.as_ptr().cast(), ascii.len(), null_mut()) }, 1);
        assert_eq!(wc, u16::from(b'A'));

        let euro = "€".as_bytes();
        wc = 0;
        // SAFETY: valid input buffer and writable output slot.
        assert_eq!(unsafe { mbrtowc(&mut wc, euro.as_ptr().cast(), euro.len(), null_mut()) }, 3);
        assert_eq!(wc, 0x20ac);

        let han = "中".as_bytes();
        wc = 0;
        // SAFETY: valid input buffer and writable output slot.
        assert_eq!(unsafe { mbrtowc(&mut wc, han.as_ptr().cast(), han.len(), null_mut()) }, 3);
        assert_eq!(wc, 0x4e2d);

        let partial = [0xe2u8, 0x82];
        wc = 0xaaaa;
        // SAFETY: `partial` holds two readable bytes.
        assert_eq!(unsafe { mbrtowc(&mut wc, partial.as_ptr().cast(), partial.len(), null_mut()) }, MB_INCOMPLETE);
        assert_eq!(wc, 0xaaaa, "an incomplete sequence leaves *pwc alone");
        // SAFETY: zero bytes are readable but no character can complete.
        assert_eq!(unsafe { mbrtowc(&mut wc, partial.as_ptr().cast(), 0, null_mut()) }, MB_INCOMPLETE);
        let invalid = [0xffu8];
        // SAFETY: `invalid` holds one readable byte.
        assert_eq!(unsafe { mbrtowc(&mut wc, invalid.as_ptr().cast(), invalid.len(), null_mut()) }, usize::MAX);
        let supplementary = "😀".as_bytes();
        // SAFETY: valid buffer; a UTF-16 wchar_t cannot hold a non-BMP scalar.
        assert_eq!(unsafe { mbrtowc(&mut wc, supplementary.as_ptr().cast(), supplementary.len(), null_mut()) }, usize::MAX);

        // Null pwc only checks the input; empty input and null s terminate with zero.
        // SAFETY: valid buffers.
        assert_eq!(unsafe { mbrtowc(null_mut(), euro.as_ptr().cast(), euro.len(), null_mut()) }, 3);
        // SAFETY: a NUL byte is readable.
        assert_eq!(unsafe { mbrtowc(&mut wc, b"\0".as_ptr().cast(), 1, null_mut()) }, 0);
        assert_eq!(wc, 0);
        wc = 0xaaaa;
        // SAFETY: null s is equivalent to an empty string.
        assert_eq!(unsafe { mbrtowc(&mut wc, std::ptr::null(), 0, null_mut()) }, 0);
        assert_eq!(wc, 0);
    }

    #[test]
    fn wcrtomb_encodes_ascii_and_bmp_as_utf8() {
        let mut out = [0u8; 4];
        // SAFETY: `out` is writable and large enough for one UTF-8 sequence.
        assert_eq!(unsafe { wcrtomb(out.as_mut_ptr().cast(), u16::from(b'A'), null_mut()) }, 1);
        assert_eq!(&out[..1], b"A");
        // SAFETY: as above.
        assert_eq!(unsafe { wcrtomb(out.as_mut_ptr().cast(), 0, null_mut()) }, 1);
        assert_eq!(out[0], 0);
        // SAFETY: as above.
        assert_eq!(unsafe { wcrtomb(out.as_mut_ptr().cast(), 0x00e9, null_mut()) }, 2);
        assert_eq!(&out[..2], "é".as_bytes());
        // SAFETY: as above.
        assert_eq!(unsafe { wcrtomb(out.as_mut_ptr().cast(), 0x20ac, null_mut()) }, 3);
        assert_eq!(&out[..3], "€".as_bytes());
        // SAFETY: as above.
        assert_eq!(unsafe { wcrtomb(out.as_mut_ptr().cast(), 0x4e2d, null_mut()) }, 3);
        assert_eq!(&out[..3], "中".as_bytes());
        // SAFETY: null s is allowed.
        assert_eq!(unsafe { wcrtomb(null_mut(), 0x20ac, null_mut()) }, 1);
        out.fill(0xaa);
        // SAFETY: a lone surrogate is not a valid scalar and must not write.
        assert_eq!(unsafe { wcrtomb(out.as_mut_ptr().cast(), 0xd800, null_mut()) }, usize::MAX);
        assert_eq!(out, [0xaa; 4]);
    }

    #[test]
    fn six_exports_are_registered() {
        for (dll, name, address) in [
            ("api-ms-win-crt-private-l1-1-0.dll", "memchr", memchr as *const () as usize),
            ("api-ms-win-crt-environment-l1-1-0.dll", "getenv", getenv as *const () as usize),
            ("api-ms-win-crt-runtime-l1-1-0.dll", "_assert", _assert as *const () as usize),
            ("api-ms-win-crt-convert-l1-1-0.dll", "wcstod", wcstod as *const () as usize),
            ("api-ms-win-crt-convert-l1-1-0.dll", "mbrtowc", mbrtowc as *const () as usize),
            ("api-ms-win-crt-convert-l1-1-0.dll", "wcrtomb", wcrtomb as *const () as usize),
        ] {
            assert_eq!(crate::registry::lookup(dll, name), Some(address), "{dll}!{name}");
        }
        assert_eq!(module().exports.len(), 6);
    }
}
