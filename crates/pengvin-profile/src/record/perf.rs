use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const SOFTWARE: u32 = 1;
const CPU_CLOCK: u64 = 0;
const PAGE_FAULTS: u64 = 2;
const DUMMY: u64 = 9;
const SAMPLE_IP: u64 = 1 << 0;
const SAMPLE_TID: u64 = 1 << 1;
const SAMPLE_TIME: u64 = 1 << 2;
const SAMPLE_ADDR: u64 = 1 << 3;
const SAMPLE_CPU: u64 = 1 << 7;
const SAMPLE_REGS_USER: u64 = 1 << 12;
const SAMPLE_STACK_USER: u64 = 1 << 13;
const SAMPLE_IDENTIFIER: u64 = 1 << 16;
const INHERIT: u64 = 1 << 1;
const COMM: u64 = 1 << 9;
const EXCLUDE_KERNEL: u64 = 1 << 5;
const EXCLUDE_HV: u64 = 1 << 6;
const SAMPLE_ID_ALL: u64 = 1 << 18;
const USE_CLOCKID: u64 = 1 << 25;
const CONTEXT_SWITCH: u64 = 1 << 26;
const FLAG_FD_CLOEXEC: libc::c_ulong = 1 << 3;
const IOC_SET_OUTPUT: libc::c_ulong = 0x2405;
const IOC_ID: libc::c_ulong = 0x8008_2407;
const RECORD_LOST: u32 = 2;
const RECORD_COMM: u32 = 3;
const RECORD_EXIT: u32 = 4;
const RECORD_SAMPLE: u32 = 9;
const RECORD_SWITCH: u32 = 14;
const MISC_SWITCH_OUT: u16 = 1 << 13;
const MISC_SWITCH_OUT_PREEMPT: u16 = 1 << 14;
const HEAD_AT: usize = 1024;
const TAIL_AT: usize = 1032;
const PAGE: usize = 4096;
const REGS: u64 = 0xff01ff;
const REG_ORDER: [usize; 17] = [0, 3, 1, 2, 6, 7, 5, 4, 16, 8, 9, 10, 11, 12, 13, 14, 15];

#[repr(C)]
#[derive(Default)]
struct Attr {
    kind: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    config1: u64,
    config2: u64,
    branch_sample_type: u64,
    sample_regs_user: u64,
    sample_stack_user: u32,
    clockid: i32,
    sample_regs_intr: u64,
    aux_watermark: u32,
    sample_max_stack: u16,
    reserved2: u16,
    aux_sample_size: u32,
    reserved3: u32,
    sig_data: u64,
}

const _: () = assert!(size_of::<Attr>() == 128);

