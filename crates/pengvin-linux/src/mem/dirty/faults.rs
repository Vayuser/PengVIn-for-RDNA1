use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use libc::{PROT_EXEC, PROT_READ, PROT_WRITE, SIGBUS, SIGSEGV, c_int, siginfo_t, ucontext_t};

use crate::fault::{self, Order};
use crate::mem::{Access, Mapping, PAGE};

const PROT: u64 = (PROT_READ | PROT_WRITE | PROT_EXEC) as u64;
const WRITE: u64 = PROT_WRITE as u64;
const DIRTY: u64 = 1 << 3;
const RESETTING: u64 = 1 << 4;
const SIGNALLED: u64 = 1 << 5;
const MEMBERSHIP: u64 = PROT | SIGNALLED;
const GIVE_FAILED: u64 = 1 << 6;
const REPLACING: u64 = 1 << 7;
const IN_FLIGHT_ONE: u64 = 1 << 8;
const IN_FLIGHT: u64 = 0xffff << 8;
const HELD_ONE: u64 = 1 << 24;
const HELD: u64 = 0xffff << 24;
const OPENED_ONE: u64 = 1 << 40;
const OPENED: u64 = 0xff_ffff << 40;

const LEAF: usize = 1 << 18;
const LEAVES: usize = 1 << 17;
const GROUP: usize = 64 * PAGE;
const GROUPS_PER_MARK: usize = 32;
const MARKS: usize = LEAF / 64 / GROUPS_PER_MARK;
const MARKED: usize = GROUPS_PER_MARK * GROUP;

static TOP: [AtomicPtr<AtomicU64>; LEAVES] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; LEAVES];

const EVERY: u64 = 1 << 63;
const ARMED: u64 = EVERY - 1;
const SLOTS_PER_WORD: usize = u64::BITS as usize;
const SLOT_WORDS: usize = 4;
pub(super) const OPEN_SLOTS: usize = SLOT_WORDS * SLOTS_PER_WORD;

#[repr(align(64))]
struct Activity(AtomicU64);

static ACTIVITY: Activity = Activity(AtomicU64::new(0));
static FREE_SLOTS: [AtomicU64; SLOT_WORDS] = [const { AtomicU64::new(u64::MAX) }; SLOT_WORDS];
static OPEN_SLOTS_STATE: [OpenSlot; OPEN_SLOTS] = [const { OpenSlot::new() }; OPEN_SLOTS];
static LIVE_OVERFLOW: AtomicUsize = AtomicUsize::new(0);

struct OpenSlot {
    sequence: AtomicU64,
    at: AtomicUsize,
    end: AtomicUsize,
}

impl OpenSlot {
    const fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            at: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
        }
    }

    fn publish(&self, at: usize, end: usize) {
        self.at.store(at, Ordering::SeqCst);
        self.end.store(end, Ordering::SeqCst);
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }

    fn range(&self) -> Option<(usize, usize)> {
        let sequence = self.sequence.load(Ordering::SeqCst);
        if sequence & 1 == 0 {
            return None;
        }
        let at = self.at.load(Ordering::SeqCst);
        let end = self.end.load(Ordering::SeqCst);
        // An odd sequence publishes a range and any change invalidates this pair of reads.
        (self.sequence.load(Ordering::SeqCst) == sequence).then_some((at, end))
    }
}

struct OpenRanges {
    slots: [(usize, usize); OPEN_SLOTS],
    len: usize,
    overflow: bool,
}

impl OpenRanges {
    fn snapshot(at: usize, end: usize) -> Self {
        let mut snapshot = Self {
            slots: [(0, 0); OPEN_SLOTS],
            len: 0,
            overflow: false,
        };
        for (group, free) in FREE_SLOTS.iter().enumerate() {
            let mut used = !free.load(Ordering::SeqCst);
            while used != 0 {
                let slot = group * SLOTS_PER_WORD + used.trailing_zeros() as usize;
                used &= used - 1;
                if let Some((start, stop)) = OPEN_SLOTS_STATE[slot].range()
                    && at < stop
                    && start < end
                {
                    snapshot.slots[snapshot.len] = (start, stop);
                    snapshot.len += 1;
                }
            }
        }
        snapshot.overflow = LIVE_OVERFLOW.load(Ordering::SeqCst) != 0;
        snapshot
    }

