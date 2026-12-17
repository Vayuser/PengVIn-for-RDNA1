use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pengvin_core::config::{Choice, Entry, Shape, Source};
use pengvin_gui::slint::{Color, ModelRc, SharedString, VecModel};
use pengvin_gui::{
    CheckAction, CheckItem, Component, LogItem, Mark, Override, Place, ProfileItem, SettingItem, SettingKind, StepItem,
    StepState,
};

use pengvin_hle::modules::fidelityfx::{DLL, FRAMEGEN_DLL};
use pengvin_loader::frame_rate::Interval;
use pengvin_loader::resolution::{Fsr4Preset, Upscaler};

use crate::install::{self, Installed};
use crate::pengvin_menu::shared;
use crate::revision;
use crate::run::Outcome;
use crate::run::driver::{self, Driver};
use crate::run::failure::Failure;
use crate::run::plan::{Note, Plan};
use crate::run::record::{self, Last};
use crate::settings::{self, Resolved};
use crate::setup::{self, State as Kept, Status, Step};

use super::logs;

const PROFILE_COLOURS: [u32; 6] = [0xdc1a43, 0x7d8cff, 0x4cc38a, 0xffb02e, 0xf2413f, 0xb4abae];

pub struct Loaded {
    pub resolved: Resolved,
    pub entries: Vec<Entry>,
    pub plan: Result<Vec<Note>, Vec<Failure>>,
    pub driver: Driver,
    pub components: [Status; 6],
    pub last: Option<Last>,
}

pub struct Snapshot {
    pub profile: Option<String>,
    pub loaded: Result<Loaded, Failure>,
    pub repair: Option<(String, String)>,
    pub installed: Option<Installed>,
    pub runs_installed: bool,
}

impl Snapshot {
    pub fn read(profile: Option<String>) -> Self {
        Self::read_from(None, profile)
    }

    /// As `read`, from this config file instead of the usual one.
    pub fn read_from(file: Option<&Path>, profile: Option<String>) -> Self {
        let loaded = settings::resolve(file, profile.as_deref(), &[]).map(|mut resolved| {
            let driver = Driver::for_run(&mut resolved, &driver::gpus());
            Loaded {
                entries: entries(&resolved),
                plan: Plan::inspect(&resolved.settings, &resolved.file, &driver).map(|(_, notes)| notes),
                components: setup::status(&resolved.settings, &driver),
                last: record::last(&resolved.settings.paths.logs),
                driver,
                resolved,
            }
        });
        Self {
            repair: loaded.is_err().then(|| {
                let path = file.map_or_else(pengvin_core::paths::config_file, Path::to_path_buf);
                let text = std::fs::read_to_string(path).ok()?;
                let (key, _) = settings::repair_line(&text)?;
                Some((key, text))
            }).flatten(),
            profile,
            loaded,
            installed: install::installed(),
            runs_installed: install::runs_installed(),
        }
    }

    pub fn file(&self) -> PathBuf {
        match &self.loaded {
            Ok(loaded) => loaded.resolved.file.clone(),
            Err(_) => pengvin_core::paths::config_file(),
        }
    }

    pub fn own(&self) -> Source {
        self.profile.clone().map_or(Source::File, Source::Profile)
    }

    pub fn profiles(&self) -> Vec<String> {
        let mut names = match &self.loaded {
            Ok(loaded) => loaded.resolved.profiles.clone(),
            Err(_) => self.profile.clone().into_iter().collect(),
        };
        names.sort();
        names
    }

    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.loaded.as_ref().ok()?.entries.iter().find(|entry| entry.key == key)
    }

    pub fn groups(&self, diagnostics: bool) -> Vec<&'static str> {
        let mut groups = Vec::new();
        for entry in self.loaded.iter().flat_map(|loaded| &loaded.entries) {
            if (diagnostics || !entry.diagnostic) && !groups.contains(&entry.group) {
                groups.push(entry.group);
            }
        }
        groups.sort_by_key(|name| match *name {
            "General" => 0,
            "Display" => 1,
            "Graphics" => 2,
            "Input" => 3,
            "System" => 4,
            "Paths" => 5,
            _ => 6,
        });
        groups
    }
}

