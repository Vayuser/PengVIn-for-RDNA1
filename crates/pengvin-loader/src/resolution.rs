use std::sync::OnceLock;


use crate::frame_rate::Patched;

pub(crate) const MODES: [(u32, u32); 5] = [
    (1280, 720),
    (1664, 936),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
];

static LISTED_WIDE: OnceLock<(u32, u32)> = OnceLock::new();

/// The wide output listed in place of the title's 4K mode, once it is.
pub fn listed_wide() -> Option<(u32, u32)> {
    LISTED_WIDE.get().copied()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Monitor,
    Size(u32, u32),
}

impl Output {
    pub fn size(width: u32, height: u32) -> Result<Self, String> {
        if supported((width, height)) {
            Ok(Self::Size(width, height))
        } else {
            Err(format!("{width}x{height} is not {SUPPORTED}, or \"monitor\""))
        }
    }
}

impl std::fmt::Display for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Monitor => f.write_str("monitor"),
            Self::Size(width, height) => write!(f, "{width}x{height}"),
        }
    }
}

pengvin_core::choices!(open Output {
    Output::Monitor => "Match monitor",
    Output::Size(1280, 720) => "1280 × 720",
    Output::Size(1664, 936) => "1664 × 936",
    Output::Size(1920, 1080) => "1920 × 1080",
    Output::Size(2560, 1440) => "2560 × 1440",
    Output::Size(3840, 2160) => "3840 × 2160",
    Output::Size(2560, 1080) => "2560 × 1080",
    Output::Size(3440, 1440) => "3440 × 1440",
    Output::Size(5120, 1440) => "5120 × 1440",
});

impl serde::Serialize for Output {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Output {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "monitor" {
            return Ok(Self::Monitor);
        }
        let size = text.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
        let Some((width, height)) = size else {
            return Err(serde::de::Error::custom(format!(
                "`{text}` is not WIDTHxHEIGHT, like 2560x1440, or \"monitor\""
            )));
        };
        Self::size(width, height).map_err(serde::de::Error::custom)
    }
}

pengvin_core::bounded!(
    pub struct RenderScale(f32),
    scale if (0.5..=1.0).contains(&scale),
    "a scale from 0.5 to 1.0"
);

fn monitor() -> Option<(u32, u32)> {
    static SIZE: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let size = pengvin_win32::window::screen_size()?;
        if supported(size) {
            return Some(size);
        }
        tracing::warn!(width = size.0, height = size.1, "resolution: the monitor's size is not {SUPPORTED}: the title's own modes");
        None
    })
}

pub fn asked_output() -> Option<(u32, u32)> {
    match crate::settings::settings().output? {
        Output::Size(width, height) => Some((width, height)),
        Output::Monitor => monitor(),
    }
}

pub fn output() -> (u32, u32) {
    asked_output().unwrap_or(FOUR_K)
}

pub const SUPPORTED: &str = "one of the title's modes (1920x1080, 2560x1440, 1280x720, 1664x936, 3840x2160) or a size wider than 16:9 (3440x1440, 2560x1080, 5120x1440: even, 720 to 2160 high, at most 7680 wide)";

pub fn supported(size: (u32, u32)) -> bool {
    MODES.contains(&size) || wide(size)
}

/// Wider than 16:9 by more than 1% (21:9, 32:9); the title lays its UI out at 3840x2160 for it and the host keeps the UI at 16:9, centred.
pub(crate) fn wide((width, height): (u32, u32)) -> bool {
    width % 2 == 0
        && height % 2 == 0
        && (720..=2160).contains(&height)
        && width <= 7680
        && f64::from(width) / f64::from(height) > 16.0 / 9.0 * 1.01
}

/// Below 2/3 the title's largest render size (+0x94, max(2/3, scale)) stays at 2/3.
pub(crate) fn asked_render_scale() -> Option<f32> {
    crate::settings::settings().render_scale.map(RenderScale::get)
}

pub(crate) struct Site {
    pub at: usize,
    pub what: &'static str,
    pub bytes: &'static [u8],
}

pub(crate) const SET_SCREEN_SIZE: usize = 0x2478130;
pub(crate) const SCREEN_HEIGHT: usize = 0xa9438d0;
pub(crate) const HEIGHT_CHANGED: usize = 0xd8c3a0;

