//! A slot goes FREE, ASKED, WRITING, DONE by compare-and-swap on a word that carries the
//! generation, so a late or stale signal writes nothing. After [`WAIT`] a slot still ASKED is
//! ABANDONED; one still WRITING after [`GRACE`] keeps its buffer mapped (leaked), since the kernel
//! may still be writing it. Every thread is asked, even one whose `SigBlk` holds the signal: a thread
//! still in the handler of the last collection blocks it until its sigreturn, and the signal waits
//! pending. One that has not answered by [`WAIT`] and still masks it is named as masking it.

use std::ffi::c_void;
use std::fmt::Write;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;
use std::time::Duration;

use libc::{c_int, siginfo_t, ucontext_t};

use super::unwind::{self, Copied, How, Objects};
use crate::{clock, fault, futex};

const SLOTS: usize = 1024;
pub const CAP: usize = 512 * 1024;
/// One remote iovec per page of stack, so a copy stops at the first unmapped page.
const STEP: usize = 4096;
const AREA: usize = CAP + STEP;
pub const WAIT: Duration = Duration::from_millis(100);
const GRACE: Duration = Duration::from_millis(10);

const FREE: u64 = 0;
const ASKED: u64 = 1;
const WRITING: u64 = 2;
const DONE: u64 = 3;
const ABANDONED: u64 = 4;

const fn word(generation: u64, state: u64) -> u64 {
    generation << 8 | state
}

/// A thread's integer registers in machine order (rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi,
/// r8..r15), and rip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    pub gpr: [u64; 16],
    pub rip: u64,
}

pub const RSP: usize = 4;
pub const RBP: usize = 5;

impl Registers {
    pub fn rsp(&self) -> u64 {
        self.gpr[RSP]
    }

    pub fn from_context(uc: &ucontext_t) -> Self {
        let gregs = &uc.uc_mcontext.gregs;
        Self {
            gpr: MACHINE.map(|i| gregs[i] as u64),
            rip: gregs[libc::REG_RIP as usize] as u64,
        }
    }
}

/// `gregs`' index of each register in machine order.
const MACHINE: [usize; 16] = [
    libc::REG_RAX as usize,
    libc::REG_RCX as usize,
    libc::REG_RDX as usize,
    libc::REG_RBX as usize,
    libc::REG_RSP as usize,
    libc::REG_RBP as usize,
    libc::REG_RSI as usize,
    libc::REG_RDI as usize,
    libc::REG_R8 as usize,
    libc::REG_R9 as usize,
    libc::REG_R10 as usize,
    libc::REG_R11 as usize,
    libc::REG_R12 as usize,
    libc::REG_R13 as usize,
    libc::REG_R14 as usize,
    libc::REG_R15 as usize,
];

struct Slot {
    state: AtomicU64,
    /// [`Registers`]' `gpr`, then `rip`; written by the handler holding the slot WRITING, read
    /// by the collector once it is DONE.
    registers: [AtomicU64; 17],
    len: AtomicUsize,
    buffer: AtomicUsize,
}

static TABLE: [Slot; SLOTS] = [const {
    Slot {
        state: AtomicU64::new(FREE),
        registers: [const { AtomicU64::new(0) }; 17],
        len: AtomicUsize::new(0),
        buffer: AtomicUsize::new(0),
    }
}; SLOTS];

static ANSWERED: AtomicU32 = AtomicU32::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static COLLECTING: Mutex<()> = Mutex::new(());
static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();

/// Installs the handler for [`fault::collect_signal`], once per process. The signal must have the
/// default disposition: one somebody else handles is refused, naming its handler.
pub fn install() -> Result<(), String> {
    INSTALLED
        .get_or_init(|| install_on(fault::collect_signal()).map_err(|e| e.to_string()))
        .clone()
}

#[derive(Debug, PartialEq, Eq)]
enum InstallError {
    Handled { sig: c_int, handler: usize },
    Failed { sig: c_int, errno: i32 },
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Handled { sig, handler } => write!(
                f,
                "signal {sig}, which the stack dumps ask threads with, already has a handler ({handler:#x})"
            ),
            Self::Failed { sig, errno } => write!(
                f,
                "installing the stack dumps' handler for signal {sig}: {}",
                std::io::Error::from_raw_os_error(errno)
            ),
        }
    }
}

