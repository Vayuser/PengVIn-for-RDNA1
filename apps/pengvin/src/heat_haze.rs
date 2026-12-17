//! The title checks the same predicate when building shader constants and
//! deciding whether to render HeatHaze. A false result selects its own
//! fallback texture, including when switching off midway through a scene.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pengvin_game::hooks::Function;
use pengvin_loader::detour::{DetourError, detour};

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

extern "win64" fn active(view: *const u8) -> u8 {
    if !enabled() {
        return 0;
    }
    // SAFETY: detour publishes the original predicate before redirecting the
    // entry. Forward the title's view unchanged so weather still controls haze.
    let original = unsafe {
        std::mem::transmute::<usize, extern "win64" fn(*const u8) -> u8>(
            ORIGINAL.load(Ordering::Acquire),
        )
    };
    original(view)
}

/// # Safety
/// The retail image at `base` has passed the hook table checks and no title thread is running.
pub unsafe fn place(base: usize, predicate: Function) -> Result<(), DetourError> {
    // SAFETY: the checked prologue consists of whole instructions and
    // `active` matches the predicate's single view argument and byte result.
    unsafe {
        detour(
            base + predicate.rva,
            predicate.entry,
            predicate.rip_relative,
            active as *const () as usize,
            &ORIGINAL,
        )?;
    }
    AVAILABLE.store(true, Ordering::Relaxed);
    Ok(())
}
