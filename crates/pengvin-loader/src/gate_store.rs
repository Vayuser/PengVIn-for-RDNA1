//! ```text
//! site:   jmp relay; int3; int3       ; over `lea rcx, [rip+disp32]`
//! relay:  call [stub]                 ; FF 15, the stub's address below
//!         jmp +8
//!         <stub>                      ; imm64
//!         mov rcx, <the lea's address>
//!         jmp [rip+0]; <site + 7>
//! ```

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::frame_rate::Patched;
use crate::resolution::{Site, matches};

pub type Sink = extern "win64" fn(at: u64, value: u64, init: bool);

#[derive(Debug, Clone, Copy)]
pub struct Code {
    pub rva: usize,
    pub bytes: &'static [u8],
    pub rip_relative: &'static [usize],
}

const LOAD_POINTER: [u8; 3] = [0x48, 0x8B, 0x05];
const TEST_POINTER: [u8; 5] = [0x48, 0x85, 0xC0, 0x74, 0x0A];
const LOAD_COUNTER: [u8; 3] = [0x48, 0x8B, 0x0D];
const STORE_RET: [u8; 4] = [0x48, 0x89, 0x08, 0xC3];
const STORE_LEN: usize = 23;
const LOAD_POINTER_LEN: usize = 7;
const STORE: [u8; 3] = [0x48, 0x89, 0x08];
const LEA_RCX: [u8; 3] = [0x48, 0x8D, 0x0D];
const LEA_LEN: usize = 7;

struct Setup {
    base: usize,
    sink: Sink,
}

static SETUP: OnceLock<Setup> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SINK: AtomicUsize = AtomicUsize::new(0);

core::arch::global_asm!(
    ".text",
    ".globl pengvin_gate_store_hook",
    ".hidden pengvin_gate_store_hook",
    ".type pengvin_gate_store_hook, @function",
    "pengvin_gate_store_hook:",
    "sub rsp, 0x28",
    "call qword ptr [rip + {original}]",
    "pushfq",
    "push rax",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "sub rsp, 0x80",
    "movdqu xmmword ptr [rsp + 0x20], xmm0",
    "movdqu xmmword ptr [rsp + 0x30], xmm1",
    "movdqu xmmword ptr [rsp + 0x40], xmm2",
    "movdqu xmmword ptr [rsp + 0x50], xmm3",
    "movdqu xmmword ptr [rsp + 0x60], xmm4",
    "movdqu xmmword ptr [rsp + 0x70], xmm5",
    "test rax, rax",
    "jz 2f",
    "mov rdx, rcx",
    "mov rcx, rax",
    "xor r8d, r8d",
    "call qword ptr [rip + {sink}]",
    "2:",
    "movdqu xmm0, xmmword ptr [rsp + 0x20]",
    "movdqu xmm1, xmmword ptr [rsp + 0x30]",
    "movdqu xmm2, xmmword ptr [rsp + 0x40]",
    "movdqu xmm3, xmmword ptr [rsp + 0x50]",
    "movdqu xmm4, xmmword ptr [rsp + 0x60]",
    "movdqu xmm5, xmmword ptr [rsp + 0x70]",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "popfq",
    "lea rsp, [rsp + 0x28]",
    "ret",
    ".size pengvin_gate_store_hook, . - pengvin_gate_store_hook",
    original = sym ORIGINAL,
    sink = sym SINK,
);