/// +0x22434a0 from +0x224352b to +0x2243568: the settings' size handed to
/// the screen size.
pub(crate) const OUTPUT: Site = Site {
    at: 0x224352b,
    what: "settings' output size applied",
    bytes: &[
        0x8b, 0x0d, 0x9b, 0x03, 0x70, 0x08,
        0x8b, 0x86, 0x04, 0x02, 0x00, 0x00,
        0x39, 0xc1, 0x75, 0x0d,
        0x8b, 0x96, 0x08, 0x02, 0x00, 0x00,
        0xe8, 0xea, 0x4b, 0x23, 0x00, 0xeb, 0x20,
        0x8b, 0xbe, 0x08, 0x02, 0x00, 0x00,
        0x8b, 0x2d, 0x7c, 0x03, 0x70, 0x08,
        0x89, 0xc1, 0x89, 0xfa,
        0xe8, 0xd3, 0x4b, 0x23, 0x00,
        0x39, 0xfd, 0x74, 0x07, 0xb1, 0x01,
        0xe8, 0x38, 0x8e, 0xb4, 0xfe,
    ],
};

/// +0x247ad10 is `int3` unless less than 2 MB of the back buffers' pool is left over; for another output size the check becomes a jump over the `int3`.
pub(crate) const POOL_CHECK: Site = Site {
    at: 0x247af25,
    what: "back buffer pool's left-over check",
    bytes: &[0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0x76, 0x01, 0xcc],
};

pub(crate) fn pool_check_code() -> Vec<u8> {
    let mut c = POOL_CHECK.bytes[..8].to_vec();
    c[6] = 0xeb;
    c
}

pub(crate) const FOUR_K: (u32, u32) = (3840, 2160);

pub(crate) const FOUR_K_MODE: Site = Site {
    at: 0x615c100,
    what: "the title's 3840x2160 mode",
    bytes: &[0x00, 0x0f, 0x00, 0x00, 0x70, 0x08, 0x00, 0x00],
};

pub(crate) const BACK_BUFFER_POOL: Site = Site {
    at: 0x247ad4a,
    what: "Series X back buffer pool's size",
    bytes: &[0xb9, 0x00, 0x00, 0x00, 0x04],
};

pub(crate) fn back_buffer_pool(width: u32, height: u32) -> u32 {
    const MIB: u64 = 1 << 20;
    let four_k = u64::from(FOUR_K.0 * FOUR_K.1);
    let output = (64 * MIB * u64::from(width) * u64::from(height)).div_ceil(four_k);
    let bytes = 64 * MIB + output + 2 * MIB;
    // At least two output and two 3840x2160 UI RGBA8 buffers in 64 KiB tiles of 128x128, rounded up to 2 MiB; the share above falls short of it for a wide output.
    let tiled = |(w, h): (u32, u32)| u64::from(w.div_ceil(128)) * u64::from(h.div_ceil(128)) * 64 * 1024;
    let laid_out = (2 * tiled((width, height)) + 2 * tiled(FOUR_K)).next_multiple_of(2 * MIB);
    (bytes.max(laid_out).next_multiple_of(0x10000)) as u32
}

pub(crate) fn back_buffer_pool_code(width: u32, height: u32) -> Vec<u8> {
    let mut c = vec![0xb9];
    c.extend(back_buffer_pool(width, height).to_le_bytes());
    c
}

/// The title's own upscaler, its method +0x28f1e70: `mov dword [rcx+90h],
/// 2/3` (the scale +0x7e9440 renders at).
pub(crate) const OWN_SCALE: Site = Site {
    at: 0x28f1e78,
    what: "the title's own upscaler's render scale",
    bytes: &[0xc7, 0x81, 0x90, 0x00, 0x00, 0x00, 0xab, 0xaa, 0x2a, 0x3f],
};

/// Even in both directions: an odd render width puts purple speckles on the right half in the title's ray traced diffuse lighting.
/// For a wide output the width rounds down to a multiple of 16 ([`WHOLE_TILES`]): its lighting works in 8 pixel tiles at half size, and a partial last column of tiles goes untraced.
/// The title's own upscaler (+0x7e9440): width through rdx, height through r8.
pub(crate) const OWN_SIZE: Site = Site {
    at: 0x7e947b,
    what: "the title's own upscaler's render size",
    bytes: &[
        0xc5, 0xfa, 0x2c, 0xc1,
        0xc5, 0xfa, 0x59, 0xc2,
        0x89, 0x02,
        0xc5, 0xfa, 0x2c, 0xc0,
        0x41, 0x89, 0x00,
        0xc3,
    ],
};

