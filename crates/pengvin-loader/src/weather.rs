//! The title's weather: its own mistakes in the release from a forced weather back to the
//! schedule fixed where they are, and an instrument that logs the weather's state.
//!
//! The title keeps two clocks for weather. The schedule reads the world clock shifted by
//! `day_offset` (whole days, +0xab46140) and `time_offset` (a fraction of a day, +0xab46144):
//! the live weather (+0x2370f50 through +0x1581280 and +0x15812e0) and the expiry of the hold
//! (+0x23710a0: clock + `day_offset` days + `trunc(time_offset * 86400)` seconds, against
//! `hold_until` at +0xab461c8). The release (+0x2371b40's second stage, after a forced weather
//! lets go) writes `hold_until` from the unshifted clock, so the hold ends `day_offset` days off:
//! held for days with a negative offset, gone at once with a positive one. Its pick of the next
//! weather and the "already this weather" test of the hand-back (+0x2370e40) leave out
//! `time_offset` too. A handed-back weather sets `day_offset` anywhere in (-n, n) for a schedule
//! of n days, so after a mission the weather either stands still for up to n days of the
//! world's clock or turns over too fast: the console's later update names both ("weather
//! progression being stuck or transitioning very rapidly").
//!
//! Two more of the title's mistakes are fixed in place:
//! - the previous day of the schedule (+0x2370f00) is `(day - 1) % n` unsigned, so day 0 reads
//!   `0xffffffff % n` (n - 1 only when n is a power of two);
//! - `CLEAR_WEATHER_TYPE_PERSIST` (+0x3eb8510) does nothing while no weather is forced, yet a
//!   script's timed change (+0x3e95141 starts it with "persist after") then forces its weather
//!   when the change ends, and nothing lets go of it.
//!
//! Every change keeps the title's own picks where it was right: the fixed paths are the
//! release, the day-0 wrap and a clear during a timed change. None runs per frame except the
//! previous-day read, which keeps its instruction count.
//!
//! The leads, the functions' addresses and most globals' are from sov87/larp-weather-fix
//! (`rust/weather.rs`, `rust/hooks_snippet.rs`, 4a675df, GPL-3.0-or-later); each was read again
//! in the title's code before use, and the fixes here are our own. Its other fixes are left out:
//! the overtime's persist flag (+0x3e95141 passes 1 from every script path: the title's choice),
//! `_RESET_WEATHER_OVERRIDES` (empty in the title), the season moved to the story's stage, and the
//! watchdog that lets go of locks on timers, none of which the title does.

use crate::frame_rate::Patched;
use crate::resolution::{Site, matches, write};

/// The world clock, a date-time of 32 bytes: the date's three fields at +4, +8 and +0xc (as
/// +0x3013680 hands them to +0x51acd40), the hour, minute and second at +0x10, +0x14, +0x18.
const CLOCK: usize = 0xab5_cdc0;
const DAY_OFFSET: usize = 0xab4_6140;
const TIME_OFFSET: usize = 0xab4_6144;
/// The title's own constants, as the hold's expiry reads them.
const SECONDS_PER_DAY: usize = 0x615_aec4;
const HOURS_PER_DAY: usize = 0x615_aec0;

/// The title's date-time functions the fix calls, as the release and the hold's expiry do.
const ADD_SECONDS: usize = 0x51a_cfb0;
const ADD_DAYS: usize = 0x51a_d0a0;
const DATE_INIT: usize = 0x51a_cd00;
const TIME_INIT: usize = 0x4eb_b6e0;
const SET_DATE: usize = 0x51a_cd40;
const SET_TIME: usize = 0x189_5250;
/// Evaluates the schedule `hours` from the clock: (xmm0 hours, rdx scratch, r8 out).
const EVAL_AT_HOURS: usize = 0x158_1280;

