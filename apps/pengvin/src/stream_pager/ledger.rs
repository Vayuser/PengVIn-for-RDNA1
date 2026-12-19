//! The NV05 pager's placed chunks while they live, for their copies in card memory
//! ([`super::vram`]) and whether those stay the title's bytes (`dev.pager_drift`). Nothing here
//! runs while the pager keeps placed chunks in RAM (one shared window).
//!
//! Every direct call of the title's place function (`pengvin_game::hooks::PlaceCount`, and NV05's
//! own rewritten one) tells the placed resource's map and its caller, whose family says what its
//! physical chunks are ([`PlaceFamily`]). Each physical chunk is then a record here until a
//! release names it (a resource map's, a tiny chunk's, a range's), or until a hand-out covers it
//! again (a release we were not told: `unretired`).
//!
//! - Card memory: each physical chunk of every family but `host_only` is copied from window A into
//!   the card memory under its window-B address when final: at placement, and for `map_data` and
//!   `post_fixup` at their fix-up site's call on the placing thread (or the thread's next
//!   placement, when the site was not reached). Writes the title makes after that reach the card
//!   through [`super::vram::written`]. A `host_only` chunk (texture dictionary; ray-tracing
//!   structures) is never copied: the card reads its window-B address from the title's RAM, so
//!   the blocks it touches are given their RAM back at placement ([`placed`] returns them).
//! - Drift (`dev.pager_drift = "all"`): each chunk's bytes are hashed by 4 KiB block when final and
//!   again when released (`hash_drift`: what the title changed in between), and its card copy is
//!   compared with window A at release (`vram_drift`: what the card did not see). Dev only: blake3
//!   of every placed byte twice, and reads of write-combined memory. `"map_data"`
//!   compares only `map_data` chunks' card copies, and hashes nothing.
//! - Unplaced chunks: each physical chunk handed out into a block in card memory is followed from
//!   its hand-out to its first placement ([`Ledger::unplaced_after`]). One no placement names
//!   holds card memory nothing ever copies the title's bytes into, which the card reads at
//!   window B (an external allocation's, which its store never places). A write the title makes
//!   into one is counted too ([`Ledger::unplaced_in`]): the card will never see those bytes.

use crate::settings::PagerDrift as Drift;
use pengvin_game::hooks::{PLACE_FAMILIES, PlaceFamily, StreamedChunks};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What the launch asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Switches {
    /// Placed chunks in card memory.
    pub vram: bool,
    pub drift: Drift,
}

/// Whether chunks are hashed for the title's own changes (`hash_drift`).
fn hashes(drift: Drift) -> bool {
    drift == Drift::All
}

/// Whether a released chunk of `family` has its card copy compared with window A.
fn compares(drift: Drift, family: PlaceFamily) -> bool {
    match drift {
        Drift::Off => false,
        Drift::All => true,
        Drift::MapData => family == PlaceFamily::MapData,
    }
}

static SWITCHES: OnceLock<Switches> = OnceLock::new();

pub(crate) fn set_switches(s: Switches) {
    let _ = SWITCHES.set(s);
}

pub(super) fn switches() -> Switches {
    SWITCHES.get().copied().unwrap_or_default()
}

/// Whether placed chunks are kept in card memory (and so recorded here).
pub(crate) fn on() -> bool {
    switches().vram
}

pub(super) const FAMILIES: usize = PLACE_FAMILIES.len();

pub(super) fn index(f: PlaceFamily) -> usize {
    PLACE_FAMILIES.iter().position(|&g| g == f).unwrap()
}

/// The callers of the place function: the place-count table's, NV05's last.
pub(crate) const CALLERS: usize = 31;
pub(crate) const NV05_CALLER: usize = 30;
static CALLER_FAMILIES: OnceLock<[PlaceFamily; CALLERS]> = OnceLock::new();

pub(crate) fn set_callers(families: [PlaceFamily; CALLERS]) {
    let _ = CALLER_FAMILIES.set(families);
}

fn family_of(caller: usize) -> PlaceFamily {
    CALLER_FAMILIES.get().map_or(PlaceFamily::Other, |t| t[caller])
}

