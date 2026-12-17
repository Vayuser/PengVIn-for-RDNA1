use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::driver::{Driver, Gpu};
use super::failure::{At, Failure};
use super::spec::driver_variable;
use crate::settings::Settings;

pub const GAME_EXE: &str = "game_scarlett_master.exe";
const SHADERS: &str = "shaders.rpf";
const TITLE_TUNABLES: &str = "glibc.pthread.rseq=0:glibc.malloc.arena_max=2:glibc.malloc.trim_threshold=131072";
const STEP_TUNABLES: &str = "glibc.pthread.rseq=0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GameDir(PathBuf);

impl GameDir {
    pub fn check(settings: &Settings, file: &Path) -> Result<Self, Failure> {
        let Some(game) = &settings.game else {
            return Err(Failure::Game(format!(
                "no game: set game = \"/path/to/your/dump\" in {}, or pass --game",
                file.display()
            )));
        };
        if !game.is_dir() {
            return Err(Failure::Game(format!("no game folder at {game}")));
        }
        let missing: Vec<&str> = [GAME_EXE, SHADERS]
            .into_iter()
            .filter(|name| !game.join(name).is_file())
            .collect();
        if !missing.is_empty() {
            return Err(Failure::Game(format!("{game} has no {}", missing.join(" or "))));
        }
        Ok(Self(game.to_path_buf()))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn exe(&self) -> PathBuf {
        self.0.join(GAME_EXE)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Stamp(String);

impl Stamp {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Steps {
    pub exe: PathBuf,
    pub env: BTreeMap<String, String>,
    pub game: GameDir,
    pub stamp: Stamp,
    pub memory_mib: u64,
    pub scoped: bool,
    pub settings: Settings,
}

pub struct Plan {
    pub settings: Settings,
    pub exe: PathBuf,
    pub game: GameDir,
    pub gpus: Vec<Gpu>,
    pub driver: Driver,
    pub scope: bool,
    pub memory_max_mib: u64,
    pub stamp: Stamp,
    pub notes: Vec<String>,
}

pub fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(tool).is_file()))
}

pub fn sudo(args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("sudo")
        .arg("-n")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn available_mib() -> u64 {
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let available = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        / 1024;
    let pooled = sudo(&["cat", "/sys/kernel/debug/ttm/page_pool"])
        .and_then(|bytes| {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let words: Vec<&str> = text.lines().find(|line| line.starts_with("total"))?.split_whitespace().collect();
            let at = words.iter().position(|word| *word == "of")?;
            words.get(at.checked_sub(1)?)?.parse::<u64>().ok()
        })
        .unwrap_or(0)
        / 256;
    available + pooled
}

fn env(settings: &Settings, driver: &Driver, title: bool) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mut set = |key: &str, value: &str| {
        env.insert(key.to_owned(), value.to_owned());
    };
    set("SDL_JOYSTICK_DISABLE_UDEV", "1");
    set("DISABLE_LSFGVK", "1");
    set("GLIBC_TUNABLES", if title { TITLE_TUNABLES } else { STEP_TUNABLES });
    set("PULSE_PROP_OVERRIDE", "application.name=PengVIn");
    if title && settings.display.hud {
        set("MANGOHUD", "1");
        if let Some(config) = &settings.display.hud_config {
            set("MANGOHUD_CONFIGFILE", &config.to_string_lossy());
        }
    } else {
        set("MANGOHUD", "0");
        set("DISABLE_MANGOHUD", "1");
    }
    env.extend(driver.env(settings));
    env.extend(
        settings
            .driver
            .env
            .iter()
            .map(|(key, value)| (key.as_str().to_owned(), value.clone())),
    );
    env
}

fn stamp(exe: &Path, game: &GameDir, driver: &Driver, gpus: &[Gpu], settings: &Settings) -> Result<Stamp, Failure> {
    let mut hasher = blake3::Hasher::new();
    let mut field = |bytes: &[u8]| {
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    let mut ours = blake3::Hasher::new();
    ours.update_reader(std::fs::File::open(exe).at(exe.display())?)
        .at(exe.display())?;
    field(ours.finalize().as_bytes());
    let shaders = game.path().join(SHADERS);
    let archive = std::fs::metadata(&shaders).at(shaders.display())?;
    let modified = archive
        .modified()
        .at(shaders.display())?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    field(format!("{} {}", archive.len(), modified.as_nanos()).as_bytes());
    field(driver.identity(gpus).at("the Vulkan driver's library")?.as_bytes());
    for gpu in gpus {
        field(format!("{:#x} {} {}", gpu.vendor, gpu.device, gpu.revision).as_bytes());
    }
    for (key, value) in env(settings, driver, false) {
        if driver_variable(&key) && key != "MESA_SHADER_CACHE_MAX_SIZE" {
            field(format!("{key}={value}").as_bytes());
        }
    }
    let roots = pengvin_gpu::d3d12x::precompile::roots_journal(&settings.paths.cache);
    if let Ok(bytes) = std::fs::read(&roots) {
        field(blake3::hash(&bytes).as_bytes());
    }
    Ok(Stamp(hasher.finalize().to_hex().to_string()))
}

impl Plan {
    pub fn new(settings: Settings, file: &Path) -> Result<Self, Vec<Failure>> {
        let mut problems = Vec::new();
        let exe = std::env::current_exe()
            .at("this program's own file")
            .map_err(|failure| problems.push(failure))
            .ok();
        let game = GameDir::check(&settings, file).map_err(|failure| problems.push(failure)).ok();
        let gpus = super::driver::gpus();
        let driver = Driver::choose(&settings, &gpus);
        if let Some(problem) = driver.problem(&settings) {
            problems.push(Failure::Driver(problem));
        }
        let (Some(exe), Some(game)) = (exe, game) else {
            return Err(problems);
        };
        if !problems.is_empty() {
            return Err(problems);
        }
        let stamp = stamp(&exe, &game, &driver, &gpus, &settings).map_err(|failure| vec![failure])?;
        let mut notes = Vec::new();
        if driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path())
            && let Some(note) = crate::setup::mesa::stale(&settings)
        {
            notes.push(note);
        }
        let fsr4 = settings.paths.fsr4().join(pengvin_hle::modules::fidelityfx::DLL);
        if settings.display.fsr4.preset().is_some() && !fsr4.is_file() {
            notes.push(format!(
                "fsr4: display.fsr4 is on but {} is missing, so the title's own upscaler runs: pengvin setup fsr4 fetches it",
                fsr4.display()
            ));
        }
        if settings.display.hud && !super::driver::mangohud_layer() {
            notes.push("hud: display.hud is on but MangoHud is not installed: the title runs with no overlay".to_owned());
        }
        let scope = on_path("systemd-run");
        if !scope {
            notes.push("memory: no systemd-run here, so the title runs without a memory limit".to_owned());
        }
        let memory_max_mib = available_mib().saturating_sub(settings.run.keep_free.mib()).max(2048);
        Ok(Self {
            settings,
            exe,
            game,
            gpus,
            driver,
            scope,
            memory_max_mib,
            stamp,
            notes,
        })
    }

    pub fn title_env(&self) -> BTreeMap<String, String> {
        env(&self.settings, &self.driver, true)
    }

    pub fn steps(&self) -> Steps {
        Steps {
            exe: self.exe.clone(),
            env: env(&self.settings, &self.driver, false),
            game: self.game.clone(),
            stamp: self.stamp.clone(),
            memory_mib: self.memory_max_mib,
            scoped: self.scope,
            settings: self.settings.clone(),
        }
    }
}
