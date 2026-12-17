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

use super::{Error, Provenance, RunId};
use crate::run::driver::{self, Driver, Gpu};
use crate::settings::{Family, Resolved, Settings};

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
        fov_scale: f32,
        hud_scale: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        minimap_zoom: Option<i32>,
        gamma: Option<f32>,
        taa: Option<i32>,
        motion_blur: Option<bool>,
        blur_scale: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view_distance: Option<f32>,
        vignette: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        heat_haze: Option<bool>,
        depth_of_field: bool,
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
            fov_scale: config::fov_scale(),
            hud_scale: boot.filter(|b| b.use_vi_ultrawide).map_or_else(config::hud_scale, |b| b.hud_scale),
            minimap_zoom: (pengvin_menu::hook::minimap_zoom_available() && config::minimap_zoom() != config::DEFAULT_MINIMAP_ZOOM)
                .then(config::minimap_zoom),
            gamma: (fields & config::GAMMA != 0).then(config::gamma),
            taa: (fields & config::TAA != 0).then(config::taa_mode),
            motion_blur: (fields & config::BLUR != 0).then(config::motion_blur),
            view_distance: (config::view_distance() != config::DEFAULT_VIEW_DISTANCE).then(config::view_distance),
            blur_scale: (fields & config::BLUR_SCALE != 0).then(config::motion_blur_scale),
            vignette: config::vignette(),
            heat_haze: crate::heat_haze::available().then(crate::heat_haze::enabled),
            depth_of_field: crate::title::depth_of_field_active(),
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
            && self.settings.iter().all(|(key, setting)| {
                setting_rule(key).is_some_and(|rule| rule.accepts(&setting.value))
            })
    }

    pub(crate) fn without_depth_of_field(&self) -> bool {
        self.settings
            .get("display.depth_of_field")
            .is_some_and(|setting| setting.value == Value::Bool(false))
    }
}

/// Pass the same inherited-variable filter used to remove driver overrides at child spawn.
pub(crate) fn snapshot(
    run_id: RunId,
    resolved: &Resolved,
    title_overrides: &BTreeMap<String, String>,
    driver_variable: impl Fn(&str) -> bool,
) -> LaunchSnapshot {
    let env = launch_env(std::env::vars_os(), title_overrides, driver_variable);
    sanitize_snapshot(run_id, env, resolved.entries())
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
        if let Some(value) = setting_rule(&entry.key).and_then(|rule| rule.setting(entry.value)) {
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
    Flags(&'static [&'static str]),
    Interval,
    Output,
    Vulkan,
    Path,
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
            Self::Choice(_) => Value::from(text),
            Self::Flags(_) => Value::Array(text.split(',').map(Value::from).collect()),
            _ => return None,
        };
        self.accepts(&value).then_some(value)
    }

    fn setting(self, value: Option<toml::Value>) -> Option<Value> {
        let value = match (self, value) {
            (Self::Path, value) => path_state(value.is_some()),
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
                                Self::Choice(&["radv", "mesa", "nvidia"]).accepts(value)
                            })
                            && map
                                .get("icd")
                                .is_some_and(|value| Self::Path.accepts(value))
                    })
            }
            Self::Path => choice(&["set", "unset"]),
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

fn setting_rule(key: &str) -> Option<Rule> {
    Some(match key {
        "game" | "paths.saves" | "paths.cache" | "paths.logs" | "paths.deps" | "title.dialog"
        | "display.hud_config" | "input.mouse_tune" | "dev.threads_log" | "dev.mod_menu"
        | "dev.script.route" | "dev.audio_capture" | "dev.title_set" => Rule::Path,
        "title.splash"
        | "title.menu"
        | "display.fullscreen"
        | "display.vsync"
        | "display.frame_generation"
        | "display.vignette"
        | "display.heat_haze"
        | "display.depth_of_field"
        | "display.hud"
        | "display.hdr"
        | "audio.mute"
        | "run.rest"
        | "profiling.ops"
        | "dev.arena"
        | "dev.marks"
        | "dev.lighting_first"
        | "dev.shadow_batch"
        | "dev.pager_vram"
        | "dev.recording_async_compute"
        | "dev.hold_watchdog"
        | "dev.dump_shared" => Rule::Bool,
        "profiling.sample_hz"
        | "profiling.deep_every"
        | "profiling.deep_slow_ms"
        | "profiling.bare_every" => Rule::Unsigned,
        "dev.lod_scale" | "dev.fsr_sharpness" => Rule::OptionalNumber,
        "dev.mip_bias"
        | "display.hdr_peak"
        | "display.hdr_paper_white"
        | "display.perf_hud_scale"
        | "display.perf_hud_background" => Rule::Number,
        "display.render_scale" | "display.hdr_ui_white" | "display.perf_hud_alpha" | "dev.present_limit" | "dev.recording_threads" => {
            Rule::OptionalNumber
        }
        "display.dlss" => Rule::Choice(&["off", "m"]),
        "display.xefg" => Rule::Bool,
        "display.dlss_frame_generation" => Rule::Choice(&["off", "lite", "full"]),
        "display.dlss_frame_generation_frames" => Rule::Unsigned,
        "dev.dlss_frame_generation_camera" => Rule::Bool,
        "display.frame_interval" => Rule::Interval,
        "display.output" => Rule::Output,
        "display.upscaler" => Rule::Choice(&["title", "fsr4", "fsr3", "dlss", "xess", "off"]),
        "display.frame_start" => Rule::Choice(&["off", "present_timed", "anti_lag"]),
        // Exports from before display.frame_start carry this key; they stay readable.
        "dev.anti_lag" => Rule::Bool,
        "display.upscaler_quality" => Rule::Choice(&QUALITIES),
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
        _ => return None,
    })
}

