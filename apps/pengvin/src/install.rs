use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use pengvin_core::paths;

use crate::revision;
use crate::run::Reporter;
use crate::run::clock;
use crate::run::failure::{At, Failure};
use crate::run::lock::{self, Holder};
use crate::setup::tool;

const EXE: &str = "pengvin";
const ENTRY: &str = "applications/pengvin.desktop";
const ICON: &str = "icons/hicolor/256x256/apps/pengvin.png";

pub fn source() -> PathBuf {
    paths::data_home().join("src")
}

fn versions() -> PathBuf {
    paths::data_home().join("versions")
}

pub fn current() -> PathBuf {
    paths::data_home().join("current")
}

pub fn managed() -> bool {
    source().join(".git").exists()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub commit: String,
    pub exe: PathBuf,
}

pub fn installed() -> Option<Installed> {
    let folder = std::fs::canonicalize(current()).ok()?;
    let exe = folder.join(EXE);
    let name = folder.file_name()?.to_str()?;
    let commit = name.split_once('-').map_or(name, |(commit, _)| commit).to_owned();
    exe.is_file().then_some(Installed { commit, exe })
}

pub fn runs_installed() -> bool {
    let running = std::env::current_exe().and_then(std::fs::canonicalize).ok();
    running.is_some() && running == installed().map(|installed| installed.exe)
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn in_use() -> Vec<PathBuf> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|process| std::fs::read_link(process.path().join("exe")).ok())
        .filter_map(|exe| exe.parent().map(Path::to_path_buf))
        .collect()
}

fn prune(keep: &Path) {
    let real = |folder: &Path| std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let (keep, running) = (real(keep), in_use());
    for version in std::fs::read_dir(versions()).into_iter().flatten().flatten() {
        let folder = real(&version.path());
        if folder != keep && !running.contains(&folder) {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

pub fn install() -> Result<Installed, Failure> {
    let exe = std::env::current_exe().at("this program's own file")?;
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(std::fs::File::open(&exe).at(exe.display())?)
        .at(exe.display())?;
    let name = format!("{}-{}", short(revision::COMMIT), &hasher.finalize().to_hex()[..8]);
    let folder = versions().join(&name);
    let to = folder.join(EXE);
    if !to.is_file() {
        std::fs::create_dir_all(&folder).at(folder.display())?;
        let partial = folder.join(".partial");
        std::fs::copy(&exe, &partial).at(partial.display())?;
        std::fs::rename(&partial, &to).at(to.display())?;
    }
    let link = current();
    let next = link.with_file_name(".current");
    let _ = std::fs::remove_file(&next);
    std::os::unix::fs::symlink(Path::new("versions").join(&name), &next).at(next.display())?;
    std::fs::rename(&next, &link).at(link.display())?;
    shortcut(&link.join(EXE))?;
    prune(&folder);
    Ok(Installed {
        commit: short(revision::COMMIT).to_owned(),
        exe: to,
    })
}

fn desktop_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|base| base.is_absolute())
        .unwrap_or_else(|| paths::home().join(".local/share"))
}

fn quoted(path: &Path) -> Result<String, Failure> {
    let refused = |why: &str| Failure::Config(format!("{}: {why}, which an application shortcut cannot name", path.display()));
    let text = path.to_str().ok_or_else(|| refused("not UTF-8"))?;
    if text.chars().any(char::is_control) {
        return Err(refused("control characters"));
    }
    let escaped = text
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    Ok(format!("\"{escaped}\""))
}

fn shortcut(exe: &Path) -> Result<(), Failure> {
    let home = desktop_home();
    let (entry, icon) = (home.join(ENTRY), home.join(ICON));
    for file in [&entry, &icon] {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder).at(folder.display())?;
        }
    }
    std::fs::write(&icon, pengvin_gui::ICON).at(icon.display())?;
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=PengVIn\nComment=Set up and run the title\nExec={} gui\nIcon=pengvin\nCategories=Game;\nStartupWMClass=pengvin\nTerminal=false\n",
        quoted(exe)?
    );
    std::fs::write(&entry, text).at(entry.display())
}

pub fn remove_shortcut() -> Result<(), Failure> {
    let home = desktop_home();
    for file in [home.join(ENTRY), home.join(ICON)] {
        match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error).at(file.display()),
            _ => {}
        }
    }
    Ok(())
}

fn git(args: &[&str]) -> Command {
    let mut git = Command::new("git");
    git.arg("-C").arg(source()).args(args).env("GIT_TERMINAL_PROMPT", "0");
    git
}

fn unmanaged() -> Failure {
    Failure::Requirement(format!(
        "update: no source in {}: this build updates where it was built, and install.sh sets up a copy that updates itself",
        source().display()
    ))
}

pub fn available() -> Result<Option<String>, Failure> {
    if !managed() {
        return Ok(None);
    }
    let mut remote = git(&["ls-remote", "origin", "HEAD"]);
    remote.env("SSH_ASKPASS_REQUIRE", "never");
    let listed = tool::output(remote).map_err(|why| Failure::Fetch(format!("update: {why}")))?;
    let Some(newest) = listed.split_whitespace().next().filter(|commit| commit.len() >= 12) else {
        return Err(Failure::Fetch("update: the source's origin names no HEAD".to_owned()));
    };
    let ours = installed().map(|installed| installed.commit);
    Ok((ours.as_deref() != Some(short(newest))).then(|| short(newest).to_owned()))
}

fn with_cargo() -> OsString {
    let cargo = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::home().join(".cargo"))
        .join("bin");
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(cargo).chain(std::env::split_paths(&path))).unwrap_or(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Updated {
    Already(String),
    To(String),
}

pub fn update(reporter: &Reporter) -> Result<Updated, Failure> {
    if !managed() {
        return Err(unmanaged());
    }
    let src = source();
    let holder = Holder {
        pid: std::process::id(),
        command: "pengvin update".to_owned(),
        profile: None,
        started: clock::iso(clock::now()),
    };
    let _lock = lock::acquire(&paths::data_home().join("update.lock"), &holder, "update")?;
    reporter.note("update: fetching");
    let mut fetch = git(&["fetch", "--no-tags", if reporter.terminal() { "--progress" } else { "-q" }, "origin", "HEAD"]);
    fetch.env("SSH_ASKPASS_REQUIRE", "never");
    tool::shows(fetch, reporter).map_err(|why| Failure::Fetch(format!("update: {why}")))?;
    let source_failure = |why: String| Failure::Source(format!("update: {why}"));
    let newest = tool::output(git(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])).map_err(source_failure)?;
    if installed().is_some_and(|installed| installed.commit == short(&newest)) {
        return Ok(Updated::Already(short(&newest).to_owned()));
    }
    tool::output(git(&["-c", "advice.detachedHead=false", "checkout", "-q", "--detach", &newest])).map_err(source_failure)?;
    reporter.note(&format!("update: building {}", short(&newest)));
    let target = src.join("target");
    let mut cargo = Command::new("cargo");
    cargo
        .args(["build", "--release", "--locked", "-p", "pengvin"])
        .current_dir(&src)
        .env("PATH", with_cargo())
        .env("CARGO_TARGET_DIR", &target);
    tool::shows(cargo, reporter).map_err(|why| Failure::Build(format!("update: {why}")))?;
    let built = target.join("release").join(EXE);
    let mut install = Command::new(&built);
    install.arg("install");
    tool::shows(install, reporter).map_err(|why| Failure::Build(format!("update: {why}")))?;
    Ok(Updated::To(short(&newest).to_owned()))
}