/// Hash grain.
pub(super) const BLOCK: usize = 4096;

/// The pager's windows: A, the title's CPU view, and B's base, the card's view of the same bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Windows {
    pub a: Range<usize>,
    pub b: usize,
}

impl Windows {
    /// The window-B address of window-A address `a`.
    pub(super) fn b_of(&self, a: usize) -> usize {
        a - self.a.start + self.b
    }

    /// Whether `[at, at + len)` overlaps window A.
    pub(super) fn overlaps_a(&self, at: usize, len: usize) -> bool {
        at < self.a.end && at.saturating_add(len) > self.a.start
    }

    /// Whether `[at, at + len)` overlaps window B.
    pub(super) fn overlaps_b(&self, at: usize, len: usize) -> bool {
        at < self.b + self.a.len() && at.saturating_add(len) > self.b
    }
}

/// What the pager's windows are, once NV05 has them.
struct Context {
    streamed: &'static StreamedChunks,
    windows: Windows,
}

static CONTEXT: OnceLock<Context> = OnceLock::new();

pub(crate) fn set_context(streamed: &'static StreamedChunks, a: Range<usize>, b: usize) {
    let _ = CONTEXT.set(Context { streamed, windows: Windows { a, b } });
}

/// The windows, once NV05 has published them.
pub(super) fn windows() -> Option<&'static Windows> {
    CONTEXT.get().map(|c| &c.windows)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub len: usize,
    pub family: PlaceFamily,
    /// blake3 of each 4 KiB block, the first 8 bytes, when final (empty while held or without
    /// the drift check).
    hashes: Vec<u64>,
    /// Card memory holds a copy of the title's bytes, kept current by the writes told.
    pub copied: bool,
}

impl Record {
    fn new(len: usize, family: PlaceFamily) -> Self {
        Record { len, family, hashes: Vec::new(), copied: false }
    }
}

/// Counts since the start, for the `stats: pager_vram` line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub hash_compared: [u64; FAMILIES],
    pub hash_drift_chunks: [u64; FAMILIES],
    pub hash_drift_bytes: [u64; FAMILIES],
    pub vram_compared: [u64; FAMILIES],
    pub vram_drift_chunks: [u64; FAMILIES],
    pub vram_drift_bytes: [u64; FAMILIES],
    /// Chunks of `vram_drift_chunks` that had writes staged and not sent at their release.
    pub vram_drift_pending: u64,
    /// Card copies made at placement, at a fix-up site's call, at the next placement on the
    /// thread (its fix-up site was not reached), and their bytes.
    pub vram_copies: [u64; 3],
    pub vram_copy_bytes: u64,
    /// Chunks with bytes in no block of card memory, and those bytes (each is an error: the card
    /// reads RAM there, or a part of the chunk in card memory and a part in RAM).
    pub vram_outside: u64,
    pub vram_outside_bytes: u64,
    /// Records a hand-out covered again with no release told, and of them those with a card copy.
    pub unretired: u64,
    pub stale_vram: u64,
    /// Maps whose physical chunks could not be read (outside window A).
    pub maps_unread: u64,
    /// The most bytes ever held at once by chunks in card memory left unplaced past
    /// [`UNPLACED_AGE`] ([`Ledger::unplaced_after`]).
    pub unplaced_peak_bytes: u64,
}

/// How long a physical chunk in card memory may wait for its placement before it counts as never
/// placed: a streamed resource is read and placed within it (its read is one request).
pub(super) const UNPLACED_AGE: Duration = Duration::from_secs(2);

/// A physical chunk handed out into a block in card memory that no placement has named yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unplaced {
    len: usize,
    since: Instant,
}

/// The starts of the entries of `map` (each `len` long) that overlap `range`.
fn overlapping<V>(map: &BTreeMap<usize, V>, len: impl Fn(&V) -> usize, range: Range<usize>) -> Vec<usize> {
    map.range(..range.end)
        .rev()
        .take_while(|&(&at, v)| at + len(v) > range.start || at >= range.start)
        .filter(|&(&at, v)| at + len(v) > range.start)
        .map(|(&at, _)| at)
        .collect()
}