    fn contains(&self, page: usize) -> bool {
        self.overflow
            || self.slots[..self.len]
                .iter()
                .any(|&(at, end)| at <= page && page < end)
    }
}

#[derive(Debug)]
pub(super) enum OpenRange {
    Slot(usize),
    Overflow,
}

impl OpenRange {
    pub(super) fn new(at: usize, end: usize) -> (Self, bool) {
        for (group, free) in FREE_SLOTS.iter().enumerate() {
            if let Ok(bits) = free.try_update(Ordering::SeqCst, Ordering::SeqCst, |bits| {
                (bits != 0).then(|| bits & (bits - 1))
            }) {
                let slot = group * SLOTS_PER_WORD + bits.trailing_zeros() as usize;
                OPEN_SLOTS_STATE[slot].publish(at, end);
                return (
                    Self::Slot(slot),
                    ACTIVITY.0.load(Ordering::SeqCst) & ARMED != 0,
                );
            }
        }
        LIVE_OVERFLOW.fetch_add(1, Ordering::SeqCst);
        (
            Self::Overflow,
            ACTIVITY.0.load(Ordering::SeqCst) & ARMED != 0,
        )
    }
}

impl Drop for OpenRange {
    fn drop(&mut self) {
        match *self {
            Self::Slot(slot) => {
                OPEN_SLOTS_STATE[slot]
                    .sequence
                    .fetch_add(1, Ordering::SeqCst);
                FREE_SLOTS[slot / SLOTS_PER_WORD]
                    .fetch_or(1 << (slot % SLOTS_PER_WORD), Ordering::SeqCst);
            }
            Self::Overflow => {
                LIVE_OVERFLOW.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

pub(super) fn activate_every() {
    ACTIVITY.0.fetch_or(EVERY, Ordering::SeqCst);
}

#[cfg(test)]
pub(super) fn every_activated() -> bool {
    ACTIVITY.0.load(Ordering::SeqCst) & EVERY != 0
}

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
    let leaf =
        Mapping::anonymous((LEAF + MARKS) * size_of::<AtomicU64>(), Access::ReadWrite).ok()?;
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

/// Each mark word holds 32 written bits below 32 cleanup-in-progress bits.
fn marks(at: usize) -> Option<(&'static AtomicU64, u64)> {
    let leaf = TOP.get(at >> 30)?.load(Ordering::Acquire);
    if leaf.is_null() {
        return None;
    }
    let group = (at / GROUP) & (LEAF / 64 - 1);
    // SAFETY: the leaf holds `LEAF + MARKS` words for as long as the process runs, and the mark
    // word is the one holding `group`.
    Some((
        unsafe { &*leaf.add(LEAF + group / GROUPS_PER_MARK) },
        1 << (group % GROUPS_PER_MARK),
    ))
}

fn mark(at: usize) {
    if let Some((word, bit)) = marks(at)
        && word.load(Ordering::SeqCst) & bit == 0
    {
        word.fetch_or(bit, Ordering::SeqCst);
    }
}

/// Whether any page of `[at, end)` is marked written. No lock and no system call: false only
/// where a leaf's marks say no page of the range was written; no leaf answers true.
pub(super) fn any_marked(at: usize, end: usize) -> bool {
    let mut page = at;
    while page < end {
        let Some((word, bit)) = marks(page) else {
            return true;
        };
        let marked = word.load(Ordering::SeqCst);
        if marked == 0 {
            page = (page / MARKED + 1) * MARKED;
            continue;
        }
        if marked & (bit | (bit << GROUPS_PER_MARK)) != 0 {
            return true;
        }
        page = (page / GROUP + 1) * GROUP;
    }
    false
}

#[cfg(test)]
static TAKEN: AtomicU64 = AtomicU64::new(0);

/// Faults the router took for this watch since the process began.
#[cfg(test)]
pub(super) fn taken() -> u64 {
    TAKEN.load(Ordering::Relaxed)
}

const RETRY_NANOS: u64 = 100_000_000;

#[derive(Clone, Copy)]
struct Retry {
    address: usize,
    instruction: i64,
    generation: u64,
    recorded: Option<u64>,
}

impl Retry {
    fn generation_at(self, now: Option<u64>) -> Option<u64> {
        let elapsed = now
            .zip(self.recorded)
            .and_then(|(now, recorded)| now.checked_sub(recorded));
        elapsed
            .is_none_or(|ns| ns < RETRY_NANOS)
            .then_some(self.generation)
    }
}

fn monotonic_nanos() -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the initialized timespec is writable, and clock_gettime is async-signal-safe.
    (unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0)
        .then(|| (time.tv_sec as u64) * 1_000_000_000 + time.tv_nsec as u64)
}

thread_local! {
    static SIGNALLED_RETRY: Cell<Option<Retry>> = const { Cell::new(None) };
}

fn next_generation(s: u64) -> u64 {
    (s & !OPENED) | (s.wrapping_add(OPENED_ONE) & OPENED)
}

fn pages(at: usize, end: usize) -> impl Iterator<Item = usize> {
    (at..end).step_by(PAGE)
}

fn update(word: &AtomicU64, change: impl Fn(u64) -> u64) -> u64 {
    let old = word
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| Some(change(s)))
        .unwrap_or_else(|s| s);
    match (old & MEMBERSHIP != 0, change(old) & MEMBERSHIP != 0) {
        (false, true) => ACTIVITY.0.fetch_add(1, Ordering::SeqCst),
        (true, false) => ACTIVITY.0.fetch_sub(1, Ordering::SeqCst),
        _ => 0,
    };
    old
}

#[cfg(test)]
thread_local! {
    static PAUSED_MPROTECT_FAULT: Cell<Option<(usize, &'static AtomicU64, u64)>> = const { Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn pause_mprotect_fault_before_give(page: usize) {
    let (word, before) = count_in(page, false, None).expect("old mapping admits the fault");
    PAUSED_MPROTECT_FAULT.set(Some((page, word, before)));
}

fn quiet(word: &AtomicU64) {
    #[cfg(test)]
    PAUSED_MPROTECT_FAULT.with(|pending| {
        if let Some((page, claimed, before)) = pending.get()
            && std::ptr::eq(word, claimed)
        {
            pending.set(None);
            let given = give(page, page + PAGE, before);
            count_out(claimed, false);
            assert!(given);
        }
    });
    while word.load(Ordering::SeqCst) & IN_FLIGHT != 0 {
        std::hint::spin_loop();
    }
}

pub(super) fn install() -> Result<(), String> {
    fault::register(Order::Dirty, &[SIGSEGV, SIGBUS], on_fault)
}

/// Pages `[at, end)` just mapped with `access` (the driver mapped them, or the watch began over
/// them): written until the next reset, as the model's `a_remap_reads_as_written` asks. In a
/// transaction.
pub(super) fn mapped(at: usize, end: usize, access: Access) {
    mapped_with(at, end, access, 0);
}

/// Fault-watched pages a watch begins over, maybe again: a reset page regains access before it reads as written.
pub(super) fn watch_begun(at: usize, end: usize, access: Access) {
    let given = protect(at, end, (access.bits() as u64 & PROT) as c_int);
    mapped_with(at, end, access, if given { 0 } else { GIVE_FAILED });
}

pub(super) fn registered(at: usize, end: usize, access: Access) {
    let kind = if super::kernel::signalled_write(at, end, false) {
        SIGNALLED
    } else {
        record_protection_error();
        SIGNALLED | GIVE_FAILED
    };
    mapped_with(at, end, access, kind);
}

fn mapped_with(at: usize, end: usize, access: Access, kind: u64) {
    let prot = access.bits() as u64 & PROT;
    for page in pages(at, end) {
        let Some(word) = state_made(page) else {
            continue;
        };
        update(word, |s| {
            let mapped = (s & !(MEMBERSHIP | GIVE_FAILED)) | prot | kind | DIRTY;
            if kind & SIGNALLED != 0 {
                next_generation(mapped)
            } else {
                mapped
            }
        });
        mark(page);
        quiet(word);
    }
}

/// The protection of `[at, end)` changed: signalled pages take the access the table gives them.
pub(super) fn reaccessed(at: usize, end: usize, access: Access) {
    let prot = access.bits() as u64 & PROT;
    let mut page = at;
    while page < end {
        let Some(word) = state(page) else {
            page = ((page >> 30) + 1) << 30;
            continue;
        };
        if word.load(Ordering::SeqCst) & SIGNALLED != 0 {
            update(word, |s| (s & !PROT) | prot);
            quiet(word);
        }
        page += PAGE;
    }
}

/// Whether any page of `[at, end)` is under this watch. No lock and no system call: one atomic
/// read while no page is watched anywhere, a walk of the range's words otherwise.
pub(super) fn any_armed(at: usize, end: usize) -> bool {
    if ACTIVITY.0.load(Ordering::SeqCst) & ARMED == 0 {
        return false;
    }
    let mut page = at;
    while page < end {
        let Some(word) = state(page) else {
            page = ((page >> 30) + 1) << 30;
            continue;
        };
        if word.load(Ordering::SeqCst) & MEMBERSHIP != 0 {
            return true;
        }
        page += PAGE;
    }
    false
}

/// The words of `[at, end)` that hold any state, skipping each GiB that has no leaf.
fn live_words(at: usize, end: usize) -> impl Iterator<Item = &'static AtomicU64> {
    let mut page = at;
    std::iter::from_fn(move || {
        while page < end {
            let Some(word) = state(page) else {
                page = ((page >> 30) + 1) << 30;
                continue;
            };
            page += PAGE;
            if word.load(Ordering::SeqCst) != 0 {
                return Some(word);
            }
        }
        None
    })
}

/// Replaces the mappings of `[at, end)`: `replace` returns the end of the prefix it replaced.
pub(super) fn replace(
    at: usize,
    end: usize,
    mprotect: bool,
    replace: impl FnOnce() -> usize,
) -> usize {
    if mprotect {
        // Drain in address order since open() can hold earlier pages while acquiring later ones.
        for word in live_words(at, end) {
            if word.load(Ordering::SeqCst) & (WRITE | SIGNALLED) == WRITE {
                word.fetch_or(REPLACING, Ordering::SeqCst);
                quiet(word);
            }
        }
    }
    let done = replace();
    // The pages left in place let go first: an open() holding a replaced page may wait on one.
    if mprotect {
        for word in live_words(done, end) {
            if word.load(Ordering::SeqCst) & REPLACING != 0 {
                word.fetch_and(!REPLACING, Ordering::SeqCst);
            }
        }
    }
    gone(at, done);
    done
}

pub(super) fn gone(at: usize, end: usize) {
    // All pages leave before any drain, so an open() waiting on a later REPLACING page lets go.
    for word in live_words(at, end) {
        update(word, |s| s & !(MEMBERSHIP | DIRTY | GIVE_FAILED | REPLACING));
    }
    for word in live_words(at, end) {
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

fn give(at: usize, end: usize, word: u64) -> bool {
    if word & SIGNALLED != 0 {
        return super::kernel::signalled_write(at, end, false);
    }
    protect(at, end, (word & PROT) as c_int)
}

fn take(at: usize, end: usize, word: u64) -> bool {
    if word & SIGNALLED != 0 {
        return super::kernel::signalled_write(at, end, true);
    }
    protect(at, end, ((word & PROT) & !WRITE) as c_int)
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
    every: bool,
    max: usize,
    into: &mut Vec<usize>,
    blind: &mut usize,
) {
    // New opens outside the snapshot still synchronize with RESETTING via their page holds.
    let open = (reset && every).then(|| OpenRanges::snapshot(at, end));
    let mut seen: Vec<(usize, u64)> = Vec::new();
    let mut groups: Vec<usize> = Vec::new();
    let mut from = at;
    'walk: while from < end {
        let Some((marked, bit)) = marks(from) else {
            let stop = (((from >> 30) + 1) << 30).min(end);
            for page in pages(from, stop) {
                if into.len() >= max {
                    break 'walk;
                }
                into.push(page);
                *blind += 1;
            }
            from = stop;
            continue;
        };
        let now = marked.load(Ordering::SeqCst);
        if now == 0 {
            from = (from / MARKED + 1) * MARKED;
            continue;
        }
        let stop = ((from / GROUP + 1) * GROUP).min(end);
        if now & bit == 0 {
            from = stop;
            continue;
        }
        groups.push(from / GROUP * GROUP);
        for page in pages(from, stop) {
            if into.len() >= max {
                break 'walk;
            }
            let Some(word) = state(page) else {
                continue;
            };
            let before = word.load(Ordering::SeqCst);
            if before & DIRTY == 0 {
                continue;
            }
            into.push(page);
            if !reset || open.as_ref().is_some_and(|ranges| ranges.contains(page)) {
                continue;
            }
            let marked = word.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                (s & HELD == 0).then_some(s | RESETTING)
            });
            if let Ok(before) = marked {
                // A signalled fault already in flight must finish before this reset can rearm WP.
                if before & SIGNALLED != 0 {
                    quiet(word);
                }
                seen.push((page, before));
            }
        }
        from = stop;
    }
    taken_away(&seen, open.as_ref(), take);
    for group in groups {
        let Some((marked, bit)) = marks(group) else {
            continue;
        };
        clean_mark(marked, bit, || {
            pages(group, group + GROUP)
                .any(|page| state(page).is_some_and(|w| w.load(Ordering::SeqCst) & DIRTY != 0))
        });
    }
}

fn clean_mark(marked: &AtomicU64, bit: u64, mut dirty: impl FnMut() -> bool) {
    if dirty() {
        return;
    }
    let cleaning = bit << GROUPS_PER_MARK;
    marked
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
            Some((s & !bit) | cleaning)
        })
        .ok();
    let restore = if dirty() { bit } else { 0 };
    marked
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
            Some((s & !cleaning) | restore)
        })
        .ok();
}

