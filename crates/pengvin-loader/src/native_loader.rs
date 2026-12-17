use std::collections::HashSet;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{bail, Context, Result};
use object::read::pe::PeFile64;
use object::{Object, ObjectSection, LittleEndian as LE};
use pengvin_pe::{ImageInfo, ImportSymbol, PeError};
use pengvin_linux::mem::{self, Access, Owner, Place};

use crate::seh::fault::install_signal_handlers;
use crate::iat_resolver::{NativeBindReport, resolve_imports};
use crate::resolve::{ImportResolver, Provenance, Resolution};

#[derive(Debug)]
pub struct NativeLoadedImage {
    pub name: String,
    pub image_base: *mut u8,
    pub size_of_image: usize,
    pub info: ImageInfo,
    header_size: usize,
    functions: Option<usize>,
}

impl NativeLoadedImage {
    fn export(&self, symbol: &ImportSymbol) -> Option<Result<usize, String>> {
        let found = self.info.exports.iter().find(|e| match symbol {
            ImportSymbol::Name { name, .. } => e.name.as_deref() == Some(name.as_str()),
            ImportSymbol::Ordinal(o) => e.ordinal == *o,
        })?;
        match (&found.rva, &found.forward) {
            (Some(rva), _) => Some(Ok(self.image_base as usize + *rva as usize)),
            (None, Some(forward)) => Some(Err(forward.clone())),
            (None, None) => None,
        }
    }
}

#[derive(Debug)]
pub struct NativeTitle {
    pub main: NativeLoadedImage,
    pub dlls: Vec<NativeLoadedImage>,
}

struct Mapped {
    name: String,
    base: usize,
    size: usize,
    exports: Vec<pengvin_pe::ExportInfo>,
}

static MODULES: Mutex<Vec<Mapped>> = Mutex::new(Vec::new());

static MAIN: AtomicUsize = AtomicUsize::new(0);

struct Registry;

impl pengvin_win32::loader::Modules for Registry {
    fn main(&self) -> Option<usize> {
        Some(MAIN.load(Ordering::Acquire)).filter(|&base| base != 0)
    }

    fn at(&self, address: usize) -> Option<usize> {
        image_range(address).map(|r| r.start)
    }

    fn named(&self, file: &str) -> Option<usize> {
        MODULES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(file))
            .map(|m| m.base)
            .or_else(|| system_module(file))
    }
}

pub fn module_at(address: usize) -> Option<(String, usize)> {
    MODULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|m| (m.base..m.base + m.size).contains(&address))
        .map(|m| (m.name.clone(), m.base))
}

pub(crate) fn image_range(address: usize) -> Option<std::ops::Range<usize>> {
    MODULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|m| (m.base..m.base + m.size).contains(&address))
        .map(|m| m.base..m.base + m.size)
}

pub(crate) unsafe extern "win64" fn pc_to_file_header(pc: *const c_void, base: *mut *mut c_void) -> *mut c_void {
    let found = image_range(pc as usize).map_or(std::ptr::null_mut(), |r| r.start as *mut c_void);
    if !base.is_null() {
        unsafe { base.write(found) };
    }
    found
}

static SYSTEM: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

pub fn system_module(file: &str) -> Option<usize> {
    if !pengvin_win32::claims(file) {
        return None;
    }
    let file = file.to_ascii_lowercase();
    let mut system = SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((handle, _)) = system.iter().find(|(_, n)| *n == file) {
        return Some(*handle);
    }
    let handle = Box::leak(Box::new([0u64; 64])).as_ptr() as usize;
    system.push((handle, file));
    Some(handle)
}

pub fn system_module_name(module: usize) -> Option<String> {
    SYSTEM
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(h, _)| *h == module)
        .map(|(_, n)| n.clone())
}

