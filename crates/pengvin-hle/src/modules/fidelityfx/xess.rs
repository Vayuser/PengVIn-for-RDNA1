use super::{
    CREATE_UPSCALE, CreateUpscale, DISPATCH_UPSCALE, DispatchUpscale, Header, NO_PROVIDER, OK,
    PARAMETER, UNKNOWN_TYPE,
};
use crate::{HleModule, hle_export};
use pengvin_gpu::{
    external::xess::{self, View},
    vk::VkContext,
};
use pengvin_loader::resolution::Fsr4Preset;
use pengvin_probe::Mutex;
use std::{
    collections::BTreeMap,
    ffi::{c_char, c_void},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};
mod compat;

pub const DLL: &str = "libxess.dll";
static REQUEST: OnceLock<(PathBuf, Fsr4Preset)> = OnceLock::new();
static API: OnceLock<Api> = OnceLock::new();
static CONTEXTS: Mutex<BTreeMap<usize, Arc<Mutex<Option<Context>>>>> = Mutex::new(BTreeMap::new());

pub fn ask(dir: &Path, framegen_dir: &Path, quality: Fsr4Preset) -> Result<(), String> {
    ask_with(dir, framegen_dir, None, quality)
}

pub fn ask_with(dir: &Path, framegen_dir: &Path, upscaler: Option<&Path>, quality: Fsr4Preset) -> Result<(), String> {
    offer(dir, quality)?;
    xess::request();
    super::ask_with(framegen_dir, upscaler)?;
    Ok(())
}

pub(super) fn offer(dir: &Path, quality: Fsr4Preset) -> Result<(), String> {
    REQUEST
        .set((
            std::path::absolute(dir).map_err(|e| e.to_string())?,
            quality,
        ))
        .map_err(|_request| "XeSS already requested")?;
    xess::offer();
    Ok(())
}

pub(crate) fn requested() -> bool {
    REQUEST.get().is_some()
}

#[repr(C)]
#[derive(Default)]
struct Init {
    output: [u32; 2],
    quality: u32,
    flags: u32,
    creation_mask: u32,
    visible_mask: u32,
    heaps: [u64; 4],
    cache: u64,
}

#[repr(C)]
#[derive(Default)]
struct Execute {
    color: View,
    motion: View,
    depth: View,
    exposure: View,
    responsive: View,
    output: View,
    jitter: [f32; 2],
    exposure_scale: f32,
    reset: u32,
    input: [u32; 2],
    offsets: [[u32; 2]; 6],
}
const _: () =
    assert!(size_of::<View>() == 48 && size_of::<Init>() == 64 && size_of::<Execute>() == 360);

type CreateContext = unsafe extern "win64" fn(usize, usize, usize, *mut usize) -> i32;
type Initialize = unsafe extern "win64" fn(usize, *const Init) -> i32;
type SetVelocityScale = unsafe extern "win64" fn(usize, f32, f32) -> i32;
type ExecuteFrame = unsafe extern "win64" fn(usize, usize, *const Execute) -> i32;
type DestroyContext = unsafe extern "win64" fn(usize) -> i32;

struct Api {
    preset: Fsr4Preset,
    version: String,
    create: CreateContext,
    init: Initialize,
    velocity: SetVelocityScale,
    execute: ExecuteFrame,
    destroy: DestroyContext,
}

fn check(name: &str, code: i32) -> Result<(), String> {
    if code < 0 {
        Err(format!("{name} failed ({code})"))
    } else {
        Ok(())
    }
}

pub fn attach_fg(dir: &Path) -> Result<(), String> {
    use pengvin_gpu::vk::dlssg::xefg;
    let ctx = VkContext::global().map_err(|e| e.to_string())?;
    if ctx.extensions.xefg.is_none() || ctx.dev.cmd_push_descriptor_set_khr.is_none() {
        return Err("XeFG requires robust access, integer dot products, push descriptors and 204 bytes of push constants".into());
    }
    let programs = std::fs::read(dir.join(xefg::ARCHIVE)).map_err(|e| format!("XeFG shaders: {e}"))?;
    let base = load_intel(dir, xefg::DLL, true)?;
    unsafe { xefg::install(base, &programs) }
}

