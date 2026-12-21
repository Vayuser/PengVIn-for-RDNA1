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
use pengvin_gpu::settings::{Card, CardDetail, DiscardPoison, DiscardZero, FrameLatency, FrameStart};
use pengvin_gpu::topology::Affinity;
use pengvin_gpu::vk::hdr_settings::{PeakNits, WhiteNits};
use pengvin_gpu::vk::host::Portable;
use pengvin_hle::modules::title_set::TitleSet;
use pengvin_hle::settings::{Fly, FsrSharpness, KeyScript, Sensitivity, SkipBink};
use pengvin_loader::frame_rate::Interval;
use pengvin_loader::graphics_settings::Graphics;
use pengvin_loader::resolution::{Fsr4, Fsr4Preset, Output, RenderScale, Upscaler};
use pengvin_loader::route::{Aim, Clock, Route, SPIN_TURN_MS, SpinStick, Wheel};
use pengvin_win32::settings::{Monitor, WindowSystem};
use rico::pad::layout::Button;
use rico::settings::{KeyBinds, Rico, Style};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::run::failure::Failure;

pub(crate) mod aside;
pub(crate) mod experiments;
pub(crate) mod layout;
pub(crate) mod retired;
pub(crate) mod transfer;

pub use experiments::{Decided, Experiments, Launch, Switch, slot2_demand};

pengvin_core::section! {
    pub struct Settings / SettingsLayer as "General" {
        #[title = "Title folder"]
        #[help = "Requires game_scarlett_master.exe and shaders.rpf."]
        pub game: Option<Place> = None,
    }
    sections {
        pub paths: Paths,
        pub title: Title,
        pub graphics: Graphics,
        pub display: Display,
        pub audio: Audio,
        pub input: Input,
        pub discord: Discord,
        pub driver: Driver,
        pub run: Run,
        pub profiling: Profiling,
        pub experiments: Experiments,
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
        #[help = "Compiled shaders. Rebuilt if deleted."]
        pub cache: Place = Place::new(paths::cache_home()),
        #[title = "Run logs"]
        #[help = "One log per launch."]
        pub logs: Place = Place::new(paths::state_home().join("runs")),
        #[title = "Components"]
        #[help = "Patched RADV and AMD FSR files."]
        pub deps: Place = Place::new(paths::data_home().join("deps")),
        #[title = "Custom FSR 4 DLL"]
        #[help = "Optional user-supplied amd_fidelityfx_upscaler_vk.dll to serve FSR 4 instead of the pinned stock upscaler; stock frame generation and license stay verified in deps/fsr4."]
        pub custom_fsr4_dll: Option<Place> = None,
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

    pub fn apex_package(&self) -> PathBuf {
        self.deps.join("apex-nr/V.B20")
    }

    pub fn apex_nr(&self) -> PathBuf {
        self.apex_package().join(dlssg::apex::PROVIDER)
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

    pub fn ray_regeneration(&self) -> PathBuf {
        self.deps.join("rr")
    }

    pub fn fsr4(&self) -> PathBuf {
        self.deps.join("fsr4")
    }

    pub fn fsr4_upscaler(&self) -> PathBuf {
        self.custom_fsr4_dll
            .as_deref()
            .map_or_else(|| self.fsr4().join(pengvin_hle::modules::fidelityfx::DLL), Path::to_path_buf)
    }

    pub fn custom_fsr4_error(&self) -> Option<String> {
        let custom = self.custom_fsr4_dll.as_deref()?;
        if !custom.is_file() {
            return Some(format!("paths.custom_fsr4_dll: {} is not a file", custom.display()));
        }
        std::fs::File::open(custom)
            .err()
            .map(|error| format!("paths.custom_fsr4_dll: cannot read {}: {error}", custom.display()))
    }
}

pengvin_core::section! {
    pub struct Title / TitleLayer {
        #[help = "The Xbox the title runs as: its memory, and its graphics when no preset is chosen. Series S suits GPUs short on VRAM."]
        pub console: Console = Console::SeriesX,
        #[title = "Skip videos"]
        pub skip_bink: SkipBink = SkipBink::Intro,
        #[title = "All add-ons"]
        #[help = "Every add-on reads as owned. Off, none does."]
        pub add_ons: bool = true,
        #[title = "Splash screen"]
        #[help = "PengVIn's startup screen."]
        pub splash: bool = true,
        #[title = "PengVIn page in pause menu"]
        #[help = "Adds a PengVIn page to the pause menu, to change display settings while you play."]
        pub menu: bool = true,
        #[title = "CPU affinity"]
        #[help = "Split keeps title threads on separate cores. All cores lets Linux decide."]
        pub affinity: Affinity = Affinity::Split,
        #[help = "First person as the fourth step of the View button's camera, and an entry of the camera menu."]
        pub first_person: bool = true,
        #[title = "Achievement pop-ups"]
        #[help = "A pop-up and chime on each unlock, which is saved either way."]
        pub achievement_popups: bool = true,
        #[title = "Mods folder"]
        #[help = "Loads native Linux mods from this folder."]
        pub mods: Option<Place> = Some(Place::new(paths::mods())),
    }
}

pengvin_core::choices!(DiscordIcon {
    DiscordIcon::Pengvin => "PengVIn",
    DiscordIcon::Discord => "Discord default",
    DiscordIcon::Custom => "Custom",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscordIcon {
    Pengvin,
    Discord,
    Custom,
}

pengvin_core::section! {
    pub struct Discord / DiscordLayer {
        #[title = "Show in Discord"]
        #[help = "Shows the title on your Discord profile while you play. Needs only the Discord app running."]
        pub status: bool = false,
        #[title = "Show missions"]
        #[help = "The story mission you are in, by name."]
        pub mission: bool = true,
        #[title = "Show location"]
        #[help = "Where you are and how you move, e.g. Driving in Key Lento."]
        pub location: bool = true,
        #[title = "Show time played"]
        #[help = "How long this session has run."]
        pub elapsed: bool = true,
        #[title = "Icon"]
        #[help = "Image shown on your Discord profile."]
        pub icon: DiscordIcon = DiscordIcon::Pengvin,
        #[title = "Custom icon link"]
        #[help = "Direct link to the main image (https://...)."]
        pub custom_icon: Option<String> = None,
        #[title = "Custom small icon link"]
        #[help = "Optional direct link to the small corner badge (https://...)."]
        pub custom_small_icon: Option<String> = None,
    }
}

pengvin_core::section! {
    pub struct Display / DisplayLayer {
        #[title = "Output resolution"]
        #[help = "Default matches the monitor."]
        pub output: Option<Output> = None,
        pub fullscreen: bool = false,
        #[help = "Display name, e.g. DP-1."]
        pub monitor: Option<Monitor> = None,
        #[title = "Window system"]
        #[help = "Auto uses Wayland, but X11 under gamescope, where only X11 windows get HDR. Restart required."]
        pub window_system: WindowSystem = WindowSystem::Auto,
        #[title = "VSync"]
        #[help = "Stops tearing. Adds some input lag."]
        pub vsync: bool = false,
        #[title = "Refresh-slot pacing"]
        #[help = "Spaces generated frames across display refreshes."]
        pub refresh_slots: bool = false,
        #[title = "Frame rate limit"]
        #[help = "Caps FPS. Lower saves power and heat."]
        pub frame_interval: Interval = Interval::Ms(10.0),
        #[title = "Low latency"]
        #[help = "GPU Wait can reduce input lag at the cost of frame rate."]
        pub frame_start: FrameStart = FrameStart::default(),
        #[title = "Frame latency"]
        #[help = "2 can raise the frame rate at one frame more input latency."]
        pub frame_latency: FrameLatency = FrameLatency::default(),
        #[title = "Render scale"]
        #[help = "Overrides quality for built-in TAAU (0.5 to 1.0)."]
        pub render_scale: Option<RenderScale> = None,
        #[title = "Upscaler"]
        #[help = "Renders lower, then upscales. FSR 4 needs RDNA 2+. DLSS and XeSS install in Setup."]
        pub upscaler: Upscaler = Upscaler::Title,
        #[title = "Upscaler quality"]
        #[help = "Lower is faster but blurrier."]
        pub upscaler_quality: Fsr4Preset = Fsr4Preset::Quality,
        #[title = "FSR 4 model"]
        #[help = "Auto runs AMD's choice for the card. INT8 and Lite cost less on cards without FP8."]
        pub fsr4_model: pengvin_hle::modules::fidelityfx::models::Fsr4Model = pengvin_hle::modules::fidelityfx::models::Fsr4Model::Auto,
        #[title = "FSR sharpness"]
        #[help = "Higher is crisper. Too high adds halos."]
        pub fsr_sharpness: FsrSharpness = FsrSharpness::default(),
        #[title = "Frame generation"]
        #[help = "Smoother motion, slightly more latency. Lite is cheaper than Full. Needs an upscaler."]
        pub frame_generation: FrameGeneration = FrameGeneration::Off,
        #[title = "Pause below 30 base FPS"]
        #[help = "Resumes above 40 base FPS."]
        pub frame_generation_guard: bool = false,
        #[title = "Paced FSR 2×"]
        #[help = "Smoother frame timing at 2×."]
        pub fsr_paced: bool = false,
        #[title = "Generated frame lean"]
        #[help = "FSR 3x and up: higher shows less ghosting but looks a little less smooth."]
        pub mfg_lean: MfgLean = MfgLean(2),
        #[title = "Generated frame decisiveness"]
        #[help = "FSR 3x and up: higher shows fewer doubled edges on moving objects."]
        pub mfg_decisive: MfgDecisive = MfgDecisive(1),
        #[title = "DLSS preset"]
        #[help = "M/L: sharpest, slowest. K: balanced. J: less ghosting, more flicker. E/F: fastest, softest."]
        pub dlss_preset: dlss::Preset = dlss::Preset::M,
        #[title = "AMD Ray Regeneration"]
        #[help = "Reduces noise in reflections, indirect light and distant shadows on Radeon RX 9000 cards."]
        pub ray_regeneration: bool = false,
        #[title = "Ray Reconstruction"]
        pub ray_reconstruction: dlss::Reconstruction = dlss::Reconstruction::Off,
        #[title = "Frames per rendered frame"]
        pub frame_generation_frames: dlssg::Shown = dlssg::Shown::default(),
        #[help = "Also controls the screen colour gradient."]
        pub vignette: bool = true,
        #[title = "Show advanced"]
        #[help = "Shows all graphics settings, grouped by category."]
        pub advanced_graphics: bool = false,
        #[title = "Depth of field"]
        #[help = "Restart required."]
        pub depth_of_field: bool = true,
        #[title = "Heat haze"]
        #[help = "Controls the atmospheric distortion caused by hot air."]
        pub heat_haze: bool = true,
        #[title = "Colour filter"]
        #[help = "Removes the warm yellow-green tint in SDR."]
        pub colour_filter: bool = false,
        #[title = "Fast shaders"]
        #[help = "Use native re-written shaders."]
        pub fast_shaders: bool = false,
        #[title = "MangoHud"]
        #[help = "Linux's own performance overlay. Needs MangoHud installed."]
        pub hud: bool = false,
        #[title = "MangoHud config"]
        #[help = "Optional MangoHud config file."]
        pub hud_config: Option<Place> = None,
        #[title = "Performance overlay"]
        #[help = "More detail at each step. F3 cycles."]
        pub perf_hud: Level = Level::Off,
        #[title = "Performance overlay corner"]
        #[help = "Where the overlay sits."]
        pub perf_hud_corner: Corner = Corner::TopLeft,
        #[title = "Performance overlay opacity"]
        pub perf_hud_alpha: Option<f32> = None,
        #[title = "Performance overlay background opacity"]
        #[help = "0 to 1. The figures stay as opaque as the overlay."]
        pub perf_hud_background: f32 = 1.0,
        #[title = "Performance overlay size"]
        #[help = "Not applied with frame generation."]
        pub perf_hud_scale: f32 = 1.0,
        #[help = "Lower resolutions use less video memory as textures stream in."]
        pub texture_detail: TextureDetail = TextureDetail::Full,
        #[title = "Load ray tracing"]
        #[help = "Turn off to save memory and keep ray tracing disabled for the whole session."]
        pub load_ray_tracing: bool = true,
        #[title = "Ray tracing"]
        #[help = "Custom lets you choose which effects use ray tracing."]
        pub ray_tracing: RayTracing = RayTracing::On,
        #[title = "Ray-traced reflections"]
        #[help = "With Ray tracing on Custom: reflections in glass, water and shiny surfaces."]
        pub ray_traced_reflections: bool = true,
        #[title = "Ray-traced lighting"]
        #[help = "With Ray tracing on Custom: global illumination, light bouncing off nearby surfaces."]
        pub ray_traced_lighting: bool = true,
        #[title = "Radiance cache"]
        #[help = "Reuse nearby lighting samples within each frame."]
        pub radiance_cache: bool = false,
        #[title = "Ray-traced shadows"]
        #[help = "With Ray tracing on Custom: the sun's and lights' ray-traced shadows, where the title casts them."]
        pub ray_traced_shadows: bool = true,
        #[title = "Small objects"]
        #[help = "Leaves out small objects: Fewer and Fewest skip ones under two and four times the title's own size."]
        pub small_objects: SmallObjects = SmallObjects::Default,
        #[title = "Tree detail distance"]
        #[help = "Higher values keep distant trees detailed for longer."]
        pub tree_lod_distance: TreeDistance = TreeDistance::default(),
        #[title = "HDR"]
        #[help = "Needs an HDR display. Restart required."]
        pub hdr: bool = false,
        #[title = "Peak brightness"]
        #[help = "100 to 10,000 nits. Unset, the display's own (1,000 when the desktop does not say)."]
        pub hdr_peak: Option<PeakNits> = None,
        #[title = "Menu and HUD brightness"]
        #[help = "In nits, over HDR. Defaults to the desktop's SDR white, else 203."]
        pub hdr_ui_white: Option<WhiteNits> = None,
        #[title = "Aspect ratio"]
        #[help = "Which output resolutions are listed."]
        pub aspect_ratio: AspectRatio = AspectRatio::Auto,
        #[title = "Gamma"]
        #[help = "Midtone brightness. 15 is the middle."]
        pub gamma: Option<Gamma> = None,
        #[title = "Field of view, third person on foot"]
        #[help = "Horizontal degrees at 16:9."]
        pub fov_third_person_foot: Option<Fov> = None,
        #[title = "Field of view, third person in vehicles"]
        #[help = "Horizontal degrees at 16:9."]
        pub fov_third_person_vehicle: Option<Fov> = None,
        #[title = "Field of view, first person on foot"]
        #[help = "Horizontal degrees at 16:9."]
        pub fov_first_person_foot: Option<Fov> = None,
        #[title = "Field of view, first person in vehicles"]
        #[help = "Horizontal degrees at 16:9."]
        pub fov_first_person_vehicle: Option<Fov> = None,
        #[title = "HUD and minimap size"]
        #[help = "Resizes the HUD and minimap."]
        pub hud_scale: HudScale = HudScale::default(),
        #[title = "Minimap zoom"]
        #[help = "Lower values show more of the map. The default is 5."]
        pub minimap_zoom: MinimapZoom = MinimapZoom::default(),
        #[title = "Anti-aliasing"]
        #[help = "Unset, the title's own."]
        pub anti_aliasing: Option<AntiAliasing> = None,
    }
}

/// A number setting that takes only the values listed, each with its label.
macro_rules! picked {
    ($(#[$meta:meta])* $name:ident [$($value:literal => $label:literal),+ $(,)?]) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
        #[serde(transparent)]
        pub struct $name(pub u32);

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = <u32 as serde::Deserialize>::deserialize(deserializer)?;
                if [$($value),+].contains(&value) {
                    Ok(Self(value))
                } else {
                    Err(serde::de::Error::custom(format!("{value} is not one of {:?}", [$($value),+])))
                }
            }
        }

        pengvin_core::choices!($name { $($name($value) => $label),+ });
    };
}

picked!(RecordingThreads [5 => "5", 6 => "6", 7 => "7", 8 => "8"]);

// The values the shim has shader variants for.
picked!(
    /// The shim's lean: 1 blends by time alone; higher leans each frame harder to its nearer rendered frame.
    MfgLean [1 => "1 (by time)", 2 => "2", 3 => "3", 4 => "4", 6 => "6", 12 => "12 (nearest)"]
);
picked!(
    /// The shim's decisiveness: 1 as AMD's model weighs; higher sharpens its choice between the two frames.
    MfgDecisive [1 => "1 (as AMD's)", 2 => "2", 3 => "3"]
);

pengvin_core::choices!(AspectRatio {
    AspectRatio::Auto => "Match monitor",
    AspectRatio::Wide => "16:9",
    AspectRatio::Sixteen => "16:10",
    AspectRatio::Ultrawide => "21:9",
    AspectRatio::SuperUltrawide => "32:9",
    AspectRatio::Square => "4:3",
    AspectRatio::Laptop => "3:2",
});

/// `display.aspect_ratio`: the shape of the output resolutions the pause menu lists, in its rows' order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AspectRatio {
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "16:9")]
    Wide,
    #[serde(rename = "16:10")]
    Sixteen,
    #[serde(rename = "21:9")]
    Ultrawide,
    #[serde(rename = "32:9")]
    SuperUltrawide,
    #[serde(rename = "4:3")]
    Square,
    #[serde(rename = "3:2")]
    Laptop,
}