pub fn proc_address(module: usize, symbol: &str, first: &dyn Fn(&str, &str) -> Option<usize>) -> Option<usize> {
    if let Some(dll) = system_module_name(module) {
        return system_export(&dll, symbol, first);
    }
    let found = {
        let modules = MODULES.lock().unwrap_or_else(|e| e.into_inner());
        let image = modules.iter().find(|m| m.base == module)?;
        let ordinal = symbol.strip_prefix('#').and_then(|o| o.parse::<u32>().ok());
        let export = image.exports.iter().find(|e| match ordinal {
            Some(o) => u32::from(e.ordinal) == o,
            None => e.name.as_deref() == Some(symbol),
        })?;
        match (&export.rva, &export.forward) {
            (Some(rva), _) => Ok(image.base + *rva as usize),
            (None, Some(forward)) => Err(forward.clone()),
            (None, None) => return None,
        }
    };
    let forward = match found {
        Ok(address) => return Some(address),
        Err(forward) => forward,
    };
    let (target, name) = forward.split_once('.')?;
    let dll = format!("{target}.dll");
    let mapped = MODULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(&dll))
        .map(|m| m.base);
    match mapped {
        Some(base) => proc_address(base, name, first),
        None => system_export(&dll, name, first),
    }
}

fn system_export(dll: &str, symbol: &str, first: &dyn Fn(&str, &str) -> Option<usize>) -> Option<usize> {
    first(dll, symbol).or_else(|| crate::iat_resolver::slice_export(dll, symbol).map(|a| a as usize))
}

pub(crate) fn place(address: usize) -> String {
    match module_at(address) {
        Some((name, base)) => format!("{address:#x} ({name}+{:#x})", address - base),
        None => format!("{address:#x} (no mapped image)"),
    }
}

/// # Safety
/// Nothing else is mapped where the image goes.
unsafe fn map_one(path: &Path, late: Option<&dyn ImportResolver>) -> Result<NativeLoadedImage> {
    let data = std::fs::read(path)
        .with_context(|| format!("failed to read PE file: {}", path.display()))?;
    if late.is_some_and(|resolver| !resolver.accepts_late_image(&data)) {
        bail!("{}: unsupported library version", path.display());
    }
    let pe = PeFile64::parse(&*data).map_err(PeError::from)?;
    let info = pengvin_pe::ImageInfo::parse(&data)?;

    const MACHINE_AMD64: u16 = 0x8664;
    if info.machine != MACHINE_AMD64 {
        bail!("{}: only AMD64 PE32+ images are supported", path.display());
    }
    const IMAGE_FILE_DLL: u16 = 0x2000;
    let exe = info.characteristics & IMAGE_FILE_DLL == 0;
    if exe {
        pengvin_win32::thread::set_default_stack_reserve(
            usize::try_from(info.stack_reserve).unwrap_or(usize::MAX),
        );
    }
    let image_base = map_image_at_base(&data, &info, &pe)?;
    if exe {
        MAIN.store(image_base as usize, Ordering::Release);
        pengvin_win32::loader::set_modules(&Registry);
    }
    if image_base as u64 != info.image_base {
        apply_relocations(image_base, &info, &pe)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let base = image_base as usize;
    // SAFETY: mapped and relocated above; it stays mapped until dropped, which removes it.
    let functions = unsafe { crate::seh::table::add_image(base, info.size_of_image as usize, &name) };
    MODULES.lock().unwrap_or_else(|e| e.into_inner()).push(Mapped {
        name: name.clone(),
        base,
        size: info.size_of_image as usize,
        exports: info.exports.clone(),
    });
    Ok(NativeLoadedImage {
        name,
        image_base,
        size_of_image: info.size_of_image as usize,
        header_size: pe.nt_headers().optional_header.size_of_headers.get(LE) as usize,
        info,
        functions,
    })
}

fn find_in(dir: &Path, dll: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(dll)))
}