/// +0x2370f00's `dec eax; xor edx, edx; div ecx` and the rest of it, then two bytes of the
/// padding after it (a leaf: no unwind entry covers it).
const PREV_DAY: Site = Site {
    at: 0x237_0f28,
    what: "the schedule's previous day",
    bytes: &[
        0xff, 0xc8, // dec eax
        0x31, 0xd2, // xor edx, edx
        0xf7, 0xf1, // div ecx
        0x41, 0x8b, 0x04, 0x91, // mov eax, [r9+rdx*4]
        0x48, 0x8d, 0x04, 0x80, // lea rax, [rax+rax*4]
        0x48, 0xc1, 0xe0, 0x04, // shl rax, 4
        0x48, 0x03, 0x05, 0xe7, 0x55, 0x7d, 0x08, // add rax, [+0xab46528]
        0xc3, 0xcc, 0xcc, // ret; int3 padding
    ],
};
/// `(day + n - 1) % n`: day is below n, so the sum does not wrap.
const PREV_DAY_FIXED: &[u8] = &[
    0x8d, 0x44, 0x08, 0xff, // lea eax, [rax+rcx-1]
    0x31, 0xd2, // xor edx, edx
    0xf7, 0xf1, // div ecx
    0x41, 0x8b, 0x04, 0x91, // mov eax, [r9+rdx*4]
    0x48, 0x8d, 0x04, 0x80, // lea rax, [rax+rax*4]
    0x48, 0xc1, 0xe0, 0x04, // shl rax, 4
    0x48, 0x03, 0x05, 0xe5, 0x55, 0x7d, 0x08, // add rax, [+0xab46528]
    0xc3, // ret
];

/// `CLEAR_WEATHER_TYPE_PERSIST` after its read of the forced weather, then seven bytes of the
/// padding after it (a leaf: no unwind entry covers it).
const CLEAR: Site = Site {
    at: 0x3eb_8516,
    what: "CLEAR_WEATHER_TYPE_PERSIST",
    bytes: &[
        0x85, 0xc9, // test ecx, ecx
        0x78, 0x07, // js ret
        0xb2, 0x01, // mov dl, 1
        0xe9, 0xef, 0x86, 0x4b, 0xfe, // jmp +0x2370c10 (hand back, falling back to a pick)
        0xc3, // ret
        0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
    ],
};
/// With no weather forced: the timed change under way, if any, ends handed back to the
/// schedule (as a change without "persist after" does) rather than forced.
const CLEAR_FIXED: &[u8] = &[
    0x85, 0xc9, // test ecx, ecx
    0x79, 0x08, // jns hand back
    0xc6, 0x05, 0xa4, 0xdc, 0xc8, 0x06, 0x00, // mov byte [+0xab461c5], 0
    0xc3, // ret
    0xb2, 0x01, // mov dl, 1
    0xe9, 0xe7, 0x86, 0x4b, 0xfe, // jmp +0x2370c10
];

/// +0x2370e40's call of the schedule `hours` ahead, which leaves out `time_offset`.
const NOW_CHECK: Site = Site {
    at: 0x237_0e5a,
    what: "the hand-back's look at the schedule",
    // call +0x1581280; nop; add rsp, 38h; ret
    bytes: &[
        0xe8, 0x21, 0x04, 0x21, 0xff, 0x90, 0x48, 0x83, 0xc4, 0x38, 0xc3,
    ],
};
/// The release's two `add_seconds` of the time ahead it probes the schedule at.
const PROBES: [Site; 2] = [
    Site {
        at: 0x237_1c83,
        what: "the release's probe of the schedule",
        bytes: &[0xc5, 0xf8, 0x77, 0xe8, 0x25, 0xb3, 0xe3, 0x02], // vzeroupper; call +0x51acfb0
    },
    Site {
        at: 0x237_1ce8,
        what: "the release's second probe of the schedule",
        bytes: &[0xc5, 0xf8, 0x77, 0xe8, 0xc0, 0xb2, 0xe3, 0x02], // vzeroupper; call +0x51acfb0
    },
];
/// The release's hold: the date of the clock with the segment's end time (+0x30136a0), a day
/// on if that is behind the clock (+0x51acf50), in epoch seconds.
const HOLD: Site = Site {
    at: 0x237_1de8,
    what: "the release's hold",
    bytes: &[
        0x48, 0x8d, 0x5c, 0x24, 0x70, // lea rbx, [rsp+70h]
        0x48, 0x89, 0xfa, // mov rdx, rdi
        0x48, 0x89, 0xd9, // mov rcx, rbx
        0xe8, 0xa8, 0x18, 0xca, 0x00, // call +0x30136a0
        0x48, 0x8d, 0x0d, 0xc1, 0xaf, 0x7e, 0x08, // lea rcx, [+0xab5cdc0] (the clock)
    ],
};
/// Where in [`HOLD`] the call and the clock's `lea` are.
const HOLD_CALL: usize = 11;
const HOLD_LEA: usize = 16;

