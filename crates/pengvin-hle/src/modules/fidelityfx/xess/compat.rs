use crate::HleResolver;
use pengvin_loader::{ImportResolver, Provenance, Resolution};
use pengvin_pe::ImportSymbol;
use pengvin_win32 as win;
use std::ffi::c_void;
use std::ffi::{CStr, c_char};
pub(super) struct Compat {
    pub(super) hle: HleResolver,
    pub(super) frame_generation: bool,
}
impl ImportResolver for Compat {
    fn accepts_late_image(&self, image: &[u8]) -> bool {
        !self.frame_generation || pengvin_gpu::vk::dlssg::xefg::verify_dll(image)
    }

    fn resolve(&self, dll: &str, s: &ImportSymbol) -> Resolution {
        let name = s.to_string();
        if dll.eq_ignore_ascii_case("d3d12.dll")
            && matches!(
                name.as_str(),
                "D3D12CreateRootSignatureDeserializer"
                    | "D3D12SerializeVersionedRootSignature"
                    | "D3D12SerializeRootSignature"
            )
        {
            return self.hle.resolve("d3d12_xs.dll", s);
        }
        let addr = match name.as_str() {
            "GetModuleHandleExA" => module_a as *const () as usize,
            "GetCurrentDirectoryW" => win::fs::GetCurrentDirectoryW as *const () as usize,
            "GetSystemInfo" => win::stubs::resolve("kernel32.dll", &name).expect("GetSystemInfo"),
            "GetProcessHeap" => process_heap as *const () as usize,
            "HeapAlloc" => heap_alloc as *const () as usize,
            "HeapFree" => heap_free as *const () as usize,
            "getenv" => env_get as *const () as usize,
            "_dupenv_s" => env_dup as *const () as usize,
            "_splitpath_s" => split_path as *const () as usize,
            "PathRemoveFileSpecW" => path_parent as *const () as usize,
            "RegOpenKeyExA" => reg_open as *const () as usize,
            "RegGetValueA" => reg_get as *const () as usize,
            "VirtualQuery" => vquery as *const () as usize,
            "VirtualProtect" => vprotect as *const () as usize,
            "RegQueryInfoKeyA" | "RegEnumKeyExA" => invalid_key as *const () as usize,
            "K32GetModuleFileNameExW"
            | "K32EnumProcessModules"
            | "SetupGetInfDriverStoreLocationW"
            | "SetCurrentDirectoryW"
            | "CreateDirectoryExW"
            | "DeviceIoControl" => unsupported as *const () as usize,
            "CM_Locate_DevNodeW"
            | "CM_Get_Device_ID_List_SizeW"
            | "CM_Get_Device_ID_ListW"
            | "CM_Get_DevNode_PropertyW" => no_device as *const () as usize,
            "CM_MapCrToWin32Err" => map_error as *const () as usize,
            "CreateDXGIFactory1" if self.frame_generation => pengvin_gpu::vk::dlssg::xefg::factory_address(),
            "IIDFromString" if self.frame_generation => no_guid as *const () as usize,
            "EnumDisplaySettingsA" | "GetMonitorInfoA" if self.frame_generation => unsupported as *const () as usize,
            "EventActivityIdControl" if self.frame_generation => invalid_key as *const () as usize,
            "CreateDXGIFactory1" => no_dxgi as *const () as usize,
            "AreFileApisANSI" => ansi as *const () as usize,
            "_waccess" => no_access as *const () as usize,
            _ => return self.hle.resolve(dll, s),
        };
        Resolution::Found {
            address: addr,
            provenance: Provenance::Hle,
        }
    }
}
unsafe extern "win64" fn module_a(flags: u32, name: *const c_char, out: *mut *mut c_void) -> i32 {
    if flags & 4 != 0 || name.is_null() {
        return unsafe { win::loader::GetModuleHandleExW(flags, name.cast(), out) };
    }
    let w: Vec<_> = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe { win::loader::GetModuleHandleExW(flags, w.as_ptr(), out) }
}
extern "win64" fn process_heap() -> usize {
    static ID: u64 = 0;
    &ID as *const _ as usize
}
unsafe extern "win64" fn heap_alloc(h: usize, f: u32, n: usize) -> *mut c_void {
    if h != process_heap() {
        return std::ptr::null_mut();
    }
    unsafe {
        if f & 8 != 0 {
            libc::calloc(1, n)
        } else {
            libc::malloc(n)
        }
    }
}
unsafe extern "win64" fn heap_free(h: usize, _: u32, p: *mut c_void) -> i32 {
    if h != process_heap() {
        return 0;
    }
    unsafe { libc::free(p) };
    1
}
extern "win64" fn env_get(_: usize) -> usize {
    0
}
unsafe extern "win64" fn env_dup(s: *mut usize, n: *mut usize, _: usize) -> i32 {
    if s.is_null() {
        return 22;
    }
    unsafe {
        *s = 0;
        if !n.is_null() {
            *n = 0
        }
    };
    0
}
unsafe extern "win64" fn path_parent(s: *mut u16) -> i32 {
    if s.is_null() {
        return 0;
    }
    unsafe {
        let mut i = 0;
        let mut last = None;
        while *s.add(i) != 0 {
            if matches!(*s.add(i), 47 | 92) {
                last = Some(i)
            }
            i += 1
        }
        if let Some(k) = last {
            *s.add(k) = 0;
            return 1;
        }
    }
    0
}
unsafe extern "win64" fn reg_open(_: usize, _: *const i8, _: u32, _: u32, out: *mut usize) -> u32 {
    if !out.is_null() {
        unsafe { *out = 0 }
    }
    2
}
extern "win64" fn reg_get(
    _: usize,
    _: usize,
    _: usize,
    _: u32,
    _: usize,
    _: usize,
    _: usize,
) -> u32 {
    2
}
unsafe extern "win64" fn vquery(
    addr: *const c_void,
    out: *mut win::winmem::MEMORY_BASIC_INFORMATION,
    n: usize,
) -> usize {
    unsafe { win::winmem::VirtualQuery(addr, out, n) }
}
unsafe extern "win64" fn vprotect(addr: *const c_void, n: usize, flags: u32, out: *mut u32) -> i32 {
    unsafe { win::winmem::VirtualProtect(addr, n, flags, out) }
}
unsafe extern "win64" fn split_path(
    s: *const c_char,
    drive: *mut u8,
    a: usize,
    dir: *mut u8,
    b: usize,
    file: *mut u8,
    c: usize,
    ext: *mut u8,
    d: usize,
) -> i32 {
    if s.is_null() {
        return 22;
    }
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    let start = if bytes.get(1) == Some(&b':') { 2 } else { 0 };
    let sep = bytes
        .iter()
        .rposition(|x| matches!(x, b'/' | b'\\'))
        .map_or(start, |i| i + 1);
    let dot = bytes[sep..]
        .iter()
        .rposition(|&x| x == b'.')
        .map_or(bytes.len(), |x| x + sep);
    for (out, size, data) in [
        (drive, a, &bytes[..start]),
        (dir, b, &bytes[start..sep]),
        (file, c, &bytes[sep..dot]),
        (ext, d, &bytes[dot..]),
    ] {
        if out.is_null() && size == 0 {
            continue;
        }
        if out.is_null() || size == 0 {
            return 22;
        }
        if data.len() >= size {
            return 34;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), out, data.len());
            *out.add(data.len()) = 0;
        }
    }
    0
}
extern "win64" fn unsupported() -> u32 {
    win::thread::set_last_error(50);
    0
}
extern "win64" fn invalid_key() -> u32 {
    6
}
extern "win64" fn no_device() -> u32 {
    13
}
extern "win64" fn map_error(_: u32, default: u32) -> u32 {
    default
}
unsafe extern "win64" fn no_dxgi(_: usize, out: *mut usize) -> i32 {
    if !out.is_null() {
        unsafe { *out = 0 }
    }
    0x80004002u32 as i32
}
extern "win64" fn no_guid() -> i32 {
    0x800401f3u32 as i32
}
extern "win64" fn ansi() -> i32 {
    1
}
extern "win64" fn no_access() -> i32 {
    -1
}
