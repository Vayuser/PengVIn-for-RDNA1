#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::gpu_caps::UpscalerBackend;
use super::hook::{hook_inline_n, hook_vtable_slot, read32, read64};
use super::sys;
use pengvin_hle::modules::fidelityfx;
use pengvin_loader::resolution::{self, Fsr4Preset};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const FOV_HOOK_RVA: usize = 0x416324C;
const FOV_BACK_RVA: usize = 0x4163254;
const FOV_MIN_CLAMP_RVA: usize = 0x5FC6ED8;

const FN_SET_VIEWPORT_RVA: usize = 0x13CBCA0;
const MOVIE_TABLE_RVA: usize = 0x74E4070;
const MOVIE_REC: usize = 0x1350;
const WRAPPER_VT_RVA: usize = 0x6568900;
const HASH_HUD: u32 = 0x944FA9D9;
const HASH_MINIMAP: u32 = 0x3D88F3F5;

// VI-Ultrawide DisableUpscaling::Full sites + title upscaler vtable slot (`0x7e9440`).
const OWN_SCALE_RVA: usize = 0x28F1E78;
/// The set-up's `vmaxss xmm0, xmm0, [rsi+0x90]`: the largest render scale (`+0x94`) is `max(2/3, scale)`.
const LARGEST_SCALE_RVA: usize = 0x28F1E87;
const LARGEST_SCALE_MAX: [u8; 8] = [0xc5, 0xfa, 0x5f, 0x86, 0x90, 0x00, 0x00, 0x00];
/// `vmovss xmm0, [rsi+0x90]`: the largest render scale is the render scale.
const LARGEST_SCALE_COPY: [u8; 8] = [0xc5, 0xfa, 0x10, 0x86, 0x90, 0x00, 0x00, 0x00];
/// The title's own scale, and the floor its set-up puts under the largest render scale.
const TITLE_SCALE: f32 = 2.0 / 3.0;
const RENDERER_PICK_RVA: usize = 0x007E9421;
const FSR_MODE_RVA: usize = 0x028EF69A;
const FSR_NATIVE_LOAD_RVA: usize = 0x028EF6A8;
const FSR_SCALED_LOAD_RVA: usize = 0x028EF6B2;
const VT_UPSCALER_GET_RENDER_SIZE_SLOT_RVA: usize = 0x6300C40;
const FN_UPSCALER_GET_RENDER_SIZE_RVA: usize = 0x007E9440;
/// The built-in upscaler's largest render size (`vtable 0x6300bf0 + 0x58`), output times `+0x94`, truncated.
const VT_UPSCALER_GET_MAX_RENDER_SIZE_SLOT_RVA: usize = 0x6300C48;
const FN_UPSCALER_GET_MAX_RENDER_SIZE_RVA: usize = 0x007E9380;
const VT_FSR_GET_RENDER_SIZE_SLOT_RVA: usize = 0x6300BA0;
const FN_FSR_GET_RENDER_SIZE_RVA: usize = 0x028EF680;

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static FOV_FLOAT_ADDR: AtomicUsize = AtomicUsize::new(0);
static ORIG_SET_VIEWPORT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static ORIG_FSR_GET_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_MAX_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static LOGGED_MAX: LoggedOnce = LoggedOnce::new();
static LOGGED_RENDER: LoggedOnce = LoggedOnce::new();
static LOGGED_FSR_RENDER: LoggedOnce = LoggedOnce::new();

/// How many different answers one hook's log remembers.
const LOGGED_SLOTS: usize = 8;

/// The answers one render-size hook has already logged. The title asks for more than one output in a
/// frame (3840x2160 and the window's own size), so remembering only the last answer logs every call.
/// The hooks run on the title's threads every frame: no lock, no allocation.
struct LoggedOnce {
    slots: [AtomicU64; LOGGED_SLOTS],
}

impl LoggedOnce {
    const fn new() -> Self {
        Self { slots: [const { AtomicU64::new(0) }; LOGGED_SLOTS] }
    }

