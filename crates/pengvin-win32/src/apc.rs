#![allow(non_snake_case)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use pengvin_probe::{Mutex, MutexGuard};

use crate::sync::{FutexWaitResult, HANDLE, futex_wait, futex_wake};

pub type PAPCFUNC = Option<unsafe extern "win64" fn(usize)>;

const ERROR_INVALID_HANDLE: u32 = 6;
/// `RtlNtStatusToDosError(STATUS_UNSUCCESSFUL)`, what Wine's server answers
/// for a terminated thread.
const ERROR_GEN_FAILURE: u32 = 31;

pub(crate) struct ApcQueue {
    pub(crate) seq: AtomicU32,
    queue: Mutex<VecDeque<(PAPCFUNC, usize)>>,
}

/// An alertable wait's alert: ready while APCs are queued, never taken by the wait (they run
/// after it ends), its word `seq`.
impl pengvin_linux::wait::Waitable for ApcQueue {
    fn word(&self) -> &AtomicU32 {
        &self.seq
    }

    fn take(&self) -> pengvin_linux::wait::Taken {
        if self.is_pending() { pengvin_linux::wait::Taken::Yes } else { pengvin_linux::wait::Taken::No }
    }

    fn ready(&self) -> bool {
        self.is_pending()
    }
}

impl ApcQueue {
    pub(crate) const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            queue: Mutex::new(VecDeque::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<(PAPCFUNC, usize)>> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn is_pending(&self) -> bool {
        !self.lock().is_empty()
    }

    fn push(&self, func: PAPCFUNC, data: usize) {
        self.lock().push_back((func, data));
        self.seq.fetch_add(1, Ordering::SeqCst);
        // Only the owning thread sleeps on `seq`.
        futex_wake(&self.seq, 1);
    }

    pub(crate) fn deliver(&self) -> bool {
        let mut ran = false;
        loop {
            let next = self.lock().pop_front();
            let Some((func, data)) = next else {
                return ran;
            };
            ran = true;
            if let Some(func) = func {
                // SAFETY: the caller of `QueueUserAPC` promised a callable
                // `PAPCFUNC`; it runs on the thread it was queued to, inside
                // that thread's alertable wait, as on Windows.
                unsafe { func(data) };
            }
        }
    }
}

pub(crate) enum SleepUntil {
    Monotonic(Option<libc::timespec>),
    Realtime(libc::timespec),
}

pub(crate) fn alertable_sleep(until: SleepUntil) -> bool {
    let me = crate::thread::current_thread_object();
    let apc = &me.apc;
    loop {
        let seq = apc.seq.load(Ordering::SeqCst);
        if apc.deliver() {
            return true;
        }
        let rc = match &until {
            SleepUntil::Monotonic(deadline) => futex_wait(&apc.seq, seq, deadline.as_ref()),
            SleepUntil::Realtime(deadline) => futex_wait_realtime(&apc.seq, seq, deadline),
        };
        if rc == FutexWaitResult::TimedOut {
            return apc.deliver();
        }
    }
}

pub(crate) fn deliver_current() -> bool {
    crate::thread::current_thread_object().apc.deliver()
}

fn futex_wait_realtime(
    word: &AtomicU32,
    expected: u32,
    deadline: &libc::timespec,
) -> FutexWaitResult {
    // SAFETY: `word` is a valid 4-byte aligned `AtomicU32`; `deadline` is a
    // valid absolute `CLOCK_REALTIME` timeout for `FUTEX_WAIT_BITSET`.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word as *const AtomicU32,
            libc::FUTEX_WAIT_BITSET | libc::FUTEX_PRIVATE_FLAG | libc::FUTEX_CLOCK_REALTIME,
            expected,
            deadline as *const libc::timespec,
            std::ptr::null::<u32>(),
            u32::MAX,
        )
    };
    if rc == 0 {
        return FutexWaitResult::Woken;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ETIMEDOUT) => FutexWaitResult::TimedOut,
        Some(libc::EINTR) => FutexWaitResult::Interrupted,
        _ => FutexWaitResult::Again,
    }
}

