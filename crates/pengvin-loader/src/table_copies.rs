struct Site {
    at: usize,
    store: usize,
    bytes: &'static [u8],
    base: u8,
    index: u8,
    source: u8,
}

const RAX: u8 = 0;
const RSI: u8 = 6;
const RDI: u8 = 7;
const RCX: u8 = 1;
const R8: u8 = 8;
const R9: u8 = 9;
const R10: u8 = 10;

const SITES: [Site; 6] = [
    Site {
        at: 0x4d9f055,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc5, 0xfc, 0x11, 0x04, 0x31, 0x0f, 0xb6, 0x47, 0x0b, 0x39,
            0xc5,
        ],
        base: RCX,
        index: RSI,
        source: RAX,
    },
    Site {
        at: 0x4d9f113,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc5, 0xfc, 0x11, 0x04, 0x31, 0x0f, 0xb6, 0x47, 0x0f, 0x41,
            0x39, 0xc5,
        ],
        base: RCX,
        index: RSI,
        source: RAX,
    },
    Site {
        at: 0x4d9f1a3,
        store: 5,
        bytes: &[
            0xc4, 0xc1, 0x7c, 0x10, 0x02, 0xc4, 0xc1, 0x7c, 0x11, 0x04, 0x31, 0x44, 0x0f, 0xb6,
            0x4f, 0x0d, 0x44, 0x39, 0xc8,
        ],
        base: R9,
        index: RSI,
        source: R10,
    },
    Site {
        at: 0x4eec964,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc4, 0x81, 0x7c, 0x11, 0x04, 0x01, 0x0f, 0xb6, 0x42, 0x0b,
            0x39, 0xc5,
        ],
        base: R9,
        index: R8,
        source: RAX,
    },
    Site {
        at: 0x4eeca0e,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x06, 0xc4, 0xa1, 0x7c, 0x11, 0x04, 0x07, 0x0f, 0xb6, 0x72, 0x0d,
            0x39, 0xf0,
        ],
        base: RDI,
        index: R8,
        source: RSI,
    },
    Site {
        at: 0x4eeca89,
        store: 4,
        bytes: &[
            0xc5, 0xfc, 0x10, 0x00, 0xc4, 0x81, 0x7c, 0x11, 0x04, 0x02, 0x0f, 0xb6, 0x42, 0x0f,
            0x41, 0x39, 0xc6,
        ],
        base: R10,
        index: R8,
        source: RAX,
    },
];

const COMPACT_SHARDS: usize = 16;
const COMPACT_COUNTER_STRIDE: usize = 128;
const COMPACT_HEADER_BYTES: usize = 4096;
const COMPACT_RECORDS: usize = 1 << 16;
const COMPACT_RECORD: usize = 64;
const COMPACT_SHARD_BYTES: usize = COMPACT_RECORDS * COMPACT_RECORD;
const COMPACT_RING_BYTES: usize = COMPACT_HEADER_BYTES + COMPACT_SHARDS * COMPACT_SHARD_BYTES;
const COMPACT_DRAIN_CHUNK: u64 = 1024;
const COMPACT_INITIAL_CAP: usize = 16_384;

fn store_len(site: &Site) -> usize {
    if site.bytes[site.store] == 0xc5 { 5 } else { 6 }
}

fn lea_rdx(base: u8, index: u8) -> Option<[u8; 4]> {
    if base & 7 == 5 || index == 4 {
        return None;
    }
    let rex = 0x48 | (index >> 3) << 1 | base >> 3;
    Some([rex, 0x8d, 0x14, (index & 7) << 3 | (base & 7)])
}

fn source_to_rax(source: u8) -> Option<Vec<u8>> {
    Some(match source {
        RAX => vec![0x48, 0x8b, 0x44, 0x24, 0x18],
        RCX => vec![0x48, 0x8b, 0x44, 0x24, 0x10],
        2 | 4 => return None,
        r => vec![0x48 | (r >> 3) << 2, 0x89, 0xc0 | (r & 7) << 3],
    })
}

/// A writer preempted for a whole lap can store into a record a later claim already published; the check over seq, dst and words lets the drain count such a mix as lost.
fn compact_check(seq: u64, dst: u64, words: [u64; 4]) -> u64 {
    seq ^ dst.rotate_left(13)
        ^ words[0].rotate_left(26)
        ^ words[1].rotate_left(39)
        ^ words[2].rotate_left(52)
        ^ words[3].rotate_left(1)
}

