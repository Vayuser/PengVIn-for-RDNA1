//! Preserves the Xbox `#[repr(C)]` layout (`value` at offset `0x10`) inside
//! unified memory so `GetGPUVirtualAddress()` returns a valid unified VA.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use pengvin_probe::Mutex;

use crate::d3d12x::backend::{self, UnifiedArena, VK_NULL_HANDLE, VkSemaphore};
use crate::object::{
    self, E_HANDLE, E_INVALIDARG, E_OUTOFMEMORY, FENCE, HRESULT, Iid, Object, S_OK, Table, This,
    guid,
};
use crate::resource::PAGEABLE_IIDS;

const FENCE_IIDS: [Iid; 5] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    guid(
        0x433685fe,
        0xe22b,
        0x4ca0,
        [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Fence {
    object: Object,
    value: AtomicU64,
    flags: u32,
    semaphore: VkSemaphore,
    submitted_value: AtomicU64,
    events: Mutex<Vec<(u64, Arc<pengvin_linux::wait::Event>)>>,
    event_resolver: Option<Arc<dyn crate::device::EventResolver>>,
}

const _: () = assert!(std::mem::offset_of!(Fence, value) == 0x10);

static FENCE_ARENA: UnifiedArena = UnifiedArena::new(false, 1 << 20);
const FENCE_SLOT: usize = size_of::<Fence>().next_power_of_two();

const TITLE_COMPARES_BELOW: u64 = 1 << 55;
const TITLE_LOOKS_EVERY_NS: u64 = 1_000_000;

fn fence<'a>(this: This) -> &'a Fence {
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) fn semaphore(this: This) -> Option<VkSemaphore> {
    if this.is_null() {
        return None;
    }
    let sem = fence(this).semaphore;
    (sem != VK_NULL_HANDLE).then_some(sem)
}

pub(crate) fn notify_gpu_signal(this: This, value: u64) {
    if this.is_null() {
        return;
    }
    let f = fence(this);
    if f.semaphore == VK_NULL_HANDLE {
        f.value.fetch_max(value, Ordering::Release);
        dispatch_events(f, value);
    } else if let Some(w) = watcher() {
        wake(w);
    }
}

pub(crate) struct FenceRef(usize);

impl FenceRef {
    pub(crate) fn new(fence: This) -> Self {
        object::add_ref(fence);
        Self(fence as usize)
    }

    fn live(fence: This) -> Option<Self> {
        if object::try_add_ref(fence) {
            Some(Self(fence as usize))
        } else {
            None
        }
    }

    pub(crate) fn this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn submitted_value(&self) -> u64 {
        fence(self.this()).submitted_value.load(Ordering::Acquire)
    }

    pub(crate) fn mark_submitted(&self, value: u64) {
        fence(self.this()).submitted_value.fetch_max(value, Ordering::Release);
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        object::release_through_table(self.this());
    }
}

struct SubmittedFences {
    _fences: Vec<FenceRef>,
    point: (VkSemaphore, u64),
}

pub(crate) fn track_submitted_fences(fences: Vec<FenceRef>, point: Option<(VkSemaphore, u64)>) {
    if fences.is_empty() {
        return;
    }
    if let Some(point) = point
        && let Some(w) = watcher()
    {
        let first = {
            let mut incoming = w.incoming.lock().unwrap_or_else(|e| e.into_inner());
            incoming.push(SubmittedFences { _fences: fences, point });
            incoming.len() == 1
        };
        if first {
            wake(w);
        }
    } else {
        super::sync::retire_submitted(fences);
    }
}

struct Watcher {
    state: Mutex<WatchState>,
    incoming: Mutex<Vec<SubmittedFences>>,
    wake: VkSemaphore,
    signaled: Mutex<u64>,
    stopping: AtomicBool,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct WatchedFence {
    ptr: usize,
    semaphore: VkSemaphore,
    seen: u64,
}

#[derive(Default)]
struct WatchState {
    fences: Vec<WatchedFence>,
    submissions: Vec<SubmittedFences>,
    retired: Option<Vec<VkSemaphore>>,
}

impl WatchState {
    fn begin_wait(&mut self, wake: (VkSemaphore, u64)) -> Vec<(VkSemaphore, u64)> {
        self.retired = Some(Vec::new());
        let mut points = Vec::with_capacity(self.fences.len() + 1);
        points.push(wake);
        points.extend(self.fences.iter().map(|f| (f.semaphore, f.seen.saturating_add(1))));
        let lanes = points.len();
        for entry in &self.submissions {
            let (clock, value) = entry.point;
            if let Some((_, first)) = points[lanes..].iter_mut().find(|(sem, _)| *sem == clock) {
                *first = (*first).min(value);
            } else {
                points.push(entry.point);
            }
        }
        points
    }

    fn take_completed_submissions(&mut self, mut complete: impl FnMut(VkSemaphore, u64) -> bool) -> Vec<SubmittedFences> {
        self.submissions.extract_if(.., |entry| complete(entry.point.0, entry.point.1)).collect()
    }

    fn end_wait(&mut self) -> Vec<VkSemaphore> {
        self.retired.take().expect("the watcher had a wait in flight")
    }

    fn remove(&mut self, ptr: usize, sem: VkSemaphore) -> Option<VkSemaphore> {
        self.fences.retain(|f| f.ptr != ptr);
        if let Some(retired) = &mut self.retired {
            retired.push(sem);
            None
        } else {
            Some(sem)
        }
    }
}

static WATCHER: OnceLock<Option<Watcher>> = OnceLock::new();

extern "C" fn stop_watcher_at_exit() {
    if let Some(w) = WATCHER.get().and_then(Option::as_ref) {
        w.stopping.store(true, Ordering::Release);
        wake(w);
        if let Some(handle) = w.join.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

fn watcher() -> Option<&'static Watcher> {
    WATCHER
        .get_or_init(|| {
            let vk = backend::get()?;
            let wake = vk.create_timeline_semaphore(0)?;
            match pengvin_linux::thread::spawn(pengvin_linux::thread::Class::Present, "pengvin-fences", 0, watch_loop) {
                Ok(handle) => {
                    // SAFETY: `stop_watcher_at_exit` has C linkage and joins the watcher thread
                    // before process teardown unloads the Vulkan driver.
                    unsafe {
                        libc::atexit(stop_watcher_at_exit);
                    }
                    Some(Watcher {
                        state: Mutex::new(WatchState::default()),
                        incoming: Mutex::new(Vec::new()),
                        wake,
                        signaled: Mutex::new(0),
                        stopping: AtomicBool::new(false),
                        join: Mutex::new(Some(handle)),
                    })
                }
                Err(error) => {
                    tracing::error!(%error, "could not start the fence watcher");
                    vk.destroy_semaphore(wake);
                    None
                }
            }
        })
        .as_ref()
}

fn wake(w: &Watcher) {
    if let Some(vk) = backend::get() {
        let mut signaled = w.signaled.lock().unwrap_or_else(|e| e.into_inner());
        let next = *signaled + 1;
        if vk.signal_semaphore(w.wake, next) {
            *signaled = next;
        }
    }
}

fn advance_fences_after_drain(
    fences: &mut [WatchedFence],
    mut read_value: impl FnMut(VkSemaphore) -> u64,
    drain: impl FnOnce(),
    mut publish: impl FnMut(usize, u64),
) {
    let advanced: Vec<(usize, u64)> = fences
        .iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            let now = read_value(entry.semaphore);
            (now > entry.seen).then_some((idx, now))
        })
        .collect();
    drain();
    for (idx, now) in advanced {
        let entry = &mut fences[idx];
        entry.seen = now;
        publish(entry.ptr, now);
    }
}

fn watch_loop() {
    crate::topology::pin_background_worker();
    let (Some(vk), Some(w)) = (backend::get(), watcher()) else {
        return;
    };
    loop {
        if w.stopping.load(Ordering::Acquire) {
            break;
        }
        let next_wake = *w.signaled.lock().unwrap_or_else(|e| e.into_inner()) + 1;
        if w.stopping.load(Ordering::Acquire) {
            break;
        }
        let (mut points, lanes) = {
            let mut state = w.state.lock().unwrap_or_else(|e| e.into_inner());
            state.submissions.append(&mut *w.incoming.lock().unwrap_or_else(|e| e.into_inner()));
            (state.begin_wait((w.wake, next_wake)), state.fences.len() + 1)
        };
        if !vk.wait_semaphores(&points, true, u64::MAX) {
            super::report_failure("fence watcher: vkWaitSemaphores failed", false);
            return;
        }
        let reached = &mut points[lanes..];
        for (clock, value) in reached.iter_mut() {
            *value = vk.semaphore_read(*clock).unwrap_or(0);
        }
        let (retired, finished) = {
            let mut state = w.state.lock().unwrap_or_else(|e| e.into_inner());
            let finished = state.take_completed_submissions(|clock, value| {
                reached.iter().any(|&(sem, now)| sem == clock && now >= value)
            });
            advance_fences_after_drain(
                &mut state.fences,
                |sem| vk.semaphore_value(sem),
                super::readback::drain_completed,
                |ptr, now| {
                    let f = fence(ptr as This);
                    f.value.fetch_max(now, Ordering::Release);
                    dispatch_events(f, now);
                },
            );
            (state.end_wait(), finished)
        };
        drop(finished);
        for sem in retired {
            vk.destroy_semaphore(sem);
        }
        if w.stopping.load(Ordering::Acquire) {
            break;
        }
    }
}

fn dispatch_events(f: &Fence, reached: u64) {
    let mut ready = Vec::new();
    {
        let mut events = f.events.lock().unwrap_or_else(|e| e.into_inner());
        events.retain(|(target, event)| {
            if *target <= reached {
                ready.push(event.clone());
                false
            } else {
                true
            }
        });
    }
    for event in ready {
        event.set();
    }
}

pub(crate) extern "win64" fn create(
    parent: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if !object::is(iid, &FENCE_IIDS) {
        return object::answer(FENCE, iid, None, out);
    }
    if out.is_null() {
        return object::S_FALSE;
    }
    let sem = match backend::get() {
        Some(vk) => match vk.create_timeline_semaphore(initial) {
            Some(s) => s,
            None => return E_OUTOFMEMORY,
        },
        None => VK_NULL_HANDLE,
    };
    let Some(at) = FENCE_ARENA.alloc(FENCE_SLOT, FENCE_SLOT) else {
        if let Some(vk) = backend::get() {
            vk.destroy_semaphore(sem);
        }
        return E_OUTOFMEMORY;
    };
    let ptr = at as *mut Fence;
    unsafe {
        ptr.write(Fence {
            object: Object::new(&FENCE_FUNCTIONS),
            value: AtomicU64::new(initial),
            flags,
            semaphore: sem,
            submitted_value: AtomicU64::new(initial),
            events: Mutex::new(Vec::new()),
            event_resolver: crate::device::event_resolver(parent),
        });
    }
    if sem != VK_NULL_HANDLE
        && let Some(w) = watcher()
    {
        w.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fences
            .push(WatchedFence { ptr: ptr as usize, semaphore: sem, seen: initial });
        wake(w);
    }
    object::answer(FENCE, iid, Some(ptr.cast()), out)
}

extern "win64" fn fence_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}

extern "win64" fn fence_release(this: This) -> u32 {
    let left = object::release_ref(this);
    if left == Some(0) {
        let f = fence(this);
        if f.semaphore != VK_NULL_HANDLE {
            let sem = if let Some(w) = watcher() {
                let now = w.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(this as usize, f.semaphore);
                wake(w);
                now
            } else {
                Some(f.semaphore)
            };
            if let Some(sem) = sem
                && let Some(vk) = backend::get()
            {
                vk.destroy_semaphore(sem);
            }
        }
    }
    left.unwrap_or(0)
}

extern "win64" fn completed(this: This) -> u64 {
    let f = fence(this);
    let mut val = f.value.load(Ordering::Acquire);
    if f.semaphore != VK_NULL_HANDLE
        && let Some(vk) = backend::get()
    {
        let hw = vk.semaphore_value(f.semaphore);
        if hw > val {
            publish(f, hw);
            val = hw;
        }
    }
    val
}

extern "win64" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let f = fence(this);
    let now = completed(this);
    if now >= value {
        if !event.is_null() {
            let Some(resolver) = f.event_resolver.as_ref() else {
                tracing::error!(
                    event_handle = event as usize,
                    "cannot resolve fence completion event"
                );
                return E_HANDLE;
            };
            let Some(resolved) = resolver.resolve_event(event) else {
                tracing::error!(
                    event_handle = event as usize,
                    "fence completion handle is not a live event"
                );
                return E_HANDLE;
            };
            resolved.set();
        }
        return S_OK;
    }
    if event.is_null() {
        if f.semaphore != VK_NULL_HANDLE
            && let Some(vk) = backend::get()
        {
            return wait_for_fence_value(f, value, || {
                if !vk.wait_semaphores(&[(f.semaphore, value)], false, u64::MAX) {
                    return None;
                }
                vk.semaphore_read(f.semaphore).ok()
            });
        }
        return E_INVALIDARG;
    }
    let Some(resolver) = f.event_resolver.as_ref() else {
        tracing::error!(
            event_handle = event as usize,
            "cannot resolve fence completion event"
        );
        return E_HANDLE;
    };
    let Some(resolved) = resolver.resolve_event(event) else {
        tracing::error!(
            event_handle = event as usize,
            "fence completion handle is not a live event"
        );
        return E_HANDLE;
    };
    f.events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((value, resolved));
    let after = completed(this);
    if after >= value {
        dispatch_events(f, after);
    } else if let Some(w) = watcher() {
        wake(w);
    }
    S_OK
}