/// FidelityFX's (+0x28ef680, FSR 4): width through rdi, height through rsi, then its epilogue.
pub(crate) const FSR_SIZE: Site = Site {
    at: 0x28ef6c8,
    what: "FidelityFX's render size",
    bytes: &[
        0xc5, 0xfa, 0x2c, 0xc1,
        0x89, 0x07,
        0xc5, 0xfa, 0x59, 0xc2,
        0xc5, 0xfa, 0x2c, 0xc0,
        0x89, 0x06,
        0x48, 0x83, 0xc4, 0x28,
        0x5b, 0x5f, 0x5e, 0x41, 0x5e,
        0xc3,
    ],
};

pub(crate) const EVEN: u8 = 0xfe;
pub(crate) const WHOLE_TILES: u8 = 0xf0;

/// The stub reads nothing relative to where it runs.
pub(crate) fn render_size_stub(site: &Site, width: u8) -> Vec<u8> {
    let mut stub = Vec::with_capacity(site.bytes.len() + 4);
    let mut mask = width;
    let mut i = 0;
    while i < site.bytes.len() {
        if site.bytes[i..].starts_with(&[0xc5, 0xfa, 0x2c]) {
            stub.extend(&site.bytes[i..i + 4]);
            stub.extend([0x24, mask]);
            mask = EVEN;
            i += 4;
        } else {
            stub.push(site.bytes[i]);
            i += 1;
        }
    }
    stub
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply_even_render_size(base: usize, size: usize, output: Option<(u32, u32)>) -> bool {
    let sites = [&OWN_SIZE, &FSR_SIZE];
    let width = if output.is_some_and(wide) { WHOLE_TILES } else { EVEN };
    for site in sites {
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            tracing::warn!(site = format_args!("{:#x}", site.at), what = site.what, ?found, "render size: not kept even, the title's bytes there are not the ones expected (another build?)");
            println!("render size: not kept even: {} at title+{:#x}: {found:?}", site.what, site.at);
            return false;
        }
    }
    for site in sites {
        let at = base + site.at;
        let jump = crate::near::place_near("render size kept even", at, &render_size_stub(site, width)).and_then(|stub| crate::near::jump(at, stub));
        let Some(jump) = jump else {
            tracing::warn!(site = format_args!("{:#x}", site.at), what = site.what, "render size: not kept even, no memory for its stub within reach");
            println!("render size: not kept even: no stub memory near {} at title+{:#x}", site.what, site.at);
            return false;
        };
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, &jump) };
        tracing::info!(site = format_args!("{:#x}", site.at), what = site.what, width_mask = format_args!("{width:#x}"), ?done, "render size: rounded down");
        if done != Patched::Done {
            return false;
        }
    }
    if width == WHOLE_TILES {
        println!("render size: both upscalers' render width rounded down to a multiple of 16 (a wide output), the height to even");
    } else {
        println!("render size: both upscalers' render width and height rounded down to even");
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fsr4Preset {
    #[serde(rename = "native")]
    NativeAA,
    UltraQuality,
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl Fsr4Preset {
    pub fn asked() -> Option<Self> {
        crate::settings::settings().fsr4.preset()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::NativeAA => "native",
            Self::UltraQuality => "ultra_quality",
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::UltraPerformance => "ultra_performance",
        }
    }

    fn mode(self) -> u8 {
        match self {
            Self::NativeAA => 0,
            Self::UltraQuality => 1,
            Self::Quality => 1,
            Self::Balanced => 2,
            Self::Performance => 3,
            Self::UltraPerformance => 4,
        }
    }

    pub fn scale(self) -> f32 {
        match self {
            Self::NativeAA => 1.0,
            Self::UltraQuality => 1.0 / 1.3,
            Self::Quality => 2.0 / 3.0,
            Self::Balanced => 1.0 / 1.7,
            Self::Performance => 0.5,
            Self::UltraPerformance => 1.0 / 3.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Fsr4(Option<Fsr4Preset>);

impl Fsr4 {
    pub const OFF: Self = Self(None);

    pub const fn with(preset: Fsr4Preset) -> Self {
        Self(Some(preset))
    }

    pub const fn preset(self) -> Option<Fsr4Preset> {
        self.0
    }
}

pengvin_core::choices!(Fsr4 {
    Fsr4::OFF => "Off",
    Fsr4::with(Fsr4Preset::NativeAA) => "Native AA",
    Fsr4::with(Fsr4Preset::UltraQuality) => "Ultra Quality",
    Fsr4::with(Fsr4Preset::Quality) => "Quality",
    Fsr4::with(Fsr4Preset::Balanced) => "Balanced",
    Fsr4::with(Fsr4Preset::Performance) => "Performance",
    Fsr4::with(Fsr4Preset::UltraPerformance) => "Ultra Performance",
});

impl serde::Serialize for Fsr4 {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Some(preset) => preset.serialize(serializer),
            None => serializer.serialize_str("off"),
        }
    }
}

impl<'de> serde::Deserialize<'de> for Fsr4 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "off" {
            return Ok(Self::OFF);
        }
        pengvin_core::config::text::<Fsr4Preset>(&text)
            .map(Self::with)
            .map_err(|e| serde::de::Error::custom(format!(
                "`{text}` is not off, native, ultra_quality, quality, balanced, performance or ultra_performance: {e}"
            )))
    }
}