    /// True when `sig` has not been given before, and it is then remembered. 0 marks a free slot: a
    /// real answer is never 0 (an output's width is in its top bits), and 0 is never new. With every
    /// slot taken a further answer is not new either, so the log cannot grow with the frame count.
    fn first_time(&self, sig: u64) -> bool {
        if sig == 0 {
            return false;
        }
        for slot in &self.slots {
            match slot.compare_exchange(0, sig, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(held) if held == sig => return false,
                Err(_) => {}
            }
        }
        false
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SfViewport {
    buf_w: i32,
    buf_h: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    scissor_l: i32,
    scissor_t: i32,
    scissor_w: i32,
    scissor_h: i32,
    flags: u32,
    scale: f32,
    aspect: f32,
}

fn is_hud_movie(movie: usize) -> bool {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 || movie < 0x10000 {
        return false;
    }
    for i in 0..14 {
        let Some(wrapper) = read64(base + MOVIE_TABLE_RVA + i * MOVIE_REC) else { continue };
        if wrapper < 0x10000 || read64(wrapper).unwrap_or(0) != base + WRAPPER_VT_RVA {
            continue;
        }
        if read64(wrapper + 0xc0).unwrap_or(0) == movie {
            let fe = read64(wrapper + 0xb0).unwrap_or(0);
            let hash = if fe > 0x10000 { read32(fe).unwrap_or(0) } else { 0 };
            return hash == HASH_HUD || hash == HASH_MINIMAP;
        }
    }
    false
}

unsafe extern "win64" fn hk_set_viewport(movie: usize, vp_ptr: *const SfViewport) {
    let orig: extern "win64" fn(usize, *const SfViewport) =
        unsafe { std::mem::transmute(ORIG_SET_VIEWPORT.load(Ordering::Acquire)) };
    let hs = config::hud_scale();
    if !vp_ptr.is_null() && (hs - 1.0).abs() > 0.005 && is_hud_movie(movie) {
        let mut vp = unsafe { *vp_ptr };
        if vp.width > 0 && vp.height > 0 && vp.buf_w > 0 && vp.buf_h > 0 {
            let inv = 1.0 / hs;
            let new_w = ((vp.width as f32) * inv).round().clamp(320.0, 16384.0) as i32;
            let new_h = ((vp.height as f32) * inv).round().clamp(180.0, 16384.0) as i32;
            vp.left += (vp.width - new_w) / 2;
            vp.top += (vp.height - new_h) / 2;
            vp.width = new_w;
            vp.height = new_h;
            if vp.scale > 0.0 {
                vp.scale *= hs;
            }
            orig(movie, &vp);
            return;
        }
    }
    orig(movie, vp_ptr);
}

pub fn apply_fov_scale(scale: f32) {
    let addr = FOV_FLOAT_ADDR.load(Ordering::Acquire);
    if addr != 0 {
        unsafe { std::ptr::write_volatile(addr as *mut f32, scale.clamp(0.5, 2.0)); }
    }
}

pub fn apply_hud_scale(scale: f32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let mut dirtied = 0u32;
    for i in 0..14 {
        let Some(wrapper) = read64(base + MOVIE_TABLE_RVA + i * MOVIE_REC) else { continue };
        if wrapper < 0x10000 || read64(wrapper).unwrap_or(0) != base + WRAPPER_VT_RVA {
            continue;
        }
        let fe = read64(wrapper + 0xb0).unwrap_or(0);
        let hash = if fe > 0x10000 { read32(fe).unwrap_or(0) } else { 0 };
        if hash == HASH_HUD || hash == HASH_MINIMAP {
            unsafe {
                let flags_ptr = (wrapper + 0xcc) as *mut u8;
                let cur = std::ptr::read_volatile(flags_ptr);
                std::ptr::write_volatile(flags_ptr, cur | 0x40);
            }
            dirtied += 1;
        }
    }
    super::log(&format!(
        "ultrawide: HUD scale set to {:.2}x (dirtied {dirtied} HUD/minimap wrappers)",
        scale.clamp(0.8, 1.5)
    ));
}

fn install_fov_hook(base: usize, cave_cursor: &mut usize) {
    let target = base + FOV_HOOK_RVA;
    let Some(cur) = sys::peek(target, 8) else {
        return;
    };
    const STOCK: [u8; 8] = [0xc5, 0xf8, 0x2e, 0x3d, 0x84, 0x3c, 0xe6, 0x01];
    if cur != STOCK {
        super::log(&format!("ultrawide: FOV_HOOK mismatch: {:02x?}", cur));
        return;
    }

    let cave = *cave_cursor;
    *cave_cursor += 32;
    let float_addr = cave + 24;

    let rel_clamp = (base + FOV_MIN_CLAMP_RVA) as isize - (cave + 16) as isize;
    let rel_back = (base + FOV_BACK_RVA) as isize - (cave + 21) as isize;
    let rel_to_cave = cave as isize - (target + 5) as isize;
    if rel_clamp < i32::MIN as isize
        || rel_clamp > i32::MAX as isize
        || rel_back < i32::MIN as isize
        || rel_back > i32::MAX as isize
        || rel_to_cave < i32::MIN as isize
        || rel_to_cave > i32::MAX as isize
    {
        return;
    }

    let mut cbuf = [0x90u8; 28];
    cbuf[0..8].copy_from_slice(&[0xc5, 0xc2, 0x59, 0x3d, 16, 0, 0, 0]);
    cbuf[8..12].copy_from_slice(&[0xc5, 0xf8, 0x2e, 0x3d]);
    cbuf[12..16].copy_from_slice(&(rel_clamp as i32).to_le_bytes());
    cbuf[16] = 0xe9;
    cbuf[17..21].copy_from_slice(&(rel_back as i32).to_le_bytes());
    cbuf[24..28].copy_from_slice(&config::fov_scale().to_le_bytes());

    unsafe {
        std::ptr::copy_nonoverlapping(cbuf.as_ptr(), cave as *mut u8, cbuf.len());
    }

    let mut patch = [0x90u8; 8];
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&(rel_to_cave as i32).to_le_bytes());

    // The site is only 4-byte aligned, so it takes a byte copy, not a `u64` store.
    if !write_code_bytes(target, &patch) {
        return;
    }

    FOV_FLOAT_ADDR.store(float_addr, Ordering::Release);
    super::log(&format!(
        "ultrawide: installed live FOV hook at {target:#x} -> cave {cave:#x} (init={:.2}x)",
        config::fov_scale()
    ));
}

fn write_code_bytes(addr: usize, bytes: &[u8]) -> bool {
    let mut old = 0u32;
    if unsafe { sys::VirtualProtect(addr as *mut c_void, bytes.len(), 0x40, &mut old) } == 0 {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
        sys::VirtualProtect(addr as *mut c_void, bytes.len(), old, &mut old);
        sys::FlushInstructionCache(sys::GetCurrentProcess(), addr as *const c_void, bytes.len());
    }
    true
}

/// Renderer 6 scale: `Off (Native)` is always `1.0`; `Rockstar TAAU` follows `Upscaler Quality`, clamped `0.5..=1.0` (its engine floor).
fn desired_internal_scale() -> f32 {
    internal_scale(config::upscaler_backend(), config::upscaler_quality())
}

pub(super) fn internal_scale(backend: i32, quality: i32) -> f32 {
    let raw = if backend == UpscalerBackend::BuiltIn as i32 {
        config::upscaler_quality_scale(quality)
    } else {
        1.0f32
    };
    raw.clamp(0.5, 1.0)
}

/// The scale the title's upscaler was set to at boot (`f32` bits; 0 before the boot patch).
static BOOT_SCALE_BITS: AtomicU32 = AtomicU32::new(0);

/// Boot render scale written to (or left at) `OWN_SCALE` (`+0x28f1e78`) during `install`.
pub fn boot_render_scale() -> Option<f32> {
    let bits = BOOT_SCALE_BITS.load(Ordering::Acquire);
    (bits != 0).then(|| f32::from_bits(bits))
}

static LIVE_SCALE: AtomicU32 = AtomicU32::new(0);
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

fn request_resize(quality: Fsr4Preset) -> bool {
    let scale = quality.scale();
    let current = LIVE_SCALE.load(Ordering::Acquire);
    if current == scale.to_bits() || (current == 0 && Some(quality) == Fsr4Preset::asked()) {
        return true;
    }
    let base = GAME_BASE.load(Ordering::Acquire);
    let renderer = base + 0x75de450;
    let vtable = base + 0x61ecc90;
    let refresh = base + 0x2473670;
    if base == 0 || ORIG_FSR_GET_RENDER_SIZE.load(Ordering::Acquire) == 0
        || read64(renderer) != Some(vtable) || read64(vtable + 0x98) != Some(refresh)
        || sys::peek(refresh, 8).as_deref() != Some(&[0xc6, 5, 0xa9, 0xad, 0x16, 5, 1, 0xc3])
    {
        tracing::warn!("The title's graphics refresh is unavailable");
        return false;
    }
    let request: extern "win64" fn(usize) = unsafe { std::mem::transmute(refresh) };
    LIVE_SCALE.store(scale.to_bits(), Ordering::Release);
    request(renderer);
    true
}

fn apply_selection() {
    if !REFRESH_PENDING.load(Ordering::Acquire) || super::page::is_active()
        || !REFRESH_PENDING.swap(false, Ordering::AcqRel)
    {
        return;
    }
    let backend = UpscalerBackend::from_i32(config::upscaler_backend());
    let quality = super::shared::quality_of(config::upscaler_quality());
    if let Some(backend) = super::shared::upscaler_of(backend)
        && backend.fidelityfx(quality).preset().is_some()
        && request_resize(quality)
    {
        fidelityfx::switch(backend, quality);
    }
}

pub fn sync_upscaler_scale() {
    if fidelityfx::switching() {
        REFRESH_PENDING.store(true, Ordering::Release);
        return;
    }
    let scale = desired_internal_scale();
    let boot = f32::from_bits(BOOT_SCALE_BITS.load(Ordering::Acquire));
    super::log(&format!(
        "ultrawide: upscaler scale {scale:.4} chosen (backend={}, quality={}); this session runs at {boot:.4}, a change applies on next launch",
        UpscalerBackend::from_i32(config::upscaler_backend()).name(),
        config::upscaler_quality_name(config::upscaler_quality())
    ));
    if builtin_output(super::boot_state()).is_some() {
        // The title's next size query publishes what it renders then.
        pengvin_gpu::d3d12x::discard_zero::upscaling([0, 0], [0, 0]);
    }
}

/// The output the built-in upscaler was booted for; None under another backend, whatever the menu picks for the next launch.
fn builtin_output(boot: Option<super::BootAppliedState>) -> Option<(u32, u32)> {
    let boot = boot.filter(|boot| boot.upscaler == UpscalerBackend::BuiltIn as i32)?;
    Some(if boot.sized { (boot.rx, boot.ry) } else { pengvin_loader::resolution::default_output() })
}

/// The title also asks for the sizes of its 3840x2160 UI, which are not those it upscales at.
fn upscales_to(boot: Option<super::BootAppliedState>, output: (u32, u32)) -> bool {
    builtin_output(boot) == Some(output)
}

/// The bytes of the title's `mov dword [rcx+0x90], imm32` at `OWN_SCALE_RVA` with `scale` as its immediate.
fn own_scale_code(scale: f32) -> [u8; 10] {
    const PREFIX: [u8; 6] = [0xc7, 0x81, 0x90, 0x00, 0x00, 0x00];
    let mut code = [0u8; 10];
    code[..6].copy_from_slice(&PREFIX);
    code[6..].copy_from_slice(&scale.to_le_bytes());
    code
}

/// What the boot patch does at `OWN_SCALE_RVA`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ScaleStep {
    /// The bytes there are not the title's set-up.
    Mismatch,
    /// The loader already wrote the scale `display.render_scale` asks for (or `display.upscaler = "off"`'s 1.0).
    LoaderSet,
    /// The menu's own scale is there already.
    Already(f32),
    /// The scale to write: the asked one when the loader did not write it (an ultrawide output skips the loader's
    /// size patches), the menu's own otherwise.
    Write(f32),
}