/// # Safety
/// Nothing else is mapped where the images go; the images stay mapped for the process.
pub unsafe fn map_native_title(exe: &Path, wanted: &dyn Fn(&str) -> bool) -> Result<NativeTitle> {
    // SAFETY: the caller's contract.
    let main = unsafe { map_one(exe, None)? };
    let dir = exe.parent().unwrap_or(Path::new("."));
    let mut dlls = Vec::new();
    let mut seen = HashSet::new();
    // SAFETY: as above.
    unsafe { map_imports(&main.info, dir, wanted, &mut seen, &mut dlls)? };
    Ok(NativeTitle { main, dlls })
}

/// # Safety
/// As [`map_native_title`].
unsafe fn map_imports(
    info: &ImageInfo,
    dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    dlls: &mut Vec<NativeLoadedImage>,
) -> Result<()> {
    for module in info.imports.iter().chain(&info.delay_imports) {
        let key = module.dll.to_ascii_lowercase();
        if !seen.insert(key) || !wanted(&module.dll) {
            continue;
        }
        let Some(path) = find_in(dir, &module.dll) else {
            continue;
        };
        // SAFETY: as above.
        let dll = unsafe { map_one(&path, None)? };
        let imports = dll.info.clone();
        // SAFETY: as above.
        unsafe { map_imports(&imports, dir, wanted, seen, dlls)? };
        dlls.push(dll);
    }
    Ok(())
}

pub struct NativeTitleDlls<'a> {
    pub inner: &'a dyn ImportResolver,
    pub dlls: &'a [NativeLoadedImage],
}

impl ImportResolver for NativeTitleDlls<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if found != Resolution::Missing {
            return found;
        }
        let Some(image) = self.dlls.iter().find(|d| d.name.eq_ignore_ascii_case(dll)) else {
            return Resolution::Missing;
        };
        match image.export(symbol) {
            Some(Ok(address)) => Resolution::Found {
                address,
                provenance: Provenance::Title,
            },
            Some(Err(forward)) => {
                let Some((target, name)) = forward.split_once('.') else {
                    return Resolution::Missing;
                };
                let symbol = match name.strip_prefix('#').and_then(|o| o.parse().ok()) {
                    Some(ordinal) => ImportSymbol::Ordinal(ordinal),
                    None => ImportSymbol::Name {
                        name: name.to_owned(),
                        hint: 0,
                    },
                };
                let target = format!("{target}.dll");
                match self.resolve(&target, &symbol) {
                    Resolution::Missing => crate::iat_resolver::slice_export(&target, &symbol.to_string())
                        .map_or(Resolution::Missing, |address| Resolution::Found {
                            address: address as usize,
                            provenance: Provenance::Host,
                        }),
                    found => found,
                }
            }
            None => Resolution::Missing,
        }
    }
}

impl NativeTitle {
    pub fn bind(&self, first: &dyn ImportResolver) -> Result<Vec<(String, NativeBindReport)>> {
        let mut reports = Vec::new();
        for image in self.dlls.iter().chain(std::iter::once(&self.main)) {
            let main = std::ptr::eq(image, &self.main);
            // SAFETY: each image is mapped at `image_base` as `info` describes, not yet protected.
            let report = unsafe { resolve_imports(image.image_base, &image.info, first, main) }?;
            reports.push((image.name.clone(), report));
        }
        Ok(reports)
    }

    /// # Safety
    /// Called once, after [`NativeTitle::bind`], before any title code runs.
    pub unsafe fn finish(&self) -> Result<()> {
        install_signal_handlers()?;
        let images: Vec<(usize, &ImageInfo)> = std::iter::once(&self.main)
            .chain(&self.dlls)
            .map(|i| (i.image_base as usize, &i.info))
            .collect();
        // SAFETY: the caller's contract; the images are bound and still writable.
        unsafe { crate::teb_peb::set_up_process(&images)? };
        for image in std::iter::once(&self.main).chain(&self.dlls) {
            // SAFETY: mapped, bound, still writable, and no title thread is running yet.
            unsafe { crate::console_insn::patch_image(image.image_base as usize, &image.info) };
            apply_section_protections(image.image_base, &image.info, image.header_size)?;
        }
        Ok(())
    }
}

