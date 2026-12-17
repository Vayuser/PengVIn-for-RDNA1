use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::kernel::tests::{FAIL_AFTER_WALK, serial};
use super::*;
use crate::mem::{self, Owner, Place, Released};

const N: usize = 16;

struct Pages(usize);

impl Pages {
    fn new() -> Pages {
        let at = mem::reserve(Place::Anywhere, N * PAGE, 64 << 10, Owner::Title).unwrap();
        mem::commit(at, N * PAGE, Access::ReadWrite).unwrap();
        Pages(at)
    }

    fn watched(faults: Faults) -> Pages {
        let pages = Pages::new();
        watch(pages.0, faults).expect("userfaultfd with asynchronous write protection");
        pages
    }

    fn at(&self, page: usize) -> usize {
        self.0 + page * PAGE
    }

    fn write(&self, pages: &[usize], value: u8) {
        for &p in pages {
            // SAFETY: committed read-write pages of the test.
            unsafe { std::ptr::write_volatile((self.at(p) + 7) as *mut u8, value) };
        }
    }

    fn read(&self, page: usize) -> u8 {
        // SAFETY: committed readable pages of the test.
        unsafe { std::ptr::read_volatile((self.at(page) + 7) as *const u8) }
    }

    fn written(&self, reset: bool) -> Vec<usize> {
        let found = written(self.0, N * PAGE, reset, usize::MAX).unwrap();
        assert_eq!(found.stopped, self.0 + N * PAGE);
        found.pages.iter().map(|p| (p - self.0) / PAGE).collect()
    }

    fn driver_maps(&self, first: usize, n: usize) {
        let (at, len) = (self.at(first), n * PAGE);
        mem::commit(at, len, Access::ReadWrite).unwrap();
        self.driver_mapping(first, n);
        mem::transact(|table| {
            let Some((held, watch)) = table.watched(at) else {
                return;
            };
            for part in arm(at, at + len, watch, Access::ReadWrite) {
                table.watched_by(part, Method::Faults, &held);
            }
        });
    }

    fn driver_mapping(&self, first: usize, n: usize) {
        let flags = libc::MAP_DROPPABLE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: over our own committed pages, nothing refers into them.
        let got =
            unsafe { libc::mmap(self.at(first) as *mut c_void, n * PAGE, prot, flags, -1, 0) };
        assert_eq!(got as usize, self.at(first));
    }

    fn driver_drops(&self, first: usize, n: usize) {
        mem::decommit(self.at(first), n * PAGE).unwrap();
    }

    fn kernel(&self, page: usize) -> String {
        let at = self.at(page);
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        for (range, line) in maps
            .lines()
            .filter_map(|l| Some((l.split_whitespace().next()?, l)))
        {
            let (lo, hi) = range.split_once('-').unwrap();
            let (lo, hi) = (
                usize::from_str_radix(lo, 16).unwrap(),
                usize::from_str_radix(hi, 16).unwrap(),
            );
            if (lo..hi).contains(&at) {
                return line.split_whitespace().nth(1).unwrap()[..3].to_owned();
            }
        }
        panic!("{at:#x} is not mapped")
    }

