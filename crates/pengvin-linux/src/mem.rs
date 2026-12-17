
use std::fmt;
use std::io;
use std::ops::Range;
use std::ptr::NonNull;

pub mod dirty;
mod mapping;
mod read;
mod table;

pub use mapping::Mapping;
pub(crate) use read::title;
pub use read::{Unmapped, read, read_words, readable, shown, shown_any, shown_runs};
pub use table::{
    Access, Anonymous, Claim, Info, Kind, Owner, PAGE, Pages, Pin, Place, Refused, Released, Reservation, Row,
    SPACE, Source, State, Store, Table, claim, close, commit, decommit, hold,
    holds, map, map_unpublished, next_reservation, page_back, page_gone, pin, protect,
    publish, query, ram, release, reservation, reserve, rows, showing, shown_bytes, store,
    transact, unmap, window,
};

pub use crate::sys::page_size;

fn protections(pages: &Range<usize>) -> io::Result<Vec<(Range<usize>, i32)>> {
    let maps = std::fs::read_to_string("/proc/self/maps")?;
    let mut out = Vec::new();
    let mut at = pages.start;
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let (Some(span), Some(perms)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Some((lo, hi)) = span.split_once('-') else {
            continue;
        };
        let (Ok(lo), Ok(hi)) = (usize::from_str_radix(lo, 16), usize::from_str_radix(hi, 16))
        else {
            continue;
        };
        if hi <= at || lo >= pages.end {
            continue;
        }
        if lo > at {
            break;
        }
        let bytes = perms.as_bytes();
        let prot = [
            (b'r', libc::PROT_READ),
            (b'w', libc::PROT_WRITE),
            (b'x', libc::PROT_EXEC),
        ]
        .iter()
        .enumerate()
        .filter(|&(i, &(c, _))| bytes.get(i) == Some(&c))
        .fold(libc::PROT_NONE, |p, (_, &(_, bit))| p | bit);
        let end = hi.min(pages.end);
        out.push((at..end, prot));
        at = end;
        if at == pages.end {
            return Ok(out);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{at:#x} is not mapped"),
    ))
}

fn set_protection(range: &Range<usize>, prot: i32) -> io::Result<()> {
    // SAFETY: `range` is page-aligned and mapped (from `/proc/self/maps`); changing protection
    // makes no reference invalid.
    if unsafe { libc::mprotect(range.start as *mut libc::c_void, range.len(), prot) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub type Left = Vec<(Range<usize>, i32)>;

pub fn reprotect(parts: &[(Range<usize>, i32)]) -> Result<(), (io::Error, Left)> {
    let mut first = None;
    let mut refused = Vec::new();
    for (range, prot) in parts {
        if let Err(error) = set_protection(range, *prot) {
            first.get_or_insert(error);
            refused.push((range.clone(), *prot));
        }
    }
    first.map_or(Ok(()), |error| Err((error, refused)))
}

#[derive(Debug)]
pub struct PatchError {
    pub source: io::Error,
    pub written: bool,
    pub left: Left,
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.source)?;
        if self.written {
            f.write_str(", after the bytes went in")?;
        }
        for (range, _) in &self.left {
            write!(f, "; {:#x}..{:#x} left writable", range.start, range.end)?;
        }
        Ok(())
    }
}

impl std::error::Error for PatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// # Safety
/// No other reference to those bytes may be in use while `f` runs, other than the code that
/// executes from them; what `f` writes is what the program will find there.
pub unsafe fn patch<R>(at: usize, len: usize, f: impl FnOnce(&mut [u8]) -> R) -> io::Result<R> {
    // SAFETY: as this function's contract.
    unsafe { patch_reporting(at, len, f) }.map_err(|error| error.source)
}

/// # Safety
/// As [`patch`].
pub unsafe fn patch_reporting<R>(
    at: usize,
    len: usize,
    f: impl FnOnce(&mut [u8]) -> R,
) -> Result<R, PatchError> {
    let refused = |source| PatchError {
        source,
        written: false,
        left: Vec::new(),
    };
    if len == 0 {
        // SAFETY: an empty slice at any non-null address.
        return Ok(f(unsafe {
            std::slice::from_raw_parts_mut(std::ptr::NonNull::dangling().as_ptr(), 0)
        }));
    }
    let page = page_size();
    let end = at
        .checked_add(len)
        .ok_or_else(|| refused(io::Error::from(io::ErrorKind::InvalidInput)))?;
    let pages = (at & !(page - 1))..end.div_ceil(page) * page;
    let before = protections(&pages).map_err(refused)?;
    let writable = before
        .iter()
        .map(|(_, p)| p | libc::PROT_READ | libc::PROT_WRITE)
        .fold(0, |a, p| a | p);
    if let Err(source) = set_protection(&pages, writable) {
        let left = reprotect(&before)
            .err()
            .map(|(_, left)| left)
            .unwrap_or_default();
        return Err(PatchError {
            source,
            written: false,
            left,
        });
    }
    // SAFETY: the range is mapped and now readable and writable; the caller owns its bytes.
    let out = f(unsafe { std::slice::from_raw_parts_mut(at as *mut u8, len) });
    reprotect(&before).map_err(|(source, left)| PatchError {
        source,
        written: true,
        left,
    })?;
    Ok(out)
}

pub fn code(bytes: &[u8]) -> io::Result<NonNull<u8>> {
    code_with_data(bytes, 0).map(|(code, _)| code)
}

pub fn code_with_data(bytes: &[u8], data: usize) -> io::Result<(NonNull<u8>, NonNull<u8>)> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    if bytes.is_empty() {
        return Err(invalid());
    }
    let page = page_size();
    let code_len = bytes.len().next_multiple_of(page);
    let total = code_len
        .checked_add(data.next_multiple_of(page))
        .ok_or_else(invalid)?;
    let mut mapping = Mapping::anonymous(total, Access::ReadWrite)?;
    mapping.as_mut_slice().ok_or_else(invalid)?[..bytes.len()].copy_from_slice(bytes);
    mapping.protect(0..code_len, Access::ReadExecute)?;
    // The code lives for the process: never unmapped.
    let code = std::mem::ManuallyDrop::new(mapping).addr();
    Ok((
        NonNull::new(code as *mut u8).ok_or_else(invalid)?,
        NonNull::new((code + code_len) as *mut u8).ok_or_else(invalid)?,
    ))
}

