
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use libc::{SIGBUS, SIGFPE, SIGILL, SIGSEGV, SIGTRAP, c_int, siginfo_t, ucontext_t};

use crate::fault::{self, Order, SIGNALS};

const MAX_PATH: usize = 4096;

const STACK_DUMP_BYTES: usize = 4096;

const STACK_ROW_BYTES: usize = 32;

static mut LOG_PATH_BUF: [u8; MAX_PATH] = [0; MAX_PATH];

static LOG_PATH_LEN: AtomicUsize = AtomicUsize::new(0);

/// Serialises [`install`] path publication outside signal context.
static INSTALL_LOCK: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());

/// Ensures concurrent or nested crashes do not interleave or recurse in the signal handler.
static REPORTING: AtomicBool = AtomicBool::new(false);

pub fn install(log_path: Option<&Path>) -> Result<(), String> {
    let _guard = INSTALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = log_path {
        store_log_path(path.as_os_str())?;
    }
    fault::register(Order::Crash, &SIGNALS, on_crash)
}

fn store_log_path(path: &OsStr) -> Result<(), String> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= MAX_PATH {
        return Err(format!(
            "invalid crash log path length {} (max {})",
            bytes.len(),
            MAX_PATH - 1
        ));
    }
    if LOG_PATH_LEN.load(Ordering::Acquire) != 0 {
        return Ok(());
    }
    // SAFETY: serialised by `INSTALL_LOCK`; `on_crash` only reads `LOG_PATH_BUF` after observing
    // `LOG_PATH_LEN != 0` with `Acquire`, and `LOG_PATH_LEN` transitions 0 -> len at most once.
    unsafe {
        let dst = (&raw mut LOG_PATH_BUF).cast::<u8>();
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        *dst.add(bytes.len()) = 0;
    }
    LOG_PATH_LEN.store(bytes.len(), Ordering::Release);
    Ok(())
}

/// Copies up to 15 instruction bytes starting at `at` without crossing `at`'s 4 KiB page
/// boundary, using [`fault::read`] so an unreadable page returns empty safely.
pub fn instruction_bytes_in_page(at: usize) -> Vec<u8> {
    let mut buf = [0u8; 15];
    let n = read_instruction_bytes(at, &mut buf);
    buf[..n].to_vec()
}

fn read_instruction_bytes(at: usize, out: &mut [u8; 15]) -> usize {
    if at == 0 {
        return 0;
    }
    let page_rem = 0x1000 - (at & 0xfff);
    let n = page_rem.min(out.len());
    if n == 0 || !fault::read(at, &mut out[..n]) {
        return 0;
    }
    n
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapRegion<'a> {
    pub start: usize,
    pub end: usize,
    pub perms: [u8; 4],
    pub offset: usize,
    pub path: &'a str,
}

pub fn parse_maps_line(line: &str) -> Option<MapRegion<'_>> {
    let mut parts = line.split_whitespace();
    let range = parts.next()?;
    let (start_hex, end_hex) = range.split_once('-')?;
    let start = usize::from_str_radix(start_hex, 16).ok()?;
    let end = usize::from_str_radix(end_hex, 16).ok()?;
    let perms_str = parts.next()?;
    let perms: [u8; 4] = perms_str.as_bytes().try_into().ok()?;
    let offset = usize::from_str_radix(parts.next()?, 16).ok()?;
    let _dev = parts.next()?;
    let _inode = parts.next()?;
    let path = parts.next().unwrap_or("");
    Some(MapRegion {
        start,
        end,
        perms,
        offset,
        path,
    })
}

pub fn describe_address_in_maps(address: usize, maps: &str) -> String {
    let Some(region) = maps
        .lines()
        .filter_map(parse_maps_line)
        .find(|r| (r.start..r.end).contains(&address))
    else {
        return "nothing mapped there".into();
    };
    let (r, w, x, s) = (
        region.perms[0] == b'r',
        region.perms[1] == b'w',
        region.perms[2] == b'x',
        region.perms[3] == b's',
    );
    let protect = match (r, w, x) {
        (false, false, false) => "no access",
        (true, false, false) => "read-only",
        (true, true, false) => "read-write",
        (false, false, true) => "execute-only",
        (true, false, true) => "read-execute",
        (true, true, true) => "read-write-execute",
        (false, true, false) => "write-only",
        (false, true, true) => "write-execute",
    };
    let mut desc = if s && (r || w || x) {
        format!("{protect} (shared)")
    } else {
        protect.to_owned()
    };
    if !region.path.is_empty() && !region.path.starts_with('[') {
        let name = region.path.rsplit('/').next().unwrap_or(region.path);
        let file_off = region.offset.saturating_add(address - region.start);
        desc.push_str(&format!(", in {name}+{file_off:#x}"));
    } else if !region.path.is_empty() {
        desc.push_str(&format!(", in {}", region.path));
    }
    desc
}

