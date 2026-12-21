mod scanout;

use pengvin_probe::Mutex;
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use super::compose::{Composer, Over, PerfHud};
use super::context::VkContext;
use super::ffi::*;

pub type Create = unsafe extern "win64" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
pub type Destroy = unsafe extern "win64" fn(*mut *mut c_void, *const c_void) -> u32;
pub type Call = unsafe extern "win64" fn(*mut *mut c_void, *mut Header) -> u32;

pub struct Fns {
    pub create: Create,
    pub destroy: Destroy,
    pub configure: Call,
    pub query: Call,
    pub dispatch: Call,
}

static FNS: OnceLock<Fns> = OnceLock::new();

pub fn serve(fns: Fns) {
    let mut debug = GlobalDebug { header: Header { kind: GLOBAL_DEBUG, next: null_mut() }, effect: 0, message: Some(message), level: 0x0fff_ffff };
    // SAFETY: the global debug description, which takes no context.
    let code = unsafe { (fns.configure)(null_mut(), &mut debug.header) };
    if code != OK {
        tracing::warn!(code, "frame generation: AMD's DLL took no message callback");
    }
    if FNS.set(fns).is_ok() {
        tracing::info!("frame generation: AMD's FidelityFX frame generation DLL serves PengVIn's swapchain");
    }
    if let Some(why) = served_late(DEVICE_KEPT.get().copied()) {
        tracing::error!(why, "frame generation: served on a device that kept no queue for AMD's presents, frames are not generated");
    }
}

static DEVICE_KEPT: OnceLock<bool> = OnceLock::new();

pub(crate) fn device_made(kept: bool) {
    let _ = DEVICE_KEPT.set(kept);
}

fn served_late(device_kept: Option<bool>) -> Option<&'static str> {
    (device_kept == Some(false)).then_some("the device was made before frame generation was asked for, or has no compute queue 3")
}

static KEPT: AtomicBool = AtomicBool::new(false);

pub fn keep() {
    KEPT.store(true, Ordering::Release);
}

pub(crate) fn wanted() -> bool {
    KEPT.load(Ordering::Acquire) || FNS.get().is_some()
}

static ON: AtomicBool = AtomicBool::new(false);
static RATE_PAUSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn rate_paused() -> bool {
    RATE_PAUSED.load(Ordering::Acquire)
}

#[derive(Default)]
pub(crate) struct BaseRate {
    last: Option<std::time::Instant>,
    elapsed: std::time::Duration,
    frames: u32,
    streak: u32,
}

impl BaseRate {
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
        RATE_PAUSED.store(false, Ordering::Release);
    }

    pub(crate) fn presented(&mut self, now: std::time::Instant) {
        let Some(last) = self.last.replace(now) else { return };
        let delta = now.duration_since(last);
        if delta >= std::time::Duration::from_millis(250) {
            *self = Self { last: Some(now), ..Self::default() };
            return;
        }
        self.elapsed += delta;
        self.frames += 1;
        if self.elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let fps = f64::from(self.frames) / self.elapsed.as_secs_f64();
        self.elapsed = std::time::Duration::ZERO;
        self.frames = 0;
        let paused = rate_paused();
        let crossing = if paused { fps > 40.0 } else { fps < 30.0 };
        self.streak = if crossing { self.streak + 1 } else { 0 };
        if self.streak >= if paused { 2 } else { 3 } {
            self.streak = 0;
            RATE_PAUSED.store(!paused, Ordering::Release);
            tracing::info!(fps, paused = !paused, "Frame generation: base rate changed");
        }
    }
}

pub fn switch(on: bool) {
    if ON.swap(on, Ordering::AcqRel) != on {
        tracing::info!(on, "frame generation: switched");
    }
}

pub(crate) fn switched_on() -> bool {
    ON.load(Ordering::Acquire)
}

static GAVE_UP: AtomicBool = AtomicBool::new(false);

pub fn can_stand() -> bool {
    !super::dlssg::wanted() && KEPT.load(Ordering::Acquire) && FNS.get().is_some() && DEVICE_KEPT.get() == Some(&true) && !GAVE_UP.load(Ordering::Acquire)
}

pub(crate) fn stands() -> bool {
    switched_on() && can_stand() && !crate::frame::pauses_frame_generation()
}

static TAKEN: AtomicBool = AtomicBool::new(false);
static QUEUE: Mutex<()> = Mutex::new(());

pub fn holds_queue() -> bool {
    TAKEN.load(Ordering::Acquire)
}

pub fn lending() -> pengvin_probe::MutexGuard<'static, ()> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn take_queue() {
    let _lent = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    TAKEN.store(true, Ordering::Release);
}

pub(crate) fn release_queue() {
    TAKEN.store(false, Ordering::Release);
}

pub fn give_up(why: &str) {
    if wanted() && !GAVE_UP.swap(true, Ordering::AcqRel) {
        tracing::warn!(%why, "frame generation: PengVIn's own swapchain stands from now on, frames are not generated; compute queue 3 goes back to urgent work");
    }
    release_queue();
}

struct FrameCounts {
    prepared: AtomicU64,
    generated: AtomicU64,
}

impl FrameCounts {
    const fn new() -> Self {
        Self { prepared: AtomicU64::new(0), generated: AtomicU64::new(0) }
    }

    fn record_generated(&self, result: u32) {
        if result == OK {
            self.generated.fetch_add(1, Ordering::Relaxed);
        }
    }
}

static COUNTS: FrameCounts = FrameCounts::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FrameGen {
    Off,
    Wanted,
    Paused,
    Served,
}

fn state_of(on: bool, can_stand: bool, sampled: bool, taken: bool) -> FrameGen {
    match (on, can_stand, sampled, taken) {
        (false, ..) => FrameGen::Off,
        (true, false, ..) => FrameGen::Wanted,
        (true, true, true, _) => FrameGen::Paused,
        (true, true, false, true) => FrameGen::Served,
        (true, true, false, false) => FrameGen::Wanted,
    }
}

pub(crate) fn generated() -> u64 { COUNTS.generated.load(Ordering::Relaxed) }

