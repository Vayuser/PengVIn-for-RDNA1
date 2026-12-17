use pengvin_core::config::Installed;

pub use crate::fly::{Fly, FlyFrom};
pub use crate::modules::bink::SkipBink;
pub use crate::modules::gameinput::KeyScript;

#[derive(Debug, Clone)]
pub struct Settings {
    pub skip_bink: SkipBink,
    pub text_entry: fn(&TextEntry) -> Option<String>,
    pub frame_generation: bool,
    /// `display.dlss = "m"`: where d4r's engine and the preset M model are; `None` when off.
    pub dlss: Option<pengvin_gpu::external::dlss::Files>,
    pub mute: bool,
    pub speakers: Speakers,
    pub keyboard_mouse: bool,
    pub mouse_sensitivity: Sensitivity,
    pub mouse_aim_sensitivity: Sensitivity,
    pub fly: Option<Fly>,
    pub fly_where: bool,
    /// `dev.fsr_sharpness`: the sharpening AMD's upscaler gets in place of the title's (none: the title's).
    pub fsr_sharpness: Option<FsrSharpness>,
    pub keys: Keys,
}

/// The speakers the title mixes for (`crate::modules::audio::speakers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Speakers {
    /// The default output's own layout: 7.1 or 5.1 when it has those speakers, else stereo.
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "stereo")]
    Stereo,
    #[serde(rename = "5.1")]
    Surround51,
    #[serde(rename = "7.1")]
    Surround71,
}

pengvin_core::choices!(Speakers {
    Speakers::Auto => "Auto",
    Speakers::Stereo => "stereo",
    Speakers::Surround51 => "5.1",
    Speakers::Surround71 => "7.1",
});

#[derive(Debug, Clone)]
pub struct TextEntry {
    pub heading: String,
    pub description: String,
    pub default: String,
    pub max: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Keys {
    pub always: Option<KeyScript>,
    pub menu: Option<KeyScript>,
    pub world: Option<KeyScript>,
}

pengvin_core::bounded!(
    /// FSR's RCAS strength: 0 sharpens nothing, 1 the most.
    pub struct FsrSharpness(f32),
    strength if (0.0..=1.0).contains(&strength),
    "a strength from 0.0 to 1.0"
);

pengvin_core::bounded!(
    pub struct Sensitivity(f32) = 1.0,
    scale if scale.is_finite() && scale >= 0.05,
    "a scale from 0.05 up"
);

static SETTINGS: Installed<Settings> = Installed::new();

pub fn install(settings: Settings) {
    SETTINGS.install(settings);
}

pub fn settings() -> &'static Settings {
    SETTINGS.get()
}

/// The settings when installed; `None` before (unit tests run without them).
pub fn try_settings() -> Option<&'static Settings> {
    SETTINGS.try_get()
}
