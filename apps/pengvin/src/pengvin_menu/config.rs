#![allow(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use pengvin_loader::frame_rate::Interval;
use pengvin_loader::resolution::Output;
use pengvin_gpu::settings::FrameStart;
use pengvin_probe::Mutex;

use super::shared::{self, Rows};

pub(super) mod draft;

// Window mode, output size, frame rate, VSync, upscaler and quality are config.toml's: see `shared`.
pub const DEFAULT_ASPECT_RATIO: i32 = 0;
pub const DEFAULT_GAMMA: f32 = 15.0;          // 0..=30
pub const DEFAULT_MINIMAP_ZOOM: i32 = 5;

pub const DEFAULT_FOV_SCALE: f32 = 1.0;       // 0.50..=2.00
pub const DEFAULT_HUD_SCALE: f32 = 1.0;       // 0.80..=1.50

pub const DEFAULT_DLSS_PRESET: i32 = 7;       // 0=Auto, 1..6=A..F, 7=J, 8=K, 9=L, 10=M
pub const DEFAULT_SHARPNESS: f32 = 0.5;       // 0.0..=1.0
pub const DEFAULT_FG_MODE: i32 = 0;           // Multiplier: index + 2, up to 6x
pub const DEFAULT_FG_BACKEND: i32 = 0;        // Model: 0=Off, 1=AMD FSR 3 FG, 2=DLSS Lite, 3=DLSS Full
pub const DEFAULT_REFLEX: i32 = 0;            // 0=Off, 1=On, 2=On+Boost

pub const DEFAULT_TAA_MODE: i32 = 2;          // 0=Off, 1=TAA, 2=TAA2
pub const DEFAULT_MOTION_BLUR: bool = true;
pub const DEFAULT_MOTION_BLUR_SCALE: f32 = 1.0; // 0.25..=2.0
pub const DEFAULT_VIEW_DISTANCE: f32 = 1.0;  // 1.0..=3.0; 1.0 is the title's own lodScale
pub const DEFAULT_TEXTURE_DETAIL: i32 = 0;    // 0=Full, 1=1 Level Down, 2=2 Levels Down
pub const DEFAULT_HDR_MODE: i32 = 0;          // 0=Auto, 1=Off, 2=On
pub const DEFAULT_HDR_TONEMAPPER: i32 = 0;    // 0=Title, 1=PsychoV
pub const DEFAULT_HDR_PEAK: f32 = 1000.0;     // 400..=4000 nits
pub const DEFAULT_INPUT_METHOD: i32 = 0;      // 0=Auto, 1=Controller, 2=Mouse & Keyboard
pub const DEFAULT_PROMPT_STYLE: i32 = 0;      // 0=Auto, 1=Xbox, 2=PlayStation, 3=Keyboard
pub const DEFAULT_MOUSE_INVERT_Y: bool = false;

pub const DEFAULT_RED_BG_TINT: bool = true;
pub const DEFAULT_VERBOSE_LOGGING: bool = false;
pub const DEFAULT_SOLID_UNFOCUSED: bool = false;
pub const DEFAULT_STROKE_WIDTH: f32 = 3.0;
pub const DEFAULT_ICON_COLOR: i32 = 0;        // 0=White, 1=Vice Pink, 2=Cyan, 3=Gold
pub const DEFAULT_ICON_SIZE_PRESET: i32 = 1;  // 0=Compact, 1=Standard, 2=Large
pub const DEFAULT_ICON_OPACITY: f32 = 1.0;

static INI_LOCK: Mutex<()> = Mutex::new(());
static LAST_INI_MTIME: Mutex<Option<std::time::SystemTime>> = Mutex::new(None);
static CONFIG_DIRTY: AtomicBool = AtomicBool::new(false);

pub fn mark_dirty() {
    CONFIG_DIRTY.store(true, Ordering::Release);
}

pub fn save_if_dirty() -> bool {
    if CONFIG_DIRTY.swap(false, Ordering::AcqRel) {
        return save_or_retry();
    }
    flush_hud_press()
}

/// [`save`], marked dirty again when it fails: what failed stays queued, and the next save, or the one at exit,
/// tries it again.
pub fn save_or_retry() -> bool {
    let saved = save();
    if !saved {
        mark_dirty();
    }
    saved
}

// The shared settings, seeded from the resolved config by `seed`.
static WINDOW_MODE: AtomicI32 = AtomicI32::new(0);
static ASPECT_RATIO: AtomicI32 = AtomicI32::new(DEFAULT_ASPECT_RATIO);
static OUTPUT_RES: AtomicI32 = AtomicI32::new(0);
/// The frame rate cap the page holds: the slider's, or config.toml's until the slider is moved.
static FRAME_RATE: Mutex<Interval> = Mutex::new(Interval::Ms(10.0));
static VSYNC_ENABLED: AtomicBool = AtomicBool::new(false);
pub const GAMMA: u32 = 1;
pub const TAA: u32 = 2;
pub const BLUR: u32 = 4;
pub const BLUR_SCALE: u32 = 8;
pub const VIEW_DISTANCE: u32 = 16;
static OVERRIDES: AtomicU32 = AtomicU32::new(0);

pub fn overrides() -> u32 {
    OVERRIDES.load(Ordering::Acquire)
}

fn change(field: u32) {
    OVERRIDES.fetch_or(field, Ordering::Release);
    super::engine::mark_engine_dirty(field);
}

static GAMMA_BITS: AtomicU32 = AtomicU32::new(0x4170_0000);

static FOV_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static HUD_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static MINIMAP_ZOOM: AtomicI32 = AtomicI32::new(DEFAULT_MINIMAP_ZOOM);

static UPSCALER_BACKEND: AtomicI32 = AtomicI32::new(6);
static UPSCALER_QUALITY: AtomicI32 = AtomicI32::new(2);
static DLSS_PRESET: AtomicI32 = AtomicI32::new(DEFAULT_DLSS_PRESET);
static SHARPNESS_BITS: AtomicU32 = AtomicU32::new(0x3f00_0000);
static FG_MODE: AtomicI32 = AtomicI32::new(DEFAULT_FG_MODE);
static FG_BACKEND: AtomicI32 = AtomicI32::new(DEFAULT_FG_BACKEND);
static REFLEX_MODE: AtomicI32 = AtomicI32::new(DEFAULT_REFLEX);
static FRAME_START: AtomicI32 = AtomicI32::new(1);
static DEPTH_OF_FIELD: AtomicBool = AtomicBool::new(true);

static TAA_MODE: AtomicI32 = AtomicI32::new(DEFAULT_TAA_MODE);
static MOTION_BLUR: AtomicBool = AtomicBool::new(DEFAULT_MOTION_BLUR);
static MOTION_BLUR_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static VIEW_DISTANCE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static VIEW_DISTANCE_PICKED: AtomicBool = AtomicBool::new(false);
static TEXTURE_DETAIL: AtomicI32 = AtomicI32::new(DEFAULT_TEXTURE_DETAIL);
static HDR_MODE: AtomicI32 = AtomicI32::new(DEFAULT_HDR_MODE);
static HDR_TONEMAPPER: AtomicI32 = AtomicI32::new(DEFAULT_HDR_TONEMAPPER);
static HDR_PEAK_BITS: AtomicU32 = AtomicU32::new(0x447a_0000);
static INPUT_METHOD: AtomicI32 = AtomicI32::new(DEFAULT_INPUT_METHOD);
static PROMPT_STYLE: AtomicI32 = AtomicI32::new(DEFAULT_PROMPT_STYLE);
static MOUSE_INVERT_Y: AtomicBool = AtomicBool::new(DEFAULT_MOUSE_INVERT_Y);

static RED_BG_TINT: AtomicBool = AtomicBool::new(DEFAULT_RED_BG_TINT);
static VERBOSE_LOGGING: AtomicBool = AtomicBool::new(DEFAULT_VERBOSE_LOGGING);
static SOLID_UNFOCUSED: AtomicBool = AtomicBool::new(DEFAULT_SOLID_UNFOCUSED);
static STROKE_WIDTH_BITS: AtomicU32 = AtomicU32::new(0x4040_0000);
static ICON_COLOR: AtomicI32 = AtomicI32::new(DEFAULT_ICON_COLOR);
static ICON_SIZE_PRESET: AtomicI32 = AtomicI32::new(DEFAULT_ICON_SIZE_PRESET);
static ICON_OPACITY_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);

pub const INI: &str = "pengvin-menu.ini";

pub fn ini_path() -> PathBuf {
    super::data_dir().join(INI)
}

pub(super) fn entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|raw| {
        let line = raw
            .split('#').next().unwrap_or("")
            .split("//").next().unwrap_or("")
            .split(';').next().unwrap_or("")
            .trim();
        let (k, v) = line.split_once('=')?;
        Some((k.trim(), v.trim()))
    })
}

// Frame rate and VSync picked in the menu this run. Until one is, the title runs at the config's, as it booted.
static PICKED_FRAME_RATE: AtomicBool = AtomicBool::new(false);
static PICKED_VSYNC: AtomicBool = AtomicBool::new(false);

pub fn picked_frame_rate() -> bool { PICKED_FRAME_RATE.load(Ordering::Acquire) }
pub fn picked_vsync() -> bool { PICKED_VSYNC.load(Ordering::Acquire) }

#[derive(Debug, Clone, Copy, PartialEq)]
struct Applied {
    window: i32,
    interval: Interval,
    vsync: bool,
}

static BOOT_APPLIED: OnceLock<Applied> = OnceLock::new();

/// What runs once the page's picks are applied: a picked "title timing", an unpicked key or the boot cap's own row
/// (a written 16.667 is 1000/60) keeps the boot pacing.
fn applied(boot: Applied, window: i32, interval: Option<Interval>, vsync: Option<bool>) -> Applied {
    Applied {
        window,
        interval: match interval {
            Some(Interval::Ms(ms)) if !shared::same_interval(Interval::Ms(ms), boot.interval) => Interval::Ms(ms),
            _ => boot.interval,
        },
        vsync: vsync.unwrap_or(boot.vsync),
    }
}

fn different_upscaler(backend: i32, quality: i32) -> bool {
    let display = &crate::settings::get().display;
    pengvin_hle::modules::fidelityfx::switching()
        && (backend != shared::backend_of(display.selected_upscaler()) as i32
            || quality != shared::quality_index(display.upscaler_quality))
}

fn different_pacing(window: i32, interval: Interval, vsync: bool, start: i32) -> bool {
    BOOT_APPLIED.get().is_some_and(|&boot| {
        let initial = shared::frame_start_index(crate::settings::get().display.frame_start).min(frame_start_last());
        start != initial || applied(boot, window, Some(interval), Some(vsync)) != boot
    })
}

