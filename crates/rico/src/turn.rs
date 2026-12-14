//! Sign (title): stick right -> yaw delta negative, stick up -> pitch delta positive; mouse raw counts are +x right, +y down (`yaw += -dx * k`, `pitch += -dy * k`).

use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

// Title RVAs (Series 1.0.2.1): S's update 0x14420a0e0 calls aggregator 0x140e4e3d0(S+0xa70, ...) at +0x420a142;
// normal look component update at +0x98a67c yields S = [component + 0x58] + 0x1250 (S+0x10 yaw, S+0x14 pitch; agg+0x90 last-input clock, agg+0x94 moving flag).
const AGG_CALL: usize = 0x420_a142;
const AGG: usize = 0x0e4_e3d0;
const LOOK_CALL: usize = 0x098_a67c;
const LOOK_UPDATE: usize = 0x098_a6d0;
// S = owner + 0x1250; aggregator = S + 0xa70 (turn delta yaw/pitch in radians at +0/+4).
const S_IN_OWNER: usize = 0x1250;
const AGG_IN_S: usize = 0xa70;

static BASE: AtomicUsize = AtomicUsize::new(0);
static COMPONENT_SLOT: AtomicUsize = AtomicUsize::new(0);

static PLAYER_AGG: AtomicUsize = AtomicUsize::new(0);

static LAST_OTHER: Mutex<Option<(usize, std::time::Instant)>> = Mutex::new(None);

pub(crate) fn watch_targets() -> Option<(&'static str, [usize; 2])> {
    let recent = |at: std::time::Instant, ms| at.elapsed() < std::time::Duration::from_millis(ms);
    let this = LOOK_AT_THIS.load(Ordering::Relaxed);
    let look_at = LOOK_AT_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| recent(at, 200));
    if look_at && this != 0 {
        // SAFETY: the look-at's object, alive while it runs every frame (it ran just now).
        let object = unsafe { std::ptr::read_volatile((this + 0x28) as *const usize) };
        if object != 0 {
            return Some((
                "the Alt view's camera forward",
                [object + 0x20, object + 0x24],
            ));
        }
    }
    if let Some((agg, at)) = *LAST_OTHER.lock().unwrap_or_else(|e| e.into_inner())
        && recent(at, 100)
    {
        let s = agg - AGG_IN_S;
        return Some(("another look state's yaw / pitch", [s + 0x10, s + 0x14]));
    }
    player_look_state().map(|s| ("the player's yaw / pitch", [s + 0x10, s + 0x14]))
}

pub(crate) fn player_look_state() -> Option<usize> {
    let agg = PLAYER_AGG.load(Ordering::Relaxed);
    (agg != 0).then(|| agg - AGG_IN_S)
}

static PENDING: Mutex<(f64, f64)> = Mutex::new((0.0, 0.0));

static CALLS: AtomicU64 = AtomicU64::new(0);
static OTHERS: AtomicU64 = AtomicU64::new(0);
static STALE: AtomicU64 = AtomicU64::new(0);

struct Last {
    agg: usize,
    left: [f32; 2],
    added: [f32; 2],
}
static LAST: Mutex<Last> = Mutex::new(Last {
    agg: 0,
    left: [0.0; 2],
    added: [0.0; 2],
});

pub fn active() -> bool {
    crate::enabled()
}

pub fn owns_mouse() -> bool {
    active() && BASE.load(Ordering::Relaxed) != 0
}

pub fn feed(dx: f32, dy: f32) {
    if !owns_mouse() {
        return;
    }
    if dx != 0.0 || dy != 0.0 {
        *MOVED_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        let lock_on = in_lock_on();
        if lock_on || in_alt_view() {
            let mut a = ALT_FEED.lock().unwrap_or_else(|e| e.into_inner());
            a.0 += f64::from(dx);
            a.1 += f64::from(dy);
        }
        if lock_on {
            return;
        }
    }
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    p.0 += f64::from(dx);
    p.1 += f64::from(dy);
}

