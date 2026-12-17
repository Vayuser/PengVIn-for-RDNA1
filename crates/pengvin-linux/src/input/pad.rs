
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::report::{self, Output};

const VALVE: u16 = 0x28de;
const SONY: u16 = 0x054c;
const DUALSENSE: u16 = 0x0ce6;
const DUALSENSE_EDGE: u16 = 0x0df2;
const DUALSHOCK4: [u16; 2] = [0x05c4, 0x09cc];

const BUS_USB: u16 = 0x0003;
const BUS_BLUETOOTH: u16 = 0x0005;

const BTN_JOYSTICK: u16 = 0x120;
const BTN_GAMEPAD: u16 = 0x130;
/// A touchpad's click (hid-playstation's touchpad node reports it as a left button).
const BTN_LEFT: u16 = 0x110;
/// A, Z and Space: keys every keyboard has and no pad reports.
const KEYBOARD_KEYS: [u16; 3] = [30, 44, 57];
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;

/// Bitmap sizes for evdev `EVIOCGBIT` / `EVIOCGKEY`: `KEY_MAX` 0x2ff, `ABS_MAX` 0x3f, `EV_MAX` 0x1f.
pub const KEY_BYTES: usize = 0x300 / 8;
pub const ABS_BYTES: usize = 0x40 / 8;
pub const EV_BYTES: usize = 0x20 / 8;

const ANCESTORS: usize = 8;

const fn ev_ioc(dir: u64, nr: u64, size: usize) -> u64 {
    (dir << 30) | ((size as u64) << 16) | ((b'E' as u64) << 8) | nr
}
const IOC_READ: u64 = 2;
const IOC_WRITE: u64 = 1;

const EVIOCGKEY: u64 = ev_ioc(IOC_READ, 0x18, KEY_BYTES);
const fn eviocgbit(ev: u16, len: usize) -> u64 {
    ev_ioc(IOC_READ, 0x20 + ev as u64, len)
}
const fn eviocgabs(abs: u16) -> u64 {
    ev_ioc(IOC_READ, 0x40 + abs as u64, std::mem::size_of::<AbsInfo>())
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

const _: () = assert!(std::mem::size_of::<AbsInfo>() == 24);

/// `_IOW('E', 0x80, struct ff_effect)` on Linux (x86-64 and arm64).
const EVIOCSFF: u64 = ev_ioc(IOC_WRITE, 0x80, std::mem::size_of::<FfEffect>());

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FfEffect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger_button: u16,
    trigger_interval: u16,
    replay_length: u16,
    replay_delay: u16,
    hole: u16,
    strong_magnitude: u16,
    weak_magnitude: u16,
    pad: [u16; 2],
    rest: [u64; 3],
}

const _: () = assert!(std::mem::size_of::<FfEffect>() == 48);
const _: () = assert!(std::mem::offset_of!(FfEffect, strong_magnitude) == 16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    DualSense,
    DualSenseEdge,
    DualShock4,
    SteamController2015,
    SteamController2026,
    Other,
}

impl Kind {
    fn of(vendor: u16, product: u16) -> Kind {
        match (vendor, product) {
            (SONY, DUALSENSE) => Kind::DualSense,
            (SONY, DUALSENSE_EDGE) => Kind::DualSenseEdge,
            (SONY, p) if DUALSHOCK4.contains(&p) => Kind::DualShock4,
            (VALVE, 0x1102 | 0x1142) => Kind::SteamController2015,
            (VALVE, 0x1302..=0x1305) => Kind::SteamController2026,
            _ => Kind::Other,
        }
    }

    pub fn has_outputs(self) -> bool {
        !matches!(self, Kind::Other)
    }

