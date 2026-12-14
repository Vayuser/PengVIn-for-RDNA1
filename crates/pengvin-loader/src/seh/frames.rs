//! The context an entry point captures is its caller's at the return address, so a walk starts in title code.
//! Each handler frame has unwind data of its own, so a walk crosses our Rust frames in one step.

use std::ffi::c_void;
use std::sync::Once;

use super::table::{self, Owner};
use super::{Context, RuntimeFunction};

macro_rules! frames_asm {
    ($($operand:tt)*) => {
        core::arch::global_asm!(
            ".text",
            ".p2align 4",
            ".globl pengvin_seh_base",
            "pengvin_seh_base:",

            ".globl pengvin_seh_capture_context",
            "pengvin_seh_capture_context:",
            "mov [rcx + 0x78], rax",
            "mov [rcx + 0x80], rcx",
            "mov [rcx + 0x88], rdx",
            "mov [rcx + 0x90], rbx",
            "lea rax, [rsp + 8]",
            "mov [rcx + 0x98], rax",
            "mov [rcx + 0xa0], rbp",
            "mov [rcx + 0xa8], rsi",
            "mov [rcx + 0xb0], rdi",
            "mov [rcx + 0xb8], r8",
            "mov [rcx + 0xc0], r9",
            "mov [rcx + 0xc8], r10",
            "mov [rcx + 0xd0], r11",
            "mov [rcx + 0xd8], r12",
            "mov [rcx + 0xe0], r13",
            "mov [rcx + 0xe8], r14",
            "mov [rcx + 0xf0], r15",
            "mov rax, [rsp]",
            "mov [rcx + 0xf8], rax",
            "pushfq",
            "pop rax",
            "mov [rcx + 0x44], eax",
            "mov dword ptr [rcx + 0x30], 0x10000f",
            "mov word ptr [rcx + 0x38], cs",
            "mov word ptr [rcx + 0x3a], ds",
            "mov word ptr [rcx + 0x3c], es",
            "mov word ptr [rcx + 0x3e], fs",
            "mov word ptr [rcx + 0x40], gs",
            "mov word ptr [rcx + 0x42], ss",
            "stmxcsr [rcx + 0x34]",
            "stmxcsr [rcx + 0x118]",
            "fnstcw [rcx + 0x100]",
            "movups [rcx + 0x1a0], xmm0",
            "movups [rcx + 0x1b0], xmm1",
            "movups [rcx + 0x1c0], xmm2",
            "movups [rcx + 0x1d0], xmm3",
            "movups [rcx + 0x1e0], xmm4",
            "movups [rcx + 0x1f0], xmm5",
            "movups [rcx + 0x200], xmm6",
            "movups [rcx + 0x210], xmm7",
            "movups [rcx + 0x220], xmm8",
            "movups [rcx + 0x230], xmm9",
            "movups [rcx + 0x240], xmm10",
            "movups [rcx + 0x250], xmm11",
            "movups [rcx + 0x260], xmm12",
            "movups [rcx + 0x270], xmm13",
            "movups [rcx + 0x280], xmm14",
            "movups [rcx + 0x290], xmm15",
            "mov rax, [rcx + 0x78]",
            "ret",

            ".globl pengvin_seh_restore_xstate",
            "pengvin_seh_restore_xstate:",
            "test edx, edx",
            "jz 2f",
            "mov eax, -1",
            "mov edx, -1",
            "xrstor64 [rsi]",
            "jmp pengvin_seh_restore",
            "2:",
            "fxrstor64 [rsi]",

            // pengvin_seh_restore(rdi = CONTEXT): never returns; the floating-point state only with CONTEXT_FLOATING_POINT.
            ".globl pengvin_seh_restore",
            "pengvin_seh_restore:",
            "and rsp, -16",
            "sub rsp, 0x30",
            "mov rax, [rdi + 0xf8]",
            "mov [rsp], rax",
            "xor eax, eax",
            "mov ax, cs",
            "mov [rsp + 8], rax",
            "mov eax, [rdi + 0x44]",
            "and eax, 0x250dd5",
            "or eax, 2",
            "mov [rsp + 16], rax",
            "mov rax, [rdi + 0x98]",
            "mov [rsp + 24], rax",
            "xor eax, eax",
            "mov ax, ss",
            "mov [rsp + 32], rax",
            "test byte ptr [rdi + 0x30], 8",
            "jz 3f",
            "ldmxcsr [rdi + 0x34]",
            "fldcw [rdi + 0x100]",
            "movups xmm0, [rdi + 0x1a0]",
            "movups xmm1, [rdi + 0x1b0]",
            "movups xmm2, [rdi + 0x1c0]",
            "movups xmm3, [rdi + 0x1d0]",
            "movups xmm4, [rdi + 0x1e0]",
            "movups xmm5, [rdi + 0x1f0]",
            "movups xmm6, [rdi + 0x200]",
            "movups xmm7, [rdi + 0x210]",
            "movups xmm8, [rdi + 0x220]",
            "movups xmm9, [rdi + 0x230]",
            "movups xmm10, [rdi + 0x240]",
            "movups xmm11, [rdi + 0x250]",
            "movups xmm12, [rdi + 0x260]",
            "movups xmm13, [rdi + 0x270]",
            "movups xmm14, [rdi + 0x280]",
            "movups xmm15, [rdi + 0x290]",
            "3:",
            "mov rax, [rdi + 0x78]",
            "mov rcx, [rdi + 0x80]",
            "mov rdx, [rdi + 0x88]",
            "mov rbx, [rdi + 0x90]",
            "mov rbp, [rdi + 0xa0]",
            "mov rsi, [rdi + 0xa8]",
            "mov r8, [rdi + 0xb8]",
            "mov r9, [rdi + 0xc0]",
            "mov r10, [rdi + 0xc8]",
            "mov r11, [rdi + 0xd0]",
            "mov r12, [rdi + 0xd8]",
            "mov r13, [rdi + 0xe0]",
            "mov r14, [rdi + 0xe8]",
            "mov r15, [rdi + 0xf0]",
            "mov rdi, [rdi + 0xb0]",
            "iretq",

            ".macro pengvin_seh_entry name, target",
            ".globl \\name",
            "\\name:",
            "sub rsp, 0x4d8",
            "mov [rsp + 0x78], rax",
            "mov [rsp + 0x80], rcx",
            "mov [rsp + 0x88], rdx",
            "mov [rsp + 0x90], rbx",
            "mov [rsp + 0xa0], rbp",
            "mov [rsp + 0xa8], rsi",
            "mov [rsp + 0xb0], rdi",
            "mov [rsp + 0xb8], r8",
            "mov [rsp + 0xc0], r9",
            "mov [rsp + 0xc8], r10",
            "mov [rsp + 0xd0], r11",
            "mov [rsp + 0xd8], r12",
            "mov [rsp + 0xe0], r13",
            "mov [rsp + 0xe8], r14",
            "mov [rsp + 0xf0], r15",
            "lea rax, [rsp + 0x4e0]",
            "mov [rsp + 0x98], rax",
            "mov rax, [rsp + 0x4d8]",
            "mov [rsp + 0xf8], rax",
            "pushfq",
            "pop rax",
            "mov [rsp + 0x44], eax",
            "mov dword ptr [rsp + 0x30], 0x10000f",
            "mov word ptr [rsp + 0x38], cs",
            "mov word ptr [rsp + 0x42], ss",
            "stmxcsr [rsp + 0x34]",
            "stmxcsr [rsp + 0x118]",
            "fnstcw [rsp + 0x100]",
            "movaps [rsp + 0x1a0], xmm0",
            "movaps [rsp + 0x1b0], xmm1",
            "movaps [rsp + 0x1c0], xmm2",
            "movaps [rsp + 0x1d0], xmm3",
            "movaps [rsp + 0x1e0], xmm4",
            "movaps [rsp + 0x1f0], xmm5",
            "movaps [rsp + 0x200], xmm6",
            "movaps [rsp + 0x210], xmm7",
            "movaps [rsp + 0x220], xmm8",
            "movaps [rsp + 0x230], xmm9",
            "movaps [rsp + 0x240], xmm10",
            "movaps [rsp + 0x250], xmm11",
            "movaps [rsp + 0x260], xmm12",
            "movaps [rsp + 0x270], xmm13",
            "movaps [rsp + 0x280], xmm14",
            "movaps [rsp + 0x290], xmm15",
            "cld",
            "ldmxcsr [rip + pengvin_seh_mxcsr]",
            "mov rdi, rsp",
            "call \\target",
            "ldmxcsr [rsp + 0x34]",
            "movaps xmm6, [rsp + 0x200]",
            "movaps xmm7, [rsp + 0x210]",
            "movaps xmm8, [rsp + 0x220]",
            "movaps xmm9, [rsp + 0x230]",
            "movaps xmm10, [rsp + 0x240]",
            "movaps xmm11, [rsp + 0x250]",
            "movaps xmm12, [rsp + 0x260]",
            "movaps xmm13, [rsp + 0x270]",
            "movaps xmm14, [rsp + 0x280]",
            "movaps xmm15, [rsp + 0x290]",
            "mov rbx, [rsp + 0x90]",
            "mov rbp, [rsp + 0xa0]",
            "mov rsi, [rsp + 0xa8]",
            "mov rdi, [rsp + 0xb0]",
            "mov r12, [rsp + 0xd8]",
            "mov r13, [rsp + 0xe0]",
            "mov r14, [rsp + 0xe8]",
            "mov r15, [rsp + 0xf0]",
            "add rsp, 0x4d8",
            "ret",
            ".endm",

            "pengvin_seh_entry pengvin_seh_raise_exception, {raise}",
            "pengvin_seh_entry pengvin_seh_rtl_raise_exception, {rtl_raise}",
            "pengvin_seh_entry pengvin_seh_rtl_unwind_ex, {unwind_ex}",
            "pengvin_seh_entry pengvin_seh_rtl_unwind, {unwind}",
            "pengvin_seh_entry pengvin_seh_back_trace, {back_trace}",

            // A frame a handler is called through: pengvin_seh_call_*(rdi = &Call) calls
            // `Call::function` (Windows x64) with `Call::arguments`, under a frame whose unwind
            // data gives back `Call::frame`'s rip, rsp and nonvolatile registers. Layout at the
            // call: 0x20 rbx rbp rsi rdi r12-r15, 0x60 xmm6-15, 0x100 `Call::cookie`, 0x110 a
            // machine frame (rip, cs, eflags, rsp, ss).
            ".macro pengvin_seh_call name",
            ".globl \\name",
            "\\name:",
            "push rbp",
            "mov rbp, rsp",
            "sub rsp, 0x140",
            "and rsp, -16",
            "mov rax, [rdi + 8]",
            "mov r10, [rax + 0x90]",
            "mov [rsp + 0x20], r10",
            "mov r10, [rax + 0xa0]",
            "mov [rsp + 0x28], r10",
            "mov r10, [rax + 0xa8]",
            "mov [rsp + 0x30], r10",
            "mov r10, [rax + 0xb0]",
            "mov [rsp + 0x38], r10",
            "mov r10, [rax + 0xd8]",
            "mov [rsp + 0x40], r10",
            "mov r10, [rax + 0xe0]",
            "mov [rsp + 0x48], r10",
            "mov r10, [rax + 0xe8]",
            "mov [rsp + 0x50], r10",
            "mov r10, [rax + 0xf0]",
            "mov [rsp + 0x58], r10",
            "movups xmm0, [rax + 0x200]",
            "movaps [rsp + 0x60], xmm0",
            "movups xmm0, [rax + 0x210]",
            "movaps [rsp + 0x70], xmm0",
            "movups xmm0, [rax + 0x220]",
            "movaps [rsp + 0x80], xmm0",
            "movups xmm0, [rax + 0x230]",
            "movaps [rsp + 0x90], xmm0",
            "movups xmm0, [rax + 0x240]",
            "movaps [rsp + 0xa0], xmm0",
            "movups xmm0, [rax + 0x250]",
            "movaps [rsp + 0xb0], xmm0",
            "movups xmm0, [rax + 0x260]",
            "movaps [rsp + 0xc0], xmm0",
            "movups xmm0, [rax + 0x270]",
            "movaps [rsp + 0xd0], xmm0",
            "movups xmm0, [rax + 0x280]",
            "movaps [rsp + 0xe0], xmm0",
            "movups xmm0, [rax + 0x290]",
            "movaps [rsp + 0xf0], xmm0",
            "mov r10, [rdi + 0x30]",
            "mov [rsp + 0x100], r10",
            "mov r10, [rax + 0xf8]",
            "mov [rsp + 0x110], r10",
            "mov qword ptr [rsp + 0x118], 0x33",
            "mov r10d, [rax + 0x44]",
            "mov [rsp + 0x120], r10",
            "mov r10, [rax + 0x98]",
            "mov [rsp + 0x128], r10",
            "mov qword ptr [rsp + 0x130], 0x2b",
            "mov rax, [rdi]",
            "mov rcx, [rdi + 0x10]",
            "mov rdx, [rdi + 0x18]",
            "mov r8, [rdi + 0x20]",
            "mov r9, [rdi + 0x28]",
            "call rax",
            "mov rsp, rbp",
            "pop rbp",
            "ret",
            "\\name\\()_end:",
            ".endm",

            "pengvin_seh_call pengvin_seh_call_exception",
            "pengvin_seh_call pengvin_seh_call_unwind",
            "pengvin_seh_call pengvin_seh_call_frame",

            "pengvin_seh_nested_handler:",
            "jmp {nested}",
            "pengvin_seh_collided_handler:",
            "jmp {collided}",

            ".globl pengvin_seh_fault_entry",
            "pengvin_seh_fault_entry:",
            "and rsp, -16",
            "cld",
            "ldmxcsr [rip + pengvin_seh_mxcsr]",
            "fldcw [rip + pengvin_seh_fpcw]",
            "call {fault}",
            "ud2",

            ".p2align 2",
            "pengvin_seh_mxcsr:",
            ".long 0x1f80",
            "pengvin_seh_fpcw:",
            ".short 0x27f",
            ".short 0",

            // The frames' unwind data: from the frame's rsp, xmm6-15, then rbx rbp rsi rdi
            // r12-r15, then 0x110 bytes, then the machine frame. Every code at prolog offset 0,
            // so all of them apply wherever the pc is.
            ".macro pengvin_seh_frame_codes",
            ".byte 0, 0x68",
            ".short 6",
            ".byte 0, 0x78",
            ".short 7",
            ".byte 0, 0x88",
            ".short 8",
            ".byte 0, 0x98",
            ".short 9",
            ".byte 0, 0xa8",
            ".short 10",
            ".byte 0, 0xb8",
            ".short 11",
            ".byte 0, 0xc8",
            ".short 12",
            ".byte 0, 0xd8",
            ".short 13",
            ".byte 0, 0xe8",
            ".short 14",
            ".byte 0, 0xf8",
            ".short 15",
            ".byte 0, 0x34",
            ".short 4",
            ".byte 0, 0x54",
            ".short 5",
            ".byte 0, 0x64",
            ".short 6",
            ".byte 0, 0x74",
            ".short 7",
            ".byte 0, 0xc4",
            ".short 8",
            ".byte 0, 0xd4",
            ".short 9",
            ".byte 0, 0xe4",
            ".short 10",
            ".byte 0, 0xf4",
            ".short 11",
            ".byte 0, 0x01",
            ".short 0x22",
            ".byte 0, 0x0a",
            ".short 0",
            ".endm",

            ".p2align 2",
            "pengvin_seh_exception_xdata:",
            ".byte 0x09, 0, 39, 0",
            "pengvin_seh_frame_codes",
            ".long pengvin_seh_nested_handler - pengvin_seh_base",
            ".p2align 2",
            "pengvin_seh_unwind_xdata:",
            ".byte 0x11, 0, 39, 0",
            "pengvin_seh_frame_codes",
            ".long pengvin_seh_collided_handler - pengvin_seh_base",
            ".p2align 2",
            "pengvin_seh_frame_xdata:",
            ".byte 0x01, 0, 39, 0",
            "pengvin_seh_frame_codes",

            ".p2align 2",
            ".globl pengvin_seh_functions",
            "pengvin_seh_functions:",
            ".long pengvin_seh_call_exception - pengvin_seh_base",
            ".long pengvin_seh_call_exception_end - pengvin_seh_base",
            ".long pengvin_seh_exception_xdata - pengvin_seh_base",
            ".long pengvin_seh_call_unwind - pengvin_seh_base",
            ".long pengvin_seh_call_unwind_end - pengvin_seh_base",
            ".long pengvin_seh_unwind_xdata - pengvin_seh_base",
            ".long pengvin_seh_call_frame - pengvin_seh_base",
            ".long pengvin_seh_call_frame_end - pengvin_seh_base",
            ".long pengvin_seh_frame_xdata - pengvin_seh_base",
            $($operand)*
        );
    };
}

