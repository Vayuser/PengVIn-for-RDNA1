//! DLSS 4.5 super resolution, preset M, on d4r's own Vulkan engine in place of AMD's upscaler (`display.dlss = "m"`).
//! The engine is `libd4r_engine.so` through its C interface (d4r's `engine/capi.h`), loaded at run time from the
//! `dlss` folder of `paths.deps`; its model is the folder `m` there, which d4r's `compile_m.py` makes from the player's
//! own DLSS DLL. It records into the title's list as AMD's DLL does; the FidelityFX context and its queries stay AMD's.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use pengvin_probe::Mutex;

use super::{
    FFX_R9G9B9E5_SHAREDEXP, FFX_R11G11B10_FLOAT, FFX_R16G16_FLOAT, FFX_R16G16B16A16_FLOAT,
    FFX_R32_FLOAT,
};
use super::{FFX_USAGE_DEPTHTARGET, FFX_USAGE_STENCILTARGET, Image, Upscale};
use super::{
    VK_B10G11R11_UFLOAT, VK_D32_SFLOAT, VK_D32_SFLOAT_S8_UINT, VK_E5B9G9R9_UFLOAT, VK_R16G16_SFLOAT,
};
use super::{VK_R16G16B16A16_SFLOAT, VK_R32_SFLOAT};
use crate::d3d12x::{backend, sync};
use crate::vk::ffi::{
    VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_ASPECT_DEPTH_BIT, VK_IMAGE_LAYOUT_GENERAL,
};

const ABI: u32 = 1;
const MODEL_DYNAMIC_RESOLUTION: u32 = 2;
const MODEL_PRESET_L: u32 = 16;
/// FidelityFX's `FFX_UPSCALE_ENABLE_*` context flags this path reads.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MOTION: u32 = 1 << 1;
const FFX_JITTERED_MOTION: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
/// The engine's smallest render size on either axis (`GameUpscalerM`).
const MIN_RENDER: u32 = 64;

/// `display.dlss`: which DLSS preset runs in place of AMD's upscaler dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dlss {
    #[default]
    Off,
    M,
}

pengvin_core::choices!(Dlss {
    Dlss::Off => "Off",
    Dlss::M => "Preset M",
});

pub const ENGINE: &str = "libd4r_engine.so";
pub const MODEL: &str = "m";

/// Where the engine and the model are: `libd4r_engine.so`, `m/` and `m-ldr/` in one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    pub engine: PathBuf,
    pub model: PathBuf,
}

impl Files {
    pub fn in_folder(folder: &Path) -> Self {
        Self { engine: folder.join(ENGINE), model: folder.join(MODEL) }
    }

    /// What is missing of the engine and the model's two folders (each holds `model.json`).
    pub fn missing(&self) -> Vec<PathBuf> {
        let models = [0, FFX_HDR].map(|flags| model_folder(&self.model, flags).join("model.json"));
        std::iter::once(self.engine.clone()).chain(models).filter(|p| !p.is_file()).collect()
    }
}

/// `D4rMImage`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawImage {
    image: u64,
    view: u64,
    format: i32,
    layout: i32,
    aspect: u32,
    x: u32,
    y: u32,
}

/// `D4rMFrame`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawFrame {
    color: RawImage,
    depth: RawImage,
    motion: RawImage,
    output: RawImage,
    jitter: [f32; 2],
    motion_to_render: [f32; 2],
    motion_offset: [f32; 2],
    render: [u32; 2],
    reset: u32,
    depth_inverted: u32,
    display_motion: u32,
}

const _: () = assert!(size_of::<RawImage>() == 40);
const _: () = assert!(size_of::<RawFrame>() == 208);

type Error = *const c_char;

type AbiVersion = unsafe extern "C" fn() -> u32;
type ModelCreate =
    unsafe extern "C" fn(usize, usize, *const c_char, u32, *mut *mut c_void) -> Error;
type ModelFlags = unsafe extern "C" fn(*const c_void) -> u32;
type UpscalerCreate =
    unsafe extern "C" fn(*mut c_void, usize, usize, u32, u32, u32, u32, *mut *mut c_void) -> Error;
type UpscalerRecord = unsafe extern "C" fn(*mut c_void, usize, *const RawFrame) -> Error;
type UpscalerDestroy = unsafe extern "C" fn(*mut c_void);

struct Lib {
    model_create: ModelCreate,
    model_flags: ModelFlags,
    upscaler_create: UpscalerCreate,
    upscaler_record: UpscalerRecord,
    upscaler_destroy: UpscalerDestroy,
}

