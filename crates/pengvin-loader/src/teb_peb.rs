use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use pengvin_probe::Mutex;

use anyhow::Result;
use libc::{SYS_arch_prctl, c_int, c_long, syscall};

use pengvin_pe::ImageInfo;

const ARCH_SET_GS: c_int = 0x1001;

const TEB_SIZE: usize = 0x2000;
const PEB_SIZE: usize = 0x2000;

pub const DLL_PROCESS_ATTACH: u32 = 1;
pub const DLL_THREAD_ATTACH: u32 = 2;
pub const DLL_THREAD_DETACH: u32 = 3;

type TlsCallback = unsafe extern "win64" fn(module: *mut c_void, reason: u32, reserved: *mut c_void);

type DllMain = unsafe extern "win64" fn(module: usize, reason: u32, reserved: usize) -> i32;

#[derive(Debug, Clone, Copy)]
struct TlsTemplate {
    start: usize,
    len: usize,
    zero_fill: usize,
}

#[derive(Debug)]
struct Module {
    base: usize,
    callbacks: Vec<usize>,
    entry: usize,
    has_tls: bool,
    quiet: AtomicBool,
    attached: AtomicBool,
}

#[derive(Debug)]
struct Process {
    peb: usize,
    modules: RwLock<Vec<Arc<Module>>>,
    /// TLS index -> template. Held for reading while a thread makes its blocks, for writing
    /// while a later image's index is given a block in every live thread.
    tls: RwLock<Vec<TlsTemplate>>,
}

static PROCESS: OnceLock<Process> = OnceLock::new();

struct Live {
    teb: usize,
    tls_array: usize,
    later: Vec<(usize, usize)>,
}

static LIVE: Mutex<Vec<Live>> = Mutex::new(Vec::new());