pub(crate) fn state() -> (FrameGen, u64) {
    let state = state_of(switched_on(), can_stand(), crate::frame::pauses_frame_generation() || rate_paused(), holds_queue());
    (state, COUNTS.generated.load(Ordering::Relaxed))
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Header {
    pub kind: u64,
    pub next: *mut Header,
}

const OK: u32 = 0;
const GLOBAL_DEBUG: u64 = 7;
const GET_VERSIONS: u64 = 4;
const GET_PROVIDER_VERSION: u64 = 6;

#[repr(C)]
struct GetVersions {
    header: Header,
    create_kind: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const std::ffi::c_char,
}

fn offered(fns: &Fns, device: *mut c_void) -> Vec<(u64, String)> {
    let mut count = 0u64;
    let mut q = GetVersions { header: Header { kind: GET_VERSIONS, next: null_mut() }, create_kind: CREATE_FRAMEGENERATION, device, count: &mut count, ids: null_mut(), names: null_mut() };
    // SAFETY: a version query with no context.
    if unsafe { (fns.query)(null_mut(), &mut q.header) } != OK || count == 0 {
        return Vec::new();
    }
    let mut ids = vec![0u64; count as usize];
    let mut names = vec![null::<std::ffi::c_char>(); count as usize];
    q.ids = ids.as_mut_ptr();
    q.names = names.as_mut_ptr();
    // SAFETY: as above, with room for `count`.
    if unsafe { (fns.query)(null_mut(), &mut q.header) } != OK {
        return Vec::new();
    }
    ids.into_iter()
        .zip(names)
        .filter(|(_, n)| !n.is_null())
        // SAFETY: NUL-terminated names the DLL keeps.
        .map(|(id, n)| {
            (id, unsafe { std::ffi::CStr::from_ptr(n) }.to_string_lossy().trim().to_string())
        })
        .collect()
}

#[repr(C)]
struct GlobalDebug {
    header: Header,
    effect: u64,
    message: Option<unsafe extern "win64" fn(u32, *const u16)>,
    level: u32,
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
    // Which of our calls into the DLL said it, and the frames each was last given.
    let during = CALL.get();
    let (prepared, configured, generated) =
        (COUNTS.prepared.load(Ordering::Relaxed), CONFIGURED.load(Ordering::Relaxed), GENERATED.load(Ordering::Relaxed));
    if kind == 0 {
        tracing::error!(%text, during, prepared, configured, generated, "AMD's frame generation DLL");
    } else {
        tracing::warn!(%text, during, prepared, configured, generated, "AMD's frame generation DLL");
    }
}

thread_local! {
    /// The call into AMD's DLL under way on this thread, for its messages.
    static CALL: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

/// Runs `f`, a call into AMD's DLL, with its messages saying `name`.
fn calling<T>(name: &'static str, f: impl FnOnce() -> T) -> T {
    let was = CALL.replace(name);
    let r = f();
    CALL.set(was);
    r
}
const BACKEND_VK: u64 = 0x0100_0003;
const CREATE_FRAMEGENERATION: u64 = 0x2_0001;
const CONFIGURE_FRAMEGENERATION: u64 = 0x2_0002;
const PREPARE_V2: u64 = 0x2_000c;
const FRAMEGENERATION_VERSION: u64 = 0x2_000e;
const CREATE_SWAPCHAIN_VK: u64 = 0x4_0001;
const SWAPCHAIN_FUNCTIONS_VK: u64 = 0x4_0005;
const WAIT_FOR_PRESENTS_VK: u64 = 0x4_0007;
const FRAMEGENERATION_MEMORY: u64 = 0x2_0007;
const SWAPCHAIN_MEMORY_VK: u64 = 0x4_0009;
const SWAPCHAIN_VERSION_VK: u64 = 0x4_000a;
const FRAMEGENERATION_API: u32 = (4 << 22) | 2;
const SWAPCHAIN_API: u32 = 4 << 22;
const HDR: u32 = 1 << 5;
const SHARED_FLAGS: u32 = 0b1_1110;
const STATE_COMMON: u32 = 1;
const STATE_SHADER_READ: u32 = 4 | 8;
const STATE_COPY_SRC: u32 = 16;
const STATE_COPY_DEST: u32 = 32;
const STATE_PRESENT: u32 = 128;
const STATE_RENDER_TARGET: u32 = 256;
const PRESENT_CALLBACK: u64 = 0x2_0005;
const SURFACE_R8G8B8A8_UNORM: u32 = 10;
const SURFACE_B8G8R8A8_UNORM: u32 = 14;
const SURFACE_R10G10B10A2_UNORM: u32 = 17;

#[repr(C)]
struct Backend {
    header: Header,
    device: usize,
    physical_device: usize,
    get_device_proc_addr: usize,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const std::ffi::c_char,
}

/// The provider the effect's context runs ("4.0.1"), with that context, for the HUD.
static PROVIDER: Mutex<Option<(u64, String)>> = Mutex::new(None);

/// The frame generation provider AMD's DLL runs for the title, as the DLL names it; `None` while no
/// effect's context stands or PengVIn's own swapchain has taken over.
pub(crate) fn provider() -> Option<String> {
    if !holds_queue() {
        return None;
    }
    PROVIDER.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, name)| name.clone())
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

const NO_RESOURCE: Resource = Resource { resource: null_mut(), description: [0; 8], state: 0 };

#[repr(C)]
struct CreateFrameGeneration {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    back_buffer_format: u32,
}

type PresentCallback = unsafe extern "win64" fn(*mut Header, *mut c_void) -> u32;

#[repr(C)]
struct ConfigureFrameGeneration {
    header: Header,
    swapchain: u64,
    present_callback: Option<PresentCallback>,
    present_context: *mut c_void,
    generation_callback: Option<PresentCallback>,
    generation_context: *mut c_void,
    enabled: bool,
    async_workloads: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

#[repr(C)]
struct PrepareV2 {
    header: Header,
    frame: u64,
    flags: u32,
    command_buffer: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    metres: f32,
    depth: Resource,
    motion: Resource,
    camera: [[f32; 3]; 4],
}

#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct QueryMemory {
    header: Header,
    usage: *mut MemoryUsage,
}

fn log_memory(fns: &Fns, context: &mut *mut c_void, kind: u64, what: &str) {
    let mut usage = MemoryUsage::default();
    let mut q = QueryMemory { header: Header { kind, next: null_mut() }, usage: &mut usage };
    // SAFETY: a memory query on a context of that kind, into `usage`.
    let code = unsafe { (fns.query)(context, &mut q.header) };
    if code == OK {
        tracing::info!(what, mib = usage.total as f64 / 1048576.0, aliasable_mib = usage.aliasable as f64 / 1048576.0,
            "frame generation: card memory AMD's DLL holds");
    } else {
        tracing::info!(what, code, "frame generation: AMD's DLL gave no card memory number");
    }
}

const _: () = assert!(size_of::<Resource>() == 0x30);
const _: () = assert!(size_of::<ConfigureFrameGeneration>() == 144);
const _: () = assert!(size_of::<PrepareV2>() == 232);

type SubmitFn = unsafe extern "win64" fn(u32, *const c_void, VkFence) -> VkResult;

#[repr(C)]
struct QueueInfo {
    queue: VkQueue,
    family: u32,
    submit: Option<SubmitFn>,
}

#[repr(C)]
struct CreateSwapchain {
    header: Header,
    physical_device: VkPhysicalDevice,
    device: VkDevice,
    swapchain: *mut VkSwapchainKHR,
    allocator: *const c_void,
    create_info: VkSwapchainCreateInfoKHR,
    game: QueueInfo,
    async_compute: QueueInfo,
    present: QueueInfo,
    acquire: QueueInfo,
}

type CreateSwapchainFn =
    unsafe extern "win64" fn(VkDevice, *const VkSwapchainCreateInfoKHR, *const c_void, *mut VkSwapchainKHR, *mut c_void) -> VkResult;
type DestroySwapchainFn = unsafe extern "win64" fn(VkDevice, VkSwapchainKHR, *const c_void, *mut c_void);

type GetImagesFn = unsafe extern "win64" fn(VkDevice, VkSwapchainKHR, *mut u32, *mut VkImage) -> VkResult;
type AcquireFn = unsafe extern "win64" fn(VkDevice, VkSwapchainKHR, u64, VkSemaphore, VkFence, *mut u32) -> VkResult;
type PresentFn = unsafe extern "win64" fn(VkQueue, *const VkPresentInfoKHR) -> VkResult;
type SetHdrMetadataFn = unsafe extern "win64" fn(VkDevice, u32, *const VkSwapchainKHR, *const VkHdrMetadataEXT);

#[repr(C)]
#[derive(Clone, Copy)]
struct Functions {
    create: Option<CreateSwapchainFn>,
    destroy: Option<DestroySwapchainFn>,
    get_images: Option<GetImagesFn>,
    acquire: Option<AcquireFn>,
    present: Option<PresentFn>,
    set_hdr_metadata: Option<SetHdrMetadataFn>,
    present_count: *const c_void,
}

static REPLACED: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

unsafe extern "system" fn get_images(device: VkDevice, swapchain: VkSwapchainKHR, count: *mut u32, images: *mut VkImage) -> VkResult {
    // SAFETY: stored from the DLL's functions before PengVIn calls this (`Swapchain::make`).
    let f = unsafe { std::mem::transmute::<usize, GetImagesFn>(REPLACED[0].load(Ordering::Acquire)) };
    unsafe { f(device, swapchain, count, images) }
}

unsafe extern "system" fn acquire(device: VkDevice, swapchain: VkSwapchainKHR, timeout: u64, sem: VkSemaphore, fence: VkFence, index: *mut u32) -> VkResult {
    // SAFETY: as in `get_images`.
    let f = unsafe { std::mem::transmute::<usize, AcquireFn>(REPLACED[1].load(Ordering::Acquire)) };
    unsafe { f(device, swapchain, timeout, sem, fence, index) }
}

fn count_shown() {
    if !pengvin_probe::ON {
        return;
    }
    static WINDOW: Mutex<Option<(std::time::Instant, u64, u64)>> = Mutex::new(None);
    static TITLE: AtomicU64 = AtomicU64::new(0);
    let title = TITLE.fetch_add(1, Ordering::Relaxed) + 1;
    let shown = pengvin_win32::vk_thunk::dll_presents();
    let now = std::time::Instant::now();
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some((start, title0, shown0)) = *window else {
        *window = Some((now, title, shown));
        return;
    };
    let secs = now.duration_since(start).as_secs_f64();
    if secs < 5.0 {
        return;
    }
    let (t, s) = (title - title0, shown - shown0);
    tracing::info!(
        title_fps = format!("{:.1}", t as f64 / secs),
        shown_fps = format!("{:.1}", s as f64 / secs),
        title_frames = t,
        shown_frames = s,
        "frame generation: frames shown"
    );
    *window = Some((now, title, shown));
}

unsafe extern "system" fn present(queue: VkQueue, info: *const VkPresentInfoKHR) -> VkResult {
    count_shown();
    // SAFETY: as in `get_images`.
    let f = unsafe { std::mem::transmute::<usize, PresentFn>(REPLACED[2].load(Ordering::Acquire)) };
    unsafe { f(queue, info) }
}

fn dll_get_device_proc_addr(ctx: &VkContext) -> usize {
    {
        // SAFETY: Vulkan's `vkGetDeviceProcAddr`, as the thunk takes it.
        let native: pengvin_win32::vk_thunk::PfnNativeGdpa = unsafe { std::mem::transmute(ctx.inst.get_device_proc_addr) };
        pengvin_win32::vk_thunk::device_proc_addr(native)
    }
}

#[repr(C)]
struct QueryFunctions {
    header: Header,
    functions: Functions,
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// `ffxCallbackDescFrameGenerationPresent`: what AMD's swapchain hands its present callback for each frame it shows.
#[repr(C)]
struct ShownFrame {
    header: Header,
    device: *mut c_void,
    command_buffer: *mut c_void,
    frame: Resource,
    ui: Resource,
    output: Resource,
    generated: bool,
    frame_id: u64,
}

/// The layout AMD's Vulkan backend gives an image in this FidelityFX resource state.
fn layout_of(state: u32) -> VkImageLayout {
    match state {
        STATE_COPY_SRC => VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        STATE_COPY_DEST => VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        STATE_PRESENT => VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
        STATE_RENDER_TARGET => VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
        read if read != 0 && read & STATE_SHADER_READ == read => {
            VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL
        }
        _ => VK_IMAGE_LAYOUT_GENERAL,
    }
}

/// What one present draws over each frame AMD shows for it.
pub(crate) struct Shown<'a> {
    pub composer: Option<&'a Composer>,
    pub over: Option<Over<'a>>,
    /// The mod overlay and performance HUD panels, copied over last in order.
    pub hud: crate::hud::HeldPanels,
    /// A layered ASI overlay surface, drawn under PengVIn's menu.
    pub layered: Option<PerfHud<'a>>,
    pub overlays: [Option<PerfHud<'a>>; 2],
}

thread_local! {
    static SHOWN: Cell<*const Shown<'static>> = const { Cell::new(null()) };
}

/// AMD called `show_frame` outside PengVIn's present: its swapchain composes elsewhere than `composes_on_game_queue`
/// says, so the planes go back into the image it generates from (`Swapchain::shows_over`).
static SHOWN_ELSEWHERE: AtomicBool = AtomicBool::new(false);

/// Runs AMD's `vkQueuePresentKHR` with `shown` for `show_frame`. AMD's swapchain calls its present callback on this
/// thread, inside that call, when it composes on the game queue (`Swapchain::shows_over`). The callback's context
/// cannot carry it: AMD takes a new context only with a new callback.
pub(crate) fn presenting<R>(shown: &Shown<'_>, present: impl FnOnce() -> R) -> R {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            SHOWN.set(null());
        }
    }
    SHOWN.set(std::ptr::from_ref(shown).cast());
    let _clear = Clear;
    present()
}

