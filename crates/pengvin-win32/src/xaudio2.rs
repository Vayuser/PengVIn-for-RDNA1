#![allow(non_snake_case)]

use std::ffi::c_void;
use pengvin_probe::Mutex;

pub type XAudio2CreateFn =
    unsafe extern "win64" fn(out: *mut *mut c_void, flags: u32, processor: u32) -> i32;

const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;

static CREATE: Mutex<Option<XAudio2CreateFn>> = Mutex::new(None);

/// # Safety
///
/// `create` must accept concurrent calls with any flags and processor, and a writable pointer
/// slot as guaranteed by [`XAudio2Create`].
pub unsafe fn register_create(create: XAudio2CreateFn) {
    *CREATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(create);
}

/// # Safety
///
/// `out` is null or valid to write a pointer.
pub unsafe extern "win64" fn XAudio2Create(out: *mut *mut c_void, flags: u32, processor: u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null; the caller vouches for the slot.
    unsafe { out.write(std::ptr::null_mut()) };
    let create = *CREATE.lock().unwrap_or_else(|e| e.into_inner());
    match create {
        // SAFETY: the same slot, which is what an engine's create takes.
        Some(create) => unsafe { create(out, flags, processor) },
        None => {
            tracing::warn!("XAudio2Create: no engine registered");
            E_NOTIMPL
        }
    }
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    if !dll.eq_ignore_ascii_case("xaudio2_9.dll") {
        return None;
    }
    match name {
        "#1" | "XAudio2Create" => Some(XAudio2Create as *const () as usize),
        _ => None,
    }
}
