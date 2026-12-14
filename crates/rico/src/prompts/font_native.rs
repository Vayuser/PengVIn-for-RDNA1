
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::gfx::{Contour, Edge};

use super::{EmPoint, Glyph};

#[derive(Clone, Copy, Debug)]
enum Face {
    Letters,
    Signs,
}

impl Face {
    fn files(self) -> &'static [&'static str] {
        match self {
            Self::Letters => &[
                "segoeuib.ttf",
                "dejavusans-bold.ttf",
                "liberationsans-bold.ttf",
                "notosans-bold.ttf",
                "arialbd.ttf",
            ],
            Self::Signs => &[
                "seguisym.ttf",
                "dejavusans.ttf",
                "notosanssymbols-regular.ttf",
                "notosanssymbols2-regular.ttf",
            ],
        }
    }
}

pub(super) struct Fonts {
    letters: Option<Font>,
    signs: Option<Font>,
}

impl Fonts {
    pub(super) fn open() -> Self {
        let files = font_files();
        let open = |face: Face| {
            let found = face.files().iter().find_map(|name| {
                let path = files.get(*name)?;
                Some((path, Font::read(path)?))
            });
            match &found {
                Some((path, _)) => tracing::info!(?face, path = %path.display(), "prompts: host face for the key caps"),
                None => tracing::warn!(?face, "prompts: no host face for the key caps"),
            }
            found.map(|(_, font)| font)
        };
        Self {
            letters: open(Face::Letters),
            signs: open(Face::Signs),
        }
    }

    pub(super) fn glyph(&self, character: char) -> Option<Glyph> {
        let from = |font: &Option<Font>| font.as_ref()?.glyph(character);
        from(&self.letters).or_else(|| from(&self.signs))
    }
}

fn font_files() -> HashMap<String, PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut roots: Vec<PathBuf> = data_home.into_iter().map(|d| d.join("fonts")).collect();
    roots.extend(home.map(|h| h.join(".fonts")));
    roots.extend(data_dirs.split(':').map(|d| Path::new(d).join("fonts")));
    let mut files = HashMap::new();
    for root in roots {
        walk(&root, 4, &mut files);
    }
    files
}

fn walk(dir: &Path, depth: u32, files: &mut HashMap<String, PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                walk(&path, depth - 1, files);
            }
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            files.entry(name.to_ascii_lowercase()).or_insert(path);
        }
    }
}

const LARGEST_FONT_BYTES: u64 = 64 << 20;
const DEEPEST_COMPOSITE: u32 = 4;

struct Font {
    bytes: Vec<u8>,
    units_per_em: f64,
    long_loca: bool,
    glyphs: u16,
    long_metrics: u16,
    cmap: usize,
    loca: usize,
    glyf: usize,
    hmtx: usize,
}

impl Font {
    fn read(path: &Path) -> Option<Self> {
        if std::fs::metadata(path).ok()?.len() > LARGEST_FONT_BYTES {
            return None;
        }
        Self::parse(std::fs::read(path).ok()?)
    }

    fn parse(bytes: Vec<u8>) -> Option<Self> {
        let b = Bytes(&bytes);
        if !matches!(b.u32(0)?, 0x0001_0000 | 0x7472_7565) {
            return None;
        }
        let table = |tag: &[u8; 4]| {
            (0..usize::from(b.u16(4)?))
                .map(|i| 12 + 16 * i)
                .find(|&at| bytes.get(at..at + 4) == Some(tag))
                .and_then(|at| usize::try_from(b.u32(at + 8)?).ok())
        };
        let head = table(b"head")?;
        let units_per_em = b.u16(head + 18).filter(|&u| u > 0)?;
        let font = Self {
            units_per_em: f64::from(units_per_em),
            long_loca: b.u16(head + 50)? != 0,
            glyphs: b.u16(table(b"maxp")? + 4)?,
            long_metrics: b.u16(table(b"hhea")? + 34)?,
            cmap: table(b"cmap")?,
            loca: table(b"loca")?,
            glyf: table(b"glyf")?,
            hmtx: table(b"hmtx")?,
            bytes,
        };
        font.long_metrics.checked_sub(1)?;
        Some(font)
    }

