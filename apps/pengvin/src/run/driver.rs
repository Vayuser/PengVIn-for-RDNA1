use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pengvin_core::config::Source;
use pengvin_gpu::vk::host::{MenuFacts, Rdna};

use crate::settings::{Family, Resolved, Settings, Vulkan};

pub const AMD: u32 = 0x1002;
const NVIDIA: u32 = 0x10de;
const NVIDIA_VERSION: &str = "/proc/driver/nvidia/version";
const NVIDIA_ICD: &str = "/usr/share/vulkan/icd.d/nvidia_icd.json";

#[derive(Debug, Clone)]
pub struct Gpu {
    pub sysfs: PathBuf,
    pub vendor: u32,
    pub device: String,
    pub revision: String,
    pub boot: bool,
    pub memory: u64,
}

fn read(path: PathBuf) -> Option<String> {
    Some(std::fs::read_to_string(path).ok()?.trim().to_owned())
}

fn hex(text: &str) -> Option<u64> {
    u64::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
}

fn memory(dir: &Path) -> u64 {
    let reported = read(dir.join("mem_info_vram_total"))
        .and_then(|text| text.parse().ok())
        .unwrap_or(0);
    let largest_bar = read(dir.join("resource"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().map(hex);
            let (start, end, flags) = (words.next()??, words.next()??, words.next()??);
            (flags & 0x200 != 0 && end >= start).then(|| end - start + 1)
        })
        .max()
        .unwrap_or(0);
    reported.max(largest_bar)
}

pub fn gpus() -> Vec<Gpu> {
    let Ok(devices) = std::fs::read_dir("/sys/bus/pci/devices") else {
        return Vec::new();
    };
    let mut found: Vec<Gpu> = devices
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            if !read(dir.join("class"))?.starts_with("0x03") {
                return None;
            }
            Some(Gpu {
                vendor: u32::try_from(hex(&read(dir.join("vendor"))?)?).ok()?,
                device: read(dir.join("device")).unwrap_or_default(),
                revision: read(dir.join("revision")).unwrap_or_default(),
                boot: read(dir.join("boot_vga")).is_some_and(|flag| flag == "1"),
                memory: memory(&dir),
                sysfs: dir,
            })
        })
        .collect();
    found.sort_by(|a, b| a.sysfs.cmp(&b.sysfs));
    found
}

impl Gpu {
    pub fn device_id(&self) -> Option<u32> {
        hex(&self.device).and_then(|id| u32::try_from(id).ok())
    }

    fn rdna4(&self) -> bool {
        self.device_id().is_some_and(|id| MenuFacts::resolve(self.vendor, id, "").rdna == Rdna::Rdna4)
    }
}

/// Whether `dev.shadow_batch` starts on: an AMD card is RDNA 4. Other AMD cards beside it, such as a Ryzen
/// processor's integrated graphics, don't turn it off: the GPU side batches only once the Vulkan device it runs on
/// is GFX12 on RADV with indirect mesh draws, so a run that lands on another card never batches.
fn batches_shadows(gpus: &[Gpu]) -> bool {
    gpus.iter().any(|gpu| gpu.vendor == AMD && gpu.rdna4())
}

