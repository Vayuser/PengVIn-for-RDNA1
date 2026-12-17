use super::*;
use crate::mem::write_probe::write_faults;
use std::os::fd::{AsRawFd, IntoRawFd};

const K: usize = 64 << 10;

pub(crate) fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn kernel_prot(at: usize) -> String {
    let text = std::fs::read_to_string("/proc/self/maps").unwrap();
    for line in text.lines() {
        let Some(&(start, end)) = parse_maps(line).first() else {
            continue;
        };
        if (start..end).contains(&at) {
            return line.split_whitespace().nth(1).unwrap().to_owned();
        }
    }
    panic!("{at:#x} is not mapped")
}

fn kernel_vma(at: usize) -> (usize, usize) {
    mapped()
        .unwrap()
        .into_iter()
        .find(|&(start, end)| (start..end).contains(&at))
        .unwrap_or_else(|| panic!("{at:#x} is not mapped"))
}

fn taken(at: usize) -> bool {
    let got = hold_at(at, PAGE, libc::MAP_FIXED_NOREPLACE);
    if got != 0 {
        munmap(got, PAGE);
        assert_eq!(got, at, "the kernel took MAP_FIXED_NOREPLACE as a hint");
        return false;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST)
}

fn rss_kb(at: usize) -> usize {
    let text = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut inside = false;
    for line in text.lines() {
        if let Some(&(start, end)) = parse_maps(line).first() {
            inside = (start..end).contains(&at);
        } else if inside && let Some(kb) = line.strip_prefix("Rss:") {
            return kb.trim().trim_end_matches("kB").trim().parse().unwrap();
        }
    }
    panic!("{at:#x} is not mapped")
}

fn quiet_range(slot: usize, len: usize) -> usize {
    let at = (1usize << 44) + slot * (1 << 36);
    assert_eq!(
        hold_at(at, len, libc::MAP_FIXED_NOREPLACE),
        at,
        "{at:#x} is not free"
    );
    munmap(at, len);
    at
}

fn a_store(bytes: usize, grain: usize, whole: bool) -> Store {
    let fd = memfd(c"store-test", 0, bytes).unwrap().into_raw_fd();
    store(Pages {
        kind: Kind::Ram,
        fd,
        ours: true,
        bytes,
        grain,
        offsets: (0..bytes.div_ceil(grain))
            .map(|page| Some((page * grain) as u64))
            .collect(),
        whole,
        window: true,
    })
    .unwrap()
}

fn sealed_map(at: usize) {
    let file = memfd(c"sealed-test", libc::MFD_ALLOW_SEALING, PAGE).unwrap();
    let fd = file.as_raw_fd();
    assert_eq!(
        // SAFETY: adds a seal to our own memfd; no memory is touched.
        unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_FUTURE_WRITE) },
        0
    );
    let flags = libc::MAP_SHARED | libc::MAP_FIXED;
    // SAFETY: MAP_FIXED over `at`, a page of a test reservation the caller holds.
    let got = unsafe { libc::mmap(at as *mut c_void, PAGE, libc::PROT_READ, flags, fd, 0) };
    drop(file);
    assert_eq!(got as usize, at);
}

fn anywhere(len: usize) -> usize {
    reserve(Place::Anywhere, len, K, Owner::Title).unwrap()
}

fn at(base: usize, len: usize) -> Result<usize, Refused> {
    reserve(Place::At(base), len, K, Owner::Title)
}

fn released(base: usize) {
    assert_eq!(release(base), Ok(Released::Now));
}

fn seen(at: usize) -> (usize, Range<usize>, State, Access) {
    let info = query(at).unwrap();
    (
        info.reservation.range.start,
        info.run,
        info.state,
        info.access,
    )
}

#[test]
fn rows_are_what_query_reports() {
    let _serial = serial();
    let base = anywhere(K);
    commit(base + PAGE, 2 * PAGE, Access::ReadWrite).unwrap();
    let pages = a_store(4 * PAGE, 4 * PAGE, false);
    map(base + 5 * PAGE, 3 * PAGE, pages, PAGE as u64, Access::Read).unwrap();
    let ours: Vec<Row> = rows()
        .into_iter()
        .filter(|row| (base..base + K).contains(&row.range.start))
        .collect();
    let mut next = base;
    for row in &ours {
        assert_eq!(row.range.start, next);
        let info = query(next).unwrap();
        assert_eq!(
            (info.run.clone(), info.state, info.access, info.source),
            (row.range.clone(), row.state, row.access, row.source)
        );
        assert_eq!((row.owner, row.shell), (Owner::Title, 0));
        next = row.range.end;
    }
    assert_eq!(next, base + K);
    let shown: Vec<(usize, usize, Source)> = ours
        .iter()
        .filter(|row| row.source.shown())
        .map(|row| (row.range.start, row.range.end, row.source))
        .collect();
    let source = Source::Store {
        store: pages,
        offset: PAGE as u64,
    };
    assert_eq!(shown, [(base + 5 * PAGE, base + 8 * PAGE, source)]);
    let part = transact(|table| table.over(base + 6 * PAGE..base + 7 * PAGE));
    let source = Source::Store {
        store: pages,
        offset: 2 * PAGE as u64,
    };
    assert_eq!(part[0].source, source);
    assert_eq!(ours.len(), 5);
    let mut walked = Vec::new();
    let mut from = Some(base + PAGE / 2);
    while let Some(at) = from.filter(|&at| at < base + K) {
        let (rows, next) = transact(|table| table.walk(at, 2));
        assert!(rows.len() <= 2);
        walked.extend(rows.into_iter().filter(|row| row.range.start < base + K));
        from = next;
    }
    assert_eq!(walked[0].range, base + PAGE / 2..base + PAGE);
    assert_eq!(walked[1..], ours[1..]);
    unmap(base + 5 * PAGE, 3 * PAGE).unwrap();
    close(pages).unwrap();
    released(base);
}

#[test]
fn an_empty_range_is_over_no_rows() {
    let _serial = serial();
    let base = anywhere(K);
    commit(base, PAGE, Access::ReadWrite).unwrap();
    assert!(transact(|t| t.over(base..base)).is_empty());
    assert!(transact(|t| t.over(base + PAGE / 2..base + PAGE / 2)).is_empty());
    released(base);
}

#[test]
fn a_reservation_is_aligned_reserved_and_inaccessible() {
    let _serial = serial();
    let base = anywhere(3 * K);
    assert!(base.is_multiple_of(K));
    let info = query(base + 5).unwrap();
    assert_eq!(
        info,
        Info {
            reservation: Reservation {
                range: base..base + 3 * K,
                owner: Owner::Title,
                shell: 0,
            },
            run: base..base + 3 * K,
            state: State::Reserved,
            access: Access::None,
            source: Source::Nothing,
            method: Method::Kernel,
        }
    );
    assert_eq!(kernel_prot(base), "---p");
    assert!(write_faults(base));
    assert!(query(base + 3 * K).is_none_or(|i| i.reservation.range.start != base));
    released(base);
    assert!(query(base).is_none());
    assert_eq!(
        reserve(Place::Anywhere, K - 5, K, Owner::Title),
        Err(Refused::Asked)
    );
    assert_eq!(
        reserve(Place::Anywhere, K, 3 * PAGE, Owner::Title),
        Err(Refused::Asked)
    );
}

