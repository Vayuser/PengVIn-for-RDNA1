use std::collections::BTreeSet;
use std::fmt::Write;

use pengvin_probe::facts::{Counted, Stage};
use serde_json::{Value, json};

use super::{ratio, show};
use crate::read::{
    Quick, Recording,
    gpu::{banks, card_counts, measured},
    stretch::Stretch,
    text::ms,
};

#[derive(Default)]
struct Work {
    calls: u64,
    elapsed: u64,
    deep_calls: u64,
    deep_ns: u64,
    reads: u64,
    read_ns: u64,
    writes: u64,
    write_ns: u64,
    counted: Vec<u64>,
    valid: u64,
    active_lanes: u64,
    possible_lanes: u64,
    lane_instructions: u64,
}

impl Work {
    fn deep(&mut self, ns: u64, mask: u64, counts: &[(u64, u64)]) {
        self.deep_calls += 1;
        self.deep_ns += ns;
        let valid = measured(mask);
        self.valid |= valid;
        let has = |kind: Counted| valid & (1 << kind as u8) != 0;
        if [Counted::Reads32, Counted::Reads64, Counted::Reads128, Counted::Reads256]
            .into_iter()
            .all(has)
        {
            self.reads += 1;
            self.read_ns += ns;
        }
        if [
            Counted::Writes32,
            Counted::Writes64,
            Counted::Writes128,
            Counted::Writes256,
        ]
        .into_iter()
        .all(has)
        {
            self.writes += 1;
            self.write_ns += ns;
        }
        if [Counted::ValuItems, Counted::Valu, Counted::Waves32, Counted::Waves64]
            .into_iter()
            .all(has)
        {
            let count = |kind: Counted| counts.iter().find(|&&(k, _)| k == kind as u64).map_or(0, |&(_, n)| n);
            let width = match (count(Counted::Waves32), count(Counted::Waves64)) {
                (1.., 0) => 32,
                (0, 1..) => 64,
                _ => 0,
            };
            let instructions = count(Counted::Valu);
            let possible = instructions.saturating_mul(width);
            let active = count(Counted::ValuItems);
            if possible != 0 && active <= possible {
                self.lane_instructions += instructions;
                self.active_lanes += active;
                self.possible_lanes += possible;
            }
        }
        self.counted.resize(Counted::NAMES.len(), 0);
        for &(kind, n) in counts {
            if let Some(into) = self.counted.get_mut(kind as usize) {
                *into += n;
            }
        }
    }

