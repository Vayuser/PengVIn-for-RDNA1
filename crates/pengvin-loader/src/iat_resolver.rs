use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::os::raw::c_void;

use anyhow::Result;
use pengvin_pe::ImageInfo;

use crate::resolve::{ImportResolver, Provenance, Resolution};

#[derive(Debug, Default, Clone)]
pub struct NativeBindReport {
    pub hle: usize,
    pub win32: usize,
    pub missing: Vec<String>,
    pub bound: Vec<(String, String)>,
}

/// # Safety
/// `image_base` is the base of the mapped image `info` describes, with its import table still
/// writable.
pub unsafe fn resolve_imports(
    image_base: *mut u8,
    info: &ImageInfo,
    first: &dyn ImportResolver,
    main: bool,
) -> Result<NativeBindReport> {
    let boundary = if main { pengvin_probe::Boundary::Import } else { pengvin_probe::Boundary::Library };
    let mut resolver = NativeImportResolver::new();
    let mut report = NativeBindReport::default();
    for import_module in info.imports.iter().chain(&info.delay_imports) {
        let dll = import_module.dll.as_str();
        for entry in &import_module.entries {
            let symbol = entry.symbol.to_string();
            let (target_addr, by) = match first.resolve(dll, &entry.symbol) {
                Resolution::Found { address, provenance } => {
                    report.hle += 1;
                    let by = match provenance {
                        Provenance::Title => "title".to_owned(),
                        Provenance::Hle | Provenance::Host => "hle".to_owned(),
                    };
                    (address as *const c_void, by)
                }
                Resolution::Missing => match resolver.resolve(dll, &symbol) {
                    Some((address, by)) => {
                        report.win32 += 1;
                        (address, by)
                    }
                    None => {
                        report.missing.push(format!("{dll}!{symbol}"));
                        (generate_stub(dll, &symbol)?, "missing".to_owned())
                    }
                },
            };
            report.bound.push((format!("{dll}!{symbol}"), by));
            let target_addr = if pengvin_probe::attached() {
                let module = dll.to_ascii_lowercase();
                let name = format!("{}.{symbol}", module.strip_suffix(".dll").unwrap_or(&module));
                pengvin_probe::wrap(boundary, &name, target_addr as usize)
            } else {
                target_addr as usize
            };
            // SAFETY: the slot lies inside the mapped image, which is still writable.
            unsafe { *(image_base.add(entry.iat_slot_rva as usize) as *mut u64) = target_addr as u64 };
        }
    }
    Ok(report)
}

struct NativeImportResolver {
    cache: HashMap<(String, String), (*const c_void, String)>,
}

impl NativeImportResolver {
    fn new() -> Self {
        Self { cache: HashMap::new() }
    }

    fn resolve(&mut self, dll: &str, function: &str) -> Option<(*const c_void, String)> {
        let key = (dll.to_string(), function.to_string());
        if let Some(found) = self.cache.get(&key) {
            return Some(found.clone());
        }
        let slice = pengvin_win32::owner(dll, function);
        let (module, address) = resolve_via_slice(slice, dll, function)?;
        let found = (address, format!("{slice} {module}"));
        self.cache.insert(key, found.clone());
        Some(found)
    }
}

pub(crate) fn slice_export(dll: &str, function: &str) -> Option<*const c_void> {
    resolve_via_slice(pengvin_win32::owner(dll, function), dll, function).map(|(_, address)| address)
}

