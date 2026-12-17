//! Per-call GPU markers (`dev.marks`): marks title draws, direct and indirect dispatches,
//! rectangular attachment clears, UAV color clears, resolves, memory/image copies and fills in
//! `list.rs`, and internal command-list kernels in `list/commands.rs`. Auxiliary copies and clears
//! in `barriers.rs`, `sync.rs`, `textures.rs`, `readback.rs`, `bindless_split.rs`, `list/a8_copy.rs`,
//! full unpredicated attachment-load clears, and the packed-image copies around `sync_packed4` are
//! unmarked.
//!
//! Each marked call writes its non-zero 32-bit marker tag into shared host-coherent memory at
//! `TOP_OF_PIPE` and again at `ALL_COMMANDS`. A background thread samples the ring every 10 ms
//! and logs the oldest in-flight candidate (by recording id) that stands past the threshold,
//! together with its program ids, active render phase, and (for compute dispatches) the 35
//! compute root push words (32 root words plus the 3 `DISPATCH_THREADS` words).
//!
//! Limits: ring coverage wraps after 65,536 newer calls; overlapping simultaneous or back-to-back
//! replays of a reusable command list share slot ids; serialized replays of previously completed
//! lists are discovered on the 100 ms prefix sweep (so persistent hangs are discovered within
//! 100 ms, while short replays finishing between sweeps may not be sampled); an id recorded
//! but never executed pins the scan cursor until the 65,536-call window passes it; and packed
//! mesh draws sample the active render phase when `flush_mesh_rows` emits the batch, so if a
//! phase ends before the flush the logged label may reflect a later phase or be absent.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use crate::d3d12x::backend::{
    self, VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
    VK_STRUCTURE_TYPE_MEMORY_MARKER_INFO_AMD, VkBackend, VkCommandBuffer, VkDeviceAddressRange,
    VkMemoryMarkerInfo,
};
use crate::vk::context::VkBufferAlloc;

pub(crate) const COMPUTE_ROOT_WORDS: usize = pengvin_shader::spirv::DISPATCH_THREADS as usize + 3;

const SLOTS: usize = 1 << 16;
const WRITE_LOCK_SHARDS: usize = 256;
const NO_PHASE: u32 = u32::MAX;
const COMPUTE_ROOT_ADDR_PAIRS: usize = pengvin_shader::spirv::DISPATCH_THREADS as usize / 2;

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const PREFIX_SWEEP_INTERVAL: Duration = Duration::from_millis(100);
const REPORT_THRESHOLD: Duration = Duration::from_millis(20);
const STILL_INTERVAL: Duration = Duration::from_secs(1);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const MAX_LINES_PER_SEC: u32 = 40;
const JOIN_TIMEOUT: Duration = Duration::from_secs(1);

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Draw = 0,
    Indexed = 1,
    Mesh = 2,
    IndirectDraw = 3,
    Dispatch = 4,
    IndirectDispatch = 5,
    Internal = 6,
}

impl Kind {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Draw,
            1 => Self::Indexed,
            2 => Self::Mesh,
            3 => Self::IndirectDraw,
            4 => Self::Dispatch,
            5 => Self::IndirectDispatch,
            6 => Self::Internal,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::Draw => "draw",
            Self::Indexed => "indexed",
            Self::Mesh => "mesh",
            Self::IndirectDraw => "indirect_draw",
            Self::Dispatch => "dispatch",
            Self::IndirectDispatch => "indirect_dispatch",
            Self::Internal => "internal",
        }
    }
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InternalSite {
    SyncTwin = 1,
    CopyMemory = 2,
    FillMemory = 3,
    UpdateMemory = 4,
    FillCopyMemory = 5,
    CopyMemoryToImage = 6,
    CopyImageToMemory = 7,
    CopyImage = 8,
    ClearAttachments = 9,
    ClearColorImage = 10,
    ResolveImage = 11,
    SyncPacked4 = 12,
    GatherQueries = 13,
    Predicate = 14,
    TabledRecords = 15,
    BatchRecords = 16,
    RecordsHere = 17,
}

impl InternalSite {
    fn from_code(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::SyncTwin,
            2 => Self::CopyMemory,
            3 => Self::FillMemory,
            4 => Self::UpdateMemory,
            5 => Self::FillCopyMemory,
            6 => Self::CopyMemoryToImage,
            7 => Self::CopyImageToMemory,
            8 => Self::CopyImage,
            9 => Self::ClearAttachments,
            10 => Self::ClearColorImage,
            11 => Self::ResolveImage,
            12 => Self::SyncPacked4,
            13 => Self::GatherQueries,
            14 => Self::Predicate,
            15 => Self::TabledRecords,
            16 => Self::BatchRecords,
            17 => Self::RecordsHere,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::SyncTwin => "list::sync_twin",
            Self::CopyMemory => "list::copy_memory",
            Self::FillMemory => "list::fill_memory",
            Self::UpdateMemory => "list::update_memory",
            Self::FillCopyMemory => "list::fill_copy_memory",
            Self::CopyMemoryToImage => "list::copy_memory_to_image",
            Self::CopyImageToMemory => "list::copy_image_to_memory",
            Self::CopyImage => "list::copy_image",
            Self::ClearAttachments => "list::clear_attachments",
            Self::ClearColorImage => "list::clear_color_image",
            Self::ResolveImage => "list::resolve_image",
            Self::SyncPacked4 => "commands::sync_packed4",
            Self::GatherQueries => "commands::gather_queries",
            Self::Predicate => "commands::set_predicate",
            Self::TabledRecords => "commands::run_tabled",
            Self::BatchRecords => "commands::run_each",
            Self::RecordsHere => "commands::run_records_here",
        }
    }
}

/// Maps a positive host call id onto `1..=u32::MAX` so 0 stays reserved for unwritten/cleared markers.
#[inline]
fn marker_tag(id: u64) -> u32 {
    debug_assert!(id >= 1);
    (((id - 1) % u64::from(u32::MAX)) as u32) + 1
}

