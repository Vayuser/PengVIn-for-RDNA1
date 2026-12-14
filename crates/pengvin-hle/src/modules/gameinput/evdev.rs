//! State is polled (`EVIOCGKEY`, `EVIOCGABS`), so a press shorter than one poll is missed, as with XInput.
//! Face buttons depend on the bound driver: xpad and xone report X as `BTN_X`, hid-playstation reports Square as `BTN_WEST`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pengvin_linux::input::pad::{self, ABS_BYTES, AbsInfo, Found, KEY_BYTES, Pad as LinuxPad};

use super::hid::{Generic, Sony, generic, normalise, pedal};
use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;

const BTN_JOYSTICK: u16 = 0x120;
const BTN_GAMEPAD: u16 = 0x130;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

const RESCAN: Duration = Duration::from_secs(1);

fn bit(bits: &[u8], n: u16) -> bool {
    bits.get(usize::from(n / 8))
        .is_some_and(|b| b & (1 << (n % 8)) != 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// Gamepad codes, X and Y as the Xbox drivers report them.
    Xbox,
    Gamepad,
    Joystick,
}

/// Drivers that report the Xbox X and Y as `BTN_X` and `BTN_Y`: xpad, xone, and hid-microsoft over Bluetooth (045E:0B13:
/// A, B, X, Y are 0x130, 0x131, 0x133, 0x134).
const XBOX_DRIVERS: [&str; 3] = ["xpad", "xone-gip-gamepad", "microsoft"];

/// Vendors whose uinput pads imitate an Xbox pad as xpad reports it: Microsoft, and Valve (Steam Input's virtual pad).
const XBOX_VENDORS: [u16; 2] = [0x045E, 0x28DE];

fn layout(keys: &[u8], driver: &str, vendor: u16) -> Option<Layout> {
    if bit(keys, BTN_GAMEPAD) {
        let xbox = XBOX_DRIVERS.contains(&driver)
            || (driver.is_empty() && XBOX_VENDORS.contains(&vendor))
            || (vendor == 0x045E && driver != "hid-generic");
        Some(if xbox { Layout::Xbox } else { Layout::Gamepad })
    } else if bit(keys, BTN_JOYSTICK) {
        Some(Layout::Joystick)
    } else {
        None
    }
}

struct Snapshot<'a> {
    keys: &'a [u8],
    abs: &'a dyn Fn(u16) -> Option<AbsInfo>,
}

impl Snapshot<'_> {
    fn held(&self, code: u16) -> bool {
        bit(self.keys, code)
    }

    fn axis(&self, code: u16) -> Option<f32> {
        (self.abs)(code).map(|a| normalise(a.value.into(), a.minimum.into(), a.maximum.into()))
    }

    fn pedal(&self, code: u16) -> Option<f32> {
        (self.abs)(code).map(|a| pedal(a.value.into(), a.minimum.into(), a.maximum.into()))
    }

    fn hat(&self) -> (i32, i32) {
        let dir = |code| (self.abs)(code).map_or(0, |a| a.value.signum());
        (dir(ABS_HAT0X), dir(ABS_HAT0Y))
    }
}

