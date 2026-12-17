//! The title subscribes its event buffer (`+0x41c94d0`) to the first pad and none to the keyboard (registry slot 0); each RAGE device keeps a null-terminated subscriber list `{object, handler, next}` at `device+8`.

mod exclusive;
mod listen;

use pengvin_linux::title;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

const KEYBOARD_SLOT: usize = 0x9ab_14c8;
const PAD_SLOT: usize = 0x9ab_14d0;
const BUFFER_HANDLER: usize = 0x41c_94d0;
const BUFFER_COUNT: usize = 0x26b8;

type Handler = unsafe extern "win64" fn(*mut c_void, *const Event);

// RAGE event wire layout: `source = code << 8 | device`, `kind`: 7 pressed / 11 released / 3 axis.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Event {
    source: u32,
    kind: u32,
    extra: u32,
    value: f32,
}

#[repr(C)]
struct Relay {
    object: *mut c_void,
    handler: Handler,
}

static SEEN: AtomicU64 = AtomicU64::new(0);
static TAKEN: AtomicU64 = AtomicU64::new(0);

unsafe extern "win64" fn relay(me: *mut c_void, event: *const Event) {
    // SAFETY: `me` is our leaked `Relay`; `event` the title's, for this call.
    let (me, e) = unsafe { (&*me.cast::<Relay>(), *event) };
    flush(&e);
    static MENU_WAS_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let menu_open = SETTINGS_MENU_OPEN.load(Ordering::Relaxed);
    if MENU_WAS_OPEN.swap(menu_open, Ordering::Relaxed) != menu_open && menu_open {
        release_all_held(true);
    }
    if menu_open {
        return;
    }
    if e.kind == 7 {
        keys_used();
    }
    // SAFETY: on the title's thread, with the title's handler and object.
    unsafe { translate(me, &e) };
    if !cfg!(feature = "diagnostics") {
        // SAFETY: the title's handler with its own object and the event it was given.
        unsafe { (me.handler)(me.object, event) };
        return;
    }
    let n = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
    let count = (me.object as usize + BUFFER_COUNT) as *const u16;
    // SAFETY: the buffer object's count; read without its lock, for the log only.
    let before = unsafe { count.read_volatile() };
    // SAFETY: the title's handler with its own object and the event it was given.
    unsafe { (me.handler)(me.object, event) };
    // SAFETY: as above.
    let after = unsafe { count.read_volatile() };
    let took = after != before;
    let taken = if took {
        TAKEN.fetch_add(1, Ordering::Relaxed) + 1
    } else {
        TAKEN.load(Ordering::Relaxed)
    };
    if n <= 64 || n.is_power_of_two() {
        tracing::info!(target: "keyboard_events", n, taken, took, source = format_args!("{:#x}", e.source), key = format_args!("{:#x}", e.source >> 8), kind = e.kind, value = e.value, "keyboard event to the title's buffer");
    }
}

// Input system 0x14ab77b90 has count at +0x44 and array at +0x48; each 0x160-byte action has binding-list pointer at +0x08 and id at +0x128. Each binding-list entry +0x10 points to `{capacity, count, records}` (12 B `{source, second_or_0xf000, flags}`).
const ACTION_COUNT: usize = 0xab7_7bd4;
const ACTION_ARRAY: usize = 0xab7_7bd8;
const PAD_INDEX: u32 = 1;

type KeyEntry = (u32, Vec<u32>, Vec<u32>);

static KEY_MAP: pengvin_probe::Mutex<Vec<KeyEntry>> = pengvin_probe::Mutex::new(Vec::new());

/// The action whose activity tells play from a menu: on foot and in vehicles it is active (+0x158
/// bit 2); the pause menu and the like turn it off (seen in the title: 0x0a in play, 0x08 in a menu).
const PLAY_ACTION: u32 = 0x8fd0_15d8; // INPUT_MOVE_UP_ONLY
const MAP_MOVE_ACTION: u32 = 0x6140_af6c;
const MAP_ACCEPT_ACTION: u32 = 0x8ddd_c16e;
const MENU_ACTIONS: [u32; 12] = [
    joaat("INPUT_FRONTEND_ACCEPT"),
    joaat("INPUT_FRONTEND_CANCEL"),
    joaat("INPUT_FRONTEND_UP"),
    joaat("INPUT_FRONTEND_DOWN"),
    joaat("INPUT_GAME_MENU_ACCEPT"),
    joaat("INPUT_GAME_MENU_CANCEL"),
    joaat("INPUT_GAME_MENU_UP"),
    joaat("INPUT_GAME_MENU_DOWN"),
    joaat("INPUT_MAP_MENU_ACCEPT"),
    joaat("INPUT_MAP_MENU_CANCEL"),
    joaat("INPUT_CURSOR_ACCEPT"),
    joaat("INPUT_FRONTEND_MAP_MOVE_LR"),
];
const ARROWS: [u32; 4] = [0x25, 0x26, 0x27, 0x28];

/// title's scripts poll the d-pad of the pad's reading: through the first
/// mission's binoculars the mouse's menu steps (d-pad presses in that reading)
/// zoomed, and the arrow keys sent as actions did not. `gameinput` presses
/// the d-pad while they are down; here they are not translated in play.
pub fn arrows_are_dpad() -> bool {
    crate::enabled() && crate::settings::settings().rico.arrows_dpad
}

static DOWN: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());

const VEH_ACCEL_ACTION: u32 = 0x5b9f_d4e2;
const RADIAL_SLOT_NEXT: u32 = 0xe71f_89b8; // INPUT_RADIAL_MENU_SLOT_NAV_NEXT
const RADIAL_SLOT_PREV: u32 = 0x93d6_723f; // INPUT_RADIAL_MENU_SLOT_NAV_PREV
const SELECT_NEXT_WHEEL: u32 = 0x77e5_6fb3;
/// The weapon wheel's own Weapons / Items tab action (unnamed, the pad's RB there): on only while a weapon wheel shows,
/// the one in a vehicle too, where the radial slot actions stay off.
const WEAPON_WHEEL_TAB: u32 = 0x7bf4_4e8b;
/// INPUT_VEH_CAR_AIM (the pad's LB in a car).
const VEH_CAR_AIM: u32 = 0x6777_b840;
const OPEN_WHEEL_ACTION: u32 = 0xac4b_d4f1;
const OPEN_EMOTE_WHEEL: u32 = 0xe2b5_57a3;
const SELECT_ITEM_WHEEL: u32 = 0x1f6d_95e5;
const VEH_RADIO_ACTION: u32 = 0x22e0_f7e7;
/// INPUT_VEH_RADIO_WHEEL: the radio wheel. In a car NEXT_RADIO was off and this one is what the
const VEH_RADIO_WHEEL: u32 = joaat("INPUT_VEH_RADIO_WHEEL");

fn is_radio(id: u32) -> bool {
    id == VEH_RADIO_ACTION || id == VEH_RADIO_WHEEL
}
const WALK_TOGGLE: u32 = joaat("VERTEX_WALK_TOGGLE");
const WALK_HOLD: u32 = joaat("VERTEX_WALK_HOLD");
const WALK_SCALE: f32 = 0.42;

pub static IN_MENU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static IN_MAP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static IN_WHEEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub static SETTINGS_MENU_OPEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub static IN_MINIGAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The hotwiring minigame's left stick X action (unnamed; on only while it is on screen, run
/// 2026-12-04 `dev.rico.listen`: on in both hotwire rounds, off while driving and on foot). Its
/// left Y, right X and right Y are 0xd155cccb, 0xbd2044f6 and 0x1aaae62a.
const HOTWIRE_ACTION: u32 = 0xf742_c141;

pub static IN_HOTWIRE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Right-stick actions seen in recorded listen rounds; others are logged only ([`log_unseen_right_stick`]), a screen that reads the stick for itself gets its own rule once a run names it.
const RIGHT_STICK_SEEN: [u32; 46] = [
    0x00c2_7653, 0x08f8_bc6d, 0x3909_48dc, 0x3d23_549a, 0x4685_aa33, 0x5a0d_179f, 0x6bc9_04fc,
    0x8ca2_e22a, 0x91b0_43f1, 0xa1eb_1353, 0xa987_235f, 0xb6f3_e4fe, 0xbd20_44f6, 0xc3f3_5f77,
    0xf6ff_a20a, 0x16d7_3e1d, 0x1aaa_e62a, 0x23ae_34a2, 0x2b98_1f4f, 0x4530_2126, 0x4825_60ee,
    0x4aa1_560e, 0x60c6_5eb4, 0x642d_e054, 0x7a90_93de, 0x8457_4ae8, 0x8ed9_2e16, 0xaaa3_b5de,
    0xba60_039f, 0xbba2_a415, 0xc065_1d40, 0xcf0b_92e6, 0xd085_019c, 0xd204_7988, 0xd234_fbfa,
    0xdebd_7ef6, 0xe456_28f2, 0xeb41_30df, 0xefcf_e6b7, 0xf1f9_cd26, 0xa6b7_69e9, 0x27a5_ebc0,
    0x7043_ca3e, 0x2ceb_131b, 0x69cf_4b1f, 0x7e8d_b55c,
];

const LOOK_LR: u32 = joaat("INPUT_LOOK_LR");

/// The title's picture of the right stick turned around: screens that read the stick's angle ask for it every frame it shows.
const ROTATE_PICTURE: u32 = 26;

static ROTATE_ASKED_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

const ROTATE_PROMPT_HOLD_MS: u64 = 500;

fn rotate_clock() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *START.get_or_init(std::time::Instant::now)
}

fn rotate_ms() -> u64 {
    (rotate_clock().elapsed().as_millis() as u64).max(1)
}

/// The last time INPUT_AIM was seen held (`rotate_clock` ms, 0 = never). The title also asks for
/// picture 26 as an aim begins, 70–140 ms after the aim's press; a lockpick never has INPUT_AIM
/// held.
static AIM_SEEN_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Asks this soon after INPUT_AIM was last held still belong to the aim (the title may redraw
/// the aim's hint as it ends).
const ROTATE_AIM_GRACE_MS: u64 = 300;

/// Whether an ask for picture 26 at `now` is a screen that reads the stick's angle, not an aim.
fn rotate_ask_counts(now: u64, aim_seen: u64) -> bool {
    aim_seen == 0 || now.saturating_sub(aim_seen) > ROTATE_AIM_GRACE_MS
}

/// Whether the mouse goes on the right stick for a screen that reads its angle: a counted ask
/// within the hold, and no aim now.
fn rotate_up(now: u64, asked: u64, aiming: bool) -> bool {
    !aiming && asked != 0 && now.saturating_sub(asked) <= ROTATE_PROMPT_HOLD_MS
}

fn note_aim(aiming: bool, now: u64) {
    if aiming {
        AIM_SEEN_MS.store(now, Ordering::Relaxed);
    }
}

pub(crate) fn note_prompt_picture(number: u32) {
    if number != ROTATE_PICTURE {
        return;
    }
    let now = rotate_ms();
    let aiming = crate::turn::aiming_now();
    note_aim(aiming, now);
    let aim_seen = AIM_SEEN_MS.load(Ordering::Relaxed);
    let counts = rotate_ask_counts(now, aim_seen);
    if counts {
        ROTATE_ASKED_MS.store(now, Ordering::Relaxed);
    }
    if pengvin_probe::ON || cfg!(feature = "diagnostics") {
        static LAST: pengvin_probe::Mutex<Option<(u64, bool)>> = pengvin_probe::Mutex::new(None);
        let previous = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace((now, counts));
        if previous.is_none_or(|(at, last)| last != counts || now.saturating_sub(at) > ROTATE_PROMPT_HOLD_MS) {
            tracing::info!(
                target: "keyboard_events",
                counts,
                aiming,
                since_aim_ms = (aim_seen != 0).then(|| now.saturating_sub(aim_seen)),
                "minigame: turned-stick prompt"
            );
        }
    }
}

/// Where a screen that reads the right stick's angle is: its prompt (picture 26) asked, and the
/// camera's look (INPUT_LOOK_LR) on the right stick or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rotate {
    /// No such screen: the prompt not asked, or asked with the look still on the right stick (a
    /// hint that only shows the picture: up for two minutes on foot and driving, 2026-12-11 00:26).
    Idle,
    /// The prompt asked and the look off the right stick: the screen has the stick.
    LookOff,
    /// The look came back while the prompt was still asked: the screen is over and its hint is
    /// fading. Until the prompt stops being asked.
    Ended,
}

/// One step of [`Rotate`]: the next state, and whether the mouse goes on the right stick.
fn rotate_step(state: Rotate, asked: bool, look: bool) -> (Rotate, bool) {
    match (state, asked, look) {
        (_, false, _) => (Rotate::Idle, false),
        (Rotate::Ended, true, _) | (Rotate::LookOff, true, true) => (Rotate::Ended, false),
        (_, true, false) => (Rotate::LookOff, true),
        (Rotate::Idle, true, true) => (Rotate::Idle, false),
    }
}

/// Whether the mouse goes on the right stick for a screen that reads its angle: its prompt asked
/// with the camera's look off the right stick, until the look comes back (a hint beside a live
/// camera, or one still up after a lock breaks, would turn the camera with the stick held at its
/// edge).
fn rotate_screen(asked: bool, look: bool) -> bool {
    static STATE: pengvin_probe::Mutex<Rotate> = pengvin_probe::Mutex::new(Rotate::Idle);
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let (next, on) = rotate_step(*state, asked, look);
    if next != *state && matches!(next, Rotate::LookOff | Rotate::Ended) {
        tracing::info!(target: "keyboard_events", from = ?*state, to = ?next, look, "minigame: the turned-stick screen and the camera's look on the right stick");
    }
    *state = next;
    on
}

fn rotate_prompt_up() -> bool {
    let now = rotate_ms();
    let aiming = crate::turn::aiming_now();
    note_aim(aiming, now);
    rotate_up(now, ROTATE_ASKED_MS.load(Ordering::Relaxed), aiming)
}

/// INPUT_CELLPHONE_ZOOM: on while the phone is up (the camera zooms on it, the d-pad's up / down).
const CELLPHONE_ZOOM: u32 = joaat("INPUT_CELLPHONE_ZOOM");

/// Whether the phone is up (its zoom action is on): the mouse wheel then works its d-pad up / down,
/// as the arrows do, so it zooms the camera; the wheel's own keys reach only the sniper zoom actions.
pub fn phone_up() -> bool {
    static CACHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || !crate::enabled() {
        return false;
    }
    let mut cached = CACHED.load(Ordering::Relaxed);
    let action = find_action(base, CELLPHONE_ZOOM, &mut cached);
    CACHED.store(cached, Ordering::Relaxed);
    action_active(action)
}

fn unseen_right_stick(bound: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = bound.iter().copied().filter(|id| !RIGHT_STICK_SEEN.contains(id)).collect();
    out.sort_unstable();
    out.dedup();
    out
}

fn log_unseen_right_stick(base: usize, unseen: &[u32], look: bool) {
    static LAST: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if last.as_slice() == unseen {
        return;
    }
    *last = unseen.to_vec();
    if unseen.is_empty() {
        tracing::info!(target: "keyboard_events", "minigame: the right stick holds only actions seen before");
        return;
    }
    let ids: Vec<String> = unseen.iter().map(|id| format!("{id:08x}")).collect();
    let sources: Vec<String> = (0x3000..=0x3013u32)
        .filter_map(|code| {
            let active: Vec<String> = source_actions(base, code)
                .into_iter()
                .filter(|&(_, a)| action_active(a))
                .map(|(id, _)| format!("{id:08x}"))
                .collect();
            (!active.is_empty()).then(|| format!("{code:#x}:{}", active.join(",")))
        })
        .collect();
    tracing::info!(
        target: "keyboard_events",
        unseen = %ids.join(" "),
        look,
        sources = %sources.join(" "),
        "minigame: actions not seen on the right stick before (logged only: the mouse stays where it was)"
    );
}

/// (`key_down_in_title`). The action's held bit was not set while Alt was held (no Alt view was
/// taken, 2026-12-05 00:25), nor did Windows' key state show Alt under Wine. Alt switches the
pub(crate) fn reveal_hud_held() -> bool {
    let base = IMAGE.load(Ordering::Relaxed);
    base != 0 && key_down_in_title(base, u32::from(b'Z'))
}

pub(crate) fn unarmed_parts() -> (bool, bool) {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return (false, false);
    }
    (
        cond_active(base, joaat("INPUT_EMOTE_GREET")),
        cond_active(base, joaat("INPUT_OPEN_EMOTE_WHEEL")),
    )
}

pub(crate) fn key_for_pad_source(code: u32, negative: Option<bool>) -> Option<u32> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    source_actions(base, code)
        .into_iter()
        .filter(|&(_, a)| action_active(a))
        .find_map(|(id, _)| key_for_action(base, id, code, negative))
}

/// The key of action `id` in the binds file (its first written), or a deep key bound to it.
pub(crate) fn own_key_of(id: u32) -> Option<u32> {
    own_key(id)
}

fn own_key(id: u32) -> Option<u32> {
    first_key_of(id)
        .or_else(|| {
            DEEP.get()
                .and_then(|d| d.iter().find(|(_, ids)| ids.contains(&id)))
                .map(|(vk, _)| *vk)
        })
        // An action with no key of its own that took its button's home key.
        .or_else(|| HOMED.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|h| h.0 == id).map(|h| h.1))
        .map(real_key)
}

fn key_for_action(base: usize, id: u32, code: u32, negative: Option<bool>) -> Option<u32> {
    if let Some(vk) = own_key(id) {
        return Some(vk);
    }
    let in_menu = IN_MENU.load(Ordering::Relaxed);
    let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
    for (vk, play, menu) in map.iter() {
        let actions: Vec<u32> = if in_menu {
            menu.iter().chain(play.iter()).copied().collect()
        } else {
            play.clone()
        };
        if !actions.contains(&id) {
            continue;
        }
        let Some((first, sources)) = resolve_active_sources(base, &actions) else {
            continue;
        };
        let Some(&(source, _, value)) = sources.first() else {
            continue;
        };
        if first == id && source == code && negative.is_none_or(|n| n == (value < 0.0)) {
            return Some(*vk);
        }
    }
    None
}

pub(crate) fn aim_key() -> Option<u32> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    key_for_action(base, joaat("INPUT_AIM"), 0x3009, None)
}

/// Whether INPUT_AIM's key is down in the title's own keyboard state (right click by default).
pub(crate) fn aim_key_held() -> bool {
    let base = IMAGE.load(Ordering::Relaxed);
    base != 0 && aim_key().is_some_and(|vk| vk <= 0xff && key_down_in_title(base, vk))
}

pub(crate) fn audit_source(code: u32) -> Vec<(u32, Option<u32>, bool)> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return Vec::new();
    }
    source_actions(base, code)
        .into_iter()
        .filter(|&(_, a)| action_active(a))
        .map(|(id, _)| {
            let key = key_for_action(base, id, code, None);
            (id, key, key.is_some() && key == own_key(id))
        })
        .collect()
}

pub(crate) fn borrowed_prompt_key(audit: &[(u32, Option<u32>, bool)]) -> Option<(u32, Vec<u32>)> {
    let &(_, shown, own) = audit.iter().find(|e| e.1.is_some())?;
    let shown = shown?;
    if !own {
        return None;
    }
    let ids: Vec<u32> = audit
        .iter()
        .filter(|e| e.1 != Some(shown))
        .map(|e| e.0)
        .collect();
    (!ids.is_empty()).then_some((shown, ids))
}

// The title's own threads free and rebuild its arrays while ours walk them: read through the
// guard, 0 where nothing is mapped.
fn read8(at: usize) -> u8 {
    title::read(at).unwrap_or(0)
}

fn read32(at: usize) -> u32 {
    title::read(at).unwrap_or(0)
}

fn read(at: usize) -> usize {
    title::read(at).unwrap_or(0)
}