#[inline]
fn step_tag(tag: u32) -> u32 {
    if tag == u32::MAX { 1 } else { tag + 1 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WrappedSlot {
    oldest: Option<u64>,
    slot: usize,
    tag: u32,
}

struct Call {
    /// Odd/even seqlock counter: odd while a writer updates fields, even when published.
    seq: AtomicU64,
    id: AtomicU64,
    programs: [AtomicU64; 2],
    extra: AtomicU64,
    groups: [AtomicU32; 3],
    phase_id: AtomicU32,
    root_args: [AtomicU32; COMPUTE_ROOT_WORDS],
    kind: AtomicU8,
    has_root_args: AtomicBool,
}

impl Call {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            id: AtomicU64::new(0),
            programs: [AtomicU64::new(0), AtomicU64::new(0)],
            extra: AtomicU64::new(0),
            groups: [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)],
            phase_id: AtomicU32::new(NO_PHASE),
            root_args: std::array::from_fn(|_| AtomicU32::new(0)),
            kind: AtomicU8::new(0),
            has_root_args: AtomicBool::new(false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CallSnapshot {
    id: u64,
    kind: Option<Kind>,
    programs: [u32; 4],
    groups: [u32; 3],
    extra: u64,
    phase_id: Option<u32>,
    root_args: Option<[u32; COMPUTE_ROOT_WORDS]>,
}

impl CallSnapshot {
    fn format_text(&self, phase_name: fn(u32) -> Option<&'static str>) -> String {
        let kind = self.kind.map_or("?", Kind::label);
        let [gx, gy, gz] = self.groups;
        let mut out = format!("id={} kind={kind} groups={gx}x{gy}x{gz}", self.id);
        if self.kind == Some(Kind::Internal) {
            let site =
                InternalSite::from_code(self.programs[0]).map_or("unknown", InternalSite::name);
            let _ = write!(out, " site={site}");
        } else {
            let _ = write!(out, " args_at={:#x} programs=", self.extra);
            let mut first = true;
            for p in self.programs {
                if p != 0 {
                    if !first {
                        out.push('/');
                    }
                    let _ = write!(out, "{p:08x}");
                    first = false;
                }
            }
        }
        match self.phase_id {
            Some(id) => match phase_name(id) {
                Some(name) => {
                    let _ = write!(out, " phase=\"phase {id}: {name}\"");
                }
                None => {
                    let _ = write!(out, " phase=\"phase {id}\"");
                }
            },
            None => out.push_str(" phase=\"none\""),
        }
        if let Some(words) = &self.root_args {
            let mut any_pair = false;
            for pair in 0..COMPUTE_ROOT_ADDR_PAIRS {
                let lo = words[2 * pair];
                let hi = words[2 * pair + 1];
                if hi != 0 && hi < 0x0001_0000 {
                    let addr = u64::from(lo) | (u64::from(hi) << 32);
                    if !any_pair {
                        out.push_str(" addr_pairs=[");
                        any_pair = true;
                    } else {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "w{}..{}={addr:#x}", 2 * pair, 2 * pair + 1);
                }
            }
            if any_pair {
                out.push(']');
            }
            out.push_str(" root_words=[");
            for (i, w) in words.iter().enumerate() {
                if i != 0 {
                    out.push(' ');
                }
                let _ = write!(out, "{w:08x}");
            }
            out.push(']');
        }
        out
    }
}

struct MarkTable {
    calls: Box<[Call]>,
    write_locks: Box<[Mutex<()>]>,
    slots: usize,
    next: AtomicU64,
}

impl MarkTable {
    fn new(slots: usize) -> Self {
        Self::with_start_id(slots, 1)
    }

    fn with_start_id(slots: usize, start_id: u64) -> Self {
        let calls = (0..slots)
            .map(|_| Call::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let shards = slots.clamp(1, WRITE_LOCK_SHARDS);
        let write_locks = (0..shards)
            .map(|_| Mutex::new(()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            calls,
            write_locks,
            slots,
            next: AtomicU64::new(start_id.max(1)),
        }
    }

    fn record(
        &self,
        programs: [u32; 4],
        kind: Kind,
        groups: [u32; 3],
        extra: u64,
        phase_id: Option<u32>,
        root_args: Option<&[u32; COMPUTE_ROOT_WORDS]>,
    ) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = (id as usize) % self.slots;
        let _guard = self.write_locks[slot % self.write_locks.len()]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let call = &self.calls[slot];
        let seq = call.seq.load(Ordering::Relaxed);
        // mark the slot odd before writing fields so concurrent readers reject torn snapshots.
        call.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        call.id.store(id, Ordering::Relaxed);
        call.programs[0].store(
            u64::from(programs[0]) | (u64::from(programs[1]) << 32),
            Ordering::Relaxed,
        );
        call.programs[1].store(
            u64::from(programs[2]) | (u64::from(programs[3]) << 32),
            Ordering::Relaxed,
        );
        call.groups[0].store(groups[0], Ordering::Relaxed);
        call.groups[1].store(groups[1], Ordering::Relaxed);
        call.groups[2].store(groups[2], Ordering::Relaxed);
        call.extra.store(extra, Ordering::Relaxed);
        call.kind.store(kind as u8, Ordering::Relaxed);
        call.phase_id
            .store(phase_id.unwrap_or(NO_PHASE), Ordering::Relaxed);
        if let Some(words) = root_args {
            for (slot, &word) in call.root_args.iter().zip(words.iter()) {
                slot.store(word, Ordering::Relaxed);
            }
            call.has_root_args.store(true, Ordering::Relaxed);
        } else {
            call.has_root_args.store(false, Ordering::Relaxed);
        }
        call.seq.store(seq.wrapping_add(2), Ordering::Release);
        id
    }

    fn snapshot(&self, id: u64) -> Option<CallSnapshot> {
        if id == 0 {
            return None;
        }
        let call = &self.calls[(id as usize) % self.slots];
        let seq1 = call.seq.load(Ordering::Acquire);
        if seq1 & 1 != 0 {
            return None;
        }
        if call.id.load(Ordering::Relaxed) != id {
            return None;
        }
        let a = call.programs[0].load(Ordering::Relaxed);
        let b = call.programs[1].load(Ordering::Relaxed);
        let programs = [a as u32, (a >> 32) as u32, b as u32, (b >> 32) as u32];
        let groups = [
            call.groups[0].load(Ordering::Relaxed),
            call.groups[1].load(Ordering::Relaxed),
            call.groups[2].load(Ordering::Relaxed),
        ];
        let extra = call.extra.load(Ordering::Relaxed);
        let kind = Kind::from_u8(call.kind.load(Ordering::Relaxed));
        let raw_phase_id = call.phase_id.load(Ordering::Relaxed);
        let has_root_args = call.has_root_args.load(Ordering::Relaxed);
        let root_args = has_root_args
            .then(|| std::array::from_fn(|i| call.root_args[i].load(Ordering::Relaxed)));
        fence(Ordering::Acquire);
        if call.seq.load(Ordering::Acquire) != seq1 {
            return None;
        }
        let phase_id = (raw_phase_id != NO_PHASE).then_some(raw_phase_id);
        Some(CallSnapshot {
            id,
            kind,
            programs,
            groups,
            extra,
            phase_id,
            root_args,
        })
    }

    fn describe(&self, id: u64, phase_name: fn(u32) -> Option<&'static str>) -> String {
        match self.snapshot(id) {
            Some(snap) => snap.format_text(phase_name),
            None => format!("id={id} (overwritten)"),
        }
    }

    fn next_id(&self) -> u64 {
        self.next.load(Ordering::Relaxed)
    }

    fn scan_range(&self, next: u64) -> std::ops::Range<u64> {
        next.saturating_sub(self.slots as u64).max(1)..next
    }

    fn wrapped_in_flight(
        &self,
        id: u64,
        slot: usize,
        started: u32,
        read_marker: &impl Fn(usize) -> u32,
    ) -> Option<WrappedSlot> {
        if id <= self.slots as u64 || started == 0 {
            return None;
        }
        if started == marker_tag(id.saturating_add(self.slots as u64)) {
            return None;
        }
        if read_marker(self.slots + slot) == started {
            return None;
        }
        // re-check begin so a concurrent slot reuse landing between the two reads is discarded.
        if read_marker(slot) != started {
            return None;
        }
        let prev = id - self.slots as u64;
        let oldest = (marker_tag(prev) == started).then_some(prev);
        Some(WrappedSlot {
            oldest,
            slot,
            tag: started,
        })
    }

    fn confirm_wrapped_slot(
        &self,
        next: u64,
        pending: WrappedSlot,
        read_marker: &impl Fn(usize) -> u32,
    ) -> bool {
        let range = self.scan_range(next);
        if range.is_empty() {
            return false;
        }
        let offset =
            (pending.slot + self.slots - ((range.start as usize) % self.slots)) % self.slots;
        let id = range.start + offset as u64;
        if id >= range.end {
            return false;
        }
        let started = read_marker(pending.slot);
        self.wrapped_in_flight(id, pending.slot, started, read_marker) == Some(pending)
    }

    fn find_oldest_in_flight(
        &self,
        cursor: &mut u64,
        sweep_prefix: bool,
        check_wrap: bool,
        read_marker: &impl Fn(usize) -> u32,
    ) -> (u64, u64, Option<WrappedSlot>) {
        let next = self.next_id();
        let range = self.scan_range(next);
        let scan_start = range.start;
        let fast_start = (*cursor).max(scan_start).min(next);
        let mut new_cursor = fast_start;
        let mut contiguous_ended = true;
        let mut oldest = 0u64;
        let mut wrapped: Option<WrappedSlot> = None;

        if fast_start < next {
            let mut slot = (fast_start as usize) % self.slots;
            let mut tag = marker_tag(fast_start);
            for id in fast_start..next {
                let started = read_marker(slot);
                if started == tag {
                    if read_marker(self.slots + slot) == tag {
                        if contiguous_ended {
                            new_cursor = id + 1;
                        }
                    } else {
                        contiguous_ended = false;
                        if oldest == 0 {
                            oldest = id;
                            if !check_wrap || scan_start <= 1 || wrapped.is_some() {
                                break;
                            }
                        }
                    }
                } else {
                    contiguous_ended = false;
                    if check_wrap
                        && let Some(prev) = self.wrapped_in_flight(id, slot, started, read_marker)
                    {
                        wrapped =
                            Some(wrapped.map_or(prev, |cur| match (cur.oldest, prev.oldest) {
                                (Some(a), Some(b)) if b < a => prev,
                                (None, Some(_)) => prev,
                                _ => cur,
                            }));
                        if oldest != 0 {
                            break;
                        }
                    }
                }
                slot += 1;
                if slot == self.slots {
                    slot = 0;
                }
                tag = step_tag(tag);
            }
        }

        // periodically sweep already-ended prefix slots (even while the tail is busy) so a
        // serialized replay of an older command list on another queue is caught without paying
        // a full-ring idle scan every poll tick.
        if sweep_prefix && fast_start > scan_start {
            let mut prefix_oldest = 0u64;
            let mut slot = (scan_start as usize) % self.slots;
            let mut tag = marker_tag(scan_start);
            for id in scan_start..fast_start {
                let started = read_marker(slot);
                if started == tag {
                    if prefix_oldest == 0 && read_marker(self.slots + slot) != tag {
                        prefix_oldest = id;
                        new_cursor = id;
                        if !check_wrap || scan_start <= 1 || wrapped.is_some() {
                            break;
                        }
                    }
                } else if check_wrap
                    && let Some(prev) = self.wrapped_in_flight(id, slot, started, read_marker)
                {
                    wrapped = Some(wrapped.map_or(prev, |cur| match (cur.oldest, prev.oldest) {
                        (Some(a), Some(b)) if b < a => prev,
                        (None, Some(_)) => prev,
                        _ => cur,
                    }));
                    if prefix_oldest != 0 {
                        break;
                    }
                }
                slot += 1;
                if slot == self.slots {
                    slot = 0;
                }
                tag = step_tag(tag);
            }
            if prefix_oldest != 0 {
                oldest = prefix_oldest;
            }
        }

        *cursor = new_cursor;
        (next, oldest, wrapped)
    }

    fn count_ring(&self, next: u64, read_marker: &impl Fn(usize) -> u32) -> (u32, u32) {
        let range = self.scan_range(next);
        if range.is_empty() {
            return (0, 0);
        }
        let (mut started, mut ended) = (0u32, 0u32);
        let mut slot = (range.start as usize) % self.slots;
        let mut tag = marker_tag(range.start);
        for _ in range {
            started += u32::from(read_marker(slot) == tag);
            ended += u32::from(read_marker(self.slots + slot) == tag);
            slot += 1;
            if slot == self.slots {
                slot = 0;
            }
            tag = step_tag(tag);
        }
        (started, ended)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Report {
    Heartbeat {
        next: u64,
        started: u32,
        ended: u32,
        window: u32,
    },
    CoverageWrapped {
        oldest: Option<u64>,
        slot: usize,
        tag: u32,
        next: u64,
        slots: usize,
    },
    Stood {
        stood_ms: u128,
        completed: bool,
        snapshot: Option<CallSnapshot>,
        text: String,
    },
    StillStuck {
        stood_secs: u32,
        snapshot: Option<CallSnapshot>,
        text: String,
        next_recorded: Vec<String>,
    },
}

struct DetectorState {
    oldest: u64,
    cursor: u64,
    since: Instant,
    reported_initial: bool,
    told_secs: u32,
    lines_at: Instant,
    lines_count: u32,
    counted_at: Instant,
    prefix_swept_at: Instant,
    wrap_warned: bool,
    pending_wrap: Option<WrappedSlot>,
    threshold: Duration,
    still_interval: Duration,
    heartbeat_interval: Duration,
    prefix_sweep_interval: Duration,
    phase_name: fn(u32) -> Option<&'static str>,
}

impl DetectorState {
    fn new(
        now: Instant,
        threshold: Duration,
        still_interval: Duration,
        heartbeat_interval: Duration,
        phase_name: fn(u32) -> Option<&'static str>,
    ) -> Self {
        Self {
            oldest: 0,
            cursor: 1,
            since: now,
            reported_initial: false,
            told_secs: 0,
            lines_at: now,
            lines_count: 0,
            counted_at: now,
            prefix_swept_at: now,
            wrap_warned: false,
            pending_wrap: None,
            threshold,
            still_interval,
            heartbeat_interval,
            prefix_sweep_interval: PREFIX_SWEEP_INTERVAL,
            phase_name,
        }
    }

    fn emit_stood(
        &mut self,
        table: &MarkTable,
        now: Instant,
        stood: Duration,
        completed: bool,
        on_report: &mut impl FnMut(Report),
    ) {
        if now.saturating_duration_since(self.lines_at) >= Duration::from_secs(1) {
            self.lines_at = now;
            self.lines_count = 0;
        }
        self.lines_count += 1;
        if self.lines_count <= MAX_LINES_PER_SEC {
            let snapshot = table.snapshot(self.oldest);
            let text = snapshot.as_ref().map_or_else(
                || format!("id={} (overwritten)", self.oldest),
                |snap| snap.format_text(self.phase_name),
            );
            on_report(Report::Stood {
                stood_ms: stood.as_millis(),
                completed,
                snapshot,
                text,
            });
        }
    }

    fn poll(
        &mut self,
        table: &MarkTable,
        now: Instant,
        read_marker: &impl Fn(usize) -> u32,
        on_report: &mut impl FnMut(Report),
    ) {
        let sweep_prefix =
            now.saturating_duration_since(self.prefix_swept_at) >= self.prefix_sweep_interval;
        if sweep_prefix {
            self.prefix_swept_at = now;
        }
        let check_wrap = !self.wrap_warned;
        let (next, found, wrapped_in_flight) =
            table.find_oldest_in_flight(&mut self.cursor, sweep_prefix, check_wrap, read_marker);
        if !self.wrap_warned {
            let tracked_wrap =
                if self.oldest != 0 && next.saturating_sub(self.oldest) > table.slots as u64 {
                    Some(WrappedSlot {
                        oldest: Some(self.oldest),
                        slot: (self.oldest as usize) % table.slots,
                        tag: marker_tag(self.oldest),
                    })
                } else {
                    None
                };
            // confirm per-slot wrap observations on two consecutive polls so a single reordered
            // begin-marker sample never latches `wrap_warned` for the rest of the session.
            // recheck any pending slot directly before adopting a different candidate so a
            // transient tail observation cannot starve a persistent prefix wrap.
            let observed_wrap = self
                .pending_wrap
                .filter(|&pending| {
                    wrapped_in_flight == Some(pending)
                        || table.confirm_wrapped_slot(next, pending, read_marker)
                })
                .or(wrapped_in_flight);
            let confirmed_wrap = if let Some(w) = tracked_wrap {
                self.pending_wrap = None;
                Some(w)
            } else if let Some(w) = observed_wrap {
                if self.pending_wrap == Some(w) {
                    self.pending_wrap = None;
                    Some(w)
                } else {
                    self.pending_wrap = Some(w);
                    None
                }
            } else {
                self.pending_wrap = None;
                None
            };
            if let Some(w) = confirmed_wrap {
                self.wrap_warned = true;
                on_report(Report::CoverageWrapped {
                    oldest: w.oldest,
                    slot: w.slot,
                    tag: w.tag,
                    next,
                    slots: table.slots,
                });
            }
        }
        if now.saturating_duration_since(self.counted_at) >= self.heartbeat_interval {
            self.counted_at = now;
            let (started, ended) = table.count_ring(next, read_marker);
            on_report(Report::Heartbeat {
                next,
                started,
                ended,
                window: table.slots as u32,
            });
        }
        if found != self.oldest {
            let stood = now.saturating_duration_since(self.since);
            // only emit a completion report when the previous id actually holds its matching end
            // tag in-window; preemption by an older replay or aging out is not completion.
            let prev_completed =
                self.oldest != 0 && next.saturating_sub(self.oldest) <= table.slots as u64 && {
                    let prev_slot = (self.oldest as usize) % table.slots;
                    let prev_tag = marker_tag(self.oldest);
                    read_marker(prev_slot) == prev_tag
                        && read_marker(table.slots + prev_slot) == prev_tag
                };
            if prev_completed && stood >= self.threshold {
                self.emit_stood(table, now, stood, true, on_report);
            }
            self.oldest = found;
            self.since = now;
            self.reported_initial = false;
            self.told_secs = 0;
        } else if self.oldest != 0 {
            let stood = now.saturating_duration_since(self.since);
            let step_ms = self.still_interval.as_millis().max(1);
            let ticks = (stood.as_millis() / step_ms) as u32;
            if ticks >= 1 && ticks > self.told_secs {
                self.told_secs = ticks;
                self.reported_initial = true;
                let snapshot = table.snapshot(self.oldest);
                let text = snapshot.as_ref().map_or_else(
                    || format!("id={} (overwritten)", self.oldest),
                    |snap| snap.format_text(self.phase_name),
                );
                let next_recorded = (self.oldest.saturating_add(1)
                    ..next.min(self.oldest.saturating_add(4)))
                    .map(|id| table.describe(id, self.phase_name))
                    .collect();
                on_report(Report::StillStuck {
                    stood_secs: stood.as_secs() as u32,
                    snapshot,
                    text,
                    next_recorded,
                });
            } else if !self.reported_initial && stood >= self.threshold {
                self.reported_initial = true;
                self.emit_stood(table, now, stood, false, on_report);
            }
        }
    }
}

fn log_report(report: Report) {
    match report {
        Report::Heartbeat {
            next,
            started,
            ended,
            window,
        } => {
            tracing::info!(
                next,
                started,
                ended,
                window,
                "gpu marks: of the last calls recorded, those the card started and ended"
            );
        }
        Report::CoverageWrapped {
            oldest,
            slot,
            tag,
            next,
            slots,
        } => {
            tracing::warn!(
                ?oldest,
                slot,
                tag,
                next,
                slots,
                "gpu marks: ring wrapped past in-flight call; marker coverage wrapped"
            );
        }
        Report::Stood {
            stood_ms,
            completed,
            text,
            ..
        } => {
            if completed {
                tracing::warn!("gpu marks: oldest call in flight stood {stood_ms} ms: {text}");
            } else {
                tracing::warn!("gpu marks: oldest call in flight standing {stood_ms} ms: {text}");
            }
        }
        Report::StillStuck {
            stood_secs,
            text,
            next_recorded,
            ..
        } => {
            tracing::warn!(
                "gpu marks: oldest call in flight STILL standing {stood_secs} s: {text} ; next recorded: {}",
                next_recorded.join(" | ")
            );
        }
    }
}

struct NotifyOnDrop {
    tx: mpsc::SyncSender<bool>,
    clean: bool,
}

impl NotifyOnDrop {
    fn new(tx: mpsc::SyncSender<bool>) -> Self {
        Self {
            tx,
            clean: false,
        }
    }

    fn mark_clean(&mut self) {
        self.clean = true;
    }
}

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        let _ = self.tx.try_send(self.clean);
    }
}

struct Sampler {
    stop: Option<mpsc::Sender<()>>,
    done: mpsc::Receiver<bool>,
    join_timeout: Duration,
}

impl Sampler {
    fn start(
        poll_interval: Duration,
        tick: impl FnMut() + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::start_with_join_timeout(poll_interval, JOIN_TIMEOUT, tick)
    }

    fn start_with_join_timeout(
        poll_interval: Duration,
        join_timeout: Duration,
        tick: impl FnMut() + Send + 'static,
    ) -> std::io::Result<Self> {
        let (stop_tx, stop_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let _handle = pengvin_linux::thread::spawn(
            pengvin_linux::thread::Class::Background,
            "gpu-marks",
            0,
            move || {
                // declare `notify` before `tick` so `tick` drops before `done_tx` signals exit.
                let mut notify = NotifyOnDrop::new(done_tx);
                let mut tick = tick;
                while stop_rx.recv_timeout(poll_interval) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut tick)).is_err() {
                        tracing::warn!("gpu marks: sampler panicked; stopping");
                        break;
                    }
                }
                notify.mark_clean();
            },
        )?;
        Ok(Self {
            stop: Some(stop_tx),
            done: done_rx,
            join_timeout,
        })
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // wait bounded on `done` without calling unbounded `JoinHandle::join()` so process exit
        // never hangs if thread-registration teardown stalls after the sampler loop finishes.
        if let Err(mpsc::RecvTimeoutError::Timeout) = self.done.recv_timeout(self.join_timeout) {
            tracing::warn!(
                "gpu marks: sampler did not stop within {:?}; detaching on exit",
                self.join_timeout
            );
        }
    }
}

struct Live {
    vk: &'static VkBackend,
    table: Arc<MarkTable>,
    buffer: VkBufferAlloc,
    sampler: pengvin_probe::Mutex<Option<Sampler>>,
}

static LIVE: OnceLock<Option<Live>> = OnceLock::new();

#[inline]
pub(crate) fn enabled() -> bool {
    crate::settings::settings().marks
}

/// Initializes and returns the live shared host-coherent marker ring and sampler thread.
///
/// `VK_AMD_buffer_marker` writes into `HOST_VISIBLE | HOST_COHERENT` memory are polled with
/// atomic loads and without a completion fence specifically because a hung GPU queue never
/// signals one (best-effort hang diagnosis).
#[inline]
fn live() -> Option<&'static Live> {
    if !enabled() {
        return None;
    }
    LIVE.get_or_init(|| {
        let vk = backend::get()?;
        let visible = crate::vk::ffi::VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
            | crate::vk::ffi::VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let cached = visible | crate::vk::ffi::VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
        let bytes = (2 * SLOTS * 4) as u64;
        let alloc = match vk.ctx.create_shared_buffer(
            bytes,
            crate::vk::ffi::VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            cached,
            true,
        ) {
            Ok(alloc) => alloc,
            Err(cached_err) => match vk.ctx.create_shared_buffer(
                bytes,
                crate::vk::ffi::VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                visible,
                true,
            ) {
                Ok(alloc) => {
                    tracing::warn!(
                        %cached_err,
                        "gpu marks: HOST_CACHED unavailable; polling uncached HOST_COHERENT memory"
                    );
                    alloc
                }
                Err(why) => {
                    tracing::error!(%why, "gpu marks: no host buffer, off");
                    return None;
                }
            },
        };
        if alloc.mapped.is_null()
            || alloc.device_address == 0
            || !(alloc.mapped as *const AtomicU32).is_aligned()
        {
            tracing::error!(
                "gpu marks: host buffer has no aligned mapped address or device address, off"
            );
            vk.ctx.destroy_buffer_alloc(alloc);
            return None;
        }
        // SAFETY: `alloc.mapped` points to `bytes` of freshly allocated host-visible memory.
        unsafe { std::ptr::write_bytes(alloc.mapped, 0, bytes as usize) };
        let table = Arc::new(MarkTable::new(SLOTS));
        let ring_addr = alloc.mapped as usize;
        let sampler_table = Arc::clone(&table);
        let mut detector = DetectorState::new(
            Instant::now(),
            REPORT_THRESHOLD,
            STILL_INTERVAL,
            HEARTBEAT_INTERVAL,
            pengvin_loader::render_phases::name,
        );
        let sampler = match Sampler::start(POLL_INTERVAL, move || {
            let ring = ring_addr as *mut u32;
            let read_marker = |slot: usize| -> u32 {
                // SAFETY: `ring` is non-null, `AtomicU32`-aligned, lives in `LIVE` for the
                // process, and `slot < 2 * SLOTS`.
                unsafe { AtomicU32::from_ptr(ring.add(slot)).load(Ordering::Acquire) }
            };
            detector.poll(&sampler_table, Instant::now(), &read_marker, &mut log_report);
        }) {
            Ok(sampler) => sampler,
            Err(why) => {
                tracing::error!(%why, "gpu marks: could not start sampler thread, off");
                vk.ctx.destroy_buffer_alloc(alloc);
                return None;
            }
        };
        tracing::warn!(
            slots = SLOTS,
            "gpu marks: on (dev.marks); marking title draws, direct/indirect dispatches, list copies/fills/clears/resolves, and internal list kernels (auxiliary copies/clears in barriers/sync/textures/readback/bindless_split/a8_copy are unmarked; overlapping reusable-list replays share slot ids, serialized replays are swept every 100 ms so short replays between sweeps may be missed, and an unexecuted id pins the cursor until the ring wraps)"
        );
        Some(Live {
            vk,
            table,
            buffer: alloc,
            sampler: pengvin_probe::Mutex::new(Some(sampler)),
        })
    })
    .as_ref()
}

pub(crate) struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        shutdown();
    }
}

