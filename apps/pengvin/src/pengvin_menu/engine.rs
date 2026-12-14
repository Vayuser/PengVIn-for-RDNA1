#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::hook::hook_vtable_slot;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

const VT_SETTINGS_MGR_RVA: usize = 0x6194cc0;
const SLOT_NEEDS_UPDATE: usize = 4; // +0x20
const FN_NEEDS_UPDATE_RVA: usize = 0x4f6c90;
const SLOT_SET_OFFSET: usize = 0x40;

const BLOCK_SIZE: usize = 0x6F8;
const OFF_CURRENT_BLOCK: usize = 0x848;
const OFF_PENDING_FLAG: usize = 0x2488;
const OFF_RESTART_FLAG: usize = 0x248B;

const OFF_GAMMA: usize = 0x490;
const OFF_TAA: usize = 0x4CC;
const OFF_MOTION_BLUR: usize = 0x56C;
const OFF_MOTION_BLUR_SCALE: usize = 0x574;
const OFF_OUT_WIDTH: usize = 0x654;
const OFF_OUT_HEIGHT: usize = 0x658;
const OFF_FRAME_RATE: usize = 0x660;
const OFF_SYNC_INTERVAL: usize = 0x664;

static ORIG_NEEDS_UPDATE: AtomicUsize = AtomicUsize::new(0);
static PENDING_APPLY: AtomicBool = AtomicBool::new(false);
static SEEN_BOOT_BLOCK: AtomicBool = AtomicBool::new(false);
static BOOT_OUT_W: AtomicU32 = AtomicU32::new(0);
static BOOT_OUT_H: AtomicU32 = AtomicU32::new(0);
static BOOT_FRAME_RATE: AtomicU32 = AtomicU32::new(0);
static BOOT_SYNC_INTERVAL: AtomicU32 = AtomicU32::new(1);
static RESTORE_BOOT_PACING: AtomicBool = AtomicBool::new(false);

pub fn sync_gpu_pacing() {
    if config::has_saved_frame_rate() {
        let ms = match config::frame_rate_preset() {
            0 => Some(0.0),
            1 => Some(4.167),
            2 => Some(6.944),
            3 => Some(8.333),
            4 => Some(11.111),
            5 => Some(13.333),
            6 => Some(16.667),
            7 => Some(22.222),
            _ => Some(33.333),
        };
        pengvin_gpu::frame::set_live_interval_ms(ms);
    }
    if config::has_saved_vsync() {
        pengvin_gpu::vk::swapchain::set_live_vsync(Some(config::vsync_enabled()));
    }
}

pub fn reset_gpu_pacing() {
    RESTORE_BOOT_PACING.store(true, Ordering::Release);
    pengvin_gpu::frame::set_live_interval_ms(None);
    pengvin_gpu::vk::swapchain::set_live_vsync(None);
}

/// Never writes `OFF_SCALING_MODE` or `OFF_OUT_WIDTH/HEIGHT` mid-game (unpause crashes / freezes).
pub fn mark_engine_dirty() {
    sync_gpu_pacing();
    PENDING_APPLY.store(true, Ordering::Release);
}

pub fn boot_output_size() -> (u32, u32) {
    (BOOT_OUT_W.load(Ordering::Relaxed), BOOT_OUT_H.load(Ordering::Relaxed))
}