pub fn display_changed() -> bool {
    different_upscaler(upscaler_backend(), upscaler_quality())
        || different_pacing(window_mode(), frame_rate_interval(), vsync_enabled(), frame_start())
}

/// Changes to the shared settings not yet written to config.toml: a value, or None to remove the key.
struct Pending {
    changes: BTreeMap<&'static str, Option<toml::Value>>,
    hud_press: bool,
}

static PENDING: Mutex<Pending> = Mutex::new(Pending { changes: BTreeMap::new(), hud_press: false });

struct Labelled<T> {
    rows: Rows<T>,
    /// Each row's label as the stepper shows it: `label   N`, NUL-ended.
    labels: Vec<&'static [u8]>,
}

impl<T> Labelled<T> {
    fn new(rows: Rows<T>) -> Self {
        let labels = rows
            .labels
            .iter()
            .enumerate()
            .map(|(at, label)| &*Box::leak(format!("{label}   {}\0", at + 1).into_bytes().into_boxed_slice()))
            .collect();
        Self { rows, labels }
    }
}

static OUTPUT_ROWS: OnceLock<Labelled<Option<Output>>> = OnceLock::new();

fn output_rows() -> &'static Labelled<Option<Output>> {
    OUTPUT_ROWS.get_or_init(|| Labelled::new(shared::output_rows(&[crate::settings::get().display.output, inherited().output])))
}

static SEEDED: std::sync::Once = std::sync::Once::new();

/// The shared settings as the run resolved them, once.
fn seed() {
    SEEDED.call_once(|| {
        let display = &crate::settings::get().display;
        WINDOW_MODE.store(i32::from(!display.fullscreen), Ordering::SeqCst);
        OUTPUT_RES.store(shared::output_index(&output_rows().rows, display.output) as i32, Ordering::SeqCst);
        store_frame_rate(display.frame_interval);
        VSYNC_ENABLED.store(display.vsync, Ordering::SeqCst);
        UPSCALER_BACKEND.store(shared::backend_of(display.selected_upscaler()) as i32, Ordering::SeqCst);
        UPSCALER_QUALITY.store(shared::quality_index(display.upscaler_quality), Ordering::SeqCst);
        seed_generation(display);
        HDR_MODE.store(shared::hdr_mode_of(display.hdr), Ordering::SeqCst);
        FRAME_START.store(shared::frame_start_index(display.frame_start), Ordering::SeqCst);
        crate::vignette::set(display.vignette);
        DEPTH_OF_FIELD.store(display.depth_of_field, Ordering::SeqCst);
        let boot = Applied {
            window: window_mode(),
            interval: display.frame_interval,
            vsync: display.vsync,
        };
        let _ = BOOT_APPLIED.set(boot);
    });
}

/// Whether a `--set` gave `key` for this run: it wins over config.toml on the next launch too.
pub fn pinned(key: &str) -> bool {
    crate::settings::written().is_some_and(|written| written.pinned.iter().any(|pinned| pinned == key))
}

/// Writes `value` (None removes the key) to config.toml when the menu next saves.
fn queue<T: serde::Serialize>(key: &'static str, value: Option<T>) {
    queue_change(key, value, false);
}

fn queue_change<T: serde::Serialize>(key: &'static str, value: Option<T>, hud_press: bool) {
    let value = value.and_then(|value| pengvin_core::config::shown(&value));
    if pinned(key) {
        super::log(&format!("config: {key} is saved to config.toml, but this run's --set gives it and wins on the next launch too"));
    }
    if let Ok(mut pending) = PENDING.lock() {
        pending.changes.insert(key, value);
        if key == shared::PERF_HUD {
            pending.hud_press = hud_press;
        }
    }
}

/// The shared settings the next launch gets once the menu removes a key: the file's top part when the run reads a
/// profile (only the profile's part loses the key), the config's defaults otherwise.
/// Read once, when the rows are built: the rows and every reset then agree on it, even if the file changes
/// during the run.
fn inherited() -> crate::settings::Display {
    inherited_settings().display.clone()
}

fn inherited_settings() -> &'static crate::settings::Settings {
    static INHERITED: OnceLock<crate::settings::Settings> = OnceLock::new();
    INHERITED.get_or_init(|| inherited_from(crate::settings::written()))
}

fn inherited_from(written: Option<&crate::settings::Written>) -> crate::settings::Settings {
    written
        .filter(|written| written.profile.is_some())
        .and_then(|written| crate::settings::resolve(Some(&written.file), None, &[]).ok())
        .map_or_else(crate::settings::Settings::default, |top| top.settings)
}

pub fn window_mode() -> i32 {
    pengvin_win32::window::fullscreen().map_or_else(|| WINDOW_MODE.load(Ordering::Relaxed).clamp(0, 1), |on| i32::from(!on))
}
pub fn set_window_mode(v: i32) {
    let c = v.clamp(0, 1);
    WINDOW_MODE.store(c, Ordering::SeqCst);
    queue(shared::FULLSCREEN, Some(c != super::display::MODE_WINDOWED));
    super::display::apply_live(c);
}

pub const ASPECTS: &[(&str, Option<f32>)] = &[
    ("Auto", None),
    ("16:9", Some(16.0 / 9.0)),
    ("16:10", Some(16.0 / 10.0)),
    ("21:9", Some(21.0 / 9.0)),
    ("32:9", Some(32.0 / 9.0)),
    ("4:3", Some(4.0 / 3.0)),
    ("3:2", Some(3.0 / 2.0)),
];
pub const LAST_ASPECT: i32 = ASPECTS.len() as i32 - 1;

pub fn aspect_ratio() -> i32 { ASPECT_RATIO.load(Ordering::Relaxed) }
pub fn set_aspect_ratio(v: i32) {
    ASPECT_RATIO.store(v.clamp(0, LAST_ASPECT), Ordering::SeqCst);
}
pub fn aspect_ratio_name(v: i32) -> &'static str {
    match ASPECTS.get(v as usize) {
        Some(&(name, Some(_))) => name,
        _ => "Auto (Monitor)",
    }
}
pub fn aspect_ratio_value(v: i32) -> Option<f32> {
    ASPECTS.get(v as usize)?.1
}

pub fn output_res_preset() -> i32 { OUTPUT_RES.load(Ordering::Relaxed).clamp(0, output_res_last()) }
pub fn output_res_last() -> i32 { output_rows().rows.last() }
pub fn output_res_name(v: i32) -> &'static str { output_rows().rows.labels.get(v as usize).map_or("", String::as_str) }
pub fn output_res_label(v: i32) -> Option<&'static [u8]> { output_rows().labels.get(usize::try_from(v).ok()?).copied() }
/// The output size of row `v`: None is the title's own choice.
pub fn output_res_value(v: i32) -> Option<Output> { output_rows().rows.value(v) }
pub fn set_output_res_preset(v: i32) {
    let c = v.clamp(0, output_res_last());
    OUTPUT_RES.store(c, Ordering::SeqCst);
    queue(shared::OUTPUT, output_res_value(c));
}

fn store_frame_rate(interval: Interval) {
    if let Ok(mut held) = FRAME_RATE.lock() {
        *held = interval;
    }
}

pub fn frame_rate_interval() -> Interval { FRAME_RATE.lock().map_or(Interval::Ms(0.0), |held| *held) }
pub fn frame_rate_name() -> String { shared::rate_name(frame_rate_interval()) }
fn set_frame_rate_interval(picked: Interval) {
    store_frame_rate(picked);
    PICKED_FRAME_RATE.store(true, Ordering::Release);
    let written = match picked {
        Interval::Ms(ms) => Interval::Ms(shared::written_ms(ms)),
        title => title,
    };
    queue(shared::FRAME_INTERVAL, Some(written));
}

pub fn vsync_enabled() -> bool { VSYNC_ENABLED.load(Ordering::Relaxed) }
pub fn set_vsync_enabled(v: bool) {
    VSYNC_ENABLED.store(v, Ordering::SeqCst);
    PICKED_VSYNC.store(true, Ordering::Release);
    queue(shared::VSYNC, Some(v));
}

pub fn frame_generation() -> bool { pengvin_gpu::frame_generation_running() }

pub fn gamma() -> f32 { f32::from_bits(GAMMA_BITS.load(Ordering::Relaxed)).clamp(0.0, 30.0) }
pub fn set_gamma(v: f32) {
    GAMMA_BITS.store(v.round().clamp(0.0, 30.0).to_bits(), Ordering::SeqCst);
    change(GAMMA);
}

pub fn fov_scale() -> f32 { f32::from_bits(FOV_SCALE_BITS.load(Ordering::Relaxed)).clamp(0.5, 2.0) }
pub fn set_fov_scale(v: f32) {
    let snapped = ((v * 20.0).round() / 20.0).clamp(0.5, 2.0);
    FOV_SCALE_BITS.store(snapped.to_bits(), Ordering::SeqCst);
    super::ultrawide::apply_fov_scale(snapped);
}

pub fn hud_scale() -> f32 { f32::from_bits(HUD_SCALE_BITS.load(Ordering::Relaxed)).clamp(0.8, 1.5) }
pub fn set_hud_scale(v: f32) {
    let snapped = ((v * 20.0).round() / 20.0).clamp(0.8, 1.5);
    HUD_SCALE_BITS.store(snapped.to_bits(), Ordering::SeqCst);
    if !super::boot_state().is_some_and(|st| st.use_vi_ultrawide) {
        super::ultrawide::apply_hud_scale(snapped);
    }
}

pub fn minimap_zoom() -> i32 { MINIMAP_ZOOM.load(Ordering::Relaxed) }
pub fn set_minimap_zoom(level: i32) { MINIMAP_ZOOM.store(level.clamp(1, 10), Ordering::Relaxed); }

pub fn upscaler_backend() -> i32 { UPSCALER_BACKEND.load(Ordering::Relaxed).clamp(0, 6) }
pub fn set_upscaler_backend(v: i32) {
    let c = v.clamp(0, 6);
    let b = super::gpu_caps::UpscalerBackend::from_i32(c);
    if !super::gpu_caps::backend_verdict(b).supported {
        super::log(&format!(
            "config: ignoring unsupported upscaler backend {} ({})",
            b.name(),
            super::gpu_caps::backend_verdict(b).reason
        ));
        return;
    }
    UPSCALER_BACKEND.store(c, Ordering::SeqCst);
    if let Some(upscaler) = shared::upscaler_of(b) {
        queue(shared::UPSCALER, Some(upscaler));
        queue(shared::DLSS, Some("off"));
        if !supports_generation(c) {
            set_frame_gen_backend(0);
        }
    }
}

