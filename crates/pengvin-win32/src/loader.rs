#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

pub type BOOL = i32;
pub type HMODULE = *mut c_void;

pub const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x1;
pub const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x2;
pub const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;

const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_MOD_NOT_FOUND: u32 = 126;

pub trait Modules: Sync {
    fn main(&self) -> Option<usize>;
    fn at(&self, address: usize) -> Option<usize>;
    fn named(&self, file: &str) -> Option<usize>;
}

static MODULES: OnceLock<&'static dyn Modules> = OnceLock::new();

pub fn set_modules(modules: &'static dyn Modules) -> bool {
    MODULES.set(modules).is_ok()
}

fn module_file(name: &str) -> String {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
    if let Some(bare) = file.strip_suffix('.') {
        bare.to_owned()
    } else if file.contains('.') {
        file.to_owned()
    } else {
        format!("{file}.dll")
    }
}

/// # Safety
///
/// `lpModuleName` must be null, an address (with `FROM_ADDRESS`), or a
/// NUL-terminated UTF-16 string; `phModule` null or writable.
pub unsafe fn module_handle_ex(
    dwFlags: u32,
    lpModuleName: *const u16,
    phModule: *mut HMODULE,
    modules: Option<&dyn Modules>,
) -> BOOL {
    const KNOWN: u32 = GET_MODULE_HANDLE_EX_FLAG_PIN
        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT
        | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS;
    const BOTH: u32 = GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if phModule.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    if dwFlags & !KNOWN != 0 || dwFlags & BOTH == BOTH {
        // SAFETY: the caller's promise.
        unsafe { phModule.write(std::ptr::null_mut()) };
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let found = modules.and_then(|modules| {
        if lpModuleName.is_null() {
            modules.main()
        } else if dwFlags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0 {
            modules.at(lpModuleName as usize)
        } else {
            // SAFETY: the caller's promise.
            let name = unsafe { crate::fs::wide_to_string(lpModuleName) }?;
            modules.named(&module_file(&name))
        }
    });
    // SAFETY: the caller's promise.
    unsafe { phModule.write(found.unwrap_or(0) as HMODULE) };
    if found.is_none() {
        crate::thread::set_last_error(ERROR_MOD_NOT_FOUND);
        return 0;
    }
    1
}

/// # Safety
///
/// As [`module_handle_ex`].
pub unsafe extern "win64" fn GetModuleHandleExW(
    dwFlags: u32,
    lpModuleName: *const u16,
    phModule: *mut HMODULE,
) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { module_handle_ex(dwFlags, lpModuleName, phModule, MODULES.get().copied()) }
}

pub extern "win64" fn WerRegisterFile(
    _pwzFile: *const u16,
    _regFileType: i32,
    _dwFlags: u32,
) -> i32 {
    0
}

pub extern "win64" fn RtlDllShutdownInProgress() -> u8 {
    0
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "GetModuleHandleExW" => GetModuleHandleExW as *const () as usize,
        "WerRegisterFile" => WerRegisterFile as *const () as usize,
        "RtlDllShutdownInProgress" => RtlDllShutdownInProgress as *const () as usize,
        _ => return None,
    };
    Some(addr)
}
