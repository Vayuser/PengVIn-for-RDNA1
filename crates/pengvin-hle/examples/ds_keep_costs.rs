//! Run with `cargo run --release -p pengvin-hle --example ds_keep_costs [-- CPU [REPEATS]]`.

fn main() {
    linux::main()
}

mod linux {
    use std::hint::black_box;
    use std::time::{Duration, Instant};
    use std::os::fd::IntoRawFd;

    const KIB: usize = 1 << 10;
    const MIB: usize = 1 << 20;
    const PAGE64: usize = 64 * KIB;
    const SMALL: usize = 4 * KIB;
    const SIZES: [usize; 4] = [64 * KIB, 256 * KIB, MIB, 4 * MIB];
    const POOL: usize = 256 * MIB;
    const TARGET_RATIO: f64 = 2.3;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn texture_like(len: usize, literal: f64, seed: u64) -> Vec<u8> {
        let mut rng = Rng(seed | 1);
        let mut out = Vec::with_capacity(len + 300);
        while out.len() < len {
            let run = 4 + rng.below(60) as usize;
            if out.len() < 32 * KIB || (rng.below(1 << 20) as f64) < literal * (1 << 20) as f64 {
                out.extend((0..run).map(|_| rng.next() as u8));
            } else {
                let distance = match rng.below(5) {
                    0 => 16,
                    1 => 64,
                    2 => 256,
                    3 => 4096,
                    _ => 1 + rng.below(32 * KIB as u64 - 1) as usize,
                };
                for _ in 0..run {
                    out.push(out[out.len() - distance]);
                }
            }
        }
        out.truncate(len);
        out
    }

