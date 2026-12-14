use std::ffi::c_void;
use std::process::Output;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Once;
use pengvin_probe::Mutex;

use super::table::{self, Owner};
use super::*;

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl pengvin_seh_test_base",
    "pengvin_seh_test_base:",

    ".globl pengvin_seh_test_int3",
    "pengvin_seh_test_int3:",
    "mov eax, 1",
    "int3",
    "add eax, 1",
    "ret",
    "pengvin_seh_test_int3_end:",

    ".globl pengvin_seh_test_ymm",
    "pengvin_seh_test_ymm:",
    "vmovdqu ymm1, [rcx]",
    "int3",
    "vmovdqu [rdx], ymm1",
    "vzeroupper",
    "ret",
    "pengvin_seh_test_ymm_end:",

    ".globl pengvin_seh_test_guarded",
    "pengvin_seh_test_guarded:",
    "sub rsp, 0x28",
    ".globl pengvin_seh_test_guarded_load",
    "pengvin_seh_test_guarded_load:",
    "mov rax, [rcx]",
    "add rsp, 0x28",
    "ret",
    "pengvin_seh_test_guarded_end:",

    ".globl pengvin_seh_test_outer",
    "pengvin_seh_test_outer:",
    "push rbx",
    "sub rsp, 0x20",
    "mov rbx, rcx",
    "call pengvin_seh_test_middle",
    ".globl pengvin_seh_test_outer_return",
    "pengvin_seh_test_outer_return:",
    "nop",
    "mov eax, 1",
    "add rsp, 0x20",
    "pop rbx",
    "ret",
    ".globl pengvin_seh_test_landing",
    "pengvin_seh_test_landing:",
    "add rsp, 0x20",
    "pop rbx",
    "ret",
    "pengvin_seh_test_outer_end:",

    ".globl pengvin_seh_test_middle",
    "pengvin_seh_test_middle:",
    "sub rsp, 0x28",
    "mov rax, rcx",
    "mov ecx, 0xe0001234",
    "xor edx, edx",
    "xor r8d, r8d",
    "xor r9d, r9d",
    "call rax",
    ".globl pengvin_seh_test_middle_return",
    "pengvin_seh_test_middle_return:",
    "nop",
    "add rsp, 0x28",
    "ret",
    "pengvin_seh_test_middle_end:",

    "pengvin_seh_test_catcher:",
    "push rbx",
    "push rsi",
    "push rdi",
    "sub rsp, 0x40",
    "mov rsi, rdx",
    "mov rdi, r9",
    "call {note_catch}",
    "test rax, rax",
    "jz 2f",
    "mov rcx, rsi",
    "lea rdx, [rip + pengvin_seh_test_landing]",
    "mov r8, rax",
    "mov r9d, 0x55",
    "mov rax, [rdi + 0x28]",
    "mov [rsp + 0x20], rax",
    "mov qword ptr [rsp + 0x28], 0",
    "call pengvin_seh_rtl_unwind_ex",
    "ud2",
    "2:",
    "mov eax, 1",
    "add rsp, 0x40",
    "pop rdi",
    "pop rsi",
    "pop rbx",
    "ret",
    "pengvin_seh_test_catcher_end:",

    ".globl pengvin_seh_test_consolidate",
    "pengvin_seh_test_consolidate:",
    "sub rsp, 0x28",
    "xor ecx, ecx",
    "mov edx, 8",
    "lea r8, [rip + {frames}]",
    "xor r9d, r9d",
    "call pengvin_seh_back_trace",
    "lea rax, [rip + pengvin_seh_test_landing]",
    "add rsp, 0x28",
    "ret",
    "pengvin_seh_test_consolidate_end:",

    "pengvin_seh_test_guard_handler:",
    "jmp {guard}",
    "pengvin_seh_test_finally_handler:",
    "jmp {finally}",

    ".p2align 2",
    "pengvin_seh_test_leaf_xdata:",
    ".byte 0x01, 0, 0, 0",
    "pengvin_seh_test_guarded_xdata:",
    ".byte 0x09, 4, 1, 0",
    ".byte 4, 0x42, 0, 0",
    ".long pengvin_seh_test_guard_handler - pengvin_seh_test_base",
    "pengvin_seh_test_outer_xdata:",
    ".byte 0x19, 5, 2, 0",
    ".byte 5, 0x32, 1, 0x30",
    ".long pengvin_seh_test_catcher - pengvin_seh_test_base",
    "pengvin_seh_test_middle_xdata:",
    ".byte 0x11, 4, 1, 0",
    ".byte 4, 0x42, 0, 0",
    ".long pengvin_seh_test_finally_handler - pengvin_seh_test_base",
    "pengvin_seh_test_catcher_xdata:",
    ".byte 0x01, 7, 4, 0",
    ".byte 7, 0x72, 3, 0x70, 2, 0x60, 1, 0x30",
    "pengvin_seh_test_consolidate_xdata:",
    ".byte 0x01, 4, 1, 0",
    ".byte 4, 0x42, 0, 0",

    ".p2align 2",
    ".globl pengvin_seh_test_functions",
    "pengvin_seh_test_functions:",
    ".long pengvin_seh_test_int3 - pengvin_seh_test_base",
    ".long pengvin_seh_test_int3_end - pengvin_seh_test_base",
    ".long pengvin_seh_test_leaf_xdata - pengvin_seh_test_base",
    ".long pengvin_seh_test_ymm - pengvin_seh_test_base",
    ".long pengvin_seh_test_ymm_end - pengvin_seh_test_base",
    ".long pengvin_seh_test_leaf_xdata - pengvin_seh_test_base",
    ".long pengvin_seh_test_guarded - pengvin_seh_test_base",
    ".long pengvin_seh_test_guarded_end - pengvin_seh_test_base",
    ".long pengvin_seh_test_guarded_xdata - pengvin_seh_test_base",
    ".long pengvin_seh_test_outer - pengvin_seh_test_base",
    ".long pengvin_seh_test_outer_end - pengvin_seh_test_base",
    ".long pengvin_seh_test_outer_xdata - pengvin_seh_test_base",
    ".long pengvin_seh_test_middle - pengvin_seh_test_base",
    ".long pengvin_seh_test_middle_end - pengvin_seh_test_base",
    ".long pengvin_seh_test_middle_xdata - pengvin_seh_test_base",
    ".long pengvin_seh_test_catcher - pengvin_seh_test_base",
    ".long pengvin_seh_test_catcher_end - pengvin_seh_test_base",
    ".long pengvin_seh_test_catcher_xdata - pengvin_seh_test_base",
    ".long pengvin_seh_test_consolidate - pengvin_seh_test_base",
    ".long pengvin_seh_test_consolidate_end - pengvin_seh_test_base",
    ".long pengvin_seh_test_consolidate_xdata - pengvin_seh_test_base",
    note_catch = sym note_catch,
    guard = sym guard,
    finally = sym finally,
    frames = sym FRAMES,
);

