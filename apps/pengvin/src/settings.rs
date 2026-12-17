use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use pengvin_core::config::{Entry, Installed, Origins, Section, Source};
use pengvin_core::hud::{Corner, Level};
use pengvin_core::paths::{self, Place};
use pengvin_gpu::console::Console;
use pengvin_gpu::external::dlss::{self, Dlss};
use pengvin_gpu::vk::dlssg;
use pengvin_gpu::frame::DrawRange;
use pengvin_gpu::settings::{CardDetail, DiscardPoison, DiscardZero, FrameStart, KeptMb, MipBias, TargetsOnCard};
use pengvin_gpu::topology::Affinity;
use pengvin_gpu::vk::hdr_settings::{PeakNits, WhiteNits};
use pengvin_gpu::vk::host::Portable;
use pengvin_hle::modules::title_set::TitleSet;
use pengvin_hle::settings::{Fly, FsrSharpness, KeyScript, Sensitivity, SkipBink};
use pengvin_loader::frame_rate::Interval;
use pengvin_loader::resolution::{Fsr4, Fsr4Preset, Output, RenderScale, Upscaler};
use pengvin_loader::route::{Aim, Clock, Route, SPIN_TURN_MS, SpinStick, Wheel};
use pengvin_win32::settings::Monitor;
use rico::settings::{KeyBinds, Rico, Style};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::run::failure::Failure;

pengvin_core::section! {
    pub struct Settings / SettingsLayer as "General" {
        #[title = "Title folder"]
        #[help = "Requires game_scarlett_master.exe and shaders.rpf."]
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
        #[title = "Saves"]
        #[help = "Includes in-game menu settings."]
        pub saves: Place = Place::new(paths::data_home().join("saves")),
        #[title = "Shader cache"]
        pub cache: Place = Place::new(paths::cache_home()),
        #[title = "Run logs"]
        pub logs: Place = Place::new(paths::state_home().join("runs")),
        #[title = "Components"]
        #[help = "Patched RADV and AMD FSR files."]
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

    pub fn xess(&self) -> PathBuf {
        self.deps.join("xess")
    }

    pub fn xefg(&self) -> PathBuf {
        self.deps.join("xefg")
    }

    pub fn dlss(&self) -> PathBuf {
        self.deps.join("dlss")
    }

    pub fn dlssg(&self) -> PathBuf {
        self.deps.join("dlssg")
    }

    pub fn fsr4(&self) -> PathBuf {
        self.deps.join("fsr4")
    }
}

pengvin_core::section! {
    pub struct Title / TitleLayer {
        pub console: Console = Console::SeriesX,
        #[title = "Skip videos"]
        pub skip_bink: SkipBink = SkipBink::Intro,
        #[title = "Splash screen"]
        pub splash: bool = true,
        #[title = "PengVIn page in pause menu"]
        #[help = "Adds a PengVIn page to the pause menu, to change display settings while you play."]
        pub menu: bool = true,
        #[title = "CPU affinity"]
        pub affinity: Affinity = Affinity::Split,
        #[help = "First person as the fourth step of the View button's camera, and an entry of the camera menu."]
        pub first_person: bool = true,
    }
}

pengvin_core::section! {
    pub struct Display / DisplayLayer {
        #[title = "Output resolution"]
        pub output: Option<Output> = None,
        pub fullscreen: bool = false,
        #[help = "Display name, e.g. DP-1."]
        pub monitor: Option<Monitor> = None,
        #[title = "VSync"]
        #[help = "Reduces screen tearing."]
        pub vsync: bool = false,
        #[title = "Frame rate limit"]
        pub frame_interval: Interval = Interval::Ms(10.0),
        #[title = "Low latency"]
        #[help = "Reduces input latency."]
        pub frame_start: FrameStart = FrameStart::default(),
        #[title = "Render scale"]
        #[help = "Overrides quality for built-in TAAU (0.5 to 1.0)."]
        pub render_scale: Option<RenderScale> = None,
        #[title = "Upscaler"]
        #[help = "Restart required."]
        pub upscaler: Upscaler = Upscaler::Title,
        #[title = "Quality preset"]
        #[help = "Lower settings improve performance at the cost of image quality."]
        pub upscaler_quality: Fsr4Preset = Fsr4Preset::Quality,
        #[title = "Frame generation"]
        #[help = "Disabled during benchmarks."]
        pub frame_generation: bool = false,
        #[title = "Intel XeFG"]
        pub xefg: bool = false,
        #[title = "DLSS upscaling"]
        pub dlss: Dlss = Dlss::Off,
        #[title = "DLSS frame generation"]
        pub dlss_frame_generation: dlssg::Mode = dlssg::Mode::Off,
        #[title = "Frames per rendered frame"]
        pub dlss_frame_generation_frames: dlssg::Shown = dlssg::Shown::default(),
        #[help = "Also controls the screen colour gradient."]
        pub vignette: bool = true,
        #[title = "Depth of field"]
        #[help = "Restart required."]
        pub depth_of_field: bool = true,
        #[title = "Heat haze"]
        #[help = "Controls the atmospheric distortion caused by hot air."]
        pub heat_haze: bool = true,
        #[title = "MangoHud"]
        pub hud: bool = false,
        #[title = "MangoHud config"]
        pub hud_config: Option<Place> = None,
        #[title = "Performance overlay"]
        #[help = "F3 cycles through HUD modes."]
        pub perf_hud: Level = Level::Off,
        #[title = "Performance overlay corner"]
        pub perf_hud_corner: Corner = Corner::TopLeft,
        #[title = "Performance overlay opacity"]
        pub perf_hud_alpha: Option<f32> = None,
        #[title = "Performance overlay background opacity"]
        #[help = "0 to 1. The figures stay as opaque as the overlay."]
        pub perf_hud_background: f32 = 1.0,
        #[title = "Performance overlay size"]
        pub perf_hud_scale: f32 = 1.0,
        #[title = "HDR"]
        pub hdr: bool = false,
        #[title = "Peak brightness"]
        #[help = "100 to 10,000 nits."]
        pub hdr_peak: PeakNits = PeakNits::default(),
        #[title = "Paper white"]
        #[help = "80 to 1,000 nits."]
        pub hdr_paper_white: WhiteNits = WhiteNits::default(),
        #[title = "Menu and HUD brightness"]
        #[help = "In nits. Defaults to paper white."]
        pub hdr_ui_white: Option<WhiteNits> = None,
    }
}

impl Display {
    pub fn selected_upscaler(&self) -> Upscaler {
        if self.upscaler == Upscaler::Fsr4 && self.dlss == Dlss::M { Upscaler::Dlss } else { self.upscaler }
    }

    pub fn conflicts(&self) -> Vec<&'static str> {
        let mut found = Vec::new();
        if (self.xefg || self.dlss != Dlss::Off || self.dlss_frame_generation != dlssg::Mode::Off) && self.fidelityfx().preset().is_none() {
            found.push("Choose FSR, DLSS or XeSS to supply depth and motion vectors.");
        }
        if self.xefg && (self.frame_generation || self.dlss_frame_generation != dlssg::Mode::Off) {
            found.push("Choose only one frame generation provider.");
        } else if self.dlss_frame_generation != dlssg::Mode::Off && self.frame_generation {
            found.push("Choose either DLSS or AMD frame generation.");
        }
        found
    }

    /// FidelityFX's preset when the upscaler is FSR 4 or FSR 3.1.
    pub fn fidelityfx(&self) -> Fsr4 {
        self.upscaler.fidelityfx(self.upscaler_quality)
    }

    /// How the performance HUD looks: its opacity, background opacity, size and corner.
    pub fn perf_hud_look(&self) -> pengvin_gpu::hud::Look {
        pengvin_gpu::hud::Look {
            alpha: self.perf_hud_alpha,
            background: self.perf_hud_background,
            scale: self.perf_hud_scale,
            corner: self.perf_hud_corner,
        }
    }

    /// The title's own upscaler's scale: 1.0 when the upscaler is off, whatever display.render_scale says,
    /// so that off renders at the output size with or without PengVIn's page in the pause menu.
    pub fn own_scale(&self) -> Option<RenderScale> {
        match self.upscaler {
            Upscaler::Off => RenderScale::new(1.0).ok(),
            _ => self.render_scale,
        }
    }
}

pengvin_core::section! {
    pub struct Audio / AudioLayer {
        pub mute: bool = false,
        #[title = "DualSense speaker"]
        #[help = "Wired controllers only. When off, sounds play through the main audio output."]
        pub controller_speaker: bool = true,
        #[title = "Speakers"]
        #[help = "Auto uses the default output’s speaker layout and falls back to stereo."]
        pub speakers: pengvin_hle::settings::Speakers = pengvin_hle::settings::Speakers::Auto,
    }
}