fn read(layout: Layout, s: &Snapshot) -> PadState {
    if layout == Layout::Joystick {
        return joystick(s);
    }
    let (x_code, y_code) = match layout {
        Layout::Xbox => (BTN_NORTH, BTN_WEST),
        _ => (BTN_WEST, BTN_NORTH),
    };
    let (hx, hy) = s.hat();
    let buttons = [
        (BTN_SOUTH, A),
        (BTN_EAST, B),
        (x_code, X),
        (y_code, Y),
        (BTN_TL, LEFT_SHOULDER),
        (BTN_TR, RIGHT_SHOULDER),
        (BTN_SELECT, VIEW),
        (BTN_START, MENU),
        (BTN_THUMBL, LEFT_STICK),
        (BTN_THUMBR, RIGHT_STICK),
        (BTN_DPAD_UP, UP),
        (BTN_DPAD_DOWN, DOWN),
        (BTN_DPAD_LEFT, LEFT),
        (BTN_DPAD_RIGHT, RIGHT),
    ]
    .iter()
    .filter(|(code, _)| s.held(*code))
    .fold(0, |all, (_, b)| all | b)
        | match hx {
            -1 => LEFT,
            1 => RIGHT,
            _ => 0,
        }
        | match hy {
            -1 => UP,
            1 => DOWN,
            _ => 0,
        };
    // The right stick is Rx/Ry (xpad, xone, hid-playstation); a HID pad
    // without them has it on Z/Rz and its triggers as Brake/Gas (an Xbox pad
    // over Bluetooth, as `hid::generic` reads it).
    let (right, triggers) = if s.axis(ABS_RX).is_none() && s.axis(ABS_RZ).is_some() {
        ((ABS_Z, ABS_RZ), (ABS_BRAKE, ABS_GAS))
    } else {
        ((ABS_RX, ABS_RY), (ABS_Z, ABS_RZ))
    };
    // The analog trigger where there is one (hid-playstation also sets
    // BTN_TL2 / BTN_TR2 with it); the button only on pads without it.
    let trigger = |axis, button| {
        s.pedal(axis)
            .unwrap_or(if s.held(button) { 1.0 } else { 0.0 })
    };
    PadState {
        buttons,
        left_trigger: trigger(triggers.0, BTN_TL2),
        right_trigger: trigger(triggers.1, BTN_TR2),
        left_x: s.axis(ABS_X).unwrap_or(0.0),
        left_y: -s.axis(ABS_Y).unwrap_or(0.0),
        right_x: s.axis(right.0).unwrap_or(0.0),
        right_y: -s.axis(right.1).unwrap_or(0.0),
    }
}

/// `BTN_JOYSTICK` + n is HID button n + 1 (hid-input's numbering).
fn joystick(s: &Snapshot) -> PadState {
    let hat = match s.hat() {
        (0, -1) => Some(0),
        (1, -1) => Some(1),
        (1, 0) => Some(2),
        (1, 1) => Some(3),
        (0, 1) => Some(4),
        (-1, 1) => Some(5),
        (-1, 0) => Some(6),
        (-1, -1) => Some(7),
        _ => None,
    };
    let g = Generic {
        axes: [ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ].map(|code| s.axis(code)),
        hat,
        pedals: [s.pedal(ABS_BRAKE), s.pedal(ABS_GAS)],
        buttons: (0..16u16)
            .filter(|n| s.held(BTN_JOYSTICK + n))
            .map(|n| n + 1)
            .collect(),
    };
    generic(&g)
}

struct Pad {
    id: u64,
    pad: LinuxPad,
    layout: Layout,
    abs: [u8; ABS_BYTES],
    sony: bool,
    motors: (u16, u16),
    last: PadState,
}

impl Pad {
    fn open(found: Found, id: u64) -> Option<Pad> {
        let pad = LinuxPad::open_input(found).ok()?;
        let events = pad.event_bits().ok()?;
        if !bit(&events, EV_KEY) || !bit(&events, EV_ABS) {
            return None;
        }
        let keys = pad.key_bits().ok()?;
        let layout = layout(&keys, &pad.found.driver, pad.found.vendor)?;
        let abs = pad.abs_bits().ok()?;
        let sony = pad.found.kind.has_outputs()
            || Sony::of(pad.found.vendor, pad.found.product).is_some();
        tracing::info!(
            path = %pad.found.event.display(),
            driver = %pad.found.driver,
            ?layout,
            vendor = format_args!("{:04x}", pad.found.vendor),
            product = format_args!("{:04x}", pad.found.product),
            can_rumble = pad.can_rumble(),
            "evdev pad connected"
        );
        Some(Pad {
            id,
            pad,
            layout,
            abs,
            sony,
            motors: (0, 0),
            last: PadState::default(),
        })
    }

    fn path(&self) -> &Path {
        &self.pad.found.event
    }

    /// The pad's state now; `None` once the device is gone (`ENODEV`). Any other failure keeps the last state, so the title sees no disconnect.
    fn state(&mut self) -> Option<PadState> {
        let mut keys = [0u8; KEY_BYTES];
        if let Err(err) = self.pad.read_keys(&mut keys) {
            let gone = err.raw_os_error() == Some(libc::ENODEV);
            return (!gone).then_some(self.last);
        }
        let abs = |code: u16| {
            if !bit(&self.abs, code) {
                return None;
            }
            self.pad.read_abs(code).ok()
        };
        self.last = read(
            self.layout,
            &Snapshot {
                keys: &keys,
                abs: &abs,
            },
        );
        Some(self.last)
    }