    fn unregistrable(&self, kind: Unregistrable, first: usize, n: usize) {
        let (at, len) = (self.at(first), n * PAGE);
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        let got = match kind {
            Unregistrable::Droppable => {
                let flags = libc::MAP_DROPPABLE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
                // SAFETY: over our own committed pages, nothing refers into them.
                unsafe { libc::mmap(at as *mut c_void, len, prot, flags, -1, 0) }
            }
            Unregistrable::PacketRing => {
                // Protocol 0: the socket receives nothing, so the kernel never writes the ring.
                // SAFETY: a system call that only returns a descriptor.
                let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW, 0) };
                assert!(
                    fd >= 0,
                    "{kind:?}: no packet socket: {}",
                    std::io::Error::last_os_error()
                );
                // SAFETY: a fresh descriptor, ours alone; the mapping keeps the socket.
                let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
                let ring = libc::tpacket_req {
                    tp_block_size: PAGE as u32,
                    tp_block_nr: n as u32,
                    tp_frame_size: (PAGE / 2) as u32,
                    tp_frame_nr: 2 * n as u32,
                };
                // SAFETY: the option's argument is the struct it names.
                let set = unsafe {
                    libc::setsockopt(
                        fd.as_raw_fd(),
                        libc::SOL_PACKET,
                        libc::PACKET_RX_RING,
                        (&raw const ring).cast(),
                        size_of_val(&ring) as libc::socklen_t,
                    )
                };
                assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
                let flags = libc::MAP_SHARED | libc::MAP_FIXED;
                // SAFETY: as above.
                unsafe { libc::mmap(at as *mut c_void, len, prot, flags, fd.as_raw_fd(), 0) }
            }
        };
        assert_eq!(
            got as usize,
            at,
            "{kind:?}: not made: {}",
            std::io::Error::last_os_error()
        );
        assert_eq!(
            kernel::register(at, len).map_err(|e| e.raw_os_error()),
            Err(Some(libc::EINVAL)),
            "{kind:?}: userfaultfd took the mapping, so it does not stand for the card driver's"
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum Unregistrable {
    Droppable,
    PacketRing,
}

impl Drop for Pages {
    fn drop(&mut self) {
        assert_eq!(mem::release(self.0), Ok(Released::Now));
    }
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection"]
fn anonymous_pages_are_the_kernel_s_and_are_watched_from_their_commit() {
    let _serial = serial();
    let pages = Pages::watched(Faults::NotAfforded);
    assert_eq!(method(pages.at(0)), Some(Method::Kernel));
    assert_eq!(
        pages.written(false),
        (0..N).collect::<Vec<_>>(),
        "committed pages read as written until a reset"
    );
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(pages.written(false), [0usize; 0]);
    pages.write(&[2, 9], 1);
    assert_eq!(pages.written(true), [2, 9]);
    assert_eq!(pages.written(false), [0usize; 0]);
    // A decommit and a commit put fresh pages there: registered in the commit's transaction, they
    // read as written, never as unwritten while unwatched.
    mem::decommit(pages.at(4), 2 * PAGE).unwrap();
    assert_eq!(
        pages.written(false),
        [0usize; 0],
        "decommitted pages listed"
    );
    mem::commit(pages.at(4), 2 * PAGE, Access::ReadWrite).unwrap();
    assert_eq!(pages.written(false), [4, 5]);
    reset(pages.0, N * PAGE).unwrap();
    pages.write(&[5], 2);
    assert_eq!(
        pages.written(false),
        [5],
        "a write to a page committed again"
    );
    reset(pages.0, N * PAGE).unwrap();
    mem::protect(pages.0, N * PAGE, Access::Read).unwrap();
    mem::protect(pages.0, N * PAGE, Access::ReadWrite).unwrap();
    assert_eq!(pages.written(false), [0usize; 0]);
    pages.write(&[0], 3);
    assert_eq!(pages.written(false), [0]);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn the_driver_s_pages_are_watched_through_the_fault_router() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(4, 4);
    assert_eq!(method(pages.at(3)), Some(Method::Kernel));
    assert_eq!(method(pages.at(4)), Some(Method::Faults));
    reset(pages.0, N * PAGE).unwrap();
    pages.driver_drops(6, 2);
    pages.driver_maps(6, 2);
    assert_eq!(pages.written(false), [6, 7], "the driver's fresh pages");
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(pages.written(false), [0usize; 0]);
    assert_eq!(
        pages.kernel(5),
        "r--",
        "a reset left a clean driver page writable"
    );
    pages.write(&[1, 5], 4);
    assert_eq!(
        pages.read(5),
        4,
        "the write through the router did not land"
    );
    assert_eq!(
        pages.kernel(5),
        "rw-",
        "the router did not give write access back"
    );
    assert_eq!(
        pages.kernel(4),
        "r--",
        "the router gave write access to a page not written"
    );
    pages.write(&[5], 5);
    assert_eq!(pages.written(false), [1, 5]);
    assert_eq!(pages.written(true), [1, 5]);
    assert_eq!(pages.kernel(5), "r--");
    assert_eq!(pages.read(5), 5);
    pages.write(&[5], 6);
    assert_eq!(pages.written(false), [5], "a write after the second reset");
    pages.write(&[4, 6, 7], 7);
    let first = written(pages.0, N * PAGE, true, 2).unwrap();
    assert_eq!(first.pages, [pages.at(4), pages.at(5)]);
    assert_eq!(first.stopped, pages.at(6));
    assert_eq!(
        pages.written(false),
        [6, 7],
        "pages past the limit were lost or reset"
    );
    pages.driver_drops(4, 4);
    assert_eq!(pages.written(false), [0usize; 0]);
    assert_eq!(method(pages.at(4)), None);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_protection_change_keeps_write_access_away_from_clean_driver_pages() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 4);
    reset(pages.0, N * PAGE).unwrap();
    pages.write(&[1], 1);
    mem::protect(pages.0, 4 * PAGE, Access::Read).unwrap();
    assert_eq!(
        (pages.kernel(0), pages.kernel(1)),
        ("r--".into(), "r--".into())
    );
    mem::protect(pages.0, 4 * PAGE, Access::ReadWrite).unwrap();
    assert_eq!(pages.kernel(0), "r--", "a clean page was made writable");
    assert_eq!(
        pages.kernel(1),
        "rw-",
        "a written page lost its write access"
    );
    assert_eq!(pages.written(false), [1]);
    pages.write(&[2], 2);
    assert_eq!(pages.written(false), [1, 2]);
    pages.driver_drops(0, 4);
}

fn write_faults(at: usize) -> bool {
    // SAFETY: the child only writes and exits.
    match unsafe { libc::fork() } {
        // SAFETY: in the child only: a faulting write ends just the child, and `_exit` is
        // async-signal-safe after a fork.
        0 => unsafe {
            std::ptr::write_volatile(at as *mut u8, 1);
            libc::_exit(0)
        },
        child => {
            let status = reaped(child);
            if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                return false;
            }
            assert!(
                libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGSEGV,
                "the child ended otherwise: status {status:#x}"
            );
            true
        }
    }
}

