//! View Distance: writes the title's `advancedGraphics.lodScale` into its settings in memory. The pause menu's row
//! sets it; `dev.lod_scale` overrides the row.
//!
//! The title keeps its settings manager behind `g_settings_manager_holder` (+8 the manager). The manager holds four
//! copies of the settings, at +0xC98, +0x1390, +0x1A88 and +0x2180, each with `advancedGraphics` at +0x90; in it
//! `lodScale` is at +0x44 and the texture LOD scales follow (+0x4C 0.25 `Mat_High`, +0x68 2.0 `LOD`). Its parser
//! allows `lodScale` from 0.1 to 1.0 only, and the title ignores the value in `settings.xml`, so this writes it in
//! place, from the streaming tick, and logs what each copy held before.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::{At, get};

const HOLDER: usize = 0xAAD_3CE0;
const COPIES: [usize; 4] = [0xC98, 0x1390, 0x1A88, 0x2180];
const ADVANCED: usize = 0x90;

static LOD_SCALE: AtomicU32 = AtomicU32::new(0);
/// The value last logged, so each new one is logged once.
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// Set once a value other than the title's own was written: from then on 1.0 is written back too.
static WROTE: AtomicBool = AtomicBool::new(false);

pub fn set_lod_scale(scale: Option<f32>) {
    LOD_SCALE.store(scale.map_or(0, f32::to_bits), Ordering::Relaxed);
}

pub(super) fn apply(t: &At) {
    let bits = LOD_SCALE.load(Ordering::Relaxed);
    let scale = if bits != 0 {
        f32::from_bits(bits)
    } else if crate::pengvin_menu::config::picked_view_distance() {
        // The menu's change goes through `SettingsManager::set` (pengvin_menu::engine), which sees it only if the
        // copies still hold the old value.
        return;
    } else {
        crate::pengvin_menu::config::view_distance()
    };
    if scale == 1.0 && !WROTE.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: the title's holder, its manager and the manager's settings copies, read while the title runs.
    unsafe {
        let holder = get::<usize>(t.g(HOLDER));
        if holder == 0 {
            return;
        }
        let manager = get::<usize>(holder + 8);
        if manager == 0 {
            return;
        }
        let first = LOGGED.swap(scale.to_bits(), Ordering::Relaxed) != scale.to_bits();
        for (i, copy) in COPIES.into_iter().enumerate() {
            let advanced = manager + copy + ADVANCED;
            let (lod, high, lod_tex) =
                (get::<f32>(advanced + 0x44), get::<f32>(advanced + 0x4C), get::<f32>(advanced + 0x68));
            if first {
                tracing::info!(
                    "lod_scale: settings copy {i} held lodScale {lod}, Mat_High {high}, LOD {lod_tex}; writing {scale}"
                );
            }
            // Only a copy laid out as expected: texLodScale_Mat_High is 0.25 and texLodScale_LOD 2.0 by default.
            if high == 0.25 && lod_tex == 2.0 && lod != scale {
                ((advanced + 0x44) as *mut f32).write_unaligned(scale);
                WROTE.store(true, Ordering::Relaxed);
            }
        }
    }
}
