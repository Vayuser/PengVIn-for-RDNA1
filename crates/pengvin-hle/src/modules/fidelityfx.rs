//! Served by AMD's `amd_fidelityfx_upscaler_vk.dll` (FidelityFX SDK v2.4.0, MIT) when the `fsr4` folder of `paths.deps` holds it, else by the title's console DLL.
//! Creation, queries and dispatch name PengVIn's Vulkan device and images in place of the console's. Only the upscaler is served.
#![allow(non_snake_case)]
// Title code calls these through its import table.

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char, c_void};
use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock};
use pengvin_gpu::external::dlss;
use pengvin_loader::resolution::{Fsr4Preset, Upscaler};
use pengvin_probe::Mutex;

use crate::{HleModule, hle_export};

pub mod apex;
pub mod models;
pub mod rr;
mod win;
mod wmma;
pub mod xess;

pub const DLL: &str = "amd_fidelityfx_upscaler_vk.dll";
pub const FRAMEGEN_DLL: &str = "amd_fidelityfx_framegeneration_vk.dll";
/// The multi-frame generation shim: beside AMD's DLL, which keeps its name and checksum, it stands in front of it.
pub const MFG_DLL: &str = "amd_fidelityfx_framegeneration_vk_mfg.dll";

const OK: u32 = 0;
const UNKNOWN_TYPE: u32 = 2;
const NO_PROVIDER: u32 = 4;
const PARAMETER: u32 = 6;

const CREATE_UPSCALE: u64 = 0x1_0000;
const DISPATCH_UPSCALE: u64 = 0x1_0001;
const GET_VERSIONS: u64 = 4;
const OVERRIDE_VERSION: u64 = 5;
const GET_PROVIDER_VERSION: u64 = 6;
const GPU_MEMORY_USAGE_V2: u64 = 0x1_0009;
const UPSCALE_VERSION: u64 = 0x1_000b;
const UPSCALER_API_VERSION: u32 = 0x0100_1002;
const VK_BACKEND_SDK: u64 = 0x0100_0003;
const AUTO_EXPOSURE: u32 = 1 << 5;
const COMMON: u32 = 1 << 0;
const UNORDERED_ACCESS: u32 = 1 << 1;

use pengvin_gpu::vk::framegen::Header;

#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_output: [u32; 2],
    message: Option<Message>,
}

type Message = unsafe extern "win64" fn(u32, *const u16);

#[repr(C)]
struct VkBackend {
    header: Header,
    device: usize,
    physical_device: usize,
    get_device_proc_addr: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    list: *mut c_void,
    resources: [Resource; 7],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    render_size: [u32; 2],
    upscale_size: [u32; 2],
    settings: [u32; 10],
}

const _: () = assert!(size_of::<CreateUpscale>() == 0x30);
const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<DispatchUpscale>() == 0x1b0);

#[repr(C)]
struct GetVersions {
    header: Header,
    create_kind: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const c_char,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const c_char,
}

#[repr(C)]
struct OverrideVersion {
    header: Header,
    id: u64,
}

#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

use pengvin_gpu::vk::framegen::{Call, Create, Destroy};

struct Host {
    create: Create,
    destroy: Destroy,
    configure: Call,
    query: Call,
    dispatch: Call,
}

static HOST: OnceLock<Host> = OnceLock::new();

type Models = (dlss::Preset, dlss::Reconstruction);

struct Selection {
    requested: Mutex<(Upscaler, Fsr4Preset, Models)>,
    dlss: dlss::Files,
}

static SELECTION: OnceLock<Selection> = OnceLock::new();

pub fn enable_switching(
    upscaler: Upscaler,
    quality: Fsr4Preset,
    dlss: dlss::Files,
    intel: Option<std::path::PathBuf>,
) -> Result<(), String> {
    if let Some(dir) = intel {
        xess::offer(&dir, quality)?;
        if upscaler == Upscaler::Xess {
            pengvin_gpu::external::xess::request();
        }
    } else if upscaler == Upscaler::Xess {
        return Err("XeSS requires libxess.dll from Intel XeSS SDK 3.0.2".into());
    }
    SELECTION.set(Selection { requested: Mutex::new((upscaler, quality, (dlss.preset, dlss.reconstruction))), dlss })
        .map_err(|_selection| "Upscaler already configured".to_owned())
}

pub fn switching() -> bool {
    SELECTION.get().is_some()
}

pub fn switch(upscaler: Upscaler, quality: Fsr4Preset, models: Models) {
    if let Some(selection) = SELECTION.get() && upscaler.fidelityfx(quality).preset().is_some() {
        *selection.requested.lock().unwrap_or_else(|e| e.into_inner()) = (upscaler, quality, models);
    }
}

fn selected() -> (Upscaler, Fsr4Preset, Models) {
    if let Some(selection) = SELECTION.get() {
        return *selection.requested.lock().unwrap_or_else(|e| e.into_inner());
    }
    let backend = if crate::settings::settings().dlss.is_some() {
        Upscaler::Dlss
    } else if PREFER_FSR3.load(AtomicOrdering::Acquire) {
        Upscaler::Fsr3
    } else {
        Upscaler::Fsr4
    };
    let models = crate::settings::settings().dlss.as_ref().map(|f| (f.preset, f.reconstruction)).unwrap_or_default();
    (backend, Fsr4Preset::asked().unwrap_or(Fsr4Preset::Quality), models)
}

struct Amd {
    handle: usize,
    name: String,
    model: &'static str,
    /// `models::generation` when this context was made.
    generation: u32,
    /// Held by every command buffer that records a dispatch on this context, until the GPU has run it.
    lifetime: Arc<()>,
    chain: (Box<CreateUpscale>, Box<VkBackend>, Box<UpscaleVersion>, Box<OverrideVersion>),
}

// SAFETY: the descriptions own their chain and contain only Vulkan handles
// and function pointers. A provider is moved exclusively, never shared.
unsafe impl Send for Amd {}

// A command list can still be waiting for submission at context destruction.
// Keep these providers past the session and run their DLL destructors on a
// subsequent FidelityFX call, never on the queue retirement worker.
static DETACHED: Mutex<Vec<Amd>> = Mutex::new(Vec::new());
static HAS_DETACHED: AtomicBool = AtomicBool::new(false);

fn collect_detached() {
    if !HAS_DETACHED.load(AtomicOrdering::Acquire) {
        return;
    }
    let ready: Vec<_> = {
        let mut pending = DETACHED.lock().unwrap_or_else(|e| e.into_inner());
        let ready = pending.extract_if(.., |amd| Arc::strong_count(&amd.lifetime) == 1).collect();
        HAS_DETACHED.store(!pending.is_empty(), AtomicOrdering::Release);
        ready
    };
    drop(ready);
}

