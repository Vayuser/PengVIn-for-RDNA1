use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use pengvin_core::radv::{COMMIT, OPTIONS, TAG};
use serde::{Deserialize, Serialize};

use super::tool::{self, Need, module, tool};
use crate::run::Reporter;
use crate::run::failure::{At, Failure};
use crate::settings::Settings;

const URL: &str = "https://gitlab.freedesktop.org/mesa/mesa.git";
const PATCH: &[u8] = include_bytes!("../../../../patches/mesa.patch");
const APPLIED: &str = ".git/pengvin-applied";
const BUILT: &str = ".pengvin.json";
const PYTHON_MODULES: [&str; 4] = ["meson", "mako", "pyyaml", "packaging"];
const MESON: &str = "mesonbuild.mesonmain";
const UNSET: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
    "GIT_NAMESPACE",
];
const GIT: [Need; 1] = [tool("git", "git", "git", "git")];
const NEEDS: [Need; 22] = [
    tool("git", "git", "git", "git"),
    tool("python3", "python", "python3", "python3 python3-venv"),
    tool("cc", "gcc", "gcc", "gcc"),
    tool("c++", "gcc", "gcc-c++", "g++"),
    tool("pkg-config", "pkgconf", "pkgconf-pkg-config", "pkg-config"),
    tool("ninja", "ninja", "ninja-build", "ninja-build"),
    tool("glslangValidator", "glslang", "glslang", "glslang-tools"),
    tool("make", "make", "make", "make"),
    tool("flex", "flex", "flex", "flex"),
    tool("bison", "bison", "bison", "bison"),
    module("xcb", "libxcb", "libxcb-devel", "libxcb1-dev"),
    module("xcb-randr", "libxcb", "libxcb-devel", "libxcb-randr0-dev"),
    module("x11-xcb", "libx11", "libX11-devel", "libx11-xcb-dev"),
    module("xcb-dri3 >= 1.13", "libxcb", "libxcb-devel", "libxcb-dri3-dev"),
    module("xcb-present >= 1.13", "libxcb", "libxcb-devel", "libxcb-present-dev"),
    module("xcb-shm", "libxcb", "libxcb-devel", "libxcb-shm0-dev"),
    module("xcb-sync", "libxcb", "libxcb-devel", "libxcb-sync-dev"),
    module("xshmfence >= 1.1", "libxshmfence", "libxshmfence-devel", "libxshmfence-dev"),
    module("xcb-xfixes", "libxcb", "libxcb-devel", "libxcb-xfixes0-dev"),
    module("xrandr >= 1.3", "libxrandr", "libXrandr-devel", "libxrandr-dev"),
    module("wayland-client >= 1.18", "wayland", "wayland-devel", "libwayland-dev"),
    module("wayland-server >= 1.18", "wayland", "wayland-devel", "libwayland-dev"),
];

fn replace(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir).at(dir.display())?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).at(dir.display())?;
    temp.write_all(bytes).at(path.display())?;
    temp.persist(path).map_err(|error| error.error).at(path.display())?;
    Ok(())
}

pub fn expected_pin() -> String {
    format!("{COMMIT} {}", tool::sha256(PATCH))
}

const STALE_WARNING: &str = "Mesa patch pin stale: the bundled RADV was built from a different patch; run `pengvin setup mesa` to rebuild (no automatic rebuild)";
const UNKNOWN_WARNING: &str = "Mesa patch pin unknown: the bundled RADV has no readable build pin; run `pengvin setup mesa` to rebuild (no automatic rebuild)";
const NOT_BUNDLED_WARNING: &str = "Mesa patch pin not-bundled: the active Vulkan driver is not the bundled RADV; the bundled patch pin does not apply";

/// The Mesa patch pin state of the bundled RADV. It is read-only: a stale, unknown
/// or not-bundled state never rebuilds Mesa.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MesaPinStatus {
    Match,
    Stale,
    Unknown,
    NotBundled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MesaPinReport {
    pub status: MesaPinStatus,
    pub expected: Option<String>,
    pub built: Option<String>,
    pub warning: Option<String>,
}

fn options() -> String {
    OPTIONS.join(" ")
}

#[derive(Serialize, Deserialize)]
struct Built {
    tree: String,
    pin: Option<String>,
    options: Option<String>,
    probe_schema: Option<u64>,
}

impl Built {
    fn of(&self, tree: &str) -> bool {
        self.tree == tree && self.options.as_deref() == Some(options().as_str())
    }