unsafe extern "win64" {
    fn pengvin_seh_test_int3() -> u32;
    fn pengvin_seh_test_ymm(from: *const [u64; 4], to: *mut [u64; 4]);
    fn pengvin_seh_test_guarded(at: usize) -> u64;
    fn pengvin_seh_test_outer(raise: usize) -> u64;
}

unsafe extern "C" {
    static pengvin_seh_test_base: u8;
    static pengvin_seh_test_functions: [RuntimeFunction; 7];
    static pengvin_seh_test_guarded_load: u8;
    static pengvin_seh_test_landing: u8;
    static pengvin_seh_test_consolidate: u8;
    static pengvin_seh_test_middle: u8;
    static pengvin_seh_test_outer_return: u8;
    static pengvin_seh_test_middle_return: u8;
}

fn address(of: *const u8) -> usize {
    of.addr()
}

fn title_code() {
    static ADDED: Once = Once::new();
    // SAFETY: `pengvin_seh_test_functions` is the 7 entries assembled above, relative to
    // `pengvin_seh_test_base`, with their .xdata; in .text, so they stay put while registered.
    ADDED.call_once(|| unsafe {
        let base = address(&raw const pengvin_seh_test_base);
        let functions = std::ptr::addr_of!(pengvin_seh_test_functions).cast::<RuntimeFunction>();
        table::add_functions(functions, 7, base, "seh-test", Owner::Title).unwrap();
        frames::register();
    });
}

static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

static RAISING: Mutex<()> = Mutex::new(());

fn note(event: String) {
    EVENTS.lock().unwrap().push(event);
}