fn own_scale_step(cur: &[u8], asked: Option<f32>, desired: f32) -> ScaleStep {
    let want = asked.unwrap_or(desired);
    let full = own_scale_code(want);
    if cur.len() != full.len() || cur[..6] != full[..6] {
        ScaleStep::Mismatch
    } else if cur == full {
        if asked.is_some() { ScaleStep::LoaderSet } else { ScaleStep::Already(want) }
    } else {
        ScaleStep::Write(want)
    }
}

fn write_own_scale(base: usize, own_addr: usize, old_s: f32, want: f32) {
    if write_code_bytes(own_addr, &own_scale_code(want)) {
        BOOT_SCALE_BITS.store(want.to_bits(), Ordering::Release);
        super::log(&format!("ultrawide: OWN_SCALE (+0x28f1e78) {old_s:.4} -> {want:.4}"));
        keep_largest_scale_at_render_scale(base, want);
    } else {
        BOOT_SCALE_BITS.store(old_s.to_bits(), Ordering::Release);
    }
}

/// Whether the set-up must take its largest render scale from `scale` instead of `max(2/3, scale)`.
fn needs_largest_scale_copy(scale: f32) -> bool {
    scale < TITLE_SCALE
}

/// The built-in upscaler's execute (`+0x28f1ea0`) has no entity-mask upscale: only the FidelityFX one
/// (`+0x28ef700` -> `+0x28f0d70`) draws the render-size mask up to the largest render size. So under the
/// built-in upscaler the grade reads the mask the resolve writes only when both sizes agree, as they do at the
/// title's own 2/3. Below 2/3 the set-up would keep the largest size at 2/3 and lose the arc and focus
/// highlights (#1990); there the largest scale follows the render scale. At 2/3 and above the bytes stay stock.
fn keep_largest_scale_at_render_scale(base: usize, scale: f32) {
    if !needs_largest_scale_copy(scale) {
        return;
    }
    let addr = base + LARGEST_SCALE_RVA;
    match sys::peek(addr, LARGEST_SCALE_MAX.len()) {
        Some(cur) if cur[..] == LARGEST_SCALE_COPY => {
            super::log("ultrawide: largest render scale (+0x28f1e87) already follows the render scale");
        }
        Some(cur) if cur[..] == LARGEST_SCALE_MAX => {
            if write_code_bytes(addr, &LARGEST_SCALE_COPY) {
                super::log(&format!(
                    "ultrawide: largest render scale (+0x28f1e87) max(2/3, scale) -> scale ({scale:.4})"
                ));
            }
        }
        cur => super::log(&format!("ultrawide: largest render scale (+0x28f1e87) mismatch: {cur:02x?}")),
    }
}

