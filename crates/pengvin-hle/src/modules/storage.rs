#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::io;
use std::path::{Path, PathBuf};

use super::xasync::{self, AsyncBlock, E_ABORT};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, NOT_SUPPORTED, Object, S_OK, add_ref, missing, put,
    put_string,
};
use crate::runtime;

pub(crate) const PROVIDER: Guid = Guid::new(
    0xf4fa_f4d4,
    0x2d04,
    0x4fce,
    [0xb3, 0xe0, 0x47, 0x4a, 0x71, 0x3a, 0x3e, 0x84],
);
pub(crate) const IID: Guid = Guid::new(
    0xd294_11df,
    0x0794,
    0x4553,
    [0x8b, 0x27, 0x95, 0xfc, 0x02, 0xd0, 0xf7, 0x5d],
);

/// The title (2026) calls 0x20 (path) and 0x28 (space) with the same arguments.
pub(crate) const IID_2026: Guid = Guid::new(
    0x41a4_e10c,
    0x5a7e,
    0x41d9,
    [0x8c, 0x37, 0x37, 0xbd, 0xe6, 0x2a, 0x07, 0xd6],
);

pub(crate) static OBJECT: Object = Object::new("persistent local storage", &VTABLE);
pub(crate) const INTERFACES: &[Interface] =
    &[(PROVIDER, IID, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;

type This = *const Object;

fn folder() -> Option<String> {
    let storage = runtime::title().storage;
    if storage.as_os_str().is_empty() {
        return None;
    }
    super::files::mount(&storage).map(|letter| format!("{letter}:\\"))
}

extern "win64" fn path_size(_: This, out: *mut usize) -> HRESULT {
    match folder() {
        Some(path) => put(out, path.len() + 1),
        None => NOT_SUPPORTED,
    }
}

/// A buffer too small fails with `E_FAIL`, the Xbox result (a PC gets `ERROR_INSUFFICIENT_BUFFER`).
extern "win64" fn path(_: This, size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    match folder() {
        Some(path) if size <= path.len() => E_FAIL,
        Some(path) => put_string(&path, size, buffer, used),
        None => NOT_SUPPORTED,
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SpaceInfo {
    pub available_free: u64,
    pub total_free: u64,
    pub used: u64,
    pub total: u64,
}

fn used_bytes(dir: &Path) -> Result<u64, (PathBuf, io::Error)> {
    let at_dir = |error| (dir.to_owned(), error);
    let mut used = 0;
    for entry in std::fs::read_dir(dir).map_err(at_dir)? {
        let entry = entry.map_err(at_dir)?;
        let metadata = entry.metadata().map_err(|error| (entry.path(), error))?;
        used += if metadata.is_dir() {
            used_bytes(&entry.path())?
        } else {
            metadata.len()
        };
    }
    Ok(used)
}

pub(crate) fn disk_free(dir: &Path) -> u64 {
    if let Ok((free, _, _)) = pengvin_win32::fs::disk_space(dir) {
        return free;
    }
    let _ = dir;
    u64::MAX
}

fn space() -> Result<SpaceInfo, HRESULT> {
    let title = runtime::title();
    let used = used_bytes(&title.storage).map_err(|(path, error)| {
        tracing::warn!(path = %path.display(), %error, "could not read persistent storage usage");
        E_FAIL
    })?;
    let free = title.storage_bytes.saturating_sub(used);
    Ok(SpaceInfo {
        available_free: free.min(disk_free(&title.storage)),
        total_free: free,
        used,
        total: title.storage_bytes,
    })
}

extern "win64" fn space_info(_: This, out: *mut SpaceInfo) -> HRESULT {
    if out.is_null() {
        return xasync::E_INVALIDARG;
    }
    match space() {
        Ok(info) => put(out, info),
        Err(hr) => hr,
    }
}

static PROMPT: u8 = 0;

extern "win64" fn prompt_for_space(_: This, bytes: u64, block: *mut AsyncBlock) -> HRESULT {
    let hr = match space() {
        Ok(info) if bytes <= info.total_free => S_OK,
        Ok(_) => E_ABORT,
        Err(hr) => hr,
    };
    xasync::finished(block, (&raw const PROMPT).cast(), hr)
}

extern "win64" fn prompt_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const PROMPT).cast(), 0, none, none.cast())
}

static VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    path_size as *const (),
    path as *const (),
    space_info as *const (),
    prompt_for_space as *const (),
    prompt_result as *const (),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::xgameruntime::method;

    #[test]
    fn serves_a_drive_over_the_title_folder_and_its_quota() {
        type Size = extern "win64" fn(This, *mut usize) -> HRESULT;
        type Get = extern "win64" fn(This, usize, *mut u8, *mut usize) -> HRESULT;
        type Space = extern "win64" fn(This, *mut SpaceInfo) -> HRESULT;
        type Prompt = extern "win64" fn(This, u64, *mut AsyncBlock) -> HRESULT;
        type Result = extern "win64" fn(This, *mut AsyncBlock) -> HRESULT;
        let this: This = &OBJECT;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("save.dat"), [0u8; 100]).unwrap();
        let previous_title = runtime::title();
        runtime::set_title(runtime::Title {
            id: 1,
            storage: dir.path().to_owned(),
            storage_bytes: 1000,
            ..Default::default()
        });

        // The path is a drive root, never the host folder.
        let mut size = 0;
        assert_eq!(method::<Size>(&OBJECT, 0x18)(this, &mut size), S_OK);
        assert_eq!(size, 4, "X:\\ and its NUL");
        let (mut buffer, mut used) = ([0u8; 4], 0);
        let get = method::<Get>(&OBJECT, 0x20);
        assert_eq!(get(this, 4, buffer.as_mut_ptr(), &mut used), S_OK);
        assert_eq!(get(this, 3, buffer.as_mut_ptr(), &mut used), E_FAIL);
        let drive = std::str::from_utf8(&buffer[..3]).unwrap();
        assert!(drive.ends_with(":\\"), "{drive}");
        let path = format!("{drive}save.dat\0");
        let mut attributes = [0u8; 36];
        let get_attributes = super::super::files::GetFileAttributesExW;
        let wide: Vec<u16> = path.encode_utf16().collect();
        assert_ne!(
            get_attributes(wide.as_ptr(), 0, attributes.as_mut_ptr().cast()),
            0
        );

        let mut info = SpaceInfo {
            available_free: 0,
            total_free: 0,
            used: 0,
            total: 0,
        };
        let query = method::<Space>(&OBJECT, 0x28);
        assert_eq!(query(this, &mut info), S_OK);
        assert_eq!((info.used, info.total_free, info.total), (100, 900, 1000));

        let prompt = method::<Prompt>(&OBJECT, 0x30);
        let result = method::<Result>(&OBJECT, 0x38);
        let check_prompt = |bytes, expect| {
            let mut block = AsyncBlock {
                queue: std::ptr::null(),
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            };
            assert_eq!(prompt(this, bytes, &mut block), S_OK);
            assert_eq!(
                (
                    xasync::XAsyncGetStatus(&mut block, true),
                    result(this, &mut block)
                ),
                (expect, expect),
                "{bytes} bytes"
            );
        };
        check_prompt(900, S_OK);
        check_prompt(901, E_ABORT);

        runtime::set_title(runtime::Title {
            storage: dir.path().join("save.dat"),
            ..runtime::title()
        });
        check_prompt(1000, E_FAIL);
        check_prompt(0, E_FAIL);
        let previous = info;
        assert_eq!(query(this, &mut info), E_FAIL);
        assert_eq!(info, previous);
        assert_eq!(query(this, std::ptr::null_mut()), xasync::E_INVALIDARG);
        runtime::set_title(previous_title);
    }
}
