use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::bus::Bus;
use super::driver::{Driver, Gpu};
use super::failure::{At, Failure};
use super::spec::driver_variable;
use crate::settings::{Decided, Family, Launch, Resolved, Settings};

pub const GAME_EXE: &str = "game_scarlett_master.exe";
const SHADERS: &str = "shaders.rpf";
const TITLE_DLLS: [&str; 5] = [
    "msvcp140.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "libHttpClient.GDK.dll",
    "Bink2Scarlett.dll",
];
const TITLE_TUNABLES: &str = "glibc.pthread.rseq=0:glibc.malloc.arena_max=2:glibc.malloc.trim_threshold=131072";
const TITLE_MODS_TUNABLES: &str = "glibc.pthread.rseq=0:glibc.malloc.arena_max=2:glibc.malloc.trim_threshold=131072:glibc.rtld.optional_static_tls=8192";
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

    fn runnable(self) -> Result<Self, Failure> {
        let present: Vec<String> = std::fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_ascii_lowercase())
            .collect();
        let missing: Vec<&str> = TITLE_DLLS
            .into_iter()
            .filter(|dll| !present.contains(&dll.to_ascii_lowercase()))
            .collect();
        if !missing.is_empty() {
            return Err(Failure::Game(format!("{} has no {}", self.0.display(), missing.join(" or "))));
        }
        Ok(self)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn exe(&self) -> PathBuf {
        self.0.join(GAME_EXE)
    }

    #[cfg(feature = "profiling")]
    pub fn build_hash(&self) -> std::io::Result<String> {
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(std::fs::File::open(self.exe())?)?;
        Ok(hasher.finalize().to_hex().to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub(crate) digest: String,
    pub(super) nvidia: bool,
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
    pub decided: Decided,
}

pub enum Note {
    Mesa(String),
    Graphics(crate::setup::Step, String),
    Hud,
    Memory,
    Settings(String),
    /// Resizable BAR is off on the card the run lands on.
    Rebar(String),
    PageTables(String),
}

impl Note {
    /// The card's bus, with resizable BAR off.
    pub fn rebar(bus: &Bus) -> Self {
        let cost = if bus.runs_out() {
            "where it runs out and the GPU is lost within seconds of play"
        } else {
            "which costs frame rate"
        };
        Self::Rebar(format!(
            "resizable BAR is off: the CPU reaches {} MB of the card's memory, so the title's memory stays in system RAM, \
             {cost}. Turn on Above 4G Decoding and Re-Size BAR (Smart Access Memory) in the BIOS, with CSM off",
            bus.window >> 20
        ))
    }

    pub fn page_tables(mode: i32) -> Self {
        Self::PageTables(format!(
            "amdgpu.vm_update_mode={mode}: the kernel waits for the card to finish its queued work before each change to \
             the title's GPU memory, which happens many times a second, so the title stutters. Remove \
             amdgpu.vm_update_mode from the kernel command line"
        ))
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Mesa(text)
            | Self::Graphics(_, text)
            | Self::Settings(text)
            | Self::Rebar(text)
            | Self::PageTables(text) => text,
            Self::Hud => "hud: display.hud is on but MangoHud is not installed: the title runs with no overlay",
            Self::Memory => "memory: no systemd user session available to set a separate limit",
        }
    }
}

pub struct Plan {
    pub settings: Settings,
    pub decided: Decided,
    pub exe: PathBuf,
    pub game: GameDir,
    pub gpus: Vec<Gpu>,
    /// How the card the title runs on reaches the CPU, when it hangs off a PCIe link.
    pub bus: Option<Bus>,
    pub driver: Driver,
    pub scope: bool,
    pub memory_max_mib: u64,
    /// The memory a shader pass may use when no title runs beside it.
    pub compile_memory_max_mib: u64,
    pub stamp: Stamp,
    pub notes: Vec<Note>,
}

fn vise_preloaded() -> bool {
    !unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"vise_core_get_status".as_ptr()) }.is_null()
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

