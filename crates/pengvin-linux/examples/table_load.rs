mod load {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};
    use pengvin_probe::Mutex;
    use std::time::{Duration, Instant};

    const SLOT: usize = 64 << 10;
    const SPACE: usize = 8 << 30;
    const STORE: usize = 1 << 30;
    const STRIPE_SHIFT: u32 = 25;
    const STRIPES: usize = 64;
    const WRITERS: usize = 3;
    const WORKERS: usize = 24;
    const FRAMES: usize = 600;
    const LOADS: [(&str, usize, usize); 3] =
        [("median", 65, 114), ("p99", 516, 993), ("max", 738, 1212)];

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Locking {
        One,
        Stripes,
        StripesApart,
    }

    #[derive(Default)]
    struct Ranges {
        runs: BTreeMap<usize, (usize, usize)>,
        held: Vec<(u64, usize, usize)>,
    }

    #[derive(Default)]
    struct Whole {
        ranges: Ranges,
        shown: HashMap<usize, Vec<usize>>,
        seq: u64,
    }

    struct Table {
        locking: Locking,
        whole: Mutex<Whole>,
        stripes: Vec<Mutex<Ranges>>,
        stores: Vec<Mutex<HashMap<usize, Vec<usize>>>>,
        open: Mutex<BTreeSet<u64>>,
        seq: AtomicU64,
        bits: Vec<AtomicU64>,
        base: usize,
        memfd: File,
    }

    fn change(
        ranges: &mut Ranges,
        shown: &mut HashMap<usize, Vec<usize>>,
        seq: u64,
        at: usize,
        len: usize,
        from: Option<usize>,
    ) {
        match from {
            Some(offset) => {
                ranges.runs.insert(at, (len, offset));
                shown.entry(offset).or_default().push(at);
            }
            None => {
                if let Some((_, offset)) = ranges.runs.remove(&at)
                    && let Some(list) = shown.get_mut(&offset)
                {
                    list.retain(|&shown_at| shown_at != at);
                    if list.is_empty() {
                        shown.remove(&offset);
                    }
                }
            }
        }
        ranges
            .held
            .push((seq, at, from.map_or(0, |offset| offset + 1)));
    }

    impl Table {
        fn kernel(&self, at: usize, len: usize, from: Option<usize>) {
            let got = match from {
                // SAFETY: MAP_FIXED over `at..at + len`, inside this table's own `base` reservation
                // (writers pick `at` <= base + SPACE - len), from our memfd within its STORE bytes.
                Some(offset) => unsafe {
                    libc::mmap(
                        at as *mut c_void,
                        len,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_SHARED | libc::MAP_FIXED,
                        self.memfd.as_raw_fd(),
                        offset as libc::off_t,
                    )
                },
                // SAFETY: as above, MAP_FIXED over pages of this table's own `base` reservation.
                None => unsafe {
                    libc::mmap(
                        at as *mut c_void,
                        len,
                        libc::PROT_NONE,
                        libc::MAP_PRIVATE
                            | libc::MAP_ANONYMOUS
                            | libc::MAP_NORESERVE
                            | libc::MAP_FIXED,
                        -1,
                        0,
                    )
                },
            };
            assert_eq!(got as usize, at, "{}", std::io::Error::last_os_error());
        }

        fn bit(&self, at: usize, point: u64) {
            self.bits[(at - self.base) / SLOT].store(point, Ordering::Release);
        }

        fn transact(
            &self,
            writer: usize,
            at: usize,
            len: usize,
            from: Option<usize>,
        ) -> (u64, u64) {
            let asked = Instant::now();
            match self.locking {
                Locking::One => {
                    let mut whole = self.whole.lock().unwrap();
                    let locked = Instant::now();
                    whole.seq += 1;
                    let seq = whole.seq;
                    self.bit(at, 0);
                    let Whole { ranges, shown, .. } = &mut *whole;
                    change(ranges, shown, seq, at, len, from);
                    self.kernel(at, len, from);
                    self.bit(at, u64::from(from.is_some()) * seq);
                    drop(whole);
                    (nanos(locked - asked), nanos(locked.elapsed()))
                }
                Locking::Stripes | Locking::StripesApart => {
                    let store = if self.locking == Locking::Stripes {
                        0
                    } else {
                        writer
                    };
                    let first = (at >> STRIPE_SHIFT) % STRIPES;
                    let last = ((at + len - 1) >> STRIPE_SHIFT) % STRIPES;
                    let (low, high) = (first.min(last), first.max(last));
                    let mut ranges = self.stripes[low].lock().unwrap();
                    let second = (high != low).then(|| self.stripes[high].lock().unwrap());
                    let mut shown = self.stores[store].lock().unwrap();
                    let locked = Instant::now();
                    let seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
                    self.open.lock().unwrap().insert(seq);
                    self.bit(at, 0);
                    change(&mut ranges, &mut shown, seq, at, len, from);
                    self.kernel(at, len, from);
                    self.open.lock().unwrap().remove(&seq);
                    self.bit(at, u64::from(from.is_some()) * seq);
                    drop(shown);
                    drop(second);
                    drop(ranges);
                    (nanos(locked - asked), nanos(locked.elapsed()))
                }
            }
        }

        fn collect(&self) -> usize {
            match self.locking {
                Locking::One => std::mem::take(&mut self.whole.lock().unwrap().ranges.held).len(),
                Locking::Stripes | Locking::StripesApart => {
                    let open = self.open.lock().unwrap().clone();
                    let high = self.seq.load(Ordering::Acquire);
                    let mut taken = 0;
                    for stripe in &self.stripes {
                        let mut ranges = stripe.lock().unwrap();
                        let before = ranges.held.len();
                        ranges
                            .held
                            .retain(|&(seq, _, _)| seq > high || open.contains(&seq));
                        taken += before - ranges.held.len();
                    }
                    taken
                }
            }
        }
    }

    fn nanos(d: Duration) -> u64 {
        d.as_nanos() as u64
    }

    fn at(sorted: &[u64], part: f64) -> u64 {
        sorted[((sorted.len() - 1) as f64 * part) as usize]
    }

    fn run(locking: Locking, calls: usize, pages: usize) -> [u64; 9] {
        // SAFETY: a fresh anonymous reservation anywhere; it replaces nothing.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SPACE,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        let base = base as usize;
        // SAFETY: the name is a NUL-terminated literal; `from_raw_fd` takes the memfd just created,
        // once it is one, which nothing else owns.
        let memfd = unsafe {
            let fd = libc::memfd_create(c"table-load".as_ptr(), libc::MFD_CLOEXEC);
            assert!(fd >= 0);
            File::from_raw_fd(fd)
        };
        memfd.set_len(STORE as u64).unwrap();
        // SAFETY: a fresh shared mapping anywhere of our memfd's STORE bytes; it replaces nothing.
        let window = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                STORE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                memfd.as_raw_fd(),
                0,
            )
        };
        assert_ne!(window, libc::MAP_FAILED);
        let window = window as usize;
        let table = Arc::new(Table {
            locking,
            whole: Mutex::default(),
            stripes: (0..STRIPES).map(|_| Mutex::default()).collect(),
            stores: (0..WRITERS).map(|_| Mutex::default()).collect(),
            open: Mutex::default(),
            seq: AtomicU64::new(0),
            bits: (0..SPACE / SLOT).map(|_| AtomicU64::new(0)).collect(),
            base,
            memfd,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let (table, stop) = (table.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut seen = 0u64;
                    let mut slot = worker * 7919;
                    while !stop.load(Ordering::Relaxed) {
                        for _ in 0..64 {
                            slot = (slot * 31 + 17) % (SPACE / SLOT);
                            seen += table.bits[slot].load(Ordering::Acquire);
                        }
                        let offset = (slot * SLOT) % STORE;
                        // SAFETY: `offset + SLOT` <= STORE, inside `window`, mapped until the workers
                        // are joined; no other thread reads or writes this worker's slots (above).
                        unsafe {
                            std::ptr::write_bytes((window + offset) as *mut u8, worker as u8, SLOT)
                        };
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    seen
                })
            })
            .collect();
        let frame = Arc::new(Barrier::new(WRITERS));
        let span = (pages * SLOT).div_ceil(calls).next_multiple_of(SLOT);
        let writers: Vec<_> = (0..WRITERS)
            .map(|writer| {
                let (table, frame) = (table.clone(), frame.clone());
                std::thread::spawn(move || {
                    let mine = calls / WRITERS + usize::from(writer < calls % WRITERS);
                    let mut state = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(writer as u64 + 1);
                    let mut mapped: Vec<usize> = Vec::new();
                    let (mut waits, mut holds, mut walls) = (Vec::new(), Vec::new(), Vec::new());
                    for _ in 0..FRAMES {
                        frame.wait();
                        let began = Instant::now();
                        let (mut waited, mut held) = (0, 0);
                        for call in 0..mine {
                            state = state
                                .wrapping_mul(6364136223846793005)
                                .wrapping_add(1442695040888963407);
                            let (wait, hold) = if call % 2 == 1 && !mapped.is_empty() {
                                let at = mapped.swap_remove((state >> 33) as usize % mapped.len());
                                table.transact(writer, at, span, None)
                            } else {
                                let slots = (SPACE - span) / SLOT / WRITERS;
                                let slot = (state >> 33) as usize % slots * WRITERS + writer;
                                let at = base + slot * SLOT;
                                let offset =
                                    (state >> 20) as usize % ((STORE - span) / SLOT) * SLOT;
                                mapped.push(at);
                                table.transact(writer, at, span, Some(offset))
                            };
                            waited += wait;
                            held += hold;
                        }
                        if writer == 0 {
                            table.collect();
                        }
                        waits.push(waited);
                        holds.push(held / mine.max(1) as u64);
                        walls.push(nanos(began.elapsed()));
                    }
                    (waits, holds, walls)
                })
            })
            .collect();
        let mut frames = vec![(0u64, 0u64, 0u64); FRAMES];
        for writer in writers {
            let (waits, holds, walls) = writer.join().unwrap();
            for (frame, ((wait, hold), wall)) in waits.into_iter().zip(holds).zip(walls).enumerate()
            {
                frames[frame].0 += wait;
                frames[frame].1 = frames[frame].1.max(hold);
                frames[frame].2 = frames[frame].2.max(wall);
            }
        }
        stop.store(true, Ordering::Relaxed);
        for worker in workers {
            worker.join().unwrap();
        }
        // SAFETY: our own mappings; every thread that used them has been joined.
        unsafe {
            libc::munmap(base as *mut c_void, SPACE);
            libc::munmap(window as *mut c_void, STORE);
        }
        let column = |pick: fn(&(u64, u64, u64)) -> u64| {
            let mut sorted: Vec<u64> = frames[FRAMES / 10..].iter().map(pick).collect();
            sorted.sort_unstable();
            [at(&sorted, 0.5), at(&sorted, 0.99), at(&sorted, 1.0)]
        };
        let (waits, holds, walls) = (column(|f| f.0), column(|f| f.1), column(|f| f.2));
        [
            waits[0], waits[1], waits[2], holds[0], holds[1], holds[2], walls[0], walls[1],
            walls[2],
        ]
    }

    pub fn main() {
        println!(
            "{WRITERS} threads share each frame's mapping calls, all at once; {WORKERS} more read the bits and write the store; {FRAMES} frames, the first tenth left out"
        );
        println!(
            "{:<8} {:>5} {:>5} {:<22} | {:>28} | {:>25} | {:>28}",
            "load",
            "calls",
            "pages",
            "locking",
            "lock wait per frame, us",
            "held per call, ns",
            "a frame's calls done in, us"
        );
        println!(
            "{:<8} {:>5} {:>5} {:<22} | {:>8} {:>9} {:>9} | {:>7} {:>8} {:>8} | {:>8} {:>9} {:>9}",
            "",
            "",
            "",
            "",
            "median",
            "p99",
            "worst",
            "median",
            "p99",
            "worst",
            "median",
            "p99",
            "worst"
        );
        for (name, calls, pages) in LOADS {
            for (locking, said) in [
                (Locking::One, "one lock"),
                (Locking::Stripes, "stripes, one store"),
                (Locking::StripesApart, "stripes, a store each"),
            ] {
                let n = run(locking, calls, pages);
                println!(
                    "{name:<8} {calls:>5} {pages:>5} {said:<22} | {:>8.1} {:>9.1} {:>9.1} | {:>7} {:>8} {:>8} | {:>8.1} {:>9.1} {:>9.1}",
                    n[0] as f64 / 1e3,
                    n[1] as f64 / 1e3,
                    n[2] as f64 / 1e3,
                    n[3],
                    n[4],
                    n[5],
                    n[6] as f64 / 1e3,
                    n[7] as f64 / 1e3,
                    n[8] as f64 / 1e3,
                );
            }
        }
    }
}

fn main() {
    load::main();
}
