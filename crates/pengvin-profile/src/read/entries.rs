use std::collections::HashMap;
use std::fmt::Write;

use pengvin_probe::{Boundary, SiteKind};
use serde_json::{Value, json};

use super::holds::Role;
use super::text::{grouped, ms};
use super::whose::{Code, Whose};
use super::{FrameTime, Recording, Symbols};

#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub name: String,
    pub calls: u64,
    pub took: u64,
    pub code: [u64; Code::ALL.len()],
    pub on: Vec<(Role, u64, u64)>,
}

#[derive(Default)]
pub struct View {
    pub frames: u64,
    pub title: Vec<Entry>,
    pub vulkan: Vec<Entry>,
    pub totals: Vec<(String, f64)>,
    pub exact: bool,
}

fn edges_of(recording: &Recording, symbols: &Symbols, kind: Boundary) -> (HashMap<u32, Vec<u32>>, bool) {
    let mut by: HashMap<u32, Vec<u32>> = HashMap::new();
    let framed = recording.edges.values().any(|edge| edge.frame.is_some());
    if framed {
        for (&slot, edge) in recording.edges.iter().filter(|(_, edge)| edge.kind == Some(kind)) {
            if let Some(function) = edge.frame.and_then(|frame| symbols.frame_function.get(frame as usize)).copied().filter(|&function| function != u32::MAX) {
                by.entry(function).or_default().push(slot);
            }
        }
        return (by, true);
    }
    let named: HashMap<&str, u32> = recording.edges.iter().filter(|(_, edge)| edge.kind == Some(kind)).map(|(&slot, edge)| (edge.name.as_str(), slot)).collect();
    for (function, (_, name)) in symbols.functions.iter().enumerate() {
        let shown = match kind {
            Boundary::D3d12x => crate::symbols::boundary(name),
            Boundary::Vulkan => match name.strip_prefix("radv_").or_else(|| name.strip_prefix("vk_common_")).or_else(|| name.strip_prefix("vk")) {
                Some(rest) => format!("vk.{rest}"),
                None => continue,
            },
            Boundary::Import | Boundary::Library => continue,
        };
        if let Some(&slot) = named.get(shown.as_str()) {
            by.entry(function as u32).or_default().push(slot);
        }
    }
    (by, false)
}

fn first_in(symbols: &Symbols, whose: &Whose, wanted: Code) -> Vec<u32> {
    let paths = symbols.path_parent.len();
    let mut first = vec![u32::MAX; paths];
    for path in 2..paths {
        let parent = symbols.path_parent[path] as usize;
        let above = if parent >= 2 && parent < path { first[parent] } else { u32::MAX };
        let function = symbols.path_function[path];
        first[path] = if above != u32::MAX {
            above
        } else if whose.of_function.get(function as usize) == Some(&wanted) {
            function
        } else {
            u32::MAX
        };
    }
    first
}

