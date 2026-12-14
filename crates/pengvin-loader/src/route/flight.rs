//! The player is teleported, not carried along: SET_ENTITY_COORDS_NO_OFFSET from every tick blocked the title after about 175 calls and its hang watchdog crashed it 30 s later.
//! While the camera flies, StopRendering calls returning to +0x18edde6 are held back by a detour.

use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::script_hook::{Native, Natives};
use super::stamp;
use super::tour::{World, cells, vector};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Waypoint {
    name: String,
    at: [f32; 3],
    heading: f32,
    pitch: f32,
    seconds: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Area {
    name: Option<String>,
    route: Vec<Waypoint>,
    player: Option<[f32; 3]>,
}

pub(crate) fn parse_route(text: &str) -> Result<Vec<Area>, String> {
    let mut areas = Vec::<Area>::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let bad = |why: &str| format!("line {}: {why}: {line}", n + 1);
        let [name, rest @ ..] = &parts[..] else {
            unreachable!("a line that is not empty has a word");
        };
        if *name == "area" {
            let [area] = rest[..] else {
                return Err(bad("want area NAME"));
            };
            if areas.first().is_some_and(|a| a.name.is_none()) {
                return Err(bad(
                    "waypoints or a `player` line before the first `area` line",
                ));
            }
            areas.push(Area {
                name: Some(area.to_owned()),
                route: Vec::new(),
                player: None,
            });
            continue;
        }
        let v: Vec<f32> = rest
            .iter()
            .map(|p| p.parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect::<Option<_>>()
            .ok_or_else(|| bad("not numbers after the name"))?;
        if areas.is_empty() {
            areas.push(Area {
                name: None,
                route: Vec::new(),
                player: None,
            });
        }
        let area = areas.last_mut().expect("an area");
        if *name == "player" {
            let [x, y, z] = v[..] else {
                return Err(bad("want player x y z"));
            };
            if area.player.replace([x, y, z]).is_some() {
                return Err(bad("a second `player` line in one area"));
            }
            continue;
        }
        let [x, y, z, heading, pitch, seconds] = v[..] else {
            return Err(bad("want name x y z heading pitch seconds"));
        };
        if !(-89.0..=89.0).contains(&pitch) {
            return Err(bad("pitch outside -89..89 degrees"));
        }
        let route = &mut area.route;
        if seconds < 0.0 || (!route.is_empty() && seconds <= 0.0) {
            return Err(bad(
                "a leg takes more than 0 seconds (an area's first line: 0 or more)",
            ));
        }
        route.push(Waypoint {
            name: (*name).to_owned(),
            at: [x, y, z],
            heading,
            pitch,
            seconds,
        });
    }
    if areas.is_empty() {
        return Err("fewer than two waypoints".into());
    }
    if let Some(a) = areas.iter().find(|a| a.route.len() < 2) {
        return Err(format!(
            "fewer than two waypoints in {}",
            a.name.as_deref().unwrap_or("the file")
        ));
    }
    if areas[0].player.is_none() {
        return Err(format!(
            "no `player x y z` line in {}",
            areas[0].name.as_deref().unwrap_or("the file")
        ));
    }
    Ok(areas)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    at: [f32; 3],
    heading: f32,
    pitch: f32,
    velocity: [f32; 3],
}

fn hold(route: &[Waypoint]) -> f32 {
    route[0].seconds
}
fn length(route: &[Waypoint]) -> f32 {
    route.iter().map(|w| w.seconds).sum()
}

fn turn(a: f32, b: f32) -> f32 {
    (b - a + 180.0).rem_euclid(360.0) - 180.0
}

fn values(w: &Waypoint, near: f32) -> [f32; 5] {
    [
        w.at[0],
        w.at[1],
        w.at[2],
        near + turn(near, w.heading),
        w.pitch,
    ]
}

/// Speed is capped at 3 times the slower leg's (as Fritsch and Carlson) so a long slow leg between fast ones is not overshot and run back; applied to the whole vector, not each value.
fn rates(route: &[Waypoint], i: usize) -> [f32; 5] {
    if i == 0 || i + 1 == route.len() {
        return [0.0; 5];
    }
    let (before, after) = (&route[i - 1], &route[i + 1]);
    let h = route[i].heading;
    let (p, c, q) = (values(before, h), values(&route[i], h), values(after, h));
    let (s, t) = (route[i].seconds, after.seconds);
    let speed = |v: [f32; 5]| v[0].hypot(v[1]).hypot(v[2]);
    let m = [0, 1, 2, 3, 4].map(|k| (q[k] - p[k]) / (s + t));
    let leg =
        |a: [f32; 5], b: [f32; 5], dt: f32| speed([0, 1, 2, 3, 4].map(|k| (b[k] - a[k]) / dt));
    let most = 3.0 * leg(p, c, s).min(leg(c, q, t));
    let fast = speed(m);
    if fast > most {
        m.map(|v| v * most / fast)
    } else {
        m
    }
}

fn pose(route: &[Waypoint], t: f32) -> Pose {
    let still = |w: &Waypoint| Pose {
        at: w.at,
        heading: w.heading,
        pitch: w.pitch,
        velocity: [0.0; 3],
    };
    let mut s = t - hold(route);
    if s <= 0.0 {
        return still(&route[0]);
    }
    for i in 0..route.len() - 1 {
        let (a, b) = (&route[i], &route[i + 1]);
        if s < b.seconds {
            let (span, f) = (b.seconds, s / b.seconds);
            let (p, q) = (values(a, a.heading), values(b, a.heading));
            let (m, n) = (rates(route, i), rates(route, i + 1));
            let (f2, f3) = (f * f, f * f * f);
            let v = |k: usize| {
                (2.0 * f3 - 3.0 * f2 + 1.0) * p[k]
                    + (f3 - 2.0 * f2 + f) * span * m[k]
                    + (3.0 * f2 - 2.0 * f3) * q[k]
                    + (f3 - f2) * span * n[k]
            };
            let dv = |k: usize| {
                (6.0 * f2 - 6.0 * f) * (p[k] - q[k]) / span
                    + (3.0 * f2 - 4.0 * f + 1.0) * m[k]
                    + (3.0 * f2 - 2.0 * f) * n[k]
            };
            return Pose {
                at: [v(0), v(1), v(2)],
                heading: v(3),
                pitch: v(4),
                velocity: [dv(0), dv(1), dv(2)],
            };
        }
        s -= b.seconds;
    }
    still(&route[route.len() - 1])
}

fn area_at(areas: &[Area], t: f32) -> (usize, f32) {
    let mut s = t;
    for (k, a) in areas.iter().enumerate() {
        if s < length(&a.route) || k + 1 == areas.len() {
            return (k, s);
        }
        s -= length(&a.route);
    }
    unreachable!("a flight has an area")
}

fn flight_pose(areas: &[Area], t: f32) -> Pose {
    let (k, s) = area_at(areas, t);
    pose(&areas[k].route, s)
}

fn total(areas: &[Area]) -> f32 {
    areas.iter().map(|a| length(&a.route)).sum()
}

fn mark(areas: &[Area], k: usize) -> Option<f32> {
    let a = areas.get(k / 2)?;
    let end = if k.is_multiple_of(2) {
        hold(&a.route)
    } else {
        length(&a.route)
    };
    Some(total(&areas[..k / 2]) + end)
}

const AFTER: Duration = Duration::from_secs(20);
const AFTER_TICKS: u32 = 300;
const FOV: f32 = 60.0;
const LOG_EVERY: Duration = Duration::from_secs(5);

pub(crate) const SITES: [(&str, usize, &[u8]); 10] = [
    (
        "GetScriptCamDirector",
        DIRECTOR,
        &[0x48, 0x8b, 0x05, 0xb9, 0x76, 0xb1, 0x04, 0xc3],
    ),
    // `push rsi; push rdi; sub rsp, 28h`, then -1 unless the byte at CREATE_ALLOWED is 1, then the body at +0x0f; these bytes cover what CREATE_BODY skips.
    (
        "camScriptDirector::CreateCamera",
        CREATE,
        &[
            0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x80, 0x3d, 0xcb, 0xc4, 0x10, 0x05, 0x01, 0x75,
            0x66, 0x48, 0x89, 0xcf, 0x89, 0xd1, 0xba, 0x88, 0xce, 0x12,
        ],
    ),
    (
        "camScriptDirector::DestroyCamera",
        DESTROY,
        &[
            0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce, 0x89, 0xd1, 0xe8, 0x8f,
            0x77, 0x34, 0xfc, 0x48, 0x85, 0xc0, 0x74, 0x57, 0x48, 0x8d,
        ],
    ),
    (
        "camBaseDirector::StartRendering",
        START,
        &[
            0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x85, 0xd2, 0x75, 0x15,
            0xc7, 0x81, 0x58, 0x02, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
        ],
    ),
    ("camBaseDirector::StopRendering", STOP, STOP_BYTES),
    (
        "Streaming_SetFocusPosAndVel",
        FOCUS,
        &[
            0xc7, 0x05, 0xb6, 0x6f, 0x3f, 0x08, 0x02, 0x00, 0x00, 0x00, 0xc5, 0xf8, 0x28, 0x01,
            0xc5, 0xf8, 0x29, 0x05, 0xba, 0x6f, 0x3f, 0x08, 0xc5, 0xf8,
        ],
    ),
    (
        "Streaming_ClearFocus",
        CLEAR_FOCUS,
        &[
            0xc7, 0x05, 0x16, 0x1a, 0x2d, 0x05, 0x00, 0x00, 0x00, 0x00, 0xc3,
        ],
    ),
    // The recursive lock every native handler takes (SCRIPT_LOCK), named by the `lea` in SET_CAM_ACTIVE's handler.
    (
        "Lock_Enter",
        LOCK_ENTER,
        &[
            0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x69,
            0x1c, 0x48, 0x8b, 0x19, 0x65, 0x48, 0x8b, 0x04, 0x25, 0x58,
        ],
    ),
    (
        "Lock_Leave",
        LOCK_LEAVE,
        &[
            0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a, 0x49, 0xb8, 0x00, 0x00, 0x00, 0x00,
            0xff, 0xff, 0xff, 0xff, 0x44, 0x8d, 0x48, 0xff, 0x48, 0x89,
        ],
    ),
    (
        "the script lock's lea in SET_CAM_ACTIVE",
        0x3cd_64af,
        &[0x48, 0x8d, 0x3d, 0x2a, 0xe0, 0xdf, 0x06],
    ),
];
const DIRECTOR: usize = 0x4ee_7630;
const CREATE: usize = 0x5a7_34c0;
const DESTROY: usize = 0x57f_3240;
const START: usize = 0x5b7_edc0;
const STOP: usize = 0x18e_dfa0;
/// The return address of the override's call to STOP, made only when its list of rendering scripts is empty: the one stop held back.
const HELD_FROM: usize = 0x18e_dde6;
const STOP_BYTES: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x85, 0xd2, 0x75, 0x17,
    0xc7, 0x81, 0x58, 0x02, 0x00, 0x00, 0x03, 0x00,
];
const FOCUS: usize = 0x275_ff60;
const CLEAR_FOCUS: usize = 0x588_5500;
const LOCK_ENTER: usize = 0x4b40;
const LOCK_LEAVE: usize = 0x4d9_dab0;
const SCRIPT_LOCK: usize = 0xaad_44e0;
/// The byte CreateCamera wants at 1; its only writer of a 1 (+0x670e67) runs in a task registered under 0x6b55d06a, and the world runs with it 0. The body does not read it.
const CREATE_ALLOWED: usize = 0xab7_f998;
const CREATE_BODY: usize = CREATE + 0x0f;
const FOCUS_STATE: usize = 0xab5_6f20;
const RENDER_STATE: usize = 0x258;
const DEFAULT_SCRIPTED_CAMERA: u32 = 0x0192_86a9;