pub fn describe_address(address: usize) -> String {
    match std::fs::read_to_string("/proc/self/maps") {
        Ok(maps) => describe_address_in_maps(address, &maps),
        Err(_) => "unknown (could not read /proc/self/maps)".into(),
    }
}

/// Async-signal-safe writer targeting stderr and (optionally) the opened crash log file.
struct RawSink {
    log_fd: c_int,
    buf: [u8; 512],
    len: usize,
}

impl RawSink {
    fn new(log_fd: c_int) -> Self {
        Self {
            log_fd,
            buf: [0; 512],
            len: 0,
        }
    }

    fn flush(&mut self) {
        if self.len == 0 {
            return;
        }
        write_all_fd(libc::STDERR_FILENO, &self.buf[..self.len]);
        if self.log_fd >= 0 {
            write_all_fd(self.log_fd, &self.buf[..self.len]);
        }
        self.len = 0;
    }

    fn bytes(&mut self, data: &[u8]) {
        for &b in data {
            if self.len == self.buf.len() {
                self.flush();
            }
            self.buf[self.len] = b;
            self.len += 1;
        }
    }

    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    fn i64_dec(&mut self, v: i64) {
        if v < 0 {
            self.bytes(b"-");
            self.u64_dec(v.unsigned_abs());
        } else {
            self.u64_dec(v as u64);
        }
    }

    fn u64_dec(&mut self, mut v: u64) {
        let mut digits = [0u8; 20];
        let mut n = 0;
        if v == 0 {
            self.bytes(b"0");
            return;
        }
        while v > 0 {
            digits[n] = b'0' + (v % 10) as u8;
            v /= 10;
            n += 1;
        }
        while n > 0 {
            n -= 1;
            self.bytes(&[digits[n]]);
        }
    }

    fn hex64(&mut self, v: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = [0u8; 18];
        out[0] = b'0';
        out[1] = b'x';
        for i in 0..16 {
            let shift = (15 - i) * 4;
            out[2 + i] = HEX[((v >> shift) & 0xf) as usize];
        }
        self.bytes(&out);
    }

    fn hex_byte(&mut self, b: u8) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.bytes(&[HEX[(b >> 4) as usize], HEX[(b & 0xf) as usize]]);
    }
}

fn write_all_fd(fd: c_int, mut data: &[u8]) {
    while !data.is_empty() {
        // SAFETY: async-signal-safe `write(2)` of our own stack buffer.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n <= 0 {
            break;
        }
        data = &data[n as usize..];
    }
}

fn signal_name(sig: c_int) -> &'static str {
    match sig {
        SIGSEGV => "SIGSEGV",
        SIGBUS => "SIGBUS",
        SIGILL => "SIGILL",
        SIGFPE => "SIGFPE",
        SIGTRAP => "SIGTRAP",
        _ => "SIG?",
    }
}