pengvin_core::section! {
    pub struct Input / InputLayer {
        #[title = "Keyboard and mouse"]
        pub keyboard_mouse: bool = true,
        #[title = "Control layout"]
        pub style: Style = Style::Rdr2,
        #[title = "Key bindings"]
        pub key_binds: KeyBinds = KeyBinds::BuiltIn,
        #[title = "Mouse tuning file"]
        pub mouse_tune: Option<Place> = None,
        #[title = "Mouse sensitivity"]
        pub mouse_sensitivity: Sensitivity = Sensitivity::default(),
        #[title = "Aim sensitivity"]
        pub mouse_aim_sensitivity: Sensitivity = Sensitivity::default(),
        #[help = "A DualSense's triggers resist and vibrate as the title asks: off, they stay free. The in-game menu switches it too, at once."]
        pub adaptive_triggers: bool = true,
    }
}

pengvin_core::section! {
    pub struct Driver / DriverLayer {
        #[title = "Vulkan driver"]
        #[help = "Auto uses patched RADV on AMD and the system driver on NVIDIA."]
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
        #[title = "Precompile shaders"]
        pub precompile: Precompile = Precompile::All,
        #[title = "Compile remaining shaders on exit"]
        pub rest: bool = false,
        #[title = "Keep performance history"]
        #[help = "Save the last 60 seconds on exit. Shift+F3 captures another 30 seconds during play."]
        pub performance_history: bool = false,
        #[title = "Reserved RAM"]
        #[help = "Memory reserved for other applications, e.g. 8G."]
        pub keep_free: Memory = Memory::from_mib(8192),
        #[title = "Reserved RAM while compiling"]
        #[help = "Memory reserved for other applications while `pengvin shaders compile` runs without the title, e.g. 2G."]
        pub compile_keep_free: Memory = Memory::from_mib(2048),
        #[title = "Swap limit"]
        #[help = "Maximum swap usage, e.g. 2G."]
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
        pub stack_bytes: StackBytes = StackBytes::default(),
        pub expand: Vec<String> = Vec::new(),
        pub gpu: CardDetail = CardDetail::Passes,
        pub ops: bool = false,
        pub deep_every: u32 = 0,
        pub deep_slow_ms: u32 = 0,
        pub bare_every: u32 = 0,
    }
}

pengvin_core::bounded!(
    pub struct StackBytes(u32) = 16384,
    bytes if (512..=61440).contains(&bytes) && bytes.is_multiple_of(8),
    "stack bytes per sample, a multiple of 8 from 512 to 61440"
);

pengvin_core::bounded!(
    pub struct SampleHz(u32) = 2000,
    hz if hz <= 20_000,
    "samples a second of each thread, from 0 (none) to 20000"
);

pengvin_core::bounded!(
    pub struct LodScale(f32),
    scale if (1.0..=3.0).contains(&scale),
    "a scale from 1 to 3"
);

pengvin_core::section! {
    pub struct Dev / DevLayer for diagnostics {
        #[help = "Logs GPU calls that may be stalled. Disable markers to run a benchmark."]
        pub marks: bool = false,
        #[title = "Diagnostics tab in the pause menu"]
        #[help = "The tab holds verbose logging, a diagnostics log and About."]
        pub menu_diagnostics: bool = false,
        #[help = "A file that gets a line each time one of our threads starts or ends: time, thread id, class and name."]
        pub threads_log: Option<Place> = None,
        #[help = "Ends the run after this many presented frames. Empty runs until you quit."]
        pub present_limit: Option<NonZeroU64> = None,
        #[help = "Caches up to this many MiB of released textures in VRAM to avoid reloading them. 0 disables the cache."]
        pub kept_mb: KeptMb = KeptMb::default(),
        #[help = "Off: native descriptors where patched RADV maps title memory. Descriptors: indexed always. Structures: ray structures by slot too."]
        pub portable: Portable = Portable::Off,
        #[help = "Uses sparse GPU memory instead of direct mapping on patched RADV. Pages unmapped for 2 seconds can be reclaimed."]
        pub arena: bool = false,
        #[help = "Stops the title's watchdog ending the run after 30 s with no frame or a 300 s old heartbeat (the retail build only)."]
        pub hold_watchdog: bool = false,
        #[help = "Core dumps keep shared and memfd memory (the pool views). Off: they leave it out, so dumping the pool views cannot run the title's cgroup out of memory."]
        pub dump_shared: bool = false,
        #[help = "Threads that record the title's frames: 5 (empty) is the title's own, 6 to 8 add threads (the retail build only)."]
        pub recording_threads: Option<u32> = None,
        #[help = "Off turns off the title's async compute switch. Needs recording_threads 6 to 8."]
        pub recording_async_compute: bool = true,
        #[help = "A folder for the mod menu: F11 opens it in the title, and cmd-*.txt files put there run commands. Not with a route."]
        pub mod_menu: Option<Place> = None,
        #[help = "Logs where the player and the camera are and face every 2 s, to find spots for routes."]
        pub fly_where: bool = false,
        #[help = "The title's lighting job moved to the front of its queue. Needs 5 recording threads (the retail build only)."]
        pub lighting_first: bool = false,
        #[help = "Combines up to seven compatible shadow draws into one on RDNA 4 with RADV."]
        pub shadow_batch: bool = false,
        #[help = "Mip levels added to the title's texture LOD bias, -3 to 1. Below 0 is sharper, with more shimmer."]
        pub mip_bias: MipBias = MipBias::default(),
        #[help = "AMD FSR's sharpening in place of the title's: 0 (none) to 1 (most). Empty keeps the title's."]
        pub fsr_sharpness: Option<FsrSharpness> = None,
        #[help = "The title's view distance, 1 to 3, over the pause menu's View Distance. Empty keeps the menu's."]
        pub lod_scale: Option<LodScale> = None,
        #[help = "All: RDNA 4 can compress eligible color and depth targets in VRAM. An RX 9070 XT used about 3 GB more at 4K."]
        pub targets_on_card: TargetsOnCard = TargetsOnCard::All,
        #[help = "Where needed skips redundant clears. Fill batches clears. Each range uses a separate barrier for each clear."]
        pub discard_zero: DiscardZero = DiscardZero::Need,
        #[help = "Fills selected textures with 4096 instead of zero to expose reads before writes. Requires Fill or Where needed."]
        pub discard_poison: DiscardPoison = DiscardPoison::None,
        #[help = "Logs what discard clearing zeroed, skipped and poisoned every 1024 frames, and by texture class every 4096."]
        pub discard_tally: bool = false,
        #[title = "DLSS frame generation camera"]
        #[help = "Sends the camera position and orientation on each script tick."]
        pub dlss_frame_generation_camera: bool = true,
        #[help = "NV05: the title's streaming pager replaced by ours (the retail build only)."]
        pub nv05: bool = true,
        #[help = "The title's pool-2 GPU heap only reserved, and backed by the card chunk by chunk (the retail build only)."]
        pub slot2_demand: bool = false,
        #[help = "NV05's placed chunks copied into card memory at window B, the title's later writes into them sent after. Needs nv05."]
        pub pager_vram: bool = true,
        #[help = "Whether pager_vram's card copies stay the title's bytes, checked at each release. Needs pager_vram."]
        pub pager_drift: PagerDrift = PagerDrift::Off,
        #[help = "Values set in a copy of the title's settings.xml for this run, as name=value;name=value. The file itself is untouched."]
        pub title_set: Option<TitleSet> = None,
        #[help = "Records the title's sound to this WAV file (48 kHz, stereo, 16-bit), silences included."]
        pub audio_capture: Option<Place> = None,
    }
    sections {
        pub keys: Keys,
        pub script: Script,
        pub rico: Rico,
    }
}

pengvin_core::choices!(PagerDrift {
    PagerDrift::Off => "Off",
    PagerDrift::All => "All",
    PagerDrift::MapData => "map_data only",
});

/// `dev.pager_drift`: off; `all`, every placed chunk hashed when final and at release and its
/// card copy compared with the title's bytes at release; `map_data`, only `map_data` chunks' card
/// copies compared, nothing hashed (a small part of the full check's cost).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PagerDrift {
    #[default]
    Off,
    All,
    MapData,
}

impl Dev {
    /// What the `[dev]` keys ask that cannot run together: each names the key it needs.
    pub fn refusals(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.recording_threads.unwrap_or(5) {
            5 if !self.recording_async_compute => out.push("dev.recording_async_compute = false needs dev.recording_threads = 6 to 8".into()),
            6..=8 if self.lighting_first => out.push("dev.lighting_first needs the title's five recording threads".into()),
            5..=8 => {}
            _ => out.push("dev.recording_threads must be between 5 and 8".into()),
        }
        if self.pager_vram && !self.nv05 {
            out.push("dev.pager_vram copies NV05's placed chunks into card memory: it needs dev.nv05 = true".to_owned());
        }
        if self.pager_drift != PagerDrift::Off && !self.pager_vram {
            out.push("dev.pager_drift compares card copies: it needs dev.pager_vram = true".to_owned());
        }
        out
    }
}

