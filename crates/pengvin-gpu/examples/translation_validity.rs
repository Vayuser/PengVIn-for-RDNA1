use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::process::{Command, Stdio};
use pengvin_probe::Mutex;
use std::sync::mpsc::sync_channel;

use pengvin_shader::Target;
use pengvin_shader::spirv::{Descriptors, RayNodes};

const OP_EXT_INST_IMPORT: u32 = 11;
const OP_FUNCTION: u32 = 54;

fn imports(words: &[u32]) -> Vec<String> {
    let mut sets = Vec::new();
    let mut at = 5;
    while at < words.len() {
        let (op, count) = (words[at] & 0xffff, (words[at] >> 16) as usize);
        if count == 0 || at + count > words.len() || op == OP_FUNCTION {
            break;
        }
        if op == OP_EXT_INST_IMPORT && count >= 2 {
            let bytes: Vec<u8> = words[at + 2..at + count]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect();
            let name = bytes.split(|&b| b == 0).next().unwrap_or_default();
            sets.push(String::from_utf8_lossy(name).into_owned());
        }
        at += count;
    }
    sets
}

fn has(target: &Target, name: &str) -> bool {
    match name {
        "GLSL.std.450" => true,
        "RADV.raw_desc" => target.descriptors == Descriptors::Raw,
        "RADV.bvh64" => target.ray_nodes == RayNodes::Native,
        "RADV.alu" => target.turns || target.native_mix_f16,
        _ => false,
    }
}

fn invalid(bytes: &[u8]) -> Option<String> {
    let mut child = match Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Some(format!("spirv-val failed: {e}")),
    };
    // A module spirv-val rejects early closes its input before all of it is written.
    let _ = child.stdin.take().expect("piped").write_all(bytes);
    match child.wait_with_output() {
        Ok(out) if out.status.success() => None,
        Ok(out) => Some(
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("spirv-val failed")
                .to_owned(),
        ),
        Err(e) => Some(format!("spirv-val failed: {e}")),
    }
}

#[derive(Default)]
struct Found {
    valid: usize,
    radv: usize,
    failed: Vec<(String, String)>,
    sets: BTreeMap<String, usize>,
}

fn main() {
    let usage = || -> ! {
        eprintln!("usage: translation_validity GAME_DIR [--target native|nvidia]");
        std::process::exit(2);
    };
    let mut args = std::env::args_os().skip(1);
    let Some(game) = args.next() else { usage() };
    let named = match (args.next(), args.next(), args.next()) {
        (None, None, None) => None,
        (Some(flag), Some(name), None) if flag == "--target" => {
            let Some(named) = name
                .to_str()
                .and_then(pengvin_gpu::d3d12x::precompile::named_target)
            else {
                usage()
            };
            Some(named)
        }
        _ => usage(),
    };
    if let Err(e) = Command::new("spirv-val")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        eprintln!("spirv-val (SPIRV-Tools) not found: {e}");
        std::process::exit(2);
    }
    if let Some(named) = named {
        pengvin_gpu::d3d12x::precompile::translate_for(named);
    }
    let target = pengvin_gpu::d3d12x::precompile::translation_target();
    let started = std::time::Instant::now();
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let found = Mutex::new(Found::default());
    let (send, receive) = sync_channel::<([u8; 32], Vec<u32>)>(64);
    let receive = Mutex::new(receive);
    let mut digests: BTreeMap<[u8; 32], blake3::Hash> = BTreeMap::new();
    let mut refused: BTreeSet<[u8; 32]> = BTreeSet::new();
    let mut requests = 0usize;
    let jobs = std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            scope.spawn(|| {
                loop {
                    let Ok((key, words)) = receive.lock().unwrap().recv() else {
                        return;
                    };
                    let sets = imports(&words);
                    let lacked = sets.iter().find(|set| !has(&target, set));
                    let radv = sets.iter().any(|set| set.starts_with("RADV."));
                    let reason = match lacked {
                        Some(set) => Some(format!("imports {set}, which the target's host lacks")),
                        None if radv => None,
                        None => invalid(
                            &words
                                .iter()
                                .flat_map(|w| w.to_le_bytes())
                                .collect::<Vec<u8>>(),
                        ),
                    };
                    let mut found = found.lock().unwrap();
                    for set in sets {
                        *found.sets.entry(set).or_default() += 1;
                    }
                    match reason {
                        Some(reason) => found.failed.push((hex(&key), reason)),
                        None if radv => found.radv += 1,
                        None => found.valid += 1,
                    }
                }
            });
        }
        let jobs = pengvin_gpu::d3d12x::precompile::translation_requests(
            game.as_ref(),
            false,
            |_, key, translate| {
                requests += 1;
                if digests.contains_key(&key) || refused.contains(&key) {
                    return;
                }
                let (_, words) = translate();
                if words.is_empty() {
                    refused.insert(key);
                    return;
                }
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                digests.insert(key, blake3::hash(&bytes));
                send.send((key, words)).expect("a validating thread");
            },
        );
        drop(send);
        jobs
    });
    let jobs = match jobs {
        Ok(jobs) => jobs,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let mut found = found.into_inner().unwrap();
    found.failed.sort();
    for (key, reason) in &found.failed {
        println!("{key} {reason}");
    }
    for key in &refused {
        println!("{} refused by the translator", hex(key));
    }
    let mut all = blake3::Hasher::new();
    for (key, module) in &digests {
        all.update(key);
        all.update(module.as_bytes());
    }
    eprintln!("{target:?}");
    eprintln!(
        "{jobs} jobs, {requests} stage requests, {} distinct modules, {} refused: {} valid, {} left to the driver with a set of RADV's, {} failed ({:.0} s)",
        digests.len(),
        refused.len(),
        found.valid,
        found.radv,
        found.failed.len(),
        started.elapsed().as_secs_f64()
    );
    for (set, modules) in &found.sets {
        eprintln!("{modules} import {set}");
    }
    eprintln!("digest {}", all.finalize().to_hex());
    if digests.is_empty() {
        eprintln!("no modules translated (check GAME_DIR and paths.cache)");
    }
    if !found.failed.is_empty() || !refused.is_empty() || digests.is_empty() {
        std::process::exit(1);
    }
}
