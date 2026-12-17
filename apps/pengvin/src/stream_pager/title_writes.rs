//! The title's writer hooks (`dev.pager_vram`, with `dev.nv05`): each site of
//! [`pengvin_game::hooks::TitleWrites`] tells [`super::vram::written`] the range the title has just
//! finished writing, on the title thread that wrote it.
//!
//! A site's whole instructions become a `call` to a stub in near memory
//! ([`pengvin_loader::detour::call_stub`], the call's bytes and NOPs over them), as the gate store's
//! init site is relayed (`pengvin_loader::gate_store`):
//!
//! ```text
//! site:  call stub; nop...                ; over the site's `len` bytes
//! stub:  <the site's first `before` bytes>
//!        push <kind>                      ; 6A ib: the site's index, no register touched
//!        call [rip+2]; jmp +8; <observer> ; FF 15, EB 08, imm64
//!        lea rsp, [rsp+8]                 ; drops the kind, flags untouched
//!        <the site's other bytes>
//!        ret                              ; behind the site
//! ```
//!
//! A site that is a function's epilogue ([`Resume::Returns`]: the cracked-glass rebuilds) becomes
//! a `jmp` to its stub instead ([`pengvin_loader::detour::jump_stub`], `int3` behind it): the stub
//! is the same without the last `ret`, as the moved epilogue ends in the function's own, and its
//! moved instructions run at the site's stack (they release the frame and pop the registers).
//!
//! A site that is a tail call ([`Resume::TailCall`]: the software stream decoders) becomes a `jmp`
//! to a stub that measures the call:
//!
//! ```text
//! stub:  mov r10, [rsi+cursor]            ; the decoder's destination cursor before it runs
//!        push r10; sub rsp, 0x28          ; a frame of ours: aligned, the callee's shadow space
//!        <the site's argument moves>
//!        call [rip+2]; jmp +8; <callee>   ; the tail jump's target, absolute
//!        add rsp, 0x28; pop r10
//!        push <kind>; call <observer>; lea rsp, [rsp+8]
//!        <the site's frame release>       ; add rsp, 0x28; pop rdi; pop rsi
//!        ret                              ; to the function's caller, the callee's rax kept
//! ```
//!
//! The site's stack is 16-byte aligned (sub_141330a50 pushes two registers and takes 0x28), so the
//! callee runs aligned as before, with no stack argument (it takes rcx and rdx; r8 and r9 reach it
//! unchanged, r10 is volatile). Its span reads the cursor again behind the call (rsi is kept by
//! the callee).
//!
//! What each site did is counted ([`counts`]) for the `stats: pager_vram` line: its runs, the
//! ranges it told and their bytes, those outside window A and, of them, those in window B, and why
//! the unmap and the decoders told nothing when they did not. A range in window B is not moved to
//! A: window B is the GPU-only twin, whose pages the CPU cannot touch (`pengvin_gpu::um` maps them
//! with no access; `xmem` refuses CPU access there), so no title write lands there; the count
//! shows any that would.
//!
//! The observer (`pengvin_title_write_seen`) keeps every volatile general register, the flags and
//! xmm0-5 (as the gate store's stubs do), aligns the stack, and calls [`seen`] with the kind and
//! the saved registers (rsi too, which a glass site's span reads); the Rust side keeps xmm6-15 and
//! the other non-volatile registers by the Win64 ABI. It does not keep the upper halves of the ymm
//! registers: no site's code reads them after the site (the writeback is a leaf with no vector
//! register; the transform's tail jump goes to `fwEntityBatch_MarkInstanceBoundsDirty`, which reads
//! rcx alone; the Z loop and the distance store go on with VEX moves of xmm0/xmm1's low lanes and a
//! `ret`; the initial glass build goes on to a call and 128-bit restores of xmm6-15, and the glass
//! epilogues return, where the Win64 ABI keeps no upper half). The moved instructions of a `call`
//! site run eight bytes lower on the stack than at the site: none of them names rsp.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use super::ledger::Windows;
use pengvin_game::hooks::{Outcome, Resume, SiteRegs, Span, TitleWrites, WriteSite};
use pengvin_loader::detour::DetourError;

/// The registers as the observer saved them, from its frame pointer + 8. Above them: the stub's
/// return, the kind, then the site's stack (for a `call` site, the call's return first).
#[repr(C)]
struct Saved {
    rsi: usize,
    r11: usize,
    r10: usize,
    r9: usize,
    r8: usize,
    rdx: usize,
    rcx: usize,
    rax: usize,
    rflags: usize,
}

core::arch::global_asm!(
    ".text",
    ".globl pengvin_title_write_seen",
    ".hidden pengvin_title_write_seen",
    ".type pengvin_title_write_seen, @function",
    "pengvin_title_write_seen:",
    // [rsp] the stub's return, [rsp+8] the kind.
    "pushfq",
    "push rax",
    "push rcx",
    "push rdx",
    "push r8",
    "push r9",
    "push r10",
    "push r11",
    "push rsi",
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
    "mov rcx, qword ptr [rbp + 0x58]",
    "lea rdx, [rbp + 8]",
    "call {seen}",
    "movdqu xmm0, xmmword ptr [rsp + 0x20]",
    "movdqu xmm1, xmmword ptr [rsp + 0x30]",
    "movdqu xmm2, xmmword ptr [rsp + 0x40]",
    "movdqu xmm3, xmmword ptr [rsp + 0x50]",
    "movdqu xmm4, xmmword ptr [rsp + 0x60]",
    "movdqu xmm5, xmmword ptr [rsp + 0x70]",
    "mov rsp, rbp",
    "pop rbp",
    "pop rsi",
    "pop r11",
    "pop r10",
    "pop r9",
    "pop r8",
    "pop rdx",
    "pop rcx",
    "pop rax",
    "popfq",
    "ret",
    ".size pengvin_title_write_seen, . - pengvin_title_write_seen",
    seen = sym seen,
);