fn load_intel(dir: &Path, dll: &str, fg: bool) -> Result<usize, String> {
    let resolver = compat::Compat {
        hle: crate::HleResolver::new(crate::HostPolicy::none()),
        frame_generation: fg,
    };
    let (base, modules) = unsafe { pengvin_loader::load_late(dll, dir, &|_| false, &resolver, false) }
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("missing {dll}"))?;
    if fg && !modules.iter().any(|m| m.base == base && m.name.eq_ignore_ascii_case(dll)) {
        return Err(format!("{dll} already loaded outside the XeFG loader"));
    }
    for module in modules {
        if !module.bound.missing.is_empty() {
            return Err(format!("{dll}: missing imports {:?}", module.bound.missing));
        }
    }
    crate::runtime::set_image_path(base, &dir.join(dll));
    Ok(base)
}

pub(super) fn attach() -> Result<String, String> {
    let (dir, preset) = REQUEST.get().ok_or("XeSS was not requested")?;
    let base = load_intel(dir, DLL, false)?;
    let load = |name: &str| {
        pengvin_loader::proc_address(base, name, &|_, _| None)
            .ok_or_else(|| format!("{DLL} has no {name}"))
    };
    let version: unsafe extern "win64" fn(*mut [u16; 4]) -> i32 =
        unsafe { std::mem::transmute(load("xessGetVersion")?) };
    let mut numbers = [0; 4];
    check("xessGetVersion", unsafe { version(&mut numbers) })?;
    let [major, minor, patch, _] = numbers;
    let version = format!("{major}.{minor}.{patch}");
    let vk = VkContext::global().map_err(|e| e.to_string())?;
    if !vk.extensions.mutable_descriptor_type {
        return Err("XeSS needs mutable descriptors enabled at device creation".into());
    }
    type Extensions = *mut *const *const c_char;
    let instance: unsafe extern "win64" fn(*mut u32, Extensions, *mut u32) -> i32 =
        unsafe { std::mem::transmute(load("xessVKGetRequiredInstanceExtensions")?) };
    let device: unsafe extern "win64" fn(usize, usize, *mut u32, Extensions) -> i32 =
        unsafe { std::mem::transmute(load("xessVKGetRequiredDeviceExtensions")?) };
    let features: unsafe extern "win64" fn(usize, usize, *mut *mut c_void) -> i32 =
        unsafe { std::mem::transmute(load("xessVKGetRequiredDeviceFeatures")?) };
    let (mut count, mut names, mut min) = (0, std::ptr::null(), 0);
    check("xessVKGetRequiredInstanceExtensions", unsafe {
        instance(&mut count, &mut names, &mut min)
    })?;
    if count != 0 || min > vk.api_version {
        return Err("unsupported XeSS instance requirements".into());
    }
    check("xessVKGetRequiredDeviceExtensions", unsafe {
        device(vk.instance, vk.physical_device, &mut count, &mut names)
    })?;
    if count != 1
        || names.is_null()
        || unsafe { std::ffi::CStr::from_ptr(*names) } != c"VK_EXT_mutable_descriptor_type"
    {
        return Err("unsupported XeSS device extensions".into());
    }
    let mut chain = std::ptr::null_mut();
    check("xessVKGetRequiredDeviceFeatures", unsafe {
        features(vk.instance, vk.physical_device, &mut chain)
    })?;
    if chain.is_null() {
        return Err("XeSS did not provide device features".into());
    }
    let api = unsafe {
        Api {
            preset: *preset,
            version: version.clone(),
            create: std::mem::transmute::<usize, CreateContext>(load("xessVKCreateContext")?),
            init: std::mem::transmute::<usize, Initialize>(load("xessVKInit")?),
            velocity: std::mem::transmute::<usize, SetVelocityScale>(load("xessSetVelocityScale")?),
            execute: std::mem::transmute::<usize, ExecuteFrame>(load("xessVKExecute")?),
            destroy: std::mem::transmute::<usize, DestroyContext>(load("xessDestroyContext")?),
        }
    };
    API.set(api).map_err(|_api| "XeSS is already loaded")?;
    Ok(format!("Intel XeSS {version} (Vulkan)"))
}

pub(super) struct Context {
    pub(super) lifetime: Arc<()>,
    handle: usize,
    preset: Fsr4Preset,
    flags: u32,
    output: [u32; 2],
    frames: u64,
    velocity: Option<[f32; 2]>,
}

impl Context {
    pub(super) fn new(desc: &CreateUpscale, preset: Fsr4Preset) -> Result<Self, String> {
        let api = API.get().ok_or("XeSS is unavailable")?;
        create(api, desc, preset)
    }

