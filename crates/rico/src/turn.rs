//! Sign (title): stick right -> yaw delta negative, stick up -> pitch delta positive; mouse raw counts are +x right, +y down (`yaw += -dx * k`, `pitch += -dy * k`).

use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
        let steers = title_steers();
        if steers || in_alt_view() {
            let mut a = ALT_FEED.lock().unwrap_or_else(|e| e.into_inner());
            a.0 += f64::from(dx);
            a.1 += f64::from(dy);
        }
        if steers {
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
        if agg != player_agg && crate::settings::settings().rico.listen {
            *LAST_OTHER.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((agg, std::time::Instant::now()));
        }
        return;
    }
    {
        static TARGET: AtomicUsize = AtomicUsize::new(0);
        if TARGET.load(Ordering::Relaxed) != agg && TARGET.swap(agg, Ordering::Relaxed) != agg {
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
    if cfg!(feature = "diagnostics") {
        log_second(aim, dx, dy, yaw, pitch);
    }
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
static BENCHMARK_CAMERA_ASKED: AtomicBool = AtomicBool::new(false);
static BENCHMARK_CAMERA_BOUND: AtomicBool = AtomicBool::new(false);
static BENCHMARK_CAMERA_PENDING: AtomicBool = AtomicBool::new(false);
static BENCHMARK_CAMERA: Mutex<CameraExchange> = Mutex::new(CameraExchange::Idle);

#[derive(Debug)]
pub struct SavedPlayerLook {
    component: usize,
    bits: [u64; 2],
}

enum CameraExchange {
    Idle,
    Capture,
    Captured(SavedPlayerLook),
    Restore(SavedPlayerLook),
    Restored(bool),
}

pub fn enable_benchmark_camera() {
    BENCHMARK_CAMERA_ASKED.store(true, Ordering::Relaxed);
}

pub fn request_player_look_snapshot() -> bool {
    if !BENCHMARK_CAMERA_BOUND.load(Ordering::Acquire)
        || crate::keyboard_events::IN_VEHICLE.load(Ordering::Relaxed)
    {
        return false;
    }
    queue_camera_exchange(CameraExchange::Capture);
    true
}

pub fn take_player_look_snapshot() -> Option<SavedPlayerLook> {
    let mut exchange = BENCHMARK_CAMERA.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(*exchange, CameraExchange::Captured(_)) {
        return None;
    }
    let CameraExchange::Captured(saved) = std::mem::replace(&mut *exchange, CameraExchange::Idle) else {
        unreachable!("checked above");
    };
    Some(saved)
}

pub fn restore_player_look(saved: SavedPlayerLook) {
    queue_camera_exchange(CameraExchange::Restore(saved));
}

pub fn player_look_restored() -> Option<bool> {
    let exchange = BENCHMARK_CAMERA.lock().unwrap_or_else(|e| e.into_inner());
    match *exchange {
        CameraExchange::Restored(applied) => Some(applied),
        _ => None,
    }
}

pub fn cancel_player_look_exchange() {
    queue_camera_exchange(CameraExchange::Idle);
}

fn queue_camera_exchange(exchange: CameraExchange) {
    let mut slot = BENCHMARK_CAMERA.lock().unwrap_or_else(|e| e.into_inner());
    let pending = !matches!(exchange, CameraExchange::Idle);
    *slot = exchange;
    BENCHMARK_CAMERA_PENDING.store(pending, Ordering::Release);
}

const LOOK_PAIR_OFFSETS: [usize; 2] = [0x10, 0x1c88];

impl SavedPlayerLook {
    fn capture(component: usize, mut read: impl FnMut(usize) -> u64) -> Self {
        Self { component, bits: LOOK_PAIR_OFFSETS.map(|offset| read(component + offset)) }
    }

    fn apply(&self, component: usize, in_vehicle: bool, mut write: impl FnMut(usize, u64)) -> bool {
        if self.component != component || in_vehicle {
            return false;
        }
        for (offset, bits) in LOOK_PAIR_OFFSETS.into_iter().zip(self.bits) {
            write(component + offset, bits);
        }
        true
    }
}

fn exchange_player_look(s: usize) {
    if !BENCHMARK_CAMERA_PENDING.load(Ordering::Acquire) || player_look_state() != Some(s) {
        return;
    }
    let mut exchange = BENCHMARK_CAMERA.lock().unwrap_or_else(|e| e.into_inner());
    let in_vehicle = crate::keyboard_events::IN_VEHICLE.load(Ordering::Relaxed);
    match &*exchange {
        CameraExchange::Capture if !in_vehicle => {
            // SAFETY: base_eval is reading the same live component before the title consumes it.
            let saved = SavedPlayerLook::capture(s, |at| unsafe { (at as *const u64).read_volatile() });
            tracing::info!(camera_bits = ?saved.bits, "benchmark: saved player camera");
            *exchange = CameraExchange::Captured(saved);
        }
        CameraExchange::Restore(saved) => {
            // SAFETY: apply checks the component against the snapshot before writing the two pairs.
            let applied = saved.apply(s, in_vehicle, |at, bits| unsafe { (at as *mut u64).write_volatile(bits) });
            tracing::info!(applied, camera_bits = ?saved.bits, "benchmark: reapplied player camera when component matched");
            *exchange = CameraExchange::Restored(applied);
        }
        _ => return,
    }
    BENCHMARK_CAMERA_PENDING.store(false, Ordering::Release);
}

fn vehicle_hold_on() -> bool {
    crate::settings::settings().rico.vehicle_hold
}

/// The hook is also installed for the benchmark camera, so the setting is checked here as well.
fn holds_vehicle_look(setting: bool, mouse_moved: bool, in_vehicle: bool) -> bool {
    setting && mouse_moved && in_vehicle
}

unsafe extern "win64" fn base_eval(block: usize, flag: u8) {
    let s = block.wrapping_sub(0x40);
    if holds_vehicle_look(
        vehicle_hold_on(),
        VEHICLE_HOLDING.load(Ordering::Relaxed),
        crate::keyboard_events::IN_VEHICLE.load(Ordering::Relaxed),
    ) && !reveal_key_held()
        && player_look_state() == Some(s)
        && !title_steers()
    {
        // SAFETY: the player's look state, inside its own update on the game's thread: its own
        // saved view (8 bytes: yaw, pitch) over its own source, as the title copies them.
        unsafe {
            let saved = std::ptr::read_volatile((s + 0x1ba8) as *const u64);
            std::ptr::write_volatile((s + 0x1c88) as *mut u64, saved);
        }
    }
    exchange_player_look(s);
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
    // 3. One thunk per caller of the set: mov r8d, caller; mov rax, look_at_set; jmp rax.
    let thunk = |i: usize| page + 0x180 + 0x20 * i;
    let thunks: Vec<Vec<u8>> = (0..SET_CALLS.len())
        .map(|i| {
            let mut j = vec![0x41, 0xb8];
            j.extend_from_slice(&(i as u32).to_le_bytes());
            j.extend_from_slice(&[0x48, 0xb8]);
            j.extend_from_slice(&(look_at_set as SetFrom as usize as u64).to_le_bytes());
            j.extend_from_slice(&[0xff, 0xe0]);
            j
        })
        .collect();
    let eval = page + 0x140;
    let mut e = vec![0x48, 0xb8];
    e.extend_from_slice(&(base_eval as BaseEval as usize as u64).to_le_bytes());
    e.extend_from_slice(&[0xff, 0xe0]);
    // SAFETY: our own page, still writable: the stubs go in before it is sealed.
    unsafe {
        std::ptr::copy_nonoverlapping(e.as_ptr(), eval as *mut u8, e.len());
        std::ptr::copy_nonoverlapping(code.as_ptr(), cap as *mut u8, code.len());
        std::ptr::copy_nonoverlapping(s.as_ptr(), agg as *mut u8, s.len());
        for (i, j) in thunks.iter().enumerate() {
            std::ptr::copy_nonoverlapping(j.as_ptr(), thunk(i) as *mut u8, j.len());
        }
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
    let sets: Vec<String> = SET_CALLS
        .iter()
        .enumerate()
        .map(|(i, &(site, name))| {
            let at = base + site;
            // SAFETY: the title's 5-byte call, checked before it changes.
            let done = unsafe {
                match (rel32(at + 5, base + LOOK_AT_SET), rel32(at + 5, thunk(i))) {
                    (Some(old), Some(new)) => patch(
                        at,
                        &[&[0xe8][..], &old[..]].concat(),
                        &[&[0xe8][..], &new[..]].concat(),
                    ),
                    _ => false,
                }
            };
            format!("{name}={}", if done { "ok" } else { "SKIPPED (bytes differ)" })
        })
        .collect();
    let look_at = sets.join(" ");
    let at = base + BASE_EVAL_CALL;
    // SAFETY: the title's 5-byte call, checked before it changes.
    let base_eval_installed = (vehicle_hold_on() || BENCHMARK_CAMERA_ASKED.load(Ordering::Relaxed))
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
    BENCHMARK_CAMERA_BOUND.store(base_eval_installed, Ordering::Release);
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
    tracing::info!(target: "turn", stubs = %ok.join(" "), set_calls = %look_at, vehicle_hold = base_eval_installed && vehicle_hold_on(), base_eval_installed, tune = ?crate::mouse_tune::current(), "mouse turn installed: mouse motion is added to the title's turn delta");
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
    if WAS.load(Ordering::Relaxed) != on && WAS.swap(on, Ordering::Relaxed) != on {
        tracing::info!(target: "turn", on, "mouse turn: the Alt view (its icon picker gets the mouse)");
    }
    on
}

/// The look state the mouse turns now: the binoculars' while they are up, else the player's.
fn mouse_look_state() -> Option<usize> {
    view_look_state().or_else(player_look_state)
}

/// A weapon's aim: the mouse is the aim there, and the title's aim help is skipped while it moves.
/// Unarmed, the aim key locks on to a person (the greet and emote wheel actions are on then).
fn weapon_aim() -> bool {
    let (greet, emote_wheel) = crate::keyboard_events::unarmed_parts();
    aiming_now() && !(greet && emote_wheel)
}

/// Whether the title points the camera the mouse turns, so the mouse keeps off it and pushes the
/// right stick instead, as a pad's stick would ([`lock_on_flick`]): the title then decides what
/// the push does (the next target, breaking away, nothing), as it does for a pad.
///
/// The title's own act decides, not a guess at its mode: a set of that look state by any of the
/// set's callers ([`SET_CALLS`]: a lock-on, an object held to look at, a scripted view) hands the
/// camera over ([`Steering`]). Two views keep the mouse: a weapon's aim and the Alt view, whose
/// picker has its own path ([`alt_view_stick`]).
fn title_steers() -> bool {
    let (steered, key_hold, gap) = {
        let mut s = STEERING.lock().unwrap_or_else(|e| e.into_inner());
        // The key matters only to a lock-on already held by it.
        let key = s.key_hold && crate::keyboard_events::aim_key_held();
        let steered = s.steers(std::time::Instant::now(), key);
        (steered, s.key_hold, s.longest_gap)
    };
    let alt = steered && in_alt_view();
    let weapon = steered && weapon_aim();
    let on = steered && !alt && !weapon;
    static WAS: AtomicBool = AtomicBool::new(false);
    if WAS.load(Ordering::Relaxed) != on && WAS.swap(on, Ordering::Relaxed) != on {
        let last = LAST_SET.lock().unwrap_or_else(|e| e.into_inner()).map(|(site, _)| SET_CALLS[site].1);
        tracing::info!(
            target: "turn",
            on,
            steered,
            key_hold,
            alt,
            weapon,
            veh = crate::keyboard_events::IN_VEHICLE.load(Ordering::Relaxed),
            last_set_by = last.unwrap_or("-"),
            longest_gap_ms = gap.as_millis(),
            "mouse turn: the title points the camera (the mouse pushes the right stick)"
        );
        STEERING.lock().unwrap_or_else(|e| e.into_inner()).longest_gap = std::time::Duration::ZERO;
    }
    on
}

/// How long after the title's last set of the look state it still has the camera: the look-at
/// (title +0x975f0d) sets only when the direction it wants has moved past a small step since its
/// last set, so a steady lock-on sets in bursts, not every frame.
const STEER_GAP: std::time::Duration = std::time::Duration::from_millis(500);

/// Who has the camera the mouse turns, from the title's sets of it: the title, from a set, while
/// its sets keep coming ([`STEER_GAP`]) or while the aim key held at a set stays held (a lock-on
/// lasts while its key does, as with a pad's trigger). A run of sets that a weapon's aim was part
/// of stays the mouse's to its end: the look-at's aim help sets once more as the aim ends.
struct Steering {
    last_set: Option<std::time::Instant>,
    key_hold: bool,
    weapon_run: bool,
    longest_gap: std::time::Duration,
}

impl Steering {
    const fn new() -> Self {
        Self { last_set: None, key_hold: false, weapon_run: false, longest_gap: std::time::Duration::ZERO }
    }

    fn set(&mut self, now: std::time::Instant, key_held: bool, weapon: bool) {
        let gap = self.last_set.map(|at| now.duration_since(at));
        if gap.is_some_and(|gap| gap < STEER_GAP) {
            self.longest_gap = self.longest_gap.max(gap.unwrap_or_default());
            self.weapon_run |= weapon;
        } else {
            self.weapon_run = weapon;
        }
        self.key_hold |= key_held;
        self.last_set = Some(now);
    }

    fn recent(&self, now: std::time::Instant) -> bool {
        self.last_set.is_some_and(|at| now.duration_since(at) < STEER_GAP)
    }

    /// Whether the sets now are a weapon's aim's (the mouse keeps the camera through them).
    fn weapon(&self, now: std::time::Instant) -> bool {
        self.weapon_run && self.recent(now)
    }

    fn steers(&mut self, now: std::time::Instant, key_held: bool) -> bool {
        self.key_hold &= key_held;
        !self.weapon(now) && (self.key_hold || self.recent(now))
    }
}

static STEERING: Mutex<Steering> = Mutex::new(Steering::new());
static LAST_SET: Mutex<Option<(usize, std::time::Instant)>> = Mutex::new(None);

/// A lock-on: the title points the camera while the aim key holds it.
pub fn lock_on_now() -> bool {
    title_steers() && STEERING.lock().unwrap_or_else(|e| e.into_inner()).key_hold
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
    if !alt && title_steers() {
        // At rest the stick is left to the else branch (the arrows' d-pad, the device given back).
        return lock_on_flick(dx, dy).filter(|&(x, y)| x != 0.0 || y != 0.0);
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
    if cfg!(feature = "diagnostics") {
        tracing::info!(
            target: "turn",
            x = dir.0,
            y = dir.1,
            counts = format_args!("{sx:.0},{sy:.0}"),
            "lock-on: a mouse flick pushes the right stick (the next target)"
        );
    }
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
    *LOOK_AT_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
    // SAFETY: the trampoline runs the displaced head and goes on in the title's update.
    unsafe {
        std::mem::transmute::<usize, LookAtUpdate>(LOOK_AT_ORIGINAL.load(Ordering::Relaxed))(this)
    };
}

static MOVED_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// `0x145720c90(S, &[yaw, pitch])` sets a look state's yaw and pitch outright. Its four callers
/// (Series 1.0.2.1), reached through virtual tables: the look-at (title +0x975e60: a lock-on, an
/// object held to look at, the Alt view's icons, a scripted view such as the boat's plane), the
/// aim's look-at (+0xed4c80, the same code for another component: it sets while a weapon aims and
/// for up to 3 s after), and two that copy an orientation into an owner's look
/// state (owner + 0x1250), not seen setting yet. A set of the look state the mouse turns hands the
/// camera to the title ([`title_steers`]), except the aim's: with a weapon the mouse is the aim.
/// Where the mouse keeps the camera (a weapon's aim and its look-at, the Alt view) the set is
/// skipped while the mouse has moved within [`LOOK_AT_HOLD`].
const SET_CALLS: [(usize, &str); 4] = [
    (0x097_5fd6, "look-at"),
    (0x073_cb00, "0x14073ca90"),
    (0x0ed_4d7f, "aim look-at"),
    (0x322_354f, "0x143222d50"),
];
/// The aim's look-at in [`SET_CALLS`].
const AIM_LOOK_AT: usize = 2;
const LOOK_AT_SET: usize = 0x572_0c90;
const LOOK_AT_HOLD: std::time::Duration = std::time::Duration::from_millis(250);

type LookAtSet = unsafe extern "win64" fn(usize, usize);
type SetFrom = unsafe extern "win64" fn(usize, usize, u32);

/// `site` is the caller's index in [`SET_CALLS`], put in r8 by its thunk.
unsafe extern "win64" fn look_at_set(look_state: usize, angles: usize, site: u32) {
    let site = site as usize % SET_CALLS.len();
    let now = std::time::Instant::now();
    let ours = mouse_look_state() == Some(look_state);
    let aim = site == AIM_LOOK_AT;
    let weapon = weapon_aim();
    let mut weapon_run = false;
    if ours && !aim {
        let mut steering = STEERING.lock().unwrap_or_else(|e| e.into_inner());
        steering.set(now, crate::keyboard_events::aim_key_held(), weapon);
        weapon_run = steering.weapon(now);
        drop(steering);
        *LAST_SET.lock().unwrap_or_else(|e| e.into_inner()) = Some((site, now));
    }
    let moved = MOVED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < LOOK_AT_HOLD);
    let skip = ours && moved && (aim || weapon || weapon_run || in_alt_view());
    if cfg!(feature = "diagnostics") {
        count_set(site, ours, skip);
    }
    if skip {
        return;
    }
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the title's set, with the arguments its caller passed, on its thread.
    unsafe { std::mem::transmute::<usize, LookAtSet>(base + LOOK_AT_SET)(look_state, angles) };
}

/// Once a second while the title sets look states: per caller, its sets, those of the look state
/// the mouse turns, and those skipped.
fn count_set(site: usize, ours: bool, skipped: bool) {
    struct Counts {
        at: Option<std::time::Instant>,
        sets: [[u32; 3]; SET_CALLS.len()],
    }
    static COUNTS: Mutex<Counts> = Mutex::new(Counts { at: None, sets: [[0; 3]; SET_CALLS.len()] });
    let mut c = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    let row = &mut c.sets[site];
    row[0] += 1;
    row[1] += u32::from(ours);
    row[2] += u32::from(skipped);
    let now = std::time::Instant::now();
    let at = *c.at.get_or_insert(now);
    if now.duration_since(at) >= std::time::Duration::from_secs(1) {
        let rows: Vec<String> = SET_CALLS
            .iter()
            .zip(c.sets)
            .filter(|(_, n)| n[0] > 0)
            .map(|(&(_, name), n)| format!("{name}:{}/{}/{}", n[0], n[1], n[2]))
            .collect();
        tracing::info!(
            target: "turn",
            sets = %rows.join(" "),
            veh = crate::keyboard_events::IN_VEHICLE.load(Ordering::Relaxed),
            aim = aiming_now(),
            "mouse turn: the title's look state sets in the last second (caller:all/the mouse's look state/skipped)"
        );
        *c = Counts { at: Some(now), sets: [[0; 3]; SET_CALLS.len()] };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_snapshot_replays_the_same_bits_to_the_same_player_only() {
        let component = 0x1000;
        let bits = [0x8000_0000_3fc0_0000, 0x3f80_0000_bfc0_0000];
        let saved = SavedPlayerLook::capture(component, |at| match at - component {
            0x10 => bits[0],
            0x1c88 => bits[1],
            _ => panic!("read of an unrelated field"),
        });
        let mut writes = Vec::new();
        assert!(saved.apply(component, false, |at, value| writes.push((at, value))));
        assert_eq!(writes, [(0x1010, bits[0]), (0x2c88, bits[1])]);
        assert!(!saved.apply(component + 8, false, |_, _| panic!("different component")));
        assert!(!saved.apply(component, true, |_, _| panic!("in a vehicle")));
    }

    #[test]
    fn the_title_keeps_the_camera_while_its_sets_come_or_the_aim_key_held_at_a_set_stays_down() {
        let t0 = std::time::Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);

        let mut scripted = Steering::new();
        assert!(!scripted.steers(at(0), false), "no set yet: the mouse has the camera");
        scripted.set(at(0), false, false);
        scripted.set(at(300), false, false);
        assert!(scripted.steers(at(700), false), "sets in bursts keep it");
        assert!(!scripted.steers(at(300) + STEER_GAP, false), "no set for the gap: back to the mouse");

        let mut lock_on = Steering::new();
        lock_on.set(at(0), true, false);
        assert!(lock_on.steers(at(5_000), true), "a lock-on lasts while its key is held, sets or not");
        assert!(!lock_on.steers(at(5_001), false), "let go: the mouse has it again");
        assert!(!lock_on.steers(at(5_002), true), "pressed again with no set: not a lock-on");

        let mut aim = Steering::new();
        aim.set(at(0), true, true);
        aim.set(at(200), false, false);
        assert!(!aim.steers(at(250), false), "sets that began in a weapon's aim stay the mouse's");
        aim.set(at(200) + STEER_GAP, false, false);
        assert!(aim.steers(at(200) + STEER_GAP, false), "after a gap, a new run is the title's");
    }

    #[test]
    fn vehicle_hold_off_never_holds_the_look_even_when_the_mouse_moved_in_a_vehicle() {
        assert!(!holds_vehicle_look(false, true, true));
        assert!(holds_vehicle_look(true, true, true));
    }
}
