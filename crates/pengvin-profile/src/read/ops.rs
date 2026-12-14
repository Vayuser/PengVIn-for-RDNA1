use std::collections::HashMap;
use std::fmt::Write;

use serde_json::json;

use super::Recording;
use super::cpu::Cpu;
use super::text::percent;

const LOAD: u64 = 1 << 0;
const STORE: u64 = 1 << 1;
const L1_TLB_MISS: u64 = 1 << 2;
const L2_TLB_MISS: u64 = 1 << 3;
const L1_MISS: u64 = 1 << 7;
const L2_MISS: u64 = 1 << 20;

#[derive(Default)]
struct Row {
    ops: u64,
    retire: u64,
    loads: u64,
    stores: u64,
    l1: u64,
    l2: u64,
    tlb: u64,
    latency: u64,
    timed: u64,
}

pub fn ops(recording: &Recording, cpu: &Cpu<'_>) -> Result<String, String> {
    let (from, to) = recording.window(cpu.frames)?;
    let mask = recording.streams(cpu.thread)?;
    let Some(rows) = recording.table("ops", from, to).filter(|rows| !rows.is_empty()) else {
        return Err("no tagged instructions were recorded: run with --set profiling.ops=true, on an AMD processor, with the kernel helper".to_owned());
    };
    let def = recording.facts.get("ops");
    let get = |name: &str| def.and_then(|def| def.field(name)).and_then(|at| rows.columns.get(at)).map_or(&[][..], Vec::as_slice);
    let (frames, retires, latencies, flags) = (get("frame"), get("retire"), get("latency"), get("flags"));
    let symbols = recording.symbols();
    let mut by: HashMap<u32, Row> = HashMap::new();
    let mut total = 0;
    for i in 0..rows.len() {
        if !mask.as_ref().is_none_or(|mask| mask.get(rows.stream[i] as usize).copied().unwrap_or(false)) {
            continue;
        }
        let function = symbols.frame_function.get(frames[i] as usize).copied().unwrap_or(u32::MAX);
        let row = by.entry(function).or_default();
        let flag = flags[i];
        row.ops += 1;
        row.retire += retires[i];
        row.loads += u64::from(flag & LOAD != 0);
        row.stores += u64::from(flag & STORE != 0);
        row.l1 += u64::from(flag & LOAD != 0 && flag & L1_MISS != 0);
        row.l2 += u64::from(flag & LOAD != 0 && flag & L2_MISS != 0);
        row.tlb += u64::from(flag & (L1_TLB_MISS | L2_TLB_MISS) != 0);
        if flag & L1_MISS != 0 && latencies[i] > 0 {
            row.latency += latencies[i];
            row.timed += 1;
        }
        total += 1;
    }
    let name = |function: u32| if function == u32::MAX { "?".to_owned() } else { symbols.short(function) };
    let mut sorted: Vec<(u32, Row)> = by.into_iter().collect();
    sorted.sort_by_key(|(function, row)| (std::cmp::Reverse(row.ops), *function));
    let rate = |part: u64, whole: u64| if whole == 0 { 0.0 } else { part as f64 * 100.0 / whole as f64 };
    if cpu.json {
        let value = json!({
            "by": "ops",
            "ops": total,
            "rows": sorted.iter().take(cpu.limit).map(|(function, row)| json!({
                "function": name(*function),
                "ops": row.ops,
                "retire_cycles": row.retire as f64 / row.ops.max(1) as f64,
                "loads": row.loads,
                "stores": row.stores,
                "l1_miss_share": rate(row.l1, row.loads) / 100.0,
                "l2_miss_share": rate(row.l2, row.loads) / 100.0,
                "tlb_miss_share": rate(row.tlb, row.loads + row.stores) / 100.0,
                "miss_latency_cycles": (row.timed > 0).then(|| row.latency as f64 / row.timed as f64),
            })).collect::<Vec<_>>(),
        });
        return Ok(format!("{value}\n"));
    }
    let mut out = String::new();
    let _ = writeln!(out, "{total} instructions the processor tagged and followed to retirement, by function");
    let _ = writeln!(out, "{:>7} {:>7} {:>8} {:>6} {:>7} {:>7} {:>6} {:>8}  function", "ops", "share", "retire c", "loads", "L1 miss", "L2 miss", "tlb", "miss c");
    for (function, row) in sorted.iter().take(cpu.limit) {
        let latency = if row.timed > 0 { format!("{:.0}", row.latency as f64 / row.timed as f64) } else { String::new() };
        let _ = writeln!(
            out,
            "{:>7} {:>7} {:>8.0} {:>6} {:>6.1}% {:>6.1}% {:>5.1}% {:>8}  {}",
            row.ops,
            percent(row.ops, total),
            row.retire as f64 / row.ops.max(1) as f64,
            row.loads,
            rate(row.l1, row.loads),
            rate(row.l2, row.loads),
            rate(row.tlb, row.loads + row.stores),
            latency,
            name(*function)
        );
    }
    if sorted.len() > cpu.limit {
        let _ = writeln!(out, "{} more: -n shows them", sorted.len() - cpu.limit);
    }
    let _ = writeln!(out, "retire c: cycles from tag to retire · L1/L2 miss: of the loads · tlb: loads and stores that missed it · miss c: cycles a load that missed took");
    Ok(out)
}