    fn outdated(&self) -> Option<&'static str> {
        if self.pin.as_ref().is_some_and(|built| *built != expected_pin()) {
            return Some("from another Mesa patch than this pengvin carries");
        }
        if self.options.as_deref() != Some(options().as_str()) {
            return Some("with other compiler options than this pengvin gives it");
        }
        None
    }
}

enum Source {
    Missing,
    Outdated,
    Patched(String),
    Edited(String),
}

struct Configured {
    source: PathBuf,
    build: PathBuf,
    prefix: PathBuf,
}

struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Result<Self, Failure> {
        let dir = tempfile::tempdir().at("a temporary folder")?;
        std::fs::create_dir(dir.path().join("objects")).at(dir.path().display())?;
        std::fs::write(dir.path().join("patch"), PATCH).at(dir.path().display())?;
        Ok(Self { dir })
    }

    fn patch(&self) -> PathBuf {
        self.dir.path().join("patch")
    }

    fn index(&self) -> PathBuf {
        self.dir.path().join("index")
    }
}

fn same(a: &Path, b: &Path) -> bool {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    real(a) == real(b)
}

fn source_failure(why: String) -> Failure {
    Failure::Source(format!("mesa: {why}"))
}

pub struct Mesa {
    source: PathBuf,
    build: PathBuf,
    install: PathBuf,
    venv: PathBuf,
    log: PathBuf,
    icd: PathBuf,
}

impl Mesa {
    pub fn of(settings: &Settings) -> Self {
        let deps = &settings.paths.deps;
        Self {
            source: deps.join("mesa"),
            build: deps.join("mesa/build"),
            install: settings.paths.radv(),
            venv: deps.join("venv"),
            log: deps.join("mesa.log"),
            icd: settings.paths.radv_icd(),
        }
    }

    fn git(&self) -> Command {
        let mut git = Command::new("git");
        for name in UNSET {
            git.env_remove(name);
        }
        git.arg("--git-dir")
            .arg(self.source.join(".git"))
            .arg("--work-tree")
            .arg(&self.source)
            .args(["-c", "advice.detachedHead=false"])
            .current_dir(&self.source);
        git
    }

    fn scratch(&self, scratch: &Scratch) -> Command {
        let mut git = self.git();
        git.env("GIT_INDEX_FILE", scratch.index())
            .env("GIT_OBJECT_DIRECTORY", scratch.dir.path().join("objects"))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", self.source.join(".git/objects"));
        git
    }

    fn rev(&self, name: &str) -> Option<String> {
        let mut git = self.git();
        git.args(["rev-parse", "-q", "--verify", name]).stderr(Stdio::null());
        tool::output(git).ok()
    }

    fn working_tree(&self, scratch: &Scratch) -> Result<String, Failure> {
        let index = self.source.join(".git/index");
        if index.is_file() {
            std::fs::copy(&index, scratch.index()).at(index.display())?;
        } else {
            let _ = std::fs::remove_file(scratch.index());
        }
        let mut add = self.scratch(scratch);
        add.args(["add", "-u"]);
        tool::output(add).map_err(source_failure)?;
        let mut write = self.scratch(scratch);
        write.arg("write-tree");
        tool::output(write).map_err(source_failure)
    }

    fn patched_tree(&self, scratch: &Scratch) -> Result<String, Failure> {
        let mut read = self.scratch(scratch);
        read.args(["read-tree", COMMIT]);
        tool::output(read).map_err(source_failure)?;
        let mut apply = self.scratch(scratch);
        apply.args(["apply", "--cached"]).arg(scratch.patch());
        tool::output(apply).map_err(|why| source_failure(format!("this build's patch does not apply to {TAG}: {why}")))?;
        let mut write = self.scratch(scratch);
        write.arg("write-tree");
        tool::output(write).map_err(source_failure)
    }

    fn source(&self) -> Result<Source, Failure> {
        if !self.source.join(".git").is_dir() {
            return Ok(Source::Missing);
        }
        let Some(head) = self.rev("HEAD^{commit}") else {
            return Ok(Source::Missing);
        };
        let scratch = Scratch::new()?;
        let tree = self.working_tree(&scratch)?;
        let applied = std::fs::read_to_string(self.source.join(APPLIED)).ok();
        let ours = self.rev("HEAD^{tree}").as_deref() == Some(&tree) || applied.as_deref().map(str::trim) == Some(&tree);
        if head != COMMIT {
            if ours {
                return Ok(Source::Outdated);
            }
            return Err(source_failure(format!(
                "{} is at another commit than {TAG} and has changes of its own: set them aside with git stash, or drop them with git reset --hard, then run this again",
                self.source.display()
            )));
        }
        if tree == self.patched_tree(&scratch)? {
            return Ok(Source::Patched(tree));
        }
        Ok(if ours { Source::Outdated } else { Source::Edited(tree) })
    }

