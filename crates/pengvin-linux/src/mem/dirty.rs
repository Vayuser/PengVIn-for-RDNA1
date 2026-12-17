use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Access;
use super::table::{PAGE, State, transact};

mod faults;
pub(crate) mod kernel;

pub use faults::{unprotected, unprotected_why};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Faults {
    Afforded,
    NotAfforded,
    /// A fault on the first write to every page after each reset, our own pages too: the listing
    /// then costs by the pages written, not by the pages watched. Every mapping into a watched
    /// reservation goes through the table, which marks the pages it maps, so a listing reads the
    /// marks and does not ask the kernel which stretches lost their registration. A system call
    /// writing into a reset page is `EFAULT` unless [`open`] was held across the call.
    Every,
}

impl Faults {
    fn afforded(self) -> bool {
        self != Faults::NotAfforded
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Kernel,
    Faults,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Asked,
    NotWatched,
    Kernel(i32),
    Router(String),
    NotAfforded { at: usize },
    Watched(Faults),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Asked => write!(f, "not a range of whole pages in one reservation"),
            Refusal::NotWatched => write!(f, "no watched reservation holds the range"),
            Refusal::Kernel(errno) => write!(
                f,
                "the kernel refused its write watch (userfaultfd, PAGEMAP_SCAN): {}",
                std::io::Error::from_raw_os_error(*errno)
            ),
            Refusal::Router(why) => write!(f, "the fault router: {why}"),
            Refusal::NotAfforded { at } => write!(
                f,
                "{at:#x} is the card driver's page or a mapping userfaultfd refused: its writes are seen only by a fault on the first write to each page, and this watch cannot afford one"
            ),
            Refusal::Watched(faults) => write!(
                f,
                "the reservation is already watched as {faults:?}, whose userfaultfd cannot take the asked watch"
            ),
        }
    }
}

