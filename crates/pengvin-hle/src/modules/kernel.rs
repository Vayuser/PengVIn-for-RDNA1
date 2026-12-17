#![allow(non_snake_case)]

use std::ffi::{CStr, c_char, c_void};

use crate::{HleModule, HostPolicy, hle_export, registry, runtime};

/// `GetModuleHandleW(NULL)` must return the title's image, not our exe.
pub(crate) extern "win64" fn GetModuleHandleW(name: *const u16) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&wide(name), false).unwrap_or_else(|| host::get_module_handle_w(name))
}

pub(crate) extern "win64" fn GetModuleHandleA(name: *const u8) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&narrow(name), false).unwrap_or_else(|| host::get_module_handle_a(name))
}

fn narrow(text: *const u8) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe { CStr::from_ptr(text.cast()) }
        .to_string_lossy()
        .into_owned()
}

fn wide(text: *const u16) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

pub(crate) extern "win64" fn GetModuleFileNameW(
    module: *mut c_void,
    out: *mut u16,
    size: u32,
) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_w(module, out, size);
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    copy_truncated(&wide, title_buffer(out, size))
}

pub(crate) extern "win64" fn GetModuleFileNameA(
    module: *mut c_void,
    out: *mut u8,
    size: u32,
) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_a(module, out, size);
    };
    copy_truncated(path.as_bytes(), title_buffer(out, size))
}

fn title_buffer<'a, T>(out: *mut T, size: u32) -> &'a mut [T] {
    if out.is_null() {
        return &mut [];
    }
    // SAFETY: the title passes a buffer of `size` elements.
    unsafe { std::slice::from_raw_parts_mut(out, size as usize) }
}

fn title_path(module: *mut c_void) -> Option<String> {
    let base = if module.is_null() {
        runtime::main_image()?
    } else {
        module as usize
    };
    Some(pengvin_win32::fs::host_to_win_path(&runtime::image_path(base)?))
}

fn copy_truncated<T: Copy + Default>(text: &[T], out: &mut [T]) -> u32 {
    let Some(room) = out.len().checked_sub(1) else {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    };
    let n = text.len().min(room);
    out[..n].copy_from_slice(&text[..n]);
    out[n] = T::default();
    if n < text.len() {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return out.len() as u32;
    }
    n as u32
}

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

pub(crate) extern "win64" fn LoadLibraryExA(
    name: *const u8,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if !name.is_null()
        && let Some(handle) = find_module(&narrow(name), runs_code(flags))
    {
        return handle;
    }
    host::load_library_ex_a(name, file, flags)
}

pub(crate) extern "win64" fn LoadLibraryExW(
    name: *const u16,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if !name.is_null()
        && let Some(handle) = find_module(&wide(name), runs_code(flags))
    {
        return handle;
    }
    host::load_library_ex_w(name, file, flags)
}

fn runs_code(flags: u32) -> bool {
    flags & (0x1 | 0x2 | 0x20 | 0x40) == 0
}

pub(crate) extern "win64" fn LoadLibraryA(name: *const u8) -> *mut c_void {
    LoadLibraryExA(name, std::ptr::null_mut(), 0)
}

pub(crate) extern "win64" fn LoadLibraryW(name: *const u16) -> *mut c_void {
    LoadLibraryExW(name, std::ptr::null_mut(), 0)
}

pub(crate) extern "win64" fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void {
    let module = if module.is_null() {
        runtime::main_image().unwrap_or(0) as *mut c_void
    } else {
        module
    };
    let Some(m) = registry().iter().find(|m| handle(m) == module) else {
        return host_override(module, name).unwrap_or_else(|| host::get_proc_address(module, name));
    };
    // Values below 0x10000 are ordinals; we export by name only.
    if (name as usize) < 0x1_0000 {
        tracing::warn!(
            module = m.name,
            ordinal = name as usize,
            "GetProcAddress by ordinal"
        );
        host::set_last_error(ERROR_PROC_NOT_FOUND);
        return std::ptr::null_mut();
    }
    // SAFETY: not an ordinal, so the title passes a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy();
    match m.exports.iter().find(|e| e.name == name) {
        Some(e) => e.address as *mut c_void,
        None => {
            tracing::warn!(module = m.name, %name, "GetProcAddress: not implemented");
            host::set_last_error(ERROR_PROC_NOT_FOUND);
            std::ptr::null_mut()
        }
    }
}

/// Overrides win at import binding: a title that looks a function up by name must not get past the network guard or path rewriting.
fn host_override(module: *mut c_void, name: *const u8) -> Option<*mut c_void> {
    if module.is_null() || runtime::image_path(module as usize).is_some() {
        return None;
    }
    let symbol = if (name as usize) < 0x1_0000 {
        format!("#{}", name as usize)
    } else {
        narrow(name)
    };
    let mut path = [0u16; 260];
    let len = host::get_module_file_name_w(module, path.as_mut_ptr(), path.len() as u32) as usize;
    let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
    let file = path.rsplit('\\').next()?;
    crate::registry::lookup(file, &symbol).map(|address| address as *mut c_void)
}

/// Pseudo modules and title images stay loaded: `LoadLibrary` took no reference, so the host's count must not drop.
pub(crate) extern "win64" fn FreeLibrary(module: *mut c_void) -> i32 {
    if registry().iter().any(|m| handle(m) == module)
        || runtime::image_path(module as usize).is_some()
    {
        return 1;
    }
    host::free_library(module)
}

pub(crate) extern "win64" fn DisableThreadLibraryCalls(module: *mut c_void) -> i32 {
    host::disable_thread_library_calls(module)
}

