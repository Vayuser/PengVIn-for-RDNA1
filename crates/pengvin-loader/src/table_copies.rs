use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};

struct Site {
    at: usize,
    store: usize,
    bytes: &'static [u8],
    base: u8,
    index: u8,
    source: u8,
}

const RAX: u8 = 0;
const RCX: u8 = 1;
const RSP: u8 = 4;
const RSI: u8 = 6;
const RDI: u8 = 7;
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

const LANE_RECORDS: usize = 1 << 16;
const LANE_MASK: usize = LANE_RECORDS - 1;
const LANE_PUBLISHED: usize = 0;
const LANE_CLAIMED: usize = 8;
const LANE_OWNER: usize = 16;
const LANE_SHARED: usize = 24;
const LANE_LOCK: usize = 32;
const LANE_INDEX: usize = 40;
const LANE_LINE: usize = 64;
const LANE_DSTS: usize = LANE_LINE;
const LANE_WORDS: usize = LANE_DSTS + 8 * LANE_RECORDS;
const LANE_BYTES: usize = (LANE_WORDS + 32 * LANE_RECORDS).next_multiple_of(4096);
const MAX_LANES: usize = 1024;
const SHARED_LANE: usize = 0;
pub(crate) const TEB_LANE: usize = 0x1ff8;
const DRAIN_CHUNK: u64 = 1024;
const INITIAL_CAP: usize = 16_384;

const _: () = assert!(LANE_WORDS.is_multiple_of(32) && 4096usize.is_multiple_of(LANE_LINE));
const _: () = assert!(4096 - LANE_LINE + LANE_WORDS + 32 * LANE_RECORDS <= LANE_BYTES);
const _: () = assert!(TEB_LANE + 8 <= 0x2000 && LANE_INDEX + 8 <= LANE_DSTS);

fn store_len(site: &Site) -> usize {
    if site.bytes[site.store] == 0xc5 { 5 } else { 6 }
}

fn lea_rcx(base: u8, index: u8) -> Option<[u8; 4]> {
    if base & 7 == 5 || base == RSP || index == RSP {
        return None;
    }
    let rex = 0x48 | (index >> 3) << 1 | base >> 3;
    Some([rex, 0x8d, 0x0c, (index & 7) << 3 | (base & 7)])
}

#[derive(Clone, Copy)]
enum Label {
    Claim,
    Done,
    Unlock,
    Shared,
    Spin,
    Pause,
}

const JZ: &[u8] = &[0x0f, 0x84];
const JNE: &[u8] = &[0x0f, 0x85];
const JMP: &[u8] = &[0xe9];

#[derive(Default)]
struct Code {
    bytes: Vec<u8>,
    labels: [Option<usize>; 6],
    jumps: Vec<(usize, Label)>,
}

