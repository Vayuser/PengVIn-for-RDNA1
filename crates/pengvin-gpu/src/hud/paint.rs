//! A CPU picture of the HUD's panel: rectangles and the atlas' glyphs, blended over an opaque
//! background.

use super::font::{Atlas, Font};

/// sRGB, straight alpha.
#[derive(Clone, Copy)]
pub(crate) struct Colour(pub u8, pub u8, pub u8, pub u8);

impl Colour {
    pub(crate) const fn alpha(self, alpha: u8) -> Self {
        Self(self.0, self.1, self.2, alpha)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone)]
pub(crate) struct Canvas {
    pub width: usize,
    pub height: usize,
    /// Rows top down, sRGB.
    pub pixels: Vec<[u8; 3]>,
    pub atlas: &'static Atlas,
    /// For a panel: how much of each pixel is still its background (the ground and the wells `fill` paints)
    /// and not a figure, line or graph drawn over it, 255 all of it. The background can be made more
    /// see-through than what is drawn on it (`display.perf_hud_background`).
    pub surface: Option<Vec<u8>>,
}

impl Canvas {
    pub(crate) fn new(width: usize, height: usize, ground: Colour, atlas: &'static Atlas) -> Canvas {
        let pixels = vec![[ground.0, ground.1, ground.2]; width * height];
        Canvas { width, height, pixels, atlas, surface: None }
    }

    /// A canvas whose `ground` is a background, with what is drawn over it told apart (`surface`).
    pub(crate) fn panel(width: usize, height: usize, ground: Colour, atlas: &'static Atlas) -> Canvas {
        Canvas { surface: Some(vec![255; width * height]), ..Canvas::new(width, height, ground, atlas) }
    }

    /// Keeps the top `height` rows.
    pub(crate) fn cut(&mut self, height: usize) {
        self.height = height.min(self.height);
        self.pixels.truncate(self.width * self.height);
        if let Some(surface) = &mut self.surface {
            surface.truncate(self.width * self.height);
        }
    }

    fn blend(&mut self, at: usize, c: Colour, coverage: u32) {
        let a = u32::from(c.3) * coverage / 255;
        let under = &mut self.pixels[at];
        for (under, over) in under.iter_mut().zip([c.0, c.1, c.2]) {
            *under = ((u32::from(over) * a + u32::from(*under) * (255 - a) + 127) / 255) as u8;
        }
        // What is drawn covers that much of the background under it.
        if let Some(surface) = &mut self.surface {
            surface[at] = ((u32::from(surface[at]) * (255 - a) + 127) / 255) as u8;
        }
    }