pub(crate) extern "win64" fn OutputDebugStringA(text: *const u8) {
    if !text.is_null() {
        let text = narrow(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

pub(crate) extern "win64" fn OutputDebugStringW(text: *const u16) {
    if !text.is_null() {
        let text = wide(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

pub(crate) extern "win64" fn exit(code: i32) -> ! {
    tracing::warn!(code, from = %host::callers(), "title exits");
    host::exit(code)
}

pub(crate) extern "win64" fn abort() -> ! {
    tracing::error!(from = %host::callers(), "title aborts");
    host::abort()
}

pub(crate) extern "win64" fn terminate() -> ! {
    tracing::error!(from = %host::callers(), "title calls terminate");
    host::abort()
}

pub(crate) extern "win64" fn _invalid_parameter_noinfo_noreturn() -> ! {
    tracing::error!(from = %host::callers(), "title passed an invalid parameter");
    host::abort()
}

static TITLE_FILTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) extern "win64" fn SetUnhandledExceptionFilter(filter: usize) -> usize {
    host::set_unhandled_exception_filter(report_unhandled);
    TITLE_FILTER.swap(filter, std::sync::atomic::Ordering::AcqRel)
}

extern "system" fn report_unhandled(info: *const c_void) -> i32 {
    host::report_unhandled(info);
    match TITLE_FILTER.load(std::sync::atomic::Ordering::Acquire) {
        0 => 0,
        filter => {
            type Filter = extern "win64" fn(*const c_void) -> i32;
            // SAFETY: the title registered this filter.
            let filter: Filter = unsafe { std::mem::transmute(filter) };
            filter(info)
        }
    }
}

pub(crate) extern "win64" fn TerminateProcess(process: *mut c_void, code: u32) -> i32 {
    if process as isize == -1 {
        tracing::warn!(code, from = %host::callers(), "title terminates the process");
    }
    host::terminate_process(process, code)
}

/// The pseudo handle of one of our modules: its address, never a real image.
fn handle(m: &HleModule) -> *mut c_void {
    m as *const HleModule as *mut c_void
}

fn find_module(path: &str, load: bool) -> Option<*mut c_void> {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let file = if file.contains('.') {
        file.to_owned()
    } else {
        format!("{file}.dll")
    };
    // Loads go through the title DLL loader first: it waits for a DLL that
    // another thread is still initialising, as the Windows loader lock does.
    if load {
        match runtime::load_title_dll(&file) {
            Ok(Some(base)) => return Some(base as *mut c_void),
            Ok(None) => {}
            Err(error) => {
                tracing::error!(dll = file, %error, "mapping a title DLL failed");
                host::set_last_error(ERROR_MOD_NOT_FOUND);
                return Some(std::ptr::null_mut());
            }
        }
    }
    if let Some(base) = runtime::image_named(&file) {
        return Some(base as *mut c_void);
    }
    let host_dll = HostPolicy::default().allows(&file)
        || (file.eq_ignore_ascii_case("vulkan-1.dll") && super::fidelityfx::xess::requested());
    if !host_dll && let Some(m) = registry().iter().find(|m| m.serves(&file)) {
        if load {
            tracing::info!(dll = file, "loaded as a pseudo module");
        }
        return Some(handle(m));
    }
    if host_dll {
        return None;
    }
    refuse(&file);
    host::set_last_error(ERROR_MOD_NOT_FOUND);
    Some(std::ptr::null_mut())
}

fn refuse(file: &str) {
    static REFUSED: pengvin_probe::Mutex<Vec<String>> = pengvin_probe::Mutex::new(Vec::new());
    let file = file.to_ascii_lowercase();
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if !refused.contains(&file) {
        tracing::warn!(dll = file, "a host DLL outside the host policy: refused");
        refused.push(file);
    }
}

const ERROR_MOD_NOT_FOUND: u32 = 126;
const ERROR_PROC_NOT_FOUND: u32 = 127;
const ERROR_INVALID_HANDLE: u32 = 6;

struct TitleArgv {
    count: std::cell::UnsafeCell<i32>,
    list: std::cell::UnsafeCell<*mut *mut c_char>,
}

// SAFETY: never written here after it was made; the title's C runtime start
// reads it once, on one thread.
unsafe impl Send for TitleArgv {}
// SAFETY: as above.
unsafe impl Sync for TitleArgv {}

fn title_argv(program: &str, args: &[String]) -> TitleArgv {
    let list: Vec<*mut c_char> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .filter_map(|a| std::ffi::CString::new(a).ok())
        .map(std::ffi::CString::into_raw)
        .collect();
    let count = list.len() as i32;
    let list: Box<[*mut c_char]> = list.into_iter().chain(Some(std::ptr::null_mut())).collect();
    TitleArgv {
        count: count.into(),
        list: Box::leak(list).as_mut_ptr().into(),
    }
}

fn argv() -> &'static TitleArgv {
    static ARGV: std::sync::OnceLock<TitleArgv> = std::sync::OnceLock::new();
    ARGV.get_or_init(|| {
        let program = std::env::args_os().next().unwrap_or_default();
        let args = runtime::title_args();
        tracing::info!(?args, "the title's arguments");
        title_argv(&program.to_string_lossy(), args)
    })
}

pub(crate) extern "win64" fn __p___argc() -> *mut i32 {
    argv().count.get()
}

pub(crate) extern "win64" fn __p___argv() -> *mut *mut *mut c_char {
    argv().list.get()
}

pub(crate) extern "win64" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    host::set_thread_priority(thread, priority)
}

const FIRST_COMPLEX: usize = 0x00ff;
const SECOND_COMPLEX: usize = 0xff00;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Sim,
    Render,
}

fn side_of(mask: usize) -> Side {
    if mask & FIRST_COMPLEX == 0 && mask & SECOND_COMPLEX != 0 {
        Side::Render
    } else {
        Side::Sim
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AffinityMode {
    Masked,
    Sides {
        sim: Option<&'static pengvin_linux::cpu::CpuSet>,
        render: Option<&'static pengvin_linux::cpu::CpuSet>,
    },
}

impl AffinityMode {
    fn cpus(&self, side: Side) -> Option<&'static pengvin_linux::cpu::CpuSet> {
        match (*self, side) {
            (AffinityMode::Masked, _) => None,
            (AffinityMode::Sides { sim, .. }, Side::Sim) => sim,
            (AffinityMode::Sides { render, .. }, Side::Render) => render,
        }
    }
}

fn affinity_mode_from(plan: &'static pengvin_gpu::topology::Plan) -> AffinityMode {
    match plan.affinity {
        pengvin_gpu::topology::Affinity::Title => AffinityMode::Masked,
        _ => AffinityMode::Sides {
            sim: plan.sim.as_ref(),
            render: plan.render.as_ref(),
        },
    }
}

fn affinity_mode() -> AffinityMode {
    static MODE: std::sync::OnceLock<AffinityMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let plan = pengvin_gpu::topology::plan();
        tracing::info!("title.affinity: {plan}");
        affinity_mode_from(plan)
    })
}

fn pin_worker_core(
    tid: i32,
    sim: &pengvin_linux::cpu::CpuSet,
) -> Option<&'static pengvin_linux::cpu::CpuSet> {
    use pengvin_linux::{cpu, thread};
    use std::sync::OnceLock;

    const WORKERS: usize = FIRST_COMPLEX.count_ones() as usize;
    static CORES: OnceLock<Option<[cpu::CpuSet; WORKERS]>> = OnceLock::new();
    static OWNERS: pengvin_probe::Mutex<[u32; WORKERS]> = pengvin_probe::Mutex::new([0; WORKERS]);

    let cores = CORES
        .get_or_init(|| {
            let mut cores = Vec::new();
            let mut covered = cpu::CpuSet::new();
            for cpu in cpu::host().0.cpus.iter().filter(|c| sim.contains(c.id)) {
                let pair = cpu.siblings.and(sim);
                if pair.len() != 2 || !pair.contains(cpu.id) {
                    return None;
                }
                if !covered.contains(cpu.id) {
                    if !covered.and(&pair).is_empty() {
                        return None;
                    }
                    covered = covered.or(&pair);
                    cores.push((cpu.highest_perf, pair));
                }
            }
            if covered != *sim || cores.len() != WORKERS {
                return None;
            }
            cores.sort_by_key(|(perf, _)| std::cmp::Reverse(*perf));
            let cores = std::array::from_fn(|i| cores[i].1);
            tracing::info!(
                ?cores,
                "title.affinity: one physical core per simulation worker"
            );
            Some(cores)
        })
        .as_ref()?;
    let tid = if tid == 0 {
        pengvin_win32::thread::GetCurrentThreadId()
    } else {
        tid as u32
    };
    let info = thread::info(tid)?;
    if !matches!(info.class, thread::Class::Title { .. }) {
        return None;
    }
    let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
    let index = owners
        .iter()
        .position(|&owner| owner == tid)
        .or_else(|| owners.iter().position(|&owner| owner == 0))
        .or_else(|| {
            owners.iter().zip(cores).position(|(&owner, core)| {
                match pengvin_linux::sys::affinity(owner as i32) {
                    Ok(mask) => !cpu::CpuSet::from(mask).without(core).is_empty(),
                    Err(err) => err.raw_os_error() == Some(libc::ESRCH),
                }
            })
        })?;
    let core = &cores[index];
    cpu::pin(tid as i32, core).ok()?;
    owners[index] = tid;
    drop(owners);
    tracing::debug!(tid, %core, "title.affinity: simulation worker");
    Some(core)
}