/// Views of AMD's images the frames are shown in, made once each, until its swapchain is made again or destroyed.
static VIEWS: Mutex<Vec<(VkImage, VkImageView)>> = Mutex::new(Vec::new());

fn output_view(ctx: &VkContext, image: VkImage, format: VkFormat) -> Option<VkImageView> {
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, view)) = views.iter().find(|(i, _)| *i == image) {
        return Some(view);
    }
    let info = VkImageViewCreateInfo {
        sType: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        pNext: null(),
        flags: 0,
        image,
        viewType: VK_IMAGE_VIEW_TYPE_2D,
        format,
        components: VkComponentMapping::default(),
        subresourceRange: VkImageSubresourceRange {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            baseMipLevel: 0,
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    };
    let mut view = VK_NULL_HANDLE;
    // SAFETY: a view of an image AMD's swapchain holds until it is made again or destroyed, which drop `VIEWS`.
    let res = unsafe { (ctx.dev.create_image_view)(ctx.device, &info, null(), &mut view) };
    if res != VK_SUCCESS {
        once!(warn, res, "frame generation: no view of AMD's image; its frames are shown without the planes over the scene");
        return None;
    }
    views.push((image, view));
    Some(view)
}

fn drop_views(ctx: &VkContext) {
    for (_, view) in VIEWS.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        // SAFETY: AMD's frames that used it were shown: its swapchain waited for them before it was made again or destroyed.
        unsafe { (ctx.dev.destroy_image_view)(ctx.device, view, null()) };
    }
}