pub fn tap_tune() -> (f32, f32) {
    let t = crate::mouse_tune::current();
    (t.minigame_tap_step, t.minigame_tap_fall)
}

pub fn aiming_now() -> bool {
    let base = BASE.load(Ordering::Relaxed);
    base != 0 && aiming(base)
}

/// Whether INPUT_AIM is held (its value > 0.5), read as the title reads it: context [0x14a02cf08],
/// handle ctx+0x2a50+4·52, action = [ctx+0x308] + index·0x160, value entry 0 at +4.
fn aiming(base: usize) -> bool {
    // SAFETY: reads of the game's own input objects, on the game's thread, each pointer checked
    // non-null; these objects live for the whole session (seen in the title).
    unsafe {
        let ctx = std::ptr::read_volatile((base + 0xa02_cf08) as *const usize);
        if ctx == 0 {
            return false;
        }
        let index = std::ptr::read_volatile((ctx + 0x2a50 + 4 * 52) as *const u16);
        let array = std::ptr::read_volatile((ctx + 0x308) as *const usize);
        if index == 0 || array == 0 {
            return false;
        }
        let action = array + usize::from(index) * 0x160;
        if std::ptr::read_volatile((action + 0x158) as *const u8) & 2 == 0 {
            return false;
        }
        let count = std::ptr::read_volatile((action + 0xd0 + 4) as *const u32);
        let entries = std::ptr::read_volatile((action + 0xd0 + 8) as *const usize);
        count > 0 && entries != 0 && std::ptr::read_volatile((entries + 4) as *const f32) > 0.5
    }
}

