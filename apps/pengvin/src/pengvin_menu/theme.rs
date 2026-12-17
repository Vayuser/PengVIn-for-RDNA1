//! - `fwuiObjectBase::UpdateColor` passes a `Color32` in **`0xAABBGGRR`** layout (`R` = bits 0..7,
//!   `G` = bits 8..15, `B` = bits 16..23, `A` = bits 24..31).
//! - Scaleform's `Cxform` at `0xeaa66d` applies RGB as a **SUBTRACTIVE offset**:
//!   `out_rgb = clamp(pixel_rgb + (byte_rgb / 255.0 - 1.0), 0.0, 1.0)` (with `Rm = Gm = Bm = 1.0`).
#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::hook::{hook_inline_n, read32, read64, rva_if_image};
use super::sys;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use pengvin_probe::Mutex;

const FN_UPDATE_COLOR_RVA: usize = 0x591a10;
const FN_COMPUTE_COLOR_RVA: usize = 0x591a70;
const FN_APPLY_COLOR_DISP_RVA: usize = 0x591a40;
const FN_GET_LAYOUT_SIZE_RVA: usize = 0x593e30;

const VT_BG_RECT_RVA: usize = 0x61a0f90;
const VT_FWUI_IMAGE_RVA: usize = 0x619dba0;
const VT_FWUI_TEXT_RVA: usize = 0x61a2c90;

const SETTINGS_APP_HASH: u32 = 0x2e95ba1e;
/// Verified exact node IDs on Settings page (`0xea8761742e95ba1e`):
/// - `0x914c47bc2e95ba1e`: 3840x2160 purple gradient background rect (`vt=0x61a0f90`)
/// - `0xd81638a12e95ba1e`: 1920x1080 palm tree silhouette `fwuiImage` (`vt=0x619dba0`)
const SETTINGS_BG_GRADIENT_ID: u64 = 0x914c47bc_2e95ba1e;
const SETTINGS_BG_PALMS_ID: u64 = 0xd81638a1_2e95ba1e;

/// Verified subtractive `Cxform` dark crimson filter in **`0xAABBGGRR`** layout:
/// `R = 0xD6` (`-0.16`), `G = 0xC9` (`-0.21`), `B = 0x9E` (`-0.38`), `A = 0xFF`.
const PENGVIN_BG_RED_FILTER_ABGR: u32 = 0xFF_9E_C9_D6;

/// Subtractive `Cxform` for the baked Vice City pink toggles and slider fills (`0xAABBGGRR`: R `0xEE`, G `0xA8`, B `0x7A`).
const PENGVIN_ACCENT_RED_CXFORM_ABGR: u32 = 0xFF_7A_A8_EE;

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_COLOR: AtomicUsize = AtomicUsize::new(0);
static TINT_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOGGED_BG_COUNT: AtomicU32 = AtomicU32::new(0);
static LOGGED_ACCENT_COUNT: AtomicU32 = AtomicU32::new(0);
static LOGGED_SLIDER_TREE: AtomicBool = AtomicBool::new(false);

static BG_NODES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static SLIDER_CONTAINERS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn dirty_tracked_nodes() {
    let nodes: Vec<(usize, usize)> = match BG_NODES.lock() {
        Ok(list) => list.clone(),
        Err(_) => return,
    };
    for (node, vt_rva) in nodes {
        if sys::peek(node, 0x158).is_none() {
            continue;
        }
        if read64(node).and_then(rva_if_image) != Some(vt_rva) {
            continue;
        }
        unsafe {
            let flags_ptr = (node + 0x14c) as *mut u32;
            let cur = std::ptr::read_volatile(flags_ptr);
            std::ptr::write_volatile(flags_ptr, cur | 0x10);
        }
    }
}

pub fn on_pause_attached() {
    LOGGED_BG_COUNT.store(0, Ordering::Relaxed);
    if let Ok(mut list) = BG_NODES.lock() {
        list.clear();
    }
}

pub fn on_settings_exit() {
    TINT_ACTIVE.store(false, Ordering::SeqCst);
    dirty_tracked_nodes();
    if let Ok(mut list) = BG_NODES.lock() {
        list.clear();
        list.shrink_to_fit();
    }
    if let Ok(mut sc) = SLIDER_CONTAINERS.lock() {
        sc.clear();
        sc.shrink_to_fit();
    }
}

pub fn sync_background_tint(pengvin_page_active: bool) {
    let want = pengvin_page_active && config::red_background_tint();
    TINT_ACTIVE.store(want, Ordering::SeqCst);
    dirty_tracked_nodes();
}

