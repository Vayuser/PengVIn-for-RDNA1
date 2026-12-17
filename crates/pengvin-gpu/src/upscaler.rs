//! The upscaler the title's upscaling runs on, as the performance HUD names it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

// Snapshot the three independent Vulkan presentation paths at scene boundaries.
// A title present can go through a replacement swapchain, so count its output
// only at the actual Vulkan call. A paced batch may span a sample boundary.
static RENDERED: AtomicU64 = AtomicU64::new(0);
static DIRECT: AtomicU64 = AtomicU64::new(0);
static PACED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn rendered(direct: bool) {
    if direct {
        DIRECT.fetch_add(1, Ordering::Relaxed);
    }
    RENDERED.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn paced() {
    PACED.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn generation_state() -> (crate::vk::framegen::FrameGen, u64) {
    crate::vk::dlssg::state().unwrap_or_else(crate::vk::framegen::state)
}

pub fn scene_stamp() -> String {
    let rendered = RENDERED.load(Ordering::Relaxed);
    let direct = DIRECT.load(Ordering::Relaxed);
    let paced = PACED.load(Ordering::Relaxed);
    let amd = pengvin_win32::vk_thunk::dll_presents();
    let generated = generation_state().1;
    let dispatches = crate::external::upscaler_dispatches();
    let provider = runs().map_or_else(|| "none".into(), |r| r.name.replace(' ', "_"));
    format!(" rendered={rendered} direct={direct} paced={paced} amd={amd} generated={generated} dispatches={dispatches} provider={provider}")
}


use pengvin_loader::resolution::Fsr4Preset;

/// What an upscaler context was made on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Runs {
    /// "FSR 4.1.2": the provider AMD's DLL names, behind the family.
    pub name: String,
    /// "Quality · FP8": the preset asked for and the model the provider runs, where known.
    pub note: String,
}

static RUNS: Mutex<Option<Runs>> = Mutex::new(None);

/// An upscaler context was made on AMD's DLL: `provider` is its version ("4.1.2"), `model` the network it runs
/// ("fp8", "int8", "none").
pub fn created(provider: &str, model: &str) -> Provider {
    fsr(provider, model, Fsr4Preset::asked())
}

pub fn fsr(provider: &str, model: &str, preset: Option<Fsr4Preset>) -> Provider {
    let runs = describe(provider, model, preset);
    *RUNS.lock().unwrap_or_else(|e| e.into_inner()) = Some(runs);
    match provider.split('.').next() {
        Some("3") => Provider::Fsr3,
        Some("4") => Provider::Fsr4,
        _ => Provider::Unknown,
    }
}

pub fn xess(version: &str, quality: Fsr4Preset) {
    let mut runs = describe("", "none", Some(quality));
    runs.name = format!("XeSS {version}");
    *RUNS.lock().unwrap_or_else(|e| e.into_inner()) = Some(runs);
    dispatched(Provider::Xess);
}

pub fn destroyed() {
    dispatched(Provider::Unknown);
    *RUNS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Provider {
    Unknown,
    Fsr3,
    Fsr4,
    Dlss,
    Xess,
}

static ACTIVE: AtomicU64 = AtomicU64::new(0);

pub fn dispatched(provider: Provider) {
    let tag = provider as u64;
    let _ = ACTIVE.try_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
        (old & 0xff != tag).then(|| (old & !0xff).wrapping_add(256) | tag)
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Dispatch(u64);

pub fn dispatch() -> Dispatch {
    Dispatch(ACTIVE.load(Ordering::Relaxed))
}

impl Dispatch {
    pub fn provider(self) -> Provider {
        match self.0 as u8 {
            n if n == Provider::Fsr3 as u8 => Provider::Fsr3,
            n if n == Provider::Fsr4 as u8 => Provider::Fsr4,
            n if n == Provider::Dlss as u8 => Provider::Dlss,
            n if n == Provider::Xess as u8 => Provider::Xess,
            _ => Provider::Unknown,
        }
    }
}

pub(crate) fn runs() -> Option<Runs> {
    match dispatch().provider() {
        Provider::Dlss => Some(Runs { name: "DLSS".into(), note: "Preset M".into() }),
        _ => RUNS.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }
}

/// The frame generation AMD's DLL runs, as the HUD names it: "FSR 4.0.1" and "ML" for the
/// machine-learned generation FSR 4 brings, "FSR 3.1.5" and "Optical flow" before it.
pub(crate) fn frame_generation() -> Option<Runs> {
    if let Some((mode, shown)) = crate::vk::dlssg::current() {
        let name = if mode == crate::vk::dlssg::Mode::Xefg { "XeFG".into() } else { format!("DLSS {mode:?}") };
        return Some(Runs { name, note: format!("{shown}×") });
    }
    crate::vk::framegen::provider().map(|provider| describe_frame_generation(&provider))
}

fn describe_frame_generation(provider: &str) -> Runs {
    let version = provider.split_whitespace().next().unwrap_or_default();
    let major = version.split('.').next().and_then(|major| major.parse::<u32>().ok());
    let Some(major) = major else {
        let name = if provider.is_empty() { "FSR" } else { provider };
        return Runs { name: name.to_owned(), note: String::new() };
    };
    let note = if major >= 4 { "ML" } else { "Optical flow" };
    Runs { name: format!("FSR {version}"), note: note.to_owned() }
}

fn describe(provider: &str, model: &str, preset: Option<Fsr4Preset>) -> Runs {
    let provider = provider.split_whitespace().next().unwrap_or_default();
    let name = if provider.is_empty() {
        "FSR".to_owned()
    } else {
        format!("FSR {provider}")
    };
    let preset = preset.map(|preset| match preset {
        Fsr4Preset::NativeAA => "Native AA",
        Fsr4Preset::UltraQuality => "Ultra Quality",
        Fsr4Preset::Quality => "Quality",
        Fsr4Preset::Balanced => "Balanced",
        Fsr4Preset::Performance => "Performance",
        Fsr4Preset::UltraPerformance => "Ultra Perf.",
    });
    let model = matches!(model, "fp8" | "int8").then(|| model.to_ascii_uppercase());
    let note = [preset.map(str::to_owned), model]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    Runs { name, note }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upscaler_is_named_from_its_creation_until_the_last_context_goes() {
        created("4.1.2", "fp8");
        assert_eq!(runs().map(|runs| runs.name), Some("FSR 4.1.2".to_owned()));
        destroyed();
        assert_eq!(runs(), None);
    }

    #[test]
    fn frame_generation_is_named_with_its_method() {
        let cases = [
            ("4.0.1", "FSR 4.0.1", "ML"),
            ("4.0.2 ml", "FSR 4.0.2", "ML"),
            ("3.1.5", "FSR 3.1.5", "Optical flow"),
            ("Frame interpolation", "Frame interpolation", ""),
            ("", "FSR", ""),
        ];
        for (provider, name, method) in cases {
            let runs = describe_frame_generation(provider);
            assert_eq!((runs.name.as_str(), runs.note.as_str()), (name, method), "{provider}");
        }
    }

    #[test]
    fn the_name_and_note_leave_out_what_is_not_known() {
        let cases = [
            (
                "4.1.2",
                "fp8",
                Some(Fsr4Preset::Quality),
                "FSR 4.1.2",
                "Quality \u{b7} FP8",
            ),
            (
                "4.1.1 int8",
                "int8",
                Some(Fsr4Preset::UltraPerformance),
                "FSR 4.1.1",
                "Ultra Perf. \u{b7} INT8",
            ),
            (
                "3.1.4",
                "none",
                Some(Fsr4Preset::NativeAA),
                "FSR 3.1.4",
                "Native AA",
            ),
            ("", "fp8", None, "FSR", "FP8"),
        ];
        for (provider, model, preset, name, note) in cases {
            let runs = describe(provider, model, preset);
            assert_eq!(
                (runs.name.as_str(), runs.note.as_str()),
                (name, note),
                "{provider} {model} {preset:?}"
            );
        }
    }
}
