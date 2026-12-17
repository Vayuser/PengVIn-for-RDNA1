use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::{
    DOWN, KeyState, LEFT, LEFT_SHOULDER, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, lock,
    merged, pc_keyboard,
};

mod native;
pub(super) use native::{minigame_stick, read, read_native, sample_for_frame, wheel_pointer_stick};

/// Only once the runtime has started RICO on the title: the title subscribes nothing to its keyboard, so without RICO's relay no key reaches it.
pub(super) fn native_input() -> bool {
    pengvin_loader::keyboard_events::started()
}

pub(super) fn sensitivity() -> f32 {
    crate::settings::settings().mouse_sensitivity.get()
}

fn aiming() -> bool {
    if pengvin_loader::rico_enabled() {
        return pengvin_loader::turn::aiming_now();
    }
    right_button_down()
}

fn right_button_down() -> bool {
    pengvin_win32::window::pointer().is_some_and(|p| p.buttons[1])
}

#[derive(Default)]
struct Motion {
    pending: [f32; 2],
    velocity: [f32; 2],
    last_stick: [f32; 2],
    sampled: Option<Instant>,
    last_raw: Option<Instant>,
    idle_frames: u8,
}

impl Motion {
    fn add(&mut self, dx: f32, dy: f32, now: Instant, from_raw: bool) {
        if dx != 0.0 || dy != 0.0 {
            self.pending[0] += dx;
            self.pending[1] -= dy;
            if from_raw {
                self.last_raw = Some(now);
            }
        }
    }

    fn take_counts(&mut self) -> [f32; 2] {
        let [x, y] = std::mem::take(&mut self.pending);
        [x, -y]
    }

    fn sample_frame(&mut self, now: Instant, sens: f32) -> [f32; 2] {
        if let Some(prev) = self.sampled
            && now.duration_since(prev) < Duration::from_millis(4)
        {
            return self.last_stick;
        }
        let dt = self
            .sampled
            .replace(now)
            .map_or(0.033, |t| now.duration_since(t).as_secs_f32())
            .clamp(0.008, 0.150);

        let mut deltas = std::mem::take(&mut self.pending);
        let t = rico::mouse_tune::current();
        let sens = t.sens.unwrap_or(sens);
        let aim_sens = t.aim_sens.unwrap_or_else(|| crate::settings::settings().mouse_aim_sensitivity.get());
        let sens = if aiming() { sens * aim_sens } else { sens };
        deltas[0] *= sens;
        deltas[1] *= sens * t.y_ratio;

        let smooth = t.smoothing;
        let moved = deltas[0] != 0.0 || deltas[1] != 0.0;
        if !moved {
            self.idle_frames = self.idle_frames.saturating_add(1);
            if smooth == 0.0 || self.idle_frames >= 2 {
                self.velocity = [0.0; 2];
                self.last_stick = [0.0; 2];
                return [0.0; 2];
            }
            self.velocity[0] *= smooth;
            self.velocity[1] *= smooth;
        } else {
            self.idle_frames = 0;
            let target_x = deltas[0] / (dt * t.full_speed);
            let target_y = deltas[1] / (dt * t.full_speed);
            let blend = 1.0 - smooth;
            self.velocity[0] += blend * (target_x - self.velocity[0]);
            self.velocity[1] += blend * (target_y - self.velocity[1]);
        }

        let [x, y] = self.velocity;
        let len = x.hypot(y);
        if len < 0.004 {
            self.last_stick = [0.0; 2];
            return [0.0; 2];
        }
        let shaped = len.min(1.0).powf(1.0 / t.curve);
        let gain = (t.deadzone + (1.0 - t.deadzone) * shaped) / len;
        self.last_stick = [(x * gain).clamp(-1.0, 1.0), (y * gain).clamp(-1.0, 1.0)];
        self.last_stick
    }
}

pub(super) fn menu_mouse_step() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !pengvin_loader::rico_enabled() || rico::settings::settings().rico.menu_mouse_step
    })
}