pengvin_core::section! {
    pub struct Keys / KeysLayer {
        #[help = "Keys pressed at set times after launch, as SECONDS[-SECONDS]:KEY, e.g. 3:Enter,4-5:!Down (! is keyboard only)."]
        pub always: Option<KeyScript> = None,
        #[help = "Keys pressed at set times after the title's menu first opens, written as in always. Not with benchmark_flight."]
        pub menu: Option<KeyScript> = None,
        #[help = "Keys timed from when a frame's draws fall in [low, high]: { keys = \"…\", draws = [low, high] }. They replace always."]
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
        #[help = "What the player does after loading: here, downtown, or a teleport, tour, flight or scene (a file or built-in:NAME)."]
        pub route: Option<Route<Fly>> = None,
        #[help = "Set by pengvin benchmark: starts the benchmark flight at launch. Needs benchmark_session."]
        pub benchmark_flight: Option<Place> = None,
        #[help = "The benchmark session file the launcher writes; it turns on the in-game benchmark."]
        pub benchmark_session: Option<Place> = None,
        #[help = "A geometry probe manifest (JSON); its ledgers are written beside it, at paths no earlier run used."]
        pub geometry_probe: Option<Place> = None,
        #[help = "Makes real collision calls for the probe's volumes. Needs geometry_probe and the flight route its manifest names."]
        pub geometry_probe_verify_candidates: bool = false,
        #[help = "Milliseconds the camera turns at each tour stop; 11300 is one full turn at the default spin_stick. 0 for none."]
        pub spin: u32 = SPIN_TURN_MS,
        #[help = "Milliseconds the camera looks at the ground at each tour stop, before the spin. 0 for none."]
        pub look_down: u32 = 0,
        #[help = "The right stick's value, -1 to 1, that a tour stop spins at; the sign sets the direction."]
        pub spin_stick: SpinStick = SpinStick::default(),
        #[help = "Aims and fires during each tour stop's spin: Steady holds the aim, Random aims on and off."]
        pub aim: Aim = Aim::Off,
        #[help = "A weapon wheel pick at each tour stop, before the spin: x,y from -1 to 1, or cycle for its eight directions."]
        pub weapon_wheel: Option<Wheel> = None,
        #[help = "The title's clock, set once at the first tour stop: an hour or h:m, 24-hour, e.g. 12 or 18:30."]
        pub clock: Option<Clock> = None,
        #[help = "Closes the title when the route ends, finished or lost."]
        pub exit_at_end: bool = false,
        #[help = "The folder a scene route writes its named shots to, as PNG. Empty: shots in the logs folder."]
        pub shots: Option<Place> = None,
    }
}

pub struct Resolved {
    pub settings: Settings,
    pub origins: Origins,
    pub file: PathBuf,
    pub found: bool,
    pub profile: Option<String>,
    pub profiles: Vec<String>,
    /// How many keys each layer sets itself: the top of the file (None) and each [profile.NAME].
    pub explicit: BTreeMap<Option<String>, usize>,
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

pub fn binding_file(path: &Path) -> Result<String, String> {
    let meta = path.metadata().map_err(|err| format!("Couldn’t open key bindings: {err}"))?;
    if !meta.is_file() || meta.len() > 1_048_576 {
        return Err("Choose a key bindings file up to 1 MB.".to_owned());
    }
    std::fs::read_to_string(path).map_err(|e| format!("Couldn’t read key bindings: {e}"))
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

/// Whether `value` is one `display.fsr4` took: "off" or a preset. Any other stays where it is, so that the error
/// reading it names display.fsr4, the line to fix.
fn old_fsr4(value: &toml::Value) -> bool {
    value.as_str() == Some("off") || value.clone().try_into::<Fsr4Preset>().is_ok()
}

/// `display.fsr4`, which `display.upscaler` and `display.upscaler_quality` replaced: a preset there asks for
/// FSR 4 at that preset, and "off" for the title's upscaler, as `--set display.fsr4=off` does. A key the table
/// already sets is kept. A value that is not a string stays, so that reading the file fails on it. Whether it folded.
///
/// One quality serves every upscaler, so a profile's "off" under a top part's preset runs the title's upscaler at
/// that preset's quality; the profile's own `upscaler_quality` sets another.
fn fold_fsr4(display: &mut toml::Table) -> bool {
    let Some(toml::Value::String(preset)) = display.get("fsr4").cloned().filter(old_fsr4) else {
        return false;
    };
    display.remove("fsr4");
    if preset == "off" {
        display.entry("upscaler").or_insert_with(|| "title".into());
    } else {
        display.entry("upscaler").or_insert_with(|| "fsr4".into());
        display.entry("upscaler_quality").or_insert_with(|| preset.into());
    }
    true
}

/// Each `display` table of a config, the top one's and every profile's.
fn each_display(table: &mut toml::Table, mut fold: impl FnMut(&mut toml::Table) -> bool) -> bool {
    let mut folded = false;
    if let Some(toml::Value::Table(display)) = table.get_mut("display") {
        folded |= fold(display);
    }
    if let Some(toml::Value::Table(profiles)) = table.get_mut("profile") {
        for (_, layer) in profiles.iter_mut() {
            if let toml::Value::Table(layer) = layer
                && let Some(toml::Value::Table(display)) = layer.get_mut("display")
            {
                folded |= fold(display);
            }
        }
    }
    folded
}

fn old_anti_lag(on: bool, above: Option<&str>) -> Option<&'static str> {
    match (on, above) {
        (true, _) => Some("anti_lag"),
        (false, None | Some("anti_lag")) => Some("present_timed"),
        (false, _) => None,
    }
}

/// `dev.anti_lag`, which `display.frame_start` replaced, in one part of a config (the top, or a profile under a top
/// whose `frame_start` is `above`), as [`old_anti_lag`] reads it. A `frame_start` the part already sets is kept. A
/// value that is not a bool stays, so that reading the file fails on it. Whether it folded.
fn fold_anti_lag(part: &mut toml::Table, above: Option<&str>) -> bool {
    let Some(toml::Value::Table(dev)) = part.get_mut("dev") else {
        return false;
    };
    let Some(&toml::Value::Boolean(on)) = dev.get("anti_lag") else {
        return false;
    };
    dev.remove("anti_lag");
    if let Some(start) = old_anti_lag(on, above)
        && let toml::Value::Table(display) = part.entry("display").or_insert_with(|| toml::Table::new().into())
    {
        display.entry("frame_start").or_insert_with(|| start.into());
    }
    true
}

/// `fold_anti_lag` on the top part of a config, then on each profile under it.
fn each_anti_lag(table: &mut toml::Table) -> bool {
    let mut folded = fold_anti_lag(table, None);
    let above = table.get("display").and_then(|display| display.get("frame_start")).and_then(toml::Value::as_str).map(str::to_owned);
    if let Some(toml::Value::Table(profiles)) = table.get_mut("profile") {
        for (_, part) in profiles.iter_mut() {
            if let toml::Value::Table(part) = part {
                folded |= fold_anti_lag(part, above.as_deref());
            }
        }
    }
    folded
}

/// A config file's layer. A file that still has a key a later one replaced is read as that one.
fn layer_of(text: &str) -> Result<SettingsLayer, String> {
    toml::from_str(text).or_else(|error: toml::de::Error| {
        // Text that is not TOML at all keeps the first error, which names the line.
        let Ok(mut table) = toml::from_str::<toml::Table>(text) else {
            return Err(error.to_string());
        };
        // Every old key folds: `|`, not `||`.
        if !(each_display(&mut table, fold_fsr4) | each_anti_lag(&mut table)) {
            return Err(error.to_string());
        }
        toml::Value::Table(table).try_into().map_err(|error: toml::de::Error| error.to_string())
    })
}

/// `fold_fsr4` on an edited file, so that a file the launcher or the in-game menu writes no longer has the old key.
fn fold_fsr4_kept(display: &mut dyn toml_edit::TableLike) {
    let Some(preset) = display
        .get("fsr4")
        .and_then(toml_edit::Item::as_str)
        .filter(|preset| old_fsr4(&toml::Value::String((*preset).to_owned())))
        .map(str::to_owned)
    else {
        return;
    };
    display.remove("fsr4");
    let upscaler = if preset == "off" { "title" } else { "fsr4" };
    if !display.contains_key("upscaler") {
        display.insert("upscaler", toml_edit::value(upscaler));
    }
    if preset != "off" && !display.contains_key("upscaler_quality") {
        display.insert("upscaler_quality", toml_edit::value(preset));
    }
}

/// `fold_anti_lag` on a part of an edited file.
fn fold_anti_lag_kept(part: &mut dyn toml_edit::TableLike, above: Option<&str>) {
    let Some(dev) = part.get_mut("dev").and_then(toml_edit::Item::as_table_like_mut) else {
        return;
    };
    let Some(on) = dev.get("anti_lag").and_then(toml_edit::Item::as_bool) else {
        return;
    };
    dev.remove("anti_lag");
    let Some(start) = old_anti_lag(on, above) else {
        return;
    };
    if !part.contains_key("display") {
        part.insert("display", implicit());
    }
    if let Some(display) = part.get_mut("display").and_then(toml_edit::Item::as_table_like_mut)
        && !display.contains_key("frame_start")
    {
        display.insert("frame_start", toml_edit::value(start));
    }
}

fn fold_kept(document: &mut toml_edit::DocumentMut) {
    if let Some(display) = document.get_mut("display").and_then(toml_edit::Item::as_table_like_mut) {
        fold_fsr4_kept(display);
    }
    fold_anti_lag_kept(document.as_table_mut(), None);
    let above = document
        .get("display")
        .and_then(|display| display.get("frame_start"))
        .and_then(toml_edit::Item::as_str)
        .map(str::to_owned);
    if let Some(profiles) = document.get_mut("profile").and_then(toml_edit::Item::as_table_like_mut) {
        for (_, layer) in profiles.iter_mut() {
            if let Some(display) = layer
                .as_table_like_mut()
                .and_then(|layer| layer.get_mut("display"))
                .and_then(toml_edit::Item::as_table_like_mut)
            {
                fold_fsr4_kept(display);
            }
            if let Some(layer) = layer.as_table_like_mut() {
                fold_anti_lag_kept(layer, above.as_deref());
            }
        }
    }
}

fn set_in(document: &mut toml_edit::DocumentMut, profile: Option<&str>, key: &str, value: Option<&toml::Value>) -> Result<(), String> {
    let path: Vec<&str> = profile.into_iter().flat_map(|name| ["profile", name]).chain(key.split('.')).collect();
    let (leaf, tables) = path.split_last().ok_or("an empty key")?;
    let mut table: &mut dyn toml_edit::TableLike = document.as_table_mut();
    for name in tables {
        if !table.contains_key(name) {
            if value.is_none() {
                return Ok(());
            }
            table.insert(name, implicit());
            if !table.contains_key(name) {
                // An inline table holds only values, so a part under it is one too.
                table.insert(name, toml_edit::Item::Value(toml_edit::Value::InlineTable(Default::default())));
            }
        }
        table = table
            .get_mut(name)
            .and_then(toml_edit::Item::as_table_like_mut)
            .ok_or_else(|| format!("{name} is not a table"))?;
    }
    match value {
        Some(value) => {
            table.insert(leaf, toml_edit::value(edit_value(value)));
        }
        None => {
            table.remove(leaf);
        }
    }
    Ok(())
}

/// `text` with each key of `changes` set in `profile`'s part (removed for None), every other line as it was.
fn edited(text: &str, profile: Option<&str>, changes: &[(&str, Option<&toml::Value>)]) -> Result<String, String> {
    let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    fold_kept(&mut document);
    for (key, value) in changes {
        let redundant = profile.is_none()
            && matches!(*key, "display.vignette" | "display.depth_of_field" | "display.heat_haze")
            && value.and_then(toml::Value::as_bool) == Some(true);
        set_in(&mut document, profile, key, if redundant { None } else { *value })?;
    }
    if changes.iter().any(|(key, _)| matches!(*key, "display.upscaler" | "display.dlss_frame_generation" | "display.xefg")) {
        let layers = layer_of(&document.to_string())?;
        let mut display = Display::default();
        let mut origins = Origins::default();
        display.apply(&layers.display, "display", &Source::File, &mut origins);
        if let Some(layer) = profile.and_then(|name| layers.profile.get(name)) {
            display.apply(&layer.display, "display", &Source::File, &mut origins);
        }
        if display.fidelityfx().preset().is_none() {
            if display.xefg {
                set_in(&mut document, profile, "display.xefg", Some(&false.into()))?;
            }
            if display.frame_generation {
                set_in(&mut document, profile, "display.frame_generation", Some(&false.into()))?;
            }
            if display.dlss_frame_generation != dlssg::Mode::Off {
                set_in(&mut document, profile, "display.dlss_frame_generation", Some(&"off".into()))?;
            }
        }
    }
    Ok(document.to_string())
}

fn rewrite(file: &Path, change: impl FnOnce(&str) -> Result<String, String>) -> Result<(), Failure> {
    rewrite_with(file, std::fs::File::lock, change)
}

pub fn try_write(file: &Path, profile: Option<&str>, key: &str, value: Option<&toml::Value>) -> Result<(), Failure> {
    rewrite_with(file, |lock| lock.try_lock().map_err(Into::into), |text| edited(text, profile, &[(key, value)]))
}

fn rewrite_with(
    file: &Path,
    acquire: fn(&std::fs::File) -> std::io::Result<()>,
    change: impl FnOnce(&str) -> Result<String, String>,
) -> Result<(), Failure> {
    let failed = |why: &dyn fmt::Display| Failure::Config(format!("{}: {why}", file.display()));
    let folder = file.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(|error| failed(&error))?;
    // The launcher and the in-game menu can both write while a run is on: one read-change-replace at a time,
    // held on a file beside the config, since the replace gives the config itself a new inode.
    let mut lock_name = file.file_name().unwrap_or_default().to_os_string();
    lock_name.push(".lock");
    let lock = std::fs::File::create(folder.join(lock_name)).map_err(|error| failed(&error))?;
    match acquire(&lock) {
        Ok(()) => {}
        // A filesystem without locks still takes the write, unlocked, as before the lock.
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
            tracing::warn!(file = %file.display(), "config: no file locks here, writing without one");
        }
        Err(error) => return Err(failed(&error)),
    }
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(failed(&error)),
    };
    let new = change(&text).map_err(|why| failed(&why))?;
    let mut temporary = tempfile::NamedTempFile::new_in(folder).map_err(|error| failed(&error))?;
    std::io::Write::write_all(&mut temporary, new.as_bytes()).map_err(|error| failed(&error))?;
    temporary.persist(file).map_err(|error| failed(&error))?;
    Ok(())
}

