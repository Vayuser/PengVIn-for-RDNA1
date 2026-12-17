#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::hook::hook_vtable_slot;
use super::shared;
use pengvin_loader::frame_rate::Interval;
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
/// `advancedGraphics.lodScale`: the block's settings copy at +0x450, its `advancedGraphics` at +0x90, +0x44 in it.
const OFF_LOD_SCALE: usize = 0x524;
const OFF_OUT_WIDTH: usize = 0x654;
const OFF_OUT_HEIGHT: usize = 0x658;
const OFF_FRAME_RATE: usize = 0x660;
const OFF_SYNC_INTERVAL: usize = 0x664;

static ORIG_NEEDS_UPDATE: AtomicUsize = AtomicUsize::new(0);
static PENDING_APPLY: AtomicU32 = AtomicU32::new(0);
static SEEN_BOOT_BLOCK: AtomicBool = AtomicBool::new(false);
static BOOT_OUT_W: AtomicU32 = AtomicU32::new(0);
static BOOT_OUT_H: AtomicU32 = AtomicU32::new(0);
static BOOT_FRAME_RATE: AtomicU32 = AtomicU32::new(0);
static BOOT_SYNC_INTERVAL: AtomicU32 = AtomicU32::new(1);

/// The frame rate and VSync picked in the menu this run, on our frame clock and the swapchain. Until one is
/// picked, both run as the config asked at boot.
pub fn sync_gpu_pacing() {
    if config::picked_frame_rate() {
        let live = match config::frame_rate_interval() {
            Interval::Ms(ms) => Some(ms),
            // The title's own timing: the boot pacing, which is it when the run booted with it. A run that booted
            // with a cap keeps that cap until the next launch (`shared::rate_waits_for_restart`); the row says so.
            Interval::Title => None,
        };
        pengvin_gpu::frame::set_live_interval_ms(live);
    }
    if config::picked_vsync() {
        pengvin_gpu::vk::swapchain::set_live_vsync(Some(config::vsync_enabled()));
    }
}

/// Never writes `OFF_SCALING_MODE` or `OFF_OUT_WIDTH/HEIGHT` mid-game (unpause crashes / freezes).
pub fn mark_engine_dirty(fields: u32) {
    PENDING_APPLY.fetch_or(fields, Ordering::Release);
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
        if PENDING_APPLY.load(Ordering::Acquire) != 0 && !super::page::is_active() {
            let busy = unsafe {
                *((manager + OFF_PENDING_FLAG) as *const u8) != 0
                    || *((manager + OFF_RESTART_FLAG) as *const u8) != 0
            };
            if !busy {
                let fields = PENDING_APPLY.swap(0, Ordering::AcqRel);
                apply_block_now(manager, fields);
            }
        }
    }

    let orig: extern "win64" fn(usize) -> u8 =
        unsafe { std::mem::transmute(ORIG_NEEDS_UPDATE.load(Ordering::Acquire)) };
    orig(manager)
}

fn apply_block_now(manager: usize, fields: u32) {
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let blk = copy.as_mut_ptr() as *mut u8;
    unsafe {
        std::ptr::copy_nonoverlapping((manager + OFF_CURRENT_BLOCK) as *const u8, blk, BLOCK_SIZE);

        let has_boot = SEEN_BOOT_BLOCK.load(Ordering::Acquire);

        if config::picked_frame_rate() {
            match shared::title_rate(config::frame_rate_interval()) {
                Some(fps) => (blk.add(OFF_FRAME_RATE) as *mut u32).write_unaligned(fps),
                None if has_boot => {
                    (blk.add(OFF_FRAME_RATE) as *mut u32).write_unaligned(BOOT_FRAME_RATE.load(Ordering::Relaxed));
                }
                None => {}
            }
        }

        if config::picked_vsync() {
            let sync: u32 = u32::from(config::vsync_enabled());
            (blk.add(OFF_SYNC_INTERVAL) as *mut u32).write_unaligned(sync.max(1));
        }

        let gamma = (config::gamma().round() as i32).clamp(0, 30) as u32;
        if fields & config::GAMMA != 0 {
            (blk.add(OFF_GAMMA) as *mut u32).write_unaligned(gamma);
        }

        let taa = config::taa_mode().clamp(0, 2) as u32;
        if fields & config::TAA != 0 {
            (blk.add(OFF_TAA) as *mut u32).write_unaligned(taa);
        }

        let mb = u8::from(config::motion_blur());
        if fields & config::BLUR != 0 {
            blk.add(OFF_MOTION_BLUR).write_unaligned(mb);
        }
        let mb_scale = config::motion_blur_scale().clamp(0.25, 2.0);
        if fields & config::BLUR_SCALE != 0 {
            (blk.add(OFF_MOTION_BLUR_SCALE) as *mut f32).write_unaligned(mb_scale);
        }

        if fields & config::VIEW_DISTANCE != 0 && crate::settings::get().dev.lod_scale.is_none() {
            (blk.add(OFF_LOD_SCALE) as *mut f32).write_unaligned(config::view_distance());
        }

        // NOTE: Do NOT write OFF_SCALING_MODE (+0x594) or OFF_OUT_WIDTH/HEIGHT (+0x654/+0x658)
        // into SettingsManager mid-game: mutating them corrupts render targets on unpause (crash +0x4dac5bf).

        let vtable = *(manager as *const usize);
        let set_fn: extern "win64" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + SLOT_SET_OFFSET) as *const usize));
        let changed = set_fn(manager, blk as usize);
        super::log(&format!(
            "engine: SettingsManager::set -> changed={} fields={fields:#x}",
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