#[test]
fn commit_anywhere_inside_needs_no_split_and_reports_runs() {
    let _serial = serial();
    let base = anywhere(4 * K);
    commit(base + 3 * PAGE, 5 * PAGE, Access::ReadWrite).unwrap();
    commit(base + 12 * PAGE, 2 * PAGE, Access::ReadWrite).unwrap();
    assert_eq!(query(base).unwrap().run, base..base + 3 * PAGE);
    let gap = query(base + 8 * PAGE).unwrap();
    assert_eq!(
        (gap.state, gap.run),
        (State::Reserved, base + 8 * PAGE..base + 12 * PAGE)
    );
    commit(base + 8 * PAGE, 4 * PAGE, Access::ReadWrite).unwrap();
    assert_eq!(
        seen(base + 3 * PAGE + 100),
        (
            base,
            base + 3 * PAGE..base + 14 * PAGE,
            State::Committed,
            Access::ReadWrite
        )
    );
    // SAFETY: `base + 3..14 * PAGE` was committed read-write just above; this is page 13.
    unsafe { std::ptr::write_volatile((base + 13 * PAGE + 9) as *mut u8, 7) };
    assert!(write_faults(base + 14 * PAGE));
    released(base);
}

#[test]
fn recommitted_pages_are_zero_and_committed_ones_keep_contents() {
    let _serial = serial();
    let base = anywhere(K);
    let byte = (base + PAGE + 1) as *mut u8;
    commit(base, 4 * PAGE, Access::ReadWrite).unwrap();
    // SAFETY: `byte` is in the four pages committed read-write just above.
    unsafe { byte.write_volatile(42) };
    commit(base, 4 * PAGE, Access::ReadWrite).unwrap();
    // SAFETY: `byte` is still committed read-write, recommitted just above.
    assert_eq!(unsafe { byte.read_volatile() }, 42);
    decommit(base, 4 * PAGE).unwrap();
    assert_eq!(query(base).unwrap().state, State::Reserved);
    assert!(write_faults(base + PAGE));
    commit(base, 4 * PAGE, Access::ReadWrite).unwrap();
    // SAFETY: `byte` is committed read-write again just above.
    assert_eq!(unsafe { byte.read_volatile() }, 0);
    released(base);
}

#[test]
fn protection_holds_and_protect_says_what_it_was() {
    let _serial = serial();
    let base = anywhere(K);
    commit(base, 2 * PAGE, Access::Read).unwrap();
    assert!(write_faults(base));
    assert_eq!(protect(base, 2 * PAGE, Access::ReadWrite), Ok(Access::Read));
    assert!(!write_faults(base));
    assert_eq!(query(base).unwrap().access, Access::ReadWrite);
    assert_eq!(
        protect(base, 3 * PAGE, Access::Read),
        Err(Refused::NotCommitted)
    );
    let after = query(base).unwrap();
    assert_eq!(
        (after.access, after.run),
        (Access::ReadWrite, base..base + 2 * PAGE)
    );
    released(base);
}

#[test]
fn anonymous_calls_never_map_over_a_store_s_pages() {
    let _serial = serial();
    let base = anywhere(K);
    let pages = a_store(2 * PAGE, 2 * PAGE, false);
    commit(base, 4 * PAGE, Access::ReadWrite).unwrap();
    map(base, 2 * PAGE, pages, 0, Access::ReadWrite).unwrap();
    assert_eq!(decommit(base + PAGE, 2 * PAGE), Err(Refused::Stores));
    assert_eq!(
        seen(base),
        (
            base,
            base..base + 2 * PAGE,
            State::Committed,
            Access::ReadWrite
        )
    );
    let ours = query(base + 2 * PAGE).unwrap();
    assert_eq!(
        (ours.source, ours.run),
        (Source::Anonymous, base + 2 * PAGE..base + 4 * PAGE)
    );
    decommit(base + 2 * PAGE, 2 * PAGE).unwrap();
    assert!(write_faults(base + 2 * PAGE));
    assert_eq!(close(pages), Err(Refused::Stores));
    unmap(base, 2 * PAGE).unwrap();
    assert_eq!(query(base).unwrap().state, State::Reserved);
    assert_eq!(kernel_prot(base), "---p");
    close(pages).unwrap();
    released(base);
    assert!(query(usize::MAX).is_none());
}

