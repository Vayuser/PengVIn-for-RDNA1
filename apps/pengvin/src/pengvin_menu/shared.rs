//! The settings the pause menu shares with config.toml: window mode, output size, frame rate, VSync, upscaler
//! and its quality, frame generation, HDR, what holds the title's frame beginnings and graphics effects.
//! The menu starts from the resolved config and writes a change back to it, so the launcher and
//! the menu show the same values. A list row is a list of config values; a config value the list does not have is
//! added to it as its own row, so the menu never shows a value the config does not hold. The frame rate is a slider
//! in whole FPS, which keeps a config value off its steps until it is moved.

use pengvin_core::hud::{Corner, Level};
use pengvin_loader::frame_rate::Interval;
use pengvin_gpu::settings::FrameStart;
use pengvin_loader::resolution::{Fsr4Preset, Output, Upscaler};

use super::gpu_caps::UpscalerBackend;

pub const ADAPTIVE_TRIGGERS: &str = "input.adaptive_triggers";
pub const FULLSCREEN: &str = "display.fullscreen";
pub const OUTPUT: &str = "display.output";
pub const FRAME_INTERVAL: &str = "display.frame_interval";
pub const VSYNC: &str = "display.vsync";
pub const UPSCALER: &str = "display.upscaler";
pub const UPSCALER_QUALITY: &str = "display.upscaler_quality";
pub const FRAME_GENERATION: &str = "display.frame_generation";
pub const DLSS: &str = "display.dlss";
pub const XEFG: &str = "display.xefg";
pub const DLSS_GENERATION: &str = "display.dlss_frame_generation";
pub const MULTIPLIER: &str = "display.dlss_frame_generation_frames";
pub const HDR: &str = "display.hdr";
pub const FRAME_START: &str = "display.frame_start";
pub const VIGNETTE: &str = "display.vignette";
pub const DEPTH_OF_FIELD: &str = "display.depth_of_field";
pub const HEAT_HAZE: &str = "display.heat_haze";
pub const PERF_HUD: &str = "display.perf_hud";
pub const PERF_HUD_CORNER: &str = "display.perf_hud_corner";
pub const PERF_HUD_SCALE: &str = "display.perf_hud_scale";
pub const PERF_HUD_ALPHA: &str = "display.perf_hud_alpha";
pub const PERF_HUD_BACKGROUND: &str = "display.perf_hud_background";

/// Every config key the menu writes.
pub const KEYS: &[&str] = &[
    FULLSCREEN,
    OUTPUT,
    PERF_HUD,
    PERF_HUD_CORNER,
    PERF_HUD_SCALE,
    PERF_HUD_ALPHA,
    PERF_HUD_BACKGROUND,
    FRAME_INTERVAL,
    VSYNC,
    UPSCALER,
    UPSCALER_QUALITY,
    FRAME_GENERATION,
    DLSS,
    DLSS_GENERATION,
    XEFG,
    MULTIPLIER,
    HDR,
    ADAPTIVE_TRIGGERS,
    FRAME_START,
    VIGNETTE,
    DEPTH_OF_FIELD,
    HEAT_HAZE,
];

/// The Performance Overlay row: one step a level, in F3's order.
pub fn perf_hud_index(level: Level) -> i32 {
    Level::ALL.iter().position(|&at| at == level).unwrap_or(0) as i32
}

pub fn perf_hud_of(index: i32) -> Level {
    Level::ALL[usize::try_from(index).unwrap_or(0).min(Level::ALL.len() - 1)]
}

/// The Performance Overlay Corner row: top left, top right, bottom left, bottom right.
pub fn perf_hud_corner_index(corner: Corner) -> i32 {
    Corner::ALL.iter().position(|&at| at == corner).unwrap_or(0) as i32
}

pub fn perf_hud_corner_of(index: i32) -> Corner {
    Corner::ALL[usize::try_from(index).unwrap_or(0).min(Corner::ALL.len() - 1)]
}

/// The menu's frame generation backends: 0 off, 1 AMD's, 2 ANR, 3 DLSS-G.
const FG_OFF: i32 = 0;
const FG_AMD: i32 = 1;

