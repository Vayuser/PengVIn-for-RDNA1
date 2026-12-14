use std::collections::HashMap;
use std::fmt::Write;

use pengvin_probe::Wait;
use serde_json::{Value, json};

use super::holds::Role;
use super::text::{ms, percent};
use super::{FrameTime, Recording, What};

#[derive(Clone, Debug, Default)]
pub struct Lock {
    pub what: String,
    pub took: u64,
    pub count: u64,
    pub waiters: Vec<(Role, u64)>,
    pub holders: Vec<(String, u64)>,
}

#[derive(Default)]
pub struct View {
    pub frames: u64,
    pub locks: Vec<Lock>,
}

type Key = (u8, u32, u64);

#[derive(Default)]
struct Found {
    took: u64,
    count: u64,
    waiters: HashMap<u32, u64>,
    holders: HashMap<u32, u64>,
}

fn lock(kind: Option<Wait>) -> bool {
    matches!(kind, Some(Wait::Mutex | Wait::CriticalSection | Wait::SrwLock | Wait::TitleMutex))
}

pub fn view(recording: &Recording, inside: &[FrameTime], roles: &[Role]) -> View {
    let (Some(first), Some(last)) = (inside.first(), inside.last()) else {
        return View::default();
    };
    let (from, to) = (first.at, last.at + last.took);
    let parts: Vec<HashMap<Key, Found>> = recording.scan(from, to, None, |all: &mut HashMap<Key, Found>, stream, events| {
        for event in events {
            let What::Wait { place, took, holder, kind, object } = event.what else {
                continue;
            };
            if !lock(kind) || event.at < from || event.at >= to {
                continue;
            }
            let found = all.entry((kind.map_or(255, |kind| kind as u8), place, object)).or_default();
            found.took += took;
            found.count += 1;
            *found.waiters.entry(stream).or_default() += took;
            *found.holders.entry(holder).or_default() += took;
        }
    });
    let mut all: HashMap<Key, Found> = HashMap::new();
    for part in parts {
        for (key, found) in part {
            let into = all.entry(key).or_default();
            into.took += found.took;
            into.count += found.count;
            for (stream, took) in found.waiters {
                *into.waiters.entry(stream).or_default() += took;
            }
            for (holder, took) in found.holders {
                *into.holders.entry(holder).or_default() += took;
            }
        }
    }
    let role = |stream: u32| roles.get(stream as usize).copied().unwrap_or(Role::Other);
    let mut locks: Vec<Lock> = all
        .into_iter()
        .map(|((kind, place, object), found)| {
            let what = recording.waited(Wait::from_code(kind), place, object);
            let mut waiters: HashMap<Role, u64> = HashMap::new();
            for (stream, took) in found.waiters {
                *waiters.entry(role(stream)).or_default() += took;
            }
            let mut waiters: Vec<(Role, u64)> = waiters.into_iter().collect();
            waiters.sort_by_key(|&(role, took)| (std::cmp::Reverse(took), role));
            let mut holders: HashMap<String, u64> = HashMap::new();
            for (holder, took) in found.holders {
                let name = match recording.stream_of(holder) {
                    Some(stream) => recording.pool(stream).to_owned(),
                    None if holder == 0 => "nobody named".to_owned(),
                    None => format!("thread {holder}"),
                };
                *holders.entry(name).or_default() += took;
            }
            let mut holders: Vec<(String, u64)> = holders.into_iter().collect();
            holders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            Lock { what: what.trim_start_matches("wait: ").to_owned(), took: found.took, count: found.count, waiters, holders }
        })
        .collect();
    locks.sort_by(|a, b| b.took.cmp(&a.took).then_with(|| a.what.cmp(&b.what)));
    View { frames: inside.len() as u64, locks }
}

fn listed<T>(list: &[(T, u64)], whole: u64, name: impl Fn(&T) -> String) -> String {
    list.iter()
        .filter(|(_, took)| *took * 10 >= whole)
        .take(2)
        .map(|(who, took)| if *took * 100 >= whole * 95 { name(who) } else { format!("{} {}", name(who), percent(*took, whole)) })
        .collect::<Vec<_>>()
        .join(", ")
}

impl View {
    pub fn total(&self) -> u64 {
        self.locks.iter().map(|lock| lock.took).sum()
    }

    pub fn text(&self, limit: usize) -> String {
        let mut out = String::new();
        if self.frames == 0 || self.locks.is_empty() {
            return out;
        }
        let frames = self.frames;
        let _ = writeln!(out, "locks threads waited on: {} ms a frame in all", ms(self.total() / frames));
        let _ = writeln!(out, "  {:>8} {:>11}  {:<28} {:<34} lock", "ms/frame", "waits/frame", "waited by", "held by");
        for lock in self.locks.iter().filter(|lock| lock.took * 2000 >= self.total()).take(limit) {
            let _ = writeln!(
                out,
                "  {:>8} {:>11.1}  {:<28} {:<34} {}",
                ms(lock.took / frames),
                lock.count as f64 / frames as f64,
                listed(&lock.waiters, lock.took, |role| role.side().trim_start_matches("the title's ").to_owned()),
                listed(&lock.holders, lock.took, String::clone),
                lock.what
            );
        }
        out
    }

    pub fn json(&self) -> Value {
        let frames = self.frames.max(1) as f64;
        json!({
            "frames": self.frames,
            "locks": self.locks.iter().map(|lock| json!({
                "lock": lock.what,
                "waited_ms_a_frame": lock.took as f64 / frames / 1e6,
                "waits_a_frame": lock.count as f64 / frames,
                "waited_by": lock.waiters.iter().map(|&(role, took)| json!({"stage": role.side(), "ms_a_frame": took as f64 / frames / 1e6})).collect::<Vec<_>>(),
                "held_by": lock.holders.iter().map(|(who, took)| json!({"thread": who, "ms_a_frame": *took as f64 / frames / 1e6})).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })
    }
}
