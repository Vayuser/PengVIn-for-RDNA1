use std::collections::BTreeMap;
use std::ffi::OsString;

use pengvin_core::config::{Entry, Source};
use pengvin_loader::resolution::{Fsr4Preset, Output, RenderScale, Upscaler};
use pengvin_loader::script_hook::{
    BENCHMARK_CLOCK, BENCHMARK_INVINCIBLE, BENCHMARK_MAX_WANTED_LEVEL, BENCHMARK_WEATHER,
    benchmark_title_build_id,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Error, MesaPinReport, Provenance, RadvLibrary, RunId};
use crate::run::driver::{self, ActiveRadv, Driver, Gpu};
use crate::settings::{Decided, Family, FrameGeneration, Resolved, Settings};

const PCI_IDS: [&str; 2] = ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"];
const MAX_FACT: usize = 120;
const AMD: u32 = 0x1002;
const NVIDIA: u32 = 0x10de;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub(crate) enum MenuGraphics {
    Disabled,
    Enabled {
        aspect: i32,
        /// The old Player FOV Scale; recorded by runs before the per-camera FOV rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fov_scale: Option<f32>,
        /// The FOV rows (third person on foot, in a vehicle, first person on foot, in a vehicle): horizontal degrees
        /// at 16:9, 0 = the title's own. None while every row is at Game default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fov_degrees: Option<[u32; 4]>,
        hud_scale: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimap_zoom: Option<i32>,
        gamma: Option<f32>,
        taa: Option<i32>,
        motion_blur: Option<bool>,
        blur_scale: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view_distance: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree_lod_distance: Option<f32>,
        vignette: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        heat_haze: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colour_filter: Option<bool>,
        depth_of_field: bool,
        /// The live graphics rows (Texture Detail, Ray Tracing with its parts off, the geometry rows); exports from
        /// before them have none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        texture_detail: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ray_tracing: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ray_tracing_parts_off: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        geometry: Option<[i32; 3]>,
    },
}

