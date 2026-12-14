//! The title's font library (a movie of `DefineFont3` tags) is handed over first, before the icon movie (Series 1.0.2.1); only the two key-cap faces are kept, in memory.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::gfx::{Contour, Edge};

use super::art::{Face, Outline};

const DEFINE_FONT_3: u16 = 75;
const END: u16 = 0;
const BOLD: &str = "gta_art_deco_bold";
const CONDENSED: &str = "gta_art_deco_condensed_bold";
const EM_UNITS: f64 = 20480.0;

pub(crate) struct GameFont {
    glyphs: HashMap<char, Outline>,
}

pub(crate) struct GameFonts {
    bold: GameFont,
    condensed: GameFont,
}

static FONTS: OnceLock<GameFonts> = OnceLock::new();

pub(crate) fn get() -> Option<&'static GameFonts> {
    FONTS.get()
}

impl GameFonts {
    pub(crate) fn outline(&self, face: Face, character: char) -> Option<Outline> {
        let font = match face {
            Face::Bold => &self.bold,
            Face::Condensed => &self.condensed,
        };
        font.glyphs.get(&character).cloned()
    }
}

pub(crate) fn take(movie: &[u8]) -> bool {
    if FONTS.get().is_some() {
        return true;
    }
    let Some(found) = read(movie) else {
        return false;
    };
    let taken = FONTS.set(found).is_ok();
    if taken {
        tracing::info!("prompts: the key caps' text uses the title's own fonts");
    }
    taken
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn read(movie: &[u8]) -> Option<GameFonts> {
    if movie.get(..3)? != b"GFX" && movie.get(..3)? != b"FWS" {
        return None;
    }
    let bits = usize::from(movie.get(8)? >> 3);
    let mut at = 8 + (5 + 4 * bits).div_ceil(8) + 4;
    let (mut bold, mut condensed) = (None, None);
    while at + 2 <= movie.len() {
        let head = u16_at(movie, at)?;
        let code = head >> 6;
        let (body, len) = if head & 0x3F == 0x3F {
            (at + 6, usize::try_from(u32_at(movie, at + 2)?).ok()?)
        } else {
            (at + 2, usize::from(head & 0x3F))
        };
        let end = body.checked_add(len)?;
        if end > movie.len() {
            return None;
        }
        if code == DEFINE_FONT_3 {
            let tag = movie.get(body..end)?;
            let name_len = usize::from(*tag.get(4)?);
            let name = tag.get(5..5 + name_len)?;
            let name = std::str::from_utf8(name).ok()?.trim_end_matches('\0');
            if name == BOLD && bold.is_none() {
                bold = font(tag);
            } else if name == CONDENSED && condensed.is_none() {
                condensed = font(tag);
            }
        }
        if code == END || (bold.is_some() && condensed.is_some()) {
            break;
        }
        at = end;
    }
    Some(GameFonts {
        bold: bold?,
        condensed: condensed?,
    })
}

fn font(tag: &[u8]) -> Option<GameFont> {
    let flags = *tag.get(2)?;
    let name_len = usize::from(*tag.get(4)?);
    let mut at = 5 + name_len;
    let count = usize::from(u16_at(tag, at)?);
    at += 2;
    let table = at;
    let wide_offsets = flags & 0x08 != 0;
    let wide_codes = flags & 0x04 != 0;
    let offset = |i: usize| -> Option<usize> {
        if wide_offsets {
            usize::try_from(u32_at(tag, table + 4 * i)?).ok()
        } else {
            Some(usize::from(u16_at(tag, table + 2 * i)?))
        }
    };
    let code_table = table + offset(count)?;
    let code_width = if wide_codes { 2 } else { 1 };
    let layout = code_table + count * code_width;
    let mut raw = Vec::with_capacity(count);
    for i in 0..count {
        let code = if wide_codes {
            u32::from(u16_at(tag, code_table + 2 * i)?)
        } else {
            u32::from(*tag.get(code_table + i)?)
        };
        let advance = if flags & 0x80 != 0 {
            f64::from(u16_at(tag, layout + 6 + 2 * i)?.cast_signed())
        } else {
            EM_UNITS * 0.6
        };
        let contours = shape(tag, table + offset(i)?)?;
        raw.push((char::from_u32(code), contours, advance));
    }
    let cap = raw
        .iter()
        .find(|(c, _, _)| *c == Some('H'))
        .map(|(_, contours, _)| {
            let ys = contours
                .iter()
                .flat_map(|c: &Contour<[f64; 2]>| c.points().map(|[_, y]| y).collect::<Vec<_>>());
            let (lo, hi) = ys.fold((f64::MAX, f64::MIN), |(lo, hi), y| (lo.min(y), hi.max(y)));
            hi - lo
        })
        .filter(|h| *h > 0.0)
        .unwrap_or(14336.0);
    let glyphs = raw
        .into_iter()
        .filter_map(|(c, contours, advance)| {
            let contours = contours
                .iter()
                .map(|k| k.map(|[x, y]| [x / cap, y / cap]))
                .collect();
            Some((
                c?,
                Outline {
                    contours,
                    advance: advance / cap,
                },
            ))
        })
        .collect();
    Some(GameFont { glyphs })
}

struct BitReader<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl BitReader<'_> {
    fn unsigned(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = *self.bytes.get(self.bit / 8)?;
            value = (value << 1) | u32::from((byte >> (7 - self.bit % 8)) & 1);
            self.bit += 1;
        }
        Some(value)
    }

    fn signed(&mut self, count: u32) -> Option<i32> {
        let value = self.unsigned(count)?;
        Some(if count > 0 && value & (1 << (count - 1)) != 0 {
            (value as i64 - (1i64 << count)) as i32
        } else {
            value as i32
        })
    }
}