fn events() -> Vec<String> {
    std::mem::take(&mut *EVENTS.lock().unwrap())
}

static MODE: AtomicU32 = AtomicU32::new(0);
static FRAMES: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];

/// # Safety
/// The dispatcher's arguments to a language handler.
unsafe extern "win64" fn note_catch(
    record: *mut ExceptionRecord,
    establisher: u64,
    _context: *mut Context,
    dc: *mut DispatcherContext,
) -> *mut ExceptionRecord {
    // SAFETY: the dispatcher's arguments to a language handler: a live record and dispatcher context.
    let (r, dc) = unsafe { (&mut *record, &*dc) };
    if r.flags & EXCEPTION_UNWINDING != 0 {
        note(format!("catch unwind {:#x} target {}", r.code, r.flags & EXCEPTION_TARGET_UNWIND != 0));
        return std::ptr::null_mut();
    }
    assert_eq!(dc.establisher_frame, establisher);
    note(format!("catch {:#x}", r.code));
    match MODE.load(Ordering::SeqCst) {
        0 => record,
        1 => {
            // Leaked: the unwind reads the record after this handler returns.
            let callback = address(&raw const pengvin_seh_test_consolidate);
            let consolidate = ExceptionRecord::new(STATUS_UNWIND_CONSOLIDATE, EXCEPTION_NONCONTINUABLE, 0, &[callback]);
            std::ptr::from_mut(Box::leak(Box::new(consolidate)))
        }
        _ => std::ptr::null_mut(),
    }
}

/// # Safety
/// The dispatcher's arguments to a termination handler.
unsafe extern "win64" fn finally(record: *mut ExceptionRecord, _: u64, _: *mut Context, _: *mut DispatcherContext) -> i32 {
    // SAFETY: the dispatcher's arguments to a termination handler: a live record.
    let r = unsafe { &*record };
    if r.flags & EXCEPTION_UNWINDING != 0 {
        note(format!("finally {:#x}", r.code));
    }
    DISPOSITION_CONTINUE_SEARCH
}

/// # Safety
/// The dispatcher's arguments to an exception handler.
unsafe extern "win64" fn guard(record: *mut ExceptionRecord, establisher: u64, context: *mut Context, dc: *mut DispatcherContext) -> i32 {
    // SAFETY: the dispatcher's arguments to an exception handler: live record, context, dispatcher
    // context, the context ours to change.
    let (r, context, dc) = unsafe { (&*record, &mut *context, &*dc) };
    let load = address(&raw const pengvin_seh_test_guarded_load) as u64;
    note(format!("guard {:#x} {:?}", r.code, &r.information[..r.count as usize]));
    assert_eq!((dc.control_pc, r.address as u64, context.rip), (load, load, load));
    assert_eq!(establisher, context.rsp(), "a frame without a frame register is established at its rsp");
    context.gpr[RAX] = 0x7777;
    context.rip += 3;
    DISPOSITION_CONTINUE_EXECUTION
}

fn export(name: &str) -> usize {
    super::export(name).unwrap_or_else(|| panic!("{name} is answered")) as usize
}

