//! Detours: our code in place of a title function, which stays callable.
//!
//! ```text
//! function:  jmp relay              ; E9 rel32, over its first instructions
//! relay:     jmp [rip+0]; <hook>    ; FF 25 00000000, imm64
//! original:  <the instructions the jump displaced>
//!            jmp [rip+0]; <function + their length>
//! ```
//!
//! The relay and the copy lie in our stub memory within reach of a 32-bit jump of the function
//! (`near`, as the table-copy and title-free stubs do); the hook may lie anywhere. Calling
//! `original` runs the function as it was: no register is touched on either way. The function's
//! entry is written through `pengvin_linux::mem::patch_reporting`, which puts the page's
//! protections back, and when it cannot, says whether the bytes went in and which pages it left
//! writable.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use pengvin_linux::mem::PatchError;

/// `jmp [rip+0]`, followed by the 64-bit target address.
const JUMP: [u8; 6] = [0xFF, 0x25, 0, 0, 0, 0];
const JUMP_LEN: usize = JUMP.len() + 8;
/// The most bytes a detour displaces: a five-byte jump can end inside an instruction of up to
/// fifteen.
const MAX_DISPLACED: usize = 19;

#[derive(Debug, thiserror::Error)]
pub enum DetourError {
    #[error("a detour displaces 5 to {MAX_DISPLACED} bytes and a patch as many as it replaces, not {0}")]
    Length(usize),
    #[error("a displacement at {0} is not inside the displaced bytes")]
    Displacement(usize),
    #[error("the code at {0:#x} is not the code the hook was written for")]
    OtherCode(usize),
    #[error("no stub memory within reach of {0:#x}, or {1:#x} is out of reach of a 32-bit displacement from it")]
    NoRoom(usize, usize),
    #[error("the code at {0:#x} cannot be written: {1}")]
    Write(usize, PatchError),
}

fn stub(target: usize, displaced: &[u8], rip_relative: &[usize], hook: usize, relay: usize) -> Option<Vec<u8>> {
    let copy = relay + JUMP_LEN;
    let mut code = Vec::with_capacity(2 * JUMP_LEN + displaced.len());
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&(hook as u64).to_le_bytes());
    code.extend_from_slice(displaced);
    for &at in rip_relative {
        let field = JUMP_LEN + at;
        let old = i32::from_le_bytes(code[field..field + 4].try_into().expect("four bytes"));
        let aimed = (target + at + 4).wrapping_add_signed(old as isize);
        let new = i32::try_from(aimed as i64 - (copy + at + 4) as i64).ok()?;
        code[field..field + 4].copy_from_slice(&new.to_le_bytes());
    }
    code.extend_from_slice(&JUMP);
    code.extend_from_slice(&((target + displaced.len()) as u64).to_le_bytes());
    Some(code)
}

fn reach(target: usize, displaced: &[u8], rip_relative: &[usize]) -> std::ops::Range<usize> {
    rip_relative
        .iter()
        .map(|&at| {
            let old = i32::from_le_bytes(displaced[at..at + 4].try_into().expect("four bytes"));
            (target + at + 4).wrapping_add_signed(old as isize)
        })
        .fold(target..target + 5, |r, aim| r.start.min(aim)..r.end.max(aim + 4))
}