static TORN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TORN_TOLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Indexes shards by raw Linux TID low bits (`gs:[0x48] & 15`): native TIDs are consecutive, not multiples of 4.
fn stub_code_compact(site: &Site, at: usize, stub: usize, ring: usize) -> Option<Vec<u8>> {
    if site.base == RCX && site.index == RCX {
        return None;
    }
    let len = site.store + store_len(site);
    let mut code = vec![0x50, 0x51, 0x52]; // push rax; push rcx; push rdx
    code.extend(lea_rdx(site.base, site.index)?); // lea rdx, [base + index]
    code.push(0x52); // push rdx ([rsp]=dst, [rsp+8]=rdx, [rsp+16]=rcx, [rsp+24]=rax)
    // mov eax, dword ptr gs:[0x48] (TEB.ClientId.UniqueThread)
    code.extend([0x65, 0x8b, 0x04, 0x25, 0x48, 0x00, 0x00, 0x00]);
    code.extend([0x83, 0xe0, (COMPACT_SHARDS - 1) as u8]); // and eax, 15
    code.extend([0x89, 0xc2]); // mov edx, eax
    code.extend([0x48, 0xc1, 0xe0, 0x07]); // shl rax, 7 (* 128)
    code.extend([0x48, 0xb9]); // movabs rcx, ring
    code.extend((ring as u64).to_le_bytes());
    code.extend([0x48, 0x01, 0xc8]); // add rax, rcx (&shard[s].counter)
    code.extend([0x48, 0xc1, 0xe2, 0x16]); // shl rdx, 22 (* 4 MiB)
    code.extend([0x48, 0x8d, 0x94, 0x11]); // lea rdx, [rcx + rdx + COMPACT_HEADER_BYTES]
    code.extend((COMPACT_HEADER_BYTES as u32).to_le_bytes());
    code.extend([0xb9, 1, 0, 0, 0]); // mov ecx, 1
    code.extend([0xf0, 0x48, 0x0f, 0xc1, 0x08]); // lock xadd [rax], rcx (rcx = old)
    code.extend([0x89, 0xc8]); // mov eax, ecx
    code.push(0x25); // and eax, COMPACT_RECORDS - 1
    code.extend(((COMPACT_RECORDS - 1) as u32).to_le_bytes());
    code.extend([0x48, 0xc1, 0xe0, 0x06]); // shl rax, 6 (* 64)
    code.extend([0x48, 0x01, 0xc2]); // add rdx, rax (&shard[s].records[slot])
    code.extend([0x48, 0xc7, 0x02, 0, 0, 0, 0]); // mov qword ptr [rdx], 0 (seq = 0)
    code.extend([0x48, 0xff, 0xc1]); // inc rcx (rcx = old + 1)
    code.extend([0x48, 0x8b, 0x04, 0x24]); // mov rax, [rsp] (dst)
    code.extend([0x48, 0x89, 0x42, 0x08]); // mov [rdx + 8], rax (record.dst = dst)
    code.extend(source_to_rax(site.source)?); // rax = src
    code.extend([0xc5, 0xfc, 0x10, 0x00]); // vmovups ymm0, [rax]
    code.extend([0x48, 0x8b, 0x04, 0x24]); // mov rax, [rsp] (dst from stack)
    code.extend([0xc5, 0xfc, 0x11, 0x00]); // vmovups [rax], ymm0
    code.extend([0xc5, 0xfc, 0x11, 0x42, 0x10]); // vmovups [rdx + 16], ymm0 (record.words = words)
    // record.check = compact_check(seq, dst, words), from the registers.
    code.extend([0x41, 0x50]); // push r8 (dst now at [rsp + 8])
    code.extend([0x48, 0x8b, 0x44, 0x24, 0x08]); // mov rax, [rsp + 8] (dst)
    code.extend([0x48, 0xc1, 0xc0, 13]); // rol rax, 13
    code.extend([0x48, 0x31, 0xc8]); // xor rax, rcx (seq)
    for (lane, rotate) in [(0u8, 26u8), (1, 39)] {
        code.extend(vector_qword_to_r8(lane)); // r8 = words qword (lane) of xmm0
        code.extend([0x49, 0xc1, 0xc0, rotate]); // rol r8, rotate
        code.extend([0x4c, 0x31, 0xc0]); // xor rax, r8
    }
    code.extend([0xc4, 0xe3, 0xfd, 0x00, 0xc0, 0x4e]); // vpermq ymm0, ymm0, 0x4e (swap halves)
    for (lane, rotate) in [(0u8, 52u8), (1, 1)] {
        code.extend(vector_qword_to_r8(lane)); // r8 = words qword 2 + lane
        code.extend([0x49, 0xc1, 0xc0, rotate]); // rol r8, rotate
        code.extend([0x4c, 0x31, 0xc0]); // xor rax, r8
    }
    code.extend([0xc4, 0xe3, 0xfd, 0x00, 0xc0, 0x4e]); // vpermq ymm0, ymm0, 0x4e (back)
    code.extend([0x41, 0x58]); // pop r8
    code.extend([0x48, 0x89, 0x42, 0x30]); // mov [rdx + 48], rax (record.check)
    code.extend([0x48, 0x89, 0x0a]); // mov [rdx], rcx (publish seq = old + 1)
    code.extend([0x58, 0x5a, 0x59, 0x58]); // pop rax; pop rdx; pop rcx; pop rax
    let back = i32::try_from((at + len) as i64 - (stub + code.len() + 5) as i64).ok()?;
    code.push(0xe9);
    code.extend(back.to_le_bytes());
    Some(code)
}

fn vector_qword_to_r8(lane: u8) -> Vec<u8> {
    if lane == 0 {
        vec![0xc4, 0xc1, 0xf9, 0x7e, 0xc0]
    } else {
        vec![0xc4, 0xc3, 0xf9, 0x16, 0xc0, 0x01]
    }
}

pub type CompactCopy = (u64, [u32; 8]);

/// `(records, lost, next, behind, prev_behind, prev_epoch, stragglers)`: `stragglers` are the
/// destinations of the records a stalled shard held back, claimed before the previous drain read
/// that shard's counter, which may be older than records of other shards already handed over.
pub type CompactSink = fn(&[CompactCopy], u64, u64, bool, bool, u64, &[u64]);

static RING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[inline]
unsafe fn compact_counter(ring: usize, shard: usize) -> &'static std::sync::atomic::AtomicU64 {
    unsafe { &*((ring + shard * COMPACT_COUNTER_STRIDE) as *const std::sync::atomic::AtomicU64) }
}

pub fn issued() -> u64 {
    use std::sync::atomic::Ordering;
    let ring = RING.load(Ordering::Acquire);
    if ring == 0 {
        return 0;
    }
    let mut total = 0u64;
    for s in 0..COMPACT_SHARDS {
        total += unsafe { compact_counter(ring, s) }.load(Ordering::SeqCst);
    }
    total
}

/// # Safety
/// `base..base+size` is the title's image, which stays mapped, and no title code runs while its
/// stores are rewritten.
pub unsafe fn watch(
    base: usize,
    size: usize,
    sink: CompactSink,
    begin_epoch: fn() -> u64,
) -> bool {
    use crate::frame_rate::Patched;

    // Plain heap, zeroed and aligned to a page as the page it replaces was: the stubs address it
    // absolutely for the life of the process, so it is never freed, and its 64-byte records and its
    // `AtomicU64` counters want the alignment a byte slice would not give them.
    let layout = std::alloc::Layout::from_size_align(COMPACT_RING_BYTES, 4096).expect("a ring size is a layout");
    // SAFETY: a non-zero size.
    let ring = unsafe { std::alloc::alloc_zeroed(layout) } as usize;
    if ring == 0 {
        tracing::warn!(
            "table copies: no memory for the ring; the table writers are left alone"
        );
        return false;
    }
    RING.store(ring, std::sync::atomic::Ordering::Release);
    let mut hooked = 0;
    for site in &SITES {
        let compared = crate::resolution::Site {
            at: site.at,
            what: "a table writer",
            bytes: site.bytes,
        };
        let found = unsafe { crate::resolution::matches(base, size, &compared) };
        let at = base + site.at;
        let done = if found != Patched::Done {
            found
        } else {
            match unsafe {
                crate::near::emit_near_stub("a table write noted", at, |stub| stub_code_compact(site, at, stub, ring))
            } {
                None => Patched::Failed("no stub within reach"),
                Some(jump) => {
                    let mut code = jump.to_vec();
                    let len = site.store + store_len(site);
                    code.resize(len, 0x90);
                    let store = crate::resolution::Site {
                        at: site.at,
                        what: "a table copy",
                        bytes: &site.bytes[..len],
                    };
                    unsafe { crate::resolution::write(base, size, &store, &code) }
                }
            }
        };
        if done == Patched::Done {
            hooked += 1;
        } else {
            tracing::warn!(
                site = format_args!("{:#x}", site.at + site.store),
                ?done,
                "table copies: a table writer is left alone"
            );
        }
    }
    tracing::info!(
        hooked,
        of = SITES.len(),
        "table copies: the title's table writers hand what they copy to the slot map"
    );
    if hooked == 0 {
        return false;
    }
    *DRAIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(CompactDrain {
        ring,
        next: [0; COMPACT_SHARDS],
        sink,
        begin_epoch,
        records: Vec::with_capacity(COMPACT_INITIAL_CAP),
        behind: false,
        prev_behind: true,
        prev_epoch: 0,
        prev_taken: [0; COMPACT_SHARDS],
        stragglers: Vec::new(),
    }));
    let worker =
        pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "table copies", 0, || {
            pin_worker();
            let mut pace = DrainPace::Idle;
            loop {
                match pace {
                    DrainPace::Immediate => std::thread::yield_now(),
                    DrainPace::Short => {
                        std::thread::park_timeout(std::time::Duration::from_micros(200));
                    }
                    DrainPace::Idle => {
                        std::thread::park_timeout(std::time::Duration::from_millis(2));
                    }
                }
                pace = drain_now_paced();
            }
        });
    if let Err(why) = worker {
        tracing::warn!(%why, "no table copy reader");
        return false;
    }
    hooked == SITES.len()
}

