#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

pub type HRESULT = i32;

pub const S_OK: HRESULT = 0;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub const MF_E_PLATFORM_NOT_INITIALIZED: HRESULT = 0xC00D_36B0_u32 as i32;

static REFUSED: AtomicU64 = AtomicU64::new(0);

pub fn refused_calls() -> u64 {
    REFUSED.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local!(static REFUSED_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });

fn count_refusal() {
    REFUSED.fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    REFUSED_HERE.set(REFUSED_HERE.get() + 1);
}

fn refuse(function: &str) {
    count_refusal();
    tracing::warn!("{function}: Media Foundation is not played natively (N09g); refused");
}

fn clear_out(out: *mut *mut c_void) -> Option<()> {
    if out.is_null() {
        return None;
    }
    // SAFETY: non-null out-pointer from the title, valid for one pointer write.
    unsafe { out.write_unaligned(std::ptr::null_mut()) };
    Some(())
}

pub extern "win64" fn MFStartup(version: u32, flags: u32) -> HRESULT {
    count_refusal();
    tracing::warn!(
        version = format_args!("{version:#x}"),
        flags,
        "MFStartup: the title's movie player asked to start; refused, Media Foundation is not \
         played natively (N09g). The movie path is not passed here"
    );
    E_NOTIMPL
}

pub extern "win64" fn MFShutdown() -> HRESULT {
    tracing::warn!("MFShutdown: the title's movie player shut Media Foundation down (N09g)");
    S_OK
}

pub extern "win64" fn MFCreateAttributes(
    attributes: *mut *mut c_void,
    initial_size: u32,
) -> HRESULT {
    refuse(&format!("MFCreateAttributes(cInitialSize {initial_size})"));
    match clear_out(attributes) {
        Some(()) => E_NOTIMPL,
        None => E_POINTER,
    }
}

pub extern "win64" fn MFCreateMediaType(media_type: *mut *mut c_void) -> HRESULT {
    refuse("MFCreateMediaType");
    match clear_out(media_type) {
        Some(()) => E_NOTIMPL,
        None => E_POINTER,
    }
}

pub extern "win64" fn MFCreateSourceResolver(resolver: *mut *mut c_void) -> HRESULT {
    refuse("MFCreateSourceResolver");
    match clear_out(resolver) {
        Some(()) => MF_E_PLATFORM_NOT_INITIALIZED,
        None => E_POINTER,
    }
}

pub extern "win64" fn MFCreateSourceReaderFromMediaSource(
    source: *mut c_void,
    attributes: *mut c_void,
    reader: *mut *mut c_void,
) -> HRESULT {
    refuse(&format!(
        "MFCreateSourceReaderFromMediaSource(source {source:p}, attributes {attributes:p})"
    ));
    match clear_out(reader) {
        Some(()) => E_NOTIMPL,
        None => E_POINTER,
    }
}

pub extern "win64" fn MFGetSystemTime() -> i64 {
    crate::time::qpc_ticks(crate::time::clock_now(libc::CLOCK_MONOTONIC_RAW))
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    let addr = if dll.eq_ignore_ascii_case("mfplat.dll") {
        match name {
            "MFStartup" => MFStartup as *const () as usize,
            "MFShutdown" => MFShutdown as *const () as usize,
            "MFCreateAttributes" => MFCreateAttributes as *const () as usize,
            "MFCreateMediaType" => MFCreateMediaType as *const () as usize,
            "MFCreateSourceResolver" => MFCreateSourceResolver as *const () as usize,
            "MFGetSystemTime" => MFGetSystemTime as *const () as usize,
            _ => return None,
        }
    } else if dll.eq_ignore_ascii_case("mfreadwrite.dll") {
        match name {
            "MFCreateSourceReaderFromMediaSource" => {
                MFCreateSourceReaderFromMediaSource as *const () as usize
            }
            _ => return None,
        }
    } else {
        return None;
    };
    Some(addr)
}