/// AMD's present callback: each frame it shows, generated or rendered, gets the planes over the title's scene,
/// PengVIn's menu and its performance HUD, drawn after generation so they are never generated.
unsafe extern "win64" fn show_frame(description: *mut Header, _: *mut c_void) -> u32 {
    let Some(ctx) = CTX.get() else {
        return 1;
    };
    // SAFETY: AMD's description of the frame it shows, for this call.
    let shown_frame = unsafe { &*description.cast::<ShownFrame>() };
    if shown_frame.header.kind != PRESENT_CALLBACK {
        return 1;
    }
    let cmd = shown_frame.command_buffer as VkCommandBuffer;
    let (frame, output) = (&shown_frame.frame, &shown_frame.output);
    let source = (frame.resource as VkImage, layout_of(frame.state));
    let (image, layout) = (output.resource as VkImage, layout_of(output.state));
    let extent = VkExtent2D { width: frame.description[2].min(output.description[2]), height: frame.description[3].min(output.description[3]) };
    if frame.description[2..4] != output.description[2..4] {
        once!(warn, frame = ?&frame.description[2..4], output = ?&output.description[2..4], "frame generation: AMD shows a frame in an image of another size");
    }
    // SAFETY: set by `presenting` on this thread for the call AMD makes this one in.
    let shown = unsafe { SHOWN.get().as_ref() };
    if shown.is_none() {
        SHOWN_ELSEWHERE.store(true, Ordering::Relaxed);
        once!(warn, "frame generation: AMD showed a frame outside PengVIn's present; from the next present the planes over the scene go back into the image it generates from");
    }
    let over = shown.and_then(|s| Some((s.composer?, s.over.as_ref()?)));
    let view = over.and_then(|(composer, _)| output_view(ctx, image, composer.format()));
    match (over, view) {
        (Some((composer, over)), Some(view)) => {
            let layered = shown.and_then(|s| s.layered).map(|hud| PerfHud {
                plane: hud.plane,
                query: hud.query,
            });
            let overlays = shown.map_or([None, None], |s| s.overlays);
            once!(info, generated = shown_frame.generated, "frame generation: the first frame shown with the planes over the title's scene drawn after generation");
            composer.record_shown(cmd, source, (image, view, layout), extent, over, layered, &overlays, shown_frame.generated);
        }
        _ => {
            let shown = (layout, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_ACCESS_2_MEMORY_READ_BIT);
            super::compose::copy_shown(ctx, cmd, source, (image, shown), extent);
        }
    }
    if let Some(shown) = shown {
        let shown_size = (output.description[2], output.description[3]);
        for hud in shown.hud.iter() {
            if let Some(at) = hud.place.at(hud.size, shown_size) {
                crate::hud::copy(ctx, cmd, hud.buffer, image, layout, at, hud.size, shown_size, hud.regions.as_deref());
            }
        }
    }
    OK
}

/// AMD's swapchain composes on the game queue, inside `vkQueuePresentKHR` on the caller's thread, when its present
/// queue cannot both draw and compute (`FrameInterpolationSwapChainVK`'s choice of composition mode).
fn composes_on_game_queue(ctx: &VkContext, family: u32) -> bool {
    let mut count = 0u32;
    // SAFETY: a count query, then the properties into room for that count.
    unsafe { (ctx.inst.get_physical_device_queue_family_properties)(ctx.physical_device, &mut count, null_mut()) };
    let mut families = vec![VkQueueFamilyProperties::default(); count as usize];
    unsafe { (ctx.inst.get_physical_device_queue_family_properties)(ctx.physical_device, &mut count, families.as_mut_ptr()) };
    let both = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
    families.get(family as usize).is_some_and(|f| f.queueFlags & both != both)
}

fn queue_submit(ctx: &VkContext) -> Option<unsafe extern "system" fn(VkQueue, u32, *const c_void, VkFence) -> VkResult> {
    static SUBMIT: OnceLock<Option<usize>> = OnceLock::new();
    let f = (*SUBMIT.get_or_init(|| {
        // SAFETY: a NUL-terminated name on PengVIn's device.
        unsafe { (ctx.inst.get_device_proc_addr)(ctx.device, c"vkQueueSubmit".as_ptr()) }.map(|f| f as usize)
    }))?;
    // SAFETY: `vkQueueSubmit`'s signature.
    Some(unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(VkQueue, u32, *const c_void, VkFence) -> VkResult,
        >(f) })
}

unsafe extern "win64" fn submit_on_graphics(count: u32, submits: *const c_void, fence: VkFence) -> VkResult {
    submit_locked(|ctx| ctx.graphics_queue(), count, submits, fence)
}

unsafe extern "win64" fn submit_on_acquire(count: u32, submits: *const c_void, fence: VkFence) -> VkResult {
    submit_locked(acquire_queue, count, submits, fence)
}

fn acquire_queue(ctx: &VkContext) -> &super::context::VkQueueHandle {
    ctx.framegen_acquire_queue().unwrap_or_else(|| ctx.compute_queue())
}

fn submit_locked(
    queue: impl Fn(&VkContext) -> &super::context::VkQueueHandle,
    count: u32,
    submits: *const c_void,
    fence: VkFence,
) -> VkResult {
    let Some(ctx) = CTX.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let Some(submit) = queue_submit(ctx) else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let queue = queue(ctx);
    let q = queue.lock();
    if super::anti_lag::pacer_active() && ctx.is_graphics_queue(queue.family(), queue.index()) {
        return unsafe {
            super::frame_pacer::submit1(ctx, *q, count, submits.cast::<VkSubmitInfo>(), fence, submit)
        };
    }
    // SAFETY: the swapchain's submits, on a queue held.
    unsafe { submit(*q, count, submits, fence) }
}

static CTX: OnceLock<&'static VkContext> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq)]
struct Display {
    size: [u32; 2],
    format: u32,
    hdr: bool,
}

struct Effect {
    resume: bool,
    context: *mut c_void,
    display: Display,
    born: u64,
    _chain: (Box<Backend>, Box<Version>),
}

// SAFETY: the context is the DLL's, used under `EFFECT`'s lock or by the DLL's own threads.
unsafe impl Send for Effect {}

impl Drop for Effect {
    fn drop(&mut self) {
        let Some(fns) = FNS.get() else {
            return;
        };
        let _one = DISPATCH.lock().unwrap_or_else(|e| e.into_inner());
        let mut provider = PROVIDER.lock().unwrap_or_else(|e| e.into_inner());
        if provider.as_ref().is_some_and(|&(context, _)| context == self.context as u64) {
            *provider = None;
        }
        drop(provider);
        // SAFETY: the effect's context, which nothing else calls while `DISPATCH` is held.
        unsafe { (fns.destroy)(&mut self.context, null()) };
        tracing::info!(display = ?self.display, "frame generation: a retired effect's context is destroyed");
    }
}

