#![allow(
    dead_code,
    reason = "The benchmark implementation uses these evidence types after the contract lands."
)]

pub(crate) mod cli;
pub(crate) mod export;
pub(crate) mod provenance;

use pengvin_core::bench_stats::ShaderObjectCache;
pub(crate) mod stats;
pub(crate) mod validity;

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 4;

#[derive(Debug)]
pub enum Error {
    NotImplemented,
    Io(std::io::Error),
    Json(serde_json::Error),
    InvalidEvidence(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotImplemented => f.write_str("benchmark implementation is pending"),
            Self::Io(error) => error.fmt(f),
            Self::Json(error) => error.fmt(f),
            Self::InvalidEvidence(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RouteHash(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PresentId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MonotonicNs(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Clock {
    Monotonic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Segment {
    Warmup,
    Measured,
    Cooldown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentOutcome {
    Accepted,
    Rejected,
    NoSurface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlushOutcome {
    Complete,
    Incomplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Completed,
    Interrupted,
    TitleFailed,
    DeviceLost,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub at_ns: MonotonicNs,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EventKind {
    SegmentStarted {
        segment: Segment,
    },
    SegmentEnded {
        segment: Segment,
    },
    Present {
        present_id: PresentId,
        outcome: PresentOutcome,
        work: Option<PresentWork>,
        #[serde(default)]
        timing: PresentTiming,
    },
    Resources {
        ram_bytes: Option<u64>,
        vram_bytes: Option<u64>,
    },
    HudRun {
        levels: Vec<HudLevel>,
        sampler: Option<Vec<HudSamplerSpan>>,
    },
    FocusRun {
        losses: Vec<FocusLoss>,
    },
    CameraRetaken,
    RouteAborted,
    RunEnded {
        outcome: RunOutcome,
    },
    Flush {
        outcome: FlushOutcome,
        lost_events: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusLoss {
    pub start_ns: MonotonicNs,
    pub end_ns: MonotonicNs,
}

impl FocusLoss {
    pub(crate) fn clip(self, (start, end): stats::Window) -> Option<Self> {
        let start_ns = self.start_ns.max(start);
        let end_ns = self.end_ns.min(end);
        (start_ns < end_ns).then_some(Self { start_ns, end_ns })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentWork {
    pub draws: u64,
    pub urgent_compiles: u64,
    pub urgent_links: u64,
    pub hold_ns: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresentTiming {
    pub cpu_busy_ns: Option<u64>,
    pub gpu_busy_ns: Option<u64>,
    pub gpu_span_ns: Option<u64>,
    pub gfx_busy_ns: Option<u64>,
    pub gpu_status: GpuTimingStatus,
    pub title_queries_lost: u64,
    pub composition_gpu_span_ns: Option<u64>,
    pub composition_query_lost: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hud_cpu_present_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hud_gpu_compose_ns: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HudLevel {
    pub at_ns: u64,
    pub level: pengvin_core::hud::Level,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HudSamplerSpan {
    pub start_ns: u64,
    pub end_ns: u64,
}

pub(crate) fn measured_hud_levels(
    changes: &[(u64, pengvin_core::hud::Level)],
    start: u64,
    end: u64,
) -> Vec<HudLevel> {
    let Some((_, level)) = changes.iter().rev().find(|(at, _)| *at <= start) else {
        return Vec::new();
    };
    let mut levels = vec![HudLevel { at_ns: start, level: *level }];
    levels.extend(changes.iter().filter(|(at, _)| (start < *at) && (*at < end))
        .map(|&(at_ns, level)| HudLevel { at_ns, level }));
    levels
}

impl Evidence {
    fn hud_run(&self) -> Option<(&[HudLevel], Option<&[HudSamplerSpan]>)> {
        let mut runs = self.events.iter().filter_map(|event| match &event.kind {
            EventKind::HudRun { levels, sampler } => Some((levels.as_slice(), sampler.as_deref())),
            _ => None,
        });
        let run = runs.next()?;
        runs.next().is_none().then_some(run)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuTimingStatus {
    Measured,
    #[default]
    IncompleteWindow,
    MissingQuery,
    NoCommonDomain,
}

impl From<pengvin_gpu::frame::PresentSample> for Event {
    fn from(sample: pengvin_gpu::frame::PresentSample) -> Self {
        use pengvin_gpu::frame::{GpuTimingStatus as RuntimeStatus, PresentOutcome as GpuOutcome};

        let outcome = match sample.outcome {
            GpuOutcome::Accepted => PresentOutcome::Accepted,
            GpuOutcome::Rejected => PresentOutcome::Rejected,
            GpuOutcome::NoSurface => PresentOutcome::NoSurface,
        };
        Self {
            seq: sample.seq,
            at_ns: MonotonicNs(sample.at_ns),
            kind: EventKind::Present {
                present_id: PresentId(sample.present_id),
                outcome,
                work: Some(PresentWork {
                    draws: sample.draws,
                    urgent_compiles: sample.urgent_compiles,
                    urgent_links: sample.urgent_links,
                    hold_ns: sample.hold_ns,
                }),
                timing: PresentTiming {
                    cpu_busy_ns: sample.timing.cpu_busy_ns,
                    gpu_busy_ns: sample.timing.gpu_busy_ns,
                    gpu_span_ns: sample.timing.gpu_span_ns,
                    gfx_busy_ns: sample.timing.gfx_busy_ns,
                    gpu_status: match sample.timing.gpu_status {
                        RuntimeStatus::Measured => GpuTimingStatus::Measured,
                        RuntimeStatus::IncompleteWindow => GpuTimingStatus::IncompleteWindow,
                        RuntimeStatus::MissingQuery => GpuTimingStatus::MissingQuery,
                        RuntimeStatus::NoCommonDomain => GpuTimingStatus::NoCommonDomain,
                    },
                    title_queries_lost: sample.timing.title_queries_lost,
                    composition_gpu_span_ns: sample.timing.composition_gpu_span_ns,
                    composition_query_lost: sample.timing.composition_query_lost,
                    hud_cpu_present_ns: sample.timing.hud_cpu_present_ns,
                    hud_gpu_compose_ns: sample.timing.hud_gpu_compose_ns,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Gtt {
    Measured { percent: f64 },
    NotApplicable,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RunChecks {
    pub instruments_off: Option<bool>,
    pub card_faults: Option<u64>,
    pub peak_psi_some_avg10: Option<f64>,
    pub peak_vram_percent: Option<f64>,
    pub peak_gtt: Option<Gtt>,
    /// Whether the PengVIn page changed a shared display key between boot and this run's start.
    #[serde(default)]
    pub display_changed: Option<bool>,
}

impl RunChecks {
    fn observed(self) -> Self {
        let valid = |value: &f64| value.is_finite() && *value >= 0.0;
        Self {
            peak_psi_some_avg10: self.peak_psi_some_avg10.filter(valid),
            peak_vram_percent: self.peak_vram_percent.filter(valid),
            peak_gtt: self.peak_gtt.filter(|value| match value {
                Gtt::Measured { percent } => valid(percent),
                Gtt::NotApplicable => true,
            }),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Interrupted,
    TitleFailed,
    DeviceLost,
    RouteMismatch,
    RouteAborted,
    CameraRetaken,
    PresentRejected,
    SettingsMismatch,
    Uncertified,
    RouteUnqualified,
    InstrumentsOn,
    CardFault,
    UrgentCompile,
    MemoryPressure,
    VramNearLimit,
    GttNearLimit,
    HudChanged,
    DisplayChanged,
    FocusLost,
    MissingRunEnd,
    MissingSamples,
    MissingProvenance,
    InvalidSegments,
    InvalidPresentSequence,
    EventLoss,
    IncompleteFlush,
    MissingLaunchSnapshot,
    MissingInstruments,
    MissingDisplayCheck,
    MissingCardFaults,
    MissingUrgentCompiles,
    MissingMemoryPressure,
    MissingVram,
    MissingGtt,
    MissingHudTiming,
    ExportFailed,
}

impl Reason {
    pub fn missing_evidence(self) -> bool {
        matches!(
            self,
            Self::MissingRunEnd
                | Self::MissingSamples
                | Self::MissingProvenance
                | Self::InvalidSegments
                | Self::InvalidPresentSequence
                | Self::EventLoss
                | Self::IncompleteFlush
                | Self::MissingLaunchSnapshot
                | Self::MissingInstruments
                | Self::MissingDisplayCheck
                | Self::MissingCardFaults
                | Self::MissingUrgentCompiles
                | Self::MissingMemoryPressure
                | Self::MissingVram
                | Self::MissingGtt
                | Self::MissingHudTiming
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Interrupted => "Run interrupted",
            Self::TitleFailed => "The title stopped unexpectedly",
            Self::DeviceLost => "GPU device lost",
            Self::RouteMismatch => "Unexpected benchmark route",
            Self::RouteAborted => "Route interrupted",
            Self::CameraRetaken => "Camera control interrupted",
            Self::PresentRejected => "Frame presentation failed",
            Self::SettingsMismatch => "Benchmark settings mismatch",
            Self::Uncertified => "Route not certified",
            Self::RouteUnqualified => "Custom route",
            Self::InstrumentsOn => "Diagnostics enabled",
            Self::CardFault => "GPU fault detected",
            Self::UrgentCompile => "Shader compilation during measurement",
            Self::MemoryPressure => "High memory pressure",
            Self::VramNearLimit => "VRAM usage near capacity",
            Self::GttNearLimit => "GTT usage near capacity",
            Self::HudChanged => "Performance HUD changed",
            Self::DisplayChanged => "Display settings changed since launch",
            Self::FocusLost => "Window lost focus",
            Self::MissingRunEnd => "Run completion not recorded",
            Self::MissingSamples => "Missing frame samples",
            Self::MissingProvenance => "Incomplete run information",
            Self::InvalidSegments => "Incomplete benchmark segments",
            Self::InvalidPresentSequence => "Inconsistent frame sequence",
            Self::EventLoss => "Missing benchmark events",
            Self::IncompleteFlush => "Incomplete event recording",
            Self::MissingLaunchSnapshot => "Launch settings unavailable",
            Self::MissingInstruments => "Profiling status unknown",
            Self::MissingDisplayCheck => "Display settings unavailable",
            Self::MissingCardFaults => "GPU fault data unavailable",
            Self::MissingUrgentCompiles => "Shader compilation data unavailable",
            Self::MissingMemoryPressure => "Memory pressure data unavailable",
            Self::MissingVram => "VRAM usage unavailable",
            Self::MissingGtt => "GTT usage unavailable",
            Self::MissingHudTiming => "HUD timing unavailable",
            Self::ExportFailed => "Report not saved",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Verdict {
    Yes,
    #[serde(alias = "not_shown")]
    No {
        reasons: Vec<Reason>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheState {
    Cold,
    Warm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub pengvin_revision: Option<String>,
    pub pengvin_dirty: Option<bool>,
    pub title_build_id: Option<String>,
    pub cpu: Option<String>,
    pub gpu: Option<String>,
    pub driver: Option<String>,
    pub kernel_release: Option<String>,
    pub cache: Option<CacheState>,
    pub shader_object_cache: Option<ShaderObjectCache>,
    pub render_extent_px: Option<[u32; 2]>,
    pub output_extent_px: Option<[u32; 2]>,
    pub upscaler: Option<String>,
    pub frame_generation: Option<bool>,
}

impl Provenance {
    pub(crate) fn record_shader_object_cache(&mut self, cache: Option<ShaderObjectCache>) {
        self.cache = cache.as_ref().map(shader_object_cache_state);
        self.shader_object_cache = cache;
    }

    /// Replaces the requested display values with the ones the title reported applying.
    pub(crate) fn record_display(
        &mut self,
        output: [u32; 2],
        render: [u32; 2],
        upscaler: String,
        frame_generation: bool,
    ) {
        self.output_extent_px = Some(output);
        self.render_extent_px = Some(render);
        self.upscaler = (!upscaler.is_empty()).then_some(upscaler);
        self.frame_generation = Some(frame_generation);
    }
}

fn shader_object_cache_state(cache: &ShaderObjectCache) -> CacheState {
    if cache.listed == 0 { CacheState::Cold } else { CacheState::Warm }
}

pub(crate) fn shader_object_cache_label(cache: &ShaderObjectCache) -> String {
    let state = match shader_object_cache_state(cache) {
        CacheState::Cold => "Cold",
        CacheState::Warm => "Warm",
    };
    format!("{state} ({} listed)", cache.listed)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub run_id: RunId,
    pub route_hash: Option<RouteHash>,
    pub clock: Clock,
    pub provenance: Provenance,
    pub launch_snapshot: Option<provenance::LaunchSnapshot>,
    pub checks: RunChecks,
    pub requirements: Requirements,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirements {
    pub route_hash: RouteHash,
    pub qualification: RouteQualification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RouteQualification {
    OfflineCertified { offline_report_digest: String },
    Uncertified,
    Manual,
    Passed { geometry_hash: String },
    Failed { geometry_hash: Option<String> },
    NotShown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Statistics {
    pub interval_count: u64,
    pub mean_fps: f64,
    pub low_1_percent_fps: Option<f64>,
    pub low_0_1_percent_fps: Option<f64>,
    pub median_frame_ms: f64,
    pub p99_frame_ms: Option<f64>,
    pub p999_frame_ms: Option<f64>,
    pub max_frame_ms: f64,
    pub sampled_peak_ram_bytes: Option<u64>,
    pub sampled_peak_vram_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub schema_version: u32,
    pub evidence: Evidence,
    pub verdict: Verdict,
    pub statistics: Option<Statistics>,
}