fn install_on(sig: c_int) -> Result<(), InstallError> {
    // SAFETY: reading, then setting, the action of `sig`; the handler is async-signal-safe.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(sig, std::ptr::null(), &mut old);
        if old.sa_sigaction != libc::SIG_DFL {
            return Err(InstallError::Handled {
                sig,
                handler: old.sa_sigaction,
            });
        }
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_collect as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART | libc::SA_ONSTACK;
        libc::sigfillset(&mut action.sa_mask);
        if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
            return Err(InstallError::Failed {
                sig,
                errno: *libc::__errno_location(),
            });
        }
    }
    Ok(())
}

extern "C" fn on_collect(_: c_int, info: *mut siginfo_t, uc: *mut c_void) {
    if info.is_null() || uc.is_null() {
        return;
    }
    // SAFETY: the kernel's signal frame; errno is this thread's.
    unsafe {
        let errno = *libc::__errno_location();
        answer(&*info, &*(uc as *const ucontext_t));
        *libc::__errno_location() = errno;
    }
}

/// # Safety
/// The kernel's arguments to a `SA_SIGINFO` handler.
unsafe fn answer(info: &siginfo_t, uc: &ucontext_t) {
    // SAFETY: an `SI_QUEUE` siginfo carries a pid and a value.
    let (pid, value) = unsafe {
        if info.si_code != libc::SI_QUEUE || info.si_pid() != std::process::id() as i32 {
            return;
        }
        (info.si_pid(), info.si_value().sival_ptr as u64)
    };
    let (generation, index) = (value >> 16, (value & 0xffff) as usize);
    let Some(slot) = TABLE.get(index) else {
        return;
    };
    if slot
        .state
        .compare_exchange(
            word(generation, ASKED),
            word(generation, WRITING),
            Ordering::AcqRel,
            Ordering::Relaxed,
        )
        .is_err()
    {
        return;
    }
    let registers = Registers::from_context(uc);
    let words = registers.gpr.iter().chain([&registers.rip]);
    for (cell, &word) in slot.registers.iter().zip(words) {
        cell.store(word, Ordering::Relaxed);
    }
    let buffer = slot.buffer.load(Ordering::Relaxed);
    let remote = (buffer + CAP) as *mut libc::iovec;
    let (start, mut at, mut n) = (registers.rsp() as usize, registers.rsp() as usize, 0usize);
    let end = start.saturating_add(CAP);
    while at < end {
        let next = ((at / STEP + 1) * STEP).min(end);
        // SAFETY: the iovec page of this slot's area holds `CAP / STEP + 1` of them.
        unsafe {
            remote.add(n).write(libc::iovec {
                iov_base: at as *mut c_void,
                iov_len: next - at,
            })
        };
        n += 1;
        at = next;
    }
    let local = libc::iovec {
        iov_base: buffer as *mut c_void,
        iov_len: CAP,
    };
    // SAFETY: copies our own stack into the slot's buffer, stopping at an unmapped page.
    let read = unsafe { libc::process_vm_readv(pid, &local, 1, remote, n as libc::c_ulong, 0) };
    slot.len.store(read.max(0) as usize, Ordering::Relaxed);
    slot.state.store(word(generation, DONE), Ordering::Release);
    ANSWERED.fetch_add(1, Ordering::Release);
    futex::wake(&ANSWERED, 1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Answered,
    Masks,
    Late,
    Exited,
    NotAsked,
    Unsent(i32),
}

impl std::fmt::Display for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Answered => f.write_str("answered"),
            Self::Masks => f.write_str("masks the signal"),
            Self::Late => write!(f, "did not answer in {} ms", WAIT.as_millis()),
            Self::Exited => f.write_str("exited"),
            Self::NotAsked => f.write_str("not asked"),
            Self::Unsent(errno) => write!(f, "could not be signalled (errno {errno})"),
        }
    }
}