#[derive(Default)]
pub(super) struct MenuStepper {
    acc_x: i32,
    acc_y: i32,
    last_motion: u64,
}

impl MenuStepper {
    const STEP_X: i32 = 56;
    const STEP_Y: i32 = 42;
    const IDLE_US: u64 = 250_000;

    pub(super) fn clear(&mut self) {
        self.acc_x = 0;
        self.acc_y = 0;
        self.last_motion = 0;
    }

    pub(super) fn step(&mut self, now_us: u64, (dx, dy): (i32, i32)) -> u32 {
        if now_us.saturating_sub(self.last_motion) > Self::IDLE_US {
            self.acc_x = 0;
            self.acc_y = 0;
        }
        if dx != 0 || dy != 0 {
            self.acc_x = self.acc_x.saturating_add(dx);
            self.acc_y = self.acc_y.saturating_add(dy);
            self.last_motion = now_us;
        }
        let mut bits = 0u32;
        if self.acc_y <= -Self::STEP_Y {
            bits |= UP;
            self.acc_y += Self::STEP_Y;
            self.acc_x = 0;
        } else if self.acc_y >= Self::STEP_Y {
            bits |= DOWN;
            self.acc_y -= Self::STEP_Y;
            self.acc_x = 0;
        } else if self.acc_x <= -Self::STEP_X {
            bits |= LEFT;
            self.acc_x += Self::STEP_X;
            self.acc_y = 0;
        } else if self.acc_x >= Self::STEP_X {
            bits |= RIGHT;
            self.acc_x -= Self::STEP_X;
            self.acc_y = 0;
        }
        bits
    }
}

#[derive(Default)]
pub(super) struct WheelStick {
    x: f32,
    y: f32,
}

impl WheelStick {
    const RADIUS: f32 = 95.0;
    const DEAD_ZONE: f32 = 0.14;

    pub(super) fn clear(&mut self) {
        self.x = 0.0;
        self.y = 0.0;
    }

    pub(super) fn is_clear(&self) -> bool {
        self.x == 0.0 && self.y == 0.0
    }

    pub(super) fn mark_open(&mut self) {
        self.x = 1.0;
    }

    pub(super) fn step(&mut self, (dx, dy): (i32, i32), sensitivity: f32) -> (f32, f32) {
        let scale = sensitivity.max(0.2) / Self::RADIUS;
        self.x += (dx as f32) * scale;
        self.y -= (dy as f32) * scale;
        let len = self.x.hypot(self.y);
        if len > 1.0 {
            self.x /= len;
            self.y /= len;
        }
        if len < Self::DEAD_ZONE {
            (0.0, 0.0)
        } else {
            (self.x, self.y)
        }
    }
}

#[derive(Default)]
pub(super) struct NativeMouse {
    pub(super) buttons: u8,
    pub(super) wheel: i32,
    pub(super) raw: (i32, i32),
    pub(super) stick: [f32; 2],
}

static DRIVING: AtomicBool = AtomicBool::new(false);
static WANTED: AtomicBool = AtomicBool::new(true);

pub(crate) fn wheel_pointer_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| pengvin_loader::rico_enabled() && rico::settings::settings().rico.wheel_pointer)
}

fn in_wheel() -> bool {
    pengvin_loader::keyboard_events::IN_WHEEL.load(Relaxed)
}

fn in_minigame() -> bool {
    pengvin_loader::keyboard_events::IN_MINIGAME.load(Relaxed)
}

const MINIGAME_COUNTS: f32 = 400.0;

fn minigame_edge(point: Option<(f32, f32)>) -> (f32, f32) {
    let (x, y) = point.unwrap_or_default();
    let r = x.hypot(y);
    if r < 0.2 { (0.0, 0.0) } else { (x / r, y / r) }
}

fn within_circle(x: f32, y: f32) -> (f32, f32) {
    let r = x.hypot(y);
    if r > 1.0 { (x / r, y / r) } else { (x, y) }
}

