#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, RwLock, Weak};
use pengvin_probe::{Mutex, MutexGuard};
use pengvin_linux::wait::{self, Ended, Event, Semaphore, Waitable};

use crate::time::monotonic_deadline_ms;

pub type HANDLE = *mut c_void;
pub type BOOL = i32;

pub const FALSE: BOOL = 0;
pub const TRUE: BOOL = 1;

pub const INVALID_HANDLE_VALUE: HANDLE = usize::MAX as HANDLE;
pub const CURRENT_PROCESS_HANDLE: HANDLE = (-1isize) as HANDLE;
pub const CURRENT_THREAD_HANDLE: HANDLE = (-2isize) as HANDLE;

pub const WAIT_OBJECT_0: u32 = 0x0000_0000;
pub const WAIT_ABANDONED: u32 = 0x0000_0080;
pub const WAIT_ABANDONED_0: u32 = 0x0000_0080;
pub const WAIT_IO_COMPLETION: u32 = 0x0000_00C0;
pub const WAIT_TIMEOUT: u32 = 0x0000_0102;
pub const WAIT_FAILED: u32 = 0xFFFF_FFFF;
pub const MAXIMUM_WAIT_OBJECTS: u32 = 64;

pub const CREATE_EVENT_MANUAL_RESET: u32 = 0x0000_0001;
pub const CREATE_EVENT_INITIAL_SET: u32 = 0x0000_0002;

pub const CONDITION_VARIABLE_LOCKMODE_SHARED: u32 = 0x0000_0001;

pub const DUPLICATE_CLOSE_SOURCE: u32 = 0x0000_0001;
pub const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;

const ERROR_SUCCESS: u32 = 0;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_NOT_OWNER: u32 = 288;
const ERROR_TOO_MANY_POSTS: u32 = 298;
const ERROR_TIMEOUT: u32 = 1460;

const FUTEX_WAIT_PRIVATE: libc::c_int = libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG;
const FUTEX_WAKE_PRIVATE: libc::c_int = libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG;
const FUTEX_WAIT_BITSET_PRIVATE: libc::c_int = libc::FUTEX_WAIT_BITSET | libc::FUTEX_PRIVATE_FLAG;
const FUTEX_BITSET_MATCH_ANY: u32 = 0xFFFF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FutexWaitResult {
    Woken,
    Again,
    TimedOut,
    Interrupted,
}

#[inline]
fn errno() -> libc::c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

#[inline]
pub(crate) fn futex_wait(
    word: &AtomicU32,
    expected: u32,
    deadline: Option<&libc::timespec>,
) -> FutexWaitResult {
    let rc = match deadline {
        None => {
            // SAFETY: `word` is a valid 4-byte aligned `AtomicU32`.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    word as *const AtomicU32,
                    FUTEX_WAIT_PRIVATE,
                    expected,
                    ptr::null::<libc::timespec>(),
                    ptr::null::<u32>(),
                    0u32,
                )
            }
        }
        Some(ts) => {
            // SAFETY: `word` is a valid 4-byte aligned `AtomicU32`, `ts` is a
            // valid absolute `CLOCK_MONOTONIC` timeout for `FUTEX_WAIT_BITSET`.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    word as *const AtomicU32,
                    FUTEX_WAIT_BITSET_PRIVATE,
                    expected,
                    ts as *const libc::timespec,
                    ptr::null::<u32>(),
                    FUTEX_BITSET_MATCH_ANY,
                )
            }
        }
    };
    if rc == 0 {
        return FutexWaitResult::Woken;
    }
    match errno() {
        libc::EAGAIN => FutexWaitResult::Again,
        libc::ETIMEDOUT => FutexWaitResult::TimedOut,
        libc::EINTR => FutexWaitResult::Interrupted,
        _ => FutexWaitResult::Again,
    }
}

#[inline]
pub(crate) fn futex_wake(word: &AtomicU32, count: i32) -> i32 {
    // SAFETY: `word` is a valid 4-byte aligned `AtomicU32`.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word as *const AtomicU32,
            FUTEX_WAKE_PRIVATE,
            count,
            ptr::null::<libc::timespec>(),
            ptr::null::<u32>(),
            0u32,
        )
    };
    if rc < 0 { 0 } else { rc as i32 }
}

#[derive(Debug)]
pub(crate) enum WaitableState {
    Event(Arc<Event>),
    Semaphore(Semaphore),
    Mutex(wait::Mutex),
    Thread { exited: Event, code: AtomicU32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjectKind {
    Event,
    Semaphore,
    Mutex,
    Thread,
}

impl WaitableState {
    fn kind(&self) -> ObjectKind {
        match self {
            WaitableState::Event(_) => ObjectKind::Event,
            WaitableState::Semaphore(_) => ObjectKind::Semaphore,
            WaitableState::Mutex(_) => ObjectKind::Mutex,
            WaitableState::Thread { .. } => ObjectKind::Thread,
        }
    }

    pub(crate) fn thread() -> Self {
        WaitableState::Thread { exited: Event::new(true, false), code: AtomicU32::new(0) }
    }

    fn takes(&self) -> bool {
        match self {
            WaitableState::Event(event) => !event.is_manual_reset(),
            WaitableState::Semaphore(_) | WaitableState::Mutex(_) => true,
            WaitableState::Thread { .. } => false,
        }
    }

    fn waitable(&self) -> &dyn Waitable {
        match self {
            WaitableState::Event(event) => &**event,
            WaitableState::Semaphore(semaphore) => semaphore,
            WaitableState::Mutex(mutex) => mutex,
            WaitableState::Thread { exited, .. } => exited,
        }
    }
}

pub(crate) struct WaitableObject {
    state: WaitableState,
}

impl WaitableObject {
    pub(crate) fn new(state: WaitableState) -> Arc<Self> {
        Arc::new(Self { state })
    }

    fn state(&self) -> &WaitableState {
        &self.state
    }

    pub(crate) fn signal_thread_exit(&self, exit_code: u32) {
        if let WaitableState::Thread { exited, code } = &self.state {
            code.store(exit_code, Ordering::Release);
            exited.set();
        }
    }

    pub(crate) fn thread_exit_code(&self) -> Option<u32> {
        match &self.state {
            WaitableState::Thread { exited, code } => exited.is_set().then(|| code.load(Ordering::Acquire)),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) enum HandleEntry {
    Waitable(Arc<WaitableObject>),
    Thread(Arc<crate::thread::ThreadObj>),
    External(Arc<dyn Any + Send + Sync>),
}

impl HandleEntry {
    fn waitable(&self) -> Option<Arc<WaitableObject>> {
        match self {
            HandleEntry::Waitable(obj) => Some(Arc::clone(obj)),
            HandleEntry::Thread(t) => Some(Arc::clone(&t.waitable)),
            HandleEntry::External(_) => None,
        }
    }
}

struct HandleSlot {
    /// 11-bit generation (1..=2047) so handles stay positive 31-bit values and
    /// stale closed handles are rejected.
    generation: u32,
    entry: Option<HandleEntry>,
}

struct HandleTable {
    slots: Vec<HandleSlot>,
    free: Vec<usize>,
}

impl HandleTable {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }

    fn encode(idx: usize, generation: u32) -> HANDLE {
        let raw = ((generation & 0x7FF) << 20) | ((((idx + 1) as u32) & 0x3_FFFF) << 2);
        raw as usize as HANDLE
    }

    fn decode(h: HANDLE) -> Option<(usize, u32)> {
        let raw = h as usize;
        if raw == 0 || (raw & 3) != 0 || raw >= (1usize << 31) {
            return None;
        }
        let raw32 = raw as u32;
        let idx_plus_1 = (raw32 >> 2) & 0x3_FFFF;
        if idx_plus_1 == 0 {
            return None;
        }
        let generation = (raw32 >> 20) & 0x7FF;
        if generation == 0 {
            return None;
        }
        Some(((idx_plus_1 - 1) as usize, generation))
    }

    fn insert(&mut self, entry: HandleEntry) -> Option<HANDLE> {
        if let Some(idx) = self.free.pop() {
            let slot = &mut self.slots[idx];
            slot.entry = Some(entry);
            return Some(Self::encode(idx, slot.generation));
        }
        if self.slots.len() >= 0x3_FFFE {
            return None;
        }
        let idx = self.slots.len();
        self.slots.push(HandleSlot {
            generation: 1,
            entry: Some(entry),
        });
        Some(Self::encode(idx, 1))
    }

    fn get(&self, h: HANDLE) -> Option<HandleEntry> {
        let (idx, generation) = Self::decode(h)?;
        let slot = self.slots.get(idx)?;
        if slot.generation != generation {
            return None;
        }
        slot.entry.clone()
    }

    fn remove(&mut self, h: HANDLE) -> Option<HandleEntry> {
        let (idx, generation) = Self::decode(h)?;
        let slot = self.slots.get_mut(idx)?;
        if slot.generation != generation || slot.entry.is_none() {
            return None;
        }
        let entry = slot.entry.take();
        slot.generation = (slot.generation % 0x7FF) + 1;
        self.free.push(idx);
        entry
    }
}

static HANDLES: RwLock<HandleTable> = RwLock::new(HandleTable::new());
static NAMED_OBJECTS: LazyLock<Mutex<HashMap<String, Weak<WaitableObject>>>> =
    LazyLock::new(Default::default);

pub(crate) fn insert_handle(entry: HandleEntry) -> Option<HANDLE> {
    let mut table = HANDLES.write().unwrap_or_else(|e| e.into_inner());
    table.insert(entry)
}

pub(crate) fn lookup_handle(h: HANDLE) -> Option<HandleEntry> {
    let table = HANDLES.read().unwrap_or_else(|e| e.into_inner());
    table.get(h)
}

pub(crate) fn lookup_thread_handle(h: HANDLE) -> Option<Arc<crate::thread::ThreadObj>> {
    match lookup_handle(h)? {
        HandleEntry::Thread(t) => Some(t),
        HandleEntry::Waitable(_) | HandleEntry::External(_) => None,
    }
}

fn lookup_waitable(h: HANDLE) -> Option<Arc<WaitableObject>> {
    lookup_handle(h)?.waitable()
}

pub fn register_external_handle<T: Send + Sync + 'static>(obj: Arc<T>) -> Option<HANDLE> {
    insert_handle(HandleEntry::External(obj))
}

pub fn lookup_external_handle<T: Send + Sync + 'static>(h: HANDLE) -> Option<Arc<T>> {
    match lookup_handle(h)? {
        HandleEntry::External(ext) => Arc::downcast::<T>(ext).ok(),
        HandleEntry::Waitable(_) | HandleEntry::Thread(_) => None,
    }
}

thread_local! {
    static OWNED_MUTEXES: RefCell<Vec<Weak<WaitableObject>>> = const { RefCell::new(Vec::new()) };
}

fn record_owned_mutex(obj: &Arc<WaitableObject>) {
    OWNED_MUTEXES.with(|list| {
        let mut list = list.borrow_mut();
        if list.len() >= 16 {
            list.retain(|w| w.strong_count() > 0);
        }
        list.push(Arc::downgrade(obj));
    });
}

fn remove_owned_mutex(obj: &Arc<WaitableObject>) {
    let target = Arc::as_ptr(obj);
    OWNED_MUTEXES.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(pos) = list.iter().position(|w| w.as_ptr() == target) {
            list.swap_remove(pos);
        }
    });
}

pub(crate) fn abandon_current_thread_mutexes(tid: u32) {
    let owned: Vec<Weak<WaitableObject>> = OWNED_MUTEXES.with(|list| std::mem::take(&mut *list.borrow_mut()));
    for obj in owned.iter().filter_map(Weak::upgrade) {
        if let WaitableState::Mutex(mutex) = obj.state() {
            mutex.abandon(tid);
        }
    }
}

/// # Safety
///
/// If non-null, `ptr` must point to a NUL-terminated byte string.
unsafe fn decode_ansi_name(ptr: *const u8) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees NUL-terminated string.
    let cstr = unsafe { std::ffi::CStr::from_ptr(ptr.cast()) };
    let bytes = cstr.to_bytes();
    if bytes.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// # Safety
///
/// If non-null, `ptr` must point to a NUL-terminated UTF-16 string.
pub(crate) unsafe fn decode_wide_name(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: caller guarantees NUL-terminated UTF-16 string.
    while unsafe { ptr.add(len).read_unaligned() } != 0 {
        len += 1;
    }
    if len == 0 {
        return None;
    }
    let mut units = Vec::with_capacity(len);
    for i in 0..len {
        // SAFETY: `i < len`, all units are before the NUL terminator.
        units.push(unsafe { ptr.add(i).read_unaligned() });
    }
    Some(String::from_utf16_lossy(&units))
}