unsafe extern "win64" fn hk_get_render_size(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) {
    let render = unsafe { render_size_within(this, out_w, out_h, output_w, output_h) };
    if let Some((rw, rh)) = render
        && upscales_to(super::boot_state(), (output_w, output_h))
    {
        pengvin_gpu::d3d12x::discard_zero::upscaling([rw, rh], [output_w, output_h]);
    }
}

/// The title's answer held within the output; it publishes nothing, so the largest-size query can ask too.
unsafe fn render_size_within(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) -> Option<(u32, u32)> {
    let orig: extern "win64" fn(usize, *mut u32, *mut u32, u32, u32) =
        unsafe { std::mem::transmute(ORIG_GET_RENDER_SIZE.load(Ordering::Acquire)) };
    orig(this, out_w, out_h, output_w, output_h);
    if !out_w.is_null() && !out_h.is_null() {
        let (rw, rh) = unsafe { (*out_w, *out_h) };
        if rw > output_w && output_w > 0 {
            unsafe { *out_w = output_w };
        }
        if rh > output_h && output_h > 0 {
            unsafe { *out_h = output_h };
        }
        let (rw, rh) = unsafe { (*out_w, *out_h) };
        let sig = ((output_w as u64) << 48)
            | ((output_h as u64) << 32)
            | ((rw as u64) << 16)
            | (rh as u64);
        if LOGGED_RENDER.first_time(sig) {
            super::log(&format!(
                "ultrawide: render_size output={output_w}x{output_h} -> render={rw}x{rh} (scale={:.4}, built_in_upscaler={})",
                f32::from_bits(BOOT_SCALE_BITS.load(Ordering::Acquire)),
                if config::upscaler_backend() == UpscalerBackend::BuiltIn as i32 {
                    "ON"
                } else {
                    "OFF"
                }
            ));
        }
        return Some((rw, rh));
    }
    None
}