    fn built(&self) -> Option<Built> {
        if !self.icd.is_file() {
            return None;
        }
        serde_json::from_str(&std::fs::read_to_string(self.install.join(BUILT)).ok()?).ok()
    }

    fn probe_schema(&self) -> Option<u64> {
        let header = std::fs::read_to_string(self.source.join("src/amd/vulkan/pengvin_probe.h")).ok()?;
        let value = header.lines().find_map(|line| line.strip_prefix("#define PV_SCHEMA 0x"))?;
        u64::from_str_radix(value.trim_end_matches("ull"), 16).ok()
    }

    fn record(&self, tree: &str, patched: bool) -> Result<(), Failure> {
        let built = Built {
            tree: tree.to_owned(),
            pin: patched.then(expected_pin),
            options: Some(options()),
            probe_schema: self.probe_schema(),
        };
        let path = self.install.join(BUILT);
        replace(&path, &serde_json::to_vec(&built).unwrap())
    }

    fn fetch(&self, reporter: &Reporter) -> Result<(), Failure> {
        reporter.note(&format!("mesa: fetching {TAG}"));
        let mut fetch = self.git();
        fetch
            .args(["fetch", "--depth", "1", if reporter.terminal() { "--progress" } else { "-q" }, URL])
            .arg(format!("refs/tags/{TAG}"));
        tool::shows(&mut fetch, reporter).map_err(|why| Failure::Fetch(format!("mesa: could not fetch {TAG}: {why}")))?;
        let fetched = self.rev("FETCH_HEAD^{commit}").unwrap_or_default();
        if fetched != COMMIT {
            return Err(Failure::Fetch(format!(
                "mesa: {URL} has {TAG} at {fetched}, not at the {COMMIT} this build pins"
            )));
        }
        Ok(())
    }

    fn patch(&self, reporter: &Reporter) -> Result<String, Failure> {
        std::fs::create_dir_all(&self.source).at(self.source.display())?;
        if !self.source.join(".git").is_dir() {
            let mut init = Command::new("git");
            init.args(["init", "-q"]).arg(&self.source);
            tool::output(init).map_err(source_failure)?;
        }
        if self.rev(&format!("{COMMIT}^{{commit}}")).is_none() {
            self.fetch(reporter)?;
        }
        reporter.note(&format!("mesa: patching {}", self.source.display()));
        if self.rev("HEAD^{commit}").is_some() {
            let mut reset = self.git();
            reset.args(["reset", "-q", "--hard"]);
            tool::output(reset).map_err(source_failure)?;
        }
        let mut checkout = self.git();
        checkout.args(["checkout", "-q", "--detach", COMMIT]);
        tool::output(checkout).map_err(source_failure)?;
        let scratch = Scratch::new()?;
        let mut apply = self.git();
        apply.args(["apply", "--index"]).arg(scratch.patch());
        tool::output(apply).map_err(|why| source_failure(format!("this build's patch does not apply to {TAG}: {why}")))?;
        let tree = self.working_tree(&scratch)?;
        let applied = self.source.join(APPLIED);
        std::fs::write(&applied, &tree).at(applied.display())?;
        Ok(tree)
    }

    fn build_id(&self) -> Result<String, Failure> {
        let mut diff = self.git();
        diff.args([
            "-c",
            "diff.mnemonicPrefix=false",
            "-c",
            "diff.noprefix=false",
            "diff",
            "--full-index",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "HEAD",
            "--",
            ".",
            ":(exclude)src/amd/vulkan/winsys",
            ":(exclude)src/vulkan/wsi",
        ]);
        let diff = tool::bytes(diff).map_err(source_failure)?;
        Ok(tool::sha1(&[TAG.as_bytes(), b"\n", &diff]))
    }

