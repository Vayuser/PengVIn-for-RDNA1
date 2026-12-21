use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pengvin_gpu::vk::host::{MenuFacts, Rdna};
use serde::{Deserialize, Serialize};

use crate::settings::{Family, Settings, Vulkan};

pub const AMD: u32 = 0x1002;
const NVIDIA: u32 = 0x10de;
const NVIDIA_VERSION: &str = "/proc/driver/nvidia/version";
const NVIDIA_ICD: &str = "/usr/share/vulkan/icd.d/nvidia_icd.json";
const VM_UPDATE_MODE: &str = "/sys/module/amdgpu/parameters/vm_update_mode";
const SYSTEM_ICD_DIRS: [&str; 3] = [
    "/etc/vulkan/icd.d",
    "/usr/share/vulkan/icd.d",
    "/usr/local/share/vulkan/icd.d",
];

/// Which manifest selected the active RADV library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadvSource {
    Bundled,
    Manifest,
    VkDriverFiles,
    System,
}

/// The active Vulkan driver identity, resolved from the manifest the child will use.
/// `library` is the resolved (canonicalized) shared object path and `build_id` is its
/// BLAKE3 digest; the path itself stays local for the shareable benchmark export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRadv {
    pub source: RadvSource,
    pub bundled: bool,
    pub manifest: Option<PathBuf>,
    pub library: Option<PathBuf>,
    pub build_id: Option<String>,
}

impl ActiveRadv {
    /// The resolved shared library's file name, when it is safe to publish as a label.
    pub fn library_name(&self) -> Option<String> {
        let name = self.library.as_ref()?.file_name()?.to_str()?;
        let safe = !name.is_empty()
            && name.len() <= 120
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        safe.then(|| name.to_owned())
    }

    /// A privacy-safe identity for the resolved library path.
    pub fn path_id(&self) -> Option<String> {
        let path = self.library.as_ref()?;
        Some(
            blake3::hash(path.to_string_lossy().as_bytes())
                .to_hex()
                .to_string(),
        )
    }
}

struct ResolvedManifest {
    manifest: PathBuf,
    declared: String,
    library: PathBuf,
}

/// Resolves the RADV library the child will load, including external `VK_DRIVER_FILES`
/// overrides from `driver.env` and system ICDs. A `None` means no RADV driver is active.
pub(crate) fn active_radv(settings: &Settings, driver: &Driver) -> Option<ActiveRadv> {
    let system_dirs: Vec<PathBuf> = SYSTEM_ICD_DIRS.iter().map(PathBuf::from).collect();
    active_radv_in(settings, driver, &system_dirs)
}

pub(crate) fn active_radv_in(
    settings: &Settings,
    driver: &Driver,
    system_dirs: &[PathBuf],
) -> Option<ActiveRadv> {
    let overridden = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES"]
        .into_iter()
        .find_map(|key| {
            settings
                .driver
                .env
                .iter()
                .find_map(|(name, value)| {
                    (name.as_str() == key && !value.trim().is_empty()).then_some(value.trim().to_owned())
                })
        });
    if let Some(value) = overridden {
        let manifests: Vec<PathBuf> = std::env::split_paths(std::ffi::OsStr::new(&value))
            .filter(|path| !path.as_os_str().is_empty())
            .map(PathBuf::from)
            .collect();
        let (manifest, library, build_id) = resolve_manifests(&manifests, &[]);
        return Some(ActiveRadv {
            source: RadvSource::VkDriverFiles,
            bundled: false,
            manifest,
            library,
            build_id,
        });
    }
    if driver.family != Family::Radv {
        return None;
    }
    if let Some(icd) = driver.icd.as_deref() {
        let bundled = icd == settings.paths.radv_icd().as_path();
        let source = if bundled {
            RadvSource::Bundled
        } else {
            RadvSource::Manifest
        };
        let extra = if bundled {
            let install = settings.paths.radv();
            vec![
                install.join("lib"),
                install.join("lib64"),
                install.join("lib/x86_64-linux-gnu"),
            ]
        } else {
            Vec::new()
        };
        let (manifest, library, build_id) = resolve_manifests(&[icd.to_path_buf()], &extra);
        return Some(ActiveRadv {
            source,
            bundled,
            manifest: manifest.or_else(|| Some(icd.to_path_buf())),
            library,
            build_id,
        });
    }
    let manifest = find_system_radv(system_dirs);
    let (manifest, library, build_id) = match manifest {
        Some(path) => resolve_manifests(&[path], &[]),
        None => (None, None, None),
    };
    Some(ActiveRadv {
        source: RadvSource::System,
        bundled: false,
        manifest,
        library,
        build_id,
    })
}

