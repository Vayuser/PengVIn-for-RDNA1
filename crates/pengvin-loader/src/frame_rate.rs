use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Interval {
    Title,
    Ms(f64),
}

impl Default for Interval {
    fn default() -> Self {
        Self::Ms(10.0)
    }
}

pengvin_core::choices!(open Interval {
    Interval::Title => "Title default",
    Interval::Ms(0.0) => "Uncapped",
    Interval::Ms(10.0) => "10 ms",
});

impl Serialize for Interval {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Title => serializer.serialize_str("title"),
            Self::Ms(ms) => serializer.serialize_f64(*ms),
        }
    }
}

impl<'de> Deserialize<'de> for Interval {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(f64),
            Text(String),
        }
        let expected = "milliseconds from 0 (uncapped) to 1000, or \"title\"";
        match Raw::deserialize(deserializer)? {
            Raw::Number(ms) if ms.is_finite() && (0.0..=1000.0).contains(&ms) => Ok(Self::Ms(ms)),
            Raw::Text(text) if text == "title" => Ok(Self::Title),
            Raw::Number(ms) => Err(serde::de::Error::custom(format!("{ms} is not {expected}"))),
            Raw::Text(text) => Err(serde::de::Error::custom(format!("`{text}` is not {expected}"))),
        }
    }
}

pub fn asked_interval_ms() -> Option<f64> {
    match crate::settings::settings().frame_interval {
        Interval::Title => None,
        Interval::Ms(ms) => Some(ms),
    }
}

pub fn title_rate(interval_ms: f64) -> u32 {
    if interval_ms <= 0.0 {
        0
    } else {
        ((1000.0 / interval_ms).round() as u32).clamp(1, 1000)
    }
}

pub(crate) fn title_frame_us(rate: u32) -> u32 {
    let clamped = if rate == 0 || rate >= 1000 {
        1000
    } else {
        rate
    };
    (1_000_000.0_f32 / clamped as f32) as u32
}

pub fn title_interval_us(rate: u32, display_120: bool) -> u32 {
    const TABLE: [[u32; 5]; 2] = [
        [16667, 16667, 33333, 50000, 66667],
        [8333, 8333, 16667, 25000, 33333],
    ];
    let fps = (1_000_000.0_f32 / title_frame_us(rate) as f32) as u32 & 0xffff;
    let display = if display_120 { 120 } else { 60 };
    let index = if fps <= display {
        (display / fps.max(1)).min(4)
    } else {
        1
    };
    TABLE[usize::from(display_120)][index as usize]
}

pub struct Site {
    pub at: usize,
    pub kind: Kind,
    pub bytes: &'static [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Load,
    SimRate,
}

pub const SITES: [Site; 3] = [
    Site {
        at: 0x1e0fc62,
        kind: Kind::Load,
        bytes: &[
            0x8b, 0x87, 0x10, 0x02, 0x00, 0x00, 0xba, 0xe8, 0x03, 0x00, 0x00, 0xc5, 0xfa, 0x10,
            0x0d, 0x9f, 0xa1, 0x34, 0x04, 0xb9, 0xe8, 0x03, 0x00, 0x00, 0x3d, 0xe8, 0x03, 0x00,
            0x00, 0x0f, 0x42, 0xd0, 0x85, 0xc0, 0x0f, 0x44, 0xd1, 0xc5, 0xea, 0x2a, 0xc2, 0xc5,
            0xf2, 0x5e, 0xc0, 0xc4, 0xe1, 0xfa, 0x2c, 0xc0, 0x89, 0x05, 0x12, 0x88, 0xae, 0x07,
        ],
    },
    Site {
        at: 0x224359a,
        kind: Kind::Load,
        bytes: &[
            0x8b, 0x86, 0x10, 0x02, 0x00, 0x00, 0xba, 0xe8, 0x03, 0x00, 0x00, 0xc5, 0xfa, 0x10,
            0x0d, 0x67, 0x68, 0xf1, 0x03, 0xb9, 0xe8, 0x03, 0x00, 0x00, 0x3d, 0xe8, 0x03, 0x00,
            0x00, 0x0f, 0x42, 0xd0, 0x85, 0xc0, 0x0f, 0x44, 0xd1, 0xb1, 0xff, 0xc5, 0xea, 0x2a,
            0xc2, 0xc5, 0xf2, 0x5e, 0xc0, 0xc4, 0xe1, 0xfa, 0x2c, 0xc0, 0x89, 0x05, 0xd8, 0x4e,
            0x6b, 0x07,
        ],
    },
    Site {
        at: 0x2241fdb,
        kind: Kind::SimRate,
        bytes: &[
            0x83, 0xb8, 0x10, 0x02, 0x00, 0x00, 0x00, 0x74, 0x12, 0xe8, 0xc7, 0xa1, 0xe0, 0x02,
            0x8b, 0x80, 0x10, 0x02, 0x00, 0x00, 0xc4, 0xe1, 0xfa, 0x2a, 0xc0,
        ],
    },
];