fn create_named_or_anonymous(
    name: Option<String>,
    expected_kind: ObjectKind,
    make: impl FnOnce() -> WaitableState,
) -> (HANDLE, bool) {
    if let Some(name) = name {
        let mut map = NAMED_OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&name).and_then(Weak::upgrade) {
            let kind = existing.state().kind();
            if kind != expected_kind {
                crate::thread::set_last_error(ERROR_INVALID_HANDLE);
                return (ptr::null_mut(), false);
            }
            let Some(h) = insert_handle(HandleEntry::Waitable(existing)) else {
                crate::thread::set_last_error(ERROR_INVALID_HANDLE);
                return (ptr::null_mut(), false);
            };
            crate::thread::set_last_error(ERROR_ALREADY_EXISTS);
            return (h, false);
        }
        let obj = WaitableObject::new(make());
        let Some(h) = insert_handle(HandleEntry::Waitable(Arc::clone(&obj))) else {
            crate::thread::set_last_error(ERROR_INVALID_HANDLE);
            return (ptr::null_mut(), false);
        };
        map.insert(name, Arc::downgrade(&obj));
        crate::thread::set_last_error(ERROR_SUCCESS);
        return (h, true);
    }
    let obj = WaitableObject::new(make());
    let Some(h) = insert_handle(HandleEntry::Waitable(obj)) else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return (ptr::null_mut(), false);
    };
    crate::thread::set_last_error(ERROR_SUCCESS);
    (h, true)
}

pub extern "win64" fn CloseHandle(hObject: HANDLE) -> BOOL {
    if hObject == CURRENT_PROCESS_HANDLE || hObject == CURRENT_THREAD_HANDLE {
        return TRUE;
    }
    let removed = {
        let mut table = HANDLES.write().unwrap_or_else(|e| e.into_inner());
        table.remove(hObject)
    };
    if removed.is_some() {
        TRUE
    } else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        FALSE
    }
}

/// # Safety
///
/// `lpTargetHandle` must be null or point to a writable [`HANDLE`].
pub unsafe extern "win64" fn DuplicateHandle(
    hSourceProcessHandle: HANDLE,
    hSourceHandle: HANDLE,
    hTargetProcessHandle: HANDLE,
    lpTargetHandle: *mut HANDLE,
    _dwDesiredAccess: u32,
    _bInheritHandle: BOOL,
    dwOptions: u32,
) -> BOOL {
    let is_cur = |p: HANDLE| p == CURRENT_PROCESS_HANDLE || p.is_null();
    if !is_cur(hSourceProcessHandle) || !is_cur(hTargetProcessHandle) {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    }
    let entry = if hSourceHandle == CURRENT_THREAD_HANDLE {
        HandleEntry::Thread(crate::thread::current_thread_object())
    } else {
        let Some(e) = lookup_handle(hSourceHandle) else {
            crate::thread::set_last_error(ERROR_INVALID_HANDLE);
            return FALSE;
        };
        e
    };
    if dwOptions & DUPLICATE_CLOSE_SOURCE != 0 {
        let _ = CloseHandle(hSourceHandle);
    }
    if lpTargetHandle.is_null() {
        return TRUE;
    }
    let Some(dup) = insert_handle(entry) else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    // SAFETY: caller guarantees `lpTargetHandle` is writable.
    unsafe { lpTargetHandle.write_unaligned(dup) };
    TRUE
}

/// # Safety
///
/// `lpName` must be null or a valid NUL-terminated byte string.
pub unsafe extern "win64" fn CreateEventA(
    _lpEventAttributes: *const c_void,
    bManualReset: BOOL,
    bInitialState: BOOL,
    lpName: *const u8,
) -> HANDLE {
    // SAFETY: caller guarantees `lpName` is null or NUL-terminated.
    let name = unsafe { decode_ansi_name(lpName) };
    create_named_or_anonymous(name, ObjectKind::Event, || {
        WaitableState::Event(Arc::new(Event::new(bManualReset != 0, bInitialState != 0)))
    })
    .0
}

/// # Safety
///
/// `lpName` must be null or a valid NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn CreateEventW(
    _lpEventAttributes: *const c_void,
    bManualReset: BOOL,
    bInitialState: BOOL,
    lpName: *const u16,
) -> HANDLE {
    // SAFETY: caller guarantees `lpName` is null or NUL-terminated UTF-16.
    let name = unsafe { decode_wide_name(lpName) };
    create_named_or_anonymous(name, ObjectKind::Event, || {
        WaitableState::Event(Arc::new(Event::new(bManualReset != 0, bInitialState != 0)))
    })
    .0
}

/// # Safety
///
/// `lpName` must be null or a valid NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn CreateEventExW(
    lpEventAttributes: *const c_void,
    lpName: *const u16,
    dwFlags: u32,
    _dwDesiredAccess: u32,
) -> HANDLE {
    if dwFlags & !(CREATE_EVENT_MANUAL_RESET | CREATE_EVENT_INITIAL_SET) != 0 {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    }
    let manual = BOOL::from((dwFlags & CREATE_EVENT_MANUAL_RESET) != 0);
    let initial = BOOL::from((dwFlags & CREATE_EVENT_INITIAL_SET) != 0);
    // SAFETY: same contract as `CreateEventW`.
    unsafe { CreateEventW(lpEventAttributes, manual, initial, lpName) }
}

pub extern "win64" fn SetEvent(hEvent: HANDLE) -> BOOL {
    match lookup_waitable(hEvent).as_deref().map(WaitableObject::state) {
        Some(WaitableState::Event(event)) => {
            event.set();
            TRUE
        }
        _ => {
            crate::thread::set_last_error(ERROR_INVALID_HANDLE);
            FALSE
        }
    }
}

pub extern "win64" fn ResetEvent(hEvent: HANDLE) -> BOOL {
    match lookup_waitable(hEvent).as_deref().map(WaitableObject::state) {
        Some(WaitableState::Event(event)) => {
            event.reset();
            TRUE
        }
        _ => {
            crate::thread::set_last_error(ERROR_INVALID_HANDLE);
            FALSE
        }
    }
}

pub fn resolve_event(handle: HANDLE) -> Option<Arc<Event>> {
    match lookup_waitable(handle)?.state() {
        WaitableState::Event(event) => Some(Arc::clone(event)),
        _ => None,
    }
}

/// # Safety
///
/// `lpName` must be null or a valid NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn CreateSemaphoreW(
    _lpSemaphoreAttributes: *const c_void,
    lInitialCount: i32,
    lMaximumCount: i32,
    lpName: *const u16,
) -> HANDLE {
    if lMaximumCount <= 0 || lInitialCount < 0 || lInitialCount > lMaximumCount {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `lpName` is null or NUL-terminated UTF-16.
    let name = unsafe { decode_wide_name(lpName) };
    create_named_or_anonymous(name, ObjectKind::Semaphore, || {
        WaitableState::Semaphore(Semaphore::new(lInitialCount as u32, lMaximumCount as u32))
    })
    .0
}

/// # Safety
///
/// `lpName` must be null or a valid NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn CreateSemaphoreExW(
    lpSemaphoreAttributes: *const c_void,
    lInitialCount: i32,
    lMaximumCount: i32,
    lpName: *const u16,
    dwFlags: u32,
    _dwDesiredAccess: u32,
) -> HANDLE {
    if dwFlags != 0 {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return ptr::null_mut();
    }
    // SAFETY: same contract as `CreateSemaphoreW`.
    unsafe { CreateSemaphoreW(lpSemaphoreAttributes, lInitialCount, lMaximumCount, lpName) }
}

/// # Safety
///
/// `lpPreviousCount` must be null or point to a writable `i32`.
pub unsafe extern "win64" fn ReleaseSemaphore(
    hSemaphore: HANDLE,
    lReleaseCount: i32,
    lpPreviousCount: *mut i32,
) -> BOOL {
    if lReleaseCount <= 0 {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let Some(obj) = lookup_waitable(hSemaphore) else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    let WaitableState::Semaphore(semaphore) = obj.state() else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    let Some(prev) = semaphore.release(lReleaseCount as u32) else {
        crate::thread::set_last_error(ERROR_TOO_MANY_POSTS);
        return FALSE;
    };
    if !lpPreviousCount.is_null() {
        // SAFETY: caller guarantees `lpPreviousCount` is writable.
        unsafe { lpPreviousCount.write_unaligned(prev as i32) };
    }
    TRUE
}

fn create_mutex_common(bInitialOwner: BOOL, name: Option<String>) -> HANDLE {
    let initial = bInitialOwner != 0;
    let (handle, created) = create_named_or_anonymous(name, ObjectKind::Mutex, || {
        WaitableState::Mutex(wait::Mutex::new(initial))
    });
    if created
        && initial
        && let Some(obj) = lookup_waitable(handle)
    {
        record_owned_mutex(&obj);
    }
    handle
}

/// # Safety
///
/// `lpName` must be null or a valid NUL-terminated byte string.
pub unsafe extern "win64" fn CreateMutexA(
    _lpMutexAttributes: *const c_void,
    bInitialOwner: BOOL,
    lpName: *const u8,
) -> HANDLE {
    // SAFETY: caller guarantees `lpName` is null or NUL-terminated.
    let name = unsafe { decode_ansi_name(lpName) };
    create_mutex_common(bInitialOwner, name)
}

/// # Safety
///
/// `lpName` must be null or a valid NUL-terminated UTF-16 string.
pub unsafe extern "win64" fn CreateMutexW(
    _lpMutexAttributes: *const c_void,
    bInitialOwner: BOOL,
    lpName: *const u16,
) -> HANDLE {
    // SAFETY: caller guarantees `lpName` is null or NUL-terminated UTF-16.
    let name = unsafe { decode_wide_name(lpName) };
    create_mutex_common(bInitialOwner, name)
}

pub extern "win64" fn ReleaseMutex(hMutex: HANDLE) -> BOOL {
    let Some(obj) = lookup_waitable(hMutex) else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    let WaitableState::Mutex(mutex) = obj.state() else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return FALSE;
    };
    match mutex.release() {
        Ok(freed) => {
            if freed {
                remove_owned_mutex(&obj);
            }
            TRUE
        }
        Err(wait::NotOwner) => {
            crate::thread::set_last_error(ERROR_NOT_OWNER);
            FALSE
        }
    }
}

pub extern "win64" fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: u32) -> u32 {
    WaitForSingleObjectEx(hHandle, dwMilliseconds, FALSE)
}

pub extern "win64" fn WaitForSingleObjectEx(
    hHandle: HANDLE,
    dwMilliseconds: u32,
    bAlertable: BOOL,
) -> u32 {
    let Some(obj) = lookup_waitable(hHandle) else {
        crate::thread::set_last_error(ERROR_INVALID_HANDLE);
        return WAIT_FAILED;
    };
    match wait_objects(&[Some(obj)], &[hHandle as u64], false, dwMilliseconds, bAlertable != 0) {
        WAIT_ABANDONED_0 => WAIT_ABANDONED,
        result => result,
    }
}

/// # Safety
///
/// `lpHandles` must point to `nCount` readable [`HANDLE`] values (or be null,
/// in which case `WAIT_FAILED` is returned).
pub unsafe extern "win64" fn WaitForMultipleObjects(
    nCount: u32,
    lpHandles: *const HANDLE,
    bWaitAll: BOOL,
    dwMilliseconds: u32,
) -> u32 {
    // SAFETY: same contract as `WaitForMultipleObjectsEx`.
    unsafe { WaitForMultipleObjectsEx(nCount, lpHandles, bWaitAll, dwMilliseconds, FALSE) }
}

/// # Safety
///
/// `lpHandles` must point to `nCount` readable [`HANDLE`] values (or be null,
/// in which case `WAIT_FAILED` is returned).
pub unsafe extern "win64" fn WaitForMultipleObjectsEx(
    nCount: u32,
    lpHandles: *const HANDLE,
    bWaitAll: BOOL,
    dwMilliseconds: u32,
    bAlertable: BOOL,
) -> u32 {
    if nCount == 0 || nCount > MAXIMUM_WAIT_OBJECTS || lpHandles.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return WAIT_FAILED;
    }
    let count = nCount as usize;
    let mut held: [Option<Arc<WaitableObject>>; MAX_OBJECTS] = [const { None }; MAX_OBJECTS];
    let mut names = [0u64; MAX_OBJECTS];
    for (i, slot) in held[..count].iter_mut().enumerate() {
        // SAFETY: caller guarantees `lpHandles` has `nCount` readable entries.
        let h = unsafe { lpHandles.add(i).read_unaligned() };
        names[i] = h as u64;
        let Some(obj) = lookup_waitable(h) else {
            crate::thread::set_last_error(ERROR_INVALID_HANDLE);
            return WAIT_FAILED;
        };
        *slot = Some(obj);
    }
    let objs = &held[..count];
    if bWaitAll != 0 {
        // Windows refuses one object twice in a wait on all.
        let mut seen = [ptr::null::<WaitableObject>(); MAX_OBJECTS];
        for (at, obj) in seen.iter_mut().zip(objs.iter().flatten()) {
            *at = Arc::as_ptr(obj);
        }
        let seen = &mut seen[..count];
        seen.sort_unstable();
        if seen.windows(2).any(|pair| pair[0] == pair[1]) {
            crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
            return WAIT_FAILED;
        }
    }
    wait_objects(objs, &names[..count], bWaitAll != 0, dwMilliseconds, bAlertable != 0)
}