impl Drop for Amd {
    fn drop(&mut self) {
        if self.handle != 0 && let Some(host) = HOST.get() {
            let mut handle = self.handle as *mut c_void;
            let code = unsafe { (host.destroy)(&mut handle, null()) };
            if code != OK {
                tracing::error!(code, "FidelityFX: could not retire the upscaler");
            }
        }
    }
}

struct Context {
    live: Mutex<Option<Session>>,
    description: CreateUpscale,
    quality: Fsr4Preset,
}

struct Session {
    amd: Amd,
    /// Replaced providers stay alive until every command buffer using them is done.
    retired: Vec<Amd>,
    /// The network choice the FSR 4 in use was last checked against.
    checked: u32,
    dlss: Option<dlss::Upscaler>,
    intel: Option<xess::Context>,
    retiring: Vec<xess::Context>,
    last: Option<Upscaler>,
    models: Models,
    fsr: pengvin_gpu::upscaler::Provider,
}

fn upscale_model(version: &str, fp8: bool) -> &'static str {
    let lower = version.to_ascii_lowercase();
    if lower.contains("int8") {
        "int8"
    } else if lower.contains("fp8") {
        "fp8"
    } else if version.starts_with("4.") {
        if fp8 { "fp8" } else { "int8" }
    } else {
        "none"
    }
}

// SAFETY: the boxed descriptions are only read after creation; the device handles are Vulkan's.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

static CONTEXTS: Mutex<BTreeMap<usize, Arc<Context>>> = Mutex::new(BTreeMap::new());

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

static DIR: OnceLock<PathBuf> = OnceLock::new();
static UPSCALER: OnceLock<PathBuf> = OnceLock::new();

fn framegen_asked() -> bool {
    crate::settings::settings().frame_generation
}

/// Call before the import registry is first built (once) so the title's own console DLL is not mapped.
pub fn ask(dir: &Path) -> Result<String, String> {
    ask_with(dir, None)
}

/// As [`ask`], with an optional custom upscaler DLL path while frame generation stays in `dir`.
pub fn ask_with(dir: &Path, upscaler: Option<&Path>) -> Result<String, String> {
    let dir = std::path::absolute(dir).map_err(|e| e.to_string())?;
    let stock = dir.join(DLL);
    let upscaler = match upscaler {
        Some(path) => std::path::absolute(path).map_err(|e| e.to_string())?,
        None => stock.clone(),
    };
    if (switching() || !xess::requested()) && !upscaler.is_file() {
        return Err(format!("no {DLL} at {}", upscaler.display()));
    }
    let framegen = dir.join(FRAMEGEN_DLL).is_file();
    DIR.set(dir.clone()).ok().ok_or_else(|| String::from("FidelityFX is already asked for"))?;
    UPSCALER.set(upscaler.clone()).ok().ok_or_else(|| String::from("FidelityFX is already asked for"))?;
    // FSR 4's FP8 network runs on FP8 cooperative matrices: the device is made with them only for it.
    if switching() || !xess::requested() {
        pengvin_gpu::external::want_fp8();
    }
    // Frame generation's queues are kept when the device is made, which natively is before `attach` serves it.
    if framegen {
        pengvin_gpu::vk::framegen::keep();
    }
    let mut what = if xess::requested() && !switching() {
        String::from("Intel XeSS on Vulkan")
    } else if upscaler != stock {
        format!("AMD's FidelityFX upscaler from {} (custom)", upscaler.display())
    } else {
        format!("AMD's FidelityFX upscaler from {}", dir.display())
    };
    if framegen {
        what.push_str(if framegen_asked() { ", with AMD's frame generation" } else { ", with AMD's frame generation switched off" });
    } else if framegen_asked() {
        what.push_str(&format!(", without frame generation (no {FRAMEGEN_DLL})"));
    }
    Ok(what)
}

/// Runs after `NativeTitle::finish`, on a thread with a TEB, once `msvcp140` and `vcruntime140` are attached (AMD's `DllMain` runs here).
pub fn attach() -> Result<Option<String>, String> {
    let Some(dir) = DIR.get() else {
        return Ok(None);
    };
    if DEFERRED.load(AtomicOrdering::Acquire) {
        return Ok(None);
    }
    let mut what = if xess::requested() && !switching() { xess::attach()? } else { serve_from(dir)? };
    if switching() && xess::requested() {
        match xess::attach() {
            Ok(version) => tracing::info!(%version, "XeSS available in the pause menu"),
            Err(why) if selected().0 == Upscaler::Xess => return Err(why),
            Err(why) => tracing::warn!(%why, "XeSS unavailable for this run"),
        }
    }
    if let Some(fg) = &pengvin_gpu::settings::settings().xefg {
        match xess::attach_fg(&fg.folder) {
            Ok(()) => what.push_str(", Intel XeFG available on Vulkan"),
            Err(why) if fg.enabled => return Err(why),
            Err(why) => tracing::warn!(%why, "XeFG unavailable for this run"),
        }
    }
    if let Some(fg) = &pengvin_gpu::settings::settings().apex_nr {
        match apex::attach(&fg.folder) {
            Ok(()) => what.push_str(", Apex NR available on Vulkan"),
            Err(why) if fg.mode == pengvin_gpu::vk::dlssg::Mode::Apex => return Err(why),
            Err(why) => tracing::warn!(%why, "Apex NR unavailable for this run"),
        }
    }
    serve_framegen(dir, &mut what)?;
    Ok(Some(what))
}

static DEFERRED: AtomicBool = AtomicBool::new(false);

pub fn defer_attach() {
    DEFERRED.store(true, AtomicOrdering::Release);
}

fn host() -> Option<&'static Host> {
    if HOST.get().is_none() && DEFERRED.load(AtomicOrdering::Acquire) {
        static LOADING: std::sync::Once = std::sync::Once::new();
        LOADING.call_once(|| {
            if let Some(dir) = DIR.get() && let Err(why) = serve_from(dir) {
                tracing::error!(%why, "FidelityFX: AMD's DLL did not load");
            }
        });
    }
    HOST.get()
}

