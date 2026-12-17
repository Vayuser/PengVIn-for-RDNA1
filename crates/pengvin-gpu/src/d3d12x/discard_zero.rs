//! What `dev.discard_zero = "fill" | "need"` needs beside `barriers.rs`: which discards may be zeroed through their
//! bytes, which classes of texture need no zeroing at the title's current render and output sizes
//! (`discard_classes.txt`), the poison that finds them (`dev.discard_poison`), and the tally of what the title
//! discards (`dev.discard_tally`).
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::settings::{DiscardPoison, DiscardZero};
use crate::vk::NativeImage;

/// Where an image's binding lies: `(0, start, end)` at title addresses when its memory is an identity window (there the
/// card's address is the title's, whoever owns the memory), `(memory, start, end)` as offsets in a device memory
/// of its own otherwise, `None` for a paged image. Two bindings share bytes only when `meet` says so.
pub(crate) fn host_span(image: &NativeImage) -> Option<(u64, u64, u64)> {
    if image.paged() || image.memory == 0 || image.memory_size == 0 {
        return None;
    }
    match crate::um::identity_address_of(image.memory, image.memory_offset) {
        Some(at) => Some((0, at, at.checked_add(image.memory_size)?)),
        None => Some((image.memory, image.memory_offset, image.memory_offset.checked_add(image.memory_size)?)),
    }
}

/// Whether two bindings may share bytes: unknown ones may, known ones when they lie in one space and their ranges overlap.
pub(crate) fn meet(a: Option<(u64, u64, u64)>, b: Option<(u64, u64, u64)>) -> bool {
    match (a, b) {
        (Some((sa, a0, a1)), Some((sb, b0, b1))) => sa == sb && a0 < b1 && b0 < a1,
        _ => true,
    }
}

/// `0..n` cut into runs whose members do not meet each other: a member starts the next run when it meets one of the run so far.
pub(crate) fn runs_apart(n: usize, meets: impl Fn(usize, usize) -> bool) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for k in 1..=n {
        if k == n || (start..k).any(|j| meets(j, k)) {
            out.push(start..k);
            start = k;
        }
    }
    out
}

/// The bytes `[start, end)` a discard may be zeroed through instead of a clear of its image: the range is the whole
/// image (every mip and layer), the image's binding starts at the title address `at` (`host_span` in space 0), and its
/// `host_bytes` can be handed to `vkCmdFillBuffer`.
pub(crate) fn fill_span(whole: bool, at: Option<u64>, host_bytes: u64) -> Option<(u64, u64)> {
    let at = at?;
    if !whole || host_bytes == 0 || !at.is_multiple_of(4) || !host_bytes.is_multiple_of(4) {
        return None;
    }
    Some((at, at.checked_add(host_bytes)?))
}

/// `spans` sorted, with spans that touch or overlap made one where `fits` takes the union. Fills of one value
/// need no order among themselves, so spans left apart (a union that does not fit) may overlap.
pub(crate) fn merged(mut spans: Vec<(u64, u64)>, fits: impl Fn(u64, u64) -> bool) -> Vec<(u64, u64)> {
    spans.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match out.last_mut() {
            Some(last) if start <= last.1 && (end <= last.1 || fits(last.0, end)) => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// What identifies "the same texture" across frames and runs (never its address).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Class {
    format: u32,
    extent: (u32, u32, u32),
    mips: u32,
    layers: u32,
    layout_after: u32,
}

pub(crate) fn class_of(image: &NativeImage, layout_after: u32) -> Class {
    let i = &image.desc;
    Class { format: i.dxgi_format, extent: (i.width, i.height, i.depth), mips: i.mip_levels, layers: i.array_layers, layout_after }
}

/// The divisors a side of a table row may be of the render or output size; anything else is absolute.
const DIVISORS: [u32; 8] = [1, 2, 4, 8, 16, 32, 64, 128];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Round {
    /// The division was exact where the row was tallied: floor and ceil both match elsewhere.
    Either,
    Floor,
    Ceil,
}

/// One side (width or height) of a table row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Render(u32, Round),
    Output(u32, Round),
    Absolute(u32),
}

