//! Each object is one 32-bit word whose change can end a wait (an event set, a semaphore's
//! count, a mutex's owner), so [`wait`] sleeps on all of their words at once with `futex_waitv`.
//! A state change wakes as many sleepers of the word as can take (one for an auto-reset event,
//! `n` for `n` semaphore units, every one for a manual-reset event). No wait allocates.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use crate::clock;
use crate::futex;

mod standing;
pub use standing::{lost, standing};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    No,
    Yes,
    /// A mutex its owner ended without releasing: taken, and the owner's state may be half done.
    Abandoned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Other,
    AutoEvent,
    ManualEvent,
    Semaphore,
    Mutex,
}

impl Kind {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::AutoEvent,
            2 => Self::ManualEvent,
            3 => Self::Semaphore,
            4 => Self::Mutex,
            _ => Self::Other,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Other => "object",
            Self::AutoEvent => "auto-reset event",
            Self::ManualEvent => "manual-reset event",
            Self::Semaphore => "semaphore",
            Self::Mutex => "mutex",
        }
    }
}

pub trait Waitable: Sync {
    fn word(&self) -> &AtomicU32;
    fn kind(&self) -> Kind {
        Kind::Other
    }
    /// Takes what a satisfied wait takes (an auto-reset event's signal, a semaphore unit, a
    /// mutex's ownership), or says it cannot now.
    fn take(&self) -> Taken;
    fn ready(&self) -> bool {
        self.ready_at(self.word().load(Ordering::Acquire))
    }
    /// Whether the object can be taken whenever its word holds `word`. A wait never sleeps on such
    /// a value: the change that made it may have woken nobody, as nobody slept yet. False for a
    /// word that only counts changes.
    fn ready_at(&self, word: u32) -> bool {
        let _ = word;
        false
    }
    /// Gives back what a [`Self::take`] that said `taken` took: a wait on all of several objects
    /// that could not take every one.
    fn untake(&self, taken: Taken) {
        let _ = taken;
    }
    fn by(&self) -> u32 {
        0
    }
}

/// An event, set or not. A manual-reset one stays set until [`Event::reset`] and its set wakes
/// every waiter; an auto-reset one is reset by the one wait it ends, and its set wakes one.
#[derive(Debug)]
pub struct Event {
    set: AtomicU32,
    manual: bool,
    by: pengvin_probe::By,
}

impl Event {
    pub const fn new(manual: bool, set: bool) -> Self {
        Self {
            set: AtomicU32::new(set as u32),
            manual,
            by: pengvin_probe::By::new(),
        }
    }

    pub fn set(&self) {
        self.by.note();
        if self.set.swap(1, Ordering::Release) == 0 {
            futex::wake(&self.set, if self.manual { u32::MAX } else { 1 });
        }
    }

    pub fn reset(&self) {
        self.set.store(0, Ordering::Release);
    }

    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::Acquire) != 0
    }

    pub fn is_manual_reset(&self) -> bool {
        self.manual
    }

    pub fn wait(&self, timeout: Option<Duration>) -> bool {
        wait_any(&[self], timeout).is_some()
    }
}

impl Waitable for Event {
    fn word(&self) -> &AtomicU32 {
        &self.set
    }

    fn kind(&self) -> Kind {
        if self.manual {
            Kind::ManualEvent
        } else {
            Kind::AutoEvent
        }
    }

    fn take(&self) -> Taken {
        let took = if self.manual {
            self.is_set()
        } else {
            self.set
                .compare_exchange(1, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        };
        if took { Taken::Yes } else { Taken::No }
    }

    fn ready_at(&self, word: u32) -> bool {
        word != 0
    }

    fn untake(&self, _: Taken) {
        if !self.manual {
            self.set();
        }
    }

    fn by(&self) -> u32 {
        self.by.get()
    }
}

/// A count of units, at most `max`. A release of `n` units wakes `n` waiters.
#[derive(Debug)]
pub struct Semaphore {
    count: AtomicU32,
    max: u32,
    by: pengvin_probe::By,
    #[cfg(test)]
    woken: AtomicU32,
}

impl Semaphore {
    pub const fn new(count: u32, max: u32) -> Self {
        Self {
            count: AtomicU32::new(count),
            max,
            by: pengvin_probe::By::new(),
            #[cfg(test)]
            woken: AtomicU32::new(0),
        }
    }

