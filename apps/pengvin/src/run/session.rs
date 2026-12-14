use std::path::PathBuf;

use super::child;
use super::clock;
use super::failure::{At, Failure};
use super::lock::{self, Holder, Lock};
use super::plan::Plan;
use super::rest;
use crate::settings::{self, Flag, Resolved};

pub struct Asked {
    pub file: Option<PathBuf>,
    pub profile: Option<String>,
    pub flags: Vec<Flag>,
}

impl Asked {
    pub fn resolve(&self) -> Result<Resolved, Failure> {
        settings::resolve(self.file.as_deref(), self.profile.as_deref(), &self.flags)
    }
}

pub struct Session {
    pub resolved: Resolved,
    pub plan: Plan,
    _lock: Lock,
    _watch: child::Watch,
}

impl Session {
    pub fn open(asked: &Asked, command: &str) -> Result<Self, Vec<Failure>> {
        let resolved = asked.resolve().map_err(|failure| vec![failure])?;
        let plan = Plan::new(resolved.settings.clone(), &resolved.file)?;
        let holder = Holder {
            pid: std::process::id(),
            command: command.to_owned(),
            profile: resolved.profile.clone(),
            started: clock::iso(clock::now()),
        };
        let lock = lock::acquire(&pengvin_core::paths::state_home().join("run.lock"), &holder, "run").map_err(|failure| vec![failure])?;
        rest::stop();
        let paths = &plan.settings.paths;
        for dir in [paths.saves.to_path_buf(), paths.cache.to_path_buf(), paths.logs.to_path_buf(), plan.driver.cache(&plan.settings)] {
            std::fs::create_dir_all(&dir).at(dir.display()).map_err(|failure| vec![failure])?;
        }
        Ok(Self {
            resolved,
            plan,
            _lock: lock,
            _watch: child::watch(),
        })
    }
}