impl AspectRatio {
    pub const ALL: [Self; 7] = [Self::Auto, Self::Wide, Self::Sixteen, Self::Ultrawide, Self::SuperUltrawide, Self::Square, Self::Laptop];

    /// The pause menu's row.
    pub fn row(self) -> i32 {
        self as i32
    }
}

pengvin_core::bounded!(
    /// The title's gamma, on its own 0 to 30 scale (15 the middle).
    pub struct Gamma(u32) = 15,
    step if step <= 30,
    "a step from 0 to 30",
    slider 0.0 ..= 30.0 by 1.0
);

pengvin_core::bounded!(
    pub struct TreeDistance(i32) = 1,
    level if (1..=10).contains(&level),
    "a distance multiplier from 1 to 10",
    slider 1.0 ..= 10.0 by 1.0
);

impl Gamma {
    /// The title's own value: 0 to 30.
    pub fn title(self) -> u32 {
        self.0
    }
}

pengvin_core::bounded!(
    /// A camera's horizontal field of view at 16:9, in degrees.
    pub struct Fov(u32),
    degrees if (60..=130).contains(&degrees),
    "degrees from 60 to 130",
    slider 60.0 ..= 130.0 by 2.0
);

pengvin_core::bounded!(
    /// The HUD's size, 1.0 its own.
    pub struct HudScale(f32) = 1.0,
    scale if (0.8..=1.5).contains(&scale),
    "a scale from 0.8 to 1.5",
    slider 0.8 ..= 1.5 by 0.05
);

