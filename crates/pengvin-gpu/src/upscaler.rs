//! The upscaler the title's upscaling runs on, as the performance HUD names it.

use std::sync::Mutex;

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
pub fn created(provider: &str, model: &str) {
    let runs = describe(provider, model, Fsr4Preset::asked());
    *RUNS.lock().unwrap_or_else(|e| e.into_inner()) = Some(runs);
}

/// The last upscaler context on AMD's DLL was destroyed: the title upscales on nothing of AMD's until the next.
pub fn destroyed() {
    *RUNS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub(crate) fn runs() -> Option<Runs> {
    RUNS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The frame generation AMD's DLL runs, as the HUD names it: "FSR 4.0.1" and "ML" for the
/// machine-learned generation FSR 4 brings, "FSR 3.1.5" and "Optical flow" before it.
pub(crate) fn frame_generation() -> Option<Runs> {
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
