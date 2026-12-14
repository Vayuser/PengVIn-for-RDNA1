
use std::sync::OnceLock;

pub const REFERENCE_WHITE_NITS: f32 = 203.0;
pub const MIN_LUMINANCE_NITS: f32 = 0.01;
const FULL_FRAME_NITS: f32 = 250.0;
const PQ_MAX_NITS: f32 = 10000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrSettings {
    pub peak: f32,
    pub paper_white: f32,
    pub ui_white: f32,
}

impl Default for HdrSettings {
    fn default() -> Self {
        Self {
            peak: 1000.0,
            paper_white: REFERENCE_WHITE_NITS,
            ui_white: REFERENCE_WHITE_NITS,
        }
    }
}

pengvin_core::bounded!(
    pub struct PeakNits(f32) = 1000.0,
    nits if (100.0..=PQ_MAX_NITS).contains(&nits),
    "nits from 100 to 10000"
);

pengvin_core::bounded!(
    pub struct WhiteNits(f32) = REFERENCE_WHITE_NITS,
    nits if (80.0..=1000.0).contains(&nits),
    "nits from 80 to 1000"
);

static SETTINGS: OnceLock<HdrSettings> = OnceLock::new();

pub fn settings() -> &'static HdrSettings {
    SETTINGS.get_or_init(|| {
        let hdr = &crate::settings::settings().hdr;
        let peak = hdr.peak.get();
        let paper_white = not_above_peak("display.hdr_paper_white", hdr.paper_white.get(), peak);
        let ui_white = not_above_peak(
            "display.hdr_ui_white",
            hdr.ui_white.map_or(paper_white, WhiteNits::get),
            peak,
        );
        HdrSettings {
            peak,
            paper_white,
            ui_white,
        }
    })
}

impl HdrSettings {
    pub(crate) fn scene_scale(self) -> f32 {
        self.paper_white / REFERENCE_WHITE_NITS
    }

    fn title_nits(self, output_nits: f32) -> f32 {
        (output_nits * REFERENCE_WHITE_NITS / self.paper_white).min(PQ_MAX_NITS)
    }

    pub fn title_peak(self) -> f32 {
        self.title_nits(self.peak)
    }

    pub fn title_full_frame(self) -> f32 {
        self.title_nits(FULL_FRAME_NITS.min(self.peak))
    }

    pub(crate) fn content_light_levels(self) -> (f32, f32) {
        let scale = self.scene_scale();
        let scene_peak = (self.title_peak() * scale).min(self.peak);
        let full_frame = (self.title_full_frame() * scale).min(scene_peak);
        (scene_peak.max(self.ui_white), full_frame)
    }
}

fn not_above_peak(name: &'static str, value: f32, peak: f32) -> f32 {
    if value > peak {
        tracing::warn!(
            setting = name,
            value,
            peak,
            "HDR luminance limited to display peak"
        );
        peak
    } else {
        value
    }
}