fn source_actions(base: usize, code: u32) -> Vec<(u32, usize)> {
    let Some(slot) = source_slot(base, code) else {
        return Vec::new();
    };
    let array = read(base + ACTION_ARRAY);
    let mut out = Vec::new();
    for list in [slot + 8, slot + 0x18] {
        let data = read(list + 8);
        for i in 0..(read32(list + 4) as usize).min(64) {
            let binding = read(data + 8 * i);
            let index = usize::from(title::read::<u16>(binding + 0x18).unwrap_or(0));
            let action = array + index * 0x160;
            out.push((read32(action + 0x128), action));
        }
    }
    out
}

pub(crate) fn hotwire_flags() -> [u32; 6] {
    const IDS: [u32; 6] = [
        HOTWIRE_ACTION,
        0xd155_cccb,
        0xbd20_44f6,
        0x1aaa_e62a,
        0x7e30_d44e,
        0x88a0_eb6e,
    ];
    let base = IMAGE.load(Ordering::Relaxed);
    IDS.map(|id| {
        let mut cached = 0;
        let action = if base == 0 {
            0
        } else {
            find_action(base, id, &mut cached)
        };
        if action == 0 {
            0
        } else {
            // SAFETY: the title's action, read only.
            unsafe { std::ptr::read_volatile((action + 0x158) as *const u32) }
        }
    })
}

pub(crate) fn minigame_now() -> bool {
    if IN_HOTWIRE.load(Ordering::Relaxed) {
        return true;
    }
    static CACHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return false;
    }
    let mut cached = CACHED.load(Ordering::Relaxed);
    let action = find_action(base, HOTWIRE_ACTION, &mut cached);
    CACHED.store(cached, Ordering::Relaxed);
    !IN_MENU.load(Ordering::Relaxed) && action_active(action)
}

/// The on-foot move actions (the left stick): INPUT_MOVE_LR, INPUT_MOVE_UD. Active in a menu
/// only where something moves freely in it: photo mode's camera (dev.rico.listen binding audit,
/// 2026-12-05: active there, not on the map nor in the pause menu).
const MOVE_LR: u32 = joaat("INPUT_MOVE_LR");
const MOVE_UD: u32 = joaat("INPUT_MOVE_UD");

fn free_move_stick(key: u32) -> Option<(u32, f32)> {
    match key {
        0x57 => Some((0x3011, -1.0)),
        0x53 => Some((0x3011, 1.0)),
        0x41 => Some((0x3010, -1.0)),
        0x44 => Some((0x3010, 1.0)),
        _ => None,
    }
}

pub static IN_FREE_MOVE: AtomicBool = AtomicBool::new(false);

fn free_move_menu(base: usize) -> bool {
    static CACHED: [std::sync::atomic::AtomicUsize; 2] =
        [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
    [MOVE_LR, MOVE_UD].iter().zip(&CACHED).any(|(&id, slot)| {
        let mut cached = slot.load(Ordering::Relaxed);
        let action = find_action(base, id, &mut cached);
        slot.store(cached, Ordering::Relaxed);
        action_active(action)
    })
}

fn minigame_key(key: u32) -> bool {
    matches!(key, 0x57 | 0x44 | 0x41 | 0x53)
}

static TAP_LEVEL: pengvin_probe::Mutex<(f32, Option<std::time::Instant>)> =
    pengvin_probe::Mutex::new((0.0, None));

const TAP_TOP: f32 = 0.5;

fn tap_level(add: f32) -> f32 {
    let (fall, now) = (crate::turn::tap_tune().1, std::time::Instant::now());
    let mut t = TAP_LEVEL.lock().unwrap_or_else(|p| p.into_inner());
    let dt =
        t.1.map_or(0.0, |was| now.duration_since(was).as_secs_f32().min(0.5));
    t.0 = ((t.0 - fall * dt).max(0.0) + add).min(TAP_TOP);
    t.1 = Some(now);
    t.0
}

pub fn minigame_left() -> (f32, f32) {
    let level = tap_level(0.0);
    if level <= 0.0 {
        return (0.0, 0.0);
    }
    let angle = (-0.25 + level) * std::f32::consts::TAU;
    (angle.cos(), angle.sin())
}

fn set_in_wheel(on: bool) {
    IN_WHEEL.store(on, Ordering::Relaxed);
    if !on {
        WEAPON_WHEEL.store(false, Ordering::Relaxed);
    }
}

static WEAPON_WHEEL: AtomicBool = AtomicBool::new(false);

fn weapon_wheel_open() -> bool {
    IN_WHEEL.load(Ordering::Relaxed) && WEAPON_WHEEL.load(Ordering::Relaxed)
}

/// A wheel's key opened one since its actions were last off: only then do the
/// wheel's own actions say it is open. In the first mission's boat the title
/// turned them on with no wheel open (its prompt to open one, session
/// play-1202-2047, 7 s before Tab): the mouse drove the wheel's held stick, and
/// a slight move turned the camera on and on.
static WHEEL_OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) static IN_VEHICLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

static WALKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static WHEEL_HOLD: pengvin_probe::Mutex<Option<(u32, std::time::Instant, std::time::Duration)>> =
    pengvin_probe::Mutex::new(None);

/// Off by default: the ramp's steps after the first reach the title only in the stand-in pad's reading ([`held_axes`]),
/// which it reads only while the pad is claimed, so steering stayed at the first steps (about a tenth of full lock).
struct SteerRamp {
    current: f32,
    target: f32,
    active: bool,
    last: Option<std::time::Instant>,
    ramp_ms: f32,
}

impl SteerRamp {
    const INITIAL_BITE: f32 = 0.28;

    const fn new(ramp_ms: f32) -> Self {
        Self {
            current: 0.0,
            target: 0.0,
            active: false,
            last: None,
            ramp_ms,
        }
    }

    fn configured_ms() -> f32 {
        crate::settings::settings().rico.steer_ramp_ms.get()
    }

    fn set_target(&mut self, target: f32, now: std::time::Instant, ramp_ms: f32) -> f32 {
        self.ramp_ms = ramp_ms;
        self.target = target.clamp(-1.0, 1.0);
        if self.target.abs() < 1e-4 || ramp_ms <= 0.0 {
            self.current = self.target;
            self.active = false;
            self.last = None;
            return self.current;
        }
        if self.current * self.target <= 0.0 {
            self.current = Self::INITIAL_BITE * self.target.signum();
        }
        self.active = (self.target - self.current).abs() > 1e-3;
        self.last = self.active.then_some(now);
        self.current
    }

    fn tick(&mut self, now: std::time::Instant) -> Option<f32> {
        if !self.active || self.ramp_ms <= 0.0 {
            return None;
        }
        let dt_s = self.last.map_or(0.016, |t| {
            now.saturating_duration_since(t)
                .as_secs_f32()
                .clamp(0.001, 0.1)
        });
        self.last = Some(now);
        let rate = (1.0 - Self::INITIAL_BITE) / (self.ramp_ms * 0.001);
        let diff = self.target - self.current;
        let step = rate * dt_s;
        if diff.abs() <= step {
            self.current = self.target;
            self.active = false;
            self.last = None;
        } else {
            self.current += diff.signum() * step;
        }
        Some(self.current)
    }

    fn reset(&mut self) {
        self.current = 0.0;
        self.target = 0.0;
        self.active = false;
        self.last = None;
    }
}

static STEER_RAMP: pengvin_probe::Mutex<SteerRamp> = pengvin_probe::Mutex::new(SteerRamp::new(110.0));

static RELAY_TARGET: pengvin_probe::Mutex<Option<(usize, Handler)>> = pengvin_probe::Mutex::new(None);

fn wheel_hold_active(now: std::time::Instant) -> bool {
    let hold = WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
    hold.is_some_and(|(_, since, delay)| now.saturating_duration_since(since) >= delay)
}

/// Walking alone said "menu" in scripted scenes (the first mission's boat), where the mouse then stepped as through a menu;
/// a menu is walking off with a menu's own action on.
fn context(play: bool, nav: bool, held: bool, radial: bool) -> (bool, bool) {
    let menu = !play && nav && !held;
    (menu, held || (!menu && radial))
}

fn in_menu_now(base: usize) -> bool {
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if array == 0 {
        return false;
    }
    let (mut play, mut nav) = (false, false);
    for a in (0..count).map(|i| array + i * 0x160) {
        let id = read32(a + 0x128);
        let active = read32(a + 0x158) & 2 != 0;
        if id == PLAY_ACTION {
            play = active;
        } else if active && MENU_ACTIONS.contains(&id) {
            nav = true;
        }
    }
    context(play, nav, false, false).0
}

fn find_action(base: usize, id: u32, cached: &mut usize) -> usize {
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if count == 0 || array == 0 {
        return 0;
    }
    if *cached == 0 || read32(*cached + 0x128) != id {
        *cached = (0..count)
            .map(|i| array + i * 0x160)
            .find(|&a| read32(a + 0x128) == id)
            .unwrap_or(0);
    }
    *cached
}

fn action_active(action: usize) -> bool {
    action != 0 && read32(action + 0x158) & 2 != 0
}

/// The title's own keyboard state: two tables of 256 bytes (one per key code, not 0 = down) at
/// title +0x9ab17e8, the current one by the index at +0x9ab1ae8; the keyboard device's update
/// (+0x5457890) sends a key's event when the two differ (Series 1.0.2.1). The mouse buttons are
/// in it as F13 to F17 (0x7c..0x80), the codes RICO gives them.
const KEY_TABLES: usize = 0x9ab_17e8;
const KEY_TABLE_INDEX: usize = 0x9ab_1ae8;

fn key_down_in_title(base: usize, vk: u32) -> bool {
    if vk > 0xff {
        return true;
    }
    // SAFETY: the title's keyboard tables in its image, read only.
    unsafe {
        let current = std::ptr::read_volatile((base + KEY_TABLE_INDEX) as *const u32) as usize & 1;
        std::ptr::read_volatile((base + KEY_TABLES + current * 0x100 + vk as usize) as *const u8)
            != 0
    }
}

/// Deep keys the code thinks are held but that are up in the title's own keyboard state in two
/// checks running (a release lost, e.g. in a menu's change of screen): released now. Without this the key's next
/// press was taken for a repeat and dropped, so Q / E switched the map's tabs once, then never.
fn prune_deep_held() {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    static STRIKES: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());
    let mut stale = Vec::new();
    {
        let mut held = DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner());
        let mut strikes = STRIKES.lock().unwrap_or_else(|p| p.into_inner());
        strikes.retain(|k| held.contains(k));
        held.retain(|&k| {
            let real = real_key(k);
            if matches!(real, 0x81 | 0x82) {
                return true;
            }
            if key_down_in_title(base, real) {
                strikes.retain(|&s| s != k);
                return true;
            }
            if strikes.contains(&k) {
                stale.push(k);
                strikes.retain(|&s| s != k);
                false
            } else {
                strikes.push(k);
                true
            }
        });
    }
    if stale.is_empty() {
        return;
    }
    if RELAY_TARGET
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some()
    {
        for &k in &stale {
            for code in deep_codes(k) {
                send_pad_event(code, 11, 0.0);
            }
        }
    }
    tracing::info!(target: "keyboard_events", keys = ?stale.iter().map(|k| format!("{k:#x}")).collect::<Vec<_>>(), "deep bind: keys held but physically up, released (a release was lost)");
}

fn watch_menus(base: usize) {
    let mut play_ptr = 0usize;
    let mut map_move_ptr = 0usize;
    let mut map_acc_ptr = 0usize;
    let mut veh_ptr = 0usize;
    let mut hotwire_ptr = 0usize;
    let mut rad_next_ptr = 0usize;
    let mut rad_prev_ptr = 0usize;
    let mut rad_tab_ptr = 0usize;
    let mut menu_ptrs = [0usize; MENU_ACTIONS.len()];
    let mut was_veh = false;
    let mut retranslate_tick = 0u32;
    loop {
        let ramp_running = STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner()).active;
        std::thread::sleep(std::time::Duration::from_millis(if ramp_running {
            16
        } else {
            50
        }));
        let now = std::time::Instant::now();
        if ramp_running {
            // The ramp's steps after the first reach the title in the stand-in
            // pad's reading only ([`held_axes`]), which it steers by: as
            // events of their own they put up its controller screen
            // ([`PENDING`]).
            STEER_RAMP
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tick(now);
        }
        prune_deep_held();
        let play = find_action(base, PLAY_ACTION, &mut play_ptr);
        if play == 0 {
            continue;
        }
        let radial = action_active(find_action(base, RADIAL_SLOT_NEXT, &mut rad_next_ptr))
            || action_active(find_action(base, RADIAL_SLOT_PREV, &mut rad_prev_ptr))
            || action_active(find_action(base, SELECT_NEXT_WHEEL, &mut rad_tab_ptr))
            || action_active(find_action(base, WEAPON_WHEEL_TAB, &mut 0));
        let navs: Vec<u32> = MENU_ACTIONS
            .iter()
            .zip(menu_ptrs.iter_mut())
            .filter_map(|(&id, cached)| action_active(find_action(base, id, cached)).then_some(id))
            .collect();
        let nav = !navs.is_empty();
        // (Not while the key is still down: the actions come on a frame or two after it.)
        if !radial
            && WHEEL_HOLD
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_none()
        {
            WHEEL_OPENED.store(false, Ordering::Relaxed);
        }
        let radial = radial && WHEEL_OPENED.load(Ordering::Relaxed);
        let (menu, wheel) = context(action_active(play), nav, wheel_hold_active(now), radial);
        let map_move = find_action(base, MAP_MOVE_ACTION, &mut map_move_ptr);
        let map_acc = find_action(base, MAP_ACCEPT_ACTION, &mut map_acc_ptr);
        let free_move = menu && free_move_menu(base);
        IN_FREE_MOVE.store(free_move, Ordering::Relaxed);
        let map = menu && !free_move && (action_active(map_move) || action_active(map_acc));
        let veh = !menu && action_active(find_action(base, VEH_ACCEL_ACTION, &mut veh_ptr));
        let hotwire = !menu && action_active(find_action(base, HOTWIRE_ACTION, &mut hotwire_ptr));
        let bound: Vec<u32> = if menu || wheel || crate::turn::in_alt_view() {
            Vec::new()
        } else {
            [0x3012u32, 0x3013]
                .into_iter()
                .flat_map(|code| source_actions(base, code))
                .filter(|&(_, a)| action_active(a))
                .map(|(id, _)| id)
                .collect()
        };
        if cfg!(feature = "diagnostics") {
            log_unseen_right_stick(base, &unseen_right_stick(&bound), bound.contains(&LOOK_LR));
        }
        let rotate = !menu && !wheel && !crate::turn::in_alt_view() && rotate_screen(rotate_prompt_up(), bound.contains(&LOOK_LR));
        IN_HOTWIRE.store(hotwire, Ordering::Relaxed);
        let minigame = hotwire || rotate;
        if IN_MINIGAME.swap(minigame, Ordering::Relaxed) != minigame {
            tracing::info!(target: "keyboard_events", minigame, hotwire, rotate, "input context changed: minigame");
            release_all_held(false);
            *TAP_LEVEL.lock().unwrap_or_else(|p| p.into_inner()) = (0.0, None);
            if !minigame && !menu {
                press_again(base, veh);
            }
        }

        let menu_changed = IN_MENU.swap(menu, Ordering::Relaxed) != menu;
        let map_changed = IN_MAP.swap(map, Ordering::Relaxed) != map;
        if map_changed {
            LEGEND_OPEN.store(false, Ordering::Relaxed);
        }
        let wheel_changed = IN_WHEEL.load(Ordering::Relaxed) != wheel;
        IN_WHEEL.store(wheel, Ordering::Relaxed);
        if IN_VEHICLE.swap(veh, Ordering::Relaxed) != veh {
            tracing::info!(target: "keyboard_events", veh, "input context changed: vehicle");
        }
        if menu_changed || map_changed || wheel_changed {
            tracing::info!(
                target: "keyboard_events",
                menu,
                map,
                wheel,
                veh,
                walking = action_active(play),
                menu_actions = ?navs.iter().map(|id| format!("{id:#010x}")).collect::<Vec<_>>(),
                "input context changed"
            );
        }
        if menu_changed {
            WALKING.store(false, Ordering::Relaxed);
            STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner()).reset();
            if !wheel {
                *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) = None;
                if menu {
                    release_all_held_into_menu();
                } else {
                    release_all_held(false);
                }
                if !menu {
                    press_again(base, veh);
                }
            }
        } else if veh != was_veh {
            if veh {
                WALKING.store(false, Ordering::Relaxed);
            } else {
                STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner()).reset();
            }
            retranslate_held(base, menu);
        } else if !menu && !wheel && !veh && !minigame {
            // On foot a held key follows its line: an action that comes on while the key is down
            // (walking, a few seconds after a save loads) takes the key from the one it went to.
            retranslate_tick += 1;
            if retranslate_tick.is_multiple_of(5) {
                retranslate_held(base, false);
            }
        }
        was_veh = veh;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HeldKey {
    key: u32,
    source: u32,
    axis: bool,
    value: f32,
}

static HELD: pengvin_probe::Mutex<Vec<HeldKey>> = pengvin_probe::Mutex::new(Vec::new());

fn is_trigger(source: u32) -> bool {
    matches!(source, 0x3009 | 0x300c)
}

fn axis_value(held: &[HeldKey], source: u32) -> f32 {
    let sum: f32 = held
        .iter()
        .filter(|h| h.source == source)
        .map(|h| h.value)
        .sum();
    if is_trigger(source) {
        sum.clamp(0.0, 1.0)
    } else {
        sum.clamp(-1.0, 1.0)
    }
}

fn button_down(held: &[HeldKey], source: u32) -> bool {
    held.iter().any(|h| h.source == source)
}

#[cfg(test)]
fn apply_press(
    held: &mut Vec<HeldKey>,
    key: u32,
    source: u32,
    axis: bool,
    value: f32,
    emit: impl FnMut(u32, u32, f32),
) {
    apply_press_many(held, key, &[(source, axis, value)], emit);
}

fn apply_press_many(
    held: &mut Vec<HeldKey>,
    key: u32,
    sources: &[(u32, bool, f32)],
    mut emit: impl FnMut(u32, u32, f32),
) {
    if held.iter().any(|h| h.key == key) || sources.is_empty() {
        return;
    }
    for &(source, axis, value) in sources {
        if axis {
            let before = axis_value(held, source);
            held.push(HeldKey {
                key,
                source,
                axis,
                value,
            });
            let after = axis_value(held, source);
            if (after - before).abs() > 1e-4 {
                emit(source, 3, after);
            }
        } else {
            let was_down = button_down(held, source);
            held.push(HeldKey {
                key,
                source,
                axis,
                value,
            });
            if !was_down {
                emit(source, 7, 1.0);
            }
        }
    }
}

fn apply_release(held: &mut Vec<HeldKey>, key: u32, mut emit: impl FnMut(u32, u32, f32)) {
    let mut touched: Vec<(u32, bool, f32, bool)> = Vec::new();
    for h in held.iter().filter(|h| h.key == key) {
        if !touched.iter().any(|t| t.0 == h.source) {
            let before_val = if h.axis {
                axis_value(held, h.source)
            } else {
                0.0
            };
            let was_down = if !h.axis {
                button_down(held, h.source)
            } else {
                false
            };
            touched.push((h.source, h.axis, before_val, was_down));
        }
    }
    if touched.is_empty() {
        return;
    }
    held.retain(|h| h.key != key);
    for (source, axis, before_val, was_down) in touched {
        if axis {
            let after = axis_value(held, source);
            if (after - before_val).abs() > 1e-4 {
                emit(source, 3, after);
            }
        } else if was_down && !button_down(held, source) {
            emit(source, 11, 0.0);
        }
    }
}

/// Sent at once, on their own, any of them put up the title's "controller
/// disconnected" screen within 50 ms, and it stayed while the key was held.
/// screen. A key's own pad event followed by the key's event never did; the
/// two the other way round did at every press, W's too. The title's thread
/// is not it: the keyboard's events come on several of its threads.
static PENDING: pengvin_probe::Mutex<Vec<Event>> = pengvin_probe::Mutex::new(Vec::new());