fn quality_limit(backend: i32) -> i32 {
    if backend == super::gpu_caps::UpscalerBackend::BuiltIn as i32 { 4 } else { 5 }
}

pub fn upscaler_quality() -> i32 { UPSCALER_QUALITY.load(Ordering::Relaxed).clamp(0, quality_limit(upscaler_backend())) }
pub fn set_upscaler_quality(v: i32) {
    let c = v.clamp(0, quality_limit(upscaler_backend()));
    UPSCALER_QUALITY.store(c, Ordering::SeqCst);
    queue(shared::UPSCALER_QUALITY, Some(shared::quality_of(c)));
}
/// Clamped `<= 1.0` so the game never renders above output resolution.
pub fn upscaler_quality_scale(v: i32) -> f32 {
    match v {
        0 => 1.0,
        1 => 1.0 / 1.3,
        2 => 2.0 / 3.0,
        3 => 1.0 / 1.7,
        4 => 0.5,
        _ => 1.0 / 3.0,
    }
}
pub fn upscaler_quality_name(v: i32) -> &'static str {
    quality_name(upscaler_backend(), v)
}

pub fn quality_name(backend: i32, v: i32) -> &'static str {
    let upscaler = shared::upscaler_of(super::gpu_caps::UpscalerBackend::from_i32(backend));
    shared::quality_of(v).label(upscaler.unwrap_or(pengvin_loader::resolution::Upscaler::Off))
}

pub fn dlss_preset() -> i32 { DLSS_PRESET.load(Ordering::Relaxed).clamp(0, 10) }
pub fn set_dlss_preset(v: i32) {
    DLSS_PRESET.store(v.clamp(0, 10), Ordering::SeqCst);
}
pub fn dlss_preset_name(v: i32) -> &'static str {
    match v {
        0 => "Auto",
        1 => "Preset A",
        2 => "Preset B",
        3 => "Preset C",
        4 => "Preset D",
        5 => "Preset E",
        6 => "Preset F",
        7 => "Preset J (DLSS 4)",
        8 => "Preset K (DLSS 4)",
        9 => "Preset L (DLSS 4.5)",
        _ => "Preset M (DLSS 4.5)",
    }
}

pub fn upscaler_sharpness() -> f32 { f32::from_bits(SHARPNESS_BITS.load(Ordering::Relaxed)).clamp(0.0, 1.0) }
pub fn set_upscaler_sharpness(v: f32) {
    let snapped = ((v * 20.0).round() / 20.0).clamp(0.0, 1.0);
    SHARPNESS_BITS.store(snapped.to_bits(), Ordering::SeqCst);
}

fn generation_backend(mode: pengvin_gpu::vk::dlssg::Mode, amd: bool) -> i32 {
    use pengvin_gpu::vk::dlssg::Mode;
    match mode {
        Mode::Off => shared::fg_backend_of(amd),
        Mode::Lite => 2,
        Mode::Full => 3,
        Mode::Xefg => 4,
    }
}

fn seed_generation(display: &crate::settings::Display) {
    let backend = if display.xefg { 4 } else { generation_backend(display.dlss_frame_generation, display.frame_generation) };
    FG_BACKEND.store(backend, Ordering::SeqCst);
    FG_MODE.store(display.dlss_frame_generation_frames.get() as i32 - 2, Ordering::SeqCst);
}

pub fn generation_note(selected: i32, multiplier: i32) -> Option<String> {
    let (backend, shown) = match pengvin_gpu::vk::dlssg::current() {
        Some((mode, shown)) => (generation_backend(mode, false), shown),
        None if frame_generation() => (1, 2),
        None => (0, 0),
    };
    if backend == selected && (backend < 2 || shown == multiplier as usize + 2) {
        return None;
    }
    let name = frame_gen_backend_name(backend);
    let current = if backend == 0 { name.to_owned() } else { format!("{name} {shown}x") };
    Some(format!("Current: {current}."))
}

fn apply_generation() {
    use pengvin_gpu::vk::dlssg::{self, Mode, Shown};
    let backend = frame_gen_backend();
    let mode = match backend {
        2 => Mode::Lite,
        3 => Mode::Full,
        4 => Mode::Xefg,
        _ => Mode::Off,
    };
    if let Ok(shown) = Shown::new(frame_gen_mode() as u32 + 2) {
        dlssg::switch(mode, shown, backend == 1);
    }
}

fn selected_multiplier() -> i32 { FG_MODE.load(Ordering::Relaxed).clamp(0, 4) }
pub fn frame_gen_mode() -> i32 {
    if !matches!(frame_gen_backend(), 2 | 3) { 0 } else { selected_multiplier() }
}
pub fn set_frame_gen_mode(v: i32) {
    if !matches!(frame_gen_backend(), 2 | 3) { return; }
    let index = v.clamp(0, 4);
    FG_MODE.store(index, Ordering::SeqCst);
    queue(shared::MULTIPLIER, Some(index + 2));
}
pub fn frame_gen_mode_name(v: i32) -> &'static str {
    match v { 1 => "3x", 2 => "4x", 3 => "5x", 4 => "6x", _ => "2x" }
}

pub fn frame_gen_backend() -> i32 { FG_BACKEND.load(Ordering::Relaxed).clamp(0, 4) }
fn supports_generation(backend: i32) -> bool {
    use super::gpu_caps::UpscalerBackend;
    !matches!(UpscalerBackend::from_i32(backend), UpscalerBackend::Native | UpscalerBackend::BuiltIn)
}

pub fn set_frame_gen_backend(v: i32) {
    let v = if supports_generation(upscaler_backend()) { v.clamp(0, 4) } else { 0 };
    FG_BACKEND.store(v, Ordering::SeqCst);
    queue(shared::FRAME_GENERATION, Some(shared::frame_generation_of(v).unwrap_or(false)));
    queue(shared::XEFG, Some(v == 4));
    queue(shared::DLSS_GENERATION, Some(match v {2 => "lite", 3 => "full", _ => "off"}));
}
pub fn frame_gen_backend_name(v: i32) -> &'static str {
    match v { 1 => "FSR", 2 => "DLSS Lite", 3 => "DLSS Full", 4 => "XeFG", _ => "Off" }
}

pub fn reflex_mode() -> i32 { REFLEX_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_reflex_mode(v: i32) { REFLEX_MODE.store(v.clamp(0, 2), Ordering::SeqCst); }
pub fn reflex_mode_name(v: i32) -> &'static str {
    match v { 0 => "Off", 2 => "On + Boost", _ => "On" }
}

/// The Low Latency row, `display.frame_start`: Off, Present-Timed or AMD Anti-Lag 2.
pub fn frame_start() -> i32 { FRAME_START.load(Ordering::Relaxed).clamp(0, frame_start_last()) }
/// The row's last choice: AMD Anti-Lag 2 only on a card that offers it.
pub fn frame_start_last() -> i32 { shared::frame_start_last(pengvin_gpu::anti_lag_offered()) }
/// Saved to config.toml and applied from the title's next frame on.
pub fn set_frame_start(v: i32) {
    let c = v.clamp(0, frame_start_last());
    FRAME_START.store(c, Ordering::SeqCst);
    let start = shared::frame_start_of(c);
    queue(shared::FRAME_START, Some(start));
    pengvin_gpu::pacing::set_live_frame_start(start);
}
pub fn frame_start_name(v: i32) -> &'static str {
    match shared::frame_start_of(v) {
        FrameStart::Off => "Off",
        FrameStart::PresentTimed => "Present-Timed",
        FrameStart::AntiLag => "AMD Anti-Lag 2",
    }
}

pub fn perf_hud() -> i32 { shared::perf_hud_index(pengvin_core::hud::level()) }
pub fn set_perf_hud(v: i32) {
    let level = shared::perf_hud_of(v);
    // A benchmark flight holds the HUD at Ultra and puts the player's level back after; a pick then isn't saved.
    if pengvin_core::hud::set(level) {
        queue(shared::PERF_HUD, Some(level));
    }
}
pub fn perf_hud_name(v: i32) -> &'static str {
    use pengvin_core::config::Setting;
    let pengvin_core::config::Shape::Choice { options, .. } = pengvin_core::hud::Level::shape() else { return "" };
    options.get(usize::try_from(v).unwrap_or(0)).map_or("", |choice| choice.label)
}
/// F3 stepped the HUD to `level`: saved to config.toml about a second after the last press, off the input thread.
pub fn perf_hud_pressed(level: pengvin_core::hud::Level) {
    queue_change(shared::PERF_HUD, Some(level), true);
    save_soon();
}

pub(crate) fn flush_hud_press() -> bool {
    let Ok(mut pending) = PENDING.lock() else { return false };
    if !pending.hud_press {
        return false;
    }
    let key = shared::PERF_HUD;
    let Some(level) = pending.changes.get(key) else { return false };
    let Some(run) = crate::settings::written() else { return false };
    if let Err(error) = crate::settings::try_write(&run.file, run.profile.as_deref(), key, level.as_ref()) {
        super::log(&format!("config: could not save {key}: {error}"));
        return false;
    }
    pending.changes.remove(key);
    pending.hud_press = false;
    true
}

fn save_soon() {
    static ASK: OnceLock<Option<std::sync::mpsc::Sender<()>>> = OnceLock::new();
    let ask = ASK.get_or_init(|| {
        let (ask, asked) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("pengvin-hud-save".into())
            .spawn(move || {
                while asked.recv().is_ok() {
                    while asked.recv_timeout(std::time::Duration::from_secs(1)).is_ok() {}
                    flush_hud_press();
                }
            })
            .inspect_err(|error| super::log(&format!("config: no thread to save the HUD level: {error}")))
            .ok()
            .map(|_| ask)
    });
    if let Some(ask) = ask {
        let _ = ask.send(());
    }
}

fn set_look(change: impl FnOnce(&mut pengvin_gpu::hud::Look)) -> pengvin_gpu::hud::Look {
    let mut look = pengvin_gpu::hud::look();
    change(&mut look);
    pengvin_gpu::hud::set_look(look);
    pengvin_gpu::hud::look()
}

pub fn perf_hud_corner() -> i32 { shared::perf_hud_corner_index(pengvin_gpu::hud::look().corner) }
pub fn set_perf_hud_corner(v: i32) {
    let corner = shared::perf_hud_corner_of(v);
    set_look(|look| look.corner = corner);
    queue(shared::PERF_HUD_CORNER, Some(corner));
}
pub fn perf_hud_corner_name(v: i32) -> &'static str {
    use pengvin_core::config::Setting;
    let pengvin_core::config::Shape::Choice { options, .. } = pengvin_core::hud::Corner::shape() else { return "" };
    options.get(usize::try_from(v).unwrap_or(0)).map_or("", |choice| choice.label)
}