fn nvidia_version() -> Option<String> {
    let text = std::fs::read_to_string(NVIDIA_VERSION).ok()?;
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
    pub fn for_run(resolved: &mut Resolved, gpus: &[Gpu]) -> Self {
        let driver = Self::choose(&resolved.settings, gpus);
        if matches!(resolved.origins.of("dev.shadow_batch"), Source::Default) {
            let overridden = resolved.settings.driver.env.keys().any(|key| {
                matches!(key.as_str(), "VK_DRIVER_FILES" | "VK_ICD_FILENAMES" | "VK_ADD_DRIVER_FILES")
            });
            resolved.settings.dev.shadow_batch = driver.family == Family::Radv && !overridden && batches_shadows(gpus);
        }
        driver
    }

    pub fn choose(settings: &Settings, gpus: &[Gpu]) -> Self {
        let named = |family, icd, reason: &str| Self {
            family,
            icd,
            reason: reason.to_owned(),
        };
        let patched = Some(settings.paths.radv_icd());
        match &settings.driver.vulkan {
            Vulkan::Radv => named(Family::Radv, patched, "driver.vulkan"),
            Vulkan::Host => host(gpus, "driver.vulkan"),
            Vulkan::Manifest { icd, family } => named(*family, Some(icd.to_path_buf()), "driver.vulkan"),
            Vulkan::Auto => {
                let has = |vendor| gpus.iter().any(|gpu| gpu.vendor == vendor);
                let boot = gpus.iter().find(|gpu| gpu.boot).map(|gpu| gpu.vendor);
                let largest = gpus
                    .iter()
                    .filter(|gpu| gpu.memory > 0)
                    .max_by_key(|gpu| gpu.memory)
                    .map(|gpu| gpu.vendor);
                match (boot, largest) {
                    (Some(NVIDIA), _) => host(gpus, "primary NVIDIA GPU"),
                    (Some(AMD), _) => named(Family::Radv, patched, "primary AMD GPU"),
                    (_, Some(NVIDIA)) => host(gpus, "largest GPU is NVIDIA"),
                    (_, Some(AMD)) => named(Family::Radv, patched, "largest GPU is AMD"),
                    _ if has(NVIDIA) || nvidia_version().is_some() => host(gpus, "NVIDIA GPU detected"),
                    _ if has(AMD) => named(Family::Radv, patched, "AMD GPU detected"),
                    _ if settings.paths.radv_icd().is_file() => named(Family::Radv, patched, "patched RADV installed"),
                    _ => host(gpus, "no AMD or NVIDIA GPU detected"),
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
            (_, Family::Radv) => format!(
                "no patched RADV at {}: pengvin setup builds it, or set driver.vulkan = \"host\" to run on the system's driver",
                icd.display()
            ),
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
            Family::Radv | Family::Mesa => {
                set("MESA_SHADER_CACHE_DIR", settings.paths.mesa_cache().to_string_lossy().into_owned());
                set("MESA_SHADER_CACHE_MAX_SIZE", "32G".to_owned());
                set("RADV_EXPERIMENTAL", "transfer_queue".to_owned());
                set("radv_gfx12_hiz_wa", "partial".to_owned());
                if self.family == Family::Radv {
                    set("RADV_PERFTEST", "localbos".to_owned());
                }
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
            Family::Radv | Family::Mesa => settings.paths.mesa_cache(),
            Family::Nvidia => settings.paths.nvidia_cache(),
        }
    }

    pub fn identity(&self, gpus: &[Gpu]) -> std::io::Result<String> {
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
        let Some(library) = self.icd.as_deref().and_then(library_of) else {
            let manifest = self.icd.as_deref().unwrap_or(Path::new("system"));
            return Ok(format!("{} {}", pengvin_core::config::name(&self.family), manifest.display()));
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(std::fs::File::open(&library)?)?;
        Ok(format!("library {}", hasher.finalize().to_hex()))
    }
}

fn host(gpus: &[Gpu], reason: &str) -> Driver {
    let nvidia = gpus.iter().any(|gpu| gpu.vendor == NVIDIA) || nvidia_version().is_some();
    let (family, icd) = if nvidia {
        (Family::Nvidia, Some(PathBuf::from(NVIDIA_ICD)).filter(|icd| icd.is_file()))
    } else {
        (Family::Mesa, None)
    };
    Driver {
        family,
        icd,
        reason: reason.to_owned(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn card(vendor: u32, device: &str) -> Gpu {
        Gpu {
            sysfs: PathBuf::new(),
            vendor,
            device: device.to_owned(),
            revision: String::new(),
            boot: false,
            memory: 0,
        }
    }

    #[test]
    fn shadow_batching_starts_on_with_an_rdna4_card_whatever_sits_beside_it() {
        let rx_9070_xt = || card(AMD, "0x7550");
        let radeon_610m = || card(AMD, "0x13c0");
        let rx_7900_xtx = || card(AMD, "0x744c");
        let cases = [
            ("RDNA 4 alone", vec![rx_9070_xt()], true),
            ("RDNA 4 beside a Ryzen's integrated graphics", vec![radeon_610m(), rx_9070_xt()], true),
            ("integrated graphics alone", vec![radeon_610m()], false),
            ("RDNA 3 alone", vec![rx_7900_xtx()], false),
            ("no GPU found", vec![], false),
        ];
        for (case, gpus, want) in cases {
            assert_eq!(batches_shadows(&gpus), want, "{case}");
        }
    }
}
