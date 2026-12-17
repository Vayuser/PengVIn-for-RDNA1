
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Result;
use libc::{SIGILL, c_int, siginfo_t, ucontext_t};
use pengvin_linux::fault::{self, Order};

use crate::console_insn_decode::{
    self as decode, CMP_FLAGS, ConsoleOnly, MissingFeatures, StaticSite, cmp_flags,
};
use crate::near::{emit_near_stub, jump};

static SEEN_MASK: AtomicU32 = AtomicU32::new(0);

pub fn install() -> Result<()> {
    fault::register(Order::Instructions, &[SIGILL], on_illegal_instruction)
        .map_err(anyhow::Error::msg)
}

/// The `clzero` loop of 12 bytes at `at` (`clzero; add rax, 0x40; cmp rax, reg; jb -12`)
/// lowered to plain 64-bit stores at `stub`: every register and the flags come out as the
/// loop leaves them. `cmp` is its `cmp rax, reg` (3 bytes, the register not `rax`).
fn clzero_stub(at: usize, stub: usize, cmp: [u8; 3]) -> Option<Vec<u8>> {
    if !matches!(cmp[0], 0x48 | 0x4c)
        || cmp[1] != 0x39
        || cmp[2] & 0xc7 != 0xc0
        || (cmp[0] == 0x48 && cmp[2] == 0xc0)
    {
        return None;
    }
    let mut code = vec![
        0x51, // push rcx
        0x48, 0x89, 0xc1, // mov rcx, rax
        0x48, 0x83, 0xe1, 0xc0, // and rcx, -64
    ];
    for k in 0..8 {
        code.extend([0x48, 0xc7, 0x41, k * 8, 0, 0, 0, 0]); // mov qword [rcx + 8k], 0
    }
    code.push(0x59); // pop rcx
    code.extend([0x48, 0x83, 0xc0, 0x40]); // add rax, 0x40
    code.extend(cmp);
    let back = -(code.len() as i64 + 2);
    code.extend([0x72, i8::try_from(back).ok()? as u8]); // jb the start
    let end = stub + code.len();
    code.extend(jump(end, at + 12)?);
    Some(code)
}

/// The 15-byte `clzero` loop form 2 (`mov rax, a; add a, 0x40; clzero; cmp a, b; jb -15`)
/// lowered to plain 64-bit stores at `stub`.
fn clzero_loop2_stub(
    at: usize,
    stub: usize,
    mov_add: [u8; 7],
    cmp: [u8; 3],
) -> Option<Vec<u8>> {
    let mut code = Vec::with_capacity(96);
    code.extend(mov_add);
    code.extend([
        0x51, // push rcx
        0x48, 0x89, 0xc1, // mov rcx, rax
        0x48, 0x83, 0xe1, 0xc0, // and rcx, -64
    ]);
    for k in 0..8 {
        code.extend([0x48, 0xc7, 0x41, k * 8, 0, 0, 0, 0]); // mov qword [rcx + 8k], 0
    }
    code.push(0x59); // pop rcx
    code.extend(cmp);
    let back = -(code.len() as i64 + 2);
    code.extend([0x72, i8::try_from(back).ok()? as u8]); // jb the start
    let end = stub + code.len();
    code.extend(jump(end, at + 15)?);
    Some(code)
}

