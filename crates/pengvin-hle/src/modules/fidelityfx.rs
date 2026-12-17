//! Served by AMD's `amd_fidelityfx_upscaler_vk.dll` (FidelityFX SDK v2.4.0, MIT) when the `fsr4` folder of `paths.deps` holds it, else by the title's console DLL.
//! Creation, queries and dispatch name PengVIn's Vulkan device and images in place of the console's. Only the upscaler is served.
//! With `display.dlss = "m"` each upscaling is recorded by DLSS preset M (`pengvin_gpu::external::dlss`) instead of AMD's dispatch.
#![allow(non_snake_case)]
// Title code calls these through its import table.

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char, c_void};
use std::mem::offset_of;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock};
use pengvin_gpu::external::dlss;
use pengvin_loader::resolution::{Fsr4Preset, Upscaler};
use pengvin_probe::Mutex;

use crate::{HleModule, hle_export};

pub mod xess;

pub const DLL: &str = "amd_fidelityfx_upscaler_vk.dll";
pub const FRAMEGEN_DLL: &str = "amd_fidelityfx_framegeneration_vk.dll";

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

/// Whether the title's FidelityFX auto exposure is kept as the title set it (upstream `larp-gpu` FSR passes `title.flags` and `pre_exposure` through unchanged): `PENGVIN_FSR_AUTO_EXPOSURE` unset or anything but `"0"`. `"0"` restores the legacy PengVIn strip of `AUTO_EXPOSURE` at context creation and the `x9.6/1024` pre-exposure rescale in `effective_pre_exposure`.
fn fsr_auto_exposure() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("PENGVIN_FSR_AUTO_EXPOSURE").map_or(true, |v| v.trim() != "0")
    })
}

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

struct Selection {
    requested: Mutex<(Upscaler, Fsr4Preset)>,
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
    SELECTION.set(Selection { requested: Mutex::new((upscaler, quality)), dlss })
        .map_err(|_| "Upscaler already configured".to_owned())
}

pub fn switching() -> bool {
    SELECTION.get().is_some()
}

pub fn switch(upscaler: Upscaler, quality: Fsr4Preset) {
    if let Some(selection) = SELECTION.get() && upscaler.fidelityfx(quality).preset().is_some() {
        *selection.requested.lock().unwrap_or_else(|e| e.into_inner()) = (upscaler, quality);
    }
}

fn selected() -> (Upscaler, Fsr4Preset) {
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
    (backend, Fsr4Preset::asked().unwrap_or(Fsr4Preset::Quality))
}