const REACH: usize = 1 << 31;

const NEAR_ALIGN: usize = 64 << 10;

pub fn near(range: Range<usize>, len: usize) -> io::Result<NonNull<u8>> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let len = len
        .checked_next_multiple_of(PAGE)
        .filter(|&len| len > 0 && range.start <= range.end)
        .ok_or_else(invalid)?;
    let lowest = range.end.saturating_sub(REACH).max(NEAR_ALIGN);
    let highest = range.start.checked_add(REACH).ok_or_else(invalid)?;
    let refused = |refused: Refused| io::Error::from_raw_os_error(refused.errno());
    let base = reserve(
        Place::Within { lowest, highest },
        len,
        NEAR_ALIGN,
        Owner::Ours,
    )
    .map_err(refused)?;
    if let Err(error) = commit(base, len, Access::ReadWrite) {
        let _ = release(base);
        return Err(refused(error));
    }
    NonNull::new(base as *mut u8).ok_or_else(invalid)
}

/// Closes `len` bytes of a [`near`] mapping from `at` (whole pages) as code: read and execute from
/// here on, and written again only through [`patch`].
pub fn seal(at: NonNull<u8>, len: usize) -> io::Result<()> {
    protect(at.as_ptr() as usize, len, Access::ReadExecute)
        .map(|_| ())
        .map_err(|refused| io::Error::from_raw_os_error(refused.errno()))
}

/// Gives a [`near`] mapping back, for one whose code was never built or that nothing jumps to any
/// more. Nothing may refer to it.
pub fn unmap_near(at: NonNull<u8>) {
    let _ = release(at.as_ptr() as usize);
}