pub(crate) fn collect(settings: &Resolved) -> Result<Provenance, Error> {
    let settings = &settings.settings;
    let cards = driver::gpus();
    let driver = Driver::choose(settings, &cards);
    let output = output_extent(settings);
    let secrets = identity_secrets();
    let fact = |text| fact(text, &secrets);
    Ok(Provenance {
        pengvin_revision: fact(Some(crate::revision::COMMIT.to_owned())),
        pengvin_dirty: dirty(),
        title_build_id: title_build_id(settings),
        cpu: fact(cpu_name(
            &std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default(),
        )),
        gpu: fact(gpu_name(title_gpu(&cards, &driver))),
        driver: fact(driver_identity(&driver, &cards)),
        kernel_release: fact(kernel_release()),
        cache: None,
        shader_object_cache: None,
        render_extent_px: render_extent(settings, output),
        output_extent_px: output,
        upscaler: settings.display.fidelityfx().preset().is_none().then(|| upscaler_name(settings.display.upscaler, None)),
        frame_generation: Some(frame_generation(settings)),
    })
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
            value.split(" @ ").next().unwrap_or(value).trim().to_owned()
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
        Family::Radv | Family::Mesa => AMD,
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

fn driver_identity(driver: &Driver, cards: &[Gpu]) -> Option<String> {
    let identity = driver.identity(cards).ok()?;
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

fn output_extent(settings: &Settings) -> Option<[u32; 2]> {
    let (width, height) = match settings.display.output {
        Some(Output::Size(width, height)) => (width, height),
        Some(Output::Monitor) => pengvin_win32::window::screen_size()?,
        None => pengvin_loader::resolution::automatic_output().unwrap_or_else(pengvin_loader::resolution::default_output),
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
    let scale = fidelityfx.map_or_else(own, Fsr4Preset::scale);
    let (width, height) = pengvin_loader::resolution::render_size(output, scale);
    ([width, height], upscaler_name(display.upscaler, fidelityfx))
}

/// `fsr4:<quality>` or `fsr3:<quality>` when FidelityFX runs, `off` with no upscaler, `title` for the title's own.
fn upscaler_name(upscaler: Upscaler, fidelityfx: Option<Fsr4Preset>) -> String {
    match (fidelityfx, upscaler) {
        (Some(preset), Upscaler::Dlss) => format!("dlss:{}", preset.name()),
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
    if settings.display.xefg {
        return crate::setup::Step::Xefg.installed(settings);
    }
    if settings.display.dlss_frame_generation != pengvin_gpu::vk::dlssg::Mode::Off {
        return pengvin_gpu::vk::dlssg::library_in(&settings.paths.dlssg()).is_some();
    }
    settings.display.frame_generation
        && settings.paths.fsr4().join(pengvin_hle::modules::fidelityfx::FRAMEGEN_DLL).is_file()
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
            (Fsr4Preset::NativeAA, (3840, 2160), [3840, 2160]),
            (Fsr4Preset::Quality, (3840, 2160), [2560, 1440]),
            (Fsr4Preset::Balanced, (1920, 1080), [1128, 634]),
            (Fsr4Preset::Balanced, (3440, 1440), [2016, 846]),
        ];
        for (quality, (width, height), want) in cases {
            for upscaler in [Upscaler::Fsr4, Upscaler::Fsr3, Upscaler::Title] {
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
    fn an_older_snapshot_naming_the_fsr4_preset_stays_shareable() {
        for (value, shareable) in [("quality", true), ("off", true), ("fsr4", false)] {
            let snapshot = sanitize_snapshot(RunId("fixture".into()), [], []);
            let mut json = serde_json::to_value(snapshot).unwrap();
            json["settings"]["display.fsr4"] = serde_json::json!({"value": value, "origin": "file"});
            let read: LaunchSnapshot = serde_json::from_value(json).unwrap();
            assert_eq!(read.is_shareable(), shareable, "case {value}");
        }
    }

    #[test]
    fn an_older_snapshot_with_dev_anti_lag_stays_shareable() {
        for (value, shareable) in [(serde_json::json!(true), true), (serde_json::json!(false), true), (serde_json::json!("on"), false)] {
            let snapshot = sanitize_snapshot(RunId("fixture".into()), [], []);
            let mut json = serde_json::to_value(snapshot).unwrap();
            json["settings"]["dev.anti_lag"] = serde_json::json!({"value": value, "origin": "default"});
            let read: LaunchSnapshot = serde_json::from_value(json).unwrap();
            assert_eq!(read.is_shareable(), shareable, "case {value}");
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
}