    fn b(&self) -> Bytes<'_> {
        Bytes(&self.bytes)
    }

    fn glyph(&self, character: char) -> Option<Glyph> {
        let index = self.index(u32::from(character)).filter(|&i| i != 0)?;
        let mut contours = Vec::new();
        self.outline(index, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0, &mut contours)?;
        let metric = self.hmtx + 4 * usize::from(index.min(self.long_metrics - 1));
        let em = self.units_per_em;
        Some(Glyph {
            contours: contours
                .iter()
                .map(|c| c.map(|[x, y]| [x / em, y / em]))
                .collect(),
            advance_ems: f64::from(self.b().u16(metric)?) / em,
        })
    }

    fn index(&self, code: u32) -> Option<u16> {
        let b = self.b();
        let records = usize::from(b.u16(self.cmap + 2)?);
        let mut best: Option<(u16, usize)> = None;
        for i in 0..records {
            let at = self.cmap + 4 + 8 * i;
            let (platform, encoding) = (b.u16(at)?, b.u16(at + 2)?);
            let unicode = platform == 0 || (platform == 3 && matches!(encoding, 1 | 10));
            let table = self.cmap + usize::try_from(b.u32(at + 4)?).ok()?;
            let format = b.u16(table)?;
            if unicode && matches!(format, 4 | 12) && best.is_none_or(|(f, _)| f < format) {
                best = Some((format, table));
            }
        }
        match best? {
            (12, t) => (0..usize::try_from(b.u32(t + 12)?).ok()?)
                .map(|g| t + 16 + 12 * g)
                .find_map(|g| {
                    let (start, end) = (b.u32(g)?, b.u32(g + 4)?);
                    (start..=end).contains(&code).then(|| {
                        u16::try_from(b.u32(g + 8)? + (code - start)).ok()
                    })?
                }),
            (_, t) => {
                let code = u16::try_from(code).ok()?;
                let segments = usize::from(b.u16(t + 6)? / 2);
                let ends = t + 14;
                let starts = ends + 2 * segments + 2;
                let deltas = starts + 2 * segments;
                let ranges = deltas + 2 * segments;
                let s = (0..segments).find(|&s| b.u16(ends + 2 * s).is_some_and(|e| e >= code))?;
                let start = b.u16(starts + 2 * s)?;
                if code < start {
                    return None;
                }
                let delta = b.u16(deltas + 2 * s)?;
                let range = b.u16(ranges + 2 * s)?;
                if range == 0 {
                    return Some(code.wrapping_add(delta));
                }
                let at = ranges + 2 * s + usize::from(range) + 2 * usize::from(code - start);
                let glyph = b.u16(at)?;
                Some(if glyph == 0 { 0 } else { glyph.wrapping_add(delta) })
            }
        }
    }

    fn data(&self, index: u16) -> Option<(usize, usize)> {
        if index >= self.glyphs {
            return None;
        }
        let b = self.b();
        let i = usize::from(index);
        let (from, to) = if self.long_loca {
            (b.u32(self.loca + 4 * i)? as usize, b.u32(self.loca + 4 * i + 4)? as usize)
        } else {
            (
                2 * usize::from(b.u16(self.loca + 2 * i)?),
                2 * usize::from(b.u16(self.loca + 2 * i + 2)?),
            )
        };
        (to > from).then_some((self.glyf + from, self.glyf + to))
    }

    fn outline(&self, index: u16, m: [f64; 6], depth: u32, out: &mut Vec<Contour<EmPoint>>) -> Option<()> {
        let Some((at, end)) = self.data(index) else {
            return Some(());
        };
        let b = Bytes(self.bytes.get(..end)?);
        let contours = b.u16(at)?.cast_signed();
        if contours < 0 {
            return self.composite(&b, at + 10, m, depth, out);
        }
        let ends: Vec<usize> = (0..usize::try_from(contours).ok()?)
            .map(|c| b.u16(at + 10 + 2 * c).map(usize::from))
            .collect::<Option<_>>()?;
        let points = ends.last().map_or(0, |&e| e + 1);
        let instructions = at + 10 + 2 * ends.len();
        let mut p = instructions + 2 + usize::from(b.u16(instructions)?);
        let mut flags = Vec::with_capacity(points);
        while flags.len() < points {
            let flag = b.u8(p)?;
            p += 1;
            let repeat = if flag & 8 != 0 {
                p += 1;
                b.u8(p - 1)?
            } else {
                0
            };
            for _ in 0..=repeat {
                flags.push(flag);
            }
        }
        flags.truncate(points);
        let mut coordinate = |short: u8, same: u8| -> Option<Vec<i32>> {
            let mut value = 0i32;
            flags
                .iter()
                .map(|&f| {
                    if f & short != 0 {
                        let d = i32::from(b.u8(p)?);
                        p += 1;
                        value += if f & same != 0 { d } else { -d };
                    } else if f & same == 0 {
                        value += i32::from(b.u16(p)?.cast_signed());
                        p += 2;
                    }
                    Some(value)
                })
                .collect()
        };
        let xs = coordinate(2, 0x10)?;
        let ys = coordinate(4, 0x20)?;
        let mut from = 0;
        for end in ends {
            let points: Vec<(EmPoint, bool)> = (from..=end.min(points.saturating_sub(1)))
                .map(|i| {
                    let (x, y) = (f64::from(xs[i]), f64::from(ys[i]));
                    ([m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]], flags[i] & 1 != 0)
                })
                .collect();
            out.extend(contour(&points));
            from = end + 1;
        }
        Some(())
    }

    fn composite(
        &self,
        b: &Bytes<'_>,
        mut at: usize,
        m: [f64; 6],
        depth: u32,
        out: &mut Vec<Contour<EmPoint>>,
    ) -> Option<()> {
        if depth >= DEEPEST_COMPOSITE {
            return None;
        }
        let f2dot14 = |at: usize| Some(f64::from(b.u16(at)?.cast_signed()) / 16384.0);
        loop {
            let (flags, index) = (b.u16(at)?, b.u16(at + 2)?);
            at += 4;
            let (dx, dy) = if flags & 1 != 0 {
                at += 4;
                (b.u16(at - 4)?.cast_signed(), b.u16(at - 2)?.cast_signed())
            } else {
                at += 2;
                (i16::from(b.u8(at - 2)?.cast_signed()), i16::from(b.u8(at - 1)?.cast_signed()))
            };
            let (mut a, mut bb, mut c, mut d) = (1.0, 0.0, 0.0, 1.0);
            if flags & 0x08 != 0 {
                a = f2dot14(at)?;
                d = a;
                at += 2;
            } else if flags & 0x40 != 0 {
                (a, d) = (f2dot14(at)?, f2dot14(at + 2)?);
                at += 4;
            } else if flags & 0x80 != 0 {
                (a, bb, c, d) = (f2dot14(at)?, f2dot14(at + 2)?, f2dot14(at + 4)?, f2dot14(at + 6)?);
                at += 8;
            }
            // Components placed by matching points are left out: no label character has one.
            if flags & 2 != 0 {
                let (e, f) = (f64::from(dx), f64::from(dy));
                let inner = [
                    m[0] * a + m[2] * bb,
                    m[1] * a + m[3] * bb,
                    m[0] * c + m[2] * d,
                    m[1] * c + m[3] * d,
                    m[0] * e + m[2] * f + m[4],
                    m[1] * e + m[3] * f + m[5],
                ];
                self.outline(index, inner, depth + 1, out)?;
            }
            if flags & 0x20 == 0 {
                return Some(());
            }
        }
    }
}