fn wait_for_fence_value(f: &Fence, value: u64, wait: impl FnOnce() -> Option<u64>) -> HRESULT {
    let Some(reached) = wait() else {
        tracing::error!(fence_value = value, "unbounded fence wait failed before the requested value");
        return crate::d3d12x::dxgi::DEVICE_REMOVED;
    };
    if reached < value {
        tracing::error!(fence_value = value, reached, "unbounded fence wait returned before the requested value");
        return crate::d3d12x::dxgi::DEVICE_REMOVED;
    }
    publish(f, reached);
    S_OK
}

fn publish(f: &Fence, reached: u64) {
    super::readback::drain_completed();
    f.value.fetch_max(reached, Ordering::Release);
    dispatch_events(f, reached);
}

fn polled(address: u64) -> Option<FenceRef> {
    let at = (address as usize).checked_sub(std::mem::offset_of!(Fence, value))?;
    if !at.is_multiple_of(FENCE_SLOT) || FENCE_ARENA.handed(at, FENCE_SLOT) != Some(true) {
        return None;
    }
    let this = at as This;
    if !std::ptr::eq(object::table(this), FENCE_FUNCTIONS.0.as_ptr()) {
        return None;
    }
    FenceRef::live(this)
}

pub(crate) fn wait_polled(address: u64, target: u64) -> bool {
    let waited = polled(address).is_some_and(|held| {
        let f = fence(held.this());
        pengvin_probe::tally!(
            "title fence polls: recognized",
            target.saturating_sub(f.value.load(Ordering::Acquire))
        );
        wait_signaled(f, target)
    });
    if waited {
        pengvin_probe::tally!("title fence polls: signaled", 1);
    } else {
        pengvin_probe::tally!("title fence polls: fallback to Sleep(0)", 1);
    }
    waited
}