fn error(at: Error) -> Option<String> {
    // SAFETY: a NUL-terminated message the library keeps until the thread's next call into it.
    (!at.is_null()).then(|| unsafe { CStr::from_ptr(at) }.to_string_lossy().into_owned())
}

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

/// The engine, loaded from `path` on the first call and kept for the process's life.
fn load(path: &Path) -> Result<&'static Lib, String> {
    LIB.get_or_init(|| open(path)).as_ref().map_err(Clone::clone)
}

/// The engine [`load`] loaded.
fn lib() -> Result<&'static Lib, String> {
    LIB.get().ok_or("d4r's engine is not loaded")?.as_ref().map_err(Clone::clone)
}

fn open(path: &Path) -> Result<Lib, String> {
    let c_path = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|why| format!("{}: {why}", path.display()))?;
    // SAFETY: dlopen of a path; the handle is kept for the process's life.
    let handle = unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        // SAFETY: dlerror's message, read right after the failed call.
        let why = unsafe { libc::dlerror() };
        let why = if why.is_null() {
            String::from("not loaded")
        } else {
            // SAFETY: as above, NUL-terminated.
            unsafe { CStr::from_ptr(why) }.to_string_lossy().into_owned()
        };
        return Err(format!("{}: {why}", path.display()));
    }
    let symbol = |name: &CStr| {
        // SAFETY: a symbol of the library just opened.
        let at = unsafe { libc::dlsym(handle, name.as_ptr()) };
        (!at.is_null()).then_some(at).ok_or_else(|| format!("{} has no {}", path.display(), name.to_string_lossy()))
    };
    // SAFETY: the functions capi.h declares, with the signatures above.
    unsafe {
        let abi = std::mem::transmute::<*mut c_void, AbiVersion>(symbol(c"d4r_m_abi_version")?);
        if abi() != ABI {
            return Err(format!("{} speaks C interface {} where PengVIn speaks {ABI}", path.display(), abi()));
        }
        tracing::info!(path = %path.display(), "DLSS: d4r's engine loaded");
        Ok(Lib {
            model_create: std::mem::transmute::<*mut c_void, ModelCreate>(symbol(c"d4r_m_model_create")?),
            model_flags: std::mem::transmute::<*mut c_void, ModelFlags>(symbol(c"d4r_m_model_flags")?),
            upscaler_create: std::mem::transmute::<*mut c_void, UpscalerCreate>(symbol(c"d4r_m_upscaler_create")?),
            upscaler_record: std::mem::transmute::<*mut c_void, UpscalerRecord>(symbol(c"d4r_m_upscaler_record")?),
            upscaler_destroy: std::mem::transmute::<*mut c_void, UpscalerDestroy>(symbol(c"d4r_m_upscaler_destroy")?),
        })
    }
}

/// A loaded model: weights and pipelines, kept for the process's life (an upscaler may still be retiring).
struct Model {
    raw: *mut c_void,
    flags: u32,
}

// SAFETY: the engine's model is immutable after creation; recording that touches it holds `RECORD`.
unsafe impl Send for Model {}
// SAFETY: as above.
unsafe impl Sync for Model {}

static MODELS: Mutex<Vec<(PathBuf, Arc<Model>)>> = Mutex::new(Vec::new());

/// Engine recording is serialized: upscalers share a model, whose weights the first frame uploads.
static RECORD: Mutex<()> = Mutex::new(());

fn model(dir: &Path) -> Result<Arc<Model>, String> {
    let mut models = MODELS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, m)) = models.iter().find(|(d, _)| d == dir) {
        return Ok(Arc::clone(m));
    }
    let lib = lib()?;
    let vk = backend::get().ok_or("no Vulkan device")?;
    let c_dir = CString::new(dir.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    let mut raw = std::ptr::null_mut();
    let started = std::time::Instant::now();
    let network = check_device(vk.ctx)?;
    // SAFETY: the device lives for the process and supports the selected stages.
    if let Some(why) = error(unsafe {
        (lib.model_create)(
            vk.ctx.physical_device,
            vk.ctx.device,
            c_dir.as_ptr(),
            network as u32,
            &mut raw,
        )
    }) {
        return Err(format!("model {}: {why}", dir.display()));
    }
    // SAFETY: the model just made.
    let flags = unsafe { (lib.model_flags)(raw) };
    tracing::info!(dir = %dir.display(), ?network, flags = format_args!("{flags:#x}"), ms = started.elapsed().as_millis(), "DLSS: preset M model loaded");
    let made = Arc::new(Model { raw, flags });
    models.push((dir.to_path_buf(), Arc::clone(&made)));
    Ok(made)
}