fn entries(resolved: &Resolved) -> Vec<Entry> {
    let mut entries = resolved.entries();
    use pengvin_gpu::vk::dlssg::Mode;
    let display = &resolved.settings.display;
    let generation_source = entries.iter().find(|e| e.key == if display.xefg { "display.xefg" } else { "display.dlss_frame_generation" }).map(|e| e.source.clone());
    entries.retain(|entry| match entry.key.as_str() {
        "input.style" | "display.dlss" | "display.dlss_frame_generation" | "display.xefg" => false,
        "display.dlss_frame_generation_frames" => display.frame_generation || display.dlss_frame_generation != Mode::Off,
        _ => true,
    });
    let fsr = display.fidelityfx().preset().is_some();
    let fsr_path = resolved.settings.paths.fsr4();
    for entry in &mut entries {
        entry.group = match entry.key.as_str() {
            "audio.controller_speaker" => "Input",
            "audio.speakers" => "General",
            "title.skip_bink" | "title.splash" | "title.menu" | "run.precompile" | "run.rest" => "General",
            "display.upscaler" | "display.render_scale" | "display.upscaler_quality" | "display.frame_generation"
            | "display.dlss" | "display.dlss_frame_generation" | "display.dlss_frame_generation_frames"
            | "display.vignette" | "display.depth_of_field" | "display.heat_haze" => "Graphics",
            _ if matches!(entry.group, "Run" | "Title" | "Driver") => "System",
            _ => entry.group,
        };
        match entry.key.as_str() {
            "input.key_binds" => {
                entry.help = match &resolved.settings.input.key_binds {
                    rico::settings::KeyBinds::File(path) if settings::binding_file(path).is_err() => "File missing or invalid.",
                    _ => "",
                };
            }
            "audio.mute" => {
                entry.group = "General";
                entry.title = "Mute audio".to_owned();
            }
            "display.render_scale" => entry.help = "Custom scale for built-in TAAU (0.5 to 1.0).",
            "game" => entry.help = "",
            "run.precompile" => entry.title = "Before launch".to_owned(),
            "run.rest" => entry.title = "Compile remaining shaders after exit".to_owned(),
            "display.hud_config" => entry.title = "MangoHud file".to_owned(),
            shared::FRAME_INTERVAL => {
                let mut options = vec![Choice::new(&Interval::Title, "Title default")];
                for (label, ms) in shared::RATES {
                    let interval = if shared::same_interval(display.frame_interval, Interval::Ms(ms)) {
                        display.frame_interval
                    } else {
                        Interval::Ms(shared::written_ms(ms))
                    };
                    options.push(Choice::new(&interval, label));
                }
                entry.shape = Shape::Choice { options, open: true };
            }
            shared::UPSCALER => {
                let selected = display.selected_upscaler();
                entry.value = Some(Choice::new(&selected, "").value);
                entry.help = match selected {
                    Upscaler::Xess if !resolved.settings.verified_xess() => "XeSS installs before launch.",
                    Upscaler::Xess => "Intel XeSS on Vulkan.",
                    Upscaler::Dlss if !Step::Dlss.installed(&resolved.settings) => "First launch builds Preset M. Up to 1.9 GB to download.",
                    Upscaler::Dlss => "Preset M uses FP8 when available.",
                    _ if fsr && !fsr_path.join(DLL).is_file() => "AMD FSR installs before launch.",
                    _ => "",
                };
            }
            shared::UPSCALER_QUALITY => {
                match display.selected_upscaler() {
                    Upscaler::Xess => entry.title = "XeSS quality".into(),
                    Upscaler::Dlss => entry.title = "DLSS quality".into(),
                    Upscaler::Fsr3 | Upscaler::Fsr4 => entry.title = "FSR quality".into(),
                    _ => {}
                }
                if display.upscaler == Upscaler::Title {
                    entry.shape = Fsr4Preset::choices(display.upscaler);
                    if display.upscaler_quality == Fsr4Preset::UltraPerformance {
                        entry.value = Some(Choice::new(&Fsr4Preset::Performance, "").value);
                    }
                }
                entry.help = match display.upscaler {
                    Upscaler::Off => "Requires upscaling.",
                    Upscaler::Title if display.render_scale.is_some() => "Overridden by render scale.",
                    Upscaler::Title if !resolved.settings.title.menu => "Requires the PengVIn page in the pause menu (General).",
                    _ => "",
                };
            }
            shared::FRAME_GENERATION => {
                let mode = match display.dlss_frame_generation {
                    _ if display.xefg => "xefg",
                    Mode::Xefg => "xefg",
                    Mode::Full => "full",
                    Mode::Lite => "lite",
                    Mode::Off if display.frame_generation => "fsr",
                    Mode::Off => "off",
                };
                entry.value = Some(mode.into());
                entry.shape = Shape::Choice {
                    open: false,
                    options: [("off","Off"), ("fsr","FSR"), ("lite","DLSS Lite"), ("full","DLSS Full"), ("xefg","Intel XeFG 2×")]
                        .into_iter().filter(|(value, _)| fsr || *value == "off").map(|(value,label)| Choice::new(&value,label)).collect(),
                };
                if (display.xefg || display.dlss_frame_generation != Mode::Off) && let Some(source) = &generation_source {
                    entry.source = source.clone();
                }
                entry.help = if !fsr { "Choose FSR, DLSS or XeSS upscaling." }
                    else if display.xefg && !Step::Xefg.installed(&resolved.settings) { "Intel XeFG installs before launch." }
                    else if display.frame_generation && !fsr_path.join(FRAMEGEN_DLL).is_file() { "FSR frame generation installs before launch." }
                    else if display.dlss_frame_generation != Mode::Off && !Step::Dlssg.installed(&resolved.settings) { "DLSS Frame Generation installs before launch." }
                    else { "Independent of the upscaler. Disabled during benchmarks." };
            }
            "display.dlss_frame_generation_frames" => {
                entry.title = "Multiplier".into();
                let labels = ["2×","3×","4×","5×","6×"];
                let count = if display.frame_generation { 1 } else { labels.len() };
                if display.frame_generation { entry.value = Some(2.into()); }
                entry.shape = Shape::Choice { open:false, options: labels[..count].iter().enumerate()
                    .map(|(i,label)| Choice::new(&(i+2),label)).collect() };
                entry.help = if display.frame_generation { "FSR adds one frame per rendered frame." }
                    else { "Includes the rendered frame. Limited by the driver and swapchain." };
            }
            _ => {}
        }
    }
    entries.retain(|entry| !matches!(entry.key.as_str(),
        "dev.lod_scale" | "dev.mip_bias" | "dev.fsr_sharpness" | "dev.lighting_first" | "dev.shadow_batch" | "dev.title_set" | "dev.audio_capture" | "dev.recording_threads" | "dev.recording_async_compute"
    ));
    entries
}

