//! Where everything of the HUD goes. Lengths are in HUD units (a pixel at 1080 rows).

use pengvin_core::hud::Level;

use super::font::{Atlas, Font};
use super::model::Times;
use super::paint::{Align, Canvas, Colour};

const PANEL: Colour = Colour(9, 11, 15, 255);
const HAIR: Colour = Colour(255, 255, 255, 26);
const RULE: Colour = Colour(255, 255, 255, 18);
const TRACK: Colour = Colour(255, 255, 255, 20);
const PLOT: Colour = Colour(255, 255, 255, 10);
const GUIDE: Colour = Colour(255, 255, 255, 34);
const TEXT: Colour = Colour(240, 243, 247, 255);
const LABEL: Colour = Colour(164, 172, 184, 255);
const DIM: Colour = Colour(132, 141, 154, 255);
/// A divider between figures on one line.
const RULE_TEXT: Colour = Colour(255, 255, 255, 60);
const ACCENT: Colour = Colour(96, 190, 255, 255);
const WARN: Colour = Colour(247, 187, 70, 255);
const BAD: Colour = Colour(244, 96, 96, 255);
/// The card's memory by what it is for, and a grey for what the kernel counts beyond it.
const PARTS: [(&str, Colour); 3] = [
    ("Textures", Colour(96, 190, 255, 255)),
    ("Buffers", Colour(74, 208, 178, 255)),
    ("RHI", Colour(134, 144, 160, 255)),
];
const OTHER: Colour = Colour(255, 255, 255, 56);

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
    /// Textures, buffers and the host's own, in the order of [`PARTS`].
    pub vram_parts: [u64; 3],
    pub evicted: u64,
    pub ram_used: u64,
    pub adapter: String,
    pub upscaler: Option<Upscaler>,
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
        canvas.rect(self.x, self.y, self.w, self.h, PLOT);
        let full_ns = f64::from(times.ceiling_ms.max(1.0)) * 1e6;
        let median_ns = f64::from(times.p50_ms) * 1e6;
        let cap = ((1.5 * scale).round() as i32).max(1);
        for (i, &ns) in columns.iter().enumerate() {
            if ns == 0 {
                continue;
            }
            let h = ((ns as f64 / full_ns * f64::from(self.h)).round() as i32).clamp(1, self.h);
            let c = if median_ns > 0.0 && ns as f64 > median_ns * 2.5 {
                BAD
            } else if median_ns > 0.0 && ns as f64 > median_ns * 1.5 {
                WARN
            } else {
                ACCENT
            };
            let x = self.x + i as i32 * self.bar;
            canvas.rect(x, self.y + self.h - h, self.bar, h, Colour(c.0, c.1, c.2, 64));
            canvas.rect(x, self.y + self.h - h, self.bar, cap.min(h), c);
        }
        let hair = (scale.round() as i32).max(1);
        for (row, label) in &self.guides {
            canvas.rect(self.x, *row, self.w + (4.0 * scale) as i32, hair, GUIDE);
            canvas.text(self.right, row + (4.0 * scale) as i32, Font::Caps, label, DIM, Align::Right, 0);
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
}