fn wheel_slot_stick(pointer: (f32, f32)) -> (f32, f32) {
    match wheel_slot_at(pointer) {
        Some(k) => {
            // Slot k at k·45° counter-clockwise from the right (stick: up is +y).
            let a = k as f32 * std::f32::consts::FRAC_PI_4;
            (a.cos(), a.sin())
        }
        None => (0.0, 0.0),
    }
}

fn wheel_units(width: f32, height: f32) -> (f32, f32, f32) {
    let (width, height) = (width.max(1.0), height.max(1.0));
    let unit = height.min(width * 9.0 / 16.0);
    (unit, width / unit / 2.0, height / unit / 2.0)
}

fn route_motion(minigame: &mut Option<(f32, f32)>, dx: f32, dy: f32) {
    if in_minigame() {
        let (x, y) = minigame.unwrap_or_default();
        *minigame = Some(within_circle(
            x + dx / MINIGAME_COUNTS,
            y - dy / MINIGAME_COUNTS,
        ));
    } else if !in_wheel()
        && (!pengvin_loader::keyboard_events::IN_MENU.load(Relaxed)
            || pengvin_loader::keyboard_events::IN_FREE_MOVE.load(Relaxed))
    {
        pengvin_loader::turn::feed(dx, dy);
    }
}

/// The weapon wheel's eight slot boxes measured from the title's wheel (1999 x 1126): centres in window heights from the wheel's
/// middle, y down, k·45° counter-clockwise from the right; every box 0.175 x 0.112.
const WHEEL_SLOTS: [(f32, f32); 8] = [
    (0.269, 0.0),
    (0.214, -0.149),
    (0.0, -0.250),
    (-0.214, -0.149),
    (-0.269, 0.0),
    (-0.214, 0.150),
    (0.0, 0.252),
    (0.214, 0.150),
];
const WHEEL_BOX_HALF: (f32, f32) = (0.0875, 0.056);
/// The wheel's middle from the window's, in window heights (y down): 0.0124 above and a hair left; `dev.rico.wheel_offset` overrides.
fn wheel_middle() -> (f32, f32) {
    let [x, y] = rico::settings::settings().rico.wheel_offset.get();
    (x, y)
}

fn wheel_slot_at((x, y): (f32, f32)) -> Option<usize> {
    let (ox, oy) = wheel_middle();
    slot_at((x - ox, y - oy), wheel_margin())
}

/// Inside this many window heights of the wheel's middle the pointer picks no slot (the boxes start
/// at about 0.16).
const WHEEL_INNER: f32 = 0.12;

/// The slot under a pointer `(x, y)` from the wheel's middle: the box it is in (with `margin` around
/// each), else, past [`WHEEL_INNER`], the slot whose direction is nearest the pointer's: the boxes
/// leave gaps beside the diagonal slots and end at about 0.36, and a pointer in a gap or flung past
/// the wheel still picks the slot it points at.
fn slot_at((x, y): (f32, f32), margin: f32) -> Option<usize> {
    let distance = |&(cx, cy): &(f32, f32)| (x - cx).hypot(y - cy);
    let boxed = WHEEL_SLOTS
        .iter()
        .enumerate()
        .filter(|&(_, &(cx, cy))| (x - cx).abs() <= WHEEL_BOX_HALF.0 + margin && (y - cy).abs() <= WHEEL_BOX_HALF.1 + margin)
        .min_by(|a, b| distance(a.1).total_cmp(&distance(b.1)))
        .map(|(k, _)| k);
    if boxed.is_some() || x.hypot(y) < WHEEL_INNER {
        return boxed;
    }
    let angle = y.atan2(x);
    let off = |&(cx, cy): &(f32, f32)| {
        let d = (cy.atan2(cx) - angle).abs();
        d.min(std::f32::consts::TAU - d)
    };
    WHEEL_SLOTS
        .iter()
        .enumerate()
        .min_by(|a, b| off(a.1).total_cmp(&off(b.1)))
        .map(|(k, _)| k)
}

fn wheel_margin() -> f32 {
    rico::settings::settings().rico.wheel_margin.get()
}

