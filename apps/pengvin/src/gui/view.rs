use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pengvin_core::config::{Choice, Entry, Shape, Source};
use pengvin_gui::slint::{Color, ModelRc, SharedString, VecModel};
use pengvin_gui::{
    CheckAction, CheckItem, CheckPart, Component, LogItem, Mark, Override, Place, ProfileItem, SettingItem, SettingKind, StepItem,
    StepState,
};

use pengvin_hle::modules::fidelityfx::FRAMEGEN_DLL;
use pengvin_loader::frame_rate::Interval;
use pengvin_loader::resolution::{Fsr4Preset, Upscaler};

use crate::graphics_ui;
use crate::install::{self, Installed};
use crate::pengvin_menu::shared;
use crate::revision;
use crate::run::Outcome;
use crate::run::bus::Bus;
use crate::run::driver::{self, Driver};
use crate::run::failure::Failure;
use crate::run::plan::{Note, Plan};
use crate::run::record::{self, Last};
use crate::settings::{self, Resolved, layout};
use crate::setup::{self, State as Kept, Status, Step};

use super::logs;

const PROFILE_COLOURS: [u32; 6] = [0xdc1a43, 0x7d8cff, 0x4cc38a, 0xffb02e, 0xf2413f, 0xb4abae];

pub struct Loaded {
    pub resolved: Resolved,
    pub entries: Vec<Entry>,
    pub graphics: Vec<graphics_ui::Row>,
    /// The keys the open layer sets off the value they would fall back to: those a reset would change.
    pub resettable: BTreeSet<String>,
    pub plan: Result<Vec<Note>, Vec<Failure>>,
    pub driver: Driver,
    /// How the card the title runs on reaches the CPU, when it hangs off a PCIe link.
    pub bus: Option<Bus>,
    pub components: [Status; Step::ALL.len()],
    pub last: Option<Last>,
}

pub struct Snapshot {
    pub profile: Option<String>,
    /// The file asked for; None is the usual one.
    requested: Option<PathBuf>,
    pub loaded: Result<Loaded, Failure>,
    pub repair: Option<(String, String)>,
    pub installed: Option<Installed>,
    pub runs_installed: bool,
    pub wayland_mailbox: bool,
    pub connectors: Vec<pengvin_linux::drm::ConnectorInfo>,
    pub played: crate::playtime::Played,
    pub achievements: Vec<pengvin_core::achievements::AchievementView>,
}

impl Snapshot {
    /// Reads this config file, or the usual one when None.
    pub fn read_from(file: Option<&Path>, profile: Option<String>) -> Self {
        let connectors = pengvin_linux::drm::connected_connectors();
        let loaded = settings::resolve(file, profile.as_deref(), &[]).and_then(|resolved| {
            let gpus = driver::gpus();
            let driver = Driver::choose(&resolved.settings, &gpus);
            let bus = Bus::of(&gpus);
            let graphics = graphics_ui::rows(&resolved)?;
            let mut entries = entries(&resolved, &connectors);
            if !resolved.settings.display.ray_regeneration && !driver.supports_ray_regeneration(&gpus) {
                entries.retain(|entry| entry.key != "display.ray_regeneration");
            }
            Ok(Loaded {
                entries,
                resettable: resettable(&resolved, &graphics)?,
                graphics,
                plan: Plan::inspect(&resolved.settings, &resolved.file, &driver, bus.as_ref()).map(|(_, notes)| notes),
                bus,
                components: setup::status(&resolved.settings, &Driver::preferred(&resolved.settings, &gpus)),
                last: record::last(&resolved.settings.paths.logs),
                driver,
                resolved,
            })
        });
        Self {
            repair: loaded.is_err().then(|| {
                let path = file.map_or_else(pengvin_core::paths::config_file, Path::to_path_buf);
                let text = std::fs::read_to_string(path).ok()?;
                let (key, _) = settings::repair_line(&text)?;
                Some((key, text))
            }).flatten(),
            played: crate::playtime::read(profile.as_deref()),
            achievements: pengvin_core::achievements::list_for_profile(profile.as_deref()),
            profile,
            requested: file.map(Path::to_path_buf),
            loaded,
            installed: install::installed(),
            runs_installed: install::runs_installed(),
            wayland_mailbox: pengvin_gpu::vk::swapchain::probe_wayland_mailbox(),
            connectors,
        }
    }

