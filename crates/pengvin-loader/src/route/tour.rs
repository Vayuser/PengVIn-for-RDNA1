//! SET_ENTITY_COORDS from the tick hung or crashed the title in about one call of twenty, so the engine's teleport places the player.
//! `PAUSE_CLOCK` hangs the title and is never called.

use pengvin_probe::Mutex;
use pengvin_probe::facts::{Checkpoint, RouteStep};
use std::sync::atomic::Ordering;

use super::{stamp, stretch_end};
use crate::script_hook::{Cells, Native, Natives};

pub(crate) type Ped = [u64; 2];

pub(crate) trait World {
    fn player(&self) -> Ped;
    fn coords(&self, ped: Ped) -> [f32; 3];
    fn freeze(&self, ped: Ped, on: bool);
    fn request_collision(&self, at: [f32; 3]);
    fn max_wanted_level(&self, level: i32);
    fn wanted_level(&self) -> i32 {
        0
    }
    fn clear_wanted_level(&self) {}
    fn invincible(&self, ped: Ped, on: bool);
    fn start_teleport(&self, _at: [f32; 3], _radians: f32) {}
    fn teleport_active(&self) -> bool {
        false
    }
    fn teleport_done(&self) -> bool {
        true
    }
    fn stop_teleport(&self) {}
    fn clock(&self) -> (i64, i64) {
        (0, 0)
    }
    fn set_clock(&self, _h: u32, _m: u32) {}
    fn cam_relative(&self, _heading: f32, _pitch: f32) {}
    fn set_weather(&self, _name: u32) {}
    fn collision_loaded(&self) -> bool {
        true
    }
    /// Reads of texture memory not yet shown, counted since the start.
    fn unshown(&self) -> Option<u64> {
        None
    }
}

pub(crate) fn vector(at: [f32; 3]) -> [u64; 2] {
    [
        u64::from(at[0].to_bits()) | u64::from(at[1].to_bits()) << 32,
        u64::from(at[2].to_bits()),
    ]
}

pub(crate) fn cells(values: &[u64]) -> Cells {
    let mut c = Cells([0; 16]);
    c.0[..values.len()].copy_from_slice(values);
    c
}