fn resolve_manifests(
    manifests: &[PathBuf],
    extra_dirs: &[PathBuf],
) -> (Option<PathBuf>, Option<PathBuf>, Option<String>) {
    let mut first = None;
    for path in manifests {
        let Some(resolved) = resolve_manifest_library(path, extra_dirs) else {
            continue;
        };
        let build_id = library_build_id(&resolved.library);
        let item = (
            Some(resolved.manifest.clone()),
            Some(resolved.library.clone()),
            build_id,
        );
        if is_radv_manifest(path, &resolved.declared) {
            return item;
        }
        if first.is_none() {
            first = Some(item);
        }
    }
    first.unwrap_or((None, None, None))
}

fn resolve_manifest_library(manifest: &Path, extra_dirs: &[PathBuf]) -> Option<ResolvedManifest> {
    let text = std::fs::read_to_string(manifest).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let declared = json
        .get("ICD")?
        .get("library_path")?
        .as_str()?
        .trim()
        .to_owned();
    if declared.is_empty() {
        return None;
    }
    let declared_path = Path::new(&declared);
    let raw = if declared_path.is_absolute() {
        declared_path.to_path_buf()
    } else if declared_path.components().count() > 1 {
        manifest
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(declared_path)
    } else {
        find_soname(&declared, extra_dirs)?
    };
    let library = std::fs::canonicalize(raw).ok()?;
    if !library.is_file() {
        return None;
    }
    let manifest = std::fs::canonicalize(manifest).ok()?;
    Some(ResolvedManifest {
        manifest,
        declared,
        library,
    })
}

fn is_radv_manifest(path: &Path, declared: &str) -> bool {
    let mut text = declared.to_ascii_lowercase();
    if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
        text.push(' ');
        text.push_str(&name.to_ascii_lowercase());
    }
    text.contains("radeon") || text.contains("radv")
}

fn find_system_radv(dirs: &[PathBuf]) -> Option<PathBuf> {
    let mut entries = Vec::new();
    for dir in dirs {
        let Ok(read) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let is_json = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
            if is_json && path.is_file() {
                entries.push(path);
            }
        }
    }
    entries.sort();
    entries.into_iter().find(|path| {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        name.contains("radeon")
            || name.contains("radv")
            || resolve_manifest_library(path, &[])
                .is_some_and(|resolved| is_radv_manifest(path, &resolved.declared))
    })
}

fn find_soname(name: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("LD_LIBRARY_PATH") {
        dirs.extend(std::env::split_paths(&path).filter(|dir| !dir.as_os_str().is_empty()));
    }
    dirs.extend(extra_dirs.iter().cloned());
    dirs.extend(
        [
            "/lib/x86_64-linux-gnu",
            "/usr/lib/x86_64-linux-gnu",
            "/lib64",
            "/usr/lib64",
            "/lib",
            "/usr/lib",
            "/usr/local/lib",
        ]
        .iter()
        .map(PathBuf::from),
    );
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

fn library_build_id(path: &Path) -> Option<String> {
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(std::fs::File::open(path).ok()?)
        .ok()?;
    Some(hasher.finalize().to_hex().to_string())
}

pub use pengvin_core::gpu::{Gpu, gpus};
pub(crate) fn discrete_rdna2(gpu: &Gpu) -> bool {
    gpu.vendor == AMD && gpu.device_id().is_some_and(MenuFacts::discrete_rdna2)
}

pub(crate) fn rdna4(gpu: &Gpu) -> bool {
    gpu.device_id()
        .is_some_and(|id| MenuFacts::resolve(gpu.vendor, id, "").rdna == Rdna::Rdna4)
}

pub(crate) fn rdna3(gpu: &Gpu) -> bool {
    gpu.device_id()
        .is_some_and(|id| MenuFacts::resolve(gpu.vendor, id, "").rdna == Rdna::Rdna3)
}

pub(crate) fn nvidia_version_text() -> Option<String> {
    std::fs::read_to_string(NVIDIA_VERSION).ok()
}

fn nvidia_version() -> Option<String> {
    let text = nvidia_version_text()?;
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("NVRM version:"))
        .or_else(|| text.lines().find(|line| !line.trim().is_empty()))?;
    Some(line.trim().to_owned()).filter(|line| !line.is_empty())
}