fn send_pad_event(source: u32, kind: u32, value: f32) {
    PENDING
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(Event {
            source: source << 8 | PAD_INDEX,
            kind,
            extra: 0,
            value,
        });
}

/// A pad event sent at once (this fork): for a key's own pad events, sent inside that key's
/// event ahead of the key itself (the order upstream found never shows the controller screen),
fn send_pad_event_now(object: usize, handler: Handler, source: u32, kind: u32, value: f32) {
    let ev = Event {
        source: source << 8 | PAD_INDEX,
        kind,
        extra: 0,
        value,
    };
    // SAFETY: the title's event buffer handler locks object+8 internally before appending.
    unsafe { handler(object as *mut c_void, &ev) };
}

fn flush(event: &Event) {
    if event.kind == 11 {
        let _held = HELD.lock().unwrap_or_else(|p| p.into_inner());
        DOWN.lock().unwrap_or_else(|p| p.into_inner()).retain(|&key| key != event.source >> 8);
    }
    let events = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|p| p.into_inner()));
    if events.is_empty() {
        return;
    }
    let Some((object, handler)) = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) else {
        return;
    };
    for ev in &events {
        // SAFETY: the title's event buffer handler locks object+8 internally before appending.
        unsafe { handler(object as *mut c_void, ev) };
    }
}

fn press_again(base: usize, veh: bool) {
    if SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || RELAY_TARGET
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_none()
    {
        return;
    }
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    let down = DOWN.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if down.is_empty() {
        return;
    }
    let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
    for key in down {
        if held.iter().any(|h| h.key == key) || (arrows_are_dpad() && ARROWS.contains(&key)) {
            continue;
        }
        let Some((_, play, _)) = map.iter().find(|(k, _, _)| *k == key) else {
            continue;
        };
        if matches!(play.first(), Some(&WALK_TOGGLE | &WALK_HOLD)) {
            continue;
        }
        let Some((id, sources)) = resolve_active_sources(base, play) else {
            continue;
        };
        let sources = signed(key, id, sources);
        if matches!(id, OPEN_WHEEL_ACTION | OPEN_EMOTE_WHEEL | SELECT_ITEM_WHEEL)
            || (is_radio(id) && veh)
        {
            continue;
        }
        apply_press_many(&mut held, key, &sources, |src, kind, val| {
            send_pad_event(src, kind, val)
        });
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), action = format_args!("{id:#010x}"), "key still down pressed again on return to play");
    }
}

static NUMPAD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

static MAP_WASD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn map_wasd() -> (f32, f32) {
    let b = MAP_WASD.load(Ordering::Relaxed);
    let on = |bit: u8| f32::from(u8::from(b & (1 << bit) != 0));
    (on(3) - on(2), on(0) - on(1))
}

fn numpad_stick() -> (f32, f32) {
    let b = NUMPAD.load(Ordering::Relaxed);
    let on = |bit: u8| f32::from(u8::from(b & (1 << bit) != 0));
    (on(3) - on(2), on(0) - on(1))
}

/// The title's last input source (title 0x14ab7b114, `code << 8 | device`: keyboard 0, first
/// pad 1), found by snapshots after keyboard and pad inputs: after number pad 0 it held 0x6000, after the right stick's click
/// 0x300d01. The input frame (0x142232ff0) keeps it until an input event replaces it, and the
/// title takes the device in its low byte for the device in use (on the map it reads the pad's
/// sticks only while that is the pad, seen in the title).
const LAST_SOURCE: usize = 0xab7_b114;

/// The first pad's "connected" byte (its RAGE device 0x149ab1ce0 + 0x45c, what the
/// controller-disconnected check 0x142234800 asks through vtable +0x38 = 0x140329950). The pad
/// update 0x1407a4150 sets it each frame from the player's paired devices; a pad is paired once
/// its reading has a button down (seen in the title with a watch on the byte).
const PAD_CONNECTED: usize = 0x9ab_213c;

pub fn mouse_device_on() -> bool {
    crate::enabled() && crate::settings::settings().rico.mouse_device
}

static PAIR_TAP: pengvin_probe::Mutex<Option<std::time::Instant>> = pengvin_probe::Mutex::new(None);

pub fn pair_tap_active() -> bool {
    PAIR_TAP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(150))
}

/// Takes the stand-in pad for the title's device in use, once it is paired. The key's or mouse
/// button's device it replaces is kept for [`give_back_pad_device`].
pub fn claim_pad_device() {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: the title's own image data, a byte it reads (pad 1's connected byte).
    let paired = unsafe { ((base + PAD_CONNECTED) as *const u8).read_volatile() } != 0;
    static PAIRED: AtomicU8 = AtomicU8::new(2);
    if PAIRED.load(Ordering::Relaxed) != u8::from(paired)
        && PAIRED.swap(u8::from(paired), Ordering::Relaxed) != u8::from(paired)
    {
        tracing::info!(
            target: "keyboard_events",
            paired,
            "the player's pad pairs with the title, or is let go: its own connected byte"
        );
    }
    if !paired {
        let mut tap = PAIR_TAP.lock().unwrap_or_else(|p| p.into_inner());
        if tap.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(2)) {
            *tap = Some(std::time::Instant::now());
            tracing::info!(target: "keyboard_events", "stand-in pad not paired with the player: one right stick click in its reading pairs it");
        }
        // The pad is taken for the device in use only once it is paired: taken a frame before,
        // the title flashed its controller-disconnected screen once (seen in the title).
        return;
    }
    *LAST_CLAIM.lock().unwrap_or_else(|p| p.into_inner()) = Some(std::time::Instant::now());
    let at = (base + LAST_SOURCE) as *mut u32;
    // SAFETY: the title's own image data, an aligned u32 it reads and writes the same way.
    let before = unsafe { at.read_volatile() };
    let pad = 0x3012 << 8 | PAD_INDEX;
    if before != pad {
        // SAFETY: as above.
        unsafe { at.write_volatile(pad) };
        if is_keys_source(before) {
            let _ = CLAIMED_FROM.compare_exchange(0, before, Ordering::Relaxed, Ordering::Relaxed);
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed).is_multiple_of(50)
        {
            tracing::info!(target: "keyboard_events", before = format_args!("{before:#x}"), now = format_args!("{pad:#x}"), "mouse on a wheel / the map: the pad taken for the device in use");
        }
    }
}

/// The key's or mouse button's device in use a claim replaced (0: none since the last give-back).
static CLAIMED_FROM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_CLAIM: pengvin_probe::Mutex<Option<std::time::Instant>> = pengvin_probe::Mutex::new(None);

/// How long after the last claim the pad is still the screen's: claims come every poll while a
/// wheel, the map's keys, a minigame's stick or a flick holds it.
const CLAIM_GRACE: std::time::Duration = std::time::Duration::from_millis(100);

/// Whether a device-in-use source is a key's or a mouse button's (`vk << 8`), not a pad's.
pub fn is_keys_source(source: u32) -> bool {
    source != 0 && source >> 8 < 0x3000
}

/// In play, once nothing has claimed the pad for [`CLAIM_GRACE`] and no real controller was used
/// last: gives the title's device in use back to the key's or mouse button's device the claim
/// replaced, while the stand-in pad is still it. Left with the pad, the title reads the mouse's stick as a held right stick.
pub fn give_back_pad_device() {
    if CLAIMED_FROM.load(Ordering::Relaxed) == 0 {
        return;
    }
    if pad_first() {
        // A real controller was used last: the pad is the player's, not ours to give back.
        CLAIMED_FROM.store(0, Ordering::Relaxed);
        return;
    }
    if LAST_CLAIM.lock().unwrap_or_else(|p| p.into_inner()).is_some_and(|at| at.elapsed() < CLAIM_GRACE) {
        return;
    }
    let keys = CLAIMED_FROM.swap(0, Ordering::Relaxed);
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || keys == 0 {
        return;
    }
    let at = (base + LAST_SOURCE) as *mut u32;
    // SAFETY: the title's own image data, an aligned u32 it reads and writes the same way.
    let now = unsafe { at.read_volatile() };
    if is_keys_source(now) || now & 0xff != PAD_INDEX {
        return;
    }
    // SAFETY: as above.
    unsafe { at.write_volatile(keys) };
    tracing::info!(target: "keyboard_events", before = format_args!("{now:#x}"), now = format_args!("{keys:#x}"), "the device in use given back to the keys");
}

/// The keys reach the title as events of the pad's sources while its reading stays at rest, so the title took the keyboard
/// for the device in use and showed its controller-disconnected screen; with the keys in the reading too, the pad stays in use.
/// took the keyboard for the device in use: in the first mission's boat,
/// steering with A or D, it turned walking off and only its cursor's accept on
/// use while they are. Axes only: a value given twice is the same value, a
/// button pressed twice is two presses.
pub fn held_axes() -> [f32; 6] {
    let (nx, ny) = numpad_stick();
    let (mx, my) = map_wasd();
    if (mx, my) != (0.0, 0.0) {
        // The map reads the pad's sticks only while the pad is the device in use.
        claim_pad_device();
        return [mx, my, nx, ny, 0.0, 0.0];
    }
    let held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    if IN_HOTWIRE.load(Ordering::Relaxed) && !IN_MENU.load(Ordering::Relaxed) {
        let (lx, ly) = minigame_left();
        return [
            lx,
            ly,
            (axis_value(&held, 0x3012) + nx).clamp(-1.0, 1.0),
            (-axis_value(&held, 0x3013) + ny).clamp(-1.0, 1.0),
            axis_value(&held, 0x3009),
            axis_value(&held, 0x300c),
        ];
    }
    if held.is_empty() {
        return [0.0, 0.0, nx, ny, 0.0, 0.0];
    }
    let in_veh = IN_VEHICLE.load(Ordering::Relaxed);
    let walk = WALKING.load(Ordering::Relaxed) && !in_veh && !IN_MENU.load(Ordering::Relaxed);
    let stick = |source: u32| {
        let v = axis_value(&held, source);
        if walk { v * WALK_SCALE } else { v }
    };
    let lx = {
        let ramp = STEER_RAMP.lock().unwrap_or_else(|p| p.into_inner());
        if in_veh && ramp.active {
            ramp.current
        } else {
            stick(0x3010)
        }
    };
    [
        lx,
        -stick(0x3011),
        (axis_value(&held, 0x3012) + nx).clamp(-1.0, 1.0),
        (-axis_value(&held, 0x3013) + ny).clamp(-1.0, 1.0),
        axis_value(&held, 0x3009),
        axis_value(&held, 0x300c),
    ]
}

/// Into a menu it runs the title's buffer handler, title code that reads its thread's TLS
/// through `gs:[0x58]`: only on a thread with a TEB ([`release_all_held_into_menu`]).
fn release_all_held(into_menu: bool) {
    let Some((object, handler)) = *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) else {
        return;
    };
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    let keys: Vec<u32> = held.iter().map(|h| h.key).collect();
    for k in keys {
        apply_release(&mut held, k, |source, kind, value| {
            if into_menu {
                let ev = Event {
                    source: source << 8 | PAD_INDEX,
                    kind,
                    extra: 0,
                    value,
                };
                // SAFETY: the title's event buffer handler locks object+8 internally before appending.
                unsafe { handler(object as *mut c_void, &ev) };
            } else {
                send_pad_event(source, kind, value);
            }
        });
    }
}

/// [`release_all_held`] into a menu from the menu watch ([`watch_menus`]), which has no TEB: on
/// a thread of its own that gets one, joined, so the keys are let go before the watch goes on as
/// when it sent them itself. From the watch the handler took a SIGSEGV at title +0x4b52 (`mov
/// rax, gs:[0x58]`) on the bar's menu opened with E. If the thread does not start,
/// the release goes with the next key ([`PENDING`]).
fn release_all_held_into_menu() {
    let started = pengvin_win32::thread::spawn_with_teb(
        pengvin_linux::thread::Class::Io,
        "menu release",
        0,
        || release_all_held(true),
    );
    match started {
        Ok(thread) => match thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(code)) => {
                tracing::warn!(target: "keyboard_events", code, "the menu's key release thread was ended by ExitThread");
            }
            Err(_) => tracing::warn!(target: "keyboard_events", "the menu's key release panicked"),
        },
        Err(e) => {
            tracing::warn!(target: "keyboard_events", "no thread for the menu's key release ({e}): sent with the next key");
            release_all_held(false);
        }
    }
}

/// A held key's moves between its line's actions this hold: `(key, from, to, when)`, the last one
/// per key, and the sources it may not move to again (`bounced`).
struct Moves {
    last: Vec<(u32, Vec<u32>, Vec<u32>, std::time::Instant)>,
    bounced: Vec<(u32, Vec<u32>)>,
}

static MOVES: pengvin_probe::Mutex<Moves> =
    pengvin_probe::Mutex::new(Moves { last: Vec::new(), bounced: Vec::new() });

/// Within this of a move A to B, a move back B to A says B ended because the key left A.
const BOUNCE: std::time::Duration = std::time::Duration::from_secs(3);

impl Moves {
    /// Whether the held key may move `from` -> `to` now; records the move if so. A move back
    /// within [`BOUNCE`] of the move that left `to` for `from` marks `from` bounced: the action
    /// there came on because the key held `to`, and it ended when the key left (the binoculars:
    /// raised by right click's L2, they put an L1 action on right click's line). The key does
    /// not go there again this hold.
    fn may_move(&mut self, key: u32, from: &[u32], to: &[u32], now: std::time::Instant) -> bool {
        if self.bounced.iter().any(|(k, s)| *k == key && s == to) {
            return false;
        }
        let back = self.last.iter().any(|(k, f, t, at)| {
            *k == key && f == to && t == from && now.duration_since(*at) < BOUNCE
        });
        if back {
            self.bounced.push((key, from.to_vec()));
        }
        self.last.retain(|(k, ..)| *k != key);
        self.last.push((key, from.to_vec(), to.to_vec(), now));
        true
    }

    /// Forgets the keys no longer held.
    fn keep(&mut self, held: &[u32]) {
        self.last.retain(|(k, ..)| held.contains(k));
        self.bounced.retain(|(k, _)| held.contains(k));
    }
}

/// Whether a held home key is on its own button with an action of that button still on: it
/// stays there. A home key stands for its button (`PAD_L2 = RightClick`), and another action of
/// its line coming on (the binoculars, raised by right click's INPUT_AIM on L2, put 0x6777b840 on
/// L1 ahead of it) does not take it off while its button's action holds.
fn holds_home_button(base: usize, key: u32, from: &[u32], actions: &[u32]) -> bool {
    let Some(button) = HOME_KEYS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|&&(_, vk)| vk == key)
        .map(|&(button, _)| button)
    else {
        return false;
    };
    from == [button]
        && actions.iter().any(|&id| {
            resolve_active_sources(base, &[id]).is_some_and(|(_, sources)| sources.iter().any(|s| s.0 == button))
        })
}

fn retranslate_held(base: usize, in_menu: bool) {
    if RELAY_TARGET
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_none()
    {
        return;
    }
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    let mut keys: Vec<u32> = Vec::new();
    for h in held.iter() {
        if !keys.contains(&h.key) {
            keys.push(h.key);
        }
    }
    let mut moves = MOVES.lock().unwrap_or_else(|p| p.into_inner());
    moves.keep(&keys);
    if held.is_empty() {
        return;
    }
    let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
    for key in keys {
        let Some((_, play, menu)) = map.iter().find(|(k, _, _)| *k == key) else {
            continue;
        };
        let actions: Vec<u32> = if in_menu {
            menu.iter().chain(play.iter()).copied().collect()
        } else {
            play.clone()
        };
        let Some((id, new_sources)) = resolve_active_sources(base, &actions) else {
            continue;
        };
        let old_sources: Vec<(u32, bool, f32)> = held
            .iter()
            .filter(|h| h.key == key)
            .map(|h| (h.source, h.axis, h.value))
            .collect();
        let same = old_sources.len() == new_sources.len()
            && old_sources
                .iter()
                .zip(new_sources.iter())
                .all(|(a, b)| a.0 == b.0 && a.1 == b.1 && (a.2 - b.2).abs() <= 1e-4);
        if same {
            continue;
        }
        let from: Vec<u32> = old_sources.iter().map(|s| s.0).collect();
        let to: Vec<u32> = new_sources.iter().map(|s| s.0).collect();
        if holds_home_button(base, key, &from, &actions) {
            continue;
        }
        if !moves.may_move(key, &from, &to, std::time::Instant::now()) {
            continue;
        }
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), from = ?from.iter().map(|s| format!("{s:#x}")).collect::<Vec<_>>(), to = ?to.iter().map(|s| format!("{s:#x}")).collect::<Vec<_>>(), action = format_args!("{id:#010x}"), bounced = moves.bounced.iter().any(|(k, _)| *k == key), "held key re-sent: its line's active action changed");
        apply_release(&mut held, key, |src, kind, val| {
            send_pad_event(src, kind, val)
        });
        apply_press_many(&mut held, key, &new_sources, |src, kind, val| {
            send_pad_event(src, kind, val)
        });
    }
}

const fn joaat(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i].to_ascii_lowercase();
        h = h.wrapping_add(c as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

fn key_code(name: &str) -> Option<u32> {
    let n = name.trim();
    let named = match n.to_ascii_lowercase().as_str() {
        "space" => 0x20,
        "shift" => 0xa0,
        "rightshift" => 0xa1,
        "ctrl" => 0xa2,
        "rightctrl" => 0xa3,
        "alt" => 0xa4,
        "rightalt" => 0xa5,
        "tab" => 0x09,
        "esc" => 0x1b,
        "enter" => 0x0d,
        "backspace" => 0x08,
        "capslock" => 0x14,
        "insert" => 0x2d,
        "delete" => 0x2e,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "arrowup" => 0x26,
        "arrowdown" => 0x28,
        "arrowleft" => 0x25,
        "arrowright" => 0x27,
        "comma" => 0xbc,
        "period" => 0xbe,
        "minus" => 0xbd,
        "equals" => 0xbb,
        "leftbracket" => 0xdb,
        "rightbracket" => 0xdd,
        "semicolon" => 0xba,
        "quote" => 0xde,
        "slash" => 0xbf,
        "backslash" => 0xdc,
        "backquote" => 0xc0,
        "leftclick" => 0x7c,
        "rightclick" => 0x7d,
        "middleclick" => 0x7e,
        "mouse4" => 0x7f,
        "mouse5" => 0x80,
        "wheelup" => 0x81,
        "wheeldown" => 0x82,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    let up = n.to_ascii_uppercase();
    if up.len() == 1 && up.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(u32::from(up.as_bytes()[0]));
    }
    if let Some(f) = up
        .strip_prefix('F')
        .and_then(|d| d.parse::<u32>().ok())
        .filter(|f| (1..=12).contains(f))
    {
        return Some(0x6f + f);
    }
    if let Some(d) = up
        .strip_prefix("NUMPAD")
        .and_then(|d| d.parse::<u32>().ok())
        .filter(|d| *d <= 9)
    {
        return Some(0x60 + d);
    }
    None
}

fn parse_native_keys(text: &str) -> Vec<KeyEntry> {
    let ids = |s: &str| -> Vec<u32> {
        s.split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| a.strip_prefix('-').unwrap_or(a))
            .map(|a| match a.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).unwrap_or(0),
                None => joaat(a),
            })
            .filter(|&id| id != 0)
            .collect()
    };
    text.lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .filter_map(|l| {
            let (key, actions) = l.split_once('=')?;
            let key = key_code(key)?;
            let (play, menu) = actions.split_once('|').unwrap_or((actions, ""));
            let (play, menu) = (ids(play), ids(menu));
            (!play.is_empty() || !menu.is_empty()).then_some((key, play, menu))
        })
        .collect()
}

/// The (key, action) pairs of a native keys text written "-ACTION": the key drives that axis action
/// on its negative half (W and A on the movement axes, whose pad binding is the whole stick).
fn negated_axes(text: &str) -> Vec<(u32, u32)> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .filter_map(|l| {
            let (key, actions) = l.split_once('=')?;
            Some((key_code(key)?, actions))
        })
        .flat_map(|(key, actions)| {
            actions
                .split([',', '|'])
                .filter_map(|a| a.trim().strip_prefix('-'))
                .map(|a| match a.strip_prefix("0x") {
                    Some(hex) => u32::from_str_radix(hex, 16).unwrap_or(0),
                    None => joaat(a),
                })
                .filter(|&id| id != 0)
                .map(move |id| (key, id))
                .collect::<Vec<_>>()
        })
        .collect()
}