/// Puts `hook` in place of the function at `target`, whose first bytes are `displaced`, and stores
/// in `original` what to call for the function as it was (same signature), before the first call
/// can reach the hook. `rip_relative` holds the offsets in `displaced` of 32-bit PC-relative
/// fields.
///
/// # Safety
/// `target` is the start of a function in mapped code whose first `displaced.len()` bytes are
/// whole instructions that no branch targets and that hold no relative branch; `hook` has the
/// function's signature and lives for the process; no thread executes those bytes during
/// installation (the write over them is not atomic: detours go in before the title runs). On an
/// error the function is as it was, but for a [`DetourError::Write`] whose bytes went in
/// ([`PatchError::written`]): the hook is then in place.
pub unsafe fn detour(
    target: usize,
    displaced: &[u8],
    rip_relative: &[usize],
    hook: usize,
    original: &AtomicUsize,
) -> Result<(), DetourError> {
    let len = displaced.len();
    if !(5..=MAX_DISPLACED).contains(&len) {
        return Err(DetourError::Length(len));
    }
    if let Some(&at) = rip_relative.iter().find(|&&at| at + 4 > len) {
        return Err(DetourError::Displacement(at));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != displaced {
        return Err(DetourError::OtherCode(target));
    }
    let reach = reach(target, displaced, rip_relative);
    let relay = Cell::new(0);
    let jump = crate::near::emit_near_stub_reaching("a hook's way to the hooked code", target, reach, |at| {
        relay.set(at);
        stub(target, displaced, rip_relative, hook, at)
    })
    .ok_or(DetourError::NoRoom(target, relay.get()))?;
    original.store(relay.get() + JUMP_LEN, Ordering::Release);
    // SAFETY: the mapped prologue checked above, by contract not running.
    unsafe {
        pengvin_linux::mem::patch_reporting(target, len, |entry| {
            entry[..5].copy_from_slice(&jump);
            entry[5..].fill(0xCC);
        })
    }
    .map_err(|e| DetourError::Write(target, e))?;
    tracing::trace!(
        target = format_args!("{target:#x}"),
        relay = format_args!("{:#x}", relay.get()),
        hook = format_args!("{hook:#x}"),
        "detour: placed"
    );
    Ok(())
}

/// # Safety
/// `target` is a direct call in mapped code whose bytes are `old`; `hook` matches its signature
/// and lives for the process; no thread executes it yet.
pub unsafe fn call_site(target: usize, old: &[u8; 5], hook: usize) -> Result<(), DetourError> {
    if old[0] != 0xE8 {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, 5) } != old {
        return Err(DetourError::OtherCode(target));
    }
    let mut new = if let Some(jump) = crate::near::jump(target, hook) {
        jump
    } else {
        // SAFETY: stub is written into our own near stub memory, unused until patched below.
        unsafe { crate::near::emit_near_stub("a hooked call's jump", target, |_| Some(crate::near::absolute_jump(hook).to_vec())) }
            .ok_or(DetourError::NoRoom(target, hook))?
    };
    new[0] = 0xE8;
    // SAFETY: forwarded from caller.
    unsafe { patch(target, old, &new) }
}