frames_asm!(
    raise = sym super::dispatch::raise_exception,
    rtl_raise = sym super::dispatch::rtl_raise_exception,
    unwind_ex = sym super::dispatch::rtl_unwind_ex,
    unwind = sym super::dispatch::rtl_unwind,
    back_trace = sym super::dispatch::capture_stack_back_trace,
    nested = sym super::dispatch::nested_exception_handler,
    collided = sym super::dispatch::collided_unwind_handler,
    fault = sym super::fault::dispatch_fault,
);

unsafe extern "C" {
    fn pengvin_seh_capture_context();
    fn pengvin_seh_restore(context: *const Context) -> !;
    fn pengvin_seh_restore_xstate(context: *const Context, state: *const u8, xsave: u32) -> !;
    fn pengvin_seh_raise_exception();
    fn pengvin_seh_rtl_raise_exception();
    fn pengvin_seh_rtl_unwind_ex();
    fn pengvin_seh_rtl_unwind();
    fn pengvin_seh_back_trace();
    fn pengvin_seh_call_exception(call: *const Call) -> u64;
    fn pengvin_seh_call_unwind(call: *const Call) -> u64;
    fn pengvin_seh_call_frame(call: *const Call) -> u64;
    pub(crate) fn pengvin_seh_fault_entry();
    static pengvin_seh_functions: [RuntimeFunction; 3];
    static pengvin_seh_base: u8;
}