pub fn frame_interval(raw: &str) -> Result<toml::Value, &'static str> {
    let error = "Enter a frame rate from 1 to 1,000 FPS, or 0 for uncapped.";
    let rate = raw.parse::<f64>().map_err(|_| error)?;
    if rate == 0.0 {
        return Ok(toml::Value::Float(0.0));
    }
    if !(1.0..=1000.0).contains(&rate) {
        return Err(error);
    }
    Ok(toml::Value::Float(1000.0 / rate))
}

pub fn s(text: impl AsRef<str>) -> SharedString {
    SharedString::from(text.as_ref())
}

pub fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

pub fn strings(items: impl IntoIterator<Item = impl AsRef<str>>) -> ModelRc<SharedString> {
    model(items.into_iter().map(s).collect())
}

pub fn short(path: &Path) -> String {
    match path.strip_prefix(pengvin_core::paths::home()) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

/// A check's text with every path in it made short: the home folder as `~` and the middle of a long path left
/// out, so the sentence wraps between words instead of inside a path.
pub fn readable(text: &str, home: &Path) -> String {
    text.split(' ').map(|word| readable_word(word, home)).collect::<Vec<_>>().join(" ")
}

fn readable_word(word: &str, home: &Path) -> String {
    let end = word.trim_end_matches([':', ',', ';', '.', ')']).len();
    let (path, tail) = word.split_at(end);
    if !path.starts_with('/') {
        return word.to_owned();
    }
    let path = match Path::new(path).strip_prefix(home) {
        Ok(rest) if home != Path::new("/") && !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.to_owned(),
    };
    let parts: Vec<&str> = path.split('/').collect();
    if path.chars().count() <= 32 || parts.len() <= 4 {
        return format!("{path}{tail}");
    }
    // Its first part (`~` or the root's empty name) and its last two.
    format!("{}/…/{}{tail}", parts[0], parts[parts.len() - 2..].join("/"))
}

fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn label(entry: &Entry) -> String {
    let Some(value) = &entry.value else {
        return if entry.key == shared::OUTPUT { "Default" } else { "Unset" }.to_owned();
    };
    if let Shape::Choice { options, .. } = &entry.shape
        && let Some(option) = options.iter().find(|option| option.value == *value)
    {
        return option.label.to_owned();
    }
    if entry.key == shared::FRAME_INTERVAL && let Some(ms) = value.as_float() {
        return format!("{} FPS", shared::fps(ms));
    }
    match value {
        toml::Value::Boolean(true) => "On".into(),
        toml::Value::Boolean(false) => "Off".into(),
        _ => plain(value),
    }
}

pub(super) fn bytes(count: u64) -> String {
    match count {
        0 => "empty".to_owned(),
        1..1024 => format!("{count} B"),
        1024..1_048_576 => format!("{} KB", count / 1024),
        _ => format!("{:.1} MB", count as f64 / 1_048_576.0),
    }
}

pub(super) fn ago(when: SystemTime) -> String {
    let seconds = when.elapsed().map(|passed| passed.as_secs()).unwrap_or(0);
    match seconds {
        0..=89 => "just now".to_owned(),
        90..=5399 => format!("{} minutes ago", (seconds + 30) / 60),
        5400..=129_599 => format!("{} hours ago", (seconds + 1800) / 3600),
        _ => format!("{} days ago", (seconds + 43_200) / 86_400),
    }
}

pub fn profiles(snapshot: &Snapshot) -> Vec<ProfileItem> {
    let colour = |index: usize| {
        let rgb = PROFILE_COLOURS[index % PROFILE_COLOURS.len()];
        Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    };
    let explicit = |name: Option<&str>| {
        let counts = snapshot.loaded.as_ref().ok().map(|loaded| &loaded.resolved.explicit);
        counts.and_then(|counts| counts.get(&name.map(str::to_owned))).map_or(0, |count| *count as i32)
    };
    let default = ProfileItem {
        name: s("default"),
        colour: colour(0),
        active: snapshot.profile.is_none(),
        overrides: explicit(None),
    };
    let named = snapshot.profiles().into_iter().enumerate().map(|(index, name)| ProfileItem {
        colour: colour(index + 1),
        active: snapshot.profile.as_deref() == Some(&name),
        overrides: explicit(Some(&name)),
        name: s(name),
    });
    std::iter::once(default).chain(named).collect()
}

/// The Settings group that shows a key, and whether it is a diagnostic one.
pub fn group_of<'a>(entries: &'a [Entry], key: &str) -> Option<(&'a str, bool)> {
    entries.iter().find(|entry| entry.key == key).map(|entry| (entry.group, entry.diagnostic))
}