fn serve_from(dir: &Path) -> Result<String, String> {
    let upscaler = UPSCALER.get().map_or_else(|| dir.join(DLL), Clone::clone);
    let custom = upscaler != dir.join(DLL);
    let (host, version, base) = load_path(&upscaler, DLL)?;
    // SAFETY: the DLL was just mapped and attached; no context exists yet.
    match unsafe { models::hook(base) } {
        Ok(()) => tracing::info!(chosen = models::chosen().short(), "FidelityFX: FSR 4's network is PengVIn's to choose"),
        Err(why) => tracing::warn!(%why, "FidelityFX: AMD's upscaler DLL chooses FSR 4's network itself; display.fsr4_model has no effect"),
    }
    let without_device = offered(host.query, null_mut())?;
    if without_device.is_empty() {
        return Err(format!("{DLL} offers no upscaler"));
    }
    HOST.set(host).ok().ok_or_else(|| String::from("FidelityFX is already served"))?;
    let names: Vec<_> = without_device.into_iter().map(|(_, n)| n).collect();
    let what = format!("AMD's FidelityFX upscaler {version} (FSR 4 where the device can run it; without a device it offers {})", names.join(", "));
    tracing::info!(folder = %dir.display(), upscaler = %upscaler.display(), custom, what, "FidelityFX: AMD's upscaler DLL serves the title's upscaler");
    if custom {
        tracing::info!(dll = %upscaler.display(), "FidelityFX: custom FSR 4 upscaler DLL is active");
    }
    Ok(what)
}

fn serve_framegen(dir: &Path, what: &mut String) -> Result<(), String> {
    if dir.join(FRAMEGEN_DLL).is_file() {
        pengvin_loader::counter_polls::pace(FRAMEGEN_DLL);
        match load(dir, FRAMEGEN_DLL) {
            Ok((amd, version, _)) => {
                let fg = match bind_mfg(dir, &amd) {
                    Ok(Some((shim, max))) => {
                        what.push_str(&format!(", with the multi-frame generation shim (up to {max} frames between two)"));
                        shim
                    }
                    Ok(None) => amd,
                    Err(why) => {
                        tracing::warn!(%why, "FidelityFX: the multi-frame generation shim did not bind; AMD's frame generation runs alone");
                        amd
                    }
                };
                pengvin_gpu::vk::framegen::serve(pengvin_gpu::vk::framegen::Fns {
                    create: fg.create,
                    destroy: fg.destroy,
                    configure: fg.configure,
                    query: fg.query,
                    dispatch: fg.dispatch,
                });
                what.push_str(&format!(", with AMD's frame generation {version}"));
            }
            Err(why) if framegen_asked() => return Err(why),
            Err(why) => tracing::warn!(%why, "FidelityFX: AMD's frame generation DLL did not load; it cannot be switched on in this run"),
        }
    }
    Ok(())
}

pub fn serving() -> bool {
    DIR.get().is_some()
}

/// Whether the active upscaler context was loaded from a custom path rather than `deps/fsr4/DLL`.
pub fn custom_upscaler_active() -> bool {
    HOST.get().is_some()
        && DIR.get()
            .zip(UPSCALER.get())
            .is_some_and(|(dir, upscaler)| *upscaler != dir.join(DLL))
}

static SHARPNESS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn sharpness() -> crate::settings::FsrSharpness {
    crate::settings::FsrSharpness::new(f32::from_bits(SHARPNESS.load(std::sync::atomic::Ordering::Relaxed))).unwrap_or_default()
}