    pub(super) fn record(&mut self, desc: &DispatchUpscale) -> Result<(), String> {
        let api = API.get().ok_or("XeSS is unavailable")?;
        dispatch(api, self.handle, self, desc)
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        if self.handle != 0 && let Some(api) = API.get() {
            let code = unsafe { (api.destroy)(self.handle) };
            tracing::info!(code, frames = self.frames, "XeSS: context retired");
        }
    }
}

fn create(api: &Api, desc: &CreateUpscale, preset: Fsr4Preset) -> Result<Context, String> {
    let vk = VkContext::global().map_err(|e| e.to_string())?;
    let quality = match preset {
        Fsr4Preset::NativeAA => 106,
        Fsr4Preset::UltraQuality => 104,
        Fsr4Preset::Quality => 103,
        Fsr4Preset::Balanced => 102,
        Fsr4Preset::Performance => 101,
        Fsr4Preset::UltraPerformance => 100,
    };
    let mut handle = 0;
    check("xessVKCreateContext", unsafe {
        (api.create)(vk.instance, vk.physical_device, vk.device, &mut handle)
    })?;
    let init = Init {
        output: desc.max_output,
        quality,
        flags: (1 << 8) | if desc.flags & 8 != 0 { 1 << 1 } else { 0 },
        ..Init::default()
    };
    let code = {
        let _queue = vk.graphics_queue().lock();
        unsafe { (api.init)(handle, &init) }
    };
    if let Err(e) = check("xessVKInit", code) {
        unsafe { (api.destroy)(handle) };
        return Err(e);
    }
    tracing::info!(version=%api.version,render=?desc.max_render,output=?init.output,quality,"XeSS: initialized on Vulkan");
    if !super::switching() {
        pengvin_gpu::vk::framegen::upscaler(desc.max_render, desc.flags);
    }
    Ok(Context {
        handle,
        lifetime: Arc::new(()),
        preset,
        flags: desc.flags,
        output: init.output,
        frames: 0,
        velocity: None,
    })
}

extern "win64" fn ffxCreateContext(
    context: *mut usize,
    desc: *const Header,
    _memory: usize,
) -> u32 {
    let Some(api) = API.get() else {
        return NO_PROVIDER;
    };
    if context.is_null() || desc.is_null() || unsafe { (*desc).kind } != CREATE_UPSCALE {
        return PARAMETER;
    }
    match create(api, unsafe { &*desc.cast::<CreateUpscale>() }, api.preset) {
        Ok(state) => {
            let handle = state.handle;
            CONTEXTS.lock().unwrap_or_else(|e| e.into_inner()).insert(handle, Arc::new(Mutex::new(Some(state))));
            unsafe { context.write(handle) };
            OK
        }
        Err(why) => {
            tracing::error!(%why,"XeSS: initialization failed");
            NO_PROVIDER
        }
    }
}

extern "win64" fn ffxDestroyContext(context: *mut usize, _memory: usize) -> u32 {
    let Some(api) = API.get() else {
        return NO_PROVIDER;
    };
    let Some(handle) = (unsafe { context.as_mut() }) else {
        return PARAMETER;
    };
    let Some(ctx) = CONTEXTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(handle)
    else {
        return PARAMETER;
    };
    let mut live = ctx.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut old) = live.take() else {
        return PARAMETER;
    };
    pengvin_gpu::external::finish_submitted();
    let code = unsafe { (api.destroy)(*handle) };
    old.handle = 0;
    *handle = 0;
    tracing::info!(code, frames = old.frames, "XeSS: context destroyed");
    if CONTEXTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty()
    {
        pengvin_gpu::upscaler::destroyed()
    }
    if code == 0 { OK } else { PARAMETER }
}