pub fn checks(snapshot: &Snapshot) -> Vec<CheckItem> {
    let check = |title: &str, detail: String, mark: Mark, action: CheckAction| CheckItem {
        title: s(title),
        detail: s(detail),
        mark,
        action,
    };
    let home = pengvin_core::paths::home();
    let loaded = match &snapshot.loaded {
        Ok(loaded) => loaded,
        Err(failure) => {
            let detail = snapshot.repair.as_ref().map_or_else(
                || readable(failure.message(), &home),
                |(key, _)| format!("Invalid setting: {key}"),
            );
            return vec![check("config.toml", detail, Mark::Problem, CheckAction::Settings)];
        }
    };
    let settings = &loaded.resolved.settings;
    let problems: &[Failure] = loaded.plan.as_ref().err().map_or(&[], Vec::as_slice);
    let mut checks: Vec<CheckItem> = problems.iter().map(|problem| {
        let (title, detail, action) = match problem {
            Failure::Game(_) => {
                let detail = match &settings.game {
                    None => "Requires game_scarlett_master.exe and shaders.rpf.".to_owned(),
                    Some(path) if !path.is_dir() => short(path),
                    Some(_) => readable(problem.message(), &home),
                };
                ("Title folder", detail, CheckAction::ChooseGame)
            }
            Failure::Config(message) if let Some(why) = message.strip_prefix("input.key_binds: ") => {
                ("Key bindings", why.to_owned(), CheckAction::Bindings)
            }
            Failure::Driver(_) if loaded.driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path()) => {
                ("Vulkan driver", "Patched RADV not installed.".to_owned(), CheckAction::Setup)
            }
            Failure::Driver(_) => ("Vulkan driver", readable(problem.message(), &home), CheckAction::None),
            _ => ("PengVIn", readable(problem.message(), &home), CheckAction::None),
        };
        check(title, detail, Mark::Problem, action)
    }).collect();
    for note in loaded.plan.iter().flatten() {
        let (title, detail, action) = match note {
            Note::Mesa(_) => ("Vulkan driver", "Patched RADV needs an update.", CheckAction::Setup),
            Note::Graphics(step, _) => (step.title(), "Installs before launch.", CheckAction::Setup),
            Note::Hud => ("MangoHud", "Overlay not installed.", CheckAction::None),
            Note::Memory => ("Memory limit unavailable", "Requires systemd-run.", CheckAction::None),
            Note::Settings(message) => ("Settings", message.as_str(), CheckAction::None),
        };
        checks.push(check(title, detail.to_owned(), Mark::Note, action));
    }
    if !problems.iter().any(|problem| matches!(problem, Failure::Game(_)))
        && let Some(game) = &settings.game
    {
        checks.push(check("Title folder", short(game), Mark::Ok, CheckAction::None));
    }
    if !problems.iter().any(|problem| matches!(problem, Failure::Driver(_)))
        && !loaded.plan.iter().flatten().any(|note| matches!(note, Note::Mesa(_)))
    {
        let driver = match loaded.driver.family {
            settings::Family::Radv => "RADV",
            settings::Family::Mesa => "Mesa",
            settings::Family::Nvidia => "NVIDIA",
        };
        checks.push(check("Vulkan driver", driver.to_owned(), Mark::Ok, CheckAction::None));
    }
    checks
}

