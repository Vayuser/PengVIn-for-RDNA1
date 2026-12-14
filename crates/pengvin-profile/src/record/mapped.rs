use pengvin_probe::facts::{Backing, Mapped as Fact};

use super::Shared;

const EVERY: u64 = 20_000_000_000;
const FIRST: u64 = 5_000_000_000;
pub const READ: u32 = 1;
pub const WRITE: u32 = 2;
pub const EXECUTE: u32 = 4;
pub const SHARED: u32 = 8;

pub struct Mapped {
    pid: i32,
    taken: u32,
    next: u64,
}

fn backing(path: &str, access: u32) -> Backing {
    if path.starts_with("/dev/dri/") {
        Backing::Card
    } else if path == "[heap]" {
        Backing::Heap
    } else if path.starts_with("[stack") {
        Backing::Stack
    } else if path.starts_with("/memfd:") || path.starts_with("/dev/shm/") || path.starts_with("/dmabuf") || path.starts_with("/SYSV") {
        Backing::Shared
    } else if path.starts_with('/') {
        if access & EXECUTE != 0 { Backing::Code } else { Backing::File }
    } else if !path.is_empty() {
        Backing::Other
    } else if access & (READ | WRITE | EXECUTE) == 0 {
        Backing::Reserved
    } else if access & EXECUTE != 0 {
        Backing::Code
    } else {
        Backing::Anonymous
    }
}

impl Mapped {
    pub fn new(pid: i32) -> Self {
        Self { pid, taken: 0, next: FIRST }
    }

    pub fn sample(&mut self, shared: &Shared, now: u64) {
        if now < self.next {
            return;
        }
        self.next = now + EVERY;
        let Ok(maps) = std::fs::read_to_string(format!("/proc/{}/maps", self.pid)) else {
            return;
        };
        let mut run: Option<(u64, u64, Backing, u32, u32)> = None;
        let put = |run: (u64, u64, Backing, u32, u32)| {
            let (address, end, backing, access, parts) = run;
            shared.fact(Fact::CODE, now, 0, &[u64::from(self.taken), address, end - address, backing as u64, u64::from(access), u64::from(parts)], None);
        };
        for line in maps.lines() {
            let mut fields = line.splitn(6, ' ');
            let (Some(range), Some(perms)) = (fields.next(), fields.next()) else {
                continue;
            };
            let path = fields.nth(3).unwrap_or_default().trim();
            let Some((start, end)) = range.split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end)) = (u64::from_str_radix(start, 16), u64::from_str_radix(end, 16)) else {
                continue;
            };
            let perms = perms.as_bytes();
            let bit = |at: usize, letter: u8, bit: u32| if perms.get(at) == Some(&letter) { bit } else { 0 };
            let access = bit(0, b'r', READ) | bit(1, b'w', WRITE) | bit(2, b'x', EXECUTE) | bit(3, b's', SHARED);
            let backing = backing(path, access);
            match &mut run {
                Some((_, last, was, had, parts)) if *last == start && *was == backing && *had == access => {
                    *last = end;
                    *parts += 1;
                }
                _ => {
                    if let Some(run) = run.take() {
                        put(run);
                    }
                    run = Some((start, end, backing, access, 1));
                }
            }
        }
        if let Some(run) = run {
            put(run);
        }
        self.taken += 1;
    }
}
