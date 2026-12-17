#![allow(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use pengvin_probe::Mutex;

pub const DEFAULT_WINDOW_MODE: i32 = 0;       // 0=Fullscreen, 1=Windowed
pub const DEFAULT_ASPECT_RATIO: i32 = 0;      // 0=Auto (Monitor), 1=16:9, 2=16:10, 3=21:9, 4=32:9
pub const DEFAULT_OUTPUT_RES: i32 = 0;        // 0=Monitor Native, 1..8=presets
pub const DEFAULT_FRAME_RATE: i32 = 0;        // 0=Unlocked, 1=240, 2=144, 3=120, 4=90, 5=75, 6=60, 7=45, 8=30
pub const DEFAULT_VSYNC_ENABLED: bool = true;
pub const DEFAULT_GAMMA: f32 = 15.0;          // 0..=30

pub const DEFAULT_FOV_SCALE: f32 = 1.0;       // 0.50..=2.00
pub const DEFAULT_HUD_SCALE: f32 = 1.0;       // 0.80..=1.50

pub const DEFAULT_UPSCALER: i32 = 6;          // 0=Off (Native), 2=AMD FSR 3.1, 3=AMD FSR 4.1.2, 6=Rockstar TAAU
pub const DEFAULT_UPSCALER_QUALITY: i32 = 2;  // 0=Native/AA, 1=UltraQ, 2=Quality, 3=Balanced, 4=Perf, 5=UltraPerf
pub const DEFAULT_DLSS_PRESET: i32 = 7;       // 0=Auto, 1..6=A..F, 7=J, 8=K, 9=L, 10=M
pub const DEFAULT_SHARPNESS: f32 = 0.5;       // 0.0..=1.0
pub const DEFAULT_FG_MODE: i32 = 0;           // Multiplier: 0=2x, 1=3x, 2=4x
pub const DEFAULT_FG_BACKEND: i32 = 0;        // Model: 0=Off, 1=AMD FSR 3 FG, 2=ANR FG, 3=NVIDIA DLSS-G
pub const DEFAULT_REFLEX: i32 = 0;            // 0=Off, 1=On, 2=On+Boost
pub const DEFAULT_AMD_ANTILAG: bool = false;

pub const DEFAULT_TAA_MODE: i32 = 2;          // 0=Off, 1=TAA, 2=TAA2
pub const DEFAULT_MOTION_BLUR: bool = true;
pub const DEFAULT_MOTION_BLUR_SCALE: f32 = 1.0; // 0.25..=2.0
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
pub const DEFAULT_LOG_FORWARDERS: bool = false;

static INI_LOCK: Mutex<()> = Mutex::new(());
static LAST_INI_MTIME: Mutex<Option<std::time::SystemTime>> = Mutex::new(None);
static CONFIG_DIRTY: AtomicBool = AtomicBool::new(false);

pub fn mark_dirty() {
    CONFIG_DIRTY.store(true, Ordering::Release);
}

pub fn save_if_dirty() -> bool {
    if CONFIG_DIRTY.swap(false, Ordering::AcqRel) {
        return save();
    }
    false
}

static WINDOW_MODE: AtomicI32 = AtomicI32::new(DEFAULT_WINDOW_MODE);
static ASPECT_RATIO: AtomicI32 = AtomicI32::new(DEFAULT_ASPECT_RATIO);
static OUTPUT_RES: AtomicI32 = AtomicI32::new(DEFAULT_OUTPUT_RES);
static FRAME_RATE: AtomicI32 = AtomicI32::new(DEFAULT_FRAME_RATE);
static VSYNC_ENABLED: AtomicBool = AtomicBool::new(DEFAULT_VSYNC_ENABLED);
static GAMMA_BITS: AtomicU32 = AtomicU32::new(0x4170_0000);

static FOV_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
static HUD_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);