static EFFECT: Mutex<Option<Effect>> = Mutex::new(None);
static DISPLAY: Mutex<Option<Display>> = Mutex::new(None);
static UPSCALER: Mutex<Option<([u32; 2], u32)>> = Mutex::new(None);
/// every call on the context takes this lock. Order: `EFFECT`, then `DISPATCH`; `generate` takes `DISPATCH`
/// alone, never `EFFECT`, and nothing waits for an interpolation while holding `DISPATCH`.
static DISPATCH: Mutex<()> = Mutex::new(());
static REFUSED: Mutex<Option<Display>> = Mutex::new(None);
/// The frame the last configuration gave.
static CONFIGURED: AtomicU64 = AtomicU64::new(0);
/// The last configuration was taken with `show_frame` as its present callback.
static CALLED_BACK: AtomicBool = AtomicBool::new(false);
/// AMD's swapchain, for a preparation's configuration (0: none).
static SWAPCHAIN: AtomicU64 = AtomicU64::new(0);
/// That swapchain's `Swapchain::shows_over`: its configurations carry `show_frame`.
static SHOWS_OVER: AtomicBool = AtomicBool::new(false);
/// Held from a present's configuration through AMD's present.
static PRESENTING: Mutex<()> = Mutex::new(());
/// The frame AMD's swapchain last asked to generate from.
static GENERATED: AtomicU64 = AtomicU64::new(0);
static EFFECT_CONTEXT: AtomicU64 = AtomicU64::new(0);

pub fn upscaler(max_render: [u32; 2], flags: u32) {
    *UPSCALER.lock().unwrap_or_else(|e| e.into_inner()) = Some((max_render, flags));
}

#[derive(Clone, Copy, Debug)]
pub struct Prepare {
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub motion_scale: [f32; 2],
    pub frame_ms: f32,
    pub reset: bool,
    /// The upscaler's request, not a frame-generation history reset.
    pub upscale_reset: bool,
    pub near: f32,
    pub far: f32,
    pub fov: f32,
    pub metres: f32,
    /// The camera in world space: position, up, right, forward (unit vectors); zeros when it is not known.
    pub camera: [[f32; 3]; 4],
    pub camera_available: bool,
}

impl Prepare {
    fn resets_history(&self, resuming: bool) -> bool {
        self.reset || resuming
    }
}

// Keep per-frame input diagnostics bounded even if an effect repeatedly refuses work.
const INPUT_EVENT_LIMIT: u64 = 2048;

fn reserve_input_event(counter: &AtomicU64) -> bool {
    counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        (n < INPUT_EVENT_LIMIT).then(|| n + 1)
    }).is_ok()
}

#[inline]
fn preparation_skipped(reason: &'static str) {
    static EVENTS: AtomicU64 = AtomicU64::new(0);
    if cfg!(feature = "diagnostics") && switched_on() && reserve_input_event(&EVENTS) {
        tracing::info!(target: "pengvin_fg_inputs", reason,
            last_prepared = COUNTS.prepared.load(Ordering::Relaxed),
            benchmark_suppressed = crate::frame::pauses_frame_generation(),
            "Frame generation: preparation skipped");
    }
}

pub fn prepare(cmd: VkCommandBuffer, depth: &crate::upscaler::Image, motion: &crate::upscaler::Image, values: Prepare) {
    let Some(fns) = FNS.get() else {
        preparation_skipped("provider_unavailable");
        return;
    };
    let mut effect = EFFECT.lock().unwrap_or_else(|e| e.into_inner());
    let swapchain = SWAPCHAIN.load(Ordering::Acquire);
    if swapchain == 0 {
        preparation_skipped("swapchain_unavailable");
        return;
    }
    if effect.is_none() {
        let screen = *DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(screen) = screen.filter(|&s| *REFUSED.lock().unwrap_or_else(|e| e.into_inner()) != Some(s)) {
            *effect = make_effect(fns, screen);
        }
    }
    let Some(e) = effect.as_mut() else {
        preparation_skipped("effect_unavailable");
        return;
    };
    if rate_paused() {
        e.resume = true;
        preparation_skipped("base_rate_paused");
        return;
    }
    let frame = COUNTS.prepared.load(Ordering::Relaxed) + 1;
    // AMD's order: the frame is configured, then prepared. Not while a present of the frame before is under way,
    // which takes the frame configured at its start.
    let configured = {
        let _presenting = PRESENTING.lock().unwrap_or_else(|e| e.into_inner());
        configure_effect(fns, e, swapchain as VkSwapchainKHR, true, frame)
    };
    if !configured {
        preparation_skipped("configure_rejected");
        return;
    }
    let history_reset = values.resets_history(e.resume);
    let resource = |i: &crate::upscaler::Image| Resource { resource: i.image as usize as *mut c_void, description: i.description, state: STATE_COMMON };
    let mut prepare = PrepareV2 {
        header: Header { kind: PREPARE_V2, next: null_mut() },
        frame,
        flags: 0,
        command_buffer: cmd as *mut c_void,
        render: values.render,
        jitter: values.jitter,
        motion_scale: values.motion_scale,
        frame_ms: values.frame_ms,
        reset: history_reset,
        near: values.near,
        far: values.far,
        fov: values.fov,
        // The title gives its upscaler 0; its world (and view space) is in metres.
        metres: if values.metres > 0.0 { values.metres } else { 1.0 },
        depth: resource(depth),
        motion: resource(motion),
        camera: values.camera,
    };
    // SAFETY: a preparation on the effect's context, into the command buffer the title's list records into.
    let code = {
        let _one = DISPATCH.lock().unwrap_or_else(|e| e.into_inner());
        calling("prepare", || unsafe { (fns.dispatch)(&mut e.context, &mut prepare.header) })
    };
    static PREPARE_EVENTS: AtomicU64 = AtomicU64::new(0);
    if cfg!(feature = "diagnostics") && reserve_input_event(&PREPARE_EVENTS) {
        tracing::info!(target: "pengvin_fg_inputs", frame, code, accepted = code == OK,
            upscale_reset = values.upscale_reset, resume_reset = e.resume, history_reset,
            camera_available = values.camera_available, render = ?values.render, jitter = ?values.jitter,
            motion_scale = ?values.motion_scale, frame_ms = values.frame_ms,
            depth_size = ?&depth.description[2..4], depth_format = depth.description[1], depth_usage = depth.description[7],
            motion_size = ?&motion.description[2..4], motion_format = motion.description[1],
            "Frame generation: preparation result");
    }
    if code != OK {
        once!(warn, code, "frame generation: AMD's DLL refused a preparation; frames are not generated");
        return;
    }
    once!(info, frame, ?values, "frame generation: the first preparation");
    e.resume = false;
    COUNTS.prepared.store(frame, Ordering::Relaxed);
}