    fn compress(plain: &[u8]) -> Vec<u8> {
        let mut c = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(6).unwrap());
        let mut out = vec![0; c.zlib_compress_bound(plain.len())];
        let n = c.zlib_compress(plain, &mut out).unwrap();
        out.truncate(n);
        out
    }

    fn tune() -> (f64, f64) {
        let (mut lo, mut hi) = (0.0, 1.0);
        let mut best = (0.5, 0.0);
        for _ in 0..14 {
            let mid = (lo + hi) / 2.0;
            let plain = texture_like(4 * MIB, mid, 7);
            let ratio = plain.len() as f64 / compress(&plain).len() as f64;
            best = (mid, ratio);
            if (ratio - TARGET_RATIO).abs() < 0.02 {
                break;
            }
            if ratio > TARGET_RATIO {
                lo = mid
            } else {
                hi = mid
            }
        }
        best
    }

    fn anon(len: usize) -> &'static mut [u8] {
        // SAFETY: a fresh private mapping, ours alone for the life of the process.
        unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_POPULATE,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            std::slice::from_raw_parts_mut(p.cast(), len)
        }
    }

    fn pin(cpu: usize) {
        let mut set: pengvin_linux::sys::CpuMask = [0; _];
        set[cpu / 64] |= 1 << (cpu % 64);
        pengvin_linux::sys::set_affinity(0, &set).unwrap();
    }

    fn time(mut op: impl FnMut(usize)) -> f64 {
        let started = Instant::now();
        let mut i = 0;
        while i < 8 || started.elapsed() < Duration::from_millis(60) {
            op(i);
            i += 1;
        }
        started.elapsed().as_nanos() as f64 / i as f64
    }

    struct Table {
        repeats: usize,
    }

    impl Table {
        fn row(&self, what: &str, size: usize, mut make: impl FnMut() -> f64) -> f64 {
            let mut ns: Vec<f64> = (0..self.repeats).map(|_| make()).collect();
            ns.sort_by(f64::total_cmp);
            let median = ns[ns.len() / 2];
            let pages = size as f64 / PAGE64 as f64;
            println!(
                "{what:<34} {:>6} KiB  {:>11.0} ns/call  {:>9.0} ns/64KiB  [{:.0}..{:.0}]  {:>6.2} GB/s",
                size / KIB,
                median,
                median / pages,
                ns[0] / pages,
                ns[ns.len() - 1] / pages,
                size as f64 / median,
            );
            median
        }
    }

    fn memfd(len: usize) -> i32 {
        let file = pengvin_linux::sys::memfd(c"ds_keep_costs", libc::MFD_CLOEXEC, len).unwrap();
        file.into_raw_fd()
    }

    fn map(at: usize, len: usize, flags: i32, fd: i32, offset: usize) -> usize {
        // SAFETY: only over the bench's own reserved window.
        let p = unsafe {
            libc::mmap(
                at as *mut _,
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                flags,
                fd,
                offset as i64,
            )
        };
        assert_ne!(
            p,
            libc::MAP_FAILED,
            "mmap: {}",
            std::io::Error::last_os_error()
        );
        p as usize
    }

    fn unmap(at: usize, len: usize) {
        // SAFETY: only over the bench's own reserved window.
        let p = unsafe {
            libc::mmap(
                at as *mut _,
                len,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        assert_eq!(p as usize, at);
    }

    pub fn main() {
        let args: Vec<usize> = std::env::args()
            .skip(1)
            .map(|a| a.parse().unwrap())
            .collect();
        let cpu = args.first().copied().unwrap_or(1);
        let table = Table {
            repeats: args.get(1).copied().unwrap_or(5),
        };
        pin(cpu);
        println!(
            "pinned to CPU {cpu}; {} repeats per row; median [min..max] per 64 KiB",
            table.repeats
        );

        let (literal, ratio) = tune();
        println!(
            "data: {:.3} of bytes random literals, rest copies; zlib level 6 ratio {ratio:.2}:1",
            literal
        );
        let plain = texture_like(64 * MIB, literal, 11);

        let dst = anon(POOL);
        let mut d = libdeflater::Decompressor::new();
        for size in SIZES {
            let streams: Vec<Vec<u8>> = plain.chunks(size).map(compress).collect();
            let packed: usize = streams.iter().map(Vec::len).sum();
            let slots = POOL / size;
            table.row(
                &format!("zlib inflate ({:.2}:1)", plain.len() as f64 / packed as f64),
                size,
                || {
                    time(|i| {
                        let out = &mut dst[(i % slots) * size..][..size];
                        black_box(d.zlib_decompress(&streams[i % streams.len()], out).unwrap());
                    })
                },
            );
        }

        let src = anon(POOL);
        for chunk in src.chunks_mut(plain.len()) {
            chunk.copy_from_slice(&plain[..chunk.len()]);
        }
        for size in SIZES {
            let slots = POOL / size;
            table.row("crc32 (libdeflater::Crc)", size, || {
                time(|i| {
                    let mut crc = libdeflater::Crc::new();
                    crc.update(&src[(i % slots) * size..][..size]);
                    black_box(crc.sum());
                })
            });
        }
        for size in SIZES {
            let slots = POOL / size;
            table.row("copy page->page", size, || {
                time(|i| {
                    let (from, to) = (i % slots, (i * 7 + 3) % slots);
                    dst[to * size..][..size].copy_from_slice(&src[from * size..][..size]);
                    black_box(&dst[to * size]);
                })
            });
        }

        let fd = memfd(POOL);
        let file = map(0, POOL, libc::MAP_SHARED | libc::MAP_POPULATE, fd, 0);
        // SAFETY: the mapping just made.
        unsafe { std::slice::from_raw_parts_mut(file as *mut u8, POOL) }
            .chunks_mut(plain.len())
            .for_each(|c| c.copy_from_slice(&plain[..c.len()]));
        let window = map(
            0,
            POOL,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        );
        unmap(window, POOL);
        let shared = libc::MAP_SHARED | libc::MAP_FIXED;
        let alias = |size: usize, flags: i32, touch: bool| {
            let slots = POOL / size;
            move |i: usize| {
                let (at, off) = (window + (i % slots) * size, ((i * 7 + 3) % slots) * size);
                map(at, size, flags, fd, off);
                if touch {
                    for page in (at..at + size).step_by(SMALL) {
                        // SAFETY: mapped just above.
                        black_box(unsafe { std::ptr::read_volatile(page as *const u8) });
                    }
                }
                unmap(at, size);
            }
        };
        for size in SIZES {
            table.row("alias map+unmap, untouched", size, || {
                time(alias(size, shared, false))
            });
            table.row("alias map+read each 4K+unmap", size, || {
                time(alias(size, shared, true))
            });
            table.row("alias map POPULATE+unmap", size, || {
                time(alias(size, shared | libc::MAP_POPULATE, false))
            });
        }
        // Three threads on other CPUs make unmapping flush their TLBs too (shootdown IPIs).
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spinners: Vec<_> = (0..4)
            .filter(|&c| c != cpu)
            .map(|c| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    pin(c);
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        for size in SIZES {
            table.row("alias POPULATE+unmap, 3 threads up", size, || {
                time(alias(size, shared | libc::MAP_POPULATE, false))
            });
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        spinners.into_iter().for_each(|t| t.join().unwrap());

        match uffd::Watch::open() {
            Err(why) => println!("userfaultfd: {why}; written-bit rows skipped"),
            Ok(watch) => {
                for (what, mem) in [("anon", anon(POOL).as_mut_ptr() as usize), ("memfd", file)] {
                    if let Err(why) = watch.register(mem, POOL) {
                        println!("userfaultfd register ({what}): {why}; skipped");
                        continue;
                    }
                    watch.scan(mem, POOL, true).unwrap();
                    for size in SIZES {
                        let slots = POOL / size;
                        let at = |i: usize| mem + (i % slots) * size;
                        table.row(&format!("{what}: scan, none written"), size, || {
                            time(|i| {
                                black_box(watch.scan(at(i), size, false).unwrap());
                            })
                        });
                        table.row(&format!("{what}: scan+rearm, none written"), size, || {
                            time(|i| {
                                black_box(watch.scan(at(i), size, true).unwrap());
                            })
                        });
                        let write = |i: usize| {
                            for page in (at(i)..at(i) + size).step_by(SMALL) {
                                // SAFETY: inside the pool.
                                unsafe { std::ptr::write_volatile(page as *mut u8, i as u8) };
                            }
                        };
                        let plain_slots = POOL / size;
                        table.row("write 1 B/4K, unwatched anon", size, || {
                            time(|i| {
                                let base = dst.as_mut_ptr() as usize + (i % plain_slots) * size;
                                for page in (base..base + size).step_by(SMALL) {
                                    // SAFETY: inside the pool.
                                    unsafe { std::ptr::write_volatile(page as *mut u8, i as u8) };
                                }
                            })
                        });
                        let mut scans = Duration::ZERO;
                        let mut calls = 0u32;
                        table.row(
                            &format!("{what}: rearm, write 1 B/4K (faults)"),
                            size,
                            || {
                                time(|i| {
                                    let started = Instant::now();
                                    black_box(watch.scan(at(i), size, true).unwrap());
                                    scans += started.elapsed();
                                    calls += 1;
                                    write(i);
                                })
                            },
                        );
                        let scan = scans.as_nanos() as f64 / f64::from(calls);
                        println!(
                            "{:<34} {:>6} KiB  {:>11.0} ns/call  {:>9.0} ns/64KiB  (inside the row above)",
                            format!("{what}: scan+rearm, all written"),
                            size / KIB,
                            scan,
                            scan * PAGE64 as f64 / size as f64,
                        );
                    }
                }
            }
        }
    }

    mod uffd {
        use std::io;

        const UFFD_USER_MODE_ONLY: libc::c_int = 1;
        const UFFD_API: u64 = 0xAA;
        const UFFD_FEATURE_WP_UNPOPULATED: u64 = 1 << 13;
        const UFFD_FEATURE_WP_ASYNC: u64 = 1 << 15;
        const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;
        const PAGE_IS_WPALLOWED: u64 = 1;
        const PAGE_IS_WRITTEN: u64 = 1 << 1;
        const PM_SCAN_WP_MATCHING: u64 = 1;
        const WATCHED_AND_WRITTEN: u64 = PAGE_IS_WRITTEN | PAGE_IS_WPALLOWED;

        #[repr(C)]
        struct UffdioApi {
            api: u64,
            features: u64,
            ioctls: u64,
        }
        #[repr(C)]
        struct UffdioRegister {
            start: u64,
            len: u64,
            mode: u64,
            ioctls: u64,
        }
        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        struct PageRegion {
            start: u64,
            end: u64,
            categories: u64,
        }
        #[repr(C)]
        struct PmScanArg {
            size: u64,
            flags: u64,
            start: u64,
            end: u64,
            walk_end: u64,
            vec: u64,
            vec_len: u64,
            max_pages: u64,
            category_inverted: u64,
            category_mask: u64,
            category_anyof_mask: u64,
            return_mask: u64,
        }
        const fn iowr<T>(kind: u8, nr: u8) -> libc::c_ulong {
            (3 << 30)
                | ((size_of::<T>() as libc::c_ulong) << 16)
                | ((kind as libc::c_ulong) << 8)
                | nr as libc::c_ulong
        }
        const UFFDIO_API: libc::c_ulong = iowr::<UffdioApi>(0xAA, 0x3F);
        const UFFDIO_REGISTER: libc::c_ulong = iowr::<UffdioRegister>(0xAA, 0x00);
        const PAGEMAP_SCAN: libc::c_ulong = iowr::<PmScanArg>(b'f', 16);

        pub struct Watch {
            uffd: i32,
            pagemap: i32,
        }

        impl Watch {
            pub fn open() -> io::Result<Watch> {
                let flags = libc::O_CLOEXEC | libc::O_NONBLOCK | UFFD_USER_MODE_ONLY;
                // SAFETY: system calls on descriptors this process owns; the structs are the
                // ones the requests name.
                unsafe {
                    let uffd = libc::syscall(libc::SYS_userfaultfd, flags);
                    if uffd < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let uffd = uffd as i32;
                    let mut api = UffdioApi {
                        api: UFFD_API,
                        features: UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED,
                        ioctls: 0,
                    };
                    if libc::ioctl(uffd, UFFDIO_API, &mut api) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let pagemap = libc::open(
                        c"/proc/self/pagemap".as_ptr(),
                        libc::O_RDONLY | libc::O_CLOEXEC,
                    );
                    if pagemap < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Watch { uffd, pagemap })
                }
            }

            pub fn register(&self, at: usize, len: usize) -> io::Result<()> {
                let mut arg = UffdioRegister {
                    start: at as u64,
                    len: len as u64,
                    mode: UFFDIO_REGISTER_MODE_WP,
                    ioctls: 0,
                };
                // SAFETY: the struct the request names.
                if unsafe { libc::ioctl(self.uffd, UFFDIO_REGISTER, &mut arg) } < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }

            pub fn scan(&self, at: usize, len: usize, rearm: bool) -> io::Result<usize> {
                let mut regions = [PageRegion::default(); 64];
                let (mut from, end, mut pages) = (at, at + len, 0);
                while from < end {
                    let mut arg = PmScanArg {
                        size: size_of::<PmScanArg>() as u64,
                        flags: if rearm { PM_SCAN_WP_MATCHING } else { 0 },
                        start: from as u64,
                        end: end as u64,
                        walk_end: 0,
                        vec: regions.as_mut_ptr() as u64,
                        vec_len: regions.len() as u64,
                        max_pages: 0,
                        category_inverted: 0,
                        category_mask: WATCHED_AND_WRITTEN,
                        category_anyof_mask: 0,
                        return_mask: WATCHED_AND_WRITTEN,
                    };
                    // SAFETY: the struct the request names; `vec` holds `vec_len` regions.
                    let n = unsafe { libc::ioctl(self.pagemap, PAGEMAP_SCAN, &mut arg) };
                    if n < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    for r in &regions[..n as usize] {
                        pages += (r.end - r.start) as usize / super::SMALL;
                    }
                    if arg.walk_end as usize <= from {
                        return Err(io::Error::from_raw_os_error(libc::EIO));
                    }
                    from = arg.walk_end as usize;
                }
                Ok(pages)
            }
        }
    }
}