    pub(crate) fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Colour) {
        for row in y.max(0)..(y + h).min(self.height as i32) {
            for col in x.max(0)..(x + w).min(self.width as i32) {
                self.blend(row as usize * self.width + col as usize, c, 255);
            }
        }
    }

    /// An opaque rectangle of background, such as a graph's well: what was drawn there is painted over.
    pub(crate) fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: Colour) {
        for row in y.max(0)..(y + h).min(self.height as i32) {
            for col in x.max(0)..(x + w).min(self.width as i32) {
                let at = row as usize * self.width + col as usize;
                self.pixels[at] = [c.0, c.1, c.2];
                if let Some(surface) = &mut self.surface {
                    surface[at] = 255;
                }
            }
        }
    }

    pub(super) fn fit_text(&self, font: Font, text: &str, width: i32) -> String {
        if self.text_width(font, text, 0) <= width {
            return text.into();
        }
        let mut line = String::new();
        let mut advance = self.text_width(font, "...", 0) * 64;
        for ch in text.chars() {
            advance += self.atlas.glyph(font, ch).advance_64;
            if (advance + 32) >> 6 > width {
                break;
            }
            line.push(ch);
        }
        line.push_str("...");
        line
    }

    pub(super) fn line(
        &mut self,
        from: (i32, i32),
        to: (i32, i32),
        thickness: i32,
        colour: Colour,
    ) {
        let (mut x, mut y) = from;
        let (dx, dy) = ((to.0 - x).abs(), -(to.1 - y).abs());
        let (sx, sy) = ((to.0 - x).signum(), (to.1 - y).signum());
        let mut error = dx + dy;
        loop {
            self.rect(x, y, 1, thickness, colour);
            if (x, y) == to {
                break;
            }
            let twice = 2 * error;
            if twice >= dy {
                error += dy;
                x += sx;
            }
            if twice <= dx {
                error += dx;
                y += sy;
            }
        }
    }

    pub(super) fn heading(
        &mut self,
        anchor: i32,
        baseline: i32,
        text: &str,
        colour: Colour,
        align: Align,
    ) -> i32 {
        let atlas = super::font::atlases().last().unwrap();
        let scale = f64::from(self.atlas.scale_milli) / 1000.0;
        let scaled = |value: f64| (value * scale).round() as i32;
        let font = Font::Value;
        let width = scaled(
            text.chars()
                .map(|ch| f64::from(atlas.glyph(font, ch).advance_64) / 64.0)
                .sum(),
        );
        let start = match align {
            Align::Left => anchor,
            Align::Center => anchor - width / 2,
            Align::Right => anchor - width,
        };
        let mut pen = 0.0;
        for ch in text.chars() {
            let g = atlas.glyph(font, ch);
            let left = start + scaled(pen + f64::from(g.left));
            let top = baseline + scaled(f64::from(g.top));
            let source = |pixel: i32, length: u8| {
                let edge = usize::from(length - 1);
                let coordinate = ((f64::from(pixel) + 0.5) / scale - 0.5).clamp(0.0, edge as f64);
                let low = coordinate as usize;
                (low, (low + 1).min(edge), coordinate.fract())
            };
            for y in 0..scaled(f64::from(g.h)) {
                let py = top + y;
                if !(0..self.height as i32).contains(&py) {
                    continue;
                }
                let (y0, y1, fy) = source(y, g.h);
                let row = |offset| (usize::from(g.y) + offset) * atlas.width as usize + usize::from(g.x);
                let (row0, row1) = (row(y0), row(y1));
                for x in 0..scaled(f64::from(g.w)) {
                    let px = left + x;
                    if (0..self.width as i32).contains(&px) {
                        let (x0, x1, fx) = source(x, g.w);
                        let sample = |row| {
                            let a = f64::from(atlas.coverage[row + x0]);
                            let b = f64::from(atlas.coverage[row + x1]);
                            a + (b - a) * fx
                        };
                        let (upper, lower) = (sample(row0), sample(row1));
                        let coverage = (upper + (lower - upper) * fy).round() as u32;
                        self.blend(py as usize * self.width + px as usize, colour, coverage);
                    }
                }
            }
            pen += f64::from(g.advance_64) / 64.0;
        }
        width
    }

    /// `tracking_64` is the extra space after each glyph, in 1/64 pixel.
    pub(crate) fn text_width(&self, font: Font, s: &str, tracking_64: i32) -> i32 {
        let pen: i32 = s.chars().map(|c| self.atlas.glyph(font, c).advance_64 + tracking_64).sum();
        if s.is_empty() { 0 } else { (pen - tracking_64 + 32) >> 6 }
    }

    /// Each glyph alone, on a pen kept in 1/64 pixel and snapped to a pixel per glyph. Returns the
    /// width.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn text(&mut self, x: i32, baseline: i32, font: Font, s: &str, c: Colour, align: Align, tracking_64: i32) -> i32 {
        let width = self.text_width(font, s, tracking_64);
        let mut pen = match align {
            Align::Left => x,
            Align::Center => x - width / 2,
            Align::Right => x - width,
        } * 64;
        let atlas = self.atlas;
        for ch in s.chars() {
            let g = atlas.glyph(font, ch);
            let (left, top) = (((pen + 32) >> 6) + i32::from(g.left), baseline + i32::from(g.top));
            for row in 0..i32::from(g.h) {
                for col in 0..i32::from(g.w) {
                    let (px, py) = (left + col, top + row);
                    if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
                        continue;
                    }
                    let texel = (i32::from(g.y) + row) as usize * atlas.width as usize + (i32::from(g.x) + col) as usize;
                    let coverage = u32::from(atlas.coverage[texel]);
                    if coverage > 0 {
                        self.blend(py as usize * self.width + px as usize, c, coverage);
                    }
                }
            }
            pen += g.advance_64 + tracking_64;
        }
        width
    }
}

/// A PNG of the canvas, for the goldens and the review pictures.
#[cfg(test)]
pub(crate) fn png(image: &Canvas) -> Vec<u8> {
    png_with_alpha(image, None)
}

/// A PNG of the canvas with each pixel's alpha (straight, not premultiplied) when it has one.
#[cfg(test)]
pub(crate) fn png_with_alpha(image: &Canvas, alpha: Option<&[u8]>) -> Vec<u8> {
    use libdeflater::{CompressionLvl, Compressor, crc32};

    fn chunk(output: &mut Vec<u8>, kind: &[u8; 4], bytes: &[u8]) {
        output.extend((bytes.len() as u32).to_be_bytes());
        let start = output.len();
        output.extend_from_slice(kind);
        output.extend_from_slice(bytes);
        output.extend(crc32(&output[start..]).to_be_bytes());
    }

    let mut output = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend((image.width as u32).to_be_bytes());
    header.extend((image.height as u32).to_be_bytes());
    // Truecolour, or truecolour with alpha.
    header.extend([8, if alpha.is_some() { 6 } else { 2 }, 0, 0, 0]);
    chunk(&mut output, b"IHDR", &header);
    let mut raw = Vec::with_capacity((image.width * 4 + 1) * image.height);
    for (y, row) in image.pixels.chunks_exact(image.width).enumerate() {
        raw.push(0);
        match alpha {
            None => raw.extend_from_slice(row.as_flattened()),
            Some(alpha) => {
                for (pixel, &a) in row.iter().zip(&alpha[y * image.width..]) {
                    raw.extend(pixel);
                    raw.push(a);
                }
            }
        }
    }
    let mut compressor = Compressor::new(CompressionLvl::default());
    let mut compressed = vec![0; compressor.zlib_compress_bound(raw.len())];
    let length = compressor.zlib_compress(&raw, &mut compressed).unwrap();
    chunk(&mut output, b"IDAT", &compressed[..length]);
    chunk(&mut output, b"IEND", &[]);
    output
}
