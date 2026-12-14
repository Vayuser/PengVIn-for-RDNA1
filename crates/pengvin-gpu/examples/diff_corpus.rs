use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use pengvin_gpu::vk::harness::{Runner, Scattered};
use pengvin_gpu::vk::{VkBufferAlloc, VkContext};
use pengvin_shader::gfx10::exec::{OPAQUE, Program, Trap, Wave};
use pengvin_shader::gfx10::{Fields, Operand};
use pengvin_shader::harness::generate::{self, BACKGROUND, Outcome, Ready, SLICE, SPAN, Seed, WINDOW};
use pengvin_shader::harness::{Finding, Layout, existing, Mode, PUSH_BUDGET, PUSH_COUNT, PUSH_DWORDS, PUSH_FROM, PUSH_HIGH, PUSH_IN, PUSH_LOW, PUSH_OUT, PUSH_TRACE, PUSH_TRASH, Record, Severity, compare_memory, corpus, first_divergence, writers};
use pengvin_shader::{HostGfx, ShaderStage, translate_gfx10_to_spirv};

const SLOTS: usize = 64;
const CASES: usize = SLOTS - 1;
const INPUT_BYTES: usize = 6 << 20;
const OUTPUT_BYTES: usize = 12 << 20;
const TRACE_BYTES: usize = 16 << 20;
const STEPS: u64 = 60_000;

struct Worker {
    window: Scattered,
    input: VkBufferAlloc,
    output: VkBufferAlloc,
    trace: VkBufferAlloc,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Row {
    name: String,
    verdict: &'static str,
    waves: usize,
    covered: usize,
    insts: usize,
    detail: String,
    key: String,
    strays_past_opaque: usize,
    forms: Vec<String>,
}

const STRAYS_PAST_OPAQUE: &str = "strays past opaque control";
const VERDICTS: &[&str] = &[
    "undecoded", "refused", "no input", "dry", "unbuilt", "differs", "approximate", "unverifiable", "matches", STRAYS_PAST_OPAQUE,
    "started",
];

impl Row {
    fn finish_without_exact_findings(&mut self, soft: usize, all_opaque: bool) {
        (self.verdict, self.detail) = if self.strays_past_opaque > 0 {
            (STRAYS_PAST_OPAQUE, format!("{} lanes strayed at instructions the reference did not reach", self.strays_past_opaque))
        } else if soft > 0 {
            ("approximate", format!("{soft} values past the tolerance"))
        } else if all_opaque {
            ("unverifiable", "every run branches on a value the reference cannot know".into())
        } else {
            ("matches", String::new())
        };
    }
}

fn journal_field(field: &str) -> String {
    field.replace('\\', "\\\\").replace('\t', "\\t").replace('\r', "\\r").replace('\n', "\\n")
}

fn parse_field(field: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next()? {
                '\\' => '\\',
                't' => '\t',
                'r' => '\r',
                'n' => '\n',
                _ => return None,
            },
            c => c,
        });
    }
    Some(out)
}

fn journal_row(line: &str) -> Option<(blake3::Hash, Row)> {
    let mut fields = line.split('\t');
    let fingerprint = blake3::Hash::from_hex(fields.next()?).ok()?;
    let name = parse_field(fields.next()?)?;
    let verdict = fields.next()?;
    let row = Row {
        name,
        verdict: VERDICTS.iter().copied().find(|&known| known == verdict)?,
        waves: fields.next()?.parse().ok()?,
        covered: fields.next()?.parse().ok()?,
        insts: fields.next()?.parse().ok()?,
        key: parse_field(fields.next()?)?,
        detail: parse_field(fields.next()?)?,
        // Journals from before this counter have eight fields.
        strays_past_opaque: fields.next().unwrap_or("0").parse().ok()?,
        forms: fields.next().map(|f| parse_field(f).map(|f| f.split(';').filter(|s| !s.is_empty()).map(str::to_owned).collect())).unwrap_or(Some(Vec::new()))?,
    };
    fields.next().is_none().then_some((fingerprint, row))
}

fn append_row(file: &mut File, fingerprint: blake3::Hash, row: &Row) -> io::Result<()> {
    writeln!(file, "{fingerprint}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", journal_field(&row.name), row.verdict, row.waves,
        row.covered, row.insts, journal_field(&row.key), journal_field(&row.detail), row.strays_past_opaque, journal_field(&row.forms.join(";")))
}

fn append_start(file: &mut File, fingerprint: blake3::Hash, name: &str) -> io::Result<()> {
    writeln!(file, "{fingerprint}\t{}\tstarted\t0\t0\t0\t\t\t0", journal_field(name))?;
    // The marker must survive a reboot before the worker dispatches this program.
    file.sync_data()
}