/// `mov eax, 6 ; cmovne eax, ecx`: the upscaler +0x7e93f0 picks.
pub(crate) const RENDERER: Site = Site {
    at: 0x7e9421,
    what: "the upscaler the title picks",
    bytes: &[0xb8, 0x06, 0x00, 0x00, 0x00, 0x0f, 0x45, 0xc1],
};

/// `movzx eax, al ; mov [r14+90h], eax ; test al, al ; jne +0xa`: FidelityFX's quality mode, and the scaled
/// branch taken when it is not 0.
pub(crate) const FSR_MODE: Site = Site {
    at: 0x28ef69a,
    what: "FidelityFX's quality mode",
    bytes: &[0x0f, 0xb6, 0xc0, 0x41, 0x89, 0x86, 0x90, 0x00, 0x00, 0x00, 0x84, 0xc0, 0x75, 0x0a],
};

pub(crate) const FSR_NATIVE_LOAD: Site = Site {
    at: 0x28ef6a8,
    what: "FidelityFX's native scale",
    bytes: &[0xc5, 0xfa, 0x10, 0x05, 0x28, 0x78, 0x6d, 0x03, 0xeb, 0x08],
};

/// `vmovss xmm0, [+0x615d95c]` (2/3): FidelityFX's scale with any other mode.
pub(crate) const FSR_SCALED_LOAD: Site = Site {
    at: 0x28ef6b2,
    what: "FidelityFX's render scale",
    bytes: &[0xc5, 0xfa, 0x10, 0x05, 0xa2, 0xe2, 0x86, 0x03],
};

/// The upscaler's byte at +0x98 is cleared by its constructor (+0x56d9c20) and set by nothing; each of the three `cmp byte ptr [reg+98h], 1` that test it compares with 0 instead, so the masks' branch is taken.
pub(crate) const FSR_MASKS: [Site; 3] = [
    Site { at: 0x28f094e, what: "FidelityFX makes its masks", bytes: &[0x80, 0xbe, 0x98, 0x00, 0x00, 0x00, 0x01] },
    Site { at: 0x28ef77f, what: "FidelityFX fills its masks", bytes: &[0x80, 0xbf, 0x98, 0x00, 0x00, 0x00, 0x01] },
    Site { at: 0x28f003c, what: "FidelityFX passes its masks", bytes: &[0x80, 0xbf, 0x98, 0x00, 0x00, 0x00, 0x01] },
];

pub(crate) fn fsr4_mask_code() -> Vec<(&'static Site, Vec<u8>)> {
    FSR_MASKS.iter().map(|site| (site, [&site.bytes[..6], &[0x00]].concat())).collect()
}

/// Whether the title's FidelityFX auto exposure stays as the title set it (upstream behaviour): `PENGVIN_FSR_AUTO_EXPOSURE` unset or anything but `"0"`. `"0"` restores the legacy patch below, which writes 0 to the title's auto-exposure store so FidelityFX takes the title's own exposure texture instead.
pub(crate) fn fsr_auto_exposure() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("PENGVIN_FSR_AUTO_EXPOSURE").map_or(true, |v| v.trim() != "0")
    })
}