unsafe extern "win64" fn hk_needs_update(manager: usize) -> u8 {
    if manager > 0x10000 {
        if !SEEN_BOOT_BLOCK.swap(true, Ordering::AcqRel) {
            unsafe {
                let cur = (manager + OFF_CURRENT_BLOCK) as *const u8;
                let bw = (cur.add(OFF_OUT_WIDTH) as *const u32).read_unaligned();
                let bh = (cur.add(OFF_OUT_HEIGHT) as *const u32).read_unaligned();
                let fps = (cur.add(OFF_FRAME_RATE) as *const u32).read_unaligned();
                let sync = (cur.add(OFF_SYNC_INTERVAL) as *const u32).read_unaligned();
                let taa = (cur.add(OFF_TAA) as *const u32).read_unaligned();
                let gam = (cur.add(OFF_GAMMA) as *const u32).read_unaligned();
                BOOT_OUT_W.store(bw, Ordering::Relaxed);
                BOOT_OUT_H.store(bh, Ordering::Relaxed);
                BOOT_FRAME_RATE.store(fps, Ordering::Relaxed);
                BOOT_SYNC_INTERVAL.store(sync, Ordering::Relaxed);
                super::log(&format!(
                    "engine: SettingsManager observed @{manager:#x} boot_res={bw}x{bh} fps={fps} sync={sync} taa={taa} gamma={gam}"
                ));
            }
        }

        // Flush SettingsManager::set only once PengVIn Settings has closed (or at boot): avoids hitching while cycling AA
        // and the title's "Save Settings?" modal on exit.
        if PENDING_APPLY.load(Ordering::Acquire) && !super::page::is_active() {
            let busy = unsafe {
                *((manager + OFF_PENDING_FLAG) as *const u8) != 0
                    || *((manager + OFF_RESTART_FLAG) as *const u8) != 0
            };
            if !busy {
                PENDING_APPLY.store(false, Ordering::Release);
                apply_block_now(manager);
            }
        }
    }

    let orig: extern "win64" fn(usize) -> u8 =
        unsafe { std::mem::transmute(ORIG_NEEDS_UPDATE.load(Ordering::Acquire)) };
    orig(manager)
}

fn apply_block_now(manager: usize) {
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let blk = copy.as_mut_ptr() as *mut u8;
    unsafe {
        std::ptr::copy_nonoverlapping((manager + OFF_CURRENT_BLOCK) as *const u8, blk, BLOCK_SIZE);

        let restore_boot = RESTORE_BOOT_PACING.swap(false, Ordering::AcqRel);
        let has_boot = SEEN_BOOT_BLOCK.load(Ordering::Acquire);

        if config::has_saved_frame_rate() {
            let fps: u32 = match config::frame_rate_preset() {
                8 => 30,
                7 => 45,
                6 => 60,
                _ => 0,
            };
            (blk.add(OFF_FRAME_RATE) as *mut u32).write_unaligned(fps);
        } else if restore_boot && has_boot {
            (blk.add(OFF_FRAME_RATE) as *mut u32).write_unaligned(BOOT_FRAME_RATE.load(Ordering::Relaxed));
        }

        if config::has_saved_vsync() {
            let sync: u32 = u32::from(config::vsync_enabled());
            (blk.add(OFF_SYNC_INTERVAL) as *mut u32).write_unaligned(sync.max(1));
        } else if restore_boot && has_boot {
            (blk.add(OFF_SYNC_INTERVAL) as *mut u32).write_unaligned(BOOT_SYNC_INTERVAL.load(Ordering::Relaxed));
        }

        let gamma = (config::gamma().round() as i32).clamp(0, 30) as u32;
        (blk.add(OFF_GAMMA) as *mut u32).write_unaligned(gamma);

        let taa = config::taa_mode().clamp(0, 2) as u32;
        (blk.add(OFF_TAA) as *mut u32).write_unaligned(taa);

        let mb = u8::from(config::motion_blur());
        blk.add(OFF_MOTION_BLUR).write_unaligned(mb);
        let mb_scale = config::motion_blur_scale().clamp(0.25, 2.0);
        (blk.add(OFF_MOTION_BLUR_SCALE) as *mut f32).write_unaligned(mb_scale);

        // NOTE: Do NOT write OFF_SCALING_MODE (+0x594) or OFF_OUT_WIDTH/HEIGHT (+0x654/+0x658)
        // into SettingsManager mid-game: mutating them corrupts render targets on unpause (crash +0x4dac5bf).

        let vtable = *(manager as *const usize);
        let set_fn: extern "win64" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + SLOT_SET_OFFSET) as *const usize));
        let changed = set_fn(manager, blk as usize);
        let vsync_desc = if config::has_saved_vsync() {
            if config::vsync_enabled() { "true" } else { "false" }
        } else if restore_boot && has_boot {
            "boot"
        } else {
            "unchanged"
        };
        super::log(&format!(
            "engine: SettingsManager::set -> changed={} (vsync={vsync_desc} gamma={gamma} taa={taa} mb={mb}@{mb_scale:.2})",
            changed & 1
        ));
    }
}

pub fn install(base: usize) {
    hook_vtable_slot(
        "SettingsManager::needs_update",
        base + VT_SETTINGS_MGR_RVA,
        SLOT_NEEDS_UPDATE,
        base + FN_NEEDS_UPDATE_RVA,
        hk_needs_update as *const () as usize,
        &ORIG_NEEDS_UPDATE,
    );
}