fn write_report(mut out: impl Write, rows: &[Row]) -> io::Result<()> {
    for r in rows {
        writeln!(out, "{}\t{}\t{}\t{}\t{}\t{}", r.name, r.verdict, r.waves, r.covered, r.insts, r.detail)?;
    }
    Ok(())
}

fn write_forms(mut out: impl Write, rows: &[Row]) -> io::Result<()> {
    let mut by_form: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let compared = |r: &Row| matches!(r.verdict, "matches" | "approximate" | "differs" | STRAYS_PAST_OPAQUE);
    for r in rows.iter().filter(|r| compared(r)) {
        let agreed = matches!(r.verdict, "matches" | "approximate");
        for form in &r.forms {
            let entry = by_form.entry(form).or_default();
            entry.0 += 1;
            entry.1 += usize::from(agreed);
        }
    }
    let unlisted = rows.iter().filter(|r| compared(r) && r.forms.is_empty()).count();
    writeln!(out, "# programs compared that reached the form, of them programs that agreed; {unlisted} compared programs came from a journal without forms")?;
    let mut lines: Vec<_> = by_form.into_iter().collect();
    lines.sort_by_key(|(form, (reached, _))| (Reverse(*reached), *form));
    for (form, (reached, agreed)) in lines {
        writeln!(out, "{reached}\t{agreed}\t{form}")?;
    }
    Ok(())
}

fn compatible_header(previous: &str, expected: &str) -> bool {
    if previous == expected {
        return true;
    }
    // Earlier v1 journals recorded a worker count before the host field.
    let Some((settings, host)) = previous.split_once(" host=") else { return false };
    let Some((settings, threads)) = settings.rsplit_once(" threads=") else { return false };
    threads.parse::<usize>().is_ok()
        && expected.strip_prefix(settings).and_then(|rest| rest.strip_prefix(" host=")) == Some(host)
}

fn open_journal(path: &Path, header: &str) -> io::Result<(File, Vec<(blake3::Hash, Row)>)> {
    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)?;
    let complete = contents.iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1);
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let text = std::str::from_utf8(&contents[..complete]).map_err(|e| invalid(format!("journal is not UTF-8: {e}")))?;
    let mut lines = text.lines();
    let mut rows = Vec::new();
    match lines.next() {
        Some(previous) if compatible_header(previous, header) => {
            let mut in_flight = HashMap::<blake3::Hash, Row>::new();
            for (index, line) in lines.enumerate() {
                let bad_row = || invalid(format!("invalid journal row at line {}", index + 2));
                let (fingerprint, row) = journal_row(line).ok_or_else(bad_row)?;
                if row.verdict == "started" {
                    if in_flight.insert(fingerprint, row).is_some() {
                        return Err(bad_row());
                    }
                } else {
                    if in_flight.remove(&fingerprint).is_some_and(|start| start.name != row.name) {
                        return Err(bad_row());
                    }
                    rows.push((fingerprint, row));
                }
            }
            let mut lost: Vec<_> = in_flight.into_iter().map(|(fingerprint, mut row)| {
                row.verdict = "lost";
                row.detail = "the previous run ended before recording a result".into();
                (fingerprint, row)
            }).collect();
            lost.sort_unstable_by(|a, b| a.1.name.cmp(&b.1.name));
            rows.extend(lost);
        }
        None if header.as_bytes().starts_with(&contents) => (),
        _ => return Err(invalid(format!("incompatible journal header; expected {header:?}. Use the original settings or a new --journal file"))),
    }
    if complete < contents.len() {
        file.set_len(complete as u64)?;
        file.seek(SeekFrom::Start(complete as u64))?;
    }
    if complete == 0 {
        writeln!(file, "{header}")?;
    }
    Ok((file, rows))
}

fn distinct_outputs(journal: &Path, report: &Path) -> io::Result<()> {
    let resolved = |path: &Path| {
        path.canonicalize().or_else(|err| {
            if err.kind() != io::ErrorKind::NotFound {
                return Err(err);
            }
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            Ok(parent.canonicalize()?.join(path.file_name().ok_or_else(|| io::Error::other("missing file name"))?))
        })
    };
    let same = journal == report || resolved(journal)? == resolved(report)?;
    let same = same || {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(journal).ok().zip(std::fs::metadata(report).ok())
            .is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()))
    };
    if same {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "--journal and --report must name different files"));
    }
    Ok(())
}

