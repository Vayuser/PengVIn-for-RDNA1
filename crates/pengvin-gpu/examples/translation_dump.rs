use std::collections::{BTreeSet, HashSet};

fn main() {
    let usage = || -> ! {
        eprintln!("usage: translation_dump GAME_DIR OUT_DIR [--target native|nvidia] (--compute K[,K...] | --words N[,N...] | --min-words N | --sizes)");
        std::process::exit(2);
    };
    let mut args = std::env::args_os().skip(1);
    let (Some(game), Some(out)) = (args.next(), args.next()) else { usage() };
    let out = std::path::PathBuf::from(out);
    let (mut target, mut named, mut wanted, mut min_words) = (None, false, BTreeSet::new(), None);
    let mut compute: BTreeSet<usize> = BTreeSet::new();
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
        + usize::from(sizes);
    if named && target.is_none() || ways != 1 {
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
    let (mut seen, mut found) = (HashSet::new(), BTreeSet::new());
    let asked: Vec<(usize, String)> = compute.iter().map(|&k| (k, format!("compute pipeline {k} of shaders.rpf"))).collect();
    // The whole catalogue, not the first-uses pass: that pass holds only the journal's
    // stages, and a stage asked for by index or size may be outside it.
    let jobs = pengvin_gpu::d3d12x::precompile::translation_requests_named(game.as_ref(), false, |_, named, key, translate| {
        let what = named.what;
        if !seen.insert(key) {
            return;
        }
        if !asked.is_empty() && !asked.iter().any(|(_, name)| name == what) {
            return;
        }
        let index = what
            .strip_prefix("compute pipeline ")
            .and_then(|rest| rest.strip_suffix(" of shaders.rpf"))
            .and_then(|k| k.parse::<usize>().ok());
        let (_, words) = translate();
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
        if asked.is_empty() && !wanted.contains(&words.len()) && min_words.is_none_or(|n| words.len() < n) {
            return;
        }
        let name = match index {
            Some(k) => format!("compute-{k}-{}.spv", words.len()),
            None => format!("{}-{}.spv", key[..4].iter().map(|b| format!("{b:02x}")).collect::<String>(), words.len()),
        };
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        match std::fs::write(out.join(&name), bytes) {
            Ok(()) => {
                println!("{name}");
                found.insert(index.filter(|k| compute.contains(k)).unwrap_or(words.len()));
            }
            Err(e) => eprintln!("{name}: {e}"),
        }
    });
    let jobs = match jobs {
        Ok(jobs) => jobs,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let missing: Vec<String> = wanted.iter().chain(&compute).filter(|n| !found.contains(n)).map(|n| n.to_string()).collect();
    eprintln!("{jobs} jobs, {} distinct stages, {} modules written", seen.len(), found.len());
    if !missing.is_empty() {
        eprintln!("nothing written for {} (check the target and paths.cache)", missing.join(", "));
        std::process::exit(1);
    }
}
