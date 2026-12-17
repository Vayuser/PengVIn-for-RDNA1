use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::driver::{Driver, Gpu};
use super::failure::{At, Failure};
use super::spec::driver_variable;
use crate::settings::{Resolved, Settings};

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

    pub fn build_hash(&self) -> std::io::Result<String> {
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(std::fs::File::open(self.exe())?)?;
        Ok(hasher.finalize().to_hex().to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    digest: String,
    nvidia: bool,
}

impl Stamp {
    pub fn inputs(&self, game: &Path) -> pengvin_gpu::d3d12x::precompile::Inputs {
        pengvin_gpu::d3d12x::precompile::Inputs::new(&self.digest, self.nvidia.then_some(game))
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

pub enum Note {
    Mesa(String),
    Graphics(crate::setup::Step, String),
    Hud,
    Memory,
    Settings(String),
}

impl Note {
    pub fn message(&self) -> &str {
        match self {
            Self::Mesa(text) | Self::Graphics(_, text) | Self::Settings(text) => text,
            Self::Hud => "hud: display.hud is on but MangoHud is not installed: the title runs with no overlay",
            Self::Memory => "memory: no systemd-run here, so the title runs without a memory limit",
        }
    }
}

pub struct Plan {
    pub settings: Settings,
    pub exe: PathBuf,
    pub game: GameDir,
    pub gpus: Vec<Gpu>,
    pub driver: Driver,
    pub scope: bool,
    pub memory_max_mib: u64,
    /// The memory a shader pass may use when no title runs beside it.
    pub compile_memory_max_mib: u64,
    pub stamp: Stamp,
    pub notes: Vec<Note>,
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

pub(crate) fn available_ram_mib() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        / 1024
}

/// The memory a step may use out of `available`, keeping `reserve` free; never under 2 GiB.
fn budget(available: u64, reserve: u64) -> u64 {
    available.saturating_sub(reserve).max(2048)
}

fn available_mib() -> u64 {
    let available = available_ram_mib();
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
    env.extend(dlssg_env(settings, std::env::var_os("VK_ADD_LAYER_PATH")));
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

fn dlssg_env(settings: &Settings, layer_path: Option<std::ffi::OsString>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mode = settings.display.dlss_frame_generation;
    if !settings.prepare_dlssg() {
        return env;
    }
    let layer = settings.paths.dlssg().join(pengvin_gpu::vk::dlssg::LAYER_FOLDER);
    let before = layer_path.into_iter().flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>());
    let paths: Vec<PathBuf> = std::iter::once(layer.clone()).chain(before.filter(|p| *p != layer)).collect();
    if let Ok(joined) = std::env::join_paths(paths) {
        env.insert("VK_ADD_LAYER_PATH".to_owned(), joined.to_string_lossy().into_owned());
    }
    env.insert("NVXRT_CACHE".to_owned(), crate::setup::dlssg_cache(settings).to_string_lossy().into_owned());
    env.insert("NVXRT_TEX".to_owned(), "hw".to_owned());
    env.insert("NVXRT_ACC".to_owned(), "fast".to_owned());
    if mode == pengvin_gpu::vk::dlssg::Mode::Lite {
        env.insert("NVXRT_GROUPS".to_owned(), "0".to_owned());
    }
    env
}

fn stamp(game: &GameDir, driver: &Driver, gpus: &[Gpu], settings: &Settings) -> Result<Stamp, Failure> {
    let mut hasher = blake3::Hasher::new();
    let mut field = |bytes: &[u8]| {
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    field(env!("PENGVIN_SHADER_INPUTS").as_bytes());
    field(pengvin_shader::SOURCE_HASH.as_bytes());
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
    Ok(Stamp { digest: hasher.finalize().to_hex().to_string(), nvidia: driver.family == crate::settings::Family::Nvidia })
}

impl Plan {
    pub fn inspect(settings: &Settings, file: &Path, driver: &Driver) -> Result<(GameDir, Vec<Note>), Vec<Failure>> {
        let mut problems = Vec::new();
        let game = GameDir::check(settings, file).map_err(|failure| problems.push(failure)).ok();
        if let Some(problem) = driver.problem(settings) {
            problems.push(Failure::Driver(problem));
        }
        if settings.input.keyboard_mouse && let rico::settings::KeyBinds::File(path) = &settings.input.key_binds
            && let Err(why) = crate::settings::binding_file(path)
        {
            problems.push(Failure::Config(format!("input.key_binds: {why}")));
        }
        problems.extend(settings.display.conflicts().into_iter().map(|why| Failure::Config(why.to_owned())));
        problems.extend(settings.dev.refusals().into_iter().map(Failure::Config));
        let Some(game) = game else {
            return Err(problems);
        };
        if !problems.is_empty() {
            return Err(problems);
        }
        let mut notes = Vec::new();
        if driver.icd.as_deref() == Some(settings.paths.radv_icd().as_path())
            && let Some(note) = crate::setup::mesa::stale(settings)
        {
            notes.push(Note::Mesa(note));
        }
        for step in crate::setup::pending(settings) {
            notes.push(Note::Graphics(step, format!("{} will be installed before launch", step.title())));
        }
        if settings.display.hud && !super::driver::mangohud_layer() {
            notes.push(Note::Hud);
        }
        if !on_path("systemd-run") {
            notes.push(Note::Memory);
        }
        Ok((game, notes))
    }

    pub fn new(resolved: &mut Resolved) -> Result<Self, Vec<Failure>> {
        let gpus = super::driver::gpus();
        let driver = Driver::for_run(resolved, &gpus);
        let (game, notes) = Self::inspect(&resolved.settings, &resolved.file, &driver)?;
        if matches!(resolved.origins.of("dev.lighting_first"), pengvin_core::config::Source::Default) {
            let dev = &mut resolved.settings.dev;
            dev.lighting_first = matches!(dev.recording_threads, None | Some(5))
                && game.build_hash().is_ok_and(|hash| hash == pengvin_game::RETAIL_BLAKE3);
        }
        let settings = resolved.settings.clone();
        let exe = std::env::current_exe().at("this program's own file").map_err(|failure| vec![failure])?;
        let stamp = stamp(&game, &driver, &gpus, &settings).map_err(|failure| vec![failure])?;
        let scope = !notes.iter().any(|note| matches!(note, Note::Memory));
        let available = available_mib();
        let memory_max_mib = budget(available, settings.run.keep_free.mib());
        let compile_memory_max_mib = budget(available, settings.run.compile_keep_free.mib());
        Ok(Self {
            settings,
            exe,
            game,
            gpus,
            driver,
            scope,
            memory_max_mib,
            compile_memory_max_mib,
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

#[cfg(test)]
mod tests {
    use super::{budget, dlssg_env};
    use crate::settings::Settings;
    use pengvin_core::paths::Place;
    use pengvin_gpu::vk::dlssg::Mode;

    /// The title finds the nvxrt layer first on the loader's layer path, keeping folders already there; Lite also
    /// turns off the layer's launch groups; off sets nothing.
    #[test]
    fn frame_generation_puts_its_layer_first_on_the_layer_path() {
        let cases = [
            (Mode::Off, None, None, None),
            (Mode::Full, None, Some("/deps/dlssg/nvxrt"), None),
            (Mode::Lite, Some("/other"), Some("/deps/dlssg/nvxrt:/other"), Some("0")),
            (Mode::Full, Some("/deps/dlssg/nvxrt:/other"), Some("/deps/dlssg/nvxrt:/other"), None),
        ];
        for (mode, before, layer_path, groups) in cases {
            let mut settings = Settings::default();
            settings.paths.deps = Place::new("/deps");
            settings.display.dlss_frame_generation = mode;
            let env = dlssg_env(&settings, before.map(std::ffi::OsString::from));
            assert_eq!(env.get("VK_ADD_LAYER_PATH").map(String::as_str), layer_path, "{mode:?} after {before:?}");
            assert_eq!(env.get("NVXRT_GROUPS").map(String::as_str), groups, "{mode:?}");
        }
    }

    #[test]
    fn a_compile_keeps_less_free_than_a_run() {
        let run = Settings::default().run;
        let available = 26_000;
        assert_eq!(budget(available, run.keep_free.mib()), 26_000 - 8192);
        assert_eq!(budget(available, run.compile_keep_free.mib()), 26_000 - 2048);
    }

    #[test]
    fn a_budget_never_falls_under_2_gib() {
        assert_eq!(budget(4096, 8192), 2048);
        assert_eq!(budget(9000, 8192), 2048);
    }
}