pub fn perf_hud_scale() -> f32 { pengvin_gpu::hud::look().scale }
pub fn set_perf_hud_scale(v: f32) {
    let look = set_look(|look| look.scale = v);
    queue(shared::PERF_HUD_SCALE, Some(to_step(look.scale)));
}

/// What the overlay is drawn at: config.toml's opacity, or the level's own without one.
pub fn perf_hud_alpha() -> f32 {
    pengvin_gpu::hud::drawn_alpha(pengvin_gpu::hud::look().alpha, pengvin_core::hud::level())
}
pub fn set_perf_hud_alpha(v: f32) {
    let look = set_look(|look| look.alpha = Some(v));
    queue(shared::PERF_HUD_ALPHA, look.alpha.map(to_step));
}

pub fn perf_hud_background() -> f32 { pengvin_gpu::hud::look().background }
pub fn set_perf_hud_background(v: f32) {
    let look = set_look(|look| look.background = v);
    queue(shared::PERF_HUD_BACKGROUND, Some(to_step(look.background)));
}

/// A slider value as config.toml shows it: 0.6, not the f32's 0.6000000238418579. Every slider steps by 0.05 or 0.1.
fn to_step(v: f32) -> f64 { (f64::from(v) * 100.0).round() / 100.0 }

pub fn vignette() -> bool { crate::vignette::enabled() }
pub fn set_vignette(v: bool) {
    crate::vignette::set(v);
    queue(shared::VIGNETTE, Some(v));
}

pub fn heat_haze() -> bool { crate::heat_haze::enabled() }
pub fn set_heat_haze(v: bool) {
    crate::heat_haze::set(v);
    queue(shared::HEAT_HAZE, Some(v));
}

pub fn depth_of_field() -> bool { DEPTH_OF_FIELD.load(Ordering::Relaxed) }
pub fn set_depth_of_field(v: bool) {
    DEPTH_OF_FIELD.store(v, Ordering::SeqCst);
    queue(shared::DEPTH_OF_FIELD, Some(v));
}

pub fn adaptive_triggers() -> bool { pengvin_loader::pad_effects::adaptive_triggers() }
pub fn set_adaptive_triggers(v: bool) {
    pengvin_loader::pad_effects::set_adaptive_triggers(v);
    queue(shared::ADAPTIVE_TRIGGERS, Some(v));
}

pub fn taa_mode() -> i32 { TAA_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_taa_mode(v: i32) {
    TAA_MODE.store(v.clamp(0, 2), Ordering::SeqCst);
    change(TAA);
}
pub fn taa_mode_name(v: i32) -> &'static str {
    match v { 0 => "Off", 1 => "TAA", _ => "TAA 2" }
}

pub fn motion_blur() -> bool { MOTION_BLUR.load(Ordering::Relaxed) }
pub fn set_motion_blur(v: bool) {
    MOTION_BLUR.store(v, Ordering::SeqCst);
    change(BLUR);
}

/// The title's `lodScale`: how far out objects keep their detailed models. The title allows 1.0 at most; PengVIn
/// writes the launch value into its settings from the streaming tick (`mips::lod_scale`), and a change
/// through `SettingsManager::set`. A lower value shows at once; a higher one only from the next launch (blur9).
pub fn view_distance() -> f32 { f32::from_bits(VIEW_DISTANCE_BITS.load(Ordering::Relaxed)).clamp(1.0, 3.0) }
fn snap_distance(v: f32) -> f32 {
    (v.clamp(1.0, 3.0) * 4.0).round() / 4.0
}

pub fn set_view_distance(v: f32) {
    if !v.is_finite() { return; }
    let bits = snap_distance(v).to_bits();
    if VIEW_DISTANCE_BITS.swap(bits, Ordering::SeqCst) == bits { return; }
    VIEW_DISTANCE_PICKED.store(true, Ordering::SeqCst);
    change(VIEW_DISTANCE);
}

/// Whether View Distance was changed in the menu this run: from then on `SettingsManager::set` carries it, and the
/// streaming tick no longer writes the launch value.
pub fn picked_view_distance() -> bool { VIEW_DISTANCE_PICKED.load(Ordering::Relaxed) }

pub fn motion_blur_scale() -> f32 { f32::from_bits(MOTION_BLUR_SCALE_BITS.load(Ordering::Relaxed)).clamp(0.25, 2.0) }
pub fn set_motion_blur_scale(v: f32) {
    let snapped = ((v * 4.0).round() / 4.0).clamp(0.25, 2.0);
    MOTION_BLUR_SCALE_BITS.store(snapped.to_bits(), Ordering::SeqCst);
    change(BLUR_SCALE);
}