/// The built-in upscaler's largest render size is its render size, to the pixel. The title's size routine
/// (`+0x7e92f0`) takes the two from vtable `+0x50` and `+0x58`, and its post path (`+0x575a620`) tests them for
/// equality in pixels: the render size is rounded down (to even, or a multiple of 16 for a wide output, by the
/// loader) while `+0x58` only truncates, so equal scales can still differ by a pixel and lose the entity mask
/// (#1990). The title's own sizes at 2/3 already agree, so on the console's sizes this returns what it did.
unsafe extern "win64" fn hk_get_max_render_size(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) {
    let orig: extern "win64" fn(usize, *mut u32, *mut u32, u32, u32) =
        unsafe { std::mem::transmute(ORIG_GET_MAX_RENDER_SIZE.load(Ordering::Acquire)) };
    let (mut mw, mut mh) = (0u32, 0u32);
    orig(this, &mut mw, &mut mh, output_w, output_h);
    if out_w.is_null() || out_h.is_null() {
        return;
    }
    let (mut rw, mut rh) = (mw, mh);
    if ORIG_GET_RENDER_SIZE.load(Ordering::Acquire) != 0 {
        unsafe { render_size_within(this, &mut rw, &mut rh, output_w, output_h) };
    }
    unsafe {
        *out_w = rw;
        *out_h = rh;
    }
    let sig = ((mw as u64) << 48) | ((mh as u64) << 32) | ((rw as u64) << 16) | (rh as u64);
    if LOGGED_MAX.first_time(sig) {
        super::log(&format!(
            "ultrawide: largest render size output={output_w}x{output_h}: title's {mw}x{mh} -> render size {rw}x{rh}"
        ));
    }
}

