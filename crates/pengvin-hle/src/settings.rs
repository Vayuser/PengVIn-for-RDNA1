use pengvin_core::config::Installed;

pub use crate::fly::{Fly, FlyFrom};
pub use crate::modules::bink::SkipBink;
pub use crate::modules::gameinput::KeyScript;

#[derive(Debug, Clone)]
pub struct Settings {
    pub skip_bink: SkipBink,
    pub text_entry: fn(&TextEntry) -> Option<String>,
    pub frame_generation: bool,
    pub mute: bool,
    pub mouse_sensitivity: Sensitivity,
    pub mouse_aim_sensitivity: Sensitivity,
    pub fly: Option<Fly>,
    pub fly_where: bool,
    pub keys: Keys,
}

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