#[derive(Debug)]
pub struct Thread {
    pub tid: i32,
    pub name: String,
    pub state: State,
    pub registers: Registers,
    pub stack: Vec<u8>,
    pub cpus: Vec<usize>,
    /// What `/proc/self/task/<tid>/syscall` said once the collection ended, for a thread that did
    /// not answer: where a masked or silent thread is blocked. `None` for one that answered, or
    /// whose file could not be read or parsed.
    pub syscall: Option<Syscall>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Syscall {
    Running,
    Blocked {
        /// The system call number, `None` when the thread is blocked but not in a system call
        /// (the file says `-1`).
        nr: Option<u64>,
        sp: u64,
        pc: u64,
    },
}

/// Parses the text of `/proc/<pid>/task/<tid>/syscall`: `running`; `-1 SP PC`; or
/// `NR ARG0 .. ARG5 SP PC`, every number but `NR` in `0x` hex. `None` for anything else.
pub fn parse_syscall(text: &str) -> Option<Syscall> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    if fields == ["running"] {
        return Some(Syscall::Running);
    }
    if fields.len() != 3 && fields.len() != 9 {
        return None;
    }
    let hex = |f: &str| u64::from_str_radix(f.strip_prefix("0x")?, 16).ok();
    let nr = match fields[0].parse::<i64>().ok()? {
        -1 => None,
        n => Some(u64::try_from(n).ok()?),
    };
    if nr.is_none() != (fields.len() == 3) {
        return None;
    }
    Some(Syscall::Blocked {
        nr,
        sp: hex(fields[fields.len() - 2])?,
        pc: hex(fields[fields.len() - 1])?,
    })
}

const SYSCALL_NAMES: &[(i64, &str)] = &[
    (libc::SYS_futex, "futex"),
    (libc::SYS_epoll_wait, "epoll_wait"),
    (libc::SYS_epoll_pwait, "epoll_pwait"),
    (libc::SYS_poll, "poll"),
    (libc::SYS_ppoll, "ppoll"),
    (libc::SYS_read, "read"),
    (libc::SYS_nanosleep, "nanosleep"),
    (libc::SYS_clock_nanosleep, "clock_nanosleep"),
    (libc::SYS_ioctl, "ioctl"),
    (libc::SYS_rt_sigtimedwait, "rt_sigtimedwait"),
    (libc::SYS_io_uring_enter, "io_uring_enter"),
    (libc::SYS_select, "select"),
    (libc::SYS_pselect6, "pselect6"),
    (libc::SYS_wait4, "wait4"),
];

pub fn syscall_name(nr: u64) -> Option<&'static str> {
    SYSCALL_NAMES
        .iter()
        .find(|&&(n, _)| n as u64 == nr)
        .map(|&(_, name)| name)
}

pub fn describe(syscall: &Syscall, place: impl Fn(u64) -> String) -> String {
    match *syscall {
        Syscall::Running => "running".to_owned(),
        Syscall::Blocked { nr, sp, pc } => {
            let what = match nr {
                None => "not in a system call".to_owned(),
                Some(nr) => syscall_name(nr).map_or_else(|| format!("in syscall {nr}"), |n| format!("in {n}")),
            };
            format!("{what} at {} sp {sp:#x}", place(pc))
        }
    }
}

fn affinity(tid: i32) -> Vec<usize> {
    crate::sys::affinity(tid).map_or_else(|_| Vec::new(), |mask| {
        crate::cpu::CpuSet::from(mask).iter().collect()
    })
}

pub fn cpu_list(cpus: &[usize]) -> String {
    let mut out = String::new();
    let mut at = 0;
    while at < cpus.len() {
        let mut end = at;
        while end + 1 < cpus.len() && cpus[end + 1] == cpus[end] + 1 {
            end += 1;
        }
        if !out.is_empty() {
            out.push(',');
        }
        let _ = if end > at {
            write!(out, "{}-{}", cpus[at], cpus[end])
        } else {
            write!(out, "{}", cpus[at])
        };
        at = end + 1;
    }
    out
}

fn task(tid: i32, file: &str) -> Option<String> {
    std::fs::read_to_string(format!("/proc/self/task/{tid}/{file}")).ok()
}

fn masks(tid: i32, sig: c_int) -> Option<bool> {
    let status = task(tid, "status")?;
    let line = status.lines().find_map(|l| l.strip_prefix("SigBlk:"))?;
    let blocked = u64::from_str_radix(line.trim(), 16).ok()?;
    Some(blocked & 1 << (sig - 1) != 0)
}

#[repr(C)]
struct QueueInfo {
    signo: c_int,
    errno: c_int,
    code: c_int,
    _pad: c_int,
    pid: libc::pid_t,
    uid: libc::uid_t,
    value: u64,
    _rest: [u8; 128 - 32],
}

const _: () = assert!(size_of::<QueueInfo>() == size_of::<siginfo_t>());