static NEGATED: std::sync::OnceLock<Vec<(u32, u32)>> = std::sync::OnceLock::new();

/// `sources` of action `id` as key `vk` sends them: an axis the native keys negate for that key
/// pushed the other way.
fn signed(vk: u32, id: u32, mut sources: Vec<(u32, bool, f32)>) -> Vec<(u32, bool, f32)> {
    if NEGATED.get().is_some_and(|n| n.contains(&(vk, id))) {
        for s in sources.iter_mut().filter(|s| s.1) {
            s.2 = -s.2;
        }
    }
    sources
}

fn is_axis(source: u32) -> bool {
    matches!(source, 0x3009 | 0x300c | 0x3010..=0x3013)
}

/// Chord/combo binding entry vtable (`0x1465B4E00`, e.g. `INPUT_SPECIAL_ABILITY` = `L3 + R3`,
/// `INPUT_SELECT_ITEM_WHEEL` = `RB + DDown`): ALL pad sources in `desc` must be held together.
const CHORD_ENTRY_VTABLE: usize = 0x65b_4e00;

fn resolve_active_sources(base: usize, actions: &[u32]) -> Option<(u32, Vec<(u32, bool, f32)>)> {
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if count == 0 || array == 0 {
        return None;
    }
    for &id in actions {
        let Some(action) = (0..count)
            .map(|i| array + i * 0x160)
            .find(|&a| read32(a + 0x128) == id)
        else {
            continue;
        };
        if read32(action + 0x158) & 2 == 0 || read32(action + 4) == 0 || read(action + 8) == 0 {
            continue;
        }
        // The first binding with a pad record, not just the first binding: a key's own binding
        // put first (`reorder`, keys in use) has none, and the arrow keys then sent nothing for
        // the menus' up / down, whose first binding is the wheel's (photo mode).
        let list = read(action + 8);
        for b in 0..(read32(action + 4) as usize).min(16) {
            let entry = read(list + 8 * b);
            let desc = if entry == 0 { 0 } else { read(entry + 0x10) };
            let rec_count = if desc == 0 {
                0
            } else {
                read32(desc + 4) as usize
            };
            if rec_count == 0 {
                continue;
            }
            let is_chord = read(entry) == base + CHORD_ENTRY_VTABLE;
            let records = read(desc + 8);
            let mut out: Vec<(u32, bool, f32)> = Vec::new();
            for r in 0..rec_count {
                let rec = records + r * 12;
                let (source, flags) = (read32(rec), read32(rec + 8) & 0xff);
                if !(0x3000..=0x3013).contains(&source) {
                    continue;
                }
                if out.iter().any(|&(s, _, _)| s == source) {
                    continue;
                }
                let axis = is_axis(source);
                let value = if axis && flags == 1 { -1.0 } else { 1.0 };
                out.push((source, axis, value));
                if !is_chord {
                    break;
                }
            }
            if !out.is_empty() {
                return Some((id, out));
            }
        }
    }
    None
}

/// A radio key (one the binds give INPUT_VEH_NEXT_RADIO or INPUT_VEH_RADIO_WHEEL: Z, Period, or a
/// key of the player's) in a vehicle: held past [`RADIO_HOLD`], d-pad left (held: the radio menu;
/// in a car both radio actions are off and the d-pad is what opens it); tapped, the d-pad button of
/// its other action that is on (Z: INPUT_REVEAL_HUD on d-pad down, the HUD and the objective), else
/// a d-pad left tap (the next station). A key press
/// comes once, with no repeats while it is held, so the hold is timed by the pad's poll and both
/// buttons go in the stand-in pad's reading ([`radio_key_buttons`]), as the arrows' d-pad does.
const RADIO_HOLD: std::time::Duration = std::time::Duration::from_millis(175);
/// How long a tap holds its button in the reading: polls come every frame or so.
const RADIO_TAP: std::time::Duration = std::time::Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq)]
enum RadioZ {
    Idle,
    Down { key: u32, at: std::time::Instant, tap: u32 },
    Radio { key: u32 },
    Tap { until: std::time::Instant, source: u32 },
}

impl RadioZ {
    /// `tap`: the d-pad source a tap of the key holds.
    fn press(&mut self, key: u32, tap: u32, now: std::time::Instant) {
        if !matches!(*self, Self::Down { key: k, .. } | Self::Radio { key: k } if k == key) {
            *self = Self::Down { key, at: now, tap };
        }
    }

    /// Whether the release was this key's.
    fn release(&mut self, key: u32, now: std::time::Instant) -> bool {
        match *self {
            Self::Down { key: k, at, tap } if k == key => {
                *self = if now.duration_since(at) < RADIO_HOLD {
                    Self::Tap { until: now + RADIO_TAP, source: tap }
                } else {
                    Self::Idle
                };
                true
            }
            Self::Radio { key: k } if k == key => {
                *self = Self::Idle;
                true
            }
            _ => false,
        }
    }

    fn holds(&self, key: u32) -> bool {
        matches!(*self, Self::Down { key: k, .. } | Self::Radio { key: k } if k == key)
    }

    /// (a tap's d-pad source, d-pad left held) in the reading now.
    fn buttons(&mut self, now: std::time::Instant) -> (Option<u32>, bool) {
        match *self {
            Self::Down { key, at, .. } if now.duration_since(at) >= RADIO_HOLD => {
                *self = Self::Radio { key };
                (None, true)
            }
            Self::Radio { .. } => (None, true),
            Self::Tap { until, source } if now < until => (Some(source), false),
            Self::Tap { .. } => {
                *self = Self::Idle;
                (None, false)
            }
            _ => (None, false),
        }
    }
}

static RADIO_Z: pengvin_probe::Mutex<RadioZ> = pengvin_probe::Mutex::new(RadioZ::Idle);

pub fn radio_wheel_held() -> bool {
    matches!(*RADIO_Z.lock().unwrap_or_else(|p| p.into_inner()), RadioZ::Radio { .. })
}

/// The radio key's buttons for the stand-in pad's reading, each poll: (a tap's d-pad source
/// 0x3000..=0x3003, d-pad left held).
pub fn radio_key_buttons() -> (Option<u32>, bool) {
    RADIO_Z
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .buttons(std::time::Instant::now())
}

fn radio_held(key: u32) -> bool {
    RADIO_Z.lock().unwrap_or_else(|p| p.into_inner()).holds(key)
}

/// Whether `key` is a radio key: the binds give it a radio action.
fn is_radio_key(key: u32) -> bool {
    BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .any(|(id, keys)| is_radio(*id) && keys.contains(&key))
}

/// The d-pad source a tap of radio key `key` holds: that of its first other bound action that is
/// on, if it is on the d-pad, else d-pad left (the next station).
fn radio_tap_source(base: usize, key: u32) -> u32 {
    let others: Vec<u32> = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(id, keys)| !is_radio(*id) && keys.contains(&key))
        .map(|(id, _)| *id)
        .collect();
    let source = if base == 0 {
        None
    } else {
        resolve_active_sources(base, &others).and_then(|(_, sources)| sources.first().map(|s| s.0))
    };
    source.filter(|s| (0x3000..=0x3003).contains(s)).unwrap_or(DPAD_LEFT)
}

/// The pad's d-pad left (the title's picture table +0x619d170: 0x3003 is its left arrow).
const DPAD_LEFT: u32 = 0x3003;

/// The yaw actions of planes and helicopters (the rudder).
const YAW_ACTIONS: [u32; 4] = [
    joaat("INPUT_VEH_PLANE_YAW_LEFT"),
    joaat("INPUT_VEH_FLY_YAW_LEFT"),
    joaat("INPUT_VEH_PLANE_YAW_RIGHT"),
    joaat("INPUT_VEH_FLY_YAW_RIGHT"),
];

/// Whether `key` is bound to a yaw action that is on: in a plane Z is the rudder, not the radio
/// (the radio key's press went to [`RadioZ`] in every vehicle, and Z never yawed a plane).
fn yaw_key(base: usize, key: u32) -> bool {
    if base == 0 {
        return false;
    }
    let ids: Vec<u32> = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(id, keys)| YAW_ACTIONS.contains(id) && keys.contains(&key))
        .map(|(id, _)| *id)
        .collect();
    ids.into_iter().any(|id| action_active(find_action(base, id, &mut 0)))
}

/// Whether the key's event is a radio key's in a vehicle ([`RadioZ`]), and so not its deep binds':
/// on foot, and in menus, the key does its binds.
fn radio_key(key: u32, kind: u32) -> bool {
    let now = std::time::Instant::now();
    let mut z = RADIO_Z.lock().unwrap_or_else(|p| p.into_inner());
    if kind == 11 {
        return z.release(key, now);
    }
    if kind != 7 {
        return z.holds(key);
    }
    if !is_radio_key(key) {
        return z.holds(key);
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let veh = IN_VEHICLE.load(Ordering::Relaxed);
    let menu = IN_MENU.load(Ordering::Relaxed);
    if !veh || menu || yaw_key(base, key) {
        return z.holds(key);
    }
    let tap = radio_tap_source(base, key);
    if cfg!(feature = "diagnostics") {
        let radio_on = base != 0 && action_active(find_action(base, VEH_RADIO_ACTION, &mut 0));
        let wheel_on = base != 0 && action_active(find_action(base, VEH_RADIO_WHEEL, &mut 0));
        tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), radio_on, wheel_on, tap = format_args!("{tap:#x}"), "radio key: a press in a vehicle");
    }
    z.press(key, tap, now);
    true
}

/// Deep bindings (`input.key_binds = { keys = "Space=INPUT_JUMP,INPUT_VEH_HANDBRAKE;F=INPUT_..." }`): each
/// key gets a source of its own in the title's input system, code `DEEP_BASE | vk` (an unused
/// code of the pad's class, which the title's buffer lets through), and that source is added
/// only to the actions named for it. The key then does those actions and nothing else: it is
static DEEP: std::sync::OnceLock<Vec<(u32, Vec<u32>)>> = std::sync::OnceLock::new();
/// A deep bind in `BINDS`: the key's virtual-key code with this mark. Its real source code is
/// made at activation from the action's own first button: `vk << 16 | button` (Space on JUMP's
/// A, 0x3006: 0x203006). The game's logic reads the button from the low bits, so it takes the
/// press as that button, while the source is the key's own and bound only where asked.
const DEEP_MARK: u32 = 0x8000_0000;
/// The low bits of every key's source code: the pad's class (0x3000, which the title's buffer
/// lets through), a button number no pad has.
const DEEP_LOW: u32 = 0x30ff;
static DEEP_HELD: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());
static DEEP_CODES: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());

fn deep_codes(vk: u32) -> Vec<u32> {
    DEEP_CODES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(k, _)| *k == vk)
        .map(|&(_, c)| c)
        .collect()
}

pub(crate) fn parse_deep_binds(spec: &str) -> Result<Vec<(u32, Vec<u32>)>, String> {
    let mut keys: Vec<(u32, Vec<u32>)> = Vec::new();
    for bind in spec.split(';').filter(|bind| !bind.trim().is_empty()) {
        let (key, actions) = bind
            .split_once('=')
            .ok_or_else(|| format!("`{bind}` is not KEY=ACTION,ACTION"))?;
        let vk = key_code(key.trim()).ok_or_else(|| format!("`{}` is not a key", key.trim()))?;
        let ids = actions
            .split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| match a.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).ok().ok_or_else(|| format!("`{a}` is not an action")),
                None if a.starts_with("INPUT_") => Ok(joaat(a)),
                None => Ok(joaat(&format!("INPUT_{a}"))),
            })
            .collect::<Result<Vec<u32>, String>>()?;
        if ids.is_empty() {
            return Err(format!("`{bind}` names no action"));
        }
        if let Some((_, saved)) = keys.iter_mut().find(|(key, _)| *key == vk) {
            saved.extend(ids);
        } else {
            keys.push((vk, ids));
        }
    }
    Ok(keys)
}

/// A key's conditions: "K unless A + B" (blocked while any is active), "K if A + B" (only while all
/// are), or both, "K if A unless B". "exclusive A" is A held exclusive by a screen, not A active.
/// Up to four in all; None without one.
fn conditions(key: &str) -> Option<(&str, [u64; 4])> {
    let (rest, unless) = match key.split_once(" unless ") {
        Some((k, c)) => (k, Some(c)),
        None => (key, None),
    };
    let (k, when) = match rest.split_once(" if ") {
        Some((k, c)) => (k, Some(c)),
        None => (rest, None),
    };
    if unless.is_none() && when.is_none() {
        return None;
    }
    let id_of = |term: &str| -> u64 {
        let (name, mark) = match term.strip_prefix("exclusive ") {
            Some(name) => (name.trim(), EXCLUSIVE_MARK),
            None => term.strip_prefix("prompt ").map_or((term, 0), |name| (name.trim(), PROMPT_CONDITION_MARK)),
        };
        let id = name
            .strip_prefix("0x")
            .map_or_else(|| joaat(name), |hex| u32::from_str_radix(hex, 16).unwrap_or(0));
        u64::from(id) | mark
    };
    let terms = |c: Option<&str>, mark: u64| -> Vec<u64> {
        c.map(|c| {
            c.split('+')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(|n| id_of(n) | mark)
                .collect()
        })
        .unwrap_or_default()
    };
    let mut ids = [0u64; 4];
    for (slot, id) in ids.iter_mut().zip(terms(when, IF_MARK).into_iter().chain(terms(unless, 0))) {
        *slot = id;
    }
    Some((k.trim(), ids))
}

pub struct Binding<'a> {
    pub action: &'a str,
    pub key: &'a str,
    pub qualifier: &'a str,
    pub range: std::ops::Range<usize>,
}

pub fn bindings(text: &str) -> Result<Vec<Binding<'_>>, String> {
    let mut bindings = Vec::new();
    for (index, row) in text.lines().enumerate() {
        let line = row.split('#').next().unwrap_or_default().trim();
        if line.is_empty() { continue; }
        let invalid = || format!("Invalid key binding on line {}.", index + 1);
        let (action, keys) = line.split_once('=').ok_or_else(invalid)?;
        let action = action.trim();
        let pad = pad_button(action).is_some();
        if action.is_empty() || (action.starts_with("PAD_") && !pad)
            || action.strip_prefix("0x").is_some_and(|hex| u32::from_str_radix(hex, 16).unwrap_or(0) == 0)
        {
            return Err(invalid());
        }
        if keys.trim_matches(|c: char| c == ',' || c.is_whitespace()).is_empty() {
            return Err(invalid());
        }
        for part in keys.split(',').map(str::trim).filter(|part| !part.is_empty()) {
            let key = if pad {
                keys.trim()
            } else if let Some(key) = part.strip_suffix('!') {
                key.trim()
            } else {
                conditions(part).map_or(part, |(name, _)| name)
            };
            if key_code(key).is_none() {
                return Err(format!("Unknown key on line {}: {}", index + 1, key.chars().take(40).collect::<String>()));
            }
            let start = key.as_ptr() as usize - text.as_ptr() as usize;
            bindings.push(Binding { action, key, qualifier: part[key.len()..].trim(), range: start..start + key.len() });
        }
    }
    if bindings.is_empty() { return Err("No key bindings found.".into()); }
    Ok(bindings)
}

fn parse_key_binds_file(text: &str) -> Vec<(u32, Vec<u32>)> {
    let mut out: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut by_action: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut homes: Vec<(u32, u32)> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((action, keys)) = line.split_once('=') else {
            continue;
        };
        let action = action.trim();
        if let Some(source) = pad_button(action) {
            match key_code(keys.trim()) {
                Some(vk) => homes.push((source, vk)),
                None => tracing::warn!(target: "keyboard_events", key = keys.trim(), action, "key binds: unknown key name"),
            }
            continue;
        }
        let id = if let Some(hex) = action.strip_prefix("0x") {
            u32::from_str_radix(hex, 16).unwrap_or(0)
        } else {
            joaat(action)
        };
        if id == 0 {
            continue;
        }
        for key in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
            // "F unless INPUT_RELOAD": the key does this action only while that one is
            // inactive (F attacks only without a gun out). It goes through a stand-in key.
            // Several conditions with '+': any of them active blocks the key.
            // "F if INPUT_X": the reverse, the key does this action only while all are active
            // (kept as ids with the top bit set).
            // "R!": the key does this action through an input of its own, apart from the key's
            // other actions (block keeps working while right click's lock-on actions are up).
            let (key, unless) = if let Some(k) = key.strip_suffix('!') {
                (k.trim(), Some([0u64; 4]))
            } else {
                match conditions(key) {
                    Some((k, ids)) => (k, Some(ids)),
                    None => (key, None),
                }
            };
            let Some(real) = key_code(key) else {
                tracing::warn!(target: "keyboard_events", key, action, "key binds: unknown key name");
                continue;
            };
            let vk = match unless {
                None => real,
                Some(cond) => {
                    let mut conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner());
                    match conds.iter().find(|c| c.0 == real && c.2 == cond) {
                        Some(c) => c.1,
                        None if conds.len() < STAND_INS => {
                            let n = conds.len() as u32;
                            let stand_in = stand_in_code(n);
                            conds.push((real, stand_in, cond));
                            stand_in
                        }
                        None => {
                            tracing::warn!(target: "keyboard_events", key, action, "key binds: no stand-in key left, this binding is dropped");
                            continue;
                        }
                    }
                }
            };
            let Some(vk) = Some(vk) else {
                tracing::warn!(target: "keyboard_events", key, action, "key binds: unknown key name");
                continue;
            };
            match out.iter_mut().find(|(k, _)| *k == vk) {
                Some((_, ids)) if !ids.contains(&id) => ids.push(id),
                Some(_) => {}
                None => out.push((vk, vec![id])),
            }
            match by_action.iter_mut().find(|(a, _)| *a == id) {
                Some((_, keys)) if !keys.contains(&vk) => keys.push(vk),
                Some(_) => {}
                None => by_action.push((id, vec![vk])),
            }
        }
    }
    *BY_ACTION.lock().unwrap_or_else(|p| p.into_inner()) = by_action;
    // A home key is a key the binds file names (it drives the actions through the key's own
    // source) or a native key (they go on the end of its line).
    {
        let natives = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
        homes.retain(|&(_, vk)| out.iter().any(|(k, _)| *k == vk) || natives.iter().any(|(k, _, _)| *k == vk));
    }
    *HOME_KEYS.lock().unwrap_or_else(|p| p.into_inner()) = homes;
    out
}

/// Each action that took its button's home key, with the key.
static HOMED: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());

/// Each pad button's home key (`PAD_SQUARE = F`): it drives every action whose first binding is
/// that button and that the binds file gives no key, as the button would.
static HOME_KEYS: pengvin_probe::Mutex<Vec<(u32, u32)>> = pengvin_probe::Mutex::new(Vec::new());

/// The pad source a `PAD_…` name in the binds file stands for.
fn pad_button(name: &str) -> Option<u32> {
    Some(match name {
        "PAD_DPAD_UP" => 0x3000,
        "PAD_DPAD_RIGHT" => 0x3001,
        "PAD_DPAD_DOWN" => 0x3002,
        "PAD_DPAD_LEFT" => 0x3003,
        "PAD_TRIANGLE" => 0x3004,
        "PAD_CIRCLE" => 0x3005,
        "PAD_CROSS" => 0x3006,
        "PAD_SQUARE" => 0x3007,
        "PAD_L1" => 0x3008,
        "PAD_L2" => 0x3009,
        "PAD_L3" => 0x300a,
        "PAD_R1" => 0x300b,
        "PAD_R2" => 0x300c,
        "PAD_R3" => 0x300d,
        "PAD_VIEW" => 0x300e,
        "PAD_OPTIONS" => 0x300f,
        _ => return None,
    })
}