fn stage_fingerprint(stage: &corpus::Stage) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(&(stage.code.len() as u64).to_le_bytes());
    hash.update(&stage.code);
    write!(&mut hash, "{:?}", stage.options).expect("hash stage options");
    hash.finalize()
}

fn resume(history: Vec<(blake3::Hash, Row)>, dump: &Path) -> Result<(HashSet<blake3::Hash>, Vec<Row>), String> {
    let mut seen = HashSet::with_capacity(history.len());
    let mut rows = Vec::with_capacity(history.len());
    for (fingerprint, row) in history {
        let stage = row.name.rsplit_once('/').and_then(|(pso, label)| {
            let name = Path::new(pso);
            (name.file_name() == Some(name.as_os_str())).then(|| corpus::stages(&dump.join(name)))?
                .into_iter().find(|stage| stage.label == label)
        });
        if !stage.is_some_and(|stage| stage_fingerprint(&stage) == fingerprint) {
            return Err(format!("journal stage {} is missing or has changed; use a new --journal file", row.name));
        }
        if !seen.insert(fingerprint) {
            return Err(format!("journal contains more than one result for the program at {}", row.name));
        }
        rows.push(row);
    }
    Ok((seen, rows))
}

fn words(buffer: &VkBufferAlloc, dwords: usize) -> &[u32] {
    unsafe { std::slice::from_raw_parts(buffer.mapped.cast::<u32>(), dwords) }
}

fn words_mut(buffer: &mut VkBufferAlloc, dwords: usize) -> &mut [u32] {
    unsafe { std::slice::from_raw_parts_mut(buffer.mapped.cast::<u32>(), dwords) }
}

struct Options {
    seeds: usize,
    rounds: usize,
    host: HostGfx,
    verbose: bool,
    dry: bool,
    cross: bool,
    view: Option<usize>,
}

impl Options {
    fn journal_header(&self, dump: &Path, device: (u32, u32)) -> String {
        format!("diff_corpus-v1 dry={} seeds={} rounds={} host={:?} device={:04x}:{:04x} dump={dump:?}",
            self.dry, self.seeds, self.rounds, self.host, device.0, device.1)
    }
}

fn cases(program: &Program, layout: &Layout, stage: &corpus::Stage, base: u64, o: &Options) -> (Vec<Ready>, Vec<bool>, Option<Trap>) {
    let full = stage.options.stage != ShaderStage::Pixel && !(stage.options.stage == ShaderStage::Compute && stage.options.dispatch_threads);
    let lds = if stage.options.lds_bytes > 0 { stage.options.lds_bytes as usize } else { 65_536 };
    let mut pool: Vec<Ready> = Vec::new();
    let mut covered = vec![false; program.insts.len()];
    let mut refused = None;
    let cap = CASES.min(INPUT_BYTES / (4 * layout.in_dwords().max(1))).min(OUTPUT_BYTES / (4 * layout.out_dwords())).max(1);
    let mut attempt = |seed: Seed, pool: &mut Vec<Ready>, always: bool| {
        if pool.len() >= cap {
            return;
        }
        let slot = pool.len() as u64;
        match generate::run(program, layout, seed, base + slot * SPAN, lds, STEPS) {
            Outcome::Ready(r) => {
                let fresh = r.fx.covered.iter().zip(&covered).any(|(c, old)| *c && !*old);
                if fresh || always {
                    for (k, c) in r.fx.covered.iter().enumerate() {
                        covered[k] |= *c;
                    }
                    pool.push(*r);
                }
            }
            Outcome::Rejected(trap) => {
                refused.get_or_insert(trap);
            }
        }
    };
    for k in 0..o.seeds as u32 {
        attempt(Seed::new(k.wrapping_mul(0x9E37_79B9) ^ 0x51F1_5EED, program.lanes(), full || k == 0), &mut pool, true);
    }
    for round in 0..o.rounds {
        if pool.is_empty() || pool.len() >= cap {
            break;
        }
        let parent = &pool[round % pool.len()];
        let mut child = parent.seed.mutate(layout, &parent.touched, round as u32);
        if !full && round % 5 == 4 {
            child.exec = Seed::new(round as u32 ^ 0xE0EC, program.lanes(), false).exec;
        }
        attempt(child, &mut pool, round % 4 == 0);
    }
    (pool, covered, refused)
}

fn fence(push: &mut [u32; PUSH_DWORDS as usize], worker: &Worker) {
    let high = BACKGROUND.1 - 64;
    let trash = worker.window.at(CASES);
    for (at, value) in [(PUSH_LOW, BACKGROUND.0), (PUSH_HIGH, high), (PUSH_TRASH, trash)] {
        push[at as usize] = value as u32;
        push[at as usize + 1] = (value >> 32) as u32;
    }
}

