use std::collections::HashMap;

use pengvin_probe::Wait;

use super::{Recording, What};
use crate::schema::{SWITCH_IN, SWITCH_PREEMPTED};

pub const NOBODY: u32 = u32::MAX;
pub const CARD: u32 = 0xffff_0000;
const SHORT: u64 = 10_000;
const SLACK: u64 = 60_000;
const CARD_LATE: u64 = 1_000_000;
const HOPS: usize = 20_000;
const DEEPEST: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    Wait { kind: u8, place: u32, object: u64 },
    Call { number: u32, ioctl: u64 },
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Card,
    Timer,
    Display,
    Io,
    Lock,
    Signal,
    Kernel,
}

#[derive(Clone, Copy)]
pub struct Block {
    pub began: u64,
    pub ended: u64,
    pub reason: Reason,
    pub holder: u32,
}

#[derive(Clone, Copy)]
pub struct Job {
    pub queued: u64,
    pub ran: u64,
    pub done: u64,
    pub start: u64,
    pub stream: u32,
}

pub struct Ring {
    pub name: String,
    pub family: &'static str,
    pub jobs: Vec<Job>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Run(u32),
    Preempted(u32),
    Latency(u32),
    Card(u16),
    CardHeld(u16),
    Blocked(u32, Reason),
}

#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub from: u64,
    pub to: u64,
    pub part: Part,
    pub depth: u8,
    pub via: Reason,
    pub first: u32,
}

pub struct Timeline {
    pub switches: Vec<Vec<(u64, u8)>>,
    pub wakes: Vec<Vec<(u64, u32)>>,
    pub waits: Vec<Vec<Block>>,
    pub calls: Vec<Vec<Block>>,
    pub rings: Vec<Ring>,
}

pub enum State {
    On { since: u64 },
    Off { since: u64, until: u64, preempted: bool },
    Unknown,
}

const IOCTL: u32 = 16;

pub fn class(reason: Reason) -> Class {
    match reason {
        Reason::Wait { kind, .. } => match Wait::from_code(kind) {
            Some(Wait::Fence) => Class::Card,
            Some(Wait::Sleep | Wait::Limiter) => Class::Timer,
            Some(Wait::Shown) => Class::Display,
            Some(Wait::Io) => Class::Io,
            Some(Wait::Mutex | Wait::CriticalSection | Wait::SrwLock | Wait::TitleMutex) => Class::Lock,
            _ => Class::Signal,
        },
        Reason::Call { number: IOCTL, ioctl } if (ioctl >> 8) & 0xff == u64::from(b'd') => match ioctl & 0xff {
            0x49 | 0x52 | 0x47 | 0xc3 | 0xca => Class::Card,
            _ => Class::Kernel,
        },
        Reason::Call { number, .. } => match i64::from(number) {
            libc::SYS_futex | libc::SYS_futex_waitv => Class::Signal,
            libc::SYS_clock_nanosleep | libc::SYS_nanosleep => Class::Timer,
            libc::SYS_poll | libc::SYS_ppoll | libc::SYS_epoll_wait | libc::SYS_epoll_pwait | libc::SYS_select | libc::SYS_pselect6 => Class::Display,
            libc::SYS_read | libc::SYS_pread64 | libc::SYS_readv | libc::SYS_preadv | libc::SYS_io_uring_enter | libc::SYS_io_getevents => Class::Io,
            _ => Class::Kernel,
        },
        Reason::Unknown => Class::Signal,
    }
}

pub fn label(recording: &Recording, reason: Reason) -> String {
    match reason {
        Reason::Wait { kind, place, object } => recording.waited(Wait::from_code(kind), place, object).trim_start_matches("wait: ").to_owned(),
        Reason::Call { number: IOCTL, ioctl } if ioctl != 0 => format!("ioctl {}", super::blocked::ioctl_name(ioctl)),
        Reason::Call { number, .. } => super::blocked::syscall_name(u64::from(number)),
        Reason::Unknown => "the kernel".to_owned(),
    }
}

pub(super) fn wake_for(wakes: &[(u64, u32)], switches: &[(u64, u8)], since: u64, until: u64) -> Option<(u32, u64)> {
    let at = wakes.partition_point(|&(when, _)| when <= until);
    if let Some(&(when, waker)) = wakes[..at].last()
        && when >= since
    {
        return Some((waker, when));
    }
    let &(when, waker) = wakes.get(at)?;
    if when - until > SLACK {
        return None;
    }
    let next = switches.partition_point(|&(t, _)| t <= until);
    if switches.get(next).is_some_and(|&(t, _)| t <= when) {
        return None;
    }
    Some((waker, until))
}

fn family(name: &str) -> &'static str {
    match name {
        name if name.starts_with("gfx") => "graphics",
        name if name.starts_with("comp") => "compute",
        name if name.starts_with("sdma") => "copy",
        _ => "other",
    }
}