impl Side {
    fn parse(text: &str) -> Option<Self> {
        let (round, inner) = if let Some(rest) = text.strip_prefix("floor(") {
            (Round::Floor, rest.strip_suffix(')')?)
        } else if let Some(rest) = text.strip_prefix("ceil(") {
            (Round::Ceil, rest.strip_suffix(')')?)
        } else {
            (Round::Either, text)
        };
        let (base, k) = inner.split_once('/').map_or((inner, Some(1)), |(b, k)| (b, k.parse().ok()));
        let k: u32 = k.filter(|k| DIVISORS.contains(k))?;
        match base {
            "r" => Some(Self::Render(k, round)),
            "o" => Some(Self::Output(k, round)),
            n if round == Round::Either && k == 1 => n.parse().ok().map(Self::Absolute),
            _ => None,
        }
    }

    /// The one or two lengths the side is at a render side `r` and output side `o` (0: not known, no length).
    fn at(self, r: u32, o: u32) -> [Option<u32>; 2] {
        let of = |base: u32, k: u32, round: Round| {
            if base == 0 {
                return [None, None];
            }
            let (floor, ceil) = (base / k, base.div_ceil(k));
            match round {
                Round::Either if floor != ceil => [Some(floor), Some(ceil)],
                Round::Either | Round::Floor => [Some(floor), None],
                Round::Ceil => [Some(ceil), None],
            }
        };
        match self {
            Self::Render(k, round) => of(r, k, round),
            Self::Output(k, round) => of(o, k, round),
            Self::Absolute(n) => [Some(n), None],
        }
    }

    /// `length` as a share of `base` by the table's rule, if it is one.
    fn share(length: u32, base: u32, render: bool) -> Option<Self> {
        DIVISORS.iter().find_map(|&k| {
            let (floor, ceil) = (base / k, base.div_ceil(k));
            let round = if floor == ceil && length == floor {
                Round::Either
            } else if length == floor {
                Round::Floor
            } else if length == ceil {
                Round::Ceil
            } else {
                return None;
            };
            Some(if render { Self::Render(k, round) } else { Self::Output(k, round) })
        })
    }
}

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (base, k, round) = match *self {
            Self::Absolute(n) => return write!(f, "{n}"),
            Self::Render(k, round) => ("r", k, round),
            Self::Output(k, round) => ("o", k, round),
        };
        let inner = if k == 1 { base.to_owned() } else { format!("{base}/{k}") };
        match round {
            Round::Either => f.write_str(&inner),
            Round::Floor => write!(f, "floor({inner})"),
            Round::Ceil => write!(f, "ceil({inner})"),
        }
    }
}

/// The table's rule for an extent seen at `render` and `output`: both sides shares of the render size, else both of
/// the output size, else both absolute.
fn describe((width, height): (u32, u32), render: (u32, u32), output: (u32, u32)) -> (Side, Side) {
    for (base, is_render) in [(render, true), (output, false)] {
        if let (Some(w), Some(h)) = (Side::share(width, base.0, is_render), Side::share(height, base.1, is_render)) {
            return (w, h);
        }
    }
    (Side::Absolute(width), Side::Absolute(height))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Row {
    id: u32,
    need: bool,
    format: u32,
    width: Side,
    height: Side,
    depth: u32,
    mips: u32,
    layers: u32,
    layout_after: u32,
}

/// The rows `id need dxgi width height depth mips layers layout_after ...` of a class table; `#` lines and rows that do not read are left out.
fn rows_from(text: &str) -> Vec<Row> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            Some(Row {
                id: f.first()?.parse().ok()?,
                need: *f.get(1)? != "0",
                format: f.get(2)?.parse().ok()?,
                width: Side::parse(f.get(3)?)?,
                height: Side::parse(f.get(4)?)?,
                depth: f.get(5)?.parse().ok()?,
                mips: f.get(6)?.parse().ok()?,
                layers: f.get(7)?.parse().ok()?,
                layout_after: u32::from_str_radix(f.get(8)?.trim_start_matches("0x"), 16).ok()?,
            })
        })
        .collect()
}

const PERFORMANCE: ((u32, u32), (u32, u32)) = ((1920, 1080), (3840, 2160));
const PERFORMANCE_ROWS: std::ops::RangeInclusive<u32> = 167..=245;

fn built_in() -> &'static [Row] {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(|| rows_from(include_str!("discard_classes.txt")))
}

