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
    fn cam_relative(&self, heading: f32, pitch: f32) {
        self.call(
            Native::SetCamRelative,
            &mut cells(&[u64::from(heading.to_bits()), u64::from(pitch.to_bits())]),
            2,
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

fn number(s: &str, what: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{what} `{s}` is not a number"))
}

fn height(s: &str) -> Result<Height, String> {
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

fn heading(s: &str) -> Result<Option<f32>, String> {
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

const READY_TICKS: u32 = 60;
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
const AFTER_TICKS: u32 = 500;
const TELEPORT_MOST_TICKS: u32 = 900;
const AIR_M: f32 = 200.0;
const STILL_TICKS: u32 = 60;
const ARRIVE_M: f32 = 5.0;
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
            Route::Downtown | Route::Flight(_) => return Ok(None),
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
    },
    Fall {
        stop: usize,
        waited: u32,
        last: f32,
        still: u32,
        from: f32,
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

pub const SPIN_TURN_MS: u32 = 11_300;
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
        }
    }

    fn label(&self, stop: usize) -> String {
        if self.sw.what == "teleport" {
            "script teleport:".into()
        } else {
            format!(
                "script tour: stop {}/{} {}:",
                stop + 1,
                self.sw.stops.len(),
                self.sw.stops[stop].name
            )
        }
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
                    Phase::Dwell { stop: 0, waited: 0 }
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
                };
            }
            Phase::Teleport {
                stop: i,
                waited,
                begun,
                asked: asked_at,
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
                };
                if waited < 3 {
                    return;
                }
                let cap = TELEPORT_MOST_TICKS;
                let there = away <= ARRIVE_M;
                // Under way, the player is at the place for a few ticks and then put back, so a place reached meanwhile is not an arrival.
                if active && waited < cap {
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
                            self.phase = Phase::Dwell { stop: i, waited: 0 };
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
                if waited < cap {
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
                        };
                    }
                    return;
                }
                if active {
                    world.stop_teleport();
                }
                tracing::warn!(
                    "{} did not arrive after {waited} ticks ({}): at {} asked {}; the tour stops here, did not arrive, {}",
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
                    self.phase = Phase::Dwell { stop: i, waited: 0 };
                }
            }
            Phase::Dwell { stop: i, waited } => {
                if waited == 0 {
                    checkpoint(i, &self.sw.stops[i].name, RouteStep::Arrived);
                }
                if waited == 0 && !self.clock_set {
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
                let waited = waited + 1;
                self.phase = Phase::Dwell { stop: i, waited };
                let wheel_ms = if self.sw.wheel.is_none() { 0 } else { wheel_lead(i) + WHEEL_MS };
                let look_ms = u128::from(self.sw.look_down);
                let look_all = if look_ms > 0 { look_ms + LOOK_LEVEL_MS } else { 0 };
                if waited == 1 && (self.sw.spin > 0 || look_ms > 0) {
                    self.spin_from = Some((self.ms)());
                    self.spin_turn = 0;
                    self.aim_down = false;
                    self.leveled = false;
                    self.looked_down = false;
                    self.relevels = 0;
                    tracing::info!(
                        "{} holds the right stick at {} for {} ms{}{}{}, {}",
                        self.label(i),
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
                let spinning = elapsed.is_some_and(|e| e < wheel_ms + look_all + u128::from(self.sw.spin));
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
                stretch_end();
                tracing::info!("{} leaves at {}, {}", self.label(i), at(p), stamp(frame));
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
    thread_local! {
        static TOUR_MS: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    }
}