/// `agg` = S + 0xa70 (the delta: yaw at +0, pitch at +4).
extern "win64" fn after_aggregate(agg: usize) {
    let base = BASE.load(Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
    let comp = COMPONENT_SLOT.load(Ordering::Relaxed);
    // SAFETY: our own slot, written by the capture stub; then the component's owner pointer
    // (the component is alive while its update runs, which is what filled the slot).
    let player_agg = unsafe {
        let obj = if comp != 0 {
            std::ptr::read_volatile(comp as *const usize)
        } else {
            0
        };
        let owner = if obj != 0 {
            std::ptr::read_volatile((obj + 0x58) as *const usize)
        } else {
            0
        };
        if owner != 0 {
            owner + S_IN_OWNER + AGG_IN_S
        } else {
            0
        }
    };
    if agg == player_agg {
        PLAYER_AGG.store(agg, Ordering::Relaxed);
    }
    let target = view_look_state().map_or(player_agg, |s| s + AGG_IN_S);
    if agg != target {
        OTHERS.fetch_add(1, Ordering::Relaxed);
        if agg != player_agg {
            *LAST_OTHER.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((agg, std::time::Instant::now()));
        }
        return;
    }
    {
        static TARGET: AtomicUsize = AtomicUsize::new(0);
        if TARGET.swap(agg, Ordering::Relaxed) != agg {
            tracing::info!(target: "turn", agg = format_args!("{agg:#x}"), player = agg == player_agg, "mouse turn: turns this look state now");
        }
    }
    let t = crate::mouse_tune::current();
    let (dx, dy) = {
        let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *p)
    };
    let aim = aiming(base);
    let k = f64::from(t.turn_deg_per_count).to_radians() * if aim { f64::from(t.turn_aim_mult) } else { 1.0 };
    let yaw = (-dx * k) as f32;
    let pitch = (-dy * k * f64::from(t.turn_y_ratio) * if t.turn_invert_y { -1.0 } else { 1.0 }) as f32;
    let delta = agg as *mut f32;
    // The aggregator's factors (agg+0x20, +0x30: it multiplies the delta by them in place).
    // SAFETY: the game's aggregator object, on the game's thread, inside the update using it.
    unsafe {
        let f = [
            std::ptr::read_volatile((agg + 0x20) as *const f32)
                * std::ptr::read_volatile((agg + 0x30) as *const f32),
            std::ptr::read_volatile((agg + 0x24) as *const f32)
                * std::ptr::read_volatile((agg + 0x34) as *const f32),
        ];
        let mut cur = [
            std::ptr::read_volatile(delta),
            std::ptr::read_volatile(delta.add(1)),
        ];
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.agg != agg {
            *last = Last {
                agg,
                left: [0.0; 2],
                added: [0.0; 2],
            };
        }
        if (last.added[0] != 0.0 || last.added[1] != 0.0)
            && cur[0] == last.left[0] * f[0]
            && cur[1] == last.left[1] * f[1]
        {
            STALE.fetch_add(1, Ordering::Relaxed);
            cur[0] -= last.added[0] * f[0];
            cur[1] -= last.added[1] * f[1];
        }
        if alt_feeding() && agg == PLAYER_AGG.load(Ordering::Relaxed) {
            cur = [0.0, 0.0];
        }
        let out = [cur[0] + yaw, cur[1] + pitch];
        if out[0].is_finite() && out[1].is_finite() {
            std::ptr::write_volatile(delta, out[0]);
            std::ptr::write_volatile(delta.add(1), out[1]);
            *last = Last {
                agg,
                left: out,
                added: [yaw, pitch],
            };
        }
    }
    static LAST_MOVE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let moved = dx != 0.0 || dy != 0.0;
    let now = std::time::Instant::now();
    let mut last_move = LAST_MOVE.lock().unwrap_or_else(|e| e.into_inner());
    if moved {
        *last_move = Some(now);
    }
    let hold = t.turn_recentre_hold.max(0.0);
    let holding = last_move.is_some_and(|at| now.duration_since(at).as_secs_f32() < hold);
    let vehicle_hold = t.turn_vehicle_hold.max(0.0);
    VEHICLE_HOLDING.store(
        moved || last_move.is_some_and(|at| now.duration_since(at).as_secs_f32() < vehicle_hold),
        Ordering::Relaxed,
    );
    if moved || holding {
        // SAFETY: the game clock (image .data) and the aggregator's own two fields, on the
        // game's thread, right after the aggregator wrote them.
        unsafe {
            let clock = std::ptr::read_volatile((base + 0xabb_ef40) as *const u32);
            std::ptr::write_volatile((agg + 0x90) as *mut u32, clock);
            if moved {
                std::ptr::write_volatile((agg + 0x94) as *mut u8, 1);
            }
        }
    }
    drop(last_move);
    log_second(aim, dx, dy, yaw, pitch);
}

fn log_second(aim: bool, dx: f64, dy: f64, yaw: f32, pitch: f32) {
    struct Acc {
        at: Option<std::time::Instant>,
        counts: (f64, f64),
        turned: (f64, f64),
        aim_frames: u32,
        frames: u32,
    }
    static ACC: Mutex<Acc> = Mutex::new(Acc {
        at: None,
        counts: (0.0, 0.0),
        turned: (0.0, 0.0),
        aim_frames: 0,
        frames: 0,
    });
    let mut a = ACC.lock().unwrap_or_else(|e| e.into_inner());
    a.counts.0 += dx;
    a.counts.1 += dy;
    a.turned.0 += f64::from(yaw);
    a.turned.1 += f64::from(pitch);
    a.frames += 1;
    a.aim_frames += u32::from(aim);
    let now = std::time::Instant::now();
    let at = *a.at.get_or_insert(now);
    if now.duration_since(at).as_secs_f64() >= 1.0 {
        if a.counts != (0.0, 0.0) {
            tracing::info!(
                target: "turn",
                frames = a.frames,
                aim_frames = a.aim_frames,
                counts = format_args!("{:.0},{:.0}", a.counts.0, a.counts.1),
                turned_deg = format_args!("{:.2},{:.2}", a.turned.0.to_degrees(), a.turned.1.to_degrees()),
                calls = CALLS.load(Ordering::Relaxed),
                other_s = OTHERS.load(Ordering::Relaxed),
                look_at_skips = LOOK_AT_SKIPS.load(Ordering::Relaxed),
                stale = STALE.load(Ordering::Relaxed),
                "mouse turn"
            );
        }
        *a = Acc {
            at: Some(now),
            counts: (0.0, 0.0),
            turned: (0.0, 0.0),
            aim_frames: 0,
            frames: 0,
        };
    }
}

