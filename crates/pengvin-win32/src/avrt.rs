#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;
use pengvin_probe::Mutex;

const AVRT_PRIORITY_CRITICAL: i32 = 2;
const AVRT_PRIORITY_HIGH: i32 = 1;
const AVRT_PRIORITY_NORMAL: i32 = 0;
const AVRT_PRIORITY_LOW: i32 = -1;
const AVRT_PRIORITY_VERYLOW: i32 = -2;

struct TaskState {
    tid: libc::pid_t,
    prev_nice: Option<i32>,
}

static NEXT_TASK: AtomicUsize = AtomicUsize::new(1);
static TASKS: LazyLock<Mutex<HashMap<usize, TaskState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn current_tid() -> libc::pid_t {
    pengvin_linux::sys::tid() as libc::pid_t
}

fn read_nice(tid: libc::pid_t) -> Option<i32> {
    pengvin_linux::sys::priority(tid as u32).ok()
}

/// Best effort: EACCES is expected without CAP_SYS_NICE / RLIMIT_NICE and is ignored.
fn try_set_nice(tid: libc::pid_t, nice: i32) {
    let _ = pengvin_linux::sys::set_priority(tid as u32, nice);
}

fn target_nice_for_task(name: &str) -> Option<i32> {
    if name.eq_ignore_ascii_case("Pro Audio") || name.eq_ignore_ascii_case("Games") {
        Some(-5)
    } else if name.eq_ignore_ascii_case("Audio") {
        Some(-3)
    } else {
        None
    }
}

fn register_task(name: &str, task_index: *mut u32) -> *mut c_void {
    if !task_index.is_null() {
        // SAFETY: optional in/out task index pointer from the title.
        unsafe {
            if *task_index == 0 {
                *task_index = 1;
            }
        }
    }
    let tid = current_tid();
    let prev_nice = read_nice(tid);
    if let Some(target) = target_nice_for_task(name) {
        try_set_nice(tid, target);
    }
    let id = NEXT_TASK.fetch_add(1, Ordering::Relaxed);
    let mut map = TASKS.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(id, TaskState { tid, prev_nice });
    id as *mut c_void
}

/// # Safety
///
/// `task_name` is null or a NUL-terminated UTF-16 string; `task_index` is null or valid to read and
/// write.
pub unsafe extern "win64" fn AvSetMmThreadCharacteristicsW(
    task_name: *const u16,
    task_index: *mut u32,
) -> *mut c_void {
    let name = if task_name.is_null() {
        String::new()
    } else {
        // SAFETY: NUL-terminated UTF-16 string from the title.
        unsafe {
            let len = (0..).take_while(|&i| *task_name.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(task_name, len))
        }
    };
    register_task(&name, task_index)
}

/// # Safety
///
/// `task_name` is null or a NUL-terminated string; `task_index` is null or valid to read and
/// write.
pub unsafe extern "win64" fn AvSetMmThreadCharacteristicsA(
    task_name: *const u8,
    task_index: *mut u32,
) -> *mut c_void {
    let name = if task_name.is_null() {
        String::new()
    } else {
        // SAFETY: NUL-terminated C string from the title.
        unsafe { CStr::from_ptr(task_name.cast()) }
            .to_string_lossy()
            .into_owned()
    };
    register_task(&name, task_index)
}

pub extern "win64" fn AvRevertMmThreadCharacteristics(handle: *mut c_void) -> i32 {
    if handle.is_null() {
        return 0;
    }
    let id = handle as usize;
    let state = TASKS.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    let Some(state) = state else {
        return 0;
    };
    if let Some(prev) = state.prev_nice {
        try_set_nice(state.tid, prev);
    }
    1
}

pub extern "win64" fn AvSetMmThreadPriority(handle: *mut c_void, priority: i32) -> i32 {
    if handle.is_null() {
        return 0;
    }
    let id = handle as usize;
    let (tid, start) = {
        let map = TASKS.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&id) {
            Some(state) => (state.tid, state.prev_nice.unwrap_or(0)),
            None => return 0,
        }
    };
    let target = match priority {
        p if p >= AVRT_PRIORITY_CRITICAL => -10,
        AVRT_PRIORITY_HIGH => -6,
        AVRT_PRIORITY_NORMAL => -3,
        AVRT_PRIORITY_LOW => 0,
        p if p <= AVRT_PRIORITY_VERYLOW => 2,
        _ => 0,
    };
    try_set_nice(tid, target.min(start));
    1
}

pub fn resolve(dll: &str, name: &str) -> Option<usize> {
    if !dll.eq_ignore_ascii_case("avrt.dll") {
        return None;
    }
    let addr = match name {
        "AvSetMmThreadCharacteristicsW" => AvSetMmThreadCharacteristicsW as *const () as usize,
        "AvSetMmThreadCharacteristicsA" => AvSetMmThreadCharacteristicsA as *const () as usize,
        "AvRevertMmThreadCharacteristics" => AvRevertMmThreadCharacteristics as *const () as usize,
        "AvSetMmThreadPriority" => AvSetMmThreadPriority as *const () as usize,
        _ => return None,
    };
    Some(addr)
}
