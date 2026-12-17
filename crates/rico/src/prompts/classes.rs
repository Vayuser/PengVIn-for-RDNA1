//! The title's `getDefinition` native (+0x58f2af0, Series 1.0.2.1) passes the name to a lookup (+0x58f2b90: `(domain, vm, result, text, length)`), wrapped here.

use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The lookup by name and its first 14 bytes (`push rsi; push rdi; push rbx; sub rsp, 0x60;
/// mov eax, [rsp+0xa0]`, all position independent).
const LOOKUP: usize = 0x58f_2b90;
const LOOKUP_HEAD: [u8; 14] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x60, 0x8b, 0x84, 0x24, 0xa0, 0x00, 0x00, 0x00,
];

const CLASS_PREFIX: &[u8] = b"input_icons.Main_Button_";

const LEFT_STICK: [i32; 9] = [12, 13, 14, 15, 17, 18, 19, 20, 58];

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type Lookup = unsafe extern "win64" fn(usize, usize, usize, *const u8, usize) -> usize;

fn shown_as(number: i32) -> i32 {
    if let Some(picture) = super::controller_picture(number) {
        return picture;
    }
    if matches!(number, 27 | 28)
        && let Some(cap) = super::lock_on_cap()
    {
        return cap;
    }
    if LEFT_STICK.contains(&number) && minigame_lately() {
        let w = super::icon_number_for(0x57 << 16 | 0x30ff, 0, 0);
        if w >= 0 {
            return w;
        }
    }
    if let Some((code, a, b)) = super::pad_source_of_picture(number) {
        // No key does it here: "?", so a missing binding shows.
        let unbound = super::unbound_cap();
        return super::live_key_cap(code, a, b).unwrap_or(if unbound >= 0 {
            unbound
        } else {
            number
        });
    }
    number
}

/// A minigame's prompts fade out after it ends: its left-stick pictures keep its key this long.
const MINIGAME_FADE: std::time::Duration = std::time::Duration::from_millis(1500);

/// Whether a minigame is on, or ended less than [`MINIGAME_FADE`] ago.
fn minigame_lately() -> bool {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
    if crate::keyboard_events::minigame_now() {
        *last = Some(std::time::Instant::now());
        return true;
    }
    last.is_some_and(|t| t.elapsed() < MINIGAME_FADE)
}

/// Cached for 100 ms per picture and device, as every icon asks every frame.
fn live_shown(number: i32) -> i32 {
    type Kept = Vec<(i32, u8, std::time::Instant, i32)>;
    static KEPT: Mutex<Kept> = Mutex::new(Vec::new());
    let pad = if !crate::keyboard_events::pad_first() {
        0u8
    } else if crate::keyboard_events::playstation() {
        2
    } else if crate::keyboard_events::nintendo() {
        3
    } else {
        1
    };
    let now = std::time::Instant::now();
    {
        let kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(&(_, _, _, shown)) = kept.iter().find(|&&(n, p, at, _)| {
            n == number && p == pad && now.duration_since(at).as_millis() < 100
        }) {
            return shown;
        }
    }
    let shown = match u32::try_from(number) {
        Ok(cap) if super::is_key_cap(cap) => super::controller_picture_for_cap(cap).unwrap_or(number),
        _ => shown_as(number),
    };
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    kept.retain(|&(n, _, at, _)| n != number && now.duration_since(at).as_secs() < 5);
    kept.push((number, pad, now, shown));
    shown
}

fn live_answer(name: &[u8]) -> Option<&'static [u8]> {
    let asked = name.strip_prefix(b"rico:")?;
    let split = asked.windows(2).position(|w| w == b"::")?;
    let mut dotted = asked[..split].to_vec();
    dotted.push(b'.');
    dotted.extend_from_slice(&asked[split + 2..]);
    let (at, number) = icon_number(&dotted)?;
    let picture = u32::try_from(number).ok()?.checked_sub(super::LIVE_BASE)?;
    crate::keyboard_events::note_prompt_picture(picture);
    let shown = live_shown(i32::try_from(picture).ok()?);
    crate::keyboard_events::note_shown_picture(picture, shown);
    let shown = super::built_as(shown);
    Some(name_for(&dotted[..at], shown))
}

fn icon_number(name: &[u8]) -> Option<(usize, i32)> {
    let at = name
        .windows(CLASS_PREFIX.len())
        .rposition(|w| w == CLASS_PREFIX)?
        + CLASS_PREFIX.len();
    let digits = std::str::from_utf8(&name[at..]).ok()?;
    Some((at, digits.parse().ok()?))
}