/// The classes `rows` name at the title's render and output sizes, with their id and need. A class two rows name
/// keeps the need 1 row's, whatever their order; else the first row's. Unknown sizes name nothing.
fn resolve(rows: &[Row], render: (u32, u32), output: (u32, u32)) -> HashMap<Class, (u32, bool)> {
    let mut out: HashMap<Class, (u32, bool)> = HashMap::new();
    if render.0 == 0 || render.1 == 0 || output.0 == 0 || output.1 == 0 {
        return out;
    }
    for row in rows {
        if PERFORMANCE_ROWS.contains(&row.id) && !row.need && (render, output) != PERFORMANCE {
            continue;
        }
        for w in row.width.at(render.0, output.0).into_iter().flatten() {
            for h in row.height.at(render.1, output.1).into_iter().flatten() {
                let class = Class { format: row.format, extent: (w, h, row.depth), mips: row.mips, layers: row.layers, layout_after: row.layout_after };
                let held = out.entry(class).or_insert((row.id, row.need));
                if row.need && !held.1 {
                    *held = (row.id, true);
                }
            }
        }
    }
    out
}

/// What to do with one discard.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(crate) enum Act {
    Zero,
    /// Written with `POISON` instead of zero: a texel read before the title writes it shows.
    Poison,
    /// Not zeroed: the title is taken to write every texel it reads.
    Skip,
}

/// What a poisoned discard is cleared to: loud and finite in every format (1.0 in UNORM, the float's bits in integer ones).
pub(crate) const POISON: f32 = 4096.0;

/// The act for a class the resolved table holds at `at` (`None`: not in the table, zeroed). `each` zeroes every
/// discard, as before these modes.
fn decide(mode: DiscardZero, at: Option<(u32, bool)>, poison: &DiscardPoison) -> Act {
    if !matches!(mode, DiscardZero::Fill | DiscardZero::Need) {
        return Act::Zero;
    }
    let skipped = mode == DiscardZero::Need && at.is_some_and(|(_, need)| !need);
    let poisoned = match poison {
        DiscardPoison::None => false,
        DiscardPoison::All => true,
        DiscardPoison::Need => at.is_some_and(|(_, need)| need),
        DiscardPoison::Skipped => skipped,
        DiscardPoison::Ids(ranges) => at.is_some_and(|(id, _)| ranges.iter().any(|&(lo, hi)| lo <= id && id <= hi)),
    };
    if poisoned {
        Act::Poison
    } else if skipped {
        Act::Skip
    } else {
        Act::Zero
    }
}

fn pack(render: (u32, u32), output: (u32, u32)) -> u64 {
    let sides = [render.0, render.1, output.0, output.1];
    if sides.iter().any(|&v| v == 0 || v > 0xffff) || render.0 > output.0 || render.1 > output.1 {
        return 0;
    }
    sides.iter().fold(0, |packed, &v| (packed << 16) | u64::from(v))
}

fn unpack(v: u64) -> ((u32, u32), (u32, u32)) {
    let s = |shift: u32| ((v >> shift) & 0xffff) as u32;
    ((s(48), s(32)), (s(16), s(0)))
}

/// Each class's id and whether it needs the clear.
type Resolved = HashMap<Class, (u32, bool)>;

/// The title's upscaling sizes and the table resolved at them.
struct Extents {
    /// Render and output sizes, 16 bits each (0: unknown).
    sizes: AtomicU64,
    resolved: Mutex<Option<(u64, Arc<Resolved>)>>,
}

impl Extents {
    const fn new() -> Self {
        Self { sizes: AtomicU64::new(0), resolved: Mutex::new(None) }
    }

    fn publish(&self, render: (u32, u32), output: (u32, u32)) {
        self.sizes.store(pack(render, output), Ordering::Relaxed);
    }

    fn sizes(&self) -> ((u32, u32), (u32, u32)) {
        unpack(self.sizes.load(Ordering::Relaxed))
    }

    fn resolved(&self) -> Arc<Resolved> {
        let key = self.sizes.load(Ordering::Relaxed);
        let mut held = self.resolved.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, map)) = held.as_ref()
            && *at == key
        {
            return map.clone();
        }
        let (render, output) = unpack(key);
        let map = Arc::new(resolve(built_in(), render, output));
        let need: Vec<String> = map.iter().filter(|(_, (_, need))| *need).map(|(c, (id, _))| format!("{id}: dxgi {} {}x{}", c.format, c.extent.0, c.extent.1)).collect();
        tracing::info!(
            render = ?render,
            output = ?output,
            rows = built_in().len(),
            classes = map.len(),
            need = ?need,
            "discard classes: the table resolved at the title's sizes (a class it does not name is zeroed)"
        );
        *held = Some((key, map.clone()));
        map
    }
}

static TITLE: Extents = Extents::new();

/// The sizes of the title's upscaling, from FidelityFX's dispatch or the built-in upscaler's size query; zeros forget them.
pub fn upscaling(render: [u32; 2], output: [u32; 2]) {
    TITLE.publish((render[0], render[1]), (output[0], output[1]));
}