fn wait_signaled(f: &Fence, target: u64) -> bool {
    let Some(vk) = backend::initialized() else {
        return false;
    };
    let current = f.value.load(Ordering::Acquire);
    if target >= TITLE_COMPARES_BELOW || current >= TITLE_COMPARES_BELOW {
        return false;
    }
    if current >= target {
        return true;
    }
    if f.semaphore == VK_NULL_HANDLE
        || f.submitted_value.load(Ordering::Acquire) < target
        || !vk.wait_semaphores(&[(f.semaphore, target)], false, TITLE_LOOKS_EVERY_NS)
    {
        return false;
    }
    publish(f, vk.semaphore_value(f.semaphore).max(target));
    true
}

extern "win64" fn fence_signal(this: This, value: u64) -> HRESULT {
    crate::um::flush_at_queue_point();
    let f = fence(this);
    if f.semaphore != VK_NULL_HANDLE
        && let Some(vk) = backend::get()
        && value > vk.semaphore_value(f.semaphore)
    {
        if vk.signal_semaphore(f.semaphore, value) {
            f.submitted_value.fetch_max(value, Ordering::Release);
        }
        crate::d3d12x::queue::cpu_signaled();
    }
    f.value.fetch_max(value, Ordering::Release);
    dispatch_events(f, value);
    S_OK
}

