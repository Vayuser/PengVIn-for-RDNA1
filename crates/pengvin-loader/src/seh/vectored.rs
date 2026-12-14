use std::ffi::c_void;
use pengvin_probe::Mutex;

struct Handler {
    id: usize,
    routine: usize,
}

static HANDLERS: Mutex<Vec<Handler>> = Mutex::new(Vec::new());
static NEXT: Mutex<usize> = Mutex::new(1);

static HOST: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub type HostHandler = unsafe extern "win64" fn(pointers: *mut c_void) -> i32;

/// Sees every exception of the title's natively before the title's own vectored handlers, in the order added.
pub fn add_host_exception_handler(handler: HostHandler) {
    HOST.lock().unwrap_or_else(|e| e.into_inner()).push(handler as usize);
}

fn add(first: u32, routine: usize) -> usize {
    if routine == 0 {
        return 0;
    }
    let id = {
        let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
        let id = *next;
        *next += 1;
        id
    };
    let mut handlers = HANDLERS.lock().unwrap_or_else(|e| e.into_inner());
    let at = if first != 0 { 0 } else { handlers.len() };
    handlers.insert(at, Handler { id, routine });
    tracing::warn!(
        routine = format_args!("{:#x}", handlers[at].routine),
        first = first != 0,
        "a vectored exception handler is registered"
    );
    id
}

fn remove(id: usize) -> bool {
    let mut handlers = HANDLERS.lock().unwrap_or_else(|e| e.into_inner());
    let before = handlers.len();
    handlers.retain(|h| h.id != id);
    handlers.len() != before
}

pub(crate) fn routines() -> Vec<usize> {
    let mut routines = HOST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    routines.extend(HANDLERS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|h| h.routine));
    routines
}

extern "win64" fn add_vectored_exception_handler(first: u32, routine: *mut c_void) -> *mut c_void {
    add(first, routine as usize) as *mut c_void
}

extern "win64" fn remove_vectored_exception_handler(handle: *mut c_void) -> u32 {
    u32::from(remove(handle as usize))
}

pub(crate) fn export(function: &str) -> Option<*const c_void> {
    match function {
        "AddVectoredExceptionHandler" => Some(add_vectored_exception_handler as *const c_void),
        "RemoveVectoredExceptionHandler" => Some(remove_vectored_exception_handler as *const c_void),
        _ => None,
    }
}
