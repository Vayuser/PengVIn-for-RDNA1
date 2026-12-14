use std::ffi::c_void;
use std::ptr::null_mut;

pub(crate) mod dispatch;
pub(crate) mod fault;
pub(crate) mod frames;
pub(crate) mod offline;
pub(crate) mod report;
pub(crate) mod stacks;
pub(crate) mod table;
pub(crate) mod unwind;
pub(crate) mod vectored;

#[cfg(test)]
mod tests;

pub(crate) const EXCEPTION_DATATYPE_MISALIGNMENT: u32 = 0x8000_0002;
pub(crate) const EXCEPTION_BREAKPOINT: u32 = 0x8000_0003;
pub(crate) const EXCEPTION_SINGLE_STEP: u32 = 0x8000_0004;
pub(crate) const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
pub(crate) const EXCEPTION_IN_PAGE_ERROR: u32 = 0xC000_0006;
pub(crate) const EXCEPTION_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
pub(crate) const EXCEPTION_FLT_DENORMAL_OPERAND: u32 = 0xC000_008D;
pub(crate) const EXCEPTION_FLT_DIVIDE_BY_ZERO: u32 = 0xC000_008E;
pub(crate) const EXCEPTION_FLT_INEXACT_RESULT: u32 = 0xC000_008F;
pub(crate) const EXCEPTION_FLT_INVALID_OPERATION: u32 = 0xC000_0090;
pub(crate) const EXCEPTION_FLT_OVERFLOW: u32 = 0xC000_0091;
pub(crate) const EXCEPTION_FLT_STACK_CHECK: u32 = 0xC000_0092;
pub(crate) const EXCEPTION_FLT_UNDERFLOW: u32 = 0xC000_0093;
pub(crate) const EXCEPTION_INT_DIVIDE_BY_ZERO: u32 = 0xC000_0094;
pub(crate) const EXCEPTION_INT_OVERFLOW: u32 = 0xC000_0095;
pub(crate) const EXCEPTION_PRIV_INSTRUCTION: u32 = 0xC000_0096;
pub(crate) const STATUS_FLOAT_MULTIPLE_FAULTS: u32 = 0xC000_02B4;
pub(crate) const STATUS_FLOAT_MULTIPLE_TRAPS: u32 = 0xC000_02B5;
pub(crate) const STATUS_STACK_BUFFER_OVERRUN: u32 = 0xC000_0409;
pub(crate) const STATUS_ASSERTION_FAILURE: u32 = 0xC000_0420;
pub(crate) const STATUS_NONCONTINUABLE_EXCEPTION: u32 = 0xC000_0025;
pub(crate) const STATUS_INVALID_DISPOSITION: u32 = 0xC000_0026;
pub(crate) const STATUS_UNWIND: u32 = 0xC000_0027;
pub(crate) const STATUS_LONGJUMP: u32 = 0x8000_0026;
pub(crate) const STATUS_UNWIND_CONSOLIDATE: u32 = 0x8000_0029;
/// `0xE06D7363` (`'msc' | 0xE0000000`): a C++ `throw`.
pub(crate) const CXX_EXCEPTION: u32 = 0xE06D_7363;

pub(crate) const EXCEPTION_NONCONTINUABLE: u32 = 0x01;
pub(crate) const EXCEPTION_UNWINDING: u32 = 0x02;
pub(crate) const EXCEPTION_EXIT_UNWIND: u32 = 0x04;
pub(crate) const EXCEPTION_STACK_INVALID: u32 = 0x08;
pub(crate) const EXCEPTION_NESTED_CALL: u32 = 0x10;
pub(crate) const EXCEPTION_TARGET_UNWIND: u32 = 0x20;
pub(crate) const EXCEPTION_COLLIDED_UNWIND: u32 = 0x40;

pub(crate) const DISPOSITION_CONTINUE_EXECUTION: i32 = 0;
pub(crate) const DISPOSITION_CONTINUE_SEARCH: i32 = 1;
pub(crate) const DISPOSITION_NESTED_EXCEPTION: i32 = 2;
pub(crate) const DISPOSITION_COLLIDED_UNWIND: i32 = 3;

pub(crate) const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
#[cfg(test)]
pub(crate) const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
pub(crate) const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;

pub(crate) const UNW_FLAG_NHANDLER: u32 = 0;
pub(crate) const UNW_FLAG_EHANDLER: u32 = 1;
pub(crate) const UNW_FLAG_UHANDLER: u32 = 2;
pub(crate) const UNW_FLAG_CHAININFO: u32 = 4;

pub(crate) const CONTEXT_FULL_SEGMENTS: u32 = 0x0010_000F;

