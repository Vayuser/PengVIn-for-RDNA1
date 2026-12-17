use std::num::NonZeroU64;

use pengvin_core::config::Installed;
use pengvin_core::paths::Place;

use crate::frame::DrawRange;
use crate::topology::Affinity;
use crate::vk::hdr_settings::{PeakNits, WhiteNits};
use crate::vk::host::Portable;

#[derive(Debug, Clone)]
pub struct Settings {
    pub cache: Place,
    pub splash: bool,
    pub vsync: bool,
    pub hdr: Hdr,
    pub present_limit: Option<NonZeroU64>,
    pub kept_mb: KeptMb,
    pub portable: Portable,
    pub arena: bool,
    pub affinity: Affinity,
    pub world_draws: Option<DrawRange>,
    pub card_detail: CardDetail,
    pub deep: Deep,
    pub dlss: crate::external::dlss::Dlss,
    pub xefg: Option<crate::vk::dlssg::xefg::Asked>,
    pub dlssg: Option<crate::vk::dlssg::Asked>,
    pub frame_start: FrameStart,
    /// `dev.targets_on_card`: render targets and depth in card-only memory (see [`TargetsOnCard`]).
    pub targets_on_card: TargetsOnCard,
    pub discard: Discard,
    /// `dev.marks`: per-call GPU breadcrumbs (`VK_AMD_buffer_marker`) and hung-call sampler.
    pub marks: bool,
    /// `dev.mip_bias`: levels added to the LOD bias of every sampler the title makes in its heaps.
    pub mip_bias: MipBias,
}

/// `display.frame_start`: what holds the beginning of the title's frames, at its pace wait, so that a frame begins as
/// late as it can and still make its present ([`crate::pacing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameStart {
    /// A frame begins when the title begins it.
    Off,
    /// Present-timed: held to its present's deadline less the work learned from the frames before, so that it is ready
    /// right at its present (the design is Hufflez's runtime's).
    PresentTimed,
    /// AMD Anti-Lag 2 (`VK_AMD_anti_lag`): RADV decides how long the frame waits, by how long the card takes.
    /// Where the device does not offer it, present-timed.
    #[default]
    AntiLag,
}

/// Where the images of render targets and depth buffers live: on GFX12 the card compresses colour and depth only
/// in pages the kernel made for compression, which RADV asks for in card-only memory (no CPU access) and never in
/// title memory, whose pages the CPU maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetsOnCard {
    /// All images in title memory.
    Off,
    /// Render targets and depth that would be bound at the title's address are held at addresses of ours
    /// instead, and every held image used as a render target or depth (not aliased) goes to card-only memory.
    /// Console-linear targets (the title's CPU reads them) stay bound; shared depth aliases are untouched.
    #[default]
    All,
}

/// `dev.discard_zero`, `dev.discard_poison`, `dev.discard_tally`: how the title's discarding texture barriers are zeroed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discard {
    pub zero: DiscardZero,
    pub poison: DiscardPoison,
    pub tally: bool,
}

/// How a texture barrier with `D3D12_TEXTURE_BARRIER_FLAG_DISCARD` zeroes the colour ranges it names (the console's discard zeroes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardZero {
    /// The call's full barrier, then each range's clear behind a barrier of its own.
    Each,
    /// A range that is a whole image bound at a title address in an identity window (GFX12 hosts) is zeroed by a
    /// fill of its bytes; the others are cleared with `vkCmdClearColorImage`, in runs of ranges that share no byte,
    /// behind one barrier a run.
    Fill,
    /// As `fill`, but a class of texture that `discard_classes.txt` lists with need 0 is not zeroed; a class it does
    /// not list, and every class before the title's render and output sizes are known, is.
    #[default]
    Need,
}

/// Which discards `fill` and `need` write with a loud value instead of zero, so a texel the title reads before it writes it shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DiscardPoison {
    #[default]
    None,
    /// The classes the table marks need 1.
    Need,
    /// What `need` leaves unzeroed.
    Skipped,
    All,
    /// Ids and id ranges of the table: `3,7,20-40`.
    Ids(Vec<(u32, u32)>),
}