// Bound work under TABLE when only the ends of a large row were written.
const MAX_BRIDGE_GAP: usize = 64;

fn bridge(at: usize, end: usize, before: u64, open: &OpenRanges) -> bool {
    let membership = before & MEMBERSHIP;
    if membership & SIGNALLED == 0 {
        return false;
    }
    for page in pages(at, end) {
        // A fault or open that wins the race makes the page dirty. Otherwise it waits
        // for RESETTING to clear before it can give write access.
        if !open.contains(page)
            && let Some(word) = state(page)
            && word
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                    (s & !OPENED == membership).then_some(s | RESETTING)
                })
                .is_ok()
        {
            continue;
        }
        for claimed in pages(at, page) {
            state(claimed).unwrap().fetch_and(!RESETTING, Ordering::SeqCst);
        }
        return false;
    }
    true
}

fn taken_away(
    seen: &[(usize, u64)],
    open: Option<&OpenRanges>,
    mut protect_run: impl FnMut(usize, usize, u64) -> bool,
) {
    let kind = |before: u64| before & (SIGNALLED | (PROT & !WRITE));
    let mut k = 0;
    while k < seen.len() {
        let (start, before) = seen[k];
        let mut stop = start + PAGE;
        let mut j = k + 1;
        while j < seen.len() && kind(seen[j].1) == kind(before) {
            let (page, next) = seen[j];
            if page != stop
                && (page - stop > MAX_BRIDGE_GAP * PAGE
                    || next & MEMBERSHIP != before & MEMBERSHIP
                    || !open.is_some_and(|ranges| bridge(stop, page, before, ranges)))
            {
                break;
            }
            stop = page + PAGE;
            j += 1;
        }
        let protected = protect_run(start, stop, before);
        let signalled = before & SIGNALLED != 0;
        if !protected {
            record_protection_error();
        } else if !signalled {
            for &(page, old) in &seen[k..j] {
                cleared(page, state(page).unwrap(), old);
            }
            k = j;
            continue;
        }
        // A failed take may still have protected a prefix of its run, so open() must unprotect.
        let (clear, set) = if protected {
            (RESETTING | DIRTY | GIVE_FAILED, 0)
        } else {
            (RESETTING, GIVE_FAILED)
        };
        for page in pages(start, stop) {
            let word = state(page).unwrap();
            word.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
                let next = (s & !clear) | set;
                Some(if signalled { next_generation(next) } else { next })
            })
            .ok();
        }
        k = j;
    }
}