#[derive(Default)]
pub(super) struct Ledger {
    records: BTreeMap<usize, Record>,
    /// Physical chunks in card memory not placed yet, by start.
    unplaced: BTreeMap<usize, Unplaced>,
    pub tally: Tally,
}

impl Ledger {
    /// The records whose chunks overlap `range`, taken out, and the chunks there waiting for their
    /// placement forgotten (placed, released, or handed out again).
    fn take_overlapping(&mut self, range: Range<usize>) -> Vec<(usize, Record)> {
        for at in overlapping(&self.unplaced, |u| u.len, range.clone()) {
            self.unplaced.remove(&at);
        }
        let starts = overlapping(&self.records, |r| r.len, range);
        starts.into_iter().map(|at| (at, self.records.remove(&at).unwrap())).collect()
    }

    /// The owner handed out the physical chunk `[at, at + len)` into a block in card memory, at
    /// `now`: followed until a placement, a release or another hand-out names it.
    pub(super) fn handed_out_to_card(&mut self, at: usize, len: usize, now: Instant) {
        if len != 0 {
            self.unplaced.insert(at, Unplaced { len, since: now });
        }
    }

    /// The chunks in card memory handed out more than [`UNPLACED_AGE`] before `now` and still not
    /// placed, and their bytes; the peak of those bytes is kept in the tally.
    pub(super) fn unplaced_after(&mut self, now: Instant) -> (u64, u64) {
        let (mut chunks, mut bytes) = (0, 0);
        for u in self.unplaced.values().filter(|u| now.saturating_duration_since(u.since) > UNPLACED_AGE) {
            chunks += 1;
            bytes += u.len as u64;
        }
        self.tally.unplaced_peak_bytes = self.tally.unplaced_peak_bytes.max(bytes);
        (chunks, bytes)
    }

    /// The bytes of `range` that chunks in card memory with no placement yet hold.
    pub(super) fn unplaced_in(&self, range: Range<usize>) -> u64 {
        overlapping(&self.unplaced, |u| u.len, range.clone())
            .into_iter()
            .map(|at| {
                let end = at + self.unplaced[&at].len;
                (end.min(range.end) - at.max(range.start)) as u64
            })
            .sum()
    }

    fn stale(&mut self, stale: &[(usize, Record)]) {
        self.tally.unretired += stale.len() as u64;
        self.tally.stale_vram += stale.iter().filter(|(_, r)| r.copied).count() as u64;
    }

    /// A chunk placed: anything it covers was never released to us.
    fn insert(&mut self, at: usize, record: Record) -> Vec<(usize, Record)> {
        let stale = self.take_overlapping(at..at + record.len);
        self.stale(&stale);
        self.records.insert(at, record);
        stale
    }

    /// A hand-out of `range`: records it covers were released by a way not told.
    fn handed_out(&mut self, range: Range<usize>) -> Vec<(usize, Record)> {
        let stale = self.take_overlapping(range);
        self.stale(&stale);
        stale
    }

    fn hash_drift(&mut self, family: PlaceFamily, changed: u64) {
        let f = index(family);
        self.tally.hash_compared[f] += 1;
        if changed != 0 {
            self.tally.hash_drift_chunks[f] += 1;
            self.tally.hash_drift_bytes[f] += changed;
        }
    }

    pub(super) fn vram_drift(&mut self, family: PlaceFamily, changed: u64, pending: bool) {
        let f = index(family);
        self.tally.vram_compared[f] += 1;
        if changed != 0 {
            self.tally.vram_drift_chunks[f] += 1;
            self.tally.vram_drift_bytes[f] += changed;
            self.tally.vram_drift_pending += u64::from(pending);
        }
    }

    /// The live record at `at` of `len` bytes, if it is still that one.
    pub(super) fn record_mut(&mut self, at: usize, len: usize) -> Option<&mut Record> {
        self.records.get_mut(&at).filter(|r| r.len == len)
    }