struct Amd {
    handle: usize,
    name: String,
    model: &'static str,
    chain: (Box<CreateUpscale>, Box<VkBackend>, Box<UpscaleVersion>, Box<OverrideVersion>),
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
    base: Amd,
    other: Option<Amd>,
    dlss: Option<dlss::Upscaler>,
    intel: Option<xess::Context>,
    retiring: Vec<xess::Context>,
    last: Option<Upscaler>,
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

static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

fn framegen_asked() -> bool {
    crate::settings::settings().frame_generation
}

/// Call before the import registry is first built (once) so the title's own console DLL is not mapped.
pub fn ask(dir: &Path) -> Result<String, String> {
    let dir = std::path::absolute(dir).map_err(|e| e.to_string())?;
    if (switching() || !xess::requested()) && !dir.join(DLL).is_file() {
        return Err(format!("no {DLL} in {}", dir.display()));
    }
    let framegen = dir.join(FRAMEGEN_DLL).is_file();
    DIR.set(dir.clone()).ok().ok_or_else(|| String::from("FidelityFX is already asked for"))?;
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
    serve_framegen(dir, &mut what)?;
    Ok(Some(what))
}

fn serve_from(dir: &Path) -> Result<String, String> {
    let (host, version) = load(dir, DLL)?;
    let without_device = offered(host.query, null_mut())?;
    if without_device.is_empty() {
        return Err(format!("{DLL} offers no upscaler"));
    }
    HOST.set(host).ok().ok_or_else(|| String::from("FidelityFX is already served"))?;
    let names: Vec<_> = without_device.into_iter().map(|(_, n)| n).collect();
    let what = format!("AMD's FidelityFX upscaler {version} (FSR 4 where the device can run it; without a device it offers {})", names.join(", "));
    tracing::info!(folder = %dir.display(), what, "FidelityFX: AMD's upscaler DLL serves the title's upscaler");
    Ok(what)
}

fn serve_framegen(dir: &Path, what: &mut String) -> Result<(), String> {
    if dir.join(FRAMEGEN_DLL).is_file() {
        pengvin_loader::counter_polls::pace(FRAMEGEN_DLL);
        match load(dir, FRAMEGEN_DLL) {
            Ok((fg, version)) => {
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

pub(crate) fn serving() -> bool {
    DIR.get().is_some()
}

/// An import nothing answers is refused here rather than aborting the title when AMD's code first calls it.
///
/// # Safety
/// After `NativeTitle::finish`, on a thread with a TEB, once the title's runtime DLLs it imports
/// are mapped and attached.
pub unsafe fn map(dir: &Path, dll: &str) -> Result<(usize, Option<String>), String> {
    let path = dir.join(dll);
    let version = std::fs::read(&path).ok().and_then(|file| pengvin_win32::version::file_version(&file));
    let resolver = crate::HleResolver::new(crate::HostPolicy::none());
    // SAFETY: the caller's contract; the runtime DLLs are bound by name.
    let (base, late) = unsafe { pengvin_loader::load_late(dll, dir, &|_| false, &resolver) }
        .map_err(|e| format!("cannot load {dll}: {e:#}"))?
        .ok_or_else(|| format!("no {dll} in {}", dir.display()))?;
    let missing: Vec<&String> = late.iter().flat_map(|l| &l.bound.missing).collect();
    if !missing.is_empty() {
        return Err(format!("{dll} imports what nothing answers natively: {missing:?}"));
    }
    crate::runtime::set_image_path(base, &path);
    tracing::info!(dll, version = version.as_deref().unwrap_or("none"), base = format_args!("{base:#x}"), "FidelityFX: AMD's DLL loaded");
    Ok((base, version))
}

fn load(dir: &Path, dll: &str) -> Result<(Host, String), String> {
    // SAFETY: `attach`'s caller is after `finish`, on a thread with a TEB, the title's runtime
    // DLLs attached.
    let (base, version) = unsafe { map(dir, dll) }?;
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
        Ok((host, version))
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
    let Some(host) = HOST.get() else {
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
    let (backend, quality) = selected();
    let base = match make_amd(host, title, backend == Upscaler::Fsr3, dropped) {
        Ok(base) => base,
        Err(code) => return code,
    };
    unsafe { context.write(base.handle as *mut c_void) };
    let capacity = if switching() { title.max_output } else { title.max_render };
    pengvin_gpu::vk::framegen::upscaler(capacity, base.chain.0.flags);
    let fsr = pengvin_gpu::upscaler::created(&base.name, base.model);
    CONTEXTS.lock().unwrap_or_else(|e| e.into_inner()).insert(base.handle, Arc::new(Context {
        description: title,
        quality,
        live: Mutex::new(Some(Session {
            base, other: None, dlss: None, intel: None, retiring: Vec::new(), last: None, fsr,
        })),
    }));
    OK
}

fn make_amd(host: &Host, title: CreateUpscale, fsr3: bool, dropped: Vec<String>) -> Result<Amd, u32> {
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
        get_device_proc_addr: gdpa_for_dll(&device),
    });
    let mut upscale = Box::new(CreateUpscale {
        header: Header { kind: CREATE_UPSCALE, next: &raw mut backend.header },
        message: Some(message),
        // Legacy only (`PENGVIN_FSR_AUTO_EXPOSURE=0`): the title passes pre-exposure and no exposure image: deriving exposure from our non-finite colour can black out FSR 4 (#766). Otherwise the title's flags pass through (upstream).
        flags: if fsr4 && !fsr_auto_exposure() {
            title.flags & !AUTO_EXPOSURE
        } else {
            title.flags
        },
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
    let model = upscale_model(&resolved_version, device.fp8);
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
    // SAFETY: a context the DLL made.
    let code = unsafe { (host.destroy)(context, null()) };
    if code == OK {
        session.base.handle = 0;
        *live = None;
        let mut contexts = CONTEXTS.lock().unwrap_or_else(|e| e.into_inner());
        if contexts.get(&handle).is_some_and(|c| Arc::ptr_eq(c, &ctx)) {
            contexts.remove(&handle);
        }
        if contexts.is_empty() {
            pengvin_gpu::upscaler::destroyed();
        }
    }
    code
}

extern "win64" fn ffxConfigure(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    let Some(host) = HOST.get() else {
        return NO_PROVIDER;
    };
    // SAFETY: the title passes its context and descriptions.
    let code = unsafe { (host.configure)(context, desc) };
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
    let Some(host) = HOST.get() else {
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
        return unsafe { (host.query)(context, desc) };
    };
    // SAFETY: the device pointer inside the title's description, put back after the call.
    unsafe {
        let slot = desc.cast::<u8>().add(at).cast::<*mut c_void>();
        let title_device = slot.read_unaligned();
        slot.write_unaligned(device_context());
        let code = (host.query)(context, desc);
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
    // Upstream passes `pre_exposure` through when auto exposure is kept; the legacy rescale below applies only with `PENGVIN_FSR_AUTO_EXPOSURE=0`.
    if fsr_auto_exposure() || !has_exposure_texture {
        return title_pre_exposure;
    }
    let base = if title_pre_exposure.is_finite() && title_pre_exposure > 0.0 {
        title_pre_exposure
    } else {
        1.0
    };
    base * TITLE_EXPOSURE_PRE_SCALE
}

/// The dispatch's first settings word with its `enableSharpening` byte set to `on`, the padding bytes after it kept.
fn sharpened(word: u32, on: bool) -> u32 {
    word & !0xff | u32::from(on)
}

impl Session {
    fn select(&mut self, host: &Host, ctx: &Context, backend: Upscaler, render: [u32; 2]) {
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
        } else if self.dlss.is_none()
            && let Some(files) = SELECTION.get().map(|s| &s.dlss).or(crate::settings::settings().dlss.as_ref())
        {
            match dlss::Upscaler::new(files, description.flags, render, description.max_output) {
                Ok(engine) => self.dlss = Some(engine),
                Err(why) => tracing::error!(%why, "DLSS unavailable, using FidelityFX"),
            }
        }
        if matches!(backend, Upscaler::Fsr3 | Upscaler::Fsr4) && self.other.is_none()
            && self.base.name.starts_with("3.") != (backend == Upscaler::Fsr3)
        {
            match make_amd(host, ctx.description, backend == Upscaler::Fsr3, Vec::new()) {
                Ok(other) => self.other = Some(other),
                Err(code) => tracing::error!(code, "FidelityFX: using the original provider"),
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
    let (requested, quality) = selected();
    let backend = if quality == ctx.quality { requested } else { session.last.unwrap_or(requested) };
    let changed = session.last != Some(backend);
    session.retiring.retain(|ctx| Arc::strong_count(&ctx.lifetime) != 1);
    if changed {
        if session.last.is_some() {
            title.settings[4] |= 1;
        }
        session.select(host, &ctx, backend, title.render_size);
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
    let amd = session.other.as_ref().filter(|other| match backend {
        Upscaler::Fsr3 => other.name.starts_with("3."),
        Upscaler::Fsr4 => other.name.starts_with("4."),
        _ => false,
    }).unwrap_or(&session.base);
    if changed || pengvin_gpu::upscaler::dispatch().provider() == pengvin_gpu::upscaler::Provider::Xess {
        session.fsr = pengvin_gpu::upscaler::fsr(&amd.name, amd.model, Some(ctx.quality));
    }
    let mut amd_handle = amd.handle as *mut c_void;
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
    };
    let done = pengvin_gpu::external::upscale(
        title.list.cast_const(),
        [r(0), r(1), r(2), r(6)],
        [r(3), r(4), r(5)],
        |u| {
            if let Some(upscaler) = dlss.as_mut() {
                match upscaler.record(u, &frame) {
                    Ok(()) => {
                        pengvin_gpu::upscaler::dispatched(pengvin_gpu::upscaler::Provider::Dlss);
                        once!(info, render = ?title.render_size, output = ?title.upscale_size, "DLSS: preset M ran the upscaling");
                        code = OK;
                        return true;
                    }
                    Err(why) => {
                        tracing::error!(why, n, "DLSS: preset M could not record an upscaling; AMD's upscaler runs this context from here on");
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
            dispatch.settings[3] = pre_exposure.to_bits();
            if let Some(strength) = crate::settings::settings().fsr_sharpness {
                dispatch.settings[0] = sharpened(dispatch.settings[0], strength.get() > 0.0);
                dispatch.settings[1] = strength.get().to_bits();
            }
            dispatch.header.next = null_mut();
            // SAFETY: the library's dispatch on PengVIn's images and command buffer; the context is live and held.
            code = unsafe { (host.dispatch)(&mut amd_handle, &raw mut dispatch.header) };
            once!(info, code, images = ?dispatch.resources.iter().map(|r| (r.resource, r.description)).collect::<Vec<_>>(),
                "FidelityFX: the first upscaling on AMD's upscaler DLL");
            pengvin_gpu::upscaler::dispatched(if code == OK { fsr } else { pengvin_gpu::upscaler::Provider::Unknown });
            code == OK
        },
        |u| prepare_generation(&title, ctx.description.flags, u.cmd, &u.depth, &u.motion),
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
        near: f(5),
        far: f(6),
        fov: f(7),
        metres: f(8),
        // The title's rendered camera, read by the script hook's last tick.
        camera: camera.unwrap_or_default(),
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