#[repr(C, align(16))]
struct Float4([f32; 4]);

/// # Safety
/// `body` is the code after such a prologue, ending in its epilogue.
#[unsafe(naked)]
unsafe extern "win64" fn past_check(_dir: usize, _metadata: u32, _body: usize) -> i32 {
    core::arch::naked_asm!("push rsi", "push rdi", "sub rsp, 0x28", "jmp r8")
}

static GUARDED: AtomicUsize = AtomicUsize::new(0);
static STOP_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static GUARD_BASE: AtomicUsize = AtomicUsize::new(0);
static HELD_BACK: AtomicU32 = AtomicU32::new(0);

pub(crate) fn disarm() {
    GUARDED.store(0, Ordering::Release);
}

/// # Safety
/// The title at `base` is mapped, SITES matched, and no title thread runs yet.
pub(crate) unsafe fn install_guard(base: usize) -> Result<(), crate::detour::DetourError> {
    GUARD_BASE.store(base, Ordering::Relaxed);
    // SAFETY: STOP_BYTES' first 12 are whole instructions, no branch, nothing PC-relative.
    unsafe {
        crate::detour::detour(
            base + STOP,
            &STOP_BYTES[..12],
            &[],
            stop_entry as *const () as usize,
            &STOP_ORIGINAL,
        )
    }
}

