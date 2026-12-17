//! Lock order: handle shard -> kept; handle shard -> ops; buffer shard -> graves; shelf unrun is a leaf. What is let go under a handle shard or kept lock is dropped after it.
//! The uploads, card copies and exchanges are one queue in queued order ([`Streamed::take`]): a change's uploads precede its completion, which follows the previous change's.
//!
//! Adapted from Vesuvite's `larp-gpu` `mips.rs` and `mips/` at `21bddfb`
//! (GPL-3.0-or-later; see `THIRD-PARTY.md`).

mod buffers;
pub mod handles;
pub mod kept;
pub mod spare;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::Arc;
use pengvin_probe::{Mutex, MutexGuard};

pub use buffers::{Destination, Hold};

use buffers::{Buffer, Lookup, Memory, Shelf, Whole};
use handles::{HANDLE, Slots, is_handle};
use kept::{Content, Name, Room, Store};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Whole,
    InPlace,
    Loaded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnshownWhy {
    NoChange,
    NoTexture,
    Lost,
    NotIssued,
    NotLanded,
    Detiled,
    Landed,
}

impl UnshownWhy {
    pub const ALL: [UnshownWhy; 7] = [
        UnshownWhy::NoChange,
        UnshownWhy::NoTexture,
        UnshownWhy::Lost,
        UnshownWhy::NotIssued,
        UnshownWhy::NotLanded,
        UnshownWhy::Detiled,
        UnshownWhy::Landed,
    ];

    pub fn name(self) -> &'static str {
        match self {
            UnshownWhy::NoChange => "no_change",
            UnshownWhy::NoTexture => "no_texture",
            UnshownWhy::Lost => "lost",
            UnshownWhy::NotIssued => "not_issued",
            UnshownWhy::NotLanded => "not_landed",
            UnshownWhy::Detiled => "detiled",
            UnshownWhy::Landed => "landed",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    pub texinfo: usize,
    pub class: u64,
    pub desc: [u32; 14],
    pub first: u32,
    pub size: u64,
    pub levels: u32,
    pub slices: u32,
    pub shifted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Premise {
    Unknown,
    Stale,
    Outside,
    Unlanded,
    NoChange,
    OtherKind,
    Place,
}

impl Premise {
    pub const ALL: [Premise; 7] = [
        Premise::Unknown,
        Premise::Stale,
        Premise::Outside,
        Premise::Unlanded,
        Premise::NoChange,
        Premise::OtherKind,
        Premise::Place,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Premise::Unknown => "unknown handle",
            Premise::Stale => "stale handle",
            Premise::Outside => "bytes outside a buffer",
            Premise::Unlanded => "reads not landed",
            Premise::NoChange => "no change open",
            Premise::OtherKind => "handle of another kind",
            Premise::Place => "levels out of place",
        }
    }
}

pub enum Op<T, U> {
    Upload { into: Arc<T>, upload: U },
    Copy {
        from: Arc<T>,
        into: Arc<T>,
        pieces: Vec<(u32, u32)>,
    },
    Shows {
        handle: u64,
        first: u32,
        texture: Arc<T>,
    },
}

pub struct Landed<T> {
    pub handle: u64,
    pub texture: Arc<T>,
    pub new: (u32, u32),
    pub offset: u64,
    change: u64,
    memory: Memory,
}

impl<T> Landed<T> {
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `memory` is out of its `Arc` (`Buffers::ended`), so no hold
        // names it and no request writes it; it is whole and not failed
        // (`Streamed::whole`), so requests wrote every byte.
        unsafe { self.memory.bytes() }
    }
}

struct Change<T> {
    id: u64,
    first: u32,
    new: (u32, u32),
    texture: Option<Arc<T>>,
    open: u32,
    issued: bool,
    making: bool,
    lost: bool,
    done: BTreeSet<(u32, u32)>,
    found: bool,
}

struct Record<T> {
    range: Range,
    shown: Option<(u32, Arc<T>)>,
    shown_whole: bool,
    target: u32,
    changes: VecDeque<Change<T>>,
    next_change: u64,
    content: Option<Content>,
    born: Option<std::time::Instant>,
}

impl<T> Record<T> {
    fn name(&self, first: u32) -> Option<Name> {
        self.content.map(|content| Name { content, first })
    }

    fn open_change(&mut self) -> Option<&mut Change<T>> {
        self.changes.iter_mut().find(|c| !c.issued)
    }
}

const HANDLE_SHARDS: usize = 64;

fn handle_shard_of(handle: u64) -> usize {
    (handle as usize) & (HANDLE_SHARDS - 1)
}