// The init store's stub, called from its relay in the middle of a title function: the stack's
// alignment there is not known, so it is aligned here. rax holds the word's address and rcx the
// value just stored.
core::arch::global_asm!(
    ".text",
    ".globl pengvin_gate_init_stub",
    ".hidden pengvin_gate_init_stub",
    ".type pengvin_gate_init_stub, @function",
    "pengvin_gate_init_stub:",
    "pushfq",
    "push rax",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rbp",
    "mov rbp, rsp",
    "and rsp, -16",
    "sub rsp, 0x80",
    "movdqu xmmword ptr [rsp + 0x20], xmm0",
    "movdqu xmmword ptr [rsp + 0x30], xmm1",
    "movdqu xmmword ptr [rsp + 0x40], xmm2",
    "movdqu xmmword ptr [rsp + 0x50], xmm3",
    "movdqu xmmword ptr [rsp + 0x60], xmm4",
    "movdqu xmmword ptr [rsp + 0x70], xmm5",
    "mov rdx, rcx",
    "mov rcx, rax",
    "mov r8d, 1",
    "call qword ptr [rip + {sink}]",
    "movdqu xmm0, xmmword ptr [rsp + 0x20]",
    "movdqu xmm1, xmmword ptr [rsp + 0x30]",
    "movdqu xmm2, xmmword ptr [rsp + 0x40]",
    "movdqu xmm3, xmmword ptr [rsp + 0x50]",
    "movdqu xmm4, xmmword ptr [rsp + 0x60]",
    "movdqu xmm5, xmmword ptr [rsp + 0x70]",
    "mov rsp, rbp",
    "pop rbp",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "popfq",
    "ret",
    ".size pengvin_gate_init_stub, . - pengvin_gate_init_stub",
    sink = sym SINK,
);

unsafe extern "C" {
    fn pengvin_gate_store_hook();
    fn pengvin_gate_init_stub();
}

#[derive(Debug, PartialEq, Eq)]
struct Plan {
    site: usize,
    lea: usize,
}

fn rel32(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn plan(size: usize, store: &Code, init: &Code, pointer: usize, counter: usize) -> Result<Plan, &'static str> {
    if pointer.checked_add(8).is_none_or(|end| end > size) || counter.checked_add(8).is_none_or(|end| end > size) {
        return Err("the pointer cell or the counter is outside the image");
    }
    let b = store.bytes;
    if b.len() != STORE_LEN
        || b[..3] != LOAD_POINTER
        || b[7..12] != TEST_POINTER
        || b[12..15] != LOAD_COUNTER
        || b[19..] != STORE_RET
        || store.rip_relative != [3, 15]
    {
        return Err("the counter store is not `mov rax, [rip+disp32]; test rax, rax; je; mov rcx, [rip+disp32]; mov [rax], rcx; ret`");
    }
    let aimed = |at: usize, end: usize| (store.rva + end).checked_add_signed(rel32(b, at) as isize);
    if aimed(3, LOAD_POINTER_LEN) != Some(pointer) {
        return Err("the counter store does not read the pointer cell");
    }
    if aimed(15, 19) != Some(counter) {
        return Err("the counter store does not read the counter");
    }
    let len = init.bytes.len();
    if len < STORE.len() + LEA_LEN
        || init.bytes[len - LEA_LEN - STORE.len()..len - LEA_LEN] != STORE
        || init.bytes[len - LEA_LEN..len - 4] != LEA_RCX
        || !init.rip_relative.contains(&(len - 4))
    {
        return Err("the init run does not end in `mov [rax], rcx; lea rcx, [rip+disp32]`");
    }
    let site = init.rva + len - LEA_LEN;
    let lea = (site + LEA_LEN)
        .checked_add_signed(rel32(init.bytes, len - 4) as isize)
        .ok_or("the init run's lea aims outside the address space")?;
    Ok(Plan { site, lea })
}

fn relay(lea: usize, back: usize) -> Vec<u8> {
    let mut code = Vec::with_capacity(40);
    code.extend([0xFF, 0x15, 0x02, 0x00, 0x00, 0x00]); // call [rip+2]
    code.extend([0xEB, 0x08]); // jmp +8, over the stub's address
    code.extend((pengvin_gate_init_stub as *const () as usize as u64).to_le_bytes());
    code.extend([0x48, 0xB9]); // mov rcx, imm64
    code.extend((lea as u64).to_le_bytes());
    code.extend(crate::near::absolute_jump(back));
    code
}

/// # Safety
/// The image of `size` bytes at `base` stays mapped and none of its code runs yet; no branch
/// enters `store` but at its start, and no branch lands on `init`'s last 7 bytes.
pub unsafe fn install(base: usize, size: usize, store: Code, init: Code, pointer: usize, counter: usize, sink: Sink) -> bool {
    // SAFETY: `try_install` asks what this function's caller promises, passed on unchanged.
    match unsafe { try_install(base, size, store, init, pointer, counter, sink) } {
        Ok(()) => {
            tracing::info!(
                store = format_args!("{:#x}", store.rva),
                init = format_args!("{:#x}", init.rva + init.bytes.len() - LEA_LEN),
                "gate store: the title's stores to its memory-gate word are told to the queue"
            );
            true
        }
        Err(why) => {
            tracing::warn!(
                store = format_args!("{:#x}", store.rva),
                init = format_args!("{:#x}", init.rva),
                why,
                "gate store: NOT hooked, the title's stores to its memory-gate word are not told"
            );
            false
        }
    }
}

