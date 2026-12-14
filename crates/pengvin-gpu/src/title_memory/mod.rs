use std::fmt;

pub(crate) mod physical;
pub(crate) mod resident;

pub(crate) const WINDOW_BYTES: usize = 1 << 37;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutOfWindow {
    pub start: usize,
    pub len: usize,
    pub limit: usize,
}

impl fmt::Display for OutOfWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "range {:#x}+{:#x} exceeds title memory window ({:#x})",
            self.start, self.len, self.limit
        )
    }
}

impl std::error::Error for OutOfWindow {}

pub(crate) fn in_window(start: usize, len: usize) -> Result<usize, OutOfWindow> {
    start.checked_add(len).filter(|&end| end <= WINDOW_BYTES).ok_or(OutOfWindow {
        start,
        len,
        limit: WINDOW_BYTES,
    })
}
