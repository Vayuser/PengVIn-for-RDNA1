//! NVIDIA DLSS frame generation on PengVIn's swapchain (`display.dlss_frame_generation = "lite"`, or `"full"`).
//!
//! NVIDIA ships the frame generation feature as a native Linux library (`libnvidia-ngx-dlssg.so`, DLSS SDK). It is
//! driven here directly, as an NGX core would: `NVSDK_NGX_VULKAN_Init_Ext2`, `CreateFeature1` and one
//! `EvaluateFeature` per generated frame, recorded into the presenter's command buffer. Its CUDA kernels reach the
//! card through dlssg-amd's nvxrt Vulkan layer, which implements `VK_NVX_binary_import` and
//! `VK_NVX_image_view_handle` with SPIR-V translated ahead of time into its kernel cache. The library asks NVML for
//! the GPU: the `pengvin-nvml` stand-in answers, loaded by path before the library so its `dlopen` finds it by
//! soname. All three are in the `dlssg` folder of `paths.deps`; `pengvin run` puts the layer's folder on
//! `VK_ADD_LAYER_PATH`.
//!
//! Per title frame: the upscaler's depth and motion vectors are copied into images of ours when the title
//! upscales ([`prepare`]); at its present the composed frame is copied out of the swapchain image and N-1 frames
//! between the frame before and this one are generated (`display.dlss_frame_generation_frames = N`, 2 to 6; one
//! evaluation each, at k/N of the way). The first is presented at once; a pacing thread presents the others and
//! then the real frame, each 1/N of the title's frame interval after the one before.

pub mod xefg;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pengvin_probe::{Condvar, Mutex};

use super::context::VkContext;
use super::ffi::*;

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// `display.dlss_frame_generation`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    /// DLSS-G 310.9.16's `LiteCandidateBlendingEnabled`: no refinement network; about 0.25 ms a generated frame
    /// on an RX 9070 (plus the per-real-frame part, 1.3 ms in all at 1440p, 1.8 ms at 4K).
    Lite,
    Full,
    #[serde(skip)]
    Xefg,
}

pengvin_core::choices!(Mode {
    Mode::Off => "Off",
    Mode::Lite => "Lite",
    Mode::Full => "Full",
});

pengvin_core::bounded!(
    /// `display.dlss_frame_generation_frames`: frames shown a title frame, the title's own and the generated ones.
    pub struct Shown(u32) = 2,
    n if (2..=6).contains(&n),
    "2 to 6 frames per rendered frame"
);

/// What frame generation was asked for, with the folder holding NVIDIA's library, the NVML stand-in and the layer.
#[derive(Clone, Debug)]
pub struct Asked {
    pub mode: Mode,
    pub shown: Shown,
    pub folder: PathBuf,
}

const LIBRARY_NAME: &str = "libnvidia-ngx-dlssg.so";

/// NVIDIA's frame generation library in `folder`: `libnvidia-ngx-dlssg.so`, else the newest versioned
/// `libnvidia-ngx-dlssg.so.*` as the DLSS SDK ships it.
pub fn library_in(folder: &Path) -> Option<PathBuf> {
    let names: Vec<String> = std::fs::read_dir(folder)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    library_name(names.iter().map(String::as_str)).map(|name| folder.join(name))
}

/// Of a folder's file names, the library's: the plain name first, else the highest version.
fn library_name<'a>(names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(Option<Vec<u64>>, &str)> = None;
    for name in names {
        let Some(rest) = name.strip_prefix(LIBRARY_NAME) else {
            continue;
        };
        // `None` (the plain name) sorts above every version.
        let rank = match rest.strip_prefix('.') {
            None if rest.is_empty() => None,
            Some(version) => match version.split('.').map(str::parse).collect::<Result<Vec<u64>, _>>() {
                Ok(parts) => Some(parts),
                Err(_) => continue,
            },
            None => continue,
        };
        let better = match &best {
            None => true,
            Some((None, _)) => false,
            Some((Some(held), _)) => rank.as_ref().is_none_or(|r| r > held),
        };
        if better {
            best = Some((rank, name));
        }
    }
    best.map(|(_, name)| name)
}

/// The NVML stand-in in `folder` (the `pengvin-nvml` crate's build).
pub const NVML: &str = "libnvidia-ml.so.1";
/// The nvxrt layer's folder in `folder`: `nvxrt_layer.json` and `libVkLayer_nvxrt.so`.
pub const LAYER_FOLDER: &str = "nvxrt";

static NEXT: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);

pub fn switch(mode: Mode, shown: Shown, amd: bool) {
    let choice = match mode {
        Mode::Off => if amd { 2 } else { 1 },
        Mode::Xefg => 0x32,
        Mode::Lite => 0x10 | shown.get() as usize,
        Mode::Full => 0x20 | shown.get() as usize,
    };
    NEXT.store(choice, Ordering::Release);
}

pub(crate) fn apply_switch() -> bool {
    if NEXT.load(Ordering::Acquire) == 0 {
        return false;
    }
    let choice = NEXT.swap(0, Ordering::AcqRel);
    if choice == 0 || choice == LIVE.load(Ordering::Relaxed) {
        return false;
    }
    let old = (mode(), requested_frames());
    LIVE.store(choice, Ordering::Release);
    super::framegen::switch(choice == 2);
    let new = (mode(), requested_frames());
    if new.0.is_none() {
        release_inputs();
    }
    tracing::info!(?old, ?new, amd = choice == 2, "Frame generation switched at present");
    old != new
}

fn mode() -> Option<Mode> {
    match LIVE.load(Ordering::Acquire) {
        0 if crate::settings::settings().xefg.as_ref().is_some_and(|a| a.enabled) => Some(Mode::Xefg),
        0x32 => Some(Mode::Xefg),
        0 => crate::settings::settings().dlssg.as_ref().map(|a| a.mode).filter(|m| *m != Mode::Off),
        0x12..=0x16 => Some(Mode::Lite),
        0x22..=0x26 => Some(Mode::Full),
        _ => None,
    }
}

pub(crate) fn provisioned() -> bool {
    crate::settings::settings().dlssg.is_some() && !GAVE_UP.load(Ordering::Acquire)
}

static GAVE_UP: AtomicBool = AtomicBool::new(false);
static GENERATED: AtomicU64 = AtomicU64::new(0);
static PRESENTED: AtomicUsize = AtomicUsize::new(0);
static DEVICE_READY: AtomicBool = AtomicBool::new(false);

/// Asked for and not given up on: the instance takes the layer and the swapchain is made for it.
pub fn wanted() -> bool {
    match mode() {
        Some(Mode::Xefg) => xefg::available(),
        Some(_) => !GAVE_UP.load(Ordering::Acquire),
        None => false,
    }
}

pub(crate) fn give_up(why: &str) {
    if mode() == Some(Mode::Xefg) { return xefg::failed(why); }
    nv_unavailable(why);
}

pub(crate) fn nv_unavailable(why: &str) {
    if provisioned() && !GAVE_UP.swap(true, Ordering::AcqRel) {
        release_inputs();
        tracing::error!(why, "NVIDIA frame generation: off for this run, frames are presented as the title renders them");
    }
}

pub fn generated_frames() -> u64 {
    GENERATED.load(Ordering::Relaxed)
}

pub(crate) fn state() -> Option<(super::framegen::FrameGen, u64)> {
    use super::framegen::FrameGen;
    mode()?;
    let state = if !active() {
        FrameGen::Wanted
    } else if crate::frame::samples_presents() {
        FrameGen::Paused
    } else {
        FrameGen::Served
    };
    Some((state, generated_frames()))
}

pub(crate) fn serving() -> bool {
    current().is_some()
}

pub fn current() -> Option<(Mode, usize)> {
    let shown = PRESENTED.load(Ordering::Acquire);
    if shown < 2 || !active() || crate::frame::samples_presents() {
        return None;
    }
    Some((mode()?, shown))
}

fn active() -> bool {
    wanted() && (mode() == Some(Mode::Xefg) || DEVICE_READY.load(Ordering::Acquire))
}

/// Generating frames: asked for, the device made for it, and not given up on.
pub(crate) fn generating() -> bool {
    active()
}

pub(crate) const LAYER: &CStr = c"VK_LAYER_NVXRT_nvx";
pub(crate) const EXTENSIONS: [&CStr; 2] = [c"VK_NVX_binary_import", c"VK_NVX_image_view_handle"];

#[repr(C)]
struct LayerProperties {
    name: [c_char; 256],
    spec_version: u32,
    implementation_version: u32,
    description: [c_char; 256],
}

type EnumerateLayers = unsafe extern "C" fn(*mut u32, *mut LayerProperties) -> VkResult;

/// The nvxrt layer for `vkCreateInstance`, when frame generation is wanted and the loader finds it
/// (`VK_ADD_LAYER_PATH`, which `pengvin run` points at the layer's folder).
pub(crate) fn instance_layer(lib: &VulkanLibrary) -> Option<&'static CStr> {
    if !provisioned() {
        return None;
    }
    // SAFETY: the loader's global command, by its C signature.
    let Some(enumerate) = (unsafe { lib.load_instance_fn::<EnumerateLayers>(0, c"vkEnumerateInstanceLayerProperties") }) else {
        nv_unavailable("the Vulkan loader has no vkEnumerateInstanceLayerProperties");
        return None;
    };
    let mut count = 0u32;
    // SAFETY: a count query.
    if unsafe { enumerate(&mut count, std::ptr::null_mut()) } != VK_SUCCESS {
        nv_unavailable("the Vulkan loader lists no layers");
        return None;
    }
    // SAFETY: plain C structures, all zeroes valid.
    let mut layers: Vec<LayerProperties> = (0..count).map(|_| unsafe { std::mem::zeroed() }).collect();
    // SAFETY: room for `count`.
    let res = unsafe { enumerate(&mut count, layers.as_mut_ptr()) };
    if res != VK_SUCCESS && res != VK_INCOMPLETE {
        nv_unavailable("the Vulkan loader lists no layers");
        return None;
    }
    layers.truncate(count as usize);
    // SAFETY: NUL-terminated names the loader wrote.
    let found = layers.iter().any(|l| unsafe { CStr::from_ptr(l.name.as_ptr()) } == LAYER);
    if !found {
        nv_unavailable("the nvxrt layer (VK_LAYER_NVXRT_nvx) is not among the Vulkan layers: pengvin run adds deps/dlssg/nvxrt to VK_ADD_LAYER_PATH");
        return None;
    }
    tracing::info!("NVIDIA frame generation: the instance is made with the nvxrt layer");
    Some(LAYER)
}

/// Whether the device took the NVX extensions; without them frame generation gives up.
pub(crate) fn device_made(extensions_enabled: bool) {
    if !provisioned() {
        return;
    }
    if extensions_enabled {
        DEVICE_READY.store(true, Ordering::Release);
        tracing::info!("NVIDIA frame generation: the device is made with VK_NVX_binary_import and VK_NVX_image_view_handle");
    } else {
        nv_unavailable("the device offers no VK_NVX_binary_import / VK_NVX_image_view_handle (the nvxrt layer is not in the instance)");
    }
}

/// Generated frames a title frame as asked for; the generator may give fewer ([`Generator::frames`]).
pub(crate) fn requested_frames() -> usize {
    if mode() == Some(Mode::Xefg) { return 1; }
    match LIVE.load(Ordering::Acquire) {
        0 => crate::settings::settings().dlssg.as_ref().map_or(1, |a| a.shown.get() as usize - 1),
        1 | 2 => 1,
        choice => (choice & 15) - 1,
    }
}

// ---------------------------------------------------------------------------------------------- NGX parameters

const NGX_SUCCESS: u32 = 1;
const NGX_FAIL: u32 = 0xBAD0_0000;
const NGX_VERSION_API: u32 = 0x15;
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;
const NGX_RESOURCE_VK_TYPE_IMAGEVIEW: u32 = 0;