unsafe extern "win64" fn hk_fsr_get_render_size(
    this: usize,
    out_w: *mut u32,
    out_h: *mut u32,
    output_w: u32,
    output_h: u32,
) {
    let orig: extern "win64" fn(usize, *mut u32, *mut u32, u32, u32) =
        unsafe { std::mem::transmute(ORIG_FSR_GET_RENDER_SIZE.load(Ordering::Acquire)) };
    orig(this, out_w, out_h, output_w, output_h);
    if !out_w.is_null() && !out_h.is_null() {
        apply_selection();
        let scale = LIVE_SCALE.load(Ordering::Acquire);
        if scale != 0 && output_w > 0 && output_h > 0 {
            let size = resolution::render_size((output_w, output_h), f32::from_bits(scale));
            unsafe { (*out_w, *out_h) = size };
        }
        let (mut rw, mut rh) = unsafe { (*out_w, *out_h) };
        if rw > output_w && output_w > 0 {
            rw = output_w;
            unsafe { *out_w = rw };
        }
        if rh > output_h && output_h > 0 {
            rh = output_h;
            unsafe { *out_h = rh };
        }
        let sig = ((output_w as u64) << 48)
            | ((output_h as u64) << 32)
            | ((rw as u64) << 16)
            | (rh as u64);
        if LOGGED_FSR_RENDER.first_time(sig) {
            super::log(&format!(
                "ultrawide: FidelityFX FSR render_size output={output_w}x{output_h} -> render={rw}x{rh} (backend={}, quality={})",
                UpscalerBackend::from_i32(config::upscaler_backend()).name(),
                config::upscaler_quality_name(config::upscaler_quality())
            ));
        }
    }
}

fn install_upscaler_disable_patches(base: usize) {
    // 1. The title's upscaler set-up stores its scale at OWN_SCALE (+0x28f1e78); its render size and its
    //    largest render size (+0x94, which sizes the post path) both come from it. The chosen scale goes there,
    //    as `display.render_scale` does in the loader, and below 2/3 the largest scale follows it, so both sizes
    //    agree as on the console (#1990).
    let own_addr = base + OWN_SCALE_RVA;
    if let Some(cur) = sys::peek(own_addr, 10) {
        let asked = pengvin_loader::settings::settings().render_scale.map(|scale| scale.get());
        let step = own_scale_step(&cur, asked, desired_internal_scale());
        let old_s = f32::from_le_bytes([cur[6], cur[7], cur[8], cur[9]]);
        match step {
            ScaleStep::Mismatch => super::log(&format!("ultrawide: OWN_SCALE (+0x28f1e78) mismatch: {cur:02x?}")),
            ScaleStep::LoaderSet => {
                BOOT_SCALE_BITS.store(old_s.to_bits(), Ordering::Release);
                super::log(&format!(
                    "ultrawide: OWN_SCALE (+0x28f1e78) left at {old_s:.4}: display.render_scale set it"
                ));
            }
            ScaleStep::Already(want) => {
                BOOT_SCALE_BITS.store(want.to_bits(), Ordering::Release);
                super::log(&format!("ultrawide: OWN_SCALE (+0x28f1e78) already {want:.4}"));
                keep_largest_scale_at_render_scale(base, want);
            }
            ScaleStep::Write(want) => write_own_scale(base, own_addr, old_s, want),
        }
    }

    // Disable forced FSR 4K renderer 7 unless `display.upscaler` asks for FidelityFX.
    let explicit_fsr4 = crate::settings::get().display.fidelityfx().preset().is_some();
    if !explicit_fsr4 && config::upscaler_backend() != UpscalerBackend::BuiltIn as i32 {
        let pick_addr = base + RENDERER_PICK_RVA;
        if sys::peek(pick_addr, 8).as_deref() == Some(&[0xb8, 0x07, 0, 0, 0, 0x90, 0x90, 0x90]) {
            let _ = write_code_bytes(pick_addr, &[0xb8, 0x06, 0, 0, 0, 0x0f, 0x45, 0xc1]);
            super::log("ultrawide: DisableUpscaling::Full reverted forced renderer 7 -> 6 at +0x7e9421");
        }
        let mode_addr = base + FSR_MODE_RVA;
        if let Some(cur) = sys::peek(mode_addr, 14)
            && cur[0] == 0xb8
                && cur[5..14] == [0x41, 0x89, 0x86, 0x90, 0x00, 0x00, 0x00, 0xeb, 0x0a]
            {
                let _ = write_code_bytes(
                    mode_addr,
                    &[0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0, 0, 0, 0x84, 0xc0, 0x75, 0x0a],
                );
                let _ = write_code_bytes(
                    base + FSR_NATIVE_LOAD_RVA,
                    &[0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08],
                );
                let _ = write_code_bytes(
                    base + FSR_SCALED_LOAD_RVA,
                    &[0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03],
                );
                super::log("ultrawide: DisableUpscaling::Full restored stock FSR sizing branch at +0x28ef69a");
            }
    }

    hook_vtable_slot(
        "Upscaler::GetRenderSize",
        base + VT_UPSCALER_GET_RENDER_SIZE_SLOT_RVA,
        0,
        base + FN_UPSCALER_GET_RENDER_SIZE_RVA,
        hk_get_render_size as *const () as usize,
        &ORIG_GET_RENDER_SIZE,
    );
    hook_vtable_slot(
        "Upscaler::GetMaxRenderSize",
        base + VT_UPSCALER_GET_MAX_RENDER_SIZE_SLOT_RVA,
        0,
        base + FN_UPSCALER_GET_MAX_RENDER_SIZE_RVA,
        hk_get_max_render_size as *const () as usize,
        &ORIG_GET_MAX_RENDER_SIZE,
    );
    hook_vtable_slot(
        "FidelityFX::GetRenderSize",
        base + VT_FSR_GET_RENDER_SIZE_SLOT_RVA,
        0,
        base + FN_FSR_GET_RENDER_SIZE_RVA,
        hk_fsr_get_render_size as *const () as usize,
        &ORIG_FSR_GET_RENDER_SIZE,
    );
}

