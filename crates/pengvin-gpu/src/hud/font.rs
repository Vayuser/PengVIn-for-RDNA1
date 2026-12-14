//! The HUD's type: Inter (Copyright (c) 2016 The Inter Project Authors, SIL Open Font License 1.1),
//! rendered ahead of time into `font.bin` at the exact pixel sizes the
//! HUD draws, one atlas per scale, so a glyph is copied texel for pixel.

use std::collections::HashMap;
use std::sync::LazyLock;

const FILE: &[u8] = include_bytes!("font.bin");
const HEADER: usize = 12;
const SCALE_RECORD: usize = 24;
const GLYPH_RECORD: usize = 16;

/// The file's style ids, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Font {
    Label,
    Value,
    Caps,
    Figure,
    Display,
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Glyph {
    /// Its top-left texel in the atlas.
    pub x: u16,
    pub y: u16,
    pub w: u8,
    pub h: u8,
    /// The bitmap's corner from the pen position on the baseline; `top` is negative above it.
    pub left: i8,
    pub top: i16,
    /// The pen advance in 1/64 pixel.
    pub advance_64: i32,
}

pub(crate) struct Atlas {
    /// 1000: one HUD unit is one pixel.
    pub scale_milli: u32,
    pub width: u32,
    #[cfg(test)]
    pub height: u32,
    pub coverage: &'static [u8],
    glyphs: HashMap<(u8, char), Glyph>,
}

impl Atlas {
    /// The glyph of `c` in `font`; one the style lacks gives its '?', else its ' ', else nothing.
    pub(crate) fn glyph(&self, font: Font, c: char) -> Glyph {
        let style = font as u8;
        [c, '?', ' ']
            .into_iter()
            .find_map(|c| self.glyphs.get(&(style, c)))
            .copied()
            .unwrap_or_default()
    }
}

fn u16_at(at: usize) -> u16 {
    u16::from_le_bytes([FILE[at], FILE[at + 1]])
}

fn u32_at(at: usize) -> u32 {
    u32::from_le_bytes([FILE[at], FILE[at + 1], FILE[at + 2], FILE[at + 3]])
}

fn parse() -> Vec<Atlas> {
    assert_eq!((&FILE[..4], u32_at(4)), (&b"PHUD"[..], 1), "font.bin is not a HUD font");
    (0..u32_at(8) as usize)
        .map(|s| {
            let record = HEADER + SCALE_RECORD * s;
            let [scale_milli, width, height, atlas_at, glyph_at, count] =
                std::array::from_fn(|i| u32_at(record + 4 * i));
            let glyphs = (0..count as usize)
                .map(|i| {
                    let g = glyph_at as usize + GLYPH_RECORD * i;
                    let c = char::from_u32(u32::from(u16_at(g + 6))).unwrap_or('?');
                    let glyph = Glyph {
                        w: FILE[g + 1],
                        h: FILE[g + 2],
                        left: FILE[g + 3] as i8,
                        top: u16_at(g + 4) as i16,
                        x: u16_at(g + 8),
                        y: u16_at(g + 10),
                        advance_64: u32_at(g + 12) as i32,
                    };
                    ((FILE[g], c), glyph)
                })
                .collect();
            let coverage = &FILE[atlas_at as usize..atlas_at as usize + (width * height) as usize];
            Atlas {
                scale_milli,
                width,
                #[cfg(test)]
                height,
                coverage,
                glyphs,
            }
        })
        .collect()
}

pub(crate) fn atlases() -> &'static [Atlas] {
    static ATLASES: LazyLock<Vec<Atlas>> = LazyLock::new(parse);
    &ATLASES
}

/// The largest scale at which a layout made for 1080 rows is no taller than the picture, with the
/// rounding a 1440-row picture needs for 4/3.
pub(crate) fn atlas_for_rows(rows: u32) -> &'static Atlas {
    atlases()
        .iter()
        .rfind(|a| u64::from(rows) * 1000 + 999 >= u64::from(a.scale_milli) * 1080)
        .unwrap_or(&atlases()[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_scales_and_every_glyph_inside_its_atlas() {
        assert_eq!(atlases().iter().map(|a| a.scale_milli).collect::<Vec<_>>(), [1000, 1333, 2000]);
        for a in atlases() {
            assert_eq!(a.coverage.len(), (a.width * a.height) as usize);
            assert!(a.glyphs.values().all(|g| {
                u32::from(g.x) + u32::from(g.w) <= a.width && u32::from(g.y) + u32::from(g.h) <= a.height
            }));
        }
    }

    #[test]
    fn the_scale_follows_the_picture_height() {
        let scales = [720, 1080, 1440, 2160].map(|rows| atlas_for_rows(rows).scale_milli);
        assert_eq!(scales, [1000, 1000, 1333, 2000]);
    }
}
