use crate::splash_font::{ASCENT, DESCENT, GLYPHS, Glyph};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    pub logo: [f32; 4],
    pub row: [f32; 2],
    pub bar: [f32; 4],
    /// The version line's centre and the height of its digits (a fraction of the frame's height).
    pub version: [f32; 2],
    pub version_height: f32,
    /// The picture's size against the design's (803 tall): 1 on a 1080-high frame.
    pub scale: f32,
}

pub(crate) const LOGO_HEIGHT: f32 = 803.0 / 1080.0;
const LOGO_TOP: f32 = 74.0 / (1080.0 - 803.0);
const ROW_ABOVE_BOTTOM: f32 = 9.0 / 803.0;
const VERSION_DIGITS: f32 = 20.0 / 1080.0;

pub(crate) fn layout(width: f32, height: f32, aspect: f32) -> Layout {
    let (w, h) = (width.max(1.0), height.max(1.0));
    let logo_h = (LOGO_HEIGHT * h).min(0.86 * w / aspect.max(0.01));
    let logo_w = logo_h * aspect;
    let top = (h - logo_h) * LOGO_TOP;
    let row_y = top + logo_h * (1.0 - ROW_ABOVE_BOTTOM);
    let version_y = if w >= h { (row_y + h) * 0.5 } else { 0.955 * h };
    Layout {
        logo: [
            (w - logo_w) * 0.5 / w,
            top / h,
            (w + logo_w) * 0.5 / w,
            (top + logo_h) / h,
        ],
        row: [0.5, row_y / h],
        bar: {
            let (bar_w, bar_h) = (logo_w * 0.5, (0.006 * h).max(2.0));
            [
                (w - bar_w) * 0.5 / w,
                (row_y - bar_h * 0.5) / h,
                (w + bar_w) * 0.5 / w,
                (row_y + bar_h * 0.5) / h,
            ]
        },
        version: [0.5, version_y / h],
        version_height: VERSION_DIGITS * (logo_h / (LOGO_HEIGHT * h)),
        scale: logo_h / (LOGO_HEIGHT * 1080.0),
    }
}

pub(crate) const PROMPTS_SCALE: f32 = 1.25;

/// The title's own UI scale for a frame: its text is 22 texels tall on a 1080-high frame and grows
/// with the frame's height, or with its width over 1920 if that is less (a narrow frame).
pub(crate) fn title_scale(width: f32, height: f32) -> f32 {
    (width / 1920.0).min(height / 1080.0)
}

/// Sized by the picture (`scale`), not the box, which changes as the title swaps its icons.
pub(crate) fn prompts_spot(
    width: f32,
    height: f32,
    found: [i32; 4],
    row: [f32; 2],
    scale: f32,
) -> ([i32; 4], [f32; 4]) {
    let (bw, bh) = (found[2].max(1) as f32, found[3].max(1) as f32);
    let k = (PROMPTS_SCALE * scale / title_scale(width, height).max(0.01)).min(0.92 * width / bw);
    let (cx, cy) = (row[0] * width, row[1] * height);
    let (half_w, half_h) = (bw * k * 0.5, bh * k * 0.5);
    (
        found,
        [
            ((cx - half_w) / width).max(0.0),
            ((cy - half_h) / height).max(0.0),
            ((cx + half_w) / width).min(1.0),
            ((cy + half_h) / height).min(1.0),
        ],
    )
}

pub(crate) fn prompts_box(
    rgba: &[u8],
    width: u32,
    height: u32,
    top: u32,
    key: [f32; 3],
) -> Option<[i32; 4]> {
    // About 11/255 off in any channel: the key's tolerance is 0.03 and it fades in up to twice that.
    let off = |p: &[u8]| (0..3).any(|c| (f32::from(p[c]) / 255.0 - key[c]).abs() > 0.045);
    let (mut x0, mut y0, mut x1, mut y1, mut count) = (u32::MAX, u32::MAX, 0, 0, 0u32);
    for (i, p) in rgba.as_chunks::<4>().0.iter().enumerate().take((width * height) as usize) {
        if off(p) {
            let (x, y) = (i as u32 % width, i as u32 / width);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            count += 1;
        }
    }
    // Prompts are a sliver of a flat screen: a strip that is mostly something else is another screen.
    let spare = count as f32 <= 0.15 * (width * height) as f32;
    (count >= 12 && spare).then(|| {
        let m = 3;
        let (x0, y0) = (x0.saturating_sub(m), y0.saturating_sub(m));
        let (x1, y1) = ((x1 + m).min(width - 1), (y1 + m).min(height - 1));
        [x0 as i32, (top + y0) as i32, (x1 - x0 + 1) as i32, (y1 - y0 + 1) as i32]
    })
}