pub fn view(recording: &Recording, inside: &[FrameTime], roles: &[Role]) -> View {
    let (Some(first), Some(last)) = (inside.first(), inside.last()) else {
        return View::default();
    };
    let (from, to) = (first.at, last.at + last.took);
    let symbols = recording.symbols();
    let whose = Whose::of(symbols);
    let driver = first_in(symbols, &whose, Code::Driver);
    let period = recording.period();
    let role = |stream: u32| roles.get(stream as usize).copied().unwrap_or(Role::Other);
    let (title_edges, exact) = edges_of(recording, symbols, Boundary::D3d12x);
    let (import_edges, _) = edges_of(recording, symbols, Boundary::Import);
    let (library_edges, _) = edges_of(recording, symbols, Boundary::Library);
    let (vulkan_edges, _) = edges_of(recording, symbols, Boundary::Vulkan);
    let mut calls: HashMap<u64, HashMap<Role, u64>> = HashMap::new();
    for [_, stream, slot, count, _] in recording.tallied(first.frame, last.frame, None) {
        *calls.entry(slot).or_default().entry(role(stream as u32)).or_default() += count;
    }
    let mut title: HashMap<u32, Entry> = HashMap::new();
    let mut vulkan: HashMap<u32, Entry> = HashMap::new();
    let sampled = recording.sampled_by(from, to, |_, stream, path| Some((stream, path)));
    for (&(stream, path), &samples) in &sampled {
        let took = samples * period;
        let code = whose.of_path.get(path as usize).copied().unwrap_or(Code::Libs);
        let add = |into: &mut HashMap<u32, Entry>, function: u32| {
            let entry = into.entry(function).or_default();
            entry.took += took;
            entry.code[Code::ALL.iter().position(|known| *known == code).unwrap_or(0)] += took;
            match entry.on.iter_mut().find(|(known, ..)| *known == role(stream)) {
                Some((_, sum, _)) => *sum += took,
                None => entry.on.push((role(stream), took, 0)),
            }
        };
        if let Some(&function) = whose.entry.get(path as usize).filter(|&&function| function != u32::MAX) {
            add(&mut title, function);
        }
        if let Some(&function) = driver.get(path as usize).filter(|&&function| function != u32::MAX) {
            add(&mut vulkan, function);
        }
    }
    let finish = |mut found: HashMap<u32, Entry>, edges: &[&HashMap<u32, Vec<u32>>]| -> Vec<Entry> {
        for edges in edges {
            for (&function, slots) in edges.iter() {
                let mut names: Vec<String> = slots.iter().map(|&slot| recording.edge(slot)).collect();
                names.sort_unstable();
                names.dedup();
                let total: u64 = slots.iter().filter_map(|slot| calls.get(&u64::from(*slot))).flat_map(HashMap::values).sum();
                if total == 0 && !found.contains_key(&function) {
                    continue;
                }
                let entry = found.entry(function).or_default();
                entry.calls += total;
                for slot in slots {
                    for (&role, &count) in calls.get(&u64::from(*slot)).into_iter().flatten() {
                        match entry.on.iter_mut().find(|(known, ..)| *known == role) {
                            Some((.., sum)) => *sum += count,
                            None => entry.on.push((role, 0, count)),
                        }
                    }
                }
                entry.name = match names.as_slice() {
                    [only] => only.clone(),
                    [] => String::new(),
                    [one, ..] => format!("{one} and {} more names of it", names.len() - 1),
                };
            }
        }
        let mut out: Vec<Entry> = found
            .into_iter()
            .map(|(function, mut entry)| {
                if entry.name.is_empty() {
                    entry.name = symbols.short(function);
                }
                entry.on.sort_by_key(|&(role, took, count)| (std::cmp::Reverse(took.max(count)), role));
                entry
            })
            .collect();
        out.sort_by(|a, b| b.took.cmp(&a.took).then_with(|| b.calls.cmp(&a.calls)).then_with(|| a.name.cmp(&b.name)));
        out
    };
    let mut out = View { frames: inside.len() as u64, exact, ..View::default() };
    out.totals = totals(recording, from, to, inside.len() as u64);
    out.title = stubs(finish(title, &[&title_edges, &import_edges, &library_edges]), &out.totals, out.frames);
    out.vulkan = finish(vulkan, &[&vulkan_edges]);
    out
}

const STUB: &str = "our stub for ";