unsafe extern "C" {
    fn pengvin_title_write_seen();
}

/// The sites [`TitleWrites::sites`] lists.
const SITES: usize = 10;
/// The unmap's and the two decoders' places in [`TitleWrites::sites`].
const CPU_UNMAP: usize = 7;
const DECODE_MULTI: usize = 8;
const DECODE_SINGLE: usize = 9;
/// The first of the three glass builds' places (initial, rebuild, tracked).
const GLASS_INITIAL: usize = 4;

/// Where each kind's range is, and how its stub was entered (the index of its site in
/// [`TitleWrites::sites`]).
static SPANS: [OnceLock<(Span, Resume)>; SITES] = [const { OnceLock::new() }; SITES];

/// The title image's base, for the unmap's return addresses (0 until [`install`]).
static IMAGE: AtomicUsize = AtomicUsize::new(0);

/// By kind: its stub's runs, ranges told, their bytes, those outside window A, and of them those
/// in window B.
static SITE_COUNTS: [[AtomicU64; 5]; SITES] = [const { [const { AtomicU64::new(0) }; 5] }; SITES];

/// The writers, as the `stats: pager_vram` line groups them: the explicit writeback, the three
/// record stores, the three glass builds, the unmap, the two decoders.
pub(super) const WRITERS: [&str; 5] = ["writeback", "records", "glass", "unmap", "decode"];

/// The writer group of each kind ([`WRITERS`]).
const WRITER_OF: [usize; SITES] = [0, 1, 1, 1, 2, 2, 2, 3, 4, 4];

/// By writer: ranges told that landed in physical chunks in card memory with no placement (in
/// part), and those bytes.
static UNPLACED: [[AtomicU64; 2]; WRITERS.len()] = [const { [const { AtomicU64::new(0) }; 2] }; WRITERS.len()];
/// Runs that told nothing, by why: a read-only mapping, Bink's plane setup, a failed decode, a
/// decode that did not move its cursor on.
static PASSED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Where a range told lies: outside window A, and of those in window B (`windows` not set yet:
/// outside A, and in no window B).
fn lies(windows: Option<&Windows>, at: usize, len: usize) -> (bool, bool) {
    match windows {
        Some(w) if w.overlaps_a(at, len) => (false, false),
        Some(w) => (true, w.overlaps_b(at, len)),
        None => (true, false),
    }
}

/// Counts one run of `kind` that came to `outcome`.
fn count(kind: usize, outcome: Outcome) {
    let site = &SITE_COUNTS[kind];
    site[0].fetch_add(1, Relaxed);
    let passed = match outcome {
        Outcome::Told(at, len) => {
            site[1].fetch_add(1, Relaxed);
            site[2].fetch_add(len as u64, Relaxed);
            let (outside_a, in_b) = lies(super::ledger::windows(), at, len);
            site[3].fetch_add(u64::from(outside_a), Relaxed);
            site[4].fetch_add(u64::from(in_b), Relaxed);
            return;
        }
        Outcome::Nothing => return,
        Outcome::ReadOnly => 0,
        Outcome::BinkPlanes => 1,
        Outcome::Failed => 2,
        Outcome::NoAdvance => 3,
    };
    PASSED[passed].fetch_add(1, Relaxed);
}

/// What one site did, as [`SITE_COUNTS`] counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SiteCounts {
    pub runs: u64,
    pub told: u64,
    pub told_bytes: u64,
    pub outside_a: u64,
    pub in_b: u64,
}

/// What the unmap, the decoders and the glass builds did, for the `stats: pager_vram` line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub unmap: SiteCounts,
    pub decode_multi: SiteCounts,
    pub decode_single: SiteCounts,
    pub glass_initial: SiteCounts,
    pub glass_rebuild: SiteCounts,
    pub glass_tracked: SiteCounts,
    /// By writer ([`WRITERS`]): ranges told into chunks in card memory no placement named, bytes.
    pub unplaced: [(u64, u64); WRITERS.len()],
    pub unmap_read_only: u64,
    pub unmap_bink: u64,
    pub decode_failed: u64,
    pub decode_no_advance: u64,
}

pub(super) fn counts() -> Counts {
    Counts {
        unplaced: UNPLACED.each_ref().map(|[n, b]| (n.load(Relaxed), b.load(Relaxed))),
        ..gather(
            &SITE_COUNTS.each_ref().map(|s| s.each_ref().map(|n| n.load(Relaxed))),
            PASSED.each_ref().map(|n| n.load(Relaxed)),
        )
    }
}

/// [`Counts`] of the numbers [`SITE_COUNTS`] and [`PASSED`] hold.
fn gather(sites: &[[u64; 5]; SITES], passed: [u64; 4]) -> Counts {
    let site = |kind: usize| {
        let [runs, told, told_bytes, outside_a, in_b] = sites[kind];
        SiteCounts { runs, told, told_bytes, outside_a, in_b }
    };
    let [unmap_read_only, unmap_bink, decode_failed, decode_no_advance] = passed;
    Counts {
        unmap: site(CPU_UNMAP),
        decode_multi: site(DECODE_MULTI),
        decode_single: site(DECODE_SINGLE),
        glass_initial: site(GLASS_INITIAL),
        glass_rebuild: site(GLASS_INITIAL + 1),
        glass_tracked: site(GLASS_INITIAL + 2),
        unplaced: Default::default(),
        unmap_read_only,
        unmap_bink,
        decode_failed,
        decode_no_advance,
    }
}

