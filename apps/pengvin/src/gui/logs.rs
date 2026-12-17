use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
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

/// Which file the Logs page shows for a run's own log: that file while the folder holds it, else what it showed.
pub fn run_log<'a>(shown: Option<&'a Path>, log: &'a Path, files: &[File]) -> Option<&'a Path> {
    if files.iter().any(|file| file.path == log) { Some(log) } else { shown }
}

pub fn search(path: &Path, query: &str, level: Option<Level>, cancelled: &std::sync::atomic::AtomicBool) -> std::io::Result<(Vec<String>, usize)> {
    let mut file = std::fs::File::open(path)?;
    let query = query.to_lowercase();
    let length = file.metadata()?.len();
    let start = if query.is_empty() && level.is_none() { length.saturating_sub(TAIL) } else { 0 };
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file.take(length - start));
    let mut lines = VecDeque::new();
    let mut matches = 0;
    let mut bytes = Vec::new();
    if start != 0 { reader.skip_until(b'\n')?; }
    while !cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        bytes.clear();
        let n = reader.by_ref().take(TAIL + 1).read_until(b'\n', &mut bytes)?;
        if n == 0 { break; }
        if n as u64 > TAIL {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "log line exceeds 1 MiB"));
        }
        let text = String::from_utf8_lossy(&bytes);
        if !query.is_empty() && !text.to_lowercase().contains(&query) { continue; }
        let line = logging::line(text.trim_end_matches(['\r', '\n']));
        if level.is_some() && line.level != level { continue; }
        matches += 1;
        if lines.len() == SHOWN { lines.pop_front(); }
        let mut text = line.text;
        if text.len() > 16384 {
            text.truncate(text.floor_char_boundary(16384));
            text.push('…');
            text.shrink_to_fit();
        }
        lines.push_back(text);
    }
    Ok((lines.into(), matches))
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
        self.filtered(bytes, |_| true);
    }

    pub fn filtered(&mut self, bytes: &[u8], mut keep: impl FnMut(&str) -> bool) {
        self.partial.extend_from_slice(bytes);
        while let Some(end) = self.partial.iter().position(|byte| *byte == b'\n' || *byte == b'\r') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line[..end]);
            if !text.is_empty() && keep(&text) {
                self.line(&text);
            }
        }
    }

    pub fn lines(&self) -> impl DoubleEndedIterator<Item = &Line> {
        self.lines.iter()
    }
}

/// The last lines that match, oldest first, one per text line: the pane shows this text, and Copy copies it.
pub fn shown<'a>(lines: impl DoubleEndedIterator<Item = &'a Line>, query: &str, level: Option<Level>) -> String {
    let query = query.to_lowercase();
    let mut kept: Vec<&str> = lines
        .rev()
        .filter(|line| level.is_none() || line.level == level)
        .filter(|line| query.is_empty() || line.text.to_lowercase().contains(&query))
        .take(SHOWN)
        .map(|line| line.text.as_str())
        .collect();
    kept.reverse();
    kept.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_run_log_selects_that_file_or_falls_back() {
        let folder = tempfile::tempdir().unwrap();
        let run = folder.path().join("20261210-190912.log");
        let other = folder.path().join("rest.log");
        std::fs::write(&run, "INFO run\n").unwrap();
        std::fs::write(&other, "INFO rest\n").unwrap();
        let files = list(folder.path());

        assert_eq!(run_log(Some(&other), &run, &files), Some(run.as_path()), "the run's file");
        let pruned = folder.path().join("20261101-120000.log");
        assert_eq!(run_log(Some(&other), &pruned, &files), Some(other.as_path()), "pruned: unchanged");
        assert_eq!(run_log(None, &pruned, &files), None, "pruned, nothing shown: unchanged");
    }

    #[test]
    fn shown_text_is_the_matching_lines_one_per_line_in_order() {
        let mut output = Output::default();
        output.bytes(b"2026-12-10T19:09:12.000000Z ERROR boom\n\x1b[31mplain red\x1b[0m\n2026-12-10T19:09:13.000000Z INFO Boot done\n");

        let cases = [
            (
                "every line, oldest first, colour codes gone, no trailing newline",
                "",
                None,
                "2026-12-10T19:09:12.000000Z ERROR boom\nplain red\n2026-12-10T19:09:13.000000Z INFO Boot done",
            ),
            ("level", "", Some(Level::Error), "2026-12-10T19:09:12.000000Z ERROR boom"),
            ("search ignores case", "BOOT", None, "2026-12-10T19:09:13.000000Z INFO Boot done"),
            ("nothing matches", "absent", None, ""),
        ];
        for (name, query, level, want) in cases {
            assert_eq!(shown(output.lines(), query, level), want, "case {name}");
        }
    }

    #[test]
    fn shown_text_keeps_the_newest_lines() {
        let mut output = Output::default();
        for n in 0..SHOWN + 5 {
            output.line(&format!("line {n}"));
        }

        let text = shown(output.lines(), "", None);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), SHOWN);
        assert_eq!(lines.first(), Some(&"line 5"));
        assert_eq!(lines.last(), Some(&format!("line {}", SHOWN + 4).as_str()));
    }
}
