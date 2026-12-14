use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::PathBuf;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pengvin_gpu::d3d12x::DumpCompile;

struct Row {
    name: String,
    result: DumpCompile,
}

fn pct(sorted: &[Duration], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i].as_secs_f64() * 1e3
}

fn line(label: &str, mut v: Vec<Duration>) {
    v.sort();
    let total: f64 = v.iter().map(Duration::as_secs_f64).sum();
    println!(
        "  {label:<22} n={:<6} p50={:>8.2}ms p90={:>8.2}ms p99={:>9.2}ms max={:>9.2}ms sum={:>8.1}s",
        v.len(),
        pct(&v, 0.5),
        pct(&v, 0.9),
        pct(&v, 0.99),
        pct(&v, 1.0),
        total
    );
}

fn write_rows(
    path: Option<&std::path::Path>,
    rows: impl IntoIterator<Item = (String, Result<DumpCompile, String>)>,
) {
    let Some(path) = path else {
        return;
    };
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).expect("tsv"));
    writeln!(f, "pipeline\tkind\tstage\tnative_code_bytes\tspirv_words\ttranslate_ms\tvkCreate_ms\tplan\tblocks\tdispatch_entries\tback_edges\tmodifies_exec\ttranslate_cpu_ms\tvkCreate_cpu_ms\tprogram\tcode_array_bytes\tisa_bytes\tvgprs\tsgprs\tspilled_vgprs\tspilled_sgprs\tscratch").expect("write tsv header");
    for (name, result) in rows {
        let Ok(result) = result else {
            continue;
        };
        for s in result.stages {
            let sh = s.shape;
            writeln!(
                f,
                "{}\t{}\t{:?}\t{}\t{}\t{:.3}\t{:.3}\t{}\t{}\t{}\t{}\t{}\t{:.3}\t{:.3}\t{:08x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                name,
                result.kind,
                s.stage,
                s.native_code_bytes,
                s.words,
                s.translate.as_secs_f64() * 1e3,
                result.compile.as_secs_f64() * 1e3,
                sh.map_or("?", |x| x.plan),
                sh.map_or(0, |x| x.blocks),
                sh.map_or(0, |x| x.dispatch_entries),
                sh.map_or(0, |x| x.back_edges),
                sh.is_some_and(|x| x.modifies_exec),
                s.translate_cpu.as_secs_f64() * 1e3,
                result.compile_cpu.as_secs_f64() * 1e3,
                s.program,
                s.code_array_bytes,
                s.isa.map_or(0, |i| i.code_bytes),
                s.isa.map_or(0, |i| i.vgprs),
                s.isa.map_or(0, |i| i.sgprs),
                s.isa.map_or(0, |i| i.spilled_vgprs),
                s.isa.map_or(0, |i| i.spilled_sgprs),
                s.isa.map_or(0, |i| i.scratch_per_wave),
            )
            .expect("write tsv row");
        }
    }
}