impl MenuGraphics {
    pub fn current() -> Self {
        use crate::pengvin_menu::{self, config};
        if !pengvin_menu::enabled() { return Self::Disabled; }
        let boot = pengvin_menu::boot_state();
        let fields = config::overrides();
        Self::Enabled {
            aspect: boot.map_or_else(config::aspect_ratio, |b| b.aspect),
            fov_scale: None,
            fov_degrees: {
                use crate::pengvin_menu::gameplay_fov::Cam;
                let rows = Cam::ALL.map(config::fov_degrees);
                rows.iter().any(|&d| d != 0).then_some(rows)
            },
            hud_scale: boot.filter(|b| b.use_vi_ultrawide).map_or_else(config::hud_scale, |b| b.hud_scale),
            minimap_zoom: (pengvin_menu::hook::minimap_zoom_available() && config::minimap_zoom() != config::DEFAULT_MINIMAP_ZOOM)
                .then(config::minimap_zoom),
            gamma: (fields & config::GAMMA != 0).then(config::gamma),
            taa: (fields & config::TAA != 0).then(config::title_taa_mode),
            motion_blur: (fields & config::BLUR != 0).then(config::motion_blur),
            // Changed on the page this run: config.toml's graphics keys give what the run launched with.
            view_distance: (fields & config::LOD != 0).then(config::lod_scale),
            blur_scale: (fields & config::BLUR_SCALE != 0).then(config::motion_blur_scale),
            tree_lod_distance: (crate::tree_lod::available() && config::tree_lod_distance() != crate::tree_lod::DEFAULT)
                .then(config::tree_lod_distance),
            vignette: config::vignette(),
            heat_haze: crate::heat_haze::available().then(crate::heat_haze::enabled),
            colour_filter: Some(config::colour_filter()),
            depth_of_field: crate::title::depth_of_field_active(),
            texture_detail: Some(config::texture_detail()),
            ray_tracing: Some(config::ray_tracing()),
            ray_tracing_parts_off: Some(crate::settings::parts_off(config::ray_tracing_mode(), [0, 1, 2].map(config::ray_traced))),
            // Detail and grass distance are graphics keys now: their rows stay at 0, Full.
            geometry: Some([0, 0, config::small_objects()]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) menu: Option<MenuGraphics>,
    run_id: RunId,
    env: BTreeMap<String, Value>,
    dropped_env: usize,
    settings: BTreeMap<String, Setting>,
    dropped_settings: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conditions: Option<LaunchConditions>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchConditions {
    clock: String,
    weather: String,
    max_wanted_level: i32,
    invincible: bool,
}

impl LaunchConditions {
    fn fixed() -> Self {
        let (hour, minute) = BENCHMARK_CLOCK;
        Self {
            clock: format!("{hour:02}:{minute:02}:00"),
            weather: BENCHMARK_WEATHER.into(),
            max_wanted_level: BENCHMARK_MAX_WANTED_LEVEL,
            invincible: BENCHMARK_INVINCIBLE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Setting {
    origin: Origin,
    value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    Default,
    File,
    Menu,
    Profile,
    Flag,
}

impl From<Source> for Origin {
    fn from(source: Source) -> Self {
        match source {
            Source::Default => Self::Default,
            Source::File => Self::File,
            Source::Profile(_) => Self::Profile,
            Source::Flag(_) => Self::Flag,
        }
    }
}

impl LaunchSnapshot {
    pub(crate) fn belongs_to(&self, run_id: &RunId) -> bool {
        self.run_id == *run_id
    }

    pub(crate) fn is_shareable(&self) -> bool {
        self.conditions
            .as_ref()
            .is_none_or(|conditions| *conditions == LaunchConditions::fixed())
            && self
                .env
                .iter()
                .all(|(key, value)| env_rule(key).is_some_and(|rule| rule.accepts(value)))
            && self.settings.iter().all(|(key, setting)| rules(key).any(|rule| rule.accepts(&setting.value)))
    }
}

/// Pass the same inherited-variable filter used to remove driver overrides at child spawn.
pub(crate) fn snapshot(
    run_id: RunId,
    resolved: &Resolved,
    decided: &Decided,
    title_overrides: &BTreeMap<String, String>,
    driver_variable: impl Fn(&str) -> bool,
) -> LaunchSnapshot {
    let env = launch_env(std::env::vars_os(), title_overrides, driver_variable);
    sanitize_snapshot(run_id, env, decided.ran(resolved.entries()))
}

fn launch_env(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    title_overrides: &BTreeMap<String, String>,
    driver_variable: impl Fn(&str) -> bool,
) -> BTreeMap<OsString, OsString> {
    let mut env: BTreeMap<_, _> = inherited
        .into_iter()
        .filter(|(key, _)| !key.to_str().is_some_and(&driver_variable))
        .collect();
    env.extend(
        title_overrides
            .iter()
            .map(|(key, value)| (key.into(), value.into())),
    );
    env
}

pub(crate) fn sanitize_snapshot(
    run_id: RunId,
    env: impl IntoIterator<Item = (OsString, OsString)>,
    settings: impl IntoIterator<Item = Entry>,
) -> LaunchSnapshot {
    let mut result = LaunchSnapshot {
        menu: None,
        run_id,
        env: BTreeMap::new(),
        dropped_env: 0,
        settings: BTreeMap::new(),
        dropped_settings: 0,
        conditions: Some(LaunchConditions::fixed()),
    };
    for (key, value) in env {
        if let Some((key, value)) = key.to_str().and_then(|key| {
            let value = env_rule(key)?.parse_env(value.to_str()?)?;
            Some((key, value))
        }) {
            result.env.insert(key.to_owned(), value);
        } else {
            result.dropped_env += 1;
        }
    }
    for entry in settings {
        if entry.value.is_none() && entry.key.starts_with("graphics.") {
            continue;
        }
        let value = rules(&entry.key).find_map(|rule| rule.setting(entry.value.clone()));
        if let Some(value) = value {
            result.settings.insert(
                entry.key,
                Setting {
                    origin: entry.source.into(),
                    value,
                },
            );
        } else {
            result.dropped_settings += 1;
        }
    }
    result
}

#[derive(Clone, Copy)]
enum Rule {
    Bool,
    Unsigned,
    Size,
    Number,
    OptionalNumber,
    Choice(&'static [&'static str]),
    ChoiceOrSwitch(&'static [&'static str]),
    Graphic(fn(&Value) -> bool),
    Flags(&'static [&'static str]),
    Interval,
    Output,
    Vulkan,
    Path,
    Experiment,
    Shaped(&'static pengvin_core::config::Shape),
}

impl Rule {
    fn parse_env(self, text: &str) -> Option<Value> {
        let value = match self {
            Self::Bool => Value::Bool(match text {
                "0" => false,
                "1" => true,
                _ => return None,
            }),
            Self::Unsigned if text.bytes().all(|byte| byte.is_ascii_digit()) => {
                Value::from(text.parse::<u64>().ok()?)
            }
            Self::Size => {
                let (count, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
                let (digits, scale) = match unit {
                    "K" | "k" => (count, 1 << 10),
                    "M" | "m" => (count, 1 << 20),
                    "G" | "g" => (count, 1 << 30),
                    _ if text.bytes().all(|byte| byte.is_ascii_digit()) => (text, 1 << 30),
                    _ => return None,
                };
                if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                let bytes = digits.parse::<u64>().ok()?.checked_mul(scale)?;
                Value::from(if bytes == 0 { 1 << 30 } else { bytes })
            }
            Self::Choice(_) | Self::ChoiceOrSwitch(_) => Value::from(text),
            Self::Flags(_) => Value::Array(text.split(',').map(Value::from).collect()),
            _ => return None,
        };
        self.accepts(&value).then_some(value)
    }

    fn setting(self, value: Option<toml::Value>) -> Option<Value> {
        let value = match (self, value) {
            (Self::Path | Self::Shaped(pengvin_core::config::Shape::Path), value) => path_state(value.is_some()),
            (Self::Vulkan, Some(toml::Value::Table(mut table))) => {
                serde_json::json!({
                    "family": table.remove("family")?.as_str()?,
                    "icd": path_state(table.contains_key("icd")),
                })
            }
            (_, Some(value)) => serde_json::to_value(value).ok()?,
            (_, None) => Value::Null,
        };
        self.accepts(&value).then_some(value)
    }

    fn accepts(self, value: &Value) -> bool {
        let choice = |allowed: &[&str]| value.as_str().is_some_and(|text| allowed.contains(&text));
        match self {
            Self::Bool => value.is_boolean(),
            Self::Unsigned | Self::Size => value.as_u64().is_some(),
            Self::Number => value.is_number(),
            Self::OptionalNumber => value.is_null() || value.is_number(),
            Self::Choice(allowed) => choice(allowed),
            Self::ChoiceOrSwitch(allowed) => value.is_boolean() || choice(allowed),
            Self::Graphic(check) => (value.is_string() || value.is_boolean() || value.is_number()) && check(value),
            Self::Flags(allowed) => value.as_array().is_some_and(|flags| {
                !flags.is_empty()
                    && flags.len() <= allowed.len()
                    && flags.iter().enumerate().all(|(index, flag)| {
                        flag.as_str().is_some_and(|text| allowed.contains(&text))
                            && !flags[..index].contains(flag)
                    })
            }),
            Self::Interval => value.is_number() || choice(&["title"]),
            Self::Output => {
                value.is_null()
                    || value.as_str().is_some_and(|text| {
                        if text == "monitor" {
                            return true;
                        }
                        text.split_once('x').is_some_and(|(width, height)| {
                            width
                                .parse()
                                .ok()
                                .zip(height.parse().ok())
                                .is_some_and(|(w, h)| {
                                    Output::size(w, h)
                                        .is_ok_and(|output| output.to_string() == text)
                                })
                        })
                    })
            }
            Self::Vulkan => {
                choice(&["auto", "radv", "host"])
                    || value.as_object().is_some_and(|map| {
                        map.len() == 2
                            && map.get("family").is_some_and(|value| {
                                Self::Choice(&["radv", "nvidia"]).accepts(value)
                            })
                            && map
                                .get("icd")
                                .is_some_and(|value| Self::Path.accepts(value))
                    })
            }
            Self::Path => choice(&["set", "unset"]),
            Self::Experiment => {
                value.is_null()
                    || value.is_boolean()
                    || value.is_number()
                    || serde_json::from_value::<crate::settings::Switch>(value.clone()).is_ok()
            }
            Self::Shaped(shape) => match shape {
                pengvin_core::config::Shape::Switch => value.is_boolean(),
                pengvin_core::config::Shape::Choice { options, open: false } => {
                    value.as_str().is_some_and(|text| options.iter().any(|option| option.value.as_str() == Some(text)))
                }
                pengvin_core::config::Shape::Path => choice(&["set", "unset"]),
                _ => false,
            },
        }
    }
}

fn path_state(set: bool) -> Value {
    Value::from(if set { "set" } else { "unset" })
}

fn env_rule(key: &str) -> Option<Rule> {
    Some(match key {
        "DISABLE_LSFGVK"
        | "DISABLE_MANGOHUD"
        | "MANGOHUD"
        | "MESA_SHADER_CACHE_DISABLE"
        | "RADV_UM_STATS"
        | "SDL_JOYSTICK_DISABLE_UDEV"
        | "__GL_SHADER_DISK_CACHE"
        | "__GL_SHADER_DISK_CACHE_SKIP_CLEANUP" => Rule::Bool,
        "__GL_SHADER_DISK_CACHE_MAX_SIZE" | "__GL_SHADER_DISK_CACHE_SIZE" => Rule::Unsigned,
        "MESA_SHADER_CACHE_MAX_SIZE" => Rule::Size,
        "RADV_DEBUG" => Rule::Flags(&["nocache", "noibchaining", "nodcc"]),
        "RADV_EXPERIMENTAL" => Rule::Flags(&["transfer_queue"]),
        "RADV_PERFTEST" => Rule::Flags(&["localbos", "nosam", "sam"]),
        _ => return None,
    })
}

const QUALITIES: [&str; 6] = ["native", "ultra_quality", "quality", "balanced", "performance", "ultra_performance"];

fn rules(key: &str) -> impl Iterator<Item = Rule> {
    [setting_rule(key), retired_rule(key)].into_iter().flatten()
}

fn retired_rule(key: &str) -> Option<Rule> {
    use crate::settings::retired::{self, Now};
    static SHAPES: std::sync::LazyLock<BTreeMap<String, pengvin_core::config::Shape>> = std::sync::LazyLock::new(|| {
        let mut entries = Vec::new();
        pengvin_core::config::Section::entries(&Settings::default(), "", &pengvin_core::config::Origins::default(), &mut entries);
        entries.into_iter().map(|entry| (entry.key, entry.shape)).collect()
    });
    // Exports from when these were folders carry "set" or "unset"; they stay readable.
    if matches!(key, "title.mod_menu" | "title.villain_wear") {
        return Some(Rule::Path);
    }
    match &retired::source(key)?.now {
        Now::Moved(from) => setting_rule(from),
        _ => SHAPES.get(key).map(Rule::Shaped),
    }
}

fn setting_rule(key: &str) -> Option<Rule> {
    Some(match key {
        "dev.draw_probe" | "game" | "paths.saves" | "paths.cache" | "paths.logs" | "paths.deps" | "title.dialog"
        | "display.hud_config" | "input.mouse_tune" | "dev.threads_log" | "title.mods" | "title.mod_menu_dir" | "title.villain_wear_dir"
        | "dev.script.route" | "dev.audio_capture" | "dev.title_set" | "dev.fg_capture" | "dev.upscaler_capture" => Rule::Path,
        "graphics.rt_local_shadow_fix" => Rule::Bool,
        "title.splash"
        | "title.menu"
        | "title.mod_menu"
        | "title.villain_wear"
        | "display.fullscreen"
        | "display.vsync"
        | "display.refresh_slots"
        | "display.frame_generation_guard"
        | "display.ray_regeneration"
        | "display.vignette"
        | "display.heat_haze"
        | "display.colour_filter"
        | "display.depth_of_field"
        | "display.fast_shaders"
        | "display.hud"
        | "display.hdr"
        | "display.load_ray_tracing"
        | "display.ray_traced_reflections"
        | "display.ray_traced_lighting"
        | "display.ray_traced_shadows"
        | "display.radiance_cache"
        | "audio.mute"
        | "run.warm_objects"
        | "run.rdna1_spread_slots"
        | "run.rdna1_adaptive_stock"
        | "run.rdna1_parallel_regions"
        | "run.rdna1_box_unroll"
        | "run.rdna1_box_keys"
        | "run.rdna1_reuse_batches"
        | "run.rdna1_stream_pushes"
        | "run.rdna1_compact_streams"
        | "profiling.ops"
        | "dev.arena"
        | "dev.shared_tables"
        | "dev.linear_readback"
        | "dev.marks"
        | "dev.compute_lanes"
        | "dev.lighting_first"
        | "dev.shadow_batch"
        | "dev.pager_vram"
        | "dev.slot2_demand"
        | "dev.recording_async_compute"
        | "dev.hold_watchdog"
        | "dev.dump_shared" => Rule::Bool,
        "profiling.sample_hz"
        | "profiling.deep_every"
        | "profiling.deep_slow_ms"
        | "profiling.bare_every" => Rule::Unsigned,
        "dev.lod_scale" | "dev.fsr_sharpness" => Rule::OptionalNumber,
        "dev.mip_bias" | "display.perf_hud_scale" | "display.perf_hud_background" | "display.fsr_sharpness" => Rule::Number,
        // Exports from before HDR10 passed through carry this key; they stay readable.
        "display.hdr_paper_white" => Rule::Number,
        "display.render_scale" | "display.hdr_peak" | "display.hdr_ui_white" | "display.perf_hud_alpha" | "dev.present_limit" | "dev.recording_threads" => {
            Rule::OptionalNumber
        }
        "display.dlss_preset" => Rule::Choice(&["e", "f", "j", "k", "l", "m"]),
        "display.ray_reconstruction" => Rule::Choice(&["off", "a", "b", "c", "d", "e", "f"]),
        "display.frame_generation" => Rule::ChoiceOrSwitch(&["off", "fsr", "lite", "full", "xefg", "apex_nr"]),
        "display.frame_generation_frames" => Rule::Unsigned,
        "display.dlss" => Rule::Choice(&["off", "m"]),
        "display.xefg" | "display.apex_nr" | "display.fsr_paced" | "run.rest" => Rule::Bool,
        "display.dlss_frame_generation" => Rule::Choice(&["off", "lite", "full"]),
        "display.dlss_frame_generation_frames" | "display.mfg_lean" | "display.mfg_decisive" => Rule::Unsigned,
        "dev.mod_menu" | "dev.asi" => Rule::Path,
        "dev.dlss_frame_generation_camera"
        | "dev.benchmark_allow_fg"
        | "dev.fg_capture_on_measured"
        | "dev.upscaler_capture_on_measured" => Rule::Bool,
        "dev.fg_capture_frames"
        | "dev.fg_capture_skip"
        | "dev.upscaler_capture_frames"
        | "dev.upscaler_capture_skip" => Rule::Unsigned,
        "display.frame_interval" => Rule::Interval,
        "display.output" => Rule::Output,
        "display.upscaler" => Rule::Choice(&["title", "fsr4", "fsr3", "dlss", "xess", "off"]),
        "display.frame_start" => Rule::Choice(&["off", "present_timed", "gpu_timed", "gpu_wait", "anti_lag"]),
        "display.frame_latency" => Rule::Unsigned,
        // Exports from before display.frame_start carry this key; they stay readable.
        "dev.anti_lag" => Rule::Bool,
        "display.upscaler_quality" => Rule::Choice(&QUALITIES),
        "display.fsr4_model" => Rule::Choice(&["auto", "fp8", "int8", "int8_rdna2", "lite"]),
        "display.ray_tracing" => Rule::Choice(&["on", "off", "custom"]),
        "display.texture_detail" => Rule::Choice(&["full", "half", "quarter"]),
        // Exports from before graphics.lod_scale and graphics.grass_lod carry these keys; they stay readable.
        "display.detail_distance" | "display.grass_distance" => Rule::Choice(&["full", "three_quarters", "half", "quarter"]),
        "display.small_objects" => Rule::Choice(&["default", "fewer", "fewest"]),
        "display.tree_lod_distance" | "display.minimap_zoom" => Rule::Unsigned,
        "display.hud_scale" => Rule::Number,
        "display.gamma" | "display.fov_third_person_foot" | "display.fov_third_person_vehicle"
        | "display.fov_first_person_foot" | "display.fov_first_person_vehicle" => Rule::OptionalNumber,
        "display.aspect_ratio" => Rule::Choice(&["auto", "16:9", "16:10", "21:9", "32:9", "4:3", "3:2"]),
        "display.anti_aliasing" => Rule::Choice(&["off", "taa", "taa2"]),
        // Exports from before display.upscaler name the upscaler by this key; they stay readable.
        "display.fsr4" => Rule::Choice(&[
            "off",
            "native",
            "ultra_quality",
            "quality",
            "balanced",
            "performance",
            "ultra_performance",
        ]),
        "display.perf_hud" => Rule::Choice(&["off", "mini", "fps", "frame", "full", "ultra"]),
        "display.perf_hud_corner" => Rule::Choice(&["top_left", "top_right", "bottom_left", "bottom_right"]),
        "driver.vulkan" => Rule::Vulkan,
        "run.precompile" => Rule::Choice(&["first", "all", "off"]),
        "title.console" => Rule::Choice(&["series-x", "series-s"]),
        "audio.speakers" => Rule::Choice(&["auto", "stereo", "5.1", "7.1"]),
        _ if key.starts_with("experiments.") => Rule::Experiment,
        "graphics.preset" => Rule::Graphic(|value| {
            <pengvin_loader::graphics_settings::Preset as serde::Deserialize>::deserialize(value).is_ok()
        }),
        _ => Rule::Graphic(pengvin_loader::graphics_settings::Graphics::member_check(key.strip_prefix("graphics.")?)?),
    })
}

pub(crate) fn collect(settings: &Resolved) -> Result<Provenance, Error> {
    let settings = &settings.settings;
    let cards = driver::gpus();
    let driver = Driver::choose(settings, &cards);
    let output = output_extent(settings);
    let secrets = identity_secrets();
    let fact = |text| fact(text, &secrets);
    let nvrm = (driver.family == Family::Nvidia)
        .then(driver::nvidia_version_text)
        .flatten();
    let active = driver::active_radv(settings, &driver);
    let (radv_library, mesa_pin) = radv_provenance(settings, active.as_ref());
    if let Some(warning) = &mesa_pin.warning {
        tracing::warn!(status = ?mesa_pin.status, warning = %warning, "benchmark Mesa patch pin");
    }
    Ok(Provenance {
        pengvin_revision: fact(Some(crate::revision::COMMIT.to_owned())),
        pengvin_dirty: dirty(),
        title_build_id: title_build_id(settings),
        cpu: fact(cpu_name(
            &std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default(),
        )),
        gpu: fact(gpu_name(title_gpu(&cards, &driver))),
        driver: driver_fact_with(&driver, active.as_ref(), &cards, nvrm.as_deref(), &secrets),
        kernel_release: fact(kernel_release()),
        cache: None,
        shader_object_cache: None,
        render_extent_px: render_extent(settings, output),
        output_extent_px: output,
        upscaler: settings.display.fidelityfx().preset().is_none().then(|| upscaler_name(&settings.display, None)),
        frame_generation: Some(frame_generation(settings)),
        radv_library,
        mesa_pin: Some(mesa_pin),
    })
}

/// The shareable RADV library identity and Mesa patch pin report for the active driver.
/// An external or system driver never receives the bundled Mesa pin.
fn radv_provenance(
    settings: &Settings,
    active: Option<&ActiveRadv>,
) -> (Option<RadvLibrary>, MesaPinReport) {
    let bundled = active.is_some_and(|active| active.bundled);
    let radv = active.map(|active| RadvLibrary {
        source: active.source,
        bundled: active.bundled,
        library: active.library_name(),
        build_id: active.build_id.clone(),
        path_id: active.path_id(),
    });
    let pin = crate::setup::mesa::Mesa::of(settings).pin_report(bundled);
    (radv, pin)
}

/// The shareable form of one host fact: printable, bounded, free of paths, its identity words removed.
fn fact(text: Option<String>, secrets: &[String]) -> Option<String> {
    let text = text.filter(|text| {
        !text.is_empty()
            && text.len() <= MAX_FACT
            && text.chars().all(|c| c.is_ascii_graphic() || c == ' ')
            && !text.contains(['/', '\\', '~', '@'])
    })?;
    let redacted = without_identity(&text, secrets);
    let redacted = merge_withheld(&redacted.split_whitespace().collect::<Vec<_>>().join(" "));
    let redacted = redacted.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '_' | '.' | ',' | ';' | ':')
    });
    redacted
        .chars()
        .any(|c| c.is_ascii_alphanumeric())
        .then(|| redacted.replace(WITHHELD, "[withheld]"))
}

const WITHHELD: char = '\0';

fn merge_withheld(text: &str) -> String {
    let mut merged = String::with_capacity(text.len());
    let mut gap = String::new();
    let mut after_withheld = false;
    for c in text.chars() {
        if c == WITHHELD {
            if !after_withheld {
                merged.push(c);
            }
            gap.clear();
            after_withheld = true;
        } else if after_withheld && !c.is_ascii_alphanumeric() {
            gap.push(c);
        } else {
            merged.push_str(&gap);
            gap.clear();
            merged.push(c);
            after_withheld = false;
        }
    }
    merged + &gap
}

/// Marks each whole-word, case-insensitive occurrence of a secret as withheld; `zen` in `zen1` stays.
fn without_identity(text: &str, secrets: &[String]) -> String {
    let mut text = text.to_owned();
    let mut secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
    // Longest first, so `arch.local` goes whole rather than leaving `.local` after `arch`.
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        loop {
            let lower = text.to_ascii_lowercase();
            let bytes = lower.as_bytes();
            let hit = lower.match_indices(secret).find(|&(start, _)| {
                (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
                    && bytes
                        .get(start + secret.len())
                        .is_none_or(|next| !next.is_ascii_alphanumeric())
            });
            match hit {
                Some((start, _)) => text.replace_range(start..start + secret.len(), &WITHHELD.to_string()),
                None => break,
            }
        }
    }
    text
}

fn identity_secrets() -> Vec<String> {
    let mut secrets: Vec<String> = ["USER", "LOGNAME", "HOSTNAME"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .collect();
    if let Ok(hostname) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        secrets.push(hostname);
    }
    let secrets: Vec<String> = secrets.into_iter().map(|text| text.trim().to_ascii_lowercase()).collect();
    let labels: Vec<String> = secrets
        .iter()
        .filter(|name| name.contains('.'))
        .flat_map(|name| name.split('.').map(str::to_owned))
        .collect();
    secrets
        .into_iter()
        .chain(labels)
        .filter(|text| !text.is_empty())
        .collect()
}

/// The build's dirty state, baked in beside the revision. Reading the tree here would describe an
/// install's source folder now, not the binary that ran, and a copied install has no tree at all.
fn dirty() -> Option<bool> {
    crate::revision::DIRTY
}

pub(crate) fn title_build_id(settings: &Settings) -> Option<String> {
    let game = settings.game.as_ref()?;
    let bytes = std::fs::read(game.join(crate::run::plan::GAME_EXE)).ok()?;
    let image = pengvin_pe::ImageInfo::parse(&bytes).ok()?;
    Some(benchmark_title_build_id(&image))
}

fn cpu_name(cpuinfo: &str) -> Option<String> {
    cpuinfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == "model name").then(|| {
            let value = value.trim();
            // Intel names carry a clock tail ("... CPU @ 3.70GHz"); the shareable fact filter
            // refuses `@`, and the clock is not part of the model.
            value.split(" @ ").next().unwrap_or(value).trim().replace(" w/ ", " with ")
        })
    })
}