impl Timeline {
    pub fn load(recording: &Recording, from: u64, to: u64) -> Self {
        let back = from.saturating_sub(2_000_000_000);
        let streams = recording.threads.len();
        let (switches, (wakes, (calls, (waits, rings)))) = std::thread::scope(|scope| {
            let switches = scope.spawn(|| recording.switched(back, to));
            let wakes = scope.spawn(|| {
                let rows = recording.rows_between("wakes", back, to);
                let wakers = recording.column("wakes", &rows, "waker");
                let mut by: Vec<Vec<(u64, u32)>> = vec![Vec::new(); streams];
                for i in 0..rows.len() {
                    let Some(into) = by.get_mut(rows.stream[i] as usize) else {
                        continue;
                    };
                    let waker = recording.by_tid.get(&wakers[i]).copied().unwrap_or(NOBODY);
                    into.push((rows.t[i], waker));
                }
                for rows in &mut by {
                    rows.sort_unstable();
                }
                by
            });
            let calls = scope.spawn(|| {
                let rows = recording.rows_between("syscalls", back, to);
                let (numbers, ioctls, tooks) = (recording.column("syscalls", &rows, "number"), recording.column("syscalls", &rows, "ioctl"), recording.column("syscalls", &rows, "took"));
                let mut by: Vec<Vec<Block>> = vec![Vec::new(); streams];
                for i in 0..rows.len() {
                    let Some(into) = by.get_mut(rows.stream[i] as usize) else {
                        continue;
                    };
                    into.push(Block { began: rows.t[i], ended: rows.t[i] + tooks[i], reason: Reason::Call { number: numbers[i] as u32, ioctl: ioctls[i] }, holder: 0 });
                }
                for rows in &mut by {
                    rows.sort_unstable_by_key(|block| block.began);
                }
                by
            });
            let waits = scope.spawn(|| {
                let parts: Vec<Vec<(u32, Block)>> = recording.scan(back, to, None, |all: &mut Vec<(u32, Block)>, stream, events| {
                    for event in events {
                        if let What::Wait { place, took, holder, kind, object } = event.what
                            && took >= SHORT
                        {
                            let kind = kind.map_or(255, |kind| kind as u8);
                            let placed = Wait::from_code(kind).is_some_and(Wait::placed);
                            let reason = Reason::Wait { kind, place: if placed { place } else { 0 }, object };
                            all.push((stream, Block { began: event.at, ended: event.at + took, reason, holder }));
                        }
                    }
                });
                let mut by: Vec<Vec<Block>> = vec![Vec::new(); streams];
                for (stream, block) in parts.into_iter().flatten() {
                    if let Some(into) = by.get_mut(stream as usize) {
                        into.push(block);
                    }
                }
                for rows in &mut by {
                    rows.sort_unstable_by_key(|block| block.began);
                }
                by
            });
            let rings = scope.spawn(|| {
                let rows = recording.rows_between("card jobs", back, to.saturating_add(2_000_000_000));
                let get = |name: &str| recording.column("card jobs", &rows, name);
                let (names, queued, ran, done) = (get("ring"), get("queued"), get("ran"), get("done"));
                let mut by: HashMap<u64, Vec<Job>> = HashMap::new();
                for i in 0..rows.len() {
                    if ran[i] == 0 || done[i] < ran[i] {
                        continue;
                    }
                    by.entry(names[i]).or_default().push(Job { queued: queued[i], ran: ran[i], done: done[i], start: ran[i], stream: rows.stream[i] });
                }
                let mut rings: Vec<Ring> = by
                    .into_iter()
                    .map(|(id, mut jobs)| {
                        jobs.sort_unstable_by_key(|job| (job.ran, job.done));
                        let mut reach = 0;
                        for job in &mut jobs {
                            job.start = job.ran.max(reach).min(job.done);
                            reach = reach.max(job.done);
                        }
                        let name = recording.ring_name(id).unwrap_or("?").to_owned();
                        Ring { family: family(&name), name, jobs }
                    })
                    .collect();
                rings.sort_by(|a, b| (a.family != "graphics", &a.name).cmp(&(b.family != "graphics", &b.name)));
                rings
            });
            let joined = |handle: std::thread::ScopedJoinHandle<'_, Vec<Vec<Block>>>| handle.join().unwrap_or_default();
            (
                switches.join().unwrap_or_default(),
                (wakes.join().unwrap_or_default(), (joined(calls), (joined(waits), rings.join().unwrap_or_default()))),
            )
        });
        Self { switches, wakes, waits, calls, rings }
    }

