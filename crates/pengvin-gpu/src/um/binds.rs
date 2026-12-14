//! An entry says what an address range shows the card; later entries cut earlier overlapping ones, and all reach the driver as one `bind` that applies all or none.

use std::any::Any;
use std::collections::BTreeMap;
use pengvin_probe::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shadow {
    Follows,
    Zero,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Name {
    Pool(u64),
    Memory(u64),
}

impl Name {
    pub(crate) fn id(self) -> u64 {
        match self {
            Self::Pool(id) | Self::Memory(id) => id,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Nothing,
    Pages {
        name: Name,
        offset: u64,
        shadow: Shadow,
    },
}

impl Source {
    fn skip(self, by: u64) -> Self {
        match self {
            Source::Nothing => Source::Nothing,
            Source::Pages {
                name,
                offset,
                shadow,
            } => Source::Pages {
                name,
                offset: offset + by,
                shadow,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bind {
    pub at: u64,
    pub len: u64,
    pub source: Source,
}

impl Bind {
    pub(crate) fn end(&self) -> u64 {
        self.at + self.len
    }

    fn joins(&self, next: &Bind) -> bool {
        self.end() == next.at && self.source.skip(self.len) == next.source
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    Now,
    WithNextSubmit,
}

/// `VK_ERROR_DEVICE_LOST`.
const DEVICE_LOST: i32 = -4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BindFailed {
    pub entry: Bind,
    pub result: i32,
}

impl BindFailed {
    pub(crate) fn lost(&self) -> bool {
        self.result == DEVICE_LOST
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    Next,
    List(u64),
}

#[derive(Clone, Copy, Debug)]
struct Waiting {
    end: u64,
    source: Source,
    order: Order,
}

#[derive(Default)]
struct Entries(BTreeMap<u64, Waiting>);

impl Entries {
    fn put(&mut self, bind: Bind, order: Order) {
        self.cut(bind.at, bind.end());
        self.0.insert(
            bind.at,
            Waiting {
                end: bind.end(),
                source: bind.source,
                order,
            },
        );
    }

    fn put_under(&mut self, bind: Bind, order: Order) {
        let mut at = bind.at;
        let mut gaps = Vec::new();
        let before = self
            .0
            .range(..at)
            .next_back()
            .map(|(_, w)| w.end)
            .filter(|&end| end > at);
        if let Some(end) = before {
            at = end.min(bind.end());
        }
        for (&start, waiting) in self.0.range(at..bind.end()) {
            if start > at {
                gaps.push((at, start));
            }
            at = at.max(waiting.end);
        }
        if at < bind.end() {
            gaps.push((at, bind.end()));
        }
        for (from, to) in gaps {
            let source = bind.source.skip(from - bind.at);
            self.0.insert(
                from,
                Waiting {
                    end: to,
                    source,
                    order,
                },
            );
        }
    }

    fn cut(&mut self, at: u64, end: u64) {
        if let Some((&start, waiting)) = self.0.range_mut(..at).next_back()
            && waiting.end > at
        {
            let old_end = std::mem::replace(&mut waiting.end, at);
            if old_end > end {
                let tail = Waiting {
                    end: old_end,
                    source: waiting.source.skip(end - start),
                    order: waiting.order,
                };
                self.0.insert(end, tail);
            }
        }
        let inside: Vec<u64> = self.0.range(at..end).map(|(&start, _)| start).collect();
        for start in inside {
            let waiting = self.0.remove(&start).expect("an entry found a moment ago");
            if waiting.end > end {
                let tail = Waiting {
                    end: waiting.end,
                    source: waiting.source.skip(end - start),
                    order: waiting.order,
                };
                self.0.insert(end, tail);
            }
        }
    }

    fn take(&mut self, at: u64, end: u64, which: impl Fn(Order) -> bool) -> Vec<(Bind, Order)> {
        let first = self
            .0
            .range(..at)
            .next_back()
            .filter(|(_, w)| w.end > at)
            .map(|(&start, _)| start);
        let starts: Vec<u64> = first
            .into_iter()
            .chain(self.0.range(at..end).map(|(&start, _)| start))
            .filter(|start| which(self.0[start].order))
            .collect();
        starts
            .into_iter()
            .map(|start| {
                let w = self.0.remove(&start).expect("an entry found a moment ago");
                (
                    Bind {
                        at: start,
                        len: w.end - start,
                        source: w.source,
                    },
                    w.order,
                )
            })
            .collect()
    }

    fn over(&self, at: u64, end: u64) -> impl Iterator<Item = (Bind, Order)> + '_ {
        let first = self.0.range(..at).next_back().filter(|(_, w)| w.end > at);
        first
            .into_iter()
            .chain(self.0.range(at..end))
            .map(|(&start, w)| {
                (
                    Bind {
                        at: start,
                        len: w.end - start,
                        source: w.source,
                    },
                    w.order,
                )
            })
    }

    fn has(&self, order: Order) -> bool {
        self.0.values().any(|w| w.order == order)
    }
}

fn joined(binds: impl IntoIterator<Item = Bind>) -> Vec<Bind> {
    let mut out: Vec<Bind> = Vec::new();
    for bind in binds {
        match out.last_mut() {
            Some(last) if last.joins(&bind) => last.len += bind.len,
            _ => out.push(bind),
        }
    }
    out
}

#[derive(Default)]
struct Queue {
    entries: Entries,
    in_flight: Vec<(Bind, Order)>,
    kept: Vec<(Order, Box<dyn Any + Send>)>,
}

/// The card's part of a range is decided under one lock: `applied` runs under the same lock the entries leave under.
pub(crate) struct Pending {
    queue: Mutex<Option<Queue>>,
    waiting: AtomicUsize,
    flushing: Mutex<()>,
    told: AtomicU64,
    #[cfg(test)]
    contended: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl Pending {
    pub(crate) const fn new() -> Self {
        Self {
            queue: Mutex::new(None),
            waiting: AtomicUsize::new(0),
            flushing: Mutex::new(()),
            told: AtomicU64::new(0),
            #[cfg(test)]
            contended: Mutex::new(None),
        }
    }

    fn queue(&self) -> pengvin_probe::MutexGuard<'_, Option<Queue>> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn count(&self, queue: &Queue) {
        let n = queue.entries.0.len() + queue.in_flight.len() + queue.kept.len();
        self.waiting.store(n, Ordering::Release);
    }

    pub(crate) fn stage(&self, bind: Bind, order: Order, kept: Option<Box<dyn Any + Send>>) {
        let mut queue = self.queue();
        let queue = queue.get_or_insert_with(Queue::default);
        if bind.len != 0 {
            queue.entries.put(bind, order);
        }
        if let Some(kept) = kept {
            queue.kept.push((order, kept));
        }
        self.count(queue);
    }

    pub(crate) fn keep(&self, order: Order, things: Box<dyn Any + Send>) {
        self.stage(
            Bind {
                at: 0,
                len: 0,
                source: Source::Nothing,
            },
            order,
            Some(things),
        );
    }

    pub(crate) fn requeue(&self, from: Order, to: Order) {
        let mut queue = self.queue();
        let Some(queue) = queue.as_mut() else {
            return;
        };
        for waiting in queue.entries.0.values_mut().filter(|w| w.order == from) {
            waiting.order = to;
        }
        for (order, _) in queue.kept.iter_mut().filter(|(order, _)| *order == from) {
            *order = to;
        }
    }

        /// The count of `bind`s applied when no entry waits; read under the lock the entries leave under.
    pub(crate) fn settled(&self) -> Option<u64> {
        let queue = self.queue();
        let idle = queue.as_ref().is_none_or(|q| q.entries.0.is_empty() && q.in_flight.is_empty());
        idle.then(|| self.told.load(Ordering::Acquire))
    }

    pub(crate) fn len(&self) -> usize {
        self.waiting.load(Ordering::Acquire)
    }

    pub(crate) fn busy(&self) -> bool {
        self.waiting.load(Ordering::Acquire) != 0
    }

    pub(crate) fn will_show(&self, at: u64, end: u64, bound: impl Fn(u64, u64) -> bool) -> bool {
        if !self.busy() {
            return bound(at, end);
        }
        let queue = self.queue();
        let Some(queue) = queue.as_ref() else {
            return bound(at, end);
        };
        let flying = queue
            .in_flight
            .iter()
            .copied()
            .filter(|(b, _)| b.at < end && b.end() > at);
        let over: Vec<(Bind, Order)> = queue.entries.over(at, end).chain(flying).collect();
        let mut gaps = vec![(at, end)];
        for (bind, _) in over {
            let mut left = Vec::new();
            for (a, b) in gaps {
                if bind.end() <= a || bind.at >= b {
                    left.push((a, b));
                    continue;
                }
                if bind.source == Source::Nothing {
                    return false;
                }
                if a < bind.at {
                    left.push((a, bind.at));
                }
                if bind.end() < b {
                    left.push((bind.end(), b));
                }
            }
            gaps = left;
        }
        gaps.into_iter().all(|(a, b)| bound(a, b))
    }

    pub(crate) fn flush(
        &self,
        over: Option<(u64, u64)>,
        which: impl Fn(Order) -> bool,
        effect: Effect,
        bind: impl FnOnce(&[Bind], Effect) -> Result<(), (usize, i32)>,
        applied: impl FnOnce(&[Bind]),
    ) -> Result<usize, BindFailed> {
        if !self.busy() {
            return Ok(0);
        }
        #[cfg(test)]
        if matches!(self.flushing.try_lock(), Err(std::sync::TryLockError::WouldBlock))
            && let Some(tell) = self.contended.lock().unwrap().take()
        {
            let _ = tell.send(());
        }
        let flushing = self.flushing.lock().unwrap_or_else(|e| e.into_inner());
        let (at, end) = over.unwrap_or((0, u64::MAX));
        let taken = {
            let mut queue = self.queue();
            let Some(queue) = queue.as_mut() else {
                return Ok(0);
            };
            let taken = queue.entries.take(at, end, &which);
            queue.in_flight.clone_from(&taken);
            self.count(queue);
            taken
        };
        let batch = joined(taken.iter().map(|&(bind, _)| bind));
        let done = if batch.is_empty() {
            Ok(())
        } else {
            bind(&batch, effect)
        };
        let gone = {
            let mut queue = self.queue();
            let queue = queue.get_or_insert_with(Queue::default);
            queue.in_flight.clear();
            let mut gone = Vec::new();
            match done {
                Ok(()) => {
                    if !batch.is_empty() {
                        applied(&batch);
                        self.told.fetch_add(1, Ordering::Release);
                    }
                    let (go, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut queue.kept)
                        .into_iter()
                        .partition(|&(order, _)| which(order) && !queue.entries.has(order));
                    queue.kept = stay;
                    gone = go;
                }
                Err(_) => {
                    for &(bind, order) in &taken {
                        queue.entries.put_under(bind, order);
                    }
                }
            }
            self.count(queue);
            gone
        };
        drop(flushing);
        // After the locks: dropping a pool may ask whether entries wait.
        drop(gone);
        match done {
            Ok(()) => Ok(batch.len()),
            Err((index, result)) => {
                let entry = batch.get(index).copied().unwrap_or(batch[0]);
                Err(BindFailed { entry, result })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    const P: u64 = 0x1_0000;

    fn pages(pages: u64, at: u64, len: u64, offset: u64) -> Bind {
        Bind {
            at,
            len,
            source: Source::Pages {
                name: Name::Pool(pages),
                offset,
                shadow: Shadow::Follows,
            },
        }
    }

    fn nothing(at: u64, len: u64) -> Bind {
        Bind {
            at,
            len,
            source: Source::Nothing,
        }
    }

    fn flush_all(pending: &Pending) -> Vec<Bind> {
        let mut seen = Vec::new();
        pending
            .flush(
                None,
                |order| order == Order::Next,
                Effect::Now,
                |batch, _| {
                    seen.extend_from_slice(batch);
                    Ok(())
                },
                |_| {},
            )
            .expect("the driver takes the batch");
        seen
    }

    #[test]
    fn a_later_entry_cuts_an_earlier_one_where_they_overlap() {
        let pending = Pending::new();
        pending.stage(pages(1, 0, 4 * P, 0), Order::Next, None);
        pending.stage(nothing(P, P), Order::Next, None);
        pending.stage(pages(2, 3 * P, 2 * P, 8 * P), Order::Next, None);
        assert_eq!(
            flush_all(&pending),
            vec![
                pages(1, 0, P, 0),
                nothing(P, P),
                pages(1, 2 * P, P, 2 * P),
                pages(2, 3 * P, 2 * P, 8 * P)
            ]
        );
        assert!(!pending.busy());
    }

    #[test]
    fn neighbours_with_the_same_pages_reach_the_driver_as_one_entry() {
        let pending = Pending::new();
        pending.stage(pages(1, 2 * P, P, 2 * P), Order::Next, None);
        pending.stage(pages(1, 0, 2 * P, 0), Order::Next, None);
        pending.stage(pages(1, 3 * P, P, 9 * P), Order::Next, None);
        assert_eq!(
            flush_all(&pending),
            vec![pages(1, 0, 3 * P, 0), pages(1, 3 * P, P, 9 * P)]
        );
    }

    #[test]
    fn the_batch_shows_each_page_what_its_last_entry_said() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..200 {
            let pending = Pending::new();
            let mut model: [Option<Source>; 64] = [None; 64];
            for _ in 0..12 {
                let at = next(64);
                let len = 1 + next(64 - at);
                let bind = if next(3) == 0 {
                    nothing(at * P, len * P)
                } else {
                    pages(1 + next(3), at * P, len * P, next(16) * P)
                };
                pending.stage(bind, Order::Next, None);
                for page in at..at + len {
                    model[page as usize] = Some(bind.source.skip((page - at) * P));
                }
            }
            let mut seen: [Option<Source>; 64] = [None; 64];
            let batch = flush_all(&pending);
            for pair in batch.windows(2) {
                assert!(pair[0].end() <= pair[1].at, "entries overlap: {pair:?}");
            }
            for bind in batch {
                for page in bind.at / P..bind.end() / P {
                    seen[page as usize] = Some(bind.source.skip(page * P - bind.at));
                }
            }
            assert_eq!(seen, model);
        }
    }

    #[test]
    fn a_failed_bind_changes_nothing_and_names_the_entry() {
        let pending = Pending::new();
        let first = [
            pages(1, 0, P, 0),
            nothing(4 * P, P),
            pages(2, 8 * P, 2 * P, 0),
        ];
        for bind in first {
            pending.stage(bind, Order::Next, None);
        }
        let mut applied = false;
        let failed = pending.flush(
            None,
            |_| true,
            Effect::Now,
            |_, _| Err((1, -2)),
            |_| applied = true,
        );
        assert_eq!(
            failed,
            Err(BindFailed {
                entry: nothing(4 * P, P),
                result: -2
            })
        );
        assert!(!applied, "nothing is marked bound after a failed bind");
        assert!(!failed.unwrap_err().lost());
        assert_eq!(
            flush_all(&pending),
            first.to_vec(),
            "the same entries wait again"
        );
    }

    #[test]
    fn an_entry_staged_while_a_bind_fails_wins_over_the_failed_one() {
        let pending = Pending::new();
        pending.stage(pages(1, 0, 4 * P, 0), Order::Next, None);
        let failed = pending.flush(
            None,
            |_| true,
            Effect::Now,
            |_, _| {
                pending.stage(nothing(P, 2 * P), Order::Next, None);
                Err((0, DEVICE_LOST))
            },
            |_| {},
        );
        assert!(failed.unwrap_err().lost());
        assert_eq!(
            flush_all(&pending),
            vec![
                pages(1, 0, P, 0),
                nothing(P, 2 * P),
                pages(1, 3 * P, P, 3 * P)
            ]
        );
    }

    #[test]
    fn a_reach_binds_what_waits_over_its_range_and_only_that() {
        let pending = Pending::new();
        static BOUND: AtomicU64 = AtomicU64::new(0);
        pending.stage(pages(1, 0, P, 0), Order::Next, None);
        pending.stage(pages(1, 8 * P, P, P), Order::Next, None);
        let mut batch = Vec::new();
        let bound = pending.flush(
            Some((0, P)),
            |order| order == Order::Next,
            Effect::Now,
            |b, _| {
                batch.extend_from_slice(b);
                Ok(())
            },
            |b| {
                for bind in b {
                    BOUND.fetch_or(1 << (bind.at / P), Ordering::Release);
                }
            },
        );
        assert_eq!(bound, Ok(1));
        assert_eq!(batch, vec![pages(1, 0, P, 0)]);
        assert_eq!(BOUND.load(Ordering::Acquire), 1);
        assert!(
            pending.busy(),
            "the entry at 8 pages still waits for the next queue point"
        );
        assert_eq!(flush_all(&pending), vec![pages(1, 8 * P, P, P)]);
    }

    #[test]
    fn an_in_order_list_keeps_its_entries_from_the_next_queue_point() {
        let pending = Pending::new();
        pending.stage(pages(1, 0, P, 0), Order::List(7), None);
        pending.stage(pages(2, 4 * P, P, 0), Order::Next, None);
        assert_eq!(flush_all(&pending), vec![pages(2, 4 * P, P, 0)]);
        let mut seen = Vec::new();
        let listed = pending.flush(
            None,
            |order| order == Order::List(7),
            Effect::Now,
            |b, _| {
                seen.extend_from_slice(b);
                Ok(())
            },
            |_| {},
        );
        assert_eq!((listed, seen), (Ok(1), vec![pages(1, 0, P, 0)]));
    }

    #[test]
    fn what_backed_replaced_pages_goes_only_when_their_entries_are_bound() {
        let pending = Pending::new();
        let pool = Arc::new(());
        pending.stage(
            nothing(0, P),
            Order::Next,
            Some(Box::new(Arc::clone(&pool))),
        );
        let _ = pending.flush(None, |_| true, Effect::Now, |_, _| Err((0, -2)), |_| {});
        assert_eq!(
            Arc::strong_count(&pool),
            2,
            "kept while the entry waits again"
        );
        flush_all(&pending);
        assert_eq!(Arc::strong_count(&pool), 1);
    }

    #[test]
    fn what_the_card_will_show_is_the_waiting_entry_where_there_is_one() {
        let pending = Pending::new();
        let bound_everywhere = |_: u64, _: u64| true;
        let bound_nowhere = |_: u64, _: u64| false;
        assert!(pending.will_show(0, 4 * P, bound_everywhere));
        pending.stage(pages(1, 0, 2 * P, 0), Order::Next, None);
        assert!(
            pending.will_show(0, 2 * P, bound_nowhere),
            "a waiting map shows its pages"
        );
        assert!(
            !pending.will_show(0, 3 * P, bound_nowhere),
            "the page past it is the last bind's"
        );
        pending.stage(nothing(P, P), Order::Next, None);
        assert!(
            !pending.will_show(0, 2 * P, bound_everywhere),
            "a waiting unmap shows nothing"
        );
        let during = pending.flush(
            None,
            |_| true,
            Effect::Now,
            |_, _| {
                assert!(pending.will_show(0, P, bound_nowhere));
                assert!(!pending.will_show(P, 2 * P, bound_everywhere));
                Ok(())
            },
            |_| {},
        );
        assert_eq!(during, Ok(2));
        assert!(!pending.busy());
    }

    #[test]
    fn a_second_flush_waits_for_the_bind_in_flight_and_binds_nothing_again() {
        use std::sync::atomic::AtomicBool;
        use std::sync::mpsc;
        let pending = Pending::new();
        let pool = Arc::new(());
        pending.stage(pages(1, 0, P, 0), Order::Next, Some(Box::new(Arc::clone(&pool))));
        let bound = AtomicBool::new(false);
        let gate = Mutex::new(());
        let (entered, in_bind) = mpsc::channel();
        let (waiting_or_done, second_arrived) = mpsc::channel();
        std::thread::scope(|scope| {
            let held = gate.lock().unwrap();
            let first = scope.spawn(|| {
                pending.flush(
                    None,
                    |_| true,
                    Effect::Now,
                    |_, _| {
                        entered.send(()).unwrap();
                        drop(gate.lock());
                        assert_eq!(Arc::strong_count(&pool), 2, "kept while the driver is told");
                        bound.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                    |_| {},
                )
            });
            in_bind.recv().unwrap();
            assert!(pending.busy(), "an entry being bound still counts as waiting");
            *pending.contended.lock().unwrap() = Some(waiting_or_done.clone());
            let second = scope.spawn(|| {
                let again = pending.flush(
                    None,
                    |_| true,
                    Effect::Now,
                    |_, _| panic!("the entry is bound once"),
                    |_| {},
                );
                let after_first = bound.load(Ordering::SeqCst);
                let _ = waiting_or_done.send(());
                assert!(after_first, "answered while the first bind was in flight");
                again
            });
            second_arrived.recv().unwrap();
            drop(held);
            assert_eq!(first.join().unwrap(), Ok(1));
            assert_eq!(second.join().unwrap(), Ok(0));
        });
        assert_eq!(Arc::strong_count(&pool), 1);
        assert!(!pending.busy());
    }

    #[test]
    fn a_thing_kept_without_an_entry_goes_at_the_next_flush_of_its_order() {
        let pending = Pending::new();
        let pool = Arc::new(());
        pending.keep(Order::Next, Box::new(Arc::clone(&pool)));
        assert!(pending.busy());
        let _ = pending.flush(
            None,
            |order| order == Order::List(1),
            Effect::Now,
            |_, _| Ok(()),
            |_| {},
        );
        assert_eq!(
            Arc::strong_count(&pool),
            2,
            "another order's flush leaves it"
        );
        flush_all(&pending);
        assert_eq!(Arc::strong_count(&pool), 1);
        assert!(!pending.busy());
    }

    #[test]
    fn a_list_whose_flush_failed_waits_for_the_next_queue_point() {
        let pending = Pending::new();
        let pool = Arc::new(());
        pending.stage(
            pages(1, 0, P, 0),
            Order::List(3),
            Some(Box::new(Arc::clone(&pool))),
        );
        let failed = pending.flush(
            None,
            |o| o == Order::List(3),
            Effect::Now,
            |_, _| Err((0, -2)),
            |_| {},
        );
        assert!(failed.is_err());
        pending.requeue(Order::List(3), Order::Next);
        assert_eq!(flush_all(&pending), vec![pages(1, 0, P, 0)]);
        assert_eq!(Arc::strong_count(&pool), 1);
        assert_eq!(pending.len(), 0);
    }
}