fn resolve_via_slice(slice: pengvin_win32::Slice, dll: &str, function: &str) -> Option<(&'static str, *const c_void)> {
    use pengvin_win32::Slice;
    type Resolve = fn(&str, &str) -> Option<usize>;
    let modules: &[(&'static str, Resolve)] = match slice {
        Slice::N02 => return resolve_n02(dll, function).map(|a| ("loader", a)),
        Slice::N03 => &[("winmem", pengvin_win32::winmem::resolve)],
        Slice::N04 => &[
            ("sync", pengvin_win32::sync::resolve),
            ("thread", pengvin_win32::thread::resolve),
            ("time", pengvin_win32::time::resolve),
        ],
        Slice::N05 => &[("fs", pengvin_win32::fs::resolve)],
        Slice::N06 => &[("psm", pengvin_win32::psm::resolve), ("window", pengvin_win32::window::resolve)],
        Slice::N07 => &[
            ("avrt", pengvin_win32::avrt::resolve),
            ("com", pengvin_win32::com::resolve),
            ("media", pengvin_win32::media::resolve),
            ("xaudio2", pengvin_win32::xaudio2::resolve),
        ],
        Slice::N08 if !pengvin_win32::stubs::exports(dll, function) => return None,
        Slice::N08 => &[
            ("vk_thunk", pengvin_win32::vk_thunk::resolve_dll),
            ("crt", pengvin_win32::crt::resolve),
            ("stubs", pengvin_win32::stubs::resolve),
            ("version", pengvin_win32::version::resolve),
            ("com", pengvin_win32::com::resolve),
        ],
    };
    modules
        .iter()
        .find_map(|(module, resolve)| resolve(dll, function).map(|a| (*module, a as *const c_void)))
}

fn resolve_n02(dll: &str, function: &str) -> Option<*const c_void> {
    match function {
        "RtlPcToFileHeader" => Some(crate::native_loader::pc_to_file_header as *const c_void),
        _ => crate::teb_peb::last_error_export(function)
            .or_else(|| crate::seh::export(function))
            .or_else(|| pengvin_win32::loader::resolve(dll, function).map(|a| a as *const c_void)),
    }
}

fn generate_stub(dll: &str, function: &str) -> Result<*const c_void> {
    use pengvin_probe::Mutex;
    struct Page {
        base: usize,
        used: usize,
    }
    static PAGE: Mutex<Option<Page>> = Mutex::new(None);
    const STUB: usize = 26;
    const PAGE_SIZE: usize = 4096;

    let name = CString::new(format!("{dll}!{function}")).unwrap_or_default();
    let name = Box::leak(name.into_boxed_c_str()).as_ptr() as u64;
    let report = report_unresolved as *const () as u64;
    let mut code = [0u8; STUB];
    code[0..2].copy_from_slice(&[0x48, 0xBF]); // mov rdi, imm64
    code[2..10].copy_from_slice(&name.to_le_bytes());
    code[10..14].copy_from_slice(&[0x48, 0x8B, 0x34, 0x24]); // mov rsi, [rsp]
    code[14..16].copy_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    code[16..24].copy_from_slice(&report.to_le_bytes());
    code[24..26].copy_from_slice(&[0xFF, 0xE0]); // jmp rax

    let mut page = PAGE.lock().unwrap_or_else(|e| e.into_inner());
    if page.as_ref().is_none_or(|p| p.used + STUB > PAGE_SIZE) {
        // SAFETY: a fresh anonymous mapping.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE_SIZE,
                libc::PROT_READ | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            anyhow::bail!("no page for import stubs: {}", std::io::Error::last_os_error());
        }
        *page = Some(Page { base: base as usize, used: 0 });
    }
    let p = page.as_mut().expect("page set above");
    let at = p.base + p.used;
    // SAFETY: our own page; it is writable only while the stub is copied in.
    unsafe {
        libc::mprotect(p.base as *mut c_void, PAGE_SIZE, libc::PROT_READ | libc::PROT_WRITE);
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, STUB);
        libc::mprotect(p.base as *mut c_void, PAGE_SIZE, libc::PROT_READ | libc::PROT_EXEC);
    }
    p.used += STUB;
    Ok(at as *const c_void)
}

