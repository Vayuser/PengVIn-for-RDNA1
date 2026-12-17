#![allow(unsafe_code, non_snake_case)]

use super::sys;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

const FN_FWUI_APPLY_TEXT_RVA: usize = 0x1f69aa0;
const FN_MINIMAP_ZOOM_RVA: usize = 0x8b7e10;
const IMAGE_SIZE_APPROX: usize = 0x0B06_D000;

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static CAVE_END: AtomicUsize = AtomicUsize::new(0);
static ORIG_APPLY_TEXT: AtomicUsize = AtomicUsize::new(0);
static ORIG_MINIMAP_ZOOM: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn minimap_zoom_available() -> bool {
    ORIG_MINIMAP_ZOOM.load(Ordering::Acquire) != 0
}

unsafe extern "win64" fn hk_minimap_zoom(radar: usize) -> f32 {
    let original: extern "win64" fn(usize) -> f32 =
        unsafe { std::mem::transmute(ORIG_MINIMAP_ZOOM.load(Ordering::Acquire)) };
    let zoom = original(radar);
    let steps = super::config::minimap_zoom() - super::config::DEFAULT_MINIMAP_ZOOM;
    zoom * (1.0 + steps as f32 * 0.1)
}

pub(crate) fn read64(addr: usize) -> Option<usize> {
    sys::peek(addr, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()) as usize)
}

pub(crate) fn read32(addr: usize) -> Option<u32> {
    sys::peek(addr, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

pub(crate) fn rva_if_image(addr: usize) -> Option<usize> {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base != 0 && addr >= base && addr < base + IMAGE_SIZE_APPROX {
        Some(addr - base)
    } else {
        None
    }
}

fn peek_cstr(addr: usize) -> String {
    if addr < 0x10000 {
        return String::from("<null>");
    }
    let Some(b) = sys::peek(addr, 96) else {
        return format!("<unreadable:{addr:#x}>");
    };
    let len = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..len]).into_owned()
}

type ApplyTextFn = extern "win64" fn(usize, usize, usize, u32);
extern "win64" fn hk_apply_text(node: usize, disp: usize, mut text: usize, dirty: u32) {
    if let Some((label, first_this_open)) = super::menu::sidebar_label_override(node) {
        if first_this_open {
            let orig_s = peek_cstr(text);
            let new_s = String::from_utf8_lossy(&label[..label.len().saturating_sub(1)]);
            super::log(&format!(
                "menu: open #{} fwuiText::ApplyText overriding node={node:#x} disp={disp:#x} {orig_s:?} -> {new_s:?} (dirty={dirty})",
                super::menu::pause_opens()
            ));
        }
        text = label.as_ptr() as usize;
    } else {
        if super::menu::pause_is_open()
            && text > 0x10000
            && sys::peek(text, 9).as_deref() == Some(b"Settings\0".as_slice())
        {
            super::menu::note_settings_text(node, disp);
        }
        if let Some(choice_cstr) = super::page::override_choice_text(node, text) {
            text = choice_cstr.as_ptr() as usize;
        }
    }
    let orig: ApplyTextFn = unsafe { std::mem::transmute(ORIG_APPLY_TEXT.load(Ordering::Acquire)) };
    orig(node, disp, text, dirty)
}

fn alloc_near(near: usize, size: usize) -> Option<usize> {
    const MEM_COMMIT_RESERVE: u32 = 0x3000;
    const PAGE_RWX: u32 = 0x40;
    let step: usize = 0x10000;
    for delta in (0x0B10_0000usize..0x5000_0000usize).step_by(step) {
        let addr = near.wrapping_add(delta) & !0xffff;
        let p = unsafe { sys::VirtualAlloc(addr as *mut c_void, size, MEM_COMMIT_RESERVE, PAGE_RWX) } as usize;
        if p != 0 && (p as isize - near as isize).abs() < 0x7000_0000 {
            return Some(p);
        }
    }
    for delta in (0x0010_0000usize..0x5000_0000usize).step_by(step) {
        if near <= delta + 0x10000 {
            break;
        }
        let addr = (near - delta) & !0xffff;
        let p = unsafe { sys::VirtualAlloc(addr as *mut c_void, size, MEM_COMMIT_RESERVE, PAGE_RWX) } as usize;
        if p != 0 && (p as isize - near as isize).abs() < 0x7000_0000 {
            return Some(p);
        }
    }
    None
}

pub(crate) fn hook_vtable_slot(
    name: &str,
    vt_addr: usize,
    slot: usize,
    expected_fn: usize,
    new_fn: usize,
    orig_store: &AtomicUsize,
) -> bool {
    let slot_addr = vt_addr + slot * 8;
    let Some(cur) = read64(slot_addr) else {
        super::log(&format!("hook {name}: unreadable vtable slot {slot_addr:#x}"));
        return false;
    };
    if cur != expected_fn {
        super::log(&format!(
            "hook {name}: mismatch at {slot_addr:#x} got {cur:#x}, expected {expected_fn:#x}"
        ));
        return false;
    }
    orig_store.store(cur, Ordering::SeqCst);
    let mut old_prot = 0u32;
    let ok = unsafe { sys::VirtualProtect(slot_addr as *mut c_void, 8, 0x04, &mut old_prot) };
    if ok == 0 {
        super::log(&format!("hook {name}: VirtualProtect failed"));
        return false;
    }
    unsafe {
        std::ptr::write_volatile(slot_addr as *mut usize, new_fn);
        sys::VirtualProtect(slot_addr as *mut c_void, 8, old_prot, &mut old_prot);
    }
    super::log(&format!("hook {name}: vtable[{slot}] patched ({cur:#x} -> {new_fn:#x})"));
    true
}