struct ShardSlots<T> {
    slots: Slots<Record<T>>,
    gone_records: Vec<Record<T>>,
    gone_textures: Vec<Arc<T>>,
}

#[repr(align(64))]
struct HandleShard<T> {
    limit: usize,
    lock: Mutex<ShardSlots<T>>,
}

struct Handles<T> {
    shards: [HandleShard<T>; HANDLE_SHARDS],
    next_shard: AtomicUsize,
    free_shards: AtomicU64,
}

impl<T> Handles<T> {
    fn with_limit(limit: usize) -> Self {
        let base_limit = limit / HANDLE_SHARDS;
        let extra = limit % HANDLE_SHARDS;
        Self {
            shards: std::array::from_fn(|s| {
                let slots = Slots::with_shard(
                    s as u32,
                    HANDLE_SHARDS as u32,
                    base_limit + usize::from(s < extra),
                );
                HandleShard {
                    limit: slots.limit(),
                    lock: Mutex::new(ShardSlots {
                        slots,
                        gone_records: Vec::new(),
                        gone_textures: Vec::new(),
                    }),
                }
            }),
            next_shard: AtomicUsize::new(0),
            free_shards: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn shard(&self, handle: u64) -> &Mutex<ShardSlots<T>> {
        &self.shards[handle_shard_of(handle)].lock
    }

    #[cfg(test)]
    fn any_locked(&self) -> bool {
        self.shards.iter().any(|s| s.lock.try_lock().is_err())
    }

    #[cfg(test)]
    fn record_count(&self) -> usize {
        self.shards
            .iter()
            .map(|s| locked(&s.lock).slots.records().count())
            .sum()
    }
}

struct Premises {
    counts: [AtomicU64; 7],
    said: [AtomicBool; 7],
}

impl Premises {
    fn new() -> Self {
        Self {
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
            said: std::array::from_fn(|_| AtomicBool::new(false)),
        }
    }

    fn count(&self, kind: Premise, what: impl FnOnce() -> String) {
        let i = kind as usize;
        self.counts[i].fetch_add(1, Relaxed);
        if !self.said[i].swap(true, Relaxed) {
            tracing::warn!("streamed textures: {} (said once): {}", kind.name(), what());
        }
    }
}

pub struct Streamed<T, U> {
    handles: Handles<T>,
    kept_enabled: AtomicBool,
    kept: Mutex<Option<Store<T>>>,
    shelf: Arc<Shelf>,
    ops: Mutex<Vec<Op<T, U>>>,
    partial_shows: AtomicU64,
}

#[derive(Debug)]
pub enum Unshown<T> {
    Dead,
    NoTexture,
    NotIssued,
    Reads,
    NoChange,
    Shown(Arc<T>),
}

#[track_caller]
fn locked<X>(lock: &Mutex<X>) -> MutexGuard<'_, X> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

impl<T, U> Default for Streamed<T, U> {
    fn default() -> Self {
        Self::with_limit(1 << 24)
    }
}

impl<T, U> Streamed<T, U> {
    fn with_limit(limit: usize) -> Self {
        Self {
            handles: Handles::with_limit(limit),
            kept_enabled: AtomicBool::new(false),
            kept: Mutex::new(None),
            shelf: Arc::new(Shelf::new()),
            ops: Mutex::new(Vec::new()),
            partial_shows: AtomicU64::new(0),
        }
    }

    fn with_kept<R>(&self, f: impl FnOnce(&mut Store<T>) -> R) -> Option<R> {
        if !self.kept_enabled.load(Acquire) {
            return None;
        }
        locked(&self.kept).as_mut().map(f)
    }

    fn flush_ops(&self, pending: Vec<Op<T, U>>) {
        if !pending.is_empty() {
            locked(&self.ops).extend(pending);
        }
    }

    fn drain_unrun(&self) {
        let unrun = self.shelf.take_unrun();
        for (handle, id) in unrun {
            let (records, textures) = {
                let mut h = locked(&self.handles.shards[handle_shard_of(handle)].lock);
                let ShardSlots {
                    slots,
                    gone_records,
                    gone_textures,
                } = &mut *h;
                let mut pending = Vec::new();
                if let Ok(r) = slots.get(handle)
                    && let Some(c) = r.changes.iter_mut().find(|c| c.id == id)
                {
                    c.open -= 1;
                    self.advance(handle, r, gone_textures, &mut pending);
                }
                self.flush_ops(pending);
                (
                    std::mem::take(gone_records),
                    std::mem::take(gone_textures),
                )
            };
            drop(records);
            drop(textures);
        }
    }

    #[track_caller]
    fn with_shard<R>(&self, handle: u64, f: impl FnOnce(&mut ShardSlots<T>) -> R) -> R {
        self.drain_unrun();
        let (r, records, textures) = {
            let mut h = locked(&self.handles.shards[handle_shard_of(handle)].lock);
            let r = f(&mut h);
            (
                r,
                std::mem::take(&mut h.gone_records),
                std::mem::take(&mut h.gone_textures),
            )
        };
        drop(records);
        drop(textures);
        r
    }

    #[track_caller]
    fn try_insert_in<R>(
        &self,
        shard_idx: usize,
        record: &mut Option<Record<T>>,
        f: &mut impl FnMut(u64, &mut ShardSlots<T>) -> R,
    ) -> Result<R, ()> {
        let shard = &self.handles.shards[shard_idx];
        let (res, records, textures) = {
            let mut h = locked(&shard.lock);
            match h.slots.insert(record.take().expect("record present")) {
                Ok(handle) => {
                    if !h.slots.has_free() {
                        self.handles
                            .free_shards
                            .fetch_and(!(1u64 << shard_idx), Release);
                    }
                    let out = f(handle, &mut h);
                    (
                        Ok(out),
                        std::mem::take(&mut h.gone_records),
                        std::mem::take(&mut h.gone_textures),
                    )
                }
                Err(rec) => {
                    *record = Some(rec);
                    if !h.slots.has_free() {
                        self.handles
                            .free_shards
                            .fetch_and(!(1u64 << shard_idx), Release);
                    }
                    (Err(()), Vec::new(), Vec::new())
                }
            }
        };
        drop(records);
        drop(textures);
        res
    }

    #[track_caller]
    fn insert_with<R>(
        &self,
        record: Record<T>,
        mut f: impl FnMut(u64, &mut ShardSlots<T>) -> R,
    ) -> Result<R, Box<Record<T>>> {
        self.drain_unrun();
        let mut slot = Some(record);
        let start = self.handles.next_shard.fetch_add(1, Relaxed) & (HANDLE_SHARDS - 1);
        let free = self.handles.free_shards.load(Acquire);
        if free != 0 {
            let s = (start + (free.rotate_right(start as u32).trailing_zeros() as usize))
                & (HANDLE_SHARDS - 1);
            if let Ok(out) = self.try_insert_in(s, &mut slot, &mut f) {
                return Ok(out);
            }
        }
        for offset in 0..HANDLE_SHARDS {
            let s = (start + offset) & (HANDLE_SHARDS - 1);
            if self.handles.shards[s].limit == 0 {
                continue;
            }
            if let Ok(out) = self.try_insert_in(s, &mut slot, &mut f) {
                return Ok(out);
            }
        }
        Err(Box::new(slot.expect("record still present")))
    }

    pub fn premise(&self, kind: Premise, what: impl FnOnce() -> String) {
        self.shelf.premises.count(kind, what);
    }

    pub fn premises(&self) -> [u64; 7] {
        std::array::from_fn(|i| self.shelf.premises.counts[i].load(Relaxed))
    }

    pub fn buffered(&self) -> u64 {
        self.shelf.buffered.load(Relaxed)
    }

    pub fn freed_refused(&self) -> u64 {
        self.shelf.freed_refused.load(Relaxed)
    }

    pub fn past_graves(&self) -> u64 {
        self.shelf.past_graves.load(Relaxed)
    }

    pub fn read_bytes(&self) -> u64 {
        self.shelf.read_bytes.load(Relaxed)
    }

    pub fn grave_bytes(&self) -> u64 {
        self.shelf.grave_bytes.load(Relaxed)
    }

    pub fn partial_shows(&self) -> u64 {
        self.partial_shows.load(Relaxed)
    }

    pub fn unshown(&self, handles: &[u64]) -> Vec<Unshown<T>> {
        handles
            .iter()
            .map(|&handle| {
                let mut h = locked(&self.handles.shards[handle_shard_of(handle)].lock);
                let Ok(r) = h.slots.get(handle) else {
                    return Unshown::Dead;
                };
                if let Some((_, texture)) = &r.shown {
                    return Unshown::Shown(texture.clone());
                }
                match r.changes.front() {
                    None => Unshown::NoChange,
                    Some(c) if c.texture.is_none() => Unshown::NoTexture,
                    Some(c) if !c.issued => Unshown::NotIssued,
                    Some(c) if c.open > 0 => Unshown::Reads,
                    Some(_) => Unshown::NoChange,
                }
            })
            .collect()
    }

    pub fn hand_out(&self, range: &Range, texture: Option<Arc<T>>) -> u64 {
        if range.kind == Kind::Loaded {
            let texinfo = range.texinfo;
            self.premise(Premise::OtherKind, || {
                format!("texinfo {texinfo:#x}: a loaded range handed out as a mip range")
            });
            return HANDLE;
        }
        let mut record = Record {
            range: *range,
            shown: None,
            shown_whole: false,
            target: range.first,
            changes: VecDeque::new(),
            next_change: 0,
            content: None,
            born: cfg!(feature = "diagnostics").then(std::time::Instant::now),
        };
        let new = (range.first, range.levels.max(range.first));
        open_change(&mut record, range.first, new, texture);
        match self.insert_with(record, |handle, _| handle) {
            Ok(handle) => handle,
            Err(record) => {
                self.premise(Premise::Unknown, || {
                    "every handle index is in use: a handle of no record is handed out".into()
                });
                drop(record);
                HANDLE
            }
        }
    }

    pub fn hand_out_loaded(
        &self,
        range: &Range,
        texture: Option<Arc<T>>,
        upload: Option<U>,
    ) -> u64 {
        let record = Record {
            range: Range {
                kind: Kind::Loaded,
                ..*range
            },
            shown: texture.clone().map(|t| (range.first, t)),
            shown_whole: false,
            target: range.first,
            changes: VecDeque::new(),
            next_change: 0,
            content: None,
            born: cfg!(feature = "diagnostics").then(std::time::Instant::now),
        };
        // An upload or texture not queued goes after the handles' lock.
        let mut texture = texture;
        let mut upload = upload;
        let handle = match self.insert_with(record, |handle, _| {
            if let Some(texture) = texture.take() {
                let mut ops = locked(&self.ops);
                if let Some(upload) = upload.take() {
                    ops.push(Op::Upload {
                        into: texture.clone(),
                        upload,
                    });
                }
                ops.push(Op::Shows {
                    handle,
                    first: range.first,
                    texture,
                });
            }
            handle
        }) {
            Ok(handle) => handle,
            Err(record) => {
                self.premise(Premise::Unknown, || {
                    "every handle index is in use: a handle of no record is handed out".into()
                });
                drop(record);
                HANDLE
            }
        };
        drop(texture);
        drop(upload);
        handle
    }

    fn mip_record<'a>(
        &self,
        slots: &'a mut Slots<Record<T>>,
        handle: u64,
    ) -> Result<&'a mut Record<T>, Premise> {
        slots.get(handle).and_then(|r| {
            if r.range.kind == Kind::Loaded {
                Err(Premise::OtherKind)
            } else {
                Ok(r)
            }
        })
    }