pub fn install(base: usize, cave_cursor: &mut usize) {
    GAME_BASE.store(base, Ordering::SeqCst);
    install_fov_hook(base, cave_cursor);
    install_upscaler_disable_patches(base);

    // If vi_ultrawide already installed menu_cave at SetViewport (0x13CBCA0 -> 0xe9 ...),
    // skip our duplicate SetViewport hook so 4K-proportion submenu scaling stays intact!
    if sys::peek(base + FN_SET_VIEWPORT_RVA, 1).as_deref() == Some(&[0xe9]) {
        super::log("ultrawide: SetViewport already owned by vi_ultrawide::menu_cave -> keeping 4K submenu scaling");
    } else {
        hook_inline_n(
            "Scaleform::MovieImpl::SetViewport",
            base + FN_SET_VIEWPORT_RVA,
            &[0x56, 0x57, 0x48, 0x83, 0xec, 0x68],
            hk_set_viewport as *const () as usize,
            &ORIG_SET_VIEWPORT,
            cave_cursor,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_scale_code_at_two_thirds_is_the_titles_own_bytes() {
        assert_eq!(own_scale_code(2.0 / 3.0), [0xc7, 0x81, 0x90, 0, 0, 0, 0xab, 0xaa, 0x2a, 0x3f]);
        assert_eq!(own_scale_code(1.0), [0xc7, 0x81, 0x90, 0, 0, 0, 0x00, 0x00, 0x80, 0x3f]);
    }

    #[test]
    fn the_boot_patch_writes_an_asked_scale_the_loader_left_alone() {
        let stock = own_scale_code(2.0 / 3.0);
        let native = own_scale_code(1.0);
        let cases: [(&str, [u8; 10], Option<f32>, f32, ScaleStep); 6] = [
            ("off on an ultrawide output: the loader skipped it", stock, Some(1.0), 0.5, ScaleStep::Write(1.0)),
            ("render_scale the loader wrote", own_scale_code(0.75), Some(0.75), 1.0, ScaleStep::LoaderSet),
            ("off the loader wrote", native, Some(1.0), 0.5, ScaleStep::LoaderSet),
            ("nothing asked: the menu's own scale", stock, None, 1.0, ScaleStep::Write(1.0)),
            ("nothing asked, already there", native, None, 1.0, ScaleStep::Already(1.0)),
            ("another build", [0u8; 10], Some(1.0), 1.0, ScaleStep::Mismatch),
        ];
        for (case, cur, asked, desired, want) in cases {
            assert_eq!(own_scale_step(&cur, asked, desired), want, "{case}");
        }
    }

    #[test]
    fn the_builtin_upscaler_takes_its_quality_and_every_other_backend_renders_native() {
        let builtin = UpscalerBackend::BuiltIn as i32;
        assert_eq!(internal_scale(builtin, 2), 2.0 / 3.0);
        assert_eq!(internal_scale(builtin, 0), 1.0);
        assert_eq!(internal_scale(builtin, 5), 0.5);
        assert_eq!(internal_scale(UpscalerBackend::Native as i32, 2), 1.0);
        assert_eq!(internal_scale(UpscalerBackend::Fsr4 as i32, 4), 1.0);
    }

    #[test]
    fn only_the_built_in_upscalers_booted_output_reaches_the_discard_table() {
        let boot = |upscaler: UpscalerBackend, sized: bool, (rx, ry): (u32, u32)| {
            Some(super::super::BootAppliedState {
                upscaler: upscaler as i32,
                fsr_missing: false,
                quality: 2,
                aspect: 0,
                res_preset: 0,
                rx,
                ry,
                sized,
                aspect_override: None,
                use_vi_ultrawide: false,
                hud_scale: 1.0,
                native_pool: true,
            })
        };
        let (uhd, qhd, wide) = ((3840, 2160), (2560, 1440), (5120, 1440));
        let title = UpscalerBackend::BuiltIn;
        let cases = [
            ("no boot state", None, uhd, false),
            ("4K", boot(title, true, uhd), uhd, true),
            ("1440p", boot(title, true, qhd), qhd, true),
            ("1440p, the title's 4K UI", boot(title, true, qhd), uhd, false),
            ("ultrawide, the title's 4K UI", boot(title, true, wide), uhd, false),
            ("the title's modes run at 4K", boot(title, false, qhd), uhd, true),
            ("the title's modes, another size", boot(title, false, qhd), qhd, false),
            ("FSR 4 booted", boot(UpscalerBackend::Fsr4, true, uhd), uhd, false),
            ("FSR 3 booted", boot(UpscalerBackend::Fsr3, true, uhd), uhd, false),
            ("off booted", boot(UpscalerBackend::Native, true, uhd), uhd, false),
        ];
        for (case, state, output, want) in cases {
            assert_eq!(upscales_to(state, output), want, "{case}");
        }
    }

    #[test]
    fn only_qualities_below_the_titles_two_thirds_change_its_largest_scale() {
        let builtin = UpscalerBackend::BuiltIn as i32;
        // Native, Ultra Quality and Quality (the title's own 2/3) keep the stock `max`.
        for quality in [0, 1, 2] {
            assert!(!needs_largest_scale_copy(internal_scale(builtin, quality)), "quality {quality}");
        }
        // Balanced, Performance and Ultra Performance render below 2/3: the largest scale must follow.
        for quality in [3, 4, 5] {
            assert!(needs_largest_scale_copy(internal_scale(builtin, quality)), "quality {quality}");
        }
        assert!(!needs_largest_scale_copy(internal_scale(UpscalerBackend::Native as i32, 4)));
    }

    #[test]
    fn two_answers_asked_for_in_turn_are_each_new_once() {
        let logged = LoggedOnce::new();
        let (uhd, qhd) = (0x0f00_0870_0f00_0870_u64, 0x0a00_05a0_0a00_05a0_u64);
        let asked = [uhd, qhd, uhd, qhd, uhd, qhd];
        let new: Vec<bool> = asked.into_iter().map(|sig| logged.first_time(sig)).collect();
        assert_eq!(new, [true, true, false, false, false, false]);
    }

    #[test]
    fn zero_and_an_answer_past_the_last_slot_are_never_new() {
        let logged = LoggedOnce::new();
        assert!(!logged.first_time(0), "0 is the free slot's mark, never an answer");
        for sig in 1..=LOGGED_SLOTS as u64 {
            assert!(logged.first_time(sig), "answer {sig} has a slot");
        }
        let ninth = LOGGED_SLOTS as u64 + 1;
        assert!(!logged.first_time(ninth), "no slot is left: it is not logged");
        assert!(!logged.first_time(ninth), "and not on a later call either");
        assert!(!logged.first_time(1), "the answers that have a slot stay known");
    }
}