    /// The parts of `range` that live chunks with a card copy of the title's bytes hold.
    pub(super) fn copied_parts(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let mut parts: Vec<Range<usize>> = overlapping(&self.records, |r| r.len, range.clone())
            .into_iter()
            .filter_map(|at| {
                let r = &self.records[&at];
                r.copied.then(|| at.max(range.start)..(at + r.len).min(range.end))
            })
            .collect();
        parts.reverse();
        parts
    }
}

static LEDGER: Mutex<Option<Ledger>> = Mutex::new(None);

pub(super) fn ledger<T>(f: impl FnOnce(&mut Ledger) -> T) -> T {
    let mut l = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    f(l.get_or_insert_with(Ledger::default))
}

fn hash(block: &[u8]) -> u64 {
    u64::from_le_bytes(blake3::hash(block).as_bytes()[..8].try_into().unwrap())
}

fn block_hashes(bytes: &[u8]) -> Vec<u64> {
    bytes.chunks(BLOCK).map(hash).collect()
}

/// Bytes of the 4 KiB blocks of `bytes` whose hash is not in `before`.
fn changed_bytes(before: &[u64], bytes: &[u8]) -> u64 {
    bytes
        .chunks(BLOCK)
        .zip(before)
        .filter(|(b, h)| hash(b) != **h)
        .map(|(b, _)| b.len() as u64)
        .sum()
}

/// # Safety
/// `[at, at + len)` is a live chunk of the pager's window A (backed, readable).
unsafe fn chunk<'a>(at: usize, len: usize) -> &'a [u8] {
    // SAFETY: the caller's.
    unsafe { std::slice::from_raw_parts(at as *const u8, len) }
}