pub struct MappedDlls<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for MappedDlls<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if found != Resolution::Missing {
            return found;
        }
        let Some(base) = mapped_named(dll) else {
            return Resolution::Missing;
        };
        let first = |dll: &str, name: &str| {
            let symbol = match name.strip_prefix('#').and_then(|o| o.parse().ok()) {
                Some(ordinal) => ImportSymbol::Ordinal(ordinal),
                None => ImportSymbol::Name { name: name.to_owned(), hint: 0 },
            };
            match self.inner.resolve(dll, &symbol) {
                Resolution::Found { address, .. } => Some(address),
                Resolution::Missing => None,
            }
        };
        match proc_address(base, &symbol.to_string(), &first) {
            Some(address) => Resolution::Found { address, provenance: Provenance::Title },
            None => Resolution::Missing,
        }
    }
}

fn mapped_named(file: &str) -> Option<usize> {
    MODULES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(file))
        .map(|m| m.base)
}

#[derive(Debug)]
pub struct LateDll {
    pub name: String,
    pub base: usize,
    pub bound: NativeBindReport,
}

/// The Windows loader lock's shape: one thread at a time, re-entered by the thread that holds
/// it, so a `DllMain` that loads another DLL goes on and another thread's load waits for it.
struct LoaderLock {
    owner: Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: pengvin_probe::Condvar,
}

static LOADER_LOCK: LoaderLock = LoaderLock {
    owner: Mutex::new((None, 0)),
    free: pengvin_probe::Condvar::new(),
};

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        struct Release<'a>(&'a LoaderLock);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut owner = self.0.owner.lock().unwrap_or_else(|e| e.into_inner());
                owner.1 -= 1;
                if owner.1 == 0 {
                    owner.0 = None;
                    self.0.free.notify_one();
                }
            }
        }
        let _release = Release(self);
        f()
    }
}

const ERROR_DLL_INIT_FAILED: u32 = 1114;
const IMAGE_GRANULARITY: usize = 64 << 10;

/// # Safety
/// Called after [`NativeTitle::finish`], on a thread with a TEB, with the caller's chain as
/// [`NativeTitle::bind`] got it.
pub unsafe fn load_late(
    file: &str,
    dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
    first: &dyn ImportResolver,
) -> Result<Option<(usize, Vec<LateDll>)>> {
    LOADER_LOCK.hold(|| {
        if let Some(base) = mapped_named(file) {
            return Ok(Some((base, Vec::new())));
        }
        let Some(path) = find_in(dir, file) else {
            return Ok(None);
        };
        let mut seen: HashSet<String> = MODULES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|m| m.name.to_ascii_lowercase())
            .collect();
        seen.insert(file.to_ascii_lowercase());
        // SAFETY: the loader maps where nothing is; the images stay mapped for the process.
        let image = unsafe { map_one(&path, Some(first))? };
        let mut new = Vec::new();
        // SAFETY: as above.
        unsafe { map_imports(&image.info, dir, wanted, &mut seen, &mut new)? };
        new.push(image);
        let resolver = MappedDlls { inner: first };
        let mut loaded = Vec::new();
        for dll in &new {
            // SAFETY: mapped at `image_base` as `info` describes, not yet protected.
            let bound = unsafe { resolve_imports(dll.image_base, &dll.info, &resolver, false)? };
            // SAFETY: bound and still writable; none of its code has run.
            unsafe { crate::teb_peb::add_image(dll.image_base as usize, &dll.info)? };
            // SAFETY: bound and still writable; none of its code has run.
            unsafe { crate::console_insn::patch_image(dll.image_base as usize, &dll.info) };
            unsafe {
                crate::counter_polls::pace_if_asked(&dll.name, dll.image_base as usize, &dll.info)
            };
            apply_section_protections(dll.image_base, &dll.info, dll.header_size)?;
            loaded.push(LateDll { name: dll.name.clone(), base: dll.image_base as usize, bound });
        }
        let entries: Vec<(String, usize, u32)> =
            new.iter().map(|d| (d.name.clone(), d.image_base as usize, d.info.entry_rva)).collect();
        new.into_iter().for_each(std::mem::forget);
        for (i, (name, base, entry_rva)) in entries.iter().enumerate() {
            crate::teb_peb::run_module_tls_callbacks(*base, crate::teb_peb::DLL_PROCESS_ATTACH);
            if *entry_rva != 0 {
                // SAFETY: the DLL's entry point, its imports bound; `reserved` null as for a DLL
                // loaded by `LoadLibrary`.
                let dll_main: extern "win64" fn(usize, u32, usize) -> i32 =
                    unsafe { std::mem::transmute(base + *entry_rva as usize) };
                if dll_main(*base, crate::teb_peb::DLL_PROCESS_ATTACH, 0) == 0 {
                    let refused: Vec<usize> = entries[i..].iter().map(|e| e.1).collect();
                    for &base in &refused {
                        crate::teb_peb::forget_image(base);
                    }
                    MODULES
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .retain(|m| !refused.contains(&m.base));
                    pengvin_win32::thread::set_last_error(ERROR_DLL_INIT_FAILED);
                    bail!("{name}'s DllMain refused DLL_PROCESS_ATTACH");
                }
            }
            crate::teb_peb::module_attached(*base);
        }
        let base = loaded.last().map_or(0, |d| d.base);
        Ok(Some((base, loaded)))
    })
}