#[unsafe(naked)]
extern "win64" fn stop_entry() {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {f}", f = sym stop_guarded)
}

extern "win64" fn stop_guarded(dir: usize, blend_ms: u32, flag: u8, from: usize) {
    if dir != 0 && dir == GUARDED.load(Ordering::Acquire) {
        let from = from.wrapping_sub(GUARD_BASE.load(Ordering::Relaxed));
        if from != HELD_FROM {
            // Not the stop that was read: it goes on, the flight retakes the screen (`retakes=`) and the run does not count.
            tracing::warn!(
                "camera flight: let through a stop of the script camera, blend {blend_ms} ms, called from +{from:#x}"
            );
        } else {
            let n = HELD_BACK.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 5 {
                tracing::warn!(
                    "camera flight: held back the title's stop of the script camera ({n}), blend {blend_ms} ms, called from +{from:#x}"
                );
            }
            return;
        }
    }
    // SAFETY: the function as it was, stored by the detour before it went in.
    let original: extern "win64" fn(usize, u32, u8) =
        unsafe { std::mem::transmute(STOP_ORIGINAL.load(Ordering::Acquire)) };
    original(dir, blend_ms, flag);
}

struct Title(usize);

impl Title {
    fn director(&self) -> usize {
        // SAFETY: SITES checked this leaf at install.
        let f: extern "win64" fn() -> usize = unsafe { std::mem::transmute(self.0 + DIRECTOR) };
        f()
    }
    fn locked<R>(&self, f: impl FnOnce() -> R) -> R {
        // SAFETY: SITES checked both functions and the lea that names the lock.
        let enter: extern "win64" fn(usize) = unsafe { std::mem::transmute(self.0 + LOCK_ENTER) };
        // SAFETY: as above.
        let leave: extern "win64" fn(usize) = unsafe { std::mem::transmute(self.0 + LOCK_LEAVE) };
        enter(self.0 + SCRIPT_LOCK);
        let r = f();
        leave(self.0 + SCRIPT_LOCK);
        r
    }
    fn create(&self, dir: usize) -> i32 {
        // SAFETY: SITES checked the prologue and the check this skips; the thunk builds the same
        // frame; `dir` is the live director.
        self.locked(|| unsafe { past_check(dir, DEFAULT_SCRIPTED_CAMERA, self.0 + CREATE_BODY) })
    }
    fn destroy(&self, dir: usize, camera: i32) {
        // SAFETY: as above; it does nothing for a handle the director does not own.
        let f: extern "win64" fn(usize, i32) = unsafe { std::mem::transmute(self.0 + DESTROY) };
        self.locked(|| f(dir, camera));
    }
    fn render(&self, dir: usize, on: bool) {
        // SAFETY: as above.
        let f: extern "win64" fn(usize, u32, u8) =
            unsafe { std::mem::transmute(self.0 + if on { START } else { STOP }) };
        f(dir, 0, 1);
    }
    fn read(&self, at: usize) -> u32 {
        // SAFETY: a u32 in the title's `.data` or in the live director.
        unsafe { (at as *const u32).read_volatile() }
    }
    fn focus(&self, at: [f32; 3], velocity: [f32; 3]) {
        let (p, v) = (
            Float4([at[0], at[1], at[2], 0.0]),
            Float4([velocity[0], velocity[1], velocity[2], 0.0]),
        );
        // SAFETY: checked at install; both 16-byte aligned, as it reads them.
        let f: extern "win64" fn(*const Float4, *const Float4) =
            unsafe { std::mem::transmute(self.0 + FOCUS) };
        f(&p, &v);
    }
    fn clear_focus(&self) {
        // SAFETY: checked at install.
        let f: extern "win64" fn() = unsafe { std::mem::transmute(self.0 + CLEAR_FOCUS) };
        f();
    }
}

