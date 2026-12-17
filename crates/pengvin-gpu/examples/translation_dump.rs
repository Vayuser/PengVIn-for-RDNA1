use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

use pengvin_gpu::d3d12x::precompile::{self, Named};

/// The stage by the execution model of the module's entry point: a graphics pipeline holds several.
fn stage_of(words: &[u32]) -> &'static str {
    let mut at = 5;
    while at < words.len() {
        let (op, len) = (words[at] & 0xffff, (words[at] >> 16) as usize);
        if len == 0 {
            break;
        }
        if op == 15 {
            // OpEntryPoint
            return match words.get(at + 1) {
                Some(0) => "vertex",
                Some(1) => "tessellation control",
                Some(2) => "tessellation evaluation",
                Some(3) => "geometry",
                Some(4) => "fragment",
                Some(5) => "compute",
                Some(5267 | 5364) => "task",
                Some(5268 | 5365) => "mesh",
                _ => "other stage",
            };
        }
        at += len;
    }
    "no entry point"
}

fn main() {
    let usage = || -> ! {
        eprintln!("usage: translation_dump GAME_DIR OUT_DIR [--target native|nvidia] [--tally blocks|instructions] (--compute K[,K...] | --graphics K[,K...] | --words N[,N...] | --min-words N | --sizes)");
        eprintln!("--compute K translates pipeline K's variant without dispatch_threads; --graphics K, its shipped stages for their declared render targets");
        eprintln!("--tally needs the op-tally feature: cargo run --release -p pengvin-gpu --features op-tally --example translation_dump -- ...");
        std::process::exit(2);
    };
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(out)) = (args.next(), args.next()) else { usage() };
    let out = std::path::PathBuf::from(out);
    let (mut target, mut named, mut wanted, mut min_words) = (None, false, BTreeSet::new(), None);
    let mut compute: BTreeSet<usize> = BTreeSet::new();
    let mut graphics: BTreeSet<usize> = BTreeSet::new();
    let mut tally: Option<bool> = None;
    let mut sizes = false;
    while let Some(flag) = args.next() {
        if flag == "--sizes" {
            sizes = true;
            continue;
        }
        let Some(value) = args.next().and_then(|v| v.into_string().ok()) else { usage() };
        match flag.to_str() {
            Some("--target") => {
                named = true;
                target = pengvin_gpu::d3d12x::precompile::named_target(&value);
            }
            Some("--words") => {
                for n in value.split(',') {
                    let Ok(n) = n.trim().parse::<usize>() else { usage() };
                    wanted.insert(n);
                }
            }
            Some("--compute") => {
                for k in value.split(',') {
                    let Ok(k) = k.trim().parse::<usize>() else { usage() };
                    compute.insert(k);
                }
            }
            Some("--graphics") => {
                for k in value.split(',') {
                    let Ok(k) = k.trim().parse::<usize>() else { usage() };
                    graphics.insert(k);
                }
            }
            Some("--tally") => {
                if !pengvin_shader::spirv::op_tally::counts() {
                    usage();
                }
                tally = match value.as_str() {
                    "blocks" => Some(true),
                    "instructions" => Some(false),
                    _ => usage(),
                };
            }
            Some("--min-words") => {
                let Ok(n) = value.trim().parse::<usize>() else { usage() };
                min_words = Some(n);
            }
            _ => usage(),
        }
    }
    let ways = usize::from(!wanted.is_empty())
        + usize::from(min_words.is_some())
        + usize::from(!compute.is_empty())
        + usize::from(!graphics.is_empty())
        + usize::from(sizes);
    if named && target.is_none() || ways != 1 || sizes && tally.is_some() {
        usage();
    }
    if let Err(e) = std::fs::create_dir_all(&out) {
        eprintln!("{}: {e}", out.display());
        std::process::exit(2);
    }
    if let Some(target) = target {
        pengvin_gpu::d3d12x::precompile::translate_for(target);
    }
    eprintln!("translating for {:?}", pengvin_gpu::d3d12x::precompile::translation_target());
    let asked = !compute.is_empty() || !graphics.is_empty();
    let mut seen = HashSet::new();
    let (mut found, mut found_graphics, mut failed) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::<String>::new());
    let mut written = 0usize;
    let mut stage = |named: &Named, key: [u8; 32], translate: &dyn Fn() -> (Duration, Vec<u32>)| {
        let what = named.what;
        // A pipeline asked for by index gets every stage of its own, also one another pipeline shares.
        let owner = if asked { what.to_string() } else { String::new() };
        if !seen.insert((owner, key)) {
            return;
        }
        let index = what
            .strip_prefix("compute pipeline ")
            .and_then(|rest| rest.strip_suffix(" of shaders.rpf"))
            .and_then(|k| k.parse::<usize>().ok());
        if tally.is_some() {
            pengvin_shader::spirv::op_tally::start();
        }
        let (_, words) = translate();
        let counted = tally.map(|_| pengvin_shader::spirv::op_tally::take());
        let graphics_index = what.strip_prefix("graphics pipeline ").and_then(|rest| rest.strip_suffix(" of shaders.rpf")).and_then(|k| k.parse::<usize>().ok());
        if sizes {
            let shape = pengvin_shader::spirv_shape(&words);
            let key: String = key[..4].iter().map(|b| format!("{b:02x}")).collect();
            let mut counts = std::collections::BTreeMap::<u32, usize>::new();
            let mut at = 5;
            while at < words.len() {
                let (op, len) = (words[at] & 0xffff, (words[at] >> 16) as usize);
                if len == 0 {
                    break;
                }
                *counts.entry(op).or_default() += 1;
                at += len;
            }
            let opcodes: Vec<String> = counts.iter().map(|(op, n)| format!("{op}:{n}")).collect();
            let native = named.native.map_or("-".to_string(), |(bytes, wave64, hash)| {
                let hash: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
                format!("{bytes}:{}:{hash}", if wave64 { 64 } else { 32 })
            });
            println!(
                "{} {} {} {} {key} {} {native} {what}",
                shape.words,
                shape.blocks,
                shape.selects,
                shape.phis,
                opcodes.join(",")
            );
            return;
        }
        if !asked && !wanted.contains(&words.len()) && min_words.is_none_or(|n| words.len() < n) {
            return;
        }
        if words.is_empty() {
            // The translation printed why it refused: there is no module to dump or to tally.
            eprintln!("{what}: a stage was refused, nothing written for it");
            if asked {
                failed.insert(what.to_string());
            }
            return;
        }
        let name = match index {
            Some(k) => format!("compute-{k}-{}.spv", words.len()),
            None => format!("{}-{}.spv", key[..4].iter().map(|b| format!("{b:02x}")).collect::<String>(), words.len()),
        };
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        match std::fs::write(out.join(&name), bytes) {
            Ok(()) => {
                if let (Some(by_blocks), Some(counted)) = (tally, &counted) {
                    println!("# {what}, {}, {} words in the module", stage_of(&words), words.len());
                    print!("{}", pengvin_shader::spirv::op_tally::table(counted, by_blocks));
                }
                println!("{name}");
                written += 1;
                found.insert(index.filter(|k| compute.contains(k)).unwrap_or(words.len()));
                found_graphics.extend(graphics_index.filter(|k| graphics.contains(k)));
            }
            Err(e) => {
                // Whatever picked the stage, by index, by size or by --min-words, a module not written fails the run.
                eprintln!("{name}: {e}");
                failed.insert(what.to_string());
            }
        }
    };
    let walked = if asked {
        // By index, each pipeline under its own name: the catalogue walk keeps one pipeline per source and per
        // key, so a pipeline asked for could arrive under another's name or not at all.
        let graphics: Vec<usize> = graphics.iter().copied().collect();
        let compute: Vec<usize> = compute.iter().copied().collect();
        precompile::translation_requests_asked(game.as_ref(), &graphics, &compute, |named, key, translate| stage(named, key, translate))
            .map(|unprepared| (None, unprepared))
    } else {
        // The whole catalogue, not the first-uses pass: that pass holds only the journal's
        // stages, and a stage asked for by size may be outside it.
        precompile::translation_requests_named(game.as_ref(), false, |_, named, key, translate| stage(named, key, translate))
            .map(|jobs| (Some(jobs), Vec::new()))
    };
    let (jobs, unprepared) = match walked {
        Ok(walked) => walked,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    for (what, why) in unprepared {
        eprintln!("{what}: not translated: {why}");
        failed.insert(what);
    }
    let missing: Vec<String> = wanted
        .iter()
        .chain(&compute)
        .filter(|n| !found.contains(n))
        .map(|n| n.to_string())
        .chain(graphics.iter().filter(|n| !found_graphics.contains(n)).map(|n| format!("graphics {n}")))
        .collect();
    match jobs {
        Some(jobs) => eprintln!("{jobs} jobs, {} distinct stages, {written} modules written", seen.len()),
        None => eprintln!("{} stages, {written} modules written", seen.len()),
    }
    if !missing.is_empty() {
        eprintln!("nothing written for {} (check the target and paths.cache)", missing.join(", "));
    }
    if !failed.is_empty() {
        eprintln!("not every stage was written for {}", failed.iter().cloned().collect::<Vec<_>>().join(", "));
    }
    if !missing.is_empty() || !failed.is_empty() {
        std::process::exit(1);
    }
}