struct TraceCase<'a> {
    layout: &'a Layout,
    stage: &'a corpus::Stage,
    ready: &'a Ready,
    slot: u64,
}

fn traced(
    runner: &Runner,
    worker: &mut Worker,
    program: &mut Program,
    case: &TraceCase<'_>,
    o: &Options,
    block: Option<u32>,
) -> Result<Option<pengvin_shader::harness::Divergence>, String> {
    let TraceCase { layout, stage, ready, slot } = *case;
    let mut options = stage.options.clone();
    options.target.gfx = o.host;
    runner.context().host().shader_facts.apply(&mut options.target);
    options.harness = Some(Mode { trace: true, block, loads: None });
    let compiled = translate_gfx10_to_spirv(&stage.code, &options).map_err(|e| format!("trace variant refused: {e}"))?;
    let pipeline = runner.pipeline(&compiled.words, stage.options.wave64).map_err(|e| format!("trace variant did not build: {e}"))?;
    for p in program.points.iter_mut() {
        *p = false;
    }
    for &(_, offset) in &compiled.harness_points {
        if let Some(i) = program.index(offset as usize) {
            program.points[i] = true;
        }
    }
    let base = worker.window.at(slot as usize);
    let count = (TRACE_BYTES / (4 * 64 * layout.entry_dwords()) - 1).min(256);
    let alive = existing(stage.options.stage == ShaderStage::Pixel, ready.seed.exec);
    let (_, _, fx, reference) = generate::reference(program, layout, &ready.case, base, STEPS, 1 << 16);
    let mut answer = Ok(None);
    let mut from = 0usize;
    while from < reference.len().max(1) && from < 64 * count {
        worker.window.slot(slot as usize).copy_from_slice(&ready.case.memory);
        let input = layout.input(&ready.case.wave);
        words_mut(&mut worker.input, input.len()).copy_from_slice(&input);
        words_mut(&mut worker.output, layout.out_dwords()).fill(0);
        let trace_dwords = layout.trace_dwords(count);
        words_mut(&mut worker.trace, trace_dwords).fill(0);
        let mut push = [0u32; PUSH_DWORDS as usize];
        push[PUSH_IN as usize] = worker.input.device_address as u32;
        push[PUSH_IN as usize + 1] = (worker.input.device_address >> 32) as u32;
        push[PUSH_OUT as usize] = worker.output.device_address as u32;
        push[PUSH_OUT as usize + 1] = (worker.output.device_address >> 32) as u32;
        push[PUSH_BUDGET as usize] = (4 * fx.steps + 256) as u32;
        fence(&mut push, worker);
        push[PUSH_TRACE as usize] = worker.trace.device_address as u32;
        push[PUSH_TRACE as usize + 1] = (worker.trace.device_address >> 32) as u32;
        push[PUSH_FROM as usize] = from as u32;
        push[PUSH_COUNT as usize] = count as u32;
        if let Err(e) = runner.dispatch(pipeline, &push, 1) {
            answer = Err(format!("trace dispatch failed: {e}"));
            break;
        }
        match first_divergence(layout, program, &compiled.harness_points, &reference, words(&worker.trace, trace_dwords), from..from + count, alive) {
            Ok(None) => from += count,
            other => {
                answer = other;
                break;
            }
        }
    }
    runner.destroy(pipeline);
    answer
}

fn locate(runner: &Runner, worker: &mut Worker, program: &mut Program, case: TraceCase<'_>, o: &Options) -> String {
    let coarse = match traced(runner, worker, program, &case, o, None) {
        Err(e) => return e,
        Ok(None) => return "every block end agrees: the difference is in the exports, memory or what the reference cannot know".into(),
        Ok(Some(d)) => d,
    };
    let fine = traced(runner, worker, program, &case, o, Some(coarse.block));
    let (d, exact) = match fine {
        Ok(Some(d)) => (d, true),
        _ => (coarse, false),
    };
    let index = program.index(d.offset).unwrap_or(0);
    let first = &d.findings[0];
    let named = writers(program, index, &first.place);
    let culprit = if exact && (named.is_empty() || named.last() == Some(&index)) {
        Some(index)
    } else {
        named.last().copied()
    };
    let mut text = match culprit {
        Some(i) => format!("first differs at {:#x} by `{}`: {first}", program.insts[i].offset, program.insts[i].text(case.stage.options.wave64)),
        None => format!("first differs in the block ending at {:#x}: {first}", d.offset),
    };
    if d.findings.len() > 1 {
        text.push_str(&format!(" (+{} more)", d.findings.len() - 1));
    }
    if o.verbose {
        for inst in &program.insts[index.saturating_sub(6)..=index] {
            eprintln!("    {:#06x} {}", inst.offset, inst.text(case.stage.options.wave64));
        }
        for f in d.findings.iter().take(12) {
            eprintln!("    {f}");
        }
    }
    text
}