pub fn texture_detail() -> i32 { TEXTURE_DETAIL.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_texture_detail(v: i32) { TEXTURE_DETAIL.store(v.clamp(0, 2), Ordering::SeqCst); }

pub fn hdr_mode() -> i32 { HDR_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_hdr_mode(v: i32) {
    let v = v.clamp(0, 2);
    HDR_MODE.store(v, Ordering::SeqCst);
    queue(shared::HDR, shared::hdr_of(v));
}

pub fn hdr_tonemapper() -> i32 { HDR_TONEMAPPER.load(Ordering::Relaxed).clamp(0, 1) }
pub fn set_hdr_tonemapper(v: i32) { HDR_TONEMAPPER.store(v.clamp(0, 1), Ordering::SeqCst); }

pub fn hdr_peak_nits() -> f32 { f32::from_bits(HDR_PEAK_BITS.load(Ordering::Relaxed)).clamp(400.0, 4000.0) }
pub fn set_hdr_peak_nits(v: f32) {
    let snapped = ((v / 100.0).round() * 100.0).clamp(400.0, 4000.0);
    HDR_PEAK_BITS.store(snapped.to_bits(), Ordering::SeqCst);
}

pub fn input_method() -> i32 { INPUT_METHOD.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_input_method(v: i32) { INPUT_METHOD.store(v.clamp(0, 2), Ordering::SeqCst); }

pub fn prompt_style() -> i32 { PROMPT_STYLE.load(Ordering::Relaxed).clamp(0, 3) }
pub fn set_prompt_style(v: i32) { PROMPT_STYLE.store(v.clamp(0, 3), Ordering::SeqCst); }

pub fn mouse_invert_y() -> bool { MOUSE_INVERT_Y.load(Ordering::Relaxed) }
pub fn set_mouse_invert_y(v: bool) { MOUSE_INVERT_Y.store(v, Ordering::SeqCst); }

pub fn red_background_tint() -> bool { true }
pub fn set_red_background_tint(v: bool) {
    RED_BG_TINT.store(v, Ordering::SeqCst);
    super::theme::sync_background_tint(super::page::is_active());
}

pub fn verbose_logging() -> bool { VERBOSE_LOGGING.load(Ordering::Relaxed) }
pub fn set_verbose_logging(v: bool) { VERBOSE_LOGGING.store(v, Ordering::SeqCst); }

pub fn solid_unfocused_icon() -> bool { SOLID_UNFOCUSED.load(Ordering::Relaxed) }
pub fn set_solid_unfocused_icon(v: bool) {
    SOLID_UNFOCUSED.store(v, Ordering::SeqCst);
    super::icon::mark_style_dirty();
}

pub fn icon_stroke_width() -> f32 { f32::from_bits(STROKE_WIDTH_BITS.load(Ordering::Relaxed)).clamp(1.0, 6.0) }
pub fn set_icon_stroke_width(v: f32) {
    let clamped = (v * 2.0).round() / 2.0;
    STROKE_WIDTH_BITS.store(clamped.clamp(1.0, 6.0).to_bits(), Ordering::SeqCst);
    super::icon::mark_style_dirty();
}

pub fn icon_color() -> i32 { ICON_COLOR.load(Ordering::Relaxed).clamp(0, 3) }
pub fn set_icon_color(v: i32) {
    ICON_COLOR.store(v.clamp(0, 3), Ordering::SeqCst);
    super::icon::mark_style_dirty();
}
pub fn icon_color_name(idx: i32) -> &'static str {
    match idx { 1 => "Vice Pink", 2 => "Cyan", 3 => "Gold", _ => "White" }
}
pub fn icon_color_rgb(idx: i32) -> u32 {
    match idx { 1 => 0x00FF_5CA8, 2 => 0x0038_E8FF, 3 => 0x00FF_D15C, _ => 0x00FF_FFFF }
}

pub fn icon_size_preset() -> i32 { ICON_SIZE_PRESET.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_icon_size_preset(v: i32) {
    ICON_SIZE_PRESET.store(v.clamp(0, 2), Ordering::SeqCst);
    super::icon::mark_style_dirty();
}
pub fn icon_size_name(idx: i32) -> &'static str {
    match idx { 0 => "Compact (80%)", 2 => "Large (120%)", _ => "Standard (100%)" }
}
pub fn icon_size_scale(idx: i32) -> f32 {
    match idx { 0 => 0.80, 2 => 1.20, _ => 1.00 }
}

pub fn icon_opacity() -> f32 { f32::from_bits(ICON_OPACITY_BITS.load(Ordering::Relaxed)).clamp(0.2, 1.0) }
pub fn set_icon_opacity(v: f32) {
    let rounded = (v * 10.0).round() / 10.0;
    ICON_OPACITY_BITS.store(rounded.clamp(0.2, 1.0).to_bits(), Ordering::SeqCst);
    super::icon::mark_style_dirty();
}


pub(super) fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// The upscaler `backend` runs as on this GPU: itself when the GPU can run it, FSR 3.1 for FSR 4 where only
/// that runs (FidelityFX falls back the same way), and Off otherwise.
pub fn on_this_gpu(backend: i32) -> i32 {
    fallback(backend, &super::gpu_caps::supported_upscalers())
}

fn fallback(backend: i32, supported: &[super::gpu_caps::UpscalerBackend]) -> i32 {
    use super::gpu_caps::UpscalerBackend;
    let wanted = UpscalerBackend::from_i32(backend);
    if supported.contains(&wanted) {
        backend
    } else if wanted == UpscalerBackend::Fsr4 && supported.contains(&UpscalerBackend::Fsr3) {
        UpscalerBackend::Fsr3 as i32
    } else {
        UpscalerBackend::Native as i32
    }
}

pub fn reconcile_with_gpu_caps() {
    let caps = super::gpu_caps::get();
    UPSCALER_BACKEND.store(on_this_gpu(upscaler_backend()), Ordering::SeqCst);
    if !super::gpu_caps::supported_fg_backends().contains(&frame_gen_backend()) {
        FG_BACKEND.store(0, Ordering::SeqCst);
    }
    if !caps.reflex_verdict.supported {
        REFLEX_MODE.store(0, Ordering::SeqCst);
    }
}

pub fn reload_if_changed_on_disk() {
    let path = ini_path();
    let cur_mtime = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
    let changed = LAST_INI_MTIME
        .lock()
        .map(|prev| cur_mtime.is_some() && *prev != cur_mtime)
        .unwrap_or(false);
    if changed {
        load();
        reconcile_with_gpu_caps();
    }
}

pub fn load() {
    seed();
    let _g = INI_LOCK.lock();
    let path = ini_path();
    let cur_mtime = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
    let Ok(text) = std::fs::read_to_string(&path) else {
        super::log(&format!("config: no {} found, using defaults", path.display()));
        return;
    };
    if let Ok(mut prev) = LAST_INI_MTIME.lock() {
        *prev = cur_mtime;
    }
    let legacy = text.starts_with("// PengVIn native pause-menu options.") && text.contains("log_forwarders = ");
    let mut fields = 0;
    let mut zoom = DEFAULT_MINIMAP_ZOOM;
    for (k, v) in entries(&text) {
        match k {
            "red_background_tint" => if let Some(b) = parse_bool(v) { RED_BG_TINT.store(b, Ordering::SeqCst); },
            "verbose_logging" => if let Some(b) = parse_bool(v) { VERBOSE_LOGGING.store(b, Ordering::SeqCst); },
            "solid_unfocused_icon" => if let Some(b) = parse_bool(v) { SOLID_UNFOCUSED.store(b, Ordering::SeqCst); },
            "icon_stroke_width" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { STROKE_WIDTH_BITS.store(f.clamp(1.0, 6.0).to_bits(), Ordering::SeqCst); },
            "icon_color" => if let Ok(i) = v.parse::<i32>() { ICON_COLOR.store(i.clamp(0, 3), Ordering::SeqCst); },
            "icon_size_preset" => if let Ok(i) = v.parse::<i32>() { ICON_SIZE_PRESET.store(i.clamp(0, 2), Ordering::SeqCst); },
            "icon_opacity" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { ICON_OPACITY_BITS.store(f.clamp(0.2, 1.0).to_bits(), Ordering::SeqCst); },
            "aspect_ratio" => if let Ok(i) = v.parse::<i32>() { set_aspect_ratio(i); },
            "minimap_zoom" => zoom = v.parse().unwrap_or(DEFAULT_MINIMAP_ZOOM),
            "gamma" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { GAMMA_BITS.store(f.clamp(0.0, 30.0).to_bits(), Ordering::SeqCst); fields |= GAMMA; },
            "fov_scale" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { FOV_SCALE_BITS.store(f.clamp(0.5, 2.0).to_bits(), Ordering::SeqCst); },
            "hud_scale" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { HUD_SCALE_BITS.store(f.clamp(0.8, 1.5).to_bits(), Ordering::SeqCst); },
            "dlss_preset" => if let Ok(i) = v.parse::<i32>() { DLSS_PRESET.store(i.clamp(0, 10), Ordering::SeqCst); },
            "upscaler_sharpness" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { SHARPNESS_BITS.store(f.clamp(0.0, 1.0).to_bits(), Ordering::SeqCst); },
            "reflex_mode" => if let Ok(i) = v.parse::<i32>() { REFLEX_MODE.store(i.clamp(0, 2), Ordering::SeqCst); },
            "taa_mode" => if let Ok(i) = v.parse::<i32>() { TAA_MODE.store(i.clamp(0, 2), Ordering::SeqCst); fields |= TAA; },
            "motion_blur" => if let Some(b) = parse_bool(v) { MOTION_BLUR.store(b, Ordering::SeqCst); fields |= BLUR; },
            "motion_blur_scale" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { MOTION_BLUR_SCALE_BITS.store(f.clamp(0.25, 2.0).to_bits(), Ordering::SeqCst); fields |= BLUR_SCALE; },
            "view_distance" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { VIEW_DISTANCE_BITS.store(snap_distance(f).to_bits(), Ordering::SeqCst); },
            "texture_detail" => if let Ok(i) = v.parse::<i32>() { TEXTURE_DETAIL.store(i.clamp(0, 2), Ordering::SeqCst); },
            "hdr_tonemapper" => if let Ok(i) = v.parse::<i32>() { HDR_TONEMAPPER.store(i.clamp(0, 1), Ordering::SeqCst); },
            "hdr_peak_nits" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { HDR_PEAK_BITS.store(f.clamp(400.0, 4000.0).to_bits(), Ordering::SeqCst); },
            "input_method" => if let Ok(i) = v.parse::<i32>() { INPUT_METHOD.store(i.clamp(0, 2), Ordering::SeqCst); },
            "prompt_style" => if let Ok(i) = v.parse::<i32>() { PROMPT_STYLE.store(i.clamp(0, 3), Ordering::SeqCst); },
            "mouse_invert_y" => if let Some(b) = parse_bool(v) { MOUSE_INVERT_Y.store(b, Ordering::SeqCst); },
            _ => {}
        }
    }
    if legacy {
        if gamma() == DEFAULT_GAMMA { fields &= !GAMMA; }
        if taa_mode() == DEFAULT_TAA_MODE { fields &= !TAA; }
        if motion_blur() == DEFAULT_MOTION_BLUR { fields &= !BLUR; }
        if motion_blur_scale() == DEFAULT_MOTION_BLUR_SCALE { fields &= !BLUR_SCALE; }
    }
    OVERRIDES.store(fields, Ordering::Release);
    set_minimap_zoom(zoom);
    super::icon::mark_style_dirty();
    super::log(&format!("config: loaded {} -> {}", path.display(), summary()));
}

/// What the menu saves over an ini that holds `before`.
fn ini_text(before: &str) -> String {
    with_unmoved_lines(format_ini(), before)
}

/// `fresh` with the old display lines `before` still holds, as they were: until a run moves them into
/// config.toml (a move that failed tries again next run), the ini is the only place they are kept.
fn with_unmoved_lines(mut fresh: String, before: &str) -> String {
    let unmoved: Vec<&str> = before.lines().filter(|line| shared::is_old_ini_line(line)).collect();
    if !unmoved.is_empty() {
        if !fresh.ends_with('\n') {
            fresh.push('\n');
        }
        for line in unmoved {
            fresh.push_str(line);
            fresh.push('\n');
        }
    }
    fresh
}

fn format_ini() -> String {
    use std::fmt::Write;
    let mut ini = format!(
        "// PengVIn native pause-menu options. Saved automatically when changed in-game.\n\
         // Missing or invalid entries use their default; unknown entries are ignored.\n\
         // Window mode, output size, frame rate, VSync, the upscaler, frame generation, HDR and Anti-Lag 2 are config.toml's.\n\
         \n\
         // Display & Window\n\
         aspect_ratio = {}\n\
         minimap_zoom = {}\n\
         \n\
         // Ultrawide (VI-Ultrawide)\n\
         fov_scale = {:.2}\n\
         hud_scale = {:.2}\n\
         \n\
         // Upscaling & Frame Gen (CrossScaler)\n\
         dlss_preset = {}\n\
         upscaler_sharpness = {:.2}\n\
         reflex_mode = {}\n\
         \n\
         // Graphics & Controls\n\
         texture_detail = {}\n\
         hdr_tonemapper = {}\n\
         hdr_peak_nits = {:.0}\n\
         input_method = {}\n\
         prompt_style = {}\n\
         mouse_invert_y = {}\n\
         \n\
         // PengVIn UI & Sidebar Vector Icon\n\
         red_background_tint = {}\n\
         verbose_logging = {}\n\
         solid_unfocused_icon = {}\n\
         icon_stroke_width = {:.1}\n\
         icon_color = {}\n\
         icon_size_preset = {}\n\
         icon_opacity = {:.1}\n",
        aspect_ratio(),
        minimap_zoom(),
        fov_scale(),
        hud_scale(),
        dlss_preset(),
        upscaler_sharpness(),
        reflex_mode(),
        texture_detail(),
        hdr_tonemapper(),
        hdr_peak_nits(),
        input_method(),
        prompt_style(),
        u8::from(mouse_invert_y()),
        u8::from(red_background_tint()),
        u8::from(verbose_logging()),
        u8::from(solid_unfocused_icon()),
        icon_stroke_width(),
        icon_color(),
        icon_size_preset(),
        icon_opacity(),
    );
    let fields = overrides();
    if fields & GAMMA != 0 { let _ = writeln!(ini, "gamma = {:.0}", gamma()); }
    if fields & TAA != 0 { let _ = writeln!(ini, "taa_mode = {}", taa_mode()); }
    if fields & BLUR != 0 { let _ = writeln!(ini, "motion_blur = {}", u8::from(motion_blur())); }
    if view_distance() != DEFAULT_VIEW_DISTANCE { let _ = writeln!(ini, "view_distance = {:.2}", view_distance()); }
    if fields & BLUR_SCALE != 0 { let _ = writeln!(ini, "motion_blur_scale = {:.2}", motion_blur_scale()); }
    ini
}

pub fn save() -> bool {
    let ini = save_ini();
    let config = write_back();
    ini && config
}

fn save_ini() -> bool {
    let _g = INI_LOCK.lock();
    let path = ini_path();
    // Read first, so the old display lines it may still hold are kept; one that cannot be read is left alone.
    let before = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            super::log(&format!("config: FAILED to read {} before saving it: {e}", path.display()));
            return false;
        }
    };
    let content = ini_text(&before);
    match std::fs::write(&path, content) {
        Ok(()) => {
            if let Ok(mut prev) = LAST_INI_MTIME.lock() {
                *prev = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
            }
            super::log(&format!("config: saved {} ({})", path.display(), summary()));
            true
        }
        Err(e) => {
            super::log(&format!("config: FAILED to save {}: {e}", path.display()));
            false
        }
    }
}