    fn configured(&self) -> Option<Configured> {
        if !self.build.join("build.ninja").is_file() {
            return None;
        }
        let json = |name: &str| -> Option<serde_json::Value> {
            serde_json::from_str(&std::fs::read_to_string(self.build.join("meson-info").join(name)).ok()?).ok()
        };
        let info = json("meson-info.json")?;
        let options = json("intro-buildoptions.json")?;
        let option = |name: &str| {
            let found = options.as_array()?.iter().find(|option| option["name"] == name)?;
            Some(found["value"].as_str()?.to_owned())
        };
        Some(Configured {
            source: PathBuf::from(info["directories"]["source"].as_str()?),
            build: PathBuf::from(info["directories"]["build"].as_str()?),
            prefix: PathBuf::from(option("prefix")?),
        })
    }

    fn interpreter(&self) -> Command {
        let bin = self.venv.join("bin");
        let mut command = Command::new(bin.join("python3"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        if let Ok(path) = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))) {
            command.env("PATH", path);
        }
        command
    }

    fn module(&self, name: &str) -> Command {
        let mut command = self.interpreter();
        command.args(["-m", name]);
        command
    }

    fn failed(&self, why: String) -> String {
        format!("mesa: {why}\nthe whole log: {}", self.log.display())
    }

    fn python(&self, log: &mut File, reporter: &Reporter) -> Result<(), Failure> {
        let mut probe = self.interpreter();
        probe
            .args(["-c", "import mesonbuild, mako, yaml, packaging"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if probe.status().is_ok_and(|status| status.success()) {
            return Ok(());
        }
        reporter.note(&format!("mesa: getting meson into {}", self.venv.display()));
        let mut venv = Command::new("python3");
        venv.args(["-m", "venv"]).arg(&self.venv);
        tool::logged(venv, log, "mesa", reporter).map_err(|why| Failure::Requirement(self.failed(why)))?;
        let mut pip = self.module("pip");
        pip.args(["install", "-q", "--disable-pip-version-check"]).args(PYTHON_MODULES);
        tool::logged(pip, log, "mesa", reporter).map_err(|why| Failure::Fetch(self.failed(why)))
    }

    fn build(&self, log: &mut File, reporter: &Reporter) -> Result<(), Failure> {
        let id = self.build_id()?;
        let ours = self.configured().is_some_and(|configured| {
            same(&configured.source, &self.source) && same(&configured.build, &self.build) && same(&configured.prefix, &self.install)
        });
        let failed = |why: String| Failure::Build(self.failed(why));
        let mut meson = self.module(MESON);
        if ours {
            meson.arg("configure").arg(&self.build);
        } else {
            if self.build.exists() {
                std::fs::remove_dir_all(&self.build).at(self.build.display())?;
            }
            reporter.note("mesa: configuring");
            meson.arg("setup").arg(&self.build).arg(&self.source).arg("--prefix").arg(&self.install);
        }
        meson.args(OPTIONS).arg(format!("-Dradv-build-id={id}"));
        tool::logged(meson, log, "mesa", reporter).map_err(failed)?;
        reporter.note(&format!("mesa: building, log in {}", self.log.display()));
        let mut install = self.module(MESON);
        install.arg("install").arg("-C").arg(&self.build);
        tool::logged(install, log, "mesa", reporter).map_err(failed)?;
        if !self.icd.is_file() {
            return Err(failed(format!("the build left no {}", self.icd.display())));
        }
        Ok(())
    }

    pub fn plan(&self) -> Result<String, Failure> {
        let source = self.source()?;
        let built = self.built();
        let current = |tree: &str| built.as_ref().is_some_and(|built| built.of(tree));
        let (at, to) = (self.source.display(), self.install.display());
        let text = match &source {
            Source::Patched(tree) if current(tree) => {
                return Ok(format!("current in {to}: {TAG} with this build's patch"));
            }
            Source::Edited(tree) if current(tree) => {
                return Ok(format!("current in {to}: built from {at} as it is, which has changes the patch does not"));
            }
            Source::Missing => format!("would fetch {TAG} into {at}, patch it and build it into {to}"),
            Source::Outdated => format!("would bring {at} to {TAG} with this build's patch and build it into {to}"),
            Source::Patched(_) => format!("would build {at} into {to}"),
            Source::Edited(_) => format!("would build {at} as it is, which has changes the patch does not, into {to}"),
        };
        Ok(match tool::missing(&NEEDS) {
            Some(missing) => format!("{text}\n{missing}"),
            None => text,
        })
    }

    pub fn run(&self, reporter: &Reporter) -> Result<(), Failure> {
        tool::require("mesa", &GIT)?;
        let source = self.source()?;
        let built = self.built();
        let (at, to) = (self.source.display(), self.install.display());
        match (&source, &built) {
            (Source::Patched(tree), Some(built)) if built.of(tree) => {
                if built.pin != Some(expected_pin()) || built.probe_schema.is_none() {
                    self.record(tree, true)?;
                }
                reporter.note(&format!("mesa: current in {to}"));
                return Ok(());
            }
            (Source::Edited(tree), Some(built)) if built.of(tree) => {
                if built.probe_schema.is_none() && self.probe_schema().is_some() {
                    self.record(tree, false)?;
                }
                reporter.note(&format!("mesa: current in {to}, built from {at} as it is, which has changes the patch does not"));
                return Ok(());
            }
            _ => {}
        }
        tool::require("mesa", &NEEDS)?;
        let (tree, patched) = match source {
            Source::Missing | Source::Outdated => (self.patch(reporter)?, true),
            Source::Patched(tree) => (tree, true),
            Source::Edited(tree) => {
                reporter.note(&format!("mesa: {at} has changes the patch does not: building it as it is"));
                (tree, false)
            }
        };
        let mut log = File::create(&self.log).at(self.log.display())?;
        self.python(&mut log, reporter)?;
        self.build(&mut log, reporter)?;
        self.record(&tree, patched)?;
        reporter.note(&format!("mesa: installed in {to}"));
        Ok(())
    }
}

pub enum Installed {
    Missing,
    Stale,
    Current,
}

impl Mesa {
    pub fn installed(&self) -> Installed {
        match self.built() {
            None => Installed::Missing,
            Some(built) if built.outdated().is_some() => Installed::Stale,
            Some(_) => Installed::Current,
        }
    }

    pub fn place(&self) -> &Path {
        &self.install
    }

    /// The pin recorded by the installed build, if its build marker is readable.
    /// Only reads the marker; it never writes or rebuilds anything.
    pub fn built_pin(&self) -> Option<String> {
        self.built()?.pin.filter(|pin| !pin.trim().is_empty())
    }

    /// Expected versus built Mesa patch pins for this install, classified for the
    /// active RADV. `bundled` says whether the active RADV is this install's bundled
    /// driver: an external or system ICD is `not-bundled`, with neither pin attached.
    /// This helper is read-only and never schedules or runs a Mesa rebuild.
    pub fn pin_report(&self, bundled: bool) -> MesaPinReport {
        if !bundled {
            return MesaPinReport {
                status: MesaPinStatus::NotBundled,
                expected: None,
                built: None,
                warning: Some(NOT_BUNDLED_WARNING.to_owned()),
            };
        }
        let expected = expected_pin();
        let Some(built) = self.built_pin() else {
            return MesaPinReport {
                status: MesaPinStatus::Unknown,
                expected: Some(expected),
                built: None,
                warning: Some(UNKNOWN_WARNING.to_owned()),
            };
        };
        if built == expected {
            MesaPinReport {
                status: MesaPinStatus::Match,
                expected: Some(expected),
                built: Some(built),
                warning: None,
            }
        } else {
            MesaPinReport {
                status: MesaPinStatus::Stale,
                expected: Some(expected),
                built: Some(built),
                warning: Some(STALE_WARNING.to_owned()),
            }
        }
    }
}

pub fn probe_mismatch(settings: &Settings) -> Option<String> {
    let mesa = Mesa::of(settings);
    let schema = mesa.built()?.probe_schema?;
    let expected = pengvin_probe::facts::digest();
    (schema != expected).then(|| format!(
        "profiling: RADV uses probe schema {schema:016x}, expected {expected:016x}. GPU command times and counters will be missing. update the probe hooks in {} and run pengvin setup mesa",
        mesa.source.display()
    ))
}

pub fn stale(settings: &Settings) -> Option<String> {
    let mesa = Mesa::of(settings);
    let why = mesa.built()?.outdated()?;
    Some(format!(
        "mesa: the RADV in {} was built {why}: pengvin setup rebuilds it",
        mesa.install.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_core::paths::Place;

    fn settings_in(temp: &tempfile::TempDir) -> Settings {
        let mut settings = Settings::default();
        settings.paths.deps = Place::new(temp.path().join("deps"));
        settings
    }

    fn write_installed(settings: &Settings, pin: Option<&str>) {
        let manifest = settings.paths.radv_icd();
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(&manifest, b"{}").unwrap();
        let built = serde_json::json!({
            "tree": "fixture",
            "pin": pin,
            "options": null,
            "probe_schema": null,
        });
        std::fs::write(settings.paths.radv().join(BUILT), serde_json::to_vec(&built).unwrap()).unwrap();
    }

    fn assert_warning(report: &MesaPinReport) {
        let warning = report.warning.as_deref().expect("warning");
        assert!(!warning.is_empty() && warning.len() <= 160);
        assert!(warning.is_ascii());
        assert!(!warning.contains(['/', '\\', '~', '@']));
    }

    #[test]
    fn mesa_pin_status_classifies_match_stale_unknown_and_not_bundled() {
        let expected = expected_pin();
        assert!(expected.starts_with(COMMIT));
        assert_eq!(expected.split_whitespace().count(), 2);

        let matching = tempfile::tempdir().unwrap();
        let settings = settings_in(&matching);
        write_installed(&settings, Some(&expected));
        let report = Mesa::of(&settings).pin_report(true);
        assert_eq!(report.status, MesaPinStatus::Match);
        assert_eq!(report.expected.as_deref(), Some(expected.as_str()));
        assert_eq!(report.built.as_deref(), Some(expected.as_str()));
        assert_eq!(report.warning, None);
        assert_eq!(serde_json::to_value(&report).unwrap()["status"], "match");

        let stale = tempfile::tempdir().unwrap();
        let settings = settings_in(&stale);
        let old = format!("{} {}", "0".repeat(40), "1".repeat(64));
        write_installed(&settings, Some(&old));
        let report = Mesa::of(&settings).pin_report(true);
        assert_eq!(report.status, MesaPinStatus::Stale);
        assert_eq!(report.expected.as_deref(), Some(expected.as_str()));
        assert_eq!(report.built.as_deref(), Some(old.as_str()));
        assert_warning(&report);
        assert!(report.warning.as_deref().is_some_and(|warning| warning.contains("setup mesa")));
        assert_eq!(serde_json::to_value(&report).unwrap()["status"], "stale");

        for (case, write) in [
            ("missing marker", false),
            ("empty pin", true),
        ] {
            let unknown = tempfile::tempdir().unwrap();
            let settings = settings_in(&unknown);
            if write {
                write_installed(&settings, None);
            }
            let report = Mesa::of(&settings).pin_report(true);
            assert_eq!(report.status, MesaPinStatus::Unknown, "case {case}");
            assert_eq!(report.expected.as_deref(), Some(expected.as_str()), "case {case}");
            assert_eq!(report.built, None, "case {case}");
            assert_warning(&report);
            assert!(report.warning.as_deref().is_some_and(|warning| warning.contains("setup mesa")));
            assert_eq!(serde_json::to_value(&report).unwrap()["status"], "unknown");
        }

        let external = tempfile::tempdir().unwrap();
        let settings = settings_in(&external);
        write_installed(&settings, Some(&expected));
        let report = Mesa::of(&settings).pin_report(false);
        assert_eq!(report.status, MesaPinStatus::NotBundled);
        assert_eq!(report.expected, None, "the bundled pin is not attached to an external driver");
        assert_eq!(report.built, None, "the bundled build pin is not attached to an external driver");
        assert_warning(&report);
        assert_eq!(serde_json::to_value(&report).unwrap()["status"], "not-bundled");
    }

    #[test]
    fn mesa_pin_report_is_read_only_and_never_rebuilds() {
        let temp = tempfile::tempdir().unwrap();
        let settings = settings_in(&temp);
        let old = format!("{} {}", "a".repeat(40), "b".repeat(64));
        write_installed(&settings, Some(&old));
        let install = settings.paths.radv();
        let marker = install.join(BUILT);
        let before_marker = std::fs::read(&marker).unwrap();
        let before_entries: Vec<_> = std::fs::read_dir(&install)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        let before_deps: Vec<_> = std::fs::read_dir(&settings.paths.deps)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();

        let stale = Mesa::of(&settings).pin_report(true);
        assert_eq!(stale.status, MesaPinStatus::Stale);
        assert!(stale.warning.is_some());
        let external = Mesa::of(&settings).pin_report(false);
        assert_eq!(external.status, MesaPinStatus::NotBundled);

        assert_eq!(std::fs::read(&marker).unwrap(), before_marker);
        let after_entries: Vec<_> = std::fs::read_dir(&install)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        let after_deps: Vec<_> = std::fs::read_dir(&settings.paths.deps)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(after_entries, before_entries);
        assert_eq!(after_deps, before_deps);
        assert!(!settings.paths.deps.join("mesa/build").exists());
    }
}