/// The dot2 argument of d4r_m_model_create in engine/capi.h.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Network {
    Matrix = 0,
    Dot2 = 1,
}

fn select_network(fp8: bool, dot2: bool, forced: Option<&str>) -> Result<Network, String> {
    // d4r reads this override even when called through the C API. Reject an unsupported
    // override before it can compile incompatible pipelines and crash the driver.
    match forced {
        Some("matrix") if !fp8 => Err("D4R_ENGINE_M_NETWORK=matrix requires FP8 cooperative matrices".into()),
        Some("dot2") if !dot2 => Err("D4R_ENGINE_M_NETWORK=dot2 requires mixed float and integer dot products".into()),
        Some("dot2") => Ok(Network::Dot2),
        _ if fp8 => Ok(Network::Matrix),
        _ if dot2 => Ok(Network::Dot2),
        _ => Err("preset M needs FP8 cooperative matrices or VK_VALVE_shader_mixed_float_dot_product with integer dot products".into()),
    }
}

fn check_device(ctx: &crate::vk::VkContext) -> Result<Network, String> {
    let props = &ctx.subgroup_size_props;
    let needs = [
        (
            props.requiredSubgroupSizeStages & crate::vk::ffi::VK_SHADER_STAGE_COMPUTE_BIT != 0
                && props.minSubgroupSize <= 32 && props.maxSubgroupSize >= 32,
            "32-lane compute subgroups",
        ),
        (ctx.subgroup_size_control, "subgroupSizeControl"),
        (ctx.compute_full_subgroups, "computeFullSubgroups"),
        (ctx.vulkan_memory_model, "vulkanMemoryModel"),
    ];
    let missing: Vec<_> = needs
        .iter()
        .filter_map(|&(on, name)| (!on).then_some(name))
        .collect();
    if missing.is_empty() {
        select_network(
            ctx.extensions.fp8_cooperative_matrix,
            ctx.extensions.dlss_dot2,
            std::env::var("D4R_ENGINE_M_NETWORK").ok().as_deref(),
        )
    } else {
        Err(format!(
            "PengVIn's device was made without {}",
            missing.join(", ")
        ))
    }
}

/// One engine (its history and planes): destroyed once every frame recorded with it has completed.
struct Engine {
    born: u64,
    raw: *mut c_void,
    output: [u32; 2],
    capacity: [u32; 2],
    _model: Arc<Model>,
}

// SAFETY: used under `RECORD`, destroyed once, by whoever drops it.
unsafe impl Send for Engine {}

impl Engine {
    fn new(model: &Arc<Model>, output: [u32; 2], capacity: [u32; 2]) -> Result<Self, String> {
        let lib = lib()?;
        let vk = backend::get().ok_or("no Vulkan device")?;
        let mut raw = std::ptr::null_mut();
        // SAFETY: a model of this device; the sizes are checked by the engine.
        let made = unsafe {
            (lib.upscaler_create)(
                model.raw,
                vk.ctx.physical_device,
                vk.ctx.device,
                output[0],
                output[1],
                capacity[0],
                capacity[1],
                &mut raw,
            )
        };
        if let Some(why) = error(made) {
            return Err(why);
        }
        tracing::info!(?output, ?capacity, "DLSS: a preset M engine");
        Ok(Self {
            raw,
            born: sync::now(),
            output,
            capacity,
            _model: Arc::clone(model),
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Ok(lib) = lib() {
            // SAFETY: made by `upscaler_create`; its frames have completed (`retire`).
            unsafe { (lib.upscaler_destroy)(self.raw) };
        }
    }
}

/// The title's values of one upscaling that the engine takes.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub context_flags: u32,
    pub render: [u32; 2],
    pub output: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub reset: bool,
}

/// Preset M for one FidelityFX context.
pub struct Upscaler {
    engine: Option<Engine>,
    model: Arc<Model>,
    previous_jitter: [f32; 2],
}

impl Upscaler {
    /// For a context made with these flags and largest sizes, with the engine and model in `files`; a context
    /// without HDR colour takes the model's `-ldr` sibling (`m-ldr`).
    pub fn new(files: &Files, context_flags: u32, max_render: [u32; 2], max_output: [u32; 2]) -> Result<Self, String> {
        if context_flags & FFX_DISPLAY_RESOLUTION_MOTION != 0 {
            return Err(String::from("the title's motion vectors are at the output size, which this model does not take"));
        }
        load(&files.engine)?;
        let dir = model_folder(&files.model, context_flags);
        let model = model(&dir)?;
        if model.flags & MODEL_PRESET_L != 0 {
            return Err(format!("{} holds preset L, not M", dir.display()));
        }
        let capacity = [
            max_render[0].min(max_output[0]),
            max_render[1].min(max_output[1]),
        ];
        let engine = Engine::new(&model, max_output, capacity)?;
        Ok(Self {
            engine: Some(engine),
            model,
            previous_jitter: [0.0; 2],
        })
    }

