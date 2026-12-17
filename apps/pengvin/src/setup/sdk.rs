use std::path::{Path, PathBuf};
use std::process::Command;

use pengvin_gpu::vk::dlssg::xefg;
use pengvin_hle::modules::fidelityfx::{DLL, FRAMEGEN_DLL};

use super::tool;
use crate::run::Reporter;
use crate::run::failure::{At, Failure};
use crate::settings::Settings;

const FSR: &str = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX";
const CURL: [tool::Need; 1] = [tool::tool("curl", "curl", "curl", "curl")];

#[derive(Clone, Copy)]
struct Piece {
    name: &'static str,
    folder: &'static str,
    sha256: &'static str,
}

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
        sha256: "32357259b965d6a8001e9e508ba60eda6034027c5923a7d226ffbaff813c2bfb",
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
    tool::shows(&mut curl, reporter).map_err(Failure::Fetch)?;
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
}

impl Sdk {
    pub fn fsr4(settings: &Settings) -> Self {
        Self {
            dir: settings.paths.fsr4(),
            name: "AMD FSR",
            url: FSR,
            pieces: &AMD,
        }
    }

    pub fn xess(settings: &Settings) -> Self {
        Self {
            dir: settings.paths.xess(),
            name: "Intel XeSS",
            url: XESS,
            pieces: &INTEL,
        }
    }

    pub fn xefg(settings: &Settings) -> Self {
        Self {
            dir: settings.paths.xefg(),
            name: "Intel XeFG",
            url: XESS,
            pieces: &XEFG,
        }
    }

    fn lacking(&self) -> impl Iterator<Item = &'static Piece> + '_ {
        self.pieces
            .iter()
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
            if p.folder == NOTICES {
                fetch(
                    &format!("{NOTICES}/{}", p.name),
                    p.sha256,
                    &staging.path().join(p.name),
                    reporter,
                )?;
                continue;
            }
            let relative = if p.folder.is_empty() {
                p.name.to_owned()
            } else {
                format!("{}/{}", p.folder, p.name)
            };
            let url = format!("{}/{relative}", self.url);
            reporter.note(&format!("{}: downloading {}", self.name, p.name));
            fetch(&url, p.sha256, &staging.path().join(p.name), reporter)?;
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
