use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use pengvin_core::config::{Entry, Installed, Origins, Section, Source};
use pengvin_core::hud::Level;
use pengvin_core::paths::{self, Place};
use pengvin_gpu::console::Console;
use pengvin_gpu::frame::DrawRange;
use pengvin_gpu::settings::{CardDetail, DiscardPoison, DiscardZero, KeptMb, TargetsOnCard};
use pengvin_gpu::topology::Affinity;
use pengvin_gpu::vk::hdr_settings::{PeakNits, WhiteNits};
use pengvin_gpu::vk::host::Portable;
use pengvin_hle::settings::{Fly, KeyScript, Sensitivity, SkipBink};
use pengvin_loader::frame_rate::Interval;
use pengvin_loader::resolution::{Fsr4, Output, RenderScale};
use pengvin_loader::route::{Aim, Clock, Route, SPIN_TURN_MS, SpinStick, Wheel};
use pengvin_win32::settings::Monitor;
use rico::settings::{KeyBinds, Rico, Style};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::run::failure::Failure;

pengvin_core::section! {
    pub struct Settings / SettingsLayer as "General" {
        #[help = "The folder with the title's files: it holds game_scarlett_master.exe and shaders.rpf."]
        pub game: Option<Place> = None,
    }
    sections {
        pub paths: Paths,
        pub title: Title,
        pub display: Display,
        pub audio: Audio,
        pub input: Input,
        pub driver: Driver,
        pub run: Run,
        pub profiling: Profiling,
        pub dev: Dev,
    }
    profiles profile
}

pengvin_core::section! {
    pub struct Paths / PathsLayer {
        #[help = "Where the title keeps its saves and the in-game menu its settings."]
        pub saves: Place = Place::new(paths::data_home().join("saves")),
        #[help = "Compiled shaders: ours and the driver's."]
        pub cache: Place = Place::new(paths::cache_home()),
        #[help = "Each run's log and record."]
        pub logs: Place = Place::new(paths::state_home().join("runs")),
        #[help = "What Setup fetches and builds: the patched Mesa and the FSR 4 files."]
        pub deps: Place = Place::new(paths::data_home().join("deps")),
    }
}

impl Paths {
    pub fn mesa_cache(&self) -> PathBuf {
        self.cache.join("mesa")
    }

    pub fn nvidia_cache(&self) -> PathBuf {
        self.cache.join("nvidia")
    }

    pub fn radv(&self) -> PathBuf {
        self.deps.join("mesa-inst")
    }

    pub fn radv_icd(&self) -> PathBuf {
        self.radv().join("share/vulkan/icd.d/radeon_icd.x86_64.json")
    }

    pub fn fsr4(&self) -> PathBuf {
        self.deps.join("fsr4")
    }
}

pengvin_core::section! {
    pub struct Title / TitleLayer {
        #[help = "The console the title is told it runs on."]
        pub console: Console = Console::SeriesX,
        #[title = "Skip videos"]
        #[help = "Which of the title's videos are skipped."]
        pub skip_bink: SkipBink = SkipBink::Intro,
        #[help = "PengVIn's own picture while the title starts."]
        pub splash: bool = true,
        #[help = "The PengVIn page in the title's pause menu. What is saved there wins over config.toml."]
        pub menu: bool = true,
        #[help = "Which CPUs the title's threads may run on."]
        pub affinity: Affinity = Affinity::Ccd,
    }
}