fn kernel_release() -> Option<String> {
    Some(
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()?
            .trim()
            .to_owned(),
    )
}

fn title_gpu<'a>(cards: &'a [Gpu], driver: &Driver) -> Option<&'a Gpu> {
    let vendor = match driver.family {
        Family::Nvidia => NVIDIA,
        Family::Radv => AMD,
    };
    let family: Vec<&Gpu> = cards.iter().filter(|gpu| gpu.vendor == vendor).collect();
    let pool: Vec<&Gpu> = if family.is_empty() {
        cards.iter().collect()
    } else {
        family
    };
    pool.into_iter().max_by_key(|gpu| (gpu.boot, gpu.memory))
}

fn gpu_name(gpu: Option<&Gpu>) -> Option<String> {
    gpu_label(gpu, pci_table().as_deref())
}

fn pci_table() -> Option<String> {
    PCI_IDS.iter().find_map(|path| std::fs::read_to_string(path).ok())
}

fn gpu_label(gpu: Option<&Gpu>, table: Option<&str>) -> Option<String> {
    let gpu = gpu?;
    // An unreadable device line cannot be named.
    gpu_device(gpu)?;
    Some(gpu_model(gpu, table).unwrap_or_else(|| vendor_name(gpu.vendor).to_owned()))
}