pub fn repair_line(text: &str) -> Option<(String, String)> {
    if layer_of(text).is_ok() {
        return None;
    }
    let at = toml::from_str::<SettingsLayer>(text).err()?.span()?.start;
    let start = text.get(..at)?.rfind('\n').map_or(0, |i| i + 1);
    let end = text.get(at..)?.find('\n').map_or(text.len(), |i| at + i + 1);
    let line = &text[start..end];
    let key = line.split_once('=')?.0.trim();
    let document = toml_edit::Document::parse(text).ok()?;
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.') {
        return None;
    }
    fn setting_at(table: &toml_edit::Table, at: usize, start: usize, end: usize) -> Option<Vec<&str>> {
        for (name, item) in table {
            if let Some(nested) = item.as_table() {
                if let Some(mut path) = setting_at(nested, at, start, end) {
                    path.insert(0, name);
                    return Some(path);
                }
            } else if let Some(span) = item.span()
                && span.start >= start && span.end <= end
                && (span.contains(&at) || table.key(name).and_then(|key| key.span()).is_some_and(|range| range.contains(&at)))
            {
                return Some(vec![name]);
            }
        }
        None
    }
    let path = setting_at(document.as_table(), at, start, end)?;
    let (profile, parts) = match path.as_slice() {
        ["profile", name, parts @ ..] => (Some(*name), parts),
        parts => (None, parts),
    };
    let key = parts.join(".");
    let mut entries = Vec::new();
    Settings::default().entries("", &Origins::default(), &mut entries);
    let entry = entries.into_iter().find(|entry| entry.key == key)?;
    let label = match profile {
        Some(profile) => format!("{} for profile {profile}", entry.title),
        None => entry.title,
    };
    let mut fixed = text.to_owned();
    fixed.replace_range(start..end, "");
    layer_of(&fixed).ok()?;
    Some((label, fixed))
}

pub fn repair(file: &Path, original: &str) -> Result<PathBuf, Failure> {
    let mut backup = PathBuf::new();
    rewrite(file, |text| {
        if text != original || !file.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err("Configuration changed. Reload before trying again.".into());
        }
        let (_, fixed) = repair_line(text).ok_or("Could not isolate a single setting.")?;
        let saved = tempfile::Builder::new().prefix("config-").suffix(".toml.bak")
            .tempfile_in(file.parent().ok_or("Missing configuration folder")?).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut saved.as_file(), text.as_bytes()).map_err(|e| e.to_string())?;
        saved.as_file().sync_all().map_err(|e| e.to_string())?;
        backup = saved.keep().map_err(|e| e.to_string())?.1;
        Ok(fixed)
    })?;
    Ok(backup)
}

pub fn write(file: &Path, profile: Option<&str>, key: &str, value: Option<&toml::Value>) -> Result<(), Failure> {
    write_all(file, profile, &[(key, value)])
}