    pub fn set_levels(&self, handle: u64, first: u32, texture: Option<Arc<T>>) {
        self.with_shard(handle, |h| {
            let record = h.slots.get(handle).and_then(|r| match r.range.kind {
                Kind::InPlace => Ok(r),
                Kind::Whole | Kind::Loaded => Err(Premise::OtherKind),
            });
            match record {
                Err(kind) => {
                    self.premise(kind, || format!("set_levels({handle:#x}, {first})"));
                    h.gone_textures.extend(texture);
                }
                Ok(r) => {
                    let before = r.target;
                    open_change(r, first, (first, before.max(first)), texture);
                }
            }
        });
    }

    pub fn keep_textures(
        &self,
        cap: u64,
        bytes_of: fn(&T) -> Option<u64>,
        given: fn(&T) -> bool,
        share_shown: bool,
    ) {
        if cap == 0 {
            return;
        }
        let mut store = Store::new(cap, bytes_of, given);
        store.share_shown(share_shown);
        *locked(&self.kept) = Some(store);
        self.kept_enabled.store(true, Release);
    }

    pub fn kept_look(&self, room: Option<Room>) {
        if !self.kept_enabled.load(Acquire) {
            return;
        }
        let mut gone = Vec::new();
        {
            if let Some(store) = locked(&self.kept).as_mut() {
                store.look(room, &mut gone);
            }
        }
        drop(gone);
    }