extern "win64" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}

extern "win64" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

pub(crate) static FENCE_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = fence_query as *const ();
    f[2] = fence_release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = completed as *const ();
    f[9] = set_event_on_completion as *const ();
    f[10] = fence_signal as *const ();
    f[11] = creation_flags as *const ();
    f[12] = gpu_address as *const ();
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct TestFence {
        object: Object,
        final_releases: AtomicU64,
    }

    extern "win64" fn counting_release(this: This) -> u32 {
        let left = object::release_ref(this);
        if left == Some(0) {
            // SAFETY: only TestFence uses this vtable.
            let mock = unsafe { &*this.cast::<TestFence>() };
            mock.final_releases.fetch_add(1, Ordering::Relaxed);
        }
        left.unwrap_or(0)
    }

    static TEST_TABLE: Table<3> = Table([
        std::ptr::null(),
        object::add_ref as *const (),
        counting_release as *const (),
    ]);

    #[test]
    fn submitted_fence_survives_until_the_queue_clock_reaches_its_point() {
        let mock = TestFence {
            object: Object::new(&TEST_TABLE),
            final_releases: AtomicU64::new(0),
        };
        let this = &raw const mock.object;
        assert_eq!(object::add_ref(this), 1);
        let submitted = FenceRef::new(this);
        assert_eq!(counting_release(this), 1);
        let mut state = WatchState::default();
        let (clock, value) = (42, 7);
        state.submissions.push(SubmittedFences { _fences: vec![submitted], point: (clock, value) });
        assert_eq!(state.begin_wait((1, 1)), [(1, 1), (clock, value)]);
        assert!(state.end_wait().is_empty());
        assert!(state.take_completed_submissions(|_, _| false).is_empty());
        assert_eq!(mock.final_releases.load(Ordering::Relaxed), 0);
        let finished = state.take_completed_submissions(|sem, target| sem == clock && target == value);
        assert_eq!(finished.len(), 1);
        assert_eq!(mock.final_releases.load(Ordering::Relaxed), 0);
        drop(finished);
        assert_eq!(mock.final_releases.load(Ordering::Relaxed), 1);
    }

    const TEST_EVENT_HANDLE: usize = 1;

    fn test_fence(value: u64) -> (Fence, Arc<pengvin_linux::wait::Event>) {
        let event = Arc::new(pengvin_linux::wait::Event::new(true, false));
        let fence = Fence {
            object: Object::new(&FENCE_FUNCTIONS),
            value: AtomicU64::new(value),
            flags: 0,
            semaphore: VK_NULL_HANDLE,
            submitted_value: AtomicU64::new(value),
            events: Mutex::new(Vec::new()),
            event_resolver: Some(Arc::new(TestEventResolver(Arc::clone(&event)))),
        };
        (fence, event)
    }

    struct TestEventResolver(Arc<pengvin_linux::wait::Event>);

    impl crate::device::EventResolver for TestEventResolver {
        fn resolve_event(&self, handle: *mut c_void) -> Option<Arc<pengvin_linux::wait::Event>> {
            (handle as usize == TEST_EVENT_HANDLE).then(|| Arc::clone(&self.0))
        }
    }

    #[test]
    fn a_wait_on_a_fence_event_returns_natively() {
        let (f, event) = test_fence(1);
        let this = (&raw const f).cast_mut().cast();
        let handle = TEST_EVENT_HANDLE as *mut c_void;

        assert_eq!(set_event_on_completion(this, 3, handle), S_OK);
        assert!(!event.is_set());
        let waiter_event = Arc::clone(&event);
        let waiter = std::thread::spawn(move || waiter_event.wait(None));
        f.value.store(3, Ordering::Release);
        dispatch_events(&f, 3);
        assert!(waiter.join().unwrap());
        assert!(f.events.lock().unwrap().is_empty());

        event.reset();
        assert_eq!(set_event_on_completion(this, 2, handle), S_OK);
        assert!(event.is_set());
    }

    #[test]
    fn a_null_completion_event_waits_until_the_fence_reaches_its_value() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (f, _) = test_fence(1);
        let f = Arc::new(f);
        let (reach_tx, reach_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let waiter_fence = Arc::clone(&f);
        let waiter = std::thread::spawn(move || {
            let result = wait_for_fence_value(&waiter_fence, 3, || reach_rx.recv().ok());
            done_tx.send(result).unwrap();
        });

        assert!(done_rx.recv_timeout(Duration::from_millis(10)).is_err());
        reach_tx.send(3).unwrap();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(1)).unwrap(), S_OK);
        waiter.join().unwrap();
        assert_eq!(f.value.load(Ordering::Acquire), 3);
    }

    #[test]
    fn a_removed_fence_survives_the_wait_that_lists_it() {
        let mut state = WatchState {
            fences: vec![
                WatchedFence { ptr: 1, semaphore: 101, seen: 5 },
                WatchedFence { ptr: 2, semaphore: 102, seen: 7 },
            ],
            ..WatchState::default()
        };
        assert_eq!(state.begin_wait((100, 1)), [(100, 1), (101, 6), (102, 8)]);

        assert_eq!(state.remove(1, 101), None);
        assert_eq!(state.end_wait(), [101]);

        assert_eq!(state.begin_wait((100, 2)), [(100, 2), (102, 8)]);
        assert!(state.end_wait().is_empty());
        assert_eq!(state.remove(2, 102), Some(102));
    }

    #[test]
    fn advance_fences_samples_values_then_drains_then_publishes() {
        let mut fences = vec![
            WatchedFence { ptr: 10, semaphore: 101, seen: 5 },
            WatchedFence { ptr: 20, semaphore: 102, seen: 7 },
        ];
        let trace = std::cell::RefCell::new(Vec::new());
        advance_fences_after_drain(
            &mut fences,
            |sem| {
                trace.borrow_mut().push(format!("read:{sem}"));
                if sem == 101 { 6 } else { 7 }
            },
            || trace.borrow_mut().push("drain".to_string()),
            |ptr, now| trace.borrow_mut().push(format!("publish:{ptr}:{now}")),
        );
        assert_eq!(
            *trace.borrow(),
            vec!["read:101", "read:102", "drain", "publish:10:6"]
        );
        assert_eq!(fences[0].seen, 6);
        assert_eq!(fences[1].seen, 7);
    }
}