/// The menu's frame generation backend for `display.frame_generation` (AMD's frame generation).
pub fn fg_backend_of(frame_generation: bool) -> i32 {
    if frame_generation { FG_AMD } else { FG_OFF }
}

/// `display.frame_generation` for a menu backend. None for backends the config has no value for.
pub fn frame_generation_of(backend: i32) -> Option<bool> {
    match backend {
        FG_OFF => Some(false),
        FG_AMD => Some(true),
        _ => None,
    }
}

/// The menu's HDR rows: 0 Auto, 1 Off, 2 On.
const HDR_OFF: i32 = 1;
const HDR_ON: i32 = 2;

pub fn hdr_mode_of(hdr: bool) -> i32 {
    if hdr { HDR_ON } else { HDR_OFF }
}

/// `display.hdr` for an HDR row. Auto is None: the key is taken out, and the next launch gets the default.
pub fn hdr_of(mode: i32) -> Option<bool> {
    match mode {
        HDR_ON => Some(true),
        HDR_OFF => Some(false),
        _ => None,
    }
}

/// The menu's Low Latency rows: 0 off, 1 present-timed, 2 AMD Anti-Lag 2.
pub fn frame_start_index(start: FrameStart) -> i32 {
    match start {
        FrameStart::Off => 0,
        FrameStart::PresentTimed => 1,
        FrameStart::AntiLag => 2,
    }
}

pub fn frame_start_of(index: i32) -> FrameStart {
    match index {
        0 => FrameStart::Off,
        2 => FrameStart::AntiLag,
        _ => FrameStart::PresentTimed,
    }
}

/// The last Low Latency row: AMD Anti-Lag 2 only on a card that offers it.
pub fn frame_start_last(anti_lag_offered: bool) -> i32 {
    if anti_lag_offered { 2 } else { 1 }
}

/// The output sizes the menu offers, in its order: the monitor's, then fixed sizes.
pub const OUTPUTS: [(Output, &str); 9] = [
    (Output::Monitor, "Native"),
    (Output::Size(3840, 2160), "3840x2160"),
    (Output::Size(3840, 1600), "3840x1600"),
    (Output::Size(3440, 1440), "3440x1440"),
    (Output::Size(2560, 1440), "2560x1440"),
    (Output::Size(2560, 1080), "2560x1080"),
    (Output::Size(1920, 1080), "1920x1080"),
    (Output::Size(1664, 936), "1664x936"),
    (Output::Size(1280, 720), "1280x720"),
];

/// The frame rate caps the launcher offers: a label and the least milliseconds between frames.
pub const RATES: [(&str, f64); 10] = [
    ("Uncapped", 0.0),
    ("240 FPS", 1000.0 / 240.0),
    ("144 FPS", 1000.0 / 144.0),
    ("120 FPS", 1000.0 / 120.0),
    ("100 FPS", 10.0),
    ("90 FPS", 1000.0 / 90.0),
    ("75 FPS", 1000.0 / 75.0),
    ("60 FPS", 1000.0 / 60.0),
    ("45 FPS", 1000.0 / 45.0),
    ("30 FPS", 1000.0 / 30.0),
];

/// The Frame Rate Limit slider's ends and step, in FPS. The slider's last step, one past `FPS_MAX`, is no cap of
/// ours: Unlocked, or the title's own timing when config.toml gives that.
pub const FPS_MIN: f32 = 30.0;
pub const FPS_MAX: f32 = 240.0;
pub const FPS_STEP: f32 = 5.0;
pub const FPS_UNCAPPED: f32 = FPS_MAX + FPS_STEP;

/// Where the slider stands for `interval`: its whole FPS kept on the slider, which can sit between steps for a cap
/// config.toml gives (144), or the step past the top for none of our caps.
pub fn slider_fps(interval: Interval) -> f32 {
    match interval {
        Interval::Ms(ms) if ms > 0.0 => (1000.0 / ms as f32).round().clamp(FPS_MIN, FPS_MAX),
        _ => FPS_UNCAPPED,
    }
}