    pub fn kept_stats(&self) -> Option<kept::Stats> {
        if !self.kept_enabled.load(Acquire) {
            return None;
        }
        locked(&self.kept).as_ref().map(Store::stats)
    }

    pub fn named(&self, handle: u64, content: Content) {
        self.with_shard(handle, |h| match self.mip_record(&mut h.slots, handle) {
            Ok(r) => r.content = Some(content),
            Err(kind) => self.premise(kind, || format!("named({handle:#x})")),
        });
    }

    pub fn hand_out_kept(&self, range: &Range, content: Content) -> Option<u64> {
        if range.kind == Kind::Loaded || !self.kept_enabled.load(Acquire) {
            return None;
        }
        let name = Name {
            content,
            first: range.first,
        };
        let mut gone = Vec::new();
        let texture = {
            locked(&self.kept)
                .as_mut()
                .and_then(|store| store.find(name, &range.desc, &mut gone))
        };
        drop(gone);
        let texture = texture?;
        let mut record = Record {
            range: *range,
            shown: None,
            shown_whole: false,
            target: range.first,
            changes: VecDeque::new(),
            next_change: 0,
            content: Some(content),
            born: cfg!(feature = "diagnostics").then(std::time::Instant::now),
        };
        open_change(
            &mut record,
            range.first,
            (range.first, range.first),
            Some(texture),
        );
        if let Some(c) = record.changes.back_mut() {
            c.found = true;
        }
        match self.insert_with(record, |handle, _| handle) {
            Ok(handle) => Some(handle),
            Err(record) => {
                let mut gone = Vec::new();
                self.let_go(&record, &mut gone);
                drop(gone);
                drop(record);
                None
            }
        }
    }