/// In a vehicle the look update 0x14420a0e0 writes the camera orientation S+0x1b90 over the base yaw node's source S+0x1c88
/// (+0x420a189) before it evaluates the base block S+0x40 (`call 0x1420b7a00` at +0x420a191), undoing the mouse's turn;
/// while the mouse moved, the view saved at S+0x1ba8 (+0x420a147) is put back first.
const BASE_EVAL_CALL: usize = 0x420_a191;
const BASE_EVAL: usize = 0x20b_7a00;
type BaseEval = unsafe extern "win64" fn(usize, u8);
static VEHICLE_HOLDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn vehicle_hold_on() -> bool {
    crate::settings::settings().rico.vehicle_hold
}

unsafe extern "win64" fn base_eval(block: usize, flag: u8) {
    let s = block.wrapping_sub(0x40);
    if VEHICLE_HOLDING.load(Ordering::Relaxed)
        && crate::keyboard_events::IN_VEHICLE.load(Ordering::Relaxed)
        && !reveal_key_held()
        && player_look_state() == Some(s)
    {
        // SAFETY: the player's look state, inside its own update on the game's thread: its own
        // saved view (8 bytes: yaw, pitch) over its own source, as the title copies them.
        unsafe {
            let saved = std::ptr::read_volatile((s + 0x1ba8) as *const u64);
            std::ptr::write_volatile((s + 0x1c88) as *mut u64, saved);
        }
    }
    // SAFETY: the title's own function, called as the title called it.
    let original: BaseEval =
        unsafe { std::mem::transmute(BASE.load(Ordering::Relaxed) + BASE_EVAL) };
    // SAFETY: as above.
    unsafe { original(block, flag) };
}

