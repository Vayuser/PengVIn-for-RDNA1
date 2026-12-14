use std::fmt;

use super::table::bits;
use crate::fault;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unmapped {
    pub at: usize,
}

impl fmt::Display for Unmapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x} is not readable", self.at)
    }
}

impl std::error::Error for Unmapped {}

pub fn read(at: usize, out: &mut [u8]) -> Result<(), Unmapped> {
    if out.is_empty() {
        return Ok(());
    }
    let end = at.checked_add(out.len()).ok_or(Unmapped { at })?;
    if let Some(first) = bits::first_unreadable(at..end) {
        return Err(Unmapped { at: first });
    }
    if fault::read(at, out) {
        Ok(())
    } else {
        Err(Unmapped { at })
    }
}

pub fn read_words(at: usize, out: &mut [u64]) -> Result<(), Unmapped> {
    let len = std::mem::size_of_val(out);
    // SAFETY: `out`'s initialised `u64`s viewed as their `len` bytes, borrowed exclusively for the
    // read; every byte pattern is a valid `u64`, so whatever the read leaves stays valid.
    let bytes = unsafe { std::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u8>(), len) };
    read(at, bytes)
}

pub(crate) fn title(at: usize, len: usize) -> bool {
    bits::all(bits::Bit::Title, at, len)
}

pub fn readable(at: usize, len: usize) -> bool {
    bits::readable(at, len)
}

pub fn shown(at: usize, len: usize) -> bool {
    bits::shown(at, len)
}

pub fn shown_runs() -> Vec<std::ops::Range<usize>> {
    bits::runs(bits::Bit::Shown)
}

pub fn shown_any(at: usize, len: usize) -> bool {
    at.checked_add(len)
        .is_some_and(|end| bits::any(bits::Bit::Shown, at..end))
}