pub fn set_sharpness(strength: crate::settings::FsrSharpness) {
    SHARPNESS.store(strength.get().to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// An import nothing answers is refused here rather than aborting the title when AMD's code first calls it.
///
/// # Safety
/// After `NativeTitle::finish`, on a thread with a TEB, once the title's runtime DLLs it imports
/// are mapped and attached.
pub unsafe fn map(dir: &Path, dll: &str) -> Result<(usize, Option<String>), String> {
    unsafe { map_path(&dir.join(dll), dll) }
}

unsafe fn map_path(path: &Path, dll: &str) -> Result<(usize, Option<String>), String> {
    let dir = path.parent().ok_or_else(|| format!("no parent folder for {}", path.display()))?;
    let version = std::fs::read(path).ok().and_then(|file| pengvin_win32::version::file_version(&file));
    let resolver = crate::HleResolver::new(crate::HostPolicy::none());
    // SAFETY: the caller's contract; the runtime DLLs are bound by name.
    let (base, late) = unsafe { pengvin_loader::load_late(dll, dir, &|_| false, &resolver, false) }
        .map_err(|e| format!("cannot load {dll}: {e:#}"))?
        .ok_or_else(|| format!("no {dll} at {}", path.display()))?;
    let missing: Vec<&String> = late.iter().flat_map(|l| &l.bound.missing).collect();
    if !missing.is_empty() {
        return Err(format!("{dll} imports what nothing answers natively: {missing:?}"));
    }
    crate::runtime::set_image_path(base, path);
    tracing::info!(dll, path = %path.display(), version = version.as_deref().unwrap_or("none"), base = format_args!("{base:#x}"), "FidelityFX: AMD's DLL loaded");
    Ok((base, version))
}

/// The multi-frame generation shim, when it lies beside AMD's DLL: bound to `amd` (it does not load AMD's DLL
/// itself), it is what the effect calls. `None`: no shim, AMD's DLL alone.
fn bind_mfg(dir: &Path, amd: &Host) -> Result<Option<(Host, u32)>, String> {
    if !dir.join(MFG_DLL).is_file() {
        return Ok(None);
    }
    pengvin_loader::counter_polls::pace(MFG_DLL);
    let (shim, version, base) = load(dir, MFG_DLL)?;
    let needed = |name: &str| pengvin_loader::proc_address(base, name, &|_, _| None).ok_or_else(|| format!("{MFG_DLL} exports no {name}"));
    let (bind, max, lean, decisive) =
        (needed("ffxMfgBind")?, needed("ffxMfgMaxGeneratedFrames")?, needed("ffxMfgSetLean")?, needed("ffxMfgSetDecisive")?);
    // SAFETY: the shim's `extern "win64"` exports, as its source declares them.
    let max = unsafe {
        let bind = std::mem::transmute::<usize, unsafe extern "win64" fn(Create, Destroy, Call, Call, Call)>(bind);
        bind(amd.create, amd.destroy, amd.configure, amd.query, amd.dispatch);
        let max = std::mem::transmute::<usize, unsafe extern "win64" fn() -> u32>(max)();
        pengvin_gpu::vk::framegen::mfg::bind(max, std::mem::transmute::<usize, pengvin_gpu::vk::framegen::mfg::SetU32>(lean), std::mem::transmute::<usize, pengvin_gpu::vk::framegen::mfg::SetU32>(decisive));
        max
    };
    tracing::info!(max, version, "FidelityFX: the multi-frame generation shim is bound to AMD's frame generation DLL");
    Ok(Some((shim, max)))
}

fn load(dir: &Path, dll: &str) -> Result<(Host, String, usize), String> {
    load_path(&dir.join(dll), dll)
}

fn load_path(path: &Path, dll: &str) -> Result<(Host, String, usize), String> {
    // SAFETY: `attach`'s caller is after `finish`, on a thread with a TEB, the title's runtime
    // DLLs attached.
    let (base, version) = unsafe { map_path(path, dll) }?;
    let version = version.unwrap_or_else(|| String::from("with no version resource"));
    let export = |name: &str| {
        pengvin_loader::proc_address(base, name, &|_, _| None).ok_or_else(|| format!("{dll} exports no {name}"))
    };
    // SAFETY: the five `extern "win64"` FidelityFX exports of the DLL just loaded.
    unsafe {
        let host = Host {
            create: std::mem::transmute::<usize, Create>(export("ffxCreateContext")?),
            destroy: std::mem::transmute::<usize, Destroy>(export("ffxDestroyContext")?),
            configure: std::mem::transmute::<usize, Call>(export("ffxConfigure")?),
            dispatch: std::mem::transmute::<usize, Call>(export("ffxDispatch")?),
            query: std::mem::transmute::<usize, Call>(export("ffxQuery")?),
        };
        Ok((host, version, base))
    }
}

fn offered(query_fn: Call, device: *mut c_void) -> Result<Vec<(u64, String)>, String> {
    let mut count = 0u64;
    let mut query = GetVersions {
        header: Header { kind: GET_VERSIONS, next: null_mut() },
        create_kind: CREATE_UPSCALE,
        device,
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a version query with no context.
    let code = unsafe { query_fn(null_mut(), &mut query.header) };
    if code != OK {
        return Err(format!("{DLL}'s upscaler versions could not be counted (code {code})"));
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut names = vec![null::<c_char>(); count as usize];
    let mut ids = vec![0u64; names.len()];
    query.names = names.as_mut_ptr();
    query.ids = ids.as_mut_ptr();
    // SAFETY: as above, with room for `count` of each.
    let code = unsafe { query_fn(null_mut(), &mut query.header) };
    if code != OK {
        return Err(format!("{DLL}'s upscaler versions could not be read (code {code})"));
    }
    Ok(ids
        .into_iter()
        .zip(names)
        .filter(|(_, n)| !n.is_null())
        // SAFETY: NUL-terminated names the DLL keeps.
        .map(|(id, n)| (id, unsafe { CStr::from_ptr(n) }.to_string_lossy().trim().to_string()))
        .collect())
}

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

static PREFER_FSR3: AtomicBool = AtomicBool::new(false);

pub fn set_prefer_fsr3(v: bool) {
    PREFER_FSR3.store(v, AtomicOrdering::SeqCst);
}

fn pick(offered: &[(u64, String)], fsr3: bool) -> Option<(u64, String)> {
    if fsr3 {
        return offered
            .iter()
            .filter(|(_, n)| n.starts_with("3."))
            .max_by(|a, b| a.1.cmp(&b.1))
            .or(offered.first())
            .cloned();
    }
    offered.iter().filter(|(_, n)| n.starts_with("4.")).max_by(|a, b| a.1.cmp(&b.1)).or(offered.first()).cloned()
}

unsafe extern "win64" fn message(kind: u32, text: *const u16) {
    if text.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated wide string for the call.
    let text = unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    };
    if kind == 0 {
        tracing::error!(%text, "AMD's upscaler DLL");
    } else {
        tracing::warn!(%text, "AMD's upscaler DLL");
    }
}

fn gdpa_for_dll(d: &pengvin_gpu::external::Device) -> usize {
    // SAFETY: `d.get_device_proc_addr` is Vulkan's `vkGetDeviceProcAddr`.
    let native: pengvin_win32::vk_thunk::PfnNativeGdpa =
        unsafe { std::mem::transmute(d.get_device_proc_addr) };
    pengvin_win32::vk_thunk::device_proc_addr(native)
}

extern "win64" fn ffxCreateContext(context: *mut *mut c_void, desc: *mut Header, _memory: *const c_void) -> u32 {
    let Some(host) = host() else {
        return NO_PROVIDER;
    };
    if context.is_null() || desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a chain of descriptions.
    let kind = unsafe { (*desc).kind };
    if kind != CREATE_UPSCALE {
        once!(warn, kind = format_args!("{kind:#x}"), "FidelityFX: only the upscaler runs on AMD's DLL; another effect was refused");
        return NO_PROVIDER;
    }
    let mut title = unsafe { desc.cast::<CreateUpscale>().read() };
    let mut dropped = Vec::new();
    let mut at = title.header.next;
    // SAFETY: the title's chain.
    while let Some(h) = unsafe { at.as_ref() } {
        dropped.push(format!("{:#x}", h.kind));
        at = h.next;
    }
    title.header.next = null_mut();
    let (backend, quality, _) = selected();
    collect_detached();
    let base = match make_amd(host, title, backend == Upscaler::Fsr3, dropped) {
        Ok(base) => base,
        Err(code) => return code,
    };
    let capacity = if switching() { title.max_output } else { title.max_render };
    pengvin_gpu::vk::framegen::upscaler(capacity, base.chain.0.flags);
    let fsr = pengvin_gpu::upscaler::created(&base.name, base.model);
    let ctx = Arc::new(Context {
        description: title,
        quality,
        live: Mutex::new(Some(Session {
            checked: base.generation, amd: base, retired: Vec::new(), dlss: None, intel: None, retiring: Vec::new(), last: None, models: Models::default(), fsr,
        })),
    });
    // The opaque title handle must outlive any particular AMD provider. A DLL
    // handle can be reused as soon as a switch retires its old context.
    let token = Arc::as_ptr(&ctx).cast_mut().cast();
    CONTEXTS.lock().unwrap_or_else(|e| e.into_inner()).insert(token as usize, ctx);
    unsafe { context.write(token) };
    OK
}

fn make_amd(host: &Host, title: CreateUpscale, fsr3: bool, dropped: Vec<String>) -> Result<Amd, u32> {
    models::making(|| make_amd_now(host, title, fsr3, dropped))
}

/// `make_amd` under the choice of FSR 4 network `models::making` holds.
fn make_amd_now(host: &Host, title: CreateUpscale, fsr3: bool, dropped: Vec<String>) -> Result<Amd, u32> {
    let mut handle = null_mut();
    let context = &mut handle as *mut *mut c_void;
    let Some(device) = pengvin_gpu::external::device() else {
        once!(error, "FidelityFX: no Vulkan device for AMD's upscaler DLL");
        return Err(NO_PROVIDER);
    };
    if !device.missing.is_empty() {
        once!(error, missing = ?device.missing, "FidelityFX: PengVIn's device was made without what AMD's upscaler DLL needs");
        return Err(NO_PROVIDER);
    }
    // AMD's DLL lists its FSR 4.1.2 only for a device that can run it: the version is chosen with PengVIn's.
    let offered = offered(host.query, device_context()).unwrap_or_default();
    let Some((version_id, name)) = pick(&offered, fsr3) else {
        once!(error, "FidelityFX: AMD's upscaler DLL offers no version for PengVIn's device");
        return Err(NO_PROVIDER);
    };
    let fsr4 = name.starts_with("4.");
    if fsr4 {
        once!(warn, version = name, ?offered, fp8 = device.fp8,
            "FidelityFX: AMD's upscaler DLL runs FSR 4 on PengVIn's device, experimentally: hair and skin glitter, as under every upscaler on this path (the colour PengVIn renders for it holds NaN and overflowed values, issue #40)");
    } else if !fsr3 {
        once!(warn, version = name, ?offered, fp8 = device.fp8,
            "FidelityFX: AMD's upscaler DLL offers no FSR 4 for PengVIn's device; it runs this version");
    }
    let mut version = Box::new(OverrideVersion { header: Header { kind: OVERRIDE_VERSION, next: null_mut() }, id: version_id });
    let mut api_version = Box::new(UpscaleVersion {
        header: Header { kind: UPSCALE_VERSION, next: &raw mut version.header },
        version: UPSCALER_API_VERSION,
    });
    let mut backend = Box::new(VkBackend {
        header: Header { kind: VK_BACKEND_SDK, next: &raw mut api_version.header },
        device: device.device,
        physical_device: device.physical_device,
        get_device_proc_addr: wmma::proc_addr(&device, &name),
    });
    let mut upscale = Box::new(CreateUpscale {
        header: Header { kind: CREATE_UPSCALE, next: &raw mut backend.header },
        message: Some(message),
        // The title passes pre-exposure and no exposure image: deriving exposure from our non-finite colour can black out FSR 4 (#766).
        flags: if fsr4 { title.flags & !AUTO_EXPOSURE } else { title.flags },
        ..title
    });
    // SAFETY: a chain of our own, alive until the context is destroyed.
    let code = unsafe { (host.create)(context, &mut upscale.header, null()) };
    if code != OK {
        tracing::error!(code, render = ?title.max_render, output = ?title.max_output, flags = format_args!("{:#x}", upscale.flags),
            fp8 = device.fp8, "FidelityFX: AMD's upscaler DLL refused the title's upscaler");
        return Err(code);
    }
    let mut provider = ProviderVersion { header: Header { kind: GET_PROVIDER_VERSION, next: null_mut() }, id: 0, name: null() };
    // SAFETY: a provider query on the context just made.
    let _ = unsafe { (host.query)(context, &mut provider.header) };
    // SAFETY: a NUL-terminated name the DLL keeps, if any.
    let provider_name = (!provider.name.is_null()).then(|| unsafe { CStr::from_ptr(provider.name) }.to_string_lossy().trim().to_string());
    let resolved_version = provider_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(name.as_str())
        .to_string();
    let (generation, seen) = models::made();
    let model = match seen {
        Some(seen) if fsr4 => seen.short(),
        _ => upscale_model(&resolved_version, device.fp8),
    };
    tracing::info!(
        provider = provider_name.as_deref().unwrap_or("?"),
        model,
        render = ?title.max_render,
        output = ?title.max_output,
        flags = format_args!("{:#x}", upscale.flags),
        title_flags = format_args!("{:#x}", title.flags),
        title_chain = ?dropped,
        device_fp8 = device.fp8,
        "FidelityFX: an upscaler context on AMD's DLL (the title's chain after its description is replaced)"
    );
    Ok(Amd {
        handle: handle as usize,
        name: resolved_version,
        model,
        generation,
        lifetime: Arc::new(()),
        chain: (upscale, backend, api_version, version),
    })
}

fn context_of(context: *mut *mut c_void) -> Option<Arc<Context>> {
    if context.is_null() {
        return None;
    }
    // SAFETY: the title passes its context slot.
    let handle = unsafe { *context } as usize;
    CONTEXTS.lock().unwrap_or_else(|e| e.into_inner()).get(&handle).cloned()
}

extern "win64" fn ffxDestroyContext(context: *mut *mut c_void, _memory: *const c_void) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    let Some(ctx) = context_of(context) else {
        return PARAMETER;
    };
    // SAFETY: as in `context_of`, before destroy clears it.
    let handle = unsafe { *context } as usize;
    let mut live = ctx.live.lock().unwrap_or_else(|e| e.into_inner());
    let Some(session) = live.as_mut() else { return PARAMETER };
    // The DLL frees what the GPU may still be running.
    pengvin_gpu::external::finish_submitted();
    // Queue idle only covers submitted work. The active provider can be
    // destroyed synchronously only if no recorded list still holds it.
    if Arc::strong_count(&session.amd.lifetime) == 1 {
        let mut active = session.amd.handle as *mut c_void;
        let code = unsafe { (host.destroy)(&mut active, null()) };
        if code != OK {
            return code;
        }
        session.amd.handle = 0;
    }
    let session = live.take().unwrap();
    unsafe { context.write(null_mut()) };
    drop(live);
    session.detach_amd();
    collect_detached();
    {
        let mut contexts = CONTEXTS.lock().unwrap_or_else(|e| e.into_inner());
        if contexts.get(&handle).is_some_and(|c| Arc::ptr_eq(c, &ctx)) {
            contexts.remove(&handle);
        }
        if contexts.is_empty() {
            pengvin_gpu::upscaler::destroyed();
        }
    }
    OK
}

/// Queries and configuration may be global. Otherwise keep the selected
/// provider alive and prevent a switch for the duration of the DLL call.
unsafe fn provider_call(call: Call, context: *mut *mut c_void, desc: *mut Header) -> u32 {
    if context.is_null() || unsafe { (*context).is_null() } {
        return unsafe { call(context, desc) };
    }
    let Some(ctx) = context_of(context) else { return PARAMETER };
    let live = ctx.live.lock().unwrap_or_else(|e| e.into_inner());
    let Some(session) = live.as_ref() else { return PARAMETER };
    let mut active = session.amd.handle as *mut c_void;
    unsafe { call(&mut active, desc) }
}

extern "win64" fn ffxConfigure(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    // SAFETY: the title passes its context and descriptions.
    let code = unsafe { provider_call(host.configure, context, desc) };
    if code != OK {
        // SAFETY: as above.
        let kind = unsafe { desc.as_ref() }.map_or(0, |h| h.kind);
        once!(info, code, kind = format_args!("{kind:#x}"), "FidelityFX: AMD's upscaler DLL refused a configuration (the title goes on)");
    }
    code
}

#[repr(C)]
struct DeviceContext {
    device: usize,
    physical_device: usize,
    get_device_proc_addr: usize,
}

fn device_context() -> *mut c_void {
    static CONTEXT: OnceLock<usize> = OnceLock::new();
    if let Some(&at) = CONTEXT.get() {
        return at as *mut c_void;
    }
    let Some(d) = pengvin_gpu::external::device() else {
        return null_mut();
    };
    let made = Box::new(DeviceContext {
        device: d.device,
        physical_device: d.physical_device,
        get_device_proc_addr: gdpa_for_dll(&d),
    });
    *CONTEXT.get_or_init(|| Box::into_raw(made) as usize) as *mut c_void
}

extern "win64" fn ffxQuery(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = host() else {
        return NO_PROVIDER;
    };
    // A version or memory query names the console device: the DLL gets PengVIn's `VkDeviceContext` for the call.
    // SAFETY: the title passes a description; its type says where its device is.
    let device_at = unsafe { desc.as_ref() }.and_then(|h| match h.kind {
        GET_VERSIONS => Some(offset_of!(GetVersions, device)),
        GPU_MEMORY_USAGE_V2 => Some(size_of::<Header>()),
        _ => None,
    });
    let Some(at) = device_at else {
        // SAFETY: the title's context and description.
        return unsafe { provider_call(host.query, context, desc) };
    };
    // SAFETY: the device pointer inside the title's description, put back after the call.
    unsafe {
        let slot = desc.cast::<u8>().add(at).cast::<*mut c_void>();
        let title_device = slot.read_unaligned();
        slot.write_unaligned(device_context());
        let code = provider_call(host.query, context, desc);
        slot.write_unaligned(title_device);
        code
    }
}

/// `2^10`: the title's exposure writer subtracts 10.0 EV before `v_exp_f32`, so `colour_p50 * exposure.r` stays near `2^-10`.
const TITLE_EXPOSURE_EV_OFFSET: f32 = 1024.0;

/// FidelityFX's `ComputeAutoExposureFromLavg` aims `(colour / pre_exposure) * exposure` at `1 / 9.6`.
const FFX_EXPOSED_COLOUR_DIVISOR: f32 = 9.6;

/// Scale on `pre_exposure` for the title's 1×1 exposure texture: it restores the exposed colour to FSR's range while its final multiply keeps output brightness.
const TITLE_EXPOSURE_PRE_SCALE: f32 = FFX_EXPOSED_COLOUR_DIVISOR / TITLE_EXPOSURE_EV_OFFSET;

fn effective_pre_exposure(title_pre_exposure: f32, has_exposure_texture: bool) -> f32 {
    if !has_exposure_texture {
        return title_pre_exposure;
    }
    let base = if title_pre_exposure.is_finite() && title_pre_exposure > 0.0 {
        title_pre_exposure
    } else {
        1.0
    };
    base * TITLE_EXPOSURE_PRE_SCALE
}

/// The dispatch's first settings word with its `enableSharpening` byte on, the padding bytes after it kept.
fn sharpened(word: u32) -> u32 {
    word & !0xff | 1
}

impl Session {
    fn replace_amd(&mut self, fresh: Amd) {
        self.checked = fresh.generation;
        self.retired.push(std::mem::replace(&mut self.amd, fresh));
    }

    fn detach_amd(self) {
        let mut pending = DETACHED.lock().unwrap_or_else(|e| e.into_inner());
        pending.extend(self.retired);
        if self.amd.handle != 0 {
            pending.push(self.amd);
        }
        HAS_DETACHED.store(!pending.is_empty(), AtomicOrdering::Release);
    }

    fn collect_amd(&mut self) {
        self.retired.retain(|amd| Arc::strong_count(&amd.lifetime) != 1);
    }

    /// Recreate FSR 4 if the network changed while it was selected.
    fn remake(&mut self, host: &Host, ctx: &Context) -> bool {
        let current = models::generation();
        if self.checked == current {
            return false;
        }
        self.checked = current;
        match make_amd(host, ctx.description, false, Vec::new()) {
            Ok(fresh) if fresh.name.starts_with("4.") => {
                tracing::info!(model = fresh.model, "FidelityFX: FSR 4 made again with the network chosen in the menu");
                self.replace_amd(fresh);
                true
            }
            Ok(fresh) => {
                tracing::warn!(version = fresh.name, "FidelityFX: the chosen network does not run on this device; keeping the previous provider");
                false
            }
            Err(code) => {
                tracing::error!(code, "FidelityFX: FSR 4 could not be made with the chosen network");
                false
            }
        }
    }

    fn select(&mut self, host: &Host, ctx: &Context, backend: Upscaler, render: [u32; 2], models: Models) {
        if let Some(old) = self.intel.take() {
            self.retiring.push(old);
        }
        self.last = Some(backend);
        let quality = ctx.quality;
        pengvin_gpu::hud::set_upscaler(quality.name());
        let mut description = ctx.description;
        description.max_render = render;
        tracing::info!(?backend, ?quality, ?render, "Switching upscaler");
        if backend == Upscaler::Xess {
            match xess::Context::new(&description, quality) {
                Ok(intel) => self.intel = Some(intel),
                Err(why) => tracing::error!(%why, "XeSS unavailable, using FidelityFX"),
            }
        }
        if backend != Upscaler::Dlss {
            self.dlss = None;
        } else if let Some(files) = SELECTION.get().map(|s| &s.dlss).or(crate::settings::settings().dlss.as_ref())
        {
            self.models = models;
            let files = dlss::Files::new(files.folder(), models.0, models.1);
            match dlss::Upscaler::new(&files, description.flags, render, description.max_output) {
                Ok(engine) => self.dlss = Some(engine),
                Err(why) if self.dlss.is_some() => tracing::warn!(%why, "DLSS model unavailable, keeping the previous model"),
                Err(why) => tracing::error!(%why, "DLSS unavailable, using FidelityFX"),
            }
        }
        if matches!(backend, Upscaler::Fsr3 | Upscaler::Fsr4)
            && self.amd.name.starts_with("3.") != (backend == Upscaler::Fsr3)
        {
            match make_amd(host, ctx.description, backend == Upscaler::Fsr3, Vec::new()) {
                Ok(other) => self.replace_amd(other),
                Err(code) => tracing::error!(code, "FidelityFX: keeping the previous provider"),
            }
        }
    }
}

extern "win64" fn ffxDispatch(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    if desc.is_null() {
        return PARAMETER;
    }
    // SAFETY: the title passes a description.
    let kind = unsafe { (*desc).kind };
    if kind != DISPATCH_UPSCALE {
        once!(warn, kind = format_args!("{kind:#x}"), "FidelityFX: only upscaling runs on AMD's upscaler DLL; a dispatch was refused");
        return UNKNOWN_TYPE;
    }
    let Some(ctx) = context_of(context) else {
        once!(warn, "FidelityFX: a dispatch named no context of ours");
        return PARAMETER;
    };
    let mut live = ctx.live.lock().unwrap_or_else(|e| e.into_inner());
    let Some(session) = live.as_mut() else { return PARAMETER };
    let mut title = unsafe { desc.cast::<DispatchUpscale>().read() };
    let (requested, quality, models) = selected();
    let backend = if quality == ctx.quality { requested } else { session.last.unwrap_or(requested) };
    let changed = session.last != Some(backend) || (quality == ctx.quality && backend == Upscaler::Dlss && session.models != models);
    session.retiring.retain(|ctx| Arc::strong_count(&ctx.lifetime) != 1);
    collect_detached();
    session.collect_amd();
    if changed {
        if session.last.is_some() {
            title.settings[4] |= 1;
        }
        session.select(host, &ctx, backend, title.render_size, models);
    }
    if let Some(intel) = &mut session.intel {
        match intel.record(&title) {
            Ok(()) => return OK,
            Err(why) => {
                tracing::error!(%why, "XeSS dispatch failed, using FidelityFX");
                session.retiring.extend(session.intel.take());
                title.settings[4] |= 1;
            }
        }
    }
    let remade = backend == Upscaler::Fsr4 && session.remake(host, &ctx);
    if remade {
        title.settings[4] |= 1;
    }
    let amd = &session.amd;
    if changed || remade || pengvin_gpu::upscaler::dispatch().provider() == pengvin_gpu::upscaler::Provider::Xess {
        session.fsr = pengvin_gpu::upscaler::fsr(&amd.name, amd.model, Some(ctx.quality));
    }
    let mut amd_handle = amd.handle as *mut c_void;
    let amd_lifetime = Arc::clone(&amd.lifetime);
    let fsr = session.fsr;
    pengvin_gpu::d3d12x::discard_zero::upscaling(title.render_size, title.upscale_size);
    let r = |i: usize| title.resources[i].resource.cast_const();
    // What the title gives each upscaling over time (every reset; with diagnostics the first 16 and every 1000th too): values that decide how FSR reuses history.
    static UPSCALES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static RESET_UPSCALES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = cfg!(feature = "diagnostics")
        .then(|| UPSCALES.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let s = title.settings;
    let f = |i: usize| f32::from_bits(s[i]);
    let reset = s[4] & 0xff != 0;
    let pre_exposure = effective_pre_exposure(f(3), !r(3).is_null());
    let total_resets = if reset {
        RESET_UPSCALES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    } else {
        RESET_UPSCALES.load(std::sync::atomic::Ordering::Relaxed)
    };
    if reset || n.is_some_and(|n| n < 16 || n.is_multiple_of(1000)) {
        tracing::info!(n, total_resets, jitter = ?title.jitter, motion_scale = ?title.motion_scale, render = ?title.render_size,
            sharpen = s[0] & 0xff != 0, sharpness = f(1), frame_ms = f(2),
            pre_exposure, title_pre_exposure = f(3), reset,
            near = f(5), far = f(6), fov = f(7), metres = f(8), flags = s[9],
            exposure = !r(3).is_null(), reactive = !r(4).is_null(), transparency = !r(5).is_null(),
            "FidelityFX: an upscaling's values");
    }
    once!(info, flags = format_args!("{:#x}", ctx.description.flags), render = ?title.render_size, output = ?title.upscale_size,
        jitter = ?title.jitter, motion_scale = ?title.motion_scale,
        descriptions = ?title.resources.iter().map(|r| r.description).collect::<Vec<_>>(),
        states = ?title.resources.iter().map(|r| r.state).collect::<Vec<_>>(),
        "FidelityFX: the title's first upscaling");
    if !title.resources[3].resource.is_null() {
        once!(info, description = ?title.resources[3].description, state = title.resources[3].state,
            "FidelityFX: the title's first exposure image");
    }
    let mut code = PARAMETER;
    let dlss = &mut session.dlss;
    // PengVIn's images are in GENERAL: AMD's API takes a read state as a read-only layout, and COMMON is GENERAL.
    let read = COMMON;
    // The title passes exposure only without auto exposure, and the masks only when its own switch is on: FSR 4 sets both, else null.
    let frame = pengvin_gpu::external::dlss::Frame {
        context_flags: ctx.description.flags,
        render: title.render_size,
        output: title.upscale_size,
        jitter: title.jitter,
        motion_scale: title.motion_scale,
        reset,
        pre_exposure: f(3),
        frame_ms: f(2),
        camera: dlss.as_ref().filter(|upscaler| upscaler.needs_camera()).and_then(|_| pengvin_loader::script_hook::camera()),
        near: f(5),
        far: f(6),
        fov: f(7),
    };
    let done = pengvin_gpu::external::upscale(
        title.list.cast_const(),
        [r(0), r(1), r(2), r(6)],
        [r(3), r(4), r(5)],
        if dlss.is_some() { pengvin_gpu::upscaler::Provider::Dlss } else { fsr },
        |u| {
            if let Some(upscaler) = dlss.as_mut() {
                match upscaler.record(u, &frame) {
                    Ok(active) => {
                        pengvin_gpu::upscaler::dlss(active);
                        code = OK;
                        return true;
                    }
                    Err(why) => {
                        tracing::error!(why, n, "DLSS: could not record an upscaling; AMD's upscaler runs this context from here on");
                        *dlss = None;
                    }
                }
            }
            let input = |i: &pengvin_gpu::external::Image| Resource {
                resource: i.image as usize as *mut c_void,
                description: i.description,
                state: read,
            };
            let none = Resource { resource: null_mut(), description: [0; 8], state: read };
            let pre_exposure = effective_pre_exposure(f(3), u.exposure.is_some());
            let mut dispatch = DispatchUpscale {
                list: u.cmd as *mut c_void,
                resources: [
                    input(&u.color),
                    input(&u.depth),
                    input(&u.motion),
                    u.exposure.as_ref().map_or(none, input),
                    u.reactive.as_ref().map_or(none, input),
                    u.transparency.as_ref().map_or(none, input),
                    Resource { state: UNORDERED_ACCESS, ..input(&u.output) },
                ],
                ..title
            };
            if backend == Upscaler::Dlss && pengvin_gpu::upscaler::dispatch().provider() == pengvin_gpu::upscaler::Provider::Dlss {
                dispatch.settings[4] |= 1;
            }
            dispatch.settings[3] = pre_exposure.to_bits();
            let strength = sharpness().get();
            if strength > 0.0 && matches!(fsr, pengvin_gpu::upscaler::Provider::Fsr3 | pengvin_gpu::upscaler::Provider::Fsr4) {
                dispatch.settings[0] = sharpened(dispatch.settings[0]);
                dispatch.settings[1] = strength.to_bits();
            }
            dispatch.header.next = null_mut();
            pengvin_gpu::external::hold_upscaler(u.cmd, &amd_lifetime);
            // SAFETY: the library's dispatch on PengVIn's images and command buffer; the context is live and held.
            code = unsafe { (host.dispatch)(&mut amd_handle, &raw mut dispatch.header) };
            once!(info, code, images = ?dispatch.resources.iter().map(|r| (r.resource, r.description)).collect::<Vec<_>>(),
                "FidelityFX: the first upscaling on AMD's upscaler DLL");
            pengvin_gpu::upscaler::dispatched(if code == OK { fsr } else { pengvin_gpu::upscaler::Provider::Unknown });
            code == OK
        },
        |u| {
            let f = |i: usize| f32::from_bits(title.settings[i]);
            pengvin_gpu::external::capture::record(
                u.cmd,
                &u.color,
                &u.depth,
                &u.motion,
                &u.output,
                pengvin_gpu::external::capture::FrameMeta {
                    render_size: title.render_size,
                    output_size: title.upscale_size,
                    jitter: title.jitter,
                    motion_scale: title.motion_scale,
                    frame_ms: f(2),
                    pre_exposure: f(3),
                    near: f(5),
                    far: f(6),
                    fov: f(7),
                    reset: u32::from(reset),
                    flags: ctx.description.flags,
                },
            );
            prepare_generation(&title, ctx.description.flags, u.cmd, &u.depth, &u.motion);
        },
    );
    match done {
        Ok(recorded) => {
            pengvin_gpu::external::upscaler_dispatched(recorded);
            if recorded { OK } else { code }
        }
        Err(why) => {
            once!(warn, why, "FidelityFX: an upscaling could not be given to AMD's upscaler DLL");
            PARAMETER
        }
    }
}

fn prepare_generation(
    title: &DispatchUpscale,
    flags: u32,
    cmd: pengvin_gpu::vk::ffi::VkCommandBuffer,
    depth: &pengvin_gpu::external::Image,
    motion: &pengvin_gpu::external::Image,
) {
    let f = |i: usize| f32::from_bits(title.settings[i]);
    let camera = pengvin_loader::script_hook::camera();
    pengvin_gpu::vk::framegen::prepare(cmd, depth, motion, pengvin_gpu::vk::framegen::Prepare {
        render: title.render_size,
        jitter: title.jitter,
        motion_scale: title.motion_scale,
        frame_ms: f(2),
        // Not the title's reset: it says reset on most upscalings (5708 of 7568), which would reset frame generation history.
        reset: false,
        upscale_reset: title.settings[4] & 0xff != 0,
        near: f(5),
        far: f(6),
        fov: f(7),
        metres: f(8),
        // The title's rendered camera, read by the script hook's last tick.
        camera: camera.unwrap_or_default(),
        camera_available: camera.is_some(),
    });
    pengvin_gpu::vk::dlssg::prepare(cmd, depth, motion, pengvin_gpu::vk::dlssg::Prepare {
        render: title.render_size,
        jitter: title.jitter,
        motion_scale: title.motion_scale,
        near: f(5),
        far: f(6),
        fov: f(7),
        upscaler_flags: flags,
        camera,
        frame_ms: f(2),
        metres: f(8),
    });
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "fidelityfx",
        dlls: &["amd_fidelityfx_loader_xbox.dll"],
        exports: vec![
            hle_export!(ffxConfigure),
            hle_export!(ffxCreateContext),
            hle_export!(ffxDestroyContext),
            hle_export!(ffxDispatch),
            hle_export!(ffxQuery),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description() -> CreateUpscale {
        CreateUpscale {
            header: Header { kind: CREATE_UPSCALE, next: null_mut() },
            flags: 0, max_render: [1280, 720], max_output: [1920, 1080], message: None,
        }
    }

    fn provider(generation: u32) -> Amd {
        let header = Header { kind: 0, next: null_mut() };
        Amd {
            handle: 0, name: "4.1".into(), model: "fp8", generation, lifetime: Arc::new(()),
            chain: (
                Box::new(description()),
                Box::new(VkBackend { header, device: 0, physical_device: 0, get_device_proc_addr: 0 }),
                Box::new(UpscaleVersion { header, version: 0 }),
                Box::new(OverrideVersion { header, id: 0 }),
            ),
        }
    }

    fn session() -> Session {
        Session {
            amd: provider(0), retired: Vec::new(), checked: 0, dlss: None, intel: None,
            retiring: Vec::new(), last: None, models: Models::default(), fsr: pengvin_gpu::upscaler::Provider::Fsr4,
        }
    }

    #[test]
    fn old_providers_are_collected_as_their_command_buffers_complete() {
        let mut s = session();
        let in_flight = Arc::clone(&s.amd.lifetime);
        s.replace_amd(provider(1));
        s.replace_amd(provider(2));
        s.collect_amd();
        assert_eq!(s.checked, 2);
        assert_eq!(s.retired.len(), 1);
        assert_eq!(s.retired[0].generation, 0);
        drop(in_flight);
        s.collect_amd();
        assert!(s.retired.is_empty());
    }

    #[test]
    fn destroy_keeps_a_retired_provider_until_its_recorded_list_is_released() {
        let mut s = session();
        let list = Arc::clone(&s.amd.lifetime);
        let witness = Arc::downgrade(&list);
        s.replace_amd(provider(1));
        s.detach_amd();
        collect_detached();
        drop(list);
        assert!(witness.upgrade().is_some());
        collect_detached();
        assert!(witness.upgrade().is_none());
    }

    #[test]
    fn queries_follow_the_active_provider_without_changing_the_title_handle() {
        unsafe extern "win64" fn query(context: *mut *mut c_void, _: *mut Header) -> u32 {
            if context.is_null() { return OK; }
            unsafe { *context as usize as u32 }
        }
        let ctx = Arc::new(Context {
            description: description(), quality: Fsr4Preset::Quality, live: Mutex::new(Some(session())),
        });
        let mut token: *mut c_void = Arc::as_ptr(&ctx).cast_mut().cast();
        let key = token as usize;
        CONTEXTS.lock().unwrap().insert(key, Arc::clone(&ctx));
        for handle in [42, 73] {
            ctx.live.lock().unwrap().as_mut().unwrap().amd.handle = handle;
            let code = unsafe { provider_call(query, &mut token, null_mut()) };
            ctx.live.lock().unwrap().as_mut().unwrap().amd.handle = 0;
            assert_eq!(code, handle as u32);
            assert_eq!(token as usize, key);
        }
        CONTEXTS.lock().unwrap().remove(&key);
        assert_eq!(unsafe { provider_call(query, &mut token, null_mut()) }, PARAMETER);
        assert_eq!(unsafe { provider_call(query, null_mut(), null_mut()) }, OK);
    }
}