/// # Safety
/// As [`install`]'s.
unsafe fn try_install(base: usize, size: usize, store: Code, init: Code, pointer: usize, counter: usize, sink: Sink) -> Result<(), &'static str> {
    let Plan { site, lea } = plan(size, &store, &init, pointer, counter)?;
    for (code, what) in [(&store, "the counter store"), (&init, "the init store")] {
        // SAFETY: the caller's promise: the image is mapped.
        match unsafe { matches(base, size, &Site { at: code.rva, what, bytes: code.bytes }) } {
            Patched::Done => {}
            Patched::Differs => return Err("the title's bytes are not the ones expected"),
            Patched::Failed(why) => return Err(why),
        }
    }
    if SETUP.get().is_some() {
        return Err("already installed");
    }
    SINK.store(sink as usize, Ordering::Release);

    let at = base + site;
    let back = at + LEA_LEN;
    // SAFETY: the relay goes into fresh stub memory; nothing jumps to it until the site is written.
    let jump = unsafe { crate::near::emit_near_stub("the init store's relay", at, |_| Some(relay(base + lea, back))) }.ok_or("no stub memory within reach of the init store")?;
    let displaced: [u8; LEA_LEN] = init.bytes[init.bytes.len() - LEA_LEN..].try_into().expect("seven bytes");
    // SAFETY: the checked `lea`, which no code runs yet (the caller's promise).
    unsafe {
        pengvin_linux::mem::patch(at, LEA_LEN, |bytes| {
            bytes[..5].copy_from_slice(&jump);
            bytes[5..].fill(0xCC);
        })
    }
    .map_err(|error| {
        tracing::warn!(%error, "gate store: patching the init store failed");
        "the init store's code could not be written"
    })?;

    // SAFETY: the counter store's first instruction, checked above: seven bytes whose field at 3
    // is RIP-relative, which no branch enters past its start (the rest of the function stays in
    // place, the copy jumps to it); the hook has the function's signature (none) and keeps every
    // register.
    let detoured = unsafe {
        crate::detour::detour(base + store.rva, &store.bytes[..LOAD_POINTER_LEN], &[3], pengvin_gate_store_hook as *const () as usize, &ORIGINAL)
    };
    if let Err(error) = detoured {
        tracing::warn!(%error, "gate store: the counter store could not be detoured");
        // SAFETY: as above; the bytes the site had. The relay's stub memory stays (it cannot be
        // freed) but nothing jumps to it.
        if unsafe { pengvin_linux::mem::patch(at, LEA_LEN, |bytes| bytes.copy_from_slice(&displaced)) }.is_err() {
            tracing::error!("gate store: the init store's code could not be put back");
        }
        return Err("the counter store could not be detoured");
    }
    SETUP.set(Setup { base, sink }).ok().ok_or("already installed")
}

pub fn base() -> Option<usize> {
    SETUP.get().map(|s| s.base)
}