static NAMES: Mutex<Vec<(Vec<u8>, &'static [u8])>> = Mutex::new(Vec::new());

fn name_for(prefix: &[u8], number: i32) -> &'static [u8] {
    let mut name = prefix.to_vec();
    name.extend_from_slice(number.to_string().as_bytes());
    let mut names = NAMES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((_, kept)) = names.iter().find(|(n, _)| *n == name) {
        return kept;
    }
    let mut text = name.clone();
    text.push(0);
    let kept: &'static [u8] = Box::leak(text.into_boxed_slice());
    names.push((name, kept));
    kept
}

fn listening() -> bool {
    crate::settings::settings().rico.listen
}

unsafe extern "win64" fn lookup(
    domain: usize,
    vm: usize,
    result: usize,
    text: *const u8,
    len: usize,
) -> usize {
    let len = len & 0xffff_ffff;
    let (mut text, mut len) = (text, len);
    if !text.is_null() && len < 256 {
        // SAFETY: the name's characters, as the title's lookup is about to read them.
        let name = unsafe { std::slice::from_raw_parts(text, len) };
        if let Some(answer) = live_answer(name) {
            if cfg!(feature = "diagnostics") || listening() {
                static SEEN: Mutex<Vec<(Vec<u8>, &'static [u8])>> = Mutex::new(Vec::new());
                static SAID: AtomicUsize = AtomicUsize::new(0);
                let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
                let known = seen.iter().position(|(n, _)| n.as_slice() == name);
                let changed = known.is_none_or(|i| !std::ptr::eq(seen[i].1, answer));
                match known {
                    Some(i) => seen[i].1 = answer,
                    None if seen.len() < 4000 => seen.push((name.to_vec(), answer)),
                    None => {}
                }
                drop(seen);
                if changed && (listening() || SAID.fetch_add(1, Ordering::Relaxed) < 40) {
                    tracing::info!(asked = %String::from_utf8_lossy(name), shown = %String::from_utf8_lossy(&answer[..answer.len() - 1]), pad = crate::keyboard_events::pad_first(), "prompts: live icon");
                }
            }
            (text, len) = (answer.as_ptr(), answer.len() - 1);
        } else if let Some((at, number)) = icon_number(name)
            && u32::try_from(number).is_ok_and(super::is_live)
        {
            crate::keyboard_events::note_prompt_picture(number as u32);
            let live = name_for(&name[..at], number + super::LIVE_BASE as i32);
            (text, len) = (live.as_ptr(), live.len() - 1);
        } else if let Some((at, number)) = icon_number(name) {
            // (Without a live icon for it, as with `dev.rico.live_prompts` off, the turned right stick
            // is asked here: review of #1905.)
            if let Ok(n) = u32::try_from(number) {
                crate::keyboard_events::note_prompt_picture(n);
            }
            let shown = shown_as(number);
            if listening() {
                static SEEN: Mutex<Vec<(i32, i32, bool)>> = Mutex::new(Vec::new());
                let minigame = crate::keyboard_events::minigame_now();
                let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
                if !seen.contains(&(number, shown, minigame)) && seen.len() < 2000 {
                    seen.push((number, shown, minigame));
                    let hotwire = crate::keyboard_events::hotwire_flags()
                        .map(|f| format!("{f:x}"))
                        .join(",");
                    tracing::info!(name = %String::from_utf8_lossy(name), number, shown, minigame, hotwire, "prompts: icon class");
                }
            }
            if shown != number {
                let replaced = name_for(&name[..at], shown);
                (text, len) = (replaced.as_ptr(), replaced.len() - 1);
            }
        }
    }
    // SAFETY: the trampoline runs the displaced head and goes on in the title's lookup, with the
    // name or ours in its place.
    unsafe {
        std::mem::transmute::<usize, Lookup>(ORIGINAL.load(Ordering::Relaxed))(
            domain, vm, result, text, len,
        )
    }
}

/// # Safety
/// Before any title thread runs; `base` is the mapped image.
pub(super) unsafe fn install(base: usize) -> bool {
    // SAFETY: per the caller.
    let placed =
        unsafe { crate::hooks::trampoline(base + LOOKUP, &LOOKUP_HEAD, lookup as Lookup as usize) };
    if let Some(original) = placed {
        ORIGINAL.store(original, Ordering::Relaxed);
    }
    placed.is_some()
}
