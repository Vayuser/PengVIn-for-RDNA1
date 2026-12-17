use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

use pengvin_probe::facts::{Cause, PageStep, Place};
use serde_json::json;

use super::Recording;
use super::query::{self, Filter};
use super::text::{ms, percent, size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Path,
    Cause,
    Resource,
    Frame,
    Owner,
}

impl By {
    fn name(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Cause => "cause",
            Self::Resource => "resource",
            Self::Frame => "frame",
            Self::Owner => "owner",
        }
    }
}

pub struct Mem<'a> {
    pub frames: Option<(u64, u64)>,
    pub deep: bool,
    pub by: By,
    pub filters: &'a [Filter],
    pub limit: usize,
    pub json: bool,
}

pub(crate) struct Moved {
    pub at: u64,
    pub cause: String,
    pub path: String,
    what: u64,
    pub bytes: u64,
    waited: Option<u64>,
    pub stream: u32,
}

const FIELDS: &str = "path, cause, from, to, resource, frame, bytes, thread";

fn place(value: u64) -> &'static str {
    Place::from_value(value).map_or("?", Place::name)
}

pub(crate) fn moves(recording: &Recording, from: u64, to: u64) -> Vec<Moved> {
    let mut out = Vec::new();
    let get = |table: &str, rows: &super::facts::Rows, field: &str, i: usize| -> u64 {
        recording.facts.get(table).and_then(|def| def.field(field)).map_or(0, |at| rows.columns[at][i])
    };
    if let Some(rows) = recording.table("moves", from, to) {
        for i in 0..rows.len() {
            let (asked, done) = (get("moves", &rows, "asked", i), get("moves", &rows, "done", i));
            out.push(Moved {
                at: rows.t[i],
                cause: Cause::from_value(get("moves", &rows, "cause", i)).map_or("?", Cause::name).to_owned(),
                path: format!("{} → {}", place(get("moves", &rows, "from", i)), place(get("moves", &rows, "to", i))),
                what: get("moves", &rows, "what", i),
                bytes: get("moves", &rows, "bytes", i),
                waited: (asked != 0 && done >= asked).then(|| done - asked),
                stream: rows.stream[i],
            });
        }
    }
    if let Some(rows) = recording.table("pages", from, to) {
        for i in 0..rows.len() {
            let step = PageStep::from_value(get("pages", &rows, "step", i)).map_or("?", PageStep::name);
            out.push(Moved {
                at: rows.t[i],
                cause: format!("card page table: pages {step}"),
                path: match step {
                    "hidden" => "card page table → nowhere".to_owned(),
                    _ => "pool → card page table".to_owned(),
                },
                what: get("pages", &rows, "pool", i),
                bytes: get("pages", &rows, "bytes", i),
                waited: None,
                stream: rows.stream[i],
            });
        }
    }
    if let Some(rows) = recording.table("evictions", from, to) {
        for i in 0..rows.len() {
            let (from, to) = (place(get("evictions", &rows, "from", i)), place(get("evictions", &rows, "to", i)));
            let cause = if rows.stream[i] == u32::MAX { "the kernel moves a buffer, for another process" } else { "the kernel moves a buffer" };
            out.push(Moved {
                at: rows.t[i],
                cause: cause.to_owned(),
                path: format!("{from} → {to}"),
                what: get("evictions", &rows, "buffer", i),
                bytes: get("evictions", &rows, "bytes", i),
                waited: None,
                stream: rows.stream[i],
            });
        }
    }
    if let Some(rows) = recording.table("driver memory", from, to) {
        for i in 0..rows.len() {
            let made = get("driver memory", &rows, "made", i) != 0;
            let at = place(get("driver memory", &rows, "place", i));
            out.push(Moved {
                at: rows.t[i],
                cause: if made { "the driver makes memory" } else { "the driver frees memory" }.to_owned(),
                path: if made { format!("nowhere → {at}") } else { format!("{at} → nowhere") },
                what: get("driver memory", &rows, "handle", i),
                bytes: get("driver memory", &rows, "bytes", i),
                waited: None,
                stream: rows.stream[i],
            });
        }
    }
    out.sort_by_key(|moved| moved.at);
    out
}

