use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pengvin_core::bench_stats::{
    FrameSample, Hitch, Segment, SegmentStats, SegmentWindow, Summary, segment_stats,
};
use pengvin_loader::script_hook::BenchmarkOrigin;
pub use pengvin_loader::script_hook::BenchmarkResultsAction as ResultsAction;

use super::font::{Font, atlas_for_rows};
use super::paint::{Align, Canvas, Colour};
use super::theme::{
    ACCENT, DISABLED, LINE, MUTED, OK, ON_ACCENT, PAGE, RAISED, TEXT, WARN, WELL,
};

fn results_actions(origin: BenchmarkOrigin) -> &'static [ResultsAction] {
    const ACTIONS: [ResultsAction; 3] = [
        ResultsAction::BackToGame,
        ResultsAction::RunAgain,
        ResultsAction::ExitTitle,
    ];
    if origin.allows_exit() {
        &ACTIONS
    } else {
        &ACTIONS[..2]
    }
}

fn action_label(action: ResultsAction) -> &'static str {
    match action {
        ResultsAction::BackToGame => "Back to game",
        ResultsAction::RunAgain => "Run again",
        ResultsAction::ExitTitle => "Exit title",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultsVerdict {
    Pending,
    Yes,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultsExportState {
    Saving,
    Saved,
    Failed,
    Unconfirmed,
}

#[derive(Debug)]
pub struct ResultsExport {
    pub state: ResultsExportState,
    pub path: Option<PathBuf>,
    pub verdict: ResultsVerdict,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultsHandle(u64);

#[derive(PartialEq, Eq)]
pub(crate) struct ExportStatus {
    state: ResultsExportState,
    file_name: Option<String>,
    verdict: ResultsVerdict,
    reasons: Vec<String>,
}

fn export_file_name(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    let (_, name) = path.rsplit_once(['/', '\\']).unwrap_or(("", path));
    (!matches!(name, "" | "." | "..")).then(|| name.to_owned())
}

impl From<ResultsExport> for ExportStatus {
    fn from(export: ResultsExport) -> Self {
        Self {
            state: export.state,
            file_name: (export.state == ResultsExportState::Saved)
                .then(|| export.path.as_deref().and_then(export_file_name))
                .flatten(),
            verdict: export.verdict,
            reasons: export.reasons,
        }
    }
}

#[derive(Debug, Default)]
pub struct SystemInfo {
    pub cpu: Option<String>,
    pub gpu: Option<String>,
    pub driver: Option<String>,
    pub kernel: Option<String>,
}

#[derive(Debug, Default)]
pub struct ResultsSettings {
    pub render_extent: Option<[u32; 2]>,
    pub output_extent: Option<[u32; 2]>,
    pub upscaler: Option<String>,
    pub frame_generation: Option<bool>,
    pub cache: Option<String>,
    pub shader_object_cache: Option<String>,
}

/// Frozen report data with sanitized session and run metadata.
#[derive(Debug)]
pub struct Results {
    pub origin: BenchmarkOrigin,
    pub samples: Vec<FrameSample>,
    pub windows: Vec<SegmentWindow>,
    /// An eligible previous run with comparable settings.
    pub previous: Option<Summary>,
    pub verdict: ResultsVerdict,
    pub reasons: Vec<String>,
    pub system: SystemInfo,
    pub settings: ResultsSettings,
    pub timestamp: Option<String>,
    pub file_name: Option<String>,
}

pub(crate) struct Report {
    pub(super) data: Results,
    measured: Option<SegmentStats>,
    detail: Option<Detail>,
}

impl Report {
    pub(super) fn new(data: Results) -> Self {
        let measured = segment_stats(&data.samples, Segment::Measured);
        let detail = measured
            .as_ref()
            .map(|stats| Detail::new(&data.samples, stats));
        Self {
            data,
            measured,
            detail,
        }
    }
}

/// Figures derived from the same measured intervals as the summary, with no new measurement.
#[derive(Debug)]
struct Detail {
    p95_frame_ms: Option<f64>,
    cpu_avg_ms: Option<f64>,
    cpu_p95_ms: Option<f64>,
    gpu_avg_ms: Option<f64>,
    gpu_p95_ms: Option<f64>,
    worst_hitch_ms: Option<f64>,
    segment_fps: [Option<f64>; 3],
    histogram: Histogram,
}

#[derive(Debug)]
struct Histogram {
    floor_ms: f64,
    cutoff_ms: f64,
    split_ms: Option<f64>,
    counts: [u64; Self::BINS],
    underflow: u64,
    overflow: u64,
}

impl Histogram {
    const BINS: usize = 15;
    const MAIN_BINS: usize = 12;

    fn new(frame_ns: &[u64]) -> Self {
        let cutoff_rank = frame_ns.len() - frame_ns.len() / 1000;
        let cutoff = frame_ns[cutoff_rank - 1];
        // The axis opens at the same lower band bound the graphs use, so a repeat present below it
        // lands in the underflow rather than stretching every bin.
        let floor = band_ns(frame_ns, 0.05).unwrap_or(cutoff);
        let floor = (floor / 1_000_000 * 1_000_000).min(cutoff.saturating_sub(1_000_000));
        let span = cutoff - floor;
        let p99 = frame_ns[frame_ns.len() - frame_ns.len() / 100 - 1];
        let split = (p99 > floor && u128::from(p99 - floor) * 4 < u128::from(span) * 3).then_some(p99);
        let mut counts = [0; Self::BINS];
        let (below, rest) = frame_ns.split_at(frame_ns.partition_point(|&ns| ns < floor));
        let (regular, overflow) = rest.split_at(rest.partition_point(|&ns| ns <= cutoff));
        for &ns in regular {
            let bin = match split {
                Some(split) if ns < split => Self::bin(ns - floor, split - floor, Self::MAIN_BINS),
                Some(split) => {
                    Self::MAIN_BINS
                        + Self::bin(ns - split, cutoff - split, Self::BINS - Self::MAIN_BINS)
                }
                None => Self::bin(ns - floor, span, Self::BINS),
            };
            counts[bin.min(Self::BINS - 1)] += 1;
        }
        Self {
            floor_ms: floor as f64 * 1e-6,
            cutoff_ms: cutoff as f64 * 1e-6,
            split_ms: split.map(|ns| ns as f64 * 1e-6),
            counts,
            underflow: below.len() as u64,
            overflow: overflow.len() as u64,
        }
    }

    fn bin(offset: u64, span: u64, count: usize) -> usize {
        (u128::from(offset) * count as u128 / u128::from(span)) as usize
    }

    fn position(&self, ms: f64) -> f64 {
        let share = Self::MAIN_BINS as f64 / Self::BINS as f64;
        match self.split_ms {
            Some(split) if ms < split => share * (ms - self.floor_ms) / (split - self.floor_ms),
            Some(split) => share + (1.0 - share) * (ms - split) / (self.cutoff_ms - split),
            None => (ms - self.floor_ms) / (self.cutoff_ms - self.floor_ms),
        }
    }

    fn total(&self) -> u64 {
        self.counts.iter().sum::<u64>() + self.underflow + self.overflow
    }
}

impl Detail {
    fn new(samples: &[FrameSample], measured: &SegmentStats) -> Self {
        let measured_frames = || {
            samples
                .iter()
                .filter(|frame| frame.segment == Segment::Measured)
        };
        let frame_ns = sorted_ns(measured_frames().map(|frame| frame.frame_ns));
        let cpu_ns = sorted_ns(measured_frames().filter_map(|frame| frame.cpu_busy_ns));
        let gpu_ns = sorted_ns(measured_frames().filter_map(|frame| frame.gpu_busy_ns));
        Self {
            p95_frame_ms: percentile_ms(&frame_ns, 0.95),
            cpu_avg_ms: mean_ms(&cpu_ns),
            cpu_p95_ms: percentile_ms(&cpu_ns, 0.95),
            gpu_avg_ms: mean_ms(&gpu_ns),
            gpu_p95_ms: percentile_ms(&gpu_ns, 0.95),
            worst_hitch_ms: measured
                .hitches
                .iter()
                .map(|hitch| hitch.frame_ns as f64 * 1e-6)
                .reduce(f64::max),
            segment_fps: [
                segment_fps(samples, Segment::Warmup),
                segment_fps(samples, Segment::Measured),
                segment_fps(samples, Segment::Cooldown),
            ],
            histogram: Histogram::new(&frame_ns),
        }
    }
}

fn sorted_ns(values: impl IntoIterator<Item = u64>) -> Vec<u64> {
    let mut values: Vec<_> = values.into_iter().filter(|&ns| ns > 0).collect();
    values.sort_unstable();
    values
}

/// Percentile rank that keeps the extreme ends out of a band: `floor(share * (len - 1))` of the
/// ascending values. Only a window of one or two values has no interior to fall back on.
fn band_rank(len: usize, share: f64) -> usize {
    (share * len.saturating_sub(1) as f64).floor() as usize
}

fn band_ns(sorted: &[u64], share: f64) -> Option<u64> {
    sorted.get(band_rank(sorted.len(), share)).copied()
}

/// Nearest-rank percentile, the definition the core summary uses for p99 and p99.9.
fn percentile_ms(sorted: &[u64], share: f64) -> Option<f64> {
    if sorted.len() < 20 {
        return None;
    }
    let rank = ((sorted.len() as f64 * share).ceil() as usize).max(1);
    sorted.get(rank - 1).map(|&ns| ns as f64 * 1e-6)
}

fn mean_ms(values: &[u64]) -> Option<f64> {
    (!values.is_empty())
        .then(|| values.iter().map(|&ns| ns as f64).sum::<f64>() / values.len() as f64 * 1e-6)
}

/// Arithmetic mean frame interval of one segment, inverted like the summary's mean FPS.
fn segment_fps(samples: &[FrameSample], segment: Segment) -> Option<f64> {
    let (count, total) = samples
        .iter()
        .filter(|frame| frame.segment == segment && frame.frame_ns > 0)
        .fold((0_u64, 0_u128), |(count, total), frame| {
            (count + 1, total + u128::from(frame.frame_ns))
        });
    (count > 0).then(|| count as f64 * 1e9 / total as f64)
}

struct Shown {
    handle: ResultsHandle,
    report: Arc<Report>,
    export: Arc<ExportStatus>,
    focus: usize,
    on_action: fn(ResultsAction),
}

impl Shown {
    fn input(&mut self, key: u8) -> Option<ResultsAction> {
        let actions = results_actions(self.report.data.origin);
        let count = actions.len();
        match key {
            0x25 | 0x26 => self.focus = (self.focus + count - 1) % count,
            0x27 | 0x28 => self.focus = (self.focus + 1) % count,
            0x0d => return Some(actions[self.focus]),
            0x08 => return Some(ResultsAction::BackToGame),
            _ => {}
        }
        None
    }
}

static VISIBLE: AtomicBool = AtomicBool::new(false);
static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

pub fn show_benchmark_results(results: Results, on_action: fn(ResultsAction)) -> ResultsHandle {
    let report = Arc::new(Report::new(results));
    let export = Arc::new(initial_export(&report.data));
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let handle = ResultsHandle(NEXT_HANDLE.fetch_add(1, Ordering::Relaxed));
    *shown = Some(Shown {
        handle,
        report,
        export,
        focus: 0,
        on_action,
    });
    VISIBLE.store(true, Ordering::Release);
    handle
}

fn initial_export(results: &Results) -> ExportStatus {
    let state = if results.file_name.is_some() && results.verdict != ResultsVerdict::Pending {
        ResultsExportState::Saved
    } else {
        ResultsExportState::Saving
    };
    ResultsExport {
        state,
        path: results.file_name.as_ref().map(PathBuf::from),
        verdict: results.verdict,
        reasons: results.reasons.clone(),
    }
    .into()
}

pub fn update_benchmark_results_export(handle: ResultsHandle, export: ResultsExport) -> bool {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(shown) = shown.as_mut().filter(|shown| shown.handle == handle) else {
        return false;
    };
    let export = ExportStatus::from(export);
    if *shown.export != export {
        shown.export = Arc::new(export);
    }
    true
}

pub fn benchmark_results_visible() -> bool {
    VISIBLE.load(Ordering::Acquire)
}

/// Consumes a key-down edge from the title menu. The screen closes before the action runs.
pub fn results_input(key: u8) -> Option<ResultsAction> {
    let (action, callback) = {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let action = shown.as_mut()?.input(key)?;
        VISIBLE.store(false, Ordering::Release);
        (action, shown.take()?.on_action)
    };
    callback(action);
    Some(action)
}

pub(super) fn snapshot() -> Option<(Arc<Report>, Arc<ExportStatus>, usize)> {
    if !benchmark_results_visible() {
        return None;
    }
    let shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let shown = shown.as_ref()?;
    Some((
        Arc::clone(&shown.report),
        Arc::clone(&shown.export),
        shown.focus,
    ))
}

pub(super) fn curtain(output: (u32, u32)) -> Canvas {
    let (width, height) = (output.0 as usize, output.1 as usize);
    let mut canvas = Canvas::new(width, height, PAGE, atlas_for_rows(output.1));
    canvas.heading(
        width as i32 / 2,
        height as i32 / 2,
        "Loading benchmark...",
        TEXT,
        Align::Center,
    );
    canvas
}

pub(super) fn paint(
    report: &Report,
    export: &ExportStatus,
    focus: usize,
    output: (u32, u32),
) -> Canvas {
    let atlas = atlas_for_rows(output.1);
    let scale = f64::from(atlas.scale_milli) / 1000.0;
    let px = |value: i32| (f64::from(value) * scale).round() as i32;
    let (width, height) = (output.0 as usize, output.1 as usize);
    let (w, h) = (width as i32, height as i32);
    let mut c = Canvas::new(width, height, PAGE, atlas);
    let left = px(32);
    let right = w - px(32);
    let footer = h - px(64);
    let body_bottom = footer - px(16);
    let data = &report.data;
    let provisional = export.state == ResultsExportState::Saving;
    let diagnostic =
        export.state != ResultsExportState::Saved || export.verdict != ResultsVerdict::Yes;

    let verdict = match export.verdict {
        ResultsVerdict::Pending => "Validating...",
        ResultsVerdict::Yes => "Valid run",
        ResultsVerdict::No => "Invalid run",
    };
    let verdict = if provisional && export.verdict != ResultsVerdict::Pending {
        format!("{verdict} (provisional)")
    } else {
        verdict.into()
    };
    let verdict_ink = if diagnostic { WARN } else { OK };

    c.rect(0, 0, w, px(3), ACCENT);
    let title_width = c.heading(left, px(48), "Benchmark results", TEXT, Align::Left);
    let badge_x = left + title_width + px(16);
    let badge_width = c.text_width(Font::Label, &verdict, 0) + px(16);
    c.rect(badge_x, px(28), badge_width, px(24), verdict_ink.alpha(32));
    c.text(
        badge_x + px(8),
        px(44),
        Font::Label,
        &verdict,
        verdict_ink,
        Align::Left,
        0,
    );

    let status = match export.state {
        ResultsExportState::Saving => "Saving...",
        ResultsExportState::Saved => "Saved",
        ResultsExportState::Failed => "Save failed",
        ResultsExportState::Unconfirmed => "Save not confirmed",
    };
    let status = match &export.file_name {
        Some(file) => format!("{status}   {file}"),
        None => status.into(),
    };
    let status_width = right - badge_x - badge_width - px(16);
    if let Some(timestamp) = &data.timestamp {
        let timestamp = c.fit_text(Font::Label, timestamp, status_width);
        c.text(
            right,
            px(32),
            Font::Label,
            &timestamp,
            TEXT,
            Align::Right,
            0,
        );
    }
    let status = c.fit_text(Font::Label, &status, status_width);
    c.text(right, px(52), Font::Label, &status, MUTED, Align::Right, 0);
    c.rect(left, px(64), right - left, 1, LINE);

    let reason_count = export.reasons.len().min(6);
    let reason_width = (right - left) / 2;
    for (index, reason) in export.reasons.iter().take(reason_count).enumerate() {
        let text = if index == 5 && export.reasons.len() > 6 {
            format!("{} more in the report", export.reasons.len() - index)
        } else {
            c.fit_text(Font::Label, reason, reason_width - px(16))
        };
        let x = left + (index % 2) as i32 * reason_width;
        let y = px(80 + 16 * (index / 2) as i32);
        c.text(x, y, Font::Label, &text, MUTED, Align::Left, 0);
    }

    let stats_y = px(64 + 16 * reason_count.div_ceil(2) as i32);
    let body_top = stats_y + px(96);
    let graph_right = left + (right - left - px(32)) * 57 / 100;
    let detail_x = graph_right + px(32);
    let route_y = body_bottom - px(72);
    let info_y = body_bottom - px(112);
    let facts_y = info_y - px(120);

    if let (Some(stats), Some(detail)) = (&report.measured, &report.detail) {
        let summary = &stats.summary;
        let values = [
            ("AVERAGE FPS", Some(summary.mean_fps)),
            ("1% LOW FPS", summary.low_1_percent_fps),
            ("0.1% LOW FPS", summary.low_0_1_percent_fps),
            ("MIN FPS", Some(summary.min_fps())),
            ("FASTEST 1% FPS", Some(summary.fastest_1_percent_fps)),
        ];
        for (index, (label, value)) in values.into_iter().enumerate() {
            let x = left + (right - left) * index as i32 / 5;
            let number = value.map_or_else(|| "–".into(), |value| format!("{value:.1}"));
            let font = if index == 0 {
                Font::Display
            } else {
                Font::Value
            };
            let ink = if index == 0 { ACCENT } else { TEXT };
            c.text(
                x,
                stats_y + px(24),
                Font::Caps,
                label,
                MUTED,
                Align::Left,
                0,
            );
            let number_width = c.text(x, stats_y + px(64), font, &number, ink, Align::Left, 0);
            if let Some(previous) = data.previous.as_ref().filter(|_| !diagnostic) {
                let delta = match index {
                    0 => Some(summary.mean_fps - previous.mean_fps),
                    3 => Some(summary.min_fps() - previous.min_fps()),
                    4 => Some(summary.fastest_1_percent_fps - previous.fastest_1_percent_fps),
                    _ => None,
                };
                if let Some(delta) = delta {
                    c.text(
                        x + number_width + px(8),
                        stats_y + px(64),
                        Font::Label,
                        &format!("{delta:+.1} vs previous"),
                        MUTED,
                        Align::Left,
                        0,
                    );
                }
            }
        }
        let cards = [
            ("P50 FRAME TIME", Some(summary.median_frame_ms)),
            ("P95 FRAME TIME", detail.p95_frame_ms),
            ("P99 FRAME TIME", summary.p99_frame_ms),
            ("MAX FRAME TIME", Some(summary.max_frame_ms)),
        ];
        let card_width = (right - detail_x - px(24)) / 4;
        for (index, (label, value)) in cards.into_iter().enumerate() {
            let x = detail_x + index as i32 * (card_width + px(8));
            let number = value.map_or_else(|| "–".into(), |value| format!("{value:.1} ms"));
            c.rect(x, body_top, card_width, px(56), RAISED);
            c.text(
                x + px(8),
                body_top + px(20),
                Font::Label,
                label,
                MUTED,
                Align::Left,
                0,
            );
            c.text(
                x + px(8),
                body_top + px(42),
                Font::Value,
                &number,
                TEXT,
                Align::Left,
                0,
            );
        }

        draw_histogram(
            &mut c,
            &detail.histogram,
            summary,
            [detail_x, body_top + px(72), right, facts_y - px(16)],
        );
        c.text(
            detail_x,
            facts_y + px(12),
            Font::Value,
            "Hitches and run",
            TEXT,
            Align::Left,
            0,
        );
        c.text(
            detail_x,
            facts_y + px(32),
            Font::Label,
            "Hitch: frame time > max(2× median, median + 8 ms)",
            MUTED,
            Align::Left,
            0,
        );
        let facts_middle = detail_x + (right - detail_x) / 2;
        let worst = detail
            .worst_hitch_ms
            .map_or_else(|| "–".into(), |ms| format!("{ms:.1} ms"));
        let run = run_time_s(&data.windows).map_or_else(|| "–".into(), |s| format!("{s:.1} s"));
        rows(
            &mut c,
            [detail_x, detail_x + px(112), facts_middle - px(8)],
            facts_y + px(56),
            px(24),
            [
                ("Hitches", stats.hitches.len().to_string()),
                ("Worst hitch", worst),
            ],
        );
        rows(
            &mut c,
            [facts_middle, facts_middle + px(112), right],
            facts_y + px(56),
            px(24),
            [
                ("Frame intervals", summary.interval_count.to_string()),
                ("Run time", run),
            ],
        );

        draw_timelines(
            &mut c,
            data,
            detail,
            &stats.hitches,
            [left, body_top, graph_right, route_y - px(16)],
            diagnostic,
        );
    } else {
        c.text(
            left,
            stats_y + px(40),
            Font::Value,
            "No measured frame intervals",
            MUTED,
            Align::Left,
            0,
        );
    }

    let segment_fps = report
        .detail
        .as_ref()
        .map_or([None; 3], |detail| detail.segment_fps);
    draw_segments(
        &mut c,
        &data.windows,
        &segment_fps,
        [left, route_y, graph_right, px(72)],
    );

    let extent_label = |extent: [u32; 2]| format!("{} × {}", extent[0], extent[1]);
    let system = [
        ("CPU", data.system.cpu.clone()),
        ("GPU", data.system.gpu.clone()),
        ("Driver", data.system.driver.clone()),
        ("Kernel", data.system.kernel.clone()),
    ];
    let settings = [
        ("Render", data.settings.render_extent.map(extent_label)),
        ("Output", data.settings.output_extent.map(extent_label)),
        ("Upscaler", data.settings.upscaler.clone()),
        (
            "Frame gen.",
            data.settings
                .frame_generation
                .map(|enabled| if enabled { "On" } else { "Off" }.into()),
        ),
        if let Some(cache) = &data.settings.shader_object_cache {
            ("Shader objects", Some(cache.clone()))
        } else {
            ("Cache", data.settings.cache.clone())
        },
    ];
    let middle = detail_x + (right - detail_x) / 2;
    for (name, x, end, facts) in [
        ("System info", detail_x, middle - px(8), system.as_slice()),
        ("Settings", middle + px(8), right, settings.as_slice()),
    ] {
        if facts.iter().any(|(_, value)| value.is_some()) {
            c.text(x, info_y + px(12), Font::Value, name, TEXT, Align::Left, 0);
            rows(
                &mut c,
                [x, x + px(80), end],
                info_y + px(32),
                px(20),
                facts
                    .iter()
                    .filter_map(|(name, value)| Some((*name, value.clone()?))),
            );
        }
    }

    c.rect(left, footer, right - left, 1, LINE);
    for (index, &action) in results_actions(data.origin).iter().enumerate() {
        let x = left + index as i32 * px(136);
        let (surface, ink) = if index == focus {
            (ACCENT, ON_ACCENT)
        } else {
            (LINE, TEXT)
        };
        c.rect(x, footer + px(16), px(128), px(32), surface);
        c.text(
            x + px(64),
            footer + px(38),
            Font::Value,
            action_label(action),
            ink,
            Align::Center,
            0,
        );
    }
    c.text(
        right,
        footer + px(38),
        Font::Label,
        "Arrow keys to choose   Enter to confirm",
        MUTED,
        Align::Right,
        0,
    );
    c
}

fn rows<'a>(
    c: &mut Canvas,
    [x, value_x, right]: [i32; 3],
    mut y: i32,
    row: i32,
    facts: impl IntoIterator<Item = (&'a str, String)>,
) {
    for (label, value) in facts {
        c.text(x, y, Font::Label, label, MUTED, Align::Left, 0);
        let value = c.fit_text(Font::Value, &value, right - value_x);
        c.text(value_x, y, Font::Value, &value, TEXT, Align::Left, 0);
        y += row;
    }
}

#[derive(Clone, Copy)]
enum Metric {
    Fps,
    Cpu,
    Gpu,
}

impl Metric {
    fn value(self, frame: &FrameSample) -> Option<f64> {
        match self {
            Self::Fps => (frame.frame_ns != 0).then(|| 1e9 / frame.frame_ns as f64),
            Self::Cpu => frame.cpu_busy_ns.map(|ns| ns as f64 * 1e-6),
            Self::Gpu => frame.gpu_busy_ns.map(|ns| ns as f64 * 1e-6),
        }
    }
}

const SMOOTHING_MS: u64 = 500;

#[derive(Debug)]
struct PlotColumn {
    x: i32,
    /// Every value the column covers, for its p5–p95 band.
    values: Vec<f64>,
    mean: f64,
    connected: bool,
}

impl PlotColumn {
    /// The p5–p95 band of the column, falling back to min–max when it holds fewer than three values.
    fn band(&self) -> (f64, f64) {
        let values = &self.values;
        let last = values.len().saturating_sub(1);
        match values.len() {
            0 => (0.0, 0.0),
            1 => (values[0], values[0]),
            _ if values.len() < 3 => (values[0], values[last]),
            _ => (values[band_rank(values.len(), 0.05)], values[band_rank(values.len(), 0.95)]),
        }
    }
}

fn plot_columns(
    frames: &[&FrameSample],
    metric: Metric,
    at_x: impl Fn(u64) -> i32,
) -> Vec<PlotColumn> {
    let mut columns: Vec<PlotColumn> = Vec::new();
    let mut window = VecDeque::new();
    let mut sum = 0.0;
    let mut previous: Option<&FrameSample> = None;
    for &frame in frames {
        let connected = previous.is_some_and(|last| {
            last.segment == frame.segment
                && last.at_ns == frame.at_ns.saturating_sub(frame.frame_ns)
        });
        let value = metric.value(frame);
        if !connected || value.is_none() {
            window.clear();
            sum = 0.0;
        }
        let Some(value) = value else {
            previous = None;
            continue;
        };
        let cutoff = frame.at_ns.saturating_sub(SMOOTHING_MS * 1_000_000);
        while let Some(&(at, oldest)) = window.front() {
            if at >= cutoff {
                break;
            }
            window.pop_front();
            sum -= oldest;
        }
        window.push_back((frame.at_ns, value));
        sum += value;
        let x = at_x(frame.at_ns);
        let mean = sum / window.len() as f64;
        if connected && let Some(column) = columns.last_mut().filter(|column| column.x == x) {
            column.values.push(value);
            column.mean = mean;
        } else {
            columns.push(PlotColumn {
                x,
                values: vec![value],
                mean,
                connected,
            });
        }
        previous = Some(frame);
    }
    for column in &mut columns {
        column.values.sort_by(f64::total_cmp);
    }
    columns
}

#[derive(Clone, Copy)]
struct Timeline {
    start_ns: u64,
    end_ns: u64,
    left: i32,
    right: i32,
}

impl Timeline {
    fn new(windows: &[SegmentWindow], left: i32, right: i32) -> Option<Self> {
        let start_ns = windows.iter().map(|window| window.start_ns).min()?;
        let end_ns = windows.iter().map(|window| window.end_ns).max()?;
        (end_ns > start_ns && right > left + 1).then_some(Self {
            start_ns,
            end_ns,
            left,
            right,
        })
    }

    fn duration_ns(self) -> u64 {
        self.end_ns - self.start_ns
    }

    fn at_x(self, at_ns: u64) -> i32 {
        let elapsed = at_ns.saturating_sub(self.start_ns).min(self.duration_ns());
        self.left
            + (elapsed as f64 / self.duration_ns() as f64 * f64::from(self.right - self.left - 1))
                .round() as i32
    }

    fn time_ticks(self) -> impl Iterator<Item = (i32, String)> {
        let duration = self.duration_ns() as f64 * 1e-9;
        let step = nice_ceiling(duration / 6.0);
        std::iter::once((self.left, "0 s".into())).chain(
            (1..=5)
                .map(move |i| f64::from(i) * step)
                .take_while(move |seconds| *seconds <= duration)
                .map(move |seconds| {
                    (
                        self.at_x(self.start_ns + (seconds * 1e9).round() as u64),
                        format!("{} s", tick_label(seconds)),
                    )
                }),
        )
    }
}

fn nice_ceiling(value: f64) -> f64 {
    let magnitude = 10_f64.powf(value.log10().floor());
    let fraction = value / magnitude;
    [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .find(|&factor| factor >= fraction)
        .unwrap_or(10.0)
        * magnitude
}

fn plot_ticks(series: &[(&[PlotColumn], Colour)]) -> (f64, [f64; 4]) {
    let mut values: Vec<f64> = series
        .iter()
        .flat_map(|(columns, _)| columns.iter().flat_map(|column| column.values.iter().copied()))
        .collect();
    if values.is_empty() {
        return (0.0, [0.0, 1.0, 2.0, 3.0]);
    }
    values.sort_by(f64::total_cmp);
    let min = values[band_rank(values.len(), 0.05)];
    let max = values[band_rank(values.len(), 0.95)];
    let spread = (max - min).max(max * 0.05).max(0.1);
    let step = nice_ceiling(spread / 3.0);
    let mut start = (min / step).floor() * step;
    let mut lower = start;
    if start + step * 3.0 < max {
        start += step;
        lower = (min - step * 0.1).max(0.0);
    }
    (lower, std::array::from_fn(|i| start + step * i as f64))
}

fn tick_label(value: f64) -> String {
    if value >= 100_000.0 || (value > 0.0 && value < 0.01) {
        format!("{value:.1e}")
    } else {
        format!("{}", (value * 100.0).round() / 100.0)
    }
}

fn segment_colour(segment: Segment) -> Colour {
    match segment {
        Segment::Warmup => MUTED,
        Segment::Measured => ACCENT,
        Segment::Cooldown => DISABLED,
    }
}

fn draw_timelines(
    c: &mut Canvas,
    data: &Results,
    detail: &Detail,
    hitches: &[Hitch],
    [x, y, right, bottom]: [i32; 4],
    diagnostic: bool,
) {
    let scale = f64::from(c.atlas.scale_milli) / 1000.0;
    let px = |value: i32| (f64::from(value) * scale).round() as i32;
    let Some(timeline) = Timeline::new(&data.windows, x + px(48), right) else {
        return;
    };
    let plot_height = (bottom - y - px(120)) / 2;
    if plot_height < px(24) || timeline.right - timeline.left < px(120) {
        return;
    }
    let frames: Vec<_> = data
        .samples
        .iter()
        .filter(|frame| {
            data.windows
                .iter()
                .any(|window| window.segment == frame.segment && window.contains(frame.at_ns))
        })
        .collect();
    let fps = plot_columns(&frames, Metric::Fps, |at| timeline.at_x(at));
    let cpu = plot_columns(&frames, Metric::Cpu, |at| timeline.at_x(at));
    let gpu = plot_columns(&frames, Metric::Gpu, |at| timeline.at_x(at));
    let busy_y = y + px(48) + plot_height;
    let fps_top = y + px(32);
    let busy_top = busy_y + px(48);
    let note = format!("p5–p95 band · {SMOOTHING_MS} ms trailing mean");
    for (title, baseline) in [
        ("Frame rate (FPS)", y + px(12)),
        ("CPU and GPU busy (ms)", busy_y + px(12)),
    ] {
        let title = if diagnostic {
            format!("{title} (diagnostic)")
        } else {
            title.into()
        };
        c.text(x, baseline, Font::Value, &title, TEXT, Align::Left, 0);
        c.text(right, baseline, Font::Label, &note, MUTED, Align::Right, 0);
    }
    let mut legend_x = x;
    for (name, ink, avg, p95) in [
        ("CPU", TEXT, detail.cpu_avg_ms, detail.cpu_p95_ms),
        ("GPU", ACCENT, detail.gpu_avg_ms, detail.gpu_p95_ms),
    ] {
        let metric = |value: Option<f64>| value.map_or_else(|| "–".into(), |ms| format!("{ms:.1}"));
        let legend = format!("{name}  avg {} · p95 {}", metric(avg), metric(p95));
        legend_x += c.text(
            legend_x,
            busy_y + px(32),
            Font::Label,
            &legend,
            ink,
            Align::Left,
            0,
        ) + px(24);
    }
    c.text(
        right,
        busy_y + px(32),
        Font::Label,
        "Measured segment",
        MUTED,
        Align::Right,
        0,
    );

    for (top, series) in [
        (fps_top, &[(fps.as_slice(), ACCENT)][..]),
        (
            busy_top,
            &[(cpu.as_slice(), TEXT), (gpu.as_slice(), ACCENT)][..],
        ),
    ] {
        draw_plot(
            c,
            timeline,
            &data.windows,
            hitches,
            series,
            [top, top + plot_height],
        );
    }
    let last_y = busy_top + plot_height + px(16);
    for (at_x, label) in timeline.time_ticks() {
        let width = c.text_width(Font::Label, &label, 0);
        let x = at_x.clamp(timeline.left + width / 2, timeline.right - (width + 1) / 2);
        c.text(x, last_y, Font::Label, &label, MUTED, Align::Center, 0);
    }
}

fn draw_plot(
    c: &mut Canvas,
    timeline: Timeline,
    windows: &[SegmentWindow],
    hitches: &[Hitch],
    series: &[(&[PlotColumn], Colour)],
    [top, bottom]: [i32; 2],
) {
    let scale = f64::from(c.atlas.scale_milli) / 1000.0;
    let px = |value: i32| (f64::from(value) * scale).round() as i32;
    let width = timeline.right - timeline.left;
    let height = bottom - top;
    let thickness = px(2);
    let (lower, ticks) = plot_ticks(series);
    let at_y = |value: f64| {
        bottom - ((value - lower) / (ticks[3] - lower) * f64::from(height)).round() as i32
    };

    c.rect(timeline.left, top, width, height + 1, WELL);
    for window in windows {
        let start = timeline.at_x(window.start_ns);
        let end = timeline.at_x(window.end_ns);
        let alpha = if window.segment == Segment::Measured {
            6
        } else {
            23
        };
        c.rect(
            start,
            top,
            end - start,
            height + 1,
            segment_colour(window.segment).alpha(alpha),
        );
    }
    for tick in ticks {
        let y = at_y(tick).clamp(top, bottom);
        c.rect(timeline.left, y, width, 1, LINE);
        c.text(
            timeline.left - px(8),
            y + px(4),
            Font::Label,
            &tick_label(tick),
            MUTED,
            Align::Right,
            0,
        );
    }
    for (x, _) in timeline.time_ticks() {
        c.rect(x, top, 1, height, LINE);
    }
    for &(columns, colour) in series {
        for column in columns {
            let (low, high) = column.band();
            let band_top = at_y(high).clamp(top, bottom);
            let band_bottom = at_y(low).clamp(top, bottom);
            let cap = px(2).min(height + 1);
            c.rect(
                column.x,
                band_top,
                1,
                (band_bottom - band_top + 1).max(cap),
                colour.alpha(144),
            );
        }
    }
    for &(columns, colour) in series {
        let mut previous = None;
        for column in columns {
            let point = (column.x, at_y(column.mean).clamp(top, bottom - thickness + 1));
            if let Some(last) = previous.filter(|_| column.connected) {
                c.line(last, point, thickness, colour);
            } else {
                c.rect(point.0, point.1, 1, thickness, colour);
            }
            previous = Some(point);
        }
    }
    for hitch in hitches {
        c.rect(timeline.at_x(hitch.at_ns), top, px(1), px(8), WARN);
    }
}

fn draw_segments(
    c: &mut Canvas,
    windows: &[SegmentWindow],
    fps: &[Option<f64>; 3],
    [x, y, right, height]: [i32; 4],
) {
    let scale = f64::from(c.atlas.scale_milli) / 1000.0;
    let px = |value: i32| (f64::from(value) * scale).round() as i32;
    let Some(timeline) = Timeline::new(windows, x + px(48), right) else {
        return;
    };
    c.text(
        x,
        y + px(12),
        Font::Value,
        "Route segments",
        TEXT,
        Align::Left,
        0,
    );
    let bar_y = y + (height * 28 / 100).max(px(16));
    let bar_height = px(10);
    let duration_y = y + height * 70 / 100;
    let fps_y = y + height * 88 / 100;
    let mut legend = timeline.left;
    for window in windows.iter().filter(|window| window.duration_ns() > 0) {
        let (index, label) = match window.segment {
            Segment::Warmup => (0, "Warmup"),
            Segment::Measured => (1, "Measured"),
            Segment::Cooldown => (2, "Cooldown"),
        };
        let colour = segment_colour(window.segment);
        let start = timeline.at_x(window.start_ns);
        let end = timeline.at_x(window.end_ns);
        c.rect(
            start,
            bar_y,
            (end - start - px(2)).max(0),
            bar_height,
            colour,
        );
        let duration = format!("{label} {:.1} s", window.duration_ns() as f64 * 1e-9);
        let average = fps[index]
            .map(|fps| format!("{fps:.1} avg FPS"))
            .unwrap_or_else(|| "no intervals".into());
        let width = c
            .text(
                legend,
                duration_y,
                Font::Label,
                &duration,
                colour,
                Align::Left,
                0,
            )
            .max(c.text(legend, fps_y, Font::Label, &average, MUTED, Align::Left, 0));
        legend += width + px(24);
    }
}

fn draw_histogram(
    c: &mut Canvas,
    histogram: &Histogram,
    summary: &Summary,
    [x, y, right, end]: [i32; 4],
) {
    let scale = f64::from(c.atlas.scale_milli) / 1000.0;
    let px = |value: i32| (f64::from(value) * scale).round() as i32;
    c.text(
        x,
        y + px(12),
        Font::Value,
        "Frame time distribution (ms)",
        TEXT,
        Align::Left,
        0,
    );
    let total = format!("{} intervals", histogram.total());
    c.text(
        right,
        y + px(12),
        Font::Label,
        &total,
        MUTED,
        Align::Right,
        0,
    );

    let axis_left = x + px(48);
    let underflow_width = px(72);
    let left = axis_left + underflow_width + px(16);
    let top = y + px(48);
    let bottom = end - px(16);
    let overflow_width = px(72);
    let chart_right = right - overflow_width - px(16);
    if bottom <= top || chart_right <= left {
        return;
    }
    let peak = histogram
        .counts
        .iter()
        .copied()
        .max()
        .unwrap_or(1)
        .max(histogram.overflow)
        .max(histogram.underflow);
    let count_step = nice_ceiling((peak as f64 / 3.0).max(1.0));
    let bar_height = |count: u64| {
        let height = (f64::from(bottom - top) * count as f64 / (3.0 * count_step)).round() as i32;
        height.max(i32::from(count > 0) * px(2))
    };
    let at_x =
        |ms: f64| left + (histogram.position(ms) * f64::from(chart_right - left)).round() as i32;
    c.rect(axis_left, top, underflow_width, bottom - top + 1, WELL);
    c.rect(left, top, chart_right - left, bottom - top + 1, WELL);
    c.rect(
        right - overflow_width,
        top,
        overflow_width,
        bottom - top + 1,
        WELL,
    );
    for index in 0..=3 {
        let count = (f64::from(index) * count_step).round() as u64;
        let y = bottom - bar_height(count);
        let label = if count >= 100_000 {
            format!("{count:.1e}")
        } else {
            count.to_string()
        };
        c.text(
            axis_left - px(8),
            y + px(4),
            Font::Label,
            &label,
            MUTED,
            Align::Right,
            0,
        );
        c.rect(axis_left, y, underflow_width, 1, LINE);
        c.rect(left, y, chart_right - left, 1, LINE);
        c.rect(right - overflow_width, y, overflow_width, 1, LINE);
    }
    let bin_x = |index: usize| left + (chart_right - left) * index as i32 / Histogram::BINS as i32;
    for (index, &count) in histogram.counts.iter().enumerate() {
        let bar_x = bin_x(index);
        let filled = bar_height(count);
        c.rect(
            bar_x + px(1),
            bottom - filled,
            bin_x(index + 1) - bar_x - px(2),
            filled,
            ACCENT.alpha(192),
        );
    }
    let filled = bar_height(histogram.underflow);
    c.rect(
        axis_left + px(12),
        bottom - filled,
        underflow_width - px(24),
        filled,
        WARN,
    );
    let below = format!("Below p5 ({})", histogram.underflow);
    let below_half = c.text_width(Font::Label, &below, 0) / 2;
    let below_center = axis_left + underflow_width / 2;
    c.text(
        below_center,
        end,
        Font::Label,
        &below,
        WARN,
        Align::Center,
        0,
    );
    let filled = bar_height(histogram.overflow);
    c.rect(
        right - overflow_width + px(12),
        bottom - filled,
        overflow_width - px(24),
        filled,
        WARN,
    );
    let overflow = format!("Above p99.9 ({})", histogram.overflow);
    c.text(
        right,
        y + px(32),
        Font::Label,
        &overflow,
        WARN,
        Align::Right,
        0,
    );
    c.text(
        right - overflow_width / 2,
        end,
        Font::Label,
        &format!("> {:.2}", histogram.cutoff_ms),
        WARN,
        Align::Center,
        0,
    );

    let regular_end = histogram.split_ms.unwrap_or(histogram.cutoff_ms);
    let step = nice_ceiling((regular_end - histogram.floor_ms) / 4.0);
    let first = (histogram.floor_ms / step).ceil() * step;
    let mut ticks: Vec<_> = (0..=4)
        .map(|i| first + f64::from(i) * step)
        .take_while(|&tick| tick <= regular_end)
        .collect();
    if let Some(split) = histogram.split_ms {
        let step = nice_ceiling((histogram.cutoff_ms - split) * 0.6);
        let tick = ((split + histogram.cutoff_ms) / (2.0 * step)).round() * step;
        if tick > split && tick <= histogram.cutoff_ms {
            ticks.push(tick);
        }
    }
    for tick in ticks {
        let x = at_x(tick);
        let label = tick_label(tick);
        let width = c.text_width(Font::Label, &label, 0);
        // Keep the underflow's caption readable at narrow panels.
        if x + width / 2 >= below_center - below_half - px(4)
            && x - width / 2 <= below_center + below_half + px(4)
        {
            continue;
        }
        c.rect(x, bottom, 1, px(4), LINE);
        c.text(x, end, Font::Label, &label, MUTED, Align::Center, 0);
    }
    let mut legend_x = x;
    for (name, value, colour) in [
        ("p50", Some(summary.median_frame_ms), ACCENT),
        ("p99", summary.p99_frame_ms, WARN),
    ] {
        if let Some(value) = value {
            let marker_x =
                at_x(value.clamp(histogram.floor_ms, histogram.cutoff_ms)).min(chart_right - 1);
            c.rect(marker_x, top, px(1), bottom - top, colour.alpha(215));
            let legend = format!("{name} {value:.1}");
            legend_x += c.text(
                legend_x,
                y + px(32),
                Font::Label,
                &legend,
                colour,
                Align::Left,
                0,
            ) + px(16);
        }
    }
    if histogram.split_ms.is_some() {
        c.text(
            legend_x,
            y + px(32),
            Font::Label,
            "Wider bins after p99",
            MUTED,
            Align::Left,
            0,
        );
    }
}

fn run_time_s(windows: &[SegmentWindow]) -> Option<f64> {
    let (start, end) = windows.first().zip(windows.last())?;
    Some(end.end_ns.saturating_sub(start.start_ns) as f64 * 1e-9)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hud::BenchmarkLayer;
    use crate::hud::paint::png;
    use pengvin_core::bench_stats::summarize_intervals;
    use std::path::PathBuf;

    fn fixture() -> Results {
        let start = 6_000_000_000;
        let mut samples = Vec::new();
        let mut at = 0_u64;
        for index in 0..360_u64 {
            let frame_ns = 16_400_000 + (index * 7919 % 1733) * 1000;
            at += frame_ns;
            samples.push(FrameSample {
                at_ns: at,
                frame_ns,
                cpu_busy_ns: Some(5_600_000 + (index * 1177 % 2137) * 1000),
                gpu_busy_ns: Some(10_100_000 + (index * 7919 % 1733) * 1000),
                segment: Segment::Warmup,
                compiles: Some(0),
                links: Some(0),
                hold_ns: Some(0),
            });
        }
        at = start;
        // Mirrors the measured segment of a real export: a 26.6 ms median, a fast tail and four
        // late presents each followed by a ~1.3 ms repeat present.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut unit = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1_u64 << 53) as f64
        };
        let mut intervals = Vec::with_capacity(6452);
        while intervals.len() < 6452 {
            let spread = (0..4).map(|_| unit()).sum::<f64>() - 2.0;
            let tail = if unit() < 0.06 { unit().powi(2) * 26.0 } else { 0.0 };
            intervals.push((26_600_000.0 + spread * 8_700_000.0 + tail * 1e6) as u64);
        }
        for (index, late, repeat) in [
            (500, 48_779_086, 1_940_664),
            (1_800, 42_783_409, 1_661_311),
            (3_200, 54_145_708, 1_242_627),
            (5_600, 51_822_868, 1_334_619),
        ] {
            intervals[index] = late;
            intervals[index + 1] = repeat;
        }
        for (index, frame_ns) in intervals.into_iter().enumerate() {
            at += frame_ns;
            samples.push(FrameSample {
                at_ns: at,
                frame_ns,
                cpu_busy_ns: Some(frame_ns * 32 / 100 + (index as u64 * 7_919 % 2_000_000)),
                gpu_busy_ns: Some(frame_ns * 55 / 100 + (index as u64 * 1_177 % 1_500_000)),
                segment: Segment::Measured,
                compiles: Some(u64::from(frame_ns > 50_000_000)),
                links: Some(0),
                hold_ns: Some(0),
            });
        }
        let measured_end = at + 1;
        for index in 0..480_u64 {
            let frame_ns = 14_900_000 + (index * 10_007 % 1201) * 1000;
            at += frame_ns;
            samples.push(FrameSample {
                at_ns: at,
                frame_ns,
                cpu_busy_ns: Some(6_100_000 + (index * 1177 % 2137) * 1000),
                gpu_busy_ns: Some(11_300_000 + (index * 7919 % 1733) * 1000),
                segment: Segment::Cooldown,
                compiles: Some(0),
                links: Some(0),
                hold_ns: Some(0),
            });
        }
        let previous = summarize_intervals(
            samples
                .iter()
                .filter(|sample| sample.segment == Segment::Measured)
                .map(|sample| sample.frame_ns + 650_000),
        );
        Results {
            origin: BenchmarkOrigin::CommandLine,
            samples,
            windows: vec![
                SegmentWindow {
                    segment: Segment::Warmup,
                    start_ns: 0,
                    end_ns: start,
                },
                SegmentWindow {
                    segment: Segment::Measured,
                    start_ns: start,
                    end_ns: measured_end,
                },
                SegmentWindow {
                    segment: Segment::Cooldown,
                    start_ns: measured_end,
                    end_ns: measured_end + 8_000_000_000,
                },
            ],
            previous,
            verdict: ResultsVerdict::Yes,
            reasons: Vec::new(),
            system: SystemInfo {
                cpu: Some("AMD Ryzen 7 9800X3D".into()),
                gpu: Some("AMD Radeon RX 9070 XT".into()),
                driver: Some("RADV / Mesa 26.0".into()),
                kernel: Some("Linux 6.18".into()),
            },
            settings: ResultsSettings {
                render_extent: Some([1920, 1080]),
                output_extent: Some([2560, 1440]),
                upscaler: Some("FSR 4 Quality".into()),
                frame_generation: Some(false),
                cache: Some("Warm".into()),
                shader_object_cache: None,
            },
            timestamp: Some("2026-12-10 18:24 UTC".into()),
            file_name: Some("/synthetic/benchmarks/benchmark-synthetic-001.json".into()),
        }
    }

    #[test]
    fn curtain_takes_precedence_and_fills_the_output() {
        let report = Arc::new(Report::new(fixture()));
        let export = Arc::new(initial_export(&report.data));
        let pending = || Some((Arc::clone(&report), Arc::clone(&export), 0));
        let curtain = BenchmarkLayer::choose(true, pending);
        let empty = BenchmarkLayer::choose(false, || None);
        let results = BenchmarkLayer::choose(false, pending);
        assert!(matches!(curtain, BenchmarkLayer::Curtain));
        assert!(matches!(empty, BenchmarkLayer::None));
        assert!(matches!(results, BenchmarkLayer::Results(..)));
        let image = super::curtain((400, 200));
        assert_eq!((image.width, image.height), (400, 200));
        assert_eq!(image.pixels[0], [PAGE.0, PAGE.1, PAGE.2]);
        assert!(
            image.pixels.iter().any(|pixel| pixel[0] > 160),
            "the curtain includes a legible label"
        );
    }

    #[test]
    fn results_navigation_confirms_the_visible_actions_for_each_origin() {
        use BenchmarkOrigin::{CommandLine, InGame, Landing};
        use ResultsAction::{BackToGame, ExitTitle, RunAgain};

        let standard = &[BackToGame, RunAgain, ExitTitle][..];
        let landing = &[BackToGame, RunAgain][..];
        for (origin, expected) in [
            (CommandLine, standard),
            (InGame, standard),
            (Landing, landing),
        ] {
            let mut data = fixture();
            data.origin = origin;
            let mut shown = Shown {
                handle: ResultsHandle(0),
                export: Arc::new(initial_export(&data)),
                report: Arc::new(Report::new(data)),
                focus: 0,
                on_action: |_| {},
            };
            assert_eq!(results_actions(origin), expected);
            for (forward, backward) in [(0x27, 0x25), (0x28, 0x26)] {
                for &action in expected {
                    assert_eq!(shown.input(0x0d), Some(action), "{origin:?}");
                    assert_eq!(shown.input(0x08), Some(BackToGame), "{origin:?}");
                    assert_eq!(shown.input(forward), None);
                }
                assert_eq!(shown.input(0x0d), Some(BackToGame));
                for &action in expected.iter().rev() {
                    assert_eq!(shown.input(backward), None);
                    assert_eq!(shown.input(0x0d), Some(action), "{origin:?}");
                }
            }
            for key in
                (0..=u8::MAX).filter(|key| ![0x0d, 0x08, 0x25, 0x26, 0x27, 0x28].contains(key))
            {
                assert_eq!(shown.input(key), None, "{origin:?} key={key}");
            }
        }
    }

    #[test]
    fn export_update_preserves_focus_and_ignores_a_closed_or_replaced_report() {
        let handle = show_benchmark_results(fixture(), |_| {});
        results_input(0x27);
        let (report, _, _) = snapshot().unwrap();
        let export = || ResultsExport {
            state: ResultsExportState::Saved,
            path: Some("/synthetic/home/PengVIn/benchmarks/synthetic.json".into()),
            verdict: ResultsVerdict::No,
            reasons: vec!["Route incomplete".into()],
        };

        assert!(update_benchmark_results_export(handle, export()));
        let (updated, status, focus) = snapshot().unwrap();
        assert!(Arc::ptr_eq(&report, &updated));
        assert_eq!(focus, 1);
        assert_eq!(status.state, ResultsExportState::Saved);
        assert_eq!(status.file_name.as_deref(), Some("synthetic.json"));
        assert_eq!(status.verdict, ResultsVerdict::No);
        assert_eq!(status.reasons, ["Route incomplete"]);

        assert_eq!(results_input(0x08), Some(ResultsAction::BackToGame));
        assert!(!update_benchmark_results_export(handle, export()));
        show_benchmark_results(fixture(), |_| {});
        assert!(!update_benchmark_results_export(handle, export()));
        results_input(0x08);
    }

    #[test]
    fn percentile_is_nearest_rank_and_needs_twenty_intervals() {
        let intervals: Vec<u64> = (1..=100).map(|ms| ms * 1_000_000).collect();
        assert_eq!(percentile_ms(&intervals, 0.95), Some(95.0));
        assert_eq!(percentile_ms(&intervals[..19], 0.95), None);
    }

    #[test]
    fn detail_derives_percentiles_hitches_mean_fps_and_a_full_histogram() {
        let sample = |at_ns, frame_ns| FrameSample {
            at_ns,
            frame_ns,
            cpu_busy_ns: Some(10_000_000),
            gpu_busy_ns: None,
            segment: Segment::Measured,
            compiles: Some(0),
            links: Some(0),
            hold_ns: Some(0),
        };
        let mut samples: Vec<_> = (0..20)
            .map(|index| sample((index + 1) * 20_000_000, 20_000_000))
            .collect();
        samples.push(sample(21 * 20_000_000, 100_000_000));
        let mut data = fixture();
        data.samples = samples;
        let detail = Report::new(data).detail.unwrap();

        assert_eq!(detail.p95_frame_ms, Some(20.0));
        assert_eq!(detail.cpu_avg_ms, Some(10.0));
        assert_eq!(detail.cpu_p95_ms, Some(10.0));
        assert_eq!(detail.gpu_avg_ms, None);
        assert_eq!(detail.worst_hitch_ms, Some(100.0));
        assert!((detail.segment_fps[1].unwrap() - 42.0).abs() < 1e-9);
        assert_eq!(detail.segment_fps[0], None);
        assert_eq!(detail.histogram.total(), 21);
        assert_eq!(detail.histogram.counts[0], 20);
        assert_eq!(detail.histogram.counts[Histogram::BINS - 1], 1);
        assert!((detail.histogram.floor_ms - 20.0).abs() < 1e-9);
    }

    #[test]
    fn histogram_keeps_cutoff_ties_and_counts_all_overflow_intervals() {
        let mut frames = vec![16_000_000; 1979];
        frames.resize(1997, 20_000_000);
        frames.extend([40_000_000, 40_000_000, 100_000_000]);

        let histogram = Histogram::new(&frames);

        assert!((histogram.cutoff_ms - 40.0).abs() < 1e-9);
        assert_eq!(histogram.total(), 2000);
        assert_eq!(histogram.underflow, 0);
        assert_eq!(histogram.counts[0], 1979);
        assert_eq!(histogram.counts[Histogram::MAIN_BINS], 18);
        assert!((histogram.position(20.0) - 0.8).abs() < 1e-9);
        assert_eq!(histogram.counts[Histogram::BINS - 1], 2);
        assert_eq!(histogram.overflow, 1);
    }

    #[test]
    fn histogram_puts_repeat_presents_below_the_band_in_the_underflow_bin() {
        let mut frames = vec![26_000_000; 1_000];
        frames[..4].copy_from_slice(&[1_242_627, 1_334_619, 1_661_311, 1_940_664]);
        frames.sort_unstable();

        let histogram = Histogram::new(&frames);

        assert_eq!(histogram.underflow, 4);
        assert_eq!(histogram.total(), 1_000);
        assert!(histogram.floor_ms >= 24.0, "the axis opens at p5, not at 1.24 ms");
    }

    #[test]
    fn plot_resets_the_trailing_mean_across_gaps() {
        let frames = [Some(2), Some(14), Some(2), Some(2), None, Some(5)]
            .into_iter()
            .enumerate()
            .map(|(index, busy_ms)| FrameSample {
                at_ns: (index as u64 + 1) * 300_000_000,
                frame_ns: 300_000_000,
                cpu_busy_ns: busy_ms.map(|ms| ms * 1_000_000),
                gpu_busy_ns: None,
                segment: Segment::Measured,
                compiles: None,
                links: None,
                hold_ns: None,
            })
            .collect::<Vec<_>>();
        let frames: Vec<_> = frames.iter().collect();

        let columns = plot_columns(&frames, Metric::Cpu, |at| ((at - 1) / 600_000_000) as i32);

        assert_eq!(columns.len(), 3);
        assert!((columns[0].mean - 8.0).abs() < 1e-9);
        assert!((columns[1].mean - 2.0).abs() < 1e-9);
        assert!(columns[1].connected);
        assert!(!columns[2].connected);
        assert!((columns[2].mean - 5.0).abs() < 1e-9);
    }

    #[test]
    fn plot_band_keeps_a_single_spike_out_of_a_column() {
        let frames = (0..30)
            .map(|index| FrameSample {
                at_ns: (index as u64 + 1) * 1_000_000,
                frame_ns: 1_000_000,
                cpu_busy_ns: Some(if index == 15 { 14_000_000 } else { 3_000_000 + index as u64 * 100_000 }),
                gpu_busy_ns: None,
                segment: Segment::Measured,
                compiles: None,
                links: None,
                hold_ns: None,
            })
            .collect::<Vec<_>>();
        let frames: Vec<_> = frames.iter().collect();

        let columns = plot_columns(&frames, Metric::Cpu, |_| 0);

        assert_eq!(columns.len(), 1);
        let (low, high) = columns[0].band();
        assert!(high < 10.0, "the spike leaked into the band: {low}..{high}");
        assert!(high > low);
    }

    #[test]
    fn result_layout_matches_goldens_at_four_resolutions() {
        let report = Report::new(fixture());
        let pending = |origin| {
            let mut data = fixture();
            data.origin = origin;
            data.verdict = ResultsVerdict::Pending;
            data.file_name = None;
            Report::new(data)
        };
        let landing = pending(BenchmarkOrigin::Landing);
        let pending = pending(BenchmarkOrigin::InGame);
        let failed = ExportStatus::from(ResultsExport {
            state: ResultsExportState::Failed,
            path: None,
            verdict: ResultsVerdict::No,
            reasons: Vec::new(),
        });
        let saved = initial_export(&report.data);
        let saving = initial_export(&pending.data);
        let goldens =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/benchmark-results");
        let regenerate = std::env::var_os("BENCHMARK_RESULTS_PICTURES").map(PathBuf::from);
        for (width, height, shown, export, suffix) in [
            (1280, 720, &pending, &saving, ""),
            (1920, 1080, &report, &saved, ""),
            (2560, 1440, &report, &failed, ""),
            (3840, 2160, &report, &saved, ""),
            (1280, 720, &landing, &saving, "-landing"),
        ] {
            let image = paint(shown, export, 0, (width, height));
            assert_eq!(
                (image.width, image.height),
                (width as usize, height as usize)
            );
            assert_eq!(
                image.pixels[image.width * 20],
                [PAGE.0, PAGE.1, PAGE.2]
            );
            let bytes = png(&image);
            let name = format!("results-{width}x{height}{suffix}.png");
            if let Some(directory) = &regenerate {
                std::fs::write(directory.join(name), bytes).unwrap();
            } else {
                let expected = std::fs::read(goldens.join(&name)).unwrap();
                assert!(bytes == expected, "golden differs for {name}");
            }
        }
    }
}