fn camera_call(n: &Natives<'_>, native: Native, camera: i32, rest: &[u64], retc: usize) -> u64 {
    let mut args = vec![u64::from(camera as u32)];
    args.extend_from_slice(rest);
    n.call(native, &mut cells(&args), args.len(), retc).0[0]
}
fn place(n: &Natives<'_>, camera: i32, p: &Pose) {
    let at = vector(p.at);
    camera_call(n, Native::SetCamCoord, camera, &at, 0);
    // Radians (pitch, roll, heading), rotation order 2, a flag 0.
    let rot = vector([p.pitch.to_radians(), 0.0, p.heading.to_radians()]);
    camera_call(n, Native::SetCamRot, camera, &[rot[0], rot[1], 2, 0], 0);
}

const ARRIVE_M: f32 = 5.0;
const TELEPORT_RETRY_TICKS: u32 = 60;
const TELEPORT_MAX_TICKS: u32 = 900;

struct Teleport {
    to: [f32; 3],
    waited: u32,
    asked: u32,
}

enum Arrival {
    Under,
    There([f32; 3]),
    Not([f32; 3]),
}

impl Teleport {
    fn start(w: &impl World, to: [f32; 3]) -> Self {
        w.start_teleport(to, 0.0);
        Teleport {
            to,
            waited: 0,
            asked: 0,
        }
    }