extern "C" fn report_unresolved(name: *const c_char, site: usize) -> ! {
    // SAFETY: the stub passes a leaked, NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let line = format!(
        "[import] unresolved {name} called at {} - aborting\n",
        crate::native_loader::place(site)
    );
    crate::seh::fault::signal_write(line.as_bytes());
    // SAFETY: ends the process, as an unimplemented import must.
    unsafe { libc::abort() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_are_distinct_and_load_their_own_name() {
        let a = generate_stub("kernel32.dll", "Missing1").unwrap() as *const u8;
        let b = generate_stub("kernel32.dll", "Missing2").unwrap() as *const u8;
        assert_ne!(a, b);
        // SAFETY: both stubs are 26 readable bytes.
        let (a, b) = unsafe { (std::slice::from_raw_parts(a, 26), std::slice::from_raw_parts(b, 26)) };
        let name = |code: &[u8]| {
            let ptr = u64::from_le_bytes(code[2..10].try_into().unwrap()) as *const c_char;
            // SAFETY: the leaked name the stub loads.
            unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_owned()
        };
        assert_eq!(name(a), "kernel32.dll!Missing1");
        assert_eq!(name(b), "kernel32.dll!Missing2");
        assert_eq!(&a[24..26], &[0xFF, 0xE0]);
    }

    #[test]
    fn imports_of_landed_slices_resolve_to_their_exports() {
        let mut r = NativeImportResolver::new();
        for (dll, name) in [
            ("api-ms-win-core-synch-l1-2-0.dll", "WaitForSingleObject"),
            ("kernel32.dll", "CreateFileW"),
            ("api-ms-win-core-psm-appnotify-l1-1-0.dll", "RegisterAppStateChangeNotification"),
            ("avrt.dll", "AvSetMmThreadCharacteristicsW"),
            ("api-ms-win-core-libraryloader-l1-2-0.dll", "GetModuleHandleExW"),
            ("api-ms-win-core-windowserrorreporting-l1-1-0.dll", "WerRegisterFile"),
            ("api-ms-win-core-memory-l1-1-0.dll", "VirtualQueryEx"),
            ("api-ms-win-core-heap-l2-1-0.dll", "LocalFree"),
            ("api-ms-win-core-localization-l1-2-0.dll", "GetLocaleInfoEx"),
            ("WINHTTP.dll", "WinHttpCrackUrl"),
        ] {
            assert!(r.resolve(dll, name).is_some(), "{dll}!{name}");
        }
        assert!(r.resolve("kernel32.dll", "NoSuchFunctionAnywhere").is_none());
    }

    #[test]
    fn the_exception_imports_bind_to_the_native_dispatch() {
        let mut r = NativeImportResolver::new();
        for (dll, name) in [
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlCaptureContext"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlCaptureStackBackTrace"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlLookupFunctionEntry"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlUnwind"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlUnwindEx"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlVirtualUnwind"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlPcToFileHeader"),
            ("KERNEL32.dll", "RtlCaptureContext"),
            ("KERNEL32.dll", "RtlLookupFunctionEntry"),
            ("KERNEL32.dll", "RtlVirtualUnwind"),
            ("KERNEL32.dll", "UnhandledExceptionFilter"),
            ("api-ms-win-core-errorhandling-l1-1-0.dll", "UnhandledExceptionFilter"),
            ("api-ms-win-core-errorhandling-l1-1-0.dll", "SetUnhandledExceptionFilter"),
            ("api-ms-win-core-errorhandling-l1-1-0.dll", "RaiseException"),
            ("api-ms-win-core-errorhandling-l1-1-1.dll", "AddVectoredExceptionHandler"),
            ("api-ms-win-core-errorhandling-l1-1-1.dll", "RemoveVectoredExceptionHandler"),
            ("api-ms-win-core-errorhandling-l1-1-2.dll", "RaiseFailFastException"),
            ("ntdll.dll", "RtlRaiseException"),
            ("ntdll.dll", "RtlRestoreContext"),
            ("ntdll.dll", "RtlAddFunctionTable"),
            ("ntdll.dll", "RtlInstallFunctionTableCallback"),
            ("ntdll.dll", "RtlDeleteFunctionTable"),
        ] {
            let Some((address, by)) = r.resolve(dll, name) else {
                panic!("{dll}!{name} is not bound");
            };
            assert_eq!(by, "N02 loader", "{dll}!{name}");
            if name != "RtlPcToFileHeader" {
                assert_eq!(Some(address), crate::seh::export(name), "{dll}!{name}");
            }
        }
    }

}
