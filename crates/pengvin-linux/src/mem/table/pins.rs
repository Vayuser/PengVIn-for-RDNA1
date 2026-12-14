use std::ops::Range;
use pengvin_probe::{Condvar, MutexGuard};
use std::thread::ThreadId;

use super::{Access, Refused, Source, State, Table, pages, table};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Pin(Access),
    Claim,
}

#[derive(Clone, Debug)]
pub(super) struct Hold {
    id: u64,
    range: Range<usize>,
    kind: Kind,
    thread: ThreadId,
}

static LET_GO: Condvar = Condvar::new();

#[must_use]
#[derive(Debug)]
pub struct Pin {
    id: u64,
    range: Range<usize>,
}

#[must_use]
#[derive(Debug)]
pub struct Claim {
    id: u64,
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

fn gives(keeps: Access, needs: Access) -> bool {
    keeps.bits() & needs.bits() == needs.bits()
}

impl Table {
    fn held_over(&self, range: &Range<usize>, by: impl Fn(Kind) -> bool) -> bool {
        self.pins
            .iter()
            .any(|hold| overlaps(&hold.range, range) && by(hold.kind))
    }

    pub(super) fn unpinned(
        &mut self,
        range: &Range<usize>,
        keeps: Option<Access>,
    ) -> Result<(), Refused> {
        let pinned = self.held_over(range, |kind| {
            matches!(kind, Kind::Pin(needs) if keeps.is_none_or(|keeps| !gives(keeps, needs)))
        });
        if pinned {
            self.waiting = Some(range.clone());
            return Err(Refused::Pinned);
        }
        Ok(())
    }

    fn held(&mut self, ranges: &[Range<usize>], kind: Kind) -> u64 {
        self.next_hold += 1;
        let id = self.next_hold;
        let thread = std::thread::current().id();
        self.pins.extend(ranges.iter().map(|range| Hold {
            id,
            range: range.clone(),
            kind,
            thread,
        }));
        id
    }

    fn claimed_here(&self) -> bool {
        let here = std::thread::current().id();
        self.pins
            .iter()
            .any(|hold| hold.kind == Kind::Claim && hold.thread == here)
    }

    fn pinnable(&self, range: &Range<usize>, access: Access) -> Result<(), Refused> {
        let rows = self.over(range.clone());
        let mut at = range.start;
        for row in &rows {
            if row.range.start != at {
                return Err(Refused::NotReserved);
            }
            let readable = row.state == State::Committed
                && row.access != Access::None
                && row.source != Source::Nothing;
            if !readable || !gives(row.access, access) {
                return Err(Refused::NotCommitted);
            }
            at = row.range.end;
        }
        if at == range.end {
            Ok(())
        } else {
            Err(Refused::NotReserved)
        }
    }
}

pub(super) fn waited_out(
    mut held: MutexGuard<'static, Table>,
    range: &Range<usize>,
) -> MutexGuard<'static, Table> {
    while held.held_over(range, |kind| matches!(kind, Kind::Pin(_))) {
        held = LET_GO.wait(held).unwrap_or_else(|e| e.into_inner());
    }
    held
}

pub fn pin(at: usize, len: usize, access: Access) -> Result<Pin, Refused> {
    let range = pages(at, len)?;
    let (mut held, _inside) = table();
    debug_assert!(
        !held.claimed_here(),
        "a pin asked by a thread that holds a claim: it may wait for its own claim"
    );
    while held.held_over(&range, |kind| kind == Kind::Claim) {
        held = LET_GO.wait(held).unwrap_or_else(|e| e.into_inner());
    }
    held.pinnable(&range, access)?;
    let id = held.held(std::slice::from_ref(&range), Kind::Pin(access));
    Ok(Pin { id, range })
}

pub fn claim(ranges: &[Range<usize>]) -> Claim {
    let (mut held, _inside) = table();
    while ranges.iter().any(|range| held.held_over(range, |_| true)) {
        held = LET_GO.wait(held).unwrap_or_else(|e| e.into_inner());
    }
    let id = held.held(ranges, Kind::Claim);
    Claim { id }
}

fn let_go(id: u64) {
    let (mut held, _inside) = table();
    held.pins.retain(|hold| hold.id != id);
    drop(held);
    LET_GO.notify_all();
}

impl Pin {
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        let_go(self.id);
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let_go(self.id);
    }
}
