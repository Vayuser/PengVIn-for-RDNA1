//! On X11 the wheel's pointer stays locked and hidden (Xwayland lets a client warp only a hidden pointer), so it is ours alone.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::LazyLock;
use pengvin_probe::Mutex;
use std::time::{Duration, Instant};

use pengvin_win32::window;
use pengvin_win32::x11::Pointer;

use super::{
    DRIVING, KeyState, Motion, NativeMouse, PadState, WANTED, frame_pad, in_minigame,
    in_wheel, lock, minigame_edge, native_input, pc_keyboard, pc_pad, route_motion, unblocked,
    wheel_counts_per_height, wheel_pointer_on, wheel_slot_stick, wheel_units,
};

#[derive(Default)]
struct Capture {
    captured: bool,
    anchor: Option<(i32, i32)>,
    motion: Motion,
    raw_delta: (i32, i32),
    wheel: i32,
    wheel_ptr: (f32, f32),
    wheel_hint: Option<Instant>,
    wheel_free: bool,
    wheel_stale: Option<(i32, i32)>,
    minigame: Option<(f32, f32)>,
    blocked: u8,
    keys: u8,
    held: u8,
}

static CAPTURE: LazyLock<Mutex<Capture>> = LazyLock::new(|| Mutex::new(Capture::default()));

const KEYS: [u8; 5] = [0x70, 0x71, 0xC0, b'F', 0x1B];
const F1: u8 = 1 << 0;
const TOGGLE: u8 = (1 << 1) | (1 << 2);
const F: u8 = 1 << 3;
const ESC: u8 = 1 << 4;

fn buttons(pointer: &Pointer) -> u8 {
    [
        pointer.buttons[0],
        pointer.buttons[1],
        pointer.buttons[2],
        pointer.side[0],
        pointer.side[1],
    ]
    .iter()
    .enumerate()
    .fold(0, |bits, (i, &down)| bits | (u8::from(down) << i))
}

fn layout_keys(state: &mut Capture) {
    let down = window::keys_down();
    let now = KEYS
        .iter()
        .enumerate()
        .fold(0u8, |bits, (i, vk)| bits | (u8::from(down.contains(vk)) << i));
    let pressed = now & !state.keys;
    state.keys = now;
    if pressed & TOGGLE != 0 {
        let captured = !WANTED.fetch_xor(true, Relaxed);
        tracing::info!(captured, "mouse look capture toggled");
    }
    if native_input() {
        return;
    }
    if pressed & ESC != 0 && WANTED.swap(false, Relaxed) {
        tracing::info!(captured = false, "mouse look capture released on Esc");
    }
    if pressed & F != 0 {
        let driving = !DRIVING.fetch_xor(true, Relaxed);
        tracing::info!(driving, "PC controls layout switched by F (enter/exit vehicle)");
    }
    if pressed & F1 != 0 {
        let driving = !DRIVING.fetch_xor(true, Relaxed);
        tracing::info!(driving, "PC controls layout switched");
    }
}

fn acquire(state: &mut Capture, held: u8) {
    window::set_pointer_locked(true);
    let (keys, last) = (state.keys, state.held);
    *state = Capture {
        captured: true,
        blocked: held,
        keys,
        held: last,
        ..Capture::default()
    };
}

fn release(state: &mut Capture, reason: &'static str) {
    if state.wheel_free {
        window::set_pointer_confined(false);
    }
    if state.captured {
        window::set_pointer_locked(false);
        tracing::info!(reason, "mouse look capture let go");
    }
    let (keys, held) = (state.keys, state.held);
    *state = Capture {
        keys,
        held,
        ..Capture::default()
    };
}

fn motion(state: &mut Capture, pointer: &Pointer) -> (i32, i32) {
    if let Some(delta) = window::take_pointer_delta() {
        return delta;
    }
    let (mx, my) = (pointer.width / 2, pointer.height / 2);
    match state.anchor {
        Some((ax, ay)) if pointer.same_screen => {
            let delta = (pointer.x - ax, pointer.y - ay);
            if delta != (0, 0) {
                state.anchor = window::warp_pointer(mx, my);
            }
            delta
        }
        Some(_) => (0, 0),
        None => {
            state.anchor = window::warp_pointer(mx, my);
            (0, 0)
        }
    }
}

/// Whether the pointer is hidden over the title window because keyboard and mouse are off.
static HIDDEN_FOR_PAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn allow_look(state: &mut Capture, keyboard_mouse: bool) -> bool {
    if !keyboard_mouse {
        release(state, "keyboard_mouse off");
        // With keyboard and mouse off nothing locks the pointer, so nothing hid it: hide it here,
        // once, so it does not sit over the picture while a pad plays.
        if !HIDDEN_FOR_PAD.swap(true, Relaxed) {
            window::hide_cursor(true);
            tracing::info!("mouse: the pointer is hidden over the window, keyboard and mouse are off");
        }
        return false;
    }
    if HIDDEN_FOR_PAD.swap(false, Relaxed) {
        window::hide_cursor(false);
    }
    true
}