fn map_image_at_base(_data: &[u8], info: &ImageInfo, pe: &PeFile64<'_>) -> Result<*mut u8> {
    let preferred = info.image_base as usize;
    let size = info.size_of_image as usize;
    let reserved = size.next_multiple_of(IMAGE_GRANULARITY);

    let base = match mem::reserve(Place::At(preferred), reserved, IMAGE_GRANULARITY, Owner::Image) {
        Ok(b) => b,
        Err(_) => {
            let anywhere = Place::Within {
                lowest: 0x10000, // 64 KiB
                highest: 0x7FFFFFFF0000, // near 128 TiB
            };
            mem::reserve(anywhere, reserved, IMAGE_GRANULARITY, Owner::Image)
                .map_err(|why| anyhow::anyhow!("no free region for image: {why}"))?
        }
    };

    if let Err(why) = mem::commit(base, size, Access::ReadWrite) {
        let _ = mem::release(base);
        bail!("failed to commit image at base 0x{:x}: {why}", base);
    }

    let header_size = pe
        .nt_headers()
        .optional_header
        .size_of_headers
        .get(LE) as usize;
    if header_size > 0 {
        let base_ptr = base as *mut u8;
        unsafe {
            std::ptr::copy_nonoverlapping(_data.as_ptr(), base_ptr, header_size);
        }
    }

    let base_ptr = base as *mut u8;
    for section in pe.sections() {
        let section_data = section.data().map_err(PeError::from)?;
        let section_header = section.pe_section();
        let section_rva = section_header.virtual_address.get(LE);
        let section_virtual_size = section_header.virtual_size.get(LE);
        let dest = unsafe { base_ptr.add(section_rva as usize) };
        unsafe {
            std::ptr::copy_nonoverlapping(
                section_data.as_ptr(),
                dest,
                section_data.len().min(section_virtual_size as usize),
            );
        }
    }

    Ok(base_ptr)
}

