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
//! A forced weather's change over time (+0x2371b40) counts its time down on every pass, though
//! only the frame's last may end it: the camera's extra pass on a frame that cuts takes a second
//! frame's time off. That pass now counts no time.
//!
//! Three more of the title's mistakes are fixed in place:
//! - the previous day of the schedule (+0x2370f00) is `(day - 1) % n` unsigned, so day 0 reads
//!   `0xffffffff % n` (n - 1 only when n is a power of two);
//! - `CLEAR_WEATHER_TYPE_PERSIST` (+0x3eb8510) does nothing while no weather is forced, yet a
//!   script's timed change (+0x3e95141 starts it with "persist after") then forces its weather
//!   when the change ends, and nothing lets go of it;
//! - the blend of one value (+0x5384ee0) has a limit of 0.1 a second on how fast the value may
//!   move, asked for by the update of four (+0x1f6cfc0 on: +0xab46200, +0xab46208,
//!   +0xab4626c, +0xab46354), but it stores the new value before it reads the old one and
//!   measures the move as `new - new`, so the values jump to each new weather's at once. The
//!   update of +0xab4626c scales its value after the blend and stores it back in place, so it
//!   keeps the value whole (no limit asked for), as it has always had it.
//!
//! Every change keeps the title's own picks where it was right: the fixed paths are the
//! release, the day-0 wrap, a clear during a timed change and the blend's limit. Two run per
//! frame: the previous-day read, which keeps its instruction count, and the blend, which gains
//! one load (and the limit's branch it always skipped).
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

/// The forced weather's update (+0x2371b40, `cl` set when the frame's last pass may end the
/// change) after its loads of the frame's time (xmm0) and of 1.0 (xmm6): the broadcast of 1.0
/// and the zero its weight's blend reads, before `remaining_ms -= frame time * 1000`. The update
/// runs once a frame with `cl` set (+0x5dcc20) and again with it clear from the camera on a
/// frame that cuts (+0x1bcd955, [+0xa02cfe4] & 4); `cl` only holds back the end, so the
/// countdown loses a second frame's time on every cut.
const OVERRIDE_TICK: Site = Site {
    at: 0x237_1b90,
    what: "the forced weather's countdown",
    bytes: &[
        0xc4, 0xe2, 0x79, 0x18, 0x1d, 0x3f, 0x53, 0xc5, 0x03, // vbroadcastss xmm3, [1.0]
        0xc5, 0xe8, 0x57, 0xd2, // vxorps xmm2, xmm2, xmm2
    ],
};
/// [`OVERRIDE_TICK`]'s two instructions, with 1.0 broadcast from xmm6 (the same constant,
/// loaded just before), and a frame's time of 0 on the pass that may not end the change: its
/// weight is still worked out, from a countdown left as it was. Only xmm0, xmm2 and xmm3 change,
/// as before; the flags the code after it never reads.
const OVERRIDE_TICK_STUB: &[u8] = &[
    0xc4, 0xe2, 0x79, 0x18, 0xde, // vbroadcastss xmm3, xmm6
    0xc5, 0xe8, 0x57, 0xd2, // vxorps xmm2, xmm2, xmm2
    0x84, 0xc0, // test al, al (the update's cl)
    0x75, 0x04, // jne back
    0xc5, 0xf8, 0x57, 0xc0, // vxorps xmm0, xmm0, xmm0 (no time passes)
];

/// [`OVERRIDE_TICK_STUB`] and a jump back to the update after [`OVERRIDE_TICK`].
fn override_tick_stub(base: usize) -> Vec<u8> {
    let mut code = OVERRIDE_TICK_STUB.to_vec();
    code.extend([0xff, 0x25, 0, 0, 0, 0]); // jmp [rip]
    code.extend(((base + OVERRIDE_TICK.at + OVERRIDE_TICK.bytes.len()) as u64).to_le_bytes());
    code
}

