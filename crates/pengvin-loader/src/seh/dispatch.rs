//! The walk reads the title's frames only: it ends at the first return address outside every function table. A title frame under a frame of ours is not reached.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::frames::{self, COOKIE, Through};
use super::table;
use super::unwind::{Memory, Process, virtual_unwind};
use super::*;

pub(crate) unsafe extern "C" fn raise_exception(caller: &mut Context) -> ! {
    let count = (caller.gpr[R8] as u32).min(15) as usize;
    let arguments = caller.gpr[R9] as *const usize;
    let mut information = [0usize; 15];
    if !arguments.is_null() {
        // SAFETY: the caller's `count` arguments.
        unsafe { std::ptr::copy_nonoverlapping(arguments, information.as_mut_ptr(), count) };
    }
    let flags = caller.gpr[RDX] as u32 & EXCEPTION_NONCONTINUABLE;
    let mut record = ExceptionRecord::new(caller.gpr[RCX] as u32, flags, caller.rip as usize, &information[..count]);
    // SAFETY: the caller's context, captured on this thread's stack.
    unsafe { dispatch(&mut record, caller, None) }
}

pub(crate) unsafe extern "C" fn rtl_raise_exception(caller: &mut Context) -> ! {
    // SAFETY: the caller's record.
    let Some(record) = (unsafe { (caller.gpr[RCX] as *mut ExceptionRecord).as_mut() }) else {
        report::abort("RtlRaiseException without a record")
    };
    record.address = caller.rip as usize;
    // SAFETY: as above.
    unsafe { dispatch(record, caller, None) }
}

/// # Safety
/// `context` is this thread's, captured where the exception was raised.
pub(crate) unsafe fn dispatch(record: &mut ExceptionRecord, context: &mut Context, state: Option<(*const u8, bool)>) -> ! {
    frames::register();
    // SAFETY: the caller's contract.
    if unsafe { dispatch_exception(record, context) } {
        // SAFETY: a handler's context to continue at.
        unsafe { frames::resume(context, state) }
    }
    let mut pointers = ExceptionPointers { record, context };
    let filter = unhandled_exception_filter as *const () as usize;
    // SAFETY: our filter, called through the frame that shows the exception's context.
    let verdict = unsafe { frames::call(Through::Exception, filter, context, [&raw mut pointers as usize, 0, 0, 0], 0) } as i32;
    if verdict == EXCEPTION_CONTINUE_EXECUTION {
        // SAFETY: as above.
        unsafe { frames::resume(context, state) }
    }
    report::abort(&format!("exception {:#010x} unhandled", record.code))
}

/// # Safety
/// As [`dispatch`].
unsafe fn dispatch_exception(record: &mut ExceptionRecord, context: &mut Context) -> bool {
    let mut pointers = ExceptionPointers { record, context };
    for routine in vectored::routines() {
        // SAFETY: a handler the title registered, called as Windows calls it.
        let verdict = unsafe { frames::call(Through::Exception, routine, context, [&raw mut pointers as usize, 0, 0, 0], 0) };
        if verdict as i32 == EXCEPTION_CONTINUE_EXECUTION {
            return true;
        }
    }
    let memory = Process::new();
    let (low, high) = bounds();
    let mut walk = *context;
    let mut nested = 0u64;
    for _ in 0..4096 {
        let pc = walk.rip;
        let Some(found) = table::find(pc) else {
            break;
        };
        let Some(function) = found.function(pc as usize) else {
            let Some(ret) = memory.read(walk.rsp()) else {
                break;
            };
            walk.rip = ret;
            walk.gpr[RSP] += 8;
            continue;
        };
        // SAFETY: the entry the table answered for `pc`.
        let step = unsafe { virtual_unwind(UNW_FLAG_EHANDLER, found.base as u64, pc, function, &mut walk, None, &memory) };
        let Ok(step) = step else {
            break;
        };
        if step.establisher < low || step.establisher >= high || step.establisher & 7 != 0 {
            record.flags |= EXCEPTION_STACK_INVALID;
            break;
        }
        if step.handler != 0 {
            let mut dc = DispatcherContext {
                control_pc: pc,
                image_base: found.base as u64,
                function_entry: function,
                establisher_frame: step.establisher,
                context: &mut walk,
                language_handler: step.handler,
                handler_data: step.handler_data as *mut c_void,
                ..DispatcherContext::default()
            };
            let arguments = [record as *mut ExceptionRecord as usize, step.establisher as usize, context as *mut Context as usize, &raw mut dc as usize];
            // SAFETY: the frame's language handler, called as Windows calls it, under a frame that
            // shows the exception's context and answers a nested exception with `dc`.
            let disposition = unsafe { frames::call(Through::Exception, step.handler, context, arguments, &raw mut dc as usize) } as i32;
            if nested == step.establisher {
                record.flags &= !EXCEPTION_NESTED_CALL;
                nested = 0;
            }
            match disposition {
                DISPOSITION_CONTINUE_EXECUTION if record.flags & EXCEPTION_NONCONTINUABLE == 0 => return true,
                DISPOSITION_CONTINUE_EXECUTION => {
                    let mut again = ExceptionRecord::new(STATUS_NONCONTINUABLE_EXCEPTION, EXCEPTION_NONCONTINUABLE, record.address, &[]);
                    again.record = record;
                    // SAFETY: the same thread and context.
                    unsafe { dispatch(&mut again, context, None) }
                }
                DISPOSITION_CONTINUE_SEARCH => {}
                DISPOSITION_NESTED_EXCEPTION => {
                    record.flags |= EXCEPTION_NESTED_CALL;
                    nested = nested.max(dc.establisher_frame);
                }
                _ => {
                    let mut again = ExceptionRecord::new(STATUS_INVALID_DISPOSITION, EXCEPTION_NONCONTINUABLE, record.address, &[]);
                    again.record = record;
                    // SAFETY: as above.
                    unsafe { dispatch(&mut again, context, None) }
                }
            }
        }
        if walk.rip == 0 {
            break;
        }
    }
    false
}