fn look(state: &mut Capture, now: Instant) -> Option<u8> {
    let wheel = window::take_wheel();
    if !window::focused() {
        release(state, "focus lost");
        return None;
    }
    if !allow_look(state, crate::settings::settings().keyboard_mouse) {
        return None;
    }
    let pointer = window::pointer()
        .filter(|p| p.width >= 64 && p.height >= 64);
    let Some(pointer) = pointer else {
        release(state, "focus lost");
        return None;
    };
    layout_keys(state);
    let held = buttons(&pointer);
    let inside = pointer.same_screen
        && (0..pointer.width).contains(&pointer.x)
        && (0..pointer.height).contains(&pointer.y);
    if held & !state.held & 0b11 != 0 && inside {
        WANTED.store(true, Relaxed);
    }
    state.held = held;
    if !WANTED.load(Relaxed) {
        release(state, "let go");
        return None;
    }
    if !state.captured {
        acquire(state, held);
        tracing::info!(captured = true, "mouse look capture taken");
    }
    wheel_arrow(state, &pointer, now);
    let (dx, dy) = motion(state, &pointer);
    if (dx, dy) != (0, 0) && !state.wheel_free {
        let (dx, dy) = (dx as f32, dy as f32);
        state.motion.add(dx, dy, now, true);
        if in_wheel() && wheel_pointer_on() {
            let (_, half_w, half_h) = wheel_units(pointer.width as f32, pointer.height as f32);
            let per = 1.0 / wheel_counts_per_height();
            state.wheel_ptr = (
                (state.wheel_ptr.0 + dx * per).clamp(-half_w, half_w),
                (state.wheel_ptr.1 + dy * per).clamp(-half_h, half_h),
            );
        }
        route_motion(&mut state.minigame, dx, dy);
        state.raw_delta.0 = state.raw_delta.0.saturating_add(dx as i32);
        state.raw_delta.1 = state.raw_delta.1.saturating_add(dy as i32);
    }
    state.wheel = state.wheel.saturating_add(wheel);
    Some(held)
}

/// How long after the first release hint the lock gives way: the hint takes effect at the window's
/// next present, and the lock's end must come after it (a frame or two in play).
const WHEEL_HINT_LEAD: Duration = Duration::from_millis(50);

fn wheel_arrow(state: &mut Capture, pointer: &Pointer, now: Instant) {
    // Not over the radio menu: the mouse picks nothing there.
    let on = in_wheel() && wheel_pointer_on() && !pengvin_loader::keyboard_events::radio_wheel_held();
    if !on {
        if state.wheel_hint.take().is_some() || state.wheel_free {
            if state.wheel_free {
                window::set_pointer_confined(false);
            }
            state.wheel_free = false;
            state.wheel_stale = None;
            window::set_pointer_locked(true);
        }
        return;
    }
    let (width, height) = (pointer.width as f32, pointer.height as f32);
    let (unit, half_w, half_h) = wheel_units(width, height);
    if !state.wheel_free {
        let hint = (
            f64::from(width / 2.0 + state.wheel_ptr.0 * unit),
            f64::from(height / 2.0 + state.wheel_ptr.1 * unit),
        );
        if !window::set_cursor_position_hint(hint.0, hint.1) {
            return;
        }
        let at = *state.wheel_hint.get_or_insert(now);
        if now.duration_since(at) >= WHEEL_HINT_LEAD && window::set_pointer_confined(true) {
            state.wheel_free = true;
            state.wheel_stale = Some((pointer.x, pointer.y));
            tracing::info!(
                x = hint.0,
                y = hint.1,
                "mouse: the pointer shows over the weapon wheel, confined to the window"
            );
        }
        return;
    }
    if !pointer.same_screen || state.wheel_stale == Some((pointer.x, pointer.y)) {
        return;
    }
    state.wheel_stale = None;
    state.wheel_ptr = (
        ((pointer.x as f32 - width / 2.0) / unit).clamp(-half_w, half_w),
        ((pointer.y as f32 - height / 2.0) / unit).clamp(-half_h, half_h),
    );
}

pub(in crate::modules::gameinput) fn read(keys: &[KeyState]) -> PadState {
    let mut state = lock(&CAPTURE);
    let held = look(&mut state, Instant::now());
    let driving = DRIVING.load(Relaxed);
    let Some(held) = held else {
        return pc_keyboard(keys, driving);
    };
    let pressed = unblocked(&mut state.blocked, held);
    pc_pad(keys, pressed, state.motion.last_stick, driving)
}

pub(in crate::modules::gameinput) fn read_native() -> NativeMouse {
    let mut state = lock(&CAPTURE);
    let Some(held) = look(&mut state, Instant::now()) else {
        return NativeMouse::default();
    };
    let buttons = unblocked(&mut state.blocked, held);
    if !in_minigame() {
        state.minigame = None;
    }
    NativeMouse {
        buttons,
        wheel: std::mem::take(&mut state.wheel),
        raw: std::mem::take(&mut state.raw_delta),
        stick: state.motion.last_stick,
    }
}

pub(in crate::modules::gameinput) fn sample_for_frame(base: PadState) -> PadState {
    let mut state = lock(&CAPTURE);
    if !state.captured || look(&mut state, Instant::now()).is_none() {
        return base;
    }
    frame_pad(&mut state.motion, base)
}

pub(in crate::modules::gameinput) fn wheel_pointer_stick(entering: bool) -> (f32, f32) {
    let mut state = lock(&CAPTURE);
    if entering {
        state.wheel_ptr = (0.0, 0.0);
    }
    wheel_slot_stick(state.wheel_ptr)
}

pub(in crate::modules::gameinput) fn minigame_stick() -> (f32, f32) {
    minigame_edge(lock(&CAPTURE).minigame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_look_releases_capture_when_keyboard_mouse_is_off() {
        let mut active = Capture {
            captured: true,
            anchor: Some((10, 20)),
            keys: 0b0101,
            held: 0b0011,
            ..Capture::default()
        };
        assert!(allow_look(&mut active, true));
        assert!(active.captured);
        assert_eq!(active.anchor, Some((10, 20)));

        assert!(!allow_look(&mut active, false));
        assert!(!active.captured);
        assert_eq!(active.anchor, None);
        assert_eq!(active.keys, 0b0101);
        assert_eq!(active.held, 0b0011);
    }
}
