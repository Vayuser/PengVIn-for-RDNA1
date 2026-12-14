fn main() {
    use std::fs::File;
    use std::os::fd::{FromRawFd, IntoRawFd};
    use std::time::Instant;
    use pengvin_linux::mem::{self, Access, Kind, Owner, Pages, Place, Store};

    const K64: usize = 64 << 10;
    const GRAIN: usize = 2 << 20;
    const SPACE: usize = 8 << 30;
    const STORE: usize = 1 << 30;
    const OPS: usize = 200_000;
    let slots = SPACE / K64;
    let order: Vec<usize> = (0..OPS)
        .scan(12345u64, |x, _| {
            *x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            Some((*x >> 33) as usize % slots)
        })
        .collect();

    let pages = |whole: bool| -> Store {
        // SAFETY: the name is a NUL-terminated literal; `from_raw_fd` takes the memfd just created,
        // once it is one, which nothing else owns.
        let file = unsafe {
            let fd = libc::memfd_create(c"mem_bench".as_ptr(), 0);
            assert!(fd >= 0);
            File::from_raw_fd(fd)
        };
        file.set_len(STORE as u64).unwrap();
        mem::store(Pages {
            kind: Kind::Ram,
            fd: file.into_raw_fd(),
            ours: true,
            bytes: STORE,
            grain: GRAIN,
            offsets: (0..STORE / GRAIN)
                .map(|page| Some((page * GRAIN) as u64))
                .collect(),
            whole,
            window: false,
        })
        .expect("a store of 1 GiB")
    };
    let (anywhere, from_its_start) = (pages(false), pages(true));

    let base = mem::reserve(Place::Anywhere, SPACE, K64, Owner::Title).expect("8 GiB of addresses");
    let run = |what: &str, store: Option<(Store, Access)>, pages: usize| {
        let len = pages * K64;
        let started = Instant::now();
        for &slot in &order {
            let at = base + (slot % (slots - pages)) * K64;
            match store {
                Some((store, access)) => {
                    let offset = (slot * K64 % (STORE - len)) as u64;
                    mem::map(at, len, store, offset, access).unwrap();
                    mem::unmap(at, len).unwrap();
                }
                None => {
                    mem::commit(at, len, Access::ReadWrite).unwrap();
                    mem::decommit(at, len).unwrap();
                }
            }
        }
        let ns = started.elapsed().as_nanos() as f64 / (2 * OPS) as f64;
        println!("{what:<66} {ns:>9.0} ns per call");
    };

    println!(
        "{OPS} pairs of calls, 64 KiB slots scattered over {} GiB, a store of 2 MiB pages",
        SPACE >> 30
    );
    let shown = Some((anywhere, Access::None));
    run(
        "store pages for the card alone, 1 x 64 KiB (table only)",
        shown,
        1,
    );
    run(
        "store pages for the card alone, 16 x 64 KiB (table only)",
        shown,
        16,
    );
    let mapped = Some((anywhere, Access::ReadWrite));
    run(
        "store pages that map from any offset, 1 x 64 KiB (mmap)",
        mapped,
        1,
    );
    run(
        "store pages that map from any offset, 16 x 64 KiB (mmap)",
        mapped,
        16,
    );
    let moved = Some((from_its_start, Access::ReadWrite));
    run(
        "store pages that map from their start, 1 x 64 KiB (mmap, mremap, munmap)",
        moved,
        1,
    );
    run(
        "store pages that map from their start, 16 x 64 KiB (mmap, mremap, munmap)",
        moved,
        16,
    );
    run("anonymous pages, 1 x 64 KiB (mmap)", None, 1);
    run("anonymous pages, 16 x 64 KiB (mmap)", None, 16);

    for slot in (0..slots).step_by(2) {
        let offset = (slot * K64 % STORE) as u64;
        mem::map(base + slot * K64, K64, anywhere, offset, Access::None).unwrap();
    }
    println!("\nwith {slots} runs in the table");
    run(
        "store pages for the card alone, 1 x 64 KiB (table only)",
        shown,
        1,
    );
    let started = Instant::now();
    for &slot in &order {
        std::hint::black_box(mem::query(base + slot * K64 + 100));
    }
    let ns = started.elapsed().as_nanos() as f64 / OPS as f64;
    println!("{:<66} {ns:>9.0} ns per call", "query");
}