/// What [`apply_ini_move`] does to a pause-menu ini from before, worked out without writing anything.
pub struct IniMove {
    pub ini: PathBuf,
    text: String,
    /// The profile whose part the keys go to; None for the file's top.
    pub profile: Option<String>,
    /// The keys config.toml gets, with their values.
    pub moved: Vec<(&'static str, toml::Value)>,
    /// The ini's keys left out because config.toml already sets them, with the ini's values.
    pub kept: Vec<(&'static str, toml::Value)>,
}

impl IniMove {
    /// The move in one line, as `pengvin run --dry-run` and the run note it.
    pub fn note(&self) -> String {
        let part = self.profile.as_deref().map_or_else(String::new, |profile| format!(" [profile.{profile}]"));
        let listed = |keys: &[(&str, toml::Value)]| keys.iter().map(|(key, value)| format!("{key} = {value}")).collect::<Vec<_>>().join(", ");
        let mut note = format!("{}: ", self.ini.display());
        if !self.moved.is_empty() {
            note.push_str(&format!("moves {} into config.toml{part}", listed(&self.moved)));
        }
        if !self.kept.is_empty() {
            if !self.moved.is_empty() {
                note.push_str("; ");
            }
            let kept: Vec<&str> = self.kept.iter().map(|(key, _)| *key).collect();
            note.push_str(&format!(
                "leaves out its {} (config.toml{part} already sets {}; the old ini is kept as {})",
                listed(&self.kept),
                kept.join(", "),
                INI_BEFORE
            ));
        }
        if self.moved.is_empty() && self.kept.is_empty() {
            note.push_str("takes out its old display settings");
        }
        note
    }
}

/// The name of the old ini's copy beside it.
const INI_BEFORE: &str = "pengvin-menu.ini.before-config";

/// Moves the shared settings a pause-menu ini from before kept into config.toml, once. The ini belongs to the
/// saves folder it sits in: one a profile's paths.saves names was that profile's, and its keys go to that
/// profile's part; any other was every profile's, and its keys go to the file's top. A key that part already sets
/// stays as the file has it. The ini keeps its other keys, and its old text is kept beside it. A run does this in
/// two steps, [`ini_move`] then [`apply_ini_move`], to tell an ini it cannot read from a file it cannot write.
#[cfg(test)]
fn move_shared_from_ini(resolved: &crate::settings::Resolved) -> Result<Option<IniMove>, crate::run::failure::Failure> {
    match ini_move(resolved)? {
        Some(planned) => apply_ini_move(&resolved.file, planned).map(Some),
        None => Ok(None),
    }
}

/// Makes the move [`ini_move`] worked out, and gives it back as made. Whether a key is set is asked again under
/// config.toml's lock, so a launcher save since then stays.
pub fn apply_ini_move(file: &std::path::Path, planned: IniMove) -> Result<IniMove, crate::run::failure::Failure> {
    use crate::run::failure::At;
    let IniMove { ini, text, profile, moved, mut kept } = planned;
    let wrote = if moved.is_empty() {
        Vec::new()
    } else {
        let changes: Vec<(&str, &toml::Value)> = moved.iter().map(|(key, value)| (*key, value)).collect();
        crate::settings::write_missing(file, profile.as_deref(), &changes)?
    };
    let (moved, set_since): (Vec<_>, Vec<_>) = moved.into_iter().partition(|(key, _)| wrote.iter().any(|wrote| wrote == key));
    kept.extend(set_since);
    // The first move's copy is the ini as it was before any: a later move keeps it.
    let before = ini.with_file_name(INI_BEFORE);
    if !before.exists() {
        replace(&before, &text).at(before.display())?;
    }
    let rest: String = text.lines().filter(|line| !shared::is_old_ini_line(line)).flat_map(|line| [line, "\n"]).collect();
    replace(&ini, &rest).at(ini.display())?;
    Ok(IniMove { ini, text, profile, moved, kept })
}

/// The move [`apply_ini_move`] would make, or None when there is no ini from before to move.
pub fn ini_move(resolved: &crate::settings::Resolved) -> Result<Option<IniMove>, crate::run::failure::Failure> {
    use crate::run::failure::At;
    use pengvin_core::config::Source;
    if !resolved.settings.title.menu {
        return Ok(None);
    }
    let ini = resolved.settings.paths.saves.join(INI);
    let text = match std::fs::read_to_string(&ini) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).at(ini.display()),
    };
    if !text.lines().any(shared::is_old_ini_line) {
        return Ok(None);
    }
    let profile = match resolved.origins.of("paths.saves") {
        Source::Profile(name) => Some(name.clone()),
        _ => None,
    };
    let part = if resolved.found {
        Some(crate::settings::resolve(Some(&resolved.file), profile.as_deref(), &[])?)
    } else {
        None
    };
    // Unset in the part the keys go to: a profile's part does not hold a key that only the file's top sets.
    let unset = |key: &str| {
        part.as_ref()
            .is_none_or(|part| matches!((part.origins.of(key), &profile), (Source::Default, _) | (Source::File, Some(_))))
    };
    let old = shared::from_old_ini(&text);
    // The ini's quality was its upscaler's. When the part keeps another upscaler, the quality would set that
    // one's scale, so it stays out too; with the same upscaler on both sides, it moves.
    let part_upscaler = part.as_ref().map(|part| pengvin_core::config::name(&part.settings.display.upscaler));
    let other_upscaler = old.iter().any(|(key, value)| {
        *key == shared::UPSCALER && !unset(key) && part_upscaler.as_deref() != value.as_str()
    });
    let (moved, kept) = old
        .into_iter()
        .partition(|(key, _)| unset(key) && !(*key == shared::UPSCALER_QUALITY && other_upscaler));
    Ok(Some(IniMove { ini, text, profile, moved, kept }))
}

/// Writes `text` to `file` through a file beside it, so that a write cut short leaves the old file whole.
fn replace(file: &std::path::Path, text: &str) -> std::io::Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(file.parent().unwrap_or(std::path::Path::new(".")))?;
    std::io::Write::write_all(&mut temporary, text.as_bytes())?;
    temporary.persist(file).map_err(|error| error.error)?;
    Ok(())
}

/// Writes the shared settings changed in the menu to the config.toml and profile the run read. What fails to
/// write stays queued for the next save.
fn write_back() -> bool {
    let Ok(mut pending) = PENDING.lock() else {
        return false;
    };
    let saved = write_pending(crate::settings::written(), &mut pending.changes);
    if saved {
        pending.hud_press = false;
    }
    saved
}

/// Writes `pending` to `written`'s file and profile, and empties it once written.
fn write_pending(
    written: Option<&crate::settings::Written>,
    pending: &mut BTreeMap<&'static str, Option<toml::Value>>,
) -> bool {
    if pending.is_empty() {
        return true;
    }
    let keys: Vec<&str> = pending.keys().copied().collect();
    let Some(written) = written else {
        super::log(&format!("config: no run's config.toml to write {} to", keys.join(", ")));
        return false;
    };
    let changes: Vec<(&str, Option<&toml::Value>)> = pending.iter().map(|(key, value)| (*key, value.as_ref())).collect();
    match crate::settings::write_all(&written.file, written.profile.as_deref(), &changes) {
        Ok(()) => {
            let at = written.profile.as_deref().map_or_else(String::new, |profile| format!(" [profile.{profile}]"));
            super::log(&format!("config: wrote {} to {}{at}", keys.join(", "), written.file.display()));
            pending.clear();
            true
        }
        Err(failure) => {
            super::log(&format!("config: FAILED to write {} to {}: {failure}", keys.join(", "), written.file.display()));
            false
        }
    }
}

fn reset_window_mode() {
    let c = i32::from(!inherited().fullscreen);
    WINDOW_MODE.store(c, Ordering::SeqCst);
    queue::<bool>(shared::FULLSCREEN, None);
    super::display::apply_live(c);
}

fn inherited_output() -> i32 {
    shared::output_index(&output_rows().rows, inherited().output) as i32
}

fn reset_output_res() {
    let c = inherited_output();
    OUTPUT_RES.store(c, Ordering::SeqCst);
    queue::<Output>(shared::OUTPUT, None);
}

fn reset_frame_rate() {
    store_frame_rate(inherited().frame_interval);
    PICKED_FRAME_RATE.store(true, Ordering::Release);
    queue::<Interval>(shared::FRAME_INTERVAL, None);
}

fn reset_vsync() {
    VSYNC_ENABLED.store(inherited().vsync, Ordering::SeqCst);
    PICKED_VSYNC.store(true, Ordering::Release);
    queue::<bool>(shared::VSYNC, None);
}

fn reset_upscaler() {
    let display = inherited();
    UPSCALER_BACKEND.store(shared::backend_of(display.selected_upscaler()) as i32, Ordering::SeqCst);
    queue::<bool>(shared::UPSCALER, None);
    queue::<bool>(shared::DLSS, None);
    reconcile_with_gpu_caps();
    if !supports_generation(upscaler_backend()) {
        set_frame_gen_backend(0);
    }
}

fn reset_upscaler_quality() {
    UPSCALER_QUALITY.store(shared::quality_index(inherited().upscaler_quality), Ordering::SeqCst);
    queue::<bool>(shared::UPSCALER_QUALITY, None);
}

fn reset_frame_generation() {
    let display = inherited();
    seed_generation(&display);
    if !supports_generation(upscaler_backend()) {
        FG_BACKEND.store(0, Ordering::SeqCst);
    }
    queue::<u32>(shared::MULTIPLIER, None);
    queue::<bool>(shared::DLSS_GENERATION, None);
    queue::<bool>(shared::XEFG, None);
    queue::<bool>(shared::FRAME_GENERATION, None);
    reconcile_with_gpu_caps();
}

fn reset_hdr() {
    HDR_MODE.store(shared::hdr_mode_of(inherited().hdr), Ordering::SeqCst);
    queue::<bool>(shared::HDR, None);
}

fn reset_frame_start() {
    let inherited = inherited().frame_start;
    FRAME_START.store(shared::frame_start_index(inherited), Ordering::SeqCst);
    queue::<FrameStart>(shared::FRAME_START, None);
    pengvin_gpu::pacing::set_live_frame_start(inherited);
}

fn reset_perf_hud() {
    if pengvin_core::hud::set(inherited().perf_hud) {
        queue::<bool>(shared::PERF_HUD, None);
    }
}

fn reset_perf_hud_look(key: &'static str) {
    let inherited = inherited().perf_hud_look();
    set_look(|look| match key {
        shared::PERF_HUD_CORNER => look.corner = inherited.corner,
        shared::PERF_HUD_SCALE => look.scale = inherited.scale,
        shared::PERF_HUD_ALPHA => look.alpha = inherited.alpha,
        _ => look.background = inherited.background,
    });
    queue::<bool>(key, None);
}

fn reset_vignette() {
    crate::vignette::set(inherited_settings().display.vignette);
    queue::<bool>(shared::VIGNETTE, None);
}

fn reset_depth_of_field() {
    DEPTH_OF_FIELD.store(inherited_settings().display.depth_of_field, Ordering::SeqCst);
    queue::<bool>(shared::DEPTH_OF_FIELD, None);
}

fn reset_heat_haze() {
    if crate::heat_haze::available() {
        crate::heat_haze::set(inherited_settings().display.heat_haze);
        queue::<bool>(shared::HEAT_HAZE, None);
    }
}

fn reset_adaptive_triggers() {
    pengvin_loader::pad_effects::set_adaptive_triggers(inherited_settings().input.adaptive_triggers);
    queue::<bool>(shared::ADAPTIVE_TRIGGERS, None);
}

