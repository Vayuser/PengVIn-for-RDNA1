use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ops::Range;
use std::os::fd::{IntoRawFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::dirty::{self, Faults, Method};
use super::{
    Access, PAGE, RESERVED, Refused, Row, Run, Source, State, Table, anywhere, hold_at, munmap,
    pages, transact,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Store(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ram,
    Card,
}

#[derive(Clone, Debug)]
pub struct Pages {
    pub kind: Kind,
    pub fd: RawFd,
    pub ours: bool,
    pub bytes: usize,
    pub grain: usize,
    pub offsets: Vec<Option<u64>>,
    pub whole: bool,
    pub window: bool,
}

pub(super) struct Stored {
    pages: Pages,
    window: usize,
    shown: Vec<usize>,
    views: Views,
}

const SHORT: usize = 2 << 20;

#[derive(Default)]
struct Views {
    short: BTreeMap<(u64, usize), usize>,
    long: Vec<(u64, usize, usize)>,
}

impl Views {
    fn show(&mut self, offset: u64, at: usize, len: usize) {
        if len <= SHORT {
            self.short.insert((offset, at), len);
        } else {
            self.long.push((offset, at, len));
        }
    }

    fn over(&self, from: u64, to: u64) -> impl Iterator<Item = (u64, usize, usize)> + '_ {
        let short = self
            .short
            .range((from.saturating_sub(SHORT as u64), 0)..(to, 0))
            .map(|(&(offset, at), &len)| (offset, at, len));
        short
            .chain(self.long.iter().copied())
            .filter(move |&(offset, _, len)| offset < to && offset + len as u64 > from)
    }

    fn hide(&mut self, offset: u64, at: usize, len: usize) {
        let to = offset + len as u64;
        let delta = at.wrapping_sub(offset as usize);
        let hit: Vec<(u64, usize, usize)> = self
            .over(offset, to)
            .filter(|&(o, a, _)| a.wrapping_sub(o as usize) == delta)
            .collect();
        for (o, a, l) in hit {
            if l <= SHORT {
                self.short.remove(&(o, a));
            } else {
                self.long.retain(|&(lo, la, _)| (lo, la) != (o, a));
            }
            if o < offset {
                self.show(o, a, (offset - o) as usize);
            }
            let end = o + l as u64;
            if end > to {
                self.show(to, a + (to - o) as usize, (end - to) as usize);
            }
        }
    }
}

struct Piece {
    at: usize,
    len: usize,
    page: u64,
    within: usize,
}

impl Stored {
    fn page_len(&self, page: usize) -> usize {
        self.pages
            .grain
            .min(self.pages.bytes - page * self.pages.grain)
    }

    fn pieces(&self, at: usize, len: usize, offset: u64) -> Result<Vec<Piece>, Refused> {
        let mut pieces = Vec::new();
        let mut done = 0;
        while done < len {
            let from = offset as usize + done;
            let (page, within) = (from / self.pages.grain, from % self.pages.grain);
            let n = (self.pages.grain - within).min(len - done);
            let first = self.pages.offsets[page].ok_or(Refused::Gone)?;
            pieces.push(Piece {
                at: at + done,
                len: n,
                page: first,
                within,
            });
            done += n;
        }
        Ok(pieces)
    }

    fn reach(&self, piece: &Piece, access: Access) -> Result<(), Refused> {
        let (fd, prot) = (self.pages.fd, access.bits());
        let to = piece.at as *mut c_void;
        if !self.pages.whole || piece.within == 0 {
            let from = (piece.page + piece.within as u64) as libc::off_t;
            let flags = libc::MAP_SHARED | libc::MAP_FIXED;
            // SAFETY: MAP_FIXED over `piece`, guest pages this table holds (a reservation or the
            // store's window), from the store's own `fd` at an offset `pieces` took from it.
            let got = unsafe { libc::mmap(to, piece.len, prot, flags, fd, from) };
            return (got == to).then_some(()).ok_or_else(Refused::kernel);
        }
        let span = piece.within + piece.len;
        let from = piece.page as libc::off_t;
        // SAFETY: a fresh mapping anywhere of the store's own `fd`; it replaces nothing.
        let aside =
            unsafe { libc::mmap(std::ptr::null_mut(), span, prot, libc::MAP_SHARED, fd, from) };
        if aside == libc::MAP_FAILED {
            return Err(Refused::kernel());
        }
        let part = aside.wrapping_byte_add(piece.within);
        let flags = libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED;
        // SAFETY: moves the last `len` bytes of our `aside` mapping onto `to`, guest pages this
        // table holds, as the MAP_FIXED path above maps them.
        let moved = unsafe { libc::mremap(part, piece.len, piece.len, flags, to) } == to;
        let refused = (!moved).then(Refused::kernel);
        let left = if moved { piece.within } else { span };
        // SAFETY: `aside..aside + left` is what is left of our own mapping after the move.
        unsafe { libc::munmap(aside, left) };
        refused.map_or(Ok(()), Err)
    }

    fn count(&mut self, offset: u64, at: usize, len: usize, shown: bool) {
        if shown {
            self.views.show(offset, at, len);
        } else {
            self.views.hide(offset, at, len);
        }
        let mut done = 0;
        while done < len {
            let from = offset as usize + done;
            let (page, within) = (from / self.pages.grain, from % self.pages.grain);
            let n = (self.pages.grain - within).min(len - done);
            if shown {
                self.shown[page] += n;
            } else {
                self.shown[page] -= n;
            }
            done += n;
        }
    }

    fn window_page(&self, page: usize) -> Result<(), Refused> {
        if self.window == 0 {
            return Ok(());
        }
        let at = self.window + page * self.pages.grain;
        let len = self.page_len(page);
        match self.pages.offsets[page] {
            Some(first) => self.reach(
                &Piece {
                    at,
                    len,
                    page: first,
                    within: 0,
                },
                Access::ReadWrite,
            ),
            None => (hold_at(at, len, libc::MAP_FIXED) == at)
                .then_some(())
                .ok_or_else(Refused::kernel),
        }
    }
}

static STORE_GENERATION: AtomicU64 = AtomicU64::new(0);

impl Table {
    /// Changes after each store mapping is installed, replaced or removed.
    pub fn store_generation() -> u64 {
        STORE_GENERATION.load(Ordering::Acquire)
    }

    fn stored(&self, store: Store) -> Result<&Stored, Refused> {
        self.stores
            .get(store.0 as usize)
            .and_then(Option::as_ref)
            .ok_or(Refused::Asked)
    }

    fn stored_mut(&mut self, store: Store) -> Result<&mut Stored, Refused> {
        self.stores
            .get_mut(store.0 as usize)
            .and_then(Option::as_mut)
            .ok_or(Refused::Asked)
    }

    pub fn store(&mut self, pages: Pages) -> Result<Store, Refused> {
        let (fd, ours) = (pages.fd, pages.ours);
        let stored = self.stored_as(pages);
        if stored.is_err() && ours {
            // SAFETY: `ours` says the table owns `fd`, and the refused store kept no copy of it.
            unsafe { libc::close(fd) };
        }
        stored
    }

    fn stored_as(&mut self, pages: Pages) -> Result<Store, Refused> {
        let count = pages.bytes.div_ceil(pages.grain.max(1));
        if pages.bytes == 0
            || !pages.bytes.is_multiple_of(PAGE)
            || !pages.grain.is_power_of_two()
            || pages.grain < PAGE
            || pages.offsets.len() != count
        {
            return Err(Refused::Asked);
        }
        let mut stored = Stored {
            shown: vec![0; count],
            window: 0,
            views: Views::default(),
            pages,
        };
        if stored.pages.window {
            let grain = stored.pages.grain;
            stored.window = anywhere(stored.pages.bytes, grain.min(2 << 20))?;
            if let Err(refused) = (0..count).try_for_each(|page| stored.window_page(page)) {
                munmap(stored.window, stored.pages.bytes);
                return Err(refused);
            }
        }
        let free = self.stores.iter().position(Option::is_none);
        let id = free.unwrap_or(self.stores.len());
        if id == self.stores.len() {
            self.stores.push(Some(stored));
        } else {
            self.stores[id] = Some(stored);
        }
        Ok(Store(id as u32))
    }

    pub fn close(&mut self, store: Store) -> Result<(), Refused> {
        let stored = self.stored(store)?;
        if stored.shown.iter().any(|&bytes| bytes != 0) {
            return Err(Refused::Stores);
        }
        if stored.window != 0 {
            munmap(stored.window, stored.pages.bytes);
        }
        if stored.pages.ours {
            // SAFETY: `ours`: the store owns `fd`; nothing shows it now and the store is dropped below.
            unsafe { libc::close(stored.pages.fd) };
        }
        self.stores[store.0 as usize] = None;
        Ok(())
    }

    pub fn showing(
        &self,
        store: Store,
        offset: u64,
        len: usize,
    ) -> Result<Vec<Range<usize>>, Refused> {
        let stored = self.stored(store)?;
        let to = offset.checked_add(len as u64).ok_or(Refused::Asked)?;
        let mut shown: Vec<Range<usize>> = stored
            .views
            .over(offset, to)
            .map(|(o, a, l)| {
                let (lo, hi) = (o.max(offset), (o + l as u64).min(to));
                a + (lo - o) as usize..a + (hi - o) as usize
            })
            .collect();
        shown.sort_unstable_by_key(|range| range.start);
        Ok(shown)
    }

    pub fn shown_bytes(&self, store: Store) -> Result<usize, Refused> {
        Ok(self.stored(store)?.shown.iter().sum())
    }

    pub fn window(&self, store: Store) -> Option<usize> {
        self.stored(store)
            .ok()
            .map(|stored| stored.window)
            .filter(|&window| window != 0)
    }

    pub fn page_gone(&mut self, store: Store, page: usize) -> Result<(), Refused> {
        let stored = self.stored_mut(store)?;
        if page >= stored.shown.len() {
            return Err(Refused::Asked);
        }
        if stored.shown[page] != 0 {
            return Err(Refused::Stores);
        }
        stored.pages.offsets[page] = None;
        stored.window_page(page)
    }

    pub fn page_back(&mut self, store: Store, page: usize, offset: u64) -> Result<(), Refused> {
        let stored = self.stored_mut(store)?;
        if page >= stored.shown.len() {
            return Err(Refused::Asked);
        }
        stored.pages.offsets[page] = Some(offset);
        stored.window_page(page)
    }

    fn uncount(&mut self, rows: &[Row]) {
        for row in rows {
            if let Source::Store { store, offset } = row.source
                && let Ok(stored) = self.stored_mut(store)
            {
                stored.count(offset, row.range.start, row.range.len(), false);
            }
        }
    }

    fn record(&mut self, range: &std::ops::Range<usize>, run: Run) -> Result<(), Refused> {
        for part in self.covering(range)? {
            let (start, end) = (range.start.max(part.start), range.end.min(part.end));
            let source = run.source.skip(start - range.start);
            self.set(start, end, Run { source, ..run }, &part);
            if run.state == State::Committed
                && let Some(watch) = self.watch_at(part.start)
            {
                for refused in dirty::committed(start, end, watch, run.access) {
                    self.watched_by(refused, Method::Faults, &part);
                }
            }
        }
        STORE_GENERATION.fetch_add(1, Ordering::Release);
        Ok(())
    }

    fn faulted(rows: &[Row]) -> Method {
        let faults = rows
            .iter()
            .any(|row| row.state == State::Committed && row.method == Method::Faults);
        if faults { Method::Faults } else { Method::Kernel }
    }

    fn gone(rows: &[Row]) {
        for row in rows {
            if row.state == State::Committed {
                dirty::gone(row.range.start, row.range.end);
            }
        }
    }

    pub fn map(
        &mut self,
        at: usize,
        len: usize,
        store: Store,
        offset: u64,
        access: Access,
    ) -> Result<(), Refused> {
        self.map_as(at, len, store, offset, access, true)
    }

    pub fn map_unpublished(
        &mut self,
        at: usize,
        len: usize,
        store: Store,
        offset: u64,
        access: Access,
    ) -> Result<(), Refused> {
        self.map_as(at, len, store, offset, access, false)
    }

    pub fn publish(&mut self, at: usize, len: usize) -> Result<(), Refused> {
        let range = pages(at, len)?;
        let first = self.runs.range(..=range.start).next_back();
        let unpublished: Vec<Range<usize>> = first
            .into_iter()
            .chain(self.runs.range(range.start + 1..range.end))
            .filter(|(_, run)| run.end > range.start && run.shows() && !run.published)
            .map(|(&start, run)| start.max(range.start)..run.end.min(range.end))
            .collect();
        for piece in unpublished {
            self.cut(piece.start);
            self.cut(piece.end);
            let Some(run) = self.runs.get_mut(&piece.start) else {
                continue;
            };
            run.published = true;
            super::bits::shown_on(piece.clone());
            if let Some((&base, held)) = self.reservations.range(..=piece.start).next_back() {
                let inside = base..held.end;
                self.merge_around(piece.start, piece.end, &inside);
            }
        }
        Ok(())
    }

    fn map_as(
        &mut self,
        at: usize,
        len: usize,
        store: Store,
        offset: u64,
        access: Access,
        publish: bool,
    ) -> Result<(), Refused> {
        let range = pages(at, len)?;
        if range.start != at || range.len() != len || !(offset as usize).is_multiple_of(PAGE) {
            return Err(Refused::Asked);
        }
        let _parts = self.covering(&range)?;
        self.unpinned(&range, None)?;
        let before = self.over(range.clone());
        let stored = self.stored(store)?;
        if (offset as usize)
            .checked_add(len)
            .is_none_or(|end| end > stored.pages.bytes)
        {
            return Err(Refused::Asked);
        }
        let pieces = stored.pieces(at, len, offset)?;
        let mut done = 0;
        let mut refused = None;
        super::bits::gone(range.clone());
        if access == Access::None {
            let mapped = before
                .iter()
                .any(|row| row.state == State::Committed && row.access != Access::None);
            let held = dirty::replace(at, at + len, Self::faulted(&before), || {
                if mapped && hold_at(at, len, libc::MAP_FIXED) != at {
                    return Err(Refused::kernel());
                }
                Ok(())
            });
            if let Err(refused) = held {
                self.rebit(range);
                return Err(refused);
            }
            done = len;
        } else {
            dirty::replace_prefix(at, at + len, Self::faulted(&before), || {
                for piece in &pieces {
                    if let Err(kernel) = stored.reach(piece, access) {
                        refused = Some(kernel);
                        break;
                    }
                    done += piece.len;
                }
                at + done
            });
        }
        let shown = at..at + done;
        if done != 0 {
            let replaced: Vec<Row> = before
                .into_iter()
                .filter(|row| row.range.start < shown.end)
                .map(|row| Row {
                    range: row.range.start..row.range.end.min(shown.end),
                    ..row
                })
                .collect();
            Self::gone(&replaced);
            self.uncount(&replaced);
            self.stored_mut(store)?.count(offset, at, done, true);
            let run = Run {
                end: shown.end,
                state: State::Committed,
                access,
                source: Source::Store { store, offset },
                method: Method::Kernel,
                published: publish,
            };
            self.record(&shown, run)?;
        }
        if done != len {
            self.rebit(at + done..at + len);
        }
        refused.map_or(Ok(()), Err)
    }

    pub fn unmap(&mut self, at: usize, len: usize) -> Result<(), Refused> {
        let range = pages(at, len)?;
        self.covering(&range)?;
        self.unpinned(&range, None)?;
        let before = self.over(range.clone());
        let mapped = before.iter().any(|row| match row.source {
            Source::Nothing => false,
            Source::Store { .. } => row.access != Access::None,
            Source::Anonymous => true,
        });
        super::bits::gone(range.clone());
        let held = dirty::replace(range.start, range.end, Self::faulted(&before), || {
            if mapped && hold_at(range.start, range.len(), libc::MAP_FIXED) != range.start {
                return Err(Refused::kernel());
            }
            Ok(())
        });
        if let Err(refused) = held {
            self.rebit(range);
            return Err(refused);
        }
        Self::gone(&before);
        self.uncount(&before);
        self.record(&range, RESERVED)
    }

    pub(super) fn reprotect(
        &self,
        start: usize,
        run: &Run,
        access: Access,
        watch: Option<Faults>,
    ) -> Result<Method, Refused> {
        let len = run.end - start;
        let protected = || {
            dirty::protect(start, run.end, run.method, watch, access)
                .then_some(run.method)
                .ok_or_else(Refused::kernel)
        };
        let Source::Store { store, offset } = run.source else {
            return protected();
        };
        if run.access != Access::None && access != Access::None {
            return protected();
        }
        if access == Access::None {
            dirty::replace(start, run.end, run.method, || {
                if run.mapped() && hold_at(start, len, libc::MAP_FIXED) != start {
                    return Err(Refused::kernel());
                }
                Ok(())
            })?;
        } else {
            let stored = self.stored(store)?;
            let pieces = stored.pieces(start, len, offset)?;
            pieces.iter().try_for_each(|piece| stored.reach(piece, access))?;
        }
        let Some(watch) = watch else {
            return Ok(Method::Kernel);
        };
        let refused = dirty::committed(start, run.end, watch, access);
        Ok(if refused.is_empty() { Method::Kernel } else { Method::Faults })
    }
}

pub fn store(pages: Pages) -> Result<Store, Refused> {
    let mut pages = Some(pages);
    transact(|table| {
        pages
            .take()
            .map_or(Err(Refused::Asked), |pages| table.store(pages))
    })
}

pub fn ram(bytes: usize, window: bool) -> Result<Store, Refused> {
    let file = super::memfd(c"title memory", libc::MFD_CLOEXEC, bytes)
        .map_err(|error| Refused::Kernel(error.raw_os_error().unwrap_or(libc::EIO)))?;
    store(Pages {
        kind: Kind::Ram,
        fd: file.into_raw_fd(),
        ours: true,
        bytes,
        grain: bytes.next_power_of_two().max(PAGE),
        offsets: vec![Some(0)],
        whole: false,
        window,
    })
}

pub fn close(store: Store) -> Result<(), Refused> {
    transact(|table| table.close(store))
}

pub fn window(store: Store) -> Option<usize> {
    transact(|table| table.window(store))
}

pub fn showing(store: Store, offset: u64, len: usize) -> Result<Vec<Range<usize>>, Refused> {
    transact(|table| table.showing(store, offset, len))
}

pub fn shown_bytes(store: Store) -> Result<usize, Refused> {
    transact(|table| table.shown_bytes(store))
}

pub fn page_gone(store: Store, page: usize) -> Result<(), Refused> {
    transact(|table| table.page_gone(store, page))
}

pub fn page_back(store: Store, page: usize, offset: u64) -> Result<(), Refused> {
    transact(|table| table.page_back(store, page, offset))
}

pub fn map(
    at: usize,
    len: usize,
    store: Store,
    offset: u64,
    access: Access,
) -> Result<(), Refused> {
    transact(|table| table.map(at, len, store, offset, access))
}

pub fn map_unpublished(
    at: usize,
    len: usize,
    store: Store,
    offset: u64,
    access: Access,
) -> Result<(), Refused> {
    transact(|table| table.map_unpublished(at, len, store, offset, access))
}

pub fn publish(at: usize, len: usize) -> Result<(), Refused> {
    transact(|table| table.publish(at, len))
}

pub fn unmap(at: usize, len: usize) -> Result<(), Refused> {
    transact(|table| table.unmap(at, len))
}
