#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::hook::{hook_vtable_slot, read32, read64};
use super::icon_data::{OUTLINE_POLY, SOLID_POLY, STROKE_MITER_LIMIT, VIEWBOX_H, VIEWBOX_W};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub const VT_FWUI_IMAGE_RVA: usize = 0x619dba0;
const SLOT_IMAGE_UPDATE_DISP: usize = 31; // +0xf8
const FN_IMAGE_UPDATE_DISP_RVA: usize = 0x22caa20;

const FN_BASE_UPDATE_DISP_RVA: usize = 0x0591980;
const FN_GET_LAYOUT_SIZE_RVA: usize = 0x0593e30;
const FN_DISP_IS_VALID_RVA: usize = 0x530d6f0;

const GLOBAL_SF_HEAP_RVA: usize = 0xabcc310;
const VT_SHAPE_DATA_FLOAT_RVA: usize = 0x663ef50;
const FN_ARRAY_RESIZE_FILL_RVA: usize = 0x025ea80;
const FN_ARRAY_RESIZE_STROKE_RVA: usize = 0x16d6920;
const FN_SHAPE_START_PATH_RVA: usize = 0x059a140;
const FN_SHAPE_MOVE_TO_RVA: usize = 0x059adf0;
const FN_SHAPE_LINE_TO_RVA: usize = 0x0598eb0;
const FN_SET_SHAPE_DATA_RVA: usize = 0x0598d50;

const TWIPS_PER_PX: f32 = 20.0;
const STROKE_JOIN_MITER: u32 = 0x20;

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_IMAGE_UPDATE_DISP: AtomicUsize = AtomicUsize::new(0);

static PENGVIN_ICON_UNFOCUSED: AtomicUsize = AtomicUsize::new(0);
static PENGVIN_ICON_FOCUSED: AtomicUsize = AtomicUsize::new(0);
static DRAWN_DISP_UNFOCUSED: AtomicUsize = AtomicUsize::new(0);
static DRAWN_DISP_FOCUSED: AtomicUsize = AtomicUsize::new(0);

static EXIT_ICON_UNFOCUSED: AtomicUsize = AtomicUsize::new(0);
static EXIT_ICON_FOCUSED: AtomicUsize = AtomicUsize::new(0);
static DRAWN_EXIT_DISP_UNFOCUSED: AtomicUsize = AtomicUsize::new(0);
static DRAWN_EXIT_DISP_FOCUSED: AtomicUsize = AtomicUsize::new(0);

static STYLE_GEN: AtomicU32 = AtomicU32::new(1);
static DRAWN_GEN_UNFOCUSED: AtomicU32 = AtomicU32::new(0);
static DRAWN_GEN_FOCUSED: AtomicU32 = AtomicU32::new(0);

pub fn set_icon_nodes(unfocused: usize, focused: usize) {
    PENGVIN_ICON_UNFOCUSED.store(unfocused, Ordering::Release);
    PENGVIN_ICON_FOCUSED.store(focused, Ordering::Release);
    DRAWN_DISP_UNFOCUSED.store(0, Ordering::Release);
    DRAWN_DISP_FOCUSED.store(0, Ordering::Release);
    DRAWN_GEN_UNFOCUSED.store(0, Ordering::Release);
    DRAWN_GEN_FOCUSED.store(0, Ordering::Release);
}

pub fn set_exit_icon_nodes(unfocused: usize, focused: usize) {
    EXIT_ICON_UNFOCUSED.store(unfocused, Ordering::Release);
    EXIT_ICON_FOCUSED.store(focused, Ordering::Release);
    DRAWN_EXIT_DISP_UNFOCUSED.store(0, Ordering::Release);
    DRAWN_EXIT_DISP_FOCUSED.store(0, Ordering::Release);
}

pub fn mark_style_dirty() {
    STYLE_GEN.fetch_add(1, Ordering::SeqCst);
}

pub fn icon_nodes() -> (usize, usize) {
    (
        PENGVIN_ICON_UNFOCUSED.load(Ordering::Relaxed),
        PENGVIN_ICON_FOCUSED.load(Ordering::Relaxed),
    )
}

