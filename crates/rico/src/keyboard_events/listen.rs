//! Pad sources are `0x3000..=0x3013` (triggers 0x3009 / 0x300c, sticks 0x3010 LX, 0x3011 LY, 0x3012 RX, 0x3013 RY).
//! The word at +0xe4 is read as f32; that it is the action's value is UNCONFIRMED.
//! Icon function (title +0x2a52d80): up to 6 numbers inline at list+0, count at list+0x18; byte arguments 5 to 9 pick the wrapper.

mod readers;
mod watch;

use super::{ACTION_ARRAY, ACTION_COUNT, source_slot};

const SOURCES: std::ops::RangeInclusive<u32> = 0x3000..=0x3013;

pub(super) fn start(base: usize) {
    if !crate::settings::settings().rico.listen {
        return;
    }
    // SAFETY: called before the title runs (`keyboard_events::start`, with the other patches).
    unsafe { icons::hook(base) };
    // SAFETY: as above.
    unsafe { readers::install(base) };
    let spawned = pengvin_linux::thread::spawn(
        pengvin_linux::thread::Class::Background,
        "rico listen",
        0,
        move || run(base),
    );
    match spawned {
        Ok(_) => {
            tracing::info!(target: "rico::listen", "listen: Pause logs the active actions and each pad source's actions; Scroll Lock starts the watch")
        }
        Err(e) => tracing::warn!(target: "rico::listen", error = %e, "listen did not start"),
    }
}

fn read32(at: usize) -> u32 {
    // SAFETY: words of the title's input system objects, read only (as the deep binds read them).
    unsafe { std::ptr::read_volatile(at as *const u32) }
}

fn read(at: usize) -> usize {
    // SAFETY: as in `read32`.
    unsafe { std::ptr::read_volatile(at as *const usize) }
}

fn bound(base: usize, code: u32) -> Vec<(u32, usize)> {
    let Some(slot) = source_slot(base, code) else {
        return Vec::new();
    };
    let array = read(base + ACTION_ARRAY);
    let mut out = Vec::new();
    for list in [slot + 8, slot + 0x18] {
        let data = read(list + 8);
        for i in 0..(read32(list + 4) as usize).min(64) {
            let binding = read(data + 8 * i);
            // SAFETY: the binding's action index (u16 at +0x18), read only.
            let index =
                usize::from(unsafe { std::ptr::read_volatile((binding + 0x18) as *const u16) });
            let action = array + index * 0x160;
            out.push((read32(action + 0x128), action));
        }
    }
    out
}

fn down(vk: u16) -> bool {
    u8::try_from(vk).is_ok_and(|k| pengvin_win32::window::keys_down().contains(&k))
}

const VK_PAUSE: u16 = 0x13;
const VK_SCROLL: u16 = 0x91;
const VK_INSERT: u16 = 0x2d;

fn run(base: usize) {
    let started = std::time::Instant::now();
    let mut round = 0u32;
    let mut pause_was = false;
    let mut watching = false;
    let mut watched: Vec<(u32, u32, usize, u32, u32)> = Vec::new();
    let mut refreshed = started;
    let mut events: Vec<String> = Vec::new();
    let mut flushed = started;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(5));
        let pause = down(VK_PAUSE);
        if pause && !pause_was {
            round += 1;
            log_round(base, round);
        }
        pause_was = pause;
        if down(VK_INSERT) {
            tracing::info!(target: "rico::listen", "listen: watching a camera's direction for 3 s (Insert)");
            watch::watch(base);
            while down(VK_INSERT) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        if !watching && down(VK_SCROLL) {
            watching = true;
            tracing::info!(target: "rico::listen", "listen: watch started (Scroll Lock)");
        }
        if !watching {
            continue;
        }
        if refreshed.elapsed() > std::time::Duration::from_millis(500) || watched.is_empty() {
            refreshed = std::time::Instant::now();
            for code in SOURCES {
                for (id, action) in bound(base, code) {
                    if !watched.iter().any(|w| w.0 == code && w.2 == action) {
                        watched.push((
                            code,
                            id,
                            action,
                            read32(action + 0x158),
                            read32(action + 0xe4),
                        ));
                    }
                }
            }
        }
        let ms = started.elapsed().as_millis();
        for w in &mut watched {
            let flags = read32(w.2 + 0x158);
            let rose = flags & !w.3;
            if rose & 0x5 != 0 {
                let held = if rose & 1 != 0 { "held" } else { "" };
                let used = if rose & 4 != 0 { "+used" } else { "" };
                events.push(format!("{ms}:{:x}:{:08x}/{held}{used}", w.0, w.1));
            }
            w.3 = flags;
            let value = read32(w.2 + 0xe4);
            if value != w.4 {
                let (was, now) = (f32::from_bits(w.4), f32::from_bits(value));
                if (now - was).abs() > 0.05 || (now == 0.0) != (was == 0.0) {
                    events.push(format!("{ms}:{:x}:{:08x}={now:.2}", w.0, w.1));
                    w.4 = value;
                }
            }
        }
        if !events.is_empty() && flushed.elapsed() > std::time::Duration::from_secs(1) {
            flushed = std::time::Instant::now();
            tracing::info!(target: "rico::listen", watched = watched.len(), events = %events.join(" "), "listen: watch");
            events.clear();
        }
    }
}