/// 9.7, 25.5, 174.
fn short(v: f32) -> String {
    if v >= 99.95 { format!("{v:.0}") } else { format!("{v:.1}") }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// The panel for `level` (never `Off`), its static part drawn.
pub(crate) fn lay_out(level: Level, atlas: &'static Atlas, times: &Times, stats: &Stats) -> Layout {
    let scale = atlas.scale_milli as f32 / 1000.0;
    let px = |units: f32| (units * scale).round() as i32;
    let (pad, hair) = (px(16.0), px(1.0).max(1));
    let panel_w = if level == Level::Fps { px(336.0) } else { px(372.0) };
    // Drawn into a tall canvas, cut to the height the sections took.
    let mut c = Canvas::new(panel_w as usize, px(800.0) as usize, PANEL, atlas);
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
        x += c.text(x, head - px(18.0), Font::Label, "(", DIM, Align::Left, 0);
        x += c.text(x, head - px(18.0), Font::Label, &format!("{shown:.0}"), ACCENT, Align::Left, 0);
        c.text(x, head - px(18.0), Font::Label, ")", DIM, Align::Left, 0);
    }
    c.text(ix + fps_w + px(8.0), head, Font::Caps, "FPS", DIM, Align::Left, tracking);
    let ms_w = c.text(right, head - px(18.0), Font::Label, " ms", DIM, Align::Right, 0);
    c.text(right - ms_w, head - px(18.0), Font::Figure, &short(times.frame_ms), TEXT, Align::Right, 0);
    // Each low gets the room of the widest figure `short` gives below 1000, so the names and the
    // divider stay put as the figures change.
    let slot = (0..10)
        .flat_map(|d| [format!("{d}{d}.{d}"), format!("{d}{d}{d}")])
        .map(|s| c.text_width(Font::Value, &s, 0))
        .max()
        .unwrap_or(0);
    let mut x = right - c.text(right, head, Font::Label, " FPS", DIM, Align::Right, 0);
    for (i, (name, fps)) in [("0.1%", times.low_01_fps), ("1%", times.low_fps)].into_iter().enumerate() {
        if i > 0 {
            x -= px(8.0) + c.text(x - px(8.0), head, Font::Label, "|", RULE_TEXT, Align::Right, 0) + px(8.0);
        }
        c.text(x, head, Font::Value, &short(fps), TEXT, Align::Right, 0);
        x -= slot + px(6.0);
        x -= c.text(x, head, Font::Caps, name, DIM, Align::Right, tracking);
    }
    y = head + px(14.0);

    let section = |c: &mut Canvas, y: &mut i32, title: &str| {
        *y += px(22.0);
        c.text(ix, *y, Font::Caps, title, DIM, Align::Left, tracking);
        *y += px(7.0);
        c.rect(ix, *y, iw, hair, RULE);
        *y += px(6.0);
    };
    // A name and its amount, the unit quieter, at the right edge.
    let amount = |c: &mut Canvas, y: &mut i32, name: &str, value: &str, unit: &str, colour: Colour| {
        let base = *y + px(15.0);
        c.text(ix, base, Font::Label, name, LABEL, Align::Left, 0);
        let unit_w = c.text(right, base, Font::Label, unit, DIM, Align::Right, 0);
        c.text(right - unit_w, base, Font::Value, value, colour, Align::Right, 0);
        *y += row;
    };
    let bar = |c: &mut Canvas, y: i32, room: f32, parts: &[(f64, Colour)]| {
        let (bx, bw) = (ix + label_w, iw - label_w - px(room));
        c.rect(bx, y + px(8.0), bw, px(6.0), TRACK);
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
            let name_w = c.text(cx, y + px(13.0), Font::Caps, name, DIM, Align::Left, tracking);
            c.text(cx + name_w + px(6.0), y + px(13.0), Font::Value, &short(ms), TEXT, Align::Left, 0);
        }
        y += px(21.0);

        if let Some(busy) = stats.card_busy_percent {
            section(&mut c, &mut y, "CARD");
            bar(&mut c, y, 62.0, &[(f64::from(busy) / 100.0, if busy >= 90 { WARN } else { ACCENT })]);
            amount(&mut c, &mut y, "Busy", &busy.to_string(), " %", TEXT);
            if let Some(power) = stats.card_power_w {
                amount(&mut c, &mut y, "Power", &format!("{power:.0}"), " W", TEXT);
            }
            if let Some(mhz) = stats.card_mhz {
                amount(&mut c, &mut y, "Shader clock", &mhz.to_string(), " MHz", TEXT);
            }
        }
    }

    if level == Level::Full {
        if stats.output.0 > 0 {
            section(&mut c, &mut y, "DISPLAY");
            let size = |(w, h): (u32, u32)| format!("{w} \u{d7} {h}");
            let mut line = |c: &mut Canvas, name: &str, value: &str, note: &str| {
                let base = y + px(15.0);
                c.text(ix, base, Font::Label, name, LABEL, Align::Left, 0);
                c.text(ix + label_w, base, Font::Value, value, TEXT, Align::Left, 0);
                c.text(right, base, Font::Label, note, DIM, Align::Right, 0);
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
        if stats.vram_used > 0 || stats.ram_used > 0 {
            section(&mut c, &mut y, "MEMORY");
            if stats.vram_used > 0 && stats.vram_total > 0 {
                let total = stats.vram_total as f64;
                let held: u64 = stats.vram_parts.iter().sum();
                let mut parts: Vec<(f64, Colour)> =
                    stats.vram_parts.iter().zip(PARTS).map(|(&b, (_, colour))| (b as f64 / total, colour)).collect();
                parts.push((stats.vram_used.saturating_sub(held) as f64 / total, OTHER));
                bar(&mut c, y, 122.0, &parts);
                let value = format!("{:.2} / {:.1}", gib(stats.vram_used), gib(stats.vram_total));
                amount(&mut c, &mut y, "VRAM", &value, " GB", TEXT);
                // The bar's key, two to a row.
                let (cell, chip, key_row) = ((iw - px(24.0)) / 2, px(8.0), px(19.0));
                for (i, ((name, colour), bytes)) in PARTS.into_iter().zip(stats.vram_parts).enumerate() {
                    let (cx, base) = (ix + (i as i32 % 2) * (cell + px(24.0)), y + (i as i32 / 2) * key_row + px(13.0));
                    c.rect(cx, base - chip, chip, chip, colour);
                    c.text(cx + chip + px(8.0), base, Font::Label, name, LABEL, Align::Left, 0);
                    c.text(cx + cell, base, Font::Value, &format!("{:.2}", gib(bytes)), TEXT, Align::Right, 0);
                }
                y += 2 * key_row + px(4.0);
            }
            if stats.evicted >= 16 << 20 {
                let mib = format!("{:.0}", stats.evicted as f64 / f64::from(1u32 << 20));
                amount(&mut c, &mut y, "Evicted", &mib, " MB", WARN);
            }
            if stats.ram_used > 0 {
                amount(&mut c, &mut y, "RAM", &format!("{:.1}", gib(stats.ram_used)), " GB", TEXT);
            }
        }
    }

    if level >= Level::Frame {
        // The card the figures are from, beside the frame number.
        let room = iw - c.text_width(Font::Caps, "FRAME 000000", tracking) - px(16.0);
        let id = stats.adapter.to_uppercase();
        c.rect(ix, y + px(2.0), iw, hair, RULE);
        if c.text_width(Font::Caps, &id, tracking) <= room {
            c.text(ix, y + px(20.0), Font::Caps, &id, DIM, Align::Left, tracking);
        }
        frame_at = Some((right, y + px(20.0)));
        y += px(22.0);
    }

    let height = (y + pad - px(4.0)).min(c.height as i32);
    c.height = height as usize;
    c.pixels.truncate(c.width * c.height);
    for (x, yy, w, h) in [
        (0, 0, panel_w, hair),
        (0, height - hair, panel_w, hair),
        (0, hair, hair, height - 2 * hair),
        (panel_w - hair, hair, hair, height - 2 * hair),
    ] {
        c.rect(x, yy, w, h, HAIR);
    }
    Layout { canvas: c, graph, frame_at, scale, tracking_64: tracking }
}

/// "FRAME 021650": six figures, more when the run is that long.
pub(crate) fn frame_number(canvas: &mut Canvas, at: (i32, i32), tracking_64: i32, frame: u64) {
    canvas.text(at.0, at.1, Font::Caps, &format!("FRAME {frame:06}"), DIM, Align::Right, tracking_64);
}

#[cfg(test)]
mod tests {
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
            upscaler: Some(Upscaler {
                name: "FSR 4.1.2".into(),
                note: "Quality \u{b7} FP8".into(),
                render: (2560, 1440),
                output: (3840, 2160),
            }),
            frame_generation: Some(("FSR 4.0.1".into(), "ML".into())),
            ..Stats::default()
        }
    }

    #[test]
    fn each_level_is_taller_than_the_one_below_and_fits_1080_rows() {
        let times = Times { fps: 60.0, frame_ms: 16.7, ceiling_ms: 33.33, ..Times::default() };
        let heights = [Level::Fps, Level::Frame, Level::Full]
            .map(|level| lay_out(level, atlas_for_rows(1080), &times, &full_stats()).canvas.height);
        assert!(heights[0] < heights[1] && heights[1] < heights[2], "{heights:?}");
        assert!(heights[2] + 48 <= 1080, "{heights:?}");
    }

    /// `HUD_PICTURE=out.ppm cargo test -p pengvin-gpu --lib hud::layout::tests::picture` writes the
    /// full panel as the card draws it.
    #[test]
    fn picture() {
        let Some(path) = std::env::var_os("HUD_PICTURE") else {
            return;
        };
        let mut frames = crate::hud::model::Frames::default();
        let mut now = 1u64;
        let fg = std::env::var_os("HUD_PICTURE_FG").is_some();
        for i in 0..360u64 {
            frames.frame(now, fg.then_some(2 * i));
            now += 16_000_000 + i * 7919 % 1_500_000 + if i % 97 == 0 { 20_000_000 } else { 0 };
        }
        let mut times = frames.times();
        if std::env::var_os("HUD_PICTURE_FAST").is_some() {
            (times.fps, times.low_fps, times.low_01_fps) = (288.0, 144.0, 120.0);
            times.shown_fps = times.shown_fps.map(|_| 576.0);
        }
        let level = if std::env::var_os("HUD_PICTURE_FPS").is_some() { Level::Fps } else { Level::Full };
        let mut layout = lay_out(level, atlas_for_rows(2160), &times, &full_stats());
        if let Some(graph) = layout.graph.take() {
            graph.draw(&mut layout.canvas, &frames.columns(graph.columns()), &times, layout.scale);
        }
        if let Some(at) = layout.frame_at {
            frame_number(&mut layout.canvas, at, layout.tracking_64, 19617);
        }
        let c = &layout.canvas;
        let mut out = format!("P6 {} {} 255\n", c.width, c.height).into_bytes();
        out.extend(c.pixels.iter().flatten());
        std::fs::write(path, out).unwrap();
    }
}