fn node_layout_size(base: usize, node: usize) -> Option<(f32, f32)> {
    let get_sz: extern "win64" fn(usize) -> *const [f32; 2] =
        unsafe { std::mem::transmute(base + FN_GET_LAYOUT_SIZE_RVA) };
    let sz_ptr = get_sz(node);
    if sz_ptr.is_null() {
        return None;
    }
    let sz = unsafe { *sz_ptr };
    Some((sz[0], sz[1]))
}

fn track_node(node: usize, vt_rva: usize) {
    if let Ok(mut list) = BG_NODES.lock()
        && !list.iter().any(|e| e.0 == node) {
            if list.len() >= 16 {
                list.remove(0);
            }
            list.push((node, vt_rva));
        }
}

fn classify_settings_bg_or_palms(base: usize, node: usize) -> Option<(usize, f32, f32)> {
    if node < 0x10000 {
        return None;
    }
    let vt_rva = read64(node).and_then(rva_if_image)?;
    if vt_rva != VT_BG_RECT_RVA && vt_rva != VT_FWUI_IMAGE_RVA {
        return None;
    }
    let id = read64(node + 0x80).unwrap_or(0) as u64;

    if id == SETTINGS_BG_GRADIENT_ID || id == SETTINGS_BG_PALMS_ID {
        let (w, h) = node_layout_size(base, node).unwrap_or((0.0, 0.0));
        return Some((vt_rva, w, h));
    }

    let (w, h) = node_layout_size(base, node)?;
    if ((id as u32) == SETTINGS_APP_HASH || TINT_ACTIVE.load(Ordering::Relaxed)) && w >= 1600.0 && h >= 900.0 {
        return Some((vt_rva, w, h));
    }
    None
}

