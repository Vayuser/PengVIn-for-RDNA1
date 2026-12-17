use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::child::Exit;
use super::driver::Gpu;
use super::plan::sudo;
use super::report::Outcome;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Xid {
    pub number: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pci: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub info: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub timestamp: Option<String>,
}

impl Xid {
    fn gpu_wide(&self) -> bool {
        matches!(self.number, 79 | 119 | 120)
    }

    pub fn is_fatal(&self) -> bool {
        self.gpu_wide() || (self.pid.is_some() && matches!(self.number, 13 | 31 | 43 | 109))
    }

    pub fn applies_to(&self, title_pid: Option<u32>, gpu_pcis: &[String]) -> bool {
        if let Some(pci) = &self.pci
            && !gpu_pcis.is_empty()
            && !gpu_pcis.iter().any(|gpu| pci_matches(pci, gpu))
        {
            return false;
        }
        // gpu-wide faults affect every process on the card.
        if self.gpu_wide() {
            return true;
        }
        // the driver can log channel details separately from the owner pid.
        let Some(pid) = self.pid else {
            return true;
        };
        title_pid.is_none_or(|ours| pid == ours)
    }
}

impl fmt::Display for Xid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(timestamp) = &self.timestamp {
            write!(f, "{timestamp}: ")?;
        }
        write!(f, "NVIDIA Xid {}", self.number)?;
        if let Some(pci) = &self.pci {
            write!(f, " ({pci})")?;
        }
        if let Some(pid) = self.pid {
            write!(f, ", pid {pid}")?;
        } else if !self.gpu_wide() {
            write!(f, ", unattributed")?;
        }
        if let Some(channel) = &self.channel {
            write!(f, ", channel {channel}")?;
        }
        if let Some(error) = &self.error {
            write!(f, ", {error}")?;
        }
        if let Some(info) = &self.info {
            write!(f, ", Info {info}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KernelReport {
    pub reset: bool,
    pub xids: Vec<Xid>,
}

fn gpu_pci_slots(gpus: &[Gpu]) -> Vec<String> {
    gpus.iter()
        .filter_map(|gpu| gpu.sysfs.file_name()?.to_str().map(normalize_pci))
        .collect()
}

fn normalize_pci(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix("PCI:")
        .or_else(|| trimmed.strip_prefix("pci:"))
        .unwrap_or(trimmed);
    let slot = without_prefix.split('.').next().unwrap_or(without_prefix);
    slot.to_ascii_lowercase()
}

fn pci_matches(a: &str, b: &str) -> bool {
    normalize_pci(a) == normalize_pci(b)
}

pub fn scan_kernel(kernel: Option<&Path>, title_pid: Option<u32>, gpus: &[Gpu]) -> KernelReport {
    let Some(bytes) = kernel.and_then(|file| std::fs::read(file).ok()) else {
        return KernelReport::default();
    };
    let gpu_pcis = gpu_pci_slots(gpus);
    parse_kernel(&String::from_utf8_lossy(&bytes), title_pid, &gpu_pcis)
}

fn parse_kernel(text: &str, title_pid: Option<u32>, gpu_pcis: &[String]) -> KernelReport {
    let mut report = KernelReport::default();
    for line in text.lines() {
        if line.contains("GPU reset")
            || line.split_once("ring ").is_some_and(|(_, rest)| rest.contains(" timeout"))
        {
            report.reset = true;
        }
        if let Some(xid) = parse_xid(line)
            && xid.applies_to(title_pid, gpu_pcis)
        {
            report.xids.push(xid);
        }
    }
    report
}

fn parse_timestamp(prefix: &str) -> Option<String> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_kernel = trimmed
        .strip_suffix("kernel:")
        .map(|before| {
            let before = before.trim_end();
            match before.rsplit_once(char::is_whitespace) {
                Some((ts, tail)) if !tail.contains(':') => ts.trim_end(),
                _ => before,
            }
        })
        .unwrap_or(trimmed);
    (!without_kernel.is_empty()).then(|| without_kernel.to_owned())
}

