use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub compiled: u64,
    pub cached: u64,
    pub failed: u64,
    pub seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "message", rename_all = "snake_case")]
pub enum Message {
    Started,
    Progress(Progress),
    Checkpoint,
    Finished,
    Failed { why: String },
    DeviceLost { why: String },
    RouteDone,
    RouteLost { why: String },
}

pub struct Channel(Mutex<File>);

impl Channel {
    pub fn adopt(fd: RawFd) -> Self {
        Self(Mutex::new(File::from(unsafe { OwnedFd::from_raw_fd(fd) })))
    }

    pub fn send(&self, message: &Message) {
        let mut line = serde_json::to_string(message).unwrap_or_default();
        line.push('\n');
        let mut file = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn listen(from: impl Read, mut heard: impl FnMut(Message)) {
    for line in BufReader::new(from).lines().map_while(Result::ok) {
        if let Ok(message) = serde_json::from_str(&line) {
            heard(message);
        }
    }
}

pub fn handoff<T: DeserializeOwned>(fd: RawFd) -> Result<T, String> {
    let mut text = String::new();
    let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.rewind()
        .and_then(|()| file.read_to_string(&mut text))
        .map_err(|error| format!("reading what the run handed over: {error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("what the run handed over: {error}"))
}