    fn metrics(&self, simd: u64, mhz: u64, gbps: u64, wave_limit: u64) -> Value {
        use Counted::*;
        let get = |kind| self.counted.get(kind as usize).copied().unwrap_or(0);
        let read = get(Reads32) * 32 + get(Reads64) * 64 + get(Reads128) * 128 + get(Reads256) * 256;
        let write = get(Writes32) * 32 + get(Writes64) * 64 + get(Writes128) * 128 + get(Writes256) * 256;
        let read_bw = ratio(read, self.read_ns);
        let write_bw = ratio(write, self.write_ns);
        let active = get(Busy);
        let counts = Counted::NAMES
            .iter()
            .take(self.counted.len())
            .enumerate()
            .filter(|&(at, _)| self.counted[at] > 0 || self.valid & (1 << at) != 0)
            .map(|(at, name)| (name.to_string(), json!(self.counted[at])))
            .collect::<serde_json::Map<String, Value>>();
        let peak = |bytes, measured| if measured > 0 { ratio(bytes, gbps) } else { None };
        let has = |kind: Counted| self.valid & (1 << kind as u8) != 0;
        let measured_ratio = |a, b, scale| {
            if has(a) && has(b) {
                ratio(get(a), get(b).saturating_mul(scale))
            } else {
                None
            }
        };
        let launch = if has(Items) && has(Waves32) && has(Waves64) {
            ratio(get(Items), get(Waves32) * 32 + get(Waves64) * 64)
        } else {
            None
        };
        let resident = measured_ratio(WaveCycles, Busy, simd);
        let occupancy = resident.filter(|_| wave_limit > 0).map(|n| n / wave_limit as f64);
        let utilization = has(ValuCycles)
            .then(|| ratio(get(ValuCycles), active.saturating_mul(simd)))
            .flatten();
        let cycle_floor = has(ValuCycles)
            .then(|| ratio(get(ValuCycles), simd * mhz).map(|t| t * 1000.0))
            .flatten();
        json!({"normal_ns":self.elapsed,"normal_commands":self.calls,"isolated_commands":self.deep_calls,"isolated_ns":self.deep_ns,
            "counters":counts,"read_commands":self.reads,"write_commands":self.writes,
            "l2_read_request_bytes":(self.reads>0).then_some(read),"l2_write_request_bytes":(self.writes>0).then_some(write),
            "read_ns":self.read_ns,"write_ns":self.write_ns,"l2_read_request_gb_s":read_bw,"l2_write_request_gb_s":write_bw,
            "read_if_all_dram_at_peak_ns":peak(read,self.reads),"write_if_all_dram_at_peak_ns":peak(write,self.writes),
            "launch_lane_share":launch,"valu_lane_ratio":ratio(self.active_lanes,self.possible_lanes),
            "valu_lane_instructions":self.lane_instructions,"valu_lane_coverage":has(ValuItems).then(||ratio(self.lane_instructions,get(Valu))).flatten(),
            "resident_waves_per_simd":resident,"occupancy_during_busy":occupancy,"shader_engine_busy_share":measured_ratio(SqBusy,SqCycles,1),
            "valu_busy_share":utilization,"valu_at_peak_ns":cycle_floor,"valu_per_wave":ratio(get(Valu),get(Waves)),
            "salu_per_wave":ratio(get(Salu),get(Waves)),"l0_miss_share":ratio(get(L0Misses),get(L0Requests)),"l2_miss_share":ratio(get(L2Misses),get(L2Requests))})
    }
}

fn lanes(item: &Value, out: &mut String) {
    if item["shader_engine_busy_share"].is_null()
        && item["launch_lane_share"].is_null()
        && item["valu_lane_ratio"].is_null()
    {
        return;
    }
    let percent = |key: &str| {
        item[key]
            .as_f64()
            .map_or_else(|| "-".to_owned(), |x| format!("{:.2}%", 100.0 * x))
    };
    let _ = writeln!(
        out,
        "    lanes at launch {} · active valu lanes {} ({} of instructions covered) · shader engines busy {} · {} waves/simd ({} occupancy over busy cycles)",
        percent("launch_lane_share"),
        percent("valu_lane_ratio"),
        percent("valu_lane_coverage"),
        percent("shader_engine_busy_share"),
        show(item["resident_waves_per_simd"].as_f64()),
        percent("occupancy_during_busy")
    );
}

fn overlap(spans: &Quick<u64, (u64, u64)>, recording: &Recording, out: &mut String) -> Value {
    let card = recording.card();
    let mut boundaries = Vec::with_capacity(spans.len() * 2);
    for (&id, &(start, end)) in spans {
        let Some(list) = card.lists.get(&id) else { continue };
        if list.queue == 0 || end <= start {
            continue;
        }
        boundaries.push((start, list.queue, 1i32));
        boundaries.push((end, list.queue, -1));
    }
    boundaries.sort_unstable();
    let mut active = Quick::default();
    let (mut last, mut busy, mut overlap, mut serialized) = (0, 0, 0, 0);
    for (t, queue, change) in boundaries {
        let n = active.len();
        if n > 0 {
            busy += t - last;
            serialized += (t - last) * n as u64;
        }
        if n > 1 {
            overlap += t - last;
        }
        let count = active.entry(queue).or_insert(0i32);
        *count += change;
        if *count == 0 {
            active.remove(&queue);
        }
        last = t;
    }
    let _ = writeln!(
        out,
        "stamped list envelopes · {} ms in union · {} ms on multiple queues · {} ms summed",
        ms(busy),
        ms(overlap),
        ms(serialized)
    );
    json!({"queue_union_ns":busy,"overlap_ns":overlap,"summed_queue_ns":serialized})
}