/// The x64 registers in unwind-code order, as `Context::gpr` holds them.
pub(crate) const RAX: usize = 0;
pub(crate) const RCX: usize = 1;
pub(crate) const RDX: usize = 2;
pub(crate) const RBX: usize = 3;
pub(crate) const RSP: usize = 4;
pub(crate) const RBP: usize = 5;
pub(crate) const RSI: usize = 6;
pub(crate) const RDI: usize = 7;
pub(crate) const R8: usize = 8;
pub(crate) const R9: usize = 9;
pub(crate) const R12: usize = 12;
pub(crate) const R13: usize = 13;
pub(crate) const R14: usize = 14;
pub(crate) const R15: usize = 15;

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct M128 {
    pub low: u64,
    pub high: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct FloatSave {
    pub control_word: u16,
    pub status_word: u16,
    pub tag_word: u8,
    pub reserved1: u8,
    pub error_opcode: u16,
    pub error_offset: u32,
    pub error_selector: u16,
    pub reserved2: u16,
    pub data_offset: u32,
    pub data_selector: u16,
    pub reserved3: u16,
    pub mxcsr: u32,
    pub mxcsr_mask: u32,
    pub float_registers: [M128; 8],
    pub xmm: [M128; 16],
    pub reserved4: [u8; 96],
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Context {
    pub home: [u64; 6],
    pub flags: u32,
    pub mxcsr: u32,
    pub segments: [u16; 6],
    pub eflags: u32,
    pub debug: [u64; 6],
    pub gpr: [u64; 16],
    pub rip: u64,
    pub float: FloatSave,
    pub vector: [M128; 26],
    pub vector_control: u64,
    pub debug_control: u64,
    pub last_branch: [u64; 2],
    pub last_exception: [u64; 2],
}

impl Default for Context {
    fn default() -> Self {
        // SAFETY: all zeroes is a valid `CONTEXT`.
        unsafe { std::mem::zeroed() }
    }
}

impl Context {
    pub(crate) fn rsp(&self) -> u64 {
        self.gpr[RSP]
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExceptionRecord {
    pub code: u32,
    pub flags: u32,
    pub record: *mut ExceptionRecord,
    pub address: usize,
    pub count: u32,
    pub information: [usize; 15],
}

impl ExceptionRecord {
    pub(crate) fn new(code: u32, flags: u32, address: usize, information: &[usize]) -> Self {
        let count = information.len().min(15);
        let mut record = Self { code, flags, record: null_mut(), address, count: count as u32, information: [0; 15] };
        record.information[..count].copy_from_slice(&information[..count]);
        record
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExceptionPointers {
    pub record: *mut ExceptionRecord,
    pub context: *mut Context,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeFunction {
    pub begin: u32,
    pub end: u32,
    pub unwind: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DispatcherContext {
    pub control_pc: u64,
    pub image_base: u64,
    pub function_entry: *const RuntimeFunction,
    pub establisher_frame: u64,
    pub target_ip: u64,
    pub context: *mut Context,
    pub language_handler: usize,
    pub handler_data: *mut c_void,
    pub history_table: *mut c_void,
    pub scope_index: u32,
    pub fill: u32,
}

impl Default for DispatcherContext {
    fn default() -> Self {
        // SAFETY: all zeroes (null pointers) is a valid `DISPATCHER_CONTEXT`.
        unsafe { std::mem::zeroed() }
    }
}

/// `KNONVOLATILE_CONTEXT_POINTERS`: where an unwind found each register, xmm0-15 then the
/// integer registers in unwind-code order.
#[repr(C)]
pub(crate) struct ContextPointers {
    pub xmm: [*mut M128; 16],
    pub gpr: [*mut u64; 16],
}

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<Context>() == 0x4d0);
    assert!(offset_of!(Context, flags) == 0x30);
    assert!(offset_of!(Context, mxcsr) == 0x34);
    assert!(offset_of!(Context, eflags) == 0x44);
    assert!(offset_of!(Context, gpr) == 0x78);
    assert!(offset_of!(Context, rip) == 0xf8);
    assert!(offset_of!(Context, float) == 0x100);
    assert!(offset_of!(Context, float) + offset_of!(FloatSave, mxcsr) == 0x118);
    assert!(offset_of!(Context, float) + offset_of!(FloatSave, xmm) == 0x1a0);
    assert!(offset_of!(Context, vector) == 0x300);
    assert!(size_of::<ExceptionRecord>() == 0x98);
    assert!(offset_of!(ExceptionRecord, address) == 0x10);
    assert!(offset_of!(ExceptionRecord, count) == 0x18);
    assert!(offset_of!(ExceptionRecord, information) == 0x20);
    assert!(size_of::<DispatcherContext>() == 0x50);
    assert!(offset_of!(DispatcherContext, context) == 0x28);
    assert!(offset_of!(DispatcherContext, scope_index) == 0x48);
    assert!(size_of::<ContextPointers>() == 0x100);
};

pub(crate) fn export(function: &str) -> Option<*const c_void> {
    frames::export(function)
        .or_else(|| dispatch::export(function))
        .or_else(|| table::export(function))
        .or_else(|| unwind::export(function))
        .or_else(|| vectored::export(function))
}