/// The weather's blend of one value (+0x5384ee0, a leaf: `rcx` out, `xmm1`/`xmm2` the previous
/// and next weather's, `xmm3` the forced one's, a flag on the stack asking for a rate limit) from
/// its store of the new value to the end of its padding. It stores the new value before it
/// reads the old one, so the limit's difference is `new - new` (`vsubss xmm2, xmm0, xmm0`): 0,
/// below any step, and the value jumps to the new one every frame.
const BLEND: Site = Site {
    at: 0x538_4f07,
    what: "the blend's rate limit",
    bytes: &[
        0xc5, 0xfa, 0x11, 0x01, // vmovss [rcx], xmm0
        0x84, 0xc0, // test al, al
        0x74, 0x09, // je ret
        0x83, 0x3d, 0x9a, 0x12, 0x7c, 0x05, 0xff, // cmp dword [+0xab461b0], -1 (forced?)
        0x74, 0x01, // je limit
        0xc3, // ret
        0xc5, 0xfa, 0x10, 0x0d, 0x2b, 0xa0, 0x83, 0x05, // limit: vmovss xmm1, [+0xabbef4c]
        0xc4, 0xe2, 0x79, 0x18, 0x1d, 0xe6, 0x1f, 0xc4, 0x00, // vbroadcastss xmm3, [sign bit]
        0xc5, 0xfa, 0x5c, 0xd0, // vsubss xmm2, xmm0, xmm0
        0xc5, 0xf2, 0x59, 0x0d, 0xea, 0x20, 0xc4, 0x00, // vmulss xmm1, xmm1, [0.1]
        0xc5, 0xe8, 0x57, 0xe3, // vxorps xmm4, xmm2, xmm3
        0xc5, 0xda, 0x5f, 0xe2, // vmaxss xmm4, xmm4, xmm2 (|difference|)
        0xc5, 0xf8, 0x2e, 0xcc, // vucomiss xmm1, xmm4
        0x77, 0xd4, // ja ret (within a step)
        0xc5, 0xd8, 0x57, 0xe4, // vxorps xmm4, xmm4, xmm4
        0xc5, 0xf0, 0x57, 0xdb, // vxorps xmm3, xmm1, xmm3 (-step)
        0xc5, 0xda, 0xc2, 0xd2, 0x01, // vcmpltss xmm2, xmm4, xmm2 (difference > 0)
        0xc4, 0xe3, 0x61, 0x4a, 0xc9, 0x20, // vblendvps xmm1, xmm3, xmm1, xmm2 (+-step)
        0xc5, 0xfa, 0x58, 0xc1, // vaddss xmm0, xmm0, xmm1
        0xc5, 0xfa, 0x11, 0x01, // vmovss [rcx], xmm0
        0xeb, 0xb7, // jmp ret
        0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
    ],
};
/// The old value kept in `xmm5` (volatile, unused by the blend) in place of the early store,
/// the difference and the step taken from it, and the new value stored on each way out that
/// takes it whole: a tail in the padding the jumps that returned now reach. The limit's own
/// instructions, and their RIP-relative fields, stay where they were.
const BLEND_FIXED: &[u8] = &[
    0xc5, 0xfa, 0x10, 0x29, // vmovss xmm5, [rcx] (the old value)
    0x84, 0xc0, // test al, al
    0x74, 0x52, // je store
    0x83, 0x3d, 0x9a, 0x12, 0x7c, 0x05, 0xff, // cmp dword [+0xab461b0], -1
    0x75, 0x49, // jne store
    0x90, // nop
    0xc5, 0xfa, 0x10, 0x0d, 0x2b, 0xa0, 0x83, 0x05, // vmovss xmm1, [+0xabbef4c]
    0xc4, 0xe2, 0x79, 0x18, 0x1d, 0xe6, 0x1f, 0xc4, 0x00, // vbroadcastss xmm3, [sign bit]
    0xc5, 0xfa, 0x5c, 0xd5, // vsubss xmm2, xmm0, xmm5 (new - old)
    0xc5, 0xf2, 0x59, 0x0d, 0xea, 0x20, 0xc4, 0x00, // vmulss xmm1, xmm1, [0.1]
    0xc5, 0xe8, 0x57, 0xe3, // vxorps xmm4, xmm2, xmm3
    0xc5, 0xda, 0x5f, 0xe2, // vmaxss xmm4, xmm4, xmm2
    0xc5, 0xf8, 0x2e, 0xcc, // vucomiss xmm1, xmm4
    0x77, 0x1d, // ja store (within a step)
    0xc5, 0xd8, 0x57, 0xe4, // vxorps xmm4, xmm4, xmm4
    0xc5, 0xf0, 0x57, 0xdb, // vxorps xmm3, xmm1, xmm3
    0xc5, 0xda, 0xc2, 0xd2, 0x01, // vcmpltss xmm2, xmm4, xmm2
    0xc4, 0xe3, 0x61, 0x4a, 0xc9, 0x20, // vblendvps xmm1, xmm3, xmm1, xmm2
    0xc5, 0xd2, 0x58, 0xc1, // vaddss xmm0, xmm5, xmm1 (old +- step)
    0xc5, 0xfa, 0x11, 0x01, // vmovss [rcx], xmm0
    0xc3, 0xcc, // ret; int3
    0xc5, 0xfa, 0x11, 0x01, // store: vmovss [rcx], xmm0
    0xc3, // ret
    0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc,
];