fn mov_rax(value: usize) -> [u8; 10] {
    let mut out = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0];
    out[2..].copy_from_slice(&(value as u64).to_le_bytes());
    out
}

/// Stands in for `add_seconds(date, seconds)`: adds `trunc(time_offset * 86400)` to the
/// seconds, as the hold's expiry shifts the clock, and goes on to the title's function. Only
/// rax, eax and xmm0 change, none of them an argument; no stack.
fn probe_stub(base: usize) -> Vec<u8> {
    let mut code = mov_rax(base + TIME_OFFSET).to_vec();
    code.extend([0xc5, 0xfa, 0x10, 0x00]); // vmovss xmm0, [rax]
    code.extend(mov_rax(base + SECONDS_PER_DAY));
    code.extend([0xc5, 0xfa, 0x59, 0x00]); // vmulss xmm0, xmm0, [rax]
    code.extend([0xc5, 0xfa, 0x2c, 0xc0]); // vcvttss2si eax, xmm0
    code.extend([0x01, 0xc2]); // add edx, eax
    code.extend(mov_rax(base + ADD_SECONDS));
    code.extend([0xff, 0xe0]); // jmp rax
    code
}

/// Stands in for the schedule `hours` ahead: adds `time_offset * 24` to the hours, as the live
/// weather (+0x2370fd8) reads it, and goes on to the title's function. At 0 hours the value is
/// the live weather's to the bit. Only rax and xmm1 change, neither an argument; no stack.
fn look_stub(base: usize) -> Vec<u8> {
    let mut code = mov_rax(base + TIME_OFFSET).to_vec();
    code.extend([0xc5, 0xfa, 0x10, 0x08]); // vmovss xmm1, [rax]
    code.extend(mov_rax(base + HOURS_PER_DAY));
    code.extend([0xc5, 0xf2, 0x59, 0x08]); // vmulss xmm1, xmm1, [rax]
    code.extend([0xc5, 0xfa, 0x58, 0xc1]); // vaddss xmm0, xmm0, xmm1
    code.extend(mov_rax(base + EVAL_AT_HOURS));
    code.extend([0xff, 0xe0]); // jmp rax
    code
}

/// The prologue of [`hold_stub`] and its unwind codes: push rsi, rdi, rbx; sub rsp, 20h.
const HOLD_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];
const HOLD_UNWIND: [u8; 12] = [
    0x01, 0x07, 0x04, 0x00, // version 1, prologue 7 bytes, 4 codes, no frame register
    0x07, 0x32, // at 7: alloc 0x20
    0x03, 0x30, // at 3: push rbx
    0x02, 0x70, // at 2: push rdi
    0x01, 0x60, // at 1: push rsi
];