fn ngx_ok(r: u32) -> bool {
    r & 0xFFF0_0000 != NGX_FAIL
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Value {
    U64(u64),
    F32(f32),
    F64(f64),
    U32(u32),
    I32(i32),
    Ptr(*mut c_void),
}

impl Value {
    fn as_f64(self) -> Option<f64> {
        Some(match self {
            Value::U64(v) => v as f64,
            Value::F32(v) => f64::from(v),
            Value::F64(v) => v,
            Value::U32(v) => f64::from(v),
            Value::I32(v) => f64::from(v),
            Value::Ptr(_) => return None,
        })
    }

    fn as_u64(self) -> Option<u64> {
        Some(match self {
            Value::U64(v) => v,
            Value::F32(v) => v as u64,
            Value::F64(v) => v as u64,
            Value::U32(v) => u64::from(v),
            Value::I32(v) => v as i64 as u64,
            Value::Ptr(_) => return None,
        })
    }
}

/// `NVSDK_NGX_Parameter` as the library calls it: a C++ object whose first word is its vtable (Itanium ABI, no
/// virtual destructor). The overloads in declaration order: `Set` for unsigned long long, float, double,
/// unsigned int, int, ID3D11Resource*, ID3D12Resource*, void*; `Get` for the same; `Reset`.
#[repr(C)]
struct Params {
    vtable: *const ParamsVtable,
    values: Mutex<BTreeMap<CString, Value>>,
}

#[repr(C)]
struct ParamsVtable {
    set_u64: unsafe extern "C" fn(*mut Params, *const c_char, u64),
    set_f32: unsafe extern "C" fn(*mut Params, *const c_char, f32),
    set_f64: unsafe extern "C" fn(*mut Params, *const c_char, f64),
    set_u32: unsafe extern "C" fn(*mut Params, *const c_char, u32),
    set_i32: unsafe extern "C" fn(*mut Params, *const c_char, i32),
    set_d3d11: unsafe extern "C" fn(*mut Params, *const c_char, *mut c_void),
    set_d3d12: unsafe extern "C" fn(*mut Params, *const c_char, *mut c_void),
    set_ptr: unsafe extern "C" fn(*mut Params, *const c_char, *mut c_void),
    get_u64: unsafe extern "C" fn(*const Params, *const c_char, *mut u64) -> u32,
    get_f32: unsafe extern "C" fn(*const Params, *const c_char, *mut f32) -> u32,
    get_f64: unsafe extern "C" fn(*const Params, *const c_char, *mut f64) -> u32,
    get_u32: unsafe extern "C" fn(*const Params, *const c_char, *mut u32) -> u32,
    get_i32: unsafe extern "C" fn(*const Params, *const c_char, *mut i32) -> u32,
    get_d3d11: unsafe extern "C" fn(*const Params, *const c_char, *mut *mut c_void) -> u32,
    get_d3d12: unsafe extern "C" fn(*const Params, *const c_char, *mut *mut c_void) -> u32,
    get_ptr: unsafe extern "C" fn(*const Params, *const c_char, *mut *mut c_void) -> u32,
    reset: unsafe extern "C" fn(*mut Params),
}

/// # Safety
/// `this` is a live [`Params`] and `name` a NUL-terminated string.
unsafe fn put(this: *const Params, name: *const c_char, v: Value) {
    if this.is_null() || name.is_null() {
        return;
    }
    // SAFETY: by the caller's contract.
    let (this, name) = unsafe { (&*this, CStr::from_ptr(name)) };
    this.values.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_owned(), v);
}

/// # Safety
/// As [`put`].
unsafe fn find(this: *const Params, name: *const c_char) -> Option<Value> {
    if this.is_null() || name.is_null() {
        return None;
    }
    // SAFETY: by the caller's contract.
    let (this, name) = unsafe { (&*this, CStr::from_ptr(name)) };
    this.values.lock().unwrap_or_else(|e| e.into_inner()).get(name).copied()
}

/// # Safety
/// As [`put`], and `out` writable.
unsafe fn give<T>(out: *mut T, v: Option<T>) -> u32 {
    match v {
        Some(v) if !out.is_null() => {
            // SAFETY: by the caller's contract.
            unsafe { out.write(v) };
            NGX_SUCCESS
        }
        _ => NGX_FAIL,
    }
}

unsafe extern "C" fn set_u64(this: *mut Params, name: *const c_char, v: u64) {
    // SAFETY: the library calls with the object we gave it and a parameter name.
    unsafe { put(this, name, Value::U64(v)) }
}
unsafe extern "C" fn set_f32(this: *mut Params, name: *const c_char, v: f32) {
    // SAFETY: as in `set_u64`.
    unsafe { put(this, name, Value::F32(v)) }
}
unsafe extern "C" fn set_f64(this: *mut Params, name: *const c_char, v: f64) {
    // SAFETY: as in `set_u64`.
    unsafe { put(this, name, Value::F64(v)) }
}
unsafe extern "C" fn set_u32(this: *mut Params, name: *const c_char, v: u32) {
    // SAFETY: as in `set_u64`.
    unsafe { put(this, name, Value::U32(v)) }
}
unsafe extern "C" fn set_i32(this: *mut Params, name: *const c_char, v: i32) {
    // SAFETY: as in `set_u64`.
    unsafe { put(this, name, Value::I32(v)) }
}
unsafe extern "C" fn set_ptr(this: *mut Params, name: *const c_char, v: *mut c_void) {
    // SAFETY: as in `set_u64`.
    unsafe { put(this, name, Value::Ptr(v)) }
}
unsafe extern "C" fn get_u64(this: *const Params, name: *const c_char, out: *mut u64) -> u32 {
    // SAFETY: as in `set_u64`, with a place for the value.
    unsafe { give(out, find(this, name).and_then(Value::as_u64)) }
}
unsafe extern "C" fn get_f32(this: *const Params, name: *const c_char, out: *mut f32) -> u32 {
    // SAFETY: as in `get_u64`.
    unsafe { give(out, find(this, name).and_then(Value::as_f64).map(|v| v as f32)) }
}
unsafe extern "C" fn get_f64(this: *const Params, name: *const c_char, out: *mut f64) -> u32 {
    // SAFETY: as in `get_u64`.
    unsafe { give(out, find(this, name).and_then(Value::as_f64)) }
}
unsafe extern "C" fn get_u32(this: *const Params, name: *const c_char, out: *mut u32) -> u32 {
    // SAFETY: as in `get_u64`.
    unsafe { give(out, find(this, name).and_then(Value::as_u64).map(|v| v as u32)) }
}
unsafe extern "C" fn get_i32(this: *const Params, name: *const c_char, out: *mut i32) -> u32 {
    // SAFETY: as in `get_u64`.
    unsafe { give(out, find(this, name).and_then(Value::as_u64).map(|v| v as i32)) }
}
unsafe extern "C" fn get_ptr(this: *const Params, name: *const c_char, out: *mut *mut c_void) -> u32 {
    // A number given for a pointer is taken as its address, as NGX's own map does.
    let v = match unsafe { find(this, name) } {
        Some(Value::Ptr(p)) => Some(p),
        Some(other) => other.as_u64().map(|a| a as usize as *mut c_void),
        None => None,
    };
    // SAFETY: as in `get_u64`.
    unsafe { give(out, v) }
}
unsafe extern "C" fn reset(this: *mut Params) {
    if !this.is_null() {
        // SAFETY: the object we gave the library.
        unsafe { &*this }.values.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

static PARAMS_VTABLE: ParamsVtable = ParamsVtable {
    set_u64,
    set_f32,
    set_f64,
    set_u32,
    set_i32,
    set_d3d11: set_ptr,
    set_d3d12: set_ptr,
    set_ptr,
    get_u64,
    get_f32,
    get_f64,
    get_u32,
    get_i32,
    get_d3d11: get_ptr,
    get_d3d12: get_ptr,
    get_ptr,
    reset,
};

impl Params {
    fn new() -> Box<Self> {
        Box::new(Self { vtable: &PARAMS_VTABLE, values: Mutex::new(BTreeMap::new()) })
    }

    fn as_ptr(&mut self) -> *mut c_void {
        (self as *mut Self).cast()
    }

    fn set(&self, name: &CStr, v: Value) {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_owned(), v);
    }

    fn u32(&self, name: &CStr, v: u32) {
        self.set(name, Value::U32(v));
    }

    fn f32(&self, name: &CStr, v: f32) {
        self.set(name, Value::F32(v));
    }

    fn ptr<T>(&self, name: &CStr, v: *const T) {
        self.set(name, Value::Ptr(v.cast_mut().cast()));
    }

    fn get(&self, name: &CStr) -> Option<Value> {
        self.values.lock().unwrap_or_else(|e| e.into_inner()).get(name).copied()
    }

    fn numbers(&self) -> Vec<(String, f64)> {
        self.values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v.as_f64()?)))
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------- the library

#[repr(C)]
#[derive(Clone, Copy)]
struct ImageViewInfo {
    view: VkImageView,
    image: VkImage,
    range: VkImageSubresourceRange,
    format: VkFormat,
    width: u32,
    height: u32,
}

/// `NVSDK_NGX_Resource_VK`: a union of the image view and buffer descriptions (the image view one is the larger),
/// its type, and whether the feature writes it.
#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    view: ImageViewInfo,
    kind: u32,
    read_write: bool,
}

const _: () = assert!(size_of::<ImageViewInfo>() == 48);
const _: () = assert!(size_of::<Resource>() == 56);

type InitExt2 = unsafe extern "C" fn(u64, *const u32, VkInstance, VkPhysicalDevice, VkDevice, *const c_void, *const c_void, u32, *const c_void) -> u32;
type Populate = unsafe extern "C" fn(*mut c_void) -> u32;
type CreateFeature = unsafe extern "C" fn(VkDevice, VkCommandBuffer, i32, *mut c_void, *mut *mut c_void) -> u32;
type EvaluateFeature = unsafe extern "C" fn(VkCommandBuffer, *const c_void, *mut c_void, *const c_void) -> u32;
type ReleaseFeature = unsafe extern "C" fn(*mut c_void) -> u32;
type SetUuid = unsafe extern "C" fn(*const u8);

struct Library {
    populate: Populate,
    create: CreateFeature,
    evaluate: EvaluateFeature,
    release: ReleaseFeature,
    /// `DLSSG.MultiFrameCountMax`: the most frames one title frame may generate (none when not reported).
    multi_frame_max: Option<u32>,
}

fn dl_error() -> String {
    // SAFETY: dlerror's message, NUL-terminated, or null.
    let e = unsafe { libc::dlerror() };
    if e.is_null() {
        "unknown".into()
    } else {
        // SAFETY: as above.
        unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
    }
}

fn open(path: &Path) -> Result<*mut c_void, String> {
    let c = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|why| format!("{}: {why}", path.display()))?;
    // SAFETY: a NUL-terminated path; the library stays loaded for the process.
    let h = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if h.is_null() { Err(format!("{}: {}", path.display(), dl_error())) } else { Ok(h) }
}

/// # Safety
/// `T` is the C function pointer type of `name` in the library `h`.
unsafe fn symbol<T: Copy>(h: *mut c_void, name: &CStr) -> Result<T, String> {
    debug_assert_eq!(size_of::<T>(), size_of::<usize>());
    // SAFETY: a loaded library and a NUL-terminated name.
    let f = unsafe { libc::dlsym(h, name.as_ptr()) };
    if f.is_null() {
        return Err(format!("no {} in the library", name.to_string_lossy()));
    }
    // SAFETY: by the caller's contract.
    Ok(unsafe { std::mem::transmute_copy(&f) })
}

#[repr(C)]
struct IdProperties {
    s_type: VkStructureType,
    next: *mut c_void,
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    device_luid: [u8; 8],
    device_node_mask: u32,
    device_luid_valid: VkBool32,
}

const STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES: VkStructureType = 1_000_071_004;

fn device_uuid(ctx: &VkContext) -> [u8; 16] {
    let mut id = IdProperties {
        s_type: STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
        next: std::ptr::null_mut(),
        device_uuid: [0; 16],
        driver_uuid: [0; 16],
        device_luid: [0; 8],
        device_node_mask: 0,
        device_luid_valid: 0,
    };
    let mut props = VkPhysicalDeviceProperties2 {
        sType: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        pNext: (&raw mut id).cast(),
        // SAFETY: plain C data.
        properties: unsafe { std::mem::zeroed() },
    };
    // SAFETY: a properties query with one chained structure of ours.
    unsafe { (ctx.inst.get_physical_device_properties2)(ctx.physical_device, &mut props) };
    id.device_uuid
}

pub fn needs_scalar_mma(gpu: super::host::MenuFacts) -> bool {
    use super::host::Rdna;
    gpu.radeon && matches!(gpu.rdna, Rdna::None | Rdna::Rdna2)
}