#[derive(Debug, Clone)]
pub struct Driver {
    pub family: Family,
    pub icd: Option<PathBuf>,
    pub reason: String,
}

impl Driver {
    pub fn supports_ray_regeneration(&self, gpus: &[Gpu]) -> bool {
        self.family == Family::Radv && gpus.iter().any(rdna4)
    }

    pub fn choose(settings: &Settings, gpus: &[Gpu]) -> Self {
        let preferred = Self::preferred(settings, gpus);
        if settings.driver.vulkan != Vulkan::Auto
            || settings.driver.gpu.is_some()
            || settings.driver.overrides_icd()
            || preferred.family != Family::Radv
            || preferred.icd.as_ref().is_none_or(|icd| icd.is_file())
        {
            return preferred;
        }
        let bound = gpus.iter().any(|gpu| {
            gpu.vendor == NVIDIA
                && gpu.sysfs.join("driver").read_link().is_ok_and(|path| path.ends_with("nvidia"))
        });
        let fallback = Self::nvidia("patched RADV missing, NVIDIA driver available");
        if bound && fallback.icd.is_some() { fallback } else { preferred }
    }

    fn nvidia(reason: &str) -> Self {
        Self {
            family: Family::Nvidia,
            icd: Some(PathBuf::from(NVIDIA_ICD)).filter(|icd| icd.is_file()),
            reason: reason.to_owned(),
        }
    }

    pub fn preferred(settings: &Settings, gpus: &[Gpu]) -> Self {
        let named = |family, icd, reason: &str| Self {
            family,
            icd,
            reason: reason.to_owned(),
        };
        let has_nvidia = || gpus.iter().any(|gpu| gpu.vendor == NVIDIA) || nvidia_version().is_some();
        let patched = Some(settings.paths.radv_icd());
        match &settings.driver.vulkan {
            Vulkan::Radv => named(Family::Radv, patched, "driver.vulkan"),
            Vulkan::Host if has_nvidia() => Self::nvidia("driver.vulkan"),
            Vulkan::Host => named(Family::Radv, patched, "no NVIDIA GPU for driver.vulkan = host"),
            Vulkan::Manifest { icd, family } => named(*family, Some(icd.to_path_buf()), "driver.vulkan"),
            Vulkan::Auto => {
                match settings.driver.gpu.map(|card| card.vendor) {
                    Some(NVIDIA) => return Self::nvidia("driver.gpu"),
                    Some(AMD) => return named(Family::Radv, patched, "driver.gpu"),
                    _ => {}
                }
                let boot = gpus.iter().find(|gpu| gpu.boot).map(|gpu| gpu.vendor);
                let largest = gpus
                    .iter()
                    .filter(|gpu| gpu.memory > 0)
                    .max_by_key(|gpu| gpu.memory)
                    .map(|gpu| gpu.vendor);
                match (boot, largest) {
                    (Some(NVIDIA), _) => Self::nvidia("primary NVIDIA GPU"),
                    (Some(AMD), _) => named(Family::Radv, patched, "primary AMD GPU"),
                    (_, Some(NVIDIA)) => Self::nvidia("largest GPU is NVIDIA"),
                    (_, Some(AMD)) => named(Family::Radv, patched, "largest GPU is AMD"),
                    _ if has_nvidia() => Self::nvidia("NVIDIA GPU detected"),
                    _ => named(Family::Radv, patched, "no NVIDIA GPU detected"),
                }
            }
        }
    }