/// Stands in for +0x30136a0 `(rcx date-time out, rdx time)`: the same steps, with the date of
/// the clock shifted as the hold's expiry shifts it (into `shifted`, which the compare after
/// the call then reads in place of the clock). Returns rcx, as the title's does.
fn hold_stub(base: usize, shifted: usize) -> Vec<u8> {
    let call = |code: &mut Vec<u8>, to: usize| {
        code.extend(mov_rax(base + to));
        code.extend([0xff, 0xd0]); // call rax
    };
    let mut code = HOLD_PROLOGUE.to_vec();
    code.extend([0x48, 0x89, 0xcf]); // mov rdi, rcx
    code.extend([0x48, 0x89, 0xd6]); // mov rsi, rdx
    code.extend([0x48, 0xbb]); // mov rbx, shifted
    code.extend((shifted as u64).to_le_bytes());
    code.extend(mov_rax(base + CLOCK));
    code.extend([0xc5, 0xfc, 0x10, 0x00]); // vmovups ymm0, [rax]
    code.extend([0xc5, 0xfc, 0x11, 0x03]); // vmovups [rbx], ymm0
    code.extend([0xc5, 0xf8, 0x77]); // vzeroupper
    code.extend([0x48, 0x89, 0xd9]); // mov rcx, rbx
    code.extend(mov_rax(base + DAY_OFFSET));
    code.extend([0x8b, 0x10]); // mov edx, [rax]
    call(&mut code, ADD_DAYS);
    code.extend(mov_rax(base + TIME_OFFSET));
    code.extend([0xc5, 0xfa, 0x10, 0x00]); // vmovss xmm0, [rax]
    code.extend(mov_rax(base + SECONDS_PER_DAY));
    code.extend([0xc5, 0xfa, 0x59, 0x00]); // vmulss xmm0, xmm0, [rax]
    code.extend([0xc5, 0xfa, 0x2c, 0xd0]); // vcvttss2si edx, xmm0
    code.extend([0x48, 0x89, 0xd9]); // mov rcx, rbx
    call(&mut code, ADD_SECONDS);
    code.extend([0x48, 0x89, 0xf9]); // mov rcx, rdi
    call(&mut code, DATE_INIT);
    code.extend([0x48, 0x8d, 0x4f, 0x10]); // lea rcx, [rdi+10h]
    call(&mut code, TIME_INIT);
    code.extend([0x48, 0x89, 0xf9]); // mov rcx, rdi
    code.extend([0x8b, 0x53, 0x04]); // mov edx, [rbx+4]
    code.extend([0x44, 0x8b, 0x43, 0x08]); // mov r8d, [rbx+8]
    code.extend([0x44, 0x8b, 0x4b, 0x0c]); // mov r9d, [rbx+0ch]
    call(&mut code, SET_DATE);
    code.extend([0x48, 0x8d, 0x4f, 0x10]); // lea rcx, [rdi+10h]
    code.extend([0x48, 0x89, 0xf2]); // mov rdx, rsi
    call(&mut code, SET_TIME);
    code.extend([0x48, 0x89, 0xf8]); // mov rax, rdi
    code.extend([0x48, 0x83, 0xc4, 0x20]); // add rsp, 20h
    code.extend([0x5b, 0x5f, 0x5e, 0xc3]); // pop rbx; pop rdi; pop rsi; ret
    code
}

/// [`hold_stub`]'s code, its unwind info and the one entry naming both, relative to the
/// start: the bytes, and where the entry is.
fn with_unwind(code: Vec<u8>) -> (Vec<u8>, usize) {
    let info = code.len().next_multiple_of(4);
    let entry = info + HOLD_UNWIND.len();
    let mut out = code.clone();
    out.resize(info, 0xcc);
    out.extend(HOLD_UNWIND);
    for field in [0, code.len() as u32, info as u32] {
        out.extend(field.to_le_bytes());
    }
    (out, entry)
}

/// `call rel32` at `at` to `to`, if it reaches.
fn call(at: usize, to: usize) -> Option<[u8; 5]> {
    let mut out = crate::near::jump(at, to)?;
    out[0] = 0xe8;
    Some(out)
}

/// A RIP-relative field ending at `next` that names `to`, if it reaches.
fn rel32(next: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - next as i64).ok()?.to_le_bytes())
}

fn said(text: &str) {
    tracing::warn!("{text}");
    println!("{text}");
}

fn said_done(site: &Site, done: Patched) {
    said(&format!(
        "weather: {} at +{:#x}: {done:?}",
        site.what, site.at
    ));
}

