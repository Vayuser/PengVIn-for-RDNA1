//! Where everything of the HUD goes. Lengths are in HUD units (a pixel at 1080 rows).

use pengvin_core::hud::Level;

use super::font::{Atlas, Font};
use super::model::Times;
use super::paint::{Align, Canvas, Colour};
use super::theme::{ACCENT, DISABLED, LINE, MUTED, OK, PAGE, TEXT, WARN, WELL};
use crate::d3d12x::{
    accounts::{Cpu, CpuThread},
    usage::SLICES,
};
use crate::vk::framegen::FrameGen;

/// Memory reported by the host's allocator.
const PARTS: [(&str, Colour); 3] = [
    ("Images", ACCENT),
    ("Title", OK),
    ("Host", MUTED),
];
/// The process's resident set: `/proc/self/status` VmRSS, its anon, file-backed and shared pages.
const RAM_LABEL: &str = "Process RSS";

/// What the host measured, read a few times a second. Zero or empty is not known and is left out.
#[derive(Clone, Default)]
pub(crate) struct Stats {
    pub output: (u32, u32),
    /// What the title presents, where it is not the output's size.
    pub title: (u32, u32),
    pub hdr: bool,
    pub card_busy_percent: Option<u32>,
    pub card_power_w: Option<f32>,
    pub card_mhz: Option<u32>,
    pub vram_used: u64,
    pub vram_total: u64,
    /// Allocator origins in the order of [`PARTS`].
    pub vram_parts: [u64; 3],
    pub evicted: u64,
    /// VmRSS: the resident anon, file-backed and shared pages of this process.
    pub ram_used: u64,
    pub adapter: String,
    pub allocated: Option<(u64, [u64; SLICES])>,
    pub cpu: Option<Cpu>,
    pub upscaler_configured: &'static str,
    pub upscaler: Option<Upscaler>,
    pub upscaler_active: Option<bool>,
    pub framegen: Option<(FrameGen, u64)>,
    pub framegen_configured: bool,
    pub framegen_active: Option<bool>,
    /// The frame generation AMD's DLL runs: "FSR 4.0.1" and its method, "ML".
    pub frame_generation: Option<(String, String)>,
}

/// The upscaler the title's upscaling runs on, and the sizes of its last upscaling (zero before the first).
#[derive(Clone, Default)]
pub(crate) struct Upscaler {
    /// "FSR 4.1.2".
    pub name: String,
    /// "Quality · FP8".
    pub note: String,
    pub render: (u32, u32),
    pub output: (u32, u32),
}

pub(crate) struct Graph {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bar: i32,
    /// Guide lines: row, label.
    guides: Vec<(i32, String)>,
    right: i32,
}

impl Graph {
    pub(crate) fn columns(&self) -> usize {
        (self.w / self.bar) as usize
    }

    /// Drawn over a copy of the static panel every frame.
    pub(crate) fn draw(&self, canvas: &mut Canvas, columns: &[u64], times: &Times, scale: f32) {
        canvas.fill(self.x, self.y, self.w, self.h, WELL);
        let full_ns = f64::from(times.ceiling_ms.max(1.0)) * 1e6;
        let median_ns = f64::from(times.p50_ms) * 1e6;
        let cap = ((1.5 * scale).round() as i32).max(1);
        for (i, &ns) in columns.iter().enumerate() {
            if ns == 0 {
                continue;
            }
            let h = ((ns as f64 / full_ns * f64::from(self.h)).round() as i32).clamp(1, self.h);
            // Frames carry the accent; a late frame the warning, the worst of them full white.
            let c = if median_ns > 0.0 && ns as f64 > median_ns * 2.5 {
                TEXT
            } else if median_ns > 0.0 && ns as f64 > median_ns * 1.5 {
                WARN
            } else {
                ACCENT
            };
            let x = self.x + i as i32 * self.bar;
            canvas.rect(x, self.y + self.h - h, self.bar, h, c.alpha(64));
            canvas.rect(x, self.y + self.h - h, self.bar, cap.min(h), c);
        }
        let hair = (scale.round() as i32).max(1);
        for (row, label) in &self.guides {
            canvas.rect(self.x, *row, self.w + (4.0 * scale) as i32, hair, LINE);
            canvas.text(self.right, row + (4.0 * scale) as i32, Font::Caps, label, DISABLED, Align::Right, 0);
        }
    }
}

pub(crate) struct Layout {
    pub canvas: Canvas,
    pub graph: Option<Graph>,
    /// Right edge and baseline of the frame number.
    pub frame_at: Option<(i32, i32)>,
    pub scale: f32,
    pub tracking_64: i32,
    /// How much of each canvas pixel is drawn, for a level with no panel behind it; `None` draws all of it.
    pub alpha: Option<Vec<u8>>,
}