    fn rumble(&mut self, low: u16, high: u16) {
        if !self.pad.can_rumble() || self.motors == (low, high) {
            return;
        }
        self.motors = (low, high);
        if let Err(error) = self.pad.rumble(low, high) {
            tracing::warn!(path = %self.path().display(), %error, "evdev pad refused rumble");
        }
    }
}

/// `SDL_GAMECONTROLLER_IGNORE_DEVICES` (`0xVVVV/0xPPPP,...`): Steam sets it to the physical pads it remaps, so a title sees only Steam's virtual pad.
fn steam_list() -> &'static [(u16, u16)] {
    static LIST: std::sync::LazyLock<Vec<(u16, u16)>> = std::sync::LazyLock::new(|| {
        parse_ignored(&std::env::var("SDL_GAMECONTROLLER_IGNORE_DEVICES").unwrap_or_default())
    });
    &LIST
}

fn parse_ignored(list: &str) -> Vec<(u16, u16)> {
    let hex = |v: &str| {
        let v = v.trim();
        let v = v
            .strip_prefix("0x")
            .or_else(|| v.strip_prefix("0X"))
            .unwrap_or(v);
        u16::from_str_radix(v, 16).ok()
    };
    list.split(',')
        .filter_map(|entry| {
            let (vendor, product) = entry.split_once('/')?;
            Some((hex(vendor)?, hex(product)?))
        })
        .collect()
}

#[derive(Default)]
pub(super) struct Pads {
    pads: Vec<Pad>,
    scanned: Option<Instant>,
    next_id: u64,
    left_out: Vec<PathBuf>,
}

impl Pads {
    pub fn connected(&mut self) -> Vec<(u64, PadState)> {
        if self.scanned.is_none_or(|t| t.elapsed() >= RESCAN) {
            self.scanned = Some(Instant::now());
            self.scan(Path::new("/dev"), Path::new("/sys"), steam_list());
        }
        let mut out = Vec::new();
        self.pads.retain_mut(|pad| match pad.state() {
            Some(state) => {
                out.push((pad.id, state));
                true
            }
            None => {
                tracing::info!(path = %pad.path().display(), "evdev pad disconnected");
                false
            }
        });
        out
    }

    fn scan(&mut self, dev: &Path, sys: &Path, ignored: &[(u16, u16)]) {
        let found = pad::scan(dev, sys);
        self.left_out
            .retain(|p| found.iter().any(|f| f.event == *p));
        for entry in found {
            if self.pads.iter().any(|p| p.path() == entry.event) {
                continue;
            }
            if ignored.contains(&(entry.vendor, entry.product)) {
                if !self.left_out.contains(&entry.event) {
                    tracing::info!(
                        path = %entry.event.display(),
                        vendor = format_args!("{:04x}", entry.vendor),
                        product = format_args!("{:04x}", entry.product),
                        "evdev pad left out: SDL_GAMECONTROLLER_IGNORE_DEVICES lists it"
                    );
                    self.left_out.push(entry.event);
                }
                continue;
            }
            if let Some(pad) = Pad::open(entry, self.next_id) {
                self.next_id += 1;
                self.pads.push(pad);
            }
        }
    }

    pub fn is_sony(&self, id: u64) -> bool {
        self.pads.iter().any(|p| p.id == id && p.sony)
    }