    /// Adds `n` units and returns the count before, or `None` (and adds nothing) when that would
    /// pass the maximum.
    pub fn release(&self, n: u32) -> Option<u32> {
        let before = self
            .count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |c| {
                c.checked_add(n).filter(|&after| after <= self.max)
            })
            .ok()?;
        if n > 0 {
            self.by.note();
            let _woken = futex::wake(&self.count, n);
            #[cfg(test)]
            self.woken.store(_woken, Ordering::Release);
        }
        Some(before)
    }

    pub fn count(&self) -> u32 {
        self.count.load(Ordering::Acquire)
    }

    pub fn acquire(&self, timeout: Option<Duration>) -> bool {
        wait_any(&[self], timeout).is_some()
    }
}

impl Waitable for Semaphore {
    fn word(&self) -> &AtomicU32 {
        &self.count
    }

    fn kind(&self) -> Kind {
        Kind::Semaphore
    }

    fn take(&self) -> Taken {
        let took = self
            .count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |c| c.checked_sub(1))
            .is_ok();
        if took { Taken::Yes } else { Taken::No }
    }

    fn ready_at(&self, word: u32) -> bool {
        word != 0
    }

    /// Never past the maximum: a release between the take and the give-back may have filled it,
    /// where Windows, which takes at once, would have refused that release.
    fn untake(&self, _: Taken) {
        let max = self.max;
        let _ = self
            .count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |c| {
                (c < max).then_some(c + 1)
            });
        futex::wake(&self.count, 1);
    }

    fn by(&self) -> u32 {
        self.by.get()
    }
}

