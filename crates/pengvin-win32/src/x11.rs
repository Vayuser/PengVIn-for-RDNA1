//! libxcb is thread-safe: [`Display::wait_event`] blocks on one thread while
//! others send requests, and Mesa's WSI takes its Present events through
//! its own special queue, never through [`Display::wait_event`] (other
//! drivers not checked).

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;
use pengvin_probe::Mutex;

#[repr(C)]
#[derive(Clone, Copy)]
struct Cookie {
    sequence: u32,
}

#[repr(C)]
struct Screen {
    root: u32,
    default_colormap: u32,
    white_pixel: u32,
    black_pixel: u32,
    current_input_masks: u32,
    width_in_pixels: u16,
    height_in_pixels: u16,
    width_in_millimeters: u16,
    height_in_millimeters: u16,
    min_installed_maps: u16,
    max_installed_maps: u16,
    root_visual: u32,
    backing_stores: u8,
    save_unders: u8,
    root_depth: u8,
    allowed_depths_len: u8,
}

#[repr(C)]
struct ScreenIterator {
    data: *const Screen,
    rem: c_int,
    index: c_int,
}

#[repr(C)]
struct InternAtomReply {
    response_type: u8,
    pad0: u8,
    sequence: u16,
    length: u32,
    atom: u32,
}

#[repr(C)]
struct QueryKeymapReply {
    response_type: u8,
    pad0: u8,
    sequence: u16,
    length: u32,
    keys: [u8; 32],
}

#[repr(C)]
struct QueryPointerReply {
    response_type: u8,
    same_screen: u8,
    sequence: u16,
    length: u32,
    root: u32,
    child: u32,
    root_x: i16,
    root_y: i16,
    win_x: i16,
    win_y: i16,
    mask: u16,
    pad0: [u8; 2],
}

#[repr(C)]
struct GetInputFocusReply {
    response_type: u8,
    revert_to: u8,
    sequence: u16,
    length: u32,
    focus: u32,
}

#[repr(C)]
struct GetGeometryReply {
    response_type: u8,
    depth: u8,
    sequence: u16,
    length: u32,
    root: u32,
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    border_width: u16,
    pad0: [u8; 2],
}

#[repr(C)]
struct TranslateCoordinatesReply {
    response_type: u8,
    same_screen: u8,
    sequence: u16,
    length: u32,
    child: u32,
    dst_x: i16,
    dst_y: i16,
}

#[repr(C)]
struct QueryExtensionReply {
    response_type: u8,
    pad0: u8,
    sequence: u16,
    length: u32,
    present: u8,
    major_opcode: u8,
    first_event: u8,
    first_error: u8,
}

#[repr(C)]
struct RandrQueryVersionReply {
    response_type: u8,
    pad0: u8,
    sequence: u16,
    length: u32,
    major_version: u32,
    minor_version: u32,
}

#[repr(C)]
struct Rectangle {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

/// `xcb_generic_event_t`, `xcb_generic_error_t` and every event are 32 bytes.
type RawEvent = [u8; 32];

#[repr(C)]
struct ClientMessage {
    response_type: u8,
    format: u8,
    sequence: u16,
    window: u32,
    kind: u32,
    data32: [u32; 5],
}

const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const BUTTON_PRESS: u8 = 4;
const BUTTON_RELEASE: u8 = 5;
const FOCUS_IN: u8 = 9;
const FOCUS_OUT: u8 = 10;
const CLIENT_MESSAGE: u8 = 33;
/// `NotifyPointer`: the pointer, not the keyboard, entered or left, and the
/// keyboard focus did not move.
const NOTIFY_POINTER: u8 = 5;

const KEY_PRESS_MASK: u32 = 1 << 0;
const KEY_RELEASE_MASK: u32 = 1 << 1;
const BUTTON_PRESS_MASK: u32 = 1 << 2;
const BUTTON_RELEASE_MASK: u32 = 1 << 3;
const SUBSTRUCTURE_NOTIFY_MASK: u32 = 1 << 19;
const SUBSTRUCTURE_REDIRECT_MASK: u32 = 1 << 20;
const FOCUS_CHANGE_MASK: u32 = 1 << 21;

const CW_BACK_PIXEL: u32 = 1 << 1;
const CW_EVENT_MASK: u32 = 1 << 11;
const CW_CURSOR: u32 = 1 << 14;
const GC_FOREGROUND: u32 = 1 << 2;
pub(crate) const MOD1_MASK: u16 = 1 << 3;
pub(crate) const KEYCODE_RETURN: u8 = 36;
const BUTTON_1: u16 = 1 << 8;
const BUTTON_2: u16 = 1 << 9;
const BUTTON_3: u16 = 1 << 10;
const WINDOW_CLASS_INPUT_OUTPUT: u16 = 1;
const PROP_MODE_REPLACE: u8 = 0;

const ATOM_ATOM: u32 = 4;
const ATOM_CARDINAL: u32 = 6;
const ATOM_STRING: u32 = 31;
const ATOM_WM_NAME: u32 = 39;
const ATOM_WM_NORMAL_HINTS: u32 = 40;
const ATOM_WM_SIZE_HINTS: u32 = 41;

fn normal_hints_at(x: i32, y: i32, width: u16, height: u16) -> [u32; 18] {
    let mut hints = [0u32; 18];
    hints[0] = 1 | 2;
    hints[1] = x as u32;
    hints[2] = y as u32;
    hints[3] = u32::from(width);
    hints[4] = u32::from(height);
    hints
}

fn choose_monitor<'a>(
    monitors: &'a [(Monitor, String)],
    wanted: Option<&str>,
) -> Option<&'a (Monitor, String)> {
    wanted
        .and_then(|w| monitors.iter().find(|(_, name)| name == w))
        .or_else(|| monitors.iter().find(|(m, _)| m.primary))
        .or(monitors.first())
}

fn fullscreen_monitors_message(kind: u32, window: u32, index: u32) -> ClientMessage {
    ClientMessage {
        response_type: CLIENT_MESSAGE,
        format: 32,
        sequence: 0,
        window,
        kind,
        data32: [index, index, index, index, 1],
    }
}