impl Process {
    fn modules(&self) -> Vec<Arc<Module>> {
        self.modules.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

thread_local! {
    static TEB: Cell<usize> = const { Cell::new(0) };
    static LAST_ERROR: Cell<u32> = const { Cell::new(0) };
    static N04_TEB: Cell<Option<TebPeb>> = const { Cell::new(None) };
    static HOST_STACK: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

const TLS_SLOTS: usize = 512;

fn tls_block(t: &TlsTemplate) -> Result<(*mut u8, usize)> {
    let len = (t.len + t.zero_fill).max(1).next_multiple_of(4096);
    let block = map(len, "TLS block")?;
    // SAFETY: the template lies in its image; the block is at least `len` bytes.
    unsafe { ptr::copy_nonoverlapping(t.start as *const u8, block, t.len) };
    Ok((block, len))
}

fn map(len: usize, what: &str) -> Result<*mut u8> {
    // SAFETY: a fresh anonymous mapping.
    let p = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        anyhow::bail!("failed to allocate {what}: {}", std::io::Error::last_os_error());
    }
    Ok(p.cast())
}

/// # Safety
/// `base` is the mapped, relocated image `info` describes, still writable.
unsafe fn read_tls(base: usize, info: &ImageInfo, index_value: u32) -> (Option<TlsTemplate>, Vec<usize>) {
    let Some(tls) = &info.tls else {
        return (None, Vec::new());
    };
    let dir = (base + tls.directory_rva as usize) as *const u64;
    // SAFETY: the caller's contract; the directory is 40 bytes inside the image.
    unsafe {
        let start = dir.read_unaligned() as usize;
        let end = dir.add(1).read_unaligned() as usize;
        let index = dir.add(2).read_unaligned() as usize;
        let callbacks = dir.add(3).read_unaligned() as usize;
        let zero_fill = (dir.add(4) as *const u32).read_unaligned() as usize;
        if index != 0 {
            (index as *mut u32).write_unaligned(index_value);
        }
        let mut list = Vec::new();
        if callbacks != 0 {
            let mut at = callbacks as *const u64;
            while *at != 0 {
                list.push(*at as usize);
                at = at.add(1);
            }
        }
        (
            Some(TlsTemplate {
                start,
                len: end.saturating_sub(start),
                zero_fill,
            }),
            list,
        )
    }
}

/// # Safety
/// Each `(base, info)` is a mapped, relocated image, its imports bound and still writable;
/// called once, before any title code runs.
pub unsafe fn set_up_process(images: &[(usize, &ImageInfo)]) -> Result<()> {
    let Some(&(main_base, _)) = images.first() else {
        anyhow::bail!("no executable to set the process up for");
    };
    let peb = map(PEB_SIZE, "PEB")?;
    // SAFETY: a fresh zeroed mapping, as large as the PEB fields written.
    unsafe { (*(peb as *mut Peb)).image_base = main_base as u64 };
    let mut modules = Vec::new();
    let mut templates = Vec::new();
    for (i, &(base, info)) in images.iter().enumerate() {
        // SAFETY: the caller's contract.
        let (tls, callbacks) = unsafe { read_tls(base, info, templates.len() as u32) };
        if let Some(t) = tls {
            templates.push(t);
        }
        let entry = match (i, info.entry_rva) {
            (0, _) | (_, 0) => 0,
            (_, rva) => base + rva as usize,
        };
        modules.push(Arc::new(Module {
            base,
            callbacks,
            entry,
            has_tls: info.tls.is_some(),
            quiet: AtomicBool::new(false),
            attached: AtomicBool::new(false),
        }));
    }
    let process = Process {
        peb: peb as usize,
        modules: RwLock::new(modules),
        tls: RwLock::new(templates),
    };
    if PROCESS.set(process).is_err() {
        anyhow::bail!("the native process is set up once");
    }
    pengvin_win32::thread::register_last_error_hooks(Some(pengvin_win32::thread::LastErrorHooks {
        get: last_error,
        set: set_last_error,
    }));
    pengvin_win32::thread::register_thread_hooks(Some(pengvin_win32::thread::ThreadHooks {
        on_thread_start,
        on_thread_exit,
    }));
    Ok(())
}

/// # Safety
/// `base` is the mapped, relocated image `info` describes, its imports bound and still writable;
/// none of its code has run.
pub unsafe fn add_image(base: usize, info: &ImageInfo) -> Result<()> {
    let Some(p) = PROCESS.get() else {
        anyhow::bail!("no native process: set_up_process first");
    };
    let callbacks = {
        let mut tls = p.tls.write().unwrap_or_else(|e| e.into_inner());
        let index = tls.len();
        if info.tls.is_some() && index >= TLS_SLOTS {
            anyhow::bail!("no TLS index left: {TLS_SLOTS} images have static TLS");
        }
        // SAFETY: the caller's contract.
        let (template, callbacks) = unsafe { read_tls(base, info, index as u32) };
        if let Some(t) = template {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            for thread in live.iter_mut() {
                let (block, len) = tls_block(&t)?;
                // SAFETY: the thread's array holds `TLS_SLOTS` slots; it reads slot `index` only
                // in code of this image, which has not run.
                unsafe { (thread.tls_array as *mut usize).add(index).write(block as usize) };
                thread.later.push((block as usize, len));
            }
            tls.push(t);
        }
        callbacks
    };
    p.modules.write().unwrap_or_else(|e| e.into_inner()).push(Arc::new(Module {
        base,
        callbacks,
        entry: match info.entry_rva {
            0 => 0,
            rva => base + rva as usize,
        },
        has_tls: info.tls.is_some(),
        quiet: AtomicBool::new(false),
        attached: AtomicBool::new(false),
    }));
    Ok(())
}

pub fn forget_image(base: usize) {
    if let Some(p) = PROCESS.get() {
        p.modules.write().unwrap_or_else(|e| e.into_inner()).retain(|m| m.base != base);
    }
}

pub fn tls_summary() -> (usize, usize) {
    PROCESS.get().map_or((0, 0), |p| {
        let tls = p.tls.read().unwrap_or_else(|e| e.into_inner()).len();
        (tls, p.modules().iter().map(|m| m.callbacks.len()).sum())
    })
}

pub fn run_module_tls_callbacks(base: usize, reason: u32) {
    let Some(p) = PROCESS.get() else {
        return;
    };
    for m in p.modules().iter().filter(|m| m.base == base) {
        for &cb in &m.callbacks {
            // SAFETY: a callback the image lists, its imports bound; this thread has a TEB.
            let cb: TlsCallback = unsafe { std::mem::transmute(cb) };
            // SAFETY: as above: `cb` is a TLS callback of a registered image (mapped, imports bound, by
            // `set_up_process`'s or `add_image`'s contract), called with its base as Windows does.
            unsafe { cb(m.base as *mut c_void, reason, ptr::null_mut()) };
        }
    }
}

pub fn notify_thread(reason: u32) {
    let Some(p) = PROCESS.get() else {
        return;
    };
    let modules = p.modules();
    let dlls: Vec<&Arc<Module>> = match reason {
        DLL_THREAD_DETACH => modules.iter().skip(1).rev().collect(),
        _ => modules.iter().skip(1).collect(),
    };
    for m in dlls.into_iter().filter(|m| m.attached.load(Ordering::Acquire)) {
        run_module_tls_callbacks(m.base, reason);
        if m.entry != 0 && !m.quiet.load(Ordering::Acquire) {
            // SAFETY: `m.entry` is the nonzero entry point of a registered image (mapped, imports bound, by
            // the registering contract), a win64 DllMain; a usize and a fn pointer share a layout.
            let dll_main: DllMain = unsafe { std::mem::transmute(m.entry) };
            // SAFETY: as above, the image's DllMain, called with its base and `reason` as Windows does.
            unsafe { dll_main(m.base, reason, 0) };
        }
    }
    if let Some(exe) = modules.first().filter(|m| m.attached.load(Ordering::Acquire)) {
        run_module_tls_callbacks(exe.base, reason);
    }
}

pub fn module_attached(base: usize) {
    if let Some(m) = PROCESS.get().and_then(|p| p.modules().into_iter().find(|m| m.base == base)) {
        m.attached.store(true, Ordering::Release);
    }
}

pub fn quiet_thread_calls(base: usize) -> Option<bool> {
    let m = PROCESS.get()?.modules().into_iter().find(|m| m.base == base)?;
    if m.has_tls {
        return Some(false);
    }
    m.quiet.store(true, Ordering::Release);
    Some(true)
}

fn last_error() -> u32 {
    match TEB.with(Cell::get) {
        0 => LAST_ERROR.with(Cell::get),
        // SAFETY: this thread's live TEB.
        teb => unsafe { (*(teb as *const Teb)).last_error },
    }
}

fn set_last_error(code: u32) {
    match TEB.with(Cell::get) {
        0 => LAST_ERROR.with(|e| e.set(code)),
        // SAFETY: this thread's live TEB.
        teb => unsafe { (*(teb as *mut Teb)).last_error = code },
    }
}

/// This thread's stack, low end and high end, from its TEB, if it has one. No lock and no
/// allocation, so a signal handler may ask.
pub(crate) fn teb_stack() -> Option<(usize, usize)> {
    let teb = TEB.try_with(Cell::get).ok().filter(|&t| t != 0)?;
    // SAFETY: this thread's live TEB.
    let teb = unsafe { &*(teb as *const Teb) };
    Some((teb.stack_limit as usize, teb.stack_base as usize))
}

pub(crate) fn stack_range() -> Option<(usize, usize)> {
    teb_stack().or_else(|| {
        HOST_STACK.with(|known| {
            if known.get().is_none() {
                known.set(pthread_stack());
            }
            known.get()
        })
    })
}

fn pthread_stack() -> Option<(usize, usize)> {
    pengvin_linux::sys::stack().ok().map(|stack| (stack.start, stack.end))
}

extern "win64" fn get_last_error_export() -> u32 {
    last_error()
}

extern "win64" fn set_last_error_export(code: u32) {
    set_last_error(code);
}

pub(crate) fn last_error_export(function: &str) -> Option<*const c_void> {
    match function {
        "GetLastError" => Some(get_last_error_export as *const c_void),
        "SetLastError" => Some(set_last_error_export as *const c_void),
        _ => None,
    }
}

fn on_thread_start(tid: u32, stack_low: usize, stack_high: usize) {
    match TebPeb::enter_with_tid(tid, stack_low, stack_high) {
        Ok(teb) => {
            N04_TEB.with(|t| t.set(Some(teb)));
            notify_thread(DLL_THREAD_ATTACH);
        }
        Err(e) => {
            tracing::error!(tid, "no TEB for this thread: {e:#}");
            pengvin_win32::thread::clear_gs();
        }
    }
}

fn on_thread_exit(_tid: u32, _exit_code: u32) {
    if TEB.with(Cell::get) != 0 {
        notify_thread(DLL_THREAD_DETACH);
    }
    N04_TEB.with(|t| drop(t.take()));
}

#[derive(Debug)]
pub struct TebPeb {
    teb_base: *mut u8,
    tls_blocks: Vec<(*mut u8, usize)>,
    tls_array: *mut u8,
}

impl TebPeb {
    pub fn enter(stack_low: usize, stack_high: usize) -> Result<Self> {
        Self::enter_with_tid(pengvin_linux::thread::tid(), stack_low, stack_high)
    }

    fn enter_with_tid(tid: u32, stack_low: usize, stack_high: usize) -> Result<Self> {
        let Some(process) = PROCESS.get() else {
            anyhow::bail!("no native process: set_up_process first");
        };
        let teb_base = map(TEB_SIZE, "TEB")?;
        let tls_array = map(TLS_SLOTS * 8, "TLS array")?;
        let mut tls_blocks = Vec::new();
        // Held until the thread is live, so a later image's index reaches it either way.
        let tls = process.tls.read().unwrap_or_else(|e| e.into_inner());
        for (index, t) in tls.iter().enumerate() {
            let (block, len) = tls_block(t)?;
            // SAFETY: the array holds `TLS_SLOTS` slots.
            unsafe { (tls_array as *mut usize).add(index).write(block as usize) };
            tls_blocks.push((block, len));
        }
        let teb = teb_base as *mut Teb;
        // SAFETY: a fresh zeroed mapping as large as the TEB.
        unsafe {
            (*teb).stack_base = stack_high as *mut u8;
            (*teb).stack_limit = stack_low as *mut u8;
            (*teb).self_ptr = teb_base;
            (*teb).process_id = std::process::id() as usize;
            (*teb).thread_id = tid as usize;
            (*teb).tls_pointer = tls_array;
            (*teb).peb = process.peb as *mut u8;
            (*teb).last_error = 0;
        }
        // SAFETY: points GS at this thread's TEB.
        let res = unsafe { syscall(SYS_arch_prctl, ARCH_SET_GS as c_long, teb_base as c_long) };
        if res != 0 {
            anyhow::bail!("arch_prctl(ARCH_SET_GS) failed: {}", std::io::Error::last_os_error());
        }
        TEB.with(|t| t.set(teb_base as usize));
        crate::table_copies::lane_taken(teb_base as usize);
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(Live {
            teb: teb_base as usize,
            tls_array: tls_array as usize,
            later: Vec::new(),
        });
        drop(tls);
        Ok(Self {
            teb_base,
            tls_blocks,
            tls_array,
        })
    }

    pub fn teb_base(&self) -> *mut u8 {
        self.teb_base
    }

    pub fn peb_base(&self) -> *mut u8 {
        PROCESS.get().map_or(ptr::null_mut(), |p| p.peb as *mut u8)
    }
}

impl Drop for TebPeb {
    fn drop(&mut self) {
        TEB.with(|t| t.set(0));
        crate::table_copies::lane_given(self.teb_base as usize);
        let later = {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let at = live.iter().position(|l| l.teb == self.teb_base as usize);
            at.map(|i| live.swap_remove(i).later).unwrap_or_default()
        };
        // SAFETY: clears this thread's GS base, then frees what only this thread used.
        unsafe {
            syscall(SYS_arch_prctl, ARCH_SET_GS as c_long, 0);
            libc::munmap(self.teb_base.cast(), TEB_SIZE);
            libc::munmap(self.tls_array.cast(), TLS_SLOTS * 8);
            for &(block, len) in &self.tls_blocks {
                libc::munmap(block.cast(), len);
            }
            for &(block, len) in &later {
                libc::munmap(block as *mut c_void, len);
            }
        }
    }
}

#[repr(C)]
struct Teb {
    _exception_list: *mut u8,    // 0x00 - NtTib.ExceptionList
    stack_base: *mut u8,         // 0x08 - NtTib.StackBase (the stack's high end)
    stack_limit: *mut u8,        // 0x10 - NtTib.StackLimit
    _nt_tib_rest: [u8; 0x18],    // 0x18-0x2F
    self_ptr: *mut u8,           // 0x30 - NtTib.Self pointer
    _environment: *mut u8,       // 0x38 - EnvironmentPointer
    process_id: usize,           // 0x40 - ClientId.UniqueProcess
    thread_id: usize,            // 0x48 - ClientId.UniqueThread
    _active_rpc_handle: *mut u8, // 0x50
    tls_pointer: *mut u8,        // 0x58 - ThreadLocalStoragePointer
    peb: *mut u8,                // 0x60 - ProcessEnvironmentBlock (PEB)
    last_error: u32,             // 0x68 - LastErrorValue
    _pad2: [u8; 0x4],            // 0x6C
}

#[repr(C)]
struct Peb {
    _pad1: [u8; 0x10],           // 0x00-0x0F
    image_base: u64,             // 0x10 - ImageBaseAddress
    ldr: *mut u8,                // 0x18 - Ldr
    process_parameters: *mut u8, // 0x20 - ProcessParameters
    subsystem_data: *mut u8,     // 0x28 - SubSystemData
    process_heap: *mut u8,       // 0x30 - ProcessHeap
    fast_peb_lock: *mut u8,      // 0x38 - FastPebLock
    atl_thunk_slist: *mut u8,    // 0x40 - AtlThunkSListPtr
    ifeo_key: *mut u8,           // 0x48 - IFEOKey
    cross_process_flags: u32,    // 0x50 - CrossProcessFlags
    _pad2: [u8; 4],              // 0x54
    kernel_callback_table: *mut u8, // 0x58 - KernelCallbackTable
}

const _: () = {
    assert!(std::mem::offset_of!(Teb, stack_base) == 0x08);
    assert!(std::mem::offset_of!(Teb, stack_limit) == 0x10);
    assert!(std::mem::offset_of!(Teb, process_id) == 0x40);
    assert!(std::mem::offset_of!(Teb, thread_id) == 0x48);
    assert!(std::mem::offset_of!(Teb, self_ptr) == 0x30);
    assert!(std::mem::offset_of!(Teb, tls_pointer) == 0x58);
    assert!(std::mem::offset_of!(Teb, peb) == 0x60);
    assert!(std::mem::offset_of!(Teb, last_error) == 0x68);
    assert!(std::mem::offset_of!(Peb, image_base) == 0x10);
    assert!(std::mem::offset_of!(Peb, ldr) == 0x18);
    assert!(std::mem::offset_of!(Peb, process_parameters) == 0x20);
    assert!(std::mem::offset_of!(Peb, process_heap) == 0x30);
    assert!(std::mem::offset_of!(Peb, kernel_callback_table) == 0x58);
};

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pengvin_probe::Mutex;
    use std::sync::mpsc::channel;

    const CHILD: &str = "own-process";

    pub(crate) fn in_own_process(test: &str, body: fn()) {
        if std::env::args().any(|a| a == CHILD) {
            body();
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--nocapture", "--test-threads=1", CHILD])
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }

    static EVENTS: Mutex<Vec<(&str, u32, i32)>> = Mutex::new(Vec::new());

    fn tid() -> i32 {
        pengvin_linux::thread::tid() as i32
    }

    fn note(who: &'static str, reason: u32) {
        let tid = tid();
        EVENTS.lock().unwrap().push((who, reason, tid));
    }

    extern "win64" fn dll_main(_: usize, reason: u32, _: usize) -> i32 {
        note("dll", reason);
        1
    }

    extern "win64" fn exe_tls(_: *mut c_void, reason: u32, _: *mut c_void) {
        note("exe", reason);
    }

    pub(crate) fn bare_info(exports: Vec<pengvin_pe::ExportInfo>) -> ImageInfo {
        ImageInfo {
            exports,
            ..info(0, None)
        }
    }

    fn info(entry_rva: u32, tls: Option<TlsInfo>) -> ImageInfo {
        ImageInfo {
            machine: 0x8664,
            characteristics: 0,
            timestamp: 0,
            subsystem: 0,
            dll_characteristics: 0,
            image_base: 0,
            size_of_image: 0,
            entry_rva,
            stack_reserve: 0,
            stack_commit: 0,
            sections: Vec::new(),
            imports: Vec::new(),
            delay_imports: Vec::new(),
            exports: Vec::new(),
            tls,
            has_relocations: false,
            has_exception_table: false,
            has_load_config: false,
            codeview: None,
        }
    }

    use pengvin_pe::TlsInfo;

    fn gs_base() -> usize {
        let mut base = 0usize;
        // SAFETY: `ARCH_GET_GS` (0x1004) writes the gs base to `base`, a writable usize.
        unsafe { syscall(SYS_arch_prctl, 0x1004 as c_long, &mut base as *mut usize) };
        base
    }

    fn teb_self() -> usize {
        let at: usize;
        // SAFETY: called only on title threads, whose gs base is their TEB (self pointer at +0x30).
        unsafe { std::arch::asm!("mov {}, gs:[0x30]", out(reg) at) };
        at
    }

    fn tls_bytes() -> [u8; 8] {
        let array: usize;
        // SAFETY: as above, on a title thread gs is its TEB, whose +0x58 is its TLS array pointer.
        unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array) };
        // SAFETY: the title thread's TLS array; its slot 0 is the exe's block (the exe took index 0).
        let block = unsafe { *(array as *const usize) };
        // SAFETY: the exe's block, a copy of the 8-byte `TEMPLATE`.
        unsafe { *(block as *const [u8; 8]) }
    }