fn open(attr: &Attr, pid: i32, cpu: i32) -> std::io::Result<OwnedFd> {
    // SAFETY: `attr` is the 128 bytes its `size` says. The kernel would write `size` back only
    // for a set field it does not know, and every field here is older than the kernels we run.
    let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr as *const Attr, pid, cpu, -1, FLAG_FD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a descriptor the call just returned, owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn id(fd: &OwnedFd) -> u64 {
    let mut id = 0u64;
    // SAFETY: `PERF_EVENT_IOC_ID` writes one `u64`, here into `id`.
    unsafe { libc::ioctl(fd.as_raw_fd(), IOC_ID, &mut id as *mut u64) };
    id
}

struct Ring {
    base: *mut u8,
    pages: usize,
    _events: Vec<OwnedFd>,
    fault_id: u64,
    ops: Vec<u64>,
}

fn map(fd: &OwnedFd, mut pages: usize, least: usize) -> Option<(*mut u8, usize)> {
    loop {
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a new mapping where the kernel chooses; nothing of ours is replaced.
        let base = unsafe { libc::mmap(std::ptr::null_mut(), (1 + pages) * PAGE, prot, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if base != libc::MAP_FAILED {
            return Some((base.cast(), pages));
        }
        if pages <= least {
            return None;
        }
        pages /= 2;
    }
}

// SAFETY: `base` is a shared mapping only this `Ring` reaches, unmapped by the `Sampler` that
// holds it, and valid from any thread.
unsafe impl Send for Ring {}

pub struct Sampler {
    rings: Vec<Ring>,
    scratch: Vec<u8>,
    read: bool,
    callchain: bool,
    pub lost: u64,
}

pub struct Opened {
    pub scheduling: Sampler,
    pub samples: Vec<Sampler>,
    pub period: u64,
    pub said: String,
}

pub const COUNTERS: usize = 4;
const COUNTERS_LEAST: usize = 3;

pub enum Record<'a> {
    Named { tid: u32, name: &'a str },
    Sample { tid: u32, time: u64, cpu: u32, gpr: [u64; 16], rip: u64, sp: u64, stack: &'a [u8], kernel: &'a [u64], counts: Option<[u64; COUNTERS]> },
    Fault { tid: u32, time: u64, address: u64, ip: u64 },
    Op { pid: u32, tid: u32, time: u64, ip: u64, regs: [u64; 7] },
    Switch { tid: u32, time: u64, cpu: u32, out: bool, preempted: bool },
}

fn cpus() -> Vec<i32> {
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
    let mut cpus = Vec::new();
    for part in online.trim().split(',').filter(|part| !part.is_empty()) {
        let (low, high) = part.split_once('-').unwrap_or((part, part));
        if let (Ok(low), Ok(high)) = (low.parse::<i32>(), high.parse::<i32>()) {
            cpus.extend(low..=high);
        }
    }
    cpus
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Scheduling,
    Samples,
    Fault,
    Counter,
    Op,
}

struct Ask {
    attr: Attr,
    pid: i32,
    cpu: i32,
    group: i32,
    role: Role,
}

pub struct Plan {
    asks: Vec<Ask>,
    period: u64,
    kernel: bool,
}

pub fn ops_pmu() -> Option<u32> {
    std::fs::read_to_string("/sys/bus/event_source/devices/ibs_op/type").ok()?.trim().parse().ok()
}

const HARDWARE: u32 = 0;
const INSTRUCTIONS: u64 = 1;
const CYCLES: u64 = 0;
const CACHE_MISSES: u64 = 3;
const HARDWARE_CACHE: u32 = 3;
const DATA_TLB_READ_MISSES: u64 = 3 | 1 << 16;
const SAMPLE_READ: u64 = 1 << 4;
const SAMPLE_CALLCHAIN: u64 = 1 << 5;
const SAMPLE_RAW: u64 = 1 << 10;
const FORMAT_ID: u64 = 1 << 2;
const FORMAT_GROUP: u64 = 1 << 3;
const EXCLUDE_CALLCHAIN_USER: u64 = 1 << 22;
const OP_COUNT_OPS: u64 = 1 << 19;
const OP_PERIOD: u64 = 1 << 20;
const CONTEXT_MAX: u64 = (-4095i64) as u64;

impl Plan {
    pub fn new(pid: i32, hz: u32, stack: u32, kernel: bool, ops: Option<u32>) -> Self {
        let period = 1_000_000_000 / u64::from(hz.max(1));
        let common = SAMPLE_IDENTIFIER | SAMPLE_IP | SAMPLE_TID | SAMPLE_TIME | SAMPLE_CPU;
        let exclude = if kernel { EXCLUDE_HV } else { EXCLUDE_KERNEL | EXCLUDE_HV };
        let flags = INHERIT | exclude | SAMPLE_ID_ALL | USE_CLOCKID;
        let samples = Attr {
            kind: SOFTWARE,
            size: size_of::<Attr>() as u32,
            config: CPU_CLOCK,
            sample_period: period,
            sample_type: common | SAMPLE_READ | SAMPLE_REGS_USER | SAMPLE_STACK_USER | if kernel { SAMPLE_CALLCHAIN } else { 0 },
            read_format: FORMAT_GROUP | FORMAT_ID,
            flags: flags | if kernel { EXCLUDE_CALLCHAIN_USER } else { 0 },
            sample_regs_user: REGS,
            sample_stack_user: stack.clamp(512, 65528) & !7,
            clockid: libc::CLOCK_MONOTONIC_RAW,
            ..Attr::default()
        };
        let counter = |(kind, config)| Attr {
            kind,
            size: size_of::<Attr>() as u32,
            config,
            read_format: FORMAT_GROUP | FORMAT_ID,
            flags: INHERIT | exclude | USE_CLOCKID,
            clockid: libc::CLOCK_MONOTONIC_RAW,
            ..Attr::default()
        };
        let faults = Attr {
            kind: SOFTWARE,
            size: size_of::<Attr>() as u32,
            config: PAGE_FAULTS,
            sample_period: 1,
            sample_type: common | SAMPLE_ADDR,
            flags,
            clockid: libc::CLOCK_MONOTONIC_RAW,
            ..Attr::default()
        };
        let scheduling = Attr {
            kind: SOFTWARE,
            size: size_of::<Attr>() as u32,
            config: DUMMY,
            sample_type: SAMPLE_IDENTIFIER | SAMPLE_TID | SAMPLE_TIME | SAMPLE_CPU,
            flags: flags | CONTEXT_SWITCH | COMM,
            clockid: libc::CLOCK_MONOTONIC_RAW,
            ..Attr::default()
        };
        let op = ops.map(|kind| Attr {
            kind,
            size: size_of::<Attr>() as u32,
            config: OP_COUNT_OPS,
            sample_period: OP_PERIOD,
            sample_type: common | SAMPLE_RAW,
            flags: SAMPLE_ID_ALL | USE_CLOCKID,
            clockid: libc::CLOCK_MONOTONIC_RAW,
            ..Attr::default()
        });
        let mut asks = Vec::new();
        for cpu in cpus() {
            let mut ask = |attr: &Attr, pid: i32, group: i32, role: Role| {
                asks.push(Ask { attr: Attr { ..*attr }, pid, cpu, group, role });
                asks.len() as i32 - 1
            };
            ask(&scheduling, pid, -1, Role::Scheduling);
            let leader = ask(&samples, pid, -1, Role::Samples);
            for counted in [(HARDWARE, INSTRUCTIONS), (HARDWARE, CYCLES), (HARDWARE, CACHE_MISSES), (HARDWARE_CACHE, DATA_TLB_READ_MISSES)] {
                ask(&counter(counted), pid, leader, Role::Counter);
            }
            ask(&faults, pid, -1, Role::Fault);
            if let Some(op) = &op {
                ask(op, -1, -1, Role::Op);
            }
        }
        Self { asks, period, kernel }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.asks.len() * 144);
        for ask in &self.asks {
            // SAFETY: `Attr` is `repr(C)` integers with no padding (128 bytes, asserted above).
            let attr = unsafe { std::slice::from_raw_parts((&raw const ask.attr).cast::<u8>(), size_of::<Attr>()) };
            out.extend_from_slice(attr);
            for word in [ask.pid, ask.cpu, ask.group, 0] {
                out.extend_from_slice(&word.to_le_bytes());
            }
        }
        out
    }

    pub fn open_here(&self) -> Vec<Option<OwnedFd>> {
        let mut out: Vec<Option<OwnedFd>> = Vec::with_capacity(self.asks.len());
        for ask in &self.asks {
            let leader = usize::try_from(ask.group).ok().map(|at| out.get(at).and_then(|fd| fd.as_ref().map(AsRawFd::as_raw_fd)));
            let fd = match leader {
                Some(None) => None,
                Some(Some(leader)) => open_in(&ask.attr, ask.pid, ask.cpu, leader).ok(),
                None if ask.pid < 0 => None,
                None => open(&ask.attr, ask.pid, ask.cpu).ok(),
            };
            out.push(fd);
        }
        out
    }

    pub fn sampler(self, mut fds: Vec<Option<OwnedFd>>, readers: usize) -> Result<Opened, String> {
        let refused = |what: &str| {
            let paranoid = std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid").unwrap_or_default();
            format!("perf_event_open refused the {what} (kernel.perf_event_paranoid = {})", paranoid.trim())
        };
        fds.resize_with(self.asks.len(), || None);
        let mut side = Vec::new();
        let mut rings: Vec<Vec<Ring>> = (0..readers.max(1)).map(|_| Vec::new()).collect();
        let mut pages = 128;
        let (mut counted, mut ops) = (0usize, 0usize);
        let mut at = 0;
        while at < self.asks.len() {
            let cpu = self.asks[at].cpu;
            let end = self.asks[at..].iter().position(|ask| ask.cpu != cpu).map_or(self.asks.len(), |len| at + len);
            let mut taken: Vec<(Role, OwnedFd)> = Vec::new();
            for index in at..end {
                if let Some(fd) = fds[index].take() {
                    taken.push((self.asks[index].role, fd));
                }
            }
            at = end;
            let mut take = |role: Role| taken.iter().position(|(had, _)| *had == role).map(|index| taken.remove(index).1);
            let scheduled = take(Role::Scheduling).ok_or_else(|| refused("scheduling events"))?;
            let (base, got) = map(&scheduled, 16, 2).ok_or_else(|| format!("mapping the scheduling buffer: {}", std::io::Error::last_os_error()))?;
            side.push(Ring { base, pages: got, _events: vec![scheduled], fault_id: u64::MAX, ops: Vec::new() });
            let fd = take(Role::Samples).ok_or_else(|| refused("samples"))?;
            let (base, got) = map(&fd, pages, 8).ok_or_else(|| format!("mapping the sample buffer: {}", std::io::Error::last_os_error()))?;
            pages = got;
            let target = fd.as_raw_fd();
            // SAFETY: `PERF_EVENT_IOC_SET_OUTPUT` takes a descriptor by value.
            let output = |event: &OwnedFd| unsafe { libc::ioctl(event.as_raw_fd(), IOC_SET_OUTPUT, target) == 0 };
            let fault = take(Role::Fault).filter(|fault| output(fault));
            let fault_id = fault.as_ref().map_or(u64::MAX, id);
            let mut ring_ops = Vec::new();
            let mut events = vec![fd];
            events.extend(fault);
            while let Some(op) = take(Role::Op) {
                if output(&op) {
                    ring_ops.push(id(&op));
                    events.push(op);
                    ops += 1;
                }
            }
            while let Some(counter) = take(Role::Counter) {
                events.push(counter);
                counted += 1;
            }
            let reader = side.len() % rings.len();
            rings[reader].push(Ring { base, pages, _events: events, fault_id, ops: ring_ops });
        }
        if side.is_empty() {
            return Err("no cpu to sample on".to_owned());
        }
        let cpus = side.len();
        let said = format!(
            "{}{}{}",
            if self.kernel { "user and kernel" } else { "user" },
            if counted == cpus * COUNTERS { ", counters" } else if counted > 0 { ", some counters" } else { ", no counters" },
            if ops > 0 { ", ops" } else { "" }
        );
        let reader = |rings, callchain| Sampler::reader(rings, callchain);
        Ok(Opened { scheduling: reader(side, false), samples: rings.into_iter().map(|rings| reader(rings, self.kernel)).collect(), period: self.period, said })
    }
}

fn open_in(attr: &Attr, pid: i32, cpu: i32, group: i32) -> std::io::Result<OwnedFd> {
    // SAFETY: as in `open`.
    let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr as *const Attr, pid, cpu, group, FLAG_FD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a descriptor the call just returned, owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

impl Sampler {
    fn reader(rings: Vec<Ring>, callchain: bool) -> Self {
        Self { rings, scratch: Vec::new(), read: true, callchain, lost: 0 }
    }

    pub fn drain(&mut self, mut each: impl FnMut(Record<'_>)) {
        let mut scratch = std::mem::take(&mut self.scratch);
        for ring in &self.rings {
            let size = ring.pages * PAGE;
            // SAFETY: the mapping is a header page and then `size` data bytes.
            let data = unsafe { ring.base.add(PAGE) };
            // SAFETY: `data_head`, an aligned word of the header page, mapped while the ring is.
            let head = unsafe { ring.base.add(HEAD_AT).cast::<std::sync::atomic::AtomicU64>().as_ref() }
                .expect("the ring's page")
                .load(std::sync::atomic::Ordering::Acquire);
            // SAFETY: `data_tail`, likewise.
            let tail_word = unsafe { ring.base.add(TAIL_AT).cast::<std::sync::atomic::AtomicU64>().as_ref() }
                .expect("the ring's page");
            let mut tail = tail_word.load(std::sync::atomic::Ordering::Relaxed);
            while tail < head {
                let at = tail as usize & (size - 1);
                let mut header = [0u8; 8];
                for (i, byte) in header.iter_mut().enumerate() {
                    // SAFETY: the offset is masked into the `size` data bytes; the kernel
                    // leaves what is below `head` alone until `data_tail` passes it.
                    *byte = unsafe { data.add((at + i) & (size - 1)).read() };
                }
                let kind = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
                let misc = u16::from_le_bytes([header[4], header[5]]);
                let len = u16::from_le_bytes([header[6], header[7]]) as usize;
                if len < 8 {
                    tail = head;
                    break;
                }
                scratch.resize(len, 0);
                let first = (size - at).min(len);
                // SAFETY: the kernel publishes only whole records that fit the ring, so `len` is at
                // most `size`: `first` bytes lie from `at` and the rest from the start. `scratch`
                // holds `len`.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.add(at), scratch.as_mut_ptr(), first);
                    std::ptr::copy_nonoverlapping(data, scratch.as_mut_ptr().add(first), len - first);
                }
                tail += len as u64;
                let body = &scratch[8..];
                let word = |i: usize| body.get(i * 8..i * 8 + 8).map(|b| u64::from_le_bytes(b.try_into().expect("eight bytes")));
                match kind {
                    RECORD_SAMPLE => {
                        let (Some(event), Some(ip), Some(who), Some(time)) = (word(0), word(1), word(2), word(3)) else {
                            continue;
                        };
                        let tid = (who >> 32) as u32;
                        if event == ring.fault_id {
                            let (Some(address), Some(_)) = (word(4), word(5)) else {
                                continue;
                            };
                            each(Record::Fault { tid, time, address, ip });
                        } else if ring.ops.contains(&event) {
                            let size = word(5).unwrap_or(0) as u32 as usize;
                            let raw = body.get(5 * 8 + 4..5 * 8 + 4 + size).unwrap_or(&[]);
                            let mut regs = [0u64; 7];
                            for (at, value) in regs.iter_mut().enumerate() {
                                *value = raw.get(4 + at * 8..12 + at * 8).map_or(0, |bytes| u64::from_le_bytes(bytes.try_into().unwrap_or_default()));
                            }
                            each(Record::Op { pid: who as u32, tid, time, ip, regs });
                        } else {
                            let Some(cpu) = word(4) else {
                                continue;
                            };
                            let mut next = 5;
                            let mut counts = None;
                            if self.read {
                                let nr = word(next).unwrap_or(0) as usize;
                                if (1 + COUNTERS_LEAST..=1 + COUNTERS).contains(&nr) {
                                    let mut values = [0u64; COUNTERS];
                                    for (at, value) in values.iter_mut().enumerate().take(nr - 1) {
                                        *value = word(next + 3 + at * 2).unwrap_or(0);
                                    }
                                    counts = Some(values);
                                }
                                next += 1 + nr * 2;
                            }
                            let mut kernel: &[u64] = &[];
                            if self.callchain {
                                let nr = word(next).unwrap_or(0) as usize;
                                let from = (next + 1) * 8;
                                if let Some(bytes) = body.get(from..from + nr * 8) {
                                    // SAFETY: any eight bytes are a `u64`.
                                    let (unaligned, words, _) = unsafe { bytes.align_to::<u64>() };
                                    kernel = if unaligned.is_empty() { words } else { &[] };
                                }
                                next += 1 + nr;
                            }
                            let Some(abi) = word(next) else {
                                continue;
                            };
                            next += 1;
                            let mut raw = [0u64; 17];
                            if abi != 0 {
                                for value in &mut raw {
                                    *value = word(next).unwrap_or(0);
                                    next += 1;
                                }
                            }
                            let size = word(next).unwrap_or(0) as usize;
                            next += 1;
                            let bytes = body.get(next * 8..next * 8 + size).unwrap_or(&[]);
                            let used = if size == 0 {
                                0
                            } else {
                                (word(next + size / 8).unwrap_or(0) as usize).min(bytes.len())
                            };
                            let mut gpr = [0u64; 16];
                            let mut rip = ip;
                            for (value, &to) in raw.iter().zip(&REG_ORDER) {
                                if to == 16 {
                                    rip = *value;
                                } else {
                                    gpr[to] = *value;
                                }
                            }
                            if abi == 0 {
                                rip = 0;
                            }
                            let kernel = match kernel.iter().position(|&pc| pc < CONTEXT_MAX) {
                                Some(first) => &kernel[first..],
                                None => &[],
                            };
                            each(Record::Sample { tid, time, cpu: cpu as u32, gpr, rip, sp: gpr[4], stack: &bytes[..used], kernel, counts });
                        }
                    }
                    RECORD_SWITCH => {
                        let (Some(who), Some(time), Some(cpu)) = (word(0), word(1), word(2)) else {
                            continue;
                        };
                        each(Record::Switch {
                            tid: (who >> 32) as u32,
                            time,
                            cpu: cpu as u32,
                            out: misc & MISC_SWITCH_OUT != 0,
                            preempted: misc & MISC_SWITCH_OUT_PREEMPT != 0,
                        });
                    }
                    RECORD_EXIT => {
                        let (Some(who), Some(time), Some(cpu)) = (word(1), word(2), word(5)) else {
                            continue;
                        };
                        each(Record::Switch { tid: who as u32, time, cpu: cpu as u32, out: true, preempted: false });
                    }
                    RECORD_COMM => {
                        let name = body.get(8..).unwrap_or_default();
                        let name = &name[..name.iter().position(|&byte| byte == 0).unwrap_or(name.len())];
                        if let (Some(who), Ok(name)) = (word(0), std::str::from_utf8(name)) {
                            each(Record::Named { tid: (who >> 32) as u32, name });
                        }
                    }
                    RECORD_LOST => self.lost += word(1).unwrap_or(0),
                    _ => {}
                }
            }
            tail_word.store(tail, std::sync::atomic::Ordering::Release);
        }
        self.scratch = scratch;
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        for ring in &self.rings {
            // SAFETY: `map` made this mapping of `1 + pages` pages, and the ring goes with
            // the sampler.
            unsafe { libc::munmap(ring.base.cast(), (1 + ring.pages) * PAGE) };
        }
    }
}