/// The vendor and model as the PCI table names them, or `None` when the table lacks the device.
fn gpu_model(gpu: &Gpu, table: Option<&str>) -> Option<String> {
    let device = gpu_device(gpu)?;
    let model = table.and_then(|table| {
        pci_device_name(
            table,
            u16::try_from(gpu.vendor).ok()?,
            u16::try_from(device).ok()?,
        )
    });
    model.map(|model| format!("{} {model}", vendor_name(gpu.vendor)))
}

fn gpu_device(gpu: &Gpu) -> Option<u32> {
    u32::from_str_radix(gpu.device.trim().trim_start_matches("0x"), 16).ok()
}

fn vendor_name(vendor: u32) -> &'static str {
    match vendor {
        AMD => "AMD",
        NVIDIA => "NVIDIA",
        0x8086 => "Intel",
        _ => "PCI",
    }
}

fn pci_device_name(table: &str, vendor: u16, device: u16) -> Option<String> {
    let mut current = None;
    for line in table.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !line.starts_with('\t') {
            current = line
                .get(..4)
                .and_then(|id| u16::from_str_radix(id, 16).ok());
            continue;
        }
        if line.starts_with("\t\t") || current != Some(vendor) {
            continue;
        }
        if line
            .get(1..5)
            .and_then(|id| u16::from_str_radix(id, 16).ok())
            == Some(device)
        {
            return Some(model(line.get(5..)?.trim()));
        }
    }
    None
}

/// Hardware tables name several cards on one line, separated by slashes.
fn model(text: &str) -> String {
    text.chars()
        .map(|c| if c == '/' || c == '\\' { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The physical device the child opened, as Vulkan named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeviceReport {
    pub vendor: u32,
    pub device: u32,
    pub name: String,
}

fn reported_card<'a>(report: &DeviceReport, cards: &'a [Gpu]) -> Option<&'a Gpu> {
    cards
        .iter()
        .find(|gpu| gpu.vendor == report.vendor && gpu_device(gpu) == Some(report.device))
}

/// The device the title ran on, named like the pre-run scan names it, or as Vulkan named it when no card matches.
pub(crate) fn reported_gpu(report: &DeviceReport) -> Option<String> {
    let label = reported_name(report, &driver::gpus(), pci_table().as_deref());
    fact(Some(label), &identity_secrets())
}

/// The card the title opened, named as the pre-run scan names it, or as Vulkan named it when no
/// card matches or the PCI table does not know the model.
fn reported_name(report: &DeviceReport, cards: &[Gpu], table: Option<&str>) -> String {
    reported_card(report, cards)
        .and_then(|gpu| gpu_model(gpu, table))
        .unwrap_or_else(|| report.name.clone())
}

pub(super) fn driver_fact(
    driver: &Driver,
    cards: &[Gpu],
    nvrm: Option<&str>,
    secrets: &[String],
) -> Option<String> {
    let active = driver::active_radv(&Settings::default(), driver);
    driver_fact_with(driver, active.as_ref(), cards, nvrm, secrets)
}

fn driver_fact_with(
    driver: &Driver,
    active: Option<&ActiveRadv>,
    cards: &[Gpu],
    nvrm: Option<&str>,
    secrets: &[String],
) -> Option<String> {
    fact(driver_identity(driver, active, cards, nvrm), secrets)
}

fn driver_identity(
    driver: &Driver,
    active: Option<&ActiveRadv>,
    cards: &[Gpu],
    nvrm: Option<&str>,
) -> Option<String> {
    if driver.family == Family::Nvidia
        && let Some(nvrm) = nvrm
    {
        return nvidia_driver_identity(nvrm, cards);
    }
    let identity = match active {
        Some(active) => active
            .build_id
            .as_deref()
            .map(|build_id| format!("library {build_id}"))?,
        None => driver.icd_identity().ok()?,
    };
    if identity.contains(['/', '\\']) {
        return None;
    }
    if identity.starts_with("library ") {
        Some(format!(
            "{} {identity}",
            pengvin_core::config::name(&driver.family)
        ))
    } else {
        Some(identity)
    }
}

/// Projects NVIDIA's `/proc/driver/nvidia/version` banner onto a short, allowlisted driver
/// identity (family, numeric version, and validated PCI device/revision pairs) so build tags
/// and length never drop benchmark provenance.
fn nvidia_driver_identity(nvrm: &str, cards: &[Gpu]) -> Option<String> {
    let version = parse_nvidia_version(nvrm)?;
    let mut identity = format!("{} {version}", pengvin_core::config::name(&Family::Nvidia));
    let mut has_device = false;
    for gpu in cards.iter().filter(|gpu| gpu.vendor == NVIDIA) {
        let Some(device) = nvidia_device_pair(gpu) else {
            continue;
        };
        let sep = if has_device { ',' } else { ' ' };
        if identity.len() + 1 + device.len() > MAX_FACT {
            break;
        }
        identity.push(sep);
        identity.push_str(&device);
        has_device = true;
    }
    Some(identity)
}

fn parse_nvidia_version(nvrm: &str) -> Option<&str> {
    let line = nvrm
        .lines()
        .find_map(|line| line.strip_prefix("NVRM version:"))?
        .trim();
    let (prefix, suffix) = line.split_once("Kernel Module")?;
    if !prefix.starts_with("NVIDIA UNIX ")
        || !prefix.ends_with(char::is_whitespace)
        || !suffix.starts_with(char::is_whitespace)
        || !prefix.split_whitespace().all(is_nvrm_word)
    {
        return None;
    }
    let mut words = suffix.split_whitespace();
    let version = match words.next()? {
        "for" => {
            let arch = words.next()?;
            if !is_nvrm_word(arch) {
                return None;
            }
            words.next()?
        }
        token => token,
    };
    is_nvidia_version(version).then_some(version)
}

fn is_nvrm_word(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 16
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_nvidia_version(token: &str) -> bool {
    let mut parts = 0usize;
    for part in token.split('.') {
        if part.is_empty() || part.len() > 5 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        parts += 1;
    }
    (2..=4).contains(&parts)
}

fn nvidia_device_pair(gpu: &Gpu) -> Option<String> {
    let device = parse_hex_u16(&gpu.device)?;
    if gpu.revision.trim().is_empty() {
        return Some(format!("0x{device:04x}"));
    }
    let revision = parse_hex_u8(&gpu.revision)?;
    Some(format!("0x{device:04x}:0x{revision:02x}"))
}

fn parse_hex_u16(text: &str) -> Option<u16> {
    u16::from_str_radix(hex_digits(text)?, 16).ok()
}

fn parse_hex_u8(text: &str) -> Option<u8> {
    u8::from_str_radix(hex_digits(text)?, 16).ok()
}

fn hex_digits(text: &str) -> Option<&str> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit())).then_some(digits)
}

fn output_extent(settings: &Settings) -> Option<[u32; 2]> {
    let (width, height) = match settings.display.output {
        Some(Output::Size(width, height)) => (width, height),
        Some(Output::Monitor) | None => pengvin_loader::resolution::automatic_output().unwrap_or_else(pengvin_loader::resolution::default_output),
    };
    Some([width, height])
}

fn render_extent(settings: &Settings, output: Option<[u32; 2]>) -> Option<[u32; 2]> {
    let [width, height] = output?;
    Some(rendered(settings, (width, height), settings.display.fidelityfx().preset()).0)
}