impl DiscardPoison {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "none" => Some(Self::None),
            "need" => Some(Self::Need),
            "skipped" => Some(Self::Skipped),
            "all" => Some(Self::All),
            ids => ids
                .split(',')
                .map(|part| {
                    let (lo, hi) = part.split_once('-').unwrap_or((part, part));
                    let (lo, hi) = (lo.trim().parse().ok()?, hi.trim().parse().ok()?);
                    (lo <= hi).then_some((lo, hi))
                })
                .collect::<Option<Vec<(u32, u32)>>>()
                .map(Self::Ids),
        }
    }
}

impl std::fmt::Display for DiscardPoison {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::Need => f.write_str("need"),
            Self::Skipped => f.write_str("skipped"),
            Self::All => f.write_str("all"),
            Self::Ids(ranges) => {
                let parts: Vec<String> = ranges.iter().map(|&(lo, hi)| if lo == hi { lo.to_string() } else { format!("{lo}-{hi}") }).collect();
                f.write_str(&parts.join(","))
            }
        }
    }
}

impl serde::Serialize for DiscardPoison {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for DiscardPoison {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!("`{text}` is not none, need, skipped, all or ids of discard_classes.txt like 3,7,20-40"))
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Deep {
    pub bare_every: u32,
    pub every: u32,
    pub slow_ms: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardDetail {
    #[default]
    Passes,
    Draws,
}

pengvin_core::choices!(CardDetail {
    CardDetail::Passes => "Passes",
    CardDetail::Draws => "Draws",
});

pengvin_core::choices!(FrameStart {
    FrameStart::Off => "Off",
    FrameStart::PresentTimed => "Present-Timed",
    FrameStart::AntiLag => "AMD Anti-Lag 2",
});

pengvin_core::choices!(TargetsOnCard {
    TargetsOnCard::Off => "Off",
    TargetsOnCard::All => "All render targets",
});

pengvin_core::choices!(DiscardZero {
    DiscardZero::Each => "Each range",
    DiscardZero::Fill => "Fill",
    DiscardZero::Need => "Where needed",
});

pengvin_core::choices!(open DiscardPoison {
    DiscardPoison::None => "None",
    DiscardPoison::Need => "Needed",
    DiscardPoison::Skipped => "Skipped",
    DiscardPoison::All => "All",
});

#[derive(Debug, Clone, Default)]
pub struct Hdr {
    pub on: bool,
    pub peak: PeakNits,
    pub paper_white: WhiteNits,
    pub ui_white: Option<WhiteNits>,
}

pengvin_core::bounded!(
    /// Mip levels added to the title's own LOD bias; negative picks finer levels (sharper, more shimmer).
    pub struct MipBias(f32) = 0.0,
    levels if (-3.0..=1.0).contains(&levels),
    "levels from -3.0 to 1.0"
);

pengvin_core::bounded!(
    pub struct KeptMb(u64) = 0,
    megabytes if megabytes <= 1 << 20,
    "megabytes up to 1048576 (a terabyte)"
);

impl Settings {
    pub fn for_tools() -> Self {
        let cache = pengvin_core::paths::configured("paths.cache").unwrap_or_else(pengvin_core::paths::cache_home);
        Self {
            cache: Place::new(cache),
            splash: false,
            vsync: false,
            hdr: Hdr::default(),
            present_limit: None,
            kept_mb: KeptMb::default(),
            portable: Portable::default(),
            arena: false,
            affinity: Affinity::default(),
            world_draws: None,
            card_detail: CardDetail::default(),
            deep: Deep::default(),
            dlss: crate::external::dlss::Dlss::Off,
            xefg: None,
            dlssg: None,
            frame_start: FrameStart::default(),
            targets_on_card: TargetsOnCard::default(),
            discard: Discard::default(),
            marks: false,
            mip_bias: MipBias::default(),
        }
    }
}

static SETTINGS: Installed<Settings> = Installed::new();

pub fn install(settings: Settings) {
    SETTINGS.install(settings);
}

pub fn settings() -> &'static Settings {
    SETTINGS.get_or_install(Settings::for_tools)
}
