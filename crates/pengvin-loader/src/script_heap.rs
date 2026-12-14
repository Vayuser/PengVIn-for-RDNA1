//! The script interpreter's array element read at +0x3de2f61 faulted once (#41); the heap is two regions made at +0x1d6e620 (bases +0xabce178, +0xabce1c0), released whole at +0x3e1a850, which zeroes the bases.
//! After a device loss or stall the report reads no title memory (it may be on the card, #42): only the heap's globals and our records.

use std::sync::OnceLock;

use crate::resolution::{Site, matches};
use crate::seh::{Context, RAX, RCX, RDX};

/// `imul edx, [rax+0x10]; mov eax, [rax+rdx+0x28]`: the element read is the
/// second instruction.
const READ: Site = Site {
    at: 0x3de2f5d,
    what: "the script interpreter's array element read",
    bytes: &[0x0f, 0xaf, 0x50, 0x10, 0x8b, 0x44, 0x10, 0x28],
};
const FAULTS_AT: usize = READ.at + 4;

const FIRST: usize = 0xabce178;
const FIRST_PAGES: usize = 0xabce180;
const SECOND_SIZE: usize = 0xabce1b0;
const SECOND: usize = 0xabce1c0;

struct Title {
    base: usize,
    tell: fn(usize) -> String,
    off_limits: fn() -> Option<String>,
}

static TITLE: OnceLock<Title> = OnceLock::new();

/// # Safety
/// The image of `size` bytes at `base` stays mapped.
pub unsafe fn explain_faults(
    base: usize,
    size: usize,
    tell: fn(usize) -> String,
    off_limits: fn() -> Option<String>,
) {
    // SAFETY: the caller's promise.
    let found = unsafe { matches(base, size, &READ) };
    if found != crate::frame_rate::Patched::Done {
        tracing::warn!(
            site = format_args!("{:#x}", READ.at),
            ?found,
            "script heap: faults at the interpreter's array read are not explained, the title's bytes there are not the ones expected (another build?)"
        );
        return;
    }
    let _ = TITLE.set(Title {
        base,
        tell,
        off_limits,
    });
}

pub(crate) fn explain(at: usize, address: usize, context: &Context) -> Vec<String> {
    let Some(title) = TITLE.get() else {
        return Vec::new();
    };
    if at != title.base.wrapping_add(FAULTS_AT) {
        return Vec::new();
    }
    let global = |rva: usize| {
        title
            .base
            .checked_add(rva)
            .and_then(read::<u64>)
            .unwrap_or(0) as usize
    };
    let (first, pages) = (global(FIRST), global(FIRST_PAGES));
    let first_end = if first == 0 {
        0
    } else {
        first
            .saturating_add(pages.saturating_mul(1 << 16))
            .saturating_add(2 << 20)
    };
    let (second, second_size) = (global(SECOND), global(SECOND_SIZE));
    let second_end = second.saturating_add(second_size);
    let array = context.gpr[RAX] as usize;
    let place = |a: usize| {
        if first != 0 && (first..first_end).contains(&a) {
            format!("first region +{:#x}", a - first)
        } else if second != 0 && (second..second_end).contains(&a) {
            format!("second region +{:#x}", a - second)
        } else {
            "in neither region".into()
        }
    };
    let off_limits = (title.off_limits)();
    let dword = |base: usize, off: usize| match off_limits {
        Some(_) => "not read".into(),
        None => base
            .checked_add(off)
            .and_then(read::<u32>)
            .map_or("unreadable".into(), |v| format!("{v:#x}")),
    };
    let qword = |base: usize, off: usize| match off_limits {
        Some(_) => "not read".into(),
        None => base
            .checked_add(off)
            .and_then(read::<u64>)
            .map_or("unreadable".into(), |v| format!("{v:#x}")),
    };
    let stack = context.gpr[RCX] as usize;
    vec![
        match &off_limits {
            Some(why) => format!(
                "  script heap: title memory, which may be on the card, is not read: {why} (#42)"
            ),
            None => "  script heap: title memory is read: our device was not seen lost and the run not stopped".into(),
        },
        format!(
            "  script heap: first region {first:#x}..{first_end:#x} ([+{FIRST:#x}] and [+{FIRST_PAGES:#x}] = {pages:#x}), second {second:#x}+{second_size:#x} ([+{SECOND:#x}], [+{SECOND_SIZE:#x}])"
        ),
        format!(
            "  script array {array:#x} ({}): count [+8] {} size [+0x10] {}, offset edx {:#x}; the program's stack {stack:#x} holds array {} index {}",
            place(array),
            dword(array, 8),
            dword(array, 0x10),
            context.gpr[RDX] as u32,
            qword(stack, 0),
            dword(stack, 8),
        ),
        format!("  script array: unified memory: {}", (title.tell)(array)),
        format!(
            "  address read {address:#x} ({}): unified memory: {}",
            place(address),
            (title.tell)(address)
        ),
    ]
}

pub(crate) fn read<T: Copy>(at: usize) -> Option<T> {
    at.checked_add(size_of::<T>())?;
    let mut raw = std::mem::MaybeUninit::<T>::uninit();
    // SAFETY: `raw` is writable for `size_of::<T>()` bytes; `fault::read` copies exact bytes
    // directly with guarded fault recovery when every byte of `at..at + size_of::<T>()` is readable.
    let dst =
        unsafe { std::slice::from_raw_parts_mut(raw.as_mut_ptr().cast::<u8>(), size_of::<T>()) };
    if !pengvin_linux::fault::read(at, dst) {
        return None;
    }
    // SAFETY: `fault::read` initialized all `size_of::<T>()` bytes.
    Some(unsafe { raw.assume_init() })
}