fn bounds() -> (u64, u64) {
    crate::teb_peb::stack_range().map_or((0, u64::MAX), |(low, high)| (low as u64, high as u64))
}

pub(crate) unsafe extern "C" fn rtl_unwind_ex(caller: &mut Context) -> ! {
    let memory = Process::new();
    let stack = |n: u64| memory.read(caller.rsp() + 0x20 + 8 * n).unwrap_or(0);
    let (scratch, history) = (stack(0) as *mut Context, stack(1) as *mut c_void);
    // SAFETY: the caller's arguments, as `RtlUnwindEx` takes them.
    unsafe { unwind(caller.gpr[RCX], caller.gpr[RDX], caller.gpr[R8] as *mut ExceptionRecord, caller.gpr[R9], caller, scratch, history) }
}

pub(crate) unsafe extern "C" fn rtl_unwind(caller: &mut Context) -> ! {
    // SAFETY: as above.
    unsafe {
        let (frame, ip, record, value) = (caller.gpr[RCX], caller.gpr[RDX], caller.gpr[R8] as *mut ExceptionRecord, caller.gpr[R9]);
        unwind(frame, ip, record, value, caller, std::ptr::null_mut(), std::ptr::null_mut())
    }
}

/// # Safety
/// `start` is this thread's, captured by the caller of `RtlUnwindEx`; `record` and `scratch`
/// are null or valid.
unsafe fn unwind(
    target_frame: u64,
    target_ip: u64,
    record: *mut ExceptionRecord,
    value: u64,
    start: &Context,
    scratch: *mut Context,
    history: *mut c_void,
) -> ! {
    frames::register();
    let mut own_record = ExceptionRecord::new(STATUS_UNWIND, 0, start.rip as usize, &[]);
    // SAFETY: the caller's contract.
    let record = unsafe { record.as_mut() }.unwrap_or(&mut own_record);
    record.flags |= EXCEPTION_UNWINDING | if target_frame == 0 { EXCEPTION_EXIT_UNWIND } else { 0 };
    let mut own_context = Context::default();
    // SAFETY: as above.
    let context = unsafe { scratch.as_mut() }.unwrap_or(&mut own_context);
    *context = *start;
    let memory = Process::new();
    let (low, high) = bounds();
    let mut dc = DispatcherContext { target_ip, history_table: history, ..DispatcherContext::default() };
    loop {
        let mut next = *context;
        let pc = context.rip;
        let Some(found) = table::find(pc) else {
            if target_frame == 0 {
                break;
            }
            report::abort(&format!("an unwind to frame {target_frame:#x} reached {} before it", report::place(pc)))
        };
        dc.control_pc = pc;
        dc.image_base = found.base as u64;
        match found.function(pc as usize) {
            None => {
                dc.function_entry = std::ptr::null();
                dc.establisher_frame = context.rsp();
                dc.language_handler = 0;
                dc.handler_data = std::ptr::null_mut();
                let Some(ret) = memory.read(context.rsp()) else {
                    report::abort("an unwind lost the stack")
                };
                next.rip = ret;
                next.gpr[RSP] += 8;
            }
            Some(function) => {
                // SAFETY: the entry the table answered for `pc`.
                let step = unsafe { virtual_unwind(UNW_FLAG_UHANDLER, dc.image_base, pc, function, &mut next, None, &memory) };
                let Ok(step) = step else {
                    report::abort(&format!("an unwind could not step {}", report::place(pc)))
                };
                dc.function_entry = function;
                dc.establisher_frame = step.establisher;
                dc.language_handler = step.handler;
                dc.handler_data = step.handler_data as *mut c_void;
            }
        }
        dc.context = context;
        loop {
            let frame = dc.establisher_frame;
            if frame < low || frame >= high || frame & 7 != 0 {
                record.flags |= EXCEPTION_STACK_INVALID;
                report::abort(&format!("an unwind found the frame {frame:#x} outside this thread's stack"))
            }
            if dc.language_handler == 0 {
                break;
            }
            if target_frame != 0 && frame > target_frame {
                report::abort(&format!("an unwind passed its target frame {target_frame:#x} (at {frame:#x})"))
            }
            if frame == target_frame {
                record.flags |= EXCEPTION_TARGET_UNWIND;
            }
            let arguments = [record as *mut ExceptionRecord as usize, frame as usize, dc.context as usize, &raw mut dc as usize];
            // SAFETY: the frame's language handler, as Windows calls it during an unwind, under a
            // frame that shows our caller and answers a collided unwind with `dc`.
            let disposition = unsafe { frames::call(Through::Unwind, dc.language_handler, start, arguments, &raw mut dc as usize) } as i32;
            record.flags &= !(EXCEPTION_COLLIDED_UNWIND | EXCEPTION_TARGET_UNWIND);
            match disposition {
                DISPOSITION_CONTINUE_SEARCH => break,
                DISPOSITION_COLLIDED_UNWIND => {
                    // Another unwind was under way through here: go on from where it stood,
                    // calling its frame's handler again with the collision flagged.
                    // SAFETY: the context of the unwind the handler copied `dc` from.
                    *context = unsafe { *dc.context };
                    next = *context;
                    dc.context = context;
                    // SAFETY: that unwind's entry for its frame.
                    if let Some(function) = unsafe { dc.function_entry.as_ref() } {
                        // SAFETY: `function` is the collided unwind's table entry for its frame
                        // in the image at `dc.image_base`, as that unwind looked it up.
                        let _ = unsafe { virtual_unwind(UNW_FLAG_NHANDLER, dc.image_base, dc.control_pc, function, &mut next, None, &memory) };
                    } else if let Some(ret) = memory.read(next.rsp()) {
                        next.rip = ret;
                        next.gpr[RSP] += 8;
                    }
                    record.flags |= EXCEPTION_COLLIDED_UNWIND;
                }
                other => report::abort(&format!("a termination handler answered {other} during an unwind")),
            }
        }
        if target_frame != 0 && dc.establisher_frame == target_frame {
            break;
        }
        *context = next;
        if context.rip == 0 {
            break;
        }
    }
    context.gpr[RAX] = value;
    context.rip = target_ip;
    // SAFETY: the target's context, on this thread's stack.
    unsafe { restore(context, Some(record)) }
}

