use std::path::{Path, PathBuf};

use crate::format::Rows;
use crate::schema;

struct Source {
    path: PathBuf,
    read: fn(&str) -> Option<u64>,
    last: Option<u64>,
}

pub struct System {
    sources: Vec<Source>,
    pub keys: Rows,
    pub rows: Rows,
    pub first: u64,
    pub last: u64,
}

fn number(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

fn field(text: &str, line: &str, key: &str) -> Option<u64> {
    text.lines()
        .find(|found| found.starts_with(line))?
        .split_ascii_whitespace()
        .find_map(|word| word.strip_prefix(key)?.parse().ok())
}

fn pressure(text: &str) -> Option<u64> {
    field(text, "some", "total=")
}

fn memory_usage(text: &str) -> Option<u64> {
    number(text).map(|bytes| bytes >> 20)
}

fn io_read(text: &str) -> Option<u64> {
    Some(text.lines().filter_map(|line| field(line, "", "rbytes=")).sum())
}

fn io_written(text: &str) -> Option<u64> {
    Some(text.lines().filter_map(|line| field(line, "", "wbytes=")).sum())
}

fn cpu_usage(text: &str) -> Option<u64> {
    text.lines().find_map(|line| line.strip_prefix("usage_usec ")?.trim().parse().ok())
}

impl System {
    pub fn new(pid: i32, gpus: &[PathBuf]) -> Self {
        let mut system = Self {
            sources: Vec::new(),
            keys: Rows::new(&schema::SYSTEM_KEYS),
            rows: Rows::new(&schema::SYSTEM),
            first: u64::MAX,
            last: 0,
        };
        let mut cpu = 0;
        loop {
            let path = PathBuf::from(format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_cur_freq"));
            if !path.exists() {
                break;
            }
            system.add(&format!("cpu {cpu} frequency"), "kHz", path, number);
            cpu += 1;
        }
        for hwmon in std::fs::read_dir("/sys/class/hwmon").into_iter().flatten().flatten() {
            let dir = hwmon.path();
            let chip = std::fs::read_to_string(dir.join("name")).unwrap_or_default().trim().to_owned();
            if !["k10temp", "coretemp", "zenpower", "amdgpu", "nvidia"].contains(&chip.as_str()) {
                continue;
            }
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let file = entry.file_name().to_string_lossy().into_owned();
                let Some(sensor) = file.strip_suffix("_input") else {
                    continue;
                };
                let label = std::fs::read_to_string(dir.join(format!("{sensor}_label")))
                    .map_or_else(|_| sensor.to_owned(), |label| label.trim().to_owned());
                let unit = match sensor {
                    s if s.starts_with("temp") => "m°C",
                    s if s.starts_with("fan") => "rpm",
                    s if s.starts_with("freq") => "Hz",
                    s if s.starts_with("power") => "µW",
                    _ => continue,
                };
                system.add(&format!("{chip} {label}"), unit, entry.path(), number);
            }
            if chip == "amdgpu" {
                system.add("amdgpu power", "µW", dir.join("power1_average"), number);
            }
        }
        for (index, gpu) in gpus.iter().enumerate() {
            let named = |what: &str| if gpus.len() > 1 { format!("gpu {index} {what}") } else { format!("gpu {what}") };
            system.add(&named("busy"), "%", gpu.join("gpu_busy_percent"), number);
            system.add(&named("memory busy"), "%", gpu.join("mem_busy_percent"), number);
            system.add(&named("vram used"), "bytes", gpu.join("mem_info_vram_used"), number);
            system.add(&named("vram total"), "bytes", gpu.join("mem_info_vram_total"), number);
        }
        system.add("memory pressure", "µs stalled", PathBuf::from("/proc/pressure/memory"), pressure);
        system.add("io pressure", "µs stalled", PathBuf::from("/proc/pressure/io"), pressure);
        system.add("cpu pressure", "µs stalled", PathBuf::from("/proc/pressure/cpu"), pressure);
        let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
            .ok()
            .and_then(|text| text.lines().find_map(|line| line.strip_prefix("0::").map(str::to_owned)))
            .map(|path| Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/')));
        if let Some(scope) = cgroup.filter(|scope| scope.join("memory.current").exists()) {
            system.add("title memory", "MiB", scope.join("memory.current"), memory_usage);
            system.add("title memory pressure", "µs stalled", scope.join("memory.pressure"), pressure);
            system.add("title io pressure", "µs stalled", scope.join("io.pressure"), pressure);
            system.add("title io read", "bytes", scope.join("io.stat"), io_read);
            system.add("title io written", "bytes", scope.join("io.stat"), io_written);
            system.add("title cpu", "µs", scope.join("cpu.stat"), cpu_usage);
        }
        system
    }

    fn add(&mut self, name: &str, unit: &str, path: PathBuf, read: fn(&str) -> Option<u64>) {
        if std::fs::read_to_string(&path).ok().and_then(|text| read(&text)).is_none() {
            return;
        }
        self.keys.row(&[self.sources.len() as u64], &[name, unit]);
        self.sources.push(Source { path, read, last: None });
    }

    pub fn sample(&mut self, at: u64) {
        for (key, source) in self.sources.iter_mut().enumerate() {
            let value = std::fs::read_to_string(&source.path).ok().and_then(|text| (source.read)(&text));
            if value.is_some() && value != source.last {
                source.last = value;
                self.rows.row(&[at, key as u64, value.unwrap_or(0)], &[]);
                self.first = self.first.min(at);
                self.last = self.last.max(at);
            }
        }
    }
}