pub fn report(recording: &Recording, range: &Stretch, limit: usize, out: &mut String) -> Value {
    let card = recording.card();
    let device = recording.rows_between("silicon", 0, u64::MAX);
    let cap = |name| recording.column("silicon", &device, name).first().copied().unwrap_or(0);
    let simd = cap("units") * cap("simd");
    let (mhz, gbps) = (cap("mhz"), cap("gbps"));
    let mut native = Quick::default();
    let shaders = recording.rows_between("native", 0, u64::MAX);
    for i in 0..shaders.len() {
        let field = |name| recording.column("native", &shaders, name)[i];
        native.entry(field("state")).or_insert_with(Vec::new).push(json!({
            "stage":Stage::from_value(field("stage")).map(Stage::name), "wave":field("wave"),
            "vgprs":field("vgprs"),"sgprs":field("sgprs"),"spilled_vgprs":field("spilled_v"),"spilled_sgprs":field("spilled_s"),
            "lds_bytes":field("lds"),"scratch_bytes_per_wave":field("scratch"),"code_bytes":field("code"),
            "max_waves_per_simd":field("waves")*32/field("wave").max(1),"occupancy_ceiling":ratio(field("waves")*32,cap("waves")*field("wave"))
        }));
    }
    let masks = banks(recording);
    let counts = card_counts(recording);
    let mut frames = BTreeSet::new();
    let lock = recording.rows_between("profiling lock", 0, u64::MAX);
    let held = recording
        .column("profiling lock", &lock, "acquired")
        .first()
        .map(|&v| v != 0);
    let mut deep = BTreeSet::new();
    let mut spans = Quick::default();
    let mut by = Quick::default();
    let mut all = Work::default();
    let mut missing = 0;
    let mut other_queues = 0;
    card.commands(
        recording,
        range.from.saturating_sub(1_000_000_000),
        range.to.saturating_add(1_000_000_000),
        |cmd| {
            if !(range.first..=range.last).contains(&cmd.frame) || cmd.ended < cmd.began {
                return;
            }
            let mask = masks.get(&cmd.list);
            let isolated = mask.is_some() || cmd.isolated;
            let row = by.entry(cmd.state).or_insert_with(Work::default);
            let ns = cmd.took();
            if isolated {
                deep.insert(cmd.frame);
                let Some(&mask) = mask.filter(|_| held != Some(false)) else {
                    if crate::read::holds::family(card, cmd) == "graphics" {
                        missing += 1;
                    } else {
                        other_queues += 1;
                    }
                    return;
                };
                let values = counts.get(&(cmd.list, cmd.index)).map_or(&[][..], Vec::as_slice);
                if !values
                    .iter()
                    .any(|&(kind, value)| kind == Counted::Busy as u64 && value > 0)
                {
                    missing += 1;
                    return;
                }
                row.deep(ns, mask, values);
                all.deep(ns, mask, values);
            } else {
                if recording.steady_stamps(cmd.frame) != Some(true) {
                    return;
                }
                frames.insert(cmd.frame);
                let span = spans.entry(cmd.list).or_insert((cmd.began, cmd.ended));
                span.0 = span.0.min(cmd.began);
                span.1 = span.1.max(cmd.ended);
                for work in [row, &mut all] {
                    work.calls += 1;
                    work.elapsed += ns;
                }
            }
        },
    );
    let _ = writeln!(
        out,
        "\ngpu · {} normal frames with stamps · {} isolated · {} isolated commands without usable counters",
        frames.len(),
        deep.len(),
        missing
    );
    if other_queues > 0 {
        let _ = writeln!(
            out,
            "  {other_queues} isolated commands outside the graphics queue have timestamps only in this report"
        );
    }
    if cap("gfx12") != 0 {
        let _ = writeln!(
            out,
            "rdna 4 · {} cu · {simd} simd · driver reference {mhz} mhz, {gbps} GB/s",
            cap("units")
        );
    }
    if card.unstamped > 0 || card.unrun > 0 {
        let _ = writeln!(
            out,
            "whole recording: {} commands without room for stamps · {} lists without completion",
            card.unstamped, card.unrun
        );
    }
    if let Some(held) = held {
        let _ = writeln!(
            out,
            "{}",
            if held {
                "GPU profiling lock held; clock policy can differ from a normal run"
            } else {
                "no GPU profiling lock; do not interpret missing counters as zero"
            }
        );
    }
    let total = all.metrics(simd, mhz, gbps, cap("waves"));
    if all.deep_calls == 0 {
        let _ = writeln!(
            out,
            "no rdna 4 counter samples here; use run --profiling=full with the matching radv"
        );
    } else {
        let _ = writeln!(
            out,
            "{} isolated commands · valu busy {}% · l2 requests: read {} GB/s ({} commands) · write {} GB/s ({} commands)",
            all.deep_calls,
            show(total["valu_busy_share"].as_f64().map(|x| x * 100.0)),
            show(total["l2_read_request_gb_s"].as_f64()),
            all.reads,
            show(total["l2_write_request_gb_s"].as_f64()),
            all.writes
        );
        lanes(&total, out);
        if let Some(ideal) = total["valu_at_peak_ns"].as_f64() {
            let _ = writeln!(
                out,
                "    observed valu cycles at peak {:.2} µs · isolated commands {:.2} µs",
                ideal / 1000.0,
                all.deep_ns as f64 / 1000.0
            );
        }
        let _ = writeln!(
            out,
            "l2 requests are not physical vram traffic. caching and compression can push request rates above vram bandwidth. banks rotate across frames; do not add their times."
        );
    }
    let queues = overlap(&spans, recording, out);
    let mut sorted: Vec<_> = by
        .into_iter()
        .filter(|(state, row)| *state != 0 && row.calls + row.deep_calls > 0)
        .collect();
    sorted.sort_by_key(|(state, row)| (std::cmp::Reverse(row.elapsed), std::cmp::Reverse(row.deep_ns), *state));
    let mut states = Vec::new();
    for (state, row) in sorted.into_iter().take(limit) {
        let name = card.programs_name(state).unwrap_or_else(|| format!("state {state}"));
        let mut item = row.metrics(simd, mhz, gbps, cap("waves"));
        item["name"] = json!(name);
        item["state"] = json!(state);
        let stages = native.remove(&state).unwrap_or_default();
        let _ = writeln!(
            out,
            "  {:>7} ms/frame · {} isolated · {name}",
            ms(row.elapsed / frames.len().max(1) as u64),
            row.deep_calls
        );
        if row.deep_calls > 0 {
            let _ = writeln!(
                out,
                "    valu/wave {} · l2 requests: read {} GB/s · write {} GB/s · l2 miss {}%",
                show(item["valu_per_wave"].as_f64()),
                show(item["l2_read_request_gb_s"].as_f64()),
                show(item["l2_write_request_gb_s"].as_f64()),
                show(item["l2_miss_share"].as_f64().map(|x| x * 100.0))
            );
            lanes(&item, out);
        }
        for shader in &stages {
            let _ = writeln!(
                out,
                "    {} wave{} · {} vgpr / {} sgpr · spills {}/{} · {} B scratch · occupancy ceiling {}%",
                shader["stage"].as_str().unwrap_or("?"),
                shader["wave"],
                shader["vgprs"],
                shader["sgprs"],
                shader["spilled_vgprs"],
                shader["spilled_sgprs"],
                shader["scratch_bytes_per_wave"],
                show(shader["occupancy_ceiling"].as_f64().map(|x| 100.0 * x))
            );
        }
        item["native"] = Value::Array(stages);
        states.push(item);
    }
    let graph = super::graph::report(recording, range, &spans, limit, out);
    json!({"profiling_lock":held,"unstamped_in_run":card.unstamped,"unrun_in_run":card.unrun,"device":(!device.is_empty()).then(||json!({"rdna4":cap("gfx12")!=0,"cu":cap("units"),"simd":simd,"wave_limit_per_simd":cap("waves"),"mhz":mhz,"gb_s":gbps,"pcie_mb_s":cap("pcie_mbps"),"bus_bits":cap("bus_bits")})),
        "stamped_frames":frames.len(),"isolated_frames":deep,"missing_commands":missing,"outside_graphics":other_queues,"work":total,"states":states,"queues":queues,"dependencies":graph})
}