pub fn headline(snapshot: &Snapshot) -> &'static str {
    let Ok(loaded) = &snapshot.loaded else {
        return "Configuration error";
    };
    match &loaded.plan {
        Ok(_) => "Ready to play",
        Err(problems) if problems.iter().any(|problem| matches!(problem, Failure::Game(_))) => {
            if loaded.resolved.settings.game.as_ref().is_some_and(|path| path.is_dir()) {
                "Title files missing"
            } else {
                "Title folder not found"
            }
        }
        Err(problems) if problems.iter().any(|problem| matches!(problem, Failure::Driver(_))) => "Vulkan driver not found",
        Err(_) => "Not ready",
    }
}

/// Home's caption: the profile, the console and the output size Play will use.
pub fn caption(snapshot: &Snapshot) -> String {
    if snapshot.loaded.is_err() {
        return String::new();
    }
    let profile = format!("Profile {}", snapshot.profile.as_deref().unwrap_or("default"));
    let console = snapshot.entry("title.console").map(label);
    let output = snapshot.entry(shared::OUTPUT).and_then(|entry| entry.value.as_ref().map(|_| label(entry)));
    std::iter::once(profile).chain(console).chain(output).collect::<Vec<_>>().join(" · ")
}

pub struct LastRun {
    pub title: String,
    pub detail: String,
    pub bad: bool,
}

pub fn last(last: &Last) -> LastRun {
    let outcome = match last.outcome {
        Outcome::Exited => "Exited normally".to_owned(),
        Outcome::DeviceLost => "GPU device lost".to_owned(),
        Outcome::Killed => "Stopped".to_owned(),
        Outcome::Interrupted => "Interrupted".to_owned(),
        Outcome::Failed => format!("Failed (exit {})", last.exit_code),
    };
    let started: String = last.started.replace('T', " ").chars().take(16).collect();
    let mut detail = vec![outcome];
    if let Some(profile) = &last.profile {
        detail.push(format!("profile {profile}"));
    }
    LastRun {
        title: format!("Last played {started}"),
        detail: detail.join(" · "),
        bad: last.outcome != Outcome::Exited,
    }
}

/// The folders a run uses. A folder that is not there yet has no path to open.
pub fn places(snapshot: &Snapshot) -> Vec<Place> {
    let place = |label: &str, icon: &str, path: &Path| Place {
        label: s(label),
        icon: s(icon),
        shown: s(short(path)),
        path: s(if path.is_dir() { path.to_string_lossy() } else { "".into() }),
    };
    let mut places = Vec::new();
    if let Ok(loaded) = &snapshot.loaded {
        let settings = &loaded.resolved.settings;
        if let Some(game) = &settings.game {
            places.push(place("Title", "folder", game));
        }
        places.push(place("Saves", "save", &settings.paths.saves));
        places.push(place("Logs", "file", &settings.paths.logs));
        places.push(place("Shader cache", "layers", &settings.paths.cache));
    }
    places
}

pub fn overrides(snapshot: &Snapshot) -> Vec<Override> {
    let own = snapshot.own();
    snapshot
        .loaded
        .iter()
        .flat_map(|loaded| &loaded.entries)
        .filter(|entry| entry.source == own)
        .map(|entry| Override {
            key: s(&entry.key),
            title: s(&entry.title),
            value: s(label(entry)),
        })
        .collect()
}

