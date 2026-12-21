use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use pengvin_gpu::vk::dlssg::xefg;
use pengvin_hle::modules::fidelityfx::{DLL, FRAMEGEN_DLL};

use super::tool;
use crate::run::Reporter;
use crate::run::failure::{At, Failure};
use crate::settings::Settings;

pub struct Download {
    pub name: String,
    pub url: String,
    pub sha256: &'static str,
}

static LOCAL: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub fn saved(settings: &Settings) -> PathBuf {
    settings.paths.deps.join("downloads")
}

pub(super) fn look_in(settings: &Settings) {
    let packaged = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share/pengvin/downloads")));
    *LOCAL.lock().unwrap_or_else(|e| e.into_inner()) =
        std::iter::once(saved(settings)).chain(packaged).collect();
}

fn local(digest: &str) -> Option<PathBuf> {
    let folders = LOCAL.lock().unwrap_or_else(|e| e.into_inner()).clone();
    folders.iter().find_map(|folder| find(folder, digest))
}

fn find(folder: &Path, digest: &str) -> Option<PathBuf> {
    let mut entries: Vec<_> = std::fs::read_dir(folder).ok()?.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    entries.into_iter().find_map(|entry| {
        let path = entry.path();
        if entry.file_type().ok()?.is_dir() {
            find(&path, digest)
        } else {
            verified(&path, digest).then_some(path)
        }
    })
}

pub(super) const FSR: &str = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX";
const CURL: [tool::Need; 1] = [tool::tool("curl", "curl", "curl", "curl")];

#[derive(Clone, Copy)]
struct Piece {
    name: &'static str,
    folder: &'static str,
    sha256: &'static str,
}

pub(super) const FSR_LICENSE: &str = "32357259b965d6a8001e9e508ba60eda6034027c5923a7d226ffbaff813c2bfb";

const AMD: [Piece; 3] = [
    Piece {
        name: DLL,
        folder: "signedbin",
        sha256: "4a7e895af6e0b615d40a84d59eb8c2b1054ad91cdd0c739567940270d51bdab7",
    },
    Piece {
        name: FRAMEGEN_DLL,
        folder: "signedbin",
        sha256: "d002dabff8c5e71eaa715fc99438cd4dc81230262a7897b16bc402efec3498b4",
    },
    Piece {
        name: "license.md",
        folder: "docs",
        sha256: FSR_LICENSE,
    },
];

const XESS: &str =
    "https://raw.githubusercontent.com/intel/xess/8fe81bdbbaf00b3c1b733fd0d830c333dc84e6f0";
const INTEL: [Piece; 3] = [
    Piece {
        name: "LICENSE.txt",
        folder: "",
        sha256: "784be42c39a4a4d03cf85d88e15e59d75828fca773ce45b8dbfffbd7eaf208df",
    },
    Piece {
        name: "third-party-programs.txt",
        folder: "",
        sha256: "e8d8899dbfc4de0e8ca25560be9358e03c1405d7c956d20a1838c3c709b9b51c",
    },
    Piece {
        name: pengvin_hle::modules::fidelityfx::xess::DLL,
        folder: "bin",
        sha256: "251659dd84a3e84de67c886a4186e01f3eca49b00641906fe38bb6b807e5d5b7",
    },
];

const PROGRAMS: &str =
    "https://github.com/dashdogy/MFG-Unlocker/releases/download/v1.7.3/MFGUnlocker-v1.7.3.zip";
const PROGRAMS_SHA: &str = "004a22747fd00aa0ea906b5d9a6f2f7ef35578631b7f3849da73cba811cd1222";
const NOTICES: &str = "https://raw.githubusercontent.com/dashdogy/MFG-Unlocker/v1.7.3";
const UNZIP: [tool::Need; 1] = [tool::tool("unzip", "unzip", "unzip", "unzip")];
const XEFG: [Piece; 6] = [
    INTEL[0],
    INTEL[1],
    Piece {
        name: xefg::DLL,
        folder: "bin",
        sha256: xefg::DLL_SHA,
    },
    Piece {
        name: "LICENSE",
        folder: NOTICES,
        sha256: "433da96087fd9b91afd44c6350ca92da53167c9636a0a71e428f71036d8c372f",
    },
    Piece {
        name: "NOTICE.md",
        folder: NOTICES,
        sha256: "5e62fd8b80e448996c61db08e8cfaa623b2152c39172056fede57556ecb6ec8f",
    },
    Piece {
        name: xefg::ARCHIVE,
        folder: "",
        sha256: xefg::ARCHIVE_SHA,
    },
];

fn vulkan_programs(folder: &Path, reporter: &Reporter) -> Result<(), Failure> {
    tool::require("XeFG", &UNZIP)?;
    let zip = folder.join("programs.zip");
    fetch(PROGRAMS, PROGRAMS_SHA, &zip, reporter)?;
    let out = Command::new("unzip")
        .arg("-p")
        .arg(&zip)
        .arg("MFGUnlocker.dll")
        .output()
        .at("unzip")?;
    let path = folder.join(xefg::ARCHIVE);
    if !out.status.success() {
        return Err(Failure::Fetch(
            "Could not extract the XeFG Vulkan shaders".into(),
        ));
    }
    let programs = xefg::extract(&out.stdout).map_err(Failure::Fetch)?;
    std::fs::write(&path, programs).at(path.display())?;
    if !verified(&path, xefg::ARCHIVE_SHA) {
        return Err(Failure::Fetch(
            "XeFG Vulkan shader checksum mismatch".into(),
        ));
    }
    Ok(())
}

