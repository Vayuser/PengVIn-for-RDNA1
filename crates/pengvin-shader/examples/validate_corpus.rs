//!   cargo run --release -p pengvin-shader --example validate_corpus -- [DUMP_DIR] [--limit N] [--no-val] [--threads N] [--host gfx10.3|gfx11|gfx12] [--emit DIR]

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use pengvin_shader::native::{header, primitive_header};
use pengvin_shader::{HostGfx, ShaderOptions, ShaderStage, translate_gfx10_to_spirv};

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn find_piece(dir: &Path, word: usize) -> Option<Vec<u8>> {
    let prefix = format!("w{word}_");
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let name = e.file_name().into_string().ok()?;
        name.starts_with(&prefix)
            .then(|| std::fs::read(e.path()).ok())
            .flatten()
    })
}

fn trim_code(code: Vec<u8>, meta: &[u8]) -> Vec<u8> {
    if let Some(dwords) = u32_at(meta, 8) {
        let len = (dwords as usize) * 4;
        if len > 0 && len <= code.len() {
            return code[..len].to_vec();
        }
    }
    code
}

struct StageJob {
    pso_name: String,
    stage_label: &'static str,
    code: Vec<u8>,
    options: ShaderOptions,
}

fn extract_pso_stages(dir: &Path) -> Vec<StageJob> {
    let pso_name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut jobs = Vec::new();

    if pso_name.starts_with("218_") {
        let Some(packet) = find_piece(dir, 1) else {
            return jobs;
        };
        let Some(code_raw) = find_piece(dir, 5) else {
            return jobs;
        };
        let Some(meta) = find_piece(dir, 7) else {
            return jobs;
        };
        let code = trim_code(code_raw, &meta);
        let wave64 = u16_at(&packet, 0x12).is_none_or(|f| (f & 0x10) == 0);
        let rsrc1 = u32_at(&packet, 0x14).unwrap_or(0);
        let rsrc2 = u32_at(&packet, 0x18).unwrap_or(0);
        let granules = (rsrc1 & 0x3F) + 1;
        let vgprs = (granules * if wave64 { 4 } else { 8 }).min(256) as u16;
        let tx = u16_at(&packet, 0x0C).unwrap_or(64).max(1) as u32;
        let ty = u16_at(&packet, 0x0E).unwrap_or(1).max(1) as u32;
        let tz = u16_at(&packet, 0x10).unwrap_or(1).max(1) as u32;
        let lds_bytes = ((rsrc2 >> 15) & 0x1FF) * 512;
        let user_sgprs = ((rsrc2 >> 1) & 0x1F) as u8;

        let options = ShaderOptions {
            stage: ShaderStage::Compute,
            wave64,
            vgprs,
            float_mode: pengvin_shader::native::float_mode(rsrc1),
            workgroup_size: [tx, ty, tz],
            lds_bytes,
            user_sgpr_count: user_sgprs,
            compute_rsrc2: rsrc2,
            ..ShaderOptions::default()
        };
        jobs.push(StageJob {
            pso_name,
            stage_label: "cs",
            code,
            options,
        });
    } else if pso_name.starts_with("1c8_") {
        let hdr = find_piece(dir, 1).unwrap_or_default();
        let has_prim = find_piece(dir, 13).is_some();
        let mut read: Option<(Vec<u32>, u32, Vec<(u8, u8)>)> = None;

        if let (Some(code_raw), Some(meta)) = (find_piece(dir, 5), find_piece(dir, 7)) {
            let code = trim_code(code_raw, &meta);
            let (in_addr_off, in_ctrl_off, z_fmt_off, db_ctrl_off, col_fmt_off, sh_mask_off) =
                if has_prim {
                    (
                        primitive_header::PS_INPUT_ADDR,
                        primitive_header::PS_IN_CONTROL,
                        primitive_header::Z_FORMAT,
                        primitive_header::DB_SHADER_CONTROL,
                        primitive_header::COL_FORMAT,
                        header::SHADER_MASK + primitive_header::STATE_SHIFT,
                    )
                } else {
                    (
                        header::PS_INPUT_ADDR,
                        header::PS_IN_CONTROL,
                        header::Z_FORMAT,
                        header::DB_SHADER_CONTROL,
                        header::COL_FORMAT,
                        header::SHADER_MASK,
                    )
                };
            let ps_in_ctrl = u32_at(&hdr, in_ctrl_off).unwrap_or(0);
            let wave64 = (ps_in_ctrl & header::PS_W32) == 0;
            let cntl_at = if has_prim { primitive_header::PS_INPUT_CNTL } else { header::PS_INPUT_CNTL };
            let cntl: Vec<u32> = (0..(ps_in_ctrl & 0x3f) as usize)
                .map(|k| u32_at(&hdr, cntl_at + 4 * k).unwrap_or(0))
                .collect();
            if let Err(e) = pengvin_shader::native::interpolation_matches(&code, &cntl, ps_in_ctrl, wave64) {
                eprintln!("{pso_name} ps refused: {e}");
            }
            let rsrc1 = u32_at(&hdr, header::PS_RSRC1).unwrap_or(0);
            let granules = (rsrc1 & 0x3F) + 1;
            let vgprs = (granules * if wave64 { 4 } else { 8 }).min(256) as u16;
            let mode_cntl_off = header::PA_SC_MODE_CNTL_1 + if has_prim { primitive_header::STATE_SHIFT } else { 0 };
            let mut options = ShaderOptions {
                stage: ShaderStage::Pixel,
                wave64,
                vgprs,
                float_mode: pengvin_shader::native::float_mode(rsrc1),
                ps_input_addr: u32_at(&hdr, in_addr_off).unwrap_or(0),
                ps_in_control: ps_in_ctrl,
                ps_col_format: u32_at(&hdr, col_fmt_off).unwrap_or(0),
                ps_shader_mask: u32_at(&hdr, sh_mask_off).unwrap_or(0),
                ps_z_format: u32_at(&hdr, z_fmt_off).unwrap_or(0),
                db_shader_control: u32_at(&hdr, db_ctrl_off).unwrap_or(0),
                ps_per_sample: u32_at(&hdr, mode_cntl_off).is_some_and(|m| m & header::PS_ITER_SAMPLE != 0),
                ps_input_cntl: cntl.clone(),
                user_sgpr_count: (u32_at(&hdr, if has_prim { primitive_header::PS_RSRC2 } else { header::PS_RSRC2 })
                    .unwrap_or(16 << 1)
                    >> 1
                    & 0x1f) as u8,
                ..ShaderOptions::default()
            };
            let splits = pengvin_shader::spirv::pixel_splits(&code, &cntl, ps_in_ctrl, &options);
            options.ps_input_splits = splits.clone();
            read = Some((cntl, ps_in_ctrl, splits));
            jobs.push(StageJob {
                pso_name: pso_name.clone(),
                stage_label: "ps",
                code,
                options,
            });
        }

        if let (Some(code_raw), Some(meta)) = (find_piece(dir, 9), find_piece(dir, 11)) {
            let code = trim_code(code_raw, &meta);
            let rsrc1 = u32_at(&hdr, header::VS_RSRC1).unwrap_or(0);
            let granules = (rsrc1 & 0x3F) + 1;
            let vgprs = (granules * 4).min(256) as u16;
            let mut options = ShaderOptions {
                stage: ShaderStage::Vertex,
                wave64: true,
                vgprs,
                float_mode: pengvin_shader::native::float_mode(rsrc1),
                vs_pos_format: u32_at(&hdr, header::POS_FORMAT).unwrap_or(0),
                vs_clip_cntl: u32_at(&hdr, header::CLIP_CNTL).unwrap_or(0),
                ..ShaderOptions::default()
            };
            if let Some((cntl, ctrl, splits)) = &read {
                pengvin_shader::spirv::read_by_pixel(&mut options, cntl, *ctrl, u32_at(&hdr, header::VS_OUT_CONFIG).unwrap_or(0), splits);
            }
            jobs.push(StageJob {
                pso_name: pso_name.clone(),
                stage_label: "vs",
                code,
                options,
            });
        }

        if let (Some(code_raw), Some(meta)) = (find_piece(dir, 13), find_piece(dir, 15)) {
            match pengvin_shader::native::primitive_stage(
                &hdr,
                pengvin_shader::native::GraphicsPieces { code: &code_raw, meta: &meta },
            ) {
                Ok(p) => {
                    let mut options = ShaderOptions {
                        stage: ShaderStage::Mesh,
                        wave64: p.wave64,
                        vgprs: p.vgprs,
                        float_mode: p.float_mode,
                        workgroup_size: [p.threads, 1, 1],
                        lds_bytes: p.lds_bytes,
                        user_sgpr_count: p.user_sgprs,
                        mesh_max_vertices: p.max_vertices,
                        mesh_max_primitives: p.max_primitives,
                        mesh_topology: match p.topology {
                            0 => pengvin_shader::spirv::MeshTopology::Points,
                            1 => pengvin_shader::spirv::MeshTopology::Lines,
                            _ => pengvin_shader::spirv::MeshTopology::Triangles,
                        },
                        ngg_es_verts: p.es_verts,
                        vs_pos_format: p.pos_format,
                        vs_clip_cntl: p.clip_cntl,
                        ..ShaderOptions::default()
                    };
                    if let Some((cntl, ctrl, splits)) = &read {
                        pengvin_shader::spirv::read_by_pixel(
                            &mut options,
                            cntl,
                            *ctrl,
                            u32_at(&hdr, primitive_header::VS_OUT_CONFIG).unwrap_or(0),
                            splits,
                        );
                    }
                    jobs.push(StageJob {
                        pso_name,
                        stage_label: "prim",
                        code: p.code,
                        options,
                    });
                }
                Err(e) => eprintln!("{pso_name} prim refused: {e}"),
            }
        }
    }

    jobs
}