unsafe fn build_pengvin_shape(base: usize, w_px: f32, h_px: f32, focused: bool) -> usize {
    let heap = match read64(base + GLOBAL_SF_HEAP_RVA) {
        Some(h) if h > 0x10000 => h,
        _ => return 0,
    };
    let heap_vt = match read64(heap) {
        Some(v) if v > 0x10000 => v,
        _ => return 0,
    };
    let alloc_addr = match read64(heap_vt + 0x50) {
        Some(f) if f > 0x10000 => f,
        _ => return 0,
    };
    let realloc_addr = match read64(heap_vt + 0x58) {
        Some(f) if f > 0x10000 => f,
        _ => return 0,
    };
    let heap_alloc: extern "win64" fn(usize, usize, usize) -> usize = unsafe { std::mem::transmute(alloc_addr) };
    let heap_realloc: extern "win64" fn(usize, usize, usize) -> usize = unsafe { std::mem::transmute(realloc_addr) };

    let shape = heap_alloc(heap, 0x80, 0);
    if shape == 0 {
        return 0;
    }
    unsafe {
        std::ptr::write_bytes(shape as *mut u8, 0, 0x80);
        std::ptr::write_volatile(shape as *mut usize, base + VT_SHAPE_DATA_FLOAT_RVA);
        std::ptr::write_volatile((shape + 0x08) as *mut u32, 1);
        std::ptr::write_volatile((shape + 0x48) as *mut usize, shape + 0x68);
    }

    let size_mul = config::icon_size_scale(config::icon_size_preset());
    let alpha = ((config::icon_opacity() * 255.0).round() as u32).clamp(0x20, 0xff);
    let use_solid = focused || config::solid_unfocused_icon();
    let argb = if focused {
        alpha << 24
    } else {
        (alpha << 24) | config::icon_color_rgb(config::icon_color())
    };
    let stroke_w = config::icon_stroke_width();

    let sx = w_px / VIEWBOX_W;
    let sy = h_px / VIEWBOX_H;
    let scale = sx.min(sy) * size_mul;
    let ox = (w_px - VIEWBOX_W * scale) * 0.5;
    let oy = (h_px - VIEWBOX_H * scale) * 0.5;

    if use_solid {
        let resize_fill: extern "win64" fn(usize, usize, usize) =
            unsafe { std::mem::transmute(base + FN_ARRAY_RESIZE_FILL_RVA) };
        resize_fill(shape + 0x18, shape + 0x18, 1);
        let fill_data = read64(shape + 0x18).unwrap_or(0);
        if fill_data != 0 {
            unsafe {
                std::ptr::write_volatile(fill_data as *mut u32, argb);
                std::ptr::write_volatile((fill_data + 0x08) as *mut usize, 0);
            }
        }
    } else {
        let resize_stroke: extern "win64" fn(usize, usize, usize) =
            unsafe { std::mem::transmute(base + FN_ARRAY_RESIZE_STROKE_RVA) };
        resize_stroke(shape + 0x30, shape + 0x30, 1);
        let stroke_data = read64(shape + 0x30).unwrap_or(0);
        if stroke_data != 0 {
            let stroke_twips = (stroke_w * scale).max(1.0) * TWIPS_PER_PX;
            unsafe {
                std::ptr::write_volatile(stroke_data as *mut f32, stroke_twips);
                std::ptr::write_volatile((stroke_data + 0x04) as *mut f32, 1.0_f32);
                std::ptr::write_volatile((stroke_data + 0x08) as *mut u32, STROKE_JOIN_MITER);
                std::ptr::write_volatile((stroke_data + 0x0c) as *mut f32, STROKE_MITER_LIMIT);
                std::ptr::write_volatile((stroke_data + 0x10) as *mut u32, argb);
                std::ptr::write_volatile((stroke_data + 0x18) as *mut usize, 0);
                std::ptr::write_volatile((stroke_data + 0x20) as *mut usize, 0);
            }
        }
    }

    let start_path: extern "win64" fn(usize, u32, u32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_START_PATH_RVA) };
    let move_to: extern "win64" fn(usize, f32, f32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_MOVE_TO_RVA) };
    let line_to: extern "win64" fn(usize, f32, f32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_LINE_TO_RVA) };

    if use_solid {
        start_path(shape, 1, 0);
    } else {
        start_path(shape, 0, 1);
    }

    let poly = if use_solid { SOLID_POLY } else { OUTLINE_POLY };
    if let Some(&(x0, y0)) = poly.first() {
        let tx0 = (ox + x0 * scale) * TWIPS_PER_PX;
        let ty0 = (oy + y0 * scale) * TWIPS_PER_PX;
        move_to(shape, tx0, ty0);
        for &(x, y) in &poly[1..] {
            line_to(shape, (ox + x * scale) * TWIPS_PER_PX, (oy + y * scale) * TWIPS_PER_PX);
        }
        line_to(shape, tx0, ty0);
    }

    let arr_ptr = shape + 0x68;
    let mut data_ptr = read64(arr_ptr).unwrap_or(0);
    let size = read64(arr_ptr + 0x08).unwrap_or(0);
    let cap = read64(arr_ptr + 0x10).unwrap_or(0);
    let new_size = size + 1;
    if cap < new_size {
        let mut new_cap = new_size + (new_size >> 2);
        new_cap = (new_cap + 3) & !3;
        data_ptr = if data_ptr != 0 {
            heap_realloc(heap, data_ptr, new_cap)
        } else {
            heap_alloc(heap, new_cap, 0)
        };
        if data_ptr == 0 {
            return 0;
        }
        unsafe {
            std::ptr::write_volatile(arr_ptr as *mut usize, data_ptr);
            std::ptr::write_volatile((arr_ptr + 0x10) as *mut usize, new_cap);
        }
    }
    unsafe {
        std::ptr::write_volatile((arr_ptr + 0x08) as *mut usize, new_size);
        std::ptr::write_volatile((data_ptr + size) as *mut u8, 6u8);
        std::ptr::write_volatile((shape + 0x10) as *mut u32, 5u32);
    }

    shape
}