pub const FRAME_US: usize = 0x98f84ac;
pub const LIMITER_ON: usize = 0x7453ec9;
pub const TIMERS: [usize; 7] = [
    0xa943788, 0x856c6b4, 0xabbef40, 0xa958358, 0xa958380, 0x74fa558, 0xa943768,
];

const SIM_RATE_HZ: u32 = 1000;

fn replacement(kind: Kind, rate: u32) -> Vec<u8> {
    let r = rate.to_le_bytes();
    match kind {
        Kind::Load => vec![0xb8, r[0], r[1], r[2], r[3], 0x90],
        Kind::SimRate => vec![0xb8, r[0], r[1], r[2], r[3], 0xeb, 0x0d],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    Differs,
    Failed(&'static str),
}

/// # Safety
/// The image stays mapped and no thread runs its code yet.
pub unsafe fn apply(
    base: usize,
    size: usize,
    target_rate: Option<u32>,
    sites: &[Site],
) -> Vec<Patched> {
    use pengvin_linux::mem;
    sites
        .iter()
        .filter_map(|site| {
            let rate = match site.kind {
                Kind::Load => target_rate?,
                Kind::SimRate => SIM_RATE_HZ,
            };
            let code = replacement(site.kind, rate);
            let len = code.len();
            let done = (|| {
                if site.bytes.len() < len || site.at.checked_add(site.bytes.len()).is_none_or(|end| end > size) {
                    return Patched::Failed("outside the image");
                }
                let at = base + site.at;
                // SAFETY: inside the mapped image (checked above).
                let there = unsafe { std::slice::from_raw_parts(at as *const u8, site.bytes.len()) };
                if there != site.bytes {
                    return Patched::Differs;
                }
                // SAFETY: the load's bytes, made writable for this and put back; nothing runs them yet.
                if unsafe { mem::patch(at, len, |bytes| bytes.copy_from_slice(&code)) }.is_err() {
                    return Patched::Failed("the system would not make it writable");
                }
                Patched::Done
            })();
            let offset = format_args!("{:#x}", site.at);
            match done {
                Patched::Done => tracing::info!(site = %offset, kind = ?site.kind, rate, "frame rate: the title's read of its frame rate setting patched (display.frame_interval)"),
                Patched::Differs => tracing::warn!(site = %offset, "frame rate: not patched, the title's bytes there are not the ones expected (another build?)"),
                Patched::Failed(why) => tracing::warn!(site = %offset, why, "frame rate: not patched"),
            }
            Some(done)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_sites_use_separate_display_and_simulation_rates() {
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let place = libc::mmap(
                std::ptr::null_mut(),
                0x10000,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(place, libc::MAP_FAILED);
            let place = place.cast::<u8>();
            let bytes = SITES[0].bytes;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), place.add(0x100), bytes.len());
            let mut other = SITES[1].bytes.to_vec();
            other[2] = 0x14; // [rsi+214h]
            std::ptr::copy_nonoverlapping(other.as_ptr(), place.add(0x200), other.len());
            let settings = [30u32; 0x100];
            let sim = SITES[2].bytes;
            let mut f = vec![0x48, 0xb8];
            f.extend((settings.as_ptr() as u64).to_le_bytes());
            let window_at = f.len();
            f.extend(sim);
            f.push(0xc3);
            std::ptr::copy_nonoverlapping(f.as_ptr(), place.add(0x300), f.len());
            let mine = [
                Site {
                    at: 0x100,
                    kind: Kind::Load,
                    bytes,
                },
                Site {
                    at: 0x200,
                    kind: Kind::Load,
                    bytes: SITES[1].bytes,
                },
                Site {
                    at: 0x300 + window_at,
                    kind: Kind::SimRate,
                    bytes: sim,
                },
                Site {
                    at: 0xfff0,
                    kind: Kind::Load,
                    bytes,
                },
            ];
            let done = apply(place as usize, 0x10000, Some(60), &mine);
            assert_eq!(done[..3], [Patched::Done, Patched::Differs, Patched::Done]);
            assert!(matches!(done[3], Patched::Failed(_)));
            let after = std::slice::from_raw_parts(place.add(0x100), bytes.len());
            assert_eq!(after[..6], [0xb8, 60, 0, 0, 0, 0x90]);
            assert_eq!(after[6..], bytes[6..]);
            assert_eq!(
                std::slice::from_raw_parts(place.add(0x200), other.len()),
                &other[..]
            );
            let rate: extern "win64" fn() -> f32 = std::mem::transmute(place.add(0x300));
            assert_eq!(rate(), 1000.0);
            libc::munmap(place.cast(), 0x10000);
        }
    }
}