pengvin_core::section! {
    pub struct Display / DisplayLayer {
        #[help = "The size the title renders its picture for: the monitor's, or WIDTHxHEIGHT like 2560x1440."]
        pub output: Option<Output> = None,
        pub fullscreen: bool = false,
        #[help = "The monitor the window opens on, by its name, like DP-1."]
        pub monitor: Option<Monitor> = None,
        #[title = "VSync"]
        pub vsync: bool = false,
        #[help = "The least time between frames, in milliseconds: 10 caps the title at 100 a second, 0 does not cap it."]
        pub frame_interval: Interval = Interval::Ms(10.0),
        #[help = "The share of the output size the title's own upscaler renders at, from 0.5 to 1.0."]
        pub render_scale: Option<RenderScale> = None,
        #[title = "FSR 4"]
        #[help = "AMD's upscaler in place of the title's. It needs AMD's files: Setup fetches them."]
        pub fsr4: Fsr4 = Fsr4::OFF,
        #[help = "AMD's frame generation, with FSR 4."]
        pub frame_generation: bool = false,
        #[title = "MangoHud"]
        #[help = "Runs the title under MangoHud, when it is installed."]
        pub hud: bool = false,
        #[title = "MangoHud config"]
        pub hud_config: Option<Place> = None,
        #[title = "Performance HUD"]
        #[help = "PengVIn's own frame-time overlay. F3 steps through its levels in game."]
        pub perf_hud: Level = Level::Off,
        #[title = "HDR"]
        pub hdr: bool = false,
        #[title = "HDR peak"]
        #[help = "The display's peak brightness in nits, from 100 to 10000."]
        pub hdr_peak: PeakNits = PeakNits::default(),
        #[title = "HDR paper white"]
        #[help = "How bright the scene's white is, in nits, from 80 to 1000."]
        pub hdr_paper_white: WhiteNits = WhiteNits::default(),
        #[title = "HDR UI white"]
        #[help = "How bright the menus and the HUD are, in nits. Unset, they follow paper white."]
        pub hdr_ui_white: Option<WhiteNits> = None,
    }
}

pengvin_core::section! {
    pub struct Audio / AudioLayer {
        pub mute: bool = false,
    }
}

pengvin_core::section! {
    pub struct Input / InputLayer {
        #[title = "Keyboard and mouse"]
        #[help = "Play with keyboard and mouse: off, only pads reach the title."]
        pub keyboard_mouse: bool = true,
        #[help = "The layout the built-in key binds follow."]
        pub style: Style = Style::Rdr2,
        #[help = "The built-in binds, or a key binds file."]
        pub key_binds: KeyBinds = KeyBinds::BuiltIn,
        #[help = "A file that replaces the built-in mouse tuning."]
        pub mouse_tune: Option<Place> = None,
        #[help = "How far the camera turns for the same mouse movement: 1 is the built-in."]
        pub mouse_sensitivity: Sensitivity = Sensitivity::default(),
        #[help = "The same, while aiming."]
        pub mouse_aim_sensitivity: Sensitivity = Sensitivity::default(),
    }
}

