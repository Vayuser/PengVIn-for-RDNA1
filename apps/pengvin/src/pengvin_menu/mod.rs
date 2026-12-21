#![allow(unsafe_code)]

pub mod config;
pub mod display;
pub mod engine;
pub mod gameplay_fov;
pub mod gpu_caps;
mod graphics;
pub mod hook;
pub mod icon;
pub mod icon_data;
pub mod menu;
pub mod native_extent;
pub mod page;
pub mod shared;
pub mod sys;
pub mod theme;
pub mod ultrawide;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use pengvin_loader::resolution::{self, Output};
use pengvin_probe::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct BootAppliedState {
    pub upscaler: i32,
    pub fsr_missing: bool,
    pub quality: i32,
    pub aspect: i32,
    pub rx: u32,
    pub ry: u32,
    /// Whether `rx`x`ry` is forced on the title: false when it keeps its own modes.
    pub sized: bool,
    pub aspect_override: Option<f32>,
    pub use_vi_ultrawide: bool,
    pub hud_scale: f32,
    pub native_pool: bool,
}

static LOG_LOCK: Mutex<()> = Mutex::new(());
static START_TIME: OnceLock<Instant> = OnceLock::new();
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
static BOOT_STATE: OnceLock<BootAppliedState> = OnceLock::new();

pub fn enabled() -> bool {
    crate::settings::get().title.menu
}

pub fn boot_state() -> Option<BootAppliedState> {
    BOOT_STATE.get().copied()
}

/// The title's own output sizes: a boot at one of these at 16:9 runs without the VI-Ultrawide patches.
const STOCK_16_9: [(u32, u32); 5] = [(1280, 720), (1664, 936), (1920, 1080), (2560, 1440), (3840, 2160)];

static IMAGE_BASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the title can move to `w`x`h` while it runs: within what the VI-Ultrawide patches allocated at boot,
/// or between the title's own sizes when it booted without them.
pub fn output_changes_live(w: u32, h: u32) -> bool {
    match boot_state() {
        Some(st) if st.use_vi_ultrawide => pengvin_loader::ultrawide::live_size_fits(w, h, config::hud_scale() as f64),
        Some(st) if st.sized => resolution::live_output_fits(w, h),
        Some(_) => STOCK_16_9.contains(&(w, h)),
        None => false,
    }
}

/// Readies the title's code for `w`x`h` before its settings change to it; false when it can't change live.
pub fn apply_live_output(w: u32, h: u32) -> bool {
    let base = IMAGE_BASE.load(std::sync::atomic::Ordering::Acquire);
    match boot_state() {
        Some(st) if st.use_vi_ultrawide && base != 0 => {
            let aspect = config::aspect_ratio_value(config::aspect_ratio());
            pengvin_loader::ultrawide::apply_live_size(base, w, h, aspect, config::hud_scale() as f64)
        }
        Some(st) if st.sized && base != 0 => resolution::apply_live_output(base, w, h),
        _ => output_changes_live(w, h),
    }
}

pub fn boot_render_scale() -> Option<f32> {
    ultrawide::boot_render_scale()
}

pub fn apply_boot_ultrawide(image_base: usize, fsr_active: bool, pool_min: Option<(u64, u64)>) -> bool {
    IMAGE_BASE.store(image_base, std::sync::atomic::Ordering::Release);
    let Some(st) = BOOT_STATE.get().copied() else {
        return false;
    };
    if !st.use_vi_ultrawide {
        return false;
    }
    let ok = pengvin_loader::ultrawide::apply_boot_patches(
        image_base,
        st.rx,
        st.ry,
        st.aspect_override,
        config::hud_scale() as f64,
        st.native_pool,
        fsr_active,
        pool_min,
    );
    log(&format!(
        "boot: pengvin_loader::ultrawide applied={ok} ({}x{}, hud={:.2}, native_pool={}, fsr={fsr_active})",
        st.rx,
        st.ry,
        config::hud_scale(),
        st.native_pool
    ));
    ok
}

pub(crate) fn data_dir() -> PathBuf {
    DATA_DIR
        .get()
        .cloned()
        .unwrap_or_else(sys::exe_dir)
}

pub(crate) fn elapsed_s() -> f64 {
    START_TIME.get_or_init(Instant::now).elapsed().as_secs_f64()
}

pub(crate) fn log(line: &str) {
    tracing::info!(target: "pengvin_menu", "{line}");
    let _g = LOG_LOCK.lock();
    let t = elapsed_s();
    let path = data_dir().join("pengvin-menu.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[t={t:6.2}s] {line}");
    }
}

/// The backend this boot runs for the menu's `ups`: an FSR pick without FSR running is Native, since the menu's
/// scale for anything but the title's own upscaler is 1.0 (`ultrawide::internal_scale`).
fn booted_upscaler(ups: i32, fsr_active: bool) -> i32 {
    let fsr = ups == gpu_caps::UpscalerBackend::Fsr3 as i32 || ups == gpu_caps::UpscalerBackend::Fsr4 as i32;
    if fsr && !fsr_active { gpu_caps::UpscalerBackend::Native as i32 } else { ups }
}

