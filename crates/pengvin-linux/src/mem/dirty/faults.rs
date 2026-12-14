
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use libc::{PROT_EXEC, PROT_READ, PROT_WRITE, SIGSEGV, c_int, siginfo_t, ucontext_t};

use crate::fault::{self, Order};
use crate::mem::{Access, Mapping, PAGE};

const PROT: u64 = (PROT_READ | PROT_WRITE | PROT_EXEC) as u64;
const WRITE: u64 = PROT_WRITE as u64;
const DIRTY: u64 = 1 << 3;
const RESETTING: u64 = 1 << 4;
const IN_FLIGHT_ONE: u64 = 1 << 8;
const IN_FLIGHT: u64 = 0xffff << 8;
const HELD_ONE: u64 = 1 << 24;
const HELD: u64 = 0xffff << 24;
const OPENED_ONE: u64 = 1 << 40;
const OPENED: u64 = 0xff_ffff << 40;

const LEAF: usize = 1 << 18;
const LEAVES: usize = 1 << 17;

static TOP: [AtomicPtr<AtomicU64>; LEAVES] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; LEAVES];

static ARMED: AtomicUsize = AtomicUsize::new(0);

static UNPROTECTED: AtomicU64 = AtomicU64::new(0);

static UNPROTECTED_ERRNO: AtomicI32 = AtomicI32::new(0);

fn state(at: usize) -> Option<&'static AtomicU64> {
    let leaf = TOP.get(at >> 30)?.load(Ordering::Acquire);
    if leaf.is_null() {
        return None;
    }
    // SAFETY: a leaf holds `LEAF` words, lives for the process, and the index is below `LEAF`.
    Some(unsafe { &*leaf.add((at >> 12) & (LEAF - 1)) })
}

/// The word of the page holding `at`, its leaf made if it is not yet. Only transactions make
/// leaves.
fn state_made(at: usize) -> Option<&'static AtomicU64> {
    if let Some(word) = state(at) {
        return Some(word);
    }
    let slot = TOP.get(at >> 30)?;
    let leaf = Mapping::anonymous(LEAF * size_of::<AtomicU64>(), Access::ReadWrite).ok()?;
    let published = slot.compare_exchange(
        std::ptr::null_mut(),
        leaf.addr() as *mut AtomicU64,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    if published.is_ok() {
        // Published: it lives for the process. One that lost the race is dropped, unmapped.
        let _published = std::mem::ManuallyDrop::new(leaf);
    }
    state(at)
}

fn pages(at: usize, end: usize) -> impl Iterator<Item = usize> {
    (at..end).step_by(PAGE)
}

fn update(word: &AtomicU64, change: impl Fn(u64) -> u64) -> u64 {
    let old = word
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| Some(change(s)))
        .unwrap_or_else(|s| s);
    match (old & PROT != 0, change(old) & PROT != 0) {
        (false, true) => ARMED.fetch_add(1, Ordering::SeqCst),
        (true, false) => ARMED.fetch_sub(1, Ordering::SeqCst),
        _ => 0,
    };
    old
}

fn quiet(word: &AtomicU64) {
    while word.load(Ordering::SeqCst) & IN_FLIGHT != 0 {
        std::hint::spin_loop();
    }
}

pub(super) fn install() -> Result<(), String> {
    fault::register(Order::Dirty, &[SIGSEGV], on_fault)
}

pub(super) fn mapped(at: usize, end: usize, access: Access) {
    let prot = access.bits() as u64 & PROT;
    for page in pages(at, end) {
        let Some(word) = state_made(page) else {
            continue;
        };
        update(word, |s| (s & !PROT) | prot | DIRTY);
        quiet(word);
    }
}

/// Whether any page of `[at, end)` is under this watch. No lock and no system call: one atomic
/// read while no page is watched anywhere, a walk of the range's words otherwise.
pub(super) fn any_armed(at: usize, end: usize) -> bool {
    if ARMED.load(Ordering::SeqCst) == 0 {
        return false;
    }
    let mut page = at;
    while page < end {
        let Some(word) = state(page) else {
            page = ((page >> 30) + 1) << 30;
            continue;
        };
        if word.load(Ordering::SeqCst) & PROT != 0 {
            return true;
        }
        page += PAGE;
    }
    false
}