fn send(pid: libc::pid_t, tid: i32, sig: c_int, value: u64) -> Result<(), i32> {
    let info = QueueInfo {
        signo: sig,
        errno: 0,
        code: libc::SI_QUEUE,
        _pad: 0,
        pid,
        uid: crate::sys::uid(),
        value,
        _rest: [0; 128 - 32],
    };
    // SAFETY: a queued signal to a thread of our own process.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_rt_tgsigqueueinfo,
            pid,
            tid,
            sig,
            &info as *const QueueInfo,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

fn wait_until(deadline: Duration, done: impl Fn() -> bool) {
    let at = clock::timespec(deadline);
    loop {
        let seen = ANSWERED.load(Ordering::Acquire);
        if done() || clock::monotonic() >= deadline {
            return;
        }
        futex::wait(&ANSWERED, seen, Some(&at));
    }
}

pub fn collect() -> Result<Vec<Thread>, String> {
    collect_within(WAIT)
}

fn collect_within(wait: Duration) -> Result<Vec<Thread>, String> {
    install()?;
    let _one = COLLECTING.lock().unwrap_or_else(|e| e.into_inner());
    let sig = fault::collect_signal();
    let generation = (GENERATION.fetch_add(1, Ordering::Relaxed) + 1) & ((1 << 48) - 1);
    let (pid, me) = (std::process::id() as i32, crate::thread::tid() as i32);
    let mut tids: Vec<i32> = std::fs::read_dir("/proc/self/task")
        .map_err(|e| format!("listing /proc/self/task: {e}"))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&tid| tid != me)
        .collect();
    tids.sort_unstable();
    let mut threads: Vec<Thread> = tids
        .iter()
        .map(|&tid| Thread {
            tid,
            name: task(tid, "comm").unwrap_or_default().trim_end().to_owned(),
            state: State::NotAsked,
            registers: Registers::default(),
            stack: Vec::new(),
            cpus: affinity(tid),
            syscall: None,
        })
        .collect();
    let free = (0..SLOTS).filter(|&s| TABLE[s].state.load(Ordering::Acquire) & 0xff != WRITING);
    let asked: Vec<(usize, usize)> = (0..threads.len()).zip(free).collect();
    if asked.is_empty() {
        return Ok(threads);
    }
    // SAFETY: a fresh private mapping, unmapped below area by area.
    let areas = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            asked.len() * AREA,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        )
    };
    if areas == libc::MAP_FAILED {
        return Err(format!(
            "mapping {} stack copies: {}",
            asked.len(),
            std::io::Error::last_os_error()
        ));
    }
    let area = |k: usize| areas as usize + k * AREA;
    for (k, &(i, slot)) in asked.iter().enumerate() {
        let s = &TABLE[slot];
        s.buffer.store(area(k), Ordering::Relaxed);
        s.len.store(0, Ordering::Relaxed);
        s.state.store(word(generation, ASKED), Ordering::Release);
        if let Err(errno) = send(pid, threads[i].tid, sig, generation << 16 | slot as u64) {
            s.state.store(FREE, Ordering::Release);
            threads[i].state = if errno == libc::ESRCH {
                State::Exited
            } else {
                State::Unsent(errno)
            };
        }
    }
    let state = |slot: usize| TABLE[slot].state.load(Ordering::Acquire);
    let deadline = clock::monotonic() + wait;
    wait_until(deadline, || {
        asked.iter().all(|&(_, s)| {
            state(s) != word(generation, ASKED) && state(s) != word(generation, WRITING)
        })
    });
    for &(_, slot) in &asked {
        let _ = TABLE[slot].state.compare_exchange(
            word(generation, ASKED),
            word(generation, ABANDONED),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
    wait_until(deadline + GRACE, || {
        asked
            .iter()
            .all(|&(_, s)| state(s) != word(generation, WRITING))
    });
    for (k, &(i, slot)) in asked.iter().enumerate() {
        let thread = &mut threads[i];
        let now = state(slot);
        if now == word(generation, DONE) {
            let s = &TABLE[slot];
            let word = |i: usize| s.registers[i].load(Ordering::Relaxed);
            thread.registers = Registers {
                gpr: std::array::from_fn(word),
                rip: word(16),
            };
            // SAFETY: DONE: the handler wrote `len` bytes of our area, and is gone.
            unsafe {
                thread.stack =
                    std::slice::from_raw_parts(area(k) as *const u8, s.len.load(Ordering::Relaxed))
                        .to_vec();
            }
            thread.state = State::Answered;
        } else if now != FREE {
            // One still WRITING is in the handler, whose mask holds every signal: only a silent one masks.
            thread.state = match masks(thread.tid, sig) {
                None => State::Exited,
                Some(true) if now == word(generation, ABANDONED) => State::Masks,
                Some(_) => State::Late,
            };
            // Read here, by the collector: the handler never could for a thread that masks it. One
            // still WRITING is inside our handler, so where it is says nothing about it.
            if thread.state != State::Exited && now != word(generation, WRITING) {
                thread.syscall = task(thread.tid, "syscall").and_then(|t| parse_syscall(&t));
            }
        }
        if now != word(generation, WRITING) {
            // SAFETY: our area, which no handler writes any more. A WRITING one is leaked: the
            // kernel may still be copying into it.
            unsafe { libc::munmap(area(k) as *mut c_void, AREA) };
        }
    }
    Ok(threads)
}

/// ```text
/// PengVIn: stacks of N threads, signal S, T ms[, TAG]
///   thread TID "comm" class CLASS|? [cpus LIST] STATE
///     #0  object+0xoffset [(symbol)] [(frame pointer)]
///     stack cut | no unwind data | callback table
/// ```
/// `STATE` is `answered`, `exited`, or `masks the signal` / `did not answer in 100 ms`, which then
/// carry where the thread is, read from `/proc/self/task/TID/syscall` (see [`describe`]):
/// ```text
///   thread 7 "threaded-ml" class ? cpus 0-15 masks the signal, in epoll_wait at libc.so.6+0x1337f4 sp 0x7ffe0a10
///   thread 8 "worker" class ? cpus 2,4-5 did not answer in 100 ms, running
/// ```
pub fn dump(tag: Option<&str>) {
    eprint!("{}", report(tag));
}

pub fn report(tag: Option<&str>) -> String {
    let start = clock::monotonic();
    let threads = match collect() {
        Ok(threads) => threads,
        Err(e) => return format!("PengVIn: no stacks: {e}\n"),
    };
    let took = clock::monotonic().saturating_sub(start).as_millis();
    let objects = Objects::load();
    let mut out = format!(
        "PengVIn: stacks of {} threads, signal {}, {took} ms{}\n",
        threads.len(),
        fault::collect_signal(),
        tag.map(|t| format!(", {t}")).unwrap_or_default()
    );
    for t in &threads {
        let class = crate::thread::info(t.tid as u32).map_or("?", |i| i.class.name());
        let cpus = if t.cpus.is_empty() {
            String::new()
        } else {
            format!(" cpus {}", cpu_list(&t.cpus))
        };
        let mut state = t.state.to_string();
        if let Some(syscall) = &t.syscall {
            let _ = write!(state, ", {}", describe(syscall, |pc| objects.name(pc, pc)));
        }
        let _ = writeln!(out, "  thread {} \"{}\" class {class}{cpus} {state}", t.tid, t.name);
        if t.state != State::Answered {
            continue;
        }
        let stack = Copied {
            base: t.registers.rsp(),
            bytes: &t.stack,
        };
        let walk = unwind::walk(t.registers, &stack, &objects);
        for (i, f) in walk.frames.iter().enumerate() {
            let lookup = if i == 0 { f.pc } else { f.pc.wrapping_sub(1) };
            let how = if f.how == How::FramePointer {
                " (frame pointer)"
            } else {
                ""
            };
            let _ = writeln!(out, "    #{i:<3}{}{how}", objects.name(f.pc, lookup));
        }
        if let Some(why) = walk.end {
            let _ = writeln!(out, "    {why}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, mpsc};
    use std::thread;

    use super::*;
    use crate::wait::tests::asleep;
    use crate::wait::{Event, Waitable};

    fn tid() -> i32 {
        crate::thread::tid() as i32
    }

    #[test]
    fn collections_do_not_end_a_timed_wait_early() {
        const TIMEOUT: Duration = Duration::from_millis(50);
        install().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let never = Arc::new(Event::new(false, false));
        let (tx, rx) = mpsc::channel();
        let waiter = {
            let (stop, never) = (stop.clone(), never.clone());
            thread::spawn(move || {
                tx.send(tid()).unwrap();
                while !stop.load(Ordering::Acquire) {
                    let start = clock::monotonic();
                    assert!(!never.wait(Some(TIMEOUT)));
                    let took = clock::monotonic().saturating_sub(start);
                    assert!(took >= TIMEOUT, "ended after {took:?}");
                }
            })
        };
        let tid = rx.recv().unwrap();
        for _ in 0..3 {
            asleep(tid as u32, never.word());
            let threads = collect().unwrap();
            let t = threads.iter().find(|t| t.tid == tid).unwrap();
            assert_eq!(t.state, State::Answered, "the signal reached the thread");
        }
        stop.store(true, Ordering::Release);
        waiter.join().unwrap();
    }
}
