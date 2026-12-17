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
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn every_watch_reports_the_pages_written_since_the_reset() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Every);
    assert_eq!(method(pages.at(0)), Some(Method::Kernel));
    assert_eq!(
        pages.written(false),
        (0..N).collect::<Vec<_>>(),
        "committed pages read as written until a reset"
    );
    reset(pages.0, N * PAGE).unwrap();
    assert!(
        !maybe_written(pages.0, N * PAGE),
        "pages read written after the reset"
    );

    let faults = faults_taken();
    pages.write(&[2, 5, 9], 1);
    assert_eq!(pages.written(true), [2, 5, 9]);
    assert_eq!(
        faults_taken() - faults,
        3,
        "a page written after a reset does not fault"
    );
    assert!(
        !maybe_written(pages.0, N * PAGE),
        "pages read written after the listing reset"
    );

    pages.write(&[5], 2);
    assert!(maybe_written(pages.0, N * PAGE));
    assert_eq!(
        pages.written(true),
        [5],
        "a write after the reset was missed"
    );
    assert!(!maybe_written(pages.0, N * PAGE));

    // A system call writing into a reset page is refused until the page is opened.
    let zero = std::fs::File::open("/dev/zero").unwrap();
    let read_into = |page: usize| {
        // SAFETY: 64 bytes into a committed page of the test.
        unsafe { libc::read(zero.as_raw_fd(), (pages.at(page) + 64) as *mut c_void, 64) }
    };
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(read_into(3), -1, "the kernel wrote without write access");
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EFAULT)
    );
    let opened = open(pages.at(3), PAGE);
    assert_eq!((opened.given(), opened.refused()), (1, false));
    assert_eq!(read_into(3), 64);
    drop(opened);
    assert_eq!(pages.written(true), [3], "an opened page is not listed");
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn the_first_every_watch_reset_preserves_an_outstanding_kernel_write() {
    let _serial = serial();
    let _earlier = Pages::watched(Faults::Every);
    let pages = Pages::new();
    let zero = std::fs::File::open("/dev/zero").unwrap();
    // SAFETY: the destination is one byte in page 3 of the live test reservation.
    let read = || unsafe { libc::read(zero.as_raw_fd(), pages.at(3) as *mut c_void, 1) };
    let opened = open(pages.at(3), 1);
    let overlapping = open(pages.at(3), PAGE);
    assert_eq!((opened.given(), opened.refused()), (0, false));

    watch(pages.0, Faults::Every).unwrap();
    reset(pages.0, N * PAGE).unwrap();
    drop(opened);
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(read(), 1);
    assert_eq!(pages.written(false), [3]);

    drop(overlapping);
    assert_eq!(pages.written(true), [3]);
    assert!(pages.written(false).is_empty());
    assert_eq!(read(), -1);
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EFAULT));
}

