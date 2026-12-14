
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Off,
    Feedback {
        position: u8,
        strength: u8,
    },
    Weapon {
        start: u8,
        end: u8,
        strength: u8,
    },
    Vibration {
        position: u8,
        amplitude: u8,
        frequency: u8,
    },
    MultiFeedback([u8; 10]),
    MultiVibration {
        frequency: u8,
        amplitudes: [u8; 10],
    },
    Slope {
        start: u8,
        end: u8,
        start_strength: u8,
        end_strength: u8,
    },
}

impl Trigger {
    pub fn in_range(&self) -> bool {
        match *self {
            Trigger::Off => true,
            Trigger::Feedback { position, strength } => position <= 9 && strength <= 8,
            Trigger::Weapon {
                start,
                end,
                strength,
            } => (2..=7).contains(&start) && end > start && end <= 8 && strength <= 8,
            Trigger::Vibration {
                position,
                amplitude,
                ..
            } => position <= 9 && amplitude <= 8,
            Trigger::MultiFeedback(zones) => zones.iter().all(|&s| s <= 8),
            Trigger::Slope {
                start,
                end,
                start_strength,
                end_strength,
            } => {
                start <= 8
                    && end > start
                    && end <= 9
                    && (1..=8).contains(&start_strength)
                    && (1..=8).contains(&end_strength)
            }
            Trigger::MultiVibration { amplitudes, .. } => amplitudes.iter().all(|&a| a <= 8),
        }
    }
}

pub fn encode(effect: Trigger) -> [u8; 11] {
    let mut out = [0u8; 11];
    let zones = |out: &mut [u8; 11], mode: u8, strengths: &[u8; 10]| {
        let (mut active, mut force) = (0u16, 0u32);
        for (i, &s) in strengths.iter().enumerate() {
            if s > 0 {
                active |= 1 << i;
                force |= u32::from((s.min(8) - 1) & 7) << (3 * i);
            }
        }
        if active == 0 {
            out[0] = 0x05;
            return;
        }
        out[0] = mode;
        out[1..3].copy_from_slice(&active.to_le_bytes());
        out[3..7].copy_from_slice(&force.to_le_bytes());
    };
    match effect {
        Trigger::Off => out[0] = 0x05,
        Trigger::Feedback { position, strength } => {
            let mut s = [0u8; 10];
            for z in s.iter_mut().skip(usize::from(position.min(9))) {
                *z = strength;
            }
            zones(&mut out, 0x21, &s);
        }
        Trigger::Weapon {
            start,
            end,
            strength,
        } => {
            let (start, end) = (start.clamp(2, 7), end.clamp(start.clamp(2, 7) + 1, 8));
            if strength == 0 {
                out[0] = 0x05;
            } else {
                let mask: u16 = (1 << start) | (1 << end);
                out[0] = 0x25;
                out[1..3].copy_from_slice(&mask.to_le_bytes());
                out[3] = (strength.min(8) - 1) & 7;
            }
        }
        Trigger::Vibration {
            position,
            amplitude,
            frequency,
        } => {
            let mut s = [0u8; 10];
            for z in s.iter_mut().skip(usize::from(position.min(9))) {
                *z = amplitude;
            }
            if frequency == 0 {
                out[0] = 0x05;
            } else {
                zones(&mut out, 0x26, &s);
                if out[0] == 0x26 {
                    out[9] = frequency;
                }
            }
        }
        Trigger::MultiFeedback(s) => zones(&mut out, 0x21, &s),
        Trigger::MultiVibration {
            frequency,
            amplitudes,
        } => {
            if frequency == 0 {
                out[0] = 0x05;
            } else {
                zones(&mut out, 0x26, &amplitudes);
                if out[0] == 0x26 {
                    out[9] = frequency;
                }
            }
        }
        Trigger::Slope {
            start,
            end,
            start_strength,
            end_strength,
        } => {
            let zones = (1u16 << start.min(9)) | (1u16 << end.min(9));
            out[0] = 0x22;
            out[1..3].copy_from_slice(&zones.to_le_bytes());
            let (from, to) = (start_strength.wrapping_sub(1), end_strength.wrapping_sub(1));
            out[3] = (from & 7) | ((to & 7) << 3);
        }
    }
    out
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    pub triggers: [Option<Trigger>; 2],
    pub light_bar: Option<[u8; 3]>,
}

pub const LIGHT_BAR_DEFAULT: [u8; 3] = [0, 0, 64];

/// The common part of an output report (after the report id, and for
/// Bluetooth after its two tag bytes): 47 bytes.
fn common(out: &Output) -> [u8; 47] {
    let mut c = [0u8; 47];
    if let Some(r) = out.triggers[1] {
        c[0] |= 0x04;
        c[10..21].copy_from_slice(&encode(r));
    }
    if let Some(l) = out.triggers[0] {
        c[0] |= 0x08;
        c[21..32].copy_from_slice(&encode(l));
    }
    if let Some([r, g, b]) = out.light_bar {
        c[1] |= 0x04;
        c[44] = r;
        c[45] = g;
        c[46] = b;
    }
    c
}

/// USB output report 0x02 (63 bytes).
pub fn usb_report(out: &Output) -> [u8; 63] {
    let mut r = [0u8; 63];
    r[0] = 0x02;
    r[1..48].copy_from_slice(&common(out));
    r
}

/// Bluetooth output report 0x31 (78 bytes) with sequence number `seq` (0-15).
pub fn bluetooth_report(out: &Output, seq: u8) -> [u8; 78] {
    let mut r = [0u8; 78];
    r[0] = 0x31;
    r[1] = (seq & 0x0f) << 4;
    r[2] = 0x10;
    r[3..50].copy_from_slice(&common(out));
    let crc = crc32(&[&[0xa2], &r[..74]]);
    r[74..].copy_from_slice(&crc.to_le_bytes());
    r
}

/// DualShock 4 USB output report 0x05 (32 bytes): the light bar only.
pub fn dualshock4_usb_report(out: &Output) -> [u8; 32] {
    let mut r = [0u8; 32];
    r[0] = 0x05;
    if let Some([red, green, blue]) = out.light_bar {
        r[1] = 0x02;
        r[6] = red;
        r[7] = green;
        r[8] = blue;
    }
    r
}

/// DualShock 4 Bluetooth output report 0x11 (78 bytes): the light bar only,
/// with the report's CRC.
pub fn dualshock4_bluetooth_report(out: &Output) -> [u8; 78] {
    let mut r = [0u8; 78];
    r[0] = 0x11;
    r[1] = 0xc0;
    if let Some([red, green, blue]) = out.light_bar {
        r[3] = 0x02;
        r[8] = red;
        r[9] = green;
        r[10] = blue;
    }
    let crc = crc32(&[&[0xa2], &r[..74]]);
    r[74..].copy_from_slice(&crc.to_le_bytes());
    r
}

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for part in parts {
        for &b in *part {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}