pub fn thread_id() -> u32 {
    thread_local! {
        static TID: Cell<u32> = const { Cell::new(0) };
    }
    TID.with(|tid| {
        if tid.get() == 0 {
            tid.set(crate::thread::tid());
        }
        tid.get()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotOwner;

/// A mutex owned by one thread at a time, which may take it again (each take is released once).
/// Its word is the owner's [`thread_id`], 0 when free. A thread that ends owning it leaves it
/// [`Mutex::abandon`]ed: the next take says so.
#[derive(Debug)]
pub struct Mutex {
    owner: AtomicU32,
    recursion: AtomicU32,
    abandoned: AtomicBool,
}

impl Mutex {
    pub fn new(owned: bool) -> Self {
        Self {
            owner: AtomicU32::new(if owned { thread_id() } else { 0 }),
            recursion: AtomicU32::new(owned as u32),
            abandoned: AtomicBool::new(false),
        }
    }

    pub fn owner(&self) -> u32 {
        self.owner.load(Ordering::Acquire)
    }

    /// Releases one take of the calling thread's; the last frees the mutex and wakes one waiter.
    /// True when it is free now.
    pub fn release(&self) -> Result<bool, NotOwner> {
        if self.owner() != thread_id() {
            return Err(NotOwner);
        }
        if self.recursion.fetch_sub(1, Ordering::AcqRel) > 1 {
            return Ok(false);
        }
        self.owner.store(0, Ordering::Release);
        futex::wake(&self.owner, 1);
        Ok(true)
    }

    /// Frees the mutex if thread `tid` owns it, marked abandoned, and wakes one waiter: what a
    /// thread's end does to the mutexes it still owns. True when it did.
    pub fn abandon(&self, tid: u32) -> bool {
        if self.owner() != tid {
            return false;
        }
        self.recursion.store(0, Ordering::Release);
        self.abandoned.store(true, Ordering::Release);
        self.owner.store(0, Ordering::Release);
        futex::wake(&self.owner, 1);
        true
    }
}

impl Waitable for Mutex {
    fn word(&self) -> &AtomicU32 {
        &self.owner
    }

    fn kind(&self) -> Kind {
        Kind::Mutex
    }

    fn take(&self) -> Taken {
        let me = thread_id();
        if self.owner() == me {
            self.recursion.fetch_add(1, Ordering::AcqRel);
            return Taken::Yes;
        }
        if self
            .owner
            .compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Taken::No;
        }
        self.recursion.store(1, Ordering::Release);
        if self.abandoned.swap(false, Ordering::AcqRel) {
            Taken::Abandoned
        } else {
            Taken::Yes
        }
    }

    fn ready_at(&self, word: u32) -> bool {
        word == 0 || word == thread_id()
    }

    /// A take that said [`Taken::Abandoned`] is given back abandoned, so the next owner is told.
    fn untake(&self, taken: Taken) {
        if taken == Taken::Abandoned {
            self.abandoned.store(true, Ordering::Release);
        }
        let _ = self.release();
    }
}

/// The most words one [`wait`] sleeps on: `futex_waitv`'s limit.
pub const MAX_OBJECTS: usize = futex::MAX_WORDS;

/// Whether this kernel can run [`wait`] on several words: it needs `futex_waitv`, Linux 5.16.
pub fn supported() -> Result<(), String> {
    if futex::has_waitv() {
        return Ok(());
    }
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map_or_else(|_| "unknown".to_owned(), |release| release.trim().to_owned());
    Err(format!(
        "Linux 5.16 or later is needed for futex_waitv, which waits on several objects at once; this kernel is {release}"
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// A wait on any: the first object in order that could be taken, taken.
    Object {
        index: usize,
        abandoned: bool,
    },
    /// A wait on all: every object taken at once; `abandoned` when a mutex among them was.
    All {
        abandoned: bool,
    },
    /// The `alert` object could be taken before the objects were (it is not taken).
    Alert,
    TimedOut,
}

/// Waits until one of `objects` can be taken (or, with `all`, every one of them), takes it (them)
/// and says which; or until `alert` is ready, which it does not take (an alertable wait's queue);
/// or until `timeout` passes (at once for a zero timeout). The objects are looked at before
/// `alert`, so a ready object wins. At most [`MAX_OBJECTS`] words in all; nothing is allocated.
///
/// A wait on all takes the objects one by one and gives back what it took when one cannot be
/// taken: another wait can see one of them taken for that moment, where Windows takes them at
/// once.
///
/// A set or a release wakes as many sleepers as can take, so a sleeper woken for one object that
/// ends on another, or not at all, or sleeps again, passes the wake on to the objects it leaves
/// takeable.
///
/// A wait never sleeps on a word whose value means its object can be taken
/// ([`Waitable::ready_at`]): a take that failed on such a value saw it change, so a wait on any
/// looks again, and a wait on all sleeps on the objects that stop it, not on those it could take.
///
/// A sleeping wait is in [`standing`]'s table. It looks every [`standing::LOOK`] whether what it
/// waits for is ready, which only a lost wake leaves so, counts it in [`lost`], and sleeps on with
/// the values it read: a net, see `standing::LOOK`.
///
/// # Panics
/// On more than one word, on a kernel without `futex_waitv`, which [`supported`] refuses at
/// start; and on no objects or more than [`MAX_OBJECTS`] words.
pub fn wait(
    objects: &[&dyn Waitable],
    all: bool,
    alert: Option<&dyn Waitable>,
    timeout: Option<Duration>,
) -> Ended {
    wait_named(objects, &[], all, alert, timeout)
}

fn waiting(objects: &[&dyn Waitable], names: &[u64]) -> pengvin_probe::Waiting {
    use pengvin_probe::Wait;
    let first = objects[0];
    let (kind, holder) = match first.kind() {
        Kind::Mutex => (Wait::TitleMutex, first.word().load(Ordering::Relaxed)),
        Kind::AutoEvent | Kind::ManualEvent => (Wait::TitleEvent, 0),
        Kind::Semaphore => (Wait::TitleSemaphore, 0),
        Kind::Other => (Wait::Object, 0),
    };
    pengvin_probe::waiting(kind, holder, names.first().copied().unwrap_or(0) as usize)
}

pub fn wait_named(
    objects: &[&dyn Waitable],
    names: &[u64],
    all: bool,
    alert: Option<&dyn Waitable>,
    timeout: Option<Duration>,
) -> Ended {
    let words = objects.len() + usize::from(alert.is_some());
    assert!(
        !objects.is_empty() && words <= MAX_OBJECTS,
        "a wait on {words} words"
    );
    if words == 1 {
        return wait_on::<1>(objects, names, all, None, timeout);
    }
    static WAITV: OnceLock<bool> = OnceLock::new();
    assert!(
        *WAITV.get_or_init(futex::has_waitv),
        "{}",
        supported().err().unwrap_or_default()
    );
    wait_on::<MAX_OBJECTS>(objects, names, all, alert, timeout)
}

fn wait_on<const N: usize>(
    objects: &[&dyn Waitable],
    names: &[u64],
    all: bool,
    alert: Option<&dyn Waitable>,
    timeout: Option<Duration>,
) -> Ended {
    let words = objects.len() + usize::from(alert.is_some());
    let word = |i: usize| {
        if i < objects.len() {
            objects[i].word()
        } else {
            alert.map_or(objects[0].word(), |a| a.word())
        }
    };
    let deadline = timeout.map(|t| clock::monotonic().saturating_add(t));
    let mut seen = [0u32; N];
    let mut on = [0usize; N];
    let mut slept = false;
    let mut asleep = None;
    let mut probed: Option<pengvin_probe::Waiting> = None;
    loop {
        for (i, value) in seen[..words].iter_mut().enumerate() {
            *value = word(i).load(Ordering::Acquire);
        }
        let ended = if all {
            take_all(objects)
        } else {
            take_first(objects)
        };
        if let Some(ended) = ended {
            if slept {
                pass_on(
                    objects,
                    alert,
                    matches!(ended, Ended::Object { .. } | Ended::All { .. }).then_some(ended),
                );
            }
            if let (Some(probed), Ended::Object { index, .. }) = (probed.as_mut(), ended) {
                probed.by(objects[index].by());
            }
            return ended;
        }
        if alert.is_some_and(|a| a.ready()) {
            if slept {
                pass_on(objects, alert, None);
            }
            return Ended::Alert;
        }
        if deadline.is_some_and(|d| clock::monotonic() >= d) {
            if slept {
                pass_on(objects, alert, None);
            }
            return Ended::TimedOut;
        }
        if slept {
            // The wake may have been an object's this wait leaves for now: a wait on all that
            // cannot take every one.
            pass_on(objects, alert, None);
        }
        // The words to sleep on: an object's word only while its value means it cannot be taken.
        let mut sleeping = 0;
        let mut look_again = false;
        for (i, object) in objects.iter().enumerate() {
            if object.ready_at(seen[i]) {
                // A wait on any could have taken it, so it changed since the read; a wait on all
                // is not stopped by it.
                look_again |= !all;
            } else {
                on[sleeping] = i;
                sleeping += 1;
            }
        }
        if look_again || sleeping == 0 {
            std::thread::yield_now();
            continue;
        }
        if alert.is_some() {
            on[sleeping] = objects.len();
            sleeping += 1;
        }
        let mut entered = None;
        let asleep = asleep.get_or_insert_with(|| {
            let now = clock::monotonic();
            entered = Some(now);
            standing::enter(objects, names, all, alert.is_some(), now)
        });
        if pengvin_probe::ON {
            probed.get_or_insert_with(|| waiting(objects, names));
        }
        loop {
            let look = entered
                .take()
                .unwrap_or_else(clock::monotonic)
                .saturating_add(standing::LOOK);
            let until = deadline.map_or(look, |d| d.min(look));
            let woke = if sleeping == 1 {
                futex::wait(word(on[0]), seen[on[0]], clock::Deadline::Monotonic(until))
            } else {
                futex::wait_any(sleeping, |k| (word(on[k]), seen[on[k]]), Some(&clock::timespec(until)))
            };
            if woke != futex::Woke::TimedOut || deadline.is_some_and(|d| until >= d) {
                break;
            }
            // A sleep of LOOK with no wake: is what it waits for ready all the same? Another
            // sleeper woken for it may not have taken it yet, so it is counted only if it stays
            // ready, its word unchanged, through a grace slept on the words as they are now.
            let ready = || {
                (if all {
                    objects.iter().all(|o| o.ready())
                } else {
                    objects.iter().any(|o| o.ready())
                }) || alert.is_some_and(|a| a.ready())
            };
            if ready() {
                let mut now = [0u32; N];
                for (k, value) in now[..sleeping].iter_mut().enumerate() {
                    *value = word(on[k]).load(Ordering::Acquire);
                }
                #[cfg(test)]
                standing::in_grace();
                let grace = clock::monotonic().saturating_add(standing::GRACE);
                let grace = deadline.map_or(grace, |d| d.min(grace));
                if sleeping == 1 {
                    futex::wait(word(on[0]), now[0], clock::Deadline::Monotonic(grace));
                } else {
                    futex::wait_any(sleeping, |k| (word(on[k]), now[k]), Some(&clock::timespec(grace)));
                }
                let unchanged =
                    (0..sleeping).all(|k| word(on[k]).load(Ordering::Acquire) == now[k]);
                if unchanged && ready() {
                    asleep.ready_while_asleep();
                }
            }
        }
        slept = true;
    }
}

fn take_first(objects: &[&dyn Waitable]) -> Option<Ended> {
    objects
        .iter()
        .enumerate()
        .find_map(|(index, o)| match o.take() {
            Taken::No => None,
            Taken::Yes => Some(Ended::Object {
                index,
                abandoned: false,
            }),
            Taken::Abandoned => Some(Ended::Object {
                index,
                abandoned: true,
            }),
        })
}

fn take_all(objects: &[&dyn Waitable]) -> Option<Ended> {
    if !objects.iter().all(|o| o.ready()) {
        return None;
    }
    let mut took = [Taken::No; MAX_OBJECTS];
    for (i, o) in objects.iter().enumerate() {
        took[i] = o.take();
        if took[i] == Taken::No {
            for (taken, &how) in objects[..i].iter().zip(&took[..i]).rev() {
                taken.untake(how);
            }
            return None;
        }
    }
    Some(Ended::All {
        abandoned: took[..objects.len()].contains(&Taken::Abandoned),
    })
}

/// Waits until one of `objects` can be taken, takes the first of them in order and returns its
/// index; `None` once `timeout` passes, or for no objects or more than [`MAX_OBJECTS`] (see
/// [`wait`]).
pub fn wait_any(objects: &[&dyn Waitable], timeout: Option<Duration>) -> Option<usize> {
    if objects.is_empty() || objects.len() > MAX_OBJECTS {
        return None;
    }
    match wait(objects, false, None, timeout) {
        Ended::Object { index, .. } => Some(index),
        _ => None,
    }
}

fn pass_on(objects: &[&dyn Waitable], alert: Option<&dyn Waitable>, ended: Option<Ended>) {
    if objects.len() == 1 && alert.is_none() && ended.is_some() {
        return;
    }
    for (i, object) in objects.iter().enumerate() {
        let ended_here = match ended {
            Some(Ended::Object { index, .. }) => index == i,
            Some(Ended::All { .. }) => true,
            _ => false,
        };
        if !ended_here && object.ready() {
            futex::wake(object.word(), 1);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, mpsc};
    use std::thread;

    use super::*;

    /// Blocks every signal here: the collect tests signal every thread, which ends a futex sleep early.
    pub(super) fn no_signals() {
        // SAFETY: a zeroed set filled by `sigfillset`, then this thread's own mask.
        unsafe {
            let mut all: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            libc::pthread_sigmask(libc::SIG_BLOCK, &all, std::ptr::null_mut());
        }
    }

    /// Watches `/proc` until thread `tid` is in system call `nr`: no event says a thread went to sleep.
    fn in_syscall(tid: u32, nr: libc::c_long, first: Option<usize>) {
        let until = clock::monotonic() + Duration::from_secs(5);
        let path = format!("/proc/self/task/{tid}/syscall");
        let nr = nr.to_string();
        let first = first.map(|at| format!("{at:#x}"));
        loop {
            let call = std::fs::read_to_string(&path).unwrap_or_default();
            let mut fields = call.split(' ');
            if fields.next() == Some(nr.as_str())
                && first.as_deref().is_none_or(|at| fields.next() == Some(at))
            {
                return;
            }
            assert!(
                clock::monotonic() < until,
                "thread {tid} never slept in system call {nr}"
            );
            thread::yield_now();
        }
    }

    /// Returns once thread `tid` sleeps in a futex wait on `word`.
    pub(crate) fn asleep(tid: u32, word: &AtomicU32) {
        in_syscall(tid, libc::SYS_futex, Some(word.as_ptr() as usize));
    }

    pub(crate) fn asleep_on_some_futex(tid: u32) {
        in_syscall(tid, libc::SYS_futex, None);
    }

    /// Returns once thread `tid` sleeps in `futex_waitv` (449), as a wait on several words does.
    pub(super) fn asleep_on_several(tid: u32) {
        in_syscall(tid, 449, None);
    }

    pub(super) fn waiter<T: Send + 'static>(
        wait: impl FnOnce() -> T + Send + 'static,
    ) -> (u32, thread::JoinHandle<T>) {
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            no_signals();
            tx.send(thread_id()).unwrap();
            wait()
        });
        (rx.recv().unwrap(), handle)
    }

    const LONG: Option<Duration> = Some(Duration::from_secs(10));

    #[test]
    fn an_auto_reset_event_ends_one_wait_and_a_manual_one_every_wait() {
        let auto = Event::new(false, true);
        assert!(auto.wait(Some(Duration::ZERO)));
        assert!(!auto.is_set());
        assert!(!auto.wait(Some(Duration::from_millis(5))));
        let manual = Event::new(true, true);
        assert!(manual.wait(Some(Duration::ZERO)));
        assert!(manual.wait(Some(Duration::ZERO)));
        manual.reset();
        assert!(!manual.wait(Some(Duration::ZERO)));
    }

    #[test]
    fn a_set_from_another_thread_ends_a_sleeping_wait() {
        let event = Arc::new(Event::new(false, false));
        let (tid, sleeper) = {
            let event = event.clone();
            waiter(move || event.wait(LONG))
        };
        asleep(tid, event.word());
        event.set();
        assert!(sleeper.join().unwrap());
    }

    #[test]
    fn a_semaphore_counts_up_to_its_maximum() {
        let s = Semaphore::new(1, 2);
        assert_eq!(s.release(1), Some(1));
        assert_eq!(s.release(1), None);
        assert!(s.acquire(Some(Duration::ZERO)));
        assert!(s.acquire(Some(Duration::ZERO)));
        assert!(!s.acquire(Some(Duration::from_millis(5))));
        assert_eq!(s.count(), 0);
    }

    #[test]
    fn wait_any_takes_the_first_ready_object_and_only_it() {
        let a = Event::new(false, false);
        let b = Event::new(false, true);
        let c = Semaphore::new(1, 1);
        assert_eq!(wait_any(&[&a, &b, &c], Some(Duration::ZERO)), Some(1));
        assert!(!b.is_set());
        assert_eq!(c.count(), 1);
        assert_eq!(wait_any(&[&a, &b, &c], Some(Duration::ZERO)), Some(2));
        assert_eq!(
            wait_any(&[&a, &b, &c], Some(Duration::from_millis(5))),
            None
        );
        assert_eq!(wait_any(&[], None), None);
    }

    #[test]
    fn wait_any_sleeps_until_one_of_several_is_released() {
        let objects: Arc<[Semaphore; 3]> = Arc::new([
            Semaphore::new(0, 4),
            Semaphore::new(0, 4),
            Semaphore::new(0, 4),
        ]);
        let (tid, sleeper) = {
            let objects = objects.clone();
            waiter(move || {
                let all: Vec<&dyn Waitable> = objects.iter().map(|s| s as &dyn Waitable).collect();
                wait_any(&all, LONG)
            })
        };
        asleep_on_several(tid);
        objects[2].release(1);
        assert_eq!(sleeper.join().unwrap(), Some(2));
    }

    #[test]
    fn many_waiters_share_one_auto_reset_signal_per_set() {
        let event = Arc::new(Event::new(false, false));
        let (done, woken) = mpsc::channel();
        let mut waiters: Vec<_> = (0..4)
            .map(|_| {
                let (event, done) = (event.clone(), done.clone());
                waiter(move || {
                    assert!(event.wait(LONG));
                    done.send(thread_id()).unwrap();
                })
            })
            .collect();
        for &(tid, _) in &waiters {
            asleep(tid, event.word());
        }
        for left in (0..4).rev() {
            event.set();
            let tid = woken.recv_timeout(Duration::from_secs(5)).unwrap();
            let at = waiters.iter().position(|w| w.0 == tid).unwrap();
            waiters.swap_remove(at).1.join().unwrap();
            assert!(!event.is_set(), "the wait it ended reset the event");
            assert_eq!(waiters.len(), left);
            for &(tid, _) in &waiters {
                asleep(tid, event.word());
            }
            assert!(woken.try_recv().is_err(), "one set ended two waits");
        }
    }

    #[test]
    fn one_release_wakes_one_of_eight_sleepers() {
        let s = Arc::new(Semaphore::new(0, 8));
        let (done, woken) = mpsc::channel();
        let mut sleepers: Vec<_> = (0..8)
            .map(|_| {
                let (s, done) = (s.clone(), done.clone());
                waiter(move || {
                    assert!(s.acquire(LONG));
                    done.send(thread_id()).unwrap();
                })
            })
            .collect();
        for &(tid, _) in &sleepers {
            asleep(tid, s.word());
        }
        s.release(1);
        assert_eq!(
            s.woken.load(Ordering::Acquire),
            1,
            "one unit wakes one sleeper"
        );
        let tid = woken.recv_timeout(Duration::from_secs(5)).unwrap();
        let at = sleepers.iter().position(|w| w.0 == tid).unwrap();
        sleepers.swap_remove(at).1.join().unwrap();
        for &(tid, _) in &sleepers {
            asleep(tid, s.word());
        }
        assert!(woken.try_recv().is_err(), "one unit ended two waits");
        s.release(7);
        for (_, sleeper) in sleepers {
            sleeper.join().unwrap();
        }
        assert_eq!(woken.try_iter().count(), 7);
    }

    #[test]
    fn a_wake_meant_for_an_object_left_untaken_is_passed_on() {
        // The semaphore fills with no wake, so the event's one wake reaches A, which must pass it on.
        let event = Arc::new(Event::new(false, false));
        let sem = Arc::new(Semaphore::new(0, 1));
        let (tid, a) = {
            let (event, sem) = (event.clone(), sem.clone());
            waiter(move || wait_any(&[&*sem, &*event], LONG))
        };
        asleep_on_several(tid);
        let (tid, b) = {
            let event = event.clone();
            waiter(move || (event.wait(LONG), standing::LOST_HERE.get()))
        };
        asleep(tid, event.word());
        sem.count.store(1, Ordering::Release);
        event.set();
        assert_eq!(a.join().unwrap(), Some(0));
        let (took, lost) = b.join().unwrap();
        assert!(took, "the event's signal reached a waiter");
        assert_eq!(lost, 0, "B was woken, not rescued by its look");
    }

    #[test]
    fn this_kernel_has_futex_waitv() {
        assert_eq!(supported(), Ok(()));
        let words = [AtomicU32::new(1), AtomicU32::new(2)];
        let soon = clock::timespec(clock::monotonic() + Duration::from_millis(1));
        no_signals();
        let woke = futex::wait_any(2, |i| (&words[i], i as u32 + 1), Some(&soon));
        assert_eq!(woke, futex::Woke::TimedOut, "a wait on two words did not sleep");
    }

    #[test]
    fn a_mutex_is_taken_again_by_its_owner_and_waits_for_others() {
        let m = Arc::new(Mutex::new(false));
        assert_eq!(m.take(), Taken::Yes);
        assert_eq!(m.take(), Taken::Yes);
        let (tid, other) = {
            let m = m.clone();
            waiter(move || {
                let got = wait(&[&*m], false, None, LONG);
                assert_eq!(m.release(), Ok(true));
                got
            })
        };
        asleep(tid, m.word());
        assert_eq!(m.release(), Ok(false), "the first release leaves one take");
        assert_eq!(m.owner(), thread_id());
        asleep(tid, m.word());
        assert_eq!(m.release(), Ok(true));
        assert_eq!(
            other.join().unwrap(),
            Ended::Object {
                index: 0,
                abandoned: false
            }
        );
        assert_eq!(m.release(), Err(NotOwner));
    }

    #[test]
    fn a_mutex_its_owner_left_is_taken_abandoned_once() {
        let m = Arc::new(Mutex::new(false));
        let owner = {
            let m = m.clone();
            thread::spawn(move || {
                assert_eq!(m.take(), Taken::Yes);
                thread_id()
            })
        };
        let tid = owner.join().unwrap();
        assert!(m.abandon(tid));
        assert_eq!(
            wait(&[&*m], false, None, Some(Duration::ZERO)),
            Ended::Object {
                index: 0,
                abandoned: true
            }
        );
        assert_eq!(m.release(), Ok(true));
        assert_eq!(m.take(), Taken::Yes);
    }

    #[test]
    fn a_wait_on_all_takes_every_object_or_none() {
        let a = Event::new(false, true);
        let b = Semaphore::new(0, 1);
        assert_eq!(
            wait(&[&a, &b], true, None, Some(Duration::from_millis(5))),
            Ended::TimedOut
        );
        assert!(
            a.is_set(),
            "nothing was kept from a wait on all that did not end"
        );
        b.release(1);
        assert_eq!(
            wait(&[&a, &b], true, None, Some(Duration::ZERO)),
            Ended::All { abandoned: false }
        );
        assert!(!a.is_set());
        assert_eq!(b.count(), 0);
    }

    #[test]
    fn a_wait_on_all_sleeps_until_the_last_one_is_ready() {
        let objects = Arc::new((Event::new(true, false), Semaphore::new(1, 1)));
        let (tid, sleeper) = {
            let objects = objects.clone();
            waiter(move || wait(&[&objects.0, &objects.1], true, None, LONG))
        };
        asleep(tid, objects.0.word());
        assert_eq!(objects.1.count(), 1, "nothing is taken while it waits");
        objects.0.set();
        assert_eq!(sleeper.join().unwrap(), Ended::All { abandoned: false });
    }

    struct TakenFirst<F: Fn() + Sync> {
        word: AtomicU32,
        meanwhile: F,
    }

    impl<F: Fn() + Sync> Waitable for TakenFirst<F> {
        fn word(&self) -> &AtomicU32 {
            &self.word
        }

        fn take(&self) -> Taken {
            (self.meanwhile)();
            Taken::No
        }

        fn ready(&self) -> bool {
            true
        }
    }

    fn taken_first<F: Fn() + Sync>(meanwhile: F) -> TakenFirst<F> {
        TakenFirst {
            word: AtomicU32::new(0),
            meanwhile,
        }
    }

    #[test]
    fn a_wait_on_all_that_cannot_take_the_last_gives_the_others_back() {
        let event = Event::new(false, true);
        let sem = Semaphore::new(1, 2);
        let last = taken_first(|| {});
        assert_eq!(
            wait(&[&event, &sem, &last], true, None, Some(Duration::ZERO)),
            Ended::TimedOut
        );
        assert!(event.is_set());
        assert_eq!(sem.count(), 1);
    }

    #[test]
    fn a_semaphore_given_back_stays_within_its_maximum() {
        // The wait on all takes the one unit; a release fills the semaphore again before the
        // give-back.
        let sem = Semaphore::new(1, 1);
        let last = taken_first(|| assert_eq!(sem.release(1), Some(0)));
        assert_eq!(
            wait(&[&sem, &last], true, None, Some(Duration::ZERO)),
            Ended::TimedOut
        );
        assert_eq!(sem.count(), 1);
    }

    #[test]
    fn an_abandoned_mutex_given_back_is_still_abandoned() {
        let m = Arc::new(Mutex::new(false));
        let tid = {
            let m = m.clone();
            thread::spawn(move || {
                assert_eq!(m.take(), Taken::Yes);
                thread_id()
            })
            .join()
            .unwrap()
        };
        assert!(m.abandon(tid));
        let last = taken_first(|| {});
        assert_eq!(
            wait(&[&*m, &last], true, None, Some(Duration::ZERO)),
            Ended::TimedOut
        );
        assert_eq!(m.owner(), 0);
        assert_eq!(m.take(), Taken::Abandoned);
    }

    struct FreedDuringTheTake {
        mutex: Arc<Mutex>,
        first: AtomicBool,
    }

    impl Waitable for FreedDuringTheTake {
        fn word(&self) -> &AtomicU32 {
            self.mutex.word()
        }

        fn take(&self) -> Taken {
            if !self.first.swap(false, Ordering::AcqRel) {
                return self.mutex.take();
            }
            let (owned_tx, owned_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let other = {
                let mutex = self.mutex.clone();
                thread::spawn(move || {
                    assert_eq!(mutex.take(), Taken::Yes);
                    owned_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    assert_eq!(mutex.release(), Ok(true));
                })
            };
            owned_rx.recv().unwrap();
            let taken = self.mutex.take();
            release_tx.send(()).unwrap();
            other.join().unwrap();
            taken
        }

        fn ready_at(&self, word: u32) -> bool {
            self.mutex.ready_at(word)
        }
    }

    #[test]
    fn a_mutex_freed_between_the_look_and_the_sleep_is_taken() {
        let m = FreedDuringTheTake {
            mutex: Arc::new(Mutex::new(false)),
            first: AtomicBool::new(true),
        };
        no_signals();
        let got = wait(&[&m], false, None, Some(Duration::from_secs(2)));
        assert_eq!(
            got,
            Ended::Object {
                index: 0,
                abandoned: false
            }
        );
        assert_eq!(
            standing::LOST_HERE.get(),
            0,
            "slept on a free mutex until the look"
        );
    }

    #[test]
    fn a_wait_on_all_that_cannot_end_leaves_a_set_to_a_waiter_that_can() {
        // The set's one wake reaches A, which cannot end: B must be woken by A, not by its look.
        let events = Arc::new((Event::new(false, false), Event::new(true, false)));
        let (tid, a) = {
            let events = events.clone();
            waiter(move || wait(&[&events.0, &events.1], true, None, LONG))
        };
        asleep_on_several(tid);
        let (tid, b) = {
            let events = events.clone();
            waiter(move || (events.0.wait(LONG), standing::LOST_HERE.get()))
        };
        asleep(tid, events.0.word());
        events.0.set();
        let (got, lost) = b.join().unwrap();
        assert!(got);
        assert_eq!(lost, 0, "B slept on a set event until its look");
        events.1.set();
        events.0.set();
        assert_eq!(a.join().unwrap(), Ended::All { abandoned: false });
    }

    #[test]
    fn an_alert_ends_a_wait_after_the_objects_and_is_not_taken() {
        let event = Event::new(false, false);
        let alert = Event::new(true, true);
        assert_eq!(
            wait(&[&event], false, Some(&alert), Some(Duration::from_secs(1))),
            Ended::Alert
        );
        assert!(alert.is_set());
        event.set();
        assert_eq!(
            wait(&[&event], false, Some(&alert), Some(Duration::ZERO)),
            Ended::Object {
                index: 0,
                abandoned: false
            }
        );
        assert_eq!(
            wait(&[&event], true, Some(&alert), Some(Duration::ZERO)),
            Ended::Alert
        );
    }
}
