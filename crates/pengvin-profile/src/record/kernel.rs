use std::collections::HashMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::time::Duration;

use pengvin_probe::facts::{self, Place};

use super::Shared;
use crate::format::Rows;
use crate::schema;

pub const NAME_RING: u64 = 3;
pub const NAME_ELSEWHERE: u64 = 4;
const PAGE: usize = 4096;
const WAKE: u32 = 1;
const SYSCALL: u32 = 2;
const JOB: u32 = 3;
const MOVE: u32 = 4;
const PTES: u32 = 5;
const RECLAIM: u32 = 6;
const BUSY: u32 = 1 << 31;
const DISCARD: u32 = 1 << 30;
const IOCTL: u64 = 16;
const ELSEWHERE: u32 = u32::MAX;
const SLOW: u64 = 50_000;
const TOTALS_EVERY: u64 = 100_000_000;

pub struct Opened {
    links: Vec<OwnedFd>,
    ring: OwnedFd,
    size: usize,
    pub said: String,
    pub symbols: Vec<(u64, String)>,
    pub perf: Vec<Option<OwnedFd>>,
}

pub fn helper() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let installed = home.join(".local/lib/pengvin/pengvin-kernel");
    installed.is_file().then_some(installed)
}

fn receive(socket: RawFd) -> Result<(String, Vec<OwnedFd>), String> {
    let mut text = vec![0u8; 4096];
    // Words, not bytes: the headers read from it must be aligned.
    // SAFETY: `CMSG_SPACE` is arithmetic on its argument.
    let mut space = vec![0u64; (unsafe { libc::CMSG_SPACE((256 * size_of::<i32>()) as u32) } as usize).div_ceil(8)];
    let mut iov = libc::iovec { iov_base: text.as_mut_ptr().cast(), iov_len: text.len() };
    // SAFETY: `msghdr` is integers and raw pointers, for which all zeroes is a value.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = space.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&space[..]);
    // SAFETY: `message` points at `iov`, `text` and `space` with their lengths, all alive and
    // borrowed mutably here.
    let got = unsafe { libc::recvmsg(socket, &mut message, libc::MSG_CMSG_CLOEXEC) };
    if got <= 0 {
        return Err("the kernel helper said nothing".to_owned());
    }
    let mut fds = Vec::new();
    // SAFETY: `recvmsg` filled `space` and set `msg_controllen`, within which the `CMSG` walk
    // stays; `space` is aligned for its headers. Each `SCM_RIGHTS` descriptor was just installed
    // in this process for this message, so it is owned once.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*header).cmsg_len - libc::CMSG_LEN(0) as usize) / size_of::<i32>();
                let data = libc::CMSG_DATA(header).cast::<i32>();
                for at in 0..count {
                    fds.push(OwnedFd::from_raw_fd(data.add(at).read_unaligned()));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    Ok((String::from_utf8_lossy(&text[..got as usize]).into_owned(), fds))
}

fn symbols(fd: OwnedFd) -> Vec<(u64, String)> {
    use std::io::{Read, Seek};
    let mut file = std::fs::File::from(fd);
    let mut text = String::new();
    if file.rewind().is_err() || file.read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    let mut out: Vec<(u64, String)> = text
        .lines()
        .filter_map(|line| {
            let mut words = line.split(' ');
            let address = u64::from_str_radix(words.next()?, 16).ok().filter(|&address| address != 0)?;
            let name = words.next()?;
            let module = words.next().unwrap_or("").trim();
            Some((address, if module.is_empty() { name.to_owned() } else { format!("{name} [{module}]") }))
        })
        .collect();
    out.sort_unstable_by_key(|(address, _)| *address);
    out.dedup_by_key(|(address, _)| *address);
    out
}

pub fn open(pid: i32, asks: &[u8]) -> Result<Opened, String> {
    use std::os::unix::process::CommandExt;
    let helper = helper().ok_or("no kernel helper: `pengvin profiling install` puts one in with sudo")?;
    let mut pair = [0i32; 2];
    // SAFETY: `socketpair` writes the two ints of `pair`.
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()) } != 0 {
        return Err(format!("socketpair: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: both descriptors are new from the call above, owned by no one else.
    let (ours, theirs) = unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
    // SAFETY: `send` reads the `asks.len()` bytes of `asks`.
    if !asks.is_empty() && unsafe { libc::send(ours.as_raw_fd(), asks.as_ptr().cast(), asks.len(), 0) } < 0 {
        return Err(format!("asking the kernel helper for perf events: {}", std::io::Error::last_os_error()));
    }
    let given = theirs.as_raw_fd();
    let mut command = std::process::Command::new(&helper);
    command.arg(pid.to_string()).stdin(std::process::Stdio::null());
    // SAFETY: the closure runs between fork and exec and only calls `dup2` and reads `errno`,
    // both async-signal-safe, without allocating; `theirs` stays open until after the spawn.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(given, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|why| format!("{}: {why}", helper.display()))?;
    drop(theirs);
    let received = receive(ours.as_raw_fd());
    let mut opened_perf: Vec<OwnedFd> = Vec::new();
    if received.as_ref().is_ok_and(|(text, _)| text.starts_with("ok ")) {
        while let Ok((said, fds)) = receive(ours.as_raw_fd()) {
            opened_perf.extend(fds);
            if said != "fds" {
                break;
            }
        }
    }
    let _ = child.wait();
    let (text, mut fds) = received?;
    if let Some(why) = text.strip_prefix("error ") {
        return Err(why.to_owned());
    }
    let size = text
        .split_whitespace()
        .find_map(|word| word.strip_prefix("ringbuf="))
        .and_then(|bytes| bytes.parse::<usize>().ok())
        .filter(|&size| size.is_power_of_two() && !fds.is_empty())
        .ok_or_else(|| format!("the kernel helper said: {text}"))?;
    let word = |key: &str| text.split_whitespace().find_map(|word| word.strip_prefix(key)).map(str::to_owned);
    let symbols = match word("symbols=").and_then(|at| at.parse::<usize>().ok()) {
        Some(at) if at < fds.len() => symbols(fds.remove(at)),
        _ => Vec::new(),
    };
    let ring = fds.remove(0);
    let asked = word("perf_asked=").and_then(|count| count.parse::<usize>().ok()).unwrap_or(0);
    let failed: Vec<usize> = word("perf_failed=").unwrap_or_default().split(',').filter_map(|pair| pair.split_once(':')?.0.parse().ok()).collect();
    let mut opened = opened_perf.into_iter();
    let perf = (0..asked).map(|at| if failed.contains(&at) { None } else { opened.next() }).collect();
    let said = text.split(" perf_").next().unwrap_or(&text).to_owned();
    Ok(Opened { links: fds, ring, size, said, symbols, perf })
}

struct Ring {
    consumer: *mut u8,
    producer: *const u8,
    size: usize,
}

// SAFETY: the two mappings are this `Ring`'s alone, never unmapped, and valid from any thread.
unsafe impl Send for Ring {}

impl Ring {
    fn map(opened: &Opened) -> Result<Self, String> {
        let fd = opened.ring.as_raw_fd();
        // SAFETY: a new mapping where the kernel chooses; nothing of ours is replaced.
        let consumer = unsafe { libc::mmap(std::ptr::null_mut(), PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        // SAFETY: likewise.
        let producer = unsafe { libc::mmap(std::ptr::null_mut(), PAGE + 2 * opened.size, libc::PROT_READ, libc::MAP_SHARED, fd, PAGE as i64) };
        if consumer == libc::MAP_FAILED || producer == libc::MAP_FAILED {
            return Err(format!("mapping the kernel's ring: {}", std::io::Error::last_os_error()));
        }
        Ok(Self { consumer: consumer.cast(), producer: producer.cast(), size: opened.size })
    }

    fn drain(&mut self, mut each: impl FnMut(&[u8])) -> usize {
        // SAFETY: the consumer page's first word: aligned, and mapped for good.
        let consumer = unsafe { &*self.consumer.cast::<AtomicU64>() };
        // SAFETY: the producer page's first word, likewise; only loaded, relaxed.
        let producer = unsafe { &*self.producer.cast::<AtomicU64>() };
        let (mut at, end) = (consumer.load(Acquire), producer.load(Relaxed));
        fence(Acquire);
        // SAFETY: the producer mapping is one page and then the data, mapped twice over.
        let data = unsafe { self.producer.add(PAGE) };
        let mut taken = 0;
        while at < end {
            // SAFETY: records start 8-aligned, and the offset is masked into the data.
            let header = unsafe { &*data.add(at as usize & (self.size - 1)).cast::<std::sync::atomic::AtomicU32>() };
            let length = header.load(Relaxed);
            fence(Acquire);
            if length & BUSY != 0 {
                break;
            }
            let bytes = (length & !(BUSY | DISCARD)) as usize;
            if length & DISCARD == 0 {
                // SAFETY: a published, committed record: the kernel does not reuse it before the
                // consumer position passes it, after `each` returns. The second mapping of the
                // data keeps one that wraps contiguous.
                let record = unsafe { std::slice::from_raw_parts(data.add((at as usize + 8) & (self.size - 1)), bytes) };
                each(record);
                taken += 1;
            }
            at += ((bytes + 8 + 7) & !7) as u64;
        }
        consumer.store(at, Release);
        taken
    }
}

fn long(record: &[u8], at: usize) -> u64 {
    record.get(at..at + 8).map_or(0, |bytes| u64::from_le_bytes(bytes.try_into().unwrap_or_default()))
}

fn word(record: &[u8], at: usize) -> u32 {
    record.get(at..at + 4).map_or(0, |bytes| u32::from_le_bytes(bytes.try_into().unwrap_or_default()))
}

fn place(placement: u32) -> Place {
    match placement {
        0 => Place::Ram,
        1 => Place::Gtt,
        2 => Place::Vram,
        _ => Place::Nowhere,
    }
}

fn monotonic() -> u64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `clock_gettime` writes the one `timespec`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

pub struct Kept {
    pub records: AtomicU64,
}

pub fn run(shared: &Arc<Shared>, opened: Opened, pid: i32, kept: &Kept) {
    let mut ring = match Ring::map(&opened) {
        Ok(ring) => ring,
        Err(why) => {
            tracing_note(shared, &why);
            return;
        }
    };
    let _links = opened.links;
    let start = shared.start.load(Relaxed);
    let mut known: HashMap<u32, u32> = HashMap::new();
    let mut rings: HashMap<String, u64> = HashMap::new();
    let mut foreign: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut names = Rows::new(&schema::NAMES);
    let mut totals: HashMap<(u32, u64, u64), (u64, u64)> = HashMap::new();
    let mut window = 0u64;
    loop {
        let stopping = shared.stop.load(Acquire);
        let offset = pengvin_probe::raw_ns() as i64 - monotonic() as i64;
        let at = |mono: u64| ((mono as i64 + offset) as u64).saturating_sub(start);
        let mut stream = |tid: u32| -> u32 {
            *known.entry(tid).or_insert_with(|| {
                let ours = std::path::Path::new(&format!("/proc/{pid}/task/{tid}")).exists();
                if ours { shared.streams.lock().unwrap_or_else(|e| e.into_inner()).of(tid, None, 0).0 } else { ELSEWHERE }
            })
        };
        let taken = ring.drain(|record| {
            let (kind, tid, t) = (word(record, 0), word(record, 4), long(record, 8));
            match kind {
                WAKE => {
                    let wakee = stream(tid);
                    let (waker, process) = (word(record, 16), word(record, 20));
                    if process != pid as u32 && foreign.insert(waker) {
                        let comm = |path: String| std::fs::read_to_string(path).map(|text| text.trim().to_owned()).unwrap_or_default();
                        let name = match (process, comm(format!("/proc/{process}/task/{waker}/comm")), comm(format!("/proc/{process}/comm"))) {
                            (0, ..) => "the kernel, from an interrupt".to_owned(),
                            (_, thread, owner) if thread.is_empty() => format!("tid {waker} of another process {owner}"),
                            (_, thread, owner) if thread == owner || owner.is_empty() => format!("{thread} (another process)"),
                            (_, thread, owner) => format!("{thread} of {owner} (another process)"),
                        };
                        names.row(&[NAME_ELSEWHERE, u64::from(waker)], &[&name]);
                    }
                    shared.fact(facts::Waker::CODE, at(t), wakee, &[u64::from(waker), u64::from(tid), u64::from(process)], None);
                }
                SYSCALL => {
                    let number = long(record, 16);
                    let ioctl = if number == IOCTL { long(record, 32) } else { 0 };
                    let (took, who) = (long(record, 24), stream(tid));
                    let total = totals.entry((who, number, ioctl)).or_default();
                    total.0 += 1;
                    total.1 += took;
                    if took >= SLOW {
                        shared.fact(facts::Syscall::CODE, at(t), who, &[number, took, ioctl, long(record, 40)], None);
                    }
                }
                JOB => {
                    let name = String::from_utf8_lossy(record.get(56..72).unwrap_or_default()).trim_end_matches('\0').to_owned();
                    let next = rings.len() as u64 + 1;
                    let ring = *rings.entry(name.clone()).or_insert_with(|| {
                        names.row(&[NAME_RING, next], &[&name]);
                        next
                    });
                    let (queued, ran, done) = (long(record, 32), long(record, 40), long(record, 48));
                    let fields = [ring, long(record, 16), long(record, 24), at(queued), if ran == 0 { 0 } else { at(ran) }, at(done), long(record, 72)];
                    shared.fact(facts::Job::CODE, at(t), stream(tid), &fields, None);
                }
                MOVE => {
                    let tgid = word(record, 40);
                    let who = if tgid == pid as u32 { stream(tid) } else { ELSEWHERE };
                    let fields = [long(record, 16), place(word(record, 32)) as u64, place(word(record, 36)) as u64, long(record, 24)];
                    shared.fact(facts::Evicted::CODE, at(t), who, &fields, None);
                }
                PTES => {
                    let fields = [long(record, 16), long(record, 40), long(record, 32)];
                    shared.fact(facts::PageTable::CODE, at(t), stream(tid), &fields, None);
                }
                RECLAIM => {
                    shared.fact(facts::Reclaim::CODE, at(t), stream(tid), &[long(record, 16), long(record, 24)], None);
                }
                _ => {}
            }
        });
        kept.records.fetch_add(taken as u64, Ordering::Relaxed);
        let now = at(monotonic());
        if stopping || now >= window + TOTALS_EVERY {
            for ((who, number, ioctl), (count, took)) in totals.drain() {
                shared.fact(facts::Syscalls::CODE, window, who, &[number, ioctl, count, took], None);
            }
            window = now;
        }
        if !names.is_empty() {
            shared.write(&names, 0, 0, 0);
            names.clear();
        }
        if stopping {
            return;
        }
        if taken < 256 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn tracing_note(shared: &Arc<Shared>, why: &str) {
    let mut rows = Rows::new(&schema::SUMMARY);
    rows.row(&[], &["kernel", &format!("off: {why}")]);
    shared.write(&rows, 0, 0, 0);
}
