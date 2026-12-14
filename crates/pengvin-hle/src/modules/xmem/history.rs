use super::*;

pub(crate) type Key = (usize, usize);

/// The page number of a physical page, if the title still owns it; never waits.
fn number_of(key: Key) -> Option<usize> {
    let table = PAGES.try_read().ok()?;
    table
        .pages
        .iter()
        .find(|(_, s)| s.key() == key)
        .map(|(&n, _)| n)
}

fn place(key: Key, um: u32) -> String {
    let number = number_of(key).map_or("no page number now".to_owned(), |n| {
        format!("page number {n:#x}")
    });
    format!("physical page {} of pool {um} ({number})", key.1)
}

/// A fault while reporting would lose the report, so `None` unless the page is committed and readable now.
pub(crate) fn read_u64(at: usize) -> Option<u64> {
    use pengvin_win32::winmem::{
        PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD,
        PAGE_READONLY, PAGE_WRITECOPY,
    };
    let end = at.checked_add(8)?;
    let mut page = at;
    while page < end {
        // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: reads the address space's bookkeeping, not `page` itself.
        let n = unsafe {
            VirtualQueryEx(
                GetCurrentProcess(),
                page as *const _,
                &mut info,
                size_of_val(&info),
            )
        };
        let readable = PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY;
        if n == 0
            || info.State != MEM_COMMIT
            || info.Protect & PAGE_GUARD != 0
            || info.Protect & readable == 0
        {
            return None;
        }
        page = info.BaseAddress as usize + info.RegionSize;
    }
    // SAFETY: every page of `at..end` is committed and readable.
    Some(unsafe { (at as *const u64).read_unaligned() })
}

/// Mapping calls of ours (`bind::run`) running now: a report sets the title's address against our view only when none ran meanwhile. A count, not an odd/even generation, as calls on different pages run at once.
static CALLS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(super) struct Call;

impl Call {
    pub(super) fn begin() -> Call {
        CALLS[0].fetch_add(1, Ordering::AcqRel);
        Call
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS[1].fetch_add(1, Ordering::AcqRel);
        CALLS[0].fetch_sub(1, Ordering::AcqRel);
    }
}

fn calls() -> (u64, u64) {
    let running = CALLS[0].load(Ordering::Acquire);
    (running, CALLS[1].load(Ordering::Acquire))
}

static RELEASES: AtomicU64 = AtomicU64::new(0);
static RELEASED: [[AtomicU64; 3]; 16] = [const { [const { AtomicU64::new(0) }; 3] }; 16];

pub(super) fn released_shown(at: usize, len: usize) {
    let n = RELEASES.fetch_add(1, Ordering::AcqRel);
    let [start, length, frame] = &RELEASED[n as usize % RELEASED.len()];
    length.store(0, Ordering::Release);
    start.store(at as u64, Ordering::Release);
    frame.store(pengvin_gpu::frames_begun(), Ordering::Release);
    length.store(len as u64, Ordering::Release);
}

fn released_text(page: usize) -> String {
    let releases = RELEASES.load(Ordering::Acquire);
    if releases == 0 {
        return String::new();
    }
    let holding = RELEASED.iter().find_map(|[start, length, frame]| {
        let (start, length) = (start.load(Ordering::Acquire), length.load(Ordering::Acquire));
        ((page as u64).wrapping_sub(start) < length).then(|| frame.load(Ordering::Acquire))
    });
    match holding {
        Some(frame) => format!(
            "; the title released the reservation holding this page with pages still shown in it, in frame {frame}: our records of it may be stale and the host may have given the address out again (#226)"
        ),
        None => format!(
            "; {releases} reservations were released with pages still shown in this run, none of the last {} holding this page (#226)",
            RELEASED.len().min(releases as usize)
        ),
    }
}

/// A view shown stays mapped: [`look`] never drops its clone of the slice.
enum Looked {
    Shown(usize),
    NoView,
    Nothing,
    Held,
}

fn look(page: usize) -> Looked {
    let slice = match PHYSICAL.try_lock() {
        Ok(physical) => physical.views.get(&page).cloned(),
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().views.get(&page).cloned(),
        Err(std::sync::TryLockError::WouldBlock) => return Looked::Held,
    };
    // Never dropped: a report must not drop the last reference, whose drop takes unified memory's lock.
    let Some(slice) = slice.map(std::mem::ManuallyDrop::new) else {
        return Looked::Nothing;
    };
    let window = match slice.section.home.try_lock() {
        Ok(home) => Some(home.window),
        Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner().window),
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    match window {
        None => Looked::Held,
        Some(window) if window == 0 || slice.index >= slice.section.pages => Looked::NoView,
        Some(window) => Looked::Shown(window + slice.index * PAGE),
    }
}