fn run_spirv_val(bytes: &[u8]) -> Result<(), String> {
    let mut child = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn spirv-val: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(bytes);
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for spirv-val: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(err)
    }
}

fn hash_bytes(stage: &str, bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    stage.hash(&mut h);
    bytes.hash(&mut h);
    h.finish()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut dump_dir = PathBuf::from("/mnt/Games/pengvin-data/pso-dump");
    let mut limit: Option<usize> = None;
    let mut no_val = false;
    let mut emit: Option<PathBuf> = None;
    let mut host_gfx = HostGfx::Gfx12;
    let mut num_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8);

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => {
                i += 1;
                limit = args.get(i).and_then(|s| s.parse().ok());
            }
            "--no-val" => no_val = true,
            "--emit" => {
                i += 1;
                emit = args.get(i).map(PathBuf::from);
            }
            "--host" => {
                i += 1;
                host_gfx = match args.get(i).map(String::as_str) {
                    Some("gfx10.3") => HostGfx::Gfx10_3,
                    Some("gfx11") => HostGfx::Gfx11,
                    Some("gfx12") => HostGfx::Gfx12,
                    other => panic!("--host takes gfx10.3, gfx11 or gfx12, not {other:?}"),
                };
            }
            "--threads" => {
                i += 1;
                if let Some(n) = args.get(i).and_then(|s| s.parse().ok()) {
                    num_threads = n;
                }
            }
            p if !p.starts_with('-') => dump_dir = PathBuf::from(p),
            _ => {}
        }
        i += 1;
    }

    let t0 = Instant::now();
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dump_dir)
        .expect("read dump_dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    if let Some(n) = limit {
        dirs.truncate(n);
    }
    let total_psos = dirs.len();
    println!(
        "Scanning {} PSO directories from {} using {} threads (spirv-val={}, host={:?})...",
        total_psos,
        dump_dir.display(),
        num_threads,
        !no_val,
        host_gfx
    );

    let cursor = AtomicUsize::new(0);
    let stages_total = AtomicUsize::new(0);
    let translate_ok = AtomicUsize::new(0);
    let translate_err = AtomicUsize::new(0);
    let val_ok = AtomicUsize::new(0);
    let val_err = AtomicUsize::new(0);
    let val_cached_ok = AtomicUsize::new(0);

    let stage_counts: Mutex<BTreeMap<&'static str, (usize, usize, usize)>> =
        Mutex::new(BTreeMap::new());
    let translate_errors: Mutex<BTreeMap<String, (usize, String)>> = Mutex::new(BTreeMap::new());
    let val_errors: Mutex<BTreeMap<String, (usize, String)>> = Mutex::new(BTreeMap::new());
    let validated_hashes: Mutex<HashMap<u64, Result<(), String>>> = Mutex::new(HashMap::new());
    let shapes: Mutex<BTreeMap<(&'static str, &'static str), (usize, String)>> =
        Mutex::new(BTreeMap::new());

    std::thread::scope(|s| {
        for _ in 0..num_threads {
            s.spawn(|| {
                loop {
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    if idx >= dirs.len() {
                        break;
                    }
                    let jobs = extract_pso_stages(&dirs[idx]);
                    for mut job in jobs {
                        job.options.target.gfx = host_gfx;
                        stages_total.fetch_add(1, Ordering::Relaxed);
                        if let Ok(shape) =
                            pengvin_shader::spirv::control_flow_shape(&job.code, job.options.wave64)
                        {
                            shapes
                                .lock()
                                .unwrap()
                                .entry((job.stage_label, shape.plan))
                                .or_insert_with(|| (0, job.pso_name.clone()))
                                .0 += 1;
                        }

                        let prod_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            translate_gfx10_to_spirv(&job.code, &job.options)
                        }));
                        let prod_ok = match prod_res {
                            Ok(Ok(compiled)) => {
                                if let Some(dir) = &emit {
                                    let id = pengvin_shader::spirv::program_id(&job.code);
                                    let _ = std::fs::write(dir.join(format!("{id:08x}.spv")), compiled.as_bytes());
                                }
                                compiled.words.len() >= 5 && compiled.words[0] == 0x0723_0203
                            }
                            Ok(Err(e)) => {
                                let msg = normalize_err(&e.to_string());
                                let mut map = translate_errors.lock().unwrap();
                                map.entry(msg)
                                    .and_modify(|(c, _)| *c += 1)
                                    .or_insert((1, format!("{}/{}", job.pso_name, job.stage_label)));
                                false
                            }
                            Err(p) => {
                                let msg = format!(
                                    "PANIC: {}",
                                    p.downcast_ref::<&str>()
                                        .copied()
                                        .or_else(|| p.downcast_ref::<String>().map(|s| s.as_str()))
                                        .unwrap_or("unknown")
                                );
                                let mut map = translate_errors.lock().unwrap();
                                map.entry(msg)
                                    .and_modify(|(c, _)| *c += 1)
                                    .or_insert((1, format!("{}/{}", job.pso_name, job.stage_label)));
                                false
                            }
                        };

                        if !prod_ok {
                            translate_err.fetch_add(1, Ordering::Relaxed);
                            let mut sc = stage_counts.lock().unwrap();
                            sc.entry(job.stage_label).or_default().0 += 1;
                            continue;
                        }

                        let mut val_opts = job.options.clone();
                        val_opts.strip_custom_ext_for_validation = true;
                        let val_compiled =
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                translate_gfx10_to_spirv(&job.code, &val_opts)
                            })) {
                                Ok(Ok(c)) => c,
                                Ok(Err(e)) => {
                                    translate_err.fetch_add(1, Ordering::Relaxed);
                                    let msg = normalize_err(&e.to_string());
                                    let mut map = translate_errors.lock().unwrap();
                                    map.entry(msg)
                                        .and_modify(|(c, _)| *c += 1)
                                        .or_insert((
                                            1,
                                            format!("{}/{}", job.pso_name, job.stage_label),
                                        ));
                                    let mut sc = stage_counts.lock().unwrap();
                                    sc.entry(job.stage_label).or_default().0 += 1;
                                    continue;
                                }
                                Err(p) => {
                                    translate_err.fetch_add(1, Ordering::Relaxed);
                                    let msg = format!(
                                        "PANIC(val): {}",
                                        p.downcast_ref::<&str>()
                                            .copied()
                                            .or_else(|| p
                                                .downcast_ref::<String>()
                                                .map(|s| s.as_str()))
                                            .unwrap_or("unknown")
                                    );
                                    let mut map = translate_errors.lock().unwrap();
                                    map.entry(msg)
                                        .and_modify(|(c, _)| *c += 1)
                                        .or_insert((
                                            1,
                                            format!("{}/{}", job.pso_name, job.stage_label),
                                        ));
                                    let mut sc = stage_counts.lock().unwrap();
                                    sc.entry(job.stage_label).or_default().0 += 1;
                                    continue;
                                }
                            };

                        translate_ok.fetch_add(1, Ordering::Relaxed);

                        let is_valid = if no_val {
                            true
                        } else {
                            let spv_bytes = val_compiled.as_bytes();
                            let h = hash_bytes(job.stage_label, &spv_bytes);
                            let cached = validated_hashes.lock().unwrap().get(&h).cloned();
                            match cached {
                                Some(Ok(())) => {
                                    val_cached_ok.fetch_add(1, Ordering::Relaxed);
                                    true
                                }
                                Some(Err(e)) => {
                                    let msg = normalize_val_err(&e);
                                    let mut map = val_errors.lock().unwrap();
                                    map.entry(msg).and_modify(|(c, _)| *c += 1).or_insert((
                                        1,
                                        format!("{}/{}", job.pso_name, job.stage_label),
                                    ));
                                    false
                                }
                                None => {
                                    let r = run_spirv_val(&spv_bytes);
                                    validated_hashes.lock().unwrap().insert(h, r.clone());
                                    match r {
                                        Ok(()) => true,
                                        Err(e) => {
                                            let msg = normalize_val_err(&e);
                                            let mut map = val_errors.lock().unwrap();
                                            map.entry(msg)
                                                .and_modify(|(c, _)| *c += 1)
                                                .or_insert((
                                                    1,
                                                    format!(
                                                        "{}/{}",
                                                        job.pso_name, job.stage_label
                                                    ),
                                                ));
                                            false
                                        }
                                    }
                                }
                            }
                        };

                        if is_valid {
                            val_ok.fetch_add(1, Ordering::Relaxed);
                        } else {
                            val_err.fetch_add(1, Ordering::Relaxed);
                        }

                        let mut sc = stage_counts.lock().unwrap();
                        let entry = sc.entry(job.stage_label).or_default();
                        entry.0 += 1;
                        entry.1 += 1;
                        if is_valid {
                            entry.2 += 1;
                        }
                    }
                }
            });
        }
    });

    let elapsed = t0.elapsed().as_secs_f64();
    let tot = stages_total.load(Ordering::Relaxed);
    let tok = translate_ok.load(Ordering::Relaxed);
    let terr = translate_err.load(Ordering::Relaxed);
    let vok = val_ok.load(Ordering::Relaxed);
    let verr = val_err.load(Ordering::Relaxed);
    let unique_validated = validated_hashes.lock().unwrap().len();

    println!("\n=== CORPUS VALIDATION SUMMARY ({elapsed:.2}s) ===");
    println!("PSO directories scanned : {total_psos}");
    println!("Total shader stages     : {tot}");
    println!(
        "Translation             : {tok}/{tot} OK ({:.2}%), {terr} errors",
        100.0 * tok as f64 / tot.max(1) as f64
    );
    if !no_val {
        println!(
            "spirv-val (vulkan1.3)   : {vok}/{tot} OK ({:.2}%), {verr} errors ({unique_validated} unique binaries validated)",
            100.0 * vok as f64 / tot.max(1) as f64
        );
    }
    println!("\nPer stage:");
    for (st, (n, t, v)) in stage_counts.lock().unwrap().iter() {
        println!(
            "  {st:<5}: total={n:<6} translate={t:<6} ({:.2}%)  spirv-val={v:<6} ({:.2}%)",
            100.0 * *t as f64 / (*n).max(1) as f64,
            100.0 * *v as f64 / (*n).max(1) as f64
        );
    }

    println!("\nControl flow:");
    for ((st, plan), (n, ex)) in shapes.lock().unwrap().iter() {
        println!("  {st:<5} {plan:<28} {n:<6} [{ex}]");
    }

    let t_errs = translate_errors.lock().unwrap();
    if !t_errs.is_empty() {
        println!("\n=== TRANSLATION ERRORS ({} distinct) ===", t_errs.len());
        let mut sorted: Vec<_> = t_errs.iter().collect();
        sorted.sort_by_key(|r| std::cmp::Reverse(r.1.0));
        for (msg, (cnt, ex)) in sorted.iter().take(40) {
            println!("  {cnt:>6}x  [{ex}]  {msg}");
        }
    }

    let v_errs = val_errors.lock().unwrap();
    if !v_errs.is_empty() {
        println!("\n=== SPIRV-VAL ERRORS ({} distinct) ===", v_errs.len());
        let mut sorted: Vec<_> = v_errs.iter().collect();
        sorted.sort_by_key(|r| std::cmp::Reverse(r.1.0));
        for (msg, (cnt, ex)) in sorted.iter().take(40) {
            println!("  {cnt:>6}x  [{ex}]  {msg}");
        }
    }

    if terr > 0 || verr > 0 {
        std::process::exit(1);
    }
}

fn normalize_err(s: &str) -> String {
    if let Some(idx) = s.find(" at 0x")
        && let Some(colon) = s[idx..].find(": ")
    {
        return format!("{}{}", &s[..idx], &s[idx + colon..]);
    }
    s.to_string()
}

fn normalize_val_err(s: &str) -> String {
    let first_line = s.lines().next().unwrap_or(s);
    let mut out = String::with_capacity(first_line.len());
    let bytes = first_line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push_str("%ID");
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
        } else if bytes[i] == b'[' {
            out.push('[');
            i += 1;
            while i < bytes.len() && bytes[i] != b']' {
                i += 1;
            }
        } else if bytes[i].is_ascii_digit() {
            out.push('#');
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}
