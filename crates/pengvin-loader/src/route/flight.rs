//! The player is teleported, not carried along: SET_ENTITY_COORDS_NO_OFFSET from every tick blocked the title after about 175 calls and its hang watchdog crashed it 30 s later.
//! While the camera flies, StopRendering calls returning to +0x18edde6 are held back by a detour.

use pengvin_core::bench_stats::ShaderObjectCache;
use pengvin_probe::Mutex;
use std::sync::{Arc, OnceLock, mpsc};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::script_hook::{Native, Natives};
use super::stamp;
use super::tour::{World, cells, vector};
use crate::settings::{SessionView, settings};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Waypoint {
    pub(crate) name: String,
    pub(crate) at: [f32; 3],
    pub(crate) heading: f32,
    pub(crate) pitch: f32,
    pub(crate) seconds: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Area {
    pub(crate) name: Option<String>,
    pub(crate) route: Vec<Waypoint>,
    pub(crate) player: Option<[f32; 3]>,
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
pub(crate) struct Pose {
    pub(crate) at: [f32; 3],
    pub(crate) heading: f32,
    pub(crate) pitch: f32,
    pub(crate) velocity: [f32; 3],
}

fn hold(route: &[Waypoint]) -> f32 {
    route[0].seconds
}
fn length(route: &[Waypoint]) -> f32 {
    route.iter().map(|w| w.seconds).sum()
}

pub(crate) struct Measurement {
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) has_markers: bool,
}

pub(crate) fn measurement(route: &[Waypoint]) -> Result<Measurement, String> {
    let mut time = 0.0;
    let mut start = None;
    let mut end = None;
    for waypoint in route {
        time += f64::from(waypoint.seconds);
        match waypoint.name.as_str() {
            "measured" if start.is_none() && end.is_none() => start = Some(time),
            "cooldown" if start.is_some() && end.is_none() => end = Some(time),
            "measured" | "cooldown" => {
                return Err("duplicate or misordered benchmark marker".into());
            }
            _ => {}
        }
    }
    let window = Measurement {
        start: start.unwrap_or_else(|| f64::from(hold(route))),
        end: end.unwrap_or(time),
        has_markers: end.is_some(),
    };
    if window.start >= window.end || end == Some(time) {
        return Err("benchmark markers must enclose measurement and leave a cooldown leg".into());
    }
    Ok(window)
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
    if i == 0 {
        if hold(route) > 0.0 {
            return [0.0; 5];
        }
        let (a, b) = (&route[0], &route[1]);
        let (p, q) = (values(a, a.heading), values(b, a.heading));
        return std::array::from_fn(|k| (q[k] - p[k]) / b.seconds);
    }
    if i + 1 == route.len() {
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

fn stationary_pose(w: &Waypoint) -> Pose {
    Pose {
        at: w.at,
        heading: w.heading,
        pitch: w.pitch,
        velocity: [0.0; 3],
    }
}

pub(crate) fn pose(route: &[Waypoint], t: f32) -> Pose {
    let mut s = t - hold(route);
    if s < 0.0 {
        return stationary_pose(&route[0]);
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
    stationary_pose(&route[route.len() - 1])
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
const BENCHMARK_BOOT_LIMIT: Duration = Duration::from_secs(120);
const CAMERA_EXCHANGE_LIMIT: Duration = Duration::from_secs(2);
const ACCEPT_PULSE: Duration = Duration::from_millis(200);
static BENCHMARK_FRONTEND: OnceLock<Mutex<Option<BenchmarkFrontend>>> = OnceLock::new();

struct BenchmarkFrontend {
    since: Instant,
    press: FrontendPress,
}

enum FrontendPress {
    Ready,
    HeldUntil(Instant),
    Sent,
}

impl BenchmarkFrontend {
    fn new(since: Instant) -> Self {
        Self {
            since,
            press: FrontendPress::Ready,
        }
    }

    fn accept(&mut self, now: Instant, in_menu: bool, focused: bool) -> bool {
        if now.duration_since(self.since) >= BENCHMARK_BOOT_LIMIT {
            return false;
        }
        if !in_menu {
            self.press = FrontendPress::Ready;
            return false;
        }
        match self.press {
            FrontendPress::Ready if focused => {
                self.press = FrontendPress::HeldUntil(now + ACCEPT_PULSE);
                tracing::info!("benchmark startup: accepting observed frontend state");
                true
            }
            FrontendPress::HeldUntil(until) if focused && now < until => true,
            FrontendPress::HeldUntil(_) => {
                self.press = FrontendPress::Sent;
                false
            }
            FrontendPress::Ready | FrontendPress::Sent => false,
        }
    }
}

pub fn benchmark_menu_accept(focused: bool) -> bool {
    let Some(frontend) = BENCHMARK_FRONTEND.get() else {
        return false;
    };
    let mut frontend = frontend.lock().unwrap_or_else(|e| e.into_inner());
    frontend.as_mut().is_some_and(|frontend| {
        frontend.accept(
            Instant::now(),
            crate::keyboard_events::IN_MENU.load(Ordering::Relaxed),
            focused,
        )
    })
}

fn stop_benchmark_menu_accept() {
    if let Some(frontend) = BENCHMARK_FRONTEND.get() {
        *frontend.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

struct Teleport {
    to: [f32; 3],
    radians: f32,
    waited: u32,
    asked: u32,
}

enum Arrival {
    Under,
    There {
        at: [f32; 3],
        was_active: bool,
        acknowledged: bool,
    },
    Not([f32; 3]),
}

impl Teleport {
    fn start(w: &impl World, to: [f32; 3]) -> Self {
        Self::with_heading(w, to, 0.0)
    }

    fn with_heading(w: &impl World, to: [f32; 3], radians: f32) -> Self {
        w.start_teleport(to, radians);
        Teleport {
            to,
            radians,
            waited: 0,
            asked: 0,
        }
    }

    fn step(&mut self, w: &impl World, require_ended: bool) -> Arrival {
        self.waited += 1;
        if self.waited < 3 {
            return Arrival::Under;
        }
        let active = w.teleport_active();
        let p = w.coords(w.player());
        let there = at_destination(p, self.to);
        // Under way, the player is at the place for a few ticks and then put back: only an ended teleport, or one at the cap, arrives.
        if active && self.waited < TELEPORT_MAX_TICKS {
            return Arrival::Under;
        }
        if !there || (active && require_ended) {
            if self.waited >= TELEPORT_MAX_TICKS {
                if active {
                    w.stop_teleport();
                }
                return Arrival::Not(p);
            }
            if self.waited - self.asked >= TELEPORT_RETRY_TICKS {
                self.asked = self.waited;
                w.start_teleport(self.to, self.radians);
            }
            return Arrival::Under;
        }
        if active {
            w.stop_teleport();
        }
        let acknowledged = w.teleport_done();
        Arrival::There {
            at: p,
            was_active: active,
            acknowledged,
        }
    }
}

enum Phase {
    Wait { since: Option<Instant>, ticks: u32 },
    BenchmarkStart { since: Instant },
    CaptureLook { since: Instant },
    Teleport { trip: Teleport, loading_since: Option<Instant> },
    Load { since: Instant },
    Fly(Flying),
    Results,
    ExitRequested,
    RestoreRequested,
    Restore(Teleport),
    RestoreLoad { since: Instant },
    RestoreLook { since: Instant },
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FlightLoss {
    PlayerGone,
    CameraRemoved,
    MenuOpened,
}

fn flight_loss(
    ped_exists: bool,
    camera_exists: impl FnOnce() -> bool,
    in_menu: bool,
) -> Option<FlightLoss> {
    if !ped_exists {
        Some(FlightLoss::PlayerGone)
    } else if !camera_exists() {
        Some(FlightLoss::CameraRemoved)
    } else if in_menu {
        Some(FlightLoss::MenuOpened)
    } else {
        None
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkSegment {
    Warmup,
    Measured,
    Cooldown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkRunOutcome {
    Completed,
    /// Map to the contract's `interrupted` reason, alongside any route or camera event.
    Interrupted,
    /// The route finished with fewer than two accepted samples. Report `missing_samples` in v1.
    NoPresentProgress {
        accepted_presents: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkFlightEvent {
    SegmentStarted { segment: BenchmarkSegment },
    SegmentEnded { segment: BenchmarkSegment },
    CameraRetaken,
    RouteAborted,
    RunEnded { outcome: BenchmarkRunOutcome },
}

/// Child-side callbacks installed before title startup. Callbacks must return without panicking.
#[derive(Debug, Clone, Copy)]
pub struct BenchmarkFlightHooks {
    /// Launcher's absolute Linux CLOCK_MONOTONIC timestamp in nanoseconds.
    pub origin_ns: u64,
    pub route_hash: fn(String),
    /// Timestamp is in nanoseconds since `origin_ns`. The sink assigns the run-wide sequence.
    pub event: fn(u64, BenchmarkFlightEvent),
    /// Count accepted base presents in the half-open interval since `origin_ns`, including pending sink writes.
    pub accepted_presents: fn(start_ns: u64, end_ns: u64) -> u64,
    /// Stop the other producers and flush their evidence through the terminal flight event before returning.
    pub flush: fn(),
}

static BENCHMARK_HOOKS: OnceLock<BenchmarkFlightHooks> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkSessionEvent {
    RunStarted,
    Flight(BenchmarkFlightEvent),
    MeasureOpened,
    MeasureClosed,
    FocusLost { start_ns: u64 },
    FlightFinished,
    StartupTimedOut,
}

#[derive(Debug, Clone, Copy)]
pub struct BenchmarkSessionHooks {
    pub prepare: fn() -> Result<(), String>,
    pub observe_shader_object_cache: fn() -> Option<ShaderObjectCache>,
    pub start_present_sampling: fn(&BenchmarkStart),
    pub stop_present_sampling: fn(run_id: &str),
    pub event: fn(run_id: &str, at_ns: u64, event: BenchmarkSessionEvent),
}

pub struct BenchmarkStart<'a> {
    pub run_id: &'a str,
    pub epoch: u64,
    pub origin: BenchmarkOrigin,
    pub launch: bool,
    pub shader_object_cache: Option<&'a ShaderObjectCache>,
}

static SESSION_HOOKS: OnceLock<BenchmarkSessionHooks> = OnceLock::new();
static RUN_INDEX: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkOrigin {
    CommandLine,
    InGame,
    Landing,
}

impl BenchmarkOrigin {
    pub fn allows_exit(self) -> bool {
        !matches!(self, Self::Landing)
    }
}

#[derive(Debug)]
pub struct BenchmarkResults {
    pub run_id: String,
    pub origin: BenchmarkOrigin,
    pub samples: Vec<pengvin_core::bench_stats::FrameSample>,
    pub windows: Vec<pengvin_core::bench_stats::SegmentWindow>,
    /// The run's HUD level changes, frozen with its samples.
    pub hud_changes: Vec<(u64, pengvin_core::hud::Level)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkResultsAction {
    BackToGame,
    RunAgain,
    ExitTitle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchmarkExportAck {
    Saved,
    Failed,
    Unconfirmed,
}

#[derive(Debug, Clone, Copy)]
pub struct BenchmarkResultsHooks {
    pub show: fn(BenchmarkResults),
    pub poll_export: fn(),
    pub update_export: fn(run_id: &str, acknowledgement: BenchmarkExportAck),
    pub input: fn(u8) -> Option<BenchmarkResultsAction>,
    pub visible: fn() -> bool,
    /// Lets a run still saving its export finish before the results card ends the title.
    pub before_exit: fn(),
}

static RESULTS_HOOKS: OnceLock<BenchmarkResultsHooks> = OnceLock::new();
static RESULTS_SILENT: AtomicBool = AtomicBool::new(false);
static RESULTS_INPUT: Mutex<ResultsInput> = Mutex::new(ResultsInput {
    held: 0,
    activity: None,
    action: None,
});
const RESULTS_IDLE: Duration = Duration::from_secs(60);
const RESULTS_KEYS: [u8; 6] = [0x25, 0x26, 0x27, 0x28, 0x0d, 0x08];

struct ResultsInput {
    held: u8,
    activity: Option<Instant>,
    action: Option<BenchmarkResultsAction>,
}

impl ResultsInput {
    fn poll(
        &mut self,
        down: &[u8],
        now: Instant,
        mut input: impl FnMut(u8) -> Option<BenchmarkResultsAction>,
    ) {
        let held = RESULTS_KEYS
            .iter()
            .enumerate()
            .fold(0, |held, (index, key)| {
                held | (u8::from(down.contains(key)) << index)
            });
        let pressed = held & !std::mem::replace(&mut self.held, held);
        if self.activity.is_none() || self.action.is_some() {
            return;
        }
        for (index, key) in RESULTS_KEYS.into_iter().enumerate() {
            if pressed & (1 << index) != 0 {
                self.activity = Some(now);
                self.action = input(key);
                if self.action.is_some() {
                    break;
                }
            }
        }
    }

    fn next_action(
        &mut self,
        now: Instant,
        origin: BenchmarkOrigin,
    ) -> Option<BenchmarkResultsAction> {
        let action = self
            .action
            .take()
            .filter(|&action| action != BenchmarkResultsAction::ExitTitle || origin.allows_exit())
            .or_else(|| {
                (origin == BenchmarkOrigin::CommandLine
                    && self
                        .activity
                        .is_some_and(|at| now.duration_since(at) >= RESULTS_IDLE))
                .then_some(BenchmarkResultsAction::ExitTitle)
            });
        if action.is_some() {
            self.activity = None;
        }
        action
    }
}

pub fn install_benchmark_results_hooks(
    hooks: BenchmarkResultsHooks,
) -> Result<(), BenchmarkResultsHooks> {
    RESULTS_HOOKS.set(hooks)
}

pub fn set_benchmark_results_silent(silent: bool) {
    RESULTS_SILENT.store(silent, Ordering::Release);
}

pub fn show_benchmark_results(results: BenchmarkResults) {
    if let Some(hooks) = RESULTS_HOOKS.get() {
        (hooks.show)(results);
    }
}

pub fn update_benchmark_results_export(run_id: &str, acknowledgement: BenchmarkExportAck) {
    if let Some(hooks) = RESULTS_HOOKS.get() {
        (hooks.update_export)(run_id, acknowledgement);
        RESULTS_INPUT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .activity = Some(Instant::now());
    }
}

pub fn benchmark_results_key(key: u8) -> bool {
    RESULTS_KEYS.contains(&key)
}

pub fn poll_benchmark_results_keys(down: &[u8]) -> bool {
    // No card before a run was asked for: the input poll pays one load in normal play.
    let Some(hooks) = RESULTS_HOOKS.get().filter(|_| requested()) else {
        return false;
    };
    let mut keys = RESULTS_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    let visible = (hooks.visible)();
    keys.poll(down, Instant::now(), |key| {
        visible.then(|| (hooks.input)(key)).flatten()
    });
    visible
}

pub fn install_benchmark_session_hooks(
    hooks: BenchmarkSessionHooks,
) -> Result<(), BenchmarkSessionHooks> {
    SESSION_HOOKS.set(hooks)
}

/// Install the benchmark evidence sink for this title process.
pub fn install_benchmark_flight_hooks(
    hooks: BenchmarkFlightHooks,
) -> Result<(), BenchmarkFlightHooks> {
    BENCHMARK_HOOKS.set(hooks)
}

/// Hash the actual parsed bytes with the benchmark contract's route identity domain.
pub fn benchmark_route_hash(bytes: &[u8]) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(b"pengvin-benchmark-route-v1\0");
    hash.update(crate::flight_check::DENSE_CITY_AREA.as_bytes());
    hash.update(b"\0");
    hash.update(bytes);
    hash.finalize().to_hex().to_string()
}

pub(crate) const BENCHMARK_ROUTE: &str = include_str!("../../../../config/flight-stress.txt");

pub fn builtin_benchmark_route_hash() -> String {
    benchmark_route_hash(BENCHMARK_ROUTE.as_bytes())
}

pub const BENCHMARK_CLOCK: (u32, u32) = (12, 0);
pub const BENCHMARK_WEATHER: &str = "sunny";
pub const BENCHMARK_MAX_WANTED_LEVEL: i32 = 0;
pub const BENCHMARK_INVINCIBLE: bool = true;

static PRESENT_COUNT_READER: OnceLock<fn() -> u64> = OnceLock::new();
static PRESENT_ID_READER: OnceLock<fn() -> Option<u64>> = OnceLock::new();
static BENCHMARK_READY: AtomicBool = AtomicBool::new(false);
/// Whether a run was asked for and is not done; until then no flight code runs on the script thread.
static BENCHMARK_ACTIVATED: AtomicBool = AtomicBool::new(false);
static BENCHMARK_LOADING: AtomicBool = AtomicBool::new(false);
static ASKS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn requested() -> bool {
    BENCHMARK_ACTIVATED.load(Ordering::SeqCst)
}

/// A benchmark was asked for: the flight starts ticking, and a held script hook is released.
pub fn activate() {
    ASKS.fetch_add(1, Ordering::SeqCst);
    BENCHMARK_ACTIVATED.store(true, Ordering::SeqCst);
    crate::script_hook::release_held();
}

pub(crate) fn asks() -> u64 {
    ASKS.load(Ordering::SeqCst)
}

pub(crate) fn settled(landing_armed: bool) -> bool {
    !landing_armed
        && !BENCHMARK_PREPARING.load(Ordering::SeqCst)
        && !BENCHMARK_LOADING.load(Ordering::SeqCst)
        && BENCHMARK_PREPARATION.lock().unwrap_or_else(|e| e.into_inner()).is_none()
        && BENCHMARK_PREPARATION_ERROR
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|(until, _)| Instant::now() >= *until)
}

pub(crate) fn stand_down() {
    BENCHMARK_ACTIVATED.store(false, Ordering::SeqCst);
}

pub fn benchmark_title_build_id(info: &pengvin_pe::ImageInfo) -> String {
    let codeview = info.codeview.as_ref().map_or_else(
        || "no-codeview".to_owned(),
        pengvin_pe::CodeViewInfo::symbol_key,
    );
    format!(
        "pe-{:08x}-{:08x}-{codeview}",
        info.timestamp, info.size_of_image
    )
}

pub(crate) fn configure_benchmark_probe(sample: fn() -> u64) {
    let _ = PRESENT_COUNT_READER.set(sample);
}

/// Read the most recently assigned run-local base present attempt ID, if one exists.
pub fn install_benchmark_present_id_reader(
    reader: fn() -> Option<u64>,
) -> Result<(), fn() -> Option<u64>> {
    PRESENT_ID_READER.set(reader)
}

fn latest_present_id() -> Option<u64> {
    PRESENT_ID_READER.get().and_then(|reader| reader())
}

fn present_count() -> Option<u64> {
    PRESENT_COUNT_READER.get().map(|reader| reader())
}

pub(crate) fn enable_benchmark() {
    BENCHMARK_READY.store(true, Ordering::Release);
}

pub fn benchmark_curtain_active() -> bool {
    BENCHMARK_LOADING.load(Ordering::Acquire) || BENCHMARK_PREPARING.load(Ordering::Acquire)
}

/// A requested run is preparing its route: no flight owns the screen yet, but the menu stays suspended.
pub(crate) fn preparing() -> bool {
    BENCHMARK_PREPARING.load(Ordering::Acquire)
}

pub fn benchmark_preparation_error() -> Option<Arc<str>> {
    // Only a requested run can fail to prepare: every present before one pays a load, not the lock.
    if !requested() {
        return None;
    }
    let notice = BENCHMARK_PREPARATION_ERROR.lock().unwrap_or_else(|e| e.into_inner());
    notice.as_ref()
        .filter(|(until, _)| Instant::now() < *until)
        .map(|(_, reason)| Arc::clone(reason))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BenchmarkAvailability {
    Available,
    Unavailable(String),
}

pub fn benchmark_availability() -> BenchmarkAvailability {
    if BENCHMARK_READY.load(Ordering::Acquire)
        && BENCHMARK_HOOKS.get().is_some()
        && SESSION_HOOKS.get().is_some()
    {
        BenchmarkAvailability::Available
    } else {
        BenchmarkAvailability::Unavailable("benchmark instrumentation is unavailable".into())
    }
}

struct BenchmarkRoute {
    file: String,
    areas: Vec<Area>,
    hash: String,
    window: Measurement,
    session_id: String,
    last_run: u64,
    shader_object_cache: Option<ShaderObjectCache>,
}

fn read_benchmark_route(launch: bool) -> Result<BenchmarkRoute, String> {
    let path = settings()
        .benchmark_session
        .as_deref()
        .ok_or("no benchmark session")?;
    let json = std::fs::read(path).map_err(|why| format!("reading benchmark session: {why}"))?;
    let session: SessionView =
        serde_json::from_slice(&json).map_err(|why| format!("invalid benchmark session: {why}"))?;
    benchmark_route(session, launch)
}

fn benchmark_route(session: SessionView, launch: bool) -> Result<BenchmarkRoute, String> {
    if session.session_id.trim().is_empty() {
        return Err("the benchmark session has no ID".into());
    }
    let (file, source) = if launch && !session.route_path.as_os_str().is_empty() {
        let file = session.route_path.display().to_string();
        let source = std::fs::read_to_string(&session.route_path)
            .map_err(|why| format!("reading benchmark route {file}: {why}"))?;
        (file, std::borrow::Cow::Owned(source))
    } else {
        (
            "embedded benchmark route".into(),
            std::borrow::Cow::Borrowed(BENCHMARK_ROUTE),
        )
    };
    let hash = benchmark_route_hash(source.as_bytes());
    let areas = parse_route(&source)?;
    let [area] = areas.as_slice() else {
        return Err("a benchmark needs one continuous route".into());
    };
    if benchmark_start(area).is_none() {
        return Err("the benchmark player spawn must start beneath the warmup camera".into());
    }
    let window = measurement(&area.route)?;
    if !window.has_markers
        || window.start <= 0.0
        || hold(&area.route) != 0.0
        || Duration::try_from_secs_f32(length(&area.route)).is_err()
    {
        return Err("a benchmark needs a moving warmup and both measurement markers".into());
    }
    let id_prefix = format!("{}-", session.session_id);
    let last_run = session
        .runs
        .iter()
        .filter_map(|run| run.run_id.strip_prefix(&id_prefix)?.parse().ok())
        .max()
        .unwrap_or(0);
    Ok(BenchmarkRoute {
        file,
        areas,
        hash,
        window,
        session_id: session.session_id,
        last_run,
        shader_object_cache: None,
    })
}

impl BenchmarkFlightHooks {
    fn now(self) -> u64 {
        let absolute_ns = pengvin_linux::clock::monotonic().as_nanos() as u64;
        absolute_ns.saturating_sub(self.origin_ns)
    }

    fn emit(self, event: BenchmarkFlightEvent) {
        (self.event)(self.now(), event);
    }
}

#[derive(Clone, Copy)]
enum BenchmarkPhase {
    Warmup,
    Measured {
        start_ns: u64,
    },
    Cooldown {
        measured_start_ns: u64,
        start_ns: u64,
    },
}

struct Benchmark {
    hooks: BenchmarkFlightHooks,
    phase: BenchmarkPhase,
    measured: f32,
    cooldown: f32,
    landed: bool,
    run_id: String,
    shader_object_cache: Option<ShaderObjectCache>,
    started: bool,
    unfocused_since_ns: Option<u64>,
}

impl Benchmark {
    fn new(route: &BenchmarkRoute, hooks: BenchmarkFlightHooks) -> Self {
        let index = RUN_INDEX
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |index| {
                index.max(route.last_run).checked_add(1)
            })
            .expect("benchmark run index exhausted")
            .max(route.last_run)
            + 1;
        (hooks.route_hash)(route.hash.clone());
        Self {
            hooks,
            phase: BenchmarkPhase::Warmup,
            measured: route.window.start as f32,
            cooldown: route.window.end as f32,
            landed: false,
            run_id: format!("{}-{index}", route.session_id),
            shader_object_cache: route.shader_object_cache.clone(),
            started: false,
            unfocused_since_ns: None,
        }
    }

    fn start_run(&mut self, origin: BenchmarkOrigin, launch: bool) {
        if self.started {
            return;
        }
        self.started = true;
        let epoch = self.hooks.now();
        if let Some(session) = SESSION_HOOKS.get() {
            (session.start_present_sampling)(&BenchmarkStart {
                run_id: &self.run_id,
                epoch,
                origin,
                launch,
                shader_object_cache: self.shader_object_cache.as_ref(),
            });
        }
        self.record(epoch, BenchmarkSessionEvent::RunStarted);
    }

    fn record(&self, at_ns: u64, event: BenchmarkSessionEvent) {
        if let Some(session) = SESSION_HOOKS.get() {
            (session.event)(&self.run_id, at_ns, event);
        }
    }

    fn emit(&self, at_ns: u64, event: BenchmarkFlightEvent) {
        (self.hooks.event)(at_ns, event);
        self.record(at_ns, BenchmarkSessionEvent::Flight(event));
    }

    fn observe_focus(&mut self, now: u64, focused: bool) {
        if focused {
            self.end_focus_loss(now);
        } else {
            self.unfocused_since_ns.get_or_insert(now);
        }
    }

    fn end_focus_loss(&mut self, now: u64) {
        if let Some(start_ns) = self.unfocused_since_ns.take() {
            self.record(now, BenchmarkSessionEvent::FocusLost { start_ns });
        }
    }

    fn set_curtain(&self, shown: bool, reason: &str, reveal: Option<(u32, Pose)>) {
        update_curtain(&BENCHMARK_LOADING, shown, || {
            let at_ns = self.hooks.now();
            let present_id = latest_present_id();
            let present_count = present_count();
            tracing::info!(
                event = "benchmark_curtain",
                run_id = %self.run_id,
                at_ns,
                present_id,
                present_count,
                shown,
                reason,
                "benchmark loading curtain changed"
            );
            if let Some((frame, pose)) = reveal {
                tracing::info!(
                    event = "benchmark_first_flight_pose",
                    run_id = %self.run_id,
                    at_ns,
                    present_id,
                    present_count,
                    frame,
                    camera_xyz = ?pose.at,
                    heading_deg = pose.heading,
                    pitch_deg = pose.pitch,
                    velocity_mps = ?pose.velocity,
                    speed_mps = speed(pose.velocity),
                    "benchmark first flight pose at curtain-off"
                );
            }
        });
    }

    fn advance(&mut self, time: f32, now: u64, loading: bool, focused: bool) -> Option<f32> {
        self.observe_focus(now, focused);
        if loading {
            return None;
        }
        let (at, from, to, phase) = match self.phase {
            BenchmarkPhase::Warmup if time >= self.measured => (
                self.measured,
                BenchmarkSegment::Warmup,
                BenchmarkSegment::Measured,
                BenchmarkPhase::Measured { start_ns: now },
            ),
            BenchmarkPhase::Measured { start_ns } if time >= self.cooldown => (
                self.cooldown,
                BenchmarkSegment::Measured,
                BenchmarkSegment::Cooldown,
                BenchmarkPhase::Cooldown {
                    measured_start_ns: start_ns,
                    start_ns: now,
                },
            ),
            _ => return None,
        };
        tracing::info!(
            event = "benchmark_measurement_boundary",
            run_id = %self.run_id,
            at_ns = now,
            present_id = latest_present_id(),
            present_count = present_count(),
            opened = to == BenchmarkSegment::Measured,
            route_seconds = at,
            "benchmark measured window changed"
        );
        self.emit(now, BenchmarkFlightEvent::SegmentEnded { segment: from });
        self.record(
            now,
            match to {
                BenchmarkSegment::Measured => BenchmarkSessionEvent::MeasureOpened,
                BenchmarkSegment::Cooldown => BenchmarkSessionEvent::MeasureClosed,
                BenchmarkSegment::Warmup => unreachable!("warmup is the initial segment"),
            },
        );
        self.emit(now, BenchmarkFlightEvent::SegmentStarted { segment: to });
        self.phase = phase;
        Some(at)
    }
}

fn update_curtain(curtain: &AtomicBool, shown: bool, record: impl FnOnce()) {
    if curtain.swap(shown, Ordering::AcqRel) != shown {
        record();
    }
}

fn speed([x, y, z]: [f32; 3]) -> f32 {
    x.hypot(y).hypot(z)
}

fn benchmark_start(area: &Area) -> Option<([f32; 3], Pose)> {
    let player = area.player?;
    let camera = pose(&area.route, 0.0);
    (player[..2] == camera.at[..2]).then_some((player, camera))
}

fn at_destination(p: [f32; 3], to: [f32; 3]) -> bool {
    (p[0] - to[0]).hypot(p[1] - to[1]) <= ARRIVE_M
}

#[derive(Debug, PartialEq)]
enum Warmup {
    Loading,
    Displaced,
    Ready([f32; 3]),
}

fn warmup_streaming(
    ped_exists: bool,
    in_menu: bool,
    elapsed: Duration,
    destination: [f32; 3],
    loaded_position: impl FnOnce() -> Option<[f32; 3]>,
) -> Result<Warmup, &'static str> {
    if in_menu || !ped_exists {
        return Err("the player left gameplay while loading the warmup");
    }
    if elapsed >= BENCHMARK_BOOT_LIMIT {
        return Err("warmup collision streaming timed out");
    }
    // The title can restore the save position after acknowledging the teleport.
    Ok(match loaded_position() {
        None => Warmup::Loading,
        Some(p) if at_destination(p, destination) => Warmup::Ready(p),
        Some(_) => Warmup::Displaced,
    })
}

enum BenchmarkEnd {
    Interrupted,
    Finished { start_ns: u64, end_ns: u64 },
}

pub(crate) struct BenchmarkExit {
    hooks: BenchmarkFlightHooks,
    end: BenchmarkEnd,
    run_id: String,
}

impl BenchmarkExit {
    pub(crate) fn request(self) {
        let hooks = self.hooks;
        self.dispatch(
            hooks.accepted_presents,
            |event| hooks.emit(event),
            hooks.flush,
            || {
                pengvin_win32::psm::end_title("Benchmark flight ended");
            },
        );
    }

    fn dispatch(
        self,
        accepted_presents: impl FnOnce(u64, u64) -> u64,
        emit: impl FnOnce(BenchmarkFlightEvent),
        flush: impl FnOnce(),
        shutdown: impl FnOnce(),
    ) {
        let outcome = match self.end {
            BenchmarkEnd::Interrupted => BenchmarkRunOutcome::Interrupted,
            BenchmarkEnd::Finished { start_ns, end_ns } => {
                match accepted_presents(start_ns, end_ns) {
                    accepted_presents @ 0..=1 => {
                        BenchmarkRunOutcome::NoPresentProgress { accepted_presents }
                    }
                    _ => BenchmarkRunOutcome::Completed,
                }
            }
        };
        let event = BenchmarkFlightEvent::RunEnded { outcome };
        emit(event);
        if let Some(session) = SESSION_HOOKS.get().filter(|_| !self.run_id.is_empty()) {
            (session.event)(
                &self.run_id,
                self.hooks.now(),
                BenchmarkSessionEvent::Flight(event),
            );
            (session.stop_present_sampling)(&self.run_id);
        }
        if self.run_id.is_empty() {
            flush();
            shutdown();
        }
    }
}

pub(crate) struct Flight {
    file: String,
    areas: Vec<Area>,
    phase: Phase,
    benchmark: Option<Benchmark>,
    return_to: Option<PlayerPosition>,
    origin: BenchmarkOrigin,
    launch: bool,
}

struct PlayerPosition {
    ped: crate::route::tour::Ped,
    at: [f32; 3],
    heading: f32,
    look: Option<crate::turn::SavedPlayerLook>,
    clock: Option<(u32, u32)>,
    weather: Option<std::num::NonZeroU32>,
    conditions_applied: bool,
}

impl PlayerPosition {
    fn capture(n: &Natives<'_>) -> Self {
        let ped = n.player();
        let at = n.coords(ped);
        let heading =
            f32::from_bits(n.call(Native::GetHeading, &mut cells(&ped), 2, 1).0[0] as u32);
        let (hours, minutes) = n.clock();
        let clock = ((0..24).contains(&hours) && (0..60).contains(&minutes))
            .then_some((hours as u32, minutes as u32));
        Self {
            ped,
            at,
            heading,
            look: None,
            clock,
            weather: std::num::NonZeroU32::new(
                n.call(Native::GetWeather, &mut cells(&[]), 0, 1).0[0] as u32,
            ),
            conditions_applied: false,
        }
    }

    fn restore(&self, n: &Natives<'_>) {
        self.restore_transform(|native, args| {
            n.call(native, &mut cells(args), args.len(), 0);
        });
    }

    fn restore_conditions(&mut self, n: &Natives<'_>, same_player: bool) {
        if !std::mem::take(&mut self.conditions_applied) {
            return;
        }
        // The bridge cannot read seconds, the weather blend, or invincibility; write them back.
        if let Some((hours, minutes)) = self.clock {
            n.set_clock(hours, minutes);
        }
        if let Some(weather) = self.weather {
            n.set_weather(weather.get());
        }
        n.max_wanted_level(restored_max_wanted(crate::mod_menu::wanted_cap()));
        if same_player {
            n.invincible(self.ped, false);
        }
    }

    fn restore_transform(&self, mut write: impl FnMut(Native, &[u64])) {
        let [xy, z] = vector(self.at);
        let [first, second] = self.ped;
        write(
            Native::SetEntityCoordsNoOffset,
            &[first, second, xy, z, 0, 0, 0, 0],
        );
        write(
            Native::SetEntityHeading,
            &[first, second, u64::from(self.heading.to_bits())],
        );
    }
}

/// The cap a returning flight puts back when the menu did not set one.
const TITLE_MAX_WANTED_LEVEL: i32 = 5;

/// The wanted cap a returning flight restores: the mod menu's choice, or the title's own default.
fn restored_max_wanted(menu: Option<i32>) -> i32 {
    menu.unwrap_or(TITLE_MAX_WANTED_LEVEL)
}

pub(crate) fn benchmark_gameplay_ready(ped_exists: bool, n: &Natives<'_>) -> bool {
    ped_exists && collision_loaded(n, n.player())
}

fn collision_loaded(n: &Natives<'_>, ped: crate::route::tour::Ped) -> bool {
    n.call(
        Native::HasCollisionLoadedAroundEntity,
        &mut cells(&ped),
        2,
        1,
    )
    .0[0]
        & 0xff
        != 0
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
    let script = settings().script.as_ref()?;
    let crate::route::Route::Flight(text) = &script.route else {
        return None;
    };
    if script.benchmark_flight {
        let setup = read_benchmark_route(true);
        return match (setup, BENCHMARK_HOOKS.get()) {
            (Ok(route), Some(&hooks)) => {
                let mut flight = Flight::benchmark(route, hooks, BenchmarkOrigin::CommandLine);
                flight.launch = true;
                Some(flight)
            }
            (Err(why), _) => {
                tracing::error!(%why, "benchmark startup is unavailable");
                None
            }
            (_, None) => {
                tracing::error!("benchmark startup has no evidence sink");
                None
            }
        };
    }
    let file = text.to_string();
    match text.read().and_then(|t| parse_route(&t)) {
        Ok(areas) => Some(Flight {
            file,
            areas,
            phase: Phase::Wait {
                since: None,
                ticks: 0,
            },
            benchmark: None,
            return_to: None,
            origin: BenchmarkOrigin::InGame,
            launch: false,
        }),
        Err(why) => {
            tracing::error!("camera flight: off: {file}: {why}");
            crate::route::lost(format_args!("{file}: {why}"));
            None
        }
    }
}

pub(crate) fn abort_setup() {
    if let Some(&hooks) = BENCHMARK_HOOKS.get() {
        hooks.emit(BenchmarkFlightEvent::RouteAborted);
        BenchmarkExit {
            hooks,
            end: BenchmarkEnd::Interrupted,
            run_id: String::new(),
        }
        .request();
    } else {
        pengvin_win32::psm::end_title("Benchmark flight setup failed");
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
        "camera flight: {} from {}, {} s in all",
        areas.join(", "),
        flight.file,
        total(&flight.areas)
    );
    let mut slot = FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    if let Phase::BenchmarkStart { since } = flight.phase
        && flight.launch
    {
        // The input poll sees the frontend before the script hook can tick.
        BENCHMARK_FRONTEND.get_or_init(|| Mutex::new(Some(BenchmarkFrontend::new(since))));
    }
    *slot = Some(flight);
}

pub fn request_benchmark() -> Result<(), String> {
    request_benchmark_from(BenchmarkOrigin::InGame)
}

pub fn request_benchmark_from(origin: BenchmarkOrigin) -> Result<(), String> {
    request(BenchmarkRequest::Start(origin))
}

#[derive(Clone, Copy)]
enum BenchmarkRequest {
    Start(BenchmarkOrigin),
    RunAgain,
}

const BENCHMARK_PREPARATION_TIMEOUT: Duration = Duration::from_secs(30);
const BENCHMARK_PREPARATION_NOTICE: Duration = Duration::from_secs(6);

struct BenchmarkPreparation {
    request: BenchmarkRequest,
    deadline: Instant,
    route: mpsc::Receiver<Result<BenchmarkRoute, String>>,
}

impl BenchmarkPreparation {
    fn poll(&self, now: Instant) -> Option<Result<BenchmarkRoute, String>> {
        match self.route.try_recv() {
            Ok(route) => Some(route),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("Benchmark preparation stopped.".into())),
            Err(mpsc::TryRecvError::Empty) if now >= self.deadline => {
                Some(Err("Benchmark preparation timed out.".into()))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

static BENCHMARK_PREPARING: AtomicBool = AtomicBool::new(false);
static BENCHMARK_PREPARATION: Mutex<Option<BenchmarkPreparation>> = Mutex::new(None);
static BENCHMARK_PREPARATION_ERROR: Mutex<Option<(Instant, Arc<str>)>> = Mutex::new(None);

fn request(request: BenchmarkRequest) -> Result<(), String> {
    if let BenchmarkAvailability::Unavailable(why) = benchmark_availability() {
        return Err(why);
    }
    let session = SESSION_HOOKS.get().ok_or("no benchmark session hooks")?;
    let pending = BENCHMARK_PREPARATION.lock().unwrap_or_else(|e| e.into_inner());
    if pending.is_some() {
        return Err("benchmark preparation is already in progress".into());
    }
    {
        let slot = FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        benchmark_request_origin(&slot, request)?;
    }

    let (ready, route) = mpsc::channel();
    std::thread::Builder::new()
        .name("benchmark-prepare".into())
        .spawn(move || {
            // Run again is prepared already; the call still refuses it when the evidence worker is gone.
            let prepared = (session.prepare)();
            let route = prepared.and_then(|()| {
                let mut route = read_benchmark_route(false)?;
                route.shader_object_cache = (session.observe_shader_object_cache)();
                Ok(route)
            });
            let _ = ready.send(route);
        })
        .map_err(|why| format!("could not start benchmark preparation: {why}"))?;
    *BENCHMARK_PREPARATION_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = None;
    BENCHMARK_PREPARING.store(true, Ordering::SeqCst);
    let preparation = BenchmarkPreparation {
        request,
        deadline: Instant::now() + BENCHMARK_PREPARATION_TIMEOUT,
        route,
    };
    publish_preparation(pending, preparation, pengvin_core::menu::suspend);
    // After the lock drops: activate() bumps ASKS, so a hold that read the older count releases the hook again.
    activate();
    Ok(())
}

/// Suspends the menu before the lock drops, so the script thread cannot start the flight while it can open.
fn publish_preparation(
    mut pending: pengvin_probe::MutexGuard<'_, Option<BenchmarkPreparation>>,
    preparation: BenchmarkPreparation,
    suspend_menu: impl FnOnce(),
) {
    *pending = Some(preparation);
    suspend_menu();
}

fn service_benchmark_preparation() {
    let mut pending = BENCHMARK_PREPARATION.lock().unwrap_or_else(|e| e.into_inner());
    let Some(preparation) = pending.as_ref() else { return };
    let Some(route) = preparation.poll(Instant::now()) else { return };
    let request = preparation.request;
    *pending = None;
    let result = route.and_then(|route| {
        let hooks = *BENCHMARK_HOOKS.get().ok_or("no benchmark evidence sink")?;
        let mut slot = FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        replace_with_benchmark(&mut slot, hooks, request, || Ok(route))
    });
    if let Err(why) = result {
        tracing::warn!(%why, "benchmark preparation failed");
        *BENCHMARK_PREPARATION_ERROR.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now() + BENCHMARK_PREPARATION_NOTICE, why.into()));
        if matches!(request, BenchmarkRequest::RunAgain)
            && let Err(why) = restore_after_benchmark()
        {
            tracing::warn!(%why, "could not restore after benchmark preparation failed");
        }
    }
    BENCHMARK_PREPARING.store(false, Ordering::Release);
}

fn benchmark_request_origin(
    slot: &Option<Flight>,
    request: BenchmarkRequest,
) -> Result<BenchmarkOrigin, String> {
    if slot
        .as_ref()
        .is_some_and(|flight| !matches!(flight.phase, Phase::Done | Phase::Results))
    {
        return Err("a camera flight is already active".into());
    }
    match request {
        BenchmarkRequest::Start(origin) => Ok(origin),
        BenchmarkRequest::RunAgain => slot
            .as_ref()
            .filter(|flight| matches!(flight.phase, Phase::Results))
            .map(|flight| flight.origin)
            .ok_or_else(|| "no benchmark report is ready to repeat".into()),
    }
}

fn replace_with_benchmark(
    slot: &mut Option<Flight>,
    hooks: BenchmarkFlightHooks,
    request: BenchmarkRequest,
    route: impl FnOnce() -> Result<BenchmarkRoute, String>,
) -> Result<(), String> {
    let origin = benchmark_request_origin(slot, request)?;
    let mut flight = Flight::benchmark(route()?, hooks, origin);
    if let Some(previous) = slot.as_mut() {
        flight.return_to = previous.return_to.take();
    }
    *slot = Some(flight);
    Ok(())
}

/// The return teleport needs a running world; an open menu would stall it until the tick cap.
fn title_menu_open() -> bool {
    crate::keyboard_events::IN_MENU.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestoreGate {
    Start,
    WaitForGameplay,
    PlayerGone,
}

fn restore_gate(same_player: bool, menu_open: bool) -> RestoreGate {
    match (same_player, menu_open) {
        (false, _) => RestoreGate::PlayerGone,
        (true, true) => RestoreGate::WaitForGameplay,
        (true, false) => RestoreGate::Start,
    }
}

pub fn restore_after_benchmark() -> Result<(), String> {
    let mut slot = FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    let flight = slot.as_mut().ok_or("no benchmark flight")?;
    flight.request_restore()?;
    if matches!(flight.phase, Phase::RestoreRequested) && !title_menu_open() {
        BENCHMARK_LOADING.store(true, Ordering::Release);
    }
    Ok(())
}

fn service_results(
    flight: &mut Flight,
    keys: &mut ResultsInput,
    silent: bool,
    now: Instant,
) -> Option<BenchmarkResultsAction> {
    let action = if silent && flight.launch && flight.origin == BenchmarkOrigin::CommandLine {
        Some(BenchmarkResultsAction::ExitTitle)
    } else {
        keys.next_action(now, flight.origin)
    };
    if action == Some(BenchmarkResultsAction::ExitTitle) {
        flight.phase = Phase::ExitRequested;
    }
    action
}

pub(crate) fn service_benchmark_results() {
    service_benchmark_preparation();
    let action = {
        let mut slot = FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let Some(flight) = slot
            .as_mut()
            .filter(|flight| matches!(flight.phase, Phase::Results))
        else {
            return;
        };
        let mut keys = RESULTS_INPUT.lock().unwrap_or_else(|e| e.into_inner());
        service_results(
            flight,
            &mut keys,
            RESULTS_SILENT.load(Ordering::Acquire),
            Instant::now(),
        )
    };
    let result = match action {
        Some(BenchmarkResultsAction::BackToGame) => restore_after_benchmark(),
        Some(BenchmarkResultsAction::RunAgain) => {
            request(BenchmarkRequest::RunAgain).or_else(|why| {
                tracing::error!(%why, "benchmark restart failed");
                restore_after_benchmark()
            })
        }
        Some(BenchmarkResultsAction::ExitTitle) => {
            if let Some(hooks) = RESULTS_HOOKS.get() {
                (hooks.before_exit)();
            }
            pengvin_win32::psm::end_title("Benchmark results closed");
            Ok(())
        }
        None => {
            if let Some(hooks) = RESULTS_HOOKS.get() {
                (hooks.poll_export)();
            }
            return;
        }
    };
    if let Err(why) = result {
        tracing::error!(%why, "benchmark results action failed");
    }
}

pub(crate) fn tick(
    frame: u32,
    ped_exists: bool,
    n: &Natives<'_>,
    tick_world: bool,
) -> (bool, Option<BenchmarkExit>) {
    let Ok(mut flight) = FLIGHT.try_lock() else {
        return (true, None);
    };
    if let Some(flight) = flight.as_mut()
        && !matches!(flight.phase, Phase::Done)
    {
        (
            true,
            tick_world
                .then(|| flight.tick(frame, ped_exists, n))
                .flatten(),
        )
    } else {
        (false, None)
    }
}

impl Flight {
    fn request_restore(&mut self) -> Result<(), String> {
        if !matches!(self.phase, Phase::Results) {
            return Err("no benchmark report is ready to leave".into());
        }
        self.phase = if self.return_to.is_some() {
            Phase::RestoreRequested
        } else {
            Phase::Done
        };
        Ok(())
    }

    fn benchmark(route: BenchmarkRoute, hooks: BenchmarkFlightHooks, origin: BenchmarkOrigin) -> Self {
        let benchmark = Benchmark::new(&route, hooks);
        Flight {
            file: route.file,
            areas: route.areas,
            phase: Phase::BenchmarkStart {
                since: Instant::now(),
            },
            benchmark: Some(benchmark),
            return_to: None,
            origin,
            launch: false,
        }
    }

    fn finish(&mut self, end: BenchmarkEnd) -> Option<BenchmarkExit> {
        self.phase = if self.benchmark.is_some() {
            Phase::Results
        } else {
            Phase::Done
        };
        if let Some(benchmark) = &mut self.benchmark {
            benchmark.end_focus_loss(benchmark.hooks.now());
            benchmark.set_curtain(false, "flight_ended", None);
        } else {
            BENCHMARK_LOADING.store(false, Ordering::Release);
        }
        stop_benchmark_menu_accept();
        crate::turn::cancel_player_look_exchange();
        self.benchmark.take().map(|b| BenchmarkExit {
            hooks: b.hooks,
            end,
            run_id: b.run_id,
        })
    }

    fn abort(&mut self) -> Option<BenchmarkExit> {
        if let Some(b) = &self.benchmark {
            b.emit(b.hooks.now(), BenchmarkFlightEvent::RouteAborted);
        }
        self.finish(BenchmarkEnd::Interrupted)
    }

    fn tick(&mut self, frame: u32, ped_exists: bool, n: &Natives<'_>) -> Option<BenchmarkExit> {
        let title = Title(n.title_base());
        let in_menu =
            self.benchmark.is_some() && crate::keyboard_events::IN_MENU.load(Ordering::Relaxed);
        match &mut self.phase {
            Phase::Done | Phase::Results | Phase::ExitRequested => {}
            Phase::BenchmarkStart { since } => {
                let benchmark = self.benchmark.as_mut().expect("a benchmark start");
                benchmark.start_run(self.origin, self.launch);
                let focused = pengvin_win32::window::focused();
                let gameplay = focused && benchmark_gameplay_ready(ped_exists, n);
                if !in_menu && gameplay {
                    stop_benchmark_menu_accept();
                    benchmark.set_curtain(true, "prepare_warmup", None);
                    if self.return_to.is_none() {
                        let state = PlayerPosition::capture(n);
                        if !state
                            .at
                            .into_iter()
                            .chain([state.heading])
                            .all(f32::is_finite)
                        {
                            tracing::error!(
                                "benchmark startup: gameplay position could not be saved"
                            );
                            return self.abort();
                        }
                        self.return_to = Some(state);
                        if crate::turn::request_player_look_snapshot() {
                            self.phase = Phase::CaptureLook {
                                since: Instant::now(),
                            };
                            return None;
                        }
                        tracing::warn!(
                            "benchmark startup: the player camera snapshot is unavailable"
                        );
                    }
                    self.teleport_to_start(frame, n, None);
                } else if since.elapsed() >= BENCHMARK_BOOT_LIMIT {
                    tracing::error!(
                        "benchmark startup: timed out waiting for gameplay or a new frontend state"
                    );
                    benchmark.record(
                        benchmark.hooks.now(),
                        BenchmarkSessionEvent::StartupTimedOut,
                    );
                    return self.abort();
                }
            }
            Phase::CaptureLook { since } => {
                if !ped_exists || in_menu {
                    return self.abort();
                }
                if let Some(look) = crate::turn::take_player_look_snapshot() {
                    self.return_to.as_mut().expect("a saved player").look = Some(look);
                    self.teleport_to_start(frame, n, None);
                } else if since.elapsed() >= CAMERA_EXCHANGE_LIMIT {
                    crate::turn::cancel_player_look_exchange();
                    tracing::warn!("benchmark startup: the player camera snapshot timed out");
                    self.teleport_to_start(frame, n, None);
                }
            }
            Phase::Wait { since, ticks } => {
                if !ped_exists || in_menu {
                    (*since, *ticks) = (None, 0);
                    return None;
                }
                let up = *since.get_or_insert_with(Instant::now);
                *ticks += 1;
                if up.elapsed() < AFTER || *ticks < AFTER_TICKS {
                    return None;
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
                self.phase = Phase::Teleport {
                    trip: Teleport::start(n, to),
                    loading_since: None,
                };
            }
            Phase::Teleport {
                trip: tp,
                loading_since,
            } => {
                let expired = loading_since.is_some_and(|since| since.elapsed() >= BENCHMARK_BOOT_LIMIT);
                if self.benchmark.is_some() && (in_menu || !ped_exists || expired) {
                    if expired {
                        tracing::error!("benchmark warmup collision streaming timed out during teleport retry");
                    }
                    if n.teleport_active() {
                        n.stop_teleport();
                    }
                    return self.abort();
                }
                let waited = tp.waited + 1;
                match tp.step(n, self.benchmark.is_some()) {
                    Arrival::Under => {}
                    Arrival::Not(p) => {
                        tracing::error!(
                            "camera flight: off: the player is not at its place after {waited} ticks (at x={} y={}), {}",
                            p[0],
                            p[1],
                            stamp(frame)
                        );
                        return self.abort();
                    }
                    Arrival::There {
                        at: p,
                        was_active,
                        acknowledged,
                    } => {
                        tracing::info!(
                            "camera flight: the player arrived after {waited} ticks at x={:.1} y={:.1} z={:.1}, {}",
                            p[0],
                            p[1],
                            p[2],
                            stamp(frame)
                        );
                        if let Some(benchmark) = &self.benchmark {
                            tracing::info!(
                                event = "benchmark_teleport_completed",
                                run_id = %benchmark.run_id,
                                at_ns = benchmark.hooks.now(),
                                frame,
                                destination_xyz = ?tp.to,
                                player_xyz = ?p,
                                waited_ticks = waited,
                                teleport_was_active = was_active,
                                teleport_update_acknowledged = acknowledged,
                                "benchmark player arrived at the warmup start"
                            );
                            n.request_collision(tp.to);
                            self.phase = Phase::Load {
                                since: loading_since.unwrap_or_else(Instant::now),
                            };
                        } else {
                            return self.begin_flight(frame, n, &title);
                        }
                    }
                }
            }
            Phase::Load { since } => {
                let to = self.areas[0].player.expect("a certified warmup start");
                match warmup_streaming(ped_exists, in_menu, since.elapsed(), to, || {
                    let ped = n.player();
                    collision_loaded(n, ped).then(|| n.coords(ped))
                }) {
                    Ok(Warmup::Loading) => {}
                    Ok(Warmup::Displaced) => {
                        let started = *since;
                        tracing::warn!("benchmark player moved during streaming, retrying the warmup teleport");
                        self.teleport_to_start(frame, n, Some(started));
                    }
                    Ok(Warmup::Ready(position)) => {
                        let benchmark = self.benchmark.as_ref().expect("benchmark streaming phase");
                        tracing::info!(
                            event = "benchmark_streaming_ready",
                            run_id = %benchmark.run_id,
                            at_ns = benchmark.hooks.now(),
                            frame,
                            player_xyz = ?position,
                            readiness_signal = "HAS_COLLISION_LOADED_AROUND_ENTITY",
                            collision_loaded = true,
                            "benchmark warmup collision is ready"
                        );
                        return self.begin_flight(frame, n, &title);
                    }
                    Err(why) => {
                        tracing::error!(%why, "benchmark warmup streaming failed");
                        return self.abort();
                    }
                }
            }
            Phase::RestoreRequested => {
                let state = self.return_to.as_mut().expect("a saved gameplay position");
                let same_player = ped_exists && n.player() == state.ped;
                match restore_gate(same_player, title_menu_open()) {
                    RestoreGate::WaitForGameplay => {
                        // Never dim the menu the player has to close before the world runs again.
                        BENCHMARK_LOADING.store(false, Ordering::Release);
                    }
                    RestoreGate::PlayerGone => {
                        state.restore_conditions(n, false);
                        tracing::error!("benchmark restore: the original player is unavailable");
                        self.finish(BenchmarkEnd::Interrupted);
                        self.phase = Phase::Done;
                        self.return_to = None;
                    }
                    RestoreGate::Start => {
                        state.restore_conditions(n, true);
                        let (at, heading) = (state.at, state.heading);
                        BENCHMARK_LOADING.store(true, Ordering::Release);
                        self.phase = Phase::Restore(Teleport::with_heading(n, at, heading));
                    }
                }
            }
            Phase::Restore(tp) => {
                if title_menu_open() {
                    if n.teleport_active() {
                        n.stop_teleport();
                    }
                    BENCHMARK_LOADING.store(false, Ordering::Release);
                    self.phase = Phase::RestoreRequested;
                    return None;
                }
                if !ped_exists {
                    if n.teleport_active() {
                        n.stop_teleport();
                    }
                    self.finish_restore(false);
                    return None;
                }
                match tp.step(n, true) {
                    Arrival::Under => {}
                    Arrival::There { .. } => {
                        let at = self
                            .return_to
                            .as_ref()
                            .expect("a saved gameplay position")
                            .at;
                        n.request_collision(at);
                        self.phase = Phase::RestoreLoad {
                            since: Instant::now(),
                        };
                    }
                    Arrival::Not(_) => {
                        tracing::error!("benchmark restore: the return teleport failed");
                        self.finish_restore(false);
                    }
                }
            }
            Phase::RestoreLoad { since } => {
                let state = self.return_to.as_mut().expect("a saved gameplay position");
                if !ped_exists || n.player() != state.ped || since.elapsed() >= BENCHMARK_BOOT_LIMIT
                {
                    tracing::error!(
                        "benchmark restore: the original player or collision is unavailable"
                    );
                    self.finish_restore(false);
                } else if collision_loaded(n, state.ped) {
                    state.restore(n);
                    if let Some(look) = state.look.take() {
                        crate::turn::restore_player_look(look);
                        self.phase = Phase::RestoreLook {
                            since: Instant::now(),
                        };
                    } else {
                        self.finish_restore(false);
                    }
                }
            }
            Phase::RestoreLook { since } => {
                if let Some(applied) = crate::turn::player_look_restored() {
                    self.finish_restore(applied);
                } else if since.elapsed() >= CAMERA_EXCHANGE_LIMIT {
                    self.finish_restore(false);
                }
            }
            Phase::Fly(f) => {
                let loading = self.benchmark.is_some() && benchmark_curtain_active();
                let mut t = if loading {
                    0.0
                } else {
                    f.made.elapsed().as_secs_f32()
                };
                if let Some(loss) = flight_loss(
                    ped_exists,
                    || camera_call(n, Native::DoesCamExist, f.camera, &[], 1) as u32 != 0,
                    in_menu,
                ) {
                    end(f, n, &title, ped_exists);
                    let why = match loss {
                        FlightLoss::PlayerGone => "the player's ped went away",
                        FlightLoss::CameraRemoved => {
                            if let Some(b) = &self.benchmark {
                                b.emit(b.hooks.now(), BenchmarkFlightEvent::CameraRetaken);
                            }
                            "the title removed the camera"
                        }
                        FlightLoss::MenuOpened => "the title opened its menu",
                    };
                    tracing::error!(
                        in_menu,
                        "camera flight: lost: {why} {t:.1} s in, {}",
                        stamp(frame)
                    );
                    crate::route::lost(format_args!("{why} {t:.1} s in"));
                    return self.abort();
                }
                if let Some(b) = &mut self.benchmark {
                    if title.read(f.director + RENDER_STATE) > 1 {
                        end(f, n, &title, true);
                        b.emit(b.hooks.now(), BenchmarkFlightEvent::CameraRetaken);
                        tracing::error!(
                            "camera flight: lost: the title stopped rendering the script camera, {}",
                            stamp(frame)
                        );
                        return self.abort();
                    }
                    if let Some(at) = b.advance(
                        t,
                        b.hooks.now(),
                        loading,
                        pengvin_win32::window::focused(),
                    ) {
                        f.made = Instant::now().checked_sub(Duration::from_secs_f32(at)).unwrap();
                        t = at;
                    }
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
                    match tp.step(n, false) {
                        Arrival::Under => {}
                        Arrival::There { at: p, .. } => {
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
                    if let Some(b) = &mut self.benchmark
                        && let BenchmarkPhase::Cooldown {
                            measured_start_ns,
                            start_ns,
                        } = b.phase
                    {
                        if !b.landed {
                            let route = &self.areas[0].route;
                            let last = stationary_pose(
                                route.last().expect("a parsed route has waypoints"),
                            );
                            place(n, f.camera, &last);
                            title.focus(last.at, last.velocity);
                            b.landed = true;
                            return None;
                        }
                        let now = b.hooks.now();
                        b.emit(
                            now,
                            BenchmarkFlightEvent::SegmentEnded {
                                segment: BenchmarkSegment::Cooldown,
                            },
                        );
                        b.record(now, BenchmarkSessionEvent::FlightFinished);
                        end(f, n, &title, true);
                        tracing::info!("camera flight: done, {}", stamp(frame));
                        return self.finish(BenchmarkEnd::Finished {
                            start_ns: measured_start_ns,
                            end_ns: start_ns,
                        });
                    }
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
                    return self.finish(BenchmarkEnd::Interrupted);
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
                if loading && let Some(benchmark) = &self.benchmark {
                    f.made = Instant::now();
                    benchmark.set_curtain(false, "warmup_ready", Some((frame, p)));
                }
            }
        }
        None
    }

    fn teleport_to_start(&mut self, frame: u32, n: &Natives<'_>, loading_since: Option<Instant>) {
        let (to, warmup) = benchmark_start(&self.areas[0]).expect("a certified warmup start");
        let heading = warmup.heading.to_radians();
        let benchmark = self.benchmark.as_ref().expect("a benchmark teleport");
        tracing::info!(
            event = "benchmark_teleport_requested",
            run_id = %benchmark.run_id,
            at_ns = benchmark.hooks.now(),
            frame,
            destination_xyz = ?to,
            warmup_camera_xyz = ?warmup.at,
            heading_rad = heading,
            "benchmark requested teleport to the warmup start"
        );
        self.phase = Phase::Teleport {
            trip: Teleport::with_heading(n, to, heading),
            loading_since,
        };
    }

    fn finish_restore(&mut self, camera_restored: bool) {
        crate::turn::cancel_player_look_exchange();
        if !camera_restored {
            tracing::warn!("benchmark restore: the original player camera restore is unproven");
        }
        self.return_to = None;
        self.phase = Phase::Done;
        BENCHMARK_LOADING.store(false, Ordering::Release);
    }

    fn begin_flight(
        &mut self,
        frame: u32,
        n: &Natives<'_>,
        title: &Title,
    ) -> Option<BenchmarkExit> {
        match self.begin(frame, n, title) {
            Ok(flying) => {
                self.phase = Phase::Fly(flying);
                if let Some(b) = &self.benchmark {
                    b.emit(
                        b.hooks.now(),
                        BenchmarkFlightEvent::SegmentStarted {
                            segment: BenchmarkSegment::Warmup,
                        },
                    );
                }
                None
            }
            Err(why) => {
                tracing::error!("camera flight: off: {why}, {}", stamp(frame));
                self.abort()
            }
        }
    }

    fn begin(&mut self, frame: u32, n: &Natives<'_>, title: &Title) -> Result<Flying, String> {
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
        title.focus(p.at, p.velocity);
        let player = n.player();
        n.set_clock(BENCHMARK_CLOCK.0, BENCHMARK_CLOCK.1);
        n.set_weather(crate::route::downtown::joaat(BENCHMARK_WEATHER.as_bytes()));
        n.max_wanted_level(BENCHMARK_MAX_WANTED_LEVEL);
        n.invincible(player, BENCHMARK_INVINCIBLE);
        if let Some(benchmark) = &self.benchmark {
            if let Some(state) = &mut self.return_to {
                state.conditions_applied = true;
            }
            tracing::info!(
                event = "benchmark_launch_conditions",
                run_id = %benchmark.run_id,
                at_ns = benchmark.hooks.now(),
                clock = %format_args!("{:02}:{:02}:00", BENCHMARK_CLOCK.0, BENCHMARK_CLOCK.1),
                weather = BENCHMARK_WEATHER,
                max_wanted_level = BENCHMARK_MAX_WANTED_LEVEL,
                invincible = BENCHMARK_INVINCIBLE,
                "benchmark applied fixed launch conditions"
            );
        }
        n.freeze(player, true);
        tracing::info!(
            "camera flight: camera {camera} at {} (create flag {allowed}, focus mode was {focus_was}), the player frozen; {}",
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn benchmark_preparation_poll_returns_pending_reply_or_timeout_without_waiting() {
        let now = Instant::now();
        let (reply, route) = mpsc::channel();
        let pending = BenchmarkPreparation {
            request: BenchmarkRequest::Start(BenchmarkOrigin::InGame),
            deadline: now + BENCHMARK_PREPARATION_TIMEOUT,
            route,
        };

        assert!(pending.poll(now).is_none());
        assert!(matches!(pending.poll(pending.deadline), Some(Err(why)) if why.contains("timed out")));
        reply.send(Err("fixture refusal".into())).unwrap();
        assert!(matches!(pending.poll(now), Some(Err(why)) if why == "fixture refusal"));
    }

    #[test]
    fn a_published_preparation_suspends_the_menu_before_the_script_thread_can_take_it() {
        // Arrange: a preparation slot of its own and a ready route.
        let slot = Mutex::new(None);
        let (_reply, route) = mpsc::channel();
        let preparation = BenchmarkPreparation {
            request: BenchmarkRequest::Start(BenchmarkOrigin::InGame),
            deadline: Instant::now() + BENCHMARK_PREPARATION_TIMEOUT,
            route,
        };
        let mut suspended_while_held = None;

        // Act
        publish_preparation(slot.lock().unwrap(), preparation, || {
            suspended_while_held = Some(slot.try_lock().is_err());
        });

        // Assert: the script thread, which takes the slot under its lock, could not have seen it yet.
        assert_eq!(suspended_while_held, Some(true), "the menu is suspended under the preparation lock");
        assert!(slot.lock().unwrap().is_some());
    }

    #[test]
    fn input_poll_accepts_once_per_focused_frontend_entry() {
        let start = Instant::now();
        let mut frontend = BenchmarkFrontend::new(start);
        let ms = Duration::from_millis;
        let released = ms(30) + ACCEPT_PULSE;
        let cases = [
            ("boot", ms(10), false, true, false),
            ("unfocused prompt", ms(20), true, false, false),
            ("prompt gains focus", ms(30), true, true, true),
            ("keypress still held", ms(40), true, true, true),
            ("keypress released", released, true, true, false),
            ("same prompt", released + ms(10), true, true, false),
            ("left prompt", released + ms(20), false, true, false),
            ("new prompt", released + ms(30), true, true, true),
            ("prompt loses focus", released + ms(40), true, false, false),
            (
                "same prompt regains focus",
                released + ms(50),
                true,
                true,
                false,
            ),
            ("left second prompt", released + ms(60), false, true, false),
            ("third prompt", released + ms(70), true, true, true),
            (
                "prompt leaves during press",
                released + ms(80),
                false,
                true,
                false,
            ),
            ("startup expired", BENCHMARK_BOOT_LIMIT, true, true, false),
        ];
        for (case, elapsed, in_menu, focused, accept) in cases {
            assert_eq!(
                frontend.accept(start + elapsed, in_menu, focused),
                accept,
                "{case}"
            );
        }
    }

    #[test]
    fn first_sample_uses_the_moving_warmup_tangent() {
        let route = parse_route("player 0 0 0\na 1 2 3 0 0 0\nb 5 8 11 0 0 2").unwrap();
        let first = flight_pose(&route, 0.0);
        assert_eq!(first.at, [1.0, 2.0, 3.0]);
        assert_eq!(first.velocity, [2.0, 3.0, 4.0]);
        assert_eq!(speed(first.velocity), 2.0_f32.hypot(3.0).hypot(4.0));
    }

    #[test]
    fn teleport_uses_the_player_spawn_beneath_the_warmup_camera() {
        let mut areas = parse_route("player 1 2 0\na 1 2 3 0 0 0\nb 5 8 11 0 0 2").unwrap();
        let (destination, camera) = benchmark_start(&areas[0]).unwrap();
        assert_eq!(destination, [1.0, 2.0, 0.0]);
        assert_eq!(camera.at, [1.0, 2.0, 3.0]);
        areas[0].player = Some([5.0, 2.0, 0.0]);
        assert!(benchmark_start(&areas[0]).is_none());
    }

    #[test]
    fn curtain_records_only_changes_and_keeps_measurement_closed() {
        let curtain = AtomicBool::new(false);
        let mut edges = Vec::new();
        for shown in [false, true, true, false, false] {
            update_curtain(&curtain, shown, || {
                edges.push(curtain.load(Ordering::Acquire))
            });
        }
        assert_eq!(edges, [true, false]);

        let mut benchmark = benchmark_flight().benchmark.unwrap();
        let mut recorded = Vec::new();
        for now in [10, 20, 30] {
            recorded.push(benchmark.advance(99.0, now, true, true));
        }
        assert_eq!(recorded, [None; 3]);
        assert!(matches!(benchmark.phase, BenchmarkPhase::Warmup));
    }

    #[test]
    fn warmup_requires_collision_readiness_while_gameplay_is_available() {
        let now = Duration::ZERO;
        let to = [275.57, 211.60, 2.36];
        let saved = [-2352.71, -5522.37, 7.05];
        let landed = [275.6, 211.6, 3.4];
        assert_eq!(warmup_streaming(true, false, now, to, || None), Ok(Warmup::Loading));
        assert_eq!(warmup_streaming(true, false, now, to, || Some(saved)), Ok(Warmup::Displaced));
        assert_eq!(warmup_streaming(true, false, now, to, || Some(landed)), Ok(Warmup::Ready(landed)));
        assert!(warmup_streaming(false, false, now, to, || unreachable!()).is_err());
        assert!(warmup_streaming(true, true, now, to, || unreachable!()).is_err());
        assert!(warmup_streaming(true, false, BENCHMARK_BOOT_LIMIT, to, || unreachable!()).is_err());
    }

    #[test]
    fn restore_waits_for_gameplay_and_reports_a_missing_player() {
        use RestoreGate::{PlayerGone, Start, WaitForGameplay};
        assert_eq!(
            restore_gate(true, true),
            WaitForGameplay,
            "a paused world holds the teleport still"
        );
        assert_eq!(restore_gate(true, false), Start);
        assert_eq!(restore_gate(false, true), PlayerGone);
        assert_eq!(restore_gate(false, false), PlayerGone);
    }

    #[test]
    fn benchmark_teleport_waits_for_the_engine_even_at_the_destination() {
        struct AtDestination {
            active: std::cell::Cell<bool>,
            done: std::cell::Cell<u32>,
        }

        impl World for AtDestination {
            fn player(&self) -> crate::route::tour::Ped {
                [1, 2]
            }
            fn coords(&self, _: crate::route::tour::Ped) -> [f32; 3] {
                [1.0, 2.0, 0.0]
            }
            fn freeze(&self, _: crate::route::tour::Ped, _: bool) {
                unreachable!()
            }
            fn request_collision(&self, _: [f32; 3]) {
                unreachable!()
            }
            fn max_wanted_level(&self, _: i32) {
                unreachable!()
            }
            fn invincible(&self, _: crate::route::tour::Ped, _: bool) {
                unreachable!()
            }
            fn teleport_active(&self) -> bool {
                self.active.get()
            }
            fn teleport_done(&self) -> bool {
                self.done.set(self.done.get() + 1);
                true
            }
            fn stop_teleport(&self) {
                self.active.set(false);
            }
        }

        let world = AtDestination {
            active: true.into(),
            done: 0.into(),
        };
        let mut teleport = Teleport::start(&world, [1.0, 2.0, 0.0]);
        teleport.waited = 2;
        assert!(matches!(teleport.step(&world, true), Arrival::Under));
        assert_eq!(world.done.get(), 0);
        world.active.set(false);
        assert!(matches!(
            teleport.step(&world, true),
            Arrival::There {
                at: [1.0, 2.0, 0.0],
                was_active: false,
                acknowledged: true
            }
        ));
        world.active.set(true);
        teleport.waited = TELEPORT_MAX_TICKS - 1;
        assert!(matches!(teleport.step(&world, true), Arrival::Not(_)));
        assert_eq!(world.done.get(), 1);
    }

    #[test]
    fn only_autostart_can_select_a_manual_route() {
        let route = "player 0 0 0\na 0 0 0 0 0 0\nmeasured 100 0 0 0 0 3\ncooldown 500 0 0 0 0 12\nb 600 0 0 0 0 3";
        let dir = tempfile::tempdir().unwrap();
        let route_path = dir.path().join("route.txt");
        std::fs::write(&route_path, route).unwrap();
        let session = || SessionView {
            session_id: "fixture".into(),
            certified_route_hash: String::new(),
            certified_build_id: String::new(),
            route_path: route_path.clone(),
            runs: Vec::new(),
        };
        assert_eq!(
            benchmark_route(session(), false).unwrap().hash,
            "656e5d596be3663ccb21958b04e32f1d4350074b1ef8200520ea11482b53d480"
        );
        assert_eq!(
            benchmark_route(session(), true).unwrap().hash,
            benchmark_route_hash(route.as_bytes())
        );
        let mut default_launch = session();
        default_launch.route_path.clear();
        assert_eq!(
            benchmark_route(default_launch, true).unwrap().hash,
            builtin_benchmark_route_hash()
        );
    }

    #[test]
    fn embedded_route_raises_start_and_every_elevated_span() {
        let areas = parse_route(BENCHMARK_ROUTE).unwrap();
        let [area] = areas.as_slice() else {
            panic!("expected one embedded benchmark area");
        };
        let (player, start) = benchmark_start(area).expect("embedded start must match player xy");
        assert!(start.at[2] - player[2] >= 10.0);
        assert!(pose(&area.route, 23.375).at[2] >= 24.0);
        assert!(pose(&area.route, 27.125).at[2] >= 28.0);
        assert!(pose(&area.route, 81.0).at[2] >= 19.0);
        assert!(pose(&area.route, 104.875).at[2] >= 16.5);
        assert!(pose(&area.route, 110.125).at[2] >= 16.3);
        assert!(pose(&area.route, 121.0).at[2] >= 16.0);
        assert!(pose(&area.route, 169.625).at[2] >= 32.5);
        assert!(pose(&area.route, 176.678).at[2] >= 42.0);
        assert!(pose(&area.route, 178.250).at[2] >= 44.0);
    }

    #[test]
    fn marker_crossings_open_and_close_the_measured_window_once_while_unfocused() {
        static EVENTS: Mutex<Vec<(u64, BenchmarkFlightEvent)>> = Mutex::new(Vec::new());
        let mut benchmark = benchmark_flight().benchmark.unwrap();
        benchmark.hooks.event = |at, event| EVENTS.lock().unwrap().push((at, event));
        assert_eq!(benchmark.advance(0.9, 10, false, false), None);
        assert_eq!(benchmark.advance(1.0, 20, false, false), Some(1.0));
        assert_eq!(benchmark.advance(1.0, 25, false, false), None);
        assert_eq!(benchmark.advance(2.1, 30, false, false), Some(2.0));
        assert_eq!(benchmark.unfocused_since_ns, Some(10));
        assert_eq!(benchmark.advance(9.0, 40, false, true), None);
        assert_eq!(benchmark.unfocused_since_ns, None);
        assert!(matches!(
            benchmark.phase,
            BenchmarkPhase::Cooldown {
                measured_start_ns: 20,
                start_ns: 30,
            }
        ));
        assert_eq!(
            *EVENTS.lock().unwrap(),
            [
                (
                    20,
                    BenchmarkFlightEvent::SegmentEnded {
                        segment: BenchmarkSegment::Warmup
                    }
                ),
                (
                    20,
                    BenchmarkFlightEvent::SegmentStarted {
                        segment: BenchmarkSegment::Measured
                    }
                ),
                (
                    30,
                    BenchmarkFlightEvent::SegmentEnded {
                        segment: BenchmarkSegment::Measured
                    }
                ),
                (
                    30,
                    BenchmarkFlightEvent::SegmentStarted {
                        segment: BenchmarkSegment::Cooldown
                    }
                ),
            ]
        );
    }

    #[test]
    fn restore_replays_the_captured_position_and_heading_bits() {
        let saved = PlayerPosition {
            ped: [1, 2],
            at: [3.25, -5.75, -0.0],
            heading: -1.375,
            look: None,
            clock: None,
            weather: None,
            conditions_applied: false,
        };
        let mut calls = Vec::new();
        saved.restore_transform(|native, args| calls.push((native, args.to_vec())));
        assert_eq!(
            calls,
            [
                (
                    Native::SetEntityCoordsNoOffset,
                    vec![1, 2, 0xc0b8_0000_4050_0000, 0x8000_0000, 0, 0, 0, 0]
                ),
                (Native::SetEntityHeading, vec![1, 2, 0xbfb0_0000]),
            ]
        );
    }

    fn benchmark_flight() -> Flight {
        Flight {
            file: String::new(),
            areas: Vec::new(),
            phase: Phase::Wait {
                since: None,
                ticks: 0,
            },
            benchmark: Some(Benchmark {
                hooks: BenchmarkFlightHooks {
                    origin_ns: 0,
                    route_hash: |_| unreachable!(),
                    event: |_, event| assert_eq!(event, BenchmarkFlightEvent::RouteAborted),
                    accepted_presents: |_, _| unreachable!(),
                    flush: || unreachable!(),
                },
                phase: BenchmarkPhase::Warmup,
                measured: 1.0,
                cooldown: 2.0,
                landed: false,
                run_id: "fixture-1".into(),
                shader_object_cache: None,
                started: false,
                unfocused_since_ns: None,
            }),
            return_to: None,
            origin: BenchmarkOrigin::CommandLine,
            launch: true,
        }
    }

    #[test]
    fn the_route_ends_when_the_player_or_camera_disappears_or_the_menu_opens() {
        for (ped, camera, in_menu, want) in [
            (true, true, false, None),
            (false, true, false, Some(FlightLoss::PlayerGone)),
            (true, false, false, Some(FlightLoss::CameraRemoved)),
            (true, true, true, Some(FlightLoss::MenuOpened)),
        ] {
            assert_eq!(flight_loss(ped, || camera, in_menu), want);
        }
    }

    #[test]
    fn terminal_flight_leaves_the_report_open_for_completed_and_interrupted_runs() {
        for (samples, expected) in [
            (None, BenchmarkRunOutcome::Interrupted),
            (
                Some(0),
                BenchmarkRunOutcome::NoPresentProgress {
                    accepted_presents: 0,
                },
            ),
            (
                Some(1),
                BenchmarkRunOutcome::NoPresentProgress {
                    accepted_presents: 1,
                },
            ),
            (Some(2), BenchmarkRunOutcome::Completed),
        ] {
            let mut flight = benchmark_flight();
            let calls = RefCell::new(Vec::new());
            let exit = match samples {
                None => flight.abort(),
                Some(_) => flight.finish(BenchmarkEnd::Finished {
                    start_ns: 15,
                    end_ns: 30,
                }),
            }
            .expect("the benchmark must publish its terminal event");
            exit.dispatch(
                |start_ns, end_ns| {
                    assert_eq!((start_ns, end_ns), (15, 30));
                    samples.expect("an aborted flight cannot look for measured presents")
                },
                |event| calls.borrow_mut().push(event),
                || unreachable!("a report run is flushed by the session sink"),
                || unreachable!("a report run waits for an exit action"),
            );
            assert!(matches!(flight.phase, Phase::Results));
            assert!(
                flight.abort().is_none(),
                "later ticks must not request another exit"
            );
            assert_eq!(
                calls.into_inner(),
                [BenchmarkFlightEvent::RunEnded { outcome: expected }]
            );
        }
    }

    #[test]
    fn a_held_results_key_moves_the_focus_once_and_needs_a_release_to_move_again() {
        let start = Instant::now();
        let mut keys = ResultsInput {
            held: 0,
            activity: Some(start),
            action: None,
        };
        let mut seen = Vec::new();
        for _ in 0..3 {
            keys.poll(&[0x28], start, |key| {
                seen.push(key);
                None
            });
        }
        assert_eq!(seen, [0x28], "a held pad or keyboard key is one move");
        keys.poll(&[], start, |_| unreachable!("release is not an action"));
        keys.poll(&[0x28], start, |key| {
            seen.push(key);
            None
        });
        assert_eq!(seen, [0x28, 0x28]);
    }

    #[test]
    fn report_ignores_held_menu_keys_and_accepts_one_action_after_export() {
        let start = Instant::now();
        for desired in [
            BenchmarkResultsAction::BackToGame,
            BenchmarkResultsAction::RunAgain,
            BenchmarkResultsAction::ExitTitle,
        ] {
            let mut keys = ResultsInput {
                held: 0,
                activity: None,
                action: None,
            };
            keys.poll(&[0x0d], start, |_| unreachable!("the export is pending"));
            keys.activity = Some(start);
            keys.poll(&[0x0d], start, |_| unreachable!("Enter was already held"));
            assert_eq!(keys.next_action(start, BenchmarkOrigin::CommandLine), None);
            keys.poll(&[], start, |_| unreachable!("release is not an action"));
            keys.poll(&[0x0d], start, |_| Some(desired));
            assert_eq!(
                keys.next_action(start, BenchmarkOrigin::CommandLine),
                Some(desired)
            );
            assert_eq!(
                keys.next_action(start + RESULTS_IDLE, BenchmarkOrigin::CommandLine),
                None
            );
        }
    }

    #[test]
    fn run_again_starts_a_fresh_flight_and_back_restores_the_original_position() {
        let route = || BenchmarkRoute {
            file: "fixture.txt".into(),
            areas: Vec::new(),
            hash: "fixture".into(),
            window: Measurement {
                start: 1.0,
                end: 2.0,
                has_markers: true,
            },
            session_id: "fixture".into(),
            last_run: 1,
            shader_object_cache: None,
        };

        for origin in [
            BenchmarkOrigin::CommandLine,
            BenchmarkOrigin::InGame,
            BenchmarkOrigin::Landing,
        ] {
            let mut hooks = benchmark_flight().benchmark.unwrap().hooks;
            hooks.route_hash = |_| {};
            let mut flight = Flight::benchmark(route(), hooks, origin);
            flight.return_to = Some(PlayerPosition {
                ped: [7, 0],
                at: [10.0, 20.0, 30.0],
                heading: 1.0,
                look: None,
                clock: Some((8, 15)),
                weather: std::num::NonZeroU32::new(1),
                conditions_applied: true,
            });
            let first_id = flight.finish(BenchmarkEnd::Interrupted).unwrap().run_id;
            let mut slot = Some(flight);

            replace_with_benchmark(&mut slot, hooks, BenchmarkRequest::RunAgain, || Ok(route())).unwrap();
            let restarted = slot.as_mut().unwrap();
            let benchmark = restarted.benchmark.as_ref().unwrap();
            let restarted_id = benchmark.run_id.clone();
            assert_ne!(restarted_id, first_id);
            assert!(matches!(benchmark.phase, BenchmarkPhase::Warmup));
            assert_eq!(restarted.origin, origin);
            assert!(!restarted.launch);
            assert!(
                replace_with_benchmark(&mut slot, hooks, BenchmarkRequest::RunAgain, || {
                    panic!("an active flight must be refused before preparing a route")
                })
                .is_err()
            );
            let restarted = slot.as_mut().unwrap();
            assert_eq!(restarted.benchmark.as_ref().unwrap().run_id, restarted_id);

            restarted.finish(BenchmarkEnd::Interrupted).unwrap();
            restarted.request_restore().unwrap();
            assert!(matches!(restarted.phase, Phase::RestoreRequested));
            assert_eq!(restarted.return_to.as_ref().unwrap().at, [10.0, 20.0, 30.0]);
        }
    }

    fn finished_benchmark_flight() -> Flight {
        let mut flight = benchmark_flight();
        flight
            .finish(BenchmarkEnd::Finished {
                start_ns: 15,
                end_ns: 30,
            })
            .expect("the benchmark must publish its terminal event");
        assert!(
            flight.benchmark.is_none(),
            "the terminal event consumes the benchmark before the report is served"
        );
        flight
    }

    #[test]
    fn a_finished_silent_launch_exits_while_screen_and_in_game_reports_wait() {
        let now = Instant::now();
        let keys = || ResultsInput {
            held: 0,
            activity: Some(now),
            action: None,
        };

        let mut silent = finished_benchmark_flight();
        let mut silent_keys = keys();
        assert_eq!(
            service_results(&mut silent, &mut silent_keys, true, now),
            Some(BenchmarkResultsAction::ExitTitle)
        );
        assert!(matches!(silent.phase, Phase::ExitRequested));

        let mut screen = finished_benchmark_flight();
        let mut screen_keys = keys();
        assert_eq!(
            service_results(&mut screen, &mut screen_keys, false, now),
            None
        );
        assert!(matches!(screen.phase, Phase::Results));
        assert_eq!(
            service_results(&mut screen, &mut screen_keys, false, now + RESULTS_IDLE),
            Some(BenchmarkResultsAction::ExitTitle)
        );
        assert!(matches!(screen.phase, Phase::ExitRequested));

        let mut in_game = finished_benchmark_flight();
        in_game.launch = false;
        in_game.origin = BenchmarkOrigin::InGame;
        let mut in_game_keys = keys();
        assert_eq!(
            service_results(&mut in_game, &mut in_game_keys, false, now),
            None
        );
        assert!(matches!(in_game.phase, Phase::Results));
    }

    #[test]
    fn results_dispatch_only_allows_exit_for_command_line_and_in_game() {
        use BenchmarkOrigin::{CommandLine, InGame, Landing};
        use BenchmarkResultsAction::{BackToGame, ExitTitle, RunAgain};

        let now = Instant::now();
        for (origin, exit) in [
            (CommandLine, Some(ExitTitle)),
            (InGame, Some(ExitTitle)),
            (Landing, None),
        ] {
            for (requested, expected) in [
                (BackToGame, Some(BackToGame)),
                (RunAgain, Some(RunAgain)),
                (ExitTitle, exit),
            ] {
                let mut flight = finished_benchmark_flight();
                flight.origin = origin;
                flight.launch = false;
                let mut keys = ResultsInput {
                    held: 0,
                    activity: Some(now),
                    action: Some(requested),
                };
                assert_eq!(
                    service_results(&mut flight, &mut keys, false, now),
                    expected,
                    "{origin:?} {requested:?}"
                );
                assert_eq!(
                    matches!(flight.phase, Phase::ExitRequested),
                    expected == Some(ExitTitle)
                );
                if origin == Landing && requested == ExitTitle {
                    assert_eq!(service_results(&mut flight, &mut keys, true, now + RESULTS_IDLE), None);
                }
            }
        }
    }

    #[test]
    fn a_returning_flight_restores_the_menu_cap_or_the_title_default() {
        let cases = [
            ("menu not running", None, TITLE_MAX_WANTED_LEVEL),
            ("never wanted", Some(0), 0),
            ("custom cap", Some(3), 3),
        ];
        for (name, menu, want) in cases {
            assert_eq!(restored_max_wanted(menu), want, "case {name}");
        }
    }

    #[test]
    fn a_silent_launch_leaves_without_waiting_for_the_terminal_ack() {
        let now = Instant::now();
        // The title's finish_run reads and logs the terminal ack; the flight never sees it.
        let mut flight = finished_benchmark_flight();
        let mut keys = ResultsInput {
            held: 0,
            activity: Some(now),
            action: None,
        };
        assert_eq!(
            service_results(&mut flight, &mut keys, true, now),
            Some(BenchmarkResultsAction::ExitTitle)
        );
        assert!(matches!(flight.phase, Phase::ExitRequested));
    }

    #[test]
    fn launcher_exit_waits_for_sixty_seconds_of_report_inactivity() {
        let start = Instant::now();
        let mut keys = ResultsInput {
            held: 0,
            activity: Some(start),
            action: None,
        };
        let last_input = start + Duration::from_secs(30);
        keys.poll(&[0x27], last_input, |_| None);
        assert_eq!(
            keys.next_action(start + RESULTS_IDLE, BenchmarkOrigin::CommandLine),
            None
        );
        let deadline = last_input + RESULTS_IDLE;
        assert_eq!(keys.next_action(deadline, BenchmarkOrigin::InGame), None);
        assert_eq!(
            keys.next_action(deadline, BenchmarkOrigin::CommandLine),
            Some(BenchmarkResultsAction::ExitTitle)
        );
        assert_eq!(keys.next_action(deadline, BenchmarkOrigin::CommandLine), None);
    }
}