fn stubs(entries: Vec<Entry>, totals: &[(String, f64)], frames: u64) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut merged: Vec<(String, Entry, usize)> = Vec::new();
    for entry in entries {
        let Some(what) = entry.name.strip_prefix(STUB).and_then(|rest| rest.split(", patched in at ").next()).map(str::to_owned) else {
            out.push(entry);
            continue;
        };
        match merged.iter_mut().find(|(known, ..)| *known == what) {
            Some((_, into, places)) => {
                into.took += entry.took;
                for (sum, part) in into.code.iter_mut().zip(entry.code) {
                    *sum += part;
                }
                for (role, took, calls) in entry.on {
                    match into.on.iter_mut().find(|(known, ..)| *known == role) {
                        Some((_, sum, count)) => {
                            *sum += took;
                            *count += calls;
                        }
                        None => into.on.push((role, took, calls)),
                    }
                }
                *places += 1;
            }
            None => merged.push((what, entry, 1)),
        }
    }
    for (what, mut entry, places) in merged {
        entry.name = if places == 1 { entry.name } else { format!("our stubs for {what}, in {places} places of the title's code") };
        if let Some((_, each)) = totals.iter().find(|(name, _)| *name == what) {
            entry.calls = (each * frames as f64).round() as u64;
        }
        entry.on.sort_by_key(|&(role, took, count)| (std::cmp::Reverse(took.max(count)), role));
        out.push(entry);
    }
    out.sort_by(|a, b| b.took.cmp(&a.took).then_with(|| b.calls.cmp(&a.calls)).then_with(|| a.name.cmp(&b.name)));
    out
}