#[derive(Default)]
struct Row {
    bytes: u64,
    count: u64,
    waits: Vec<u64>,
    frames: BTreeSet<u64>,
}

fn held(recording: &Recording, ask: &Mem<'_>, from: u64, to: u64) -> Result<String, String> {
    use pengvin_probe::facts::Owner;
    let rows = recording.table("held", from, to).filter(|rows| !rows.is_empty()).ok_or("no held bytes were recorded: a recording from before the held facts")?;
    let def = recording.facts.get("held");
    let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
    let (places, owners, bytes) = (get("place"), get("owner"), get("bytes"));
    let mut sums: HashMap<(u64, u64), u64> = HashMap::new();
    let mut samples: BTreeSet<u64> = BTreeSet::new();
    let mut last: HashMap<(u64, u64), u64> = HashMap::new();
    for i in 0..rows.len() {
        samples.insert(rows.t[i] / 1_000_000);
        *sums.entry((places[i], owners[i])).or_default() += bytes[i];
        last.insert((places[i], owners[i]), bytes[i]);
    }
    let count = owners.iter().zip(places).filter(|&(&owner, &place)| owner == Owner::Kernel as u64 && place == Place::Vram as u64).count().max(1) as u64;
    let kernel = Owner::Kernel as u64;
    let mut out = String::new();
    let mut json_rows = Vec::new();
    let _ = writeln!(out, "bytes held, averaged over {count} samples about 5 s apart: the kernel's count for the process against ours");
    for place in [Place::Vram, Place::Gtt] {
        let at = place as u64;
        let total = sums.get(&(at, kernel)).copied().unwrap_or(0) / count;
        let mut ours: Vec<(&str, u64)> = (1..Owner::NAMES.len() as u64)
            .map(|owner| (Owner::from_value(owner).map_or("?", Owner::name), sums.get(&(at, owner)).copied().unwrap_or(0) / count))
            .filter(|(_, bytes)| *bytes > 0)
            .collect();
        ours.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
        let accounted: u64 = ours.iter().map(|(_, bytes)| bytes).sum();
        let rest = total as i64 - accounted as i64;
        let parts: Vec<String> = ours.iter().take(ask.limit).map(|(owner, bytes)| format!("{} {owner}", size(*bytes))).collect();
        let sign = if rest >= 0 { "+" } else { "-" };
        let _ = writeln!(
            out,
            "  {:<5} {} = {} ours ({}) {sign} {} not accounted",
            place.name(),
            size(total),
            size(accounted),
            parts.join(" · "),
            size(rest.unsigned_abs())
        );
        json_rows.push(json!({
            "place": place.name(),
            "kernel_bytes": total,
            "ours_bytes": accounted,
            "not_accounted_bytes": rest,
            "owners": ours.iter().map(|(owner, bytes)| json!({"owner": owner, "bytes": bytes})).collect::<Vec<_>>(),
            "last_kernel_bytes": last.get(&(at, kernel)),
        }));
    }
    if ask.json {
        return Ok(format!("{}\n", json!({"by": "owner", "samples": count, "rows": json_rows})));
    }
    Ok(out)
}

pub(crate) fn lived(recording: &Recording, frame: u64) -> Option<[(Place, u64); 4]> {
    let rows = recording.table_unsorted("residency")?;
    let def = recording.facts.get("residency")?;
    let get = |name: &str| def.field(name).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
    let (frames, places, bytes) = (get("frame"), get("place"), get("bytes"));
    let mut out = [(Place::Vram, 0), (Place::Gtt, 0), (Place::Ram, 0), (Place::Nowhere, 0)];
    for i in (0..rows.len()).filter(|&i| frames[i] == frame) {
        if let Some(cell) = out.iter_mut().find(|(place, _)| *place as u64 == places[i]) {
            cell.1 += bytes[i];
        }
    }
    (out.iter().any(|&(_, bytes)| bytes > 0)).then_some(out)
}

