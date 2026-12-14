//! Preserves standard Win64 x64 / vectorcall 128-bit registers (`rcx`, `rdx`,
//! `r8`, `r9`, `r10`, `xmm0`–`xmm5` on entry; `rax`, `xmm0`–`xmm3` on return).
//! Upper YMM/ZMM lanes are not preserved across the Rust callback, the entry
//! stub clobbers `rax` and `r11` (so callees taking `rax` as an input cannot be
//! hooked), and **no SEH/C++ exception may unwind across a hooked call at any
//! depth** (the thunk replaces the return address with an ELF label outside the
//! title's `.pdata` tables, so unwinding past it aborts as unhandled).

use std::cell::RefCell;
use pengvin_probe::Mutex;

use crate::detour::{DetourError, call_stub};

#[derive(Clone, Copy)]
struct Site {
    callee: usize,
    after: fn(usize, usize),
    cookie: usize,
}

static SITES: Mutex<Vec<Site>> = Mutex::new(Vec::new());

thread_local! {
    /// Active hooked calls on this thread: (site index, original return address, call's rcx).
    static UNDER_WAY: RefCell<Vec<(usize, usize, usize)>> = const { RefCell::new(Vec::new()) };
}

extern "win64" fn enter(site: usize, back: usize, first: usize) -> usize {
    UNDER_WAY.with_borrow_mut(|calls| calls.push((site, back, first)));
    SITES.lock().unwrap_or_else(|e| e.into_inner())[site].callee
}

extern "win64" fn leave() -> usize {
    let (site, back, first) = UNDER_WAY
        .with_borrow_mut(|calls| calls.pop())
        .expect("a call that was entered");
    let site = SITES.lock().unwrap_or_else(|e| e.into_inner())[site];
    (site.after)(first, site.cookie);
    back
}

unsafe extern "C" {
    fn pengvin_after_thunk();
}

std::arch::global_asm!(
    "
    .globl pengvin_after_thunk
    .type pengvin_after_thunk, @function
pengvin_after_thunk:
    push rcx
    push rdx
    push r8
    push r9
    sub rsp, 0x88
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov [rsp + 0x80], r10
    mov r8, rcx
    mov rdx, [rsp + 0xa8]
    mov rcx, r11
    call {enter}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    mov r10, [rsp + 0x80]
    add rsp, 0x88
    pop r9
    pop r8
    pop rdx
    pop rcx
    lea r11, [rip + 2f]
    mov [rsp], r11
    jmp rax
2:
    sub rsp, 0x70
    mov [rsp + 0x20], rax
    movups [rsp + 0x30], xmm0
    movups [rsp + 0x40], xmm1
    movups [rsp + 0x50], xmm2
    movups [rsp + 0x60], xmm3
    call {leave}
    mov r11, rax
    mov rax, [rsp + 0x20]
    movups xmm0, [rsp + 0x30]
    movups xmm1, [rsp + 0x40]
    movups xmm2, [rsp + 0x50]
    movups xmm3, [rsp + 0x60]
    add rsp, 0x70
    jmp r11
    ",
    enter = sym enter,
    leave = sym leave,
);

