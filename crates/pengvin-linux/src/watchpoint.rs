
use std::fmt;
use std::fs;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd};
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use libc::{SIGTRAP, c_int, c_long, siginfo_t, ucontext_t};

use crate::fault::{self, Order};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Kind {
    Read = 1,
    Write = 2,
    ReadWrite = 3,
    Execute = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Width {
    One = 1,
    Two = 2,
    Four = 4,
    Eight = 8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Regs {
    pub rax: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rbx: u64,
    pub rsp: u64,
    pub rbp: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
    pub xmm: [[u8; 16]; 16],
    pub has_xmm: bool,
}

impl Regs {
    pub fn gpr(&self, idx: u8) -> u64 {
        match idx & 15 {
            0 => self.rax,
            1 => self.rcx,
            2 => self.rdx,
            3 => self.rbx,
            4 => self.rsp,
            5 => self.rbp,
            6 => self.rsi,
            7 => self.rdi,
            8 => self.r8,
            9 => self.r9,
            10 => self.r10,
            11 => self.r11,
            12 => self.r12,
            13 => self.r13,
            14 => self.r14,
            _ => self.r15,
        }
    }

    pub fn gpr_name(idx: u8, bytes: u8) -> &'static str {
        const N64: [&str; 16] = [
            "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11",
            "r12", "r13", "r14", "r15",
        ];
        const N32: [&str; 16] = [
            "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "r8d", "r9d", "r10d", "r11d",
            "r12d", "r13d", "r14d", "r15d",
        ];
        const N16: [&str; 16] = [
            "ax", "cx", "dx", "bx", "sp", "bp", "si", "di", "r8w", "r9w", "r10w", "r11w", "r12w",
            "r13w", "r14w", "r15w",
        ];
        const N8: [&str; 16] = [
            "al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil", "r8b", "r9b", "r10b", "r11b",
            "r12b", "r13b", "r14b", "r15b",
        ];
        let i = (idx & 15) as usize;
        match bytes {
            1 => N8[i],
            2 => N16[i],
            4 => N32[i],
            _ => N64[i],
        }
    }

    pub fn xmm_name(idx: u8) -> &'static str {
        const XMM: [&str; 16] = [
            "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9",
            "xmm10", "xmm11", "xmm12", "xmm13", "xmm14", "xmm15",
        ];
        XMM[(idx & 15) as usize]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub address: u64,
    pub kind: Kind,
    pub width: Width,
    pub tid: i32,
    /// Thread registers at the trap (`rip` is the instruction after a data store, or the
    /// instruction itself for an execute breakpoint).
    pub regs: Regs,
    /// Up to 16 instruction bytes immediately before `regs.rip`, read through [`fault::read`].
    pub prev_bytes: [u8; 16],
    /// Number of valid bytes at the end of `prev_bytes` (`prev_bytes[..prev_len]` ends at `rip`).
    pub prev_len: u8,
    /// 8-byte value at `address` after a data trap, read through [`fault::read`].
    pub watched_value: Option<u64>,
}

/// Must take no locks and allocate nothing.
pub type OnHit = fn(&Hit);

pub struct WatchGuard {
    slot: usize,
    generation: u32,
    fds: Vec<OwnedFd>,
    armed: usize,
    failed: usize,
}

impl WatchGuard {
    pub fn armed_threads(&self) -> usize {
        self.armed
    }

    pub fn failed_threads(&self) -> usize {
        self.failed
    }

    pub fn leak(self) {
        let _armed = std::mem::ManuallyDrop::new(self);
    }
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        // Close the perf fds first so the kernel removes the hardware breakpoint before clearing
        // the callback slot; any late in-flight TRAP_PERF still carries WATCHPOINT_MAGIC and is
        // swallowed safely in `on_trap`.
        self.fds.clear();
        let _guard = SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &SLOTS[self.slot];
        if slot.generation.load(Ordering::Acquire) == self.generation {
            slot.callback.store(0, Ordering::Release);
            slot.token.store(0, Ordering::Release);
        }
    }
}


const PERF_TYPE_BREAKPOINT: u32 = 5;
const PERF_ATTR_SIZE_VER7: u32 = 128;
const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 1 << 3;

// Bit positions inside `perf_event_attr` bitfield word (offset 40):
const ATTR_INHERIT: u64 = 1 << 1;
const ATTR_EXCLUDE_KERNEL: u64 = 1 << 5;
const ATTR_EXCLUDE_HV: u64 = 1 << 6;
const ATTR_REMOVE_ON_EXEC: u64 = 1 << 36;
const ATTR_SIGTRAP: u64 = 1 << 37;

