//! A stand-in `libnvidia-ml.so.1` for NVIDIA's DLSS frame generation library (`display.dlss_frame_generation`).
//!
//! The library asks NVML for the GPU it runs on. This answers with one GPU of architecture Blackwell (NVML's 10,
//! which makes the library run its PTX kernels and offer Lite) whose UUID is the one PengVIn's Vulkan device reports:
//! the library matches it against the device it is given. PengVIn sets that UUID with
//! [`pengvin_nvml_stub_set_uuid`] and loads this library by path before NVIDIA's, whose `dlopen("libnvidia-ml.so.1")`
//! then finds it by its soname (set by `build.rs`).
//!
//! Build with `cargo build -r -p pengvin-nvml` and copy `target/release/libpengvin_nvml.so` to
//! `deps/dlssg/libnvidia-ml.so.1` under `paths.deps`.

#![allow(non_snake_case)]

use std::ffi::{c_char, c_uint};
use std::sync::Mutex;

type Return = i32;

const SUCCESS: Return = 0;
const INVALID_ARGUMENT: Return = 2;
const INSUFFICIENT_SIZE: Return = 7;
/// `NVML_DEVICE_ARCH_BLACKWELL`.
const BLACKWELL: c_uint = 10;
const DRIVER_VERSION: &str = "596.36";

static DEVICE_UUID: Mutex<[u8; 16]> = Mutex::new([0; 16]);
/// What the one device handle points at.
static ONE_DEVICE: u8 = 0;

/// NVML's form of a UUID: `GPU-xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, lower-case hex.
fn uuid_text(uuid: &[u8; 16]) -> String {
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    format!("GPU-{}-{}-{}-{}-{}", hex(&uuid[0..4]), hex(&uuid[4..6]), hex(&uuid[6..8]), hex(&uuid[8..10]), hex(&uuid[10..16]))
}

/// Writes `text` NUL-terminated into `out` of `len` bytes, cut to fit, as `snprintf` does.
///
/// # Safety
/// `out` is null or writable for `len` bytes.
unsafe fn write_text(out: *mut c_char, len: c_uint, text: &str) -> Return {
    if out.is_null() || len == 0 {
        return INVALID_ARGUMENT;
    }
    let n = text.len().min(len as usize - 1);
    // SAFETY: the caller's contract; `n + 1 <= len`.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr().cast::<c_char>(), out, n);
        out.add(n).write(0);
    }
    if n < text.len() { INSUFFICIENT_SIZE } else { SUCCESS }
}

/// Called by PengVIn with its device's `VkPhysicalDeviceIDProperties::deviceUUID` before NVIDIA's library loads.
///
/// # Safety
/// `uuid` is null or readable for 16 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pengvin_nvml_stub_set_uuid(uuid: *const u8) {
    if uuid.is_null() {
        return;
    }
    // SAFETY: the caller's contract.
    let bytes = unsafe { uuid.cast::<[u8; 16]>().read_unaligned() };
    *DEVICE_UUID.lock().unwrap_or_else(|e| e.into_inner()) = bytes;
}

#[unsafe(no_mangle)]
pub extern "C" fn nvmlInit() -> Return {
    SUCCESS
}

#[unsafe(no_mangle)]
pub extern "C" fn nvmlInit_v2() -> Return {
    SUCCESS
}

#[unsafe(no_mangle)]
pub extern "C" fn nvmlShutdown() -> Return {
    SUCCESS
}

/// # Safety
/// `count` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nvmlDeviceGetCount(count: *mut c_uint) -> Return {
    if count.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the caller's contract.
    unsafe { count.write(1) };
    SUCCESS
}

/// # Safety
/// As [`nvmlDeviceGetCount`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nvmlDeviceGetCount_v2(count: *mut c_uint) -> Return {
    // SAFETY: the caller's contract.
    unsafe { nvmlDeviceGetCount(count) }
}

/// # Safety
/// `device` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nvmlDeviceGetHandleByIndex(index: c_uint, device: *mut *const u8) -> Return {
    if index != 0 || device.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the caller's contract.
    unsafe { device.write(&raw const ONE_DEVICE) };
    SUCCESS
}

/// # Safety
/// As [`nvmlDeviceGetHandleByIndex`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nvmlDeviceGetHandleByIndex_v2(index: c_uint, device: *mut *const u8) -> Return {
    // SAFETY: the caller's contract.
    unsafe { nvmlDeviceGetHandleByIndex(index, device) }
}

/// # Safety
/// `uuid` is null or writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nvmlDeviceGetUUID(device: *const u8, uuid: *mut c_char, len: c_uint) -> Return {
    if device != &raw const ONE_DEVICE { return INVALID_ARGUMENT; }
    let text = uuid_text(&DEVICE_UUID.lock().unwrap_or_else(|e| e.into_inner()));
    // SAFETY: the caller's contract.
    unsafe { write_text(uuid, len, &text) }
}

/// # Safety
/// `arch` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nvmlDeviceGetArchitecture(device: *const u8, arch: *mut c_uint) -> Return {
    if device != &raw const ONE_DEVICE || arch.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the caller's contract.
    unsafe { arch.write(BLACKWELL) };
    SUCCESS
}

/// # Safety
/// `version` is null or writable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nvmlSystemGetDriverVersion(version: *mut c_char, len: c_uint) -> Return {
    // SAFETY: the caller's contract.
    unsafe { write_text(version, len, DRIVER_VERSION) }
}

#[unsafe(no_mangle)]
pub extern "C" fn nvmlErrorString(_result: Return) -> *const c_char {
    c"stub".as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The library compares this text with the UUID it reads from the Vulkan device: byte order and dashes matter.
    #[test]
    fn the_uuid_reads_as_nvml_writes_it() {
        let uuid: [u8; 16] = std::array::from_fn(|i| (i as u8) * 0x11);
        assert_eq!(uuid_text(&uuid), "GPU-00112233-4455-6677-8899-aabbccddeeff");
    }

    /// A short buffer gets a cut, NUL-terminated text, as from `snprintf`; none at all is refused.
    #[test]
    fn text_is_cut_to_the_buffer_and_terminated() {
        let cases: [(c_uint, Return, &[u8]); 3] = [(8, SUCCESS, b"596.36\0"), (4, INSUFFICIENT_SIZE, b"596\0"), (0, INVALID_ARGUMENT, b"")];
        for (len, want, text) in cases {
            let mut out = [0x7f as c_char; 8];
            // SAFETY: `out` holds 8 bytes, at least `len`.
            let r = unsafe { write_text(out.as_mut_ptr(), len, DRIVER_VERSION) };
            assert_eq!(r, want, "len {len}");
            let written: Vec<u8> = out[..text.len()].iter().map(|&c| c as u8).collect();
            assert_eq!(written, text, "len {len}");
        }
    }
}