fn reaped(child: libc::pid_t) -> i32 {
    assert!(child > 0, "fork: {}", std::io::Error::last_os_error());
    let mut status = 0;
    // SAFETY: our own child and a writable int.
    let waited = unsafe { libc::waitpid(child, &mut status, 0) };
    assert_eq!(waited, child, "{}", std::io::Error::last_os_error());
    status
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_write_the_title_s_protection_forbids_is_not_taken_by_the_router() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 2);
    reset(pages.0, N * PAGE).unwrap();
    assert!(
        !write_faults(pages.at(0)),
        "a write to a watched clean page was not taken"
    );
    mem::protect(pages.0, 2 * PAGE, Access::Read).unwrap();
    assert!(
        write_faults(pages.at(0)),
        "the router took a write the title's protection forbids"
    );
    assert_eq!(pages.written(false), [0usize; 0]);
    pages.driver_drops(0, 2);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_watch_that_cannot_afford_a_fault_per_page_is_refused_over_the_driver_s_pages() {
    let _serial = serial();
    let pages = Pages::new();
    pages.driver_maps(2, 2);
    assert_eq!(
        watch(pages.0, Faults::NotAfforded),
        Err(Refusal::NotAfforded { at: pages.at(2) })
    );
    pages.driver_drops(2, 2);
    watch(pages.0, Faults::NotAfforded).unwrap();
    pages.driver_maps(8, 1);
    assert_eq!(
        written(pages.0, N * PAGE, false, usize::MAX),
        Err(Refusal::NotAfforded { at: pages.at(8) })
    );
    let before = written(pages.0, 8 * PAGE, false, usize::MAX).unwrap();
    assert_eq!(
        before.pages.len(),
        6,
        "the anonymous pages before the driver's are still listed"
    );
    pages.driver_drops(8, 1);
    assert!(written(pages.0, N * PAGE, false, usize::MAX).is_ok());
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection"]
fn a_range_past_the_end_of_a_watched_reservation_is_refused() {
    let _serial = serial();
    let watched = Pages::watched(Faults::Afforded);
    assert_eq!(
        written(watched.0, (N + 1) * PAGE, false, usize::MAX),
        Err(Refusal::NotWatched),
        "a range past the reservation's end"
    );
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_system_call_writing_into_a_reset_driver_page_needs_it_opened_first() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 4);
    reset(pages.0, N * PAGE).unwrap();
    let zero = std::fs::File::open("/dev/zero").unwrap();
    let read_into = |page: usize| {
        // SAFETY: 64 bytes into a committed page of the test.
        unsafe { libc::read(zero.as_raw_fd(), (pages.at(page) + 64) as *mut c_void, 64) }
    };
    assert_eq!(
        read_into(1),
        -1,
        "the kernel wrote into a page without write access"
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EFAULT)
    );
    assert_eq!(pages.written(false), [0usize; 0]);
    let opened = open(pages.at(1), 2 * PAGE);
    assert_eq!((opened.given(), opened.refused()), (2, false));
    assert_eq!(read_into(1), 64);
    assert_eq!(pages.written(false), [1, 2], "opened pages read as written");
    assert_eq!(pages.written(true), [1, 2]);
    assert_eq!(pages.kernel(1), "rw-");
    assert_eq!(read_into(2), 64);
    drop(opened);
    assert_eq!(
        pages.written(true),
        [1, 2],
        "held pages are written until closed"
    );
    assert_eq!(pages.kernel(1), "r--", "a closed page is reset again");
    assert_eq!(pages.written(false), [0usize; 0]);
    // The kernel's own pages need nothing: it sees the write itself.
    let opened = open(pages.at(8), PAGE);
    assert_eq!(opened.given(), 0);
    assert_eq!(read_into(8), 64);
    drop(opened);
    assert_eq!(pages.written(false), [8]);
    pages.driver_drops(0, 4);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_reset_racing_a_system_call_into_opened_driver_pages_never_makes_it_fail() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, N);
    let base = pages.0;
    reset(base, N * PAGE).unwrap();
    let zero = std::fs::File::open("/dev/zero").unwrap();
    // SAFETY: 64 bytes into a committed page of the test.
    let read_into = |at: usize| unsafe { libc::read(zero.as_raw_fd(), at as *mut c_void, 64) };
    for page in 0..N {
        let at = base + page * PAGE + 128;
        let opened = open(at, 64);
        std::thread::scope(|scope| {
            scope.spawn(|| reset(base, N * PAGE).unwrap());
        });
        assert_eq!(read_into(at), 64, "a reset took write access from open page {page}");
        assert!(pages.written(false).contains(&page), "page {page} not listed");
        drop(opened);
    }

    let stop = Arc::new(AtomicBool::new(false));
    let resets = Arc::new(AtomicU64::new(0));
    let lister = {
        let (stop, resets) = (stop.clone(), resets.clone());
        std::thread::spawn(move || {
            let mut listed = vec![false; N];
            while !stop.load(Ordering::Relaxed) {
                for p in written(base, N * PAGE, true, usize::MAX).unwrap().pages {
                    listed[(p - base) / PAGE] = true;
                }
                resets.fetch_add(1, Ordering::Relaxed);
            }
            listed
        })
    };
    let (mut failed, mut calls) = (0, 0);
    let mut wrote = [false; N];
    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while (calls < 1_000 || resets.load(Ordering::Relaxed) < 50) && std::time::Instant::now() < until {
        let page = (calls * 7) % N;
        let at = base + page * PAGE + 128;
        let opened = open(at, 64);
        let n = read_into(at);
        drop(opened);
        calls += 1;
        if n < 0 {
            failed += 1;
        } else {
            wrote[page] = true;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let mut listed = lister.join().unwrap();
    for p in pages.written(true) {
        listed[p] = true;
    }
    assert_eq!(
        failed, 0,
        "a reset took write access away between the open and the system call"
    );
    for page in (0..N).filter(|&p| wrote[p]) {
        assert!(
            listed[page],
            "page {page} was written by a system call and never listed"
        );
    }
    pages.driver_drops(0, N);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection"]
fn a_kernel_walk_that_fails_gives_back_what_it_reset_and_says_why() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    reset(pages.0, N * PAGE).unwrap();
    pages.write(&[1, 5], 1);
    FAIL_AFTER_WALK.store(true, Ordering::Relaxed);
    let failed = written(pages.0, N * PAGE, true, usize::MAX);
    FAIL_AFTER_WALK.store(false, Ordering::Relaxed);
    assert_eq!(failed, Err(Refusal::Kernel(libc::EIO)));
    assert_eq!(
        pages.written(false),
        (0..N).collect::<Vec<_>>(),
        "pages the failed walk reset were lost"
    );
}

fn word_at(base: usize, page: usize, k: usize) -> &'static AtomicU64 {
    // SAFETY: an aligned word of a committed page of the test, only ever used as an atomic.
    unsafe { AtomicU64::from_ptr((base + page * PAGE + 8 * k) as *mut u64) }
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn writers_racing_resets_on_the_driver_s_pages_lose_no_write() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, N);
    let base = pages.0;
    let stop = Arc::new(AtomicBool::new(false));
    let next = Arc::new(AtomicU64::new(1));
    let writers: Vec<_> = (0..4u64)
        .map(|k| {
            let (stop, next) = (stop.clone(), next.clone());
            std::thread::spawn(move || {
                let mut x = k.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
                while !stop.load(Ordering::Relaxed) {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let page = (x % N as u64) as usize;
                    let value = next.fetch_add(1, Ordering::Relaxed);
                    word_at(base, page, k as usize).store(value, Ordering::Relaxed);
                }
            })
        })
        .collect();
    let snapshot = || -> Vec<[u64; 4]> {
        (0..N)
            .map(|p| std::array::from_fn(|k| word_at(base, p, k).load(Ordering::Relaxed)))
            .collect()
    };
    let mut listings: Vec<Vec<usize>> = Vec::new();
    let mut snapshots = vec![snapshot()];
    reset(base, N * PAGE).unwrap();
    let mut changed = 0;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
    let mut stored = next.load(Ordering::Relaxed);
    while (listings.len() < 200 || changed < 200) && std::time::Instant::now() < until {
        while next.load(Ordering::Relaxed) == stored && std::time::Instant::now() < until {
            std::thread::yield_now();
        }
        stored = next.load(Ordering::Relaxed);
        let found = written(base, N * PAGE, true, usize::MAX).unwrap();
        listings.push(found.pages.iter().map(|p| (p - base) / PAGE).collect());
        let now = snapshot();
        let last = snapshots.last().unwrap();
        changed += (0..N).filter(|&p| now[p] != last[p]).count();
        snapshots.push(now);
    }
    stop.store(true, Ordering::Relaxed);
    for w in writers {
        w.join().unwrap();
    }
    listings.push(pages.written(true));
    let mut changes = 0;
    for k in 1..snapshots.len() - 1 {
        for page in 0..N {
            if snapshots[k][page] == snapshots[k + 1][page] {
                continue;
            }
            changes += 1;
            let seen = listings[k].contains(&page) || listings[k + 1].contains(&page);
            assert!(
                seen,
                "page {page} changed between snapshots {k} and {} and no listing has it",
                k + 1
            );
        }
    }
    assert!(
        changes >= 100,
        "the writers hardly wrote: the race was not run"
    );
    pages.driver_drops(0, N);
}