/// `TRAP_PERF` (`<asm-generic/siginfo.h>`).
const TRAP_PERF: c_int = 6;
/// `EFLAGS.RF` (Resume Flag): lets a code breakpoint resume past the trapped instruction.
const EFLAGS_RF: i64 = 1 << 16;

/// High 32 bits of `sig_data` identifying our own `perf_event_open` watchpoints (`"WPNT"`).
const WATCHPOINT_MAGIC: u64 = 0x5750_4e54_0000_0000;
const WATCHPOINT_MAGIC_MASK: u64 = 0xffff_ffff_0000_0000;

/// Exact layout of `struct perf_event_attr` up to `PERF_ATTR_SIZE_VER7` (128 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct PerfEventAttr {
    type_: u32,
    size: u32,
    config: u64,
    sample_period: u64,
    sample_type: u64,
    read_format: u64,
    flags: u64,
    wakeup_events: u32,
    bp_type: u32,
    bp_addr: u64,
    bp_len: u64,
    branch_sample_type: u64,
    sample_regs_user: u64,
    sample_stack_user: u32,
    clockid: i32,
    sample_regs_intr: u64,
    aux_watermark: u32,
    sample_max_stack: u16,
    reserved_2: u16,
    aux_sample_size: u32,
    aux_action: u32,
    sig_data: u64,
}

const _: () = assert!(std::mem::size_of::<PerfEventAttr>() == PERF_ATTR_SIZE_VER7 as usize);

impl Default for PerfEventAttr {
    fn default() -> Self {
        // SAFETY: `PerfEventAttr` is a plain C struct where all-zero is valid.
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
struct SigInfoPerf {
    si_signo: c_int,
    si_errno: c_int,
    si_code: c_int,
    _pad: c_int,
    si_addr: *const libc::c_void,
    si_perf_data: libc::c_ulong,
    si_perf_type: u32,
    si_perf_flags: u32,
}

const MAX_SLOTS: usize = 8;

struct Slot {
    token: AtomicU64,
    address: AtomicU64,
    kind: AtomicU32,
    width: AtomicU32,
    generation: AtomicU32,
    callback: AtomicUsize,
}

impl Slot {
    const fn empty() -> Self {
        Self {
            token: AtomicU64::new(0),
            address: AtomicU64::new(0),
            kind: AtomicU32::new(0),
            width: AtomicU32::new(0),
            generation: AtomicU32::new(0),
            callback: AtomicUsize::new(0),
        }
    }
}

static SLOTS: [Slot; MAX_SLOTS] = [const { Slot::empty() }; MAX_SLOTS];
static NEXT_GEN: AtomicU32 = AtomicU32::new(1);
static SLOT_LOCK: Mutex<()> = Mutex::new(());

fn perf_event_open(attr: &PerfEventAttr, tid: i32) -> Result<OwnedFd, io::Error> {
    // SAFETY: `perf_event_open` reads `attr` for `attr.size` bytes and returns a new fd or -1.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_perf_event_open,
            attr as *const PerfEventAttr,
            tid as libc::pid_t,
            -1 as c_int,
            -1 as c_int,
            PERF_FLAG_FD_CLOEXEC,
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `perf_event_open` returned a valid owned file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(rc as c_int) })
    }
}

fn is_perf_permission_denied(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM))
}

pub fn probe_access() -> Result<(), io::Error> {
    let mut probe_word: u32 = 0;
    let mut attr = build_attr(&raw mut probe_word as u64, Kind::Write, Width::Four, 0);
    // Bit 0 (`disabled`) prevents the probe from firing before the fd is immediately closed.
    attr.flags |= 1;
    perf_event_open(&attr, 0).map(|_fd| ())
}

/// For tests that arm real hardware watchpoints: probes `perf_event_open` once and returns `true`
/// (printing one line naming the refusal) if the host refuses it with `EACCES` or `EPERM`. Any
/// other error still panics so real regressions fail the test.
pub fn skip_if_perf_event_denied(test_name: &str) -> bool {
    match probe_access() {
        Ok(()) => false,
        Err(err) if is_perf_permission_denied(&err) => {
            eprintln!("skipped {test_name}: perf_event_open refused ({err})");
            true
        }
        Err(err) => panic!("perf_event_open probe in {test_name} failed: {err}"),
    }
}

fn current_tid() -> i32 {
    crate::sys::tid() as i32
}