/// The atoms of a `GetProperty` reply of format 32: 32 bytes, the item count at 16, then the
/// items.
fn atoms_in(reply: &[u8]) -> Vec<u32> {
    let Some(items) = reply
        .get(16..20)
        .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
    else {
        return Vec::new();
    };
    if reply.get(1) != Some(&32) {
        return Vec::new();
    }
    reply
        .get(32..)
        .unwrap_or_default()
        .as_chunks::<4>().0.iter()
        .take(items as usize)
        .map(|b| u32::from_ne_bytes(*b))
        .collect()
}

fn place_on(monitor: &Monitor, width: u16, height: u16) -> (i16, i16) {
    let centre = |at: i32, room: i32, size: u16| at + (room - i32::from(size)).max(0) / 2;
    (
        centre(monitor.x, monitor.width, width) as i16,
        centre(monitor.y, monitor.height, height) as i16,
    )
}
const ATOM_WM_CLASS: u32 = 67;

struct Xcb {
    connect: unsafe extern "C" fn(*const c_char, *mut c_int) -> *mut c_void,
    connection_has_error: unsafe extern "C" fn(*mut c_void) -> c_int,
    get_setup: unsafe extern "C" fn(*mut c_void) -> *const c_void,
    setup_roots_iterator: unsafe extern "C" fn(*const c_void) -> ScreenIterator,
    screen_next: unsafe extern "C" fn(*mut ScreenIterator),
    generate_id: unsafe extern "C" fn(*mut c_void) -> u32,
    create_window_checked: unsafe extern "C" fn(
        *mut c_void,
        u8,
        u32,
        u32,
        i16,
        i16,
        u16,
        u16,
        u16,
        u16,
        u32,
        u32,
        *const c_void,
    ) -> Cookie,
    map_window: unsafe extern "C" fn(*mut c_void, u32) -> Cookie,
    change_property:
        unsafe extern "C" fn(*mut c_void, u8, u32, u32, u32, u8, u32, *const c_void) -> Cookie,
    intern_atom: unsafe extern "C" fn(*mut c_void, u8, u16, *const c_char) -> Cookie,
    intern_atom_reply:
        unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut InternAtomReply,
    request_check: unsafe extern "C" fn(*mut c_void, Cookie) -> *mut RawEvent,
    send_event: unsafe extern "C" fn(*mut c_void, u8, u32, u32, *const c_char) -> Cookie,
    flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    disconnect: unsafe extern "C" fn(*mut c_void),
    wait_for_event: unsafe extern "C" fn(*mut c_void) -> *mut RawEvent,
    query_keymap: unsafe extern "C" fn(*mut c_void) -> Cookie,
    query_keymap_reply:
        unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut QueryKeymapReply,
    query_pointer: unsafe extern "C" fn(*mut c_void, u32) -> Cookie,
    query_pointer_reply:
        unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut QueryPointerReply,
    get_input_focus: unsafe extern "C" fn(*mut c_void) -> Cookie,
    get_input_focus_reply:
        unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut GetInputFocusReply,
    get_geometry: unsafe extern "C" fn(*mut c_void, u32) -> Cookie,
    get_geometry_reply:
        unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut GetGeometryReply,
    translate_coordinates: unsafe extern "C" fn(*mut c_void, u32, u32, i16, i16) -> Cookie,
    translate_coordinates_reply: unsafe extern "C" fn(
        *mut c_void,
        Cookie,
        *mut *mut RawEvent,
    ) -> *mut TranslateCoordinatesReply,
    get_property: unsafe extern "C" fn(*mut c_void, u8, u32, u32, u32, u32, u32) -> Cookie,
    get_property_reply: RawReply,
    get_extension_data: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const QueryExtensionReply,
    get_atom_name: unsafe extern "C" fn(*mut c_void, u32) -> Cookie,
    get_atom_name_reply: RawReply,
    warp_pointer:
        unsafe extern "C" fn(*mut c_void, u32, u32, i16, i16, u16, u16, i16, i16) -> Cookie,
    change_window_attributes: unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void) -> Cookie,
    create_pixmap: unsafe extern "C" fn(*mut c_void, u8, u32, u32, u16, u16) -> Cookie,
    free_pixmap: unsafe extern "C" fn(*mut c_void, u32) -> Cookie,
    create_gc: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void) -> Cookie,
    poly_fill_rectangle:
        unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const Rectangle) -> Cookie,
    free_gc: unsafe extern "C" fn(*mut c_void, u32) -> Cookie,
    destroy_window: unsafe extern "C" fn(*mut c_void, u32) -> Cookie,
    create_cursor: unsafe extern "C" fn(
        *mut c_void,
        u32,
        u32,
        u32,
        u16,
        u16,
        u16,
        u16,
        u16,
        u16,
        u16,
        u16,
    ) -> Cookie,
}

/// A reply whose length is in it: 32 bytes and `length` words more.
type RawReply = unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut u8;

struct Randr {
    id: *mut c_void,
    query_version: unsafe extern "C" fn(*mut c_void, u32, u32) -> Cookie,
    query_version_reply:
        unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut RandrQueryVersionReply,
    get_monitors: unsafe extern "C" fn(*mut c_void, u32, u8) -> Cookie,
    get_monitors_reply: RawReply,
}

// SAFETY: `id` is libxcb-randr's static extension record, which libxcb locks itself.
unsafe impl Send for Randr {}
// SAFETY: as above.
unsafe impl Sync for Randr {}