pub fn sink() -> Option<Sink> {
    SETUP.get().map(|s| s.sink)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::arch::x86_64::__m128i;
    use pengvin_probe::Mutex;

    const STORE_AT: usize = 0x0;
    const INIT_AT: usize = 0x40;
    const POINTER_CELL: usize = 0x1000;
    const COUNTER_CELL: usize = 0x1008;
    const ONE_CELL: usize = 0x1010;
    const WORD: usize = 0x1020;
    const LEA_AIM: usize = 0x1040;
    const COUNTER: u64 = 0x1234_5678_9abc;

    fn disp(field_end: usize, to: usize) -> [u8; 4] {
        (to as i32 - field_end as i32).to_le_bytes()
    }

    fn store_bytes() -> [u8; 23] {
        let mut f = [0u8; 23];
        f[..3].copy_from_slice(&LOAD_POINTER);
        f[3..7].copy_from_slice(&disp(STORE_AT + 7, POINTER_CELL));
        f[7..12].copy_from_slice(&[0x48, 0x85, 0xC0, 0x74, 0x0A]); // test rax, rax; je +10
        f[12..15].copy_from_slice(&[0x48, 0x8B, 0x0D]); // mov rcx, [rip+disp32]
        f[15..19].copy_from_slice(&disp(STORE_AT + 19, COUNTER_CELL));
        f[19..22].copy_from_slice(&STORE);
        f[22] = 0xC3;
        f
    }

    fn init_bytes() -> [u8; 23] {
        let mut f = [0u8; 23];
        f[..3].copy_from_slice(&[0x48, 0x8B, 0x0D]); // mov rcx, [rip+disp32]
        f[3..7].copy_from_slice(&disp(INIT_AT + 7, ONE_CELL));
        f[7..12].copy_from_slice(&[0x45, 0x31, 0xC0, 0x31, 0xF6]); // xor r8d, r8d; xor esi, esi
        f[12..15].copy_from_slice(&STORE);
        f[15..18].copy_from_slice(&LEA_RCX);
        f[18..22].copy_from_slice(&disp(INIT_AT + 22, LEA_AIM));
        f[22] = 0xC3;
        f
    }

    fn leak(bytes: &[u8]) -> &'static [u8] {
        Box::leak(bytes.to_vec().into_boxed_slice())
    }

    fn codes() -> (Code, Code) {
        let store = Code { rva: STORE_AT, bytes: leak(&store_bytes()), rip_relative: &[3, 15] };
        let init = Code { rva: INIT_AT, bytes: leak(&init_bytes()[..22]), rip_relative: &[3, 18] };
        (store, init)
    }

    fn image() -> usize {
        let mut code = vec![0xCC; 0x1000];
        code[STORE_AT..STORE_AT + 23].copy_from_slice(&store_bytes());
        code[INIT_AT..INIT_AT + 23].copy_from_slice(&init_bytes());
        let (code, _) = pengvin_linux::mem::code_with_data(&code, 0x1000).unwrap();
        let base = code.as_ptr() as usize;
        // SAFETY: the data page `code_with_data` put right after the code page, read and write.
        unsafe {
            cell(base, COUNTER_CELL).write(COUNTER);
            cell(base, ONE_CELL).write(1);
        }
        base
    }

    fn cell(base: usize, at: usize) -> *mut u64 {
        (base + at) as *mut u64
    }

    static TOLD: Mutex<Vec<(u64, u64, bool, bool)>> = Mutex::new(Vec::new());

    #[repr(align(16))]
    struct Probe(u128);

    extern "win64" fn record(at: u64, value: u64, init: bool) {
        let probe = std::hint::black_box(Probe(0));
        let aligned = std::hint::black_box(&raw const probe.0 as usize).is_multiple_of(16);
        TOLD.lock().unwrap().push((at, value, init, aligned));
    }

    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    struct State {
        gp: [u64; 8],
        flags: u64,
        xmm: [u128; 6],
    }

    fn run(entry: usize, rax: u64, pad: usize) -> State {
        let (mut rax, mut rcx, mut rdx, mut rsi) = (rax, 0xC1C1, 0xD1D1, 0x5151);
        let (mut r8, mut r9, mut r10, mut r11) = (0x8888, 0x9999, 0xAAAA, 0xBBBB);
        let x = |i: u128| -> __m128i {
            // SAFETY: 16 bytes for 16 bytes.
            unsafe { std::mem::transmute(i * 0x0101_0101_0101_0101_0101_0101_0101_0101) }
        };
        let mut xs = [x(1), x(2), x(3), x(4), x(5), x(6)];
        let flags: u64;
        // SAFETY: the code at `entry` is a win64 function, or one of the test's runs ending in
        // `ret`; what it may change is named, and it keeps what win64 keeps (rbx, rbp, rdi, r12-r15, xmm6-15).
        unsafe {
            std::arch::asm!(
                "sub rsp, {pad}",
                "call {f}",
                "pushfq",
                "pop {flags}",
                "add rsp, {pad}",
                f = in(reg) entry,
                pad = in(reg) pad,
                flags = out(reg) flags,
                inout("rax") rax,
                inout("rcx") rcx,
                inout("rdx") rdx,
                inout("rsi") rsi,
                inout("r8") r8,
                inout("r9") r9,
                inout("r10") r10,
                inout("r11") r11,
                inout("xmm0") xs[0],
                inout("xmm1") xs[1],
                inout("xmm2") xs[2],
                inout("xmm3") xs[3],
                inout("xmm4") xs[4],
                inout("xmm5") xs[5],
            );
        }
        // SAFETY: 16 bytes for 16 bytes.
        let xmm = xs.map(|v| unsafe { std::mem::transmute::<__m128i, u128>(v) });
        State { gp: [rax, rcx, rdx, rsi, r8, r9, r10, r11], flags: flags & 0xCD5, xmm }
    }

    fn told() -> Vec<(u64, u64, bool, bool)> {
        std::mem::take(&mut *TOLD.lock().unwrap())
    }

    #[test]
    fn the_stores_are_told_and_the_registers_are_as_the_title_leaves_them() {
        let base = image();
        let word = base + WORD;
        let store_fn = base + STORE_AT;
        let init_fn = base + INIT_AT;
        // SAFETY: the data page of the image above, written only by this test and its runs.
        let set = |at: usize, v: u64| unsafe { cell(base, at).write_volatile(v) };
        // SAFETY: as above, the image's data page, written only by this test and its runs.
        let get = |at: usize| unsafe { cell(base, at).read_volatile() };

        let mut before = Vec::new();
        for pad in [0, 8] {
            set(POINTER_CELL, word as u64);
            set(WORD, 0);
            let stored = run(store_fn, 0xFEED, pad);
            assert_eq!(get(WORD), COUNTER);
            set(POINTER_CELL, 0);
            set(WORD, 0);
            let none = run(store_fn, 0xFEED, pad);
            assert_eq!(get(WORD), 0);
            let init = run(init_fn, word as u64, pad);
            assert_eq!(get(WORD), 1);
            before.push((stored, none, init));
        }
        assert!(told().is_empty());

        let (store, init) = codes();
        // SAFETY: the image above; nothing runs its code during the install.
        assert!(unsafe { install(base, 0x2000, store, init, POINTER_CELL, COUNTER_CELL, record) });
        assert_eq!(super::base(), Some(base));
        // SAFETY: the patched code page.
        let code = |at: usize| unsafe { std::slice::from_raw_parts((base + at) as *const u8, 7) };
        assert_eq!((code(STORE_AT)[0], &code(STORE_AT)[5..]), (0xE9, &[0xCC, 0xCC][..]));
        assert_eq!((code(INIT_AT + 15)[0], &code(INIT_AT + 15)[5..]), (0xE9, &[0xCC, 0xCC][..]));

        for (pad, (stored, none, init)) in [0, 8].into_iter().zip(before) {
            set(POINTER_CELL, word as u64);
            set(WORD, 0);
            assert_eq!(run(store_fn, 0xFEED, pad), stored, "the counter store, pad {pad}");
            assert_eq!(get(WORD), COUNTER, "the title's store happened");
            assert_eq!(told(), [(word as u64, COUNTER, false, true)]);

            set(POINTER_CELL, 0);
            set(WORD, 0);
            assert_eq!(run(store_fn, 0xFEED, pad), none, "the counter store with no word, pad {pad}");
            assert_eq!(get(WORD), 0);
            assert!(told().is_empty(), "no word, nothing told");

            assert_eq!(run(init_fn, word as u64, pad), init, "the init store, pad {pad}");
            assert_eq!(init.gp[1], (base + LEA_AIM) as u64, "rcx holds the lea's address");
            assert_eq!(get(WORD), 1, "the title's store happened");
            assert_eq!(told(), [(word as u64, 1, true, true)]);
        }

        let (store, init) = codes();
        // SAFETY: as above; refused before anything is written.
        assert!(!unsafe { install(base, 0x2000, store, init, POINTER_CELL, COUNTER_CELL, record) }, "a second install is refused");
    }

    #[test]
    fn a_plan_is_refused_for_other_shapes() {
        let (store, init) = codes();
        assert_eq!(plan(0x2000, &store, &init, POINTER_CELL, COUNTER_CELL), Ok(Plan { site: INIT_AT + 15, lea: LEA_AIM }));
        assert!(plan(0x2000, &store, &init, COUNTER_CELL, COUNTER_CELL).is_err(), "not the cell it reads");
        assert!(plan(0x2000, &store, &init, POINTER_CELL, POINTER_CELL).is_err(), "not the counter it loads");
        assert!(plan(0x2000, &store, &init, POINTER_CELL, ONE_CELL).is_err(), "another counter");
        assert!(plan(0x1000, &store, &init, POINTER_CELL, COUNTER_CELL).is_err(), "cells outside the image");
        let moved = Code { rip_relative: &[3, 19], ..init };
        assert!(plan(0x2000, &store, &moved, POINTER_CELL, COUNTER_CELL).is_err(), "the lea's field is not named");
        let short = Code { bytes: &init.bytes[..21], ..init };
        assert!(plan(0x2000, &store, &short, POINTER_CELL, COUNTER_CELL).is_err(), "no lea at the end");
        let mut other = store_bytes();
        other[1] = 0x8D;
        let other = Code { bytes: leak(&other), ..store };
        assert!(plan(0x2000, &other, &init, POINTER_CELL, COUNTER_CELL).is_err(), "not a load");
        let first_seven = Code { bytes: &store.bytes[..7], rip_relative: &[3], ..store };
        assert!(plan(0x2000, &first_seven, &init, POINTER_CELL, COUNTER_CELL).is_err(), "only the first instruction");
        let one_field = Code { rip_relative: &[3], ..store };
        assert!(plan(0x2000, &one_field, &init, POINTER_CELL, COUNTER_CELL).is_err(), "the counter's field is not named");
        for (at, to) in [(11, 0x09), (11, 0x0B), (19, 0x4C), (22, 0xC2), (8, 0x86), (14, 0x0C)] {
            let mut other = store_bytes();
            other[at] = to;
            let other = Code { bytes: leak(&other), ..store };
            assert!(plan(0x2000, &other, &init, POINTER_CELL, COUNTER_CELL).is_err(), "byte {at} changed");
        }
        let mut aimed_elsewhere = store_bytes();
        aimed_elsewhere[15..19].copy_from_slice(&disp(STORE_AT + 19, ONE_CELL));
        let aimed_elsewhere = Code { bytes: leak(&aimed_elsewhere), ..store };
        assert!(plan(0x2000, &aimed_elsewhere, &init, POINTER_CELL, COUNTER_CELL).is_err(), "a wrong counter aim");
    }

    #[test]
    fn other_bytes_are_refused_and_nothing_is_written() {
        let base = image();
        let (store, init) = codes();
        let mut changed = init_bytes();
        changed[8] = 0x33;
        let init = Code { bytes: leak(&changed[..22]), ..init };
        // SAFETY: the image above; refused before anything is written.
        assert!(!unsafe { install(base, 0x2000, store, init, POINTER_CELL, COUNTER_CELL, record) });
        // SAFETY: the code page of the image above.
        let code = unsafe { std::slice::from_raw_parts(base as *const u8, 0x60) };
        assert_eq!(&code[STORE_AT..STORE_AT + 23], store_bytes());
        assert_eq!(&code[INIT_AT..INIT_AT + 23], init_bytes());
    }

    #[test]
    fn a_counter_store_that_differs_past_its_first_instruction_is_refused() {
        let base = image();
        let (store, init) = codes();
        let mut changed = store_bytes();
        changed[22] = 0xC2;
        let store = Code { bytes: leak(&changed), ..store };
        // SAFETY: the image above; refused before anything is written.
        assert!(!unsafe { install(base, 0x2000, store, init, POINTER_CELL, COUNTER_CELL, record) });
        // SAFETY: the code page of the image above.
        let code = unsafe { std::slice::from_raw_parts(base as *const u8, 0x60) };
        assert_eq!(&code[STORE_AT..STORE_AT + 23], store_bytes());
        assert_eq!(&code[INIT_AT..INIT_AT + 23], init_bytes());
    }
}