/// Whether the line of a native key names action `id` (W accelerates, the arrows, right click): it
/// has a key, though the binds file gives it none. Only keys the binds file does not name work by
/// their native line.
fn native_key_has(id: u32) -> bool {
    let named = DEEP.get().map_or(&[][..], Vec::as_slice);
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner());
    let named: Vec<u32> = named.iter().filter_map(|(vk, _)| {
        match conds.iter().find(|c| c.1 == *vk) {
            Some(c) if c.2.iter().any(|id| id & PROMPT_CONDITION_MARK != 0) => None,
            Some(c) => Some(c.0),
            None => Some(*vk),
        }
    }).collect();
    drop(conds);
    KEY_MAP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(vk, _, _)| !named.contains(vk))
        .any(|(_, play, menu)| play.contains(&id) || menu.contains(&id))
}

/// The home key of `button` when the action has no key of its own.
fn home_key(homes: &[(u32, u32)], button: u32, keyless: bool) -> Option<u32> {
    if !keyless {
        return None;
    }
    homes.iter().find(|h| h.0 == button).map(|h| h.1)
}

static BY_ACTION: pengvin_probe::Mutex<Vec<(u32, Vec<u32>)>> = pengvin_probe::Mutex::new(Vec::new());

fn binding_records(deep: &[(u32, Vec<u32>)]) -> Vec<(u32, u32, u32)> {
    let by_action = BY_ACTION.lock().unwrap_or_else(|p| p.into_inner());
    if by_action.is_empty() {
        return deep
            .iter()
            .flat_map(|(vk, actions)| actions.iter().map(move |&a| (a, DEEP_MARK | vk, 0)))
            .collect();
    }
    by_action
        .iter()
        .flat_map(|(a, keys)| keys.iter().map(move |vk| (*a, DEEP_MARK | vk, 0)))
        .collect()
}

fn primary_keys_snapshot() -> Vec<(u32, u32)> {
    BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter_map(|(id, keys)| {
            keys.first()
                .map(|&vk| (*id, ((vk & 0xff) << 16) | DEEP_LOW))
        })
        .collect()
}

fn first_key_of(id: u32) -> Option<u32> {
    let keys = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, keys)| keys.clone())?;
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let base = IMAGE.load(Ordering::Relaxed);
    first_live(&keys, |vk| key_live(base, &conds, vk))
}

/// Whether a key (a stand-in for a conditional one) does its action now: a key with no
/// condition always does; a conditional one while its condition lets it through.
fn key_live(base: usize, conds: &[(u32, u32, [u64; 4])], vk: u32) -> bool {
    match conds.iter().find(|c| c.1 == vk) {
        Some(c) => base != 0 && cond_blocked(base, c.0, &c.2).is_empty(),
        None => true,
    }
}

/// The key a prompt shows of an action's keys in written order: the first that does the action
/// now, else the first written. So "R unless RICO_WEAPON_WHEEL_OPEN, E if RICO_WEAPON_WHEEL_OPEN"
/// shows R on the radio's wheel and E on the weapon wheel, and swapping keys stays one line.
fn first_live(keys: &[u32], live: impl Fn(u32) -> bool) -> Option<u32> {
    keys.iter().copied().find(|&vk| live(vk)).or_else(|| keys.first().copied())
}

/// The key a prompt shows for a key's code the title asked: the key itself while it does its
/// action now; a conditional one that is blocked shows the live key of the action it is for.
pub fn prompt_key(vk: u32) -> u32 {
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let base = IMAGE.load(Ordering::Relaxed);
    if key_live(base, &conds, vk) {
        return real_key(vk);
    }
    let lists: Vec<Vec<u32>> = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(_, keys)| keys.contains(&vk))
        .map(|(_, keys)| keys.clone())
        .collect();
    lists
        .iter()
        .find_map(|keys| keys.iter().copied().find(|&k| key_live(base, &conds, k)))
        .map_or_else(|| real_key(vk), real_key)
}

/// The keys that open the pause menu now, for the exit hold: a conditional one (Esc, only while
/// INPUT_FRONTEND_CANCEL is on) counts only while its condition lets it through, so holding Esc
/// where it is another screen's held Exit (the wardrobe) does not end the title.
pub fn pause_keys() -> Vec<u8> {
    let id = joaat("INPUT_FRONTEND_PAUSE");
    let keys = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, keys)| keys.clone())
        .unwrap_or_default();
    let base = IMAGE.load(Ordering::Relaxed);
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    keys.into_iter()
        .filter(|&vk| key_live(base, &conds, vk))
        .filter_map(|vk| u8::try_from(real_key(vk)).ok())
        .collect()
}

pub fn real_key(vk: u32) -> u32 {
    DEEP_CONDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|c| c.1 == vk)
        .map_or(vk, |c| c.0)
}

/// asks for the menu up / down's WheelUp / WheelDown "unless INPUT_MOVE_LR" (0x9930ff / 0x9a30ff), which on foot never fire there; the style is the wheel's own d-pad up /
/// run 2026-12-08 21:55), which on foot never fire there; the style is the wheel's own d-pad up /
pub(crate) fn wheel_style_prompt_key(vk: u32) -> Option<u32> {
    if !weapon_wheel_open() {
        return None;
    }
    let move_lr = u64::from(joaat("INPUT_MOVE_LR"));
    let (real, cond) = DEEP_CONDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|c| c.1 == vk)
        .map(|c| (c.0, c.2))?;
    if !cond.contains(&move_lr) {
        return None;
    }
    let action = match real {
        0x81 => WHEEL_STYLE_UP,
        0x82 => WHEEL_STYLE_DOWN,
        _ => return None,
    };
    let base = IMAGE.load(Ordering::Relaxed);
    if base != 0 && !action_active(find_action(base, action, &mut 0)) {
        return None;
    }
    let key = first_key_of(action)?;
    Some(real_key(key))
}

const WHEEL_STYLE_UP: u32 = 0xcb73_efb9;
const WHEEL_STYLE_DOWN: u32 = 0x5726_0f88;

const STAND_INS: usize = 32;

/// Key codes past the first 24 stand-ins: reserved or unassigned ones no keyboard sends, none in
/// the gamepad range 0xc3..=0xda.
const MORE_STAND_INS: [u32; 8] = [0x0a, 0x0b, 0x0e, 0x0f, 0x5e, 0xb8, 0xb9, 0xe8];

/// The stand-in key code for the `n`th conditional or own-input binding: 0x88..=0x8f, then
/// 0x97..=0x9f, then 0x3a..=0x40, then [`MORE_STAND_INS`] (key codes no keyboard sends).
const fn stand_in_code(n: u32) -> u32 {
    if n < 8 {
        0x88 + n
    } else if n < 17 {
        0x97 + n - 8
    } else if n < 24 {
        0x3a + n - 17
    } else {
        MORE_STAND_INS[(n - 24) as usize]
    }
}
/// Its open and closed states have the same actions on, so no action of the title's tells them apart.
static LEGEND_OPEN: AtomicBool = AtomicBool::new(false);
const LEGEND_OPEN_ID: u32 = joaat("RICO_LEGEND_OPEN");

/// On while a prompt on screen shows the Esc key, for any action but the pause: the pause lines
/// give way to it ("Esc ... unless RICO_ESC_PROMPT"), and Esc does that prompt's action instead
/// ([`prompt_button`]). Several of these exits are holds (a shop's "Esc (hold)", a kettlebell
/// put down), which a pause on the press never lets through, and no action of the title's tells
/// these screens from play: their back actions are on in all of play too.
const ESC_PROMPT_ID: u32 = joaat("RICO_ESC_PROMPT");
const ESC: u32 = 0x1b;
/// A prompt's live icon asks for its picture every frame it is drawn ([`note_shown_picture`]); one
/// not asked for this long has gone.
const PROMPT_GONE_MS: u64 = 250;
/// Each key cap a live icon showed: (cap, the picture it was made with, when, `rotate_ms`). The
/// picture is the key's own cap, or a pad button's picture shown as that key (a prompt of an action
/// with no key, showing the key of another action on its button).
static SHOWN: pengvin_probe::Mutex<Vec<(i32, u32, u64)>> = pengvin_probe::Mutex::new(Vec::new());
/// The pause actions: a prompt for one of them is Esc's pause, not something to give way to.
const PAUSES: [u32; 4] = [
    joaat("INPUT_FRONTEND_PAUSE"),
    joaat("INPUT_FRONTEND_PAUSE_ALTERNATE"),
    joaat("INPUT_SCRIPT_PAUSE"),
    joaat("INPUT_SCRIPT_PAUSE_ALTERNATE"),
];
/// Marks a key's entry in [`HELD`] for its prompt's button, apart from its own sources.
const PROMPT_MARK: u32 = 0x4000_0000;

/// A live icon asked for `picture` and is shown as `shown` (`classes::live_answer`).
pub(crate) fn note_shown_picture(picture: u32, shown: i32) {
    if pad_first() || !u32::try_from(shown).is_ok_and(crate::prompts::is_key_cap) {
        return;
    }
    let now = rotate_ms();
    let mut kept = SHOWN.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(k) = kept.iter_mut().find(|k| k.0 == shown) {
        (k.1, k.2) = (picture, now);
    } else if kept.len() < 128 {
        kept.push((shown, picture, now));
    }
}

/// A prompt on screen showing a key: the action it is for and that action's pad button, when known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyPrompt {
    action: Option<u32>,
    source: Option<u32>,
}

/// The prompt on screen that shows key `vk`, if one does.
fn prompt_showing(vk: u32) -> Option<KeyPrompt> {
    let cap = crate::prompts::key_cap_for_vk(vk)?;
    let (_, picture, at) = SHOWN.lock().unwrap_or_else(|p| p.into_inner()).iter().find(|k| k.0 == cap).copied()?;
    if rotate_ms().saturating_sub(at) > PROMPT_GONE_MS {
        return None;
    }
    if crate::prompts::is_key_cap(picture) {
        let object = crate::prompts::action::cap_action(picture);
        Some(KeyPrompt {
            // SAFETY: an action of the title's array (cap_action checked its id), read only.
            action: object.map(|o| unsafe { std::ptr::read_volatile((o + 0x128) as *const u32) }),
            source: object.and_then(first_pad_source),
        })
    } else {
        let (code, a, b) = crate::prompts::pad_source_of_picture(i32::try_from(picture).ok()?)?;
        Some(KeyPrompt {
            action: crate::prompts::action::source_action(code, a, b),
            source: Some(code),
        })
    }
}

fn esc_prompt() -> Option<KeyPrompt> {
    prompt_showing(ESC).filter(|&p| obeys_esc_prompt(p))
}

/// A prompt showing Esc is followed unless it is the pause's own (its action a pause, or the pad's
/// Menu / View button).
fn obeys_esc_prompt(prompt: KeyPrompt) -> bool {
    !prompt.action.is_some_and(|id| PAUSES.contains(&id)) && !matches!(prompt.source, Some(0x300e | 0x300f))
}

/// Whether the binds give key `vk` action `id` (a conditional line too).
fn key_drives(vk: u32, id: u32) -> bool {
    let keys = BY_ACTION
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(a, _)| *a == id)
        .map(|(_, keys)| keys.clone())
        .unwrap_or_default();
    keys.into_iter().any(|k| real_key(k) == vk)
}

/// Whether key `vk` does something now: an action the binds give it is active, through a line whose
/// condition lets it through.
fn key_busy(base: usize, vk: u32) -> bool {
    if base == 0 {
        return true;
    }
    let by_action = BY_ACTION.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let conds = DEEP_CONDS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    by_action.iter().any(|(id, keys)| {
        keys.iter().any(|&k| real_key(k) == vk && key_live(base, &conds, k)) && cond_active(base, *id)
    })
}

/// The pad button a key holds for a prompt that shows it: the prompt's action's button, when the
/// binds do not give the key that action (with both, the action would be done twice at the press).
fn prompt_source(prompt: KeyPrompt, drives: impl Fn(u32) -> bool) -> Option<u32> {
    if prompt.action.is_some_and(drives) {
        return None;
    }
    prompt.source.filter(|s| (0x3000..=0x300d).contains(s))
}

/// A key of the binds pressed or released while a prompt shows it: the prompt's button is held for
/// as long as the key is, so the key shown does what the prompt says, as the button would. Esc does
/// it always (its pause gives way, `RICO_ESC_PROMPT`); another key only while none of its own
/// actions is active, so it never does two things at once.
fn prompt_button(me: &Relay, key: u32, kind: u32) {
    let send = |source: u32, kind: u32, value: f32| {
        send_pad_event_now(me.object as usize, me.handler, source, kind, value);
    };
    if kind == 11 {
        apply_release(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), PROMPT_MARK | key, send);
        return;
    }
    let prompt = if key == ESC { esc_prompt() } else { prompt_showing(key) };
    if key != ESC && prompt.is_none() {
        return;
    }
    let wanted = prompt.and_then(|p| prompt_source(p, |id| key_drives(key, id)));
    let busy = key != ESC && wanted.is_some() && key_busy(IMAGE.load(Ordering::Relaxed), key);
    let source = wanted.filter(|_| !busy);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 400 {
        tracing::info!(
            target: "keyboard_events",
            key = format_args!("{key:#x}"),
            prompt = prompt.is_some(),
            action = ?prompt.and_then(|p| p.action).map(|id| format!("{id:08x}")),
            prompt_source = ?prompt.and_then(|p| p.source).map(|s| format!("{s:#x}")),
            busy,
            sent = ?source.map(|s| format!("{s:#x}")),
            "key pressed: a prompt on screen shows it (Esc then not the pause)"
        );
    }
    if let Some(source) = source {
        apply_press_many(&mut HELD.lock().unwrap_or_else(|p| p.into_inner()), PROMPT_MARK | key, &[(source, false, 1.0)], send);
    }
}

fn cond_blocked(base: usize, key: u32, cond: &[u64; 4]) -> Vec<u64> {
    cond.iter()
        .filter(|&&id| id != 0)
        .filter(|&&id| {
            let action = id as u32;
            let active = if id & PROMPT_CONDITION_MARK != 0 {
                prompt_showing(key).is_some_and(|p| p.action == Some(action))
            } else if id & EXCLUSIVE_MARK != 0 {
                exclusive::now(base, find_action(base, action, &mut 0))
            } else {
                cond_active(base, action)
            };
            if id & IF_MARK != 0 { !active } else { active }
        })
        .copied()
        .collect()
}

fn is_stick(source: u32) -> bool {
    matches!(source, 0x3010..=0x3013)
}

fn key_stick(base: usize, vk: u32) -> Option<(u32, bool, f32)> {
    if base == 0 || matches!(real_key(vk), 0x81 | 0x82) {
        return None;
    }
    let actions = DEEP.get()?.iter().find(|(k, _)| *k == vk).map(|(_, ids)| ids.clone())?;
    actions.iter().find_map(|&id| {
        let (_, sources) = resolve_active_sources(base, &[id])?;
        match sources[..] {
            [stick] if is_stick(stick.0) => Some(stick),
            _ => None,
        }
    })
}

fn hold_stick(me: &Relay, base: usize, vk: u32, press: bool) {
    let send = |source: u32, kind: u32, value: f32| {
        send_pad_event_now(me.object as usize, me.handler, source, kind, value);
    };
    let stick = if press { key_stick(base, vk) } else { None };
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    if !press {
        apply_release(&mut held, DEEP_MARK | vk, send);
    } else if let Some(stick) = stick {
        apply_press_many(&mut held, DEEP_MARK | vk, &[stick], send);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
            tracing::info!(target: "keyboard_events", key = format_args!("{vk:#x}"), source = format_args!("{:#x}", stick.0), value = stick.2, "deep bind: key held as its stick action's stick");
        }
    }
}

fn bound_key(key: u32, kind: u32) -> bool {
    if DEEP.get().is_some_and(|d| d.iter().any(|(k, _)| *k == key)) {
        return true;
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let conds: Vec<(u32, u32, [u64; 4])> = DEEP_CONDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|c| c.0 == key)
        .copied()
        .collect();
    if conds.is_empty() {
        return false;
    }
    match kind {
        7 => conds.iter().any(|c| cond_blocked(base, c.0, &c.2).is_empty()),
        11 => {
            let held = DEEP_COND_HELD.lock().unwrap_or_else(|p| p.into_inner());
            conds.iter().any(|c| held.contains(&c.1))
        }
        _ => false,
    }
}

/// On foot INPUT_MOVE_LR, the `unless` of the menu up / down keys, stays active with the wheel open.
/// It is on from the press of the wheel's key, a frame or two before the wheel shows.
const WHEEL_OPEN_ID: u32 = joaat("RICO_WEAPON_WHEEL_OPEN");
/// The radio wheel held open by a key ([`radio_wheel_held`]): its tab actions are on in play too
/// (one of them is INPUT_COVER_AIM), so a key for its tab is gated on the wheel being open.
const RADIO_WHEEL_OPEN_ID: u32 = joaat("RICO_RADIO_WHEEL_OPEN");

fn cond_active(base: usize, id: u32) -> bool {
    if id == LEGEND_OPEN_ID {
        return LEGEND_OPEN.load(Ordering::Relaxed);
    }
    if id == ESC_PROMPT_ID {
        return esc_prompt().is_some();
    }
    if id == WHEEL_OPEN_ID {
        return weapon_wheel_open();
    }
    if id == RADIO_WHEEL_OPEN_ID {
        return radio_wheel_held();
    }
    let mut c = 0;
    action_active(find_action(base, id, &mut c))
}

static DEEP_CONDS: pengvin_probe::Mutex<Vec<(u32, u32, [u64; 4])>> = pengvin_probe::Mutex::new(Vec::new());
/// A condition id with this bit: the action must be active (an `if`), not inactive. Above the
/// 32-bit name hash (inside it, a name whose hash had the top bit, `RICO_LEGEND_OPEN`, was an
/// `if` both ways, and its `unless` and `if` keys were one).
const IF_MARK: u64 = 1 << 32;
const EXCLUSIVE_MARK: u64 = 1 << 33;
const PROMPT_CONDITION_MARK: u64 = 1 << 34;
static DEEP_COND_HELD: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());

/// The source map slot of `code` (its 0x78 bytes start at the code), for `dev.rico.listen`.
fn source_slot(base: usize, code: u32) -> Option<usize> {
    let map = base + SOURCE_MAP;
    let groups = read32(map) as usize;
    let table = read(map + 8);
    if groups == 0 || table == 0 || !groups.is_power_of_two() {
        return None;
    }
    for g in 0..groups {
        let group = table + g * 0x790;
        for i in 0..16 {
            if read8(group + i) & 0x80 == 0 && read32(group + 0x10 + i * 0x78) == code {
                return Some(group + 0x10 + i * 0x78);
            }
        }
    }
    None
}

