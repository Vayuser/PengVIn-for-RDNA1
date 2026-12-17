use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pengvin_core::logging::{self, Level, Line};

pub const SHOWN: usize = 300;
const KEPT: usize = 4000;
const TAIL: u64 = 1 << 20;

pub const LEVELS: [(&str, Option<Level>); 5] = [
    ("All", None),
    ("Error", Some(Level::Error)),
    ("Warning", Some(Level::Warn)),
    ("Info", Some(Level::Info)),
    ("Debug", Some(Level::Debug)),
];

pub struct File {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub size: u64,
}

pub fn list(folder: &Path) -> Vec<File> {
    let mut files: Vec<File> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "log" || kind == "json"))
        .filter_map(|entry| {
            let data = std::fs::metadata(entry.path()).ok()?;
            (data.is_file() && !entry.file_type().ok()?.is_symlink()).then_some(File {
                path: entry.path(),
                modified: data.modified().ok()?,
                size: data.len(),
            })
        })
        .collect();
    files.sort_by_key(|file| std::cmp::Reverse(file.modified));
    files
}

pub fn tail(path: &Path) -> Vec<Line> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let length = file.metadata().map(|data| data.len()).unwrap_or(0);
    let from = length.saturating_sub(TAIL);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(from)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let cut = usize::from(from > 0);
    text.lines().skip(cut).map(logging::line).collect()
}

#[derive(Default)]
pub struct Output {
    lines: VecDeque<Line>,
    partial: Vec<u8>,
}

impl Output {
    pub fn clear(&mut self) {
        self.lines.clear();
        self.partial.clear();
    }

    pub fn line(&mut self, text: &str) {
        for line in text.lines() {
            if self.lines.len() == KEPT {
                self.lines.pop_front();
            }
            self.lines.push_back(logging::line(line));
        }
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        while let Some(end) = self.partial.iter().position(|byte| *byte == b'\n' || *byte == b'\r') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line[..end]);
            if !text.is_empty() {
                self.line(&text);
            }
        }
    }

    pub fn lines(&self) -> impl DoubleEndedIterator<Item = &Line> {
        self.lines.iter()
    }
}

pub fn shown<'a>(lines: impl DoubleEndedIterator<Item = &'a Line>, query: &str, level: Option<Level>) -> Vec<String> {
    let query = query.to_lowercase();
    let mut kept: Vec<String> = lines
        .rev()
        .filter(|line| level.is_none() || line.level == level)
        .filter(|line| query.is_empty() || line.text.to_lowercase().contains(&query))
        .take(SHOWN)
        .map(|line| line.text.clone())
        .collect();
    kept.reverse();
    kept
}
