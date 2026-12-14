use std::sync::OnceLock;
use pengvin_probe::Mutex;

use crate::resolution::{Site, matches};
use crate::script_heap::read;
use crate::seh::{Context, R8, R9, RAX, RCX, RSP};

const COUNT: Site = Site {
    at: 0x3263947,
    what: "the read of a model list's count",
    bytes: &[0x0f, 0xb7, 0x40, 0x08],
};
const ENTRY: Site = Site {
    at: 0x3263a52,
    what: "the read of a list entry's byte +0x34",
    bytes: &[0x0f, 0xb6, 0x41, 0x34],
};
const LOADED: Site = Site {
    at: 0x326381e,
    what: "the load of a model's list pointer",
    bytes: &[0x48, 0x8b, 0x44, 0xc1, 0x50],
};

struct Title {
    base: usize,
    tell: fn(usize) -> String,
    memory: fn(usize, usize, usize) -> Vec<String>,
    off_limits: fn() -> Option<String>,
}

static TITLE: OnceLock<Title> = OnceLock::new();

/// # Safety
/// The image of `size` bytes at `base` stays mapped.
pub unsafe fn explain_faults(
    base: usize,
    size: usize,
    tell: fn(usize) -> String,
    memory: fn(usize, usize, usize) -> Vec<String>,
    off_limits: fn() -> Option<String>,
) {
    for site in [&COUNT, &ENTRY, &LOADED] {
        // SAFETY: the caller's promise.
        let found = unsafe { matches(base, size, site) };
        if found != crate::frame_rate::Patched::Done {
            tracing::warn!(
                site = format_args!("{:#x}", site.at),
                what = site.what,
                ?found,
                "model lists: faults there are not explained, the title's bytes are not the ones expected (another build?)"
            );
            return;
        }
    }
    let _ = TITLE.set(Title {
        base,
        tell,
        memory,
        off_limits,
    });
}

fn qword(at: usize) -> String {
    read::<u64>(at).map_or("unreadable".into(), |v| format!("{v:#x}"))
}

fn header(at: usize) -> String {
    match (read::<u64>(at), at.checked_add(8).and_then(read::<u16>)) {
        (Some(entries), Some(count)) => format!("{at:#x} (entries at {entries:#x}, count {count})"),
        _ => format!("{at:#x} (unreadable)"),
    }
}

fn qwords(at: usize, n: usize) -> Vec<String> {
    (0..n)
        .step_by(4)
        .map(|i| {
            let words: Vec<String> = (i..(i + 4).min(n))
                .map(|k| {
                    at.checked_add(8 * k)
                        .and_then(read::<u64>)
                        .map_or("unreadable".into(), |v| format!("{v:#018x}"))
                })
                .collect();
            format!("    +{:#04x}: {}", 8 * i, words.join(" "))
        })
        .collect()
}

static LAST: Mutex<Option<(usize, Vec<String>)>> = Mutex::new(None);

pub(crate) fn explain(at: usize, address: usize, context: &Context) -> Vec<String> {
    let Some(title) = TITLE.get() else {
        return Vec::new();
    };
    if at != title.base + COUNT.at && at != title.base + ENTRY.at {
        return Vec::new();
    }
    if let Ok(last) = LAST.try_lock()
        && let Some((seen, lines)) = last.as_ref()
        && *seen == address
    {
        return lines.clone();
    }
    let rsp = context.gpr[RSP] as usize;
    let slot = |offset: usize| rsp.checked_add(offset).and_then(read::<u64>).unwrap_or(0) as usize;
    let (object, model, list, second) = (slot(0xa0), slot(0xb0), slot(0x290), slot(0x138));
    let index = rsp.checked_add(0xdc).and_then(read::<i32>);
    let index_text = match index {
        Some(i @ 0..=3) => i.to_string(),
        Some(i) => format!(
            "{i}, outside 0..3 (the null check at +0x3262c0b zero-extends it, the load at +0x326381e sign-extends it: the word below is the one that load read)"
        ),
        None => "unreadable".into(),
    };
    let off_limits = (title.off_limits)();
    let mut lines = Vec::new();
    let word = if at == title.base + COUNT.at {
        lines.push(format!(
            "  model lists (#41): the count of list {:#x} (rax) read; object [rsp+0xa0] {object:#x}, model [rsp+0xb0] {model:#x}, index [rsp+0xdc] {index_text}, list [rsp+0x290] {list:#x}, second list [rsp+0x138] {second:#x}",
            context.gpr[RAX]
        ));
        index.map(|i| model.wrapping_add_signed(0x50 + 8 * i as isize))
    } else {
        let (list, second) = if off_limits.is_some() {
            (format!("{list:#x}"), format!("{second:#x}"))
        } else {
            (header(list), header(second))
        };
        lines.push(format!(
            "  model lists (#41): byte +0x34 of entry {:#x} read, held at {:#x} (rax); entry {} (r9), {} in the first list (r8); list [rsp+0x290] {list}, second list [rsp+0x138] {second}; object [rsp+0xa0] {object:#x}, [rsp+0xb0] {model:#x} (the model for the first entry only), index [rsp+0xdc] {index_text}",
            context.gpr[RCX], context.gpr[RAX], context.gpr[R9], context.gpr[R8],
        ));
        Some(context.gpr[RAX] as usize)
    };
    match &off_limits {
        Some(why) => lines.push(format!(
            "  title memory, which may be on the card, is not read: {why}; what follows is our records of it (#42)"
        )),
        None => lines.push(
            "  title memory is read: our device was not seen lost and the run not stopped"
                .into(),
        ),
    }
    if off_limits.is_none() {
        lines.push(format!("  model {model:#x}, its first 0x80 bytes:"));
        lines.extend(qwords(model, 16));
        let lists: Vec<String> = (0..4)
            .map(
                |i| match model.checked_add(0x50 + 8 * i).and_then(read::<u64>) {
                    Some(0) => format!("+{:#x} null", 0x50 + 8 * i),
                    Some(p) => format!("+{:#x} {}", 0x50 + 8 * i, header(p as usize)),
                    None => format!("+{:#x} unreadable", 0x50 + 8 * i),
                },
            )
            .collect();
        lines.push(format!("  model {model:#x} lists: {}", lists.join(", ")));
    }
    match word {
        Some(word) => {
            let now = if off_limits.is_some() {
                "not read".to_owned()
            } else {
                qword(word)
            };
            lines.push(format!("  the word read from: {word:#x}, now {now}"));
            let window = match (&off_limits, at == title.base + COUNT.at) {
                (Some(_), _) => (word, 0),
                (None, true) => (model, 0x80),
                (None, false) => (word & !0x3f, 0x40),
            };
            for line in (title.memory)(word, window.0, window.1) {
                lines.push(format!("  {line}"));
            }
            lines.push(format!(
                "  the word read: unified memory: {}",
                (title.tell)(word)
            ));
        }
        None => lines.push("  the word read from is not known: the index was not read".into()),
    }
    lines.push(format!("  model: unified memory: {}", (title.tell)(model)));
    if address != 0 && address >> 37 == 0 {
        lines.push(format!(
            "  address read {address:#x}: unified memory: {}",
            (title.tell)(address)
        ));
    }
    if let Ok(mut last) = LAST.try_lock() {
        *last = Some((address, lines.clone()));
    }
    lines
}
