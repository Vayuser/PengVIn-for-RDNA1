//! A CPU picture of the HUD's panel: rectangles and the atlas' glyphs, blended over an opaque
//! background.

use super::font::{Atlas, Font};

/// sRGB, straight alpha.
#[derive(Clone, Copy)]
pub(crate) struct Colour(pub u8, pub u8, pub u8, pub u8);

#[derive(Clone, Copy)]
pub(crate) enum Align {
    Left,
    Right,
}

pub(crate) struct Canvas {
    pub width: usize,
    pub height: usize,
    /// Rows top down, sRGB.
    pub pixels: Vec<[u8; 3]>,
    pub atlas: &'static Atlas,
}

impl Canvas {
    pub(crate) fn new(width: usize, height: usize, ground: Colour, atlas: &'static Atlas) -> Canvas {
        let pixels = vec![[ground.0, ground.1, ground.2]; width * height];
        Canvas { width, height, pixels, atlas }
    }

    fn blend(&mut self, at: usize, c: Colour, coverage: u32) {
        let a = u32::from(c.3) * coverage / 255;
        let under = &mut self.pixels[at];
        for (under, over) in under.iter_mut().zip([c.0, c.1, c.2]) {
            *under = ((u32::from(over) * a + u32::from(*under) * (255 - a) + 127) / 255) as u8;
        }
    }

    pub(crate) fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Colour) {
        for row in y.max(0)..(y + h).min(self.height as i32) {
            for col in x.max(0)..(x + w).min(self.width as i32) {
                self.blend(row as usize * self.width + col as usize, c, 255);
            }
        }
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