pengvin_core::section! {
    pub struct Driver / DriverLayer {
        #[title = "Vulkan driver"]
        #[help = "Auto takes the patched RADV on an AMD card and the system's driver on an NVIDIA one."]
        pub vulkan: Vulkan = Vulkan::Auto,
    }
    maps {
        pub env: BTreeMap<EnvName, String>,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vulkan {
    Auto,
    Radv,
    Host,
    Manifest { icd: Place, family: Family },
}

pengvin_core::choices!(open Vulkan {
    Vulkan::Auto => "Auto",
    Vulkan::Radv => "Patched RADV",
    Vulkan::Host => "System Vulkan driver",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    Radv,
    Mesa,
    Nvidia,
}

impl Serialize for Vulkan {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Manifest<'a> {
            icd: &'a Place,
            family: Family,
        }
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::Radv => serializer.serialize_str("radv"),
            Self::Host => serializer.serialize_str("host"),
            Self::Manifest { icd, family } => Manifest { icd, family: *family }.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Vulkan {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Manifest {
            icd: Place,
            family: Family,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Named(String),
            Manifest(Manifest),
        }
        let expected = "\"auto\", \"radv\", \"host\", or { icd = \"/path/to/icd.json\", family = \"radv\" | \"mesa\" | \"nvidia\" }";
        let raw = Raw::deserialize(deserializer).ok();
        // An untagged enum's own error only says that no variant matched.
        match raw.ok_or_else(|| serde::de::Error::custom(format!("expected {expected}")))? {
            Raw::Named(name) => match name.as_str() {
                "auto" => Ok(Self::Auto),
                "radv" => Ok(Self::Radv),
                "host" => Ok(Self::Host),
                _ => Err(serde::de::Error::custom(format!("`{name}` is not {expected}"))),
            },
            Raw::Manifest(Manifest { icd, family }) => Ok(Self::Manifest { icd, family }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct EnvName(String);

impl EnvName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for EnvName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        let valid = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if valid {
            Ok(Self(name))
        } else {
            Err(serde::de::Error::custom(format!("`{name}` is not an environment variable's name")))
        }
    }
}

pengvin_core::section! {
    pub struct Run / RunLayer {
        #[help = "Which shaders compile before the title starts."]
        pub precompile: Precompile = Precompile::First,
        #[title = "Compile the rest after"]
        #[help = "Once the title closes, the shaders left compile in the background."]
        pub rest: bool = true,
        #[help = "Memory left to the rest of the system: the title's limit is what is available less this, like 8G."]
        pub keep_free: Memory = Memory::from_mib(8192),
        #[help = "The most swap the title may use, like 2G."]
        pub swap_max: Memory = Memory::from_mib(2048),
    }
}

pengvin_core::choices!(Precompile {
    Precompile::First => "Previously used shaders",
    Precompile::All => "All shaders",
    Precompile::Off => "Off",
});

pengvin_core::text!(Memory, WorldKeys);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Precompile {
    First,
    All,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    mib: u64,
}

impl Memory {
    pub const fn from_mib(mib: u64) -> Self {
        Self { mib }
    }

    pub const fn mib(self) -> u64 {
        self.mib
    }
}

impl fmt::Display for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mib.is_multiple_of(1024) {
            write!(f, "{}G", self.mib / 1024)
        } else {
            write!(f, "{}M", self.mib)
        }
    }
}

impl Serialize for Memory {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Memory {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let trimmed = text.trim();
        let at = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
        let (digits, unit) = trimmed.split_at(at);
        let scale = match unit.trim().to_ascii_uppercase().as_str() {
            "M" | "MB" | "MIB" => Some(1),
            "G" | "GB" | "GIB" => Some(1024),
            _ => None,
        };
        digits
            .parse::<u64>()
            .ok()
            .zip(scale)
            .and_then(|(count, scale)| count.checked_mul(scale))
            .map(Self::from_mib)
            .ok_or_else(|| serde::de::Error::custom(format!("`{text}` is not a size like 8G or 512M")))
    }
}

pengvin_core::section! {
    pub struct Profiling / ProfilingLayer for diagnostics {
        pub sample_hz: SampleHz = SampleHz::default(),
        pub expand: Vec<String> = Vec::new(),
        pub gpu: CardDetail = CardDetail::Passes,
        pub ops: bool = false,
        pub deep_every: u32 = 0,
        pub deep_slow_ms: u32 = 0,
        pub bare_every: u32 = 0,
    }
}

pengvin_core::bounded!(
    pub struct SampleHz(u32) = 2000,
    hz if hz <= 20_000,
    "samples a second of each thread, from 0 (none) to 20000"
);

pengvin_core::section! {
    pub struct Dev / DevLayer for diagnostics {
        pub threads_log: Option<Place> = None,
        pub present_limit: Option<NonZeroU64> = None,
        pub kept_mb: KeptMb = KeptMb::default(),
        pub portable: Portable = Portable::Off,
        pub arena: bool = false,
        pub hold_watchdog: bool = false,
        pub mod_menu: Option<Place> = None,
        pub fly_where: bool = false,
        pub anti_lag: bool = false,
        pub targets_on_card: TargetsOnCard = TargetsOnCard::All,
        pub discard_zero: DiscardZero = DiscardZero::Need,
        pub discard_poison: DiscardPoison = DiscardPoison::None,
        pub discard_tally: bool = false,
    }
    sections {
        pub keys: Keys,
        pub script: Script,
        pub rico: Rico,
    }
}

pengvin_core::section! {
    pub struct Keys / KeysLayer {
        pub always: Option<KeyScript> = None,
        pub menu: Option<KeyScript> = None,
        pub world: Option<WorldKeys> = None,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldKeys {
    pub keys: KeyScript,
    pub draws: DrawRange,
}

pengvin_core::section! {
    pub struct Script / ScriptLayer {
        pub route: Option<Route<Fly>> = None,
        pub spin: u32 = SPIN_TURN_MS,
        pub look_down: u32 = 0,
        pub spin_stick: SpinStick = SpinStick::default(),
        pub aim: Aim = Aim::Off,
        pub weapon_wheel: Option<Wheel> = None,
        pub clock: Option<Clock> = None,
        pub exit_at_end: bool = false,
    }
}

pub struct Resolved {
    pub settings: Settings,
    pub origins: Origins,
    pub file: PathBuf,
    pub found: bool,
    pub profile: Option<String>,
    pub profiles: Vec<String>,
}

impl Resolved {
    pub fn entries(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        self.settings.entries("", &self.origins, &mut out);
        out
    }
}

pub struct Flag {
    pub name: String,
    pub layer: SettingsLayer,
}

pub fn parsed(key: &str, raw: &str) -> Result<toml::Value, String> {
    let mut layer = SettingsLayer::default();
    Settings::set(&mut layer, key, raw)?;
    let mut settings = Settings::default();
    let mut origins = Origins::default();
    settings.apply(&layer, "", &Source::File, &mut origins);
    let mut entries = Vec::new();
    settings.entries("", &origins, &mut entries);
    entries
        .into_iter()
        .find(|entry| entry.key == key)
        .and_then(|entry| entry.value)
        .ok_or_else(|| format!("{key}: nothing to write for {raw}"))
}

pub fn valid_profile(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
}

fn edit_value(value: &toml::Value) -> toml_edit::Value {
    match value {
        toml::Value::String(text) => text.as_str().into(),
        toml::Value::Integer(number) => (*number).into(),
        toml::Value::Float(number) => (*number).into(),
        toml::Value::Boolean(flag) => (*flag).into(),
        toml::Value::Datetime(when) => when.to_string().into(),
        toml::Value::Array(items) => toml_edit::Value::Array(items.iter().map(edit_value).collect()),
        toml::Value::Table(table) => {
            let mut inline = toml_edit::InlineTable::new();
            for (name, value) in table {
                inline.insert(name, edit_value(value));
            }
            toml_edit::Value::InlineTable(inline)
        }
    }
}

fn implicit() -> toml_edit::Item {
    let mut table = toml_edit::Table::new();
    table.set_implicit(true);
    toml_edit::Item::Table(table)
}

fn edited(text: &str, profile: Option<&str>, key: &str, value: Option<&toml::Value>) -> Result<String, String> {
    let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    let path: Vec<&str> = profile.into_iter().flat_map(|name| ["profile", name]).chain(key.split('.')).collect();
    let (leaf, tables) = path.split_last().ok_or("an empty key")?;
    let mut table = document.as_table_mut();
    for name in tables {
        if !table.contains_key(name) {
            if value.is_none() {
                return Ok(document.to_string());
            }
            table.insert(name, implicit());
        }
        table = table[*name].as_table_mut().ok_or_else(|| format!("{name} is not a table"))?;
    }
    match value {
        Some(value) => {
            table.insert(leaf, toml_edit::value(edit_value(value)));
        }
        None => {
            table.remove(leaf);
        }
    }
    Ok(document.to_string())
}

fn rewrite(file: &Path, change: impl FnOnce(&str) -> Result<String, String>) -> Result<(), Failure> {
    let failed = |why: &dyn fmt::Display| Failure::Config(format!("{}: {why}", file.display()));
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(failed(&error)),
    };
    let new = change(&text).map_err(|why| failed(&why))?;
    let folder = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(|error| failed(&error))?;
    let mut temporary = tempfile::NamedTempFile::new_in(folder).map_err(|error| failed(&error))?;
    std::io::Write::write_all(&mut temporary, new.as_bytes()).map_err(|error| failed(&error))?;
    temporary.persist(file).map_err(|error| failed(&error))?;
    Ok(())
}

pub fn write(file: &Path, profile: Option<&str>, key: &str, value: Option<&toml::Value>) -> Result<(), Failure> {
    rewrite(file, |text| edited(text, profile, key, value))
}

pub fn add_profile(file: &Path, name: &str) -> Result<(), Failure> {
    if !valid_profile(name) || name == "default" {
        return Err(Failure::Config(format!(
            "{name}: a profile name is lowercase letters, digits, '.', '-' or '_'"
        )));
    }
    rewrite(file, |text| {
        let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
        let profiles = document
            .entry("profile")
            .or_insert_with(implicit)
            .as_table_mut()
            .ok_or("profile is not a table")?;
        if !profiles.contains_key(name) {
            profiles.insert(name, toml_edit::Item::Table(toml_edit::Table::new()));
        }
        Ok(document.to_string())
    })
}

impl Flag {
    pub fn set(pair: &str) -> Result<Self, Failure> {
        let (key, raw) = pair.split_once('=').ok_or_else(|| {
            Failure::Config(format!("--set {pair}: expected KEY=VALUE, like display.output=1920x1080"))
        })?;
        let mut layer = SettingsLayer::default();
        Settings::set(&mut layer, key.trim(), raw)
            .map_err(|why| Failure::Config(format!("--set {pair}: {why}")))?;
        Ok(Self {
            name: "--set".to_owned(),
            layer,
        })
    }
}

pub fn resolve(file: Option<&Path>, profile: Option<&str>, flags: &[Flag]) -> Result<Resolved, Failure> {
    let path = file.map_or_else(paths::config_file, Path::to_path_buf);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && file.is_none() => None,
        Err(error) => return Err(Failure::Config(format!("{}: {error}", path.display()))),
    };
    let mut base: SettingsLayer = match &text {
        Some(text) => toml::from_str(text).map_err(|error| Failure::Config(format!("{}: {error}", path.display())))?,
        None => SettingsLayer::default(),
    };
    let profiles = std::mem::take(&mut base.profile);
    if let Some((name, _)) = profiles.iter().find(|(_, layer)| !layer.profile.is_empty()) {
        return Err(Failure::Config(format!(
            "{}: [profile.{name}] has profiles of its own; profiles go at the top",
            path.display()
        )));
    }
    let chosen = match profile {
        None => None,
        Some(name) => match profiles.get(name) {
            Some(layer) => Some((name, layer)),
            None if profiles.is_empty() => {
                return Err(Failure::Config(format!("no profile {name}: {} has no [profile.{name}]", path.display())));
            }
            None => {
                let known: Vec<&str> = profiles.keys().map(String::as_str).collect();
                return Err(Failure::Config(format!(
                    "no profile {name}: {} has {}",
                    path.display(),
                    known.join(", ")
                )));
            }
        },
    };
    let layered = |menu: Option<&SettingsLayer>| {
        let mut settings = Settings::default();
        let mut origins = Origins::default();
        settings.apply(&base, "", &Source::File, &mut origins);
        if let Some(menu) = menu {
            settings.apply(menu, "", &Source::Menu, &mut origins);
        }
        if let Some((name, layer)) = chosen {
            settings.apply(layer, "", &Source::Profile(name.to_owned()), &mut origins);
        }
        for flag in flags {
            settings.apply(&flag.layer, "", &Source::Flag(flag.name.clone()), &mut origins);
        }
        (settings, origins)
    };
    let (settings, origins) = match menu_layer(&layered(None).0) {
        Some(menu) => layered(Some(&menu)),
        None => layered(None),
    };
    Ok(Resolved {
        settings,
        origins,
        file: path,
        found: text.is_some(),
        profile: chosen.map(|(name, _)| name.to_owned()),
        profiles: profiles.into_keys().collect(),
    })
}

fn menu_layer(settings: &Settings) -> Option<SettingsLayer> {
    if !settings.title.menu {
        return None;
    }
    let text = std::fs::read_to_string(settings.paths.saves.join(crate::pengvin_menu::config::INI)).ok()?;
    let saved = crate::pengvin_menu::config::saved_display(&text);
    let fsr4_there = settings.paths.fsr4().join(pengvin_hle::modules::fidelityfx::DLL).is_file();
    let mut layer = SettingsLayer::default();
    layer.display.output = Some(Some(saved.output));
    layer.display.fsr4 = Some(match saved.fsr4 {
        Some(preset) if fsr4_there => Fsr4::with(preset),
        _ => Fsr4::OFF,
    });
    Some(layer)
}

static INSTALLED: Installed<Settings> = Installed::new();

pub fn get() -> &'static Settings {
    INSTALLED.get()
}

pub fn install(settings: &Settings) {
    let s = settings.clone();
    pengvin_win32::settings::install(pengvin_win32::settings::Settings {
        fullscreen: s.display.fullscreen,
        monitor: s.display.monitor.clone(),
    });
    rico::settings::install(rico::settings::Settings {
        keyboard_mouse: s.input.keyboard_mouse,
        style: s.input.style,
        key_binds: s.input.key_binds.clone(),
        mouse_tune: s.input.mouse_tune.clone(),
        rico: s.dev.rico.clone(),
    });
    let (drive, fly) = match s.dev.script.route.clone().map(Route::split) {
        Some(Ok(route)) => (Some(route), None),
        Some(Err(fly)) => (None, Some(fly)),
        None => (None, None),
    };
    let script = &s.dev.script;
    pengvin_loader::settings::install(pengvin_loader::settings::Settings {
        output: s.display.output,
        render_scale: s.display.render_scale,
        fsr4: s.display.fsr4,
        frame_interval: s.display.frame_interval,
        hold_watchdog: s.dev.hold_watchdog,
        mod_menu: s.dev.mod_menu.clone(),
        script: drive.map(|route| pengvin_loader::script_hook::Script {
            route,
            spin: script.spin,
            look_down: script.look_down,
            spin_stick: script.spin_stick,
            aim: script.aim,
            weapon_wheel: script.weapon_wheel,
            clock: script.clock,
        }),
    });
    pengvin_gpu::settings::install(pengvin_gpu::settings::Settings {
        cache: s.paths.cache.clone(),
        splash: s.title.splash,
        vsync: s.display.vsync,
        hdr: pengvin_gpu::settings::Hdr {
            on: s.display.hdr,
            peak: s.display.hdr_peak,
            paper_white: s.display.hdr_paper_white,
            ui_white: s.display.hdr_ui_white,
        },
        present_limit: s.dev.present_limit,
        kept_mb: s.dev.kept_mb,
        portable: s.dev.portable,
        arena: s.dev.arena,
        affinity: s.title.affinity,
        world_draws: s.dev.keys.world.as_ref().map(|world| world.draws),
        card_detail: s.profiling.gpu,
        deep: pengvin_gpu::settings::Deep { every: s.profiling.deep_every, slow_ms: s.profiling.deep_slow_ms },
        anti_lag: s.dev.anti_lag,
        targets_on_card: s.dev.targets_on_card,
        discard: pengvin_gpu::settings::Discard {
            zero: s.dev.discard_zero,
            poison: s.dev.discard_poison.clone(),
            tally: s.dev.discard_tally,
        },
    });
    pengvin_hle::settings::install(pengvin_hle::settings::Settings {
        skip_bink: s.title.skip_bink,
        text_entry: crate::gui::ask::from_the_title,
        frame_generation: s.display.frame_generation,
        mute: s.audio.mute,
        mouse_sensitivity: s.input.mouse_sensitivity,
        mouse_aim_sensitivity: s.input.mouse_aim_sensitivity,
        fly,
        fly_where: s.dev.fly_where,
        keys: pengvin_hle::settings::Keys {
            always: s.dev.keys.always.clone(),
            menu: s.dev.keys.menu.clone(),
            world: s.dev.keys.world.as_ref().map(|world| world.keys.clone()),
        },
    });
    pengvin_gpu::console::set(s.title.console);
    pengvin_core::hud::start(s.display.perf_hud);
    INSTALLED.install(s);
}