fn wait_objects(objs: &[Option<Arc<WaitableObject>>], names: &[u64], all: bool, dwMilliseconds: u32, alertable: bool) -> u32 {
    let tid = crate::thread::GetCurrentThreadId();
    let mut waitables: [&dyn Waitable; MAX_OBJECTS] = [&NEVER; MAX_OBJECTS];
    let mut owned_before = [false; MAX_OBJECTS];
    let mut taking = 0;
    for ((slot, owned), obj) in waitables.iter_mut().zip(&mut owned_before).zip(objs.iter().flatten()) {
        *slot = obj.state().waitable();
        *owned = matches!(obj.state(), WaitableState::Mutex(m) if m.owner() == tid);
        taking += usize::from(obj.state().takes());
    }
    let waitables = &waitables[..objs.len()];
    if all && taking >= 2 {
        count_wait_all_taking(objs.len(), taking);
    }
    let me = alertable.then(crate::thread::current_thread_object);
    let alert = me.as_ref().map(|t| &t.apc as &dyn Waitable);
    let timeout = (dwMilliseconds != crate::time::INFINITE).then(|| std::time::Duration::from_millis(u64::from(dwMilliseconds)));
    let ended = wait::wait_named(waitables, names, all, alert, timeout);
    for (obj, before) in objs.iter().flatten().zip(owned_before) {
        if !before && matches!(obj.state(), WaitableState::Mutex(m) if m.owner() == tid) {
            record_owned_mutex(obj);
        }
    }
    match ended {
        Ended::Object { index, abandoned: false } => WAIT_OBJECT_0 + index as u32,
        Ended::Object { index, abandoned: true } => WAIT_ABANDONED_0 + index as u32,
        Ended::All { abandoned: false } => WAIT_OBJECT_0,
        Ended::All { abandoned: true } => WAIT_ABANDONED_0,
        Ended::Alert => {
            if let Some(me) = me {
                me.apc.deliver();
            }
            WAIT_IO_COMPLETION
        }
        Ended::TimedOut => WAIT_TIMEOUT,
    }
}

static NEVER: Event = Event::new(true, false);

const MAX_OBJECTS: usize = MAXIMUM_WAIT_OBJECTS as usize;

static WAIT_ALL_TAKING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn wait_all_taking() -> u64 {
    WAIT_ALL_TAKING.load(Ordering::Relaxed)
}

fn count_wait_all_taking(objects: usize, taking: usize) {
    let n = WAIT_ALL_TAKING.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(
            waits = n,
            objects,
            taking,
            "a wait on all of two or more objects that take something when it ends (auto-reset events, semaphores, mutexes)"
        );
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SRWLOCK {
    pub Ptr: *mut c_void,
}

pub const SRWLOCK_INIT: SRWLOCK = SRWLOCK {
    Ptr: ptr::null_mut(),
};

/// Inline 8-byte representation of [`SRWLOCK`]:
/// - `state`:
///   - bit 0: `SRW_EXCL` (exclusive writer holds the lock)
///   - bit 1: `SRW_READER_WAIT` (at least one reader is sleeping on `state`)
///   - bits 2..15: waiting writer count (prevents writer starvation and ensures
///     consecutive waiting writers always wake the next writer)
///   - bits 16..31: active reader count
/// - `writer_seq`: separate futex channel for waiting writers
#[repr(C)]
struct SrwRepr {
    state: AtomicU32,
    writer_seq: AtomicU32,
}

const _: () = assert!(size_of::<SRWLOCK>() == size_of::<SrwRepr>());
const _: () = assert!(align_of::<SRWLOCK>() >= align_of::<SrwRepr>());

const SRW_EXCL: u32 = 1 << 0;
const SRW_READER_WAIT: u32 = 1 << 1;
const SRW_WRITER_WAIT_ONE: u32 = 1 << 2;
const SRW_WRITER_WAIT_MASK: u32 = 0x3FFF << 2; // bits 2..15
const SRW_READER_ONE: u32 = 1 << 16;
const SRW_READER_MASK: u32 = 0xFFFF << 16; // bits 16..31
const SRW_HELD_MASK: u32 = SRW_EXCL | SRW_READER_MASK;

#[inline]
unsafe fn srw_repr<'a>(srw: *mut SRWLOCK) -> &'a SrwRepr {
    // SAFETY: `SRWLOCK` has identical size (8) and >= alignment as `SrwRepr`;
    // caller guarantees `srw` points to a valid live `SRWLOCK`.
    unsafe { &*(srw as *const SrwRepr) }
}

/// # Safety
///
/// `SRWLock` must point to a writable [`SRWLOCK`].
pub unsafe extern "win64" fn InitializeSRWLock(SRWLock: *mut SRWLOCK) {
    if SRWLock.is_null() {
        return;
    }
    // SAFETY: caller guarantees `SRWLock` is valid and writable.
    let repr = unsafe { srw_repr(SRWLock) };
    repr.state.store(0, Ordering::Relaxed);
    repr.writer_seq.store(0, Ordering::Relaxed);
}

/// # Safety
///
/// `SRWLock` must point to a valid [`SRWLOCK`].
pub unsafe extern "win64" fn AcquireSRWLockExclusive(SRWLock: *mut SRWLOCK) {
    // SAFETY: caller guarantees `SRWLock` is valid.
    let repr = unsafe { srw_repr(SRWLock) };
    if repr
        .state
        .compare_exchange(0, SRW_EXCL, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        return;
    }

    repr.state.fetch_add(SRW_WRITER_WAIT_ONE, Ordering::SeqCst);
    let _waiting = pengvin_probe::waiting(pengvin_probe::Wait::SrwLock, 0, SRWLock as usize);
    loop {
        let seq = repr.writer_seq.load(Ordering::SeqCst);
        let s = repr.state.load(Ordering::SeqCst);
        if (s & SRW_HELD_MASK) == 0 {
            let next = (s - SRW_WRITER_WAIT_ONE) | SRW_EXCL;
            if repr
                .state
                .compare_exchange_weak(s, next, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return;
            }
            continue;
        }
        let _ = futex_wait(&repr.writer_seq, seq, None);
    }
}

/// # Safety
///
/// `SRWLock` must point to a valid [`SRWLOCK`].
pub unsafe extern "win64" fn TryAcquireSRWLockExclusive(SRWLock: *mut SRWLOCK) -> u8 {
    // SAFETY: caller guarantees `SRWLock` is valid.
    let repr = unsafe { srw_repr(SRWLock) };
    let mut s = repr.state.load(Ordering::Relaxed);
    loop {
        if (s & SRW_HELD_MASK) != 0 {
            return 0;
        }
        match repr.state.compare_exchange_weak(
            s,
            s | SRW_EXCL,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => return 1,
            Err(cur) => s = cur,
        }
    }
}

/// # Safety
///
/// `SRWLock` must point to a valid [`SRWLOCK`] currently held exclusively by
/// the calling thread.
pub unsafe extern "win64" fn ReleaseSRWLockExclusive(SRWLock: *mut SRWLOCK) {
    // SAFETY: caller guarantees `SRWLock` is valid.
    let repr = unsafe { srw_repr(SRWLock) };
    if repr
        .state
        .compare_exchange(SRW_EXCL, 0, Ordering::Release, Ordering::Relaxed)
        .is_ok()
    {
        return;
    }

    let mut s = repr.state.load(Ordering::Acquire);
    loop {
        if (s & SRW_WRITER_WAIT_MASK) != 0 {
            let next = s & !SRW_EXCL;
            match repr
                .state
                .compare_exchange_weak(s, next, Ordering::SeqCst, Ordering::Relaxed)
            {
                Ok(_) => {
                    repr.writer_seq.fetch_add(1, Ordering::SeqCst);
                    futex_wake(&repr.writer_seq, 1);
                    return;
                }
                Err(cur) => s = cur,
            }
        } else {
            let wake_readers = (s & SRW_READER_WAIT) != 0;
            let next = s & !(SRW_EXCL | SRW_READER_WAIT);
            match repr
                .state
                .compare_exchange_weak(s, next, Ordering::SeqCst, Ordering::Relaxed)
            {
                Ok(_) => {
                    if wake_readers {
                        futex_wake(&repr.state, i32::MAX);
                    }
                    return;
                }
                Err(cur) => s = cur,
            }
        }
    }
}

/// # Safety
///
/// `SRWLock` must point to a valid [`SRWLOCK`].
pub unsafe extern "win64" fn AcquireSRWLockShared(SRWLock: *mut SRWLOCK) {
    // SAFETY: caller guarantees `SRWLock` is valid.
    let repr = unsafe { srw_repr(SRWLock) };
    let mut s = repr.state.load(Ordering::Relaxed);
    let mut waiting = None;
    loop {
        if (s & (SRW_EXCL | SRW_WRITER_WAIT_MASK)) == 0 {
            debug_assert!(s < SRW_READER_MASK, "SRWLOCK reader count overflow");
            match repr.state.compare_exchange_weak(
                s,
                s + SRW_READER_ONE,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(cur) => {
                    s = cur;
                    continue;
                }
            }
        }
        let wait_val = s | SRW_READER_WAIT;
        if (s & SRW_READER_WAIT) == 0
            && let Err(cur) =
                repr.state
                    .compare_exchange_weak(s, wait_val, Ordering::Relaxed, Ordering::Relaxed)
        {
            s = cur;
            continue;
        }
        waiting.get_or_insert_with(|| pengvin_probe::waiting(pengvin_probe::Wait::SrwLock, 0, SRWLock as usize));
        let _ = futex_wait(&repr.state, wait_val, None);
        s = repr.state.load(Ordering::Relaxed);
    }
}

/// # Safety
///
/// `SRWLock` must point to a valid [`SRWLOCK`].
pub unsafe extern "win64" fn TryAcquireSRWLockShared(SRWLock: *mut SRWLOCK) -> u8 {
    // SAFETY: caller guarantees `SRWLock` is valid.
    let repr = unsafe { srw_repr(SRWLock) };
    let mut s = repr.state.load(Ordering::Relaxed);
    loop {
        if (s & (SRW_EXCL | SRW_WRITER_WAIT_MASK)) != 0 {
            return 0;
        }
        match repr.state.compare_exchange_weak(
            s,
            s + SRW_READER_ONE,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => return 1,
            Err(cur) => s = cur,
        }
    }
}

/// # Safety
///
/// `SRWLock` must point to a valid [`SRWLOCK`] currently held shared by the
/// calling thread.
pub unsafe extern "win64" fn ReleaseSRWLockShared(SRWLock: *mut SRWLOCK) {
    // SAFETY: caller guarantees `SRWLock` is valid.
    let repr = unsafe { srw_repr(SRWLock) };
    let prev = repr.state.fetch_sub(SRW_READER_ONE, Ordering::SeqCst);
    let next = prev - SRW_READER_ONE;
    if (next & SRW_READER_MASK) != 0 {
        return;
    }
    if (next & SRW_WRITER_WAIT_MASK) != 0 {
        repr.writer_seq.fetch_add(1, Ordering::SeqCst);
        futex_wake(&repr.writer_seq, 1);
    } else if (next & SRW_READER_WAIT) != 0 {
        repr.state.fetch_and(!SRW_READER_WAIT, Ordering::Release);
        futex_wake(&repr.state, i32::MAX);
    }
}

/// Exact Windows x64 `CRITICAL_SECTION` (40 bytes).
#[repr(C)]
pub struct CRITICAL_SECTION {
    pub DebugInfo: *mut c_void,
    pub LockCount: i32,
    pub RecursionCount: i32,
    pub OwningThread: HANDLE,
    pub LockSemaphore: HANDLE,
    pub SpinCount: usize,
}

const _: () = assert!(size_of::<CRITICAL_SECTION>() == 40);

#[inline]
unsafe fn cs_futex<'a>(cs: *mut CRITICAL_SECTION) -> &'a AtomicU32 {
    // SAFETY: `LockSemaphore` is at offset 24 (8-byte aligned, 8 bytes wide);
    // its low 4 bytes hold the 3-state futex (`0`=free, `1`=locked, `2`=contended).
    // Raw-pointer projection avoids creating `&mut CRITICAL_SECTION` while
    // other threads concurrently touch atomic fields.
    unsafe { &*(ptr::addr_of!((*cs).LockSemaphore) as *const AtomicU32) }
}

#[inline]
unsafe fn cs_owner<'a>(cs: *mut CRITICAL_SECTION) -> &'a AtomicUsize {
    // SAFETY: `OwningThread` is at offset 16 (8-byte aligned, pointer-sized).
    unsafe { &*(ptr::addr_of!((*cs).OwningThread) as *const AtomicUsize) }
}

#[inline]
unsafe fn cs_spin_count<'a>(cs: *mut CRITICAL_SECTION) -> &'a AtomicUsize {
    // SAFETY: `SpinCount` is at offset 32 (8-byte aligned, pointer-sized).
    unsafe { &*(ptr::addr_of!((*cs).SpinCount) as *const AtomicUsize) }
}

/// # Safety
///
/// `lpCriticalSection` must point to a writable [`CRITICAL_SECTION`].
pub unsafe extern "win64" fn InitializeCriticalSection(lpCriticalSection: *mut CRITICAL_SECTION) {
    // SAFETY: same contract as `InitializeCriticalSectionEx`.
    let _ = unsafe { InitializeCriticalSectionEx(lpCriticalSection, 0, 0) };
}

/// # Safety
///
/// `lpCriticalSection` must point to a writable [`CRITICAL_SECTION`].
pub unsafe extern "win64" fn InitializeCriticalSectionAndSpinCount(
    lpCriticalSection: *mut CRITICAL_SECTION,
    dwSpinCount: u32,
) -> BOOL {
    // SAFETY: same contract as `InitializeCriticalSectionEx`.
    unsafe { InitializeCriticalSectionEx(lpCriticalSection, dwSpinCount, 0) }
}

/// # Safety
///
/// `lpCriticalSection` must point to a writable [`CRITICAL_SECTION`].
pub unsafe extern "win64" fn InitializeCriticalSectionEx(
    lpCriticalSection: *mut CRITICAL_SECTION,
    dwSpinCount: u32,
    _Flags: u32,
) -> BOOL {
    if lpCriticalSection.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller guarantees `lpCriticalSection` is valid and writable.
    unsafe {
        lpCriticalSection.write(CRITICAL_SECTION {
            DebugInfo: ptr::null_mut(),
            LockCount: -1,
            RecursionCount: 0,
            OwningThread: ptr::null_mut(),
            LockSemaphore: ptr::null_mut(),
            SpinCount: (dwSpinCount & 0x00FF_FFFF) as usize,
        });
    }
    TRUE
}

/// # Safety
///
/// `lpCriticalSection` must point to a valid [`CRITICAL_SECTION`] no longer in use.
pub unsafe extern "win64" fn DeleteCriticalSection(lpCriticalSection: *mut CRITICAL_SECTION) {
    if lpCriticalSection.is_null() {
        return;
    }
    // SAFETY: caller guarantees `lpCriticalSection` is valid and uncontended.
    unsafe {
        ptr::addr_of_mut!((*lpCriticalSection).LockCount).write(-1);
        ptr::addr_of_mut!((*lpCriticalSection).RecursionCount).write(0);
        cs_owner(lpCriticalSection).store(0, Ordering::Relaxed);
        cs_futex(lpCriticalSection).store(0, Ordering::Relaxed);
        cs_spin_count(lpCriticalSection).store(0, Ordering::Relaxed);
    }
}

/// # Safety
///
/// `lpCriticalSection` must point to an initialized [`CRITICAL_SECTION`].
pub unsafe extern "win64" fn EnterCriticalSection(lpCriticalSection: *mut CRITICAL_SECTION) {
    let tid = crate::thread::GetCurrentThreadId() as usize;
    // SAFETY: caller guarantees `lpCriticalSection` is valid.
    let owner = unsafe { cs_owner(lpCriticalSection) };
    let recursion_ptr = unsafe { ptr::addr_of_mut!((*lpCriticalSection).RecursionCount) };

    if owner.load(Ordering::Relaxed) == tid {
        // SAFETY: calling thread owns the critical section.
        unsafe { recursion_ptr.write(recursion_ptr.read() + 1) };
        return;
    }

    // SAFETY: caller guarantees `lpCriticalSection` is valid.
    let futex = unsafe { cs_futex(lpCriticalSection) };
    if futex
        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        owner.store(tid, Ordering::Relaxed);
        // SAFETY: we just acquired exclusive ownership.
        unsafe { recursion_ptr.write(1) };
        return;
    }

    // SAFETY: atomic read of `SpinCount`.
    let spin_limit = unsafe { cs_spin_count(lpCriticalSection) }
        .load(Ordering::Relaxed)
        .min(4_000);
    for _ in 0..spin_limit {
        if futex.load(Ordering::Relaxed) == 0
            && futex
                .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        {
            owner.store(tid, Ordering::Relaxed);
            // SAFETY: we just acquired exclusive ownership.
            unsafe { recursion_ptr.write(1) };
            return;
        }
        std::hint::spin_loop();
    }

    let mut state = futex.swap(2, Ordering::Acquire);
    if state != 0 {
        let holder = owner.load(Ordering::Relaxed) as u32;
        let _waiting = pengvin_probe::waiting(pengvin_probe::Wait::CriticalSection, holder, lpCriticalSection as usize);
        while state != 0 {
            let _ = futex_wait(futex, 2, None);
            state = futex.swap(2, Ordering::Acquire);
        }
    }
    owner.store(tid, Ordering::Relaxed);
    // SAFETY: we just acquired exclusive ownership.
    unsafe { recursion_ptr.write(1) };
}