fn process_tids() -> Vec<i32> {
    let mut tids = Vec::new();
    if let Ok(entries) = fs::read_dir("/proc/self/task") {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string()
                && let Ok(tid) = name.parse::<i32>()
            {
                tids.push(tid);
            }
        }
    }
    if tids.is_empty() {
        tids.push(current_tid());
    }
    tids
}

fn build_attr(address: u64, kind: Kind, width: Width, token: u64) -> PerfEventAttr {
    PerfEventAttr {
        type_: PERF_TYPE_BREAKPOINT,
        size: PERF_ATTR_SIZE_VER7,
        sample_period: 1,
        flags: ATTR_INHERIT
            | ATTR_EXCLUDE_KERNEL
            | ATTR_EXCLUDE_HV
            | ATTR_REMOVE_ON_EXEC
            | ATTR_SIGTRAP,
        bp_type: kind as u32,
        bp_addr: address,
        // Linux x86-64 `hw_breakpoint_arch_parse` requires `sizeof(long)` for execute breakpoints.
        bp_len: match kind {
            Kind::Execute => std::mem::size_of::<c_long>() as u64,
            _ => width as u64,
        },
        sig_data: token,
        ..Default::default()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Invalid {
    Null,
    Misaligned { address: u64, width: u64 },
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::Null => f.write_str("watchpoint address is null"),
            Self::Misaligned { address, width } => write!(
                f,
                "watchpoint address {address:#x} is not {width}-byte aligned"
            ),
        }
    }
}

fn validate(address: u64, kind: Kind, width: Width) -> Result<(), Invalid> {
    if address == 0 {
        return Err(Invalid::Null);
    }
    if !matches!(kind, Kind::Execute) && !address.is_multiple_of(width as u64) {
        return Err(Invalid::Misaligned {
            address,
            width: width as u64,
        });
    }
    Ok(())
}

fn claim_slot(
    address: u64,
    kind: Kind,
    width: Width,
    on_hit: OnHit,
) -> Result<(usize, u32, u64), String> {
    let _guard = SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (idx, slot) in SLOTS.iter().enumerate() {
        if slot.token.load(Ordering::Acquire) == 0 {
            let generation = NEXT_GEN.fetch_add(1, Ordering::Relaxed) & 0x00ff_ffff;
            let generation = if generation == 0 { 1 } else { generation };
            let token = WATCHPOINT_MAGIC | ((u64::from(generation) << 8) | idx as u64);
            slot.address.store(address, Ordering::Relaxed);
            slot.kind.store(kind as u32, Ordering::Relaxed);
            slot.width.store(width as u32, Ordering::Relaxed);
            slot.generation.store(generation, Ordering::Relaxed);
            slot.callback.store(on_hit as usize, Ordering::Relaxed);
            slot.token.store(token, Ordering::Release);
            return Ok((idx, generation, token));
        }
    }
    Err(format!("all {MAX_SLOTS} watchpoint slots are in use"))
}

fn release_slot(slot_idx: usize, generation: u32) {
    let _guard = SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &SLOTS[slot_idx];
    if slot.generation.load(Ordering::Acquire) == generation {
        slot.callback.store(0, Ordering::Release);
        slot.token.store(0, Ordering::Release);
    }
}