unsafe fn on_crash(sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    if REPORTING.swap(true, Ordering::AcqRel) {
        return false;
    }

    let log_fd = if LOG_PATH_LEN.load(Ordering::Acquire) != 0 {
        // SAFETY: `LOG_PATH_BUF` is NUL-terminated and immutable once `LOG_PATH_LEN != 0`.
        let ptr = (&raw const LOG_PATH_BUF).cast::<libc::c_char>();
        // SAFETY: async-signal-safe `open(2)`.
        unsafe {
            libc::open(
                ptr,
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC,
                0o644,
            )
        }
    } else {
        -1
    };

    let mut sink = RawSink::new(log_fd);
    // SAFETY: `getpid` and `SYS_gettid` are async-signal-safe.
    let pid = unsafe { libc::getpid() } as i64;
    // SAFETY: as above.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i64;
    // SAFETY: `si_addr` is valid for synchronous fault signals (`SIGSEGV`/`SIGBUS`/`SIGILL`/`SIGFPE`).
    let fault_addr = unsafe { info.si_addr() } as usize as u64;

    sink.str("--- pengvin crash dump ---\npid=");
    sink.i64_dec(pid);
    sink.str(" tid=");
    sink.i64_dec(tid);
    sink.str(" signal=");
    sink.i64_dec(i64::from(sig));
    sink.str(" (");
    sink.str(signal_name(sig));
    sink.str(") si_code=");
    sink.i64_dec(i64::from(info.si_code));
    sink.str(" si_addr=");
    sink.hex64(fault_addr);
    sink.str("\n");

    let g = &uc.uc_mcontext.gregs;
    let rip = g[libc::REG_RIP as usize] as u64;
    let rsp = g[libc::REG_RSP as usize] as u64;

    let regs_a: [(&str, c_int); 8] = [
        ("rip", libc::REG_RIP),
        ("rsp", libc::REG_RSP),
        ("rbp", libc::REG_RBP),
        ("eflags", libc::REG_EFL),
        ("err", libc::REG_ERR),
        ("trapno", libc::REG_TRAPNO),
        ("rax", libc::REG_RAX),
        ("rbx", libc::REG_RBX),
    ];
    let regs_b: [(&str, c_int); 8] = [
        ("rcx", libc::REG_RCX),
        ("rdx", libc::REG_RDX),
        ("rsi", libc::REG_RSI),
        ("rdi", libc::REG_RDI),
        ("r8", libc::REG_R8),
        ("r9", libc::REG_R9),
        ("r10", libc::REG_R10),
        ("r11", libc::REG_R11),
    ];
    let regs_c: [(&str, c_int); 4] = [
        ("r12", libc::REG_R12),
        ("r13", libc::REG_R13),
        ("r14", libc::REG_R14),
        ("r15", libc::REG_R15),
    ];
    for group in [&regs_a[..], &regs_b[..], &regs_c[..]] {
        for (i, &(name, idx)) in group.iter().enumerate() {
            if i > 0 {
                sink.str(" ");
            }
            sink.str(name);
            sink.str("=");
            sink.hex64(g[idx as usize] as u64);
        }
        sink.str("\n");
    }

    let mut code = [0u8; 15];
    let code_n = read_instruction_bytes(rip as usize, &mut code);
    sink.str("code ");
    if code_n == 0 {
        sink.str("<unreadable>");
    } else {
        for (i, &b) in code[..code_n].iter().enumerate() {
            if i > 0 {
                sink.str(" ");
            }
            sink.hex_byte(b);
        }
    }
    sink.str("\n");

    let mut offset = 0usize;
    let mut row = [0u8; STACK_ROW_BYTES];
    while offset < STACK_DUMP_BYTES {
        let Some(addr) = (rsp as usize).checked_add(offset) else {
            break;
        };
        if !fault::read(addr, &mut row) {
            break;
        }
        sink.str("stack ");
        sink.hex64(addr as u64);
        sink.str(": ");
        for &b in &row {
            sink.hex_byte(b);
        }
        sink.str("\n");
        offset += STACK_ROW_BYTES;
    }

    sink.str("maps:\n");
    sink.flush();

    // Stream `/proc/self/maps` directly from a stack buffer (async-signal-safe).
    // SAFETY: NUL-terminated static path; `open`/`read`/`close` are async-signal-safe.
    let maps_fd = unsafe {
        libc::open(
            c"/proc/self/maps".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };
    if maps_fd >= 0 {
        let mut chunk = [0u8; 1024];
        loop {
            // SAFETY: reading into our own stack buffer.
            let n = unsafe { libc::read(maps_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n <= 0 {
                break;
            }
            let slice = &chunk[..n as usize];
            if log_fd >= 0 {
                write_all_fd(log_fd, slice);
            } else {
                write_all_fd(libc::STDERR_FILENO, slice);
            }
        }
        // SAFETY: `maps_fd` was opened above.
        unsafe { libc::close(maps_fd) };
    }

    sink.str("--- end crash dump ---\n");
    sink.flush();

    if log_fd >= 0 {
        // SAFETY: `log_fd` was opened above.
        unsafe { libc::close(log_fd) };
    }

    false
}