unsafe fn translate(me: &Relay, e: &Event) {
    let key = e.source >> 8;
    // Left / right click on a weapon or item wheel: nothing (they would be its triggers and step
    // through the slot's items; the scroll wheel does that). Releases still go through.
    if e.kind == 7 && matches!(key, 0x7c | 0x7d) && IN_WHEEL.load(Ordering::Relaxed) {
        return;
    }
    if e.kind == 7 && IN_MAP.load(Ordering::Relaxed) {
        match key {
            0x27 => LEGEND_OPEN.store(true, Ordering::Relaxed),
            0x25 => LEGEND_OPEN.store(false, Ordering::Relaxed),
            _ => {}
        }
    }
    if let Some(bit) = match key {
        0x57 => Some(0u8),
        0x53 => Some(1),
        0x41 => Some(2),
        0x44 => Some(3),
        _ => None,
    } {
        let held = MAP_WASD.load(Ordering::Relaxed) & (1 << bit) != 0;
        if (e.kind == 7 && IN_MAP.load(Ordering::Relaxed)) || (e.kind == 11 && held) {
            if e.kind == 7 {
                MAP_WASD.fetch_or(1 << bit, Ordering::Relaxed);
            } else {
                MAP_WASD.fetch_and(!(1 << bit), Ordering::Relaxed);
            }
            let (x, y) = map_wasd();
            send_pad_event_now(me.object as usize, me.handler, 0x3010, 3, x);
            send_pad_event_now(me.object as usize, me.handler, 0x3011, 3, -y);
            return;
        }
        if e.kind == 7 && held {
            return;
        }
    }
    if let Some(bit) = match key {
        0x68 => Some(0u8),
        0x65 | 0x62 => Some(1),
        0x64 => Some(2),
        0x66 => Some(3),
        _ => None,
    } {
        if matches!(e.kind, 7 | 11) {
            if e.kind == 7 {
                NUMPAD.fetch_or(1 << bit, Ordering::Relaxed);
            } else {
                NUMPAD.fetch_and(!(1 << bit), Ordering::Relaxed);
            }
            let (x, y) = numpad_stick();
            send_pad_event_now(me.object as usize, me.handler, 0x3012, 3, x);
            send_pad_event_now(me.object as usize, me.handler, 0x3013, 3, -y);
        }
        return;
    }
    if bound_key(key, e.kind) && !radio_key(key, e.kind) {
        let (kind, value) = match e.kind {
            7 => (7, 1.0),
            11 => (11, 0.0),
            _ => return,
        };
        {
            let mut held = DEEP_HELD.lock().unwrap_or_else(|p| p.into_inner());
            let was = held.iter().position(|&k| k == key);
            match (kind, was) {
                (7, Some(_)) => return,
                (7, None) => held.push(key),
                (_, Some(i)) => {
                    held.swap_remove(i);
                }
                _ => {}
            }
        }
        let codes = deep_codes(key);
        for &code in &codes {
            send_pad_event_now(me.object as usize, me.handler, code, kind, value);
        }
        let base = IMAGE.load(Ordering::Relaxed);
        hold_stick(me, base, key, kind == 7);
        let wheel_action = BINDS.get().and_then(|b| {
            b.iter().find_map(|&(id, k, _)| {
                (k == DEEP_MARK | key
                    && matches!(id, OPEN_WHEEL_ACTION | OPEN_EMOTE_WHEEL | SELECT_ITEM_WHEEL))
                .then_some(id)
            })
        });
        if let Some(wheel_action) = wheel_action
            && !(kind == 7 && IN_MENU.load(Ordering::Relaxed))
        {
            // (Not a press in a menu: Tab there is the map's legend, not the wheel.)
            let mut hold = WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
            if kind == 7 {
                *hold = Some((key, std::time::Instant::now(), std::time::Duration::ZERO));
                set_in_wheel(true);
                WEAPON_WHEEL.store(wheel_action == OPEN_WHEEL_ACTION, Ordering::Relaxed);
                WHEEL_OPENED.store(true, Ordering::Relaxed);
            } else if hold.is_some_and(|(k, _, _)| k == key) {
                *hold = None;
                set_in_wheel(false);
            }
        }
        let conds: Vec<(u32, u32, [u64; 4])> = DEEP_CONDS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|c| c.0 == key)
            .copied()
            .collect();
        for (_, stand_in, cond) in conds {
            let mut held = DEEP_COND_HELD.lock().unwrap_or_else(|p| p.into_inner());
            let pressed = held.contains(&stand_in);
            let blocked = cond_blocked(base, key, &cond);
            if kind == 7 && !pressed {
                static SAID: AtomicU64 = AtomicU64::new(0);
                if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                    tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), stand_in = format_args!("{stand_in:#x}"), codes = ?deep_codes(stand_in), blocked_by = ?blocked, "conditional key");
                }
            }
            if kind == 7 && !pressed && blocked.is_empty() {
                held.push(stand_in);
                for code in deep_codes(stand_in) {
                    send_pad_event_now(me.object as usize, me.handler, code, 7, 1.0);
                }
                hold_stick(me, base, stand_in, true);
            } else if kind == 11 && pressed {
                held.retain(|&k| k != stand_in);
                for code in deep_codes(stand_in) {
                    send_pad_event_now(me.object as usize, me.handler, code, 11, 0.0);
                }
                hold_stick(me, base, stand_in, false);
            }
        }
        prompt_button(me, key, kind);
        if kind == 7 && IN_MAP.load(Ordering::Relaxed) {
            match key {
                0x09 => {
                    let open = !LEGEND_OPEN.fetch_xor(true, Ordering::Relaxed);
                    tracing::info!(target: "keyboard_events", open, "map legend");
                }
                0x1b => LEGEND_OPEN.store(false, Ordering::Relaxed),
                _ => {}
            }
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics")
            && (IN_MENU.load(Ordering::Relaxed) || SAID.fetch_add(1, Ordering::Relaxed) < 40)
        {
            tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), codes = ?codes, kind, "deep bind: key sent as its own sources");
        }
        return;
    }
    let (play, menu) = {
        let map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
        let Some((_, play, menu)) = map.iter().find(|(k, _, _)| *k == key) else {
            return;
        };
        (play.clone(), menu.clone())
    };
    if e.kind == 7 {
        let mut down = DOWN.lock().unwrap_or_else(|p| p.into_inner());
        if !down.contains(&key) {
            down.push(key);
        }
    }
    let base = IMAGE.load(Ordering::Relaxed);
    let in_menu = in_menu_now(base) && !IN_WHEEL.load(Ordering::Relaxed);
    if e.kind == 7 && !in_menu && arrows_are_dpad() && ARROWS.contains(&key) {
        return;
    }
    let actions: Vec<u32> = if in_menu {
        menu.iter().chain(play.iter()).copied().collect()
    } else {
        play
    };
    let in_veh = !in_menu && IN_VEHICLE.load(Ordering::Relaxed);
    let send = |source: u32, kind: u32, value: f32| {
        let final_val = if kind == 3 {
            if in_veh && source == 0x3010 {
                STEER_RAMP
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .set_target(value, std::time::Instant::now(), SteerRamp::configured_ms())
            } else if !in_menu
                && !in_veh
                && !IN_HOTWIRE.load(Ordering::Relaxed)
                && WALKING.load(Ordering::Relaxed)
                && matches!(source, 0x3010 | 0x3011)
            {
                value * WALK_SCALE
            } else {
                value
            }
        } else {
            value
        };
        let ev = Event {
            source: source << 8 | PAD_INDEX,
            kind,
            extra: 0,
            value: final_val,
        };
        // SAFETY: the title's handler with its own object and an event of the pad's form.
        unsafe { (me.handler)(me.object, &ev) };
    };
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    if !in_menu && !in_veh {
        if actions.first().copied() == Some(WALK_TOGGLE) {
            if e.kind == 7 {
                let walking = !WALKING.load(Ordering::Relaxed);
                WALKING.store(walking, Ordering::Relaxed);
                for src in [0x3010u32, 0x3011] {
                    let v = axis_value(&held, src);
                    if v.abs() > 1e-4 {
                        send(src, 3, v);
                    }
                }
            }
            return;
        }
        if actions.first().copied() == Some(WALK_HOLD) {
            if matches!(e.kind, 7 | 11) {
                WALKING.store(e.kind == 7, Ordering::Relaxed);
                for src in [0x3010u32, 0x3011] {
                    let v = axis_value(&held, src);
                    if v.abs() > 1e-4 {
                        send(src, 3, v);
                    }
                }
            }
            return;
        }
    }
    match e.kind {
        7 => {
            if held.iter().any(|h| h.key == key) {
                return;
            }
            if in_menu
                && free_move_menu(base)
                && let Some((source, value)) = free_move_stick(key)
            {
                apply_press_many(&mut held, key, &[(source, true, value)], send);
                return;
            }
            if !in_menu && IN_HOTWIRE.load(Ordering::Relaxed) && minigame_key(key) {
                if key == 0x57 {
                    tap_level(crate::turn::tap_tune().0);
                }
                return;
            }
            if radio_held(key) {
                // Its buttons go in the stand-in pad's reading ([`radio_key_buttons`]).
                WHEEL_OPENED.store(true, Ordering::Relaxed);
                *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) = Some((
                    key,
                    std::time::Instant::now(),
                    RADIO_HOLD + std::time::Duration::from_millis(160),
                ));
                return;
            }
            if let Some((id, sources)) = resolve_active_sources(base, &actions) {
                let sources = signed(key, id, sources);
                if matches!(id, OPEN_WHEEL_ACTION | OPEN_EMOTE_WHEEL | SELECT_ITEM_WHEEL) {
                    *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) =
                        Some((key, std::time::Instant::now(), std::time::Duration::ZERO));
                    set_in_wheel(true);
                    WEAPON_WHEEL.store(id == OPEN_WHEEL_ACTION, Ordering::Relaxed);
                    WHEEL_OPENED.store(true, Ordering::Relaxed);
                } else if id == VEH_CAR_AIM && in_veh {
                    // The car's aim is the pad's LB: with no gun ready it brings up the weapon picker, a wheel
                    // the mouse must point at. Its own actions say when it shows (`radial`); the hold never
                    // says so itself (a long delay), so aiming with a gun ready keeps the mouse on the aim.
                    WHEEL_OPENED.store(true, Ordering::Relaxed);
                    WEAPON_WHEEL.store(true, Ordering::Relaxed);
                    *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) =
                        Some((key, std::time::Instant::now(), std::time::Duration::from_secs(86_400)));
                } else if is_radio(id) && in_veh {
                    WHEEL_OPENED.store(true, Ordering::Relaxed);
                    *WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner()) = Some((
                        key,
                        std::time::Instant::now(),
                        std::time::Duration::from_millis(160),
                    ));
                }
                let (source, value) = (sources[0].0, sources[0].2);
                let chord = sources.len();
                apply_press_many(&mut held, key, &sources, send);
                static SAID: AtomicU64 = AtomicU64::new(0);
                if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 2000 {
                    tracing::info!(target: "keyboard_events", key = format_args!("{key:#x}"), action = format_args!("{id:#010x}"), source = format_args!("{source:#x}"), chord, value, "key sent as its active action's pad source");
                }
            }
        }
        11 => {
            {
                let mut wh = WHEEL_HOLD.lock().unwrap_or_else(|p| p.into_inner());
                if wh.is_some_and(|(k, _, _)| k == key) {
                    *wh = None;
                    set_in_wheel(false);
                }
            }
            apply_release(&mut held, key, send);
        }
        _ => {}
    }
}

/// The title's action activation (it links an action's sources to it), its first 19 bytes (all
/// position independent), and its allocator `(align, size) -> block`.
const ACTIVATE: usize = 0x1d_67c0;
const ACTIVATE_PROLOGUE: [u8; 19] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0xc8,
    0, 0, 0,
];
const ALLOCATE: usize = 0x4d9_c140;
const FREE: usize = 0x4d9_c130;

static BINDS: std::sync::OnceLock<Vec<(u32, u32, u32)>> = std::sync::OnceLock::new();
static TRAMPOLINE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static IMAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ADDED: AtomicU64 = AtomicU64::new(0);

/// Before the title links an action's sources: the asked keyboard records go into its bindings,
/// in a block of the title's own allocator (the title frees and rebuilds these arrays, e.g. around
/// the pause menu, then links again: this runs each time).
unsafe extern "win64" fn activate(action: usize) {
    // SAFETY: the title's action object, on the title's thread, before its activation reads it.
    unsafe { add_to(action) };
    let original = TRAMPOLINE.load(Ordering::Relaxed);
    // SAFETY: the trampoline runs the displaced prologue and goes on in the title's function.
    unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(usize)>(original)(action) }
}

/// Standard 0x60-byte binding entry vtable (`0x1465B4C80`) and the title's own parallel-array
/// resize helpers (from `0x141405630` / `0x141405790`). Growing `desc->records` without also
/// growing `entry+0x28`, `entry+0x48`, and `action+0xD0` overwrote past the 0x60-byte entry object.
const ENTRY_VTABLE: usize = 0x65b_4c80;
const ENTRY_RESIZE_28: usize = 0x140_5720;
const ENTRY_GROW_48: usize = 0x575_af60;
const ACTION_GROW_D0: usize = 0x575_ae80;

/// # Safety
/// `action` is one of the title's input actions, being activated on this thread.
unsafe fn add_to(action: usize) {
    let Some(binds) = BINDS.get() else { return };
    let id = read32(action + 0x128);
    let mut wanted: Vec<(u32, u32)> = binds
        .iter()
        .filter(|b| b.0 == id)
        .map(|b| (b.1, b.2))
        .collect();
    if read32(action + 4) == 0 || read(action + 8) == 0 {
        return;
    }
    let entry = read(read(action + 8));
    let base = IMAGE.load(Ordering::Relaxed);
    if entry == 0 || read(entry + 0x10) == 0 {
        return;
    }
    let plain = read(entry) == base + ENTRY_VTABLE;
    let desc = read(entry + 0x10);
    let n = read32(desc + 4) as usize;
    let old = read(desc + 8);
    let mut records: Vec<u32> = (0..n * 3).map(|i| read32(old + 4 * i)).collect();
    let button = records.first().copied().unwrap_or(0) & 0xffff;
    let keyless = wanted.is_empty() && !native_key_has(id);
    let home = home_key(&HOME_KEYS.lock().unwrap_or_else(|p| p.into_inner()), button, keyless);
    if let Some(vk) = home
        && !DEEP.get().is_some_and(|d| d.iter().any(|(k, _)| *k == vk))
    {
        // A native key (right click on L2): the action goes on the end of its line, so the key
        // sends the button for it when none of the line's own actions is active.
        let mut map = KEY_MAP.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(line) = map.iter_mut().find(|(k, _, _)| *k == vk)
            && !line.1.contains(&id)
        {
            line.1.push(id);
            HOMED.lock().unwrap_or_else(|p| p.into_inner()).push((id, vk));
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), button = format_args!("{button:#x}"), key = format_args!("{vk:#x}"), "deep bind: an action with no key goes on its button's native home key's line");
        }
    } else if let Some(vk) = home {
        wanted.push((DEEP_MARK | vk, 0));
        {
            let mut homed = HOMED.lock().unwrap_or_else(|p| p.into_inner());
            if !homed.iter().any(|h| h.0 == id) {
                homed.push((id, vk));
            }
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 2000 {
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), button = format_args!("{button:#x}"), key = format_args!("{vk:#x}"), "deep bind: an action with no key gets its button's home key");
        }
    }
    if wanted.is_empty() {
        return;
    }
    let wanted: Vec<(u32, u32, bool)> = wanted
        .into_iter()
        .filter_map(|(key, flags)| {
            if key & DEEP_MARK == 0 {
                return Some((key, flags, false));
            }
            if button & 0xf000 != 0x3000 {
                return None;
            }
            let vk = key & 0xff;
            let code = vk << 16 | DEEP_LOW;
            let mut codes = DEEP_CODES.lock().unwrap_or_else(|p| p.into_inner());
            if !codes.contains(&(vk, code)) {
                codes.push((vk, code));
                tracing::info!(target: "keyboard_events", vk = format_args!("{vk:#x}"), action = format_args!("{id:#010x}"), code = format_args!("{code:#x}"), "deep bind: key's source for this action");
            }
            Some((code, flags, true))
        })
        .collect();
    // Deep binds get a binding of their own on the action, made and added by the title's own
    // code, beside the binding of its button: within one binding only the first record's
    // press starts the action (Space as a second record of JUMP's A binding held JUMP but never
    // jumped; alone on JUMP it jumped).
    let like = if records.len() >= 3 {
        (records[1], records[2])
    } else {
        (0xf000, 0)
    };
    let (deep, wanted): (Vec<_>, Vec<_>) = wanted.into_iter().partition(|w| w.2);
    for &(code, _, _) in &deep {
        // SAFETY: the title's action and binding, on its thread, before its activation.
        unsafe { add_own_binding(base, action, entry, code, like) };
    }
    if let Some(&(primary, _, _)) = deep.first() {
        let _held = REORDER.lock().unwrap_or_else(|p| p.into_inner());
        let pad_first = PAD_FIRST.load(Ordering::Relaxed);
        // SAFETY: `action` and its binding list, on the title's thread under `REORDER`.
        unsafe { order_action_bindings(action, pad_first, Some(primary)) };
    }
    if !plain {
        return;
    }
    let (absent, missing): (Vec<_>, Vec<_>) = wanted
        .into_iter()
        .filter(|&(key, _, _)| !records.chunks(3).any(|r| r[0] == key))
        .partition(|&(key, _, deep)| !deep && !has_record(base, key));
    let absent: Vec<(u32, u32)> = absent.into_iter().map(|(k, f, _)| (k, f)).collect();
    let missing: Vec<(u32, u32)> = missing.into_iter().map(|(k, f, _)| (k, f)).collect();
    if cfg!(feature = "diagnostics") && !absent.is_empty() {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), keys = ?absent, "keys left out: no source record yet (the next activation adds them)");
        }
    }
    if missing.is_empty() {
        return;
    }
    let like = if records.len() >= 3 {
        (records[1], records[2])
    } else {
        (0xf000, 0)
    };
    if cfg!(feature = "diagnostics") {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 24 {
            let text: Vec<String> = records
                .chunks(3)
                .map(|r| format!("{:x}/{:x}/{:x}", r[0], r[1], r[2]))
                .collect();
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), records = %text.join(" "), "action's records before keys are added");
        }
    }
    for &(key, flags) in &missing {
        let (second, flags) = if flags == 0 { like } else { (0xf000, flags) };
        records.extend([key, second, flags]);
    }
    let new_n = records.len() / 3;
    // SAFETY: the title's allocator, called on the title's thread as its own code calls it.
    let block = unsafe {
        std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> *mut u32>(
            base + ALLOCATE,
        )(4, records.len() * 4)
    };
    if block.is_null() {
        return;
    }
    // SAFETY: install the new records array, then resize the three parallel per-record arrays
    // (`entry+0x28`, `entry+0x48`, and `action+0xD0`) using the title's own helpers so evaluator
    // `0x140EE8C00` never writes past the 0x60-byte entry object.
    unsafe {
        std::ptr::copy_nonoverlapping(records.as_ptr(), block, records.len());
        // The record list belongs to the binding's definition and other bindings share it (the
        // binding's destructor does not free it): changed in place, those bindings read more
        // records than their own per-record arrays hold and wrote past their 0x60 bytes into
        // the next binding (its vtable's byte 4 became 3; the crash at 0x140ee8afb). So this
        // binding gets a list of its own: { capacity, count, records }.
        let own = std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> *mut u8>(
            base + ALLOCATE,
        )(8, 16);
        if own.is_null() {
            return;
        }
        std::ptr::write_volatile(own.cast::<u32>(), new_n as u32);
        std::ptr::write_volatile(own.add(4).cast::<u32>(), new_n as u32);
        std::ptr::write_volatile(own.add(8).cast::<usize>(), block as usize);
        std::ptr::write_volatile((entry + 0x10) as *mut usize, own as usize);

        // 1. Parallel array entry+0x28 (8B per record, initialized to 0x000F000FF).
        std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u32)>(base + ENTRY_RESIZE_28)(
            entry,
            new_n as u32,
        );

        // 2. Parallel array entry+0x48 (8B per record, initialized to *(owner + 0x10)).
        let old_4c = read32(entry + 0x4c) as usize;
        let cap_48 = read32(entry + 0x48) as usize;
        if new_n > cap_48 {
            std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u32)>(
                base + ENTRY_GROW_48,
            )(entry + 0x48, new_n as u32);
        }
        let arr_50 = read(entry + 0x50);
        if arr_50 != 0 {
            let owner = read(entry + 8);
            let fill = if owner != 0 {
                u64::from(read32(owner + 0x10))
            } else {
                0
            };
            for i in old_4c..new_n {
                std::ptr::write_volatile((arr_50 + i * 8) as *mut u64, fill);
            }
            std::ptr::write_volatile((entry + 0x4c) as *mut u32, new_n as u32);
        }

        // 3. Action-level scratch array action+0xD0 sized to max(entry+0x2C).
        if new_n > read32(action + 0xd4) as usize {
            std::mem::transmute::<usize, unsafe extern "win64" fn(usize, u32)>(
                base + ACTION_GROW_D0,
            )(action + 0xd0, new_n as u32);
        }
    }
    // 4. The action's own list of source codes (cap +0x18, count +0x1c, data +0x20, one inline
    // slot at +0x28), as the title's add-binding (0x141405790) keeps it: the title unhooks the
    // action's bindings from the sources named there, so a code left out kept a pointer to a
    // binding the title then freed (the crash at 0x140ee8afb).
    for &(key, _) in &missing {
        // SAFETY: the action's code list, grown the way the title grows it.
        unsafe { add_action_code(base, action, key) };
    }
    if cfg!(feature = "diagnostics") {
        watch_entry(action, entry, desc);
        let times = ADDED.fetch_add(1, Ordering::Relaxed) + 1;
        if times <= 64 || times.is_power_of_two() {
            tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), keys = ?missing, records = new_n, times, "keyboard bindings added at activation (parallel arrays resized)");
        }
    }
}