fn contour(points: &[(EmPoint, bool)]) -> Option<Contour<EmPoint>> {
    let n = points.len();
    if n < 2 {
        return None;
    }
    let mid = |p: EmPoint, q: EmPoint| [(p[0] + q[0]) / 2.0, (p[1] + q[1]) / 2.0];
    let (start, first) = match points.iter().position(|&(_, on)| on) {
        Some(k) => (points[k].0, k + 1),
        None => (mid(points[0].0, points[1].0), 1),
    };
    let mut edges = Vec::new();
    let mut at = start;
    let mut control: Option<EmPoint> = None;
    let rest = (0..n).map(|i| points[(first + i) % n]);
    let rest: Vec<(EmPoint, bool)> = if points.iter().any(|&(_, on)| on) {
        rest.take(n - 1).collect()
    } else {
        rest.collect()
    };
    for (point, on) in rest.into_iter().chain([(start, true)]) {
        match (on, control.take()) {
            (true, Some(c)) => edges.push(Edge::Curve { control: c, to: point }),
            (true, None) if point != at => edges.push(Edge::Line(point)),
            (true, None) => continue,
            (false, Some(c)) => {
                let to = mid(c, point);
                edges.push(Edge::Curve { control: c, to });
                at = to;
                control = Some(point);
                continue;
            }
            (false, None) => {
                control = Some(point);
                continue;
            }
        }
        at = point;
    }
    (!edges.is_empty()).then_some(Contour { start, edges })
}

struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn u8(&self, at: usize) -> Option<u8> {
        self.0.get(at).copied()
    }

    fn u16(&self, at: usize) -> Option<u16> {
        Some(u16::from_be_bytes(*self.0.get(at..)?.first_chunk()?))
    }

    fn u32(&self, at: usize) -> Option<u32> {
        Some(u32::from_be_bytes(*self.0.get(at..)?.first_chunk()?))
    }
}