/// The cap a slider position sets: 1000 / FPS ms at the nearest step, or 0 (Unlocked) past the top.
pub fn slider_interval(fps: f32) -> Interval {
    if !fps.is_finite() || fps > FPS_MAX + FPS_STEP / 2.0 {
        return Interval::Ms(0.0);
    }
    let step = ((fps / FPS_STEP).round() * FPS_STEP).clamp(FPS_MIN, FPS_MAX);
    Interval::Ms(1000.0 / f64::from(step))
}

/// Whether the slider shows `interval` as it is: config.toml can give a cap off its steps (144 FPS), one past its
/// ends (50 ms) or the title's own timing, which the slider stands near but would change once moved.
pub fn slider_holds(interval: Interval) -> bool {
    same_interval(slider_interval(slider_fps(interval)), interval)
}

/// The name of a frame rate cap: "Unlocked", "60 FPS", or the config's own value when it is no whole FPS.
pub fn rate_name(interval: Interval) -> String {
    match interval {
        Interval::Title => "Title timing".to_owned(),
        Interval::Ms(ms) if ms <= 0.0 => "Unlocked".to_owned(),
        Interval::Ms(ms) => {
            let fps = (1000.0 / ms).round();
            if same_interval(Interval::Ms(1000.0 / fps), interval) { format!("{fps} FPS") } else { format!("{ms} ms") }
        }
    }
}