fn apply_section_protections(base: *mut u8, info: &ImageInfo, header_size: usize) -> Result<()> {
    let base_addr = base as usize;

    if header_size > 0 {
        let old = mem::protect(base_addr, header_size, Access::Read)
            .map_err(|why| anyhow::anyhow!("mem::protect failed for headers: {why}"))?;
        if old == Access::None {
            bail!("headers were not committed");
        }
    }

    for section in &info.sections {
        let section_va = base_addr + section.rva as usize;
        let size = section.virtual_size as usize;
        if size == 0 {
            continue;
        }

        let prot = match section.characteristics {
            c if c & 0x20000000 != 0 && c & 0x80000000 != 0 => Access::ReadWriteExecute, // EXECUTE | WRITE
            c if c & 0x20000000 != 0 => Access::ReadExecute, // EXECUTE
            c if c & 0x80000000 != 0 => Access::ReadWrite,   // WRITE
            _ => Access::Read,                                // READ-only
        };

        let old = mem::protect(section_va, size, prot)
            .map_err(|why| anyhow::anyhow!("mem::protect failed for section {}: {why}", section.name))?;

        if old == Access::None {
            bail!("section {} was not committed", section.name);
        }
    }

    Ok(())
}

fn apply_relocations(base: *mut u8, info: &ImageInfo, pe: &PeFile64<'_>) -> Result<()> {
    let delta = base as i64 - info.image_base as i64;
    if delta == 0 {
        return Ok(());
    }

    let reloc_dir = pe.data_directory(5).ok_or_else(|| {
        anyhow::anyhow!("no base-relocation data directory")
    })?;

    let reloc_rva = reloc_dir.virtual_address.get(LE) as usize;
    let reloc_size = reloc_dir.size.get(LE) as usize;
    if reloc_rva == 0 || reloc_size == 0 {
        return Ok(());
    }

    let blocks = unsafe { std::slice::from_raw_parts(base.add(reloc_rva), reloc_size) }.to_vec();
    unsafe { relocate(base, &blocks, delta) };
    Ok(())
}

unsafe fn relocate(base: *mut u8, blocks: &[u8], delta: i64) {
    let mut offset = 0;
    while offset + 8 <= blocks.len() {
        let page_rva = u32::from_le_bytes([
            blocks[offset],
            blocks[offset + 1],
            blocks[offset + 2],
            blocks[offset + 3],
        ]) as usize;
        let block_size = u32::from_le_bytes([
            blocks[offset + 4],
            blocks[offset + 5],
            blocks[offset + 6],
            blocks[offset + 7],
        ]) as usize;
        offset += 8;

        if block_size < 8 {
            break;
        }

        let entry_count = (block_size - 8) / 2;
        for i in 0..entry_count {
            let entry_offset = offset + (i * 2);
            if entry_offset + 2 > blocks.len() {
                break;
            }
            let entry = u16::from_le_bytes([
                blocks[entry_offset],
                blocks[entry_offset + 1],
            ]);
            let reloc_type = entry >> 12;
            let reloc_rva = (entry & 0xFFF) as usize + page_rva;

            if reloc_type == 10 {
                let target_ptr = unsafe { base.add(reloc_rva) as *mut u64 };
                let orig = unsafe { target_ptr.read_unaligned() };
                unsafe { target_ptr.write_unaligned(orig.wrapping_add(delta as u64)) };
            }
        }

        offset += entry_count * 2;
    }
}