    fn step(&mut self, w: &impl World) -> Arrival {
        self.waited += 1;
        if self.waited < 3 {
            return Arrival::Under;
        }
        let active = w.teleport_active();
        let p = w.coords(w.player());
        let there = (p[0] - self.to[0]).hypot(p[1] - self.to[1]) <= ARRIVE_M;
        // Under way, the player is at the place for a few ticks and then put back: only an ended teleport, or one at the cap, arrives.
        if active && self.waited < TELEPORT_MAX_TICKS {
            return Arrival::Under;
        }
        if !there {
            if self.waited >= TELEPORT_MAX_TICKS {
                if active {
                    w.stop_teleport();
                }
                return Arrival::Not(p);
            }
            if self.waited - self.asked >= TELEPORT_RETRY_TICKS {
                self.asked = self.waited;
                w.start_teleport(self.to, 0.0);
            }
            return Arrival::Under;
        }
        if active {
            w.stop_teleport();
        }
        w.teleport_done();
        Arrival::There(p)
    }
}

enum Phase {
    Wait { since: Option<Instant>, ticks: u32 },
    Teleport(Teleport),
    Fly(Flying),
    Done,
}

struct Flying {
    camera: i32,
    director: usize,
    player: super::tour::Ped,
    made: Instant,
    marks: usize,
    area: usize,
    moving: Option<(usize, Teleport)>,
    retakes: u32,
    logged: Instant,
}