/// Loads the NVML stand-in and the library, and initialises NGX on PengVIn's device.
fn load(ctx: &'static VkContext, folder: &Path) -> Result<Library, String> {
    if needs_scalar_mma(ctx.host().menu)
        && !std::env::var_os("NVXRT_CACHE")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .is_some_and(|cache| cache.join("scalar").join(ctx.host().card.device.to_string()).is_file())
    {
        return Err(format!("DLSS-G needs scalar kernels for {}; run pengvin setup dlssg", ctx.device_name));
    }
    let nvml_path = folder.join(NVML);
    let nvml = open(&nvml_path).map_err(|e| format!("the NVML stand-in ({e}); cargo build -r -p pengvin-nvml makes it"))?;
    // SAFETY: the stand-in's setter, by its C signature.
    let set_uuid: SetUuid = unsafe { symbol(nvml, c"pengvin_nvml_stub_set_uuid") }
        .map_err(|e| format!("{}: {e} (not the pengvin-nvml crate's build)", nvml_path.display()))?;
    let uuid = device_uuid(ctx);
    // SAFETY: 16 bytes.
    unsafe { set_uuid(uuid.as_ptr()) };
    let path = library_in(folder).ok_or_else(|| format!("no libnvidia-ngx-dlssg.so in {}", folder.display()))?;
    let lib = open(&path)?;
    // SAFETY: the library's exports, by their C signatures (`nvsdk_ngx_vk.h`).
    let (init, mut library) = unsafe {
        (
            symbol::<InitExt2>(lib, c"NVSDK_NGX_VULKAN_Init_Ext2")?,
            Library {
                populate: symbol(lib, c"NVSDK_NGX_VULKAN_PopulateParameters_Impl")?,
                create: symbol(lib, c"NVSDK_NGX_VULKAN_CreateFeature1")?,
                evaluate: symbol(lib, c"NVSDK_NGX_VULKAN_EvaluateFeature")?,
                release: symbol(lib, c"NVSDK_NGX_VULKAN_ReleaseFeature")?,
                multi_frame_max: None,
            },
        )
    };
    // NGX's application data folder (its logs).
    let data = crate::settings::settings().cache.join("dlssg");
    let _ = std::fs::create_dir_all(&data);
    // `wchar_t` is 32 bits on Linux.
    let wide: Vec<u32> = data.to_string_lossy().chars().map(u32::from).chain(Some(0)).collect();
    let mut init_params = Params::new();
    // SAFETY: NGX's init on PengVIn's instance and device, which outlive it; the loader's proc-address functions.
    let r = unsafe {
        init(
            0x5045_4e47,
            wide.as_ptr(),
            ctx.instance,
            ctx.physical_device,
            ctx.device,
            ctx.lib.get_instance_proc_addr as *const c_void,
            ctx.inst.get_device_proc_addr as *const c_void,
            NGX_VERSION_API,
            init_params.as_ptr(),
        )
    };
    if !ngx_ok(r) {
        return Err(format!("NVSDK_NGX_VULKAN_Init_Ext2 failed ({r:#x})"));
    }
    let mut caps = Params::new();
    // SAFETY: the library fills our parameter object.
    let r = unsafe { (library.populate)(caps.as_ptr()) };
    library.multi_frame_max = caps.get(c"DLSSG.MultiFrameCountMax").and_then(Value::as_u64).map(|v| v.min(u64::from(u32::MAX)) as u32);
    let wanted_caps = ["DLSSG.MultiFrameCountMax", "FrameGeneration.Available", "FrameGeneration.NeedsUpdatedDriver"];
    let caps: Vec<_> = caps.numbers().into_iter().filter(|(k, _)| wanted_caps.contains(&k.as_str())).collect();
    tracing::info!(library = %path.display(), nvml = %nvml_path.display(), populate = format_args!("{r:#x}"), ?caps,
        uuid = ?uuid, "NVIDIA frame generation: the library is loaded and NGX initialised on PengVIn's device");
    Ok(library)
}

// ---------------------------------------------------------------------------------------------- images of ours

struct OwnImage {
    ctx: &'static VkContext,
    image: VkImage,
    memory: VkDeviceMemory,
    view: VkImageView,
    format: VkFormat,
    size: [u32; 2],
    aspect: VkFlags,
    layers: u32,
    /// Still in its first (undefined) layout: the next record moves it to GENERAL, where it stays.
    fresh: AtomicBool,
}

// SAFETY: Vulkan handles, destroyed once by `Drop`; the context is shared.
unsafe impl Send for OwnImage {}
unsafe impl Sync for OwnImage {}

impl OwnImage {
    fn new(ctx: &'static VkContext, size: [u32; 2], format: VkFormat, usage: VkFlags, aspect: VkFlags, what: &str) -> Result<Self, String> {
        Self::layers(ctx, size, format, usage, aspect, what, 1)
    }

    fn layers(ctx: &'static VkContext, size: [u32; 2], format: VkFormat, usage: VkFlags, aspect: VkFlags, what: &str, layers: u32) -> Result<Self, String> {
        let shared = ctx.shared_families.len() > 1;
        let info = VkImageCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: if format == VK_FORMAT_R8G8_SINT { VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT } else { 0 },
            imageType: VK_IMAGE_TYPE_2D,
            format,
            extent: VkExtent3D { width: size[0], height: size[1], depth: 1 },
            mipLevels: 1,
            arrayLayers: layers,
            samples: VK_SAMPLE_COUNT_1_BIT,
            tiling: VK_IMAGE_TILING_OPTIMAL,
            usage: usage | VK_IMAGE_USAGE_SAMPLED_BIT,
            sharingMode: if shared { VK_SHARING_MODE_CONCURRENT } else { VK_SHARING_MODE_EXCLUSIVE },
            queueFamilyIndexCount: if shared { ctx.shared_families.len() as u32 } else { 0 },
            pQueueFamilyIndices: if shared { ctx.shared_families.as_ptr() } else { std::ptr::null() },
            initialLayout: VK_IMAGE_LAYOUT_UNDEFINED,
        };
        let mut image = VK_NULL_HANDLE;
        // SAFETY: a plain description.
        let r = unsafe { (ctx.dev.create_image)(ctx.device, &info, std::ptr::null(), &mut image) };
        if r != VK_SUCCESS {
            return Err(format!("{what}: vkCreateImage {r}"));
        }
        let mut this = Self { ctx, image, memory: VK_NULL_HANDLE, view: VK_NULL_HANDLE, format, size, aspect, layers, fresh: AtomicBool::new(true) };
        let mut req = VkMemoryRequirements::default();
        // SAFETY: the image just made.
        unsafe { (ctx.dev.get_image_memory_requirements)(ctx.device, image, &mut req) };
        let ty = ctx
            .find_memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, 0)
            .ok_or_else(|| format!("{what}: no device-local memory type"))?;
        let alloc = VkMemoryAllocateInfo { sType: VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, pNext: std::ptr::null(), allocationSize: req.size, memoryTypeIndex: ty };
        // SAFETY: an allocation for the image, bound right after.
        let r = unsafe { (ctx.dev.allocate_memory)(ctx.device, &alloc, std::ptr::null(), &mut this.memory) };
        if r != VK_SUCCESS {
            return Err(format!("{what}: vkAllocateMemory {r} ({} MiB)", req.size >> 20));
        }
        // SAFETY: as above.
        let r = unsafe { (ctx.dev.bind_image_memory)(ctx.device, image, this.memory, 0) };
        if r != VK_SUCCESS {
            return Err(format!("{what}: vkBindImageMemory {r}"));
        }
        let view_info = VkImageViewCreateInfo {
            sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            image,
            viewType: if layers > 1 { VK_IMAGE_VIEW_TYPE_2D_ARRAY } else { VK_IMAGE_VIEW_TYPE_2D },
            format,
            components: VkComponentMapping::default(),
            subresourceRange: this.range(),
        };
        // SAFETY: a view of the bound image.
        let r = unsafe { (ctx.dev.create_image_view)(ctx.device, &view_info, std::ptr::null(), &mut this.view) };
        if r != VK_SUCCESS {
            return Err(format!("{what}: vkCreateImageView {r}"));
        }
        Ok(this)
    }

    fn range(&self) -> VkImageSubresourceRange {
        VkImageSubresourceRange { aspectMask: self.aspect, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: self.layers }
    }

    fn resource(&self, read_write: bool) -> Resource {
        Resource {
            view: ImageViewInfo { view: self.view, image: self.image, range: self.range(), format: self.format, width: self.size[0], height: self.size[1] },
            kind: NGX_RESOURCE_VK_TYPE_IMAGEVIEW,
            read_write,
        }
    }

    fn fits(&self, size: [u32; 2], format: VkFormat) -> bool {
        self.size == size && self.format == format
    }

    /// The barrier that brings a fresh image to GENERAL; none once it is there.
    fn to_general(&self) -> Option<VkImageMemoryBarrier2> {
        self.fresh.swap(false, Ordering::AcqRel).then(|| image_barrier(self.image, self.range(), VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_GENERAL))
    }
}

impl Drop for OwnImage {
    fn drop(&mut self) {
        let (ctx, device) = (self.ctx, self.ctx.device);
        // SAFETY: handles of ours that nothing records any more (see where each is dropped).
        unsafe {
            if self.view != VK_NULL_HANDLE {
                (ctx.dev.destroy_image_view)(device, self.view, std::ptr::null());
            }
            (ctx.dev.destroy_image)(device, self.image, std::ptr::null());
            if self.memory != VK_NULL_HANDLE {
                (ctx.dev.free_memory)(device, self.memory, std::ptr::null());
            }
        }
    }
}

fn image_barrier(image: VkImage, range: VkImageSubresourceRange, old: VkImageLayout, new: VkImageLayout) -> VkImageMemoryBarrier2 {
    VkImageMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        srcAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
        dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
        oldLayout: old,
        newLayout: new,
        srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
        image,
        subresourceRange: range,
    }
}

const COLOUR: VkImageSubresourceRange =
    VkImageSubresourceRange { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, baseMipLevel: 0, levelCount: 1, baseArrayLayer: 0, layerCount: 1 };

/// A full memory barrier plus `images`' layout changes.
fn barrier(ctx: &VkContext, cmd: VkCommandBuffer, images: &[VkImageMemoryBarrier2]) {
    let memory = VkMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        srcAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
        dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    };
    let dependency = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 1,
        pMemoryBarriers: &memory,
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: images.len() as u32,
        pImageMemoryBarriers: images.as_ptr(),
    };
    // SAFETY: a recording command buffer; the structures live through the call.
    unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dependency) };
}

fn copy(ctx: &VkContext, cmd: VkCommandBuffer, from: VkImage, to: VkImage, aspect: VkFlags, size: [u32; 2]) {
    let layers = VkImageSubresourceLayers { aspectMask: aspect, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 };
    let region = VkImageCopy2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_COPY_2,
        pNext: std::ptr::null(),
        srcSubresource: layers,
        srcOffset: VkOffset3D::default(),
        dstSubresource: layers,
        dstOffset: VkOffset3D::default(),
        extent: VkExtent3D { width: size[0], height: size[1], depth: 1 },
    };
    let info = VkCopyImageInfo2 {
        sType: VK_STRUCTURE_TYPE_COPY_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcImage: from,
        srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
        dstImage: to,
        dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
        regionCount: 1,
        pRegions: &region,
    };
    // SAFETY: as in `barrier`.
    unsafe { (ctx.dev.cmd_copy_image2)(cmd, &info) };
}

/// A same-size blit, which also swaps channel order (the swapchain's BGRA against the library's RGBA).
fn blit(ctx: &VkContext, cmd: VkCommandBuffer, (from, from_layout): (VkImage, VkImageLayout), (to, to_layout): (VkImage, VkImageLayout), size: [u32; 2]) {
    let layers = VkImageSubresourceLayers { aspectMask: VK_IMAGE_ASPECT_COLOR_BIT, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 };
    let corners = [VkOffset3D::default(), VkOffset3D { x: size[0] as i32, y: size[1] as i32, z: 1 }];
    let region = VkImageBlit2 {
        sType: VK_STRUCTURE_TYPE_IMAGE_BLIT_2,
        pNext: std::ptr::null(),
        srcSubresource: layers,
        srcOffsets: corners,
        dstSubresource: layers,
        dstOffsets: corners,
    };
    let info = VkBlitImageInfo2 {
        sType: VK_STRUCTURE_TYPE_BLIT_IMAGE_INFO_2,
        pNext: std::ptr::null(),
        srcImage: from,
        srcImageLayout: from_layout,
        dstImage: to,
        dstImageLayout: to_layout,
        regionCount: 1,
        pRegions: &region,
        filter: VK_FILTER_NEAREST,
    };
    // SAFETY: as in `barrier`.
    unsafe { (ctx.dev.cmd_blit_image2)(cmd, &info) };
}

// ---------------------------------------------------------------------------------------------- what the title gives

// FidelityFX resource descriptions (`ffx_api_types.h`, MIT): [type, format, width, height, depth, mips, flags, usage].
const FFX_R16G16_FLOAT: u32 = 18;
const FFX_R32_FLOAT: u32 = 28;
const FFX_USAGE_DEPTHTARGET: u32 = 1 << 2;
const FFX_USAGE_STENCILTARGET: u32 = 1 << 5;

// FidelityFX upscaler context flags.
const FFX_DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
const FFX_MOTION_VECTORS_JITTER_CANCELLATION: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_DEPTH_INFINITE: u32 = 1 << 4;

/// The VkFormat and aspect of an upscaler input by its FidelityFX description, as `external::upscale` made it.
fn input_format(d: &[u32; 8]) -> Option<(VkFormat, VkFlags)> {
    match (d[1], d[7] & (FFX_USAGE_DEPTHTARGET | FFX_USAGE_STENCILTARGET)) {
        (FFX_R32_FLOAT, 0) => Some((VK_FORMAT_R32_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT)),
        (FFX_R32_FLOAT, FFX_USAGE_DEPTHTARGET) => Some((VK_FORMAT_D32_SFLOAT, VK_IMAGE_ASPECT_DEPTH_BIT)),
        (FFX_R32_FLOAT, _) => Some((VK_FORMAT_D32_SFLOAT_S8_UINT, VK_IMAGE_ASPECT_DEPTH_BIT)),
        (FFX_R16G16_FLOAT, _) => Some((VK_FORMAT_R16G16_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT)),
        _ => None,
    }
}

/// What the title gave one upscaling that frame generation takes.
#[derive(Clone, Copy, Debug)]
pub struct Prepare {
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub near: f32,
    pub far: f32,
    /// Vertical, radians.
    pub fov: f32,
    /// The title's upscaler context flags (FidelityFX's): depth inverted or infinite, motion vectors at display
    /// resolution, jitter in the motion vectors.
    pub upscaler_flags: u32,
    /// The title's rendered camera (position, up, right, forward, world metres) when the script hook reads it.
    pub camera: Option<[[f32; 3]; 4]>,
}