    pub fn state(&self, stream: u32, t: u64) -> State {
        let Some(rows) = self.switches.get(stream as usize) else {
            return State::Unknown;
        };
        let at = rows.partition_point(|&(when, _)| when < t);
        match at.checked_sub(1).map(|before| rows[before]) {
            Some((when, SWITCH_IN)) => State::On { since: when },
            Some((when, how)) => State::Off { since: when, until: rows.get(at).map_or(u64::MAX, |next| next.0), preempted: how == SWITCH_PREEMPTED },
            None => match rows.first() {
                Some(&(when, SWITCH_IN)) => State::Off { since: 0, until: when, preempted: false },
                Some(_) => State::On { since: 0 },
                None => State::Unknown,
            },
        }
    }

    fn covering(blocks: &[Block], since: u64, until: u64) -> Option<Block> {
        let at = blocks.partition_point(|block| block.began <= since + SLACK);
        let found = blocks[..at].iter().rev().take(4).find(|block| block.ended + SLACK >= until)?;
        Some(*found)
    }

    pub fn reason(&self, stream: u32, since: u64, until: u64) -> (Reason, u32) {
        let none: &[Block] = &[];
        let of = |all: &Vec<Vec<Block>>| Self::covering(all.get(stream as usize).map_or(none, Vec::as_slice), since, until);
        match of(&self.waits).or_else(|| of(&self.calls)) {
            Some(block) => (block.reason, block.holder),
            None => (Reason::Unknown, 0),
        }
    }

    pub fn woken(&self, stream: u32, since: u64, until: u64) -> Option<(u32, u64)> {
        let wakes = self.wakes.get(stream as usize)?;
        let switches = self.switches.get(stream as usize).map_or(&[][..], Vec::as_slice);
        wake_for(wakes, switches, since, until)
    }

    fn finished(&self, t: u64) -> Option<(u64, usize)> {
        let mut best: Option<(u64, usize)> = None;
        for (index, ring) in self.rings.iter().enumerate() {
            let at = ring.jobs.partition_point(|job| job.start < t);
            let Some(job) = at.checked_sub(1).map(|before| ring.jobs[before]) else {
                continue;
            };
            let done = job.done.min(t + SLACK);
            if job.done <= t + SLACK && done + CARD_LATE >= t && best.is_none_or(|(known, _)| done > known) {
                best = Some((done, index));
            }
        }
        best
    }

    pub fn follow(&self, recording: &Recording, root: u32, from: u64, to: u64, out: &mut Vec<Seg>, waits: &mut Vec<(u32, u64, u64)>) {
        #[derive(Clone, Copy)]
        enum At {
            Thread(u32),
            Ring(usize),
        }
        let mut at = At::Thread(root);
        let mut t = to;
        let mut via = Reason::Unknown;
        let mut first = NOBODY;
        let mut floors: Vec<(u32, u64)> = Vec::new();
        for _ in 0..HOPS {
            let floor = floors.last().map_or(from, |&(_, floor)| floor.max(from));
            if t <= floor {
                match floors.pop() {
                    Some((back, _)) => {
                        at = At::Thread(back);
                        t = floor;
                        continue;
                    }
                    None => return,
                }
            }
            let depth = floors.len() as u8;
            macro_rules! push {
                ($begin:expr, $end:expr, $part:expr) => {{
                    let (begin, end) = (($begin).max(floor), $end);
                    if end > begin {
                        out.push(Seg { from: begin, to: end, part: $part, depth, via, first });
                    }
                }};
            }
            match at {
                At::Thread(stream) => match self.state(stream, t) {
                    State::Unknown => {
                        push!(floor, t, Part::Blocked(stream, Reason::Unknown));
                        t = floor;
                    }
                    State::On { since } => {
                        push!(since, t, Part::Run(stream));
                        t = since;
                    }
                    State::Off { since, preempted: true, .. } => {
                        push!(since, t, Part::Preempted(stream));
                        t = since;
                    }
                    State::Off { since, .. } => {
                        let (reason, holder) = self.reason(stream, since, t);
                        let how = class(reason);
                        let dependency = match how {
                            Class::Card => self.finished(t).map(|(done, ring)| (At::Ring(ring), done.min(t))),
                            Class::Timer | Class::Display | Class::Io | Class::Kernel => None,
                            Class::Lock | Class::Signal => {
                                let woken = self.woken(stream, since, t);
                                let by_kernel = woken.filter(|&(waker, _)| waker != NOBODY && waker != stream);
                                let by_probe = recording.by_tid.get(&u64::from(holder)).copied().filter(|&holder| holder != stream).map(|holder| (holder, woken.map_or(t, |(_, when)| when)));
                                by_kernel.or(by_probe).map(|(who, when)| (At::Thread(who), when))
                            }
                        };
                        match dependency {
                            Some((on, when)) if floors.len() < DEEPEST && when > since.max(floor) => {
                                if floors.is_empty() {
                                    via = reason;
                                    first = match on {
                                        At::Thread(who) => who,
                                        At::Ring(ring) => CARD + ring as u32,
                                    };
                                }
                                push!(when, t, Part::Latency(stream));
                                waits.push((stream, since.max(floor), t));
                                floors.push((stream, since.max(floor)));
                                at = on;
                                t = when;
                            }
                            _ => {
                                push!(since, t, Part::Blocked(stream, reason));
                                waits.push((stream, since.max(floor), t));
                                t = since;
                            }
                        }
                    }
                },
                At::Ring(index) => {
                    let ring = &self.rings[index];
                    let before = ring.jobs.partition_point(|job| job.start < t);
                    let Some(job) = before.checked_sub(1).map(|i| ring.jobs[i]) else {
                        push!(floor, t, Part::CardHeld(index as u16));
                        t = floor;
                        continue;
                    };
                    if job.done < t {
                        push!(job.done, t, Part::CardHeld(index as u16));
                        t = job.done.max(floor);
                        continue;
                    }
                    push!(job.start, t, Part::Card(index as u16));
                    t = job.start;
                }
            }
        }
        if t > from {
            out.push(Seg { from, to: t, part: Part::Blocked(NOBODY, Reason::Unknown), depth: 0, via: Reason::Unknown, first: NOBODY });
        }
    }