    pub fn problem(&self, settings: &Settings) -> Option<String> {
        let icd = self.icd.as_ref()?;
        if icd.is_file() {
            return None;
        }
        Some(match (&settings.driver.vulkan, self.family) {
            (Vulkan::Manifest { .. }, _) => format!("no Vulkan driver manifest at {}", icd.display()),
            (_, Family::Radv) => format!("no patched RADV at {}: pengvin setup builds it", icd.display()),
            _ => format!("no Vulkan driver manifest at {}", icd.display()),
        })
    }

    pub fn env(&self, settings: &Settings) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        let mut set = |key: &str, value: String| {
            env.insert(key.to_owned(), value);
        };
        if let Some(icd) = &self.icd {
            set("VK_DRIVER_FILES", icd.to_string_lossy().into_owned());
        }
        match self.family {
            Family::Radv => {
                set("MESA_SHADER_CACHE_DIR", settings.paths.mesa_cache().to_string_lossy().into_owned());
                set("MESA_SHADER_CACHE_MAX_SIZE", "32G".to_owned());
                set("RADV_EXPERIMENTAL", "transfer_queue".to_owned());
                set("radv_gfx12_hiz_wa", "partial".to_owned());
                set("RADV_PERFTEST", "localbos".to_owned());
            }
            Family::Nvidia => {
                let cache = settings.paths.nvidia_cache().to_string_lossy().into_owned();
                set("__GL_SHADER_DISK_CACHE", "1".to_owned());
                set("__GL_SHADER_DISK_CACHE_PATH", cache);
                set("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1".to_owned());
                set("__GL_SHADER_DISK_CACHE_MAX_SIZE", "10737418240".to_owned());
                set("__GL_SHADER_DISK_CACHE_SIZE", "12884901887".to_owned());
            }
        }
        env
    }

    pub fn cache(&self, settings: &Settings) -> PathBuf {
        match self.family {
            Family::Radv => settings.paths.mesa_cache(),
            Family::Nvidia => settings.paths.nvidia_cache(),
        }
    }

    pub fn identity(&self, gpus: &[Gpu], settings: &Settings) -> std::io::Result<String> {
        if self.family == Family::Nvidia
            && let Some(version) = nvidia_version()
        {
            let devices: Vec<String> = gpus
                .iter()
                .filter(|gpu| gpu.vendor == NVIDIA)
                .map(|gpu| format!("{}:{}", gpu.device, gpu.revision))
                .collect();
            return Ok(format!("nvidia {version} {}", devices.join(",")));
        }
        if let Some(active) = active_radv(settings, self)
            && let Some(build_id) = active.build_id
        {
            return Ok(format!("library {build_id}"));
        }
        self.icd_identity()
    }

    pub(crate) fn icd_identity(&self) -> std::io::Result<String> {
        let Some(library) = self.icd.as_deref().and_then(library_of) else {
            let manifest = self.icd.as_deref().unwrap_or(Path::new("system"));
            return Ok(format!("{} {}", pengvin_core::config::name(&self.family), manifest.display()));
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(std::fs::File::open(&library)?)?;
        Ok(format!("library {}", hasher.finalize().to_hex()))
    }
}

fn library_of(manifest: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(manifest).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let library = Path::new(json.get("ICD")?.get("library_path")?.as_str()?);
    if library.is_absolute() {
        Some(library.to_path_buf())
    } else if library.components().count() > 1 {
        Some(manifest.parent()?.join(library))
    } else {
        None
    }
}

pub fn cpu_page_tables() -> Option<i32> {
    let mode: i32 = std::fs::read_to_string(VM_UPDATE_MODE).ok()?.trim().parse().ok()?;
    (mode > 0 && mode & 1 == 1).then_some(mode)
}

pub fn mangohud_layer() -> bool {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| pengvin_core::paths::home().join(".local/share"));
    let extra = std::env::var_os("VK_ADD_IMPLICIT_LAYER_PATH").unwrap_or_default();
    std::env::split_paths(&extra)
        .chain([
            data_home.join("vulkan/implicit_layer.d"),
            PathBuf::from("/etc/vulkan/implicit_layer.d"),
            PathBuf::from("/usr/share/vulkan/implicit_layer.d"),
        ])
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten())
        .any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.contains("mangohud") && name.ends_with(".json")
        })
}