#[test]
#[ignore = "kernel: needs userfaultfd SIGBUS write protection"]
fn a_failed_store_reprotect_keeps_the_existing_write_watch() {
    let _serial = serial();
    // The watched faults below would land inside another test's faults_taken delta.
    let _faults = crate::mem::dirty::kernel::tests::serial();
    for (watch, method) in [(Faults::Every, Method::Kernel), (Faults::Afforded, Method::Faults)] {
        let base = anywhere(K);
        let store = a_store(PAGE, PAGE, true);
        map(base, PAGE, store, 0, Access::ReadWrite).unwrap();
        if method == Method::Faults {
            transact(|table| table.watched_by(base..base + PAGE, method, &(base..base + K)));
        }
        dirty::watch(base, watch).unwrap();
        assert_eq!(dirty::method(base), Some(method));
        dirty::reset(base, PAGE).unwrap();
        assert!(!dirty::maybe_written(base, PAGE));

        let refused = transact(|table| {
            let run = table.runs.get(&base).unwrap();
            // An unaligned MAP_FIXED address makes the kernel reject the replacement before changing it.
            table.reprotect(base + 1, run, Access::None, Some(watch))
        });
        assert_eq!(refused, Err(Refused::Kernel(libc::EINVAL)));
        // SAFETY: the destination is an owned test store page with no live Rust references.
        assert!(unsafe { crate::fault::write(base, &[9]) });
        assert_eq!(dirty::written(base, PAGE, false, usize::MAX).unwrap().pages, [base]);

        unmap(base, PAGE).unwrap();
        close(store).unwrap();
        released(base);
    }
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection"]
fn a_pending_mprotect_fault_cannot_make_a_noaccess_store_hold_writable() {
    let _serial = serial();
    let _faults = crate::mem::dirty::kernel::tests::serial();
    let base = anywhere(K);
    let store = a_store(PAGE, PAGE, true);
    map(base, PAGE, store, 0, Access::ReadWrite).unwrap();
    transact(|table| table.watched_by(base..base + PAGE, Method::Faults, &(base..base + K)));
    dirty::watch(base, Faults::Afforded).unwrap();
    dirty::reset(base, PAGE).unwrap();
    assert_eq!(kernel_prot(base), "r--s");

    dirty::pause_mprotect_fault_before_give(base);
    assert_eq!(protect(base, PAGE, Access::None), Ok(Access::ReadWrite));

    assert_eq!(kernel_prot(base), "---p");
    unmap(base, PAGE).unwrap();
    close(store).unwrap();
    released(base);
}

fn kernel_prot_if_mapped(at: usize) -> Option<String> {
    let text = std::fs::read_to_string("/proc/self/maps").unwrap();
    text.lines().find_map(|line| {
        let &(start, end) = parse_maps(line).first()?;
        (start..end).contains(&at).then(|| line.split_whitespace().nth(1).unwrap().to_owned())
    })
}

#[test]
#[ignore = "kernel: needs userfaultfd asynchronous write protection"]
fn a_pending_mprotect_fault_cannot_make_a_replaced_page_writable() {
    let _serial = serial();
    let _faults = crate::mem::dirty::kernel::tests::serial();
    let cases = [
        ("unmap", Some("---p")),
        ("map without access", Some("---p")),
        ("map read-only", Some("r--s")),
        ("decommit", Some("---p")),
        ("release", None),
    ];
    for (case, left) in cases {
        let base = anywhere(K);
        let store = case.contains("map").then(|| a_store(PAGE, PAGE, true));
        match store {
            Some(store) => map(base, PAGE, store, 0, Access::ReadWrite).unwrap(),
            None => commit(base, PAGE, Access::ReadWrite).unwrap(),
        }
        transact(|table| table.watched_by(base..base + PAGE, Method::Faults, &(base..base + K)));
        dirty::watch(base, Faults::Afforded).unwrap();
        dirty::reset(base, PAGE).unwrap();
        assert!(kernel_prot(base).starts_with("r--"), "{case}");

        dirty::pause_mprotect_fault_before_give(base);
        match (case, store) {
            ("unmap", _) => unmap(base, PAGE).unwrap(),
            ("map without access", Some(store)) => map(base, PAGE, store, 0, Access::None).unwrap(),
            ("map read-only", Some(store)) => map(base, PAGE, store, 0, Access::Read).unwrap(),
            ("decommit", _) => decommit(base, PAGE).unwrap(),
            _ => released(base),
        }

        if case == "release" {
            assert!(kernel_prot_if_mapped(base).is_none_or(|prot| prot == "---p"), "{case}");
            continue;
        }
        assert_eq!(kernel_prot_if_mapped(base).as_deref(), left, "{case}");
        if let Some(store) = store {
            unmap(base, PAGE).unwrap();
            close(store).unwrap();
        }
        released(base);
    }
}

#[test]
fn a_store_s_pages_take_protection_and_commit_reprotects() {
    let _serial = serial();
    for whole in [false, true] {
        let base = anywhere(K);
        let pages = a_store(32 * PAGE, 16 * PAGE, whole);
        let window = window(pages).unwrap();
        let from = 14 * PAGE;
        map(base, 4 * PAGE, pages, from as u64, Access::ReadWrite).unwrap();
        let byte = (base + PAGE + 1) as *mut u8;
        // SAFETY: `byte` is in the four pages just mapped read-write from the store.
        unsafe { byte.write_volatile(42) };
        let across = (base + 3 * PAGE + 7) as *mut u8;
        // SAFETY: `across` is in page 3 of the same four mapped read-write pages.
        unsafe { across.write_volatile(43) };
        // SAFETY: `offset` < 32 pages, all of which the store's window maps readable.
        let through = |offset: usize| unsafe { ((window + offset) as *const u8).read_volatile() };
        assert_eq!(
            (through(from + PAGE + 1), through(from + 3 * PAGE + 7)),
            (42, 43)
        );
        assert_eq!(protect(base, 4 * PAGE, Access::Read), Ok(Access::ReadWrite));
        assert_eq!(kernel_prot(base), "r--s");
        assert!(write_faults(base + PAGE));
        assert_eq!(query(base).unwrap().access, Access::Read);
        commit(base, 4 * PAGE, Access::ReadWrite).unwrap();
        assert_eq!(kernel_prot(base), "rw-s");
        assert!(!write_faults(base + PAGE));
        // SAFETY: `byte` is in pages committed read-write just above.
        assert_eq!(unsafe { byte.read_volatile() }, 42);
        let info = query(base).unwrap();
        let source = Source::Store {
            store: pages,
            offset: from as u64,
        };
        assert_eq!(
            (info.source, info.access, info.run),
            (source, Access::ReadWrite, base..base + 4 * PAGE)
        );
        assert_eq!(decommit(base, PAGE), Err(Refused::Stores));
        assert_eq!(kernel_prot(base), "rw-s");
        assert_eq!(protect(base, 4 * PAGE, Access::None), Ok(Access::ReadWrite));
        assert_eq!(kernel_prot(base), "---p");
        assert!(write_faults(base));
        assert_eq!(query(base).unwrap().source, source);
        assert_eq!(protect(base, 4 * PAGE, Access::ReadWrite), Ok(Access::None));
        assert!(!write_faults(base));
        assert_eq!(
            // SAFETY: both bytes are in pages made read-write again just above.
            unsafe { (byte.read_volatile(), across.read_volatile()) },
            (42, 43)
        );
        commit(base + 2 * PAGE, 4 * PAGE, Access::ReadWrite).unwrap();
        assert_eq!(kernel_prot(base + 3 * PAGE), "rw-s");
        assert_eq!(kernel_prot(base + 4 * PAGE), "rw-p");
        // SAFETY: `byte` is in page 1, still mapped read-write.
        assert_eq!(unsafe { byte.read_volatile() }, 42);
        assert_eq!(query(base).unwrap().run, base..base + 4 * PAGE);
        let ours = query(base + 4 * PAGE).unwrap();
        assert_eq!(
            (ours.source, ours.run),
            (Source::Anonymous, base + 4 * PAGE..base + 6 * PAGE)
        );
        assert_eq!(decommit(base + 3 * PAGE, 2 * PAGE), Err(Refused::Stores));
        decommit(base + 4 * PAGE, 2 * PAGE).unwrap();
        assert_eq!(
            protect(base + 3 * PAGE, 2 * PAGE, Access::Read),
            Err(Refused::NotCommitted)
        );
        assert_eq!(release(base), Err(Refused::Stores));
        assert_eq!(page_gone(pages, 0), Err(Refused::Stores));
        map(base, 2 * PAGE, pages, 0, Access::None).unwrap();
        assert_eq!(kernel_prot(base), "---p");
        assert_eq!(kernel_prot(base + 2 * PAGE), "rw-s");
        assert_eq!(query(base).unwrap().run, base..base + 2 * PAGE);
        unmap(base, 4 * PAGE).unwrap();
        assert_eq!(kernel_prot(base + 2 * PAGE), "---p");
        page_gone(pages, 0).unwrap();
        assert_eq!(
            map(base, PAGE, pages, 0, Access::ReadWrite),
            Err(Refused::Gone)
        );
        page_back(pages, 0, 0).unwrap();
        map(base, PAGE, pages, from as u64 + PAGE as u64, Access::Read).unwrap();
        // SAFETY: `base` was just mapped readable from the store.
        assert_eq!(unsafe { ((base + 1) as *const u8).read_volatile() }, 42);
        unmap(base, PAGE).unwrap();
        close(pages).unwrap();
        released(base);
        assert!(!taken(base));
    }
}

#[test]
fn a_call_failing_partway_leaves_no_split_runs() {
    let _serial = serial();
    let base = anywhere(K);
    commit(base, 8 * PAGE, Access::Read).unwrap();
    let sealed = base + 2 * PAGE;
    sealed_map(sealed);
    assert_eq!(
        protect(sealed, 2 * PAGE, Access::ReadWrite),
        Err(Refused::Kernel(libc::EACCES))
    );
    assert_eq!(query(base).unwrap().run, base..base + 8 * PAGE);
    assert_eq!(
        commit(sealed, 2 * PAGE, Access::ReadWrite),
        Err(Refused::Kernel(libc::EACCES))
    );
    assert_eq!(query(base).unwrap().run, base..base + 8 * PAGE);
    assert_eq!(protect(base, 2 * PAGE, Access::None), Ok(Access::Read));
    assert!(protect(base + PAGE, 3 * PAGE, Access::ReadWrite).is_err());
    let head = query(base).unwrap();
    assert_eq!((head.access, head.run), (Access::None, base..base + PAGE));
    let changed = query(base + PAGE).unwrap();
    assert_eq!(
        (changed.access, changed.run),
        (Access::ReadWrite, base + PAGE..base + 2 * PAGE)
    );
    assert_eq!(kernel_prot(base + PAGE), "rw-p");
    let rest = query(sealed).unwrap();
    assert_eq!(
        (rest.access, rest.run),
        (Access::Read, sealed..base + 8 * PAGE)
    );
    assert_eq!(kernel_prot(sealed), "r--s");
    released(base);
}

#[test]
fn a_commit_failing_partway_puts_the_runs_before_it_back() {
    let _serial = serial();
    let base = anywhere(K);
    commit(base, 2 * PAGE, Access::ReadWrite).unwrap();
    // SAFETY: `base..base + 2 * PAGE` was committed read-write just above.
    unsafe { ((base + 9) as *mut u8).write_volatile(42) };
    assert_eq!(protect(base, 2 * PAGE, Access::Read), Ok(Access::ReadWrite));
    let sealed = base + 4 * PAGE;
    commit(sealed, PAGE, Access::Read).unwrap();
    sealed_map(sealed);
    assert!(commit(base, 5 * PAGE, Access::ReadWrite).is_err());
    assert_eq!(
        seen(base),
        (base, base..base + 2 * PAGE, State::Committed, Access::Read)
    );
    assert_eq!(kernel_prot(base), "r--p");
    // SAFETY: the failed commit put the first two pages back committed readable, as asserted.
    assert_eq!(unsafe { ((base + 9) as *const u8).read_volatile() }, 42);
    assert_eq!(
        seen(base + 2 * PAGE),
        (base, base + 2 * PAGE..sealed, State::Reserved, Access::None)
    );
    assert_eq!(kernel_prot(base + 2 * PAGE), "---p");
    assert!(write_faults(base + 2 * PAGE));
    assert_eq!(
        seen(sealed),
        (base, sealed..sealed + PAGE, State::Committed, Access::Read)
    );
    assert_eq!(kernel_prot(sealed), "r--s");
    released(base);
}

#[test]
fn placed_reservations_respect_the_range_and_each_other() {
    let _serial = serial();
    const WINDOW: usize = 8 << 20;
    let window = anywhere(WINDOW);
    released(window);
    let within = Place::Within {
        lowest: window + 3 * PAGE,
        highest: window + WINDOW,
    };
    let align = 16 * K;
    let a = reserve(within, K, align, Owner::Title).unwrap();
    let b = reserve(within, K, align, Owner::Title).unwrap();
    for at in [a, b] {
        assert!(
            at >= window + 3 * PAGE && at + K <= window + WINDOW && at.is_multiple_of(align),
            "{at:#x}"
        );
    }
    assert_ne!(a, b);
    assert_eq!(at(a, K), Err(Refused::Taken));
    assert_eq!(query(a).unwrap().reservation.range.start, a);
    let full = Place::Within {
        lowest: a,
        highest: a + K,
    };
    assert_eq!(reserve(full, K, align, Owner::Title), Err(Refused::NoRoom));
    released(a);
    released(b);
    assert_eq!(at(a, K), Ok(a));
    released(a);
}

#[test]
fn a_gap_is_found_between_mappings() {
    let mapped = [(0, 2 * K), (3 * K, 4 * K), (6 * K, 9 * K)];
    assert_eq!(first_gap(&mapped, 0, 20 * K, K, K), Some(2 * K));
    assert_eq!(first_gap(&mapped, 0, 20 * K, K, 2 * K), Some(4 * K));
    assert_eq!(first_gap(&mapped, 0, 20 * K, 4 * K, K), Some(4 * K));
    assert_eq!(first_gap(&mapped, 0, 20 * K, 4 * K, 3 * K), Some(12 * K));
    assert_eq!(first_gap(&mapped, 0, 10 * K, K, 3 * K), None);
    assert_eq!(
        parse_maps("7f00-7f10 r-xp 0 00:00 0 /x\n10000-20000 ---p 0 00:00 0\n"),
        [(0x7f00, 0x7f10), (0x10000, 0x20000)]
    );
}

#[test]
fn calls_outside_a_reservation_are_refused() {
    let _serial = serial();
    let base = anywhere(K);
    assert_eq!(
        commit(base + K - PAGE, 2 * PAGE, Access::ReadWrite),
        Err(Refused::NotReserved)
    );
    assert_eq!(decommit(base + K, PAGE), Err(Refused::NotReserved));
    assert_eq!(commit(base, 0, Access::ReadWrite), Err(Refused::Asked));
    assert_eq!(release(base + PAGE), Err(Refused::NotReserved));
    released(base);
    assert_eq!(
        commit(base, PAGE, Access::ReadWrite),
        Err(Refused::NotReserved)
    );
}

#[test]
fn reservation_bounds_and_the_next_one_up() {
    let _serial = serial();
    let base = anywhere(2 * K);
    let end = base + 2 * K;
    assert_eq!(reservation(base).unwrap().range, base..end);
    assert_eq!(reservation(end - 1).unwrap().range, base..end);
    assert!(reservation(end).is_none_or(|next| next.range.start == end));
    assert_eq!(next_reservation(base - 1), Some(base));
    assert!(next_reservation(base).is_none_or(|next| next >= end));
    released(base);
    assert_eq!(reservation(base), None);
    assert!(next_reservation(base - 1).is_none_or(|next| next != base));
}

#[test]
fn a_hold_keeps_the_kernel_out() {
    let _serial = serial();
    let len = 64 * K;
    let lo = quiet_range(1, len);
    let hi = lo + len;
    assert_eq!(hold(lo..hi), Ok(()));
    let (start, end) = kernel_vma(lo);
    assert!(start <= lo && end >= hi, "{start:#x}-{end:#x}");
    let hint = lo + K;
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    // SAFETY: an anonymous mapping without MAP_FIXED: `hint` is only a hint, nothing is replaced.
    let got = unsafe { libc::mmap(hint as *mut c_void, PAGE, libc::PROT_READ, flags, -1, 0) };
    assert_ne!(got, libc::MAP_FAILED);
    let got = got as usize;
    munmap(got, PAGE);
    assert!(!(lo..hi).contains(&got), "{got:#x}");
    let elsewhere = anywhere(K);
    assert!(elsewhere + K <= lo || elsewhere >= hi);
    released(elsewhere);
    assert!(query(lo).is_none());
    assert_eq!(hold(lo..hi), Ok(()));
    assert!(hold(lo..hi + K).is_err());
    assert!(hold(hi + K..hi + K + 5).is_err());
    assert_eq!(holds().iter().filter(|held| **held == (lo..hi)).count(), 1);
}

#[test]
fn reservations_in_a_hold_come_from_the_table() {
    let _serial = serial();
    let len = 64 * K;
    let lo = quiet_range(2, len);
    let hi = lo + len;
    hold(lo..hi).unwrap();
    let align = 4 * K;
    let within = Place::Within {
        lowest: lo + PAGE,
        highest: hi,
    };
    let a = reserve(within, K, align, Owner::Title).unwrap();
    let b = reserve(within, 2 * K, align, Owner::Title).unwrap();
    assert_eq!((a, b), (lo + align, lo + 2 * align));
    let first = transact(|table| table.rows_over(a + K..b + PAGE).next()).unwrap();
    assert_eq!(first.range, b..b + PAGE);
    assert!(transact(|table| table.rows_over(a + K..b).next()).is_none());
    assert_eq!(at(lo + K, K), Ok(lo + K));
    assert_eq!(at(a, K), Err(Refused::Taken));
    assert_eq!(at(b + K, K), Err(Refused::Taken));
    assert_eq!(at(hi - K, 2 * K), Err(Refused::Taken));
    let full = Place::Within {
        lowest: a,
        highest: a + K,
    };
    assert_eq!(reserve(full, K, K, Owner::Title), Err(Refused::NoRoom));
    let (start, end) = kernel_vma(lo);
    assert!(start <= lo && end >= hi, "{start:#x}-{end:#x}");
    assert_eq!(
        seen(b + 5),
        (b, b..b + 2 * K, State::Reserved, Access::None)
    );
    commit(b, PAGE, Access::ReadWrite).unwrap();
    // SAFETY: page `b` was committed read-write just above.
    unsafe { std::ptr::write_volatile((b + 9) as *mut u8, 3) };
    assert!(write_faults(b + PAGE));
    for base in [a, b, lo + K] {
        released(base);
    }
    assert!(query(b).is_none());
}

#[test]
fn released_pages_of_a_hold_stay_held_and_come_back_empty() {
    let _serial = serial();
    let len = 64 * K;
    let lo = quiet_range(3, len);
    hold(lo..lo + len).unwrap();
    let base = at(lo + K, K).unwrap();
    commit(base, 2 * PAGE, Access::ReadWrite).unwrap();
    let byte = (base + PAGE + 1) as *mut u8;
    // SAFETY: `byte` is in the two pages committed read-write just above.
    unsafe { byte.write_volatile(42) };
    assert!(rss_kb(base) > 0);
    released(base);
    assert!(query(base).is_none());
    assert!(taken(base) && taken(base + PAGE));
    assert_eq!(kernel_prot(base), "---p");
    assert!(write_faults(base + PAGE + 1));
    assert_eq!(rss_kb(base), 0);
    assert_eq!(at(base, K), Ok(base));
    commit(base, 2 * PAGE, Access::ReadWrite).unwrap();
    // SAFETY: `byte` is in the two pages committed read-write again just above.
    assert_eq!(unsafe { byte.read_volatile() }, 0);
    released(base);
}

#[test]
fn a_hold_over_a_mapping_names_it_and_holds_nothing() {
    let _serial = serial();
    let len = 64 * K;
    let lo = quiet_range(4, len);
    let hi = lo + len;
    let other = lo + 8 * K;
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE;
    // SAFETY: MAP_FIXED_NOREPLACE in the quiet range: it replaces nothing.
    let got = unsafe {
        libc::mmap(
            other as *mut c_void,
            2 * PAGE,
            libc::PROT_READ,
            flags,
            -1,
            0,
        )
    };
    assert_eq!(got as usize, other);
    let refused = hold(lo..hi).unwrap_err();
    assert!(
        refused.contains(&format!("{other:x}-{:x} r--p", other + 2 * PAGE)),
        "{refused}"
    );
    assert!(!taken(lo) && !taken(hi - PAGE) && !taken(other + 2 * PAGE));
    let base = at(lo, K).unwrap();
    released(base);
    assert!(!taken(lo));
    munmap(other, 2 * PAGE);
    assert_eq!(hold(lo..hi), Ok(()));
    assert!(taken(other));
}

#[test]
fn our_reservations_inside_are_taken_into_the_hold() {
    let _serial = serial();
    let len = 64 * K;
    let lo = quiet_range(5, len);
    let hi = lo + len;
    let base = at(lo + 2 * K, K).unwrap();
    commit(base, PAGE, Access::ReadWrite).unwrap();
    // SAFETY: `base` was committed read-write just above.
    unsafe { std::ptr::write_volatile(base as *mut u8, 7) };
    let edge = at(hi - K, 2 * K).unwrap();
    let refused = hold(lo..hi).unwrap_err();
    assert!(
        refused.contains(&format!("{edge:#x}")),
        "the reservation over the edge is not named: {refused}"
    );
    assert!(!taken(lo));
    assert_eq!(query(edge).unwrap().reservation.range, edge..edge + 2 * K);
    assert_eq!(query(base).unwrap().state, State::Committed);
    released(edge);
    assert_eq!(hold(lo..hi), Ok(()));
    // SAFETY: `base` stays committed read-write through the hold, as asserted below.
    assert_eq!(unsafe { std::ptr::read_volatile(base as *const u8) }, 7);
    assert_eq!(query(base).unwrap().state, State::Committed);
    assert!(taken(lo) && taken(hi - PAGE));
    released(base);
    assert!(taken(base));
    assert_eq!(kernel_prot(base), "---p");
}

#[test]
fn a_part_split_off_is_a_reservation_of_its_own_and_joins_back() {
    let _serial = serial();
    let base = at(quiet_range(6, 3 * K), 3 * K).unwrap();
    transact(|table| table.mark(base, 7)).unwrap();
    assert_eq!(
        transact(|table| table.split(base..base + 3 * K)),
        Err(Refused::Shape)
    );
    assert_eq!(
        transact(|table| table.split(base + K..base + 4 * K)),
        Err(Refused::NotReserved)
    );
    transact(|table| table.split(base + K..base + 2 * K)).unwrap();
    for part in [base, base + K, base + 2 * K] {
        let info = query(part + 5).unwrap();
        assert_eq!(info.reservation.range, part..part + K);
        assert_eq!((info.reservation.shell, info.run), (7, part..part + K));
    }
    released(base + K);
    assert_eq!(query(base + K), None);
    for part in [base, base + 2 * K] {
        assert_eq!(kernel_prot(part), "---p");
        assert_eq!(kernel_prot(part + K - 1), "---p");
    }
    assert_eq!(
        transact(|table| table.join(base..base + 3 * K)),
        Err(Refused::Shape)
    );
    assert_eq!(at(base + K, K), Ok(base + K));
    assert_eq!(
        transact(|table| table.join(base..base + 3 * K)),
        Err(Refused::Shape),
        "the part reserved again carries another note"
    );
    transact(|table| table.mark(base + K, 7)).unwrap();
    assert_eq!(
        transact(|table| table.join(base..base + K)),
        Err(Refused::Shape)
    );
    transact(|table| table.join(base..base + 3 * K)).unwrap();
    assert_eq!(
        query(base + K).unwrap().reservation.range,
        base..base + 3 * K
    );
    assert_eq!(query(base).unwrap().run, base..base + 3 * K);
    released(base);
}

#[test]
fn joining_rejects_a_committed_part_with_a_different_every_watch() {
    let _serial = serial();
    let base = anywhere(2 * K);
    let tail = base + K;
    transact(|table| table.split(tail..tail + K)).unwrap();
    commit(tail, PAGE, Access::ReadWrite).unwrap();
    transact(|table| table.set_watch(tail, Faults::Every)).unwrap();

    assert_eq!(
        transact(|table| table.join(base..tail + K)),
        Err(Refused::Shape)
    );
    assert_eq!(seen(tail), (tail, tail..tail + PAGE, State::Committed, Access::ReadWrite));
    assert_eq!(
        transact(|table| table.watched(tail)),
        Some((tail..tail + K, Faults::Every))
    );
    released(tail);
    released(base);
}

#[test]
fn runs_follow_a_split_and_a_join() {
    let _serial = serial();
    let base = anywhere(2 * K);
    let pages = a_store(8 * PAGE, 4 * PAGE, true);
    map(
        base + K - 2 * PAGE,
        4 * PAGE,
        pages,
        3 * PAGE as u64,
        Access::ReadWrite,
    )
    .unwrap();
    transact(|table| table.split(base + K..base + 2 * K)).unwrap();
    assert_eq!(
        seen(base + K - 2 * PAGE),
        (
            base,
            base + K - 2 * PAGE..base + K,
            State::Committed,
            Access::ReadWrite
        )
    );
    assert_eq!(
        seen(base + K),
        (
            base + K,
            base + K..base + K + 2 * PAGE,
            State::Committed,
            Access::ReadWrite
        )
    );
    let after = query(base + K).unwrap().source;
    let source = Source::Store {
        store: pages,
        offset: 5 * PAGE as u64,
    };
    assert_eq!(after, source);
    protect(base + K - PAGE, PAGE, Access::Read).unwrap();
    assert_eq!(
        query(base + K - PAGE).unwrap().run,
        base + K - PAGE..base + K
    );
    protect(base + K - PAGE, PAGE, Access::ReadWrite).unwrap();
    transact(|table| table.join(base..base + 2 * K)).unwrap();
    assert_eq!(
        seen(base + K - 2 * PAGE),
        (
            base,
            base + K - 2 * PAGE..base + K + 2 * PAGE,
            State::Committed,
            Access::ReadWrite
        )
    );
    assert_eq!(
        query(base + K + 2 * PAGE).unwrap().run,
        base + K + 2 * PAGE..base + 2 * K
    );
    unmap(base, 2 * K).unwrap();
    assert_eq!(query(base).unwrap().run, base..base + 2 * K);
    close(pages).unwrap();
    released(base);
}

#[test]
fn an_image_loads_as_the_loader_maps_it_in_and_out_of_a_hold() {
    let _serial = serial();
    let len = 64 * K;
    let outside = quiet_range(8, len);
    let lo = quiet_range(9, len);
    hold(lo..lo + len).unwrap();
    for (base, held) in [(outside + K, false), (lo + K, true)] {
        let (text, rdata, data) = (base + K, base + 2 * K, base + 2 * K + PAGE);
        let size = 3 * K;
        assert_eq!(reserve(Place::At(base), size, K, Owner::Image), Ok(base));
        let info = query(base + 5).unwrap();
        assert_eq!(
            (
                info.reservation.range.clone(),
                info.reservation.owner,
                info.state
            ),
            (base..base + size, Owner::Image, State::Reserved),
            "held: {held}"
        );
        assert_eq!(
            reserve(Place::At(base), K, K, Owner::Image),
            Err(Refused::Taken),
            "held: {held}"
        );
        assert_eq!(at(base + 2 * K, K), Err(Refused::Taken), "held: {held}");
        commit(base, size, Access::ReadWrite).unwrap();
        // SAFETY: `text` is inside the image committed read-write just above.
        unsafe { std::ptr::write_volatile((text + 1) as *mut u8, 0xc3) };
        // SAFETY: `rdata` is inside the image committed read-write just above.
        unsafe { std::ptr::write_volatile((rdata + 1) as *mut u8, 0x2a) };
        assert_eq!(protect(base, PAGE, Access::Read), Ok(Access::ReadWrite));
        assert_eq!(protect(text, K, Access::ReadExecute), Ok(Access::ReadWrite));
        assert_eq!(protect(rdata, PAGE, Access::Read), Ok(Access::ReadWrite));
        assert!(write_faults(base));
        assert!(write_faults(text + 1), "an executable section is writable");
        assert!(write_faults(rdata + 1), "a read-only section is writable");
        assert!(!write_faults(data));
        assert_eq!(kernel_prot(text), "r-xp");
        assert_eq!(
            // SAFETY: `text` is now readable and executable.
            unsafe { std::ptr::read_volatile((text + 1) as *const u8) },
            0xc3
        );
        assert_eq!(
            // SAFETY: `rdata` is now readable.
            unsafe { std::ptr::read_volatile((rdata + 1) as *const u8) },
            0x2a
        );
        assert_eq!(
            seen(text + 9),
            (base, text..text + K, State::Committed, Access::ReadExecute)
        );
        decommit(data, PAGE).unwrap();
        assert_eq!(query(data).unwrap().state, State::Reserved);
        assert!(write_faults(data));
        released(base);
        assert!(query(base).is_none());
        assert_eq!(taken(base), held);
        assert_eq!(at(base, K), Ok(base));
        assert_eq!(query(base).unwrap().reservation.owner, Owner::Title);
        released(base);
    }
}

#[test]
fn a_change_that_asks_for_the_table_again_is_stopped_and_not_left_waiting() {
    let _serial = serial();
    let again = std::panic::catch_unwind(|| transact(|_| query(PAGE)));
    assert!(again.is_err());
    assert_eq!(query(PAGE), None);
}

fn title_range(slot: usize, len: usize) -> usize {
    let at = (1usize << 36) + slot * (1 << 32);
    assert!(SPACE.start <= at && at + len <= SPACE.end);
    assert_eq!(
        hold_at(at, len, libc::MAP_FIXED_NOREPLACE),
        at,
        "{at:#x} is not free"
    );
    munmap(at, len);
    at
}

#[test]
fn the_readable_bits_follow_commits_protections_maps_and_releases() {
    let _serial = serial();
    let base = at(title_range(0, K), K).unwrap();
    assert!(!bits::readable(base, PAGE));
    commit(base, 2 * PAGE, Access::ReadWrite).unwrap();
    assert!(bits::readable(base, 2 * PAGE));
    assert_eq!(
        bits::first_unreadable(base..base + 3 * PAGE),
        Some(base + 2 * PAGE)
    );
    protect(base + PAGE, PAGE, Access::None).unwrap();
    assert!(bits::readable(base, PAGE));
    assert!(!bits::readable(base + PAGE, PAGE));
    protect(base + PAGE, PAGE, Access::Read).unwrap();
    assert!(bits::readable(base, 2 * PAGE));
    let pages = a_store(4 * PAGE, 4 * PAGE, false);
    map(base + 4 * PAGE, 2 * PAGE, pages, 0, Access::Read).unwrap();
    assert!(bits::readable(base + 4 * PAGE, 2 * PAGE));
    map(base + 4 * PAGE, PAGE, pages, 0, Access::None).unwrap();
    assert!(!bits::readable(base + 4 * PAGE, PAGE));
    assert!(bits::readable(base + 5 * PAGE, PAGE));
    unmap(base + 4 * PAGE, 2 * PAGE).unwrap();
    assert!(!bits::readable(base + 5 * PAGE, PAGE));
    close(pages).unwrap();
    decommit(base, PAGE).unwrap();
    assert!(!bits::readable(base, PAGE));
    assert!(bits::readable(base + PAGE, PAGE));
    released(base);
    assert_eq!(bits::first_unreadable(base..base + K), Some(base));
}

#[test]
fn a_read_is_the_bytes_or_the_first_page_that_is_not_readable() {
    let _serial = serial();
    let base = at(title_range(1, K), K).unwrap();
    commit(base, 2 * PAGE, Access::ReadWrite).unwrap();
    let bytes = [1u8, 2, 3, 4, 5, 6, 7, 8];
    // SAFETY: 8 bytes from `bytes` to `base + PAGE - 4`, inside the two pages committed read-write
    // just above.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + PAGE - 4) as *mut u8, 8) };
    let mut out = [0u8; 8];
    crate::mem::read(base + PAGE - 4, &mut out).unwrap();
    assert_eq!(out, bytes);
    let mut words = [0u64; 1];
    crate::mem::read_words(base + PAGE - 4, &mut words).unwrap();
    assert_eq!(words[0], u64::from_le_bytes(bytes));
    let mut over = vec![0u8; PAGE + 8];
    assert_eq!(
        crate::mem::read(base + PAGE, &mut over),
        Err(crate::mem::Unmapped {
            at: base + 2 * PAGE
        })
    );
    decommit(base, PAGE).unwrap();
    assert_eq!(
        crate::mem::read(base + 8, &mut out),
        Err(crate::mem::Unmapped { at: base + 8 })
    );
    released(base);
    let elsewhere = anywhere(K);
    assert!(elsewhere >= SPACE.end || elsewhere + K <= SPACE.start);
    assert_eq!(
        crate::mem::read(elsewhere, &mut out),
        Err(crate::mem::Unmapped { at: elsewhere })
    );
    commit(elsewhere, PAGE, Access::Read).unwrap();
    crate::mem::read(elsewhere, &mut out).unwrap();
    assert_eq!(out, [0; 8]);
    released(elsewhere);
}

/// Returns once thread `tid` sleeps on a futex with the table's lock free, so not on that lock.
fn blocked(tid: u32) {
    use crate::wait::tests::asleep_on_some_futex;
    asleep_on_some_futex(tid);
    transact(|_| ());
    asleep_on_some_futex(tid);
}

#[test]
fn a_change_that_moves_pinned_pages_waits_for_the_pin_and_a_pin_waits_for_a_claim() {
    use std::sync::mpsc;
    use std::time::Duration;
    let _serial = serial();
    let base = at(title_range(2, K), K).unwrap();
    commit(base, 4 * PAGE, Access::ReadWrite).unwrap();
    assert_eq!(
        pin(base, 8 * PAGE, Access::Read).unwrap_err(),
        Refused::NotCommitted
    );
    assert_eq!(
        pin(base + K, PAGE, Access::Read).unwrap_err(),
        Refused::NotReserved
    );
    let held = pin(base + PAGE, PAGE, Access::ReadWrite).unwrap();
    assert_eq!(held.range(), base + PAGE..base + 2 * PAGE);
    protect(base, 4 * PAGE, Access::ReadWrite).unwrap();
    decommit(base + 2 * PAGE, PAGE).unwrap();
    let (told, heard) = mpsc::channel();
    let (named, tid) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        named.send(crate::thread::tid()).unwrap();
        protect(base, 2 * PAGE, Access::Read).unwrap();
        told.send(()).unwrap();
    });
    blocked(tid.recv().unwrap());
    assert!(heard.try_recv().is_err());
    // SAFETY: page 1 is pinned read-write by `held`, so the waiting protect cannot change it yet.
    unsafe { std::ptr::write_volatile((base + PAGE + 9) as *mut u8, 7) };
    drop(held);
    heard.recv_timeout(Duration::from_secs(5)).unwrap();
    waiter.join().unwrap();
    assert_eq!(seen(base + PAGE).3, Access::Read);
    let read = pin(base, 2 * PAGE, Access::Read).unwrap();
    commit(base, 2 * PAGE, Access::Read).unwrap();
    drop(read);
    let claimed = claim(std::slice::from_ref(&(base + PAGE..base + 2 * PAGE)));
    let (told, heard) = mpsc::channel();
    let (named, tid) = mpsc::channel();
    let pinner = std::thread::spawn(move || {
        named.send(crate::thread::tid()).unwrap();
        let pinned = pin(base, 2 * PAGE, Access::Read);
        told.send(pinned.is_ok()).unwrap();
    });
    blocked(tid.recv().unwrap());
    assert!(heard.try_recv().is_err());
    let other = claim(std::slice::from_ref(&(base + 3 * PAGE..base + 4 * PAGE)));
    drop(claimed);
    assert!(heard.recv_timeout(Duration::from_secs(5)).unwrap());
    pinner.join().unwrap();
    drop(other);
    released(base);
}