/// The title's map of source state records (title 0x14ab77e80: `{u32 groups, u32 size, groups}`;
/// a group is 16 control bytes and 16 records of 0x78 bytes, the code first), looked up the way
/// title +0x5091ff0 does, without inserting.
const SOURCE_MAP: usize = 0xab7_7e80;

fn has_record(base: usize, code: u32) -> bool {
    let map = base + SOURCE_MAP;
    let groups = read32(map) as usize;
    let table = read(map + 8);
    if groups == 0 || table == 0 || !groups.is_power_of_two() {
        return false;
    }
    let mut h = code ^ (code >> 16);
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    let tag = (h & 0x7f) as u8;
    let mut g = (h >> 7) as usize & (groups - 1);
    for _ in 0..groups {
        let group = table + g * 0x790;
        let mut empty = false;
        for i in 0..16 {
            let c = read8(group + i);
            if c == tag && read32(group + 0x10 + i * 0x78) == code {
                return true;
            }
            // vpsignb + vpmovmskb in the title: only 0x80 (empty) ends the search.
            empty |= c == 0x80;
        }
        if empty {
            return false;
        }
        g = (g + 1) & (groups - 1);
    }
    false
}

/// # Safety
/// The image at `base` is mapped and none of its code has run yet.
/// Debugging the deep-binds crash: the bindings changed, watched from another thread so the
/// log says when one of them, or the 0x60 bytes on either side, changes its first word.
static WATCHED: pengvin_probe::Mutex<Vec<(usize, [u64; 36])>> = pengvin_probe::Mutex::new(Vec::new());

fn snapshot(at: usize) -> [u64; 36] {
    // SAFETY: heap memory around a live binding of the title, read only (debug).
    std::array::from_fn(|i| unsafe { std::ptr::read_volatile((at - 0x60 + i * 8) as *const u64) })
}

fn watch_entry(action: usize, entry: usize, desc: usize) {
    let snap = snapshot(entry);
    let words: Vec<String> = snap.iter().map(|w| format!("{w:x}")).collect();
    tracing::info!(target: "keyboard_events", action = format_args!("{action:#x}"), entry = format_args!("{entry:#x}"), desc = format_args!("{desc:#x}"), around = %words.join(" "), "deep binds: binding changed (entry-0x60 .. entry+0xc0)");
    let mut w = WATCHED.lock().unwrap_or_else(|p| p.into_inner());
    let first = w.is_empty();
    w.push((entry, snap));
    drop(w);
    if first {
        let _ = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "deep watch", 0, || {
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(20) {
                let mut w = WATCHED.lock().unwrap_or_else(|p| p.into_inner());
                for (entry, old) in w.iter_mut() {
                    let now = snapshot(*entry);
                    if now != *old {
                        let diff: Vec<String> = (0..36)
                            .filter(|&i| now[i] != old[i])
                            .map(|i| format!("{:+#x}: {:x} -> {:x}", i as isize * 8 - 0x60, old[i], now[i]))
                            .collect();
                        tracing::info!(target: "keyboard_events", entry = format_args!("{:#x}", *entry), ms = start.elapsed().as_millis() as u64, changes = %diff.join(", "), "deep binds: memory around a binding changed");
                        *old = now;
                    }
                }
                drop(w);
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        });
    }
}

/// The title's binding factory (a definition's vtable slot 4: `(definition, records,
/// &action_ref) -> binding`, 0x60 bytes, vtable `ENTRY_VTABLE`) and its add-binding
/// `(action, binding)`, which grows the action's lists and adds the binding's codes.
const MAKE_BINDING: usize = 0x140_5630;
const ADD_BINDING: usize = 0x140_5790;

/// # Safety
/// `action` is one of the title's input actions and `like_entry` one of its bindings, on the
/// title's thread before the action's activation.
unsafe fn add_own_binding(
    base: usize,
    action: usize,
    like_entry: usize,
    code: u32,
    like: (u32, u32),
) {
    // SAFETY: the action's bindings and their record lists, and the title's own
    // allocator, factory and add-binding, called as its code calls them.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let n = read32(action + 4) as usize;
        let list = read(action + 8);
        let mut all = Vec::new();
        for i in 0..n {
            let e = read(list + 8 * i);
            let desc = read(e + 0x10);
            if desc == 0 {
                continue;
            }
            let recs = read(desc + 8);
            if cfg!(feature = "diagnostics") {
                for r in 0..read32(desc + 4) as usize {
                    all.push(format!(
                        "{:x}/{:x}/{:x}",
                        read32(recs + 12 * r),
                        read32(recs + 12 * r + 4),
                        read32(recs + 12 * r + 8)
                    ));
                }
            }
            if (0..read32(desc + 4) as usize).any(|r| read32(recs + 12 * r) == code) {
                return;
            }
        }
        if cfg!(feature = "diagnostics") {
            static SEEN: pengvin_probe::Mutex<Vec<u32>> = pengvin_probe::Mutex::new(Vec::new());
            let id = read32(action + 0x128);
            let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
            if !seen.contains(&id) {
                seen.push(id);
                tracing::info!(target: "keyboard_events", action = format_args!("{id:#010x}"), bindings = n, records = %all.join(" "), "deep bind: action's records");
            }
        }
        let alloc = std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> *mut u8>(
            base + ALLOCATE,
        );
        let records = alloc(4, 12);
        let desc = alloc(8, 16);
        if records.is_null() || desc.is_null() {
            return;
        }
        std::ptr::write_volatile(records.cast::<u32>(), code);
        // One button: a combo's second button (focus mode's L3 + R3) is not the key's.
        let _ = like.0;
        std::ptr::write_volatile(records.add(4).cast::<u32>(), 0xf000);
        std::ptr::write_volatile(records.add(8).cast::<u32>(), like.1);
        std::ptr::write_volatile(desc.cast::<u32>(), 1);
        std::ptr::write_volatile(desc.add(4).cast::<u32>(), 1);
        std::ptr::write_volatile(desc.add(8).cast::<usize>(), records as usize);
        let reference: u32 = read32(like_entry + 0x18) & 0x00ff_ffff;
        let definition = read(like_entry + 8);
        // The definition's own factory (its vtable slot 4: 0x141405630 for plain presses,
        // 0x141405930 for hold / tap definitions, which make their own kind of binding).
        if definition == 0 || read(definition) == 0 {
            return;
        }
        let factory = read(read(definition) + 0x20);
        let image = base..base + 0x5f4_0000;
        if !image.contains(&factory) {
            tracing::warn!(target: "keyboard_events", code = format_args!("{code:#x}"), "deep bind: no binding factory in the definition");
            return;
        }
        let _ = MAKE_BINDING;
        let made = std::mem::transmute::<
            usize,
            unsafe extern "win64" fn(usize, usize, *const u32) -> usize,
        >(factory)(definition, desc as usize, &reference);
        if made == 0 || read(made + 8) != definition || read(made + 0x10) != desc as usize {
            tracing::warn!(target: "keyboard_events", action = format_args!("{:#010x}", read32(action + 0x128)), code = format_args!("{code:#x}"), made = format_args!("{made:#x}"), def_vtable = format_args!("{:#x}", read(definition).wrapping_sub(base) + 0x1_4000_0000), "deep bind: the title made no binding");
            return;
        }
        std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize)>(base + ADD_BINDING)(
            action, made,
        );
        static SAID: AtomicU64 = AtomicU64::new(0);
        if cfg!(feature = "diagnostics") && SAID.fetch_add(1, Ordering::Relaxed) < 600 {
            tracing::info!(target: "keyboard_events", action = format_args!("{:#010x}", read32(action + 0x128)), code = format_args!("{code:#x}"), bindings = read32(action + 4), "deep bind: binding of its own added");
        }
    }
}

/// An action fires only its **first** binding (seen in the title: INPUT_ATTACK
/// fires RT with the pad's binding first and left click with the key's first, never both). So the
static PAD_FIRST: AtomicBool = AtomicBool::new(false);
static REORDER: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());

pub fn pad_first() -> bool {
    !crate::enabled() || PAD_FIRST.load(Ordering::Relaxed)
}

pub fn keys_used() {
    if crate::enabled() && PAD_FIRST.load(Ordering::Relaxed) {
        set_order(false);
    }
}

/// Which pad's labels the prompts show: its face buttons' names and places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PadKind {
    Xbox = 0,
    PlayStation = 1,
    Nintendo = 2,
}

pub fn pad_used(kind: PadKind) {
    if PAD_KIND.swap(kind as u8, Ordering::Relaxed) != kind as u8 {
        tracing::info!(target: "keyboard_events", ?kind, "prompts: the controller in use changed kind");
    }
    if !PAD_FIRST.load(Ordering::Relaxed) {
        set_order(true);
    }
    claim_pad_device();
}

static PAD_KIND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(PadKind::Xbox as u8);

pub fn playstation() -> bool {
    PAD_KIND.load(Ordering::Relaxed) == PadKind::PlayStation as u8
}

pub fn nintendo() -> bool {
    PAD_KIND.load(Ordering::Relaxed) == PadKind::Nintendo as u8
}

pub(crate) fn pad_source_of_key(vk: u32) -> Option<u32> {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    let ids: Vec<u32> = DEEP
        .get()?
        .iter()
        .filter(|(k, _)| k & 0xff == vk & 0xff)
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    let actions: Vec<usize> = ids
        .iter()
        .map(|&id| find_action(base, id, &mut 0))
        .filter(|&a| a != 0)
        .collect();
    actions
        .iter()
        .filter(|&&a| action_active(a))
        .chain(actions.iter())
        .find_map(|&a| first_pad_source(a))
}

/// The pad source (0x3000..=0x3013) of the first of `action`'s bindings that has one.
pub(crate) fn first_pad_source(action: usize) -> Option<u32> {
    if action == 0 {
        return None;
    }
    // SAFETY: the action's binding list and descriptors, read only, as `reorder`.
    let read32 = |at: usize| unsafe { std::ptr::read_volatile(at as *const u32) };
    // SAFETY: as `read32` above, a pointer-sized field of the same objects.
    let read = |at: usize| unsafe { std::ptr::read_volatile(at as *const usize) };
    let n = read32(action + 4) as usize;
    let list = read(action + 8);
    if list == 0 || n > 64 {
        return None;
    }
    (0..n).find_map(|k| {
        let binding = read(list + 8 * k);
        if binding == 0 {
            return None;
        }
        let desc = read(binding + 0x10);
        if desc == 0 || read32(desc + 4) == 0 || read(desc + 8) == 0 {
            return None;
        }
        let code = read32(read(desc + 8));
        (code >> 16 == 0 && (0x3000..=0x3013).contains(&code)).then_some(code)
    })
}

/// Whether binding descriptor `desc` is one of `action`'s.
fn action_has_descriptor(action: usize, desc: usize) -> bool {
    // SAFETY: the action's binding list, read only, as `first_pad_source`.
    let read32 = |at: usize| unsafe { std::ptr::read_volatile(at as *const u32) };
    // SAFETY: as `read32` above, a pointer-sized field of the same objects.
    let read = |at: usize| unsafe { std::ptr::read_volatile(at as *const usize) };
    let n = read32(action + 4) as usize;
    let list = read(action + 8);
    if list == 0 || n > 64 {
        return false;
    }
    (0..n).any(|k| {
        let binding = read(list + 8 * k);
        binding != 0 && read(binding + 0x10) == desc
    })
}

/// The action (its id and object) one of whose bindings has descriptor `desc`: what the title is
/// making a prompt for when it builds icons from `desc` ([`crate::prompts::action`]). Kept per
/// descriptor and checked again on each use, since the title rebuilds bindings.
pub(crate) fn action_of_descriptor(desc: usize) -> Option<(u32, usize)> {
    static KEPT: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || desc == 0 {
        return None;
    }
    // SAFETY: the title's action array and its actions' binding lists, read only.
    let read32 = |at: usize| unsafe { std::ptr::read_volatile(at as *const u32) };
    // SAFETY: as `read32` above, a pointer-sized field of the same objects.
    let read = |at: usize| unsafe { std::ptr::read_volatile(at as *const usize) };
    {
        let kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(&(_, action)) = kept.iter().find(|k| k.0 == desc)
            && action_has_descriptor(action, desc)
        {
            return Some((read32(action + 0x128), action));
        }
    }
    let count = read32(base + ACTION_COUNT) as usize;
    let array = read(base + ACTION_ARRAY);
    if count == 0 || array == 0 {
        return None;
    }
    let action = (0..count)
        .map(|i| array + i * 0x160)
        .find(|&a| action_has_descriptor(a, desc))?;
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    kept.retain(|k| k.0 != desc);
    if kept.len() >= 4096 {
        kept.clear();
    }
    kept.push((desc, action));
    Some((read32(action + 0x128), action))
}

fn is_deep_key_code(code: u32) -> bool {
    code >> 16 != 0 && code & 0xffff == DEEP_LOW
}

fn is_pad_code(code: u32) -> bool {
    code >> 16 == 0 && code & 0xf000 == 0x3000
}

/// Picks which binding belongs at `list[0]` for `pad_first`, or `None` if `list[0]` is already
/// right. When keys lead, an action's primary key from the binds file takes precedence over any
/// secondary or conditional key that may sit earlier in the list.
fn preferred_front_index(codes: &[u32], pad_first: bool, primary_key: Option<u32>) -> Option<usize> {
    if codes.len() < 2 {
        return None;
    }
    let want = if pad_first {
        codes
            .iter()
            .any(|&c| is_deep_key_code(c))
            .then(|| codes.iter().position(|&c| is_pad_code(c)))
            .flatten()
    } else {
        primary_key
            .and_then(|pk| codes.iter().position(|&c| c == pk))
            .or_else(|| {
                codes
                    .iter()
                    .any(|&c| is_pad_code(c))
                    .then(|| codes.iter().position(|&c| is_deep_key_code(c)))
                    .flatten()
            })
    };
    want.filter(|&k| k != 0)
}

/// # Safety
/// `action` is one of the title's input actions with a readable binding list, under `REORDER`.
unsafe fn order_action_bindings(action: usize, pad_first: bool, primary_key: Option<u32>) -> bool {
    // SAFETY: as the caller's.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let n = read32(action + 4) as usize;
        let list = read(action + 8);
        if !(2..=64).contains(&n) || list == 0 {
            return false;
        }
        let first_code = |binding: usize| -> u32 {
            if binding == 0 {
                return 0;
            }
            let desc = read(binding + 0x10);
            if desc == 0 || read32(desc + 4) == 0 || read(desc + 8) == 0 {
                return 0;
            }
            read32(read(desc + 8))
        };
        let codes: Vec<u32> = (0..n).map(|k| first_code(read(list + 8 * k))).collect();
        let Some(k) = preferred_front_index(&codes, pad_first, primary_key) else {
            return false;
        };
        let a = read(list);
        let b = read(list + 8 * k);
        std::ptr::write_volatile(list as *mut usize, b);
        std::ptr::write_volatile((list + 8 * k) as *mut usize, a);
        true
    }
}

fn set_order(pad_first: bool) {
    let base = IMAGE.load(Ordering::Relaxed);
    if base == 0 || DEEP.get().is_none() {
        PAD_FIRST.store(pad_first, Ordering::Relaxed);
        return;
    }
    let primaries = primary_keys_snapshot();
    let _held = REORDER.lock().unwrap_or_else(|p| p.into_inner());
    if PAD_FIRST.swap(pad_first, Ordering::Relaxed) == pad_first {
        return;
    }
    // SAFETY: the title's action array and binding lists, read and reordered as add_own_binding
    // does, on the title's input thread.
    let moved = unsafe { reorder(base, pad_first, &primaries) };
    tracing::info!(target: "keyboard_events", pad_first, moved, "deep binds: first bindings follow the device in use");
}

/// # Safety
/// The title's actions; on its input thread under `REORDER`.
unsafe fn reorder(base: usize, pad_first: bool, primaries: &[(u32, u32)]) -> usize {
    // SAFETY: as the caller's.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let array = read(base + ACTION_ARRAY);
        let count = read32(base + ACTION_COUNT) as usize;
        if array == 0 {
            return 0;
        }
        let mut moved = 0;
        for i in 0..count {
            let action = array + i * 0x160;
            let id = read32(action + 0x128);
            let primary = primaries
                .iter()
                .find(|&&(a, _)| a == id)
                .map(|&(_, code)| code);
            if order_action_bindings(action, pad_first, primary) {
                moved += 1;
            }
        }
        moved
    }
}

/// # Safety
/// `action` is one of the title's input actions, on the title's thread.
unsafe fn add_action_code(base: usize, action: usize, code: u32) {
    // SAFETY: the action's fields and blocks of the title's own allocator.
    unsafe {
        let read32 = |at: usize| std::ptr::read_volatile(at as *const u32);
        let read = |at: usize| std::ptr::read_volatile(at as *const usize);
        let count = read32(action + 0x1c) as usize;
        let data = read(action + 0x20);
        if (0..count).any(|i| read32(data + 4 * i) == code) {
            return;
        }
        let cap = read32(action + 0x18) as usize;
        let mut data = data;
        if count == cap {
            let new_cap = cap + if cap < 2 { 1 } else { cap / 2 };
            let inline = action + 0x28;
            let block = if new_cap < 2 {
                inline
            } else {
                std::mem::transmute::<usize, unsafe extern "win64" fn(usize, usize) -> usize>(
                    base + ALLOCATE,
                )(4, new_cap * 4)
            };
            if block == 0 {
                return;
            }
            if count != 0 && block != data {
                std::ptr::copy_nonoverlapping(data as *const u32, block as *mut u32, count);
            }
            if data != 0 && data != inline && data != block {
                std::mem::transmute::<usize, unsafe extern "win64" fn(usize)>(base + FREE)(data);
            }
            std::ptr::write_volatile((action + 0x20) as *mut usize, block);
            std::ptr::write_volatile((action + 0x18) as *mut u32, new_cap as u32);
            data = block;
        }
        std::ptr::write_volatile((data + 4 * count) as *mut u32, code);
        std::ptr::write_volatile((action + 0x1c) as *mut u32, (count + 1) as u32);
    }
}