fn cleared(page: usize, word: &AtomicU64, before: u64) {
    loop {
        let s = word.load(Ordering::SeqCst);
        let reopened = s & IN_FLIGHT != 0 || s & OPENED != before & OPENED;
        let next = if reopened {
            let failed = if give(page, page + PAGE, s) { 0 } else { GIVE_FAILED };
            (s & !(RESETTING | GIVE_FAILED)) | failed
        } else {
            s & !(DIRTY | RESETTING | GIVE_FAILED)
        };
        if word
            .compare_exchange(s, next, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return;
        }
    }
}

fn record_protection_error() {
    let errno = std::io::Error::last_os_error().raw_os_error();
    UNPROTECTED_ERRNO.store(errno.unwrap_or(libc::EIO), Ordering::Relaxed);
    UNPROTECTED.fetch_add(1, Ordering::Relaxed);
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

#[cfg(test)]
static WAITING_FOR_RESET: AtomicUsize = AtomicUsize::new(0);

fn count_in(
    page: usize,
    signalled: bool,
    retried_generation: Option<u64>,
) -> Option<(&'static AtomicU64, u64)> {
    let word = state(page)?;
    loop {
        let s = word.load(Ordering::SeqCst);
        if s & WRITE == 0 || (s & SIGNALLED != 0) != signalled {
            return None;
        }
        if s & REPLACING != 0 || (signalled && s & RESETTING != 0) {
            #[cfg(test)]
            let _ = WAITING_FOR_RESET.compare_exchange(page, 0, Ordering::SeqCst, Ordering::SeqCst);
            std::hint::spin_loop();
            continue;
        }
        if retried_generation == Some(s & OPENED) {
            return None;
        }
        let next = (s | DIRTY) + IN_FLIGHT_ONE;
        if word
            .compare_exchange(s, next, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            mark(page);
            return Some((word, s));
        }
    }
}

fn count_out(word: &AtomicU64, signalled: bool) {
    if signalled {
        word.fetch_sub(IN_FLIGHT_ONE, Ordering::SeqCst);
        return;
    }
    word.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| {
        Some(next_generation(s - IN_FLIGHT_ONE))
    })
    .ok();
}