pub(crate) struct Flight {
    file: String,
    areas: Vec<Area>,
    phase: Phase,
}

fn label(areas: &[Area], k: usize) -> String {
    format!(
        "area {}/{} {}",
        k + 1,
        areas.len(),
        areas[k].name.as_deref().unwrap_or("the route")
    )
}

static FLIGHT: Mutex<Option<Flight>> = Mutex::new(None);

pub(crate) fn asked() -> Option<Flight> {
    let crate::route::Route::Flight(text) = &crate::settings::settings().script.as_ref()?.route else {
        return None;
    };
    let file = text.to_string();
    match text.read().and_then(|t| parse_route(&t)) {
        Ok(areas) => Some(Flight {
            file,
            areas,
            phase: Phase::Wait {
                since: None,
                ticks: 0,
            },
        }),
        Err(why) => {
            tracing::error!("camera flight: off: {file}: {why}");
            crate::route::lost(format_args!("{file}: {why}"));
            None
        }
    }
}

pub(crate) fn start(flight: Flight) {
    crate::script_hook::process_ms();
    let areas: Vec<String> = flight
        .areas
        .iter()
        .map(|a| {
            format!(
                "{} ({} waypoints, held {} s, then {} s)",
                a.name.as_deref().unwrap_or("the route"),
                a.route.len(),
                hold(&a.route),
                length(&a.route) - hold(&a.route)
            )
        })
        .collect();
    tracing::info!(
        "camera flight: {} from {}, {} s in all; from {} s and {AFTER_TICKS} ticks after the player is up",
        areas.join(", "),
        flight.file,
        total(&flight.areas),
        AFTER.as_secs()
    );
    *FLIGHT.lock().unwrap_or_else(|e| e.into_inner()) = Some(flight);
}

pub(crate) fn tick(frame: u32, ped_exists: bool, n: &Natives<'_>) {
    let Ok(mut flight) = FLIGHT.try_lock() else {
        return;
    };
    if let Some(f) = flight.as_mut() {
        f.tick(frame, ped_exists, n);
    }
}