/// # Safety
/// `target` is mapped code matching `old`, `new` is valid code of the same length, and no thread
/// executes those bytes yet.
pub unsafe fn patch(target: usize, old: &[u8], new: &[u8]) -> Result<(), DetourError> {
    let len = old.len();
    if len == 0 || new.len() != len {
        return Err(DetourError::Length(new.len()));
    }
    // SAFETY: mapped code, verified before writing, protection restored by `mem::patch_reporting`.
    if unsafe { std::slice::from_raw_parts(target as *const u8, len) } != old {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: verified mapped code, by contract not executing.
    unsafe {
        pengvin_linux::mem::patch_reporting(target, len, |entry| {
            entry.copy_from_slice(new);
        })
    }
    .map_err(|e| DetourError::Write(target, e))
}

/// # Safety
/// `target` is mapped code of at least `original.len()` bytes and no thread executes those bytes
/// during restoration.
pub unsafe fn restore_bytes(target: usize, original: &[u8]) -> Result<(), DetourError> {
    if original.is_empty() {
        return Ok(());
    }
    // SAFETY: mapped code, by contract not executing; protection restored by `mem::patch_reporting`.
    unsafe {
        pengvin_linux::mem::patch_reporting(target, original.len(), |entry| {
            entry.copy_from_slice(original);
        })
    }
    .map_err(|e| DetourError::Write(target, e))
}

/// # Safety
/// `target` holds whole instructions matching `old` that no branch targets mid-sequence; `stub`
/// preserves every register the title expects; no thread executes those bytes yet.
pub unsafe fn call_stub(target: usize, old: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    // SAFETY: forwarded from caller.
    unsafe { stub_over(target, old, stub, 0xE8, 0x90) }
}

/// A `jmp` to `stub` over `old`, the rest `int3`: for a site the stub leaves elsewhere (a
/// function's epilogue, which it runs to its `ret`), so nothing comes back behind the jump.
///
/// # Safety
/// `target` holds whole instructions matching `old` that no branch targets mid-sequence; `stub`
/// preserves every register the title expects and never returns to `target`; no thread executes
/// those bytes yet.
pub unsafe fn jump_stub(target: usize, old: &[u8], stub: &[u8]) -> Result<(), DetourError> {
    // SAFETY: forwarded from caller.
    unsafe { stub_over(target, old, stub, 0xE9, 0xCC) }
}

/// # Safety
/// As [`call_stub`] and [`jump_stub`].
unsafe fn stub_over(target: usize, old: &[u8], stub: &[u8], opcode: u8, fill: u8) -> Result<(), DetourError> {
    if old.len() < 5 {
        return Err(DetourError::Length(old.len()));
    }
    if stub.is_empty() || stub.len() > 256 {
        return Err(DetourError::Length(stub.len()));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, old.len()) } != old {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: stub is written into our own near stub memory, unused until patched below.
    let jump = unsafe { crate::near::emit_near_stub("a stub called", target, |_| Some(stub.to_vec())) }
        .ok_or(DetourError::NoRoom(target, target))?;
    let mut new = vec![fill; old.len()];
    new[0] = opcode;
    new[1..5].copy_from_slice(&jump[1..5]);
    // SAFETY: forwarded from caller.
    unsafe { patch(target, old, &new) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `lea rax, [rip+0x10]` (7 bytes, a PC-relative field at 3), then `add rax, rcx` and `ret`.
    const FUNCTION: [u8; 11] = [0x48, 0x8D, 0x05, 0x10, 0, 0, 0, 0x48, 0x01, 0xC8, 0xC3];

    static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

    /// # Safety
    /// Only once `detour` has published the trampoline in `ORIGINAL`.
    unsafe extern "win64" fn hooked(rcx: usize) -> usize {
        // SAFETY: the trampoline `detour` stored, with the function's signature.
        let original = unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> usize>(ORIGINAL.load(Ordering::Acquire)) };
        // SAFETY: the function as it was.
        (unsafe { original(rcx) }) + 1
    }

    fn code_page(code: &[u8]) -> usize {
        pengvin_linux::mem::code(code).unwrap().as_ptr() as usize
    }

    fn function_page() -> usize {
        code_page(&FUNCTION)
    }

    #[test]
    fn the_stub_must_reach_what_a_moved_field_aims_at() {
        // `mov rax, [rip+0x0719bf19]` at the title's counter store: the aim is 0x0719bf19 past
        // the instruction's end, beyond what memory near the jump alone would reach.
        let load = [0x48, 0x8b, 0x05, 0x19, 0xbf, 0x19, 0x07];
        assert_eq!(reach(0x1_4044_b6b0, &load, &[3]), 0x1_4044_b6b0..0x1_475e_75d4);
        let back = [0x48, 0x8b, 0x05, 0xf0, 0xff, 0xff, 0xff];
        assert_eq!(reach(0x1000, &back, &[3]), 0xff7..0x1005);
        assert_eq!(reach(0x1000, &load[..5], &[]), 0x1000..0x1005);
    }

    #[test]
    fn a_detoured_function_runs_its_hook_and_stays_callable_as_it_was() {
        let at = function_page();
        // SAFETY: the function just written.
        let call = |x| unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> usize>(at)(x) };
        assert_eq!(call(5), at + 7 + 0x10 + 5);
        // SAFETY: the 7-byte `lea` is one whole instruction with its field at 3; nothing runs it now.
        unsafe { detour(at, &FUNCTION[..7], &[3], hooked as *const () as usize, &ORIGINAL) }.unwrap();
        assert_eq!(call(5), at + 7 + 0x10 + 5 + 1, "the hook ran, and the moved lea aims where it did");
        // SAFETY: the patched prologue: `jmp rel32` then two `int3`.
        let entry = unsafe { std::slice::from_raw_parts(at as *const u8, 7) };
        assert_eq!((entry[0], &entry[5..]), (0xE9, &[0xCC, 0xCC][..]));
    }

    #[test]
    fn a_detour_of_other_bytes_is_refused_and_writes_nothing() {
        let at = function_page();
        let other = [0x90; 7];
        let unused = AtomicUsize::new(0);
        // SAFETY: refused before anything is written.
        let refused = unsafe { detour(at, &other, &[], hooked as *const () as usize, &unused) };
        assert!(matches!(refused, Err(DetourError::OtherCode(a)) if a == at));
        // SAFETY: the page written above.
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, FUNCTION.len()) }, FUNCTION);
        assert_eq!(unused.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn patch_and_restore_bytes_modify_and_revert_code() {
        let at = function_page();
        let original = FUNCTION;
        // Replace `add rax, rcx; ret` (48 01 C8 C3) with `sub rax, rcx; ret` (48 29 C8 C3).
        let old = [0x48, 0x01, 0xC8, 0xC3];
        let new = [0x48, 0x29, 0xC8, 0xC3];
        // SAFETY: mapped RX page idle during patch.
        unsafe { patch(at + 7, &old, &new) }.unwrap();
        // SAFETY: patched function.
        let call = |x| unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> usize>(at)(x) };
        assert_eq!(call(5), at + 7 + 0x10 - 5);
        // SAFETY: restore original bytes while idle.
        unsafe { restore_bytes(at + 7, &old) }.unwrap();
        assert_eq!(call(5), at + 7 + 0x10 + 5);
        // SAFETY: page matches original bytes again.
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, original.len()) }, original);
    }

    extern "win64" fn replacement_callee(rcx: usize) -> usize {
        rcx.wrapping_mul(3) + 7
    }

    #[test]
    fn call_site_redirects_direct_call_through_near_relay() {
        let mut code = [0xCCu8; 0x60];
        let call_off = 4usize;
        let callee_off = 0x40usize;
        let rel = (callee_off as i32) - ((call_off + 5) as i32);
        code[0..4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp, 0x28
        code[4] = 0xE8;
        code[5..9].copy_from_slice(&rel.to_le_bytes());
        code[9..14].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]); // add rsp, 0x28; ret
        code[callee_off..callee_off + 8].copy_from_slice(&[0x48, 0x89, 0xC8, 0x48, 0x83, 0xC0, 0x01, 0xC3]);

        let page = code_page(&code);
        // SAFETY: `page` holds `code`, sealed read-execute above, whose start is a win64 function
        // of one integer argument; a usize and a fn pointer have the same layout.
        let call = |x| unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> usize>(page)(x) };
        assert_eq!(call(10), 11);

        let old: [u8; 5] = code[call_off..call_off + 5].try_into().unwrap();
        // SAFETY: idle mapped direct call site.
        unsafe { call_site(page + call_off, &old, replacement_callee as *const () as usize) }.unwrap();
        assert_eq!(call(10), 37);
    }

    #[test]
    fn call_stub_runs_near_stub_and_nops_tail() {
        let mut code = [0x90u8; 17];
        code[0..4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
        code[12..17].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
        let page = code_page(&code);
        let stub = [0x48, 0x8D, 0x41, 0x2A, 0xC3];
        // SAFETY: idle mapped 8-byte NOP sled.
        unsafe { call_stub(page + 4, &[0x90; 8], &stub) }.unwrap();
        // SAFETY: `page` holds the function above, sealed read-execute, with its 8 NOPs now a
        // call to the stub; a win64 function of one integer argument, same layout as a usize.
        let call = |x| unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> usize>(page)(x) };
        assert_eq!(call(100), 142);
        // SAFETY: 5-byte call followed by 3 NOPs.
        let patched = unsafe { std::slice::from_raw_parts((page + 4) as *const u8, 8) };
        assert_eq!((patched[0], &patched[5..]), (0xE8, &[0x90, 0x90, 0x90][..]));
    }

    #[test]
    fn jump_stub_leaves_by_the_stub_and_int3s_the_rest() {
        // fn(x) -> x + 2 whose epilogue (`add rsp, 0x28; xor edx, edx; ret`, at 8) becomes a jump
        // to a stub that adds 40 more and runs it.
        let function = [
            0x48, 0x8D, 0x41, 0x02, // lea rax, [rcx+2]
            0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
            0x48, 0x83, 0xC4, 0x28, 0x31, 0xD2, 0xC3, // add rsp, 0x28; xor edx, edx; ret
        ];
        let epilogue = &function[8..];
        let page = code_page(&function);
        // SAFETY: `page` holds the function above, sealed read-execute; a win64 function of one
        // integer argument, same layout as a usize.
        let call = |x| unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> usize>(page)(x) };
        assert_eq!(call(100), 102);
        let mut stub = vec![0x48, 0x83, 0xC0, 0x28]; // add rax, 40
        stub.extend_from_slice(epilogue);
        // SAFETY: the idle epilogue, which the stub runs whole and never returns to.
        unsafe { jump_stub(page + 8, epilogue, &stub) }.unwrap();
        assert_eq!(call(100), 142);
        // SAFETY: the epilogue's seven bytes, now the jump and its fill.
        let patched = unsafe { std::slice::from_raw_parts((page + 8) as *const u8, 7) };
        assert_eq!((patched[0], &patched[5..]), (0xE9, &[0xCC, 0xCC][..]));
        // SAFETY: as above; refused: the bytes are no longer the epilogue.
        assert!(matches!(unsafe { jump_stub(page + 8, epilogue, &stub) }, Err(DetourError::OtherCode(_))));
    }
}