    pub fn file(&self) -> PathBuf {
        match &self.loaded {
            Ok(loaded) => loaded.resolved.file.clone(),
            Err(_) => self.requested.clone().unwrap_or_else(pengvin_core::paths::config_file),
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

    /// Whether the open profile sets `key` itself, rather than inherits it.
    pub fn sets(&self, key: &str) -> bool {
        let own = self.own();
        self.loaded.iter().flat_map(|loaded| loaded.resolved.entries()).any(|entry| entry.key == key && entry.source == own)
    }

    pub fn reset(&self, group: &str) -> Vec<String> {
        let own = self.own();
        self.loaded
            .iter()
            .filter(|_| group == "Graphics")
            .flat_map(|loaded| loaded.resolved.entries())
            .filter(|entry| entry.source == own && self::group(entry) == group)
            .map(|entry| entry.key)
            .collect()
    }

    pub fn groups(&self, diagnostics: bool) -> Vec<&'static str> {
        let mut groups = Vec::new();
        for entry in self.loaded.iter().flat_map(|loaded| &loaded.entries) {
            if (diagnostics || !entry.diagnostic) && !groups.contains(&entry.group) {
                groups.push(entry.group);
            }
        }
        groups.sort_by_key(|name| layout::GROUPS.iter().position(|group| group == name).unwrap_or(layout::GROUPS.len()));
        groups
    }
}

/// The keys a reset would change, from the raw values: [`entries`] rewrites some for display. Graphics rows
/// fall back to their preset's values, the rest to [`settings::fallback`].
fn resettable(resolved: &Resolved, graphics: &[graphics_ui::Row]) -> Result<BTreeSet<String>, Failure> {
    let own = resolved.profile.clone().map_or(Source::File, Source::Profile);
    let fallback = settings::fallback(resolved)?;
    let mut keys: BTreeSet<String> = graphics.iter().filter(|row| row.resettable()).map(|row| row.entry.key.clone()).collect();
    for entry in resolved.entries() {
        if entry.source != own || graphics.iter().any(|row| row.entry.key == entry.key) {
            continue;
        }
        let under = fallback.iter().find(|under| under.key == entry.key).and_then(|under| under.value.as_ref());
        let differs = match (entry.value.as_ref(), under) {
            (Some(value), Some(under)) => !graphics_ui::same(value, under),
            (value, under) => value.is_some() || under.is_some(),
        };
        if differs {
            keys.insert(entry.key);
        }
    }
    Ok(keys)
}

/// A setting's group from the layout; a diagnostic one keeps its section's.
pub(super) fn group(entry: &Entry) -> &'static str {
    layout::find(&entry.key).map_or(entry.group, |(row, _)| row.group)
}

