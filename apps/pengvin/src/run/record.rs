use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::child::Exit;
use super::driver::Gpu;
use super::plan::sudo;
use super::report::Outcome;

const AMD: u32 = 0x1002;

fn tee(path: &Path, text: &str) {
    let child = Command::new("sudo")
        .args(["-n", "tee"])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

pub fn keep_gpus_awake(gpus: &[Gpu]) {
    for gpu in gpus.iter().filter(|gpu| gpu.vendor == AMD) {
        let control = gpu.sysfs.join("power/control");
        if std::fs::read_to_string(&control).is_ok_and(|mode| mode.trim() != "on") {
            tee(&control, "on");
        }
    }
}

fn gpu_dumps(gpus: &[Gpu]) -> Vec<PathBuf> {
    gpus.iter()
        .map(|gpu| gpu.sysfs.join("devcoredump/data"))
        .filter(|dump| dump.exists())
        .collect()
}

pub fn clear_gpu_dumps(gpus: &[Gpu]) {
    for dump in gpu_dumps(gpus) {
        tee(&dump, "1");
    }
}

pub fn gpu_dump(gpus: &[Gpu], to: &Path) -> Option<PathBuf> {
    for dump in gpu_dumps(gpus) {
        if let Some(bytes) = sudo(&["cat", &dump.to_string_lossy()])
            && std::fs::write(to, bytes).is_ok()
        {
            return Some(to.to_path_buf());
        }
    }
    None
}

pub fn kernel_log(since: &str, to: &Path) -> Option<PathBuf> {
    let journal = ["journalctl", "-k", "--since", since, "--no-pager"];
    let plain = Command::new(journal[0])
        .args(&journal[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success() && !output.stdout.is_empty())
        .map(|output| output.stdout);
    let bytes = plain.or_else(|| sudo(&journal))?;
    std::fs::write(to, bytes).ok()?;
    Some(to.to_path_buf())
}

pub fn session_locked() -> &'static str {
    let Some(session) = std::env::var_os("XDG_SESSION_ID") else {
        return "unknown";
    };
    let hint = Command::new("loginctl")
        .arg("show-session")
        .arg(session)
        .args(["-p", "LockedHint", "--value"])
        .stderr(Stdio::null())
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned());
    match hint.as_deref() {
        Ok("yes") => "yes",
        Ok("no") => "no",
        _ => "unknown",
    }
}

pub fn outcome(exit: Exit, interrupted: bool, device_lost: bool, kernel: Option<&Path>, dump: Option<&Path>) -> Outcome {
    let reset = kernel
        .and_then(|file| std::fs::read(file).ok())
        .is_some_and(|bytes| {
            String::from_utf8_lossy(&bytes).lines().any(|line| {
                line.contains("GPU reset") || line.split_once("ring ").is_some_and(|(_, rest)| rest.contains(" timeout"))
            })
        });
    match exit {
        _ if device_lost || reset || dump.is_some() => Outcome::DeviceLost,
        _ if interrupted => Outcome::Interrupted,
        Exit::Code(0) => Outcome::Exited,
        Exit::Code(_) => Outcome::Failed,
        Exit::Signal(_) => Outcome::Killed,
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Last {
    pub started: String,
    pub profile: Option<String>,
    pub exit_code: i32,
    pub outcome: Outcome,
    pub log: PathBuf,
}

pub fn last(logs: &Path) -> Option<Last> {
    serde_json::from_str(&std::fs::read_to_string(logs.join("last.json")).ok()?).ok()
}

pub fn link(target: &Path, name: &str) {
    let Some(dir) = target.parent() else {
        return;
    };
    let link = dir.join(name);
    let _ = std::fs::remove_file(&link);
    if let Some(file) = target.file_name() {
        let _ = std::os::unix::fs::symlink(file, link);
    }
}