/// [`write`] for several keys, in one rewrite of the file.
pub fn write_all(file: &Path, profile: Option<&str>, changes: &[(&str, Option<&toml::Value>)]) -> Result<(), Failure> {
    rewrite(file, |text| edited(text, profile, changes))
}

/// Writes each of `changes` that `profile`'s part of `file` (the top for None) does not set yet, all under one
/// lock, and gives the keys it wrote. A key the part sets keeps the file's value.
pub fn write_missing(file: &Path, profile: Option<&str>, changes: &[(&str, &toml::Value)]) -> Result<Vec<String>, Failure> {
    let mut wrote = Vec::new();
    rewrite(file, |text| {
        let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
        fold_kept(&mut document);
        for (key, value) in changes {
            if !set_already(&document, profile, key) {
                set_in(&mut document, profile, key, Some(value))?;
                wrote.push((*key).to_owned());
            }
        }
        Ok(if wrote.is_empty() { text.to_owned() } else { document.to_string() })
    })?;
    Ok(wrote)
}

/// Whether `profile`'s part of `document` (the top for None) holds `key`.
fn set_already(document: &toml_edit::DocumentMut, profile: Option<&str>, key: &str) -> bool {
    let path: Vec<&str> = profile.into_iter().flat_map(|name| ["profile", name]).chain(key.split('.')).collect();
    let Some((leaf, tables)) = path.split_last() else {
        return false;
    };
    let mut table: &dyn toml_edit::TableLike = document.as_table();
    for name in tables {
        match table.get(name).and_then(toml_edit::Item::as_table_like) {
            Some(inner) => table = inner,
            None => return false,
        }
    }
    table.contains_key(leaf)
}

/// Where the in-game menu writes a change: the file and the profile the run read, and the keys a `--set`
/// gave, which win over the file on the next launch too.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Written {
    pub file: PathBuf,
    pub profile: Option<String>,
    pub pinned: Vec<String>,
}

impl Resolved {
    /// The [`Written`] for this run, with which of `keys` a `--set` gave.
    pub fn written(&self, keys: &[&str]) -> Written {
        Written {
            // The title process may run from another folder than the one a relative --config was given in.
            file: std::path::absolute(&self.file).unwrap_or_else(|_| self.file.clone()),
            profile: self.profile.clone(),
            pinned: keys
                .iter()
                .filter(|key| matches!(self.origins.of(key), Source::Flag(_)))
                .map(|key| (*key).to_owned())
                .collect(),
        }
    }
}

static WRITTEN: std::sync::OnceLock<Written> = std::sync::OnceLock::new();

pub fn install_written(written: Written) {
    let _ = WRITTEN.set(written);
}

/// The run's [`Written`]: None in a process no run started, where nothing is written back.
pub fn written() -> Option<&'static Written> {
    WRITTEN.get()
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
        let failed = |why: String| Failure::Config(format!("--set {pair}: {why}"));
        if key.trim() == "display.fsr4" {
            match raw.trim().trim_matches('"') {
                "off" => Settings::set(&mut layer, "display.upscaler", "title").map_err(failed)?,
                preset => {
                    Settings::set(&mut layer, "display.upscaler_quality", preset).map_err(failed)?;
                    Settings::set(&mut layer, "display.upscaler", "fsr4").map_err(failed)?;
                }
            }
        } else if key.trim() == "dev.anti_lag" {
            // Over whatever the file asks for: false turns Anti-Lag 2 off, to the default.
            let on = raw.trim().parse::<bool>().map_err(|_| failed("expected true or false".to_owned()))?;
            Settings::set(&mut layer, "display.frame_start", if on { "anti_lag" } else { "present_timed" }).map_err(failed)?;
        } else {
            Settings::set(&mut layer, key.trim(), raw).map_err(failed)?;
        }
        Ok(Self {
            name: "--set".to_owned(),
            layer,
        })
    }
}

/// How many keys a layer sets itself, including values equal to the ones it would inherit.
fn explicit(layer: &SettingsLayer, source: &Source) -> usize {
    let (mut settings, mut origins, mut entries) = (Settings::default(), Origins::default(), Vec::new());
    settings.apply(layer, "", source, &mut origins);
    settings.entries("", &origins, &mut entries);
    entries.iter().filter(|entry| entry.source == *source).count()
}

pub fn resolve(file: Option<&Path>, profile: Option<&str>, flags: &[Flag]) -> Result<Resolved, Failure> {
    let path = file.map_or_else(paths::config_file, Path::to_path_buf);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && file.is_none() => None,
        Err(error) => return Err(Failure::Config(format!("{}: {error}", path.display()))),
    };
    let mut base: SettingsLayer = match &text {
        Some(text) => layer_of(text).map_err(|error| Failure::Config(format!("{}: {error}", path.display())))?,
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
    let mut settings = Settings::default();
    let mut origins = Origins::default();
    settings.apply(&base, "", &Source::File, &mut origins);
    if let Some((name, layer)) = chosen {
        settings.apply(layer, "", &Source::Profile(name.to_owned()), &mut origins);
    }
    for flag in flags {
        settings.apply(&flag.layer, "", &Source::Flag(flag.name.clone()), &mut origins);
    }
    if !settings.dev.nv05 && matches!(origins.of("dev.pager_vram"), Source::Default) {
        settings.dev.pager_vram = false;
    }
    Ok(Resolved {
        settings,
        origins,
        file: path,
        found: text.is_some(),
        profile: chosen.map(|(name, _)| name.to_owned()),
        explicit: std::iter::once((None, explicit(&base, &Source::File)))
            .chain(profiles.iter().map(|(name, layer)| (Some(name.clone()), explicit(layer, &Source::Profile(name.clone())))))
            .collect(),
        profiles: profiles.into_keys().collect(),
    })
}

static INSTALLED: Installed<Settings> = Installed::new();

pub fn get() -> &'static Settings {
    INSTALLED.get()
}

fn loader_settings(s: &Settings) -> (pengvin_loader::settings::Settings, Option<Fly>) {
    let script = &s.dev.script;
    let benchmark_flight = script.benchmark_flight.is_some();
    let route = script
        .benchmark_flight
        .clone()
        .map(|place| Route::Flight(pengvin_loader::route::Text::File(place)))
        .or_else(|| script.route.clone());
    let (drive, fly) = match route.map(Route::split) {
        Some(Ok(route)) => (Some(route), None),
        Some(Err(fly)) => (None, Some(fly)),
        None => (None, None),
    };
    let amd_fg = s.display.frame_generation
        || (s.live_upscaling() && s.paths.fsr4().join(pengvin_hle::modules::fidelityfx::FRAMEGEN_DLL).is_file());
    let dlssg = s.prepare_dlssg();
    let loader = pengvin_loader::settings::Settings {
        output: s.display.output,
        render_scale: s.display.own_scale(),
        fsr4: s.display.fidelityfx(),
        frame_interval: s.display.frame_interval,
        hold_watchdog: s.dev.hold_watchdog,
        recording_threads: s.dev.recording_threads,
        recording_async_compute: if s.dev.recording_async_compute {
            pengvin_loader::recording_threads::AsyncCompute::Keep
        } else {
            pengvin_loader::recording_threads::AsyncCompute::Off
        },
        pad_speaker_off: !s.audio.controller_speaker,
        frame_generation: amd_fg || (dlssg && s.dev.dlss_frame_generation_camera),
        separate_ui: amd_fg || dlssg || s.prepare_xefg(),
        first_person: s.title.first_person,
        mod_menu: s.dev.mod_menu.clone(),
        benchmark_session: script.benchmark_session.clone(),
        script: drive.map(|route| pengvin_loader::script_hook::Script {
            route,
            benchmark_flight,
            spin: script.spin,
            look_down: script.look_down,
            spin_stick: script.spin_stick,
            aim: script.aim,
            weapon_wheel: script.weapon_wheel,
            clock: script.clock,
            shots: script.shots.clone().map_or_else(|| s.paths.logs.join("shots"), PathBuf::from),
        }),
        geometry_probe: script.geometry_probe.clone(),
        geometry_probe_verify_candidates: script.geometry_probe_verify_candidates,
    };
    (loader, fly)
}

impl Settings {
    pub fn live_upscaling(&self) -> bool {
        self.title.menu && self.display.fidelityfx().preset().is_some()
    }

    pub fn verified_xess(&self) -> bool {
        crate::setup::Step::Xess.installed(self)
    }

    fn prepare_xefg(&self) -> bool {
        self.display.xefg || (self.live_upscaling() && crate::setup::Step::Xefg.installed(self))
    }

    pub fn prepare_dlssg(&self) -> bool {
        if self.display.dlss_frame_generation != dlssg::Mode::Off {
            return true;
        }
        self.live_upscaling() && crate::setup::Step::Dlssg.installed(self)
    }
}