struct Inputs {
    depth: OwnImage,
    motion: OwnImage,
}

struct Prepared<T> {
    // When the title records ahead of presentation, only queue order
    // identifies the present that consumes this submission.
    awaiting_present: Option<usize>,
    producer: Option<(VkCommandBuffer, u64)>,
    ready: Option<(VkSemaphore, u64)>,
    title_frame: u64,
    inputs: Arc<T>,
    values: Prepare,
}

const RING: usize = 3;

/// The images the upscalings' inputs are copied into, a few title frames' worth, and the frames prepared and not
/// yet presented. A slot is written again only when nothing else names it: a frame whose present has not taken its
/// inputs by then loses them (that present is shown as it is), and a slot a present still reads (the presenter
/// holds it until its frame's fence has passed) is replaced by fresh images instead of written over. So a present
/// never pairs a frame's values with another frame's depth and motion vectors, nor reads images being written.
struct Ring<T> {
    slots: [Option<Arc<T>>; RING],
    next: usize,
    frames: Vec<Prepared<T>>,
    /// Frames whose inputs were taken back before their present asked for them.
    lost: u64,
}

impl<T> Ring<T> {
    const fn new() -> Self {
        Self { slots: [const { None }; RING], next: 0, frames: Vec::new(), lost: 0 }
    }

    /// The images to copy `title_frame`'s inputs into: the next slot's, when they `fit` and nothing else names
    /// them, else new ones from `make` (the old ones go to `retire`). The frame is then recorded as prepared.
    fn prepare(
        &mut self,
        title_frame: u64,
        values: Prepare,
        fits: impl Fn(&T) -> bool,
        make: impl FnOnce() -> Result<T, String>,
        retire: impl FnOnce(Arc<T>),
    ) -> Result<Arc<T>, String> {
        let at = self.next;
        self.next = (at + 1) % RING;
        if let Some(held) = &self.slots[at] {
            let before = self.frames.len();
            self.frames.retain(|p| !Arc::ptr_eq(&p.inputs, held));
            self.lost += (before - self.frames.len()) as u64;
        }
        let reuse = self.slots[at].as_ref().is_some_and(|i| fits(i) && Arc::strong_count(i) == 1);
        if !reuse {
            let made = Arc::new(make()?);
            if let Some(old) = self.slots[at].replace(made) {
                retire(old);
            }
        }
        let inputs = Arc::clone(self.slots[at].as_ref().ok_or("no slot")?);
        // The title can record its next upscale while a worker is still processing
        // this origin. Keep the submitted copy until the matching present consumes it.
        self.frames.retain(|p| p.title_frame + 8 > title_frame);
        self.frames.push(Prepared { title_frame, awaiting_present: None, producer: None, ready: None, inputs: Arc::clone(&inputs), values });
        Ok(inputs)
    }

    fn enqueued(&mut self, queue: usize, cmds: &[VkCommandBuffer]) {
        let mut latest = None;
        for (index, frame) in self.frames.iter_mut().enumerate() {
            let Some((cmd, _)) = frame.producer else { continue };
            let Some(position) = cmds.iter().rposition(|&c| c == cmd) else { continue };
            frame.awaiting_present = Some(queue);
            latest = latest.max(Some((position, index)));
        }
        if let Some((_, index)) = latest {
            let winner = self.frames.remove(index);
            self.frames.retain(|p| p.awaiting_present != Some(queue));
            self.frames.push(winner);
        }
    }

    fn presented_on(&mut self, queue: usize, title_frame: u64) {
        for p in &mut self.frames {
            if p.awaiting_present == Some(queue) {
                if p.title_frame != title_frame {
                    once!(info, recorded = p.title_frame, title_frame, "Frame generation: paired a recording with its queued present");
                }
                p.awaiting_present = None;
                p.title_frame = title_frame;
            }
        }
    }

    /// `title_frame`'s inputs for its present, taken out of the ring with every older frame's.
    fn take(&mut self, title_frame: u64) -> Option<(Arc<T>, Prepare, (VkSemaphore, u64))> {
        let taken = self.frames.iter().rev().filter(|p| p.awaiting_present.is_none() && p.title_frame == title_frame)
            .find_map(|p| Some((Arc::clone(&p.inputs), p.values, p.ready?)));
        self.frames.retain(|p| p.title_frame > title_frame || p.awaiting_present.is_some() || p.producer.is_some());
        taken
    }
}

static RECORDING: AtomicBool = AtomicBool::new(false);
static RING_STATE: Mutex<Ring<Inputs>> = Mutex::new(Ring::new());
static CTX: OnceLock<&'static VkContext> = OnceLock::new();

fn release_inputs() {
    let old = {
        let mut ring = RING_STATE.lock().unwrap_or_else(|e| e.into_inner());
        RECORDING.store(false, Ordering::Release);
        std::mem::replace(&mut *ring, Ring::new())
    };
    drop(old);
}

/// Copies the depth and motion vectors the title gave its upscaler into images of ours, in the title's command
/// buffer right after the upscaling, for the present of this title frame. The images are the title's, in GENERAL.
/// The copies run in the title's list, before the present that reads them waits for that frame's work.
pub fn prepare(cmd: VkCommandBuffer, depth: &crate::external::Image, motion: &crate::external::Image, values: Prepare) {
    if !active() || crate::frame::samples_presents() {
        return;
    }
    let Some(ctx) = crate::d3d12x::backend::get().map(|vk| vk.ctx) else {
        return;
    };
    let _ = CTX.set(ctx);
    let (Some((depth_format, depth_aspect)), Some((motion_format, _))) = (input_format(&depth.description), input_format(&motion.description)) else {
        once!(warn, depth = ?depth.description, motion = ?motion.description, "Frame generation: the upscaler's depth or motion vectors are of a kind not copied; frames are not generated");
        return;
    };
    let depth_size = [depth.description[2], depth.description[3]];
    let motion_size = [motion.description[2], motion.description[3]];
    let title_frame = crate::frame::current();
    let turn = crate::d3d12x::sync::turn(cmd);
    if turn == 0 {
        return;
    }
    let mut ring = RING_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !active() {
        return;
    }
    let lost = ring.lost;
    let made = ring.prepare(
        title_frame,
        values,
        |i| i.depth.fits(depth_size, depth_format) && i.motion.fits(motion_size, motion_format),
        || {
            let usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
            let depth = OwnImage::new(ctx, depth_size, depth_format, usage, depth_aspect, "depth copy")?;
            let motion = OwnImage::new(ctx, motion_size, motion_format, usage, VK_IMAGE_ASPECT_COLOR_BIT, "motion vector copy")?;
            tracing::debug!(?depth_size, depth_format, ?motion_size, motion_format, "Frame generation: copies of the upscaler's depth and motion vectors are made");
            Ok(Inputs { depth, motion })
        },
        drop,
    );
    if ring.lost > lost {
        let lost = ring.lost;
        once!(info, lost, "Frame generation: a frame's inputs were needed again before its present took them; that present is shown as it is");
    }
    let inputs = match made {
        Ok(inputs) => inputs,
        Err(why) => {
            drop(ring);
            give_up(&format!("an image of ours could not be made: {why}"));
            return;
        }
    };
    let Some(frame) = ring.frames.last_mut() else { return };
    frame.producer = Some((cmd, turn));
    RECORDING.store(true, Ordering::Release);
    drop(ring);
    crate::d3d12x::sync::hold(cmd, Arc::clone(&inputs));
    let layouts = [&inputs.depth, &inputs.motion].map(|image| {
        image_barrier(image.image, image.range(), VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_GENERAL)
    });
    barrier(ctx, cmd, &layouts);
    copy(ctx, cmd, depth.image, inputs.depth.image, depth_aspect, depth_size);
    copy(ctx, cmd, motion.image, inputs.motion.image, VK_IMAGE_ASPECT_COLOR_BIT, motion_size);
    barrier(ctx, cmd, &[]);
    once!(info, title_frame, ?values, "Frame generation: the first title frame prepared");
}

pub(crate) fn enqueued(queue: usize, cmds: &[VkCommandBuffer]) {
    if RECORDING.load(Ordering::Acquire) {
        RING_STATE.lock().unwrap_or_else(|e| e.into_inner()).enqueued(queue, cmds);
    }
}

pub(crate) fn present_enqueued(queue: usize, title_frame: u64) {
    if active() {
        RING_STATE.lock().unwrap_or_else(|e| e.into_inner()).presented_on(queue, title_frame);
    }
}

pub(crate) fn submitted(cmds: &[VkCommandBuffer], point: (VkSemaphore, u64)) {
    if cmds.is_empty() || !RECORDING.load(Ordering::Acquire) {
        return;
    }
    let mut ring = RING_STATE.lock().unwrap_or_else(|e| e.into_inner());
    for frame in &mut ring.frames {
        if let Some((cmd, turn)) = frame.producer
            && cmds.contains(&cmd)
            && crate::d3d12x::sync::turn(cmd) == turn
        {
            once!(info, title_frame = frame.title_frame, turn, ?point, "Frame generation: first producer submitted");
            frame.ready = Some(point);
            frame.producer = None;
        }
    }
    RECORDING.store(ring.frames.iter().any(|frame| frame.producer.is_some()), Ordering::Release);
}

fn prepared(title_frame: u64) -> Option<(Arc<Inputs>, Prepare, (VkSemaphore, u64))> {
    let mut ring = RING_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !ring.frames.is_empty() && !ring.frames.iter().any(|f| f.title_frame == title_frame && f.ready.is_some()) {
        once!(info, title_frame, lost = ring.lost,
            pending = ?ring.frames.iter().map(|f| (f.title_frame, f.producer, f.ready)).collect::<Vec<_>>(),
            "Frame generation: no submitted inputs for this present");
    }
    ring.take(title_frame)
}

// ---------------------------------------------------------------------------------------------- camera matrices

/// Row-major, row vectors (`v * M`), as Streamline and DLSS-G take them.
type M4 = [[f32; 4]; 4];