pub(crate) fn is_flat(rgba: &[u8], key: [f32; 3]) -> bool {
    let off = rgba
        .as_chunks::<4>().0.iter()
        .filter(|p| (0..3).any(|c| (f32::from(p[c]) / 255.0 - key[c]).abs() > 0.045))
        .count();
    off * 500 <= rgba.len() / 4
}

pub(crate) fn version_text(version: &str, commit: Option<&str>) -> Option<String> {
    let clean = |s: Option<&str>| {
        let s: String = s?
            .trim()
            .trim_start_matches(['v', 'V'])
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
            .collect();
        (!s.is_empty()).then_some(s.to_ascii_lowercase())
    };
    match (clean(Some(version)), clean(commit)) {
        (Some(v), Some(c)) => Some(format!("v{v} · {c}")),
        (Some(v), None) => Some(format!("v{v}")),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    }
}

pub(crate) fn text_pixels(text: &str, rgb: [u8; 3]) -> Option<(u32, u32, Vec<u8>)> {
    let glyphs: Vec<&Glyph> = text
        .chars()
        .filter_map(|c| GLYPHS.iter().find(|g| g.ch == c))
        .collect();
    if glyphs.iter().all(|g| g.width == 0) {
        return None;
    }
    let pen_end: f32 = glyphs.iter().map(|g| g.advance).sum();
    let (width, height) = (
        pen_end.ceil() as u32 + 2 * TEXT_PAD,
        ASCENT + DESCENT + 2 * TEXT_PAD,
    );
    let mut alpha = vec![0u8; (width * height) as usize];
    let mut pen = TEXT_PAD as f32;
    for g in glyphs {
        let bytes: Vec<u8> = (0..g.hex.len() / 2)
            .map(|i| u8::from_str_radix(&g.hex[2 * i..2 * i + 2], 16).unwrap_or(0))
            .collect();
        let (x0, y0) = (pen.round() as i32 + g.left, (TEXT_PAD + ASCENT) as i32 + g.top);
        for gy in 0..g.height as i32 {
            for gx in 0..g.width as i32 {
                let (x, y) = (x0 + gx, y0 + gy);
                if x >= 0 && y >= 0 && (x as u32) < width && (y as u32) < height {
                    let at = (y as u32 * width + x as u32) as usize;
                    alpha[at] = alpha[at].max(bytes[(gy * g.width as i32 + gx) as usize]);
                }
            }
        }
        pen += g.advance;
    }
    let mut out = Vec::with_capacity(alpha.len() * 4);
    for a in alpha {
        let f = f32::from(a) / 255.0;
        out.extend(rgb.map(|c| (f32::from(c) * f).round() as u8));
        out.push(a);
    }
    Some((width, height, out))
}

pub(crate) const TEXT_PAD: u32 = 4;

pub(crate) fn prompts_image(
    strip: &[u8],
    sw: u32,
    found: [i32; 4],
    key: [f32; 3],
    dw: u32,
    dh: u32,
) -> Vec<u8> {
    let (fx, fy, fw, fh) = (found[0] as usize, found[1] as usize, found[2] as usize, found[3] as usize);
    let mut src = vec![0f32; fw * fh * 4];
    for y in 0..fh {
        for x in 0..fw {
            let i = ((fy + y) * sw as usize + fx + x) * 4;
            let p = [0, 1, 2].map(|c| f32::from(strip[i + c]) / 255.0);
            let d = (0..3).map(|c| (p[c] - key[c]).abs()).fold(0.0, f32::max);
            let a = ((d - 0.03) / 0.03).clamp(0.0, 1.0);
            let o = (y * fw + x) * 4;
            (src[o], src[o + 1], src[o + 2], src[o + 3]) = (p[0] * a, p[1] * a, p[2] * a, a);
        }
    }
    let wide = resample(&src, fw, fh, dw as usize);
    let out = resample_columns(&wide, dw as usize, fh, dh as usize);
    out.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect()
}

fn lanczos(x: f32) -> f32 {
    let x = x.abs();
    if x < 1e-6 {
        1.0
    } else if x >= 3.0 {
        0.0
    } else {
        let px = std::f32::consts::PI * x;
        3.0 * px.sin() * (px / 3.0).sin() / (px * px)
    }
}