/// # Safety
/// `context` is a state of this thread to continue at.
pub(crate) unsafe fn restore(context: &mut Context, record: Option<&mut ExceptionRecord>) -> ! {
    match record {
        Some(record) if record.code == STATUS_LONGJUMP && record.count >= 1 => {
            // SAFETY: `_JUMP_BUFFER` as `setjmp` filled it.
            unsafe { jump(context, record.information[0] as *const u8) };
        }
        Some(record) if record.code == STATUS_UNWIND_CONSOLIDATE && record.count >= 1 => {
            let callback = record.information[0];
            let record = record as *mut ExceptionRecord as usize;
            // SAFETY: the callback the unwind's caller named (`__CxxCallCatchBlock`), run under a
            // frame that shows the target, as Windows' `RcConsolidateFrames` does.
            context.rip = unsafe { frames::call(Through::Frame, callback, context, [record, 0, 0, 0], 0) };
        }
        _ => {}
    }
    // SAFETY: the caller's contract.
    unsafe { frames::resume(context, None) }
}

/// # Safety
/// `buffer` is a `_JUMP_BUFFER`.
pub(super) unsafe fn jump(context: &mut Context, buffer: *const u8) {
    // SAFETY: the caller's contract; the x64 `_JUMP_BUFFER` layout.
    unsafe {
        let at = |offset: usize| (buffer.add(offset) as *const u64).read_unaligned();
        for (offset, reg) in [(0x08, RBX), (0x10, RSP), (0x18, RBP), (0x20, RSI), (0x28, RDI), (0x30, R12), (0x38, R13), (0x40, R14), (0x48, R15)] {
            context.gpr[reg] = at(offset);
        }
        context.rip = at(0x50);
        context.mxcsr = (buffer.add(0x58) as *const u32).read_unaligned();
        context.float.mxcsr = context.mxcsr;
        context.float.control_word = (buffer.add(0x5c) as *const u16).read_unaligned();
        for i in 0..10 {
            context.float.xmm[6 + i] = (buffer.add(0x60 + 16 * i) as *const M128).read_unaligned();
        }
    }
}