/// Milliseconds as the menu writes them to config.toml: 16.667, not 16.666666666666668.
pub fn written_ms(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

/// Two intervals the menu treats as the same row: a written 16.667 is the 60 FPS row.
pub fn same_interval(a: Interval, b: Interval) -> bool {
    match (a, b) {
        (Interval::Title, Interval::Title) => true,
        (Interval::Ms(a), Interval::Ms(b)) => (a - b).abs() < 0.001,
        _ => false,
    }
}

/// A menu row's values, with a label for each.
#[derive(Debug, Clone, PartialEq)]
pub struct Rows<T> {
    pub values: Vec<T>,
    pub labels: Vec<String>,
}

impl<T: Copy> Rows<T> {
    /// The row of `value`.
    pub fn index(&self, value: T, same: impl Fn(T, T) -> bool) -> usize {
        self.values.iter().position(|&row| same(row, value)).unwrap_or(0)
    }

    /// The value of row `index`, or the first row's.
    pub fn value(&self, index: i32) -> T {
        let at = usize::try_from(index).unwrap_or(0);
        self.values.get(at).or(self.values.first()).copied().expect("a menu row list is never empty")
    }

    pub fn last(&self) -> i32 {
        i32::try_from(self.values.len().saturating_sub(1)).unwrap_or(0)
    }
}

/// The output rows: the menu's sizes, then None (the config's default, the title's own choice of size), then each
/// of `configs` (the run's value, and what a reset goes back to) as a row of its own when it is none of those.
pub fn output_rows(configs: &[Option<Output>]) -> Rows<Option<Output>> {
    let mut values: Vec<Option<Output>> = OUTPUTS.iter().map(|&(output, _)| Some(output)).collect();
    let mut labels: Vec<String> = OUTPUTS.iter().map(|&(_, label)| label.to_owned()).collect();
    values.push(None);
    labels.push("Default".to_owned());
    for &config in configs {
        if let Some(output) = config
            && !values.contains(&config)
        {
            values.push(config);
            labels.push(output.to_string());
        }
    }
    Rows { values, labels }
}

pub fn fps(ms: f64) -> String {
    let ms = RATES
        .into_iter()
        .map(|(_, preset)| preset)
        .find(|&preset| same_interval(Interval::Ms(preset), Interval::Ms(ms)))
        .unwrap_or(ms);
    let rate = if ms == 0.0 { 0.0 } else { 1000.0 / ms };
    if rate.round() > 0.0 && same_interval(Interval::Ms(ms), Interval::Ms(1000.0 / rate.round())) {
        return format!("{rate:.0}");
    }
    format!("{rate:.3}").trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Whether `picked` waits for the next launch in a run that booted with `booted`. The title's own timing cannot
/// come back mid-run once the boot patched the title's rate to our cap, so this run keeps the cap; every cap of
/// ours applies live.
pub fn rate_waits_for_restart(picked: Interval, booted: Interval) -> bool {
    matches!((picked, booted), (Interval::Title, Interval::Ms(_)))
}

pub fn output_index(rows: &Rows<Option<Output>>, output: Option<Output>) -> usize {
    rows.index(output, |a, b| a == b)
}

/// The rate the title's own setting is told for `interval`: 60, 45 or 30 when the cap is one of those, else 0
/// (none). None leaves the title's setting as it booted.
pub fn title_rate(interval: Interval) -> Option<u32> {
    match interval {
        Interval::Title => None,
        Interval::Ms(ms) if ms <= 0.0 => Some(0),
        Interval::Ms(ms) => Some(match (1000.0 / ms).round() as u32 {
            rate @ (30 | 45 | 60) => rate,
            _ => 0,
        }),
    }
}

/// The menu's upscaler backend for the config's upscaler.
pub fn backend_of(upscaler: Upscaler) -> UpscalerBackend {
    match upscaler {
        Upscaler::Dlss => UpscalerBackend::Dlss,
        Upscaler::Xess => UpscalerBackend::XeSS,
        Upscaler::Title => UpscalerBackend::BuiltIn,
        Upscaler::Fsr4 => UpscalerBackend::Fsr4,
        Upscaler::Fsr3 => UpscalerBackend::Fsr3,
        Upscaler::Off => UpscalerBackend::Native,
    }
}

/// The config's upscaler for a menu backend. None for backends the config has no value for.
pub fn upscaler_of(backend: UpscalerBackend) -> Option<Upscaler> {
    match backend {
        UpscalerBackend::BuiltIn => Some(Upscaler::Title),
        UpscalerBackend::Fsr4 => Some(Upscaler::Fsr4),
        UpscalerBackend::Fsr3 => Some(Upscaler::Fsr3),
        UpscalerBackend::Native => Some(Upscaler::Off),
        UpscalerBackend::Dlss => Some(Upscaler::Dlss),
        UpscalerBackend::XeSS => Some(Upscaler::Xess),
        UpscalerBackend::Sgsr2 => None,
    }
}

pub fn quality_index(quality: Fsr4Preset) -> i32 {
    Fsr4Preset::ALL.iter().position(|&row| row == quality).map_or(2, |at| at as i32)
}

pub fn quality_of(index: i32) -> Fsr4Preset {
    Fsr4Preset::ALL[usize::try_from(index).unwrap_or(0).min(Fsr4Preset::ALL.len() - 1)]
}

/// What a pause-menu ini from before the menu shared these settings held for them, as config keys and values.
/// Only the keys it sets: its `frame_rate_preset` and `output_res_preset` count the rows the menu had then.
pub fn from_old_ini(text: &str) -> Vec<(&'static str, toml::Value)> {
    const OLD_RATES: [f64; 9] =
        [0.0, 1000.0 / 240.0, 1000.0 / 144.0, 1000.0 / 120.0, 1000.0 / 90.0, 1000.0 / 75.0, 1000.0 / 60.0, 1000.0 / 45.0, 1000.0 / 30.0];
    let mut found = Vec::new();
    let mut quality = None;
    let mut upscaler = None;
    for (key, value) in super::config::entries(text) {
        let number = value.parse::<i32>().ok();
        match key {
            "window_mode" => {
                if let Some(mode) = number {
                    found.push((FULLSCREEN, toml::Value::Boolean(mode != 1)));
                }
            }
            "output_res_preset" => {
                if let Some((output, _)) = number.and_then(|at| OUTPUTS.get(usize::try_from(at).ok()?)) {
                    found.push((OUTPUT, toml::Value::String(output.to_string())));
                }
            }
            "frame_rate_preset" => {
                if let Some(&ms) = number.and_then(|at| OLD_RATES.get(usize::try_from(at).ok()?)) {
                    found.push((FRAME_INTERVAL, toml::Value::Float(written_ms(ms))));
                }
            }
            "vsync_enabled" => {
                if let Some(on) = super::config::parse_bool(value) {
                    found.push((VSYNC, toml::Value::Boolean(on)));
                }
            }
            "upscaler_backend" => upscaler = number.map(UpscalerBackend::from_i32).and_then(upscaler_of),
            "upscaler_quality" => quality = number.filter(|at| (0..6).contains(at)).map(quality_of),
            _ => {}
        }
    }
    if let Some(upscaler) = upscaler {
        found.push((UPSCALER, toml::Value::String(pengvin_core::config::name(&upscaler))));
        if upscaler != Upscaler::Off
            && let Some(quality) = quality
        {
            found.push((UPSCALER_QUALITY, toml::Value::String(quality.name().to_owned())));
        }
    }
    found
}

/// Whether a line of the pause-menu ini sets one of the keys the config now holds. The ini's frame generation,
/// HDR and Anti-Lag 2 keys are among them but `from_old_ini` gives none of their values: nothing ever applied
/// them, the config's keys were what ran.
pub fn is_old_ini_line(line: &str) -> bool {
    const OLD: [&str; 9] = [
        "window_mode",
        "output_res_preset",
        "frame_rate_preset",
        "vsync_enabled",
        "upscaler_backend",
        "upscaler_quality",
        "frame_gen_backend",
        "hdr_mode",
        "amd_antilag",
    ];
    super::config::entries(line).any(|(key, _)| OLD.contains(&key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_value_the_menu_has_no_row_for_gets_a_row_of_its_own() {
        let cases = [
            ("a preset size", Some(Output::Size(2560, 1440)), 10, 4),
            ("the monitor", Some(Output::Monitor), 10, 0),
            ("a size the menu lacks", Some(Output::Size(5120, 1440)), 11, 10),
            ("the title's modes, the default", None, 10, 9),
        ];
        for (name, config, rows, at) in cases {
            let list = output_rows(&[config]);
            assert_eq!(list.values.len(), rows, "case {name}: rows");
            assert_eq!(output_index(&list, config), at, "case {name}: row");
            assert_eq!(list.value(at as i32), config, "case {name}: the row gives the config's value back");
            assert!(list.values.contains(&None), "case {name}: the default has a row, so a reset can show it");
        }
    }

    #[test]
    fn the_frame_rate_slider_stands_at_the_cap_it_sets() {
        let cases = [
            ("the config's default 10 ms", Interval::Ms(10.0), 100.0, true),
            ("60 FPS written to 3 places", Interval::Ms(16.667), 60.0, true),
            ("40 FPS, which the list lacked", Interval::Ms(25.0), 40.0, true),
            ("144 FPS, between steps", Interval::Ms(6.944), 144.0, false),
            ("the bottom", Interval::Ms(1000.0 / 30.0), 30.0, true),
            ("the top", Interval::Ms(4.167), 240.0, true),
            ("uncapped", Interval::Ms(0.0), FPS_UNCAPPED, true),
            ("a cap off the steps", Interval::Ms(12.3), 81.0, false),
            ("a cap under the bottom", Interval::Ms(50.0), 30.0, false),
            ("a cap over the top", Interval::Ms(2.0), 240.0, false),
            ("the title's own timing", Interval::Title, FPS_UNCAPPED, false),
        ];
        for (name, interval, fps, holds) in cases {
            assert_eq!(slider_fps(interval), fps, "case {name}: position");
            assert_eq!(slider_holds(interval), holds, "case {name}: the position sets the same cap");
        }
    }

    #[test]
    fn a_slider_position_sets_the_cap_of_its_whole_fps() {
        let cases = [
            ("the bottom", 30.0, Interval::Ms(1000.0 / 30.0)),
            ("between steps", 58.0, Interval::Ms(1000.0 / 60.0)),
            ("a step on from 144", 149.0, Interval::Ms(1000.0 / 150.0)),
            ("the top", 240.0, Interval::Ms(1000.0 / 240.0)),
            ("past the top", FPS_UNCAPPED, Interval::Ms(0.0)),
            ("under the bottom", 10.0, Interval::Ms(1000.0 / 30.0)),
        ];
        for (name, fps, want) in cases {
            assert!(same_interval(slider_interval(fps), want), "case {name}: {:?}", slider_interval(fps));
        }
    }

    #[test]
    fn a_cap_is_named_in_fps_only_when_it_is_a_whole_fps() {
        let cases = [
            ("written 60", Interval::Ms(16.667), "60 FPS"),
            ("40", Interval::Ms(25.0), "40 FPS"),
            ("uncapped", Interval::Ms(0.0), "Unlocked"),
            ("off the steps", Interval::Ms(12.3), "12.3 ms"),
            ("title timing", Interval::Title, "Title timing"),
        ];
        for (name, interval, want) in cases {
            assert_eq!(rate_name(interval), want, "case {name}");
        }
    }

    #[test]
    fn what_a_reset_goes_back_to_has_a_row_even_when_the_run_does_not_use_it() {
        // A profile picks a preset; the file's top, which a reset goes back to, has a value the menu lacks.
        let outputs = output_rows(&[Some(Output::Size(1920, 1080)), Some(Output::Size(5120, 1440))]);
        let at = output_index(&outputs, Some(Output::Size(5120, 1440)));
        assert_eq!(outputs.value(at as i32), Some(Output::Size(5120, 1440)), "the top's output has its row");
        assert_eq!(outputs.labels[at], "5120x1440");
    }

    #[test]
    fn only_the_titles_timing_in_a_run_that_booted_with_a_cap_waits_for_a_restart() {
        let cases = [
            ("title timing, booted with a cap", Interval::Title, Interval::Ms(10.0), true),
            ("title timing, booted with it", Interval::Title, Interval::Title, false),
            ("a cap, booted with title timing", Interval::Ms(16.667), Interval::Title, false),
            ("another cap", Interval::Ms(0.0), Interval::Ms(10.0), false),
        ];
        for (name, picked, booted, waits) in cases {
            assert_eq!(rate_waits_for_restart(picked, booted), waits, "case {name}");
        }
    }

    #[test]
    fn the_title_is_told_its_own_rate_only_for_the_caps_it_has() {
        let cases = [
            ("60", Interval::Ms(1000.0 / 60.0), Some(60)),
            ("45", Interval::Ms(1000.0 / 45.0), Some(45)),
            ("30", Interval::Ms(1000.0 / 30.0), Some(30)),
            ("100 has no title setting", Interval::Ms(10.0), Some(0)),
            ("uncapped", Interval::Ms(0.0), Some(0)),
            ("title timing keeps the boot value", Interval::Title, None),
        ];
        for (name, interval, want) in cases {
            assert_eq!(title_rate(interval), want, "case {name}");
        }
    }

    #[test]
    fn every_config_upscaler_has_its_own_menu_backend() {
        let cases = [
            (Upscaler::Dlss, UpscalerBackend::Dlss),
            (Upscaler::Xess, UpscalerBackend::XeSS),
            (Upscaler::Title, UpscalerBackend::BuiltIn),
            (Upscaler::Fsr4, UpscalerBackend::Fsr4),
            (Upscaler::Fsr3, UpscalerBackend::Fsr3),
            (Upscaler::Off, UpscalerBackend::Native),
        ];
        for (upscaler, backend) in cases {
            assert_eq!(backend_of(upscaler), backend, "{upscaler:?}");
            assert_eq!(upscaler_of(backend), Some(upscaler), "{backend:?}");
        }
        for backend in [UpscalerBackend::Sgsr2] {
            assert_eq!(upscaler_of(backend), None, "{backend:?} has no config value");
        }
    }

    #[test]
    fn frame_generation_hdr_rows_read_back_as_the_config_value() {
        for on in [false, true] {
            assert_eq!(frame_generation_of(fg_backend_of(on)), Some(on), "frame generation {on}");
            assert_eq!(hdr_of(hdr_mode_of(on)), Some(on), "hdr {on}");
        }
        let cases = [("ANR FG", 2, None), ("DLSS-G", 3, None), ("off", 0, Some(false)), ("AMD", 1, Some(true))];
        for (name, backend, want) in cases {
            assert_eq!(frame_generation_of(backend), want, "case {name}");
        }
        assert_eq!(hdr_of(0), None, "Auto (row 0) takes the key out");
    }

    #[test]
    fn the_performance_overlay_rows_step_through_every_level_and_corner_and_read_back_as_the_config_value() {
        let levels: Vec<Level> = (0..Level::ALL.len() as i32).map(perf_hud_of).collect();
        assert_eq!(levels, Level::ALL, "the level row steps in F3's order");
        let corners: Vec<Corner> = (0..Corner::ALL.len() as i32).map(perf_hud_corner_of).collect();
        assert_eq!(corners, Corner::ALL, "the corner row offers each corner once");
        for level in Level::ALL {
            assert_eq!(perf_hud_of(perf_hud_index(level)), level, "{level:?} reads back");
        }
        for corner in Corner::ALL {
            assert_eq!(perf_hud_corner_of(perf_hud_corner_index(corner)), corner, "{corner:?} reads back");
        }
        let cases = [
            ("below the first row", -1, Level::Off, Corner::TopLeft),
            ("past the last row", 99, Level::Ultra, Corner::BottomRight),
        ];
        for (name, index, level, corner) in cases {
            assert_eq!((perf_hud_of(index), perf_hud_corner_of(index)), (level, corner), "case {name}");
        }
    }

    #[test]
    fn the_low_latency_row_offers_anti_lag_2_only_on_a_card_that_has_it_and_reads_back_as_the_config_value() {
        // (case, the card offers Anti-Lag 2, the choices the row steps through)
        let cases = [
            ("a card with Anti-Lag 2", true, vec![FrameStart::Off, FrameStart::PresentTimed, FrameStart::AntiLag]),
            ("a card without", false, vec![FrameStart::Off, FrameStart::PresentTimed]),
        ];
        for (name, offered, want) in cases {
            let rows: Vec<FrameStart> = (0..=frame_start_last(offered)).map(frame_start_of).collect();
            assert_eq!(rows, want, "case {name}");
            for start in rows {
                assert_eq!(frame_start_of(frame_start_index(start)), start, "case {name}: {start:?} reads back");
            }
        }
    }

    #[test]
    fn an_old_ini_gives_the_values_that_were_in_effect() {
        let text = "window_mode = 1\noutput_res_preset = 4\nframe_rate_preset = 6\nvsync_enabled = 0\n\
                    upscaler_backend = 3\nupscaler_quality = 3\ngamma = 15\n";
        let found = from_old_ini(text);
        let get = |key| found.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
        assert_eq!(get(FULLSCREEN), Some(toml::Value::Boolean(false)), "window_mode 1 is windowed");
        assert_eq!(get(OUTPUT), Some(toml::Value::String("2560x1440".into())), "output row 4");
        assert_eq!(get(FRAME_INTERVAL), Some(toml::Value::Float(16.667)), "old row 6 was 60 FPS, not today's row 6");
        assert_eq!(get(VSYNC), Some(toml::Value::Boolean(false)));
        assert_eq!(get(UPSCALER), Some(toml::Value::String("fsr4".into())));
        assert_eq!(get(UPSCALER_QUALITY), Some(toml::Value::String("balanced".into())));
        assert_eq!(found.len(), 6, "gamma stays the menu's: {found:?}");
        let inert = from_old_ini("frame_gen_backend = 1\nhdr_mode = 2\namd_antilag = 1\n");
        assert!(inert.is_empty(), "values nothing applied are not moved: {inert:?}");
    }

    #[test]
    fn an_old_ini_without_the_window_and_pacing_keys_gives_none_of_them() {
        let found = from_old_ini("upscaler_backend = 0\nupscaler_quality = 2\n");
        let keys: Vec<&str> = found.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, [UPSCALER], "off carries no quality, and keys the ini never saved stay unset");
    }

    #[test]
    fn only_the_shared_keys_count_as_old_ini_lines() {
        let cases = [
            ("window_mode = 0", true),
            ("upscaler_quality = 2", true),
            ("gamma = 15", false),
            ("// window_mode = 0", false),
            ("fov_scale = 1.00", false),
            ("hdr_mode = 0", true),
            ("frame_gen_mode = 0", false),
        ];
        for (line, want) in cases {
            assert_eq!(is_old_ini_line(line), want, "case {line}");
        }
    }
}