unsafe extern "win64" fn hk_update_color(node: usize, disp: usize) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base != 0 && disp > 0x10000 {
        if let Some((vt_rva, w, h)) = classify_settings_bg_or_palms(base, node) {
            let compute: extern "win64" fn(usize, *mut u32) =
                unsafe { std::mem::transmute(base + FN_COMPUTE_COLOR_RVA) };
            let apply_color: extern "win64" fn(usize, u32) =
                unsafe { std::mem::transmute(base + FN_APPLY_COLOR_DISP_RVA) };

            let mut orig_color: u32 = 0xFFFF_FFFF;
            compute(node, &mut orig_color);

            // Never tint pure-black column masks (`0xff000000`)
            if (orig_color & 0x00FF_FFFF) != 0 {
                track_node(node, vt_rva);
                let tint = TINT_ACTIVE.load(Ordering::Acquire);
                let final_color = if tint {
                    (orig_color & 0xFF00_0000) | (PENGVIN_BG_RED_FILTER_ABGR & 0x00FF_FFFF)
                } else {
                    orig_color
                };
                if LOGGED_BG_COUNT.load(Ordering::Relaxed) < 12 && LOGGED_BG_COUNT.fetch_add(1, Ordering::Relaxed) < 12 {
                    super::log(&format!(
                        "theme: bg/palm node={node:#x} vt={vt_rva:#x} size={w:.0}x{h:.0} orig={orig_color:#010x} -> {final_color:#010x} (tint={tint})"
                    ));
                }
                apply_color(disp, final_color);
                return;
            }
            apply_color(disp, orig_color);
            return;
        }

        // Remaps baked pink toggle pills (`124x60`) and slider fills/thumbs; focus bars (`1874x137`) and dividers (`1874x3`) stay untouched.
        if TINT_ACTIVE.load(Ordering::Acquire) {
            let vt_rva = read64(node).and_then(rva_if_image).unwrap_or(0);
            if vt_rva != VT_FWUI_TEXT_RVA {
                let (w, h) = node_layout_size(base, node).unwrap_or((0.0, 0.0));
                let compute: extern "win64" fn(usize, *mut u32) =
                    unsafe { std::mem::transmute(base + FN_COMPUTE_COLOR_RVA) };
                let mut orig_color: u32 = 0xFFFF_FFFF;
                compute(node, &mut orig_color);

                let is_slider_track = (340.0..=380.0).contains(&w)
                    && (18.0..=30.0).contains(&h)
                    && (orig_color >> 24) < 0xC0;
                if is_slider_track {
                    let parent = read64(node + 0x70).unwrap_or(0);
                    if let Ok(mut sc) = SLIDER_CONTAINERS.lock() {
                        for c in [node, parent] {
                            if c > 0x10000 && !sc.contains(&c) {
                                if sc.len() >= 32 {
                                    sc.remove(0);
                                }
                                sc.push(c);
                            }
                        }
                    }
                    if !LOGGED_SLIDER_TREE.load(Ordering::Acquire) && !LOGGED_SLIDER_TREE.swap(true, Ordering::AcqRel) {
                        let p_vt = read64(parent).and_then(rva_if_image).unwrap_or(0);
                        let (pw, ph) = node_layout_size(base, parent).unwrap_or((0.0, 0.0));
                        let p_nch = read32(parent + 0x16c).unwrap_or(0);
                        let n_nch = read32(node + 0x16c).unwrap_or(0);
                        super::log(&format!(
                            "theme: slider_track node={node:#x} vt={vt_rva:#x} size={w:.0}x{h:.0} orig={orig_color:#010x} nch={n_nch} | parent={parent:#x} vt={p_vt:#x} size={pw:.0}x{ph:.0} nch={p_nch}"
                        ));
                        for (tag, cont) in [("track_ch", node), ("parent_ch", parent)] {
                            let cnt = read32(cont + 0x16c).unwrap_or(0).min(12) as usize;
                            let arr = read64(cont + 0x170).unwrap_or(0);
                            if arr > 0x10000 {
                                for i in 0..cnt {
                                    if let Some(ch) = read64(arr + i * 8) {
                                        let cvt = read64(ch).and_then(rva_if_image).unwrap_or(0);
                                        let cid = read64(ch + 0x80).unwrap_or(0) as u64;
                                        let (cw, chh) = node_layout_size(base, ch).unwrap_or((0.0, 0.0));
                                        let mut cc: u32 = 0xFFFF_FFFF;
                                        compute(ch, &mut cc);
                                        super::log(&format!(
                                            "theme:   {tag}[{i}] ch={ch:#x} id={cid:#018x} vt={cvt:#x} size={cw:.0}x{chh:.0} orig={cc:#010x}"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }

                let p1 = read64(node + 0x70).unwrap_or(0);
                let p2 = if p1 > 0x10000 { read64(p1 + 0x70).unwrap_or(0) } else { 0 };
                let in_slider = !is_slider_track
                    && SLIDER_CONTAINERS
                        .lock()
                        .map(|sc| sc.contains(&p1) || sc.contains(&p2))
                        .unwrap_or(false);

                let is_toggle_pill = vt_rva == VT_BG_RECT_RVA
                    && (110.0..=138.0).contains(&w)
                    && (50.0..=70.0).contains(&h)
                    && orig_color == 0xFFFF_FFFF;
                let is_slider_part = in_slider
                    && w <= 375.0
                    && h <= 64.0
                    && (orig_color & 0x00FF_FFFF) != 0;
                // Restricted to `VT_BG_RECT_RVA`: `vt=0x6310470` (`1368x4` description container) would tint the description text.
                let is_desc_underline = vt_rva == VT_BG_RECT_RVA
                    && (400.0..=1500.0).contains(&w)
                    && (1.0..=12.0).contains(&h)
                    && (orig_color & 0x00FF_FFFF) != 0;
                let r = (orig_color & 0xFF) as i32;
                let g = ((orig_color >> 8) & 0xFF) as i32;
                let b = ((orig_color >> 16) & 0xFF) as i32;
                let is_direct_pink = r >= 150 && b >= 70 && r > g + 25 && b > g + 10;

                if is_toggle_pill || is_slider_part || is_desc_underline || is_direct_pink {
                    let apply_color: extern "win64" fn(usize, u32) =
                        unsafe { std::mem::transmute(base + FN_APPLY_COLOR_DISP_RVA) };
                    let final_color = if is_direct_pink {
                        (orig_color & 0xFF00_0000) | 0x00_2E_26_D4
                    } else {
                        (orig_color & 0xFF00_0000) | (PENGVIN_ACCENT_RED_CXFORM_ABGR & 0x00FF_FFFF)
                    };
                    if LOGGED_ACCENT_COUNT.load(Ordering::Relaxed) < 16 && LOGGED_ACCENT_COUNT.fetch_add(1, Ordering::Relaxed) < 16 {
                        super::log(&format!(
                            "theme: accent pink->red node={node:#x} vt={vt_rva:#x} size={w:.0}x{h:.0} orig={orig_color:#010x} -> {final_color:#010x} (toggle={is_toggle_pill} slider={is_slider_part} line={is_desc_underline} pink={is_direct_pink})"
                        ));
                    }
                    apply_color(disp, final_color);
                    return;
                }
            }
        }
    }

    let orig: extern "win64" fn(usize, usize) =
        unsafe { std::mem::transmute(ORIG_UPDATE_COLOR.load(Ordering::Acquire)) };
    orig(node, disp);
}

pub fn install(base: usize, cave_cursor: &mut usize) {
    GAME_BASE.store(base, Ordering::SeqCst);
    hook_inline_n(
        "fwuiObjectBase::UpdateColor",
        base + FN_UPDATE_COLOR_RVA,
        &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28],
        hk_update_color as *const () as usize,
        &ORIG_UPDATE_COLOR,
        cave_cursor,
    );
}