/// `mods`: the title loads a mod from `title.mods`.
fn env(settings: &Settings, driver: &Driver, title: bool, mods: bool) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let mut set = |key: &str, value: &str| {
        env.insert(key.to_owned(), value.to_owned());
    };
    set("SDL_JOYSTICK_DISABLE_UDEV", "1");
    set("DISABLE_LSFGVK", "1");
    let tunables = if !title {
        STEP_TUNABLES
    } else if mods {
        TITLE_MODS_TUNABLES
    } else {
        TITLE_TUNABLES
    };
    set("GLIBC_TUNABLES", tunables);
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
    let mode = settings.display.frame_generation.dlssg();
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

fn stamp(game: &GameDir, driver: &Driver, gpus: &[Gpu], settings: &Settings, decided: &Decided) -> Result<Stamp, Failure> {
    let mut hasher = blake3::Hasher::new();
    let mut field = |bytes: &[u8]| {
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    field(include_bytes!(concat!(env!("OUT_DIR"), "/shader_inputs")));
    field(pengvin_shader::SOURCE_HASH.as_bytes());
    if decided.shadow_batch.is_on() {
        field(b"shadow_batch");
    }
    if settings.display.fast_shaders
        && let Some(hash) = pengvin_gpu::d3d12x::precompile::native_shader_hash()
    {
        field(hash.as_bytes());
    }
    for name in std::iter::once(SHADERS).chain(pengvin_gpu::d3d12x::precompile::EMBEDDED) {
        let path = game.path().join(name);
        let metadata = match std::fs::metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && name.ends_with(".dll") => continue,
            result => result.at(path.display())?,
        };
        let modified = metadata
            .modified()
            .at(path.display())?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        field(name.as_bytes());
        field(format!("{} {}", metadata.len(), modified.as_nanos()).as_bytes());
    }
    field(driver.identity(gpus, settings).at("the Vulkan driver's library")?.as_bytes());
    for gpu in gpus {
        field(format!("{:#x} {} {}", gpu.vendor, gpu.device, gpu.revision).as_bytes());
    }
    for (key, value) in env(settings, driver, false, false) {
        if driver.family == Family::Nvidia && key == "__GL_SHADER_DISK_CACHE_PATH" {
            continue;
        }
        if driver.family == Family::Radv
            && (key == "MESA_SHADER_CACHE_DIR"
                || (key == "VK_DRIVER_FILES" && driver.icd.as_deref() == Some(&settings.paths.radv_icd())))
            && !settings.driver.env.keys().any(|name| name.as_str() == key)
        {
            continue;
        }
        if driver_variable(&key) && key != "MESA_SHADER_CACHE_MAX_SIZE" {
            field(format!("{key}={value}").as_bytes());
        }
    }
    if let Some(hash) = pengvin_gpu::d3d12x::precompile::roots_stamp(&settings.paths.cache) {
        field(hash.as_bytes());
    }
    Ok(Stamp { digest: hasher.finalize().to_hex().to_string(), nvidia: driver.family == crate::settings::Family::Nvidia })
}

