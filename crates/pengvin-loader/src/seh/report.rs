use std::ffi::{CStr, c_char, c_void};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};

use super::dispatch::frames_from;
use super::*;

pub(crate) fn place(address: u64) -> String {
    if crate::native_loader::module_at(address as usize).is_some() {
        return crate::native_loader::place(address as usize);
    }
    match table::find(address) {
        Some(t) => format!("{address:#x} ({}+{:#x})", t.name, address as usize - t.base),
        None => format!("{address:#x} (no mapped image)"),
    }
}

/// At most 15 bytes (the longest x86 instruction), none past its page, read through `pengvin_linux::fault::read` so an unreadable page never faults.
fn instruction_bytes(at: usize) -> String {
    let bytes = pengvin_linux::crash::instruction_bytes_in_page(at);
    if bytes.is_empty() {
        return "<unreadable>".into();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

/// # Safety
/// `p` are the parameters of a live MSVC throw.
unsafe fn thrown(p: &[usize]) -> Option<String> {
    let image = crate::native_loader::image_range(p[2])?;
    let rva = |at: usize| -> Option<usize> {
        (at >= image.start && at + 4 <= image.end)
            // SAFETY: four bytes inside the throwing image.
            .then(|| unsafe { (at as *const u32).read_unaligned() } as usize)
    };
    let types = p[3] + rva(p[2] + 12)?;
    let name = |i: usize| -> Option<String> {
        let descriptor = p[3] + rva(p[3] + rva(types + 4 + 4 * i)? + 4)?;
        (descriptor + 16 < image.end)
            // SAFETY: the descriptor's name, NUL-terminated inside its image.
            .then(|| unsafe { CStr::from_ptr((descriptor + 16) as *const c_char) }.to_string_lossy().into_owned())
    };
    let first = name(0)?;
    let count = rva(types)?;
    let value = match first.as_str() {
        ".H" | ".I" | ".J" | ".K" if p[1] != 0 => {
            // SAFETY: the thrown integer.
            format!(" = {:#010x}", unsafe { (p[1] as *const u32).read_unaligned() })
        }
        // std::exception keeps its message after the table pointer.
        _ if (0..count.min(16)).any(|i| name(i).as_deref() == Some(".?AVexception@std@@")) => {
            // SAFETY: a std::exception's data member.
            let message = unsafe { (p[1] as *const *const c_char).add(1).read() };
            if message.is_null() {
                String::new()
            } else {
                // SAFETY: its message, NUL-terminated.
                format!(": {}", unsafe { CStr::from_ptr(message) }.to_string_lossy())
            }
        }
        _ => String::new(),
    };
    Some(format!("{first}{value}"))
}

/// # Safety
/// `record` and `context` describe an exception of this thread.
pub(crate) unsafe fn describe(what: &str, record: &ExceptionRecord, context: &Context) -> String {
    let p = &record.information[..record.count as usize];
    let detail = match record.code {
        EXCEPTION_ACCESS_VIOLATION | EXCEPTION_IN_PAGE_ERROR if p.len() >= 2 => {
            let kind = match p[0] {
                0 => "read",
                1 => "write",
                _ => "execute",
            };
            format!(" ({kind} {:#x}, {})", p[1], crate::crash::memory_at(p[1]))
        }
        // SAFETY: a live MSVC throw: its magic checked.
        CXX_EXCEPTION if p.len() >= 4 && (0x1993_0520..=0x1993_0522).contains(&p[0]) => match unsafe { thrown(p) } {
            Some(t) => format!(" (C++ {t} thrown)"),
            None => " (C++)".to_owned(),
        },
        EXCEPTION_ILLEGAL_INSTRUCTION | EXCEPTION_PRIV_INSTRUCTION => {
            format!(" (code {})", instruction_bytes(record.address))
        }
        STATUS_STACK_BUFFER_OVERRUN if !p.is_empty() => format!(" (fail-fast code {})", p[0]),
        _ => String::new(),
    };
    let mut text = format!("[seh] {what} {:#010x} at {}{detail}\n", record.code, place(record.address as u64));
    let g = &context.gpr;
    if let Some(why) = watchdog_reason(record, context) {
        let _ = writeln!(text, "  {why}");
    }
    if record.code == EXCEPTION_ACCESS_VIOLATION && p.len() >= 2 {
        for line in crate::script_heap::explain(record.address, p[1], context) {
            let _ = writeln!(text, "{line}");
        }
        for line in crate::model_lists::explain(record.address, p[1], context) {
            let _ = writeln!(text, "{line}");
        }
        for line in crate::vehicle_pool::explain(record.address, p[1], context) {
            let _ = writeln!(text, "{line}");
        }
    }
    let _ = writeln!(
        text,
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        g[RAX], g[RBX], g[RCX], g[RDX], g[RSI], g[RDI], g[RSP], g[RBP]
    );
    let _ = writeln!(
        text,
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        g[R8], g[R9], g[10], g[11], g[R12], g[R13], g[R14], g[R15]
    );
    let mut walk = *context;
    for pc in frames_from(&mut walk).take(40) {
        let _ = writeln!(text, "  frame {}", place(pc));
    }
    text
}

static WATCHDOG_STACKS_DUMPED: AtomicBool = AtomicBool::new(false);

fn watchdog_reason(record: &ExceptionRecord, context: &Context) -> Option<String> {
    let count = (record.count as usize).min(record.information.len());
    let p = &record.information[..count];
    let written = (record.code == EXCEPTION_ACCESS_VIOLATION && p.len() >= 2 && p[0] == 1).then(|| p[1]);
    if written != Some(0) {
        return None;
    }
    let (module, base) = crate::native_loader::module_at(record.address)?;
    let g = &context.gpr;
    title_watchdog(
        &module,
        record.address - base,
        &pengvin_linux::crash::instruction_bytes_in_page(record.address),
        written,
        g[RBX],
        g[RBP],
    )
}

fn collect_watchdog_stacks() -> String {
    super::stacks::register();
    pengvin_linux::thread::collect::report(Some("title hang watchdog"))
}

/// # Safety
/// `pointers` is an exception being dispatched on this thread.
pub(crate) unsafe fn unhandled(pointers: *const ExceptionPointers) {
    // SAFETY: the caller's contract.
    let Some(pointers) = (unsafe { pointers.as_ref() }) else {
        return;
    };
    // SAFETY: as above.
    let (Some(record), Some(context)) = (unsafe { pointers.record.as_ref() }, unsafe { pointers.context.as_ref() }) else {
        return;
    };
    // SAFETY: as above.
    let mut text = unsafe { describe("unhandled exception", record, context) };
    text.extend(crate::script_hook::at_fault());
    crate::crash::log_crash(&text);
    // Log first so the crash summary and saved ranges are on disk before signaling sibling threads.
    if watchdog_reason(record, context).is_some() && !WATCHDOG_STACKS_DUMPED.swap(true, Ordering::AcqRel) {
        crate::crash::log_supplement(&collect_watchdog_stacks());
    }
}

/// # Safety
/// `info` is an exception being dispatched on this thread.
pub unsafe fn report_unhandled(info: *const c_void) {
    // SAFETY: the caller's contract.
    unsafe { unhandled(info.cast()) }
}

pub(crate) fn abort(why: &str) -> ! {
    eprintln!("[seh] {why} - aborting");
    // SAFETY: ends the process.
    unsafe { libc::abort() }
}

/// The title's hang watchdog writes to address 0 after 30 one-second ticks without a frame heartbeat or a watched entry 300 s old, via a GPU wait callback (+0x23cf683) or by itself (+0x2215c35, +0x2215da9); `rbx` and `rbp` are the watchdog's own.
pub(crate) fn title_watchdog(
    module: &str,
    offset: usize,
    bytes: &[u8],
    written: Option<usize>,
    rbx: u64,
    rbp: u64,
) -> Option<String> {
    const STORE_TO_ZERO: [u8; 7] = [0xc7, 0x04, 0x25, 0, 0, 0, 0];
    let value = match offset {
        0x23cf683 => 0x4d8b_d421u32,
        0x2215c35 | 0x2215da9 => 0,
        _ => return None,
    };
    let site_bytes = [&STORE_TO_ZERO[..], &value.to_le_bytes()[..]].concat();
    if !module.eq_ignore_ascii_case("game_scarlett_master.exe") || written != Some(0) || !bytes.starts_with(&site_bytes) {
        return None;
    }
    let why = if rbx == 0 && rbp == 0 {
        "no frame heartbeat for 30 s".to_owned()
    } else {
        format!("a watched entry 300 s old (countdown {rbp})")
    };
    let during = if value != 0 { ", a thread in the title's GPU wait (+0x23cf6a0)" } else { "" };
    Some(format!("the title's hang watchdog: {why}{during}; the cause is the thread that stopped, not this one"))
}