pub(crate) fn sizes() -> ((u32, u32), (u32, u32)) {
    TITLE.sizes()
}

fn mode() -> DiscardZero {
    crate::settings::settings().discard.zero
}

/// What `fill` and `need` do with a discard of `image` (`Zero` under `each`), and the table's row for its class.
pub(crate) fn act(image: &NativeImage, layout_after: u32) -> (Act, Option<(u32, bool)>) {
    let mode = mode();
    if !matches!(mode, DiscardZero::Fill | DiscardZero::Need) {
        return (Act::Zero, None);
    }
    let at = TITLE.resolved().get(&class_of(image, layout_after)).copied();
    (decide(mode, at, &crate::settings::settings().discard.poison), at)
}

pub(crate) fn tally_on() -> bool {
    crate::settings::settings().discard.tally
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    class: Class,
    act: Act,
    row: Option<(u32, bool)>,
    filled: bool,
}

#[derive(Default)]
struct Tally {
    /// The packed render and output sizes it counts at: it starts again when they change.
    sizes: u64,
    since: u64,
    last: u64,
    calls: u64,
    fills: u64,
    fill_bytes: u64,
    clears: u64,
    /// By key: discards and their texel bytes.
    keys: HashMap<Key, (u64, u64)>,
}

static TALLY: Mutex<Option<Tally>> = Mutex::new(None);
const EVERY: u64 = 1024;
const CLASSES_EVERY: u64 = 4096;

pub(crate) struct Seen<'a> {
    pub image: &'a NativeImage,
    pub range: (u32, u32, u32, u32),
    pub act: Act,
    pub row: Option<(u32, bool)>,
    pub filled: bool,
    pub layout_after: u32,
}