    /// Records the whole upscaling into `u.cmd`, writing `u.output`.
    pub fn record(&mut self, u: &Upscale, frame: &Frame) -> Result<(), String> {
        let lib = lib()?;
        if frame.render[0] < MIN_RENDER || frame.render[1] < MIN_RENDER {
            return Err(format!(
                "render size {:?} is below the engine's {MIN_RENDER}",
                frame.render
            ));
        }
        if frame.render[0] > frame.output[0] || frame.render[1] > frame.output[1] {
            return Err(format!(
                "render size {:?} beyond the output {:?}",
                frame.render, frame.output
            ));
        }
        let fits = self.engine.as_ref().is_some_and(|e| {
            e.output == frame.output
                && frame.render[0] <= e.capacity[0]
                && frame.render[1] <= e.capacity[1]
        });
        if !fits {
            let old = self.engine.take();
            let capacity = old.as_ref().map_or(frame.render, |e| {
                [
                    e.capacity[0].max(frame.render[0]),
                    e.capacity[1].max(frame.render[1]),
                ]
            });
            let capacity = [
                capacity[0].min(frame.output[0]),
                capacity[1].min(frame.output[1]),
            ];
            if let Some(old) = old {
                let born = old.born;
                sync::retire_since(old, born);
            }
            self.engine = Some(Engine::new(&self.model, frame.output, capacity)?);
        }
        let engine = self.engine.as_ref().ok_or("no engine")?;
        if engine.capacity != frame.render && self.model.flags & MODEL_DYNAMIC_RESOLUTION == 0 {
            return Err(format!(
                "render size {:?} differs from {:?} and the model predates dynamic resolution",
                frame.render, engine.capacity
            ));
        }
        let motion_offset = if frame.context_flags & FFX_JITTERED_MOTION != 0
            && frame.motion_scale.iter().all(|&s| s != 0.0)
        {
            [
                (frame.jitter[0] - self.previous_jitter[0]) / frame.motion_scale[0],
                (frame.jitter[1] - self.previous_jitter[1]) / frame.motion_scale[1],
            ]
        } else {
            [0.0; 2]
        };
        // FidelityFX and the engine agree on both conventions (checked on d4r-m with a synthetic scene): a render
        // pixel's centre samples the scene at centre - jitter, and a vector points from the pixel to its place in the
        // previous frame. So the title's jitter and motion scale go through unchanged.
        let mut raw = RawFrame {
            color: image(&u.color, "colour", |f, _| match f {
                FFX_R16G16B16A16_FLOAT => Some(VK_R16G16B16A16_SFLOAT),
                FFX_R11G11B10_FLOAT => Some(VK_B10G11R11_UFLOAT),
                FFX_R9G9B9E5_SHAREDEXP => Some(VK_E5B9G9R9_UFLOAT),
                _ => None,
            })?,
            depth: image(&u.depth, "depth", depth_format)?,
            motion: image(&u.motion, "motion", |f, _| {
                (f == FFX_R16G16_FLOAT).then_some(VK_R16G16_SFLOAT)
            })?,
            output: image(&u.output, "output", |f, _| match f {
                FFX_R16G16B16A16_FLOAT => Some(VK_R16G16B16A16_SFLOAT),
                FFX_R11G11B10_FLOAT => Some(VK_B10G11R11_UFLOAT),
                _ => None,
            })?,
            jitter: frame.jitter,
            motion_to_render: frame.motion_scale,
            motion_offset,
            render: frame.render,
            reset: frame.reset.into(),
            depth_inverted: (frame.context_flags & FFX_DEPTH_INVERTED != 0).into(),
            display_motion: 0,
        };
        raw.output.view = u.output_view;
        let _serial = RECORD.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the engine records into the title's open list; the images are the title's, alive while it runs, and
        // in GENERAL. The engine orders its work against everything before and after it with its own barriers.
        if let Some(why) = error(unsafe { (lib.upscaler_record)(engine.raw, u.cmd, &raw) }) {
            return Err(why);
        }
        self.previous_jitter = frame.jitter;
        Ok(())
    }
}

impl Drop for Upscaler {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.take() {
            let born = engine.born;
            sync::retire_since(engine, born);
        }
    }
}