/// Configures the effect on `swapchain` for `frame`, on or off; whether AMD took it.
fn configure_effect(fns: &Fns, e: &mut Effect, swapchain: VkSwapchainKHR, enabled: bool, frame: u64) -> bool {
    let mut configure = ConfigureFrameGeneration {
        header: Header { kind: CONFIGURE_FRAMEGENERATION, next: null_mut() },
        swapchain,
        present_callback: SHOWS_OVER.load(Ordering::Acquire).then_some(show_frame as PresentCallback),
        present_context: null_mut(),
        generation_callback: Some(generate),
        generation_context: null_mut(),
        enabled,
        async_workloads: false,
        hudless: NO_RESOURCE,
        flags: 0,
        only_generated: false,
        rect: [0; 4],
        frame,
    };
    // SAFETY: a configuration on the effect's context.
    let code = {
        let _one = DISPATCH.lock().unwrap_or_else(|e| e.into_inner());
        calling("configure", || unsafe { (fns.configure)(&mut e.context, &mut configure.header) })
    };
    CALLED_BACK.store(code == OK && configure.present_callback.is_some(), Ordering::Relaxed);
    if code != OK {
        once!(warn, code, "frame generation: AMD's DLL refused a configuration");
        return false;
    }
    CONFIGURED.store(frame, Ordering::Relaxed);
    true
}

fn make_effect(fns: &Fns, screen: Display) -> Option<Effect> {
    let (max_render, upscaler_flags) = (*UPSCALER.lock().unwrap_or_else(|e| e.into_inner()))?;
    let ctx = CTX.get()?;
    let mut version = Box::new(Version { header: Header { kind: FRAMEGENERATION_VERSION, next: null_mut() }, version: FRAMEGENERATION_API });
    let mut backend = Box::new(Backend {
        header: Header { kind: BACKEND_VK, next: &raw mut version.header },
        device: ctx.device,
        physical_device: ctx.physical_device,
        get_device_proc_addr: dll_get_device_proc_addr(ctx),
    });
    let offered = offered(fns, (&raw mut backend.device).cast());
    tracing::info!(?offered, "frame generation: the versions AMD's DLL offers for PengVIn's device");
    let flags = (upscaler_flags & SHARED_FLAGS) | if screen.hdr { HDR } else { 0 };
    let mut create = CreateFrameGeneration {
        header: Header { kind: CREATE_FRAMEGENERATION, next: &raw mut backend.header },
        flags,
        display: screen.size,
        max_render,
        back_buffer_format: screen.format,
    };
    let mut context = null_mut();
    let born = crate::console_side::now();
    tracing::info!(screen = ?screen, ?max_render, flags = format_args!("{flags:#x}"), "frame generation: making the effect's context");
    // SAFETY: a chain of our own, kept with the context.
    let code = unsafe { (fns.create)(&mut context, &mut create.header, null()) };
    if code != OK {
        tracing::error!(code, screen = ?screen, ?max_render, flags = format_args!("{flags:#x}"), "frame generation: AMD's DLL refused the effect's context; not asked again for this display");
        *REFUSED.lock().unwrap_or_else(|e| e.into_inner()) = Some(screen);
        return None;
    }
    let mut provider = ProviderVersion { header: Header { kind: GET_PROVIDER_VERSION, next: null_mut() }, id: 0, name: null() };
    // SAFETY: a provider query on the context just made.
    let provider = if unsafe { (fns.query)(&mut context, &mut provider.header) } == OK && !provider.name.is_null() {
        // SAFETY: a NUL-terminated name the DLL keeps.
        unsafe { std::ffi::CStr::from_ptr(provider.name) }.to_string_lossy().trim().to_string()
    } else {
        String::new()
    };
    tracing::info!(screen = ?screen, ?max_render, flags = format_args!("{flags:#x}"), provider, "frame generation: the effect's context is made");
    *PROVIDER.lock().unwrap_or_else(|e| e.into_inner()) = Some((context as u64, provider));
    log_memory(fns, &mut context, FRAMEGENERATION_MEMORY, "the effect's context");
    let _one = DISPATCH.lock().unwrap_or_else(|e| e.into_inner());
    EFFECT_CONTEXT.store(context as u64, Ordering::Release);
    Some(Effect { resume: false, context, display: screen, born, _chain: (backend, version) })
}

fn wait_for_presents(fns: &Fns, mut context: *mut c_void) {
    let mut wait = Header { kind: WAIT_FOR_PRESENTS_VK, next: null_mut() };
    // SAFETY: the swapchain's context, made and not destroyed yet.
    unsafe { (fns.dispatch)(&mut context, &mut wait) };
}

/// Whether AMD's DLL made the effect's context: a served hook whose `make_effect` was refused
/// generates no frames.
pub(crate) fn effect_ready() -> bool {
    EFFECT_CONTEXT.load(Ordering::Acquire) != 0
}

fn retire_effect(effect: Option<Effect>) {
    let Some(e) = effect else {
        return;
    };
    {
        let _one = DISPATCH.lock().unwrap_or_else(|e| e.into_inner());
        EFFECT_CONTEXT.store(0, Ordering::Release);
    }
    let born = e.born;
    crate::console_side::retire_since(e, born);
}

unsafe extern "win64" fn generate(params: *mut Header, _: *mut c_void) -> u32 {
    let Some(fns) = FNS.get() else {
        return 1;
    };
    let _one = DISPATCH.lock().unwrap_or_else(|e| e.into_inner());
    let mut context = EFFECT_CONTEXT.load(Ordering::Acquire) as *mut c_void;
    if context.is_null() {
        return 1;
    }
    // `ffxDispatchDescFrameGeneration.frameID`, after the generation rectangle.
    // SAFETY: the swapchain's own description, laid out so.
    let frame = unsafe { params.cast::<u8>().add(304).cast::<u64>().read_unaligned() };
    GENERATED.store(frame, Ordering::Relaxed);
    // SAFETY: the swapchain's dispatch description, on the effect's context, which is not destroyed while
    // `DISPATCH` is held.
    let result = calling("generate", || unsafe { (fns.dispatch)(&mut context, params) });
    static CALLBACK_EVENTS: AtomicU64 = AtomicU64::new(0);
    if cfg!(feature = "diagnostics") && reserve_input_event(&CALLBACK_EVENTS) {
        // A successful SDK callback is not evidence of a frame reaching scanout.
        tracing::info!(target: "pengvin_fg_inputs", frame, result, "Frame generation: generation callback result");
    }
    COUNTS.record_generated(result);
    result
}

pub(crate) struct Swapchain {
    context: *mut c_void,
    functions: Functions,
    extent: VkExtent2D,
    configured: u64,
    shows_over: bool,
    /// The last present's configuration, carrying `show_frame`, was taken.
    called_back: bool,
}

// SAFETY: used by the presenter alone.
unsafe impl Send for Swapchain {}

fn surface_format(format: VkFormat) -> Option<u32> {
    match format {
        VK_FORMAT_A2B10G10R10_UNORM_PACK32 => Some(SURFACE_R10G10B10A2_UNORM),
        VK_FORMAT_B8G8R8A8_UNORM => Some(SURFACE_B8G8R8A8_UNORM),
        VK_FORMAT_R8G8B8A8_UNORM => Some(SURFACE_R8G8B8A8_UNORM),
        _ => None,
    }
}

