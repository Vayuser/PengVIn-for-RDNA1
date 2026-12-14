//! As Wine lays it out: `GetFileVersionInfoSizeA` asks for twice the resource and 4 bytes, the
//! resource is copied to the front with `FE2X` after it, and `VerQueryValueA` converts a text
//! value into the second half (at the resource's length, 4 and the value's own offset).
#![allow(non_snake_case)]

use std::ffi::{c_char, c_void};
use std::io::Read;

use crate::thread::set_last_error;

const RT_VERSION: u32 = 16;
const VS_VERSION_INFO: u32 = 1;
const ERROR_BAD_EXE_FORMAT: u32 = 193;
const ERROR_RESOURCE_TYPE_NOT_FOUND: u32 = 1813;
const ERROR_INVALID_PARAMETER: u32 = 87;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn resources(file: &[u8]) -> Option<(&[u8], u32)> {
    let pe = u32_at(file, 0x3c)? as usize;
    if file.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let sections = u16_at(file, pe + 6)? as usize;
    let optional = pe + 24;
    let directories = match u16_at(file, optional)? {
        0x20b => optional + 112,
        0x10b => optional + 96,
        _ => return None,
    };
    let rva = u32_at(file, directories + 2 * 8)?;
    let table = optional + u16_at(file, pe + 20)? as usize;
    (0..sections).find_map(|i| {
        let s = table + i * 40;
        let (va, raw_size, raw) = (u32_at(file, s + 12)?, u32_at(file, s + 16)?, u32_at(file, s + 20)?);
        let into = rva.checked_sub(va).filter(|&d| d < raw_size)?;
        let start = (raw + into) as usize;
        Some((file.get(start..(raw + raw_size) as usize)?, rva))
    })
}

pub fn resource(file: &[u8]) -> Result<&[u8], u32> {
    let (section, base) = resources(file).ok_or(ERROR_BAD_EXE_FORMAT)?;
    let entry = |dir: usize, id: Option<u32>| {
        let count = u16_at(section, dir + 12)? as usize + u16_at(section, dir + 14)? as usize;
        (0..count).find_map(|i| {
            let e = dir + 16 + i * 8;
            let name = u32_at(section, e)?;
            id.is_none_or(|id| name == id).then(|| u32_at(section, e + 4))?
        })
    };
    let subdirectory = |at: Option<u32>| at.filter(|a| a & 0x8000_0000 != 0).map(|a| (a & 0x7fff_ffff) as usize);
    let types = subdirectory(entry(0, Some(RT_VERSION))).ok_or(ERROR_RESOURCE_TYPE_NOT_FOUND)?;
    let names = subdirectory(entry(types, Some(VS_VERSION_INFO))).ok_or(ERROR_RESOURCE_TYPE_NOT_FOUND)?;
    let data = entry(names, None).filter(|a| a & 0x8000_0000 == 0).ok_or(ERROR_RESOURCE_TYPE_NOT_FOUND)? as usize;
    let (rva, size) = (u32_at(section, data).ok_or(ERROR_BAD_EXE_FORMAT)?, u32_at(section, data + 4).ok_or(ERROR_BAD_EXE_FORMAT)?);
    let start = rva.checked_sub(base).ok_or(ERROR_BAD_EXE_FORMAT)? as usize;
    section.get(start..start + size as usize).ok_or(ERROR_BAD_EXE_FORMAT)
}

struct Node {
    key: Vec<u16>,
    value: usize,
    len: usize,
    text: bool,
    children: std::ops::Range<usize>,
}

fn node(block: &[u8], at: usize) -> Option<Node> {
    let (length, len, kind) = (u16_at(block, at)? as usize, u16_at(block, at + 2)? as usize, u16_at(block, at + 4)?);
    let end = at + length;
    let mut key = Vec::new();
    let mut p = at + 6;
    while let Some(c) = u16_at(block, p).filter(|&c| c != 0) {
        key.push(c);
        p += 2;
    }
    let value = (p + 2).next_multiple_of(4);
    let bytes = if kind == 1 { len * 2 } else { len };
    let children = (value + bytes).next_multiple_of(4)..end;
    (end <= block.len() && length >= 6).then_some(Node { key, value, len, text: kind == 1, children })
}

fn query(block: &[u8], path: &str) -> Option<Node> {
    let mut found = node(block, 0)?;
    for part in path.split('\\').filter(|p| !p.is_empty()) {
        let want: Vec<u16> = part.to_uppercase().encode_utf16().collect();
        let mut at = found.children.start;
        found = loop {
            let child = node(block, at).filter(|_| at < found.children.end)?;
            if String::from_utf16_lossy(&child.key).to_uppercase().encode_utf16().eq(want.iter().copied()) {
                break child;
            }
            at = child.children.end.next_multiple_of(4);
        };
    }
    Some(found)
}