static WORKER_PIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn set_worker_pin(pin: fn()) {
    WORKER_PIN.store(pin as usize, std::sync::atomic::Ordering::Relaxed);
}

fn pin_worker() {
    let pin = WORKER_PIN.load(std::sync::atomic::Ordering::Relaxed);
    if pin != 0 {
        // SAFETY: only `set_worker_pin` stores here, and only a `fn()`.
        let pin = unsafe { std::mem::transmute::<usize, fn()>(pin) };
        pin();
    }
}

struct CompactDrain {
    ring: usize,
    next: [u64; COMPACT_SHARDS],
    sink: CompactSink,
    begin_epoch: fn() -> u64,
    records: Vec<CompactCopy>,
    behind: bool,
    prev_behind: bool,
    prev_epoch: u64,
    /// Each shard's counter as the previous drain read it once it had read all of them: a record
    /// below it was claimed before then, and is a straggler when it comes only now.
    prev_taken: [u64; COMPACT_SHARDS],
    stragglers: Vec<u64>,
}

static DRAIN: pengvin_probe::Mutex<Option<Box<CompactDrain>>> = pengvin_probe::Mutex::new(None);
static POOL_SCAN_LOCK: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
static POOL_SCAN_COMPACT: [std::sync::atomic::AtomicU64; COMPACT_SHARDS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; COMPACT_SHARDS];
pub fn scan_pool_writes(
    pool_start: u64,
    pool_bytes: u64,
    mark_slot: fn(u64),
    mark_all: fn(),
) {
    use std::sync::atomic::Ordering;
    if pool_start == 0 || pool_bytes == 0 {
        return;
    }
    let ring = RING.load(Ordering::Acquire);
    if ring == 0 {
        return;
    }
    let any_new = (0..COMPACT_SHARDS).any(|s| {
        let taken = unsafe { compact_counter(ring, s) }.load(Ordering::Acquire);
        taken != POOL_SCAN_COMPACT[s].load(Ordering::Acquire)
    });
    if !any_new {
        return;
    }
    let _guard = POOL_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    scan_compact_ring_for_pool(
        ring,
        &POOL_SCAN_COMPACT,
        pool_start,
        pool_bytes,
        mark_slot,
        mark_all,
    );
}