fn key_of(detail: &str) -> String {
    match detail.split_once("by `") {
        Some((_, tail)) => tail.split_whitespace().next().unwrap_or("?").trim_end_matches('`').to_string(),
        None => detail.chars().filter(|c| !c.is_ascii_digit()).take(60).collect(),
    }
}

fn strays(record: &Record<'_>, alive: u64, program: &Program, covered: &[bool], opaque: bool) -> (Option<Finding>, Vec<u32>) {
    let mut first_exact = None;
    let mut past_opaque = Vec::new();
    for lane in (0..record.layout.lanes).filter(|&lane| alive >> lane & 1 == 1) {
        let Some(at) = record.strayed(lane) else { continue };
        let reached = program.index(at as usize).is_some_and(|index| covered[index]);
        if opaque && !reached {
            past_opaque.push(at);
        } else if first_exact.is_none() {
            first_exact = Some(Finding {
                severity: Severity::Exact, place: format!("an address outside every mapped range (first by {at:#x})"),
                lane: Some(lane as u8), reference: 0, got: 1,
            });
        }
    }
    (first_exact, past_opaque)
}

fn view(program: &Program, ready: &Ready, base: u64, at: usize, record: &Record<'_>, alive: u64, k: usize) {
    let lanes: Vec<usize> = (0..record.layout.lanes).filter(|&l| alive >> l & 1 == 1 && record.strayed(l) == Some(at as u32)).collect();
    let Some(index) = program.index(at) else { return };
    if lanes.is_empty() {
        return;
    }
    let waves = generate::before(program, &ready.case, base, STEPS, at, 4);
    eprintln!("  case {k}: lanes {lanes:?} strayed at {at:#x}; the reference reached it {} times", waves.len());
    for (n, wave) in waves.iter().enumerate() {
        for &lane in &lanes {
            eprintln!("    visit {n} lane {lane}: {}", operands(&program.fields[index], wave, lane, program.wave64));
        }
    }
}

fn operands(fields: &Fields, wave: &Wave, lane: usize, wave64: bool) -> String {
    let exec = wave.exec(wave64) >> lane & 1;
    let s = |r: u8| wave.s[usize::from(r) & 127];
    let v = |r: u8| wave.v[usize::from(r)][lane];
    let Fields::Buffer { addr: Operand::Vector { reg, .. }, rsrc: Operand::Scalar { code, .. }, soffset, offset, offen, idxen, format, .. } = fields else {
        return format!("exec {exec}");
    };
    let w = [s(*code), s(code + 1), s(code + 2), s(code + 3)];
    let (index, voffset) = match (idxen, offen) {
        (true, true) => (v(*reg), v(reg + 1)),
        (true, false) => (v(*reg), 0),
        (false, true) => (0, v(*reg)),
        (false, false) => (0, 0),
    };
    let soff = match soffset {
        Operand::Scalar { code, .. } => s(*code),
        Operand::Const(c @ 128..=192) => u32::from(c - 128),
        Operand::Literal(x) => *x,
        _ => 0,
    };
    let va = u64::from(w[0]) | u64::from(w[1] & 0xFFFF) << 32;
    let stride = w[1] >> 16 & 0x3FFF;
    let add_tid = w[3] >> 23 & 1;
    let element = if add_tid == 1 { index.wrapping_add(lane as u32) } else { index };
    let address = va + u64::from(element) * u64::from(stride) + u64::from(voffset.wrapping_add(soff).wrapping_add(u32::from(*offset)));
    let place = if (BACKGROUND.0..BACKGROUND.1).contains(&address) { "" } else { " outside the background" };
    format!(
        "exec {exec} V# {:08x} {:08x} {:08x} {:08x}: base {va:#x} stride {stride} records {} format {} oob_select {} add_tid {add_tid}; index {index} voffset {voffset:#x} soffset {soff:#x} offset {offset:#x} -> {address:#x}{place}",
        w[0], w[1], w[2], w[3], w[2], format.map_or(w[3] >> 12 & 0x7F, u32::from), w[3] >> 28 & 3
    )
}