/// Inline-hook a function stealing `expected.len()` bytes (5..=8, zero RIP-relative insns).
pub(crate) fn hook_inline_n(
    name: &str,
    target: usize,
    expected: &[u8],
    new_fn: usize,
    orig_store: &AtomicUsize,
    cave_cursor: &mut usize,
) -> bool {
    let n = expected.len();
    assert!((5..=8).contains(&n));
    let Some(cur) = sys::peek(target, 8) else {
        super::log(&format!("hook {name}: unreadable target {target:#x}"));
        return false;
    };
    if &cur[..n] != expected {
        super::log(&format!("hook {name}: prologue mismatch at {target:#x}: {:02x?}", &cur[..n]));
        return false;
    }
    let cave_end = CAVE_END.load(Ordering::Relaxed);
    if cave_end != 0 && *cave_cursor + 64 > cave_end {
        super::log(&format!(
            "hook {name}: trampoline cave exhausted ({:#x} + 64 > {cave_end:#x})",
            *cave_cursor
        ));
        return false;
    }
    let tramp = *cave_cursor;
    *cave_cursor += 32;
    let mut tbuf = [0u8; 24];
    tbuf[..n].copy_from_slice(expected);
    tbuf[n..n + 6].copy_from_slice(&[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
    tbuf[n + 6..n + 14].copy_from_slice(&((target + n) as u64).to_le_bytes());
    unsafe {
        std::ptr::copy_nonoverlapping(tbuf.as_ptr(), tramp as *mut u8, n + 14);
    }
    orig_store.store(tramp, Ordering::SeqCst);

    let stub = *cave_cursor;
    *cave_cursor += 32;
    let mut sbuf = [0u8; 14];
    sbuf[0..6].copy_from_slice(&[0xff, 0x25, 0x00, 0x00, 0x00, 0x00]);
    sbuf[6..14].copy_from_slice(&(new_fn as u64).to_le_bytes());
    unsafe {
        std::ptr::copy_nonoverlapping(sbuf.as_ptr(), stub as *mut u8, 14);
    }

    let rel = (stub as isize) - ((target + 5) as isize);
    if rel < i32::MIN as isize || rel > i32::MAX as isize {
        super::log(&format!("hook {name}: stub out of rel32 range ({rel:#x})"));
        return false;
    }
    let mut patch = [0u8; 8];
    patch.copy_from_slice(&cur[..8]);
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
    for b in &mut patch[5..n] {
        *b = 0x90;
    }

    let mut old_prot = 0u32;
    let ok = unsafe { sys::VirtualProtect(target as *mut c_void, 8, 0x40, &mut old_prot) };
    if ok == 0 {
        super::log(&format!("hook {name}: VirtualProtect failed"));
        return false;
    }
    unsafe {
        std::ptr::write_volatile(target as *mut u64, u64::from_le_bytes(patch));
        sys::VirtualProtect(target as *mut c_void, 8, old_prot, &mut old_prot);
        sys::FlushInstructionCache(sys::GetCurrentProcess(), target as *const c_void, 8);
    }
    super::log(&format!(
        "hook {name}: inline patched {target:#x} ({n}B) -> stub {stub:#x} (tramp {tramp:#x})"
    ));
    true
}

pub fn install_at(base: usize) {
    GAME_BASE.store(base, Ordering::SeqCst);
    let Some(cave) = alloc_near(base, 0x2000) else {
        super::log("hook: alloc_near failed, aborting PengVIn menu hooks");
        return;
    };
    CAVE_END.store(cave + 0x2000, Ordering::Release);
    super::log(&format!(
        "hook: allocated RWX trampoline page at {cave:#x} (delta={:+#x})",
        cave as isize - base as isize
    ));
    let mut cursor = cave;

    hook_inline_n(
        "fwuiText::ApplyText",
        base + FN_FWUI_APPLY_TEXT_RVA,
        &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28],
        hk_apply_text as *const () as usize,
        &ORIG_APPLY_TEXT,
        &mut cursor,
    );

    if !hook_inline_n(
        "Minimap Zoom",
        base + FN_MINIMAP_ZOOM_RVA,
        &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
        hk_minimap_zoom as *const () as usize,
        &ORIG_MINIMAP_ZOOM,
        &mut cursor,
    ) {
        ORIG_MINIMAP_ZOOM.store(0, Ordering::Release);
    }

    super::menu::install(base, &mut cursor);
}
