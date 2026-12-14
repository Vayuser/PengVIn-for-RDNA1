use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::failure::{At, Failure};

pub struct Lock {
    _file: File,
}

#[derive(Serialize, Deserialize)]
pub struct Holder {
    pub pid: u32,
    pub command: String,
    pub profile: Option<String>,
    pub started: String,
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.command)?;
        if let Some(profile) = &self.profile {
            write!(f, ", profile {profile}")?;
        }
        write!(f, ", pid {}, since {}", self.pid, self.started)
    }
}

pub fn acquire(path: &Path, holder: &Holder, one: &str) -> Result<Lock, Failure> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).at(parent.display())?;
    }
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .at(path.display())?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let mut text = String::new();
        let _ = file.read_to_string(&mut text);
        let held = serde_json::from_str::<Holder>(&text).map_or_else(|_| format!("another {one}"), |holder| holder.to_string());
        return Err(Failure::Locked(format!("one {one} at a time: held by {held}")));
    }
    let text = serde_json::to_string(holder).unwrap_or_default();
    file.set_len(0)
        .and_then(|()| file.rewind())
        .and_then(|()| writeln!(file, "{text}"))
        .at(path.display())?;
    Ok(Lock { _file: file })
}