mod affinity_asks {
    use pengvin_probe::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) const KEPT: usize = 16;
    static TOTAL: AtomicU64 = AtomicU64::new(0);
    static SEEN: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

    pub(super) fn note(call: &str, mask: u64, side: super::Side, cpus: Option<&pengvin_linux::cpu::CpuSet>) {
        let total = TOTAL.fetch_add(1, Relaxed) + 1;
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let new = match seen.iter().position(|&(m, _)| m == mask) {
            Some(i) => {
                seen[i].1 += 1;
                false
            }
            None if seen.len() < KEPT => {
                seen.push((mask, 1));
                true
            }
            None => false,
        };
        if new {
            tracing::info!(
                call,
                mask = format_args!("{mask:#x}"),
                ?side,
                cpus = %cpus.map_or_else(|| "unpinned".to_string(), |cpus| cpus.to_string()),
                total,
                "title.affinity: a thread core mask the title asked for"
            );
        }
        if cfg!(feature = "diagnostics") && total.is_power_of_two() && total >= 8 {
            tracing::info!(
                total,
                "title.affinity: thread core masks asked for so far: {}",
                summary(&seen)
            );
        }
    }

    pub(super) fn summary(seen: &[(u64, u64)]) -> String {
        seen.iter()
            .map(|(m, n)| format!("{m:#x} x{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupAffinity {
    pub mask: usize,
    pub group: u16,
    pub reserved: [u16; 3],
}

pub extern "win64" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    set_thread_group_affinity(affinity_mode(), thread, affinity, previous)
}

fn set_thread_group_affinity(
    mode: AffinityMode,
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    if mode == AffinityMode::Masked {
        return host::set_thread_group_affinity(thread, affinity, previous);
    }
    if affinity.is_null() {
        host::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: the title passes a GROUP_AFFINITY.
    let asked = unsafe { affinity.read_unaligned() };
    let Some(had) = move_to_side(mode, "SetThreadGroupAffinity", thread, asked.mask) else {
        return 0;
    };
    if !previous.is_null() {
        // SAFETY: the title passes room for a GROUP_AFFINITY.
        unsafe { previous.write_unaligned(had) };
    }
    1
}

fn move_to_side(mode: AffinityMode, call: &str, thread: *mut c_void, mask: usize) -> Option<GroupAffinity> {
    let mut had = GroupAffinity::default();
    if host::get_thread_group_affinity(thread, &mut had) == 0 {
        return None;
    }
    let side = side_of(mask);
    let cpus = mode.cpus(side);
    let workers = mask == FIRST_COMPLEX && cpus != mode.cpus(Side::Render);
    let applied = match cpus {
        Some(cpus) => Some(host::set_thread_cpus(thread, cpus, workers)?),
        None => None,
    };
    affinity_asks::note(call, mask as u64, side, applied);
    Some(had)
}

pub extern "win64" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    set_thread_affinity_mask(affinity_mode(), thread, mask)
}

fn set_thread_affinity_mask(mode: AffinityMode, thread: *mut c_void, mask: usize) -> usize {
    if mode == AffinityMode::Masked {
        return host::set_thread_affinity_mask(thread, mask);
    }
    move_to_side(mode, "SetThreadAffinityMask", thread, mask).map_or(0, |had| had.mask)
}

const ERROR_INVALID_PARAMETER: u32 = 87;

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "kernel",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-libraryloader-*",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-debug-*",
            "api-ms-win-core-errorhandling-*",
            "api-ms-win-crt-runtime-*",
        ],
        exports: vec![
            hle_export!(__p___argc),
            hle_export!(__p___argv),
            hle_export!(GetModuleHandleW),
            hle_export!(GetModuleHandleA),
            hle_export!(GetModuleFileNameW),
            hle_export!(GetModuleFileNameA),
            hle_export!(LoadLibraryExA),
            hle_export!(LoadLibraryExW),
            hle_export!(LoadLibraryA),
            hle_export!(LoadLibraryW),
            hle_export!(GetProcAddress),
            hle_export!(FreeLibrary),
            hle_export!(DisableThreadLibraryCalls),
            hle_export!(OutputDebugStringA),
            hle_export!(OutputDebugStringW),
            hle_export!(exit),
            hle_export!(abort),
            hle_export!(terminate),
            hle_export!(_invalid_parameter_noinfo_noreturn),
            hle_export!(TerminateProcess),
            hle_export!(SetUnhandledExceptionFilter),
            hle_export!(SetThreadPriority),
            hle_export!(SetThreadGroupAffinity),
            hle_export!(SetThreadAffinityMask),
        ],
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn callers() -> String {
    host::callers()
}

