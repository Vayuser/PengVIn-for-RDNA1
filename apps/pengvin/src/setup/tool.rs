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
use crate::run::failure::{Failure, MissingPackages};
use crate::run::plan::on_path;

const TAIL: usize = 30;

pub struct Need {
    what: &'static str,
    kind: Kind,
    arch: &'static str,
    fedora: &'static str,
    debian: &'static str,
}

enum Kind {
    Tool,
    Module,
    Header,
}

pub const fn tool(what: &'static str, arch: &'static str, fedora: &'static str, debian: &'static str) -> Need {
    Need { what, kind: Kind::Tool, arch, fedora, debian }
}

pub const fn module(what: &'static str, arch: &'static str, fedora: &'static str, debian: &'static str) -> Need {
    Need { what, kind: Kind::Module, arch, fedora, debian }
}

/// A C header the system compiler must find, for builds that include it without asking pkg-config:
/// on Arch the `vulkan` pkg-config module comes with the loader while the headers are a package of their own.
pub const fn header(what: &'static str, arch: &'static str, fedora: &'static str, debian: &'static str) -> Need {
    Need { what, kind: Kind::Header, arch, fedora, debian }
}

impl Need {
    fn there(&self) -> bool {
        match self.kind {
            Kind::Tool => on_path(self.what),
            Kind::Module => !on_path("pkg-config") || quiet(Command::new("pkg-config").args(["--exists", self.what])),
            Kind::Header => !on_path("cc") || compiles(&format!("#include <{}>\n", self.what)),
        }
    }
}

fn quiet(command: &mut Command) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn compiles(source: &str) -> bool {
    let Ok(mut child) = Command::new("cc")
        .args(["-fsyntax-only", "-x", "c", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child.stdin.take().is_some_and(|mut stdin| stdin.write_all(source.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && written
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

fn check(needs: &[Need]) -> Option<MissingPackages> {
    let lacking: Vec<&Need> = needs.iter().filter(|need| !need.there()).collect();
    if lacking.is_empty() {
        return None;
    }
    let what: Vec<&str> = lacking.iter().map(|need| need.what).collect();
    let arch = packages(&lacking, |need| need.arch);
    let fedora = packages(&lacking, |need| need.fedora);
    let debian = packages(&lacking, |need| need.debian);
    let command = match distro() {
        Some(Distro::Arch) => Some(format!("sudo pacman -S --needed {arch}")),
        Some(Distro::Fedora) => Some(format!("sudo dnf install {fedora}")),
        Some(Distro::Debian) => Some(format!("sudo apt install {debian}")),
        None => None,
    };
    let names = what.join(", ");
    let install = command.as_deref().map_or_else(
        || format!("Arch: {arch}\n  Fedora: {fedora}\n  Debian or Ubuntu: {debian}"),
        str::to_owned,
    );
    Some(MissingPackages {
        message: format!("install first: {names}\n  {install}"),
        names,
        command,
    })
}

pub fn missing(needs: &[Need]) -> Option<String> {
    check(needs).map(|missing| missing.message)
}

pub fn require(step: &str, needs: &[Need]) -> Result<(), Failure> {
    if let Some(mut missing) = check(needs) {
        missing.message = format!("{step}: {}", missing.message);
        return Err(Failure::Packages(Box::new(missing)));
    }
    Ok(())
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

pub fn status(mut command: Command, reporter: &Reporter) -> std::io::Result<std::process::ExitStatus> {
    status_of(&mut command, reporter)
}

fn status_of(command: &mut Command, reporter: &Reporter) -> std::io::Result<std::process::ExitStatus> {
    command.stdin(Stdio::null());
    if reporter.listens() {
        let (mut output, sink) = std::io::pipe()?;
        command.stdout(sink.try_clone()?).stderr(sink);
        let spawned = spawn(command, reporter);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let (mut child, _tracked) = spawned?;
        let mut chunk = [0u8; 4096];
        while let Ok(read @ 1..) = output.read(&mut chunk) {
            reporter.output(&chunk[..read]);
        }
        child.wait()
    } else {
        command.status()
    }
}

pub fn shows(command: &mut Command, reporter: &Reporter) -> Result<(), String> {
    let shown = shown(command);
    if !reporter.listens() {
        command.stdout(Stdio::from(std::io::stderr()));
    }
    let status = status_of(command, reporter).map_err(|error| format!("{shown}: {error}"))?;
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