fn taps(n_in: usize, n_out: usize) -> Vec<(isize, Vec<f32>)> {
    let scale = n_in as f32 / n_out as f32;
    let widen = scale.max(1.0);
    (0..n_out)
        .map(|o| {
            let centre = (o as f32 + 0.5) * scale;
            let first = (centre - 3.0 * widen).floor() as isize;
            let last = (centre + 3.0 * widen).ceil() as isize;
            let mut w: Vec<f32> = (first..=last)
                .map(|i| lanczos((i as f32 + 0.5 - centre) / widen))
                .collect();
            let sum: f32 = w.iter().sum();
            w.iter_mut().for_each(|v| *v /= sum);
            (first, w)
        })
        .collect()
}

fn resample(src: &[f32], w: usize, h: usize, dw: usize) -> Vec<f32> {
    let t = taps(w, dw);
    let mut out = vec![0f32; dw * h * 4];
    for y in 0..h {
        for (x, (first, weights)) in t.iter().enumerate() {
            for (k, wt) in weights.iter().enumerate() {
                let sx = (*first + k as isize).clamp(0, w as isize - 1) as usize;
                for c in 0..4 {
                    out[(y * dw + x) * 4 + c] += wt * src[(y * w + sx) * 4 + c];
                }
            }
        }
    }
    out
}

fn resample_columns(src: &[f32], w: usize, h: usize, dh: usize) -> Vec<f32> {
    let t = taps(h, dh);
    let mut out = vec![0f32; w * dh * 4];
    for (y, (first, weights)) in t.iter().enumerate() {
        for x in 0..w {
            for (k, wt) in weights.iter().enumerate() {
                let sy = (*first + k as isize).clamp(0, h as isize - 1) as usize;
                for c in 0..4 {
                    out[(y * w + x) * 4 + c] += wt * src[(sy * w + x) * 4 + c];
                }
            }
        }
    }
    out
}

/// The composer fits everything to its first plane's shape, so without widening to the window a wide output gets bars.
pub(crate) fn canvas_size(frame: [f32; 2], window: Option<(u32, u32)>) -> (f32, f32) {
    let [w, h] = frame;
    let wide = window
        .map(|(a, b)| a as f32 / b as f32)
        .filter(|aspect| aspect.is_finite() && *aspect > w / h);
    (wide.map_or(w, |aspect| (h * aspect).round()), h)
}

/// `seen` as `key` drawn brighter or dimmer by one factor of light (a half to twice), the channels within 35% of
/// each other: the title's first screen in HDR, at its own UI white, read back as sRGB. Black and other colours
/// are not it.
pub(crate) fn scaled_key(seen: [u8; 3], key: [f32; 3], scale: f32) -> Option<[f32; 3]> {
    let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    let seen = seen.map(|v| f32::from(v) / 255.0);
    let ratio: [f32; 3] = std::array::from_fn(|c| linear(seen[c]) / (linear(key[c]) * scale));
    let (lo, hi) = (ratio.iter().copied().fold(f32::MAX, f32::min), ratio.iter().copied().fold(0.0, f32::max));
    (lo >= 0.5 && hi <= 2.0 && hi <= lo * 1.35).then_some(seen)
}

pub(crate) fn corner_colour(rgba: &[u8], width: u32, height: u32) -> [u8; 3] {
    let at = |x: u32, y: u32| ((y * width + x) * 4) as usize;
    let corners = [
        at(0, 0),
        at(width - 1, 0),
        at(0, height - 1),
        at(width - 1, height - 1),
    ];
    std::array::from_fn(|c| (corners.iter().map(|&i| u32::from(rgba[i + c])).sum::<u32>() / 4) as u8)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_first_screen_is_the_key_brighter_or_dimmer_and_nothing_else_is() {
        let key = [32.0 / 255.0, 32.0 / 255.0, 44.0 / 255.0];
        let cases = [
            ([32, 32, 44], 1.0, true, "SDR: the key itself"),
            ([33, 33, 49], 1.0, true, "HDR at the title's UI white, as read back on an RX 9070 XT"),
            ([38, 38, 54], 1.0, true, "HDR, a brighter run"),
            ([0, 0, 0], 1.0, false, "the black before the first screen"),
            ([32, 32, 32], 1.0, false, "a grey with no blue in it"),
            ([70, 70, 95], 1.0, false, "past twice the light"),
            ([20, 20, 28], 1.0, false, "under half the light"),
            ([55, 55, 79], 203.0 / 80.0, true, "lowest UI white"),
            ([18, 18, 29], 203.0 / 500.0, true, "bright UI white"),
            ([18, 18, 29], 1.0, false, "wrong ratio at equal whites"),
        ];
        for (seen, scale, is_key, what) in cases {
            let got = super::scaled_key(seen, key, scale);
            assert_eq!(got.is_some(), is_key, "{what}: {seen:?}");
            if let Some(k) = got {
                assert_eq!(k, seen.map(|v| f32::from(v) / 255.0), "{what}");
            }
        }
    }
}
