//! Retail pager ABI for the provider-backed owner.

use super::held::Holder;
use super::{
    Counters, StreamPagerOwner,
    backing::{ProviderBacking, Refusal},
    ledger::Switches,
    map_len,
};
use std::ops::Range;
use std::sync::{Mutex, OnceLock};
use pengvin_game::hooks::{StreamPager, StreamedChunks};
use pengvin_gpu::pager_vram::{self, Pressure};
use pengvin_loader::replace::{Call, Entry};

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// Window A as the owner took it, set before the windows are published to the title: read
/// without a lock by the call sites that must tell the owner's addresses from the stock slab's.
static ARENA: OnceLock<Range<usize>> = OnceLock::new();

/// Tiny-slab page marks skipped for chunks the owner handed out (`mark_tiny`).
static MARKS_SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The stock slab free, and the frees of the owner's chunks that reached it by another way than
/// the hooked tiny return (`slab_free`).
static STOCK_SLAB_FREE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SLAB_FREES_CAUGHT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Runtime {
    base: usize,
    pager: &'static StreamPager,
    streamed: &'static StreamedChunks,
    drift: crate::settings::PagerDrift,
    owner: Mutex<Option<StreamPagerOwner<ProviderBacking>>>,
}

/// The process's exit code when NV05 refuses the boot windows.
const REFUSED_EXIT: i32 = 3;

fn boot_windows(a: usize, b: usize, size: usize) -> Result<(Range<usize>, Range<usize>), Refusal> {
    let window = |at: usize| {
        (at != 0 && size != 0)
            .then(|| at.checked_add(size).map(|end| at..end))
            .flatten()
            .ok_or(Refusal::Missing)
    };
    Ok((window(a)?, window(b)?))
}

/// The cap on the pager's kept backing: the title's own pool (what its pager maps for good: the
/// pool size its init is asked for, else its budget counter, else the window) and a quarter more,
/// for the space the allocator's power-of-two blocks and the two kinds' ends leave between hand-
/// outs. Past it, unused blocks are given back (each a hide at both windows and a pool freed).
fn backing_cap(pool_size: u64, budget: u64, window: usize) -> usize {
    let plausible = |bytes: u64| bytes != 0 && bytes <= window as u64;
    let base = [pool_size, budget]
        .into_iter()
        .find(|&bytes| plausible(bytes))
        .map_or(window, |bytes| bytes as usize);
    base.saturating_add(base / 4).min(window)
}

/// The hooks are placed before any title thread runs, so the stock pager cannot take over: a
/// refusal ends the process, named, without unwinding through the title's call.
fn refuse(refusal: Refusal, a: usize, b: usize, size: usize) -> ! {
    tracing::error!(
        check = ?refusal,
        a = %format_args!("{a:#x}"),
        b = %format_args!("{b:#x}"),
        size = %format_args!("{size:#x}"),
        code = REFUSED_EXIT,
        "NV05 refused the pager boot windows: {refusal}; the process ends"
    );
    pengvin_core::logging::flush();
    std::process::exit(REFUSED_EXIT)
}

impl Runtime {
    fn addr(&self, rva: usize) -> usize {
        self.base + rva
    }

    // These globals are checked against the mapped image before installation.
    // The init call owns window publication. Counters use the title's pager lock.
    fn read(&self, rva: usize) -> usize {
        unsafe { (self.addr(rva) as *const usize).read_volatile() }
    }

    fn write(&self, rva: usize, value: usize) {
        unsafe { (self.addr(rva) as *mut usize).write_volatile(value) }
    }

    fn init(&self, window_size: u64, pool_size: u64) -> bool {
        let mut slot = self.owner.lock().unwrap();
        let p = self.pager;
        if slot.is_some() {
            return false;
        }
        assert_eq!(self.read(p.window_a), 0, "NV05 found a stock pager window");
        assert_eq!(
            self.read(p.pool_handle),
            0,
            "NV05 found a stock physical pool"
        );

        // Retail init at 0x1e6c173 reads boot window B between A and size.
        let (a, b, size) = (
            self.read(p.prereserved),
            self.read(p.prereserved_b),
            self.read(p.prereserved_size),
        );
        tracing::info!(
            a = %format_args!("{a:#x}"),
            b = %format_args!("{b:#x}"),
            size = %format_args!("{size:#x}"),
            "NV05 pager boot arguments"
        );
        let owner = match boot_windows(a, b, size).and_then(|(cpu, card)| {
            let budget = self.read(p.budget) as u64;
            let cap = backing_cap(pool_size, budget, size);
            tracing::info!(
                window_size_mib = window_size >> 20,
                pool_mib = pool_size >> 20,
                budget_mib = budget >> 20,
                grain_mib = super::backing::GRAIN >> 20,
                cap_mib = cap >> 20,
                "NV05 pager backing: made once per block and kept, held to this cap"
            );
            StreamPagerOwner::from_windows(cpu, card, cap)
        }) {
            Ok(owner) => owner,
            Err(refusal) => {
                drop(slot);
                refuse(refusal, a, b, size)
            }
        };

        let mut owner = owner;
        if self.drift == crate::settings::PagerDrift::Off && a == b {
            tracing::warn!("NV05 pager: CPU and GPU share one window, keeping placed chunks in RAM");
        } else {
            assert!(
                owner.keep_kinds_apart(Box::new(reuse_fence)) && owner.pager.host_mut().place_in_vram(),
                "NV05 could not keep placed chunks apart in card memory (one shared window, or a hand-out already made)"
            );
            super::ledger::set_switches(Switches { vram: true, drift: self.drift });
            println!("pager vram     placed chunks in card memory, the title's writes into them told");
            tracing::info!("NV05 pager: placed chunks in card memory at window B");
        }
        let _ = ARENA.set(a..a + size);
        let _ = ALLOCATIONS.set(owner.allocations.clone());
        *slot = Some(owner);
        self.write(p.window_size, size);
        self.write(p.window_b, b);
        self.write(p.window_a, a);
        tracing::info!(a, b, size, "NV05 pager registered under the default feed");
        if super::ledger::on() {
            // The pager places what both windows hold (A the CPU's RAM, B's placed blocks card
            // memory it fills): residency leaves them, or it moves RAM pages the CPU reads to the
            // card when the card reads chunks in them (an external allocation's, in a CPU block).
            pengvin_gpu::um::placed_by_owner(a, size);
            pengvin_gpu::um::placed_by_owner(b, size);
            // The card copies placed chunks from window A (`pengvin_gpu::pager_vram::place`), so
            // it is shown A too: the title asked for A without GPU access, and a CPU-only range
            // stays out of the card's page table. Before the first block, so each is shown there
            // as it is made.
            let why = "pager vram: the card copies placed chunks from window A";
            pengvin_gpu::um::cpu_only_gone(a, size, why);
            super::ledger::set_context(self.streamed, a..a + size, b);
        }
        super::stats::start(stats_sample);
        start_trimmer();
        start_pool_maker();
        true
    }

