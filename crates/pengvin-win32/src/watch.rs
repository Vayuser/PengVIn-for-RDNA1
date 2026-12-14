
use std::sync::Once;

use pengvin_linux::mem::dirty::{self, Faults};
use pengvin_linux::mem::{self, PAGE, State};

use crate::winmem::NOTE_WATCHED;

/// If the watch is refused, the reservation is still marked: Windows does not fail the
/// allocation, and [`listed`] then reports its committed pages as written, which is wasteful but
/// true.
pub(crate) fn reserved(base: usize, end: usize) {
    match dirty::watch(base, Faults::Afforded) {
        Ok(()) => {
            let _ = dirty::reset(base, end - base);
        }
        Err(why) => refused(&why),
    }
}

fn refused(why: &dirty::Refusal) {
    static SAID: Once = Once::new();
    SAID.call_once(|| {
        eprintln!("write watch: {why}; every committed page of a watched reservation is listed as written")
    });
}

fn allocation(at: usize, end: usize) -> Option<(usize, usize)> {
    let held = mem::reservation(at)?;
    (held.shell & NOTE_WATCHED != 0 && end <= held.range.end)
        .then_some((held.range.start, held.range.end))
}

pub fn title_watches(at: usize) -> bool {
    mem::reservation(at).is_some_and(|held| held.shell & NOTE_WATCHED != 0)
}

fn pages_of(at: usize, len: usize) -> Option<(usize, usize)> {
    let end = at.checked_add(len)?.checked_next_multiple_of(PAGE)?;
    (len > 0).then_some((at - at % PAGE, end))
}

fn committed_pages(at: usize, end: usize, max: usize) -> Vec<usize> {
    let mut pages = Vec::new();
    let mut from = at;
    while from < end && pages.len() < max {
        let Some(info) = mem::query(from) else {
            break;
        };
        let stop = info.run.end.min(end);
        if info.state == State::Committed {
            let room = max - pages.len();
            pages.extend((from..stop).step_by(PAGE).take(room));
        }
        from = stop;
    }
    pages
}

pub(crate) fn listed(at: usize, len: usize, reset: bool, max: usize) -> Option<Vec<usize>> {
    let (at, end) = pages_of(at, len)?;
    allocation(at, end)?;
    if max == 0 {
        return Some(Vec::new());
    }
    match dirty::written(at, end - at, reset, max) {
        Ok(found) => Some(found.pages),
        Err(why) => {
            refused(&why);
            Some(committed_pages(at, end, max))
        }
    }
}

pub(crate) fn clear(at: usize, len: usize) -> bool {
    let Some((at, end)) = pages_of(at, len) else {
        return false;
    };
    if allocation(at, end).is_none() {
        return false;
    }
    if let Err(why) = dirty::reset(at, end - at) {
        refused(&why);
    }
    true
}