/// The constructor's store at +0x144 sets +0x146 (auto exposure) to 1; writing 0 there makes FidelityFX take the title's own exposure texture (flags 0x09 instead of 0x29). Applied only in the legacy mode above.
pub(crate) const FSR_AUTO_EXPOSURE: Site = Site {
    at: 0x56d9cdc,
    what: "FidelityFX's auto exposure",
    bytes: &[0xc7, 0x05, 0x66, 0xf2, 0x4b, 0x02, 0x00, 0x01, 0x01, 0x01],
};

pub(crate) fn fsr4_exposure_code() -> (&'static Site, Vec<u8>) {
    let mut code = FSR_AUTO_EXPOSURE.bytes.to_vec();
    code[8] = 0;
    (&FSR_AUTO_EXPOSURE, code)
}

pub(crate) fn fsr4_code(preset: Fsr4Preset) -> Vec<(&'static Site, Vec<u8>)> {
    let mut mode = vec![0xb8, preset.mode(), 0, 0, 0];
    mode.extend(&FSR_MODE.bytes[3..10]);
    mode.extend([0xeb, 0x0a]);
    let mut sites = vec![(&RENDERER, vec![0xb8, 0x07, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90]), (&FSR_MODE, mode)];
    if preset != Fsr4Preset::Quality {
        let literal = FSR_NATIVE_LOAD.at + 4;
        let mut native = FSR_NATIVE_LOAD.bytes[..4].to_vec();
        native.extend(preset.scale().to_le_bytes());
        let mut scaled = FSR_SCALED_LOAD.bytes[..4].to_vec();
        scaled.extend(rel(literal, FSR_SCALED_LOAD.at + 8));
        sites.push((&FSR_NATIVE_LOAD, native));
        sites.push((&FSR_SCALED_LOAD, scaled));
    }
    sites
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply_fsr4(base: usize, size: usize, preset: Fsr4Preset) -> bool {
    let mut sites = fsr4_code(preset);
    sites.extend(fsr4_mask_code());
    if !fsr_auto_exposure() {
        sites.push(fsr4_exposure_code());
    }
    for (site, _) in &sites {
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            tracing::warn!(site = format_args!("{:#x}", site.at), what = site.what, ?found, "FSR 4: not applied, the title's bytes there are not the ones expected (another build?)");
            println!("fsr4: not applied: {} at title+{:#x}: {found:?}", site.what, site.at);
            return false;
        }
    }
    for (site, code) in &sites {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, code) };
        tracing::info!(site = format_args!("{:#x}", site.at), what = site.what, preset = preset.name(), ?done, "FSR 4: patched");
        if done != Patched::Done {
            return false;
        }
    }
    println!(
        "fsr4: the title's FidelityFX upscaler, {} ({:.3} of the output), {}its reactive and transparency masks",
        preset.name(),
        preset.scale(),
        if fsr_auto_exposure() {
            "with its auto exposure and "
        } else {
            "with the title's exposure and "
        },
    );
    true
}

fn rel(to: usize, next: usize) -> [u8; 4] {
    ((to as i64 - next as i64) as i32).to_le_bytes()
}

pub(crate) fn output_code(width: u32, height: u32) -> Vec<u8> {
    let at = OUTPUT.at;
    let mut c = Vec::with_capacity(OUTPUT.bytes.len());
    c.push(0xb8);
    c.extend(width.to_le_bytes());
    c.extend([0x89, 0x86, 0x04, 0x02, 0x00, 0x00]);
    c.push(0xbf);
    c.extend(height.to_le_bytes());
    c.extend([0x89, 0xbe, 0x08, 0x02, 0x00, 0x00]);
    c.extend([0x8b, 0x2d]);
    c.extend(rel(SCREEN_HEIGHT, at + c.len() + 4));
    c.extend([0x89, 0xc1, 0x89, 0xfa]);
    c.push(0xe8);
    c.extend(rel(SET_SCREEN_SIZE, at + c.len() + 4));
    let end = OUTPUT.bytes.len();
    c.extend([0x39, 0xfd, 0x74, (end - (c.len() + 4)) as u8]);
    c.extend([0xb1, 0x01, 0xe8]);
    c.extend(rel(HEIGHT_CHANGED, at + c.len() + 4));
    c.extend([0xeb, (end - (c.len() + 2)) as u8]);
    c.resize(end, 0xcc);
    c
}

