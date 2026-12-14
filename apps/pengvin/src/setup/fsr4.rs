use std::path::PathBuf;
use std::process::Command;

use pengvin_hle::modules::fidelityfx::{DLL, FRAMEGEN_DLL};

use super::tool;
use crate::run::Reporter;
use crate::run::failure::{At, Failure};
use crate::settings::Settings;

const SDK: &str = "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX";
const CURL: [tool::Need; 1] = [tool::tool("curl", "curl", "curl", "curl")];

struct Piece {
    name: &'static str,
    folder: &'static str,
    sha256: &'static str,
}

const PIECES: [Piece; 3] = [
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

pub struct Fsr4 {
    dir: PathBuf,
}

impl Fsr4 {
    pub fn of(settings: &Settings) -> Self {
        Self { dir: settings.paths.fsr4() }
    }

    fn lacking(&self) -> Vec<&'static Piece> {
        PIECES
            .iter()
            .filter(|piece| tool::sha256_of(&self.dir.join(piece.name)).ok().as_deref() != Some(piece.sha256))
            .collect()
    }

    pub fn installed(&self) -> bool {
        self.lacking().is_empty()
    }

    pub fn place(&self) -> &std::path::Path {
        &self.dir
    }

    pub fn plan(&self) -> String {
        let lacking = self.lacking();
        if lacking.is_empty() {
            return format!("current in {}", self.dir.display());
        }
        let names: Vec<&str> = lacking.iter().map(|piece| piece.name).collect();
        let text = format!("would fetch {} into {}", names.join(", "), self.dir.display());
        match tool::missing(&CURL) {
            Some(missing) => format!("{text}\n{missing}"),
            None => text,
        }
    }

    pub fn run(&self, reporter: &Reporter) -> Result<(), Failure> {
        let lacking = self.lacking();
        if lacking.is_empty() {
            reporter.note(&format!("fsr4: current in {}", self.dir.display()));
            return Ok(());
        }
        tool::require("fsr4", &CURL)?;
        std::fs::create_dir_all(&self.dir).at(self.dir.display())?;
        for piece in lacking {
            let url = format!("{SDK}/{}/{}", piece.folder, piece.name);
            let to = self.dir.join(piece.name);
            let part = self.dir.join(format!("{}.part", piece.name));
            reporter.note(&format!("fsr4: fetching {}", piece.name));
            let mut curl = Command::new("curl");
            curl.args(["-fL", "--retry", "3", if reporter.terminal() { "-#" } else { "-sS" }, "-o"])
                .arg(&part)
                .arg(&url);
            tool::shows(curl, reporter).map_err(|why| Failure::Fetch(format!("fsr4: could not fetch {url}: {why}")))?;
            if tool::sha256_of(&part).at(part.display())? != piece.sha256 {
                let _ = std::fs::remove_file(&part);
                return Err(Failure::Fetch(format!("fsr4: {url} is not the file this build pins")));
            }
            std::fs::rename(&part, &to).at(to.display())?;
        }
        reporter.note(&format!("fsr4: installed in {}", self.dir.display()));
        Ok(())
    }
}