pub(super) fn open(at: usize, end: usize) -> (Vec<usize>, usize, bool) {
    let mut held = Vec::new();
    let mut owed: Vec<(usize, usize, u64)> = Vec::new();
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
            // A fault marks the page before its unprotect finishes: only once the handler is out
            // (`IN_FLIGHT` clear) does `DIRTY` say the page is writable.
            if s & (RESETTING | IN_FLIGHT | REPLACING) != 0 {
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
            mark(page);
            if s & DIRTY == 0 || s & GIVE_FAILED != 0 {
                let kind = s & MEMBERSHIP;
                match owed.last_mut() {
                    Some(run) if run.1 == page && run.2 == kind => run.1 = page + PAGE,
                    _ => owed.push((page, page + PAGE, kind)),
                }
            }
            break;
        }
        page += PAGE;
    }
    let (mut given, mut refused) = (0, false);
    for (start, stop, kind) in owed {
        let done = give(start, stop, kind);
        if done {
            given += (stop - start) / PAGE;
        } else {
            refused = true;
        }
        for page in pages(start, stop) {
            if let Some(word) = state(page) {
                gave(word, done);
            }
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

fn gave(word: &AtomicU64, done: bool) {
    if done {
        word.fetch_and(!GIVE_FAILED, Ordering::SeqCst);
    } else {
        word.fetch_or(GIVE_FAILED, Ordering::SeqCst);
    }
}

/// [`Order::Dirty`]: a write fault on a page this watch protects for writing: `SIGSEGV` with
/// `SEGV_ACCERR` where `mprotect` took the access, `SIGBUS` with `BUS_ADRERR` where the signalled
/// userfaultfd did. Async-signal-safe: atomics, `mprotect` or the userfaultfd's `ioctl`, and
/// `write` on failure.
unsafe fn on_fault(sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    const WRITE_FAULT: i64 = 2;
    // `SEGV_ACCERR` and `BUS_ADRERR` (`asm-generic/siginfo.h`).
    const ACCERR: c_int = 2;
    const ADRERR: c_int = 2;
    let signalled = match (sig, info.si_code) {
        (SIGSEGV, ACCERR) => false,
        (SIGBUS, ADRERR) => true,
        _ => return false,
    };
    if uc.uc_mcontext.gregs[libc::REG_ERR as usize] & WRITE_FAULT == 0 {
        return false;
    }
    // SAFETY: the kernel's `siginfo_t` for a SIGSEGV or a SIGBUS carries the address.
    let address = unsafe { info.si_addr() } as usize;
    let page = address & !(PAGE - 1);
    let instruction = uc.uc_mcontext.gregs[libc::REG_RIP as usize];
    let retried = if signalled {
        SIGNALLED_RETRY
            .get()
            .filter(|retry| retry.address == address && retry.instruction == instruction)
            .and_then(|retry| retry.generation_at(monotonic_nanos()))
    } else {
        None
    };
    let Some((word, before)) = count_in(page, signalled, retried) else {
        return false;
    };
    let given = give(page, page + PAGE, before);
    gave(word, given);
    count_out(word, signalled);
    if given && signalled {
        // Another thread may have cleared WP before this thread received its SIGBUS.
        SIGNALLED_RETRY.set(Some(Retry {
            address,
            instruction,
            generation: before & OPENED,
            recorded: monotonic_nanos(),
        }));
    }
    #[cfg(test)]
    TAKEN.fetch_add(1, Ordering::Relaxed);
    if !given {
        let line =
            b"mem::dirty: write access could not be given back to a watched page; default action\n";
        // SAFETY: a plain write of our own bytes.
        unsafe { libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len()) };
    }
    given
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rearming_stops_at_a_busy_or_open_gap_and_releases_the_clean_prefix() {
        let _serial = super::super::kernel::tests::serial();
        let span = Mapping::anonymous(4 * PAGE, Access::ReadWrite).unwrap();
        let start = span.addr();
        let gap = start + PAGE;
        let blocked = gap + PAGE;
        let last = blocked + PAGE;
        let end = last + PAGE;
        let kind = WRITE | SIGNALLED;
        for page in pages(start, end) {
            update(state_made(page).unwrap(), |_| kind);
        }
        let seen = [(start, kind | DIRTY), (last, kind | DIRTY)];
        for flags in [HELD_ONE, IN_FLIGHT_ONE, REPLACING, DIRTY, RESETTING, GIVE_FAILED, PROT_READ as u64, 0] {
            let _guard = (flags == 0).then(|| OpenRange::new(blocked, last));
            let open = OpenRanges::snapshot(start, end);
            state(blocked).unwrap().store(kind | flags, Ordering::SeqCst);
            let mut runs = Vec::new();
            taken_away(&seen, Some(&open), |at, stop, _| {
                runs.push((at, stop));
                true
            });
            assert_eq!(runs, [(start, gap), (last, end)], "{flags:#x}");
            assert_eq!(state(gap).unwrap().load(Ordering::SeqCst), kind);
            assert_eq!(state(blocked).unwrap().load(Ordering::SeqCst), kind | flags);
        }
        let mut open = OpenRanges::snapshot(start, end);
        open.overflow = true;
        assert!(!bridge(gap, last, kind, &open));
        open.overflow = false;
        state(gap).unwrap().store(WRITE, Ordering::SeqCst);
        assert!(!bridge(gap, blocked, WRITE, &open));
        gone(start, end);
    }

    #[test]
    fn rearming_bridges_at_most_64_clean_pages_and_releases_them_on_failure() {
        let _serial = super::super::kernel::tests::serial();
        let span = Mapping::anonymous(132 * PAGE, Access::ReadWrite).unwrap();
        let start = span.addr();
        let middle = start + 65 * PAGE;
        let last = middle + 66 * PAGE;
        let end = last + PAGE;
        let kind = WRITE | SIGNALLED;
        for page in pages(start, end) {
            update(state_made(page).unwrap(), |_| kind);
        }
        let seen = [start, middle, last].map(|page| {
            state(page).unwrap().store(kind | DIRTY | RESETTING, Ordering::SeqCst);
            (page, kind | DIRTY)
        });
        let open = OpenRanges::snapshot(start, end);
        let mut runs = Vec::new();
        taken_away(&seen, Some(&open), |at, stop, _| {
            runs.push((at, stop));
            at != start
        });
        assert_eq!(runs, [(start, middle + PAGE), (last, end)]);
        for page in pages(start, middle + PAGE) {
            let word = state(page).unwrap().load(Ordering::SeqCst);
            assert_eq!(word & (RESETTING | GIVE_FAILED), GIVE_FAILED);
            assert_ne!(word & OPENED, 0);
            assert_eq!(word & DIRTY != 0, page == start || page == middle);
        }
        assert_eq!(state(middle + PAGE).unwrap().load(Ordering::SeqCst), kind);
        gone(start, end);
    }

    #[test]
    #[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
    fn a_gap_fault_during_a_covering_rearm_stays_dirty() {
        use crate::mem::{self, Owner, Place, dirty};

        let _serial = super::super::kernel::tests::serial();
        let start = mem::reserve(Place::Anywhere, 3 * PAGE, PAGE, Owner::Title).unwrap();
        let gap = start + PAGE;
        let last = gap + PAGE;
        let end = last + PAGE;
        mem::commit(start, 3 * PAGE, Access::ReadWrite).unwrap();
        dirty::watch(start, dirty::Faults::Every).unwrap();
        dirty::reset(gap, PAGE).unwrap();
        let generation = state(gap).unwrap().load(Ordering::SeqCst) & OPENED;
        let seen = [start, last].map(|page| {
            (page, state(page).unwrap().fetch_or(RESETTING, Ordering::SeqCst))
        });
        let open = OpenRanges::snapshot(start, end);
        std::thread::scope(|scope| {
            taken_away(&seen, Some(&open), |at, stop, before| {
                assert_eq!((at, stop), (start, end));
                WAITING_FOR_RESET.store(gap, Ordering::SeqCst);
                let writer = scope.spawn(move || {
                    // SAFETY: the middle page stays committed and writable throughout the test.
                    unsafe { std::ptr::write_volatile(gap as *mut u8, 7) };
                });
                while WAITING_FOR_RESET.load(Ordering::SeqCst) != 0 && !writer.is_finished() {
                    std::thread::yield_now();
                }
                take(at, stop, before)
            });
        });
        assert_ne!(state(gap).unwrap().load(Ordering::SeqCst) & OPENED, generation);
        assert_eq!(dirty::written(start, 3 * PAGE, true, 3).unwrap().pages, [gap]);
        mem::release(start).unwrap();
    }

    #[test]
    fn a_stale_signal_retry_cannot_match_a_wrapped_page_generation() {
        let recorded = 1_000_000_000;
        let generation = OPENED_ONE;
        let retry = Retry {
            address: PAGE,
            instruction: 1,
            generation,
            recorded: Some(recorded),
        };

        assert_eq!(
            retry.generation_at(Some(recorded + 99_999_999)),
            Some(generation)
        );
        assert_eq!(retry.generation_at(Some(recorded + 100_000_000)), None);
        assert_eq!(retry.generation_at(None), Some(generation));
    }

    #[test]
    fn an_open_holding_a_signalled_page_does_not_deadlock_a_replacement_of_the_next() {
        let _serial = super::super::kernel::tests::serial();
        let span = Mapping::anonymous(2 * PAGE, Access::ReadWrite).unwrap();
        let (signalled, faulted) = (span.addr(), span.addr() + PAGE);
        let end = faulted + PAGE;
        let first = state_made(signalled).unwrap();
        update(first, |_| WRITE | SIGNALLED | DIRTY);
        update(state_made(faulted).unwrap(), |_| WRITE | DIRTY);

        let (sent, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let opener = std::thread::scope(|scope| {
                let mut opener = None;
                replace(signalled, end, true, || {
                    opener = Some(scope.spawn(|| open(signalled, end)));
                    while first.load(Ordering::SeqCst) & IN_FLIGHT == 0 {
                        std::hint::spin_loop();
                    }
                    end
                });
                opener.unwrap().join().unwrap()
            });
            sent.send(opener).unwrap();
        });
        let (held, given, refused) = finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the replacement and the open deadlocked");

        assert_eq!((held.as_slice(), given, refused), ([signalled].as_slice(), 0, false));
        close(&held);
        assert_eq!(first.load(Ordering::SeqCst) & (MEMBERSHIP | IN_FLIGHT | HELD), 0);
        drop(span);
    }

    #[test]
    fn a_mark_lookup_covers_a_fault_between_the_first_scan_and_the_clear() {
        let span = Mapping::anonymous(2 * GROUP, Access::ReadWrite).unwrap();
        let base = span.addr().next_multiple_of(GROUP);
        let page = base + PAGE;
        let word = state_made(page).unwrap();
        state_made(base + GROUP).unwrap();
        let (marked, bit) = marks(page).unwrap();
        mark(base);

        let mut scanned = false;
        clean_mark(marked, bit, || {
            if !scanned {
                scanned = true;
                word.fetch_or(DIRTY, Ordering::SeqCst);
                mark(page);
                return false;
            }
            assert!(any_marked(page, page + PAGE));
            word.load(Ordering::SeqCst) & DIRTY != 0
        });

        assert!(any_marked(page, page + PAGE));
        word.fetch_and(!DIRTY, Ordering::SeqCst);
        clean_mark(marked, bit, || false);
        assert!(!any_marked(page, page + PAGE));
    }
}