static UPSCALER_BACKEND: AtomicI32 = AtomicI32::new(DEFAULT_UPSCALER);
static UPSCALER_QUALITY: AtomicI32 = AtomicI32::new(DEFAULT_UPSCALER_QUALITY);
static DLSS_PRESET: AtomicI32 = AtomicI32::new(DEFAULT_DLSS_PRESET);
static SHARPNESS_BITS: AtomicU32 = AtomicU32::new(0x3f00_0000);
static FG_MODE: AtomicI32 = AtomicI32::new(DEFAULT_FG_MODE);
static FG_BACKEND: AtomicI32 = AtomicI32::new(DEFAULT_FG_BACKEND);
static REFLEX_MODE: AtomicI32 = AtomicI32::new(DEFAULT_REFLEX);
static AMD_ANTILAG: AtomicBool = AtomicBool::new(DEFAULT_AMD_ANTILAG);

static TAA_MODE: AtomicI32 = AtomicI32::new(DEFAULT_TAA_MODE);
static MOTION_BLUR: AtomicBool = AtomicBool::new(DEFAULT_MOTION_BLUR);
static MOTION_BLUR_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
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
static LOG_FORWARDERS: AtomicBool = AtomicBool::new(DEFAULT_LOG_FORWARDERS);

pub const INI: &str = "pengvin-menu.ini";

pub fn ini_path() -> PathBuf {
    super::data_dir().join(INI)
}

fn entries(text: &str) -> impl Iterator<Item = (&str, &str)> {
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

fn choice(v: &str, last: i32) -> Option<i32> {
    v.parse::<i32>().ok().map(|i| i.clamp(0, last))
}

pub fn preset_size(preset: i32) -> Option<(u32, u32)> {
    match preset {
        0 => None,
        1 => Some((3840, 2160)),
        2 => Some((3840, 1600)),
        3 => Some((3440, 1440)),
        4 => Some((2560, 1440)),
        5 => Some((2560, 1080)),
        6 => Some((1920, 1080)),
        7 => Some((1664, 936)),
        _ => Some((1280, 720)),
    }
}

pub fn quality_preset(quality: i32) -> pengvin_loader::resolution::Fsr4Preset {
    use pengvin_loader::resolution::Fsr4Preset;
    match quality {
        0 => Fsr4Preset::NativeAA,
        1 => Fsr4Preset::UltraQuality,
        2 => Fsr4Preset::Quality,
        3 => Fsr4Preset::Balanced,
        4 => Fsr4Preset::Performance,
        _ => Fsr4Preset::UltraPerformance,
    }
}

pub struct SavedDisplay {
    pub output: pengvin_loader::resolution::Output,
    pub fsr4: Option<pengvin_loader::resolution::Fsr4Preset>,
}

pub fn saved_display(text: &str) -> SavedDisplay {
    let (mut preset, mut upscaler, mut quality) = (DEFAULT_OUTPUT_RES, DEFAULT_UPSCALER, DEFAULT_UPSCALER_QUALITY);
    for (k, v) in entries(text) {
        match k {
            "output_res_preset" => preset = choice(v, 8).unwrap_or(preset),
            "upscaler_backend" => upscaler = choice(v, 6).unwrap_or(upscaler),
            "upscaler_quality" => quality = choice(v, 5).unwrap_or(quality),
            _ => {}
        }
    }
    let output = preset_size(preset)
        .and_then(|(w, h)| pengvin_loader::resolution::Output::size(w, h).ok())
        .unwrap_or(pengvin_loader::resolution::Output::Monitor);
    SavedDisplay {
        output,
        fsr4: matches!(upscaler, 2 | 3).then(|| quality_preset(quality)),
    }
}

static HAS_SAVED_WINDOW_MODE: AtomicBool = AtomicBool::new(false);
static HAS_SAVED_FRAME_RATE: AtomicBool = AtomicBool::new(false);
static HAS_SAVED_VSYNC: AtomicBool = AtomicBool::new(false);

pub fn has_saved_window_mode() -> bool { HAS_SAVED_WINDOW_MODE.load(Ordering::Acquire) }
pub fn has_saved_frame_rate() -> bool { HAS_SAVED_FRAME_RATE.load(Ordering::Acquire) }
pub fn has_saved_vsync() -> bool { HAS_SAVED_VSYNC.load(Ordering::Acquire) }

pub fn window_mode() -> i32 { WINDOW_MODE.load(Ordering::Relaxed).clamp(0, 1) }
pub fn set_window_mode(v: i32) {
    let c = v.clamp(0, 1);
    WINDOW_MODE.store(c, Ordering::SeqCst);
    HAS_SAVED_WINDOW_MODE.store(true, Ordering::Release);
    super::display::apply_live(c, output_res_preset());
}

pub fn aspect_ratio() -> i32 { ASPECT_RATIO.load(Ordering::Relaxed).clamp(0, 5) }
pub fn set_aspect_ratio(v: i32) {
    ASPECT_RATIO.store(v.clamp(0, 5), Ordering::SeqCst);
}
pub fn aspect_ratio_name(v: i32) -> &'static str {
    match v {
        1 => "16:9",
        2 => "16:10",
        3 => "21:9",
        4 => "32:9",
        5 => "4:3",
        _ => "Auto (Monitor)",
    }
}
pub fn aspect_ratio_value(v: i32) -> Option<f32> {
    match v {
        1 => Some(16.0 / 9.0),
        2 => Some(16.0 / 10.0),
        3 => Some(21.0 / 9.0),
        4 => Some(32.0 / 9.0),
        5 => Some(4.0 / 3.0),
        _ => None,
    }
}

