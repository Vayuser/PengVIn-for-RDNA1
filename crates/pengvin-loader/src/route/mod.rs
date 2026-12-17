use std::borrow::Cow;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use pengvin_core::paths::Place;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub mod downtown;
pub(crate) mod flight;
pub mod scene;
pub(crate) mod tour;

pub use tour::{Aim, Clock, SPIN_TURN_MS, SpinStick, Spot, Wheel};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route<F> {
    Here,
    Downtown,
    Teleport(Spot),
    Tour(Text<Tours>),
    Flight(Text<Flights>),
    Scene(Text<Scenes>),
    Fly(F),
}

impl<F> pengvin_core::config::Setting for Route<F> {
    fn shape() -> pengvin_core::config::Shape {
        pengvin_core::config::Shape::Text
    }
}

impl<F> Route<F> {
    pub fn split(self) -> Result<Route<std::convert::Infallible>, F> {
        Ok(match self {
            Self::Here => Route::Here,
            Self::Downtown => Route::Downtown,
            Self::Teleport(spot) => Route::Teleport(spot),
            Self::Tour(text) => Route::Tour(text),
            Self::Flight(text) => Route::Flight(text),
            Self::Scene(text) => Route::Scene(text),
            Self::Fly(fly) => return Err(fly),
        })
    }
}

pub trait BuiltIn: Copy + PartialEq + 'static {
    const ALL: &'static [(&'static str, Self, &'static str)];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tours {
    Tour,
    Spin,
}

impl BuiltIn for Tours {
    const ALL: &'static [(&'static str, Self, &'static str)] = &[
        ("tour", Self::Tour, include_str!("../../../../config/routes/tour.txt")),
        ("spin", Self::Spin, include_str!("../../../../config/routes/spin.txt")),
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flights {
    Streets,
}

impl BuiltIn for Flights {
    const ALL: &'static [(&'static str, Self, &'static str)] =
        &[("streets", Self::Streets, include_str!("../../../../config/routes/streets.txt"))];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenes {
    Downtown,
}

impl BuiltIn for Scenes {
    const ALL: &'static [(&'static str, Self, &'static str)] =
        &[("downtown", Self::Downtown, include_str!("../../../../config/scenes/downtown.txt"))];
}

const BUILT_IN: &str = "built-in:";

#[derive(Debug, Clone, PartialEq)]
pub enum Text<B> {
    BuiltIn(B),
    File(Place),
}

impl<B: BuiltIn> Text<B> {
    fn built_in(which: B) -> (&'static str, &'static str) {
        B::ALL
            .iter()
            .find(|(_, built_in, _)| *built_in == which)
            .map_or(("", ""), |&(name, _, text)| (name, text))
    }

    pub(crate) fn read(&self) -> Result<Cow<'static, str>, String> {
        match self {
            Self::BuiltIn(which) => Ok(Cow::Borrowed(Self::built_in(*which).1)),
            Self::File(file) => std::fs::read_to_string(file).map(Cow::Owned).map_err(|error| error.to_string()),
        }
    }
}

impl<B: BuiltIn> fmt::Display for Text<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BuiltIn(which) => write!(f, "{BUILT_IN}{}", Self::built_in(*which).0),
            Self::File(file) => file.fmt(f),
        }
    }
}

impl<B: BuiltIn> Serialize for Text<B> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de, B: BuiltIn> Deserialize<'de> for Text<B> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let Some(name) = text.strip_prefix(BUILT_IN) else {
            return Ok(Self::File(Place::new(text)));
        };
        B::ALL
            .iter()
            .find(|(known, ..)| *known == name)
            .map(|&(_, which, _)| Self::BuiltIn(which))
            .ok_or_else(|| {
                let known: Vec<String> = B::ALL.iter().map(|(known, ..)| format!("{BUILT_IN}{known}")).collect();
                serde::de::Error::custom(format!("`{text}` is not {} or a file", known.join(", ")))
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Done,
    Lost(String),
}

static LISTENER: OnceLock<fn(&End)> = OnceLock::new();
static ENDED: AtomicBool = AtomicBool::new(false);

pub fn on_end(listener: fn(&End)) {
    let _ = LISTENER.set(listener);
}

pub fn ended(end: End) {
    if ENDED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(listener) = LISTENER.get() {
        listener(&end);
    }
}

/// Whether the route has ended, done or lost.
pub(crate) fn over() -> bool {
    ENDED.load(Ordering::SeqCst)
}

pub fn lost(why: impl fmt::Display) {
    ended(End::Lost(why.to_string()));
}

static GRAPHICS_STAMP: OnceLock<fn() -> String> = OnceLock::new();

pub fn set_graphics_stamp(stamp: fn() -> String) {
    let _ = GRAPHICS_STAMP.set(stamp);
}

static COUNTERS: OnceLock<fn() -> (u64, u64)> = OnceLock::new();
static STRETCH_END: OnceLock<fn()> = OnceLock::new();

pub fn set_counters(counters: fn() -> (u64, u64)) {
    let _ = COUNTERS.set(counters);
}

pub fn set_stretch_end(end: fn()) {
    let _ = STRETCH_END.set(end);
}

pub(crate) fn stretch_end() {
    if let Some(end) = STRETCH_END.get() {
        end();
    }
}

pub(crate) fn unshown() -> Option<u64> {
    COUNTERS.get().map(|counters| counters().1)
}

pub(crate) fn stamp(frame: u32) -> String {
    let counted = COUNTERS.get().map_or_else(String::new, |counters| {
        let (presents, unshown) = counters();
        format!(" presents={presents} unshown={unshown}")
    });
    let graphics = GRAPHICS_STAMP.get().map_or_else(String::new, |stamp| stamp());
    format!("frame={frame} pms={}{counted}{graphics}", crate::script_hook::process_ms())
}