/// Reads `[from, to)` qword by qword at the title's address, in our view of the physical page, then at the title's address again: two agreeing title reads that differ from the view mean the title's address did not show that page.
/// The view is the driver's mapping of the pool (unknown to `VirtualQuery`), read with plain loads while [`look`]'s clone holds it; retried up to 8 times while a mapping call of ours runs.
fn against_view(at: usize, page: usize, (from, to): (usize, usize)) -> String {
    let word = (at & !7) - page;
    let shown = |v: Option<u64>| v.map_or("unreadable".to_owned(), |v| format!("{v:#x}"));
    for _ in 0..8 {
        let before = calls();
        if before.0 != 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        let view = match look(page) {
            Looked::Shown(view) => view,
            Looked::NoView => {
                return "  that physical page has no view of ours to set against the title's address".into();
            }
            Looked::Nothing => {
                return "  our records show no physical page there now: not set against our own view".into();
            }
            Looked::Held => {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
        };
        // SAFETY: inside the page of the window the undropped clone keeps mapped.
        let ours = |k: usize| unsafe { ((view + k) as *const u64).read_volatile() };
        let (here, there, again) = (read_u64(page + word), ours(word), read_u64(page + word));
        let word_differs = matches!((here, again), (Some(a), Some(b)) if a == b && a != there);
        let word_written = matches!((here, again), (Some(a), Some(b)) if a != b);
        let word_unreadable = here.is_none() || again.is_none();
        let (mut differ, mut written, mut unreadable, mut all, mut nonzero) = (0, 0, 0, 0, 0);
        let mut first = None;
        for k in ((from + 7) & !7..to.saturating_sub(7)).step_by(8) {
            all += 1;
            let title = read_u64(page + k);
            let theirs = ours(k);
            match (title, read_u64(page + k)) {
                (Some(a), Some(b)) if a != b => written += 1,
                (Some(a), Some(_)) if a != theirs => {
                    differ += 1;
                    first.get_or_insert(k);
                }
                (Some(a), Some(_)) => nonzero += usize::from(a != 0),
                _ => unreadable += 1,
            }
        }
        std::sync::atomic::fence(Ordering::Acquire);
        if calls() != before {
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        let verdict = if differ > 0 || word_differs {
            format!(
                "the title's address did not show that page while it was read (no mapping call of ours ran meanwhile, and each differing qword read the same twice at the title's address){}",
                released_text(page)
            )
        } else if word_written {
            "the word changed between two reads at the title's address: written while read, no verdict".to_owned()
        } else if unreadable > 0 || word_unreadable {
            "not all of it read".to_owned()
        } else if all == 0 {
            "the word is the same in both; no qword of the window lies in the word's page, so nothing else was set against it".to_owned()
        } else {
            format!(
                "the word and the same {} qwords ({nonzero} of them non-zero): consistent with that page",
                all - written
            )
        };
        return format!(
            "  our own view of that physical page ({view:#x}, its pool's window) against the title's address: the word at +{word:#x} is {} there and {} here{}; {differ} of {all} qwords in +{from:#x}..+{to:#x} differ{}{}{}; {verdict}",
            format_args!("{there:#x}"),
            shown(here),
            if again == here {
                String::new()
            } else {
                format!(" ({} on a second read)", shown(again))
            },
            first.map_or(String::new(), |k| format!(", the first at +{k:#x}")),
            if written > 0 {
                format!(", {written} written while read")
            } else {
                String::new()
            },
            if unreadable > 0 {
                format!(", {unreadable} unreadable")
            } else {
                String::new()
            },
        );
    }
    "  our own view of that physical page is not set against the title's address: a mapping call of ours ran, or our records were held, each of the 8 times".into()
}
pub(crate) fn explain(at: usize, window: (usize, usize)) -> Vec<String> {
    let mut lines = vec![format!("title memory at {at:#x}: {}", region(at))];
    let page = at & !(PAGE - 1);
    let told = |s: &Slice| (s.key(), s.section.um);
    let shown = match PHYSICAL.try_lock() {
        Ok(physical) => Ok(physical.views.get(&page).map(told)),
        Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner().views.get(&page).map(told)),
        Err(std::sync::TryLockError::WouldBlock) => Err(()),
    };
    let from = window.0.clamp(page, page + PAGE);
    let to = (window.0 + window.1).clamp(from, page + PAGE);
    match &shown {
        Ok(Some((key, um))) => {
            lines.push(format!("  shown at {page:#x}: {}", place(*key, *um)));
            if window.1 != 0 {
                lines.push(against_view(at, page, (from - page, to - page)));
            }
        }
        Ok(None) => lines.push(format!(
            "  shown at {page:#x}: none of the title's physical pages"
        )),
        Err(()) => lines.push("  what is shown there is not read: the views are held".into()),
    }
    lines
}

fn region(at: usize) -> String {
    // SAFETY: a zeroed MEMORY_BASIC_INFORMATION is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: reads the address space's bookkeeping, not `at` itself.
    let n = unsafe {
        VirtualQueryEx(
            GetCurrentProcess(),
            at as *const _,
            &mut info,
            size_of_val(&info),
        )
    };
    if n == 0 {
        return "outside the address space".into();
    }
    let state = match info.State {
        MEM_COMMIT => "committed",
        MEM_RESERVE => "reserved",
        _ => "free",
    };
    format!(
        "{state}, protection {:#x}, in the reservation from {:#x}, region {:#x}+{:#x}",
        info.Protect, info.AllocationBase as usize, info.BaseAddress as usize, info.RegionSize
    )
}