fn menu_output(output: Option<Output>, aspect_override: Option<f32>) -> Option<(u32, u32)> {
    let (base_w, base_h) = match output {
        Some(Output::Size(w, h)) => (w, h),
        None if aspect_override.is_none() => return resolution::automatic_output(),
        _ => {
            let (w, h) = pengvin_win32::window::screen_size().unwrap_or((1920, 1080));
            if resolution::native_tall((w, h)) { (w, h) } else { (w.max(1280), h.max(720)) }
        }
    };
    let (mut rx, mut ry) = if let Some(ar) = aspect_override {
        let cur_ar = (base_w as f32) / (base_h as f32);
        if (cur_ar - ar).abs() < 0.06 {
            (base_w, base_h)
        } else if cur_ar > ar {
            (((base_h as f32) * ar).round() as u32, base_h)
        } else {
            (base_w, ((base_w as f32) / ar).round() as u32)
        }
    } else {
        (base_w, base_h)
    };
    rx = (rx.max(640) + 1) & !1;
    ry = (ry.max(360) + 1) & !1;
    Some((rx, ry))
}

pub fn prepare_boot_output(data_dir: &Path) {
    let _ = START_TIME.set(Instant::now());
    let _ = DATA_DIR.set(data_dir.to_path_buf());
    config::load();
    let display = &crate::settings::get().display;
    let aspect_idx = config::aspect_ratio();
    let res_preset = config::output_res_preset();
    let aspect_override = config::aspect_ratio_value(aspect_idx);
    let size = menu_output(display.output, aspect_override);
    let sized = size.is_some();
    let (rx, ry) = size.unwrap_or_else(resolution::default_output);

    let ups = config::upscaler_backend();
    let qual = config::upscaler_quality();
    let fsr_files = crate::settings::get().paths.fsr4_upscaler().is_file();
    let preset = display.fidelityfx().preset().filter(|_| fsr_files || display.upscaler == pengvin_loader::resolution::Upscaler::Xess);
    let fsr_active = preset.is_some();
    match preset {
        Some(preset) => log(&format!(
            "boot: Vulkan upscaler (method={}, quality={})",
            gpu_caps::UpscalerBackend::from_i32(ups).name(),
            preset.name()
        )),
        None if display.fidelityfx().preset().is_some() => log(&format!(
            "boot: display.upscaler asks for AMD FSR but there is no {} under paths.deps -> Native 1.0x",
            pengvin_hle::modules::fidelityfx::DLL
        )),
        None => {}
    }

    let is_stock_16_9 = STOCK_16_9.contains(&(rx, ry))
        && aspect_override.is_none_or(|a| (a - (16.0 / 9.0)).abs() < 0.02);
    let use_vi_ultrawide = sized && !is_stock_16_9;
    let booted = booted_upscaler(ups, fsr_active);
    let builtin_scaled = booted == gpu_caps::UpscalerBackend::BuiltIn as i32
        && ultrawide::internal_scale(booted, qual) < 1.0;
    let native_pool = pengvin_hle::modules::fidelityfx::switching()
        || (preset.is_none_or(|preset| preset == pengvin_loader::resolution::Fsr4Preset::NativeAA)
            && !builtin_scaled);
    log(&format!(
        "boot: {} -> {} (aspect={}, preset={}, native_pool={native_pool})",
        if use_vi_ultrawide { "VI-Ultrawide mode" } else { "stock 16:9 mode" },
        if sized { format!("{rx}x{ry}") } else { "the title's modes".to_owned() },
        config::aspect_ratio_name(aspect_idx),
        config::output_res_name(res_preset)
    ));
    let _ = BOOT_STATE.set(BootAppliedState {
        upscaler: booted,
        fsr_missing: !fsr_files,
        quality: qual,
        aspect: aspect_idx,
        rx,
        ry,
        sized,
        aspect_override,
        use_vi_ultrawide,
        hud_scale: config::hud_scale(),
        native_pool,
    });
}

pub fn install_graphics(image_base: usize) {
    // Without the page, config.toml's values still reach the title's settings.
    config::seed();
    if config::small_objects_scale() != 1.0 || config::title_gi_off() || config::overrides() != 0 {
        engine::install(image_base);
        engine::mark_engine_dirty(config::overrides());
    }
}

pub fn install(image_base: usize, data_dir: &Path) {
    let _ = START_TIME.set(Instant::now());
    let _ = DATA_DIR.set(data_dir.to_path_buf());
    config::load();
    engine::mark_engine_dirty(config::overrides());
    log(&format!(
        "pengvin-menu native (PengVIn fast) installing at image_base={image_base:#x}; data_dir={} ({})",
        data_dir.display(),
        config::summary()
    ));
    hook::install_at(image_base);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpu_caps::UpscalerBackend as B;

    #[test]
    fn the_backend_a_boot_records_renders_at_the_scale_that_runs() {
        let cases = [
            ("FSR 4 without its files", B::Fsr4, false, B::Native),
            ("FSR 3 without its files", B::Fsr3, false, B::Native),
            ("FSR 4 running", B::Fsr4, true, B::Fsr4),
            ("the title's own", B::BuiltIn, false, B::BuiltIn),
        ];
        for (name, ups, fsr_active, want) in cases {
            let booted = booted_upscaler(ups as i32, fsr_active);
            assert_eq!(booted, want as i32, "case {name}");
            for quality in 0..6 {
                // Without FSR the menu's scale is what runs; the recorded backend must give that scale too.
                if !fsr_active {
                    assert_eq!(
                        ultrawide::internal_scale(booted, quality),
                        ultrawide::internal_scale(ups as i32, quality),
                        "case {name}, quality {quality}"
                    );
                }
            }
        }
    }
}