/// # Safety
///
/// `lpCriticalSection` must point to an initialized [`CRITICAL_SECTION`].
pub unsafe extern "win64" fn TryEnterCriticalSection(
    lpCriticalSection: *mut CRITICAL_SECTION,
) -> BOOL {
    let tid = crate::thread::GetCurrentThreadId() as usize;
    // SAFETY: caller guarantees `lpCriticalSection` is valid.
    let owner = unsafe { cs_owner(lpCriticalSection) };
    let recursion_ptr = unsafe { ptr::addr_of_mut!((*lpCriticalSection).RecursionCount) };

    if owner.load(Ordering::Relaxed) == tid {
        // SAFETY: calling thread owns the critical section.
        unsafe { recursion_ptr.write(recursion_ptr.read() + 1) };
        return TRUE;
    }
    // SAFETY: caller guarantees `lpCriticalSection` is valid.
    let futex = unsafe { cs_futex(lpCriticalSection) };
    if futex
        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        owner.store(tid, Ordering::Relaxed);
        // SAFETY: we just acquired exclusive ownership.
        unsafe { recursion_ptr.write(1) };
        return TRUE;
    }
    FALSE
}

/// # Safety
///
/// `lpCriticalSection` must point to a [`CRITICAL_SECTION`] owned by the
/// calling thread.
pub unsafe extern "win64" fn LeaveCriticalSection(lpCriticalSection: *mut CRITICAL_SECTION) {
    // SAFETY: caller guarantees `lpCriticalSection` is valid and owned by caller.
    let recursion_ptr = unsafe { ptr::addr_of_mut!((*lpCriticalSection).RecursionCount) };
    let next_rec = unsafe { recursion_ptr.read() } - 1;
    unsafe { recursion_ptr.write(next_rec) };
    if next_rec > 0 {
        return;
    }
    // SAFETY: caller owns `lpCriticalSection`; releasing ownership now.
    unsafe { cs_owner(lpCriticalSection) }.store(0, Ordering::Relaxed);
    let futex = unsafe { cs_futex(lpCriticalSection) };
    if futex.fetch_sub(1, Ordering::Release) != 1 {
        futex.store(0, Ordering::Release);
        futex_wake(futex, 1);
    }
}