fn listed_and_why(pages: &Pages, page: usize) -> (Written, String) {
    let found = written(pages.0, N * PAGE, false, usize::MAX).unwrap();
    let why = format!(
        "{} pages listed, {} blind, method {:?}, {} resets refused by mprotect",
        found.pages.len(),
        found.blind,
        method(pages.at(page)),
        unprotected()
    );
    (found, why)
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_mapping_userfaultfd_refuses_is_watched_by_faults_whoever_mapped_it() {
    refused_mapping_is_watched_by_faults(Unregistrable::Droppable);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and CAP_NET_RAW for a packet ring"]
fn a_mapping_userfaultfd_refuses_is_watched_by_faults_whoever_mapped_it_through_a_packet_ring() {
    refused_mapping_is_watched_by_faults(Unregistrable::PacketRing);
}

fn refused_mapping_is_watched_by_faults(kind: Unregistrable) {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    reset(pages.0, N * PAGE).unwrap();
    pages.unregistrable(kind, 4, 4);
    assert_eq!(
        pages.written(false),
        [4, 5, 6, 7],
        "{kind:?}: the new mapping does not read as written"
    );
    reset(pages.0, N * PAGE).unwrap();
    let (found, why) = listed_and_why(&pages, 4);
    assert_eq!(
        (found.pages.len(), found.blind),
        (0, 0),
        "{kind:?}: listed after a reset with nothing written: {why}"
    );
    assert_eq!(method(pages.at(4)), Some(Method::Faults), "{kind:?}");
    assert_eq!(method(pages.at(3)), Some(Method::Kernel), "{kind:?}");
    pages.write(&[1, 5], 9);
    assert_eq!(pages.written(false), [1, 5], "{kind:?}: after the writes");
    assert_eq!(
        pages.read(5),
        9,
        "{kind:?}: a write through the router was lost"
    );
    assert_eq!(pages.written(true), [1, 5], "{kind:?}");
    assert_eq!(pages.written(false), [0usize; 0], "{kind:?}: after a reset");
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_watch_begun_over_a_mapping_userfaultfd_refuses_puts_it_under_faults() {
    watch_begun_over_a_refused_mapping(Unregistrable::Droppable);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and CAP_NET_RAW for a packet ring"]
fn a_watch_begun_over_a_mapping_userfaultfd_refuses_puts_it_under_faults_through_a_packet_ring() {
    watch_begun_over_a_refused_mapping(Unregistrable::PacketRing);
}

fn watch_begun_over_a_refused_mapping(kind: Unregistrable) {
    let _serial = serial();
    let pages = Pages::new();
    pages.unregistrable(kind, 4, 4);
    watch(pages.0, Faults::Afforded).unwrap();
    assert_eq!(
        pages.written(false),
        (0..N).collect::<Vec<_>>(),
        "{kind:?}: committed pages read as written until the first reset"
    );
    reset(pages.0, N * PAGE).unwrap();
    let (found, why) = listed_and_why(&pages, 4);
    assert_eq!(
        (found.pages.len(), found.blind),
        (0, 0),
        "{kind:?}: listed after a reset with nothing written: {why}"
    );
    assert_eq!(
        (method(pages.at(4)), method(pages.at(8))),
        (Some(Method::Faults), Some(Method::Kernel)),
        "{kind:?}"
    );
    pages.write(&[6, 9], 3);
    assert_eq!(pages.written(false), [6, 9], "{kind:?}: after the writes");
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_watch_that_cannot_afford_faults_is_refused_over_a_mapping_userfaultfd_refuses() {
    unaffordable_watch_over_a_refused_mapping(Unregistrable::Droppable);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and CAP_NET_RAW for a packet ring"]
fn a_watch_that_cannot_afford_faults_is_refused_over_a_mapping_userfaultfd_refuses_through_a_packet_ring() {
    unaffordable_watch_over_a_refused_mapping(Unregistrable::PacketRing);
}

fn unaffordable_watch_over_a_refused_mapping(kind: Unregistrable) {
    let _serial = serial();
    let pages = Pages::new();
    pages.unregistrable(kind, 4, 4);
    assert_eq!(
        watch(pages.0, Faults::NotAfforded),
        Err(Refusal::NotAfforded { at: pages.at(4) }),
        "{kind:?}: before the watch"
    );
    let pages = Pages::new();
    watch(pages.0, Faults::NotAfforded).unwrap();
    pages.unregistrable(kind, 8, 2);
    assert_eq!(
        written(pages.0, N * PAGE, false, usize::MAX),
        Err(Refusal::NotAfforded { at: pages.at(8) }),
        "{kind:?}: after the watch"
    );
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_reset_between_the_driver_s_record_and_its_mapping_loses_no_write() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(4, 4);
    reset(pages.0, N * PAGE).unwrap();
    pages.driver_mapping(4, 4);
    remapped(pages.at(4), 4 * PAGE);
    pages.write(&[5], 1);
    assert_eq!(
        pages.written(false),
        [4, 5, 6, 7],
        "the driver's mapping, made after a reset that followed its record, is not read as written"
    );
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(pages.kernel(6), "r--", "a reset left a clean page writable");
    pages.write(&[6], 2);
    assert_eq!(pages.written(false), [6]);
    pages.driver_drops(4, 4);
    pages.unregistrable(Unregistrable::Droppable, 8, 2);
    assert_eq!(pages.written(true), [8, 9]);
    assert_eq!(method(pages.at(8)), Some(Method::Faults));
    pages.unregistrable(Unregistrable::Droppable, 8, 2);
    remapped(pages.at(8), 2 * PAGE);
    pages.write(&[9], 3);
    assert_eq!(
        pages.written(false),
        [8, 9],
        "a mapping put again is not read as written"
    );
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn guarded_write_marks_fault_watched_page_dirty() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 4);
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(pages.written(false), [0usize; 0]);
    assert_eq!(pages.kernel(2), "r--");

    let payload = [0xde, 0xad, 0xbe, 0xef];
    // SAFETY: the test's title reservation, which `Place::Anywhere` puts outside `SPACE` (so
    // `title::write` would refuse it); no reference of ours reaches its pages.
    let write = |at, bytes: &[u8]| unsafe { crate::title::write_unchecked(at, bytes) }.is_ok();
    assert!(write(pages.at(2) + 12, &payload));
    let mut readback = [0u8; 4];
    mem::read(pages.at(2) + 12, &mut readback).unwrap();
    assert_eq!(readback, payload);
    assert_eq!(pages.written(false), [2], "fault-watched page must read as dirty");

    pages.driver_drops(3, 1);
    assert!(!write(pages.at(3), &payload));
}
