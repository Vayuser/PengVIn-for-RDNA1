use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};

use crate::run::Event;
use crate::run::Reporter;
use crate::run::child::{self, Tracked};
use crate::run::failure::Failure;
use crate::run::plan::on_path;

const TAIL: usize = 30;

pub struct Need {
    what: &'static str,
    module: bool,
    arch: &'static str,
    fedora: &'static str,
    debian: &'static str,
}

pub const fn tool(what: &'static str, arch: &'static str, fedora: &'static str, debian: &'static str) -> Need {
    Need { what, module: false, arch, fedora, debian }
}

pub const fn module(what: &'static str, arch: &'static str, fedora: &'static str, debian: &'static str) -> Need {
    Need { what, module: true, arch, fedora, debian }
}

impl Need {
    fn there(&self) -> bool {
        if !self.module {
            return on_path(self.what);
        }
        !on_path("pkg-config")
            || Command::new("pkg-config")
                .args(["--exists", self.what])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
    }
}

enum Distro {
    Arch,
    Fedora,
    Debian,
}

fn distro() -> Option<Distro> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    text.lines()
        .filter_map(|line| line.strip_prefix("ID=").or_else(|| line.strip_prefix("ID_LIKE=")))
        .flat_map(|value| value.trim_matches(['"', '\'']).split_whitespace())
        .find_map(|id| match id {
            "arch" | "cachyos" | "manjaro" | "endeavouros" => Some(Distro::Arch),
            "fedora" | "nobara" | "rhel" | "centos" => Some(Distro::Fedora),
            "debian" | "ubuntu" | "linuxmint" | "pop" => Some(Distro::Debian),
            _ => None,
        })
}

fn packages(lacking: &[&Need], of: fn(&Need) -> &'static str) -> String {
    let mut names: Vec<&str> = Vec::new();
    for name in lacking.iter().flat_map(|need| of(need).split_whitespace()) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(" ")
}

pub fn missing(needs: &[Need]) -> Option<String> {
    let lacking: Vec<&Need> = needs.iter().filter(|need| !need.there()).collect();
    if lacking.is_empty() {
        return None;
    }
    let what: Vec<&str> = lacking.iter().map(|need| need.what).collect();
    let arch = packages(&lacking, |need| need.arch);
    let fedora = packages(&lacking, |need| need.fedora);
    let debian = packages(&lacking, |need| need.debian);
    let install = match distro() {
        Some(Distro::Arch) => format!("  sudo pacman -S --needed {arch}"),
        Some(Distro::Fedora) => format!("  sudo dnf install {fedora}"),
        Some(Distro::Debian) => format!("  sudo apt install {debian}"),
        None => format!("  Arch: {arch}\n  Fedora: {fedora}\n  Debian or Ubuntu: {debian}"),
    };
    Some(format!("install first: {}\n{install}", what.join(", ")))
}

pub fn require(step: &str, needs: &[Need]) -> Result<(), Failure> {
    match missing(needs) {
        Some(missing) => Err(Failure::Requirement(format!("{step}: {missing}"))),
        None => Ok(()),
    }
}

fn spawn(command: &mut Command, reporter: &Reporter) -> std::io::Result<(std::process::Child, Option<Tracked>)> {
    if !reporter.listens() {
        return Ok((command.spawn()?, None));
    }
    let child = command.process_group(0).spawn()?;
    let tracked = child::track(child.id() as i32);
    Ok((child, Some(tracked)))
}

fn shown(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|word| word.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn output(command: Command) -> Result<String, String> {
    bytes(command).map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
}

pub fn bytes(mut command: Command) -> Result<Vec<u8>, String> {
    let shown = shown(&command);
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{shown}: {error}"))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!("{shown}: {}", String::from_utf8_lossy(&output.stderr).trim()))
    }
}

pub fn shows(mut command: Command, reporter: &Reporter) -> Result<(), String> {
    let shown = shown(&command);
    let failed = |error: std::io::Error| format!("{shown}: {error}");
    command.stdin(Stdio::null());
    let status = if reporter.listens() {
        let (mut output, sink) = std::io::pipe().map_err(failed)?;
        command.stdout(sink.try_clone().map_err(failed)?).stderr(sink);
        let (mut child, _tracked) = spawn(&mut command, reporter).map_err(failed)?;
        drop(command);
        let mut chunk = [0u8; 4096];
        while let Ok(read @ 1..) = output.read(&mut chunk) {
            reporter.output(&chunk[..read]);
        }
        child.wait().map_err(failed)?
    } else {
        command.status().map_err(failed)?
    };
    if status.success() { Ok(()) } else { Err(format!("{shown}: {status}")) }
}

fn ninja_step(line: &str) -> Option<(u64, u64)> {
    let (step, _) = line.strip_prefix('[')?.split_once(']')?;
    let (done, total) = step.split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

pub fn logged(mut command: Command, log: &mut File, what: &'static str, reporter: &Reporter) -> Result<(), String> {
    let shown = shown(&command);
    let failed = |error: std::io::Error| format!("{shown}: {error}");
    let _ = writeln!(log, "$ {shown}");
    reporter.detail(&format!("$ {shown}"));
    let (output, sink) = std::io::pipe().map_err(failed)?;
    command
        .stdin(Stdio::null())
        .stdout(sink.try_clone().map_err(failed)?)
        .stderr(sink);
    let (mut child, _tracked) = spawn(&mut command, reporter).map_err(failed)?;
    drop(command);
    let mut tail = VecDeque::with_capacity(TAIL);
    for line in BufReader::new(output).split(b'\n') {
        let Ok(line) = line else { break };
        let _ = log.write_all(&line).and_then(|()| log.write_all(b"\n"));
        let text = String::from_utf8_lossy(&line).into_owned();
        reporter.detail(&text);
        if let Some((done, total)) = ninja_step(&text) {
            reporter.event(Event::Building { what, done, total });
        }
        if tail.len() == TAIL {
            tail.pop_front();
        }
        tail.push_back(text);
    }
    let status = child.wait().map_err(failed)?;
    if status.success() {
        return Ok(());
    }
    let tail: Vec<String> = tail.into_iter().collect();
    Err(format!("{shown}: {status}\n{}", tail.join("\n")))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}

pub fn sha1(parts: &[&[u8]]) -> String {
    let mut hasher = sha1::Sha1::new();
    for part in parts {
        hasher.update(part);
    }
    hex(&hasher.finalize())
}