/// One title barrier call's discards (skipped ones too), as they were zeroed: `fills` byte fills of `fill_bytes`, and
/// `clears`. The counts are since the render and output sizes last changed.
pub(crate) fn seen(discards: &[Seen<'_>], fills: u64, fill_bytes: u64, clears: u64) {
    let now = crate::frame::current();
    let mut guard = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let sizes = TITLE.sizes.load(Ordering::Relaxed);
    if guard.as_ref().is_some_and(|t| t.sizes != sizes) {
        *guard = None;
    }
    let t = guard.get_or_insert_with(|| Tally { sizes, since: now, last: now, ..Tally::default() });
    t.calls += 1;
    t.fills += fills;
    t.fill_bytes += fill_bytes;
    t.clears += clears;
    for d in discards {
        let at = t.keys.entry(Key { class: class_of(d.image, d.layout_after), act: d.act, row: d.row, filled: d.filled }).or_default();
        at.0 += 1;
        at.1 += texel_bytes(d.image, d.range);
    }
    if now >= t.last + EVERY {
        let classes = (now - t.since) / CLASSES_EVERY != (t.last - t.since) / CLASSES_EVERY;
        t.last = now;
        write(t, now, classes);
    }
}

/// The bytes of the texels of `range` (first mip, mips, first layer, layers) of `image`, without the tiling's padding.
fn texel_bytes(image: &NativeImage, range: (u32, u32, u32, u32)) -> u64 {
    let (first_mip, mips, _, layers) = range;
    let block = image.format_info.block_dim.max(1);
    (first_mip..first_mip + mips)
        .map(|mip| {
            let (w, h, depth) = image.desc.mip_extent(mip);
            level_bytes((w, h, depth), block, image.format_info.element_bytes) * u64::from(layers) * u64::from(image.desc.samples.max(1))
        })
        .sum()
}

/// The bytes of one level of `extent` in a format of `block`x`block` texel blocks of `element` bytes each.
fn level_bytes((w, h, depth): (u32, u32, u32), block: u32, element: u32) -> u64 {
    u64::from(w.div_ceil(block)) * u64::from(h.div_ceil(block)) * u64::from(depth) * u64::from(element)
}

fn write(t: &Tally, now: u64, classes: bool) {
    let frames = (now - t.since).max(1) as f64;
    let mib = |b: u64| b as f64 / (1u64 << 20) as f64 / frames;
    let per = |n: u64| n as f64 / frames;
    let sum = |keep: &dyn Fn(&Key) -> bool| t.keys.iter().filter(|(k, _)| keep(k)).fold((0, 0), |a, (_, v)| (a.0 + v.0, a.1 + v.1));
    let all = sum(&|_| true);
    let skipped = sum(&|k| k.act == Act::Skip);
    let poisoned = sum(&|k| k.act == Act::Poison);
    let unlisted = sum(&|k| k.row.is_none());
    let (render, output) = sizes();
    tracing::info!(
        "discard zero tally: frames {}..{now} at render {}x{} output {}x{}: per frame {:.1} calls, {:.1} discards of {:.1} MiB of texels; skipped {:.1} ({:.1} MiB), poisoned {:.1} ({:.1} MiB), zeroed {:.1} ({:.1} MiB) by {:.1} fills of {:.1} MiB and {:.1} clears; not in the table {:.1} ({:.1} MiB)",
        t.since,
        render.0,
        render.1,
        output.0,
        output.1,
        per(t.calls),
        per(all.0),
        mib(all.1),
        per(skipped.0),
        mib(skipped.1),
        per(poisoned.0),
        mib(poisoned.1),
        per(all.0 - skipped.0 - poisoned.0),
        mib(all.1 - skipped.1 - poisoned.1),
        per(t.fills),
        mib(t.fill_bytes),
        per(t.clears),
        per(unlisted.0),
        mib(unlisted.1),
    );
    if !classes {
        return;
    }
    let mut keys: Vec<(&Key, &(u64, u64))> = t.keys.iter().collect();
    keys.sort_unstable_by_key(|(_, v)| std::cmp::Reverse(v.1));
    for (k, (n, bytes)) in keys {
        let c = &k.class;
        let (w, h) = describe((c.extent.0, c.extent.1), render, output);
        let row = k.row.map_or_else(|| "none".to_owned(), |(id, need)| format!("{id} need {}", u8::from(need)));
        tracing::info!(
            "discard zero class: row {row}, {:?}{}, dxgi {} {}x{}x{} ({w} x {h}), {} mips, {} layers, layout after {:#x}: {:.3} a frame, {:.3} MiB of texels a frame",
            k.act,
            if k.filled { " by a fill" } else { "" },
            c.format,
            c.extent.0,
            c.extent.1,
            c.extent.2,
            c.mips,
            c.layers,
            c.layout_after,
            per(*n),
            mib(*bytes),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BALANCED: ((u32, u32), (u32, u32)) = ((2258, 1270), (3840, 2160));
    const QUALITY: ((u32, u32), (u32, u32)) = ((2560, 1440), (3840, 2160));

    fn class(format: u32, (w, h): (u32, u32), mips: u32, layout_after: u32) -> Class {
        Class { format, extent: (w, h, 1), mips, layers: 1, layout_after }
    }

    /// The class that needs zeroing: R11G11B10_FLOAT at half the render size, one mip, unordered access after.
    fn radiance(render: (u32, u32)) -> Class {
        class(26, (render.0 / 2, render.1 / 2), 1, 0x3)
    }

    #[test]
    fn the_built_in_table_follows_its_rule_and_gives_back_what_was_tallied() {
        let text = include_str!("discard_classes.txt");
        let rows = rows_from(text);
        let lines = text.lines().filter(|l| !l.starts_with('#')).count();
        assert_eq!(rows.len(), lines, "every row reads");
        assert!(rows.len() > 100);
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<&str> = line.split('\t').collect();
            let row = rows_from(line)[0];
            let (render, output) = if PERFORMANCE_ROWS.contains(&row.id) { PERFORMANCE } else { BALANCED };
            let tallied: Vec<u32> = f[9].split('x').map(|v| v.parse().unwrap()).collect();
            assert_eq!((row.width, row.height), describe((tallied[0], tallied[1]), render, output), "row {} is written by the rule", row.id);
            let back = resolve(&[row], render, output);
            let want = Class { format: row.format, extent: (tallied[0], tallied[1], tallied[2]), mips: row.mips, layers: row.layers, layout_after: row.layout_after };
            assert!(back.contains_key(&want), "row {} resolves to its tallied extent", row.id);
        }
        assert_eq!(rows.iter().filter(|r| r.need).count(), 1, "one class needs zeroing");
    }

    #[test]
    fn sides_resolve_by_their_base_divisor_and_rounding() {
        let cases = [
            ("r/2", (2258, 3840), vec![1129]),
            ("r/2", (2257, 3840), vec![1128, 1129]),
            ("ceil(r/4)", (2258, 3840), vec![565]),
            ("floor(r/4)", (2258, 3840), vec![564]),
            ("ceil(r/16)", (1080, 3840), vec![68]),
            ("floor(o/32)", (1270, 2160), vec![67]),
            ("o", (1270, 2160), vec![2160]),
            ("2048", (1270, 2160), vec![2048]),
            ("r/2", (0, 2160), vec![]),
        ];
        for (text, (r, o), want) in cases {
            let side = Side::parse(text).unwrap_or_else(|| panic!("{text} reads"));
            assert_eq!(side.to_string(), text, "{text} writes back as it reads");
            assert_eq!(side.at(r, o).into_iter().flatten().collect::<Vec<_>>(), want, "{text} at render {r} output {o}");
        }
        for bad in ["r/3", "ceil(17)", "x/2", "r/2)", "ceil(r/2", ""] {
            assert_eq!(Side::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_table_maps_classes_at_each_render_size() {
        let rows = built_in();
        // (sizes, class, the row it must map to: None = not in the table)
        let cases = [
            ("balanced radiance", BALANCED, radiance(BALANCED.0), Some((13, true))),
            ("quality radiance", QUALITY, radiance(QUALITY.0), Some((13, true))),
            ("performance radiance", PERFORMANCE, radiance(PERFORMANCE.0), Some((13, true))),
            ("balanced full-size R11G11B10", BALANCED, class(26, (2258, 1270), 1, 0x3), Some((2, false))),
            ("quality full-size R11G11B10", QUALITY, class(26, (2560, 1440), 1, 0x3), Some((2, false))),
            ("performance full-size R11G11B10", PERFORMANCE, class(26, (1920, 1080), 1, 0x3), Some((2, false))),
            ("quality ceil quarter", QUALITY, class(42, (640, 360), 1, 0x3), Some((73, false))),
            ("performance ceil sixteenth", PERFORMANCE, Class { extent: (120, 68, 68), ..class(26, (0, 0), 1, 0x3) }, Some((26, false))),
            ("quality output", QUALITY, class(10, (3840, 2160), 1, 0x2), Some((0, false))),
            ("absolute at any size", PERFORMANCE, class(42, (2048, 2048), 1, 0x3), Some((11, false))),
            ("the old balanced extent at quality", QUALITY, class(10, (2258, 1270), 1, 0x3), None),
            ("aligned-up size kept absolute", QUALITY, class(42, (2560, 1440), 1, 0x2), None),
            ("unknown format", QUALITY, class(99, (1280, 720), 1, 0x3), None),
            ("unknown layout", QUALITY, class(26, (1280, 720), 1, 0x7f), None),
        ];
        for (name, (render, output), c, want) in cases {
            assert_eq!(resolve(rows, render, output).get(&c).copied(), want, "case {name}");
        }
    }

    #[test]
    fn the_class_that_needs_zeroing_wins_over_any_row_naming_it() {
        // At render 1920x1080 the radiance (960x540) is also row 61's class (R11G11B10 at a quarter of the output).
        let map = resolve(built_in(), PERFORMANCE.0, PERFORMANCE.1);
        assert_eq!(map.get(&radiance(PERFORMANCE.0)), Some(&(13, true)));
        assert_eq!(decide(DiscardZero::Need, map.get(&radiance(PERFORMANCE.0)).copied(), &DiscardPoison::None), Act::Zero);
        // Whatever the order of the rows, and at render sizes from 2/3 of 1280x720 to 3840x2160 under each output.
        let need = rows_from("0\t1\t26\tr/2\tr/2\t1\t1\t1\t0x3\n")[0];
        let other = rows_from("1\t0\t26\to/4\to/4\t1\t1\t1\t0x3\n")[0];
        let mut all = built_in().to_vec();
        all.reverse();
        for output in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            for (w, h) in [(853, 480), (1280, 720), (1706, 960), (1920, 1080), (2258, 1270), (2560, 1440), (3840, 2160)] {
                for rows in [vec![other, need], vec![need, other]] {
                    let at = resolve(&rows, (w, h), output).get(&class(26, (w / 2, h / 2), 1, 0x3)).copied();
                    assert_eq!(at.map(|a| a.1), Some(true), "render {w}x{h} output {output:?}");
                }
                for rows in [built_in().to_vec(), all.clone()] {
                    let map = resolve(&rows, (w, h), output);
                    for c in [class(26, (w / 2, h / 2), 1, 0x3), class(26, (w.div_ceil(2), h.div_ceil(2)), 1, 0x3)] {
                        assert_eq!(decide(DiscardZero::Need, map.get(&c).copied(), &DiscardPoison::None), Act::Zero, "render {w}x{h} output {output:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn need_skips_only_listed_classes_and_each_zeroes_everything() {
        let skip_row = Some((2, false));
        let need_row = Some((13, true));
        let ids = DiscardPoison::Ids(vec![(2, 2)]);
        // (mode, poison, row) -> act
        let cases = [
            (DiscardZero::Need, DiscardPoison::None, None, Act::Zero),
            (DiscardZero::Need, DiscardPoison::None, skip_row, Act::Skip),
            (DiscardZero::Need, DiscardPoison::None, need_row, Act::Zero),
            (DiscardZero::Need, DiscardPoison::Skipped, skip_row, Act::Poison),
            (DiscardZero::Need, DiscardPoison::Skipped, None, Act::Zero),
            (DiscardZero::Need, DiscardPoison::Skipped, need_row, Act::Zero),
            (DiscardZero::Need, DiscardPoison::Need, need_row, Act::Poison),
            (DiscardZero::Need, DiscardPoison::Need, skip_row, Act::Skip),
            (DiscardZero::Need, DiscardPoison::All, None, Act::Poison),
            (DiscardZero::Need, ids.clone(), skip_row, Act::Poison),
            (DiscardZero::Fill, DiscardPoison::None, skip_row, Act::Zero),
            (DiscardZero::Fill, DiscardPoison::Skipped, skip_row, Act::Zero),
            (DiscardZero::Fill, DiscardPoison::All, skip_row, Act::Poison),
        ];
        for (mode, poison, row, want) in cases {
            assert_eq!(decide(mode, row, &poison), want, "{mode:?} poison {poison} row {row:?}");
        }
        for poison in [DiscardPoison::None, DiscardPoison::Need, DiscardPoison::Skipped, DiscardPoison::All, ids] {
            for row in [None, skip_row, need_row] {
                assert_eq!(decide(DiscardZero::Each, row, &poison), Act::Zero, "each zeroes all, poison {poison} row {row:?}");
            }
        }
    }

    #[test]
    fn builtin_extent_changes_reclassify_discards_and_keep_required_radiance() {
        let extents = Extents::new();
        let act = |c: Class| decide(DiscardZero::Need, extents.resolved().get(&c).copied(), &DiscardPoison::None);
        let full = |render: (u32, u32)| class(26, render, 1, 0x3);
        assert_eq!(act(full(QUALITY.0)), Act::Zero, "nothing published yet");
        for (step, (render, output), stale) in [(0, QUALITY, BALANCED), (1, BALANCED, QUALITY), (2, QUALITY, BALANCED)] {
            extents.publish(render, output);
            assert_eq!(act(full(render)), Act::Skip, "step {step}: full-size class");
            assert_eq!(act(full(stale.0)), Act::Zero, "step {step}: the other render size's class");
            assert_eq!(act(radiance(render)), Act::Zero, "step {step}: half-resolution radiance");
            assert_eq!(act(class(99, render, 1, 0x3)), Act::Zero, "step {step}: unknown class");
        }
        let unusable = [
            ("forgotten", (0, 0), (0, 0)),
            ("no output", (2560, 1440), (0, 0)),
            ("render wider than output", (3840, 1440), (2560, 1440)),
            ("render taller than output", (2560, 2160), (3840, 1440)),
            ("past 16 bits", (2560, 1440), (0x1_0000, 2160)),
        ];
        for (name, render, output) in unusable {
            extents.publish(QUALITY.0, QUALITY.1);
            assert_eq!(act(full(QUALITY.0)), Act::Skip, "{name}: known before");
            extents.publish(render, output);
            assert!(extents.resolved().is_empty(), "{name} names no class");
        }
    }

    #[test]
    fn unknown_sizes_name_no_class() {
        for sizes in [((0, 0), (0, 0)), ((2560, 1440), (0, 0)), ((0, 1440), (3840, 2160))] {
            assert!(resolve(built_in(), sizes.0, sizes.1).is_empty(), "{sizes:?}");
        }
        assert_eq!(unpack(pack((2560, 1440), (3840, 2160))), QUALITY);
        assert_eq!(unpack(0), ((0, 0), (0, 0)));
    }

    #[test]
    fn poison_selectors_read_and_write_back() {
        let cases = [
            ("none", Some(DiscardPoison::None)),
            ("skipped", Some(DiscardPoison::Skipped)),
            ("need", Some(DiscardPoison::Need)),
            ("all", Some(DiscardPoison::All)),
            ("13", Some(DiscardPoison::Ids(vec![(13, 13)]))),
            ("3, 7,20-40", Some(DiscardPoison::Ids(vec![(3, 3), (7, 7), (20, 40)]))),
            ("40-20", None),
            ("x", None),
            ("", None),
        ];
        for (text, want) in cases {
            assert_eq!(DiscardPoison::parse(text), want, "{text}");
        }
        assert_eq!(DiscardPoison::parse("3,7,20-40").unwrap().to_string(), "3,7,20-40");
    }

    #[test]
    fn fill_span_takes_whole_images_bound_in_place() {
        let cases = [
            ("whole", true, Some(0x1000), 0x3c0000, Some((0x1000, 0x3c1000))),
            ("one mip or slice", false, Some(0x1000), 0x3c0000, None),
            ("memory of its own", true, None, 0x3c0000, None),
            ("no bytes", true, Some(0x1000), 0, None),
            ("unaligned start", true, Some(0x1002), 0x1000, None),
            ("unaligned length", true, Some(0x1000), 0x1002, None),
            ("past the end of the space", true, Some(u64::MAX - 3), 8, None),
        ];
        for (name, whole, at, bytes, want) in cases {
            assert_eq!(fill_span(whole, at, bytes), want, "case {name}");
        }
    }

    #[test]
    fn level_bytes_count_blocks_not_texels() {
        let cases = [
            ("RGBA8 4x4", (4, 4, 1), 1, 4, 64),
            ("BC1 4x4: one block", (4, 4, 1), 4, 8, 8),
            ("BC7 5x5: four partial blocks", (5, 5, 1), 4, 16, 64),
            ("BC7 1x1 mip: one block", (1, 1, 1), 4, 16, 16),
            ("3D R32 2x2x3", (2, 2, 3), 1, 4, 48),
        ];
        for (name, extent, block, element, want) in cases {
            assert_eq!(level_bytes(extent, block, element), want, "case {name}");
        }
    }

    #[test]
    fn merged_joins_spans_that_touch_or_overlap() {
        let any = |_: u64, _: u64| true;
        let small = |start: u64, end: u64| end - start <= 15;
        type Spans = Vec<(u64, u64)>;
        type SpanCase<'a> = (&'a str, Spans, &'a dyn Fn(u64, u64) -> bool, Spans);
        let cases: [SpanCase<'_>; 5] = [
            ("touching, out of order", vec![(30, 40), (10, 20), (20, 30)], &any, vec![(10, 40)]),
            ("a gap of one byte", vec![(10, 20), (21, 30)], &any, vec![(10, 20), (21, 30)]),
            ("the same span twice", vec![(10, 20), (10, 20)], &any, vec![(10, 20)]),
            ("a union that does not fit", vec![(10, 20), (20, 30)], &small, vec![(10, 20), (20, 30)]),
            ("an inner span and a union that fits", vec![(10, 20), (12, 18), (20, 25)], &small, vec![(10, 25)]),
        ];
        for (name, spans, fits, want) in cases {
            assert_eq!(merged(spans, fits), want, "case {name}");
        }
        // Every input byte is in the output and no byte outside the inputs is.
        let spans = vec![(5u64, 9u64), (0, 3), (8, 12), (12, 13), (20, 22)];
        let out = merged(spans.clone(), any);
        for b in 0..30u64 {
            let inside = |s: &[(u64, u64)]| s.iter().any(|&(a, e)| a <= b && b < e);
            assert_eq!(inside(&spans), inside(&out), "byte {b}");
        }
    }

    #[test]
    fn runs_apart_keep_members_that_may_share_bytes_in_different_runs() {
        let s: &[Option<(u64, u64, u64)>] = &[Some((0, 0, 4)), Some((0, 2, 6)), Some((0, 6, 8)), None, Some((1, 0, 4)), Some((0, 7, 9)), Some((1, 3, 5)), Some((0, 4, 6))];
        let runs = runs_apart(s.len(), |j, k| meet(s[j], s[k]));
        assert_eq!(runs.iter().flat_map(|r| r.clone()).collect::<Vec<_>>(), (0..s.len()).collect::<Vec<_>>(), "every member once, in order");
        for r in &runs {
            for j in r.clone() {
                for k in j + 1..r.end {
                    assert!(!meet(s[j], s[k]), "{j} and {k} in one run");
                }
            }
        }
        assert!(!meet(Some((0, 10, 20)), Some((0, 20, 30))), "touching ends share no byte");
        assert!(!meet(Some((0, 10, 20)), Some((7, 10, 20))), "a title address and an offset in a memory of our own");
    }
}