pub(super) fn gone(at: usize, end: usize) {
    for page in pages(at, end) {
        let Some(word) = state(page) else {
            continue;
        };
        update(word, |s| s & !(PROT | DIRTY));
        quiet(word);
    }
}

fn kernel_access(word: u64) -> c_int {
    let prot = word & PROT;
    let effective = if word & DIRTY != 0 {
        prot
    } else {
        prot & !WRITE
    };
    effective as c_int
}

fn protect(at: usize, end: usize, prot: c_int) -> bool {
    // SAFETY: pages of a committed run of the table, mapped by the card driver; changing their
    // protection makes no reference invalid.
    unsafe { libc::mprotect(at as *mut c_void, end - at, prot) == 0 }
}

fn runs(
    at: usize,
    end: usize,
    mut access_of: impl FnMut(usize) -> c_int,
) -> Vec<(usize, usize, c_int)> {
    let mut runs: Vec<(usize, usize, c_int)> = Vec::new();
    for page in pages(at, end) {
        let prot = access_of(page);
        match runs.last_mut() {
            Some(last) if last.1 == page && last.2 == prot => last.1 = page + PAGE,
            _ => runs.push((page, page + PAGE, prot)),
        }
    }
    runs
}

pub(super) fn protected(at: usize, end: usize, access: Access) -> bool {
    let prot = access.bits() as u64 & PROT;
    for page in pages(at, end) {
        if let Some(word) = state_made(page) {
            update(word, |s| (s & !PROT) | prot);
            quiet(word);
        }
    }
    let access_of = |page: usize| match state(page) {
        Some(word) => kernel_access(word.load(Ordering::SeqCst)),
        None => prot as c_int,
    };
    runs(at, end, access_of)
        .into_iter()
        .all(|(start, stop, prot)| protect(start, stop, prot))
}

pub(super) fn listed(
    at: usize,
    end: usize,
    reset: bool,
    max: usize,
    into: &mut Vec<usize>,
    blind: &mut usize,
) {
    let mut seen: Vec<(usize, u64)> = Vec::new();
    for page in pages(at, end) {
        if into.len() >= max {
            break;
        }
        let Some(word) = state(page) else {
            into.push(page);
            *blind += 1;
            continue;
        };
        let before = word.load(Ordering::SeqCst);
        if before & DIRTY == 0 {
            continue;
        }
        into.push(page);
        if !reset {
            continue;
        }
        let marked = word.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
            (s & HELD == 0).then_some(s | RESETTING)
        });
        if let Ok(before) = marked {
            seen.push((page, before));
        }
    }
    if seen.is_empty() {
        return;
    }
    let read_only = |before: u64| ((before & PROT) & !WRITE) as c_int;
    let mut protected_runs: Vec<(usize, usize)> = Vec::new();
    let mut k = 0;
    while k < seen.len() {
        let (start, before) = seen[k];
        let mut stop = start + PAGE;
        let mut j = k + 1;
        while j < seen.len() && seen[j].0 == stop && read_only(seen[j].1) == read_only(before) {
            stop += PAGE;
            j += 1;
        }
        if protect(start, stop, read_only(before)) {
            protected_runs.push((start, stop));
        } else {
            let errno = std::io::Error::last_os_error().raw_os_error();
            UNPROTECTED_ERRNO.store(errno.unwrap_or(libc::EIO), Ordering::Relaxed);
            UNPROTECTED.fetch_add(1, Ordering::Relaxed);
        }
        k = j;
    }
    for (page, before) in seen {
        let Some(word) = state(page) else {
            continue;
        };
        if !protected_runs.iter().any(|&(a, b)| (a..b).contains(&page)) {
            word.fetch_and(!RESETTING, Ordering::SeqCst);
            continue;
        }
        cleared(page, word, before);
    }
}