/// Render extent and upscaler name; without FidelityFX the scale is the one the menu's boot patch writes.
pub(crate) fn rendered(settings: &Settings, output: (u32, u32), fidelityfx: Option<Fsr4Preset>) -> ([u32; 2], String) {
    let display = &settings.display;
    let own = || {
        display.own_scale().map_or_else(
            || match display.upscaler {
                Upscaler::Title if settings.title.menu => display.upscaler_quality.scale().clamp(0.5, 1.0),
                _ => 1.0,
            },
            RenderScale::get,
        )
    };
    let (width, height) = match fidelityfx {
        Some(preset) => pengvin_loader::resolution::fidelityfx_render_size(output, preset.scale()),
        None => pengvin_loader::resolution::render_size(output, own()),
    };
    ([width, height], upscaler_name(display, fidelityfx))
}

/// `fsr4:<quality>` or `fsr3:<quality>` when FidelityFX runs, `off` with no upscaler, `title` for the title's own.
fn upscaler_name(display: &crate::settings::Display, fidelityfx: Option<Fsr4Preset>) -> String {
    match (fidelityfx, display.upscaler) {
        (Some(preset), Upscaler::Dlss) => format!("{}:{}", display.ray_reconstruction.active().unwrap_or_else(|| display.dlss_preset.active()).tag(), preset.name()),
        (Some(preset), Upscaler::Xess) => format!("xess:{}", preset.name()),
        (Some(preset), Upscaler::Fsr3) => format!("fsr3:{}", preset.name()),
        (Some(preset), _) => format!("fsr4:{}", preset.name()),
        (None, Upscaler::Off) => "off".to_owned(),
        (None, _) => "title".to_owned(),
    }
}