pub fn summary() -> String {
    format!(
        "win={} res={} fps={} vsync={} fov={:.2} hud={:.2} ups={} q={} dlss_p={} fg={} fg_backend={} hdr={} frame_start={} red_bg={} icon=({},{:.1},{},{},{:.1})",
        super::display::mode_name(window_mode()),
        output_res_name(output_res_preset()),
        frame_rate_name(),
        u8::from(vsync_enabled()),
        fov_scale(),
        hud_scale(),
        super::gpu_caps::UpscalerBackend::from_i32(upscaler_backend()).name(),
        upscaler_quality_name(upscaler_quality()),
        dlss_preset_name(dlss_preset()),
        frame_gen_mode_name(frame_gen_mode()),
        frame_gen_backend_name(frame_gen_backend()),
        hdr_mode(),
        frame_start_name(frame_start()),
        u8::from(red_background_tint()),
        u8::from(solid_unfocused_icon()),
        icon_stroke_width(),
        icon_color_name(icon_color()),
        icon_size_name(icon_size_preset()),
        icon_opacity(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: Applied = Applied { window: 0, interval: Interval::Ms(16.0), vsync: false };

    #[test]
    fn the_view_distance_snaps_to_quarters_between_the_titles_own_and_three() {
        for (asked, kept) in [(2.0, 2.0), (1.1, 1.0), (1.4, 1.5), (0.5, 1.0), (9.0, 3.0)] {
            assert_eq!(snap_distance(asked), kept, "asked {asked}");
        }
    }

    #[test]
    fn the_boot_values_and_picks_back_to_them_are_no_display_change() {
        // Arrange: nothing picked, then a VSync reset and a frame rate pick that land on the boot values.
        let untouched = applied(BOOT, 0, None, None);
        let reset_vsync = applied(BOOT, 0, None, Some(false));
        let same_rate = applied(BOOT, 0, Some(Interval::Ms(16.0)), None);

        // Act + Assert: each still runs as it booted.
        assert_eq!(untouched, BOOT);
        assert_eq!(reset_vsync, BOOT, "resetting VSync to its boot value is no change");
        assert_eq!(same_rate, BOOT);
    }

    #[test]
    fn a_saved_cap_picked_again_after_another_is_no_display_change() {
        for fps in [60.0, 120.0, 144.0] {
            // Arrange: the cap booted as config.toml saved it, rounded; its row holds the exact value.
            let row = 1000.0 / fps;
            let boot = Applied { interval: Interval::Ms(shared::written_ms(row)), ..BOOT };

            // Act: another cap, then that row again.
            let other = applied(boot, 0, Some(Interval::Ms(1000.0 / 30.0)), None);
            let back = applied(boot, 0, Some(Interval::Ms(row)), None);

            // Assert
            assert_ne!(other, boot, "{fps}: another cap is a change");
            assert_eq!(back, boot, "{fps}: back to the boot cap is no change");
        }
    }

    #[test]
    fn title_timing_keeps_the_boot_pacing() {
        // Arrange + Act: "title timing" picked on a run that booted with a cap.
        let title = applied(BOOT, 0, Some(Interval::Title), None);

        // Assert: the frame clock falls back to the boot cap, so the pacing did not change.
        assert_eq!(title, BOOT);
    }

    #[test]
    fn a_live_display_or_pacing_change_differs_from_boot() {
        // Arrange + Act + Assert: each live key on its own; output size has no live path, so it is not one.
        assert_ne!(applied(BOOT, 1, None, None), BOOT, "window mode");
        assert_ne!(applied(BOOT, 0, Some(Interval::Ms(8.0)), None), BOOT, "frame rate");
        assert_ne!(applied(BOOT, 0, None, Some(true)), BOOT, "VSync");
    }

    struct Tree {
        _dir: tempfile::TempDir,
        file: PathBuf,
        ini: PathBuf,
    }

    fn tree(display: &str, menu: bool, ini: &str) -> Tree {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let saves = dir.path().join("saves");
        std::fs::create_dir_all(&saves).expect("saves");
        let ini_path = saves.join(INI);
        std::fs::write(&ini_path, ini).expect("ini");
        let file = dir.path().join("config.toml");
        let text = format!(
            "[paths]\nsaves = {:?}\n\n[title]\nmenu = {menu}\n\n[display]\n{display}",
            saves.display().to_string()
        );
        std::fs::write(&file, text).expect("config.toml");
        Tree { _dir: dir, file, ini: ini_path }
    }

    fn moved(tree: &Tree) -> bool {
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        move_shared_from_ini(&resolved).expect("moves").is_some_and(|made| !made.moved.is_empty())
    }

    #[test]
    fn an_old_ini_gives_config_toml_the_keys_it_lacks_and_keeps_the_rest_itself() {
        let tree = tree(
            "fullscreen = true\n",
            true,
            "window_mode = 1\noutput_res_preset = 4\nframe_rate_preset = 6\ngamma = 12\n",
        );
        assert!(moved(&tree), "config.toml changed");
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert!(display.fullscreen, "a key config.toml sets stays as it has it");
        assert_eq!(display.output, Some(Output::Size(2560, 1440)));
        assert_eq!(display.frame_interval, Interval::Ms(16.667));
        let ini = std::fs::read_to_string(&tree.ini).expect("ini");
        assert_eq!(ini, "gamma = 12\n", "the menu's own key stays in the ini");
        let before = std::fs::read_to_string(tree.ini.with_extension("ini.before-config")).expect("the old ini is kept beside it");
        assert_eq!(before, "window_mode = 1\noutput_res_preset = 4\nframe_rate_preset = 6\ngamma = 12\n");
        assert!(!moved(&tree), "a second run moves nothing");
    }

    #[test]
    fn an_ini_moved_before_loses_its_inert_lines_and_keeps_its_first_copy() {
        // An ini #2169's move already went through: its copy holds the six old keys; the three it left are inert.
        let tree = tree("hdr = true\n", true, "gamma = 12\nframe_gen_backend = 0\nhdr_mode = 0\namd_antilag = 0\n");
        let first = "window_mode = 1\ngamma = 12\n";
        std::fs::write(tree.ini.with_extension("ini.before-config"), first).expect("the first copy");
        assert!(!moved(&tree), "nothing goes to config.toml");
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert!(display.hdr, "config.toml's HDR stays");
        assert_eq!(std::fs::read_to_string(&tree.ini).expect("ini"), "gamma = 12\n", "the inert lines are out");
        let copy = std::fs::read_to_string(tree.ini.with_extension("ini.before-config")).expect("copy");
        assert_eq!(copy, first, "the first move's copy stays");
    }

    #[test]
    fn working_out_the_move_for_a_dry_run_writes_nothing_and_names_what_moves() {
        let ini = "window_mode = 1\noutput_res_preset = 4\ngamma = 12\n";
        let tree = tree("fullscreen = true\n", true, ini);
        let config_before = std::fs::read_to_string(&tree.file).expect("config.toml");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        let planned = ini_move(&resolved).expect("worked out").expect("an old ini to move");
        assert_eq!(planned.profile, None);
        assert_eq!(planned.moved, [(shared::OUTPUT, toml::Value::String("2560x1440".into()))], "fullscreen stays the file's");
        assert_eq!(planned.kept, [(shared::FULLSCREEN, toml::Value::Boolean(false))], "the ini's windowed is left out");
        assert_eq!(std::fs::read_to_string(&tree.file).expect("config.toml"), config_before);
        assert_eq!(std::fs::read_to_string(&tree.ini).expect("ini"), ini);
        assert!(!tree.ini.with_extension("ini.before-config").exists());
    }

    #[test]
    fn a_menu_save_before_the_move_keeps_the_old_keys_for_the_next_run() {
        // A run whose move failed launches; the menu saves gamma; the next run moves the old keys after all.
        let old = "window_mode = 1\noutput_res_preset = 4\ngamma = 12\nframe_rate_preset = 6\n";
        let tree = tree("", true, old);
        let saved = ini_text(old);
        let fresh = format_ini();
        assert!(saved.starts_with(&fresh), "the menu's own keys as it saves them");
        assert_eq!(&saved[fresh.len()..], "window_mode = 1\noutput_res_preset = 4\nframe_rate_preset = 6\n");
        std::fs::write(&tree.ini, &saved).expect("the menu's save");
        assert!(moved(&tree), "the next run still moves them");
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert!(!display.fullscreen);
        assert_eq!(display.output, Some(Output::Size(2560, 1440)));
        assert_eq!(display.frame_interval, Interval::Ms(16.667));
        assert_eq!(std::fs::read_to_string(&tree.ini).expect("ini"), fresh, "after the move: the menu's keys only");
        assert_eq!(ini_text("gamma = 12\n"), fresh, "nothing old: the menu's keys only");
    }

    #[test]
    fn the_inis_quality_stays_out_when_its_upscaler_does() {
        // config.toml has the launcher's old "off"; the ini ran FSR 4 at Performance.
        let fsr = tree("fsr4 = \"off\"\n", true, "upscaler_backend = 3\nupscaler_quality = 4\n");
        let resolved = crate::settings::resolve(Some(&fsr.file), None, &[]).expect("resolves");
        let planned = ini_move(&resolved).expect("worked out").expect("an old ini");
        assert!(planned.moved.is_empty(), "{:?}", planned.moved);
        let kept: Vec<&str> = planned.kept.iter().map(|(key, _)| *key).collect();
        assert_eq!(kept, [shared::UPSCALER, shared::UPSCALER_QUALITY]);
        let cases = [
            ("config.toml sets neither", "", vec![shared::UPSCALER, shared::UPSCALER_QUALITY]),
            // The ini's title upscaler at Performance, against config.toml's title upscaler: the quality is its.
            ("the same upscaler on both sides", "fsr4 = \"off\"\n", vec![shared::UPSCALER_QUALITY]),
        ];
        for (name, display, want) in cases {
            let tree = tree(display, true, "upscaler_backend = 6\nupscaler_quality = 4\n");
            let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
            let planned = ini_move(&resolved).expect("worked out").expect("an old ini");
            let moved: Vec<&str> = planned.moved.iter().map(|(key, _)| *key).collect();
            assert_eq!(moved, want, "case {name}");
        }
    }

    #[test]
    fn the_note_names_an_ini_value_the_move_leaves_out() {
        // The ini ran at 60 FPS; config.toml says uncapped, and keeps it.
        let tree = tree("frame_interval = 0\n", true, "output_res_preset = 4\nframe_rate_preset = 6\ngamma = 12\n");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        let made = move_shared_from_ini(&resolved).expect("moves").expect("an old ini");
        assert_eq!(made.kept, [(shared::FRAME_INTERVAL, toml::Value::Float(16.667))]);
        let note = made.note();
        for named in ["display.frame_interval = 16.667", "already sets display.frame_interval", INI_BEFORE, "display.output = \"2560x1440\""] {
            assert!(note.contains(named), "the note names {named}: {note}");
        }
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert_eq!(display.frame_interval, Interval::Ms(0.0), "config.toml's value stays");
    }

    #[test]
    fn a_key_set_after_the_move_was_worked_out_keeps_the_files_value() {
        let tree = tree("", true, "output_res_preset = 4\nvsync_enabled = 1\n");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        let planned = ini_move(&resolved).expect("worked out").expect("an old ini");
        assert_eq!(planned.moved.len(), 2, "both keys are unset when worked out");
        // The launcher saves an output size in between.
        crate::settings::write(&tree.file, None, shared::OUTPUT, Some(&toml::Value::String("1920x1080".into()))).expect("a save");
        let made = apply_ini_move(&tree.file, planned).expect("moves");
        assert_eq!(made.moved, [(shared::VSYNC, toml::Value::Boolean(true))]);
        assert_eq!(made.kept, [(shared::OUTPUT, toml::Value::String("2560x1440".into()))]);
        let display = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves").settings.display;
        assert_eq!(display.output, Some(Output::Size(1920, 1080)), "the launcher's save stays");
        assert!(display.vsync);
    }

    #[test]
    fn the_menus_changes_go_to_the_file_and_profile_the_run_read_and_wait_when_they_cannot() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("own.toml");
        std::fs::write(&file, "[display]\nvsync = true\n\n[profile.p.display]\nvsync = true\n").expect("config");
        let written = crate::settings::Written { file: file.clone(), profile: Some("p".into()), pinned: Vec::new() };
        let mut pending = BTreeMap::from([
            (shared::VSYNC, None),
            (shared::OUTPUT, Some(toml::Value::String("1920x1080".into()))),
        ]);
        assert!(!write_pending(None, &mut pending), "no run's file: nothing written");
        assert_eq!(pending.len(), 2, "and the changes wait");
        assert!(write_pending(Some(&written), &mut pending));
        assert!(pending.is_empty(), "written changes leave the queue");
        let p = crate::settings::resolve(Some(&file), Some("p"), &[]).expect("resolves").settings.display;
        assert_eq!(p.output, Some(Output::Size(1920, 1080)));
        let top = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings.display;
        assert_eq!(top.output, None, "the top part is left alone");
        assert!(top.vsync, "the removal was the profile's key only");
        assert!(!std::fs::read_to_string(&file).expect("config").contains("[profile.p.display]\nvsync"), "the profile's vsync went");
    }

    #[test]
    fn shared_menu_choices_reach_the_next_launch() {
        let cases = [
            ("all on, Anti-Lag 2", 1, 2, 2, Some(true), (true, true, FrameStart::AntiLag, true)),
            ("all off over a file that had them on", 0, 1, 0, Some(false), (false, false, FrameStart::Off, false)),
            ("HDR Auto takes the key out, the default; present-timed", 1, 0, 1, None, (true, false, FrameStart::PresentTimed, true)),
            ("DLSS-G has no config value: the file's stays", 3, 2, 0, Some(false), (true, true, FrameStart::Off, false)),
        ];
        for (name, backend, hdr, frame_start, triggers, want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, "[display]\nframe_generation = true\nhdr = true\nframe_start = \"anti_lag\"\n[input]\nadaptive_triggers = false\n").expect("config");
            let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
            let mut pending = BTreeMap::new();
            if let Some(on) = shared::frame_generation_of(backend) {
                pending.insert(shared::FRAME_GENERATION, Some(toml::Value::Boolean(on)));
            }
            pending.insert(shared::HDR, shared::hdr_of(hdr).map(toml::Value::Boolean));
            pending.insert(shared::ADAPTIVE_TRIGGERS, triggers.map(toml::Value::Boolean));
            pending.insert(shared::FRAME_START, pengvin_core::config::shown(&shared::frame_start_of(frame_start)));
            assert!(write_pending(Some(&written), &mut pending), "case {name}: written");
            let next = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings;
            assert_eq!((next.display.frame_generation, next.display.hdr, next.display.frame_start, next.input.adaptive_triggers), want, "case {name}");
        }
    }

    #[test]
    fn a_slider_value_is_written_as_the_step_it_shows() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[display]\n").expect("config");
        let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
        let mut pending = BTreeMap::from([
            (shared::PERF_HUD_ALPHA, pengvin_core::config::shown(&to_step(0.6_f32))),
            (shared::PERF_HUD_SCALE, pengvin_core::config::shown(&to_step(1.1_f32))),
        ]);
        assert!(write_pending(Some(&written), &mut pending), "written");
        let text = std::fs::read_to_string(&file).expect("read back");
        assert!(text.contains("perf_hud_alpha = 0.6\n"), "{text}");
        assert!(text.contains("perf_hud_scale = 1.1\n"), "{text}");
    }

    #[test]
    fn the_performance_overlay_picked_in_the_menu_is_what_the_next_launch_reads() {
        use pengvin_core::hud::{Corner, Level};
        use pengvin_gpu::hud::Look;
        let file_had = "[display]\nperf_hud = \"ultra\"\nperf_hud_corner = \"bottom_left\"\nperf_hud_scale = 0.75\n\
                        perf_hud_alpha = 0.5\nperf_hud_background = 0.2\n";
        let defaults = (Level::Off, Look::default());
        // (case, level row, corner row, size, opacity, background; None is the row's reset: the key goes)
        type Rows = (Option<i32>, Option<i32>, Option<f32>, Option<f32>, Option<f32>);
        let cases: [(&str, Rows, (Level, Look)); 2] = [
            (
                "each row moved",
                (Some(1), Some(1), Some(1.5), Some(0.6), Some(0.3)),
                (Level::Mini, Look { alpha: Some(0.6), background: 0.3, scale: 1.5, corner: Corner::TopRight }),
            ),
            ("each row reset over a file that had them", (None, None, None, None, None), defaults),
        ];
        for (name, (level, corner, scale, alpha, background), want) in cases {
            let dir = tempfile::tempdir().expect("a temporary folder");
            let file = dir.path().join("config.toml");
            std::fs::write(&file, file_had).expect("config");
            let written = crate::settings::Written { file: file.clone(), profile: None, pinned: Vec::new() };
            let number = |value: Option<f32>| value.and_then(|value| pengvin_core::config::shown(&value));
            let mut pending = BTreeMap::from([
                (shared::PERF_HUD, level.and_then(|row| pengvin_core::config::shown(&shared::perf_hud_of(row)))),
                (shared::PERF_HUD_CORNER, corner.and_then(|row| pengvin_core::config::shown(&shared::perf_hud_corner_of(row)))),
                (shared::PERF_HUD_SCALE, number(scale)),
                (shared::PERF_HUD_ALPHA, number(alpha)),
                (shared::PERF_HUD_BACKGROUND, number(background)),
            ]);
            assert!(write_pending(Some(&written), &mut pending), "case {name}: written");
            let next = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings.display;
            assert_eq!((next.perf_hud, next.perf_hud_look()), want, "case {name}");
        }
    }

    #[test]
    fn a_profiles_own_saves_folder_moves_its_ini_into_that_profiles_part() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let saves = dir.path().join("saves-a");
        std::fs::create_dir_all(&saves).expect("saves");
        std::fs::write(saves.join(INI), "output_res_preset = 6\n").expect("ini");
        let file = dir.path().join("config.toml");
        let text = format!(
            "[display]\noutput = \"2560x1440\"\n\n[profile.a.paths]\nsaves = {:?}\n",
            saves.display().to_string()
        );
        std::fs::write(&file, text).expect("config.toml");
        let resolved = crate::settings::resolve(Some(&file), Some("a"), &[]).expect("resolves");
        let made = move_shared_from_ini(&resolved).expect("moves").expect("an old ini");
        assert_eq!(made.moved.len(), 1, "config.toml changed");
        let top = crate::settings::resolve(Some(&file), None, &[]).expect("resolves").settings.display;
        assert_eq!(top.output, Some(Output::Size(2560, 1440)), "the top part keeps its own value");
        let a = crate::settings::resolve(Some(&file), Some("a"), &[]).expect("resolves").settings.display;
        assert_eq!(a.output, Some(Output::Size(1920, 1080)), "profile a gets its own ini's value");
    }

    #[test]
    fn an_ini_that_cannot_be_read_stops_the_move_instead_of_counting_as_none() {
        let tree = tree("", true, "");
        std::fs::remove_file(&tree.ini).expect("ini removed");
        assert!(!moved(&tree), "no ini at all is nothing to move");
        std::fs::create_dir(&tree.ini).expect("a folder where the ini goes");
        let resolved = crate::settings::resolve(Some(&tree.file), None, &[]).expect("resolves");
        assert!(move_shared_from_ini(&resolved).is_err());
    }

    #[test]
    fn a_reset_shows_what_the_next_launch_gets() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[display]\nvsync = true\n\n[profile.p.display]\nvsync = false\n").expect("config.toml");
        let cases = [
            ("no profile: the key goes, so the default", None, false),
            ("a profile: its key goes, so the top part's", Some("p"), true),
        ];
        for (name, profile, vsync) in cases {
            let written = crate::settings::Written { file: file.clone(), profile: profile.map(str::to_owned), pinned: Vec::new() };
            assert_eq!(inherited_from(Some(&written)).display.vsync, vsync, "case {name}");
        }
    }

    #[test]
    fn a_backend_this_gpu_cannot_run_reads_as_the_one_that_runs() {
        use super::super::gpu_caps::UpscalerBackend::{BuiltIn, Fsr3, Fsr4, Native};
        let cases = [
            ("supported stays", Fsr4, vec![Native, Fsr4, Fsr3], Fsr4),
            ("FSR 4 falls back to FSR 3.1", Fsr4, vec![Native, Fsr3], Fsr3),
            ("FSR 4 with no FSR at all is off", Fsr4, vec![Native], Native),
            ("anything else is off", BuiltIn, vec![Native, Fsr3], Native),
        ];
        for (name, backend, supported, want) in cases {
            assert_eq!(fallback(backend as i32, &supported), want as i32, "case {name}");
        }
    }

    #[test]
    fn with_the_menu_off_the_ini_is_left_as_it_is() {
        let text = "output_res_preset = 4\n";
        let tree = tree("", false, text);
        assert!(!moved(&tree));
        assert_eq!(std::fs::read_to_string(&tree.ini).expect("ini"), text);
    }
}