unsafe fn hook_activation(base: usize) {
    let at = base + ACTIVATE;
    // SAFETY: inside the mapped image; nothing runs yet.
    let found = unsafe { std::slice::from_raw_parts(at as *const u8, ACTIVATE_PROLOGUE.len()) };
    if found != ACTIVATE_PROLOGUE {
        tracing::warn!(target: "keyboard_events", "the action activation is not the expected code (another build?); no bindings");
        return;
    }
    let jump = |to: usize| -> [u8; 14] {
        let mut j = [0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        j[6..].copy_from_slice(&(to as u64).to_le_bytes());
        j
    };
    let mut code = ACTIVATE_PROLOGUE.to_vec();
    code.extend(jump(at + ACTIVATE_PROLOGUE.len()));
    let Ok(trampoline) = pengvin_linux::mem::code(&code) else {
        return;
    };
    TRAMPOLINE.store(trampoline.as_ptr() as usize, Ordering::Relaxed);
    IMAGE.store(base, Ordering::Relaxed);
    let mut patch = [0x90u8; 19];
    patch[..14].copy_from_slice(&jump(activate as unsafe extern "win64" fn(usize) as usize));
    // SAFETY: the title's function head (checked above), made writable for the write and put back.
    if unsafe { pengvin_linux::mem::patch(at, patch.len(), |bytes| bytes.copy_from_slice(&patch)) }.is_err() {
        return;
    }
    tracing::info!(target: "keyboard_events", binds = BINDS.get().map_or(0, Vec::len), "keyboard bindings go in at each action activation");
}

#[must_use]
pub fn started() -> bool {
    IMAGE.load(Ordering::Relaxed) != 0
}

pub const DEFAULT_KEY_BINDS: &str = include_str!("../../../config/key-binds.rdr2.txt");

pub fn start(base: usize) {
    IMAGE.store(base, Ordering::Relaxed);
    const NATIVE_KEYS: &str = include_str!("../../../config/native-keys.default.txt");
    *KEY_MAP.lock().unwrap_or_else(|p| p.into_inner()) = parse_native_keys(NATIVE_KEYS);
    let _ = NEGATED.set(negated_axes(NATIVE_KEYS));
    let _ = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Io,
        "menu watch",
        0,
        move || watch_menus(base),
    );
    let mut binds = Vec::new();
    let deep_spec = if !crate::enabled() {
        None
    } else {
        match &crate::settings::settings().key_binds {
            crate::settings::KeyBinds::BuiltIn => Some(parse_key_binds_file(DEFAULT_KEY_BINDS)),
            crate::settings::KeyBinds::Keys(binds) => Some(binds.keys.clone()),
            crate::settings::KeyBinds::File(file) => match std::fs::read_to_string(file) {
                Ok(text) => Some(parse_key_binds_file(&text)),
                Err(e) => {
                    tracing::warn!(target: "keyboard_events", error = %e, file = %file, "key binds: file not read");
                    None
                }
            },
        }
    };
    if let Some(deep) = deep_spec {
        let spec = format!("{} keys", deep.len());
        binds.extend(binding_records(&deep));
        tracing::info!(target: "keyboard_events", keys = deep.len(), records = binds.len(), spec, "deep binds: keys get sources of their own");
        let _ = DEEP.set(deep);
    }
    // SAFETY: called before the title runs, as the activation hook.
    unsafe { crate::turn::install(base) };
    {
        if !binds.is_empty() && BINDS.set(binds).is_ok() {
            // SAFETY: called before the title runs (run.rs, with the other image patches).
            unsafe { hook_activation(base) };
            // SAFETY: as above.
            unsafe { exclusive::install(base) };
        }
    }
    listen::start(base);
    let spawned = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Background, "keyboard events", 0, move || {
        let read = |at: usize| -> usize {
            // SAFETY: pointer-sized words of the mapped image or of title objects it points at.
            unsafe { std::ptr::read_volatile(at as *const usize) }
        };
        let (keyboard, object, handler) = loop {
            let keyboard = read(base + KEYBOARD_SLOT);
            let pad = read(base + PAD_SLOT);
            if keyboard != 0 && pad != 0 {
                let node = read(pad + 8);
                if node != 0 {
                    break (keyboard, read(node), read(node + 8));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        };
        if handler != base + BUFFER_HANDLER {
            tracing::warn!(target: "keyboard_events", handler = format_args!("+{:#x}", handler.wrapping_sub(base)), "the pad's subscriber is not the expected buffer; left alone");
            return;
        }
        if read(keyboard + 8) != 0 {
            tracing::warn!(target: "keyboard_events", "the keyboard already has a subscriber; left alone");
            return;
        }
        // SAFETY: `handler` is the title's function at `BUFFER_HANDLER` (checked above), of the
        // `Handler` signature.
        let handler_fn: Handler = unsafe { std::mem::transmute::<usize, Handler>(handler) };
        *RELAY_TARGET.lock().unwrap_or_else(|p| p.into_inner()) = Some((object, handler_fn));
        let me = Box::leak(Box::new(Relay {
            object: object as *mut c_void,
            handler: handler_fn,
        }));
        let node: &'static mut [usize; 8] = Box::leak(Box::new([0usize; 8]));
        node[0] = std::ptr::from_mut(me) as usize;
        node[1] = relay as Handler as usize;
        // SAFETY: the keyboard device's list head, one pointer-sized store.
        unsafe { std::ptr::write_volatile((keyboard + 8) as *mut usize, node.as_ptr() as usize) };
        tracing::info!(
            target: "keyboard_events",
            keyboard = format_args!("{keyboard:#x}"),
            buffer = format_args!("{object:#x}"),
            "the keyboard's events now reach the title's input buffer"
        );
    });
    if let Err(e) = spawned {
        tracing::warn!(target: "keyboard_events", error = %e, "keyboard events did not start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_radio_key_tapped_is_d_pad_down_and_held_is_d_pad_left_until_let_go() {
        let t0 = std::time::Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let z = u32::from(b'Z');

        let mut tap = RadioZ::Idle;
        tap.press(z, 0x3002, at(0));
        assert_eq!(tap.buttons(at(100)), (None, false), "not yet a hold: nothing");
        assert!(tap.release(z, at(120)));
        assert_eq!(tap.buttons(at(130)), (Some(0x3002), false), "a tap: its own button (Z: d-pad down)");
        assert_eq!(tap.buttons(at(120) + RADIO_TAP), (None, false), "the tap's pulse ends");
        assert_eq!(tap, RadioZ::Idle);

        let mut hold = RadioZ::Idle;
        hold.press(z, 0x3002, at(0));
        assert_eq!(hold.buttons(at(0) + RADIO_HOLD), (None, true), "held: d-pad left");
        hold.press(z, 0x3002, at(400));
        assert_eq!(hold.buttons(at(2_000)), (None, true), "still held: still the radio");
        assert!(!hold.release(u32::from(b'Q'), at(2_100)), "another key's release is not its");
        assert!(hold.release(z, at(2_200)));
        assert_eq!(hold.buttons(at(2_210)), (None, false), "let go: no button, no tap");
    }

    /// An ask for picture 26 while aiming, or within the grace after the aim lets go, does not
    /// hand the mouse to the right stick; a lockpick's asks (no aim) do, for the hold.
    #[test]
    fn the_turned_stick_picture_counts_only_away_from_an_aim() {
        let asks = [
            ("never aimed: a lockpick", 5_000, 0, true),
            ("the aim's own ask, while aiming", 10_120, 10_120, false),
            ("280 ms after the aim: still the aim's", 10_400, 10_120, false),
            ("301 ms after the aim", 10_421, 10_120, true),
        ];
        for (case, now, aim_seen, counts) in asks {
            assert_eq!(rotate_ask_counts(now, aim_seen), counts, "{case}");
        }
        let modes = [
            ("a counted ask within the hold", 5_400, 5_000, false, true),
            ("the hold has passed", 5_501, 5_000, false, false),
            ("aiming", 5_100, 5_000, true, false),
            ("never asked", 5_100, 0, false, false),
        ];
        for (case, now, asked, aiming, up) in modes {
            assert_eq!(rotate_up(now, asked, aiming), up, "{case}");
        }
    }

    #[test]
    fn a_turned_stick_screen_holds_the_stick_only_while_the_look_is_off_it() {
        use Rotate::*;
        let cases = [
            ("no prompt", Idle, false, true, Idle, false),
            ("a hint beside a live camera", Idle, true, true, Idle, false),
            ("prompt, look off", Idle, true, false, LookOff, true),
            ("look back while the hint stays", LookOff, true, true, Ended, false),
            ("ended until the prompt goes", Ended, true, false, Ended, false),
            ("prompt gone", Ended, false, true, Idle, false),
        ];
        for (case, state, asked, look, next, on) in cases {
            assert_eq!(rotate_step(state, asked, look), (next, on), "{case}");
        }
    }

    #[test]
    fn only_a_key_or_mouse_button_is_a_keys_source() {
        let cases = [
            ("right click", 0x7d00, true),
            ("W", 0x5700, true),
            ("the stand-in's right stick", 0x30_1101, false),
            ("the stand-in's pad, taken", 0x30_1201, false),
            ("none", 0, false),
        ];
        for (case, source, keys) in cases {
            assert_eq!(is_keys_source(source), keys, "{case}");
        }
    }

    /// The menu watch's release reaches the title's handler on a thread the loader's start hook
    /// gave a TEB, not on the watch's own (#1823), and lets the keys go.
    #[test]
    fn a_release_into_a_menu_runs_on_a_thread_with_a_teb() {
        static STARTED: pengvin_probe::Mutex<Vec<std::thread::ThreadId>> =
            pengvin_probe::Mutex::new(Vec::new());
        static HANDLED: pengvin_probe::Mutex<Vec<(std::thread::ThreadId, u32, u32)>> =
            pengvin_probe::Mutex::new(Vec::new());
        fn on_start(_tid: u32, _low: usize, _high: usize) {
            STARTED.lock().unwrap().push(std::thread::current().id());
        }
        fn on_exit(_tid: u32, _code: u32) {}
        unsafe extern "win64" fn handler(_object: *mut c_void, event: *const Event) {
            // SAFETY: the event `release_all_held` made, for this call.
            let e = unsafe { *event };
            HANDLED
                .lock()
                .unwrap()
                .push((std::thread::current().id(), e.source, e.kind));
        }
        use pengvin_win32::thread::{ThreadHooks, register_thread_hooks};
        register_thread_hooks(Some(ThreadHooks {
            on_thread_start: on_start,
            on_thread_exit: on_exit,
        }));
        *RELAY_TARGET.lock().unwrap() = Some((0x1000, handler));
        apply_press(
            &mut HELD.lock().unwrap(),
            0x57,
            0x3011,
            true,
            -1.0,
            |_, _, _| {},
        );

        release_all_held_into_menu();

        *RELAY_TARGET.lock().unwrap() = None;
        register_thread_hooks(None);
        let handled = HANDLED.lock().unwrap().clone();
        let started = STARTED.lock().unwrap().clone();
        assert_eq!(handled.len(), 1, "{handled:?}");
        let (on, source, kind) = handled[0];
        assert_eq!((source, kind), (0x3011 << 8 | PAD_INDEX, 3));
        assert_ne!(on, std::thread::current().id());
        assert!(started.contains(&on), "{started:?}");
        assert!(HELD.lock().unwrap().is_empty());
    }

    #[test]
    fn pad_first_stays_true_when_keyboard_mouse_is_disabled() {
        crate::settings::install(crate::settings::Settings {
            keyboard_mouse: false,
            style: crate::settings::Style::Rdr2,
            key_binds: crate::settings::KeyBinds::BuiltIn,
            mouse_tune: None,
            rico: crate::settings::Rico::default(),
        });
        PAD_FIRST.store(false, Ordering::Relaxed);
        assert!(pad_first(), "controller prompts must be active when keyboard_mouse is false");
        keys_used();
        assert!(pad_first(), "keys_used must not disable controller prompts when keyboard_mouse is false");
    }

    #[test]
    fn a_key_can_have_if_and_unless_conditions_together() {
        let lr = u64::from(joaat("INPUT_MOVE_LR"));
        let lock = u64::from(joaat("INPUT_INTERACT_LOCKON"));
        let cases = [
            ("WheelUp unless INPUT_MOVE_LR", Some(("WheelUp", [lr, 0, 0, 0]))),
            ("Tab if 0x10", Some(("Tab", [0x10 | IF_MARK, 0, 0, 0]))),
            ("WheelUp if INPUT_MOVE_LR unless INPUT_INTERACT_LOCKON", Some(("WheelUp", [lr | IF_MARK, lock, 0, 0]))),
            ("E if A + B", Some(("E", [u64::from(joaat("A")) | IF_MARK, u64::from(joaat("B")) | IF_MARK, 0, 0]))),
            ("Space", None),
        ];
        for (spec, want) in cases {
            assert_eq!(conditions(spec), want, "{spec}");
        }
    }

    #[test]
    fn a_prompt_shows_the_first_key_that_does_its_action_now() {
        // R (0x9b, live off the weapon wheel), E (0x9c, live on it), as the radio's turn-off.
        let keys = [0x9b, 0x9c];
        assert_eq!(first_live(&keys, |vk| vk == 0x9b), Some(0x9b));
        assert_eq!(first_live(&keys, |vk| vk == 0x9c), Some(0x9c));
        // None live (no title yet): the first written.
        assert_eq!(first_live(&keys, |_| false), Some(0x9b));
        assert_eq!(first_live(&[], |_| true), None);
    }

    #[test]
    fn the_shipped_binds_fit_the_stand_in_keys() {
        // Each distinct (key, condition) and each "Key!" takes a stand-in key; past STAND_INS a
        // binding is dropped at start with only a warning.
        let text = include_str!("../../../config/key-binds.rdr2.txt");
        let mut pairs: Vec<(u32, [u64; 4])> = Vec::new();
        for line in text.lines().map(|l| l.split('#').next().unwrap_or("")) {
            let Some((_, keys)) = line.split_once('=') else { continue };
            for key in keys.split(',').map(str::trim).filter(|k| !k.is_empty()) {
                let pair = match key.strip_suffix('!') {
                    Some(k) => key_code(k.trim()).map(|c| (c, [0u64; 4])),
                    None => conditions(key).and_then(|(k, ids)| key_code(k).map(|c| (c, ids))),
                };
                if let Some(p) = pair.filter(|p| !pairs.contains(p)) {
                    pairs.push(p);
                }
            }
        }
        assert!(pairs.len() <= STAND_INS, "{} stand-ins wanted, {STAND_INS} kept", pairs.len());
        let codes: Vec<u32> = (0..STAND_INS as u32).map(stand_in_code).collect();
        assert!(codes.iter().all(|c| codes.iter().filter(|d| *d == c).count() == 1));
    }

    #[test]
    fn a_native_keys_minus_is_the_axis_negative_half_for_that_key() {
        let text = "W = INPUT_MOVE_UP_ONLY, -INPUT_MOVE_UD | -0x1234\nS = INPUT_MOVE_UD\n";
        let map = parse_native_keys(text);
        assert_eq!(map[0].1, vec![joaat("INPUT_MOVE_UP_ONLY"), joaat("INPUT_MOVE_UD")]);
        assert_eq!(map[0].2, vec![0x1234]);
        assert_eq!(negated_axes(text), vec![(0x57, joaat("INPUT_MOVE_UD")), (0x57, 0x1234)]);
        let _ = NEGATED.set(negated_axes(text));
        let stick = vec![(0x3011, true, 1.0), (0x3006, false, 1.0)];
        assert_eq!(signed(0x57, joaat("INPUT_MOVE_UD"), stick.clone()), vec![(0x3011, true, -1.0), (0x3006, false, 1.0)]);
        assert_eq!(signed(0x53, joaat("INPUT_MOVE_UD"), stick.clone()), stick);
    }

    #[test]
    fn native_keys_lines_take_names_and_hex_ids() {
        let map = parse_native_keys("RightClick = INPUT_AIM, 0x51104035 | INPUT_FRONTEND_CANCEL\nF5 = 0xzz\n");
        assert_eq!(map[0].1, vec![joaat("INPUT_AIM"), 0x5110_4035]);
        assert_eq!(map[0].2, vec![joaat("INPUT_FRONTEND_CANCEL")]);
        assert_eq!(map.len(), 1, "a line with no valid id is dropped");
    }

    #[test]
    fn a_keyless_action_gets_its_buttons_home_key_from_pad_lines() {
        parse_key_binds_file("INPUT_JUMP = Space\nPAD_SQUARE = F\nINPUT_X = F\nPAD_CROSS = Space\nPAD_R1 = Nope\nPAD_L1 = K\n");
        let homes = HOME_KEYS.lock().unwrap().clone();
        assert_eq!(homes, vec![(0x3007, 0x46), (0x3006, 0x20)], "K names no action: no home");
        let cases = [
            ("keyless, Square", 0x3007, true, Some(0x46)),
            ("keyless, Cross", 0x3006, true, Some(0x20)),
            ("has a key of its own", 0x3007, false, None),
            ("a button with no home key", 0x300b, true, None),
        ];
        for (case, button, keyless, want) in cases {
            assert_eq!(home_key(&homes, button, keyless), want, "{case}");
        }
    }

    #[test]
    fn a_held_key_that_bounced_back_does_not_move_to_the_action_its_own_hold_put_up_again() {
        let t0 = std::time::Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let (l2, l1) = (vec![0x3009], vec![0x3008]);
        let mut moves = Moves { last: Vec::new(), bounced: Vec::new() };

        assert!(moves.may_move(0x7d, &l2, &l1, at(0)), "a new action takes the key");
        assert!(moves.may_move(0x7d, &l1, &l2, at(250)), "it ended at once: back");
        assert!(!moves.may_move(0x7d, &l2, &l1, at(1_000)), "not there again this hold");

        moves.keep(&[]);
        assert!(moves.may_move(0x7d, &l2, &l1, at(2_000)), "let go: a new hold starts afresh");

        let mut slow = Moves { last: Vec::new(), bounced: Vec::new() };
        assert!(slow.may_move(0x57, &[0x3000], &[0x3011], at(0)));
        assert!(slow.may_move(0x57, &[0x3011], &[0x3000], at(0) + BOUNCE));
        assert!(slow.may_move(0x57, &[0x3000], &[0x3011], at(0) + BOUNCE * 2), "a slow change is not a bounce");
    }

    #[test]
    fn reorder_promotes_primary_key_ahead_of_secondary_bindings() {
        let pad_rt = 0x300c;
        let left_click = 0x7c << 16 | DEEP_LOW;
        let emote_e = 0x8c << 16 | DEEP_LOW;
        let cases = [
            (
                "pad first at activation leaves stand-in ahead; keys-first still promotes primary",
                &[pad_rt, emote_e, left_click] as &[u32],
                false,
                Some(left_click),
                Some(2),
            ),
            (
                "stand-in already first; keys-first promotes primary",
                &[emote_e, pad_rt, left_click],
                false,
                Some(left_click),
                Some(2),
            ),
            (
                "primary already first; no swap",
                &[left_click, pad_rt, emote_e],
                false,
                Some(left_click),
                None,
            ),
            (
                "pad-first promotes pad binding even when secondary key sits earlier",
                &[emote_e, pad_rt, left_click],
                true,
                Some(left_click),
                Some(1),
            ),
            (
                "multi-key action with no pad binding still puts primary first",
                &[emote_e, left_click],
                false,
                Some(left_click),
                Some(1),
            ),
            (
                "home-key action without BY_ACTION entry falls back to first deep key",
                &[pad_rt, left_click],
                false,
                None,
                Some(1),
            ),
            (
                "pad-only action is left alone",
                &[pad_rt, 0x300b],
                false,
                None,
                None,
            ),
            (
                "single binding cannot swap",
                &[pad_rt],
                false,
                Some(left_click),
                None,
            ),
        ];
        for (case, codes, pad_first, primary, want) in cases {
            assert_eq!(preferred_front_index(codes, pad_first, primary), want, "{case}");
        }
    }

    #[test]
    fn a_key_follows_a_prompt_that_shows_it_and_holds_its_button_only_when_the_binds_miss_its_action() {
        let back = joaat("INPUT_GAME_MENU_CANCEL");
        let exit = joaat("INPUT_CURSOR_CANCEL_HOLD");
        let pause = joaat("INPUT_FRONTEND_PAUSE");
        let drives = |id: u32| id == back;
        let p = |action: Option<u32>, source: Option<u32>| KeyPrompt { action, source };
        let cases = [
            ("action Esc does: the press is enough", p(Some(back), Some(0x3005)), true, None),
            ("action Esc misses: its button", p(Some(exit), Some(0x3005)), true, Some(0x3005)),
            ("action unknown, a pad picture: its button", p(None, Some(0x3005)), true, Some(0x3005)),
            ("action unknown, no button: only no pause", p(None, None), true, None),
            ("the pause's own prompt", p(Some(pause), Some(0x300f)), false, None),
            ("the Menu button's prompt", p(None, Some(0x300f)), false, None),
            ("a stick is no button", p(Some(exit), Some(0x3010)), true, None),
        ];
        for (name, prompt, obeyed, sent) in cases {
            assert_eq!(obeys_esc_prompt(prompt), obeyed, "{name}");
            assert_eq!(prompt_source(prompt, drives), sent, "{name}");
        }
    }
}