fn randr() -> Option<&'static Randr> {
    static RANDR: OnceLock<Option<Randr>> = OnceLock::new();
    RANDR
        .get_or_init(|| {
            // SAFETY: loading a system library by soname; it stays loaded.
            let lib = unsafe { libc::dlopen(c"libxcb-randr.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            // SAFETY: `lib` is a live handle; the names are NUL-terminated.
            let sym = |name: &CStr| (!lib.is_null()).then(|| unsafe { libc::dlsym(lib, name.as_ptr()) }).filter(|p| !p.is_null());
            unsafe fn function<F>(p: *mut c_void) -> F {
                assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
                // SAFETY: the caller's contract: `p` is a function of type `F`.
                unsafe { std::mem::transmute_copy(&p) }
            }
            // SAFETY: each symbol is libxcb-randr's of that name, with the signature from randr.h.
            unsafe {
                Some(Randr {
                    id: sym(c"xcb_randr_id")?,
                    query_version: function(sym(c"xcb_randr_query_version")?),
                    query_version_reply: function(sym(c"xcb_randr_query_version_reply")?),
                    get_monitors: function(sym(c"xcb_randr_get_monitors")?),
                    get_monitors_reply: function(sym(c"xcb_randr_get_monitors_reply")?),
                })
            }
        })
        .as_ref()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub name: u32,
    pub primary: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The monitors of an `xcb_randr_get_monitors_reply_t`: 32 bytes, then each monitor's 24 and
/// its outputs' 4 each.
fn monitors_in(reply: &[u8]) -> Vec<Monitor> {
    let word = |at: usize| reply.get(at..at + 4).map(|b| u32::from_ne_bytes(b.try_into().unwrap()));
    let half = |at: usize| reply.get(at..at + 2).map(|b| u16::from_ne_bytes(b.try_into().unwrap()));
    let count = word(12).unwrap_or(0);
    let mut at = 32;
    let mut monitors = Vec::new();
    for _ in 0..count {
        let (Some(name), Some(outputs), Some(x), Some(y), Some(w), Some(h)) =
            (word(at), half(at + 6), half(at + 8), half(at + 10), half(at + 12), half(at + 14))
        else {
            break;
        };
        monitors.push(Monitor {
            name,
            primary: reply[at + 4] != 0,
            x: i32::from(x as i16),
            y: i32::from(y as i16),
            width: i32::from(w),
            height: i32::from(h),
        });
        at += 24 + 4 * usize::from(outputs);
    }
    monitors
}

struct Screensaver {
    display: *mut c_void,
    suspend: unsafe extern "C" fn(*mut c_void, c_int),
    flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    held: bool,
}

// SAFETY: `display` is a second X connection used only while `SCREENSAVER`'s
// mutex is held, never a window's, and `suspend` is code.
unsafe impl Send for Screensaver {}

fn screensaver() -> Option<&'static Mutex<Screensaver>> {
    static SCREENSAVER: OnceLock<Option<Mutex<Screensaver>>> = OnceLock::new();
    SCREENSAVER
        .get_or_init(|| {
            // SAFETY: loading system libraries by soname; they stay loaded.
            let xss = unsafe {
                libc::dlopen(
                    c"libXss.so.1".as_ptr(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                )
            };
            let xlib = unsafe {
                libc::dlopen(
                    c"libX11.so.6".as_ptr(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                )
            };
            if xss.is_null() || xlib.is_null() {
                tracing::debug!("no libXss.so.1 or libX11.so.6: the screensaver is not inhibited");
                return None;
            }
            // SAFETY: `lib` is a live handle and `name` is NUL-terminated.
            let sym = |lib: *mut c_void, name: &CStr| {
                let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
                (!p.is_null()).then_some(p)
            };
            unsafe fn function<F>(p: *mut c_void) -> F {
                assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
                // SAFETY: the caller's contract: `p` is a function of type `F`.
                unsafe { std::mem::transmute_copy(&p) }
            }
            // SAFETY: each symbol is that library's function of that name, with
            // the signature from Xlib.h and scrnsaver.h.
            unsafe {
                let open: unsafe extern "C" fn(*const c_char) -> *mut c_void =
                    function(sym(xlib, c"XOpenDisplay")?);
                let display = open(std::ptr::null());
                if display.is_null() {
                    tracing::debug!("X11: no display to inhibit the screensaver on");
                    return None;
                }
                // The request is void and the server answers nothing: the
                // extension has to be there, and the request flushed by hand,
                // or a suspend would sit in Xlib's buffer and never be sent.
                let query_extension: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int =
                    function(sym(xss, c"XScreenSaverQueryExtension")?);
                let (mut event_base, mut error_base) = (0, 0);
                if query_extension(display, &mut event_base, &mut error_base) == 0 {
                    tracing::info!(
                        "this X server has no MIT-SCREEN-SAVER extension: the screensaver is not inhibited"
                    );
                    return None;
                }
                let suspend: unsafe extern "C" fn(*mut c_void, c_int) =
                    function(sym(xss, c"XScreenSaverSuspend")?);
                let flush: unsafe extern "C" fn(*mut c_void) -> c_int =
                    function(sym(xlib, c"XFlush")?);
                Some(Mutex::new(Screensaver {
                    display,
                    suspend,
                    flush,
                    held: false,
                }))
            }
        })
        .as_ref()
}

pub(crate) fn keep_display_on(on: bool) {
    let Some(screensaver) = screensaver() else {
        return;
    };
    let mut screensaver = screensaver.lock().unwrap_or_else(|e| e.into_inner());
    if screensaver.held == on {
        return;
    }
    // SAFETY: `display` is the Xlib connection this helper opened, `suspend`
    // and `flush` come from the libraries that own it, and the extension was
    // found on it when the helper was made.
    unsafe {
        (screensaver.suspend)(screensaver.display, i32::from(on));
        (screensaver.flush)(screensaver.display);
    }
    screensaver.held = on;
    tracing::info!(on, "display stays on: the X11 screensaver inhibit is set");
}

fn xcb() -> Result<&'static Xcb, String> {
    static XCB: OnceLock<Result<Xcb, String>> = OnceLock::new();
    XCB.get_or_init(load).as_ref().map_err(Clone::clone)
}

const NOT_FOUND: &str = "libxcb.so.1 not found";

fn load() -> Result<Xcb, String> {
    // SAFETY: loading a system library by soname; it stays loaded for the
    // life of the process.
    let lib = unsafe { libc::dlopen(c"libxcb.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if lib.is_null() {
        return Err(NOT_FOUND.into());
    }
    let sym = |name: &CStr| {
        // SAFETY: `lib` is a live handle; `name` is NUL-terminated.
        let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
        if p.is_null() {
            Err(format!("libxcb.so.1 has no {}", name.to_string_lossy()))
        } else {
            Ok(p)
        }
    };
    unsafe fn function<F>(p: *mut c_void) -> F {
        assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
        // SAFETY: the caller's contract: `p` is a function of type `F`.
        unsafe { std::mem::transmute_copy(&p) }
    }
    // SAFETY: each symbol is libxcb's function of that name, with the
    // signature from xcb.h / xproto.h.
    unsafe {
        Ok(Xcb {
            connect: function(sym(c"xcb_connect")?),
            connection_has_error: function(sym(c"xcb_connection_has_error")?),
            get_setup: function(sym(c"xcb_get_setup")?),
            setup_roots_iterator: function(sym(c"xcb_setup_roots_iterator")?),
            screen_next: function(sym(c"xcb_screen_next")?),
            generate_id: function(sym(c"xcb_generate_id")?),
            create_window_checked: function(sym(c"xcb_create_window_checked")?),
            map_window: function(sym(c"xcb_map_window")?),
            change_property: function(sym(c"xcb_change_property")?),
            intern_atom: function(sym(c"xcb_intern_atom")?),
            intern_atom_reply: function(sym(c"xcb_intern_atom_reply")?),
            request_check: function(sym(c"xcb_request_check")?),
            send_event: function(sym(c"xcb_send_event")?),
            flush: function(sym(c"xcb_flush")?),
            disconnect: function(sym(c"xcb_disconnect")?),
            wait_for_event: function(sym(c"xcb_wait_for_event")?),
            query_keymap: function(sym(c"xcb_query_keymap")?),
            query_keymap_reply: function(sym(c"xcb_query_keymap_reply")?),
            query_pointer: function(sym(c"xcb_query_pointer")?),
            query_pointer_reply: function(sym(c"xcb_query_pointer_reply")?),
            get_input_focus: function(sym(c"xcb_get_input_focus")?),
            get_input_focus_reply: function(sym(c"xcb_get_input_focus_reply")?),
            get_geometry: function(sym(c"xcb_get_geometry")?),
            get_geometry_reply: function(sym(c"xcb_get_geometry_reply")?),
            translate_coordinates: function(sym(c"xcb_translate_coordinates")?),
            translate_coordinates_reply: function(sym(c"xcb_translate_coordinates_reply")?),
            get_property: function(sym(c"xcb_get_property")?),
            get_property_reply: function(sym(c"xcb_get_property_reply")?),
            get_extension_data: function(sym(c"xcb_get_extension_data")?),
            get_atom_name: function(sym(c"xcb_get_atom_name")?),
            get_atom_name_reply: function(sym(c"xcb_get_atom_name_reply")?),
            warp_pointer: function(sym(c"xcb_warp_pointer")?),
            change_window_attributes: function(sym(c"xcb_change_window_attributes")?),
            create_pixmap: function(sym(c"xcb_create_pixmap")?),
            free_pixmap: function(sym(c"xcb_free_pixmap")?),
            create_gc: function(sym(c"xcb_create_gc")?),
            poly_fill_rectangle: function(sym(c"xcb_poly_fill_rectangle")?),
            free_gc: function(sym(c"xcb_free_gc")?),
            destroy_window: function(sym(c"xcb_destroy_window")?),
            create_cursor: function(sym(c"xcb_create_cursor")?),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Close(u32),
    KeyPress {
        window: u32,
        keycode: u8,
        state: u16,
        time: u32,
    },
    KeyRelease {
        window: u32,
        keycode: u8,
        time: u32,
    },
    Button {
        window: u32,
        button: u8,
        pressed: bool,
    },
    Focus { window: u32, focused: bool },
    Error { code: u8, sequence: u16 },
    Other(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub buttons: [bool; 3],
    pub side: [bool; 2],
    /// The pointer is on the window's screen (`x` and `y` mean nothing otherwise).
    pub same_screen: bool,
}

struct Atoms {
    wm_protocols: u32,
    wm_delete_window: u32,
    net_wm_name: u32,
    net_wm_pid: u32,
    net_wm_icon: u32,
    net_wm_state: u32,
    net_wm_state_fullscreen: u32,
    utf8_string: u32,
    net_workarea: u32,
    net_current_desktop: u32,
    net_supported: u32,
    net_wm_fullscreen_monitors: u32,
}

pub struct Display {
    xcb: &'static Xcb,
    connection: *mut c_void,
    root: u32,
    root_visual: u32,
    black_pixel: u32,
    width: u16,
    height: u16,
    atoms: Atoms,
    target: Option<(Monitor, u32)>,
    fullscreen_window: std::sync::atomic::AtomicU32,
    blank: pengvin_probe::Mutex<u32>,
}

// SAFETY: libxcb connections are thread-safe; everything else is plain data.
unsafe impl Send for Display {}
// SAFETY: as above.
unsafe impl Sync for Display {}

impl Display {
    pub fn open() -> Result<Self, String> {
        let xcb = xcb()?;
        let mut screen_number = 0;
        // SAFETY: a null name means `$DISPLAY`.
        let connection = unsafe { (xcb.connect)(std::ptr::null(), &mut screen_number) };
        let opened = Self::on(xcb, connection, screen_number);
        if opened.is_err() {
            // SAFETY: frees the connection, failed or not, as xcb.h asks.
            unsafe { (xcb.disconnect)(connection) };
        }
        opened
    }

    fn on(
        xcb: &'static Xcb,
        connection: *mut c_void,
        screen_number: c_int,
    ) -> Result<Self, String> {
        // SAFETY: `xcb_connect` never returns null; an error is reported here.
        if unsafe { (xcb.connection_has_error)(connection) } != 0 {
            return Err(format!(
                "cannot connect to the X server ({:?})",
                std::env::var_os("DISPLAY")
            ));
        }
        // SAFETY: a live connection's setup and its screen list, walked
        // while `rem` says a screen is left.
        let screen = unsafe {
            let mut it = (xcb.setup_roots_iterator)((xcb.get_setup)(connection));
            for _ in 0..screen_number {
                if it.rem <= 0 {
                    break;
                }
                (xcb.screen_next)(&mut it);
            }
            if it.rem <= 0 || it.data.is_null() {
                return Err(format!("the X server has no screen {screen_number}"));
            }
            &*it.data
        };
        let intern = |name: &str| -> Result<u32, String> {
            // SAFETY: a live connection; the reply is malloc'd and freed here.
            unsafe {
                let cookie =
                    (xcb.intern_atom)(connection, 0, name.len() as u16, name.as_ptr().cast());
                let reply = (xcb.intern_atom_reply)(connection, cookie, std::ptr::null_mut());
                if reply.is_null() {
                    return Err(format!("the X server refused the atom {name}"));
                }
                let atom = (*reply).atom;
                libc::free(reply.cast());
                Ok(atom)
            }
        };
        let atoms = Atoms {
            wm_protocols: intern("WM_PROTOCOLS")?,
            wm_delete_window: intern("WM_DELETE_WINDOW")?,
            net_wm_name: intern("_NET_WM_NAME")?,
            net_wm_pid: intern("_NET_WM_PID")?,
            net_wm_icon: intern("_NET_WM_ICON")?,
            net_wm_state: intern("_NET_WM_STATE")?,
            net_wm_state_fullscreen: intern("_NET_WM_STATE_FULLSCREEN")?,
            utf8_string: intern("UTF8_STRING")?,
            net_workarea: intern("_NET_WORKAREA")?,
            net_current_desktop: intern("_NET_CURRENT_DESKTOP")?,
            net_supported: intern("_NET_SUPPORTED")?,
            net_wm_fullscreen_monitors: intern("_NET_WM_FULLSCREEN_MONITORS")?,
        };
        let mut display = Self {
            xcb,
            connection,
            root: screen.root,
            root_visual: screen.root_visual,
            black_pixel: screen.black_pixel,
            width: screen.width_in_pixels,
            height: screen.height_in_pixels,
            atoms,
            target: None,
            fullscreen_window: std::sync::atomic::AtomicU32::new(0),
            blank: pengvin_probe::Mutex::new(0),
        };
        display.target = display.choose_target();
        Ok(display)
    }

    fn choose_target(&self) -> Option<(Monitor, u32)> {
        let wanted = crate::window::fullscreen_output();
        let monitors: Vec<(Monitor, String)> = self
            .monitors()
            .unwrap_or_default()
            .into_iter()
            .map(|m| {
                (
                    m,
                    self.atom_name(m.name)
                        .unwrap_or_else(|| format!("atom {}", m.name)),
                )
            })
            .collect();
        let all = monitors
            .iter()
            .map(|(m, name)| {
                let primary = if m.primary { " primary" } else { "" };
                format!(
                    "{name} {}x{} at {},{}{primary}",
                    m.width, m.height, m.x, m.y
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let chosen = choose_monitor(&monitors, wanted.as_deref());
        let missed = wanted
            .as_deref()
            .filter(|w| !monitors.iter().any(|(_, name)| name == w));
        match (chosen, missed) {
            (_, Some(missed)) => tracing::warn!(
                monitors = all,
                fullscreen_on = chosen.map_or("the whole screen", |(_, name)| name.as_str()),
                "native X11 monitors: display.monitor = {missed} is not one of them"
            ),
            (Some((_, name)), None) => {
                tracing::info!(
                    monitors = all,
                    fullscreen_on = name.as_str(),
                    "native X11 monitors"
                );
            }
            (None, None) => tracing::info!(
                fullscreen_on = "the whole screen",
                "native X11 monitors: the X server lists none (RandR 1.5)"
            ),
        }
        let index = chosen.and_then(|c| monitors.iter().position(|m| std::ptr::eq(m, c)));
        chosen.zip(index).map(|((m, _), at)| (*m, at as u32))
    }

    fn wm_supports(&self, atom: u32) -> bool {
        // SAFETY: a request on a live connection, and its own reply.
        let reply = unsafe {
            let cookie = (self.xcb.get_property)(
                self.connection,
                0,
                self.root,
                self.atoms.net_supported,
                ATOM_ATOM,
                0,
                4096,
            );
            self.raw_reply(cookie, self.xcb.get_property_reply)
        };
        reply.is_some_and(|r| atoms_in(&r).contains(&atom))
    }

    /// (`_NET_WM_FULLSCREEN_MONITORS`), where it says it supports that. The index is RandR's:
    /// Xorg's Xinerama, whose indices the request takes, answers from the same monitor list in
    /// the same order.
    fn fullscreen_on_target(&self, window: u32) {
        let Some((_, index)) = self.target else {
            return;
        };
        let kind = self.atoms.net_wm_fullscreen_monitors;
        if !self.wm_supports(kind) {
            tracing::info!(
                "native X11 window: the window manager has no _NET_WM_FULLSCREEN_MONITORS; full \
                 screen stays where the window was placed"
            );
            return;
        }
        let event = fullscreen_monitors_message(kind, window, index);
        // SAFETY: a 32-byte ClientMessage to the root window with SubstructureRedirect |
        // SubstructureNotify, as EWMH asks.
        unsafe {
            (self.xcb.send_event)(
                self.connection,
                0,
                self.root,
                SUBSTRUCTURE_REDIRECT_MASK | SUBSTRUCTURE_NOTIFY_MASK,
                (&raw const event).cast(),
            );
            (self.xcb.flush)(self.connection);
        }
        tracing::info!(
            index,
            "native X11 window: full screen kept on the target monitor"
        );
    }

    fn atom_name(&self, atom: u32) -> Option<String> {
        // SAFETY: a request on a live connection and its own reply: 32 bytes with the name's
        // length at 8, then the name.
        let reply = unsafe {
            let cookie = (self.xcb.get_atom_name)(self.connection, atom);
            self.raw_reply(cookie, self.xcb.get_atom_name_reply)?
        };
        let len = usize::from(u16::from_ne_bytes(reply.get(8..10)?.try_into().ok()?));
        Some(String::from_utf8_lossy(reply.get(32..32 + len)?).into_owned())
    }

    pub fn connection(&self) -> *mut c_void {
        self.connection
    }

    pub fn screen_size(&self) -> (u16, u16) {
        self.target.map_or((self.width, self.height), |(m, _)| {
            (
                m.width.clamp(1, i32::from(u16::MAX)) as u16,
                m.height.clamp(1, i32::from(u16::MAX)) as u16,
            )
        })
    }

    /// A window never mapped, for `f` to ask a Vulkan surface of it what it offers; gone once `f` returns.
    pub fn with_bare_window<R>(&self, f: impl FnOnce(u32) -> R) -> Result<R, String> {
        let xcb = self.xcb;
        let c = self.connection;
        // SAFETY: requests on a live connection; no value list is read with a mask of 0.
        let window = unsafe {
            let window = (xcb.generate_id)(c);
            let cookie = (xcb.create_window_checked)(
                c,
                0,
                window,
                self.root,
                0,
                0,
                1,
                1,
                0,
                WINDOW_CLASS_INPUT_OUTPUT,
                self.root_visual,
                0,
                std::ptr::null(),
            );
            let error = (xcb.request_check)(c, cookie);
            if !error.is_null() {
                let code = (*error)[1];
                libc::free(error.cast());
                return Err(format!("the X server refused the probe window (error {code})"));
            }
            window
        };
        let result = f(window);
        // SAFETY: `window` was made above and nothing else holds it once `f` has returned.
        unsafe {
            (xcb.destroy_window)(c, window);
            (xcb.flush)(c);
        }
        Ok(result)
    }

    pub fn create_window(
        &self,
        width: u16,
        height: u16,
        name: &str,
        fullscreen: bool,
    ) -> Result<u32, String> {
        let xcb = self.xcb;
        let c = self.connection;
        // SAFETY: requests on a live connection; every pointer outlives its call.
        unsafe {
            let window = (xcb.generate_id)(c);
            let values = [
                self.black_pixel,
                KEY_PRESS_MASK
                    | KEY_RELEASE_MASK
                    | BUTTON_PRESS_MASK
                    | BUTTON_RELEASE_MASK
                    | FOCUS_CHANGE_MASK,
            ];
            let (x, y) = match &self.target {
                Some((monitor, _)) => place_on(monitor, width, height),
                None => (
                    (self.width.saturating_sub(width) / 2) as i16,
                    (self.height.saturating_sub(height) / 2) as i16,
                ),
            };
            let cookie = (xcb.create_window_checked)(
                c,
                0,
                window,
                self.root,
                x,
                y,
                width,
                height,
                0,
                WINDOW_CLASS_INPUT_OUTPUT,
                self.root_visual,
                CW_BACK_PIXEL | CW_EVENT_MASK,
                values.as_ptr().cast(),
            );
            let error = (xcb.request_check)(c, cookie);
            if !error.is_null() {
                let code = (*error)[1];
                libc::free(error.cast());
                return Err(format!("the X server refused the window (error {code})"));
            }
            let property =
                |property: u32, kind: u32, format: u8, len: usize, data: *const c_void| {
                    (xcb.change_property)(
                        c,
                        PROP_MODE_REPLACE,
                        window,
                        property,
                        kind,
                        format,
                        len as u32,
                        data,
                    );
                };
            property(
                ATOM_WM_NAME,
                ATOM_STRING,
                8,
                name.len(),
                name.as_ptr().cast(),
            );
            property(
                self.atoms.net_wm_name,
                self.atoms.utf8_string,
                8,
                name.len(),
                name.as_ptr().cast(),
            );
            let class = b"pengvin\0PengVIn\0";
            property(
                ATOM_WM_CLASS,
                ATOM_STRING,
                8,
                class.len(),
                class.as_ptr().cast(),
            );
            let pid = std::process::id();
            property(
                self.atoms.net_wm_pid,
                ATOM_CARDINAL,
                32,
                1,
                (&raw const pid).cast(),
            );
            let icon = crate::window::icon_cardinals();
            if !icon.is_empty() {
                property(
                    self.atoms.net_wm_icon,
                    ATOM_CARDINAL,
                    32,
                    icon.len(),
                    icon.as_ptr().cast(),
                );
            }
            let protocols = [self.atoms.wm_delete_window];
            property(
                self.atoms.wm_protocols,
                ATOM_ATOM,
                32,
                1,
                protocols.as_ptr().cast(),
            );
            if fullscreen && self.target.is_some() {
                let size_hints = normal_hints_at(i32::from(x), i32::from(y), width, height);
                property(
                    ATOM_WM_NORMAL_HINTS,
                    ATOM_WM_SIZE_HINTS,
                    32,
                    size_hints.len(),
                    size_hints.as_ptr().cast(),
                );
            }
            if fullscreen {
                self.fullscreen_window
                    .store(window, std::sync::atomic::Ordering::Relaxed);
                let state = [self.atoms.net_wm_state_fullscreen];
                property(
                    self.atoms.net_wm_state,
                    ATOM_ATOM,
                    32,
                    1,
                    state.as_ptr().cast(),
                );
            }
            (xcb.flush)(c);
            Ok(window)
        }
    }

    pub fn map(&self, window: u32) {
        // SAFETY: a request on a live connection.
        unsafe {
            (self.xcb.map_window)(self.connection, window);
            (self.xcb.flush)(self.connection);
        }
        let full_screen = self
            .fullscreen_window
            .load(std::sync::atomic::Ordering::Relaxed);
        if window != 0 && window == full_screen {
            self.fullscreen_on_target(window);
        }
    }

    pub fn request_close(&self, window: u32) {
        let event = ClientMessage {
            response_type: CLIENT_MESSAGE,
            format: 32,
            sequence: 0,
            window,
            kind: self.atoms.wm_protocols,
            data32: [self.atoms.wm_delete_window, 0, 0, 0, 0],
        };
        // SAFETY: a 32-byte event; an empty mask sends it to the window's creator (us).
        unsafe {
            (self.xcb.send_event)(self.connection, 0, window, 0, (&raw const event).cast());
            (self.xcb.flush)(self.connection);
        }
    }

    pub fn set_fullscreen(&self, window: u32, fullscreen: bool) {
        const NET_WM_STATE_REMOVE: u32 = 0;
        const NET_WM_STATE_ADD: u32 = 1;
        self.send_fullscreen_state(window, if fullscreen { NET_WM_STATE_ADD } else { NET_WM_STATE_REMOVE });
    }

    fn send_fullscreen_state(&self, window: u32, action: u32) {
        let event = ClientMessage {
            response_type: CLIENT_MESSAGE,
            format: 32,
            sequence: 0,
            window,
            kind: self.atoms.net_wm_state,
            data32: [
                action,
                self.atoms.net_wm_state_fullscreen,
                0,
                1,
                0,
            ],
        };
        // SAFETY: a 32-byte ClientMessage to the root window with SubstructureRedirect | SubstructureNotify.
        unsafe {
            (self.xcb.send_event)(
                self.connection,
                0,
                self.root,
                SUBSTRUCTURE_REDIRECT_MASK | SUBSTRUCTURE_NOTIFY_MASK,
                (&raw const event).cast(),
            );
            (self.xcb.flush)(self.connection);
        }
    }

    /// A request's reply, malloc'd by libxcb, copied out and freed; `None`
    /// when the server sent an error instead (freed too) or the connection is lost.
    /// # Safety
    /// `reply` is the `xcb_*_reply` of `cookie`'s request and returns a `T`.
    unsafe fn reply<T>(
        &self,
        cookie: Cookie,
        reply: unsafe extern "C" fn(*mut c_void, Cookie, *mut *mut RawEvent) -> *mut T,
    ) -> Option<T> {
        let mut error = std::ptr::null_mut();
        // SAFETY: the caller's contract; both pointers are malloc'd or null.
        unsafe {
            let r = reply(self.connection, cookie, &mut error);
            if !error.is_null() {
                libc::free(error.cast());
            }
            if r.is_null() {
                return None;
            }
            let value = std::ptr::read(r);
            libc::free(r.cast());
            Some(value)
        }
    }

    /// # Safety
    /// `cookie` is a request `reply` answers, on this connection.
    unsafe fn raw_reply(&self, cookie: Cookie, reply: RawReply) -> Option<Vec<u8>> {
        let mut error = std::ptr::null_mut();
        // SAFETY: the caller's contract; both pointers are malloc'd or null, and a reply is 32
        // bytes and `length` words more.
        unsafe {
            let r = reply(self.connection, cookie, &mut error);
            libc::free(error.cast());
            if r.is_null() {
                return None;
            }
            let length = r.add(4).cast::<u32>().read_unaligned() as usize;
            let bytes = std::slice::from_raw_parts(r, 32 + 4 * length).to_vec();
            libc::free(r.cast());
            Some(bytes)
        }
    }

    pub fn size(&self, window: u32) -> Option<(u16, u16)> {
        // SAFETY: a request on a live connection, and its own reply.
        unsafe {
            let cookie = (self.xcb.get_geometry)(self.connection, window);
            self.reply(cookie, self.xcb.get_geometry_reply).map(|g| (g.width, g.height))
        }
    }

    pub fn to_root(&self, window: u32, x: i16, y: i16) -> Option<(i32, i32)> {
        // SAFETY: a request on a live connection, and its own reply.
        unsafe {
            let cookie = (self.xcb.translate_coordinates)(self.connection, window, self.root, x, y);
            self.reply(cookie, self.xcb.translate_coordinates_reply)
                .filter(|r| r.same_screen != 0)
                .map(|r| (i32::from(r.dst_x), i32::from(r.dst_y)))
        }
    }

    pub fn monitors(&self) -> Option<Vec<Monitor>> {
        let randr = randr()?;
        // SAFETY: requests on a live connection, and their own replies; the extension is asked
        // for only once the server says it has it, as libxcb would close the connection.
        unsafe {
            let extension = (self.xcb.get_extension_data)(self.connection, randr.id);
            if extension.is_null() || (*extension).present == 0 {
                return None;
            }
            let cookie = (randr.query_version)(self.connection, 1, 5);
            let version = self.reply(cookie, randr.query_version_reply)?;
            if (version.major_version, version.minor_version) < (1, 5) {
                return None;
            }
            let cookie = (randr.get_monitors)(self.connection, self.root, 1);
            Some(monitors_in(&self.raw_reply(cookie, randr.get_monitors_reply)?))
        }
    }

    pub fn work_area(&self) -> Option<[i32; 4]> {
        let cardinals = |property: u32, offset: u32, words: u32| {
            // SAFETY: a request on a live connection, and its own reply.
            let reply = unsafe {
                let cookie = (self.xcb.get_property)(self.connection, 0, self.root, property, ATOM_CARDINAL, offset, words);
                self.raw_reply(cookie, self.xcb.get_property_reply)?
            };
            let items = u32::from_ne_bytes(reply.get(16..20)?.try_into().ok()?);
            (reply[1] == 32 && items == words).then(|| {
                reply[32..32 + 4 * words as usize].chunks(4).map(|b| u32::from_ne_bytes(b.try_into().unwrap()) as i32).collect::<Vec<_>>()
            })
        };
        let desktop = cardinals(self.atoms.net_current_desktop, 0, 1)?[0] as u32;
        cardinals(self.atoms.net_workarea, 4 * desktop, 4)?.try_into().ok()
    }

    /// The keyboard: bit `k % 8` of byte `k / 8` is set while key code `k` is down
    /// (`xcb_query_keymap`). Xwayland knows keys only while one of its windows
    /// has the compositor's keyboard focus.
    pub fn keymap(&self) -> Option<[u8; 32]> {
        // SAFETY: a request on a live connection, and its own reply.
        unsafe {
            let cookie = (self.xcb.query_keymap)(self.connection);
            self.reply(cookie, self.xcb.query_keymap_reply)
                .map(|r| r.keys)
        }
    }

    pub fn focus(&self) -> Option<u32> {
        // SAFETY: a request on a live connection, and its own reply.
        unsafe {
            let cookie = (self.xcb.get_input_focus)(self.connection);
            self.reply(cookie, self.xcb.get_input_focus_reply)
                .map(|r| r.focus)
        }
    }

    pub fn pointer(&self, window: u32) -> Option<Pointer> {
        // SAFETY: requests on a live connection, and their own replies.
        unsafe {
            let geometry = (self.xcb.get_geometry)(self.connection, window);
            let pointer = (self.xcb.query_pointer)(self.connection, window);
            let geometry = self.reply(geometry, self.xcb.get_geometry_reply);
            let pointer = self.reply(pointer, self.xcb.query_pointer_reply);
            let (geometry, pointer) = (geometry?, pointer?);
            Some(Pointer {
                x: i32::from(pointer.win_x),
                y: i32::from(pointer.win_y),
                width: i32::from(geometry.width),
                height: i32::from(geometry.height),
                buttons: [BUTTON_1, BUTTON_3, BUTTON_2].map(|b| pointer.mask & b != 0),
                side: [false; 2],
                same_screen: pointer.same_screen != 0,
            })
        }
    }

    pub fn warp_pointer(&self, window: u32, x: i16, y: i16) {
        // SAFETY: requests on a live connection.
        unsafe {
            (self.xcb.warp_pointer)(self.connection, 0, window, 0, 0, 0, 0, x, y);
            (self.xcb.flush)(self.connection);
        }
    }

    pub fn hide_cursor(&self, window: u32, hidden: bool) {
        let cursor = if hidden { self.blank_cursor() } else { 0 };
        // SAFETY: requests on a live connection; `values` outlives the call.
        unsafe {
            let values = [cursor];
            (self.xcb.change_window_attributes)(
                self.connection,
                window,
                CW_CURSOR,
                values.as_ptr().cast(),
            );
            (self.xcb.flush)(self.connection);
        }
    }

    fn blank_cursor(&self) -> u32 {
        let mut blank = self.blank.lock().unwrap_or_else(|e| e.into_inner());
        if *blank != 0 {
            return *blank;
        }
        let xcb = self.xcb;
        let c = self.connection;
        // SAFETY: requests on a live connection; every pointer outlives its call.
        unsafe {
            let pixmap = (xcb.generate_id)(c);
            (xcb.create_pixmap)(c, 1, pixmap, self.root, 1, 1);
            let gc = (xcb.generate_id)(c);
            let zero = [0u32];
            (xcb.create_gc)(c, gc, pixmap, GC_FOREGROUND, zero.as_ptr().cast());
            let all = Rectangle {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            };
            (xcb.poly_fill_rectangle)(c, pixmap, gc, 1, &all);
            (xcb.free_gc)(c, gc);
            let cursor = (xcb.generate_id)(c);
            (xcb.create_cursor)(c, cursor, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0);
            (xcb.free_pixmap)(c, pixmap);
            *blank = cursor;
            cursor
        }
    }

    pub fn wait_event(&self) -> Option<Event> {
        // SAFETY: a live connection; the event is malloc'd and freed here.
        unsafe {
            let raw = (self.xcb.wait_for_event)(self.connection);
            if raw.is_null() {
                return None;
            }
            let event = self.decode(&*raw);
            libc::free(raw.cast());
            Some(event)
        }
    }

    fn decode(&self, raw: &RawEvent) -> Event {
        let kind = raw[0] & 0x7f;
        // Every event is 32 bytes; the offsets follow the xproto.h layouts.
        match kind {
            0 => Event::Error {
                code: raw[1],
                sequence: u16::from_ne_bytes([raw[2], raw[3]]),
            },
            KEY_PRESS => Event::KeyPress {
                window: u32::from_ne_bytes([raw[12], raw[13], raw[14], raw[15]]),
                keycode: raw[1],
                state: u16::from_ne_bytes([raw[28], raw[29]]),
                time: u32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]),
            },
            KEY_RELEASE => Event::KeyRelease {
                window: u32::from_ne_bytes([raw[12], raw[13], raw[14], raw[15]]),
                keycode: raw[1],
                time: u32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]),
            },
            BUTTON_PRESS | BUTTON_RELEASE => Event::Button {
                window: u32::from_ne_bytes([raw[12], raw[13], raw[14], raw[15]]),
                button: raw[1],
                pressed: kind == BUTTON_PRESS,
            },
            FOCUS_IN | FOCUS_OUT if raw[1] != NOTIFY_POINTER => Event::Focus {
                window: u32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]),
                focused: kind == FOCUS_IN,
            },
            CLIENT_MESSAGE => {
                // SAFETY: `raw` is 32 bytes; `ClientMessage` is `repr(C)` integer fields <= 32 bytes.
                let m = unsafe { std::ptr::read_unaligned(raw.as_ptr().cast::<ClientMessage>()) };
                if m.format == 32
                    && m.kind == self.atoms.wm_protocols
                    && m.data32[0] == self.atoms.wm_delete_window
                {
                    Event::Close(m.window)
                } else {
                    Event::Other(kind)
                }
            }
            _ => Event::Other(kind),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_match_xproto() {
        assert_eq!(size_of::<Screen>(), 40);
        assert_eq!(size_of::<ClientMessage>(), 32);
        assert_eq!(size_of::<InternAtomReply>(), 12);
        assert_eq!(size_of::<ScreenIterator>(), 16);
        assert_eq!(size_of::<QueryKeymapReply>(), 40);
        assert_eq!(size_of::<QueryPointerReply>(), 28);
        assert_eq!(size_of::<GetInputFocusReply>(), 12);
        assert_eq!(size_of::<GetGeometryReply>(), 24);
        assert_eq!(size_of::<Rectangle>(), 8);
        assert_eq!(size_of::<TranslateCoordinatesReply>(), 16);
        assert_eq!(std::mem::offset_of!(QueryExtensionReply, present), 8);
        assert_eq!(size_of::<RandrQueryVersionReply>(), 16);
    }

}