    fn has_sony_outputs(self) -> bool {
        matches!(
            self,
            Kind::DualSense | Kind::DualSenseEdge | Kind::DualShock4
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub event: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    /// The input device's version (its firmware, for some pads).
    pub version: u16,
    pub driver: String,
    pub hidraw: Option<PathBuf>,
    /// A Sony pad's touchpad: hid-playstation puts it on an input node of its own under the same HID device.
    pub touchpad: Option<PathBuf>,
    pub rumble: bool,
    /// A joystick, not a gamepad, on a device that is also a keyboard: the analog joystick interface of a
    /// Hall-effect keyboard (a Keychron Q1 HE, or its Link receiver) is one, with every axis at rest in the middle.
    pub keyboard_joystick: bool,
}

impl Found {
    pub fn steam_client(&self) -> Option<&Path> {
        self.hidraw
            .as_deref()
            .filter(|_| self.kind == Kind::SteamController2026 && self.driver == "hid-steam")
    }

    pub fn is_usb(&self) -> bool {
        self.bus == BUS_USB
    }
}

pub fn scan(dev: &Path, sys: &Path) -> Vec<Found> {
    let nodes: Vec<(String, String)> = event_nodes(sys)
        .into_iter()
        .map(|name| {
            let caps = sys
                .join("class/input")
                .join(&name)
                .join("device/capabilities/key");
            (name, fs::read_to_string(caps).unwrap_or_default())
        })
        .collect();
    // Only a plain joystick is ever left out, so keyboards are looked for only when one is there.
    let keyboards: Vec<PathBuf> = if nodes.iter().any(|(_, keys)| joystick_only(keys)) {
        nodes
            .iter()
            .filter(|(_, keys)| KEYBOARD_KEYS.iter().all(|&key| has_bit(keys, key)))
            .filter_map(|(name, _)| {
                physical_device(&sys.join("class/input").join(name).join("device"))
            })
            .collect()
    } else {
        Vec::new()
    };
    nodes
        .iter()
        .filter_map(|(name, keys)| probe(dev, sys, name, keys, &keyboards))
        .collect()
}

fn joystick_only(keys: &str) -> bool {
    has_bit(keys, BTN_JOYSTICK) && !has_bit(keys, BTN_GAMEPAD)
}

fn event_nodes(sys: &Path) -> Vec<String> {
    let mut nodes: Vec<(u32, String)> = fs::read_dir(sys.join("class/input"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let index = name.strip_prefix("event")?.parse::<u32>().ok()?;
            Some((index, name))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().map(|(_, name)| name).collect()
}

/// The device an input node belongs to: for USB HID the USB device, which all its interfaces share;
/// for other HID the HID device itself, since every Bluetooth device hangs under its adapter's USB device.
fn physical_device(device: &Path) -> Option<PathBuf> {
    let hid = hid_device(device);
    let bus = hid.as_ref().and_then(|h| hid_id(h)).map(|(bus, _, _)| bus);
    if hid.is_some() && bus != Some(BUS_USB) {
        return hid;
    }
    let start = fs::canonicalize(device).ok()?;
    start
        .ancestors()
        .take(ANCESTORS)
        .find(|dir| {
            fs::read_to_string(dir.join("uevent"))
                .is_ok_and(|uevent| uevent.lines().any(|line| line == "DEVTYPE=usb_device"))
        })
        .map(Path::to_path_buf)
        .or(hid)
}

fn probe(dev: &Path, sys: &Path, name: &str, keys: &str, keyboards: &[PathBuf]) -> Option<Found> {
    let class = sys.join("class/input").join(name);
    let device = class.join("device");
    if !has_bit(keys, BTN_GAMEPAD) && !has_bit(keys, BTN_JOYSTICK) {
        return None;
    }

    let hid = hid_device(&device);
    let (bus, vendor, product) = match hid.as_ref().and_then(|h| hid_id(h)) {
        Some(ids) => ids,
        None => (
            sysfs_id(&device, "bustype").unwrap_or(0),
            sysfs_id(&device, "vendor").unwrap_or(0),
            sysfs_id(&device, "product").unwrap_or(0),
        ),
    };
    let version = sysfs_id(&device, "version").unwrap_or(0);
    let kind = Kind::of(vendor, product);
    let driver = fs::read_link(device.join("device/driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();

    let touchpad = hid
        .as_deref()
        .filter(|_| kind.has_sony_outputs())
        .and_then(|hid| touchpad_node(hid, dev));
    let hidraw = hid.as_deref().and_then(|hid| match kind {
        Kind::SteamController2026 if driver == "hid-steam" => steam_client(hid, dev),
        kind if kind.has_sony_outputs() => hidraw_node(hid, dev),
        _ => None,
    });
    let ff = fs::read_to_string(device.join("capabilities/ff")).unwrap_or_default();
    let label = fs::read_to_string(device.join("name")).unwrap_or_default();
    let keyboard_joystick = joystick_only(keys)
        && physical_device(&device).is_some_and(|physical| keyboards.contains(&physical));
    Some(Found {
        event: dev.join("input").join(name),
        name: label.trim().to_owned(),
        kind,
        bus,
        vendor,
        product,
        version,
        driver,
        hidraw,
        touchpad,
        rumble: has_bit(&ff, FF_RUMBLE),
        keyboard_joystick,
    })
}

fn hid_device(device: &Path) -> Option<PathBuf> {
    let start = fs::canonicalize(device).ok()?;
    start.ancestors().take(ANCESTORS).find_map(|dir| {
        let uevent = fs::read_to_string(dir.join("uevent")).ok()?;
        uevent
            .lines()
            .any(|line| line.starts_with("HID_ID="))
            .then(|| dir.to_path_buf())
    })
}

fn sysfs_id(device: &Path, field: &str) -> Option<u16> {
    let text = fs::read_to_string(device.join("id").join(field)).ok()?;
    u16::from_str_radix(text.trim().strip_prefix("0x").unwrap_or(text.trim()), 16).ok()
}

fn hid_id(hid: &Path) -> Option<(u16, u16, u16)> {
    let uevent = fs::read_to_string(hid.join("uevent")).ok()?;
    let value = uevent.lines().find_map(|l| l.strip_prefix("HID_ID="))?;
    let mut parts = value.split(':').map(|p| u32::from_str_radix(p, 16).ok());
    let bus = parts.next()??;
    let vendor = parts.next()??;
    let product = parts.next()??;
    Some((bus as u16, vendor as u16, product as u16))
}

/// The event node of the input under HID device `hid` that clicks like a touchpad: a left button and
/// no pad buttons.
fn touchpad_node(hid: &Path, dev: &Path) -> Option<PathBuf> {
    fs::read_dir(hid.join("input")).ok()?.flatten().find_map(|input| {
        let keys = fs::read_to_string(input.path().join("capabilities/key")).unwrap_or_default();
        if !has_bit(&keys, BTN_LEFT) || has_bit(&keys, BTN_GAMEPAD) {
            return None;
        }
        fs::read_dir(input.path())
            .ok()?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with("event"))
            .map(|n| dev.join("input").join(n))
    })
}

fn steam_client(hid: &Path, dev: &Path) -> Option<PathBuf> {
    let uevent = fs::read_to_string(hid.join("uevent")).ok()?;
    let id = uevent.lines().find(|s| s.starts_with("HID_ID="))?;
    let phys = uevent.lines().find(|s| s.starts_with("HID_PHYS="))?;
    let mut clients = fs::read_dir(hid.parent()?)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path == hid {
                return None;
            }
            let client = fs::read_to_string(path.join("uevent")).ok()?;
            client.lines().any(|line| line == id).then_some(())?;
            client.lines().any(|line| line == phys).then_some(())?;
            hidraw_node(&path, dev)
        });
    let node = clients.next()?;
    clients.next().is_none().then_some(node)
}

fn hidraw_node(hid: &Path, dev: &Path) -> Option<PathBuf> {
    fs::read_dir(hid.join("hidraw"))
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("hidraw"))
        .min()
        .map(|n| dev.join(n))
}

/// Whether bit `code` is set in a sysfs capability bitmap: space-separated hex words, the
/// most significant first.
fn has_bit(bits: &str, code: u16) -> bool {
    const WORD: usize = usize::BITS as usize;
    let words: Vec<&str> = bits.split_whitespace().collect();
    let index = usize::from(code) / WORD;
    let Some(word) = words.len().checked_sub(index + 1).map(|i| words[i]) else {
        return false;
    };
    usize::from_str_radix(word, 16).is_ok_and(|w| w & (1 << (usize::from(code) % WORD)) != 0)
}

pub fn access_problem(found: &Found) -> Option<String> {
    if found.kind == Kind::SteamController2026 && found.driver == "hid-steam" {
        let available = found.hidraw.as_ref().is_some_and(|node| {
            let Ok(path) = std::ffi::CString::new(node.as_os_str().as_encoded_bytes()) else {
                return false;
            };
            unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
        });
        return (!available).then(|| {
            "Automatic gamepad mode unavailable. Hold Menu for half a second to switch modes."
                .into()
        });
    }
    let node = found
        .hidraw
        .as_ref()
        .filter(|_| found.kind.has_sony_outputs())?;
    match OpenOptions::new().write(true).open(node) {
        Ok(_) => None,
        Err(error) => Some(format!(
            "cannot write {}: {error} (install the DualSense udev rule, 70-dualsense.rules)",
            node.display()
        )),
    }
}

#[derive(Debug)]
pub struct Pad {
    pub found: Found,
    event: File,
    hid: Option<File>,
    touchpad: Option<File>,
    sent: Option<Output>,
    seq: u8,
    effect: Option<i16>,
    motors: Option<(u16, u16)>,
}

impl Pad {
    pub fn open(found: Found) -> io::Result<Pad> {
        let event = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&found.event)?;
        let hid = found
            .hidraw
            .as_ref()
            .filter(|_| found.kind.has_sony_outputs())
            .and_then(|node| OpenOptions::new().write(true).open(node).ok());
        Ok(Pad {
            found,
            event,
            hid,
            touchpad: None,
            sent: None,
            seq: 0,
            effect: None,
            motors: None,
        })
    }

    pub fn open_input(mut found: Found) -> io::Result<Pad> {
        let open = |write| {
            OpenOptions::new()
                .read(true)
                .write(write)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(&found.event)
        };
        let event = match open(true) {
            Ok(f) => f,
            Err(_) => {
                found.rumble = false;
                open(false)?
            }
        };
        let touchpad = found.touchpad.as_ref().and_then(|node| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(node)
                .ok()
        });
        Ok(Pad {
            found,
            event,
            hid: None,
            touchpad,
            sent: None,
            seq: 0,
            effect: None,
            motors: None,
        })
    }