fn gpu_settings(s: &Settings) -> pengvin_gpu::settings::Settings {
    pengvin_gpu::settings::Settings {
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
        deep: pengvin_gpu::settings::Deep { bare_every: s.profiling.bare_every, every: s.profiling.deep_every, slow_ms: s.profiling.deep_slow_ms },
        dlss: if s.display.selected_upscaler() == Upscaler::Dlss
            || (s.live_upscaling() && s.paths.dlss().join(dlss::ENGINE).is_file())
        {
            Dlss::M
        } else {
            Dlss::Off
        },
        xefg: s.prepare_xefg().then(|| dlssg::xefg::Asked {
            folder: s.paths.xefg(),
            enabled: s.display.xefg,
        }),
        dlssg: s.prepare_dlssg().then(|| dlssg::Asked {
            mode: s.display.dlss_frame_generation,
            shown: s.display.dlss_frame_generation_frames,
            folder: s.paths.dlssg(),
        }),
        frame_start: s.display.frame_start,
        targets_on_card: s.dev.targets_on_card,
        mip_bias: s.dev.mip_bias,
        discard: pengvin_gpu::settings::Discard {
            zero: s.dev.discard_zero,
            poison: s.dev.discard_poison.clone(),
            tally: s.dev.discard_tally,
        },
        marks: s.dev.marks,
    }
}