impl Swapchain {
    pub(crate) fn create(ctx: &'static VkContext, ci: &VkSwapchainCreateInfoKHR, swapchain: &mut VkSwapchainKHR, pace: bool) -> Option<Result<Self, String>> {
        let fns = FNS.get()?;
        Some(Self::make(fns, ctx, ci, swapchain, pace))
    }

    fn make(fns: &Fns, ctx: &'static VkContext, ci: &VkSwapchainCreateInfoKHR, swapchain: &mut VkSwapchainKHR, pace: bool) -> Result<Self, String> {
        let format = surface_format(ci.imageFormat).ok_or_else(|| {
            format!("VkFormat {} is not one AMD's swapchain takes", ci.imageFormat)
        })?;
        let present = ctx.framegen_present_queue().ok_or("the device keeps no queue for its presents")?;
        let shows_over = composes_on_game_queue(ctx, present.family());
        let _ = CTX.set(ctx);
        let queue = |h: &super::context::VkQueueHandle, submit: Option<SubmitFn>| QueueInfo { queue: *h.lock(), family: h.family(), submit };
        let mut version = Version { header: Header { kind: SWAPCHAIN_VERSION_VK, next: null_mut() }, version: SWAPCHAIN_API };
        let mut create = CreateSwapchain {
            header: Header { kind: CREATE_SWAPCHAIN_VK, next: &raw mut version.header },
            physical_device: ctx.physical_device,
            device: ctx.device,
            swapchain,
            allocator: null(),
            // SAFETY: a plain description, copied.
            create_info: VkSwapchainCreateInfoKHR { oldSwapchain: *swapchain, ..unsafe { std::ptr::read(ci) } },
            game: queue(ctx.graphics_queue(), Some(submit_on_graphics)),
            async_compute: QueueInfo { queue: 0, family: 0, submit: None },
            present: queue(present, None),
            acquire: queue(acquire_queue(ctx), Some(submit_on_acquire)),
        };
        let mut context = null_mut();
        // SAFETY: our chain; the DLL writes its swapchain to `swapchain`.
        let code = scanout::creating(ctx, ci.surface, shows_over, pace, || unsafe {
            (fns.create)(&mut context, &mut create.header, null())
        });
        if code != OK {
            return Err(format!("AMD's DLL refused the swapchain's context (code {code})"));
        }
        let mut query = QueryFunctions {
            header: Header { kind: SWAPCHAIN_FUNCTIONS_VK, next: null_mut() },
            // SAFETY: function pointers the query writes; all None until then.
            functions: unsafe { std::mem::zeroed() },
        };
        // SAFETY: a query on the context just made.
        let code = unsafe { (fns.query)(&mut context, &mut query.header) };
        let f = query.functions;
        if code != OK || f.get_images.is_none() || f.acquire.is_none() || f.present.is_none() || f.create.is_none() || f.destroy.is_none() {
            // SAFETY: the context just made, then the swapchain it made, as the SDK orders them.
            unsafe {
                (fns.destroy)(&mut context, null());
                if code == OK
                    && let Some(destroy) = f.destroy
                {
                    destroy(ctx.device, *swapchain, null(), *swapchain as *mut c_void);
                }
            }
            let left = if code == OK && f.destroy.is_some() { "destroyed" } else { "left on the surface (no destroy function)" };
            *swapchain = VK_NULL_HANDLE;
            return Err(format!("AMD's DLL gave no swapchain functions (code {code}); its swapchain is {left}"));
        }
        log_memory(fns, &mut context, SWAPCHAIN_MEMORY_VK, "the swapchain's context");
        CONFIGURED.store(0, Ordering::Relaxed);
        CALLED_BACK.store(false, Ordering::Relaxed);
        let screen = Display { size: [ci.imageExtent.width, ci.imageExtent.height], format, hdr: ci.imageColorSpace == VK_COLOR_SPACE_HDR10_ST2084_EXT };
        *DISPLAY.lock().unwrap_or_else(|e| e.into_inner()) = Some(screen);
        let acquire = acquire_queue(ctx);
        tracing::info!(screen = ?screen, present_family = present.family(), present_queue = present.index(),
            acquire_family = acquire.family(), acquire_queue = acquire.index(), shows_over,
            "frame generation: AMD's swapchain stands for PengVIn's; with shows_over, the planes over the title's scene are drawn on each frame it shows, after generation");
        for (slot, f) in REPLACED.iter().zip([f.get_images.map(|f| f as usize), f.acquire.map(|f| f as usize), f.present.map(|f| f as usize)]) {
            slot.store(f.unwrap_or(0), Ordering::Release);
        }
        Ok(Self {
            context,
            functions: f,
            extent: ci.imageExtent,
            configured: COUNTS.prepared.load(Ordering::Relaxed),
            shows_over,
            called_back: false,
        })
    }

    pub(crate) fn get_images(&self) -> PFN_vkGetSwapchainImagesKHR {
        get_images
    }

    pub(crate) fn acquire(&self) -> PFN_vkAcquireNextImageKHR {
        acquire
    }

    pub(crate) fn present(&self) -> PFN_vkQueuePresentKHR {
        present
    }

    /// AMD calls `show_frame` for each frame it shows, inside its present: the title's planes over the scene can be
    /// left out of the image it generates from (`presenting`). Not before AMD took the callback: until a
    /// configuration is taken (no effect yet, or one AMD refused) its own composition shows the image as it is.
    pub(crate) fn shows_over(&self) -> bool {
        self.shows_over && self.called_back && !SHOWN_ELSEWHERE.load(Ordering::Relaxed)
    }

    pub(crate) fn extent(&self) -> VkExtent2D {
        self.extent
    }

    pub(crate) fn recreate(&mut self, ctx: &VkContext, ci: &VkSwapchainCreateInfoKHR, swapchain: &mut VkSwapchainKHR, pace: bool) -> VkResult {
        if surface_format(ci.imageFormat).is_none() {
            tracing::warn!(format = ci.imageFormat, "frame generation: AMD's swapchain does not take the new format");
            return VK_ERROR_FORMAT_NOT_SUPPORTED;
        }
        let create = self.functions.create.expect("checked when made");
        // No preparation configures on it while it is made again; the next present publishes it.
        SWAPCHAIN.store(0, Ordering::Release);
        drop(EFFECT.lock().unwrap_or_else(|e| e.into_inner()));
        // AMD destroys its real swapchain first and makes the new one from this description, `oldSwapchain` and
        // all: its own handle there (not a driver swapchain) ended the title at the first resize.
        let ci = VkSwapchainCreateInfoKHR { oldSwapchain: VK_NULL_HANDLE, ..*ci };
        // SAFETY: the swapchain's own recreate, with its context.
        let res = scanout::creating(ctx, ci.surface, self.shows_over, pace, || unsafe {
            create(ctx.device, &ci, null(), swapchain, *swapchain as *mut c_void)
        });
        drop_views(ctx);
        self.called_back = false;
        // The present after it configures again, whatever a preparation configured before it.
        CONFIGURED.store(0, Ordering::Relaxed);
        tracing::info!(res, size = ?[ci.imageExtent.width, ci.imageExtent.height], format = ci.imageFormat, "frame generation: AMD's swapchain is made again in place");
        res
    }

