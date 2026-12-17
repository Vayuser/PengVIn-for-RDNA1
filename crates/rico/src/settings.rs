use std::fmt;

use pengvin_core::config::Installed;
use pengvin_core::paths::Place;
use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone)]
pub struct Settings {
    pub keyboard_mouse: bool,
    pub style: Style,
    pub key_binds: KeyBinds,
    pub mouse_tune: Option<Place>,
    pub rico: Rico,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    Rdr2,
    Gta,
}

pengvin_core::choices!(Style {
    Style::Rdr2 => "RDR2",
    Style::Gta => "GTA",
});

#[derive(Debug, Clone, PartialEq)]
pub enum KeyBinds {
    BuiltIn,
    File(Place),
    Keys(DeepBinds),
}

const BUILT_IN: &str = "built-in";

pengvin_core::choices!(open KeyBinds {
    KeyBinds::BuiltIn => "Built-in",
});

impl Serialize for KeyBinds {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::BuiltIn => serializer.serialize_str(BUILT_IN),
            Self::File(file) => file.serialize(serializer),
            Self::Keys(keys) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("keys", &keys.spec)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for KeyBinds {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Binds;

        impl<'de> Visitor<'de> for Binds {
            type Value = KeyBinds;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("\"built-in\", a key binds file, or { keys = \"Space=INPUT_JUMP;F=INPUT_ENTER\" }")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<KeyBinds, E> {
                Ok(if text == BUILT_IN { KeyBinds::BuiltIn } else { KeyBinds::File(Place::new(text)) })
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<KeyBinds, M::Error> {
                let mut keys = None;
                while let Some(name) = map.next_key::<String>()? {
                    match name.as_str() {
                        "keys" => keys = Some(map.next_value::<String>()?),
                        other => return Err(de::Error::unknown_field(other, &["keys"])),
                    }
                }
                let spec = keys.ok_or_else(|| de::Error::missing_field("keys"))?;
                DeepBinds::parse(&spec).map(KeyBinds::Keys).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(Binds)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeepBinds {
    spec: String,
    pub(crate) keys: Vec<(u32, Vec<u32>)>,
}

impl DeepBinds {
    pub fn actions(&self) -> String {
        let mut text = String::new();
        for (key, actions) in self.spec.split(';').filter_map(|entry| entry.split_once('=')) {
            for action in actions.split(',').map(str::trim).filter(|name| !name.is_empty()) {
                if !action.starts_with("INPUT_") && !action.starts_with("0x") {
                    text.push_str("INPUT_");
                }
                text.push_str(action);
                text.push_str(" = ");
                text.push_str(key.trim());
                text.push('\n');
            }
        }
        text
    }

    pub fn parse(spec: &str) -> Result<Self, String> {
        let keys = crate::keyboard_events::parse_deep_binds(spec)?;
        Ok(Self {
            spec: spec.to_owned(),
            keys,
        })
    }
}

pengvin_core::bounded!(
    pub struct SteerRamp(f32) = 0.0,
    ms if ms.is_finite() && ms >= 0.0,
    "milliseconds from 0"
);

pengvin_core::bounded!(
    pub struct WheelOffset([f32; 2]) = [-0.0013, -0.0124],
    xy if xy.iter().all(|v| v.abs() < 0.2),
    "[x, y] in window heights, each within 0.2 of the middle"
);

pengvin_core::bounded!(
    pub struct WheelMargin(f32) = 0.015,
    margin if (0.0..0.2).contains(&margin),
    "window heights from 0 to under 0.2"
);

pengvin_core::bounded!(
    pub struct WheelSpeed(f32) = 1000.0,
    counts if counts.is_finite() && counts > 50.0,
    "mouse counts per window height above 50"
);

pengvin_core::section! {
    pub struct Rico / RicoLayer {
        #[help = "Logs the input actions each screen reads. Pause lists them, Scroll Lock watches them, Insert watches the camera for 3 s."]
        pub listen: bool = false,
        #[help = "In play, the arrow keys press the d-pad instead of acting as keys. Menus are unchanged."]
        pub arrows_dpad: bool = true,
        #[help = "Milliseconds keyboard steering takes from 28% to full lock; 0 is off. With a ramp, steering stays near its first steps."]
        pub steer_ramp_ms: SteerRamp = SteerRamp::default(),
        #[help = "While the mouse steers a wheel, the map, a minigame or the Alt view, the title is told the controller is in use."]
        pub mouse_device: bool = true,
        #[help = "In a vehicle, the camera stays where the mouse left it for a moment before the vehicle camera recentres it."]
        pub vehicle_hold: bool = true,
        #[help = "Button prompts switch between key caps and controller pictures to match the device used last."]
        pub live_prompts: bool = true,
        #[help = "Key-cap art in button prompts. Off, or when drawing it fails, shows plain key caps."]
        pub icon_art: bool = true,
        #[help = "Keyboard key caps in place of controller buttons in on-screen prompts (the retail build only)."]
        pub key_prompts: bool = true,
        #[help = "In menus, moving the mouse steps the selection like d-pad presses. Always on when Keyboard and mouse is off."]
        pub menu_mouse_step: bool = false,
        #[help = "A pointer over the weapon wheel picks the slot under it. Off: the mouse moves a stick instead."]
        pub wheel_pointer: bool = true,
        #[help = "The weapon wheel's centre from the window's, as [x, y] in window heights (y down), each within 0.2. Needs wheel_pointer."]
        pub wheel_offset: WheelOffset = WheelOffset::default(),
        #[help = "Room around each weapon wheel slot that still picks it, in window heights (0 to under 0.2). Needs wheel_pointer."]
        pub wheel_margin: WheelMargin = WheelMargin::default(),
        #[help = "Mouse counts that move the wheel pointer one window height (above 50), until the real pointer shows. Needs wheel_pointer."]
        pub wheel_speed: WheelSpeed = WheelSpeed::default(),
    }
}

static SETTINGS: Installed<Settings> = Installed::new();

pub fn install(settings: Settings) {
    SETTINGS.install(settings);
}

pub fn settings() -> &'static Settings {
    SETTINGS.get()
}