pub(crate) unsafe extern "C" fn capture_stack_back_trace(caller: &mut Context) -> u64 {
    let (skip, count) = (caller.gpr[RCX] as u32 as usize, caller.gpr[RDX] as u32 as usize);
    let (out, hash) = (caller.gpr[R8] as *mut usize, caller.gpr[R9] as *mut u32);
    if out.is_null() {
        return 0;
    }
    let mut written = 0usize;
    let mut sum = 0u32;
    let mut walk = *caller;
    for (i, pc) in frames_from(&mut walk).take(skip + count.min(u16::MAX as usize)).enumerate() {
        if i < skip {
            continue;
        }
        // SAFETY: the caller's array of `count` entries.
        unsafe { out.add(written).write(pc as usize) };
        sum = sum.wrapping_add(pc as u32);
        written += 1;
    }
    if !hash.is_null() {
        // SAFETY: the caller's out parameter.
        unsafe { hash.write(sum) };
    }
    written as u64
}

pub(crate) fn frames_from(context: &mut Context) -> impl Iterator<Item = u64> + '_ {
    let memory = Process::new();
    let mut done = false;
    std::iter::from_fn(move || {
        if done || context.rip == 0 {
            return None;
        }
        let pc = context.rip;
        let Some(found) = table::find(pc) else {
            done = true;
            return Some(pc);
        };
        let stepped = match found.function(pc as usize) {
            // SAFETY: the entry the table answered for `pc`.
            Some(function) => unsafe { virtual_unwind(UNW_FLAG_NHANDLER, found.base as u64, pc, function, context, None, &memory) }.is_ok(),
            None => memory.read(context.rsp()).map(|ret| {
                context.rip = ret;
                context.gpr[RSP] += 8;
            }).is_some(),
        };
        done = !stepped;
        Some(pc)
    })
}

#[inline(never)]
fn first_title_context() -> Option<Context> {
    use std::ffi::c_int;
    unsafe extern "C" {
        fn _Unwind_Backtrace(trace: extern "C" fn(*mut c_void, *mut c_void) -> c_int, arg: *mut c_void) -> c_int;
        fn _Unwind_GetIP(context: *mut c_void) -> usize;
        fn _Unwind_GetGR(context: *mut c_void, index: c_int) -> usize;
        fn _Unwind_GetCFA(context: *mut c_void) -> usize;
    }
    extern "C" fn step(unwind: *mut c_void, arg: *mut c_void) -> c_int {
        // SAFETY: `arg` is `first` below, alive for the walk.
        let first = unsafe { &mut *arg.cast::<Option<Context>>() };
        // SAFETY: the unwinder's context for this frame.
        let ip = unsafe { _Unwind_GetIP(unwind) } as u64;
        if ip == 0 {
            return 5;
        }
        if !table::is_title_code(ip) {
            return 0;
        }
        let mut context = Context { rip: ip, ..Default::default() };
        // The callee's canonical frame address: this frame's rsp once that call returned.
        // SAFETY: as above.
        context.gpr[RSP] = unsafe { _Unwind_GetCFA(unwind) } as u64;
        for (dwarf, reg) in [(3, RBX), (6, RBP), (12, R12), (13, R13), (14, R14), (15, R15)] {
            // SAFETY: as above; registers our frames keep, which the unwinder always holds.
            context.gpr[reg] = unsafe { _Unwind_GetGR(unwind, dwarf) } as u64;
        }
        *first = Some(context);
        5
    }
    let mut first: Option<Context> = None;
    // SAFETY: walks this thread's own stack; `step` only reads each frame's registers.
    unsafe { _Unwind_Backtrace(step, (&raw mut first).cast()) };
    first
}