impl Plan {
    pub fn inspect(
        settings: &Settings,
        file: &Path,
        driver: &Driver,
        bus: Option<&Bus>,
    ) -> Result<(GameDir, Vec<Note>), Vec<Failure>> {
        let mut problems = Vec::new();
        let game = GameDir::check(settings, file)
            .and_then(GameDir::runnable)
            .map_err(|failure| problems.push(failure))
            .ok();
        if let Some(problem) = driver.problem(settings) {
            problems.push(Failure::Driver(problem));
        }
        if let Some(problem) = settings.paths.custom_fsr4_error() {
            problems.push(Failure::Config(problem));
        }
        if settings.input.keyboard_mouse && let rico::settings::KeyBinds::File(path) = &settings.input.key_binds
            && let Err(why) = crate::settings::binding_file(path)
        {
            problems.push(Failure::Config(format!("input.key_binds: {why}")));
        }
        problems.extend(settings.display.conflicts().into_iter().map(|why| Failure::Config(why.to_owned())));
        if let Some(why) = settings.experiments.conflict() {
            problems.push(Failure::Config(why.to_owned()));
        }
        if vise_preloaded() {
            problems.push(Failure::Config("VISE loads from the Mods page, not from LD_PRELOAD.".to_owned()));
        }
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
        let user_bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|addr| !addr.is_empty())
            || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| Path::new(&dir).join("bus").exists());
        if !user_bus || !on_path("systemd-run") {
            notes.push(Note::Memory);
        }
        if let Some(bus) = bus
            && bus.rebar() == Some(false)
        {
            notes.push(Note::rebar(bus));
        }
        if driver.family == Family::Radv
            && let Some(mode) = super::driver::cpu_page_tables()
        {
            notes.push(Note::page_tables(mode));
        }
        Ok((game, notes))
    }

    pub fn new(resolved: &Resolved) -> Result<Self, Vec<Failure>> {
        let gpus = super::driver::gpus();
        let driver = Driver::choose(&resolved.settings, &gpus);
        let bus = Bus::of(&gpus);
        let (game, notes) = Self::inspect(&resolved.settings, &resolved.file, &driver, bus.as_ref())?;
        let settings = resolved.settings.clone();
        let decided = Decided::at_launch(&Launch { settings: &settings, driver: &driver, gpus: &gpus });
        let exe = std::env::current_exe().at("this program's own file").map_err(|failure| vec![failure])?;
        let stamp = stamp(&game, &driver, &gpus, &settings, &decided).map_err(|failure| vec![failure])?;
        let scope = !notes.iter().any(|note| matches!(note, Note::Memory));
        let available = available_mib();
        let memory_max_mib = budget(available, settings.run.keep_free.mib());
        let compile_memory_max_mib = budget(available, settings.run.compile_keep_free.mib());
        Ok(Self {
            settings,
            decided,
            exe,
            game,
            gpus,
            bus,
            driver,
            scope,
            memory_max_mib,
            compile_memory_max_mib,
            stamp,
            notes,
        })
    }

    pub fn title_env(&self) -> BTreeMap<String, String> {
        let mods = crate::mods_folder::has_enabled_mods(self.settings.title.mods.as_deref());
        env(&self.settings, &self.driver, true, mods)
    }

    pub fn steps(&self) -> Steps {
        Steps {
            exe: self.exe.clone(),
            env: env(&self.settings, &self.driver, false, false),
            game: self.game.clone(),
            stamp: self.stamp.clone(),
            memory_mib: self.memory_max_mib,
            scoped: self.scope,
            settings: self.settings.clone(),
            decided: self.decided.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{budget, dlssg_env};
    use crate::settings::experiments::Decision;
    use crate::settings::{Decided, FrameGeneration, Settings};
    use pengvin_core::paths::Place;

    #[test]
    fn moving_the_nvidia_cache_keeps_the_precompile_stamp() {
        use super::{Driver, Family, GAME_EXE, GameDir, SHADERS, env, stamp};

        let temp = tempfile::tempdir().unwrap();
        let game = GameDir(temp.path().to_owned());
        std::fs::write(game.path().join(SHADERS), []).unwrap();
        std::fs::write(game.path().join(GAME_EXE), []).unwrap();
        let driver = Driver { family: Family::Nvidia, icd: None, reason: String::new() };
        let mut settings = Settings::default();
        let plain = Decided::outside_a_run(&settings.experiments);
        settings.paths.cache = Place::new(temp.path().join("old"));
        let original = stamp(&game, &driver, &[], &settings, &plain).unwrap();

        settings.paths.cache = Place::new(temp.path().join("new"));
        let vars = env(&settings, &driver, false, false);
        assert_eq!(vars["__GL_SHADER_DISK_CACHE_PATH"], settings.paths.cache.join("nvidia").to_string_lossy());
        assert_eq!(stamp(&game, &driver, &[], &settings, &plain).unwrap(), original);

        settings.driver.env = toml::from_str(r#"__GL_SHADER_DISK_CACHE = "0""#).unwrap();
        assert_ne!(stamp(&game, &driver, &[], &settings, &plain).unwrap(), original);

        let radv = Driver { family: Family::Radv, ..driver };
        settings.driver.env.clear();
        let before = stamp(&game, &radv, &[], &settings, &plain).unwrap();
        settings.driver.env = toml::from_str(r#"__GL_SHADER_DISK_CACHE_PATH = "other""#).unwrap();
        assert_ne!(stamp(&game, &radv, &[], &settings, &plain).unwrap(), before);
    }

    #[test]
    fn enabling_shadow_batches_invalidates_the_plain_draw_precompile() {
        use super::{Driver, Family, GAME_EXE, GameDir, SHADERS, stamp};

        let temp = tempfile::tempdir().unwrap();
        let game = GameDir(temp.path().to_owned());
        std::fs::write(game.path().join(SHADERS), []).unwrap();
        std::fs::write(game.path().join(GAME_EXE), []).unwrap();
        let mut settings = Settings::default();
        settings.paths.cache = Place::new(temp.path());
        let driver = Driver { family: Family::Radv, icd: None, reason: String::new() };
        let mut decided = Decided::outside_a_run(&settings.experiments);
        decided.shadow_batch = Decision { on: Some(false), why: String::new() };
        let plain = stamp(&game, &driver, &[], &settings, &decided).unwrap();

        decided.shadow_batch = Decision { on: Some(true), why: String::new() };
        assert_ne!(stamp(&game, &driver, &[], &settings, &decided).unwrap(), plain);
    }

    #[test]
    fn creating_a_roots_journal_keeps_the_stamp_but_truncating_it_invalidates_it() {
        use super::{Driver, Family, GAME_EXE, GameDir, SHADERS, stamp};

        let temp = tempfile::tempdir().unwrap();
        let game = GameDir(temp.path().to_owned());
        std::fs::write(game.path().join(SHADERS), []).unwrap();
        std::fs::write(game.path().join(GAME_EXE), []).unwrap();
        let mut settings = Settings::default();
        settings.paths.cache = Place::new(temp.path());
        let driver = Driver { family: Family::Radv, icd: None, reason: String::new() };
        let plain = Decided::outside_a_run(&settings.experiments);
        let current = || stamp(&game, &driver, &[], &settings, &plain).unwrap();
        let shaders = temp.path().join("shaders");
        std::fs::create_dir(&shaders).unwrap();
        let roots = shaders.join("native-roots.bin");

        let absent = current();
        std::fs::write(&roots, b"PVROOT01").unwrap();
        assert_eq!(current(), absent);
        std::fs::write(&roots, []).unwrap();
        assert_ne!(current(), absent);
    }

    /// The title finds the nvxrt layer first on the loader's layer path, keeping folders already there; Lite also
    /// turns off the layer's launch groups; off sets nothing.
    #[test]
    fn frame_generation_puts_its_layer_first_on_the_layer_path() {
        let cases = [
            (FrameGeneration::Off, None, None, None),
            (FrameGeneration::Full, None, Some("/deps/dlssg/nvxrt"), None),
            (FrameGeneration::Lite, Some("/other"), Some("/deps/dlssg/nvxrt:/other"), Some("0")),
            (FrameGeneration::Full, Some("/deps/dlssg/nvxrt:/other"), Some("/deps/dlssg/nvxrt:/other"), None),
        ];
        for (mode, before, layer_path, groups) in cases {
            let mut settings = Settings::default();
            settings.paths.deps = Place::new("/deps");
            settings.display.frame_generation = mode;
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

    #[test]
    fn title_env_reserves_optional_static_tls_only_when_the_title_loads_a_mod() {
        use super::{Driver, Family, STEP_TUNABLES, TITLE_MODS_TUNABLES, TITLE_TUNABLES, env};

        let driver = Driver { family: Family::Radv, icd: None, reason: String::new() };
        let cases = [
            (false, false, STEP_TUNABLES),
            (false, true, STEP_TUNABLES),
            (true, false, TITLE_TUNABLES),
            (true, true, TITLE_MODS_TUNABLES),
        ];
        for (title, mods, expected) in cases {
            let vars = env(&Settings::default(), &driver, title, mods);
            assert_eq!(vars["GLIBC_TUNABLES"], expected, "title={title} mods={mods}");
        }
    }
}