impl Code {
    fn put(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn put_u32(&mut self, value: usize) -> Option<()> {
        self.put(&u32::try_from(value).ok()?.to_le_bytes());
        Some(())
    }

    fn mark(&mut self, label: Label) {
        self.labels[label as usize] = Some(self.bytes.len());
    }

    fn jump(&mut self, op: &[u8], to: Label) {
        self.put(op);
        self.jumps.push((self.bytes.len(), to));
        self.put(&[0; 4]);
    }

    fn back_to(&mut self, stub: usize, to: usize) -> Option<()> {
        let rel = i32::try_from(to as i64 - (stub + self.bytes.len() + 5) as i64).ok()?;
        self.put(JMP);
        self.put(&rel.to_le_bytes());
        Some(())
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        for (at, to) in std::mem::take(&mut self.jumps) {
            let target = self.labels[to as usize]?;
            let rel = i32::try_from(target as i64 - (at + 4) as i64).ok()?;
            self.bytes[at..at + 4].copy_from_slice(&rel.to_le_bytes());
        }
        Some(self.bytes)
    }
}

fn stub_code(site: &Site, at: usize, stub: usize, shared: usize) -> Option<Vec<u8>> {
    if [site.base, site.index, site.source].contains(&RSP) {
        return None;
    }
    let len = site.store + store_len(site);
    let disp8 = |field: usize| u8::try_from(field).ok();
    let mut c = Code::default();
    c.put(&[0x50, 0x51, 0x52]);
    c.put(&[0x65, 0x48, 0x8b, 0x14, 0x25]);
    c.put_u32(TEB_LANE)?;
    c.put(&[0x48, 0x85, 0xd2]);
    c.jump(JZ, Label::Shared);
    c.put(&[0x64, 0x48, 0x8b, 0x04, 0x25, 0, 0, 0, 0]);
    c.put(&[0x48, 0x3b, 0x42, disp8(LANE_OWNER)?]);
    c.jump(JNE, Label::Shared);
    c.mark(Label::Claim);
    c.put(&[0x48, 0xff, 0x42, disp8(LANE_CLAIMED)?]);
    c.put(&[0x52]);
    c.put(&[0x48, 0x8b, 0x44, 0x24, 0x18]);
    c.put(&[0x48, 0x8b, 0x4c, 0x24, 0x10]);
    c.put(&[0x48, 0x8b, 0x54, 0x24, 0x08]);
    c.put(&site.bytes[..len]);
    c.put(&lea_rcx(site.base, site.index)?);
    c.put(&[0x48, 0x8b, 0x14, 0x24]);
    c.put(&[0x48, 0x8b, 0x42, disp8(LANE_PUBLISHED)?]);
    c.put(&[0x25]);
    c.put_u32(LANE_MASK)?;
    c.put(&[0x48, 0x89, 0x8c, 0xc2]);
    c.put_u32(LANE_DSTS)?;
    c.put(&[0xc1, 0xe0, 0x05]);
    c.put(&[0xc5, 0xfc, 0x11, 0x84, 0x02]);
    c.put_u32(LANE_WORDS)?;
    c.put(&[0x48, 0xff, 0x42, disp8(LANE_PUBLISHED)?]);
    c.put(&[0x80, 0x7a, disp8(LANE_SHARED)?, 0]);
    c.jump(JNE, Label::Unlock);
    c.mark(Label::Done);
    c.put(&[0x5a, 0x5a, 0x59, 0x58]);
    c.back_to(stub, at + len)?;
    c.mark(Label::Unlock);
    c.put(&[0xc7, 0x42, disp8(LANE_LOCK)?, 0, 0, 0, 0]);
    c.jump(JMP, Label::Done);
    c.mark(Label::Shared);
    c.put(&[0x48, 0xba]);
    c.put(&(shared as u64).to_le_bytes());
    c.mark(Label::Spin);
    c.put(&[0x83, 0x7a, disp8(LANE_LOCK)?, 0]);
    c.jump(JNE, Label::Pause);
    c.put(&[0xb8, 1, 0, 0, 0]);
    c.put(&[0x87, 0x42, disp8(LANE_LOCK)?]);
    c.put(&[0x85, 0xc0]);
    c.jump(JZ, Label::Claim);
    c.mark(Label::Pause);
    c.put(&[0xf3, 0x90]);
    c.jump(JMP, Label::Spin);
    c.finish()
}

pub type CompactCopy = (u64, [u32; 8]);

/// `(records, lost, next, behind, prev_behind, prev_epoch, stragglers)`: `stragglers` are the
/// destinations of records claimed before the previous drain read the lanes' claims, which may be
/// older than records of other lanes already handed over.
pub type CompactSink = fn(&[CompactCopy], u64, u64, bool, bool, u64, &[u64]);

pub(crate) struct Lanes {
    at: [AtomicUsize; MAX_LANES],
    made: AtomicUsize,
    free: pengvin_probe::Mutex<Vec<usize>>,
}

static LANES: Lanes = Lanes::new();

#[inline]
fn field(lane: usize, at: usize) -> &'static AtomicU64 {
    unsafe { &*((lane + at) as *const AtomicU64) }
}

fn lane_offset(index: usize) -> usize {
    index * LANE_LINE % 4096
}

fn map_lane(index: usize) -> Option<usize> {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
    let at = unsafe {
        libc::mmap(std::ptr::null_mut(), LANE_BYTES, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0)
    };
    (at != libc::MAP_FAILED).then(|| at as usize + lane_offset(index))
}

fn this_thread() -> u64 {
    let at: u64;
    unsafe { std::arch::asm!("mov {}, fs:[0]", out(reg) at, options(nostack, readonly, preserves_flags)) };
    at
}

impl Lanes {
    const fn new() -> Self {
        Self {
            at: [const { AtomicUsize::new(0) }; MAX_LANES],
            made: AtomicUsize::new(0),
            free: pengvin_probe::Mutex::new(Vec::new()),
        }
    }

    #[inline]
    fn made(&self) -> usize {
        self.made.load(Ordering::Acquire)
    }

    #[inline]
    fn lane(&self, index: usize) -> usize {
        self.at[index].load(Ordering::Acquire)
    }