pub fn verified(path: &Path, digest: &str) -> bool {
    use std::collections::HashMap;
    use std::os::unix::fs::MetadataExt;
    use std::sync::{LazyLock, Mutex};
    type Identity = (u64, u64, i64, i64, u64);
    static HASHES: LazyLock<Mutex<HashMap<PathBuf, (Identity, String)>>> =
        LazyLock::new(Default::default);
    let Ok(m) = path.metadata() else { return false };
    if !m.is_file() {
        return false;
    }
    let id = (m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len());
    let mut hashes = HASHES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((old, hash)) = hashes.get(path)
        && *old == id
    {
        return hash == digest;
    }
    let Ok(hash) = tool::sha256_of(path) else {
        return false;
    };
    let matches = hash == digest;
    hashes.insert(path.to_owned(), (id, hash));
    matches
}

pub fn fetch(url: &str, digest: &str, path: &Path, reporter: &Reporter) -> Result<(), Failure> {
    if let Some(found) = local(digest) {
        reporter.note(&format!("using {}", found.display()));
        std::fs::copy(&found, path).at(found.display())?;
        return Ok(());
    }
    tool::require("download", &CURL)?;
    let mut curl = Command::new("curl");
    curl.args([
        "-q",
        "-fL",
        "--proto",
        "=https",
        "--retry",
        "3",
        "--connect-timeout",
        "30",
        if reporter.terminal() { "-#" } else { "-sS" },
        "-o",
    ])
    .arg(path)
    .arg(url);
    tool::shows(&mut curl, reporter).map_err(|error| {
        let folder = LOCAL.lock().unwrap_or_else(|e| e.into_inner()).first().cloned();
        Failure::Fetch(match folder {
            Some(folder) => format!(
                "{error}\nTo set it up without internet, run pengvin setup --save on a connected computer and copy what it saves into {}.",
                folder.display()
            ),
            None => error,
        })
    })?;
    if tool::sha256_of(path).at(path.display())? != digest {
        return Err(Failure::Fetch(format!("SHA-256 mismatch for {url}")));
    }
    Ok(())
}

pub struct Sdk {
    dir: PathBuf,
    name: &'static str,
    url: &'static str,
    pieces: &'static [Piece],
    skip_upscaler: bool,
}

impl Sdk {
    pub fn fsr4(settings: &Settings) -> Self {
        Self {
            dir: settings.paths.fsr4(),
            name: "AMD FSR",
            url: FSR,
            pieces: &AMD,
            skip_upscaler: settings.paths.custom_fsr4_dll.is_some(),
        }
    }

    pub fn xess(settings: &Settings) -> Self {
        Self {
            dir: settings.paths.xess(),
            name: "Intel XeSS",
            url: XESS,
            pieces: &INTEL,
            skip_upscaler: false,
        }
    }

    pub fn xefg(settings: &Settings) -> Self {
        Self {
            dir: settings.paths.xefg(),
            name: "Intel XeFG",
            url: XESS,
            pieces: &XEFG,
            skip_upscaler: false,
        }
    }

    fn pieces(&self) -> impl Iterator<Item = &'static Piece> + '_ {
        self.pieces
            .iter()
            .filter(move |piece| !(self.skip_upscaler && piece.name == DLL))
    }

    fn source(&self, piece: &Piece) -> Download {
        if piece.name == xefg::ARCHIVE {
            return Download {
                name: PROGRAMS.rsplit('/').next().unwrap_or(PROGRAMS).to_owned(),
                url: PROGRAMS.to_owned(),
                sha256: PROGRAMS_SHA,
            };
        }
        let url = match piece.folder {
            NOTICES => format!("{NOTICES}/{}", piece.name),
            "" => format!("{}/{}", self.url, piece.name),
            folder => format!("{}/{folder}/{}", self.url, piece.name),
        };
        Download {
            name: piece.name.to_owned(),
            url,
            sha256: piece.sha256,
        }
    }

    pub fn downloads(&self) -> Vec<Download> {
        self.pieces().map(|piece| self.source(piece)).collect()
    }

    fn lacking(&self) -> impl Iterator<Item = &'static Piece> + '_ {
        self.pieces()
            .filter(|p| !verified(&self.dir.join(p.name), p.sha256))
    }

    pub fn installed(&self) -> bool {
        self.lacking().next().is_none()
    }

    pub fn plan(&self) -> String {
        let names: Vec<_> = self.lacking().map(|piece| piece.name).collect();
        if names.is_empty() {
            return format!("current in {}", self.dir.display());
        }
        let text = format!(
            "would fetch {} into {}",
            names.join(", "),
            self.dir.display()
        );
        match tool::missing(&CURL).or_else(|| {
            names
                .contains(&xefg::ARCHIVE)
                .then(|| tool::missing(&UNZIP))
                .flatten()
        }) {
            Some(missing) => format!("{text}\n{missing}"),
            None => text,
        }
    }