/// # Safety
/// `base` is the title's image; nothing of the title runs yet.
pub unsafe fn install(base: usize) {
    use crate::hooks::{STUB_DATA, patch, rel32, seal_stubs, stub_pages};
    if !active() {
        return;
    }
    let page = stub_pages(base) as usize;
    if page == 0 {
        tracing::warn!(target: "turn", "mouse turn: no page near the image; not installed");
        return;
    }
    let slot = page + STUB_DATA;
    let cap = page;
    let mut code = vec![0x48, 0x89, 0x0d];
    code.extend_from_slice(&rel32(cap + 7, slot).unwrap_or([0; 4]));
    code.push(0xe9);
    code.extend_from_slice(&rel32(cap + 12, base + LOOK_UPDATE).unwrap_or([0; 4]));
    // 2. Aggregator call stub:
    //   push rbx; mov rbx, rcx; sub rsp, 0x20; mov rax, AGG; call rax;
    //   mov rcx, rbx; mov rax, after_aggregate; call rax; add rsp, 0x20; pop rbx; ret
    let agg = page + 0x40;
    let mut s = vec![0x53, 0x48, 0x89, 0xcb, 0x48, 0x83, 0xec, 0x20, 0x48, 0xb8];
    s.extend_from_slice(&((base + AGG) as u64).to_le_bytes());
    s.extend_from_slice(&[0xff, 0xd0, 0x48, 0x89, 0xd9, 0x48, 0xb8]);
    s.extend_from_slice(&(after_aggregate as *const () as usize as u64).to_le_bytes());
    s.extend_from_slice(&[0xff, 0xd0, 0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
    let thunk = page + 0x100;
    let mut j = vec![0x48, 0xb8];
    j.extend_from_slice(&(look_at_set as LookAtSet as usize as u64).to_le_bytes());
    j.extend_from_slice(&[0xff, 0xe0]);
    let eval = page + 0x140;
    let mut e = vec![0x48, 0xb8];
    e.extend_from_slice(&(base_eval as BaseEval as usize as u64).to_le_bytes());
    e.extend_from_slice(&[0xff, 0xe0]);
    // SAFETY: our own page, still writable: the stubs go in before it is sealed.
    unsafe {
        std::ptr::copy_nonoverlapping(e.as_ptr(), eval as *mut u8, e.len());
        std::ptr::copy_nonoverlapping(code.as_ptr(), cap as *mut u8, code.len());
        std::ptr::copy_nonoverlapping(s.as_ptr(), agg as *mut u8, s.len());
        std::ptr::copy_nonoverlapping(j.as_ptr(), thunk as *mut u8, j.len());
    }
    if !seal_stubs(page) {
        tracing::warn!(target: "turn", "mouse turn: the stubs' page could not be sealed; not installed");
        return;
    }
    let mut ok = Vec::new();
    // SAFETY: the title's two 5-byte calls, each checked before it changes.
    unsafe {
        for (site, target, stub, name) in [
            (LOOK_CALL, LOOK_UPDATE, cap, "look capture"),
            (AGG_CALL, AGG, agg, "aggregator"),
        ] {
            let at = base + site;
            let done = match (rel32(at + 5, base + target), rel32(at + 5, stub)) {
                (Some(old), Some(new)) => patch(
                    at,
                    &[&[0xe8][..], &old[..]].concat(),
                    &[&[0xe8][..], &new[..]].concat(),
                ),
                _ => false,
            };
            ok.push(format!(
                "{name}={}",
                if done { "ok" } else { "SKIPPED (bytes differ)" }
            ));
            if !done {
                tracing::warn!(target: "turn", stubs = %ok.join(" "), "mouse turn: a call site did not match; not active");
                return;
            }
        }
    }
    COMPONENT_SLOT.store(slot, Ordering::Relaxed);
    BASE.store(base, Ordering::Relaxed);
    let at = base + LOOK_AT_CALL;
    // SAFETY: the title's 5-byte call, checked before it changes.
    let look_at = unsafe {
        match (rel32(at + 5, base + LOOK_AT_SET), rel32(at + 5, thunk)) {
            (Some(old), Some(new)) => patch(
                at,
                &[&[0xe8][..], &old[..]].concat(),
                &[&[0xe8][..], &new[..]].concat(),
            ),
            _ => false,
        }
    };
    let at = base + BASE_EVAL_CALL;
    // SAFETY: the title's 5-byte call, checked before it changes.
    let vehicle_hold = vehicle_hold_on()
        && unsafe {
            match (rel32(at + 5, base + BASE_EVAL), rel32(at + 5, eval)) {
                (Some(old), Some(new)) => patch(
                    at,
                    &[&[0xe8][..], &old[..]].concat(),
                    &[&[0xe8][..], &new[..]].concat(),
                ),
                _ => false,
            }
        };
    {
        // SAFETY: before the title runs.
        if let Some(original) = unsafe {
            crate::hooks::trampoline(
                base + LOOK_AT_UPDATE,
                &LOOK_AT_UPDATE_HEAD,
                look_at_update as LookAtUpdate as usize,
            )
        } {
            LOOK_AT_ORIGINAL.store(original, Ordering::Relaxed);
        }
    }
    tracing::info!(target: "turn", stubs = %ok.join(" "), look_at, vehicle_hold, tune = ?crate::mouse_tune::current(), "mouse turn installed: mouse motion is added to the title's turn delta");
}

/// The binoculars' look state is [look-at + 0x20]; `0x140ed5040` builds the camera's matrix from it ([camera + 0x58]).
fn view_look_state() -> Option<usize> {
    let this = LOOK_AT_THIS.load(Ordering::Relaxed);
    let recent = LOOK_AT_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(200));
    if !recent || this == 0 {
        return None;
    }
    // SAFETY: the look-at's object, alive while it runs every frame (it ran just now).
    let s = unsafe { std::ptr::read_volatile((this + 0x20) as *const usize) };
    (s != 0).then_some(s)
}

pub(crate) fn in_alt_view() -> bool {
    let player = PLAYER_AGG.load(Ordering::Relaxed);
    let on = player != 0 && view_look_state() == Some(player - AGG_IN_S) && reveal_key_held();
    static WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if WAS.swap(on, Ordering::Relaxed) != on {
        tracing::info!(target: "turn", on, "mouse turn: the Alt view (its icon picker gets the mouse)");
    }
    on
}

fn in_lock_on() -> bool {
    let player = PLAYER_AGG.load(Ordering::Relaxed);
    let aim = aiming_now();
    let (greet, emote_wheel) = crate::keyboard_events::unarmed_parts();
    let veh = crate::keyboard_events::IN_VEHICLE.load(Ordering::Relaxed);
    let reveal = reveal_key_held();
    let view = view_look_state();
    let player_state = player.checked_sub(AGG_IN_S).filter(|_| player != 0);
    let target = look_at_set_since_aim(aim);
    let person = aim && greet && emote_wheel && target;
    // Right click on an object (the TV): its interaction action held and the camera pointed at it,
    // armed or not: the mouse then stays off the camera, as locked on to a person. An aim holds
    // that action too, with INPUT_AIM; the object's hold never holds INPUT_AIM.
    let object_held = !aim && crate::keyboard_events::action_held(OBJECT_LOOK);
    let object = object_held && look_at_set_since_object(object_held);
    let on = player != 0 && (person || object) && !veh && !reveal && view == player_state;
    static WAS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static SAID_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let changed = WAS.swap(on, Ordering::Relaxed) != on;
    let held_off = (aim || object_held) && {
        let mut said = SAID_AT.lock().unwrap_or_else(|e| e.into_inner());
        let due = said.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(1));
        if due {
            *said = Some(std::time::Instant::now());
        }
        due
    };
    if changed || held_off {
        let fmt = |v: Option<usize>| v.map_or_else(|| "-".to_string(), |v| format!("{v:#x}"));
        let (set_ms, sets_1s) = look_at_sets_seen();
        // The look-at object's words at +0x28 / +0x30 / +0x38 (the Alt view's keeps the object
        // it points the camera along at +0x28): which says there is a target is not known.
        let this = LOOK_AT_THIS.load(Ordering::Relaxed);
        let word = |off: usize| {
            let mut w = [0u8; 8];
            if this != 0 && pengvin_linux::fault::read(this + off, &mut w) {
                format!("{:#x}", u64::from_le_bytes(w))
            } else {
                "-".to_string()
            }
        };
        let words = format!("{} {} {}", word(0x28), word(0x30), word(0x38));
        tracing::info!(
            target: "turn",
            on,
            aim,
            greet,
            emote_wheel,
            veh,
            reveal,
            view = %fmt(view),
            player = %fmt(player_state),
            target,
            object_held,
            object,
            look_ats = %look_ats_seen(),
            set_ms = %set_ms,
            sets_1s,
            look_at_28_30_38 = %words,
            "mouse turn: lock-on (the mouse picks the target){}",
            if changed { "" } else if on { ": aiming, on" } else { ": aiming, held off" }
        );
    }
    on
}