/// Runs `body` alone in a child process, so it shares no process-wide state (signal handlers, TEB setup, vectored handlers) with the other tests.
fn own_process(test: &str, body: fn()) -> Option<Output> {
    const CHILD: &str = "own-process";
    if std::env::args().any(|a| a == CHILD) {
        body();
        return None;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--include-ignored", "--nocapture", "--test-threads=1", CHILD])
        .output()
        .unwrap();
    Some(out)
}

fn passed(out: Option<Output>) {
    if let Some(out) = out {
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }
}

fn on_a_title_thread() -> crate::teb_peb::TebPeb {
    title_code();
    let info = crate::teb_peb::tests::bare_info(Vec::new());
    let base = address(&raw const pengvin_seh_test_base);
    // SAFETY: an image with no TLS and no entry, so nothing of it is read; `own_process` runs this
    // once, in a child of its own.
    unsafe { crate::teb_peb::set_up_process(&[(base, &info)]).unwrap() };
    install_signal_handlers().unwrap();
    let (low, high) = crate::teb_peb::stack_range().unwrap();
    crate::teb_peb::TebPeb::enter(low, high).unwrap()
}

use super::fault::install_signal_handlers;

#[test]
fn a_catch_unwinds_through_a_termination_handler_to_its_frame() {
    let _alone = RAISING.lock().unwrap_or_else(|e| e.into_inner());
    title_code();
    MODE.store(0, Ordering::SeqCst);
    let raise = export("RaiseException");
    // SAFETY: `outer` is the asm win64 function above, registered by `title_code`, and `raise` our
    // RaiseException; the unwind ends at `outer`'s landing, which returns here normally.
    let value = unsafe { pengvin_seh_test_outer(raise) };
    assert_eq!(value, 0x55, "the unwind's value, at the landing");
    assert_eq!(
        events(),
        ["catch 0xe0001234", "finally 0xe0001234", "catch unwind 0xe0001234 target true"]
    );
}

#[test]
fn a_consolidation_callback_runs_under_a_frame_that_walks_to_the_target() {
    let _alone = RAISING.lock().unwrap_or_else(|e| e.into_inner());
    title_code();
    MODE.store(1, Ordering::SeqCst);
    let raise = export("RaiseException");
    // SAFETY: as above: the registered asm `outer` and our RaiseException; the consolidated unwind
    // ends at `outer`'s landing, which returns here normally.
    let value = unsafe { pengvin_seh_test_outer(raise) };
    MODE.store(0, Ordering::SeqCst);
    assert_eq!(value, 0x55);
    assert_eq!(
        events(),
        ["catch 0xe0001234", "finally 0x80000029", "catch unwind 0x80000029 target true"]
    );
    let frames: Vec<usize> = FRAMES.iter().map(|f| f.load(Ordering::SeqCst)).collect();
    let consolidate = address(&raw const pengvin_seh_test_consolidate);
    let landing = address(&raw const pengvin_seh_test_landing);
    assert!((consolidate..consolidate + 0x40).contains(&frames[0]), "{frames:x?}");
    assert_eq!(table::find(frames[1] as u64).map(|t| t.owner), Some(Owner::Ours), "{frames:x?}");
    assert_eq!(frames[2], landing, "the walk crosses our frames to the unwind's target: {frames:x?}");
}

#[test]
fn a_back_trace_starts_at_its_caller_and_walks_the_title_frames() {
    title_code();
    let trace = export("RtlCaptureStackBackTrace");
    // SAFETY: the export is our win64 RtlCaptureStackBackTrace of this signature; a code pointer.
    let trace: unsafe extern "win64" fn(u32, u32, *mut usize, *mut u32) -> u16 = unsafe { std::mem::transmute(trace) };
    let mut frames = [0usize; 4];
    let mut hash = 0;
    // SAFETY: `frames` has room for the 4 asked and `hash` is a writable u32.
    let n = unsafe { trace(0, 4, frames.as_mut_ptr(), &mut hash) };
    assert!(n >= 1, "at least its caller");
    assert_eq!(hash, frames[..n as usize].iter().fold(0u32, |h, &f| h.wrapping_add(f as u32)));
}

static CALLERS: Mutex<String> = Mutex::new(String::new());

extern "win64" fn note_callers(_code: u32, _flags: u32, _count: usize, _arguments: usize) {
    *CALLERS.lock().unwrap_or_else(|e| e.into_inner()) = super::dispatch::title_callers(4);
}

#[test]
fn title_callers_names_the_title_frames_above_ours_innermost_first() {
    title_code();
    // SAFETY: the registered asm `outer` calls `note_callers` (a win64 fn of four arguments) where it
    // would raise, and returns normally.
    let value = unsafe { pengvin_seh_test_outer(note_callers as *const () as usize) };
    assert_eq!(value, 1, "the outer frame returned as usual");
    let base = address(&raw const pengvin_seh_test_base);
    let middle = address(&raw const pengvin_seh_test_middle_return) - base;
    let outer = address(&raw const pengvin_seh_test_outer_return) - base;
    assert_eq!(*CALLERS.lock().unwrap(), format!("+{middle:x},+{outer:x}"), "and not the test's own frame below them");
    assert_eq!(super::dispatch::title_callers(4), "", "none from a thread with no title frame on it");
}

#[test]
fn capture_and_restore_round_trip_the_registers() {
    // SAFETY: the export is our win64 RtlCaptureContext, taking a `*mut Context`; a code pointer.
    let capture: unsafe extern "win64" fn(*mut Context) = unsafe { std::mem::transmute(export("RtlCaptureContext")) };
    let mut context = Context::default();
    let seen = AtomicU32::new(0);
    // SAFETY: `context` is a writable `Context`, which the capture fills.
    unsafe { capture(&mut context) };
    if seen.fetch_add(1, Ordering::SeqCst) == 0 {
        assert_eq!(context.flags, CONTEXT_FULL_SEGMENTS);
        assert_ne!(context.rip, 0);
        context.gpr[RAX] = 0;
        // SAFETY: `context` is this thread's state captured just above, in this still-live frame.
        unsafe { frames::resume(&context, None) }
    }
    assert_eq!(seen.load(Ordering::SeqCst), 2, "the restore came back to the capture once");
}

#[test]
fn a_long_jump_takes_the_jump_buffer_registers() {
    let mut buffer = [0u8; 0x100];
    for (i, offset) in [0x08usize, 0x10, 0x18, 0x20, 0x28, 0x30, 0x38, 0x40, 0x48, 0x50].iter().enumerate() {
        buffer[*offset..offset + 8].copy_from_slice(&(0x1000 + i as u64).to_le_bytes());
    }
    buffer[0x58..0x5c].copy_from_slice(&0x1f80u32.to_le_bytes());
    buffer[0x5c..0x5e].copy_from_slice(&0x27fu16.to_le_bytes());
    buffer[0x60..0x68].copy_from_slice(&0x66u64.to_le_bytes());
    buffer[0xf0..0xf8].copy_from_slice(&0xffu64.to_le_bytes());
    let mut context = Context::default();
    // SAFETY: `buffer` is 0x100 bytes, a whole x64 `_JUMP_BUFFER` (the last field read is at 0xf0).
    unsafe { super::dispatch::jump(&mut context, buffer.as_ptr()) };
    assert_eq!([context.gpr[RBX], context.gpr[RSP], context.gpr[R15], context.rip], [0x1000, 0x1001, 0x1008, 0x1009]);
    assert_eq!((context.mxcsr, context.float.control_word), (0x1f80, 0x27f));
    assert_eq!((context.float.xmm[6].low, context.float.xmm[15].low), (0x66, 0xff));
}

fn int3_continued_by_a_vectored_handler() {
    let _teb = on_a_title_thread();
    /// # Safety
    /// The dispatcher's `ExceptionPointers` for a vectored handler.
    unsafe extern "win64" fn skip(pointers: *mut ExceptionPointers) -> i32 {
        // SAFETY: the dispatcher's live ExceptionPointers, whose context is ours to change.
        let (r, c) = unsafe { (&*(*pointers).record, &mut *(*pointers).context) };
        note(format!("{:#x} {} {}", r.code, r.address == c.rip as usize, r.count));
        c.rip += 1;
        EXCEPTION_CONTINUE_EXECUTION
    }
    extern "win64" fn host(_: *mut c_void) -> i32 {
        note("host".to_owned());
        EXCEPTION_CONTINUE_SEARCH
    }
    // SAFETY: the export is `extern "win64" fn(u32, *mut c_void) -> *mut c_void`; usize passes alike.
    let add: unsafe extern "win64" fn(u32, usize) -> usize = unsafe { std::mem::transmute(export("AddVectoredExceptionHandler")) };
    // SAFETY: `skip` is a win64 vectored handler of the expected type, a fn item; removed below.
    let handle = unsafe { add(1, skip as *const () as usize) };
    super::vectored::add_host_exception_handler(host);
    // SAFETY: the registered asm leaf above; `skip` continues its int3 past it.
    assert_eq!(unsafe { pengvin_seh_test_int3() }, 2);
    assert_eq!(events(), ["host", "0x80000003 true 1"], "ours first, then the title's, which sees a breakpoint at the int3");
    // SAFETY: the export is `extern "win64" fn(*mut c_void) -> u32`; usize passes alike.
    let remove: unsafe extern "win64" fn(usize) -> u32 = unsafe { std::mem::transmute(export("RemoveVectoredExceptionHandler")) };
    // SAFETY: `handle` is the registration just made.
    assert_eq!(unsafe { remove(handle) }, 1);
}

#[test]
fn an_int3_in_title_code_reaches_the_vectored_handlers() {
    passed(own_process("seh::tests::an_int3_in_title_code_reaches_the_vectored_handlers", int3_continued_by_a_vectored_handler));
}

fn ymm_survives_a_continued_fault() {
    let _teb = on_a_title_thread();
    /// # Safety
    /// The dispatcher's `ExceptionPointers` for a vectored handler, on a CPU with AVX.
    #[target_feature(enable = "avx")]
    unsafe extern "win64" fn clobber(pointers: *mut ExceptionPointers) -> i32 {
        // SAFETY: this function enables AVX (`target_feature`), and the test runs only where AVX2 is
        // detected; the asm declares ymm1 clobbered.
        unsafe { std::arch::asm!("vpxor ymm1, ymm1, ymm1", out("ymm1") _) };
        // SAFETY: the dispatcher's live ExceptionPointers, whose context is ours to change.
        unsafe { (*(*pointers).context).rip += 1 };
        EXCEPTION_CONTINUE_EXECUTION
    }
    // SAFETY: the export is `extern "win64" fn(u32, *mut c_void) -> *mut c_void`; usize passes alike.
    let add: unsafe extern "win64" fn(u32, usize) -> usize = unsafe { std::mem::transmute(export("AddVectoredExceptionHandler")) };
    // SAFETY: `clobber` is a win64 vectored handler of the expected type, a fn item, kept until this
    // child process exits.
    unsafe { add(1, clobber as *const () as usize) };
    let from = [0x1111_2222_3333_4444u64, 0x5555_6666_7777_8888, 0x9999_aaaa_bbbb_cccc, 0xdddd_eeee_ffff_0000];
    let mut to = [0u64; 4];
    // SAFETY: the registered asm above reads 32 bytes of `from` and writes 32 of `to`; `clobber`
    // continues its int3.
    unsafe { pengvin_seh_test_ymm(&from, &mut to) };
    assert_eq!(to, from, "the low half from the CONTEXT, the high half from the saved state");
}

#[test]
#[ignore = "hardware: needs AVX2"]
fn a_continued_fault_keeps_the_upper_halves_of_ymm() {
    assert!(std::arch::is_x86_feature_detected!("avx2"), "no AVX2 on this CPU");
    passed(own_process("seh::tests::a_continued_fault_keeps_the_upper_halves_of_ymm", ymm_survives_a_continued_fault));
}

fn bad_read_handled_by_its_frame() {
    let _teb = on_a_title_thread();
    // SAFETY: the registered asm reads [0x10], which faults in its own frame; its guard handler
    // resumes it with rax = 0x7777.
    assert_eq!(unsafe { pengvin_seh_test_guarded(0x10) }, 0x7777);
    assert_eq!(events(), ["guard 0xc0000005 [0, 16]"], "a read of 0x10");
}

#[test]
fn an_access_violation_in_title_code_reaches_its_frame_handler() {
    passed(own_process("seh::tests::an_access_violation_in_title_code_reaches_its_frame_handler", bad_read_handled_by_its_frame));
}

fn unhandled_raise() {
    title_code();
    MODE.store(2, Ordering::SeqCst);
    let raise = export("RaiseException");
    // SAFETY: nothing catches the registered asm's raise, so the dispatcher reports and aborts this
    // child process; no frame is unwound.
    unsafe { pengvin_seh_test_outer(raise) };
}

#[test]
fn an_exception_nothing_handles_is_reported_with_its_frames_then_aborts() {
    let Some(out) = own_process("seh::tests::an_exception_nothing_handles_is_reported_with_its_frames_then_aborts", unhandled_raise)
    else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stderr);
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(out.status.signal(), Some(libc::SIGABRT), "{text}");
    let middle = address(&raw const pengvin_seh_test_middle) - address(&raw const pengvin_seh_test_base);
    let outer = pengvin_seh_test_outer as *const () as usize - address(&raw const pengvin_seh_test_base);
    assert!(text.contains("[seh] unhandled exception 0xe0001234 at "), "{text}");
    let frames: Vec<&str> = text.lines().filter(|l| l.starts_with("  frame ")).collect();
    assert!(frames.len() >= 2, "{text}");
    let offset = |line: &str| usize::from_str_radix(line.rsplit("seh-test+0x").next().unwrap().trim_end_matches(')'), 16).ok();
    assert!(offset(frames[0]).is_some_and(|o| o > middle), "the raising frame first: {text}");
    assert!(offset(frames[1]).is_some_and(|o| o > outer && o < middle), "then its caller: {text}");
    assert!(text.contains("[seh] exception 0xe0001234 unhandled - aborting"), "{text}");
}