mod host {
    use std::ffi::{CStr, c_void};

    fn system_module(path: &str) -> *mut c_void {
        let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
        let file = if file.contains('.') {
            file.to_owned()
        } else {
            format!("{file}.dll")
        };
        pengvin_loader::system_module(&file).map_or(std::ptr::null_mut(), |h| h as *mut c_void)
    }

    fn system_path(module: *mut c_void) -> Option<String> {
        let path = pengvin_loader::system_module_name(module as usize).map(|n| format!("C:\\Windows\\System32\\{n}"));
        if path.is_none() {
            set_last_error(super::ERROR_MOD_NOT_FOUND);
        }
        path
    }

    pub(super) fn get_module_handle_w(name: *const u16) -> *mut c_void {
        load_system_module(&super::wide(name))
    }

    pub(super) fn get_module_handle_a(name: *const u8) -> *mut c_void {
        load_system_module(&super::narrow(name))
    }

    fn load_system_module(path: &str) -> *mut c_void {
        let handle = system_module(path);
        if handle.is_null() {
            set_last_error(super::ERROR_MOD_NOT_FOUND);
        }
        handle
    }

    pub(super) fn load_library_ex_a(name: *const u8, _: *mut c_void, _: u32) -> *mut c_void {
        if name.is_null() {
            return no_name();
        }
        load_system_module(&super::narrow(name))
    }

    fn no_name() -> *mut c_void {
        set_last_error(super::ERROR_INVALID_PARAMETER);
        std::ptr::null_mut()
    }

    pub(super) fn get_module_file_name_w(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
        let Some(path) = system_path(module) else {
            return 0;
        };
        let wide: Vec<u16> = path.encode_utf16().collect();
        super::copy_truncated(&wide, super::title_buffer(out, size))
    }

    pub(super) fn get_module_file_name_a(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
        let Some(path) = system_path(module) else {
            return 0;
        };
        super::copy_truncated(path.as_bytes(), super::title_buffer(out, size))
    }

    pub(super) fn set_last_error(code: u32) {
        pengvin_win32::thread::set_last_error(code);
    }

    // `GroupAffinity` has `GROUP_AFFINITY`'s layout.