fn log_round(base: usize, round: u32) {
    readers::log_round(round);
    for code in SOURCES {
        let audit = super::audit_source(code);
        if audit.is_empty() {
            continue;
        }
        let line: Vec<String> = audit
            .iter()
            .map(|&(id, vk, _)| match vk {
                Some(vk) => format!("{id:08x}={vk:#x}"),
                None => format!("{id:08x}=-"),
            })
            .collect();
        tracing::info!(target: "rico::listen", round, source = format_args!("{code:#x}"), keys = %line.join(" "), "listen: binding audit (action=key)");
        if let Some((shown, ids)) = super::borrowed_prompt_key(&audit) {
            let ids: Vec<String> = ids.iter().map(|id| format!("{id:08x}")).collect();
            tracing::info!(target: "rico::listen", round, source = format_args!("{code:#x}"), shown = format_args!("{shown:#x}"), n = ids.len(), actions = %ids.join(" "), "listen: prompt key borrowed (shown key does not drive these)");
        }
    }
    let array = read(base + ACTION_ARRAY);
    let count = read32(base + ACTION_COUNT) as usize;
    let active: Vec<String> = (0..count)
        .map(|i| array + i * 0x160)
        .filter(|&a| read32(a + 0x158) & 2 != 0)
        .map(|a| format!("{:08x}/{:x}", read32(a + 0x128), read32(a + 0x158)))
        .collect();
    tracing::info!(target: "rico::listen", round, n = active.len(), actions = %active.join(" "), "listen: active actions");
    for code in SOURCES {
        let ids: Vec<String> = bound(base, code)
            .iter()
            .map(|&(id, a)| format!("{id:08x}/{:x}", read32(a + 0x158)))
            .collect();
        if !ids.is_empty() {
            tracing::info!(target: "rico::listen", round, source = format_args!("{code:#x}"), n = ids.len(), actions = %ids.join(" "), "listen: source's actions");
        }
    }
}

mod icons {
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The title's "make a prompt's icons from a list of numbers" (Series 1.0.2.1) and its first
    /// 19 bytes (eight pushes and `sub rsp, 0xe8`, all position independent).
    const MAKE_ICONS: usize = 0x2a5_2d80;
    const MAKE_ICONS_HEAD: [u8; 19] = [
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec,
        0xe8, 0, 0, 0,
    ];

    static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

    /// Its eleven arguments (four in registers, seven on the stack; bytes are passed widened).
    type MakeIcons = unsafe extern "win64" fn(
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
    ) -> usize;

    #[allow(clippy::too_many_arguments)]
    unsafe extern "win64" fn make_icons(
        a1: usize,
        list: usize,
        a3: usize,
        a4: usize,
        a5: usize,
        a6: usize,
        a7: usize,
        a8: usize,
        a9: usize,
        a10: usize,
        a11: usize,
    ) -> usize {
        log(list, [a5, a6, a7, a8, a9].map(|v| v as u8));
        // SAFETY: the trampoline runs the displaced head and goes on in the title's function,
        // with the arguments it was called with.
        unsafe {
            std::mem::transmute::<usize, MakeIcons>(ORIGINAL.load(Ordering::Relaxed))(
                a1, list, a3, a4, a5, a6, a7, a8, a9, a10, a11,
            )
        }
    }

    fn log(list: usize, bytes: [u8; 5]) {
        if list == 0 {
            return;
        }
        // SAFETY: the title's list, as its own function is about to read it.
        let (count, ids, wrapper, b2d, b2f) = unsafe {
            let count = std::ptr::read_volatile((list + 0x18) as *const u32);
            let ids: Vec<i32> = (0..count.min(6) as usize)
                .map(|i| std::ptr::read_volatile((list + 4 * i) as *const i32))
                .collect();
            (
                count,
                ids,
                std::ptr::read_volatile((list + 0x20) as *const usize) != 0,
                std::ptr::read_volatile((list + 0x2d) as *const u8),
                std::ptr::read_volatile((list + 0x2f) as *const u8),
            )
        };
        let minigame = super::super::IN_MINIGAME.load(Ordering::Relaxed);
        let key = format!("{ids:?} {bytes:?} {wrapper} {b2d:#x} {b2f:#x} {minigame}");
        static SEEN: pengvin_probe::Mutex<Vec<String>> = pengvin_probe::Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
        if seen.contains(&key) || seen.len() >= 2000 {
            return;
        }
        seen.push(key);
        tracing::info!(
            target: "rico::listen",
            count,
            ids = ?ids,
            args5to9 = ?bytes,
            wrapper,
            list2d = format_args!("{b2d:#x}"),
            list2f = format_args!("{b2f:#x}"),
            minigame,
            "listen: icons made"
        );
    }

    /// # Safety
    /// Before the title runs; `base` is the mapped image.
    pub(super) unsafe fn hook(base: usize) {
        // SAFETY: per the caller, before the title runs.
        let placed = unsafe {
            crate::hooks::trampoline(
                base + MAKE_ICONS,
                &MAKE_ICONS_HEAD,
                make_icons as MakeIcons as usize,
            )
        };
        match placed {
            Some(original) => {
                ORIGINAL.store(original, Ordering::Relaxed);
                tracing::info!(target: "rico::listen", "listen: the title's icon lists are logged");
            }
            None => {
                tracing::warn!(target: "rico::listen", "the icon-list function is not the expected code (another build?); icons not logged")
            }
        }
    }

}