fn kernel_refused(error: std::io::Error) -> Refusal {
    Refusal::Kernel(error.raw_os_error().unwrap_or(libc::EIO))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Written {
    pub pages: Vec<usize>,
    pub stopped: usize,
    pub blind: usize,
}

pub fn watch(base: usize, faults: Faults) -> Result<(), Refusal> {
    kernel::available().map_err(kernel_refused)?;
    if faults == Faults::Every {
        kernel::signalled().map_err(kernel_refused)?;
    }
    if faults.afforded() {
        static ROUTER: OnceLock<Result<(), String>> = OnceLock::new();
        ROUTER
            .get_or_init(faults::install)
            .clone()
            .map_err(Refusal::Router)?;
    }
    transact(|table| {
        let held = table
            .reservation(base)
            .filter(|held| held.range.start == base);
        let range = held.ok_or(Refusal::NotWatched)?.range;
        if let Some((_, watching)) = table.watched(base)
            && (watching == Faults::Every) != (faults == Faults::Every)
        {
            return Err(Refusal::Watched(watching));
        }
        let rows = table.over(range.clone());
        let committed = || rows.iter().filter(|row| row.state == State::Committed);
        let card = committed().find(|row| row.method == Method::Faults);
        if let (Faults::NotAfforded, Some(row)) = (faults, card) {
            return Err(Refusal::NotAfforded {
                at: row.range.start,
            });
        }
        let mut refused = Vec::new();
        for row in committed().filter(|row| row.method == Method::Kernel) {
            refused.extend(arm(row.range.start, row.range.end, faults, row.access));
        }
        if let (Faults::NotAfforded, Some(part)) = (faults, refused.first()) {
            return Err(Refusal::NotAfforded { at: part.start });
        }
        table
            .set_watch(base, faults)
            .ok()
            .ok_or(Refusal::NotWatched)?;
        if faults == Faults::Every {
            faults::activate_every();
        }
        released();
        for row in committed().filter(|row| row.method == Method::Faults) {
            faults::watch_begun(row.range.start, row.range.end, row.access);
        }
        for part in refused {
            table.watched_by(part, Method::Faults, &range);
        }
        Ok(())
    })
}

pub fn method(at: usize) -> Option<Method> {
    let info = super::table::query(at)?;
    (info.state == State::Committed).then_some(info.method)
}

fn arm(at: usize, end: usize, faults: Faults, access: Access) -> Vec<Range<usize>> {
    let register = |at: usize, end: usize| {
        if faults != Faults::Every {
            return kernel::register(at, end - at).is_ok();
        }
        let taken = kernel::register_signalled(at, end - at).is_ok();
        if taken {
            faults::registered(at, end, access);
        }
        taken
    };
    if register(at, end) {
        return Vec::new();
    }
    let mappings: Vec<Range<usize>> = super::protections(&(at..end))
        .map(|parts| parts.into_iter().map(|(part, _)| part).collect())
        .unwrap_or_else(|_| std::iter::once(at..end).collect());
    let mut refused: Vec<Range<usize>> = Vec::new();
    for part in mappings {
        if register(part.start, part.end) {
            continue;
        }
        if faults.afforded() {
            faults::mapped(part.start, part.end, access);
        }
        match refused.last_mut() {
            Some(last) if last.end == part.start => last.end = part.end,
            _ => refused.push(part),
        }
    }
    refused
}

fn pages(at: usize, len: usize) -> Result<Range<usize>, Refusal> {
    let end = at
        .checked_add(len)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
        .filter(|_| len > 0)
        .ok_or(Refusal::Asked)?;
    Ok(at - at % PAGE..end)
}

pub fn written(at: usize, len: usize, reset: bool, max: usize) -> Result<Written, Refusal> {
    let range = pages(at, len)?;
    let (held, faults) = transact(|table| table.watched(range.start)).ok_or(Refusal::NotWatched)?;
    if range.end > held.end {
        return Err(Refusal::NotWatched);
    }
    let mut found = Written {
        stopped: range.start,
        ..Written::default()
    };
    let mut from = range.start;
    while from < range.end && found.pages.len() < max {
        from = transact(|table| {
            if faults == Faults::Every && table.watched(from) != Some((held.clone(), faults)) {
                return Err(Refusal::NotWatched);
            }
            let Some(row) = table.rows_over(from..range.end).next() else {
                return Ok(range.end);
            };
            let stop = row.range.end;
            match (row.state, row.method) {
                (State::Reserved, _) => Ok(stop),
                (State::Committed, Method::Faults) if faults == Faults::NotAfforded => {
                    Err(Refusal::NotAfforded { at: from })
                }
                (State::Committed, Method::Faults) => {
                    let (pages, blind) = (&mut found.pages, &mut found.blind);
                    faults::listed(
                        from,
                        stop,
                        reset,
                        faults == Faults::Every,
                        max,
                        pages,
                        blind,
                    );
                    Ok(stop)
                }
                (State::Committed, Method::Kernel) if faults == Faults::Every => {
                    let (pages, blind) = (&mut found.pages, &mut found.blind);
                    faults::listed(from, stop, reset, true, max, pages, blind);
                    Ok(stop)
                }
                (State::Committed, Method::Kernel) => {
                    let Ok(unwatched) = kernel::unwatched(from, stop - from) else {
                        let unseen = [(from, stop)];
                        return kernel_listed(from, stop, reset, max, &unseen, &mut found);
                    };
                    let mut moved = false;
                    for (start, end) in unwatched {
                        for part in arm(start, end, faults, row.access) {
                            table.watched_by(part, Method::Faults, &held);
                            moved = true;
                        }
                    }
                    if moved {
                        return Ok(from);
                    }
                    kernel_listed(from, stop, reset, max, &[], &mut found)
                }
            }
        })?;
        found.stopped = from;
    }
    if found.pages.len() >= max
        && let Some(&last) = found.pages.last()
    {
        found.stopped = last + PAGE;
    }
    Ok(found)
}

fn kernel_listed(
    at: usize,
    end: usize,
    reset: bool,
    max: usize,
    unseen: &[(usize, usize)],
    found: &mut Written,
) -> Result<usize, Refusal> {
    let room = max - found.pages.len();
    let (seen, walked) = match kernel::written(at, end - at, reset, room) {
        Ok(listed) => listed,
        Err(why) => {
            // A walk that failed partway may have reset pages it never reported: give them back
            // as written (best effort: it stops at the first mapping under no registration).
            if reset {
                let _ = kernel::unprotect(at, end - at);
            }
            return Err(kernel_refused(why));
        }
    };
    let mut pages = seen.clone();
    for &(start, stop) in unseen {
        pages.extend((start..stop.min(walked)).step_by(PAGE));
    }
    pages.sort_unstable();
    pages.dedup();
    if pages.len() > room {
        for page in pages.split_off(room) {
            if reset && seen.binary_search(&page).is_ok() {
                let _ = kernel::unprotect(page, PAGE);
            }
        }
    }
    found.blind += pages.len()
        - pages
            .iter()
            .filter(|p| seen.binary_search(p).is_ok())
            .count();
    found.pages.extend(pages);
    Ok(walked)
}

/// Whether a listing of `[at, at + len)`, all of it committed in a reservation watched with
/// [`Faults::Every`], could list a page: false only where none was written since its reset. No
/// lock and no system call.
pub fn maybe_written(at: usize, len: usize) -> bool {
    pages(at, len).is_ok_and(|range| faults::any_marked(range.start, range.end))
}

static WATCHES: AtomicU64 = AtomicU64::new(0);

/// Changes when a watch begins or a watched reservation is released, split or joined.
pub fn watches() -> u64 {
    WATCHES.load(Ordering::Acquire)
}

pub(super) fn released() {
    WATCHES.fetch_add(1, Ordering::AcqRel);
}

/// Faults the router took for the watch since the process began.
#[cfg(test)]
pub fn faults_taken() -> u64 {
    faults::taken()
}

pub fn reset(at: usize, len: usize) -> Result<(), Refusal> {
    written(at, len, true, usize::MAX).map(|_| ())
}

#[must_use = "the pages are open only while this lives: hold it across the system call"]
#[derive(Debug, Default)]
pub struct Opened {
    held: Vec<usize>,
    _range: Option<faults::OpenRange>,
    given: usize,
    refused: bool,
}

impl Opened {
    pub fn given(&self) -> usize {
        self.given
    }

    /// Whether `mprotect` refused to give a page its write access back: the system call may fail
    /// with `EFAULT`.
    pub fn refused(&self) -> bool {
        self.refused
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        faults::close(&self.held);
    }
}

/// Gives `[at, at + len)` write access until the value drops, for a system call about to write
/// them: under [`Faults::Every`] a write into a page since its reset is `EFAULT` without it.
pub fn open(at: usize, len: usize) -> Opened {
    let Ok(range) = pages(at, len) else {
        return Opened::default();
    };
    let (open, armed) = faults::OpenRange::new(range.start, range.end);
    if !armed {
        return Opened {
            held: Vec::new(),
            _range: Some(open),
            given: 0,
            refused: false,
        };
    }
    let (held, given, refused) = faults::open(range.start, range.end);
    Opened {
        held,
        _range: Some(open),
        given,
        refused,
    }
}

pub fn remapped(at: usize, len: usize) {
    let Ok(range) = pages(at, len) else {
        return;
    };
    if !faults::any_armed(range.start, range.end) {
        return;
    }
    transact(|table| {
        for row in table.over(range.clone()) {
            let watched = table.watched(row.range.start).map(|(_, watch)| watch);
            if row.state != State::Committed {
                continue;
            }
            match (row.method, watched) {
                (Method::Faults, Some(watch)) if watch.afforded() => {
                    faults::watch_begun(row.range.start, row.range.end, row.access);
                }
                (Method::Kernel, Some(Faults::Every)) => {
                    let held = table.watched(row.range.start).map(|(held, _)| held);
                    let refused = arm(row.range.start, row.range.end, Faults::Every, row.access);
                    for part in refused {
                        if let Some(held) = &held {
                            table.watched_by(part, Method::Faults, held);
                        }
                    }
                }
                _ => {}
            }
        }
    });
}

pub(super) fn committed(at: usize, end: usize, watch: Faults, access: Access) -> Vec<Range<usize>> {
    arm(at, end, watch, access)
}

pub(super) fn gone(at: usize, end: usize) {
    faults::gone(at, end);
}

pub(super) fn replace<E>(
    at: usize,
    end: usize,
    method: Method,
    replace: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    let mut result = Ok(());
    replace_prefix(at, end, method, || match replace() {
        Ok(()) => end,
        Err(refused) => {
            result = Err(refused);
            at
        }
    });
    result
}

/// As [`replace`] for a replacement that can stop part way: it returns the end of what it replaced.
pub(super) fn replace_prefix(
    at: usize,
    end: usize,
    method: Method,
    replace: impl FnOnce() -> usize,
) -> usize {
    faults::replace(at, end, method == Method::Faults, replace)
}

#[cfg(test)]
pub(crate) use faults::pause_mprotect_fault_before_give;

pub(super) fn protect(
    at: usize,
    end: usize,
    method: Method,
    watch: Option<Faults>,
    access: Access,
) -> bool {
    if method == Method::Faults && watch.is_some_and(Faults::afforded) {
        return faults::protected(at, end, access);
    }
    let signalled = method == Method::Kernel && watch == Some(Faults::Every);
    let writes = access.bits() & libc::PROT_WRITE != 0;
    if signalled && writes {
        faults::reaccessed(at, end, access);
    }
    // SAFETY: a committed run of the table; changing its protection makes no reference invalid.
    let done = unsafe { libc::mprotect(at as *mut libc::c_void, end - at, access.bits()) == 0 };
    if signalled && !writes && done {
        faults::reaccessed(at, end, access);
    }
    done
}

#[cfg(test)]
mod tests;