/// Only `rsp` and the registers our frames keep (`rbx`, `rbp`, `r12`-`r15`) are carried over; a frame found by `rsi` or `rdi` ends the walk early or wrong.
#[inline(never)]
pub fn title_callers(max: usize) -> String {
    let Some(mut context) = first_title_context() else {
        return String::new();
    };
    let mut out = String::new();
    for pc in frames_from(&mut context).take_while(|&pc| table::is_title_code(pc)).take(max) {
        let Some(found) = table::find(pc) else { break };
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&format!("+{:x}", pc as usize - found.base));
    }
    out
}

/// # Safety
/// `establisher` is the establisher frame of one of [`frames`]'s frames.
unsafe fn cookie(establisher: u64) -> *mut DispatcherContext {
    // SAFETY: the caller's contract.
    unsafe { ((establisher + COOKIE) as *const *mut DispatcherContext).read() }
}

pub(crate) unsafe extern "win64" fn nested_exception_handler(
    record: *mut ExceptionRecord,
    establisher: u64,
    _context: *mut Context,
    dc: *mut DispatcherContext,
) -> i32 {
    // SAFETY: the dispatch's own arguments.
    let (record, dc) = unsafe { (&*record, &mut *dc) };
    // SAFETY: as above.
    let outer = unsafe { cookie(establisher) };
    if record.flags & (EXCEPTION_UNWINDING | EXCEPTION_EXIT_UNWIND) != 0 || outer.is_null() {
        return DISPOSITION_CONTINUE_SEARCH;
    }
    // SAFETY: the outer dispatch's context, alive while its handler runs.
    dc.establisher_frame = unsafe { (*outer).establisher_frame };
    DISPOSITION_NESTED_EXCEPTION
}

pub(crate) unsafe extern "win64" fn collided_unwind_handler(
    record: *mut ExceptionRecord,
    establisher: u64,
    _context: *mut Context,
    dc: *mut DispatcherContext,
) -> i32 {
    // SAFETY: the unwind's own arguments.
    let (record, dc) = unsafe { (&*record, &mut *dc) };
    // SAFETY: as above.
    let outer = unsafe { cookie(establisher) };
    if record.flags & (EXCEPTION_UNWINDING | EXCEPTION_EXIT_UNWIND) == 0 || outer.is_null() {
        return DISPOSITION_CONTINUE_SEARCH;
    }
    // SAFETY: the outer unwind's context, alive while its termination handler runs.
    let outer = unsafe { &*outer };
    *dc = DispatcherContext { target_ip: dc.target_ip, ..*outer };
    DISPOSITION_COLLIDED_UNWIND
}

static HOST_FILTER: AtomicUsize = AtomicUsize::new(0);

static TITLE_FILTER: AtomicUsize = AtomicUsize::new(0);

pub fn set_unhandled_exception_filter(filter: extern "system" fn(*const c_void) -> i32) {
    HOST_FILTER.store(filter as usize, Ordering::Release);
}

pub(crate) unsafe extern "win64" fn unhandled_exception_filter(pointers: *mut ExceptionPointers) -> i32 {
    if let filter @ 1.. = HOST_FILTER.load(Ordering::Acquire) {
        // SAFETY: registered through `set_unhandled_exception_filter`.
        let filter: extern "system" fn(*const c_void) -> i32 = unsafe { std::mem::transmute(filter) };
        return filter(pointers as *const c_void);
    }
    // SAFETY: the exception being dispatched.
    unsafe { report::unhandled(pointers) };
    match TITLE_FILTER.load(Ordering::Acquire) {
        0 => EXCEPTION_EXECUTE_HANDLER,
        filter => {
            // SAFETY: the title's filter, as it gave it.
            let filter: unsafe extern "win64" fn(*mut ExceptionPointers) -> i32 = unsafe { std::mem::transmute(filter) };
            // SAFETY: as above.
            unsafe { filter(pointers) }
        }
    }
}

unsafe extern "win64" fn set_title_unhandled_exception_filter(filter: usize) -> usize {
    TITLE_FILTER.swap(filter, Ordering::AcqRel)
}

unsafe extern "win64" fn raise_fail_fast_exception(record: *mut ExceptionRecord, _context: *mut Context, _flags: u32) -> ! {
    // SAFETY: the caller's record, or null.
    let code = unsafe { record.as_ref() }.map_or(STATUS_STACK_BUFFER_OVERRUN, |r| r.code);
    report::abort(&format!("the title failed fast with {code:#010x}"))
}

pub(crate) fn export(function: &str) -> Option<*const c_void> {
    match function {
        "UnhandledExceptionFilter" => Some(unhandled_exception_filter as *const c_void),
        "SetUnhandledExceptionFilter" => Some(set_title_unhandled_exception_filter as *const c_void),
        "RaiseFailFastException" => Some(raise_fail_fast_exception as *const c_void),
        _ => None,
    }
}