pub(crate) fn frame_generation(settings: &Settings) -> bool {
    if settings.display.fidelityfx().preset().is_none() {
        return false;
    }
    match settings.display.frame_generation {
        FrameGeneration::Off => false,
        FrameGeneration::ApexNr => crate::setup::Step::ApexNr.installed(settings),
        FrameGeneration::Xefg => crate::setup::Step::Xefg.installed(settings),
        FrameGeneration::Lite | FrameGeneration::Full => pengvin_gpu::vk::dlssg::library_in(&settings.paths.dlssg()).is_some(),
        FrameGeneration::Fsr => settings.paths.fsr4().join(pengvin_hle::modules::fidelityfx::FRAMEGEN_DLL).is_file(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_core::config::Shape;

    fn entry(key: &str, value: Option<toml::Value>, source: Source) -> Entry {
        Entry {
            key: key.into(),
            value,
            source,
            title: String::new(),
            help: "",
            group: "",
            diagnostic: false,
            shape: Shape::Switch,
        }
    }

    #[test]
    fn every_choice_the_config_offers_is_a_valid_benchmark_value() {
        use pengvin_core::config::Setting;
        let cases = [
            ("display.perf_hud", pengvin_core::hud::Level::shape()),
            ("display.perf_hud_corner", pengvin_core::hud::Corner::shape()),
            ("audio.speakers", pengvin_hle::settings::Speakers::shape()),
        ];
        for (key, shape) in cases {
            let Shape::Choice { options, .. } = shape else {
                panic!("{key} is not a choice");
            };
            let rule = setting_rule(key).unwrap();
            for choice in options {
                let value = serde_json::to_value(&choice.value).unwrap();
                assert!(rule.accepts(&value), "a benchmark refuses {key} = {value}");
            }
        }
        let vw_rule = setting_rule("title.villain_wear").unwrap();
        assert_eq!(vw_rule.setting(Some(toml::Value::Boolean(true))), Some(Value::Bool(true)));
        assert_eq!(vw_rule.setting(Some(toml::Value::Boolean(false))), Some(Value::Bool(false)));
    }

    #[test]
    fn cpu_name_takes_the_first_model_name() {
        let cases = [
            (
                "processor\t: 0\nmodel name\t: AMD Ryzen 7 9800X3D 8-Core Processor\nmodel name\t: again\n",
                Some("AMD Ryzen 7 9800X3D 8-Core Processor"),
            ),
            (
                "processor\t: 0\nmodel name\t: Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz\n",
                Some("Intel(R) Core(TM) i7-8700K CPU"),
            ),
            ("processor\t: 0\ncpu model\t: ARMv8\n", None),
            ("", None),
        ];
        for (cpuinfo, want) in cases {
            assert_eq!(cpu_name(cpuinfo).as_deref(), want, "case {cpuinfo:?}");
        }
    }

    #[test]
    fn an_intel_model_name_survives_the_shareable_filter() {
        // Most Intel CPUs before the 12th generation name themselves with a clock tail at an `@`,
        // which the shareable fact filter refuses; the model alone is what the export may carry.
        let cpu = cpu_name("processor\t: 0\nmodel name\t: Intel(R) Core(TM) i5-10400 CPU @ 2.90GHz\n")
            .expect("the model name");
        assert_eq!(cpu, "Intel(R) Core(TM) i5-10400 CPU");
        assert_eq!(fact(Some(cpu), &[]).as_deref(), Some("Intel(R) Core(TM) i5-10400 CPU"));
    }

    #[test]
    fn pci_device_name_matches_the_device_and_skips_subsystems() {
        let table = "# comment\n1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t7550  Navi 48 [Radeon RX 9070/9070 XT/9070 GRE]\n\t\t1849 364e  A board\n\t7590  Navi 44\n10de  NVIDIA Corporation\n\t2684  AD102\n";
        assert_eq!(
            pci_device_name(table, 0x1002, 0x7550).as_deref(),
            Some("Navi 48 [Radeon RX 9070 9070 XT 9070 GRE]")
        );
        assert_eq!(
            pci_device_name(table, 0x10de, 0x2684).as_deref(),
            Some("AD102")
        );
        assert_eq!(
            pci_device_name(table, 0x1002, 0x7590).as_deref(),
            Some("Navi 44")
        );
        assert_eq!(pci_device_name(table, 0x1002, 0x0001), None);
    }

    #[test]
    fn render_extent_follows_the_title_alignment() {
        let cases = [
            (Fsr4Preset::NativeAA, (1920, 1080), [1920, 1080], [1920, 1080]),
            (Fsr4Preset::Quality, (3840, 2160), [2560, 1440], [2560, 1440]),
            (Fsr4Preset::Balanced, (3840, 2160), [2256, 1264], [2258, 1270]),
            (Fsr4Preset::Balanced, (1920, 1080), [1120, 624], [1128, 634]),
            (Fsr4Preset::Balanced, (3440, 1440), [2016, 832], [2016, 846]),
        ];
        for (quality, (width, height), external, own) in cases {
            for upscaler in [Upscaler::Fsr4, Upscaler::Fsr3, Upscaler::Dlss, Upscaler::Xess, Upscaler::Title] {
                let want = if upscaler == Upscaler::Title { own } else { external };
                let mut settings = Settings::default();
                settings.display.upscaler = upscaler;
                settings.display.upscaler_quality = quality;
                assert_eq!(
                    render_extent(&settings, Some([width, height])),
                    Some(want),
                    "case {upscaler:?} {quality:?} {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn the_reported_device_names_the_card_the_title_opened_on_an_igpu_and_dgpu_machine() {
        let card = |device: &str, boot: bool| Gpu {
            sysfs: std::path::PathBuf::from(format!("/sys/bus/pci/devices/{device}")),
            vendor: 0x1002,
            device: device.to_owned(),
            revision: "0xc0".into(),
            boot,
            memory: 0,
        };
        let igpu = card("0x15bf", true);
        let dgpu = card("0x7550", false);
        let table = "1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t15bf  Phoenix1\n\t7550  Navi 48 [Radeon RX 9070/9070 XT/9070 GRE]\n";
        let report = DeviceReport {
            vendor: 0x1002,
            device: 0x7550,
            name: "AMD Radeon RX 9070 XT (RADV GFX1201)".into(),
        };

        let cards = [igpu, dgpu];
        let opened = reported_card(&report, &cards).unwrap();
        assert!(!opened.boot, "the boot VGA integrated card is not the one opened");
        assert_eq!(
            gpu_label(Some(opened), Some(table)).as_deref(),
            Some("AMD Navi 48 [Radeon RX 9070 9070 XT 9070 GRE]"),
            "the reported device is named, not the boot VGA one"
        );
        let vendor_only = "1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\t15bf  Phoenix1\n";
        assert_eq!(
            reported_name(&report, &cards, Some(vendor_only)),
            report.name,
            "a model the PCI table does not know falls back to the Vulkan name, not the vendor alone"
        );
        assert_eq!(
            gpu_label(Some(opened), Some(vendor_only)).as_deref(),
            Some("AMD"),
            "the pre-run scan still names the vendor when the model is unknown"
        );
    }

    #[test]
    fn host_facts_preserve_model_names_and_reject_identity_and_paths() {
        let secrets = [
            "user",
            "bench-host",
            "arch",
            "a",
            "ryzen",
            "zen",
            "arch.local",
        ]
        .map(str::to_owned);
        // A secret that is also a hardware or kernel word costs that word, not the whole fact.
        let cases = [
            ("7.3.7-arch1-1", Some("7.3.7-arch1-1")),
            ("ARM Neoverse AArch64", Some("ARM Neoverse AArch64")),
            (
                "AMD Navi 48 [Radeon RX 9070 9070 XT]",
                Some("AMD Navi 48 [Radeon RX 9070 9070 XT]"),
            ),
            ("/home/user/.cache/mesa", None),
            ("host@example", None),
            ("C:\\Users\\bench", None),
            ("~/deps/mesa-inst", None),
            ("", None),
            ("\u{1b}[31mred", None),
            ("GPU of USER", Some("GPU of [withheld]")),
            ("radv on bench-host", Some("radv on [withheld]")),
            ("(ARCH)", None),
            ("arch", None),
            ("arch.local", None),
            ("arch server", Some("[withheld] server")),
            ("a", None),
            ("AMD Ryzen 7 9800X3D", Some("AMD [withheld] 7 9800X3D")),
            ("6.12.1-zen1-1-zen", Some("6.12.1-zen1-1-[withheld]")),
            ("bench-host radv bench-host", Some("[withheld] radv [withheld]")),
            ("zen", None),
            ("(zen)", None),
        ];
        for (text, want) in cases {
            assert_eq!(
                fact(Some(text.to_owned()), &secrets).as_deref(),
                want,
                "case {text:?}"
            );
        }

        for (text, secret) in [
            ("AMD Ryzen 7 9800X3D", "ryzen"),
            ("6.12.1-zen1-1-zen", "zen"),
        ] {
            let redacted = fact(Some(text.into()), &secrets).unwrap();
            assert!(
                !redacted
                    .to_ascii_lowercase()
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|word| word == secret),
                "the identity word is gone as a whole word from {redacted:?}"
            );
        }
    }

    #[test]
    fn an_older_snapshot_with_a_retired_key_stays_shareable() {
        let cases = [
            ("display.fsr4", serde_json::json!("quality"), true),
            ("display.fsr4", serde_json::json!("off"), true),
            ("display.fsr4", serde_json::json!("fsr4"), false),
            ("dev.anti_lag", serde_json::json!(true), true),
            ("dev.anti_lag", serde_json::json!(false), true),
            ("dev.anti_lag", serde_json::json!("on"), false),
            ("display.hdr_paper_white", serde_json::json!(203.0), true),
            ("display.hdr_paper_white", serde_json::json!("bright"), false),
            ("title.mod_menu", serde_json::json!("unset"), true),
            ("title.mod_menu", serde_json::json!(false), true),
            ("title.mod_menu", serde_json::json!("/home/ann/menu"), false),
            ("title.villain_wear", serde_json::json!("set"), true),
            ("title.villain_wear", serde_json::json!(false), true),
        ];
        for (key, value, shareable) in cases {
            let snapshot = sanitize_snapshot(RunId("fixture".into()), [], []);
            let mut json = serde_json::to_value(snapshot).unwrap();
            json["settings"][key] = serde_json::json!({"value": value, "origin": "file"});
            let read: LaunchSnapshot = serde_json::from_value(json).unwrap();
            assert_eq!(read.is_shareable(), shareable, "case {key} = {value}");
        }
    }

    #[test]
    fn ultra_is_retained_by_the_shareable_settings_snapshot() {
        let snapshot = sanitize_snapshot(RunId("fixture".into()), [], [entry(
            "display.perf_hud",
            Some(toml::Value::String("ultra".into())),
            Source::File,
        )]);
        assert!(snapshot.is_shareable());
        assert_eq!(serde_json::to_value(snapshot).unwrap()["settings"]["display.perf_hud"]["value"], "ultra");
    }

    #[test]
    fn the_graphics_settings_are_kept_in_the_snapshot() {
        let text = |v: &str| Some(toml::Value::String(v.into()));
        let cases = [
            ("experiments.slot2_demand", text("on"), serde_json::json!("on")),
            ("display.texture_detail", text("quarter"), serde_json::json!("quarter")),
            ("graphics.lod_scale", Some(toml::Value::Float(1.5)), serde_json::json!(1.5)),
            ("graphics.grass_lod", Some(toml::Value::Float(0.35)), serde_json::json!(0.35)),
            ("display.small_objects", text("fewest"), serde_json::json!("fewest")),
            ("display.ray_tracing", text("custom"), serde_json::json!("custom")),
            ("display.load_ray_tracing", Some(toml::Value::Boolean(false)), serde_json::json!(false)),
            ("display.ray_traced_shadows", Some(toml::Value::Boolean(false)), serde_json::json!(false)),
        ];
        for (key, value, want) in cases {
            let snapshot = sanitize_snapshot(RunId("fixture".into()), [], [entry(key, value, Source::File)]);
            assert!(snapshot.is_shareable(), "{key}");
            assert_eq!(serde_json::to_value(snapshot).unwrap()["settings"][key]["value"], want, "{key}");
        }
    }

    #[test]
    fn snapshot_keeps_only_exact_keys_with_typed_values_and_redacts_settings_paths() {
        let env = [
            ("RADV_DEBUG", "nocache,noibchaining"),
            ("RADV_PERFTEST", "localbos,private-host"),
            ("RADV_EXPERIMENTAL", "/home/private-user"),
            ("MANGOHUD", "secret-token"),
            ("MANGOHUD_CONFIGFILE", "relative/cache.ini"),
            ("MESA_SHADER_CACHE_MAX_SIZE", "32G"),
            ("MESA_SHADER_CACHE_MAX_SIZE_BACKUP", "1G"),
            ("__GL_SHADER_DISK_CACHE_SIZE", "1234"),
            ("USER", "private-user"),
            ("HOSTNAME", "private-host"),
        ]
        .map(|(key, value)| (key.into(), value.into()));
        let rows = [
            (
                "game",
                Some("/home/private-user/title"),
                Source::Flag("secret-token".into()),
            ),
            (
                "display.hud_config",
                Some("relative/cache.ini"),
                Source::File,
            ),
            ("dev.script.route", None, Source::Default),
            (
                "display.upscaler_quality",
                Some("quality"),
                Source::Profile("private-host".into()),
            ),
            ("display.upscaler", Some("fsr3"), Source::File),
            ("display.perf_hud", Some("private-user"), Source::File),
            ("driver.env.unsafe", Some("private-host"), Source::Default),
        ]
        .map(|(key, value, source)| entry(key, value.map(|value| toml::Value::String(value.into())), source));

        let snapshot = sanitize_snapshot(RunId("fixture".into()), env, rows);
        let json = serde_json::to_value(&snapshot).unwrap();
        assert!(snapshot.is_shareable());
        assert_eq!(
            json["env"],
            serde_json::json!({
                "RADV_DEBUG": ["nocache", "noibchaining"],
                "MESA_SHADER_CACHE_MAX_SIZE": 34_359_738_368u64,
                "__GL_SHADER_DISK_CACHE_SIZE": 1234,
            })
        );
        assert_eq!(json["dropped_env"], 7);
        assert_eq!(
            json["settings"],
            serde_json::json!({
                "game": {"value": "set", "origin": "flag"},
                "display.hud_config": {"value": "set", "origin": "file"},
                "dev.script.route": {"value": "unset", "origin": "default"},
                "display.upscaler_quality": {"value": "quality", "origin": "profile"},
                "display.upscaler": {"value": "fsr3", "origin": "file"},
            })
        );
        assert_eq!(json["dropped_settings"], 2);
    }

    #[test]
    fn nvidia_driver_provenance_projects_version_and_drops_build_identity() {
        let gpu = |vendor, device: &str, revision: &str| Gpu {
            sysfs: std::path::PathBuf::new(),
            vendor,
            device: device.to_owned(),
            revision: revision.to_owned(),
            boot: false,
            memory: 0,
        };
        let nvidia_driver = Driver {
            family: Family::Nvidia,
            icd: Some(std::path::PathBuf::from("/usr/share/vulkan/icd.d/nvidia_icd.json")),
            reason: "primary NVIDIA GPU".into(),
        };
        let rtx_4060_ti = || gpu(NVIDIA, "0x2803", "0xa1");
        let rtx_4090 = || gpu(NVIDIA, "0x2684", "0xa1");
        let amd_igpu = || gpu(AMD, "0x15bf", "0xc0");
        let secrets = [
            "notroot",
            "alice",
            "workstation",
            "workstation.corp.example.com",
        ]
        .map(str::to_owned);

        let reported_nvrm = concat!(
            "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.85.02  Release Build  (notroot@)  Sun Dec  6 17:12:05 UTC 2026\n",
            "GCC version:  gcc version 15.2.1 20261101 (GCC)\n",
        );
        let user_at_host_nvrm = "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  620.85.02  Release Build  (alice@workstation.corp.example.com)  Sun Dec  6 17:12:05 UTC 2026\n";
        // Overlong line with no `@`, exceeding MAX_FACT on its own.
        let overlong_without_at = "NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.54.14  Release Build  very-long-distribution-builder-identifier-exceeding-one-hundred-twenty-bytes-total  Tue Feb 27 01:44:20 UTC 2024\n";
        assert!(overlong_without_at.len() > MAX_FACT);

        let cases = [
            ("reported open module with @ tag", reported_nvrm, vec![rtx_4060_ti()], "nvidia 620.85.02 0x2803:0xa1"),
            ("realistic user@host build tag", user_at_host_nvrm, vec![rtx_4060_ti()], "nvidia 620.85.02 0x2803:0xa1"),
            ("overlong banner without @", overlong_without_at, vec![rtx_4060_ti()], "nvidia 550.54.14 0x2803:0xa1"),
            ("proprietary two-part version", "NVRM version: NVIDIA UNIX x86_64 Kernel Module  565.77  Wed Nov 27 23:33:48 UTC 2024", vec![rtx_4060_ti()], "nvidia 565.77 0x2803:0xa1"),
            ("four-part vulkan beta version", "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  550.40.07.01  Release Build  (dvs-builder@U16-I1-B01-01)", vec![rtx_4060_ti()], "nvidia 550.40.07.01 0x2803:0xa1"),
            ("mixed AMD and multiple NVIDIA GPUs", reported_nvrm, vec![amd_igpu(), rtx_4060_ti(), rtx_4090()], "nvidia 620.85.02 0x2803:0xa1,0x2684:0xa1"),
            ("untrusted sysfs fields are skipped", reported_nvrm, vec![gpu(NVIDIA, "/etc/passwd", "0xa1"), gpu(NVIDIA, "0x2803", "alice@host")], "nvidia 620.85.02"),
        ];
        for (name, nvrm, cards, want) in cases {
            let got = driver_fact(&nvidia_driver, &cards, Some(nvrm), &secrets);
            assert_eq!(got.as_deref(), Some(want), "case {name}");
            let got = got.unwrap();
            assert!(got.len() <= MAX_FACT, "case {name} exceeded MAX_FACT");
            assert!(!got.contains('@') && !got.contains("notroot") && !got.contains("alice") && !got.contains("workstation"), "case {name} leaked build identity: {got:?}");
        }

        // Even an oversized multi-GPU list stays within MAX_FACT and survives the privacy filter.
        let many_cards = vec![rtx_4060_ti(); 12];
        let bounded = driver_fact(&nvidia_driver, &many_cards, Some(reported_nvrm), &secrets)
            .expect("many-GPU NVIDIA identity stays bounded");
        assert!(bounded.starts_with("nvidia 620.85.02 0x2803:0xa1"));
        assert!(bounded.len() <= MAX_FACT);
    }

    #[test]
    fn malformed_nvidia_version_input_yields_no_driver_provenance() {
        let nvidia_driver = Driver {
            family: Family::Nvidia,
            icd: Some(std::path::PathBuf::from("/usr/share/vulkan/icd.d/nvidia_icd.json")),
            reason: "primary NVIDIA GPU".into(),
        };
        let cards = [Gpu {
            sysfs: std::path::PathBuf::new(),
            vendor: NVIDIA,
            device: "0x2803".into(),
            revision: "0xa1".into(),
            boot: true,
            memory: 0,
        }];
        let cases = [
            ("empty", ""),
            ("gcc version only", "GCC version:  gcc version 15.2.1 20261101 (GCC)\n"),
            ("missing NVRM prefix", "NVIDIA UNIX x86_64 Kernel Module  550.54.14  Tue Feb 27 01:44:20 UTC 2024"),
            ("unrecognised banner", "NVRM version: custom driver 1.2.3"),
            ("missing version before dotted host", "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  Release Build  (user@10.20.30)  Sun Dec  6 17:12:05 UTC 2026"),
            ("version with @ suffix", "NVRM version: NVIDIA UNIX x86_64 Kernel Module  620.85@host  Tue Feb 27 01:44:20 UTC 2024"),
            ("single numeric component", "NVRM version: NVIDIA UNIX x86_64 Kernel Module  620  Tue Feb 27 01:44:20 UTC 2024"),
            ("five numeric components", "NVRM version: NVIDIA UNIX x86_64 Kernel Module  1.2.3.4.5  Tue Feb 27 01:44:20 UTC 2024"),
            ("empty dot component", "NVRM version: NVIDIA UNIX x86_64 Kernel Module  620..02  Tue Feb 27 01:44:20 UTC 2024"),
            ("non-numeric version", "NVRM version: NVIDIA UNIX x86_64 Kernel Module  620.85.beta  Tue Feb 27 01:44:20 UTC 2024"),
            ("untrusted arch path", "NVRM version: NVIDIA UNIX Open Kernel Module for /etc/passwd  620.85.02"),
        ];
        for (name, nvrm) in cases {
            assert_eq!(
                driver_fact(&nvidia_driver, &cards, Some(nvrm), &[]),
                None,
                "case {name}"
            );
        }
    }

    #[test]
    fn non_nvidia_and_icd_fallback_driver_provenance_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let lib_path = dir.path().join("libvulkan_test.so");
        let lib_bytes = b"fake-vulkan-icd-library";
        std::fs::write(&lib_path, lib_bytes).unwrap();
        let want_hash = blake3::hash(lib_bytes).to_hex().to_string();

        let icd_with_lib = dir.path().join("with_lib.json");
        std::fs::write(
            &icd_with_lib,
            serde_json::json!({ "ICD": { "library_path": lib_path } }).to_string(),
        )
        .unwrap();
        let icd_without_lib = dir.path().join("bare_name.json");
        std::fs::write(
            &icd_without_lib,
            serde_json::json!({ "ICD": { "library_path": "libvulkan_bare.so" } }).to_string(),
        )
        .unwrap();

        let cases = [
            (
                "radv library hash",
                Driver { family: Family::Radv, icd: Some(icd_with_lib.clone()), reason: String::new() },
                Some(format!("radv library {want_hash}")),
            ),
            (
                "unresolvable manifest path is rejected",
                Driver { family: Family::Radv, icd: Some(icd_without_lib), reason: String::new() },
                None,
            ),
            (
                "nvidia library fallback when proc version is absent",
                Driver { family: Family::Nvidia, icd: Some(icd_with_lib), reason: String::new() },
                Some(format!("nvidia library {want_hash}")),
            ),
        ];
        for (name, driver, want) in cases {
            assert_eq!(driver_fact(&driver, &[], None, &[]), want, "case {name}");
        }
    }

    #[test]
    fn launch_env_uses_the_child_filter_then_applies_child_overrides() {
        let inherited = [
            ("RADV_DEBUG", "nocache"),
            ("RADV_PERFTEST", "sam"),
            ("MANGOHUD", "1"),
        ]
        .map(|(key, value)| (key.into(), value.into()));
        let overrides = BTreeMap::from([("RADV_PERFTEST".into(), "localbos".into())]);
        let env = launch_env(inherited, &overrides, |name| name.starts_with("RADV_"));

        assert_eq!(
            env,
            BTreeMap::from([
                ("MANGOHUD".into(), "1".into()),
                ("RADV_PERFTEST".into(), "localbos".into()),
            ])
        );
    }

    const BUNDLED_RADV: &[u8] = b"bundled-radv-fixture";
    const EXTERNAL_RADV: &[u8] = b"external-radv-fixture";
    const SYSTEM_RADV: &[u8] = b"system-radv-fixture";

    fn place(path: &std::path::Path) -> pengvin_core::paths::Place {
        pengvin_core::paths::Place::new(path)
    }

    fn settings_with_bundled(temp: &tempfile::TempDir, pin: Option<&str>) -> Settings {
        let mut settings = Settings::default();
        settings.paths.deps = place(&temp.path().join("deps"));
        let install = settings.paths.radv();
        let lib = install.join("lib/libvulkan_radeon.so");
        std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
        std::fs::write(&lib, BUNDLED_RADV).unwrap();
        let manifest = settings.paths.radv_icd();
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(
            &manifest,
            serde_json::json!({"ICD": {"library_path": lib}}).to_string(),
        )
        .unwrap();
        if let Some(pin) = pin {
            std::fs::write(
                install.join(".pengvin.json"),
                serde_json::to_vec(&serde_json::json!({
                    "tree": "fixture",
                    "pin": pin,
                    "options": null,
                    "probe_schema": null,
                }))
                .unwrap(),
            )
            .unwrap();
        }
        settings
    }

    fn external_manifest(dir: &std::path::Path, library: &std::path::Path) -> std::path::PathBuf {
        let manifest = dir.join("external_icd.json");
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            &manifest,
            serde_json::json!({"ICD": {"library_path": library}}).to_string(),
        )
        .unwrap();
        manifest
    }

    fn driver_env(key: &str, value: &str) -> BTreeMap<crate::settings::EnvName, String> {
        toml::from_str(&format!("{key} = {value:?}")).unwrap()
    }

    fn radv_hash(bytes: &[u8]) -> String {
        blake3::hash(bytes).to_hex().to_string()
    }

    #[test]
    fn bundled_radv_reports_the_loaded_library_and_pin_match_stale_unknown() {
        let temp = tempfile::tempdir().unwrap();
        let expected = crate::setup::mesa::expected_pin();
        let settings = settings_with_bundled(&temp, Some(&expected));
        let driver = Driver {
            family: Family::Radv,
            icd: Some(settings.paths.radv_icd()),
            reason: String::new(),
        };
        let active = driver::active_radv(&settings, &driver).unwrap();
        assert_eq!(active.source, crate::run::driver::RadvSource::Bundled);
        assert!(active.bundled);
        assert_eq!(active.library.as_deref(), Some(std::fs::canonicalize(settings.paths.radv().join("lib/libvulkan_radeon.so")).unwrap().as_path()));
        assert_eq!(active.library_name().as_deref(), Some("libvulkan_radeon.so"));
        assert_eq!(active.build_id.as_deref(), Some(radv_hash(BUNDLED_RADV).as_str()));
        let expected_path_id = blake3::hash(active.library.as_ref().unwrap().to_string_lossy().as_bytes())
            .to_hex()
            .to_string();
        assert_eq!(active.path_id().as_deref(), Some(expected_path_id.as_str()));

        let (radv, pin) = radv_provenance(&settings, Some(&active));
        let radv = radv.unwrap();
        assert_eq!(radv.source, crate::run::driver::RadvSource::Bundled);
        assert!(radv.bundled);
        assert_eq!(radv.build_id.as_deref(), Some(radv_hash(BUNDLED_RADV).as_str()));
        assert_eq!(pin.status, crate::setup::mesa::MesaPinStatus::Match);
        assert_eq!(pin.expected.as_deref(), Some(expected.as_str()));
        assert_eq!(pin.built.as_deref(), Some(expected.as_str()));
        assert_eq!(pin.warning, None);
        assert_eq!(
            driver_fact_with(&driver, Some(&active), &[], None, &[]),
            Some(format!("radv library {}", radv_hash(BUNDLED_RADV)))
        );

        let stale_pin = format!("{} {}", "0".repeat(40), "1".repeat(64));
        std::fs::write(
            settings.paths.radv().join(".pengvin.json"),
            serde_json::to_vec(&serde_json::json!({
                "tree": "fixture",
                "pin": stale_pin,
                "options": null,
                "probe_schema": null,
            }))
            .unwrap(),
        )
        .unwrap();
        let (_, pin) = radv_provenance(&settings, Some(&active));
        assert_eq!(pin.status, crate::setup::mesa::MesaPinStatus::Stale);
        assert_eq!(pin.expected.as_deref(), Some(expected.as_str()));
        assert_eq!(pin.built.as_deref(), Some(stale_pin.as_str()));
        assert!(pin.warning.as_deref().is_some_and(|warning| warning.contains("stale")));
        let stale = serde_json::to_value(&pin).unwrap();
        assert_eq!(stale["status"], "stale");
        assert!(stale["warning"].as_str().is_some_and(|warning| !warning.contains('/')));

        std::fs::remove_file(settings.paths.radv().join(".pengvin.json")).unwrap();
        let (_, pin) = radv_provenance(&settings, Some(&active));
        assert_eq!(pin.status, crate::setup::mesa::MesaPinStatus::Unknown);
        assert_eq!(pin.expected.as_deref(), Some(expected.as_str()));
        assert_eq!(pin.built, None);
        assert!(pin.warning.as_deref().is_some_and(|warning| warning.contains("unknown")));
        assert_eq!(serde_json::to_value(&pin).unwrap()["status"], "unknown");
    }

    #[test]
    fn external_manifest_and_vk_driver_files_never_claim_the_bundled_pin() {
        let temp = tempfile::tempdir().unwrap();
        let expected = crate::setup::mesa::expected_pin();
        let mut settings = settings_with_bundled(&temp, Some(&expected));

        let external_dir = temp.path().join("external");
        std::fs::create_dir_all(&external_dir).unwrap();
        let external_lib = external_dir.join("libvulkan_radeon_diag.so");
        std::fs::write(&external_lib, EXTERNAL_RADV).unwrap();
        let manifest = external_manifest(&external_dir, &external_lib);
        let external_hash = radv_hash(EXTERNAL_RADV);
        let bundled_hash = radv_hash(BUNDLED_RADV);
        assert_ne!(external_hash, bundled_hash);

        let manifest_driver = Driver {
            family: Family::Radv,
            icd: Some(manifest.clone()),
            reason: String::new(),
        };
        let active = driver::active_radv(&settings, &manifest_driver).unwrap();
        assert_eq!(active.source, crate::run::driver::RadvSource::Manifest);
        assert!(!active.bundled);
        assert_eq!(active.library_name().as_deref(), Some("libvulkan_radeon_diag.so"));
        assert_eq!(active.build_id.as_deref(), Some(external_hash.as_str()));
        let (radv, pin) = radv_provenance(&settings, Some(&active));
        let radv = radv.unwrap();
        assert_eq!(radv.source, crate::run::driver::RadvSource::Manifest);
        assert!(!radv.bundled);
        assert_eq!(radv.build_id.as_deref(), Some(external_hash.as_str()));
        assert_eq!(pin.status, crate::setup::mesa::MesaPinStatus::NotBundled);
        assert_eq!(pin.expected, None);
        assert_eq!(pin.built, None);
        assert!(pin.warning.as_deref().is_some_and(|warning| warning.contains("not-bundled")));
        assert_eq!(
            driver_fact_with(&manifest_driver, Some(&active), &[], None, &[]),
            Some(format!("radv library {external_hash}"))
        );

        settings.driver.env = driver_env("VK_DRIVER_FILES", &manifest.to_string_lossy());
        let bundled_icd_driver = Driver {
            family: Family::Radv,
            icd: Some(settings.paths.radv_icd()),
            reason: String::new(),
        };
        let active = driver::active_radv(&settings, &bundled_icd_driver).unwrap();
        assert_eq!(active.source, crate::run::driver::RadvSource::VkDriverFiles);
        assert!(!active.bundled, "an external VK_DRIVER_FILES ICD is not the bundled RADV");
        assert_eq!(active.build_id.as_deref(), Some(external_hash.as_str()));
        let (radv, pin) = radv_provenance(&settings, Some(&active));
        let radv = radv.unwrap();
        assert_eq!(radv.source, crate::run::driver::RadvSource::VkDriverFiles);
        assert!(!radv.bundled);
        assert_eq!(radv.build_id.as_deref(), Some(external_hash.as_str()));
        assert_eq!(pin.status, crate::setup::mesa::MesaPinStatus::NotBundled);
        assert_eq!(pin.expected, None, "the bundled expected pin is not attached");
        assert_eq!(pin.built, None, "the bundled built pin is not attached");
        assert_ne!(pin.status, crate::setup::mesa::MesaPinStatus::Match);
        assert_eq!(serde_json::to_value(&pin).unwrap()["status"], "not-bundled");
        assert_eq!(
            driver_fact_with(&bundled_icd_driver, Some(&active), &[], None, &[]),
            Some(format!("radv library {external_hash}")),
            "the driver identity follows the external library, not the bundled one"
        );
        assert_ne!(
            driver_fact_with(&bundled_icd_driver, Some(&active), &[], None, &[]),
            Some(format!("radv library {bundled_hash}"))
        );
    }

    #[test]
    fn system_radv_reports_its_own_library_and_is_not_bundled() {
        let temp = tempfile::tempdir().unwrap();
        let expected = crate::setup::mesa::expected_pin();
        let settings = settings_with_bundled(&temp, Some(&expected));

        let system = temp.path().join("system");
        let system_dir = system.join("icd.d");
        let system_lib = system.join("lib/libvulkan_radeon.so");
        std::fs::create_dir_all(system_lib.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&system_dir).unwrap();
        std::fs::write(&system_lib, SYSTEM_RADV).unwrap();
        std::fs::write(
            system_dir.join("radeon_icd.json"),
            serde_json::json!({"ICD": {"library_path": "../lib/libvulkan_radeon.so"}}).to_string(),
        )
        .unwrap();
        let driver = Driver {
            family: Family::Radv,
            icd: None,
            reason: String::new(),
        };
        let active = driver::active_radv_in(&settings, &driver, &[system_dir.clone()]).unwrap();
        assert_eq!(active.source, crate::run::driver::RadvSource::System);
        assert!(!active.bundled);
        assert_eq!(active.library_name().as_deref(), Some("libvulkan_radeon.so"));
        assert_eq!(active.build_id.as_deref(), Some(radv_hash(SYSTEM_RADV).as_str()));
        assert_ne!(active.build_id.as_deref(), Some(radv_hash(BUNDLED_RADV).as_str()));
        let (radv, pin) = radv_provenance(&settings, Some(&active));
        let radv = radv.unwrap();
        assert_eq!(radv.source, crate::run::driver::RadvSource::System);
        assert!(!radv.bundled);
        assert_eq!(radv.build_id.as_deref(), Some(radv_hash(SYSTEM_RADV).as_str()));
        assert_eq!(pin.status, crate::setup::mesa::MesaPinStatus::NotBundled);
        assert_eq!(pin.expected, None);
        assert_eq!(pin.built, None);
        assert!(pin.warning.as_deref().is_some_and(|warning| warning.contains("not-bundled")));

        let empty = tempfile::tempdir().unwrap();
        let active = driver::active_radv_in(&settings, &driver, &[empty.path().to_path_buf()]).unwrap();
        assert_eq!(active.source, crate::run::driver::RadvSource::System);
        assert!(!active.bundled);
        assert_eq!(active.build_id, None);
        let (radv, pin) = radv_provenance(&settings, Some(&active));
        assert!(!radv.unwrap().bundled);
        assert_eq!(pin.status, crate::setup::mesa::MesaPinStatus::NotBundled);
        assert_eq!(pin.expected, None);
        assert_eq!(pin.built, None);
    }
}