fn cleared(page: usize, word: &AtomicU64, before: u64) {
    loop {
        let s = word.load(Ordering::SeqCst);
        let reopened = s & IN_FLIGHT != 0 || s & OPENED != before & OPENED;
        let next = if reopened {
            protect(page, page + PAGE, (s & PROT) as c_int);
            s & !RESETTING
        } else {
            s & !(DIRTY | RESETTING)
        };
        if word
            .compare_exchange(s, next, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return;
        }
    }
}

pub fn unprotected() -> u64 {
    UNPROTECTED.load(Ordering::Relaxed)
}

pub fn unprotected_why() -> Option<std::io::Error> {
    match UNPROTECTED_ERRNO.load(Ordering::Relaxed) {
        0 => None,
        errno => Some(std::io::Error::from_raw_os_error(errno)),
    }
}

fn count_in(page: usize) -> Option<(&'static AtomicU64, c_int)> {
    let word = state(page)?;
    let before = word
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
            (s & WRITE != 0).then_some((s | DIRTY) + IN_FLIGHT_ONE)
        })
        .ok()?;
    Some((word, (before & PROT) as c_int))
}

fn count_out(word: &AtomicU64) {
    let _ = word.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
        let opened = (s & OPENED).wrapping_add(OPENED_ONE) & OPENED;
        Some(((s - IN_FLIGHT_ONE) & !OPENED) | opened)
    });
}

pub(super) fn open(at: usize, end: usize) -> (Vec<usize>, usize, bool) {
    let mut held = Vec::new();
    if ARMED.load(Ordering::SeqCst) == 0 {
        return (held, 0, false);
    }
    let mut give: Vec<(usize, usize, c_int)> = Vec::new();
    let mut page = at;
    while page < end {
        let Some(word) = state(page) else {
            page = ((page >> 30) + 1) << 30;
            continue;
        };
        loop {
            let s = word.load(Ordering::SeqCst);
            if s & WRITE == 0 {
                break;
            }
            if s & RESETTING != 0 {
                std::hint::spin_loop();
                continue;
            }
            let next = (s | DIRTY) + HELD_ONE + IN_FLIGHT_ONE;
            if word
                .compare_exchange(s, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                continue;
            }
            held.push(page);
            if s & DIRTY == 0 {
                let prot = (s & PROT) as c_int;
                match give.last_mut() {
                    Some(run) if run.1 == page && run.2 == prot => run.1 = page + PAGE,
                    _ => give.push((page, page + PAGE, prot)),
                }
            }
            break;
        }
        page += PAGE;
    }
    let (mut given, mut refused) = (0, false);
    for (start, stop, prot) in give {
        if protect(start, stop, prot) {
            given += (stop - start) / PAGE;
        } else {
            refused = true;
        }
    }
    for &page in &held {
        if let Some(word) = state(page) {
            word.fetch_sub(IN_FLIGHT_ONE, Ordering::SeqCst);
        }
    }
    (held, given, refused)
}

pub(super) fn close(held: &[usize]) {
    for &page in held {
        if let Some(word) = state(page) {
            word.fetch_sub(HELD_ONE, Ordering::SeqCst);
        }
    }
}

/// [`Order::Dirty`]: a write fault (`SEGV_ACCERR`, the error code's write bit) on a page this watch
/// protects for writing. Async-signal-safe: atomics, `mprotect`, and `write` on failure.
unsafe fn on_fault(sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    const WRITE_FAULT: i64 = 2;
    // `SEGV_ACCERR` (`asm-generic/siginfo.h`): a mapped page whose protection forbids the access.
    const SEGV_ACCERR: c_int = 2;
    if sig != SIGSEGV || info.si_code != SEGV_ACCERR {
        return false;
    }
    if uc.uc_mcontext.gregs[libc::REG_ERR as usize] & WRITE_FAULT == 0 {
        return false;
    }
    // SAFETY: the kernel's `siginfo_t` for a SIGSEGV carries the address.
    let page = unsafe { info.si_addr() } as usize & !(PAGE - 1);
    let Some((word, prot)) = count_in(page) else {
        return false;
    };
    let given = protect(page, page + PAGE, prot);
    count_out(word);
    if !given {
        let line =
            b"mem::dirty: write access could not be given back to a watched page; default action\n";
        // SAFETY: a plain write of our own bytes.
        unsafe { libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len()) };
    }
    given
}