pub fn install(settings: &Settings) {
    let s = settings.clone();
    if s.dev.script.benchmark_session.is_some() {
        rico::turn::enable_benchmark_camera();
    }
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
    let (loader, fly) = loader_settings(&s);
    pengvin_loader::settings::install(loader);
    crate::mips::set_lod_scale(s.dev.lod_scale.map(|scale| scale.get()));
    pengvin_gpu::settings::install(gpu_settings(&s));
    pengvin_hle::settings::install(pengvin_hle::settings::Settings {
        skip_bink: s.title.skip_bink,
        text_entry: crate::gui::ask::from_the_title,
        frame_generation: s.display.frame_generation,
        dlss: (s.display.selected_upscaler() == Upscaler::Dlss).then(|| dlss::Files::in_folder(&s.paths.dlss())),
        mute: s.audio.mute,
        speakers: s.audio.speakers,
        keyboard_mouse: s.input.keyboard_mouse,
        mouse_sensitivity: s.input.mouse_sensitivity,
        mouse_aim_sensitivity: s.input.mouse_aim_sensitivity,
        fly,
        fly_where: s.dev.fly_where,
        fsr_sharpness: s.dev.fsr_sharpness,
        keys: pengvin_hle::settings::Keys {
            always: s.dev.keys.always.clone(),
            menu: if s.dev.script.benchmark_flight.is_none() {
                s.dev.keys.menu.clone()
            } else {
                None
            },
            world: s.dev.keys.world.as_ref().map(|world| world.keys.clone()),
        },
    });
    pengvin_loader::pad_effects::set_adaptive_triggers(s.input.adaptive_triggers);
    pengvin_gpu::console::set(s.title.console);
    pengvin_core::hud::start(s.display.perf_hud);
    pengvin_core::hud::on_press(crate::pengvin_menu::config::perf_hud_pressed);
    pengvin_gpu::hud::configure(
        s.display.perf_hud_look(),
        s.display.fidelityfx().preset().map_or("off", |preset| preset.name()),
    );
    pengvin_gpu::switch_frame_generation(s.display.frame_generation);
    INSTALLED.install(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_keys_that_need_another_conflict_without_it() {
        let quality = Upscaler::Fsr4;
        let (off, lite) = (dlssg::Mode::Off, dlssg::Mode::Lite);
        let cases = [
            ("all off", Dlss::Off, Upscaler::Title, off, false, 0),
            ("dlss with fsr4", Dlss::M, quality, off, false, 0),
            ("dlss without fsr4", Dlss::M, Upscaler::Title, off, false, 1),
            ("nvidia's frame generation with fsr4", Dlss::M, quality, lite, false, 0),
            ("nvidia's frame generation without fsr4", Dlss::Off, Upscaler::Title, lite, false, 1),
            ("both frame generations", Dlss::Off, quality, lite, true, 1),
            ("amd's frame generation alone", Dlss::Off, quality, off, true, 0),
        ];
        for (name, dlss, upscaler, dlss_frame_generation, frame_generation, conflicts) in cases {
            let display = Display { dlss, upscaler, dlss_frame_generation, frame_generation, ..Display::default() };
            assert_eq!(display.conflicts().len(), conflicts, "case {name}");
        }
    }

    #[test]
    fn frames_shown_a_title_frame_take_two_to_six() {
        for (value, ok) in [("1", false), ("2", true), ("4", true), ("6", true), ("7", false)] {
            let mut layer = SettingsLayer::default();
            let set = Settings::set(&mut layer, "display.dlss_frame_generation_frames", value);
            assert_eq!(set.is_ok(), ok, "{value}");
        }
    }

    #[test]
    fn the_pager_keys_are_refused_without_the_key_they_build_on() {
        let dev = |nv05, pager_vram, pager_drift| Dev { nv05, pager_vram, pager_drift, ..Dev::default() };
        let cases = [
            ("all off", dev(false, false, PagerDrift::Off), 0),
            ("nv05 alone", dev(true, false, PagerDrift::Off), 0),
            ("card memory on nv05", dev(true, true, PagerDrift::Off), 0),
            ("full drift", dev(true, true, PagerDrift::All), 0),
            ("map_data drift", dev(true, true, PagerDrift::MapData), 0),
            ("card memory without nv05", dev(false, true, PagerDrift::Off), 1),
            ("drift without card memory", dev(true, false, PagerDrift::MapData), 1),
            ("drift with neither", dev(false, false, PagerDrift::All), 1),
            ("drift and card memory without nv05", dev(false, true, PagerDrift::All), 1),
        ];
        for (name, dev, refused) in cases {
            assert_eq!(dev.refusals().len(), refused, "{name}");
        }
    }

    #[test]
    fn geometry_probe_settings_survive_the_title_handoff_without_selecting_a_tour() {
        let mut settings = Settings::default();
        let mut origins = Origins::default();
        for value in [
            "dev.script.geometry_probe=probe.json",
            "dev.script.geometry_probe_verify_candidates=true",
        ] {
            let flag = Flag::set(value).unwrap();
            settings.apply(&flag.layer, "", &Source::Flag(flag.name), &mut origins);
        }
        let mut child = serde_json::from_slice::<Settings>(&serde_json::to_vec(&settings).unwrap()).unwrap();
        let (loader, fly) = loader_settings(&child);
        let manifest = std::path::absolute("probe.json").unwrap();
        assert_eq!(loader.geometry_probe.as_deref(), Some(manifest.as_path()));
        assert!(loader.geometry_probe_verify_candidates);
        assert!(loader.script.is_none());
        assert!(fly.is_none());
        child.dev.script.route = Some(Route::Here);
        assert_eq!(loader_settings(&child).0.script.unwrap().route, Route::Here);
    }

    #[test]
    fn benchmark_session_reaches_the_title_with_or_without_a_startup_flight() {
        let mut settings = Settings::default();
        let mut origins = Origins::default();
        for value in [
            "dev.script.benchmark_session=session.json",
            "dev.script.benchmark_flight=route.txt",
        ] {
            let flag = Flag::set(value).unwrap();
            settings.apply(&flag.layer, "", &Source::Flag(flag.name), &mut origins);
            let json = serde_json::to_vec(&settings).unwrap();
            let child = serde_json::from_slice::<Settings>(&json).unwrap();
            let (loader, fly) = loader_settings(&child);
            let session = std::path::absolute("session.json").unwrap();
            assert_eq!(loader.benchmark_session.as_deref(), Some(session.as_path()));
            assert_eq!(loader.script.is_some(), value.contains("benchmark_flight"));
            assert!(fly.is_none());
        }
    }

    fn config(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let file = dir.path().join("config.toml");
        std::fs::write(&file, text).expect("config.toml written");
        (dir, file)
    }

    #[test]
    fn every_dev_key_has_a_help_line() {
        let entries = resolved("", None, &[]).entries();
        let dev: Vec<_> = entries.iter().filter(|entry| entry.key.starts_with("dev.")).collect();
        assert!(dev.iter().any(|entry| entry.key.starts_with("dev.rico.")), "the [dev] keys include its subsections");
        let missing: Vec<_> = dev.iter().filter(|entry| entry.help.is_empty()).map(|entry| &entry.key).collect();
        assert!(missing.is_empty(), "[dev] keys with no #[help], which the launcher shows under their row: {missing:?}");
    }

    fn resolve_text(text: &str, profile: Option<&str>) -> Display {
        resolved(text, profile, &[]).settings.display
    }

    fn resolved(text: &str, profile: Option<&str>, flags: &[Flag]) -> Resolved {
        let (_dir, file) = config(text);
        resolve(Some(&file), profile, flags).expect("the config resolves")
    }

    #[test]
    fn profile_override_counts_come_from_each_layer() {
        let text = "game = \"/games/title\"\n[display]\nvsync = true\n\n[profile.same.display]\nvsync = true\n\n[profile.empty]\n";
        let resolved = resolved(text, None, &[]);
        let count = |name: Option<&str>| resolved.explicit.get(&name.map(str::to_owned)).copied();
        assert_eq!(count(None), Some(2), "the top of the file, without its profiles");
        assert_eq!(count(Some("same")), Some(1), "a value equal to the inherited one still counts");
        assert_eq!(count(Some("empty")), Some(0));
    }

    #[test]
    fn a_file_with_the_old_fsr4_key_reads_as_the_upscaler_and_its_quality() {
        let cases = [
            ("a preset", "[display]\nfsr4 = \"balanced\"\n", None, Upscaler::Fsr4, Fsr4Preset::Balanced),
            ("off is the title's upscaler", "[display]\nfsr4 = \"off\"\n", None, Upscaler::Title, Fsr4Preset::Quality),
            (
                "a profile's off beats the top's preset; one quality serves every upscaler",
                "[display]\nfsr4 = \"balanced\"\n\n[profile.p.display]\nfsr4 = \"off\"\n",
                Some("p"),
                Upscaler::Title,
                Fsr4Preset::Balanced,
            ),
            (
                "a profile's off keeps a quality the profile sets",
                "[display]\nfsr4 = \"balanced\"\n\n[profile.p.display]\nfsr4 = \"off\"\nupscaler_quality = \"performance\"\n",
                Some("p"),
                Upscaler::Title,
                Fsr4Preset::Performance,
            ),
            (
                "a new key the file sets wins",
                "[display]\nfsr4 = \"performance\"\nupscaler = \"fsr3\"\n",
                None,
                Upscaler::Fsr3,
                Fsr4Preset::Performance,
            ),
            ("in a profile", "[profile.p.display]\nfsr4 = \"native\"\n", Some("p"), Upscaler::Fsr4, Fsr4Preset::NativeAA),
        ];
        for (name, text, profile, upscaler, quality) in cases {
            let display = resolved(text, profile, &[]).settings.display;
            assert_eq!((display.upscaler, display.upscaler_quality), (upscaler, quality), "case {name}");
        }
    }

    #[test]
    fn a_file_with_the_old_anti_lag_key_reads_as_frame_start() {
        let cases = [
            ("true is Anti-Lag 2", "[dev]\nanti_lag = true\n", None, FrameStart::AntiLag),
            ("false keeps Anti-Lag 2 off", "[dev]\nanti_lag = false\n", None, FrameStart::PresentTimed),
            ("a frame_start the file sets wins", "[display]\nframe_start = \"off\"\n\n[dev]\nanti_lag = true\n", None, FrameStart::Off),
            ("in a profile", "[profile.p.dev]\nanti_lag = true\n", Some("p"), FrameStart::AntiLag),
            ("the top's reaches a profile", "[dev]\nanti_lag = true\n\n[profile.p.display]\nvsync = true\n", Some("p"), FrameStart::AntiLag),
            (
                "a profile's false turns the top's Anti-Lag 2 off",
                "[dev]\nanti_lag = true\n\n[profile.p.dev]\nanti_lag = false\n",
                Some("p"),
                FrameStart::PresentTimed,
            ),
            (
                "a profile's false keeps the top's off",
                "[display]\nframe_start = \"off\"\n\n[profile.p.dev]\nanti_lag = false\n",
                Some("p"),
                FrameStart::Off,
            ),
        ];
        for (name, text, profile, want) in cases {
            assert_eq!(resolve_text(text, profile).frame_start, want, "case {name}");
        }
    }

    #[test]
    fn a_file_with_a_key_nothing_replaced_or_an_old_key_of_the_wrong_kind_still_fails_to_read() {
        let cases = [
            ("an unknown key beside the old one", "[display]\nfsr4 = \"quality\"\nnot_a_key = 1\n", None, "not_a_key = 1"),
            ("a bool", "[display]\nfsr4 = true\n", None, "fsr4 = true"),
            ("a number", "[display]\nfsr4 = 123\n", None, "fsr4 = 123"),
            ("a preset there never was", "[display]\nfsr4 = \"nonsense\"\n", None, "fsr4 = \"nonsense\""),
            ("a bool in a profile", "[display]\nfsr4 = \"quality\"\n\n[profile.p.display]\nfsr4 = true\n", Some("p"), "fsr4 = true"),
            ("an unknown key beside the old anti_lag", "[dev]\nanti_lag = true\nnot_a_key = 1\n", None, "not_a_key = 1"),
            ("anti_lag as a string", "[dev]\nanti_lag = \"on\"\n", None, "anti_lag = \"on\""),
            ("anti_lag as a number in a profile", "[dev]\nanti_lag = true\n\n[profile.p.dev]\nanti_lag = 1\n", Some("p"), "anti_lag = 1"),
        ];
        for (name, text, profile, kept) in cases {
            let (_dir, file) = config(text);
            let Err(error) = resolve(Some(&file), profile, &[]) else {
                panic!("case {name}: read without an error");
            };
            let key = kept.split(' ').next().unwrap_or_default();
            assert!(error.message().contains(key), "case {name}: the error names {key}: {}", error.message());
            let new = edited(text, None, &[]).expect("edited");
            assert!(new.contains(kept), "case {name}: a write keeps what it cannot fold: {new}");
        }
    }

    #[test]
    fn a_write_into_a_one_line_table_keeps_it_one_line() {
        let cases = [
            ("the top", "display = { vsync = true }\n", None),
            ("a profile", "profile = { p = { display = { vsync = true } } }\n", Some("p")),
            ("a profile with no display yet", "profile = { p = { audio = { mute = true } } }\n", Some("p")),
        ];
        for (name, text, profile) in cases {
            let new = edited(text, profile, &[("display.fullscreen", Some(&toml::Value::Boolean(true)))])
                .unwrap_or_else(|why| panic!("case {name}: {why}"));
            let (_dir, file) = config(&new);
            let display = resolve(Some(&file), profile, &[]).expect("resolves").settings.display;
            assert!(display.fullscreen, "case {name}: {new}");
            assert_eq!(new.lines().count(), 1, "case {name}: still one line: {new}");
            assert!(!new.contains('['), "case {name}: no table header: {new}");
        }
    }

    #[test]
    fn a_write_waits_for_another_writer_and_keeps_its_keys() {
        let (_dir, file) = config("[display]\nvsync = true\n");
        let other = std::fs::File::create(file.with_file_name("config.toml.lock")).expect("the lock file");
        other.lock().expect("held by the other writer");
        let writer = {
            let file = file.clone();
            std::thread::spawn(move || write(&file, None, "display.fullscreen", Some(&toml::Value::Boolean(true))))
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!std::fs::read_to_string(&file).expect("config").contains("fullscreen"), "no write while the lock is held");
        // The other writer's change, made under its lock.
        std::fs::write(&file, "[display]\nvsync = true\noutput = \"1920x1080\"\n").expect("the other write");
        drop(other);
        writer.join().expect("the writer").expect("writes");
        let text = std::fs::read_to_string(&file).expect("config");
        assert!(text.contains("fullscreen = true") && text.contains("output = \"1920x1080\""), "both changes: {text}");
    }

    #[test]
    fn writing_what_is_missing_leaves_what_the_part_sets() {
        let (_dir, file) = config("[display]\nfsr4 = \"off\"\n\n[profile.p.display]\nvsync = true\n");
        let changes = [
            ("display.upscaler", &toml::Value::String("fsr4".into())),
            ("display.vsync", &toml::Value::Boolean(false)),
        ];
        let wrote = write_missing(&file, None, &changes).expect("writes");
        assert_eq!(wrote, ["display.vsync"], "the old fsr4 = \"off\" counts as the upscaler set");
        let wrote = write_missing(&file, Some("p"), &changes).expect("writes");
        assert_eq!(wrote, ["display.upscaler"], "the profile sets vsync; the top's upscaler is not the profile's");
        let p = resolve(Some(&file), Some("p"), &[]).expect("resolves").settings.display;
        assert_eq!(p.upscaler, Upscaler::Fsr4);
        assert!(p.vsync);
        let top = resolve(Some(&file), None, &[]).expect("resolves").settings.display;
        assert_eq!(top.upscaler, Upscaler::Title);
        assert!(!top.vsync);
    }

    #[test]
    fn heat_haze_defaults_on_and_a_profile_can_override_an_inherited_off() {
        let text = "[display]\nheat_haze = false\n\n[profile.p.display]\nvsync = true\n";
        let key = crate::pengvin_menu::shared::HEAT_HAZE;
        let on = [(key, Some(&toml::Value::Boolean(true)))];

        let profile = edited(text, Some("p"), &on).unwrap();
        let reset = edited(&profile, Some("p"), &[(key, None)]).unwrap();
        let top = edited(text, None, &on).unwrap();

        assert!(resolved(&profile, Some("p"), &[]).settings.display.heat_haze);
        assert!(!resolved(&reset, Some("p"), &[]).settings.display.heat_haze);
        assert!(top.parse::<toml::Table>().unwrap()["display"].get("heat_haze").is_none());
        assert!(resolved(&top, None, &[]).settings.display.heat_haze, "removing the override restores the title's heat haze");
    }

    #[test]
    fn off_renders_at_the_output_size_whatever_render_scale_says() {
        let half = Some(RenderScale::new(0.5).expect("a scale"));
        let full = Some(RenderScale::new(1.0).expect("a scale"));
        let cases = [
            ("off with no scale", Upscaler::Off, None, full),
            ("off over a scale", Upscaler::Off, half, full),
            ("the title's with a scale", Upscaler::Title, half, half),
            ("the title's alone", Upscaler::Title, None, None),
        ];
        for (name, upscaler, render_scale, want) in cases {
            let display = Display { upscaler, render_scale, ..Settings::default().display };
            assert_eq!(display.own_scale(), want, "case {name}");
        }
    }

    #[test]
    fn an_old_set_of_display_fsr4_asks_for_the_new_keys() {
        let cases = [
            ("display.fsr4=balanced", Upscaler::Fsr4, Fsr4Preset::Balanced),
            ("display.fsr4=off", Upscaler::Title, Fsr4Preset::Quality),
        ];
        for (pair, upscaler, quality) in cases {
            let flags = [Flag::set(pair).expect("the flag parses")];
            let display = resolved("[display]\nupscaler = \"off\"\n", None, &flags).settings.display;
            assert_eq!((display.upscaler, display.upscaler_quality), (upscaler, quality), "case {pair}");
        }
    }

    #[test]
    fn an_old_set_of_dev_anti_lag_asks_for_frame_start_over_the_file() {
        let cases = [
            ("dev.anti_lag=true", "[display]\nframe_start = \"off\"\n", Some(FrameStart::AntiLag)),
            ("dev.anti_lag=false", "[display]\nframe_start = \"anti_lag\"\n", Some(FrameStart::PresentTimed)),
            ("dev.anti_lag=on", "", None),
        ];
        for (pair, text, want) in cases {
            let start = Flag::set(pair).ok().map(|flag| resolved(text, None, &[flag]).settings.display.frame_start);
            assert_eq!(start, want, "case {pair}");
        }
    }

    #[test]
    fn writing_any_key_moves_the_old_fsr4_key_and_keeps_the_other_lines() {
        let text = "# mine\n[display]\nfsr4 = \"balanced\" # FSR\nhdr = true\n\n[profile.p.display]\nfsr4 = \"off\"\n";
        let new = edited(text, None, &[("display.vsync", Some(&toml::Value::Boolean(true)))]).expect("edited");
        assert!(new.starts_with("# mine\n"), "the comment stays: {new}");
        let table: toml::Table = toml::from_str(&new).expect("still TOML");
        let display = table["display"].as_table().expect("a display table");
        assert_eq!(display.get("fsr4"), None, "{new}");
        assert_eq!(display["upscaler"].as_str(), Some("fsr4"), "{new}");
        assert_eq!(display["upscaler_quality"].as_str(), Some("balanced"), "{new}");
        assert_eq!(display["hdr"].as_bool(), Some(true), "{new}");
        assert_eq!(display["vsync"].as_bool(), Some(true), "{new}");
        let profile = table["profile"]["p"]["display"].as_table().expect("the profile's display");
        assert_eq!(profile.get("fsr4"), None, "{new}");
        assert_eq!(profile["upscaler"].as_str(), Some("title"), "a profile's \"off\" still overrides the top: {new}");
        assert_eq!(profile.get("upscaler_quality"), None, "{new}");
        assert_eq!(resolve_text(&new, Some("p")).upscaler, Upscaler::Title, "reads as the fold does: {new}");
        assert!(layer_of(&new).is_ok(), "the file reads without the fold: {new}");
    }

    #[test]
    fn writing_any_key_moves_the_old_anti_lag_key_and_keeps_the_other_lines() {
        let text = "# mine\n[dev]\nanti_lag = true # AL2\narena = true\n\n[profile.p.dev]\nanti_lag = false\n";
        let new = edited(text, None, &[("display.vsync", Some(&toml::Value::Boolean(true)))]).expect("edited");
        assert!(new.starts_with("# mine\n"), "the comment stays: {new}");
        let table: toml::Table = toml::from_str(&new).expect("still TOML");
        assert_eq!(table["dev"].get("anti_lag"), None, "{new}");
        assert_eq!(table["dev"]["arena"].as_bool(), Some(true), "{new}");
        assert_eq!(table["display"]["frame_start"].as_str(), Some("anti_lag"), "{new}");
        assert_eq!(table["display"]["vsync"].as_bool(), Some(true), "{new}");
        assert_eq!(table["profile"]["p"]["dev"].get("anti_lag"), None, "{new}");
        assert_eq!(
            table["profile"]["p"]["display"]["frame_start"].as_str(),
            Some("present_timed"),
            "a profile's false still turns the top's Anti-Lag 2 off: {new}"
        );
        assert!(toml::from_str::<SettingsLayer>(&new).is_ok(), "the file reads without the fold: {new}");
    }

    #[test]
    fn a_profiles_writes_set_and_remove_keys_in_its_part_only() {
        let text = "[display]\nvsync = false\nfullscreen = true\n\n[profile.p.display]\nfullscreen = true\n";
        let changes = [("display.vsync", Some(&toml::Value::Boolean(true))), ("display.fullscreen", None)];
        let new = edited(text, Some("p"), &changes).expect("edited");
        let table: toml::Table = toml::from_str(&new).expect("still TOML");
        assert_eq!(table["display"]["vsync"].as_bool(), Some(false), "the top part is the default profile's: {new}");
        assert_eq!(table["display"]["fullscreen"].as_bool(), Some(true), "{new}");
        let profile = table["profile"]["p"]["display"].as_table().expect("the profile's display");
        assert_eq!(profile.get("vsync").and_then(toml::Value::as_bool), Some(true), "{new}");
        assert_eq!(profile.get("fullscreen"), None, "{new}");
    }

    #[test]
    fn written_names_the_profile_and_only_the_keys_a_set_gave() {
        let flags = [Flag::set("display.vsync=true").expect("the flag parses")];
        let resolved = resolved(
            "[display]\nfullscreen = true\n\n[profile.p.display]\noutput = \"1920x1080\"\n",
            Some("p"),
            &flags,
        );
        let written = resolved.written(crate::pengvin_menu::shared::KEYS);
        assert_eq!(written.profile.as_deref(), Some("p"));
        assert_eq!(written.file, resolved.file);
        assert_eq!(written.pinned, ["display.vsync"]);
    }

    #[test]
    fn written_names_a_relative_config_by_its_whole_path() {
        let mut resolved = resolved("", None, &[]);
        resolved.file = PathBuf::from("here/config.toml");
        let written = resolved.written(&[]);
        assert!(written.file.is_absolute(), "{}", written.file.display());
        assert!(written.file.ends_with("here/config.toml"), "{}", written.file.display());
    }

    #[test]
    fn the_pause_menus_ini_no_longer_changes_what_a_run_resolves() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let saves = dir.path().join("saves");
        std::fs::create_dir_all(&saves).expect("saves");
        std::fs::write(
            saves.join(crate::pengvin_menu::config::INI),
            "output_res_preset = 0\nupscaler_backend = 3\nupscaler_quality = 4\n",
        )
        .expect("ini");
        let file = dir.path().join("config.toml");
        let text = format!("[paths]\nsaves = {:?}\n\n[display]\noutput = \"2560x1440\"\n", saves.display().to_string());
        std::fs::write(&file, text).expect("config.toml");
        let display = resolve(Some(&file), None, &[]).expect("resolves").settings.display;
        assert_eq!(display.output, Some(Output::Size(2560, 1440)));
        assert_eq!(display.upscaler, Upscaler::Title);
    }

    #[test]
    fn dev_marks_defaults_off_and_parses_via_set_flag() {
        let defaults = Settings::default();
        assert!(!defaults.dev.marks);
        assert!(!gpu_settings(&defaults).marks);

        let flag = Flag::set("dev.marks=true").expect("dev.marks flag parses");
        let mut settings = Settings::default();
        let mut origins = Origins::default();
        settings.apply(&flag.layer, "", &Source::Flag(flag.name), &mut origins);
        assert!(settings.dev.marks);

        let child: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(child.dev.marks);
        assert!(gpu_settings(&child).marks);
    }
}