pub fn output_res_preset() -> i32 { OUTPUT_RES.load(Ordering::Relaxed).clamp(0, 8) }
pub fn set_output_res_preset(v: i32) {
    let c = v.clamp(0, 8);
    OUTPUT_RES.store(c, Ordering::SeqCst);
    super::display::apply_live(window_mode(), c);
}

pub fn frame_rate_preset() -> i32 { FRAME_RATE.load(Ordering::Relaxed).clamp(0, 8) }
pub fn set_frame_rate_preset(v: i32) {
    FRAME_RATE.store(v.clamp(0, 8), Ordering::SeqCst);
    HAS_SAVED_FRAME_RATE.store(true, Ordering::Release);
    super::engine::sync_gpu_pacing();
}
pub fn frame_rate_name(v: i32) -> &'static str {
    match v {
        0 => "Unlocked",
        1 => "240 FPS",
        2 => "144 FPS",
        3 => "120 FPS",
        4 => "90 FPS",
        5 => "75 FPS",
        6 => "60 FPS",
        7 => "45 FPS",
        _ => "30 FPS",
    }
}

pub fn vsync_enabled() -> bool { VSYNC_ENABLED.load(Ordering::Relaxed) }
pub fn set_vsync_enabled(v: bool) {
    VSYNC_ENABLED.store(v, Ordering::SeqCst);
    HAS_SAVED_VSYNC.store(true, Ordering::Release);
    super::engine::sync_gpu_pacing();
}

pub fn gamma() -> f32 { f32::from_bits(GAMMA_BITS.load(Ordering::Relaxed)).clamp(0.0, 30.0) }
pub fn set_gamma(v: f32) {
    GAMMA_BITS.store(v.round().clamp(0.0, 30.0).to_bits(), Ordering::SeqCst);
    super::engine::mark_engine_dirty();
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
    super::ultrawide::apply_hud_scale(snapped);
}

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
    super::ultrawide::sync_upscaler_scale();
}

pub fn upscaler_quality() -> i32 { UPSCALER_QUALITY.load(Ordering::Relaxed).clamp(0, 5) }
pub fn set_upscaler_quality(v: i32) {
    UPSCALER_QUALITY.store(v.clamp(0, 5), Ordering::SeqCst);
    super::ultrawide::sync_upscaler_scale();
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
    match v {
        0 => "Native / AA (100%)",
        1 => "Ultra Quality (77%)",
        2 => "Quality (67%)",
        3 => "Balanced (59%)",
        4 => "Performance (50%)",
        _ => "Ultra Perf (33%)",
    }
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

pub fn frame_gen_mode() -> i32 { FG_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_frame_gen_mode(v: i32) { FG_MODE.store(v.clamp(0, 2), Ordering::SeqCst); }
pub fn frame_gen_mode_name(v: i32) -> &'static str {
    match v { 1 => "3x", 2 => "4x", _ => "2x" }
}

pub fn frame_gen_backend() -> i32 { FG_BACKEND.load(Ordering::Relaxed).clamp(0, 3) }
pub fn set_frame_gen_backend(v: i32) { FG_BACKEND.store(v.clamp(0, 3), Ordering::SeqCst); }
pub fn frame_gen_backend_name(v: i32) -> &'static str {
    match v { 1 => "AMD FSR 3 FG", 2 => "ANR FG", 3 => "NVIDIA DLSS-G", _ => "Off" }
}