fn fault_in_our_code() {
    let _teb = on_a_title_thread();
    // SAFETY: none: this fault is the test.
    unsafe { std::ptr::read_volatile(0x18 as *const u64) };
}

#[test]
fn a_fault_in_our_own_code_goes_to_the_handler_before_ours() {
    let Some(out) = own_process("seh::tests::a_fault_in_our_own_code_goes_to_the_handler_before_ours", fault_in_our_code) else {
        return;
    };
    use std::os::unix::process::ExitStatusExt;
    let text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.signal(), Some(libc::SIGSEGV), "the default action, as without us: {text}");
    assert!(!text.contains("[seh]"), "{text}");
}

fn stack_overflow_in_our_code() {
    let _teb = on_a_title_thread();
    fn deep(n: u64) -> u64 {
        let pad = [n; 64];
        std::hint::black_box(&pad);
        if std::hint::black_box(n) == u64::MAX { 0 } else { deep(n + 1) + pad[3] }
    }
    std::thread::Builder::new().name("overflows".into()).spawn(|| deep(0)).unwrap().join().unwrap();
}

#[test]
fn a_stack_overflow_still_reaches_rusts_guard_page_handler() {
    let Some(out) = own_process("seh::tests::a_stack_overflow_still_reaches_rusts_guard_page_handler", stack_overflow_in_our_code)
    else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("thread 'overflows'") && text.contains("has overflowed its stack"), "{text}");
}

