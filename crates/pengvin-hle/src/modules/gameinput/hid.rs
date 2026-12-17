use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const SONY: u16 = 0x054C;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Sony {
    DualShock4,
    DualSense,
}

impl Sony {
    pub(super) fn of(vendor: u16, product: u16) -> Option<Sony> {
        match (vendor, product) {
            (SONY, 0x05C4 | 0x09CC | 0x0BA0) => Some(Sony::DualShock4),
            (SONY, 0x0CE6 | 0x0DF2) => Some(Sony::DualSense),
            _ => None,
        }
    }
}

/// 0 up, then clockwise to 7 (up-left); anything else is the centre.
fn hat(value: u8) -> u32 {
    match value {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

pub(super) const AXES: usize = 6;

/// Axes -1..1 where present, the hat's direction, pedals 0..1 where present, buttons held (HID numbers from 1).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Generic {
    pub axes: [Option<f32>; AXES],
    pub hat: Option<u8>,
    pub pedals: [Option<f32>; 2],
    pub buttons: Vec<u16>,
}

/// HID button numbers for A, B, X, Y, the shoulders, the triggers, View, Menu and the stick clicks, in that order:
/// the layout most DirectInput pads use: 1 west (X), 2 south (A), 3 east (B), 4 north (Y), 5-8 shoulders and
/// triggers, 9 select, 10 start, 11-12 the sticks.
const DIRECTINPUT: [u16; 12] = [2, 3, 1, 4, 5, 6, 7, 8, 9, 10, 11, 12];

/// X and Y the left stick; Z and Rz the right one when both are there (then Rx and Ry are the triggers), else Rx and Ry;
/// a pad that names its pedals (Brake, Accelerator) has those as its triggers.
pub(super) fn generic(g: &Generic) -> PadState {
    let [x, y, z, rx, ry, rz] = g.axes;
    let held = |n: u16| g.buttons.contains(&n);
    let mut buttons = g.hat.map_or(0, hat);
    let bits = [
        A,
        B,
        X,
        Y,
        LEFT_SHOULDER,
        RIGHT_SHOULDER,
        0,
        0,
        VIEW,
        MENU,
        LEFT_STICK,
        RIGHT_STICK,
    ];
    for (n, bit) in DIRECTINPUT.iter().zip(bits) {
        if held(*n) {
            buttons |= bit;
        }
    }
    let ((right_x, right_y), triggers) = match (z, rz) {
        (Some(z), Some(rz)) => ((Some(z), Some(rz)), rx.zip(ry)),
        _ => ((rx, ry), None),
    };
    let pressed = |n: u16| if held(n) { 1.0 } else { 0.0 };
    let (guess_left, guess_right) = match triggers {
        Some((l, r)) => ((l + 1.0) / 2.0, (r + 1.0) / 2.0),
        None => (0.0, 0.0),
    };
    let left_trigger = g.pedals[0].unwrap_or(guess_left);
    let right_trigger = g.pedals[1].unwrap_or(guess_right);
    PadState {
        buttons,
        left_trigger: left_trigger.max(pressed(DIRECTINPUT[6])),
        right_trigger: right_trigger.max(pressed(DIRECTINPUT[7])),
        left_x: x.unwrap_or(0.0),
        left_y: -y.unwrap_or(0.0),
        right_x: right_x.unwrap_or(0.0),
        right_y: -right_y.unwrap_or(0.0),
    }
}

pub(super) fn normalise(value: i64, min: i64, max: i64) -> f32 {
    if max <= min {
        return 0.0;
    }
    ((2.0 * (value - min) as f64 / (max - min) as f64 - 1.0) as f32).clamp(-1.0, 1.0)
}

pub(super) fn pedal(value: i64, min: i64, max: i64) -> f32 {
    if max <= min {
        return 0.0;
    }
    ((value.clamp(min, max) - min) as f64 / (max - min) as f64) as f32
}
