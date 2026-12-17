use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use serde_json::{Value, json};

use super::{ratio, show};
use crate::read::{CUT, Quick, Recording, WHOLE, stretch::Stretch, text::percent, whose::Whose};
use crate::schema;

pub(crate) struct Instruction {
    pub text: String,
    pub bytes: u64,
    pub vector: u64,
    pub access: u64,
    reads: u64,
    writes: u64,
    pub linear: bool,
}

impl Instruction {
    pub fn feeds(&self, next: &Self) -> bool {
        self.linear && self.writes & next.reads != 0
    }
}

pub(crate) fn instructions(recording: &Recording) -> Quick<u32, Instruction> {
    let mut all = Quick::default();
    for (_, rows) in recording.reader.tables(schema::INSTRUCTIONS.kind) {
        for (i, &frame) in rows.numbers("frame").iter().enumerate() {
            all.insert(
                frame as u32,
                Instruction {
                    text: rows.texts("asm")[i].clone(),
                    bytes: rows.bytes("length")[i].into(),
                    vector: rows.numbers("vector")[i],
                    access: rows.numbers("access")[i],
                    reads: rows.numbers("reads")[i],
                    writes: rows.numbers("writes")[i],
                    linear: rows.bytes("linear")[i] != 0,
                },
            );
        }
    }
    all
}

#[derive(Default)]
struct Work {
    samples: u64,
    measured: u64,
    cycles: u64,
    instructions: u64,
    misses: [u64; 3],
    covered: [u64; 3],
    decoded: u64,
    vector: BTreeMap<u64, u64>,
    memory: u64,
    sites: Quick<u32, u64>,
    ipc: Vec<u32>,
}

impl Work {
    fn mpki(&self, at: usize) -> Option<f64> {
        ratio(self.misses[at], self.covered[at]).map(|r| r * 1000.0)
    }

    fn json(&self) -> Value {
        json!({"samples": self.samples, "counted_intervals":self.measured, "cycles": self.cycles, "instructions": self.instructions,
            "ipc": ratio(self.instructions, self.cycles), "mpki_instructions":{"cache": self.covered[0],"dtlb":self.covered[1],"branch":self.covered[2]}, "cache_mpki": self.mpki(0), "dtlb_mpki": self.mpki(1), "branch_mpki": self.mpki(2),
            "decoded_samples":self.decoded,"vector_source_bits_samples":self.vector,"memory_operand_samples":self.memory})
    }
}

fn sharing(recording: &Recording, range: &Stretch, limit: usize, out: &mut String) -> Value {
    let ops = recording.table("ops", range.from, range.to).unwrap_or_default();
    let addresses = recording.column("ops", &ops, "address");
    let flags = recording.column("ops", &ops, "flags");
    let ips = recording.column("ops", &ops, "frame");
    let mut last = Quick::default();
    let mut pairs = HashMap::new();
    let symbols = recording.symbols();
    for (i, &address) in addresses.iter().enumerate() {
        if address == 0 || address >= 1 << 63 || flags[i] & 3 == 0 {
            continue;
        }
        let (t, thread, write) = (ops.t[i], ops.stream[i], flags[i] & 2 != 0);
        let Some(&function) = symbols.frame_function.get(ips[i] as usize) else {
            continue;
        };
        let Some((when, other, writer, at, offset)) =
            last.insert(address >> 6, (t, thread, write, function, address & 63))
        else {
            continue;
        };
        if thread == other || !(write || writer) || t.saturating_sub(when) > 1_000_000 {
            continue;
        }
        let row = pairs.entry((at, function)).or_insert([0u64; 2]);
        row[0] += 1;
        row[1] += u64::from(offset != address & 63);
    }
    let mut sorted: Vec<_> = pairs.into_iter().collect();
    sorted.sort_by_key(|&(key, counts)| (std::cmp::Reverse(counts[0]), key));
    if !sorted.is_empty() {
        let _ = writeln!(
            out,
            "same 64 B line within 1 ms on different threads, at least one write · sampled candidates, not proven contention"
        );
    }
    let rows: Vec<_> = sorted
        .into_iter()
        .take(limit)
        .map(|((a, b), [count, different])| {
            let (a, b) = (symbols.short(a), symbols.short(b));
            let _ = writeln!(out, "  {count} pairs · {different} different offsets · {a} → {b}");
            json!({"first":a,"next":b,"pairs":count,"different_offsets":different})
        })
        .collect();
    json!({"tagged":ops.len(),"shared_line_candidates":rows})
}

