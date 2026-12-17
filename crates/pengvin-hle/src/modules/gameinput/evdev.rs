//! State is polled (`EVIOCGKEY`, `EVIOCGABS`), so a press shorter than one poll is missed, as with XInput.
//! Face buttons depend on the bound driver: xpad and xone report X as `BTN_X`, hid-playstation reports Square as `BTN_WEST`.
//! The drivers that name them by position are listed, as are Nintendo's uinput pads and Sony's pads on any driver;
//! every other pad is read as xpad reports it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pengvin_linux::input::pad::{
    self, ABS_BYTES, AbsInfo, Found, KEY_BYTES, Kind, Pad as LinuxPad,
};
use pengvin_linux::input::steam;

use super::sdl_map;
use super::hid::{Generic, Sony, generic, normalise, pedal};
use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;

const BTN_JOYSTICK: u16 = 0x120;
const BTN_THUMB2: u16 = 0x122;
const BTN_GAMEPAD: u16 = 0x130;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_C: u16 = 0x132;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_Z: u16 = 0x135;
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
const ABS_HAT2X: u16 = 0x14;
const ABS_HAT2Y: u16 = 0x15;

const RESCAN: Duration = Duration::from_secs(1);

fn bit(bits: &[u8], n: u16) -> bool {
    bits.get(usize::from(n / 8))
        .is_some_and(|b| b & (1 << (n % 8)) != 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// Gamepad codes, X and Y as the Xbox drivers report them: X is `BTN_X` (`BTN_NORTH`), Y is `BTN_Y` (`BTN_WEST`).
    Xbox,
    /// Gamepad codes by position, as the kernel's `gamepad.rst` has them: the left face button is `BTN_WEST`, the top
    /// one `BTN_NORTH`.
    Gamepad,
    /// Gamepad codes in HID button order with no gaps, as DirectInput numbers an Xbox pad's buttons (A, B, X, Y, LB,
    /// RB, Back, Start, L3, R3 from `BTN_SOUTH` on): Xbox-style Bluetooth pads on hid-generic whose report has no
    /// unused buttons. Their X comes as `BTN_C`, Y as `BTN_NORTH`, LB as `BTN_WEST` and Back as `BTN_TL`.
    Gapless,
    Joystick,
}

/// Drivers whose pads have the left face button on `BTN_WEST` and the top one on `BTN_NORTH`, where `gamepad.rst` puts
/// them: hid-playstation and hid-sony (Square and Triangle), and Nintendo's pads on hid-nintendo and hid-wiimote (Y and
/// X: the Switch pads, the Wii U Pro Controller and the Classic Controller).
const POSITIONAL_DRIVERS: [&str; 4] = ["playstation", "sony", "nintendo", "wiimote"];

/// Nintendo's vendor id. A uinput pad (no driver) with it relays hid-nintendo's codes, as joycond's combined Joy-Cons
/// and its virtual Pro Controller (both 057E:2008) do.
const NINTENDO: u16 = 0x057E;

/// Every pad but those on [`POSITIONAL_DRIVERS`], Nintendo's uinput pads and Sony's pads takes the Xbox layout. The
/// title's prompts are an Xbox pad's, a pad that speaks XInput binds xpad, and other drivers and virtual pads follow
/// xpad's naming: xone, hid-microsoft over Bluetooth (045E:0B13: A, B, X, Y are 0x130, 0x131, 0x133, 0x134), hid-steam
/// (the Steam Controllers and the Steam Deck's controls: the kernel's button tables give X `BTN_X` on every model), and
/// Steam Input's virtual pad.
///
/// A pad [`Sony::of`] knows takes the positional layout whatever its driver (a uinput bridge, hid-generic), as it
/// takes the PlayStation prompts.
/// Pads that number their buttons straight through (A, B, X, Y, LB, RB, View, Menu, L3, R3, Guide from BTN_SOUTH)
/// although their buttons reach BTN_THUMBL: (vendor, product, version). The Xbox One S controller over Bluetooth on
/// its first firmware (045E:02E0, version 0x0903) is one; SDL's mapping for that firmware is the same order
/// (`a:b0,b:b1,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,leftstick:b8,rightstick:b9,guide:b10`).
const GAPLESS_PADS: [(u16, u16, u16); 1] = [(0x045E, 0x02E0, 0x0903)];

fn layout(keys: &[u8], driver: &str, vendor: u16, product: u16, version: u16) -> Option<Layout> {
    if bit(keys, BTN_GAMEPAD) {
        let positional = POSITIONAL_DRIVERS.contains(&driver)
            || (driver.is_empty() && vendor == NINTENDO)
            || Sony::of(vendor, product).is_some();
        // An Xbox pad's report over Bluetooth leaves buttons 3 and 6 unused (BTN_C, BTN_Z) and puts L3 / R3 on its
        // 14th and 15th (BTN_THUMBL, BTN_THUMBR); a gapless one declares BTN_C and ends before BTN_THUMBL.
        let gapless = (bit(keys, BTN_C) && !bit(keys, BTN_THUMBL)) || GAPLESS_PADS.contains(&(vendor, product, version));
        Some(if positional {
            Layout::Gamepad
        } else if gapless {
            Layout::Gapless
        } else {
            Layout::Xbox
        })
    } else if bit(keys, BTN_JOYSTICK) {
        Some(Layout::Joystick)
    } else {
        None
    }
}

fn steam_state(report: steam::Report) -> PadState {
    let [left_x, left_y, right_x, right_y] =
        report.sticks.map(|v| (f32::from(v) / 32767.0).max(-1.0));
    let [left_trigger, right_trigger] = report.triggers.map(|v| f32::from(v.max(0)) / 32767.0);
    let buttons = [
        (0, A),
        (1, B),
        (2, X),
        (3, Y),
        (5, RIGHT_STICK),
        (6, MENU),
        (9, RIGHT_SHOULDER),
        (10, DOWN),
        (11, RIGHT),
        (12, LEFT),
        (13, UP),
        (14, VIEW),
        (15, LEFT_STICK),
        (19, LEFT_SHOULDER),
    ]
    .into_iter()
    .filter(|(bit, _)| report.buttons & (1 << bit) != 0)
    .fold(0, |all, (_, button)| all | button);
    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x,
        left_y,
        right_x,
        right_y,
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

    /// Whether the axis's range starts at 0, as an analog trigger's does in `gamepad.rst`.
    fn starts_at_zero(&self, code: u16) -> bool {
        (self.abs)(code).is_some_and(|a| a.minimum == 0 && a.maximum > 0)
    }

    fn hat(&self) -> (i32, i32) {
        let dir = |code| (self.abs)(code).map_or(0, |a| a.value.signum());
        (dir(ABS_HAT0X), dir(ABS_HAT0Y))
    }
}

fn read(layout: Layout, rx_ry_triggers: bool, s: &Snapshot) -> PadState {
    if layout == Layout::Joystick {
        return joystick(s, rx_ry_triggers);
    }
    let (x_code, y_code) = match layout {
        Layout::Xbox => (BTN_NORTH, BTN_WEST),
        _ => (BTN_WEST, BTN_NORTH),
    };
    let (hx, hy) = s.hat();
    let named = [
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
    ];
    let gapless = [
        (BTN_SOUTH, A),
        (BTN_EAST, B),
        (BTN_C, X),
        (BTN_NORTH, Y),
        (BTN_WEST, LEFT_SHOULDER),
        (BTN_Z, RIGHT_SHOULDER),
        (BTN_TL, VIEW),
        (BTN_TR, MENU),
        (BTN_TL2, LEFT_STICK),
        (BTN_TR2, RIGHT_STICK),
        (BTN_DPAD_UP, UP),
        (BTN_DPAD_DOWN, DOWN),
        (BTN_DPAD_LEFT, LEFT),
        (BTN_DPAD_RIGHT, RIGHT),
    ];
    let buttons = if layout == Layout::Gapless { &gapless } else { &named }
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
    let (right, triggers) = gamepad_axes(s);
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

/// Right-stick and trigger evdev axes for non-joystick layouts: Rx/Ry is the right stick
/// (xpad, xone, hid-playstation, hid-steam); a HID pad without Rx has it on Z/Rz with
/// Brake/Gas triggers (Xbox over Bluetooth); without Z, triggers are Hat2Y/Hat2X if they
/// start at 0 (hid-steam), while a signed Hat2 (hid-wiimote Classic Controller) leaves
/// triggers to BTN_TL2/BTN_TR2.
fn gamepad_axes(s: &Snapshot) -> ((u16, u16), (u16, u16)) {
    if s.axis(ABS_RX).is_none() && s.axis(ABS_RZ).is_some() {
        ((ABS_Z, ABS_RZ), (ABS_BRAKE, ABS_GAS))
    } else if s.axis(ABS_Z).is_none() && s.starts_at_zero(ABS_HAT2Y) && s.starts_at_zero(ABS_HAT2X) {
        ((ABS_RX, ABS_RY), (ABS_HAT2Y, ABS_HAT2X))
    } else {
        ((ABS_RX, ABS_RY), (ABS_Z, ABS_RZ))
    }
}

/// `BTN_JOYSTICK` + n is HID button n + 1 (hid-input's numbering).
fn joystick(s: &Snapshot, rx_ry_triggers: bool) -> PadState {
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
        rx_ry_triggers,
    };
    generic(&g)
}

/// How far from centre a stick axis may rest: a pad's stick drifts a little, a pedal or throttle rests at an end.
const RESTING_MOST: f32 = 0.75;

fn uninitialised_sticks(axes: impl Iterator<Item = u16>, s: &Snapshot) -> Option<u16> {
    let mut first = None;
    let mut pair = false;
    for code in axes {
        let Some(axis) = (s.abs)(code) else { continue };
        if axis.minimum != 0 || axis.maximum <= 0 || axis.value != 0 {
            return None;
        }
        pair |= *first.get_or_insert(code) != code;
    }
    first.filter(|_| pair)
}

fn resting_stick(
    layout: Layout,
    sdl: Option<(&sdl_map::Mapping, &sdl_map::Numbering)>,
    s: &Snapshot,
) -> Option<u16> {
    if let Some((mapping, numbering)) = sdl {
        return uninitialised_sticks(sdl_map::stick_axes(mapping, numbering), s);
    }
    if layout != Layout::Joystick {
        let (rx, ry) = gamepad_axes(s).0;
        return uninitialised_sticks([ABS_X, ABS_Y, rx, ry].into_iter(), s);
    }
    let right = if s.axis(ABS_Z).is_some() && s.axis(ABS_RZ).is_some() {
        [ABS_Z, ABS_RZ]
    } else {
        [ABS_RX, ABS_RY]
    };
    [ABS_X, ABS_Y, right[0], right[1]]
        .into_iter()
        .find(|&code| s.axis(code).is_some_and(|v| v.abs() >= RESTING_MOST))
}

/// Why a device that has pad buttons is not seated.
enum NotSeated {
    Unreadable,
    /// A device with this stick axis resting at an end.
    Resting(u16),
}

impl NotSeated {
    fn unreadable(_: std::io::Error) -> NotSeated {
        NotSeated::Unreadable
    }
}

struct Pad {
    id: u64,
    pad: LinuxPad,
    layout: Layout,
    abs: [u8; ABS_BYTES],
    rx_ry_triggers: bool,
    sony: bool,
    /// Labelled as a Nintendo Switch pad is (and not Sony's): the prompts show its letters.
    nintendo: bool,
    /// An SDL mapping for the pad, with its buttons and axes in SDL's numbering: read through it, not `layout`.
    sdl: Option<(&'static sdl_map::Mapping, sdl_map::Numbering)>,
    motors: (u16, u16),
    last: PadState,
}

impl Pad {
    fn open(found: Found, id: u64) -> Result<Pad, NotSeated> {
        let pad = LinuxPad::open_input(found).map_err(NotSeated::unreadable)?;
        let events = pad.event_bits().map_err(NotSeated::unreadable)?;
        if !bit(&events, EV_KEY) || !bit(&events, EV_ABS) {
            return Err(NotSeated::Unreadable);
        }
        let keys = pad.key_bits().map_err(NotSeated::unreadable)?;
        let layout = layout(&keys, &pad.found.driver, pad.found.vendor, pad.found.product, pad.found.version)
            .ok_or(NotSeated::Unreadable)?;
        let abs = pad.abs_bits().map_err(NotSeated::unreadable)?;
        let read_abs = |code: u16| bit(&abs, code).then(|| pad.read_abs(code).ok()).flatten();
        let sony_driver = Sony::of(pad.found.vendor, pad.found.product).is_some();
        // PlayStation prompts for Sony's pads and for the pads SDL's controller list labels as PlayStation ones
        // (third-party PS3 / PS4 / PS5 pads, and PS4-style pads on the Xbox 360 protocol).
        let sony = sony_driver || sdl_map::playstation(pad.found.vendor, pad.found.product);
        // Nintendo prompts for Switch-labelled pads: hid-nintendo's, Nintendo's, and those SDL's list types so.
        let nintendo =
            !sony && (pad.found.driver == "hid-nintendo" || sdl_map::nintendo(pad.found.vendor, pad.found.product));
        // `SDL_GAMECONTROLLERCONFIG` maps any pad. The community database maps a pad only on hid-generic, whose
        // buttons are HID button numbers and no names: a pad a driver names keeps the layout above.
        let database = pad.found.driver == "hid-generic" && !sony_driver;
        let guid = sdl_map::guid(pad.found.bus, pad.found.vendor, pad.found.product, pad.found.version);
        let sdl_entry = sdl_map::lookup(guid, database).map(|(mapping, source)| {
            let numbering = sdl_map::numbering(|c| bit(&keys, c), read_abs);
            (mapping, source, numbering)
        });
        // Steam Controller 2015's right trackpad (ABS_RX/ABS_RY) holds its last touch point and is ignored in
        // `state()` while untouched, so it does not count as a resting stick here.
        let sc2015_right_pad =
            pad.found.driver == "hid-steam" && pad.found.kind == Kind::SteamController2015;
        let rest_abs = |code: u16| {
            if sc2015_right_pad && matches!(code, ABS_RX | ABS_RY) {
                return None;
            }
            read_abs(code)
        };
        let rest_snapshot = Snapshot { keys: &keys, abs: &rest_abs };
        if let Some(code) = resting_stick(
            layout,
            sdl_entry.as_ref().map(|(m, _, n)| (*m, n)),
            &rest_snapshot,
        ) {
            return Err(NotSeated::Resting(code));
        }
        let rx_ry_triggers = if layout == Layout::Joystick {
            let snapshot = Snapshot { keys: &keys, abs: &read_abs };
            [ABS_RX, ABS_RY]
                .into_iter()
                .all(|code| snapshot.axis(code).is_some_and(|v| v <= -0.75))
        } else {
            false
        };
        let sdl = sdl_entry.map(|(mapping, source, numbering)| {
            tracing::info!(
                path = %pad.found.event.display(),
                name = %mapping.name,
                ?source,
                "evdev pad read through an SDL mapping"
            );
            (mapping, numbering)
        });
        tracing::info!(
            path = %pad.found.event.display(),
            driver = %pad.found.driver,
            ?layout,
            vendor = format_args!("{:04x}", pad.found.vendor),
            product = format_args!("{:04x}", pad.found.product),
            version = format_args!("{:04x}", pad.found.version),
            playstation_prompts = sony,
            nintendo_prompts = nintendo,
            can_rumble = pad.can_rumble(),
            touchpad = ?pad.found.touchpad.as_ref().map(|t| t.display().to_string()),
            rx_ry_triggers,
            "evdev pad connected"
        );
        Ok(Pad {
            id,
            pad,
            layout,
            abs,
            rx_ry_triggers,
            sony,
            nintendo,
            sdl,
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
        let steam = self.pad.found.driver == "hid-steam";
        let right_pad_up = steam
            && self.pad.found.kind == Kind::SteamController2015
            && !bit(&keys, BTN_THUMB2)
            && !bit(&keys, BTN_THUMBR);
        let abs = |code: u16| {
            if !bit(&self.abs, code)
                || (steam && matches!(code, ABS_HAT0X | ABS_HAT0Y))
                || (right_pad_up && matches!(code, ABS_RX | ABS_RY))
            {
                return None;
            }
            self.pad.read_abs(code).ok()
        };
        let snapshot = Snapshot {
            keys: &keys,
            abs: &abs,
        };
        self.last = match &self.sdl {
            Some((mapping, numbering)) => {
                sdl_map::apply(mapping, numbering, |c| snapshot.held(c), |c| snapshot.axis(c))
            }
            None => read(self.layout, self.rx_ry_triggers, &snapshot),
        };
        if self.pad.touchpad_clicked() {
            self.last.buttons |= VIEW;
        }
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
    steam: Vec<(u64, steam::Controller)>,
    manual: Vec<PathBuf>,
    focused: bool,
    scanned: Option<Instant>,
    next_id: u64,
    left_out: Vec<PathBuf>,
}

impl Pads {
    pub fn connected(&mut self, focused: bool) -> Vec<(u64, PadState)> {
        if self.focused != focused {
            self.focused = focused;
            self.steam.clear();
            self.scanned = None;
        }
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
        self.steam.retain_mut(|(id, controller)| match controller.state() {
            Ok(Some(report)) => {
                out.push((*id, steam_state(report)));
                true
            }
            Ok(None) => true,
            Err(error) => {
                if matches!(error.kind(), std::io::ErrorKind::Unsupported | std::io::ErrorKind::TimedOut) {
                    self.manual.push(controller.node.clone());
                    tracing::warn!(path = %controller.node.display(), %error, "using evdev; hold Menu for half a second to switch modes");
                } else {
                    tracing::info!(path = %controller.node.display(), %error, "Steam Controller disconnected");
                }
                false
            }
        });
        out
    }

    fn scan(&mut self, dev: &Path, sys: &Path, ignored: &[(u16, u16)]) {
        let found = pad::scan(dev, sys);
        self.manual.retain(|node| node.exists());
        self.left_out
            .retain(|p| found.iter().any(|f| f.event == *p));
        // A receiver's joystick interface can show up a scan before its keyboard one: let it go once it is known.
        self.pads.retain(|pad| {
            !found
                .iter()
                .any(|f| f.keyboard_joystick && f.event == pad.path())
        });
        for entry in found {
            if entry.keyboard_joystick {
                if !self.left_out.contains(&entry.event) {
                    // Its axes rest in the middle, which reads as both triggers half pulled (#2118).
                    tracing::info!(
                        path = %entry.event.display(),
                        vendor = format_args!("{:04x}", entry.vendor),
                        product = format_args!("{:04x}", entry.product),
                        "evdev pad left out: the joystick of a device that is also a keyboard"
                    );
                    self.left_out.push(entry.event);
                }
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
            let seated = self.pads.iter().position(|p| p.path() == entry.event);
            if let Some(node) = entry.steam_client()
                && !self.manual.iter().any(|path| path == node)
            {
                if !self.focused || self.steam.iter().any(|(_, pad)| pad.node == node) {
                    continue;
                }
                match steam::Controller::open(&entry) {
                    Ok(controller) => {
                        tracing::info!(path = %node.display(), "Steam Controller connected");
                        let id = if let Some(index) = seated {
                            self.pads.remove(index).id
                        } else {
                            let id = self.next_id;
                            self.next_id += 1;
                            id
                        };
                        self.steam.push((id, controller));
                        continue;
                    }
                    Err(error) if seated.is_none() => {
                        tracing::warn!(path = %node.display(), %error, "using evdev; hold Menu for half a second to switch modes");
                    }
                    Err(_) => {}
                }
            }
            if seated.is_some() {
                continue;
            }
            let (event, vendor, product) = (entry.event.clone(), entry.vendor, entry.product);
            match Pad::open(entry, self.next_id) {
                Ok(pad) => {
                    self.next_id += 1;
                    self.pads.push(pad);
                    self.left_out.retain(|p| *p != event);
                }
                // Tried again at each scan, so a pad whose stick was only held at plug-in is seated once it is let go.
                Err(NotSeated::Resting(axis)) if !self.left_out.contains(&event) => {
                    tracing::info!(
                        path = %event.display(),
                        vendor = format_args!("{vendor:04x}"),
                        product = format_args!("{product:04x}"),
                        axis = format_args!("{axis:#x}"),
                        "evdev pad left out: a stick axis rests at an end (a pedal, throttle, or idle keyboard gamepad)"
                    );
                    self.left_out.push(event);
                }
                Err(_) => {}
            }
        }
    }

    pub fn is_sony(&self, id: u64) -> bool {
        self.pads.iter().any(|p| p.id == id && p.sony)
    }

    pub fn is_nintendo(&self, id: u64) -> bool {
        self.pads.iter().any(|p| p.id == id && p.nintendo)
    }

    pub fn rumble(&mut self, id: u64, low: u16, high: u16) {
        if let Some(pad) = self.pads.iter_mut().find(|p| p.id == id) {
            pad.rumble(low, high);
        } else if let Some((_, controller)) = self.steam.iter().find(|(i, _)| *i == id) {
            controller.rumble(low, high);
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
            false,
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
    fn a_gapless_pad_reads_in_directinput_order() {
        let read = |code| snapshot_read(Layout::Gapless, &[code], &[]).buttons;
        assert_eq!(read(BTN_SOUTH), A);
        assert_eq!(read(BTN_EAST), B);
        assert_eq!(read(BTN_C), X);
        assert_eq!(read(BTN_NORTH), Y);
        assert_eq!(read(BTN_WEST), LEFT_SHOULDER);
        assert_eq!(read(BTN_Z), RIGHT_SHOULDER);
        assert_eq!(read(BTN_TL), VIEW);
        assert_eq!(read(BTN_TR), MENU);
        assert_eq!(read(BTN_TL2), LEFT_STICK);
        assert_eq!(read(BTN_TR2), RIGHT_STICK);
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
    fn triggers_come_from_hat2_only_where_it_starts_at_zero() {
        // Each case: held buttons, axes, then the left and right triggers and
        // the right stick's x and y.
        type PadCase<'a> = (&'a str, &'a [u16], &'a [(u16, i32, i32, i32)], [f32; 4]);
        let cases: [PadCase<'_>; 2] = [
            // hid-steam (a Steam Controller or the Steam Deck): no Z/Rz, the
            // left trigger on Hat2Y and the right on Hat2X (0..32767; 0..255 on
            // the first Steam Controller); BTN_TL2 / BTN_TR2 come only at a full
            // pull.
            (
                "hid-steam, left half and right a quarter pulled, right stick right",
                &[],
                &[
                    (ABS_RX, 32767, -32767, 32767),
                    (ABS_RY, 0, -32767, 32767),
                    (ABS_HAT2Y, 16384, 0, 32767),
                    (ABS_HAT2X, 8192, 0, 32767),
                ],
                [0.5, 0.25, 1.0, 0.0],
            ),
            // hid-wiimote's Classic Controller: no Z, its right stick on Hat2X /
            // Hat2Y (-30..30), ZL as BTN_TL2.
            (
                "Classic Controller, right stick at rest, ZL held",
                &[BTN_TL2],
                &[(ABS_HAT2X, 0, -30, 30), (ABS_HAT2Y, 0, -30, 30)],
                [1.0, 0.0, 0.0, 0.0],
            ),
        ];
        for (name, held, axes, want) in cases {
            let pad = snapshot_read(Layout::Xbox, held, axes);
            let got = [
                pad.left_trigger,
                pad.right_trigger,
                pad.right_x,
                pad.right_y,
            ];
            assert!(
                got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.01),
                "{name}: got {got:?}, want {want:?}"
            );
        }
    }

    #[test]
    fn layouts_come_from_buttons_and_driver() {
        let pad = keys(&[BTN_SOUTH]);
        // A pad on a driver takes the driver's layout; a uinput pad (no
        // driver) its vendor's; a Sony pad the positional one on any driver.
        let cases = [
            ("xpad", 0, 0, &pad, Some(Layout::Xbox)),
            ("xone-gip-gamepad", 0, 0, &pad, Some(Layout::Xbox)),
            // hid-microsoft: an Xbox Wireless Controller over Bluetooth (045E:0B13).
            ("microsoft", 0, 0, &pad, Some(Layout::Xbox)),
            // A Steam Controller (28DE:1304 through its receiver) on hid-steam: X is BTN_X.
            ("hid-steam", 0, 0, &pad, Some(Layout::Xbox)),
            // uinput pads: Steam Input's virtual pad (28DE:11FF) and other remappers.
            ("", 0x28DE, 0, &pad, Some(Layout::Xbox)),
            ("", 0, 0, &pad, Some(Layout::Xbox)),
            ("xpadneo", 0, 0, &pad, Some(Layout::Xbox)),
            ("hid-generic", 0, 0, &pad, Some(Layout::Xbox)),
            ("playstation", 0, 0, &pad, Some(Layout::Gamepad)),
            ("sony", 0, 0, &pad, Some(Layout::Gamepad)),
            ("nintendo", 0, 0, &pad, Some(Layout::Gamepad)),
            // hid-wiimote: the Wii U Pro Controller's Y is BTN_WEST, X BTN_NORTH.
            ("wiimote", 0, 0, &pad, Some(Layout::Gamepad)),
            // joycond's combined Joy-Cons (057E:2008, uinput) relay hid-nintendo's codes.
            ("", 0x057E, 0, &pad, Some(Layout::Gamepad)),
            // A DualSense behind a uinput bridge and a DualShock 4 on hid-generic: Sony's, as their prompts are.
            ("", 0x054C, 0x0CE6, &pad, Some(Layout::Gamepad)),
            ("hid-generic", 0x054C, 0x09CC, &pad, Some(Layout::Gamepad)),
            // Xbox-style Bluetooth pads on hid-generic: the Xbox report (15 buttons, gaps at 3 and 6) and a clone's
            // gapless one (10 buttons, BTN_SOUTH..=BTN_TR2).
            ("hid-generic", 0, 0, &keys(&(0x130..=0x13e).collect::<Vec<_>>()), Some(Layout::Xbox)),
            ("hid-generic", 0, 0, &keys(&(0x130..=0x139).collect::<Vec<_>>()), Some(Layout::Gapless)),
            ("", 0, 0, &keys(&[BTN_JOYSTICK]), Some(Layout::Joystick)),
            ("", 0, 0, &keys(&[0x110, 30]), None),
        ];
        for (driver, vendor, product, keys, want) in cases {
            assert_eq!(
                layout(keys, driver, vendor, product, 0),
                want,
                "driver {driver:?}, vendor {vendor:04x}, product {product:04x}"
            );
        }
        // The Xbox One S controller over Bluetooth declares 16 buttons on every firmware; only its first one (0x0903)
        // numbers them straight through.
        let sixteen = keys(&(0x130..=0x13f).collect::<Vec<_>>());
        assert_eq!(layout(&sixteen, "hid-generic", 0x045E, 0x02E0, 0x0903), Some(Layout::Gapless));
        assert_eq!(layout(&sixteen, "hid-generic", 0x045E, 0x02E0, 0x0517), Some(Layout::Xbox));
    }

    #[test]
    fn a_pad_whose_stick_axis_rests_at_an_end_is_not_seated() {
        // (case, layout, axes as (code, value, min, max), the axis that rests at an end)
        type PadCase<'a> = (&'a str, Layout, &'a [(u16, i32, i32, i32)], Option<u16>);
        let cases: [PadCase<'_>; 12] = [
            ("DirectInput pad, sticks centred", Layout::Joystick, &[(ABS_X, 128, 0, 255), (ABS_Y, 127, 0, 255), (ABS_Z, 128, 0, 255), (ABS_RZ, 129, 0, 255)], None),
            ("pad with a little drift", Layout::Joystick, &[(ABS_X, 160, 0, 255), (ABS_Y, 100, 0, 255), (ABS_RX, 140, 0, 255), (ABS_RY, 128, 0, 255)], None),
            ("wheel: pedals on Z and Rz at rest", Layout::Joystick, &[(ABS_X, 32768, 0, 65535), (ABS_Y, 255, 0, 255), (ABS_Z, 255, 0, 255), (ABS_RZ, 255, 0, 255)], Some(ABS_Y)),
            ("pedals alone on Rx/Ry", Layout::Joystick, &[(ABS_RX, 0, 0, 1023), (ABS_RY, 0, 0, 1023)], Some(ABS_RX)),
            ("flight stick, throttle on Rz", Layout::Joystick, &[(ABS_X, 512, 0, 1023), (ABS_Y, 511, 0, 1023), (ABS_Z, 128, 0, 255), (ABS_RZ, 0, 0, 255)], Some(ABS_RZ)),
            // With Z and Rz the right stick, Rx/Ry are the triggers, which rest at an end.
            ("pad with triggers on Rx/Ry", Layout::Joystick, &[(ABS_X, 128, 0, 255), (ABS_Z, 128, 0, 255), (ABS_RZ, 128, 0, 255), (ABS_RX, 0, 0, 255), (ABS_RY, 0, 0, 255)], None),
            // A Hall-effect keyboard's BTN_GAMEPAD interface (MonsGeek 3151:4035) before any report: unsigned 0..510 axes all sit at 0.
            ("idle Hall-effect keyboard gamepad (0..510 at 0)", Layout::Gapless, &[(ABS_X, 0, 0, 510), (ABS_Y, 0, 0, 510), (ABS_Z, 0, 0, 510), (ABS_RX, 0, 0, 510), (ABS_RY, 0, 0, 510), (ABS_RZ, 0, 0, 510)], Some(ABS_X)),
            // Once the same keyboard enters analog gamepad mode and centres its sticks, triggers at 0 are fine.
            ("active Hall-effect keyboard gamepad (sticks centred, triggers at 0)", Layout::Gapless, &[(ABS_X, 255, 0, 510), (ABS_Y, 255, 0, 510), (ABS_Z, 0, 0, 510), (ABS_RX, 255, 0, 510), (ABS_RY, 255, 0, 510), (ABS_RZ, 0, 0, 510)], None),
            // DualSense / DualShock: sticks centred at 128 in 0..255, triggers on Z/Rz resting at 0.
            ("DualSense centred with triggers at 0", Layout::Gamepad, &[(ABS_X, 128, 0, 255), (ABS_Y, 128, 0, 255), (ABS_Z, 0, 0, 255), (ABS_RX, 128, 0, 255), (ABS_RY, 128, 0, 255), (ABS_RZ, 0, 0, 255)], None),
            // Xbox pad over Bluetooth: no Rx/Ry, right stick on Z/Rz centred at 32768, Brake/Gas triggers at 0.
            ("Xbox Bluetooth centred", Layout::Xbox, &[(ABS_X, 32768, 0, 65535), (ABS_Y, 32768, 0, 65535), (ABS_Z, 32768, 0, 65535), (ABS_RZ, 32768, 0, 65535), (ABS_BRAKE, 0, 0, 1023), (ABS_GAS, 0, 0, 1023)], None),
            ("Xbox Bluetooth with right stick held left", Layout::Xbox, &[(ABS_X, 32768, 0, 65535), (ABS_Y, 32768, 0, 65535), (ABS_Z, 0, 0, 65535), (ABS_RZ, 32768, 0, 65535)], None),
            ("Xbox 360 signed sticks centred, triggers at 0", Layout::Xbox, &[(ABS_X, 0, -32768, 32767), (ABS_Y, -1, -32768, 32767), (ABS_Z, 0, 0, 255), (ABS_RX, 7, -32768, 32767), (ABS_RY, -1, -32768, 32767), (ABS_RZ, 0, 0, 255)], None),
        ];
        for (case, layout, axes, want) in cases {
            let abs = |code: u16| {
                axes.iter().find(|a| a.0 == code).map(|&(_, value, minimum, maximum)| AbsInfo {
                    value,
                    minimum,
                    maximum,
                    ..Default::default()
                })
            };
            let k = keys(&[if layout == Layout::Joystick { BTN_JOYSTICK } else { BTN_GAMEPAD }]);
            assert_eq!(resting_stick(layout, None, &Snapshot { keys: &k, abs: &abs }), want, "{case}");
        }
    }

    #[test]
    fn sdl_mapped_pad_checks_only_the_mappings_stick_axes() {
        let (_, mapping) = sdl_map::parse_line(
            "03000000341200007856000000010000,Test Pad,leftx:a0,lefty:a1,lefttrigger:a2,righttrigger:a3,platform:Linux,",
        )
        .unwrap();
        let axes_rest = [
            (ABS_X, 128, 0, 255),
            (ABS_Y, 128, 0, 255),
            (ABS_Z, 0, 0, 255),
            (ABS_RZ, 0, 0, 255),
        ];
        let read_rest = |code: u16| {
            axes_rest.iter().find(|a| a.0 == code).map(|&(_, value, minimum, maximum)| AbsInfo {
                value,
                minimum,
                maximum,
                ..Default::default()
            })
        };
        let numbering = sdl_map::numbering(|_| false, read_rest);
        let k = keys(&[BTN_GAMEPAD]);
        // Without the SDL mapping, gamepad_axes treats Z/Rz as the right stick (since Rx is absent);
        // with the mapping, Z/Rz are triggers so resting at 0 is allowed.
        assert_eq!(
            resting_stick(Layout::Gapless, Some((&mapping, &numbering)), &Snapshot { keys: &k, abs: &read_rest }),
            None,
        );
        let axes_pegged = [
            (ABS_X, 0, 0, 255),
            (ABS_Y, 0, 0, 255),
            (ABS_Z, 0, 0, 255),
            (ABS_RZ, 0, 0, 255),
        ];
        let read_pegged = |code: u16| {
            axes_pegged.iter().find(|a| a.0 == code).map(|&(_, value, minimum, maximum)| AbsInfo {
                value,
                minimum,
                maximum,
                ..Default::default()
            })
        };
        assert_eq!(
            resting_stick(Layout::Gapless, Some((&mapping, &numbering)), &Snapshot { keys: &k, abs: &read_pegged }),
            Some(ABS_X),
        );
    }

}