/// Fixes the title's weather: every place or, where the title's bytes differ in one, none.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its code yet.
pub unsafe fn apply(base: usize, size: usize) {
    let sites = [&PREV_DAY, &CLEAR, &NOW_CHECK, &PROBES[0], &PROBES[1], &HOLD];
    // SAFETY: the caller's promise.
    let differs = |s: &&&Site| unsafe { matches(base, size, s) } != Patched::Done;
    if let Some(site) = sites.iter().find(differs) {
        said(&format!(
            "weather: NOT fixed, the title's bytes at +{:#x} ({}) are not the ones expected (another build?)",
            site.at, site.what
        ));
        return;
    }
    // SAFETY: the caller's promise; the bytes were compared above.
    match unsafe { redirect(base, size) } {
        Ok(()) => {}
        Err(why) => {
            said(&format!("weather: NOT fixed, {why}"));
            return;
        }
    }
    for (site, code) in [(&PREV_DAY, PREV_DAY_FIXED), (&CLEAR, CLEAR_FIXED)] {
        // SAFETY: the caller's promise; the bytes were compared above.
        said_done(site, unsafe { write(base, size, site, code) });
    }
}

/// Places the stubs and points the title's calls at them.
///
/// # Safety
/// As [`apply`]'s, with every site's bytes compared.
unsafe fn redirect(base: usize, size: usize) -> Result<(), &'static str> {
    let near = |at: usize, bytes: &[u8]| {
        crate::near::place_near("weather", at, bytes).ok_or("no memory near the title")
    };
    let reach = |at: usize, to: usize| call(at, to).ok_or("out of reach");
    let hold_at = base + HOLD.at;
    let shifted = shifted_scratch(hold_at + HOLD_LEA).ok_or("no memory near the title")?;
    let (hold, entry) = with_unwind(hold_stub(base, shifted));
    let hold_code = near(hold_at + HOLD_CALL, &hold)?;
    let probe = near(base + PROBES[0].at, &probe_stub(base))?;
    let look = near(base + NOW_CHECK.at, &look_stub(base))?;

    let mut held = HOLD.bytes.to_vec();
    held[HOLD_CALL..HOLD_CALL + 5].copy_from_slice(&reach(hold_at + HOLD_CALL, hold_code)?);
    let clock = rel32(hold_at + HOLD_LEA + 7, shifted).ok_or("out of reach")?;
    held[HOLD_LEA + 3..HOLD_LEA + 7].copy_from_slice(&clock);
    let mut writes = vec![(&HOLD, held)];
    for site in &PROBES {
        let mut code = site.bytes.to_vec();
        code[3..8].copy_from_slice(&reach(base + site.at + 3, probe)?);
        writes.push((site, code));
    }
    writes.push((&NOW_CHECK, reach(base + NOW_CHECK.at, look)?.to_vec()));

    // SAFETY: the entry and its unwind info sit in the stub memory, which is never freed.
    if !unsafe { add_unwind(hold_code, entry) } {
        return Err("its stub's unwind entry was refused");
    }
    for (site, code) in writes {
        // SAFETY: the caller's promise.
        said_done(site, unsafe { write(base, size, site, &code) });
    }
    Ok(())
}

/// The bytes [`hold_stub`] writes the shifted clock into, and the compare after its call reads
/// through the `lea` at `lea_at` (7 bytes, RIP-relative): data, read and written, within its
/// reach. Not code memory, which is sealed read-execute.
fn shifted_scratch(lea_at: usize) -> Option<usize> {
    pengvin_linux::mem::near(lea_at..lea_at + 7, 32)
        .ok()
        .map(|at| at.as_ptr() as usize)
}

/// Records the one `RUNTIME_FUNCTION` at `code + entry` (relative to `code`), so a walk through
/// [`hold_stub`]'s calls reaches the title's frames under it.
///
/// # Safety
/// The entry and the unwind info it names stay where they are.
unsafe fn add_unwind(code: usize, entry: usize) -> bool {
    // SAFETY: the caller's promise.
    unsafe {
        crate::seh::table::add_functions(
            (code + entry) as *const crate::seh::RuntimeFunction,
            1,
            code,
            "the title's weather fix",
            crate::seh::table::Owner::Title,
        )
    }
    .is_some()
}