fn dispatch(
    api: &Api,
    handle: usize,
    ctx: &mut Context,
    d: &DispatchUpscale,
) -> Result<(), String> {
    let resource = |i: usize| d.resources[i].resource.cast_const();
    if ctx.velocity != Some(d.motion_scale) {
        let [x, y] = d.motion_scale;
        check("xessSetVelocityScale", unsafe {
            (api.velocity)(handle, x, y)
        })?;
        ctx.velocity = Some(d.motion_scale);
    }
    if ctx.output != d.upscale_size {
        return Err(format!("XeSS: output size changed to {:?}", d.upscale_size));
    }
    pengvin_gpu::d3d12x::discard_zero::upscaling(d.render_size, d.upscale_size);
    xess::record(
        d.list.cast_const(),
        [resource(0), resource(2), resource(1), resource(6)],
        |cmd, [color, motion, depth], output| {
            if [color, motion, depth]
                .iter()
                .any(|v| v.width < d.render_size[0] || v.height < d.render_size[1])
                || [output.width, output.height] != ctx.output
            {
                return Err("XeSS: image extents do not match the frame".into());
            }
            let exec = Execute {
                color,
                motion,
                depth,
                output,
                jitter: d.jitter,
                exposure_scale: 1.0,
                reset: u32::from(ctx.frames == 0 || d.settings[4] & 255 != 0),
                input: d.render_size,
                ..Execute::default()
            };
            pengvin_gpu::external::hold_upscaler(cmd, &ctx.lifetime);
            check("xessVKExecute", unsafe {
                (api.execute)(handle, cmd, &exec)
            })
        },
        |cmd, depth, motion| super::prepare_generation(d, ctx.flags, cmd, depth, motion),
    )?;
    if ctx.frames == 0
        || pengvin_gpu::upscaler::dispatch().provider() != pengvin_gpu::upscaler::Provider::Xess
    {
        pengvin_gpu::upscaler::xess(&api.version, ctx.preset);
    }
    if ctx.frames == 0 {
        tracing::info!(render=?d.render_size,output=?ctx.output,"XeSS: first xessVKExecute on the title command buffer");
    }
    ctx.frames += 1;
    Ok(())
}

extern "win64" fn ffxDispatch(context: *const usize, desc: *const Header) -> u32 {
    let result = dispatch_context(context, desc);
    if result != OK {
        pengvin_gpu::upscaler::destroyed();
    }
    result
}

fn dispatch_context(context: *const usize, desc: *const Header) -> u32 {
    let Some(api) = API.get() else {
        return NO_PROVIDER;
    };
    if context.is_null() || desc.is_null() || unsafe { (*desc).kind } != DISPATCH_UPSCALE {
        return PARAMETER;
    }
    let handle = unsafe { context.read() };
    let Some(ctx) = CONTEXTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&handle)
        .cloned()
    else {
        return PARAMETER;
    };
    let mut live = ctx.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = live.as_mut() else {
        return PARAMETER;
    };
    match dispatch(api, handle, state, unsafe { &*desc.cast() }) {
        Ok(()) => OK,
        Err(why) => {
            tracing::error!(%why,"XeSS: dispatch failed");
            PARAMETER
        }
    }
}
extern "win64" fn ffxConfigure(_: usize, desc: *const Header) -> u32 {
    unsupported(desc)
}

#[repr(C)]
struct PhaseCount {
    header: Header,
    render: u32,
    display: u32,
    count: *mut i32,
}

#[repr(C)]
struct Jitter {
    header: Header,
    index: i32,
    phases: i32,
    x: *mut f32,
    y: *mut f32,
}

fn halton(mut index: i32, base: i32) -> f32 {
    let (mut value, mut weight) = (0.0, 1.0);
    while index > 0 {
        weight /= base as f32;
        value += weight * (index % base) as f32;
        index /= base;
    }
    value - 0.5
}

extern "win64" fn ffxQuery(_: usize, desc: *const Header) -> u32 {
    let Some(header) = (unsafe { desc.as_ref() }) else {
        return PARAMETER;
    };
    match header.kind {
        0x1_0004 => {
            let q = unsafe { &*desc.cast::<PhaseCount>() };
            if q.render == 0 || q.display == 0 || q.count.is_null() {
                return PARAMETER;
            }
            let ratio = q.display as f32 / q.render as f32;
            let count = ((8.0 * ratio.powi(2)) as i32).max(1);
            unsafe { q.count.write(count) };
            tracing::info!(
                render = q.render,
                display = q.display,
                count,
                "XeSS: jitter phases"
            );
        }
        0x1_0005 => {
            let q = unsafe { &*desc.cast::<Jitter>() };
            if q.phases <= 0 || q.x.is_null() || q.y.is_null() {
                return PARAMETER;
            }
            let index = q.index.rem_euclid(q.phases) + 1;
            unsafe {
                q.x.write(halton(index, 2));
                q.y.write(halton(index, 3));
            }
        }
        _ => return unsupported(desc),
    }
    OK
}
fn unsupported(desc: *const Header) -> u32 {
    if let Some(h) = unsafe { desc.as_ref() } {
        tracing::warn!(kind = h.kind, "XeSS: unsupported FidelityFX query")
    }
    UNKNOWN_TYPE
}
pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xess",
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