impl Drop for NativeLoadedImage {
    fn drop(&mut self) {
        if let Some(slot) = self.functions {
            crate::seh::table::remove_image(slot);
        }
        let base = self.image_base as usize;
        let _ = mem::release(base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::ManuallyDrop;
    use pengvin_pe::ExportInfo;

    struct Nothing;

    impl ImportResolver for Nothing {
        fn resolve(&self, _: &str, _: &ImportSymbol) -> Resolution {
            Resolution::Missing
        }
    }

    fn forwarding(name: &str, forward: &str) -> ManuallyDrop<NativeLoadedImage> {
        ManuallyDrop::new(NativeLoadedImage {
            name: name.to_owned(),
            image_base: std::ptr::null_mut(),
            size_of_image: 0,
            info: crate::teb_peb::tests::bare_info(vec![ExportInfo {
                name: Some("F".to_owned()),
                ordinal: 1,
                rva: None,
                forward: Some(forward.to_owned()),
            }]),
            header_size: 0,
            functions: None,
        })
    }

    #[test]
    fn a_forwarder_to_a_host_dll_binds_to_the_slice_that_answers_it() {
        let dll = forwarding("fwd.dll", "WS2_32.WSAStartup");
        let dlls = std::slice::from_ref(&*dll);
        let chain = NativeTitleDlls { inner: &Nothing, dlls };
        let wanted = crate::iat_resolver::slice_export("WS2_32.dll", "WSAStartup").expect("ws2_32 answers WSAStartup");
        let name = ImportSymbol::Name { name: "F".to_owned(), hint: 0 };
        assert_eq!(
            chain.resolve("FWD.dll", &name),
            Resolution::Found { address: wanted as usize, provenance: Provenance::Host }
        );
        assert_eq!(chain.resolve("fwd.dll", &ImportSymbol::Ordinal(1)), chain.resolve("fwd.dll", &name));
    }

    #[test]
    fn get_proc_address_on_a_host_dll_answers_what_binding_does() {
        let ws2_32 = system_module("ws2_32.dll").expect("a host DLL a slice claims");
        let bound = crate::iat_resolver::slice_export("ws2_32.dll", "#115").expect("ws2_32 #115 binds");
        assert_eq!(proc_address(ws2_32, "#115", &|_, _| None), Some(bound as usize));
        assert_eq!(proc_address(ws2_32, "#115", &|_, _| None), proc_address(ws2_32, "WSAStartup", &|_, _| None));

        for dll in ["advapi32.dll", "bcrypt.dll", "dbghelp.dll"] {
            assert!(pengvin_win32::claims(dll), "{dll}");
        }
        for (dll, name) in [
            ("advapi32.dll", "RegGetValueW"),
            ("kernel32.dll", "GetPackagesByPackageFamily"),
            ("ntdll.dll", "RtlDllShutdownInProgress"),
            ("dbghelp.dll", "MiniDumpWriteDump"),
        ] {
            let module = system_module(dll).expect(dll);
            assert!(proc_address(module, name, &|_, _| None).is_some(), "{dll}!{name}");
        }
        for (dll, name) in [("advapi32.dll", "socket"), ("dbghelp.dll", "malloc"), ("bcrypt.dll", "WinHttpOpen")] {
            let module = system_module(dll).expect(dll);
            assert_eq!(proc_address(module, name, &|_, _| None), None, "{dll}!{name}");
        }

        use pengvin_win32::stubs::{GetPackagesByPackageFamily, RegGetValueW};
        const FILE_NOT_FOUND: u32 = 2;
        const INVALID_PARAMETER: u32 = 87;
        let key = 0xffff_ffff_8000_0002_u64 as *mut std::ffi::c_void;
        let oem: Vec<u16> = "Software\\Microsoft\\Windows NT\\CurrentVersion\\OEM\0".encode_utf16().collect();
        let value: Vec<u16> = "ConsoleMode\0".encode_utf16().collect();
        let mut data = [0u8; 4];
        let mut size = 4u32;
        let get = |flags: u32, data: *mut u8, size: *mut u32| unsafe {
            RegGetValueW(key, oem.as_ptr(), value.as_ptr(), flags, std::ptr::null_mut(), data.cast(), size)
        };
        assert_eq!(get(0xffff, data.as_mut_ptr(), &mut size), FILE_NOT_FOUND);
        assert_eq!(get(0x18, std::ptr::null_mut(), &mut size), FILE_NOT_FOUND, "the size alone");
        assert_eq!(get(0xffff, data.as_mut_ptr(), std::ptr::null_mut()), INVALID_PARAMETER, "data, no size");
        assert_eq!(get(0x4, data.as_mut_ptr(), &mut size), INVALID_PARAMETER, "EXPAND_SZ to expand");
        assert_eq!(get(0x1000_0004, data.as_mut_ptr(), &mut size), FILE_NOT_FOUND, "EXPAND_SZ, NOEXPAND");
        assert_eq!(get(0x3_ffff, data.as_mut_ptr(), &mut size), INVALID_PARAMETER, "both WOW64 views");

        let family: Vec<u16> = "Microsoft.GamingServices_8wekyb3d8bbwe\0".encode_utf16().collect();
        let (mut count, mut len) = (7u32, 9u32);
        let packages = |family: *const u16, count: *mut u32, len: *mut u32| unsafe {
            GetPackagesByPackageFamily(family, count, std::ptr::null_mut(), len, std::ptr::null_mut())
        };
        assert_eq!(packages(family.as_ptr(), &mut count, &mut len), 0);
        assert_eq!((count, len), (0, 0), "no package installed");
        assert_eq!(packages(family.as_ptr(), std::ptr::null_mut(), &mut len), INVALID_PARAMETER);
        assert_eq!(packages(family.as_ptr(), &mut count, std::ptr::null_mut()), INVALID_PARAMETER);
        (count, len) = (7, 9);
        assert_eq!(packages(std::ptr::null(), &mut count, &mut len), 0, "Wine reads no family name");

        assert_eq!(pengvin_win32::loader::RtlDllShutdownInProgress(), 0);
    }

    #[test]
    fn get_proc_address_on_vulkan_1_answers_vk_thunk_only() {
        let vulkan = system_module("vulkan-1.dll").expect("vulkan-1.dll is claimed");
        assert_eq!(system_module("VULKAN-1.DLL"), Some(vulkan));
        let none = |_: &str, _: &str| None;
        assert_eq!(
            proc_address(vulkan, "vkGetInstanceProcAddr", &none),
            Some(pengvin_win32::vk_thunk::instance_proc_addr())
        );
        for name in ["malloc", "getenv_s", "CreateFileW", "vkNoSuchCommand"] {
            assert_eq!(proc_address(vulkan, name, &none), None, "vulkan-1.dll!{name}");
        }
    }

    #[test]
    fn get_proc_address_on_user32_answers_the_windows_calls_only() {
        let user32 = system_module("user32.dll").expect("user32.dll is claimed");
        let none = |_: &str, _: &str| None;
        assert_eq!(
            proc_address(user32, "GetClientRect", &none),
            Some(pengvin_win32::window::GetClientRect as *const () as usize)
        );
        for name in ["MessageBoxW", "GetActiveWindow", "GetWindowRect", "malloc", "CreateFileW"] {
            assert_eq!(proc_address(user32, name, &none), None, "user32.dll!{name}");
        }
    }

    #[test]
    fn dir64_relocations_land_on_unaligned_targets() {
        let mut image = [0u8; 32];
        image[3..11].copy_from_slice(&0x1_4000_1000u64.to_le_bytes());
        image[17..25].copy_from_slice(&0x1_4000_2000u64.to_le_bytes());
        let mut blocks = Vec::new();
        blocks.extend_from_slice(&0u32.to_le_bytes());
        blocks.extend_from_slice(&16u32.to_le_bytes());
        for entry in [(10u16 << 12) | 3, (10 << 12) | 17, 0, 0] {
            blocks.extend_from_slice(&entry.to_le_bytes());
        }
        unsafe { relocate(image.as_mut_ptr(), &blocks, 0x10_0000) };
        assert_eq!(u64::from_le_bytes(image[3..11].try_into().unwrap()), 0x1_4010_1000);
        assert_eq!(u64::from_le_bytes(image[17..25].try_into().unwrap()), 0x1_4010_2000);
        assert!(image[..3].iter().chain(&image[11..17]).chain(&image[25..]).all(|&b| b == 0));
    }
}
