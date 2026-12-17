//! A thread's priority raised through RealtimeKit (`rtkit-daemon`, on the system bus), where the
//! process may not raise it itself (`RLIMIT_NICE` 0, the usual desktop session).
//!
//! `MakeThreadHighPriority(thread, nice)` asks rtkit to set a nice value on one of this process's
//! threads; rtkit allows it for active local sessions down to its `MinNiceLevel` (-15 by default).
//! `libdbus-1.so.3` is loaded when first needed, as the PipeWire and PulseAudio libraries are.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

const DBUS_BUS_SYSTEM: c_int = 1;
const DBUS_TYPE_INT32: c_int = b'i' as c_int;
const DBUS_TYPE_UINT64: c_int = b't' as c_int;
const DBUS_TYPE_INVALID: c_int = 0;
/// How long the bus may take to answer.
const TIMEOUT_MS: c_int = 1000;

type ErrorInit = unsafe extern "C" fn(*mut DBusError);
type ErrorFree = unsafe extern "C" fn(*mut DBusError);
type ErrorIsSet = unsafe extern "C" fn(*const DBusError) -> u32;
type BusGetPrivate = unsafe extern "C" fn(c_int, *mut DBusError) -> *mut c_void;
type SetExitOnDisconnect = unsafe extern "C" fn(*mut c_void, u32);
type NewMethodCall = unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char) -> *mut c_void;
type AppendArgs = unsafe extern "C" fn(*mut c_void, c_int, ...) -> u32;
type SendWithReplyAndBlock = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut DBusError) -> *mut c_void;
type MessageUnref = unsafe extern "C" fn(*mut c_void);

/// `DBusError`: name, message, then flag bits and padding (32 bytes on 64-bit; room kept).
#[repr(C)]
struct DBusError {
    name: *const c_char,
    message: *const c_char,
    rest: [usize; 6],
}

struct Bus {
    connection: *mut c_void,
    error_init: ErrorInit,
    error_free: ErrorFree,
    error_is_set: ErrorIsSet,
    new_method_call: NewMethodCall,
    append_args: AppendArgs,
    send: SendWithReplyAndBlock,
    unref: MessageUnref,
}

// SAFETY: a private connection, only used under `BUS`'s lock.
unsafe impl Send for Bus {}

static BUS: OnceLock<Result<std::sync::Mutex<Bus>, String>> = OnceLock::new();

fn connect() -> Result<std::sync::Mutex<Bus>, String> {
    // SAFETY: NUL-terminated library name.
    let lib = unsafe { libc::dlopen(c"libdbus-1.so.3".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if lib.is_null() {
        return Err("no libdbus-1.so.3".into());
    }
    let sym = |name: &CStr| {
        // SAFETY: live handle, NUL-terminated name.
        let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
        (!p.is_null()).then_some(p).ok_or_else(|| format!("no {} in libdbus", name.to_string_lossy()))
    };
    // SAFETY: each symbol has the `<dbus/dbus.h>` signature given.
    unsafe {
        let error_init = std::mem::transmute::<*mut c_void, ErrorInit>(sym(c"dbus_error_init")?);
        let error_free = std::mem::transmute::<*mut c_void, ErrorFree>(sym(c"dbus_error_free")?);
        let error_is_set = std::mem::transmute::<*mut c_void, ErrorIsSet>(sym(c"dbus_error_is_set")?);
        let bus_get = std::mem::transmute::<*mut c_void, BusGetPrivate>(sym(c"dbus_bus_get_private")?);
        let exit_on_disconnect =
            std::mem::transmute::<*mut c_void, SetExitOnDisconnect>(sym(c"dbus_connection_set_exit_on_disconnect")?);
        let bus = Bus {
            connection: std::ptr::null_mut(),
            error_init,
            error_free,
            error_is_set,
            new_method_call: std::mem::transmute::<*mut c_void, NewMethodCall>(sym(c"dbus_message_new_method_call")?),
            append_args: std::mem::transmute::<*mut c_void, AppendArgs>(sym(c"dbus_message_append_args")?),
            send: std::mem::transmute::<*mut c_void, SendWithReplyAndBlock>(sym(
                c"dbus_connection_send_with_reply_and_block",
            )?),
            unref: std::mem::transmute::<*mut c_void, MessageUnref>(sym(c"dbus_message_unref")?),
        };
        let mut error = new_error(&bus);
        let connection = bus_get(DBUS_BUS_SYSTEM, &mut error);
        if connection.is_null() || error_is_set(&error) != 0 {
            return Err(take_error(&bus, &mut error, "no system bus"));
        }
        // A lost bus must not end the title (libdbus exits the process by default).
        exit_on_disconnect(connection, 0);
        Ok(std::sync::Mutex::new(Bus { connection, ..bus }))
    }
}

fn new_error(bus: &Bus) -> DBusError {
    let mut error = DBusError { name: std::ptr::null(), message: std::ptr::null(), rest: [0; 6] };
    // SAFETY: a `DBusError` of ours.
    unsafe { (bus.error_init)(&mut error) };
    error
}

fn take_error(bus: &Bus, error: &mut DBusError, otherwise: &str) -> String {
    let text = if error.message.is_null() {
        otherwise.to_owned()
    } else {
        // SAFETY: libdbus's NUL-terminated message, freed below.
        unsafe { CStr::from_ptr(error.message) }.to_string_lossy().into_owned()
    };
    // SAFETY: initialized by `new_error`.
    unsafe { (bus.error_free)(error) };
    text
}

/// Asks rtkit to set thread `tid` of this process to `nice`.
pub fn make_thread_high_priority(tid: u32, nice: i32) -> Result<(), String> {
    let bus = BUS.get_or_init(connect).as_ref().map_err(Clone::clone)?;
    let bus = bus.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: libdbus calls on the private connection, each message unreferenced once.
    unsafe {
        let msg = (bus.new_method_call)(
            c"org.freedesktop.RealtimeKit1".as_ptr(),
            c"/org/freedesktop/RealtimeKit1".as_ptr(),
            c"org.freedesktop.RealtimeKit1".as_ptr(),
            c"MakeThreadHighPriority".as_ptr(),
        );
        if msg.is_null() {
            return Err("no message".into());
        }
        let thread = u64::from(tid);
        let priority: i32 = nice;
        if (bus.append_args)(
            msg,
            DBUS_TYPE_UINT64,
            &raw const thread,
            DBUS_TYPE_INT32,
            &raw const priority,
            DBUS_TYPE_INVALID,
        ) == 0
        {
            (bus.unref)(msg);
            return Err("the arguments were not added".into());
        }
        let mut error = new_error(&bus);
        let reply = (bus.send)(bus.connection, msg, TIMEOUT_MS, &mut error);
        (bus.unref)(msg);
        if reply.is_null() || (bus.error_is_set)(&error) != 0 {
            return Err(take_error(&bus, &mut error, "rtkit did not answer"));
        }
        (bus.unref)(reply);
        Ok(())
    }
}