pengvin_core::bounded!(
    /// How far the minimap shows: 1 the nearest, 10 the farthest.
    pub struct MinimapZoom(i32) = 5,
    level if (1..=10).contains(&level),
    "a level from 1 to 10",
    slider 1.0 ..= 10.0 by 1.0
);

pengvin_core::choices!(AntiAliasing {
    AntiAliasing::Off => "Off",
    AntiAliasing::Taa => "TAA",
    AntiAliasing::Taa2 => "TAA 2",
});

/// `display.anti_aliasing`: the title's own anti-aliasing, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntiAliasing {
    Off,
    Taa,
    Taa2,
}

impl AntiAliasing {
    pub const ALL: [Self; 3] = [Self::Off, Self::Taa, Self::Taa2];
}

impl Display {
    pub fn can_regenerate(&self) -> bool {
        let enabled = match self.ray_tracing {
            RayTracing::On => true,
            RayTracing::Custom => self.ray_traced_reflections || self.ray_traced_lighting || self.ray_traced_shadows,
            RayTracing::Off => false,
        };
        self.load_ray_tracing && enabled && (self.upscaler != Upscaler::Dlss || self.ray_reconstruction.active().is_none())
    }

    pub fn conflicts(&self) -> Vec<&'static str> {
        let mut found = Vec::new();
        if !matches!(self.frame_generation, FrameGeneration::Off | FrameGeneration::Fsr) && self.fidelityfx().preset().is_none() {
            found.push("Choose FSR, DLSS or XeSS to supply depth and motion vectors.");
        }
        found
    }

    /// FidelityFX's preset when the upscaler is FSR 4 or FSR 3.1.
    pub fn fidelityfx(&self) -> Fsr4 {
        self.upscaler.fidelityfx(self.upscaler_quality)
    }

    /// Ray tracing as the performance HUD names it: off for the whole run where it is not loaded.
    pub fn ray_tracing_shown(&self) -> (&'static str, &'static str) {
        let mode = if self.load_ray_tracing { self.ray_tracing } else { RayTracing::Off };
        mode.shown([self.ray_traced_reflections, self.ray_traced_lighting, self.ray_traced_shadows])
    }

    /// Whether the launch starts with the title's global illumination off: ray tracing not loaded or off, or
    /// Custom without ray-traced lighting. The pause menu's `title_gi_off` is the same rule on the live choice.
    pub fn title_gi_off(&self) -> bool {
        !self.load_ray_tracing
            || match self.ray_tracing {
                RayTracing::Off => true,
                RayTracing::Custom => !self.ray_traced_lighting,
                RayTracing::On => false,
            }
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

    pub fn ray_tracing_parts_off(&self) -> u32 {
        parts_off(self.ray_tracing, [self.ray_traced_reflections, self.ray_traced_lighting, self.ray_traced_shadows])
    }
}

/// The `host_rt::parts` switched off: Custom leaves out the ones not picked, Off leaves out shadows; `on` is in `Part::ALL`'s order.
pub fn parts_off(mode: RayTracing, on: [bool; 3]) -> u32 {
    use pengvin_gpu::host_rt::parts::Part;
    match mode {
        RayTracing::Custom => Part::ALL.iter().zip(on).filter(|(_, on)| !on).map(|(part, _)| part.bit()).sum(),
        RayTracing::Off => Part::Shadows.bit(),
        RayTracing::On => 0,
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
        #[help = "Off leaves controllers only."]
        pub keyboard_mouse: bool = true,
        #[title = "Control layout"]
        pub style: Style = Style::Rdr2,
        #[title = "Key bindings"]
        pub key_binds: KeyBinds = KeyBinds::BuiltIn,
        #[title = "Mouse tuning file"]
        #[help = "Custom curve and dead zone. Unset uses the built-in one."]
        pub mouse_tune: Option<Place> = None,
        #[title = "Mouse sensitivity"]
        #[help = "Camera turn speed."]
        pub mouse_sensitivity: Sensitivity = Sensitivity::default(),
        #[title = "Aim sensitivity"]
        #[help = "Turn speed while aiming."]
        pub mouse_aim_sensitivity: Sensitivity = Sensitivity::default(),
        #[help = "A DualSense's triggers resist and vibrate as the title asks: off, they stay free."]
        pub adaptive_triggers: bool = true,
        #[title = "Trigger strength"]
        #[help = "Set to 0 to release the DualSense triggers."]
        pub trigger_strength: pengvin_loader::pad_effects::TriggerStrength = pengvin_loader::pad_effects::TriggerStrength::default(),
        #[title = "Rumble strength"]
        #[help = "Set to 0 to turn off rumble."]
        pub rumble_strength: pengvin_hle::settings::RumbleStrength = pengvin_hle::settings::RumbleStrength::default(),
        #[title = "USB haptics strength"]
        #[help = "How strongly a wired DualSense's haptics play."]
        pub haptics_strength: pengvin_loader::haptics::HapticsStrength = pengvin_loader::haptics::HapticsStrength::default(),
        #[title = "Light bar color"]
        #[help = "Follow the title or choose a fixed light bar color."]
        pub light_bar_color: pengvin_loader::pad_effects::LightBarColor = pengvin_loader::pad_effects::LightBarColor::default(),
        #[title = "Light bar level"]
        #[help = "Custom uses the Light Bar Brightness slider."]
        pub light_bar_level: pengvin_loader::pad_effects::LightBarLevel = pengvin_loader::pad_effects::LightBarLevel::default(),
        #[title = "Light bar brightness"]
        #[help = "Dims or turns off the DualSense and DualShock 4 light bar and player LEDs."]
        pub light_bar_brightness: pengvin_loader::pad_effects::LightBarBrightness = pengvin_loader::pad_effects::LightBarBrightness::default(),
        #[title = "Background controller input"]
        #[help = "Keep the controller active when you switch to another window."]
        pub background_gamepad: bool = false,
    }
    sections {
        pub buttons: Buttons,
    }
}

pengvin_core::section! {
    pub struct Buttons / ButtonsLayer {
        #[title = "A"]
        pub a: Button = Button::A,
        #[title = "B"]
        pub b: Button = Button::B,
        #[title = "X"]
        pub x: Button = Button::X,
        #[title = "Y"]
        pub y: Button = Button::Y,
        #[title = "LB"]
        pub lb: Button = Button::Lb,
        #[title = "RB"]
        pub rb: Button = Button::Rb,
        #[title = "LT"]
        pub lt: Button = Button::Lt,
        #[title = "RT"]
        pub rt: Button = Button::Rt,
        #[title = "LS"]
        pub ls: Button = Button::Ls,
        #[title = "RS"]
        pub rs: Button = Button::Rs,
        #[title = "View"]
        pub view: Button = Button::View,
        #[title = "Menu"]
        pub menu: Button = Button::Menu,
        #[title = "D-pad up"]
        pub up: Button = Button::Up,
        #[title = "D-pad down"]
        pub down: Button = Button::Down,
        #[title = "D-pad left"]
        pub left: Button = Button::Left,
        #[title = "D-pad right"]
        pub right: Button = Button::Right,
    }
}

impl Buttons {
    pub fn pairs(&self) -> [(Button, Button); 16] {
        [
            (Button::A, self.a),
            (Button::B, self.b),
            (Button::X, self.x),
            (Button::Y, self.y),
            (Button::Lb, self.lb),
            (Button::Rb, self.rb),
            (Button::Lt, self.lt),
            (Button::Rt, self.rt),
            (Button::Ls, self.ls),
            (Button::Rs, self.rs),
            (Button::View, self.view),
            (Button::Menu, self.menu),
            (Button::Up, self.up),
            (Button::Down, self.down),
            (Button::Left, self.left),
            (Button::Right, self.right),
        ]
    }
}

pub fn button_pair(key: &str, value: Option<&toml::Value>) -> Option<(Button, Button)> {
    let from = pengvin_core::config::text::<Button>(key.strip_prefix("input.buttons.")?).ok()?;
    let to = value?.clone().try_into::<Button>().ok()?;
    Some((from, to))
}

pub fn button_line(title: &str, to: Button, label: &str) -> String {
    match to {
        Button::Nothing => format!("{title} does nothing."),
        _ => format!("{title} works as {label}."),
    }
}

pengvin_core::section! {
    pub struct Driver / DriverLayer {
        #[title = "Vulkan driver"]
        #[help = "Auto uses patched RADV on AMD and NVIDIA's driver on NVIDIA."]
        pub vulkan: Vulkan = Vulkan::Auto,
        #[title = "Graphics card"]
        #[help = "The card to play on, as vendor:device in hex, e.g. 1002:744c."]
        pub gpu: Option<Card> = None,
    }
    maps {
        pub env: BTreeMap<EnvName, String>,
    }
}

