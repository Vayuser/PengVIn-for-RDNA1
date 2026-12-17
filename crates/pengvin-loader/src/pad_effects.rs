use pengvin_linux::input::report::{LIGHT_BAR_DEFAULT, Output, Trigger};

use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const SLOT: usize = 0x65f_1cf0;
const HANDLER: usize = 0xc1_6250;

#[repr(C)]
struct EffectList {
    items: *const *const u8,
    count: u32,
}

type Handler = extern "win64" fn(usize, *const EffectList);
type EffectKind = extern "win64" fn(*const u8) -> i32;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SHOW: AtomicBool = AtomicBool::new(false);
/// The title's trigger effects reach the pad; off, both triggers are sent free of any effect.
static ADAPTIVE: AtomicBool = AtomicBool::new(true);
static STATE: Mutex<State> = Mutex::new(State {
    records: [None, None],
    dirty: false,
    out: Output {
        triggers: [None, None],
        light_bar: None,
    },
});

struct State {
    records: [Option<Trigger>; 2],
    dirty: bool,
    out: Output,
}

impl State {
    fn send(&mut self, adaptive: bool) -> bool {
        if !std::mem::take(&mut self.dirty) {
            return true;
        }
        if !adaptive {
            self.out.triggers = [Some(Trigger::Off); 2];
            return true;
        }
        if !self.records.iter().flatten().all(Trigger::in_range) {
            return false;
        }
        self.out.triggers = self.records.map(|r| Some(r.unwrap_or(Trigger::Off)));
        true
    }
}

fn apply(state: &mut State, kind: i32, fields: &[u8; 24]) {
    let target = u32::from_le_bytes(fields[..4].try_into().unwrap());
    let v = &fields[8..];
    let trigger = match target {
        2 => Some(0),
        3 => Some(1),
        _ => None,
    };
    let effect = match kind {
        1 if target == 4 => {
            state.out.light_bar = Some([v[0], v[1], v[2]]);
            return;
        }
        2 if target == 4 => {
            state.out.light_bar = Some(LIGHT_BAR_DEFAULT);
            return;
        }
        2 => Trigger::Off,
        3 => Trigger::Feedback {
            position: v[0],
            strength: v[1],
        },
        4 => Trigger::Weapon {
            start: v[0],
            end: v[1],
            strength: v[2],
        },
        5 => Trigger::Vibration {
            position: v[0],
            amplitude: v[1],
            frequency: v[2],
        },
        7 => Trigger::MultiFeedback(v[..10].try_into().unwrap()),
        8 => Trigger::Slope {
            start: v[0],
            end: v[1],
            start_strength: v[2],
            end_strength: v[3],
        },
        9 => Trigger::MultiVibration {
            frequency: v[0],
            amplitudes: v[1..11].try_into().unwrap(),
        },
        _ => return,
    };
    if let Some(i) = trigger {
        state.records[i] = Some(effect);
        state.dirty = true;
    }
}

/// Whether the title's trigger effects reach the pad.
pub fn adaptive_triggers() -> bool {
    ADAPTIVE.load(Ordering::Relaxed)
}

/// Lets the title's trigger effects reach the pad, or frees both triggers, at once. The title's latest
/// effects are kept either way, so switching back on restores the one in use.
pub fn set_adaptive_triggers(on: bool) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if ADAPTIVE.swap(on, Ordering::Relaxed) == on {
        return;
    }
    state.dirty = true;
    state.send(on);
    if SHOW.load(Ordering::Relaxed) {
        crate::sony_pad::show(state.out);
    }
    tracing::info!(on, "pad effects: adaptive triggers switched");
}

extern "win64" fn hook(pad: usize, list: *const EffectList) {
    // SAFETY: the title passes its effect list; each item is an object whose
    // table's second entry returns its kind (as the title's handler calls it),
    // followed by at least 24 bytes of fields.
    unsafe {
        if SHOW.load(Ordering::Relaxed) && pad != 0 {
            crate::vehicle_notch::sample_throttle(*((pad + 0x4c) as *const f32));
        }
        if !list.is_null() {
            let list = &*list;
            let show = SHOW.load(Ordering::Relaxed);
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            for i in 0..list.count as usize {
                let effect = *list.items.add(i);
                if effect.is_null() {
                    continue;
                }
                let table = *(effect as *const *const usize);
                let kind: EffectKind = std::mem::transmute(*table.add(1));
                let kind = kind(effect);
                let mut fields = [0u8; 24];
                std::ptr::copy_nonoverlapping(effect.add(8), fields.as_mut_ptr(), 24);
                apply(&mut state, kind, &fields);
            }
            state.send(ADAPTIVE.load(Ordering::Relaxed));
            if show {
                crate::sony_pad::show(state.out);
            }
        }
        let original: Handler = std::mem::transmute(ORIGINAL.load(Ordering::Acquire));
        original(pad, list);
    }
}

/// # Safety
/// The retail image at `base` is mapped for `size` bytes and has yet to run.
pub unsafe fn install_asked(base: usize, size: usize) {
    if SLOT + 8 > size || HANDLER >= size {
        return;
    }
    let at = base + SLOT;
    // SAFETY: the slot lies inside the mapped image, which has yet to run.
    let original = unsafe { (at as *const usize).read() };
    if original != base + HANDLER {
        tracing::warn!("pad effects: unexpected handler in the title's effect slot");
        return;
    }
    ORIGINAL.store(original, Ordering::Release);
    let target = (hook as *const () as usize).to_le_bytes();
    if let Err(error) =
        // SAFETY: the slot's 8 bytes lie in the mapped image (checked against `size`), which has
        // yet to run per the caller, and nothing else holds a reference to them.
        unsafe { pengvin_linux::mem::patch(at, target.len(), |slot| slot.copy_from_slice(&target)) }
    {
        tracing::warn!(%error, "pad effects: could not patch the title's effect slot");
        return;
    }
    let show = crate::sony_pad::start();
    SHOW.store(show, Ordering::Relaxed);
    if show {
        // SAFETY: same mapped, idle image as above.
        unsafe { crate::vehicle_notch::install(base, size) };
    }
    tracing::info!(show, "pad effects: title handler hooked");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switched_off_triggers_go_free_and_switching_on_restores_the_titles_latest_effect() {
        let mut state = State {
            records: [None, None],
            dirty: false,
            out: Output::default(),
        };
        // The title's weapon effect (kind 4) on the right trigger (target 3): start 2, end 7, strength 8.
        let mut fields = [0u8; 24];
        fields[0] = 3;
        fields[8..11].copy_from_slice(&[2, 7, 8]);
        apply(&mut state, 4, &fields);

        state.send(false);
        let free = [Some(Trigger::Off); 2];
        assert_eq!(state.out.triggers, free, "off: both triggers free");

        state.dirty = true;
        state.send(true);
        let weapon = Trigger::Weapon {
            start: 2,
            end: 7,
            strength: 8,
        };
        let restored = [Some(Trigger::Off), Some(weapon)];
        assert_eq!(state.out.triggers, restored, "on again: the title's effect");
    }
}