/// The `Mini` level's dark edge around its figures.
const EDGE: Colour = Colour(0, 0, 0, 255);

/// The `Mini` level: the frame rate, the frames shown with frame generation in brackets, and the
/// frame time, on one line in a small type with no panel. The canvas is the edge's colour with the
/// figures drawn over it; `alpha` keeps the figures and a dark edge around them and leaves the rest of
/// the picture as it is, so the line reads over bright and dark scenes.
fn mini(atlas: &'static Atlas, times: &Times) -> Layout {
    let scale = atlas.scale_milli as f32 / 1000.0;
    let px = |units: f32| (units * scale).round() as i32;
    let edge = px(2.0).max(1);
    let font = Font::Value;
    let mut parts = vec![(format!("{:.0}", times.fps), TEXT)];
    if let Some(shown) = times.shown_fps {
        parts.extend([(" (".to_owned(), MUTED), (format!("{shown:.0}"), ACCENT), (")".to_owned(), MUTED)]);
    }
    parts.extend([(format!("  {}", short(times.frame_ms)), TEXT), (" ms".to_owned(), MUTED)]);

    let probe = Canvas::new(1, 1, EDGE, atlas);
    let line: String = parts.iter().map(|(text, _)| text.as_str()).collect();
    // Room for the widest figures, so the line keeps its size as they change.
    let widest = (0..10)
        .map(|d| {
            let d = char::from(b'0' + d);
            let mut room = format!("{d}{d}{d}");
            if times.shown_fps.is_some() {
                room.push_str(&format!(" ({d}{d}{d})"));
            }
            room.push_str(&format!("  {d}{d}.{d} ms"));
            probe.text_width(font, &room, 0)
        })
        .max()
        .unwrap_or(0);
    let glyphs = || "0123456789().ms".chars().chain(line.chars()).map(|ch| atlas.glyph(font, ch));
    let ascent = glyphs().map(|g| -i32::from(g.top)).max().unwrap_or(0);
    let descent = glyphs().map(|g| i32::from(g.top) + i32::from(g.h)).max().unwrap_or(0);
    let width = widest.max(probe.text_width(font, &line, 0)) + 2 * edge;
    let height = ascent + descent + 2 * edge;
    let baseline = edge + ascent;

    let mut c = Canvas::new(width as usize, height as usize, EDGE, atlas);
    // The figures' coverage alone, white on black, for the edge.
    let mut ink = Canvas::new(width as usize, height as usize, EDGE, atlas);
    let mut x = edge;
    for (text, colour) in &parts {
        c.text(x, baseline, font, text, *colour, Align::Left, 0);
        x += ink.text(x, baseline, font, text, Colour(255, 255, 255, 255), Align::Left, 0);
    }
    let alpha = outline(&ink, edge);
    Layout { canvas: c, graph: None, frame_at: None, scale, tracking_64: 0, alpha: Some(alpha) }
}

/// Each pixel's alpha: the most coverage within `radius` of it, doubled, so the figures keep a dark edge
/// and the thin strokes of a small type, which never cover a whole pixel, are not see-through.
fn outline(ink: &Canvas, radius: i32) -> Vec<u8> {
    let (w, h) = (ink.width as i32, ink.height as i32);
    let reach = radius * radius + radius;
    let mut alpha = vec![0u8; ink.pixels.len()];
    for y in 0..h {
        for x in 0..w {
            let mut most = 0;
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    let (sx, sy) = (x + dx, y + dy);
                    if dx * dx + dy * dy <= reach && (0..w).contains(&sx) && (0..h).contains(&sy) {
                        most = most.max(ink.pixels[(sy * w + sx) as usize][0]);
                    }
                }
            }
            alpha[(y * w + x) as usize] = most.saturating_mul(2);
        }
    }
    alpha
}

