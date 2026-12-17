
static SKIPPED_EMPTY: AtomicU64 = AtomicU64::new(0);
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Once, OnceLock};
use pengvin_probe::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{self, QueueKind, VkCommandBuffer, VkResult, VkSemaphore};
use crate::d3d12x::{fence, list, sync, textures};
use crate::host_rt::Holds;
use crate::object::{
    self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid,
};
use crate::resource::{self, PAGEABLE_IIDS};
use crate::vk::compose::Space;

const QUEUE_IIDS: [Iid; 4] = [
    guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const TIMESTAMP_FREQUENCY: u64 = 100_000_000;
const PAGE: u64 = 64 << 10;

#[repr(C)]
struct CommandQueue {
    object: Object,
    kind: u32,
    desc: [u32; 4],
    lane: usize,
    pending_waits: Mutex<Vec<FenceWait>>,
}

impl Drop for CommandQueue {
    fn drop(&mut self) {
        let key = self as *const Self as usize;
        let mut order = order();
        let line = order.lines.remove(&key);
        if let Some(line) = &line {
            for n in line.ops.iter().filter_map(|p| p.barrier) {
                order.mappings.unapplied.remove(&n);
            }
        }
        if let Some(line) = &line
            && !line.ops.is_empty()
        {
            for p in &line.ops {
                if let Op::Present(_, _, _, token, plan) = p.op {
                    crate::pacing::presented(token, false, None);
                    if plan.is_some() {
                        crate::pacing::policy().settled();
                    }
                }
            }
            tracing::warn!(
                held = line.ops.len(),
                "a command queue released with work still waiting on fences no queue has signaled"
            );
        }
        drain(order);
        drop(line);
        sync::unassign(self.lane);
    }
}

enum Op {
    Execute(Vec<VkCommandBuffer>),
    Signal { fence: fence::FenceRef, sem: VkSemaphore, value: u64 },
    /// The planes, the title's frame current at PresentX (Anti-Lag's PRESENT index), and the token of the frame
    /// presented (its flip wait waits for it).
    Present(Vec<backend::PresentPlane>, u64, Option<crate::frame::QueuedPresent>, u64, Option<crate::pacing::Plan>),
    Mappings(Box<dyn FnOnce() + Send>),
}

struct FenceWait {
    fence: fence::FenceRef,
    sem: VkSemaphore,
    value: u64,
}

struct Pending {
    waits: Vec<FenceWait>,
    hold: Option<Hold>,
    op: Op,
    after: u64,
    barrier: Option<u64>,
    given: u64,
    /// The sampled run and present boundary this batch was enqueued under, so a deferred send is
    /// timed against them rather than against whatever run and boundary are current when it goes.
    mark: Option<crate::frame::PresentMark>,
    structures: Option<Holds>,
    stood: Option<Instant>,
    stalled: bool,
    counted_long: bool,
    counted_hang: bool,
    saw_unsent: bool,
}

fn invalidate_feed() {
    if let Some(vk) = backend::initialized()
        && let Ok(provider) = vk.ctx.title_provider()
        && let Some(arena) = provider.arena()
    {
        arena.invalidate_feed();
    }
}

impl Pending {
    fn feed(&self, covered: u64) -> sync::QueuedFeed {
        let barrier = !self.waits.is_empty() || matches!(self.hold, Some(Hold::Memory(_)));
        sync::QueuedFeed { given: (!barrier).then_some(self.given), covered }
    }

    fn new(waits: Vec<FenceWait>, hold: Option<Hold>, op: Op) -> Self {
        Pending { waits, hold, op, after: 0, barrier: None, given: 0, mark: None, structures: None, stood: None, stalled: false, counted_long: false, counted_hang: false, saw_unsent: false }
    }
}

#[derive(Clone)]
pub(crate) enum Hold {
    Memory(Gate),
    A8Copy(Arc<list::a8_copy::Copy>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gate {
    pub at: u64,
    pub func: u32,
    pub reference: u64,
    pub mask: u64,
    pub wide: bool,
}

impl Gate {
    pub(crate) fn new(at: u64, func: u32, reference: u64, mask: u64, wide: bool) -> Option<Gate> {
        let aligned = at.is_multiple_of(if wide { 8 } else { 4 });
        ((2..=7).contains(&func) && at != 0 && aligned).then_some(Gate { at, func, reference, mask, wide })
    }

    pub(crate) fn met(&self, value: u64) -> bool {
        let value = value & self.mask;
        let reference = self.reference;
        match self.func {
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            _ => value >= reference,
        }
    }
}

struct Mark {
    value: u64,
    wide: bool,
    sem: VkSemaphore,
    point: u64,
    seq: u64,
}

impl Mark {
    fn shows(&self, at: u64, gate: &Gate) -> Option<u64> {
        match (self.wide, gate.wide) {
            (true, true) | (false, false) if at == gate.at => Some(self.value),
            (true, false) if at == gate.at => Some(self.value & 0xffff_ffff),
            (true, false) if at + 4 == gate.at => Some(self.value >> 32),
            _ => None,
        }
    }
}

static MARKED: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());
pub(crate) fn marked(cmd: VkCommandBuffer, at: u64, value: u64, wide: bool) {
    {
        let mut cells = MARKED.lock().unwrap_or_else(|e| e.into_inner());
        cells.insert(at);
        if wide {
            cells.insert(at + 4);
        }
    }
    sync::marked(cmd, sync::Marked { at, value, wide });
}

fn marker_written(gate: &Gate) -> bool {
    let cells = MARKED.lock().unwrap_or_else(|e| e.into_inner());
    cells.contains(&gate.at) || (gate.wide && cells.contains(&(gate.at + 4)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writer {
    Pending(VkSemaphore, u64, Option<(VkSemaphore, u64)>),
    Finished(VkSemaphore, u64, Option<(VkSemaphore, u64)>),
}

impl Writer {
    fn point(self) -> (VkSemaphore, u64) {
        match self {
            Writer::Pending(sem, point, _) | Writer::Finished(sem, point, _) => (sem, point),
        }
    }

    fn also(self) -> Option<(VkSemaphore, u64)> {
        match self {
            Writer::Pending(_, _, also) | Writer::Finished(_, _, also) => also,
        }
    }
}

struct Line {
    lane: usize,
    ops: VecDeque<Pending>,
    busy: bool,
    in_flight_given: Option<u64>,
}

#[derive(Default)]
struct Order {
    lines: HashMap<usize, Line>,
    marks: HashMap<u64, Vec<Mark>>,
    mappings: Barriers,
    given: u64,
    gpu_waits: Vec<(VkSemaphore, u64)>,
    applying: u32,
    lane_busy: [bool; sync::LANES],
    in_flight_gpu_waits: usize,
    /// Where the count of card memory waits is told, and what it was last told.
    card_waits_at: CardWaitsAt,
    card_waits_told: usize,
    mark_seq: u64,
}

/// The atomic an [`Order`] tells its count of card memory waits: [`CARD_WAITS`], or a test's own.
#[derive(Clone, Copy)]
struct CardWaitsAt(&'static AtomicUsize);

impl Default for CardWaitsAt {
    fn default() -> Self {
        Self(&CARD_WAITS)
    }
}

/// Page-mapping copies are applied as soon as handed: the kernel orders its page-table job against submissions, so earlier work reads the old mapping and later work the new one.
#[derive(Default)]
struct Barriers {
    asked: u64,
    unapplied: std::collections::BTreeSet<u64>,
}

impl Barriers {
    fn passed(&self, after: u64) -> bool {
        self.unapplied.first().is_none_or(|&first| first > after)
    }
}

impl Order {
    fn pop(&mut self, key: usize, invalidate: impl FnOnce()) -> Option<(Pending, sync::QueuedFeed)> {
        let pending = self.lines.get_mut(&key)?.ops.pop_front()?;
        // take_in numbers every line under ORDER before the ensuing dirty-page scan.
        let feed = pending.feed(self.given);
        // Even a Signal or empty Execute can consume a CPU wait without flushing.
        if feed.given.is_none() {
            invalidate();
        }
        Some((pending, feed))
    }

    fn sent(&mut self, (sem, point): (VkSemaphore, u64), marks: &[sync::Marked]) {
        let Some(vk) = backend::get() else {
            return;
        };
        self.sent_with((sem, point), marks, |sem| vk.semaphore_value(sem));
    }

    fn sent_with(
        &mut self,
        (sem, point): (VkSemaphore, u64),
        marks: &[sync::Marked],
        reached_value: impl Fn(VkSemaphore) -> u64,
    ) {
        let mut reached: Vec<(VkSemaphore, u64)> = Vec::new();
        for m in marks {
            let cell = self.marks.entry(m.at).or_default();
            cell.retain(|w| {
                // A mark that still supplies a half the new mark does not cover stays, finished or
                // not: a wide mark keeps its high half under a later narrow mark at its address.
                if w.wide && !m.wide {
                    return true;
                }
                let at = match reached.iter().find(|r| r.0 == w.sem) {
                    Some(r) => r.1,
                    None => {
                        let at = reached_value(w.sem);
                        reached.push((w.sem, at));
                        at
                    }
                };
                at < w.point
            });
            self.mark_seq += 1;
            cell.push(Mark { value: m.value, wide: m.wide, sem, point, seq: self.mark_seq });
        }
        MARK_SEQ.store(self.mark_seq, Ordering::Release);
    }

    fn holding(&self, line: &Line) -> Option<Holds> {
        let front = line.ops.front()?;
        if line.busy || self.lane_busy.get(line.lane).copied().unwrap_or(false) {
            return Some(Holds::LINE);
        }
        if !ready(&front.waits) {
            return Some(Holds::FENCE);
        }
        if !self.mappings.passed(front.after) || self.held_for_apply(&front.op) {
            return Some(Holds::COPY);
        }
        match &front.hold {
            Some(Hold::Memory(gate)) if self.writer(gate).is_none() && !published_meets(gate) => Some(Holds::MEMORY),
            _ => None,
        }
    }

    fn earlier_in_flight(&self, key: usize, given: u64) -> bool {
        self.lines
            .iter()
            .any(|(&k, line)| k != key && line.in_flight_given.is_some_and(|g| g < given))
    }

    fn earlier_sendable(&self, key: usize, given: u64) -> bool {
        self.lines.iter().any(|(&k, line)| {
            k != key && line.ops.front().is_some_and(|f| f.given < given) && self.holding(line).is_none()
        })
    }

    fn earlier_unsent(&self, key: usize, given: u64) -> [u64; 4] {
        let mut by = [0; 4];
        for (&k, line) in &self.lines {
            if k == key {
                continue;
            }
            if line.in_flight_given.is_some_and(|g| g < given) {
                by[2] += 1;
            }
            let n = line.ops.iter().take_while(|o| o.given < given).count() as u64;
            if n == 0 {
                continue;
            }
            let at = match self.holding(line) {
                Some(Holds::FENCE) => 0,
                Some(Holds::MEMORY) => 1,
                Some(Holds::LINE) => 2,
                _ => 3,
            };
            by[at] += n;
        }
        by
    }

    fn gpu_waits_running(&mut self) -> &[(VkSemaphore, u64)] {
        let vk = backend::get();
        self.gpu_waits_running_with(|sem| vk.map_or(0, |vk| vk.semaphore_value(sem)))
    }

    fn gpu_waits_running_with(
        &mut self,
        reached_value: impl Fn(VkSemaphore) -> u64,
    ) -> &[(VkSemaphore, u64)] {
        self.gpu_waits.retain(|&(sem, point)| reached_value(sem) < point);
        self.publish_card_waits();
        &self.gpu_waits
    }

    /// A list with a memory wait the card runs is about to be sent: counted before its submission
    /// reads `pager_vram::staged`.
    fn card_wait_sending(&mut self) {
        self.in_flight_gpu_waits += 1;
        self.publish_card_waits();
    }

    /// The list [`Self::card_wait_sending`] counted was handed to the card at `point`, or its
    /// sending failed, perhaps once the list was sent (a retile flush after it can fail): then it
    /// is taken as sent at its lane's `last` point. It stays counted until the card reaches that
    /// point, whatever the title does with the list meanwhile.
    fn card_wait_sent(
        &mut self,
        point: Option<(VkSemaphore, u64)>,
        last: impl FnOnce() -> Option<(VkSemaphore, u64)>,
    ) {
        if let Some(point) = point.or_else(last) {
            self.gpu_waits.push(point);
            self.unnumber_copies();
        }
        self.in_flight_gpu_waits -= 1;
        self.publish_card_waits();
    }

    /// Tells `card_waits_at` ([`card_waits_running`]'s) how many lists with a memory wait the card
    /// runs are being sent or were sent and not seen passed, after every change of either, under
    /// the order's lock. Stored only when it changed, so most queue calls store nothing.
    fn publish_card_waits(&mut self) {
        let running = self.in_flight_gpu_waits + self.gpu_waits.len();
        if running != self.card_waits_told {
            self.card_waits_told = running;
            self.card_waits_at.0.store(running, Ordering::SeqCst);
        }
    }

    fn unnumber_copies(&mut self) {
        let dropped = self.mappings.unapplied.len() as u64;
        if dropped == 0 {
            return;
        }
        self.mappings.unapplied.clear();
        for op in self.lines.values_mut().flat_map(|l| l.ops.iter_mut()) {
            op.barrier = None;
        }
        static SEEN: Once = Once::new();
        SEEN.call_once(|| tracing::error!(dropped, "a memory wait the card runs is sent while page-mapping copies hold later work: they stop holding it until the wait finishes, since that work may write the value the card waits for"));
    }

    fn rider(&mut self, key: usize) -> Option<(fence::FenceRef, VkSemaphore, u64)> {
        let line = self.lines.get(&key)?;
        let next = line.ops.front()?;
        if !matches!(next.op, Op::Signal { .. }) || !next.waits.is_empty() || next.hold.is_some() || !self.mappings.passed(next.after) {
            return None;
        }
        let rider = self.lines.get_mut(&key)?.ops.pop_front()?;
        match rider.op {
            Op::Signal { fence, sem, value } => Some((fence, sem, value)),
            _ => None,
        }
    }

    fn held_for_apply(&self, op: &Op) -> bool {
        self.applying > 0 && matches!(op, Op::Execute(cmds) if sync::waits_on_gpu(cmds))
    }

    fn writer(&self, gate: &Gate) -> Option<(VkSemaphore, u64)> {
        let vk = backend::get()?;
        self.writer_with(gate, |sem| vk.semaphore_value(sem))
    }

    fn writer_with(
        &self,
        gate: &Gate,
        reached_value: impl Fn(VkSemaphore) -> u64,
    ) -> Option<(VkSemaphore, u64)> {
        self.found_writer(gate, reached_value).map(Writer::point)
    }

    fn sending_writer(&self, gate: &Gate) -> Option<Writer> {
        let vk = backend::get()?;
        self.found_writer(gate, |sem| vk.semaphore_value(sem))
    }

    fn found_writer(
        &self,
        gate: &Gate,
        reached_value: impl Fn(VkSemaphore) -> u64,
    ) -> Option<Writer> {
        let mut value = 0_u64;
        let mut points: [Option<(VkSemaphore, u64)>; 2] = [None, None];
        for (n, half) in [Some(gate.at), gate.wide.then(|| gate.at.wrapping_add(4))].into_iter().enumerate() {
            let Some(half) = half else { continue };
            let (low, below) = (half, half.wrapping_sub(4));
            let mark = [(low, self.marks.get(&low)), (below, self.marks.get(&below))]
                .into_iter()
                .flat_map(|(at, cell)| cell.into_iter().flatten().map(move |m| (at, m)))
                .filter(|&(at, m)| at == low || m.wide)
                .max_by_key(|(_, m)| m.seq)?;
            let part = if mark.0 == low { mark.1.value & 0xffff_ffff } else { mark.1.value >> 32 };
            value |= part << (32 * n);
            points[n] = Some((mark.1.sem, mark.1.point));
        }
        if !gate.met(value) {
            return None;
        }
        let first = points[0]?;
        // Two markers on one timeline semaphore (two submissions on one lane) are one wait, on the
        // later point: waiting on it covers the earlier one.
        let (first, second) = match points[1] {
            Some(other) if other.0 == first.0 => ((first.0, first.1.max(other.1)), None),
            other => (first, other),
        };
        let unfinished = |p: &(VkSemaphore, u64)| reached_value(p.0) < p.1;
        let (pending, done): (Vec<_>, Vec<_>) = [Some(first), second].into_iter().flatten().partition(unfinished);
        let mut ordered = pending.iter().chain(&done).copied();
        let (head, also) = (ordered.next()?, ordered.next());
        Some(if pending.is_empty() {
            Writer::Finished(head.0, head.1, also)
        } else {
            Writer::Pending(head.0, head.1, also)
        })
    }

    fn gate_writer_with(&self, gate: &Gate, recorded: bool, reached_value: impl Fn(VkSemaphore) -> u64) -> GateWriter {
        let previous = gate.at.wrapping_sub(4);
        let next = gate.at.wrapping_add(4);
        let mut seen = false;
        for (at, mark) in [previous, gate.at, next]
            .into_iter()
            .filter_map(|at| Some((at, self.marks.get(&at)?)))
            .flat_map(|(at, cell)| cell.iter().map(move |m| (at, m)))
        {
            if !(at == gate.at || (at == previous && mark.wide) || (at == next && gate.wide)) {
                continue;
            }
            if reached_value(mark.sem) < mark.point {
                return GateWriter::Sent;
            }
            seen = true;
        }
        if published_covers(gate) {
            return GateWriter::Hooked;
        }
        match (seen, recorded) {
            (true, _) => GateWriter::Done,
            (false, true) => GateWriter::Unsent,
            (false, false) => GateWriter::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateWriter {
    None,
    Unsent,
    Sent,
    Done,
    Hooked,
}

static ORDER: Mutex<Option<Order>> = Mutex::new(None);

struct OrderGuard(MutexGuard<'static, Option<Order>>);

impl std::ops::Deref for OrderGuard {
    type Target = Order;
    fn deref(&self) -> &Order {
        self.0.as_ref().expect("initialized when locked")
    }
}

impl std::ops::DerefMut for OrderGuard {
    fn deref_mut(&mut self) -> &mut Order {
        self.0.as_mut().expect("initialized when locked")
    }
}

fn order() -> OrderGuard {
    let mut g = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(Order::default);
    OrderGuard(g)
}

fn ready(waits: &[FenceWait]) -> bool {
    let vk = backend::get();
    waits.iter().all(|wait| {
        wait.fence.submitted_value() >= wait.value
            || vk.as_ref().is_none_or(|vk| vk.semaphore_value(wait.sem) >= wait.value)
    })
}

fn enqueue(q: &CommandQueue, waits: Vec<FenceWait>, op: Op) {
    enqueue_all(q, vec![Pending::new(waits, None, op)]);
}

fn enqueue_all(q: &CommandQueue, mut pending: Vec<Pending>) {
    for item in &mut pending {
        if let Op::Execute(cmds) = &item.op
            && crate::host_rt::lists_given(cmds)
        {
            item.structures = Some(Holds::default());
        }
    }
    let key = q as *const CommandQueue as usize;
    let mut order = order();
    take_in(&mut order, key, q.lane, pending);
    drain(order);
}

fn take_in(order: &mut Order, key: usize, lane: usize, pending: Vec<Pending>) {
    let card_waits = !order.gpu_waits_running().is_empty() || order.in_flight_gpu_waits > 0;
    let line = order.lines.entry(key).or_insert_with(|| Line {
        lane,
        ops: VecDeque::new(),
        busy: false,
        in_flight_given: None,
    });
    let mappings = &mut order.mappings;
    for mut p in pending {
        if matches!(p.op, Op::Mappings(..)) {
            invalidate_feed();
            // A copy that waits on a fence or behind other work can wait on work the title gives
            // later, so holding that work behind it could stand both still: it keeps the old order.
            let ordered = ready(&p.waits) && line.ops.iter().all(|o| o.barrier.is_some());
            if ordered && !card_waits {
                mappings.asked += 1;
                p.barrier = Some(mappings.asked);
                mappings.unapplied.insert(mappings.asked);
            }
        }
        // Preserve the boundary at enqueue, even if a worker delays submission.
        match &p.op {
            Op::Execute(cmds) => crate::vk::dlssg::enqueued(key, cmds),
            Op::Present(_, frame, ..) => crate::vk::dlssg::present_enqueued(key, *frame),
            _ => {}
        }
        p.after = p.barrier.map_or(mappings.asked, |n| n - 1);
        if let Op::Present(_, _, Some(timing), _, _) = &mut p.op {
            timing.queued_at_ns = crate::frame::monotonic_ns();
        }
        order.given += 1;
        p.given = order.given;
        line.ops.push_back(p);
    }
}

pub(crate) fn cpu_signaled() {
    drain(order());
}

/// Lists with a memory wait the card runs, being sent or sent and not seen passed: such a list
/// starts its work when the title writes that memory, with no queue point and so no prologue in
/// between. Counted from before its submission reads `pager_vram::staged` until the card reaches
/// its point.
static CARD_WAITS: AtomicUsize = AtomicUsize::new(0);

/// Whether a list with a memory wait the card runs may run ([`CARD_WAITS`]). No lock: one atomic
/// load, SeqCst for `pager_vram::place`'s handshake with the submission.
pub(crate) fn card_waits_running() -> bool {
    CARD_WAITS.load(Ordering::SeqCst) != 0
}

fn held(order: &mut Order, key: usize, by: Holds) {
    if let Some(Pending { op: Op::Execute(cmds), structures: Some(told), .. }) =
        order.lines.get_mut(&key).and_then(|l| l.ops.front_mut())
        && !told.has(by)
    {
        *told = told.with(by);
        crate::host_rt::held(cmds, by);
    }
}

fn drain(mut order: OrderGuard) {
    #[cfg(test)]
    let _purge_guard = PURGE_TEST_LOCK.read().unwrap_or_else(|e| e.into_inner());
    order.purge_freed();
    #[cfg(test)]
    drop(_purge_guard);
    loop {
        let mut progressed = false;
        let mut keys: Vec<usize> = order.lines.keys().copied().collect();
        // Check queues with a ready page-mapping copy at the front first so `pengvin-remaps`
        // receives the next legal copy (once earlier-given work is sent) before this drain
        // blocks in prologue recording or `vkQueueSubmit2` for later work.
        keys.sort_by_key(|key| {
            !matches!(
                order.lines.get(key).and_then(|l| l.ops.front()).map(|f| &f.op),
                Some(Op::Mappings(..))
            )
        });
        for key in keys {
            loop {
                let Some(line) = order.lines.get(&key) else {
                    break;
                };
                let Some(front) = line.ops.front() else {
                    break;
                };
                let lane_is_busy = order.lane_busy.get(line.lane).copied().unwrap_or(false);
                if line.busy || lane_is_busy || !ready(&front.waits) {
                    let by = if line.busy || lane_is_busy { Holds::LINE } else { Holds::FENCE };
                    held(&mut order, key, by);
                    break;
                }
                if !order.mappings.passed(front.after) || order.held_for_apply(&front.op) {
                    held(&mut order, key, Holds::COPY);
                    break;
                }
                let mut also = None;
                let writer = match &front.hold {
                    Some(Hold::Memory(gate)) => match order.sending_writer(gate) {
                        Some(writer) => {
                            also = writer.also();
                            Some(writer.point())
                        }
                        None if published_meets(gate) => None,
                        None => {
                            stand(&mut order, key);
                            held(&mut order, key, Holds::MEMORY);
                            break;
                        }
                    },
                    _ => None,
                };
                // The card changes the mapping after what was sent before the copy is applied: what
                // the title gave before it and is in flight or can go now is sent first.
                if front.barrier.is_some() && order.earlier_in_flight(key, front.given) {
                    held(&mut order, key, Holds::COPY);
                    break;
                }
                if front.barrier.is_some() && order.earlier_sendable(key, front.given) {
                    held(&mut order, key, Holds::COPY);
                    progressed = true;
                    break;
                }
                let lane = line.lane;
                let Some((popped, mut feed)) = order.pop(key, invalidate_feed) else {
                    break;
                };
                released_stand(&popped);
                let Pending { waits, op, hold, barrier, given, mark, .. } = popped;
                let (mut points, wait_fences): (Vec<_>, Vec<_>) =
                    waits.into_iter().map(|wait| ((wait.sem, wait.value), wait.fence)).unzip();
                points.extend(writer);
                points.extend(also);
                progressed = true;
                let mut staged = None;
                let op = match (hold, op) {
                    (Some(Hold::A8Copy(copy)), Op::Execute(cmds)) => {
                        staged = Some(copy);
                        Op::Execute(cmds)
                    }
                    (_, op) => op,
                };
                match op {
                    Op::Execute(cmds) if cmds.is_empty() && points.is_empty() && staged.is_none() => {}
                    Op::Execute(cmds) => {
                        let marks = sync::marks_in(&cmds);
                        let has_gpu_wait = sync::waits_on_gpu(&cmds);
                        // A DMA lane may send a retile flush after the lists (`flush_after_dma`),
                        // which a `Signal` of its own waits for and one in the lists' batch would not;
                        // an A8 copy's record can fail before the send.
                        let queued = order.lines.get(&key).and_then(|l| l.ops.front()).is_some_and(|p| matches!(p.op, Op::Signal { .. }));
                        let dma = backend::get().is_some_and(|vk| vk.lane_is_dma(lane));
                        let readback = super::readback::recorded_on(&cmds);
                        if readback || has_gpu_wait || staged.is_some() {
                            feed.given = None;
                        }
                        let rider = if may_ride(staged.is_some(), dma, readback) {
                            order.rider(key)
                        } else {
                            None
                        };
                        super::sends::behind(queued, rider.is_some());
                        let send = |order| {
                            let mut point = None;
                            let mut order = unlocked_submit(order, key, lane, Some(given), || {
                                point = execute_now(lane, &cmds, &points, wait_fences, staged, rider.as_ref(), mark, feed);
                            });
                            if let Some(point) = point {
                                order.sent(point, &marks);
                            }
                            (order, point)
                        };
                        let vk = backend::get();
                        let reached = |sem| vk.map_or(0, |vk| vk.semaphore_value(sem));
                        order = send_counted(order, has_gpu_wait, send, || sync::last_point(lane), reached);
                    }
                    Op::Signal { fence, sem, value } => {
                        order = unlocked_submit(order, key, lane, Some(given), || {
                            let sent = signal_now(lane, &points, sem, value);
                            if let Ok(point) = sent {
                                fence.mark_submitted(value);
                                let mut fences = wait_fences;
                                // One reference covers a fence used as both a wait and a signal.
                                fences.retain(|wait| wait.this() != fence.this());
                                fences.push(fence);
                                fence::track_submitted_fences(fences, point);
                            }
                        });
                    }
                    Op::Present(planes, title_frame, timing, token, plan) => {
                        let timing = timing.map(|call| {
                            let hold_ns = crate::frame::monotonic_ns() - call.queued_at_ns;
                            crate::light::Counter::Queue.add(hold_ns);
                            (call, hold_ns)
                        });
                        order = unlocked(order, key, || {
                            let _submitting = crate::um::bind_stats::submitting();
                            crate::um::flush_at_queue_point();
                            let shown = backend::present_planes(
                                &planes,
                                title_frame,
                                &points,
                                wait_fences,
                                lane,
                                timing,
                                feed,
                                token,
                                plan,
                            );
                            crate::pacing::presented(token, shown, sync::last_point(sync::GRAPHICS));
                            crate::d3d12x::bound::presented();
                        });
                    }
                    Op::Mappings(apply) => {
                        if let Some(l) = order.lines.get_mut(&key) {
                            l.busy = true;
                        }
                        let earlier = order.earlier_unsent(key, given);
                        if earlier.iter().any(|&n| n > 0) {
                            static SEEN: Once = Once::new();
                            SEEN.call_once(|| tracing::warn!(fence = earlier[0], memory = earlier[1], busy = earlier[2], other = earlier[3], "a page-mapping copy is handed while work the title gave before it is not sent: that work runs under the copy's mapping"));
                        }
                        let apply = Box::new(move || {
                            apply();
                            invalidate_feed();
                            drop(wait_fences);
                        });
                        if let Some((_, _, apply)) = remap((key, barrier, apply)) {
                            order = unlocked(order, key, || {
                                card_waits_finished();
                                apply();
                            });
                            order.applying -= 1;
                            if let Some(n) = barrier {
                                order.mappings.unapplied.remove(&n);
                            }
                        }
                    }
                }
            }
        }
        if !progressed {
            break;
        }
    }
}

type Remap = (usize, Option<u64>, Box<dyn FnOnce() + Send>);

static POST_REMAP_DRAIN: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

pub(crate) fn start_drain() {
    static DRAINER: Once = Once::new();
    DRAINER.call_once(|| {
        reserve_published();
        let spawned = crate::host_thread::spawn(pengvin_linux::thread::Class::Present, "pengvin-drain", || {
            crate::topology::pin_background_worker();
            let (pending, wake) = &POST_REMAP_DRAIN;
            loop {
                {
                    let mut p = pending.lock().unwrap_or_else(|e| e.into_inner());
                    let mut ticked = false;
                    while !*p && !ticked {
                        let (guard, timeout) = wake.wait_timeout(p, TICK).unwrap_or_else(|e| e.into_inner());
                        p = guard;
                        ticked = timeout.timed_out() && !*p;
                    }
                    *p = false;
                }
                drain(order());
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "the drain thread did not start: waits on the title's stores depend on other drains");
        }
    });
}

fn wake_drain() {
    let (pending, wake) = &POST_REMAP_DRAIN;
    let mut p = pending.lock().unwrap_or_else(|e| e.into_inner());
    if !*p {
        *p = true;
        wake.notify_one();
    }
}

const PUBLISHED_ROOM: usize = 4096;

fn reserve_published() {
    static RESERVED: Once = Once::new();
    RESERVED.call_once(|| {
        PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()).reserve(PUBLISHED_ROOM);
    });
}

/// The words the title stored itself and its store hook published: the address and the value last
/// seen there ([`title_stored`]). A leaf lock: nothing is taken while it is held, and the hook
/// never takes `ORDER`.
static PUBLISHED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

pub(crate) fn title_stored(at: u64, value: u64, init: bool) {
    reserve_published();
    {
        let mut published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner());
        match published.iter_mut().find(|(a, _)| *a == at) {
            Some((_, seen)) => *seen = if init { value } else { (*seen).max(value) },
            None => published.push((at, value)),
        }
    }
    wake_drain();
}

fn published_meets(gate: &Gate) -> bool {
    PUBLISHED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|&(at, value)| Mark { value, wide: true, sem: 0, point: 0, seq: 0 }.shows(at, gate).is_some_and(|v| gate.met(v)))
}

fn published_covers(gate: &Gate) -> bool {
    let end = gate.at + if gate.wide { 8 } else { 4 };
    PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(at, _)| at < end && at + 8 > gate.at)
}

fn published_could_meet(gate: &Gate) -> bool {
    PUBLISHED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|&(at, value)| Mark { value, wide: true, sem: 0, point: 0, seq: 0 }.shows(at, gate).is_some())
}

/// How long a memory wait stands on a published word alone (no marker sent) before it is said
/// to stand long. Measured: the title's store comes every 72.5 ms at the median, and the
/// longest gap was 2.5 s.
const STORE_LONG_AFTER: Duration = Duration::from_secs(5);

const STALL_AFTER: Duration = Duration::from_millis(100);

const TICK: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stand {
    Unsent,
    Nothing,
}

impl Stand {
    fn name(self) -> &'static str {
        match self {
            Stand::Unsent => "unsent",
            Stand::Nothing => "none",
        }
    }
}

fn stand_cause(front: &Pending) -> Stand {
    if front.saw_unsent { Stand::Unsent } else { Stand::Nothing }
}

fn released_stand(front: &Pending) {
    let Some(Hold::Memory(gate)) = &front.hold else {
        return;
    };
    if !front.stalled {
        return;
    }
    match stand_cause(front) {
        Stand::Unsent => {}
        Stand::Nothing => {
            static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() < 64 && !seen.contains(&gate.at) {
                seen.push(gate.at);
                let stood_ms = front.stood.map_or(0, |since| since.elapsed().as_millis() as u64);
                tracing::warn!(at = format_args!("{:#x}", gate.at), func = gate.func, reference = gate.reference, stood_ms, "a wait on memory stood with no writer known");
            }
        }
    }
}

fn stand(order: &mut Order, key: usize) {
    let Some(front) = order.lines.get(&key).and_then(|l| l.ops.front()) else {
        return;
    };
    let Some(Hold::Memory(gate)) = &front.hold else {
        return;
    };
    let gate = *gate;
    let (stood, done) = (front.stood, front.counted_long || front.counted_hang);
    let now = Instant::now();
    let Some(since) = stood else {
        if let Some(front) = order.lines.get_mut(&key).and_then(|l| l.ops.front_mut()) {
            front.stood = Some(now);
        }
        return;
    };
    let unsent = !front.saw_unsent
        && order.gate_writer_with(&gate, marker_written(&gate), |sem| backend::initialized().map_or(0, |vk| vk.semaphore_value(sem)))
            == GateWriter::Unsent;
    if let Some(front) = order.lines.get_mut(&key).and_then(|l| l.ops.front_mut()) {
        front.saw_unsent |= unsent;
    }
    if done || now.duration_since(since) < STALL_AFTER {
        return;
    }
    // A marker sent and not finished is a writer known: the part is not marked for the release
    // count, but a hang is a hang, so at 5 s it is counted with the cause "sent".
    if order.gate_writer_with(&gate, false, |sem| backend::initialized().map_or(0, |vk| vk.semaphore_value(sem))) == GateWriter::Sent {
        if now.duration_since(since) >= STORE_LONG_AFTER {
            count_hang(order, key, &gate, "sent");
        }
        return;
    }
    if published_could_meet(&gate) {
        if now.duration_since(since) >= STORE_LONG_AFTER {
            if let Some(front) = order.lines.get_mut(&key).and_then(|l| l.ops.front_mut()) {
                front.counted_long = true;
            }
            static SEEN_LONG: Mutex<Vec<u64>> = Mutex::new(Vec::new());
            let mut seen = SEEN_LONG.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() < 64 && !seen.contains(&gate.at) {
                seen.push(gate.at);
                let published = PUBLISHED.lock().unwrap_or_else(|e| e.into_inner()).iter()
                    .find(|&&(at, value)| Mark { value, wide: true, sem: 0, point: 0, seq: 0 }.shows(at, &gate).is_some())
                    .map(|&(_, v)| v);
                tracing::warn!(
                    at = format_args!("{:#x}", gate.at),
                    func = gate.func,
                    reference = gate.reference,
                    published = format_args!("{:#x}", published.unwrap_or(0)),
                    "a wait on memory stands on a title store that does not come"
                );
            }
        }
        return;
    }
    let Some(front) = order.lines.get_mut(&key).and_then(|l| l.ops.front_mut()) else {
        return;
    };
    front.stalled = true;
    if now.duration_since(since) < STORE_LONG_AFTER {
        return;
    }
    let cause = stand_cause(front).name();
    count_hang(order, key, &gate, cause);
}

fn count_hang(order: &mut Order, key: usize, gate: &Gate, cause: &str) {
    let Some(front) = order.lines.get_mut(&key).and_then(|l| l.ops.front_mut()) else {
        return;
    };
    if front.counted_hang {
        return;
    }
    front.counted_hang = true;
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    if LOGGED.fetch_add(1, Ordering::Relaxed) < 64 {
        tracing::warn!(at = format_args!("{:#x}", gate.at), func = gate.func, reference = gate.reference, cause, "a wait on memory stands 5 s with no writer sent");
    }
}

pub(crate) fn released(start: u64, len: u64) {
    #[cfg(test)]
    let _purge_guard = PURGE_TEST_LOCK.read().unwrap_or_else(|e| e.into_inner());
    released_inner(start, len);
}

fn released_inner(start: u64, len: u64) {
    if len == 0 {
        return;
    }
    let end = start.saturating_add(len);
    MARKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extract_if(start.saturating_sub(3)..end, |_| true)
        .for_each(drop);
    PUBLISHED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&(at, _)| !(at < end && at.saturating_add(8) > start));
    let upto = MARK_SEQ.load(Ordering::Acquire);
    PURGES.lock().unwrap_or_else(|e| e.into_inner()).push((start, end, upto));
    PURGES_ANY.store(true, Ordering::Release);
}

static PURGES: Mutex<Vec<(u64, u64, u64)>> = Mutex::new(Vec::new());
static PURGES_ANY: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static PURGE_TEST_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

static MARK_SEQ: AtomicU64 = AtomicU64::new(0);

impl Order {
    fn purge_freed(&mut self) {
        if !PURGES_ANY.swap(false, Ordering::AcqRel) {
            return;
        }
        let purges = std::mem::take(&mut *PURGES.lock().unwrap_or_else(|e| e.into_inner()));
        for (start, end, upto) in purges {
            let words = end.saturating_sub(start) / 4 + 2;
            let covers = |at: u64, m: &Mark| m.seq <= upto && at < end && at.saturating_add(if m.wide { 8 } else { 4 }) > start;
            if words <= self.marks.len() as u64 {
                for at in ((start.saturating_sub(4) & !3)..end).step_by(4) {
                    if let Some(cell) = self.marks.get_mut(&at) {
                        cell.retain(|m| !covers(at, m));
                    }
                }
            } else {
                for (&at, cell) in &mut self.marks {
                    cell.retain(|m| !covers(at, m));
                }
            }
        }
        self.marks.retain(|_, cell| !cell.is_empty());
    }
}

/// Applies a handed copy on the mapping thread, in the order handed, without waiting for the card's
/// work (see [`Barriers`]) except a memory wait the card runs: that could wait on work held behind
/// the copy while the kernel holds the page-table change behind it.
fn remap(job: Remap) -> Option<Remap> {
    static REMAPS: LazyLock<Mutex<std::sync::mpsc::Sender<Remap>>> = LazyLock::new(|| {
        let (send, taken) = std::sync::mpsc::channel::<Remap>();
        start_drain();
        let _ = pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Present, "pengvin-remaps", 0, move || {
            crate::topology::pin_background_worker();
            for (key, barrier, apply) in taken {
                card_waits_finished();
                apply();
                let mut order = order();
                order.applying -= 1;
                if let Some(l) = order.lines.get_mut(&key) {
                    l.busy = false;
                }
                if let Some(n) = barrier {
                    order.mappings.unapplied.remove(&n);
                }
                drop(order);
                wake_drain();
            }
        });
        Mutex::new(send)
    });
    REMAPS.lock().unwrap_or_else(|e| e.into_inner()).send(job).err().map(|e| e.0)
}

fn card_waits_finished() {
    loop {
        let running = {
            let mut order = order();
            let running = order.gpu_waits_running().to_vec();
            if running.is_empty() {
                order.applying += 1;
                return;
            }
            running
        };
        if !backend::get().is_some_and(|vk| vk.wait_semaphores(&running, false, u64::MAX)) {
            order().applying += 1;
            return;
        }
    }
}


fn unlocked(mut order: OrderGuard, key: usize, work: impl FnOnce()) -> OrderGuard {
    if let Some(l) = order.lines.get_mut(&key) {
        l.busy = true;
    }
    drop(order);
    work();
    let mut order = self::order();
    if let Some(l) = order.lines.get_mut(&key) {
        l.busy = false;
    }
    order
}

/// Sends lists through `send`, which hands the order back with the point they were sent at, if
/// any. A list with a memory wait the card runs (`card_wait`) is counted from before `send`, so
/// before its submission reads `pager_vram::staged`, until the card reaches that point
/// (`reached`), or the lane's `last` point if `send` gave none: the send may have failed once the
/// lists went out (a retile flush after them).
fn send_counted<G: std::ops::DerefMut<Target = Order>>(
    mut order: G,
    card_wait: bool,
    send: impl FnOnce(G) -> (G, Option<(VkSemaphore, u64)>),
    last: impl FnOnce() -> Option<(VkSemaphore, u64)>,
    reached: impl Fn(VkSemaphore) -> u64,
) -> G {
    if card_wait {
        order.card_wait_sending();
    }
    let (mut order, point) = send(order);
    if card_wait {
        order.gpu_waits_running_with(reached);
        order.card_wait_sent(point, last);
    }
    order
}

fn unlocked_submit(
    mut order: OrderGuard,
    key: usize,
    lane: usize,
    given: Option<u64>,
    work: impl FnOnce(),
) -> OrderGuard {
    if let Some(l) = order.lines.get_mut(&key) {
        l.busy = true;
        l.in_flight_given = given;
    }
    if let Some(b) = order.lane_busy.get_mut(lane) {
        *b = true;
    }
    drop(order);
    work();
    let mut order = self::order();
    #[cfg(test)]
    let _purge_guard = PURGE_TEST_LOCK.read().unwrap_or_else(|e| e.into_inner());
    order.purge_freed();
    #[cfg(test)]
    drop(_purge_guard);
    if let Some(l) = order.lines.get_mut(&key) {
        l.busy = false;
        l.in_flight_given = None;
    }
    if let Some(b) = order.lane_busy.get_mut(lane) {
        *b = false;
    }
    order
}

/// Whether a `Signal` queued behind lists may go in their send: not on a DMA lane (its retile flush
/// comes after the lists), not with an A8 copy (its record can fail before the send), and not when
/// a list has a recorded readback, which is registered only once the send has returned, so a title
/// fence the card reaches in it would be published before the rows are in title RAM.
fn may_ride(a8_copy: bool, dma_lane: bool, readback: bool) -> bool {
    !a8_copy && !dma_lane && !readback
}

#[allow(clippy::too_many_arguments)]
fn execute_now(
    lane: usize,
    cmds: &[VkCommandBuffer],
    waits: &[(VkSemaphore, u64)],
    fences: Vec<fence::FenceRef>,
    staged: Option<Arc<list::a8_copy::Copy>>,
    signal: Option<&(fence::FenceRef, VkSemaphore, u64)>,
    mark: Option<crate::frame::PresentMark>,
    feed: sync::QueuedFeed,
) -> Option<(VkSemaphore, u64)> {
    let _submitting = crate::um::bind_stats::submitting();
    crate::um::flush_at_queue_point();
    let a8_copy = staged.is_some();
    let mut fences = fences;
    fences.extend(signal.map(|(fence, _, _)| fence::FenceRef::new(fence.this())));
    let sent = sync::submit_retaining_fences(lane, cmds, waits, fences, staged, signal.map(|&(_, sem, value)| (sem, value)), mark, feed);
    match (&sent, signal) {
        (Ok(_), Some((fence, _, value))) => fence.mark_submitted(*value),
        (Err(_), Some((fence, sem, value))) => {
            if let Ok(point) = signal_now(lane, &[], *sem, *value) {
                fence.mark_submitted(*value);
                fence::track_submitted_fences(vec![fence::FenceRef::new(fence.this())], point);
            }
        }
        _ => {}
    }
    if let Err(res) = sent {
        tracing::error!(res, lane, "vkQueueSubmit2 failed in ExecuteCommandLists");
        if res == -4 {
            crate::d3d12x::report_failure("VK_ERROR_DEVICE_LOST in ExecuteCommandLists", true);
        } else if a8_copy {
            crate::d3d12x::report_failure("ExecuteCommandLists failed with a scheduled A8 texture copy", false);
        }
    }
    sent.ok().flatten()
}

fn signal_now(
    lane: usize,
    waits: &[(VkSemaphore, u64)],
    sem: VkSemaphore,
    value: u64,
) -> Result<Option<(VkSemaphore, u64)>, VkResult> {
    let _submitting = crate::um::bind_stats::submitting();
    crate::um::flush_at_queue_point();
    let sent = sync::submit_tracked_signal(lane, waits, (sem, value));
    if let Err(res) = sent {
        tracing::error!(res, value, "vkQueueSubmit2 failed in CommandQueue::Signal");
        if res == -4 {
            crate::d3d12x::report_failure("VK_ERROR_DEVICE_LOST in CommandQueue::Signal", true);
        }
    }
    sent
}
const _: () = assert!(std::mem::offset_of!(CommandQueue, kind) == 0x10);

fn queue<'a>(this: This) -> &'a CommandQueue {
    unsafe { &*this.cast::<CommandQueue>() }
}

impl CommandQueue {
    fn drain_waits(&self) -> Vec<FenceWait> {
        std::mem::take(&mut *self.pending_waits.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub(crate) extern "win64" fn create(
    _: This,
    desc_ptr: *const [u32; 4],
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let family = match desc[0] {
        0 | 2 | 3 => QueueKind::from_d3d12(desc[0]),
        _ => None,
    };
    let Some(family) = family else {
        tracing::warn!(kind = desc[0], "a command queue of a type there is no queue for is refused");
        return E_INVALIDARG;
    };
    if !object::is(iid, &QUEUE_IIDS) {
        return object::answer(QUEUE, iid, None, out);
    }
    if out.is_null() {
        return object::S_FALSE;
    }
    let lane = sync::assign(family);
    super::rq_null_tlas::start();
    super::card_formats::start();
    super::ray_diag::start();
    super::ambient::start();
    tracing::info!(
        kind = desc[0],
        priority = desc[1] as i32,
        flags = desc[2],
        lane,
        "command queue"
    );
    let table = if crate::device::newer() {
        &NEWER_FUNCTIONS
    } else {
        &FUNCTIONS
    };
    let q = Box::new(CommandQueue {
        object: Object::new(table),
        kind: desc[0],
        desc,
        lane,
        pending_waits: Mutex::new(Vec::new()),
    });
    object::hand_out(QUEUE, q, iid, &QUEUE_IIDS, out)
}

pub(crate) extern "win64" fn create_x(
    this: This,
    desc_ptr: *const [u32; 4],
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create(this, desc_ptr, iid, out)
}

extern "win64" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUEUE,
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}

extern "win64" fn release(this: This) -> u32 {
    object::release_boxed::<CommandQueue>(this)
}

extern "win64" fn execute(this: This, count: u32, lists_ptr: *const This) {
    if count == 0 || lists_ptr.is_null() {
        return;
    }
    let _executing = pengvin_probe::span!("d3d12x: command lists are handed to the queue", count);
    let q = queue(this);
    let lists = unsafe { std::slice::from_raw_parts(lists_ptr, count as usize) };
    let mut cmds = Vec::new();
    let mut pending = Vec::new();
    let mut batch = Vec::new();
    let mut hold = None;
    for &l in lists {
        for (cmd, at) in list::recorded_gates(l) {
            cmds.extend((cmd != 0).then_some(cmd));
            batch.extend((cmd != 0).then_some(cmd));
            if let Some(at) = at {
                pending.push(Pending::new(Vec::new(), hold.take(), Op::Execute(std::mem::take(&mut batch))));
                hold = Some(at);
            }
        }
        if let Some(cmd) = list::recorded_cmd(l).filter(|&c| c != 0) {
            // A closed list that recorded nothing carries a begun-and-ended empty buffer;
            // submitting it is pure overhead. Waits drained below are unaffected: if every
            // list is skipped and waits remain, the empty batch still enqueues and drains
            // as a wait-only submit, the same shape signal-only submits already take.
            if crate::d3d12x::skip_empty_lists() && list::closed_untouched(l) {
                SKIPPED_EMPTY.fetch_add(1, Ordering::Relaxed);
            } else {
                cmds.push(cmd);
                batch.push(cmd);
            }
        }
    }
    pending.push(Pending::new(Vec::new(), hold, Op::Execute(batch)));
    // Kept from here, not from the send: a batch can wait behind a fence past the present it
    // belongs to, and both the run and the boundary must be the ones current at this call.
    let reported = pending
        .iter()
        .filter(|item| matches!(&item.op, Op::Execute(batch) if !batch.is_empty()))
        .count() as u64;
    let mark = crate::frame::present_boundary(reported);
    for item in &mut pending {
        item.mark = mark;
    }
    let waits = q.drain_waits();
    if cmds.is_empty() && waits.is_empty() {
        return;
    }
    pending[0].waits = waits;
    sync::deferred(&cmds);
    enqueue_all(q, pending);
}

extern "win64" fn execute_x(
    this: This,
    count: u32,
    lists_ptr: *const This,
    _token: u64,
    _flags: u32,
) {
    execute(this, count, lists_ptr);
}

extern "win64" fn signal(this: This, fence_ptr: This, value: u64) -> HRESULT {
    if fence_ptr.is_null() {
        return E_INVALIDARG;
    }
    let q = queue(this);
    let waits = q.drain_waits();
    match fence::semaphore(fence_ptr) {
        Some(sem) => {
            enqueue(
                q,
                waits,
                Op::Signal {
                    fence: fence::FenceRef::new(fence_ptr),
                    sem,
                    value,
                },
            )
        }
        None => fence::notify_gpu_signal(fence_ptr, value),
    }
    S_OK
}

extern "win64" fn signal2_x(
    this: This,
    fence_ptr: This,
    value: u64,
    _flags: *const u8,
    _top: *const u8,
) -> HRESULT {
    signal(this, fence_ptr, value)
}

extern "win64" fn wait(this: This, fence_ptr: This, value: u64) -> HRESULT {
    if fence_ptr.is_null() {
        return E_INVALIDARG;
    }
    let q = queue(this);
    if let Some(sem) = fence::semaphore(fence_ptr) {
        q
            .pending_waits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(FenceWait { fence: fence::FenceRef::new(fence_ptr), sem, value });
    }
    S_OK
}

extern "win64" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(clock_frequency()) };
    S_OK
}

fn clock_frequency() -> u64 {
    static HZ: OnceLock<u64> = OnceLock::new();
    let Some(vk) = backend::get() else {
        return TIMESTAMP_FREQUENCY;
    };
    *HZ.get_or_init(|| match vk.timestamps(0).0 {
        ns if ns > 0.0 => (1e9 / ns).round() as u64,
        _ => TIMESTAMP_FREQUENCY,
    })
}

#[repr(C)]
struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
    source: *const [i32; 4],
    placement: *const [f32; 4],
    color_space: u32,
    scale_filter: u32,
    extended_count: u32,
    extended: *const u32,
    flags: u32,
}

#[repr(C)]
struct PresentParameters {
    immediate_threshold_percent: f32,
    views: u32,
    extended_count: u32,
    extended: *const u32,
    flags: u32,
}

const _: () = assert!(size_of::<Plane>() == 72 && size_of::<PresentParameters>() == 32);

#[derive(Clone, Copy, Debug, PartialEq)]
struct PlaneSetup {
    resources: u32,
    format: Option<u32>,
    size: Option<(u64, u32)>,
    color_space: u32,
    scale_filter: u32,
    extended: u32,
    flags: u32,
}

#[derive(Clone, Debug, PartialEq)]
struct PresentSetup {
    planes: Vec<PlaneSetup>,
    immediate_threshold_percent: Option<f32>,
    views: Option<u32>,
    extended: Option<(u32, Option<u32>)>,
    flags: Option<u32>,
}

fn note_setup(planes: &[Plane], parameters: Option<&PresentParameters>) {
    static LAST: Mutex<Option<PresentSetup>> = Mutex::new(None);
    let setup = PresentSetup {
        planes: planes
            .iter()
            .map(|p| {
                let made = (p.count > 0 && !p.resources.is_null())
                    .then(|| resource::made(unsafe { *p.resources }))
                    .flatten();
                PlaneSetup {
                    resources: p.count,
                    format: made.as_ref().map(|m| m.desc.format),
                    size: made.as_ref().map(|m| (m.desc.width, m.desc.height)),
                    color_space: p.color_space,
                    scale_filter: p.scale_filter,
                    extended: p.extended_count,
                    flags: p.flags,
                }
            })
            .collect(),
        immediate_threshold_percent: parameters.map(|p| p.immediate_threshold_percent),
        views: parameters.map(|p| p.views),
        extended: parameters.map(|p| {
            let first =
                (p.extended_count > 0 && !p.extended.is_null()).then(|| unsafe { *p.extended });
            (p.extended_count, first)
        }),
        flags: parameters.map(|p| p.flags),
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_ref() == Some(&setup) {
        return;
    }
    let unshown = setup.planes.len() > 2
        || setup.views.is_some_and(|v| v > 1)
        || setup
            .planes
            .iter()
            .any(|p| p.resources > 1 || Space::from_dxgi(p.color_space).is_none());
    if unshown {
        tracing::warn!(
            ?setup,
            "PresentX asks for an unsupported plane count, view count, separate alpha resource, or color space"
        );
    } else {
        tracing::info!(?setup, "PresentX parameters");
    }
    *last = Some(setup);
}

extern "win64" fn present(
    this: This,
    planes: u32,
    parameters: *const Plane,
    present_parameters: *const PresentParameters,
) -> HRESULT {
    let mut timing = if planes != 0 && !parameters.is_null() {
        crate::frame::PresentCall::enter()
    } else {
        None
    };
    let mut resolved = Vec::new();
    let given = if parameters.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(parameters, planes as usize) }
    };
    note_setup(given, unsafe { present_parameters.as_ref() });
    for plane in given {
        // A plane of a color space that is not shown is left out here, once.
        let Some(space) = Space::from_dxgi(plane.color_space) else {
            continue;
        };
        if plane.count > 0 && !plane.resources.is_null() {
            let res = unsafe { *plane.resources };
            if let Some(made) = resource::made(res) {
                let _ = textures::ensure_registered(made.address, &made.desc, textures::Claim { call: "a present", mip: 0 });
                resolved.push(backend::PresentPlane {
                    image: textures::lookup_native(made.address, &made.desc),
                    space,
                    source: unsafe { plane.source.as_ref() }.copied(),
                    placement: unsafe { plane.placement.as_ref() }.copied(),
                });
            }
        }
    }
    crate::frame::scripted_present();
    let title_frame = crate::frame::current();
    pengvin_probe::emit!(Present { id: 0, frame: title_frame, step: pengvin_probe::facts::PresentStep::Asked, at: 0 });
    let token = given.first().map_or(0, |p| p.token);
    if !resolved.is_empty() {
        let q = queue(this);
        let waits = q.drain_waits();
        // Authorised on the title's thread: held here, it runs no frame ahead.
        let plan = crate::pacing::policy().authorize(token);
        enqueue(q, waits, Op::Present(resolved, title_frame, timing.as_mut().and_then(crate::frame::PresentCall::queued).or_else(crate::frame::QueuedPresent::light), token, Some(plan)));
        return S_OK;
    }
    // Nothing made to hand over: its present is done all the same, so that its flip wait ends.
    crate::pacing::policy().present_done(token, false, None);
    if !given.is_empty()
        && let Some(call) = timing.as_mut().and_then(crate::frame::PresentCall::queued)
    {
        if let Some(vk) = backend::get() {
            let _ = vk.present_native(&[], crate::vk::compose::Output::Sdr, title_frame, Some((call, 0)));
        } else {
            drop(call.begin(0));
        }
    }
    S_OK
}

#[repr(C)]
struct PageRange {
    kind: u32,
    start: u32,
    count: u32,
}

#[repr(C)]
struct PageBatch {
    destination: u64,
    count: u32,
    ranges: *const PageRange,
}

extern "win64" fn copy_page_mappings(
    this: This,
    count: u32,
    batches: *const PageBatch,
    pool: u64,
    pool_pages: u32,
    flags: u32,
) -> HRESULT {
    if flags & 2 != 0 {
        static SEEN: Once = Once::new();
        SEEN.call_once(|| tracing::error!(flags, "a page-mapping copy asks for 2 MiB pages: it is applied as 64 KiB pages, 1/32 of each range"));
    }
    let Some(plan) = resource::page_planner() else {
        return E_INVALIDARG;
    };
    if batches.is_null() && count > 0 {
        return E_INVALIDARG;
    }
    let batches = if count > 0 {
        unsafe { std::slice::from_raw_parts(batches, count as usize) }
    } else {
        &[]
    };
    let mut ranges: Vec<(u64, u64, u64)> = Vec::new();
    for b in batches.iter().filter(|b| !b.ranges.is_null()) {
        let mut at = b.destination;
        for r in unsafe { std::slice::from_raw_parts(b.ranges, b.count as usize) } {
            let len = u64::from(r.count) * PAGE;
            let inside = |pages: u32| r.start.checked_add(pages).is_some_and(|e| e <= pool_pages);
            let source = pool.wrapping_add(u64::from(r.start) * PAGE);
            match r.kind {
                0 if inside(r.count) => ranges.push((at, source, len)),
                1 if inside(1) => {
                    ranges.extend((0..u64::from(r.count)).map(|k| (at + k * PAGE, source, PAGE)));
                }
                2 => ranges.push((at, 0, len)),
                _ => {}
            }
            at = at.wrapping_add(len);
        }
    }
    let q = queue(this);
    crate::mapping_record::asked(
        crate::mapping_record::Kind::Copy,
        ranges.iter().map(|&(to, from, len)| crate::mapping_record::Range {
            to,
            len,
            source: if from == 0 { crate::mapping_record::Source::Hidden } else { crate::mapping_record::Source::At(from) },
        }),
    );
    let mappings = move || {
        let apply = plan(&ranges).apply;
        // The card is shown the copy's pages at the next queue point, in the queue's order, and its
        // page notices reach the retiles only then (`textures::hold_notices`, `um::keep_until_shown`).
        // A bind that fails there waits for the next one rather than being dropped, so none is unshown.
        crate::um::defer_in_order(|| {
            let (_, notices) = textures::hold_notices(apply);
            crate::um::keep_until_shown(notices);
        });
        textures::settle_pending();
    };
    let waits = q.drain_waits();
    enqueue(q, waits, Op::Mappings(Box::new(mappings)));
    S_OK
}

extern "win64" fn desc(this: This, out: *mut [u32; 4]) {
    if !out.is_null() {
        unsafe { out.write(queue(this).desc) };
    }
}

extern "win64" fn marker(_: This, _: u32, _: *const std::ffi::c_void, _: u32) {}

extern "win64" fn end_event(_: This) {}

const METHODS: [(usize, *const ()); 15] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()),
    (10, execute as *const ()),
    (11, marker as *const ()),
    (12, marker as *const ()),
    (13, end_event as *const ()),
    (14, signal as *const ()),
    (15, wait as *const ()),
    (16, timestamp_frequency as *const ()),
    (26, desc as *const ()),
    (29, copy_page_mappings as *const ()),
    (30, present as *const ()),
    (32, signal2_x as *const ()),
    (33, execute_x as *const ()),
];