pub(crate) fn output_overlay_code(width: u32, height: u32, ui_size_at: usize) -> Vec<u8> {
    let at = OUTPUT.at;
    let mut c = Vec::with_capacity(OUTPUT.bytes.len());
    c.extend([0x48, 0x8d, 0xbe, 0xe8, 0x01, 0x00, 0x00]);
    c.extend([0xc6, 0x07, 0x01]);
    c.extend([0x48, 0x8b, 0x05]);
    c.extend(rel(ui_size_at, at + c.len() + 4));
    c.extend([0x48, 0x89, 0x47, 0x04]);
    c.push(0xb9);
    c.extend(width.to_le_bytes());
    c.extend([0x89, 0x4f, 0x1c]);
    c.push(0xba);
    c.extend(height.to_le_bytes());
    c.extend([0x89, 0x57, 0x20]);
    c.extend([0x89, 0xd7]);
    c.extend([0x8b, 0x2d]);
    c.extend(rel(SCREEN_HEIGHT, at + c.len() + 4));
    c.push(0xe8);
    c.extend(rel(SET_SCREEN_SIZE, at + c.len() + 4));
    let end = OUTPUT.bytes.len();
    c.extend([0x39, 0xfd, 0x74, (end - (c.len() + 4)) as u8]);
    c.extend([0xb1, 0x01, 0xe8]);
    c.extend(rel(HEIGHT_CHANGED, at + c.len() + 4));
    assert_eq!(c.len(), end);
    c
}

pub(crate) fn own_scale_code(scale: f32) -> Vec<u8> {
    let mut c = OWN_SCALE.bytes[..6].to_vec();
    c.extend(scale.to_le_bytes());
    c
}

/// # Safety
/// The image is mapped.
pub(crate) unsafe fn matches(base: usize, size: usize, site: &Site) -> Patched {
    if site
        .at
        .checked_add(site.bytes.len())
        .is_none_or(|end| end > size)
    {
        return Patched::Failed("outside the image");
    }
    // SAFETY: inside the mapped image (checked above).
    let there =
        unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) };
    if there == site.bytes {
        Patched::Done
    } else {
        Patched::Differs
    }
}

/// # Safety
/// The image stays mapped and no thread runs its code yet.
pub(crate) unsafe fn write(base: usize, size: usize, site: &Site, code: &[u8]) -> Patched {
    use pengvin_linux::mem;
    if code.len() > site.bytes.len() {
        return Patched::Failed("replacement longer than the bytes compared");
    }
    // SAFETY: the caller's promise.
    let found = unsafe { matches(base, size, site) };
    if found != Patched::Done {
        return found;
    }
    let at = base + site.at;
    // SAFETY: inside the image (checked); made writable for this and put back; nothing runs it yet.
    if unsafe { mem::patch(at, code.len(), |bytes| bytes.copy_from_slice(code)) }.is_err() {
        return Patched::Failed("the system would not make it writable");
    }
    Patched::Done
}