impl World for Natives<'_> {
    fn player(&self) -> Ped {
        let r = self.call(Native::PlayerPedId, &mut cells(&[]), 0, 2);
        [r.0[0], r.0[1]]
    }
    fn coords(&self, ped: Ped) -> [f32; 3] {
        let r = self.call(
            Native::GetEntityCoords,
            &mut cells(&[ped[0], ped[1], 1]),
            3,
            2,
        );
        [
            f32::from_bits(r.0[0] as u32),
            f32::from_bits((r.0[0] >> 32) as u32),
            f32::from_bits(r.0[1] as u32),
        ]
    }
    fn freeze(&self, ped: Ped, on: bool) {
        self.call(
            Native::FreezeEntityPosition,
            &mut cells(&[ped[0], ped[1], u64::from(on)]),
            3,
            0,
        );
    }
    fn request_collision(&self, at: [f32; 3]) {
        let v = vector(at);
        self.call(Native::RequestCollisionAtCoord, &mut cells(&v), 2, 0);
    }
    fn max_wanted_level(&self, level: i32) {
        self.call(
            Native::SetMaxWantedLevel,
            &mut cells(&[u64::from(level as u32)]),
            1,
            0,
        );
    }
    fn wanted_level(&self) -> i32 {
        let ped = self.player();
        self.call(Native::GetWantedLevel, &mut cells(&ped), 2, 1).0[0] as i32
    }
    fn clear_wanted_level(&self) {
        let ped = self.player();
        self.call(Native::ClearWantedLevel, &mut cells(&ped), 2, 0);
    }
    fn invincible(&self, ped: Ped, on: bool) {
        self.call(
            Native::SetEntityInvincible,
            &mut cells(&[ped[0], ped[1], u64::from(on)]),
            3,
            0,
        );
    }
    /// The player (a byte: 0 is the player's ped, +0x4b0330) at +0, a vector at +8, the heading
    /// in radians at +18h (the title wraps it by 2 pi), five flags (dwords) at +20h..+40h.
    fn start_teleport(&self, at: [f32; 3], radians: f32) {
        let v = vector(at);
        let args = [0, v[0], v[1], u64::from(radians.to_bits()), 0, 0, 0, 0, 0];
        self.call(Native::StartPlayerTeleport, &mut cells(&args), 9, 0);
    }
    fn teleport_active(&self) -> bool {
        self.call(Native::IsPlayerTeleportActive, &mut cells(&[]), 0, 1)
            .0[0]
            & 0xFF
            != 0
    }
    fn teleport_done(&self) -> bool {
        self.call(Native::UpdatePlayerTeleport, &mut cells(&[0]), 1, 1)
            .0[0]
            & 0xFF
            != 0
    }
    fn stop_teleport(&self) {
        self.call(Native::StopPlayerTeleport, &mut cells(&[]), 0, 0);
    }
    fn clock(&self) -> (i64, i64) {
        let h = self.call(Native::GetClockHours, &mut cells(&[]), 0, 1).0[0] as i64;
        let m = self.call(Native::GetClockMinutes, &mut cells(&[]), 0, 1).0[0] as i64;
        (h, m)
    }
    fn set_clock(&self, h: u32, m: u32) {
        self.call(
            Native::SetClockTime,
            &mut cells(&[u64::from(h), u64::from(m), 0, 0]),
            4,
            0,
        );
    }
    fn set_weather(&self, name: u32) {
        self.call(
            Native::SetWeatherType,
            &mut cells(&[u64::from(name), 1, 1, 0, 0, 0, 0]),
            7,
            0,
        );
    }
    fn collision_loaded(&self) -> bool {
        let ped = self.player();
        self.call(
            Native::HasCollisionLoadedAroundEntity,
            &mut cells(&ped),
            2,
            1,
        )
        .0[0]
            & 0xFF
            != 0
    }
    fn unshown(&self) -> Option<u64> {
        super::unshown()
    }
    fn cam_relative(&self, heading: f32, pitch: f32) {
        self.call(
            Native::SetCamRelative,
            &mut cells(&[u64::from(heading.to_bits()), u64::from(pitch.to_bits()), 0]),
            3,
            0,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Height {
    Feet(f32),
    Air(Option<f32>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stop {
    pub(crate) name: String,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) z: Height,
    pub(crate) heading: Option<f32>,
    pub(crate) dwell: Option<u32>,
}

pub(super) fn number(s: &str, what: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{what} `{s}` is not a number"))
}

pub(super) fn height(s: &str) -> Result<Height, String> {
    let s = s.trim();
    match s.strip_prefix("air") {
        Some("") => Ok(Height::Air(None)),
        Some(h) => Ok(Height::Air(Some(number(
            h.trim_start_matches(':'),
            "air height",
        )?))),
        None => Ok(Height::Feet(number(s, "z")?)),
    }
}

pub(super) fn heading(s: &str) -> Result<Option<f32>, String> {
    if s.trim() == "-" {
        Ok(None)
    } else {
        number(s, "heading").map(Some)
    }
}

pub(crate) fn parse_place(s: &str) -> Result<Stop, String> {
    let parts: Vec<&str> = s.split(',').collect();
    if !(3..=4).contains(&parts.len()) {
        return Err(format!("`{s}`: want x,y,z or x,y,z,heading"));
    }
    Ok(Stop {
        name: "teleport".into(),
        x: number(parts[0], "x")?,
        y: number(parts[1], "y")?,
        z: height(parts[2])?,
        heading: parts.get(3).map(|h| heading(h)).transpose()?.flatten(),
        dwell: None,
    })
}

pub(crate) fn parse_tour(text: &str) -> Result<Vec<Stop>, String> {
    let mut stops = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or_default();
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let at = |e: String| format!("line {}: {e}", n + 1);
        if !(4..=6).contains(&words.len()) {
            return Err(at(format!(
                "{} words; want name x y z [heading|- [dwell]]",
                words.len()
            )));
        }
        let dwell = match words.get(5) {
            None => 600,
            Some(d) => d
                .parse::<u32>()
                .map_err(|e| at(format!("dwell `{d}` is not a count of ticks: {e}")))?,
        };
        stops.push(Stop {
            name: words[0].into(),
            x: number(words[1], "x").map_err(at)?,
            y: number(words[2], "y").map_err(at)?,
            z: height(words[3]).map_err(at)?,
            heading: words
                .get(4)
                .map(|h| heading(h))
                .transpose()
                .map_err(at)?
                .flatten(),
            dwell: Some(dwell),
        });
    }
    if stops.is_empty() {
        return Err("no stops".into());
    }
    Ok(stops)
}

#[derive(Debug, Clone)]
pub(crate) struct Switches {
    stops: Vec<Stop>,
    what: &'static str,
    spin: u32,
    stick: f32,
    aim: Aim,
    wheel: Option<Wheel>,
    look_down: u32,
    clock: Option<(u32, u32)>,
}

pub(super) const READY_TICKS: u32 = 60;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Aim {
    #[default]
    Off,
    Steady,
    Random,
}

pengvin_core::choices!(Aim {
    Aim::Off => "Off",
    Aim::Steady => "Steady",
    Aim::Random => "Random",
});

fn draw(stop: usize, cycle: u64, which: u64) -> u64 {
    let mut z = (stop as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ cycle.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ which;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn random_aim(stop: usize, aimed: u128) -> (bool, u128, f32) {
    let unit = |v: u64| (v % 10_000) as f32 / 10_000.0;
    let mut t = 0u128;
    for cycle in 0..10_000u64 {
        let on = 600 + u128::from(draw(stop, cycle, 0) % 900);
        let off = 300 + u128::from(draw(stop, cycle, 1) % 600);
        let dx = unit(draw(stop, cycle, 2)) * 0.6 - 0.3;
        // Only the turn's speed is jittered: a pitch up then back down did not come back level, so the tour drifted to the sky.
        if aimed < t + on {
            return (true, aimed - t, dx);
        }
        if aimed < t + on + off {
            return (false, 0, dx);
        }
        t += on + off;
    }
    (false, 0, 0.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wheel {
    At(f32, f32),
    Cycle,
}

pengvin_core::choices!(open Wheel {
    Wheel::Cycle => "Cycle",
});

impl std::fmt::Display for Wheel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::At(x, y) => write!(f, "{x},{y}"),
            Self::Cycle => f.write_str("cycle"),
        }
    }
}

impl serde::Serialize for Wheel {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Wheel {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        if text == "cycle" {
            return Ok(Self::Cycle);
        }
        let xy = text
            .split_once(',')
            .and_then(|(x, y)| Some((x.trim().parse::<f32>().ok()?, y.trim().parse::<f32>().ok()?)));
        match xy {
            Some((x, y)) if (-1.0..=1.0).contains(&x) && (-1.0..=1.0).contains(&y) => Ok(Self::At(x, y)),
            _ => Err(serde::de::Error::custom(format!("`{text}` is not \"cycle\" or x,y from -1 to 1"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    hour: u32,
    minute: u32,
}

pengvin_core::text!(Clock);

impl Clock {
    pub const NOON: Self = Self { hour: 12, minute: 0 };
}

impl std::fmt::Display for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{:02}", self.hour, self.minute)
    }
}

impl serde::Serialize for Clock {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Clock {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        let (h, m) = text.split_once(':').unwrap_or((&text, "0"));
        match (h.trim().parse::<u32>(), m.trim().parse::<u32>()) {
            (Ok(hour), Ok(minute)) if hour < 24 && minute < 60 => Ok(Self { hour, minute }),
            _ => Err(serde::de::Error::custom(format!("`{text}` is not an hour, h or h:m"))),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Spot {
    text: String,
    stop: Stop,
}

impl PartialEq for Spot {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl serde::Serialize for Spot {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

impl<'de> serde::Deserialize<'de> for Spot {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        let stop = parse_place(&text).map_err(serde::de::Error::custom)?;
        Ok(Self { text, stop })
    }
}

pengvin_core::bounded!(
    pub struct SpinStick(f32) = 0.7,
    stick if (-1.0..=1.0).contains(&stick),
    "a stick from -1 to 1"
);

impl Wheel {
    fn at(self, i: usize) -> (f32, f32) {
        match self {
            Wheel::At(x, y) => (x, y),
            Wheel::Cycle => {
                let a = (i % 8) as f32 * std::f32::consts::FRAC_PI_4;
                (a.sin(), a.cos())
            }
        }
    }
}

const WHEEL_MS: u128 = 1700;
/// LB alone until `WHEEL_OPEN_MS`: the wheel opens first, so the stick is not read as a camera turn (pushed on the same tick, the camera looked up at the sky).
const WHEEL_OPEN_MS: u128 = 400;
const WHEEL_PICK_MS: u128 = 1200;
const WHEEL_LET_GO_MS: u128 = 1400;

/// The wheel's first opening of a run is slower; pointed before it opened, the stick pitched the camera up and nothing was picked.
fn wheel_lead(stop: usize) -> u128 {
    if stop == 0 { 1100 } else { 0 }
}
/// A wheel that opened late let the stick pitch the camera up at the sky for the rest of a run; the stick only turns, so the pitch is set once per stop.
const AIM_PITCH: f32 = -0.1;
const LOOK_DOWN_PITCH: f32 = -1.4;
const LOOK_LEVEL_MS: u128 = 2000;
const RELEVEL_EVERY_MS: u128 = 250;
const AIM_EVERY_MS: u128 = 500;
const FIRE_MS: u128 = 120;
pub(super) const AFTER_TICKS: u32 = 500;
const AIR_M: f32 = 200.0;
const STILL_TICKS: u32 = 60;
const ARRIVE_M: f32 = 5.0;
const TELEPORT_WAIT_MS: u128 = 60_000;
const TELEPORT_RETRY_TICKS: u32 = 60;
const FALL_MAX: u32 = 1800;
const FELL_THROUGH: f32 = -100.0;
const MIDDLE: f32 = 1.03;

impl Switches {
    pub(crate) fn aims(&self) -> bool {
        self.aim != Aim::Off
    }
    pub(crate) fn sets_camera(&self) -> bool {
        self.aims() || self.look_down > 0
    }
    pub(crate) fn asked() -> Option<Switches> {
        Self::from(crate::settings::settings().script.as_ref()?)
            .map_err(|why| {
                tracing::error!("script hook: not installed: {why}");
                crate::route::lost(why);
            })
            .ok()
            .flatten()
    }

    fn from(script: &crate::script_hook::Script) -> Result<Option<Switches>, String> {
        use crate::route::Route;
        let (stops, what) = match &script.route {
            Route::Here => (
                vec![Stop {
                    name: "here".into(),
                    x: 0.0,
                    y: 0.0,
                    z: Height::Feet(0.0),
                    heading: None,
                    dwell: Some(0),
                }],
                "here",
            ),
            Route::Teleport(spot) => (vec![spot.stop.clone()], "teleport"),
            Route::Tour(file) => {
                let stops = file.read().and_then(|text| parse_tour(&text));
                (stops.map_err(|e| format!("{file}: {e}"))?, "tour")
            }
            Route::Downtown | Route::Flight(_) | Route::Scene(_) => return Ok(None),
            Route::Fly(never) => match *never {},
        };
        Ok(Some(Switches {
            stops,
            what,
            spin: if what == "teleport" { 0 } else { script.spin },
            look_down: script.look_down,
            stick: script.spin_stick.get(),
            aim: script.aim,
            wheel: script.weapon_wheel,
            clock: script.clock.map(|clock| (clock.hour, clock.minute)),
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Wait,
    Place(usize),
    Teleport {
        stop: usize,
        waited: u32,
        begun: bool,
        asked: u32,
        /// The machine's clock at the first ask.
        since: u128,
    },
    Fall {
        stop: usize,
        waited: u32,
        last: f32,
        still: u32,
        from: f32,
    },
    /// Arrived; standing still until the place has loaded, so the spin draws a loaded place.
    Load {
        stop: usize,
    },
    Dwell {
        stop: usize,
        waited: u32,
    },
    Done,
}

pub(crate) struct Machine {
    sw: Switches,
    ms: fn() -> u128,
    ready: u32,
    ticks: u64,
    phase: Phase,
    clock_set: bool,
    spin_from: Option<u128>,
    spin_turn: u32,
    aim_down: bool,
    leveled: bool,
    looked_down: bool,
    relevels: u128,
    us: fn() -> u64,
    pan: Option<Pan>,
    load: Option<Load>,
    replacing: bool,
    cost: Cost,
    /// Whether the last stop's leaving ends the route; a scene's step does not.
    ends: bool,
}

static MACHINE: Mutex<Option<Machine>> = Mutex::new(None);

static STICK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static TOURING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static STICK_Y: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LEFT_TRIGGER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static RIGHT_TRIGGER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LEFT_SHOULDER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TourPad {
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_shoulder: bool,
}

pub fn tour_stick() -> Option<f32> {
    tour_pad().map(|p| p.right_x)
}

pub fn tour_pad() -> Option<TourPad> {
    let bits = |a: &std::sync::atomic::AtomicU32| f32::from_bits(a.load(Ordering::Relaxed));
    TOURING.load(Ordering::Relaxed).then(|| TourPad {
        right_x: bits(&STICK),
        right_y: bits(&STICK_Y),
        left_trigger: bits(&LEFT_TRIGGER),
        right_trigger: bits(&RIGHT_TRIGGER),
        left_shoulder: LEFT_SHOULDER.load(Ordering::Relaxed),
    })
}

fn release_pad() {
    for a in [&STICK, &STICK_Y, &LEFT_TRIGGER, &RIGHT_TRIGGER] {
        a.store(0f32.to_bits(), Ordering::Relaxed);
    }
    LEFT_SHOULDER.store(false, Ordering::Relaxed);
}

pub(crate) fn start(sw: Switches) {
    crate::script_hook::process_ms();
    let stops: Vec<String> = sw.stops.iter().map(|s| s.name.clone()).collect();
    tracing::info!(
        "script {}: {} stop(s) [{}] from {AFTER_TICKS} ticks after the player ped is up for {READY_TICKS}",
        sw.what,
        stops.len(),
        stops.join(", "),
    );
    TOURING.store(matches!(sw.what, "tour" | "here") && sw.spin > 0, Ordering::Relaxed);
    *MACHINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Machine::new(sw));
}

pub(crate) fn wants_chain() -> bool {
    MACHINE.try_lock().is_ok_and(|m| {
        m.as_ref().is_some_and(|m| {
            matches!(m.phase, Phase::Place(_))
                || (m.phase == Phase::Wait && !m.sw.stops.is_empty())
        })
    })
}

pub(crate) fn tick(frame: u32, ped_exists: bool, world: &dyn World) {
    let Ok(mut machine) = MACHINE.try_lock() else {
        return;
    };
    if let Some(m) = machine.as_mut() {
        m.tick(frame, ped_exists, world);
    }
}

/// One turn of the camera at the default stick, without a stall.
pub const SPIN_TURN_MS: u32 = 11_300;
/// A frame longer than this pans the camera no further than one this long: after a stall the pan carries on from where it was, it does not jump ahead.
const PAN_STEP_MOST_US: u64 = 50_000;
/// Before a stop's spin the player stands still until the place has loaded: collision around the player, and
/// fewer than `LOAD_QUIET_UNSHOWN` reads of texture memory not yet shown in a `LOAD_WINDOW_MS` window;
/// never less than `LOAD_LEAST_MS`, never more than `LOAD_MOST_MS`.
const LOAD_LEAST_MS: u128 = 2_000;
const LOAD_MOST_MS: u128 = 20_000;
const LOAD_WINDOW_MS: u128 = 1_000;
const LOAD_QUIET_UNSHOWN: u64 = 100;

/// The camera's pan through a stop's spin, set from the tour each frame. The stick turned the camera only on frames
/// the title drew, so a stop that stalled ended short of its turn; the pan always turns as far as the stick would have
/// without a stall, at the stick's speed, and a stall only delays it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pan {
    /// Radians a microsecond, signed as the stick.
    rate: f64,
    /// Radians to turn.
    goal: f64,
    turned: f64,
    last_us: u64,
    started_us: u64,
    frames: u32,
    step_most_us: u64,
}

impl Pan {
    /// As far and as fast as the stick at `stick` turned the camera in `spin_ms` without a stall.
    fn new(stick: f32, spin_ms: u32, now_us: u64) -> Self {
        let per_us = std::f64::consts::TAU / (f64::from(SPIN_TURN_MS) * 1000.0);
        let rate = per_us * f64::from(stick) / f64::from(SpinStick::default().get());
        Pan {
            rate,
            goal: rate.abs() * f64::from(spin_ms) * 1000.0,
            turned: 0.0,
            last_us: now_us,
            started_us: now_us,
            frames: 0,
            step_most_us: 0,
        }
    }

    fn done(&self) -> bool {
        self.turned >= self.goal
    }

    /// Moves the pan on to `now_us` and gives the camera's heading relative to the player, radians in (-pi, pi].
    fn step(&mut self, now_us: u64) -> f32 {
        let since = now_us.saturating_sub(self.last_us);
        self.last_us = now_us;
        self.frames += 1;
        self.step_most_us = self.step_most_us.max(since);
        self.turned =
            (self.turned + self.rate.abs() * since.min(PAN_STEP_MOST_US) as f64).min(self.goal);
        self.heading()
    }

    /// Headings turn counter-clockwise; the stick pushed right turned the camera clockwise.
    fn heading(&self) -> f32 {
        use std::f64::consts::{PI, TAU};
        let a = (-self.rate.signum() * self.turned).rem_euclid(TAU);
        (if a > PI { a - TAU } else { a }) as f32
    }

    /// How far the pan has come, in the stick's milliseconds, for the spin's turn lines.
    fn as_ms(&self) -> u128 {
        if self.rate == 0.0 {
            return 0;
        }
        (self.turned / self.rate.abs() / 1000.0).round() as u128
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loaded {
    Waiting,
    Ready,
    TimedOut,
}

/// The wait at a stop for the place to load.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Load {
    from_ms: u128,
    window_ms: u128,
    window_unshown: Option<u64>,
    /// Reads of unshown texture memory in the last closed window.
    last: Option<u64>,
    windows: u32,
    frames: u32,
}

impl Load {
    fn new(now_ms: u128, unshown: Option<u64>) -> Self {
        Load {
            from_ms: now_ms,
            window_ms: now_ms,
            window_unshown: unshown,
            last: None,
            windows: 0,
            frames: 0,
        }
    }

    /// One frame of the wait. Gives the reads of the window that closed on this frame (`Some(None)` when the
    /// count is unknown), and whether the place has loaded. Without the count, collision and the least wait decide.
    fn tick(
        &mut self,
        now_ms: u128,
        unshown: Option<u64>,
        collision: bool,
    ) -> (Option<Option<u64>>, Loaded) {
        self.frames += 1;
        let mut closed = None;
        if now_ms.saturating_sub(self.window_ms) >= LOAD_WINDOW_MS {
            let reads = unshown
                .zip(self.window_unshown)
                .map(|(now, was)| now.saturating_sub(was));
            closed = Some(reads);
            self.last = reads;
            self.windows += 1;
            self.window_ms = now_ms;
            self.window_unshown = unshown;
        }
        let quiet = unshown.is_none()
            || (self.windows > 0 && self.last.is_some_and(|n| n < LOAD_QUIET_UNSHOWN));
        let waited = now_ms.saturating_sub(self.from_ms);
        let verdict = if waited >= LOAD_LEAST_MS && collision && quiet {
            Loaded::Ready
        } else if waited >= LOAD_MOST_MS {
            Loaded::TimedOut
        } else {
            Loaded::Waiting
        };
        (closed, verdict)
    }
}

/// The time of the tour's own calls into the title over a stop's wait and spin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Cost {
    total_us: u64,
    most_us: u64,
    calls: u32,
}
fn checkpoint(stop: usize, name: &str, step: RouteStep) {
    if step == RouteStep::Going {
        pengvin_probe::name(u32::from(Checkpoint::CODE), stop as u64, name);
    }
    pengvin_probe::emit!(Checkpoint { id: stop as u64, step });
}

fn at(p: [f32; 3]) -> String {
    format!("x={:.3} y={:.3} z={:.3}", p[0], p[1], p[2])
}

impl Machine {
    pub(crate) fn new(sw: Switches) -> Machine {
        Machine {
            sw,
            ms: crate::script_hook::process_ms,
            ready: 0,
            ticks: 0,
            phase: Phase::Wait,
            clock_set: false,
            spin_from: None,
            spin_turn: 0,
            aim_down: false,
            leveled: false,
            looked_down: false,
            relevels: 0,
            us: || crate::script_hook::process_us() as u64,
            pan: None,
            load: None,
            replacing: false,
            cost: Cost::default(),
            ends: true,
        }
    }

    /// One `go` of a scene: the player placed at once (the scene waited for the world), the clock left to the
    /// scene, and done once the place has loaded, without ending the route. `ms` is the scene's clock.
    pub(crate) fn go(stop: Stop, ms: fn() -> u128) -> Machine {
        let sw = Switches {
            stops: vec![Stop { dwell: Some(0), ..stop }],
            what: "scene",
            spin: 0,
            stick: 0.0,
            aim: Aim::Off,
            wheel: None,
            look_down: 0,
            clock: None,
        };
        Machine {
            ready: READY_TICKS,
            phase: Phase::Place(0),
            clock_set: true,
            ends: false,
            ms,
            ..Machine::new(sw)
        }
    }

    /// Arrived and loaded, or lost on the way (the route then says so).
    pub(crate) fn finished(&self) -> bool {
        self.phase == Phase::Done
    }

    fn label(&self, stop: usize) -> String {
        if self.sw.what == "teleport" {
            "script teleport:".into()
        } else if self.sw.what == "scene" {
            format!("script scene: go {}:", self.sw.stops[stop].name)
        } else {
            format!(
                "script tour: stop {}/{} {}:",
                stop + 1,
                self.sw.stops.len(),
                self.sw.stops[stop].name
            )
        }
    }

    /// The spin pans the camera from here unless the stop aims: aiming turns the player with the camera, so the stick turns it there.
    fn pans(&self) -> bool {
        self.sw.spin > 0 && self.sw.aim == Aim::Off
    }

    /// Runs one of the tour's own calls into the title and counts its time, for the stop's line of added work.
    fn timed<R>(&mut self, call: impl FnOnce() -> R) -> R {
        let from = (self.us)();
        let r = call();
        let took = (self.us)().saturating_sub(from);
        self.cost.total_us += took;
        self.cost.most_us = self.cost.most_us.max(took);
        self.cost.calls += 1;
        r
    }

    fn set_clock_once(&mut self, frame: u32, world: &dyn World) {
        if self.clock_set {
            return;
        }
        self.clock_set = true;
        let (h, m) = world.clock();
        if let Some((sh, sm)) = self.sw.clock {
            world.set_clock(sh, sm);
            let (nh, nm) = world.clock();
            tracing::info!(
                "script {}: clock was {h:02}:{m:02} at the first arrival; set to {sh:02}:{sm:02}, reads {nh:02}:{nm:02}, {}",
                self.sw.what,
                stamp(frame)
            );
        } else {
            tracing::info!(
                "script {}: clock {h:02}:{m:02} at the first arrival, {}",
                self.sw.what,
                stamp(frame)
            );
        }
    }

    fn fixed_pan(&self, i: usize) -> bool {
        self.sw.what == "tour" && self.pans() && matches!(self.sw.stops[i].z, Height::Feet(_))
    }

    fn check_pan(&mut self, i: usize, p: [f32; 3]) -> bool {
        let stop = &self.sw.stops[i];
        if !self.fixed_pan(i) || (p[0] - stop.x).hypot(p[1] - stop.y) <= ARRIVE_M {
            return true;
        }
        release_pad();
        self.pan = None;
        self.spin_from = None;
        if self.replacing {
            TOURING.store(false, Ordering::Relaxed);
            self.phase = Phase::Done;
            crate::route::lost(format_args!("{} the player moved away to {}", self.label(i), at(p)));
        } else {
            tracing::info!("{} the player moved to {}; placing again", self.label(i), at(p));
            self.replacing = true;
            self.phase = Phase::Place(i);
        }
        false
    }

    fn advance_spin_turns(&mut self, stop: usize, frame: u32, spin_ms: u128) {
        let total = self.sw.spin / SPIN_TURN_MS;
        if total == 0 {
            return;
        }
        if self.spin_turn == 0 {
            self.spin_turn = 1;
            tracing::info!("{} spin turn 1/{total}, {}", self.label(stop), stamp(frame));
        }
        let turn_ms = u128::from(SPIN_TURN_MS);
        while self.spin_turn <= total && spin_ms >= u128::from(self.spin_turn) * turn_ms {
            let done = self.spin_turn;
            tracing::info!(
                "{} spin turn {done}/{total} done, {}",
                self.label(stop),
                stamp(frame)
            );
            self.spin_turn += 1;
            if done < total {
                tracing::info!(
                    "{} spin turn {}/{total}, {}",
                    self.label(stop),
                    done + 1,
                    stamp(frame)
                );
            }
        }
    }

    pub(crate) fn tick(&mut self, frame: u32, ped_exists: bool, world: &dyn World) {
        if !ped_exists {
            if self.ready >= READY_TICKS {
                tracing::info!(
                    "script {}: the player ped is gone, {}; waiting for it again",
                    self.sw.what,
                    stamp(frame)
                );
            }
            self.ready = 0;
            return;
        }
        self.ready = self.ready.saturating_add(1);
        if self.ready < READY_TICKS {
            return;
        }
        if self.ready == READY_TICKS {
            tracing::info!(
                "script {}: the player ped is up, {}",
                self.sw.what,
                stamp(frame)
            );
        }
        self.ticks += 1;
        self.step(frame, world);
    }

    fn step(&mut self, frame: u32, world: &dyn World) {
        match self.phase {
            Phase::Wait => {
                if self.sw.stops.is_empty() || self.ticks < u64::from(AFTER_TICKS) {
                    return;
                }
                world.max_wanted_level(0);
                tracing::info!(
                    "script {}: before the first stop: maximum wanted level 0, {}",
                    self.sw.what,
                    stamp(frame)
                );
                self.phase = if self.sw.what == "here" {
                    Phase::Load { stop: 0 }
                } else {
                    Phase::Place(0)
                };
                self.step(frame, world);
            }
            Phase::Place(i) => {
                let stop = &self.sw.stops[i];
                checkpoint(i, &stop.name, RouteStep::Going);
                tracing::info!(
                    "{} placing, {}; title chain {}",
                    self.label(i),
                    stamp(frame),
                    crate::script_hook::chain()
                );
                let ped = world.player();
                let z = match stop.z {
                    Height::Feet(z) => z,
                    Height::Air(h) => h.unwrap_or(AIR_M),
                };
                let place = [stop.x, stop.y, z];
                world.invincible(ped, true);
                world.start_teleport(place, stop.heading.unwrap_or(0.0).to_radians());
                tracing::info!(
                    "{} teleport started to {} heading={:?}, {}",
                    self.label(i),
                    at(place),
                    stop.heading,
                    stamp(frame)
                );
                self.phase = Phase::Teleport {
                    stop: i,
                    waited: 0,
                    begun: false,
                    asked: 0,
                    since: (self.ms)(),
                };
            }
            Phase::Teleport {
                stop: i,
                waited,
                begun,
                asked: asked_at,
                since,
            } => {
                let waited = waited + 1;
                let active = world.teleport_active();
                let begun = begun || active;
                let stop = &self.sw.stops[i];
                let z = match stop.z {
                    Height::Feet(z) => z,
                    Height::Air(h) => h.unwrap_or(AIR_M),
                };
                let asked = [stop.x, stop.y, z];
                let p = world.coords(world.player());
                let away = (p[0] - asked[0]).hypot(p[1] - asked[1]);
                self.phase = Phase::Teleport {
                    stop: i,
                    waited,
                    begun,
                    asked: asked_at,
                    since,
                };
                if waited < 3 {
                    return;
                }
                let elapsed = (self.ms)().saturating_sub(since);
                let waiting = elapsed < TELEPORT_WAIT_MS;
                let there = away <= ARRIVE_M;
                // Under way, the player is at the place for a few ticks and then put back, so a place reached meanwhile is not an arrival.
                if active && waiting {
                    return;
                }
                if there {
                    let why = if active {
                        world.stop_teleport();
                        "still active: stopped"
                    } else if begun {
                        "the engine's teleport ended"
                    } else {
                        "it never began"
                    };
                    let done = world.teleport_done();
                    match stop.z {
                        Height::Feet(_) => {
                            let stays = stop
                                .dwell
                                .map_or_else(|| "stays".to_owned(), |d| format!("stays {d} ticks"));
                            tracing::info!(
                                "{} arrived after {waited} ticks ({why}; update says done {done}) at {}; {stays}, {}",
                                self.label(i),
                                at(p),
                                stamp(frame)
                            );
                            self.phase = Phase::Load { stop: i };
                        }
                        Height::Air(h) => {
                            tracing::info!(
                                "{} let go after {waited} ticks ({why}) at {}, {}",
                                self.label(i),
                                at(p),
                                stamp(frame)
                            );
                            let from = h.unwrap_or(AIR_M);
                            self.phase = Phase::Fall {
                                stop: i,
                                waited: 0,
                                last: p[2],
                                still: 0,
                                from,
                            };
                        }
                    }
                    return;
                }
                if waiting {
                    if waited - asked_at >= TELEPORT_RETRY_TICKS {
                        tracing::warn!(
                            "{} not at the stop after {waited} ticks ({}): at {} asked {}; asking the engine's teleport again, {}",
                            self.label(i),
                            if begun {
                                "the engine's teleport ended away"
                            } else {
                                "it never began"
                            },
                            at(p),
                            at(asked),
                            stamp(frame)
                        );
                        let heading = stop.heading.unwrap_or(0.0).to_radians();
                        world.start_teleport(asked, heading);
                        self.phase = Phase::Teleport {
                            stop: i,
                            waited,
                            begun,
                            asked: waited,
                            since,
                        };
                    }
                    return;
                }
                if active {
                    world.stop_teleport();
                }
                tracing::warn!(
                    "{} did not arrive after {waited} ticks, {elapsed} ms ({}): at {} asked {}; the tour stops here, did not arrive, {}",
                    self.label(i),
                    if begun {
                        "it began and ended away"
                    } else {
                        "it never began"
                    },
                    at(p),
                    at(asked),
                    stamp(frame)
                );
                crate::route::lost(format_args!("{} did not arrive", self.label(i)));
                self.phase = Phase::Done;
            }
            Phase::Fall {
                stop: i,
                waited,
                last,
                still,
                from,
            } => {
                let waited = waited + 1;
                let ped = world.player();
                let p = world.coords(ped);
                let still = if (p[2] - last).abs() < 0.02 {
                    still + 1
                } else {
                    0
                };
                self.phase = Phase::Fall {
                    stop: i,
                    waited,
                    last: p[2],
                    still,
                    from,
                };
                if still >= STILL_TICKS && p[2] > from - 2.0 {
                    tracing::warn!(
                        "{} HELD in the air at {} for {still} ticks (no world under it?); on to the next stop, {}",
                        self.label(i),
                        at(p),
                        stamp(frame)
                    );
                    self.phase = Phase::Dwell { stop: i, waited: 1 };
                    return;
                }
                if waited.is_multiple_of(30) {
                    world.request_collision(p);
                }
                let ended = if still >= STILL_TICKS {
                    Some(format!(
                        "settled after {waited} ticks at {} (feet about z={:.3} if standing)",
                        at(p),
                        p[2] - MIDDLE
                    ))
                } else if p[2] < FELL_THROUGH {
                    Some(format!("FELL THROUGH: at {} after {waited} ticks", at(p)))
                } else if waited >= FALL_MAX {
                    Some(format!("NOT settled after {waited} ticks, at {}", at(p)))
                } else {
                    None
                };
                if let Some(line) = ended {
                    let stays = self.sw.stops[i]
                        .dwell
                        .map_or_else(|| "stays".to_owned(), |d| format!("stays {d} ticks"));
                    tracing::info!("{} {line}; {stays}, {}", self.label(i), stamp(frame));
                    self.phase = Phase::Load { stop: i };
                }
            }
            Phase::Load { stop: i } => {
                let now = (self.ms)();
                let Some(mut load) = self.load else {
                    self.set_clock_once(frame, world);
                    self.cost = Cost::default();
                    if self.pans() {
                        self.timed(|| world.cam_relative(0.0, AIM_PITCH));
                    }
                    let unshown = self.timed(|| world.unshown());
                    self.load = Some(Load::new(now, unshown));
                    tracing::info!(
                        "{} waits for the place to load: collision, under {LOAD_QUIET_UNSHOWN} reads of unshown texture memory in {LOAD_WINDOW_MS} ms, \
                         {LOAD_LEAST_MS} to {LOAD_MOST_MS} ms, {}",
                        self.label(i),
                        stamp(frame)
                    );
                    return;
                };
                let collision = self.timed(|| world.collision_loaded());
                let unshown = self.timed(|| world.unshown());
                let (closed, verdict) = load.tick(now, unshown, collision);
                if let Some(reads) = closed {
                    tracing::info!(
                        "{} loading: {} reads of unshown texture memory in the last window, collision {}, {}",
                        self.label(i),
                        reads.map_or_else(|| "?".to_owned(), |n| n.to_string()),
                        if collision { "loaded" } else { "not loaded" },
                        stamp(frame)
                    );
                }
                self.load = Some(load);
                let done = match verdict {
                    Loaded::Waiting => return,
                    Loaded::Ready => "loaded",
                    Loaded::TimedOut => "NOT loaded",
                };
                tracing::info!(
                    "{} {done} after {} ms over {} frames (collision {}, last window {} reads of unshown texture memory), {}",
                    self.label(i),
                    now.saturating_sub(load.from_ms),
                    load.frames,
                    if collision { "loaded" } else { "not loaded" },
                    load.last.map_or_else(|| "?".to_owned(), |n| n.to_string()),
                    stamp(frame)
                );
                self.load = None;
                if self.fixed_pan(i) && !self.check_pan(i, world.coords(world.player())) {
                    return;
                }
                checkpoint(i, &self.sw.stops[i].name, RouteStep::Arrived);
                self.phase = Phase::Dwell { stop: i, waited: 0 };
            }
            Phase::Dwell { stop: i, waited } => {
                let waited = waited + 1;
                self.phase = Phase::Dwell { stop: i, waited };
                if self.fixed_pan(i) && waited.is_multiple_of(60) && self.spin_from.is_some() {
                    let p = self.timed(|| world.coords(world.player()));
                    if !self.check_pan(i, p) {
                        return;
                    }
                }
                let wheel_ms = if self.sw.wheel.is_none() { 0 } else { wheel_lead(i) + WHEEL_MS };
                let look_ms = u128::from(self.sw.look_down);
                let look_all = if look_ms > 0 { look_ms + LOOK_LEVEL_MS } else { 0 };
                if waited == 1 && (self.sw.spin > 0 || look_ms > 0) {
                    self.pan = None;
                    self.spin_from = Some((self.ms)());
                    self.spin_turn = 0;
                    self.aim_down = false;
                    self.leveled = false;
                    self.looked_down = false;
                    self.relevels = 0;
                    tracing::info!(
                        "{} {} {} for {} ms{}{}{}, {}",
                        self.label(i),
                        if self.pans() {
                            "pans the camera as the right stick at"
                        } else {
                            "holds the right stick at"
                        },
                        self.sw.stick,
                        self.sw.spin,
                        self.sw.wheel.map_or(String::new(), |w| {
                            let (x, y) = w.at(i);
                            format!(" after {wheel_ms} ms on the weapon wheel at ({x:.2}, {y:.2})")
                        }),
                        if look_ms > 0 { format!(" and {look_ms} ms looking at the ground, {LOOK_LEVEL_MS} ms level") } else { String::new() },
                        match self.sw.aim {
                            Aim::Off => "",
                            Aim::Steady => ", aiming and firing",
                            Aim::Random => ", aiming and firing on and off",
                        },
                        stamp(frame)
                    );
                }
                let elapsed = self.spin_from.map(|from| (self.ms)().saturating_sub(from));
                let pans = self.pans();
                let spinning = elapsed.is_some_and(|e| {
                    if e < wheel_ms + look_all || !pans {
                        e < wheel_ms + look_all + u128::from(self.sw.spin)
                    } else {
                        !self.pan.is_some_and(|p| p.done())
                    }
                });
                if let Some(e) = elapsed.filter(|_| spinning) {
                    if e < wheel_ms {
                        let (x, y) = self.sw.wheel.map_or((0.0, 0.0), |w| w.at(i));
                        let step = e.saturating_sub(wheel_lead(i));
                        let pointing = e >= wheel_lead(i) && (WHEEL_OPEN_MS..WHEEL_LET_GO_MS).contains(&step);
                        LEFT_SHOULDER.store(step < WHEEL_PICK_MS, Ordering::Relaxed);
                        STICK.store(if pointing { x } else { 0.0 }.to_bits(), Ordering::Relaxed);
                        STICK_Y.store(if pointing { y } else { 0.0 }.to_bits(), Ordering::Relaxed);
                    } else if e < wheel_ms + look_ms {
                        LEFT_SHOULDER.store(false, Ordering::Relaxed);
                        STICK.store(0f32.to_bits(), Ordering::Relaxed);
                        STICK_Y.store(0f32.to_bits(), Ordering::Relaxed);
                        LEFT_TRIGGER.store(0f32.to_bits(), Ordering::Relaxed);
                        RIGHT_TRIGGER.store(0f32.to_bits(), Ordering::Relaxed);
                        if !self.looked_down {
                            self.looked_down = true;
                            world.cam_relative(0.0, LOOK_DOWN_PITCH);
                            tracing::info!("{} looks at the ground for {look_ms} ms, {}", self.label(i), stamp(frame));
                        }
                    } else if e < wheel_ms + look_all {
                        if !self.leveled {
                            self.leveled = true;
                            tracing::info!("{} looks straight again, {}", self.label(i), stamp(frame));
                        }
                        let due = (e - wheel_ms - look_ms) / RELEVEL_EVERY_MS + 1;
                        if self.relevels < due {
                            self.relevels = due;
                            world.cam_relative(0.0, AIM_PITCH);
                        }
                    } else if pans {
                        LEFT_SHOULDER.store(false, Ordering::Relaxed);
                        STICK_Y.store(0f32.to_bits(), Ordering::Relaxed);
                        STICK.store(0f32.to_bits(), Ordering::Relaxed);
                        let now = (self.us)();
                        let (stick, spin) = (self.sw.stick, self.sw.spin);
                        let pan = self.pan.get_or_insert_with(|| Pan::new(stick, spin, now));
                        let heading = pan.step(now);
                        let spin_ms = pan.as_ms();
                        self.timed(|| world.cam_relative(heading, AIM_PITCH));
                        self.advance_spin_turns(i, frame, spin_ms);
                    } else {
                        LEFT_SHOULDER.store(false, Ordering::Relaxed);
                        STICK_Y.store(0f32.to_bits(), Ordering::Relaxed);
                        STICK.store(self.sw.stick.to_bits(), Ordering::Relaxed);
                        let spin_ms = e - wheel_ms - look_all;
                        self.advance_spin_turns(i, frame, spin_ms);
                        if self.sw.aim != Aim::Off {
                            if !self.leveled {
                                self.leveled = true;
                                world.cam_relative(0.0, AIM_PITCH);
                                tracing::info!("{} levels the camera before aiming, {}", self.label(i), stamp(frame));
                            }
                            let aimed = e - wheel_ms - look_all;
                            let (aiming, into, dx) = match self.sw.aim {
                                Aim::Random => random_aim(i, aimed),
                                _ => (true, aimed, 0.0),
                            };
                            if self.sw.aim == Aim::Random {
                                STICK.store((self.sw.stick + dx).clamp(-1.0, 1.0).to_bits(), Ordering::Relaxed);
                            }
                            if aiming && !self.aim_down {
                                tracing::info!("{} aims, {}", self.label(i), stamp(frame));
                            }
                            self.aim_down = aiming;
                            let fire = aiming && into % AIM_EVERY_MS < FIRE_MS;
                            LEFT_TRIGGER.store(if aiming { 1f32 } else { 0f32 }.to_bits(), Ordering::Relaxed);
                            RIGHT_TRIGGER.store(if fire { 1f32 } else { 0f32 }.to_bits(), Ordering::Relaxed);
                        }
                    }
                }
                if !spinning && self.spin_from.take().is_some() {
                    self.advance_spin_turns(i, frame, u128::from(self.sw.spin));
                    if let Some(pan) = self.pan.take() {
                        tracing::info!(
                            "{} pan: {:.1} degrees in {} ms over {} frames, longest frame {} ms (a frame counts at most {} ms); \
                             added work {} us in {} calls, most {} us in one, {}",
                            self.label(i),
                            pan.turned.to_degrees(),
                            ((self.us)().saturating_sub(pan.started_us)) / 1000,
                            pan.frames,
                            pan.step_most_us / 1000,
                            PAN_STEP_MOST_US / 1000,
                            self.cost.total_us,
                            self.cost.calls,
                            self.cost.most_us,
                            stamp(frame)
                        );
                    }
                    if self.sw.spin > 0 {
                        tracing::info!("{} spin ended, {}", self.label(i), stamp(frame));
                    }
                    if self.looked_down && !self.leveled {
                        self.leveled = true;
                        world.cam_relative(0.0, AIM_PITCH);
                        tracing::info!("{} looks straight again, {}", self.label(i), stamp(frame));
                    }
                    release_pad();
                }
                let Some(dwell) = self.sw.stops[i].dwell else {
                    if waited.is_multiple_of(1800) {
                        let p = world.coords(world.player());
                        tracing::info!(
                            "{} still at {} after {waited} ticks, {}",
                            self.label(i),
                            at(p),
                            stamp(frame)
                        );
                    }
                    return;
                };
                if waited < dwell || spinning {
                    return;
                }
                let p = world.coords(world.player());
                if !self.ends {
                    tracing::info!("{} there at {}, {}", self.label(i), at(p), stamp(frame));
                    self.phase = Phase::Done;
                    return;
                }
                stretch_end();
                tracing::info!("{} leaves at {}, {}", self.label(i), at(p), stamp(frame));
                if !self.check_pan(i, p) {
                    return;
                }
                self.replacing = false;
                checkpoint(i, &self.sw.stops[i].name, RouteStep::Left);
                let next = i + 1;
                self.phase = if next < self.sw.stops.len() {
                    Phase::Place(next)
                } else {
                    tracing::info!("script {}: done, {}", self.sw.what, stamp(frame));
                    release_pad();
                    TOURING.store(false, Ordering::Relaxed);
                    crate::route::ended(crate::route::End::Done);
                    Phase::Done
                };
            }
            Phase::Done => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::f64::consts::TAU;

    thread_local! {
        static TOUR_US: Cell<u64> = const { Cell::new(0) };
    }

    const FRAME_US: u64 = 33_000;
    /// The pad is one per process: the stop tests take turns with it.
    static PAD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn step_rad() -> f64 {
        TAU / (f64::from(SPIN_TURN_MS) * 1000.0)
    }

    #[test]
    fn the_pan_turns_once_around_at_steady_frames() {
        let mut pan = Pan::new(0.7, SPIN_TURN_MS, 0);
        let mut now = 0;
        while !pan.done() {
            now += FRAME_US;
            pan.step(now);
        }
        assert!((pan.turned - TAU).abs() < 1e-9, "turned {}", pan.turned);
        assert_eq!(pan.as_ms(), u128::from(SPIN_TURN_MS));
        // 11.3 s of 33 ms frames: the stick's time, no longer.
        assert_eq!(pan.frames, 343);
    }

    #[test]
    fn a_stall_delays_the_pan_and_never_jumps_it_or_cuts_it_short() {
        let mut pan = Pan::new(0.7, SPIN_TURN_MS, 0);
        let mut now = 0;
        let mut last = 0.0;
        let mut n = 0;
        while !pan.done() {
            n += 1;
            now += if n == 50 || n == 120 {
                2_000_000
            } else {
                FRAME_US
            };
            pan.step(now);
            let moved = pan.turned - last;
            assert!(moved >= 0.0, "the pan went back");
            assert!(
                moved <= step_rad() * PAN_STEP_MOST_US as f64 + 1e-12,
                "jumped {moved} rad on frame {n}"
            );
            last = pan.turned;
        }
        assert!((pan.turned - TAU).abs() < 1e-9);
        assert_eq!(pan.step_most_us, 2_000_000);
        // Each 2 s stall counts as 50 ms, so the turn ends later than the steady one, not sooner.
        assert!(now > 343 * FRAME_US + 3_900_000, "ended at {now} us");
    }

    #[test]
    fn the_pan_goes_the_sticks_way_and_wraps() {
        let mut right = Pan::new(0.7, SPIN_TURN_MS, 0);
        let mut left = Pan::new(-0.7, SPIN_TURN_MS, 0);
        assert!(right.step(FRAME_US) < 0.0);
        assert!(left.step(FRAME_US) > 0.0);
        let mut half = Pan::new(0.7, SPIN_TURN_MS, 0);
        half.step(u64::from(SPIN_TURN_MS) * 1000 / 2 + 10_000);
        let h = f64::from(half.heading());
        assert!(
            h > -std::f64::consts::PI && h <= std::f64::consts::PI,
            "{h}"
        );
    }

    #[test]
    fn the_pan_goes_as_far_as_the_stick_did_in_the_spin() {
        let long = Pan::new(0.7, 60_000, 0);
        assert!((long.goal - TAU * 60_000.0 / f64::from(SPIN_TURN_MS)).abs() < 1e-9);
        let slow = Pan::new(0.35, SPIN_TURN_MS, 0);
        assert!((slow.goal - TAU / 2.0).abs() < 1e-9);
        let still = Pan::new(0.0, SPIN_TURN_MS, 0);
        assert!(still.done());
        assert_eq!(still.as_ms(), 0);
    }

    #[test]
    fn the_wait_ends_on_collision_and_a_quiet_window_not_before_the_least() {
        let mut load = Load::new(0, Some(1_000));
        assert_eq!(load.tick(500, Some(1_010), true).1, Loaded::Waiting);
        let (closed, verdict) = load.tick(1_000, Some(1_020), true);
        assert_eq!(closed, Some(Some(20)));
        // Quiet and loaded, but under the least wait.
        assert_eq!(verdict, Loaded::Waiting);
        assert_eq!(load.tick(1_999, Some(1_030), true).1, Loaded::Waiting);
        assert_eq!(load.tick(2_000, Some(1_030), true).1, Loaded::Ready);
    }

    #[test]
    fn the_wait_holds_while_textures_still_stream() {
        let mut load = Load::new(0, Some(0));
        let mut count = 0;
        let mut ms = 0;
        let ready_at = loop {
            ms += 33;
            // 1,000 reads a second for 5 s, then 10.
            count += if ms < 5_000 { 33 } else { 1 };
            if load.tick(ms, Some(count), true).1 == Loaded::Ready {
                break ms;
            }
            assert!(ms < LOAD_MOST_MS, "never ready");
        };
        assert!(ready_at >= 6_000, "ready at {ready_at} ms while still busy");
    }

    #[test]
    fn the_wait_gives_up_without_collision() {
        let mut load = Load::new(0, Some(0));
        let mut ms = 0;
        let verdict = loop {
            ms += 33;
            match load.tick(ms, Some(0), false).1 {
                Loaded::Waiting => {}
                v => break v,
            }
        };
        assert_eq!(verdict, Loaded::TimedOut);
        assert!((LOAD_MOST_MS..LOAD_MOST_MS + 33).contains(&ms));
    }

    #[test]
    fn without_the_count_collision_and_the_least_wait_decide() {
        let mut load = Load::new(0, None);
        assert_eq!(load.tick(1_000, None, true), (Some(None), Loaded::Waiting));
        assert_eq!(load.tick(2_000, None, true).1, Loaded::Ready);
    }

    #[derive(Default)]
    struct Fake {
        cams: RefCell<Vec<(u64, f32, f32)>>,
        collision: Cell<bool>,
        unshown: Cell<u64>,
    }

    impl World for Fake {
        fn player(&self) -> Ped {
            [1, 0]
        }
        fn coords(&self, _ped: Ped) -> [f32; 3] {
            [0.0, 0.0, 1.0]
        }
        fn freeze(&self, _ped: Ped, _on: bool) {}
        fn request_collision(&self, _at: [f32; 3]) {}
        fn max_wanted_level(&self, _level: i32) {}
        fn invincible(&self, _ped: Ped, _on: bool) {}
        fn cam_relative(&self, heading: f32, pitch: f32) {
            self.cams
                .borrow_mut()
                .push((TOUR_US.with(Cell::get), heading, pitch));
        }
        fn collision_loaded(&self) -> bool {
            self.collision.get()
        }
        fn unshown(&self) -> Option<u64> {
            Some(self.unshown.get())
        }
    }

    fn here(aim: Aim) -> Machine {
        let stop = Stop {
            name: "here".into(),
            x: 0.0,
            y: 0.0,
            z: Height::Feet(0.0),
            heading: None,
            dwell: Some(1),
        };
        let sw = Switches {
            stops: vec![stop],
            what: "here",
            spin: SPIN_TURN_MS,
            stick: 0.7,
            aim,
            wheel: None,
            look_down: 0,
            clock: None,
        };
        let mut m = Machine::new(sw);
        m.ms = || u128::from(TOUR_US.with(Cell::get) / 1000);
        m.us = || TOUR_US.with(Cell::get);
        m
    }

    #[test]
    fn a_stop_waits_for_loading_then_pans_once_around_without_the_stick() {
        let _pad = PAD.lock().unwrap_or_else(|e| e.into_inner());
        TOUR_US.with(|c| c.set(0));
        let world = Fake::default();
        let mut m = here(Aim::Off);
        let mut loaded_at = None;
        let mut frame = 0;
        while m.phase != Phase::Done {
            frame += 1;
            assert!(frame < 20_000, "the stop never ended");
            let now = TOUR_US.with(Cell::get);
            // Collision after 3 s of the wait, textures streaming for 4 s.
            if let Some(load) = m.load {
                let since = now / 1000 - load.from_ms as u64;
                world.collision.set(since >= 3_000);
                world
                    .unshown
                    .set(world.unshown.get() + if since < 4_000 { 50 } else { 1 });
            }
            if loaded_at.is_none() && matches!(m.phase, Phase::Dwell { .. }) {
                loaded_at = Some(now);
            }
            m.tick(frame, true, &world);
            if matches!(m.phase, Phase::Dwell { .. }) {
                assert_eq!(
                    STICK.load(Ordering::Relaxed),
                    0f32.to_bits(),
                    "the stick was held"
                );
            }
            // One stall of 1.5 s in the middle of the spin.
            let stall = m.pan.is_some_and(|p| p.frames == 150);
            TOUR_US.with(|c| c.set(now + if stall { 1_500_000 } else { FRAME_US }));
        }
        let loaded_at = loaded_at.expect("never loaded");
        let cams = world.cams.borrow();
        let (before, during): (Vec<&(u64, f32, f32)>, Vec<_>) =
            cams.iter().partition(|c| c.0 < loaded_at);
        // Before the spin: only the one level of the camera at arrival.
        assert_eq!(before.len(), 1, "{before:?}");
        assert_eq!((before[0].1, before[0].2), (0.0, AIM_PITCH));
        // The wait: at least the quiet window after 4 s of streaming, before any pan.
        assert!(loaded_at >= 5_000_000, "loaded at {loaded_at} us");
        let mut turned = 0.0;
        for w in during.windows(2) {
            let d = (f64::from(w[0].1) - f64::from(w[1].1)).rem_euclid(TAU);
            assert!(
                d <= step_rad() * PAN_STEP_MOST_US as f64 + 1e-5,
                "jumped {d} rad"
            );
            turned += d;
        }
        assert!((turned - TAU).abs() < 1e-3, "turned {turned} rad");
    }

    #[test]
    fn an_aiming_stop_still_turns_with_the_stick() {
        let _pad = PAD.lock().unwrap_or_else(|e| e.into_inner());
        TOUR_US.with(|c| c.set(0));
        let world = Fake::default();
        world.collision.set(true);
        let mut m = here(Aim::Steady);
        let mut held = false;
        for frame in 1..2_000 {
            m.tick(frame, true, &world);
            held |= STICK.load(Ordering::Relaxed) == 0.7f32.to_bits();
            TOUR_US.with(|c| c.set(c.get() + FRAME_US));
        }
        assert!(held);
        assert!(m.pan.is_none());
    }

    /// An engine teleport that stays active and never moves the player.
    struct Away;

    impl World for Away {
        fn player(&self) -> Ped {
            [1, 2]
        }
        fn coords(&self, _: Ped) -> [f32; 3] {
            [0.0; 3]
        }
        fn freeze(&self, _: Ped, _: bool) {}
        fn request_collision(&self, _: [f32; 3]) {}
        fn max_wanted_level(&self, _: i32) {}
        fn invincible(&self, _: Ped, _: bool) {}
        fn teleport_active(&self) -> bool {
            true
        }
    }

    /// The phase after `ticks` ticks of a teleport to one stop, `ms_per_tick` apart on the machine's clock.
    fn teleport_after(ms_per_tick: u128, ticks: u32) -> Phase {
        let sw = Switches {
            stops: parse_tour("a 100 200 30 - 0\n").unwrap(),
            what: "tour",
            spin: 0,
            stick: 0.5,
            aim: Aim::Off,
            wheel: None,
            look_down: 0,
            clock: None,
        };
        let mut m = Machine::new(sw);
        m.ms = || u128::from(TOUR_US.with(Cell::get) / 1000);
        m.us = || TOUR_US.with(Cell::get);
        m.ready = READY_TICKS;
        m.phase = Phase::Place(0);
        for frame in 0..ticks {
            TOUR_US.with(|us| us.set(u64::from(frame) * u64::try_from(ms_per_tick).unwrap() * 1000));
            m.tick(frame, true, &Away);
        }
        m.phase
    }

    #[test]
    fn the_teleport_deadline_is_independent_of_tick_rate() {
        let cases = [
            (10, 4_501, false),
            (10, 6_000, false),
            (10, 6_001, true),
            (100, 600, false),
            (100, 601, true),
        ];
        for (ms_per_tick, ticks, ended) in cases {
            let phase = teleport_after(ms_per_tick, ticks);
            assert_eq!(phase == Phase::Done, ended, "{ms_per_tick} ms x {ticks}: {phase:?}");
            assert!(ended || matches!(phase, Phase::Teleport { .. }), "{phase:?}");
        }
    }
}
