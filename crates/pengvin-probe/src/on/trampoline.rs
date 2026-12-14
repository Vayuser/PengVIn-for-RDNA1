use crate::layout::{HEADER, LIMIT_AT, LOST_AT, READ_AT, RING, RING_AT, TALLIES, WRITE_AT};

macro_rules! timed {
    ($name:literal, $a:literal, $b:literal) => {
        concat!(
            ".globl ", $name, "\n",
            ".hidden ", $name, "\n",
            ".type ", $name, ",@function\n",
            $name, ":\n",
            ".cfi_startproc\n",
            "push %rbp\n",
            ".cfi_def_cfa_offset 16\n",
            ".cfi_offset %rbp, -16\n",
            "mov %rsp, %rbp\n",
            ".cfi_def_cfa_register %rbp\n",
            "sub $160, %rsp\n",
            "movups 16(%rbp), ", $a, "\n",
            "movups 32(%rbp), ", $b, "\n",
            "movups ", $a, ", (%rsp)\n",
            "movups ", $b, ", 16(%rsp)\n",
            "movups 48(%rbp), ", $a, "\n",
            "movups 64(%rbp), ", $b, "\n",
            "movups ", $a, ", 32(%rsp)\n",
            "movups ", $b, ", 48(%rsp)\n",
            "movups 80(%rbp), ", $a, "\n",
            "movups 96(%rbp), ", $b, "\n",
            "movups ", $a, ", 64(%rsp)\n",
            "movups ", $b, ", 80(%rsp)\n",
            "movups 112(%rbp), ", $a, "\n",
            "movups 128(%rbp), ", $b, "\n",
            "movups ", $a, ", 96(%rsp)\n",
            "movups ", $b, ", 112(%rsp)\n",
            "mov %r10, 152(%rsp)\n",
            "mov %rdx, 128(%rsp)\n",
            "mov %rax, 136(%rsp)\n",
            "rdtsc\n",
            "shl $32, %rdx\n",
            "or %rax, %rdx\n",
            "mov %rdx, 144(%rsp)\n",
            "mov 128(%rsp), %rdx\n",
            "mov 136(%rsp), %rax\n",
            "call *%r11\n",
            "mov %rax, 136(%rsp)\n",
            "mov %rdx, 128(%rsp)\n",
            "rdtsc\n",
            "shl $32, %rdx\n",
            "or %rax, %rdx\n",
            "mov 144(%rsp), %r8\n",
            "sub %r8, %rdx\n",
            "mov %fs:pvprobe_block@tpoff, %r11\n",
            "mov {write}(%r11), %r10\n",
            "lea 24(%r10), %r9\n",
            "cmp {limit}(%r11), %r9\n",
            "ja 2f\n",
            "1:\n",
            "mov %r10, %rcx\n",
            "and ${mask}, %ecx\n",
            "mov %r8, {ring}(%r11,%rcx)\n",
            "mov 152(%rsp), %rax\n",
            "mov %rax, {ring}+8(%r11,%rcx)\n",
            "mov %rdx, {ring}+16(%r11,%rcx)\n",
            "mov %r9, {write}(%r11)\n",
            "3:\n",
            "mov 136(%rsp), %rax\n",
            "mov 128(%rsp), %rdx\n",
            "leave\n",
            ".cfi_def_cfa %rsp, 8\n",
            "ret\n",
            ".cfi_def_cfa %rbp, 16\n",
            "2:\n",
            "mov {read}(%r11), %rcx\n",
            "add ${size}, %rcx\n",
            "mov %rcx, {limit}(%r11)\n",
            "cmp %rcx, %r9\n",
            "jbe 1b\n",
            "incq {lost}(%r11)\n",
            "jmp 3b\n",
            ".cfi_endproc\n",
            ".size ", $name, ", .-", $name, "\n",
        )
    };
}

core::arch::global_asm!(
    ".section .tdata,\"awT\",@progbits",
    ".p2align 3",
    ".globl pvprobe_block",
    ".hidden pvprobe_block",
    ".type pvprobe_block,@object",
    ".size pvprobe_block, 8",
    "pvprobe_block:",
    ".quad pvprobe_dummy",
    ".globl pvprobe_where",
    ".hidden pvprobe_where",
    ".type pvprobe_where,@object",
    ".size pvprobe_where, 16",
    "pvprobe_where:",
    ".quad 0",
    ".quad 0",
    ".section .bss.pvprobe_dummy,\"aw\",@nobits",
    ".p2align 12",
    ".globl pvprobe_dummy",
    ".hidden pvprobe_dummy",
    ".type pvprobe_dummy,@object",
    ".size pvprobe_dummy, {dummy}",
    "pvprobe_dummy:",
    ".zero {dummy}",
    ".text",
    ".globl pvprobe_tls_offset",
    ".hidden pvprobe_tls_offset",
    ".type pvprobe_tls_offset,@function",
    "pvprobe_tls_offset:",
    "movq $pvprobe_block@tpoff, %rax",
    "ret",
    ".size pvprobe_tls_offset, .-pvprobe_tls_offset",
    ".globl pvprobe_where_offset",
    ".hidden pvprobe_where_offset",
    ".type pvprobe_where_offset,@function",
    "pvprobe_where_offset:",
    "movq $pvprobe_where@tpoff, %rax",
    "ret",
    ".size pvprobe_where_offset, .-pvprobe_where_offset",
    ".globl pvprobe_set_block",
    ".hidden pvprobe_set_block",
    ".type pvprobe_set_block,@function",
    "pvprobe_set_block:",
    "mov %rdi, %fs:pvprobe_block@tpoff",
    "ret",
    ".size pvprobe_set_block, .-pvprobe_set_block",
    timed!("pvprobe_timed_win64", "%xmm4", "%xmm5"),
    timed!("pvprobe_timed_sysv", "%xmm8", "%xmm9"),
    dummy = const HEADER + TALLIES * 16,
    write = const WRITE_AT,
    limit = const LIMIT_AT,
    lost = const LOST_AT,
    read = const READ_AT,
    ring = const RING_AT,
    mask = const RING - 1,
    size = const RING,
    options(att_syntax),
);

unsafe extern "C" {
    pub(crate) static pvprobe_dummy: u8;
    pub(crate) fn pvprobe_tls_offset() -> i64;
    pub(crate) fn pvprobe_where_offset() -> i64;
    pub(crate) fn pvprobe_set_block(block: *mut u8);
    pub(crate) fn pvprobe_timed_win64();
    pub(crate) fn pvprobe_timed_sysv();
}

#[inline(always)]
pub(crate) fn block() -> *mut u8 {
    let block: *mut u8;
    unsafe {
        core::arch::asm!(
            "movq %fs:pvprobe_block@tpoff, {0}",
            out(reg) block,
            options(att_syntax, nostack, preserves_flags, readonly, pure),
        );
    }
    block
}

#[inline(always)]
pub fn origin() -> u64 {
    let (site, entry): (u64, u64);
    unsafe {
        core::arch::asm!(
            "movq %fs:pvprobe_where@tpoff, {0}",
            "movq %fs:pvprobe_where@tpoff+8, {1}",
            out(reg) site,
            out(reg) entry,
            options(att_syntax, nostack, preserves_flags, readonly),
        );
    }
    (site & 0xffff_ffff_ffff) | entry << 48
}

#[inline(always)]
pub(crate) fn dummy() -> *mut u8 {
    (&raw const pvprobe_dummy).cast_mut()
}
