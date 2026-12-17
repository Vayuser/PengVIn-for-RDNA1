//! The title's frame trace, through which the pacing policy holds the beginning of each frame
//! ([`pengvin_gpu::pacing::frame_trace_mark`]).

use std::sync::atomic::{AtomicUsize, Ordering};

use pengvin_game::hooks::FrameTrace;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// In place of `gfxFrameTrace_Mark(frame, phase, value)`: the pacing policy's turn, then the title's own.
extern "win64" fn mark(frame: u64, phase: u8, value: u64) {
    pengvin_gpu::pacing::frame_trace_mark(frame, phase);
    // SAFETY: `place` stored the way to the title's function, of this signature, before the detour could be reached.
    let original = unsafe { std::mem::transmute::<usize, extern "win64" fn(u64, u8, u64)>(ORIGINAL.load(Ordering::Acquire)) };
    original(frame, phase, value);
}

/// # Safety
/// `base` is the mapped retail image, whose bytes `trace` was checked against (`pengvin_game::hooks::for_build`), and
/// no title thread has run yet.
pub unsafe fn place(base: usize, trace: &FrameTrace) -> Result<(), pengvin_loader::detour::DetourError> {
    let mark_fn = trace.mark;
    // SAFETY: as this function's contract: the function's first whole instructions, checked, hold no relative branch,
    // and `mark` has its signature and lives for the process.
    unsafe { pengvin_loader::detour::detour(base + mark_fn.rva, mark_fn.entry, mark_fn.rip_relative, mark as *const () as usize, &ORIGINAL) }
}
