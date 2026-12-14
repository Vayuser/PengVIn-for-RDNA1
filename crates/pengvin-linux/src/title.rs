//! The title's memory by address: reads that are safe for any address, and writes that are safe
//! because they reach only pages the table says are the title's.
//! Signal-safe: every function here is lock-free and allocates nothing (the title bit is one
//! atomic load per 64 pages, the copies are the guarded asm), so a signal handler may call them.

use std::fmt;

pub use crate::mem::{Unmapped, read as read_into};
use crate::{fault, mem};

/// A type every bit pattern of its size is a valid value of: no padding, no pointers or
/// references, no `bool`, `char` or enum. What may be read from, or written to, title memory.
///
/// # Safety
/// Every byte of a value is initialised (no padding), and any bytes of the type's size are a
/// valid value.
pub unsafe trait Bits: Copy + 'static {
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: `Bits` has no padding, so all `size_of::<Self>()` bytes of `self` are
        // initialised, and they are borrowed as long as `self` is.
        unsafe { std::slice::from_raw_parts((self as *const Self).cast(), size_of::<Self>()) }
    }

    fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `as_bytes`, borrowed exclusively; any bytes written through it leave a
        // valid value, since every bit pattern of a `Bits` type is one.
        unsafe { std::slice::from_raw_parts_mut((self as *mut Self).cast(), size_of::<Self>()) }
    }
}

macro_rules! numbers_are_bits {
    ($($t:ty),*) => {
        // SAFETY: primitive numbers: no padding, every bit pattern a value.
        $(unsafe impl Bits for $t {})*
    };
}
numbers_are_bits!(
    u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, f32, f64
);

// SAFETY: an array has no padding between elements of a type without any, and each element may
// be any bits.
unsafe impl<T: Bits, const N: usize> Bits for [T; N] {}

pub fn read<T: Bits>(at: usize) -> Option<T> {
    // SAFETY: all-zero bytes are a valid `T`, as every bit pattern is.
    let mut value: T = unsafe { std::mem::zeroed() };
    read_into(at, value.as_bytes_mut()).ok()?;
    Some(value)
}

/// A write [`write`] or [`write_bytes`] refused: some page of the range is not the title's, or a
/// page could not be written (unmapped or read-only since).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused {
    pub at: usize,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x} is not the title's writable memory", self.at)
    }
}

impl std::error::Error for Refused {}

pub fn write<T: Bits>(at: usize, value: T) -> Result<(), Refused> {
    write_bytes(at, value.as_bytes())
}

pub fn write_bytes(at: usize, bytes: &[u8]) -> Result<(), Refused> {
    if bytes.is_empty() {
        return Ok(());
    }
    if !mem::title(at, bytes.len()) {
        return Err(Refused { at });
    }
    // SAFETY: every page of the range is the title's, where no Rust object lives.
    unsafe { write_unchecked(at, bytes) }
}

/// Writes `bytes` at `at` through the guard, with no check of who owns the pages: refused only
/// where a page is unmapped or read-only. A write into a page watched for writes marks it dirty.
///
/// # Safety
/// `at..at + bytes.len()` holds no Rust object and no bytes a live reference covers: the title's
/// memory outside [`mem::SPACE`] (its heap, its stacks), or pages no reference of ours reaches.
pub unsafe fn write_unchecked(at: usize, bytes: &[u8]) -> Result<(), Refused> {
    // SAFETY: the caller's contract is `fault::write`'s.
    if unsafe { fault::write(at, bytes) } {
        Ok(())
    } else {
        Err(Refused { at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{Access, Owner, PAGE, Place, Released, SPACE};

    /// A reservation of `owner` in the low part of the space, below where the table's own tests
    /// place theirs.
    fn reserve(len: usize, owner: Owner) -> usize {
        let place = Place::Within {
            lowest: SPACE.start,
            highest: 1 << 36,
        };
        mem::reserve(place, len, 64 << 10, owner).unwrap()
    }

    #[test]
    fn a_rust_address_is_refused() {
        let local = 7u64;
        let boxed = Box::new(9u64);
        assert!(write(&raw const local as usize, 1u64).is_err());
        assert!(write(&raw const *boxed as usize, 1u64).is_err());
        assert_eq!((local, *boxed), (7, 9), "nothing written");

        let ours = reserve(PAGE, Owner::Ours);
        mem::commit(ours, PAGE, Access::ReadWrite).unwrap();
        assert!(read::<u64>(ours).is_some(), "readable");
        assert_eq!(write(ours, 1u64), Err(Refused { at: ours }));
        assert_eq!(read::<u64>(ours), Some(0), "nothing written");
        assert_eq!(mem::release(ours), Ok(Released::Now));
    }

    #[test]
    fn a_title_page_is_written_and_reads_back() {
        let at = reserve(PAGE, Owner::Title);
        mem::commit(at, PAGE, Access::ReadWrite).unwrap();
        write(at + 3, [1u32, 2, 3]).unwrap();
        assert_eq!(read::<[u32; 3]>(at + 3), Some([1, 2, 3]));
        write_bytes(at + PAGE - 2, b"ok").unwrap();
        assert_eq!(read::<[u8; 2]>(at + PAGE - 2), Some(*b"ok"));
        assert_eq!(
            write_bytes(at + PAGE - 1, b"ok"),
            Err(Refused { at: at + PAGE - 1 })
        );
        assert_eq!(mem::release(at), Ok(Released::Now));
    }

    #[test]
    fn a_range_over_title_and_other_pages_is_refused() {
        let at = reserve(2 * PAGE, Owner::Title);
        mem::commit(at, PAGE, Access::ReadWrite).unwrap();
        assert!(
            write(at + PAGE - 4, 0u64).is_err(),
            "the second page is not committed"
        );
        mem::commit(at + PAGE, PAGE, Access::Read).unwrap();
        assert!(
            write(at + PAGE - 4, 0u64).is_err(),
            "the second page is read-only"
        );
        assert_eq!(read::<u64>(at + PAGE - 4), Some(0), "nothing written");
        mem::protect(at + PAGE, PAGE, Access::ReadWrite).unwrap();
        write(at + PAGE - 4, u64::MAX).unwrap();
        assert_eq!(mem::release(at), Ok(Released::Now));
    }

    #[test]
    fn the_title_bit_follows_commit_protect_decommit_and_release() {
        let at = reserve(2 * PAGE, Owner::Image);
        assert!(!mem::title(at, PAGE));
        mem::commit(at, 2 * PAGE, Access::ReadWrite).unwrap();
        assert!(mem::title(at, 2 * PAGE));
        mem::protect(at, PAGE, Access::None).unwrap();
        assert!(!mem::title(at, PAGE) && mem::title(at + PAGE, PAGE));
        mem::protect(at, PAGE, Access::Read).unwrap();
        assert!(mem::title(at, 2 * PAGE));
        mem::decommit(at + PAGE, PAGE).unwrap();
        assert!(mem::title(at, PAGE) && !mem::title(at + PAGE, PAGE));
        assert_eq!(mem::release(at), Ok(Released::Now));
        assert!(!mem::title(at, PAGE));
    }

    #[test]
    fn an_unmapped_address_reads_as_none() {
        assert_eq!(
            read::<u8>(PAGE),
            None,
            "below vm.mmap_min_addr: never mapped"
        );
        let at = reserve(PAGE, Owner::Title);
        assert_eq!(read::<u32>(at), None, "reserved, not committed");
        assert_eq!(mem::release(at), Ok(Released::Now));
    }
}