/// Sub-sections of the larger groups on the Settings page; presentation only. A key of these groups missing here
/// shows under Other, and the other groups show as one section with the group's name.
const SECTIONS: &[(&str, &str, &[&str])] = &[
    ("General", "Title", &["game", "audio.mute", "audio.speakers", "title.skip_bink", "title.splash", "title.menu"]),
    ("General", "Shader compilation", &["run.precompile", "run.rest"]),
    ("Display", "Window", &["display.output", "display.fullscreen", "display.monitor", "display.frame_interval", "display.frame_start", "display.vsync"]),
    (
        "Display",
        "Overlays",
        &[
            "display.perf_hud",
            "display.perf_hud_corner",
            "display.perf_hud_scale",
            "display.perf_hud_alpha",
            "display.perf_hud_background",
            "display.hud",
            "display.hud_config",
        ],
    ),
    ("Display", "HDR", &["display.hdr", "display.hdr_peak", "display.hdr_paper_white", "display.hdr_ui_white"]),
    ("Graphics", "Rendering", &["display.upscaler", "display.upscaler_quality", "display.frame_generation", "display.dlss", "display.dlss_frame_generation", "display.dlss_frame_generation_frames", "display.render_scale"]),
    ("Graphics", "Effects", &["display.vignette", "display.depth_of_field", "display.heat_haze"]),
    ("Input", "Controls", &["input.keyboard_mouse", "input.key_binds"]),
    ("Input", "Mouse", &["input.mouse_sensitivity", "input.mouse_aim_sensitivity", "input.mouse_tune"]),
    ("Input", "Controller", &["audio.controller_speaker", "input.adaptive_triggers"]),
    ("System", "Diagnostics", &["run.performance_history"]),
    ("System", "Hardware", &["title.console", "driver.vulkan", "title.affinity"]),
    ("System", "Memory", &["run.keep_free", "run.compile_keep_free", "run.swap_max"]),
];

/// The section a key shows under on the Settings page, and that section's place in its group.
pub fn section(entry: &Entry) -> ((usize, usize), &'static str) {
    for (section, (group, title, keys)) in SECTIONS.iter().enumerate() {
        if *group == entry.group && let Some(row) = keys.iter().position(|key| *key == entry.key) {
            return ((section, row), title);
        }
    }
    if SECTIONS.iter().any(|(group, _, _)| *group == entry.group) {
        return ((usize::MAX, 0), "Other");
    }
    ((0, 0), entry.group)
}

/// Whether a row answers a search: every word of the query is in its title, its key or its help line, in any case.
/// An empty query matches every row.
pub fn matches(entry: &Entry, query: &str) -> bool {
    let text = format!("{}\n{}\n{}", entry.title, entry.key, entry.help).to_lowercase();
    query.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

/// Whether a query is a search at all: spaces alone are none.
pub fn searching(query: &str) -> bool {
    !query.trim().is_empty()
}

/// The rows the Settings page lists, in its order, each with the section it shows under. With no search, the open
/// group's rows; with one, the matching rows of every group in `groups`, each section named with its group so rows
/// from two groups do not read as one section.
pub fn rows<'a>(entries: impl IntoIterator<Item = &'a Entry>, groups: &[&str], group: &str, query: &str) -> Vec<(&'a Entry, String)> {
    let searching = searching(query);
    let mut rows: Vec<&Entry> = entries
        .into_iter()
        .filter(|entry| match searching {
            true => groups.contains(&entry.group) && matches(entry, query),
            false => entry.group == group,
        })
        .collect();
    rows.sort_by_key(|entry| (groups.iter().position(|shown| *shown == entry.group), section(entry).0));
    rows.into_iter()
        .map(|entry| {
            let name = section(entry).1;
            let title = if searching && name != entry.group { format!("{} · {name}", entry.group) } else { name.to_owned() };
            (entry, title)
        })
        .collect()
}

