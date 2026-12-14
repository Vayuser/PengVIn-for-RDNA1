use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::{Value, json};

use super::stretch::{self, Kind};
use super::text::{ms, percentile};
use super::{Recording, context};

struct Cell {
    frames: usize,
    mean: u64,
    mid: u64,
}

fn short(recording: &Recording) -> String {
    let run = recording.meta.get("run").cloned().unwrap_or_else(|| recording.path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default());
    run.split('-').nth(1).map_or(run.clone(), str::to_owned)
}

fn key(kind: Kind, stop: &str, name: &str) -> (u8, String) {
    match kind {
        Kind::Before => (0, name.to_owned()),
        Kind::Going => (1, format!("to {stop}")),
        Kind::At => (1, stop.to_owned()),
        Kind::After => (2, name.to_owned()),
        Kind::Whole => (3, name.to_owned()),
    }
}

pub fn compare(recordings: &[Recording], as_json: bool) -> Result<String, String> {
    if recordings.is_empty() {
        return Err("no recording to compare".to_owned());
    }
    let contexts: Vec<BTreeMap<String, String>> = recordings.iter().map(context::context).collect();
    let differing = context::differing(&contexts);
    let names: Vec<String> = recordings.iter().map(short).collect();
    let mut order: Vec<(u8, String)> = Vec::new();
    let mut cells: Vec<BTreeMap<(u8, String), Cell>> = Vec::new();
    for recording in recordings {
        let mut by = BTreeMap::new();
        for found in stretch::stretches(recording) {
            let key = key(found.kind, &found.stop, &found.name);
            let mut took: Vec<u64> = recording.frames_in(found.from, found.to).iter().filter(|frame| !recording.is_deep(frame.frame)).map(|frame| frame.took).collect();
            took.sort_unstable();
            if took.is_empty() {
                continue;
            }
            if !order.contains(&key) {
                order.push(key.clone());
            }
            by.insert(key, Cell { frames: took.len(), mean: took.iter().sum::<u64>() / took.len() as u64, mid: percentile(&took, 50) });
        }
        cells.push(by);
    }
    let same: Vec<usize> = {
        let mut groups: Vec<Vec<(&String, &String)>> = Vec::new();
        contexts
            .iter()
            .map(|context| {
                let moving: Vec<(&String, &String)> = context.iter().filter(|(key, _)| differing.iter().any(|(differs, _)| differs == *key) && !key.starts_with("profiling.") && !key.starts_with("dev.")).collect();
                match groups.iter().position(|known| *known == moving) {
                    Some(at) => at,
                    None => {
                        groups.push(moving);
                        groups.len() - 1
                    }
                }
            })
            .collect()
    };
    let mut out = String::new();
    let mut rows = Vec::new();
    let _ = writeln!(out, "{} recordings, each stretch's median frame in ms; runs told alike by their settings, commit and machine share a letter", recordings.len());
    let _ = write!(out, "  {:<34}", "");
    for (at, name) in names.iter().enumerate() {
        let _ = write!(out, " {:>9}", format!("{name} {}", (b'a' + same[at] as u8) as char));
    }
    let _ = writeln!(out, "  between runs alike");
    for key in &order {
        let _ = write!(out, "  {:<34}", key.1);
        let mut by_group: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
        let mut row = Vec::new();
        for (at, by) in cells.iter().enumerate() {
            match by.get(key) {
                Some(cell) => {
                    let _ = write!(out, " {:>9}", ms(cell.mid));
                    by_group.entry(same[at]).or_default().push(cell.mid);
                    row.push(json!({"run": names[at], "frames": cell.frames, "mean_ms": cell.mean as f64 / 1e6, "median_ms": cell.mid as f64 / 1e6}));
                }
                None => {
                    let _ = write!(out, " {:>9}", "");
                    row.push(Value::Null);
                }
            }
        }
        let noise: Vec<String> = by_group
            .iter()
            .filter(|(_, values)| values.len() > 1)
            .map(|(&group, values)| {
                let (low, high) = (values.iter().min().copied().unwrap_or(0), values.iter().max().copied().unwrap_or(0));
                format!("{} {} to {}", (b'a' + group as u8) as char, ms(low), ms(high))
            })
            .collect();
        let _ = writeln!(out, "  {}", noise.join(" · "));
        rows.push(json!({"where": key.1, "runs": row}));
    }
    if differing.is_empty() {
        let _ = writeln!(out, "nothing recorded about the runs differs: what moves between them is noise, or something no recording holds");
    } else {
        let _ = writeln!(out, "what differs between them");
        for (key, values) in &differing {
            let listed: Vec<String> = names.iter().zip(values).map(|(name, value)| format!("{name} {value}")).collect();
            let _ = writeln!(out, "  {key}: {}", listed.join(" · "));
        }
    }
    let _ = writeln!(out, "a difference between two letters counts once it is larger than the spread between runs alike, on the right");
    if as_json {
        let value = json!({
            "runs": names,
            "alike": same,
            "stretches": rows,
            "differs": differing.iter().map(|(key, values)| json!({"what": key, "values": values})).collect::<Vec<_>>(),
        });
        return Ok(format!("{value}\n"));
    }
    Ok(out)
}