/// The update of +0xab4626c asking the blend for its limit. After the blend it multiplies the
/// value by a factor (+0x4e8f130's, at +0x1f6d20e) and stores the product in the same place
/// (+0x1f6d228), so with the limit working the next frame would step from the scaled value as
/// if it were the blend's own and the factor would compound frame on frame. The title's limit
/// never acted, so this caller has always had the new value whole.
const SCALED_BLEND: Site = Site {
    at: 0x1f6_d11e,
    what: "the scaled value's blend",
    bytes: &[0xc6, 0x44, 0x24, 0x20, 0x01], // mov byte [rsp+20h], 1 (limit)
};
/// No limit asked for: the new value whole, as the title's blend has always given it.
const SCALED_BLEND_FIXED: &[u8] = &[0xc6, 0x44, 0x24, 0x20, 0x00];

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
    let sites = [
        &PREV_DAY,
        &CLEAR,
        &NOW_CHECK,
        &PROBES[0],
        &PROBES[1],
        &HOLD,
        &BLEND,
        &SCALED_BLEND,
        &OVERRIDE_TICK,
    ];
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
    let patch = |site: &Site, code: &[u8]| {
        // SAFETY: the caller's promise; the bytes were compared above.
        let done = unsafe { write(base, size, site, code) };
        said_done(site, done);
        done
    };
    patch(&PREV_DAY, PREV_DAY_FIXED);
    patch(&CLEAR, CLEAR_FIXED);
    if patch(&SCALED_BLEND, SCALED_BLEND_FIXED) == Patched::Done {
        patch(&BLEND, BLEND_FIXED);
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
    let tick_at = base + OVERRIDE_TICK.at;
    let tick = near(tick_at, &override_tick_stub(base))?;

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
    let mut ticked = crate::near::jump(tick_at, tick)
        .ok_or("out of reach")?
        .to_vec();
    ticked.extend([0x0f, 0x1f, 0x84, 0, 0, 0, 0, 0]); // nop (never run: the stub jumps back past it)
    if ticked.len() != OVERRIDE_TICK.bytes.len() {
        return Err("the countdown's jump does not fill its site");
    }
    writes.push((&OVERRIDE_TICK, ticked));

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

#[cfg(test)]
mod tests {
    use super::*;

    /// The blend from its start (+0x5384ee0) to [`BLEND`]'s first byte.
    const BLEND_HEAD: &[u8] = &[
        0xc5, 0xea, 0x5c, 0xc1, 0xc4, 0xe2, 0x71, 0x99, 0x05, 0xab, 0x12, 0x7c, 0x05, 0x83, 0x3d,
        0xbc, 0x12, 0x7c, 0x05, 0xff, 0x8a, 0x44, 0x24, 0x28, 0x74, 0x0d, 0xc5, 0xe2, 0x5c, 0xc8,
        0xc4, 0xe2, 0x71, 0xb9, 0x05, 0xb5, 0x12, 0x7c, 0x05,
    ];
    const BLEND_START: usize = 0x538_4ee0;
    /// Each RIP-relative field of the blend: where its 4 bytes are and where its instruction
    /// ends, from the start.
    const FIELDS: [(usize, usize); 7] = [
        (0x09, 0x0d),
        (0x0f, 0x14),
        (0x23, 0x27),
        (0x31, 0x36),
        (0x3d, 0x41),
        (0x46, 0x4a),
        (0x52, 0x56),
    ];
    /// What the fields name in the title, in the order of the data the test lays out for them.
    const NAMED: [usize; 6] = [
        0xab4_6198, // the blend's fraction
        0xab4_61b0, // the forced weather (-1: none)
        0xab4_61bc, // the forced weather's weight
        0xabb_ef4c, // the frame's time
        0x5fc_6f10, // the sign bit
        0x5fc_7020, // 0.1
    ];

    /// The blend's arguments: the value, the previous, next and forced weather's, the limit.
    type BlendFn = extern "win64" fn(*mut f32, f32, f32, f32, u8);

    struct Blend {
        call: BlendFn,
        data: *mut u32,
    }

    /// The blend with `tail` after its head, its fields pointed at data of our own, set as
    /// the title would be: no weather forced, the next weather's whole, a frame of 1 second.
    fn blend(tail: &[u8]) -> Blend {
        let page = pengvin_linux::sys::page_size();
        let mut code = BLEND_HEAD.to_vec();
        code.extend(tail);
        for (field, end) in FIELDS {
            let disp = i32::from_le_bytes(code[field..field + 4].try_into().unwrap());
            let named = (BLEND_START + end).wrapping_add_signed(disp as isize);
            let slot = NAMED
                .iter()
                .position(|&n| n == named)
                .expect("a field names a known global");
            let to = page + slot * 4;
            code[field..field + 4]
                .copy_from_slice(&((to as i64 - end as i64) as i32).to_le_bytes());
        }
        let (place, data) = pengvin_linux::mem::code_with_data(&code, page).unwrap();
        let data = data.as_ptr() as *mut u32;
        let values = [
            1.0f32.to_bits(),
            u32::MAX,
            0,
            1.0f32.to_bits(),
            0x8000_0000,
            0.1f32.to_bits(),
        ];
        // SAFETY: the data page is ours, writable and large enough.
        unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), data, values.len()) };
        Blend {
            // SAFETY: the code is the blend's, whose arguments this type names.
            call: unsafe { std::mem::transmute::<*mut u8, BlendFn>(place.as_ptr()) },
            data,
        }
    }

    impl Blend {
        /// The value `old` blended from 0 (previous weather) toward `next`, `limit` asked for.
        fn from(&self, old: f32, next: f32, limit: bool) -> f32 {
            let mut out = old;
            (self.call)(&mut out, 0.0, next, 0.0, limit as u8);
            out
        }

        fn frame_time(&self, seconds: f32) {
            // SAFETY: the data page is ours.
            unsafe { self.data.add(3).write(seconds.to_bits()) };
        }

        fn force(&self, weather: u32, weight: f32) {
            // SAFETY: the data page is ours.
            unsafe {
                self.data.add(1).write(weather);
                self.data.add(2).write(weight.to_bits());
            }
        }
    }

    #[test]
    fn the_title_s_blend_jumps_to_the_new_value_and_the_fixed_one_moves_a_step_a_frame() {
        // The fix replaces the site whole: no stock byte is left after it.
        assert_eq!(BLEND_FIXED.len(), BLEND.bytes.len());
        // A frame of 1 s: a step of 0.1. (name, code, old, next, limit asked, value after)
        let cases = [
            ("stock jumps", BLEND.bytes, 0.0, 1.0, true, 1.0),
            ("a step up", BLEND_FIXED, 0.0, 1.0, true, 0.1),
            ("a step down", BLEND_FIXED, 1.0, 0.0, true, 0.9),
            (
                "a step from the old value",
                BLEND_FIXED,
                0.5,
                1.0,
                true,
                0.6,
            ),
            (
                "within a step: the new value",
                BLEND_FIXED,
                0.95,
                1.0,
                true,
                1.0,
            ),
            (
                "no limit asked: the new value",
                BLEND_FIXED,
                0.0,
                1.0,
                false,
                1.0,
            ),
        ];
        for (name, code, old, next, limit, want) in cases {
            assert_eq!(blend(code).from(old, next, limit), want, "case {name}");
        }
        // A forced weather: no limit, the forced value (0) blended in by its weight.
        let fixed = blend(BLEND_FIXED);
        fixed.force(3, 0.5);
        assert_eq!(fixed.from(0.0, 1.0, true), 0.5);
    }

    #[test]
    fn a_steady_weather_keeps_every_blended_value_through_repeated_frames() {
        // 60 frames of 1/60 s, a steady target of 1.0, the blend fixed. `scale` is what the
        // caller does to the value after the blend and stores back in place (+0x1f6d20e).
        let fixed = blend(BLEND_FIXED);
        fixed.frame_time(1.0 / 60.0);
        let frames = |limit: u8, scale: f32, start: f32| {
            (0..60).fold(start, |out, _| fixed.from(out, 1.0, limit != 0) * scale)
        };
        // With the limit on, that caller's factor would compound each frame (0.5 -> ~0), which
        // is why it keeps its value whole.
        let cases = [
            // (name, limit flag, scale, start, value after 60 frames)
            ("an unscaled caller moves 0.1 in a second", 1, 1.0, 0.0, 0.1),
            ("an unscaled caller at its target", 1, 1.0, 1.0, 1.0),
            (
                "the scaled caller, as fixed",
                SCALED_BLEND_FIXED[4],
                0.5,
                0.5,
                0.5,
            ),
        ];
        for (name, limit, scale, start, want) in cases {
            let got = frames(limit, scale, start);
            assert!((got - want).abs() < 1e-5, "case {name}: {got}");
        }
    }

    /// [`OVERRIDE_TICK_STUB`] run with `al` (the update's `cl`), the frame's time in xmm0 and
    /// 1.0 in xmm6: what it leaves in xmm0, xmm2 and xmm3's low lane.
    fn tick(al: u8, time: f32) -> (f32, f32, f32) {
        let mut code = OVERRIDE_TICK_STUB.to_vec();
        code.push(0xc3); // ret
        let place = pengvin_linux::mem::code(&code).unwrap().as_ptr();
        let (mut x0, x2, x3): (f32, f32, f32);
        x0 = time;
        // SAFETY: the code is the stub's, which changes only xmm0, xmm2, xmm3 and the flags.
        unsafe {
            std::arch::asm!(
                "call {f}",
                f = in(reg) place,
                in("al") al,
                inout("xmm0") x0,
                out("xmm2") x2,
                out("xmm3") x3,
                in("xmm6") 1.0f32,
                clobber_abi("C"),
            );
        }
        (x0, x2, x3)
    }

    #[test]
    fn the_countdown_s_extra_pass_counts_no_time_and_the_frame_s_last_counts_it_all() {
        assert_eq!(tick(1, 0.016), (0.016, 0.0, 1.0));
        assert_eq!(tick(0, 0.016), (0.0, 0.0, 1.0));
        let stub = override_tick_stub(0x1_4000_0000);
        let back = u64::from_le_bytes(stub[stub.len() - 8..].try_into().unwrap());
        assert_eq!(back as usize, 0x1_4000_0000 + 0x237_1b9d);
    }
}