pub fn file_version(file: &[u8]) -> Option<String> {
    let block = resource(file).ok()?;
    let root = query(block, "\\").filter(|n| n.len >= 52 && u32_at(block, n.value) == Some(0xfeef_04bd))?;
    let (ms, ls) = (u32_at(block, root.value + 8)?, u32_at(block, root.value + 12)?);
    Some(format!("{}.{}.{}.{}", ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff))
}

/// # Safety
/// `name` is null or a NUL-terminated string.
unsafe fn read(name: *const c_char) -> Result<Vec<u8>, u32> {
    // SAFETY: the caller's contract.
    let name = unsafe { crate::fs::narrow_to_string(name) }.ok_or(ERROR_INVALID_PARAMETER)?;
    let mut file = crate::fs::open_std_file_read(&name)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| crate::fs::io_error_to_win32(&e))?;
    Ok(bytes)
}

/// # Safety
/// `file` is null or a NUL-terminated string; `handle` is null or writable.
pub unsafe extern "win64" fn GetFileVersionInfoSizeA(file: *const c_char, handle: *mut u32) -> u32 {
    if !handle.is_null() {
        // SAFETY: the caller's contract.
        unsafe { *handle = 0 };
    }
    // SAFETY: the caller's contract.
    match unsafe { read(file) }.and_then(|bytes| resource(&bytes).map(|r| r.len())) {
        Ok(len) => (len * 2 + 4) as u32,
        Err(code) => {
            set_last_error(code);
            0
        }
    }
}

/// # Safety
/// As [`GetFileVersionInfoSizeA`]; `data` holds `len` bytes.
pub unsafe extern "win64" fn GetFileVersionInfoA(file: *const c_char, _handle: u32, len: u32, data: *mut c_void) -> i32 {
    if data.is_null() {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: the caller's contract.
    let bytes = match unsafe { read(file) } {
        Ok(bytes) => bytes,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    let block = match resource(&bytes) {
        Ok(block) => block,
        Err(code) => {
            set_last_error(code);
            return 0;
        }
    };
    let len = len as usize;
    let copied = block.len().min(len);
    // SAFETY: `data` holds `len` bytes, and `copied + 4 <= len` for the signature.
    unsafe {
        std::ptr::copy_nonoverlapping(block.as_ptr(), data.cast::<u8>(), copied);
        if copied + 4 <= len {
            std::ptr::copy_nonoverlapping(b"FE2X".as_ptr(), data.cast::<u8>().add(copied), 4);
        }
    }
    1
}

/// # Safety
/// `block` is what [`GetFileVersionInfoA`] filled, as large as [`GetFileVersionInfoSizeA`] said;
/// `sub` is null or a NUL-terminated string; `buffer` and `len` are null or writable.
pub unsafe extern "win64" fn VerQueryValueA(block: *const c_void, sub: *const c_char, buffer: *mut *mut c_void, len: *mut u32) -> i32 {
    if block.is_null() {
        return 0;
    }
    // SAFETY: the caller's contract: the block's first field is its length.
    let block = unsafe { std::slice::from_raw_parts(block.cast::<u8>(), usize::from(block.cast::<u16>().read_unaligned())) };
    // SAFETY: the caller's contract.
    let path = unsafe { crate::fs::narrow_to_string(sub) }.unwrap_or_default();
    let Some(found) = query(block, &path) else {
        return 0;
    };
    let (mut at, mut units) = (block.as_ptr().wrapping_add(found.value).cast_mut(), found.len as u32);
    if found.text {
        // SAFETY: the caller's contract: the second half of the block is there for this.
        unsafe {
            let ansi = at.add(block.len() + 4);
            let room = (block.len() - found.value) as i32;
            units = crate::stubs::WideCharToMultiByte(crate::stubs::CP_ACP, 0, at.cast(), -1, ansi.cast(), room, std::ptr::null(), std::ptr::null_mut()) as u32;
            at = ansi;
        }
    }
    // SAFETY: the caller's contract.
    unsafe {
        if !buffer.is_null() {
            *buffer = at.cast();
        }
        if !len.is_null() {
            *len = units;
        }
    }
    1
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    Some(match name {
        "GetFileVersionInfoSizeA" => GetFileVersionInfoSizeA as *const () as usize,
        "GetFileVersionInfoA" => GetFileVersionInfoA as *const () as usize,
        "VerQueryValueA" => VerQueryValueA as *const () as usize,
        _ => return None,
    })
}