pub(crate) fn start() -> Guard {
    Guard
}

fn shutdown() {
    if let Some(Some(live)) = LIVE.get() {
        let sampler = live
            .sampler
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        drop(sampler);
    }
}

fn begin_marker_writes(slots: usize, id: u64) -> [(usize, u32); 2] {
    let slot = (id as usize) % slots;
    // publish the new `begin` tag before clearing `end` so slot reuse after a ring wrap never
    // exposes `begin == old_tag, end == 0` in command order.
    [(slot, marker_tag(id)), (slots + slot, 0)]
}

fn end_marker_write(slots: usize, id: u64) -> (usize, u32) {
    let slot = (id as usize) % slots;
    (slots + slot, marker_tag(id))
}

pub(crate) fn begin(
    cmd: VkCommandBuffer,
    programs: [u32; 4],
    kind: Kind,
    groups: [u32; 3],
    extra: u64,
    root_args: Option<&[u32; COMPUTE_ROOT_WORDS]>,
) -> u64 {
    let Some(live) = live() else {
        return 0;
    };
    let phase_id = pengvin_loader::render_phases::current();
    let id = live
        .table
        .record(programs, kind, groups, extra, phase_id, root_args);
    // publish `begin = tag` and clear stale `end == tag` from an earlier execution of a replayed
    // command list. both overlapping concurrent executions and back-to-back single-queue replays
    // of a reusable command list can still race the `TOP_OF_PIPE` clear against the prior
    // execution's `ALL_COMMANDS` end write.
    for (slot, marker) in begin_marker_writes(live.table.slots, id) {
        write_raw(
            live.vk,
            cmd,
            &live.buffer,
            slot,
            VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
            marker,
        );
    }
    id
}

