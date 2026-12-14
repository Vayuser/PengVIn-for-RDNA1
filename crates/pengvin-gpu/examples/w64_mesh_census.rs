use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use pengvin_probe::Mutex;

use pengvin_gpu::vk::host::nvidia_target;
use pengvin_shader::ShaderStage;
use pengvin_shader::harness::corpus::{Stage, stages};
use pengvin_shader::spirv::{program_id, uniform_w64_census};

fn spirv_val(bytes: &[u8]) -> &'static str {
    let Ok(mut child) = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return "no-spirv-val";
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(bytes);
    }
    match child.wait() {
        Ok(s) if s.success() => "valid",
        _ => "INVALID",
    }
}

struct Out {
    line: String,
    path: &'static str,
    refused: &'static str,
}

fn run(id: u32, pipelines: usize, s: &Stage, validate: bool, spv_out: Option<&PathBuf>) -> Out {
    let mut o = s.options.clone();
    o.target = nvidia_target();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| uniform_w64_census(&s.code, &o)));
    let (path, refused, cond, yields, offsets, shape, hif, hy, val, err) = match r {
        Err(_) => ("panic", "", "", String::new(), String::new(), String::new(), 0, 0, "-", "panic".to_string()),
        Ok((out, c)) => {
            let mut by: BTreeMap<&str, usize> = BTreeMap::new();
            for (_, why) in &c.refused_arm_yields {
                *by.entry(why).or_default() += 1;
            }
            let yields = by.iter().map(|(k, n)| format!("{k}:{n}")).collect::<Vec<_>>().join(",");
            let offsets = c
                .refused_arm_yields
                .iter()
                .take(6)
                .map(|(at, why)| format!("{at:#x}={why}"))
                .collect::<Vec<_>>()
                .join(",");
            let (val, err) = match &out {
                Ok(compiled) => {
                    let bytes = compiled.as_bytes();
                    if let Some(dir) = spv_out {
                        let _ = std::fs::write(dir.join(format!("{id:08x}.spv")), &bytes);
                    }
                    (if validate { spirv_val(&bytes) } else { "-" }, "-".to_string())
                }
                Err(e) => ("-", format!("{e}").replace(['\t', '\n'], " ")),
            };
            let path = if c.path.is_empty() { "no_coop_barrier" } else { c.path };
            let shape = c.refused_arm_shape.clone();
            (path, c.refused, c.refused_cond, yields, offsets, shape, c.hoisted_ifs, c.hoisted_yields, val, err)
        }
    };
    let dash = |x: &str| if x.is_empty() { "-".to_string() } else { x.to_string() };
    let stage = match s.options.stage {
        ShaderStage::Mesh => "ms",
        ShaderStage::Amplification => "as",
        ShaderStage::Compute => if s.options.wave64 { "cs64" } else { "cs32" },
        _ => "other",
    };
    Out {
        line: format!(
            "{id:08x}\t{pipelines}\t{stage}\t{path}\t{}\t{}\t{}\t{}\t{}\t{hif}\t{hy}\t{val}\t{err}\t{}",
            dash(refused),
            dash(cond),
            dash(&yields),
            dash(&offsets),
            dash(&shape),
            s.pso,
        ),
        path,
        refused,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dump) = args.first().map(PathBuf::from) else {
        eprintln!("usage: w64_mesh_census DUMP_DIR [--compute] [--threads N] [--only ID,ID] [--validate] [--spv-out DIR]");
        std::process::exit(2);
    };
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|k| args.get(k + 1).cloned());
    let threads: usize = flag("--threads").and_then(|t| t.parse().ok()).unwrap_or(4);
    let only: Option<Vec<u32>> = flag("--only").map(|ids| {
        ids.split(',').filter_map(|x| u32::from_str_radix(x.trim(), 16).ok()).collect()
    });
    let validate = args.iter().any(|a| a == "--validate");
    let compute = args.iter().any(|a| a == "--compute");
    let spv_out = flag("--spv-out").map(PathBuf::from);
    if let Some(d) = &spv_out {
        std::fs::create_dir_all(d).expect("spv-out dir");
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dump)
        .expect("dump dir")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    let mut progs: BTreeMap<u32, (usize, Stage)> = BTreeMap::new();
    for d in &dirs {
        for s in stages(d) {
            if compute {
                if s.options.stage != ShaderStage::Compute {
                    continue;
                }
            } else if !matches!(s.options.stage, ShaderStage::Mesh | ShaderStage::Amplification)
                || !s.options.wave64
            {
                continue;
            }
            let id = program_id(&s.code);
            if only.as_ref().is_some_and(|o| !o.contains(&id)) {
                continue;
            }
            progs.entry(id).and_modify(|e| e.0 += 1).or_insert((1, s));
        }
    }
    let list: Vec<(&u32, &(usize, Stage))> = progs.iter().collect();
    let next = Mutex::new(0usize);
    let results: Mutex<BTreeMap<u32, Out>> = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                loop {
                    let k = {
                        let mut n = next.lock().unwrap();
                        let k = *n;
                        *n += 1;
                        k
                    };
                    let Some(&(id, (pipes, s))) = list.get(k) else {
                        break;
                    };
                    let out = run(*id, *pipes, s, validate, spv_out.as_ref());
                    results.lock().unwrap().insert(*id, out);
                }
            });
        }
    });
    let results = results.into_inner().unwrap();
    let mut tally: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    println!("id\tpipelines\tstage\tpath\trefused\tcond\tarm_yields\tyield_offsets\tarm_shape\thoisted_ifs\thoisted_yields\tspirv_val\terror\tpso");
    for out in results.values() {
        println!("{}", out.line);
        *tally.entry((out.path, out.refused)).or_default() += 1;
    }
    for ((path, why), n) in &tally {
        eprintln!("{n}\t{path}\t{}", if why.is_empty() { "-" } else { why });
    }
    let kind = if compute { "compute" } else { "wave64 mesh/task" };
    eprintln!("{} distinct {kind} programs from {} folders", results.len(), dirs.len());
}
