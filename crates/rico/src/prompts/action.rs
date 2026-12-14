//! Which action a prompt is for.
//!
//! The title makes a prompt's icons from one binding of its action: +0x1b4e4a0 (Series 1.0.2.1)
//! takes that binding's descriptor (rcx: record count at +4, records at +8; its callers +0x1b4e450
//! and +0x22d9ce0 pass `[[x+8]+0x10]`, a binding's +0x10) and, through +0x1b4e590, asks the icon
//! function (+0x1b4e7c0, [`super::icon_number_for`]) for each record's source. A descriptor belongs
//! to one binding of one action, so with +0x1b4e4a0 wrapped the icon function knows the action of
//! every picture it is asked for ([`crate::keyboard_events::action_of_descriptor`]).
//!
//! A prompt made while the keyboard is in use asks for its key's cap and is never asked again. When
//! a controller is then used, the cap's live icon shows the button of **this prompt's action**
//! ([`cap_action`]); a key with actions on several buttons does not say which one it is.

use std::cell::Cell;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The icon-list maker and its first 16 bytes (`push r15; push r14; push r13; push r12; push rsi;
/// push rdi; push rbp; push rbx; sub rsp, 0x38`, all position independent). It reads no stack
/// argument and no vector register.
const MAKER: usize = 0x1b4_e4a0;
const MAKER_HEAD: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38,
];

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type Maker = unsafe extern "win64" fn(usize, usize, usize, usize) -> usize;

thread_local! {
    /// The descriptor the icon-list maker works on, on this thread (0: none).
    static MAKING: Cell<usize> = const { Cell::new(0) };
}

unsafe extern "win64" fn maker(desc: usize, out: usize, r8: usize, r9: usize) -> usize {
    let outer = MAKING.with(|m| m.replace(desc));
    // SAFETY: the trampoline runs the displaced head and goes on in the title's function, with the
    // caller's arguments.
    let made = unsafe { std::mem::transmute::<usize, Maker>(ORIGINAL.load(Ordering::Relaxed))(desc, out, r8, r9) };
    MAKING.with(|m| m.set(outer));
    made
}

/// # Safety
/// Before any title thread runs; `base` is the mapped image.
pub(super) unsafe fn install(base: usize) -> bool {
    // SAFETY: per the caller.
    let placed = unsafe { crate::hooks::trampoline(base + MAKER, &MAKER_HEAD, maker as Maker as usize) };
    if let Some(original) = placed {
        ORIGINAL.store(original, Ordering::Relaxed);
    }
    placed.is_some()
}

/// The action (id, object) whose binding the icon function is being asked about now, on this
/// thread: none outside the icon-list maker.
pub(crate) fn asking() -> Option<(u32, usize)> {
    let desc = MAKING.with(Cell::get);
    crate::keyboard_events::action_of_descriptor(desc)
}

/// Each key cap a prompt was made with, and the action of the last prompt made with it.
static CAP_ACTIONS: Mutex<Vec<(u32, u32, usize)>> = Mutex::new(Vec::new());

/// A prompt of action `(id, object)` was made with key cap `cap` (the keyboard in use).
pub(crate) fn note_cap(cap: u32, id: u32, action: usize) {
    let mut caps = CAP_ACTIONS.lock().unwrap_or_else(|p| p.into_inner());
    match caps.iter_mut().find(|c| c.0 == cap) {
        Some(c) if c.1 == id => c.2 = action,
        Some(c) => {
            let (was, was_action) = (c.1, c.2);
            *c = (cap, id, action);
            drop(caps);
            log_cap_changed(cap, was, was_action, id, action);
        }
        None => {
            if caps.len() < 256 {
                caps.push((cap, id, action));
            }
        }
    }
}

fn log_cap_changed(cap: u32, was: u32, was_action: usize, id: u32, action: usize) {
    static SAID: AtomicUsize = AtomicUsize::new(0);
    let before = crate::keyboard_events::first_pad_source(was_action);
    let now = crate::keyboard_events::first_pad_source(action);
    if before != now && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
        tracing::info!(
            target: "prompts",
            cap,
            was = format_args!("{was:08x}"),
            was_pad = ?before.map(|c| format!("{c:#x}")),
            now = format_args!("{id:08x}"),
            now_pad = ?now.map(|c| format!("{c:#x}")),
            "prompts: a key cap is now for another action, with another button (the last made wins)"
        );
    }
}

/// The action of the last prompt made with key cap `cap`, if its object still has that id.
pub(crate) fn cap_action(cap: u32) -> Option<usize> {
    let caps = CAP_ACTIONS.lock().unwrap_or_else(|p| p.into_inner());
    let &(_, id, action) = caps.iter().find(|c| c.0 == cap)?;
    // SAFETY: an action of the title's array (its objects live for the session), read only.
    (action != 0 && unsafe { std::ptr::read_volatile((action + 0x128) as *const u32) } == id).then_some(action)
}

/// Each distinct (source asked, action) once: what the icon function's asks were for.
pub(crate) fn log_asked(code: u32, a: u8, b: u8, number: i32, asked: Option<(u32, usize)>) {
    static SEEN: Mutex<Vec<(u32, u8, u8, u32)>> = Mutex::new(Vec::new());
    let id = asked.map_or(0, |(id, _)| id);
    {
        let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
        if seen.len() >= 1024 || seen.contains(&(code, a, b, id)) {
            return;
        }
        seen.push((code, a, b, id));
    }
    let pad = asked.and_then(|(_, action)| crate::keyboard_events::first_pad_source(action));
    tracing::info!(
        target: "prompts",
        code = format_args!("{code:#x}"),
        a,
        b,
        number,
        action = ?asked.map(|(id, _)| format!("{id:08x}")),
        action_pad = ?pad.map(|c| format!("{c:#x}")),
        pad_in_use = crate::keyboard_events::pad_first(),
        "prompts: a prompt's picture asked, and the action it is for"
    );
}

/// Each pad source a prompt asked for while the keyboard was in use, and the action of the last
/// prompt made with it: (code, a, b, id, object).
static SOURCE_ACTIONS: Mutex<Vec<(u32, u8, u8, u32, usize)>> = Mutex::new(Vec::new());

/// A prompt of action `(id, object)` asked for pad source (code, a, b) with the keyboard in use:
/// its action's first binding is the pad's, though it may have a key of its own.
pub(crate) fn note_source(code: u32, a: u8, b: u8, id: u32, action: usize) {
    let mut kept = SOURCE_ACTIONS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(k) = kept.iter_mut().find(|k| (k.0, k.1, k.2) == (code, a, b)) {
        (k.3, k.4) = (id, action);
    } else if kept.len() < 256 {
        kept.push((code, a, b, id, action));
    }
}

/// The action of the last prompt made with pad source (code, a, b), if its object still has that id.
pub(crate) fn source_action(code: u32, a: u8, b: u8) -> Option<u32> {
    let kept = SOURCE_ACTIONS.lock().unwrap_or_else(|p| p.into_inner());
    let &(_, _, _, id, action) = kept.iter().find(|k| (k.0, k.1, k.2) == (code, a, b))?;
    // SAFETY: an action of the title's array, read only.
    (action != 0 && unsafe { std::ptr::read_volatile((action + 0x128) as *const u32) } == id).then_some(id)
}