/// 9.7, 25.5, 174.
fn short(v: f32) -> String {
    if v >= 99.95 { format!("{v:.0}") } else { format!("{v:.1}") }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// The name a thread was given and its role, or its role and tid when the title named it nothing.
fn thread_row(thread: &CpuThread) -> String {
    if thread.name.is_empty() {
        format!("{} {}", thread.class, thread.tid)
    } else {
        format!("{} [{}]", thread.name, thread.class)
    }
}

/// The left edge of a row's bar: after the label column, and after a longer name.
fn bar_start(c: &Canvas, ix: i32, label_w: i32, gap: i32, name: &str) -> i32 {
    (ix + label_w).max(ix + c.text_width(Font::Label, name, 0) + gap)
}

/// The panel for `level` (never `Off`), its static part drawn.
pub(crate) fn lay_out(level: Level, atlas: &'static Atlas, times: &Times, stats: &Stats) -> Layout {
    if level == Level::Mini {
        return mini(atlas, times);
    }
    let scale = atlas.scale_milli as f32 / 1000.0;
    let px = |units: f32| (units * scale).round() as i32;
    let (pad, hair) = (px(16.0), px(1.0).max(1));
    let panel_w = px(match level {
        Level::Fps => 336.0,
        Level::Ultra => 430.0,
        _ => 372.0,
    });
    // Drawn into a tall canvas, cut to the height the sections took.
    let mut c = Canvas::panel(panel_w as usize, px(1000.0) as usize, PAGE, atlas);
    let (ix, iw) = (pad, panel_w - 2 * pad);
    let right = ix + iw;
    let tracking = (11.0 * 0.09 * 64.0 * scale).round() as i32;
    let (row, label_w) = (px(21.0), px(92.0));
    let mut y = pad;

    // The frame rate, the frame time beside it, and the 1% and 0.1% lows under that, on one line.
    let head = y + px(34.0);
    let fps_w = c.text(ix - px(1.0), head, Font::Display, &format!("{:.0}", times.fps), TEXT, Align::Left, 0);
    // With frame generation, the frames shown a second sit over "FPS": the title's rate (shown).
    if let Some(shown) = times.shown_fps {
        let mut x = ix + fps_w + px(8.0);
        x += c.text(x, head - px(18.0), Font::Label, "(", DISABLED, Align::Left, 0);
        x += c.text(x, head - px(18.0), Font::Label, &format!("{shown:.0}"), ACCENT, Align::Left, 0);
        c.text(x, head - px(18.0), Font::Label, ")", DISABLED, Align::Left, 0);
    }
    c.text(ix + fps_w + px(8.0), head, Font::Caps, "FPS", DISABLED, Align::Left, tracking);
    let ms_w = c.text(right, head - px(18.0), Font::Label, " ms", DISABLED, Align::Right, 0);
    c.text(right - ms_w, head - px(18.0), Font::Figure, &short(times.frame_ms), TEXT, Align::Right, 0);
    // Each low gets the room of the widest figure `short` gives below 1000, so the names and the
    // divider stay put as the figures change.
    let slot = (0..10)
        .flat_map(|d| [format!("{d}{d}.{d}"), format!("{d}{d}{d}")])
        .map(|s| c.text_width(Font::Value, &s, 0))
        .max()
        .unwrap_or(0);
    let mut x = right - c.text(right, head, Font::Label, " FPS", DISABLED, Align::Right, 0);
    for (i, (name, fps)) in [("0.1%", times.low_01_fps), ("1%", times.low_fps)].into_iter().enumerate() {
        if i > 0 {
            x -= px(8.0) + c.text(x - px(8.0), head, Font::Label, "|", DISABLED, Align::Right, 0) + px(8.0);
        }
        c.text(x, head, Font::Value, &short(fps), TEXT, Align::Right, 0);
        x -= slot + px(6.0);
        x -= c.text(x, head, Font::Caps, name, DISABLED, Align::Right, tracking);
    }
    y = head + px(14.0);

    let section = |c: &mut Canvas, y: &mut i32, title: &str| {
        *y += px(22.0);
        c.text(ix, *y, Font::Caps, title, DISABLED, Align::Left, tracking);
        *y += px(7.0);
        c.rect(ix, *y, iw, hair, LINE);
        *y += px(6.0);
    };
    // A name and its amount, the unit quieter, at the right edge.
    let amount = |c: &mut Canvas, y: &mut i32, name: &str, value: &str, unit: &str, colour: Colour| {
        let base = *y + px(15.0);
        c.text(ix, base, Font::Label, name, MUTED, Align::Left, 0);
        let unit_w = c.text(right, base, Font::Label, unit, DISABLED, Align::Right, 0);
        c.text(right - unit_w, base, Font::Value, value, colour, Align::Right, 0);
        *y += row;
    };
    let bar_x = |c: &Canvas, name: &str| bar_start(c, ix, label_w, px(8.0), name);
    let bar = |c: &mut Canvas, y: i32, name: &str, room: f32, parts: &[(f64, Colour)]| {
        let bx = bar_x(c, name);
        let bw = right - px(room) - bx;
        c.rect(bx, y + px(8.0), bw, px(6.0), LINE);
        let at = |fraction: f64| (f64::from(bw) * fraction.clamp(0.0, 1.0)).round() as i32;
        let mut upto = 0.0;
        for &(fraction, colour) in parts {
            c.rect(bx + at(upto), y + px(8.0), at(upto + fraction) - at(upto), px(6.0), colour);
            upto += fraction;
        }
    };

    let mut graph = None;
    let mut frame_at = None;
    if level >= Level::Frame {
        let bar_w = ((1.5 * scale).round() as i32).max(2);
        let (gx, gy, gh) = (ix, y, px(64.0));
        let gw = (iw - px(30.0)) / bar_w * bar_w;
        let full = if times.ceiling_ms > 0.0 { times.ceiling_ms } else { 33.33 };
        // Up to three lines of the scale, from the top: 144, 60, 30 and 15 frames a second first.
        let guides = [1000.0, 500.0, 200.0, 100.0, 66.67, 33.33, 16.67, 6.94f32]
            .into_iter()
            .filter(|&g| g <= full * 1.001 && g > full * 0.2)
            .take(3)
            .map(|g| (gy.max(gy + gh - (gh as f32 * g / full).round() as i32), short(g)))
            .collect();
        graph = Some(Graph { x: gx, y: gy, w: gw, h: gh, bar: bar_w, guides, right });
        y += gh + px(6.0);
        let percentiles = [("P50", times.p50_ms), ("P95", times.p95_ms), ("P99", times.p99_ms), ("MAX", times.max_ms)];
        for (i, (name, ms)) in percentiles.into_iter().enumerate() {
            let cx = ix + i as i32 * iw / 4;
            let name_w = c.text(cx, y + px(13.0), Font::Caps, name, DISABLED, Align::Left, tracking);
            c.text(cx + name_w + px(6.0), y + px(13.0), Font::Value, &short(ms), TEXT, Align::Left, 0);
        }
        y += px(21.0);

        if let Some(busy) = stats.card_busy_percent {
            section(&mut c, &mut y, "CARD");
            bar(
                &mut c,
                y,
                "Busy",
                62.0,
                &[(f64::from(busy) / 100.0, if busy >= 90 { WARN } else { ACCENT })],
            );
            amount(&mut c, &mut y, "Busy", &busy.to_string(), " %", TEXT);
            if let Some(power) = stats.card_power_w {
                amount(&mut c, &mut y, "Power", &format!("{power:.0}"), " W", TEXT);
            }
            if let Some(mhz) = stats.card_mhz {
                amount(&mut c, &mut y, "Shader clock", &mhz.to_string(), " MHz", TEXT);
            }
        }
    }

    if level >= Level::Full {
        if stats.output.0 > 0 {
            section(&mut c, &mut y, "DISPLAY");
            let size = |(w, h): (u32, u32)| format!("{w} \u{d7} {h}");
            let mut line = |c: &mut Canvas, name: &str, value: &str, note: &str| {
                let base = y + px(15.0);
                c.text(ix, base, Font::Label, name, MUTED, Align::Left, 0);
                c.text(ix + label_w, base, Font::Value, value, TEXT, Align::Left, 0);
                c.text(right, base, Font::Label, note, DISABLED, Align::Right, 0);
                y += row;
            };
            line(&mut c, "Output", &size(stats.output), if stats.hdr { "HDR" } else { "SDR" });
            if stats.title.0 > 0 {
                line(&mut c, "Title", &size(stats.title), "");
            }
            if let Some(upscaler) = &stats.upscaler {
                line(&mut c, "Upscaler", &upscaler.name, &upscaler.note);
                if upscaler.render.0 > 0 && upscaler.output.1 > 0 {
                    let percent = format!("{:.0}%", f64::from(upscaler.render.1) * 100.0 / f64::from(upscaler.output.1));
                    line(&mut c, "Render", &size(upscaler.render), &percent);
                }
            }
            if let Some((name, method)) = &stats.frame_generation {
                line(&mut c, "Frame gen", name, method);
            }
        }
        if stats.vram_used > 0 || stats.ram_used > 0 || level == Level::Ultra {
            section(&mut c, &mut y, "MEMORY");
            if level == Level::Ultra {
                let resident = if stats.vram_total > 0 {
                    format!("{:.2} / {:.1} GiB", gib(stats.vram_used), gib(stats.vram_total))
                } else {
                    "-".into()
                };
                amount(&mut c, &mut y, "VRAM resident", &resident, "", TEXT);
            } else if stats.vram_used > 0 && stats.vram_total > 0 {
                let total = stats.vram_total as f64;
                bar(&mut c, y, "VRAM resident", 122.0, &[(stats.vram_used as f64 / total, ACCENT)]);
                let value = format!("{:.2} / {:.1}", gib(stats.vram_used), gib(stats.vram_total));
                amount(&mut c, &mut y, "VRAM resident", &value, " GiB", TEXT);
                c.text(ix, y + px(13.0), Font::Label, "Tracked allocations", DISABLED, Align::Left, 0);
                y += px(18.0);
                let (cell, chip, key_row) = ((iw - px(24.0)) / 2, px(8.0), px(19.0));
                for (i, ((name, colour), bytes)) in PARTS.into_iter().zip(stats.vram_parts).enumerate() {
                    let (cx, base) = (ix + (i as i32 % 2) * (cell + px(24.0)), y + (i as i32 / 2) * key_row + px(13.0));
                    c.rect(cx, base - chip, chip, chip, colour);
                    c.text(cx + chip + px(8.0), base, Font::Label, name, MUTED, Align::Left, 0);
                    c.text(cx + cell, base, Font::Value, &format!("{:.2}", gib(bytes)), TEXT, Align::Right, 0);
                }
                y += 2 * key_row + px(4.0);
            }
            if stats.evicted >= 16 << 20 {
                let mib = format!("{:.0}", stats.evicted as f64 / f64::from(1u32 << 20));
                amount(&mut c, &mut y, "Evicted", &mib, " MB", WARN);
            }
            if stats.ram_used > 0 {
                amount(&mut c, &mut y, RAM_LABEL, &format!("{:.1}", gib(stats.ram_used)), " GiB", TEXT);
            }
        }
    }

    if level == Level::Ultra {
        section(&mut c, &mut y, "UPSCALING");
        amount(&mut c, &mut y, "Upscaler preset", stats.upscaler_configured, "", TEXT);
        let active = match (stats.upscaler_active, &stats.upscaler) {
            (Some(true), Some(run)) => run.note.clone(),
            (Some(false), _) => "Idle".into(),
            _ => "-".into(),
        };
        amount(&mut c, &mut y, "Upscaler active", &active, "", TEXT);
        let dimensions = match (stats.upscaler_active, &stats.upscaler) {
            (Some(true), Some(run)) if run.render.0 > 0 && run.output.1 > 0 => {
                let ((w, h), (ow, oh)) = (run.render, run.output);
                format!("{w}×{h} to {ow}×{oh}")
            }
            _ => "-".into(),
        };
        amount(&mut c, &mut y, "Render to output", &dimensions, "", TEXT);
        let provider = c.fit_text(Font::Value, stats.upscaler.as_ref().map_or("-", |run| run.name.as_str()), iw / 2);
        amount(&mut c, &mut y, "Upscaler provider", &provider, "", TEXT);
        amount(&mut c, &mut y, "Frame gen configured", if stats.framegen_configured { "On" } else { "Off" }, "", TEXT);
        let generation = match (stats.framegen, stats.framegen_active) {
            (Some((FrameGen::Off, _)), _) => "Off",
            (Some((FrameGen::Wanted, _)), _) => "Unavailable",
            (Some((FrameGen::Paused, _)), _) => "Paused",
            (Some((FrameGen::Served, _)), Some(true)) => "Generating",
            (Some((FrameGen::Served, _)), Some(false)) => "Idle",
            _ => "-",
        };
        amount(&mut c, &mut y, "Frame gen active", generation, "", TEXT);
        let generated = stats.framegen.map(|(_, frames)| frames.to_string()).unwrap_or_else(|| "-".into());
        amount(&mut c, &mut y, "Generated frames", &generated, "", TEXT);

        section(&mut c, &mut y, "VRAM ALLOCATED");
        if let Some((total, slices)) = stats.allocated {
            if stats.vram_total > 0 {
                let colours = [WARN, ACCENT, PARTS[1].1, PARTS[2].1, DISABLED];
                let parts = std::array::from_fn::<_, SLICES, _>(|index| {
                    (slices[index] as f64 / stats.vram_total as f64, colours[index])
                });
                bar(&mut c, y, "", 122.0, &parts);
            }
            amount(&mut c, &mut y, "Device heap", &format!("{:.2}", gib(total)), " GiB", TEXT);
            let labels = ["Acceleration structures", "Textures", "Render targets", "Buffers", "Other"];
            for (name, bytes) in labels.into_iter().zip(slices) {
                amount(&mut c, &mut y, name, &format!("{:.2}", gib(bytes)), " GiB", TEXT);
            }
        } else {
            amount(&mut c, &mut y, "Device heap and split", "-", "", TEXT);
        }

        section(&mut c, &mut y, "CPU");
        if let Some(cpu) = &stats.cpu {
            let window = format!(" % / {:.1} s", cpu.window_ns as f64 / 1e9);
            amount(&mut c, &mut y, "Process", &short(cpu.process_percent), &window, TEXT);
            for thread in &cpu.threads {
                let name = c.fit_text(Font::Label, &thread_row(thread), iw - px(72.0));
                amount(&mut c, &mut y, &name, &short(thread.percent), " %", TEXT);
            }
        } else {
            amount(&mut c, &mut y, "Process and threads", "-", "", TEXT);
        }
    }

    if level >= Level::Frame {
        // The card the figures are from, beside the frame number.
        let room = iw - c.text_width(Font::Caps, "FRAME 000000", tracking) - px(16.0);
        let id = stats.adapter.to_uppercase();
        c.rect(ix, y + px(2.0), iw, hair, LINE);
        if c.text_width(Font::Caps, &id, tracking) <= room {
            c.text(ix, y + px(20.0), Font::Caps, &id, DISABLED, Align::Left, tracking);
        }
        frame_at = Some((right, y + px(20.0)));
        y += px(22.0);
    }

    let height = (y + pad - px(4.0)).min(c.height as i32);
    c.cut(height as usize);
    for (x, yy, w, h) in [
        (0, 0, panel_w, hair),
        (0, height - hair, panel_w, hair),
        (0, hair, hair, height - 2 * hair),
        (panel_w - hair, hair, hair, height - 2 * hair),
    ] {
        c.rect(x, yy, w, h, LINE);
    }
    Layout { canvas: c, graph, frame_at, scale, tracking_64: tracking, alpha: None }
}

/// "FRAME 021650": six figures, more when the run is that long.
pub(crate) fn frame_number(canvas: &mut Canvas, at: (i32, i32), tracking_64: i32, frame: u64) {
    canvas.text(at.0, at.1, Font::Caps, &format!("FRAME {frame:06}"), DISABLED, Align::Right, tracking_64);
}

/// Chooses one overlay for the whole present, including its backdrop.
pub(crate) enum BenchmarkLayer {
    None,
    Curtain,
    Landing(std::sync::Arc<pengvin_loader::script_hook::BenchmarkAvailability>),
    PreparationError(std::sync::Arc<str>),
    Results(
        std::sync::Arc<super::results::Report>,
        std::sync::Arc<super::results::ExportStatus>,
        usize,
    ),
}

pub(super) fn landing_hint(
    output: (u32, u32),
    availability: &pengvin_loader::script_hook::BenchmarkAvailability,
) -> Canvas {
    use pengvin_loader::script_hook::BenchmarkAvailability;

    let reason = match availability {
        BenchmarkAvailability::Available => None,
        BenchmarkAvailability::Unavailable(reason) => Some(reason.as_str()),
    };
    benchmark_hint(output, "F6  Run benchmark", reason)
}

pub(super) fn benchmark_hint(output: (u32, u32), heading: &str, reason: Option<&str>) -> Canvas {
    let atlas = super::font::atlas_for_rows(output.1);
    let px = |value: u32| (value * atlas.scale_milli / 1000) as i32;
    let width = output.0.min(px(if reason.is_none() { 224 } else { 720 }) as u32);
    let height = output.1.min(px(if reason.is_none() { 44 } else { 68 }) as u32);
    let mut canvas = Canvas::new(width as usize, height as usize, PAGE, atlas);
    let title = canvas.fit_text(Font::Value, heading, width as i32 - px(24));
    canvas.text(px(12), px(29), Font::Value, &title, if reason.is_none() { TEXT } else { MUTED }, Align::Left, 0);
    if let Some(reason) = reason {
        let reason = canvas.fit_text(Font::Label, reason, width as i32 - px(24));
        canvas.text(px(12), px(53), Font::Label, &reason, MUTED, Align::Left, 0);
    }
    canvas
}

impl BenchmarkLayer {
    pub(super) fn choose(
        curtain: bool,
        results: impl FnOnce() -> Option<(
            std::sync::Arc<super::results::Report>,
            std::sync::Arc<super::results::ExportStatus>,
            usize,
        )>,
    ) -> Self {
        if curtain {
            Self::Curtain
        } else if let Some((report, export, focus)) = results() {
            Self::Results(report, export, focus)
        } else {
            Self::None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::hud::font::atlas_for_rows;

    fn full_stats() -> Stats {
        Stats {
            output: (3840, 2160),
            title: (2560, 1440),
            card_busy_percent: Some(97),
            card_power_w: Some(220.0),
            card_mhz: Some(2790),
            vram_used: 9 << 30,
            vram_total: 12 << 30,
            vram_parts: [3 << 30, 2 << 30, 1 << 30],
            ram_used: 13 << 30,
            adapter: "AMD Radeon RX 9070 GRE".into(),
            allocated: Some((8 << 30, [1 << 30, 3 << 30, 1 << 30, 1 << 30, 2 << 30])),
            cpu: Some(Cpu {
                process_percent: 241.0,
                window_ns: 1_000_000_000,
                threads: vec![
                    CpuThread { tid: 101, name: "Frame submit".into(), class: "title", percent: 85.0 },
                    CpuThread { tid: 202, name: "present (clock)".into(), class: "present", percent: 51.0 },
                    CpuThread { tid: 303, name: String::new(), class: "title", percent: 42.0 },
                ],
            }),
            upscaler_configured: "quality",
            upscaler: Some(Upscaler {
                name: "FSR 4.1.2".into(),
                note: "Quality \u{b7} FP8".into(),
                render: (2560, 1440),
                output: (3840, 2160),
            }),
            upscaler_active: Some(true),
            framegen: Some((FrameGen::Served, 52)),
            framegen_configured: true,
            framegen_active: Some(true),
            frame_generation: Some(("FSR 4.0.1".into(), "ML".into())),
            ..Stats::default()
        }
    }

    #[test]
    fn a_named_thread_shows_its_name_and_role_and_an_unnamed_one_its_role_and_tid() {
        let named = CpuThread { tid: 41, name: "Frame submit".into(), class: "title", percent: 0.0 };
        let unnamed = CpuThread { tid: 4242, name: String::new(), class: "title", percent: 0.0 };
        assert_eq!(thread_row(&named), "Frame submit [title]");
        assert_eq!(thread_row(&unnamed), "title 4242");
    }

    #[test]
    fn each_level_is_taller_than_the_one_below_and_fits_1080_rows() {
        let times = Times { fps: 60.0, frame_ms: 16.7, ceiling_ms: 33.33, ..Times::default() };
        let heights = [Level::Mini, Level::Fps, Level::Frame, Level::Full, Level::Ultra]
            .map(|level| lay_out(level, atlas_for_rows(1080), &times, &full_stats()).canvas.height);
        assert!(heights.windows(2).all(|pair| pair[0] < pair[1]), "{heights:?}");
        assert!(heights[4] + 48 <= 1080, "{heights:?}");
    }

    #[test]
    fn mini_is_one_edged_line_with_nothing_behind_it() {
        let times = Times { fps: 58.0, frame_ms: 17.2, shown_fps: Some(116.0), ceiling_ms: 33.33, ..Times::default() };
        // The smallest type: its thin strokes are the ones that never cover a whole pixel.
        let atlas = atlas_for_rows(720);
        let mini = lay_out(Level::Mini, atlas, &times, &full_stats());
        let fps = lay_out(Level::Fps, atlas, &times, &full_stats());
        assert!(mini.graph.is_none() && mini.frame_at.is_none(), "mini has the frame level's parts");
        assert!(fps.alpha.is_none(), "the FPS panel lost its background");
        let c = &mini.canvas;
        assert!(c.width * 2 < fps.canvas.width && c.height * 2 < fps.canvas.height, "not small");
        let alpha = mini.alpha.as_deref().expect("mini has no alpha");
        assert_eq!(alpha.len(), c.width * c.height);
        // Its corners and the gaps between the figures show the picture.
        let corners = [0, c.width - 1, (c.height - 1) * c.width, c.width * c.height - 1];
        assert!(corners.iter().all(|&at| alpha[at] == 0), "a corner is covered");
        let clear_column = |x: usize| (0..c.height).all(|y| alpha[y * c.width + x] == 0);
        let start = (0..c.width).find(|&x| !clear_column(x)).expect("nothing drawn");
        let end = (0..c.width).rfind(|&x| !clear_column(x)).unwrap();
        assert!((start..end).any(clear_column), "no gap between the figures shows the picture");
        // The figures are light, and every pixel of them is drawn; the edge around them is dark.
        let light = |at: usize| c.pixels[at].iter().all(|&v| v > 200);
        let lit: Vec<usize> = (0..alpha.len()).filter(|&at| light(at)).collect();
        assert!(!lit.is_empty(), "no figures drawn");
        assert!(lit.iter().all(|&at| alpha[at] == 255), "a figure's pixel is see-through");
        let dark_drawn = (0..alpha.len()).filter(|&at| alpha[at] == 255 && c.pixels[at].iter().all(|&v| v < 16));
        assert!(dark_drawn.count() > lit.len() / 2, "no dark edge");
    }

    #[test]
    fn mini_keeps_its_size_as_the_figures_change_and_makes_room_for_the_shown_rate() {
        let atlas = atlas_for_rows(1080);
        let size = |times: Times| {
            let c = lay_out(Level::Mini, atlas, &times, &Stats::default()).canvas;
            (c.width, c.height)
        };
        let slow = size(Times { fps: 9.0, frame_ms: 111.1, ..Times::default() });
        let fast = size(Times { fps: 288.0, frame_ms: 3.5, ..Times::default() });
        assert_eq!(slow, fast);
        let generated = size(Times { fps: 144.0, frame_ms: 6.9, shown_fps: Some(288.0), ..Times::default() });
        assert!(generated.0 > fast.0, "no room for the shown rate: {generated:?} {fast:?}");
    }

    #[test]
    fn the_memory_bar_starts_after_the_measured_label_at_every_hud_scale() {
        for rows in [720, 1080, 1440, 2160] {
            let atlas = atlas_for_rows(rows);
            let canvas = Canvas::new(512, 64, PAGE, atlas);
            let scale = atlas.scale_milli as f32 / 1000.0;
            let px = |units: f32| (units * scale).round() as i32;
            let (ix, label_w, gap) = (px(16.0), px(92.0), px(8.0));
            let end = ix + canvas.text_width(Font::Label, "VRAM resident", 0);
            let start = bar_start(&canvas, ix, label_w, gap, "VRAM resident");

            assert!(start >= end + gap, "{rows} rows: bar at {start}, label ends at {end}");
            assert!(start >= ix + label_w, "{rows} rows: the label column moved left");
            assert_eq!(
                bar_start(&canvas, ix, label_w, gap, "Busy"),
                ix + label_w,
                "{rows} rows: a short label keeps the fixed column"
            );
        }
    }

    fn level_name(level: Level) -> &'static str {
        match level {
            Level::Off => "off",
            Level::Mini => "mini",
            Level::Fps => "fps",
            Level::Frame => "frame",
            Level::Full => "full",
            Level::Ultra => "ultra",
        }
    }

    /// Regenerates with `HUD_PANEL_PICTURES=/dir`, otherwise compares against the goldens.
    #[test]
    fn f3_panels_match_goldens() {
        let goldens = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hud");
        let regenerate = std::env::var_os("HUD_PANEL_PICTURES").map(PathBuf::from);
        let run = |generated: bool| {
            let mut frames = crate::hud::model::Frames::default();
            let mut now = 1u64;
            for i in 0..360u64 {
                frames.frame(now, generated.then_some(2 * i));
                now += 16_000_000 + i * 7919 % 1_500_000;
            }
            frames
        };
        let levels = [Level::Mini, Level::Fps, Level::Frame, Level::Full, Level::Ultra].map(|level| (level, ""));
        // Mini with frame generation: the frames shown in brackets.
        for (level, note) in levels.into_iter().chain([(Level::Mini, "-fg")]) {
            let mut frames = run(!note.is_empty());
            let times = frames.times();
            let mut layout = lay_out(level, atlas_for_rows(1080), &times, &full_stats());
            if let Some(graph) = &layout.graph {
                graph.draw(&mut layout.canvas, &frames.columns(graph.columns()), &times, layout.scale);
            }
            if let Some(at) = layout.frame_at {
                frame_number(&mut layout.canvas, at, layout.tracking_64, 19_617);
            }
            let mut pictures = vec![(
                format!("f3-{}{note}-1080.png", level_name(level)),
                crate::hud::paint::png_with_alpha(&layout.canvas, layout.alpha.as_deref()),
            )];
            // The Full panel at `display.perf_hud_background = 0.5`: its background half see-through, what is
            // drawn on it solid.
            if level == Level::Full {
                let alpha: Vec<u8> = crate::hud::encode::plane_pixels(&layout.canvas, 255, 128, None)
                    .iter()
                    .map(|pixel| pixel[3])
                    .collect();
                pictures.push(("f3-full-bg50-1080.png".into(), crate::hud::paint::png_with_alpha(&layout.canvas, Some(&alpha))));
            }
            for (name, bytes) in pictures {
                if let Some(directory) = &regenerate {
                    std::fs::write(directory.join(&name), bytes).unwrap();
                } else {
                    let expected = std::fs::read(goldens.join(&name)).unwrap();
                    assert!(bytes == expected, "golden differs for {name}");
                }
            }
        }
    }
}