impl Driver {
    pub fn overrides_icd(&self) -> bool {
        self.env.keys().any(|key| {
            matches!(key.as_str(), "VK_DRIVER_FILES" | "VK_ICD_FILENAMES" | "VK_ADD_DRIVER_FILES")
        })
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
    Vulkan::Host => "NVIDIA driver",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    Radv,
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
        let expected = "\"auto\", \"radv\", \"host\", or { icd = \"/path/to/icd.json\", family = \"radv\" | \"nvidia\" }";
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
        #[help = "Builds shaders before play, so the title stutters less."]
        pub precompile: Precompile = Precompile::All,
        #[title = "Shader cache size"]
        #[help = "Active shaders stay on disk even above this limit."]
        pub shader_cache: Memory = Memory::from_mib(16384),
        #[title = "Load cached shader objects at startup"]
        #[help = "Prepare previously used shader objects from stored binaries while the title starts."]
        pub warm_objects: bool = true,
        #[help = "On RDNA1, spread adjacent descriptor writes across more locks."]
        pub rdna1_spread_slots: bool = true,
        #[help = "Start with fewer spare streaming pools on RDNA1 and grow the reserve during bursts."]
        pub rdna1_adaptive_stock: bool = true,
        #[help = "On RDNA1, calculate mesh alignment and capacity in parallel across draws."]
        pub rdna1_parallel_regions: bool = true,
        #[help = "On RDNA1, test the four child boxes of a ray node without a loop."]
        pub rdna1_box_unroll: bool = true,
        #[help = "On RDNA1, sort ray hits using unsigned distance keys."]
        pub rdna1_box_keys: bool = true,
        #[help = "On RDNA1, reuse mesh draw storage while recording a command list."]
        pub rdna1_reuse_batches: bool = true,
        #[help = "On RDNA1, send only changed mesh constants after the first dispatch in a batch."]
        pub rdna1_stream_pushes: bool = true,
        #[help = "On RDNA1, store only the mesh attributes read by the pixel shader."]
        pub rdna1_compact_streams: bool = true,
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

pengvin_core::choices!(TextureDetail {
    TextureDetail::Full => "100%",
    TextureDetail::Half => "50%",
    TextureDetail::Quarter => "25%",
});

/// `display.texture_detail`: how many top levels every streamed texture goes without.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextureDetail {
    Full,
    Half,
    Quarter,
}

impl TextureDetail {
    pub const ALL: [Self; 3] = [Self::Full, Self::Half, Self::Quarter];

    /// The top levels dropped: 0, 1 or 2; also the menu's row.
    pub fn drop(self) -> u8 {
        self as u8
    }
}

pengvin_core::choices!(SmallObjects {
    SmallObjects::Default => "Default",
    SmallObjects::Fewer => "Fewer",
    SmallObjects::Fewest => "Fewest",
});

/// `display.small_objects`: how much larger than the title's own size an object must be to be drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmallObjects {
    Default,
    Fewer,
    Fewest,
}

impl SmallObjects {
    pub const ALL: [Self; 3] = [Self::Default, Self::Fewer, Self::Fewest];

    /// What the title's own small-object size is multiplied by.
    pub fn scale(self) -> f32 {
        [1.0, 2.0, 4.0][self as usize]
    }
}

pengvin_core::choices!(RayTracing {
    RayTracing::On => "On",
    RayTracing::Off => "Off",
    RayTracing::Custom => "Custom",
});

/// `display.ray_tracing`: every part; lighting and reflections over what stands near the camera, the rest of the structures
/// waiting in system memory; or the parts picked one by one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RayTracing {
    On,
    Off,
    Custom,
}

impl RayTracing {
    /// As the performance HUD shows it: the choice, and under Custom the parts that are traced
    /// (`on` is reflections, lighting, shadows).
    pub fn shown(self, on: [bool; 3]) -> (&'static str, &'static str) {
        match self {
            Self::On => ("On", ""),
            Self::Off => ("Off", ""),
            Self::Custom => (
                "Custom",
                match on {
                    [true, true, true] => "Refl \u{b7} Light \u{b7} Shadow",
                    [true, true, false] => "Refl \u{b7} Light",
                    [true, false, true] => "Refl \u{b7} Shadow",
                    [false, true, true] => "Light \u{b7} Shadow",
                    [true, false, false] => "Refl",
                    [false, true, false] => "Light",
                    [false, false, true] => "Shadow",
                    [false, false, false] => "None",
                },
            ),
        }
    }
}

/// Also reads the earlier switch, `true` or `false`, as On or Off: configs written before Custom keep working.
impl<'de> Deserialize<'de> for RayTracing {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Named {
            On,
            Off,
            Custom,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Was {
            Switch(bool),
            Named(Named),
        }
        Ok(match Was::deserialize(d)? {
            Was::Switch(true) | Was::Named(Named::On) => Self::On,
            Was::Switch(false) | Was::Named(Named::Off) => Self::Off,
            Was::Named(Named::Custom) => Self::Custom,
        })
    }
}

impl RayTracing {
    pub const ALL: [Self; 3] = [Self::On, Self::Off, Self::Custom];
}

pengvin_core::choices!(FrameGeneration {
    FrameGeneration::Off => "Off",
    FrameGeneration::Fsr => "FSR",
    FrameGeneration::Lite => "DLSS Lite",
    FrameGeneration::Full => "DLSS Full",
    FrameGeneration::Xefg => "Intel XeFG",
    FrameGeneration::ApexNr => "Apex NR",
});

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameGeneration {
    #[default]
    Off,
    Fsr,
    Lite,
    Full,
    Xefg,
    ApexNr,
}

impl FrameGeneration {
    pub const ALL: [Self; 6] = [Self::Off, Self::Fsr, Self::Lite, Self::Full, Self::Xefg, Self::ApexNr];

    pub fn dlssg(self) -> dlssg::Mode {
        match self {
            Self::Lite => dlssg::Mode::Lite,
            Self::Full => dlssg::Mode::Full,
            _ => dlssg::Mode::Off,
        }
    }
}

pengvin_core::choices!(Precompile {
    Precompile::Smart => "Start with essential shaders",
    Precompile::First => "Previously used shaders",
    Precompile::All => "All shaders",
    Precompile::Off => "Off",
});

pengvin_core::text!(Memory, WorldKeys);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Precompile {
    Smart,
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
    pub struct StoreGib(u32),
    gib if (1..=512).contains(&gib),
    "GiB from 1 to 512"
);

pengvin_core::bounded!(
    pub struct SampleHz(u32) = 2000,
    hz if hz <= 20_000,
    "samples a second of each thread, from 0 (none) to 20000"
);

pengvin_core::bounded!(
    pub struct StreamingBudget(u32),
    workers if (1..=8).contains(&workers),
    "streaming workers from 1 to 8"
);

pengvin_core::section! {
    pub struct Dev / DevLayer for diagnostics {
        #[help = "Logs GPU calls that may be stalled. Disable markers to run a benchmark."]
        pub marks: bool = false,
        #[title = "Diagnostics tab in the pause menu"]
        #[help = "The tab holds verbose logging, a diagnostics log and About."]
        pub menu_diagnostics: bool = false,
        #[title = "Pause menu verbose logging"]
        #[help = "Logs each pause menu row as it is built and changed."]
        pub menu_verbose: bool = false,
        #[help = "A file that gets a line each time one of our threads starts or ends: time, thread id, class and name."]
        pub threads_log: Option<Place> = None,
        #[help = "Ends the run after this many presented frames. Empty runs until you quit."]
        pub present_limit: Option<NonZeroU64> = None,
        #[help = "Cache decoded textures on disk up to this many GiB. Leave empty to disable."]
        pub decoded_store_gib: Option<StoreGib> = None,
        #[help = "Off: native descriptors where patched RADV maps title memory. Descriptors: indexed always."]
        pub portable: Portable = Portable::Off,
        #[help = "Turning this off can prevent half-second stalls on AMD cards but may disable FSR frame generation."]
        pub compute_lanes: bool = true,
        #[help = "Stops the title's watchdog ending the run after 30 s with no frame or a 300 s old heartbeat (the retail build only)."]
        pub hold_watchdog: bool = false,
        #[help = "Limit streaming workers during simulation to reduce stutter at the cost of slower texture loading."]
        pub streaming_budget: Option<StreamingBudget> = None,
        #[help = "Uses fast-bcpack to unpack textures with less CPU work."]
        pub fast_bcpack: bool = false,
        #[help = "Include shared memory in core dumps. Large dumps can exhaust the title's memory limit."]
        pub dump_shared: bool = false,
        #[help = "Logs where the player and the camera are and face every 2 s, to find spots for routes."]
        pub fly_where: bool = false,
        #[help = "Where needed skips redundant clears. Fill batches clears. Each range uses a separate barrier for each clear."]
        pub discard_zero: DiscardZero = DiscardZero::Need,
        #[help = "Fills selected textures with 4096 instead of zero to expose reads before writes. Requires Fill or Where needed."]
        pub discard_poison: DiscardPoison = DiscardPoison::None,
        #[help = "Logs what discard clearing zeroed, skipped and poisoned every 1024 frames, and by texture class every 4096."]
        pub discard_tally: bool = false,
        #[help = "Checks at each release that the pager's copies in card memory still hold the title's bytes. The run stops if they cannot go to card memory."]
        pub pager_drift: PagerDrift = PagerDrift::Off,
        #[help = "Values set in a copy of the title's settings.xml for this run, as name=value;name=value. The file itself is untouched."]
        pub title_set: Option<TitleSet> = None,
        #[help = "Records the title's sound to this WAV file (48 kHz, stereo, 16-bit), silences included."]
        pub audio_capture: Option<Place> = None,
        #[help = "Watches this folder for draw filters, counts and shader dump requests."]
        pub draw_probe: Option<Place> = None,
        #[help = "Records real frame generation inputs (color, depth, motion vectors, camera) to this .pvfg file for offline A/B replay."]
        pub fg_capture: Option<Place> = None,
        #[help = "Number of real frames to record into dev.fg_capture."]
        pub fg_capture_frames: u32 = 90,
        #[help = "Number of prepared frames to skip before dev.fg_capture starts recording."]
        pub fg_capture_skip: u32 = 0,
        #[help = "Wait until the benchmark route enters its measured segment before starting dev.fg_capture."]
        pub fg_capture_on_measured: bool = false,
        #[help = "Records pre-upscale HDR inputs and reference output into this .pvup file for offline A/B upscaler replay."]
        pub upscaler_capture: Option<Place> = None,
        #[help = "Number of frames to record into dev.upscaler_capture."]
        pub upscaler_capture_frames: u32 = 60,
        #[help = "Number of frames to skip before dev.upscaler_capture starts recording."]
        pub upscaler_capture_skip: u32 = 0,
        #[help = "Wait until the benchmark route enters its measured segment before starting dev.upscaler_capture."]
        pub upscaler_capture_on_measured: bool = false,
        #[help = "Keep frame generation active during benchmark present sampling (diagnostic runs)."]
        pub benchmark_allow_fg: bool = false,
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

pub(crate) mod measurement;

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
    settings.graphics.validate()?;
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

fn layer_of(text: &str) -> Result<SettingsLayer, String> {
    toml::from_str(text).or_else(|error: toml::de::Error| {
        let Ok(mut table) = toml::from_str::<toml::Table>(text) else {
            return Err(error.to_string());
        };
        let folded = retired::fold_config(&mut table);
        if !folded.any {
            return Err(error.to_string());
        }
        folded.warn();
        toml::Value::Table(table).try_into().map_err(|error: toml::de::Error| error.to_string())
    })
}

fn table_at<'a>(
    mut table: &'a mut dyn toml_edit::TableLike,
    tables: &[&str],
    create: bool,
) -> Result<Option<&'a mut dyn toml_edit::TableLike>, String> {
    for name in tables {
        if !table.contains_key(name) {
            if !create {
                return Ok(None);
            }
            table.insert(name, implicit());
            if !table.contains_key(name) {
                table.insert(name, toml_edit::Item::Value(toml_edit::Value::InlineTable(Default::default())));
            }
        }
        table = table
            .get_mut(name)
            .and_then(toml_edit::Item::as_table_like_mut)
            .ok_or_else(|| format!("{name} is not a table"))?;
    }
    Ok(Some(table))
}