use pengvin_linux::thread::unwind::{self as walker, Copied, How, Objects, Registers, Step};

fn copied(words: usize, values: &[(usize, u64)]) -> Vec<u8> {
    let mut bytes = vec![0u8; words * 8];
    for &(at, value) in values {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[test]
fn a_copied_stack_unwinds_through_title_frames_by_pdata() {
    title_code();
    let middle_return = address(&raw const pengvin_seh_test_middle_return) as u64;
    let outer_return = address(&raw const pengvin_seh_test_outer_return) as u64;
    let base = 0x7000_0000u64;
    // Stopped in the middle frame after its call (rsp = base): `sub rsp, 0x28` above it, then the
    // outer frame's `sub rsp, 0x20` and `push rbx`, then a return outside every table.
    let values = [(0x28, outer_return), (0x50, 0xbbbb), (0x58, 0xdead_0000)];
    let bytes = copied(12, &values);
    let stack = Copied { base, bytes: &bytes };
    let mut regs = Registers { rip: middle_return, ..Registers::default() };
    regs.gpr[RSP] = base;
    assert_eq!(super::stacks::step(&mut regs, &stack), Step::Stepped);
    assert_eq!((regs.rip, regs.rsp()), (outer_return, base + 0x30));
    assert_eq!(super::stacks::step(&mut regs, &stack), Step::Stepped);
    assert_eq!((regs.rip, regs.rsp(), regs.gpr[RBX]), (0xdead_0000, base + 0x60, 0xbbbb));
    assert_eq!(super::stacks::step(&mut regs, &stack), Step::NotMine, "outside every table");
    let name = super::stacks::name(outer_return).unwrap();
    assert!(name.starts_with("seh-test+0x"), "{name}");

    let short = Copied { base, bytes: &bytes[..0x58] };
    let mut regs = Registers { rip: middle_return, ..Registers::default() };
    regs.gpr[RSP] = base;
    assert_eq!(super::stacks::step(&mut regs, &short), Step::Stepped);
    assert_eq!(super::stacks::step(&mut regs, &short), Step::End("stack cut"), "one word short");
}

static WALKED: Mutex<Option<walker::Walk>> = Mutex::new(None);

/// # Safety
/// Test machinery: it views this thread's live stack, from rsp to its top, as initialised bytes,
/// which the test's frames (all written by the calls that made them) are taken to be.
unsafe extern "win64" fn walk_from_here(_: u32, _: u32, _: u64, _: u64) {
    let top = pengvin_linux::sys::stack().unwrap().end as u64;
    // SAFETY: `getcontext` fills `uc`; the stack from rsp to its top is this thread's own, read as
    // the function's contract says.
    let (regs, bytes) = unsafe {
        let mut uc: libc::ucontext_t = std::mem::zeroed();
        libc::getcontext(&mut uc);
        let regs = Registers::from_context(&uc);
        let len = (top - regs.rsp()) as usize;
        (regs, std::slice::from_raw_parts(regs.rsp() as *const u8, len).to_vec())
    };
    let walk = walker::walk(regs, &Copied { base: regs.rsp(), bytes: &bytes }, &Objects::load());
    *WALKED.lock().unwrap() = Some(walk);
}

#[test]
fn a_title_frame_under_our_frames_is_reached() {
    title_code();
    super::stacks::register();
    // SAFETY: the registered asm `outer` calls `walk_from_here` (a win64 fn of four arguments) where
    // it would raise, and returns normally.
    assert_eq!(unsafe { pengvin_seh_test_outer(walk_from_here as *const () as usize) }, 1);
    let walk = WALKED.lock().unwrap().take().unwrap();
    let middle_return = address(&raw const pengvin_seh_test_middle_return) as u64;
    let outer_return = address(&raw const pengvin_seh_test_outer_return) as u64;
    let at = walk.frames.iter().position(|f| f.pc == middle_return).unwrap_or_else(|| panic!("{walk:x?}"));
    assert_eq!(walk.frames[at].how, How::Cfi, "our frame's CFI reaches the title's: {walk:x?}");
    assert_eq!((walk.frames[at + 1].pc, walk.frames[at + 1].how), (outer_return, How::Foreign), "{walk:x?}");
    assert_eq!(walk.frames[at + 2].how, How::Foreign, "the title's .pdata reaches ours: {walk:x?}");
    assert!(table::find(walk.frames[at + 2].pc).is_none(), "{walk:x?}");
    assert!(walk.frames[at + 3..].iter().all(|f| f.how == How::Cfi), "{walk:x?}");
    assert_eq!(walk.end, None, "{walk:x?}");
}

#[test]
fn a_pc_in_a_table_over_unreadable_memory_ends_the_walk_by_name() {
    const PAGE: usize = 0x1000;
    // SAFETY: three fresh pages of our own.
    let pages = unsafe {
        libc::mmap(std::ptr::null_mut(), 3 * PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
    } as usize;
    assert_ne!(pages as *mut c_void, libc::MAP_FAILED);
    let (code, readable, entries) = (pages, pages + PAGE, pages + 2 * PAGE);
    // SAFETY: inside the pages just mapped. An empty UNWIND_INFO (version 1) at rva 0x1000, the
    // entry naming it for code+0..0x100, and in the last page one for code+0x200..0x300.
    let slots = unsafe {
        (readable as *mut [u8; 4]).write([1, 0, 0, 0]);
        let in_readable = (readable + 0x100) as *mut RuntimeFunction;
        in_readable.write(RuntimeFunction { begin: 0, end: 0x100, unwind: 0x1000 });
        let in_last = entries as *mut RuntimeFunction;
        in_last.write(RuntimeFunction { begin: 0x200, end: 0x300, unwind: 0x1000 });
        [
            table::add_functions(in_readable, 1, code, "unreadable code", table::Owner::Title).unwrap(),
            table::add_functions(in_last, 1, code, "unreadable entries", table::Owner::Title).unwrap(),
        ]
    };
    // SAFETY: the code page and the last page become unreadable; a read in place would fault.
    unsafe {
        assert_eq!(libc::mprotect(code as *mut c_void, PAGE, libc::PROT_NONE), 0);
        assert_eq!(libc::mprotect(entries as *mut c_void, PAGE, libc::PROT_NONE), 0);
    }
    let bytes = copied(4, &[]);
    let stack = Copied { base: 0x7000_0000, bytes: &bytes };
    for (pc, what) in [(code + 0x10, "the code, for its epilog"), (code + 0x210, "the table's entries")] {
        let mut regs = Registers { rip: pc as u64, ..Registers::default() };
        regs.gpr[RSP] = stack.base;
        assert_eq!(super::stacks::step(&mut regs, &stack), Step::End("unreadable unwind data"), "{what}");
    }
    for slot in slots {
        table::remove_image(slot);
    }
    // SAFETY: the pages mapped above, no longer named by any table.
    unsafe { libc::munmap(pages as *mut c_void, 3 * PAGE) };
}