const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

const fn queue_table(newer: bool) -> [*const (); 36] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 36>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    f
}

pub(crate) static FUNCTIONS: Table<36> = Table(queue_table(false));
pub(crate) static NEWER_FUNCTIONS: Table<36> = Table(queue_table(true));

#[cfg(test)]
pub(crate) fn is_newer(this: This) -> bool {
    let vtbl = unsafe { *(this as *const *const *const ()) };
    std::ptr::eq(vtbl, NEWER_FUNCTIONS.0.as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::Cell;

    fn observed_value(sem: VkSemaphore) -> u64 {
        sem
    }

    fn record(order: &mut Order, at: u64, value: u64, wide: bool, sem: u64, point: u64) {
        order.sent_with((sem, point), &[sync::Marked { at, value, wide }], observed_value);
    }

    static RIDER_TABLE: crate::object::Table<3> =
        crate::object::Table([std::ptr::null(), crate::object::add_ref as *const (), crate::object::release as *const ()]);

    fn signal_op(object: &crate::object::Object, value: u64) -> Op {
        let this = std::ptr::from_ref(object);
        Op::Signal { fence: fence::FenceRef::new(this), sem: 9, value }
    }

    #[test]
    fn queued_submissions_flush_again_after_fence_and_memory_waits() {
        let object = crate::object::Object::new(&RIDER_TABLE);
        let wait = FenceWait { fence: fence::FenceRef::new(&raw const object), sem: 3, value: 1 };
        let gate = Gate::new(8, 3, 1, u64::MAX, true).unwrap();
        let queued = [
            Pending::new(vec![wait], None, Op::Present(vec![], 0, None, 0, None)),
            Pending::new(vec![], Some(Hold::Memory(gate)), Op::Execute(vec![1])),
            Pending::new(vec![], None, Op::Present(vec![], 0, None, 0, None)),
        ];
        let mut coverage = crate::vk::arena::FeedState::default();
        coverage.ready(coverage.begin(Some(1)).unwrap(), 3);

        for (mut pending, flush) in queued.into_iter().zip([true, true, false]) {
            pending.given = 2;
            let batch = pending.feed(3);
            assert_eq!(coverage.begin(batch.given).is_some(), flush);
        }
    }

    #[test]
    fn popping_a_wait_without_a_scan_invalidates_the_following_submission() {
        let object = crate::object::Object::new(&RIDER_TABLE);
        for op in [signal_op(&object, 2), Op::Execute(vec![])] {
            let wait = FenceWait { fence: fence::FenceRef::new(&raw const object), sem: 3, value: 1 };
            let mut order = Order::default();
            take_in(&mut order, 1, 0, vec![
                Pending::new(vec![wait], None, op),
                Pending::new(vec![], None, Op::Execute(vec![1])),
            ]);
            let mut coverage = crate::vk::arena::FeedState::default();
            coverage.ready(coverage.begin(None).unwrap(), order.given);
            order.pop(1, || coverage.invalidate()).unwrap();
            let (_, next) = order.pop(1, || coverage.invalidate()).unwrap();
            assert!(coverage.begin(next.given).is_some());
        }
    }

    #[test]
    fn a_signal_rides_only_where_nothing_else_waits_for_the_lists_send() {
        assert!(may_ride(false, false, false));
        assert!(!may_ride(true, false, false), "an A8 copy");
        assert!(!may_ride(false, true, false), "a DMA lane");
        assert!(!may_ride(false, false, true), "a recorded readback");
    }

    #[test]
    fn a_signal_with_nothing_to_wait_for_rides_the_lists_ahead_of_it() {
        let object = crate::object::Object::new(&RIDER_TABLE);
        crate::object::add_ref(&raw const object);
        let line = |ops: Vec<Pending>| Line { lane: 0, ops: VecDeque::from(ops), busy: false, in_flight_given: None };
        let mut order = Order::default();

        order.lines.insert(1, line(vec![Pending::new(Vec::new(), None, signal_op(&object, 5)), Pending::new(Vec::new(), None, Op::Execute(vec![1]))]));
        let rider = order.rider(1).expect("the signal rides");
        assert_eq!((rider.1, rider.2), (9, 5));
        assert_eq!(order.lines[&1].ops.len(), 1);
        assert!(order.rider(1).is_none());
        drop(rider);

        let waits = vec![FenceWait { fence: fence::FenceRef::new(&raw const object), sem: 3, value: 1 }];
        order.lines.insert(2, line(vec![Pending::new(waits, None, signal_op(&object, 6))]));
        assert!(order.rider(2).is_none());
        assert_eq!(order.lines[&2].ops.len(), 1);

        let mut behind = Pending::new(Vec::new(), None, signal_op(&object, 7));
        behind.after = 4;
        order.mappings.unapplied.insert(4);
        order.lines.insert(3, line(vec![behind]));
        assert!(order.rider(3).is_none());
        order.mappings.unapplied.clear();
        assert!(order.rider(3).is_some());

        assert!(order.rider(9).is_none());
        order.lines.clear();
        assert_eq!(crate::object::refs(&raw const object), 1);
    }

    #[test]
    fn completed_marker_keeps_the_gpu_wait() {
        let cell = Cell::new(17_u64);
        let at = cell.as_ptr() as u64;
        let gate = Gate::new(at, 7, 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, true, 21, 21);
        assert_eq!(order.writer_with(&gate, observed_value), Some((21, 21)));

        cell.set(30);
        assert_eq!(order.writer_with(&gate, observed_value), Some((21, 21)));
        cell.set(0);
        assert_eq!(order.writer_with(&gate, observed_value), Some((21, 21)));
    }

    #[test]
    fn a_word_no_marker_writes_has_no_marker_wait() {
        let cell = Cell::new(17_u64);
        let gate = Gate::new(cell.as_ptr() as u64, 3, 17, u64::MAX, true).unwrap();
        assert_eq!(Order::default().writer_with(&gate, observed_value), None);
    }

    #[test]
    fn superseded_marker_is_not_reused() {
        let cell = Cell::new(17_u64);
        let at = cell.as_ptr() as u64;
        let gate = Gate::new(at, 3, 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, true, 21, 21);
        record(&mut order, at, 99, true, 22, 22);
        assert_eq!(order.writer_with(&gate, observed_value), None);
    }

    #[test]
    fn the_newest_mark_of_each_half_decides_and_a_half_with_no_mark_has_no_writer() {
        let cell = Cell::new((41_u64 << 32) | 17);
        let at = cell.as_ptr() as u64;
        let wide = Gate::new(at, 3, cell.get(), u64::MAX, true).unwrap();
        let high = Gate::new(at + 4, 3, 41, u32::MAX.into(), false).unwrap();
        let low = Gate::new(at, 3, 17, u32::MAX.into(), false).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, false, 20, 20);
        assert_eq!(order.writer_with(&wide, observed_value), None, "a narrow mark writes half the word, and the other half is not read");
        assert_eq!(order.writer_with(&low, observed_value), Some((20, 20)));
        record(&mut order, at, cell.get(), true, 21, 21);
        assert_eq!(order.writer_with(&high, observed_value), Some((21, 21)));
        assert_eq!(order.writer_with(&wide, observed_value), Some((21, 21)), "the wide mark is newer than the narrow one for both halves");
        record(&mut order, at + 4, 41, false, 22, 22);
        assert_eq!(order.writer_with(&high, observed_value), Some((22, 22)), "the narrow mark is newest for the high half");
        assert_eq!(order.writer_with(&low, observed_value), Some((21, 21)));
        let both = order.found_writer(&wide, observed_value);
        assert_eq!(both, Some(Writer::Finished(21, 21, Some((22, 22)))), "two marks, one for each half of the word");
        record(&mut order, at + 4, 7, false, 23, 23);
        assert_eq!(order.writer_with(&wide, observed_value), None, "the newest mark for the high half no longer meets");
        assert_eq!(order.writer_with(&high, observed_value), None);
        assert_eq!(order.writer_with(&low, observed_value), Some((21, 21)));
    }

    #[test]
    fn a_wide_mark_below_covers_the_high_half_and_the_newest_of_two_lanes_decides() {
        let at = 0x1000_u64;
        let high = Gate::new(at + 4, 3, 5, u32::MAX.into(), false).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 5 << 32, true, 30, 31);
        assert_eq!(order.writer_with(&high, |_| 100), Some((30, 31)), "a wide mark at A covers A+4");
        record(&mut order, at + 4, 9, false, 40, 41);
        assert_eq!(order.writer_with(&high, |_| 100), None);
        let before = Gate::new(at + 8, 3, 5, u32::MAX.into(), false).unwrap();
        let mut beside = Order::default();
        record(&mut beside, at, 5 << 32, true, 30, 31);
        assert_eq!(beside.writer_with(&before, |_| 100), None, "a wide mark two words away covers nothing");
        let marks_seen = |order: &Order, point| order.marks.values().flatten().any(|m| m.point == point);
        assert!(marks_seen(&order, 31) && marks_seen(&order, 41));
        let (a, b) = (order.marks[&at][0].seq, order.marks[&(at + 4)][0].seq);
        assert!(b > a, "marks are numbered in the order they were sent");
    }

    #[test]
    fn a_wide_gate_met_by_two_narrow_marks_waits_on_both_with_the_pending_one_first() {
        let at = 0x2000_u64;
        let wide = Gate::new(at, 3, (41 << 32) | 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, false, 20, 21);
        record(&mut order, at + 4, 41, false, 30, 31);
        assert_eq!(order.found_writer(&wide, observed_value), Some(Writer::Pending(20, 21, Some((30, 31)))));
        let low_done = |sem| if sem == 20 { 21 } else { 0 };
        assert_eq!(order.found_writer(&wide, low_done), Some(Writer::Pending(30, 31, Some((20, 21)))));
        let points = |w: Writer| [Some(w.point()), w.also()].into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(points(order.found_writer(&wide, low_done).unwrap()), [(30, 31), (20, 21)], "what drain sends the work waiting on");
        let high_done = |sem| if sem == 30 { 31 } else { 0 };
        assert_eq!(order.found_writer(&wide, high_done), Some(Writer::Pending(20, 21, Some((30, 31)))));
        assert_eq!(order.found_writer(&wide, |_| 100), Some(Writer::Finished(20, 21, Some((30, 31)))));
    }

    #[test]
    fn a_finished_wide_mark_keeps_its_high_half_under_a_later_narrow_mark_at_its_address() {
        let at = 0x8000_u64;
        let wide = Gate::new(at, 3, (41 << 32) | 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, (41 << 32) | 5, true, 20, 21);
        order.sent_with((30, 31), &[sync::Marked { at, value: 17, wide: false }], |sem| if sem == 20 { 21 } else { 0 });
        assert_eq!(order.marks[&at].len(), 2, "the wide mark still supplies the high half");
        assert_eq!(
            order.found_writer(&wide, |sem| if sem == 20 { 21 } else { 0 }),
            Some(Writer::Pending(30, 31, Some((20, 21)))),
            "pending on the narrow mark, and the wide mark's point kept"
        );
        assert_eq!(order.found_writer(&wide, |_| 100), Some(Writer::Finished(30, 31, Some((20, 21)))), "the narrow low half first");
        order.sent_with((40, 41), &[sync::Marked { at, value: 9, wide: true }], |_| 100);
        assert!(order.marks[&at].iter().all(|m| m.sem == 40), "only the later wide mark is left");
        let mut narrow = Order::default();
        narrow.sent_with((20, 21), &[sync::Marked { at, value: 1, wide: false }], |_| 100);
        narrow.sent_with((30, 31), &[sync::Marked { at, value: 2, wide: false }], |_| 100);
        assert_eq!(narrow.marks[&at].len(), 1);
    }

    #[test]
    fn two_points_on_one_timeline_semaphore_are_one_wait_on_the_highest() {
        let at = 0x8100_u64;
        let wide = Gate::new(at, 3, (41 << 32) | 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, false, 20, 21);
        record(&mut order, at + 4, 41, false, 20, 25);
        assert_eq!(order.found_writer(&wide, observed_value), Some(Writer::Pending(20, 25, None)));
        assert_eq!(order.found_writer(&wide, |_| 25), Some(Writer::Finished(20, 25, None)));
        assert_eq!(order.writer_with(&wide, observed_value), Some((20, 25)));
        let mut other = Order::default();
        record(&mut other, at, 17, false, 20, 25);
        record(&mut other, at + 4, 41, false, 20, 21);
        assert_eq!(other.found_writer(&wide, observed_value), Some(Writer::Pending(20, 25, None)));
    }

    #[test]
    fn a_wide_mark_and_a_narrow_mark_on_its_high_half_that_are_pending_both_wait() {
        let at = 0x3000_u64;
        let wide = Gate::new(at, 3, (41 << 32) | 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 5 << 32 | 17, true, 20, 21);
        record(&mut order, at + 4, 41, false, 30, 31);
        assert_eq!(order.found_writer(&wide, observed_value), Some(Writer::Pending(20, 21, Some((30, 31)))));
        assert_eq!(order.found_writer(&wide, |sem| if sem == 30 { 31 } else { 0 }), Some(Writer::Pending(20, 21, Some((30, 31)))));
    }

    #[test]
    fn a_newer_mark_that_does_not_meet_hides_an_older_pending_one_that_does() {
        let at = 0x4000_u64;
        let gate = Gate::new(at, 3, 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, true, 20, 21);
        record(&mut order, at, 99, true, 22, 23);
        assert_eq!(order.found_writer(&gate, observed_value), None, "the newest mark decides, the older pending one is not taken");
    }

    #[test]
    fn a_narrow_mark_for_a_wide_gate_is_no_writer() {
        let cell = Cell::new(17_u64);
        let at = cell.as_ptr() as u64;
        let wide = Gate::new(at, 3, 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, false, 20, 21);
        assert!(Mark { value: 17, wide: false, sem: 20, point: 21, seq: 1 }.shows(at, &wide).is_none());
        assert_eq!(order.found_writer(&wide, observed_value), None, "pending: no mark shows the whole word");
        assert_eq!(order.found_writer(&wide, |_| 21), None, "finished: the high half has no mark");
    }

    #[test]
    fn in_flight_submit_holds_later_mapping_barrier_and_same_lane_work() {
        let mut order = Order::default();
        let mut q2_op = Pending::new(Vec::new(), None, Op::Execute(vec![1]));
        q2_op.given = 12;
        order.lines.insert(1, Line { lane: 0, ops: VecDeque::new(), busy: true, in_flight_given: Some(10) });
        order.lines.insert(2, Line { lane: 0, ops: VecDeque::from([q2_op]), busy: false, in_flight_given: None });
        order.lines.insert(3, Line { lane: 1, ops: VecDeque::from([Pending::new(Vec::new(), None, Op::Execute(vec![2]))]), busy: false, in_flight_given: None });
        order.lane_busy[0] = true;

        assert!(order.earlier_in_flight(3, 11));
        assert!(!order.earlier_in_flight(3, 10));
        assert_eq!(order.earlier_unsent(3, 11)[2], 1);

        assert!(matches!(order.holding(&order.lines[&2]), Some(Holds::LINE)));
        assert!(order.holding(&order.lines[&3]).is_none());
    }

    #[test]
    fn a_list_with_a_card_memory_wait_counts_from_before_its_send_until_the_card_reaches_its_point() {
        enum Step {
            /// A send of lists with a card memory wait or not, which gave a point or none, on a
            /// lane whose last point is `last`.
            Send { card_wait: bool, sent: Option<u64>, last: Option<u64> },
            /// The card reached a point.
            Card(u64),
        }
        let sem = 7;
        let reached = |value: u64| move |s: VkSemaphore| if s == sem { value } else { 0 };
        let count: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(0)));
        let running = || count.load(Ordering::SeqCst) != 0;
        let mut order = Order { card_waits_at: CardWaitsAt(count), ..Order::default() };
        let steps = [
            ("lists with no card memory wait sent at 2", Step::Send { card_wait: false, sent: Some(2), last: None }, false),
            ("lists with one sent at 3", Step::Send { card_wait: true, sent: Some(3), last: None }, true),
            ("the card at 2", Step::Card(2), true),
            ("the card at 3", Step::Card(3), false),
            ("their send failed after the lane last sent 5", Step::Send { card_wait: true, sent: None, last: Some(5) }, true),
            ("the card at 5", Step::Card(5), false),
            ("their send failed on a lane that never sent", Step::Send { card_wait: true, sent: None, last: None }, false),
        ];
        for (step, act, after) in steps {
            match act {
                Step::Send { card_wait, sent, last } => {
                    let send = |o| {
                        assert_eq!(running(), card_wait, "{step}: counted while its submission reads `staged`");
                        (o, sent.map(|v| (sem, v)))
                    };
                    send_counted(&mut order, card_wait, send, || last.map(|v| (sem, v)), reached(0));
                }
                Step::Card(value) => _ = order.gpu_waits_running_with(reached(value)),
            }
            assert_eq!(running(), after, "{step}");
        }
    }

    #[test]
    fn a_memory_gate_met_in_memory_with_no_writer_known_stands() {
        let cell = Cell::new(17_u64);
        let gate = Gate::new(cell.as_ptr() as u64, 3, 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        order.lines.insert(
            2,
            Line {
                lane: 1,
                ops: VecDeque::from([Pending::new(Vec::new(), Some(Hold::Memory(gate)), Op::Execute(vec![2]))]),
                busy: false,
                in_flight_given: None,
            },
        );
        assert!(matches!(order.holding(&order.lines[&2]), Some(Holds::MEMORY)));
    }

    #[test]
    fn a_held_gate_names_whether_its_writer_was_sent() {
        let cell = Cell::new(0_u64);
        let at = cell.as_ptr() as u64;
        let gate = Gate::new(at, 3, 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        assert_eq!(order.gate_writer_with(&gate, false, observed_value), GateWriter::None);
        assert_eq!(order.gate_writer_with(&gate, true, observed_value), GateWriter::Unsent, "recorded, not sent");
        record(&mut order, at, 9, true, 20, 21);
        assert_eq!(order.gate_writer_with(&gate, true, observed_value), GateWriter::Sent, "sent, the card not there");
        assert_eq!(order.gate_writer_with(&gate, true, |_| 21), GateWriter::Done, "sent and finished");
        let mut beside = Order::default();
        record(&mut beside, at + 4, 9, false, 20, 21);
        let narrow = Gate::new(at, 3, 17, u32::MAX.into(), false).unwrap();
        assert_eq!(beside.gate_writer_with(&narrow, false, observed_value), GateWriter::None);
        assert_eq!(beside.gate_writer_with(&gate, false, observed_value), GateWriter::Sent, "a wide gate covers it");
    }

    fn memory_line(gate: Gate) -> Order {
        let mut order = Order::default();
        order.lines.insert(
            2,
            Line {
                lane: 1,
                ops: VecDeque::from([Pending::new(Vec::new(), Some(Hold::Memory(gate)), Op::Execute(vec![2]))]),
                busy: false,
                in_flight_given: None,
            },
        );
        order
    }

    #[test]
    fn a_published_word_that_meets_the_gate_lets_the_part_go_as_hooked() {
        let cell = Cell::new(0_u64);
        let at = cell.as_ptr() as u64;
        let gate = Gate::new(at, 7, 1, u64::MAX, true).unwrap();
        let order = memory_line(gate);
        assert!(matches!(order.holding(&order.lines[&2]), Some(Holds::MEMORY)));
        assert!(!published_meets(&gate));
        title_stored(at, 1, true);
        assert!(published_meets(&gate));
        assert!(order.holding(&order.lines[&2]).is_none(), "met at first look, no read of the word: it holds 0");
        assert_eq!(order.gate_writer_with(&gate, false, observed_value), GateWriter::Hooked);
    }

    #[test]
    fn a_published_word_below_the_reference_stands_until_a_later_store() {
        let cell = Cell::new(0_u64);
        let at = cell.as_ptr() as u64;
        let gate = Gate::new(at, 7, 2, u64::MAX, true).unwrap();
        let order = memory_line(gate);
        title_stored(at, 1, true);
        assert!(!published_meets(&gate));
        assert!(matches!(order.holding(&order.lines[&2]), Some(Holds::MEMORY)));
        title_stored(at, 2, false);
        assert!(published_meets(&gate));
        assert!(order.holding(&order.lines[&2]).is_none());
        let high = Gate::new(at + 4, 7, 3, u32::MAX.into(), false).unwrap();
        assert!(!published_meets(&high));
        title_stored(at, 3 << 32 | 2, false);
        assert!(published_meets(&high));
    }

    #[test]
    fn an_out_of_order_store_keeps_the_larger_value_and_an_init_resets_it() {
        let at = 0x7000_0000_u64 + 0x10;
        let gate = |reference| Gate::new(at, 7, reference, u64::MAX, true).unwrap();
        title_stored(at, 6, false);
        title_stored(at, 5, false);
        assert!(published_meets(&gate(6)), "5 after 6 keeps 6");
        assert!(!published_meets(&gate(7)));
        title_stored(at, 1, true);
        assert!(!published_meets(&gate(6)), "a reallocated word starts again at its init value");
        assert!(published_meets(&gate(1)));
    }

    #[test]
    fn the_store_hook_does_not_take_the_order() {
        let _order = order();
        let at = 0x7000_0000_u64 + 0x20;
        let (stored_tx, stored_rx) = std::sync::mpsc::channel();
        let hook = std::thread::spawn(move || {
            title_stored(at, 1, true);
            let _ = stored_tx.send(());
        });
        // It finishes while this thread holds ORDER: a hook that took it would wait here for good.
        stored_rx.recv_timeout(Duration::from_secs(10)).expect("title_stored waited for the order lock");
        hook.join().unwrap();
    }

    #[test]
    fn freed_memory_drops_its_marks_and_published_words_but_not_marks_sent_after() {
        let _purge_guard = PURGE_TEST_LOCK.write().unwrap_or_else(|e| e.into_inner());
        PURGES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        PURGES_ANY.store(false, Ordering::Release);
        let at = 0x6000_u64;
        let gate = Gate::new(at, 3, 17, u64::MAX, true).unwrap();
        let mut order = Order::default();
        record(&mut order, at, 17, true, 20, 20);
        record(&mut order, at + 0x100, 17, true, 21, 21);
        title_stored(at + 8, 3, true);
        assert!(order.found_writer(&gate, observed_value).is_some());
        released_inner(at, 0x40);
        assert!(!published_covers(&Gate::new(at + 8, 3, 1, u64::MAX, true).unwrap()));
        record(&mut order, at + 0x20, 5, true, 22, 22);
        order.purge_freed();
        assert_eq!(order.found_writer(&gate, observed_value), None, "the old mark is gone");
        assert!(order.marks.contains_key(&(at + 0x20)), "sent after the free: kept");
        assert!(order.marks.contains_key(&(at + 0x100)), "outside the range: kept");
        assert!(!order.marks.contains_key(&at));
        assert!(PURGES.lock().unwrap_or_else(|e| e.into_inner()).is_empty());
        assert!(!PURGES_ANY.load(Ordering::Acquire));
    }

    #[test]
    fn a_held_list_with_structure_work_tells_each_kind_of_hold_once() {
        let mut order = Order::default();
        let mut work = Pending::new(Vec::new(), None, Op::Execute(vec![1]));
        work.structures = Some(Holds::default());
        let plain = Pending::new(Vec::new(), None, Op::Execute(vec![2]));
        let line = |op| Line { lane: 0, ops: VecDeque::from([op]), busy: false, in_flight_given: None };
        order.lines.insert(1, line(work));
        order.lines.insert(2, line(plain));
        let told = |order: &Order, key: usize| order.lines[&key].ops.front().and_then(|f| f.structures);
        held(&mut order, 1, Holds::FENCE);
        held(&mut order, 1, Holds::LINE);
        held(&mut order, 1, Holds::FENCE);
        held(&mut order, 1, Holds::COPY);
        assert_eq!(told(&order, 1), Some(Holds::FENCE.with(Holds::LINE).with(Holds::COPY)));
        held(&mut order, 2, Holds::FENCE);
        assert_eq!(told(&order, 2), None, "a list with no structure work is told nothing");
    }

    #[test]
    fn a8_copy_hold_retains_images_without_stalling_queue() {
        use std::sync::atomic::Ordering as AtomicOrdering;
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, AtomicOrdering::SeqCst);
            }
        }
        let src_dropped = Arc::new(AtomicBool::new(false));
        let dst_dropped = Arc::new(AtomicBool::new(false));
        let src_handle = backend::NativeImageHandle {
            image: 1,
            format: crate::vk::ffi::VK_FORMAT_R8_UNORM as u32,
            width: 4,
            height: 2,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            samples: 1,
            dimension: 3,
        };
        let dst_handle = backend::NativeImageHandle {
            image: 2,
            format: crate::vk::ffi::VK_FORMAT_A8_UNORM_KHR as u32,
            ..src_handle
        };
        let sub = backend::VkImageSubresourceLayers {
            aspect_mask: backend::VK_IMAGE_ASPECT_COLOR_BIT,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let region = backend::VkImageCopy {
            src_subresource: sub,
            dst_subresource: sub,
            src_offset: backend::VkOffset3D::default(),
            dst_offset: backend::VkOffset3D::default(),
            extent: backend::VkExtent3D { width: 4, height: 2, depth: 1 },
        };
        let copy = Arc::new(
            list::a8_copy::Copy::for_test(
                Arc::new(DropFlag(Arc::clone(&src_dropped))),
                Arc::new(DropFlag(Arc::clone(&dst_dropped))),
                src_handle,
                dst_handle,
                &[region],
            )
            .expect("valid A8/R8 region"),
        );
        let hold = Hold::A8Copy(Arc::clone(&copy));
        let replay = hold.clone();
        drop(copy);

        let mut order = Order::default();
        order.lines.insert(
            7,
            Line {
                lane: 0,
                ops: VecDeque::from([Pending::new(Vec::new(), Some(hold), Op::Execute(Vec::new()))]),
                busy: false,
                in_flight_given: None,
            },
        );
        assert!(order.holding(&order.lines[&7]).is_none());
        assert!(!src_dropped.load(AtomicOrdering::SeqCst));
        assert!(!dst_dropped.load(AtomicOrdering::SeqCst));

        order.lines.clear();
        assert!(!src_dropped.load(AtomicOrdering::SeqCst));
        assert!(!dst_dropped.load(AtomicOrdering::SeqCst));

        drop(replay);
        assert!(src_dropped.load(AtomicOrdering::SeqCst));
        assert!(dst_dropped.load(AtomicOrdering::SeqCst));
    }

    #[test]
    fn a_present_with_no_plane_made_is_done_at_once_so_that_its_flip_wait_ends() {
        // PresentX times its present for a sampling run while one is on: none starts meanwhile.
        let _sampling = crate::frame::SAMPLE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let policy = crate::pacing::policy();
        let unmade: This = std::ptr::null();
        // (case, the plane's resources)
        let cases = [("its resource not one made", 1), ("no resources", 0)];
        for (n, (case, count)) in (1..).zip(cases) {
            // Timeouts of 0: an origin wait that hands out a token at once, and a flip wait that does not wait.
            let token = policy.origin(0, 0, || u64::MAX - n);
            let plane = Plane {
                token,
                count,
                resources: &unmade,
                source: std::ptr::null(),
                placement: std::ptr::null(),
                color_space: 0,
                scale_filter: 0,
                extended_count: 0,
                extended: std::ptr::null(),
                flags: 0,
            };
            assert_eq!(present(std::ptr::null(), 1, &plane, std::ptr::null()), S_OK, "{case}");
            assert_eq!(policy.flip(token, 0, 0, |_, _| true), S_OK, "{case}: its flip wait ends");
        }
    }
}