    /// Configures the effect for the present about to be made on `swapchain`, when its preparation did not: on,
    /// with the frame the last preparation numbered, when one came since the last present and the effect was made
    /// for this swapchain's size and format; off otherwise. The guard is held through the present, as AMD's
    /// swapchain takes the configured frame at its present: a preparation's configuration waits for it.
    pub(crate) fn configure(&mut self, swapchain: VkSwapchainKHR) -> pengvin_probe::MutexGuard<'static, ()> {
        SHOWS_OVER.store(self.shows_over, Ordering::Release);
        SWAPCHAIN.store(swapchain, Ordering::Release);
        let mut effect = EFFECT.lock().unwrap_or_else(|e| e.into_inner());
        let presenting = PRESENTING.lock().unwrap_or_else(|e| e.into_inner());
        let (Some(fns), Some(e)) = (FNS.get(), effect.as_mut()) else {
            // No configuration this present: whether AMD still holds `show_frame` is not known.
            self.called_back = false;
            return presenting;
        };
        let screen = *DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        let prepared = COUNTS.prepared.load(Ordering::Relaxed);
        let enabled = prepared > self.configured && screen == Some(e.display);
        let skipped = prepared.saturating_sub(self.configured);
        if skipped > 1 {
            once!(info, skipped, "frame generation: more than one preparation between two presents");
        }
        let frame = if enabled { prepared } else { self.configured };
        // The preparation configured its frame before it was prepared, as AMD asks.
        if !(enabled && CONFIGURED.load(Ordering::Relaxed) == frame) {
            configure_effect(fns, e, swapchain, enabled, frame);
        }
        self.called_back = CALLED_BACK.load(Ordering::Relaxed);
        self.configured = frame;
        presenting
    }

    pub(crate) fn set_hdr_metadata(&self, device: VkDevice, swapchain: VkSwapchainKHR, metadata: &VkHdrMetadataEXT) -> bool {
        let Some(set) = self.functions.set_hdr_metadata else { return false;
        };
        // SAFETY: the DLL's replacement of vkSetHdrMetadataEXT, for the swapchain it made; both pointers live
        // through the call.
        unsafe { set(device, 1, &swapchain, metadata) };
        true
    }

    pub(crate) fn destroy(self, ctx: &VkContext, swapchain: VkSwapchainKHR) {
        let Some(fns) = FNS.get() else {
            return;
        };
        // Unpublished first: a preparation that read it holds EFFECT, so it is done before the effect retires.
        SWAPCHAIN.store(0, Ordering::Release);
        let effect = EFFECT.lock().unwrap_or_else(|e| e.into_inner()).take();
        *DISPLAY.lock().unwrap_or_else(|e| e.into_inner()) = None;
        wait_for_presents(fns, self.context);
        let mut context = self.context;
        // SAFETY: the swapchain's context, then the swapchain it made, whose own handle is the destroy's context.
        unsafe {
            (fns.destroy)(&mut context, null());
            (self.functions.destroy.expect("checked when made"))(ctx.device, swapchain, null(), swapchain as *mut c_void);
        }
        retire_effect(effect);
        drop_views(ctx);
        tracing::info!("frame generation: AMD's swapchain and contexts are destroyed");
    }
}

pub mod mfg;

#[cfg(test)]
mod tests {
    #[test]
    fn input_trace_stops_at_its_budget() {
        let events = super::AtomicU64::new(super::INPUT_EVENT_LIMIT - 1);
        assert!(super::reserve_input_event(&events));
        assert!(!super::reserve_input_event(&events));
        assert!(!super::reserve_input_event(&events));
        assert_eq!(events.load(super::Ordering::Relaxed), super::INPUT_EVENT_LIMIT);
    }

    #[test]
    fn upscaler_reset_does_not_reset_frame_generation_history() {
        let mut prepare = super::Prepare {
            render: [1920, 1080],
            jitter: [0.0; 2],
            motion_scale: [1.0; 2],
            frame_ms: 16.0,
            reset: false,
            upscale_reset: false,
            near: 0.1,
            far: 1000.0,
            fov: 1.0,
            metres: 1.0,
            camera: [[0.0; 3]; 4],
            camera_available: false,
        };
        for upscale_reset in [false, true] {
            prepare.upscale_reset = upscale_reset;
            for reset in [false, true] {
                prepare.reset = reset;
                for resuming in [false, true] {
                    assert_eq!(prepare.resets_history(resuming), reset || resuming);
                }
            }
        }
    }

    #[test]
    fn generation_counts_only_successful_callbacks_and_leaves_preparation_intact() {
        let counts = super::FrameCounts::new();
        counts.prepared.store(9, super::Ordering::Relaxed);
        counts.record_generated(super::OK);
        counts.record_generated(1);
        assert_eq!(counts.generated.load(super::Ordering::Relaxed), 1);
        assert_eq!(counts.prepared.load(super::Ordering::Relaxed), 9);
    }

    use super::*;

    #[test]
    fn the_swapchain_description_has_the_sdks_layout() {
        assert_eq!(size_of::<QueueInfo>(), 24);
        assert_eq!(std::mem::offset_of!(CreateSwapchain, create_info), 48);
        assert_eq!(std::mem::offset_of!(CreateSwapchain, game), 48 + size_of::<VkSwapchainCreateInfoKHR>());
        assert_eq!(std::mem::offset_of!(ConfigureFrameGeneration, hudless), 64);
        assert_eq!(std::mem::offset_of!(ConfigureFrameGeneration, frame), 136);
        assert_eq!(std::mem::offset_of!(PrepareV2, depth), 88);
        assert_eq!(size_of::<Functions>(), 56);
        assert_eq!(std::mem::offset_of!(ShownFrame, command_buffer), 24);
        assert_eq!(std::mem::offset_of!(ShownFrame, frame), 32);
        assert_eq!(std::mem::offset_of!(ShownFrame, output), 128);
        assert_eq!(std::mem::offset_of!(ShownFrame, generated), 176);
        assert_eq!(std::mem::offset_of!(ShownFrame, frame_id), 184);
    }

    #[test]
    fn fidelityfx_states_take_the_layouts_amds_vulkan_backend_gives_them() {
        let cases = [
            ("common", 1, VK_IMAGE_LAYOUT_GENERAL),
            ("unordered access", 2, VK_IMAGE_LAYOUT_GENERAL),
            ("compute read", 4, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
            ("pixel read", 8, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
            ("pixel and compute read", 12, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL),
            ("copy source", 16, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL),
            ("generic read", 20, VK_IMAGE_LAYOUT_GENERAL),
            ("copy destination", 32, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL),
            ("present", 128, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR),
            ("render target", 256, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL),
        ];
        for (name, state, layout) in cases {
            assert_eq!(layout_of(state), layout, "{name}");
        }
    }

}
