use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Owner, PAGE, SPACE};

const WORDS: usize = SPACE.end / PAGE / 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bit {
    Readable,
    Shown,
    Title,
}

static BITS: [[AtomicU64; WORDS]; 3] = [const { [const { AtomicU64::new(0) }; WORDS] }; 3];

fn map(bit: Bit) -> &'static [AtomicU64; WORDS] {
    &BITS[bit as usize]
}

fn words(range: Range<usize>) -> impl Iterator<Item = (usize, u64)> {
    let (first, end) = (range.start / PAGE, range.end.div_ceil(PAGE));
    (first / 64..end.div_ceil(64)).map(move |i| {
        let lo = first.saturating_sub(i * 64);
        let hi = (end - i * 64).min(64);
        (i, (u64::MAX << lo) & (u64::MAX >> (64 - hi)))
    })
}

fn inside(range: &Range<usize>) -> Range<usize> {
    range.start.max(SPACE.start)..range.end.min(SPACE.end)
}

fn set(bit: Bit, range: Range<usize>, on: bool) {
    let range = inside(&range);
    if range.is_empty() {
        return;
    }
    let map = map(bit);
    for (i, mask) in words(range) {
        if on {
            map[i].fetch_or(mask, Ordering::Release);
        } else {
            map[i].fetch_and(!mask, Ordering::Release);
        }
    }
}

pub(super) fn unreadable(range: Range<usize>) {
    set(Bit::Readable, range.clone(), false);
    set(Bit::Title, range, false);
}

pub(super) fn gone(range: Range<usize>) {
    unreadable(range.clone());
    set(Bit::Shown, range, false);
}

pub(super) fn shown_on(range: Range<usize>) {
    set(Bit::Shown, range, true);
}

pub(super) fn row(range: Range<usize>, readable: bool, shown: bool, owner: Owner) {
    set(Bit::Readable, range.clone(), readable);
    set(Bit::Title, range.clone(), readable && owner != Owner::Ours);
    set(Bit::Shown, range, shown);
}

pub fn first_without(bit: Bit, range: Range<usize>) -> Option<usize> {
    let inside = inside(&range);
    if inside.is_empty() {
        return None;
    }
    let map = map(bit);
    words(inside.clone()).find_map(|(i, mask)| {
        let missing = mask & !map[i].load(Ordering::Acquire);
        (missing != 0)
            .then(|| ((i * 64 + missing.trailing_zeros() as usize) * PAGE).max(inside.start))
    })
}

pub fn any(bit: Bit, range: Range<usize>) -> bool {
    let inside = inside(&range);
    !inside.is_empty()
        && words(inside).any(|(i, mask)| map(bit)[i].load(Ordering::Acquire) & mask != 0)
}

pub fn all(bit: Bit, at: usize, len: usize) -> bool {
    let Some(end) = at.checked_add(len).filter(|_| len > 0) else {
        return false;
    };
    at >= SPACE.start && end <= SPACE.end && first_without(bit, at..end).is_none()
}

pub fn runs(bit: Bit) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (w, word) in map(bit).iter().enumerate() {
        let mut bits = word.load(Ordering::Acquire);
        while bits != 0 {
            let lo = bits.trailing_zeros() as usize;
            let len = (bits >> lo).trailing_ones() as usize;
            let (start, end) = ((w * 64 + lo) * PAGE, (w * 64 + lo + len) * PAGE);
            match runs.last_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => runs.push(start..end),
            }
            bits = if lo + len == 64 {
                0
            } else {
                bits & !(((1u64 << len) - 1) << lo)
            };
        }
    }
    runs
}

pub fn first_unreadable(range: Range<usize>) -> Option<usize> {
    first_without(Bit::Readable, range)
}

pub fn readable(at: usize, len: usize) -> bool {
    all(Bit::Readable, at, len)
}

pub fn shown(at: usize, len: usize) -> bool {
    all(Bit::Shown, at, len)
}