    fn make(&self, index: usize) -> Option<usize> {
        let lane = map_lane(index)?;
        field(lane, LANE_INDEX).store(index as u64, Ordering::Relaxed);
        if index == SHARED_LANE {
            field(lane, LANE_SHARED).store(1, Ordering::Relaxed);
        }
        self.at[index].store(lane, Ordering::Release);
        self.made.store(index + 1, Ordering::Release);
        Some(lane)
    }

    fn shared_in(&self, _free: &mut Vec<usize>) -> Option<usize> {
        if self.made() == 0 {
            return self.make(SHARED_LANE);
        }
        Some(self.lane(SHARED_LANE))
    }

    fn shared(&self) -> Option<usize> {
        self.shared_in(&mut self.free.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn take(&self, teb: usize, owner: u64) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if self.shared_in(&mut free).is_none() {
            return;
        }
        let lane = match free.pop() {
            Some(index) => self.lane(index),
            None => {
                let made = self.made();
                let Some(lane) = (made < MAX_LANES).then(|| self.make(made)).flatten() else {
                    static TOLD: std::sync::Once = std::sync::Once::new();
                    TOLD.call_once(|| {
                        tracing::warn!(lanes = made, "table copies: no lane left for a thread; its copies take the shared one")
                    });
                    return;
                };
                lane
            }
        };
        field(lane, LANE_OWNER).store(owner, Ordering::Release);
        unsafe { ((teb + TEB_LANE) as *mut usize).write(lane) };
    }

    fn give(&self, teb: usize) {
        let lane = unsafe { ((teb + TEB_LANE) as *mut usize).replace(0) };
        if lane == 0 {
            return;
        }
        field(lane, LANE_OWNER).store(0, Ordering::Release);
        let index = field(lane, LANE_INDEX).load(Ordering::Relaxed) as usize;
        self.free.lock().unwrap_or_else(|e| e.into_inner()).push(index);
    }

    fn issued(&self) -> u64 {
        (0..self.made())
            .map(|l| field(self.lane(l), LANE_CLAIMED).load(Ordering::SeqCst))
            .sum()
    }
}

impl Drop for Lanes {
    fn drop(&mut self) {
        for l in 0..self.made() {
            let base = self.lane(l) - lane_offset(l);
            unsafe { libc::munmap(base as *mut libc::c_void, LANE_BYTES) };
        }
    }
}

pub(crate) fn lane_taken(teb: usize) {
    LANES.take(teb, this_thread());
}

pub(crate) fn lane_given(teb: usize) {
    LANES.give(teb);
}

pub fn issued() -> u64 {
    LANES.issued()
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

    let Some(shared) = LANES.shared() else {
        tracing::warn!("table copies: no memory for the lanes; the table writers are left alone");
        return false;
    };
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
                crate::near::emit_near_stub("a table write noted", at, |stub| stub_code(site, at, stub, shared))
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
    *DRAIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(CompactDrain::new(&LANES, sink, begin_epoch)));
    let worker =
        pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Io, "table copies", 0, || {
            pin_worker();
            let mut pace = DrainPace::Idle;
            loop {
                match pace {
                    DrainPace::Immediate => std::thread::yield_now(),
                    DrainPace::Short => {
                        std::thread::park_timeout(std::time::Duration::from_micros(250));
                    }
                    DrainPace::Idle => {
                        std::thread::park_timeout(std::time::Duration::from_millis(1));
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

static WORKER_PIN: AtomicUsize = AtomicUsize::new(0);

pub fn set_worker_pin(pin: fn()) {
    WORKER_PIN.store(pin as usize, Ordering::Relaxed);
}

fn pin_worker() {
    let pin = WORKER_PIN.load(Ordering::Relaxed);
    if pin != 0 {
        // SAFETY: only `set_worker_pin` stores here, and only a `fn()`.
        let pin = unsafe { std::mem::transmute::<usize, fn()>(pin) };
        pin();
    }
}

struct CompactDrain<'a> {
    lanes: &'a Lanes,
    advanced: Box<[(usize, u64); MAX_LANES]>,
    /// Each lane's `claimed` as the previous drain read it once it had read every lane's
    /// `published`: a record below it was claimed before then, and is a straggler when it comes
    /// only now.
    prev_claimed: Box<[u64; MAX_LANES]>,
    claimed: Box<[u64; MAX_LANES]>,
    taken: Box<[u64; MAX_LANES]>,
    sink: CompactSink,
    begin_epoch: fn() -> u64,
    records: Vec<CompactCopy>,
    stragglers: Vec<u64>,
    prev_behind: bool,
    prev_epoch: u64,
}

struct Drained {
    lost: u64,
    next: u64,
    pending: bool,
    epoch: u64,
}

static DRAIN: pengvin_probe::Mutex<Option<Box<CompactDrain<'static>>>> = pengvin_probe::Mutex::new(None);
static POOL_SCAN_LOCK: pengvin_probe::Mutex<()> = pengvin_probe::Mutex::new(());
static POOL_SCAN: [AtomicU64; MAX_LANES] = [const { AtomicU64::new(0) }; MAX_LANES];

pub fn scan_pool_writes(
    pool_start: u64,
    pool_bytes: u64,
    mark_slot: fn(u64),
    mark_all: fn(),
) {
    if pool_start == 0 || pool_bytes == 0 {
        return;
    }
    let made = LANES.made();
    let any_new = (0..made).any(|l| {
        field(LANES.lane(l), LANE_PUBLISHED).load(Ordering::Acquire) != POOL_SCAN[l].load(Ordering::Acquire)
    });
    if !any_new {
        return;
    }
    let _guard = POOL_SCAN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    scan_lanes_for_pool(&LANES, &POOL_SCAN, pool_start, pool_bytes, mark_slot, mark_all);
}

#[inline]
fn record_dst(lane: usize, index: u64) -> u64 {
    let k = index as usize & LANE_MASK;
    unsafe { ((lane + LANE_DSTS + 8 * k) as *const u64).read_volatile() }
}

#[inline]
fn record_words(lane: usize, index: u64) -> [u32; 8] {
    let k = index as usize & LANE_MASK;
    unsafe { ((lane + LANE_WORDS + 32 * k) as *const [u32; 8]).read_volatile() }
}

#[inline]
fn first_whole(lane: usize, from: u64) -> u64 {
    fence(Ordering::Acquire);
    let claimed = field(lane, LANE_CLAIMED).load(Ordering::Relaxed);
    from.max(claimed.saturating_sub(LANE_RECORDS as u64))
}

fn scan_lanes_for_pool(
    lanes: &Lanes,
    cursors: &[AtomicU64; MAX_LANES],
    pool_start: u64,
    pool_bytes: u64,
    mark_slot: fn(u64),
    mark_all: fn(),
) {
    let mut dsts = [0u64; DRAIN_CHUNK as usize];
    for (l, cursor) in cursors.iter().enumerate().take(lanes.made()) {
        let lane = lanes.lane(l);
        let published = field(lane, LANE_PUBLISHED).load(Ordering::Acquire);
        let mut next = cursor.load(Ordering::Relaxed);
        if published == next {
            continue;
        }
        let mut lost = published - next > LANE_RECORDS as u64;
        if lost {
            next = published - LANE_RECORDS as u64;
        }
        let mut marked = u64::MAX;
        while next < published {
            let end = published.min(next + DRAIN_CHUNK);
            for i in next..end {
                dsts[(i - next) as usize] = record_dst(lane, i);
            }
            let whole = first_whole(lane, next);
            lost |= whole > next;
            for i in whole..end {
                let dst = dsts[(i - next) as usize];
                let off = dst.wrapping_sub(pool_start);
                if off < pool_bytes && (off >> 11 != marked || off & 31 != 0) {
                    mark_slot(dst);
                    marked = off >> 11;
                }
            }
            next = end;
        }
        if lost {
            mark_all();
        }
        // Release store after all `mark_slot` / `mark_all` calls so the lock-free fast path never
        // returns before every scanned record's dirty bit is visible.
        cursor.store(next, Ordering::Release);
    }
}

impl<'a> CompactDrain<'a> {
    fn new(lanes: &'a Lanes, sink: CompactSink, begin_epoch: fn() -> u64) -> Self {
        Self {
            lanes,
            advanced: Box::new([(0, 0); MAX_LANES]),
            prev_claimed: Box::new([0; MAX_LANES]),
            claimed: Box::new([0; MAX_LANES]),
            taken: Box::new([0; MAX_LANES]),
            sink,
            begin_epoch,
            records: Vec::with_capacity(INITIAL_CAP),
            stragglers: Vec::new(),
            prev_behind: true,
            prev_epoch: 0,
        }
    }

    fn drain_batch(&mut self) -> Drained {
        self.drain_batch_observed(|_| {})
    }

    // `before_count` runs before each lane's counter is read, so a test can place a writer between two reads.
    fn drain_batch_observed(&mut self, mut before_count: impl FnMut(usize)) -> Drained {
        let epoch = (self.begin_epoch)();
        let made = self.lanes.made();
        let mut advanced = 0;
        let mut total = 0;
        for l in 0..made {
            before_count(l);
            let taken = field(self.lanes.lane(l), LANE_PUBLISHED).load(Ordering::SeqCst);
            total += taken;
            if taken != self.taken[l] {
                self.advanced[advanced] = (l, self.taken[l]);
                advanced += 1;
                self.taken[l] = taken;
            }
        }
        // Claims read once all lanes were: a record claimed below this second reading may predate one this drain takes, so the next drain hands it over as a straggler.
        let made = self.lanes.made();
        let mut pending = false;
        for l in 0..made {
            self.claimed[l] = field(self.lanes.lane(l), LANE_CLAIMED).load(Ordering::SeqCst);
            pending |= self.claimed[l] != self.taken[l];
        }
        let mut lost = 0u64;
        for &(l, mut next) in &self.advanced[..advanced] {
            let taken = self.taken[l];
            if taken - next > LANE_RECORDS as u64 {
                lost += taken - next - LANE_RECORDS as u64;
                next = taken - LANE_RECORDS as u64;
            }
            let lane = self.lanes.lane(l);
            let late = self.prev_claimed[l];
            while next < taken {
                let end = taken.min(next + DRAIN_CHUNK);
                let start = self.records.len();
                self.records.extend(
                    (next..end).map(|i| (record_dst(lane, i), record_words(lane, i))),
                );
                let whole = first_whole(lane, next);
                if whole > next {
                    let gone = (whole.min(end) - next) as usize;
                    self.records.drain(start..start + gone);
                    lost += gone as u64;
                }
                for i in whole..late.min(end) {
                    self.stragglers.push(self.records[start + (i - whole) as usize].0);
                }
                next = end;
            }
        }
        std::mem::swap(&mut self.prev_claimed, &mut self.claimed);
        Drained { lost, next: total, pending, epoch }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrainPace {
    /// A lane overflowed or saw a heavy burst: drain again without waiting.
    Immediate,
    /// Records came, or a claim was still in flight: re-check soon without spinning.
    Short,
    /// Normal cadence (1 ms).
    Idle,
}

fn drain_now_paced() -> DrainPace {
    let mut guard = DRAIN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(d) = guard.as_mut() else {
        return DrainPace::Idle;
    };
    let Drained { lost, next, pending, epoch } = d.drain_batch();
    let count = d.records.len();
    if count != 0 || lost != 0 {
        (d.sink)(&d.records, lost, next, false, d.prev_behind, d.prev_epoch, &d.stragglers);
        d.records.clear();
        d.stragglers.clear();
    }
    if lost != 0 {
        d.prev_behind = true;
    } else {
        d.prev_behind = false;
        d.prev_epoch = epoch;
    }
    if lost != 0 || count >= LANE_RECORDS / 4 {
        DrainPace::Immediate
    } else if count != 0 || pending {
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
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    const TEB_WORDS: usize = 0x2000 / 8;

    struct TitleThread<'a> {
        teb: Box<[u64; TEB_WORDS]>,
        lanes: &'a Lanes,
    }

    impl<'a> TitleThread<'a> {
        fn enter(lanes: &'a Lanes) -> Self {
            let mut teb = Box::new([0u64; TEB_WORDS]);
            teb[0x48 / 8] = u64::from(pengvin_linux::thread::tid());
            lanes.take(teb.as_ptr() as usize, this_thread());
            set_gs(teb.as_ptr() as usize);
            Self { teb, lanes }
        }

        fn at(&self) -> usize {
            self.teb.as_ptr() as usize
        }

        fn lane(&self) -> usize {
            self.teb[TEB_LANE / 8] as usize
        }

        fn current(&self) {
            set_gs(self.at());
        }
    }

    impl Drop for TitleThread<'_> {
        fn drop(&mut self) {
            set_gs(0);
            self.lanes.give(self.at());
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
        let ret_off = 768usize;
        let fake_at = ret_off - len;

        let stub = stub_fn(fake_at, stub_off).expect("stub_code returned None");
        assert!(stub_off + stub.len() <= fake_at);

        let mut entry = vec![
            0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
        ];
        mov_reg_reg(&mut entry, R11, RCX);
        mov_reg_reg(&mut entry, R12, 2);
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
            0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5f, 0x5e, 0x5d, 0x5b, 0xc3,
        ];

        page[..entry.len()].copy_from_slice(&entry);
        page[stub_off..stub_off + stub.len()].copy_from_slice(&stub);
        page[ret_off..ret_off + epilogue.len()].copy_from_slice(&epilogue);
        let code = pengvin_linux::mem::code(&page).unwrap().as_ptr();
        // SAFETY: the entry above is win64 code taking three registers.
        unsafe { std::mem::transmute(code) }
    }

    fn copier(lanes: &Lanes, site: &Site) -> extern "win64" fn(usize, usize, usize) {
        let shared = lanes.shared().expect("a shared lane");
        build_trampoline(site, |at, stub| stub_code(site, at, stub, shared))
    }

    fn noop_compact_sink(_: &[CompactCopy], _: u64, _: u64, _: bool, _: bool, _: u64, _: &[u64]) {}

    fn noop_begin_epoch() -> u64 {
        1
    }

    fn published(lane: usize) -> u64 {
        field(lane, LANE_PUBLISHED).load(Ordering::SeqCst)
    }

    fn claimed(lane: usize) -> &'static AtomicU64 {
        field(lane, LANE_CLAIMED)
    }

    fn put_record(lane: usize, index: u64, dst: u64, words: [u32; 8]) {
        let k = index as usize & LANE_MASK;
        unsafe {
            ((lane + LANE_DSTS + 8 * k) as *mut u64).write_volatile(dst);
            ((lane + LANE_WORDS + 32 * k) as *mut [u32; 8]).write_volatile(words);
        }
    }

    #[test]
    fn compact_all_six_sites_copy_and_record_accurately() {
        let lanes = Box::new(Lanes::new());
        let thread = TitleThread::enter(&lanes);
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let mut dsts = vec![[0u32; 8]; SITES.len()];
        let srcs: Vec<[u32; 8]> = (0..SITES.len())
            .map(|i| std::array::from_fn(|w| 0x2000_0000 + (i as u32) * 16 + w as u32))
            .collect();

        for (num, site) in SITES.iter().enumerate() {
            let call = copier(&lanes, site);
            let base = dsts.as_mut_ptr() as usize;
            let index = num * 32;
            let src = &srcs[num] as *const [u32; 8] as usize;
            call(base, index, src);
            assert_eq!(dsts[num], srcs[num], "compact site {num} payload mismatch");
        }

        let drained = drain.drain_batch();
        assert_eq!(drained.lost, 0);
        assert!(!drained.pending);
        assert_eq!(drained.next, SITES.len() as u64);
        assert_eq!(lanes.issued(), SITES.len() as u64);
        assert_eq!(published(thread.lane()), SITES.len() as u64, "the thread's own lane took every copy");
        assert_eq!(published(lanes.lane(SHARED_LANE)), 0);
        assert_eq!(drain.records.len(), SITES.len());
        for (num, &(got_dst, got_words)) in drain.records.iter().enumerate() {
            let expected_dst = (dsts.as_ptr() as usize + num * 32) as u64;
            assert_eq!(got_dst, expected_dst);
            assert_eq!(got_words, srcs[num], "compact site {num} lane words mismatch");
        }
    }

    #[test]
    fn compact_ring_concurrent_race_writes_zero_wrong_slots() {
        const THREADS: usize = 6;
        const ITERS: usize = 200_000;
        let lanes = Box::new(Lanes::new());
        let lanes: &Lanes = &lanes;
        let call = copier(lanes, &SITES[0]);
        let call_addr = call as usize;
        let done = AtomicBool::new(false);
        let ready = &std::sync::Barrier::new(THREADS + 1);
        let (final_next, records, lost) = std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let mut drain = CompactDrain::new(lanes, noop_compact_sink, noop_begin_epoch);
                let (mut records, mut lost) = (0u64, 0u64);
                ready.wait();
                loop {
                    let finished = done.load(Ordering::Acquire);
                    let drained = drain.drain_batch();
                    assert!(drained.next <= lanes.issued(), "drained exceeded issued");
                    records += drain.records.len() as u64;
                    lost += drained.lost;
                    drain.records.clear();
                    drain.stragglers.clear();
                    if finished {
                        assert!(!drained.pending, "a claim is left after all writers joined");
                        return (drained.next, records, lost);
                    }
                    std::thread::yield_now();
                }
            });
            let writers: Vec<_> = (0..THREADS)
                .map(|tid| {
                    s.spawn(move || {
                        let _teb = TitleThread::enter(lanes);
                        ready.wait();
                        let f: extern "win64" fn(usize, usize, usize) =
                            unsafe { std::mem::transmute(call_addr) };
                        let src = [0xB000_0000u32 + tid as u32; 8];
                        let mut dst = vec![[0u32; 8]; 64];
                        let base = dst.as_mut_ptr() as usize;
                        let src_ptr = &src as *const [u32; 8] as usize;
                        for i in 0..ITERS {
                            f(base, (i & 63) * 32, src_ptr);
                        }
                        for (k, d) in dst.iter().enumerate() {
                            assert_eq!(*d, src, "compact thread {tid} slot {k} corrupted");
                        }
                    })
                })
                .collect();
            for w in writers {
                w.join().unwrap();
            }
            done.store(true, Ordering::Release);
            reader.join().unwrap()
        });
        assert_eq!(lanes.issued(), (THREADS * ITERS) as u64);
        assert_eq!(final_next, lanes.issued());
        assert_eq!(records + lost, final_next);
        let own = (1..lanes.made()).filter(|&l| published(lanes.lane(l)) > 0).count();
        assert_eq!(own, THREADS, "every writer had a lane of its own");
        assert_eq!(published(lanes.lane(SHARED_LANE)), 0);
    }