fn in_fresh_watch_process(test: &str) -> bool {
    const CHILD: &str = "PENGVIN_TEST_FRESH_EVERY_WATCH";
    if std::env::var(CHILD).as_deref() == Ok(test) {
        assert!(!faults::every_activated());
        return true;
    }

    let test_path = format!("mem::dirty::tests::{test}");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test_path, "--ignored", "--test-threads=1"])
        .env(CHILD, test)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    false
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn a_blocking_kernel_write_does_not_stall_the_first_every_reset() {
    if !in_fresh_watch_process("a_blocking_kernel_write_does_not_stall_the_first_every_reset") {
        return;
    }
    let pages = Pages::new();
    let other = Pages::new();
    let at = pages.at(3) + 7;
    std::thread::scope(|scope| {
        use std::io::Write;
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let (ready, opened) = std::sync::mpsc::sync_channel(0);
        let blocked = scope.spawn(move || {
            let _guard = open(at, 1);
            ready.send(()).unwrap();
            // SAFETY: the reservation outlives the scoped thread and owns the destination byte.
            unsafe { libc::read(reader.as_raw_fd(), at as *mut c_void, 1) }
        });
        opened.recv().unwrap();

        watch(other.0, Faults::Every).unwrap();
        assert_eq!(other.written(true).len(), N);
        let zero = std::fs::File::open("/dev/zero").unwrap();
        // SAFETY: the live non-overlapping reservation owns this destination byte.
        assert_eq!(unsafe { libc::read(zero.as_raw_fd(), other.0 as *mut c_void, 1) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EFAULT));

        watch(pages.0, Faults::Every).unwrap();
        assert_eq!(pages.written(true).len(), N);
        assert_eq!(pages.written(true), [3]);
        assert!(!blocked.is_finished());

        writer.write_all(&[7]).unwrap();
        assert_eq!(blocked.join().unwrap(), 1);
    });
    assert_eq!(pages.read(3), 7);
    assert!(pages.written(true).contains(&3));
    assert!(pages.written(false).is_empty());
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn open_range_overflow_defers_rearming_until_extra_guards_close() {
    if !in_fresh_watch_process("open_range_overflow_defers_rearming_until_extra_guards_close") {
        return;
    }
    let buffer = Pages::new();
    let watched = Pages::new();
    let slots: Vec<_> = (0..faults::OPEN_SLOTS).map(|_| open(buffer.0, PAGE)).collect();
    let early = open(buffer.0, PAGE);
    watch(watched.0, Faults::Every).unwrap();
    let active = open(buffer.0, PAGE);

    assert_eq!(watched.written(true).len(), N);
    assert_eq!(watched.written(false).len(), N);
    drop(early);
    assert_eq!(watched.written(true).len(), N);
    assert_eq!(watched.written(false).len(), N);
    drop(active);
    assert_eq!(watched.written(true).len(), N);
    assert!(watched.written(false).is_empty());
    drop(slots);
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn opening_a_dirty_page_retries_a_failed_unprotect() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Every);
    reset(pages.0, N * PAGE).unwrap();
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
    // SAFETY: MAP_FIXED replaces only the first page of the live test reservation.
    let mapped = unsafe {
        libc::mmap(pages.0 as *mut c_void, PAGE, Access::ReadWrite.bits(), flags, -1, 0)
    };
    assert_eq!(mapped as usize, pages.0);

    let first = open(pages.0, PAGE);
    assert!(first.refused());
    drop(first);
    kernel::register_signalled(pages.0, PAGE).unwrap();
    assert!(kernel::signalled_write(pages.0, pages.at(1), true));

    let retried = open(pages.0, PAGE);
    assert_eq!((retried.given(), retried.refused()), (1, false));
    let zero = std::fs::File::open("/dev/zero").unwrap();
    // SAFETY: the destination is one byte in the live test reservation, with its open guard held.
    assert_eq!(unsafe { libc::read(zero.as_raw_fd(), pages.0 as *mut c_void, 1) }, 1);
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn a_failed_initial_unprotect_is_retried_on_open() {
    let _serial = serial();
    let pages = Pages::new();
    kernel::signalled().unwrap();

    // No registration yet: the initial unprotect fails on this VMA.
    faults::registered(pages.0, pages.at(1), Access::ReadWrite);
    kernel::register_signalled(pages.0, PAGE).unwrap();
    assert!(kernel::signalled_write(pages.0, pages.at(1), true));

    let opened = open(pages.0, PAGE);
    assert_eq!((opened.given(), opened.refused()), (1, false));
    let zero = std::fs::File::open("/dev/zero").unwrap();
    // SAFETY: the destination is one byte in the live test reservation, with its open guard held.
    assert_eq!(unsafe { libc::read(zero.as_raw_fd(), pages.0 as *mut c_void, 1) }, 1);
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn a_reset_whose_protection_fails_part_way_is_unprotected_on_open() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Every);
    reset(pages.0, N * PAGE).unwrap();
    pages.write(&[0, 1], 1);
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
    // SAFETY: MAP_FIXED replaces only page 1 of the live test reservation.
    let mapped = unsafe {
        libc::mmap(pages.at(1) as *mut c_void, PAGE, Access::ReadWrite.bits(), flags, -1, 0)
    };
    assert_eq!(mapped as usize, pages.at(1));

    // One ioctl over pages 0 and 1: it protects page 0, then fails on unregistered page 1.
    assert_eq!(pages.written(true), [0, 1]);
    let opened = open(pages.0, PAGE);
    assert_eq!((opened.given(), opened.refused()), (1, false));
    let zero = std::fs::File::open("/dev/zero").unwrap();
    // SAFETY: the destination is one byte in the live test reservation, with its open guard held.
    assert_eq!(unsafe { libc::read(zero.as_raw_fd(), pages.0 as *mut c_void, 1) }, 1);
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn a_watch_of_another_userfaultfd_is_refused_over_an_every_watch() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Every);
    reset(pages.0, N * PAGE).unwrap();
    for faults in [Faults::Afforded, Faults::NotAfforded] {
        assert_eq!(watch(pages.0, faults), Err(Refusal::Watched(Faults::Every)));
    }
    watch(pages.0, Faults::Every).unwrap();
    reset(pages.0, N * PAGE).unwrap();
    let taken = faults_taken();
    pages.write(&[2], 1);
    assert_eq!(faults_taken() - taken, 1);
    assert_eq!(pages.written(true), [2]);

    let plain = Pages::watched(Faults::Afforded);
    assert_eq!(
        watch(plain.0, Faults::Every),
        Err(Refusal::Watched(Faults::Afforded))
    );
    reset(plain.0, N * PAGE).unwrap();
    plain.write(&[4], 1);
    assert_eq!(plain.written(true), [4]);
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn every_watch_finds_writes_across_its_mark_groups() {
    const PAGES: usize = 256;
    let _serial = serial();
    let base = mem::reserve(Place::Anywhere, PAGES * PAGE, 64 << 10, Owner::Title).unwrap();
    mem::commit(base, PAGES * PAGE, Access::ReadWrite).unwrap();
    watch(base, Faults::Every).expect("userfaultfd SIGBUS write protection");
    reset(base, PAGES * PAGE).unwrap();
    let written_pages = |reset: bool| -> Vec<usize> {
        written(base, PAGES * PAGE, reset, usize::MAX)
            .unwrap()
            .pages
            .iter()
            .map(|page| (page - base) / PAGE)
            .collect()
    };
    assert!(!maybe_written(base, PAGES * PAGE));
    // A write in one group, with another clean: found, and the clean one stays clean.
    // SAFETY: committed read-write pages of the test.
    unsafe { std::ptr::write_volatile((base + 200 * PAGE + 7) as *mut u8, 1) };
    assert!(
        maybe_written(base, PAGES * PAGE),
        "a write in a later group is not seen"
    );
    assert!(
        !maybe_written(base, 64 * PAGE),
        "an earlier group with no write reads written"
    );
    assert_eq!(written_pages(true), [200], "the write in the later group");
    assert_eq!(
        written_pages(false),
        [0usize; 0],
        "the listing reset left pages written"
    );
    assert!(!maybe_written(base, PAGES * PAGE));
    for page in [0, 70] {
        // SAFETY: committed read-write pages of the test.
        unsafe { std::ptr::write_volatile((base + page * PAGE + 7) as *mut u8, 1) };
    }
    assert_eq!(written_pages(true), [0, 70], "writes in the other groups");
    assert_eq!(mem::release(base), Ok(Released::Now));
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn a_listing_keeps_the_mark_of_a_shared_group_while_another_range_is_written() {
    const PAGES: usize = 128;
    const SHARED: usize = 64 * PAGE;
    let _serial = serial();
    let base = mem::reserve(Place::Anywhere, PAGES * PAGE, SHARED, Owner::Title).unwrap();
    mem::commit(base, PAGES * PAGE, Access::ReadWrite).unwrap();
    watch(base, Faults::Every).expect("userfaultfd SIGBUS write protection");
    reset(base, PAGES * PAGE).unwrap();
    // Two ranges of one table reservation, both inside the first 64-page group: writing either
    // marks the group, and a listing of the first must not unmark the second's page.
    let (first, second) = (base, base + 8 * PAGE);
    let write = |at: usize| {
        // SAFETY: committed read-write pages of the test.
        unsafe { std::ptr::write_volatile((at + 7) as *mut u8, 1) };
    };
    let listed = |at: usize| -> Vec<usize> {
        written(at, 8 * PAGE, true, usize::MAX)
            .unwrap()
            .pages
            .iter()
            .map(|page| (page - base) / PAGE)
            .collect()
    };
    write(first + PAGE);
    write(second + 5 * PAGE);
    assert_eq!(listed(first), [1]);
    assert!(
        maybe_written(second, 8 * PAGE),
        "a listing of a shared group cleared a page still written"
    );
    assert_eq!(listed(second), [13]);
    assert_eq!(mem::release(base), Ok(Released::Now));
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn every_watch_arms_a_mapping_put_over_it_and_faults_on_its_first_write() {
    let _serial = serial();
    for access in [Access::ReadWrite, Access::None] {
        let pages = Pages::watched(Faults::Every);
        reset(pages.0, N * PAGE).unwrap();
        // A mapping put over watched pages drops their registration, as a store's map does.
        let mid = pages.at(4);
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED;
        mem::protect(mid, 4 * PAGE, access).unwrap();
        let prot = access.bits();
        // SAFETY: over our own committed pages, nothing refers into them.
        let got = unsafe { libc::mmap(mid as *mut c_void, 4 * PAGE, prot, flags, -1, 0) };
        assert_eq!(got as usize, mid);
        remapped(mid, 4 * PAGE);
        mem::protect(mid, 4 * PAGE, Access::ReadWrite).unwrap();
        assert_eq!(
            pages.written(false),
            [4, 5, 6, 7],
            "the new mapping does not read as written"
        );
        reset(pages.0, N * PAGE).unwrap();
        assert!(!maybe_written(pages.0, N * PAGE));
        let faults = faults_taken();
        pages.write(&[5], 1);
        assert_eq!(
            faults_taken() - faults,
            1,
            "the first write after the reset did not fault"
        );
        assert_eq!(pages.written(true), [5]);
        assert_eq!(pages.read(5), 1, "the write through the router was lost");
    }
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn a_real_sigbus_in_a_watched_mapping_reaches_guarded_recovery() {
    let _serial = serial();
    let pages = Pages::new();
    let fd = crate::sys::memfd(c"dirty SIGBUS test", libc::MFD_CLOEXEC, PAGE).unwrap();
    // SAFETY: the live fd supplies one page, replacing only the first page of the test reservation.
    let mapped = unsafe {
        libc::mmap(
            pages.0 as *mut c_void,
            PAGE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED,
            fd.as_raw_fd(),
            0,
        )
    };
    assert_eq!(mapped as usize, pages.0);
    watch(pages.0, Faults::Every).unwrap();
    assert_eq!(method(pages.0), Some(Method::Kernel));
    // SAFETY: fd is the live test memfd and the mapping contains no live Rust references.
    assert_eq!(unsafe { libc::ftruncate(fd.as_raw_fd(), 0) }, 0);

    let faults = faults_taken();
    // SAFETY: the destination is a byte of the test mapping and contains no live Rust references.
    assert!(!unsafe { crate::fault::write(pages.0, &[1]) });
    assert_eq!(faults_taken() - faults, 1);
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

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_write_the_title_s_protection_forbids_is_not_taken_by_the_router() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 2);
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(
        mem::write_probe::write_signal(pages.at(0)), None,
        "a write to a watched clean page was not taken"
    );
    mem::protect(pages.0, 2 * PAGE, Access::Read).unwrap();
    assert_eq!(
        mem::write_probe::write_signal(pages.at(0)), Some(libc::SIGSEGV),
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

fn guarded_read_into(at: usize) -> isize {
    let zero = std::fs::File::open("/dev/zero").unwrap();
    // SAFETY: one byte into a committed page of the test, with its open guard held by the caller.
    unsafe { libc::read(zero.as_raw_fd(), at as *mut c_void, 1) }
}

fn map_over(at: usize, prot: libc::c_int, flags: libc::c_int, fd: libc::c_int) {
    // SAFETY: MAP_FIXED over one page of the live test reservation, which nothing refers into.
    let got = unsafe { libc::mmap(at as *mut c_void, PAGE, prot, flags | libc::MAP_FIXED, fd, 0) };
    assert_eq!(got as usize, at, "{}", std::io::Error::last_os_error());
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_failed_unprotect_of_a_driver_page_is_retried_until_it_succeeds_once() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 1);
    reset(pages.0, N * PAGE).unwrap();
    let file = crate::sys::memfd(c"dirty-read-only", 0, PAGE).unwrap();
    let read_only = std::fs::File::open(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
    // A shared mapping of a read-only descriptor: mprotect cannot give it write access.
    map_over(pages.0, libc::PROT_READ, libc::MAP_SHARED, read_only.as_raw_fd());

    assert!(open(pages.0, PAGE).refused());
    assert!(open(pages.0, PAGE).refused(), "a failed unprotect is not retried");

    map_over(pages.0, libc::PROT_READ, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1);
    let opened = open(pages.0, PAGE);
    assert_eq!((opened.given(), opened.refused()), (1, false));
    assert_eq!(guarded_read_into(pages.0), 1);
    drop(opened);
    assert_eq!(open(pages.0, PAGE).given(), 0, "an unprotect that worked is retried");
    pages.driver_drops(0, 1);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_driver_page_reset_by_a_partly_failed_mprotect_is_unprotected_on_open() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 2);
    reset(pages.0, N * PAGE).unwrap();
    pages.write(&[0, 1], 1);
    // SAFETY: unmaps page 1 of the live test reservation, which nothing refers into.
    assert_eq!(unsafe { libc::munmap(pages.at(1) as *mut c_void, PAGE) }, 0);

    // One mprotect over pages 0 and 1: it protects page 0, then fails on the hole.
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(pages.kernel(0), "r--");
    let opened = open(pages.0, PAGE);
    assert_eq!((opened.given(), opened.refused()), (1, false));
    assert_eq!(guarded_read_into(pages.0), 1, "{}", std::io::Error::last_os_error());
    drop(opened);
    pages.driver_drops(0, 2);
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection and MAP_DROPPABLE"]
fn a_remapped_reset_driver_page_gets_its_write_access_back() {
    let _serial = serial();
    let pages = Pages::watched(Faults::Afforded);
    pages.driver_maps(0, 1);
    reset(pages.0, N * PAGE).unwrap();
    assert_eq!(pages.kernel(0), "r--");

    remapped(pages.0, PAGE);
    assert_eq!(pages.kernel(0), "rw-");
    let opened = open(pages.0, PAGE);
    assert!(!opened.refused());
    assert_eq!(guarded_read_into(pages.0), 1, "{}", std::io::Error::last_os_error());
    drop(opened);
    pages.driver_drops(0, 1);
}

#[test]
#[ignore = "kernel: needs userfaultfd write protection and MAP_DROPPABLE"]
fn a_watch_begun_again_gives_reset_driver_pages_their_write_access_back() {
    let _serial = serial();
    for faults in [Faults::Afforded, Faults::Every] {
        let pages = Pages::watched(faults);
        pages.driver_maps(0, 4);
        reset(pages.0, N * PAGE).unwrap();
        assert_eq!(pages.kernel(1), "r--", "{faults:?}");

        watch(pages.0, faults).unwrap();
        assert_eq!(pages.kernel(1), "rw-", "{faults:?}");
        let opened = open(pages.at(1), PAGE);
        assert!(!opened.refused(), "{faults:?}");
        let zero = std::fs::File::open("/dev/zero").unwrap();
        // SAFETY: one byte into a committed page of the test, with its open guard held.
        let read = unsafe { libc::read(zero.as_raw_fd(), pages.at(1) as *mut c_void, 1) };
        assert_eq!(read, 1, "{faults:?}: {}", std::io::Error::last_os_error());
        drop(opened);
        pages.driver_drops(0, 4);
    }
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