fn detect_missing_features() -> MissingFeatures {
    #[cfg(target_arch = "x86_64")]
    {
        let max_basic = std::arch::x86_64::__cpuid(0).eax;
        let has_clwb =
            max_basic >= 7 && (std::arch::x86_64::__cpuid_count(7, 0).ebx & (1 << 24)) != 0;
        let max_ext = std::arch::x86_64::__cpuid(0x8000_0000).eax;
        let has_monitorx = max_ext >= 0x8000_0001
            && (std::arch::x86_64::__cpuid(0x8000_0001).ecx & (1 << 29)) != 0;
        let has_clzero = max_ext >= 0x8000_0008
            && (std::arch::x86_64::__cpuid(0x8000_0008).ebx & 1) != 0;
        MissingFeatures {
            clwb: !has_clwb,
            monitorx: !has_monitorx,
            clzero: !has_clzero,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        MissingFeatures::default()
    }
}

///
/// # Safety
/// `base` is a newly mapped, writable PE32+ image matching `info`, and no thread is executing
/// code in it.
pub(crate) unsafe fn patch_image(base: usize, info: &pengvin_pe::ImageInfo) {
    let missing = detect_missing_features();
    if !missing.any() {
        return;
    }
    let image_len = info.size_of_image as usize;
    if image_len < 0x100 {
        return;
    }
    // SAFETY: `base..base+image_len` is the mapped image.
    let headers = unsafe { std::slice::from_raw_parts(base as *const u8, image_len.min(0x1000)) };
    const EXCEPTION_DIR: usize = 3;
    let Some(dir_off) = pengvin_pe::layout::data_directory_offset(headers, EXCEPTION_DIR) else {
        return;
    };
    let (Some(exc_rva), Some(exc_size)) = (
        pengvin_pe::layout::read_u32(headers, dir_off),
        pengvin_pe::layout::read_u32(headers, dir_off + 4),
    ) else {
        return;
    };
    let (exc_rva, exc_size) = (exc_rva as usize, exc_size as usize);
    if exc_rva == 0
        || exc_size < 12
        || exc_rva.checked_add(exc_size).is_none_or(|e| e > image_len)
    {
        return;
    }

    const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
    let exec_ranges: Vec<(usize, usize)> = info
        .sections
        .iter()
        .filter(|s| s.characteristics & IMAGE_SCN_MEM_EXECUTE != 0)
        .filter_map(|s| {
            let start = s.rva as usize;
            let len = (s.virtual_size.min(s.file_size)) as usize;
            let end = start.checked_add(len)?.min(image_len);
            (start < end).then_some((start, end))
        })
        .collect();
    if exec_ranges.is_empty() {
        return;
    }

    // SAFETY: `.pdata` bounds verified inside the mapped image.
    let pdata = unsafe { std::slice::from_raw_parts((base + exc_rva) as *const u8, exc_size) };
    let mut functions = Vec::with_capacity(exc_size / 12);
    for entry in pdata.as_chunks::<12>().0 {
        let begin = u32::from_le_bytes(entry[0..4].try_into().unwrap()) as usize;
        let end = u32::from_le_bytes(entry[4..8].try_into().unwrap()) as usize;
        if begin < end
            && end <= image_len
            && exec_ranges
                .iter()
                .any(|&(s, e)| begin >= s && end <= e)
        {
            functions.push((begin, end));
        }
    }

    // Compute executable gaps outside `.pdata` (Windows x64 ABI leaf functions, e.g. memset/ZeroMemory).
    let leaf_gaps = if missing.clzero {
        uncovered_gaps(&exec_ranges, &functions)
    } else {
        Vec::new()
    };

    // SAFETY: image is mapped, writable, and single-threaded; all ranges are inside executable
    // sections.
    let counts =
        unsafe { patch_functions_static(base, image_len, &functions, &leaf_gaps, missing, true) };
    if counts.total() > 0 {
        tracing::info!(
            base = format_args!("{base:#x}"),
            patched = counts.total(),
            nops = counts.nops,
            waits = counts.waits,
            clzero_loop1 = counts.clzero_loop1,
            clzero_loop2 = counts.clzero_loop2,
            clwb = missing.clwb,
            monitorx = missing.monitorx,
            clzero = missing.clzero,
            "statically patched console CPU instructions across .pdata and leaf functions"
        );
    }
}

fn uncovered_gaps(exec_ranges: &[(usize, usize)], functions: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut covered: Vec<(usize, usize)> = functions.to_vec();
    covered.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(covered.len());
    for (s, e) in covered {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    let mut gaps = Vec::new();
    for &(sec_s, sec_e) in exec_ranges {
        let mut cur = sec_s;
        let idx = merged.partition_point(|&(_, e)| e <= sec_s);
        for &(fs, fe) in &merged[idx..] {
            if fs >= sec_e {
                break;
            }
            if fs > cur {
                gaps.push((cur, fs.min(sec_e)));
            }
            cur = cur.max(fe);
            if cur >= sec_e {
                break;
            }
        }
        if cur < sec_e {
            gaps.push((cur, sec_e));
        }
    }
    gaps
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct StaticCounts {
    nops: usize,
    waits: usize,
    clzero_loop1: usize,
    clzero_loop2: usize,
}

impl StaticCounts {
    fn total(self) -> usize {
        self.nops + self.waits + self.clzero_loop1 + self.clzero_loop2
    }
}

///
/// # Safety
/// `[base .. base + region_len)` is mapped memory with no threads executing inside it.
unsafe fn patch_functions_static(
    base: usize,
    region_len: usize,
    functions: &[(usize, usize)],
    leaf_gaps: &[(usize, usize)],
    missing: MissingFeatures,
    already_writable: bool,
) -> StaticCounts {
    if !missing.any() {
        return StaticCounts::default();
    }
    let mut edits: Vec<(usize, Vec<u8>, u8)> = Vec::new();
    let mut push_site = |begin: usize, site: StaticSite| match site {
        StaticSite::Nop { offset, len } => {
            edits.push((base + begin + offset, vec![0x90; len], 0));
        }
        StaticSite::Replace3 { offset, bytes } => {
            edits.push((base + begin + offset, bytes.to_vec(), 1));
        }
        StaticSite::ClzeroLoop1 { offset, cmp } => {
            let at = base + begin + offset;
            // SAFETY: creates a sealed plain-store stub reachable from `at`.
            if let Some(jmp) = unsafe { emit_near_stub("a clzero loop as plain stores", at, |stub| clzero_stub(at, stub, cmp)) } {
                let mut repl = vec![0x90u8; 12];
                repl[..5].copy_from_slice(&jmp);
                edits.push((at, repl, 2));
            }
        }
        StaticSite::ClzeroLoop2 {
            offset,
            mov_add,
            cmp,
        } => {
            let at = base + begin + offset;
            // SAFETY: creates a sealed plain-store stub reachable from `at`.
            if let Some(jmp) =
                unsafe { emit_near_stub("a clzero loop as plain stores", at, |stub| clzero_loop2_stub(at, stub, mov_add, cmp)) }
            {
                let mut repl = vec![0x90u8; 15];
                repl[..5].copy_from_slice(&jmp);
                edits.push((at, repl, 3));
            }
        }
    };
    for &(begin, end) in functions {
        if begin >= end || end > region_len {
            continue;
        }
        // SAFETY: `[begin..end)` is within `[base..base+region_len)`.
        let slice = unsafe { std::slice::from_raw_parts((base + begin) as *const u8, end - begin) };
        for site in decode::scan_function(slice, missing) {
            push_site(begin, site);
        }
    }
    if missing.clzero {
        for &(begin, end) in leaf_gaps {
            if begin >= end || end > region_len {
                continue;
            }
            // SAFETY: `[begin..end)` is within `[base..base+region_len)`.
            let slice =
                unsafe { std::slice::from_raw_parts((base + begin) as *const u8, end - begin) };
            for site in decode::scan_leaf_clzero_loops(slice) {
                push_site(begin, site);
            }
        }
    }

    let mut counts = StaticCounts::default();
    for (at, repl, kind) in &edits {
        let ok = if already_writable {
            // SAFETY: caller guarantees the mapped image is writable and idle.
            unsafe { std::ptr::copy_nonoverlapping(repl.as_ptr(), *at as *mut u8, repl.len()) };
            true
        } else {
            // SAFETY: caller guarantees no thread is executing inside `[base..base+region_len)`.
            unsafe {
                pengvin_linux::mem::patch(*at, repl.len(), |bytes| bytes.copy_from_slice(repl))
            }
            .is_ok()
        };
        if ok {
            match kind {
                0 => counts.nops += 1,
                1 => counts.waits += 1,
                2 => counts.clzero_loop1 += 1,
                _ => counts.clzero_loop2 += 1,
            }
        }
    }
    counts
}

/// Reads up to 16 code bytes at `at` through `pengvin_linux::fault::read`, falling back to the
/// remainder of `at`'s 4 KiB page if `at + 16` crosses into an unmapped page.
fn read_code(at: usize, out: &mut [u8; 16]) -> usize {
    if fault::read(at, out) {
        return 16;
    }
    let page = 4096usize;
    let in_page = (page - (at & (page - 1))).min(16);
    if in_page > 0 && fault::read(at, &mut out[..in_page]) {
        return in_page;
    }
    0
}

fn reg_index(n: u8) -> usize {
    (match n & 15 {
        0 => libc::REG_RAX,
        1 => libc::REG_RCX,
        2 => libc::REG_RDX,
        3 => libc::REG_RBX,
        4 => libc::REG_RSP,
        5 => libc::REG_RBP,
        6 => libc::REG_RSI,
        7 => libc::REG_RDI,
        8 => libc::REG_R8,
        9 => libc::REG_R9,
        10 => libc::REG_R10,
        11 => libc::REG_R11,
        12 => libc::REG_R12,
        13 => libc::REG_R13,
        14 => libc::REG_R14,
        _ => libc::REG_R15,
    }) as usize
}

fn get_gpr(uc: &ucontext_t, n: u8) -> u64 {
    uc.uc_mcontext.gregs[reg_index(n)] as u64
}

fn set_gpr(uc: &mut ucontext_t, n: u8, val: u64) {
    uc.uc_mcontext.gregs[reg_index(n)] = val as i64;
}

fn set_cmp_flags(uc: &mut ucontext_t, a: u64, b: u64) {
    let efl = &mut uc.uc_mcontext.gregs[libc::REG_EFL as usize];
    *efl = (*efl & !(CMP_FLAGS as i64)) | (cmp_flags(a, b) as i64);
}

#[cfg(feature = "diagnostics")]
mod tally {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::ConsoleOnly;

    static EMULATED: AtomicU64 = AtomicU64::new(0);
    static EMULATED_BY_KIND: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
    static ZEROED: AtomicU64 = AtomicU64::new(0);

    fn kind_index(what: ConsoleOnly) -> Option<usize> {
        Some(match what {
            ConsoleOnly::Clwb | ConsoleOnly::ClwbLoop { .. } => 0,
            ConsoleOnly::Monitorx => 1,
            ConsoleOnly::Mwaitx => 2,
            ConsoleOnly::Clzero => 3,
            ConsoleOnly::ClzeroLoop { .. } => 4,
            ConsoleOnly::Rdpru => 5,
            ConsoleOnly::Rdpid(_) => 6,
            ConsoleOnly::Extrq { .. } => 7,
            ConsoleOnly::Insertq { .. } => 8,
            ConsoleOnly::Ud2 => return None,
        })
    }

    fn push_bytes(buf: &mut [u8], pos: &mut usize, s: &[u8]) {
        let n = s.len().min(buf.len().saturating_sub(*pos));
        buf[*pos..*pos + n].copy_from_slice(&s[..n]);
        *pos += n;
    }

    fn push_u64(buf: &mut [u8], pos: &mut usize, mut v: u64) {
        let mut digits = [0u8; 20];
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        push_bytes(buf, pos, &digits[i..]);
    }

    pub(super) fn zeroed(bytes: u64) {
        ZEROED.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(super) fn emulated(what: ConsoleOnly) {
        if let Some(idx) = kind_index(what) {
            EMULATED_BY_KIND[idx].fetch_add(1, Ordering::Relaxed);
        }
        let total = EMULATED.fetch_add(1, Ordering::Relaxed) + 1;
        if total >= (1 << 16) && total.is_power_of_two() {
            let mut buf = [0u8; 192];
            let mut pos = 0;
            push_bytes(&mut buf, &mut pos, b"console_insn: emulated total=");
            push_u64(&mut buf, &mut pos, total);
            push_bytes(&mut buf, &mut pos, b" clzero=");
            push_u64(
                &mut buf,
                &mut pos,
                EMULATED_BY_KIND[3].load(Ordering::Relaxed)
                    + EMULATED_BY_KIND[4].load(Ordering::Relaxed),
            );
            push_bytes(&mut buf, &mut pos, b" insertq=");
            push_u64(&mut buf, &mut pos, EMULATED_BY_KIND[8].load(Ordering::Relaxed));
            push_bytes(&mut buf, &mut pos, b" extrq=");
            push_u64(&mut buf, &mut pos, EMULATED_BY_KIND[7].load(Ordering::Relaxed));
            push_bytes(&mut buf, &mut pos, b" zeroed_mb=");
            push_u64(&mut buf, &mut pos, ZEROED.load(Ordering::Relaxed) >> 20);
            push_bytes(&mut buf, &mut pos, b"\n");
            crate::seh::fault::signal_write(&buf[..pos]);
        }
    }
}

#[cfg(not(feature = "diagnostics"))]
mod tally {
    use super::ConsoleOnly;

    #[inline(always)]
    pub(super) fn zeroed(_: u64) {}

    #[inline(always)]
    pub(super) fn emulated(_: ConsoleOnly) {}
}

fn record_emulated(what: ConsoleOnly) {
    note_once(what);
    tally::emulated(what);
}

fn note_once(what: ConsoleOnly) {
    let (bit, msg): (u32, &[u8]) = match what {
        ConsoleOnly::Clwb | ConsoleOnly::ClwbLoop { .. } => {
            (1 << 0, b"console_insn: emulated clwb (logged once)\n")
        }
        ConsoleOnly::Monitorx => (1 << 1, b"console_insn: emulated monitorx (logged once)\n"),
        ConsoleOnly::Mwaitx => (1 << 2, b"console_insn: emulated mwaitx (logged once)\n"),
        ConsoleOnly::Clzero => (1 << 3, b"console_insn: emulated clzero (logged once)\n"),
        ConsoleOnly::ClzeroLoop { .. } => {
            (1 << 4, b"console_insn: emulated clzero loop (logged once)\n")
        }
        ConsoleOnly::Rdpru => (1 << 5, b"console_insn: emulated rdpru (logged once)\n"),
        ConsoleOnly::Rdpid(_) => (1 << 6, b"console_insn: emulated rdpid (logged once)\n"),
        ConsoleOnly::Extrq { .. } => (1 << 7, b"console_insn: emulated extrq (logged once)\n"),
        ConsoleOnly::Insertq { .. } => (1 << 8, b"console_insn: emulated insertq (logged once)\n"),
        ConsoleOnly::Ud2 => return,
    };
    if SEEN_MASK.load(Ordering::Relaxed) & bit == 0
        && SEEN_MASK.fetch_or(bit, Ordering::Relaxed) & bit == 0
    {
        crate::seh::fault::signal_write(msg);
    }
}

/// Emulates form 2 of a `clzero` loop (`mov rax, a; add a, 0x40; clzero; cmp a, b; jb -15`)
/// when `rip` points at the `clzero` instruction (7 bytes into the loop).
/// Returns `Some(true)` if handled, `Some(false)` if memory is not writable,
/// or `None` if the bytes around `rip` do not match form 2.
fn try_emulate_clzero_loop2(uc: &mut ucontext_t, rip: usize) -> Option<bool> {
    let start_va = rip.checked_sub(7)?;
    let mut window = [0u8; 15];
    if !fault::read(start_va, &mut window) {
        return None;
    }
    let loop2 = decode::decode_clzero_loop2(&window)?;

    let first_line = (get_gpr(uc, 0) as usize) & !63;
    // SAFETY: the lines the title's own `clzero` names, title memory it would zero itself.
    if unsafe { fault::zero_lines(first_line, 1) } == 0 {
        return Some(false);
    }
    tally::zeroed(64);

    let a_init = get_gpr(uc, loop2.ptr_reg);
    let limit = get_gpr(uc, loop2.limit_reg);
    if a_init >= limit {
        set_cmp_flags(uc, a_init, limit);
        uc.uc_mcontext.gregs[libc::REG_RIP as usize] = (rip as u64).wrapping_add(8) as i64;
        return Some(true);
    }

    const MOST: usize = (2 << 30) / 64;
    let wanted = ((limit - a_init) as usize).div_ceil(64);
    let passes = wanted.min(MOST);
    let first = (a_init as usize) & !63;
    // SAFETY: the lines the title's own `clzero` names, title memory it would zero itself.
    let done = unsafe { fault::zero_lines(first, passes) };
    if done > 0 {
        tally::zeroed((done * 64) as u64);
    }
    if done < wanted {
        let next_rax = a_init.wrapping_add((done * 64) as u64);
        set_gpr(uc, 0, next_rax);
        set_gpr(uc, loop2.ptr_reg, next_rax.wrapping_add(64));
        return Some(true);
    }
    let last_rax = a_init.wrapping_add(((done - 1) * 64) as u64);
    let final_a = a_init.wrapping_add((done * 64) as u64);
    set_gpr(uc, 0, last_rax);
    set_gpr(uc, loop2.ptr_reg, final_a);
    set_cmp_flags(uc, final_a, limit);
    uc.uc_mcontext.gregs[libc::REG_RIP as usize] = (rip as u64).wrapping_add(8) as i64;
    Some(true)
}

/// over it. Runs on the alternate signal stack with no locks and no allocations.
///
/// # Safety
/// The router's arguments, the kernel's signal frame.
unsafe fn on_illegal_instruction(sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    if sig != SIGILL || info.si_code <= 0 {
        return false;
    }
    let rip = uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize;
    let mut buf = [0u8; 16];
    let n = read_code(rip, &mut buf);
    if n == 0 {
        return false;
    }
    let code = &buf[..n];
    let Some((what, len)) = decode::decode(code) else {
        return false;
    };
    if what == ConsoleOnly::Ud2 {
        return false;
    }

    let mut advance = len as u64;
    match what {
        ConsoleOnly::Ud2 => return false,
        ConsoleOnly::Clwb => {}
        ConsoleOnly::ClwbLoop {
            base,
            limit,
            clwb_len,
        } => {
            let base_val = get_gpr(uc, base);
            let limit_val = get_gpr(uc, limit);
            if let Some(end) = decode::clwb_loop_end(base_val, limit_val) {
                set_gpr(uc, base, end);
                set_cmp_flags(uc, end, limit_val);
            } else {
                advance = u64::from(clwb_len);
            }
        }
        ConsoleOnly::Monitorx | ConsoleOnly::Mwaitx => {
            std::hint::spin_loop();
        }
        ConsoleOnly::Clzero => {
            if len == 3
                && let Some(handled) = try_emulate_clzero_loop2(uc, rip)
            {
                if handled {
                    record_emulated(ConsoleOnly::ClzeroLoop { end_reg: 0 });
                }
                return handled;
            }
            let a32 = code[..len - 3].contains(&0x67);
            let rax = get_gpr(uc, 0);
            let line = (if a32 { rax & 0xFFFF_FFFF } else { rax } as usize) & !63;
            // SAFETY: the lines the title's own `clzero` names, title memory it would zero itself.
            if unsafe { fault::zero_lines(line, 1) } == 0 {
                return false;
            }
            tally::zeroed(64);
        }
        ConsoleOnly::ClzeroLoop { end_reg } => {
            let start = get_gpr(uc, 0) as usize;
            let end = get_gpr(uc, end_reg) as usize;
            const MOST: usize = (2 << 30) / 64;
            let wanted = if end > start {
                (end - start).div_ceil(64)
            } else {
                1
            };
            let passes = wanted.min(MOST);
            let first = start & !63;
            // SAFETY: the lines the title's own `clzero` names, title memory it would zero itself.
            let done = unsafe { fault::zero_lines(first, passes) };
            if done == 0 {
                return false;
            }
            tally::zeroed((done * 64) as u64);
            let next_rax = (start as u64).wrapping_add((done * 64) as u64);
            set_gpr(uc, 0, next_rax);
            if done < wanted {
                record_emulated(what);
                return true;
            }
            set_cmp_flags(uc, next_rax, end as u64);
        }
        ConsoleOnly::Rdpru => {
            let known = (get_gpr(uc, 1) as u32) <= 1;
            let cycles = if known {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: `rdtsc` has no preconditions and touches no memory or flags.
                unsafe {
                    std::arch::x86_64::_rdtsc()
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    0
                }
            } else {
                0
            };
            set_gpr(uc, 0, cycles & 0xFFFF_FFFF);
            set_gpr(uc, 2, cycles >> 32);
        }
        ConsoleOnly::Rdpid(r) => {
            #[cfg(target_arch = "x86_64")]
            let aux = {
                let mut aux = 0u32;
                // SAFETY: `rdtscp` is baseline on x86-64-v3 and returns `IA32_TSC_AUX` in `aux`.
                unsafe { std::arch::x86_64::__rdtscp(&mut aux) };
                u64::from(aux)
            };
            #[cfg(not(target_arch = "x86_64"))]
            let aux = 0u64;
            set_gpr(uc, r, aux);
        }
        ConsoleOnly::Extrq { dst, src, len, idx } => {
            let fp = uc.uc_mcontext.fpregs;
            if fp.is_null() {
                return false;
            }
            // SAFETY: the kernel's fxsave state in the signal frame.
            let xmm = unsafe { &mut (*fp)._xmm };
            let (len, idx) = match src {
                Some(s) => {
                    let e = xmm[s as usize & 15].element;
                    let low = u64::from(e[0]) | (u64::from(e[1]) << 32);
                    (low as u8, (low >> 8) as u8)
                }
                None => (len, idx),
            };
            let d = &mut xmm[dst as usize & 15].element;
            let d_low = u64::from(d[0]) | (u64::from(d[1]) << 32);
            let out = decode::extrq(d_low, len, idx);
            d[0] = out as u32;
            d[1] = (out >> 32) as u32;
            d[2] = 0;
            d[3] = 0;
        }
        ConsoleOnly::Insertq {
            dst,
            src,
            reg,
            len,
            idx,
        } => {
            let fp = uc.uc_mcontext.fpregs;
            if fp.is_null() {
                return false;
            }
            // SAFETY: the kernel's fxsave state in the signal frame.
            let xmm = unsafe { &mut (*fp)._xmm };
            let s = xmm[src as usize & 15].element;
            let s_low = u64::from(s[0]) | (u64::from(s[1]) << 32);
            let s_high = u64::from(s[2]) | (u64::from(s[3]) << 32);
            let (len, idx) = if reg {
                (s_high as u8, (s_high >> 8) as u8)
            } else {
                (len, idx)
            };
            let d = &mut xmm[dst as usize & 15].element;
            let d_low = u64::from(d[0]) | (u64::from(d[1]) << 32);
            let out = decode::insertq(d_low, s_low, len, idx);
            d[0] = out as u32;
            d[1] = (out >> 32) as u32;
            d[2] = 0;
            d[3] = 0;
        }
    }
    uc.uc_mcontext.gregs[libc::REG_RIP as usize] = (rip as u64).wrapping_add(advance) as i64;
    record_emulated(what);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_code_page(code: &[u8]) -> usize {
        pengvin_linux::mem::code(code).unwrap().as_ptr() as usize
    }

    #[test]
    fn static_patching_rewrites_straddling_sites_and_runs_natively() {
        let mut func = vec![
            0x49, 0x89, 0xc8, // mov r8, rcx (3B)
            0x49, 0x89, 0xd1, // mov r9, rdx (3B)
        ];
        func.resize(14, 0x90); // pad so monitorx starts at offset 14 (straddles 16!)
        func.extend([0x0f, 0x01, 0xfa]); // monitorx (14..17)
        func.extend([0x0f, 0x01, 0xfb]); // mwaitx (17..20)
        func.resize(29, 0x90); // pad so 4-byte clwb [rcx] starts at 29 (29..33 straddles 32!)
        func.extend([0x66, 0x0f, 0xae, 0x31]); // clwb [rcx]
        func.resize(45, 0x90); // pad so ClzeroLoop2 starts at 45 (45..50 jmp straddles 48!)
        // mov rax, r8 (4c 89 c0); add r8, 0x40 (49 83 c0 40); clzero; cmp r8, r9 (4d 39 c8); jb -15
        func.extend([
            0x4c, 0x89, 0xc0, 0x49, 0x83, 0xc0, 0x40, 0x0f, 0x01, 0xfc, 0x4d, 0x39, 0xc8, 0x72,
            0xf1,
        ]);
        func.push(0xc3); // ret

        let page = map_code_page(&func);
        let all = MissingFeatures {
            clwb: true,
            monitorx: true,
            clzero: true,
        };
        // SAFETY: `page` is our mapped code page and no thread executes inside it yet.
        let counts =
            unsafe { patch_functions_static(page, 4096, &[(0, func.len())], &[], all, false) };
        assert_eq!(counts.total(), 4);
        assert_eq!(counts.waits, 2);
        assert_eq!(counts.nops, 1);
        assert_eq!(counts.clzero_loop2, 1);

        // SAFETY: `page` holds our patched code.
        unsafe {
            let p = page as *const u8;
            assert_eq!(std::slice::from_raw_parts(p.add(14), 3), [0x0f, 0x1f, 0x00]);
            assert_eq!(std::slice::from_raw_parts(p.add(17), 3), [0xf3, 0x90, 0x90]);
            assert_eq!(std::slice::from_raw_parts(p.add(29), 4), [0x90; 4]);
            assert_eq!(*p.add(45), 0xe9);

            let mut block = vec![0x55u8; 64 * 5];
            let base = block.as_mut_ptr() as usize;
            let first = base.next_multiple_of(64);
            let run: extern "win64" fn(usize, usize) -> usize = std::mem::transmute(page);
            let last_rax = run(first, first + 128);
            assert_eq!(last_rax, first + 64);
            let off = first - base;
            assert!(block[off..off + 128].iter().all(|&b| b == 0));
            assert!(block[off + 128..].iter().all(|&b| b == 0x55));
        }
    }

    #[test]
    fn static_clzero_loop1_becomes_plain_stores() {
        for loop_off in [16usize, 14] {
            for (cmp, by) in [
                ([0x48, 0x39, 0xd0], 2),
                ([0x48, 0x39, 0xc8], 1),
                ([0x4c, 0x39, 0xc0], 8),
            ] {
                let mut head = vec![0x48, 0x89, 0xc8]; // mov rax, rcx
                match by {
                    1 => head.extend([0x48, 0x89, 0xd1]), // mov rcx, rdx
                    8 => head.extend([0x49, 0x89, 0xd0]), // mov r8, rdx
                    _ => {}
                }
                head.resize(loop_off, 0x90);
                let mut code = head;
                code.extend([0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40]);
                code.extend(cmp);
                code.extend([0x72, 0xf4, 0xc3]);

                let page = map_code_page(&code);
                let only_clzero = MissingFeatures {
                    clwb: false,
                    monitorx: false,
                    clzero: true,
                };
                // SAFETY: `page` is our mapped code page, idle.
                let counts = unsafe {
                    patch_functions_static(
                        page,
                        4096,
                        &[(0, code.len())],
                        &[],
                        only_clzero,
                        false,
                    )
                };
                assert_eq!(counts.clzero_loop1, 1);

                let mut block = vec![0xaau8; 64 * 8 + 64];
                let base = block.as_mut_ptr() as usize;
                let first = base.next_multiple_of(64);
                let at = first - base;
                // SAFETY: `page` holds our patched win64 function.
                unsafe {
                    let run: extern "win64" fn(usize, usize) -> usize = std::mem::transmute(page);
                    assert_eq!(run(first + 8, first + 130), first + 8 + 128);
                    assert!(block[at..at + 128].iter().all(|&b| b == 0));
                    assert!(
                        block[..at]
                            .iter()
                            .chain(&block[at + 128..])
                            .all(|&b| b == 0xaa)
                    );
                    block.fill(0xaa);
                    assert_eq!(run(first, first), first + 64);
                    assert!(
                        block[at..at + 64].iter().all(|&b| b == 0) && block[at + 64] == 0xaa
                    );
                }
            }
        }
        assert!(clzero_stub(0x1000, 0x2000, [0x48, 0x39, 0xc0]).is_none());
        assert!(jump(0x1000, 0x9000_0000_0000).is_none());
    }

    #[test]
    fn router_consumer_emulates_console_instructions_and_refuses_ud2_and_bad_clzero() {
        fault::install().unwrap();
        let mut info: siginfo_t = unsafe { std::mem::zeroed() };
        info.si_code = 1; // ILL_ILLOPC (positive, kernel-generated)

        let loop1 = map_code_page(&[
            0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4, 0xc3,
        ]);
        let mut block = vec![0xbbu8; 64 * 4];
        let first = (block.as_mut_ptr() as usize).next_multiple_of(64);
        let off = first - block.as_mut_ptr() as usize;
        let mut uc: ucontext_t = unsafe { std::mem::zeroed() };
        uc.uc_mcontext.gregs[libc::REG_RIP as usize] = loop1 as i64;
        set_gpr(&mut uc, 0, first as u64);
        set_gpr(&mut uc, 2, (first + 128) as u64);
        // SAFETY: synthetic signal frame pointing at our mapped code page.
        assert!(unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });
        assert_eq!(uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize, loop1 + 12);
        assert_eq!(get_gpr(&uc, 0), (first + 128) as u64);
        assert!(block[off..off + 128].iter().all(|&b| b == 0));
        assert!(block[off + 128..off + 192].iter().all(|&b| b == 0xbb));

        let loop2 = map_code_page(&[
            0x4c, 0x89, 0xc0, 0x49, 0x83, 0xc0, 0x40, 0x0f, 0x01, 0xfc, 0x4d, 0x39, 0xc8, 0x72,
            0xf1, 0xc3,
        ]);
        block.fill(0xcc);
        uc = unsafe { std::mem::zeroed() };
        uc.uc_mcontext.gregs[libc::REG_RIP as usize] = (loop2 + 7) as i64;
        set_gpr(&mut uc, 0, first as u64); // rax = first line
        set_gpr(&mut uc, 8, (first + 64) as u64); // r8 = already stepped once
        set_gpr(&mut uc, 9, (first + 128) as u64); // r9 = limit
        assert!(unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });
        assert_eq!(uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize, loop2 + 15);
        assert_eq!(get_gpr(&uc, 0), (first + 64) as u64);
        assert_eq!(get_gpr(&uc, 8), (first + 128) as u64);
        assert!(block[off..off + 128].iter().all(|&b| b == 0));
        assert!(block[off + 128..off + 192].iter().all(|&b| b == 0xcc));

        let solo_clzero = map_code_page(&[0x0f, 0x01, 0xfc, 0xc3]);
        uc = unsafe { std::mem::zeroed() };
        uc.uc_mcontext.gregs[libc::REG_RIP as usize] = solo_clzero as i64;
        set_gpr(&mut uc, 0, 4096); // unmapped below mmap_min_addr
        assert!(!unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });

        let ud2 = map_code_page(&[0x0f, 0x0b, 0xc3]);
        uc = unsafe { std::mem::zeroed() };
        uc.uc_mcontext.gregs[libc::REG_RIP as usize] = ud2 as i64;
        assert!(!unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });

        let sse4a = map_code_page(&[
            0x66, 0x0f, 0x78, 0xc1, 0x08, 0x04, // extrq xmm1, 8, 4
            0xf2, 0x0f, 0x78, 0xd1, 0x08, 0x08, // insertq xmm2, xmm1, 8, 8
            0xc3,
        ]);
        let mut fp: libc::_libc_fpstate = unsafe { std::mem::zeroed() };
        fp._xmm[1].element = [0x0000_0ab0, 0, 0xdead_beef, 0x1234_5678];
        fp._xmm[2].element = [0x0000_0055, 0, 0xfeed_face, 0x8765_4321];
        uc = unsafe { std::mem::zeroed() };
        uc.uc_mcontext.fpregs = &mut fp;
        uc.uc_mcontext.gregs[libc::REG_RIP as usize] = sse4a as i64;
        assert!(unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });
        assert_eq!(uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize, sse4a + 6);
        assert_eq!(fp._xmm[1].element, [0xab, 0, 0, 0]);
        assert!(unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });
        assert_eq!(uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize, sse4a + 12);
        assert_eq!(fp._xmm[2].element, [0xab55, 0, 0, 0]);
    }

    #[test]
    fn leaf_gap_scanner_patches_clzero_loops_without_pdata_and_ignores_bare_bytes() {
        assert_eq!(
            uncovered_gaps(&[(0x1000, 0x5000)], &[(0x1000, 0x2000), (0x3000, 0x3500)]),
            vec![(0x2000, 0x3000), (0x3500, 0x5000)]
        );
        let mut gap = vec![
            0xe8, 0x46, 0x0f, 0x01, 0xfc, // call rel32 whose displacement contains 0f 01 fc
            0x90, 0x90, 0x90,
        ];
        gap.extend([
            0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x4c, 0x39, 0xd0, 0x72, 0xf4,
        ]);
        gap.push(0x90);
        gap.extend([
            0x4c, 0x89, 0xd0, 0x49, 0x83, 0xc2, 0x40, 0x0f, 0x01, 0xfc, 0x4d, 0x39, 0xda, 0x72,
            0xf1,
        ]);
        let sites = decode::scan_leaf_clzero_loops(&gap);
        assert_eq!(sites.len(), 2);
        assert!(matches!(sites[0], StaticSite::ClzeroLoop1 { offset: 8, .. }));
        assert!(matches!(sites[1], StaticSite::ClzeroLoop2 { offset: 21, .. }));
    }

    /// Four threads trap at one 16-byte-straddling `monitorx` at once: every one of them resumes
    /// past the whole instruction, and nothing rewrites the site (the native path emulates in the
    /// handler instead of hot-patching, so there is no patch to tear).
    #[test]
    fn concurrent_faults_at_a_straddling_wait_site_all_advance_past_it() {
        fault::install().unwrap();
        let mut code = vec![0x90u8; 14];
        code.extend([0x0f, 0x01, 0xfa, 0xc3]);
        let site = map_code_page(&code) + 14;
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut info: siginfo_t = unsafe { std::mem::zeroed() };
                    info.si_code = 1; // ILL_ILLOPC (positive, kernel-generated)
                    let mut uc: ucontext_t = unsafe { std::mem::zeroed() };
                    uc.uc_mcontext.gregs[libc::REG_RIP as usize] = site as i64;
                    barrier.wait();
                    // SAFETY: a synthetic signal frame pointing at our mapped code page.
                    assert!(unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });
                    assert_eq!(
                        uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize,
                        site + 3,
                        "a thread resumed inside the instruction"
                    );
                });
            }
        });
        // SAFETY: `site` is our mapped code, and no thread is executing in it.
        assert_eq!(unsafe { std::slice::from_raw_parts(site as *const u8, 3) }, [0x0f, 0x01, 0xfa]);
    }

    /// Four threads trap inside the same 16-byte-straddling `clzero` loop at once: each one's whole
    /// loop is emulated for its own lines and it resumes past the loop, never at the `clzero` alone
    /// (the native handler reads the loop's snapshot in one piece and never rewrites the code).
    #[test]
    fn concurrent_clzero_loop_faults_never_resume_inside_the_loop() {
        fault::install().unwrap();
        let loop_code = [
            0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4, 0xc3,
        ];
        let mut code = vec![0x90u8; 14];
        code.extend(loop_code);
        let site = map_code_page(&code) + 14;
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let mut info: siginfo_t = unsafe { std::mem::zeroed() };
                    info.si_code = 1; // ILL_ILLOPC
                    let mut block = vec![0xbbu8; 64 * 4];
                    let first = (block.as_mut_ptr() as usize).next_multiple_of(64);
                    let off = first - block.as_mut_ptr() as usize;
                    let mut uc: ucontext_t = unsafe { std::mem::zeroed() };
                    uc.uc_mcontext.gregs[libc::REG_RIP as usize] = site as i64;
                    set_gpr(&mut uc, 0, first as u64);
                    set_gpr(&mut uc, 2, (first + 128) as u64);
                    barrier.wait();
                    // SAFETY: a synthetic signal frame pointing at our mapped code page.
                    assert!(unsafe { on_illegal_instruction(SIGILL, &info, &mut uc) });
                    assert_eq!(
                        uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize,
                        site + 12,
                        "a thread resumed inside the loop"
                    );
                    assert_eq!(get_gpr(&uc, 0), (first + 128) as u64);
                    assert!(block[off..off + 128].iter().all(|&b| b == 0), "the loop's lines");
                    assert!(block[off + 128..].iter().all(|&b| b == 0xbb), "and no further");
                });
            }
        });
        // SAFETY: `site` is our mapped code, and no thread is executing in it.
        assert_eq!(unsafe { std::slice::from_raw_parts(site as *const u8, 12) }, &loop_code[..12]);
    }
}