    #[test]
    fn compact_ring_wrap_and_behind_on_one_shard_still_drains_others() {
        let lanes = Box::new(Lanes::new());
        let first = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [77u32; 8];
        let mut dst = [0u32; 8];
        let total = LANE_RECORDS + 29;
        for _ in 0..total {
            call(&mut dst as *mut [u32; 8] as usize, 0, &src as *const [u32; 8] as usize);
        }
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert_eq!(drained.lost, 29);
        assert!(!drained.pending);
        assert_eq!(drain.records.len(), LANE_RECORDS);
        assert_eq!(drained.next, total as u64);
        drain.records.clear();

        claimed(first.lane()).fetch_add(1, Ordering::AcqRel);
        let second = TitleThread::enter(&lanes);
        let other = [0x1111_2222u32; 8];
        call(&mut dst as *mut [u32; 8] as usize, 0, &other as *const [u32; 8] as usize);
        let drained = drain.drain_batch();
        assert_eq!(drained.lost, 0);
        assert!(drained.pending, "the first lane's claim is in flight");
        assert_eq!(drained.next, total as u64 + 1);
        assert_eq!(drain.records, vec![(&dst as *const [u32; 8] as u64, other)]);
        assert!(drained.next < lanes.issued());
        drop(second);
        first.current();
    }