unsafe fn draw_icon_on_disp(base: usize, node: usize, disp: usize, focused: bool, style_gen: u32) {
    let get_sz: extern "win64" fn(usize) -> *const [f32; 2] =
        unsafe { std::mem::transmute(base + FN_GET_LAYOUT_SIZE_RVA) };
    let sz_ptr = get_sz(node);
    let (w, h) = if !sz_ptr.is_null() {
        let s = unsafe { *sz_ptr };
        (s[0], s[1])
    } else {
        (64.0, 64.0)
    };
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let shape = unsafe { build_pengvin_shape(base, w, h, focused) };
    if shape == 0 {
        return;
    }
    let set_shape: extern "win64" fn(usize, usize) =
        unsafe { std::mem::transmute(base + FN_SET_SHAPE_DATA_RVA) };
    set_shape(disp, shape);

    let disp_slot = if focused { &DRAWN_DISP_FOCUSED } else { &DRAWN_DISP_UNFOCUSED };
    let gen_slot = if focused { &DRAWN_GEN_FOCUSED } else { &DRAWN_GEN_UNFOCUSED };
    let prev_disp = disp_slot.swap(disp, Ordering::Release);
    let prev_gen = gen_slot.swap(style_gen, Ordering::Release);
    if prev_disp != disp || prev_gen != style_gen {
        super::log(&format!(
            "icon: drew PengVIn {} vector shape on node={node:#x} disp={disp:#x} size={w:.1}x{h:.1} gen={style_gen}",
            if focused { "focused" } else { "unfocused" },
        ));
    }
}