fn wheel_counts_per_height() -> f32 {
    rico::settings::settings().rico.wheel_speed.get()
}

fn mouse_pad(pressed: u8, right_x: f32, right_y: f32, driving: bool) -> PadState {
    let mut pad = PadState {
        right_x,
        right_y,
        ..PadState::default()
    };
    if pressed & 4 != 0 {
        pad.buttons |= RIGHT_STICK;
    }
    if driving {
        if pressed & 1 != 0 {
            pad.buttons |= LEFT_SHOULDER;
        }
        if pressed & 2 != 0 {
            pad.buttons |= RIGHT_SHOULDER;
        }
    } else if !in_wheel() {
        pad.left_trigger = f32::from((pressed >> 1) & 1);
        pad.right_trigger = f32::from(pressed & 1);
    }
    pad
}

fn pc_pad(keys: &[KeyState], pressed: u8, [right_x, right_y]: [f32; 2], driving: bool) -> PadState {
    merged(pc_keyboard(keys, driving), mouse_pad(pressed, right_x, right_y, driving))
}

/// The mouse buttons the title gets: those held, less those already held when the capture began
/// (`blocked`, let go of one by one).
fn unblocked(blocked: &mut u8, held: u8) -> u8 {
    *blocked &= held;
    held & !*blocked
}

fn frame_pad(motion: &mut Motion, base: PadState) -> PadState {
    if pengvin_loader::turn::owns_mouse() && !pengvin_loader::keyboard_events::IN_MENU.load(Relaxed) && !in_wheel() {
        let _ = motion.take_counts();
        motion.last_stick = [0.0; 2];
        motion.velocity = [0.0; 2];
        return base;
    }
    let [right_x, right_y] = motion.sample_frame(Instant::now(), sensitivity());
    if native_input() {
        let in_menu = pengvin_loader::keyboard_events::IN_MENU.load(Relaxed);
        let in_map = pengvin_loader::keyboard_events::IN_MAP.load(Relaxed);
        let in_wheel = pengvin_loader::keyboard_events::IN_WHEEL.load(Relaxed);
        let mut pad = base;
        if in_wheel {
            return pad;
        }
        if in_menu {
            if in_map {
                if right_x.abs() > pad.left_x.abs() {
                    pad.left_x = right_x;
                }
                if right_y.abs() > pad.left_y.abs() {
                    pad.left_y = right_y;
                }
            }
            return pad;
        }
        // Never clobber an active physical gamepad's right stick with zero mouse delta.
        if right_x.abs() > pad.right_x.abs() {
            pad.right_x = right_x;
        }
        if right_y.abs() > pad.right_y.abs() {
            pad.right_y = right_y;
        }
        return pad;
    }
    let mut pad = base;
    if right_x.abs() >= pad.right_x.abs() {
        pad.right_x = right_x;
    }
    if right_y.abs() >= pad.right_y.abs() {
        pad.right_y = right_y;
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_pointer_picks_the_slot_it_points_at_in_gaps_and_past_the_wheel() {
        let cases = [
            ("middle", (0.0, 0.0), None),
            ("inside the inner circle", (0.08, -0.05), None),
            ("in slot 0's box", (0.27, 0.01), Some(0)),
            ("in slot 2's box (up)", (0.01, -0.25), Some(2)),
            ("in the gap above slot 0's box, nearer its direction", (0.25, -0.075), Some(0)),
            ("between slot 1's and slot 2's boxes", (0.107, -0.2), Some(1)),
            ("past slot 1, at the window's corner", (0.85, -0.5), Some(1)),
            ("past slot 7 (down right)", (0.6, 0.45), Some(7)),
            ("past slot 3 (up left)", (-0.6, -0.45), Some(3)),
            ("past slot 4 (left)", (-0.8, 0.02), Some(4)),
            ("past slot 6 (down)", (0.03, 0.5), Some(6)),
        ];
        for (name, pointer, want) in cases {
            assert_eq!(slot_at(pointer, 0.015), want, "{name}");
        }
    }
}