fn spirv_val(words: &[u32]) -> Result<(), String> {
    let mut child = std::process::Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let _ = stdin.write_all(&bytes);
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut dump_dir = PathBuf::from("/mnt/Games/pengvin-data/pso-dump");
    let mut limit: Option<usize> = None;
    let mut only: Option<String> = None;
    let mut tsv: Option<PathBuf> = None;
    let mut log = false;
    let mut validate = false;
    let mut dump: Option<PathBuf> = None;
    let mut list: Option<Vec<String>> = None;
    let mut pool = false;
    let mut draws = true;
    let mut workers: Option<usize> = None;
    let mut threads: usize = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(4);
    let mut shipped: Option<PathBuf> = None;
    let mut indices: Vec<usize> = Vec::new();
    let mut stencil_mask_census = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => {
                i += 1;
                limit = args.get(i).and_then(|s| s.parse().ok());
            }
            "--threads" => {
                i += 1;
                if let Some(n) = args.get(i).and_then(|s| s.parse::<usize>().ok()) {
                    threads = n.max(1);
                }
            }
            "--only" => {
                i += 1;
                only = args.get(i).cloned();
            }
            "--log" => log = true,
            "--translate-only" => pengvin_gpu::d3d12x::set_translate_only(true),
            "--pool" => pool = true,
            "--no-draws" => draws = false,
            "--workers" => {
                i += 1;
                workers = args.get(i).and_then(|s| s.parse().ok());
            }
            "--stencil-mask-census" => stencil_mask_census = true,
            "--shipped" => {
                i += 1;
                shipped = args.get(i).map(PathBuf::from);
            }
            "--indices" => {
                i += 1;
                indices = args
                    .get(i)
                    .map(|s| s.split(',').filter_map(|v| v.parse().ok()).collect())
                    .unwrap_or_default();
            }
            "--spirv-val" => validate = true,
            "--list" => {
                i += 1;
                list = args
                    .get(i)
                    .and_then(|f| std::fs::read_to_string(f).ok())
                    .map(|t| t.lines().map(str::to_string).collect());
            }
            "--dump" => {
                i += 1;
                dump = args.get(i).map(PathBuf::from);
                validate = true;
            }
            "--tsv" => {
                i += 1;
                tsv = args.get(i).map(PathBuf::from);
            }
            other if !other.starts_with('-') => {
                dump_dir = PathBuf::from(other);
            }
            other => {
                eprintln!("Unknown option: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    if let Some(game) = shipped {
        if stencil_mask_census {
            match pengvin_gpu::d3d12x::census_shipped_stencil_back_masks(&game) {
                Ok((graphics, enabled, differing)) => println!(
                    "graphics={graphics} stencil_enabled={enabled} differing_back_masks={differing}"
                ),
                Err(error) => {
                    eprintln!("stencil mask census failed: {error}");
                    std::process::exit(1);
                }
            }
            return;
        }
        if indices.is_empty() {
            eprintln!("--shipped requires --indices");
            std::process::exit(2);
        }
        let results = pengvin_gpu::d3d12x::compile_shipped_compute_indices_radv(
            &game,
            &indices,
        );
        for (idx, result) in &results {
            if let Err(e) = result {
                eprintln!("shipped {idx}: {e}");
            }
        }
        write_rows(
            tsv.as_deref(),
            results
                .into_iter()
                .map(|(idx, result)| (format!("shipped_{idx}"), result)),
        );
        return;
    }

    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dump_dir)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", dump_dir.display()))
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.is_dir()
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    (n.starts_with("218_") || n.starts_with("1c8_") || n.starts_with("2b0_"))
                        && only.as_deref().is_none_or(|o| n.starts_with(o))
                        && list.as_ref().is_none_or(|l| l.iter().any(|x| x == n))
                })
        })
        .collect();
    dirs.sort();
    if let Some(n) = limit {
        dirs.truncate(n);
    }

    if pool {
        run_pool(&dirs, threads, workers, draws);
        return;
    }
    pengvin_gpu::d3d12x::set_compile_concurrency(threads);
    let total_psos = dirs.len();
    println!("Compiling {total_psos} PSOs via RADV/ACO ({threads} threads)...");
    let t0 = Instant::now();

    let next_idx = AtomicUsize::new(0);
    let rows: Mutex<Vec<Row>> = Mutex::new(Vec::new());
    let errors: Mutex<HashMap<String, (usize, String)>> = Mutex::new(HashMap::new());
    let err_count = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(dir) = dirs.get(idx) else {
                        break;
                    };
                    let name = dir
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if log {
                        eprintln!("start {name}");
                    }
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        pengvin_gpu::d3d12x::compile_dump_pso_radv(
                            dir,
                            validate,
                        )
                    }));
                    let why = match res {
                        Ok(Ok(mut result)) => {
                            for st in &mut result.stages {
                                if let (Some(dir), Some(words)) = (&dump, &st.validation) {
                                    let bytes: Vec<u8> =
                                        words.iter().flat_map(|w| w.to_le_bytes()).collect();
                                    let _ = std::fs::write(
                                        dir.join(format!("{name}.{:?}.spv", st.stage)),
                                        bytes,
                                    );
                                }
                                if let Some(words) = st.validation.take()
                                    && let Err(e) = spirv_val(&words)
                                {
                                    let first = e.lines().next().unwrap_or("").to_string();
                                    errors
                                        .lock()
                                        .unwrap()
                                        .entry(format!("spirv-val {:?}: {first}", st.stage))
                                        .and_modify(|(c, _)| *c += 1)
                                        .or_insert((1, name.clone()));
                                    err_count.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            if log {
                                eprintln!("done {name} {:.1}", result.compile.as_secs_f64() * 1e3);
                            }
                            rows.lock().unwrap().push(Row { name, result });
                            continue;
                        }
                        Ok(Err(why)) => why,
                        Err(p) => format!(
                            "PANIC: {}",
                            p.downcast_ref::<&str>()
                                .copied()
                                .or_else(|| p.downcast_ref::<String>().map(|s| s.as_str()))
                                .unwrap_or("unknown panic")
                        ),
                    };
                    err_count.fetch_add(1, Ordering::Relaxed);
                    errors
                        .lock()
                        .unwrap()
                        .entry(why)
                        .and_modify(|(c, _)| *c += 1)
                        .or_insert((1, name));
                }
            });
        }
    });

    let elapsed = t0.elapsed().as_secs_f64();
    let rows = rows.into_inner().unwrap();
    let err = err_count.load(Ordering::Relaxed);
    let fresh: Vec<&Row> = rows.iter().filter(|r| r.result.fresh).collect();

    println!("\n=== RADV/ACO CORPUS COMPILATION ({elapsed:.2}s wall) ===");
    println!(
        "PSOs ok {}/{total_psos}, {err} errors, {} unique pipelines compiled",
        rows.len(),
        fresh.len()
    );

    let mut kinds: BTreeMap<&str, Vec<Duration>> = BTreeMap::new();
    for r in &fresh {
        kinds.entry(r.result.kind).or_default().push(r.result.compile);
    }
    println!("\nPipeline compile time (fresh):");
    line("all", fresh.iter().map(|r| r.result.compile).collect());
    line("all, thread CPU", fresh.iter().map(|r| r.result.compile_cpu).collect());
    for (k, v) in kinds {
        line(k, v);
    }

    let mut translate: BTreeMap<String, Vec<Duration>> = BTreeMap::new();
    let mut shapes: BTreeMap<String, Vec<Duration>> = BTreeMap::new();
    let mut big = 0usize;
    for r in &fresh {
        for s in &r.result.stages {
            translate
                .entry(format!("{:?}", s.stage))
                .or_default()
                .push(s.translate);
            if s.words > 16_384 {
                big += 1;
            }
            let plan = s.shape.map_or("?", |sh| sh.plan);
            let exec = s.shape.is_some_and(|sh| sh.modifies_exec);
            shapes
                .entry(format!("{:?}/{plan}{}", s.stage, if exec { "+exec" } else { "" }))
                .or_default()
                .push(r.result.compile);
        }
    }
    line(
        "translation, CPU",
        fresh.iter().flat_map(|r| r.result.stages.iter().map(|s| s.translate_cpu)).collect(),
    );
    println!("\nStage translation time:");
    for (k, v) in translate {
        line(&k, v);
    }
    println!("\nPipeline compile time by stage control flow:");
    for (k, v) in shapes {
        line(&k, v);
    }
    println!("\nStages over 16384 SPIR-V words: {big}");

    let mut slow: Vec<&&Row> = fresh.iter().collect();
    slow.sort_by_key(|r| std::cmp::Reverse(r.result.compile));
    println!("\nSlowest pipelines:");
    for r in slow.iter().take(15) {
        let st: Vec<String> = r
            .result
            .stages
            .iter()
            .map(|s| {
                let sh = s.shape.map_or_else(
                    || "?".to_string(),
                    |sh| {
                        format!(
                            "{} b{} d{} be{}{}",
                            sh.plan,
                            sh.blocks,
                            sh.dispatch_entries,
                            sh.back_edges,
                            if sh.modifies_exec { " exec" } else { "" }
                        )
                    },
                );
                format!("{:?}[{}w {sh}]", s.stage, s.words)
            })
            .collect();
        println!(
            "  {:>9.1}ms  {}  {}",
            r.result.compile.as_secs_f64() * 1e3,
            r.name,
            st.join(" ")
        );
    }

    if let Some(path) = tsv {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&path).expect("tsv"));
        writeln!(f, "pipeline\tkind\tstage\tnative_code_bytes\tspirv_words\ttranslate_ms\tvkCreate_ms\tplan\tblocks\tdispatch_entries\tback_edges\tmodifies_exec\ttranslate_cpu_ms\tvkCreate_cpu_ms\tprogram\tcode_array_bytes\tisa_bytes\tvgprs\tsgprs\tspilled_vgprs\tspilled_sgprs\tscratch").expect("write tsv header");
        for r in &fresh {
            for s in &r.result.stages {
                let sh = s.shape;
                let _ = writeln!(
                    f,
                    "{}\t{}\t{:?}\t{}\t{}\t{:.3}\t{:.3}\t{}\t{}\t{}\t{}\t{}\t{:.3}\t{:.3}\t{:08x}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    r.name,
                    r.result.kind,
                    s.stage,
                    s.native_code_bytes,
                    s.words,
                    s.translate.as_secs_f64() * 1e3,
                    r.result.compile.as_secs_f64() * 1e3,
                    sh.map_or("?", |x| x.plan),
                    sh.map_or(0, |x| x.blocks),
                    sh.map_or(0, |x| x.dispatch_entries),
                    sh.map_or(0, |x| x.back_edges),
                    sh.is_some_and(|x| x.modifies_exec),
                    s.translate_cpu.as_secs_f64() * 1e3,
                    r.result.compile_cpu.as_secs_f64() * 1e3,
                    s.program,
                    s.code_array_bytes,
                    s.isa.map_or(0, |i| i.code_bytes),
                    s.isa.map_or(0, |i| i.vgprs),
                    s.isa.map_or(0, |i| i.sgprs),
                    s.isa.map_or(0, |i| i.spilled_vgprs),
                    s.isa.map_or(0, |i| i.spilled_sgprs),
                    s.isa.map_or(0, |i| i.scratch_per_wave),
                );
            }
        }
    }

    let err_map = errors.lock().unwrap();
    if !err_map.is_empty() {
        println!("\n=== RADV COMPILATION ERRORS ({} distinct) ===", err_map.len());
        let mut sorted: Vec<_> = err_map.iter().collect();
        sorted.sort_by_key(|&(_, &(cnt, _))| std::cmp::Reverse(cnt));
        for (msg, (cnt, sample)) in sorted.iter().take(40) {
            println!("  {cnt:>6}x  [{sample}]  {msg}");
        }
    }

    if err > 0 {
        std::process::exit(1);
    }
}