static LOOK_ATS: Mutex<Vec<(usize, usize, std::time::Instant)>> = Mutex::new(Vec::new());

fn look_ats_seen() -> String {
    let seen = LOOK_ATS.lock().unwrap_or_else(|e| e.into_inner());
    let recent: Vec<String> = seen
        .iter()
        .filter(|(_, _, at)| at.elapsed() < std::time::Duration::from_millis(200))
        .map(|(this, s, at)| format!("{this:#x}:{s:#x}:{}", at.elapsed().as_millis()))
        .collect();
    if recent.is_empty() { "-".to_string() } else { recent.join(" ") }
}

pub fn lock_on_now() -> bool {
    in_lock_on()
}

/// INPUT_REVEAL_HUD held, as the title has it: Windows' key state did not show Alt held under Wine.
fn reveal_key_held() -> bool {
    crate::keyboard_events::reveal_hud_held()
}

static ALT_FEED: Mutex<(f64, f64)> = Mutex::new((0.0, 0.0));
static ALT_FED_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
const ALT_FEED_COUNTS: f64 = 40.0;

pub fn alt_view_stick() -> Option<(f32, f32)> {
    let (dx, dy) = std::mem::take(&mut *ALT_FEED.lock().unwrap_or_else(|e| e.into_inner()));
    let alt = in_alt_view();
    if !alt && in_lock_on() {
        return lock_on_flick(dx, dy);
    }
    if !alt || (dx == 0.0 && dy == 0.0) {
        return None;
    }
    let (x, y) = (dx / ALT_FEED_COUNTS, -dy / ALT_FEED_COUNTS);
    let r = x.hypot(y).max(1.0);
    *ALT_FED_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    Some(((x / r) as f32, (y / r) as f32))
}