unsafe fn build_exit_shape(base: usize, w_px: f32, h_px: f32, focused: bool) -> usize {
    let heap = match read64(base + GLOBAL_SF_HEAP_RVA) {
        Some(h) if h > 0x10000 => h,
        _ => return 0,
    };
    let heap_vt = match read64(heap) {
        Some(v) if v > 0x10000 => v,
        _ => return 0,
    };
    let alloc_addr = match read64(heap_vt + 0x50) {
        Some(f) if f > 0x10000 => f,
        _ => return 0,
    };
    let realloc_addr = match read64(heap_vt + 0x58) {
        Some(f) if f > 0x10000 => f,
        _ => return 0,
    };
    let heap_alloc: extern "win64" fn(usize, usize, usize) -> usize = unsafe { std::mem::transmute(alloc_addr) };
    let heap_realloc: extern "win64" fn(usize, usize, usize) -> usize = unsafe { std::mem::transmute(realloc_addr) };

    let shape = heap_alloc(heap, 0x80, 0);
    if shape == 0 {
        return 0;
    }
    unsafe {
        std::ptr::write_bytes(shape as *mut u8, 0, 0x80);
        std::ptr::write_volatile(shape as *mut usize, base + VT_SHAPE_DATA_FLOAT_RVA);
        std::ptr::write_volatile((shape + 0x08) as *mut u32, 1);
        std::ptr::write_volatile((shape + 0x48) as *mut usize, shape + 0x68);
    }

    let argb: u32 = if focused { 0xFF_000000 } else { 0xFF_FFFFFF };
    let dim = w_px.min(h_px);
    let scale = (dim * 0.78) / 24.0;
    let ox = (w_px - 24.0 * scale) * 0.5;
    let oy = (h_px - 24.0 * scale) * 0.5;

    let resize_fill: extern "win64" fn(usize, usize, usize) =
        unsafe { std::mem::transmute(base + FN_ARRAY_RESIZE_FILL_RVA) };
    resize_fill(shape + 0x18, shape + 0x18, 1);
    let fill_data = read64(shape + 0x18).unwrap_or(0);
    if fill_data != 0 {
        unsafe {
            std::ptr::write_volatile(fill_data as *mut u32, argb);
            std::ptr::write_volatile((fill_data + 0x08) as *mut usize, 0);
        }
    }

    let start_path: extern "win64" fn(usize, u32, u32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_START_PATH_RVA) };
    let move_to: extern "win64" fn(usize, f32, f32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_MOVE_TO_RVA) };
    let line_to: extern "win64" fn(usize, f32, f32) =
        unsafe { std::mem::transmute(base + FN_SHAPE_LINE_TO_RVA) };

    // Zero-width bridge between door frame and arrow: zero fill area, renders invisibly.
    let pt = |x: f32, y: f32| -> (f32, f32) {
        ((ox + (24.0 - x) * scale) * TWIPS_PER_PX, (oy + y * scale) * TWIPS_PER_PX)
    };

    let poly: &[(f32, f32)] = &[
        (15.0, 7.6),
        (15.0, 3.0),
        (3.0, 3.0),
        (3.0, 21.0),
        (15.0, 21.0),
        (15.0, 16.4),
        (13.0, 16.4),
        (13.0, 19.0),
        (5.0, 19.0),
        (5.0, 12.0),
        (10.0, 12.0),
        (10.0, 13.0),
        (18.6, 13.0),
        (16.8, 14.8),
        (18.2, 16.2),
        (22.2, 12.0),
        (18.2, 7.8),
        (16.8, 9.2),
        (18.6, 11.0),
        (10.0, 11.0),
        (10.0, 12.0),
        (5.0, 12.0),
        (5.0, 5.0),
        (13.0, 5.0),
        (13.0, 7.6),
    ];

    start_path(shape, 1, 0);
    let (x0, y0) = pt(poly[0].0, poly[0].1);
    move_to(shape, x0, y0);
    for &(x, y) in &poly[1..] {
        let (px, py) = pt(x, y);
        line_to(shape, px, py);
    }
    line_to(shape, x0, y0);

    let arr_ptr = shape + 0x68;
    let mut data_ptr = read64(arr_ptr).unwrap_or(0);
    let size = read64(arr_ptr + 0x08).unwrap_or(0);
    let cap = read64(arr_ptr + 0x10).unwrap_or(0);
    let new_size = size + 1;
    if cap < new_size {
        let mut new_cap = new_size + (new_size >> 2);
        new_cap = (new_cap + 3) & !3;
        data_ptr = if data_ptr != 0 {
            heap_realloc(heap, data_ptr, new_cap)
        } else {
            heap_alloc(heap, new_cap, 0)
        };
        if data_ptr == 0 {
            return 0;
        }
        unsafe {
            std::ptr::write_volatile(arr_ptr as *mut usize, data_ptr);
            std::ptr::write_volatile((arr_ptr + 0x10) as *mut usize, new_cap);
        }
    }
    unsafe {
        std::ptr::write_volatile((arr_ptr + 0x08) as *mut usize, new_size);
        std::ptr::write_volatile((data_ptr + size) as *mut u8, 6u8);
        std::ptr::write_volatile((shape + 0x10) as *mut u32, 5u32);
    }
    shape
}