    pub fn can_rumble(&self) -> bool {
        self.found.rumble
    }

    pub fn event_bits(&self) -> io::Result<[u8; EV_BYTES]> {
        self.bits(0)
    }

    pub fn key_bits(&self) -> io::Result<[u8; KEY_BYTES]> {
        self.bits(0x01)
    }

    pub fn abs_bits(&self) -> io::Result<[u8; ABS_BYTES]> {
        self.bits(0x03)
    }

    fn bits<const N: usize>(&self, ev: u16) -> io::Result<[u8; N]> {
        let mut bits = [0u8; N];
        // SAFETY: `bits` has room for `N` bytes, the length `eviocgbit(ev, N)` tells the kernel.
        if unsafe { libc::ioctl(self.event.as_raw_fd(), eviocgbit(ev, N), bits.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(bits)
    }

    /// Whether the touchpad is clicked down now (false without one, or when it cannot be read).
    pub fn touchpad_clicked(&self) -> bool {
        let Some(touchpad) = &self.touchpad else {
            return false;
        };
        let mut keys = [0u8; KEY_BYTES];
        // SAFETY: `keys` has room for `KEY_BYTES`, matching `EVIOCGKEY`.
        if unsafe { libc::ioctl(touchpad.as_raw_fd(), EVIOCGKEY, keys.as_mut_ptr()) } < 0 {
            return false;
        }
        keys.get(usize::from(BTN_LEFT / 8)).is_some_and(|b| b & (1 << (BTN_LEFT % 8)) != 0)
    }

    pub fn read_keys(&self, keys: &mut [u8; KEY_BYTES]) -> io::Result<()> {
        // SAFETY: `keys` has room for `KEY_BYTES`, matching `EVIOCGKEY`.
        if unsafe { libc::ioctl(self.event.as_raw_fd(), EVIOCGKEY, keys.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn read_abs(&self, code: u16) -> io::Result<AbsInfo> {
        let mut info = AbsInfo::default();
        // SAFETY: `info` is `struct input_absinfo`, matching `eviocgabs(code)`.
        if unsafe { libc::ioctl(self.event.as_raw_fd(), eviocgabs(code), &raw mut info) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    pub fn has_outputs(&self) -> bool {
        self.hid.is_some()
    }

    pub fn set_outputs(&mut self, out: &Output) -> io::Result<bool> {
        if self.sent.as_ref() == Some(out) {
            return Ok(false);
        }
        let Some(hid) = self.hid.as_mut() else {
            return Ok(false);
        };
        let bytes: Vec<u8> = match (self.found.kind, self.found.bus) {
            (Kind::DualSense | Kind::DualSenseEdge, BUS_USB) => report::usb_report(out).to_vec(),
            (Kind::DualSense | Kind::DualSenseEdge, BUS_BLUETOOTH) => {
                let r = report::bluetooth_report(out, self.seq).to_vec();
                self.seq = (self.seq + 1) & 0x0f;
                r
            }
            (Kind::DualShock4, BUS_USB) => report::dualshock4_usb_report(out).to_vec(),
            (Kind::DualShock4, BUS_BLUETOOTH) => report::dualshock4_bluetooth_report(out).to_vec(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no output report for this pad's kind and bus",
                ));
            }
        };
        hid.write_all(&bytes)?;
        self.sent = Some(*out);
        Ok(true)
    }

    pub fn rumble(&mut self, strong: u16, weak: u16) -> io::Result<()> {
        if !self.found.rumble {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the pad offers no force feedback",
            ));
        }
        if self.motors == Some((strong, weak)) {
            return Ok(());
        }
        self.motors = Some((strong, weak));
        let fd = self.event.as_raw_fd();
        let mut effect = FfEffect {
            kind: FF_RUMBLE,
            id: self.effect.unwrap_or(-1),
            // Until changed: a length-0 effect never stops on its own.
            replay_length: 0,
            strong_magnitude: strong,
            weak_magnitude: weak,
            ..Default::default()
        };
        // SAFETY: `effect` is a `struct ff_effect`; the kernel writes the id back into it.
        if unsafe { libc::ioctl(fd, EVIOCSFF, &raw mut effect) } < 0 {
            let error = io::Error::last_os_error();
            if matches!(
                error.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::ETIMEDOUT)
            ) {
                self.found.rumble = false;
            }
            return Err(error);
        }
        self.effect = Some(effect.id);
        // Played after each upload: the kernel copies a new effect in only after the driver's
        // upload returns, so a playing effect could keep its old levels.
        let mut play = [0u8; 24];
        play[16..18].copy_from_slice(&EV_FF.to_ne_bytes());
        play[18..20].copy_from_slice(&(effect.id as u16).to_ne_bytes());
        play[20..24].copy_from_slice(&1i32.to_ne_bytes());
        self.event.write_all(&play)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(EVIOCGKEY, 0x8060_4518);
        assert_eq!(eviocgbit(0, EV_BYTES), 0x8004_4520);
        assert_eq!(eviocgbit(0x01, KEY_BYTES), 0x8060_4521);
        assert_eq!(eviocgabs(0), 0x8018_4540);
        assert_eq!(EVIOCSFF, 0x4030_4580);
    }

    /// One input node in a fake sysfs: `usb` is its USB device's directory, `interface` the interface under it.
    fn node(sys: &Path, event: &str, usb: &str, interface: &str, hid: &str, keys: &str) {
        let usb_dir = sys.join("devices").join(usb);
        let hid_dir = usb_dir.join(interface).join(hid);
        let input = hid_dir.join("input").join(format!("input-{event}"));
        fs::create_dir_all(input.join("capabilities")).unwrap();
        fs::create_dir_all(input.join(event)).unwrap();
        fs::write(usb_dir.join("uevent"), "DEVTYPE=usb_device\n").unwrap();
        let ids: Vec<&str> = hid.split(['.', ':']).collect();
        fs::write(
            hid_dir.join("uevent"),
            format!("HID_ID={}:0000{}:0000{}\n", ids[0], ids[1], ids[2]),
        )
        .unwrap();
        fs::write(input.join("capabilities/key"), keys).unwrap();
        fs::write(input.join("name"), event).unwrap();
        let class = sys.join("class/input").join(event);
        fs::create_dir_all(&class).unwrap();
        std::os::unix::fs::symlink(&input, class.join("device")).unwrap();
    }

    #[test]
    fn only_a_joystick_beside_a_keyboard_on_one_usb_device_is_marked() {
        // Bits 30, 44 and 57 (A, Z, Space) in the lowest word; BTN_JOYSTICK (0x120) and
        // BTN_GAMEPAD (0x130) in the fifth.
        const KEYBOARD: &str = "200100040000000";
        const JOYSTICK: &str = "100000000 0 0 0 0";
        const GAMEPAD: &str = "1000000000000 0 0 0 0";
        // (node, USB device, interface, HID device, keys, marked)
        let cases = [
            // A Q1 HE on its cable: keyboard and joystick on one interface.
            (
                "event1",
                "usb1/1-1",
                "1-1:1.0",
                "0003:3434:0B11.0001",
                KEYBOARD,
                None,
            ),
            (
                "event2",
                "usb1/1-1",
                "1-1:1.0",
                "0003:3434:0B11.0001",
                JOYSTICK,
                Some(true),
            ),
            // The Link receiver: keyboard and joystick on two interfaces of one device.
            (
                "event3",
                "usb1/1-2",
                "1-2:1.2",
                "0003:3434:D030.0003",
                KEYBOARD,
                None,
            ),
            (
                "event4",
                "usb1/1-2",
                "1-2:1.1",
                "0003:3434:D030.0002",
                JOYSTICK,
                Some(true),
            ),
            // A flight stick and a gamepad on their own.
            (
                "event5",
                "usb1/1-3",
                "1-3:1.0",
                "0003:044F:B10A.0004",
                JOYSTICK,
                Some(false),
            ),
            (
                "event6",
                "usb1/1-4",
                "1-4:1.0",
                "0003:054C:0CE6.0005",
                GAMEPAD,
                Some(false),
            ),
            // A gamepad beside a keyboard on one device stays a pad.
            (
                "event7",
                "usb1/1-5",
                "1-5:1.0",
                "0003:1234:5678.0007",
                KEYBOARD,
                None,
            ),
            (
                "event8",
                "usb1/1-5",
                "1-5:1.1",
                "0003:1234:5678.0008",
                "1000100000000 0 0 0 0",
                Some(false),
            ),
            // A Bluetooth keyboard and joystick behind one adapter are two devices.
            (
                "event9",
                "usb2/2-1",
                "2-1:1.0/bluetooth/hci0/hci0:1",
                "0005:046D:B342.0009",
                KEYBOARD,
                None,
            ),
            (
                "event10",
                "usb2/2-1",
                "2-1:1.0/bluetooth/hci0/hci0:2",
                "0005:044F:B10A.000A",
                JOYSTICK,
                Some(false),
            ),
        ];
        let root = tempfile::tempdir().unwrap();
        for (event, usb, interface, hid, keys, _) in cases {
            node(root.path(), event, usb, interface, hid, keys);
        }

        let found = scan(Path::new("/dev"), root.path());

        let marked: Vec<(&str, bool)> = found
            .iter()
            .map(|f| (f.name.as_str(), f.keyboard_joystick))
            .collect();
        let want: Vec<(&str, bool)> = cases
            .iter()
            .filter_map(|&(event, .., marked)| marked.map(|m| (event, m)))
            .collect();
        assert_eq!(marked, want);
    }

    #[test]
    fn a_sony_pad_finds_the_touchpad_beside_it_and_other_pads_do_not() {
        // Keys as a DualSense reports them: the pad's buttons from BTN_SOUTH (0x130) up; its
        // touchpad node's BTN_LEFT (0x110), BTN_TOOL_FINGER, BTN_TOUCH and BTN_TOOL_DOUBLETAP.
        const PAD: &str = "7fdb000000000000 0 0 0 0";
        const TOUCHPAD: &str = "2420 10000 0 0 0 0";
        let root = tempfile::tempdir().unwrap();
        // (node, USB device, HID device, keys)
        let nodes = [
            ("event8", "usb1/1-1", "0003:054C:0CE6.0001", PAD),
            ("event9", "usb1/1-1", "0003:054C:0CE6.0001", "0"),
            ("event10", "usb1/1-1", "0003:054C:0CE6.0001", TOUCHPAD),
            // A pad not of Sony's with a touchpad-like node beside it.
            ("event20", "usb1/1-2", "0003:1234:5678.0002", PAD),
            ("event21", "usb1/1-2", "0003:1234:5678.0002", TOUCHPAD),
        ];
        for (event, usb, hid, keys) in nodes {
            node(root.path(), event, usb, "1-x:1.3", hid, keys);
        }

        let found = scan(Path::new("/dev"), root.path());

        let touchpads: Vec<(&str, Option<PathBuf>)> =
            found.iter().map(|f| (f.name.as_str(), f.touchpad.clone())).collect();
        assert_eq!(
            touchpads,
            [
                ("event8", Some(PathBuf::from("/dev/input/event10"))),
                ("event20", None),
            ]
        );
    }
}