/// The model folder for a context: `model` with HDR colour, else its `-ldr` sibling.
fn model_folder(model: &Path, context_flags: u32) -> PathBuf {
    if context_flags & FFX_HDR != 0 {
        return model.to_path_buf();
    }
    let mut name = model.file_name().unwrap_or_default().to_os_string();
    name.push("-ldr");
    model.with_file_name(name)
}

/// `external::upscale` describes a depth image as R32 with the depth (and stencil) usage, as AMD's DLL reads it.
fn depth_format(ffx: u32, usage: u32) -> Option<u32> {
    match ffx {
        FFX_R32_FLOAT if usage & FFX_USAGE_STENCILTARGET != 0 => Some(VK_D32_SFLOAT_S8_UINT),
        FFX_R32_FLOAT if usage & FFX_USAGE_DEPTHTARGET != 0 => Some(VK_D32_SFLOAT),
        FFX_R32_FLOAT => Some(VK_R32_SFLOAT),
        _ => None,
    }
}

fn image(
    i: &Image,
    what: &str,
    format: impl Fn(u32, u32) -> Option<u32>,
) -> Result<RawImage, String> {
    let [_, ffx, ..] = i.description;
    let vk = format(ffx, i.description[7])
        .ok_or_else(|| format!("{what}: FidelityFX format {ffx} is not one the engine takes"))?;
    let depth = matches!(vk, VK_D32_SFLOAT | VK_D32_SFLOAT_S8_UINT);
    Ok(RawImage {
        image: i.image,
        view: 0,
        format: vk as i32,
        layout: VK_IMAGE_LAYOUT_GENERAL,
        aspect: if depth {
            VK_IMAGE_ASPECT_DEPTH_BIT
        } else {
            VK_IMAGE_ASPECT_COLOR_BIT
        },
        x: 0,
        y: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_m_only_requests_stages_enabled_on_the_device() {
        // Independent values from the dot2 argument in d4r's C ABI.
        for (fp8, dot2, forced, expected) in [
            (true, true, None, Some(0)),
            (true, false, None, Some(0)),
            (false, true, None, Some(1)),
            (false, false, None, None),
            (true, true, Some("dot2"), Some(1)),
            (false, true, Some("matrix"), None),
            (true, false, Some("dot2"), None),
        ] {
            let selected = select_network(fp8, dot2, forced).ok().map(|n| n as u32);
            assert_eq!(selected, expected, "fp8={fp8} dot2={dot2} forced={forced:?}");
        }
    }

    /// A depth image must reach the engine with its depth aspect, which its copy reads; an R32 twin as colour.
    #[test]
    fn depth_images_keep_their_aspect() {
        let cases = [
            (
                FFX_USAGE_DEPTHTARGET | FFX_USAGE_STENCILTARGET,
                VK_D32_SFLOAT_S8_UINT,
                VK_IMAGE_ASPECT_DEPTH_BIT,
            ),
            (
                FFX_USAGE_DEPTHTARGET,
                VK_D32_SFLOAT,
                VK_IMAGE_ASPECT_DEPTH_BIT,
            ),
            (0, VK_R32_SFLOAT, VK_IMAGE_ASPECT_COLOR_BIT),
        ];
        for (usage, format, aspect) in cases {
            let description = [2, FFX_R32_FLOAT, 64, 64, 1, 1, 0, usage];
            let raw = image(
                &Image {
                    image: 1,
                    description,
                },
                "depth",
                depth_format,
            )
            .unwrap();
            assert_eq!(
                (raw.format, raw.aspect),
                (format as i32, aspect),
                "usage {usage:#x}"
            );
        }
        let colour = [2, FFX_R16G16B16A16_FLOAT, 64, 64, 1, 1, 0, 0];
        assert!(
            image(
                &Image {
                    image: 1,
                    description: colour
                },
                "depth",
                depth_format
            )
            .is_err()
        );
    }

    /// A context without HDR colour reads the model made for display-encoded colour.
    #[test]
    fn a_context_without_hdr_colour_takes_the_ldr_model() {
        let model = Path::new("deps/dlss/m");
        let cases = [(FFX_HDR | FFX_DEPTH_INVERTED, "deps/dlss/m"), (FFX_DEPTH_INVERTED, "deps/dlss/m-ldr"), (0, "deps/dlss/m-ldr")];
        for (flags, want) in cases {
            assert_eq!(model_folder(model, flags), Path::new(want), "flags {flags:#x}");
        }
    }
}