pub fn watch_process(
    address: u64,
    kind: Kind,
    width: Width,
    on_hit: OnHit,
) -> Result<WatchGuard, String> {
    validate(address, kind, width).map_err(|e| e.to_string())?;
    fault::register(Order::Watches, &[SIGTRAP], on_trap)?;
    let (slot, generation, token) = claim_slot(address, kind, width, on_hit)?;
    let attr = build_attr(address, kind, width, token);

    let mut fds = Vec::new();
    let mut armed = 0usize;
    let mut failed = 0usize;
    let mut first_err: Option<io::Error> = None;

    for tid in process_tids() {
        match perf_event_open(&attr, tid) {
            Ok(fd) => {
                fds.push(fd);
                armed += 1;
            }
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => {
            }
            Err(e) => {
                failed += 1;
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    if armed == 0 {
        release_slot(slot, generation);
        let detail = first_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "no threads armed".into());
        return Err(format!(
            "perf_event_open breakpoint at {address:#x} ({kind:?}, {} bytes): {detail}",
            width as u64
        ));
    }

    Ok(WatchGuard {
        slot,
        generation,
        fds,
        armed,
        failed,
    })
}

pub fn watch_thread(
    tid: i32,
    address: u64,
    kind: Kind,
    width: Width,
    on_hit: OnHit,
) -> Result<WatchGuard, String> {
    validate(address, kind, width).map_err(|e| e.to_string())?;
    fault::register(Order::Watches, &[SIGTRAP], on_trap)?;
    let (slot, generation, token) = claim_slot(address, kind, width, on_hit)?;
    let attr = build_attr(address, kind, width, token);

    match perf_event_open(&attr, tid) {
        Ok(fd) => Ok(WatchGuard {
            slot,
            generation,
            fds: vec![fd],
            armed: 1,
            failed: 0,
        }),
        Err(e) => {
            release_slot(slot, generation);
            Err(format!(
                "perf_event_open breakpoint at {address:#x} ({kind:?}, {} bytes, tid {tid}): {e}",
                width as u64
            ))
        }
    }
}

fn kind_from_u32(v: u32) -> Kind {
    match v {
        1 => Kind::Read,
        2 => Kind::Write,
        3 => Kind::ReadWrite,
        _ => Kind::Execute,
    }
}

fn width_from_u32(v: u32) -> Width {
    match v {
        1 => Width::One,
        2 => Width::Two,
        4 => Width::Four,
        _ => Width::Eight,
    }
}

#[cfg(target_arch = "x86_64")]
fn capture_regs(uc: &ucontext_t, regs: &mut Regs) {
    let g = &uc.uc_mcontext.gregs;
    regs.rax = g[libc::REG_RAX as usize] as u64;
    regs.rcx = g[libc::REG_RCX as usize] as u64;
    regs.rdx = g[libc::REG_RDX as usize] as u64;
    regs.rbx = g[libc::REG_RBX as usize] as u64;
    regs.rsp = g[libc::REG_RSP as usize] as u64;
    regs.rbp = g[libc::REG_RBP as usize] as u64;
    regs.rsi = g[libc::REG_RSI as usize] as u64;
    regs.rdi = g[libc::REG_RDI as usize] as u64;
    regs.r8 = g[libc::REG_R8 as usize] as u64;
    regs.r9 = g[libc::REG_R9 as usize] as u64;
    regs.r10 = g[libc::REG_R10 as usize] as u64;
    regs.r11 = g[libc::REG_R11 as usize] as u64;
    regs.r12 = g[libc::REG_R12 as usize] as u64;
    regs.r13 = g[libc::REG_R13 as usize] as u64;
    regs.r14 = g[libc::REG_R14 as usize] as u64;
    regs.r15 = g[libc::REG_R15 as usize] as u64;
    regs.rip = g[libc::REG_RIP as usize] as u64;
    regs.rflags = g[libc::REG_EFL as usize] as u64;
    let fpregs = uc.uc_mcontext.fpregs;
    if !fpregs.is_null() {
        // SAFETY: `uc.uc_mcontext.fpregs` points to the kernel's `_libc_fpstate` with `_xmm: [_libc_xmmreg; 16]`.
        let fp = unsafe { &*fpregs };
        for (dst, src) in regs.xmm.iter_mut().zip(fp._xmm.iter()) {
            for (k, word) in src.element.iter().enumerate() {
                dst[k * 4..(k + 1) * 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        regs.has_xmm = true;
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn capture_regs(_uc: &ucontext_t, _regs: &mut Regs) {}

/// Async-signal-safe: no locks, no heap allocations.
unsafe fn on_trap(sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    if sig != SIGTRAP || info.si_code != TRAP_PERF {
        return false;
    }
    // SAFETY: `siginfo_t` has the `SigInfoPerf` prefix when `si_code == TRAP_PERF`.
    let perf = unsafe { &*(info as *const siginfo_t as *const SigInfoPerf) };
    let data = perf.si_perf_data;
    if perf.si_perf_type != PERF_TYPE_BREAKPOINT
        || (data & WATCHPOINT_MAGIC_MASK) != WATCHPOINT_MAGIC
    {
        return false;
    }

    let slot_idx = (data & 0xff) as usize;
    if slot_idx >= MAX_SLOTS {
        return true;
    }
    let slot = &SLOTS[slot_idx];
    if slot.token.load(Ordering::Acquire) != data {
        return true;
    }
    let cb = slot.callback.load(Ordering::Acquire);
    if cb == 0 {
        return true;
    }

    let address = slot.address.load(Ordering::Relaxed);
    let kind = kind_from_u32(slot.kind.load(Ordering::Relaxed));
    let width = width_from_u32(slot.width.load(Ordering::Relaxed));

    let mut hit = Hit {
        address,
        kind,
        width,
        tid: current_tid(),
        regs: Regs::default(),
        prev_bytes: [0u8; 16],
        prev_len: 0,
        watched_value: None,
    };
    capture_regs(uc, &mut hit.regs);

    #[cfg(target_arch = "x86_64")]
    if matches!(kind, Kind::Execute) {
        // Set EFLAGS.RF so the instruction at `rip` executes once without re-triggering.
        uc.uc_mcontext.gregs[libc::REG_EFL as usize] |= EFLAGS_RF;
    }

    // Read up to 16 bytes immediately preceding `rip`, clamped to the same 4 KiB page if a
    // preceding page is unmapped.
    for len in [16usize, 15, 12, 8, 4, 2, 1] {
        if let Some(start) = (hit.regs.rip as usize).checked_sub(len)
            && fault::read(start, &mut hit.prev_bytes[..len])
        {
            hit.prev_len = len as u8;
            break;
        }
    }
    if hit.prev_len == 0 && hit.regs.rip > 0 {
        let mut buf = [0u8; 16];
        let mut got = 0usize;
        for back in 1..=16usize {
            let Some(at) = (hit.regs.rip as usize).checked_sub(back) else {
                break;
            };
            let mut b = [0u8; 1];
            if !fault::read(at, &mut b) {
                break;
            }
            buf[16 - back] = b[0];
            got = back;
        }
        if got > 0 {
            hit.prev_bytes[..got].copy_from_slice(&buf[16 - got..]);
            hit.prev_len = got as u8;
        }
    }

    if !matches!(kind, Kind::Execute) {
        let mut raw = [0u8; 8];
        hit.watched_value =
            fault::read(address as usize, &mut raw).then(|| u64::from_le_bytes(raw));
    }

    // SAFETY: `cb` was stored from an `OnHit` function pointer in `claim_slot`.
    let f: OnHit = unsafe { std::mem::transmute(cb) };
    f(&hit);
    true
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteSource {
    Gpr { name: &'static str, value: u64 },
    Xmm { name: &'static str, bytes: [u8; 16] },
    Imm(i64),
    Memory(&'static str),
}

impl fmt::Display for WriteSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Gpr { name, value } => write!(f, "{name}={value:#x}"),
            Self::Xmm { name, bytes } => {
                let lo = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
                let hi = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
                let f0 = f32::from_le_bytes(bytes[0..4].try_into().unwrap());
                write!(f, "{name}={hi:016x}_{lo:016x} (f32[0]={f0})")
            }
            Self::Imm(v) => write!(f, "imm={v:#x}"),
            Self::Memory(src) => write!(f, "{src}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreSite {
    pub insn_addr: u64,
    pub bytes: [u8; 15],
    pub len: u8,
    pub mnemonic: &'static str,
    pub source: WriteSource,
    pub effective_addr: Option<u64>,
}

impl fmt::Display for StoreSite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} from {} at {:#x} [",
            self.mnemonic, self.source, self.insn_addr
        )?;
        for (i, b) in self.bytes[..self.len as usize].iter().enumerate() {
            if i > 0 {
                write!(f, " ")?;
            }
            write!(f, "{b:02x}")?;
        }
        write!(f, "]")
    }
}

#[derive(Clone, Copy)]
struct DecodedModRm {
    len: usize,
    reg_low: u8,
    has_memory: bool,
    effective_addr: Option<u64>,
}

fn decode_modrm(
    code: &[u8],
    at: usize,
    rex_b: bool,
    rex_x: bool,
    regs: &Regs,
    next_rip: u64,
) -> Option<DecodedModRm> {
    let modrm = *code.get(at)?;
    let md = modrm >> 6;
    let reg_low = (modrm >> 3) & 7;
    let rm = modrm & 7;
    if md == 3 {
        return Some(DecodedModRm {
            len: 1,
            reg_low,
            has_memory: false,
            effective_addr: None,
        });
    }
    let mut pos = at + 1;
    let mut base_val: Option<u64> = None;
    let mut index_val: u64 = 0;
    let mut rip_rel = false;
    let disp_size: usize;

    if rm == 4 {
        let sib = *code.get(pos)?;
        pos += 1;
        let scale = 1u64 << (sib >> 6);
        let index = ((sib >> 3) & 7) | (u8::from(rex_x) << 3);
        let base_low = sib & 7;
        let base = base_low | (u8::from(rex_b) << 3);
        if index != 4 {
            index_val = regs.gpr(index).wrapping_mul(scale);
        }
        if md == 0 && base_low == 5 {
            disp_size = 4;
            base_val = Some(0);
        } else {
            disp_size = match md {
                0 => 0,
                1 => 1,
                _ => 4,
            };
            base_val = Some(regs.gpr(base));
        }
    } else if md == 0 && rm == 5 {
        disp_size = 4;
        rip_rel = true;
    } else {
        disp_size = match md {
            0 => 0,
            1 => 1,
            _ => 4,
        };
        let base = rm | (u8::from(rex_b) << 3);
        base_val = Some(regs.gpr(base));
    }

    let disp: i64 = match disp_size {
        0 => 0,
        1 => i64::from(*code.get(pos)? as i8),
        4 => {
            let bytes: [u8; 4] = code.get(pos..pos + 4)?.try_into().ok()?;
            i64::from(i32::from_le_bytes(bytes))
        }
        _ => return None,
    };
    pos += disp_size;

    let ea = if rip_rel {
        Some(next_rip.wrapping_add_signed(disp))
    } else {
        base_val.map(|b| b.wrapping_add(index_val).wrapping_add_signed(disp))
    };

    Some(DecodedModRm {
        len: pos - at,
        reg_low,
        has_memory: true,
        effective_addr: ea,
    })
}

fn read_imm(code: &[u8], at: usize, size: usize) -> Option<i64> {
    match size {
        1 => Some(i64::from(*code.get(at)? as i8)),
        2 => {
            let b: [u8; 2] = code.get(at..at + 2)?.try_into().ok()?;
            Some(i64::from(i16::from_le_bytes(b)))
        }
        4 => {
            let b: [u8; 4] = code.get(at..at + 4)?.try_into().ok()?;
            Some(i64::from(i32::from_le_bytes(b)))
        }
        _ => None,
    }
}

fn mask_gpr(val: u64, width: u8) -> u64 {
    match width {
        1 => val & 0xff,
        2 => val & 0xffff,
        4 => val & 0xffff_ffff,
        _ => val,
    }
}

fn decode_store_candidate(code: &[u8], next_rip: u64, regs: &Regs) -> Option<StoreSite> {
    let total = code.len();
    if total == 0 || total > 15 {
        return None;
    }

    let mut pos = 0usize;
    let mut p66 = false;
    let mut pf2 = false;
    let mut pf3 = false;
    let mut seg_override = false;

    while pos < total {
        match code[pos] {
            0x66 => p66 = true,
            0xF2 => pf2 = true,
            0xF3 => pf3 = true,
            0xF0 | 0x67 => {}
            0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 => seg_override = true,
            _ => break,
        }
        pos += 1;
    }

    if pos < total && (code[pos] == 0xC5 || code[pos] == 0xC4) {
        let (rex_r, rex_x, rex_b, map, pp, op_pos) = if code[pos] == 0xC5 {
            let b1 = *code.get(pos + 1)?;
            ((b1 & 0x80) == 0, false, false, 1u8, b1 & 3, pos + 2)
        } else {
            let b1 = *code.get(pos + 1)?;
            let b2 = *code.get(pos + 2)?;
            (
                (b1 & 0x80) == 0,
                (b1 & 0x40) == 0,
                (b1 & 0x20) == 0,
                b1 & 0x1f,
                b2 & 3,
                pos + 3,
            )
        };
        let op = *code.get(op_pos)?;
        let mnemonic = match (map, pp, op) {
            (1, 0, 0x11) => "vmovups",
            (1, 1, 0x11) => "vmovupd",
            (1, 2, 0x11) => "vmovss",
            (1, 3, 0x11) => "vmovsd",
            (1, 0, 0x29) => "vmovaps",
            (1, 1, 0x29) => "vmovapd",
            (1, 0, 0x2B) => "vmovntps",
            (1, 1, 0x2B) => "vmovntpd",
            (1, 1, 0x7E) => "vmovd",
            (1, 1, 0x7F) => "vmovdqa",
            (1, 2, 0x7F) => "vmovdqu",
            (1, 1, 0xD6) => "vmovq",
            (1, 1, 0xE7) => "vmovntdq",
            _ => return None,
        };
        let m = decode_modrm(code, op_pos + 1, rex_b, rex_x, regs, next_rip)?;
        if !m.has_memory || op_pos + 1 + m.len != total {
            return None;
        }
        let reg = m.reg_low | (u8::from(rex_r) << 3);
        let mut bytes = [0u8; 15];
        bytes[..total].copy_from_slice(code);
        return Some(StoreSite {
            insn_addr: next_rip - total as u64,
            bytes,
            len: total as u8,
            mnemonic,
            source: WriteSource::Xmm {
                name: Regs::xmm_name(reg),
                bytes: regs.xmm[reg as usize],
            },
            effective_addr: if seg_override { None } else { m.effective_addr },
        });
    }

    let mut rex_w = false;
    let mut rex_r = false;
    let mut rex_x = false;
    let mut rex_b = false;
    if pos < total && (code[pos] & 0xF0) == 0x40 {
        let rex = code[pos];
        rex_w = (rex & 8) != 0;
        rex_r = (rex & 4) != 0;
        rex_x = (rex & 2) != 0;
        rex_b = (rex & 1) != 0;
        pos += 1;
    }

    let op = *code.get(pos)?;
    pos += 1;
    let op_width: u8 = if rex_w {
        8
    } else if p66 {
        2
    } else {
        4
    };

    let make_site = |mnemonic: &'static str, source: WriteSource, ea: Option<u64>| {
        let mut bytes = [0u8; 15];
        bytes[..total].copy_from_slice(code);
        StoreSite {
            insn_addr: next_rip - total as u64,
            bytes,
            len: total as u8,
            mnemonic,
            source,
            effective_addr: if seg_override { None } else { ea },
        }
    };

    if op == 0x0F {
        let op2 = *code.get(pos)?;
        pos += 1;
        let m = decode_modrm(code, pos, rex_b, rex_x, regs, next_rip)?;
        if !m.has_memory || pos + m.len != total {
            return None;
        }
        let reg = m.reg_low | (u8::from(rex_r) << 3);
        let gpr_source = |w: u8| WriteSource::Gpr {
            name: Regs::gpr_name(reg, w),
            value: mask_gpr(regs.gpr(reg), w),
        };
        let xmm_source = || WriteSource::Xmm {
            name: Regs::xmm_name(reg),
            bytes: regs.xmm[reg as usize],
        };
        return match op2 {
            0xB0 => Some(make_site("cmpxchg", gpr_source(1), m.effective_addr)),
            0xB1 => Some(make_site("cmpxchg", gpr_source(op_width), m.effective_addr)),
            0xC0 => Some(make_site("xadd", gpr_source(1), m.effective_addr)),
            0xC1 => Some(make_site("xadd", gpr_source(op_width), m.effective_addr)),
            0xC3 => Some(make_site("movnti", gpr_source(op_width), m.effective_addr)),
            0x11 => {
                let mn = if pf3 {
                    "movss"
                } else if pf2 {
                    "movsd"
                } else if p66 {
                    "movupd"
                } else {
                    "movups"
                };
                Some(make_site(mn, xmm_source(), m.effective_addr))
            }
            0x29 => Some(make_site(
                if p66 { "movapd" } else { "movaps" },
                xmm_source(),
                m.effective_addr,
            )),
            0x2B => Some(make_site(
                if p66 { "movntpd" } else { "movntps" },
                xmm_source(),
                m.effective_addr,
            )),
            0x7E if p66 => Some(make_site(
                if rex_w { "movq" } else { "movd" },
                xmm_source(),
                m.effective_addr,
            )),
            0x7F if p66 => Some(make_site("movdqa", xmm_source(), m.effective_addr)),
            0x7F if pf3 => Some(make_site("movdqu", xmm_source(), m.effective_addr)),
            0xD6 if p66 => Some(make_site("movq", xmm_source(), m.effective_addr)),
            0xE7 if p66 => Some(make_site("movntdq", xmm_source(), m.effective_addr)),
            _ => None,
        };
    }

    if pos == total {
        return match op {
            0xAA => Some(make_site(
                if pf3 { "rep stosb" } else { "stosb" },
                WriteSource::Gpr {
                    name: "al",
                    value: regs.rax & 0xff,
                },
                Some(regs.rdi.wrapping_sub(1)),
            )),
            0xAB => {
                let (mn, w) = match op_width {
                    2 => (if pf3 { "rep stosw" } else { "stosw" }, 2u8),
                    8 => (if pf3 { "rep stosq" } else { "stosq" }, 8u8),
                    _ => (if pf3 { "rep stosd" } else { "stosd" }, 4u8),
                };
                Some(make_site(
                    mn,
                    WriteSource::Gpr {
                        name: Regs::gpr_name(0, w),
                        value: mask_gpr(regs.rax, w),
                    },
                    Some(regs.rdi.wrapping_sub(u64::from(w))),
                ))
            }
            0xA4 => Some(make_site(
                if pf3 { "rep movsb" } else { "movsb" },
                WriteSource::Memory("[rsi]"),
                Some(regs.rdi.wrapping_sub(1)),
            )),
            0xA5 => {
                let (mn, w) = match op_width {
                    2 => (if pf3 { "rep movsw" } else { "movsw" }, 2u64),
                    8 => (if pf3 { "rep movsq" } else { "movsq" }, 8u64),
                    _ => (if pf3 { "rep movsd" } else { "movsd" }, 4u64),
                };
                Some(make_site(
                    mn,
                    WriteSource::Memory("[rsi]"),
                    Some(regs.rdi.wrapping_sub(w)),
                ))
            }
            0x50..=0x57 => {
                let reg = (op - 0x50) | (u8::from(rex_b) << 3);
                Some(make_site(
                    "push",
                    WriteSource::Gpr {
                        name: Regs::gpr_name(reg, 8),
                        value: regs.gpr(reg),
                    },
                    Some(regs.rsp),
                ))
            }
            _ => None,
        };
    }

    match op {
        0xC6 | 0xC7 => {
            let m = decode_modrm(code, pos, rex_b, rex_x, regs, next_rip)?;
            let imm_size = if op == 0xC6 {
                1
            } else if p66 && !rex_w {
                2
            } else {
                4
            };
            if !m.has_memory || m.reg_low != 0 || pos + m.len + imm_size != total {
                return None;
            }
            let imm = read_imm(code, pos + m.len, imm_size)?;
            return Some(make_site("mov", WriteSource::Imm(imm), m.effective_addr));
        }
        0x80 | 0x81 | 0x83 => {
            let m = decode_modrm(code, pos, rex_b, rex_x, regs, next_rip)?;
            let imm_size = if op == 0x80 || op == 0x83 {
                1
            } else if p66 && !rex_w {
                2
            } else {
                4
            };
            if !m.has_memory || m.reg_low == 7 || pos + m.len + imm_size != total {
                return None;
            }
            let imm = read_imm(code, pos + m.len, imm_size)?;
            let mn = match m.reg_low {
                0 => "add",
                1 => "or",
                2 => "adc",
                3 => "sbb",
                4 => "and",
                5 => "sub",
                6 => "xor",
                _ => return None,
            };
            return Some(make_site(mn, WriteSource::Imm(imm), m.effective_addr));
        }
        _ => {}
    }

    let (mn, w) = match op {
        0x88 => ("mov", 1u8),
        0x89 => ("mov", op_width),
        0x86 => ("xchg", 1u8),
        0x87 => ("xchg", op_width),
        0x00 => ("add", 1u8),
        0x01 => ("add", op_width),
        0x08 => ("or", 1u8),
        0x09 => ("or", op_width),
        0x10 => ("adc", 1u8),
        0x11 => ("adc", op_width),
        0x18 => ("sbb", 1u8),
        0x19 => ("sbb", op_width),
        0x20 => ("and", 1u8),
        0x21 => ("and", op_width),
        0x28 => ("sub", 1u8),
        0x29 => ("sub", op_width),
        0x30 => ("xor", 1u8),
        0x31 => ("xor", op_width),
        _ => return None,
    };
    let m = decode_modrm(code, pos, rex_b, rex_x, regs, next_rip)?;
    if !m.has_memory || pos + m.len != total {
        return None;
    }
    let reg = m.reg_low | (u8::from(rex_r) << 3);
    Some(make_site(
        mn,
        WriteSource::Gpr {
            name: Regs::gpr_name(reg, w),
            value: mask_gpr(regs.gpr(reg), w),
        },
        m.effective_addr,
    ))
}

pub fn describe_store(
    rip: u64,
    prev_bytes: &[u8],
    regs: &Regs,
    watched_addr: u64,
) -> Option<StoreSite> {
    let mut best_ea_match: Option<StoreSite> = None;
    let mut best_fallback: Option<StoreSite> = None;

    for start in 0..prev_bytes.len() {
        let slice = &prev_bytes[start..];
        let Some(site) = decode_store_candidate(slice, rip, regs) else {
            continue;
        };
        if let Some(ea) = site.effective_addr {
            let overlaps =
                ea >= watched_addr.saturating_sub(15) && ea < watched_addr.saturating_add(8);
            if overlaps {
                let replace = match best_ea_match {
                    None => true,
                    Some(prev) => {
                        let prev_exact = prev.effective_addr == Some(watched_addr);
                        let cur_exact = ea == watched_addr;
                        (cur_exact && !prev_exact)
                            || (cur_exact == prev_exact && site.len > prev.len)
                    }
                };
                if replace {
                    best_ea_match = Some(site);
                }
            }
        }
        if best_fallback.is_none_or(|prev| site.len > prev.len) {
            best_fallback = Some(site);
        }
    }
    best_ea_match.or(best_fallback)
}