struct Flick {
    sum: (f64, f64),
    last_motion: Option<std::time::Instant>,
    push: Option<((f32, f32), std::time::Instant)>,
}
static FLICK: Mutex<Flick> = Mutex::new(Flick {
    sum: (0.0, 0.0),
    last_motion: None,
    push: None,
});

fn lock_on_flick(dx: f64, dy: f64) -> Option<(f32, f32)> {
    let t = crate::mouse_tune::current();
    let hold = std::time::Duration::from_secs_f32(t.lockon_flick_ms.max(16.0) / 1000.0);
    let now = std::time::Instant::now();
    let mut f = FLICK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((dir, at)) = f.push {
        let since = now.duration_since(at);
        if since < hold {
            return Some(dir);
        }
        if since < 2 * hold {
            return Some((0.0, 0.0));
        }
        f.push = None;
    }
    if dx != 0.0 || dy != 0.0 {
        f.sum.0 += dx;
        f.sum.1 += dy;
        f.last_motion = Some(now);
    } else if f.last_motion.is_some_and(|at| now.duration_since(at) >= hold) {
        f.sum = (0.0, 0.0);
    }
    let (sx, sy) = f.sum;
    let dist = sx.hypot(sy);
    if dist < f64::from(t.lockon_flick_counts) {
        return Some((0.0, 0.0));
    }
    let dir = ((sx / dist) as f32, (-sy / dist) as f32);
    f.push = Some((dir, now));
    f.sum = (0.0, 0.0);
    tracing::info!(
        target: "turn",
        x = dir.0,
        y = dir.1,
        counts = format_args!("{sx:.0},{sy:.0}"),
        "lock-on: a mouse flick pushes the right stick (the next target)"
    );
    Some(dir)
}

fn alt_feeding() -> bool {
    ALT_FED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(150))
}

static LOOK_AT_THIS: AtomicUsize = AtomicUsize::new(0);
static LOOK_AT_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static LOOK_AT_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The look-at's update and its first 19 bytes (three pushes, `sub rsp, 0x50`, two `vmovaps` to
/// the stack: position independent).
const LOOK_AT_UPDATE: usize = 0x097_5e60;
const LOOK_AT_UPDATE_HEAD: [u8; 19] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x40, 0xc5, 0xf8, 0x29,
    0x74, 0x24, 0x30,
];
type LookAtUpdate = unsafe extern "win64" fn(usize);

