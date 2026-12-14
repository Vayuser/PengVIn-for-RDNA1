
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::report::{self, Output};

const SONY: u16 = 0x054c;
const DUALSENSE: u16 = 0x0ce6;
const DUALSENSE_EDGE: u16 = 0x0df2;
const DUALSHOCK4: [u16; 2] = [0x05c4, 0x09cc];

const BUS_USB: u16 = 0x0003;
const BUS_BLUETOOTH: u16 = 0x0005;

const BTN_JOYSTICK: u16 = 0x120;
const BTN_GAMEPAD: u16 = 0x130;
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
    Other,
}

impl Kind {
    fn of(vendor: u16, product: u16) -> Kind {
        match (vendor, product) {
            (SONY, DUALSENSE) => Kind::DualSense,
            (SONY, DUALSENSE_EDGE) => Kind::DualSenseEdge,
            (SONY, p) if DUALSHOCK4.contains(&p) => Kind::DualShock4,
            _ => Kind::Other,
        }
    }

    pub fn has_outputs(self) -> bool {
        !matches!(self, Kind::Other)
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
    pub driver: String,
    pub hidraw: Option<PathBuf>,
    pub rumble: bool,
}

impl Found {
    pub fn is_usb(&self) -> bool {
        self.bus == BUS_USB
    }
}

pub fn scan(dev: &Path, sys: &Path) -> Vec<Found> {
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
    nodes
        .into_iter()
        .filter_map(|(_, name)| probe(dev, sys, &name))
        .collect()
}

fn probe(dev: &Path, sys: &Path, name: &str) -> Option<Found> {
    let class = sys.join("class/input").join(name);
    let device = class.join("device");
    let keys = fs::read_to_string(device.join("capabilities/key")).ok()?;
    if !has_bit(&keys, BTN_GAMEPAD) && !has_bit(&keys, BTN_JOYSTICK) {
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
    let kind = Kind::of(vendor, product);
    let driver = fs::read_link(device.join("device/driver"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();

    let hidraw = hid
        .filter(|_| kind.has_outputs())
        .and_then(|hid| hidraw_node(&hid, dev));
    let ff = fs::read_to_string(device.join("capabilities/ff")).unwrap_or_default();
    let label = fs::read_to_string(device.join("name")).unwrap_or_default();
    Some(Found {
        event: dev.join("input").join(name),
        name: label.trim().to_owned(),
        kind,
        bus,
        vendor,
        product,
        driver,
        hidraw,
        rumble: has_bit(&ff, FF_RUMBLE),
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
    let node = found.hidraw.as_ref()?;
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
            .and_then(|node| OpenOptions::new().write(true).open(node).ok());
        Ok(Pad {
            found,
            event,
            hid,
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
        Ok(Pad {
            found,
            event,
            hid: None,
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
}