    pub fn rumble(&mut self, id: u64, low: u16, high: u16) {
        if let Some(pad) = self.pads.iter_mut().find(|p| p.id == id) {
            pad.rumble(low, high);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(codes: &[u16]) -> [u8; KEY_BYTES] {
        let mut k = [0u8; KEY_BYTES];
        for &c in codes {
            k[usize::from(c / 8)] |= 1 << (c % 8);
        }
        k
    }

    fn snapshot_read(layout: Layout, held: &[u16], axes: &[(u16, i32, i32, i32)]) -> PadState {
        let k = keys(held);
        let abs = |code: u16| {
            axes.iter()
                .find(|a| a.0 == code)
                .map(|&(_, value, minimum, maximum)| AbsInfo {
                    value,
                    minimum,
                    maximum,
                    ..Default::default()
                })
        };
        read(
            layout,
            &Snapshot {
                keys: &k,
                abs: &abs,
            },
        )
    }

    #[test]
    fn xpad_and_playstation_name_x_and_y_apart() {
        assert_eq!(snapshot_read(Layout::Xbox, &[BTN_NORTH], &[]).buttons, X);
        assert_eq!(snapshot_read(Layout::Xbox, &[BTN_WEST], &[]).buttons, Y);
        // hid-playstation: Square (left) BTN_WEST, Triangle (top) BTN_NORTH.
        assert_eq!(snapshot_read(Layout::Gamepad, &[BTN_WEST], &[]).buttons, X);
        assert_eq!(snapshot_read(Layout::Gamepad, &[BTN_NORTH], &[]).buttons, Y);
        let all = snapshot_read(
            Layout::Gamepad,
            &[
                BTN_SOUTH, BTN_EAST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START, BTN_THUMBL, BTN_THUMBR,
            ],
            &[],
        );
        assert_eq!(
            all.buttons,
            A | B | LEFT_SHOULDER | RIGHT_SHOULDER | VIEW | MENU | LEFT_STICK | RIGHT_STICK
        );
    }

    #[test]
    fn sticks_are_up_positive_and_triggers_zero_to_one() {
        // xpad ranges: sticks -32768..32767 with Y already inverted (up negative),
        // triggers 0..255 (1023 on the One pads).
        let pad = snapshot_read(
            Layout::Xbox,
            &[],
            &[
                (ABS_X, 32767, -32768, 32767),
                (ABS_Y, -32768, -32768, 32767),
                (ABS_RX, -32768, -32768, 32767),
                (ABS_RY, 32767, -32768, 32767),
                (ABS_Z, 255, 0, 255),
                (ABS_RZ, 0, 0, 1023),
            ],
        );
        assert_eq!((pad.left_x, pad.left_y), (1.0, 1.0), "right and up");
        assert_eq!((pad.right_x, pad.right_y), (-1.0, -1.0), "left and down");
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.0));
        // hid-playstation: sticks 0..255 resting at 128.
        let rest = snapshot_read(Layout::Gamepad, &[], &[(ABS_X, 128, 0, 255)]);
        assert!(rest.left_x.abs() < 0.01);
    }

    #[test]
    fn hid_pads_without_rx_ry_have_the_right_stick_on_z_rz() {
        // hid-generic's Xbox pad over Bluetooth: Z/Rz right stick (0..65535),
        // Brake/Gas triggers (0..1023).
        let pad = snapshot_read(
            Layout::Gamepad,
            &[],
            &[
                (ABS_Z, 65535, 0, 65535),
                (ABS_RZ, 0, 0, 65535),
                (ABS_BRAKE, 1023, 0, 1023),
                (ABS_GAS, 0, 0, 1023),
            ],
        );
        assert_eq!((pad.right_x, pad.right_y), (1.0, 1.0));
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.0));
    }

    #[test]
    fn layouts_come_from_buttons_and_driver() {
        assert_eq!(layout(&keys(&[BTN_SOUTH]), "xpad", 0), Some(Layout::Xbox));
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "xone-gip-gamepad", 0x045E),
            Some(Layout::Xbox)
        );
        assert_eq!(layout(&keys(&[BTN_SOUTH]), "", 0x28DE), Some(Layout::Xbox));
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "", 0x1234),
            Some(Layout::Gamepad)
        );
        // An Xbox Wireless Controller over Bluetooth (045E:0B13) on hid-microsoft
        // reports X as BTN_X and Y as BTN_Y, as xpad does (read on the pad).
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "microsoft", 0x045E),
            Some(Layout::Xbox)
        );
        // xpadneo (a Microsoft pad over Bluetooth) and any other driver but
        // hid-generic: a Microsoft vendor id reads as Xbox, another vendor does not.
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "xpadneo", 0x045E),
            Some(Layout::Xbox)
        );
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "other", 0x045E),
            Some(Layout::Xbox)
        );
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "xpadneo", 0x054C),
            Some(Layout::Gamepad)
        );
        // A Microsoft pad on hid-generic is not taken for xpad's naming.
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "hid-generic", 0x045E),
            Some(Layout::Gamepad)
        );
        assert_eq!(
            layout(&keys(&[BTN_SOUTH]), "playstation", 0x054C),
            Some(Layout::Gamepad)
        );
        assert_eq!(
            layout(&keys(&[BTN_JOYSTICK]), "", 0),
            Some(Layout::Joystick)
        );
        assert_eq!(layout(&keys(&[0x110, 30]), "", 0), None);
    }

}