    pub fn idle(&self, recording: &Recording, index: usize, from: u64, to: u64, out: &mut Vec<Seg>, waits: &mut Vec<(u32, u64, u64)>) -> u64 {
        let ring = &self.rings[index];
        let first = ring.jobs.partition_point(|job| job.done <= from);
        let mut reach = from;
        let mut busy = 0;
        for job in &ring.jobs[first..] {
            if job.start >= to {
                break;
            }
            let start = job.start.max(from);
            if start > reach {
                let before = out.len();
                let queued = job.queued.clamp(reach, start);
                if start > queued {
                    out.push(Seg { from: queued, to: start, part: Part::CardHeld(index as u16), depth: 0, via: Reason::Unknown, first: NOBODY });
                }
                if queued > reach {
                    self.follow(recording, job.stream, reach, queued, out, waits);
                }
                out[before..].reverse();
            }
            busy += job.done.min(to).saturating_sub(start);
            reach = reach.max(job.done.min(to));
        }
        busy
    }
}

pub struct Followed {
    pub root: u32,
    pub segs: Vec<Seg>,
    pub waits: Vec<(u32, u64, u64)>,
}

impl Timeline {
    pub fn followed(&self, recording: &Recording, root: u32, inside: &[super::FrameTime]) -> Followed {
        let walked = super::parallel(inside, |frames| {
            let (mut segs, mut waits) = (Vec::new(), Vec::new());
            for frame in frames {
                let before = segs.len();
                self.follow(recording, root, frame.at, frame.at + frame.took, &mut segs, &mut waits);
                segs[before..].reverse();
            }
            (segs, waits)
        });
        let mut followed = Followed { root, segs: Vec::new(), waits: Vec::new() };
        for (segs, waits) in walked {
            followed.segs.extend(segs);
            followed.waits.extend(waits);
        }
        followed
    }

    pub fn ring_busy(&self, index: usize, from: u64, to: u64) -> u64 {
        let ring = &self.rings[index];
        let first = ring.jobs.partition_point(|job| job.done <= from);
        ring.jobs[first..].iter().take_while(|job| job.start < to).map(|job| job.done.min(to).saturating_sub(job.start.max(from))).sum()
    }
}

pub fn spans(segs: &[Seg], streams: usize, keep: impl Fn(&Seg) -> bool) -> Vec<Vec<(u64, u64)>> {
    let mut by: Vec<Vec<(u64, u64)>> = vec![Vec::new(); streams];
    for seg in segs.iter().filter(|seg| keep(seg)) {
        if let Part::Run(stream) = seg.part
            && let Some(into) = by.get_mut(stream as usize)
        {
            into.push((seg.from, seg.to));
        }
    }
    for runs in &mut by {
        runs.sort_unstable();
    }
    by
}

pub fn merged(mut spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    spans.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
    for (begin, end) in spans {
        match out.last_mut() {
            Some(last) if begin <= last.1 => last.1 = last.1.max(end),
            _ => out.push((begin, end)),
        }
    }
    out
}

pub fn inside(spans: &[(u64, u64)], at: u64) -> bool {
    let before = spans.partition_point(|&(from, _)| from <= at);
    before.checked_sub(1).is_some_and(|index| at < spans[index].1)
}

pub fn overlap(spans: &[(u64, u64)], from: u64, to: u64) -> u64 {
    let mut at = spans.partition_point(|&(_, end)| end <= from);
    let mut sum = 0;
    while let Some(&(begin, end)) = spans.get(at) {
        if begin >= to {
            break;
        }
        sum += end.min(to).saturating_sub(begin.max(from));
        at += 1;
    }
    sum
}