#[cfg(debug_assertions)]
#[test]
fn a_pin_asked_by_a_thread_that_holds_a_claim_is_stopped_loudly() {
    let _serial = serial();
    let base = at(title_range(3, K), K).unwrap();
    commit(base, 2 * PAGE, Access::ReadWrite).unwrap();
    let claimed = claim(std::slice::from_ref(&(base + PAGE..base + 2 * PAGE)));
    let asked = std::panic::catch_unwind(|| pin(base, PAGE, Access::Read).map(drop));
    assert!(
        asked.is_err(),
        "a pin under the same thread's claim was taken"
    );
    drop(claimed);
    let elsewhere = std::thread::spawn(move || claim(std::slice::from_ref(&(base + PAGE..base + 2 * PAGE))))
        .join()
        .unwrap();
    let pinned = pin(base, PAGE, Access::Read).unwrap();
    drop(pinned);
    drop(elsewhere);
    released(base);
}

#[test]
fn a_store_page_names_every_address_that_shows_it_and_the_shown_bit_follows() {
    let _serial = serial();
    let base = at(title_range(4, K), K).unwrap();
    let pages = a_store(4 * PAGE, 4 * PAGE, false);
    let p = PAGE as u64;
    map(base, 2 * PAGE, pages, p, Access::ReadWrite).unwrap();
    map(base + 4 * PAGE, 2 * PAGE, pages, 0, Access::None).unwrap();
    assert_eq!(
        showing(pages, 0, 4 * PAGE),
        Ok(vec![
            base..base + 2 * PAGE,
            base + 4 * PAGE..base + 6 * PAGE
        ])
    );
    assert_eq!(
        showing(pages, p, PAGE),
        Ok(vec![base..base + PAGE, base + 5 * PAGE..base + 6 * PAGE])
    );
    assert_eq!(shown_bytes(pages), Ok(4 * PAGE));
    assert!(crate::mem::shown(base, 2 * PAGE));
    assert!(crate::mem::shown(base + 4 * PAGE, 2 * PAGE));
    assert!(!crate::mem::shown(base, 3 * PAGE));
    assert!(crate::mem::shown_any(base + PAGE, 3 * PAGE));
    assert!(!crate::mem::shown_any(base + 2 * PAGE, 2 * PAGE));
    assert!(!crate::mem::readable(base + 4 * PAGE, PAGE));
    assert!(crate::mem::readable(base, 2 * PAGE));
    let runs = crate::mem::shown_runs();
    assert!(runs.contains(&(base..base + 2 * PAGE)), "{runs:x?}");
    assert!(
        runs.contains(&(base + 4 * PAGE..base + 6 * PAGE)),
        "{runs:x?}"
    );
    protect(base, PAGE, Access::Read).unwrap();
    assert_eq!(
        showing(pages, p, PAGE),
        Ok(vec![base..base + PAGE, base + 5 * PAGE..base + 6 * PAGE])
    );
    let other = a_store(PAGE, PAGE, false);
    map(base + PAGE, PAGE, other, 0, Access::ReadWrite).unwrap();
    assert_eq!(
        showing(pages, p, 2 * PAGE),
        Ok(vec![base..base + PAGE, base + 5 * PAGE..base + 6 * PAGE])
    );
    assert_eq!(
        showing(other, 0, PAGE),
        Ok(std::slice::from_ref(&(base + PAGE..base + 2 * PAGE)).to_vec())
    );
    assert_eq!(shown_bytes(pages), Ok(3 * PAGE));
    unmap(base + 4 * PAGE, PAGE).unwrap();
    assert_eq!(showing(pages, 0, PAGE), Ok(vec![]));
    assert!(!crate::mem::shown_any(base + 4 * PAGE, PAGE));
    assert!(crate::mem::shown(base + 5 * PAGE, PAGE));
    assert_eq!(close(pages), Err(Refused::Stores));
    unmap(base, 6 * PAGE).unwrap();
    assert_eq!(showing(pages, 0, 4 * PAGE), Ok(vec![]));
    assert_eq!(shown_bytes(pages), Ok(0));
    assert!(!crate::mem::shown_any(base, 6 * PAGE));
    close(pages).unwrap();
    close(other).unwrap();
    released(base);
}