pub(crate) const COOKIE: u64 = 0x100;

#[repr(C)]
struct Call {
    function: usize,
    frame: *const Context,
    arguments: [usize; 4],
    cookie: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Through {
    Exception,
    Unwind,
    Frame,
}

static REGISTERED: Once = Once::new();

pub(crate) fn register() {
    REGISTERED.call_once(|| {
        // SAFETY: the table and the code it describes are part of this binary.
        unsafe {
            let functions = std::ptr::addr_of!(pengvin_seh_functions);
            let base = std::ptr::addr_of!(pengvin_seh_base) as usize;
            table::add_functions(functions.cast(), 3, base, "pengvin-loader's exception frames", Owner::Ours);
        }
    });
}

/// # Safety
/// `function` takes these arguments; `frame` is a context of this thread's stack.
pub(crate) unsafe fn call(through: Through, function: usize, frame: &Context, arguments: [usize; 4], cookie: usize) -> u64 {
    register();
    let call = Call { function, frame, arguments, cookie };
    // SAFETY: the caller's contract.
    unsafe {
        match through {
            Through::Exception => pengvin_seh_call_exception(&call),
            Through::Unwind => pengvin_seh_call_unwind(&call),
            Through::Frame => pengvin_seh_call_frame(&call),
        }
    }
}

/// # Safety
/// `context` is a state of this thread to continue at; `state` an xsave (or fxsave) image.
pub(crate) unsafe fn resume(context: &Context, state: Option<(*const u8, bool)>) -> ! {
    // SAFETY: the caller's contract.
    unsafe {
        match state {
            Some((image, xsave)) => pengvin_seh_restore_xstate(context, image, u32::from(xsave)),
            None => pengvin_seh_restore(context),
        }
    }
}

unsafe extern "win64" fn rtl_restore_context(context: *mut Context, record: *mut super::ExceptionRecord) -> ! {
    // SAFETY: the caller's context and record, as `RtlRestoreContext` takes them.
    unsafe { super::dispatch::restore(&mut *context, record.as_mut()) }
}

pub(crate) fn export(function: &str) -> Option<*const c_void> {
    let entry: unsafe extern "C" fn() = match function {
        "RtlCaptureContext" => pengvin_seh_capture_context,
        "RaiseException" => pengvin_seh_raise_exception,
        "RtlRaiseException" => pengvin_seh_rtl_raise_exception,
        "RtlUnwindEx" => pengvin_seh_rtl_unwind_ex,
        "RtlUnwind" => pengvin_seh_rtl_unwind,
        "RtlCaptureStackBackTrace" => pengvin_seh_back_trace,
        "RtlRestoreContext" => return Some(rtl_restore_context as *const c_void),
        _ => return None,
    };
    Some(entry as *const c_void)
}