fn entries(resolved: &Resolved, connectors: &[pengvin_linux::drm::ConnectorInfo]) -> Vec<Entry> {
    let mut entries = resolved.entries();
    use crate::settings::FrameGeneration;
    let display = &resolved.settings.display;
    let fsr_path = resolved.settings.paths.fsr4();
    let fsr_upscaler = resolved.settings.paths.fsr4_upscaler();
    let fsr_gen = display.frame_generation == FrameGeneration::Fsr;
    let mfg = fsr_gen && display.frame_generation_frames.get() >= 3;
    entries.retain(|entry| match entry.key.as_str() {
        key if layout::find(key).is_some_and(|(row, _)| row.ui == layout::Ui::Hidden) => false,
        "display.dlss_preset" | "display.ray_reconstruction" => display.upscaler == Upscaler::Dlss,
        "display.ray_regeneration" => display.can_regenerate(),
        "display.fsr4_model" => display.upscaler == Upscaler::Fsr4,
        "display.anti_aliasing" => display.upscaler == Upscaler::Off,
        "display.fsr_sharpness" => matches!(display.upscaler, Upscaler::Fsr4 | Upscaler::Fsr3),
        "display.frame_generation_frames" | "display.frame_generation_guard" => display.frame_generation != FrameGeneration::Off,
        "display.fsr_paced" => fsr_gen && !mfg,
        "display.mfg_lean" | "display.mfg_decisive" => mfg,
        "discord.custom_icon" | "discord.custom_small_icon" => {
            resolved.settings.discord.icon == settings::DiscordIcon::Custom
        }
        _ => true,
    });
    let fsr = display.fidelityfx().preset().is_some();
    for entry in &mut entries {
        entry.group = group(entry);
        match entry.key.as_str() {
            "input.key_binds" => {
                entry.help = match &resolved.settings.input.key_binds {
                    rico::settings::KeyBinds::File(path) if settings::binding_file(path).is_err() => "File missing or invalid.",
                    _ => "",
                };
            }
            "audio.mute" => entry.title = "Mute audio".to_owned(),
            "display.render_scale" => entry.help = "Custom scale for built-in TAAU (0.5 to 1.0).",
            "game" => entry.help = "",
            "run.precompile" => entry.title = "Before launch".to_owned(),
            "display.hud_config" => entry.title = "MangoHud file".to_owned(),
            shared::FRAME_INTERVAL => {
                let mut options = vec![Choice::new(&Interval::Title, "Title default")];
                // The launcher's caps and the screen's whole-refresh ones, fastest first.
                let mut rates: Vec<(String, f64)> = shared::RATES.iter().map(|&(label, ms)| (label.to_owned(), ms)).collect();
                for fps in shared::screen_hz(connectors, display.monitor.as_ref().map(|m| m.as_str())).into_iter().flat_map(shared::refresh_caps) {
                    let ms = 1000.0 / f64::from(fps);
                    if !rates.iter().any(|r| shared::same_interval(Interval::Ms(r.1), Interval::Ms(ms))) {
                        rates.push((format!("{fps} FPS"), ms));
                    }
                }
                rates.sort_by(|a, b| a.1.total_cmp(&b.1));
                for (label, ms) in rates {
                    let interval = if shared::same_interval(display.frame_interval, Interval::Ms(ms)) {
                        display.frame_interval
                    } else {
                        Interval::Ms(shared::written_ms(ms))
                    };
                    options.push(Choice::new(&interval, label));
                }
                entry.shape = Shape::Choice { options, open: true };
            }
            shared::PERF_HUD_ALPHA => {
                entry.value = entry.value.as_ref().map(graphics_ui::shortest);
                entry.shape = percent_choices(10, 100, 5, entry.value.as_ref());
                entry.help = "Level default is 90% in Ultra, 100% otherwise.";
            }
            shared::HUD_SCALE | shared::LIGHT_BAR_BRIGHTNESS => {
                let (first, last) = if entry.key == shared::HUD_SCALE { (80, 150) } else { (0, 100) };
                entry.value = entry.value.as_ref().map(graphics_ui::shortest);
                entry.shape = percent_choices(first, last, 5, entry.value.as_ref());
            }
            shared::GAMMA => {
                entry.shape = Shape::Choice { options: (0..=30u32).map(|step| Choice::new(&step, step.to_string())).collect(), open: false };
            }
            key if key.starts_with("display.fov_") => {
                use crate::pengvin_menu::gameplay_fov::{MAX_DEG, MIN_DEG, STEP_DEG};
                let current = entry.value.as_ref().and_then(toml::Value::as_integer);
                let options = (MIN_DEG..=MAX_DEG)
                    .filter(|deg| (deg - MIN_DEG) % STEP_DEG == 0 || current == Some(i64::from(*deg)))
                    .map(|deg| Choice::new(&deg, format!("{deg}°")))
                    .collect();
                entry.shape = Shape::Choice { options, open: false };
            }
            shared::PERF_HUD_BACKGROUND => {
                entry.value = entry.value.as_ref().map(graphics_ui::shortest);
                entry.shape = percent_choices(0, 100, 5, entry.value.as_ref());
                entry.help = "The figures stay as opaque as the overlay.";
            }
            shared::PERF_HUD_SCALE => {
                entry.value = entry.value.as_ref().map(graphics_ui::shortest);
                entry.shape = percent_choices(50, 200, 5, entry.value.as_ref());
            }
            shared::UPSCALER => {
                let selected = display.upscaler;
                entry.value = Some(Choice::new(&selected, "").value);
                entry.help = match selected {
                    Upscaler::Xess if !resolved.settings.verified_xess() => "XeSS installs before launch.",
                    Upscaler::Xess => "Intel XeSS on Vulkan.",
                    Upscaler::Dlss if !Step::Dlss.installed(&resolved.settings) => "Missing models install before launch. The first download can exceed 1 GB.",
                    _ if fsr && !fsr_upscaler.is_file() => "AMD FSR installs before launch.",
                    _ => "Renders lower, then upscales. FSR 4 needs RDNA 2+. DLSS and XeSS install in Setup.",
                };
            }
            "display.ray_reconstruction" => entry.help = "DLSS denoiser for ray tracing. Needs RDNA 3+. Restart required.",
            "display.dlss_preset" if display.ray_reconstruction.active().is_some() => entry.title = "Fallback DLSS preset".into(),
            shared::UPSCALER_QUALITY => {
                match display.upscaler {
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
                if let Shape::Choice { options, .. } = &mut entry.shape {
                    options.retain(|option| fsr || option.value.as_str() == Some("off"));
                }
                let missing = match display.frame_generation {
                    FrameGeneration::Off => false,
                    FrameGeneration::Fsr => !fsr_path.join(FRAMEGEN_DLL).is_file(),
                    FrameGeneration::Lite | FrameGeneration::Full => !Step::Dlssg.installed(&resolved.settings),
                    FrameGeneration::Xefg => !Step::Xefg.installed(&resolved.settings),
                    FrameGeneration::ApexNr => !Step::ApexNr.installed(&resolved.settings),
                };
                entry.help = match display.frame_generation {
                    _ if !fsr => "Choose FSR, DLSS or XeSS upscaling.",
                    FrameGeneration::ApexNr if missing => "Downloads Apex NR FG Beta from Apex Compute before launch.",
                    FrameGeneration::Xefg if missing => "Intel XeFG installs before launch.",
                    FrameGeneration::Fsr if missing => "FSR frame generation installs before launch.",
                    FrameGeneration::Lite | FrameGeneration::Full if missing => "DLSS Frame Generation installs before launch.",
                    _ => "Smoother motion, slightly more latency. Lite is cheaper than Full. Needs an upscaler.",
                };
            }
            "display.frame_generation_frames" => {
                entry.title = "Multiplier".into();
                let labels = ["2×","3×","4×","5×","6×"];
                let count = if fsr_gen { 4 } else { labels.len() };
                if fsr_gen {
                    entry.value = Some(i64::from(display.frame_generation_frames.get()).min(count as i64 + 1).into());
                }
                entry.shape = Shape::Choice { open:false, options: labels[..count].iter().enumerate()
                    .map(|(i,label)| Choice::new(&(i+2),*label)).collect() };
                entry.help = if mfg && !Step::FsrMfg.installed(&resolved.settings) { "FSR Multi-Frame Generation installs before launch." }
                    else if fsr_gen { "Includes the rendered frame. The screen shows at most its refresh rate." }
                    else { "Includes the rendered frame. Limited by the driver and swapchain." };
            }
            _ => {}
        }
    }
    entries.retain(|entry| !matches!(entry.key.as_str(), "dev.title_set" | "dev.audio_capture"));
    entries
}

pub fn frame_interval(raw: &str) -> Result<toml::Value, &'static str> {
    let error = "Enter a frame rate from 1 to 1,000 FPS, or 0 for uncapped.";
    let rate = raw.parse::<f64>().map_err(|_not_a_number| error)?;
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

pub fn imported_saves(done: &pengvin_hle::modules::ImportedSaves) -> Result<String, String> {
    let saves = |n: usize| if n == 1 { "1 save".to_owned() } else { format!("{n} saves") };
    let backup = done.kept.as_deref().map(|kept| format!(" Backup: {}", short(kept))).unwrap_or_default();
    match (done.imported, done.unchanged, done.failed) {
        (0, 0, 0) => Err("No saves in that folder.".to_owned()),
        (0, _, 0) => Ok("These saves are already here.".to_owned()),
        (0, _, failed) => Err(format!("Couldn’t import {}.", saves(failed))),
        (imported, _, 0) => Ok(format!("Imported {}.{backup}", saves(imported))),
        (imported, _, failed) => Err(format!("Imported {}. Couldn’t import {failed}.{backup}", saves(imported))),
    }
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

pub(super) fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The first choice of a list whose setting can be unset, and what unset means there.
pub fn unset_choice(key: &str) -> Option<&'static str> {
    match key {
        shared::PERF_HUD_ALPHA => Some("Level default"),
        shared::GAMMA => Some("Title default"),
        _ if key.starts_with("display.fov_") => Some("Title default"),
        _ => None,
    }
}

fn label(entry: &Entry) -> String {
    let Some(value) = &entry.value else {
        return match entry.key.as_str() {
            shared::OUTPUT => "Match monitor",
            key => unset_choice(key).unwrap_or("Unset"),
        }
        .to_owned();
    };
    if entry.key.starts_with("graphics.") {
        return graphics_ui::label(entry, value);
    }
    if let Shape::Choice { options, .. } = &entry.shape
        && let Some(option) = options.iter().find(|option| option.value == *value)
    {
        return option.label.to_string();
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
        parts: ModelRc::default(),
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
            Note::PageTables(_) => (
                "amdgpu.vm_update_mode",
                "Makes the title stutter. Remove it from the kernel command line.",
                CheckAction::None,
            ),
            // Home shows resizable BAR in the card's row, read from the same bus as this note.
            Note::Rebar(_) => continue,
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
        let (driver, mark) = driver(loaded.driver.family);
        checks.push(check("Vulkan driver", driver.to_owned(), mark, CheckAction::None));
    }
    checks.extend(loaded.bus.as_ref().map(card));
    checks
}

/// The Vulkan driver row. NVIDIA runs, but far from playable, so it is a warning rather than a tick.
fn driver(family: settings::Family) -> (&'static str, Mark) {
    match family {
        settings::Family::Radv => ("RADV", Mark::Ok),
        settings::Family::Nvidia => ("NVIDIA: not playable yet, with very low frame rates and visual errors.", Mark::Note),
    }
}

/// The card's row: resizable BAR and PCIe lanes. Either one short makes it a warning that opens to the fix.
fn card(bus: &Bus) -> CheckItem {
    let bar = bus.rebar().map(|on| if on { "Resizable BAR on" } else { "Resizable BAR off" });
    let lanes = match (bus.narrowed, bus.lanes) {
        (Some((lanes, max)), _) => Some(format!("PCIe x{lanes} of x{max}")),
        (None, lanes) => lanes.map(|lanes| format!("PCIe x{lanes}")),
    };
    let mut short = Vec::new();
    if bus.rebar() == Some(false) {
        let detail = if bus.runs_out() {
            "The title will run out of GPU memory. In the BIOS, turn on Above 4G Decoding and Re-Size BAR, and turn off CSM."
        } else {
            "The title's memory stays in system RAM. In the BIOS, turn on Above 4G Decoding and Re-Size BAR, and turn off CSM."
        };
        short.push(CheckPart { title: s("Resizable BAR off"), detail: s(detail), mark: Mark::Note });
    }
    if bus.narrowed.is_some() && let Some(lanes) = &lanes {
        let detail = "Use the top slot, and check the BIOS for lanes shared with M.2 drives or a second card.";
        short.push(CheckPart { title: s(lanes), detail: s(detail), mark: Mark::Note });
    }
    CheckItem {
        title: s("Graphics card"),
        detail: s(bar.map(str::to_owned).into_iter().chain(lanes).collect::<Vec<_>>().join(" · ")),
        mark: if short.is_empty() { Mark::Ok } else { Mark::Note },
        action: CheckAction::None,
        parts: model(short),
    }
}

pub fn checks_mark(checks: &[CheckItem], ready: bool) -> Mark {
    if !ready || checks.iter().any(|check| check.mark == Mark::Problem) {
        Mark::Problem
    } else if checks.iter().any(|check| check.mark == Mark::Note) {
        Mark::Note
    } else {
        Mark::Ok
    }
}

pub fn headline(snapshot: &Snapshot) -> &'static str {
    let Ok(loaded) = &snapshot.loaded else {
        return "Configuration error";
    };
    match &loaded.plan {
        // The title runs far too slowly on a card short of resizable BAR or PCIe lanes, so neither is ready.
        Ok(_) => match &loaded.bus {
            Some(bus) if bus.rebar() == Some(false) => "Resizable BAR off",
            Some(bus) if bus.narrowed.is_some() => "PCIe lanes reduced",
            _ => "Ready to play",
        },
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

/// The bar above every page when the card is short: what is wrong, and the fix. Empty when nothing is.
pub fn card_warning(snapshot: &Snapshot) -> (SharedString, SharedString) {
    let Some(bus) = snapshot.loaded.as_ref().ok().and_then(|loaded| loaded.bus.as_ref()) else {
        return Default::default();
    };
    let rebar = "Turn on Above 4G Decoding and Re-Size BAR in the BIOS.";
    let slot = "Use the top slot, and check the BIOS for lanes shared with M.2 drives or a second card.";
    match (bus.rebar() == Some(false), bus.narrowed) {
        (true, Some(_)) => (s("Resizable BAR is off and the card is short of PCIe lanes: the title will run badly"), s(format!("{rebar} {slot}"))),
        (true, None) => (s("Resizable BAR is off: the title will run badly"), s(rebar)),
        (false, Some((lanes, max))) => (s(format!("The card runs on PCIe x{lanes} of x{max}: the title will run badly")), s(slot)),
        (false, None) => Default::default(),
    }
}

/// Home's caption: the profile, the graphics preset and the output size Play will use.
pub fn caption(snapshot: &Snapshot) -> String {
    if snapshot.loaded.is_err() {
        return String::new();
    }
    let profile = format!("Profile {}", snapshot.profile.as_deref().unwrap_or("default"));
    let graphics = snapshot.entry("graphics.preset").map(label);
    let output = snapshot.entry(shared::OUTPUT).and_then(|entry| entry.value.as_ref().map(|_| label(entry)));
    std::iter::once(profile).chain(graphics).chain(output).collect::<Vec<_>>().join(" · ")
}

pub struct LastRun {
    pub title: String,
    pub detail: String,
    pub bad: bool,
}

pub fn last(last: &Last) -> LastRun {
    let outcome = match last.outcome {
        Outcome::Exited => "Exited normally".to_owned(),
        Outcome::DeviceLost => match last.cause {
            Some(record::Cause::GpuMemoryRebarOff) => "GPU out of memory: Resizable BAR off".to_owned(),
            Some(record::Cause::GpuMemory) => "GPU out of memory".to_owned(),
            None => "GPU device lost".to_owned(),
        },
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
        title: format!("Last run {started}"),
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

/// Whether a ray tracing row has nothing to switch: rays need their structures loaded, and a part needs Custom.
pub fn ray_tracing_unavailable(key: &str, loaded: bool, mode: crate::settings::RayTracing) -> bool {
    match key {
        "display.ray_tracing" => !loaded,
        "display.ray_traced_reflections" | "display.ray_traced_lighting" | "display.ray_traced_shadows" => {
            !loaded || mode != crate::settings::RayTracing::Custom
        }
        _ => false,
    }
}

/// The section a key shows under on the Settings page, and that section's place in its group.
/// A diagnostic setting, which the layout leaves out, shows in one section named after its group.
pub fn section(entry: &Entry) -> ((usize, usize), &'static str) {
    match layout::find(&entry.key) {
        Some((row, place)) => (place, row.section),
        None => ((0, 0), entry.group),
    }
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
    let entries: Vec<&Entry> = entries.into_iter().collect();
    // The title's own graphics settings show under "Show advanced"; a search finds them either way.
    let advanced = entries
        .iter()
        .any(|entry| entry.key == "display.advanced_graphics" && entry.value == Some(toml::Value::Boolean(true)));
    let mut rows: Vec<&Entry> = entries
        .into_iter()
        .filter(|entry| match searching {
            true => groups.contains(&entry.group) && matches(entry, query),
            false => entry.group == group && (advanced || !crate::settings::layout::advanced(&entry.key)),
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

/// A list of percentages in `step` steps from `first` to `last`, written as the fraction the config holds. A value
/// outside those steps stays in the list so a file that had one keeps showing what it has.
fn percent_choices(first: u32, last: u32, step: u32, current: Option<&toml::Value>) -> Shape {
    let mut options: Vec<Choice> = (first..=last)
        .step_by(step as usize)
        .map(|percent| Choice::new(&(f64::from(percent) / 100.0), format!("{percent}%")))
        .collect();
    if let Some(value) = current.and_then(toml::Value::as_float)
        && !options.iter().any(|option| option.value.as_float().is_some_and(|at| (at as f32) == (value as f32)))
    {
        let percent = value * 100.0 + 0.0;
        let rounded = percent.round();
        let whole = format!("{rounded:.0}%");
        let label = if (percent - rounded).abs() < 1e-5 && !options.iter().any(|option| option.label == whole) {
            whole
        } else {
            format!("{percent:.1}%")
        };
        options.push(Choice::new(&value, label));
        options.sort_by(|a, b| a.value.as_float().unwrap_or_default().total_cmp(&b.value.as_float().unwrap_or_default()));
    }
    Shape::Choice { options, open: false }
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
        Shape::Slider { .. } => (SettingKind::Slider, Vec::new(), -1, false),
        Shape::Choice { options, open } => {
            let unset = unset_choice(&entry.key);
            let chosen = match &entry.value {
                None if unset.is_some() => Some(0),
                Some(value) => options
                    .iter()
                    .position(|option| option.value == *value)
                    .map(|index| index + usize::from(unset.is_some())),
                None => None,
            };
            let labels = unset.into_iter().chain(options.iter().map(|option| option.label.as_ref())).collect();
            (SettingKind::Choice, labels, chosen.map_or(-1, |index| index as i32), *open)
        }
    };
    let (low, high, step) = match entry.shape {
        Shape::Slider { min, max, step } => (min, max, step),
        _ => (0.0, 0.0, 0.0),
    };
    let number = entry.value.as_ref().and_then(|value| value.as_float().or_else(|| value.as_integer().map(|n| n as f64)));
    SettingItem {
        key: s(&entry.key),
        section: s(section),
        section_note: s(""),
        title: s(&entry.title),
        help: s(entry.help),
        problem: s(""),
        kind,
        on: entry.value == Some(toml::Value::Boolean(true)),
        number: number.unwrap_or(low) as f32,
        low: low as f32,
        high: high as f32,
        step: step as f32,
        text: s(text),
        placeholder: s(match entry.key.as_str() {
            shared::FRAME_INTERVAL => "0",
            shared::OUTPUT => "2560x1440",
            "discord.custom_icon" | "discord.custom_small_icon" => "https://...",
            _ => "Unset",
        }),
        choices: strings(choices),
        chosen,
        shown: s(label(entry)),
        open,
        here: entry.source == *own,
        // Until the snapshot says otherwise: a set key offers a reset.
        resettable: entry.source == *own,
        unavailable: false,
        warn: false,
    }
}

/// What a graphics row shows beyond its shape: where an unset value comes from, when it applies and what aborted.
pub fn graphics(item: &mut SettingItem, row: &graphics_ui::Row) {
    let entry = &row.entry;
    if graphics_ui::next_launch(&entry.key) {
        item.section_note = s(graphics_ui::NEXT_LAUNCH);
    }
    let note = row.source_note();
    if !note.is_empty() {
        item.help = s(format!("{}\n{note}", entry.help));
    }
    item.problem = s(graphics_ui::warning(&entry.key, entry.value.as_ref()).unwrap_or_default());
    if entry.shape == Shape::Text && !graphics_ui::PERCENT.contains(&entry.key.as_str()) {
        // An unset number stays empty, so its placeholder names the value it takes.
        let own = entry.value.as_ref().filter(|_| row.here);
        item.text = s(own.map(|value| graphics_ui::label(entry, value)).unwrap_or_default());
        item.placeholder = s(row.unset_label());
        return;
    }
    let (picks, chosen) = row.options();
    item.kind = SettingKind::Choice;
    item.chosen = chosen as i32;
    item.shown = s(&picks[chosen].label);
    item.choices = strings(picks.iter().map(|pick| &pick.label));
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
        Step::FsrMfg => Component::FsrMfg,
        Step::RayRegeneration => Component::RayRegeneration,
        Step::Dlss => Component::Dlss,
        Step::Dlssg => Component::Dlssg,
        Step::Xess => Component::Xess,
        Step::Xefg => Component::Xefg,
        Step::ApexNr => Component::ApexNr,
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
                step.install_command = s(install::from_host(command));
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
    fn an_nvidia_driver_is_a_warning() {
        assert_eq!(driver(settings::Family::Radv).1, Mark::Ok);
        assert_eq!(driver(settings::Family::Nvidia).1, Mark::Note);
    }

    #[test]
    fn ray_tracing_and_its_parts_are_unavailable_until_what_they_need_is_set() {
        use crate::settings::RayTracing;
        // (key, load_ray_tracing, ray_tracing, unavailable)
        let cases = [
            ("display.ray_tracing", false, RayTracing::On, true),
            ("display.ray_tracing", true, RayTracing::On, false),
            ("display.load_ray_tracing", false, RayTracing::On, false),
            ("display.ray_traced_reflections", true, RayTracing::Custom, false),
            ("display.ray_traced_lighting", true, RayTracing::On, true),
            ("display.ray_traced_shadows", true, RayTracing::Off, true),
            ("display.ray_traced_shadows", false, RayTracing::Custom, true),
            ("display.vsync", false, RayTracing::Off, false),
        ];
        for (key, load, rays, want) in cases {
            assert_eq!(ray_tracing_unavailable(key, load, rays), want, "{key} with load={load} rays={rays:?}");
        }
    }

    #[test]
    fn the_graphics_rows_show_under_graphics_in_their_own_sections() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "").expect("config");
        let entries = super::entries(&settings::resolve(Some(&file), None, &[]).unwrap(), &[]);
        let cases = [
            ("display.texture_detail", "Detail"),
            ("display.small_objects", "Detail"),
            ("display.load_ray_tracing", "Ray tracing"),
            ("display.ray_tracing", "Ray tracing"),
            ("display.ray_traced_reflections", "Ray tracing"),
            ("display.ray_traced_lighting", "Ray tracing"),
            ("display.ray_traced_shadows", "Ray tracing"),
            ("display.upscaler", "Upscaling"),
        ];
        for (key, want) in cases {
            let entry = entries.iter().find(|entry| entry.key == key).unwrap_or_else(|| panic!("{key} is listed"));
            assert_eq!((entry.group, section(entry).1), ("Graphics", want), "{key}");
        }
    }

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
    fn the_card_row_warns_and_opens_to_what_is_short() {
        use pengvin_gui::slint::Model;
        let gib = 1 << 30;
        let bus = |window, memory, lanes, narrowed| Bus { vendor: driver::AMD, window, memory, lanes, narrowed };
        let cases = [
            ("all good", bus(16 * gib, Some(16 * gib), Some(16), None), Mark::Ok, 0),
            ("resizable BAR off", bus(256 << 20, Some(16 * gib), Some(16), None), Mark::Note, 1),
            ("x8 of x16", bus(16 * gib, Some(16 * gib), Some(8), Some((8, 16))), Mark::Note, 1),
            ("both short", bus(256 << 20, Some(16 * gib), Some(4), Some((4, 16))), Mark::Note, 2),
            ("a x8 card on all its lanes", bus(16 * gib, Some(16 * gib), Some(8), None), Mark::Ok, 0),
            ("lanes unreadable, BAR off", bus(256 << 20, Some(16 * gib), None, None), Mark::Note, 1),
            ("a 2 GB card the CPU reaches all of", bus(2 * gib, Some(2 * gib), Some(16), None), Mark::Ok, 0),
            ("card memory unknown: no word on BAR", bus(256 << 20, None, Some(16), None), Mark::Ok, 0),
        ];
        for (case, bus, mark, parts) in cases {
            let row = card(&bus);
            assert_eq!((row.mark, row.parts.row_count()), (mark, parts), "{case}");
            assert!(row.parts.iter().all(|part| part.mark == Mark::Note), "{case}: the row opens to what is short only");
        }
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
            super::entries(&settings::resolve(Some(&file), None, &[]).unwrap(), &[])
        });
        &ENTRIES
    }

    #[test]
    fn an_unset_fov_or_gamma_reads_game_default_not_its_lowest_value() {
        let entry = |key: &str| entries().iter().find(|entry| entry.key == key).unwrap();
        for (key, first) in [("display.fov_third_person_foot", "60°"), (shared::GAMMA, "0")] {
            let item = setting(entry(key), "", &Source::File);
            assert_eq!(item.shown.as_str(), "Title default", "{key}");
            assert_eq!(item.chosen, 0, "{key}");
            use pengvin_gui::slint::Model;
            let choices: Vec<String> = item.choices.iter().map(|choice| choice.to_string()).collect();
            assert_eq!(choices[..2], ["Title default".to_owned(), first.to_owned()], "{key}");
        }
    }

    #[test]
    fn hud_size_and_light_bar_brightness_read_as_percents() {
        let entry = |key: &str| entries().iter().find(|entry| entry.key == key).unwrap();
        for (key, first, last) in [(shared::HUD_SCALE, "80%", "150%"), (shared::LIGHT_BAR_BRIGHTNESS, "0%", "100%")] {
            let item = setting(entry(key), "", &Source::File);
            assert_eq!(item.shown.as_str(), "100%", "{key}");
            use pengvin_gui::slint::Model;
            let choices: Vec<String> = item.choices.iter().map(|choice| choice.to_string()).collect();
            assert_eq!((choices.first().unwrap().as_str(), choices.last().unwrap().as_str()), (first, last), "{key}");
        }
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
        assert_eq!(sections(&rows), ["Window", "Picture", "Camera and HUD", "HDR"]);
        let overlays = super::rows(entries, &["Overlays"], "Overlays", "");
        assert_eq!(sections(&overlays), ["Performance overlay", "MangoHud", "Achievements"]);
        // The title's own graphics settings wait for "Show advanced"; a search finds them anyway.
        let graphics = super::rows(entries, &["Graphics"], "Graphics", "");
        assert_eq!(sections(&graphics), ["Preset", "Upscaling", "Frame generation", "Ray tracing", "Detail", "Effects", "Advanced"]);
        assert!(keys(&super::rows(entries, &["Graphics"], "Graphics", "shadow")).iter().any(|key| key == "graphics.local_shadow_quality"));
        // Spaces alone are no search.
        assert!(!searching("  "));
        assert_eq!(keys(&super::rows(entries, &groups, "Display", "  ")), keys(&rows));
    }

    #[test]
    fn a_search_lists_the_matches_of_every_shown_group_in_rail_order() {
        let entries = entries();
        // Open on Input, a key search in any case finds just that Overlays row, under its group's section.
        let found = rows(entries, &["Overlays", "Input"], "Input", "DISPLAY.PERF_HUD_ALPHA");
        assert_eq!(keys(&found), ["display.perf_hud_alpha"]);
        assert_eq!(sections(&found), ["Overlays · Performance overlay"]);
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
    fn an_overlay_value_off_the_percent_steps_keeps_its_own_row() {
        let cases = [
            (10, 100, 5, 0.08, "8%", 0, 20),
            (10, 100, 5, 0.651, "65.1%", 12, 20),
            (0, 100, 5, 0.37, "37%", 8, 22),
            (50, 200, 5, 1.012, "101.2%", 11, 32),
        ];
        for (first, last, step, current, label, index, count) in cases {
            let current = toml::Value::Float(current);
            let Shape::Choice { options, open } = percent_choices(first, last, step, Some(&current)) else {
                panic!("the overlay steps are not a choice");
            };
            assert!(!open, "the overlay offers no free entry");
            assert_eq!(options.len(), count, "{first}..{last} by {step}");
            assert_eq!(
                (options[index].value.as_float(), options[index].label.as_ref()),
                (current.as_float(), label),
            );
        }
    }
}