const IDENTITY: M4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut r = [[0.0f32; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            r[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}

fn invert(m: &M4) -> Option<M4> {
    let mut a = [[0.0f64; 8]; 4];
    for i in 0..4 {
        for j in 0..4 {
            a[i][j] = f64::from(m[i][j]);
        }
        a[i][4 + i] = 1.0;
    }
    for c in 0..4 {
        let p = (c..4).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        let d = a[c][c];
        a[c].iter_mut().for_each(|v| *v /= d);
        for r in 0..4 {
            if r != c {
                let f = a[r][c];
                let row = a[c];
                a[r].iter_mut().zip(row).for_each(|(v, x)| *v -= f * x);
            }
        }
    }
    let mut r = [[0.0f32; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            r[i][j] = a[i][4 + j] as f32;
        }
    }
    Some(r)
}

/// D3D's left-handed perspective (view x right, y up, z forward; depth 0 near 1 far, or 1 near 0 far inverted).
fn view_to_clip(fov_y: f32, aspect: f32, near: f32, far: f32, inverted: bool, infinite: bool) -> M4 {
    let ys = 1.0 / (fov_y * 0.5).tan();
    let xs = ys / aspect;
    let infinite = infinite || !far.is_finite() || far <= near;
    let (a, b) = match (inverted, infinite) {
        (false, false) => (far / (far - near), -near * far / (far - near)),
        (true, false) => (near / (near - far), -far * near / (near - far)),
        (false, true) => (1.0, -near),
        (true, true) => (0.0, near),
    };
    [[xs, 0.0, 0.0, 0.0], [0.0, ys, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]
}

/// Camera to world from the title's camera (position, up, right, forward), with the position left out: only the
/// camera's motion between two frames matters, and leaving the world origin out keeps f32 precision (as
/// Streamline's `calcCameraToPrevCamera` does).
fn view_to_world(camera: &[[f32; 3]; 4], origin: [f32; 3]) -> M4 {
    let [pos, up, right, fwd] = *camera;
    let row = |v: [f32; 3], w: f32| [v[0], v[1], v[2], w];
    [row(right, 0.0), row(up, 0.0), row(fwd, 0.0), [pos[0] - origin[0], pos[1] - origin[1], pos[2] - origin[2], 1.0]]
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Camera {
    view_to_clip: M4,
    clip_to_view: M4,
    clip_to_prev_clip: M4,
    prev_clip_to_clip: M4,
}

const IDENTITY_CAMERA: Camera = Camera { view_to_clip: IDENTITY, clip_to_view: IDENTITY, clip_to_prev_clip: IDENTITY, prev_clip_to_clip: IDENTITY };

/// This frame's camera matrices from its camera and projection and the previous frame's; identity when the camera
/// is not known (the motion vectors, which include the camera's motion, then carry it all).
fn camera_matrices(now: &Prepare, before: Option<&Prepare>, aspect: f32) -> Camera {
    let known = |p: &Prepare| p.camera.filter(|_| p.fov > 0.0 && p.near > 0.0);
    let (Some(camera), Some((before, prev_camera))) = (known(now), before.and_then(|b| Some((b, known(b)?)))) else {
        return IDENTITY_CAMERA;
    };
    let projection = |p: &Prepare| {
        let f = p.upscaler_flags;
        view_to_clip(p.fov, aspect, p.near, p.far, f & FFX_DEPTH_INVERTED != 0, f & FFX_DEPTH_INFINITE != 0)
    };
    let view_to_clip = projection(now);
    let prev_view_to_clip = projection(before);
    let origin = camera[0];
    let now_to_world = view_to_world(&camera, origin);
    let prev_to_world = view_to_world(&prev_camera, origin);
    let (Some(clip_to_view), Some(world_to_prev)) = (invert(&view_to_clip), invert(&prev_to_world)) else {
        return IDENTITY_CAMERA;
    };
    let view_to_prev_view = mul(&now_to_world, &world_to_prev);
    let clip_to_prev_clip = mul(&mul(&clip_to_view, &view_to_prev_view), &prev_view_to_clip);
    let prev_clip_to_clip = invert(&clip_to_prev_clip).unwrap_or(IDENTITY);
    Camera { view_to_clip, clip_to_view, clip_to_prev_clip, prev_clip_to_clip }
}

// ---------------------------------------------------------------------------------------------- the feature

struct Feature {
    library: &'static Library,
    handle: *mut c_void,
    size: [u32; 2],
    format: VkFormat,
    render: [u32; 2],
    params: Box<Params>,
}

impl Feature {
    fn create(ctx: &'static VkContext, library: &'static Library, mode: Mode, size: [u32; 2], format: VkFormat, render: [u32; 2]) -> Result<Self, String> {
        let mut params = Params::new();
        params.u32(c"CreationNodeMask", 1);
        params.u32(c"VisibilityNodeMask", 1);
        params.u32(c"DLSSG.Width", size[0]);
        params.u32(c"DLSSG.Height", size[1]);
        params.u32(c"DLSSG.BackbufferFormat", format as u32);
        params.u32(c"DLSSG.RenderWidth", render[0]);
        params.u32(c"DLSSG.RenderHeight", render[1]);
        if mode == Mode::Lite {
            // DLSS-G runs Lite only with UI recomposition off at creation; with it on it silently runs the full
            // model (measured by dlssg-amd on captured frames). The title's HUD is generated with the scene.
            params.u32(c"DLSSG.LiteCandidateBlendingEnabled", 1);
            params.u32(c"DLSSG.UserInterfaceRecompositionEnabled", 0);
        }
        let mut handle: *mut c_void = std::ptr::null_mut();
        let mut code = NGX_FAIL;
        let started = Instant::now();
        let submitted = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            // SAFETY: NGX's create on PengVIn's device, recording into a command buffer of ours.
            code = unsafe { (library.create)(ctx.device, cmd, NGX_FEATURE_FRAME_GENERATION, params.as_ptr(), &mut handle) };
            Ok(())
        });
        if let Err(why) = submitted {
            return Err(format!("the creation's submission failed: {why}"));
        }
        if !ngx_ok(code) || handle.is_null() {
            return Err(format!("NVSDK_NGX_VULKAN_CreateFeature1 failed ({code:#x})"));
        }
        tracing::info!(?size, format, ?render, ?mode, ms = started.elapsed().as_millis() as u64,
            "NVIDIA frame generation: the feature is made");
        Ok(Self { library, handle, size, format, render, params })
    }

    fn fits(&self, size: [u32; 2], format: VkFormat, render: [u32; 2]) -> bool {
        self.size == size && self.format == format && render[0] <= self.render[0] && render[1] <= self.render[1]
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        // SAFETY: our handle, after the queue that ran its evaluations went idle (see where features are dropped).
        let r = unsafe { (self.library.release)(self.handle) };
        tracing::info!(code = format_args!("{r:#x}"), "NVIDIA frame generation: the feature is released");
    }
}

// SAFETY: used by the presenter alone.
unsafe impl Send for Feature {}

// ---------------------------------------------------------------------------------------------- pacing

struct Pending {
    timing: Option<u64>,
    generated: bool,
    swapchain: VkSwapchainKHR,
    index: u32,
    wait: VkSemaphore,
    due: Instant,
}

struct Pacer {
    /// `None` only in tests: nothing is presented.
    ctx: Option<&'static VkContext>,
    /// In presentation order: a title frame's later generated frames, then its real frame.
    pending: Mutex<std::collections::VecDeque<Pending>>,
    wake: Condvar,
    /// A paced present came back out of date or suboptimal: the swapchain is made again at the next present.
    stale: AtomicBool,
    #[cfg(test)]
    flushed: AtomicU64,
    /// Set (under `pending`) when the generator goes: the thread presents what is pending and ends.
    stop: AtomicBool,
}

impl Pacer {
    fn start(ctx: Option<&'static VkContext>) -> Result<(Arc<Self>, std::thread::JoinHandle<()>), String> {
        let pacer = Arc::new(Self {
            ctx,
            pending: Mutex::new(std::collections::VecDeque::new()),
            wake: Condvar::new(),
            stale: AtomicBool::new(false),
            #[cfg(test)]
            flushed: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let run = Arc::clone(&pacer);
        let thread = std::thread::Builder::new()
            .name("pengvin-dlssg-pace".into())
            .spawn(move || run.run())
            .map_err(|e| format!("the pacing thread could not start: {e}"))?;
        Ok((pacer, thread))
    }

    /// Ends the pacing thread, after it presented what was pending, and waits for it.
    fn stop(&self, thread: std::thread::JoinHandle<()>) {
        {
            let _pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            self.stop.store(true, Ordering::Release);
        }
        self.wake.notify_all();
        let _ = thread.join();
    }

    fn run(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.stop.load(Ordering::Acquire) {
                self.present_all_now(&mut pending);
                return;
            }
            let due = pending.front().map(|p| p.due);
            match due {
                None => pending = self.wake.wait(pending).unwrap_or_else(|e| e.into_inner()),
                Some(due) => {
                    let now = Instant::now();
                    if now < due {
                        pending = self.wake.wait_timeout(pending, due - now).unwrap_or_else(|e| e.into_inner()).0;
                    } else if let Some(p) = pending.pop_front() {
                        self.present(&p);
                    }
                }
            }
        }
    }

    /// Presents `p` on the graphics queue. Callers hold `pending`, so presents keep their order.
    fn present(&self, p: &Pending) -> VkResult {
        #[cfg(test)]
        self.flushed.fetch_add(1, Ordering::Relaxed);
        let guard = super::shown::presenting();
        let timed = p.timing.is_some() && super::shown::may_time(p.swapchain);
        let timing = super::swapchain::present_timing(None, p.timing.unwrap_or_default(), |_| None);
        let timings = VkPresentTimingsInfoEXT {
            sType: VK_STRUCTURE_TYPE_PRESENT_TIMINGS_INFO_EXT,
            pNext: std::ptr::null(),
            swapchainCount: 1,
            pTimingInfos: &timing,
        };
        let info = VkPresentInfoKHR {
            sType: VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
            pNext: if timed { (&raw const timings).cast() } else { std::ptr::null() },
            waitSemaphoreCount: 1,
            pWaitSemaphores: &p.wait,
            swapchainCount: 1,
            pSwapchains: &p.swapchain,
            pImageIndices: &p.index,
            pResults: std::ptr::null_mut(),
        };
        let Some((ctx, present)) = self.ctx.and_then(|ctx| Some((ctx, ctx.dev.queue_present_khr?))) else {
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        let q = ctx.graphics_queue().lock();
        // SAFETY: an image of a live swapchain (swapchains are made again or destroyed only after `flush`), acquired
        // and rendered to, waiting on its render semaphore.
        let r = unsafe { present(*q, &info) };
        drop(q);
        if timed {
            super::shown::time_asked(&guard, p.swapchain, super::shown::next_id(), r);
        }
        if matches!(r, VK_SUCCESS | VK_SUBOPTIMAL_KHR) {
            crate::upscaler::paced();
            if p.generated {
                GENERATED.fetch_add(1, Ordering::Relaxed);
            }
        }
        if r == VK_ERROR_OUT_OF_DATE_KHR || r == VK_SUBOPTIMAL_KHR {
            self.stale.store(true, Ordering::Release);
        } else if r != VK_SUCCESS {
            once!(warn, r, "Frame generation: a paced present failed");
        }
        r
    }

    /// Presents everything still pending at once, in order. An acquired image is given back only by presenting
    /// it, so a late generated frame is shown (briefly) rather than dropped.
    fn present_all_now(&self, pending: &mut std::collections::VecDeque<Pending>) {
        while let Some(p) = pending.pop_front() {
            self.present(&p);
        }
    }
}

// ---------------------------------------------------------------------------------------------- the presenter's side

/// What one present generates from: the title frame's prepared inputs and the images it needs.
pub(crate) struct Generation {
    pub(crate) ready: (VkSemaphore, u64),
    inputs: Arc<Inputs>,
    pub(crate) values: Prepare,
    camera: Camera,
    reset: bool,
}

pub(crate) struct Generator {
    ctx: &'static VkContext,
    library: Option<&'static Library>,
    xe: Option<xefg::Engine>,
    mode: Mode,
    feature: Option<Feature>,
    backbuffer: Option<OwnImage>,
    output: Option<OwnImage>,
    /// Acquire semaphores, [`requested_frames`] per presenter slot.
    acquire: Vec<VkSemaphore>,
    /// Generated frames a title frame: the request, within the library's `MultiFrameCountMax`.
    frames: usize,
    in_flight: Vec<Option<Arc<Inputs>>>,
    pacer: Arc<Pacer>,
    /// The pacing thread, ended and joined when the generator goes.
    pacing: Option<std::thread::JoinHandle<()>>,
    last: Option<(u64, Prepare)>,
    batches: u64,
    displayed: u64,
    last_present: Option<Instant>,
    /// The title's frame interval, smoothed (seconds).
    interval: f64,
}

// SAFETY: used by the presenter alone.
unsafe impl Send for Generator {}

static LIBRARY: OnceLock<Result<Library, String>> = OnceLock::new();

impl Generator {
    /// The presenter's generator, when frame generation is on and its library loads; `slots`: the presenter's
    /// frames in flight.
    pub(crate) fn new(ctx: &'static VkContext, slots: usize) -> Option<Self> {
        let mode = mode().filter(|_| active())?;
        let library = if mode == Mode::Xefg {
            None
        } else {
            let asked = crate::settings::settings().dlssg.as_ref()?;
            match LIBRARY.get_or_init(|| load(ctx, &asked.folder)) {
                Ok(l) => Some(l),
                Err(why) => {
                    nv_unavailable(why);
                    return None;
                }
            }
        };
        let requested = requested_frames();
        let max = library.and_then(|l| l.multi_frame_max);
        let frames = requested.min(max.map_or(1, |m| m.max(1) as usize));
        tracing::info!(?mode, requested, generated = frames, "Frame generation enabled");
        let mut acquire = Vec::with_capacity(slots * frames);
        for _ in 0..slots * frames {
            match ctx.create_binary_semaphore() {
                Ok(s) => acquire.push(s),
                Err(why) => {
                    acquire.into_iter().for_each(|s| ctx.destroy_semaphore(s));
                    give_up(&format!("a semaphore could not be made: {why}"));
                    return None;
                }
            }
        }
        // Started last: nothing after it can fail, so the thread is always ended by `destroy` or `Drop`.
        let (pacer, pacing) = match Pacer::start(Some(ctx)) {
            Ok(started) => started,
            Err(why) => {
                acquire.into_iter().for_each(|s| ctx.destroy_semaphore(s));
                give_up(&why);
                return None;
            }
        };
        Some(Self {
            ctx,
            library,
            mode,
            xe: None,
            feature: None,
            backbuffer: None,
            output: None,
            acquire,
            frames,
            in_flight: (0..slots).map(|_| None).collect(),
            pacer,
            pacing: Some(pacing),
            last: None,
            batches: 0,
            displayed: 0,
            last_present: None,
            interval: 1.0 / 60.0,
        })
    }

    pub(crate) fn flush(&self) -> bool {
        self.reserve(0)
    }

    pub(crate) fn reserve(&self, acquirable: usize) -> bool {
        let keep = acquirable.saturating_sub(self.frames);
        let mut pending = self.pacer.pending.lock().unwrap_or_else(|e| e.into_inner());
        while pending.len() > keep {
            if let Some(frame) = pending.pop_front() {
                self.pacer.present(&frame);
            }
        }
        self.pacer.stale.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn displayed(&mut self, swapchain: VkSwapchainKHR) -> Option<u64> {
        self.displayed += super::shown::displayed(self.ctx, swapchain)?;
        (self.displayed != 0).then_some(self.displayed)
    }

    pub(crate) fn warming_up(&self, g: &Generation) -> bool {
        self.mode == Mode::Xefg && g.reset
    }

    pub(crate) fn frames(&self) -> usize {
        self.frames
    }

    pub(crate) fn extra_swapchain_images(&self) -> u32 {
        (2 * self.frames as u32 - 1).max(2)
    }

    /// The semaphore generated frame `k` (from 0) of presenter slot `slot` acquires its swapchain image with.
    pub(crate) fn acquire_semaphore(&self, slot: usize, k: usize) -> VkSemaphore {
        self.acquire[slot * self.frames + k]
    }

    /// What this present generates from: `title_frame`, the title frame it presents (current at its PresentX, as
    /// [`prepare`] keyed its inputs), when that frame was prepared, after the feature and our images were made for
    /// the swapchain's size and format. `slot`'s last frame has finished.
    pub(crate) fn begin(&mut self, slot: usize, title_frame: u64, extent: VkExtent2D, swapchain_format: VkFormat) -> Option<Generation> {
        self.in_flight[slot] = None;
        if !active() || crate::frame::samples_presents() {
            self.last = None;
            return None;
        }
        let Some((inputs, values, ready)) = prepared(title_frame) else {
            once!(info, title_frame, "Frame generation: a present with no prepared frame (no upscaling this frame); presented as it is");
            self.last = None;
            return None;
        };
        let size = [extent.width, extent.height];
        let format = match swapchain_format {
            VK_FORMAT_A2B10G10R10_UNORM_PACK32 | VK_FORMAT_A2R10G10B10_UNORM_PACK32 => VK_FORMAT_A2B10G10R10_UNORM_PACK32,
            _ => VK_FORMAT_R8G8B8A8_UNORM,
        };
        let render = values.render;
        if self.mode == Mode::Xefg && (render.contains(&0) || (0..2).any(|i| render[i] > inputs.motion.size[i] || render[i] > inputs.depth.size[i])
            || values.upscaler_flags & FFX_DISPLAY_RESOLUTION_MOTION_VECTORS != 0 && render != size) {
            once!(warn, ?render, motion = ?inputs.motion.size, depth = ?inputs.depth.size, "XeFG: incompatible motion and depth dimensions");
            self.last = None;
            return None;
        }
        if let Err(why) = self.ready(size, format, render, values.upscaler_flags) {
            give_up(&why);
            return None;
        }
        let previous = self.last.take();
        let before = previous.as_ref().filter(|(f, _)| f.checked_add(1) == Some(title_frame)).map(|(_, p)| p);
        let reset = before.is_none();
        let camera = if self.mode == Mode::Xefg { IDENTITY_CAMERA } else { camera_matrices(&values, before, size[0] as f32 / size[1].max(1) as f32) };
        Some(Generation { ready, inputs, values, camera, reset })
    }

    pub(crate) fn recorded(&mut self, frame: u64, values: Option<(Prepare, usize)>) {
        self.last = values.map(|(values, _)| (frame, values));
        PRESENTED.store(values.map_or(0, |(_, shown)| shown), Ordering::Release);
    }

    fn ready(&mut self, size: [u32; 2], format: VkFormat, render: [u32; 2], flags: u32) -> Result<(), String> {
        let images_fit = self.backbuffer.as_ref().is_some_and(|b| b.fits(size, format)) && self.output.as_ref().is_some_and(|o| o.fits(size, format));
        let feature_fits = self.feature.as_ref().is_some_and(|f| f.fits(size, format, render))
            || self.xe.as_ref().is_some_and(|xe| xe.fits(render, flags));
        if images_fit && feature_fits {
            return Ok(());
        }
        self.last = None;
        // Never smaller than before: dynamic resolution moves the render size up and down.
        let render = self.feature.as_ref().map_or(render, |f| [render[0].max(f.render[0]), render[1].max(f.render[1])]);
        // Whatever the presenter's earlier frames recorded with the old ones has finished.
        let _ = self.ctx.graphics_queue().wait_idle(self.ctx);
        self.feature = None;
        if !images_fit {
            self.backbuffer = None;
            self.output = None;
            let usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
            self.backbuffer = Some(OwnImage::new(self.ctx, size, format, usage, VK_IMAGE_ASPECT_COLOR_BIT, "backbuffer copy")?);
            self.output = Some(OwnImage::new(self.ctx, size, format, usage | VK_IMAGE_USAGE_STORAGE_BIT, VK_IMAGE_ASPECT_COLOR_BIT, "generated frame")?);
        }
        if let Some(library) = self.library {
            self.feature = Some(Feature::create(self.ctx, library, self.mode, size, format, render)?);
        } else {
            self.xe = None;
            self.xe = Some(xefg::Engine::new(self.ctx, size, format, render, flags, self.in_flight.len())?);
        }
        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        cmd: VkCommandBuffer,
        slot: usize,
        g: Generation,
        real: VkImage,
        generated: &[VkImage],
        compose: Option<&dyn Fn(usize, VkImageView)>,
    ) -> usize {
        let ctx = self.ctx;
        let (Some(back), Some(out)) = (self.backbuffer.as_mut(), self.output.as_ref()) else {
            return 0;
        };
        let size = back.size;
        let mut first: Vec<_> = [back.to_general(), out.to_general()].into_iter().flatten().collect();
        first.push(image_barrier(real, COLOUR, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL));
        if compose.is_none() {
            for &image in generated {
                first.push(image_barrier(image, COLOUR, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL));
            }
        }
        barrier(ctx, cmd, &first);
        blit(ctx, cmd, (real, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL), (back.image, VK_IMAGE_LAYOUT_GENERAL), size);
        barrier(ctx, cmd, &[]);

        let emit = |k: usize, image: VkImage, made: bool| {
            barrier(ctx, cmd, &[]);
            let source = if made { out } else { &*back };
            if let Some(compose) = compose {
                compose(k, source.view);
            } else {
                blit(ctx, cmd, (source.image, VK_IMAGE_LAYOUT_GENERAL), (image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL), size);
            }
            barrier(ctx, cmd, &[]);
        };
        let made = if let Some(xe) = &mut self.xe {
            if let Some(&image) = generated.first() {
                let made = match xe.generate(cmd, &g, back, out) {
                    Ok(()) => true,
                    Err(why) => {
                        xefg::failed(&why);
                        false
                    }
                };
                emit(0, image, made);
                usize::from(made)
            } else {
                0
            }
        } else if let Some(feature) = &mut self.feature {
            Self::evaluate(feature, cmd, &g, back, out, generated, emit)
        } else {
            return 0;
        };
        if let Some(compose) = compose {
            compose(generated.len(), back.view);
        } else {
            let mut last = vec![image_barrier(real, COLOUR, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR)];
            for &image in generated {
                last.push(image_barrier(image, COLOUR, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR));
            }
            barrier(ctx, cmd, &last);
        }
        if let Some(xe) = &mut self.xe {
            xe.remember(slot, &g, back);
        }
        self.in_flight[slot] = Some(g.inputs);
        made
    }

    fn evaluate(feature: &mut Feature, cmd: VkCommandBuffer, g: &Generation, back: &OwnImage, out: &OwnImage, generated: &[VkImage], emit: impl Fn(usize, VkImage, bool)) -> usize {
        let size = back.size;
        let v = &g.values;
        let flags = g.values.upscaler_flags;
        let mv_size = if flags & FFX_DISPLAY_RESOLUTION_MOTION_VECTORS != 0 { size } else { v.render };
        let params_ptr = feature.params.as_ptr();
        let p = &feature.params;
        let back_res = back.resource(false);
        let out_res = out.resource(true);
        let depth_res = g.inputs.depth.resource(false);
        let motion_res = g.inputs.motion.resource(false);
        p.ptr(c"DLSSG.Backbuffer", &back_res);
        p.ptr(c"DLSSG.HUDLess", &back_res);
        p.ptr(c"DLSSG.Depth", &depth_res);
        p.ptr(c"DLSSG.MVecs", &motion_res);
        p.ptr(c"DLSSG.OutputInterpolated", &out_res);
        p.u32(c"DLSSG.MultiFrameCount", generated.len() as u32);
        p.u32(c"DLSSG.Reset", u32::from(g.reset));
        p.ptr(c"DLSSG.CameraViewToClip", g.camera.view_to_clip.as_ptr());
        p.ptr(c"DLSSG.ClipToCameraView", g.camera.clip_to_view.as_ptr());
        let lens = IDENTITY;
        p.ptr(c"DLSSG.ClipToLensClip", lens.as_ptr());
        p.ptr(c"DLSSG.ClipToPrevClip", g.camera.clip_to_prev_clip.as_ptr());
        p.ptr(c"DLSSG.PrevClipToClip", g.camera.prev_clip_to_clip.as_ptr());
        // FidelityFX scales motion vectors to pixels; DLSS-G wants them in [-1, 1] of the image.
        p.f32(c"DLSSG.MvecScaleX", v.motion_scale[0] / mv_size[0].max(1) as f32);
        p.f32(c"DLSSG.MvecScaleY", v.motion_scale[1] / mv_size[1].max(1) as f32);
        p.f32(c"DLSSG.JitterOffsetX", v.jitter[0]);
        p.f32(c"DLSSG.JitterOffsetY", v.jitter[1]);
        p.u32(c"DLSSG.MvecJittered", u32::from(flags & FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0));
        // Left unset when the camera is not known.
        if let Some(camera) = v.camera {
            for (axis, at) in [("Pos", 0), ("Up", 1), ("Right", 2), ("Fwd", 3)] {
                for (c, n) in ["X", "Y", "Z"].iter().enumerate() {
                    if let Ok(name) = CString::new(format!("DLSSG.Camera{axis}{n}")) {
                        p.f32(&name, camera[at][c]);
                    }
                }
            }
        }
        p.f32(c"DLSSG.CameraNear", v.near);
        p.f32(c"DLSSG.CameraFar", v.far);
        p.f32(c"DLSSG.CameraFOV", v.fov);
        p.f32(c"DLSSG.CameraAspectRatio", size[0] as f32 / size[1].max(1) as f32);
        // The swapchain's frame is display-encoded (sRGB or PQ), not linear scene light.
        p.u32(c"DLSSG.ColorBuffersHDR", 0);
        p.u32(c"DLSSG.DepthInverted", u32::from(flags & FFX_DEPTH_INVERTED != 0));
        p.u32(c"DLSSG.CameraMotionIncluded", 1);
        p.u32(c"DLSSG.NotRenderingGameFrames", 0);
        p.u32(c"DLSSG.OrthoProjection", 0);
        p.u32(c"DLSSG.MvecDilated", 0);
        p.u32(c"DLSSG.MenuDetectionEnabled", 0);
        p.u32(c"DLSSG.MVecsSubrectWidth", mv_size[0].min(g.inputs.motion.size[0]));
        p.u32(c"DLSSG.MVecsSubrectHeight", mv_size[1].min(g.inputs.motion.size[1]));
        p.u32(c"DLSSG.DepthSubrectWidth", v.render[0].min(g.inputs.depth.size[0]));
        p.u32(c"DLSSG.DepthSubrectHeight", v.render[1].min(g.inputs.depth.size[1]));
        for what in ["HUDLess", "InputBackbuffer", "OutputInterpolated"] {
            for (dim, value) in [("Width", size[0]), ("Height", size[1])] {
                if let Ok(name) = CString::new(format!("DLSSG.{what}Subrect{dim}")) {
                    p.u32(&name, value);
                }
            }
        }
        let mut made = generated.len();
        for (k, &image) in generated.iter().enumerate() {
            if k < made {
                p.u32(c"DLSSG.MultiFrameIndex", k as u32 + 1);
                let code = unsafe { (feature.library.evaluate)(cmd, feature.handle, params_ptr, std::ptr::null()) };
                if !ngx_ok(code) {
                    made = k;
                    nv_unavailable(&format!("NVSDK_NGX_VULKAN_EvaluateFeature failed ({code:#x})"));
                } else if g.reset && k == 0 {
                    tracing::info!(values = ?g.values, camera = ?g.camera, frames = generated.len(), "NVIDIA frame generation: an evaluation from a reset (first, or after a frame without one)");
                }
            }
            emit(k, image, k < made);
        }
        made
    }

    /// Presents the first generated frame now and hands the others and then the real one to the pacing thread, at
    /// even steps over the title's frame interval. Returns the first generated frame's present result.
    pub(crate) fn present(&mut self, swapchain: VkSwapchainKHR, generated: &[(u32, VkSemaphore)], made: usize, real: (u32, VkSemaphore), timing: Option<u64>) -> VkResult {
        let now = Instant::now();
        if let Some(last) = self.last_present.replace(now) {
            let dt = now.duration_since(last).as_secs_f64();
            // A long gap (loading, a hitch) is not the frame rate.
            if dt < 0.25 {
                self.interval += (dt - self.interval) * 0.1;
            }
        }
        // Shown frames are evenly spaced over the title's frame interval.
        self.batches += 1;
        if self.batches == 1 + u64::from(self.mode == Mode::Xefg) {
            tracing::info!(mode = ?self.mode, multiplier = generated.len() + 1, "Frame generation: first paced batch");
        } else if self.batches == 30 {
            tracing::info!(multiplier = generated.len() + 1, "Frame generation: 30th paced batch");
        }
        let step = Duration::from_secs_f64((self.interval / (generated.len() + 1) as f64).clamp(0.0, 0.05));
        let mut pending = self.pacer.pending.lock().unwrap_or_else(|e| e.into_inner());
        self.pacer.present_all_now(&mut pending);
        if generated.is_empty() {
            return self.pacer.present(&Pending { timing, generated: false, swapchain, index: real.0, wait: real.1, due: now });
        }
        let mut r = VK_SUCCESS;
        for (k, &(index, wait)) in generated.iter().enumerate() {
            let p = Pending { timing, generated: k < made, swapchain, index, wait, due: now + step * k as u32 };
            if k == 0 {
                r = self.pacer.present(&p);
            } else {
                pending.push_back(p);
            }
        }
        pending.push_back(Pending { timing, generated: false, swapchain, index: real.0, wait: real.1, due: now + step * generated.len() as u32 });
        drop(pending);
        self.pacer.wake.notify_one();
        r
    }

    /// Presents what the pacing thread holds, ends it and waits for it.
    fn stop_pacing(&mut self) {
        PRESENTED.store(0, Ordering::Release);
        if let Some(thread) = self.pacing.take() {
            self.pacer.stop(thread);
        }
    }

    pub(crate) fn destroy(mut self) {
        self.stop_pacing();
        let _ = self.ctx.graphics_queue().wait_idle(self.ctx);
        self.feature = None;
        self.in_flight.clear();
        for s in self.acquire.drain(..) {
            self.ctx.destroy_semaphore(s);
        }
    }
}

impl Drop for Generator {
    /// A generator dropped without `destroy` still ends its pacing thread.
    fn drop(&mut self) {
        self.stop_pacing();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vk::ngx::{NgxParams, ParamMap};

    /// NVIDIA's library calls our parameter object through its C++ vtable: what ngx.rs's reader (slots by
    /// `nvsdk_ngx_params.h`'s declaration order) sets, our object keeps and gives back, converting between kinds.
    #[test]
    fn the_parameter_object_answers_through_its_vtable_as_the_library_calls_it() {
        let mut p = Params::new();
        // SAFETY: our object, alive through the reader's use; its first word is its vtable.
        let map = unsafe { ParamMap::from_raw(p.as_ptr().cast::<NgxParams>()) };
        map.set_f32(c"DLSSG.CameraFOV", 1.25);
        map.set_u32(c"DLSSG.Width", 3840);
        map.set_i32(c"DLSSG.Reset", -1);
        // SAFETY: a number stored as a pointer; nothing reads through it.
        unsafe { map.set_ptr(c"DLSSG.Depth", 0x1234 as *const c_void) };
        assert_eq!(map.get_f32(c"DLSSG.CameraFOV"), Some(1.25));
        assert_eq!(map.get_u32(c"DLSSG.Width"), Some(3840));
        assert_eq!(map.get_i32(c"DLSSG.Reset"), Some(-1));
        assert_eq!(map.get_ptr(c"DLSSG.Depth"), Some(0x1234 as *mut c_void));
        assert_eq!(map.get_u32(c"DLSSG.Missing"), None);
        // A number read as another kind converts, as NGX's own map does.
        assert_eq!(map.get_f32(c"DLSSG.Width"), Some(3840.0));
        // SAFETY: the vtable's `Reset`, the last slot, on our object.
        unsafe { ((*p.vtable).reset)(p.as_ptr().cast()) };
        assert_eq!(p.get(c"DLSSG.Width"), None);
    }

    #[test]
    fn the_resource_description_has_the_sdks_layout() {
        assert_eq!(std::mem::offset_of!(ImageViewInfo, range), 16);
        assert_eq!(std::mem::offset_of!(ImageViewInfo, format), 36);
        assert_eq!(std::mem::offset_of!(Resource, kind), 48);
        assert_eq!(std::mem::offset_of!(Resource, read_write), 52);
    }

    /// The images one slot of the ring stands for, and the title frame whose inputs were last copied into them.
    struct Written(std::sync::atomic::AtomicU64);

    fn prepare_into(ring: &mut Ring<Written>, title_frame: u64, made: &mut u32) -> Arc<Written> {
        let values = Prepare { render: [64, 64], jitter: [0.0; 2], motion_scale: [1.0; 2], near: 0.1, far: 100.0, fov: 1.0, upscaler_flags: 0, camera: None };
        let inputs = ring
            .prepare(title_frame, values, |_| true, || {
                *made += 1;
                Ok(Written(AtomicU64::new(0)))
            }, drop)
            .unwrap();
        // The copy into the images.
        inputs.0.store(title_frame, Ordering::Relaxed);
        ring.frames.last_mut().unwrap().ready = Some((1, title_frame));
        inputs
    }

    #[test]
    fn recording_again_does_not_displace_submitted_inputs_for_the_same_present() {
        let (mut ring, mut made) = (Ring::new(), 0);
        let submitted = prepare_into(&mut ring, 60328, &mut made);
        ring.frames.last_mut().unwrap().ready = Some((1, 421902));
        prepare_into(&mut ring, 60328, &mut made);
        ring.frames.last_mut().unwrap().ready = None;
        ring.frames.last_mut().unwrap().producer = Some((2, 229355));
        let (inputs, _, point) = ring.take(60328).expect("submitted inputs");
        assert_eq!(point, (1, 421902));
        assert!(Arc::ptr_eq(&inputs, &submitted));
        assert!(ring.take(60328).is_none());
    }

    #[test]
    fn the_next_recording_survives_the_previous_present_until_it_is_submitted() {
        let (mut ring, mut made) = (Ring::new(), 0);
        let first = prepare_into(&mut ring, 60328, &mut made);
        let next = prepare_into(&mut ring, 60328, &mut made);
        ring.frames.last_mut().unwrap().ready = None;
        ring.frames.last_mut().unwrap().producer = Some((2, 229355));
        let (inputs, _, _) = ring.take(60328).unwrap();
        assert!(Arc::ptr_eq(&inputs, &first));
        ring.enqueued(7, &[2]);
        let pending = ring.frames.last_mut().expect("next producer still available");
        pending.ready = Some((1, 421903));
        pending.producer = None;
        ring.presented_on(8, 60329);
        assert!(ring.take(60328).is_none());
        ring.presented_on(7, 60329);
        let (inputs, _, _) = ring.take(60329).unwrap();
        assert!(Arc::ptr_eq(&inputs, &next));
    }

    #[test]
    fn a_submitted_recording_belongs_to_the_next_present_on_its_queue() {
        let (mut ring, mut made) = (Ring::new(), 0);
        let inputs = prepare_into(&mut ring, 44130, &mut made);
        let recording = ring.frames.last_mut().unwrap();
        recording.producer = Some((17, 154188));
        recording.ready = None;
        ring.enqueued(3, &[17]);
        let submitted = ring.frames.last_mut().unwrap();
        submitted.ready = Some((1, 308909));
        submitted.producer = None;
        ring.presented_on(3, 44131);
        let (picked, _, point) = ring.take(44131).expect("input recorded before the origin advanced");
        assert!(Arc::ptr_eq(&inputs, &picked));
        assert_eq!(point, (1, 308909));
    }

    /// A present gets its own frame's depth and motion vectors or none: when the title prepares more frames than
    /// the ring holds before a present asks (the ring wraps under a delayed present), the delayed frame's inputs
    /// are given up, not handed over holding a later frame's; and a slot a present still reads is not written
    /// over. In order, one frame ahead, the ring makes its images once per slot.
    #[test]
    fn a_present_never_reads_inputs_a_later_frame_wrote() {
        // Presents in step: every slot reused, no new images after the first round.
        let (mut ring, mut made) = (Ring::new(), 0);
        for frame in 1..=10 {
            prepare_into(&mut ring, frame, &mut made);
            let (inputs, _, _) = ring.take(frame).expect("its own inputs");
            assert_eq!(inputs.0.load(Ordering::Relaxed), frame);
        }
        assert_eq!((made, ring.lost), (RING as u32, 0));

        // A present delayed past a wrap: frame 1 asks after frames 2 to 4 were prepared.
        let (mut ring, mut made) = (Ring::new(), 0);
        for frame in 1..=RING as u64 + 1 {
            prepare_into(&mut ring, frame, &mut made);
        }
        assert!(ring.take(1).is_none(), "frame 1's slot was written by frame {}", RING + 1);
        assert_eq!(ring.lost, 1);
        let (inputs, _, _) = ring.take(RING as u64 + 1).expect("the newest frame's inputs");
        assert_eq!(inputs.0.load(Ordering::Relaxed), RING as u64 + 1);

        // A present still reading (the presenter holds frame 1's inputs) when the ring comes back to its slot.
        let (mut ring, mut made) = (Ring::new(), 0);
        prepare_into(&mut ring, 1, &mut made);
        let (reading, _, _) = ring.take(1).unwrap();
        for frame in 2..=RING as u64 + 1 {
            prepare_into(&mut ring, frame, &mut made);
        }
        assert_eq!(reading.0.load(Ordering::Relaxed), 1, "the images a present reads were written over");
        assert_eq!(made, RING as u32 + 1);
    }

    /// The pacing thread ends when told, presenting first what it holds (even a frame due far later), and is joined.
    #[test]
    fn the_pacing_thread_ends_when_its_generator_goes() {
        let (pacer, thread) = Pacer::start(None).unwrap();
        let later = Instant::now() + Duration::from_secs(3600);
        pacer.pending.lock().unwrap().push_back(Pending { timing: None, generated: false, swapchain: 0, index: 0, wait: 0, due: later });
        pacer.wake.notify_one();
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            pacer.stop(thread);
            let _ = done.send((pacer.pending.lock().unwrap().len(), pacer.flushed.load(Ordering::Relaxed)));
        });
        let (left, late_real) = ended.recv_timeout(Duration::from_secs(10)).expect("the pacing thread ends and is joined");
        assert_eq!((left, late_real), (0, 1), "the pending real frame is presented before the thread ends");
    }

    #[test]
    fn upscaler_inputs_map_to_the_formats_external_upscale_read_them_as() {
        let cases = [
            (FFX_R32_FLOAT, 0, Some((VK_FORMAT_R32_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT))),
            (FFX_R32_FLOAT, FFX_USAGE_DEPTHTARGET, Some((VK_FORMAT_D32_SFLOAT, VK_IMAGE_ASPECT_DEPTH_BIT))),
            (FFX_R32_FLOAT, FFX_USAGE_DEPTHTARGET | FFX_USAGE_STENCILTARGET, Some((VK_FORMAT_D32_SFLOAT_S8_UINT, VK_IMAGE_ASPECT_DEPTH_BIT))),
            (FFX_R16G16_FLOAT, 0, Some((VK_FORMAT_R16G16_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT))),
            (4, 0, None),
        ];
        for (format, usage, want) in cases {
            assert_eq!(input_format(&[2, format, 8, 8, 1, 1, 0, usage]), want, "format {format} usage {usage:#x}");
        }
    }

    /// The DLSS SDK ships the library under its versioned name; a plain name, if there, is taken first.
    #[test]
    fn the_library_is_the_plain_name_else_the_newest_version() {
        let cases: [(&[&str], Option<&str>); 5] = [
            (&["libnvidia-ngx-dlssg.so.310.9.16"], Some("libnvidia-ngx-dlssg.so.310.9.16")),
            (&["libnvidia-ngx-dlssg.so.310.9.16", "libnvidia-ngx-dlssg.so.310.10.0"], Some("libnvidia-ngx-dlssg.so.310.10.0")),
            (&["libnvidia-ngx-dlssg.so.310.10.0", "libnvidia-ngx-dlssg.so"], Some("libnvidia-ngx-dlssg.so")),
            (&["libnvidia-ngx-dlss.so.310.9.16", "libnvidia-ngx-dlssg.so.old", "libnvidia-ngx-dlssg.sox"], None),
            (&[], None),
        ];
        for (names, want) in cases {
            assert_eq!(library_name(names.iter().copied()), want, "{names:?}");
        }
    }

    fn project(m: &M4, v: [f32; 4]) -> [f32; 4] {
        let mut r = [0.0; 4];
        for j in 0..4 {
            r[j] = (0..4).map(|k| v[k] * m[k][j]).sum();
        }
        r
    }

    #[test]
    fn projections_put_near_and_far_where_the_depth_convention_says() {
        for (inverted, near_depth, far_depth) in [(false, 0.0, 1.0), (true, 1.0, 0.0)] {
            let m = view_to_clip(1.0, 16.0 / 9.0, 0.1, 1000.0, inverted, false);
            let at = |z: f32| {
                let c = project(&m, [0.0, 0.0, z, 1.0]);
                c[2] / c[3]
            };
            assert!((at(0.1) - near_depth).abs() < 1e-4, "inverted {inverted}");
            assert!((at(1000.0) - far_depth).abs() < 1e-3, "inverted {inverted}");
        }
        let infinite = view_to_clip(1.0, 1.0, 0.1, f32::INFINITY, true, false);
        let c = project(&infinite, [0.0, 0.0, 0.1, 1.0]);
        assert!((c[2] / c[3] - 1.0).abs() < 1e-5);
    }

    fn prep(camera: Option<[[f32; 3]; 4]>) -> Prepare {
        Prepare {
            render: [1920, 1080],
            jitter: [0.0; 2],
            motion_scale: [1.0; 2],
            near: 0.1,
            far: 1000.0,
            fov: 1.0,
            upscaler_flags: FFX_DEPTH_INVERTED,
            camera,
        }
    }

    #[test]
    fn a_still_camera_maps_clip_space_onto_itself_and_a_moving_one_does_not() {
        // z up world, the camera looking along +y.
        let cam = [[100.0, 2000.0, 30.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let still = camera_matrices(&prep(Some(cam)), Some(&prep(Some(cam))), 16.0 / 9.0);
        for (r, row) in still.clip_to_prev_clip.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                assert!((v - IDENTITY[r][c]).abs() < 1e-4, "{:?}", still.clip_to_prev_clip);
            }
        }
        // Last frame the camera stood 1 m to the left: a point dead ahead now was right of centre then.
        let mut before = cam;
        before[0][0] -= 1.0;
        let moved = camera_matrices(&prep(Some(cam)), Some(&prep(Some(before))), 16.0 / 9.0);
        let ahead = project(&moved.view_to_clip, [0.0, 0.0, 10.0, 1.0]);
        let prev = project(&moved.clip_to_prev_clip, ahead);
        assert!(prev[0] / prev[3] > 0.01, "{prev:?}");
        assert!((prev[1] / prev[3]).abs() < 1e-4);
        // Unknown cameras give identity.
        assert_eq!(camera_matrices(&prep(None), Some(&prep(Some(cam))), 1.0), IDENTITY_CAMERA);
        assert_eq!(camera_matrices(&prep(Some(cam)), None, 1.0), IDENTITY_CAMERA);
    }

    fn half(v: f32) -> u16 {
        if v == 0.0 {
            return 0;
        }
        let b = v.to_bits();
        let sign = ((b >> 16) & 0x8000) as u16;
        let exp = ((b >> 23) & 0xff) as i32 - 127 + 15;
        let mantissa = ((b >> 13) & 0x3ff) as u16;
        sign | ((exp as u16) << 10) | mantissa
    }

    /// The whole path on PengVIn's own device: the instance with the nvxrt layer, the device with the NVX
    /// extensions, the library loaded and initialised, and for full then Lite, at 2x, 3x and 4x (as far as the
    /// library's `MultiFrameCountMax` goes), four title frames of a square moving 24 pixels a frame evaluated through
    /// `Generator::record`. Each generated frame of the last title frame lies between its two real frames (nearer
    /// the scene at its place or the blend there than the later frame itself). With full the square's fitted place
    /// is nearer its own place (k/N of the way) than any other frame's, which shows the depth, the motion vectors and
    /// `MultiFrameIndex` reach the library; Lite gives the blend here, as dlssg-amd's C++ harness does on the same
    /// scene. It installs the settings and makes the Vulkan device itself, so it runs alone:
    /// `cargo test -p pengvin-gpu --lib -- --ignored --exact vk::dlssg::tests::frames_between_a_moving_square_sit_at_even_steps_on_pengvins_device`,
    /// with `deps/dlssg` filled (README), its `nvxrt` folder on `VK_ADD_LAYER_PATH`, and the patched RADV
    /// (`VK_DRIVER_FILES`).
    #[test]
    #[ignore = "hardware: NVIDIA's frame generation library, the nvxrt layer and its kernel cache on the card"]
    fn frames_between_a_moving_square_sit_at_even_steps_on_pengvins_device() {
        let deps = pengvin_core::paths::configured("paths.deps").unwrap_or_else(|| pengvin_core::paths::data_home().join("deps"));
        crate::settings::install(crate::settings::Settings {
            dlssg: Some(Asked { mode: Mode::Full, shown: Shown::new(6).unwrap(), folder: deps.join("dlssg") }),
            ..crate::settings::Settings::for_tools()
        });
        let ctx = VkContext::global().expect("VkContext::global");
        assert!(active(), "the nvxrt layer in the instance and the NVX extensions on the device");
        let mut g = Generator::new(ctx, 1).expect("the library loads and NGX initialises");
        let most = g.library.unwrap().multi_frame_max.map_or(1, |m| m as usize).clamp(1, 5);
        let (w, h, rw, rh) = (1280u32, 720u32, 640u32, 360u32);
        let transfer = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        let colour = VK_IMAGE_ASPECT_COLOR_BIT;
        let inputs = Arc::new(Inputs {
            depth: OwnImage::new(ctx, [rw, rh], VK_FORMAT_D32_SFLOAT, transfer, VK_IMAGE_ASPECT_DEPTH_BIT, "depth").unwrap(),
            motion: OwnImage::new(ctx, [rw, rh], VK_FORMAT_R16G16_SFLOAT, transfer, colour, "motion").unwrap(),
        });
        // Stand-ins for swapchain images, in the swapchain's SDR format.
        let real = OwnImage::new(ctx, [w, h], VK_FORMAT_B8G8R8A8_UNORM, transfer, colour, "real").unwrap();
        let generated: Vec<OwnImage> = (0..most).map(|_| OwnImage::new(ctx, [w, h], VK_FORMAT_B8G8R8A8_UNORM, transfer, colour, "generated").unwrap()).collect();
        let targets: Vec<VkImage> = generated.iter().map(|i| i.image).collect();
        let frame_bytes = (w * h * 4) as usize;
        let small = (rw * rh * 4) as usize;
        let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let staging = ctx.create_buffer((frame_bytes + 2 * small) as u64, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, host, false).unwrap();
        let readback = ctx.create_buffer((most * frame_bytes) as u64, VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false).unwrap();
        let values = Prepare {
            render: [rw, rh],
            jitter: [0.0; 2],
            motion_scale: [1.0; 2],
            near: 0.1,
            far: 1000.0,
            fov: 1.0,
            upscaler_flags: 0,
            camera: None,
        };
        let frames = 4u32;
        let (side, speed, top) = (160.0f32, 24.0f32, 280.0f32);
        let left = |frame: f32| 200.0 + speed * frame;
        let square = [40u8, 200, 230, 255]; // B, G, R, A
        let ground = [90u8, 90, 90, 255];
        // The scene's pixel at title frame time `t`.
        let at_time = |x: u32, y: u32, t: f32| {
            let (px, py, x0) = (x as f32 + 0.5, y as f32 + 0.5, left(t));
            if px >= x0 && px < x0 + side && py >= top && py < top + side { square } else { ground }
        };
        let region = |offset: usize, aspect, size: [u32; 2]| VkBufferImageCopy2 {
            sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
            pNext: std::ptr::null(),
            bufferOffset: offset as u64,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: VkImageSubresourceLayers { aspectMask: aspect, mipLevel: 0, baseArrayLayer: 0, layerCount: 1 },
            imageOffset: VkOffset3D::default(),
            imageExtent: VkExtent3D { width: size[0], height: size[1], depth: 1 },
        };
        let last = (frames - 1) as f32;
        // Where the square moves over the last title frame.
        let (xs, ys) = (left(last - 1.0) as u32 - 8..(left(last) + side) as u32 + 8, top as u32 - 8..(top + side) as u32 + 8);
        let distance = |out: &[u8], expected: &dyn Fn(u32, u32, usize) -> u16| {
            let mut sum = 0u64;
            for y in ys.clone() {
                for x in xs.clone() {
                    for c in 0..3 {
                        sum += u64::from(u16::from(out[((y * w + x) * 4) as usize + c]).abs_diff(expected(x, y, c)));
                    }
                }
            }
            sum
        };
        let mut first_record = true;
        for mode in [Mode::Full, Mode::Lite] {
            g.mode = mode;
            g.feature = None;
            g.ready([w, h], VK_FORMAT_R8G8B8A8_UNORM, [rw, rh], 0).expect("the feature is made");
            for n in 1..=most {
                for frame in 0..frames {
                    // SAFETY: the mapped staging buffer, which no submission reads now.
                    let bytes = unsafe { std::slice::from_raw_parts_mut(staging.mapped, frame_bytes + 2 * small) };
                    for y in 0..h {
                        for x in 0..w {
                            let at = ((y * w + x) * 4) as usize;
                            bytes[at..at + 4].copy_from_slice(&at_time(x, y, frame as f32));
                        }
                    }
                    let x0 = left(frame as f32);
                    for y in 0..rh {
                        for x in 0..rw {
                            let (px, py) = ((x as f32 + 0.5) * 2.0, (y as f32 + 0.5) * 2.0);
                            let inside = px >= x0 && px < x0 + side && py >= top && py < top + side;
                            let i = (y * rw + x) as usize;
                            let depth: f32 = if inside { 0.1 } else { 0.9 };
                            bytes[frame_bytes + i * 4..frame_bytes + i * 4 + 4].copy_from_slice(&depth.to_le_bytes());
                            // Render pixels to the previous frame's place.
                            let mv = if inside { half(-speed / 2.0) } else { 0 };
                            let at = frame_bytes + small + i * 4;
                            bytes[at..at + 2].copy_from_slice(&mv.to_le_bytes());
                            bytes[at + 2..at + 4].copy_from_slice(&0u16.to_le_bytes());
                        }
                    }
                    let generation = Generation { ready: (0, 0), inputs: Arc::clone(&inputs), values, camera: IDENTITY_CAMERA, reset: frame == 0 };
                    let real_from = if first_record { VK_IMAGE_LAYOUT_UNDEFINED } else { VK_IMAGE_LAYOUT_PRESENT_SRC_KHR };
                    first_record = false;
                    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                        let mut layouts: Vec<_> = [inputs.depth.to_general(), inputs.motion.to_general()].into_iter().flatten().collect();
                        layouts.push(image_barrier(real.image, COLOUR, real_from, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL));
                        barrier(ctx, cmd, &layouts);
                        for (image, layout, r) in [
                            (real.image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, region(0, colour, [w, h])),
                            (inputs.depth.image, VK_IMAGE_LAYOUT_GENERAL, region(frame_bytes, VK_IMAGE_ASPECT_DEPTH_BIT, [rw, rh])),
                            (inputs.motion.image, VK_IMAGE_LAYOUT_GENERAL, region(frame_bytes + small, colour, [rw, rh])),
                        ] {
                            let info = VkCopyBufferToImageInfo2 {
                                sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
                                pNext: std::ptr::null(),
                                srcBuffer: staging.buffer,
                                dstImage: image,
                                dstImageLayout: layout,
                                regionCount: 1,
                                pRegions: &r,
                            };
                            // SAFETY: a recording command buffer and live images and buffer.
                            unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &info) };
                        }
                        barrier(ctx, cmd, &[image_barrier(real.image, COLOUR, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR)]);
                        g.record(cmd, 0, generation, real.image, &targets[..n], None);
                        for (k, &image) in targets[..n].iter().enumerate() {
                            barrier(ctx, cmd, &[image_barrier(image, COLOUR, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL)]);
                            let r = region(k * frame_bytes, colour, [w, h]);
                            let info = VkCopyImageToBufferInfo2 {
                                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                                pNext: std::ptr::null(),
                                srcImage: image,
                                srcImageLayout: VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                                dstBuffer: readback.buffer,
                                regionCount: 1,
                                pRegions: &r,
                            };
                            // SAFETY: as above.
                            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &info) };
                        }
                        barrier(ctx, cmd, &[]);
                        Ok(())
                    })
                    .expect("the evaluation is submitted and finishes");
                    assert!(active(), "{mode:?} {}x: the evaluations of frame {frame} succeeded", n + 1);
                }
                // SAFETY: the mapped readback buffer, written by the finished submission.
                let all = unsafe { std::slice::from_raw_parts(readback.mapped, most * frame_bytes) };
                for k in 1..=n {
                    let out = &all[(k - 1) * frame_bytes..k * frame_bytes];
                    let place = k as f32 / (n + 1) as f32;
                    let scene_at = |t: f32| move |x: u32, y: u32, c: usize| u16::from(at_time(x, y, last - 1.0 + t)[c]);
                    let blend_at = |a: f32| {
                        move |x: u32, y: u32, c: usize| {
                            let (b, f) = (f32::from(at_time(x, y, last - 1.0)[c]), f32::from(at_time(x, y, last)[c]));
                            (b + (f - b) * a).round() as u16
                        }
                    };
                    let to_truth = distance(out, &scene_at(place));
                    let to_blend = distance(out, &blend_at(place));
                    let to_after = distance(out, &scene_at(1.0));
                    assert!(to_truth.min(to_blend) < to_after, "{mode:?} {}x frame {k}: the generated frame is the later real frame", n + 1);
                    if mode == Mode::Full {
                        // The scene time (in fortieths of the title frame) the generated frame is nearest.
                        let fitted = (0..=40).map(|j| (j, distance(out, &scene_at(j as f32 / 40.0)))).min_by_key(|&(_, d)| d).map(|(j, _)| j as f32 / 40.0).unwrap();
                        let slot = 0.5 / (n + 1) as f32;
                        assert!((fitted - place).abs() < slot, "{}x frame {k}: the square sits at {fitted}, not near {place}", n + 1);
                    }
                    let corner = &out[((50 * w + 50) * 4) as usize..][..3];
                    assert!(corner.iter().zip(ground).all(|(a, b)| a.abs_diff(b) < 8), "{mode:?}: the ground stays: {corner:?}");
                }
            }
        }
        g.destroy();
        ctx.destroy_buffer_alloc(staging);
        ctx.destroy_buffer_alloc(readback);
    }
}