/// # Safety
/// - `target` is a direct `call rel32` in mapped title code matching `old`, and no title code
///   runs yet.
/// - The callee follows the standard Win64 x64 / vectorcall 128-bit XMM convention (does not take
///   `rax` as an input and does not rely on upper YMM/ZMM lanes surviving `after`).
/// - The callee returns normally to its caller and **no SEH/C++ exception unwinds across the
///   hooked call at any depth** (unwinding past the thunk's ELF return label aborts as unhandled).
pub unsafe fn call_after(
    target: usize,
    old: &[u8; 5],
    after: fn(usize, usize),
    cookie: usize,
) -> Result<(), DetourError> {
    const STUB: usize = 24;
    if old[0] != 0xE8 {
        return Err(DetourError::OtherCode(target));
    }
    // SAFETY: mapped code, by contract.
    if unsafe { std::slice::from_raw_parts(target as *const u8, 5) } != old {
        return Err(DetourError::OtherCode(target));
    }
    let callee = (target + 5)
        .wrapping_add_signed(i32::from_le_bytes([old[1], old[2], old[3], old[4]]) as isize);
    let site = {
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        sites.push(Site {
            callee,
            after,
            cookie,
        });
        sites.len() - 1
    };
    // `mov r11, site; mov rax, thunk; jmp rax`
    let mut code = [0xCCu8; STUB];
    code[..2].copy_from_slice(&[0x49, 0xBB]);
    code[2..10].copy_from_slice(&(site as u64).to_le_bytes());
    code[10..12].copy_from_slice(&[0x48, 0xB8]);
    code[12..20].copy_from_slice(&(pengvin_after_thunk as *const () as u64).to_le_bytes());
    code[20..22].copy_from_slice(&[0xFF, 0xE0]);
    // SAFETY: call_stub places the stub in near RX memory and patches the call site.
    let res = unsafe { call_stub(target, old, &code) };
    if res.is_err() {
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        if sites.len() == site + 1 {
            sites.pop();
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use pengvin_probe::Mutex;

    use super::*;

    static RECORDED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

    fn record_after(first: usize, cookie: usize) {
        RECORDED.lock().unwrap().push((first, cookie));
    }

    #[test]
    fn call_after_preserves_win64_args_and_return_and_runs_callback_after_callee() {
        let mut code = [0xCCu8; 0x60];
        let call_off = 4usize;
        let callee_off = 0x40usize;
        let rel = (callee_off as i32) - ((call_off + 5) as i32);
        code[0..4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
        code[4] = 0xE8;
        code[5..9].copy_from_slice(&rel.to_le_bytes());
        code[9..14].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
        code[callee_off..callee_off + 13].copy_from_slice(&[
            0x48, 0x89, 0xC8, // mov rax, rcx
            0x48, 0x01, 0xD0, // add rax, rdx
            0x4C, 0x01, 0xC0, // add rax, r8
            0x4C, 0x01, 0xC8, // add rax, r9
            0xC3, // ret
        ]);

        let page = pengvin_linux::mem::code(&code).unwrap().as_ptr() as usize;

        // SAFETY: `page` holds `code`, sealed read-execute above, whose start is a win64 function of
        // four integer arguments; a usize and a fn pointer have the same layout.
        let call = |a, b, c, d| unsafe {
            std::mem::transmute::<
                usize,
                unsafe extern "win64" fn(usize, usize, usize, usize) -> usize,
            >(page)(a, b, c, d)
        };
        assert_eq!(call(1, 2, 3, 4), 10);

        let old: [u8; 5] = code[call_off..call_off + 5].try_into().unwrap();
        // SAFETY: idle direct call site matching `old`.
        unsafe { call_after(page + call_off, &old, record_after, 0xCAFE) }.unwrap();

        RECORDED.lock().unwrap().clear();
        assert_eq!(call(10, 20, 30, 40), 100);
        assert_eq!(*RECORDED.lock().unwrap(), vec![(10, 0xCAFE)]);
    }

    #[test]
    fn call_after_rejects_non_call_instruction() {
        let mut code = [0x90u8; 16];
        let old = [0x90u8; 5];
        // SAFETY: `old` is not a call, so `call_after` refuses before it reads or writes `code`.
        let refused = unsafe { call_after(code.as_mut_ptr() as usize, &old, record_after, 1) };
        assert!(matches!(refused, Err(DetourError::OtherCode(_))));
    }

    #[test]
    fn call_after_preserves_xmm_args_and_return_across_callback() {
        let mut code = [0xCCu8; 0x60];
        let call_off = 4usize;
        let callee_off = 0x40usize;
        let rel = (callee_off as i32) - ((call_off + 5) as i32);
        code[0..4].copy_from_slice(&[0x48, 0x83, 0xEC, 0x28]);
        code[4] = 0xE8;
        code[5..9].copy_from_slice(&rel.to_le_bytes());
        code[9..14].copy_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
        code[callee_off..callee_off + 13].copy_from_slice(&[
            0xF2, 0x0F, 0x58, 0xC1, // addsd xmm0, xmm1
            0xF2, 0x0F, 0x58, 0xC2, // addsd xmm0, xmm2
            0xF2, 0x0F, 0x58, 0xC3, // addsd xmm0, xmm3
            0xC3, // ret
        ]);

        let page = pengvin_linux::mem::code(&code).unwrap().as_ptr() as usize;

        fn clobber_xmm(first: usize, cookie: usize) {
            let x = std::hint::black_box((first as f64) * std::f64::consts::PI + (cookie as f64));
            std::hint::black_box(x.sqrt() + x * 2.0);
        }

        let old: [u8; 5] = code[call_off..call_off + 5].try_into().unwrap();
        // SAFETY: `page + call_off` is the idle direct call matching `old` in the sealed page;
        // the callee is a plain win64 leaf that returns normally, and no exception crosses it.
        unsafe { call_after(page + call_off, &old, clobber_xmm, 0x55) }.unwrap();

        let call: unsafe extern "win64" fn(f64, f64, f64, f64) -> f64 =
            // SAFETY: `page` starts with a win64 fn(f64, f64, f64, f64) -> f64; same layout as a usize.
            unsafe { std::mem::transmute(page) };
        // SAFETY: `call` is the sealed caller above, hooked but still a valid win64 function.
        let sum = unsafe { call(1.5, 2.25, 3.75, 4.5) };
        assert!((sum - 12.0).abs() < 1e-12, "xmm return clobbered: {sum}");
    }

    #[test]
    fn call_after_handles_recursive_reentry_in_lifo_order() {
        static REC_LOG: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        fn log_depth(first: usize, _cookie: usize) {
            REC_LOG.lock().unwrap().push(first);
        }

        // Layout:
        //   0x00: test rcx, rcx        (48 85 C9)
        //   0x03: jnz +4 -> 0x09       (75 04)
        //   0x05: xor eax, eax         (31 C0)
        //   0x07: ret                  (C3)
        //   0x08: nop                  (90)
        //   0x09: push rbx             (53)
        //   0x0a: sub rsp, 0x20        (48 83 EC 20)
        //   0x0e: mov rbx, rcx         (48 89 CB)
        //   0x11: dec rcx              (48 FF C9)
        //   0x14: call 0x00            (E8 E7 FF FF FF)  <- hooked site
        //   0x19: add rax, rbx         (48 01 D8)
        //   0x1c: add rsp, 0x20        (48 83 C4 20)
        //   0x20: pop rbx              (5B)
        //   0x21: ret                  (C3)
        let mut code = [0xCCu8; 0x30];
        let call_off = 0x14usize;
        let rel = 0i32 - ((call_off + 5) as i32);
        code[0x00..0x14].copy_from_slice(&[
            0x48, 0x85, 0xC9, 0x75, 0x04, 0x31, 0xC0, 0xC3, 0x90, 0x53, 0x48, 0x83, 0xEC, 0x20,
            0x48, 0x89, 0xCB, 0x48, 0xFF, 0xC9,
        ]);
        code[call_off] = 0xE8;
        code[call_off + 1..call_off + 5].copy_from_slice(&rel.to_le_bytes());
        code[0x19..0x22].copy_from_slice(&[0x48, 0x01, 0xD8, 0x48, 0x83, 0xC4, 0x20, 0x5B, 0xC3]);

        let page = pengvin_linux::mem::code(&code).unwrap().as_ptr() as usize;

        let old: [u8; 5] = code[call_off..call_off + 5].try_into().unwrap();
        // SAFETY: `page + call_off` is the idle recursive call matching `old` in the sealed
        // page; the callee returns normally and no exception crosses it.
        unsafe { call_after(page + call_off, &old, log_depth, 0) }.unwrap();

        REC_LOG.lock().unwrap().clear();
        // SAFETY: `page` starts with a win64 fn(usize) -> usize; same layout as a usize.
        let rec: unsafe extern "win64" fn(usize) -> usize = unsafe { std::mem::transmute(page) };
        // SAFETY: `rec` is the sealed recursive function above, hooked but still a valid win64 function;
        // it recurses 6 deep.
        let sum = unsafe { rec(6) };
        assert_eq!(sum, 21);
        // Calls entered with rcx = 5, 4, 3, 2, 1, 0 -> callbacks fire in LIFO order: 0, 1, 2, 3, 4, 5.
        assert_eq!(*REC_LOG.lock().unwrap(), vec![0, 1, 2, 3, 4, 5]);
    }
}