pub fn setting(entry: &Entry, section: &str, own: &Source) -> SettingItem {
    let text = if entry.key == shared::FRAME_INTERVAL {
        entry.value.as_ref().and_then(toml::Value::as_float).map(shared::fps).unwrap_or_default()
    } else {
        entry.value.as_ref().map(plain).unwrap_or_default()
    };
    let (kind, choices, chosen, open) = match &entry.shape {
        Shape::Switch => (SettingKind::Toggle, Vec::new(), -1, false),
        Shape::Text => (SettingKind::Text, Vec::new(), -1, false),
        Shape::Path => (SettingKind::Path, Vec::new(), -1, false),
        Shape::Choice { options, open } => {
            let chosen = options.iter().position(|option| Some(&option.value) == entry.value.as_ref());
            let labels = options.iter().map(|option| option.label).collect();
            (SettingKind::Choice, labels, chosen.map_or(-1, |index| index as i32), *open)
        }
    };
    SettingItem {
        key: s(&entry.key),
        section: s(section),
        title: s(&entry.title),
        help: s(entry.help),
        kind,
        on: entry.value == Some(toml::Value::Boolean(true)),
        text: s(text),
        placeholder: s(match entry.key.as_str() {
            shared::FRAME_INTERVAL => "0",
            shared::OUTPUT => "2560x1440",
            _ => "Unset",
        }),
        choices: strings(choices),
        chosen,
        shown: s(label(entry)),
        open,
        here: entry.source == *own,
        unavailable: false,
    }
}

pub fn settings_place(snapshot: &Snapshot) -> String {
    let file = short(&snapshot.file());
    match &snapshot.profile {
        Some(profile) => format!("{file} [profile.{profile}]"),
        None => file,
    }
}

pub fn component(step: Step) -> Component {
    match step {
        Step::Mesa => Component::Mesa,
        Step::Fsr4 => Component::Fsr4,
        Step::Dlss => Component::Dlss,
        Step::Dlssg => Component::Dlssg,
        Step::Xess => Component::Xess,
        Step::Xefg => Component::Xefg,
    }
}

pub fn step(status: &Status) -> StepItem {
    let title = status.step.title();
    let (state, meta) = match (status.step, &status.state) {
        (_, Kept::Current) => (StepState::Done, short(&status.place)),
        (_, Kept::Stale) => (StepState::Needed, "Update required".to_owned()),
        (Step::Mesa, Kept::Missing) => (StepState::Needed, "Required for this profile".to_owned()),
        (Step::Mesa, Kept::Unused) => (StepState::Skipped, "Not used by this profile".to_owned()),
        (_, Kept::Missing) => (StepState::Needed, "Installs before launch".to_owned()),
        (_, Kept::Unused) => (StepState::Optional, "Optional".to_owned()),
    };
    StepItem {
        component: component(status.step),
        title: s(title),
        state,
        meta: s(meta),
        install_command: SharedString::default(),
        progress: 0.0,
    }
}

pub fn setup_failure(step: &mut StepItem, failure: &Failure) {
    step.state = StepState::Failed;
    step.meta = match failure {
        Failure::Packages(missing) => {
            if let Some(command) = &missing.command {
                step.install_command = s(command);
            }
            s(format!("Missing: {}", missing.names))
        }
        Failure::Requirement(_) if step.component == Component::Mesa => {
            s("Couldn’t create the Python virtual environment. See the installation log.")
        }
        Failure::Requirement(reason) => s(reason),
        Failure::Fetch(_) => s("Download failed"),
        Failure::Build(_) => s("Build failed"),
        Failure::Locked(_) => s("Installation already in progress"),
        _ => s("Installation failed"),
    };
}

pub fn running() -> String {
    format!("Running build {} ({})", revision::SHORT, revision::DATE)
}

pub fn log_item(file: &logs::File) -> LogItem {
    LogItem {
        name: s(file.path.file_name().unwrap_or_default().to_string_lossy()),
        path: s(file.path.to_string_lossy()),
        when: s(format!("{} · {}", ago(file.modified), bytes(file.size))),
        live: false,
    }
}

