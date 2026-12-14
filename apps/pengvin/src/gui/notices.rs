use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::run::failure::{At, Failure};

#[derive(Serialize, Deserialize)]
struct Preferences {
    #[serde(default = "yes")]
    notify_updates: bool,
}

fn yes() -> bool {
    true
}

fn file() -> PathBuf {
    pengvin_core::paths::config_home().join("gui.json")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    Idle,
    Checking,
    Available(String),
    Failed(String),
}

pub struct Notices {
    pub enabled: bool,
    pub check: Check,
}

impl Notices {
    pub fn load() -> Result<Self, Failure> {
        let file = file();
        let enabled = match std::fs::read_to_string(&file) {
            Ok(text) => {
                serde_json::from_str::<Preferences>(&text)
                    .map_err(|error| Failure::Config(format!("{}: {error}", file.display())))?
                    .notify_updates
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(error).at(file.display()),
        };
        Ok(Self { enabled, check: Check::Idle })
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), Failure> {
        let file = file();
        let folder = pengvin_core::paths::config_home();
        std::fs::create_dir_all(&folder).at(folder.display())?;
        let mut temporary = tempfile::NamedTempFile::new_in(&folder).at(folder.display())?;
        let text = serde_json::to_string_pretty(&Preferences { notify_updates: enabled }).unwrap_or_default();
        writeln!(temporary, "{text}").at(file.display())?;
        temporary.persist(&file).map_err(|error| error.error).at(file.display())?;
        self.enabled = enabled;
        self.check = Check::Idle;
        Ok(())
    }

    pub fn offer(&self) -> &str {
        match &self.check {
            Check::Available(commit) => commit,
            _ => "",
        }
    }

    pub fn status(&self) -> String {
        match &self.check {
            Check::Checking => "Checking for updates…".to_owned(),
            Check::Failed(why) => format!("Could not check for updates. {why}"),
            Check::Idle | Check::Available(_) => String::new(),
        }
    }
}
