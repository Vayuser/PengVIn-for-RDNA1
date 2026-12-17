#![allow(unsafe_code)]

pub mod config;
pub mod display;
pub mod engine;
pub mod gpu_caps;
pub mod hook;
pub mod icon;
pub mod icon_data;
pub mod menu;
pub mod page;
pub mod sys;
pub mod theme;
pub mod ultrawide;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use pengvin_probe::Mutex;
use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct BootAppliedState {
    pub upscaler: i32,
    pub quality: i32,
    pub aspect: i32,
    pub res_preset: i32,
    pub rx: u32,
    pub ry: u32,
    pub aspect_override: Option<f32>,
    pub use_vi_ultrawide: bool,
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

pub fn apply_boot_ultrawide(image_base: usize, fsr_active: bool) -> bool {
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

pub fn prepare_boot_output(data_dir: &Path) {
    let _ = START_TIME.set(Instant::now());
    let _ = DATA_DIR.set(data_dir.to_path_buf());
    config::load();
    if !config::ini_path().exists() {
        return;
    }
    let display = &crate::settings::get().display;
    let (base_w, base_h) = match display.output {
        Some(pengvin_loader::resolution::Output::Size(w, h)) => (w, h),
        _ => unsafe { (sys::GetSystemMetrics(0).max(1280) as u32, sys::GetSystemMetrics(1).max(720) as u32) },
    };
    let aspect_idx = config::aspect_ratio();
    let res_preset = config::output_res_preset();
    let aspect_override = config::aspect_ratio_value(aspect_idx);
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

    let ups = config::upscaler_backend();
    let qual = config::upscaler_quality();
    let preset = display.fsr4.preset();
    let fsr_active = preset.is_some();
    match preset {
        Some(preset) => {
            pengvin_hle::modules::fidelityfx::set_prefer_fsr3(ups == 2);
            log(&format!(
                "boot: AMD FidelityFX Vulkan upscaler (method={}, quality={})",
                gpu_caps::UpscalerBackend::from_i32(ups).name(),
                preset.name()
            ));
        }
        None if ups == 2 || ups == 3 => log(&format!(
            "boot: AMD FSR selected but display.fsr4 is off (no {} under paths.deps, or overridden) -> Native 1.0x",
            pengvin_hle::modules::fidelityfx::DLL
        )),
        None => {}
    }

    const STOCK_16_9: [(u32, u32); 5] = [
        (1280, 720),
        (1664, 936),
        (1920, 1080),
        (2560, 1440),
        (3840, 2160),
    ];
    let is_stock_16_9 = STOCK_16_9.contains(&(rx, ry))
        && aspect_override.is_none_or(|a| (a - (16.0 / 9.0)).abs() < 0.02);
    let use_vi_ultrawide = !is_stock_16_9;
    // Renderer 6 always allocates 1.0x targets (OWN_SCALE = 1.0); FSR allocates scaled targets
    // unless Native/AA (100%) is selected.
    let native_pool = preset.is_none_or(|preset| preset == pengvin_loader::resolution::Fsr4Preset::NativeAA);
    log(&format!(
        "boot: {} -> {rx}x{ry} (aspect={}, preset={}, native_pool={native_pool})",
        if use_vi_ultrawide { "VI-Ultrawide mode" } else { "stock 16:9 mode" },
        config::aspect_ratio_name(aspect_idx),
        display::res_name(res_preset)
    ));
    let _ = BOOT_STATE.set(BootAppliedState {
        upscaler: if (ups == 2 || ups == 3) && !fsr_active { 0 } else { ups },
        quality: qual,
        aspect: aspect_idx,
        res_preset,
        rx,
        ry,
        aspect_override,
        use_vi_ultrawide,
        native_pool,
    });
}

pub fn install(image_base: usize, data_dir: &Path) {
    let _ = START_TIME.set(Instant::now());
    let _ = DATA_DIR.set(data_dir.to_path_buf());
    config::load();
    engine::sync_gpu_pacing();
    if config::ini_path().exists() {
        engine::mark_engine_dirty();
    }
    log(&format!(
        "pengvin-menu native (PengVIn fast) installing at image_base={image_base:#x}; data_dir={} ({})",
        data_dir.display(),
        config::summary()
    ));
    hook::install_at(image_base);
    display::apply_saved_on_boot();
}
