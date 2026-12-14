use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Names(BTreeMap<u32, String>);

pub fn file(dir: &Path, build: &str) -> PathBuf {
    dir.join("names").join(format!("{}.txt", &build[..build.len().min(16)]))
}

impl Names {
    pub fn load(file: &Path, seeds: &[(u32, String)]) -> Self {
        let mut names: BTreeMap<u32, String> = seeds.iter().cloned().collect();
        for line in std::fs::read_to_string(file).unwrap_or_default().lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            let Some((address, name)) = line.split_once(char::is_whitespace) else {
                continue;
            };
            let digits = address.trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(address) = u32::from_str_radix(digits, 16) {
                names.insert(address, name.trim().to_owned());
            }
        }
        Self(names)
    }

    pub fn get(&self, start: u32) -> Option<&str> {
        self.0.get(&start).map(String::as_str)
    }
}
