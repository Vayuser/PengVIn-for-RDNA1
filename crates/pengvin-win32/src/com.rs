#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, RwLock};
use pengvin_probe::Mutex;

/// Windows COM `GUID` (16 bytes, little-endian layout matching `guiddef.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn from_fields(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self {
            data1,
            data2,
            data3,
            data4,
        }
    }
}

pub type HResult = i32;

pub const S_OK: HResult = 0;
pub const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;
pub const E_POINTER: HResult = 0x8000_4003_u32 as i32;
pub const CLASS_E_NOAGGREGATION: HResult = 0x8004_0110_u32 as i32;
pub const REGDB_E_CLASSNOTREG: HResult = 0x8004_0154_u32 as i32;

pub type ComClassFactory =
    extern "win64" fn(rclsid: *const Guid, riid: *const Guid, ppv: *mut *mut c_void) -> HResult;

pub type ActivateAudioInterfaceAsyncFn = extern "win64" fn(
    device_interface_path: *const u16,
    riid: *const Guid,
    activation_params: *mut c_void,
    completion_handler: *mut c_void,
    activation_operation: *mut *mut c_void,
) -> HResult;

static FACTORIES: LazyLock<RwLock<HashMap<Guid, ComClassFactory>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

static ACTIVATE_AUDIO_ASYNC: Mutex<Option<ActivateAudioInterfaceAsyncFn>> = Mutex::new(None);

pub fn register_class_factory(clsid: Guid, factory: ComClassFactory) {
    let mut map = FACTORIES.write().unwrap_or_else(|e| e.into_inner());
    map.insert(clsid, factory);
}

pub fn create_registered_instance(
    rclsid: *const Guid,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> Option<HResult> {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return Some(E_POINTER);
    }
    // SAFETY: checked non-null; caller passes a valid `GUID` pointer.
    let clsid = unsafe { *rclsid };
    let factory = {
        let map = FACTORIES.read().unwrap_or_else(|e| e.into_inner());
        map.get(&clsid).copied()
    }?;
    Some(factory(rclsid, riid, ppv))
}

pub fn register_activate_audio_interface_async(handler: ActivateAudioInterfaceAsyncFn) {
    let mut slot = ACTIVATE_AUDIO_ASYNC
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *slot = Some(handler);
}

pub extern "win64" fn CoCreateInstance(
    rclsid: *const Guid,
    punk_outer: *mut c_void,
    _dw_cls_context: u32,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HResult {
    if ppv.is_null() {
        return E_POINTER;
    }
    // SAFETY: `ppv` checked non-null.
    unsafe { *ppv = std::ptr::null_mut() };
    if rclsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    if !punk_outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    create_registered_instance(rclsid, riid, ppv).unwrap_or(REGDB_E_CLASSNOTREG)
}

pub extern "win64" fn ActivateAudioInterfaceAsync(
    device_interface_path: *const u16,
    riid: *const Guid,
    activation_params: *mut c_void,
    completion_handler: *mut c_void,
    activation_operation: *mut *mut c_void,
) -> HResult {
    if !activation_operation.is_null() {
        // SAFETY: checked non-null.
        unsafe { *activation_operation = std::ptr::null_mut() };
    }
    let handler = *ACTIVATE_AUDIO_ASYNC
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match handler {
        Some(f) => f(
            device_interface_path,
            riid,
            activation_params,
            completion_handler,
            activation_operation,
        ),
        None => E_NOTIMPL,
    }
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    let lower = dll.to_ascii_lowercase();
    if lower == "mmdevapi.dll" {
        return match name {
            "ActivateAudioInterfaceAsync" => Some(ActivateAudioInterfaceAsync as *const () as usize),
            _ => None,
        };
    }
    if lower == "ole32.dll"
        || lower == "combase.dll"
        || lower.starts_with("api-ms-win-core-com-")
    {
        return match name {
            "CoCreateInstance" => Some(CoCreateInstance as *const () as usize),
            _ => None,
        };
    }
    None
}