pub extern "win64" fn QueueUserAPC(pfnAPC: PAPCFUNC, hThread: HANDLE, dwData: usize) -> u32 {
    let Some(thread) = crate::thread::resolve_thread_obj(hThread) else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    };
    if thread.waitable.thread_exit_code().is_some() {
        crate::thread::set_last_error(ERROR_GEN_FAILURE);
        return 0;
    }
    thread.apc.push(pfnAPC, dwData);
    if thread.waitable.thread_exit_code().is_some() {
        thread.apc.lock().clear();
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::mpsc;
    use std::sync::Arc;
    use pengvin_probe::Mutex;
    use std::time::{Duration, Instant};

    use crate::sync::parked;
    use crate::sync::{
        CloseHandle, CreateEventW, DuplicateHandle, FALSE, ResetEvent, SetEvent, TRUE,
        WAIT_IO_COMPLETION, WAIT_OBJECT_0, WAIT_TIMEOUT, WaitForMultipleObjectsEx,
        WaitForSingleObject, WaitForSingleObjectEx,
    };
    use crate::thread::{
        CreateThread, GetCurrentProcess, GetCurrentThread, GetCurrentThreadId, last_error,
    };
    use crate::time::{
        FILETIME, GetSystemTimeAsFileTime, INFINITE, NtDelayExecution, STATUS_SUCCESS,
        STATUS_USER_APC, SleepEx,
    };

    type Log = Arc<Mutex<Vec<(u32, usize)>>>;

    struct Record {
        log: Log,
        tag: usize,
    }

    unsafe extern "win64" fn record_apc(data: usize) {
        // SAFETY: `data` is the `Box<Record>` leaked by `queue`.
        let rec = unsafe { Box::from_raw(data as *mut Record) };
        rec.log
            .lock()
            .unwrap()
            .push((GetCurrentThreadId(), rec.tag));
    }

    fn queue(h: HANDLE, log: &Log, tag: usize) -> u32 {
        let rec = Box::into_raw(Box::new(Record {
            log: Arc::clone(log),
            tag,
        }));
        let ok = QueueUserAPC(Some(record_apc), h, rec as usize);
        if ok == 0 {
            // SAFETY: refused, so `record_apc` never takes it.
            drop(unsafe { Box::from_raw(rec) });
        }
        ok
    }

    fn new_log() -> Log {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn manual_event() -> HANDLE {
        let ev = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        assert!(!ev.is_null());
        ev
    }

    fn own_thread_handle() -> HANDLE {
        let mut h: HANDLE = ptr::null_mut();
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentThread(),
                GetCurrentProcess(),
                &mut h,
                0,
                FALSE,
                0,
            )
        };
        assert_eq!(ok, TRUE);
        h
    }

    struct WaitCtx {
        event: HANDLE,
        tid: AtomicU32,
        result: AtomicU32,
    }

    unsafe extern "win64" fn alertable_wfso_worker(param: *mut c_void) -> u32 {
        // SAFETY: `param` is the test's `WaitCtx`, alive until this thread is joined.
        let ctx = unsafe { &*(param as *const WaitCtx) };
        ctx.tid.store(GetCurrentThreadId(), Ordering::SeqCst);
        let r = WaitForSingleObjectEx(ctx.event, INFINITE, TRUE);
        ctx.result.store(r, Ordering::SeqCst);
        0
    }

    #[test]
    fn apc_wakes_an_alertable_wait_for_single_object_and_runs_on_that_thread() {
        let log = new_log();
        let ctx = WaitCtx {
            event: manual_event(),
            tid: AtomicU32::new(0),
            result: AtomicU32::new(u32::MAX),
        };
        let th = unsafe {
            CreateThread(
                ptr::null(),
                0,
                Some(alertable_wfso_worker),
                &ctx as *const WaitCtx as *mut c_void,
                0,
                ptr::null_mut(),
            )
        };
        assert!(!th.is_null());
        parked::until("the worker started", || ctx.tid.load(Ordering::SeqCst) != 0);
        parked::on_futex(ctx.tid.load(Ordering::SeqCst));
        assert_eq!(queue(th, &log, 1), 1);

        if WaitForSingleObject(th, 5_000) != WAIT_OBJECT_0 {
            SetEvent(ctx.event);
            assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
            panic!("the APC did not end the alertable wait");
        }
        assert_eq!(ctx.result.load(Ordering::SeqCst), WAIT_IO_COMPLETION);
        let worker_tid = ctx.tid.load(Ordering::SeqCst);
        assert_ne!(worker_tid, GetCurrentThreadId());
        assert_eq!(*log.lock().unwrap(), vec![(worker_tid, 1)]);
        assert_eq!(CloseHandle(th), TRUE);
        assert_eq!(CloseHandle(ctx.event), TRUE);
    }

    #[test]
    fn apc_wakes_sleep_ex_infinite_on_an_external_thread() {
        let log = new_log();
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            tx.send((own_thread_handle() as usize, GetCurrentThreadId()))
                .unwrap();
            let r = SleepEx(INFINITE, TRUE);
            let _ = done_tx.send(r);
        });
        let (h, worker_tid) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let h = h as HANDLE;
        parked::on_futex(worker_tid);
        assert_eq!(queue(h, &log, 7), 1);
        let r = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the APC did not end SleepEx(INFINITE, TRUE)");
        assert_eq!(r, WAIT_IO_COMPLETION);
        assert_eq!(*log.lock().unwrap(), vec![(worker_tid, 7)]);
        assert_eq!(CloseHandle(h), TRUE);
    }

    #[test]
    fn apc_wakes_alertable_nt_delay_execution() {
        let log = new_log();
        let (tx, rx) = mpsc::channel();
        let (entering_tx, entering_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            tx.send((own_thread_handle() as usize, GetCurrentThreadId()))
                .unwrap();
            let mut now = FILETIME::default();
            unsafe { GetSystemTimeAsFileTime(&mut now) };
            let relative: i64 = -200_000_000;
            let absolute = now.to_ticks() as i64 + 400_000_000;
            for interval in [relative, absolute] {
                entering_tx.send(()).unwrap();
                let start = Instant::now();
                let status = unsafe { NtDelayExecution(1, &interval) };
                let _ = done_tx.send((status, start.elapsed()));
            }
        });
        let (h, worker_tid) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let h = h as HANDLE;
        for n in 1..=2 {
            entering_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            parked::on_futex(worker_tid);
            assert_eq!(queue(h, &log, n), 1);
            let (status, elapsed) = done_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the APC did not end the alertable NtDelayExecution");
            assert_eq!(status, STATUS_USER_APC, "interval {n}");
            assert!(elapsed < Duration::from_secs(10));
        }
        assert_eq!(log.lock().unwrap().len(), 2);
        assert_eq!(CloseHandle(h), TRUE);
    }

    #[test]
    fn apc_wakes_alertable_wait_for_multiple_objects_any_and_all() {
        let log = new_log();
        let e1 = manual_event();
        let e2 = manual_event();
        let (e1u, e2u) = (e1 as usize, e2 as usize);
        let (tx, rx) = mpsc::channel();
        let (entering_tx, entering_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            tx.send((own_thread_handle() as usize, GetCurrentThreadId()))
                .unwrap();
            let handles = [e1u as HANDLE, e2u as HANDLE];
            entering_tx.send(()).unwrap();
            let any =
                unsafe { WaitForMultipleObjectsEx(2, handles.as_ptr(), FALSE, INFINITE, TRUE) };
            let _ = done_tx.send(any);
            go_rx.recv().unwrap();
            entering_tx.send(()).unwrap();
            let all =
                unsafe { WaitForMultipleObjectsEx(2, handles.as_ptr(), TRUE, INFINITE, TRUE) };
            let _ = done_tx.send(all);
        });
        let (h, worker_tid) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let h = h as HANDLE;
        let rescue = || {
            SetEvent(e1);
            SetEvent(e2);
        };

        entering_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        parked::on_futex(worker_tid);
        assert_eq!(queue(h, &log, 1), 1);
        let any = done_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                rescue();
                panic!("the APC did not end the alertable wait-any");
            });
        assert_eq!(any, WAIT_IO_COMPLETION);

        SetEvent(e1);
        go_tx.send(()).unwrap();
        entering_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        parked::on_futex(worker_tid);
        assert_eq!(queue(h, &log, 2), 1);
        let all = done_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                rescue();
                panic!("the APC did not end the alertable wait-all");
            });
        assert_eq!(all, WAIT_IO_COMPLETION);
        assert_eq!(*log.lock().unwrap(), vec![(worker_tid, 1), (worker_tid, 2)]);
        for handle in [h, e1, e2] {
            assert_eq!(CloseHandle(handle), TRUE);
        }
    }

    #[test]
    fn non_alertable_wait_keeps_apcs_queued_until_an_alertable_one_runs_them_in_order() {
        let log = new_log();
        let ev = manual_event();
        let evu = ev as usize;
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker_log = Arc::clone(&log);
        std::thread::spawn(move || {
            tx.send((own_thread_handle() as usize, GetCurrentThreadId()))
                .unwrap();
            let waited = WaitForSingleObjectEx(evu as HANDLE, 10_000, FALSE);
            let ran_during_wait = worker_log.lock().unwrap().len();
            let first = SleepEx(0, TRUE);
            let second = SleepEx(0, TRUE);
            let _ = done_tx.send((waited, ran_during_wait, first, second));
        });
        let (h, worker_tid) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let h = h as HANDLE;
        parked::on_futex(worker_tid);
        for tag in 1..=3 {
            assert_eq!(queue(h, &log, tag), 1);
        }
        parked::on_futex(worker_tid);
        assert!(
            log.lock().unwrap().is_empty(),
            "an APC ran in a non-alertable wait"
        );
        assert_eq!(SetEvent(ev), TRUE);

        let (waited, ran_during_wait, first, second) =
            done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(waited, WAIT_OBJECT_0);
        assert_eq!(ran_during_wait, 0);
        assert_eq!(first, WAIT_IO_COMPLETION);
        assert_eq!(
            second, 0,
            "the first SleepEx(0, TRUE) runs every queued APC"
        );
        assert_eq!(
            *log.lock().unwrap(),
            vec![(worker_tid, 1), (worker_tid, 2), (worker_tid, 3)]
        );
        assert_eq!(CloseHandle(h), TRUE);
        assert_eq!(CloseHandle(ev), TRUE);
    }

    #[test]
    fn signaled_object_wins_over_a_pending_apc_and_apcs_queued_at_entry_run_without_waiting() {
        let log = new_log();
        let me = GetCurrentThreadId();
        let signaled = manual_event();
        assert_eq!(SetEvent(signaled), TRUE);
        let unsignaled = manual_event();

        assert_eq!(WaitForSingleObjectEx(unsignaled, 20, TRUE), WAIT_TIMEOUT);
        let start = Instant::now();
        assert_eq!(SleepEx(20, TRUE), 0);
        assert!(start.elapsed() >= Duration::from_millis(20));
        assert_eq!(SleepEx(0, TRUE), 0);
        let start = Instant::now();
        let mut now = FILETIME::default();
        unsafe { GetSystemTimeAsFileTime(&mut now) };
        let absolute = now.to_ticks() as i64 + 200_000;
        assert_eq!(unsafe { NtDelayExecution(1, &absolute) }, STATUS_SUCCESS);
        assert!(start.elapsed() >= Duration::from_millis(15));

        assert_eq!(queue(GetCurrentThread(), &log, 1), 1);
        assert_eq!(
            WaitForSingleObjectEx(signaled, INFINITE, TRUE),
            WAIT_OBJECT_0
        );
        let handles = [unsignaled, signaled];
        assert_eq!(
            unsafe { WaitForMultipleObjectsEx(2, handles.as_ptr(), FALSE, INFINITE, TRUE) },
            WAIT_OBJECT_0 + 1
        );
        assert!(log.lock().unwrap().is_empty());

        assert_eq!(
            WaitForSingleObjectEx(unsignaled, 10_000, TRUE),
            WAIT_IO_COMPLETION
        );
        assert_eq!(queue(GetCurrentThread(), &log, 2), 1);
        assert_eq!(SleepEx(10_000, TRUE), WAIT_IO_COMPLETION);
        assert_eq!(queue(GetCurrentThread(), &log, 3), 1);
        let rel: i64 = -100_000_000;
        assert_eq!(unsafe { NtDelayExecution(1, &rel) }, STATUS_USER_APC);
        assert_eq!(queue(GetCurrentThread(), &log, 4), 1);
        let zero: i64 = 0;
        assert_eq!(unsafe { NtDelayExecution(0, &zero) }, STATUS_SUCCESS);
        assert_eq!(unsafe { NtDelayExecution(1, &zero) }, STATUS_USER_APC);
        assert_eq!(
            *log.lock().unwrap(),
            vec![(me, 1), (me, 2), (me, 3), (me, 4)]
        );

        assert_eq!(ResetEvent(signaled), TRUE);
        assert_eq!(CloseHandle(signaled), TRUE);
        assert_eq!(CloseHandle(unsignaled), TRUE);
    }

    unsafe extern "win64" fn non_alertable_worker(param: *mut c_void) -> u32 {
        let ev = param as HANDLE;
        WaitForSingleObject(ev, 10_000)
    }

    #[test]
    fn exited_thread_drops_its_apcs_and_refuses_new_ones() {
        let log = new_log();
        let ev = manual_event();
        let th = unsafe {
            CreateThread(
                ptr::null(),
                0,
                Some(non_alertable_worker),
                ev,
                0,
                ptr::null_mut(),
            )
        };
        assert!(!th.is_null());
        assert_eq!(queue(th, &log, 1), 1);
        assert_eq!(SetEvent(ev), TRUE);
        assert_eq!(WaitForSingleObject(th, 15_000), WAIT_OBJECT_0);
        assert!(
            log.lock().unwrap().is_empty(),
            "an exiting thread ran an APC"
        );

        assert_eq!(queue(th, &log, 2), 0);
        assert_eq!(last_error(), ERROR_GEN_FAILURE);
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(CloseHandle(th), TRUE);
        assert_eq!(CloseHandle(ev), TRUE);
    }
}