pub fn reflex_mode() -> i32 { REFLEX_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_reflex_mode(v: i32) { REFLEX_MODE.store(v.clamp(0, 2), Ordering::SeqCst); }
pub fn reflex_mode_name(v: i32) -> &'static str {
    match v { 0 => "Off", 2 => "On + Boost", _ => "On" }
}

pub fn amd_antilag() -> bool { AMD_ANTILAG.load(Ordering::Relaxed) }
pub fn set_amd_antilag(v: bool) { AMD_ANTILAG.store(v, Ordering::SeqCst); }

pub fn taa_mode() -> i32 { TAA_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_taa_mode(v: i32) {
    TAA_MODE.store(v.clamp(0, 2), Ordering::SeqCst);
    super::engine::mark_engine_dirty();
}
pub fn taa_mode_name(v: i32) -> &'static str {
    match v { 0 => "Off", 1 => "TAA", _ => "TAA 2" }
}

pub fn motion_blur() -> bool { MOTION_BLUR.load(Ordering::Relaxed) }
pub fn set_motion_blur(v: bool) {
    MOTION_BLUR.store(v, Ordering::SeqCst);
    super::engine::mark_engine_dirty();
}

pub fn motion_blur_scale() -> f32 { f32::from_bits(MOTION_BLUR_SCALE_BITS.load(Ordering::Relaxed)).clamp(0.25, 2.0) }
pub fn set_motion_blur_scale(v: f32) {
    let snapped = ((v * 4.0).round() / 4.0).clamp(0.25, 2.0);
    MOTION_BLUR_SCALE_BITS.store(snapped.to_bits(), Ordering::SeqCst);
    super::engine::mark_engine_dirty();
}

