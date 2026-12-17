use std::path::{Path, PathBuf};
use std::process::Command;

use pengvin_core::paths;

use crate::revision;
use crate::run::Reporter;
use crate::run::failure::{At, Failure};
use crate::setup::tool;

const EXE: &str = "pengvin";
const ENTRY: &str = "applications/pengvin.desktop";
const ICON: &str = "icons/hicolor/256x256/apps/pengvin.png";

fn versions() -> PathBuf {
    paths::data_home().join("versions")
}

pub fn current() -> PathBuf {
    paths::data_home().join("current")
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
    shortcut(&link.join(EXE))?;
    std::fs::rename(&next, &link).at(link.display())?;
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Unstable,
}

fn installer(mode: &str, channel: Channel) -> Command {
    let mut command = Command::new("bash");
    command.args(["-c", include_str!("../../../install.sh"), "install.sh", mode]);
    if channel == Channel::Unstable {
        command.arg("--unstable");
    }
    command
}

pub fn available(channel: Channel, refresh: bool) -> Result<Option<String>, Failure> {
    let Some(current) = installed() else { return Ok(None) };
    let mut command = installer("--check", channel);
    if refresh {
        command.arg("--refresh");
    }
    let output = command.output().at("update check")?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if output.status.code() == Some(12) { Failure::Requirement(why) } else { Failure::Fetch(why) });
    }
    let commit = String::from_utf8_lossy(&output.stdout);
    let newest = commit.trim();
    if newest.len() != 40 || !newest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Failure::Fetch("Invalid signed release ID".into()));
    }
    Ok((current.commit != short(newest)).then(|| short(newest).to_owned()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Updated {
    Already(String),
    To(String),
}

pub fn update(reporter: &Reporter, channel: Channel) -> Result<Updated, Failure> {
    let previous = installed();
    reporter.note("update: syncing with Radicle");
    let mut command = installer("--update", channel);
    if reporter.listens() {
        command
            .arg("--progress")
            .env("CARGO_TERM_PROGRESS_WHEN", "always")
            .env("CARGO_TERM_PROGRESS_WIDTH", "120")
            .env("CARGO_TERM_COLOR", "never");
    }
    let status = tool::status(command, reporter).at("update")?;
    if !status.success() {
        return Err(match status.code() {
            Some(12) => Failure::Requirement("Missing update requirements".into()),
            Some(14) => Failure::Locked("Another update is running".into()),
            Some(20) => Failure::Fetch("Could not fetch a verified release".into()),
            Some(30) => Failure::Source("Could not update the source checkout".into()),
            Some(40) => Failure::Build("Could not install the release".into()),
            _ => Failure::Tool(format!("update: {status}")),
        });
    }
    let current = installed().ok_or_else(|| Failure::Build("No installed build found".into()))?;
    Ok(if previous.as_ref() == Some(&current) {
        Updated::Already(current.commit)
    } else {
        Updated::To(current.commit)
    })
}