fn check(runner: &Runner, worker: &mut Worker, stage: &corpus::Stage, o: &Options, name: String) -> Row {
    let mut row = Row { name, ..Row::default() };
    let mut program = match Program::new(&stage.code, stage.options.wave64).map(|p| p.starting(stage.options.float_mode).with_vgprs(stage.options.vgprs)) {
        Ok(p) => p,
        Err(e) => {
            row.verdict = "undecoded";
            row.detail = e.to_string();
            return row;
        }
    };
    let layout = Layout::of(&program);
    row.insts = program.insts.len();
    let mut options = stage.options.clone();
    options.target.gfx = o.host;
    runner.context().host().shader_facts.apply(&mut options.target);
    options.harness = Some(Mode { trace: false, block: None, loads: None });
    let compiled = match translate_gfx10_to_spirv(&stage.code, &options) {
        Ok(c) => c,
        Err(e) => {
            row.verdict = "refused";
            row.detail = e.to_string();
            return row;
        }
    };
    let (pool, covered, refused) = cases(&program, &layout, stage, worker.window.base, o);
    row.covered = covered.iter().filter(|c| **c).count();
    row.forms = program
        .insts
        .iter()
        .zip(&program.fields)
        .zip(&covered)
        .filter(|(_, c)| **c)
        .map(|((inst, fields), _)| pengvin_shader::gfx10::form(inst, fields))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    row.waves = pool.len();
    if o.cross {
        let lanes: u64 = pool.iter().map(|r| r.fx.cross_lane.0).sum();
        let off: u64 = pool.iter().map(|r| r.fx.cross_lane.1).sum();
        let with = pool.iter().filter(|r| r.fx.cross_lane.1 > 0).count();
        eprintln!("cross-lane\t{}\t{lanes}\t{off}\t{with}\t{}", row.name, pool.len());
    }
    if pool.is_empty() {
        row.verdict = "no input";
        row.detail = refused.map_or(String::new(), |t| t.to_string());
        row.key = match row.detail.split(" at ").next() {
            Some(head) => head.chars().filter(|c| !c.is_ascii_hexdigit() || c.is_alphabetic()).take(40).collect(),
            None => String::new(),
        };
        return row;
    }
    if o.dry {
        row.verdict = "dry";
        return row;
    }
    let pipeline = match runner.pipeline(&compiled.words, stage.options.wave64) {
        Ok(p) => p,
        Err(e) => {
            row.verdict = "unbuilt";
            row.detail = e.to_string();
            return row;
        }
    };
    let pixel = stage.options.stage == ShaderStage::Pixel;
    let n_in = layout.in_dwords();
    let n_out = layout.out_dwords();
    let input = words_mut(&mut worker.input, n_in * pool.len());
    for (k, ready) in pool.iter().enumerate() {
        worker.window.slot(k).copy_from_slice(&ready.case.memory);
        input[k * n_in..(k + 1) * n_in].copy_from_slice(&layout.input(&ready.case.wave));
    }
    words_mut(&mut worker.output, n_out * pool.len()).fill(0);
    let steps = pool.iter().map(|r| r.fx.steps).max().unwrap_or(0);
    let mut push = [0u32; PUSH_DWORDS as usize];
    push[PUSH_IN as usize] = worker.input.device_address as u32;
    push[PUSH_IN as usize + 1] = (worker.input.device_address >> 32) as u32;
    push[PUSH_OUT as usize] = worker.output.device_address as u32;
    push[PUSH_OUT as usize + 1] = (worker.output.device_address >> 32) as u32;
    push[PUSH_BUDGET as usize] = (4 * steps + 256) as u32;
    fence(&mut push, worker);
    let dispatched = runner.dispatch(pipeline, &push, pool.len() as u32);
    runner.destroy(pipeline);
    if let Err(e) = dispatched {
        eprintln!("{} did not run on the card: {e}; stopping, the device may be lost", row.name);
        std::process::exit(3);
    }
    let output = words(&worker.output, n_out * pool.len());
    let mut worst: Option<(usize, Vec<Finding>)> = None;
    let mut soft = 0usize;
    let mut opaque = 0usize;
    let mut strayed_at = std::collections::BTreeSet::new();
    for (k, ready) in pool.iter().enumerate() {
        let record = Record { layout: &layout, words: &output[k * n_out..(k + 1) * n_out] };
        let alive = existing(pixel, ready.seed.exec);
        let mut findings = record.compare(&ready.wave, &ready.fx, alive);
        if (0..layout.lanes).any(|lane| alive >> lane & 1 == 1 && record.budget_left(lane) == 0) {
            findings.push(Finding { severity: Severity::Exact, place: "step budget".into(), lane: None, reference: ready.fx.steps as u32, got: 0 });
        }
        let opaque_control = ready.wave.ctl & OPAQUE != 0;
        let (exact_stray, past_opaque) = strays(&record, alive, &program, &ready.fx.covered, opaque_control);
        findings.extend(exact_stray);
        row.strays_past_opaque += past_opaque.len();
        strayed_at.extend(past_opaque);
        if let Some(at) = o.view {
            view(&program, ready, worker.window.at(k), at, &record, alive, k);
        }
        let after = &*worker.window.slot(k);
        findings.extend(compare_memory(worker.window.at(k), &ready.case.memory, after, &ready.fx.writes, ready.wave.ctl));
        opaque += usize::from(opaque_control);
        soft += findings.iter().filter(|f| f.severity == Severity::Approximate).count();
        findings.retain(|f| f.severity == Severity::Exact);
        if !findings.is_empty() && worst.is_none() {
            worst = Some((k, findings));
        }
    }
    match worst {
        Some((k, findings)) => {
            row.verdict = "differs";
            let case = TraceCase { layout: &layout, stage, ready: &pool[k], slot: k as u64 };
            let place = locate(runner, worker, &mut program, case, o);
            row.detail = format!("wave {k}: {} ({} findings); {place}", findings[0], findings.len());
            row.key = key_of(&place);
            if o.verbose {
                for f in findings.iter().take(16) {
                    eprintln!("  {f}");
                }
            }
        }
        None => {
            row.finish_without_exact_findings(soft, opaque == pool.len());
            if row.verdict == STRAYS_PAST_OPAQUE {
                let at: Vec<String> = strayed_at.iter().map(|at| format!("{at:#x}")).collect();
                row.detail += &format!(" ({})", at.join(", "));
            }
        }
    }
    row
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let mut dump = PathBuf::from("/mnt/Games/pengvin-data/pso-dump");
    let (mut limit, mut skip, mut threads) = (usize::MAX, 0usize, 8usize);
    let mut only: Option<String> = None;
    let mut label: Option<String> = None;
    let mut report: Option<PathBuf> = None;
    let mut journal: Option<PathBuf> = None;
    let mut forms: Option<PathBuf> = None;
    let mut o = Options { seeds: 6, rounds: 40, host: HostGfx::Gfx12, verbose: false, dry: false, cross: false, view: None };
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().unwrap_or_default();
        match arg.as_str() {
            "--limit" => limit = value().parse().unwrap_or(limit),
            "--skip" => skip = value().parse().unwrap_or(0),
            "--threads" => threads = value().parse().unwrap_or(threads),
            "--seeds" => o.seeds = value().parse().unwrap_or(o.seeds),
            "--rounds" => o.rounds = value().parse().unwrap_or(o.rounds),
            "--only" => only = Some(value()),
            "--stage" => label = Some(value()),
            "--report" => report = Some(PathBuf::from(value())),
            "--journal" => journal = Some(PathBuf::from(value())),
            "--forms" => forms = Some(PathBuf::from(value())),
            "--verbose" => o.verbose = true,
            "--dry" => o.dry = true,
            "--cross" => o.cross = true,
            "--view" => o.view = usize::from_str_radix(value().trim_start_matches("0x"), 16).ok(),
            other => dump = PathBuf::from(other),
        }
    }
    if let (Some(journal), Some(report)) = (&journal, &report) {
        distinct_outputs(journal, report)?;
    }
    let dump = dump.canonicalize()?;
    let threads = threads.clamp(1, ((WINDOW.1 - WINDOW.0) / (SLOTS as u64 * SPAN)) as usize);
    let ctx = VkContext::global().expect("Vulkan");
    if let Some(h) = ctx.host().generation() {
        o.host = h;
    }
    let (journal_file, seen, rows) = if let Some(path) = &journal {
        let header = o.journal_header(&dump, (ctx.host().card.vendor, ctx.host().card.device));
        let (file, history) = open_journal(path, &header).map_err(|e| format!("journal {}: {e}", path.display()))?;
        let (seen, rows) = resume(history, &dump)?;
        if !rows.is_empty() {
            eprintln!("resuming: {} programs already in the journal", rows.len());
        }
        (Some(Mutex::new(file)), seen, rows)
    } else {
        (None, HashSet::new(), Vec::new())
    };
    let runner = Runner::new(ctx).expect("harness runner");
    runner.declare((4 << 20, 1 << 37)).expect("the driver maps memory at chosen addresses (VK_DRIVER_FILES of the patched Mesa)");
    let scattered = (WINDOW.0, WINDOW.0 + threads as u64 * SLOTS as u64 * SPAN);
    let background = runner.repeat(&generate::background_block(), BACKGROUND, scattered).expect("background memory");
    let workers: Vec<Mutex<Worker>> = (0..threads)
        .map(|w| {
            Mutex::new(Worker {
                window: runner.scatter(WINDOW.0 + w as u64 * SLOTS as u64 * SPAN, SLOTS, SLICE, SPAN, &background).expect("window memory"),
                input: runner.buffer(INPUT_BYTES).expect("input buffer"),
                output: runner.buffer(OUTPUT_BYTES).expect("output buffer"),
                trace: runner.buffer(TRACE_BYTES).expect("trace buffer"),
            })
        })
        .collect();

    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dump).expect("dump dir").flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    if let Some(prefix) = &only {
        dirs.retain(|d| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix.as_str())));
    }
    let dirs: Vec<PathBuf> = dirs.into_iter().skip(skip).take(limit).collect();
    let started = Instant::now();
    let cursor = AtomicUsize::new(0);
    let rows = Mutex::new(rows);
    let seen = Mutex::new(seen);
    std::thread::scope(|s| {
        for worker in &workers {
            let (cursor, dirs, seen, rows, runner, o, label, journal) = (&cursor, &dirs, &seen, &rows, &runner, &o, &label, &journal_file);
            s.spawn(move || {
                let mut worker = worker.lock().unwrap();
                loop {
                    let i = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(dir) = dirs.get(i) else { break };
                    for stage in corpus::stages(dir) {
                        if label.as_deref().is_some_and(|l| l != stage.label) {
                            continue;
                        }
                        let fingerprint = stage_fingerprint(&stage);
                        if !seen.lock().unwrap().insert(fingerprint) {
                            continue;
                        }
                        let name = format!("{}/{}", stage.pso, stage.label);
                        if let Some(j) = journal {
                            append_start(&mut j.lock().unwrap(), fingerprint, &name).expect("write journal start");
                        }
                        let row = check(runner, &mut worker, &stage, o, name);
                        if let Some(j) = journal {
                            append_row(&mut j.lock().unwrap(), fingerprint, &row).expect("append journal row");
                        }
                        if o.verbose || row.verdict == "differs" {
                            eprintln!("{:<12} {} waves {} covered {}/{} {}", row.verdict, row.name, row.waves, row.covered, row.insts, row.detail);
                        }
                        rows.lock().unwrap().push(row);
                    }
                }
            });
        }
    });
    let rows = rows.into_inner().unwrap();
    let mut tally: BTreeMap<&str, usize> = BTreeMap::new();
    let mut kinds: BTreeMap<(&str, String), (usize, String)> = BTreeMap::new();
    let (mut covered, mut insts, mut waves) = (0usize, 0usize, 0usize);
    let mut strays_past_opaque = 0;
    for r in &rows {
        *tally.entry(r.verdict).or_default() += 1;
        strays_past_opaque += r.strays_past_opaque;
        if matches!(r.verdict, "matches" | "approximate" | "differs" | "dry" | STRAYS_PAST_OPAQUE) {
            covered += r.covered;
            insts += r.insts;
            waves += r.waves;
        }
        if !matches!(r.verdict, "matches" | "approximate") {
            kinds.entry((r.verdict, r.key.clone())).or_insert((0, format!("{}: {}", r.name, r.detail))).0 += 1;
        }
    }
    println!("{} programs in {:.0}s on {:?} with {threads} workers, {} waves", rows.len(), started.elapsed().as_secs_f64(), o.host, waves);
    for (verdict, n) in &tally {
        println!("  {n:>6} {verdict}");
    }
    if strays_past_opaque > 0 {
        println!("  {strays_past_opaque} lane records with {STRAYS_PAST_OPAQUE}, including programs with exact differences");
    }
    println!("  instructions reached in compared programs: {covered} of {insts}");
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|entry| Reverse(entry.1.0));
    for ((verdict, key), (n, example)) in kinds.iter().take(60) {
        println!("{n:>6} {verdict} [{key}] {example}");
    }
    if let Some(path) = forms {
        write_forms(File::create(path)?, &rows)?;
    }
    if let Some(path) = report {
        if let Some(journal) = &journal {
            distinct_outputs(journal, &path)?;
        }
        write_report(File::create(path)?, &rows)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn directory(test: &str) -> TempDir {
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pengvin-diff-{test}-{}-{time}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        TempDir(dir)
    }

    fn write_stage(dump: &Path, name: &str) -> PathBuf {
        let dir = dump.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("w1_1c.bin"), [0; 0x1c]).unwrap();
        fs::write(dir.join("w5_4.bin"), 0xbf81_0000u32.to_le_bytes()).unwrap();
        fs::write(dir.join("w7_c.bin"), [0; 12]).unwrap();
        dir
    }

}