impl Flight {
    fn tick(&mut self, frame: u32, ped_exists: bool, n: &Natives<'_>) {
        let title = Title(n.title_base());
        match &mut self.phase {
            Phase::Done => {}
            Phase::Wait { since, ticks } => {
                if !ped_exists {
                    (*since, *ticks) = (None, 0);
                    return;
                }
                let up = *since.get_or_insert_with(Instant::now);
                *ticks += 1;
                if up.elapsed() < AFTER || *ticks < AFTER_TICKS {
                    return;
                }
                let to = self.areas[0]
                    .player
                    .expect("the first area has a player place");
                tracing::info!(
                    "camera flight: the player sent to x={} y={} z={}, {}",
                    to[0],
                    to[1],
                    to[2],
                    stamp(frame)
                );
                self.phase = Phase::Teleport(Teleport::start(n, to));
            }
            Phase::Teleport(tp) => {
                let waited = tp.waited + 1;
                match tp.step(n) {
                    Arrival::Under => {}
                    Arrival::Not(p) => {
                        tracing::error!(
                            "camera flight: off: the player is not at its place after {waited} ticks (at x={} y={}), {}",
                            p[0],
                            p[1],
                            stamp(frame)
                        );
                        self.phase = Phase::Done;
                    }
                    Arrival::There(p) => {
                        tracing::info!(
                            "camera flight: the player arrived after {waited} ticks at x={:.1} y={:.1} z={:.1}, {}",
                            p[0],
                            p[1],
                            p[2],
                            stamp(frame)
                        );
                        self.phase = match self.begin(frame, n, &title) {
                            Ok(flying) => Phase::Fly(flying),
                            Err(why) => {
                                tracing::error!("camera flight: off: {why}, {}", stamp(frame));
                                Phase::Done
                            }
                        };
                    }
                }
            }
            Phase::Fly(f) => {
                let t = f.made.elapsed().as_secs_f32();
                let lost = if !ped_exists {
                    Some("the player's ped went away")
                } else if camera_call(n, Native::DoesCamExist, f.camera, &[], 1) as u32 == 0 {
                    Some("the title removed the camera")
                } else {
                    None
                };
                if let Some(why) = lost {
                    end(f, n, &title, ped_exists);
                    tracing::error!("camera flight: lost: {why} {t:.1} s in, {}", stamp(frame));
                    crate::route::lost(format_args!("{why} {t:.1} s in"));
                    self.phase = Phase::Done;
                    return;
                }
                while let Some(at) = mark(&self.areas, f.marks)
                    && t >= at
                {
                    let (k, starts) = (f.marks / 2, f.marks % 2 == 0);
                    if starts || self.areas[k].name.is_some() {
                        super::stretch_end();
                    }
                    if f.marks == 0 {
                        tracing::info!("camera flight: start, {}", stamp(frame));
                    }
                    if self.areas[k].name.is_some() {
                        let at = n.coords(f.player);
                        if starts && f.moving.as_ref().is_some_and(|m| m.0 == k) {
                            tracing::warn!(
                                "camera flight: {}: the player is not at its place at the start (at x={:.1} y={:.1}), {}",
                                label(&self.areas, k),
                                at[0],
                                at[1],
                                stamp(frame)
                            );
                        }
                        tracing::info!(
                            "camera flight: {}: {}, the player at x={:.1} y={:.1} z={:.1}, {}",
                            label(&self.areas, k),
                            if starts { "start" } else { "done" },
                            at[0],
                            at[1],
                            at[2],
                            stamp(frame)
                        );
                    }
                    f.marks += 1;
                }
                let k = area_at(&self.areas, t).0;
                if k != f.area {
                    f.area = k;
                    if let Some(to) = self.areas[k].player {
                        if let Some((j, _)) = f.moving.take() {
                            if n.teleport_active() {
                                n.stop_teleport();
                            }
                            tracing::warn!(
                                "camera flight: {}: the player's teleport was not done at the cut, {}",
                                label(&self.areas, j),
                                stamp(frame)
                            );
                        }
                        n.freeze(f.player, false);
                        f.moving = Some((k, Teleport::start(n, to)));
                        tracing::info!(
                            "camera flight: {}: the player sent to x={} y={} z={}, {}",
                            label(&self.areas, k),
                            to[0],
                            to[1],
                            to[2],
                            stamp(frame)
                        );
                    }
                }
                if let Some((k, tp)) = &mut f.moving {
                    let (k, waited) = (*k, tp.waited + 1);
                    match tp.step(n) {
                        Arrival::Under => {}
                        Arrival::There(p) => {
                            n.freeze(f.player, true);
                            f.moving = None;
                            tracing::info!(
                                "camera flight: {}: the player arrived after {waited} ticks at x={:.1} y={:.1} z={:.1}, {}",
                                label(&self.areas, k),
                                p[0],
                                p[1],
                                p[2],
                                stamp(frame)
                            );
                        }
                        Arrival::Not(p) => {
                            n.freeze(f.player, true);
                            f.moving = None;
                            tracing::warn!(
                                "camera flight: {}: the player is not at its place after {waited} ticks (at x={:.1} y={:.1}), {}",
                                label(&self.areas, k),
                                p[0],
                                p[1],
                                stamp(frame)
                            );
                        }
                    }
                }
                if t >= total(&self.areas) {
                    end(f, n, &title, true);
                    if self.areas.last().is_some_and(|a| a.name.is_none()) {
                        super::stretch_end();
                    }
                    tracing::info!(
                        "camera flight: done, retakes={}, held_back={}, {}",
                        f.retakes,
                        HELD_BACK.load(Ordering::Relaxed),
                        stamp(frame)
                    );
                    crate::route::ended(crate::route::End::Done);
                    self.phase = Phase::Done;
                    return;
                }
                let p = flight_pose(&self.areas, t);
                place(n, f.camera, &p);
                title.focus(p.at, p.velocity);
                let state = title.read(f.director + RENDER_STATE);
                if state > 1 {
                    title.render(f.director, true);
                    f.retakes += 1;
                    if f.retakes <= 5 {
                        tracing::warn!(
                            "camera flight: the title stopped rendering it (state {state}) past the guard; taken back ({}), {}",
                            f.retakes,
                            stamp(frame)
                        );
                    }
                }
                if f.logged.elapsed() >= LOG_EVERY {
                    f.logged = Instant::now();
                    tracing::info!(
                        "camera flight: t={t:.1} x={:.1} y={:.1} z={:.1} heading={:.1} pitch={:.1}, {}",
                        p.at[0],
                        p.at[1],
                        p.at[2],
                        p.heading,
                        p.pitch,
                        stamp(frame)
                    );
                }
            }
        }
    }

