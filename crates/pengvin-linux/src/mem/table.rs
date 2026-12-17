use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ops::Range;
use pengvin_probe::{Mutex, MutexGuard};

use super::dirty::{self, Faults, Method};

pub mod bits;
mod pins;
mod stores;

pub use pins::{Claim, Pin, claim, pin};
pub use stores::{
    Kind, Pages, Store, close, map, map_unpublished, page_back, page_gone, publish, ram, showing,
    shown_bytes, store, unmap, window,
};

pub const PAGE: usize = 4096;
pub const SPACE: Range<usize> = (4 << 20)..(1 << 37);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    None,
    Read,
    ReadWrite,
    ReadExecute,
    ReadWriteExecute,
}

impl Access {
    pub fn bits(self) -> libc::c_int {
        match self {
            Access::None => libc::PROT_NONE,
            Access::Read => libc::PROT_READ,
            Access::ReadWrite => libc::PROT_READ | libc::PROT_WRITE,
            Access::ReadExecute => libc::PROT_READ | libc::PROT_EXEC,
            Access::ReadWriteExecute => libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Reserved,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Nothing,
    Anonymous,
    Store { store: Store, offset: u64 },
}

impl Source {
    pub fn shown(self) -> bool {
        matches!(self, Source::Store { .. })
    }

    fn skip(self, by: usize) -> Source {
        match self {
            Source::Store { store, offset } => Source::Store {
                store,
                offset: offset + by as u64,
            },
            other => other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Title,
    Image,
    Ours,
}

#[derive(Clone, Copy, Debug)]
pub enum Place {
    Anywhere,
    At(usize),
    Within { lowest: usize, highest: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Asked,
    Taken,
    NoRoom,
    NotReserved,
    NotCommitted,
    Stores,
    Gone,
    Shape,
    Pinned,
    Kernel(i32),
}

impl Refused {
    pub fn errno(self) -> i32 {
        match self {
            Refused::Taken => libc::EEXIST,
            Refused::NoRoom => libc::ENOMEM,
            Refused::Pinned => libc::EBUSY,
            Refused::Kernel(errno) => errno,
            _ => libc::EINVAL,
        }
    }

    fn kernel() -> Refused {
        Refused::Kernel(
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO),
        )
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Asked => write!(f, "not a range of whole pages, or not aligned as asked"),
            Refused::Taken => write!(f, "something is mapped there"),
            Refused::NoRoom => write!(f, "no room of that size and alignment"),
            Refused::NotReserved => write!(f, "not inside one reservation of the table"),
            Refused::NotCommitted => write!(f, "a page there is not committed"),
            Refused::Stores => write!(f, "pages of a store are shown there"),
            Refused::Gone => write!(f, "a page of the store was given back"),
            Refused::Shape => write!(
                f,
                "the reservations there do not have the shape the call needs"
            ),
            Refused::Pinned => write!(f, "a pin holds the pages there"),
            Refused::Kernel(errno) => write!(f, "{}", std::io::Error::from_raw_os_error(*errno)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Released {
    Now,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub range: Range<usize>,
    pub owner: Owner,
    pub shell: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub reservation: Reservation,
    pub run: Range<usize>,
    pub state: State,
    pub access: Access,
    pub source: Source,
    pub method: Method,
}

/// Bytes of committed memory that is a reservation's own, touched or not, by whom the reservation
/// is for. A page that shows a store is the store's and is not here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Anonymous {
    pub title: usize,
    pub image: usize,
    pub ours: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub range: Range<usize>,
    pub state: State,
    pub access: Access,
    pub source: Source,
    pub method: Method,
    pub owner: Owner,
    pub shell: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    end: usize,
    state: State,
    access: Access,
    source: Source,
    /// Decided by the mapping, not by who made it: the driver's pages, and committed pages whose
    /// mapping userfaultfd refused, are the fault method's (`mem::dirty`).
    method: Method,
    published: bool,
}

const RESERVED: Run = Run {
    end: 0,
    state: State::Reserved,
    access: Access::None,
    source: Source::Nothing,
    method: Method::Kernel,
    published: true,
};

impl Run {
    fn joins(&self, start: usize, next: &Run) -> bool {
        (self.state, self.access, self.method, self.published)
            == (next.state, next.access, next.method, next.published)
            && self.source.skip(self.end - start) == next.source
    }

    /// The row shows a store, published or not: what a release or a decommit must not take away.
    fn shows(&self) -> bool {
        self.source.shown()
    }

    fn shown(&self) -> bool {
        self.source.shown() && self.published
    }

    fn readable(&self) -> bool {
        self.state == State::Committed && self.access != Access::None && self.mapped()
    }

    fn mapped(&self) -> bool {
        match self.source {
            Source::Nothing => false,
            Source::Store { .. } => self.access != Access::None,
            Source::Anonymous => true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Held {
    end: usize,
    owner: Owner,
    shell: u64,
    watch: Option<Faults>,
}

pub struct Table {
    holds: Vec<Range<usize>>,
    reservations: BTreeMap<usize, Held>,
    runs: BTreeMap<usize, Run>,
    stores: Vec<Option<stores::Stored>>,
    pins: Vec<pins::Hold>,
    next_hold: u64,
    waiting: Option<Range<usize>>,
}

fn pages(at: usize, len: usize) -> Result<Range<usize>, Refused> {
    let end = at
        .checked_add(len)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
        .filter(|_| len > 0)
        .ok_or(Refused::Asked)?;
    Ok(at - at % PAGE..end)
}

fn hold_at(at: usize, len: usize, flags: libc::c_int) -> usize {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | flags;
    // SAFETY: an anonymous mapping; at 0 or MAP_FIXED_NOREPLACE it replaces nothing, and callers
    // pass MAP_FIXED only over pages of a reservation this table holds, guest memory Rust never borrows.
    let got = unsafe { libc::mmap(at as *mut c_void, len, libc::PROT_NONE, flags, -1, 0) };
    if got == libc::MAP_FAILED {
        0
    } else {
        got as usize
    }
}

pub(crate) use crate::sys::memfd;

fn munmap(at: usize, len: usize) -> bool {
    // SAFETY: callers unmap only pages this table mapped itself (a fresh `hold_at`'s excess or a
    // region it gives up), guest memory Rust never borrows.
    unsafe { libc::munmap(at as *mut c_void, len) == 0 }
}

fn anywhere(len: usize, align: usize) -> Result<usize, Refused> {
    let wide = len.checked_add(align).ok_or(Refused::Asked)?;
    let got = hold_at(0, wide, 0);
    if got == 0 {
        return Err(Refused::kernel());
    }
    let base = got.next_multiple_of(align);
    if base > got {
        munmap(got, base - got);
    }
    let tail = got + wide - (base + len);
    if tail > 0 {
        munmap(base + len, tail);
    }
    Ok(base)
}

pub(super) fn parse_maps(text: &str) -> Vec<(usize, usize)> {
    text.lines()
        .filter_map(|line| {
            let range = line.split_whitespace().next()?;
            let (start, end) = range.split_once('-')?;
            Some((
                usize::from_str_radix(start, 16).ok()?,
                usize::from_str_radix(end, 16).ok()?,
            ))
        })
        .collect()
}

fn mapped() -> Option<Vec<(usize, usize)>> {
    Some(parse_maps(
        &std::fs::read_to_string("/proc/self/maps").ok()?,
    ))
}

pub(super) fn first_gap(
    taken: &[(usize, usize)],
    lowest: usize,
    highest: usize,
    align: usize,
    len: usize,
) -> Option<usize> {
    let mut at = lowest.checked_next_multiple_of(align)?;
    for &(start, end) in taken {
        if end <= at {
            continue;
        }
        if start >= at.checked_add(len)? {
            break;
        }
        at = end.checked_next_multiple_of(align)?;
    }
    (at.checked_add(len)? <= highest).then_some(at)
}

fn within(lowest: usize, highest: usize, align: usize, len: usize) -> Result<usize, Refused> {
    for _ in 0..4 {
        let taken = mapped().ok_or(Refused::NoRoom)?;
        let at = first_gap(&taken, lowest, highest, align, len).ok_or(Refused::NoRoom)?;
        let got = hold_at(at, len, libc::MAP_FIXED_NOREPLACE);
        if got == at {
            return Ok(at);
        }
        if got != 0 {
            munmap(got, len);
        }
    }
    Err(Refused::NoRoom)
}

fn foreign<'a>(maps: &'a str, space: &Range<usize>, ours: &[(usize, usize)]) -> Vec<&'a str> {
    maps.lines()
        .filter(|line| {
            let Some(&(start, end)) = parse_maps(line).first() else {
                return false;
            };
            let mut at = start.max(space.start);
            let end = end.min(space.end);
            for &(s, e) in ours {
                if s > at {
                    break;
                }
                at = at.max(e);
            }
            at < end
        })
        .collect()
}

impl Table {
    const fn new() -> Table {
        Table {
            holds: Vec::new(),
            reservations: BTreeMap::new(),
            runs: BTreeMap::new(),
            stores: Vec::new(),
            pins: Vec::new(),
            next_hold: 0,
            waiting: None,
        }
    }

    fn held_in(&self, range: &Range<usize>) -> bool {
        self.holds
            .iter()
            .any(|hold| hold.start <= range.start && range.end <= hold.end)
    }

    fn holding(&self, range: &Range<usize>) -> Result<(usize, Held), Refused> {
        self.reservations
            .range(..=range.start)
            .next_back()
            .filter(|(_, held)| range.end <= held.end)
            .map(|(&base, &held)| (base, held))
            .ok_or(Refused::NotReserved)
    }

    fn taken_in(&self, lowest: usize, highest: usize) -> Vec<(usize, usize)> {
        let first = self.reservations.range(..=lowest).next_back();
        first
            .into_iter()
            .chain(self.reservations.range(lowest.saturating_add(1)..highest))
            .map(|(&start, held)| (start, held.end))
            .collect()
    }

    pub fn hold(&mut self, space: Range<usize>) -> Result<(), String> {
        let (lo, hi) = (space.start, space.end);
        if lo >= hi || !lo.is_multiple_of(PAGE) || !hi.is_multiple_of(PAGE) {
            return Err(format!("[{lo:#x}, {hi:#x}) is not a range of whole pages"));
        }
        if self.holds.contains(&space) {
            return Ok(());
        }
        if let Some(other) = self.holds.iter().find(|h| h.start < hi && lo < h.end) {
            return Err(format!(
                "[{lo:#x}, {hi:#x}) overlaps [{:#x}, {:#x}), held before",
                other.start, other.end
            ));
        }
        let ours: Vec<(usize, usize)> = self
            .reservations
            .range(..hi)
            .map(|(&start, held)| (start, held.end))
            .filter(|&(_, end)| end > lo)
            .collect();
        if let Some((start, end)) = ours.iter().find(|&&(s, e)| s < lo || e > hi) {
            return Err(format!(
                "our reservation [{start:#x}, {end:#x}) runs over the edge of [{lo:#x}, {hi:#x})"
            ));
        }
        let others = |why: &str| -> String {
            let text = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
            format!(
                "[{lo:#x}, {hi:#x}) {why}; mapped there, not ours:\n{}",
                foreign(&text, &space, &ours).join("\n")
            )
        };
        let text = std::fs::read_to_string("/proc/self/maps")
            .map_err(|e| format!("no /proc/self/maps to check [{lo:#x}, {hi:#x}) against: {e}"))?;
        if !foreign(&text, &space, &ours).is_empty() {
            return Err(others("is partly mapped already"));
        }
        let mut made: Vec<(usize, usize)> = Vec::new();
        let mut at = lo;
        for (start, end) in ours.iter().copied().chain([(hi, hi)]) {
            if start > at {
                let got = hold_at(at, start - at, libc::MAP_FIXED_NOREPLACE);
                if got != at {
                    let error = std::io::Error::last_os_error();
                    if got != 0 {
                        munmap(got, start - at);
                    }
                    for &(a, b) in &made {
                        munmap(a, b - a);
                    }
                    return Err(others(&format!(
                        "could not be held at {at:#x}+{:#x} ({error})",
                        start - at
                    )));
                }
                made.push((at, start));
            }
            at = end;
        }
        self.holds.push(space);
        Ok(())
    }

    pub fn reserve(
        &mut self,
        place: Place,
        len: usize,
        align: usize,
        owner: Owner,
        shell: u64,
    ) -> Result<usize, Refused> {
        if len == 0 || !len.is_multiple_of(PAGE) || !align.is_power_of_two() || align < PAGE {
            return Err(Refused::Asked);
        }
        let base = match place {
            Place::Anywhere => anywhere(len, align)?,
            Place::At(at) => {
                let range = at..at.checked_add(len).ok_or(Refused::Asked)?;
                if !at.is_multiple_of(align) {
                    return Err(Refused::Asked);
                }
                if self.held_in(&range) {
                    let taken = self
                        .reservations
                        .range(..range.end)
                        .next_back()
                        .is_some_and(|(_, held)| held.end > at);
                    if taken {
                        return Err(Refused::Taken);
                    }
                } else {
                    let got = hold_at(at, len, libc::MAP_FIXED_NOREPLACE);
                    if got != at {
                        let refused = Refused::kernel();
                        if got != 0 {
                            munmap(got, len);
                        }
                        return Err(match refused {
                            Refused::Kernel(libc::EEXIST) => Refused::Taken,
                            other => other,
                        });
                    }
                }
                at
            }
            Place::Within { lowest, highest } => {
                let inside = self
                    .holds
                    .iter()
                    .filter_map(|hold| {
                        let (a, b) = (hold.start.max(lowest), hold.end.min(highest));
                        (a < b).then(|| first_gap(&self.taken_in(a, b), a, b, align, len))?
                    })
                    .min();
                match inside {
                    Some(at) => at,
                    None => within(lowest, highest, align, len)?,
                }
            }
        };
        self.reservations.insert(
            base,
            Held {
                end: base + len,
                owner,
                shell,
                watch: None,
            },
        );
        self.runs.insert(
            base,
            Run {
                end: base + len,
                ..RESERVED
            },
        );
        bits::gone(base..base + len);
        Ok(base)
    }

    fn give_back(&mut self, base: usize, end: usize) -> bool {
        if self.held_in(&(base..end)) {
            hold_at(base, end - base, libc::MAP_FIXED) == base
        } else {
            munmap(base, end - base)
        }
    }

    /// Only fault-watched pages can have a write fault in flight to drain before a replacement.
    fn replacing(&self, range: Range<usize>) -> Method {
        let faults = self.any(range, |run| {
            run.state == State::Committed && run.method == Method::Faults
        });
        if faults { Method::Faults } else { Method::Kernel }
    }

    fn forget(&mut self, base: usize, end: usize) {
        bits::gone(base..end);
        let held = self.reservations.remove(&base);
        if held.is_some_and(|held| held.watch.is_some()) {
            dirty::released();
        }
        let starts: Vec<(usize, Run)> = self
            .runs
            .range(base..end)
            .map(|(&start, &run)| (start, run))
            .collect();
        for (start, run) in starts {
            if run.state == State::Committed {
                dirty::gone(start, run.end);
            }
            self.runs.remove(&start);
        }
    }

    pub fn release(&mut self, base: usize) -> Result<Released, Refused> {
        let held = *self
            .reservations
            .get(&base)
            .ok_or(Refused::NotReserved)?;
        self.unpinned(&(base..held.end), None)?;
        if self.any(base..held.end, Run::shows) {
            return Err(Refused::Stores);
        }
        bits::gone(base..held.end);
        let method = self.replacing(base..held.end);
        let given = dirty::replace(base, held.end, method, || {
            self.give_back(base, held.end).then_some(()).ok_or_else(Refused::kernel)
        });
        if let Err(refused) = given {
            self.rebit(base..held.end);
            return Err(refused);
        }
        self.forget(base, held.end);
        Ok(Released::Now)
    }

    pub fn split(&mut self, range: Range<usize>) -> Result<(), Refused> {
        let (base, held) = self.holding(&range)?;
        if range.is_empty() || (range.start == base && range.end == held.end) {
            return Err(Refused::Shape);
        }
        if !range.start.is_multiple_of(PAGE) || !range.end.is_multiple_of(PAGE) {
            return Err(Refused::Asked);
        }
        if held.watch == Some(Faults::Every) {
            dirty::released();
        }
        for at in [range.start, range.end] {
            if at > base && at < held.end {
                self.cut(at);
                let end = self
                    .reservations
                    .range(..at)
                    .next_back()
                    .map(|(_, before)| before.end)
                    .expect("inside the reservation");
                let start = *self
                    .reservations
                    .range(..at)
                    .next_back()
                    .expect("as above")
                    .0;
                self.reservations.get_mut(&start).expect("as above").end = at;
                self.reservations.insert(at, Held { end, ..held });
            }
        }
        Ok(())
    }

    pub fn join(&mut self, range: Range<usize>) -> Result<(), Refused> {
        let first = *self
            .reservations
            .get(&range.start)
            .ok_or(Refused::NotReserved)?;
        if first.end >= range.end {
            return Err(Refused::Shape);
        }
        let mut parts = Vec::new();
        let mut next = first.end;
        let mut every = first.watch == Some(Faults::Every);
        while next < range.end {
            match self.reservations.get(&next) {
                Some(part) if (part.owner, part.shell) == (first.owner, first.shell) => {
                    let changes_watch = part.watch != first.watch
                        && [part.watch, first.watch].contains(&Some(Faults::Every));
                    if changes_watch && self.any(next..part.end, |run| run.state == State::Committed) {
                        return Err(Refused::Shape);
                    }
                    every |= part.watch == Some(Faults::Every);
                    parts.push(next);
                    next = part.end;
                }
                _ => return Err(Refused::Shape),
            }
        }
        if next != range.end {
            return Err(Refused::Shape);
        }
        if every {
            dirty::released();
        }
        for part in &parts {
            self.reservations.remove(part);
        }
        self.reservations
            .get_mut(&range.start)
            .expect("found above")
            .end = range.end;
        self.merge_around(range.start, range.end, &range);
        Ok(())
    }

    pub fn mark(&mut self, base: usize, shell: u64) -> Result<(), Refused> {
        let held = self
            .reservations
            .get_mut(&base)
            .ok_or(Refused::NotReserved)?;
        held.shell = shell;
        Ok(())
    }

    fn cut(&mut self, at: usize) {
        if self.runs.contains_key(&at) {
            return;
        }
        let Some((&start, run)) = self.runs.range(..at).next_back() else {
            return;
        };
        if run.end <= at {
            return;
        }
        let tail = Run {
            source: run.source.skip(at - start),
            ..*run
        };
        self.runs.get_mut(&start).expect("just found").end = at;
        self.runs.insert(at, tail);
    }

    fn rebit(&self, range: Range<usize>) {
        bits::gone(range.clone());
        let first = self.runs.range(..=range.start).next_back();
        for (&start, run) in first
            .into_iter()
            .chain(self.runs.range(range.start + 1..range.end))
        {
            if run.end > range.start && (run.readable() || run.shown()) {
                let piece = start.max(range.start)..run.end.min(range.end);
                let owner = self.owner(piece.start);
                bits::row(piece, run.readable(), run.shown(), owner);
            }
        }
    }

    fn owner(&self, at: usize) -> Owner {
        self.reservation(at).map_or(Owner::Ours, |held| held.owner)
    }

    fn any(&self, range: Range<usize>, is: impl Fn(&Run) -> bool) -> bool {
        let first = self.runs.range(..=range.start).next_back();
        first
            .into_iter()
            .chain(self.runs.range(range.start + 1..range.end))
            .any(|(_, run)| run.end > range.start && is(run))
    }

    fn runs_over(&mut self, range: &Range<usize>) -> Vec<(usize, Run)> {
        self.cut(range.start);
        self.cut(range.end);
        self.runs
            .range(range.clone())
            .map(|(&start, &run)| (start, run))
            .collect()
    }

    fn set(&mut self, at: usize, end: usize, kind: Run, inside: &Range<usize>) {
        self.cut(at);
        self.cut(end);
        let over: Vec<usize> = self.runs.range(at..end).map(|(&start, _)| start).collect();
        for start in over {
            self.runs.remove(&start);
        }
        bits::row(at..end, kind.readable(), kind.shown(), self.owner(at));
        let mut start = at;
        let mut run = Run { end, ..kind };
        if at > inside.start
            && let Some((&before, prev)) = self.runs.range(..at).next_back()
            && prev.end == at
            && prev.joins(before, &run)
        {
            start = before;
            run.source = prev.source;
        }
        if end < inside.end
            && let Some(next) = self.runs.get(&end).copied()
            && run.joins(start, &next)
        {
            self.runs.remove(&end);
            run.end = next.end;
        }
        self.runs.insert(start, run);
    }

    fn merge_around(&mut self, at: usize, end: usize, inside: &Range<usize>) {
        let starts: Vec<usize> = self.runs.range(at..=end).map(|(&start, _)| start).collect();
        for start in starts {
            if start <= inside.start || start >= inside.end {
                continue;
            }
            let Some(run) = self.runs.get(&start).copied() else {
                continue;
            };
            if let Some((&before, prev)) = self.runs.range(..start).next_back()
                && prev.end == start
                && prev.joins(before, &run)
            {
                self.runs.remove(&start);
                self.runs.get_mut(&before).expect("just found").end = run.end;
            }
        }
    }

    pub fn commit(&mut self, at: usize, len: usize, access: Access) -> Result<(), Refused> {
        let range = pages(at, len)?;
        let (base, held) = self.holding(&range)?;
        self.unpinned(&range, Some(access))?;
        let inside = base..held.end;
        let mut done: Vec<(usize, Run)> = Vec::new();
        if access == Access::None {
            bits::unreadable(range.clone());
        }
        for (start, run) in self.runs_over(&range) {
            let n = run.end - start;
            let mut refused = Vec::new();
            let mut method = run.method;
            let ok = if run.state == State::Committed {
                self.reprotect(start, &run, access, held.watch)
                    .map(|now| method = now)
            } else {
                let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
                // SAFETY: MAP_FIXED over `start..run.end`, pages of a reservation this table holds
                // (`holding` checked it) and that are not committed, so nothing else lives there.
                let got =
                    unsafe { libc::mmap(start as *mut c_void, n, access.bits(), flags, -1, 0) };
                if got as usize == start
                    && let Some(watch) = held.watch
                {
                    refused = dirty::committed(start, run.end, watch, access);
                }
                (got as usize == start).then_some(()).ok_or_else(Refused::kernel)
            };
            if let Err(refused) = ok {
                for (start, run) in done.into_iter().rev() {
                    let n = run.end - start;
                    let back = if run.state == State::Committed {
                        let changed = Run { access, ..run };
                        self.reprotect(start, &changed, run.access, held.watch)
                            .is_ok()
                    } else {
                        dirty::gone(start, run.end);
                        hold_at(start, n, libc::MAP_FIXED) == start
                    };
                    if back {
                        self.set(start, run.end, run, &inside);
                    }
                }
                self.merge_around(range.start, range.end, &inside);
                self.rebit(range);
                return Err(refused);
            }
            let (source, method) = match run.state {
                State::Committed => (run.source, method),
                State::Reserved => (Source::Anonymous, Method::Kernel),
            };
            let committed = Run {
                end: run.end,
                state: State::Committed,
                access,
                source,
                method,
                published: run.published,
            };
            self.set(start, run.end, committed, &inside);
            for part in refused {
                self.watched_by(part, Method::Faults, &inside);
            }
            done.push((start, run));
        }
        Ok(())
    }

    pub fn decommit(&mut self, at: usize, len: usize) -> Result<(), Refused> {
        let range = pages(at, len)?;
        let (base, held) = self.holding(&range)?;
        self.unpinned(&range, None)?;
        if self.any(range.clone(), Run::shows) {
            return Err(Refused::Stores);
        }
        bits::unreadable(range.clone());
        let method = self.replacing(range.clone());
        let replaced = dirty::replace(range.start, range.end, method, || {
            if hold_at(range.start, range.len(), libc::MAP_FIXED) != range.start {
                return Err(Refused::kernel());
            }
            Ok(())
        });
        if let Err(refused) = replaced {
            self.rebit(range);
            return Err(refused);
        }
        self.set(range.start, range.end, RESERVED, &(base..held.end));
        Ok(())
    }

    pub fn protect(&mut self, at: usize, len: usize, access: Access) -> Result<Access, Refused> {
        let range = pages(at, len)?;
        let (base, held) = self.holding(&range)?;
        let inside = base..held.end;
        self.unpinned(&range, Some(access))?;
        if self.any(range.clone(), |run| run.state != State::Committed) {
            return Err(Refused::NotCommitted);
        }
        let runs = self.runs_over(&range);
        let old = runs[0].1.access;
        if access == Access::None {
            bits::unreadable(range.clone());
        }
        for &(start, run) in &runs {
            let method = match self.reprotect(start, &run, access, held.watch) {
                Ok(method) => method,
                Err(refused) => {
                    self.merge_around(range.start, range.end, &inside);
                    self.rebit(range);
                    return Err(refused);
                }
            };
            self.set(start, run.end, Run { access, method, ..run }, &inside);
        }
        Ok(old)
    }

    fn covering(&self, range: &Range<usize>) -> Result<Vec<Range<usize>>, Refused> {
        let (&first, held) = self
            .reservations
            .range(..=range.start)
            .next_back()
            .filter(|(_, held)| range.start < held.end)
            .ok_or(Refused::NotReserved)?;
        let mut parts = Vec::new();
        parts.push(first..held.end);
        let mut next = held.end;
        while next < range.end {
            let end = self
                .reservations
                .get(&next)
                .ok_or(Refused::NotReserved)?
                .end;
            parts.push(next..end);
            next = end;
        }
        Ok(parts)
    }

    pub fn reservation(&self, at: usize) -> Option<Reservation> {
        let (&base, held) = self.reservations.range(..=at).next_back()?;
        (at < held.end).then_some(Reservation {
            range: base..held.end,
            owner: held.owner,
            shell: held.shell,
        })
    }

    fn watch_at(&self, base: usize) -> Option<Faults> {
        self.reservations.get(&base).and_then(|held| held.watch)
    }

    pub fn watched(&self, at: usize) -> Option<(Range<usize>, Faults)> {
        let (&base, held) = self.reservations.range(..=at).next_back()?;
        let watch = held.watch.filter(|_| at < held.end)?;
        Some((base..held.end, watch))
    }

    pub(super) fn set_watch(
        &mut self,
        base: usize,
        watch: Faults,
    ) -> Result<Range<usize>, Refused> {
        let held = self
            .reservations
            .get_mut(&base)
            .ok_or(Refused::NotReserved)?;
        held.watch = Some(watch);
        Ok(base..held.end)
    }

    pub(super) fn watched_by(
        &mut self,
        range: Range<usize>,
        method: Method,
        inside: &Range<usize>,
    ) {
        for (start, run) in self.runs_over(&range) {
            self.set(start, run.end, Run { method, ..run }, inside);
        }
        self.merge_around(range.start, range.end, inside);
    }

    pub fn next_reservation(&self, at: usize) -> Option<usize> {
        self.reservations
            .range(at.checked_add(1)?..)
            .next()
            .map(|(&base, _)| base)
    }

    pub fn query(&self, at: usize) -> Option<Info> {
        let reservation = self.reservation(at)?;
        let (&start, run) = self.runs.range(..=at).next_back()?;
        Some(Info {
            reservation,
            run: start..run.end,
            state: run.state,
            access: run.access,
            source: run.source,
            method: run.method,
        })
    }

    pub fn over(&self, range: Range<usize>) -> Vec<Row> {
        self.rows_over(range).collect()
    }

    pub(super) fn rows_over(&self, range: Range<usize>) -> impl Iterator<Item = Row> {
        let start = (!range.is_empty()).then_some(range.start);
        let first = start.and_then(|at| self.runs.range(..=at).next_back());
        let rest = start
            .into_iter()
            .flat_map(move |at| self.runs.range(at + 1..range.end));
        first
            .into_iter()
            .chain(rest)
            .filter(move |(_, run)| run.end > range.start)
            .filter_map(move |(&start, run)| {
                let (_, held) = self.reservations.range(..=start).next_back()?;
                Some(Row {
                    range: start.max(range.start)..run.end.min(range.end),
                    state: run.state,
                    access: run.access,
                    source: run.source.skip(range.start.saturating_sub(start)),
                    method: run.method,
                    owner: held.owner,
                    shell: held.shell,
                })
            })
    }

    pub fn anonymous(&self, range: Range<usize>) -> Anonymous {
        let mut sum = Anonymous::default();
        let across = self.runs.range(..range.start).next_back();
        for (&start, run) in across.into_iter().chain(self.runs.range(range.clone())) {
            if run.state != State::Committed || run.source != Source::Anonymous || run.end <= range.start {
                continue;
            }
            let Some((_, held)) = self.reservations.range(..=start).next_back() else {
                continue;
            };
            let len = run.end.min(range.end) - start.max(range.start);
            match held.owner {
                Owner::Title => sum.title += len,
                Owner::Image => sum.image += len,
                Owner::Ours => sum.ours += len,
            }
        }
        sum
    }

    pub fn walk(&self, from: usize, most: usize) -> (Vec<Row>, Option<usize>) {
        let across = self.runs.range(..from).next_back();
        let mut runs = across
            .filter(|(_, run)| run.end > from)
            .into_iter()
            .chain(self.runs.range(from..));
        let mut rows = Vec::new();
        let mut reached = None;
        let mut around: Option<&Held> = None;
        for (&start, run) in runs.by_ref().take(most) {
            reached = Some(run.end);
            if around.is_none_or(|held| start >= held.end) {
                let held = self.reservations.range(..=start).next_back();
                around = held.map(|(_, held)| held).filter(|held| start < held.end);
            }
            let Some(held) = around else {
                continue;
            };
            rows.push(Row {
                range: start.max(from)..run.end,
                state: run.state,
                access: run.access,
                source: run.source.skip(from.saturating_sub(start)),
                method: run.method,
                owner: held.owner,
                shell: held.shell,
            });
        }
        (rows, reached.filter(|_| runs.next().is_some()))
    }

    pub fn holds(&self) -> Vec<Range<usize>> {
        self.holds.clone()
    }
}

static TABLE: Mutex<Table> = Mutex::new(Table::new());

thread_local! {
    static INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Inside;

impl Drop for Inside {
    fn drop(&mut self) {
        INSIDE.with(|inside| inside.set(false));
    }
}

fn table() -> (MutexGuard<'static, Table>, Inside) {
    assert!(
        !INSIDE.with(|inside| inside.replace(true)),
        "a change of the title-memory table asked for the table again: it would wait for itself"
    );
    let inside = Inside;
    (TABLE.lock().unwrap_or_else(|e| e.into_inner()), inside)
}

pub fn transact<R>(mut change: impl FnMut(&mut Table) -> R) -> R {
    let (mut held, _inside) = table();
    loop {
        let out = change(&mut held);
        let Some(range) = held.waiting.take() else {
            return out;
        };
        drop(out);
        held = pins::waited_out(held, &range);
    }
}

pub fn hold(space: Range<usize>) -> Result<(), String> {
    transact(|table| table.hold(space.clone()))
}

pub fn reserve(place: Place, len: usize, align: usize, owner: Owner) -> Result<usize, Refused> {
    transact(|table| table.reserve(place, len, align, owner, 0))
}

pub fn release(base: usize) -> Result<Released, Refused> {
    transact(|table| table.release(base))
}

pub fn commit(at: usize, len: usize, access: Access) -> Result<(), Refused> {
    transact(|table| table.commit(at, len, access))
}

pub fn decommit(at: usize, len: usize) -> Result<(), Refused> {
    transact(|table| table.decommit(at, len))
}

pub fn protect(at: usize, len: usize, access: Access) -> Result<Access, Refused> {
    transact(|table| table.protect(at, len, access))
}

pub fn query(at: usize) -> Option<Info> {
    transact(|table| table.query(at))
}

pub fn reservation(at: usize) -> Option<Reservation> {
    transact(|table| table.reservation(at))
}

pub fn next_reservation(at: usize) -> Option<usize> {
    transact(|table| table.next_reservation(at))
}

pub const WALKED: usize = 256;

pub fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut next = Some(0);
    while let Some(from) = next {
        let (more, after) = transact(|table| table.walk(from, WALKED));
        rows.extend(more);
        next = after;
    }
    rows
}

pub fn holds() -> Vec<Range<usize>> {
    transact(|table| table.holds())
}

#[cfg(test)]
mod tests;
