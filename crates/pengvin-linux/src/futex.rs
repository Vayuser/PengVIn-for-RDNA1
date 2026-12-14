
use std::ptr;
use std::sync::atomic::AtomicU32;

const FUTEX_WAIT_BITSET_PRIVATE: libc::c_int = libc::FUTEX_WAIT_BITSET | libc::FUTEX_PRIVATE_FLAG;
const FUTEX_WAKE_PRIVATE: libc::c_int = libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG;
const FUTEX_BITSET_MATCH_ANY: u32 = u32::MAX;

const SYS_FUTEX_WAITV: libc::c_long = 449;
const FUTEX_32: u32 = 2;
const FUTEX_WAITV_FLAGS: u32 = FUTEX_32 | libc::FUTEX_PRIVATE_FLAG as u32;

pub(crate) const MAX_WORDS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Woke {
    Again,
    TimedOut,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Waitv {
    val: u64,
    uaddr: u64,
    flags: u32,
    reserved: u32,
}

const NO_WAITER: Waitv = Waitv {
    val: 0,
    uaddr: 0,
    flags: 0,
    reserved: 0,
};

fn errno() -> libc::c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn result(rc: libc::c_long) -> Woke {
    if rc < 0 && errno() == libc::ETIMEDOUT {
        Woke::TimedOut
    } else {
        Woke::Again
    }
}

pub(crate) fn wait(word: &AtomicU32, expected: u32, deadline: Option<&libc::timespec>) -> Woke {
    let timeout = deadline.map_or(ptr::null(), |d| d as *const libc::timespec);
    // SAFETY: `word` is a live aligned u32; `timeout` is null or a valid absolute timespec.
    result(unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            FUTEX_WAIT_BITSET_PRIVATE,
            expected,
            timeout,
            ptr::null::<u32>(),
            FUTEX_BITSET_MATCH_ANY,
        )
    })
}

pub(crate) fn wait_any<'a>(
    count: usize,
    word: impl Fn(usize) -> (&'a AtomicU32, u32),
    deadline: Option<&libc::timespec>,
) -> Woke {
    let count = count.min(MAX_WORDS);
    let mut waiters = [NO_WAITER; MAX_WORDS];
    for (i, slot) in waiters[..count].iter_mut().enumerate() {
        let (at, seen) = word(i);
        *slot = Waitv {
            val: u64::from(seen),
            uaddr: at.as_ptr() as u64,
            flags: FUTEX_WAITV_FLAGS,
            reserved: 0,
        };
    }
    let timeout = deadline.map_or(ptr::null(), |d| d as *const libc::timespec);
    // SAFETY: every `uaddr` is a live aligned u32 borrowed for the call; `timeout` is null or a
    // valid absolute timespec on `CLOCK_MONOTONIC`.
    result(unsafe {
        libc::syscall(
            SYS_FUTEX_WAITV,
            waiters.as_ptr(),
            count as u32,
            0u32,
            timeout,
            libc::CLOCK_MONOTONIC,
        )
    })
}

pub(crate) fn wake(word: &AtomicU32, n: u32) -> u32 {
    // SAFETY: `word` is a live aligned u32.
    let woke = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            FUTEX_WAKE_PRIVATE,
            n.min(i32::MAX as u32) as i32,
            ptr::null::<libc::timespec>(),
            ptr::null::<u32>(),
            0u32,
        )
    };
    u32::try_from(woke).unwrap_or(0)
}

/// Whether this kernel has `futex_waitv` (Linux 5.16), asked with no words: a kernel that has it
/// refuses that as invalid, one that does not as unknown.
pub(crate) fn has_waitv() -> bool {
    // SAFETY: no words and no timeout: nothing is read or written.
    let rc = unsafe {
        libc::syscall(
            SYS_FUTEX_WAITV,
            ptr::null::<Waitv>(),
            0u32,
            0u32,
            ptr::null::<libc::timespec>(),
            libc::CLOCK_MONOTONIC,
        )
    };
    !(rc < 0 && errno() == libc::ENOSYS)
}