/// The qword at `at`, none where nothing readable is mapped (a glass span's pointers).
fn read(at: usize) -> Option<u64> {
    pengvin_linux::title::read::<u64>(at)
}

#[cfg(test)]
thread_local! {
    /// The ranges told on this thread, for the tests.
    static TOLD: std::cell::RefCell<Vec<(usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

extern "win64" fn seen(kind: usize, saved: *const Saved) {
    let Some(&(span, resume)) = SPANS.get(kind).and_then(OnceLock::get) else {
        return;
    };
    // SAFETY: the observer's frame, live across this call.
    let s = unsafe { &*saved };
    // Above the saved registers: the stub's return and the kind, then a call site's return (a
    // tail call's stub has released its own frame by then).
    let above = size_of::<Saved>() + 16 + if resume == Resume::Behind { 8 } else { 0 };
    let regs = SiteRegs {
        rax: s.rax,
        rcx: s.rcx,
        rdx: s.rdx,
        rsi: s.rsi,
        r10: s.r10,
        rsp: saved as usize + above,
        rflags: s.rflags,
        image: IMAGE.load(Relaxed),
    };
    let outcome = span.outcome(&regs, &read);
    count(kind, outcome);
    if let Outcome::Told(at, len) = outcome {
        #[cfg(test)]
        TOLD.with_borrow_mut(|told| told.push((at, len)));
        let unplaced = super::vram::written(at, len);
        if unplaced != 0 {
            let [n, bytes] = &UNPLACED[WRITER_OF[kind]];
            n.fetch_add(1, Relaxed);
            bytes.fetch_add(unplaced, Relaxed);
        }
    }
}

/// `call [rip+2]; jmp +8; <to>`: a call of the absolute address `to`, from anywhere.
fn call_absolute(code: &mut Vec<u8>, to: usize) {
    code.extend([0xFF, 0x15, 0x02, 0x00, 0x00, 0x00]); // call [rip+2]
    code.extend([0xEB, 0x08]); // jmp +8, over the address
    code.extend((to as u64).to_le_bytes());
}

/// The near stub of `site` (placed at address `at`), told as `kind`.
fn stub(site: &WriteSite, kind: u8, at: usize) -> Vec<u8> {
    assert!(kind < 0x80, "push imm8 sign-extends");
    let (before, after) = site.displaced().split_at(site.before);
    let mut code = Vec::with_capacity(site.len + 60);
    let after = if site.resume == Resume::TailCall {
        let Span::DecodeAdvance { cursor } = site.span else {
            panic!("a tail call's stub keeps a decoder's cursor: {:?}", site.span)
        };
        let cursor = u8::try_from(cursor).ok().filter(|&c| c < 0x80).expect("a disp8 cursor");
        code.extend([0x4C, 0x8B, 0x56, cursor]); // mov r10, [rsi+cursor]
        code.extend([0x41, 0x52]); // push r10
        code.extend([0x48, 0x83, 0xEC, 0x28]); // sub rsp, 0x28
        code.extend_from_slice(before);
        call_absolute(&mut code, site.tail_callee(at));
        code.extend([0x48, 0x83, 0xC4, 0x28]); // add rsp, 0x28
        code.extend([0x41, 0x5A]); // pop r10
        &after[..after.len() - 5] // the release, without the tail jump
    } else {
        code.extend_from_slice(before);
        after
    };
    code.extend([0x6A, kind]); // push kind
    call_absolute(&mut code, pengvin_title_write_seen as *const () as usize);
    code.extend([0x48, 0x8D, 0x64, 0x24, 0x08]); // lea rsp, [rsp+8]
    code.extend_from_slice(after);
    if site.resume != Resume::Returns {
        code.push(0xC3); // ret: behind the site, or the tail call's to the function's caller
    }
    code
}

/// Puts the call (or the jump) to `site`'s stub at `at`, told as `kind`.
///
/// # Safety
/// `at` is mapped code holding `site.displaced()`, whole instructions that no branch enters past
/// their start and that name no rip, nor rsp unless they are the function's epilogue to its `ret`
/// ([`Resume::Returns`]) or a tail call's release ([`Resume::TailCall`], whose last `jmp rel32` is
/// the only relative branch); no thread executes them yet.
unsafe fn place(at: usize, site: &WriteSite, kind: usize) -> Result<(), DetourError> {
    let told = *SPANS[kind].get_or_init(|| (site.span, site.resume));
    assert_eq!(told, (site.span, site.resume), "one span per kind");
    let (old, code) = (site.displaced(), stub(site, kind as u8, at));
    // SAFETY: as this function's contract; the stub keeps every register the title reads after.
    unsafe {
        match site.resume {
            Resume::Behind => pengvin_loader::detour::call_stub(at, old, &code),
            Resume::Returns | Resume::TailCall => pengvin_loader::detour::jump_stub(at, old, &code),
        }
    }
}

/// Places each `(name, address, site)`, its kind its index; on an error the sites already placed
/// get their bytes back.
///
/// # Safety
/// As [`place`], for each site at its address.
unsafe fn place_all(sites: &[(&str, usize, WriteSite)]) -> anyhow::Result<()> {
    for (kind, (name, at, site)) in sites.iter().enumerate() {
        // SAFETY: the caller's.
        if let Err(why) = unsafe { place(*at, site, kind) } {
            for (_, done_at, done) in &sites[..kind] {
                // SAFETY: a site placed above, not running; its own bytes.
                if let Err(e) = unsafe { pengvin_loader::detour::restore_bytes(*done_at, done.displaced()) } {
                    tracing::error!(%e, at = format_args!("{done_at:#x}"), "title writes: a site could not be put back");
                }
            }
            anyhow::bail!("title writes: the {name} site at {at:#x} could not be placed: {why}");
        }
    }
    Ok(())
}

/// Places every site of `w` in the image at `base`; on an error the sites already placed get
/// their bytes back.
///
/// # Safety
/// The retail image checked against `w` is mapped at `base` and no title thread runs yet.
pub(crate) unsafe fn install(base: usize, w: &TitleWrites) -> anyhow::Result<()> {
    IMAGE.store(base, Relaxed);
    let sites = w.sites().map(|(name, site)| (name, base + site.site(), site));
    // SAFETY: the checked retail sites (`pengvin_game::hooks` documents each), not running.
    unsafe { place_all(&sites) }?;
    tracing::info!(
        "title writes: the explicit writeback, three record stores, three cracked-glass vertex builds, \
         the CPU map unmap and two software stream decoders tell the card copy"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The retail table's sites: an image of the bytes the table expects, which an empty image's
    /// refusal names.
    fn sites() -> TitleWrites {
        use pengvin_game::hooks::{HookError, for_build};
        let Err(HookError::Mismatch(all)) = for_build(pengvin_game::RETAIL_BLAKE3, &Expected(Vec::new())) else {
            panic!("an empty image refused byte by byte")
        };
        let image = Expected(all.into_iter().map(|m| (m.rva, m.expected)).collect());
        for_build(pengvin_game::RETAIL_BLAKE3, &image).unwrap().title_writes.unwrap()
    }

    struct Expected(Vec<(usize, Vec<u8>)>);
    impl pengvin_game::hooks::Image for Expected {
        fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
            self.0.iter().find(|(at, b)| (*at, b.len()) == (rva, len)).map(|(_, b)| &b[..])
        }
    }

    fn told() -> Vec<(usize, usize)> {
        TOLD.with_borrow_mut(std::mem::take)
    }

    /// `code` in a fresh read-execute page, its `site` (an offset in it) placed as `kind`.
    fn hooked(code: &[u8], site_at: usize, site: &WriteSite, kind: usize) -> usize {
        assert_eq!(&code[site_at..site_at + site.len], site.displaced());
        let page = pengvin_linux::mem::code(code).unwrap().as_ptr() as usize;
        // SAFETY: the page just made, idle; the site's bytes compared above.
        unsafe { place(page + site_at, site, kind) }.unwrap();
        // SAFETY: the page now holds the call (or jump) and its fill.
        let now = unsafe { std::slice::from_raw_parts((page + site_at) as *const u8, site.len) };
        let (opcode, fill) = match site.resume {
            Resume::Behind => (0xE8, 0x90),
            Resume::Returns | Resume::TailCall => (0xE9, 0xCC),
        };
        assert_eq!(now[0], opcode, "a call or jump over the site");
        assert!(now[5..].iter().all(|&b| b == fill));
        told();
        page
    }

    /// A cracked-glass vertex buffer as the title lays it out: a component whose field `field`
    /// holds the wrapper, whose +0x20 holds the `grcBuffer`, whose memory is `vertices`.
    struct Glass {
        component: Box<[u64; 8]>,
        wrapper: Box<[u64; 6]>,
        _buffer: Box<[u64; 9]>,
        vertices: Vec<u8>,
    }

    impl Glass {
        /// `count` elements of stride 4, the packed stride's top bits set (not part of it).
        fn new(count: u32, field: usize) -> Glass {
            let vertices = vec![0u8; count as usize * 4];
            let mut buffer = Box::new([0u64; 9]);
            buffer[1] = 0x5004u64 << 32 | count as u64; // +0x8 the count, +0xc the packed stride
            buffer[2] = 0xBAD0_0000_0000_0000; // +0x10 the resource flags, not the memory
            buffer[3] = vertices.as_ptr() as u64; // +0x18 the memory
            let mut wrapper = Box::new([0u64; 6]);
            wrapper[4] = buffer.as_ptr() as u64; // +0x20 the grcBuffer
            let mut component = Box::new([0u64; 8]);
            component[field / 8] = wrapper.as_ptr() as u64;
            Glass { component, wrapper, _buffer: buffer, vertices }
        }

        fn component(&self) -> usize {
            self.component.as_ptr() as usize
        }

        fn wrapper(&self) -> usize {
            self.wrapper.as_ptr() as usize
        }

        fn vertices(&self) -> (usize, usize) {
            (self.vertices.as_ptr() as usize, self.vertices.len())
        }
    }

    /// The prologue of 0x1409b1cc0 and 0x143361680 (rbx..r15 pushed, `frame` bytes below), then
    /// `rest`, then every other register the epilogue pops zeroed, the second argument in rax as
    /// the value to return, and rcx and rdx zeroed: `fn(component, value) -> value` around `epilogue`.
    fn framed(frame: u32, rest: &[u8], epilogue: &[u8]) -> (Vec<u8>, usize) {
        let mut code = vec![0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];
        code.extend([0x48, 0x81, 0xEC]); // sub rsp, frame
        code.extend(frame.to_le_bytes());
        code.extend_from_slice(rest);
        code.extend([0x48, 0x89, 0xD0]); // mov rax, rdx
        code.extend([0x31, 0xC9, 0x31, 0xD2, 0x31, 0xDB, 0x31, 0xFF, 0x31, 0xED]); // ecx edx ebx edi ebp
        code.extend([0x45, 0x31, 0xE4, 0x45, 0x31, 0xED, 0x45, 0x31, 0xF6, 0x45, 0x31, 0xFF]); // r12-15
        let site_at = code.len();
        code.extend_from_slice(epilogue);
        (code, site_at)
    }

    #[test]
    fn a_stub_runs_the_write_then_tells_then_runs_the_rest() {
        let w = sites();
        let z = stub(&w.entity_z, 2, 0);
        assert_eq!(&z[..5], w.entity_z.displaced(), "the store first");
        assert_eq!(&z[5..15], &[0x6A, 2, 0xFF, 0x15, 2, 0, 0, 0, 0xEB, 8]);
        assert_eq!(
            u64::from_le_bytes(z[15..23].try_into().unwrap()) as usize,
            pengvin_title_write_seen as *const () as usize
        );
        assert_eq!(&z[23..], &[0x48, 0x8D, 0x64, 0x24, 0x08, 0xC3]);
        let t = stub(&w.entity_transform, 1, 0);
        assert_eq!(&t[..2], &[0x6A, 1], "told before the moves replace rcx");
        assert_eq!(&t[23..28], w.entity_transform.displaced());
        assert_eq!(t[28], 0xC3);
        let gi = stub(&w.glass_initial, 4, 0);
        assert_eq!(&gi[..4], &w.glass_initial.displaced()[..4], "the wrapper's load first");
        assert_eq!(&gi[4..6], &[0x6A, 4]);
        assert_eq!(&gi[27..], &[0x49, 0x89, 0x47, 0x20, 0xC3], "then its store to the draw's field");
    }

    #[test]
    fn an_epilogue_stub_tells_then_runs_the_epilogue_to_its_own_ret() {
        let w = sites();
        let r = stub(&w.glass_rebuild, 5, 0);
        assert_eq!(&r[..10], &[0x6A, 5, 0xFF, 0x15, 2, 0, 0, 0, 0xEB, 8]);
        assert_eq!(&r[18..23], &[0x48, 0x8D, 0x64, 0x24, 0x08]);
        assert_eq!(&r[23..], w.glass_rebuild.displaced(), "no ret of ours behind the title's");
    }

    #[test]
    fn a_tail_call_stub_keeps_the_cursor_calls_the_callee_absolutely_then_tells_and_releases() {
        let w = sites();
        let m = &w.decode_multi;
        // At the retail site's address: the callee is the retail decoder's.
        let at = 0x1_4000_0000 + m.site();
        let s = stub(m, 8, at);
        assert_eq!(&s[..10], &[0x4C, 0x8B, 0x56, 0x18, 0x41, 0x52, 0x48, 0x83, 0xEC, 0x28], "cursor kept, frame taken");
        assert_eq!(&s[10..16], &m.displaced()[..6], "the argument moves");
        assert_eq!(&s[16..24], &[0xFF, 0x15, 2, 0, 0, 0, 0xEB, 8]);
        assert_eq!(u64::from_le_bytes(s[24..32].try_into().unwrap()), 0x1_4133_0CD0, "the multi-chunk decoder");
        assert_eq!(&s[32..38], &[0x48, 0x83, 0xC4, 0x28, 0x41, 0x5A], "frame given back");
        assert_eq!(&s[38..40], &[0x6A, 8], "then told");
        assert_eq!(u64::from_le_bytes(s[48..56].try_into().unwrap()) as usize, pengvin_title_write_seen as *const () as usize);
        assert_eq!(&s[56..61], &[0x48, 0x8D, 0x64, 0x24, 0x08]);
        assert_eq!(&s[61..], &[0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3], "the release, then ret; no tail jump");
    }

    /// `site` with its tail jump's displacement made `rel` (to a callee of the test's).
    fn retargeted(site: WriteSite, rel: i32) -> WriteSite {
        let mut code = site.code.to_vec();
        let end = site.at + site.len;
        code[end - 4..end].copy_from_slice(&rel.to_le_bytes());
        WriteSite { code: Box::leak(code.into_boxed_slice()), ..site }
    }

    /// sub_141330a50's frame around a decode site: `fn(stream, value) -> value` with rsi the
    /// stream, rax `value`, rdi clobbered (the site's release pops it back), then the site, then
    /// a decoder of the site's tail call (rel 0): it moves the stream's cursor on by its argument
    /// rcx, stores xmm0 with `movaps` into its shadow space (aligned, or it faults), and returns
    /// the argument (al its success).
    fn decoding(site: WriteSite) -> (Vec<u8>, usize, WriteSite) {
        let site = retargeted(site, 0);
        let mut code = vec![
            0x56, 0x57, // push rsi; push rdi
            0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
            0x48, 0x89, 0xCE, // mov rsi, rcx
            0x48, 0x89, 0xD0, // mov rax, rdx
            0x31, 0xFF, // xor edi, edi
        ];
        let site_at = code.len();
        code.extend_from_slice(site.displaced());
        code.extend([0x48, 0x01, 0x4A, 0x18]); // add [rdx+0x18], rcx
        code.extend([0x0F, 0x29, 0x44, 0x24, 0x08]); // movaps [rsp+8], xmm0
        code.extend([0x48, 0x89, 0xC8, 0xC3]); // mov rax, rcx; ret
        (code, site_at, site)
    }

    /// A stream context whose destination cursor (+0x18) is `cursor`.
    fn stream(cursor: u64) -> Box<[u64; 4]> {
        Box::new([0xA, 0xB, 0xC, cursor])
    }

    fn site_counts(kind: usize) -> [u64; 5] {
        SITE_COUNTS[kind].each_ref().map(|n| n.load(Relaxed))
    }

    fn passed() -> [u64; 4] {
        PASSED.each_ref().map(|n| n.load(Relaxed))
    }

    fn grew<const N: usize>(after: [u64; N], before: [u64; N]) -> [u64; N] {
        std::array::from_fn(|i| after[i] - before[i])
    }

    #[test]
    fn the_multi_decode_tells_what_its_cursor_moved_on_and_returns_the_decoders_value() {
        let (code, site_at, site) = decoding(sites().decode_multi);
        let page = hooked(&code, site_at, &site, DECODE_MULTI);
        // SAFETY: the function above, which restores every register it pushed.
        let f: extern "win64" fn(*mut u64, u64) -> u64 = unsafe { std::mem::transmute(page) };
        let (counts, why) = (site_counts(DECODE_MULTI), passed());
        let mut s = stream(0x7000_0000);
        assert_eq!(f(s.as_mut_ptr(), 0x301), 0x301, "the decoder's rax back to the caller");
        assert_eq!(s[3], 0x7000_0301);
        assert_eq!(told(), [(0x7000_0000, 0x301)]);
        // al zero: a failure, though the cursor moved.
        assert_eq!(f(s.as_mut_ptr(), 0x100), 0x100);
        assert_eq!(s[3], 0x7000_0401);
        assert_eq!(told(), []);
        // Success with the cursor moved back: nothing.
        assert_eq!(f(s.as_mut_ptr(), 0u64.wrapping_sub(0xFF)), 0u64.wrapping_sub(0xFF));
        assert_eq!(s[3], 0x7000_0302);
        assert_eq!(told(), []);
        // Three runs, one told of 0x301 bytes, outside window A (none set in a test); one failed,
        // one without advance.
        assert_eq!(grew(site_counts(DECODE_MULTI), counts), [3, 1, 0x301, 1, 0]);
        assert_eq!(grew(passed(), why)[2..], [1, 1]);
    }

    #[test]
    fn the_single_decode_hands_its_callee_the_32_bit_value_and_tells_its_bytes() {
        let (code, site_at, site) = decoding(sites().decode_single);
        let page = hooked(&code, site_at, &site, DECODE_SINGLE);
        // SAFETY: the function above.
        let f: extern "win64" fn(*mut u64, u64) -> u64 = unsafe { std::mem::transmute(page) };
        let counts = site_counts(DECODE_SINGLE);
        let mut s = stream(0x7100_0000);
        // `mov ecx, eax`: the upper half is not the decoder's.
        assert_eq!(f(s.as_mut_ptr(), 0x5_0000_0201), 0x201);
        assert_eq!(s[3], 0x7100_0201);
        assert_eq!(told(), [(0x7100_0000, 0x201)]);
        assert_eq!(grew(site_counts(DECODE_SINGLE), counts)[..3], [1, 1, 0x201]);
    }

    /// A CPU mapping's record: `base`, 0x1000 bytes, written `begin..end`, `mode`, its device
    /// resource 0xD3D0.
    fn record(base: u64, begin: u64, end: u64, mode: u8) -> Box<[u64; 8]> {
        let mut r = Box::new([0u64; 8]);
        r[0] = base;
        r[2] = 0xD3D0; // +0x10 the device resource
        r[3] = 0xFFFF_FFFF_0000_1000; // +0x18 the size (u32)
        r[4] = begin; // +0x20
        r[5] = end; // +0x28
        r[7] = u64::from(mode) << 32; // +0x3c
        r
    }

    #[test]
    fn the_unmap_tells_a_written_mapping_before_running_its_entry() {
        let u = sites().cpu_unmap;
        // fn(record) -> record + resource: the retail entry's two moves, then
        // `mov rax, r8; add rax, rcx; ret`.
        let mut code = u.displaced().to_vec();
        code.extend([0x4C, 0x89, 0xC0, 0x48, 0x01, 0xC8, 0xC3]);
        let page = hooked(&code, 0, &u, CPU_UNMAP);
        // SAFETY: the function above.
        let f: extern "win64" fn(*const u64) -> usize = unsafe { std::mem::transmute(page) };
        let (counts, why) = (site_counts(CPU_UNMAP), passed());
        let written = record(0x2_0000_0000, 0x40, 0x100, 2);
        assert_eq!(f(written.as_ptr()), written.as_ptr() as usize + 0xD3D0, "the entry's moves replayed");
        assert_eq!(told(), [(0x2_0000_0040, 0xC0)]);
        let whole = record(0x2_0000_0000, 0, 0, 2);
        f(whole.as_ptr());
        assert_eq!(told(), [(0x2_0000_0000, 0x1000)], "no range: the whole mapping");
        let read = record(0x2_0000_0000, 0, 0, 1);
        f(read.as_ptr());
        assert_eq!(told(), [], "a read-only mapping");
        assert_eq!(grew(site_counts(CPU_UNMAP), counts), [3, 2, 0x10C0, 2, 0]);
        assert_eq!(grew(passed(), why)[0], 1);
    }

    #[test]
    fn the_counts_name_the_unmap_the_decoders_and_the_glass_builds_by_their_sites() {
        let w = sites();
        let names = w.sites().map(|(name, _)| name);
        assert_eq!(
            (names[CPU_UNMAP], names[DECODE_MULTI], names[DECODE_SINGLE]),
            ("cpu_unmap", "decode_multi", "decode_single")
        );
        assert_eq!(
            names[GLASS_INITIAL..GLASS_INITIAL + 3],
            ["glass_initial", "glass_rebuild", "glass_tracked"]
        );
        // Each site's writer group, by its name.
        for (kind, name) in names.iter().enumerate() {
            let group = match *name {
                "explicit_writeback" => "writeback",
                "entity_transform" | "entity_z" | "entity_distance" => "records",
                "cpu_unmap" => "unmap",
                n if n.starts_with("glass_") => "glass",
                n if n.starts_with("decode_") => "decode",
                n => panic!("a site with no writer group: {n}"),
            };
            assert_eq!(WRITERS[WRITER_OF[kind]], group, "{name}");
        }
    }

    #[test]
    fn a_range_told_is_counted_outside_window_a_and_of_those_in_window_b() {
        let w = Windows { a: 0x10_0000..0x20_0000, b: 0x7_0010_0000 };
        let cases = [
            ("inside A", Some(&w), 0x10_0000, 0x10, (false, false)),
            ("over A's end", Some(&w), 0x1F_FFF0, 0x20, (false, false)),
            ("over A's start", Some(&w), 0xF_FFF0, 0x20, (false, false)),
            ("just past A", Some(&w), 0x20_0000, 0x10, (true, false)),
            ("inside B", Some(&w), 0x7_0010_0040, 0x10, (true, true)),
            ("just past B", Some(&w), 0x7_0020_0000, 0x10, (true, false)),
            ("no windows yet", None, 0x10_0000, 0x10, (true, false)),
        ];
        for (name, windows, at, len, want) in cases {
            assert_eq!(lies(windows, at, len), want, "{name}");
        }
    }

    #[test]
    fn a_site_that_cannot_be_placed_puts_back_every_site_placed_before_it() {
        let w = sites();
        // The writeback and the transform's sites as the image holds them; at the Z store's place,
        // bytes that are not its own.
        let mut code = vec![0xCC; 0x90];
        code[..w.explicit_writeback.len].copy_from_slice(w.explicit_writeback.displaced());
        code[0x40..0x40 + w.entity_transform.len].copy_from_slice(w.entity_transform.displaced());
        code[0x80..0x80 + w.entity_z.len].fill(0x90);
        let page = pengvin_linux::mem::code(&code).unwrap().as_ptr() as usize;
        let placed = [
            ("explicit_writeback", page, w.explicit_writeback),
            ("entity_transform", page + 0x40, w.entity_transform),
            ("entity_z", page + 0x80, w.entity_z),
        ];
        // SAFETY: the page just made, idle; the first two sites' bytes are theirs.
        assert!(unsafe { place_all(&placed) }.is_err(), "the Z store's bytes differ");
        // SAFETY: the page is mapped readable.
        let now = unsafe { std::slice::from_raw_parts(page as *const u8, code.len()) };
        assert_eq!(now, &code[..], "both sites placed before it have their bytes back");
    }

    #[test]
    fn the_initial_glass_build_tells_its_vertices_before_handing_them_to_the_draw() {
        let gi = sites().glass_initial;
        // fn(component) -> rax: push r15; mov r15, rcx; the retail site and the clear of +0x28;
        // pop r15; ret.
        let mut code = vec![0x41, 0x57, 0x49, 0x89, 0xCF];
        code.extend_from_slice(&gi.code[gi.at..gi.at + 16]);
        code.extend([0x41, 0x5F, 0xC3]);
        let page = hooked(&code, 5, &gi, 4);
        // SAFETY: the function above.
        let f: extern "win64" fn(usize) -> usize = unsafe { std::mem::transmute(page) };
        let mut g = Glass::new(0x180, 0x28);
        assert_eq!(f(g.component()), g.wrapper(), "the replayed load");
        assert_eq!(told(), [g.vertices()]);
        assert_eq!(g.vertices().1, 0x600);
        assert_eq!((g.component[4], g.component[5]), (g.wrapper() as u64, 0), "handed over, +0x28 cleared");
        // No buffer built: nothing told, the null handed over all the same.
        g.component[4] = 0x1234;
        assert_eq!(f(g.component()), 0);
        assert_eq!(told(), []);
        assert_eq!(g.component[4], 0);
    }

    #[test]
    fn the_glass_rebuild_tells_its_vertices_from_the_stacked_component_and_returns() {
        let gr = sites().glass_rebuild;
        // mov [rsp+0x70], rcx, as its prologue does (0x1409b1cd3); rcx zeroed after it.
        let (code, site_at) = framed(0x138, &[0x48, 0x89, 0x4C, 0x24, 0x70], gr.displaced());
        let page = hooked(&code, site_at, &gr, 5);
        // SAFETY: the function above, which restores every register it pushed.
        let f: extern "win64" fn(usize, usize) -> usize = unsafe { std::mem::transmute(page) };
        let g = Glass::new(0x80, 0x20);
        assert_eq!(f(g.component(), 0x5EED), 0x5EED, "rax kept, the epilogue run, back to us");
        assert_eq!(told(), [g.vertices()]);
        assert_eq!(f(0, 7), 7);
        assert_eq!(told(), [], "no component, nothing told");
    }

    #[test]
    fn the_tracked_glass_build_tells_its_vertices_from_rsi_and_nothing_when_it_failed() {
        let gt = sites().glass_tracked;
        // mov rsi, rcx, as the function does (0x1433616ed).
        let (code, site_at) = framed(0x188, &[0x48, 0x89, 0xCE], gt.displaced());
        let page = hooked(&code, site_at, &gt, 6);
        // SAFETY: the function above, which restores every register it pushed.
        let f: extern "win64" fn(usize, usize) -> usize = unsafe { std::mem::transmute(page) };
        let mut g = Glass::new(0x40, 0x20);
        assert_eq!(f(g.component(), 0x5EED), 0x5EED);
        assert_eq!(told(), [g.vertices()]);
        assert_eq!(g.vertices().1, 0x100);
        // A failed build cleared the wrapper (0x143361cc4).
        g.component[4] = 0;
        assert_eq!(f(g.component(), 1), 1);
        assert_eq!(told(), []);
    }

    #[test]
    #[ignore = "hardware: runs the retail writeback's clwb, which Skylake clients and Zen 1 lack"]
    fn the_explicit_writeback_tells_its_range_and_still_writes_it_back() {
        let w = sites().explicit_writeback;
        let page = hooked(w.code, 0, &w, 0);
        // SAFETY: the retail leaf `fn(address, bytes)`, which returns the last byte's address.
        let f: extern "win64" fn(*const u8, usize) -> usize = unsafe { std::mem::transmute(page) };
        let buf = [0u8; 300];
        let at = buf.as_ptr();
        assert_eq!(f(at, 200), at as usize + 199, "the replayed lea's inclusive end");
        assert_eq!(told(), [(at as usize, 200)]);
        assert_eq!(f(at, 0), at as usize - 1);
        assert_eq!(told(), [], "a count of zero tells nothing");
    }

    #[test]
    fn the_transform_tells_the_record_then_hands_on_the_moved_registers() {
        let t = sites().entity_transform;
        // fn(record, entity, index) -> entity + index, around the retail site and epilogue.
        let mut code = vec![
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, // push rsi; push rdi; sub rsp, 0x28
            0x48, 0x89, 0xD6, // mov rsi, rdx
            0x44, 0x89, 0xC7, // mov edi, r8d
        ];
        let site_at = code.len();
        code.extend_from_slice(&t.code[t.at..t.at + 11]); // the site, add rsp, pop rdi, pop rsi
        code.extend([0x48, 0x8D, 0x04, 0x11, 0xC3]); // lea rax, [rcx+rdx]; ret (for the tail jump)
        let page = hooked(&code, site_at, &t, 1);
        // SAFETY: the function above.
        let f: extern "win64" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(page) };
        assert_eq!(f(0x7000_0040, 0x1000, 5), 0x1005);
        assert_eq!(told(), [(0x7000_0040, 0x30)]);
    }

    #[test]
    fn the_z_store_tells_its_four_bytes_once_and_keeps_the_loops_flags() {
        // The retail run's VEX moves: every CPU the title runs on has AVX2.
        assert!(std::arch::is_x86_feature_detected!("avx"), "the title needs AVX2");
        let z = sites().entity_z;
        // fn(record + 0x20, delta): the retail run from its first load to its ret, delta moved
        // from the second argument's xmm1 to the xmm0 the title holds it in.
        let mut code = vec![0xC5, 0xF8, 0x28, 0xC1]; // vmovaps xmm0, xmm1
        code.extend_from_slice(&z.code[9..]);
        let site_at = 4 + z.at - 9;
        let page = hooked(&code, site_at, &z, 2);
        // SAFETY: the function above.
        let f: extern "win64" fn(*mut u8, f32) = unsafe { std::mem::transmute(page) };
        let mut record = [0u8; 0x40];
        record[0x2C..0x30].copy_from_slice(&1.5f32.to_le_bytes());
        // SAFETY: inside `record`.
        let at = unsafe { record.as_mut_ptr().add(0x20) };
        f(at, 1700.0);
        // Once: flags lost across the observer would run the loop again and add twice.
        assert_eq!(f32::from_le_bytes(record[0x2C..0x30].try_into().unwrap()), 1701.5);
        assert_eq!(told(), [(record.as_ptr() as usize + 0x2C, 4)]);
    }

    #[test]
    fn the_distance_store_tells_its_two_bytes_after_writing_them() {
        // The retail run's half-float conversion: every CPU with the AVX2 the title needs has F16C.
        assert!(
            std::arch::is_x86_feature_detected!("avx") && std::arch::is_x86_feature_detected!("f16c"),
            "the title needs AVX2, and F16C with it"
        );
        let d = sites().entity_distance;
        // fn(distance, list, index): the retail run with `mov rax, r8` ahead and a ret in place of
        // its jump to the function's ret.
        let mut code = vec![0x4C, 0x89, 0xC0]; // mov rax, r8
        code.extend_from_slice(&d.code[..d.code.len() - 2]);
        code.push(0xC3);
        let page = hooked(&code, 3 + d.at, &d, 3);
        // SAFETY: the function above.
        let f: extern "win64" fn(u32, *const u8, u32) = unsafe { std::mem::transmute(page) };
        let mut records = [0u8; 4 * 0x40];
        let mut list = [0u8; 0x98];
        list[0x90..].copy_from_slice(&(records.as_mut_ptr() as u64).to_le_bytes());
        f(100, list.as_ptr(), 3);
        let at = records.as_ptr() as usize + 3 * 0x40 + 0x3C;
        // SAFETY: inside `records`, which the title code wrote through a pointer.
        let half = unsafe { std::ptr::read_volatile(at as *const u16) };
        assert_eq!(half, 0x5640, "100.0 as a half float");
        assert_eq!(told(), [(at, 2)]);
    }
}
