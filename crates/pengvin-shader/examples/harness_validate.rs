use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use pengvin_shader::harness::{Mode, corpus};
use pengvin_shader::{HostGfx, translate_gfx10_to_spirv};

fn val(bytes: &[u8]) -> Result<(), String> {
    let mut child = Command::new("spirv-val")
        .args(["--target-env", "vulkan1.3", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    child.stdin.take().unwrap().write_all(bytes).ok();
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("").to_string()) }
}

fn main() {
    let limit: usize = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let trace = std::env::args().nth(2).is_some();
    let mut dirs: Vec<PathBuf> = std::fs::read_dir("/mnt/Games/pengvin-data/pso-dump").unwrap().flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs.truncate(limit);
    let cursor = AtomicUsize::new(0);
    let (ok, bad, refused) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let errors: Mutex<std::collections::BTreeMap<String, (usize, String)>> = Mutex::new(Default::default());
    let seen = Mutex::new(std::collections::HashSet::new());
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(8, |n| n.get()) {
            s.spawn(|| {
                loop {
                    let i = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(d) = dirs.get(i) else { break };
                    for mut stage in corpus::stages(d) {
                        if !seen.lock().unwrap().insert((stage.code.clone(), stage.label)) {
                            continue;
                        }
                        stage.options.target.gfx = HostGfx::Gfx12;
                        stage.options.harness = Some(Mode { trace, block: None, loads: None });
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| translate_gfx10_to_spirv(&stage.code, &stage.options)));
                        let res = match r {
                            Ok(Ok(c)) => val(&c.as_bytes()),
                            Ok(Err(e)) => {
                                refused.fetch_add(1, Ordering::Relaxed);
                                Err(format!("refused: {e}"))
                            }
                            Err(_) => Err("panic".into()),
                        };
                        match res {
                            Ok(()) => {
                                ok.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => {
                                bad.fetch_add(1, Ordering::Relaxed);
                                let key: String = e.chars().filter(|c| !c.is_ascii_digit()).take(160).collect();
                                let mut m = errors.lock().unwrap();
                                m.entry(key).or_insert((0, format!("{}/{} {e}", stage.pso, stage.label))).0 += 1;
                            }
                        }
                    }
                }
            });
        }
    });
    println!("ok {} bad {} (refused {})", ok.load(Ordering::Relaxed), bad.load(Ordering::Relaxed), refused.load(Ordering::Relaxed));
    for (n, ex) in errors.lock().unwrap().values() {
        println!("{n:>6} {ex}");
    }
}