fn topology(recording: &Recording, range: &Stretch, out: &mut String) -> Value {
    let Some(topology) = recording
        .meta
        .get("machine.topology")
        .and_then(|s| serde_json::from_str::<Vec<(u32, u32, u32)>>(s).ok())
        .filter(|list| !list.is_empty())
    else {
        return Value::Null;
    };
    let cores: HashMap<_, _> = topology
        .iter()
        .map(|&(cpu, package, core)| (cpu, (package, core)))
        .collect();
    let mut active = HashMap::new();
    let mut total = 0u64;
    let mut shared = 0u64;
    for [time, _, cpu, how] in recording.switches(range.from, range.to) {
        let Some(&core) = cores.get(&(cpu as u32)) else {
            continue;
        };
        let (last, mask) = active.entry(core).or_insert((time, Vec::new()));
        let work = time.saturating_sub((*last).max(range.from)) * mask.len() as u64;
        total += work;
        if mask.len() > 1 {
            shared += work;
        }
        *last = time;
        mask.retain(|&id| id != cpu);
        if how == u64::from(schema::SWITCH_IN) {
            mask.push(cpu);
        }
    }
    for (last, mask) in active.values() {
        let work = range.to.saturating_sub((*last).max(range.from)) * mask.len() as u64;
        total += work;
        if mask.len() > 1 {
            shared += work;
        }
    }
    if total == 0 {
        return Value::Null;
    }
    let _ = writeln!(
        out,
        "smt · {} of observed cpu time shared a physical core with another thread of this process",
        percent(shared, total)
    );
    json!({"observed_cpu_ns":total,"sibling_overlap_cpu_ns":shared})
}