    pub fn set_levels_kept(&self, handle: u64, first: u32) -> bool {
        if !self.kept_enabled.load(Acquire) {
            return false;
        }
        self.with_shard(handle, |h| {
            let Ok(r) = h.slots.get(handle) else {
                return false;
            };
            if r.range.kind != Kind::InPlace {
                return false;
            }
            let Some(name) = r.name(first) else {
                return false;
            };
            let Some(texture) = self
                .with_kept(|store| store.find(name, &r.range.desc, &mut h.gone_textures))
                .flatten()
            else {
                return false;
            };
            open_change(r, first, (first, first), Some(texture));
            if let Some(c) = r.changes.back_mut() {
                c.found = true;
            }
            true
        })
    }

    pub fn wants_reads(&self, handle: u64) -> bool {
        self.with_shard(handle, |h| match self.mip_record(&mut h.slots, handle) {
            Ok(r) => r.open_change().is_none_or(|c| !c.found),
            Err(_) => true,
        })
    }

    pub fn read_into(&self, handle: u64, offset: u64, len: u64) -> *mut u8 {
        if len == 0 {
            self.premise(Premise::Place, || {
                format!("read_into({handle:#x}, {offset:#x}, 0): a read of no bytes")
            });
            return std::ptr::NonNull::<u8>::dangling().as_ptr();
        }
        let memory = Memory::taken(len as usize, Arc::downgrade(&self.shelf));
        let change = self.with_shard(handle, |h| match self.mip_record(&mut h.slots, handle) {
            Err(kind) => {
                self.premise(kind, || {
                    format!("read_into({handle:#x}, {offset:#x}, {len:#x})")
                });
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    self.premise(Premise::Place, || {
                        format!(
                            "a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range \
                             of {size:#x} bytes"
                        )
                    });
                }
                match r.open_change() {
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        self.premise(Premise::NoChange, || {
                            format!(
                                "read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"
                            )
                        });
                        None
                    }
                }
            }
        });
        let at = memory.at();
        self.shelf.insert(
            at as usize,
            Buffer {
                handle,
                change,
                offset,
                memory,
                landed: BTreeMap::new(),
                covered: 0,
                failed: false,
                unrun: false,
            },
        );
        at
    }

    #[cfg(test)]
    pub fn issued(&self, handle: u64) {
        self.issued_unless(handle, |_| false);
    }

    pub fn issued_unless(
        &self,
        handle: u64,
        unmade: impl Fn(&T) -> bool,
    ) -> Option<(u64, Arc<T>)> {
        self.with_shard(handle, |h| {
            let r = match self.mip_record(&mut h.slots, handle) {
                Ok(r) => r,
                Err(kind) => {
                    self.premise(kind, || format!("issued({handle:#x})"));
                    return None;
                }
            };
            let Some(c) = r.open_change() else {
                self.premise(Premise::NoChange, || {
                    format!("issued({handle:#x}) with no change open")
                });
                return None;
            };
            c.issued = true;
            let making = c
                .texture
                .as_ref()
                .filter(|t| c.open == 0 && !c.found && unmade(t))
                .map(|t| (c.id, t.clone()));
            c.making = making.is_some();
            let mut pending = Vec::new();
            self.advance(handle, r, &mut h.gone_textures, &mut pending);
            self.flush_ops(pending);
            making
        })
    }

    pub fn made(&self, handle: u64, change: u64, ok: bool) {
        self.with_shard(handle, |h| {
            let Ok(r) = h.slots.get(handle) else { return };
            let Some(c) = r.changes.iter_mut().find(|c| c.id == change) else {
                return;
            };
            c.making = false;
            c.lost |= !ok;
            let mut pending = Vec::new();
            self.advance(handle, r, &mut h.gone_textures, &mut pending);
            self.flush_ops(pending);
        });
    }

    pub fn reads_pending(&self, handle: u64) -> bool {
        self.with_shard(handle, |h| match self.mip_record(&mut h.slots, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => {
                self.premise(kind, || format!("reads_pending({handle:#x})"));
                false
            }
        })
    }

    pub fn kind(&self, handle: u64) -> Option<Kind> {
        if !is_handle(handle) {
            return None;
        }
        self.with_shard(handle, |h| match h.slots.get(handle) {
            Ok(r) => Some(r.range.kind),
            Err(kind) => {
                self.premise(kind, || format!("kind({handle:#x})"));
                None
            }
        })
    }

    pub fn shown(&self, handle: u64) -> Option<(u32, Arc<T>)> {
        self.with_shard(handle, |h| match h.slots.get(handle) {
            Ok(r) => r.shown.clone(),
            Err(kind) => {
                self.premise(kind, || format!("shown({handle:#x})"));
                None
            }
        })
    }

    pub fn unshown_why(&self, handle: u64) -> Option<(UnshownWhy, Option<std::time::Duration>)> {
        self.with_shard(handle, |h| {
            let r = h.slots.get(handle).ok()?;
            let why = match r.changes.front() {
                _ if r.shown.is_some() => UnshownWhy::Landed,
                None => UnshownWhy::NoChange,
                Some(c) if c.texture.is_none() => UnshownWhy::NoTexture,
                Some(c) if c.lost => UnshownWhy::Lost,
                Some(c) if !c.issued => UnshownWhy::NotIssued,
                Some(c) if c.open > 0 => UnshownWhy::NotLanded,
                Some(_) => UnshownWhy::Detiled,
            };
            Some((why, r.born.map(|born| born.elapsed())))
        })
    }

    pub fn release(&self, handle: u64) {
        self.with_shard(handle, |h| {
            match h.slots.get(handle) {
                Ok(r) if r.changes.iter().any(|c| c.open > 0) => {
                    self.premise(Premise::Unlanded, || {
                        format!("handle {handle:#x} released with reads still to land (dropped as they land)")
                    });
                }
                Ok(_) => {}
                Err(kind) => return self.premise(kind, || format!("release({handle:#x})")),
            }
            if let Some(record) = h.slots.remove(handle) {
                if h.slots.has_free() {
                    self.handles
                        .free_shards
                        .fetch_or(1u64 << handle_shard_of(handle), Release);
                }
                self.let_go(&record, &mut h.gone_textures);
                h.gone_records.push(record);
            }
        });
    }

    pub fn destination(&self, at: usize, len: usize) -> Destination {
        if is_handle(at as u64) {
            self.premise(Premise::Outside, || {
                format!("a read names {at:#x}+{len:#x}: a handle, as its destination")
            });
            return Destination::Refused;
        }
        match self.shelf.lookup(at, len) {
            Lookup::Buffer(hold) => Destination::Buffer(hold),
            Lookup::Title => Destination::Title,
            Lookup::Refused { freed, landed } => {
                if freed && self.shelf.freed_refused.fetch_add(1, Relaxed) == 0 {
                    tracing::warn!(
                        "streamed textures: a storage request names {at:#x}+{len:#x}, a read buffer \
                         let go; it is refused, nothing written (said once; counted as freed_refused)"
                    );
                }
                self.premise(Premise::Outside, || {
                    if freed {
                        format!(
                            "a read into {at:#x}+{len:#x} names a read buffer let go (the title kept \
                             its address past its read?): refused"
                        )
                    } else if landed {
                        format!(
                            "a read into {at:#x}+{len:#x} names a buffer every byte of which has landed"
                        )
                    } else {
                        format!("a read into {at:#x}+{len:#x} runs past a handle's buffer")
                    }
                });
                Destination::Refused
            }
        }
    }

    pub fn landed(&self, into: Destination, ok: bool) -> Option<Landed<T>> {
        let Destination::Buffer(mut hold) = into else {
            return None;
        };
        if !Arc::ptr_eq(&hold.shelf, &self.shelf) {
            self.premise(Premise::Outside, || {
                "a request into another model's read buffer landed here".into()
            });
            return None;
        }
        let memory = hold.memory.take()?;
        let whole = self.shelf.end(memory, hold.from, hold.len, Some(ok))?;
        self.whole(whole)
    }

    fn whole(&self, whole: Whole) -> Option<Landed<T>> {
        let Whole {
            handle,
            change,
            offset,
            memory,
            failed,
            ..
        } = whole;
        let id = change?;
        // The bytes, when not handed out, go after the handles' lock.
        let mut memory = Some(memory);
        let landed = self.with_shard(handle, |h| {
            let r = h.slots.get(handle).ok()?;
            let c = r.changes.iter_mut().find(|c| c.id == id)?;
            if let (Some(texture), false) = (c.texture.clone(), failed) {
                return Some(Landed {
                    handle,
                    texture,
                    new: c.new,
                    offset,
                    change: id,
                    memory: memory.take()?,
                });
            }
            c.open -= 1;
            let mut pending = Vec::new();
            self.advance(handle, r, &mut h.gone_textures, &mut pending);
            self.flush_ops(pending);
            None
        });
        drop(memory);
        landed
    }

    pub fn detiled(
        &self,
        landed: Landed<T>,
        done: impl IntoIterator<Item = (u32, u32)>,
        upload: Option<U>,
    ) {
        let Landed {
            handle,
            texture,
            change,
            memory,
            ..
        } = landed;
        // The buffer's bytes go here, before the handles' lock; an upload
        // not queued (a handle released, a change gone) goes after it.
        drop(memory);
        let mut upload = upload;
        self.with_shard(handle, |h| {
            let Ok(r) = h.slots.get(handle) else {
                return h.gone_textures.push(texture);
            };
            let Some(c) = r.changes.iter_mut().find(|c| c.id == change) else {
                return h.gone_textures.push(texture);
            };
            let mut pending = Vec::new();
            match upload.take() {
                Some(upload) => pending.push(Op::Upload {
                    into: texture,
                    upload,
                }),
                None => h.gone_textures.push(texture),
            }
            c.done.extend(done);
            c.open -= 1;
            self.advance(handle, r, &mut h.gone_textures, &mut pending);
            self.flush_ops(pending);
        });
        drop(upload);
    }

    pub fn unstaged(&self, landed: Landed<T>) {
        let Landed {
            handle,
            texture,
            change,
            memory,
            ..
        } = landed;
        drop(memory);
        self.with_shard(handle, |h| {
            h.gone_textures.push(texture);
            let Ok(r) = h.slots.get(handle) else { return };
            let Some(c) = r.changes.iter_mut().find(|c| c.id == change) else {
                return;
            };
            c.lost = true;
            c.open -= 1;
            let mut pending = Vec::new();
            self.advance(handle, r, &mut h.gone_textures, &mut pending);
            self.flush_ops(pending);
        });
    }

    pub fn take(&self) -> Vec<Op<T, U>> {
        std::mem::take(&mut *locked(&self.ops))
    }

    pub fn queued(&self) -> bool {
        !locked(&self.ops).is_empty()
    }

    /// since, in their order: the caller holds what orders the takes (the title's prologue lock),
    /// so no take came between and the queue's order stands.
    pub fn requeue(&self, ops: Vec<Op<T, U>>) {
        if ops.is_empty() {
            return;
        }
        let mut queue = locked(&self.ops);
        queue.splice(0..0, ops);
    }

    fn advance(
        &self,
        handle: u64,
        r: &mut Record<T>,
        gone: &mut Vec<Arc<T>>,
        pending: &mut Vec<Op<T, U>>,
    ) {
        while r
            .changes
            .front()
            .is_some_and(|c| c.issued && c.open == 0 && !c.making)
        {
            let Some(c) = r.changes.pop_front() else {
                break;
            };
            self.complete(handle, r, c, gone, pending);
        }
    }

    fn complete(
        &self,
        handle: u64,
        r: &mut Record<T>,
        c: Change<T>,
        gone: &mut Vec<Arc<T>>,
        pending: &mut Vec<Op<T, U>>,
    ) {
        let Some(texture) = c.texture else { return };
        if c.lost {
            gone.push(texture);
            return;
        }
        if c.found {
            return self.complete_found(handle, r, c.first, texture, gone, pending);
        }
        let (levels, slices) = (r.range.levels, r.range.slices);
        let pieces =
            |from: u32, to: u32| (from..to).flat_map(move |l| (0..slices).map(move |s| (l, s)));
        let missing = pieces(c.new.0, c.new.1.min(levels))
            .filter(|p| !c.done.contains(p))
            .count();
        if missing > 0 {
            self.premise(Premise::Place, || {
                format!(
                    "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it \
                     brings were in no read whole: not uploaded",
                    c.new.0, c.new.1
                )
            });
        }
        if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, _)| *first == c.first) {
            gone.push(texture);
            return;
        }
        let mut whole = missing == 0;
        let kept_pieces: Vec<(u32, u32)> = pieces(c.first, levels)
            .filter(|(l, _)| !(c.new.0..c.new.1).contains(l))
            .collect();
        if !kept_pieces.is_empty() {
            let source_whole = r.shown_whole;
            match &r.shown {
                Some((shown_first, old)) => {
                    let (held, never): (Vec<_>, Vec<_>) = kept_pieces
                        .into_iter()
                        .partition(|&(l, _)| l >= *shown_first);
                    whole = whole && never.is_empty() && (held.is_empty() || source_whole);
                    if let Some(&(lowest, _)) = never.first() {
                        let (n, shown_first) = (never.len(), *shown_first);
                        self.premise(Premise::Place, || {
                            format!(
                                "handle {handle:#x} keeps {n} (level, slice) pieces from level \
                                 {lowest} that the texture it shows (from {shown_first}) does not \
                                 hold (a change with no texture came before): not uploaded"
                            )
                        });
                    }
                    if !held.is_empty() {
                        pending.push(Op::Copy {
                            from: old.clone(),
                            into: texture.clone(),
                            pieces: held,
                        });
                    }
                }
                None => {
                    whole = false;
                    let first = c.first;
                    self.premise(Premise::Place, || {
                        format!(
                            "handle {handle:#x} keeps levels from {first} it never held (its first \
                             change brought none): not uploaded"
                        )
                    });
                }
            }
        }
        pending.push(Op::Shows {
            handle,
            first: c.first,
            texture: texture.clone(),
        });
        if !whole {
            self.partial_shows.fetch_add(1, Relaxed);
        }
        if let (Some(name), true) = (r.name(c.first), whole)
            && self.kept_enabled.load(Acquire)
        {
            // Flush Upload/Copy/Shows before publishing into `kept` so another handle handed
            // out from `kept` can never queue `Op::Shows` ahead of this texture's writes.
            self.flush_ops(std::mem::take(pending));
            self.with_kept(|store| {
                store.enter(name, r.range.desc, &texture, gone);
            });
        }
        self.show(r, c.first, texture, whole, gone);
    }

    fn complete_found(
        &self,
        handle: u64,
        r: &mut Record<T>,
        first: u32,
        texture: Arc<T>,
        gone: &mut Vec<Arc<T>>,
        pending: &mut Vec<Op<T, U>>,
    ) {
        if r.shown
            .as_ref()
            .is_some_and(|(f, t)| *f == first && Arc::ptr_eq(t, &texture))
        {
            if let Some(name) = r.name(first) {
                self.with_kept(|store| store.release(name, &texture, gone));
            }
            gone.push(texture);
            return;
        }
        pending.push(Op::Shows {
            handle,
            first,
            texture: texture.clone(),
        });
        self.show(r, first, texture, true, gone);
    }

    fn show(
        &self,
        r: &mut Record<T>,
        first: u32,
        texture: Arc<T>,
        whole: bool,
        gone: &mut Vec<Arc<T>>,
    ) {
        r.shown_whole = whole;
        if let Some((old_first, old)) = r.shown.replace((first, texture)) {
            if let Some(name) = r.name(old_first) {
                self.with_kept(|store| store.release(name, &old, gone));
            }
            gone.push(old);
        }
    }

    fn let_go(&self, r: &Record<T>, gone: &mut Vec<Arc<T>>) {
        if !self.kept_enabled.load(Acquire) {
            return;
        }
        self.with_kept(|store| {
            if let Some((first, t)) = &r.shown
                && let Some(name) = r.name(*first)
            {
                store.release(name, t, gone);
            }
            for c in r.changes.iter().filter(|c| c.found) {
                if let (Some(t), Some(name)) = (&c.texture, r.name(c.first)) {
                    store.release(name, t, gone);
                }
            }
        });
    }
}

fn open_change<T>(r: &mut Record<T>, first: u32, new: (u32, u32), texture: Option<Arc<T>>) {
    let id = r.next_change;
    r.next_change += 1;
    r.target = first;
    r.changes.push_back(Change {
        id,
        first,
        new,
        texture,
        open: 0,
        issued: false,
        making: false,
        lost: false,
        done: BTreeSet::new(),
        found: false,
    });
}