    fn begin(&self, frame: u32, n: &Natives<'_>, title: &Title) -> Result<Flying, String> {
        let director = title.director();
        if director < 0x10000 {
            return Err(format!("no script camera director ({director:#x})"));
        }
        let allowed = title.read(title.0 + CREATE_ALLOWED) & 0xff;
        let camera = title.create(director);
        if camera < 0 {
            return Err(format!(
                "the title made no script camera (create flag {allowed}, entered past it)"
            ));
        }
        let focus_was = title.read(title.0 + FOCUS_STATE);
        let p = flight_pose(&self.areas, 0.0);
        camera_call(n, Native::SetCamFov, camera, &[u64::from(FOV.to_bits())], 0);
        place(n, camera, &p);
        camera_call(n, Native::SetCamActive, camera, &[1], 0);
        HELD_BACK.store(0, Ordering::Relaxed);
        GUARDED.store(director, Ordering::Release);
        title.render(director, true);
        title.focus(p.at, [0.0; 3]);
        let player = n.player();
        n.set_clock(12, 0);
        let sunny = crate::route::downtown::joaat(b"sunny");
        n.call(
            Native::SetWeatherType,
            &mut cells(&[u64::from(sunny), 1, 1, 0, 0, 0, 0]),
            7,
            0,
        );
        n.max_wanted_level(0);
        n.invincible(player, true);
        n.freeze(player, true);
        tracing::info!(
            "camera flight: camera {camera} at {} (create flag {allowed}, focus mode was {focus_was}), the clock at noon, the weather sunny, the player frozen; {}",
            self.areas[0]
                .name
                .as_deref()
                .unwrap_or(&self.areas[0].route[0].name),
            stamp(frame)
        );
        let now = Instant::now();
        Ok(Flying {
            camera,
            director,
            player,
            made: now,
            marks: 0,
            area: 0,
            moving: None,
            retakes: 0,
            logged: now,
        })
    }
}

fn end(f: &Flying, n: &Natives<'_>, title: &Title, player: bool) {
    disarm();
    title.render(f.director, false);
    title.destroy(f.director, f.camera);
    title.clear_focus();
    if player {
        if f.moving.is_some() && n.teleport_active() {
            n.stop_teleport();
        }
        n.freeze(f.player, false);
    }
}