#[cfg(test)]
#[path = "../../../tests/write_probe.rs"]
mod write_probe;

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pages: usize, access: Access) -> Mapping {
        Mapping::anonymous(pages * page_size(), access).unwrap()
    }

    #[test]
    fn a_read_only_span_across_two_protections_is_written_and_both_come_back() {
        let page = page_size();
        let mapping = map(2, Access::Read);
        let at = mapping.addr();
        set_protection(
            &(at + page..at + 2 * page),
            libc::PROT_READ | libc::PROT_EXEC,
        )
        .unwrap();
        // SAFETY: the mapping is ours and nothing else reads it.
        let n = unsafe {
            patch(at + page - 2, 4, |b| {
                b.copy_from_slice(&[1, 2, 3, 4]);
                b.len()
            })
        }
        .unwrap();
        assert_eq!(n, 4);
        let mut back = [0; 4];
        assert!(crate::fault::read(at + page - 2, &mut back));
        assert_eq!(back, [1, 2, 3, 4]);
        let prots = protections(&(at..at + 2 * page)).unwrap();
        assert_eq!(
            prots,
            vec![
                (at..at + page, libc::PROT_READ),
                (at + page..at + 2 * page, libc::PROT_READ | libc::PROT_EXEC)
            ]
        );
    }

    fn never_writable(at: usize) {
        use std::os::fd::AsRawFd;
        let exe = std::fs::File::open("/proc/self/exe").unwrap();
        // SAFETY: over a page of ours that nothing else refers to.
        let got = unsafe {
            libc::mmap(
                at as *mut libc::c_void,
                page_size(),
                libc::PROT_READ,
                libc::MAP_SHARED | libc::MAP_FIXED,
                exe.as_raw_fd(),
                0,
            )
        };
        assert_eq!(got as usize, at);
    }

    #[test]
    fn a_range_whose_second_mapping_refuses_to_open_leaves_the_first_as_it_was() {
        let page = page_size();
        let mapping = map(2, Access::ReadExecute);
        let at = mapping.addr();
        never_writable(at + page);
        let mut called = false;
        // SAFETY: the mapping is ours; `patch` must refuse before `f` runs.
        let r = unsafe { patch_reporting(at + page - 2, 4, |_| called = true) };
        let error = r.unwrap_err();
        assert_eq!(error.source.raw_os_error(), Some(libc::EACCES));
        assert!(!called);
        assert!(!error.written, "nothing went in");
        assert_eq!(error.left, vec![], "nothing left writable");
        assert_eq!(
            protections(&(at..at + 2 * page)).unwrap(),
            vec![
                (at..at + page, libc::PROT_READ | libc::PROT_EXEC),
                (at + page..at + 2 * page, libc::PROT_READ)
            ]
        );
    }

    #[test]
    fn a_protection_that_cannot_be_put_back_leaves_no_other_part_writable() {
        let page = page_size();
        let mapping = map(3, Access::Read);
        let at = mapping.addr();
        set_protection(
            &(at + page..at + 2 * page),
            libc::PROT_READ | libc::PROT_WRITE,
        )
        .unwrap();
        // SAFETY: the mapping is ours and nothing else reads it.
        let r = unsafe {
            patch_reporting(at + page - 1, page + 2, |b| {
                b.fill(7);
                // While the bytes are in, the middle page becomes one that is never writable: its
                // read and write cannot be put back.
                never_writable(at + page);
            })
        };
        let error = r.unwrap_err();
        assert_eq!(error.source.raw_os_error(), Some(libc::EACCES));
        assert!(error.written, "the bytes went in");
        let middle = (at + page..at + 2 * page, libc::PROT_READ | libc::PROT_WRITE);
        assert_eq!(error.left, vec![middle.clone()]);
        let left = format!("{:#x}..{:#x}", at + page, at + 2 * page);
        assert!(error.to_string().contains(&left), "{error}");
        let (again, refused) = reprotect(&error.left).unwrap_err();
        assert_eq!(
            (again.raw_os_error(), refused),
            (Some(libc::EACCES), vec![middle])
        );
        for part in [at..at + page, at + 2 * page..at + 3 * page] {
            assert_eq!(
                protections(&part).unwrap(),
                vec![(part.clone(), libc::PROT_READ)],
                "{part:x?}"
            );
        }
    }

    #[test]
    fn an_unmapped_address_is_refused_and_nothing_is_called() {
        // The first pages are below `vm.mmap_min_addr`: never mapped, whatever other tests map.
        let at = page_size();
        let mut called = false;
        // SAFETY: the range is not mapped; `patch` must refuse before touching it.
        let r = unsafe { patch(at, 8, |_| called = true) };
        assert!(r.is_err());
        assert!(!called);
    }

    #[test]
    fn code_is_read_and_execute_and_never_writable_and_its_data_page_is_zeroed_read_write() {
        let page = page_size();
        let (code, data) = code_with_data(&[0xc3, 0x90], 10).unwrap();
        let (code, data) = (code.as_ptr() as usize, data.as_ptr() as usize);
        assert_eq!(data, code + page, "the data follows the code's page");
        assert_eq!(
            protections(&(code..data + page)).unwrap(),
            vec![
                (code..data, libc::PROT_READ | libc::PROT_EXEC),
                (data..data + page, libc::PROT_READ | libc::PROT_WRITE)
            ]
        );
        // SAFETY: both pages are ours: the code's bytes were written before it was sealed, the data
        // page is writable.
        unsafe {
            assert_eq!(
                std::slice::from_raw_parts(code as *const u8, 3),
                [0xc3, 0x90, 0]
            );
            assert_eq!(std::slice::from_raw_parts(data as *const u8, 10), [0; 10]);
            (data as *mut u8).write(7);
            assert_eq!((data as *const u8).read(), 7);
        }
    }

    #[test]
    fn code_without_data_is_sealed_pages_and_empty_code_is_refused() {
        let page = page_size();
        let one = super::code(&[0xc3; 3]).unwrap().as_ptr() as usize;
        assert_eq!(
            protections(&(one..one + page)).unwrap(),
            vec![(one..one + page, libc::PROT_READ | libc::PROT_EXEC)]
        );
        let two = super::code(&vec![0x90; page + 1]).unwrap().as_ptr() as usize;
        assert_eq!(
            protections(&(two..two + 2 * page)).unwrap(),
            vec![(two..two + 2 * page, libc::PROT_READ | libc::PROT_EXEC)]
        );
        assert_eq!(
            super::code(&[]).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    #[test]
    fn near_is_within_reach_of_the_whole_range_writable_first_and_sealed_never_both() {
        let page = page_size();
        let image = map(16, Access::Read);
        let range = image.addr()..image.addr() + 16 * page;
        let got = near(range.clone(), 2 * page + 1).unwrap();
        let at = got.as_ptr() as usize;
        let end = at + 3 * page;
        assert_eq!(at % NEAR_ALIGN, 0);
        assert!(i32::try_from(at as i64 - range.end as i64).is_ok());
        assert!(i32::try_from(end as i64 - 1 - range.start as i64).is_ok());
        assert!(
            end <= range.start || at >= range.end,
            "not over the range itself"
        );
        assert_eq!(
            protections(&(at..end)).unwrap(),
            vec![(at..end, libc::PROT_READ | libc::PROT_WRITE)]
        );
        let row = query(at).expect("a row of the table");
        assert_eq!(row.reservation.range, at..end);
        assert_eq!(row.reservation.owner, Owner::Ours);
        // SAFETY: the mapping is ours, zeroed and writable.
        unsafe {
            assert_eq!(
                std::slice::from_raw_parts(at as *const u8, 3 * page),
                vec![0; 3 * page]
            );
            got.as_ptr().write(0xc3);
        }
        seal(got, 2 * page).unwrap();
        assert_eq!(
            protections(&(at..end)).unwrap(),
            vec![
                (at..at + 2 * page, libc::PROT_READ | libc::PROT_EXEC),
                (at + 2 * page..end, libc::PROT_READ | libc::PROT_WRITE)
            ]
        );
        // SAFETY: sealed code of ours, a lone `ret`.
        unsafe { std::mem::transmute::<*mut u8, extern "C" fn()>(got.as_ptr())() };
        let other = near(range.clone(), 1).unwrap();
        assert_ne!(other, got);
        unmap_near(other);
        assert!(query(other.as_ptr() as usize).is_none(), "given back");
        assert_eq!(
            near(range, 0).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn near_refuses_a_range_nothing_reaches() {
        let error = near((1 << 32)..(6 << 32), 1).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOMEM));
    }
}