    pub fn run(&self, reporter: &Reporter) -> Result<(), Failure> {
        let missing: Vec<_> = self.lacking().collect();
        if missing.is_empty() {
            reporter.note(&format!("{}: current in {}", self.name, self.dir.display()));
            return Ok(());
        }
        std::fs::create_dir_all(&self.dir).at(self.dir.display())?;
        let staging = tempfile::tempdir_in(&self.dir).at(self.dir.display())?;
        reporter.installing(&format!("Downloading {}…", self.name));
        for p in &missing {
            if p.name == xefg::ARCHIVE {
                reporter.note("XeFG: downloading Vulkan shaders");
                vulkan_programs(staging.path(), reporter)?;
                continue;
            }
            if p.folder != NOTICES {
                reporter.note(&format!("{}: downloading {}", self.name, p.name));
            }
            let source = self.source(p);
            fetch(
                &source.url,
                source.sha256,
                &staging.path().join(p.name),
                reporter,
            )?;
        }
        if crate::run::child::stopped() {
            return Err(Failure::Tool("Installation cancelled".into()));
        }
        for p in missing {
            let to = self.dir.join(p.name);
            std::fs::rename(staging.path().join(p.name), &to).at(to.display())?;
        }
        reporter.note(&format!(
            "{}: installed in {}",
            self.name,
            self.dir.display()
        ));
        Ok(())
    }
}

pub fn apex_installed(settings: &Settings) -> bool {
    use pengvin_gpu::vk::dlssg::apex;
    let dir = settings.paths.apex_nr();
    apex::has_models(&dir) && verified(&dir.join(apex::DLL), apex::SHA)
}

const ADDON: &str =
    "https://github.com/apex-compute/ANR/releases/download/FG-V.B20/anr-fg-V.B20-addon.zip";
const ADDON_SHA: &str = "750885d982b0e58e815004da698999f3b85f20c84a28c33cc15ae54e555f70ae";

pub fn apex_download() -> Download {
    Download {
        name: ADDON.rsplit('/').next().unwrap_or(ADDON).to_owned(),
        url: ADDON.to_owned(),
        sha256: ADDON_SHA,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_core::paths::Place;
    use std::path::PathBuf;

    fn with_custom(custom: Option<PathBuf>) -> Settings {
        let mut settings = Settings::default();
        settings.paths.deps = Place::new("/deps");
        settings.paths.custom_fsr4_dll = custom.map(Place::new);
        settings
    }

    #[test]
    fn custom_fsr4_dll_excludes_only_the_upscaler_dll_from_setup() {
        let stock = Sdk::fsr4(&with_custom(None));
        let default_names: Vec<_> = stock.lacking().map(|piece| piece.name).collect();
        assert!(default_names.contains(&DLL), "stock upscaler is verified by default");
        assert!(default_names.contains(&FRAMEGEN_DLL));
        assert!(default_names.contains(&"license.md"));
        assert!(stock.downloads().iter().any(|piece| piece.name == DLL));

        let custom = Sdk::fsr4(&with_custom(Some(PathBuf::from("/custom/amd_fidelityfx_upscaler_vk.dll"))));
        let custom_names: Vec<_> = custom.lacking().map(|piece| piece.name).collect();
        assert!(!custom_names.contains(&DLL), "custom upscaler is not installed or overwritten");
        assert!(custom_names.contains(&FRAMEGEN_DLL), "stock frame generation stays verified");
        assert!(custom_names.contains(&"license.md"), "stock license stays verified");
        assert!(!custom.downloads().iter().any(|piece| piece.name == DLL));
    }
}

pub fn apex(settings: &Settings, reporter: &Reporter) -> Result<(), Failure> {
    use pengvin_gpu::vk::dlssg::apex;
    if apex_installed(settings) {
        return Ok(());
    }
    let to = settings.paths.apex_package();
    if to.exists() {
        return Err(Failure::Config(format!("Incomplete Apex NR installation. Move {} aside and run pengvin setup apex-nr again.", to.display())));
    }
    tool::require("Apex NR", &UNZIP)?;
    let parent = to.parent().unwrap();
    std::fs::create_dir_all(parent).at(parent.display())?;
    let staging = tempfile::tempdir_in(parent).at(parent.display())?;
    let zip = staging.path().join("addon.zip");
    let package = staging.path().join("package");
    reporter.installing("Downloading Apex NR FG Beta from Apex Compute…");
    fetch(ADDON, ADDON_SHA, &zip, reporter)?;
    tool::shows(Command::new("unzip").arg("-q").arg(&zip).arg("-d").arg(&package), reporter).map_err(Failure::Fetch)?;
    let dir = package.join(apex::PROVIDER);
    if !apex::has_models(&dir) || !verified(&dir.join(apex::DLL), apex::SHA) {
        return Err(Failure::Fetch("Apex NR provider verification failed".into()));
    }
    std::fs::rename(&package, &to).at(to.display())
}