pub fn live_item() -> LogItem {
    LogItem {
        name: s("Live output"),
        path: s(""),
        when: s("running"),
        live: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_text_paths_are_short() {
        let home = Path::new("/home/player");
        assert_eq!(
            readable("mesa: the RADV in /home/player/.local/share/PengVIn/deps/mesa-inst was built with other options", home),
            "mesa: the RADV in ~/…/deps/mesa-inst was built with other options"
        );
        assert_eq!(readable("no folder at /home/player/games/title.", home), "no folder at ~/games/title.");
        assert_eq!(readable("see /usr/lib/x86_64-linux-gnu/dri/radeonsi_drv.so: missing", home), "see /…/dri/radeonsi_drv.so: missing");
        assert_eq!(readable("plain words, no paths", home), "plain words, no paths");
    }

    #[test]
    fn edit_setting_opens_its_group() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        std::fs::write(&file, "[display]\nvsync = true\n").unwrap();
        let entries = settings::resolve(Some(&file), None, &[]).unwrap().entries();
        assert_eq!(group_of(&entries, "display.vsync"), Some(("Display", false)));
        assert_eq!(group_of(&entries, "display.nothing"), None);
    }

    /// Every setting on the defaults, read once for the search tests.
    fn entries() -> &'static [Entry] {
        static ENTRIES: std::sync::LazyLock<Vec<Entry>> = std::sync::LazyLock::new(|| {
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("config.toml");
            std::fs::write(&file, "").unwrap();
            super::entries(&settings::resolve(Some(&file), None, &[]).unwrap())
        });
        &ENTRIES
    }

    fn keys(rows: &[(&Entry, String)]) -> Vec<String> {
        rows.iter().map(|(entry, _)| entry.key.clone()).collect()
    }

    /// Each value in the order rows first show it.
    fn runs<'a>(values: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
        let mut runs: Vec<&str> = values.collect();
        runs.dedup();
        runs
    }

    fn sections<'a>(rows: &'a [(&Entry, String)]) -> Vec<&'a str> {
        runs(rows.iter().map(|(_, section)| section.as_str()))
    }

    #[test]
    fn no_search_lists_the_open_group_in_section_order() {
        let entries = entries();
        let groups = ["Display", "Input"];
        let rows = rows(entries, &groups, "Display", "");
        let display = entries.iter().filter(|entry| entry.group == "Display").count();
        assert_eq!(rows.len(), display);
        assert!(rows.iter().all(|(entry, _)| entry.group == "Display"));
        assert_eq!(sections(&rows), ["Window", "Overlays", "HDR"]);
        // Spaces alone are no search.
        assert!(!searching("  "));
        assert_eq!(keys(&super::rows(entries, &groups, "Display", "  ")), keys(&rows));
    }

    #[test]
    fn a_search_lists_the_matches_of_every_shown_group_in_rail_order() {
        let entries = entries();
        // Open on Input, a key search in any case finds just that Display row, under its group's section.
        let found = rows(entries, &["Display", "Input"], "Input", "DISPLAY.PERF_HUD_ALPHA");
        assert_eq!(keys(&found), ["display.perf_hud_alpha"]);
        assert_eq!(sections(&found), ["Display · Overlays"]);
        // A group the rail does not show (diagnostics off) stays out of a search.
        assert!(!rows(entries, &["Display", "Input"], "Display", "mouse").is_empty());
        assert!(rows(entries, &["Display"], "Display", "mouse").is_empty());
        // No match anywhere leaves no row, and with it no section title.
        assert!(rows(entries, &["Display", "Input"], "Display", "nothing-has-this").is_empty());
        // Matches in several groups follow the rail's order, each group in one run, each section once.
        let wide = rows(entries, &["Input", "Display"], "Display", "e");
        assert_eq!(runs(wide.iter().map(|(entry, _)| entry.group)), ["Input", "Display"]);
        let titles = sections(&wide);
        let mut once = titles.clone();
        once.sort_unstable();
        once.dedup();
        assert_eq!(titles.len(), once.len(), "a section shows twice: {titles:?}");
    }

    #[test]
    fn search_needs_every_word_in_the_title_key_or_help() {
        let entries = entries();
        let vsync = entries.iter().find(|entry| entry.key == "display.vsync").unwrap();
        // A word only one row's help line holds.
        let (help, word) = entries
            .iter()
            .find_map(|entry| {
                let only_help = |word: &&str| {
                    let word = word.to_lowercase();
                    word.len() >= 5 && !entry.key.contains(&word) && !entry.title.to_lowercase().contains(&word)
                };
                entry.help.split(|c: char| !c.is_alphanumeric()).find(only_help).map(|word| (entry, word.to_uppercase()))
            })
            .unwrap();
        let cases = [
            ("title in capitals", vsync, vsync.title.to_uppercase(), true),
            ("a help line word", help, word, true),
            ("every word there", vsync, "display vsync".to_owned(), true),
            ("one word missing", vsync, "display nothing-has-this".to_owned(), false),
        ];
        for (name, entry, query, want) in cases {
            assert_eq!(matches(entry, &query), want, "case {name}: {} for {query:?}", entry.key);
        }
    }

    #[test]
    fn every_sectioned_key_is_a_setting() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("config.toml");
        std::fs::write(&file, "").unwrap();
        let entries = settings::resolve(Some(&file), None, &[]).unwrap().entries();
        for &(_, _, keys) in SECTIONS {
            for key in keys {
                assert!(entries.iter().any(|entry| entry.key == *key), "{key} is not a setting");
            }
        }
    }
}
