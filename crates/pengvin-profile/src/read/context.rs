use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::Value;

use super::Recording;
use super::text::length;

const NAME_CONTEXT: u64 = 16 + pengvin_probe::NAME_CONTEXT as u64;
const MOVES: [&str; 24] = [
    "display.output",
    "display.render_scale",
    // Recordings from before display.upscaler have this one instead.
    "display.fsr4",
    "display.upscaler",
    "display.upscaler_quality",
    "display.frame_generation",
    "display.vsync",
    "display.frame_interval",
    "display.fullscreen",
    "display.hdr",
    "display.hud",
    "display.perf_hud",
    "title.affinity",
    "title.console",
    "driver.vulkan",
    "driver.env",
    "run.rest",
    "audio.mute",
    "dev.present_limit",
    "dev.kept_mb",
    "dev.script.route",
    "dev.script.spin",
    "dev.script.aim",
    "dev.portable",
];

fn flatten(prefix: &str, value: &Value, out: &mut BTreeMap<String, String>) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, value) in map {
                let name = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
                flatten(&name, value, out);
            }
        }
        Value::String(text) => {
            out.insert(prefix.to_owned(), text.clone());
        }
        Value::Null => {}
        other => {
            out.insert(prefix.to_owned(), other.to_string());
        }
    }
}

pub fn context(recording: &Recording) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let settings = recording.meta.get("settings").and_then(|text| serde_json::from_str::<Value>(text).ok()).or_else(|| {
        let beside = std::fs::read_to_string(recording.path.with_extension("json")).ok()?;
        serde_json::from_str::<Value>(&beside).ok()?.get("settings").cloned()
    });
    if let Some(settings) = settings {
        flatten("", &settings, &mut out);
    }
    if let Some(rows) = recording.table_unsorted("profiling lock")
        && let Some(&held) = recording.column("profiling lock", &rows, "acquired").first()
    {
        out.insert("profiling.gpu_lock".to_owned(), (held != 0).to_string());
    }
    for (key, value) in &recording.meta {
        if key.starts_with("machine.") || ["commit", "driver", "build"].contains(&key.as_str()) {
            out.insert(key.clone(), value.clone());
        }
    }
    for ((space, _), text) in &recording.names {
        if *space == NAME_CONTEXT
            && let Some((key, value)) = text.split_once('=')
        {
            out.insert(format!("machine.{key}"), value.to_owned());
        }
    }
    out
}

fn set(value: &str) -> bool {
    !["", "false", "off", "{}", "[]", "0", "0.0"].contains(&value)
}

fn shown(context: &BTreeMap<String, String>, keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for key in keys {
        let nested: Vec<String> = context.iter().filter(|(name, value)| set(value) && (name.as_str() == *key || name.starts_with(&format!("{key}.")))).map(|(name, value)| {
            let short = name.rsplit('.').next().unwrap_or(name);
            let leaf = name.strip_prefix(&format!("{key}.")).unwrap_or(short);
            if name.as_str() == *key { format!("{short} {value}") } else { format!("{} {leaf}={value}", key.rsplit('.').next().unwrap_or(key)) }
        }).collect();
        out.extend(nested);
    }
    out
}

pub fn header(recording: &Recording) -> String {
    let context = context(recording);
    let get = |key: &str| context.get(key).map(String::as_str).filter(|value| !value.is_empty());
    let mut out = String::new();
    let run = recording.meta.get("run").map_or("?", String::as_str);
    let frames = recording.frames.len();
    let _ = writeln!(out, "run {run} · commit {} · {frames} frames in {}", get("commit").unwrap_or("?"), length(recording.ended));
    let mut machine = Vec::new();
    if let Some(cpu) = get("machine.cpu") {
        machine.push(match get("machine.threads") {
            Some(threads) => format!("{cpu}, {threads} threads"),
            None => cpu.to_owned(),
        });
    }
    if let Some(memory) = get("machine.memory_mb").and_then(|mb| mb.parse::<u64>().ok()) {
        machine.push(format!("{:.0} GB of ram", memory as f64 / 1024.0));
    }
    if let Some(kernel) = get("machine.kernel") {
        machine.push(format!("kernel {kernel}"));
    }
    if let Some(huge) = get("machine.huge_pages") {
        machine.push(format!("huge pages {huge}"));
    }
    if let Some(governor) = get("machine.governor") {
        machine.push(format!("governor {governor}"));
    }
    if !machine.is_empty() {
        let _ = writeln!(out, "machine   {}", machine.join(" · "));
    }
    let mut card = Vec::new();
    if let Some(name) = get("machine.card").or(get("machine.cards")) {
        card.push(name.to_owned());
    }
    if let Some(version) = get("machine.driver version") {
        card.push(format!("driver {version}"));
    }
    if let Some(driver) = get("driver") {
        card.push(driver.to_ascii_lowercase());
    }
    if !card.is_empty() {
        let _ = writeln!(out, "card      {}", card.join(" · "));
    }
    let settings = shown(&context, &MOVES);
    if !settings.is_empty() {
        let _ = writeln!(out, "settings  {}", settings.join(" · "));
    }
    let profiling: Vec<String> = context.iter().filter(|(name, value)| name.starts_with("profiling.") && set(value)).map(|(name, value)| format!("{} {value}", name.trim_start_matches("profiling."))).collect();
    if !profiling.is_empty() {
        let _ = writeln!(out, "profiler  {}", profiling.join(" · "));
    }
    out
}

pub fn differing(contexts: &[BTreeMap<String, String>]) -> Vec<(String, Vec<String>)> {
    let mut keys: Vec<&String> = contexts.iter().flat_map(BTreeMap::keys).collect();
    keys.sort_unstable();
    keys.dedup();
    keys.into_iter()
        .filter(|key| !key.starts_with("paths.logs") && key.as_str() != "build")
        .filter_map(|key| {
            let values: Vec<String> = contexts.iter().map(|context| context.get(key).cloned().unwrap_or_else(|| "-".to_owned())).collect();
            values.windows(2).any(|pair| pair[0] != pair[1]).then(|| (key.clone(), values))
        })
        .collect()
}