/// # Safety
/// As [`apply_asked`]'s.
unsafe fn list_wide(base: usize, size: usize, w: u32, h: u32) -> Option<usize> {
    let copy = crate::near::place_near("the output modes", base + OUTPUT.at, FOUR_K_MODE.bytes)?;
    let mut mode = w.to_le_bytes().to_vec();
    mode.extend(h.to_le_bytes());
    // SAFETY: the caller's promise.
    let done = unsafe { write(base, size, &FOUR_K_MODE, &mode) };
    println!("resolution: {w}x{h} listed in place of {} at title+{:#x}: {done:?}", FOUR_K_MODE.what, FOUR_K_MODE.at);
    if done != Patched::Done {
        tracing::warn!(?done, "resolution: wide output not listed");
        return None;
    }
    tracing::info!(width = w, height = h, "resolution: wide output listed in place of the 4K mode");
    let _ = LISTED_WIDE.set((w, h));
    Some(copy.wrapping_sub(base))
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
pub unsafe fn apply_asked(base: usize, size: usize, output: Option<(u32, u32)>) {
    let mut asked: Vec<(&Site, Vec<u8>, String)> = Vec::new();
    if let Some((w, h)) = output {
        let output = format!("{w}x{h}");
        if (w, h) == FOUR_K {
            asked.push((&OUTPUT, output_code(w, h), output));
        } else {
            // SAFETY: the caller keeps the image of `size` bytes at `base` mapped, as `matches` asks.
            let mode = unsafe { matches(base, size, &FOUR_K_MODE) };
            // Every site a wide output needs is compared before any is written, so another build of the title gets none of them rather than a listed mode without its output.
            let differs = [&OUTPUT, &BACK_BUFFER_POOL, &POOL_CHECK]
                .into_iter()
                // SAFETY: as above, the caller keeps the image mapped.
                .map(|site| (site, unsafe { matches(base, size, site) }))
                .find(|(_, found)| *found != Patched::Done);
            let ui_size_at = match (mode, differs) {
                // SAFETY: `list_wide` asks what this function's caller promises: the image
                // stays mapped and no thread runs its code yet.
                (Patched::Done, None) if wide((w, h)) => unsafe { list_wide(base, size, w, h) },
                (Patched::Done, Some((site, found))) if wide((w, h)) => {
                    tracing::warn!(site = %format!("{:#x}", site.at), what = site.what, ?found, "resolution: wide output not listed");
                    println!("resolution: {output} not listed: {} at title+{:#x}: {found:?}", site.what, site.at);
                    None
                }
                (Patched::Done, _) => Some(FOUR_K_MODE.at),
                (_, _) => None,
            };
            if wide((w, h)) && ui_size_at.is_none() {
                tracing::warn!(output, ?mode, "resolution: wide output left off");
                println!("resolution: {output} left off: the title's 4K mode could not take it ({mode:?})");
            } else if let Some(ui_size_at) = ui_size_at {
                asked.push((
                    &OUTPUT,
                    output_overlay_code(w, h, ui_size_at),
                    format!("{output}, UI overlay 3840x2160"),
                ));
                asked.push((
                    &BACK_BUFFER_POOL,
                    back_buffer_pool_code(w, h),
                    format!("{} bytes", back_buffer_pool(w, h)),
                ));
            } else {
                tracing::warn!(site = %format!("{:#x}", FOUR_K_MODE.at), what = FOUR_K_MODE.what, ?mode, "resolution: UI overlay left off");
                println!(
                    "resolution: UI overlay left off, {} at title+{:#x}: {mode:?}",
                    FOUR_K_MODE.what, FOUR_K_MODE.at
                );
                asked.push((&OUTPUT, output_code(w, h), output.clone()));
            }
            if !wide((w, h)) || ui_size_at.is_some() {
                asked.push((&POOL_CHECK, pool_check_code(), output));
            }
        }
    }
    if let Some(s) = asked_render_scale() {
        asked.push((&OWN_SCALE, own_scale_code(s), format!("{s}")));
    }
    for (site, code, value) in asked {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, site, &code) };
        let offset = format!("{:#x}", site.at);
        match done {
            Patched::Done => {
                tracing::info!(site = %offset, what = site.what, value, "resolution: patched")
            }
            Patched::Differs => {
                tracing::warn!(site = %offset, what = site.what, "resolution: not patched, the title's bytes there are not the ones expected (another build?)")
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, what = site.what, why, "resolution: not patched")
            }
        }
        println!(
            "resolution: {} ({value}) at title+{offset}: {done:?}",
            site.what
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_written_only_over_its_bytes() {
        let site = Site {
            at: 0x100,
            what: "test",
            bytes: OWN_SCALE.bytes,
        };
        let mut image = vec![0u8; 0x1000];
        image[0x100..0x100 + site.bytes.len()].copy_from_slice(site.bytes);
        let place = pengvin_linux::mem::code(&image).unwrap().as_ptr();
        // SAFETY: the page is ours; nothing else uses it.
        unsafe {
            assert_eq!(
                write(place as usize, 0x1000, &site, &own_scale_code(0.5)),
                Patched::Done
            );
            assert_eq!(
                std::slice::from_raw_parts(place.add(0x106), 4),
                0.5f32.to_le_bytes()
            );
            assert_eq!(
                write(place as usize, 0x1000, &site, &own_scale_code(0.75)),
                Patched::Differs
            );
            assert_eq!(
                std::slice::from_raw_parts(place.add(0x106), 4),
                0.5f32.to_le_bytes()
            );
            let far = Site {
                at: 0xffa,
                what: "test",
                bytes: OWN_SCALE.bytes,
            };
            assert!(matches!(
                write(place as usize, 0x1000, &far, &own_scale_code(0.5)),
                Patched::Failed(_)
            ));
        }
    }
}
