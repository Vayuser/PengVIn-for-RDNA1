use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::PathBuf;

use pengvin_shader::harness::corpus::stages;
use pengvin_shader::gfx10::decode;
use pengvin_shader::spirv::{DenormIndependence, FloatModeRoute as Route, program_id, unsupported_float_mode};
use pengvin_shader::spirv::op_tally::{self, Count};
use pengvin_shader::{LdsLimits, ShaderOptions, translate_gfx10_to_spirv};

static BY_OP: Mutex<BTreeMap<(String, &'static str, &'static str), (Count, Count)>> = Mutex::new(BTreeMap::new());

struct Key {
    digest: u64,
    opts: ShaderOptions,
}

impl Key {
    fn new(opts: ShaderOptions) -> Self {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        opts.hash(&mut h);
        Self { digest: h.finish(), opts }
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.digest.hash(state);
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

impl Eq for Key {}

enum Row {
    Counted(String),
    Refused,
    Failed,
}

fn count(code: &[u8], opts: &ShaderOptions) -> Result<usize, String> {
    let module = translate_gfx10_to_spirv(code, opts).map_err(|e| e.to_string())?;
    let mut instructions = &module.words[5..];
    let mut n = 0;
    while let Some(&head) = instructions.first() {
        let words = (head >> 16) as usize;
        assert!(
            words > 0 && words <= instructions.len(),
            "invalid SPIR-V word count"
        );
        instructions = &instructions[words..];
        n += 1;
    }
    Ok(n)
}

const USAGE: &str = "usage: denormal_cost [--modes] [--by-op FILE [--by-blocks] [--by-op-programs ID[,ID...]]] DUMP_DIR";

/// A command line that asks for something this run would not do: say why and exit 2, before any work.
fn usage_error(why: &str) -> ! {
    eprintln!("denormal_cost: {why}\n{USAGE}");
    std::process::exit(2)
}

fn main() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (mut modes_only, mut by_blocks) = (false, false);
    let (mut by_op, mut named, mut dump) = (None, None::<Vec<u32>>, None);
    while let Some(arg) = args.next() {
        let mut value = |flag: &str| match args.next() {
            Some(v) if !v.to_string_lossy().starts_with("--") => v,
            _ => usage_error(&format!("{flag} takes a value")),
        };
        match arg.to_str() {
            Some("--modes") => modes_only = true,
            Some("--by-blocks") => by_blocks = true,
            Some("--by-op") => by_op = Some(PathBuf::from(value("--by-op"))),
            Some("--by-op-programs") => {
                let ids = value("--by-op-programs").to_string_lossy().into_owned();
                let id = |id: &str| {
                    u32::from_str_radix(id, 16).unwrap_or_else(|_| usage_error(&format!("--by-op-programs: {id} is not a hex program id")))
                };
                named = Some(ids.split(',').map(id).collect());
            }
            Some(flag) if flag.starts_with("--") => usage_error(&format!("no flag {flag}")),
            _ if dump.is_none() => dump = Some(PathBuf::from(&arg)),
            _ => usage_error("one DUMP_DIR"),
        }
    }
    let dump = dump.unwrap_or_else(|| usage_error("no DUMP_DIR"));
    if by_blocks && by_op.is_none() {
        usage_error("--by-blocks sorts the --by-op file");
    }
    if named.is_some() && by_op.is_none() {
        usage_error("--by-op-programs adds rows to the --by-op file");
    }
    if modes_only && by_op.is_some() {
        usage_error("--modes stops before the translations --by-op counts, so it would not write the --by-op file");
    }
    let named = named.unwrap_or_default();
    if by_op.is_some() && !pengvin_shader::spirv::op_tally::counts() {
        eprintln!("--by-op needs the op-tally feature: cargo run --release -p pengvin-shader --features op-tally --example denormal_cost -- ...");
        std::process::exit(2);
    }
    let mut dirs = std::fs::read_dir(&dump)?
        .map(|e| e.map(|e| e.path()))
        .collect::<io::Result<Vec<PathBuf>>>()?;
    dirs.sort();
    let mut programs = HashMap::new();
    let mut empty = 0;
    for dir in dirs.iter().filter(|p| p.is_dir()) {
        let entries = stages(dir);
        empty += usize::from(entries.is_empty());
        for s in entries {
            let mut opts = s.options;
            let t = &mut opts.target;
            t.pack_half_not_rtz = true;
            t.lds_limits = LdsLimits { compute: 49_152, mesh: 28_672, task: 32_768 };
            t.uniform_mesh_outputs = true;
            t.guarded_lane_shuffle = true;
            t.widen_rcp_f16 = true;
            t.nvidia_shapes = true;
            t.keeps_f32_denormals = false;
            t.denorm_independence = DenormIndependence::All;
            t.keeps_nan_payloads = false;
            t.log2 = false;
            let float_mode = opts.float_mode;
            let (_, _, uses, _) = programs
                .entry((s.code, Key::new(opts)))
                .or_insert((s.pso, s.label, 0usize, float_mode));
            *uses += 1;
        }
    }
    let mut jobs: Vec<_> = programs.into_iter().collect();
    jobs.sort_by(|a, b| (&a.1.0, a.1.1).cmp(&(&b.1.0, b.1.1)));
    eprintln!(
        "{} distinct programs, {empty} directories yielded no stages",
        jobs.len()
    );
    if jobs.is_empty() {
        return Err(io::Error::other("no programs"));
    }
    let mut modes: BTreeMap<u8, usize> = BTreeMap::new();
    for (_, (_, _, _, float_mode)) in &jobs {
        *modes.entry(*float_mode).or_default() += 1;
    }
    for (mode, n) in modes {
        eprintln!("FLOAT_MODE {mode:#04x}: {n} programs");
    }
    let mut writers: BTreeMap<&'static str, usize> = BTreeMap::new();
    for ((code, _), _) in &jobs {
        let Ok(insts) = decode(code) else { continue };
        let mut seen: Vec<&'static str> = insts
            .iter()
            .filter_map(|i| i.name())
            .filter(|name| matches!(*name, "s_round_mode" | "s_denorm_mode" | "s_setreg_imm32_b32" | "s_setreg_b32"))
            .collect();
        seen.sort();
        seen.dedup();
        for name in seen {
            *writers.entry(name).or_default() += 1;
        }
    }
    for (name, n) in writers {
        eprintln!("programs with {name} (any value): {n}");
    }
    let mut kept: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    let mut undecodable = 0;
    for ((code, _), (pso, stage, uses, float_mode)) in &jobs {
        let route = match unsupported_float_mode(&[], *float_mode)
            .map_or_else(|| decode(code).map(|insts| unsupported_float_mode(&insts, *float_mode)), |r| Ok(Some(r)))
        {
            Ok(None) => continue,
            Ok(Some(Route::Header)) => "RSRC1",
            Ok(Some(Route::DenormMode { .. })) => "s_denorm_mode",
            Ok(Some(Route::SetReg { .. })) => "s_setreg_imm32_b32",
            Ok(Some(Route::SetRegFromSgpr { .. })) => "s_setreg_b32 (from an SGPR)",
            Err(e) => {
                eprintln!("{pso}/{stage}: {e}");
                undecodable += 1;
                continue;
            }
        };
        let (n, u) = kept.entry(route).or_default();
        *n += 1;
        *u += uses;
    }
    eprintln!(
        "float mode refused: {} programs",
        kept.values().map(|(n, _)| n).sum::<usize>()
    );
    for (route, (n, uses)) in kept {
        eprintln!("  {route}: {n} programs, {uses} uses");
    }
    if undecodable > 0 {
        eprintln!("undecodable, not counted: {undecodable} programs");
    }
    if modes_only {
        return Ok(());
    }
    let threads = std::thread::available_parallelism()?.get().min(16);
    let chunk_size = jobs.len().div_ceil(threads);
    println!("program\tstage\tfirst_pso\tuses\tdeclared\tsoftware\tdelta");
    let (mut failed, mut refused) = (0, 0);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in jobs.chunks_mut(chunk_size) {
            let named = &named;
            handles.push(scope.spawn(move || {
                let mut rows = Vec::new();
                for ((code, Key { opts, .. }), (pso, stage, uses, float_mode)) in chunk {
                    let id = program_id(code);
                    if decode(code).is_ok_and(|insts| unsupported_float_mode(&insts, *float_mode).is_some()) {
                        rows.push(Row::Refused);
                        continue;
                    }
                    opts.target.flushes_f32_denormals = true;
                    op_tally::start();
                    let before = count(code, opts);
                    let declared = op_tally::take();
                    opts.target.flushes_f32_denormals = false;
                    op_tally::start();
                    let after = count(code, opts);
                    let software = op_tally::take();
                    if before.is_ok() && after.is_ok() {
                        let mut kept = BY_OP.lock().unwrap();
                        let scopes = std::iter::once("all".to_string())
                            .chain(named.contains(&id).then(|| format!("{id:08x}")));
                        for scope in scopes {
                            for (key, n) in &declared {
                                kept.entry((scope.clone(), key.0, key.1)).or_default().0 += *n;
                            }
                            for (key, n) in &software {
                                kept.entry((scope.clone(), key.0, key.1)).or_default().1 += *n;
                            }
                        }
                    }
                    match (before, after) {
                        (Ok(b), Ok(a)) => rows.push(Row::Counted(format!(
                            "{id:08x}\t{stage}\t{pso}\t{uses}\t{b}\t{a}\t{}",
                            a as i64 - b as i64
                        ))),
                        (b, a) => {
                            eprintln!("{pso}/{stage} {id:08x}: declared {b:?}, software {a:?}");
                            rows.push(Row::Failed);
                        }
                    }
                }
                rows
            }));
        }
        for handle in handles {
            for row in handle.join().unwrap() {
                match row {
                    Row::Counted(row) => println!("{row}"),
                    Row::Refused => refused += 1,
                    Row::Failed => failed += 1,
                }
            }
        }
    });
    if refused > 0 {
        eprintln!("not compared, refused for their float mode: {refused} programs");
    }
    if let Some(path) = by_op {
        let kept = BY_OP.lock().unwrap();
        let mut rows: Vec<_> = kept.iter().collect();
        if by_blocks {
            rows.sort_by_key(|((scope, ..), (_, software))| (scope, std::cmp::Reverse(software.blocks)));
        }
        let columns = |c: &Count| format!("{}\t{}\t{}\t{}", c.instructions, c.blocks, c.branches, c.calls);
        let text: String = std::iter::once("scope\top\thelper\tdeclared_instructions\tdeclared_blocks\tdeclared_branches\tdeclared_calls\tsoftware_instructions\tsoftware_blocks\tsoftware_branches\tsoftware_calls\n".to_string())
            .chain(rows.into_iter().map(|((scope, op, helper), (d, s))| format!("{scope}\t{op}\t{helper}\t{}\t{}\n", columns(d), columns(s))))
            .collect();
        std::fs::write(&path, text)?;
    }
    if failed > 0 {
        return Err(io::Error::other(format!(
            "{failed} programs could not be compared"
        )));
    }
    Ok(())
}