    pub(super) fn set_thread_group_affinity(
        thread: *mut c_void,
        affinity: *const super::GroupAffinity,
        previous: *mut super::GroupAffinity,
    ) -> i32 {
        let mut prev = pengvin_win32::thread::GROUP_AFFINITY {
            Mask: 0,
            Group: 0,
            Reserved: [0; 3],
        };
        let asked = if affinity.is_null() {
            None
        } else {
            // SAFETY: non-null pointer from the title (or test) to a `GroupAffinity`.
            let a = unsafe { affinity.read_unaligned() };
            Some(pengvin_win32::thread::GROUP_AFFINITY {
                Mask: a.mask,
                Group: a.group,
                Reserved: a.reserved,
            })
        };
        let asked_ptr = asked.as_ref().map_or(std::ptr::null(), |a| a as *const _);
        let prev_ptr = if previous.is_null() {
            std::ptr::null_mut()
        } else {
            &raw mut prev
        };
        // SAFETY: `asked_ptr` is null or points to `asked`, `prev_ptr` is null or points to `prev`.
        let ok = unsafe {
            pengvin_win32::thread::SetThreadGroupAffinity(thread, asked_ptr, prev_ptr)
        };
        if ok != 0 && !previous.is_null() {
            // SAFETY: caller guarantees `previous` is writable when non-null.
            unsafe {
                previous.write_unaligned(super::GroupAffinity {
                    mask: prev.Mask,
                    group: prev.Group,
                    reserved: prev.Reserved,
                });
            }
        }
        ok
    }

    pub(super) fn get_thread_group_affinity(
        thread: *mut c_void,
        affinity: &mut super::GroupAffinity,
    ) -> i32 {
        let mut out = pengvin_win32::thread::GROUP_AFFINITY {
            Mask: 0,
            Group: 0,
            Reserved: [0; 3],
        };
        // SAFETY: `out` is a local writable `GROUP_AFFINITY`.
        let ok = unsafe { pengvin_win32::thread::GetThreadGroupAffinity(thread, &raw mut out) };
        if ok != 0 {
            *affinity = super::GroupAffinity {
                mask: out.Mask,
                group: out.Group,
                reserved: out.Reserved,
            };
        }
        ok
    }

    pub(super) fn set_thread_affinity_mask(thread: *mut c_void, mask: usize) -> usize {
        pengvin_win32::thread::SetThreadAffinityMask(thread, mask)
    }