#[test]
fn a_long_view_and_short_ones_of_one_store_are_found_and_cut_alike() {
    let _serial = serial();
    // Past the 2 MiB (`stores::SHORT`) up to which a view is indexed as a short one.
    let len = 4 << 20;
    let base = at(title_range(5, 4 * len), 4 * len).unwrap();
    let pages = a_store(len, len, false);
    map(base, len, pages, 0, Access::None).unwrap();
    map(
        base + 2 * len,
        K,
        pages,
        (len - K) as u64,
        Access::ReadWrite,
    )
    .unwrap();
    assert_eq!(
        showing(pages, (len - K) as u64, K),
        Ok(vec![
            base + len - K..base + len,
            base + 2 * len..base + 2 * len + K
        ])
    );
    unmap(base + K, len - 2 * K).unwrap();
    assert_eq!(
        showing(pages, 0, len),
        Ok(vec![
            base..base + K,
            base + len - K..base + len,
            base + 2 * len..base + 2 * len + K
        ])
    );
    assert_eq!(showing(pages, K as u64, PAGE), Ok(vec![]));
    unmap(base, 4 * len).unwrap();
    close(pages).unwrap();
    released(base);
}

#[test]
fn an_unpublished_map_is_shown_only_once_published_and_a_remap_clears_the_bit_first() {
    let _serial = serial();
    let base = at(title_range(6, K), K).unwrap();
    let pages = a_store(4 * PAGE, 4 * PAGE, false);
    map_unpublished(base, 2 * PAGE, pages, 0, Access::ReadWrite).unwrap();
    assert!(crate::mem::readable(base, 2 * PAGE));
    assert!(!crate::mem::shown_any(base, 2 * PAGE));
    assert_eq!(showing(pages, 0, 2 * PAGE), Ok(std::slice::from_ref(&(base..base + 2 * PAGE)).to_vec()));
    publish(base, 4 * PAGE).unwrap();
    assert!(crate::mem::shown(base, 2 * PAGE));
    assert!(!crate::mem::shown_any(base + 2 * PAGE, 2 * PAGE));
    map_unpublished(base + PAGE, PAGE, pages, 3 * PAGE as u64, Access::None).unwrap();
    assert!(crate::mem::shown(base, PAGE));
    assert!(!crate::mem::shown_any(base + PAGE, PAGE));
    assert!(!crate::mem::readable(base + PAGE, PAGE));
    publish(base + PAGE, PAGE).unwrap();
    assert!(crate::mem::shown(base, 2 * PAGE));
    unmap(base, 2 * PAGE).unwrap();
    publish(base, 2 * PAGE).unwrap();
    assert!(!crate::mem::shown_any(base, 2 * PAGE));
    close(pages).unwrap();
    released(base);
}