fn run_pool(dirs: &[PathBuf], title_threads: usize, workers: Option<usize>, draws: bool) {
    if let Some(n) = workers {
        pengvin_gpu::d3d12x::set_pool_workers(n);
    }
    let t0 = Instant::now();
    let psos: Vec<_> = dirs
        .iter()
        .filter_map(|d| pengvin_gpu::d3d12x::create_dump_pso(d).ok())
        .collect();
    let created = t0.elapsed();
    let waits: Mutex<Vec<Duration>> = Mutex::new(Vec::new());
    let failed = AtomicUsize::new(0);
    if draws {
        std::thread::scope(|scope| {
            for k in 0..title_threads {
                let (psos, waits, failed) = (&psos, &waits, &failed);
                scope.spawn(move || {
                    for p in psos.iter().skip(k).step_by(title_threads) {
                        let t = Instant::now();
                        if !p.first_use() {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                        waits.lock().unwrap().push(t.elapsed());
                    }
                });
            }
        });
    }
    let drawn = t0.elapsed();
    pengvin_gpu::d3d12x::drain_pool();
    let all = t0.elapsed();
    println!(
        "pool: {} PSOs created in {:.2}s; {} first uses by {title_threads} title threads done at {:.2}s ({} failed); pool drained at {:.2}s",
        psos.len(),
        created.as_secs_f64(),
        if draws { psos.len() } else { 0 },
        drawn.as_secs_f64(),
        failed.load(Ordering::Relaxed),
        all.as_secs_f64()
    );
    let waits = waits.into_inner().unwrap();
    let ready = waits.iter().filter(|w| w.as_micros() < 100).count();
    println!("first uses served without a compile wait (<0.1 ms): {ready}");
    line("first-use wait", waits);
}