unsafe extern "win64" fn hk_image_update_disp(node: usize, disp: usize, dirty: usize) {
    let unfoc = PENGVIN_ICON_UNFOCUSED.load(Ordering::Acquire);
    let foc = PENGVIN_ICON_FOCUSED.load(Ordering::Acquire);
    let exit_unfoc = EXIT_ICON_UNFOCUSED.load(Ordering::Acquire);
    let exit_foc = EXIT_ICON_FOCUSED.load(Ordering::Acquire);

    if node != 0 && (node == unfoc || node == foc) {
        let base = GAME_BASE.load(Ordering::Relaxed);
        let focused = node == foc;

        let base_upd: extern "win64" fn(usize, usize, usize) =
            unsafe { std::mem::transmute(base + FN_BASE_UPDATE_DISP_RVA) };
        base_upd(node, disp, dirty);

        let disp_valid: extern "win64" fn(usize) -> u8 =
            unsafe { std::mem::transmute(base + FN_DISP_IS_VALID_RVA) };
        if disp != 0 && disp_valid(disp) != 0 {
            let disp_slot = if focused { &DRAWN_DISP_FOCUSED } else { &DRAWN_DISP_UNFOCUSED };
            let gen_slot = if focused { &DRAWN_GEN_FOCUSED } else { &DRAWN_GEN_UNFOCUSED };
            let style_gen = STYLE_GEN.load(Ordering::Acquire);
            let flags14d = (read32(node + 0x14c).unwrap_or(0) >> 8) & 0xff;
            if disp_slot.load(Ordering::Acquire) != disp
                || gen_slot.load(Ordering::Acquire) != style_gen
                || (flags14d & 6) != 0
            {
                unsafe {
                    draw_icon_on_disp(base, node, disp, focused, style_gen);
                }
            }
        }
        return;
    }

    if node != 0 && (node == exit_unfoc || node == exit_foc) {
        let base = GAME_BASE.load(Ordering::Relaxed);
        let focused = node == exit_foc;

        let base_upd: extern "win64" fn(usize, usize, usize) =
            unsafe { std::mem::transmute(base + FN_BASE_UPDATE_DISP_RVA) };
        base_upd(node, disp, dirty);

        let disp_valid: extern "win64" fn(usize) -> u8 =
            unsafe { std::mem::transmute(base + FN_DISP_IS_VALID_RVA) };
        if disp != 0 && disp_valid(disp) != 0 {
            let disp_slot = if focused { &DRAWN_EXIT_DISP_FOCUSED } else { &DRAWN_EXIT_DISP_UNFOCUSED };
            let flags14d = (read32(node + 0x14c).unwrap_or(0) >> 8) & 0xff;
            if disp_slot.load(Ordering::Acquire) != disp || (flags14d & 6) != 0 {
                let get_sz: extern "win64" fn(usize) -> *const [f32; 2] =
                    unsafe { std::mem::transmute(base + FN_GET_LAYOUT_SIZE_RVA) };
                let sz_ptr = get_sz(node);
                let (w, h) = if !sz_ptr.is_null() {
                    let s = unsafe { *sz_ptr };
                    (s[0], s[1])
                } else {
                    (64.0, 64.0)
                };
                if w > 1.0 && h > 1.0 {
                    let shape = unsafe { build_exit_shape(base, w, h, focused) };
                    if shape != 0 {
                        let set_shape: extern "win64" fn(usize, usize) =
                            unsafe { std::mem::transmute(base + FN_SET_SHAPE_DATA_RVA) };
                        set_shape(disp, shape);
                        disp_slot.store(disp, Ordering::Release);
                    }
                }
            }
        }
        return;
    }

    let orig: extern "win64" fn(usize, usize, usize) =
        unsafe { std::mem::transmute(ORIG_IMAGE_UPDATE_DISP.load(Ordering::Acquire)) };
    orig(node, disp, dirty);
}

pub fn install(base: usize) {
    GAME_BASE.store(base, Ordering::SeqCst);
    hook_vtable_slot(
        "fwuiImage::UpdateDisplayObject",
        base + VT_FWUI_IMAGE_RVA,
        SLOT_IMAGE_UPDATE_DISP,
        base + FN_IMAGE_UPDATE_DISP_RVA,
        hk_image_update_disp as *const () as usize,
        &ORIG_IMAGE_UPDATE_DISP,
    );
}