pub fn texture_detail() -> i32 { TEXTURE_DETAIL.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_texture_detail(v: i32) { TEXTURE_DETAIL.store(v.clamp(0, 2), Ordering::SeqCst); }

pub fn hdr_mode() -> i32 { HDR_MODE.load(Ordering::Relaxed).clamp(0, 2) }
pub fn set_hdr_mode(v: i32) { HDR_MODE.store(v.clamp(0, 2), Ordering::SeqCst); }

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

pub fn log_forwarders() -> bool { LOG_FORWARDERS.load(Ordering::Relaxed) }
pub fn set_log_forwarders(v: bool) { LOG_FORWARDERS.store(v, Ordering::SeqCst); }

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

pub fn reconcile_with_gpu_caps() {
    let caps = super::gpu_caps::get();
    let cur = super::gpu_caps::UpscalerBackend::from_i32(upscaler_backend());
    if !super::gpu_caps::supported_upscalers().contains(&cur) {
        UPSCALER_BACKEND.store(0, Ordering::SeqCst);
    }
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
    for (k, v) in entries(&text) {
        match k {
            "log_forwarders" | "log_scaleform" => if let Some(b) = parse_bool(v) { LOG_FORWARDERS.store(b, Ordering::SeqCst); },
            "red_background_tint" => if let Some(b) = parse_bool(v) { RED_BG_TINT.store(b, Ordering::SeqCst); },
            "verbose_logging" => if let Some(b) = parse_bool(v) { VERBOSE_LOGGING.store(b, Ordering::SeqCst); },
            "solid_unfocused_icon" => if let Some(b) = parse_bool(v) { SOLID_UNFOCUSED.store(b, Ordering::SeqCst); },
            "icon_stroke_width" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { STROKE_WIDTH_BITS.store(f.clamp(1.0, 6.0).to_bits(), Ordering::SeqCst); },
            "icon_color" => if let Ok(i) = v.parse::<i32>() { ICON_COLOR.store(i.clamp(0, 3), Ordering::SeqCst); },
            "icon_size_preset" => if let Ok(i) = v.parse::<i32>() { ICON_SIZE_PRESET.store(i.clamp(0, 2), Ordering::SeqCst); },
            "icon_opacity" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { ICON_OPACITY_BITS.store(f.clamp(0.2, 1.0).to_bits(), Ordering::SeqCst); },
            "window_mode" => if let Ok(i) = v.parse::<i32>() { WINDOW_MODE.store(i.clamp(0, 1), Ordering::SeqCst); HAS_SAVED_WINDOW_MODE.store(true, Ordering::Release); },
            "aspect_ratio" => if let Ok(i) = v.parse::<i32>() { ASPECT_RATIO.store(i.clamp(0, 5), Ordering::SeqCst); },
            "output_res_preset" => if let Some(i) = choice(v, 8) { OUTPUT_RES.store(i, Ordering::SeqCst); },
            "frame_rate_preset" => if let Ok(i) = v.parse::<i32>() { FRAME_RATE.store(i.clamp(0, 8), Ordering::SeqCst); HAS_SAVED_FRAME_RATE.store(true, Ordering::Release); },
            "vsync_enabled" => if let Some(b) = parse_bool(v) { VSYNC_ENABLED.store(b, Ordering::SeqCst); HAS_SAVED_VSYNC.store(true, Ordering::Release); },
            "gamma" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { GAMMA_BITS.store(f.clamp(0.0, 30.0).to_bits(), Ordering::SeqCst); },
            "fov_scale" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { FOV_SCALE_BITS.store(f.clamp(0.5, 2.0).to_bits(), Ordering::SeqCst); },
            "hud_scale" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { HUD_SCALE_BITS.store(f.clamp(0.8, 1.5).to_bits(), Ordering::SeqCst); },
            "upscaler_backend" => if let Some(i) = choice(v, 6) { UPSCALER_BACKEND.store(i, Ordering::SeqCst); },
            "upscaler_quality" => if let Some(i) = choice(v, 5) { UPSCALER_QUALITY.store(i, Ordering::SeqCst); },
            "dlss_preset" => if let Ok(i) = v.parse::<i32>() { DLSS_PRESET.store(i.clamp(0, 10), Ordering::SeqCst); },
            "upscaler_sharpness" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { SHARPNESS_BITS.store(f.clamp(0.0, 1.0).to_bits(), Ordering::SeqCst); },
            "frame_gen_mode" => if let Ok(i) = v.parse::<i32>() { FG_MODE.store(i.clamp(0, 2), Ordering::SeqCst); },
            "frame_gen_backend" => if let Ok(i) = v.parse::<i32>() { FG_BACKEND.store(i.clamp(0, 3), Ordering::SeqCst); },
            "reflex_mode" => if let Ok(i) = v.parse::<i32>() { REFLEX_MODE.store(i.clamp(0, 2), Ordering::SeqCst); },
            "amd_antilag" => if let Some(b) = parse_bool(v) { AMD_ANTILAG.store(b, Ordering::SeqCst); },
            "taa_mode" => if let Ok(i) = v.parse::<i32>() { TAA_MODE.store(i.clamp(0, 2), Ordering::SeqCst); },
            "motion_blur" => if let Some(b) = parse_bool(v) { MOTION_BLUR.store(b, Ordering::SeqCst); },
            "motion_blur_scale" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { MOTION_BLUR_SCALE_BITS.store(f.clamp(0.25, 2.0).to_bits(), Ordering::SeqCst); },
            "texture_detail" => if let Ok(i) = v.parse::<i32>() { TEXTURE_DETAIL.store(i.clamp(0, 2), Ordering::SeqCst); },
            "hdr_mode" => if let Ok(i) = v.parse::<i32>() { HDR_MODE.store(i.clamp(0, 2), Ordering::SeqCst); },
            "hdr_tonemapper" => if let Ok(i) = v.parse::<i32>() { HDR_TONEMAPPER.store(i.clamp(0, 1), Ordering::SeqCst); },
            "hdr_peak_nits" => if let Ok(f) = v.parse::<f32>() && f.is_finite() { HDR_PEAK_BITS.store(f.clamp(400.0, 4000.0).to_bits(), Ordering::SeqCst); },
            "input_method" => if let Ok(i) = v.parse::<i32>() { INPUT_METHOD.store(i.clamp(0, 2), Ordering::SeqCst); },
            "prompt_style" => if let Ok(i) = v.parse::<i32>() { PROMPT_STYLE.store(i.clamp(0, 3), Ordering::SeqCst); },
            "mouse_invert_y" => if let Some(b) = parse_bool(v) { MOUSE_INVERT_Y.store(b, Ordering::SeqCst); },
            _ => {}
        }
    }
    super::icon::mark_style_dirty();
    super::log(&format!("config: loaded {} -> {}", path.display(), summary()));
}

fn format_ini() -> String {
    let saved_win = if has_saved_window_mode() {
        format!("window_mode = {}\n", window_mode())
    } else {
        String::new()
    };
    let mut saved_pacing = String::new();
    if has_saved_frame_rate() {
        saved_pacing.push_str(&format!("frame_rate_preset = {}\n", frame_rate_preset()));
    }
    if has_saved_vsync() {
        saved_pacing.push_str(&format!("vsync_enabled = {}\n", u8::from(vsync_enabled())));
    }
    format!(
        "// PengVIn native pause-menu options. Saved automatically when changed in-game.\n\
         // Missing or invalid entries use their default; unknown entries are ignored.\n\
         \n\
         // Display & Window\n\
         {}\
         aspect_ratio = {}\n\
         output_res_preset = {}\n\
         {}\
         gamma = {:.0}\n\
         \n\
         // Ultrawide (VI-Ultrawide)\n\
         fov_scale = {:.2}\n\
         hud_scale = {:.2}\n\
         \n\
         // Upscaling & Frame Gen (CrossScaler)\n\
         upscaler_backend = {}\n\
         upscaler_quality = {}\n\
         dlss_preset = {}\n\
         upscaler_sharpness = {:.2}\n\
         frame_gen_mode = {}\n\
         frame_gen_backend = {}\n\
         reflex_mode = {}\n\
         amd_antilag = {}\n\
         \n\
         // Graphics & Controls\n\
         taa_mode = {}\n\
         motion_blur = {}\n\
         motion_blur_scale = {:.2}\n\
         texture_detail = {}\n\
         hdr_mode = {}\n\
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
         icon_opacity = {:.1}\n\
         log_forwarders = {}\n",
        saved_win,
        aspect_ratio(),
        output_res_preset(),
        saved_pacing,
        gamma(),
        fov_scale(),
        hud_scale(),
        upscaler_backend(),
        upscaler_quality(),
        dlss_preset(),
        upscaler_sharpness(),
        frame_gen_mode(),
        frame_gen_backend(),
        reflex_mode(),
        u8::from(amd_antilag()),
        taa_mode(),
        u8::from(motion_blur()),
        motion_blur_scale(),
        texture_detail(),
        hdr_mode(),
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
        u8::from(log_forwarders()),
    )
}

pub fn save() -> bool {
    let _g = INI_LOCK.lock();
    let path = ini_path();
    let content = format_ini();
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

pub fn reset_single(sid: u32) -> &'static str {
    let name = match sid {
        1 => { set_window_mode(DEFAULT_WINDOW_MODE); "Window Mode" }
        8 => { set_aspect_ratio(DEFAULT_ASPECT_RATIO); "Aspect Ratio" }
        2 => { set_output_res_preset(DEFAULT_OUTPUT_RES); "Output Resolution" }
        3 => { set_frame_rate_preset(DEFAULT_FRAME_RATE); "Frame Rate Limit" }
        4 => { set_vsync_enabled(DEFAULT_VSYNC_ENABLED); "VSync" }
        5 => { set_gamma(DEFAULT_GAMMA); "Gamma" }
        6 => { set_fov_scale(DEFAULT_FOV_SCALE); "Player FOV Scale" }
        7 => { set_hud_scale(DEFAULT_HUD_SCALE); "HUD Scale" }
        10 => {
            UPSCALER_BACKEND.store(DEFAULT_UPSCALER, Ordering::SeqCst);
            reconcile_with_gpu_caps();
            "Upscaling Method"
        }
        11 => { set_upscaler_quality(DEFAULT_UPSCALER_QUALITY); "Upscaler Quality" }
        12 => { set_dlss_preset(DEFAULT_DLSS_PRESET); "DLSS Model Preset" }
        13 => { set_upscaler_sharpness(DEFAULT_SHARPNESS); "Upscaler Sharpness" }
        19 => { set_frame_gen_mode(DEFAULT_FG_MODE); "Frame Generation" }
        20 => {
            FG_BACKEND.store(DEFAULT_FG_BACKEND, Ordering::SeqCst);
            reconcile_with_gpu_caps();
            "Frame Gen Backend"
        }
        22 => {
            REFLEX_MODE.store(DEFAULT_REFLEX, Ordering::SeqCst);
            reconcile_with_gpu_caps();
            "NVIDIA Reflex"
        }
        23 => { set_amd_antilag(DEFAULT_AMD_ANTILAG); "AMD Anti-Lag 2" }
        30 => { set_taa_mode(DEFAULT_TAA_MODE); "Anti-Aliasing (TAA)" }
        31 => { set_motion_blur(DEFAULT_MOTION_BLUR); "Motion Blur" }
        32 => { set_motion_blur_scale(DEFAULT_MOTION_BLUR_SCALE); "Motion Blur Intensity" }
        33 => { set_texture_detail(DEFAULT_TEXTURE_DETAIL); "Texture Detail" }
        34 => { set_hdr_mode(DEFAULT_HDR_MODE); "HDR Output" }
        35 => { set_hdr_tonemapper(DEFAULT_HDR_TONEMAPPER); "HDR Tonemapper" }
        36 => { set_hdr_peak_nits(DEFAULT_HDR_PEAK); "HDR Peak Brightness" }
        37 => { set_input_method(DEFAULT_INPUT_METHOD); "Input Method" }
        38 => { set_prompt_style(DEFAULT_PROMPT_STYLE); "Button Prompt Icons" }
        39 => { set_mouse_invert_y(DEFAULT_MOUSE_INVERT_Y); "Mouse Invert Y" }
        40 => { set_red_background_tint(DEFAULT_RED_BG_TINT); "Red Background Filter" }
        41 => { set_solid_unfocused_icon(DEFAULT_SOLID_UNFOCUSED); "Solid Unfocused Icon" }
        42 => { set_icon_stroke_width(DEFAULT_STROKE_WIDTH); "Icon Stroke Width" }
        43 => { set_icon_color(DEFAULT_ICON_COLOR); "Icon Color Tint" }
        44 => { set_icon_size_preset(DEFAULT_ICON_SIZE_PRESET); "Icon Size Preset" }
        45 => { set_icon_opacity(DEFAULT_ICON_OPACITY); "Icon Opacity" }
        46 => { set_verbose_logging(DEFAULT_VERBOSE_LOGGING); "Verbose Event Logging" }
        47 => { set_log_forwarders(DEFAULT_LOG_FORWARDERS); "Scaleform Logger" }
        _ => return "None",
    };
    mark_dirty();
    name
}

pub fn reset_defaults() {
    let had_window = has_saved_window_mode();
    WINDOW_MODE.store(DEFAULT_WINDOW_MODE, Ordering::SeqCst);
    ASPECT_RATIO.store(DEFAULT_ASPECT_RATIO, Ordering::SeqCst);
    OUTPUT_RES.store(DEFAULT_OUTPUT_RES, Ordering::SeqCst);
    FRAME_RATE.store(DEFAULT_FRAME_RATE, Ordering::SeqCst);
    VSYNC_ENABLED.store(DEFAULT_VSYNC_ENABLED, Ordering::SeqCst);
    HAS_SAVED_WINDOW_MODE.store(false, Ordering::SeqCst);
    HAS_SAVED_FRAME_RATE.store(false, Ordering::SeqCst);
    HAS_SAVED_VSYNC.store(false, Ordering::SeqCst);
    GAMMA_BITS.store(DEFAULT_GAMMA.to_bits(), Ordering::SeqCst);

    FOV_SCALE_BITS.store(DEFAULT_FOV_SCALE.to_bits(), Ordering::SeqCst);
    HUD_SCALE_BITS.store(DEFAULT_HUD_SCALE.to_bits(), Ordering::SeqCst);

    UPSCALER_BACKEND.store(DEFAULT_UPSCALER, Ordering::SeqCst);
    UPSCALER_QUALITY.store(DEFAULT_UPSCALER_QUALITY, Ordering::SeqCst);
    DLSS_PRESET.store(DEFAULT_DLSS_PRESET, Ordering::SeqCst);
    SHARPNESS_BITS.store(DEFAULT_SHARPNESS.to_bits(), Ordering::SeqCst);
    FG_MODE.store(DEFAULT_FG_MODE, Ordering::SeqCst);
    FG_BACKEND.store(DEFAULT_FG_BACKEND, Ordering::SeqCst);
    REFLEX_MODE.store(DEFAULT_REFLEX, Ordering::SeqCst);
    AMD_ANTILAG.store(DEFAULT_AMD_ANTILAG, Ordering::SeqCst);

    TAA_MODE.store(DEFAULT_TAA_MODE, Ordering::SeqCst);
    MOTION_BLUR.store(DEFAULT_MOTION_BLUR, Ordering::SeqCst);
    MOTION_BLUR_SCALE_BITS.store(DEFAULT_MOTION_BLUR_SCALE.to_bits(), Ordering::SeqCst);
    TEXTURE_DETAIL.store(DEFAULT_TEXTURE_DETAIL, Ordering::SeqCst);
    HDR_MODE.store(DEFAULT_HDR_MODE, Ordering::SeqCst);
    HDR_TONEMAPPER.store(DEFAULT_HDR_TONEMAPPER, Ordering::SeqCst);
    HDR_PEAK_BITS.store(DEFAULT_HDR_PEAK.to_bits(), Ordering::SeqCst);
    INPUT_METHOD.store(DEFAULT_INPUT_METHOD, Ordering::SeqCst);
    PROMPT_STYLE.store(DEFAULT_PROMPT_STYLE, Ordering::SeqCst);
    MOUSE_INVERT_Y.store(DEFAULT_MOUSE_INVERT_Y, Ordering::SeqCst);

    RED_BG_TINT.store(DEFAULT_RED_BG_TINT, Ordering::SeqCst);
    VERBOSE_LOGGING.store(DEFAULT_VERBOSE_LOGGING, Ordering::SeqCst);
    SOLID_UNFOCUSED.store(DEFAULT_SOLID_UNFOCUSED, Ordering::SeqCst);
    STROKE_WIDTH_BITS.store(DEFAULT_STROKE_WIDTH.to_bits(), Ordering::SeqCst);
    ICON_COLOR.store(DEFAULT_ICON_COLOR, Ordering::SeqCst);
    ICON_SIZE_PRESET.store(DEFAULT_ICON_SIZE_PRESET, Ordering::SeqCst);
    ICON_OPACITY_BITS.store(DEFAULT_ICON_OPACITY.to_bits(), Ordering::SeqCst);
    LOG_FORWARDERS.store(DEFAULT_LOG_FORWARDERS, Ordering::SeqCst);

    reconcile_with_gpu_caps();
    super::ultrawide::apply_fov_scale(fov_scale());
    super::ultrawide::apply_hud_scale(hud_scale());
    super::ultrawide::sync_upscaler_scale();
    super::engine::reset_gpu_pacing();
    super::engine::mark_engine_dirty();
    if had_window {
        let env_fullscreen = crate::settings::get().display.fullscreen;
        super::display::apply_live(i32::from(!env_fullscreen), output_res_preset());
    }
    super::theme::sync_background_tint(super::page::is_active());
    super::icon::mark_style_dirty();
    let _ = save();
}

pub fn summary() -> String {
    format!(
        "win={} res={} fps={} vsync={} fov={:.2} hud={:.2} ups={} q={} dlss_p={} fg={} red_bg={} icon=({},{:.1},{},{},{:.1})",
        super::display::mode_name(window_mode()),
        super::display::res_name(output_res_preset()),
        frame_rate_name(frame_rate_preset()),
        u8::from(vsync_enabled()),
        fov_scale(),
        hud_scale(),
        super::gpu_caps::UpscalerBackend::from_i32(upscaler_backend()).name(),
        upscaler_quality_name(upscaler_quality()),
        dlss_preset_name(dlss_preset()),
        frame_gen_mode_name(frame_gen_mode()),
        u8::from(red_background_tint()),
        u8::from(solid_unfocused_icon()),
        icon_stroke_width(),
        icon_color_name(icon_color()),
        icon_size_name(icon_size_preset()),
        icon_opacity(),
    )
}
