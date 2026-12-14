use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use pengvin_shader::ShaderStage;
use pengvin_shader::gfx10::exec::{Program, Trap};
use pengvin_shader::harness::generate::{Outcome, Seed, run};
use pengvin_shader::harness::{Layout, corpus};

fn main() {
    let dir = std::env::args().nth(1).unwrap_or("/mnt/Games/pengvin-data/pso-dump".into());
    let limit: usize = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&dir).expect("dump dir").flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.truncate(limit);
    let cursor = AtomicUsize::new(0);
    let seen = Mutex::new(std::collections::HashSet::new());
    let tally: Mutex<BTreeMap<String, (usize, String)>> = Mutex::new(BTreeMap::new());
    let covered = AtomicUsize::new(0);
    let total = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(d) = dirs.get(i) else { break };
                    for stage in corpus::stages(d) {
                        if !seen.lock().unwrap().insert((stage.code.clone(), stage.options.wave64)) {
                            continue;
                        }
                        let Ok(program) = Program::new(&stage.code, stage.options.wave64).map(|p| p.starting(stage.options.float_mode).with_vgprs(stage.options.vgprs)) else {
                            continue;
                        };
                        let layout = Layout::of(&program);
                        let full = stage.options.stage != ShaderStage::Pixel;
                        let mut hit = vec![false; program.insts.len()];
                        for salt in 0..6u32 {
                            let seed = Seed::new(salt.wrapping_mul(0x9E37_79B9) ^ 0x1234, program.lanes(), full);
                            let key = match run(&program, &layout, seed, 0x4400_0000, 65536, 200_000) {
                                Outcome::Ready(r) => {
                                    for (k, c) in r.fx.covered.iter().enumerate() {
                                        hit[k] |= *c;
                                    }
                                    "ok".to_string()
                                }
                                Outcome::Rejected(Trap::Unsupported { what, .. }) => format!("unsupported {what}"),
                                Outcome::Rejected(Trap::Limit { .. }) => "limit".into(),
                                Outcome::Rejected(Trap::Jump { .. }) => "jump".into(),
                                Outcome::Rejected(Trap::Fault { offset, .. }) => {
                                    let name = program.index(offset).and_then(|k| program.insts[k].name()).unwrap_or("?");
                                    format!("fault {}", name.split('_').take(2).collect::<Vec<_>>().join("_"))
                                }
                            };
                            let mut t = tally.lock().unwrap();
                            let e = t.entry(key).or_insert((0, format!("{}/{}", stage.pso, stage.label)));
                            e.0 += 1;
                        }
                        covered.fetch_add(hit.iter().filter(|h| **h).count(), Ordering::Relaxed);
                        total.fetch_add(hit.len(), Ordering::Relaxed);
                    }
                }
            });
        }
    });
    for (k, (n, ex)) in tally.lock().unwrap().iter() {
        println!("{n:>8}  {k}  [{ex}]");
    }
    println!("instructions covered {} of {}", covered.load(Ordering::Relaxed), total.load(Ordering::Relaxed));
}