    pub(super) fn set_thread_cpus(
        thread: *mut c_void,
        cpus: &'static pengvin_linux::cpu::CpuSet,
        workers: bool,
    ) -> Option<&'static pengvin_linux::cpu::CpuSet> {
        let Some(tid) = pengvin_win32::thread::linux_tid(thread) else {
            set_last_error(super::ERROR_INVALID_HANDLE);
            return None;
        };
        if workers && let Some(core) = super::pin_worker_core(tid, cpus) {
            return Some(core);
        }
        if pengvin_linux::cpu::pin(tid, cpus).is_err() {
            set_last_error(super::ERROR_INVALID_PARAMETER);
            return None;
        }
        Some(cpus)
    }

    pub(super) fn set_thread_priority(thread: *mut c_void, priority: i32) -> i32 {
        pengvin_win32::thread::SetThreadPriority(thread, priority)
    }

    pub(super) fn load_library_ex_w(name: *const u16, _: *mut c_void, _: u32) -> *mut c_void {
        if name.is_null() {
            return no_name();
        }
        load_system_module(&super::wide(name))
    }

    pub(super) fn get_proc_address(module: *mut c_void, name: *const u8) -> *mut c_void {
        let symbol = if (name as usize) < 0x1_0000 {
            format!("#{}", name as usize)
        } else {
            // SAFETY: not an ordinal, so the title passes a NUL-terminated name.
            unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy().into_owned()
        };
        let first = |dll: &str, symbol: &str| crate::registry::lookup(dll, symbol);
        if let Some(address) = pengvin_loader::proc_address(module as usize, &symbol, &first) {
            return address as *mut c_void;
        }
        let dll = pengvin_loader::system_module_name(module as usize)
            .or_else(|| pengvin_loader::module_at(module as usize).map(|(name, _)| name))
            .unwrap_or_else(|| format!("{module:p}"));
        static MISSED: pengvin_probe::Mutex<Vec<(String, String)>> = pengvin_probe::Mutex::new(Vec::new());
        let mut missed = MISSED.lock().unwrap_or_else(|e| e.into_inner());
        if !missed.iter().any(|(d, n)| *d == dll && *n == symbol) {
            tracing::warn!(%dll, %symbol, "GetProcAddress: nothing answers it natively");
            missed.push((dll, symbol));
        }
        set_last_error(super::ERROR_PROC_NOT_FOUND);
        std::ptr::null_mut()
    }

    pub(super) fn free_library(module: *mut c_void) -> i32 {
        if pengvin_loader::system_module_name(module as usize).is_some() {
            return 1;
        }
        set_last_error(super::ERROR_INVALID_HANDLE);
        0
    }

    pub(super) fn disable_thread_library_calls(module: *mut c_void) -> i32 {
        pengvin_loader::quiet_thread_calls(module as usize).map_or(1, i32::from)
    }

    pub(super) fn exit(code: i32) -> ! {
        crate::modules::audio::census::log();
        std::process::exit(code)
    }

    pub(super) fn abort() -> ! {
        std::process::abort()
    }

    pub(super) fn terminate_process(_: *mut c_void, code: u32) -> i32 {
        crate::modules::audio::census::log();
        std::process::exit(code as i32)
    }

    pub(super) fn set_unhandled_exception_filter(filter: extern "system" fn(*const c_void) -> i32) {
        pengvin_loader::set_unhandled_exception_filter(filter);
    }

    pub(super) fn report_unhandled(info: *const c_void) {
        // SAFETY: the exception pointers the native dispatch passes to the filter.
        unsafe { pengvin_loader::report_unhandled(info) };
    }

    pub(super) fn note_title_output(line: &str) {
        pengvin_loader::note_title_output(line);
    }

    pub(super) fn callers() -> String {
        pengvin_loader::title_callers(12)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_truncated_module_path_and_a_missed_proc_leave_their_error_where_get_last_error_reads() {
        pengvin_win32::thread::set_last_error(0);
        let mut out = [0u16; 4];
        let path: Vec<u16> = "C:\\title\\game.exe".encode_utf16().collect();
        assert_eq!(super::copy_truncated(&path, &mut out), 4);
        assert_eq!(pengvin_win32::thread::last_error(), super::ERROR_INSUFFICIENT_BUFFER);
        pengvin_win32::thread::set_last_error(0);
        assert_eq!(super::copy_truncated(&path, &mut []), 0);
        assert_eq!(pengvin_win32::thread::last_error(), super::ERROR_INSUFFICIENT_BUFFER);

        pengvin_win32::thread::set_last_error(0);
        let advapi32 = pengvin_loader::system_module("advapi32.dll").expect("a slice claims it");
        let found = super::host::get_proc_address(advapi32 as *mut _, c"socket".as_ptr().cast());
        assert!(found.is_null());
        assert_eq!(pengvin_win32::thread::last_error(), super::ERROR_PROC_NOT_FOUND);
    }

    const LEFT: AffinityMode = AffinityMode::Sides {
        sim: None,
        render: None,
    };

    fn cpus(mask: usize) -> pengvin_linux::cpu::CpuSet {
        (0..usize::BITS as usize).filter(|bit| mask >> bit & 1 == 1).collect()
    }

    fn pinned(mask: usize) -> AffinityMode {
        let cpus: &'static _ = Box::leak(Box::new(cpus(mask)));
        AffinityMode::Sides {
            sim: Some(cpus),
            render: Some(cpus),
        }
    }

    #[test]
    fn unlocked_affinity_keeps_the_thread_and_says_what_it_had() {
        use pengvin_gpu::topology::{Affinity, Plan};
        use pengvin_linux::cpu::{Placement, Why};
        let placed = |why, title: usize, workers: usize| Placement {
            sim: cpus(title),
            render: cpus(title),
            workers: cpus(workers),
            io_workers: 8,
            why,
        };
        let ccd = placed(Why::Domain(0), 0x00ff_00ff, 0xff00_ff00);
        let one = placed(Why::OneDomain, 0xffff_ffff, 0xffff_ffff);
        let cases = [
            (Affinity::Ccd, one, LEFT),
            (Affinity::Ccd, ccd, pinned(0x00ff_00ff)),
            (Affinity::Title, ccd, AffinityMode::Masked),
            (Affinity::Title, one, AffinityMode::Masked),
            (Affinity::All, ccd, LEFT),
            (Affinity::All, one, LEFT),
        ];
        for (affinity, placement, expected) in cases {
            assert_eq!(
                affinity_mode_from(Box::leak(Box::new(Plan::from(affinity, &placement)))),
                expected,
                "{affinity:?} with {:?}",
                placement.why
            );
        }
        std::thread::spawn(|| {
            const CURRENT: isize = -2;
            let thread = CURRENT as *mut c_void;
            let mut before = GroupAffinity::default();
            assert_ne!(host::get_thread_group_affinity(thread, &mut before), 0);
            assert_ne!(before.mask, 0);
            let asked = GroupAffinity {
                mask: 0x3f00,
                ..Default::default()
            };
            let mut previous = GroupAffinity {
                mask: 0xdead,
                group: 7,
                reserved: [1; 3],
            };
            assert_eq!(
                set_thread_group_affinity(LEFT, thread, &asked, &mut previous),
                1
            );
            assert_eq!(previous, before);
            let mut after = GroupAffinity::default();
            assert_ne!(host::get_thread_group_affinity(thread, &mut after), 0);
            assert_eq!(after, before);
            assert_eq!(
                set_thread_group_affinity(LEFT, thread, &asked, std::ptr::null_mut()),
                1
            );
            assert_eq!(set_thread_affinity_mask(LEFT, thread, 0x1f00), before.mask);
            assert_eq!(
                set_thread_group_affinity(LEFT, thread, std::ptr::null(), &mut previous),
                0
            );
            let ccd = pinned(before.mask);
            let mut ccd_prev = GroupAffinity::default();
            assert_eq!(
                set_thread_group_affinity(ccd, thread, &asked, &mut ccd_prev),
                1
            );
            assert_eq!(ccd_prev, before);
            assert_eq!(
                set_thread_group_affinity(ccd, thread, std::ptr::null(), &mut ccd_prev),
                0
            );
        })
        .join()
        .unwrap();
        assert_eq!(
            affinity_asks::summary(&[(0x3f00, 4), (0x1f00, 1)]),
            "0x3f00 x4, 0x1f00 x1"
        );
    }

    use super::*;

    #[test]
    fn ccd_and_masked_affinity_move_the_thread() {
        std::thread::spawn(|| {
            let thread = pengvin_win32::thread::GetCurrentThread();
            let read = || {
                let mut now = GroupAffinity::default();
                assert_ne!(host::get_thread_group_affinity(thread, &mut now), 0);
                now
            };
            let before = read();
            let one = GroupAffinity {
                mask: before.mask & before.mask.wrapping_neg(),
                ..Default::default()
            };
            let mut previous = GroupAffinity::default();
            assert_eq!(set_thread_group_affinity(pinned(one.mask), thread, &before, &mut previous), 1);
            assert_eq!((previous, read()), (before, one));
            assert_eq!(set_thread_affinity_mask(pinned(before.mask), thread, one.mask), one.mask);
            assert_eq!(read(), before);
            assert_eq!(set_thread_group_affinity(AffinityMode::Masked, thread, &one, &mut previous), 1);
            assert_eq!((previous, read()), (before, one));
            assert_eq!(set_thread_affinity_mask(AffinityMode::Masked, thread, before.mask), one.mask);
            assert_eq!(read(), before);
            pengvin_win32::thread::set_last_error(0);
            let none = 0x1234 as *mut c_void;
            assert_eq!(set_thread_group_affinity(pinned(one.mask), none, &one, std::ptr::null_mut()), 0);
            assert_eq!(pengvin_win32::thread::last_error(), ERROR_INVALID_HANDLE);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn affinity_on_a_created_thread_s_handle_moves_that_thread() {
        use pengvin_win32::{sync, thread};

        unsafe extern "win64" fn report(out: *mut c_void) -> u32 {
            let mut now = GroupAffinity::default();
            assert_ne!(
                host::get_thread_group_affinity(thread::GetCurrentThread(), &mut now),
                0
            );
            // SAFETY: `out` is the test's `usize`, read only after this thread has ended.
            unsafe { out.cast::<usize>().write(now.mask) };
            0
        }

        let mut had = GroupAffinity::default();
        assert_ne!(
            host::get_thread_group_affinity(thread::GetCurrentThread(), &mut had),
            0
        );
        let mut ran_on = 0usize;
        // SAFETY: `report` takes the `usize` it is given, which outlives the thread.
        let made = unsafe {
            thread::CreateThread(
                std::ptr::null(),
                0,
                Some(report),
                (&raw mut ran_on).cast(),
                thread::CREATE_SUSPENDED,
                std::ptr::null_mut(),
            )
        };
        assert!(!made.is_null());
        let one = GroupAffinity {
            mask: had.mask & had.mask.wrapping_neg(),
            ..Default::default()
        };
        assert_eq!(
            set_thread_group_affinity(AffinityMode::Masked, made, &one, std::ptr::null_mut()),
            1
        );
        assert_eq!(thread::ResumeThread(made), 1);
        assert_eq!(sync::WaitForSingleObject(made, u32::MAX), 0);
        assert_eq!(sync::CloseHandle(made), 1);
        assert_eq!(ran_on, one.mask);
    }

    #[test]
    fn title_images_report_their_original_path() {
        let base = 0x7000_0000_0000;
        runtime::set_image_path(base, std::path::Path::new("/title/game.exe"));
        let module = base as *mut c_void;
        let mut buf = [0xFFFFu16; 32];
        let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32);
        assert_eq!(String::from_utf16_lossy(&buf[..n as usize]), r"Z:\title\game.exe");
        assert_eq!(buf[n as usize], 0);

        let mut small = [0u8; 4];
        assert_eq!(GetModuleFileNameA(module, small.as_mut_ptr(), 4), 4);
        assert_eq!(&small, b"Z:\\\0");

        let package = tempfile::tempdir().unwrap();
        let exe = package.path().join("game.exe");
        std::fs::write(&exe, b"").unwrap();
        let letter = pengvin_win32::fs::mount(package.path()).expect("a free drive letter");
        let base = 0x7000_1000_0000;
        runtime::set_image_path(base, &exe);
        let mut buf = [0u8; 64];
        let n = GetModuleFileNameA(base as *mut c_void, buf.as_mut_ptr(), buf.len() as u32);
        let name = std::str::from_utf8(&buf[..n as usize]).unwrap();
        assert_eq!(name, format!("{letter}:\\game.exe"));
        let found = pengvin_win32::fs::resolve_path(name, pengvin_win32::fs::ResolveMode::Existing);
        pengvin_win32::fs::unmount(letter);
        assert_eq!(found, Ok(exe));
    }

    fn w(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn error_of<T>(call: impl FnOnce() -> T) -> (T, u32) {
        pengvin_win32::thread::set_last_error(0);
        let made = call();
        (made, pengvin_win32::thread::last_error())
    }

    #[test]
    fn title_dlls_and_pseudo_modules_are_found_by_name() {
        let base = 0x7100_0000_0000usize;
        runtime::set_image_path(base, std::path::Path::new("/title/Mapped.dll"));
        runtime::set_title_dll_loader(Box::new(|file| match file {
            "late.dll" => Ok(Some(0x7200_0000_0000)),
            "broken.dll" => Err("bad image".into()),
            _ => Ok(None),
        }));
        let mapped = base as *mut c_void;
        assert_eq!(GetModuleHandleW(w("MAPPED").as_ptr()), mapped);
        assert_eq!(GetModuleHandleA(c"sub\\mapped.dll".as_ptr().cast()), mapped);
        assert_eq!(LoadLibraryW(w("mapped.dll").as_ptr()), mapped);
        assert_eq!(FreeLibrary(mapped), 1, "title images stay loaded");

        assert!(GetModuleHandleW(w("late.dll").as_ptr()).is_null());
        assert_eq!(LoadLibraryA(c"late".as_ptr().cast()) as usize, 0x7200_0000_0000);
        assert!(LoadLibraryA(c"broken.dll".as_ptr().cast()).is_null());
        assert!(LoadLibraryExW(w("late.dll").as_ptr(), std::ptr::null_mut(), 0x2).is_null());

        let runtime = LoadLibraryA(c"xgameruntime.dll".as_ptr().cast());
        assert!(!runtime.is_null());
        assert_eq!(GetModuleHandleW(w("XGameRuntime.dll").as_ptr()), runtime);
    }

    #[test]
    fn host_dlls_by_name_answer_as_on_windows() {
        let kernel32 = GetModuleHandleW(w("kernel32.dll").as_ptr());
        assert!(!kernel32.is_null());
        assert_eq!(LoadLibraryW(w("KERNEL32").as_ptr()), kernel32);
        let mut path = [0u8; 64];
        let n = GetModuleFileNameA(kernel32, path.as_mut_ptr(), path.len() as u32);
        assert_eq!(&path[..n as usize], br"C:\Windows\System32\kernel32.dll");
        assert_eq!(
            GetProcAddress(kernel32, c"CreateFileW".as_ptr().cast()) as usize,
            crate::registry::lookup("kernel32.dll", "CreateFileW").unwrap()
        );

        let wininet = w("wininet.dll");
        assert_eq!(
            error_of(|| LoadLibraryW(wininet.as_ptr())),
            (std::ptr::null_mut(), ERROR_MOD_NOT_FOUND)
        );
        let absent = w("api-ms-win-core-nothing-l1-1-0.dll");
        assert!(HostPolicy::default().allows("api-ms-win-core-nothing-l1-1-0.dll"));
        assert!(pengvin_loader::system_module("api-ms-win-core-nothing-l1-1-0.dll").is_none());
        assert_eq!(
            error_of(|| GetModuleHandleW(absent.as_ptr())),
            (std::ptr::null_mut(), ERROR_MOD_NOT_FOUND)
        );
        let none = 0x1234 as *mut c_void;
        assert_eq!(
            error_of(|| GetModuleFileNameW(none, [0u16; 8].as_mut_ptr(), 8)),
            (0, ERROR_MOD_NOT_FOUND)
        );
        assert_eq!(
            error_of(|| LoadLibraryW(std::ptr::null())),
            (std::ptr::null_mut(), ERROR_INVALID_PARAMETER)
        );
        assert_eq!(
            error_of(|| LoadLibraryA(std::ptr::null())),
            (std::ptr::null_mut(), ERROR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn the_title_gets_its_own_arguments() {
        let read = |made: &TitleArgv| {
            // SAFETY: made above, kept for the whole run.
            unsafe {
                let (count, list) = (*made.count.get() as usize, *made.list.get());
                assert!((*list.add(count)).is_null());
                (0..count)
                    .map(|i| CStr::from_ptr(*list.add(i)).to_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            }
        };
        let some = title_argv("pengvin.exe", &["-skipToIIS".into(), "-x=1".into()]);
        assert_eq!(read(&some), ["pengvin.exe", "-skipToIIS", "-x=1"]);
        assert_eq!(read(&title_argv("pengvin.exe", &[])), ["pengvin.exe"]);
        assert_eq!(__p___argc(), __p___argc());
        // SAFETY: as above.
        unsafe { assert_eq!((*__p___argc(), (**__p___argv()).is_null()), (1, false)) };
    }

    #[test]
    fn a_title_image_name_into_no_buffer() {
        let base = 0x7300_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        assert_eq!(GetModuleFileNameW(module, std::ptr::null_mut(), 0), 0);
        assert_eq!(GetModuleFileNameA(module, std::ptr::null_mut(), 0), 0);
        assert_eq!(
            pengvin_win32::thread::last_error(),
            ERROR_INSUFFICIENT_BUFFER
        );
    }

    #[test]
    fn host_affinity_setters_apply_and_read_back_masks() {
        std::thread::spawn(|| {
            let thread = (-2isize) as *mut c_void;
            let mut before = GroupAffinity::default();
            assert_ne!(host::get_thread_group_affinity(thread, &mut before), 0);
            assert_ne!(before.mask, 0);

            let first_cpu = 1usize << before.mask.trailing_zeros();
            let asked = GroupAffinity {
                mask: first_cpu,
                group: before.group,
                reserved: [0; 3],
            };
            let mut prev = GroupAffinity::default();
            assert_eq!(
                set_thread_group_affinity(AffinityMode::Masked, thread, &asked, &mut prev),
                1
            );
            assert_eq!(prev, before);

            let mut after_group = GroupAffinity::default();
            assert_ne!(host::get_thread_group_affinity(thread, &mut after_group), 0);
            assert_eq!(after_group.mask, first_cpu);

            let remaining = before.mask & !first_cpu;
            let target_mask = if remaining != 0 {
                1usize << remaining.trailing_zeros()
            } else {
                before.mask
            };
            let prev_mask = set_thread_affinity_mask(AffinityMode::Masked, thread, target_mask);
            assert_eq!(prev_mask, first_cpu);

            let mut after_mask = GroupAffinity::default();
            assert_ne!(host::get_thread_group_affinity(thread, &mut after_mask), 0);
            assert_eq!(after_mask.mask, target_mask);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn host_set_thread_priority_updates_win32_priority() {
        std::thread::spawn(|| {
            let thread = (-2isize) as *mut c_void;
            assert_ne!(SetThreadPriority(thread, 2), 0);
            assert_eq!(pengvin_win32::thread::GetThreadPriority(thread), 2);
        })
        .join()
        .unwrap();
    }
}