    #[test]
    fn a_record_a_writer_claimed_a_lap_past_is_lost() {
        let lanes = Box::new(Lanes::new());
        let thread = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [0x5151_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 4];
        for k in 0..4 {
            call(dst.as_mut_ptr() as usize, k * 32, &src as *const [u32; 8] as usize);
        }
        claimed(thread.lane()).fetch_add(LANE_RECORDS as u64 - 2, Ordering::AcqRel);
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.next), (2, 4));
        let base = dst.as_ptr() as u64;
        assert_eq!(drain.records, vec![(base + 64, src), (base + 96, src)]);
    }

    #[test]
    fn compact_ring_backlog_of_a_stalled_shard_is_handed_over_as_stragglers() {
        let lanes = Box::new(Lanes::new());
        let thread = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [0x3333_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 4];
        let base = dst.as_mut_ptr() as usize;
        let copy = |slot: usize| call(base, slot * 32, &src as *const [u32; 8] as usize);
        copy(0);
        let lane = thread.lane();
        let held = claimed(lane).fetch_add(1, Ordering::AcqRel);
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert!(drained.pending, "the drain sees the claim in flight");
        assert_eq!(drain.records, vec![(base as u64, src)]);
        assert!(drain.stragglers.is_empty());
        drain.records.clear();
        let held_dst = (base + 32) as u64;
        put_record(lane, held, held_dst, src);
        field(lane, LANE_PUBLISHED).store(held + 1, Ordering::Release);
        copy(3);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.next, drained.pending), (0, 3, false));
        assert_eq!(drain.records, vec![(held_dst, src), (base as u64 + 96, src)]);
        assert_eq!(drain.stragglers, vec![held_dst]);
    }

    #[test]
    fn review2_an_older_record_handed_over_after_a_newer_one_is_a_straggler() {
        let lanes = Box::new(Lanes::new());
        let older = TitleThread::enter(&lanes);
        let newer = TitleThread::enter(&lanes);
        let call = copier(&lanes, &SITES[0]);
        let src = [0x4444_0000u32, 1, 2, 3, 4, 5, 6, 7];
        let mut dst = [[0u32; 8]; 2];
        let base = dst.as_mut_ptr() as usize;
        let index_of = |t: &TitleThread| field(t.lane(), LANE_INDEX).load(Ordering::Relaxed) as usize;
        let (older_index, newer_index) = (index_of(&older), index_of(&newer));
        assert!(older_index < newer_index);
        let copy_in = |t: &TitleThread, slot: usize| {
            t.current();
            call(base, slot * 32, &src as *const [u32; 8] as usize);
        };
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let (first, second) = (base as u64, base as u64 + 32);
        drain.drain_batch_observed(|lane| {
            if lane == newer_index {
                copy_in(&older, 0);
                copy_in(&newer, 1);
            }
        });
        assert_eq!(drain.records, vec![(second, src)], "the drain read past the older copy's lane");
        assert!(drain.stragglers.is_empty());
        drain.records.clear();
        drain.drain_batch();
        assert_eq!(drain.records, vec![(first, src)]);
        assert_eq!(
            drain.stragglers,
            vec![first],
            "an older record came after a newer one of another lane and was no straggler"
        );
        drop(newer);
        older.current();
    }

    #[test]
    fn a_thread_on_a_teb_not_its_own_writes_the_shared_lane() {
        let lanes = Box::new(Lanes::new());
        let call = copier(&lanes, &SITES[0]);
        let src = [0x1122_3344u32; 8];
        let mut dst = [[0u32; 8]; 2];
        let base = dst.as_mut_ptr() as usize;
        let owner = TitleThread::enter(&lanes);
        let teb = owner.at();
        call(base, 0, src.as_ptr() as usize);
        std::thread::scope(|s| {
            s.spawn(|| {
                set_gs(teb);
                call(base, 32, src.as_ptr() as usize);
                set_gs(0);
            });
        });
        assert_eq!(published(owner.lane()), 1, "only the owner writes its lane");
        assert_eq!(published(lanes.lane(SHARED_LANE)), 1, "the borrower took the shared lane");
        let mut drain = CompactDrain::new(&lanes, noop_compact_sink, noop_begin_epoch);
        let drained = drain.drain_batch();
        assert_eq!((drained.lost, drained.next, drained.pending), (0, 2, false));
        let mut got = drain.records.clone();
        got.sort_unstable();
        assert_eq!(got, vec![(base as u64, src), (base as u64 + 32, src)]);
        assert_eq!(field(lanes.lane(SHARED_LANE), LANE_LOCK).load(Ordering::Relaxed), 0, "the shared lane is left unlocked");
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
        let lanes = Box::new(Lanes::new());
        for l in 0..4 {
            lanes.make(l).expect("a lane");
        }
        let cursors: [AtomicU64; MAX_LANES] = std::array::from_fn(|_| AtomicU64::new(0));
        let pool_start = 0x1_0000_0000u64;
        let pool_bytes = 10 << 20;

        let write_rec = |l: usize, idx: u64, dst: u64| {
            let lane = lanes.lane(l);
            let k = idx as usize & LANE_MASK;
            unsafe { ((lane + LANE_DSTS + 8 * k) as *mut u64).write_volatile(dst) };
            field(lane, LANE_CLAIMED).store(idx + 1, Ordering::Release);
            field(lane, LANE_PUBLISHED).store(idx + 1, Ordering::Release);
        };

        write_rec(0, 0, pool_start + 64);
        write_rec(0, 1, pool_start + pool_bytes);
        write_rec(0, 2, pool_start + pool_bytes - 32);
        write_rec(3, 0, pool_start - 32);
        write_rec(3, 1, pool_start + 4096);

        scan_lanes_for_pool(&lanes, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 0);
        assert_eq!(
            *MARKED_SLOTS.lock().unwrap(),
            vec![pool_start + 64, pool_start + pool_bytes - 32, pool_start + 4096]
        );
        assert_eq!(cursors[0].load(Ordering::Acquire), 3);
        assert_eq!(cursors[3].load(Ordering::Acquire), 2);

        reset_rec();
        scan_lanes_for_pool(&lanes, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert!(MARKED_SLOTS.lock().unwrap().is_empty());
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 0);

        reset_rec();
        let lapped = LANE_RECORDS as u64 + 10;
        for idx in 10..lapped {
            write_rec(1, idx, pool_start + 8192);
        }
        scan_lanes_for_pool(&lanes, &cursors, pool_start, pool_bytes, rec_slot, rec_all);
        assert_eq!(MARK_ALL_COUNT.load(Ordering::Relaxed), 1, "a lapped lane marks the whole pool");
        assert_eq!(cursors[1].load(Ordering::Acquire), lapped);
        assert!(MARKED_SLOTS.lock().unwrap().iter().all(|&s| s == pool_start + 8192));
    }
}