thread_local! {
    /// Chunks placed by this thread that are final only at their store's fix-up site.
    static HELD: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

/// The physical chunks of a placed map, `None` when unreadable.
///
/// # Safety
/// `map` is the title's live resource map.
unsafe fn read_map(map: *const u8) -> Option<Vec<Range<usize>>> {
    let c = CONTEXT.get()?;
    if map.is_null() {
        return None;
    }
    // SAFETY: the caller's: the header, then the chunks it counts.
    let head = unsafe { std::slice::from_raw_parts(map, 2) };
    let len = super::map_len(head)?;
    // SAFETY: as above.
    let bytes = unsafe { std::slice::from_raw_parts(map, len) };
    Some(c.streamed.placement_ranges(bytes, c.windows.a.clone())?.into_vec())
}

/// Records taken out unseen: their staged writes are dropped.
fn forget(stale: Vec<(usize, Record)>) {
    for (at, r) in stale {
        if r.copied {
            super::vram::released(at, r.len);
        }
    }
}

/// The record at `at` (of `family`) is final: hashed for the drift check. Whether it gets a card
/// copy.
///
/// # Safety
/// `[at, at + len)` is readable when `s.drift` hashes.
unsafe fn finalize(l: &mut Ledger, at: usize, len: usize, family: PlaceFamily, s: Switches) -> bool {
    if hashes(s.drift) {
        // SAFETY: the caller's.
        let hashes = block_hashes(unsafe { chunk(at, len) });
        if let Some(r) = l.record_mut(at, len) {
            r.hashes = hashes;
        }
    }
    s.vram && family != PlaceFamily::HostOnly
}

/// The `held` chunks are final: each still live is made final; those that get a card copy.
///
/// # Safety
/// Each live record of `held` is a readable chunk.
unsafe fn flush_held(l: &mut Ledger, held: Vec<(usize, usize)>, s: Switches) -> Vec<(usize, usize)> {
    held.into_iter()
        .filter(|&(at, len)| {
            l.record_mut(at, len).map(|r| r.family).is_some_and(|family| {
                // SAFETY: the record is live, so is its chunk (the caller's).
                unsafe { finalize(l, at, len, family, s) }
            })
        })
        .collect()
}

/// This thread's held chunks are final (site 1, its fix-up; 2, a later placement).
fn flush_held_here(site: usize) {
    let held = HELD.with_borrow_mut(std::mem::take);
    let s = switches();
    // SAFETY: the records are the pager's live chunks in window A.
    for (at, len) in ledger(|l| unsafe { flush_held(l, held, s) }) {
        super::vram::place(at, len, site);
    }
}

/// The title placed the resource of `map`; `caller` indexes the caller table. Returns the placed
/// ranges of `host_only` chunks, whose blocks must show the title's RAM at window B (no card copy).
///
/// # Safety
/// `map` is the title's live resource map, its chunks placed.
pub(crate) unsafe fn placed(map: *const u8, caller: usize) -> Vec<(usize, usize)> {
    let s = switches();
    if !s.vram {
        return Vec::new();
    }
    if HELD.with_borrow(|h| !h.is_empty()) {
        flush_held_here(2);
    }
    let family = family_of(caller);
    // SAFETY: the caller's.
    let Some(ranges) = (unsafe { read_map(map) }) else {
        ledger(|l| l.tally.maps_unread += 1);
        return Vec::new();
    };
    let held = matches!(family, PlaceFamily::MapData | PlaceFamily::PostFixup);
    let mut host_only = Vec::new();
    for range in ranges {
        let (at, len) = (range.start, range.len());
        let (stale, copy) = ledger(|l| {
            let stale = l.insert(at, Record::new(len, family));
            // SAFETY: the chunk just placed, live in window A.
            (stale, !held && unsafe { finalize(l, at, len, family, s) })
        });
        forget(stale);
        if held {
            HELD.with_borrow_mut(|h| h.push((at, len)));
        } else if copy {
            super::vram::place(at, len, 0);
        } else if family == PlaceFamily::HostOnly {
            host_only.push((at, len));
        }
    }
    host_only
}

/// A fix-up site's call was reached on this thread.
pub(crate) fn fixed_up() {
    if on() && HELD.with_borrow(|h| !h.is_empty()) {
        flush_held_here(1);
    }
}

/// The title gives `[at, at + len)` back (a chunk, a part of one, a range): the records it
/// overlaps are compared and their card copies' staged writes dropped. Before the owner takes
/// the bytes back.
pub(crate) fn releasing(at: usize, len: usize) {
    let s = switches();
    if !s.vram || at == 0 {
        return;
    }
    for (start, r) in ledger(|l| l.take_overlapping(at..at.saturating_add(len.max(1)))) {
        if !r.hashes.is_empty() {
            // SAFETY: still the title's until the owner takes it back after this.
            let changed = changed_bytes(&r.hashes, unsafe { chunk(start, r.len) });
            ledger(|l| l.hash_drift(r.family, changed));
        }
        if r.copied {
            let pending = super::vram::released(start, r.len);
            if compares(s.drift, r.family) {
                super::vram::compare(start, r.len, r.family, pending);
            }
        }
    }
}

/// The owner handed `[at, at + len)` out: records there were released unseen. `in_card`: a
/// physical chunk in a block in card memory, followed until its placement.
pub(crate) fn handed_out(at: usize, len: usize, in_card: bool) {
    if on() && at != 0 {
        let now = Instant::now();
        forget(ledger(|l| {
            let stale = l.handed_out(at..at.saturating_add(len.max(1)));
            if in_card {
                l.handed_out_to_card(at, len, now);
            }
            stale
        }));
    }
}

/// The chunks of a resource map, `(window-A address, size)`, for [`handed_out`] and
/// [`releasing`].
pub(crate) fn map_chunks(map: &[u8]) -> Vec<(usize, usize)> {
    super::map_chunks(map)
        .into_iter()
        .flatten()
        .map(|(at, size)| (at, size as usize))
        .collect()
}

/// `v` by family: `name:value,...`.
pub(super) fn by_family(v: &[u64; FAMILIES], f: impl Fn(u64) -> u64) -> String {
    PLACE_FAMILIES
        .iter()
        .zip(v)
        .map(|(fam, &n)| format!("{}:{}", fam.name(), f(n)))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
impl Ledger {
    /// A live placed chunk at `at`, with a card copy of its bytes or not (held for its fix-up).
    pub(super) fn placed(&mut self, at: usize, len: usize, copied: bool) {
        self.insert(at, Record { copied, ..Record::new(len, PlaceFamily::MapData) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(len: usize, family: PlaceFamily) -> Record {
        Record::new(len, family)
    }

    #[test]
    fn a_release_takes_every_record_it_overlaps_and_no_other() {
        let mut l = Ledger::default();
        for at in [0x1000, 0x2000, 0x3000, 0x5000] {
            l.insert(at, record(0x1000, PlaceFamily::Other));
        }
        let gone: Vec<usize> = l.take_overlapping(0x1800..0x3800).into_iter().map(|(a, _)| a).collect();
        assert_eq!(gone, [0x3000, 0x2000, 0x1000]);
        assert_eq!(l.records.keys().copied().collect::<Vec<_>>(), [0x5000]);
        assert!(l.take_overlapping(0x4000..0x5000).is_empty(), "the end is not in the range");
    }

    #[test]
    fn a_placement_or_hand_out_over_a_live_record_counts_it_unretired() {
        let mut l = Ledger::default();
        l.insert(0x1000, Record { copied: true, ..record(0x1000, PlaceFamily::Commit) });
        let stale = l.insert(0x1800, record(0x1000, PlaceFamily::Other));
        assert_eq!(stale.len(), 1);
        assert_eq!((l.tally.unretired, l.tally.stale_vram), (1, 1));
        let stale = l.handed_out(0x2000..0x3000);
        assert_eq!(stale.len(), 1);
        assert_eq!((l.tally.unretired, l.tally.stale_vram), (2, 1));
        assert!(l.records.is_empty());
    }

    #[test]
    fn a_physical_chunk_in_card_memory_counts_as_unplaced_past_its_age_until_a_placement_or_release() {
        let t0 = Instant::now();
        let late = t0 + UNPLACED_AGE + Duration::from_millis(1);
        let mut l = Ledger::default();
        // Handed out and never placed (an external allocation's chunk).
        l.handed_out(0x1000..0x2000);
        l.handed_out_to_card(0x1000, 0x1000, t0);
        // Handed out, then placed.
        l.handed_out(0x3000..0x4000);
        l.handed_out_to_card(0x3000, 0x1000, t0);
        l.insert(0x3000, record(0x1000, PlaceFamily::Commit));
        // Handed out, then released unplaced.
        l.handed_out(0x5000..0x7000);
        l.handed_out_to_card(0x5000, 0x2000, t0);
        assert!(l.take_overlapping(0x5000..0x7000).is_empty(), "no record to take");
        // Handed out just now: its placement may still come.
        l.handed_out_to_card(0x8000, 0x1000, late);
        assert_eq!(l.unplaced_after(t0 + UNPLACED_AGE), (0, 0), "none past its age yet");
        assert_eq!(l.unplaced_after(late), (1, 0x1000), "only the chunk never placed");
        // Its range handed out again (released by a way not told): no longer the same chunk.
        l.handed_out(0x1000..0x2000);
        assert_eq!(l.unplaced_after(late), (0, 0));
        assert_eq!(l.tally.unplaced_peak_bytes, 0x1000, "the peak stays");
    }

    #[test]
    fn a_title_write_reaches_only_the_live_chunks_with_a_card_copy_of_its_bytes() {
        let mut l = Ledger::default();
        l.insert(0x1_0000, Record { copied: true, ..record(0x1_0000, PlaceFamily::MapData) });
        l.insert(0x2_0000, record(0x1_0000, PlaceFamily::HostOnly));
        l.insert(0x3_0000, record(0x1_0000, PlaceFamily::MapData));
        l.insert(0x4_0000, Record { copied: true, ..record(0x1_0000, PlaceFamily::Commit) });
        // Across all four and past the end: the copied chunks' parts, in order.
        assert_eq!(l.copied_parts(0x1_8000..0x6_0000), [0x1_8000..0x2_0000, 0x4_0000..0x5_0000]);
        assert_eq!(l.copied_parts(0x1_0100..0x1_0108), vec![0x1_0100..0x1_0108]);
        assert!(l.copied_parts(0x2_0000..0x4_0000).is_empty(), "host_only and one held for its fix-up");
        assert!(l.copied_parts(0x5_0000..0x6_0000).is_empty());
    }

    #[test]
    fn hash_drift_counts_the_4k_blocks_changed_since_the_hash() {
        let mut bytes = vec![7u8; 3 * BLOCK + 100];
        let before = block_hashes(&bytes);
        assert_eq!(before.len(), 4);
        assert_eq!(changed_bytes(&before, &bytes), 0);
        bytes[BLOCK + 1] = 0;
        bytes[3 * BLOCK + 99] = 0;
        assert_eq!(changed_bytes(&before, &bytes), BLOCK as u64 + 100);
        let mut l = Ledger::default();
        l.hash_drift(PlaceFamily::Commit, 0);
        l.hash_drift(PlaceFamily::Commit, 4096);
        let c = index(PlaceFamily::Commit);
        assert_eq!((l.tally.hash_compared[c], l.tally.hash_drift_chunks[c], l.tally.hash_drift_bytes[c]), (2, 1, 4096));
        l.vram_drift(PlaceFamily::MapData, 8192, true);
        l.vram_drift(PlaceFamily::MapData, 0, true);
        let m = index(PlaceFamily::MapData);
        assert_eq!((l.tally.vram_compared[m], l.tally.vram_drift_chunks[m], l.tally.vram_drift_bytes[m]), (2, 1, 8192));
        assert_eq!(l.tally.vram_drift_pending, 1, "only a chunk that drifted");
    }

    #[test]
    fn held_map_data_is_made_final_at_its_fix_up_and_a_released_one_is_skipped() {
        let s = Switches { vram: true, drift: Drift::All };
        let bytes = vec![5u8; 3 * BLOCK];
        let gone = vec![6u8; BLOCK];
        let (at, at_gone) = (bytes.as_ptr() as usize, gone.as_ptr() as usize);
        let mut l = Ledger::default();
        l.insert(at, record(bytes.len(), PlaceFamily::MapData));
        l.insert(at_gone, record(gone.len(), PlaceFamily::PostFixup));
        // One is released before its fix-up: it is not touched after.
        assert_eq!(l.take_overlapping(at_gone..at_gone + 1).len(), 1);
        let held = vec![(at, bytes.len()), (at_gone, gone.len())];
        // SAFETY: both chunks are the vectors above.
        let copies = unsafe { flush_held(&mut l, held, s) };
        assert_eq!(copies, [(at, bytes.len())], "only the live one gets its card copy");
        let r = l.records.remove(&at).unwrap();
        assert_eq!(r.hashes, block_hashes(&bytes), "hashed when final");
        assert!(!l.records.contains_key(&at_gone));
    }

    #[test]
    fn every_family_but_host_only_gets_a_card_copy_when_final_and_only_full_drift_hashes() {
        let bytes = vec![9u8; BLOCK];
        let at = bytes.as_ptr() as usize;
        let cases = [
            ("card memory off", Switches { vram: false, drift: Drift::Off }, false),
            ("card memory", Switches { vram: true, drift: Drift::Off }, false),
            ("map_data drift", Switches { vram: true, drift: Drift::MapData }, false),
            ("full drift", Switches { vram: true, drift: Drift::All }, true),
        ];
        for (name, s, hashed) in cases {
            for family in PLACE_FAMILIES {
                let mut l = Ledger::default();
                l.insert(at, record(bytes.len(), family));
                // SAFETY: the chunk is `bytes`.
                let copy = unsafe { finalize(&mut l, at, bytes.len(), family, s) };
                assert_eq!(copy, s.vram && family != PlaceFamily::HostOnly, "{name}: {family:?}");
                assert_eq!(!l.records[&at].hashes.is_empty(), hashed, "{name}: {family:?} hashed");
            }
        }
    }

    #[test]
    fn map_data_drift_compares_only_map_data_and_full_drift_every_family() {
        for family in PLACE_FAMILIES {
            assert!(!compares(Drift::Off, family), "{family:?}");
            assert!(compares(Drift::All, family), "{family:?}");
            assert_eq!(compares(Drift::MapData, family), family == PlaceFamily::MapData, "{family:?}");
        }
    }
}
