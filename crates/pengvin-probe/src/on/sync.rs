use std::fmt;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{LockResult, PoisonError, TryLockError, TryLockResult, WaitTimeoutResult};
use std::time::Duration;

use super::emit::{now, wait_at};
use super::thread::tid;
use crate::Wait;

pub struct Held {
    by: AtomicU32,
    at: AtomicU32,
}

fn place(at: &'static Location<'static>) -> u32 {
    (at as *const Location<'static> as usize).wrapping_sub(super::site::anchor()) as u32
}

pub struct Mutex<T: ?Sized> {
    holder: Held,
    inner: std::sync::Mutex<T>,
}

pub struct MutexGuard<'a, T: ?Sized + 'a> {
    holder: &'a Held,
    inner: std::sync::MutexGuard<'a, T>,
}

#[inline(always)]
fn held<'a, T: ?Sized>(
    holder: &'a Held,
    at: &'static Location<'static>,
    locked: LockResult<std::sync::MutexGuard<'a, T>>,
) -> LockResult<MutexGuard<'a, T>> {
    holder.by.store(tid(), Relaxed);
    holder.at.store(place(at), Relaxed);
    match locked {
        Ok(inner) => Ok(MutexGuard { holder, inner }),
        Err(poisoned) => Err(PoisonError::new(MutexGuard { holder, inner: poisoned.into_inner() })),
    }
}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self { holder: Held { by: AtomicU32::new(0), at: AtomicU32::new(0) }, inner: std::sync::Mutex::new(value) }
    }

    pub fn into_inner(self) -> LockResult<T> {
        self.inner.into_inner()
    }
}

impl<T: ?Sized> Mutex<T> {
    #[track_caller]
    #[inline]
    pub fn lock(&self) -> LockResult<MutexGuard<'_, T>> {
        let at = Location::caller();
        match self.inner.try_lock() {
            Ok(inner) => held(&self.holder, at, Ok(inner)),
            Err(TryLockError::Poisoned(poisoned)) => held(&self.holder, at, Err(poisoned)),
            Err(TryLockError::WouldBlock) => self.contended(at),
        }
    }

    #[cold]
    fn contended(&self, at: &'static Location<'static>) -> LockResult<MutexGuard<'_, T>> {
        let (began, holder, there) = (now(), self.holder.by.load(Relaxed), self.holder.at.load(Relaxed));
        let locked = self.inner.lock();
        wait_at(Wait::Mutex, at, began, holder, u64::from(there));
        held(&self.holder, at, locked)
    }

    #[track_caller]
    pub fn try_lock(&self) -> TryLockResult<MutexGuard<'_, T>> {
        let at = Location::caller();
        match self.inner.try_lock() {
            Ok(inner) => Ok(held(&self.holder, at, Ok(inner)).unwrap_or_else(PoisonError::into_inner)),
            Err(TryLockError::Poisoned(poisoned)) => Err(TryLockError::Poisoned(PoisonError::new(
                held(&self.holder, at, Err(poisoned)).unwrap_or_else(PoisonError::into_inner),
            ))),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
        }
    }

    pub fn get_mut(&mut self) -> LockResult<&mut T> {
        self.inner.get_mut()
    }

    pub fn is_poisoned(&self) -> bool {
        self.inner.is_poisoned()
    }

    pub fn clear_poison(&self) {
        self.inner.clear_poison();
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for Mutex<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for MutexGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

impl<T: ?Sized + fmt::Display> fmt::Display for MutexGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

#[derive(Debug, Default)]
pub struct Condvar(std::sync::Condvar);

impl Condvar {
    pub const fn new() -> Self {
        Self(std::sync::Condvar::new())
    }

    #[track_caller]
    pub fn wait<'a, T>(&self, guard: MutexGuard<'a, T>) -> LockResult<MutexGuard<'a, T>> {
        let (at, began) = (Location::caller(), now());
        let MutexGuard { holder, inner } = guard;
        let woken = self.0.wait(inner);
        wait_at(Wait::Condvar, at, began, 0, 0);
        held(holder, at, woken)
    }

    #[track_caller]
    pub fn wait_while<'a, T, F>(&self, guard: MutexGuard<'a, T>, condition: F) -> LockResult<MutexGuard<'a, T>>
    where
        F: FnMut(&mut T) -> bool,
    {
        let (at, began) = (Location::caller(), now());
        let MutexGuard { holder, inner } = guard;
        let woken = self.0.wait_while(inner, condition);
        wait_at(Wait::Condvar, at, began, 0, 0);
        held(holder, at, woken)
    }

    #[track_caller]
    pub fn wait_timeout<'a, T>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout: Duration,
    ) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)> {
        let (at, began) = (Location::caller(), now());
        let MutexGuard { holder, inner } = guard;
        let woken = self.0.wait_timeout(inner, timeout);
        wait_at(Wait::Condvar, at, began, 0, 0);
        timed_out(holder, at, woken)
    }

    #[track_caller]
    pub fn wait_timeout_while<'a, T, F>(
        &self,
        guard: MutexGuard<'a, T>,
        timeout: Duration,
        condition: F,
    ) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)>
    where
        F: FnMut(&mut T) -> bool,
    {
        let (at, began) = (Location::caller(), now());
        let MutexGuard { holder, inner } = guard;
        let woken = self.0.wait_timeout_while(inner, timeout, condition);
        wait_at(Wait::Condvar, at, began, 0, 0);
        timed_out(holder, at, woken)
    }

    pub fn notify_one(&self) {
        self.0.notify_one();
    }

    pub fn notify_all(&self) {
        self.0.notify_all();
    }
}

fn timed_out<'a, T: ?Sized>(
    holder: &'a Held,
    at: &'static Location<'static>,
    woken: LockResult<(std::sync::MutexGuard<'a, T>, WaitTimeoutResult)>,
) -> LockResult<(MutexGuard<'a, T>, WaitTimeoutResult)> {
    holder.by.store(tid(), Relaxed);
    holder.at.store(place(at), Relaxed);
    match woken {
        Ok((inner, how)) => Ok((MutexGuard { holder, inner }, how)),
        Err(poisoned) => {
            let (inner, how) = poisoned.into_inner();
            Err(PoisonError::new((MutexGuard { holder, inner }, how)))
        }
    }
}

#[derive(Debug, Default)]
pub struct By(AtomicU32);

impl By {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    #[inline(always)]
    pub fn note(&self) {
        self.0.store(tid(), Relaxed);
    }

    #[inline(always)]
    pub fn get(&self) -> u32 {
        self.0.load(Relaxed)
    }
}