unsafe extern "win64" fn look_at_update(this: usize) {
    LOOK_AT_THIS.store(this, Ordering::Relaxed);
    let now = std::time::Instant::now();
    *LOOK_AT_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
    {
        // SAFETY: the look-at's object, running its update now.
        let s = unsafe { std::ptr::read_volatile((this + 0x20) as *const usize) };
        let mut seen = LOOK_ATS.lock().unwrap_or_else(|e| e.into_inner());
        match seen.iter_mut().find(|e| e.0 == this) {
            Some(e) => *e = (this, s, now),
            None => {
                if seen.len() >= 8 {
                    seen.remove(0);
                }
                seen.push((this, s, now));
            }
        }
    }
    // SAFETY: the trampoline runs the displaced head and goes on in the title's update.
    unsafe {
        std::mem::transmute::<usize, LookAtUpdate>(LOOK_AT_ORIGINAL.load(Ordering::Relaxed))(this)
    };
}

static MOVED_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// The Alt view's look-at (title +0x975e60, Series 1.0.2.1) sets the player's yaw and pitch outright through
/// `0x145720c90(S, &[yaw, pitch])` called at +0x975fd6, which undoes the mouse's turn: the set is skipped
/// while the mouse has moved within [`LOOK_AT_HOLD`].
const LOOK_AT_CALL: usize = 0x097_5fd6;
const LOOK_AT_SET: usize = 0x572_0c90;
const LOOK_AT_HOLD: std::time::Duration = std::time::Duration::from_millis(250);
static LOOK_AT_SKIPS: AtomicU64 = AtomicU64::new(0);

type LookAtSet = unsafe extern "win64" fn(usize, usize);

static LOOK_AT_SETS: Mutex<std::collections::VecDeque<std::time::Instant>> =
    Mutex::new(std::collections::VecDeque::new());

/// Aiming at no one runs the same look-at but it never sets the look state; a set means a target to lock onto.
/// The action right click holds, the whole hold, on an object such as a TV (unnamed, on L2), with
/// no INPUT_AIM; an aim holds it with INPUT_AIM.
const OBJECT_LOOK: u32 = 0xa09d_7e9b;

/// Since when [`OBJECT_LOOK`] is held, and whether the title's look-at was set since then (it points
/// the camera at the object, as at a person locked on).
fn look_at_set_since_object(held: bool) -> bool {
    static FROM: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut from = FROM.lock().unwrap_or_else(|e| e.into_inner());
    if !held {
        *from = None;
        return false;
    }
    let began = *from.get_or_insert_with(std::time::Instant::now);
    LOOK_AT_SETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .back()
        .is_some_and(|&at| at >= began)
}

fn look_at_set_since_aim(aim: bool) -> bool {
    static AIM_FROM: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut from = AIM_FROM.lock().unwrap_or_else(|e| e.into_inner());
    if !aim {
        *from = None;
        return false;
    }
    let began = *from.get_or_insert_with(std::time::Instant::now);
    LOOK_AT_SETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .back()
        .is_some_and(|&at| at >= began)
}

fn look_at_sets_seen() -> (String, usize) {
    let sets = LOOK_AT_SETS.lock().unwrap_or_else(|e| e.into_inner());
    let last = sets
        .back()
        .map_or_else(|| "-".to_string(), |at| at.elapsed().as_millis().to_string());
    let second = sets
        .iter()
        .filter(|at| at.elapsed() < std::time::Duration::from_secs(1))
        .count();
    (last, second)
}

unsafe extern "win64" fn look_at_set(look_state: usize, angles: usize) {
    {
        let mut sets = LOOK_AT_SETS.lock().unwrap_or_else(|e| e.into_inner());
        if sets.len() >= 256 {
            sets.pop_front();
        }
        sets.push_back(std::time::Instant::now());
    }
    let moved = MOVED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < LOOK_AT_HOLD);
    if moved && !in_lock_on() {
        LOOK_AT_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the title's set, with the arguments its look-at passed, on its thread.
    unsafe { std::mem::transmute::<usize, LookAtSet>(base + LOOK_AT_SET)(look_state, angles) };
}