    static TEMPLATE: [u8; 8] = *b"tls-data";

    fn set_up() -> (usize, usize) {
        let index = Box::leak(Box::new(0xffff_u32)) as *mut u32 as u64;
        let callbacks = Box::leak(Box::new([exe_tls as *const () as u64, 0])).as_ptr() as u64;
        let start = TEMPLATE.as_ptr() as u64;
        let directory = Box::leak(Box::new([start, start + 8, index, callbacks, 0, 0]));
        let exe_base = directory.as_ptr() as usize;
        let exe = info(
            0x10,
            Some(TlsInfo {
                directory_rva: 0,
                callbacks_va: 0,
                callback_rvas: Vec::new(),
            }),
        );
        let dll_base = (dll_main as *const () as usize) - 0x1000;
        let dll = info(0x1000, None);
        // SAFETY: the images are made to hold all `set_up_process` reads: the exe's TLS directory at its
        // base (leaked, naming the leaked template, index and callbacks) and the DLL's entry,
        // `dll_main`; this test, run alone in its own process, calls it once.
        unsafe { set_up_process(&[(exe_base, &exe), (dll_base, &dll)]).unwrap() };
        (exe_base, dll_base)
    }

    fn events_of(tid: i32) -> Vec<(&'static str, u32)> {
        EVENTS
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.2 == tid)
            .map(|e| (e.0, e.1))
            .collect()
    }

    fn host_threads_that_call_the_title_run_on_their_own_teb() {
        let (exe_base, dll_base) = set_up();
        let early = pengvin_win32::thread::spawn_title_thread("title thread", 0, tid);
        let early_tid = early.unwrap().join().unwrap().unwrap();
        assert_eq!(events_of(early_tid), vec![], "no image is attached yet");
        module_attached(dll_base);
        let dll_only = pengvin_win32::thread::spawn_title_thread("title thread", 0, tid);
        let dll_only_tid = dll_only.unwrap().join().unwrap().unwrap();
        assert_eq!(
            events_of(dll_only_tid),
            vec![("dll", DLL_THREAD_ATTACH), ("dll", DLL_THREAD_DETACH)],
            "the exe's callbacks wait for its own attach"
        );
        module_attached(exe_base);
        let (go, wait) = channel::<()>();
        let parent = pengvin_win32::thread::spawn_title_thread("title thread", 0, move || {
            let mine = gs_base();
            assert_ne!(mine, 0);
            assert_eq!(teb_self(), mine);
            assert_eq!(&tls_bytes(), b"tls-data");
            let inherited = std::thread::spawn(gs_base).join().unwrap();
            let (entered, started) = channel();
            let child = pengvin_win32::thread::spawn_title_thread("title thread", 0, move || {
                entered.send(gs_base()).unwrap();
                wait.recv().unwrap();
                (tid(), gs_base(), teb_self(), tls_bytes())
            })
            .unwrap();
            assert_ne!(started.recv().unwrap(), mine, "the child has a TEB of its own while its parent runs");
            (tid(), mine, inherited, child)
        })
        .unwrap();
        let (parent_tid, parent_gs, inherited, child) = parent.join().unwrap().unwrap();
        assert_eq!(inherited, parent_gs, "a plain std thread keeps its parent's GS base");
        go.send(()).unwrap();
        let (child_tid, child_gs, child_self, child_tls) = child.join().unwrap().unwrap();
        assert_eq!(child_self, child_gs, "the child reads its own TEB after its parent's is gone");
        assert_eq!(&child_tls, b"tls-data");
        let attach_then_detach = vec![
            ("dll", DLL_THREAD_ATTACH),
            ("exe", DLL_THREAD_ATTACH),
            ("dll", DLL_THREAD_DETACH),
            ("exe", DLL_THREAD_DETACH),
        ];
        assert_eq!(events_of(parent_tid), attach_then_detach);
        assert_eq!(events_of(child_tid), attach_then_detach);

        assert_eq!(quiet_thread_calls(exe_base), Some(false), "an image with static TLS");
        assert_eq!(quiet_thread_calls(dll_base), Some(true));
        assert_eq!(quiet_thread_calls(1), None);
        let quiet = pengvin_win32::thread::spawn_title_thread("title thread", 0, tid);
        let quiet_tid = quiet.unwrap().join().unwrap().unwrap();
        assert_eq!(
            events_of(quiet_tid),
            vec![("exe", DLL_THREAD_ATTACH), ("exe", DLL_THREAD_DETACH)]
        );
    }

    #[test]
    fn host_threads_get_their_own_teb_and_thread_notices() {
        in_own_process(
            "teb_peb::tests::host_threads_get_their_own_teb_and_thread_notices",
            host_threads_that_call_the_title_run_on_their_own_teb,
        );
    }
}