pub fn report(recording: &Recording, range: &Stretch, limit: usize, out: &mut String) -> Value {
    let symbols = recording.symbols();
    let whose = Whose::of(symbols);
    let instructions = instructions(recording);
    let mut total = Work::default();
    let mut by = Quick::default();
    let mut cuts = BTreeMap::new();
    let mut torn = Quick::default();
    let mut beyond = 0u64;
    let mut has_depth = false;
    for entry in recording
        .reader
        .blocks(schema::SAMPLES.kind)
        .filter(|e| e.t1 >= range.from && e.t0 < range.to)
    {
        let Some(rows) = recording.reader.decode(entry) else {
            continue;
        };
        let [times, stacks, retired, cycles, cache, tlb, branches] =
            ["t", "stack", "instructions", "cycles", "misses", "tlb", "branch misses"].map(|key| rows.numbers(key));
        let needed = rows.numbers("needed stack bytes");
        has_depth |= !needed.is_empty();
        let (pmu, stops) = (rows.bytes("pmu"), rows.bytes("stop"));
        for (i, &time) in times.iter().enumerate() {
            if !(range.from..range.to).contains(&time) {
                continue;
            }
            let stack = stacks[i] as u32;
            let path = symbols.path(stack);
            let top = symbols.path_top[path as usize];
            let cut = top == CUT || (top > CUT && symbols.path_parent[top as usize] != WHOLE);
            let why = match stops.get(i) {
                Some(&at) => schema::STOPS.get(at as usize).copied().unwrap_or("unknown"),
                None if stack < 2 => "no stack",
                None if cut => "cut (legacy)",
                _ => "complete",
            };
            *cuts.entry(why).or_insert(0u64) += 1;
            if cut && top > CUT {
                let (samples, depth) = torn.entry(symbols.path_function[top as usize]).or_insert((0u64, 0u64));
                *samples += 1;
                if let Some(&wanted) = needed.get(i).filter(|_| stops.get(i) == Some(&1)) {
                    *depth = (*depth).max(wanted);
                    beyond += u64::from(wanted > 61440);
                }
            }
            let leaf = symbols.stack_frame.get(stack as usize).copied().filter(|_| stack >= 2);
            let function = leaf
                .and_then(|frame| symbols.frame_function.get(frame as usize).copied())
                .unwrap_or(u32::MAX);
            let row = by.entry(function).or_insert_with(Work::default);
            if let Some(frame) = leaf {
                *row.sites.entry(frame).or_insert(0u64) += 1;
            }
            let (ins, cyc) = (
                retired.get(i).copied().unwrap_or(0),
                cycles.get(i).copied().unwrap_or(0),
            );
            let mask = pmu.get(i).copied().unwrap_or(7);
            if ins > 0 && cyc >= 1000 && mask & 3 == 3 {
                row.ipc
                    .push(((u128::from(ins) * 1000 / u128::from(cyc)).min(u128::from(u32::MAX))) as u32);
            }
            for into in [row, &mut total] {
                into.samples += 1;
                if let Some(code) = leaf.and_then(|id| instructions.get(&id)) {
                    into.decoded += 1;
                    *into.vector.entry(code.vector).or_default() += 1;
                    into.memory += u64::from(code.access > 0);
                }
                if cyc == 0 || mask & 3 != 3 {
                    continue;
                }
                into.measured += 1;
                into.cycles += cyc;
                into.instructions += ins;
                for (n, column) in [cache, tlb, branches].into_iter().enumerate() {
                    if mask & (4 << n) != 0
                        && let Some(&missed) = column.get(i)
                    {
                        into.misses[n] += missed;
                        into.covered[n] += ins;
                    }
                }
            }
        }
    }
    let mut torn: Vec<_> = torn.into_iter().collect();
    torn.sort_by_key(|&(f, n)| (std::cmp::Reverse(n), f));
    let cut_sites: Vec<_> = torn
        .iter()
        .take(limit)
        .map(|&(f, (n, depth))| json!({"last_caller":symbols.short(f),"samples":n,"max_requested_stack_bytes":(depth > 0).then_some(depth)}))
        .collect();
    let _ = writeln!(
        out,
        "cpu · {} samples · {} complete stacks · {} pmu coverage · {} decoded instruction coverage",
        total.samples,
        percent(cuts.get("complete").copied().unwrap_or(0), total.samples),
        percent(total.measured, total.samples),
        percent(total.decoded, total.samples)
    );
    for (why, count) in &cuts {
        if *why != "complete" {
            let _ = writeln!(out, "  {count} {why}");
        }
    }
    if beyond > 0 {
        let _ = writeln!(out, "  {beyond} cuts needed more than the 60 KiB stack limit");
    }
    for &(f, (n, depth)) in torn.iter().take(3) {
        let detail = if depth == 0 {
            String::new()
        } else {
            format!(" · requested up to {} KiB", depth.div_ceil(1024))
        };
        let _ = writeln!(out, "  {n} cut at {}{detail}", symbols.short(f));
    }
    let _ = writeln!(
        out,
        "cpu ms/frame     ipc    p95   cache    tlb branch   sample site · misses per 1k instructions in intervals ending here · asm from file"
    );
    let mut rows: Vec<_> = by.into_iter().collect();
    rows.sort_by_key(|(key, row)| (std::cmp::Reverse(row.samples), *key));
    let mut functions = Vec::new();
    for (function, mut row) in rows.into_iter().take(limit) {
        let name = symbols.short(function);
        let ms = row.samples as f64 * recording.period() as f64 / range.count.max(1) as f64 / 1e6;
        let p95 = if row.ipc.len() >= 32 {
            let at = (row.ipc.len() - 1) * 95 / 100;
            Some(f64::from(*row.ipc.select_nth_unstable(at).1) / 1000.0)
        } else {
            None
        };
        let ipc = ratio(row.instructions, row.cycles);
        let _ = writeln!(
            out,
            "  {ms:>10.3}  {:>6} {:>6} {:>7} {:>6} {:>6}   {name}",
            show(ipc),
            show(p95),
            show(row.mpki(0)),
            show(row.mpki(1)),
            show(row.mpki(2))
        );
        let hottest = row.sites.iter().max_by_key(|&(&id,&samples)| (samples,std::cmp::Reverse(id))).and_then(|(&id,&samples)| {
            let op = instructions.get(&id)?;
            let _ = writeln!(out,"                {} · {}",percent(samples,row.samples),op.text);
            Some(json!({"asm":op.text,"rva":symbols.frame_rva[id as usize],"samples":samples,"vector_bits":op.vector,"memory_bytes":op.access}))
        });
        let mut item = row.json();
        item["function"] = json!(name);
        item["owner"] = json!(whose.of_function.get(function as usize).map(|code| code.short()));
        item["cpu_ms_per_frame"] = json!(ms);
        item["interval_ipc_p95"] = json!(p95);
        item["hottest_instruction"] = json!(hottest);
        functions.push(item);
    }
    let mut value = total.json();
    value["stacks"] = json!(cuts);
    value["cuts"] = json!(cut_sites);
    value["beyond_stack_limit"] = json!(has_depth.then_some(beyond));
    value["functions"] = json!(functions);
    value["smt"] = topology(recording, range, out);
    value["memory"] = sharing(recording, range, limit, out);
    value
}