#[test]
fn a_protect_or_a_commit_between_an_unpublished_map_and_its_publish_keeps_the_shown_bit_clear() {
    let _serial = serial();
    let base = at(title_range(6, K), K).unwrap();
    let pages = a_store(4 * PAGE, 4 * PAGE, false);
    map_unpublished(base, 2 * PAGE, pages, 0, Access::ReadWrite).unwrap();
    assert!(!crate::mem::shown_any(base, 2 * PAGE));
    protect(base, 2 * PAGE, Access::Read).unwrap();
    let after_protect = crate::mem::shown_any(base, 2 * PAGE);
    commit(base, PAGE, Access::ReadWrite).unwrap();
    let after_commit = crate::mem::shown_any(base, 2 * PAGE);
    let refused = protect(base, 3 * PAGE, Access::Read);
    let after_refusal = crate::mem::shown_any(base, 2 * PAGE);
    let readable = crate::mem::readable(base, 2 * PAGE);
    publish(base, 2 * PAGE).unwrap();
    let published = crate::mem::shown(base, 2 * PAGE);
    protect(base, 2 * PAGE, Access::ReadWrite).unwrap();
    let kept = crate::mem::shown(base, 2 * PAGE);
    let runs = rows()
        .into_iter()
        .filter(|row| row.range.start >= base && row.range.end <= base + 2 * PAGE)
        .count();
    unmap(base, 2 * PAGE).unwrap();
    close(pages).unwrap();
    released(base);
    assert!(!after_protect, "protect set the shown bit before publish");
    assert!(!after_commit, "commit set the shown bit before publish");
    assert_eq!(refused, Err(Refused::NotCommitted));
    assert!(
        !after_refusal,
        "a refused call set the shown bit before publish"
    );
    assert!(readable);
    assert!(published, "publish did not set the bit");
    assert!(kept, "a protect after publish cleared the bit");
    assert_eq!(runs, 1, "publish left the range split");
}