#[inline]
pub(crate) fn begin_internal(cmd: VkCommandBuffer, site: InternalSite) -> u64 {
    begin(
        cmd,
        [site as u32, 0, 0, 0],
        Kind::Internal,
        [0, 0, 0],
        0,
        None,
    )
}

#[inline]
pub(crate) fn end(cmd: VkCommandBuffer, id: u64) {
    if id == 0 {
        return;
    }
    if let Some(live) = live() {
        let (slot, marker) = end_marker_write(live.table.slots, id);
        write_raw(
            live.vk,
            cmd,
            &live.buffer,
            slot,
            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
            marker,
        );
    }
}

fn write_raw(
    vk: &VkBackend,
    cmd: VkCommandBuffer,
    ring: &VkBufferAlloc,
    slot: usize,
    stage: u64,
    marker: u32,
) {
    let info = VkMemoryMarkerInfo {
        s_type: VK_STRUCTURE_TYPE_MEMORY_MARKER_INFO_AMD,
        p_next: std::ptr::null(),
        stage,
        dst: VkDeviceAddressRange {
            address: ring.device_address + 4 * slot as u64,
            size: 4,
        },
        flags: 0,
        marker,
    };
    // SAFETY: `cmd` is an open Vulkan command buffer and `ring.device_address` covers `2 * slots` dwords.
    unsafe { (vk.fns.cmd_write_marker)(cmd, &info) };
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;

    fn test_phase_name(id: u32) -> Option<&'static str> {
        const TABLE: &[(u32, &str)] = &[(35, "g-buffer"), (67, "g-buffer, opaque")];
        pengvin_loader::render_phases::lookup(TABLE, id)
    }

    #[test]
    fn stuck_dispatch_reports_program_phase_and_exact_root_words() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let mut root_words = [0u32; COMPUTE_ROOT_WORDS];
        root_words[0] = 0x1234_5600;
        root_words[1] = 0x0000_0007;
        root_words[10] = 0xCAFE_BABE;
        root_words[31] = 0xDEAD_BEEF;
        root_words[32] = 1024;
        root_words[33] = 1;
        root_words[34] = 0x89AB_CDEF;

        let id = {
            let _phase = pengvin_loader::render_phases::Scope::enter(67);
            table.record(
                [0x97EB_2CBB, 0, 0, 0],
                Kind::Dispatch,
                [16, 4, 1],
                0,
                pengvin_loader::render_phases::current(),
                Some(&root_words),
            )
        };
        for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
            markers[slot].store(val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert!(
            reports.is_empty(),
            "first sample only observes start of call"
        );

        detector.poll(
            &table,
            t0 + Duration::from_secs(1),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(reports.len(), 1);
        let Report::StillStuck {
            stood_secs,
            snapshot,
            text,
            ..
        } = &reports[0]
        else {
            panic!("expected StillStuck report, got {:?}", reports[0]);
        };
        assert_eq!(*stood_secs, 1);
        let snap = snapshot.as_ref().expect("call snapshot present");
        assert_eq!(snap.id, id);
        assert_eq!(snap.kind, Some(Kind::Dispatch));
        assert_eq!(snap.programs, [0x97EB_2CBB, 0, 0, 0]);
        assert_eq!(snap.groups, [16, 4, 1]);
        assert_eq!(snap.phase_id, Some(67));
        assert_eq!(snap.root_args, Some(root_words));

        assert!(text.contains("programs=97eb2cbb"), "{text}");
        assert!(
            text.contains("phase=\"phase 67: g-buffer, opaque\""),
            "{text}"
        );
        assert!(text.contains("w0..1=0x712345600"), "{text}");
        assert!(!text.contains("w32..33"), "{text}");
        assert!(text.contains("cafebabe"), "{text}");
        assert!(text.contains("89abcdef"), "{text}");

        let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
        markers[end_slot].store(end_val, Ordering::Release);
        detector.poll(
            &table,
            t0 + Duration::from_millis(1050),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(reports.len(), 2);
        let Report::Stood {
            stood_ms,
            snapshot: stood_snap,
            ..
        } = &reports[1]
        else {
            panic!(
                "expected Stood report when slow call completes, got {:?}",
                reports[1]
            );
        };
        assert_eq!(*stood_ms, 1050);
        assert_eq!(
            stood_snap.as_ref().and_then(|s| s.root_args),
            Some(root_words)
        );
    }

    #[test]
    fn ongoing_stall_reports_at_threshold_then_repeats_on_still_interval() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let id = table.record(
            [0x1234_5678, 0, 0, 0],
            Kind::Dispatch,
            [4, 4, 1],
            0,
            Some(35),
            None,
        );
        for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
            markers[slot].store(val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        detector.poll(
            &table,
            t0 + Duration::from_millis(19),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            reports.is_empty(),
            "must not report below 20 ms: {reports:?}"
        );

        detector.poll(
            &table,
            t0 + Duration::from_millis(20),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(reports.len(), 1);
        assert!(
            matches!(
                &reports[0],
                Report::Stood {
                    stood_ms: 20,
                    completed: false,
                    snapshot: Some(snap),
                    text,
                } if snap.id == id && text.contains("phase=\"phase 35: g-buffer\"")
            ),
            "expected initial 20 ms standing report while still stuck, got {:?}",
            reports[0]
        );

        detector.poll(
            &table,
            t0 + Duration::from_millis(500),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(reports.len(), 1, "must not repeat before still_interval");

        detector.poll(
            &table,
            t0 + Duration::from_secs(1),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(reports.len(), 2);
        assert!(matches!(
            &reports[1],
            Report::StillStuck { stood_secs: 1, .. }
        ));

        detector.poll(
            &table,
            t0 + Duration::from_secs(2),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(reports.len(), 3);
        assert!(matches!(
            &reports[2],
            Report::StillStuck { stood_secs: 2, .. }
        ));
    }

    #[test]
    fn completed_call_is_not_reported_as_stuck() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let id = table.record(
            [0x0D9E_B586, 0, 0, 0],
            Kind::Dispatch,
            [1, 1, 1],
            0,
            None,
            None,
        );
        for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
            markers[slot].store(val, Ordering::Release);
        }
        let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
        markers[end_slot].store(end_val, Ordering::Release);

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        detector.poll(
            &table,
            t0 + Duration::from_secs(5),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            reports.is_empty(),
            "completed call must not be reported: {reports:?}"
        );
    }

    #[test]
    fn seqlock_rejects_in_progress_and_concurrent_rewrites_without_mixed_fields() {
        const TEST_SLOTS: usize = 4;
        let table = Arc::new(MarkTable::new(TEST_SLOTS));

        let id = table.record(
            [1, 2, 3, 4],
            Kind::Dispatch,
            [10, 20, 30],
            0x1000,
            Some(7),
            None,
        );
        assert!(table.snapshot(id).is_some());
        let call = &table.calls[(id as usize) % TEST_SLOTS];
        let prev_seq = call.seq.load(Ordering::Acquire);
        call.seq.store(prev_seq + 1, Ordering::Release);
        assert!(
            table.snapshot(id).is_none(),
            "odd seqlock must reject in-progress rewrite"
        );
        call.seq.store(prev_seq + 2, Ordering::Release);
        assert!(table.snapshot(id).is_some());

        let table = Arc::new(MarkTable::new(TEST_SLOTS));
        let stop = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(4));
        let writes = Arc::new(AtomicU64::new(0));
        let mut writers = Vec::new();
        for _ in 0..3 {
            let t = Arc::clone(&table);
            let s = Arc::clone(&stop);
            let b = Arc::clone(&start);
            let w = Arc::clone(&writes);
            writers.push(std::thread::spawn(move || {
                b.wait();
                while !s.load(Ordering::Relaxed) {
                    let tag = (t.next_id() as u32).wrapping_add(1);
                    let mut root = [0u32; COMPUTE_ROOT_WORDS];
                    root[0] = tag;
                    root[COMPUTE_ROOT_WORDS - 1] = !tag;
                    let _ = t.record(
                        [tag, tag.wrapping_mul(3), 0, 0],
                        Kind::Dispatch,
                        [tag, 1, 1],
                        u64::from(tag) << 8,
                        Some(tag % 100),
                        Some(&root),
                    );
                    w.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }

        start.wait();
        let mut verified = 0usize;
        let mut iters = 0usize;
        while iters < 20_000 || (verified == 0 && iters < 200_000) {
            iters += 1;
            let next = table.next_id();
            let lo = next.saturating_sub(TEST_SLOTS as u64).max(1);
            for candidate in lo..next {
                if let Some(snap) = table.snapshot(candidate) {
                    let tag = snap.programs[0];
                    assert_eq!(snap.programs[1], tag.wrapping_mul(3));
                    assert_eq!(snap.groups[0], tag);
                    assert_eq!(snap.extra, u64::from(tag) << 8);
                    assert_eq!(snap.phase_id, Some(tag % 100));
                    let root = snap.root_args.expect("root args present");
                    assert_eq!(root[0], tag);
                    assert_eq!(root[COMPUTE_ROOT_WORDS - 1], !tag);
                    verified += 1;
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        for w in writers {
            w.join().expect("writer exits");
        }
        assert!(
            writes.load(Ordering::Acquire) > TEST_SLOTS as u64,
            "writers must wrap around the ring"
        );
        assert!(
            verified > 0,
            "concurrent reader must verify at least one live snapshot"
        );
    }

    #[test]
    fn coverage_wrapped_boundary_warns_only_after_slot_overwrite() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let hung_id = table.record(
            [0xAAAA_0001, 0, 0, 0],
            Kind::Dispatch,
            [1, 1, 1],
            0,
            None,
            None,
        );
        assert_eq!(hung_id, 1);
        for (slot, val) in begin_marker_writes(TEST_SLOTS, hung_id) {
            markers[slot].store(val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut tracked = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut fresh = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        tracked.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert_eq!(tracked.oldest, hung_id);

        for _ in 0..(TEST_SLOTS - 1) {
            table.record([0xBBBB_0002, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        }
        assert_eq!(table.next_id(), (TEST_SLOTS + 1) as u64);
        assert_eq!(table.snapshot(hung_id).map(|s| s.id), Some(hung_id));

        tracked.poll(
            &table,
            t0 + Duration::from_millis(5),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            !reports
                .iter()
                .any(|r| matches!(r, Report::CoverageWrapped { .. })),
            "must not warn at next == slots + 1 before slot 1 is overwritten: {reports:?}"
        );

        table.record([0xCCCC_0003, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        assert_eq!(table.next_id(), (TEST_SLOTS + 2) as u64);

        reports.clear();
        tracked.poll(
            &table,
            t0 + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(
            reports
                .iter()
                .filter(|r| matches!(
                    r,
                    Report::CoverageWrapped { oldest, slot, tag, next, slots }
                        if *oldest == Some(hung_id)
                            && *slot == (hung_id as usize) % TEST_SLOTS
                            && *tag == marker_tag(hung_id)
                            && *next == (TEST_SLOTS + 2) as u64
                            && *slots == TEST_SLOTS
                ))
                .count(),
            1,
            "tracked detector must warn at next == slots + 2: {reports:?}"
        );

        let mut fresh_reports = Vec::new();
        fresh.poll(
            &table,
            t0 + Duration::from_millis(10),
            &read_marker,
            &mut |r| fresh_reports.push(r),
        );
        assert!(
            fresh_reports.is_empty(),
            "per-slot wrap must wait for a confirming second poll: {fresh_reports:?}"
        );
        fresh.poll(
            &table,
            t0 + Duration::from_millis(20),
            &read_marker,
            &mut |r| fresh_reports.push(r),
        );
        assert_eq!(
            fresh_reports
                .iter()
                .filter(|r| matches!(
                    r,
                    Report::CoverageWrapped { oldest, slot, tag, next, slots }
                        if *oldest == Some(hung_id)
                            && *slot == (hung_id as usize) % TEST_SLOTS
                            && *tag == marker_tag(hung_id)
                            && *next == (TEST_SLOTS + 2) as u64
                            && *slots == TEST_SLOTS
                ))
                .count(),
            1,
            "fresh detector must confirm overwritten in-flight slot on second poll: {fresh_reports:?}"
        );
    }

    #[test]
    fn mid_begin_transient_does_not_latch_false_coverage_wrapped() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let writes = begin_marker_writes(TEST_SLOTS, 1);
        assert_eq!(writes[0].0, 1, "begin must be written before end clear");
        assert_eq!(writes[1], (TEST_SLOTS + 1, 0));

        for id in 1..=(TEST_SLOTS as u64) {
            let recorded = table.record([id as u32, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
            assert_eq!(recorded, id);
            for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
                markers[slot].store(val, Ordering::Release);
            }
            let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
            markers[end_slot].store(end_val, Ordering::Release);
        }

        let reused_id = table.record([0xABCD, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        assert_eq!(reused_id, (TEST_SLOTS + 1) as u64);

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        // simulate a single-poll reordered visibility where end[1] == 0 before begin[1] updates.
        markers[TEST_SLOTS + 1].store(0, Ordering::Release);
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert!(
            !reports
                .iter()
                .any(|r| matches!(r, Report::CoverageWrapped { .. })),
            "single-poll transient must not emit CoverageWrapped: {reports:?}"
        );
        assert!(!detector.wrap_warned);

        markers[1].store(marker_tag(reused_id), Ordering::Release);
        detector.poll(
            &table,
            t0 + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            !reports
                .iter()
                .any(|r| matches!(r, Report::CoverageWrapped { .. })),
            "resolved transient must not emit CoverageWrapped: {reports:?}"
        );
        assert!(!detector.wrap_warned);

        use std::sync::atomic::AtomicUsize;
        let begin_reads = AtomicUsize::new(0);
        let racing_read = |slot: usize| -> u32 {
            if slot == 1 {
                if begin_reads.fetch_add(1, Ordering::Relaxed) == 0 {
                    marker_tag(1)
                } else {
                    marker_tag(reused_id)
                }
            } else {
                0
            }
        };
        assert_eq!(
            table.wrapped_in_flight(reused_id, 1, racing_read(1), &racing_read),
            None,
            "begin re-read must discard a slot whose begin tag updated mid-sample"
        );
    }

    #[test]
    fn prefix_sweep_confirms_expired_replay_wrap_on_next_tick() {
        const TEST_SLOTS: usize = 4;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        for id in 1..=5u64 {
            assert_eq!(
                table.record([id as u32, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None),
                id
            );
            for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
                markers[slot].store(val, Ordering::Release);
            }
            let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
            markers[end_slot].store(end_val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert_eq!(detector.cursor, 6);

        for (slot, val) in begin_marker_writes(TEST_SLOTS, 1) {
            markers[slot].store(val, Ordering::Release);
        }

        detector.poll(&table, t0 + PREFIX_SWEEP_INTERVAL, &read_marker, &mut |r| {
            reports.push(r)
        });
        assert!(
            reports.is_empty(),
            "first sweep should only stage pending_wrap: {reports:?}"
        );

        detector.poll(
            &table,
            t0 + PREFIX_SWEEP_INTERVAL + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(
            reports
                .iter()
                .filter(|r| matches!(
                    r,
                    Report::CoverageWrapped {
                        oldest: Some(1),
                        slot: 1,
                        ..
                    }
                ))
                .count(),
            1,
            "next non-sweep tick must confirm prefix-staged wrap: {reports:?}"
        );
    }

    #[test]
    fn competing_transient_tail_wrap_does_not_starve_pending_prefix_wrap() {
        const TEST_SLOTS: usize = 4;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        for id in 1..=5u64 {
            assert_eq!(
                table.record([id as u32, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None),
                id
            );
            for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
                markers[slot].store(val, Ordering::Release);
            }
            let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
            markers[end_slot].store(end_val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert_eq!(detector.cursor, 6);

        // record id 6 so slot 2 sits in the fast tail, while expired id 1 stays active in prefix slot 1.
        assert_eq!(
            table.record([6, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None),
            6
        );
        for (slot, val) in begin_marker_writes(TEST_SLOTS, 1) {
            markers[slot].store(val, Ordering::Release);
        }

        detector.poll(&table, t0 + PREFIX_SWEEP_INTERVAL, &read_marker, &mut |r| {
            reports.push(r)
        });
        assert!(reports.is_empty());

        // a transient expired replay appears in tail slot 2 on the confirmation tick.
        for (slot, val) in begin_marker_writes(TEST_SLOTS, 2) {
            markers[slot].store(val, Ordering::Release);
        }
        detector.poll(
            &table,
            t0 + PREFIX_SWEEP_INTERVAL + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(
            reports
                .iter()
                .filter(|r| matches!(
                    r,
                    Report::CoverageWrapped {
                        oldest: Some(1),
                        slot: 1,
                        ..
                    }
                ))
                .count(),
            1,
            "pending prefix wrap must still confirm even when a competing tail candidate appears: {reports:?}"
        );
    }

    #[test]
    fn stall_between_threshold_and_still_interval_reports_final_duration() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let id = table.record(
            [0x7777, 0, 0, 0],
            Kind::Dispatch,
            [2, 2, 1],
            0,
            Some(35),
            None,
        );
        for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
            markers[slot].store(val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        detector.poll(
            &table,
            t0 + Duration::from_millis(20),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(reports.len(), 1);
        assert!(matches!(
            reports[0],
            Report::Stood {
                stood_ms: 20,
                completed: false,
                ..
            }
        ));

        let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
        markers[end_slot].store(end_val, Ordering::Release);
        detector.poll(
            &table,
            t0 + Duration::from_millis(250),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(
            reports.len(),
            2,
            "completion must preserve final duration: {reports:?}"
        );
        assert!(matches!(
            reports[1],
            Report::Stood {
                stood_ms: 250,
                completed: true,
                ..
            }
        ));
    }

    #[test]
    fn full_ring_scan_and_one_shot_coverage_wrap_warning() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let hung_id = table.record(
            [0xAAAA_0001, 0, 0, 0],
            Kind::Dispatch,
            [1, 1, 1],
            0,
            None,
            None,
        );
        assert_eq!(hung_id, 1);
        for (slot, val) in begin_marker_writes(TEST_SLOTS, hung_id) {
            markers[slot].store(val, Ordering::Release);
        }

        for _ in 0..50 {
            table.record([0xBBBB_0002, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        detector.poll(
            &table,
            t0 + Duration::from_secs(1),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            reports.iter().any(|r| matches!(
                r,
                Report::StillStuck {
                    snapshot: Some(snap),
                    ..
                } if snap.id == hung_id
            )),
            "full-ring scan must still find hung call at slot 1: {reports:?}"
        );
        assert!(
            !reports
                .iter()
                .any(|r| matches!(r, Report::CoverageWrapped { .. })),
            "must not warn before ring wraps: {reports:?}"
        );

        for _ in 0..20 {
            table.record([0xCCCC_0003, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        }
        reports.clear();
        detector.poll(
            &table,
            t0 + Duration::from_secs(2),
            &read_marker,
            &mut |r| reports.push(r),
        );
        let wrap_count = reports
            .iter()
            .filter(
                |r| matches!(r, Report::CoverageWrapped { oldest, .. } if *oldest == Some(hung_id)),
            )
            .count();
        assert_eq!(
            wrap_count, 1,
            "expected one-shot CoverageWrapped warning: {reports:?}"
        );

        reports.clear();
        detector.poll(
            &table,
            t0 + Duration::from_secs(3),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            !reports
                .iter()
                .any(|r| matches!(r, Report::CoverageWrapped { .. })),
            "CoverageWrapped warning must be one-shot: {reports:?}"
        );
    }

    #[test]
    fn steady_state_cursor_avoids_full_ring_rescan() {
        use std::sync::atomic::AtomicUsize;

        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let reads = AtomicUsize::new(0);
        let read_marker = |slot: usize| {
            reads.fetch_add(1, Ordering::Relaxed);
            markers[slot].load(Ordering::Acquire)
        };

        for id in 1..=100u64 {
            let recorded = table.record([id as u32, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
            assert_eq!(recorded, id);
            if id <= 95 {
                for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
                    markers[slot].store(val, Ordering::Release);
                }
                let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
                markers[end_slot].store(end_val, Ordering::Release);
            } else if id == 96 {
                for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
                    markers[slot].store(val, Ordering::Release);
                }
            }
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert_eq!(detector.oldest, 96);
        assert_eq!(detector.cursor, 96);

        reads.store(0, Ordering::Relaxed);
        detector.poll(
            &table,
            t0 + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        let tail_reads = reads.load(Ordering::Relaxed);
        assert!(
            tail_reads <= 12,
            "steady-state poll with cursor at 96 must scan only tail 96..=100, did {tail_reads} reads"
        );

        detector.wrap_warned = true;
        reads.store(0, Ordering::Relaxed);
        detector.poll(
            &table,
            t0 + Duration::from_millis(20),
            &read_marker,
            &mut |r| reports.push(r),
        );
        let post_wrap_reads = reads.load(Ordering::Relaxed);
        assert_eq!(
            post_wrap_reads, 2,
            "when wrap_warned is already set, poll must break immediately on oldest (2 reads), did {post_wrap_reads}"
        );
    }

    #[test]
    fn idle_ring_skips_full_rescan_between_prefix_sweeps() {
        use std::sync::atomic::AtomicUsize;

        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let reads = AtomicUsize::new(0);
        let read_marker = |slot: usize| {
            reads.fetch_add(1, Ordering::Relaxed);
            markers[slot].load(Ordering::Acquire)
        };

        for id in 1..=100u64 {
            let recorded = table.record([id as u32, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
            assert_eq!(recorded, id);
            for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
                markers[slot].store(val, Ordering::Release);
            }
            let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
            markers[end_slot].store(end_val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert_eq!(detector.oldest, 0);
        assert_eq!(detector.cursor, 101);

        reads.store(0, Ordering::Relaxed);
        detector.poll(
            &table,
            t0 + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(
            reads.load(Ordering::Relaxed),
            0,
            "idle poll between prefix sweeps must not rescan the completed ring"
        );

        reads.store(0, Ordering::Relaxed);
        detector.poll(&table, t0 + PREFIX_SWEEP_INTERVAL, &read_marker, &mut |r| {
            reports.push(r)
        });
        assert!(
            reads.load(Ordering::Relaxed) >= TEST_SLOTS,
            "scheduled prefix sweep must inspect completed prefix"
        );

        reads.store(0, Ordering::Relaxed);
        detector.poll(
            &table,
            t0 + PREFIX_SWEEP_INTERVAL + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert_eq!(
            reads.load(Ordering::Relaxed),
            0,
            "idle poll after prefix sweep must return to zero reads"
        );
    }

    #[test]
    fn prefix_sweep_catches_serialized_replay_while_newer_call_is_in_flight() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let replay_id = table.record([0x1001, 0, 0, 0], Kind::Dispatch, [4, 1, 1], 0, None, None);
        for (slot, val) in begin_marker_writes(TEST_SLOTS, replay_id) {
            markers[slot].store(val, Ordering::Release);
        }
        let (end_slot, end_val) = end_marker_write(TEST_SLOTS, replay_id);
        markers[end_slot].store(end_val, Ordering::Release);

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert_eq!(detector.cursor, 2);

        let newer_id = table.record([0x2002, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        for (slot, val) in begin_marker_writes(TEST_SLOTS, newer_id) {
            markers[slot].store(val, Ordering::Release);
        }

        detector.poll(
            &table,
            t0 + Duration::from_millis(10),
            &read_marker,
            &mut |r| reports.push(r),
        );
        detector.poll(
            &table,
            t0 + Duration::from_millis(35),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            reports.iter().any(|r| matches!(
                r,
                Report::Stood {
                    completed: false,
                    snapshot: Some(snap),
                    ..
                } if snap.id == newer_id
            )),
            "newer call must emit standing report before replay preemption: {reports:?}"
        );

        for (slot, val) in begin_marker_writes(TEST_SLOTS, replay_id) {
            markers[slot].store(val, Ordering::Release);
        }

        reports.clear();
        detector.poll(&table, t0 + PREFIX_SWEEP_INTERVAL, &read_marker, &mut |r| {
            reports.push(r)
        });
        assert_eq!(
            detector.oldest, replay_id,
            "prefix sweep must report older stalled replay even while newer call is in flight"
        );
        assert_eq!(detector.cursor, replay_id);
        assert!(
            !reports.iter().any(|r| matches!(
                r,
                Report::Stood {
                    completed: true,
                    ..
                }
            )),
            "preempting a still-running call must not emit a completed report: {reports:?}"
        );

        detector.poll(
            &table,
            t0 + PREFIX_SWEEP_INTERVAL + Duration::from_millis(25),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            reports.iter().any(|r| matches!(
                r,
                Report::Stood {
                    completed: false,
                    snapshot: Some(snap),
                    ..
                } if snap.id == replay_id
            )),
            "stalled replay must remain tracked across subsequent ticks: {reports:?}"
        );
    }

    #[test]
    fn u32_id_rollover_tracks_in_flight_calls_and_wrap_across_boundary() {
        const TEST_SLOTS: usize = 64;
        let start_id = u64::from(u32::MAX) - 1;
        let table = MarkTable::with_start_id(TEST_SLOTS, start_id);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let id_before = table.record([1, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        let id_max = table.record([2, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        let id_rollover = table.record(
            [0xFEED_FACE, 0, 0, 0],
            Kind::Dispatch,
            [8, 2, 1],
            0,
            Some(67),
            None,
        );
        assert_eq!(id_before, u64::from(u32::MAX) - 1);
        assert_eq!(id_max, u64::from(u32::MAX));
        assert_eq!(id_rollover, u64::from(u32::MAX) + 1);
        assert_ne!(marker_tag(id_rollover), 0);

        for completed in [id_before, id_max] {
            for (slot, val) in begin_marker_writes(TEST_SLOTS, completed) {
                markers[slot].store(val, Ordering::Release);
            }
            let (end_slot, end_val) = end_marker_write(TEST_SLOTS, completed);
            markers[end_slot].store(end_val, Ordering::Release);
        }
        for (slot, val) in begin_marker_writes(TEST_SLOTS, id_rollover) {
            markers[slot].store(val, Ordering::Release);
        }

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        detector.poll(
            &table,
            t0 + Duration::from_millis(25),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            reports.iter().any(|r| matches!(
                r,
                Report::Stood {
                    snapshot: Some(snap),
                    ..
                } if snap.id == id_rollover && snap.programs[0] == 0xFEED_FACE
            )),
            "must track in-flight call across u32 rollover: {reports:?}"
        );

        for _ in 0..TEST_SLOTS {
            table.record([3, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        }
        let mut fresh = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut wrap_reports = Vec::new();
        fresh.poll(
            &table,
            t0 + Duration::from_millis(35),
            &read_marker,
            &mut |r| wrap_reports.push(r),
        );
        fresh.poll(
            &table,
            t0 + Duration::from_millis(45),
            &read_marker,
            &mut |r| wrap_reports.push(r),
        );
        assert!(
            wrap_reports.iter().any(|r| matches!(
                r,
                Report::CoverageWrapped { oldest, .. } if *oldest == Some(id_rollover)
            )),
            "must detect coverage wrap across u32 rollover: {wrap_reports:?}"
        );

        for _ in 0..TEST_SLOTS {
            table.record([4, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None, None);
        }
        let mut two_lap = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut two_lap_reports = Vec::new();
        two_lap.poll(
            &table,
            t0 + Duration::from_millis(55),
            &read_marker,
            &mut |r| two_lap_reports.push(r),
        );
        two_lap.poll(
            &table,
            t0 + Duration::from_millis(65),
            &read_marker,
            &mut |r| two_lap_reports.push(r),
        );
        assert!(
            two_lap_reports.iter().any(|r| matches!(
                r,
                Report::CoverageWrapped { oldest: None, slot, tag, .. }
                    if *slot == (id_rollover as usize) % TEST_SLOTS
                        && *tag == marker_tag(id_rollover)
            )),
            "multi-lap expired tag must report oldest=None with raw slot/tag rather than a fabricated host id: {two_lap_reports:?}"
        );
    }

    #[test]
    fn replay_clears_stale_end_marker_to_catch_stalled_second_run() {
        const TEST_SLOTS: usize = 64;
        let table = MarkTable::new(TEST_SLOTS);
        let markers: Vec<AtomicU32> = (0..2 * TEST_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let read_marker = |slot: usize| markers[slot].load(Ordering::Acquire);

        let id = table.record(
            [0x1122_3344, 0, 0, 0],
            Kind::Dispatch,
            [8, 1, 1],
            0,
            None,
            None,
        );

        for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
            markers[slot].store(val, Ordering::Release);
        }
        let (end_slot, end_val) = end_marker_write(TEST_SLOTS, id);
        markers[end_slot].store(end_val, Ordering::Release);

        let t0 = Instant::now();
        let mut detector = DetectorState::new(
            t0,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(60),
            test_phase_name,
        );
        let mut reports = Vec::new();
        detector.poll(&table, t0, &read_marker, &mut |r| reports.push(r));
        assert!(reports.is_empty());

        for (slot, val) in begin_marker_writes(TEST_SLOTS, id) {
            markers[slot].store(val, Ordering::Release);
        }
        assert_eq!(
            markers[end_slot].load(Ordering::Acquire),
            0,
            "begin must clear stale end marker to 0"
        );

        detector.poll(&table, t0 + PREFIX_SWEEP_INTERVAL, &read_marker, &mut |r| {
            reports.push(r)
        });
        detector.poll(
            &table,
            t0 + PREFIX_SWEEP_INTERVAL + Duration::from_secs(1),
            &read_marker,
            &mut |r| reports.push(r),
        );
        assert!(
            reports.iter().any(|r| matches!(
                r,
                Report::StillStuck {
                    snapshot: Some(snap),
                    ..
                } if snap.id == id
            )),
            "stalled replay must be reported as StillStuck: {reports:?}"
        );
    }

    #[test]
    fn sampler_drop_stops_and_exits_promptly_without_hanging() {
        let (ticked_tx, ticked_rx) = mpsc::sync_channel(1);
        let exited = Arc::new(AtomicBool::new(false));
        struct MarkExit(Arc<AtomicBool>);
        impl Drop for MarkExit {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let marker = MarkExit(Arc::clone(&exited));
        let sampler = Sampler::start(Duration::from_millis(1), move || {
            let _keep = &marker;
            let _ = ticked_tx.try_send(());
        })
        .expect("sampler starts");

        ticked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("sampler ran at least one tick");
        let before_drop = Instant::now();
        drop(sampler);
        assert!(
            exited.load(Ordering::Acquire),
            "sampler loop must observe stop and exit before Drop returns"
        );
        assert!(
            before_drop.elapsed() < Duration::from_secs(2),
            "Drop must not hang"
        );
    }

    #[test]
    fn sampler_drop_returns_promptly_when_tick_blocks_past_join_timeout() {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let (exited_tx, exited_rx) = mpsc::sync_channel(1);
        let timeout = Duration::from_millis(50);

        let sampler =
            Sampler::start_with_join_timeout(Duration::from_millis(1), timeout, move || {
                let _ = entered_tx.try_send(());
                let _ = release_rx.recv();
                let _ = exited_tx.try_send(());
            })
            .expect("sampler starts");

        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocked tick entered");
        let (dropped_tx, dropped_rx) = mpsc::sync_channel(1);
        let dropper = std::thread::spawn(move || {
            let before_drop = Instant::now();
            drop(sampler);
            let _ = dropped_tx.send(before_drop.elapsed());
        });

        let drop_result = dropped_rx.recv_timeout(Duration::from_millis(500));
        release_tx.send(()).expect("release blocked tick");
        let _ = dropper.join();
        exited_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocked worker cleaned up after release");

        let elapsed = drop_result.expect("Drop must return promptly after bounded join timeout");
        assert!(
            elapsed >= Duration::from_millis(35) && elapsed < Duration::from_millis(500),
            "Drop must return promptly after bounded join timeout, took {elapsed:?}"
        );
    }

    #[test]
    fn sampler_catches_panic_once_and_stops_cleanly() {
        let calls = Arc::new(AtomicU32::new(0));
        let calls_in = Arc::clone(&calls);
        let sampler = Sampler::start(Duration::from_millis(1), move || {
            calls_in.fetch_add(1, Ordering::Relaxed);
            panic!("simulated sampler panic");
        })
        .expect("sampler starts");

        let clean = sampler
            .done
            .recv_timeout(Duration::from_secs(2))
            .expect("sampler must exit after first caught panic");
        assert!(
            clean,
            "sampler must catch the panic and exit cleanly rather than unwinding the worker"
        );
        drop(sampler);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn marks_disabled_by_default_and_noops_without_vulkan() {
        assert!(!crate::settings::Settings::for_tools().marks);
        assert!(!enabled());
        assert_eq!(begin(0, [1, 0, 0, 0], Kind::Draw, [3, 1, 0], 0, None), 0);
        assert_eq!(begin_internal(0, InternalSite::CopyMemory), 0);
        end(0, 0);
        assert!(
            LIVE.get().is_none(),
            "disabled marks must not initialize LIVE"
        );
    }
}