/// # Safety
///
/// `lpCriticalSection` must point to an initialized [`CRITICAL_SECTION`].
pub unsafe extern "win64" fn SetCriticalSectionSpinCount(
    lpCriticalSection: *mut CRITICAL_SECTION,
    dwSpinCount: u32,
) -> u32 {
    if lpCriticalSection.is_null() {
        return 0;
    }
    // SAFETY: atomic swap of `SpinCount` via raw-pointer projection.
    let prev = unsafe { cs_spin_count(lpCriticalSection) }
        .swap((dwSpinCount & 0x00FF_FFFF) as usize, Ordering::Relaxed);
    prev as u32
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CONDITION_VARIABLE {
    pub Ptr: *mut c_void,
}

pub const CONDITION_VARIABLE_INIT: CONDITION_VARIABLE = CONDITION_VARIABLE {
    Ptr: ptr::null_mut(),
};

#[repr(C)]
struct CvRepr {
    seq: AtomicU32,
    waiters: AtomicU32,
}

const _: () = assert!(size_of::<CONDITION_VARIABLE>() == size_of::<CvRepr>());
const _: () = assert!(align_of::<CONDITION_VARIABLE>() >= align_of::<CvRepr>());

#[inline]
unsafe fn cv_repr<'a>(cv: *mut CONDITION_VARIABLE) -> &'a CvRepr {
    // SAFETY: `CONDITION_VARIABLE` has identical size and >= alignment as `CvRepr`.
    unsafe { &*(cv as *const CvRepr) }
}

/// # Safety
///
/// `ConditionVariable` must point to a writable [`CONDITION_VARIABLE`].
pub unsafe extern "win64" fn InitializeConditionVariable(
    ConditionVariable: *mut CONDITION_VARIABLE,
) {
    if ConditionVariable.is_null() {
        return;
    }
    // SAFETY: caller guarantees `ConditionVariable` is writable.
    let repr = unsafe { cv_repr(ConditionVariable) };
    repr.seq.store(0, Ordering::Relaxed);
    repr.waiters.store(0, Ordering::Relaxed);
}

/// # Safety
///
/// `ConditionVariable` must point to a valid [`CONDITION_VARIABLE`].
pub unsafe extern "win64" fn WakeConditionVariable(ConditionVariable: *mut CONDITION_VARIABLE) {
    if ConditionVariable.is_null() {
        return;
    }
    // SAFETY: caller guarantees `ConditionVariable` is valid.
    let repr = unsafe { cv_repr(ConditionVariable) };
    repr.seq.fetch_add(1, Ordering::SeqCst);
    if repr.waiters.load(Ordering::SeqCst) > 0 {
        futex_wake(&repr.seq, 1);
    }
}

/// # Safety
///
/// `ConditionVariable` must point to a valid [`CONDITION_VARIABLE`].
pub unsafe extern "win64" fn WakeAllConditionVariable(ConditionVariable: *mut CONDITION_VARIABLE) {
    if ConditionVariable.is_null() {
        return;
    }
    // SAFETY: caller guarantees `ConditionVariable` is valid.
    let repr = unsafe { cv_repr(ConditionVariable) };
    repr.seq.fetch_add(1, Ordering::SeqCst);
    if repr.waiters.load(Ordering::SeqCst) > 0 {
        futex_wake(&repr.seq, i32::MAX);
    }
}

fn cv_wait_raw(repr: &CvRepr, seq: u32, dwMilliseconds: u32) -> bool {
    if dwMilliseconds == 0 {
        return repr.seq.load(Ordering::Acquire) != seq;
    }
    let deadline = monotonic_deadline_ms(dwMilliseconds);
    let _waiting = pengvin_probe::waiting(pengvin_probe::Wait::ConditionVariable, 0, repr as *const CvRepr as usize);
    loop {
        match futex_wait(&repr.seq, seq, deadline.as_ref()) {
            FutexWaitResult::Woken | FutexWaitResult::Again => return true,
            FutexWaitResult::TimedOut => return repr.seq.load(Ordering::Acquire) != seq,
            FutexWaitResult::Interrupted => {
                if repr.seq.load(Ordering::Acquire) != seq {
                    return true;
                }
            }
        }
    }
}

/// # Safety
///
/// `ConditionVariable` and `CriticalSection` must be valid, and the calling
/// thread must currently own `CriticalSection`.
pub unsafe extern "win64" fn SleepConditionVariableCS(
    ConditionVariable: *mut CONDITION_VARIABLE,
    CriticalSection: *mut CRITICAL_SECTION,
    dwMilliseconds: u32,
) -> BOOL {
    if ConditionVariable.is_null() || CriticalSection.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: caller guarantees valid pointers and lock ownership.
    let repr = unsafe { cv_repr(ConditionVariable) };
    repr.waiters.fetch_add(1, Ordering::SeqCst);
    let seq = repr.seq.load(Ordering::SeqCst);

    // SAFETY: caller holds `CriticalSection`; raw-pointer field access avoids
    // forming `&mut CRITICAL_SECTION` while other threads touch atomic fields.
    let saved_recursion = unsafe {
        let rec_ptr = ptr::addr_of_mut!((*CriticalSection).RecursionCount);
        let saved = rec_ptr.read();
        rec_ptr.write(1);
        LeaveCriticalSection(CriticalSection);
        saved
    };

    let woken = cv_wait_raw(repr, seq, dwMilliseconds);
    repr.waiters.fetch_sub(1, Ordering::Relaxed);

    // SAFETY: re-acquiring the caller's critical section and restoring recursion.
    unsafe {
        EnterCriticalSection(CriticalSection);
        ptr::addr_of_mut!((*CriticalSection).RecursionCount).write(saved_recursion);
    }

    if woken {
        TRUE
    } else {
        crate::thread::set_last_error(ERROR_TIMEOUT);
        FALSE
    }
}

/// # Safety
///
/// `ConditionVariable` and `SRWLock` must be valid, and the calling thread must
/// hold `SRWLock` in the mode matching `Flags`.
pub unsafe extern "win64" fn SleepConditionVariableSRW(
    ConditionVariable: *mut CONDITION_VARIABLE,
    SRWLock: *mut SRWLOCK,
    dwMilliseconds: u32,
    Flags: u32,
) -> BOOL {
    if ConditionVariable.is_null() || SRWLock.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let shared = (Flags & CONDITION_VARIABLE_LOCKMODE_SHARED) != 0;
    // SAFETY: caller guarantees valid pointers and lock ownership.
    let repr = unsafe { cv_repr(ConditionVariable) };
    repr.waiters.fetch_add(1, Ordering::SeqCst);
    let seq = repr.seq.load(Ordering::SeqCst);

    // SAFETY: releasing lock in the mode caller holds it.
    unsafe {
        if shared {
            ReleaseSRWLockShared(SRWLock);
        } else {
            ReleaseSRWLockExclusive(SRWLock);
        }
    }

    let woken = cv_wait_raw(repr, seq, dwMilliseconds);
    repr.waiters.fetch_sub(1, Ordering::Relaxed);

    // SAFETY: re-acquiring lock in the same mode before returning.
    unsafe {
        if shared {
            AcquireSRWLockShared(SRWLock);
        } else {
            AcquireSRWLockExclusive(SRWLock);
        }
    }

    if woken {
        TRUE
    } else {
        crate::thread::set_last_error(ERROR_TIMEOUT);
        FALSE
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct INIT_ONCE {
    pub Ptr: *mut c_void,
}

pub const INIT_ONCE_STATIC_INIT: INIT_ONCE = INIT_ONCE {
    Ptr: ptr::null_mut(),
};

pub type PINIT_ONCE_FN =
    Option<unsafe extern "win64" fn(*mut INIT_ONCE, *mut c_void, *mut *mut c_void) -> BOOL>;

const INIT_ONCE_UNINIT: usize = 0;
const INIT_ONCE_PENDING: usize = 1;
const INIT_ONCE_PENDING_WAITERS: usize = 2;
const INIT_ONCE_COMPLETE: usize = 3;

/// # Safety
///
/// `InitOnce` must point to a valid [`INIT_ONCE`], `InitFn` must be callable,
/// and `Context` (if non-null) must be writable.
pub unsafe extern "win64" fn InitOnceExecuteOnce(
    InitOnce: *mut INIT_ONCE,
    InitFn: PINIT_ONCE_FN,
    Parameter: *mut c_void,
    Context: *mut *mut c_void,
) -> BOOL {
    if InitOnce.is_null() {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    let Some(init_fn) = InitFn else {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    };
    // SAFETY: `INIT_ONCE` is 8-byte aligned pointer-sized word; low 4 bytes at
    // offset 0 on little-endian x86-64 serve as the futex word while pending.
    let word = unsafe { &*(InitOnce as *const AtomicUsize) };
    let low32 = unsafe { &*(InitOnce as *const AtomicU32) };

    loop {
        let state = word.load(Ordering::Acquire);
        if (state & 3) == INIT_ONCE_COMPLETE {
            if !Context.is_null() {
                // SAFETY: caller guarantees `Context` is writable.
                unsafe { Context.write_unaligned((state & !3) as *mut c_void) };
            }
            return TRUE;
        }

        if state == INIT_ONCE_UNINIT
            && word
                .compare_exchange(
                    INIT_ONCE_UNINIT,
                    INIT_ONCE_PENDING,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_ok()
        {
            let mut ctx: *mut c_void = ptr::null_mut();
            // SAFETY: invoking caller's one-time initializer callback.
            let ok = unsafe { init_fn(InitOnce, Parameter, &mut ctx) };
            if ok != 0 {
                let done = (ctx as usize & !3) | INIT_ONCE_COMPLETE;
                let prev = word.swap(done, Ordering::Release);
                if prev == INIT_ONCE_PENDING_WAITERS {
                    futex_wake(low32, i32::MAX);
                }
                if !Context.is_null() {
                    // SAFETY: caller guarantees `Context` is writable.
                    unsafe { Context.write_unaligned(ctx) };
                }
                return TRUE;
            }
            let prev = word.swap(INIT_ONCE_UNINIT, Ordering::Release);
            if prev == INIT_ONCE_PENDING_WAITERS {
                futex_wake(low32, i32::MAX);
            }
            return FALSE;
        }

        if state == INIT_ONCE_PENDING {
            let _ = word.compare_exchange(
                INIT_ONCE_PENDING,
                INIT_ONCE_PENDING_WAITERS,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        let _ = futex_wait(low32, INIT_ONCE_PENDING_WAITERS as u32, None);
    }
}

const ADDRESS_BUCKETS: usize = 256;

struct AddressWaiter {
    addr: usize,
    token: Arc<AtomicU32>,
}

#[repr(align(64))]
struct AddressBucket {
    waiters: AtomicU32,
    queue: Mutex<Vec<AddressWaiter>>,
}

impl AddressBucket {
    const fn new() -> Self {
        Self {
            waiters: AtomicU32::new(0),
            queue: Mutex::new(Vec::new()),
        }
    }
}

static ADDRESS_TABLE: [AddressBucket; ADDRESS_BUCKETS] =
    [const { AddressBucket::new() }; ADDRESS_BUCKETS];

#[inline]
fn address_bucket(addr: usize) -> &'static AddressBucket {
    let hash = (addr >> 2).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56;
    &ADDRESS_TABLE[hash & (ADDRESS_BUCKETS - 1)]
}

thread_local! {
    static PARK_TOKEN: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
}

#[inline]
unsafe fn atomic_read_address(addr: *const c_void, size: usize) -> u64 {
    let aligned = (addr as usize).is_multiple_of(size);
    // SAFETY: caller guarantees `addr` points to `size` readable bytes.
    unsafe {
        match size {
            1 => u64::from((*(addr as *const std::sync::atomic::AtomicU8)).load(Ordering::SeqCst)),
            2 if aligned => {
                u64::from((*(addr as *const std::sync::atomic::AtomicU16)).load(Ordering::SeqCst))
            }
            4 if aligned => u64::from((*(addr as *const AtomicU32)).load(Ordering::SeqCst)),
            8 if aligned => (*(addr as *const std::sync::atomic::AtomicU64)).load(Ordering::SeqCst),
            2 => {
                std::sync::atomic::fence(Ordering::SeqCst);
                u64::from((addr as *const u16).read_unaligned())
            }
            4 => {
                std::sync::atomic::fence(Ordering::SeqCst);
                u64::from((addr as *const u32).read_unaligned())
            }
            8 => {
                std::sync::atomic::fence(Ordering::SeqCst);
                (addr as *const u64).read_unaligned()
            }
            _ => unreachable!(),
        }
    }
}

#[inline]
unsafe fn read_compare(compare: *const c_void, size: usize) -> u64 {
    // SAFETY: caller guarantees `compare` points to `size` readable bytes.
    unsafe {
        match size {
            1 => u64::from((compare as *const u8).read_unaligned()),
            2 => u64::from((compare as *const u16).read_unaligned()),
            4 => u64::from((compare as *const u32).read_unaligned()),
            8 => (compare as *const u64).read_unaligned(),
            _ => unreachable!(),
        }
    }
}

/// # Safety
///
/// `Address` and `CompareAddress` must point to `AddressSize` (1, 2, 4, or 8)
/// readable bytes (or be null, in which case `FALSE` is returned).
pub unsafe extern "win64" fn WaitOnAddress(
    Address: *const c_void,
    CompareAddress: *const c_void,
    AddressSize: usize,
    dwMilliseconds: u32,
) -> BOOL {
    if Address.is_null() || CompareAddress.is_null() || !matches!(AddressSize, 1 | 2 | 4 | 8) {
        crate::thread::set_last_error(ERROR_INVALID_PARAMETER);
        return FALSE;
    }
    // SAFETY: validated non-null and valid size; caller promises readable bytes.
    let expected = unsafe { read_compare(CompareAddress, AddressSize) };
    // Fast path: value already differs.
    // SAFETY: validated non-null and valid size.
    if unsafe { atomic_read_address(Address, AddressSize) } != expected {
        return TRUE;
    }
    if dwMilliseconds == 0 {
        crate::thread::set_last_error(ERROR_TIMEOUT);
        return FALSE;
    }

    let addr = Address as usize;
    let bucket = address_bucket(addr);
    let token = PARK_TOKEN.with(Arc::clone);
    token.store(0, Ordering::Relaxed);

    // Register in the bucket and re-check `*Address` under the bucket lock so a
    // concurrent `WakeByAddress*` cannot be lost.
    {
        let mut q = bucket.queue.lock().unwrap_or_else(|e| e.into_inner());
        bucket.waiters.fetch_add(1, Ordering::SeqCst);
        // SAFETY: validated non-null and valid size.
        if unsafe { atomic_read_address(Address, AddressSize) } != expected {
            bucket.waiters.fetch_sub(1, Ordering::SeqCst);
            return TRUE;
        }
        q.push(AddressWaiter {
            addr,
            token: Arc::clone(&token),
        });
    }

    let deadline = monotonic_deadline_ms(dwMilliseconds);
    let _waiting = pengvin_probe::waiting(pengvin_probe::Wait::Address, 0, addr);
    loop {
        if token.load(Ordering::Acquire) != 0 {
            return TRUE;
        }
        if futex_wait(&token, 0, deadline.as_ref()) == FutexWaitResult::TimedOut {
            let mut q = bucket.queue.lock().unwrap_or_else(|e| e.into_inner());
            if token.load(Ordering::Acquire) != 0 {
                return TRUE;
            }
            if let Some(pos) = q.iter().position(|w| Arc::ptr_eq(&w.token, &token)) {
                q.remove(pos);
                bucket.waiters.fetch_sub(1, Ordering::SeqCst);
            }
            crate::thread::set_last_error(ERROR_TIMEOUT);
            return FALSE;
        }
    }
}

pub extern "win64" fn WakeByAddressSingle(Address: *const c_void) {
    if Address.is_null() {
        return;
    }
    let addr = Address as usize;
    let bucket = address_bucket(addr);
    std::sync::atomic::fence(Ordering::SeqCst);
    if bucket.waiters.load(Ordering::SeqCst) == 0 {
        return;
    }
    let woken = {
        let mut q = bucket.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = q.iter().position(|w| w.addr == addr) {
            let entry = q.remove(pos);
            bucket.waiters.fetch_sub(1, Ordering::SeqCst);
            entry.token.store(1, Ordering::Release);
            Some(entry.token)
        } else {
            None
        }
    };
    if let Some(token) = woken {
        futex_wake(&token, 1);
    }
}

pub extern "win64" fn WakeByAddressAll(Address: *const c_void) {
    if Address.is_null() {
        return;
    }
    let addr = Address as usize;
    let bucket = address_bucket(addr);
    std::sync::atomic::fence(Ordering::SeqCst);
    if bucket.waiters.load(Ordering::SeqCst) == 0 {
        return;
    }
    let mut to_wake = Vec::new();
    {
        let mut q = bucket.queue.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < q.len() {
            if q[i].addr == addr {
                let entry = q.remove(i);
                entry.token.store(1, Ordering::Release);
                to_wake.push(entry.token);
            } else {
                i += 1;
            }
        }
        if !to_wake.is_empty() {
            bucket
                .waiters
                .fetch_sub(to_wake.len() as u32, Ordering::SeqCst);
        }
    }
    for token in to_wake {
        futex_wake(&token, 1);
    }
}

/// Windows x64 `SLIST_ENTRY` (16-byte aligned).
#[repr(C, align(16))]
pub struct SLIST_ENTRY {
    pub Next: *mut SLIST_ENTRY,
}

/// Windows x64 `SLIST_HEADER` (16 bytes, 16-byte aligned).
/// Low 16 bits of `Alignment` hold `Depth`, matching Windows `QueryDepthSList`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub struct SLIST_HEADER {
    pub Alignment: u64,
    pub Region: u64,
}

const _: () = assert!(size_of::<SLIST_HEADER>() == 16);
const _: () = assert!(align_of::<SLIST_HEADER>() == 16);

const SLIST_LOCKS: usize = 64;
static SLIST_TABLE: [Mutex<()>; SLIST_LOCKS] = [const { Mutex::new(()) }; SLIST_LOCKS];

#[inline]
fn slist_lock(head: *const SLIST_HEADER) -> MutexGuard<'static, ()> {
    let idx = ((head as usize >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) & (SLIST_LOCKS - 1);
    SLIST_TABLE[idx].lock().unwrap_or_else(|e| e.into_inner())
}

/// # Safety
///
/// `ListHead` must point to a writable [`SLIST_HEADER`].
pub unsafe extern "win64" fn InitializeSListHead(ListHead: *mut SLIST_HEADER) {
    if ListHead.is_null() {
        return;
    }
    let _g = slist_lock(ListHead);
    // SAFETY: caller guarantees `ListHead` is writable.
    unsafe {
        (*ListHead).Alignment = 0;
        (*ListHead).Region = 0;
    }
}

/// # Safety
///
/// `ListHead` and `ListEntry` must be valid writable pointers.
pub unsafe extern "win64" fn InterlockedPushEntrySList(
    ListHead: *mut SLIST_HEADER,
    ListEntry: *mut SLIST_ENTRY,
) -> *mut SLIST_ENTRY {
    if ListHead.is_null() || ListEntry.is_null() {
        return ptr::null_mut();
    }
    let _g = slist_lock(ListHead);
    // SAFETY: serialized by striped lock; caller guarantees valid pointers.
    unsafe {
        let prev = (*ListHead).Region as *mut SLIST_ENTRY;
        (*ListEntry).Next = prev;
        (*ListHead).Region = ListEntry as usize as u64;
        let depth = ((*ListHead).Alignment & 0xFFFF).wrapping_add(1) & 0xFFFF;
        let seq = ((*ListHead).Alignment >> 16).wrapping_add(1);
        (*ListHead).Alignment = depth | (seq << 16);
        prev
    }
}

/// # Safety
///
/// `ListHead` must point to an initialized [`SLIST_HEADER`].
pub unsafe extern "win64" fn InterlockedPopEntrySList(
    ListHead: *mut SLIST_HEADER,
) -> *mut SLIST_ENTRY {
    if ListHead.is_null() {
        return ptr::null_mut();
    }
    let _g = slist_lock(ListHead);
    // SAFETY: serialized by striped lock; caller guarantees valid header and entries.
    unsafe {
        let first = (*ListHead).Region as *mut SLIST_ENTRY;
        if first.is_null() {
            return ptr::null_mut();
        }
        (*ListHead).Region = (*first).Next as usize as u64;
        let depth = ((*ListHead).Alignment & 0xFFFF).wrapping_sub(1) & 0xFFFF;
        let seq = ((*ListHead).Alignment >> 16).wrapping_add(1);
        (*ListHead).Alignment = depth | (seq << 16);
        first
    }
}

/// # Safety
///
/// `ListHead` must point to an initialized [`SLIST_HEADER`].
pub unsafe extern "win64" fn InterlockedFlushSList(
    ListHead: *mut SLIST_HEADER,
) -> *mut SLIST_ENTRY {
    if ListHead.is_null() {
        return ptr::null_mut();
    }
    let _g = slist_lock(ListHead);
    // SAFETY: serialized by striped lock; caller guarantees valid header.
    unsafe {
        let first = (*ListHead).Region as *mut SLIST_ENTRY;
        (*ListHead).Region = 0;
        let seq = ((*ListHead).Alignment >> 16).wrapping_add(1);
        (*ListHead).Alignment = seq << 16;
        first
    }
}

/// # Safety
///
/// `ListHead` must point to an initialized [`SLIST_HEADER`].
pub unsafe extern "win64" fn QueryDepthSList(ListHead: *const SLIST_HEADER) -> u16 {
    if ListHead.is_null() {
        return 0;
    }
    let _g = slist_lock(ListHead);
    // SAFETY: serialized by striped lock; caller guarantees valid header.
    unsafe { ((*ListHead).Alignment & 0xFFFF) as u16 }
}

pub fn resolve(_dll: &str, name: &str) -> Option<usize> {
    let addr = match name {
        "CloseHandle" => CloseHandle as *const () as usize,
        "DuplicateHandle" => DuplicateHandle as *const () as usize,
        "CreateEventA" => CreateEventA as *const () as usize,
        "CreateEventW" => CreateEventW as *const () as usize,
        "CreateEventExW" => CreateEventExW as *const () as usize,
        "SetEvent" => SetEvent as *const () as usize,
        "ResetEvent" => ResetEvent as *const () as usize,
        "CreateSemaphoreW" => CreateSemaphoreW as *const () as usize,
        "CreateSemaphoreExW" => CreateSemaphoreExW as *const () as usize,
        "ReleaseSemaphore" => ReleaseSemaphore as *const () as usize,
        "CreateMutexA" => CreateMutexA as *const () as usize,
        "CreateMutexW" => CreateMutexW as *const () as usize,
        "ReleaseMutex" => ReleaseMutex as *const () as usize,
        "WaitForSingleObject" => WaitForSingleObject as *const () as usize,
        "WaitForSingleObjectEx" => WaitForSingleObjectEx as *const () as usize,
        "WaitForMultipleObjects" => WaitForMultipleObjects as *const () as usize,
        "WaitForMultipleObjectsEx" => WaitForMultipleObjectsEx as *const () as usize,
        "InitializeSRWLock" => InitializeSRWLock as *const () as usize,
        "AcquireSRWLockExclusive" => AcquireSRWLockExclusive as *const () as usize,
        "TryAcquireSRWLockExclusive" => TryAcquireSRWLockExclusive as *const () as usize,
        "ReleaseSRWLockExclusive" => ReleaseSRWLockExclusive as *const () as usize,
        "AcquireSRWLockShared" => AcquireSRWLockShared as *const () as usize,
        "TryAcquireSRWLockShared" => TryAcquireSRWLockShared as *const () as usize,
        "ReleaseSRWLockShared" => ReleaseSRWLockShared as *const () as usize,
        "InitializeCriticalSection" => InitializeCriticalSection as *const () as usize,
        "InitializeCriticalSectionAndSpinCount" => {
            InitializeCriticalSectionAndSpinCount as *const () as usize
        }
        "InitializeCriticalSectionEx" => InitializeCriticalSectionEx as *const () as usize,
        "DeleteCriticalSection" => DeleteCriticalSection as *const () as usize,
        "EnterCriticalSection" => EnterCriticalSection as *const () as usize,
        "TryEnterCriticalSection" => TryEnterCriticalSection as *const () as usize,
        "LeaveCriticalSection" => LeaveCriticalSection as *const () as usize,
        "SetCriticalSectionSpinCount" => SetCriticalSectionSpinCount as *const () as usize,
        "InitializeConditionVariable" => InitializeConditionVariable as *const () as usize,
        "WakeConditionVariable" => WakeConditionVariable as *const () as usize,
        "WakeAllConditionVariable" => WakeAllConditionVariable as *const () as usize,
        "SleepConditionVariableCS" => SleepConditionVariableCS as *const () as usize,
        "SleepConditionVariableSRW" => SleepConditionVariableSRW as *const () as usize,
        "InitOnceExecuteOnce" => InitOnceExecuteOnce as *const () as usize,
        "WaitOnAddress" => WaitOnAddress as *const () as usize,
        "WakeByAddressSingle" => WakeByAddressSingle as *const () as usize,
        "WakeByAddressAll" => WakeByAddressAll as *const () as usize,
        "InitializeSListHead" => InitializeSListHead as *const () as usize,
        "InterlockedPushEntrySList" => InterlockedPushEntrySList as *const () as usize,
        "InterlockedPopEntrySList" => InterlockedPopEntrySList as *const () as usize,
        "InterlockedFlushSList" => InterlockedFlushSList as *const () as usize,
        "QueryDepthSList" => QueryDepthSList as *const () as usize,
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
pub(crate) mod parked {
    use std::time::{Duration, Instant};

    pub(crate) fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "never: {what}");
            std::thread::yield_now();
        }
    }

    /// Returns once thread `tid` of this process sleeps in the kernel in one of `syscalls`.
    pub(crate) fn in_syscall(tid: u32, syscalls: &[libc::c_long]) {
        let path = format!("/proc/self/task/{tid}/syscall");
        until(&format!("thread {tid} blocks in one of {syscalls:?}"), || {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|line| line.split_whitespace().next()?.parse().ok())
                .is_some_and(|nr: libc::c_long| syscalls.contains(&nr))
        });
    }

    pub(crate) fn on_futex(tid: u32) {
        in_syscall(tid, &[libc::SYS_futex, libc::SYS_futex_waitv]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::parked;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Barrier, mpsc};
    use std::thread;
    use pengvin_linux::sys::tid;
    use std::time::Duration;

    use crate::thread::{CreateThread, last_error};
    use crate::time::INFINITE;

    #[test]
    fn srwlock_reader_writer_exclusion_and_fairness_stress() {
        struct Shared {
            lock: SRWLOCK,
            active_readers: AtomicU32,
            active_writers: AtomicU32,
            value: AtomicUsize,
        }
        // SAFETY: `Shared` is synchronized via `SRWLOCK` and atomics.
        unsafe impl Send for Shared {}
        unsafe impl Sync for Shared {}

        let shared = Arc::new(Shared {
            lock: SRWLOCK_INIT,
            active_readers: AtomicU32::new(0),
            active_writers: AtomicU32::new(0),
            value: AtomicUsize::new(0),
        });

        let lock_ptr = &shared.lock as *const SRWLOCK as *mut SRWLOCK;
        assert_eq!(unsafe { TryAcquireSRWLockShared(lock_ptr) }, 1);
        assert_eq!(unsafe { TryAcquireSRWLockShared(lock_ptr) }, 1);
        assert_eq!(unsafe { TryAcquireSRWLockExclusive(lock_ptr) }, 0);
        unsafe {
            ReleaseSRWLockShared(lock_ptr);
            ReleaseSRWLockShared(lock_ptr);
        }
        assert_eq!(unsafe { TryAcquireSRWLockExclusive(lock_ptr) }, 1);
        assert_eq!(unsafe { TryAcquireSRWLockShared(lock_ptr) }, 0);
        assert_eq!(unsafe { TryAcquireSRWLockExclusive(lock_ptr) }, 0);
        unsafe { ReleaseSRWLockExclusive(lock_ptr) };

        let writers = 4usize;
        let readers = 6usize;
        let writes_per_thread = 200usize;

        let all_inside = Arc::new(Barrier::new(readers + 1));
        let inside: Vec<_> = (0..readers)
            .map(|_| {
                let s = Arc::clone(&shared);
                let all_inside = Arc::clone(&all_inside);
                thread::spawn(move || {
                    let ptr = &s.lock as *const SRWLOCK as *mut SRWLOCK;
                    unsafe { AcquireSRWLockShared(ptr) };
                    all_inside.wait();
                    all_inside.wait();
                    unsafe { ReleaseSRWLockShared(ptr) };
                })
            })
            .collect();
        all_inside.wait();
        assert_eq!(unsafe { TryAcquireSRWLockExclusive(lock_ptr) }, 0, "held by every reader");
        all_inside.wait();
        inside.into_iter().for_each(|j| j.join().unwrap());

        let barrier = Arc::new(Barrier::new(writers + readers));
        let done_writers = Arc::new(AtomicU32::new(0));
        let mut joins = Vec::new();

        for _ in 0..writers {
            let s = Arc::clone(&shared);
            let b = Arc::clone(&barrier);
            let d = Arc::clone(&done_writers);
            joins.push(thread::spawn(move || {
                b.wait();
                let ptr = &s.lock as *const SRWLOCK as *mut SRWLOCK;
                for _ in 0..writes_per_thread {
                    unsafe { AcquireSRWLockExclusive(ptr) };
                    let w = s.active_writers.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(w, 0, "two writers entered SRWLOCK simultaneously");
                    assert_eq!(
                        s.active_readers.load(Ordering::SeqCst),
                        0,
                        "writer entered while readers active"
                    );
                    let v = s.value.load(Ordering::Relaxed);
                    s.value.store(v + 1, Ordering::Relaxed);
                    s.active_writers.fetch_sub(1, Ordering::SeqCst);
                    unsafe { ReleaseSRWLockExclusive(ptr) };
                }
                d.fetch_add(1, Ordering::Release);
            }));
        }

        for _ in 0..readers {
            let s = Arc::clone(&shared);
            let b = Arc::clone(&barrier);
            let d = Arc::clone(&done_writers);
            joins.push(thread::spawn(move || {
                b.wait();
                let ptr = &s.lock as *const SRWLOCK as *mut SRWLOCK;
                while d.load(Ordering::Acquire) < writers as u32 {
                    unsafe { AcquireSRWLockShared(ptr) };
                    assert_eq!(
                        s.active_writers.load(Ordering::SeqCst),
                        0,
                        "reader entered while writer active"
                    );
                    s.active_readers.fetch_add(1, Ordering::SeqCst);
                    let _ = s.value.load(Ordering::Relaxed);
                    s.active_readers.fetch_sub(1, Ordering::SeqCst);
                    unsafe { ReleaseSRWLockShared(ptr) };
                }
            }));
        }

        for j in joins {
            j.join().unwrap();
        }
        assert_eq!(
            shared.value.load(Ordering::Relaxed),
            writers * writes_per_thread
        );
    }

    #[test]
    fn critical_section_recursive_spin_and_contention_stress() {
        struct BoxedCs {
            cs: CRITICAL_SECTION,
            counter: std::cell::UnsafeCell<u64>,
        }
        unsafe impl Send for BoxedCs {}
        unsafe impl Sync for BoxedCs {}

        let shared = Arc::new(BoxedCs {
            cs: unsafe { std::mem::zeroed() },
            counter: std::cell::UnsafeCell::new(0),
        });
        let cs_ptr = &shared.cs as *const CRITICAL_SECTION as *mut CRITICAL_SECTION;
        assert_eq!(
            unsafe { InitializeCriticalSectionAndSpinCount(cs_ptr, 200) },
            TRUE
        );
        assert_eq!(unsafe { SetCriticalSectionSpinCount(cs_ptr, 400) }, 200);

        unsafe {
            EnterCriticalSection(cs_ptr);
            assert_eq!(TryEnterCriticalSection(cs_ptr), TRUE);
            EnterCriticalSection(cs_ptr);
            assert_eq!((*cs_ptr).RecursionCount, 3);
            LeaveCriticalSection(cs_ptr);
            LeaveCriticalSection(cs_ptr);
            LeaveCriticalSection(cs_ptr);
        }

        let threads = 4usize;
        let iters = 500u64;
        let (tid_tx, tid_rx) = mpsc::channel();
        let mut joins = Vec::new();
        // Held until every worker sleeps on it, so the contended path runs every time.
        unsafe { EnterCriticalSection(cs_ptr) };
        for _ in 0..threads {
            let s = Arc::clone(&shared);
            let tid_tx = tid_tx.clone();
            joins.push(thread::spawn(move || {
                tid_tx.send(tid()).unwrap();
                let ptr = &s.cs as *const CRITICAL_SECTION as *mut CRITICAL_SECTION;
                for _ in 0..iters {
                    unsafe {
                        EnterCriticalSection(ptr);
                        *s.counter.get() += 1;
                        LeaveCriticalSection(ptr);
                    }
                }
            }));
        }
        for _ in 0..threads {
            parked::on_futex(tid_rx.recv().unwrap());
        }
        assert_eq!(unsafe { *shared.counter.get() }, 0, "nobody entered a held section");
        unsafe { LeaveCriticalSection(cs_ptr) };
        for j in joins {
            j.join().unwrap();
        }
        assert_eq!(unsafe { *shared.counter.get() }, threads as u64 * iters);
        unsafe { DeleteCriticalSection(cs_ptr) };
    }

    #[test]
    fn condition_variable_cs_srw_timeouts_and_wake_all() {
        struct Queue {
            cs: CRITICAL_SECTION,
            not_empty: CONDITION_VARIABLE,
            items: std::cell::UnsafeCell<VecDeque<u32>>,
        }
        unsafe impl Send for Queue {}
        unsafe impl Sync for Queue {}

        let q = Arc::new(Queue {
            cs: unsafe { std::mem::zeroed() },
            not_empty: CONDITION_VARIABLE_INIT,
            items: std::cell::UnsafeCell::new(VecDeque::new()),
        });
        let cs_ptr = &q.cs as *const CRITICAL_SECTION as *mut CRITICAL_SECTION;
        let cv_ptr = &q.not_empty as *const CONDITION_VARIABLE as *mut CONDITION_VARIABLE;
        unsafe {
            InitializeCriticalSection(cs_ptr);
            InitializeConditionVariable(cv_ptr);
        }

        unsafe {
            EnterCriticalSection(cs_ptr);
            EnterCriticalSection(cs_ptr);
            assert_eq!(SleepConditionVariableCS(cv_ptr, cs_ptr, 15), FALSE);
            assert_eq!(last_error(), ERROR_TIMEOUT);
            assert_eq!((*cs_ptr).RecursionCount, 2);
            LeaveCriticalSection(cs_ptr);
            LeaveCriticalSection(cs_ptr);
        }

        let total = 400u32;
        let consumed = Arc::new(AtomicU32::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let mut consumers = Vec::new();
        for _ in 0..4 {
            let q2 = Arc::clone(&q);
            let c2 = Arc::clone(&consumed);
            let d2 = Arc::clone(&done);
            consumers.push(thread::spawn(move || {
                let cs = &q2.cs as *const CRITICAL_SECTION as *mut CRITICAL_SECTION;
                let cv = &q2.not_empty as *const CONDITION_VARIABLE as *mut CONDITION_VARIABLE;
                unsafe { EnterCriticalSection(cs) };
                loop {
                    let item = unsafe { (*q2.items.get()).pop_front() };
                    if let Some(v) = item {
                        c2.fetch_add(v, Ordering::Relaxed);
                        continue;
                    }
                    if d2.load(Ordering::Acquire) {
                        break;
                    }
                    assert_eq!(unsafe { SleepConditionVariableCS(cv, cs, INFINITE) }, TRUE);
                }
                unsafe { LeaveCriticalSection(cs) };
            }));
        }

        for i in 1..=total {
            unsafe {
                EnterCriticalSection(cs_ptr);
                (*q.items.get()).push_back(i);
                LeaveCriticalSection(cs_ptr);
                WakeConditionVariable(cv_ptr);
            }
        }
        unsafe {
            EnterCriticalSection(cs_ptr);
            done.store(true, Ordering::Release);
            LeaveCriticalSection(cs_ptr);
            WakeAllConditionVariable(cv_ptr);
        }
        for h in consumers {
            h.join().unwrap();
        }
        assert_eq!(consumed.load(Ordering::Relaxed), total * (total + 1) / 2);
        unsafe { DeleteCriticalSection(cs_ptr) };

        struct Gate {
            srw: SRWLOCK,
            cv: CONDITION_VARIABLE,
            open: AtomicBool,
        }
        unsafe impl Send for Gate {}
        unsafe impl Sync for Gate {}
        let gate = Arc::new(Gate {
            srw: SRWLOCK_INIT,
            cv: CONDITION_VARIABLE_INIT,
            open: AtomicBool::new(false),
        });
        let srw_ptr = &gate.srw as *const SRWLOCK as *mut SRWLOCK;
        let gcv_ptr = &gate.cv as *const CONDITION_VARIABLE as *mut CONDITION_VARIABLE;
        unsafe {
            AcquireSRWLockShared(srw_ptr);
            assert_eq!(
                SleepConditionVariableSRW(gcv_ptr, srw_ptr, 10, CONDITION_VARIABLE_LOCKMODE_SHARED),
                FALSE
            );
            assert_eq!(last_error(), ERROR_TIMEOUT);
            ReleaseSRWLockShared(srw_ptr);
        }
        let mut waiters = Vec::new();
        let passed = Arc::new(AtomicU32::new(0));
        let (holding_tx, holding_rx) = mpsc::channel();
        for _ in 0..4 {
            let g = Arc::clone(&gate);
            let p = Arc::clone(&passed);
            let holding = holding_tx.clone();
            waiters.push(thread::spawn(move || {
                let s = &g.srw as *const SRWLOCK as *mut SRWLOCK;
                let c = &g.cv as *const CONDITION_VARIABLE as *mut CONDITION_VARIABLE;
                unsafe { AcquireSRWLockShared(s) };
                holding.send(()).unwrap();
                while !g.open.load(Ordering::Acquire) {
                    assert_eq!(
                        unsafe {
                            SleepConditionVariableSRW(
                                c,
                                s,
                                INFINITE,
                                CONDITION_VARIABLE_LOCKMODE_SHARED,
                            )
                        },
                        TRUE
                    );
                }
                p.fetch_add(1, Ordering::Relaxed);
                unsafe { ReleaseSRWLockShared(s) };
            }));
        }
        for _ in 0..4 {
            holding_rx.recv().unwrap();
        }
        // The exclusive acquire succeeds only once every waiter has released inside its sleep.
        unsafe {
            AcquireSRWLockExclusive(srw_ptr);
            gate.open.store(true, Ordering::Release);
            ReleaseSRWLockExclusive(srw_ptr);
            WakeAllConditionVariable(gcv_ptr);
        }
        for w in waiters {
            w.join().unwrap();
        }
        assert_eq!(passed.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn init_once_runs_exactly_once_and_retries_on_failure() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        static PAYLOAD: u64 = 0x1234_5678;

        unsafe extern "win64" fn init_cb(
            _once: *mut INIT_ONCE,
            param: *mut c_void,
            ctx: *mut *mut c_void,
        ) -> BOOL {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                // SAFETY: the first caller passes the test's barrier.
                let gate = unsafe { &*(param as *const Barrier) };
                gate.wait();
                gate.wait();
                return FALSE;
            }
            unsafe { *ctx = &PAYLOAD as *const u64 as *mut c_void };
            TRUE
        }

        struct SharedOnce(INIT_ONCE);
        unsafe impl Send for SharedOnce {}
        unsafe impl Sync for SharedOnce {}
        let shared = Arc::new(SharedOnce(INIT_ONCE_STATIC_INIT));
        let gate = Arc::new(Barrier::new(2));
        let run = |s: &SharedOnce, param: *mut c_void| {
            let ptr = &s.0 as *const INIT_ONCE as *mut INIT_ONCE;
            let mut ctx = ptr::null_mut();
            let ok = unsafe { InitOnceExecuteOnce(ptr, Some(init_cb), param, &mut ctx) };
            (ok, ctx as usize)
        };
        let first = {
            let (s, g) = (Arc::clone(&shared), Arc::clone(&gate));
            thread::spawn(move || run(&s, Arc::as_ptr(&g) as *mut c_void))
        };
        gate.wait();
        let (tid_tx, tid_rx) = mpsc::channel();
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let (s, tx) = (Arc::clone(&shared), tid_tx.clone());
                thread::spawn(move || {
                    tx.send(tid()).unwrap();
                    run(&s, ptr::null_mut())
                })
            })
            .collect();
        for _ in 0..waiters.len() {
            parked::on_futex(tid_rx.recv().unwrap());
        }
        gate.wait();
        assert_eq!(first.join().unwrap().0, FALSE);
        let payload = &PAYLOAD as *const u64 as usize;
        for w in waiters {
            assert_eq!(w.join().unwrap(), (TRUE, payload));
        }
        assert_eq!(CALLS.load(Ordering::SeqCst), 2, "1 failed + 1 succeeded");
    }

    #[test]
    fn events_manual_auto_and_named_sharing() {
        let auto_ev = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
        assert!(!auto_ev.is_null());
        assert_eq!(WaitForSingleObject(auto_ev, 0), WAIT_TIMEOUT);
        assert_eq!(SetEvent(auto_ev), TRUE);
        assert_eq!(WaitForSingleObject(auto_ev, 0), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(auto_ev, 0), WAIT_TIMEOUT);
        assert_eq!(CloseHandle(auto_ev), TRUE);

        let manual = unsafe {
            CreateEventExW(
                ptr::null(),
                ptr::null(),
                CREATE_EVENT_MANUAL_RESET | CREATE_EVENT_INITIAL_SET,
                0,
            )
        };
        assert_eq!(WaitForSingleObject(manual, 0), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(manual, 0), WAIT_OBJECT_0);
        assert_eq!(ResetEvent(manual), TRUE);
        assert_eq!(WaitForSingleObject(manual, 0), WAIT_TIMEOUT);
        assert_eq!(CloseHandle(manual), TRUE);

        let name = c"pengvin_win32_test_named_event";
        let h1 = unsafe { CreateEventA(ptr::null(), TRUE, FALSE, name.as_ptr().cast()) };
        assert!(!h1.is_null());
        assert_eq!(last_error(), ERROR_SUCCESS);
        let h2 = unsafe { CreateEventA(ptr::null(), FALSE, FALSE, name.as_ptr().cast()) };
        assert!(!h2.is_null());
        assert_eq!(last_error(), ERROR_ALREADY_EXISTS);
        assert_eq!(SetEvent(h1), TRUE);
        assert_eq!(WaitForSingleObject(h2, 0), WAIT_OBJECT_0);
        let bad = unsafe { CreateMutexA(ptr::null(), FALSE, name.as_ptr().cast()) };
        assert!(bad.is_null());
        assert_eq!(CloseHandle(h1), TRUE);
        assert_eq!(CloseHandle(h2), TRUE);
    }

    #[test]
    fn resolved_events_share_state_and_reject_other_handle_kinds() {
        let handle = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        assert!(!handle.is_null());
        let event = resolve_event(handle).expect("live event resolves");

        let raw = handle as usize;
        let (tid_tx, tid_rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            tid_tx.send(tid()).unwrap();
            WaitForSingleObject(raw as HANDLE, 5000)
        });
        parked::on_futex(tid_rx.recv().unwrap());
        event.set();
        assert_eq!(waiter.join().unwrap(), WAIT_OBJECT_0);
        assert_eq!(CloseHandle(handle), TRUE);

        let semaphore = unsafe { CreateSemaphoreW(ptr::null(), 0, 1, ptr::null()) };
        assert!(!semaphore.is_null());
        assert!(resolve_event(semaphore).is_none());
        assert!(resolve_event(0x1234usize as HANDLE).is_none());
        assert_eq!(CloseHandle(semaphore), TRUE);

        event.reset();
        event.set();
        assert!(event.is_set());
    }

    #[test]
    fn semaphore_bounds_and_token_conservation() {
        assert!(unsafe { CreateSemaphoreW(ptr::null(), 2, 1, ptr::null()) }.is_null());
        let sem = unsafe { CreateSemaphoreExW(ptr::null(), 0, 4, ptr::null(), 0, 0) };
        assert!(!sem.is_null());
        let mut prev = -1i32;
        assert_eq!(unsafe { ReleaseSemaphore(sem, 3, &mut prev) }, TRUE);
        assert_eq!(prev, 0);
        assert_eq!(unsafe { ReleaseSemaphore(sem, 2, &mut prev) }, FALSE);
        assert_eq!(last_error(), ERROR_TOO_MANY_POSTS);

        for _ in 0..3 {
            assert_eq!(WaitForSingleObject(sem, 0), WAIT_OBJECT_0);
        }
        assert_eq!(WaitForSingleObject(sem, 0), WAIT_TIMEOUT);
        assert_eq!(CloseHandle(sem), TRUE);
    }

    #[test]
    fn mutex_reentrancy_non_owner_and_abandonment() {
        let mtx = unsafe { CreateMutexW(ptr::null(), TRUE, ptr::null()) };
        assert!(!mtx.is_null());
        assert_eq!(WaitForSingleObject(mtx, 0), WAIT_OBJECT_0);
        assert_eq!(ReleaseMutex(mtx), TRUE);
        assert_eq!(ReleaseMutex(mtx), TRUE);
        assert_eq!(ReleaseMutex(mtx), FALSE);
        assert_eq!(last_error(), ERROR_NOT_OWNER);

        unsafe extern "win64" fn abandoner(param: *mut c_void) -> u32 {
            let h = param as HANDLE;
            assert_eq!(WaitForSingleObject(h, INFINITE), WAIT_OBJECT_0);
            0
        }
        let th = unsafe { CreateThread(ptr::null(), 0, Some(abandoner), mtx, 0, ptr::null_mut()) };
        assert!(!th.is_null());
        assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
        assert_eq!(CloseHandle(th), TRUE);

        assert_eq!(WaitForSingleObject(mtx, 0), WAIT_ABANDONED);
        assert_eq!(ReleaseMutex(mtx), TRUE);
        assert_eq!(CloseHandle(mtx), TRUE);
    }

    #[test]
    fn wait_for_multiple_objects_any_and_all_atomicity() {
        let e0 = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
        let e1 = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
        let handles = [e0, e1];
        let waiter = tid();

        let e1_raw = e1 as usize;
        let t = thread::spawn(move || {
            parked::on_futex(waiter);
            assert_eq!(SetEvent(e1_raw as HANDLE), TRUE);
        });
        let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, 2_000) };
        assert_eq!(r, WAIT_OBJECT_0 + 1);
        t.join().unwrap();

        assert_eq!(SetEvent(e0), TRUE);
        let r_timeout = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), TRUE, 15) };
        assert_eq!(r_timeout, WAIT_TIMEOUT);

        let dup_handles = [e0, e0];
        assert_eq!(
            unsafe { WaitForMultipleObjects(2, dup_handles.as_ptr(), TRUE, 0) },
            WAIT_FAILED
        );
        assert_eq!(last_error(), ERROR_INVALID_PARAMETER);

        let e1_raw = e1 as usize;
        let t2 = thread::spawn(move || {
            parked::on_futex(waiter);
            assert_eq!(SetEvent(e1_raw as HANDLE), TRUE);
        });
        let r_all = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), TRUE, 2_000) };
        assert_eq!(r_all, WAIT_OBJECT_0);
        t2.join().unwrap();
        assert_eq!(WaitForSingleObject(e0, 0), WAIT_TIMEOUT);
        assert_eq!(WaitForSingleObject(e1, 0), WAIT_TIMEOUT);

        let sem = unsafe { CreateSemaphoreW(ptr::null(), 0, 2, ptr::null()) };
        let m = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        let h_ab = [sem as usize, m as usize];
        let h_ba = [m as usize, sem as usize];
        let (tid_tx, tid_rx) = mpsc::channel();
        let tid2_tx = tid_tx.clone();
        let w1 = thread::spawn(move || {
            let arr = [h_ab[0] as HANDLE, h_ab[1] as HANDLE];
            tid_tx.send(tid()).unwrap();
            unsafe { WaitForMultipleObjects(2, arr.as_ptr(), TRUE, 2_000) }
        });
        let w2 = thread::spawn(move || {
            let arr = [h_ba[0] as HANDLE, h_ba[1] as HANDLE];
            tid2_tx.send(tid()).unwrap();
            unsafe { WaitForMultipleObjects(2, arr.as_ptr(), TRUE, 2_000) }
        });
        for _ in 0..2 {
            parked::on_futex(tid_rx.recv().unwrap());
        }
        assert_eq!(SetEvent(m), TRUE);
        assert_eq!(unsafe { ReleaseSemaphore(sem, 2, ptr::null_mut()) }, TRUE);
        assert_eq!(w1.join().unwrap(), WAIT_OBJECT_0);
        assert_eq!(w2.join().unwrap(), WAIT_OBJECT_0);

        assert_eq!(CloseHandle(e0), TRUE);
        assert_eq!(CloseHandle(e1), TRUE);
        assert_eq!(CloseHandle(sem), TRUE);
        assert_eq!(CloseHandle(m), TRUE);
    }

    #[test]
    fn wait_on_address_widths_timeouts_single_and_all() {
        let val = Arc::new(AtomicU32::new(7));
        let cmp_diff = 8u32;
        assert_eq!(
            unsafe {
                WaitOnAddress(
                    Arc::as_ptr(&val).cast(),
                    (&cmp_diff as *const u32).cast(),
                    4,
                    0,
                )
            },
            TRUE
        );
        let cmp_same = 7u32;
        assert_eq!(
            unsafe {
                WaitOnAddress(
                    Arc::as_ptr(&val).cast(),
                    (&cmp_same as *const u32).cast(),
                    4,
                    15,
                )
            },
            FALSE
        );
        assert_eq!(last_error(), ERROR_TIMEOUT);

        assert_eq!(
            unsafe {
                WaitOnAddress(
                    Arc::as_ptr(&val).cast(),
                    (&cmp_same as *const u32).cast(),
                    3,
                    0,
                )
            },
            FALSE
        );

        let woken = Arc::new(AtomicU32::new(0));
        let mut joins = Vec::new();
        let (tid_tx, tid_rx) = mpsc::channel();
        for _ in 0..4 {
            let v = Arc::clone(&val);
            let w = Arc::clone(&woken);
            let tx = tid_tx.clone();
            joins.push(thread::spawn(move || {
                let expected = 7u32;
                tx.send(tid()).unwrap();
                while v.load(Ordering::Acquire) == expected {
                    assert_eq!(
                        unsafe {
                            WaitOnAddress(
                                Arc::as_ptr(&v).cast(),
                                (&expected as *const u32).cast(),
                                4,
                                INFINITE,
                            )
                        },
                        TRUE
                    );
                }
                w.fetch_add(1, Ordering::Relaxed);
            }));
        }
        for _ in 0..4 {
            parked::on_futex(tid_rx.recv().unwrap());
        }
        val.store(99, Ordering::Release);
        WakeByAddressAll(Arc::as_ptr(&val).cast());
        for j in joins {
            j.join().unwrap();
        }
        assert_eq!(woken.load(Ordering::Relaxed), 4);

        let turn = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let t2 = Arc::clone(&turn);
        let worker = thread::spawn(move || {
            for round in 0..100u8 {
                let expect = round * 2;
                while t2.load(Ordering::Acquire) == expect {
                    unsafe {
                        WaitOnAddress(
                            Arc::as_ptr(&t2).cast(),
                            (&expect as *const u8).cast(),
                            1,
                            INFINITE,
                        );
                    }
                }
                t2.store(expect.wrapping_add(2), Ordering::Release);
                WakeByAddressSingle(Arc::as_ptr(&t2).cast());
            }
        });
        for round in 0..100u8 {
            let next = round * 2 + 1;
            turn.store(next, Ordering::Release);
            WakeByAddressSingle(Arc::as_ptr(&turn).cast());
            while turn.load(Ordering::Acquire) == next {
                unsafe {
                    WaitOnAddress(
                        Arc::as_ptr(&turn).cast(),
                        (&next as *const u8).cast(),
                        1,
                        INFINITE,
                    );
                }
            }
        }
        worker.join().unwrap();
    }

    #[test]
    fn handle_table_duplicate_close_and_stale_rejection() {
        let ev = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        let mut dup: HANDLE = ptr::null_mut();
        assert_eq!(
            unsafe {
                DuplicateHandle(
                    CURRENT_PROCESS_HANDLE,
                    ev,
                    CURRENT_PROCESS_HANDLE,
                    &mut dup,
                    0,
                    FALSE,
                    DUPLICATE_SAME_ACCESS,
                )
            },
            TRUE
        );
        assert_ne!(ev, dup);
        assert_eq!(CloseHandle(ev), TRUE);
        let other = unsafe { CreateEventW(ptr::null(), TRUE, FALSE, ptr::null()) };
        assert_eq!(SetEvent(ev), FALSE);
        assert_eq!(last_error(), ERROR_INVALID_HANDLE);
        assert_eq!(SetEvent(dup), TRUE);
        assert_eq!(WaitForSingleObject(dup, 0), WAIT_OBJECT_0);
        assert_eq!(CloseHandle(dup), TRUE);
        assert_eq!(CloseHandle(other), TRUE);
    }

    #[test]
    fn slist_concurrent_push_pop_and_flush() {
        struct SharedHead(SLIST_HEADER);
        unsafe impl Send for SharedHead {}
        unsafe impl Sync for SharedHead {}

        let head = Arc::new(SharedHead(SLIST_HEADER::default()));
        let head_ptr = &head.0 as *const SLIST_HEADER as *mut SLIST_HEADER;
        unsafe { InitializeSListHead(head_ptr) };
        assert_eq!(unsafe { QueryDepthSList(head_ptr) }, 0);

        let mut nodes: Vec<Box<SLIST_ENTRY>> = (0..64)
            .map(|_| {
                Box::new(SLIST_ENTRY {
                    Next: ptr::null_mut(),
                })
            })
            .collect();
        let raw_ptrs: Vec<usize> = nodes
            .iter_mut()
            .map(|b| (&mut **b as *mut SLIST_ENTRY) as usize)
            .collect();

        let mut joins = Vec::new();
        for chunk in raw_ptrs.chunks(16) {
            let h = Arc::clone(&head);
            let slice = chunk.to_vec();
            joins.push(thread::spawn(move || {
                let hp = &h.0 as *const SLIST_HEADER as *mut SLIST_HEADER;
                for p in slice {
                    unsafe { InterlockedPushEntrySList(hp, p as *mut SLIST_ENTRY) };
                }
            }));
        }
        for j in joins {
            j.join().unwrap();
        }
        assert_eq!(unsafe { QueryDepthSList(head_ptr) }, 64);

        let mut popped = 0usize;
        for _ in 0..20 {
            assert!(!unsafe { InterlockedPopEntrySList(head_ptr) }.is_null());
            popped += 1;
        }
        assert_eq!(unsafe { QueryDepthSList(head_ptr) }, 44);

        let mut cur = unsafe { InterlockedFlushSList(head_ptr) };
        assert_eq!(unsafe { QueryDepthSList(head_ptr) }, 0);
        while !cur.is_null() {
            popped += 1;
            cur = unsafe { (*cur).Next };
        }
        assert_eq!(popped, 64);
        drop(nodes);
    }

    #[test]
    fn wait_any_does_not_swallow_single_object_wake() {
        let e1 = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
        let e2 = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
        assert!(!e1.is_null() && !e2.is_null());
        let (e1_raw, e2_raw) = (e1 as usize, e2 as usize);

        for iter in 0..20 {
            // The wait-any parks first, so it is ahead of the single wait in e1's wake queue.
            let (tid_tx, tid_rx) = mpsc::channel();
            let any_tx = tid_tx.clone();
            let any = thread::spawn(move || {
                let handles = [e2_raw as HANDLE, e1_raw as HANDLE];
                any_tx.send(tid()).unwrap();
                unsafe { WaitForMultipleObjects(2, handles.as_ptr(), FALSE, INFINITE) }
            });
            parked::on_futex(tid_rx.recv().unwrap());
            let (done_tx, done_rx) = mpsc::channel();
            let single = thread::spawn(move || {
                tid_tx.send(tid()).unwrap();
                done_tx.send(WaitForSingleObject(e1_raw as HANDLE, INFINITE)).unwrap();
            });
            parked::on_futex(tid_rx.recv().unwrap());

            assert_eq!(SetEvent(e2), TRUE);
            assert_eq!(SetEvent(e1), TRUE);

            assert_eq!(any.join().unwrap(), WAIT_OBJECT_0, "iter {iter}: the wait-any");
            let got = done_rx.recv_timeout(Duration::from_secs(5));
            assert_eq!(got, Ok(WAIT_OBJECT_0), "iter {iter}: e1's wake was swallowed");
            single.join().unwrap();
        }

        assert_eq!(CloseHandle(e1), TRUE);
        assert_eq!(CloseHandle(e2), TRUE);
    }

    #[test]
    fn collections_do_not_end_a_timed_wait_early() {
        use std::time::Instant;

        pengvin_linux::thread::collect::install().unwrap();
        let event = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) } as usize;
        assert_ne!(event, 0);
        let (tid_tx, tid_rx) = mpsc::channel();
        let waiter = thread::spawn(move || {
            tid_tx.send(tid()).unwrap();
            let t0 = Instant::now();
            let rc = WaitForSingleObject(event as HANDLE, 100);
            (rc, t0.elapsed())
        });
        parked::on_futex(tid_rx.recv().unwrap());
        for _ in 0..20 {
            pengvin_linux::thread::collect::collect().unwrap();
        }
        let (rc, took) = waiter.join().unwrap();
        assert_eq!(rc, WAIT_TIMEOUT, "after {took:?}");
        assert!(took >= Duration::from_millis(100), "WAIT_TIMEOUT after {took:?}");
        assert_eq!(CloseHandle(event as HANDLE), TRUE);
    }
}