#[test]
fn publish_sets_the_shown_bit_only_where_asked_and_joins_the_rows_it_published() {
    let _serial = serial();
    let base = at(title_range(6, K), K).unwrap();
    let pages = a_store(4 * PAGE, 4 * PAGE, false);
    map_unpublished(base, 4 * PAGE, pages, 0, Access::ReadWrite).unwrap();
    publish(base + PAGE, PAGE).unwrap();
    let one = (0..4)
        .map(|page| crate::mem::shown(base + page * PAGE, PAGE))
        .collect::<Vec<_>>();
    publish(base, 4 * PAGE).unwrap();
    let all = crate::mem::shown(base, 4 * PAGE);
    let runs = rows()
        .into_iter()
        .filter(|row| row.range.start >= base && row.range.end <= base + 4 * PAGE)
        .count();
    unmap(base, 4 * PAGE).unwrap();
    close(pages).unwrap();
    released(base);
    assert_eq!(one, [false, true, false, false]);
    assert!(all);
    assert_eq!(runs, 1);
}

#[test]
fn a_page_mapped_throughout_stays_readable_to_a_lock_free_reader_while_it_is_published() {
    let _serial = serial();
    let base = at(title_range(6, K), K).unwrap();
    let pages = a_store(4 * PAGE, 4 * PAGE, false);
    map_unpublished(base, 2 * PAGE, pages, 0, Access::ReadWrite).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let reads = std::sync::atomic::AtomicU64::new(0);
    let unreadable = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut unreadable = 0u64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                unreadable += u64::from(!crate::mem::readable(base, 2 * PAGE));
                reads.fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            unreadable
        });
        let read = || reads.load(std::sync::atomic::Ordering::Acquire);
        while read() == 0 {
            std::thread::yield_now();
        }
        let (first, mut published) = (read(), 0);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while (published < 2_000 || read() - first < 2_000) && std::time::Instant::now() < until {
            publish(base, 2 * PAGE).unwrap();
            published += 1;
        }
        let during = read() - first;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(during > 0, "no read ran beside the publishes");
        reader.join().unwrap()
    });
    unmap(base, 2 * PAGE).unwrap();
    close(pages).unwrap();
    released(base);
    assert_eq!(
        unreadable, 0,
        "a reader saw the page unreadable during a publish"
    );
}

#[test]
fn an_unmap_of_one_address_keeps_the_other_address_of_the_same_bytes() {
    let _serial = serial();
    let base = at(title_range(8, K), K).unwrap();
    let pages = a_store(PAGE, PAGE, false);
    map(base, PAGE, pages, 0, Access::ReadWrite).unwrap();
    map(base + 2 * PAGE, PAGE, pages, 0, Access::ReadWrite).unwrap();
    unmap(base, PAGE).unwrap();
    let left = showing(pages, 0, PAGE);
    unmap(base, 4 * PAGE).unwrap();
    close(pages).unwrap();
    released(base);
    assert_eq!(left, Ok(std::slice::from_ref(&(base + 2 * PAGE..base + 3 * PAGE)).to_vec()));
}