    fn with_owner<T>(
        &self,
        who: super::held::Holder,
        f: impl FnOnce(&mut StreamPagerOwner<ProviderBacking>, &mut TitleCounters<'_>) -> T,
    ) -> T {
        let lock = self.addr(self.pager.lock);
        let take: extern "win64" fn(usize) =
            unsafe { std::mem::transmute(self.addr(self.pager.lock_fn)) };
        let give: extern "win64" fn(usize) =
            unsafe { std::mem::transmute(self.addr(self.pager.unlock_fn)) };
        struct Unlock(usize, extern "win64" fn(usize));
        impl Drop for Unlock {
            fn drop(&mut self) {
                (self.1)(self.0);
            }
        }
        let asked = std::time::Instant::now();
        take(lock);
        let _unlock = Unlock(lock, give);
        let titled = std::time::Instant::now();
        let mut guard = self.owner.lock().unwrap();
        let owned = std::time::Instant::now();
        let owner = guard.as_mut().expect("NV05 pager has not been initialised");
        let out = f(owner, &mut TitleCounters(self));
        // The stock block allocator's totals, kept as it kept them under this lock: the title
        // may read them through a pointer.
        let [bytes, waste] = owner.stock_totals();
        self.write(self.pager.block_totals[0], bytes as usize);
        self.write(self.pager.block_totals[1], waste as usize);
        drop(guard);
        super::held::count(who, asked, titled, owned, std::time::Instant::now());
        out
    }
}

/// What pre-growth makes at load, by kind: about the CPU's footprint at the first tour stop (1 GiB)
/// and 1.5 GiB of the GPU's. More GPU blocks grown ahead were pinned by one mapped reserved page
/// each (bench of 20261210-010412: 983 such blocks, 1,966 MiB, at the first stop), and a block or a
/// page pool from the stock now costs a title thread a few us a page.
const PREGROW: [(pengvin_game::pager::Kind, usize); 2] = [
    (pengvin_game::pager::Kind::Cpu, 1 << 30),
    (pengvin_game::pager::Kind::Gpu, 3 << 29),
];

fn load_stock(runtime: &Runtime) -> usize {
    if pengvin_gpu::device_vendor_id() != Some(0x1002) {
        return 0;
    }
    let (backed, cap) = {
        let owner = super::held::hold(Holder::Grow, &runtime.owner);
        let Some(owner) = owner.as_ref() else {
            return 0;
        };
        owner.pager.host().backed()
    };
    let available = crate::run::plan::available_ram_mib()
        .saturating_sub(crate::settings::get().run.keep_free.mib());
    extra_stock_blocks(backed, cap, (available as usize) << 20, super::ledger::on())
}

/// Blocks to make past [`super::backing::STOCK_TARGET`] at load; `available` excludes `keep_free`.
fn extra_stock_blocks(backed: usize, cap: usize, available: usize, ledger: bool) -> usize {
    let [pages, blocks] = super::backing::STOCK_TARGET;
    let base = pages * super::PAGE + blocks * super::backing::GRAIN;
    let spare = available.saturating_sub(base);
    // 4.25 GiB: a 5 GiB ceiling left over 650 ready blocks unused at the end of the benchmark.
    let (footprint, room) = if ledger {
        ((cap / 2).min(4 << 30), spare / 4)
    } else {
        ((cap / 3 * 2).min(17 << 28), spare - spare / 4)
    };
    let held = backed + blocks * super::backing::GRAIN;
    footprint.saturating_sub(held).min(room) / super::backing::GRAIN
}

/// The pool maker: a thread of ours that, while the title loads, makes and shows whole the blocks
/// the first stops will commit to (CPU blocks from the bottom of the window, GPU blocks from the
/// top), then keeps the stock of ready pools topped up, so that no pool is made on a title thread.
/// One block per hold of the owner's lock, never the title's.
fn start_pool_maker() {
    let spawned = std::thread::Builder::new()
        .name("pengvin-pager-pools".into())
        .spawn(|| {
            let runtime = loop {
                if let Some(runtime) = RUNTIME.get() {
                    break runtime;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            };
            let started = std::time::Instant::now();
            let vram = super::ledger::on();
            if vram {
                let pager_card = crate::settings::decided().pager_card.is_on();
                pager_vram::refresh_budget(pager_card);
                start_vram_reclaimer(runtime, pager_card);
            }
            let mut grown = [0usize; 2];
            let mut stopped = [false; 2];
            loop {
                let mut progressed = false;
                for (i, &(kind, target)) in PREGROW.iter().enumerate() {
                    // Four GPU blocks for each CPU block, as the footprints are shared.
                    for _ in 0..if i == 0 { 1 } else { 4 } {
                        if grown[i] >= target || stopped[i] {
                            break;
                        }
                        if vram && kind == pengvin_game::pager::Kind::Gpu && !pager_vram::can_pregrow() {
                            stopped[i] = true;
                            break;
                        }
                        let mut owner = super::held::hold(Holder::Grow, &runtime.owner);
                        let Some(owner) = owner.as_mut() else { break };
                        if owner.pager.host_mut().pregrow(kind) {
                            grown[i] += super::backing::GRAIN;
                            progressed = true;
                        } else {
                            stopped[i] = true;
                        }
                    }
                }
                if !progressed {
                    break;
                }
            }
            let extra = load_stock(runtime);
            let mut stock = super::backing::StockPlan::new(
                pengvin_gpu::device_generation(),
                crate::settings::get().run.rdna1_adaptive_stock,
            );
            stock.refill(extra);
            let ([_, ready], _) = super::backing::stock_counts();
            tracing::info!(
                cpu_mib = grown[0] >> 20,
                gpu_mib = grown[1] >> 20,
                ready_mib = (ready * super::backing::GRAIN) >> 20,
                ms = started.elapsed().as_millis() as u64,
                "NV05: the backing is grown ahead of the hand-outs"
            );
            loop {
                if stock.refill(0) == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        });
    if let Err(why) = spawned {
        tracing::warn!(%why, "NV05: the pool maker's thread could not start");
    }
}

const RESERVE_EVERY: std::time::Duration = std::time::Duration::from_millis(100);
const RECLAIM_TICKS: u32 = 5;
const RECLAIM_PER_HOLD: usize = 8;
const RECLAIM_PER_TICK: usize = 64;

fn start_vram_reclaimer(runtime: &'static Runtime, pager_card: bool) {
    let spawned = std::thread::Builder::new()
        .name("pengvin-pager-reclaim".into())
        .spawn(move || {
            let mut tick = 0u32;
            let mut prev_pressure = Pressure::Tight;
            loop {
                std::thread::sleep(RESERVE_EVERY);
                // Return slabs whose blocks finished retiring since the last tick before sampling
                // VRAM, so `refresh_budget` sees the freed memory right away.
                if prev_pressure != Pressure::Open {
                    pager_vram::release_free_slabs(0, usize::MAX);
                }
                let pressure = pager_vram::refresh_budget(pager_card);
                prev_pressure = pressure;
                let keep = if pressure == Pressure::Open { pager_vram::SPARE_BLOCKS } else { 0 };
                tick = (tick + 1) % RECLAIM_TICKS;
                if pressure != Pressure::Open || tick == 0 {
                    let mut left = RECLAIM_PER_TICK;
                    while left != 0 {
                        let most = left.min(RECLAIM_PER_HOLD);
                        let unbound = {
                            let mut owner = super::held::hold(Holder::Reclaim, &runtime.owner);
                            let Some(owner) = owner.as_mut() else { break };
                            owner.pager.host_mut().reclaim_vram(std::time::Instant::now(), most, pressure)
                        };
                        if unbound < most {
                            break;
                        }
                        left -= unbound;
                    }
                    pager_vram::release_free_slabs(keep, usize::MAX);
                }
                if keep != 0 {
                    pager_vram::keep_free(keep);
                }
            }
        });
    if let Err(why) = spawned {
        tracing::warn!(%why, "pager vram: the card-memory reclaimer's thread could not start");
    }
}

/// The trimmer: a thread of ours that gives unused backing back once the footprint is past its
/// cap, down to nine tenths of it, idle longest first: each pool is taken out under the owner's
/// lock and hidden and freed with no lock held (a show over it meanwhile waits for the hide).
fn start_trimmer() {
    let spawned = std::thread::Builder::new()
        .name("pengvin-pager-trim".into())
        .spawn(|| {
            let runtime = loop {
                if let Some(runtime) = RUNTIME.get() {
                    break runtime;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            };
            let over = |target_tenths: usize| {
                let owner = super::held::hold(Holder::Trim, &runtime.owner);
                owner.as_ref().is_some_and(|owner| {
                    let (backed, cap) = owner.pager.host().backed();
                    backed > cap / 10 * target_tenths
                })
            };
            loop {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if !over(10) {
                    continue;
                }
                while over(9) {
                    let candidates = {
                        let owner = super::held::hold(Holder::Trim, &runtime.owner);
                        let Some(owner) = owner.as_ref() else { break };
                        owner.pager.host().trim_candidates(64)
                    };
                    if candidates.is_empty() {
                        break;
                    }
                    for victim in candidates {
                        if !over(9) {
                            break;
                        }
                        // Taken out under the owner's lock, hidden and freed outside it: a title
                        // thread never waits behind a hide (bench of 20261210-002630: title frees
                        // waited 1.7 s a window for trims done under the lock).
                        let detached = {
                            let mut owner = super::held::hold(Holder::Trim, &runtime.owner);
                            let Some(owner) = owner.as_mut() else { break };
                            owner.pager.host_mut().detach(victim)
                        };
                        let Some(detached) = detached else { continue };
                        let started = std::time::Instant::now();
                        let retired =
                            super::backing::retire(&mut super::backing::UnifiedMemory, detached);
                        let now = std::time::Instant::now();
                        super::held::count(Holder::Hide, started, started, started, now);
                        if let Err(detached) = retired {
                            let mut owner = super::held::hold(Holder::Trim, &runtime.owner);
                            if let Some(owner) = owner.as_mut() {
                                owner.pager.host_mut().reattach(*detached);
                            }
                        }
                    }
                }
            }
        });
    if let Err(why) = spawned {
        tracing::warn!(%why, "NV05: the backing trimmer's thread could not start");
    }
}

/// The reuse fence of a placed chunk given back now (card memory): passed once the
/// queue submissions active now have finished (the card may still read the chunk's card memory
/// in them) and the uploads of title writes taken by now are done (one may still write there).
fn reuse_fence() -> super::Passed {
    struct Mark(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Mark {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let upto = pengvin_gpu::pager_vram::uploads_taken();
    pengvin_gpu::pager_vram::after_active_submits(Mark(finished.clone()));
    Box::new(move || {
        finished.load(std::sync::atomic::Ordering::Acquire)
            && pengvin_gpu::pager_vram::uploads_done_through(upto)
    })
}

/// What the `stats: pager` line reads: the owner under its own lock only (never the title's, which
/// a title thread holds while it waits for this lock), and the title's counters as they stand.
fn stats_sample() -> Option<super::stats::Sample> {
    let runtime = RUNTIME.get()?;
    let (census, backing, range_bytes, stock_totals) = {
        let owner = super::held::hold(Holder::Stats, &runtime.owner);
        let owner = owner.as_ref()?;
        (
            owner.census(),
            owner.pager.host().counts(),
            owner.range_bytes(),
            owner.stock_totals(),
        )
    };
    let p = runtime.pager;
    Some(super::stats::Sample {
        census,
        backing,
        leases: pengvin_hle::dstorage_pager_leases(),
        marks_skipped: MARKS_SKIPPED.load(std::sync::atomic::Ordering::Relaxed),
        slab_frees_caught: SLAB_FREES_CAUGHT.load(std::sync::atomic::Ordering::Relaxed),
        releases_refused: RELEASES_REFUSED
            .each_ref()
            .map(|n| n.load(std::sync::atomic::Ordering::Relaxed)),
        twin_notices: pengvin_hle::dstorage_pager_twin_notices(),
        b_destinations: pengvin_hle::dstorage_pager_cpu_views(),
        busy_asked: BUSY_ASKED.load(std::sync::atomic::Ordering::Relaxed),
        busy_yes: BUSY_YES.load(std::sync::atomic::Ordering::Relaxed),
        mapping_ops: MAPPING_OPS
            .each_ref()
            .map(|n| n.load(std::sync::atomic::Ordering::Relaxed)),
        range_bytes,
        stock_totals,
        stock: super::backing::stock_counts(),
        ranges: RANGES
            .each_ref()
            .map(|n| n.load(std::sync::atomic::Ordering::Relaxed)),
        used: runtime.read(p.used) as u64,
        budget: runtime.read(p.budget) as u64,
        peak: runtime.read(p.peak) as u64,
        fds: None,
        maps: None,
        windows: {
            let a = ARENA.get().map_or((0, 0), |arena| (arena.start, arena.end));
            let b = runtime.read(p.window_b);
            [a, (b, b + (a.1 - a.0))]
        },
        maps_in: [0; 2],
        held: super::held::read(),
        map_times: super::backing::map_times(),
    })
}

struct TitleCounters<'a>(&'a Runtime);

impl Counters for TitleCounters<'_> {
    fn used(&self) -> u64 {
        self.0.read(self.0.pager.used) as u64
    }

    fn set_used(&mut self, used: u64) {
        self.0.write(self.0.pager.used, used as usize);
    }

    fn budget(&self) -> u64 {
        self.0.read(self.0.pager.budget) as u64
    }

    fn starve(&mut self) {
        unsafe { (self.0.addr(self.0.pager.starved) as *mut u8).write_volatile(1) }
    }

    fn peak(&mut self) {
        let peak = self.0.pager.peak;
        self.0
            .write(peak, self.0.read(peak).max(self.used() as usize));
    }
}

/// The retail ABI supplies a live header followed by the declared chunks.
/// The caller must own the resulting slice for the duration of the callback.
unsafe fn resource_map_len(map: *const u8) -> usize {
    assert!(!map.is_null(), "NV05 received a null resource map");
    let counts = unsafe { std::slice::from_raw_parts(map, 2) };
    map_len(counts).unwrap()
}

extern "win64" fn init(window_size: u64, pool_size: u64) -> u64 {
    u64::from(RUNTIME.get().unwrap().init(window_size, pool_size))
}

extern "win64" fn alloc_map(_commands: usize, map: *mut u8) -> u64 {
    // The chunk an external request's or a texture dictionary's allocation announced on this
    // thread: the card never reads it from its own memory, so it goes to a CPU block.
    let ram = if super::ledger::on() {
        // SAFETY: the map the title passed, live for this call.
        let bytes = unsafe { std::slice::from_raw_parts(map, resource_map_len(map)) };
        super::external::takes_map(bytes)
    } else {
        None
    };
    let in_ram = ram.is_some();
    let given = RUNTIME
        .get()
        .unwrap()
        .with_owner(Holder::Alloc, |owner, counters| {
            let len = unsafe { resource_map_len(map) };
            let bytes = unsafe { std::slice::from_raw_parts_mut(map, len) };
            u64::from(owner.allocate(counters, bytes, in_ram))
        });
    if given != 0
        && let Some(store) = ram
    {
        // SAFETY: the map the title passed, live for this call.
        let bytes = unsafe { std::slice::from_raw_parts(map, resource_map_len(map)) };
        let size = super::ledger::map_chunks(bytes).iter().map(|&(_, size)| size as u64).sum();
        super::external::handed_out_in_ram(store, false, size);
    }
    if given != 0 {
        // SAFETY: the map the title passed, live for this call, its destinations just written.
        let bytes = unsafe { std::slice::from_raw_parts(map, resource_map_len(map)) };
        super::lifetimes::handed(bytes, in_ram);
    }
    if given != 0 && super::ledger::on() {
        // SAFETY: the map the title passed, live for this call, its destinations just written.
        let bytes = unsafe { std::slice::from_raw_parts(map, resource_map_len(map)) };
        // A map's physical chunks (after its virtual ones) go to blocks in card memory, but an
        // external allocation's and a texture dictionary's.
        let virtuals = usize::from(bytes[0]);
        for (i, (at, size)) in super::ledger::map_chunks(bytes).into_iter().enumerate() {
            super::ledger::handed_out(at, size, i >= virtuals && !in_ram);
        }
    }
    given
}

extern "win64" fn free_map(_commands: usize, map: *const u8) {
    // SAFETY: as in `alloc_map`.
    super::lifetimes::freed(unsafe { std::slice::from_raw_parts(map, resource_map_len(map)) });
    if super::ledger::on() {
        // SAFETY: as in `alloc_map`; the chunks stay the title's until the owner takes them.
        let bytes = unsafe { std::slice::from_raw_parts(map, resource_map_len(map)) };
        for (at, size) in super::ledger::map_chunks(bytes) {
            super::ledger::releasing(at, size);
        }
    }
    RUNTIME
        .get()
        .unwrap()
        .with_owner(Holder::Free, |owner, counters| {
            let len = unsafe { resource_map_len(map) };
            let bytes = unsafe { std::slice::from_raw_parts(map, len) };
            let report = owner.release(counters, bytes);
            tell_refused_release(bytes, report.as_ref(), owner);
        });
}

/// Releases with a chunk left with the owner, chunks so left, and null chunks skipped.
static RELEASES_REFUSED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// A release the owner did not take whole is survived: each chunk that names a live hand-out as
/// it was given went back, and each other one is left with the owner, which only leaks it (the
/// title's used count keeps it too), where acting on it could hand out bytes the title still
/// uses. It is logged whole (the map's header and chunks, why each was left, what the owner
/// holds there) the first 32 times and then at powers of two.
fn tell_refused_release(
    map: &[u8],
    report: Option<&super::ReleaseReport>,
    owner: &StreamPagerOwner<ProviderBacking>,
) {
    use std::sync::atomic::Ordering::Relaxed;
    let refused: Vec<_> = report
        .map(|r| {
            r.refused
                .iter()
                .filter(|c| c.why != super::Refused::Null)
                .collect()
        })
        .unwrap_or_default();
    let nulls = report.map_or(0, |r| r.refused.len() - refused.len());
    RELEASES_REFUSED[2].fetch_add(nulls as u64, Relaxed);
    if report.is_some() && refused.is_empty() {
        return;
    }
    RELEASES_REFUSED[1].fetch_add(refused.len().max(1) as u64, Relaxed);
    let n = RELEASES_REFUSED[0].fetch_add(1, Relaxed) + 1;
    if n > 32 && !n.is_power_of_two() {
        return;
    }
    let chunks: Vec<String> = super::map_chunks(map)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, (at, size))| format!("{i}:{at:#x}+{size:#x}"))
        .collect();
    let left: Vec<String> = refused
        .iter()
        .map(|c| {
            let holder = c.holder.map_or_else(
                || "nothing".to_owned(),
                |h| {
                    format!(
                        "{}{} {:#x}+{:#x} (size {:#x})",
                        if h.gpu { "physical" } else { "virtual" },
                        if h.tiny { " tiny" } else { "" },
                        h.start,
                        h.len,
                        h.size
                    )
                },
            );
            format!(
                "{}:{:#x}+{:#x} {} {:?}, the owner holds {holder}",
                c.index,
                c.at,
                c.size,
                if c.gpu { "physical" } else { "virtual" },
                c.why
            )
        })
        .collect();
    tracing::error!(
        times = n,
        virtuals = map[0],
        physicals = map[1],
        page_count = u16::from_le_bytes([map[2], map[3]]),
        returned = report.map_or(0, |r| r.returned),
        chunks = %chunks.join(" "),
        left = %if report.is_some() { left.join("; ") } else { "the map could not be read".to_owned() },
        handouts = owner.live.len(),
        "NV05: a resource release named chunks the owner does not hold as given; those are left with the owner"
    );
}

/// The window-B address of `a` in window A, as the stock range functions give and take it.
fn window_b_of(runtime: &Runtime, a: usize) -> usize {
    let p = runtime.pager;
    a.wrapping_sub(runtime.read(p.window_a))
        .wrapping_add(runtime.read(p.window_b))
}

/// In place of the stock range allocator (`+0x43c4830`): a physical hand-out outside the
/// streaming budget, backed at both windows, given as its window-B address; 0 when refused, which
/// its callers test. The operation-2 mapping its caller records next is a no-op
/// (`record_mapping`): the range is already shown.
extern "win64" fn allocate_range(size: u64) -> u64 {
    let runtime = RUNTIME.get().unwrap();
    let at = runtime.with_owner(Holder::Range, |owner, counters| {
        let at = owner.allocate_range(counters, size, |host| host.reserve_next());
        // A reserve the block path did not take (a refused hand-out) is not left for the next.
        owner.pager.host_mut().clear_reserve();
        at
    });
    RANGES[usize::from(at.is_none())].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Some(a) = at {
        super::ledger::handed_out(a, size as usize, false);
    }
    at.map_or(0, |a| window_b_of(runtime, a) as u64)
}

/// In place of the stock range free (`+0x41dbe0`), given the window-B address.
extern "win64" fn free_range(at: u64, size: u64) {
    let runtime = RUNTIME.get().unwrap();
    let p = runtime.pager;
    let a = (at as usize)
        .wrapping_sub(runtime.read(p.window_b))
        .wrapping_add(runtime.read(p.window_a));
    RANGES[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    super::ledger::releasing(a, size as usize);
    runtime.with_owner(Holder::RangeFree, |owner, counters| {
        let report = owner.release_range(counters, a, size);
        let mut map = [0u8; 40];
        map[1] = 1;
        map[24..32].copy_from_slice(&(a as u64).to_le_bytes());
        map[32..40].copy_from_slice(&size.to_le_bytes());
        tell_refused_release(&map, Some(&report), owner);
    });
}

/// The owner's allocation table, for questions asked without the title's pager lock.
static ALLOCATIONS: OnceLock<std::sync::Arc<pengvin_hle::PagerAllocations>> = OnceLock::new();

/// In place of the stock in-flight question (`+0x4fd2870`). The stock answer comes from per-page
/// counts that only reads through page lists raise, and NV05 makes no page lists (the probe
/// answers 0), so the stock pager would answer "not busy" here: so does this. Our own safety does
/// not depend on it: a hand-out the title gives back while a DirectStorage lease still writes into
/// it is not handed out again until the lease drains (`PagerAllocations::retire`). Whether a hold
/// was out is still counted (`busy_yes`), for the stats line.
extern "win64" fn range_busy(at: usize, len: usize) -> bool {
    let (Some(runtime), Some(allocations)) = (RUNTIME.get(), ALLOCATIONS.get()) else {
        return false;
    };
    let p = runtime.pager;
    let (a, b, size) = (
        runtime.read(p.window_a),
        runtime.read(p.window_b),
        runtime.read(p.window_size),
    );
    let start = if (b..b + size).contains(&at) {
        at - b + a
    } else if (a..a + size).contains(&at) {
        at
    } else {
        return false;
    };
    BUSY_ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if allocations.busy(start..start.saturating_add(len.max(1))) {
        BUSY_YES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    false
}

/// In-flight questions about window ranges where a hold was out (answered "not busy" all the same).
static BUSY_YES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static BUSY_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Ranges handed to the title's GPU sub-allocator, refused, and given back.
static RANGES: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

extern "win64" fn span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// The stock journal's counters size scratch storage for consuming its
/// physical page operations. With provider mappings there are no operations
/// to journal. Preserve the title's empty cursor and counts.
#[repr(C)]
struct MappingJournal {
    start: usize,
    cursor: usize,
    end: usize,
    cpu_entries: u32,
    pool_pages: u32,
    card_runs: u32,
}

impl MappingJournal {
    fn is_empty(&self) -> bool {
        self.start == self.cursor
            && self.cursor <= self.end
            && self.cpu_entries == 0
            && self.pool_pages == 0
            && self.card_runs == 0
    }
}

extern "win64" fn record_mapping(journal: *const MappingJournal, op: u32, at: usize, len: usize) {
    let runtime = RUNTIME.get().unwrap();
    assert_eq!(
        runtime.read(runtime.pager.pool_handle),
        0,
        "NV05 found a stock physical pool"
    );
    assert!(!journal.is_null(), "NV05 received a null mapping journal");
    // The stock writer takes this same lock before touching the command context.
    runtime.with_owner(Holder::Mapping, |owner, _| {
        assert!(
            unsafe { &*journal }.is_empty(),
            "NV05 found pending stock page operations"
        );
        // Operations 1 and 2 map pool pages at the range (+0x221bad0 takes pages from the pool
        // for them), 3 to 5 unmap: the range's pages are backed or let go accordingly.
        let p = runtime.pager;
        let (a, b, size) = (
            runtime.read(p.window_a),
            runtime.read(p.window_b),
            runtime.read(p.window_size),
        );
        let start = if (b..b + size).contains(&at) && a != b {
            at - b + a
        } else {
            at
        };
        let map = matches!(op, 1 | 2);
        if matches!(op, 1..=5) {
            let changed = owner.pager.host_mut().map_pages(start, len, map);
            MAPPING_OPS[usize::from(!map)].fetch_add(changed, std::sync::atomic::Ordering::Relaxed);
        }
    });
}

/// Pages of reserved ranges backed and let go through the title's recorded mappings.
static MAPPING_OPS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The call at 0x50142ac sets the slab's class byte before the call and
/// ORs its pending-page byte into the map allocator's result afterward.
/// A provider-backed hand-out already has both views when it returns.
extern "win64" fn allocate_tiny(slab: *mut u8, size: u64, _alignment: usize) -> usize {
    assert!(!slab.is_null(), "NV05 received a null slab");
    let class = unsafe { slab.add(0x30).read() };
    assert!(class <= 1, "NV05 received an unknown slab class");
    // An external request's or a texture dictionary's tiny chunk, announced on this thread: in a
    // CPU block, as its larger ones are (`alloc_map`).
    let ram = if super::ledger::on() { super::external::takes_tiny(size, class != 0) } else { None };
    let in_ram = ram.is_some();
    let at = RUNTIME
        .get()
        .unwrap()
        .with_owner(Holder::Tiny, |owner, counters| {
            owner.allocate_tiny(counters, size, class != 0, in_ram).unwrap_or(0)
        });
    unsafe { slab.add(0x31).write(0) };
    if at != 0
        && let Some(store) = ram
    {
        super::external::handed_out_in_ram(store, true, size);
    }
    // A physical tiny chunk is a map's, in a block in card memory as the map's others, but an
    // external allocation's and a texture dictionary's.
    super::ledger::handed_out(at, size as usize, class != 0 && !in_ram);
    at
}

// The title's slab path is still responsible for its own suballocations. Only
// a tiny range handed out directly by the replacement goes through NV05.
extern "win64" fn release_tiny(slab: usize, at: usize) {
    let runtime = RUNTIME.get().unwrap();
    if ARENA.get().is_some_and(|arena| arena.contains(&at)) {
        super::ledger::releasing(at, 1);
    }
    let disposition = runtime.with_owner(Holder::TinyFree, |owner, counters| {
        let disposition = owner.release_tiny(counters, at);
        if disposition == Some(false) {
            // Not a direct tiny hand-out of the owner's: left with it, as a refused release is.
            use std::sync::atomic::Ordering::Relaxed;
            RELEASES_REFUSED[1].fetch_add(1, Relaxed);
            let n = RELEASES_REFUSED[0].fetch_add(1, Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::error!(
                    times = n,
                    at = %format_args!("{at:#x}"),
                    holder = ?owner.holder(at),
                    "NV05: a tiny return names no direct tiny hand-out of the owner's; left with the owner"
                );
            }
        }
        disposition
    });
    if disposition.is_none() {
        let stock: extern "win64" fn(usize, usize) =
            unsafe { std::mem::transmute(runtime.addr(runtime.streamed.release_tiny.target())) };
        stock(slab, at);
    }
}

/// The walk over a placed resource's map chunks marks the tiny slab's page of every chunk of 0x800
/// bytes or less as done, looking it up in the slab's page table. A chunk in window A is the
/// owner's (a direct tiny hand-out or a pager slot): its backing is shown when it is handed out,
/// and no slab page holds it, so there is nothing to mark. Every other chunk goes to the stock
/// marker as before.
extern "win64" fn mark_tiny(slab: usize, at: usize, size: u64, physical: u8) {
    if ARENA.get().is_some_and(|arena| arena.contains(&at)) {
        MARKS_SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    let runtime = RUNTIME.get().unwrap();
    let stock: extern "win64" fn(usize, usize, u64, u8) =
        unsafe { std::mem::transmute(runtime.addr(runtime.streamed.mark_tiny.target())) };
    stock(slab, at, size, physical);
}

/// A tripwire in the tiny slab class's table of functions, in front of its free. The owner's
/// tiny chunks come back through the hooked return in the map release (`release_tiny`); one
/// reaching the slab's free by any other way would be looked up in slab pages that do not hold
/// it. It is counted and logged and left with the owner (a leak, never a slab corruption); every
/// other address goes to the stock free.
extern "win64" fn slab_free(slab: usize, at: usize, r8: usize, r9: usize) -> usize {
    if ARENA.get().is_some_and(|arena| arena.contains(&at)) {
        let n = SLAB_FREES_CAUGHT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n <= 32 || n.is_power_of_two() {
            tracing::error!(
                slab = %format_args!("{slab:#x}"),
                at = %format_args!("{at:#x}"),
                times = n,
                "NV05: the tiny slab's free was given a chunk of the owner's by an unhooked path; kept by the owner"
            );
        }
        return 0;
    }
    let stock: extern "win64" fn(usize, usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(STOCK_SLAB_FREE.load(std::sync::atomic::Ordering::Acquire)) };
    stock(slab, at, r8, r9)
}

/// Points the slab class's free slot at [`slab_free`], once the slot is seen to hold the checked
/// stock free.
///
/// # Safety
/// The image is mapped at `base` and no title thread runs.
unsafe fn place_slab_tripwire(base: usize, streamed: &StreamedChunks) -> anyhow::Result<()> {
    let slot = base + streamed.slab_free_slot;
    let stock = base + streamed.slab_free.rva;
    STOCK_SLAB_FREE.store(stock, std::sync::atomic::Ordering::Release);
    unsafe {
        pengvin_loader::detour::patch(
            slot,
            &(stock as u64).to_le_bytes(),
            &(slab_free as *const () as usize as u64).to_le_bytes(),
        )
    }
    .map_err(|why| anyhow::anyhow!("NV05 could not place the slab free tripwire: {why}"))
}

// This call site has a live resource map up to the return. Default feed
// ownership requires no upload here. Keep the stock cache writeback behaviour.
extern "win64" fn place(map: *const u8) {
    placed_by(map, super::ledger::NV05_CALLER);
}

/// The stock place function on `map`, then the placement told to the ledger (`caller` indexes
/// its caller table).
fn placed_by(map: *const u8, caller: usize) {
    let runtime = RUNTIME.get().unwrap();
    let stock: extern "win64" fn(*const u8) =
        unsafe { std::mem::transmute(runtime.addr(runtime.streamed.place.rva)) };
    stock(map);
    // SAFETY: the title's map, live until its caller clears it after this returns.
    let host_only = unsafe { super::ledger::placed(map, caller) };
    for (at, len) in host_only {
        give_host_only_ram(runtime, at, len);
    }
}

/// A `host_only` placed chunk (texture dictionary; ray-tracing structures) is never copied into
/// card memory: the card reads its bytes at window B from the title's RAM, the twin of window A.
/// Every block the chunk touches that is bound to card memory gives its card memory back here, so
/// window B shows the title's RAM there again.
fn give_host_only_ram(runtime: &Runtime, at: usize, len: usize) {
    const BLOCK: usize = super::backing::GRAIN;
    let Some(w) = super::ledger::windows() else { return };
    let (mut b, end) = (w.b_of(at), w.b_of(at).saturating_add(len));
    let mut owner = super::held::hold(Holder::HostOnly, &runtime.owner);
    let Some(owner) = owner.as_mut() else { return };
    while b < end {
        owner.pager.host_mut().give_window_b_ram(b);
        let next = (b & !(BLOCK - 1)).saturating_add(BLOCK);
        if next <= b {
            break;
        }
        b = next;
    }
}

/// In place of the place function's call by caller `I` of the place-count table.
extern "win64" fn place_at<const I: usize>(map: *const u8) {
    placed_by(map, I);
}

/// `strStreamingModule_MakeHandleIndex` (`+0x4d9edb0`), called by [`fixed_up_at`].
static MAKE_HANDLE_INDEX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// In place of the call that follows a store's fix-up site: its placed chunks are final.
extern "win64" fn fixed_up_at(index: u32, out: *mut u32, offset: u32) {
    super::ledger::fixed_up();
    let stock: extern "win64" fn(u32, *mut u32, u32) = unsafe {
        std::mem::transmute(MAKE_HANDLE_INDEX.load(std::sync::atomic::Ordering::Acquire))
    };
    stock(index, out, offset);
}

/// The stand-ins of the 30 place-count callers, in table order.
const PLACE_AT: [extern "win64" fn(*const u8); 30] = [
    place_at::<0>, place_at::<1>, place_at::<2>, place_at::<3>, place_at::<4>, place_at::<5>,
    place_at::<6>, place_at::<7>, place_at::<8>, place_at::<9>, place_at::<10>, place_at::<11>,
    place_at::<12>, place_at::<13>, place_at::<14>, place_at::<15>, place_at::<16>, place_at::<17>,
    place_at::<18>, place_at::<19>, place_at::<20>, place_at::<21>, place_at::<22>, place_at::<23>,
    place_at::<24>, place_at::<25>, place_at::<26>, place_at::<27>, place_at::<28>, place_at::<29>,
];

/// The place-count calls: each caller's call, then each fix-up site's.
fn place_calls(base: usize, p: &pengvin_game::hooks::PlaceCount) -> Vec<Call<'static>> {
    let mut calls: Vec<Call<'static>> = p
        .callers
        .iter()
        .zip(PLACE_AT)
        .map(|(c, with)| Call {
            name: "pager place caller",
            at: base + c.call.rva,
            expected: *c.call.bytes,
            with: with as usize,
        })
        .collect();
    calls.extend(p.post_fixup_calls.iter().map(|c| Call {
        name: "pager fix-up site",
        at: base + c.rva,
        expected: *c.bytes,
        with: fixed_up_at as *const () as usize,
    }));
    calls
}

/// The ledger's caller table: each place-count caller's family, NV05's last.
fn caller_table(p: &pengvin_game::hooks::PlaceCount) -> [pengvin_game::hooks::PlaceFamily; super::ledger::CALLERS] {
    std::array::from_fn(|i| p.callers.get(i).map_or(p.nv05_caller, |c| c.family))
}

fn pager_entries(base: usize, p: &StreamPager) -> [Entry<'static>; 8] {
    [
        ("pager init", p.init, init as *const ()),
        ("pager alloc map", p.alloc_map, alloc_map as *const ()),
        ("pager free map", p.free_map, free_map as *const ()),
        ("pager span encode", p.span_encode, span_encode as *const ()),
        (
            "pager mapping journal",
            p.record_mapping,
            record_mapping as *const (),
        ),
        (
            "pager range alloc",
            p.range_alloc,
            allocate_range as *const (),
        ),
        ("pager range free", p.range_free, free_range as *const ()),
        ("pager range busy", p.range_busy, range_busy as *const ()),
    ]
    .map(|(name, function, with)| Entry {
        name,
        at: base + function.rva,
        expected: function.entry,
        with: with as usize,
    })
}

fn prepare(
    hash: &str,
    image: &dyn pengvin_game::hooks::Image,
    base: usize,
) -> anyhow::Result<(&'static StreamPager, &'static StreamedChunks)> {
    let (pager, streamed) = super::preflight(hash, image)?;
    for (rva, len) in [
        (pager.window_a, 8),
        (pager.window_b, 8),
        (pager.window_size, 8),
        (pager.prereserved, 8),
        (pager.prereserved_b, 8),
        (pager.prereserved_size, 8),
        (pager.pool_handle, 8),
        (pager.lock, 8),
        (pager.used, 8),
        (pager.budget, 8),
        (pager.starved, 1),
        (pager.peak, 8),
        (pager.lock_fn, 1),
        (pager.unlock_fn, 1),
        (pager.block_totals[0], 8),
        (pager.block_totals[1], 8),
    ] {
        anyhow::ensure!(
            base.checked_add(rva)
                .and_then(|at| at.checked_add(len))
                .is_some()
                && image.bytes_at(rva, len).is_some(),
            "NV05 pager ABI address {rva:#x} is outside the image"
        );
    }
    anyhow::ensure!(
        slot_holds(image, base, streamed.slab_free_slot, streamed.slab_free.rva),
        "NV05: the tiny slab's free slot at {:#x} does not hold its free at {:#x}",
        streamed.slab_free_slot,
        streamed.slab_free.rva
    );
    Ok((pager, streamed))
}

/// Whether the function-pointer slot at `slot` holds the address of the function at `function`,
/// as mapped at `base` (the slab class's free).
fn slot_holds(image: &dyn pengvin_game::hooks::Image, base: usize, slot: usize, function: usize) -> bool {
    base.checked_add(function)
        .is_some_and(|f| image.bytes_at(slot, 8) == Some(&(f as u64).to_le_bytes()[..]))
}

/// Card memory's part of [`Plan`]: the fix-up sites' callee, the ledger's caller families, the
/// title's writer sites, and for the external allocations the streaming allocator's first call,
/// the stock function it called, and their store (addresses).
struct VramPlan {
    make_handle_index: usize,
    families: [pengvin_game::hooks::PlaceFamily; super::ledger::CALLERS],
    writes: &'static pengvin_game::hooks::TitleWrites,
    external: ExternalPlan,
}

struct ExternalPlan {
    call: usize,
    stock: usize,
    store: usize,
    /// The texture dictionary store, whose requests' physical chunks go to RAM too.
    txd: usize,
}

/// What [`install`] places, every byte of it checked against the image before anything is written.
struct Plan {
    pager: &'static StreamPager,
    streamed: &'static StreamedChunks,
    entries: [Entry<'static>; 8],
    calls: Vec<Call<'static>>,
    vram: VramPlan,
}

/// Checks the image and names what [`install`] places, the place-count calls and the title-writes
/// group among them. Nothing is written: the table is checked here, before `replace_all` rewrites
/// any call, as a check after it would find the rewritten calls.
fn plan(hash: &str, image: &dyn pengvin_game::hooks::Image, base: usize) -> anyhow::Result<Plan> {
    let (pager, streamed) = prepare(hash, image, base)?;
    let entries = pager_entries(base, pager);
    let mut calls = [
        (
            "streamed tiny allocation",
            streamed.allocate_tiny,
            allocate_tiny as *const (),
        ),
        (
            "streamed tiny release",
            streamed.release_tiny,
            release_tiny as *const (),
        ),
        (
            "streamed placement",
            streamed.place_caller,
            place as *const (),
        ),
        (
            "streamed tiny page mark",
            streamed.mark_tiny,
            mark_tiny as *const (),
        ),
    ]
    .map(|(name, call, with)| Call {
        name,
        at: base + call.rva,
        expected: *call.bytes,
        with: with as usize,
    })
    .to_vec();
    let hooks = pengvin_game::hooks::for_build(hash, image)?;
    let p = hooks
        .place_count
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the hook table of this build holds no place-count group"))?;
    let writes = hooks
        .title_writes
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the hook table of this build holds no title-writes group"))?;
    calls.extend(place_calls(base, p));
    let entry = p.external_maps.allocating_call();
    calls.push(Call {
        name: "pager external allocator entry",
        at: base + entry.rva,
        expected: *entry.bytes,
        with: super::external::entry(),
    });
    let external = ExternalPlan {
        call: base + entry.rva,
        stock: base + entry.target(),
        store: base + p.external_maps.store(),
        txd: base + p.txd_store.store(),
    };
    let vram = VramPlan {
        make_handle_index: base + p.post_fixup_calls[0].target(),
        families: caller_table(p),
        writes,
        external,
    };
    Ok(Plan { pager, streamed, entries, calls, vram })
}

/// # Safety
/// The exact retail image is mapped at base and no thread can execute it
/// until the caller has handled this result. An error must abort launch.
pub(crate) unsafe fn install(
    hash: &str,
    image: &dyn pengvin_game::hooks::Image,
    base: usize,
    drift: crate::settings::PagerDrift,
) -> anyhow::Result<()> {
    let plan = plan(hash, image, base)?;
    anyhow::ensure!(
        RUNTIME.get().is_none(),
        "NV05 startup was already installed"
    );
    let v = &plan.vram;
    MAKE_HANDLE_INDEX.store(v.make_handle_index, std::sync::atomic::Ordering::Release);
    super::ledger::set_callers(v.families);
    super::external::set_stock(v.external.store, v.external.txd, v.external.stock);
    unsafe { pengvin_loader::replace::replace_all(&plan.entries, &plan.calls) }?;
    tracing::info!(
        "pager vram: external allocations: the streaming allocator's first call at {:#x} \
         ({:#x} -> {:#x}) patched; the physical chunks of the external store's requests (at \
         {:#x}) and the texture dictionary store's (at {:#x}) go to RAM blocks",
        v.external.call,
        v.external.stock,
        super::external::entry(),
        v.external.store,
        v.external.txd
    );
    unsafe { place_slab_tripwire(base, plan.streamed) }?;
    // SAFETY: the verified retail image at base, before any title thread (this function's
    // contract).
    unsafe { super::title_writes::install(base, v.writes) }?;
    if RUNTIME
        .set(Runtime {
            base,
            pager: plan.pager,
            streamed: plan.streamed,
            drift,
            owner: Mutex::new(None),
        })
        .is_err()
    {
        anyhow::bail!("NV05 runtime registered twice");
    }
    tracing::info!("NV05 pager hook group installed");
    Ok(())
}

// A normal return ends the process. Keep its mappings until process teardown
// so pending storage and GPU work can finish without losing backing.
pub(crate) fn seal_for_exit() {
    if let Some(runtime) = RUNTIME.get()
        && let Some(owner) = runtime.owner.lock().unwrap().as_mut()
    {
        owner.seal();
        tracing::info!("NV05 pager closed writer admission for process exit");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_pager_preserves_the_stock_empty_mapping_journal() {
        assert_eq!(std::mem::offset_of!(MappingJournal, cpu_entries), 0x18);
        assert_eq!(std::mem::offset_of!(MappingJournal, pool_pages), 0x1c);
        assert_eq!(std::mem::offset_of!(MappingJournal, card_runs), 0x20);
        let mut journal = MappingJournal {
            start: 0x1000,
            cursor: 0x1000,
            end: 0x2000,
            cpu_entries: 0,
            pool_pages: 0,
            card_runs: 0,
        };
        assert!(journal.is_empty());
        journal.cursor += 4;
        assert!(!journal.is_empty());
        journal.cursor = journal.start;
        journal.card_runs = 1;
        assert!(!journal.is_empty());
    }

    #[test]
    fn the_backing_cap_is_the_titles_pool_and_a_quarter() {
        const MIB: u64 = 1 << 20;
        let window = 24usize << 30;
        assert_eq!(
            backing_cap(6236 * MIB, 6236 * MIB, window),
            (7795 * MIB) as usize
        );
        // No pool size: the budget counter.
        assert_eq!(backing_cap(0, 4000 * MIB, window), (5000 * MIB) as usize);
        // Neither plausible: the whole window.
        assert_eq!(backing_cap(0, 0, window), window);
        assert_eq!(backing_cap(u64::MAX, 0, window), window);
        // Never past the window.
        assert_eq!(backing_cap(window as u64, 0, window), window);
    }

    #[test]
    fn the_slab_tripwire_goes_in_only_over_the_stock_free() {
        struct Slot([u8; 16]);
        impl pengvin_game::hooks::Image for Slot {
            fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
                self.0.get(rva..rva + len)
            }
        }
        let mut streamed = crate::stream_pager::tests::streamed();
        streamed.slab_free.rva = 0x550_A450;
        streamed.slab_free_slot = 8;
        let base = 0x1_4000_0000;
        let mut image = Slot([0; 16]);
        image.0[8..].copy_from_slice(&((base + streamed.slab_free.rva) as u64).to_le_bytes());
        let holds = |s: &StreamedChunks, base| slot_holds(&image, base, s.slab_free_slot, s.slab_free.rva);
        assert!(holds(&streamed, base));
        assert!(!holds(&streamed, base + 0x1000));
        streamed.slab_free_slot = 9;
        assert!(!holds(&streamed, base));
    }

    #[test]
    fn keeps_the_stock_window_relation_and_refuses_missing_reservations() {
        assert_eq!(
            boot_windows(0x10000, 0x30000, 0x10000),
            Ok((0x10000..0x20000, 0x30000..0x40000))
        );
        assert_eq!(
            boot_windows(0x10000, 0x10000, 0x10000),
            Ok((0x10000..0x20000, 0x10000..0x20000))
        );
        assert_eq!(boot_windows(0x10000, 0, 0x10000), Err(Refusal::Missing));
        assert_eq!(boot_windows(0, 0x30000, 0x10000), Err(Refusal::Missing));
        assert_eq!(boot_windows(0x10000, 0x30000, 0), Err(Refusal::Missing));
        assert_eq!(
            boot_windows(0x10000, usize::MAX, 0x10000),
            Err(Refusal::Missing)
        );
    }

    /// The retail image as the hook table expects it, at `base`: every checked byte, the tiny
    /// slab's free slot holding its free, zeros elsewhere (the pager's globals among them).
    struct Retail(Vec<u8>);

    impl Retail {
        fn at(base: usize) -> Retail {
            use pengvin_game::hooks::{HookError, for_build};
            let Err(HookError::Mismatch(all)) = for_build(pengvin_game::RETAIL_BLAKE3, &Retail(Vec::new())) else {
                panic!("an empty image refused byte by byte")
            };
            let mut image = Retail(vec![0u8; all.iter().map(|m| m.rva + m.expected.len()).max().unwrap()]);
            for m in &all {
                image.0[m.rva..m.rva + m.expected.len()].copy_from_slice(&m.expected);
            }
            let (pager, streamed) = crate::stream_pager::preflight(pengvin_game::RETAIL_BLAKE3, &image).unwrap();
            let globals = [pager.window_a, pager.window_b, pager.block_totals[1], pager.peak, pager.budget];
            let end = globals.into_iter().max().unwrap().max(streamed.slab_free_slot) + 8;
            if image.0.len() < end {
                image.0.resize(end, 0);
            }
            let slot = streamed.slab_free_slot;
            image.0[slot..slot + 8].copy_from_slice(&((base + streamed.slab_free.rva) as u64).to_le_bytes());
            image
        }
    }

    impl pengvin_game::hooks::Image for Retail {
        fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
            self.0.get(rva..rva.checked_add(len)?)
        }
    }

    #[test]
    fn the_title_writes_group_is_checked_before_nv05_rewrites_a_call() {
        let base = 0x1_4000_0000;
        let mut image = Retail::at(base);
        let hash = pengvin_game::RETAIL_BLAKE3;
        let planned = plan(hash, &image, base).unwrap();
        let vram = &planned.vram;
        assert_eq!(vram.writes.sites().len(), 10);
        assert_eq!(
            planned.calls.len(),
            4 + 30 + 3 + 1,
            "NV05's calls, the place callers', the fix-up sites', the streaming allocator's first"
        );
        // The streaming allocator's first call goes to the entry, the stock test kept for it to
        // run; the store is the external allocations'.
        let e = &vram.external;
        let call = planned.calls.iter().find(|c| c.at == e.call).unwrap();
        assert_eq!(
            (call.at - base, call.with, e.stock - base, e.store - base),
            (0x501_420B, super::super::external::entry(), 0xF_7BD0, 0x764_A920)
        );
        assert_eq!(e.txd - base, 0xAB4_2E88, "the texture dictionary store");
        // The image as `replace_all` leaves it, each call pointing elsewhere: checked only now, the
        // table refuses it (the launch stopped so before the check moved ahead of the writes).
        for c in &planned.calls {
            let at = c.at - base;
            image.0[at + 1..at + 5].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        }
        assert!(plan(hash, &image, base).is_err());
    }

    #[test]
    fn load_stock_respects_ram_and_counts_ready_blocks_once() {
        const MIB: usize = 1 << 20;
        const PLENTY: usize = 20_000 * MIB;
        const CAP: usize = 7795 * MIB;
        let cases = [
            ("observed pregrowth", 2560 * MIB, CAP, PLENTY, 768),
            ("grain + 1", 2560 * MIB + 1, CAP, PLENTY, 767),
            ("grain - 1", 2560 * MIB - 1, CAP, PLENTY, 768),
            ("low RAM", 2560 * MIB, CAP, 784 * MIB, 150),
            ("low RAM rounds down", 2560 * MIB, CAP, 785 * MIB, 150),
            ("RAM below the steady stock", 2560 * MIB, CAP, 383 * MIB, 0),
            ("cap limit", 2560 * MIB, 6000 * MIB, PLENTY, 592),
            ("one block under the ceiling", 4094 * MIB, CAP, PLENTY, 1),
            ("at ceiling", 4096 * MIB, CAP, PLENTY, 0),
            ("backing past the ceiling", 5000 * MIB, CAP, PLENTY, 0),
        ];
        for (name, backed, cap, available, want) in cases {
            let got = extra_stock_blocks(backed, cap, available, false);
            assert_eq!(got, want, "case {name}");
        }
    }
}