fn set_in(document: &mut toml_edit::DocumentMut, profile: Option<&str>, key: &str, value: Option<&toml::Value>) -> Result<(), String> {
    let path: Vec<&str> = profile.into_iter().flat_map(|name| ["profile", name]).chain(key.split('.')).collect();
    let (leaf, tables) = path.split_last().ok_or("an empty key")?;
    let Some(table) = table_at(document.as_table_mut(), tables, value.is_some())? else {
        return Ok(());
    };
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
    retired::fold_document(&mut document);
    for (key, value) in changes {
        let redundant = profile.is_none()
            && matches!(*key, "display.vignette" | "display.depth_of_field" | "display.heat_haze")
            && value.and_then(toml::Value::as_bool) == Some(true);
        set_in(&mut document, profile, key, if redundant { None } else { *value })?;
    }
    let needs_inputs = |value: Option<&toml::Value>| value.and_then(|value| value.clone().try_into::<FrameGeneration>().ok()) != Some(FrameGeneration::Fsr);
    if changes.iter().any(|(key, value)| *key == "display.upscaler" || (*key == "display.frame_generation" && needs_inputs(*value))) {
        let layers = layer_of(&document.to_string())?;
        let mut display = Display::default();
        let mut origins = Origins::default();
        display.apply(&layers.display, "display", &Source::File, &mut origins);
        if let Some(layer) = profile.and_then(|name| layers.profile.get(name)) {
            display.apply(&layer.display, "display", &Source::File, &mut origins);
        }
        if display.fidelityfx().preset().is_none() && display.frame_generation != FrameGeneration::Off {
            set_in(&mut document, profile, "display.frame_generation", Some(&"off".into()))?;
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
        retired::fold_document(&mut document);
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

/// Retired pre-native-loader mod preferences read from the raw config file/profile for
/// one-time migration into `.pengvin/state.toml` and Villain Wear's data folder.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LegacyModPrefs {
    pub villain_wear: Option<bool>,
    pub cheat_menu: Option<bool>,
    pub villain_wear_dir: Option<PathBuf>,
    pub config_found: bool,
}

impl LegacyModPrefs {
    pub fn has_any(&self) -> bool {
        self.villain_wear.is_some()
            || self.cheat_menu.is_some()
            || self.villain_wear_dir.is_some()
    }
}

/// Reads retired mod keys (`title.villain_wear`, `title.villain_wear_dir`, `title.mod_menu`,
/// `dev.mod_menu`) from `file` (and `profile` when active) before they are folded away.
pub fn legacy_mod_prefs(file: &Path, profile: Option<&str>) -> LegacyModPrefs {
    let Ok(raw) = std::fs::read_to_string(file) else {
        return LegacyModPrefs::default();
    };
    let mut prefs = LegacyModPrefs {
        config_found: true,
        ..LegacyModPrefs::default()
    };
    let Ok(table) = toml::from_str::<toml::Table>(&raw) else {
        return prefs;
    };
    apply_legacy_mod_table(&table, &mut prefs);
    if let Some(name) = profile
        && let Some(prof) = table
            .get("profile")
            .and_then(toml::Value::as_table)
            .and_then(|profiles| profiles.get(name))
            .and_then(toml::Value::as_table)
    {
        apply_legacy_mod_table(prof, &mut prefs);
    }
    prefs
}

fn expand_legacy_path(raw: &str) -> PathBuf {
    if raw == "~" {
        paths::home()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        paths::home().join(rest)
    } else {
        PathBuf::from(raw)
    }
}

fn apply_legacy_mod_table(table: &toml::Table, out: &mut LegacyModPrefs) {
    if let Some(dev) = table.get("dev").and_then(toml::Value::as_table)
        && let Some(val) = dev.get("mod_menu")
    {
        match val {
            toml::Value::Boolean(b) => out.cheat_menu = Some(*b),
            toml::Value::String(s) if !s.trim().is_empty() => out.cheat_menu = Some(true),
            _ => {}
        }
    }
    if let Some(title) = table.get("title").and_then(toml::Value::as_table) {
        if let Some(val) = title.get("mod_menu") {
            match val {
                toml::Value::Boolean(b) => out.cheat_menu = Some(*b),
                toml::Value::String(s) if !s.trim().is_empty() => out.cheat_menu = Some(true),
                _ => {}
            }
        }
        if let Some(val) = title.get("villain_wear") {
            match val {
                toml::Value::Boolean(b) => out.villain_wear = Some(*b),
                toml::Value::String(s) if !s.trim().is_empty() => {
                    out.villain_wear = Some(true);
                    out.villain_wear_dir = Some(expand_legacy_path(s.trim()));
                }
                _ => {}
            }
        }
        if let Some(val) = title.get("villain_wear_dir").and_then(toml::Value::as_str)
            && !val.trim().is_empty()
        {
            out.villain_wear_dir = Some(expand_legacy_path(val.trim()));
            if out.villain_wear.is_none() {
                out.villain_wear = Some(true);
            }
        }
    }
}

pub fn saves_folder(picked: &Path) -> Option<PathBuf> {
    let title = |dir: &Path| {
        dir.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.len() == 8 && name.bytes().all(|b| b.is_ascii_hexdigit()))
            && (dir.join("saves").is_dir() || dir.join("storage").is_dir())
    };
    if std::fs::read_dir(picked).into_iter().flatten().flatten().any(|entry| title(&entry.path())) {
        return None;
    }
    picked.ancestors().take(5).find(|dir| title(dir)).and_then(Path::parent).map(Path::to_owned)
}

/// Where a profile made with its own saves keeps them, apart from every other profile's.
pub fn profile_saves(name: &str) -> PathBuf {
    paths::data_home().join("profiles").join(name).join("saves")
}

/// Adds profile `name` to `file`. With `saves`, a profile that is new gets them as its `paths.saves`, so its saves
/// (and the in-game settings kept beside them) are its own; a profile already there keeps what it has.
pub fn add_profile(file: &Path, name: &str, saves: Option<&Path>) -> Result<(), Failure> {
    if !valid_profile(name) || name == "default" {
        return Err(Failure::Config(format!(
            "{name}: a profile name is lowercase letters, digits, '.', '-' or '_'"
        )));
    }
    rewrite(file, |text| with_profile(text, name, saves))
}

fn with_profile(text: &str, name: &str, saves: Option<&Path>) -> Result<String, String> {
    let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    let profiles = document
        .entry("profile")
        .or_insert_with(implicit)
        .as_table_mut()
        .ok_or("profile is not a table")?;
    if profiles.contains_key(name) {
        return Ok(document.to_string());
    }
    profiles.insert(name, toml_edit::Item::Table(toml_edit::Table::new()));
    match saves {
        Some(saves) => edited(&document.to_string(), Some(name), &[("paths.saves", Some(&toml::Value::String(saves.display().to_string())))]),
        None => Ok(document.to_string()),
    }
}

impl Flag {
    /// One run with no mods, built-in ones included: no `title.mods`, over the file and any profile.
    pub fn without_mods() -> Self {
        let mut layer = SettingsLayer::default();
        layer.title.mods = Some(None);
        Self { name: "Play without mods".to_owned(), layer }
    }

    pub fn set(pair: &str) -> Result<Self, Failure> {
        let (key, raw) = pair.split_once('=').ok_or_else(|| {
            Failure::Config(format!("--set {pair}: expected KEY=VALUE, like display.output=1920x1080"))
        })?;
        let mut layer = SettingsLayer::default();
        let failed = |why: String| Failure::Config(format!("--set {pair}: {why}"));
        let key = key.trim();
        let mut part = toml::Table::new();
        retired::Part::set(&mut part, key, pengvin_core::config::value::<toml::Value>(raw.trim()).map_err(failed)?);
        let folded = retired::fold(&mut part, None);
        if folded.any {
            folded.warn();
            for (key, value) in &folded.set {
                Settings::set(&mut layer, key, &value.to_string()).map_err(failed)?;
            }
        } else {
            Settings::set(&mut layer, key, raw).map_err(failed)?;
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
    resolve_at(path, file.is_none(), profile, flags)
}

/// [`resolve`] for the file a run read: a run without one has not written it yet, so missing reads as empty.
pub fn resolve_run(file: &Path, profile: Option<&str>) -> Result<Resolved, Failure> {
    resolve_at(file.to_path_buf(), true, profile, &[])
}

fn resolve_at(path: PathBuf, may_be_missing: bool, profile: Option<&str>, flags: &[Flag]) -> Result<Resolved, Failure> {
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && may_be_missing => None,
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
    if matches!(origins.of("graphics.preset"), Source::Default) {
        settings.graphics.preset = console_preset(settings.title.console);
    }
    settings.apply_gpu_defaults(&origins, settings.driver.gpu);
    // "monitor" is the monitor's size, which an unset output already is.
    if settings.display.output == Some(pengvin_loader::resolution::Output::Monitor) {
        settings.display.output = None;
    }
    settings.graphics.validate().map_err(Failure::Config)?;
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

/// What each setting would be with nothing in `resolved`'s open layer: the base file under a profile, else the
/// defaults. Graphics settings follow the preset the open layer picks, so their fallback is
/// [`crate::graphics_ui::Row::inherited`], not this.
pub fn fallback(resolved: &Resolved) -> Result<Vec<Entry>, Failure> {
    if resolved.profile.is_some() {
        let mut top = resolve(Some(&resolved.file), None, &[])?;
        top.settings.apply_gpu_defaults(&top.origins, resolved.settings.driver.gpu);
        return Ok(top.entries());
    }
    let mut settings = Settings::default();
    let origins = Origins::default();
    settings.graphics.preset = console_preset(settings.title.console);
    settings.apply_gpu_defaults(&origins, resolved.settings.driver.gpu);
    if settings.display.output == Some(pengvin_loader::resolution::Output::Monitor) {
        settings.display.output = None;
    }
    let mut out = Vec::new();
    settings.entries("", &origins, &mut out);
    Ok(out)
}

/// The graphics preset with none set: the one the title picks for `console`.
pub fn console_preset(console: Console) -> pengvin_loader::graphics_settings::Preset {
    use pengvin_loader::graphics_settings::Preset;
    if console == Console::SeriesS { Preset::SeriesS } else { Preset::SeriesX }
}

impl Settings {
    pub(crate) fn apply_gpu_defaults(&mut self, origins: &Origins, card: Option<Card>) {
        use crate::run::driver::AMD;
        use pengvin_gpu::vk::host::MenuFacts;
        let selected = Card::for_defaults(card);
        let card = card.or_else(|| {
            let gpu = selected?;
            Some(Card { vendor: gpu.vendor, device: gpu.device_id()? })
        });
        if matches!(origins.of("display.frame_start"), Source::Default) {
            let gpu_timed = card.is_some_and(|card| {
                card.vendor == AMD && matches!(card.device, 0x73ef | 0x73ff)
                    || MenuFacts::discrete_rdna3(card.vendor, card.device)
                    || card.vendor == AMD && card.device == 0x1586 && selected.is_some_and(|gpu| {
                        matches!(gpu.revision.as_str(), "0xc1" | "0xc3" | "0xc6" | "0xd1")
                    })
            });
            self.display.frame_start = if gpu_timed { FrameStart::GpuTimed } else { FrameStart::default() };
        }
        if matches!(origins.of("dev.compute_lanes"), Source::Default) {
            let rdna2 = card.is_some_and(|card| card.vendor == AMD && MenuFacts::discrete_rdna2(card.device));
            self.dev.compute_lanes = !rdna2 || self.display.frame_generation == FrameGeneration::Fsr;
        }
        if matches!(origins.of("experiments.kept_mb"), Source::Default) {
            self.experiments.kept_mb = if card == Some(Card { vendor: AMD, device: 0x744c })
                && selected.is_some_and(|gpu| gpu.memory >= 19 << 30)
            {
                pengvin_gpu::settings::KeptMb::new(512).unwrap()
            } else {
                pengvin_gpu::settings::KeptMb::default()
            };
        }
    }
}

static INSTALLED: Installed<Settings> = Installed::new();
static DECIDED: Installed<Decided> = Installed::new();

pub fn decided() -> &'static Decided {
    DECIDED.get()
}

pub fn get() -> &'static Settings {
    INSTALLED.get()
}

pub(crate) fn selected_gpu() -> Option<Card> {
    INSTALLED.try_get().and_then(|settings| settings.driver.gpu)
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
    let amd_fg = s.display.frame_generation == FrameGeneration::Fsr
        || (s.live_upscaling() && s.paths.fsr4().join(pengvin_hle::modules::fidelityfx::FRAMEGEN_DLL).is_file());
    let ngx_fg = s.prepare_dlssg() || s.prepare_apex();
    let loader = pengvin_loader::settings::Settings {
        output: s.display.output,
        render_scale: s.display.own_scale(),
        fsr4: s.display.fidelityfx(),
        frame_interval: s.display.frame_interval,
        hold_watchdog: s.dev.hold_watchdog,
        frame_generation: amd_fg || ngx_fg || s.amd_ray_regeneration()
            || (s.display.ray_reconstruction != dlss::Reconstruction::Off && s.display.upscaler == Upscaler::Dlss)
            || (s.live_upscaling() && s.paths.dlss().join(dlss::ENGINE).is_file()),
        separate_ui: amd_fg || ngx_fg || s.prepare_xefg(),
        first_person: s.title.first_person,
        // A folder with nothing to load keeps the plain run's loader.
        asi: s.title.mods.clone().filter(|root| crate::mods_folder::has_enabled_mods(Some(root))),
        discord: s.discord.status.then(|| pengvin_loader::presence::Show {
            mission: s.discord.mission,
            location: s.discord.location,
            elapsed: s.discord.elapsed,
            icon: match s.discord.icon {
                DiscordIcon::Pengvin => pengvin_loader::presence::Icon::Pengvin,
                DiscordIcon::Discord => pengvin_loader::presence::Icon::Discord,
                DiscordIcon::Custom => pengvin_loader::presence::Icon::Custom {
                    large: s.discord.custom_icon.clone(),
                    small: s.discord.custom_small_icon.clone(),
                },
            },
        }),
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
    pub fn amd_ray_regeneration(&self) -> bool {
        if !self.display.ray_regeneration || !self.display.can_regenerate() {
            return false;
        }
        let gpus = crate::run::driver::gpus();
        crate::run::driver::Driver::choose(self, &gpus).supports_ray_regeneration(&gpus)
    }

    pub fn dlss_files(&self) -> dlss::Files {
        dlss::Files::new(&self.paths.dlss(), self.display.dlss_preset, self.display.ray_reconstruction)
    }

    pub fn live_upscaling(&self) -> bool {
        self.title.menu && self.display.fidelityfx().preset().is_some()
    }

    pub fn verified_xess(&self) -> bool {
        crate::setup::Step::Xess.installed(self)
    }

    fn prepare_apex(&self) -> bool {
        self.display.frame_generation == FrameGeneration::ApexNr || (self.live_upscaling() && crate::setup::Step::ApexNr.installed(self))
    }

    fn prepare_xefg(&self) -> bool {
        self.display.frame_generation == FrameGeneration::Xefg || (self.live_upscaling() && crate::setup::Step::Xefg.installed(self))
    }

    pub fn prepare_dlssg(&self) -> bool {
        if self.display.frame_generation.dlssg() != dlssg::Mode::Off {
            return true;
        }
        self.live_upscaling() && crate::setup::Step::Dlssg.installed(self)
    }
}

fn gpu_settings(s: &Settings, decided: &Decided) -> pengvin_gpu::settings::Settings {
    pengvin_gpu::settings::Settings {
        cache: s.paths.cache.clone(),
        shader_cache_bytes: s.run.shader_cache.mib().saturating_mul(1 << 20),
        splash: s.title.splash,
        vsync: s.display.vsync,
        refresh_slots: s.display.refresh_slots,
        fsr_frames: (s.display.frame_generation == FrameGeneration::Fsr
            && (s.display.frame_generation_frames.get() >= 3 || s.display.fsr_paced))
            .then_some(s.display.frame_generation_frames),
        fsr_paced: s.display.fsr_paced,
        frame_generation_guard: s.display.frame_generation_guard,
        hdr: pengvin_gpu::settings::Hdr {
            on: s.display.hdr,
            peak: s.display.hdr_peak,
            ui_white: s.display.hdr_ui_white,
        },
        present_limit: s.dev.present_limit,
        kept_mb: s.experiments.kept_mb,
        linear_readback: decided.linear_readback.is_on(),
        portable: s.dev.portable,
        compute_lanes: s.dev.compute_lanes,
        affinity: s.title.affinity,
        world_draws: s.dev.keys.world.as_ref().map(|world| world.draws),
        card_detail: s.profiling.gpu,
        deep: pengvin_gpu::settings::Deep { bare_every: s.profiling.bare_every, every: s.profiling.deep_every, slow_ms: s.profiling.deep_slow_ms },
        ray_tracing: s.display.ray_tracing != RayTracing::Off,
        ray_tracing_parts_off: s.display.ray_tracing_parts_off(),
        radiance_cache: s.display.radiance_cache,
        load_ray_tracing: s.display.load_ray_tracing,
        dlss: if s.display.upscaler == Upscaler::Dlss
            || (s.live_upscaling() && [dlss::ENGINE, dlss::LEGACY].iter().any(|name| s.paths.dlss().join(name).is_file()))
        {
            Dlss::M
        } else {
            Dlss::Off
        },
        apex_nr: s.prepare_apex().then(|| dlssg::Asked {
            folder: s.paths.apex_nr(),
            mode: if s.display.frame_generation == FrameGeneration::ApexNr { dlssg::Mode::Apex } else { dlssg::Mode::Off },
            shown: s.display.frame_generation_frames,
        }),
        xefg: s.prepare_xefg().then(|| dlssg::xefg::Asked {
            folder: s.paths.xefg(),
            enabled: s.display.frame_generation == FrameGeneration::Xefg,
            shown: s.display.frame_generation_frames,
        }),
        fg_capture: s.dev.fg_capture.clone().map(|path| pengvin_gpu::settings::FgCapture {
            path,
            frames: s.dev.fg_capture_frames,
            skip: s.dev.fg_capture_skip,
            on_measured: s.dev.fg_capture_on_measured,
        }),
        upscaler_capture: s.dev.upscaler_capture.clone().map(|path| pengvin_gpu::settings::UpscalerCapture {
            path,
            frames: s.dev.upscaler_capture_frames,
            skip: s.dev.upscaler_capture_skip,
            on_measured: s.dev.upscaler_capture_on_measured,
        }),
        benchmark_allow_fg: s.dev.benchmark_allow_fg,
        dlssg: s.prepare_dlssg().then(|| dlssg::Asked {
            mode: s.display.frame_generation.dlssg(),
            shown: s.display.frame_generation_frames,
            folder: s.paths.dlssg(),
        }),
        frame_start: s.display.frame_start,
        frame_latency: s.display.frame_latency,
        discard: pengvin_gpu::settings::Discard {
            zero: s.dev.discard_zero,
            poison: s.dev.discard_poison.clone(),
            tally: s.dev.discard_tally,
        },
        marks: s.dev.marks,
        fast_shaders: s.display.fast_shaders,
        rdna1_spread_slots: s.run.rdna1_spread_slots,
        rdna1_parallel_regions: s.run.rdna1_parallel_regions,
        rdna1_box_unroll: s.run.rdna1_box_unroll,
        rdna1_box_keys: s.run.rdna1_box_keys,
        rdna1_reuse_batches: s.run.rdna1_reuse_batches,
        rdna1_stream_pushes: s.run.rdna1_stream_pushes,
        rdna1_compact_streams: s.run.rdna1_compact_streams,
        card: s.driver.gpu,
    }
}

pub fn install(settings: &Settings, decided: &Decided) {
    install_title(settings, decided, false);
}

pub fn install_title(settings: &Settings, decided: &Decided, measurement: bool) {
    let s = settings.clone();
    pengvin_win32::settings::install(pengvin_win32::settings::Settings {
        fullscreen: s.display.fullscreen,
        monitor: s.display.monitor.clone(),
        window_system: s.display.window_system,
        fixed_output: match s.display.output {
            Some(Output::Size(w, h)) if measurement => Some((w, h)),
            _ => None,
        },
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
    pengvin_gpu::settings::install(gpu_settings(&s, decided));
    pengvin_hle::settings::install(pengvin_hle::settings::Settings {
        skip_bink: s.title.skip_bink,
        add_ons: s.title.add_ons,
        #[cfg(not(feature = "launcher"))]
        text_entry: |_| None,
        #[cfg(feature = "launcher")]
        text_entry: crate::gui::ask::from_the_title,
        frame_generation: s.display.frame_generation == FrameGeneration::Fsr,
        dlss: (s.display.upscaler == Upscaler::Dlss).then(|| s.dlss_files()),
        mute: s.audio.mute,
        speakers: s.audio.speakers,
        keyboard_mouse: s.input.keyboard_mouse,
        background_gamepad: s.input.background_gamepad,
        mouse_sensitivity: s.input.mouse_sensitivity,
        mouse_aim_sensitivity: s.input.mouse_aim_sensitivity,
        fly,
        fly_where: s.dev.fly_where,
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
    pengvin_loader::pad_effects::set_trigger_strength(s.input.trigger_strength);
    pengvin_hle::modules::set_rumble_strength(s.input.rumble_strength);
    for (from, to) in s.input.buttons.pairs() {
        rico::pad::layout::set(from, to);
    }
    pengvin_loader::haptics::set_haptics_strength(s.input.haptics_strength);
    pengvin_loader::pad_effects::set_light_bar_color(s.input.light_bar_color);
    pengvin_loader::pad_effects::set_light_bar_level(s.input.light_bar_level);
    pengvin_loader::pad_effects::set_light_bar_brightness(s.input.light_bar_brightness);
    pengvin_loader::haptics::set_controller_speaker(s.audio.controller_speaker);
    pengvin_gpu::console::set(s.title.console);
    crate::mips::set_texture_detail(s.display.texture_detail.drop());
    pengvin_core::hud::start(s.display.perf_hud);
    pengvin_core::hud::on_press(crate::pengvin_menu::config::perf_hud_pressed);
    pengvin_gpu::hud::configure(
        s.display.perf_hud_look(),
        s.display.fidelityfx().preset().map_or("off", |preset| preset.name()),
        s.display.ray_tracing_shown(),
        crate::revision::SHORT,
    );
    pengvin_gpu::switch_frame_generation(s.display.frame_generation == FrameGeneration::Fsr);
    pengvin_gpu::vk::framegen::mfg::tune(s.display.mfg_lean.0, s.display.mfg_decisive.0);
    INSTALLED.install(s);
    DECIDED.install(decided.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_loader::graphics_settings::Preset;

    #[test]
    fn the_launch_starts_without_global_illumination_where_ray_traced_lighting_is_off() {
        let display = |load, ray_tracing, lighting| super::Display {
            load_ray_tracing: load,
            ray_tracing,
            ray_traced_lighting: lighting,
            ..super::Display::default()
        };
        use super::RayTracing::{Custom, Off, On};
        for (load, mode, lighting, off) in [
            (true, On, true, false),
            (true, On, false, false),
            (true, Off, true, true),
            (true, Custom, true, false),
            (true, Custom, false, true),
            (false, On, true, true),
        ] {
            assert_eq!(display(load, mode, lighting).title_gi_off(), off, "{load} {mode:?} {lighting}");
        }
    }


    #[test]
    fn display_keys_that_need_another_conflict_without_it() {
        let cases = [
            ("all off", Upscaler::Title, FrameGeneration::Off, 0),
            ("dlss", Upscaler::Dlss, FrameGeneration::Off, 0),
            ("nvidia's frame generation with dlss", Upscaler::Dlss, FrameGeneration::Lite, 0),
            ("nvidia's frame generation without fsr, dlss or xess", Upscaler::Title, FrameGeneration::Lite, 1),
            ("amd's frame generation alone", Upscaler::Fsr4, FrameGeneration::Fsr, 0),
        ];
        for (name, upscaler, frame_generation, conflicts) in cases {
            let display = Display { upscaler, frame_generation, ..Display::default() };
            assert_eq!(display.conflicts().len(), conflicts, "case {name}");
        }
    }

    #[test]
    fn frames_shown_a_title_frame_take_two_to_six() {
        for (value, ok) in [("1", false), ("2", true), ("4", true), ("6", true), ("7", false)] {
            let mut layer = SettingsLayer::default();
            let set = Settings::set(&mut layer, "display.frame_generation_frames", value);
            assert_eq!(set.is_ok(), ok, "{value}");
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
    fn playing_without_mods_turns_off_every_mod_of_the_file_and_the_profile() {
        // The folder's only mod is a package, switched on there.
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("mods");
        let dir = folder.join("menu");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mod.toml"), "library = 'libmenu.so'\n").unwrap();
        std::fs::write(dir.join("libmenu.so"), b"").unwrap();
        pengvin_loader::mods::save_enabled_override(&folder, "menu", true).unwrap();
        let on = format!("mods = '{}'\n", folder.display());
        let text = format!("game = \"/games/title\"\n[title]\n{on}\n[profile.modded.title]\n{on}");
        let loads = |profile, flags: &[Flag]| {
            let mods = resolved(&text, profile, flags).settings.title.mods;
            crate::mods_folder::loaded_root(mods.as_deref()).is_some()
        };
        for profile in [None, Some("modded")] {
            assert!(loads(profile, &[]), "{profile:?}");
            assert!(!loads(profile, &[Flag::without_mods()]), "{profile:?}");
        }
    }

    #[test]
    fn the_mods_folder_is_the_default_one_unless_the_config_names_another() {
        let cases = [("", paths::mods()), ("[title]\nmods = '/mine'\n", PathBuf::from("/mine"))];
        for (text, want) in cases {
            let mods = resolved(&format!("game = \"/games/title\"\n{text}"), None, &[]).settings.title.mods;
            assert_eq!(mods.as_deref(), Some(want.as_path()), "{text:?}");
        }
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
    fn a_file_with_the_old_distance_shares_reads_as_the_values_they_gave() {
        // (case, file, profile, next launch's (lod_scale, grass_lod))
        let cases = [
            ("half of the preset's 1.0", "[display]\ndetail_distance = \"half\"\n", None, (Some(0.5), None)),
            ("a share of the file's own", "[graphics]\nlod_scale = 2.0\n\n[display]\ndetail_distance = \"three_quarters\"\n", None, (Some(1.5), None)),
            ("full leaves the preset's", "[display]\ndetail_distance = \"full\"\ngrass_distance = \"full\"\n", None, (None, None)),
            ("the Series S preset's grass", "[title]\nconsole = \"series-s\"\n\n[display]\ngrass_distance = \"quarter\"\n", None, (None, Some(0.2))),
            (
                "a profile's share of the top's value",
                "[graphics]\nlod_scale = 2.0\n\n[profile.p.display]\ndetail_distance = \"half\"\n",
                Some("p"),
                (Some(1.0), None),
            ),
        ];
        for (name, text, profile, want) in cases {
            let graphics = resolved(text, profile, &[]).settings.graphics;
            assert_eq!((graphics.lod_scale, graphics.grass_lod), want, "case {name}");
        }
    }

    #[test]
    fn the_old_console_preset_and_monitor_output_read_as_what_they_meant() {
        // (case, file, next launch's preset and output)
        let cases = [
            ("console on a Series X", "[graphics]\npreset = \"console\"\n", Preset::SeriesX, None),
            ("console on a Series S", "[title]\nconsole = \"series-s\"\n[graphics]\npreset = \"console\"\n", Preset::SeriesS, None),
            ("nothing set on a Series S", "[title]\nconsole = \"series-s\"\n", Preset::SeriesS, None),
            ("a set preset stays", "[title]\nconsole = \"series-s\"\n[graphics]\npreset = \"ps5\"\n", Preset::Ps5, None),
            ("monitor is the default output", "[display]\noutput = \"monitor\"\n", Preset::SeriesX, None),
            ("a size stays", "[display]\noutput = \"2560x1440\"\n", Preset::SeriesX, Some(Output::Size(2560, 1440))),
        ];
        for (name, text, preset, output) in cases {
            let settings = resolved(text, None, &[]).settings;
            assert_eq!((settings.graphics.preset, settings.display.output), (preset, output), "case {name}");
        }
    }

    #[test]
    fn a_file_with_the_old_paper_white_still_reads_and_a_write_drops_it() {
        let text = "[display]\nhdr = true\nhdr_paper_white = 300\n\n[profile.p.display]\nhdr_paper_white = 250\n";
        let display = resolve_text(text, Some("p"));
        assert!(display.hdr);
        assert!(display.hdr_peak.is_none(), "unset: the display reports it");
        assert_eq!(resolve_text("[display]\nhdr_peak = 600\n", None).hdr_peak.map(PeakNits::get), Some(600.0));
        let new = edited(text, None, &[]).expect("edited");
        assert!(!new.contains("hdr_paper_white") && new.contains("hdr = true"), "{new}");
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

    #[cfg(feature = "launcher")]
    #[test]
    fn experiments_omit_the_inactive_colour_filter_unless_explicitly_requested() {
        use pengvin_experiments::{Config, Scalar};

        let key = crate::pengvin_menu::shared::COLOUR_FILTER;
        let mut settings = Settings::default();
        for (inherited, requested, expected) in [
            (false, None, None),
            (true, None, Some(true)),
            (false, Some(true), Some(true)),
            (true, Some(false), Some(false)),
        ] {
            settings.display.colour_filter = inherited;
            let mut variant = Config::default();
            if let Some(value) = requested {
                variant.set.insert(key.into(), Scalar::Bool(value));
            }
            for legacy in [true, false] {
                let text = settings.measurement(None, &variant, legacy).unwrap();
                let layer = layer_of(&text).unwrap();
                assert_eq!(
                    layer.display.colour_filter, expected,
                    "inherited={inherited}, requested={requested:?}, legacy={legacy}"
                );
            }
        }
    }

    #[test]
    fn resetting_the_profile_colour_filter_restores_the_inherited_value() {
        let key = crate::pengvin_menu::shared::COLOUR_FILTER;
        let text = "[display]\ncolour_filter = true\n[profile.p.display]\nvsync = true\n";
        let profile = edited(text, Some("p"), &[(key, Some(&toml::Value::Boolean(false)))]).unwrap();
        let reset = edited(&profile, Some("p"), &[(key, None)]).unwrap();

        assert!(!resolve_text(&profile, Some("p")).colour_filter);
        assert!(resolve_text(&reset, Some("p")).colour_filter);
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
        let text = "# mine\n[dev]\nanti_lag = true # AL2\nhold_watchdog = true\n\n[profile.p.dev]\nanti_lag = false\n";
        let new = edited(text, None, &[("display.vsync", Some(&toml::Value::Boolean(true)))]).expect("edited");
        assert!(new.starts_with("# mine\n"), "the comment stays: {new}");
        let table: toml::Table = toml::from_str(&new).expect("still TOML");
        assert_eq!(table["dev"].get("anti_lag"), None, "{new}");
        assert_eq!(table["dev"]["hold_watchdog"].as_bool(), Some(true), "{new}");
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
    fn a_new_profile_gets_its_own_saves_and_one_already_there_keeps_its_own() {
        let text = "[paths]\nsaves = \"/main\"\n\n[profile.old.paths]\nsaves = \"/old\"\n";
        let new = with_profile(text, "home", Some(Path::new("/home-saves"))).expect("added");
        let new = with_profile(&new, "old", Some(Path::new("/elsewhere"))).expect("kept");
        let new = with_profile(&new, "shared", None).expect("added");
        let table: toml::Table = toml::from_str(&new).expect("still TOML");
        let saves = |profile: &str| table["profile"][profile].get("paths").and_then(|p| p.get("saves")).and_then(toml::Value::as_str);
        assert_eq!(table["paths"]["saves"].as_str(), Some("/main"), "{new}");
        assert_eq!(saves("home"), Some("/home-saves"), "{new}");
        assert_eq!(saves("old"), Some("/old"), "{new}");
        assert_eq!(saves("shared"), None, "a profile made without its own saves uses the default's: {new}");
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
        assert!(!gpu_settings(&defaults, &Decided::outside_a_run(&defaults.experiments)).marks);

        let flag = Flag::set("dev.marks=true").expect("dev.marks flag parses");
        let mut settings = Settings::default();
        let mut origins = Origins::default();
        settings.apply(&flag.layer, "", &Source::Flag(flag.name), &mut origins);
        assert!(settings.dev.marks);

        let child: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert!(child.dev.marks);
        assert!(gpu_settings(&child, &Decided::outside_a_run(&child.experiments)).marks);
    }

    #[test]
    fn legacy_villain_wear_keys_leave_the_mods_folder_alone() {
        let cases = [
            "villain_wear = \"/some/folder\"\n",
            "villain_wear = \"/old/folder\"\nvillain_wear_dir = \"/new/folder\"\n",
            "villain_wear = false\n",
        ];
        for case in cases {
            let r = resolved(&format!("[title]\n{case}"), None, &[]);
            assert_eq!(r.settings.title.mods, Settings::default().title.mods, "{case:?}");
        }
    }

    #[test]
    fn legacy_mod_prefs_reads_retired_keys_and_profile_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(
            &file,
            r#"
[dev]
mod_menu = true

[title]
villain_wear = "/old/vw"
villain_wear_dir = "/custom/vw"

[profile.clean.title]
villain_wear = false
mod_menu = false
"#,
        )
        .unwrap();

        let top = legacy_mod_prefs(&file, None);
        assert!(top.config_found);
        assert_eq!(top.villain_wear, Some(true));
        assert_eq!(top.cheat_menu, Some(true));
        assert_eq!(top.villain_wear_dir, Some(PathBuf::from("/custom/vw")));

        let clean = legacy_mod_prefs(&file, Some("clean"));
        assert_eq!(clean.villain_wear, Some(false));
        assert_eq!(clean.cheat_menu, Some(false));
        assert_eq!(clean.villain_wear_dir, Some(PathBuf::from("/custom/vw")));
    }

    #[test]
    fn custom_fsr4_dll_validates_and_becomes_the_upscaler_path() {
        let mut defaults = Settings::default();
        assert!(defaults.paths.custom_fsr4_dll.is_none());
        assert_eq!(
            defaults.paths.fsr4_upscaler(),
            defaults.paths.fsr4().join(pengvin_hle::modules::fidelityfx::DLL)
        );
        assert!(defaults.paths.custom_fsr4_error().is_none());

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.dll");
        defaults.paths.custom_fsr4_dll = Some(Place::new(missing.clone()));
        assert_eq!(defaults.paths.fsr4_upscaler(), missing);
        assert!(defaults.paths.custom_fsr4_error().expect("missing custom DLL").contains("paths.custom_fsr4_dll"));

        let present = dir.path().join("custom.dll");
        std::fs::write(&present, b"user supplied").unwrap();
        defaults.paths.custom_fsr4_dll = Some(Place::new(present.clone()));
        assert_eq!(defaults.paths.fsr4_upscaler(), present);
        assert!(defaults.paths.custom_fsr4_error().is_none());
    }
}