pub fn totals(recording: &Recording, from: u64, to: u64, frames: u64) -> Vec<(String, f64)> {
    let Some(rows) = recording.table("counters", 0, u64::MAX) else {
        return Vec::new();
    };
    let (sites, values) = (recording.column("counters", &rows, "site"), recording.column("counters", &rows, "value"));
    let mut seen: HashMap<u64, (Option<u64>, Option<u64>)> = HashMap::new();
    for i in 0..rows.len() {
        let total = recording.sites.get(sites[i] as usize).is_some_and(|site| site.kind == Some(SiteKind::Total));
        if !total || rows.t[i] > to {
            continue;
        }
        let known = seen.entry(sites[i]).or_default();
        if rows.t[i] <= from || known.0.is_none() {
            known.0 = Some(values[i]);
        }
        known.1 = Some(values[i]);
    }
    let mut out: Vec<(String, f64)> = seen
        .into_iter()
        .filter_map(|(site, (began, ended))| Some((recording.site(site as u32).to_owned(), ended?.saturating_sub(began?) as f64 / frames.max(1) as f64)))
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn count(value: f64) -> String {
    match value {
        v if v >= 100.0 => grouped(v.round() as u64),
        v if v >= 10.0 => format!("{v:.1}"),
        v if v > 0.0 => format!("{v:.2}"),
        _ => "0".to_owned(),
    }
}

fn where_goes(entry: &Entry) -> String {
    let mut parts: Vec<(Code, u64)> = Code::ALL.iter().copied().zip(entry.code).filter(|&(_, took)| took * 20 >= entry.took && took > 0).collect();
    parts.sort_by_key(|&(_, took)| std::cmp::Reverse(took));
    parts.iter().map(|&(code, took)| format!("{} {:.0}%", code.short(), took as f64 * 100.0 / entry.took.max(1) as f64)).collect::<Vec<_>>().join(" · ")
}

fn on(entry: &Entry) -> String {
    let whole_took: u64 = entry.on.iter().map(|&(_, took, _)| took).sum();
    let whole_calls: u64 = entry.on.iter().map(|&(.., count)| count).sum();
    let share = |took: u64, calls: u64| if whole_took > 0 { took as f64 / whole_took as f64 } else { calls as f64 / whole_calls.max(1) as f64 };
    entry
        .on
        .iter()
        .filter(|&&(_, took, calls)| share(took, calls) >= 0.1)
        .take(2)
        .map(|&(role, took, calls)| {
            let name = role.side().trim_start_matches("the title's ");
            if share(took, calls) >= 0.95 { name.to_owned() } else { format!("{name} {:.0}%", share(took, calls) * 100.0) }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn table(out: &mut String, entries: &[Entry], frames: u64, limit: usize) {
    let _ = writeln!(out, "  {:>8} {:>11} {:>8}  {:<44} on which stage's threads · whose code the time is in", "ms/frame", "calls/frame", "ns/call", "call");
    let shown: Vec<&Entry> = entries.iter().filter(|entry| entry.took > 0 || entry.calls >= frames).collect();
    for entry in shown.iter().take(limit) {
        let each = if entry.calls > 0 && entry.took > 0 { format!("{:.0}", entry.took as f64 / entry.calls as f64) } else { String::new() };
        let _ = writeln!(
            out,
            "  {:>8} {:>11} {:>8}  {:<44} {} · {}",
            ms(entry.took / frames),
            if entry.calls > 0 { count(entry.calls as f64 / frames as f64) } else { String::new() },
            each,
            entry.name,
            on(entry),
            where_goes(entry),
        );
    }
    if shown.len() > limit {
        let rest: u64 = shown[limit..].iter().map(|entry| entry.took).sum();
        let calls: u64 = shown[limit..].iter().map(|entry| entry.calls).sum();
        let _ = writeln!(out, "  {:>8} {:>11} {:>8}  {} more", ms(rest / frames), count(calls as f64 / frames as f64), "", shown.len() - limit);
    }
}

impl View {
    pub fn text(&self, limit: usize) -> String {
        let mut out = String::new();
        if self.frames == 0 {
            return out;
        }
        let frames = self.frames;
        let sum = |entries: &[Entry]| (entries.iter().map(|entry| entry.took).sum::<u64>(), entries.iter().map(|entry| entry.calls).sum::<u64>());
        let (took, calls) = sum(&self.title);
        let _ = writeln!(out, "the title's calls into us: {} ms of cpu a frame under them, {} calls a frame", ms(took / frames), count(calls as f64 / frames as f64));
        table(&mut out, &self.title, frames, limit);
        let (took, calls) = sum(&self.vulkan);
        let _ = writeln!(out, "our calls into the card's driver: {} ms of cpu a frame under them, {} calls a frame", ms(took / frames), count(calls as f64 / frames as f64));
        table(&mut out, &self.vulkan, frames, limit);
        if !self.exact {
            let _ = writeln!(out, "  this recording keeps no function for each call: calls are matched to functions by name, and imports are left out");
        }
        if !self.totals.is_empty() {
            let _ = writeln!(out, "what the runtime counts, a frame");
            for (name, each) in &self.totals {
                let _ = writeln!(out, "  {:>12}  {name}", count(*each));
            }
        }
        out
    }

    pub fn json(&self) -> Value {
        let frames = self.frames.max(1) as f64;
        let rows = |entries: &[Entry]| -> Vec<Value> {
            entries
                .iter()
                .filter(|entry| entry.took > 0 || entry.calls > 0)
                .map(|entry| {
                    json!({
                        "call": entry.name,
                        "cpu_ms_a_frame": entry.took as f64 / frames / 1e6,
                        "calls_a_frame": entry.calls as f64 / frames,
                        "ns_a_call": (entry.calls > 0).then(|| entry.took as f64 / entry.calls as f64),
                        "cpu": Code::ALL.iter().zip(entry.code).filter(|&(_, took)| took > 0).map(|(code, took)| (code.short().to_owned(), json!(took as f64 / frames / 1e6))).collect::<serde_json::Map<String, Value>>(),
                        "on": entry.on.iter().map(|&(role, took, calls)| json!({"stage": role.side(), "cpu_ms_a_frame": took as f64 / frames / 1e6, "calls_a_frame": calls as f64 / frames})).collect::<Vec<_>>(),
                    })
                })
                .collect()
        };
        json!({
            "frames": self.frames,
            "title_calls": rows(&self.title),
            "driver_calls": rows(&self.vulkan),
            "runtime_counts_a_frame": self.totals.iter().map(|(name, each)| json!({"what": name, "a_frame": each})).collect::<Vec<_>>(),
        })
    }
}