fn scan_compact_ring_for_pool(
    ring: usize,
    cursors: &[std::sync::atomic::AtomicU64; COMPACT_SHARDS],
    pool_start: u64,
    pool_bytes: u64,
    mark_slot: fn(u64),
    mark_all: fn(),
) {
    use std::sync::atomic::{AtomicU64, Ordering, fence};
    for s in 0..COMPACT_SHARDS {
        let counter = unsafe { compact_counter(ring, s) };
        let taken = counter.load(Ordering::Acquire);
        let mut next = cursors[s].load(Ordering::Relaxed);
        if taken == next {
            continue;
        }
        let mut shard_lost = 0u64;
        if taken.wrapping_sub(next) > COMPACT_RECORDS as u64 {
            shard_lost += taken.wrapping_sub(next) - COMPACT_RECORDS as u64;
            next = taken - COMPACT_RECORDS as u64;
        }
        let records_base = ring + COMPACT_HEADER_BYTES + s * COMPACT_SHARD_BYTES;
        let mut shard_behind = false;
        while next < taken {
            let chunk_start = next;
            let chunk_end = taken.min(chunk_start + COMPACT_DRAIN_CHUNK);
            let mut chunk_lost = 0u64;
            while next < chunk_end {
                let at = records_base + (next as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD;
                let seq = unsafe { &*(at as *const AtomicU64) };
                let expected = next + 1;
                let mut before = seq.load(Ordering::Acquire);
                if before < expected {
                    for _ in 0..16 {
                        std::hint::spin_loop();
                        before = seq.load(Ordering::Acquire);
                        if before >= expected {
                            break;
                        }
                    }
                    if before < expected {
                        shard_behind = true;
                        break;
                    }
                }
                let dst = unsafe { ((at + 8) as *const u64).read_volatile() };
                fence(Ordering::Acquire);
                if before == expected && seq.load(Ordering::Relaxed) == before {
                    if dst.wrapping_sub(pool_start) < pool_bytes {
                        mark_slot(dst);
                    }
                } else {
                    chunk_lost += 1;
                }
                next += 1;
            }
            if counter.load(Ordering::Relaxed).wrapping_sub(chunk_start) > COMPACT_RECORDS as u64 {
                shard_lost += (next - chunk_start) + chunk_lost;
            } else {
                shard_lost += chunk_lost;
            }
            if shard_behind {
                break;
            }
        }
        if shard_lost != 0 {
            mark_all();
        }
        // Release store after all `mark_slot` / `mark_all` calls so the lock-free fast path never
        // returns before every scanned record's dirty bit is visible.
        cursors[s].store(next, Ordering::Release);
    }
}

impl CompactDrain {
    fn drain_batch(&mut self) -> (u64, u64, bool, u64) {
        self.drain_batch_observed(|_| {})
    }

    // `before_count` runs before each shard's counter is read, so a test can place a writer between two reads.
    fn drain_batch_observed(&mut self, mut before_count: impl FnMut(usize)) -> (u64, u64, bool, u64) {
        use std::sync::atomic::{AtomicU64, Ordering, fence};
        let cur_epoch = (self.begin_epoch)();
        let taken_all: [u64; COMPACT_SHARDS] = std::array::from_fn(|s| {
            before_count(s);
            unsafe { compact_counter(self.ring, s) }.load(Ordering::SeqCst)
        });
        // Counters read again once all shards were: a record claimed below this second reading may predate one this drain takes, so the next drain hands it over as a straggler.
        let read_after: [u64; COMPACT_SHARDS] = std::array::from_fn(|s| {
            unsafe { compact_counter(self.ring, s) }.load(Ordering::SeqCst)
        });
        let mut lost = 0u64;
        let mut behind = false;
        for s in 0..COMPACT_SHARDS {
            let counter = unsafe { compact_counter(self.ring, s) };
            let taken = taken_all[s];
            if taken == self.next[s] {
                continue;
            }
            if taken - self.next[s] > COMPACT_RECORDS as u64 {
                lost += taken - self.next[s] - COMPACT_RECORDS as u64;
                self.next[s] = taken - COMPACT_RECORDS as u64;
            }
            let records_base = self.ring + COMPACT_HEADER_BYTES + s * COMPACT_SHARD_BYTES;
            let mut shard_behind = false;
            while self.next[s] < taken {
                let chunk_start = self.next[s];
                let chunk_end = taken.min(chunk_start + COMPACT_DRAIN_CHUNK);
                let rec_start = self.records.len();
                let strag_start = self.stragglers.len();
                let mut chunk_lost = 0u64;
                while self.next[s] < chunk_end {
                    let at = records_base
                        + (self.next[s] as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD;
                    let seq = unsafe { &*(at as *const AtomicU64) };
                    let expected = self.next[s] + 1;
                    let mut before = seq.load(Ordering::Acquire);
                    if before < expected {
                        // A non-preempted writer takes ~20 ns between `lock xadd` and publishing
                        // `seq`; spin briefly so in-flight copies do not spuriously mark `behind`.
                        for _ in 0..16 {
                            std::hint::spin_loop();
                            before = seq.load(Ordering::Acquire);
                            if before >= expected {
                                break;
                            }
                        }
                        if before < expected {
                            shard_behind = true;
                            break;
                        }
                    }
                    let dst = unsafe { ((at + 8) as *const u64).read_volatile() };
                    let w01 = unsafe { ((at + 16) as *const u64).read_volatile() };
                    let w23 = unsafe { ((at + 24) as *const u64).read_volatile() };
                    let w45 = unsafe { ((at + 32) as *const u64).read_volatile() };
                    let w67 = unsafe { ((at + 40) as *const u64).read_volatile() };
                    let check = unsafe { ((at + 48) as *const u64).read_volatile() };
                    fence(Ordering::Acquire);
                    let published = before == expected && seq.load(Ordering::Relaxed) == before;
                    let whole =
                        published && check == compact_check(expected, dst, [w01, w23, w45, w67]);
                    if published && !whole {
                        TORN.fetch_add(1, Ordering::Relaxed);
                    }
                    if whole {
                        let words = [
                            w01 as u32,
                            (w01 >> 32) as u32,
                            w23 as u32,
                            (w23 >> 32) as u32,
                            w45 as u32,
                            (w45 >> 32) as u32,
                            w67 as u32,
                            (w67 >> 32) as u32,
                        ];
                        self.records.push((dst, words));
                        if self.next[s] < self.prev_taken[s] {
                            self.stragglers.push(dst);
                        }
                    } else {
                        chunk_lost += 1;
                    }
                    self.next[s] += 1;
                }
                if counter.load(Ordering::Relaxed) - chunk_start > COMPACT_RECORDS as u64 {
                    let pushed = self.records.len() - rec_start;
                    self.records.truncate(rec_start);
                    self.stragglers.truncate(strag_start);
                    lost += pushed as u64 + chunk_lost;
                } else {
                    lost += chunk_lost;
                }
                if shard_behind {
                    behind = true;
                    break;
                }
            }
        }
        self.prev_taken = read_after;
        let next_total: u64 = self.next.iter().sum();
        (lost, next_total, behind, cur_epoch)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainPace {
    /// Ring overflowed or saw a heavy burst: drain again without waiting 2 ms.
    Immediate,
    /// A shard paused on an unpublished hole with little drained: re-check soon without spinning.
    Short,
    /// Normal cadence (2 ms).
    Idle,
}

fn drain_now_paced() -> DrainPace {
    let mut guard = DRAIN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(d) = guard.as_mut() else {
        return DrainPace::Idle;
    };
    let (lost, next, behind, cur_epoch) = d.drain_batch();
    let count = d.records.len();
    let torn = TORN.load(std::sync::atomic::Ordering::Relaxed);
    let told = TORN_TOLD.load(std::sync::atomic::Ordering::Relaxed);
    if torn != 0 && torn >= told.saturating_mul(2).max(1) {
        TORN_TOLD.store(torn, std::sync::atomic::Ordering::Relaxed);
        tracing::warn!(
            torn,
            "table copies: compact ring records a writer from a lap before stored into, counted as lost (#755 P96)"
        );
    }
    if count != 0 || lost != 0 || behind || d.behind {
        (d.sink)(
            &d.records,
            lost,
            next,
            behind,
            d.prev_behind,
            d.prev_epoch,
            &d.stragglers,
        );
        d.records.clear();
        d.stragglers.clear();
    }
    d.behind = behind;
    if behind || lost != 0 {
        d.prev_behind = true;
    } else {
        d.prev_behind = false;
        d.prev_epoch = cur_epoch;
    }
    if lost != 0 || count >= COMPACT_RECORDS / 4 {
        DrainPace::Immediate
    } else if behind {
        DrainPace::Short
    } else {
        DrainPace::Idle
    }
}

pub fn drain_now() {
    let _ = drain_now_paced();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    struct Ring {
        ptr: *mut u8,
        layout: std::alloc::Layout,
    }

    // SAFETY: the stubs and the drains reach it through atomics, as in the title.
    unsafe impl Send for Ring {}
    // SAFETY: as above.
    unsafe impl Sync for Ring {}

    impl Ring {
        fn new(size: usize) -> Self {
            let layout = std::alloc::Layout::from_size_align(size, 4096).unwrap();
            // SAFETY: a non-zero size.
            let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
            assert!(!ptr.is_null(), "no memory for the ring");
            Self { ptr, layout }
        }
    }

    impl Drop for Ring {
        fn drop(&mut self) {
            // SAFETY: allocated with this layout.
            unsafe { std::alloc::dealloc(self.ptr, self.layout) }
        }
    }

    struct TitleThread {
        _teb: Box<[u64; 16]>,
    }

    impl TitleThread {
        fn enter() -> Self {
            Self::with_tid(pengvin_linux::thread::tid())
        }

        fn with_tid(tid: u32) -> Self {
            let mut teb = Box::new([0u64; 16]);
            teb[0x48 / 8] = u64::from(tid);
            set_gs(teb.as_ptr() as usize);
            Self { _teb: teb }
        }
    }

    impl Drop for TitleThread {
        fn drop(&mut self) {
            set_gs(0);
        }
    }

    fn set_gs(base: usize) {
        const ARCH_SET_GS: libc::c_int = 0x1001;
        // SAFETY: the test thread's own `GS:`, which nothing else of it uses on Linux.
        let done = unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, base) };
        assert_eq!(done, 0, "{}", std::io::Error::last_os_error());
    }

    fn mov_reg_reg(code: &mut Vec<u8>, dst: u8, src: u8) {
        let rex = 0x48 | ((src >> 3) << 2) | (dst >> 3);
        let modrm = 0xc0 | ((src & 7) << 3) | (dst & 7);
        code.extend([rex, 0x89, modrm]);
    }

    fn build_trampoline(
        site: &Site,
        stub_fn: impl FnOnce(usize, usize) -> Option<Vec<u8>>,
    ) -> extern "win64" fn(usize, usize, usize) {
        const R11: u8 = 11;
        const R12: u8 = 12;
        const R13: u8 = 13;
        let mut page = vec![0xccu8; 4096];
        let len = site.store + store_len(site);
        let stub_off = 256usize;
        let ret_off = 512usize;
        let fake_at = ret_off - len;

        let stub = stub_fn(fake_at, stub_off).expect("stub_code returned None");
        assert!(stub_off + stub.len() <= ret_off);

        let mut entry = vec![
            0x53, // push rbx
            0x55, // push rbp
            0x56, // push rsi
            0x57, // push rdi
            0x41, 0x54, // push r12
            0x41, 0x55, // push r13
            0x41, 0x56, // push r14
            0x41, 0x57, // push r15
        ];
        mov_reg_reg(&mut entry, R11, RCX);
        mov_reg_reg(&mut entry, R12, 2); // RDX
        mov_reg_reg(&mut entry, R13, R8);
        mov_reg_reg(&mut entry, site.base, R11);
        mov_reg_reg(&mut entry, site.index, R12);
        mov_reg_reg(&mut entry, site.source, R13);
        let jmp_rel = (stub_off as i64 - (entry.len() as i64 + 5)) as i32;
        entry.push(0xe9);
        entry.extend(jmp_rel.to_le_bytes());
        assert!(entry.len() <= stub_off);

        // Return epilogue at ret_off: restore non-volatile regs and return.
        let epilogue = [
            0x41, 0x5f, // pop r15
            0x41, 0x5e, // pop r14
            0x41, 0x5d, // pop r13
            0x41, 0x5c, // pop r12
            0x5f, // pop rdi
            0x5e, // pop rsi
            0x5d, // pop rbp
            0x5b, // pop rbx
            0xc3, // ret
        ];

        page[..entry.len()].copy_from_slice(&entry);
        page[stub_off..stub_off + stub.len()].copy_from_slice(&stub);
        page[ret_off..ret_off + epilogue.len()].copy_from_slice(&epilogue);
        let code = pengvin_linux::mem::code(&page).unwrap().as_ptr();
        // SAFETY: the entry above is win64 code taking three registers.
        unsafe { std::mem::transmute(code) }
    }

    fn waiting_on_a_late_writer(next: u64, taken: u64, record: usize, lap: usize) -> u64 {
        if next == taken {
            return 0;
        }
        // SAFETY: a record of a live ring.
        let held = unsafe { &*(record as *const AtomicU64) }.load(Ordering::SeqCst);
        let late = held != 0 && held <= next && (next + 1 - held).is_multiple_of(lap as u64);
        assert!(late, "behind after all writers joined: claim {next} of {taken} holds seq {held}");
        taken - next
    }

    fn noop_compact_sink(_: &[CompactCopy], _: u64, _: u64, _: bool, _: bool, _: u64, _: &[u64]) {}

    fn noop_begin_epoch() -> u64 {
        1
    }

    fn compact_issued(ring_addr: usize) -> u64 {
        let mut total = 0u64;
        for s in 0..COMPACT_SHARDS {
            total += unsafe { compact_counter(ring_addr, s) }.load(Ordering::SeqCst);
        }
        total
    }

    #[test]
    fn compact_all_six_sites_copy_and_record_accurately() {
        let _teb = TitleThread::enter();
        let ring = Ring::new(COMPACT_RING_BYTES);
        let ring_addr = ring.ptr as usize;
        let mut drain = CompactDrain {
            ring: ring_addr,
            next: [0; COMPACT_SHARDS],
            sink: noop_compact_sink,
            begin_epoch: noop_begin_epoch,
            records: Vec::with_capacity(64),
            behind: false,
            prev_behind: true,
            prev_epoch: 0,
            prev_taken: [0; COMPACT_SHARDS],
            stragglers: Vec::new(),
        };
        let mut dsts = vec![[0u32; 8]; SITES.len()];
        let srcs: Vec<[u32; 8]> = (0..SITES.len())
            .map(|i| std::array::from_fn(|w| 0x2000_0000 + (i as u32) * 16 + w as u32))
            .collect();

        for (num, site) in SITES.iter().enumerate() {
            let call = build_trampoline(site, |at, stub| {
                stub_code_compact(site, at, stub, ring_addr)
            });
            let base = dsts.as_mut_ptr() as usize;
            let index = num * 32;
            let src = &srcs[num] as *const [u32; 8] as usize;
            call(base, index, src);
            assert_eq!(dsts[num], srcs[num], "compact site {num} payload mismatch");
        }

        let (lost, next_total, behind, _) = drain.drain_batch();
        assert_eq!(lost, 0);
        assert!(!behind);
        assert_eq!(next_total, SITES.len() as u64);
        assert_eq!(compact_issued(ring_addr), SITES.len() as u64);
        assert_eq!(drain.records.len(), SITES.len());
        for (num, &(got_dst, got_words)) in drain.records.iter().enumerate() {
            let expected_dst = (dsts.as_ptr() as usize + num * 32) as u64;
            assert_eq!(got_dst, expected_dst);
            assert_eq!(got_words, srcs[num], "compact site {num} ring words mismatch");
        }
    }

    #[test]
    fn compact_ring_concurrent_race_writes_zero_wrong_slots() {
        let ring = Arc::new(Ring::new(COMPACT_RING_BYTES));
        let ring_addr = ring.ptr as usize;
        let call = build_trampoline(&SITES[0], |at, stub| {
            stub_code_compact(&SITES[0], at, stub, ring_addr)
        });
        let call_addr = call as usize;

        const THREADS: usize = 6;
        const ITERS: usize = 200_000;
        let done = Arc::new(AtomicBool::new(false));
        let drained_records = Arc::new(AtomicU64::new(0));
        let drained_lost = Arc::new(AtomicU64::new(0));

        let done_reader = Arc::clone(&done);
        let drained_records_r = Arc::clone(&drained_records);
        let drained_lost_r = Arc::clone(&drained_lost);
        let reader = std::thread::spawn(move || {
            let mut drain = CompactDrain {
                ring: ring_addr,
                next: [0; COMPACT_SHARDS],
                sink: noop_compact_sink,
                begin_epoch: noop_begin_epoch,
                records: Vec::with_capacity(COMPACT_INITIAL_CAP),
                behind: false,
                prev_behind: true,
                prev_epoch: 0,
                prev_taken: [0; COMPACT_SHARDS],
                stragglers: Vec::new(),
            };
            loop {
                let (lost, next_total, _behind, _) = drain.drain_batch();
                assert!(
                    next_total <= compact_issued(ring_addr),
                    "drained exceeded issued"
                );
                drained_records_r.fetch_add(drain.records.len() as u64, Ordering::Relaxed);
                drained_lost_r.fetch_add(lost, Ordering::Relaxed);
                drain.records.clear();
                if done_reader.load(Ordering::Acquire) {
                    let (lost2, final_next, behind2, _) = drain.drain_batch();
                    drained_records_r.fetch_add(drain.records.len() as u64, Ordering::Relaxed);
                    drained_lost_r.fetch_add(lost2, Ordering::Relaxed);
                    drain.records.clear();
                    let waiting: u64 = (0..COMPACT_SHARDS)
                        .map(|s| {
                            // SAFETY: a shard of the ring.
                            let taken = unsafe { compact_counter(ring_addr, s) }.load(Ordering::SeqCst);
                            let record = ring_addr
                                + COMPACT_HEADER_BYTES
                                + s * COMPACT_SHARD_BYTES
                                + (drain.next[s] as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD;
                            waiting_on_a_late_writer(drain.next[s], taken, record, COMPACT_RECORDS)
                        })
                        .sum();
                    assert_eq!(behind2, waiting != 0);
                    return (final_next, waiting);
                }
                std::thread::yield_now();
            }
        });

        let mut handles = Vec::new();
        for tid in 0..THREADS {
            handles.push(std::thread::spawn(move || {
                let _teb = TitleThread::enter();
                let f: extern "win64" fn(usize, usize, usize) = unsafe { std::mem::transmute(call_addr) };
                let src = [0xB000_0000u32 + tid as u32; 8];
                let mut dst = vec![[0u32; 8]; 64];
                let base = dst.as_mut_ptr() as usize;
                let src_ptr = &src as *const [u32; 8] as usize;
                for i in 0..ITERS {
                    let slot = i & 63;
                    f(base, slot * 32, src_ptr);
                }
                for (k, d) in dst.iter().enumerate() {
                    assert_eq!(*d, src, "compact thread {tid} slot {k} corrupted");
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        done.store(true, Ordering::Release);
        let (final_next, waiting) = reader.join().unwrap();
        let issued = compact_issued(ring_addr);
        assert_eq!(issued, (THREADS * ITERS) as u64);
        assert_eq!(final_next + waiting, issued);
        assert_eq!(
            drained_records.load(Ordering::Relaxed) + drained_lost.load(Ordering::Relaxed),
            final_next
        );
        let active_shards = (0..COMPACT_SHARDS)
            .filter(|&s| unsafe { compact_counter(ring_addr, s) }.load(Ordering::Relaxed) > 0)
            .count();
        assert!(active_shards >= 2, "expected sharding across threads, got {active_shards}");
    }

    #[test]
    fn compact_ring_wrap_and_behind_on_one_shard_still_drains_others() {
        let _teb = TitleThread::enter();
        let ring = Ring::new(COMPACT_RING_BYTES);
        let ring_addr = ring.ptr as usize;
        let call = build_trampoline(&SITES[0], |at, stub| {
            stub_code_compact(&SITES[0], at, stub, ring_addr)
        });
        let src = [77u32; 8];
        let mut dst = [0u32; 8];
        let total = COMPACT_RECORDS + 29;
        for _ in 0..total {
            call(&mut dst as *mut [u32; 8] as usize, 0, &src as *const [u32; 8] as usize);
        }
        let mut drain = CompactDrain {
            ring: ring_addr,
            next: [0; COMPACT_SHARDS],
            sink: noop_compact_sink,
            begin_epoch: noop_begin_epoch,
            records: Vec::with_capacity(COMPACT_INITIAL_CAP),
            behind: false,
            prev_behind: true,
            prev_epoch: 0,
            prev_taken: [0; COMPACT_SHARDS],
            stragglers: Vec::new(),
        };
        let (lost, next_total, behind, _) = drain.drain_batch();
        assert_eq!(lost, 29);
        assert!(!behind);
        assert_eq!(drain.records.len(), COMPACT_RECORDS);
        assert_eq!(next_total, total as u64);
        drain.records.clear();

        let s0_c = unsafe { compact_counter(ring_addr, 0) };
        let s0_claimed = s0_c.fetch_add(1, Ordering::AcqRel);
        let s0_at = ring_addr
            + COMPACT_HEADER_BYTES
            + (s0_claimed as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD;
        unsafe { &*(s0_at as *const AtomicU64) }.store(0, Ordering::Release);

        let s1_c = unsafe { compact_counter(ring_addr, 1) };
        let s1_claimed = s1_c.fetch_add(1, Ordering::AcqRel);
        let s1_at = ring_addr
            + COMPACT_HEADER_BYTES
            + COMPACT_SHARD_BYTES
            + (s1_claimed as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD;
        unsafe { ((s1_at + 8) as *mut u64).write_volatile(0xDEAD_BEEF_0000) };
        for w in 0..4usize {
            unsafe { ((s1_at + 16 + w * 8) as *mut u64).write_volatile(0x1111_2222_3333_4444) };
        }
        let check = compact_check(s1_claimed + 1, 0xDEAD_BEEF_0000, [0x1111_2222_3333_4444; 4]);
        unsafe { ((s1_at + 48) as *mut u64).write_volatile(check) };
        unsafe { &*(s1_at as *const AtomicU64) }.store(s1_claimed + 1, Ordering::Release);

        let (lost2, next_total2, behind2, _) = drain.drain_batch();
        assert_eq!(lost2, 0);
        assert!(behind2);
        assert_eq!(next_total2, total as u64 + 1);
        assert_eq!(
            drain.records,
            vec![(
                0xDEAD_BEEF_0000,
                [
                    0x3333_4444,
                    0x1111_2222,
                    0x3333_4444,
                    0x1111_2222,
                    0x3333_4444,
                    0x1111_2222,
                    0x3333_4444,
                    0x1111_2222
                ]
            )]
        );
        assert!(next_total2 < compact_issued(ring_addr));
    }

    #[test]
    fn compact_ring_drops_records_a_writer_from_a_lap_before_stored_into() {
        let _teb = TitleThread::enter();
        let ring = Ring::new(COMPACT_RING_BYTES);
        let ring_addr = ring.ptr as usize;
        let call = build_trampoline(&SITES[0], |at, stub| {
            stub_code_compact(&SITES[0], at, stub, ring_addr)
        });
        let src = [0x5151_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 4];
        for k in 0..4 {
            call(dst.as_mut_ptr() as usize, k * 32, &src as *const [u32; 8] as usize);
        }
        let shard = (0..COMPACT_SHARDS)
            .find(|&s| unsafe { compact_counter(ring_addr, s) }.load(Ordering::Relaxed) == 4)
            .expect("one shard took the four copies");
        let record = |k: usize| {
            ring_addr + COMPACT_HEADER_BYTES + shard * COMPACT_SHARD_BYTES + k * COMPACT_RECORD
        };
        let check_at = |k: usize| unsafe { ((record(k) + 48) as *const u64).read_volatile() };
        let words = |w: [u32; 8]| -> [u64; 4] {
            std::array::from_fn(|i| u64::from(w[2 * i]) | u64::from(w[2 * i + 1]) << 32)
        };
        assert_eq!(
            check_at(0),
            compact_check(1, dst.as_ptr() as u64, words(src)),
            "the stub's check is the drain's"
        );
        let late = [0x7777_0000u32, 9, 9, 9, 9, 9, 9, 9];
        for (i, q) in words(late).into_iter().enumerate() {
            unsafe { ((record(1) + 16 + 8 * i) as *mut u64).write_volatile(q) };
        }
        let late_dst = 0x4444_0000u64;
        let late_seq = 3u64.wrapping_sub(COMPACT_RECORDS as u64);
        unsafe { ((record(2) + 8) as *mut u64).write_volatile(late_dst) };
        for (i, q) in words(late).into_iter().enumerate() {
            unsafe { ((record(2) + 16 + 8 * i) as *mut u64).write_volatile(q) };
        }
        let late_check = compact_check(late_seq, late_dst, words(late));
        unsafe { ((record(2) + 48) as *mut u64).write_volatile(late_check) };
        let mut drain = CompactDrain {
            ring: ring_addr,
            next: [0; COMPACT_SHARDS],
            sink: noop_compact_sink,
            begin_epoch: noop_begin_epoch,
            records: Vec::with_capacity(8),
            behind: false,
            prev_behind: true,
            prev_epoch: 0,
            prev_taken: [0; COMPACT_SHARDS],
            stragglers: Vec::new(),
        };
        let torn_before = TORN.load(Ordering::Relaxed);
        let (lost, next_total, behind, _) = drain.drain_batch();
        assert_eq!((lost, next_total, behind), (2, 4, false));
        assert!(TORN.load(Ordering::Relaxed) - torn_before >= 2);
        let base = dst.as_ptr() as u64;
        assert_eq!(drain.records, vec![(base, src), (base + 96, src)]);
    }

    #[test]
    fn compact_ring_late_writer_after_a_lap_is_not_taken_for_the_newer_claim() {
        let _teb = TitleThread::enter();
        let ring = Ring::new(COMPACT_RING_BYTES);
        let ring_addr = ring.ptr as usize;
        let call = build_trampoline(&SITES[0], |at, stub| {
            stub_code_compact(&SITES[0], at, stub, ring_addr)
        });
        let src = [0x2222_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [0u32; 8];
        let copy = |dst: &mut [u32; 8]| {
            call(dst as *mut [u32; 8] as usize, 0, &src as *const [u32; 8] as usize)
        };
        copy(&mut dst);
        let shard = (0..COMPACT_SHARDS)
            .find(|&s| unsafe { compact_counter(ring_addr, s) }.load(Ordering::Relaxed) == 1)
            .expect("the copy took one shard");
        let counter = unsafe { compact_counter(ring_addr, shard) };
        let slot_of = |claim: u64| {
            ring_addr
                + COMPACT_HEADER_BYTES
                + shard * COMPACT_SHARD_BYTES
                + (claim as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD
        };
        let late = counter.fetch_add(1, Ordering::AcqRel);
        unsafe { &*(slot_of(late) as *const AtomicU64) }.store(0, Ordering::Release);
        for _ in 0..COMPACT_RECORDS {
            copy(&mut dst);
        }
        let newer = late + COMPACT_RECORDS as u64;
        let at = slot_of(late);
        assert_eq!(
            unsafe { &*(at as *const AtomicU64) }.load(Ordering::Acquire),
            newer + 1,
            "the lap's last claim published the slot"
        );
        let late_dst = 0x6666_0000u64;
        let late_words = [0x7777_0000u32, 9, 9, 9, 9, 9, 9, 9];
        unsafe { ((at + 8) as *mut u64).write_volatile(late_dst) };
        for i in 0..4 {
            let q = u64::from(late_words[2 * i]) | u64::from(late_words[2 * i + 1]) << 32;
            unsafe { ((at + 16 + 8 * i) as *mut u64).write_volatile(q) };
        }
        let mut drain = CompactDrain {
            ring: ring_addr,
            next: [0; COMPACT_SHARDS],
            sink: noop_compact_sink,
            begin_epoch: noop_begin_epoch,
            records: Vec::with_capacity(COMPACT_INITIAL_CAP),
            behind: false,
            prev_behind: true,
            prev_epoch: 0,
            prev_taken: [0; COMPACT_SHARDS],
            stragglers: Vec::new(),
        };
        let (lost, next_total, behind, _) = drain.drain_batch();
        assert!(
            !drain.records.contains(&(late_dst, late_words)),
            "the drain took the late writer's dst and words as claim {newer}'s copy"
        );
        assert_eq!((lost, next_total, behind), (3, newer + 1, false));
        assert_eq!(drain.records.len(), COMPACT_RECORDS - 1);
        let base = &dst as *const [u32; 8] as u64;
        assert!(drain.records.iter().all(|&r| r == (base, src)));
    }

    #[test]
    fn compact_ring_backlog_of_a_stalled_shard_is_handed_over_as_stragglers() {
        let _teb = TitleThread::enter();
        let ring = Ring::new(COMPACT_RING_BYTES);
        let ring_addr = ring.ptr as usize;
        let call = build_trampoline(&SITES[0], |at, stub| {
            stub_code_compact(&SITES[0], at, stub, ring_addr)
        });
        let src = [0x3333_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 4];
        let base = dst.as_mut_ptr() as usize;
        let copy = |slot: usize| call(base, slot * 32, &src as *const [u32; 8] as usize);
        copy(0);
        let shard = (0..COMPACT_SHARDS)
            .find(|&s| unsafe { compact_counter(ring_addr, s) }.load(Ordering::Relaxed) == 1)
            .expect("the copy took one shard");
        let counter = unsafe { compact_counter(ring_addr, shard) };
        let record = |claim: u64| {
            ring_addr
                + COMPACT_HEADER_BYTES
                + shard * COMPACT_SHARD_BYTES
                + (claim as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD
        };
        let held = counter.fetch_add(1, Ordering::AcqRel);
        unsafe { &*(record(held) as *const AtomicU64) }.store(0, Ordering::Release);
        copy(2);
        let mut drain = CompactDrain {
            ring: ring_addr,
            next: [0; COMPACT_SHARDS],
            sink: noop_compact_sink,
            begin_epoch: noop_begin_epoch,
            records: Vec::with_capacity(8),
            behind: false,
            prev_behind: true,
            prev_epoch: 0,
            prev_taken: [0; COMPACT_SHARDS],
            stragglers: Vec::new(),
        };
        let (_, _, behind, _) = drain.drain_batch();
        assert!(behind, "the drain stops at the held record");
        assert_eq!(drain.records, vec![(base as u64, src)]);
        assert!(drain.stragglers.is_empty());
        drain.records.clear();
        let held_dst = (base + 32) as u64;
        let words: [u64; 4] =
            std::array::from_fn(|i| u64::from(src[2 * i]) | u64::from(src[2 * i + 1]) << 32);
        unsafe {
            ((record(held) + 8) as *mut u64).write_volatile(held_dst);
            for (i, q) in words.into_iter().enumerate() {
                ((record(held) + 16 + 8 * i) as *mut u64).write_volatile(q);
            }
            ((record(held) + 48) as *mut u64).write_volatile(compact_check(
                held + 1,
                held_dst,
                words,
            ));
            (&*(record(held) as *const AtomicU64)).store(held + 1, Ordering::Release);
        }
        copy(3);
        let (lost, next_total, behind, _) = drain.drain_batch();
        assert_eq!((lost, next_total, behind), (0, 4, false));
        assert_eq!(
            drain.records,
            vec![
                (held_dst, src),
                (base as u64 + 64, src),
                (base as u64 + 96, src)
            ]
        );
        assert_eq!(drain.stragglers, vec![held_dst, base as u64 + 64]);
    }

    #[test]
    fn review2_an_older_record_handed_over_after_a_newer_one_is_a_straggler() {
        let ring = Ring::new(COMPACT_RING_BYTES);
        let ring_addr = ring.ptr as usize;
        let call = build_trampoline(&SITES[0], |at, stub| {
            stub_code_compact(&SITES[0], at, stub, ring_addr)
        });
        let src = [0x4444_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 2];
        let base = dst.as_mut_ptr() as usize;
        let (older, newer) = (3, 11);
        // The stub picks a shard by the low bits of the thread id it reads from `GS:`.
        let copy_in = |shard: usize, slot: usize| {
            let _teb = TitleThread::with_tid(shard as u32);
            call(base, slot * 32, &src as *const [u32; 8] as usize);
        };
        let mut drain = CompactDrain {
            ring: ring_addr,
            next: [0; COMPACT_SHARDS],
            sink: noop_compact_sink,
            begin_epoch: noop_begin_epoch,
            records: Vec::with_capacity(4),
            behind: false,
            prev_behind: true,
            prev_epoch: 0,
            prev_taken: [0; COMPACT_SHARDS],
            stragglers: Vec::new(),
        };
        let (first, second) = (base as u64, base as u64 + 32);
        drain.drain_batch_observed(|shard| {
            if shard == newer {
                copy_in(older, 0);
                copy_in(newer, 1);
            }
        });
        assert_eq!(drain.records, vec![(second, src)], "the drain read past the older copy's shard");
        assert!(drain.stragglers.is_empty());
        drain.records.clear();
        drain.drain_batch();
        assert_eq!(drain.records, vec![(first, src)]);
        assert_eq!(
            drain.stragglers,
            vec![first],
            "an older record came after a newer one of another shard and was no straggler"
        );
    }
    #[test]
    fn compact_consecutive_tids_spread_across_distinct_shards() {
        let ring = Ring::new(COMPACT_RING_BYTES);
        let ring_addr = ring.ptr as usize;
        let site = &SITES[0];
        let f = build_trampoline(site, |at, stub| stub_code_compact(site, at, stub, ring_addr));
        let src = [0x1122_3344u32; 8];
        let mut dst = [0u32; 8];

        let mut teb = Box::new([0u64; 16]);
        set_gs(teb.as_ptr() as usize);
        for tid in 1000u64..1008 {
            teb[0x48 / 8] = tid;
            f(dst.as_mut_ptr() as usize, 0, src.as_ptr() as usize);
        }
        set_gs(0);

        let counts: Vec<u64> = (0..COMPACT_SHARDS)
            .map(|s| unsafe { compact_counter(ring_addr, s) }.load(Ordering::Acquire))
            .collect();
        let active = counts.iter().filter(|&&c| c > 0).count();
        assert_eq!(
            active, 8,
            "8 consecutive native TIDs must map to 8 distinct shards, got counts={counts:?}"
        );
        for tid in 1000usize..1008 {
            assert_eq!(counts[tid & (COMPACT_SHARDS - 1)], 1);
        }
    }
}

#[cfg(test)]
mod pool_scan_tests {
    use super::*;
    use pengvin_probe::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static MARKED_SLOTS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    static MARK_ALL_COUNT: AtomicU64 = AtomicU64::new(0);

    fn rec_slot(slot: u64) {
        MARKED_SLOTS.lock().unwrap().push(slot);
    }

    fn rec_all() {
        MARK_ALL_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    fn reset_rec() {
        MARKED_SLOTS.lock().unwrap().clear();
        MARK_ALL_COUNT.store(0, Ordering::Relaxed);
    }

    #[test]
    fn compact_pool_scan_filters_pool_and_handles_lapped_ring() {
        let _lock = TEST_LOCK.lock().unwrap();
        reset_rec();
        let mut ring = vec![0u64; COMPACT_RING_BYTES / 8];
        let ring_addr = ring.as_mut_ptr() as usize;
        let cursors: [AtomicU64; COMPACT_SHARDS] = std::array::from_fn(|_| AtomicU64::new(0));
        let pool_start = 0x1_0000_0000u64;
        let pool_bytes = 10 << 20;

        let write_rec = |shard: usize, idx: u64, dst: u64| {
            let at = ring_addr
                + COMPACT_HEADER_BYTES
                + shard * COMPACT_SHARD_BYTES
                + (idx as usize & (COMPACT_RECORDS - 1)) * COMPACT_RECORD;
            unsafe {
                ((at + 8) as *mut u64).write_volatile(dst);
                (&*(at as *const AtomicU64)).store(idx + 1, Ordering::Release);
                compact_counter(ring_addr, shard).store(idx + 1, Ordering::Release);
            }
        };

        write_rec(0, 0, pool_start + 64);
        write_rec(0, 1, pool_start + pool_bytes);
        write_rec(0, 2, pool_start + pool_bytes - 32);
        write_rec(3, 0, pool_start - 32);
        write_rec(3, 1, pool_start + 4096);

        scan_compact_ring_for_pool(ring_addr, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 0);
        assert_eq!(
            *MARKED_SLOTS.lock().unwrap(),
            vec![pool_start + 64, pool_start + pool_bytes - 32, pool_start + 4096]
        );
        assert_eq!(cursors[0].load(Ordering::Acquire), 3);
        assert_eq!(cursors[3].load(Ordering::Acquire), 2);

        reset_rec();
        scan_compact_ring_for_pool(ring_addr, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert!(MARKED_SLOTS.lock().unwrap().is_empty());
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 0);

        reset_rec();
        let lapped = COMPACT_RECORDS as u64 + 10;
        unsafe { compact_counter(ring_addr, 1).store(lapped, Ordering::Release) };
        scan_compact_ring_for_pool(ring_addr, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 1);
        assert_eq!(cursors[1].load(Ordering::Acquire), 10);

        reset_rec();
        for idx in 10..lapped {
            write_rec(1, idx, pool_start + 8192);
        }
        scan_compact_ring_for_pool(ring_addr, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert_eq!(cursors[1].load(Ordering::Acquire), lapped);
        assert!(!MARKED_SLOTS.lock().unwrap().is_empty());
    }

}