fn shape(tag: &[u8], at: usize) -> Option<Vec<Contour<[f64; 2]>>> {
    let mut bits = BitReader {
        bytes: tag.get(at..)?,
        bit: 0,
    };
    let fill_bits = bits.unsigned(4)?;
    let line_bits = bits.unsigned(4)?;
    let mut contours: Vec<Contour<[f64; 2]>> = Vec::new();
    let (mut x, mut y) = (0i32, 0i32);
    let point = |x: i32, y: i32| [f64::from(x), f64::from(y)];
    loop {
        if bits.unsigned(1)? == 0 {
            let flags = bits.unsigned(5)?;
            if flags == 0 {
                break;
            }
            if flags & 1 != 0 {
                let n = bits.unsigned(5)?;
                x = bits.signed(n)?;
                y = bits.signed(n)?;
                contours.push(Contour {
                    start: point(x, y),
                    edges: Vec::new(),
                });
            }
            if flags & 2 != 0 {
                bits.unsigned(fill_bits)?;
            }
            if flags & 4 != 0 {
                bits.unsigned(fill_bits)?;
            }
            if flags & 8 != 0 {
                bits.unsigned(line_bits)?;
            }
            if flags & 16 != 0 {
                return None;
            }
            continue;
        }
        if contours.is_empty() {
            contours.push(Contour {
                start: point(x, y),
                edges: Vec::new(),
            });
        }
        let current = contours.last_mut()?;
        if bits.unsigned(1)? == 1 {
            let n = bits.unsigned(4)? + 2;
            let (dx, dy) = if bits.unsigned(1)? == 1 {
                (bits.signed(n)?, bits.signed(n)?)
            } else if bits.unsigned(1)? == 1 {
                (0, bits.signed(n)?)
            } else {
                (bits.signed(n)?, 0)
            };
            x += dx;
            y += dy;
            current.edges.push(Edge::Line(point(x, y)));
        } else {
            let n = bits.unsigned(4)? + 2;
            let (cx, cy) = (x + bits.signed(n)?, y + bits.signed(n)?);
            x = cx + bits.signed(n)?;
            y = cy + bits.signed(n)?;
            current.edges.push(Edge::Curve {
                control: point(cx, cy),
                to: point(x, y),
            });
        }
    }
    for c in &mut contours {
        if c.edges.last().map(|e| e.points()[1]) != Some(c.start) && !c.edges.is_empty() {
            c.edges.push(Edge::Line(c.start));
        }
    }
    contours.retain(|c| c.edges.len() >= 2);
    Some(contours)
}