fn parse_xid(line: &str) -> Option<Xid> {
    let start = line.find("NVRM: Xid")?;
    let body = &line[start + "NVRM: Xid".len()..];
    let (pci, after) = match body.split_once("): ") {
        Some((head, tail)) => {
            let pci = head
                .split_once('(')
                .map(|(_, addr)| normalize_pci(addr))
                .filter(|addr| !addr.is_empty());
            (pci, tail)
        }
        None => (None, body),
    };
    let number = after
        .trim_start()
        .split(|ch: char| !ch.is_ascii_digit())
        .next()?
        .parse()
        .ok()?;
    let value = |key: &str| after.split_once(key).map(|(_, rest)| rest.trim_start());
    let token = |v: &str| {
        v.split(|ch: char| ch == ',' || ch.is_whitespace())
            .next()
            .filter(|tok| !tok.is_empty())
            .map(str::to_owned)
    };
    let pid = value("pid=").and_then(|v| {
        v.split(|ch: char| !ch.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    });
    let channel = value("channel ")
        .or_else(|| value("Channel "))
        .or_else(|| value("Ch "))
        .and_then(token);
    let error = value("errorString ")
        .map(|v| {
            v.split_once(", Info ")
                .map_or(v, |(err, _)| err)
                .trim_end_matches([',', '.'])
                .trim()
                .to_owned()
        })
        .or_else(|| {
            after
                .find("MMU Fault:")
                .map(|idx| after[idx..].trim().to_owned())
        })
        .or_else(|| {
            after
                .find("GPU has fallen off the bus")
                .map(|idx| after[idx..].trim_end_matches('.').trim().to_owned())
        })
        .or_else(|| {
            after
                .find(", Timeout ")
                .or_else(|| after.find(", Graphics "))
                .map(|idx| {
                    after[idx + 2..]
                        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
                        .to_owned()
                })
        })
        .filter(|s| !s.is_empty());
    let info = value("Info ").and_then(token);
    let timestamp = parse_timestamp(&line[..start]);
    Some(Xid {
        number,
        pci,
        pid,
        channel,
        error,
        info,
        timestamp,
    })
}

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

pub struct Awake {
    woken: Vec<(PathBuf, String)>,
}

impl Drop for Awake {
    fn drop(&mut self) {
        for (control, mode) in &self.woken {
            tee(control, mode);
        }
    }
}

pub fn keep_gpus_awake(gpus: &[Gpu]) -> Awake {
    let mut woken = Vec::new();
    for gpu in gpus.iter().filter(|gpu| gpu.vendor == AMD) {
        let control = gpu.sysfs.join("power/control");
        let Ok(mode) = std::fs::read_to_string(&control) else {
            continue;
        };
        let mode = mode.trim();
        if mode == "on" {
            continue;
        }
        tee(&control, "on");
        if std::fs::read_to_string(&control).is_ok_and(|now| now.trim() == "on") {
            woken.push((control, mode.to_owned()));
        }
    }
    Awake { woken }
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

pub fn outcome(
    exit: Exit,
    interrupted: bool,
    device_lost: bool,
    kernel: &KernelReport,
    dump: Option<&Path>,
) -> Outcome {
    let fatal_xid = kernel.xids.iter().any(Xid::is_fatal);
    match exit {
        _ if device_lost || kernel.reset || fatal_xid || dump.is_some() => Outcome::DeviceLost,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_xid_109_31_79_and_119_as_device_lost() {
        let gpus = vec!["0000:01:00".to_owned()];

        let multi = concat!(
            "Dec 10 20:56:30 cachypc kernel: NVRM: Xid (PCI:0000:01:00): 109, pid=3367555, name=pengvin, channel 0x0000000f, errorString CTX SWITCH TIMEOUT, Info 0x4c017\n",
            "Dec 10 20:57:16 cachypc kernel: NVRM: Xid (PCI:0000:01:00): 31, pid=3367555, name=pengvin, intr 00000000. MMU Fault: ENGINE GRAPHICS GPC2 UNRECOGNIZED_CLIENT faulted @ 0x1813f2_00000008. Fault is of type UNRECOGNIZED_FAULT UNRECOGNIZED_ACCESS_TYPE\n",
        );
        let report = parse_kernel(multi, Some(3367555), &gpus);
        assert!(!report.reset);
        assert_eq!(report.xids.len(), 2);
        assert_eq!(report.xids[0].number, 109);
        assert_eq!(report.xids[0].pci.as_deref(), Some("0000:01:00"));
        assert_eq!(report.xids[0].pid, Some(3367555));
        assert_eq!(report.xids[0].channel.as_deref(), Some("0x0000000f"));
        assert_eq!(report.xids[0].error.as_deref(), Some("CTX SWITCH TIMEOUT"));
        assert_eq!(report.xids[0].info.as_deref(), Some("0x4c017"));
        assert_eq!(report.xids[0].timestamp.as_deref(), Some("Dec 10 20:56:30"));
        assert_eq!(
            report.xids[0].to_string(),
            "Dec 10 20:56:30: NVIDIA Xid 109 (0000:01:00), pid 3367555, channel 0x0000000f, CTX SWITCH TIMEOUT, Info 0x4c017"
        );
        assert_eq!(report.xids[1].number, 31);
        assert!(
            report.xids[1]
                .error
                .as_deref()
                .is_some_and(|err| err.starts_with("MMU Fault: ENGINE GRAPHICS"))
        );
        assert_eq!(outcome(Exit::Code(1), false, false, &report, None), Outcome::DeviceLost);

        let xid79 = "Dec 10 21:00:00 kernel: NVRM: Xid (PCI:0000:01:00): 79, GPU has fallen off the bus.\n";
        let report79 = parse_kernel(xid79, Some(3367555), &gpus);
        assert_eq!(report79.xids.len(), 1);
        assert_eq!(report79.xids[0].number, 79);
        assert_eq!(report79.xids[0].timestamp.as_deref(), Some("Dec 10 21:00:00"));
        assert_eq!(report79.xids[0].error.as_deref(), Some("GPU has fallen off the bus"));
        assert_eq!(outcome(Exit::Code(0), false, false, &report79, None), Outcome::DeviceLost);

        let xid119 = "Dec 10 21:01:00 cachypc kernel: NVRM: Xid (PCI:0000:01:00): 119, pid=5742, name=python, Timeout after 45s of waiting for RPC response from GPU0 GSP!\n";
        let report119 = parse_kernel(xid119, Some(3367555), &gpus);
        assert_eq!(report119.xids.len(), 1);
        assert_eq!(report119.xids[0].number, 119);
        assert_eq!(
            report119.xids[0].error.as_deref(),
            Some("Timeout after 45s of waiting for RPC response from GPU0 GSP!")
        );
        assert_eq!(outcome(Exit::Code(1), false, false, &report119, None), Outcome::DeviceLost);
    }

    #[test]
    fn unrelated_pid_or_gpu_xid_does_not_mark_healthy_title_device_lost() {
        let gpus = vec!["0000:01:00".to_owned()];

        let other_pid = "Dec 10 20:57:16 cachypc kernel: NVRM: Xid (PCI:0000:01:00): 31, pid=9999, name=other, MMU Fault: ENGINE GRAPHICS\n";
        let report = parse_kernel(other_pid, Some(3367555), &gpus);
        assert!(report.xids.is_empty());
        assert_eq!(outcome(Exit::Code(0), false, false, &report, None), Outcome::Exited);

        let other_gpu = "Dec 10 21:00:00 cachypc kernel: NVRM: Xid (0000:02:00): 79, GPU has fallen off the bus.\n";
        let report = parse_kernel(other_gpu, Some(3367555), &gpus);
        assert!(report.xids.is_empty());
        assert_eq!(outcome(Exit::Code(0), false, false, &report, None), Outcome::Exited);

        let unknown_pid = "Dec 10 21:02:00 cachypc kernel: NVRM: Xid (PCI:0000:01:00): 13, pid='<unknown>', name=<unknown>, Graphics SM Warp Exception on (GPC 0, TPC 1, SM 0): Out Of Range Address\n";
        let report = parse_kernel(unknown_pid, Some(3367555), &gpus);
        assert_eq!(report.xids.len(), 1);
        assert!(report.xids[0].to_string().contains("unattributed"));
        assert_eq!(
            report.xids[0].error.as_deref(),
            Some("Graphics SM Warp Exception on (GPC 0, TPC 1, SM 0): Out Of Range Address")
        );
        assert_eq!(
            outcome(Exit::Code(0), false, false, &report, None),
            Outcome::Exited
        );
    }

    #[test]
    fn nonfatal_xids_channel_spellings_and_amd_resets_behave_as_expected() {
        let gpus = vec!["0000:03:00".to_owned()];

        let nonfatal = parse_kernel(
            "Dec 10 20:00:00 cachypc kernel: NVRM: Xid (0000:03:00): 45, pid=1234, Channel 00000001\n",
            Some(1234),
            &gpus,
        );
        assert_eq!(nonfatal.xids.len(), 1);
        assert_eq!(nonfatal.xids[0].number, 45);
        assert_eq!(nonfatal.xids[0].pci.as_deref(), Some("0000:03:00"));
        assert_eq!(nonfatal.xids[0].channel.as_deref(), Some("00000001"));
        assert_eq!(outcome(Exit::Code(1), false, false, &nonfatal, None), Outcome::Failed);

        let ch_short = parse_xid("NVRM: Xid (PCI:0000:01:00): 31, pid=1, Ch 0000000e").unwrap();
        assert_eq!(ch_short.channel.as_deref(), Some("0000000e"));

        let clean = parse_kernel("Dec 10 20:00:00 cachypc kernel: clean kernel log\n", Some(1234), &gpus);
        assert!(clean.xids.is_empty());
        assert_eq!(outcome(Exit::Code(1), false, false, &clean, None), Outcome::Failed);

        let amd_reset = parse_kernel("amdgpu: GPU reset\n", Some(1234), &gpus);
        assert!(amd_reset.reset);
        assert_eq!(outcome(Exit::Code(1), false, false, &amd_reset, None), Outcome::DeviceLost);

        let amd_ring = parse_kernel("amdgpu: ring gfx timeout\n", Some(1234), &gpus);
        assert!(amd_ring.reset);
        assert_eq!(outcome(Exit::Code(1), false, false, &amd_ring, None), Outcome::DeviceLost);
    }

    #[test]
    fn nvidia_channel_faults_mark_device_loss_only_for_the_titles_process_and_card() {
        // Arrange: Xid 13 and 43 were added by fd9d71a11. Xid 45 is a nonfatal control.
        let gpus = vec!["0000:01:00".to_owned()];
        for number in [13, 43, 45] {
            for (pci, pid, attributed) in [
                ("0000:01:00", "3367555", true),
                ("0000:01:00", "9999", false),
                ("0000:02:00", "3367555", false),
                ("0000:01:00", "'<unknown>'", false),
            ] {
                let line = format!(
                    "Dec 12 20:00:00 host kernel: NVRM: Xid (PCI:{pci}): {number}, pid={pid}, name=pengvin, channel 0x00000001\n"
                );

                // Act: classify the parsed kernel report as a completed run would.
                let report = parse_kernel(&line, Some(3367555), &gpus);
                let actual = outcome(Exit::Code(0), false, false, &report, None);

                // Assert: an unrelated or unattributed fault cannot turn a clean exit into device loss.
                let expected = if attributed && number != 45 {
                    Outcome::DeviceLost
                } else {
                    Outcome::Exited
                };
                assert_eq!(actual, expected, "Xid {number}, PCI {pci}, PID {pid}");
            }
        }
    }

    #[test]
    fn xid_optional_fields_parse() {
        let parsed = parse_xid("NVRM: Xid 79").unwrap();
        assert_eq!(parsed.number, 79);
        assert_eq!(parsed.pci, None);
        assert_eq!(parsed.pid, None);
        assert_eq!(parsed.channel, None);
        assert_eq!(parsed.error, None);
        assert_eq!(parsed.info, None);
        assert_eq!(parsed.timestamp, None);
        assert_eq!(parsed.to_string(), "NVIDIA Xid 79");
    }
}