fn residency(recording: &Recording, ask: &Mem<'_>) -> Result<String, String> {
    use pengvin_probe::facts::Binding;
    let rows = recording.table_unsorted("residency").filter(|rows| !rows.is_empty()).ok_or_else(|| {
        if recording.deep_frames().is_empty() {
            "no deep frame was recorded: --set profiling.deep_every=N, profiling.deep_slow_ms=MS, or F12 while recording".to_owned()
        } else {
            "the deep frames recorded no residency: a recording from before it".to_owned()
        }
    })?;
    let def = recording.facts.get("residency");
    let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
    let (frames, places, bounds, bytes, ranges) = (get("frame"), get("place"), get("bound"), get("bytes"), get("ranges"));
    let (first, last) = ask.frames.unwrap_or((0, u64::MAX));
    let order = [Place::Vram, Place::Gtt, Place::Ram, Place::Nowhere];
    let mut by: HashMap<u64, [(u64, u64); 4]> = HashMap::new();
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    for i in 0..rows.len() {
        if frames[i] < first || frames[i] > last {
            continue;
        }
        let Some(at) = order.iter().position(|&place| place as u64 == places[i]) else {
            continue;
        };
        seen.insert(frames[i]);
        let cell = &mut by.entry(bounds[i]).or_default()[at];
        cell.0 += bytes[i];
        cell.1 += ranges[i];
    }
    if seen.is_empty() {
        return Err("no deep frame in the frames asked".to_owned());
    }
    let count = seen.len() as u64;
    let mut sorted: Vec<(u64, [(u64, u64); 4])> = by.into_iter().collect();
    sorted.sort_by_key(|(bound, cells)| (std::cmp::Reverse(cells.iter().map(|cell| cell.0).sum::<u64>()), *bound));
    let name = |bound: u64| Binding::from_value(bound).map_or("?", Binding::name);
    if ask.json {
        let value = json!({
            "deep_frames": count,
            "rows": sorted.iter().map(|(bound, cells)| json!({
                "bound": name(*bound),
                "bytes_a_frame": cells.iter().map(|cell| cell.0).sum::<u64>() / count,
                "places": order.iter().zip(cells).map(|(place, cell)| json!({"place": place.name(), "bytes_a_frame": cell.0 / count, "ranges_a_frame": cell.1 as f64 / count as f64})).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let _ = writeln!(out, "bytes {count} deep frames bound, a frame, and where they live when the frame ends");
    let _ = writeln!(out, "{:>9} {:>7} {:>7} {:>7} {:>8}  bound", "bytes", "vram", "gtt", "ram", "nowhere");
    let mut all = [0u64; 4];
    for (bound, cells) in &sorted {
        let whole: u64 = cells.iter().map(|cell| cell.0).sum();
        for (into, cell) in all.iter_mut().zip(cells) {
            *into += cell.0;
        }
        let shares: Vec<String> = cells.iter().map(|cell| if cell.0 == 0 { "-".to_owned() } else { percent(cell.0, whole) }).collect();
        let _ = writeln!(out, "{:>9} {:>7} {:>7} {:>7} {:>8}  {}", size(whole / count), shares[0], shares[1], shares[2], shares[3], name(*bound));
    }
    let whole: u64 = all.iter().sum();
    let shares: Vec<String> = all.iter().map(|&bytes| percent(bytes, whole)).collect();
    let _ = writeln!(out, "{:>9} {:>7} {:>7} {:>7} {:>8}  all", size(whole / count), shares[0], shares[1], shares[2], shares[3]);
    let _ = writeln!(out, "vram and gtt: our pages on the card and on its ram side · ram: the title's own pages, read in place over the bus · nowhere: no memory under the address");
    Ok(out)
}

pub fn mem(recording: &Recording, ask: &Mem<'_>) -> Result<String, String> {
    if ask.deep {
        return residency(recording, ask);
    }
    if ask.by == By::Owner {
        let (from, to) = recording.window(ask.frames)?;
        return held(recording, ask, from, to);
    }
    let (from, to) = match ask.frames {
        Some((first, last)) => recording.span(first, last)?,
        None => (0, u64::MAX),
    };
    let moved = moves(recording, from, to);
    if moved.is_empty() {
        return Err("no bytes were recorded moving: a recording from before the memory facts, or the probes were off".to_owned());
    }
    let frame_of = |at: u64| -> u64 {
        let index = recording.frames.partition_point(|frame| frame.at <= at);
        recording.frames.get(index.saturating_sub(1)).map_or(0, |frame| frame.frame)
    };
    let mut rows: HashMap<String, Row> = HashMap::new();
    let mut frames: BTreeSet<u64> = BTreeSet::new();
    let mut total = 0u64;
    for moved in &moved {
        let frame = frame_of(moved.at);
        let thread = recording.thread(moved.stream);
        let get = |name: &str| -> Option<String> {
            Some(match name {
                "path" => moved.path.clone(),
                "cause" => moved.cause.clone(),
                "from" => moved.path.split(" → ").next().unwrap_or("").to_owned(),
                "to" => moved.path.split(" → ").nth(1).unwrap_or("").to_owned(),
                "resource" => format!("{:#x}", moved.what),
                "frame" => frame.to_string(),
                "bytes" => moved.bytes.to_string(),
                "thread" => thread.clone(),
                _ => return None,
            })
        };
        if !ask.filters.is_empty() && !query::holds(ask.filters, &get)? {
            continue;
        }
        frames.insert(frame);
        total += moved.bytes;
        let key = match ask.by {
            By::Path => moved.path.clone(),
            By::Cause => moved.cause.clone(),
            By::Resource => format!("{} {:#x}", moved.cause, moved.what),
            By::Frame => format!("frame {frame}"),
            By::Owner => String::new(),
        };
        let row = rows.entry(key).or_default();
        row.bytes += moved.bytes;
        row.count += 1;
        row.frames.insert(frame);
        row.waits.extend(moved.waited);
    }
    let count = frames.len().max(1) as u64;
    let mut sorted: Vec<(String, Row)> = rows.into_iter().collect();
    sorted.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then_with(|| a.0.cmp(&b.0)));
    for (_, row) in &mut sorted {
        row.waits.sort_unstable();
    }
    let p = |waits: &[u64], share: usize| waits.get((waits.len() * share / 100).min(waits.len().saturating_sub(1))).copied();
    if ask.json {
        let value = json!({
            "by": ask.by.name(),
            "frames": count,
            "bytes_a_frame": total / count,
            "rows": sorted.iter().take(ask.limit).map(|(label, row)| json!({
                ask.by.name(): label,
                "bytes_a_frame": row.bytes / count,
                "share": row.bytes as f64 / total.max(1) as f64,
                "count_a_frame": row.count as f64 / count as f64,
                "frames": row.frames.len(),
                "wait_p50_ms": p(&row.waits, 50).map(|wait| wait as f64 / 1e6),
                "wait_p99_ms": p(&row.waits, 99).map(|wait| wait as f64 / 1e6),
            })).collect::<Vec<_>>(),
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let _ = writeln!(out, "bytes {} a frame over {count} frames", size(total / count));
    let _ = writeln!(out, "{:>10} {:>7} {:>10} {:>16}  {}", "a frame", "share", "times", "asked→done p50/p99", ask.by.name());
    for (label, row) in sorted.iter().take(ask.limit) {
        let waited = match (p(&row.waits, 50), p(&row.waits, 99)) {
            (Some(middle), Some(tail)) => format!("{}/{} ms", ms(middle), ms(tail)),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "{:>10} {:>7} {:>10.1} {:>16}  {label}",
            size(row.bytes / count),
            percent(row.bytes, total),
            row.count as f64 / count as f64,
            waited
        );
    }
    if sorted.len() > ask.limit {
        let _ = writeln!(out, "{} more: -n shows them", sorted.len() - ask.limit);
    }
    let _ = writeln!(out, "fields for --where: {FIELDS}");
    Ok(out)
}
